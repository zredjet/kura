//! 手を確定した頭に当てる（段 10・M20 段 5）。検証は変えたところだけで行う。
//!
//! - 形（`Graph::check_structure` と同じ規則）：足すノードの ID は `next_id` から払い出し（`< MAX_USER_NODE_ID`）、
//!   既存線形 3 手（`AddNode`・`RemoveNode`・`MoveNode`）は背骨（出力 0 から入力 0 をたどる主鎖）に対する操作として扱い、
//!   DAG 構造手（`InsertSubgraph`・`RemoveSubgraph`・`RewireNode`・`AddInput`・`RemoveUnusedInputs`）と合わせて
//!   非循環検査および決定的な深さ優先トポロジ順（DFS 順）への整列を保証する。
//! - 読み直せること（E8）：変えたノードの（操作, 版, 引数）が実装に結び付くこと。その版の実装があれば正規の形の引数で
//!   必ず通るので、移行するノードだけ `Registry::resolve` に通す。
//! - 大きさと深さ（E25）：変えた値を文書の中と同じ深さで数え、文書全体の長さを差分で求めて `MAX_DOC_BYTES` と照らす。
//!
//! 誤りの順は、参照の実装（文書を写して全体を確かめる）と同じ：形 → 値の深さ・大きさ → 文書の大きさ → 読み直せること。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::digest::canonical_len_within;
use crate::doc::{
    FormatChoice, Graph, InputId, InputRole, InputSlot, MAX_DOC_BYTES, MAX_USER_NODE_ID, NodeId,
    OutputSpec, PortRef, SCHEMA,
};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::op::{self, OpStatus, Registry, Resolved};
use crate::render::Engine;

use super::log::AppendLog;
use super::snapshot::{
    FIELD_DEPTH, Head, ITEM_DEPTH, OPTIONS_DEPTH, PARAMS_DEPTH, SNode, SParams, Snapshot,
    bad_graph, measure, too_large,
};
use super::{Edit, SubgraphPort, SubgraphSplice};

/// 手を当てた結果（検証を済ませたもの）。何も変えなければ `snap` は元のスナップショットの写し。
pub(crate) struct Outcome {
    pub(crate) snap: Snapshot,
    pub(crate) created: Option<NodeId>,
    pub(crate) created_input: Option<InputId>,
}

impl Outcome {
    fn of(snap: Snapshot) -> Self {
        Self {
            snap,
            created: None,
            created_input: None,
        }
    }
}

fn missing(id: NodeId) -> EngineError {
    EngineError::Invalid(Issues::one(
        Issue::error(IssueCode::BadGraph, format!("ノード {} がありません", id.0)).at(id),
    ))
}

fn bad_params(id: NodeId, key: &str, message: &str) -> EngineError {
    EngineError::Invalid(Issues::one(
        Issue::error(IssueCode::BadParams, message)
            .at(id)
            .param(key),
    ))
}

fn bad_input(id: NodeId, message: &str) -> EngineError {
    EngineError::Invalid(Issues::one(
        Issue::error(IssueCode::BadInput, message).at(id),
    ))
}

/// 値を、文書の中で `depth` 段の入れ子の中にあるものとして確かめ（深さ・大きさ）、正規の形にする。
/// 深さを先に数えるので、深すぎる値で正規化の再帰があふれない。
fn canonical(
    value: &Value,
    depth: usize,
    node: Option<NodeId>,
) -> Result<(Value, usize), EngineError> {
    let len = measure(value, depth)?;
    let canon = op::canonical_params(value).map_err(|i| {
        EngineError::Invalid(Issues::one(match node {
            Some(id) => i.at(id),
            None => i,
        }))
    })?;
    Ok((canon, len))
}

/// ノードが実装に結び付くか（E8）。その版の実装があれば、正規の形の引数は必ず通る。なければ移行を試す。
fn check_resolvable(reg: &Registry, node: &SNode) -> Result<(), EngineError> {
    if reg.get(&node.op, node.v).is_some() {
        return Ok(());
    }
    reg.resolve(&node.op, node.v, &node.params.to_value())
        .map(|_| ())
        .map_err(|i| EngineError::Invalid(Issues::one(i.at(node.id))))
}

/// 実装を消した古い版（[`OpStatus::Migrated`]）のノードを、今の版と移した正規の引数のノードにする（結果は同じ。引数の手と
/// 足す手を当てる前に。docs/editing.md §8.4。M18 段 4）。今の版・旧版・退役した版はそのまま（`None`）。
fn upgraded(reg: &Registry, node: &SNode) -> Result<Option<SNode>, EngineError> {
    let Ok(OpStatus::Migrated { current }) = reg.status(&node.op, node.v) else {
        return Ok(None);
    };
    let moved = match reg.resolve(&node.op, node.v, &node.params.to_value()) {
        Ok(Resolved::Migrated(_, p)) => p,
        Ok(Resolved::Direct(..)) => return Ok(None),
        Err(i) => return Err(EngineError::Invalid(Issues::one(i.at(node.id)))),
    };
    let params = SParams::build(reg.append_field(&node.op, current), moved)?;
    SNode::new(
        node.id,
        node.op.clone(),
        current,
        node.inputs.clone(),
        node.seed,
        node.enabled,
        params,
    )
    .map(Some)
}

/// 頭とノードからスナップショットを作り、文書の大きさを確かめる。
fn sized(head: Arc<Head>, nodes: Vec<Arc<SNode>>) -> Result<Snapshot, EngineError> {
    let snap = Snapshot::from_parts(head, nodes);
    if snap.encoded_len() > MAX_DOC_BYTES {
        return Err(EngineError::Limit(format!(
            "この編集をすると文書が大きすぎます（{} バイト。上限 {MAX_DOC_BYTES}）",
            snap.encoded_len()
        )));
    }
    Ok(snap)
}

/// `i` 番目のノードを替えたスナップショット（中身が同じなら元の写し）。`reg` があれば読み直せることも確かめる。
fn replace_node(
    cur: &Snapshot,
    i: usize,
    node: SNode,
    reg: Option<&Registry>,
) -> Result<Snapshot, EngineError> {
    if cur.nodes.get(i).is_some_and(|old| old.same(&node)) {
        return Ok(cur.clone());
    }
    let mut nodes = cur.nodes.to_vec();
    let node = Arc::new(node);
    if let Some(slot) = nodes.get_mut(i) {
        *slot = node.clone();
    }
    let snap = sized(cur.head.clone(), nodes)?;
    if let Some(reg) = reg {
        check_resolvable(reg, &node)?;
    }
    Ok(snap)
}

/// ノード列を決定的な深さ優先トポロジ順（後行順）の添字列へ整列し、循環や未知ノード参照があれば `BadGraph` を返す。
/// `render::dfs_order` と同じ規則（出力から順に入力ポート順で深さ優先）で並び替え、未到達ノードも
/// 同じ反復 3 色 DFS で循環検査しつつ有効な位相順へ並べる（深い鎖でもスタックあふれしない）。
fn topo_dfs_indices(
    nodes: &[(NodeId, &[PortRef])],
    outputs: &[OutputSpec],
) -> Result<Vec<usize>, EngineError> {
    let n = nodes.len();
    let index_of: BTreeMap<NodeId, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, (id, _))| (*id, i))
        .collect();
    // 0: 未訪問, 1: スタック上（展開中）, 2: 排出済み
    let mut state = vec![0u8; n];
    let mut order = Vec::with_capacity(n);
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let visit_root = |root: usize,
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
            let inputs = nodes[cur].1;
            if *dep_pos < inputs.len() {
                let port = inputs[*dep_pos];
                *dep_pos += 1;
                if let PortRef::Node { id: dep_id } = port {
                    let Some(&dep_idx) = index_of.get(&dep_id) else {
                        return Err(bad_graph(format!(
                            "ノード {} が存在しないノード {} を参照しています",
                            nodes[cur].0.0, dep_id.0
                        )));
                    };
                    match state[dep_idx] {
                        0 => {
                            state[dep_idx] = 1;
                            stack.push((dep_idx, 0));
                        }
                        1 => {
                            return Err(bad_graph(format!(
                                "ノード {} の接続に循環参照があります",
                                nodes[cur].0.0
                            )));
                        }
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
    for out in outputs {
        if let PortRef::Node { id } = out.from {
            let Some(&root) = index_of.get(&id) else {
                return Err(bad_graph(format!(
                    "出力 {} が存在しないノード {} を参照しています",
                    out.id.0, id.0
                )));
            };
            visit_root(root, &mut state, &mut order, &mut stack)?;
        }
    }
    for i in 0..n {
        visit_root(i, &mut state, &mut order, &mut stack)?;
    }
    Ok(order)
}

/// `Arc<SNode>` を複製せずに DFS トポロジ順へ並べ替える。
fn reorder_snodes(
    nodes: Vec<Arc<SNode>>,
    outputs: &[OutputSpec],
) -> Result<Vec<Arc<SNode>>, EngineError> {
    let order = {
        let specs: Vec<(NodeId, &[PortRef])> =
            nodes.iter().map(|n| (n.id, n.inputs.as_ref())).collect();
        topo_dfs_indices(&specs, outputs)?
    };
    Ok(apply_order(nodes, order))
}

/// 添字列 `order` に従って `nodes` を並べ替える（`Arc` は共有のまま）。
fn apply_order(nodes: Vec<Arc<SNode>>, order: Vec<usize>) -> Vec<Arc<SNode>> {
    let mut slots: Vec<Option<Arc<SNode>>> = nodes.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// 背骨（出力 0 から各ノードの入力 0 をたどって文書の入力に着く主鎖）を
/// `(起点の文書の入力ポート, 起点側 → 出力 0 側のノード ID 列)` で返す。
/// 出力がない、または入力 0 をたどって文書の入力に着かない（0 入力操作が背骨の根にある等）なら `BadGraph`。
fn backbone_chain(cur: &Snapshot) -> Result<(PortRef, Vec<NodeId>), EngineError> {
    let not_backbone = || {
        bad_graph(
            "出力 0 から入力 0 をたどって文書の入力に着かない文書には、背骨の構造の手を当てられません",
        )
    };
    let out0 = cur.head.outputs.first().ok_or_else(not_backbone)?;
    let by_id: BTreeMap<NodeId, &Arc<SNode>> = cur.nodes.iter().map(|n| (n.id, n)).collect();
    let mut at = out0.from;
    let mut chain = Vec::new();
    for _ in 0..=cur.nodes.len() {
        match at {
            PortRef::Input { id } => {
                if !cur.head.inputs.iter().any(|s| s.id == id) {
                    return Err(not_backbone());
                }
                chain.reverse();
                return Ok((at, chain));
            }
            PortRef::Node { id } => {
                let Some(node) = by_id.get(&id) else {
                    return Err(not_backbone());
                };
                let Some(&first_in) = node.inputs.first() else {
                    return Err(not_backbone());
                };
                chain.push(id);
                at = first_in;
            }
        }
    }
    Err(not_backbone())
}

/// `next_id` と出力 0 の from を替えた頭（同じなら元の頭を共有する）。
fn head_with(cur: &Arc<Head>, next_id: u32, out0: PortRef) -> Result<Arc<Head>, EngineError> {
    if cur.next_id == next_id && cur.outputs.first().map(|o| o.from) == Some(out0) {
        return Ok(cur.clone());
    }
    let mut outputs = cur.outputs.clone();
    if let Some(o) = outputs.first_mut() {
        o.from = out0;
    }
    Ok(Arc::new(Head::new(
        cur.schema,
        cur.rules,
        cur.inputs.clone(),
        outputs,
        next_id,
        cur.working_color_space,
    )?))
}

/// 出力の形式の設定を正規の形にする。
fn canonical_format(format: &FormatChoice) -> Result<FormatChoice, EngineError> {
    Ok(match format {
        FormatChoice::Keep => FormatChoice::Keep,
        FormatChoice::To { format, options } => FormatChoice::To {
            format: format.clone(),
            options: canonical(options, OPTIONS_DEPTH, None)?.0,
        },
    })
}

/// 文書からスナップショットを作る（開くとき・置き換え）。形・大きさ・深さ・読み直せること（E8）を全体で確かめる。
/// `reuse` があれば、中身が同じノード・頭はその `Arc` を共有する。
pub(crate) fn from_graph(
    engine: &Engine,
    g: &Graph,
    reuse: Option<&Snapshot>,
) -> Result<Snapshot, EngineError> {
    if g.schema != SCHEMA {
        return Err(bad_graph(format!(
            "今のスキーマ（{SCHEMA}）の文書ではありません（スキーマ {}。Engine::load で移してから）",
            g.schema
        )));
    }
    let structure = g.check_structure(engine.limits().max_nodes);
    if structure.has_errors() {
        return Err(EngineError::Invalid(structure));
    }
    canonical_len_within(g, MAX_DOC_BYTES).map_err(too_large)?;
    let reg = engine.registry();
    // 読み直せること（E8。`Engine::load` と同じくすべてのノードの指摘を集める）。引数は 1 度だけ正規の形にし、その版の実装が
    // あればそれで通る（`resolve` も正規の形にするだけ）。なければ移行を試す
    let mut issues = Issues::none();
    let mut canonical = Vec::with_capacity(g.nodes.len());
    for node in &g.nodes {
        let resolved = op::canonical_params(&node.params).and_then(|canon| {
            if reg.get(&node.op, node.v).is_none() {
                reg.resolve(&node.op, node.v, &canon)?;
            }
            Ok(canon)
        });
        match resolved {
            Ok(canon) => canonical.push(canon),
            Err(issue) => issues.push(issue.at(node.id)),
        }
    }
    if issues.has_errors() {
        return Err(EngineError::Invalid(issues));
    }
    let outputs = g
        .outputs
        .iter()
        .map(|o| {
            Ok(OutputSpec {
                format: canonical_format(&o.format)?,
                ..o.clone()
            })
        })
        .collect::<Result<Vec<_>, EngineError>>()?;
    let head = Head::new(
        g.schema,
        g.rules,
        g.inputs.clone(),
        outputs,
        g.next_id,
        g.working_color_space,
    )?;
    let head = match reuse {
        Some(old) if *old.head == head => old.head.clone(),
        _ => Arc::new(head),
    };
    let old_nodes: BTreeMap<NodeId, &Arc<SNode>> = reuse
        .map(|s| s.nodes.iter().map(|n| (n.id, n)).collect())
        .unwrap_or_default();
    let mut nodes = Vec::with_capacity(g.nodes.len());
    for (node, canon) in g.nodes.iter().zip(canonical) {
        let params = SParams::build(reg.append_field(&node.op, node.v), canon)?;
        let built = SNode::new(
            node.id,
            Arc::from(node.op.as_str()),
            node.v,
            Arc::from(node.inputs.as_slice()),
            node.seed,
            node.enabled,
            params,
        )?;
        let shared = old_nodes.get(&node.id).filter(|old| old.same(&built));
        nodes.push(match shared {
            Some(old) => Arc::clone(old),
            None => Arc::new(built),
        });
    }
    sized(head, nodes)
}

/// 手を確定した頭 `cur` に当てる。断ったら誤りを返す（`cur` は変えない）。
pub(crate) fn apply(engine: &Engine, cur: &Snapshot, edit: &Edit) -> Result<Outcome, EngineError> {
    let reg = engine.registry();
    match edit {
        Edit::SetParams { node, params } => {
            let (i, found) = cur.find(*node).ok_or_else(|| missing(*node))?;
            let up = upgraded(reg, found)?;
            let old: &SNode = up.as_ref().unwrap_or(found);
            let (canon, _) = canonical(params, PARAMS_DEPTH, Some(*node))?;
            let p = SParams::build(reg.append_field(&old.op, old.v), canon)?;
            let new = old.with_params(p)?;
            replace_node(cur, i, new, Some(reg)).map(Outcome::of)
        }
        Edit::SetParam { node, key, value } => {
            let (i, found) = cur.find(*node).ok_or_else(|| missing(*node))?;
            let up = upgraded(reg, found)?;
            let old: &SNode = up.as_ref().unwrap_or(found);
            let p = match &old.params {
                SParams::Log {
                    shell, field, log, ..
                } if key != field => {
                    let (canon, _) = canonical(value, FIELD_DEPTH, Some(*node))?;
                    let mut shell = (**shell).clone();
                    if let Value::Object(map) = &mut shell {
                        map.insert(key.clone(), canon);
                    }
                    let shell_len = measure(&shell, PARAMS_DEPTH)?;
                    SParams::Log {
                        shell: Arc::new(shell),
                        shell_len,
                        field,
                        log: log.clone(),
                    }
                }
                SParams::Log { shell, field, .. } => {
                    let (canon, _) = canonical(value, FIELD_DEPTH, Some(*node))?;
                    let mut whole = (**shell).clone();
                    if let Value::Object(map) = &mut whole {
                        map.insert(key.clone(), canon);
                    }
                    SParams::build(Some(field), whole)?
                }
                SParams::Plain { value: prev, .. } => {
                    let mut map = match prev.as_ref() {
                        Value::Null => Map::new(),
                        Value::Object(m) => m.clone(),
                        _ => {
                            return Err(bad_params(
                                *node,
                                key,
                                "引数がオブジェクトではないので、項目を替えられません",
                            ));
                        }
                    };
                    let (canon, _) = canonical(value, FIELD_DEPTH, Some(*node))?;
                    map.insert(key.clone(), canon);
                    SParams::build(reg.append_field(&old.op, old.v), Value::Object(map))?
                }
            };
            let new = old.with_params(p)?;
            replace_node(cur, i, new, Some(reg)).map(Outcome::of)
        }
        Edit::AppendItems { node, field, items } => {
            let (i, found) = cur.find(*node).ok_or_else(|| missing(*node))?;
            let up = upgraded(reg, found)?;
            let old: &SNode = up.as_ref().unwrap_or(found);
            let Some(af) = reg
                .append_field(&old.op, old.v)
                .filter(|f| *f == field.as_str())
            else {
                return Err(bad_params(
                    *node,
                    field,
                    "この引数は追記だけの配列ではありません",
                ));
            };
            let (shell, shell_len, log) = match &old.params {
                SParams::Log {
                    shell,
                    shell_len,
                    log,
                    ..
                } => (shell.clone(), *shell_len, log.clone()),
                SParams::Plain { value, .. } => {
                    let mut map = match value.as_ref() {
                        Value::Null => Map::new(),
                        Value::Object(m) if !m.contains_key(af) => m.clone(),
                        Value::Object(_) => {
                            return Err(bad_params(
                                *node,
                                field,
                                "追記だけの引数が配列ではありません",
                            ));
                        }
                        _ => {
                            return Err(bad_params(
                                *node,
                                field,
                                "引数がオブジェクトではないので、追記できません",
                            ));
                        }
                    };
                    if items.is_empty() {
                        return Ok(Outcome::of(cur.clone()));
                    }
                    map.insert(af.to_string(), Value::Array(Vec::new()));
                    let shell = Value::Object(map);
                    let shell_len = measure(&shell, PARAMS_DEPTH)?;
                    (Arc::new(shell), shell_len, AppendLog::new())
                }
            };
            if items.is_empty() {
                return Ok(Outcome::of(cur.clone()));
            }
            let prepared = items
                .iter()
                .map(|it| canonical(it, ITEM_DEPTH, Some(*node)))
                .collect::<Result<Vec<_>, _>>()?;
            let log = log.extend(prepared)?;
            let new = old.with_params(SParams::Log {
                shell,
                shell_len,
                field: af,
                log,
            })?;
            replace_node(cur, i, new, Some(reg)).map(Outcome::of)
        }
        Edit::SetEnabled { node, enabled } => {
            let (i, old) = cur.find(*node).ok_or_else(|| missing(*node))?;
            if old.enabled == *enabled {
                return Ok(Outcome::of(cur.clone()));
            }
            if !*enabled && old.inputs.is_empty() {
                return Err(bad_input(*node, "入力のない操作は外せません"));
            }
            let new = old.with_enabled(*enabled)?;
            replace_node(cur, i, new, None).map(Outcome::of)
        }
        Edit::AddNode {
            at,
            op,
            v,
            params,
            seed,
            extra_inputs,
        } => {
            let (source, chain) = backbone_chain(cur)?;
            if *at > chain.len() {
                return Err(bad_graph(format!(
                    "足す位置（{at}）が背骨の外です（背骨は {} 個）",
                    chain.len()
                )));
            }
            if (cur.nodes.len() as u64).saturating_add(1) > engine.limits().max_nodes {
                return Err(EngineError::Invalid(Issues::one(Issue::error(
                    IssueCode::TooLarge,
                    format!("ノードが多すぎます（上限 {}）", engine.limits().max_nodes),
                ))));
            }
            if cur.head.next_id >= MAX_USER_NODE_ID {
                return Err(EngineError::Invalid(Issues::one(Issue::error(
                    IssueCode::TooLarge,
                    "ノードの ID を使い切りました",
                ))));
            }
            let existing_inputs: BTreeSet<InputId> = cur.head.inputs.iter().map(|s| s.id).collect();
            let existing_nodes: BTreeSet<NodeId> = cur.nodes.iter().map(|n| n.id).collect();
            for r in extra_inputs {
                let known = match r {
                    PortRef::Input { id } => existing_inputs.contains(id),
                    PortRef::Node { id } => existing_nodes.contains(id),
                };
                if !known {
                    return Err(bad_graph(
                        "2 つ目からの入力は、文書の入力か、存在するノードを読みます",
                    ));
                }
            }
            let id = NodeId(cur.head.next_id);
            let next_id = cur.head.next_id + 1;
            let prev = match at.checked_sub(1).and_then(|k| chain.get(k)) {
                Some(&prev_id) => PortRef::Node { id: prev_id },
                None => source,
            };
            let succ = chain.get(*at).copied();
            let mut new_inputs = Vec::with_capacity(1 + extra_inputs.len());
            new_inputs.push(prev);
            new_inputs.extend(extra_inputs.iter().copied());

            // 形（循環検査・DFS 順）を canonical(params) より先に確かめる
            let succ_inputs: Option<Vec<PortRef>> = succ.and_then(|sid| {
                cur.nodes.iter().find(|n| n.id == sid).map(|n| {
                    let mut v = Vec::with_capacity(n.inputs.len().max(1));
                    v.push(PortRef::Node { id });
                    v.extend(n.inputs.iter().skip(1).copied());
                    v
                })
            });
            let mut outputs = cur.head.outputs.clone();
            if succ.is_none()
                && let Some(o) = outputs.first_mut()
            {
                o.from = PortRef::Node { id };
            }
            let order = {
                let mut specs: Vec<(NodeId, &[PortRef])> = Vec::with_capacity(cur.nodes.len() + 1);
                for n in cur.nodes.iter() {
                    if Some(n.id) == succ
                        && let Some(ref ins) = succ_inputs
                    {
                        specs.push((n.id, ins.as_slice()));
                    } else {
                        specs.push((n.id, n.inputs.as_ref()));
                    }
                }
                specs.push((id, new_inputs.as_slice()));
                topo_dfs_indices(&specs, &outputs)?
            };

            let (canon, _) = canonical(params, PARAMS_DEPTH, Some(id))?;
            let p = SParams::build(reg.append_field(op, *v), canon)?;
            let built = SNode::new(
                id,
                Arc::from(op.as_str()),
                *v,
                Arc::from(new_inputs),
                seed.unwrap_or(u64::from(id.0)),
                true,
                p,
            )?;
            // 実装を消した古い版を指したら、今の版で足す
            let node = Arc::new(upgraded(reg, &built)?.unwrap_or(built));
            let mut nodes = Vec::with_capacity(cur.nodes.len() + 1);
            for n in cur.nodes.iter() {
                if Some(n.id) == succ
                    && let Some(ref ins) = succ_inputs
                {
                    nodes.push(Arc::new(n.with_inputs(Arc::from(ins.as_slice()))?));
                } else {
                    nodes.push(Arc::clone(n));
                }
            }
            nodes.push(node.clone());
            let ordered = apply_order(nodes, order);
            let out0 = outputs
                .first()
                .map(|o| o.from)
                .unwrap_or(PortRef::Node { id });
            let head = head_with(&cur.head, next_id, out0)?;
            let snap = sized(head, ordered)?;
            check_resolvable(reg, &node)?;
            Ok(Outcome {
                snap,
                created: Some(id),
                created_input: None,
            })
        }
        Edit::RemoveNode { node } => {
            let (source, chain) = backbone_chain(cur)?;
            if cur.find(*node).is_none() {
                return Err(missing(*node));
            }
            let Some(pos) = chain.iter().position(|id| *id == *node) else {
                return Err(bad_graph(format!(
                    "ノード {} は背骨にないため RemoveNode では消せません",
                    node.0
                )));
            };
            let prev = if pos == 0 {
                source
            } else {
                PortRef::Node { id: chain[pos - 1] }
            };
            let succ = chain.get(pos + 1).copied();
            let r = PortRef::Node { id: *node };
            let read_elsewhere = cur.nodes.iter().any(|n| {
                n.id != *node
                    && n.inputs
                        .iter()
                        .enumerate()
                        .any(|(k, x)| *x == r && !(k == 0 && Some(n.id) == succ))
            }) || cur
                .head
                .outputs
                .iter()
                .enumerate()
                .any(|(oi, o)| o.from == r && !(oi == 0 && succ.is_none()));
            if read_elsewhere {
                return Err(bad_graph(format!(
                    "ノード {} は、ほかの枝・2 つ目からの入力・ほかの出力から参照されているため消せません",
                    node.0
                )));
            }
            let mut nodes = Vec::with_capacity(cur.nodes.len().saturating_sub(1));
            for n in cur.nodes.iter() {
                if n.id == *node {
                    continue;
                }
                if Some(n.id) == succ {
                    let mut inputs = Vec::with_capacity(n.inputs.len().max(1));
                    inputs.push(prev);
                    inputs.extend(n.inputs.iter().skip(1).copied());
                    nodes.push(Arc::new(n.with_inputs(Arc::from(inputs))?));
                } else {
                    nodes.push(Arc::clone(n));
                }
            }
            let out0 = if succ.is_none() {
                prev
            } else {
                cur.head.outputs.first().map(|o| o.from).unwrap_or(prev)
            };
            let head = head_with(&cur.head, cur.head.next_id, out0)?;
            let ordered = reorder_snodes(nodes, &head.outputs)?;
            sized(head, ordered).map(Outcome::of)
        }
        Edit::MoveNode { node, to } => {
            let (source, chain) = backbone_chain(cur)?;
            if cur.find(*node).is_none() {
                return Err(missing(*node));
            }
            let Some(from_pos) = chain.iter().position(|id| *id == *node) else {
                return Err(bad_graph(format!(
                    "ノード {} は背骨にないため MoveNode では動かせません",
                    node.0
                )));
            };
            if *to >= chain.len() {
                return Err(bad_graph(format!(
                    "動かす先（{to}）が背骨の外です（背骨は {} 個）",
                    chain.len()
                )));
            }
            if *to == from_pos {
                return Ok(Outcome::of(cur.clone()));
            }
            let mut new_chain = chain;
            let moved = new_chain.remove(from_pos);
            new_chain.insert(*to, moved);

            let mut new_in0: BTreeMap<NodeId, PortRef> = BTreeMap::new();
            let mut prev = source;
            for &id in &new_chain {
                new_in0.insert(id, prev);
                prev = PortRef::Node { id };
            }
            let out0 = prev;

            let mut nodes = Vec::with_capacity(cur.nodes.len());
            for n in cur.nodes.iter() {
                if let Some(&want) = new_in0.get(&n.id)
                    && n.inputs.first() != Some(&want)
                {
                    let mut inputs = Vec::with_capacity(n.inputs.len().max(1));
                    inputs.push(want);
                    inputs.extend(n.inputs.iter().skip(1).copied());
                    nodes.push(Arc::new(n.with_inputs(Arc::from(inputs))?));
                } else {
                    nodes.push(Arc::clone(n));
                }
            }
            let head = head_with(&cur.head, cur.head.next_id, out0)?;
            let ordered = reorder_snodes(nodes, &head.outputs)?;
            sized(head, ordered).map(Outcome::of)
        }
        Edit::InsertSubgraph {
            nodes: spec_nodes,
            splice,
        } => {
            if spec_nodes.is_empty() {
                return Err(bad_graph("InsertSubgraph に追加するノードがありません"));
            }
            let add_len = spec_nodes.len() as u64;
            if (cur.nodes.len() as u64).saturating_add(add_len) > engine.limits().max_nodes {
                return Err(EngineError::Invalid(Issues::one(Issue::error(
                    IssueCode::TooLarge,
                    format!("ノードが多すぎます（上限 {}）", engine.limits().max_nodes),
                ))));
            }
            if u64::from(cur.head.next_id).saturating_add(add_len) > u64::from(MAX_USER_NODE_ID) {
                return Err(EngineError::Invalid(Issues::one(Issue::error(
                    IssueCode::TooLarge,
                    "ノードの ID を使い切りました",
                ))));
            }
            let base_id = cur.head.next_id;
            let next_id = base_id + spec_nodes.len() as u32;
            let assigned: Vec<NodeId> = (0..spec_nodes.len())
                .map(|k| NodeId(base_id + k as u32))
                .collect();

            let existing_inputs: BTreeSet<InputId> = cur.head.inputs.iter().map(|s| s.id).collect();
            let existing_nodes: BTreeMap<NodeId, &Arc<SNode>> =
                cur.nodes.iter().map(|n| (n.id, n)).collect();

            let mut resolved_inputs: Vec<Vec<PortRef>> = Vec::with_capacity(spec_nodes.len());
            for (k, sn) in spec_nodes.iter().enumerate() {
                if !sn.enabled && sn.inputs.is_empty() {
                    return Err(bad_input(assigned[k], "入力のない操作は外せません"));
                }
                let mut ins = Vec::with_capacity(sn.inputs.len());
                for p in &sn.inputs {
                    let r = match *p {
                        SubgraphPort::Input { id } => {
                            if !existing_inputs.contains(&id) {
                                return Err(bad_graph(format!(
                                    "存在しない入力スロット {} を参照しています",
                                    id.0
                                )));
                            }
                            PortRef::Input { id }
                        }
                        SubgraphPort::Node { id } => {
                            if !existing_nodes.contains_key(&id) {
                                return Err(bad_graph(format!(
                                    "存在しないノード {} を参照しています",
                                    id.0
                                )));
                            }
                            PortRef::Node { id }
                        }
                        SubgraphPort::New { index } => {
                            if index >= spec_nodes.len() {
                                return Err(bad_graph(format!(
                                    "新規ノードの添字 {index} が範囲外です（{} 個）",
                                    spec_nodes.len()
                                )));
                            }
                            if index == k {
                                return Err(bad_graph(format!(
                                    "新規ノード {k} が自分自身を参照しています"
                                )));
                            }
                            PortRef::Node {
                                id: assigned[index],
                            }
                        }
                    };
                    ins.push(r);
                }
                resolved_inputs.push(ins);
            }

            let mut outputs = cur.head.outputs.clone();
            let mut existing_rewires: BTreeMap<NodeId, Vec<PortRef>> = BTreeMap::new();
            let root_index = match *splice {
                None => spec_nodes.len() - 1,
                Some(sp) => {
                    let ni = sp.new_index();
                    if ni >= spec_nodes.len() {
                        return Err(bad_graph(format!(
                            "つなぎ元の新規ノード添字 {ni} が範囲外です（{} 個）",
                            spec_nodes.len()
                        )));
                    }
                    let target_port = PortRef::Node { id: assigned[ni] };
                    match sp {
                        SubgraphSplice::Output { output, .. } => {
                            let Some(out) = outputs.iter_mut().find(|o| o.id == output) else {
                                return Err(bad_graph(format!("出力 {} がありません", output.0)));
                            };
                            out.from = target_port;
                        }
                        SubgraphSplice::NodeInput {
                            node, input_index, ..
                        } => {
                            let Some(existing) = existing_nodes.get(&node) else {
                                return Err(missing(node));
                            };
                            if input_index > existing.inputs.len() {
                                return Err(bad_graph(format!(
                                    "ノード {} の入力位置 {input_index} が範囲外です（入力は {} 個）",
                                    node.0,
                                    existing.inputs.len()
                                )));
                            }
                            let mut ins = existing.inputs.to_vec();
                            if input_index == ins.len() {
                                ins.push(target_port);
                            } else {
                                ins[input_index] = target_port;
                            }
                            existing_rewires.insert(node, ins);
                        }
                        SubgraphSplice::ReplaceConsumers { port, .. } => {
                            let exists = match port {
                                PortRef::Input { id } => existing_inputs.contains(&id),
                                PortRef::Node { id } => existing_nodes.contains_key(&id),
                            };
                            if !exists {
                                return Err(bad_graph("差し替え元のポートが存在しません"));
                            }
                            for n in cur.nodes.iter() {
                                if n.inputs.contains(&port) {
                                    let ins: Vec<PortRef> = n
                                        .inputs
                                        .iter()
                                        .map(|r| if *r == port { target_port } else { *r })
                                        .collect();
                                    existing_rewires.insert(n.id, ins);
                                }
                            }
                            for out in &mut outputs {
                                if out.from == port {
                                    out.from = target_port;
                                }
                            }
                        }
                    }
                    ni
                }
            };

            // 形（循環検査・DFS 順）を canonical(params) より先に確かめる
            let order = {
                let mut specs: Vec<(NodeId, &[PortRef])> =
                    Vec::with_capacity(cur.nodes.len() + spec_nodes.len());
                for n in cur.nodes.iter() {
                    if let Some(ins) = existing_rewires.get(&n.id) {
                        specs.push((n.id, ins.as_slice()));
                    } else {
                        specs.push((n.id, n.inputs.as_ref()));
                    }
                }
                for (id, ins) in assigned.iter().zip(&resolved_inputs) {
                    specs.push((*id, ins.as_slice()));
                }
                topo_dfs_indices(&specs, &outputs)?
            };

            let mut new_snodes: Vec<Arc<SNode>> = Vec::with_capacity(spec_nodes.len());
            for ((sn, &id), ins) in spec_nodes.iter().zip(&assigned).zip(resolved_inputs) {
                let (canon, _) = canonical(&sn.params, PARAMS_DEPTH, Some(id))?;
                let p = SParams::build(reg.append_field(&sn.op, sn.v), canon)?;
                let built = SNode::new(
                    id,
                    Arc::from(sn.op.as_str()),
                    sn.v,
                    Arc::from(ins),
                    sn.seed.unwrap_or(u64::from(id.0)),
                    sn.enabled,
                    p,
                )?;
                let node = Arc::new(upgraded(reg, &built)?.unwrap_or(built));
                new_snodes.push(node);
            }

            let mut all_nodes = Vec::with_capacity(cur.nodes.len() + new_snodes.len());
            for n in cur.nodes.iter() {
                if let Some(ins) = existing_rewires.get(&n.id) {
                    all_nodes.push(Arc::new(n.with_inputs(Arc::from(ins.as_slice()))?));
                } else {
                    all_nodes.push(Arc::clone(n));
                }
            }
            all_nodes.extend(new_snodes.iter().cloned());
            let ordered = apply_order(all_nodes, order);

            let head = Arc::new(Head::new(
                cur.head.schema,
                cur.head.rules,
                cur.head.inputs.clone(),
                outputs,
                next_id,
                cur.head.working_color_space,
            )?);
            let snap = sized(head, ordered)?;
            for node in &new_snodes {
                check_resolvable(reg, node)?;
            }
            Ok(Outcome {
                snap,
                created: Some(assigned[root_index]),
                created_input: None,
            })
        }
        Edit::RemoveSubgraph { node, replacement } => {
            let by_id: BTreeMap<NodeId, &Arc<SNode>> =
                cur.nodes.iter().map(|n| (n.id, n)).collect();
            let Some(&target) = by_id.get(node) else {
                return Err(missing(*node));
            };
            if let Some(rep) = *replacement {
                match rep {
                    PortRef::Input { id } => {
                        if !cur.head.inputs.iter().any(|s| s.id == id) {
                            return Err(bad_graph(format!(
                                "差し替え先の入力スロット {} がありません",
                                id.0
                            )));
                        }
                    }
                    PortRef::Node { id } => {
                        if id == *node {
                            return Err(bad_graph(
                                "削除するノード自身を差し替え先には指定できません",
                            ));
                        }
                        if !by_id.contains_key(&id) {
                            return Err(bad_graph(format!(
                                "差し替え先のノード {} がありません",
                                id.0
                            )));
                        }
                    }
                }
            }

            // 対象ノードの厳密な祖先（上流枝ノード候補）を反復で集める
            let mut upstream: BTreeSet<NodeId> = BTreeSet::new();
            let mut stack: Vec<NodeId> = target
                .inputs
                .iter()
                .filter_map(|r| match *r {
                    PortRef::Node { id } => Some(id),
                    PortRef::Input { .. } => None,
                })
                .collect();
            while let Some(cur_id) = stack.pop() {
                if !upstream.insert(cur_id) {
                    continue;
                }
                if let Some(n) = by_id.get(&cur_id) {
                    for r in n.inputs.iter() {
                        if let PortRef::Node { id } = *r
                            && !upstream.contains(&id)
                        {
                            stack.push(id);
                        }
                    }
                }
            }

            // 下流消費先（対象以外のノード入力・出力）の差し替え
            let target_ref = PortRef::Node { id: *node };
            let mut outputs = cur.head.outputs.clone();
            let mut outputs_changed = false;
            for out in &mut outputs {
                if out.from == target_ref {
                    let Some(rep) = *replacement else {
                        return Err(bad_graph(format!(
                            "ノード {} は出力 {} から参照されているため replacement なしでは消せません",
                            node.0, out.id.0
                        )));
                    };
                    out.from = rep;
                    outputs_changed = true;
                }
            }
            let mut remaining: Vec<Arc<SNode>> =
                Vec::with_capacity(cur.nodes.len().saturating_sub(1));
            for n in cur.nodes.iter() {
                if n.id == *node {
                    continue;
                }
                if n.inputs.contains(&target_ref) {
                    let Some(rep) = *replacement else {
                        return Err(bad_graph(format!(
                            "ノード {} はノード {} から参照されているため replacement なしでは消せません",
                            node.0, n.id.0
                        )));
                    };
                    let ins: Vec<PortRef> = n
                        .inputs
                        .iter()
                        .map(|r| if *r == target_ref { rep } else { *r })
                        .collect();
                    remaining.push(Arc::new(n.with_inputs(Arc::from(ins))?));
                } else {
                    remaining.push(Arc::clone(n));
                }
            }

            // 逆位相順の 1 パスで、参照ゼロとなったプライベート上流枝ノードだけを一括回収
            let mut ref_count: BTreeMap<NodeId, usize> = BTreeMap::new();
            for out in &outputs {
                if let PortRef::Node { id } = out.from {
                    *ref_count.entry(id).or_default() += 1;
                }
            }
            for n in &remaining {
                for r in n.inputs.iter() {
                    if let PortRef::Node { id } = *r {
                        *ref_count.entry(id).or_default() += 1;
                    }
                }
            }
            let mut dropped: BTreeSet<NodeId> = BTreeSet::new();
            for n in remaining.iter().rev() {
                if upstream.contains(&n.id) && ref_count.get(&n.id).copied().unwrap_or(0) == 0 {
                    dropped.insert(n.id);
                    for r in n.inputs.iter() {
                        if let PortRef::Node { id } = *r
                            && let Some(c) = ref_count.get_mut(&id)
                        {
                            *c = c.saturating_sub(1);
                        }
                    }
                }
            }
            remaining.retain(|n| !dropped.contains(&n.id));

            let head = if outputs_changed {
                Arc::new(Head::new(
                    cur.head.schema,
                    cur.head.rules,
                    cur.head.inputs.clone(),
                    outputs,
                    cur.head.next_id,
                    cur.head.working_color_space,
                )?)
            } else {
                cur.head.clone()
            };
            let ordered = reorder_snodes(remaining, &head.outputs)?;
            sized(head, ordered).map(Outcome::of)
        }
        Edit::RewireNode { node, inputs } => {
            let (i, old) = cur.find(*node).ok_or_else(|| missing(*node))?;
            if !old.enabled && inputs.is_empty() {
                return Err(bad_input(*node, "入力のない操作は外せません"));
            }
            let existing_inputs: BTreeSet<InputId> = cur.head.inputs.iter().map(|s| s.id).collect();
            let existing_nodes: BTreeSet<NodeId> = cur.nodes.iter().map(|n| n.id).collect();
            for r in inputs {
                match *r {
                    PortRef::Input { id } => {
                        if !existing_inputs.contains(&id) {
                            return Err(bad_graph(format!(
                                "存在しない入力スロット {} を参照しています",
                                id.0
                            )));
                        }
                    }
                    PortRef::Node { id } => {
                        if id == *node {
                            return Err(bad_graph(format!(
                                "ノード {} が自分自身を参照しています",
                                node.0
                            )));
                        }
                        if !existing_nodes.contains(&id) {
                            return Err(bad_graph(format!(
                                "存在しないノード {} を参照しています",
                                id.0
                            )));
                        }
                    }
                }
            }
            if &old.inputs[..] == inputs.as_slice() {
                return Ok(Outcome::of(cur.clone()));
            }
            let mut nodes = cur.nodes.to_vec();
            let updated = Arc::new(old.with_inputs(Arc::from(inputs.as_slice()))?);
            if let Some(slot) = nodes.get_mut(i) {
                *slot = updated;
            }
            let ordered = reorder_snodes(nodes, &cur.head.outputs)?;
            sized(cur.head.clone(), ordered).map(Outcome::of)
        }
        Edit::AddInput {
            role,
            decode,
            reuse_existing,
            promote_working_color_space,
        } => {
            if matches!(role, InputRole::Primary) {
                return Err(bad_graph("主入力（Primary）は AddInput で追加できません"));
            }
            if *reuse_existing
                && cur
                    .head
                    .inputs
                    .iter()
                    .any(|s| s.role == *role && s.decode == *decode)
            {
                return Ok(Outcome::of(cur.clone()));
            }
            let next_input_id = match cur.head.inputs.iter().map(|s| s.id.0).max() {
                None => InputId(0),
                Some(m) => InputId(m.checked_add(1).ok_or_else(|| {
                    EngineError::Invalid(Issues::one(Issue::error(
                        IssueCode::TooLarge,
                        "入力スロットの ID を使い切りました",
                    )))
                })?),
            };
            let mut inputs = cur.head.inputs.clone();
            inputs.push(InputSlot {
                id: next_input_id,
                role: role.clone(),
                decode: decode.clone(),
            });
            let working_color_space = promote_working_color_space.or(cur.head.working_color_space);
            let head = Arc::new(Head::new(
                cur.head.schema,
                cur.head.rules,
                inputs,
                cur.head.outputs.clone(),
                cur.head.next_id,
                working_color_space,
            )?);
            let snap = sized(head, cur.nodes.to_vec())?;
            Ok(Outcome {
                snap,
                created: None,
                created_input: Some(next_input_id),
            })
        }
        Edit::RemoveUnusedInputs {} => {
            let mut used: BTreeSet<InputId> = BTreeSet::new();
            for n in cur.nodes.iter() {
                for r in n.inputs.iter() {
                    if let PortRef::Input { id } = *r {
                        used.insert(id);
                    }
                }
            }
            for o in &cur.head.outputs {
                if let PortRef::Input { id } = o.from {
                    used.insert(id);
                }
            }
            let kept: Vec<InputSlot> = cur
                .head
                .inputs
                .iter()
                .filter(|s| s.role == InputRole::Primary || used.contains(&s.id))
                .cloned()
                .collect();
            if kept.len() == cur.head.inputs.len() {
                return Ok(Outcome::of(cur.clone()));
            }
            let head = Arc::new(Head::new(
                cur.head.schema,
                cur.head.rules,
                kept,
                cur.head.outputs.clone(),
                cur.head.next_id,
                cur.head.working_color_space,
            )?);
            sized(head, cur.nodes.to_vec()).map(Outcome::of)
        }
        Edit::SetOutput {
            output,
            format,
            quantize,
            expand,
        } => {
            let k = cur
                .head
                .outputs
                .iter()
                .position(|o| o.id == *output)
                .ok_or_else(|| bad_graph(format!("出力 {} がありません", output.0)))?;
            let format = canonical_format(format)?;
            let mut outputs = cur.head.outputs.clone();
            if let Some(o) = outputs.get_mut(k) {
                o.format = format;
                o.quantize = *quantize;
                o.expand = expand.clone();
            }
            let head = Head::new(
                cur.head.schema,
                cur.head.rules,
                cur.head.inputs.clone(),
                outputs,
                cur.head.next_id,
                cur.head.working_color_space,
            )?;
            if head == *cur.head {
                return Ok(Outcome::of(cur.clone()));
            }
            sized(Arc::new(head), cur.nodes.to_vec()).map(Outcome::of)
        }
        Edit::SetWorkingColorSpace { color_space } => {
            if cur.head.working_color_space == *color_space {
                return Ok(Outcome::of(cur.clone()));
            }
            let head = Head::new(
                cur.head.schema,
                cur.head.rules,
                cur.head.inputs.clone(),
                cur.head.outputs.clone(),
                cur.head.next_id,
                *color_space,
            )?;
            sized(Arc::new(head), cur.nodes.to_vec()).map(Outcome::of)
        }
        Edit::Replace { graph } => from_graph(engine, graph, Some(cur)).map(Outcome::of),
    }
}
