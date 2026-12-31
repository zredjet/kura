//! マスクブランチの自由変形・ワープ格子および選択範囲内画素の切り出し自由変形（M24 段 4）。

use std::collections::BTreeMap;

use kura_engine::doc::{Graph, LayerRole, MAX_USER_NODE_ID, Node, NodeId, NodeMeta, PortRef};
use kura_engine::geom::IPoint;
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, WarpFilter};
use kura_engine::ops::image::transform::TransformParams;
use kura_engine::ops::image::warp::WarpParams;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::session::{Edit, NodeParamUpdate, SubgraphNode, SubgraphSplice};
use kura_engine::{Dim, EngineError, Shape};
use serde_json::{Value as Json, json};

use super::super::audio::handles::HandleMode;
use super::super::layers::{ChainTarget, LayerKind, PaintTarget};
use super::super::{
    Editor, EditorError, State, commit_checked, commit_doc_checked, ensure_plan, preview_checked,
};
use super::apply::{
    consumer_count, expand_expr_into_graph, finish_selection_apply, port_to_subgraph,
    resolve_insertion_boundary,
};
use super::mask_view::{
    ensure_downstream_identity, ensure_downstream_identity_for_layer,
    ensure_downstream_identity_including, node_mask_port,
};
use super::state::require_single_image;

// ===== マスクブランチの自由変形・ワープ & 選択範囲内画素の切り出し自由変形（M24 段 4。docs/editing.md §24.5） =====

fn push_graph_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    inputs: Vec<PortRef>,
    params: Json,
    meta: Option<NodeMeta>,
) -> Result<NodeId, EditorError> {
    if g.next_id >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let id = NodeId(g.next_id);
    g.next_id += 1;
    let meta = NodeMeta::normalize(meta, id).map_err(|issue| EditorError::Invalid {
        message: issue.message.clone(),
        issues: vec![issue],
    })?;
    g.nodes.push(Node {
        id,
        op: op.to_string(),
        v,
        params,
        inputs,
        seed: u64::from(id.0),
        enabled: true,
        meta,
    });
    Ok(id)
}

fn preview_or_commit_mask_edit(
    editor: &Editor,
    st: &mut State,
    edit: Edit,
    mode: HandleMode,
    what: &str,
) -> Result<Vec<NodeId>, EditorError> {
    editor
        .runtime
        .preview(|e| match mode {
            HandleMode::Preview => preview_checked(e, st, edit).map(|()| Vec::new()),
            HandleMode::Commit(m) => {
                commit_doc_checked(e, st, edit, m).map(|c| c.created.into_iter().collect())
            }
        })
        .map_err(|e| EditorError::from_engine(what, e))
}

fn cancel_mask_preview(editor: &Editor, st: &mut State) -> Result<Vec<NodeId>, EditorError> {
    st.paint_stream = None;
    if st.session.cancel_preview().is_some() {
        editor
            .runtime
            .preview(|e| ensure_plan(e, st))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?;
    }
    Ok(Vec::new())
}

/// `Step::TransformNodeMask`：レイヤーマスク・確定済みマスクブランチ末尾への自由変形（`canvas: Keep, outside: Mask`）。
pub(in crate::edit::editor) fn transform_node_mask(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
    corners: [[f64; 2]; 4],
    filter: WarpFilter,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(EditorError::Invalid {
            message: "音声のエディタではマスクを変形できません".into(),
            issues: Vec::new(),
        });
    }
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
        "この文書のマスクを変形できません",
        "後ろに大きさや向きを変える操作があるため、この操作のマスクはキャンバス上で変形できません",
    )?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let target = by_id
        .get(&node)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node.0),
            issues: Vec::new(),
        })?;
    let ancestor_locked = super::super::layers::tree::parse_graph(&g, st.output)
        .is_some_and(|p| p.is_effectively_locked(node));
    if target.meta.as_ref().is_some_and(|m| m.locked) || ancestor_locked {
        return Err(EditorError::Invalid {
            message: "ロックされたレイヤーのマスクは変形できません".into(),
            issues: Vec::new(),
        });
    }
    let (mask_port_idx, mask_port) =
        node_mask_port(target).ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} にはマスクがありません", node.0),
            issues: Vec::new(),
        })?;
    let params = TransformParams {
        corners,
        canvas: TransformCanvas::Keep,
        outside: OutsideFill::Mask,
        filter,
        preview_bounds: None,
    };

    if let PortRef::Node { id: mid } = mask_port
        && let Some(mn) = by_id.get(&mid).copied()
        && mn.op == "image.transform"
        && mn.enabled
        && consumer_count(&head, mid) == 1
    {
        let updates = vec![
            NodeParamUpdate {
                node: mid,
                key: "corners".into(),
                value: json!(params.corners),
            },
            NodeParamUpdate {
                node: mid,
                key: "canvas".into(),
                value: json!("keep"),
            },
            NodeParamUpdate {
                node: mid,
                key: "outside".into(),
                value: json!("mask"),
            },
            NodeParamUpdate {
                node: mid,
                key: "filter".into(),
                value: serde_json::to_value(params.filter)
                    .map_err(|e| EditorError::Failed(format!("filter を直列化できません: {e}")))?,
            },
        ];
        return preview_or_commit_mask_edit(
            editor,
            st,
            Edit::SetMultiParams { updates },
            mode,
            "マスクの自由変形を更新できません",
        );
    }

    if kura_engine::ops::image::transform::is_identity(&params) {
        return cancel_mask_preview(editor, st);
    }

    let params_json = serde_json::to_value(&params).map_err(|e| {
        EditorError::Failed(format!("image.transform の引数を直列化できません: {e}"))
    })?;
    let edit = Edit::InsertSubgraph {
        nodes: vec![SubgraphNode {
            op: "image.transform".into(),
            v: 1,
            params: params_json,
            inputs: vec![port_to_subgraph(mask_port)],
            seed: None,
            enabled: true,
        }],
        splice: Some(SubgraphSplice::NodeInput {
            node,
            input_index: mask_port_idx,
            new_index: 0,
        }),
    };
    preview_or_commit_mask_edit(editor, st, edit, mode, "マスクを自由変形できません")
}

/// `Step::WarpNodeMask`：レイヤーマスク・確定済みマスクブランチ末尾へのワープ（`canvas: Keep, outside: Mask`）。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor) fn warp_node_mask(
    editor: &Editor,
    st: &mut State,
    node: NodeId,
    cols: u8,
    rows: u8,
    points: Vec<[f64; 2]>,
    filter: WarpFilter,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(EditorError::Invalid {
            message: "音声のエディタではマスクをワープできません".into(),
            issues: Vec::new(),
        });
    }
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
        "この文書のマスクをワープできません",
        "後ろに大きさや向きを変える操作があるため、この操作のマスクはキャンバス上でワープできません",
    )?;
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let target = by_id
        .get(&node)
        .copied()
        .ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} が見つかりません", node.0),
            issues: Vec::new(),
        })?;
    let ancestor_locked = super::super::layers::tree::parse_graph(&g, st.output)
        .is_some_and(|p| p.is_effectively_locked(node));
    if target.meta.as_ref().is_some_and(|m| m.locked) || ancestor_locked {
        return Err(EditorError::Invalid {
            message: "ロックされたレイヤーのマスクはワープできません".into(),
            issues: Vec::new(),
        });
    }
    let (mask_port_idx, mask_port) =
        node_mask_port(target).ok_or_else(|| EditorError::Invalid {
            message: format!("ノード {} にはマスクがありません", node.0),
            issues: Vec::new(),
        })?;
    let params = WarpParams {
        cols,
        rows,
        points,
        canvas: TransformCanvas::Keep,
        outside: OutsideFill::Mask,
        filter,
        preview_bounds: None,
        preview_level: 0,
    };

    if let PortRef::Node { id: mid } = mask_port
        && let Some(mn) = by_id.get(&mid).copied()
        && mn.op == "image.warp"
        && mn.enabled
        && consumer_count(&head, mid) == 1
    {
        let updates = vec![
            NodeParamUpdate {
                node: mid,
                key: "cols".into(),
                value: json!(params.cols),
            },
            NodeParamUpdate {
                node: mid,
                key: "rows".into(),
                value: json!(params.rows),
            },
            NodeParamUpdate {
                node: mid,
                key: "points".into(),
                value: json!(params.points),
            },
            NodeParamUpdate {
                node: mid,
                key: "canvas".into(),
                value: json!("keep"),
            },
            NodeParamUpdate {
                node: mid,
                key: "outside".into(),
                value: json!("mask"),
            },
            NodeParamUpdate {
                node: mid,
                key: "filter".into(),
                value: serde_json::to_value(params.filter)
                    .map_err(|e| EditorError::Failed(format!("filter を直列化できません: {e}")))?,
            },
        ];
        return preview_or_commit_mask_edit(
            editor,
            st,
            Edit::SetMultiParams { updates },
            mode,
            "マスクのワープを更新できません",
        );
    }

    if kura_engine::ops::image::warp::is_identity(&params) {
        return cancel_mask_preview(editor, st);
    }

    let params_json = serde_json::to_value(&params)
        .map_err(|e| EditorError::Failed(format!("image.warp の引数を直列化できません: {e}")))?;
    let edit = Edit::InsertSubgraph {
        nodes: vec![SubgraphNode {
            op: "image.warp".into(),
            v: 1,
            params: params_json,
            inputs: vec![port_to_subgraph(mask_port)],
            seed: None,
            enabled: true,
        }],
        splice: Some(SubgraphSplice::NodeInput {
            node,
            input_index: mask_port_idx,
            new_index: 0,
        }),
    };
    preview_or_commit_mask_edit(editor, st, edit, mode, "マスクをワープできません")
}

/// 選択画素の自由変形 1 単位ダイヤモンド（`M` → `M_inv` → `E` → `C` → `T` → `F` → `out(mix, role=SelectionTransform)`）を `g` へ追加し、`out` のノード ID を返す。
fn push_selection_transform_diamond(
    g: &mut Graph,
    prev: PortRef,
    m_id: NodeId,
    t_params_json: Json,
) -> Result<NodeId, EditorError> {
    let m_inv = push_graph_node(
        g,
        "mask.refine",
        1,
        vec![PortRef::Node { id: m_id }],
        json!({ "morph": 0, "feather": 0.0, "invert": true }),
        None,
    )?;
    let e_id = push_graph_node(
        g,
        "mask.erase",
        1,
        vec![prev, PortRef::Node { id: m_id }],
        json!({ "opacity": 1.0 }),
        None,
    )?;
    let c_id = push_graph_node(
        g,
        "mask.erase",
        1,
        vec![prev, PortRef::Node { id: m_inv }],
        json!({ "opacity": 1.0 }),
        None,
    )?;
    let t_id = push_graph_node(
        g,
        "image.transform",
        1,
        vec![PortRef::Node { id: c_id }],
        t_params_json,
        None,
    )?;
    let blend_over = serde_json::to_value(BlendParams {
        mode: LayerBlendMode::Normal,
        composite: LayerComposite::Over,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))?;
    let f_id = push_graph_node(
        g,
        "layer.blend",
        2,
        vec![PortRef::Node { id: e_id }, PortRef::Node { id: t_id }],
        blend_over,
        None,
    )?;
    let blend_mix = serde_json::to_value(BlendParams {
        mode: LayerBlendMode::Normal,
        composite: LayerComposite::Mix,
        opacity: 1.0,
        offset: IPoint { x: 0, y: 0 },
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))?;
    push_graph_node(
        g,
        "layer.blend",
        2,
        vec![prev, PortRef::Node { id: f_id }],
        blend_mix,
        Some(NodeMeta {
            name: None,
            locked: false,
            role: Some(LayerRole::SelectionTransform),
        }),
    )
}

/// `Step::TransformSelectedPixels`：選択範囲内の画素を切り出して自由変形する（外殻 `mix` 包摂の 1 単位ダイヤモンド DAG）。
/// - `HandleMode::Preview`：ドラッグ中の仮表示（選択範囲は解除せず、`Esc`/`CancelPreview` で 0 汚染取消可能）。
/// - `HandleMode::Commit`：1 回の Undo で確定し選択範囲を自動解除（`UnifiedUndo` 1 回で文書戻し＋選択復元）。
pub(in crate::edit::editor) fn transform_selected_pixels(
    editor: &Editor,
    st: &mut State,
    target: PaintTarget,
    corners: [[f64; 2]; 4],
    filter: WarpFilter,
    mode: HandleMode,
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

    let t_params = TransformParams {
        corners,
        canvas: TransformCanvas::Keep,
        outside: OutsideFill::Transparent,
        filter,
        preview_bounds: None,
    };
    if kura_engine::ops::image::transform::is_identity(&t_params) {
        return cancel_mask_preview(editor, st);
    }
    let t_params_json = serde_json::to_value(&t_params).map_err(|e| {
        EditorError::Failed(format!("image.transform の引数を直列化できません: {e}"))
    })?;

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

    let mut g = head.to_graph();
    let out_id = match target {
        PaintTarget::BackboneTail => {
            let (prev, _, _, _) = resolve_insertion_boundary(editor, st, None)?;
            let (m_id, _, _) = expand_expr_into_graph(&expr, &mut g, prev, false)?;
            let out_id = push_selection_transform_diamond(&mut g, prev, m_id, t_params_json)?;
            if let Some(o) = g.outputs.iter_mut().find(|o| o.id == st.output) {
                o.from = PortRef::Node { id: out_id };
            }
            out_id
        }
        PaintTarget::Background => {
            let parsed =
                super::super::layers::tree::parse_graph(&g, st.output).ok_or_else(|| {
                    EditorError::Invalid {
                        message: "この文書のレイヤー構造を解析できません".into(),
                        issues: Vec::new(),
                    }
                })?;
            let root_chain =
                parsed
                    .chain(ChainTarget::Root)
                    .ok_or_else(|| EditorError::Invalid {
                        message: "背景の接続先が見つかりません".into(),
                        issues: Vec::new(),
                    })?;
            if let Some(&first_id) = root_chain.items.first() {
                ensure_downstream_identity_including(
                    &head_plan,
                    st.output,
                    first_id,
                    "背景の選択部分を変形できません",
                    "後ろに大きさや向きを変える操作があるため、背景の選択部分を変形できません",
                )?;
            } else if head_plan.spine_space_chain(st.output).is_none() {
                return Err(EditorError::Invalid {
                    message: "背景の選択部分を変形できません".into(),
                    issues: Vec::new(),
                });
            }
            let prev = parsed.root_chain_entry;
            let (m_id, _, _) = expand_expr_into_graph(&expr, &mut g, prev, false)?;
            let out_id = push_selection_transform_diamond(&mut g, prev, m_id, t_params_json)?;
            super::super::layers::ops::splice_after_root_preamble(&mut g, &parsed, out_id)?;
            out_id
        }
        PaintTarget::Layer(layer_id) => {
            let parsed =
                super::super::layers::tree::parse_graph(&g, st.output).ok_or_else(|| {
                    EditorError::Invalid {
                        message: "この文書のレイヤー構造を解析できません".into(),
                        issues: Vec::new(),
                    }
                })?;
            let layer = parsed
                .layer(layer_id)
                .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
                .clone();
            let mut check_id = Some(layer_id);
            let mut check_hops = 0usize;
            while let Some(cid) = check_id {
                check_hops += 1;
                if check_hops > parsed.layers.len() + 1 {
                    break;
                }
                if let Some(cl) = parsed.layer(cid) {
                    if cl.locked {
                        return Err(EditorError::Invalid {
                            message: "ロックされたレイヤーの選択部分は変形できません".into(),
                            issues: Vec::new(),
                        });
                    }
                    if !cl.visible {
                        return Err(EditorError::Invalid {
                            message: "非表示のレイヤーの選択部分は変形できません".into(),
                            issues: Vec::new(),
                        });
                    }
                    check_id = cl.parent;
                } else {
                    break;
                }
            }
            if !matches!(layer.kind, LayerKind::Pixel | LayerKind::Image) {
                return Err(EditorError::Invalid {
                    message: "選択部分の変形を適用できるのは背景・画素・画像レイヤーだけです"
                        .into(),
                    issues: Vec::new(),
                });
            }
            let root_ancestor = parsed.root_ancestor(layer_id).unwrap_or(layer_id);
            ensure_downstream_identity(
                &head_plan,
                st.output,
                root_ancestor,
                "このレイヤーの選択部分を変形できません",
                "後ろに大きさや向きを変える操作があるため、キャンバス座標から選択部分を変形できません",
            )?;
            let body_off = layer.body_offset()?;
            let mut ox = body_off.x;
            let mut oy = body_off.y;
            let mut cur_chain = layer.chain;
            let mut cur_parent = layer.parent;
            let mut hops = 0usize;
            while let Some(pid) = cur_parent {
                hops += 1;
                if hops > parsed.layers.len() + 1 {
                    break;
                }
                if let Some(pl) = parsed.layer(pid) {
                    if pl.kind == LayerKind::IsolatedGroup
                        && matches!(cur_chain, ChainTarget::Group(gid) if gid == pid)
                    {
                        if pl.has_branch_transform() {
                            return Err(EditorError::Invalid {
                                message:
                                    "変形や拡大縮小されたグループ内のレイヤーでは選択部分を変形できません"
                                        .into(),
                                issues: Vec::new(),
                            });
                        }
                        let p_off = pl.body_offset()?;
                        ox = ox
                            .checked_add(p_off.x)
                            .ok_or_else(|| EditorError::Invalid {
                                message: "オフセット座標が範囲外です".into(),
                                issues: Vec::new(),
                            })?;
                        oy = oy
                            .checked_add(p_off.y)
                            .ok_or_else(|| EditorError::Invalid {
                                message: "オフセット座標が範囲外です".into(),
                                issues: Vec::new(),
                            })?;
                    }
                    cur_chain = pl.chain;
                    cur_parent = pl.parent;
                } else {
                    break;
                }
            }

            let prev = layer
                .content_tail
                .or(layer.branch_tail)
                .ok_or_else(|| EditorError::Failed("レイヤーのブランチ出力がありません".into()))?;
            let (cons_node, cons_port) = layer
                .content_consumer
                .or(layer.branch_consumer)
                .ok_or_else(|| {
                    EditorError::Failed("レイヤーのブランチ接続先がありません".into())
                })?;
            let prev_shape = super::super::histogram::port_shape(&head_plan, &head_shapes, prev)
                .ok_or_else(|| {
                    EditorError::Failed("レイヤーのブランチ出力の形がありません".into())
                })?;
            let Shape::Image {
                w: Dim::Exact(lw64),
                h: Dim::Exact(lh64),
                ..
            } = prev_shape
            else {
                return Err(EditorError::Invalid {
                    message: "幅と高さが確定したレイヤーだけ選択部分を変形できます".into(),
                    issues: Vec::new(),
                });
            };
            let cw = u32::try_from(full.0)
                .map_err(|_| EditorError::TooLarge("キャンバスが大きすぎます".into()))?;
            let ch = u32::try_from(full.1)
                .map_err(|_| EditorError::TooLarge("キャンバスが大きすぎます".into()))?;
            let lw = u32::try_from(lw64)
                .map_err(|_| EditorError::TooLarge("レイヤーが大きすぎます".into()))?;
            let lh = u32::try_from(lh64)
                .map_err(|_| EditorError::TooLarge("レイヤーが大きすぎます".into()))?;

            // レイヤー局所座標へ選択マスクを揃える（docs/editing.md §24.5）：
            // オフセット (0, 0) かつキャンバス同寸なら 1:1 そのまま接続。
            // オフセットあり／異寸レイヤーならキャンバス座標系で展開した `M_canvas` へ
            // `image.canvas(rect={x: ox, y: oy, w: lw, h: lh}, fill=[0,0,0,255])` を挟んで `Gray8` 維持・外 0 で切り出す。
            let m_id = if ox == 0 && oy == 0 && lw64 == full.0 && lh64 == full.1 {
                expand_expr_into_graph(&expr, &mut g, prev, false)?.0
            } else {
                let ref_port = if expr.reads_image_pixels() {
                    let nx = ox.checked_neg().ok_or_else(|| EditorError::Invalid {
                        message: "オフセット座標が範囲外です".into(),
                        issues: Vec::new(),
                    })?;
                    let ny = oy.checked_neg().ok_or_else(|| EditorError::Invalid {
                        message: "オフセット座標が範囲外です".into(),
                        issues: Vec::new(),
                    })?;
                    let prev_canvas = push_graph_node(
                        &mut g,
                        "image.canvas",
                        1,
                        vec![prev],
                        json!({
                            "rect": { "x": nx, "y": ny, "w": cw, "h": ch },
                            "fill": null
                        }),
                        None,
                    )?;
                    PortRef::Node { id: prev_canvas }
                } else {
                    let blank_ref = push_graph_node(
                        &mut g,
                        "image.blank",
                        1,
                        Vec::new(),
                        json!({
                            "width": cw,
                            "height": ch,
                            "format": "gray8",
                            "color": [0, 0, 0, 255]
                        }),
                        None,
                    )?;
                    PortRef::Node { id: blank_ref }
                };
                let (m_canvas, _, _) = expand_expr_into_graph(&expr, &mut g, ref_port, false)?;
                push_graph_node(
                    &mut g,
                    "image.canvas",
                    1,
                    vec![PortRef::Node { id: m_canvas }],
                    json!({
                        "rect": { "x": ox, "y": oy, "w": lw, "h": lh },
                        "fill": [0, 0, 0, 255]
                    }),
                    None,
                )?
            };

            let out_id = push_selection_transform_diamond(&mut g, prev, m_id, t_params_json)?;
            if let Some(cn) = g.nodes.iter_mut().find(|n| n.id == cons_node) {
                cn.inputs[cons_port] = PortRef::Node { id: out_id };
            }
            out_id
        }
    };

    super::super::layers::tree::prune_unreachable(&mut g, st.output);
    g.sort_dfs()
        .map_err(|e| EditorError::from_engine("選択部分の変形の並びを整列できません", e))?;

    match mode {
        HandleMode::Preview => {
            editor
                .runtime
                .preview(|e| preview_checked(e, st, Edit::Replace { graph: g }))
                .map_err(|e| EditorError::from_engine("選択部分の変形を仮表示できません", e))?;
            Ok(Vec::new())
        }
        HandleMode::Commit(m) => {
            let before_rev = st.session.head_rev();
            let committed = editor
                .runtime
                .preview(|e| commit_checked(e, st, Edit::Replace { graph: g }, m))
                .map_err(|e| EditorError::from_engine("選択部分を変形できません", e))?;
            finish_selection_apply(editor, st, before_rev, committed, expr, full);
            Ok(if committed.noop {
                Vec::new()
            } else {
                vec![out_id]
            })
        }
    }
}
