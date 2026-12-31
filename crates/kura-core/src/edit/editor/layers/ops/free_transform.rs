//! 自由変形・ワープ格子の非破壊編集（M24 段 4）。

use kura_engine::doc::{NodeId, PortRef};
use kura_engine::imaging::pixels::with_alpha;
use kura_engine::imaging::resample::smooth_format;
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, WarpFilter};
use kura_engine::ops::image::transform::TransformParams;
use kura_engine::ops::image::warp::WarpParams;
use kura_engine::session::{Edit, NodeParamUpdate};
use kura_engine::value::PixelFormat;
use kura_engine::{Dim, Shape};
use serde_json::json;

use super::super::tree::{parse_graph, prune_unreachable, resolve_port_image_dims_and_fmt};
use super::super::{LayerKind, PaintTarget};
use super::graph::{
    blend_params_json, cancel_preview_only, checked_offset_add, checked_offset_sub, head_plan_for,
    invalid, node_consumer_count, parse_blend_params, preview_or_commit_edit,
    preview_or_commit_with_created, push_node,
};
use super::paint::splice_after_root_preamble;
use crate::edit::editor::audio::handles::HandleMode;
use crate::edit::editor::{Editor, EditorError, State};

/// `expand` 出力が `Limits`（辺長・画素数・値バイト上限）を超える場合、重心基準で一様縮小して上限内へ事前クランプする。
/// 既に上限内なら 1 ULP も変更しない。
fn clamp_transform_to_limits(
    params: &mut TransformParams,
    iw: u64,
    ih: u64,
    in_fmt: PixelFormat,
    limits: &kura_engine::Limits,
) {
    if params.canvas != TransformCanvas::Expand || iw == 0 || ih == 0 {
        return;
    }
    if !params.corners.iter().all(|c| {
        c[0].is_finite()
            && c[1].is_finite()
            && (kura_engine::ops::image::transform::TRANSFORM_COORD_MIN
                ..=kura_engine::ops::image::transform::TRANSFORM_COORD_MAX)
                .contains(&c[0])
            && (kura_engine::ops::image::transform::TRANSFORM_COORD_MIN
                ..=kura_engine::ops::image::transform::TRANSFORM_COORD_MAX)
                .contains(&c[1])
    }) {
        return;
    }
    let out_fmt = match params.outside {
        OutsideFill::Transparent => with_alpha(smooth_format(in_fmt)),
        OutsideFill::Clamp => smooth_format(in_fmt),
        OutsideFill::Mask => in_fmt,
    };
    let fits = |p: &TransformParams| -> bool {
        let (_, _, ow, oh) = kura_engine::ops::image::transform::output_bounds_exact(p, iw, ih);
        limits
            .check(&Shape::Image {
                w: Dim::Exact(ow),
                h: Dim::Exact(oh),
                fmt: out_fmt,
            })
            .is_ok()
    };
    if fits(params) {
        return;
    }
    let (_, _, ow, oh) = kura_engine::ops::image::transform::output_bounds_exact(params, iw, ih);
    let bpp = out_fmt.bytes_per_pixel().max(1) as f64;
    let max_px_by_bytes = (limits.max_value_bytes as f64 / bpp).max(1.0);
    let max_px = (limits.max_pixels as f64).min(max_px_by_bytes);
    let s_dim =
        (limits.max_dim as f64 / ow.max(1) as f64).min(limits.max_dim as f64 / oh.max(1) as f64);
    let area = (ow.max(1) as f64) * (oh.max(1) as f64);
    let s_area = (max_px / area).sqrt();
    let mut s = s_dim.min(s_area).min(1.0) * 0.999;
    if !s.is_finite() || s <= 0.0 {
        return;
    }
    let orig = params.corners;
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in &orig {
        if x < min_x {
            min_x = x;
        }
        if x > max_x {
            max_x = x;
        }
        if y < min_y {
            min_y = y;
        }
        if y > max_y {
            max_y = y;
        }
    }
    let cx = 0.5 * (min_x + max_x);
    let cy = 0.5 * (min_y + max_y);
    for _ in 0..16 {
        for (dst, &[x, y]) in params.corners.iter_mut().zip(&orig) {
            *dst = [cx + (x - cx) * s, cy + (y - cy) * s];
        }
        if fits(params) {
            return;
        }
        s *= 0.95;
    }
}

/// ワープの `expand` 出力が `Limits` を超える場合、重心基準で一様縮小して上限内へ事前クランプする。
/// 既に上限内なら 1 ULP も変更しない。
fn clamp_warp_to_limits(
    params: &mut WarpParams,
    iw: u64,
    ih: u64,
    in_fmt: PixelFormat,
    limits: &kura_engine::Limits,
) {
    if params.canvas != TransformCanvas::Expand || iw == 0 || ih == 0 || params.points.is_empty() {
        return;
    }
    let expected = (usize::from(params.cols) + 1) * (usize::from(params.rows) + 1);
    if params.points.len() != expected
        || !params.points.iter().all(|c| {
            c[0].is_finite()
                && c[1].is_finite()
                && (kura_engine::ops::image::warp::WARP_COORD_MIN
                    ..=kura_engine::ops::image::warp::WARP_COORD_MAX)
                    .contains(&c[0])
                && (kura_engine::ops::image::warp::WARP_COORD_MIN
                    ..=kura_engine::ops::image::warp::WARP_COORD_MAX)
                    .contains(&c[1])
        })
    {
        return;
    }
    let out_fmt = match params.outside {
        OutsideFill::Transparent => with_alpha(smooth_format(in_fmt)),
        OutsideFill::Clamp => smooth_format(in_fmt),
        OutsideFill::Mask => in_fmt,
    };
    let fits = |p: &WarpParams| -> bool {
        let (_, _, ow, oh) = kura_engine::ops::image::warp::output_bounds_exact(p, iw, ih);
        limits
            .check(&Shape::Image {
                w: Dim::Exact(ow),
                h: Dim::Exact(oh),
                fmt: out_fmt,
            })
            .is_ok()
    };
    if fits(params) {
        return;
    }
    let (_, _, ow, oh) = kura_engine::ops::image::warp::output_bounds_exact(params, iw, ih);
    let bpp = out_fmt.bytes_per_pixel().max(1) as f64;
    let max_px_by_bytes = (limits.max_value_bytes as f64 / bpp).max(1.0);
    let max_px = (limits.max_pixels as f64).min(max_px_by_bytes);
    let s_dim =
        (limits.max_dim as f64 / ow.max(1) as f64).min(limits.max_dim as f64 / oh.max(1) as f64);
    let area = (ow.max(1) as f64) * (oh.max(1) as f64);
    let s_area = (max_px / area).sqrt();
    let mut s = s_dim.min(s_area).min(1.0) * 0.999;
    if !s.is_finite() || s <= 0.0 {
        return;
    }
    let orig = params.points.clone();
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in &orig {
        if x < min_x {
            min_x = x;
        }
        if x > max_x {
            max_x = x;
        }
        if y < min_y {
            min_y = y;
        }
        if y > max_y {
            max_y = y;
        }
    }
    let cx = 0.5 * (min_x + max_x);
    let cy = 0.5 * (min_y + max_y);
    for _ in 0..16 {
        for (dst, &[x, y]) in params.points.iter_mut().zip(&orig) {
            *dst = [cx + (x - cx) * s, cy + (y - cy) * s];
        }
        if fits(params) {
            return;
        }
        s *= 0.95;
    }
}

/// `Step::SetLayerFreeTransform`：平坦メインチェーン・背景・画素／画像／分離グループへの自由変形（`image.transform` v1）。
/// ブランチ末尾が同種の `image.transform` なら `SetMultiParams` で `offset` と同時再編集し、`base_offset = current_offset - prev_expand_origin`
/// で移動後の再変形でも 1px もドリフトさせない。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor) fn set_layer_free_transform(
    editor: &Editor,
    st: &mut State,
    target: PaintTarget,
    corners: [[f64; 2]; 4],
    canvas: TransformCanvas,
    outside: OutsideFill,
    filter: WarpFilter,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタでは自由変形できません"));
    }
    if outside == OutsideFill::Mask {
        return Err(invalid(
            "画像の自由変形では outside に mask を指定できません（マスク変形を使ってください）",
        ));
    }
    let head = st.session.head().clone();
    let g_head = head.to_graph();
    let (head_plan, head_shapes) = head_plan_for(editor, st, &head)?;
    let head_inputs = st.fingerprinted_inputs_for(&head);
    let limits = editor.runtime.preview(|e| e.limits().clone());

    match target {
        PaintTarget::BackboneTail => {
            let chain = head
                .backbone_chain()
                .map_err(|e| EditorError::from_engine("自由変形を適用できません", e))?;
            let existing = chain.last().copied().filter(|&id| {
                head.node(id).is_some_and(|n| {
                    n.op == "image.transform" && n.enabled && node_consumer_count(&g_head, id) == 1
                })
            });
            let mut next_params = TransformParams {
                corners,
                canvas,
                outside,
                filter,
                preview_bounds: None,
            };
            let in_port = if let Some(tid) = existing {
                g_head
                    .nodes
                    .iter()
                    .find(|n| n.id == tid)
                    .and_then(|n| n.inputs.first().copied())
            } else {
                head.outputs()
                    .iter()
                    .find(|o| o.id == st.output)
                    .map(|o| o.from)
            };
            if let Some(port) = in_port
                && let Some((iw, ih, in_fmt)) = resolve_port_image_dims_and_fmt(
                    &g_head,
                    &head_plan,
                    &head_shapes,
                    &head_inputs,
                    &limits,
                    port,
                )
            {
                clamp_transform_to_limits(&mut next_params, iw, ih, in_fmt, &limits);
            }
            if let Some(tid) = existing {
                let updates = vec![
                    NodeParamUpdate {
                        node: tid,
                        key: "corners".into(),
                        value: json!(next_params.corners),
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "canvas".into(),
                        value: serde_json::to_value(next_params.canvas).map_err(|e| {
                            EditorError::Failed(format!("canvas を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "outside".into(),
                        value: serde_json::to_value(next_params.outside).map_err(|e| {
                            EditorError::Failed(format!("outside を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "filter".into(),
                        value: serde_json::to_value(next_params.filter).map_err(|e| {
                            EditorError::Failed(format!("filter を直列化できません: {e}"))
                        })?,
                    },
                ];
                return preview_or_commit_edit(
                    editor,
                    st,
                    Edit::SetMultiParams { updates },
                    mode,
                    "自由変形を更新できません",
                );
            }
            if kura_engine::ops::image::transform::is_identity(&next_params) {
                return cancel_preview_only(editor, st);
            }
            let params_json = serde_json::to_value(&next_params).map_err(|e| {
                EditorError::Failed(format!("image.transform の引数を直列化できません: {e}"))
            })?;
            preview_or_commit_edit(
                editor,
                st,
                Edit::AddNode {
                    at: chain.len(),
                    op: "image.transform".into(),
                    v: 1,
                    params: params_json,
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode,
                "自由変形を適用できません",
            )
        }
        PaintTarget::Background => {
            let parsed = parse_graph(&g_head, st.output)
                .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
            // 背景ターゲットでは上位レイヤーの座標基準を守るため常に canvas: Keep を強制する
            let next_params = TransformParams {
                corners,
                canvas: TransformCanvas::Keep,
                outside,
                filter,
                preview_bounds: None,
            };
            if let Some(tid) = parsed.root_transform_node {
                let updates = vec![
                    NodeParamUpdate {
                        node: tid,
                        key: "corners".into(),
                        value: json!(next_params.corners),
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "canvas".into(),
                        value: json!("keep"),
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "outside".into(),
                        value: serde_json::to_value(next_params.outside).map_err(|e| {
                            EditorError::Failed(format!("outside を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "filter".into(),
                        value: serde_json::to_value(next_params.filter).map_err(|e| {
                            EditorError::Failed(format!("filter を直列化できません: {e}"))
                        })?,
                    },
                ];
                return preview_or_commit_edit(
                    editor,
                    st,
                    Edit::SetMultiParams { updates },
                    mode,
                    "背景の自由変形を更新できません",
                );
            }
            if kura_engine::ops::image::transform::is_identity(&next_params) {
                return cancel_preview_only(editor, st);
            }
            let params_json = serde_json::to_value(&next_params).map_err(|e| {
                EditorError::Failed(format!("image.transform の引数を直列化できません: {e}"))
            })?;
            let mut next_g = g_head;
            let tid = push_node(
                &mut next_g,
                "image.transform",
                1,
                vec![parsed.root_chain_entry],
                params_json,
                None,
            )?;
            splice_after_root_preamble(&mut next_g, &parsed, tid)?;
            prune_unreachable(&mut next_g, st.output);
            next_g
                .sort_dfs()
                .map_err(|e| EditorError::from_engine("背景自由変形の並びを整列できません", e))?;
            preview_or_commit_with_created(
                editor,
                st,
                Edit::Replace { graph: next_g },
                mode,
                "背景を自由変形できません",
                Some(tid),
            )
        }
        PaintTarget::Layer(layer_id) => {
            let parsed = parse_graph(&g_head, st.output)
                .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
            let layer = parsed
                .layer(layer_id)
                .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
                .clone();
            if parsed.is_effectively_locked(layer_id) {
                return Err(invalid("ロックされたレイヤーは自由変形できません"));
            }
            match layer.kind {
                LayerKind::PassThroughGroup => {
                    return Err(invalid(
                        "通過グループは変形できません（分離グループへ切り替えるか個別に変形してください）",
                    ));
                }
                LayerKind::Adjustment => {
                    return Err(invalid("調整レイヤーは自由変形できません"));
                }
                LayerKind::Pixel
                | LayerKind::Image
                | LayerKind::IsolatedGroup
                | LayerKind::Text
                | LayerKind::Shape => {}
            }
            let mut next_params = TransformParams {
                corners,
                canvas,
                outside,
                filter,
                preview_bounds: None,
            };

            if let Some(tid) = layer.transform_node {
                let t_node =
                    g_head.nodes.iter().find(|n| n.id == tid).ok_or_else(|| {
                        EditorError::Failed("自由変形ノードが見つかりません".into())
                    })?;
                let prev_params: TransformParams = serde_json::from_value(t_node.params.clone())
                    .map_err(|e| invalid(format!("既存の自由変形引数を読めません: {e}")))?;
                let t_in = *t_node.inputs.first().ok_or_else(|| {
                    EditorError::Failed("自由変形ノードの入力がありません".into())
                })?;
                let (iw, ih, in_fmt) = resolve_port_image_dims_and_fmt(
                    &g_head,
                    &head_plan,
                    &head_shapes,
                    &head_inputs,
                    &limits,
                    t_in,
                )
                .ok_or_else(|| invalid("幅と高さが確定したレイヤーだけ自由変形できます"))?;
                clamp_transform_to_limits(&mut next_params, iw, ih, in_fmt, &limits);
                let (prev_x0, prev_y0, _, _) =
                    kura_engine::ops::image::transform::output_bounds_exact(&prev_params, iw, ih);
                let base_offset = checked_offset_sub(layer.offset, prev_x0, prev_y0)?;
                let (next_x0, next_y0, _, _) =
                    kura_engine::ops::image::transform::output_bounds_exact(&next_params, iw, ih);
                let next_offset = checked_offset_add(base_offset, next_x0, next_y0)?;

                let updates = vec![
                    NodeParamUpdate {
                        node: tid,
                        key: "corners".into(),
                        value: json!(next_params.corners),
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "canvas".into(),
                        value: serde_json::to_value(next_params.canvas).map_err(|e| {
                            EditorError::Failed(format!("canvas を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "outside".into(),
                        value: serde_json::to_value(next_params.outside).map_err(|e| {
                            EditorError::Failed(format!("outside を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: tid,
                        key: "filter".into(),
                        value: serde_json::to_value(next_params.filter).map_err(|e| {
                            EditorError::Failed(format!("filter を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: layer.offset_node,
                        key: "offset".into(),
                        value: json!({ "x": next_offset.x, "y": next_offset.y }),
                    },
                ];
                return preview_or_commit_edit(
                    editor,
                    st,
                    Edit::SetMultiParams { updates },
                    mode,
                    "レイヤーの自由変形を更新できません",
                );
            }

            if kura_engine::ops::image::transform::is_identity(&next_params) {
                return cancel_preview_only(editor, st);
            }
            let branch_tail = layer
                .content_tail
                .or(layer.branch_tail)
                .ok_or_else(|| EditorError::Failed("レイヤーのブランチ出力がありません".into()))?;
            let (cons_node, cons_port) = layer
                .content_consumer
                .or(layer.branch_consumer)
                .ok_or_else(|| {
                    EditorError::Failed("レイヤーのブランチ接続先がありません".into())
                })?;
            let (iw, ih, in_fmt) = resolve_port_image_dims_and_fmt(
                &g_head,
                &head_plan,
                &head_shapes,
                &head_inputs,
                &limits,
                branch_tail,
            )
            .ok_or_else(|| invalid("幅と高さが確定したレイヤーだけ自由変形できます"))?;
            clamp_transform_to_limits(&mut next_params, iw, ih, in_fmt, &limits);
            let (next_x0, next_y0, _, _) =
                kura_engine::ops::image::transform::output_bounds_exact(&next_params, iw, ih);
            let next_offset = checked_offset_add(layer.offset, next_x0, next_y0)?;

            let params_json = serde_json::to_value(&next_params).map_err(|e| {
                EditorError::Failed(format!("image.transform の引数を直列化できません: {e}"))
            })?;
            let mut next_g = g_head;
            let tid = push_node(
                &mut next_g,
                "image.transform",
                1,
                vec![branch_tail],
                params_json,
                None,
            )?;
            if let Some(cn) = next_g.nodes.iter_mut().find(|n| n.id == cons_node) {
                cn.inputs[cons_port] = PortRef::Node { id: tid };
            }
            if let Some(on) = next_g.nodes.iter_mut().find(|n| n.id == layer.offset_node) {
                let bp = parse_blend_params(on)?;
                on.v = 2;
                on.params = blend_params_json(bp.mode, bp.opacity, next_offset, bp.composite)?;
            }
            prune_unreachable(&mut next_g, st.output);
            next_g
                .sort_dfs()
                .map_err(|e| EditorError::from_engine("自由変形の並びを整列できません", e))?;
            preview_or_commit_with_created(
                editor,
                st,
                Edit::Replace { graph: next_g },
                mode,
                "レイヤーを自由変形できません",
                Some(tid),
            )
        }
    }
}

/// `Step::SetLayerWarp`：平坦メインチェーン・背景・画素／画像／分離グループへの制御格子ワープ（`image.warp` v1）。
/// ブランチ末尾が同種の `image.warp` なら `SetMultiParams` で `offset` と同時再編集し、`base_offset` でドリフトを 0 に保つ。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor) fn set_layer_warp(
    editor: &Editor,
    st: &mut State,
    target: PaintTarget,
    cols: u8,
    rows: u8,
    points: Vec<[f64; 2]>,
    canvas: TransformCanvas,
    outside: OutsideFill,
    filter: WarpFilter,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではワープできません"));
    }
    if outside == OutsideFill::Mask {
        return Err(invalid(
            "画像のワープでは outside に mask を指定できません（マスク変形を使ってください）",
        ));
    }
    let head = st.session.head().clone();
    let g_head = head.to_graph();
    let (head_plan, head_shapes) = head_plan_for(editor, st, &head)?;
    let head_inputs = st.fingerprinted_inputs_for(&head);
    let limits = editor.runtime.preview(|e| e.limits().clone());

    match target {
        PaintTarget::BackboneTail => {
            let chain = head
                .backbone_chain()
                .map_err(|e| EditorError::from_engine("ワープを適用できません", e))?;
            let existing = chain.last().copied().filter(|&id| {
                head.node(id).is_some_and(|n| {
                    n.op == "image.warp" && n.enabled && node_consumer_count(&g_head, id) == 1
                })
            });
            let mut next_params = WarpParams {
                cols,
                rows,
                points,
                canvas,
                outside,
                filter,
                preview_bounds: None,
                preview_level: 0,
            };
            let in_port = if let Some(wid) = existing {
                g_head
                    .nodes
                    .iter()
                    .find(|n| n.id == wid)
                    .and_then(|n| n.inputs.first().copied())
            } else {
                head.outputs()
                    .iter()
                    .find(|o| o.id == st.output)
                    .map(|o| o.from)
            };
            if let Some(port) = in_port
                && let Some((iw, ih, in_fmt)) = resolve_port_image_dims_and_fmt(
                    &g_head,
                    &head_plan,
                    &head_shapes,
                    &head_inputs,
                    &limits,
                    port,
                )
            {
                clamp_warp_to_limits(&mut next_params, iw, ih, in_fmt, &limits);
            }
            if let Some(wid) = existing {
                let updates = vec![
                    NodeParamUpdate {
                        node: wid,
                        key: "cols".into(),
                        value: json!(next_params.cols),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "rows".into(),
                        value: json!(next_params.rows),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "points".into(),
                        value: json!(next_params.points),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "canvas".into(),
                        value: serde_json::to_value(next_params.canvas).map_err(|e| {
                            EditorError::Failed(format!("canvas を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "outside".into(),
                        value: serde_json::to_value(next_params.outside).map_err(|e| {
                            EditorError::Failed(format!("outside を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "filter".into(),
                        value: serde_json::to_value(next_params.filter).map_err(|e| {
                            EditorError::Failed(format!("filter を直列化できません: {e}"))
                        })?,
                    },
                ];
                return preview_or_commit_edit(
                    editor,
                    st,
                    Edit::SetMultiParams { updates },
                    mode,
                    "ワープを更新できません",
                );
            }
            if kura_engine::ops::image::warp::is_identity(&next_params) {
                return cancel_preview_only(editor, st);
            }
            let params_json = serde_json::to_value(&next_params).map_err(|e| {
                EditorError::Failed(format!("image.warp の引数を直列化できません: {e}"))
            })?;
            preview_or_commit_edit(
                editor,
                st,
                Edit::AddNode {
                    at: chain.len(),
                    op: "image.warp".into(),
                    v: 1,
                    params: params_json,
                    seed: None,
                    extra_inputs: Vec::new(),
                },
                mode,
                "ワープを適用できません",
            )
        }
        PaintTarget::Background => {
            let parsed = parse_graph(&g_head, st.output)
                .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
            let next_params = WarpParams {
                cols,
                rows,
                points,
                canvas: TransformCanvas::Keep,
                outside,
                filter,
                preview_bounds: None,
                preview_level: 0,
            };
            if let Some(wid) = parsed.root_warp_node {
                let updates = vec![
                    NodeParamUpdate {
                        node: wid,
                        key: "cols".into(),
                        value: json!(next_params.cols),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "rows".into(),
                        value: json!(next_params.rows),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "points".into(),
                        value: json!(next_params.points),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "canvas".into(),
                        value: json!("keep"),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "outside".into(),
                        value: serde_json::to_value(next_params.outside).map_err(|e| {
                            EditorError::Failed(format!("outside を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "filter".into(),
                        value: serde_json::to_value(next_params.filter).map_err(|e| {
                            EditorError::Failed(format!("filter を直列化できません: {e}"))
                        })?,
                    },
                ];
                return preview_or_commit_edit(
                    editor,
                    st,
                    Edit::SetMultiParams { updates },
                    mode,
                    "背景のワープを更新できません",
                );
            }
            if kura_engine::ops::image::warp::is_identity(&next_params) {
                return cancel_preview_only(editor, st);
            }
            let params_json = serde_json::to_value(&next_params).map_err(|e| {
                EditorError::Failed(format!("image.warp の引数を直列化できません: {e}"))
            })?;
            let mut next_g = g_head;
            let wid = push_node(
                &mut next_g,
                "image.warp",
                1,
                vec![parsed.root_chain_entry],
                params_json,
                None,
            )?;
            splice_after_root_preamble(&mut next_g, &parsed, wid)?;
            prune_unreachable(&mut next_g, st.output);
            next_g
                .sort_dfs()
                .map_err(|e| EditorError::from_engine("背景ワープの並びを整列できません", e))?;
            preview_or_commit_with_created(
                editor,
                st,
                Edit::Replace { graph: next_g },
                mode,
                "背景をワープできません",
                Some(wid),
            )
        }
        PaintTarget::Layer(layer_id) => {
            let parsed = parse_graph(&g_head, st.output)
                .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
            let layer = parsed
                .layer(layer_id)
                .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
                .clone();
            if parsed.is_effectively_locked(layer_id) {
                return Err(invalid("ロックされたレイヤーはワープできません"));
            }
            match layer.kind {
                LayerKind::PassThroughGroup => {
                    return Err(invalid(
                        "通過グループは変形できません（分離グループへ切り替えるか個別に変形してください）",
                    ));
                }
                LayerKind::Adjustment => {
                    return Err(invalid("調整レイヤーはワープできません"));
                }
                LayerKind::Pixel
                | LayerKind::Image
                | LayerKind::IsolatedGroup
                | LayerKind::Text
                | LayerKind::Shape => {}
            }
            let mut next_params = WarpParams {
                cols,
                rows,
                points,
                canvas,
                outside,
                filter,
                preview_bounds: None,
                preview_level: 0,
            };

            if let Some(wid) = layer.warp_node {
                let w_node =
                    g_head.nodes.iter().find(|n| n.id == wid).ok_or_else(|| {
                        EditorError::Failed("ワープノードが見つかりません".into())
                    })?;
                let prev_params: WarpParams = serde_json::from_value(w_node.params.clone())
                    .map_err(|e| invalid(format!("既存のワープ引数を読めません: {e}")))?;
                let w_in = *w_node
                    .inputs
                    .first()
                    .ok_or_else(|| EditorError::Failed("ワープノードの入力がありません".into()))?;
                let (iw, ih, in_fmt) = resolve_port_image_dims_and_fmt(
                    &g_head,
                    &head_plan,
                    &head_shapes,
                    &head_inputs,
                    &limits,
                    w_in,
                )
                .ok_or_else(|| invalid("幅と高さが確定したレイヤーだけワープできます"))?;
                clamp_warp_to_limits(&mut next_params, iw, ih, in_fmt, &limits);
                let (prev_x0, prev_y0, _, _) =
                    kura_engine::ops::image::warp::output_bounds_exact(&prev_params, iw, ih);
                let base_offset = checked_offset_sub(layer.offset, prev_x0, prev_y0)?;
                let (next_x0, next_y0, _, _) =
                    kura_engine::ops::image::warp::output_bounds_exact(&next_params, iw, ih);
                let next_offset = checked_offset_add(base_offset, next_x0, next_y0)?;

                let updates = vec![
                    NodeParamUpdate {
                        node: wid,
                        key: "cols".into(),
                        value: json!(next_params.cols),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "rows".into(),
                        value: json!(next_params.rows),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "points".into(),
                        value: json!(next_params.points),
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "canvas".into(),
                        value: serde_json::to_value(next_params.canvas).map_err(|e| {
                            EditorError::Failed(format!("canvas を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "outside".into(),
                        value: serde_json::to_value(next_params.outside).map_err(|e| {
                            EditorError::Failed(format!("outside を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: wid,
                        key: "filter".into(),
                        value: serde_json::to_value(next_params.filter).map_err(|e| {
                            EditorError::Failed(format!("filter を直列化できません: {e}"))
                        })?,
                    },
                    NodeParamUpdate {
                        node: layer.offset_node,
                        key: "offset".into(),
                        value: json!({ "x": next_offset.x, "y": next_offset.y }),
                    },
                ];
                return preview_or_commit_edit(
                    editor,
                    st,
                    Edit::SetMultiParams { updates },
                    mode,
                    "レイヤーのワープを更新できません",
                );
            }

            if kura_engine::ops::image::warp::is_identity(&next_params) {
                return cancel_preview_only(editor, st);
            }
            let branch_tail = layer
                .content_tail
                .or(layer.branch_tail)
                .ok_or_else(|| EditorError::Failed("レイヤーのブランチ出力がありません".into()))?;
            let (cons_node, cons_port) = layer
                .content_consumer
                .or(layer.branch_consumer)
                .ok_or_else(|| {
                    EditorError::Failed("レイヤーのブランチ接続先がありません".into())
                })?;
            let (iw, ih, in_fmt) = resolve_port_image_dims_and_fmt(
                &g_head,
                &head_plan,
                &head_shapes,
                &head_inputs,
                &limits,
                branch_tail,
            )
            .ok_or_else(|| invalid("幅と高さが確定したレイヤーだけワープできます"))?;
            clamp_warp_to_limits(&mut next_params, iw, ih, in_fmt, &limits);
            let (next_x0, next_y0, _, _) =
                kura_engine::ops::image::warp::output_bounds_exact(&next_params, iw, ih);
            let next_offset = checked_offset_add(layer.offset, next_x0, next_y0)?;

            let params_json = serde_json::to_value(&next_params).map_err(|e| {
                EditorError::Failed(format!("image.warp の引数を直列化できません: {e}"))
            })?;
            let mut next_g = g_head;
            let wid = push_node(
                &mut next_g,
                "image.warp",
                1,
                vec![branch_tail],
                params_json,
                None,
            )?;
            if let Some(cn) = next_g.nodes.iter_mut().find(|n| n.id == cons_node) {
                cn.inputs[cons_port] = PortRef::Node { id: wid };
            }
            if let Some(on) = next_g.nodes.iter_mut().find(|n| n.id == layer.offset_node) {
                let bp = parse_blend_params(on)?;
                on.v = 2;
                on.params = blend_params_json(bp.mode, bp.opacity, next_offset, bp.composite)?;
            }
            prune_unreachable(&mut next_g, st.output);
            next_g
                .sort_dfs()
                .map_err(|e| EditorError::from_engine("ワープの並びを整列できません", e))?;
            preview_or_commit_with_created(
                editor,
                st,
                Edit::Replace { graph: next_g },
                mode,
                "レイヤーをワープできません",
                Some(wid),
            )
        }
    }
}
