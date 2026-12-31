//! 選択範囲のグラフ展開・調整／塗り／消去／切り抜き適用・確定済みマスクのブラシ加筆と取り外し。

use std::collections::{BTreeMap, BTreeSet};

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, MAX_USER_NODE_ID, Node, NodeId, PortRef,
    check_backbone_insert_exclusive,
};
use kura_engine::geom::IPoint;
use kura_engine::mapping::{SpaceMap, TimeMap};
use kura_engine::ops::mask::fill::MaskFillBlend;
use kura_engine::ops::mask::refine::RefineParams;
use kura_engine::session::{
    CommitMode, Committed, Edit, Rev, Snapshot, SubgraphNode, SubgraphPort, SubgraphSplice,
};
use kura_engine::{Digest, Engine, EngineError, Monitor, Shape, ValueKind};
use serde_json::{Value as Json, json};

use super::super::{Editor, EditorError, State, commit_checked, commit_doc_checked};
use super::eval::{
    ensure_fixed_slot_in_graph, ensure_primary_slot_in_graph, evaluate_selection_expr,
    parse_mask_paint_actions,
};
use super::expr::{MaskSlotRequest, SelectionExpr};
use super::mask_view::{ensure_downstream_identity_for_layer, node_mask_port};
use super::state::{TimelineEntry, clear_active_and_published, require_single_image};

// ===== 選択範囲への適用 Step（すべて InsertSubgraph / AddNode 1 操作＝1 Undo 単位） =====

pub(in crate::edit::editor) fn port_to_subgraph(p: PortRef) -> SubgraphPort {
    match p {
        PortRef::Input { id } => SubgraphPort::Input { id },
        PortRef::Node { id } => SubgraphPort::Node { id },
    }
}

/// [`expand_expr_into_graph`] が返す展開済みマスクブランチ情報（末尾 `mask.refine` ID・生成ノード集合・基準ポート参照一覧）。
pub(in crate::edit::editor) type ExpandedMaskGraph =
    (NodeId, BTreeSet<NodeId>, Vec<(NodeId, usize)>);

/// 選択範囲の式木 `expr` を、末尾に恒等または反転 `mask.refine` を 1 個付けたノード群として `g` へ展開する（M22 段 2）。
pub(in crate::edit::editor) fn expand_expr_into_graph(
    expr: &SelectionExpr,
    g: &mut Graph,
    base_port: PortRef,
    flip_invert: bool,
) -> Result<ExpandedMaskGraph, EditorError> {
    // 既存の任意の `InputId`・ユーザー `NodeId` と絶対に衝突しない番兵を仮の基準ポートに使い、
    // `PrimaryMask` の `InputId` が `base_port` と一致して誤置換・`entry_ports` 混入するのを防ぐ（M22 段 3 R2-M2）。
    const BASE_SENTINEL: SubgraphPort = SubgraphPort::Node {
        id: NodeId(u32::MAX),
    };
    let mut sub_nodes = Vec::new();
    let root_idx =
        expr.expand_with_trailing_refine(BASE_SENTINEL, flip_invert, &mut sub_nodes, &mut |req| {
            match req {
                MaskSlotRequest::Primary(decode) => ensure_primary_slot_in_graph(g, decode),
                MaskSlotRequest::Fixed(hash) => ensure_fixed_slot_in_graph(g, hash),
            }
        })?;
    let base_id = g.next_id;
    let added = u32::try_from(sub_nodes.len())
        .map_err(|_| EditorError::TooLarge("マスクノードが多すぎます".into()))?;
    if base_id.saturating_add(added) >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let mut created_ids = BTreeSet::new();
    let mut entry_ports = Vec::new();
    for (i, sn) in sub_nodes.into_iter().enumerate() {
        let id = NodeId(base_id + i as u32);
        let mut inputs = Vec::with_capacity(sn.inputs.len());
        for (pidx, sp) in sn.inputs.into_iter().enumerate() {
            match sp {
                SubgraphPort::New { index } => {
                    inputs.push(PortRef::Node {
                        id: NodeId(base_id + index as u32),
                    });
                }
                other if other == BASE_SENTINEL => {
                    inputs.push(base_port);
                    entry_ports.push((id, pidx));
                }
                SubgraphPort::Input { id: in_id } => {
                    // PSD `-2` ユーザーマスク等の独立した Primary(Mask) 入力はチェーン入口 `entry_ports` に含めない
                    inputs.push(PortRef::Input { id: in_id });
                }
                SubgraphPort::Node { id: nid } => {
                    inputs.push(PortRef::Node { id: nid });
                }
            }
        }
        g.nodes.push(Node {
            id,
            op: sn.op,
            v: sn.v,
            params: sn.params,
            inputs,
            seed: sn.seed.unwrap_or(u64::from(id.0)),
            enabled: sn.enabled,
            meta: None,
        });
        created_ids.insert(id);
    }
    g.next_id = base_id + added;
    Ok((NodeId(base_id + root_idx as u32), created_ids, entry_ports))
}

/// 選択範囲適用用：式木が参照する `PrimaryMask` スロットを `head` から解決し、欠けていれば一時一覧へ記録する。
struct ApplyPrimarySlots {
    slots: Vec<InputSlot>,
    added_any: bool,
}

impl ApplyPrimarySlots {
    fn from_head(st: &State) -> Self {
        Self {
            slots: st.session.head().inputs().to_vec(),
            added_any: false,
        }
    }

    fn resolve(&mut self, st: &State, decode: &DecodeOptions) -> Result<InputId, EditorError> {
        let opt_digest = crate::edit::anchors::options_digest(decode)?;
        if !st.primary_pool.contains_key(&opt_digest) {
            return Err(EditorError::Invalid {
                message: "元のマスク入力が読み込まれていません".into(),
                issues: Vec::new(),
            });
        }
        if let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.role == InputRole::Primary && &s.decode == decode)
        {
            return Ok(slot.id);
        }
        let next_raw = self
            .slots
            .iter()
            .map(|s| s.id.0)
            .max()
            .map_or(0, |m| m.saturating_add(1));
        if self.slots.iter().any(|s| s.id.0 == next_raw) {
            return Err(EditorError::TooLarge(
                "入力スロット数が上限を超えています".into(),
            ));
        }
        let id = InputId(next_raw);
        self.slots.push(InputSlot {
            id,
            role: InputRole::Primary,
            decode: decode.clone(),
        });
        self.added_any = true;
        Ok(id)
    }

    fn resolve_fixed(&mut self, st: &State, hash: Digest) -> Result<InputId, EditorError> {
        let default_decode = DecodeOptions::default();
        let opt_digest = crate::edit::anchors::options_digest(&default_decode)?;
        if !st.fixed_pool.contains_key(&(hash, opt_digest)) {
            return Err(EditorError::Invalid {
                message: "固定マスク素材がセッションへ読み込まれていません".into(),
                issues: Vec::new(),
            });
        }
        if let Some(slot) = self
            .slots
            .iter()
            .find(|s| s.role == InputRole::Fixed { hash } && s.decode == default_decode)
        {
            return Ok(slot.id);
        }
        let next_raw = self
            .slots
            .iter()
            .map(|s| s.id.0)
            .max()
            .map_or(0, |m| m.saturating_add(1));
        if self.slots.iter().any(|s| s.id.0 == next_raw) {
            return Err(EditorError::TooLarge(
                "入力スロット数が上限を超えています".into(),
            ));
        }
        let id = InputId(next_raw);
        self.slots.push(InputSlot {
            id,
            role: InputRole::Fixed { hash },
            decode: default_decode,
        });
        self.added_any = true;
        Ok(id)
    }
}

/// 選択範囲サブグラフをコミットする。新規 `Primary` スロット追加が不要なら `Edit::InsertSubgraph`、
/// 削除済み元レイヤーの `-2` マスク再接続等でスロット追加が要る場合は `Edit::Replace` で 1 回の Undo として確定する。
fn commit_selection_subgraph(
    editor: &Editor,
    st: &mut State,
    primary_slots: ApplyPrimarySlots,
    nodes: Vec<SubgraphNode>,
    splice: SubgraphSplice,
    err_prefix: &str,
) -> Result<(kura_engine::session::Committed, Vec<NodeId>), EditorError> {
    if !primary_slots.added_any {
        let committed = editor
            .runtime
            .preview(|e| {
                commit_checked(
                    e,
                    st,
                    Edit::InsertSubgraph {
                        nodes,
                        splice: Some(splice),
                    },
                    CommitMode::Step,
                )
            })
            .map_err(|e| EditorError::from_engine(err_prefix, e))?;
        let created = committed.created.into_iter().collect();
        return Ok((committed, created));
    }
    let mut g = st.session.head().to_graph();
    g.inputs = primary_slots.slots;
    let base_id = g.next_id;
    let added = u32::try_from(nodes.len())
        .map_err(|_| EditorError::TooLarge("マスクノードが多すぎます".into()))?;
    if base_id.saturating_add(added) >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let mut new_nodes = Vec::with_capacity(nodes.len());
    for (i, sn) in nodes.into_iter().enumerate() {
        let id = NodeId(base_id + i as u32);
        let ins = sn
            .inputs
            .into_iter()
            .map(|p| match p {
                SubgraphPort::Input { id } => PortRef::Input { id },
                SubgraphPort::Node { id } => PortRef::Node { id },
                SubgraphPort::New { index } => PortRef::Node {
                    id: NodeId(base_id + index as u32),
                },
            })
            .collect();
        new_nodes.push(Node {
            id,
            op: sn.op,
            v: sn.v,
            params: sn.params,
            inputs: ins,
            seed: sn.seed.unwrap_or(u64::from(id.0)),
            enabled: sn.enabled,
            meta: None,
        });
    }
    let tail_id = match splice {
        SubgraphSplice::Output { output, new_index } => {
            let tail_id = NodeId(base_id + new_index as u32);
            if let Some(o) = g.outputs.iter_mut().find(|o| o.id == output) {
                o.from = PortRef::Node { id: tail_id };
            }
            tail_id
        }
        SubgraphSplice::ReplaceConsumers { port, new_index } => {
            let tail_id = NodeId(base_id + new_index as u32);
            let new_port = PortRef::Node { id: tail_id };
            for existing in &mut g.nodes {
                for p in &mut existing.inputs {
                    if *p == port {
                        *p = new_port;
                    }
                }
            }
            for o in &mut g.outputs {
                if o.from == port {
                    o.from = new_port;
                }
            }
            tail_id
        }
        SubgraphSplice::NodeInput {
            node,
            input_index,
            new_index,
        } => {
            let tail_id = NodeId(base_id + new_index as u32);
            let new_port = PortRef::Node { id: tail_id };
            if let Some(n) = g.nodes.iter_mut().find(|n| n.id == node) {
                if input_index < n.inputs.len() {
                    n.inputs[input_index] = new_port;
                } else if input_index == n.inputs.len() {
                    n.inputs.push(new_port);
                }
            }
            tail_id
        }
    };
    g.nodes.extend(new_nodes);
    g.next_id = base_id + added;
    g.sort_dfs()
        .map_err(|e| EditorError::from_engine(err_prefix, e))?;
    let committed = editor
        .runtime
        .preview(|e| commit_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
        .map_err(|e| EditorError::from_engine(err_prefix, e))?;
    // `Edit::InsertSubgraph` 分岐と対称に、つなぎ先末尾の代表ノード 1 件のみを返す（R2-M3）
    Ok((committed, vec![tail_id]))
}

/// 現在の `head` 文書のメインチェーン（出力 0 から入力 0 をたどる主チェーン）と挿入先 `(base_port, splice_is_tail, base_shape, backbone_len)` を解決する。
/// `at` がメインチェーン途中のとき、下流（`&links[at..]`）に座標系を変える有効操作がないことも確認する。
pub(super) fn resolve_insertion_boundary(
    editor: &Editor,
    st: &State,
    at: Option<usize>,
) -> Result<(PortRef, bool, Shape, usize), EditorError> {
    let head = st.session.head();
    let head_shapes = st.shapes_for(head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let links = head_plan
        .spine_space_chain(st.output)
        .ok_or_else(|| EditorError::Invalid {
            message: "この文書へ選択範囲を適用できません".into(),
            issues: Vec::new(),
        })?;
    let idx = at.unwrap_or(links.len());
    if idx > links.len() {
        return Err(EditorError::Invalid {
            message: format!(
                "挿入位置 {idx} が範囲の外です（メインチェーンの長さは {}）",
                links.len()
            ),
            issues: Vec::new(),
        });
    }
    let is_tail = idx == links.len();
    let base_port = if !is_tail {
        for link in &links[idx..] {
            if !link.enabled {
                continue;
            }
            if link.space != SpaceMap::Identity
                || link.input.kind() != link.output.kind()
                || link.op == "image.trim_alpha"
            {
                return Err(EditorError::Invalid {
                    message: "挿入位置の後ろに大きさや向きを変える操作があるため、選択範囲を適用できません（末尾へ追加してください）".into(),
                    issues: Vec::new(),
                });
            }
        }
        // M1：段 3 の BackboneUnit 規則と同じく、base_port の全消費先が直後単位の entry_ports と
        // 完全一致すること（非単位共有分岐点・孤立ノード・別出力を無断で張り替えないこと）を検証する
        check_backbone_insert_exclusive(&head.to_graph(), idx)
            .map_err(|e| EditorError::from_engine("この位置へ選択範囲を途中挿入できません", e))?
    } else if idx == 0 {
        // 先頭リンクの入力 0、または空文書なら出力 0 の参照ポート
        if let Some(first) = links.first() {
            head_plan
                .node_inputs(first.node)
                .and_then(|ins| ins.first().copied())
                .ok_or_else(|| EditorError::Failed("先頭ノードの入力 0 がありません".into()))?
        } else {
            head.outputs()
                .iter()
                .find(|o| o.id == st.output)
                .map(|o| o.from)
                .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?
        }
    } else {
        PortRef::Node {
            id: links[idx - 1].node,
        }
    };
    let base_shape = super::super::histogram::port_shape(&head_plan, &head_shapes, base_port)
        .ok_or_else(|| EditorError::Failed("挿入位置の形がありません".into()))?;
    if !matches!(base_shape, Shape::Image { .. }) {
        return Err(EditorError::Invalid {
            message: "選択範囲は 1 枚の画像にだけ使えます".into(),
            issues: Vec::new(),
        });
    }
    Ok((base_port, is_tail, base_shape, links.len()))
}

/// マスク付き調整・効果として適用可能な操作かを検証する（`docs/editing.md` §21.5）。
/// - 調整（`adjust.*`）または効果（`filter.*`）で、必須入力 1 つ（`ValueKind::Image` 受理）
/// - `op.infer` の結果が `SpaceMap::Identity`・`TimeMap::Identity` かつ同じ `(w, h)` の `Shape::Image`
pub(in crate::edit::editor) fn check_masked_adjust_op(
    engine: &Engine,
    op: &str,
    v: u16,
    params: &Json,
    base_shape: Shape,
) -> Result<(), EditorError> {
    if !(op.starts_with("adjust.") || op.starts_with("filter.")) {
        return Err(EditorError::Invalid {
            message: format!("操作 {op} は選択範囲のマスク付き調整・効果に対応していません"),
            issues: Vec::new(),
        });
    }
    let resolved =
        engine
            .registry()
            .resolve(op, v, params)
            .map_err(|issue| EditorError::Invalid {
                message: format!("操作 {op} v{v} を使えません：{}", issue.message),
                issues: vec![issue],
            })?;
    let imp = match resolved {
        kura_engine::op::Resolved::Direct(imp, _) | kura_engine::op::Resolved::Migrated(imp, _) => {
            imp
        }
    };
    let sig = imp.signature();
    let required: Vec<_> = sig.inputs.iter().filter(|p| !p.optional).collect();
    if required.len() != 1 || !required[0].accepts.contains(&ValueKind::Image) {
        return Err(EditorError::Invalid {
            message: format!("操作 {op} は 1 入力の画像操作ではありません"),
            issues: Vec::new(),
        });
    }
    let mut probe = Graph::new_single();
    probe
        .push_linear(op, v, params.clone(), 0)
        .map_err(|e| EditorError::from_engine("操作の形を確認できません", e))?;
    let plan = engine
        .compile(&probe, &BTreeMap::from([(InputId(0), base_shape)]))
        .map_err(|issues| EditorError::Invalid {
            message: format!("操作 {op} の形を推論できません"),
            issues: issues.0,
        })?;
    let out_shape = plan.node_shape(NodeId(1));
    let maps = plan.node_maps(NodeId(1));
    let same_dims = match (base_shape, out_shape) {
        (Shape::Image { w: bw, h: bh, .. }, Some(Shape::Image { w: ow, h: oh, .. })) => {
            bw == ow && bh == oh
        }
        _ => false,
    };
    if maps != Some((SpaceMap::Identity, TimeMap::Identity)) || !same_dims {
        return Err(EditorError::Invalid {
            message: format!(
                "操作 {op} は画像の大きさや座標を変えるため、マスク付き調整にできません"
            ),
            issues: Vec::new(),
        });
    }
    Ok(())
}

/// 選択範囲をクリアし、適用直前の選択範囲を統合 `⌘Z` タイムラインへ記録する共通後処理。
pub(in crate::edit::editor) fn finish_selection_apply(
    editor: &Editor,
    st: &mut State,
    before_rev: Rev,
    committed: Committed,
    saved: SelectionExpr,
    full: (u64, u64),
) {
    st.session.seal();
    clear_active_and_published(editor, st);
    st.selection.undo_stack.clear();
    st.selection.redo_stack.clear();
    if !committed.noop {
        st.selection.push_timeline(TimelineEntry::Apply {
            before_rev,
            after_rev: committed.rev,
            saved: Some(saved),
            canvas: full,
        });
    }
}

/// `Step::ApplySelectionAdjust`：マスク付き調整・効果ダイヤモンドを `Edit::InsertSubgraph` 1 操作で挿入する。
pub(in crate::edit::editor) fn apply_selection_adjust(
    editor: &Editor,
    st: &mut State,
    op: String,
    v: u16,
    params: Json,
    at: Option<usize>,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;
    let (base_port, is_tail, base_shape, _) = resolve_insertion_boundary(editor, st, at)?;
    editor
        .runtime
        .preview(|e| check_masked_adjust_op(e, &op, v, &params, base_shape))?;

    let sub_base = port_to_subgraph(base_port);
    let mut nodes = Vec::new();
    let mut pslots = ApplyPrimarySlots::from_head(st);
    let refine_idx =
        expr.expand_with_trailing_refine(sub_base, false, &mut nodes, &mut |req| match req {
            MaskSlotRequest::Primary(d) => pslots.resolve(st, d),
            MaskSlotRequest::Fixed(h) => pslots.resolve_fixed(st, h),
        })?;
    let op_idx = nodes.len();
    nodes.push(SubgraphNode {
        op,
        v,
        params,
        inputs: vec![sub_base],
        seed: None,
        enabled: true,
    });
    let blend_params = serde_json::to_value(kura_engine::ops::layer::blend::BlendParams {
        mode: kura_engine::ops::layer::blend::LayerBlendMode::Normal,
        composite: kura_engine::ops::layer::blend::LayerComposite::Over,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))?;
    let blend_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "layer.blend".into(),
        v: 2,
        params: blend_params,
        inputs: vec![
            sub_base,
            SubgraphPort::New { index: op_idx },
            SubgraphPort::New { index: refine_idx },
        ],
        seed: None,
        enabled: true,
    });
    let splice = if is_tail {
        SubgraphSplice::Output {
            output: st.output,
            new_index: blend_idx,
        }
    } else {
        SubgraphSplice::ReplaceConsumers {
            port: base_port,
            new_index: blend_idx,
        }
    };
    let before_rev = st.session.head_rev();
    let (committed, created) = commit_selection_subgraph(
        editor,
        st,
        pslots,
        nodes,
        splice,
        "選択範囲へ調整を適用できません",
    )?;
    finish_selection_apply(editor, st, before_rev, committed, expr, full);
    Ok(created)
}

/// `Step::ApplySelectionFill`：選択範囲を塗る（末尾 `mask.refine` ＋ `mask.fill` を `InsertSubgraph` 1 操作で挿入）。
pub(in crate::edit::editor) fn apply_selection_fill(
    editor: &Editor,
    st: &mut State,
    color: [u8; 4],
    opacity: f64,
    blend: MaskFillBlend,
    at: Option<usize>,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;
    let (base_port, is_tail, _, _) = resolve_insertion_boundary(editor, st, at)?;
    let sub_base = port_to_subgraph(base_port);
    let mut nodes = Vec::new();
    let mut pslots = ApplyPrimarySlots::from_head(st);
    let refine_idx =
        expr.expand_with_trailing_refine(sub_base, false, &mut nodes, &mut |req| match req {
            MaskSlotRequest::Primary(d) => pslots.resolve(st, d),
            MaskSlotRequest::Fixed(h) => pslots.resolve_fixed(st, h),
        })?;
    let fill_params = serde_json::to_value(kura_engine::ops::mask::fill::FillParams {
        color,
        opacity,
        blend,
    })
    .map_err(|e| EditorError::Failed(format!("mask.fill の引数を直列化できません: {e}")))?;
    let fill_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "mask.fill".into(),
        v: 1,
        params: fill_params,
        inputs: vec![sub_base, SubgraphPort::New { index: refine_idx }],
        seed: None,
        enabled: true,
    });
    let splice = if is_tail {
        SubgraphSplice::Output {
            output: st.output,
            new_index: fill_idx,
        }
    } else {
        SubgraphSplice::ReplaceConsumers {
            port: base_port,
            new_index: fill_idx,
        }
    };
    let before_rev = st.session.head_rev();
    let (committed, created) =
        commit_selection_subgraph(editor, st, pslots, nodes, splice, "選択範囲を塗れません")?;
    finish_selection_apply(editor, st, before_rev, committed, expr, full);
    Ok(created)
}

/// `Step::ApplySelectionErase`：選択範囲を消す（末尾 `mask.refine` ＋ `mask.erase` を `InsertSubgraph` 1 操作で挿入）。
pub(in crate::edit::editor) fn apply_selection_erase(
    editor: &Editor,
    st: &mut State,
    opacity: f64,
    at: Option<usize>,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;
    let (base_port, is_tail, _, _) = resolve_insertion_boundary(editor, st, at)?;
    let sub_base = port_to_subgraph(base_port);
    let mut nodes = Vec::new();
    let mut pslots = ApplyPrimarySlots::from_head(st);
    let refine_idx =
        expr.expand_with_trailing_refine(sub_base, false, &mut nodes, &mut |req| match req {
            MaskSlotRequest::Primary(d) => pslots.resolve(st, d),
            MaskSlotRequest::Fixed(h) => pslots.resolve_fixed(st, h),
        })?;
    let erase_params = serde_json::to_value(kura_engine::ops::mask::erase::EraseParams { opacity })
        .map_err(|e| EditorError::Failed(format!("mask.erase の引数を直列化できません: {e}")))?;
    let erase_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "mask.erase".into(),
        v: 1,
        params: erase_params,
        inputs: vec![sub_base, SubgraphPort::New { index: refine_idx }],
        seed: None,
        enabled: true,
    });
    let splice = if is_tail {
        SubgraphSplice::Output {
            output: st.output,
            new_index: erase_idx,
        }
    } else {
        SubgraphSplice::ReplaceConsumers {
            port: base_port,
            new_index: erase_idx,
        }
    };
    let before_rev = st.session.head_rev();
    let (committed, created) =
        commit_selection_subgraph(editor, st, pslots, nodes, splice, "選択範囲を消せません")?;
    finish_selection_apply(editor, st, before_rev, committed, expr, full);
    Ok(created)
}

/// `Step::ApplySelectionCrop`：選択範囲で切り抜く。
/// - 単一の無ぼかし整数矩形（`morph == 0`, `feather == 0`, `!invert`）：`image.crop` 1 ノード（不透明形式を維持）。
/// - それ以外：等倍（レベル 0）で正確な外接矩形 `bounds` を確定し、反転 `mask.refine` → `mask.erase` → `image.crop` を
///   `InsertSubgraph` 1 操作で挿入する（空なら拒否）。
pub(in crate::edit::editor) fn apply_selection_crop(
    editor: &Editor,
    st: &mut State,
    mon: &dyn Monitor,
) -> Result<Vec<NodeId>, EditorError> {
    let (full, _) = require_single_image(st)?;
    let expr = st
        .selection
        .effective_expr()
        .cloned()
        .ok_or_else(|| EditorError::Invalid {
            message: "選択範囲がありません".into(),
            issues: Vec::new(),
        })?;
    expr.check_limits()?;
    let (base_port, _, _, links_len) = resolve_insertion_boundary(editor, st, None)?;
    let before_rev = st.session.head_rev();

    // 高速・不透明維持経路：単一無ぼかし整数矩形
    if let Some(maybe_rect) = expr.single_integer_rect(full.0, full.1) {
        let Some(bounds) = maybe_rect else {
            return Err(EditorError::Invalid {
                message: "選択範囲が空のため切り抜けません".into(),
                issues: Vec::new(),
            });
        };
        let crop_edit = Edit::AddNode {
            at: links_len,
            op: "image.crop".into(),
            v: 1,
            params: json!({
                "rect": { "x": bounds.x, "y": bounds.y, "w": bounds.w, "h": bounds.h }
            }),
            seed: None,
            extra_inputs: Vec::new(),
        };
        let committed = editor
            .runtime
            .preview(|e| commit_checked(e, st, crop_edit, CommitMode::Step))
            .map_err(|e| EditorError::from_engine("選択範囲で切り抜けません", e))?;
        finish_selection_apply(editor, st, before_rev, committed, expr, full);
        return Ok(committed.created.into_iter().collect());
    }

    // 一般経路：レベル 0（等倍）で正確な外接矩形を算出してから反転 mask.erase + image.crop を 1 操作挿入
    let eval = evaluate_selection_expr(editor, st, &expr, full, 0, mon)?;
    let Some(bounds) = eval.bounds else {
        return Err(EditorError::Invalid {
            message: "選択範囲が空のため切り抜けません".into(),
            issues: Vec::new(),
        });
    };
    let sub_base = port_to_subgraph(base_port);
    let mut nodes = Vec::new();
    let mut pslots = ApplyPrimarySlots::from_head(st);
    // 選択範囲の「外側」を消すため末尾 mask.refine の invert を反転する
    let refine_inv_idx =
        expr.expand_with_trailing_refine(sub_base, true, &mut nodes, &mut |req| match req {
            MaskSlotRequest::Primary(d) => pslots.resolve(st, d),
            MaskSlotRequest::Fixed(h) => pslots.resolve_fixed(st, h),
        })?;
    let erase_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "mask.erase".into(),
        v: 1,
        params: json!({ "opacity": 1.0 }),
        inputs: vec![
            sub_base,
            SubgraphPort::New {
                index: refine_inv_idx,
            },
        ],
        seed: None,
        enabled: true,
    });
    let crop_idx = nodes.len();
    nodes.push(SubgraphNode {
        op: "image.crop".into(),
        v: 1,
        params: json!({
            "rect": { "x": bounds.x, "y": bounds.y, "w": bounds.w, "h": bounds.h }
        }),
        inputs: vec![SubgraphPort::New { index: erase_idx }],
        seed: None,
        enabled: true,
    });
    let (committed, created) = commit_selection_subgraph(
        editor,
        st,
        pslots,
        nodes,
        SubgraphSplice::Output {
            output: st.output,
            new_index: crop_idx,
        },
        "選択範囲で切り抜けません",
    )?;
    finish_selection_apply(editor, st, before_rev, committed, expr, full);
    Ok(created)
}

// ===== 確定済みマスクへのブラシ加筆（段 6：`［ブラシで直す］`）＆マスク取り外し（段 6：`［マスクを外す］`） =====

/// グラフ内でノード `id` を参照している箇所（ノード入力＋出力）の総数を数える。
pub(super) fn consumer_count(snap: &Snapshot, id: NodeId) -> usize {
    let target = PortRef::Node { id };
    let node_refs = snap
        .nodes()
        .map(|n| n.inputs.iter().filter(|&&p| p == target).count())
        .sum::<usize>();
    let out_refs = snap.outputs().iter().filter(|o| o.from == target).count();
    node_refs + out_refs
}

/// `Step::PaintNodeMask`：確定済みマスク付き操作（`layer.blend` / `mask.fill` / `mask.erase`）のマスクブランチへブラシストロークを 1 操作で加筆する。
pub(in crate::edit::editor) fn paint_node_mask(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
    raw_actions: Vec<Json>,
) -> Result<Vec<NodeId>, EditorError> {
    let validated = parse_mask_paint_actions(raw_actions)?;
    let actions_json: Vec<Json> = validated
        .iter()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| EditorError::Failed(format!("マスクブラシの引数を直列化できません: {e}")))?;

    let head = st.session.head().clone();
    let head_shapes = st.shapes_for(&head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let g = head.to_graph();
    ensure_downstream_identity_for_layer(
        &head_plan,
        &g,
        st.output,
        node,
        "この文書のマスクをブラシで編集できません",
        "後ろに大きさや向きを変える操作があるため、この操作のマスクはキャンバス上でブラシ編集できません",
    )?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let target = by_id
        .get(&node)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node.0),
            issues: Vec::new(),
        })?;
    if target.meta.as_ref().is_some_and(|m| m.locked) {
        return Err(EditorError::Invalid {
            message: "ロックされたレイヤーのマスクはブラシで編集できません".into(),
            issues: Vec::new(),
        });
    }
    let (mask_port_idx, mask_port) =
        node_mask_port(target).ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} にはマスクがありません", node.0),
            issues: Vec::new(),
        })?;

    let edit = match mask_port {
        PortRef::Node { id: mask_id } => {
            let mask_node = by_id.get(&mask_id).copied().ok_or_else(|| {
                EditorError::Failed(format!("マスクノード {} が見つかりません", mask_id.0))
            })?;
            if mask_node.op == "mask.refine" && consumer_count(&head, mask_id) == 1 {
                let rp: RefineParams =
                    serde_json::from_value(mask_node.params.clone()).unwrap_or_default();
                if !mask_node.enabled || !rp.invert {
                    // 非反転の mask.refine の手前へ挿入または既存 mask.paint へ追記（羽根ぼかし・膨張収縮がストロークにも効く）
                    let pre_port = *mask_node.inputs.first().ok_or_else(|| {
                        EditorError::Failed("mask.refine の入力 0 がありません".into())
                    })?;
                    if let PortRef::Node { id: pre_id } = pre_port
                        && let Some(pre_node) = by_id.get(&pre_id).copied()
                        && pre_node.op == "mask.paint"
                        && pre_node.enabled
                        && consumer_count(&head, pre_id) == 1
                    {
                        Edit::AppendItems {
                            node: pre_id,
                            field: "actions".into(),
                            items: actions_json,
                        }
                    } else {
                        Edit::InsertSubgraph {
                            nodes: vec![SubgraphNode {
                                op: "mask.paint".into(),
                                v: 1,
                                params: json!({ "actions": actions_json }),
                                inputs: vec![port_to_subgraph(pre_port)],
                                seed: None,
                                enabled: true,
                            }],
                            splice: Some(SubgraphSplice::NodeInput {
                                node: mask_id,
                                input_index: 0,
                                new_index: 0,
                            }),
                        }
                    }
                } else {
                    // 反転済み mask.refine の手前に描くと足す／引くが画面と逆になるため、後ろに mask.paint → 新 mask.refine(恒等) を投入する
                    Edit::InsertSubgraph {
                        nodes: vec![
                            SubgraphNode {
                                op: "mask.paint".into(),
                                v: 1,
                                params: json!({ "actions": actions_json }),
                                inputs: vec![SubgraphPort::Node { id: mask_id }],
                                seed: None,
                                enabled: true,
                            },
                            SubgraphNode {
                                op: "mask.refine".into(),
                                v: 1,
                                params: json!({ "morph": 0, "feather": 0.0, "invert": false }),
                                inputs: vec![SubgraphPort::New { index: 0 }],
                                seed: None,
                                enabled: true,
                            },
                        ],
                        splice: Some(SubgraphSplice::NodeInput {
                            node,
                            input_index: mask_port_idx,
                            new_index: 1,
                        }),
                    }
                }
            } else if mask_node.op == "mask.paint"
                && mask_node.enabled
                && consumer_count(&head, mask_id) == 1
            {
                Edit::AppendItems {
                    node: mask_id,
                    field: "actions".into(),
                    items: actions_json,
                }
            } else {
                Edit::InsertSubgraph {
                    nodes: vec![SubgraphNode {
                        op: "mask.paint".into(),
                        v: 1,
                        params: json!({ "actions": actions_json }),
                        inputs: vec![SubgraphPort::Node { id: mask_id }],
                        seed: None,
                        enabled: true,
                    }],
                    splice: Some(SubgraphSplice::NodeInput {
                        node,
                        input_index: mask_port_idx,
                        new_index: 0,
                    }),
                }
            }
        }
        PortRef::Input { id: in_id } => Edit::InsertSubgraph {
            nodes: vec![SubgraphNode {
                op: "mask.paint".into(),
                v: 1,
                params: json!({ "actions": actions_json }),
                inputs: vec![SubgraphPort::Input { id: in_id }],
                seed: None,
                enabled: true,
            }],
            splice: Some(SubgraphSplice::NodeInput {
                node,
                input_index: mask_port_idx,
                new_index: 0,
            }),
        },
    };

    let committed = editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("マスクへブラシを加筆できません", e))?;
    Ok(committed.created.into_iter().collect())
}

/// `Step::RemoveNodeMask`：`layer.blend(prev, op(prev), mask_branch)` のマスクと合成ノードを外し、`op(prev)` をメインチェーンへ 1 Undo 単位で昇格する。
pub(in crate::edit::editor) fn remove_node_mask(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
) -> Result<Vec<NodeId>, EditorError> {
    let head = st.session.head().clone();
    let blend = head
        .nodes()
        .find(|n| n.id == node)
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node.0),
            issues: Vec::new(),
        })?;
    if blend.meta.is_some_and(|m| m.locked) {
        return Err(EditorError::Invalid {
            message: "ロックされたレイヤーのマスクは外せません".into(),
            issues: Vec::new(),
        });
    }
    if blend.op != "layer.blend"
        || blend.inputs.len() < 3
        || consumer_count(&head, node) == 0
        || !super::super::image_tools::blend_offset_is_zero(&head, node)
    {
        return Err(EditorError::Invalid {
            message: format!("ノード {} はマスク付き調整ではありません", node.0),
            issues: Vec::new(),
        });
    }
    let prev = blend.inputs[0];
    let PortRef::Node { id: op_id } = blend.inputs[1] else {
        return Err(EditorError::Invalid {
            message: "マスク付き調整の操作ノードが見つかりません".into(),
            issues: Vec::new(),
        });
    };
    let op_node = head
        .nodes()
        .find(|n| n.id == op_id)
        .ok_or_else(|| EditorError::Invalid {
            message: format!("操作ノード {} が見つかりません", op_id.0),
            issues: Vec::new(),
        })?;
    let extra_inputs_fixed = op_node
        .inputs
        .iter()
        .skip(1)
        .all(|p| matches!(p, PortRef::Input { .. }));
    if op_node.inputs.is_empty()
        || op_node.inputs.first().copied() != Some(prev)
        || !extra_inputs_fixed
        || consumer_count(&head, op_id) != 1
    {
        return Err(EditorError::Invalid {
            message: "標準のマスク付き調整ダイヤモンドではないためマスクを外せません".into(),
            issues: Vec::new(),
        });
    }
    editor
        .runtime
        .preview(|e| {
            commit_doc_checked(
                e,
                st,
                Edit::RemoveSubgraph {
                    node,
                    replacement: Some(PortRef::Node { id: op_id }),
                },
                CommitMode::Step,
            )
        })
        .map_err(|e| EditorError::from_engine("マスクを外せません", e))?;
    // メインチェーンへ昇格した `op_id` を選択維持できるよう返す
    Ok(vec![op_id])
}
