//! 遠近の補正・ゆがみストリーミング編集（M24 段 4）。

use kura_engine::EngineError;
use kura_engine::doc::{NodeId, PortRef};
use kura_engine::geom::fixed_coord_ok;
use kura_engine::imaging::warp::WarpFilter;
use kura_engine::ops::image::liquify::{LiquifyEdge, LiquifyStroke};
use kura_engine::ops::image::perspective::{PerspectiveMode, PerspectiveParams};
use kura_engine::ops::image::rotate::RotateCanvas;
use kura_engine::session::{Edit, NodeParamUpdate, SubgraphNode, SubgraphSplice};
use serde_json::{Value as Json, json};

use super::super::tree::{parse_graph, prune_unreachable};
use super::super::{ChainTarget, LayerKind, PaintTarget};
use super::graph::{
    cancel_preview_only, invalid, node_consumer_count, preview_or_commit_edit, push_node,
};
use super::paint::{
    PaintExecMode, ResolvedPaintMode, apply_stream_edit, splice_after_root_preamble,
};
use crate::edit::editor::audio::handles::HandleMode;
use crate::edit::editor::selection;
use crate::edit::editor::{Editor, EditorError, State, StreamKind};

/// `Step::ApplyPerspective`：メインチェーン末尾（または指定 `image.perspective` ノード）への遠近の補正（`image.perspective` v1）。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor) fn apply_perspective(
    editor: &Editor,
    st: &mut State,
    mode: PerspectiveMode,
    vertical: f64,
    horizontal: f64,
    aspect: f64,
    quad: [[f64; 2]; 4],
    canvas: RotateCanvas,
    filter: WarpFilter,
    node: Option<NodeId>,
    commit_mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタでは遠近の補正ができません"));
    }
    let head = st.session.head().clone();
    let g_head = head.to_graph();
    let params = PerspectiveParams {
        mode,
        vertical,
        horizontal,
        aspect,
        quad,
        canvas,
        filter,
        size: None,
    };

    let target_node = if let Some(nid) = node {
        let Some(n) = head.node(nid) else {
            return Err(EditorError::NotFound(format!("ノード {}", nid.0)));
        };
        if n.op != "image.perspective" {
            return Err(invalid(format!(
                "ノード {} は遠近の補正ではありません",
                nid.0
            )));
        }
        Some(nid)
    } else {
        let chain = head
            .backbone_chain()
            .map_err(|e| EditorError::from_engine("遠近の補正を適用できません", e))?;
        chain.last().copied().filter(|&id| {
            head.node(id).is_some_and(|n| {
                n.op == "image.perspective" && n.enabled && node_consumer_count(&g_head, id) == 1
            })
        })
    };

    if let Some(pid) = target_node {
        let locked_direct = head
            .node(pid)
            .is_some_and(|n| n.meta.as_ref().is_some_and(|m| m.locked));
        let locked_tree =
            parse_graph(&g_head, st.output).is_some_and(|p| p.is_effectively_locked(pid));
        if locked_direct || locked_tree {
            return Err(invalid("ロックされた遠近の補正ノードは変更できません"));
        }
        let updates = vec![
            NodeParamUpdate {
                node: pid,
                key: "mode".into(),
                value: serde_json::to_value(params.mode)
                    .map_err(|e| EditorError::Failed(format!("mode を直列化できません: {e}")))?,
            },
            NodeParamUpdate {
                node: pid,
                key: "vertical".into(),
                value: json!(params.vertical),
            },
            NodeParamUpdate {
                node: pid,
                key: "horizontal".into(),
                value: json!(params.horizontal),
            },
            NodeParamUpdate {
                node: pid,
                key: "aspect".into(),
                value: json!(params.aspect),
            },
            NodeParamUpdate {
                node: pid,
                key: "quad".into(),
                value: json!(params.quad),
            },
            NodeParamUpdate {
                node: pid,
                key: "canvas".into(),
                value: serde_json::to_value(params.canvas)
                    .map_err(|e| EditorError::Failed(format!("canvas を直列化できません: {e}")))?,
            },
            NodeParamUpdate {
                node: pid,
                key: "filter".into(),
                value: serde_json::to_value(params.filter)
                    .map_err(|e| EditorError::Failed(format!("filter を直列化できません: {e}")))?,
            },
        ];
        return preview_or_commit_edit(
            editor,
            st,
            Edit::SetMultiParams { updates },
            commit_mode,
            "遠近の補正を更新できません",
        );
    }

    if kura_engine::ops::image::perspective::is_identity(&params) {
        return cancel_preview_only(editor, st);
    }

    let chain = head
        .backbone_chain()
        .map_err(|e| EditorError::from_engine("遠近の補正を適用できません", e))?;
    let params_json = serde_json::to_value(&params).map_err(|e| {
        EditorError::Failed(format!("image.perspective の引数を直列化できません: {e}"))
    })?;
    preview_or_commit_edit(
        editor,
        st,
        Edit::AddNode {
            at: chain.len(),
            op: "image.perspective".into(),
            v: 1,
            params: params_json,
            seed: None,
            extra_inputs: Vec::new(),
        },
        commit_mode,
        "遠近の補正を適用できません",
    )
}

/// `Step::LiquifyStream`：平坦メインチェーン・背景・レイヤー（画素／画像／分離グループ）へのゆがみストリーミング追記・確定。
/// M23 `ActivePaintStream` と同一の隔離・`preview_continue_if`・`created` 補完・オフセット逆写像規則に従う。
pub(in crate::edit::editor) fn liquify_target(
    editor: &Editor,
    st: &mut State,
    target: PaintTarget,
    raw_strokes: Vec<Json>,
    filter: WarpFilter,
    edge: LiquifyEdge,
    exec_mode: PaintExecMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではゆがみを使えません"));
    }
    if raw_strokes.is_empty() {
        return Ok(Vec::new());
    }
    let mode = match exec_mode {
        PaintExecMode::Commit => ResolvedPaintMode::Commit,
        PaintExecMode::Stream if st.can_continue_stream(StreamKind::Liquify, target) => {
            ResolvedPaintMode::StreamContinue
        }
        PaintExecMode::Stream => ResolvedPaintMode::StreamStart,
    };
    match target {
        PaintTarget::BackboneTail => {
            let base_snap = if mode.uses_current() {
                st.session.current().clone()
            } else {
                st.session.head().clone()
            };
            let is_cont = is_liquify_continuation(&raw_strokes);
            let chain = base_snap
                .backbone_chain()
                .map_err(|e| EditorError::from_engine("ゆがみを適用できません", e))?;
            let edit = if let Some(&last_id) = chain.last()
                && let Some(last) = base_snap.node(last_id)
                && last.op == "image.liquify"
                && last.enabled
                && snapshot_consumer_count(&base_snap, last_id) == 1
                && (is_cont || liquify_params_view_match(last.params, filter, edge))
            {
                Edit::AppendItems {
                    node: last.id,
                    field: "strokes".into(),
                    items: raw_strokes,
                }
            } else {
                Edit::AddNode {
                    at: chain.len(),
                    op: "image.liquify".into(),
                    v: 1,
                    params: json!({
                        "strokes": raw_strokes,
                        "filter": filter,
                        "edge": edge,
                    }),
                    seed: None,
                    extra_inputs: Vec::new(),
                }
            };
            apply_stream_edit(
                editor,
                st,
                StreamKind::Liquify,
                target,
                edit,
                mode,
                "ゆがみを適用できません",
                None,
            )
        }
        PaintTarget::Background => {
            liquify_on_background(editor, st, raw_strokes, filter, edge, mode)
        }
        PaintTarget::Layer(layer_id) => {
            liquify_on_layer(editor, st, layer_id, raw_strokes, filter, edge, mode)
        }
    }
}

fn liquify_on_background(
    editor: &Editor,
    st: &mut State,
    raw_strokes: Vec<Json>,
    filter: WarpFilter,
    edge: LiquifyEdge,
    mode: ResolvedPaintMode,
) -> Result<Vec<NodeId>, EditorError> {
    let (base_snap, base_rev) = if mode.uses_current() {
        (st.session.current().clone(), st.session.rev())
    } else {
        (st.session.head().clone(), st.session.head_rev())
    };
    let g = base_snap.to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let base_shapes = st.shapes_for(&base_snap);
    let base_plan = if st.plan_rev == base_rev {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&base_snap, &base_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };

    let is_cont = is_liquify_continuation(&raw_strokes);
    if let Some(lq_id) = parsed.root_liquify_node {
        if !parsed.root_liquify_enabled {
            return Err(invalid(
                "背景のゆがみ操作が無効になっているため操作できません。操作タブで有効に戻すか削除してください",
            ));
        }
        if is_cont
            || g.nodes
                .iter()
                .find(|n| n.id == lq_id)
                .is_some_and(|n| liquify_params_match(&n.params, filter, edge))
        {
            selection::ensure_downstream_identity(
                &base_plan,
                st.output,
                lq_id,
                "背景へゆがみを適用できません",
                "後ろに大きさや向きを変える操作があるため、キャンバス座標から背景へゆがみを適用できません",
            )?;
            let edit = Edit::AppendItems {
                node: lq_id,
                field: "strokes".into(),
                items: raw_strokes,
            };
            return apply_stream_edit(
                editor,
                st,
                StreamKind::Liquify,
                PaintTarget::Background,
                edit,
                mode,
                "背景へゆがみを適用できません",
                None,
            );
        }
    }

    let root_chain = parsed
        .chain(ChainTarget::Root)
        .ok_or_else(|| invalid("背景の接続先が見つかりません"))?
        .clone();
    if let Some(&first_id) = root_chain.items.first() {
        selection::ensure_downstream_identity_including(
            &base_plan,
            st.output,
            first_id,
            "背景へゆがみを適用できません",
            "後ろに大きさや向きを変える操作があるため、キャンバス座標から背景へゆがみを適用できません",
        )?;
    } else if base_plan.spine_space_chain(st.output).is_none() {
        return Err(invalid("背景へゆがみを適用できません"));
    }

    let mut next_g = g;
    let lq_id = push_node(
        &mut next_g,
        "image.liquify",
        1,
        vec![parsed.root_chain_entry],
        json!({
            "strokes": raw_strokes,
            "filter": filter,
            "edge": edge,
        }),
        None,
    )?;
    splice_after_root_preamble(&mut next_g, &parsed, lq_id)?;
    prune_unreachable(&mut next_g, st.output);
    next_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("背景ゆがみの並びを整列できません", e))?;
    apply_stream_edit(
        editor,
        st,
        StreamKind::Liquify,
        PaintTarget::Background,
        Edit::Replace { graph: next_g },
        mode,
        "背景へゆがみを適用できません",
        Some(lq_id),
    )
}

fn liquify_on_layer(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    raw_strokes: Vec<Json>,
    filter: WarpFilter,
    edge: LiquifyEdge,
    mode: ResolvedPaintMode,
) -> Result<Vec<NodeId>, EditorError> {
    let (base_snap, base_rev) = if mode.uses_current() {
        (st.session.current().clone(), st.session.rev())
    } else {
        (st.session.head().clone(), st.session.head_rev())
    };
    let g = base_snap.to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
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
                return Err(invalid("ロックされたレイヤーはゆがみできません"));
            }
            if !cl.visible {
                return Err(invalid("非表示のレイヤーはゆがみできません"));
            }
            check_id = cl.parent;
        } else {
            break;
        }
    }

    match layer.kind {
        LayerKind::PassThroughGroup => {
            return Err(invalid(
                "通過グループは変形できません（分離グループへ切り替えるか個別に変形してください）",
            ));
        }
        LayerKind::Adjustment => {
            return Err(invalid("調整レイヤーはゆがみできません"));
        }
        LayerKind::Pixel
        | LayerKind::Image
        | LayerKind::IsolatedGroup
        | LayerKind::Text
        | LayerKind::Shape => {}
    }

    let base_shapes = st.shapes_for(&base_snap);
    let base_plan = if st.plan_rev == base_rev {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&base_snap, &base_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let root_ancestor = parsed.root_ancestor(layer_id).unwrap_or(layer_id);
    selection::ensure_downstream_identity(
        &base_plan,
        st.output,
        root_ancestor,
        "この文書へゆがみを適用できません",
        "後ろに大きさや向きを変える操作があるため、キャンバス座標からレイヤーへゆがみを適用できません",
    )?;

    // 累積オフセット（自身の本体位置 + 自身が `ChainTarget::Group` として属する祖先 `IsolatedGroup` の本体位置）を算出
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
                    return Err(invalid(
                        "変形や拡大縮小されたグループ内のレイヤーへは直接ゆがみを適用できません",
                    ));
                }
                let p_off = pl.body_offset()?;
                ox = ox
                    .checked_add(p_off.x)
                    .ok_or_else(|| invalid("オフセット座標が範囲外です"))?;
                oy = oy
                    .checked_add(p_off.y)
                    .ok_or_else(|| invalid("オフセット座標が範囲外です"))?;
            }
            cur_chain = pl.chain;
            cur_parent = pl.parent;
        } else {
            break;
        }
    }

    let is_cont = is_liquify_continuation(&raw_strokes);
    let shifted_strokes = if ox != 0 || oy != 0 {
        shift_liquify_strokes(&raw_strokes, -ox, -oy)?
    } else {
        raw_strokes
    };

    let (consumer_node, consumer_port) = layer
        .content_consumer
        .or(layer.branch_consumer)
        .ok_or_else(|| EditorError::Failed("レイヤーのブランチ接続先がありません".into()))?;
    let branch_tail = layer
        .content_tail
        .or(layer.branch_tail)
        .ok_or_else(|| EditorError::Failed("レイヤーのブランチ出力がありません".into()))?;

    let edit = if let Some(lq_id) = layer.liquify_node
        && (is_cont
            || g.nodes
                .iter()
                .find(|n| n.id == lq_id)
                .is_some_and(|n| liquify_params_match(&n.params, filter, edge)))
    {
        Edit::AppendItems {
            node: lq_id,
            field: "strokes".into(),
            items: shifted_strokes,
        }
    } else {
        Edit::InsertSubgraph {
            nodes: vec![SubgraphNode {
                op: "image.liquify".into(),
                v: 1,
                params: json!({
                    "strokes": shifted_strokes,
                    "filter": filter,
                    "edge": edge,
                }),
                inputs: vec![selection::port_to_subgraph(branch_tail)],
                seed: None,
                enabled: true,
            }],
            splice: Some(SubgraphSplice::NodeInput {
                node: consumer_node,
                input_index: consumer_port,
                new_index: 0,
            }),
        }
    };

    apply_stream_edit(
        editor,
        st,
        StreamKind::Liquify,
        PaintTarget::Layer(layer_id),
        edit,
        mode,
        "レイヤーへゆがみを適用できません",
        None,
    )
}

fn snapshot_consumer_count(snap: &kura_engine::session::Snapshot, id: NodeId) -> usize {
    let target = PortRef::Node { id };
    let node_refs = snap
        .nodes()
        .map(|n| n.inputs.iter().filter(|&&p| p == target).count())
        .sum::<usize>();
    let out_refs = snap.outputs().iter().filter(|o| o.from == target).count();
    node_refs + out_refs
}

fn is_liquify_continuation(raw_strokes: &[Json]) -> bool {
    raw_strokes
        .first()
        .and_then(|v| v.get("skipFirst"))
        .and_then(Json::as_bool)
        .unwrap_or(false)
}

fn liquify_params_view_match(
    params: kura_engine::session::ParamsView<'_>,
    filter: WarpFilter,
    edge: LiquifyEdge,
) -> bool {
    let shell = match params {
        kura_engine::session::ParamsView::Json(v)
        | kura_engine::session::ParamsView::Log { shell: v, .. } => v,
    };
    liquify_params_match(shell, filter, edge)
}

fn liquify_params_match(params: &Json, filter: WarpFilter, edge: LiquifyEdge) -> bool {
    let node_filter: WarpFilter = params
        .get("filter")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(WarpFilter::Lanczos3);
    let node_edge: LiquifyEdge = params
        .get("edge")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(LiquifyEdge::Clamp);
    node_filter == filter && node_edge == edge
}

fn shift_liquify_strokes(raw: &[Json], dx: i64, dy: i64) -> Result<Vec<Json>, EditorError> {
    let fdx = dx
        .checked_mul(kura_engine::geom::FIXED_SCALE)
        .ok_or_else(|| invalid("ゆがみ座標が範囲外です"))?;
    let fdy = dy
        .checked_mul(kura_engine::geom::FIXED_SCALE)
        .ok_or_else(|| invalid("ゆがみ座標が範囲外です"))?;
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let mut stroke: LiquifyStroke = serde_json::from_value(item.clone())
            .map_err(|e| invalid(format!("ゆがみストロークが正しくありません: {e}")))?;
        for pt in &mut stroke.points.0 {
            let nx =
                pt.x.checked_add(fdx)
                    .filter(|&v| fixed_coord_ok(v))
                    .ok_or_else(|| invalid("ゆがみ座標が範囲外です"))?;
            let ny =
                pt.y.checked_add(fdy)
                    .filter(|&v| fixed_coord_ok(v))
                    .ok_or_else(|| invalid("ゆがみ座標が範囲外です"))?;
            pt.x = nx;
            pt.y = ny;
        }
        if let Some(pd) = &mut stroke.prev_dab {
            let nx =
                pd.x.checked_add(fdx)
                    .filter(|&v| fixed_coord_ok(v))
                    .ok_or_else(|| invalid("ゆがみ座標が範囲外です"))?;
            let ny =
                pd.y.checked_add(fdy)
                    .filter(|&v| fixed_coord_ok(v))
                    .ok_or_else(|| invalid("ゆがみ座標が範囲外です"))?;
            pd.x = nx;
            pd.y = ny;
        }
        let val = serde_json::to_value(&stroke)
            .map_err(|e| EditorError::Failed(format!("ゆがみストロークを直列化できません: {e}")))?;
        out.push(val);
    }
    Ok(out)
}
