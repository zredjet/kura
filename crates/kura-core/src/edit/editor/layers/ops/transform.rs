//! レイヤーの移動・軸平行拡大縮小・通過グループ一括移動。

use std::collections::{BTreeMap, BTreeSet};

use kura_engine::EngineError;
use kura_engine::doc::{Graph, Node, NodeId, OutputId, PortRef};
use kura_engine::geom::{FixedRect, IPoint, Length, coord_ok, fixed_coord_ok};
use kura_engine::mapping::SpaceMap;
use kura_engine::ops::image::resize::{ResizeFilter, ResizeParams};
use kura_engine::ops::mask::paint::{MaskActionList, MaskPaintAction, MaskPaintParams};
use kura_engine::ops::mask::shape::{ShapeKind, ShapeParams};
use kura_engine::ops::mask::wand::WandParams;
use kura_engine::paint::{FixedPointList, PointList};
use kura_engine::session::{Edit, NodeParamUpdate};
use serde_json::json;

use super::super::tree::{
    ParsedTree, parse_graph, prune_unreachable, resolve_port_image_dims_and_fmt,
};
use super::super::{ChainTarget, LayerInterpolation, LayerKind, LayerResizeSpec};
use super::graph::{
    blend_params_json, head_plan_for, invalid, parse_blend_params, preview_or_commit_edit,
    push_node,
};
use crate::edit::editor::audio::handles::HandleMode;
use crate::edit::editor::selection;
use crate::edit::editor::{Editor, EditorError, State, ensure_plan};

// ===== 5. 移動・軸平行拡大縮小・通過グループ一括移動（監査 M1・M5） =====

fn resolve_resize_filter(interp: LayerInterpolation, pixel_art: bool) -> ResizeFilter {
    match interp {
        LayerInterpolation::Nearest => ResizeFilter::Nearest,
        LayerInterpolation::Smooth => ResizeFilter::Lanczos3,
        LayerInterpolation::Auto => {
            if pixel_art {
                ResizeFilter::Nearest
            } else {
                ResizeFilter::Lanczos3
            }
        }
    }
}

/// `Step::SetLayerTransform`：移動・軸平行拡大縮小・通過グループ一括平行移動（`Edit::SetMultiParams` 1 操作）。
pub(in crate::edit::editor) fn set_layer_transform(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    offset: Option<IPoint>,
    delta: Option<IPoint>,
    resize: Option<LayerResizeSpec>,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    let head = st.session.head().clone();
    let g_head = head.to_graph();
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if layer.locked {
        return Err(invalid("ロックされたレイヤーは移動・拡大縮小できません"));
    }

    match layer.kind {
        LayerKind::Adjustment => Err(invalid("調整レイヤーは移動・拡大縮小できません")),
        LayerKind::PassThroughGroup => {
            if resize.is_some() {
                return Err(invalid(
                    "通過グループは拡大縮小できません（分離グループへ切り替えるか個別に拡大縮小してください）",
                ));
            }
            let d = delta
                .or(offset)
                .ok_or_else(|| invalid("通過グループの移動量（delta）を指定してください"))?;
            if d == (IPoint { x: 0, y: 0 }) {
                if matches!(mode, HandleMode::Preview) {
                    // プレビュー中に (0, 0) へ戻ったら元の仮値を解除してヘッドに合わせる
                    st.paint_stream = None;
                    st.session.cancel_preview();
                    editor
                        .runtime
                        .preview(|e| ensure_plan(e, st))
                        .map_err(|e| {
                            EditorError::from_engine("計画を作れません", EngineError::Invalid(e))
                        })?;
                }
                return Ok(Vec::new());
            }
            let updates =
                collect_pass_through_translate_updates(&g_head, &parsed, layer_id, d, true)?;
            if updates.is_empty() {
                return Ok(Vec::new());
            }
            preview_or_commit_edit(
                editor,
                st,
                Edit::SetMultiParams { updates },
                mode,
                "通過グループを一括移動できません",
            )
        }
        LayerKind::Pixel
        | LayerKind::Image
        | LayerKind::IsolatedGroup
        | LayerKind::Text
        | LayerKind::Shape => {
            let next_offset = if let Some(o) = offset {
                o
            } else if let Some(d) = delta {
                IPoint {
                    x: layer
                        .offset
                        .x
                        .checked_add(d.x)
                        .ok_or_else(|| invalid("オフセット X があふれます"))?,
                    y: layer
                        .offset
                        .y
                        .checked_add(d.y)
                        .ok_or_else(|| invalid("オフセット Y があふれます"))?,
                }
            } else {
                layer.offset
            };
            if !coord_ok(next_offset.x) || !coord_ok(next_offset.y) {
                return Err(invalid("オフセット座標が範囲外です（±2^31 以内）"));
            }

            let Some(rz) = resize else {
                // 移動のみ：常に O(1) SetMultiParams（Preview / Merge / Step すべて対応）
                let updates = vec![NodeParamUpdate {
                    node: layer.offset_node,
                    key: "offset".into(),
                    value: json!({ "x": next_offset.x, "y": next_offset.y }),
                }];
                return preview_or_commit_edit(
                    editor,
                    st,
                    Edit::SetMultiParams { updates },
                    mode,
                    "レイヤーを移動できません",
                );
            };

            if rz.width == 0 || rz.height == 0 {
                return Err(invalid("幅と高さは 1 以上を指定してください"));
            }
            let filter = resolve_resize_filter(rz.interpolation, st.pixel_art);
            let filter_json = serde_json::to_value(filter)
                .map_err(|e| EditorError::Failed(format!("filter を直列化できません: {e}")))?;

            // 既にブランチ末尾に排他 image.resize があれば SetMultiParams 1 操作で同時更新（ドラッグプレビュー・数値 Merge 高速化）
            if let Some(rz_id) = layer.resize_node {
                let updates = vec![
                    NodeParamUpdate {
                        node: rz_id,
                        key: "width".into(),
                        value: json!({ "px": rz.width }),
                    },
                    NodeParamUpdate {
                        node: rz_id,
                        key: "height".into(),
                        value: json!({ "px": rz.height }),
                    },
                    NodeParamUpdate {
                        node: rz_id,
                        key: "filter".into(),
                        value: filter_json,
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
                    "レイヤーを変形できません",
                );
            }

            // まだブランチ末尾（layer.effects 上流）に image.resize がない場合：
            // 現在の本体実寸法と同じなら冗長な image.resize を入れず offset だけ更新する
            let (head_plan, head_shapes) = head_plan_for(editor, st, &head)?;
            let head_inputs = st.fingerprinted_inputs_for(&head);
            let limits = editor.runtime.preview(|e| e.limits().clone());
            let content_tail = layer
                .content_tail
                .or(layer.branch_tail)
                .ok_or_else(|| EditorError::Failed("レイヤーのブランチ出力がありません".into()))?;
            let cur_dims = resolve_port_image_dims_and_fmt(
                &g_head,
                &head_plan,
                &head_shapes,
                &head_inputs,
                &limits,
                content_tail,
            )
            .map(|(w, h, _)| (w, h));
            if cur_dims == Some((u64::from(rz.width), u64::from(rz.height))) {
                let updates = vec![NodeParamUpdate {
                    node: layer.offset_node,
                    key: "offset".into(),
                    value: json!({ "x": next_offset.x, "y": next_offset.y }),
                }];
                return preview_or_commit_edit(
                    editor,
                    st,
                    Edit::SetMultiParams { updates },
                    mode,
                    "レイヤーを移動できません",
                );
            }

            // ブランチ末尾（paint.actions がある場合はその下流・layer.effects がある場合はその上流）へ新規 image.resize を差し込み、同時に offset も更新（1 操作）
            let (cons_node, cons_port) = layer
                .content_consumer
                .or(layer.branch_consumer)
                .ok_or_else(|| {
                    EditorError::Failed("レイヤーのブランチ接続先がありません".into())
                })?;
            let mut g = g_head;
            let rz_params = serde_json::to_value(ResizeParams {
                width: Length::Px(rz.width),
                height: Length::Px(rz.height),
                filter,
            })
            .map_err(|e| {
                EditorError::Failed(format!("image.resize の引数を直列化できません: {e}"))
            })?;
            let rz_id = push_node(
                &mut g,
                "image.resize",
                1,
                vec![content_tail],
                rz_params,
                None,
            )?;
            if let Some(cn) = g.nodes.iter_mut().find(|n| n.id == cons_node) {
                cn.inputs[cons_port] = PortRef::Node { id: rz_id };
            }
            if let Some(on) = g.nodes.iter_mut().find(|n| n.id == layer.offset_node) {
                let bp = parse_blend_params(on)?;
                on.v = 2;
                on.params = blend_params_json(bp.mode, bp.opacity, next_offset, bp.composite)?;
            }
            prune_unreachable(&mut g, st.output);
            g.sort_dfs()
                .map_err(|e| EditorError::from_engine("拡大縮小の並びを整列できません", e))?;
            preview_or_commit_edit(
                editor,
                st,
                Edit::Replace { graph: g },
                mode,
                "レイヤーを拡大縮小できません",
            )
        }
    }
}

/// 通過グループ配下の全画素／画像／分離グループ（およびクリッピングチェーン・図形マスク）に対する
/// 一括平行移動 `NodeParamUpdate` 列を収集する（監査 M5）。
/// 分離グループの内側の子は、分離グループ自身の `offset` 移動で一緒に動くため二重移動しない。
fn collect_pass_through_translate_updates(
    g: &Graph,
    parsed: &ParsedTree,
    root_group_id: NodeId,
    delta: IPoint,
    include_root_mask: bool,
) -> Result<Vec<NodeParamUpdate>, EditorError> {
    let by_id: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id, n)).collect();
    let mut seen_keys: BTreeSet<(NodeId, &'static str)> = BTreeSet::new();
    let mut updates: Vec<NodeParamUpdate> = Vec::new();
    let mut mask_roots: Vec<PortRef> = Vec::new();

    if include_root_mask
        && let Some(root) = parsed.layer(root_group_id)
        && let Some(mp) = root.mask_port
    {
        mask_roots.push(mp);
    }

    let mut stack: Vec<NodeId> = parsed
        .chain(ChainTarget::Group(root_group_id))
        .map(|c| c.items.clone())
        .unwrap_or_default();
    let mut visited = BTreeSet::new();

    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(l) = parsed.layer(id) else {
            continue;
        };
        if l.locked {
            return Err(invalid(
                "グループ内にロックされたレイヤーがあるため移動できません",
            ));
        }
        if let Some(mp) = l.mask_port {
            mask_roots.push(mp);
        }
        match l.kind {
            LayerKind::PassThroughGroup => {
                if let Some(ch) = parsed.chain(ChainTarget::Group(id)) {
                    stack.extend(ch.items.iter().copied());
                }
            }
            LayerKind::Pixel
            | LayerKind::Image
            | LayerKind::IsolatedGroup
            | LayerKind::Text
            | LayerKind::Shape => {
                // 自身の offset を平行移動（IsolatedGroup の内部子は二重移動しない！）
                let nx = l
                    .offset
                    .x
                    .checked_add(delta.x)
                    .filter(|&v| coord_ok(v))
                    .ok_or_else(|| invalid("移動後のオフセット X が範囲外です"))?;
                let ny = l
                    .offset
                    .y
                    .checked_add(delta.y)
                    .filter(|&v| coord_ok(v))
                    .ok_or_else(|| invalid("移動後のオフセット Y が範囲外です"))?;
                if seen_keys.insert((l.offset_node, "offset")) {
                    updates.push(NodeParamUpdate {
                        node: l.offset_node,
                        key: "offset".into(),
                        value: json!({ "x": nx, "y": ny }),
                    });
                }
                // ClippedBase のクリップ子（キャンバス座標系）も一緒に平行移動する
                if l.clipped_base
                    && let Some(ch) = parsed.chain(ChainTarget::Clip(id))
                {
                    stack.extend(ch.items.iter().copied());
                }
            }
            LayerKind::Adjustment => {
                // 調整レイヤー本体は offset なし（マスクがあれば上で mask_roots へ登録済み）
            }
        }
    }

    // 図形マスク（mask.shape の rect / ellipse / path）を 1/256 px 単位で平行移動
    let fdx = delta
        .x
        .checked_mul(256)
        .ok_or_else(|| invalid("マスク移動量が範囲外です"))?;
    let fdy = delta
        .y
        .checked_mul(256)
        .ok_or_else(|| invalid("マスク移動量が範囲外です"))?;
    let mut visited_mask = BTreeSet::new();
    while let Some(port) = mask_roots.pop() {
        let PortRef::Node { id } = port else {
            continue;
        };
        if !visited_mask.insert(id) {
            continue;
        }
        let Some(n) = by_id.get(&id).copied() else {
            continue;
        };
        match n.op.as_str() {
            "mask.shape" => {
                let sp: ShapeParams = serde_json::from_value(n.params.clone())
                    .map_err(|e| invalid(format!("mask.shape の引数を読めません: {e}")))?;
                match sp.kind {
                    ShapeKind::Empty => {}
                    ShapeKind::Rect | ShapeKind::Ellipse => {
                        let nx = sp
                            .rect
                            .x
                            .checked_add(fdx)
                            .filter(|&v| fixed_coord_ok(v))
                            .ok_or_else(|| invalid("マスク矩形の X 座標が範囲外です"))?;
                        let ny = sp
                            .rect
                            .y
                            .checked_add(fdy)
                            .filter(|&v| fixed_coord_ok(v))
                            .ok_or_else(|| invalid("マスク矩形の Y 座標が範囲外です"))?;
                        let next_rect = FixedRect {
                            x: nx,
                            y: ny,
                            w: sp.rect.w,
                            h: sp.rect.h,
                        };
                        if seen_keys.insert((id, "rect")) {
                            updates.push(NodeParamUpdate {
                                node: id,
                                key: "rect".into(),
                                value: serde_json::to_value(next_rect).map_err(|e| {
                                    EditorError::Failed(format!("rect を直列化できません: {e}"))
                                })?,
                            });
                        }
                    }
                    ShapeKind::Path => {
                        let mut next_paths = Vec::with_capacity(sp.path.len());
                        for sub in &sp.path {
                            let mut pts = Vec::with_capacity(sub.0.len());
                            for pt in &sub.0 {
                                let nx = pt
                                    .x
                                    .checked_add(fdx)
                                    .filter(|&v| fixed_coord_ok(v))
                                    .ok_or_else(|| invalid("マスクパスの X 座標が範囲外です"))?;
                                let ny = pt
                                    .y
                                    .checked_add(fdy)
                                    .filter(|&v| fixed_coord_ok(v))
                                    .ok_or_else(|| invalid("マスクパスの Y 座標が範囲外です"))?;
                                pts.push(IPoint { x: nx, y: ny });
                            }
                            next_paths.push(FixedPointList(pts));
                        }
                        if seen_keys.insert((id, "path")) {
                            updates.push(NodeParamUpdate {
                                node: id,
                                key: "path".into(),
                                value: serde_json::to_value(next_paths).map_err(|e| {
                                    EditorError::Failed(format!("path を直列化できません: {e}"))
                                })?,
                            });
                        }
                    }
                }
            }
            "mask.paint" => {
                let mp: MaskPaintParams = serde_json::from_value(n.params.clone())
                    .map_err(|e| invalid(format!("mask.paint の引数を読めません: {e}")))?;
                if !mp.actions.is_empty() {
                    let mut next_actions = Vec::with_capacity(mp.actions.len());
                    for action in mp.actions.iter() {
                        let mut pts = Vec::with_capacity(action.points.0.len());
                        for pt in &action.points.0 {
                            let nx =
                                pt.x.checked_add(delta.x)
                                    .filter(|&v| coord_ok(v))
                                    .ok_or_else(|| {
                                        invalid("マスクブラシストロークの X 座標が範囲外です")
                                    })?;
                            let ny =
                                pt.y.checked_add(delta.y)
                                    .filter(|&v| coord_ok(v))
                                    .ok_or_else(|| {
                                        invalid("マスクブラシストロークの Y 座標が範囲外です")
                                    })?;
                            pts.push(IPoint { x: nx, y: ny });
                        }
                        next_actions.push(MaskPaintAction {
                            mode: action.mode,
                            value: action.value,
                            brush: action.brush,
                            points: PointList(pts),
                        });
                    }
                    let list: MaskActionList = next_actions.into_iter().collect();
                    if seen_keys.insert((id, "actions")) {
                        updates.push(NodeParamUpdate {
                            node: id,
                            key: "actions".into(),
                            value: serde_json::to_value(&list).map_err(|e| {
                                EditorError::Failed(format!(
                                    "mask.paint の actions を直列化できません: {e}"
                                ))
                            })?,
                        });
                    }
                }
                for &p in &n.inputs {
                    mask_roots.push(p);
                }
            }
            "mask.wand" => {
                let wp: WandParams = serde_json::from_value(n.params.clone())
                    .map_err(|e| invalid(format!("mask.wand の引数を読めません: {e}")))?;
                let nx = wp
                    .at
                    .x
                    .checked_add(delta.x)
                    .filter(|&v| coord_ok(v))
                    .ok_or_else(|| invalid("自動選択マスク起点の X 座標が範囲外です"))?;
                let ny = wp
                    .at
                    .y
                    .checked_add(delta.y)
                    .filter(|&v| coord_ok(v))
                    .ok_or_else(|| invalid("自動選択マスク起点の Y 座標が範囲外です"))?;
                if seen_keys.insert((id, "at")) {
                    updates.push(NodeParamUpdate {
                        node: id,
                        key: "at".into(),
                        value: json!({ "x": nx, "y": ny }),
                    });
                }
            }
            "mask.refine" | "mask.combine" => {
                for &p in &n.inputs {
                    mask_roots.push(p);
                }
            }
            _ => {}
        }
    }

    Ok(updates)
}

/// 選択範囲をマスクとして添付する新規調整レイヤーの挿入位置 `(target, at)` が、
/// 出力 0 座標系と一致する（下流に非恒等操作がなく、親が移動・拡大縮小付きの分離グループでない）ことを検証する。
pub(super) fn ensure_downstream_identity_for_insert(
    plan: &kura_engine::Plan,
    graph: &Graph,
    output: OutputId,
    target: ChainTarget,
    at: Option<usize>,
    no_chain_msg: &str,
    non_identity_msg: &str,
) -> Result<(), EditorError> {
    let parsed = parse_graph(graph, output).ok_or_else(|| invalid(no_chain_msg))?;
    match target {
        ChainTarget::Root => {
            let chain = parsed
                .chain(ChainTarget::Root)
                .ok_or_else(|| invalid("指定された挿入先のチェーンが存在しません"))?;
            let idx = at.unwrap_or(chain.items.len());
            if idx > chain.items.len() {
                return Err(invalid(format!(
                    "挿入位置 {idx} が範囲外です（長さ {}）",
                    chain.items.len()
                )));
            }
            if idx < chain.items.len() {
                selection::ensure_downstream_identity_including(
                    plan,
                    output,
                    chain.items[idx],
                    no_chain_msg,
                    non_identity_msg,
                )?;
            } else if plan.spine_space_chain(output).is_none() {
                return Err(invalid(no_chain_msg));
            }
        }
        ChainTarget::Group(gid) => {
            let chain = parsed
                .chain(ChainTarget::Group(gid))
                .ok_or_else(|| invalid("指定された挿入先のチェーンが存在しません"))?;
            let idx = at.unwrap_or(chain.items.len());
            if idx > chain.items.len() {
                return Err(invalid(format!(
                    "挿入位置 {idx} が範囲外です（長さ {}）",
                    chain.items.len()
                )));
            }
            let gl = parsed
                .layer(gid)
                .ok_or_else(|| EditorError::NotFound(format!("グループ {}", gid.0)))?;
            if gl.kind == LayerKind::IsolatedGroup
                && (gl.body_offset().is_ok_and(|o| o != IPoint { x: 0, y: 0 })
                    || gl.has_branch_transform())
            {
                return Err(invalid(non_identity_msg));
            }
            selection::ensure_downstream_identity_for_layer(
                plan,
                graph,
                output,
                gid,
                no_chain_msg,
                non_identity_msg,
            )?;
            for &after_id in &chain.items[idx..] {
                let enabled = graph
                    .nodes
                    .iter()
                    .find(|n| n.id == after_id)
                    .is_some_and(|n| n.enabled);
                if enabled
                    && let Some((sm, _)) = plan.node_maps(after_id)
                    && sm != SpaceMap::Identity
                {
                    return Err(invalid(non_identity_msg));
                }
            }
        }
        ChainTarget::Clip(bid) => {
            if parsed.layer(bid).is_none() {
                return Err(EditorError::NotFound(format!("基底レイヤー {}", bid.0)));
            }
            selection::ensure_downstream_identity_for_layer(
                plan,
                graph,
                output,
                bid,
                no_chain_msg,
                non_identity_msg,
            )?;
        }
    }
    Ok(())
}

/// 分離グループ解除／通過化時に、分離グループの `offset` を直接子へ直接グラフ書き換えで引き継ぐ補助。
pub(super) fn apply_offset_delta_to_group_children(
    g: &mut Graph,
    output: OutputId,
    group_id: NodeId,
    delta: IPoint,
) -> Result<(), EditorError> {
    let parsed =
        parse_graph(g, output).ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let updates = collect_pass_through_translate_updates(g, &parsed, group_id, delta, false)?;
    for upd in updates {
        if let Some(n) = g.nodes.iter_mut().find(|n| n.id == upd.node)
            && let Some(obj) = n.params.as_object_mut()
        {
            obj.insert(upd.key, upd.value);
        }
    }
    Ok(())
}
