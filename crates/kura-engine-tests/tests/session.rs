//! EditSession（段 10。E33・E1・E8・E25）：素朴な参照の実装（文書を丸ごとコピーする `Vec<Graph>`）との照合と、まとめ方・仮の値・
//! Rev・履歴の上限・構造の編集操作・検証・共有・ノードのキーの性質。下書きの形式は作らない（M12）代わりに、ヘッドの文書から作り直すと
//! 同じ文書・同じキーになることを確認する。

// テストの補助関数は #[test] の外にあるので、テストと同じく unwrap などを許す（clippy.toml の allow-*-in-tests が届かない）
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use kura_engine::digest::{Digest, MAX_DEPTH};
use kura_engine::doc::{
    DecodeOptions, Expand, FormatChoice, Graph, InputId, InputRole, InputSlot, LayerRole,
    MAX_DOC_BYTES, NodeId, NodeMeta, OutputId, PortRef, SCHEMA,
};
use kura_engine::mapping::{SpaceMap, TimeMap};
use kura_engine::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    OpStatus, ParamKind, ParamSchema, PortSpec, Resolved, Signature, Unit, canonical_params, spec,
};
use kura_engine::render::{Engine, InputValue};
use kura_engine::session::{
    CommitMode, Committed, Edit, EditSession, HistoryLimits, NodeChange, NodeParamUpdate,
    ParamsView, Rev, Snapshot, SubgraphNode, SubgraphPort, SubgraphSplice,
};
use kura_engine::shape::{Shape, ValueKind};
use kura_engine::testgen::InputGen;
use kura_engine::value::{PixelFormat, Value};
use kura_engine::{EngineError, IssueCode, Issues, Limits, NoMonitor, determinism};
use rand_chacha::ChaCha8Rng;
use rand_chacha::rand_core::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};

// ---------------------------------------------------------------------------------------------
// 補助
// ---------------------------------------------------------------------------------------------

fn below(r: &mut ChaCha8Rng, n: u64) -> u64 {
    ((u128::from(r.next_u64()) * u128::from(n.max(1))) >> 64) as u64
}

fn pick<T: Copy>(r: &mut ChaCha8Rng, xs: &[T]) -> T {
    xs[below(r, xs.len() as u64) as usize]
}

fn chance(r: &mut ChaCha8Rng, percent: u64) -> bool {
    below(r, 100) < percent
}

fn json_of(g: &Graph) -> Vec<u8> {
    g.to_canonical_json().unwrap()
}

fn snap_json(s: &Snapshot) -> Vec<u8> {
    s.to_canonical_json().unwrap()
}

/// 入れ子が `levels` 段の値（配列の中に配列…）。
fn deep(levels: usize) -> J {
    let mut v = json!(1);
    for _ in 0..levels {
        v = json!([v]);
    }
    v
}

/// 入力 0（Primary）と入力 1（Fixed）を持ち、`nodes` を線形につないだ文書。
fn chain(nodes: &[(&str, J)]) -> Graph {
    let mut g = Graph::new_single();
    g.inputs.push(InputSlot {
        id: InputId(1),
        role: InputRole::Fixed {
            hash: Digest([7; 32]),
        },
        decode: DecodeOptions::default(),
    });
    for (i, (op, params)) in nodes.iter().enumerate() {
        let v = if *op == "paint.actions" { 2 } else { 1 };
        g.push_linear(op, v, params.clone(), i as u64 * 3).unwrap();
    }
    g
}

fn sample() -> Graph {
    chain(&[
        (
            "image.crop",
            json!({ "rect": { "x": 1, "y": 1, "w": 6, "h": 6 } }),
        ),
        ("image.flip", json!({ "axis": "horizontal" })),
        (
            "paint.actions",
            json!({ "actions": [{ "k": 0 }, { "k": 1 }] }),
        ),
    ])
}

fn open(g: &Graph) -> EditSession {
    EditSession::open(
        &Engine::new().unwrap(),
        g,
        Digest([1; 32]),
        HistoryLimits::default(),
    )
    .unwrap()
}

fn set_param(node: u32, key: &str, value: J) -> Edit {
    Edit::SetParam {
        node: NodeId(node),
        key: key.into(),
        value,
    }
}

fn append(node: u32, items: Vec<J>) -> Edit {
    Edit::AppendItems {
        node: NodeId(node),
        field: "actions".into(),
        items,
    }
}

/// エラーの種類（照合用）。
fn kind(e: &EngineError) -> String {
    match e {
        EngineError::Invalid(_) => "invalid".into(),
        EngineError::Limit(_) => "limit".into(),
        other => format!("other: {other}"),
    }
}

fn invalid_code(e: &EngineError) -> Option<IssueCode> {
    match e {
        EngineError::Invalid(Issues(issues)) => issues.first().map(|i| i.code),
        _ => None,
    }
}

/// 今の文書・確定したヘッド・番号・取り消しの可否・長さ・キーの、セッションの中での規約。
fn check_invariants(engine: &Engine, s: &EditSession) {
    let snaps = if s.is_provisional() {
        vec![s.current(), s.head()]
    } else {
        vec![s.head()]
    };
    for snap in snaps {
        let g = snap.to_graph();
        assert_eq!(snap.encoded_len(), g.encoded_len().unwrap());
        assert_eq!(snap_json(snap), json_of(&g));
        assert!(g.check_structure(engine.limits().max_nodes).is_empty());
        for (view, node) in snap.nodes().zip(&g.nodes) {
            assert_eq!(view.id, node.id);
            assert_eq!(view.key, engine.registry().doc_node_key(node).unwrap());
        }
    }
    assert_eq!(
        s.snapshot(s.rev()).map(snap_json),
        Some(snap_json(s.current()))
    );
    assert_eq!(
        s.snapshot(s.head_rev()).map(snap_json),
        Some(snap_json(s.head()))
    );
}

// ---------------------------------------------------------------------------------------------
// 素朴な参照の実装（文書を丸ごとコピーする。まとめ方の規則は同じ）
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Key {
    Param(NodeId, String),
    Params(NodeId),
    MultiParams(Vec<(NodeId, String)>),
}

fn merge_key(e: &Edit) -> Option<Key> {
    match e {
        Edit::SetParam { node, key, .. } => Some(Key::Param(*node, key.clone())),
        Edit::SetParams { node, .. } => Some(Key::Params(*node)),
        Edit::SetMultiParams { updates } if !updates.is_empty() => {
            let mut ks: Vec<(NodeId, String)> =
                updates.iter().map(|u| (u.node, u.key.clone())).collect();
            ks.sort();
            ks.dedup();
            Some(Key::MultiParams(ks))
        }
        _ => None,
    }
}

fn model_bad(msg: &str) -> EngineError {
    EngineError::Invalid(Issues::one(kura_engine::Issue::error(
        IssueCode::BadGraph,
        msg,
    )))
}

/// 素朴な参照モデル用の DFS トポロジ順整列＋循環検査。
fn model_topo_dfs(g: &mut Graph) -> Result<(), EngineError> {
    let n = g.nodes.len();
    let index_of: BTreeMap<NodeId, usize> =
        g.nodes.iter().enumerate().map(|(i, x)| (x.id, i)).collect();
    let mut state = vec![0u8; n];
    let mut order = Vec::with_capacity(n);
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let visit = |root: usize,
                 state: &mut [u8],
                 order: &mut Vec<usize>,
                 stack: &mut Vec<(usize, usize)>|
     -> Result<(), EngineError> {
        if state[root] != 0 {
            return Ok(());
        }
        state[root] = 1;
        stack.push((root, 0));
        while let Some((idx, dep_pos)) = stack.last_mut() {
            let cur = *idx;
            let inputs = &g.nodes[cur].inputs;
            if *dep_pos < inputs.len() {
                let port = inputs[*dep_pos];
                *dep_pos += 1;
                if let PortRef::Node { id } = port {
                    let Some(&dep) = index_of.get(&id) else {
                        return Err(model_bad("ノードがない"));
                    };
                    match state[dep] {
                        0 => {
                            state[dep] = 1;
                            stack.push((dep, 0));
                        }
                        1 => return Err(model_bad("循環")),
                        _ => {}
                    }
                }
            } else {
                state[cur] = 2;
                order.push(cur);
                stack.pop();
            }
        }
        Ok(())
    };
    for out in &g.outputs {
        if let PortRef::Node { id } = out.from {
            let Some(&root) = index_of.get(&id) else {
                return Err(model_bad("出力参照"));
            };
            visit(root, &mut state, &mut order, &mut stack)?;
        }
    }
    for i in 0..n {
        visit(i, &mut state, &mut order, &mut stack)?;
    }
    let mut slots: Vec<Option<kura_engine::Node>> = g.nodes.drain(..).map(Some).collect();
    g.nodes = order.into_iter().filter_map(|i| slots[i].take()).collect();
    Ok(())
}

/// メインチェーン（出力 0 から入力 0 をたどって文書の入力または 0 入力の `image.blank` キャンバス下地に着く主チェーン）。
fn model_backbone(g: &Graph) -> Result<(PortRef, Vec<NodeId>), EngineError> {
    let out = g.outputs.first().ok_or_else(|| model_bad("出力がない"))?;
    let mut at = out.from;
    let mut chain = Vec::new();
    for _ in 0..=g.nodes.len() {
        match at {
            PortRef::Input { id } => {
                if !g.inputs.iter().any(|s| s.id == id) {
                    return Err(model_bad("入力がない"));
                }
                chain.reverse();
                return Ok((at, chain));
            }
            PortRef::Node { id } => {
                let n = g
                    .nodes
                    .iter()
                    .find(|x| x.id == id)
                    .ok_or_else(|| model_bad("ノードがない"))?;
                let Some(&first) = n.inputs.first() else {
                    if n.op == "image.blank" {
                        chain.reverse();
                        return Ok((PortRef::Node { id }, chain));
                    }
                    return Err(model_bad("0入力"));
                };
                chain.push(id);
                at = first;
            }
        }
    }
    Err(model_bad("循環"))
}

fn model_node(g: &mut Graph, id: NodeId) -> Result<&mut kura_engine::Node, EngineError> {
    g.nodes
        .iter_mut()
        .find(|n| n.id == id)
        .ok_or_else(|| model_bad("ノードがない"))
}

/// 実装を消した古いバージョン（`OpStatus::Migrated`）を現在版＋移行後引数へ昇格させる（`session/edit.rs::upgraded` と同じ規則）。
fn model_upgrade(engine: &Engine, n: &mut kura_engine::Node) -> Result<(), EngineError> {
    let reg = engine.registry();
    let Ok(OpStatus::Migrated { current }) = reg.status(&n.op, n.v) else {
        return Ok(());
    };
    let canon =
        canonical_params(&n.params).map_err(|i| EngineError::Invalid(Issues::one(i.at(n.id))))?;
    let moved = match reg.resolve(&n.op, n.v, &canon) {
        Ok(Resolved::Migrated(_, p)) => p,
        Ok(Resolved::Direct(..)) => return Ok(()),
        Err(i) => return Err(EngineError::Invalid(Issues::one(i.at(n.id)))),
    };
    n.v = current;
    n.params = moved;
    Ok(())
}

struct ModelUnit {
    prev: PortRef,
    nodes: BTreeSet<NodeId>,
    entry_ports: Vec<(NodeId, usize)>,
}

/// 素朴な参照モデル用の `BackboneUnit` 抽出（docs/editing.md §21.4 を文書 `Graph` 上で独立実装）。
fn model_backbone_unit(
    g: &Graph,
    source: PortRef,
    chain: &[NodeId],
    idx: usize,
) -> Result<ModelUnit, EngineError> {
    let rep = *chain
        .get(idx)
        .ok_or_else(|| model_bad("メインチェーン添字"))?;
    let prev = if idx == 0 {
        source
    } else {
        PortRef::Node { id: chain[idx - 1] }
    };
    let by_id: BTreeMap<NodeId, &kura_engine::Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let rep_node = *by_id.get(&rep).ok_or_else(|| model_bad("ノードがない"))?;
    if !matches!(
        rep_node.op.as_str(),
        "layer.blend" | "mask.fill" | "mask.erase"
    ) {
        return Ok(ModelUnit {
            prev,
            nodes: BTreeSet::from([rep]),
            entry_ports: vec![(rep, 0)],
        });
    }
    let backbone_set: BTreeSet<NodeId> = chain.iter().copied().collect();
    let mut private: BTreeSet<NodeId> = BTreeSet::new();
    let mut stack: Vec<NodeId> = Vec::new();
    let visit = |p: PortRef,
                 private: &mut BTreeSet<NodeId>,
                 stack: &mut Vec<NodeId>|
     -> Result<(), EngineError> {
        if p == prev {
            return Ok(());
        }
        if idx > 0 && p == source {
            return Err(model_bad("先頭入力跨ぎ"));
        }
        if let PortRef::Node { id } = p {
            if backbone_set.contains(&id) {
                return Err(model_bad("他メインチェーンノード跨ぎ"));
            }
            if !by_id.contains_key(&id) {
                return Err(model_bad("未知ノード"));
            }
            if private.insert(id) {
                stack.push(id);
            }
        }
        Ok(())
    };
    for &p in rep_node.inputs.iter().skip(1) {
        visit(p, &mut private, &mut stack)?;
    }
    while let Some(cur) = stack.pop() {
        for &p in &by_id[&cur].inputs {
            visit(p, &mut private, &mut stack)?;
        }
    }
    let mut nodes = private.clone();
    nodes.insert(rep);
    if !private.is_empty() {
        for n in &g.nodes {
            if !nodes.contains(&n.id)
                && n.inputs
                    .iter()
                    .any(|p| matches!(*p, PortRef::Node { id } if private.contains(&id)))
            {
                return Err(model_bad("共有ブランチ"));
            }
        }
        for o in &g.outputs {
            if matches!(o.from, PortRef::Node { id } if private.contains(&id)) {
                return Err(model_bad("出力参照枝"));
            }
        }
    }
    let mut entry_ports = Vec::new();
    for &nid in &nodes {
        for (k, &p) in by_id[&nid].inputs.iter().enumerate() {
            if p == prev {
                entry_ports.push((nid, k));
            }
        }
    }
    Ok(ModelUnit {
        prev,
        nodes,
        entry_ports,
    })
}

fn model_check_exclusive(
    g: &Graph,
    unit_nodes: &BTreeSet<NodeId>,
    rep: NodeId,
    allowed: Option<&[(NodeId, usize)]>,
) -> Result<(), EngineError> {
    let target = PortRef::Node { id: rep };
    let ok: BTreeSet<(NodeId, usize)> = allowed
        .map(|a| a.iter().copied().collect())
        .unwrap_or_default();
    let bad_node = g.nodes.iter().any(|n| {
        !unit_nodes.contains(&n.id)
            && n.inputs
                .iter()
                .enumerate()
                .any(|(k, &p)| p == target && !ok.contains(&(n.id, k)))
    });
    let bad_out = g
        .outputs
        .iter()
        .enumerate()
        .any(|(oi, o)| o.from == target && !(oi == 0 && allowed.is_none()));
    if bad_node || bad_out {
        return Err(model_bad("参照されている"));
    }
    Ok(())
}

/// 編集操作を素朴に適用する（文書をコピーして書き換え、全体を確認する）。
fn model_apply(
    engine: &Engine,
    head: &Graph,
    edit: &Edit,
) -> Result<(Graph, Option<NodeId>, Option<InputId>), EngineError> {
    let mut g = head.clone();
    let mut created = None;
    let mut created_input = None;
    match edit {
        Edit::AddNode {
            at,
            op,
            v,
            params,
            seed,
            extra_inputs,
        } => {
            let (source, chain) = model_backbone(&g)?;
            if *at > chain.len() {
                return Err(model_bad("位置"));
            }
            for r in extra_inputs {
                let ok = match r {
                    PortRef::Input { id } => g.inputs.iter().any(|i| i.id == *id),
                    PortRef::Node { id } => g.nodes.iter().any(|n| n.id == *id),
                };
                if !ok {
                    return Err(model_bad("入力"));
                }
            }
            let id = NodeId(g.next_id);
            g.next_id = g
                .next_id
                .checked_add(1)
                .filter(|&v| v <= kura_engine::doc::MAX_USER_NODE_ID)
                .ok_or_else(|| model_bad("ID"))?;
            let prev = if *at == 0 {
                source
            } else {
                PortRef::Node { id: chain[*at - 1] }
            };
            let mut inputs = vec![prev];
            inputs.extend(extra_inputs.iter().copied());
            if *at < chain.len() {
                let succ_unit = model_backbone_unit(&g, source, &chain, *at)?;
                for (nid, k) in succ_unit.entry_ports {
                    model_node(&mut g, nid)?.inputs[k] = PortRef::Node { id };
                }
            } else {
                g.outputs[0].from = PortRef::Node { id };
            }
            let mut added_node = kura_engine::Node {
                id,
                op: op.clone(),
                v: *v,
                params: params.clone(),
                inputs,
                seed: seed.unwrap_or(u64::from(id.0)),
                enabled: true,
                meta: None,
            };
            // 先に形と値の長さを確認する（model_upgrade が不正な深い値で走らないよう）
            let pre_bytes = g.to_canonical_json();
            let _ = pre_bytes;
            g.nodes.push(added_node.clone());
            model_topo_dfs(&mut g)?;
            if let Ok(c) = canonical_params(&added_node.params) {
                added_node.params = c;
                model_upgrade(engine, &mut added_node)?;
                if let Some(slot) = g.nodes.iter_mut().find(|n| n.id == id) {
                    slot.v = added_node.v;
                    slot.params = added_node.params;
                }
            }
            created = Some(id);
        }
        Edit::RemoveNode { node } => {
            let (source, chain) = model_backbone(&g)?;
            if !g.nodes.iter().any(|n| n.id == *node) {
                return Err(model_bad("ノードがない"));
            }
            let pos = chain
                .iter()
                .position(|id| *id == *node)
                .ok_or_else(|| model_bad("メインチェーンでない"))?;
            let unit = model_backbone_unit(&g, source, &chain, pos)?;
            if pos + 1 < chain.len() {
                let succ_unit = model_backbone_unit(&g, source, &chain, pos + 1)?;
                model_check_exclusive(&g, &unit.nodes, *node, Some(&succ_unit.entry_ports))?;
                for (nid, k) in succ_unit.entry_ports {
                    model_node(&mut g, nid)?.inputs[k] = unit.prev;
                }
            } else {
                model_check_exclusive(&g, &unit.nodes, *node, None)?;
                g.outputs[0].from = unit.prev;
            }
            g.nodes.retain(|n| !unit.nodes.contains(&n.id));
            model_topo_dfs(&mut g)?;
        }
        Edit::MoveNode { node, to } => {
            let (source, chain) = model_backbone(&g)?;
            if !g.nodes.iter().any(|n| n.id == *node) {
                return Err(model_bad("ノードがない"));
            }
            let from_pos = chain
                .iter()
                .position(|id| *id == *node)
                .ok_or_else(|| model_bad("メインチェーンでない"))?;
            if *to >= chain.len() {
                return Err(model_bad("位置"));
            }
            if *to == from_pos {
                return Ok((head.clone(), None, None));
            }
            let moved_unit = model_backbone_unit(&g, source, &chain, from_pos)?;
            if from_pos + 1 < chain.len() {
                let old_succ = model_backbone_unit(&g, source, &chain, from_pos + 1)?;
                model_check_exclusive(&g, &moved_unit.nodes, *node, Some(&old_succ.entry_ports))?;
            } else {
                model_check_exclusive(&g, &moved_unit.nodes, *node, None)?;
            }
            let mut new_chain = chain.clone();
            let moved = new_chain.remove(from_pos);
            new_chain.insert(*to, moved);
            let mut old_prev = BTreeMap::new();
            let mut p = source;
            for &id in &chain {
                old_prev.insert(id, p);
                p = PortRef::Node { id };
            }
            let mut new_prev = BTreeMap::new();
            let mut p = source;
            for &id in &new_chain {
                new_prev.insert(id, p);
                p = PortRef::Node { id };
            }
            let out0 = p;
            let mut rewires = Vec::new();
            for (old_idx, &cid) in chain.iter().enumerate() {
                if old_prev[&cid] != new_prev[&cid] {
                    let u = model_backbone_unit(&g, source, &chain, old_idx)?;
                    for ep in u.entry_ports {
                        rewires.push((ep, new_prev[&cid]));
                    }
                }
            }
            for ((nid, k), want) in rewires {
                model_node(&mut g, nid)?.inputs[k] = want;
            }
            g.outputs[0].from = out0;
            model_topo_dfs(&mut g)?;
        }
        Edit::InsertSubgraph { nodes, splice } => {
            if nodes.is_empty() {
                return Err(model_bad("空"));
            }
            let base = g.next_id;
            let end = u64::from(base) + nodes.len() as u64;
            if end > u64::from(kura_engine::doc::MAX_USER_NODE_ID) {
                return Err(model_bad("ID"));
            }
            let assigned: Vec<NodeId> = (0..nodes.len()).map(|k| NodeId(base + k as u32)).collect();
            let mut new_nodes = Vec::with_capacity(nodes.len());
            for (k, sn) in nodes.iter().enumerate() {
                if !sn.enabled && sn.inputs.is_empty() {
                    return Err(model_bad("0入力無効"));
                }
                let mut ins = Vec::with_capacity(sn.inputs.len());
                for p in &sn.inputs {
                    let r = match *p {
                        SubgraphPort::Input { id } => {
                            if !g.inputs.iter().any(|s| s.id == id) {
                                return Err(model_bad("入力なし"));
                            }
                            PortRef::Input { id }
                        }
                        SubgraphPort::Node { id } => {
                            if !g.nodes.iter().any(|n| n.id == id) {
                                return Err(model_bad("ノードなし"));
                            }
                            PortRef::Node { id }
                        }
                        SubgraphPort::New { index } => {
                            if index >= nodes.len() || index == k {
                                return Err(model_bad("新規添字"));
                            }
                            PortRef::Node {
                                id: assigned[index],
                            }
                        }
                    };
                    ins.push(r);
                }
                new_nodes.push(kura_engine::Node {
                    id: assigned[k],
                    op: sn.op.clone(),
                    v: sn.v,
                    params: sn.params.clone(),
                    inputs: ins,
                    seed: sn.seed.unwrap_or(u64::from(assigned[k].0)),
                    enabled: sn.enabled,
                    meta: None,
                });
            }
            let root_idx = match *splice {
                None => nodes.len() - 1,
                Some(sp) => {
                    let ni = match sp {
                        SubgraphSplice::Output { new_index, .. }
                        | SubgraphSplice::NodeInput { new_index, .. }
                        | SubgraphSplice::ReplaceConsumers { new_index, .. } => new_index,
                    };
                    if ni >= nodes.len() {
                        return Err(model_bad("新規添字"));
                    }
                    let target = PortRef::Node { id: assigned[ni] };
                    match sp {
                        SubgraphSplice::Output { output, .. } => {
                            let o = g
                                .outputs
                                .iter_mut()
                                .find(|o| o.id == output)
                                .ok_or_else(|| model_bad("出力なし"))?;
                            o.from = target;
                        }
                        SubgraphSplice::NodeInput {
                            node, input_index, ..
                        } => {
                            let n = model_node(&mut g, node)?;
                            if input_index > n.inputs.len() {
                                return Err(model_bad("入力位置"));
                            }
                            if input_index == n.inputs.len() {
                                n.inputs.push(target);
                            } else {
                                n.inputs[input_index] = target;
                            }
                        }
                        SubgraphSplice::ReplaceConsumers { port, .. } => {
                            let ok = match port {
                                PortRef::Input { id } => g.inputs.iter().any(|s| s.id == id),
                                PortRef::Node { id } => g.nodes.iter().any(|n| n.id == id),
                            };
                            if !ok {
                                return Err(model_bad("ポートなし"));
                            }
                            for n in &mut g.nodes {
                                for r in &mut n.inputs {
                                    if *r == port {
                                        *r = target;
                                    }
                                }
                            }
                            for o in &mut g.outputs {
                                if o.from == port {
                                    o.from = target;
                                }
                            }
                        }
                    }
                    ni
                }
            };
            g.next_id = end as u32;
            g.nodes.extend(new_nodes);
            model_topo_dfs(&mut g)?;
            for &aid in &assigned {
                let Some(slot) = g.nodes.iter_mut().find(|n| n.id == aid) else {
                    continue;
                };
                if canonical_params(&slot.params).is_ok() {
                    model_upgrade(engine, slot)?;
                }
            }
            created = Some(assigned[root_idx]);
        }
        Edit::RemoveSubgraph { node, replacement } => {
            let target_node = g
                .nodes
                .iter()
                .find(|n| n.id == *node)
                .ok_or_else(|| model_bad("ノードがない"))?
                .clone();
            if let Some(rep) = *replacement {
                match rep {
                    PortRef::Input { id } => {
                        if !g.inputs.iter().any(|s| s.id == id) {
                            return Err(model_bad("入力なし"));
                        }
                    }
                    PortRef::Node { id } => {
                        if id == *node || !g.nodes.iter().any(|n| n.id == id) {
                            return Err(model_bad("差し替え先"));
                        }
                    }
                }
            }
            let mut upstream: BTreeSet<NodeId> = BTreeSet::new();
            let mut stack: Vec<NodeId> = target_node
                .inputs
                .iter()
                .filter_map(|r| match *r {
                    PortRef::Node { id } => Some(id),
                    PortRef::Input { .. } => None,
                })
                .collect();
            while let Some(id) = stack.pop() {
                if !upstream.insert(id) {
                    continue;
                }
                if let Some(n) = g.nodes.iter().find(|x| x.id == id) {
                    for r in &n.inputs {
                        if let PortRef::Node { id: dep } = *r {
                            stack.push(dep);
                        }
                    }
                }
            }
            let target_ref = PortRef::Node { id: *node };
            g.nodes.retain(|n| n.id != *node);
            for o in &mut g.outputs {
                if o.from == target_ref {
                    o.from = replacement.ok_or_else(|| model_bad("参照あり"))?;
                }
            }
            for n in &mut g.nodes {
                for r in &mut n.inputs {
                    if *r == target_ref {
                        *r = replacement.ok_or_else(|| model_bad("参照あり"))?;
                    }
                }
            }
            // 不動点まで参照ゼロの祖先を消す（素朴な参照モデル）
            loop {
                let mut refs: BTreeSet<NodeId> = BTreeSet::new();
                for o in &g.outputs {
                    if let PortRef::Node { id } = o.from {
                        refs.insert(id);
                    }
                }
                for n in &g.nodes {
                    for r in &n.inputs {
                        if let PortRef::Node { id } = *r {
                            refs.insert(id);
                        }
                    }
                }
                let before = g.nodes.len();
                g.nodes
                    .retain(|n| !upstream.contains(&n.id) || refs.contains(&n.id));
                if g.nodes.len() == before {
                    break;
                }
            }
            model_topo_dfs(&mut g)?;
        }
        Edit::RewireNode { node, inputs } => {
            let cur_node = g
                .nodes
                .iter()
                .find(|n| n.id == *node)
                .ok_or_else(|| model_bad("ノードがない"))?
                .clone();
            if !cur_node.enabled && inputs.is_empty() {
                return Err(model_bad("0入力無効"));
            }
            for r in inputs {
                match *r {
                    PortRef::Input { id } => {
                        if !g.inputs.iter().any(|s| s.id == id) {
                            return Err(model_bad("入力なし"));
                        }
                    }
                    PortRef::Node { id } => {
                        if id == *node || !g.nodes.iter().any(|n| n.id == id) {
                            return Err(model_bad("ノードなし"));
                        }
                    }
                }
            }
            if cur_node.inputs == *inputs {
                return Ok((head.clone(), None, None));
            }
            model_node(&mut g, *node)?.inputs = inputs.clone();
            model_topo_dfs(&mut g)?;
        }
        Edit::AddInput {
            role,
            decode,
            reuse_existing,
            promote_working_color_space,
        } => {
            if matches!(role, InputRole::Primary) {
                return Err(model_bad("Primary"));
            }
            if *reuse_existing
                && g.inputs
                    .iter()
                    .any(|s| s.role == *role && s.decode == *decode)
            {
                return Ok((head.clone(), None, None));
            }
            let next_id = match g.inputs.iter().map(|s| s.id.0).max() {
                None => InputId(0),
                Some(m) => InputId(m.checked_add(1).ok_or_else(|| model_bad("入力ID"))?),
            };
            g.inputs.push(InputSlot {
                id: next_id,
                role: role.clone(),
                decode: decode.clone(),
            });
            if promote_working_color_space.is_some() {
                g.working_color_space = *promote_working_color_space;
            }
            created_input = Some(next_id);
        }
        Edit::RemoveUnusedInputs {} => {
            let mut used: BTreeSet<InputId> = BTreeSet::new();
            for n in &g.nodes {
                for r in &n.inputs {
                    if let PortRef::Input { id } = *r {
                        used.insert(id);
                    }
                }
            }
            for o in &g.outputs {
                if let PortRef::Input { id } = o.from {
                    used.insert(id);
                }
            }
            g.inputs = kura_engine::doc::retain_used_inputs(&g.inputs, &used);
        }
        Edit::SetEnabled { node, enabled } => {
            let n = model_node(&mut g, *node)?;
            if n.enabled == *enabled {
                return Ok((head.clone(), None, None));
            }
            if !*enabled && n.inputs.is_empty() {
                return Err(model_bad("0入力無効"));
            }
            n.enabled = *enabled;
        }
        Edit::SetParams { node, params } => {
            let n = model_node(&mut g, *node)?;
            model_upgrade(engine, n)?;
            n.params = params.clone();
        }
        Edit::SetParam { node, key, value } => {
            let n = model_node(&mut g, *node)?;
            model_upgrade(engine, n)?;
            if n.params.is_null() {
                n.params = json!({});
            }
            let Some(map) = n.params.as_object_mut() else {
                return Err(model_bad("オブジェクトでない"));
            };
            map.insert(key.clone(), value.clone());
        }
        Edit::SetMultiParams { updates } => {
            if updates.is_empty() {
                return Ok((head.clone(), None, None));
            }
            let mut seen = BTreeSet::new();
            for u in updates {
                if !seen.insert((u.node, u.key.as_str())) {
                    return Err(EngineError::Invalid(Issues::one(
                        kura_engine::Issue::error(IssueCode::BadParams, "重複キー")
                            .at(u.node)
                            .param(&u.key),
                    )));
                }
            }
            for u in updates {
                let n = model_node(&mut g, u.node)?;
                model_upgrade(engine, n)?;
                if n.params.is_null() {
                    n.params = json!({});
                }
                let Some(map) = n.params.as_object_mut() else {
                    return Err(model_bad("オブジェクトでない"));
                };
                map.insert(u.key.clone(), u.value.clone());
            }
        }
        Edit::SetNodeMeta { node, meta } => {
            let norm = NodeMeta::normalize(meta.clone(), *node)
                .map_err(|i| EngineError::Invalid(Issues::one(i)))?;
            let n = model_node(&mut g, *node)?;
            if n.meta == norm {
                return Ok((head.clone(), None, None));
            }
            n.meta = norm;
        }
        Edit::AppendItems { node, field, items } => {
            let n = model_node(&mut g, *node)?;
            model_upgrade(engine, n)?;
            if engine.registry().append_field(&n.op, n.v) != Some(field.as_str()) {
                return Err(model_bad("追記できない"));
            }
            if n.params.is_null() {
                n.params = json!({});
            }
            let Some(map) = n.params.as_object_mut() else {
                return Err(model_bad("オブジェクトでない"));
            };
            match map.get(field) {
                None | Some(J::Array(_)) => {}
                Some(_) => return Err(model_bad("配列でない")),
            }
            if items.is_empty() {
                return Ok((head.clone(), None, None));
            }
            let arr = map.entry(field.clone()).or_insert_with(|| json!([]));
            if let J::Array(a) = arr {
                a.extend(items.iter().cloned());
            }
        }
        Edit::SetOutput {
            output,
            format,
            quantize,
            expand,
        } => {
            let o = g
                .outputs
                .iter_mut()
                .find(|o| o.id == *output)
                .ok_or_else(|| model_bad("出力がない"))?;
            o.format = format.clone();
            o.quantize = *quantize;
            o.expand = expand.clone();
        }
        Edit::SetWorkingColorSpace { color_space } => {
            g.working_color_space = *color_space;
        }
        Edit::Replace { graph } => {
            if graph.schema != SCHEMA {
                return Err(model_bad("スキーマ"));
            }
            g = graph.clone();
        }
    }
    let structure = g.check_structure(engine.limits().max_nodes);
    if structure.has_errors() {
        return Err(EngineError::Invalid(structure));
    }
    let bytes = g.to_canonical_json()?;
    engine.load(&bytes)?;
    Ok((g, created, created_input))
}

struct Prov {
    rev: Rev,
    g: Graph,
    key: Option<Key>,
    created: Option<NodeId>,
    created_input: Option<InputId>,
}

struct Model {
    entries: Vec<(Rev, Graph)>,
    cursor: usize,
    prov: Option<Prov>,
    recent: VecDeque<(Rev, Graph)>,
    open: Option<Key>,
    next_rev: u64,
    max_steps: usize,
    saved: Rev,
}

impl Model {
    fn new(g: &Graph, max_steps: usize) -> Self {
        Self {
            entries: vec![(Rev(0), g.clone())],
            cursor: 0,
            prov: None,
            recent: VecDeque::new(),
            open: None,
            next_rev: 1,
            max_steps,
            saved: Rev(0),
        }
    }
    fn head(&self) -> &Graph {
        &self.entries[self.cursor].1
    }
    fn head_rev(&self) -> Rev {
        self.entries[self.cursor].0
    }
    fn rev(&self) -> Rev {
        self.prov.as_ref().map_or(self.head_rev(), |p| p.rev)
    }
    fn current(&self) -> &Graph {
        self.prov.as_ref().map_or(self.head(), |p| &p.g)
    }
    fn fresh(&mut self) -> Rev {
        let r = Rev(self.next_rev);
        self.next_rev += 1;
        r
    }
    fn discard(&mut self) {
        if let Some(p) = self.prov.take() {
            self.recent.push_back((p.rev, p.g));
            if self.recent.len() > 4 {
                self.recent.pop_front();
            }
        }
    }
    fn snapshot(&self, rev: Rev) -> Option<&Graph> {
        self.entries
            .iter()
            .find(|(r, _)| *r == rev)
            .map(|(_, g)| g)
            .or_else(|| self.prov.as_ref().filter(|p| p.rev == rev).map(|p| &p.g))
            .or_else(|| self.recent.iter().find(|(r, _)| *r == rev).map(|(_, g)| g))
    }
    fn push(
        &mut self,
        g: Graph,
        rev: Option<Rev>,
        key: Option<Key>,
        created: Option<NodeId>,
        created_input: Option<InputId>,
    ) -> Committed {
        if json_of(&g) == json_of(self.head()) {
            return Committed {
                rev: self.head_rev(),
                created: None,
                created_input: None,
                merged: false,
                noop: true,
            };
        }
        self.entries.truncate(self.cursor + 1);
        if let Some(k) = &key
            && self.open.as_ref() == Some(k)
            && self.cursor >= 1
        {
            let below = self.entries[self.cursor - 1].clone();
            if json_of(&g) == json_of(&below.1) {
                self.entries.pop();
                self.cursor -= 1;
                self.open = None;
                return Committed {
                    rev: below.0,
                    created: None,
                    created_input: None,
                    merged: true,
                    noop: false,
                };
            }
            let rev = rev.unwrap_or_else(|| self.fresh());
            self.entries[self.cursor] = (rev, g);
            return Committed {
                rev,
                created,
                created_input,
                merged: true,
                noop: false,
            };
        }
        let rev = rev.unwrap_or_else(|| self.fresh());
        self.entries.push((rev, g));
        self.cursor += 1;
        self.open = key;
        while self.entries.len() > 1 && self.entries.len() - 1 > self.max_steps {
            self.entries.remove(0);
            self.cursor -= 1;
        }
        if self.cursor == 0 {
            self.open = None;
        }
        Committed {
            rev,
            created,
            created_input,
            merged: false,
            noop: false,
        }
    }
    fn commit(
        &mut self,
        engine: &Engine,
        edit: &Edit,
        mode: CommitMode,
    ) -> Result<Committed, EngineError> {
        let (g, created, created_input) = model_apply(engine, self.head(), edit)?;
        self.discard();
        let key = match mode {
            CommitMode::Merge => merge_key(edit),
            CommitMode::Step => None,
        };
        Ok(self.push(g, None, key, created, created_input))
    }
    fn preview(&mut self, engine: &Engine, edit: &Edit) -> Result<Rev, EngineError> {
        let (g, created, created_input) = model_apply(engine, self.head(), edit)?;
        self.discard();
        if json_of(&g) == json_of(self.head()) {
            return Ok(self.head_rev());
        }
        let rev = self.fresh();
        self.prov = Some(Prov {
            rev,
            g,
            key: merge_key(edit),
            created,
            created_input,
        });
        Ok(rev)
    }
    fn preview_continue(&mut self, engine: &Engine, edit: &Edit) -> Result<Rev, EngineError> {
        let (g, created, created_input) = model_apply(engine, self.current(), edit)?;
        let prev_created = self.prov.as_ref().and_then(|p| p.created);
        let prev_created_input = self.prov.as_ref().and_then(|p| p.created_input);
        self.discard();
        if json_of(&g) == json_of(self.head()) {
            return Ok(self.head_rev());
        }
        let created = prev_created
            .filter(|&id| g.nodes.iter().any(|n| n.id == id))
            .or_else(|| created.filter(|&id| g.nodes.iter().any(|n| n.id == id)));
        let created_input = prev_created_input
            .filter(|&id| g.inputs.iter().any(|s| s.id == id))
            .or_else(|| created_input.filter(|&id| g.inputs.iter().any(|s| s.id == id)));
        let rev = self.fresh();
        self.prov = Some(Prov {
            rev,
            g,
            key: None,
            created,
            created_input,
        });
        Ok(rev)
    }
    fn cancel(&mut self) -> Option<Rev> {
        self.prov.as_ref()?;
        self.discard();
        Some(self.head_rev())
    }
    fn commit_preview(&mut self, mode: CommitMode) -> Committed {
        let Some(p) = self.prov.take() else {
            return Committed {
                rev: self.head_rev(),
                created: None,
                created_input: None,
                merged: false,
                noop: true,
            };
        };
        let key = match mode {
            CommitMode::Merge => p.key,
            CommitMode::Step => None,
        };
        self.push(p.g, Some(p.rev), key, p.created, p.created_input)
    }
    fn undo(&mut self) -> Option<Rev> {
        self.discard();
        self.open = None;
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        Some(self.head_rev())
    }
    fn redo(&mut self) -> Option<Rev> {
        self.discard();
        self.open = None;
        if self.cursor + 1 >= self.entries.len() {
            return None;
        }
        self.cursor += 1;
        Some(self.head_rev())
    }
}

// ---------------------------------------------------------------------------------------------
// ランダムな編集操作
// ---------------------------------------------------------------------------------------------

fn small_value(r: &mut ChaCha8Rng, depth: u32) -> J {
    match below(r, if depth > 2 { 7 } else { 9 }) {
        0 => J::Null,
        1 => json!(below(r, 2) == 1),
        2 => json!(pick(r, &[1, 16, -3, 2])),
        // 16.0 は正規の形で 16 になる（同じキー・同じ文書）
        3 => json!(pick(r, &[16.0, 0.5, -0.0, 1e300])),
        4 => json!(pick(r, &["a", "horizontal", "vertical", "\"nodes\":[]"])),
        5 | 6 => json!(below(r, 3)),
        7 => J::Array(
            (0..below(r, 3))
                .map(|_| small_value(r, depth + 1))
                .collect(),
        ),
        _ => {
            let mut m = serde_json::Map::new();
            for _ in 0..below(r, 3) {
                let k = ["a", "b", "x"][below(r, 3) as usize];
                m.insert(k.into(), small_value(r, depth + 1));
            }
            J::Object(m)
        }
    }
}

/// 引数の値（ときどき、入れ子の上限の前後の深いもの）。`room` は文書の中で、その値の外にある入れ子の段の数。
fn param_value(r: &mut ChaCha8Rng, room: usize) -> J {
    if chance(r, 20) {
        // 入れ子の上限ちょうどと、1 段・2 段こえるもの
        let levels = MAX_DEPTH - room - 1 + below(r, 3) as usize;
        return deep(levels);
    }
    small_value(r, 0)
}

fn node_ids(g: &Graph) -> Vec<NodeId> {
    g.nodes.iter().map(|n| n.id).collect()
}

fn pick_node(r: &mut ChaCha8Rng, g: &Graph, sticky: &Option<(NodeId, String)>) -> NodeId {
    if let Some((n, _)) = sticky
        && chance(r, 40)
    {
        return *n;
    }
    let ids = node_ids(g);
    if ids.is_empty() || chance(r, 6) {
        return NodeId(900 + below(r, 3) as u32);
    }
    ids[below(r, ids.len() as u64) as usize]
}

fn random_graph(r: &mut ChaCha8Rng) -> Graph {
    let ops: [(&str, J); 4] = [
        (
            "image.crop",
            json!({ "rect": { "x": 0, "y": 0, "w": 4, "h": 4 } }),
        ),
        ("image.flip", json!({ "axis": "vertical" })),
        ("paint.actions", json!({ "actions": [{ "k": 9 }] })),
        ("image.flip", json!({ "axis": 16.0 })),
    ];
    let n = below(r, 4) as usize;
    let spec: Vec<(&str, J)> = (0..n).map(|_| ops[below(r, 4) as usize].clone()).collect();
    let mut g = chain(&spec);
    match below(r, 8) {
        // 線形の列でない文書（2 つ目のノードが入力 0 を直接読む）
        0 if g.nodes.len() >= 2 => g.nodes[1].inputs[0] = PortRef::Input { id: InputId(0) },
        // 古いスキーマ（置き換えでは拒否する）
        1 => g.schema = SCHEMA - 1,
        // 未対応の操作（E8）
        2 if !g.nodes.is_empty() => g.nodes[0].op = "test.unknown".into(),
        _ => {}
    }
    g
}

fn random_edit(r: &mut ChaCha8Rng, g: &Graph, sticky: &mut Option<(NodeId, String)>) -> Edit {
    let n = g.nodes.len() as u64;
    let pick_existing_port = |r: &mut ChaCha8Rng| -> PortRef {
        if !g.nodes.is_empty() && chance(r, 70) {
            PortRef::Node {
                id: g.nodes[below(r, n) as usize].id,
            }
        } else {
            PortRef::Input {
                id: g.inputs[below(r, g.inputs.len() as u64) as usize].id,
            }
        }
    };
    match below(r, 39) {
        0..=5 => {
            let node = pick_node(r, g, sticky);
            let key = match sticky {
                Some((sn, k)) if *sn == node && chance(r, 70) => k.clone(),
                _ => ["axis", "rect", "x", "actions"][below(r, 4) as usize].to_string(),
            };
            *sticky = Some((node, key.clone()));
            let value = if key == "x" {
                json!(pick(r, &[1, 2, 3]))
            } else if key == "actions" && chance(r, 50) {
                J::Array((0..below(r, 3)).map(|i| json!({ "k": i })).collect())
            } else {
                param_value(r, 4)
            };
            Edit::SetParam { node, key, value }
        }
        6 | 18 => Edit::SetParams {
            node: pick_node(r, g, sticky),
            params: match below(r, 10) {
                0..=4 => json!({ "axis": pick(r, &["horizontal", "vertical"]) }),
                // 入れ子の上限ちょうどと、1 段こえるもの
                5 | 6 => deep(MAX_DEPTH - 3 + below(r, 2) as usize),
                _ => small_value(r, 0),
            },
        },
        7..=9 => Edit::AppendItems {
            node: pick_node(r, g, sticky),
            field: if chance(r, 90) { "actions" } else { "points" }.into(),
            items: (0..below(r, 4))
                .map(|i| {
                    if chance(r, 5) {
                        deep(MAX_DEPTH - 5 + below(r, 2) as usize)
                    } else {
                        json!({ "k": i, "v": small_value(r, 1) })
                    }
                })
                .collect(),
        },
        10 | 11 => {
            let at = below(r, n + 2) as usize;
            let (op, params) = match below(r, 6) {
                0 => ("image.flip", json!({ "axis": "horizontal" })),
                1 => ("paint.actions", json!({ "actions": [] })),
                2 => ("paint.actions", J::Null),
                3 => ("test.unknown", json!({})),
                // 入れ子の上限ちょうどと、1 段こえるもの
                4 => ("image.crop", deep(MAX_DEPTH - 3 + below(r, 2) as usize)),
                _ => ("image.flip", json!({})),
            };
            let v = if chance(r, 8) {
                99
            } else if op == "paint.actions" {
                2
            } else {
                1
            };
            let extra_inputs = match below(r, 6) {
                0 => vec![PortRef::Input { id: InputId(1) }],
                1 => vec![PortRef::Input { id: InputId(7) }],
                2 if n > 0 => vec![PortRef::Node {
                    id: g.nodes[below(r, n) as usize].id,
                }],
                _ => Vec::new(),
            };
            Edit::AddNode {
                at,
                op: op.into(),
                v,
                params,
                seed: if chance(r, 50) {
                    Some(r.next_u64())
                } else {
                    None
                },
                extra_inputs,
            }
        }
        12 => Edit::RemoveNode {
            node: pick_node(r, g, sticky),
        },
        13 | 20 => Edit::MoveNode {
            node: pick_node(r, g, sticky),
            to: {
                let wide = chance(r, 15);
                below(r, if wide { n + 1 } else { n }) as usize
            },
        },
        14 | 15 => Edit::SetEnabled {
            node: pick_node(r, g, sticky),
            enabled: chance(r, 50),
        },
        16 => Edit::SetOutput {
            output: OutputId(if chance(r, 90) { 0 } else { 5 }),
            format: if chance(r, 50) {
                FormatChoice::Keep
            } else {
                FormatChoice::To {
                    format: "png".into(),
                    options: if chance(r, 20) {
                        deep(MAX_DEPTH - 2)
                    } else {
                        param_value(r, 4)
                    },
                }
            },
            quantize: None,
            expand: Expand::One,
        },
        17 => Edit::Replace {
            graph: random_graph(r),
        },
        // M20 段 5：InsertSubgraph（レイヤーブランチ・ダイヤモンド・無効ケース）
        21..=24 => {
            let base = g.outputs[0].from;
            let base_sg = match base {
                PortRef::Input { id } => SubgraphPort::Input { id },
                PortRef::Node { id } => SubgraphPort::Node { id },
            };
            match below(r, 6) {
                // 新規レイヤーブランチ（blank -> blend）を出力 0 へつなぐ
                0 | 1 => Edit::InsertSubgraph {
                    nodes: vec![
                        SubgraphNode {
                            op: "image.blank".into(),
                            v: 1,
                            params: json!({ "width": 8, "height": 8, "format": "rgba8" }),
                            inputs: Vec::new(),
                            seed: None,
                            enabled: true,
                        },
                        SubgraphNode {
                            op: "layer.blend".into(),
                            v: 1,
                            params: json!({ "mode": "normal", "opacity": 0.5 }),
                            inputs: vec![base_sg, SubgraphPort::New { index: 0 }],
                            seed: Some(r.next_u64()),
                            enabled: true,
                        },
                    ],
                    splice: Some(SubgraphSplice::Output {
                        output: OutputId(0),
                        new_index: 1,
                    }),
                },
                // マスク付き調整ダイヤモンドを ReplaceConsumers または NodeInput で差し込む
                2 => {
                    let splice = if !g.nodes.is_empty() && chance(r, 50) {
                        let target = g.nodes[below(r, n) as usize].id;
                        SubgraphSplice::NodeInput {
                            node: target,
                            input_index: 0,
                            new_index: 2,
                        }
                    } else {
                        SubgraphSplice::ReplaceConsumers {
                            port: base,
                            new_index: 2,
                        }
                    };
                    let anchor_sg = match splice {
                        SubgraphSplice::NodeInput { node, .. } => {
                            let target_in = g
                                .nodes
                                .iter()
                                .find(|x| x.id == node)
                                .and_then(|x| x.inputs.first().copied())
                                .unwrap_or(PortRef::Input { id: InputId(0) });
                            match target_in {
                                PortRef::Input { id } => SubgraphPort::Input { id },
                                PortRef::Node { id } => SubgraphPort::Node { id },
                            }
                        }
                        _ => base_sg,
                    };
                    Edit::InsertSubgraph {
                        nodes: vec![
                            SubgraphNode {
                                op: "image.flip".into(),
                                v: 1,
                                params: json!({ "axis": "horizontal" }),
                                inputs: vec![anchor_sg],
                                seed: None,
                                enabled: true,
                            },
                            SubgraphNode {
                                op: "image.blank".into(),
                                v: 1,
                                params: json!({ "width": 8, "height": 8, "format": "gray8" }),
                                inputs: Vec::new(),
                                seed: None,
                                enabled: true,
                            },
                            SubgraphNode {
                                op: "layer.blend".into(),
                                v: 1,
                                params: json!({ "mode": "normal", "opacity": 0.7 }),
                                inputs: vec![
                                    anchor_sg,
                                    SubgraphPort::New { index: 0 },
                                    SubgraphPort::New { index: 1 },
                                ],
                                seed: None,
                                enabled: true,
                            },
                        ],
                        splice: Some(splice),
                    }
                }
                // splice: None の独立ノード（深い値テストを混ぜる）
                3 => Edit::InsertSubgraph {
                    nodes: vec![SubgraphNode {
                        op: "image.blank".into(),
                        v: 1,
                        params: if chance(r, 35) {
                            deep(MAX_DEPTH - 3 + below(r, 2) as usize)
                        } else {
                            json!({ "width": 8, "height": 8, "format": "rgba8" })
                        },
                        inputs: Vec::new(),
                        seed: None,
                        enabled: true,
                    }],
                    splice: None,
                },
                // 不正（空・内部閉路・未知操作）
                4 => Edit::InsertSubgraph {
                    nodes: Vec::new(),
                    splice: None,
                },
                _ => Edit::InsertSubgraph {
                    nodes: vec![SubgraphNode {
                        op: if chance(r, 50) {
                            "test.unknown"
                        } else {
                            "image.flip"
                        }
                        .into(),
                        v: 1,
                        params: json!({}),
                        inputs: vec![SubgraphPort::New { index: 0 }],
                        seed: None,
                        enabled: true,
                    }],
                    splice: None,
                },
            }
        }
        // M20 段 5：RemoveSubgraph
        25..=27 => {
            let node = pick_node(r, g, sticky);
            let replacement = match below(r, 4) {
                0 => None,
                1 => g
                    .nodes
                    .iter()
                    .find(|x| x.id == node)
                    .and_then(|x| x.inputs.first().copied()),
                2 => Some(pick_existing_port(r)),
                _ => Some(PortRef::Node { id: node }),
            };
            Edit::RemoveSubgraph { node, replacement }
        }
        // M20 段 5：RewireNode
        28..=30 => {
            let node = pick_node(r, g, sticky);
            let inputs = match below(r, 5) {
                // そのまま（noop）
                0 => g
                    .nodes
                    .iter()
                    .find(|x| x.id == node)
                    .map(|x| x.inputs.clone())
                    .unwrap_or_default(),
                // 既存ポート 1〜2 個に差し替え（有効・閉路どちらも出る）
                1 | 2 => (0..1 + below(r, 2))
                    .map(|_| pick_existing_port(r))
                    .collect(),
                // 自己参照・存在しないノード
                3 => vec![PortRef::Node { id: node }],
                _ => vec![PortRef::Input { id: InputId(99) }],
            };
            Edit::RewireNode { node, inputs }
        }
        // M20 段 5・7：AddInput（任意で作業色空間昇格も 1 操作で行う）
        31 | 32 => match below(r, 4) {
            0 => Edit::AddInput {
                role: InputRole::Primary,
                decode: DecodeOptions::default(),
                reuse_existing: false,
                promote_working_color_space: None,
            },
            1 => Edit::AddInput {
                role: InputRole::Fixed {
                    hash: Digest([7; 32]),
                },
                decode: DecodeOptions::default(),
                reuse_existing: true,
                promote_working_color_space: chance(r, 40)
                    .then_some(kura_engine::doc::WorkingColorSpace::DisplayP3),
            },
            _ => Edit::AddInput {
                role: InputRole::Fixed {
                    hash: Digest([10 + below(r, 4) as u8; 32]),
                },
                decode: DecodeOptions::default(),
                reuse_existing: chance(r, 40),
                promote_working_color_space: chance(r, 30)
                    .then_some(kura_engine::doc::WorkingColorSpace::DisplayP3),
            },
        },
        // M20 段 5：RemoveUnusedInputs
        33 => Edit::RemoveUnusedInputs {},
        // M20 段 6：SetWorkingColorSpace
        34 => Edit::SetWorkingColorSpace {
            color_space: match below(r, 3) {
                0 => None,
                1 => Some(kura_engine::doc::WorkingColorSpace::Srgb),
                _ => Some(kura_engine::doc::WorkingColorSpace::DisplayP3),
            },
        },
        // M22 段 1：SetNodeMeta（空正規化・有効値・制御文字・長さ超過・欠損ノード）
        35 | 36 => Edit::SetNodeMeta {
            node: pick_node(r, g, sticky),
            meta: match below(r, 6) {
                0 => None,
                1 => Some(NodeMeta {
                    name: Some(String::new()),
                    locked: false,
                    role: None,
                }),
                2 => Some(NodeMeta {
                    name: Some(pick(r, &["背景", "レイヤー 1", "調整"]).into()),
                    locked: chance(r, 50),
                    role: Some(pick(
                        r,
                        &[
                            LayerRole::Pixel,
                            LayerRole::Image,
                            LayerRole::Adjustment,
                            LayerRole::Background,
                        ],
                    )),
                }),
                3 => Some(NodeMeta {
                    name: Some("改行\n禁止".into()),
                    locked: false,
                    role: None,
                }),
                4 => Some(NodeMeta {
                    name: Some("a".repeat(129)),
                    locked: false,
                    role: None,
                }),
                _ => Some(NodeMeta {
                    name: None,
                    locked: true,
                    role: None,
                }),
            },
        },
        // M22 段 1：SetMultiParams（空・複数ノード・重複キー・欠損ノード・深い値）
        37 | 38 => {
            let count = below(r, 4) as usize;
            let mut updates = Vec::with_capacity(count);
            for _ in 0..count {
                let node = pick_node(r, g, sticky);
                let key = ["axis", "x", "y", "actions"][below(r, 4) as usize].to_string();
                let value = if key == "x" || key == "y" {
                    json!(pick(r, &[1, 2, 3]))
                } else {
                    param_value(r, 4)
                };
                updates.push(NodeParamUpdate { node, key, value });
            }
            Edit::SetMultiParams { updates }
        }
        // 何も変えない編集操作
        _ => match g.nodes.first() {
            Some(first) => Edit::SetEnabled {
                node: first.id,
                enabled: first.enabled,
            },
            None => Edit::AppendItems {
                node: NodeId(900),
                field: "actions".into(),
                items: Vec::new(),
            },
        },
    }
}

/// 1 操作の結果（照合と、同じ列を 2 回適用したときの照合に使う）。
#[derive(Debug, PartialEq)]
struct StepTrace {
    /// 何をしたか（`commit:SetParam` など）。
    label: String,
    result: String,
    rev: Rev,
    head_rev: Rev,
    doc: Vec<u8>,
    keys: Vec<Digest>,
}

fn edit_name(e: &Edit) -> &'static str {
    match e {
        Edit::AddNode { .. } => "AddNode",
        Edit::RemoveNode { .. } => "RemoveNode",
        Edit::MoveNode { .. } => "MoveNode",
        Edit::InsertSubgraph { .. } => "InsertSubgraph",
        Edit::RemoveSubgraph { .. } => "RemoveSubgraph",
        Edit::RewireNode { .. } => "RewireNode",
        Edit::AddInput { .. } => "AddInput",
        Edit::RemoveUnusedInputs {} => "RemoveUnusedInputs",
        Edit::SetEnabled { .. } => "SetEnabled",
        Edit::SetParams { .. } => "SetParams",
        Edit::SetParam { .. } => "SetParam",
        Edit::SetMultiParams { .. } => "SetMultiParams",
        Edit::SetNodeMeta { .. } => "SetNodeMeta",
        Edit::AppendItems { .. } => "AppendItems",
        Edit::SetOutput { .. } => "SetOutput",
        Edit::SetWorkingColorSpace { .. } => "SetWorkingColorSpace",
        Edit::Replace { .. } => "Replace",
    }
}

/// ランダムな列をセッションと参照の実装の両方に適用し、各編集操作のあとに照合する。各編集操作の結果を返す。
fn run_sequence(seed: u64, steps: usize, max_steps: usize) -> Vec<StepTrace> {
    let engine = Engine::new().unwrap();
    let mut r = determinism::rng(seed);
    let start = loop {
        let g = random_graph(&mut r);
        if model_apply(
            &engine,
            &Graph::new_single(),
            &Edit::Replace { graph: g.clone() },
        )
        .is_ok()
        {
            break g;
        }
    };
    let limits = HistoryLimits {
        max_steps,
        max_bytes: u64::MAX,
    };
    let mut s = EditSession::open(&engine, &start, Digest([3; 32]), limits).unwrap();
    let mut m = Model::new(&start, max_steps);
    let mut sticky = None;
    let mut burst_left = 0usize;
    let mut trace = Vec::new();
    for step in 0..steps {
        let mode = if chance(&mut r, 50) {
            CommitMode::Merge
        } else {
            CommitMode::Step
        };
        // 矢印のキーの連打は数操作つづける
        let in_burst = burst_left > 0;
        let what = if in_burst {
            burst_left -= 1;
            40
        } else {
            below(&mut r, 100)
        };
        let ctx = format!("seed {seed} step {step}");
        let mut label = String::new();
        let result = match what {
            // 同じ引数を続けて変える（矢印のキー）。値は 1〜3 なので、前の値に戻ってまとめた編集操作が消えることもある
            40..=49 => {
                if !in_burst {
                    burst_left = 1 + below(&mut r, 5) as usize;
                }
                let node = match &sticky {
                    Some((n, _)) => *n,
                    None => pick_node(&mut r, m.head(), &sticky),
                };
                sticky = Some((node, "x".into()));
                let e = set_param(node.0, "x", json!(pick(&mut r, &[1, 2, 3])));
                if chance(&mut r, 50) {
                    label = "burst:commit".into();
                    let a = s
                        .commit(&engine, e.clone(), CommitMode::Merge)
                        .map_err(|e| kind(&e));
                    let b = m
                        .commit(&engine, &e, CommitMode::Merge)
                        .map_err(|e| kind(&e));
                    assert_eq!(a, b, "{ctx}: burst {e:?}");
                    format!("{a:?}")
                } else {
                    label = "burst:preview".into();
                    let a = s.preview(&engine, e.clone()).map_err(|e| kind(&e));
                    let b = m.preview(&engine, &e).map_err(|e| kind(&e));
                    assert_eq!(a, b, "{ctx}: burst preview {e:?}");
                    let a = s.commit_preview(CommitMode::Merge).unwrap();
                    let b = m.commit_preview(CommitMode::Merge);
                    assert_eq!(a, b, "{ctx}: burst commit_preview");
                    format!("Ok({a:?})")
                }
            }
            0..=39 => {
                let e = random_edit(&mut r, m.head(), &mut sticky);
                label = format!("commit:{}", edit_name(&e));
                let a = s.commit(&engine, e.clone(), mode).map_err(|e| kind(&e));
                let b = m.commit(&engine, &e, mode).map_err(|e| kind(&e));
                assert_eq!(a, b, "{ctx}: commit {e:?} {mode:?}");
                format!("{a:?}")
            }
            50..=57 => {
                let e = random_edit(&mut r, m.head(), &mut sticky);
                label = format!("preview:{}", edit_name(&e));
                let a = s.preview(&engine, e.clone()).map_err(|e| kind(&e));
                let b = m.preview(&engine, &e).map_err(|e| kind(&e));
                assert_eq!(a, b, "{ctx}: preview {e:?}");
                format!("{a:?}")
            }
            58..=64 => {
                let e = random_edit(&mut r, m.current(), &mut sticky);
                label = format!("preview_continue:{}", edit_name(&e));
                let a = s.preview_continue(&engine, e.clone()).map_err(|e| kind(&e));
                let b = m.preview_continue(&engine, &e).map_err(|e| kind(&e));
                assert_eq!(a, b, "{ctx}: preview_continue {e:?}");
                format!("{a:?}")
            }
            65..=69 => {
                let (a, b) = (s.cancel_preview(), m.cancel());
                assert_eq!(a, b, "{ctx}: cancel");
                format!("{a:?}")
            }
            70..=76 => {
                label = "commit_preview".into();
                let a = s.commit_preview(mode).unwrap();
                let b = m.commit_preview(mode);
                assert_eq!(a, b, "{ctx}: commit_preview {mode:?}");
                format!("{a:?}")
            }
            77..=80 => {
                s.seal();
                m.open = None;
                "seal".into()
            }
            81..=89 => {
                label = "undo".into();
                let (a, b) = (s.undo(), m.undo());
                assert_eq!(a, b, "{ctx}: undo");
                format!("{a:?}")
            }
            90..=96 => {
                label = "redo".into();
                let (a, b) = (s.redo(), m.redo());
                assert_eq!(a, b, "{ctx}: redo");
                format!("{a:?}")
            }
            _ => {
                s.mark_saved();
                m.saved = m.head_rev();
                "saved".into()
            }
        };
        assert_eq!(snap_json(s.current()), json_of(m.current()), "{ctx}");
        assert_eq!(snap_json(s.head()), json_of(m.head()), "{ctx}");
        assert_eq!((s.rev(), s.head_rev()), (m.rev(), m.head_rev()), "{ctx}");
        assert_eq!(s.is_provisional(), m.prov.is_some(), "{ctx}");
        assert_eq!(s.can_undo(), m.cursor > 0, "{ctx}");
        assert_eq!(s.can_redo(), m.cursor + 1 < m.entries.len(), "{ctx}");
        assert_eq!(s.history_len(), m.entries.len(), "{ctx}");
        assert_eq!(s.is_dirty(), m.head_rev() != m.saved, "{ctx}");
        assert_eq!(s.encoded_len(), m.current().encoded_len().unwrap(), "{ctx}");
        check_invariants(&engine, &s);
        // 引ける番号は同じで、同じ文書（履歴の編集操作は 10 編集操作ごとに全部、ほかは前後 2 操作）
        let mut revs: Vec<Rev> = m
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| step % 10 == 0 || i.abs_diff(m.cursor) <= 2)
            .map(|(_, (r, _))| *r)
            .collect();
        revs.extend(m.recent.iter().map(|(r, _)| *r));
        revs.extend(m.prov.as_ref().map(|p| p.rev));
        for rev in revs {
            assert_eq!(
                s.snapshot(rev).map(snap_json),
                m.snapshot(rev).map(json_of),
                "{ctx}: {rev:?}"
            );
        }
        assert_eq!(s.snapshot(Rev(m.next_rev)).map(snap_json), None, "{ctx}");
        trace.push(StepTrace {
            label,
            result,
            rev: s.rev(),
            head_rev: s.head_rev(),
            doc: snap_json(s.current()),
            keys: s.current().nodes().map(|n| n.key).collect(),
        });
    }
    trace
}

// ---------------------------------------------------------------------------------------------
// E33・E1：参照の実装との照合
// ---------------------------------------------------------------------------------------------

/// ランダムな列をシードごとに適用し、編集操作の種類と結果の組を数える。
fn model_coverage(seeds: std::ops::Range<u64>, steps: usize) -> BTreeMap<String, usize> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for seed in seeds {
        let max_steps = [1000, 6, 2, 0][(seed % 4) as usize];
        let trace = run_sequence(0x5e55_0000 + seed, steps, max_steps);
        let mut prev_head = Rev(0);
        for t in &trace {
            let ok = ["Ok", "Some", "Committed"]
                .iter()
                .any(|p| t.result.starts_with(p));
            let outcome = if t.result.starts_with("Err") {
                if t.result.contains("limit") {
                    "limit"
                } else {
                    "invalid"
                }
            } else if t.result.contains("noop: true") {
                "noop"
            } else if t.result.contains("merged: true") && t.head_rev < prev_head {
                "collapsed"
            } else if t.result.contains("merged: true") {
                "merged"
            } else if ok {
                "ok"
            } else {
                "none"
            };
            *seen.entry(format!("{}={outcome}", t.label)).or_default() += 1;
            if let Some((_, edit)) = t.label.split_once(':') {
                *seen.entry(format!("*:{edit}={outcome}")).or_default() += 1;
            }
            *seen.entry(format!("*={outcome}")).or_default() += 1;
            prev_head = t.head_rev;
        }
    }
    seen
}

/// ランダムな編集の列（足す・消す・動かす・引数・追記・有効と無効・出力・置き換え・仮の値・まとめ・区切り・取り消し・
/// やり直し）で、セッションと素朴な参照の実装の文書・番号・取り消しの可否・結果が、どの編集操作のあとでも同じ。
#[test]
fn matches_the_naive_model_on_random_sequences() {
    let seen = model_coverage(0..16, 220);
    // どの編集操作も、通る場合と拒否する場合を十分に回している（列の作り方が偏って照合が空回りしないように）
    let at_least = |key: &str, n: usize| {
        assert!(seen.get(key).copied().unwrap_or(0) >= n, "{key}: {seen:#?}");
    };
    for e in [
        "AddNode",
        "RemoveNode",
        "MoveNode",
        "InsertSubgraph",
        "RemoveSubgraph",
        "RewireNode",
        "AddInput",
        "SetEnabled",
        "SetParams",
        "SetParam",
        "AppendItems",
        "SetOutput",
        "Replace",
    ] {
        at_least(&format!("commit:{e}=ok"), 3);
        at_least(&format!("*:{e}=invalid"), 1);
    }
    at_least("commit:RemoveUnusedInputs=ok", 3);
    at_least("commit:RemoveUnusedInputs=noop", 1);
    at_least("commit:SetWorkingColorSpace=ok", 3);
    at_least("commit:SetWorkingColorSpace=noop", 1);
    for e in [
        "SetParam",
        "SetParams",
        "AddNode",
        "InsertSubgraph",
        "SetOutput",
    ] {
        at_least(&format!("*:{e}=limit"), 1);
    }
    at_least("burst:commit=merged", 10);
    at_least("burst:commit=collapsed", 3);
    at_least("burst:preview=merged", 5);
    at_least("burst:preview=collapsed", 2);
    at_least("*=noop", 20);
    at_least("preview:SetParam=ok", 10);
    at_least("commit_preview=ok", 5);
    at_least("undo=ok", 30);
    at_least("redo=ok", 10);
}

/// 同じ照合を長く回す（ふだんは回さない：`cargo test --release -p kura-engine-tests --test suite session:: -- --ignored`）。
#[test]
#[ignore]
fn matches_the_naive_model_on_long_random_sequences() {
    model_coverage(1_000..1_400, 300);
}

/// E1：同じ列を 2 回適用すると、どの編集操作のあとでも同じ番号・同じキー・同じ文書。
#[test]
fn same_sequence_gives_same_revs_keys_and_documents() {
    for seed in [11u64, 12] {
        let a = run_sequence(seed, 80, 1000);
        let b = run_sequence(seed, 80, 1000);
        assert_eq!(a, b);
    }
}

// ---------------------------------------------------------------------------------------------
// まとめ方
// ---------------------------------------------------------------------------------------------

/// Merge：同じキー（ノードと引数の名前）の続く変更は 1 操作。別のキー・Step・seal・undo・redo・Replace で区切る。
#[test]
fn merge_folds_one_key_and_breaks_on_others() {
    let engine = Engine::new().unwrap();
    let mut s = open(&sample());
    let crop = |x: i64| set_param(1, "rect", json!({ "x": x, "y": 1, "w": 6, "h": 6 }));
    let c1 = s.commit(&engine, crop(2), CommitMode::Merge).unwrap();
    let c2 = s.commit(&engine, crop(3), CommitMode::Merge).unwrap();
    let c3 = s.commit(&engine, crop(4), CommitMode::Merge).unwrap();
    assert!(!c1.merged && c2.merged && c3.merged);
    assert!(c1.rev < c2.rev && c2.rev < c3.rev);
    assert_eq!(s.history_len(), 2);
    // まとめた編集操作は新しい番号になり、古い番号は引けない
    assert!(s.snapshot(c1.rev).is_none());
    // 別のキー（同じノードの別の引数）は新しい編集操作
    let other = s
        .commit(&engine, set_param(1, "x", json!(1)), CommitMode::Merge)
        .unwrap();
    assert!(!other.merged);
    assert_eq!(s.history_len(), 3);
    // seal のあとは新しい編集操作
    s.seal();
    let after_seal = s
        .commit(&engine, set_param(1, "x", json!(2)), CommitMode::Merge)
        .unwrap();
    assert!(!after_seal.merged);
    assert_eq!(s.history_len(), 4);
    // Step のあとは新しい編集操作
    s.commit(&engine, set_param(1, "x", json!(3)), CommitMode::Step)
        .unwrap();
    let after_step = s
        .commit(&engine, set_param(1, "x", json!(4)), CommitMode::Merge)
        .unwrap();
    assert!(!after_step.merged);
    // undo・redo のあとは新しい編集操作
    let before = s.history_len();
    s.undo();
    s.redo();
    let after_redo = s
        .commit(&engine, set_param(1, "x", json!(5)), CommitMode::Merge)
        .unwrap();
    assert!(!after_redo.merged);
    assert_eq!(s.history_len(), before + 1);
    // Replace は区切る
    s.commit(
        &engine,
        Edit::Replace { graph: sample() },
        CommitMode::Merge,
    )
    .unwrap();
    let after_replace = s
        .commit(&engine, set_param(1, "x", json!(6)), CommitMode::Merge)
        .unwrap();
    assert!(!after_replace.merged);
    // SetParams のキーはノード
    let p1 = s
        .commit(
            &engine,
            Edit::SetParams {
                node: NodeId(2),
                params: json!({ "axis": "vertical" }),
            },
            CommitMode::Merge,
        )
        .unwrap();
    let p2 = s
        .commit(
            &engine,
            Edit::SetParams {
                node: NodeId(2),
                params: json!({ "axis": "horizontal", "x": 1 }),
            },
            CommitMode::Merge,
        )
        .unwrap();
    assert!(!p1.merged && p2.merged);
}

/// 仮の値をノードの引数の編集操作としてまとめる API（`merge_preview_as_params`。M13 段 4）：外したノードを引数ごと有効に戻す
/// Replace の仮の値を Merge で確定すると、続く同じノードの SetParams の Merge がその編集操作にまとまり、取り消し 1 回で外した
/// 文書に戻る。API を使わない Replace は今までどおり区切る。
#[test]
fn a_provisional_replace_can_merge_as_params() {
    let engine = Engine::new().unwrap();
    for keyed in [true, false] {
        let mut s = open(&sample());
        s.commit(
            &engine,
            Edit::SetEnabled {
                node: NodeId(2),
                enabled: false,
            },
            CommitMode::Step,
        )
        .unwrap();
        let disabled = snap_json(s.head());
        let len = s.history_len();
        let mut g = s.head().to_graph();
        let n = g.nodes.iter_mut().find(|n| n.id == NodeId(2)).unwrap();
        n.enabled = true;
        n.params = json!({ "axis": "vertical" });
        s.preview(&engine, Edit::Replace { graph: g }).unwrap();
        if keyed {
            s.merge_preview_as_params(NodeId(2));
        }
        let first = s.commit_preview(CommitMode::Merge).unwrap();
        assert!(!first.merged);
        let next = s
            .commit(
                &engine,
                Edit::SetParams {
                    node: NodeId(2),
                    params: json!({ "axis": "horizontal" }),
                },
                CommitMode::Merge,
            )
            .unwrap();
        assert_eq!(next.merged, keyed);
        assert_eq!(s.history_len(), len + if keyed { 1 } else { 2 });
        s.undo();
        assert_eq!(snap_json(s.head()) == disabled, keyed, "{keyed}");
    }
    // 仮の値がなければ何もしない
    let mut s = open(&sample());
    s.merge_preview_as_params(NodeId(2));
    assert!(!s.is_provisional());
}

/// まとめている編集操作で値を元に戻すと、その編集操作が消える（取り消すものがなくなる）。
#[test]
fn returning_the_value_removes_the_step() {
    let engine = Engine::new().unwrap();
    let g = sample();
    let mut s = open(&g);
    let r0 = s.head_rev();
    s.commit(
        &engine,
        set_param(2, "axis", json!("vertical")),
        CommitMode::Merge,
    )
    .unwrap();
    assert!(s.can_undo());
    let back = s
        .commit(
            &engine,
            set_param(2, "axis", json!("horizontal")),
            CommitMode::Merge,
        )
        .unwrap();
    assert_eq!(
        back,
        Committed {
            rev: r0,
            created: None,
            created_input: None,
            merged: true,
            noop: false
        }
    );
    assert!(!s.can_undo());
    assert_eq!(s.history_len(), 1);
    assert_eq!(snap_json(s.head()), json_of(&g));
    // 消したあとの Merge は、土台の編集操作にまとめず新しい編集操作になる
    let again = s
        .commit(
            &engine,
            set_param(2, "axis", json!("vertical")),
            CommitMode::Merge,
        )
        .unwrap();
    assert!(!again.merged);
    assert_eq!(s.history_len(), 2);
}

/// まとめられない編集操作（足す・追記・有効と無効など）は、Merge を渡しても Step と同じ。
#[test]
fn unmergeable_edits_are_steps_even_with_merge() {
    let engine = Engine::new().unwrap();
    let mut s = open(&sample());
    for i in 0..3 {
        let c = s
            .commit(
                &engine,
                append(3, vec![json!({ "k": 10 + i })]),
                CommitMode::Merge,
            )
            .unwrap();
        assert!(!c.merged);
    }
    s.commit(
        &engine,
        Edit::SetEnabled {
            node: NodeId(2),
            enabled: false,
        },
        CommitMode::Merge,
    )
    .unwrap();
    assert_eq!(s.history_len(), 5);
}

/// 何も変えない commit は編集操作を追加せず、番号も変えない（16.0 と 16 のような書き方の違いも同じ内容）。
#[test]
fn noop_commits_do_not_add_steps() {
    let engine = Engine::new().unwrap();
    let mut s = open(&sample());
    let rev = s.rev();
    for e in [
        set_param(2, "axis", json!("horizontal")),
        set_param(1, "rect", json!({ "x": 1.0, "y": 1, "w": 6.0, "h": 6 })),
        Edit::SetEnabled {
            node: NodeId(1),
            enabled: true,
        },
        append(3, Vec::new()),
        Edit::MoveNode {
            node: NodeId(2),
            to: 1,
        },
        Edit::Replace { graph: sample() },
    ] {
        let c = s.commit(&engine, e.clone(), CommitMode::Step).unwrap();
        assert!(c.noop, "{e:?}");
        assert_eq!(c.rev, rev);
    }
    assert_eq!(s.history_len(), 1);
    assert!(!s.can_undo());
}

// ---------------------------------------------------------------------------------------------
// 仮の値と番号
// ---------------------------------------------------------------------------------------------

/// preview は履歴に入らず、次の preview で置き換わる。cancel でヘッドに戻る。commit は仮の値ではなくヘッドに適用される。
/// undo で仮の値は捨てられる。commit_preview は仮の値の番号で確定する。
#[test]
fn previews_stay_out_of_history() {
    let engine = Engine::new().unwrap();
    let g = sample();
    let mut s = open(&g);
    let head = s.head_rev();
    let p1 = s
        .preview(&engine, set_param(2, "axis", json!("vertical")))
        .unwrap();
    assert!(s.is_provisional() && p1 > head);
    assert_eq!(s.rev(), p1);
    assert_eq!(s.head_rev(), head);
    assert_eq!(s.history_len(), 1);
    assert!(!s.can_undo());
    // 次の preview はヘッドに適用され、前の仮の値を置き換える
    let p2 = s
        .preview(
            &engine,
            set_param(1, "rect", json!({ "x": 2, "y": 1, "w": 6, "h": 6 })),
        )
        .unwrap();
    assert!(p2 > p1);
    let doc = s.current().to_graph();
    assert_eq!(doc.nodes[1].params, json!({ "axis": "horizontal" }));
    // cancel でヘッドに戻る
    assert_eq!(s.cancel_preview(), Some(head));
    assert_eq!(s.cancel_preview(), None);
    assert!(!s.is_provisional());
    assert_eq!(snap_json(s.current()), json_of(&g));
    // commit はヘッドに適用され、仮の値を捨てる
    s.preview(&engine, set_param(2, "axis", json!("vertical")))
        .unwrap();
    let c = s
        .commit(
            &engine,
            set_param(1, "rect", json!({ "x": 3, "y": 1, "w": 6, "h": 6 })),
            CommitMode::Step,
        )
        .unwrap();
    assert!(!s.is_provisional());
    let doc = s.head().to_graph();
    assert_eq!(doc.nodes[1].params, json!({ "axis": "horizontal" }));
    assert_eq!(doc.nodes[0].params["rect"]["x"], json!(3));
    // commit_preview は仮の値の番号で確定する
    let p = s
        .preview(&engine, set_param(2, "axis", json!("vertical")))
        .unwrap();
    let cp = s.commit_preview(CommitMode::Step).unwrap();
    assert_eq!(cp.rev, p);
    assert!(!cp.noop);
    assert_eq!(s.head_rev(), p);
    // 仮の値がなければ何もしない
    assert!(s.commit_preview(CommitMode::Step).unwrap().noop);
    // undo で仮の値は捨てられる
    s.preview(&engine, set_param(2, "axis", json!("horizontal")))
        .unwrap();
    assert_eq!(s.undo(), Some(c.rev));
    assert!(!s.is_provisional());
    // 何も変えない preview は仮の値を出さない
    assert_eq!(
        s.preview(&engine, set_param(2, "axis", json!("horizontal")))
            .unwrap(),
        s.head_rev()
    );
    assert!(!s.is_provisional());
    // 足すノードの preview は、確定したときに ID を返す
    s.preview(
        &engine,
        Edit::AddNode {
            at: 0,
            op: "image.flip".into(),
            v: 1,
            params: json!({ "axis": "vertical" }),
            seed: None,
            extra_inputs: Vec::new(),
        },
    )
    .unwrap();
    let added = s.commit_preview(CommitMode::Step).unwrap();
    assert_eq!(added.created, Some(NodeId(4)));
}

/// 番号は commit・preview で単調に増え、undo・redo は戻った先の編集操作の番号を返す。捨てた仮の値は 4 つまで引ける。
#[test]
fn revs_are_monotonic_and_undo_returns_the_target_rev() {
    let engine = Engine::new().unwrap();
    let mut s = open(&sample());
    let r0 = s.rev();
    let r1 = s
        .commit(&engine, set_param(1, "x", json!(1)), CommitMode::Step)
        .unwrap()
        .rev;
    let r2 = s
        .commit(&engine, set_param(1, "x", json!(2)), CommitMode::Step)
        .unwrap()
        .rev;
    assert!(r0 < r1 && r1 < r2);
    assert_eq!(s.undo(), Some(r1));
    assert_eq!(s.undo(), Some(r0));
    assert_eq!(s.undo(), None);
    assert_eq!(s.redo(), Some(r1));
    assert_eq!(s.redo(), Some(r2));
    assert_eq!(s.redo(), None);
    // 捨てた仮の値は直前の 4 つまで引ける
    let previews: Vec<Rev> = (0..6)
        .map(|i| {
            s.preview(&engine, set_param(1, "x", json!(10 + i)))
                .unwrap()
        })
        .collect();
    assert!(previews.windows(2).all(|w| w[0] < w[1] && w[0] > r2));
    s.cancel_preview();
    for (i, rev) in previews.iter().enumerate() {
        assert_eq!(s.snapshot(*rev).is_some(), i >= 2, "{i}");
    }
    let doc = s.snapshot(previews[5]).unwrap().to_graph();
    assert_eq!(doc.nodes[0].params["x"], json!(15));
    // 新しい commit で redo のブランチを切ると、切った編集操作の番号は引けない
    s.undo();
    s.commit(&engine, set_param(1, "x", json!(99)), CommitMode::Step)
        .unwrap();
    assert!(s.snapshot(r2).is_none());
    assert!(s.snapshot(r1).is_some());
}

/// 保存のフラグ：戻って進めば、保存したヘッドと同じなので汚れていない。
#[test]
fn saved_mark_follows_the_head_rev() {
    let engine = Engine::new().unwrap();
    let mut s = open(&sample());
    assert!(!s.is_dirty());
    s.commit(&engine, set_param(1, "x", json!(1)), CommitMode::Step)
        .unwrap();
    assert!(s.is_dirty());
    s.mark_saved();
    assert!(!s.is_dirty());
    s.undo();
    assert!(s.is_dirty());
    s.redo();
    assert!(!s.is_dirty());
    assert_eq!(s.base(), Digest([1; 32]));
}

// ---------------------------------------------------------------------------------------------
// 履歴の上限
// ---------------------------------------------------------------------------------------------

/// 編集操作の数の上限：古い編集操作から捨て、カーソルは土台より前にならない。
#[test]
fn step_limit_drops_the_oldest_steps() {
    let engine = Engine::new().unwrap();
    let limits = HistoryLimits {
        max_steps: 3,
        max_bytes: u64::MAX,
    };
    let mut s = EditSession::open(&engine, &sample(), Digest([0; 32]), limits).unwrap();
    let revs: Vec<Rev> = (0..6)
        .map(|i| {
            s.commit(&engine, set_param(1, "x", json!(i)), CommitMode::Step)
                .unwrap()
                .rev
        })
        .collect();
    assert_eq!(s.history_len(), 4);
    let mut back = Vec::new();
    while let Some(r) = s.undo() {
        back.push(r);
    }
    assert_eq!(back, vec![revs[4], revs[3], revs[2]]);
    assert_eq!(s.head().to_graph().nodes[0].params["x"], json!(2));
    assert!(s.snapshot(revs[1]).is_none());
}

/// バイトの上限：大きな編集操作（Replace）で効き、古い編集操作から捨てる。数え方は編集操作を追加するたびに増え、捨てると減る。
#[test]
fn byte_limit_drops_the_oldest_steps() {
    let engine = Engine::new().unwrap();
    let big = |c: char| {
        chain(&[(
            "image.flip",
            json!({ "axis": "horizontal", "pad": c.to_string().repeat(1 << 20) }),
        )])
    };
    let limits = HistoryLimits {
        max_steps: 1000,
        max_bytes: 3 << 20,
    };
    let mut s = EditSession::open(&engine, &sample(), Digest([0; 32]), limits).unwrap();
    let start = s.history_bytes();
    assert_eq!(start, s.head().encoded_len() as u64);
    let mut last = start;
    // 小さな編集操作は少しずつ増える
    for i in 0..3 {
        s.commit(&engine, set_param(1, "x", json!(i)), CommitMode::Step)
            .unwrap();
        assert!(s.history_bytes() > last);
        last = s.history_bytes();
    }
    for (i, c) in ['a', 'b', 'c', 'd', 'e'].into_iter().enumerate() {
        s.commit(&engine, Edit::Replace { graph: big(c) }, CommitMode::Step)
            .unwrap();
        assert!(s.history_bytes() <= limits.max_bytes, "{i}");
    }
    // 1 MiB の編集操作は 2 つまでしか残らない（3 つ目を足すと 3 MiB を超える）
    assert_eq!(s.history_len(), 2);
    assert!(s.can_undo());
    s.undo();
    assert!(!s.can_undo());
    assert!(
        s.head().to_graph().nodes[0].params["pad"]
            .as_str()
            .unwrap()
            .starts_with('d')
    );
    // 1 操作で上限を超えるなら、今の編集操作だけが残る
    let tiny = HistoryLimits {
        max_steps: 1000,
        max_bytes: 1 << 20,
    };
    let mut t = EditSession::open(&engine, &sample(), Digest([0; 32]), tiny).unwrap();
    t.commit(&engine, Edit::Replace { graph: big('z') }, CommitMode::Step)
        .unwrap();
    assert_eq!(t.history_len(), 1);
    assert!(!t.can_undo());
}

/// 追記の編集操作のバイトは、足した要素とコピーした切れ目の範囲だけ（文書全体ではない）。
#[test]
fn append_steps_count_only_what_they_add() {
    let engine = Engine::new().unwrap();
    let items: Vec<J> = (0..1000)
        .map(|i| json!({ "k": i, "pad": "p".repeat(100) }))
        .collect();
    let g = chain(&[("paint.actions", json!({ "actions": items }))]);
    let mut s = open(&g);
    let before = s.history_bytes();
    let item = json!({ "k": 5000, "pad": "q".repeat(100) });
    let item_len = serde_json::to_vec(&item).unwrap().len() as u64;
    s.commit(&engine, append(1, vec![item]), CommitMode::Step)
        .unwrap();
    let added = s.history_bytes() - before;
    assert!(added >= item_len, "{added}");
    // 切れ目の列（16 個）・コピーした最後の切れ目（41 個）・ノードの枠の部分を足しても、文書（約 120 KB）よりずっと小さい
    assert!(added < 2_000, "{added}");
}

// ---------------------------------------------------------------------------------------------
// 構造の編集操作
// ---------------------------------------------------------------------------------------------

/// 線形の列での足す・消す・動かす：つなぎ直しと出力の from が正しく、next_id を使い回さない。
#[test]
fn structure_edits_rewire_linear_chains() {
    let engine = Engine::new().unwrap();
    let mut s = open(&sample());
    let add = |at: usize, seed: Option<u64>| Edit::AddNode {
        at,
        op: "image.flip".into(),
        v: 1,
        params: json!({ "axis": "vertical" }),
        seed,
        extra_inputs: vec![PortRef::Input { id: InputId(1) }],
    };
    let a = s.commit(&engine, add(1, None), CommitMode::Step).unwrap();
    assert_eq!(a.created, Some(NodeId(4)));
    let g = s.head().to_graph();
    assert_eq!(
        node_ids(&g),
        vec![NodeId(1), NodeId(4), NodeId(2), NodeId(3)]
    );
    assert_eq!(
        g.nodes[1].inputs,
        vec![
            PortRef::Node { id: NodeId(1) },
            PortRef::Input { id: InputId(1) }
        ]
    );
    assert_eq!(g.nodes[2].inputs, vec![PortRef::Node { id: NodeId(4) }]);
    // シードを渡さなければ ID の値
    assert_eq!(g.nodes[1].seed, 4);
    assert_eq!(g.next_id, 5);
    // 末尾に足すと出力 0 がつながる
    let b = s
        .commit(&engine, add(4, Some(77)), CommitMode::Step)
        .unwrap();
    let g = s.head().to_graph();
    assert_eq!(
        g.outputs[0].from,
        PortRef::Node {
            id: b.created.unwrap()
        }
    );
    assert_eq!(g.nodes[4].seed, 77);
    // 先頭のノードを消すと、次のノードが入力 0 を読む
    s.commit(
        &engine,
        Edit::RemoveNode { node: NodeId(1) },
        CommitMode::Step,
    )
    .unwrap();
    let g = s.head().to_graph();
    assert_eq!(g.nodes[0].id, NodeId(4));
    assert_eq!(g.nodes[0].inputs[0], PortRef::Input { id: InputId(0) });
    // 最後のノードを消すと、出力 0 が前のノードにつながる
    s.commit(
        &engine,
        Edit::RemoveNode { node: NodeId(5) },
        CommitMode::Step,
    )
    .unwrap();
    let g = s.head().to_graph();
    assert_eq!(g.outputs[0].from, PortRef::Node { id: NodeId(3) });
    // 消した ID は使い回さない
    let c = s.commit(&engine, add(0, None), CommitMode::Step).unwrap();
    assert_eq!(c.created, Some(NodeId(6)));
    // 動かす：先頭のノードを末尾へ
    s.commit(
        &engine,
        Edit::MoveNode {
            node: NodeId(6),
            to: 3,
        },
        CommitMode::Step,
    )
    .unwrap();
    let g = s.head().to_graph();
    assert_eq!(
        node_ids(&g),
        vec![NodeId(4), NodeId(2), NodeId(3), NodeId(6)]
    );
    assert_eq!(g.nodes[0].inputs[0], PortRef::Input { id: InputId(0) });
    assert_eq!(g.nodes[3].inputs[0], PortRef::Node { id: NodeId(3) });
    assert_eq!(g.outputs[0].from, PortRef::Node { id: NodeId(6) });
    assert!(g.check_structure(100).is_empty());
    // 全部消すと、出力 0 は入力 0
    for id in [4, 2, 3, 6] {
        s.commit(
            &engine,
            Edit::RemoveNode { node: NodeId(id) },
            CommitMode::Step,
        )
        .unwrap();
    }
    let g = s.head().to_graph();
    assert!(g.nodes.is_empty());
    assert_eq!(g.outputs[0].from, PortRef::Input { id: InputId(0) });
    assert_eq!(g.next_id, 7);
}

/// メインチェーンに入力を持たない文書・メインチェーン外のノード・参照されているノードの削除・循環を生む移動は拒否し、状態を変えない。
/// 引数と有効・無効の編集操作は、どの文書でも受け付ける（M20 段 5：ブランチのある文書でもメインチェーンに対する 3 操作は互換動作する）。
#[test]
fn structure_edits_refuse_nonlinear_documents_and_referenced_nodes() {
    let engine = Engine::new().unwrap();
    // 0 入力の `image.blank` がメインチェーンのルートにある文書（M22 段 3 レイヤー展開文書）：
    // `image.blank` 自体（NodeId(1)）は起点扱いなので RemoveNode / MoveNode は BadGraph で保護され、
    // その上のメインチェーンノード（NodeId(2)）への AddNode / MoveNode / RemoveNode は動作する。
    let mut g = Graph::new_single();
    g.nodes.push(kura_engine::Node {
        id: NodeId(1),
        op: "image.blank".into(),
        v: 1,
        params: json!({ "width": 8, "height": 8, "format": "rgba8" }),
        inputs: Vec::new(),
        seed: 1,
        enabled: true,
        meta: None,
    });
    g.nodes.push(kura_engine::Node {
        id: NodeId(2),
        op: "image.flip".into(),
        v: 1,
        params: json!({ "axis": "horizontal" }),
        inputs: vec![PortRef::Node { id: NodeId(1) }],
        seed: 2,
        enabled: true,
        meta: None,
    });
    g.outputs[0].from = PortRef::Node { id: NodeId(2) };
    g.next_id = 3;
    let mut s = open(&g);
    for e in [
        Edit::RemoveNode { node: NodeId(1) },
        Edit::MoveNode {
            node: NodeId(1),
            to: 0,
        },
    ] {
        let err = s.commit(&engine, e.clone(), CommitMode::Step).unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{e:?}");
    }
    // `image.blank` 以外の 0 入力ノード（入力欠落した通常操作）がルートにある文書は入力・キャンバス起点のどちらでもないため 3 操作を拒否する
    let mut g_non_blank = g.clone();
    g_non_blank.nodes[0].op = "image.flip".into();
    g_non_blank.nodes[0].params = json!({ "axis": "horizontal" });
    let mut s_nb = open(&g_non_blank);
    let before_nb = snap_json(s_nb.head());
    for e in [
        Edit::RemoveNode { node: NodeId(2) },
        Edit::MoveNode {
            node: NodeId(2),
            to: 0,
        },
        Edit::AddNode {
            at: 0,
            op: "image.flip".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: Vec::new(),
        },
    ] {
        let err = s_nb
            .commit(&engine, e.clone(), CommitMode::Step)
            .unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{e:?}");
    }
    s_nb.commit(
        &engine,
        set_param(2, "axis", json!("vertical")),
        CommitMode::Step,
    )
    .unwrap();
    s_nb.commit(
        &engine,
        Edit::SetEnabled {
            node: NodeId(2),
            enabled: false,
        },
        CommitMode::Step,
    )
    .unwrap();
    assert_ne!(snap_json(s_nb.head()), before_nb);
    // メインチェーン外（未到達・ブランチ）のノードは RemoveNode / MoveNode で触れない
    let mut g_branch = sample();
    g_branch.nodes[1].inputs[0] = PortRef::Input { id: InputId(0) };
    let mut sb = open(&g_branch);
    for e in [
        Edit::RemoveNode { node: NodeId(1) },
        Edit::MoveNode {
            node: NodeId(1),
            to: 0,
        },
    ] {
        let err = sb.commit(&engine, e.clone(), CommitMode::Step).unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{e:?}");
    }
    // 2 つ目からの入力で参照されているノード
    let mut s = open(&sample());
    s.commit(
        &engine,
        Edit::AddNode {
            at: 3,
            op: "image.flip".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: vec![PortRef::Node { id: NodeId(1) }],
        },
        CommitMode::Step,
    )
    .unwrap();
    let before = (snap_json(s.head()), s.rev(), s.history_len());
    for e in [
        Edit::RemoveNode { node: NodeId(1) },
        // 参照されているノードを、参照するノードより後ろへ動かす
        Edit::MoveNode {
            node: NodeId(1),
            to: 3,
        },
        Edit::MoveNode {
            node: NodeId(4),
            to: 0,
        },
        // 後ろのノード・ない入力を読む
        Edit::AddNode {
            at: 0,
            op: "image.flip".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: vec![PortRef::Node { id: NodeId(2) }],
        },
        Edit::AddNode {
            at: 0,
            op: "image.flip".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: vec![PortRef::Input { id: InputId(9) }],
        },
        Edit::AddNode {
            at: 9,
            op: "image.flip".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: Vec::new(),
        },
        Edit::MoveNode {
            node: NodeId(2),
            to: 4,
        },
        Edit::RemoveNode { node: NodeId(42) },
    ] {
        let err = s.commit(&engine, e.clone(), CommitMode::Step).unwrap_err();
        assert_eq!(invalid_code(&err), Some(IssueCode::BadGraph), "{e:?}");
        assert!(s.preview(&engine, e.clone()).is_err(), "{e:?}");
        assert_eq!((snap_json(s.head()), s.rev(), s.history_len()), before);
    }
    // ノードの数の上限
    let small = Engine::with_limits(Limits {
        max_nodes: 3,
        ..Limits::default()
    })
    .unwrap();
    let mut t =
        EditSession::open(&small, &sample(), Digest([0; 32]), HistoryLimits::default()).unwrap();
    let err = t
        .commit(
            &small,
            Edit::AddNode {
                at: 0,
                op: "image.flip".into(),
                v: 1,
                params: json!({}),
                seed: None,
                extra_inputs: Vec::new(),
            },
            CommitMode::Step,
        )
        .unwrap_err();
    assert_eq!(invalid_code(&err), Some(IssueCode::TooLarge));
}

// ---------------------------------------------------------------------------------------------
// 検証（E8・E25）
// ---------------------------------------------------------------------------------------------

/// 未対応の操作・新しすぎるバージョン（E8）、深すぎる入れ子・大きすぎる文書（E25）は拒否し、状態を変えない。
/// 入れ子は保存・読み込みと同じ数え方（上限ちょうどは受け付ける）。
#[test]
fn validation_refuses_and_keeps_state() {
    let engine = Engine::new().unwrap();
    let mut s = open(&sample());
    s.preview(&engine, set_param(1, "x", json!(5))).unwrap();
    let before = (
        snap_json(s.head()),
        snap_json(s.current()),
        s.rev(),
        s.history_len(),
    );
    let add = |op: &str, v: u16, params: J| Edit::AddNode {
        at: 0,
        op: op.into(),
        v,
        params,
        seed: None,
        extra_inputs: Vec::new(),
    };
    let cases: Vec<(Edit, &str, Option<IssueCode>)> = vec![
        (
            add("test.unknown", 1, json!({})),
            "invalid",
            Some(IssueCode::UnknownOp),
        ),
        (
            add("image.flip", 99, json!({})),
            "invalid",
            Some(IssueCode::UnknownVersion),
        ),
        (add("image.flip", 1, deep(MAX_DEPTH - 2)), "limit", None),
        (set_param(2, "axis", deep(MAX_DEPTH - 3)), "limit", None),
        (
            Edit::SetParams {
                node: NodeId(2),
                params: deep(MAX_DEPTH - 2),
            },
            "limit",
            None,
        ),
        (append(3, vec![deep(MAX_DEPTH - 4)]), "limit", None),
        (
            set_param(2, "pad", json!("a".repeat(MAX_DOC_BYTES))),
            "limit",
            None,
        ),
        (
            Edit::SetOutput {
                output: OutputId(0),
                format: FormatChoice::To {
                    format: "png".into(),
                    options: deep(MAX_DEPTH - 3),
                },
                quantize: None,
                expand: Expand::One,
            },
            "limit",
            None,
        ),
        (
            set_param(9, "axis", json!(1)),
            "invalid",
            Some(IssueCode::BadGraph),
        ),
        (
            Edit::SetOutput {
                output: OutputId(3),
                format: FormatChoice::Keep,
                quantize: None,
                expand: Expand::One,
            },
            "invalid",
            Some(IssueCode::BadGraph),
        ),
        // 追記できない引数・形
        (
            Edit::AppendItems {
                node: NodeId(2),
                field: "actions".into(),
                items: vec![json!(1)],
            },
            "invalid",
            None,
        ),
        (
            Edit::AppendItems {
                node: NodeId(3),
                field: "points".into(),
                items: vec![json!(1)],
            },
            "invalid",
            None,
        ),
        (
            Edit::Replace {
                graph: {
                    let mut g = sample();
                    g.schema = SCHEMA - 1;
                    g
                },
            },
            "invalid",
            None,
        ),
        (
            Edit::Replace {
                graph: {
                    let mut g = sample();
                    g.nodes[2].op = "test.unknown".into();
                    g
                },
            },
            "invalid",
            Some(IssueCode::UnknownOp),
        ),
        (
            Edit::Replace {
                graph: {
                    let mut g = sample();
                    g.nodes[0].inputs[0] = PortRef::Node { id: NodeId(3) };
                    g
                },
            },
            "invalid",
            Some(IssueCode::BadGraph),
        ),
    ];
    for (e, want, code) in cases {
        let err = s.commit(&engine, e.clone(), CommitMode::Step).unwrap_err();
        assert_eq!(kind(&err), want, "{e:?}");
        if code.is_some() {
            assert_eq!(invalid_code(&err), code, "{e:?}");
        }
        assert!(s.preview(&engine, e.clone()).is_err(), "{e:?}");
        assert_eq!(
            (
                snap_json(s.head()),
                snap_json(s.current()),
                s.rev(),
                s.history_len()
            ),
            before,
            "{e:?}"
        );
    }
    // 上限ちょうどの深さは受け付け、保存して読み直せる
    for e in [
        add("image.flip", 1, deep(MAX_DEPTH - 3)),
        set_param(2, "axis", deep(MAX_DEPTH - 4)),
        append(3, vec![deep(MAX_DEPTH - 5)]),
    ] {
        let c = s.commit(&engine, e.clone(), CommitMode::Step).unwrap();
        assert!(!c.noop);
        let bytes = s.head().to_canonical_json().unwrap();
        assert_eq!(
            engine.load(&bytes).unwrap().to_canonical_json().unwrap(),
            bytes
        );
    }
}

/// encoded_len は to_graph().encoded_len() と同じ（ランダムな追記・引数の変更・足す・消すのあとで）。
#[test]
fn encoded_len_matches_the_document() {
    let engine = Engine::new().unwrap();
    let mut r = determinism::rng(0xe1e1);
    let mut s = open(&sample());
    let mut sticky = None;
    for _ in 0..200 {
        let e = random_edit(&mut r, &s.head().to_graph(), &mut sticky);
        let _ = s.commit(&engine, e, CommitMode::Step);
        let g = s.head().to_graph();
        assert_eq!(s.head().encoded_len(), g.encoded_len().unwrap());
        assert_eq!(snap_json(s.head()), json_of(&g));
    }
}

// ---------------------------------------------------------------------------------------------
// 共有と違い
// ---------------------------------------------------------------------------------------------

/// 追記のあとも、ほかのノードと前の切れ目は共有したまま。diff は Appended{from} を返し、前の引数に足した要素を足すと
/// 新しい引数になる。引数を変えたノードは Changed、足した・消したノードは Added・Removed。
#[test]
fn appends_share_nodes_and_diff_reports_them() {
    let engine = Engine::new().unwrap();
    let items: Vec<J> = (0..130).map(|i| json!({ "k": i })).collect();
    let g = chain(&[
        ("image.flip", json!({ "axis": "vertical" })),
        ("paint.actions", json!({ "actions": items })),
        ("image.flip", json!({ "axis": "horizontal" })),
    ]);
    let mut s = open(&g);
    let mut r = determinism::rng(0xd1ff);
    for step in 0..30 {
        let old = s.head().clone();
        let n = 1 + below(&mut r, 70) as usize;
        let add: Vec<J> = (0..n).map(|i| json!({ "k": 1000 * step + i })).collect();
        s.commit(&engine, append(2, add.clone()), CommitMode::Step)
            .unwrap();
        let new = s.head().clone();
        assert!(new.shares_node(&old, NodeId(1)));
        assert!(new.shares_node(&old, NodeId(3)));
        assert!(!new.shares_node(&old, NodeId(2)));
        let d = new.diff(&old);
        let from = old.node(NodeId(2)).map(|v| match v.params {
            ParamsView::Log { log, .. } => log.len(),
            ParamsView::Json(_) => panic!("追記の配列のはず"),
        });
        assert_eq!(
            d.nodes,
            vec![
                (NodeId(1), NodeChange::Same),
                (
                    NodeId(2),
                    NodeChange::Appended {
                        field: "actions",
                        from: from.unwrap()
                    }
                ),
                (NodeId(3), NodeChange::Same),
            ]
        );
        assert!(!d.order_changed && !d.outputs_changed && !d.head_changed);
        // 前の切れ目は共有している
        let (ParamsView::Log { log: a, .. }, ParamsView::Log { log: b, .. }) = (
            old.node(NodeId(2)).unwrap().params,
            new.node(NodeId(2)).unwrap().params,
        ) else {
            panic!()
        };
        assert_eq!(b.shared_prefix(a), a.len());
        // 前の引数に足した要素を足すと、新しい引数
        let mut prev = old.node(NodeId(2)).unwrap().params.to_value();
        prev["actions"]
            .as_array_mut()
            .unwrap()
            .extend(b.iter_from(from.unwrap()).cloned());
        assert_eq!(prev, new.node(NodeId(2)).unwrap().params.to_value());
        assert_eq!(b.iter_from(from.unwrap()).cloned().collect::<Vec<_>>(), add);
    }
    // 引数の変更・足す・消す・動かす・出力
    let old = s.head().clone();
    s.commit(
        &engine,
        set_param(1, "axis", json!("horizontal")),
        CommitMode::Step,
    )
    .unwrap();
    let d = s.head().diff(&old);
    assert_eq!(d.nodes[0], (NodeId(1), NodeChange::Changed));
    assert_eq!(d.nodes[1], (NodeId(2), NodeChange::Same));
    let old = s.head().clone();
    s.commit(
        &engine,
        Edit::RemoveNode { node: NodeId(1) },
        CommitMode::Step,
    )
    .unwrap();
    s.commit(
        &engine,
        Edit::AddNode {
            at: 2,
            op: "image.flip".into(),
            v: 1,
            params: json!({}),
            seed: None,
            extra_inputs: Vec::new(),
        },
        CommitMode::Step,
    )
    .unwrap();
    let d = s.head().diff(&old);
    assert_eq!(
        d.nodes,
        vec![
            // 入力が変わった
            (NodeId(2), NodeChange::Changed),
            (NodeId(3), NodeChange::Same),
            (NodeId(4), NodeChange::Added),
            (NodeId(1), NodeChange::Removed),
        ]
    );
    assert!(d.order_changed && d.outputs_changed && !d.head_changed);
    // 内容が同じなら、作り直したスナップショットでも Same
    let again = open(&s.head().to_graph());
    let d = again.head().diff(s.head());
    assert!(d.nodes.iter().all(|(_, c)| *c == NodeChange::Same));
    assert!(!d.order_changed && !d.outputs_changed && !d.head_changed);
}

/// undo・redo は同じスナップショットに戻る（ノードを共有したまま）。
#[test]
fn undo_returns_the_same_shared_snapshot() {
    let engine = Engine::new().unwrap();
    let mut s = open(&sample());
    let first = s.head().clone();
    s.commit(
        &engine,
        append(3, vec![json!({ "k": 5 })]),
        CommitMode::Step,
    )
    .unwrap();
    let second = s.head().clone();
    s.undo();
    assert!(s.head().shares_node(&first, NodeId(3)));
    s.redo();
    assert!(s.head().shares_node(&second, NodeId(3)));
}

// ---------------------------------------------------------------------------------------------
// ノードのキー
// ---------------------------------------------------------------------------------------------

/// キーが等しいことと、（操作・バージョン・正規の引数・シード・有効か）の正規の JSON が等しいことは同値。16.0 と 16 は同じキー。
#[test]
fn node_keys_are_equal_iff_the_canonical_nodes_are() {
    let engine = Engine::new().unwrap();
    let params = [
        json!({ "axis": 16 }),
        json!({ "axis": 16.0 }),
        json!({ "axis": "vertical" }),
        json!({ "actions": [] }),
        json!({ "actions": [{ "k": 1 }] }),
        json!({ "actions": [{ "k": 1.0 }] }),
        json!({ "actions": [{ "k": 1 }, { "k": 2 }] }),
        json!({ "actions": [{ "k": 1 }], "x": 1 }),
        json!({}),
        J::Null,
    ];
    let mut nodes = Vec::new();
    for op in ["image.flip", "paint.actions"] {
        for p in &params {
            for seed in [0u64, 1] {
                for enabled in [true, false] {
                    nodes.push((op, p.clone(), seed, enabled));
                }
            }
        }
    }
    let mut g = Graph::new_single();
    for (op, p, seed, _) in &nodes {
        let v = engine.registry().current_version(op).unwrap();
        g.push_linear(op, v, p.clone(), *seed).unwrap();
    }
    for (n, (_, _, _, enabled)) in g.nodes.iter_mut().zip(&nodes) {
        n.enabled = *enabled;
    }
    let s = open(&g);
    let views: Vec<_> = s.head().nodes().collect();
    let canon = |n: &kura_engine::Node| {
        kura_engine::digest::canonical_json(&json!({
            "op": n.op, "v": n.v, "params": n.params, "seed": n.seed, "enabled": n.enabled
        }))
        .unwrap()
    };
    for (a, na) in views.iter().zip(&g.nodes) {
        assert_eq!(a.key, engine.registry().doc_node_key(na).unwrap());
        for (b, nb) in views.iter().zip(&g.nodes) {
            assert_eq!(a.key == b.key, canon(na) == canon(nb), "{na:?} {nb:?}");
        }
    }
    // 16.0 と 16、{"k":1.0} と {"k":1} は同じキー（操作ごとに 40 個、引数ごとに 4 個）
    assert_eq!(views[0].key, views[4].key);
    assert_eq!(views[40 + 16].key, views[40 + 20].key);
    assert_ne!(views[40 + 16].key, views[40 + 24].key);
}

/// 追記で作った連鎖・キーは、保存して開き直した文書から全体で作ったものと同じ。
#[test]
fn appended_chains_equal_chains_from_reopened_documents() {
    let engine = Engine::new().unwrap();
    let mut s = open(&chain(&[("paint.actions", json!({ "actions": [] }))]));
    let mut r = determinism::rng(0xc4a1);
    for step in 0..40 {
        let n = below(&mut r, 9) as usize;
        let items: Vec<J> = (0..n)
            .map(|i| json!({ "k": step * 10 + i, "f": 0.5 * i as f64, "w": 2.0 }))
            .collect();
        s.commit(&engine, append(1, items), CommitMode::Step)
            .unwrap();
        let bytes = s.head().to_canonical_json().unwrap();
        let again =
            EditSession::open_json(&engine, &bytes, Digest([0; 32]), HistoryLimits::default())
                .unwrap();
        let (a, b) = (
            s.head().node(NodeId(1)).unwrap(),
            again.head().node(NodeId(1)).unwrap(),
        );
        assert_eq!(a.key, b.key);
        assert_eq!(a.params_digest, b.params_digest);
        let (ParamsView::Log { log: la, .. }, ParamsView::Log { log: lb, .. }) =
            (a.params, b.params)
        else {
            panic!("追記の配列のはず")
        };
        assert_eq!(la.chain(), lb.chain());
        assert_eq!(la.len(), lb.len());
    }
}

/// 下書きの形式の代わり：ヘッドの文書（Graph・正規の JSON）と土台のバージョンから作り直すと、同じ文書・同じキー。仮の値は入らない。
/// 古いスキーマの文書は Engine::load で移す。新しすぎるスキーマ・壊れたバイト列はエラー（panic しない）。
#[test]
fn reopening_from_the_head_gives_the_same_document_and_keys() {
    let engine = Engine::new().unwrap();
    let mut r = determinism::rng(0x4e0b);
    let mut s = open(&sample());
    let mut sticky = None;
    for _ in 0..60 {
        let e = random_edit(&mut r, &s.head().to_graph(), &mut sticky);
        let _ = s.commit(&engine, e, CommitMode::Step);
    }
    if s.head().to_graph().nodes.is_empty() {
        s.commit(
            &engine,
            Edit::AddNode {
                at: 0,
                op: "image.flip".into(),
                v: 1,
                params: json!({ "axis": "horizontal" }),
                seed: Some(77),
                extra_inputs: Vec::new(),
            },
            CommitMode::Step,
        )
        .unwrap();
    }
    assert!(!s.head().to_graph().nodes.is_empty());
    s.preview(
        &engine,
        Edit::SetOutput {
            output: OutputId(0),
            format: FormatChoice::To {
                format: "png".into(),
                options: json!({ "x": 12345 }),
            },
            quantize: None,
            expand: Expand::One,
        },
    )
    .unwrap();
    assert!(s.is_provisional());
    let head = s.head().to_graph();
    let bytes = s.head().to_canonical_json().unwrap();
    let base = Digest([9; 32]);
    let a = EditSession::open(&engine, &head, base, HistoryLimits::default()).unwrap();
    let b = EditSession::open_json(&engine, &bytes, base, HistoryLimits::default()).unwrap();
    for t in [&a, &b] {
        assert_eq!(snap_json(t.head()), bytes);
        assert_eq!(t.base(), base);
        assert!(!t.can_undo() && !t.is_provisional());
        let keys: Vec<Digest> = t.head().nodes().map(|n| n.key).collect();
        assert_eq!(keys, s.head().nodes().map(|n| n.key).collect::<Vec<_>>());
        assert_eq!(t.head().digest().unwrap(), s.head().digest().unwrap());
    }
    // 古いスキーマ（rules のない 1）は移す
    let mut v: J = serde_json::from_slice(&bytes).unwrap();
    v.as_object_mut().unwrap().remove("rules");
    v["schema"] = json!(1);
    let old = EditSession::open_json(
        &engine,
        &serde_json::to_vec(&v).unwrap(),
        base,
        HistoryLimits::default(),
    )
    .unwrap();
    assert_eq!(snap_json(old.head()), bytes);
    // 今のスキーマでない Graph は open で拒否する（Engine::load で移してから）
    let mut g = head.clone();
    g.schema = SCHEMA - 1;
    assert!(EditSession::open(&engine, &g, base, HistoryLimits::default()).is_err());
    v["schema"] = json!(SCHEMA + 1);
    let err = EditSession::open_json(
        &engine,
        &serde_json::to_vec(&v).unwrap(),
        base,
        HistoryLimits::default(),
    )
    .err()
    .unwrap();
    assert_eq!(invalid_code(&err), Some(IssueCode::SchemaTooNew));
    // 壊れたバイト列
    for i in 0..200 {
        let mut broken = bytes.clone();
        let at = below(&mut r, broken.len() as u64) as usize;
        match i % 3 {
            0 => broken.truncate(at),
            1 => broken[at] = r.next_u32() as u8,
            _ => broken.insert(at, b'{'),
        }
        let _ = EditSession::open_json(&engine, &broken, base, HistoryLimits::default());
    }
}

// ---------------------------------------------------------------------------------------------
// 実行器とのつなぎ（段 10 では to_graph → compile）
// ---------------------------------------------------------------------------------------------

/// ブラシの追記・引数の変更・足すのあとのヘッドを to_graph して compile・render すると、同じ文書を素直に組んで描いたものと同じ。
#[test]
fn to_graph_compiles_and_renders_like_the_plain_document() {
    let engine = Engine::new().unwrap();
    let stroke = |x: i64, c: u8| {
        json!({
            "type": "stroke", "tool": "pen", "color": { "rgba": [c, 10, 200, 255] }, "blend": "over",
            "brush": { "shape": "circle", "size": 2 }, "pixelPerfect": false, "frame": 0,
            "points": kura_engine::paint::PointList(vec![
                kura_engine::geom::IPoint { x, y: 1 },
                kura_engine::geom::IPoint { x: x + 5, y: 9 },
            ])
        })
    };
    let g = chain(&[
        ("image.flip", json!({ "axis": "horizontal" })),
        ("paint.actions", json!({ "actions": [stroke(1, 50)] })),
    ]);
    let mut s = open(&g);
    let mut plain = g.clone();
    for i in 0..5 {
        s.commit(
            &engine,
            append(2, vec![stroke(i * 3, 90 + i as u8)]),
            CommitMode::Step,
        )
        .unwrap();
        plain.nodes[1].params["actions"]
            .as_array_mut()
            .unwrap()
            .push(stroke(i * 3, 90 + i as u8));
    }
    s.commit(
        &engine,
        set_param(1, "axis", json!("vertical")),
        CommitMode::Step,
    )
    .unwrap();
    plain.nodes[0].params = json!({ "axis": "vertical" });
    let input = InputGen::Checker {
        w: 32,
        h: 24,
        fmt: PixelFormat::Rgba8,
        cell: 4,
    }
    .generate()
    .unwrap();
    let shapes = BTreeMap::from([(InputId(0), input.shape()), (InputId(1), input.shape())]);
    let values = BTreeMap::from([
        (
            InputId(0),
            InputValue {
                value: input.clone(),
                source: Digest([5; 32]),
            },
        ),
        (
            InputId(1),
            InputValue {
                value: input.clone(),
                source: Digest([6; 32]),
            },
        ),
    ]);
    let render = |g: &Graph| {
        let plan = engine.compile(g, &shapes).unwrap();
        engine.render(&plan, &values, &NoMonitor).unwrap().outputs[0].digest
    };
    assert_eq!(render(&s.head().to_graph()), render(&plain));
    assert_eq!(snap_json(s.head()), json_of(&plain));
}

// ---------------------------------------------------------------------------------------------
// 移行するバージョン（実装のない古いバージョン）のノード
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemsParams {
    #[serde(default)]
    items: Vec<J>,
}

impl OpParams for ItemsParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec("items", ParamKind::Strokes, Unit::None, json!([]))],
        }
    }
}

/// 試験用の操作（v2 が今のバージョン。v1 は実装がなく、引数をそのまま v2 へ移す。`bad` を含む要素は移せない）。
struct ItemsOp;

impl Op for ItemsOp {
    const ID: &'static str = "test.items";
    const VERSION: u16 = 2;
    type Params = ItemsParams;
    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "image",
                accepts: &[ValueKind::Image],
                optional: false,
            }],
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Map,
        }
    }
    fn infer(_: &ItemsParams, inputs: &[Shape], _: &InferCx<'_>) -> Result<Inferred, Issues> {
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: 0,
        })
    }
    fn apply(
        _: &ItemsParams,
        inputs: &[&Value],
        _: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        Ok(Applied::value(inputs[0].clone()))
    }
    fn migrate(from: u16, raw: J) -> Result<J, String> {
        if from == 1 && !raw.to_string().contains("bad") {
            Ok(raw)
        } else {
            Err("移せない".into())
        }
    }
    fn examples() -> Vec<Example<ItemsParams>> {
        Vec::new()
    }
}

/// 実装のない古いバージョンのノードも、`resolve` が使う実装の記述で追記の配列になる。引数の編集操作（追記を含む）を確定すると、ノードは
/// 今のバージョンと移した正規の引数に上がり（結果は同じ。docs/editing.md §8.4。M18 段 4）、キーは Registry::doc_node_key と同じ。
/// 古いバージョンを指して足したノードも今のバージョンになる。今のバージョンになったあとの追記は、追記の変更として出る。
#[test]
fn migrated_nodes_use_the_resolved_schema() {
    let mut registry = kura_engine::ops::registry().unwrap();
    registry.add_current::<ItemsOp>().unwrap();
    let engine = Engine::with_registry(registry, Limits::default());
    assert_eq!(
        engine.registry().append_field("test.items", 1),
        Some("items")
    );
    assert_eq!(
        engine.registry().append_field("test.items", 2),
        Some("items")
    );
    assert_eq!(engine.registry().append_field("test.items", 3), None);
    let mut g = Graph::new_single();
    g.push_linear("test.items", 1, json!({ "items": [1, 2] }), 0)
        .unwrap();
    let mut s = EditSession::open(&engine, &g, Digest([0; 32]), HistoryLimits::default()).unwrap();
    let append = |items: Vec<J>| Edit::AppendItems {
        node: NodeId(1),
        field: "items".into(),
        items,
    };
    let old = s.head().clone();
    s.commit(&engine, append(vec![json!(3)]), CommitMode::Step)
        .unwrap();
    assert_eq!(
        s.head().diff(&old).nodes,
        vec![(NodeId(1), NodeChange::Changed)]
    );
    let doc = s.head().to_graph();
    assert_eq!(doc.nodes[0].v, 2);
    assert_eq!(doc.nodes[0].params, json!({ "items": [1, 2, 3] }));
    assert_eq!(
        s.head().node(NodeId(1)).unwrap().key,
        engine.registry().doc_node_key(&doc.nodes[0]).unwrap()
    );
    // 今のバージョンになったので、続く追記は追記の変更（移す確認も通らない）
    let old = s.head().clone();
    s.commit(&engine, append(vec![json!("bad")]), CommitMode::Step)
        .unwrap();
    assert_eq!(
        s.head().diff(&old).nodes,
        vec![(
            NodeId(1),
            NodeChange::Appended {
                field: "items",
                from: 3
            }
        )]
    );
    // 古いバージョンを指して足しても今のバージョン
    s.commit(
        &engine,
        Edit::AddNode {
            at: 1,
            op: "test.items".into(),
            v: 1,
            params: json!({ "items": [5] }),
            seed: None,
            extra_inputs: Vec::new(),
        },
        CommitMode::Step,
    )
    .unwrap();
    let doc = s.head().to_graph();
    assert_eq!(doc.nodes[1].v, 2);
    assert_eq!(doc.nodes[1].params, json!({ "items": [5] }));
    // 引数の編集操作でない編集操作（オン・オフ）はバージョンを変えない
    let mut g = Graph::new_single();
    g.push_linear("test.items", 1, json!({ "items": [1] }), 0)
        .unwrap();
    let mut s = EditSession::open(&engine, &g, Digest([0; 32]), HistoryLimits::default()).unwrap();
    s.commit(
        &engine,
        Edit::SetEnabled {
            node: NodeId(1),
            enabled: false,
        },
        CommitMode::Step,
    )
    .unwrap();
    assert_eq!(s.head().to_graph().nodes[0].v, 1);
}

/// セッションとスナップショットは、描くスレッドへ渡せる。
#[test]
fn sessions_and_snapshots_are_send_and_sync() {
    fn check<T: Send + Sync>() {}
    check::<EditSession>();
    check::<Snapshot>();
}

/// M21 段 3（E33・E71）：マスク付き調整ダイヤモンド・`mask.fill`・`mask.erase`・非単位共有ブランチを混ぜた
/// ランダム編集列（`AddNode`/`RemoveNode`/`MoveNode`/`InsertSubgraph`/`RemoveSubgraph`/`Undo`/`Redo`/`Preview`）で、
/// `EditSession` が素朴な参照モデル `Model` と 100% 一致することを確認する。
#[test]
fn m21_backbone_unit_random_sequences_match_model() {
    let engine = Engine::new().unwrap();
    let mut ok_add = 0usize;
    let mut ok_rm = 0usize;
    let mut ok_mv = 0usize;
    let mut rej_rm = 0usize;
    let mut rej_mv = 0usize;
    for seed in 0..12u64 {
        let mut r = determinism::rng(0x0021_3000 + seed);
        let start = chain(&[("adjust.exposure", json!({ "ev": 0.1 }))]);
        let mut s = EditSession::open(
            &engine,
            &start,
            Digest([3; 32]),
            HistoryLimits {
                max_steps: 200,
                max_bytes: u64::MAX,
            },
        )
        .unwrap();
        let mut m = Model::new(&start, 200);
        for step in 0..120 {
            let ctx = format!("m21 seed={seed} step={step}");
            let cur = m.head().clone();
            let backbone = model_backbone(&cur)
                .ok()
                .map(|(_, c)| c)
                .unwrap_or_default();
            let base = cur.outputs[0].from;
            let base_sg = match base {
                PortRef::Input { id } => SubgraphPort::Input { id },
                PortRef::Node { id } => SubgraphPort::Node { id },
            };
            let edit_opt: Option<Edit> = match below(&mut r, 14) {
                // マスク付き調整ダイヤモンド（layer.blend + adjust + mask.shape + mask.refine）を末尾挿入
                0 | 1 => Some(Edit::InsertSubgraph {
                    nodes: vec![
                        SubgraphNode {
                            op: "adjust.tone".into(),
                            v: 1,
                            params: json!({ "contrast": 15.0 }),
                            inputs: vec![base_sg],
                            seed: None,
                            enabled: true,
                        },
                        SubgraphNode {
                            op: "mask.shape".into(),
                            v: 1,
                            params: json!({
                                "kind": "rect",
                                "rect": { "x": 0, "y": 0, "w": 2048, "h": 2048 },
                                "antialias": true,
                                "format": "gray8"
                            }),
                            inputs: vec![base_sg],
                            seed: None,
                            enabled: true,
                        },
                        SubgraphNode {
                            op: "mask.refine".into(),
                            v: 1,
                            params: json!({ "morph": 0, "feather": 1.0, "invert": false }),
                            inputs: vec![SubgraphPort::New { index: 1 }],
                            seed: None,
                            enabled: true,
                        },
                        SubgraphNode {
                            op: "layer.blend".into(),
                            v: 1,
                            params: json!({ "mode": "normal", "opacity": 0.8 }),
                            inputs: vec![
                                base_sg,
                                SubgraphPort::New { index: 0 },
                                SubgraphPort::New { index: 2 },
                            ],
                            seed: None,
                            enabled: true,
                        },
                    ],
                    splice: Some(SubgraphSplice::Output {
                        output: OutputId(0),
                        new_index: 3,
                    }),
                }),
                // mask.fill / mask.erase 単位（color_range ブランチ）
                2 | 3 => {
                    let is_fill = chance(&mut r, 50);
                    Some(Edit::InsertSubgraph {
                        nodes: vec![
                            SubgraphNode {
                                op: "mask.color_range".into(),
                                v: 1,
                                params: json!({ "color": [120, 100, 80], "tolerance": 40, "softness": 10 }),
                                inputs: vec![base_sg],
                                seed: None,
                                enabled: true,
                            },
                            if is_fill {
                                SubgraphNode {
                                    op: "mask.fill".into(),
                                    v: 1,
                                    params: json!({ "color": [200, 40, 40, 255], "opacity": 0.6, "blend": "over" }),
                                    inputs: vec![base_sg, SubgraphPort::New { index: 0 }],
                                    seed: None,
                                    enabled: true,
                                }
                            } else {
                                SubgraphNode {
                                    op: "mask.erase".into(),
                                    v: 1,
                                    params: json!({ "opacity": 0.5 }),
                                    inputs: vec![base_sg, SubgraphPort::New { index: 0 }],
                                    seed: None,
                                    enabled: true,
                                }
                            },
                        ],
                        splice: Some(SubgraphSplice::Output {
                            output: OutputId(0),
                            new_index: 1,
                        }),
                    })
                }
                // 意図的な非単位共有ブランチ（古いメインチェーンノードを跨いで参照する layer.blend）
                4 if backbone.len() >= 2 => {
                    let old_id = backbone[below(&mut r, (backbone.len() - 1) as u64) as usize];
                    Some(Edit::InsertSubgraph {
                        nodes: vec![
                            SubgraphNode {
                                op: "adjust.exposure".into(),
                                v: 1,
                                params: json!({ "ev": -0.2 }),
                                inputs: vec![SubgraphPort::Node { id: old_id }],
                                seed: None,
                                enabled: true,
                            },
                            SubgraphNode {
                                op: "layer.blend".into(),
                                v: 1,
                                params: json!({ "mode": "normal", "opacity": 0.4 }),
                                inputs: vec![base_sg, SubgraphPort::New { index: 0 }],
                                seed: None,
                                enabled: true,
                            },
                        ],
                        splice: Some(SubgraphSplice::Output {
                            output: OutputId(0),
                            new_index: 1,
                        }),
                    })
                }
                // AddNode（メインチェーンの任意位置へ挿入）
                5 | 6 => Some(Edit::AddNode {
                    at: below(&mut r, backbone.len() as u64 + 1) as usize,
                    op: "adjust.invert".into(),
                    v: 1,
                    params: json!({}),
                    seed: None,
                    extra_inputs: Vec::new(),
                }),
                // RemoveNode（メインチェーン上の単位またはブランチノード）
                7 | 8 if !cur.nodes.is_empty() => {
                    let nid = if !backbone.is_empty() && chance(&mut r, 80) {
                        backbone[below(&mut r, backbone.len() as u64) as usize]
                    } else {
                        cur.nodes[below(&mut r, cur.nodes.len() as u64) as usize].id
                    };
                    Some(Edit::RemoveNode { node: nid })
                }
                // MoveNode（メインチェーン上の単位を別位置へ）
                9..=11 if !backbone.is_empty() => {
                    let nid = backbone[below(&mut r, backbone.len() as u64) as usize];
                    let to = below(&mut r, backbone.len() as u64) as usize;
                    Some(Edit::MoveNode { node: nid, to })
                }
                // Undo / Redo
                12 => {
                    assert_eq!(s.undo(), m.undo(), "{ctx}: undo");
                    None
                }
                _ => {
                    assert_eq!(s.redo(), m.redo(), "{ctx}: redo");
                    None
                }
            };
            if let Some(e) = edit_opt {
                if chance(&mut r, 25) {
                    let a = s.preview(&engine, e.clone()).map_err(|err| kind(&err));
                    let b = m.preview(&engine, &e).map_err(|err| kind(&err));
                    assert_eq!(a, b, "{ctx}: preview {e:?}");
                    if chance(&mut r, 50) {
                        assert_eq!(
                            s.commit_preview(CommitMode::Step).unwrap(),
                            m.commit_preview(CommitMode::Step),
                            "{ctx}: commit_preview"
                        );
                    } else {
                        assert_eq!(s.cancel_preview(), m.cancel(), "{ctx}: cancel_preview");
                    }
                } else {
                    let a = s
                        .commit(&engine, e.clone(), CommitMode::Step)
                        .map_err(|err| kind(&err));
                    let b = m
                        .commit(&engine, &e, CommitMode::Step)
                        .map_err(|err| kind(&err));
                    assert_eq!(a, b, "{ctx}: commit {e:?}");
                    match (&e, &a) {
                        (Edit::AddNode { .. }, Ok(c)) if !c.noop => ok_add += 1,
                        (Edit::RemoveNode { .. }, Ok(c)) if !c.noop => ok_rm += 1,
                        (Edit::RemoveNode { .. }, Err(_)) => rej_rm += 1,
                        (Edit::MoveNode { .. }, Ok(c)) if !c.noop => ok_mv += 1,
                        (Edit::MoveNode { .. }, Err(_)) => rej_mv += 1,
                        _ => {}
                    }
                }
            }
            assert_eq!(snap_json(s.current()), json_of(m.current()), "{ctx}");
            assert_eq!(snap_json(s.head()), json_of(m.head()), "{ctx}");
            assert_eq!((s.rev(), s.head_rev()), (m.rev(), m.head_rev()), "{ctx}");
            check_invariants(&engine, &s);
        }
    }
    assert!(ok_add >= 20, "ok_add={ok_add}");
    assert!(ok_rm >= 20, "ok_rm={ok_rm}");
    assert!(ok_mv >= 20, "ok_mv={ok_mv}");
    assert!(rej_rm >= 5, "rej_rm={rej_rm}");
    assert!(rej_mv >= 5, "rej_mv={rej_mv}");
}

/// M23 段 3（E78・§23.5）：`EditSession::preview_continue_if` の厳密不変条件。
/// - `created` / `created_input` 引き継ぎ（`prev.or(out)`）
/// - `provisional.merge == None` 固定（別操作 `Merge` と誤合体しない）
/// - `same_content(head)` で仮値消去＆`head_rev` 返却
/// - `edit`／`check` 失敗時は前の仮値を無傷維持
/// - `cancel_preview` 0 汚染取消・`commit_preview(Step)` 1 回の Undo
#[test]
fn preview_continue_if_invariants() {
    let engine = Engine::new().unwrap();
    let base = Graph::new_single();
    let mut s = open(&base);
    let head0 = s.head_rev();

    // 1. AddInput → AddNode → AppendItems の連続 preview_continue_if で created / created_input 両方を引き継ぐ
    let (r1, tag1) = s
        .preview_continue_if(
            &engine,
            Edit::AddInput {
                role: InputRole::Fixed {
                    hash: Digest([9; 32]),
                },
                decode: DecodeOptions::default(),
                reuse_existing: false,
                promote_working_color_space: None,
            },
            |snap| Ok::<usize, EngineError>(snap.inputs().len()),
        )
        .unwrap();
    assert_eq!(tag1, 2);
    assert!(s.is_provisional());

    let (r2, created_node) = s
        .preview_continue_if(
            &engine,
            Edit::AddNode {
                at: 0,
                op: "paint.actions".into(),
                v: 2,
                params: json!({ "actions": [{ "k": 1 }] }),
                seed: Some(11),
                extra_inputs: Vec::new(),
            },
            |snap| Ok::<NodeId, EngineError>(snap.nodes().next().unwrap().id),
        )
        .unwrap();
    assert_ne!(r2, r1);
    assert!(s.snapshot(r1).is_some(), "前の仮値も recent から引けること");

    // 2. check 失敗・不正 edit 失敗時は前の仮値 (r2) を 1 ビットも変えずに保持
    let before_json = snap_json(s.current());
    let err_check: Result<(Rev, ()), EngineError> = s.preview_continue_if(
        &engine,
        append(created_node.0, vec![json!({ "k": 2 })]),
        |_| Err(EngineError::Limit("check 拒否".into())),
    );
    assert!(matches!(err_check, Err(EngineError::Limit(_))));
    assert_eq!(s.rev(), r2);
    assert_eq!(snap_json(s.current()), before_json);

    let err_edit = s.preview_continue(&engine, append(999, vec![json!({ "k": 3 })]));
    assert!(err_edit.is_err());
    assert_eq!(s.rev(), r2);
    assert_eq!(snap_json(s.current()), before_json);

    // 3. 連続 AppendItems → commit_preview(Step) で created / created_input 両方返却・1 回の Undo
    let r3 = s
        .preview_continue(&engine, append(created_node.0, vec![json!({ "k": 2 })]))
        .unwrap();
    assert_ne!(r3, r2);
    let committed = s.commit_preview(CommitMode::Step).unwrap();
    assert_eq!(committed.rev, r3);
    assert_eq!(committed.created, Some(created_node));
    assert_eq!(committed.created_input, Some(InputId(1)));
    assert!(!committed.merged && !committed.noop);
    assert_eq!(s.history_len(), 2);
    assert_eq!(s.undo(), Some(head0));
    assert_eq!(snap_json(s.head()), json_of(&base));

    // 4. preview_continue_if で head と同一内容に戻れば仮値が消えて head_rev が返る
    let g_flip = chain(&[("image.flip", json!({ "axis": "horizontal" }))]);
    let flip_id = g_flip.nodes[0].id.0;
    let mut s2 = open(&g_flip);
    let h2 = s2.head_rev();
    let r_a = s2
        .preview_continue(&engine, set_param(flip_id, "axis", json!("vertical")))
        .unwrap();
    assert!(s2.is_provisional());
    assert_ne!(r_a, h2);
    let r_back = s2
        .preview_continue(&engine, set_param(flip_id, "axis", json!("horizontal")))
        .unwrap();
    assert_eq!(r_back, h2);
    assert!(!s2.is_provisional());

    // 5. provisional.merge は常に None 固定：先行 Merge 編集操作があっても誤合体しない
    let c1 = s2
        .commit(
            &engine,
            set_param(flip_id, "axis", json!("vertical")),
            CommitMode::Merge,
        )
        .unwrap();
    assert!(!c1.noop);
    let len_before = s2.history_len();
    // preview で一度 merge key を付けた後に preview_continue すると merge = None へ落ちる
    let _ = s2
        .preview(&engine, set_param(flip_id, "axis", json!("horizontal")))
        .unwrap();
    let _ = s2
        .preview_continue(&engine, set_param(flip_id, "axis", json!("both")))
        .unwrap();
    let c2 = s2.commit_preview(CommitMode::Merge).unwrap();
    assert!(
        !c2.merged,
        "preview_continue_if の仮値は CommitMode::Merge でも先行手へ合体してはならない"
    );
    assert_eq!(s2.history_len(), len_before + 1);

    // 6. cancel_preview で 0 汚染取消
    let h_cur = s2.head_rev();
    let h_json = snap_json(s2.head());
    let _ = s2
        .preview_continue(&engine, set_param(flip_id, "axis", json!("horizontal")))
        .unwrap();
    assert_eq!(s2.cancel_preview(), Some(h_cur));
    assert!(!s2.is_provisional());
    assert_eq!(snap_json(s2.head()), h_json);

    // 7. 同一仮列内で作成後に削除・剪定された created / created_input は残留しないこと
    let mut s3 = open(&g_flip);
    let _ = s3
        .preview_continue(
            &engine,
            Edit::AddInput {
                role: InputRole::Fixed {
                    hash: Digest([42; 32]),
                },
                decode: DecodeOptions::default(),
                reuse_existing: false,
                promote_working_color_space: None,
            },
        )
        .unwrap();
    let added_input = s3
        .current()
        .inputs()
        .iter()
        .find(|inp| inp.id != InputId(0))
        .unwrap()
        .id;
    let (_, added_node) = s3
        .preview_continue_if(
            &engine,
            Edit::AddNode {
                at: 1,
                op: "image.flip".into(),
                v: 1,
                params: json!({ "axis": "vertical" }),
                seed: Some(77),
                extra_inputs: Vec::new(),
            },
            |snap| Ok::<NodeId, EngineError>(snap.nodes().last().unwrap().id),
        )
        .unwrap();
    // 元の flip ノードの引数も変えて head と差分を保ったまま、仮作成したノードと入力を削除する
    let _ = s3
        .preview_continue(&engine, set_param(flip_id, "axis", json!("vertical")))
        .unwrap();
    let _ = s3
        .preview_continue(&engine, Edit::RemoveNode { node: added_node })
        .unwrap();
    let _ = s3
        .preview_continue(&engine, Edit::RemoveUnusedInputs {})
        .unwrap();
    assert!(
        !s3.current()
            .inputs()
            .iter()
            .any(|inp| inp.id == added_input),
        "未使用入力が剪定されていること"
    );
    let c3 = s3.commit_preview(CommitMode::Step).unwrap();
    assert!(!c3.noop);
    assert_eq!(
        c3.created, None,
        "同一仮列内で削除されたノード ID は created に残留してはならない"
    );
    assert_eq!(
        c3.created_input, None,
        "同一仮列内で削除された入力 ID は created_input に残留してはならない"
    );
}
