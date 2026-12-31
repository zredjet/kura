//! レイヤーの属性編集（メタ・可視・合成モード／不透明度・レイヤーマスク）。

use kura_engine::doc::{LayerRole, NodeId, NodeMeta, PortRef};
use kura_engine::geom::IPoint;
use kura_engine::ops::layer::blend::{LayerBlendMode, LayerComposite};
use kura_engine::session::{CommitMode, Edit, NodeParamUpdate};
use kura_engine::{Dim, EngineError, Shape};
use serde_json::json;

use super::super::tree::{extract_unit, parse_graph, prune_unreachable};
use super::super::{ChainTarget, LayerKind, LayerMaskInit, LayerMode};
use super::graph::{
    blank_params_json, blend_params_json, canvas_blank_spec, commit_graph_replace, invalid,
    preview_or_commit_edit, promote_standalone_to_blend, push_node, rewire_entry_ports,
};
use super::transform::apply_offset_delta_to_group_children;
use super::vector_text::compensate_effects_edit;
use crate::edit::editor::audio::handles::HandleMode;
use crate::edit::editor::selection;
use crate::edit::editor::{Editor, EditorError, State, commit_checked, commit_doc_checked};

// ===== 3. 属性（メタ・可視・合成モード／不透明度・レイヤーマスク） =====

/// `Step::SetLayerMeta`：`Edit::SetNodeMeta` による 0 タイル再描画のリネーム・ロック切替（1 Undo 単位）。
pub(in crate::edit::editor) fn set_layer_meta(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    name: Option<Option<String>>,
    locked: Option<bool>,
) -> Result<Vec<NodeId>, EditorError> {
    let head = st.session.head();
    let node = head
        .node(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?;
    let mut meta = node.meta.cloned().unwrap_or_default();
    if let Some(next_name) = name {
        meta.name = next_name;
    }
    if let Some(next_locked) = locked {
        meta.locked = next_locked;
    }
    let normalized =
        NodeMeta::normalize(Some(meta), layer_id).map_err(|issue| EditorError::Invalid {
            message: issue.message.clone(),
            issues: vec![issue],
        })?;
    editor
        .runtime
        .preview(|e| {
            commit_doc_checked(
                e,
                st,
                Edit::SetNodeMeta {
                    node: layer_id,
                    meta: normalized,
                },
                CommitMode::Step,
            )
        })
        .map_err(|e| EditorError::from_engine("レイヤー情報を更新できません", e))?;
    Ok(Vec::new())
}

/// `Step::SetLayerVisible`：可視 ON/OFF（`Edit::SetEnabled` 1 操作。対象が `layer.effects` ノードなら `effects_pad` も原子補償）。
pub(in crate::edit::editor) fn set_layer_visible(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    visible: bool,
) -> Result<Vec<NodeId>, EditorError> {
    let raw_edit = Edit::SetEnabled {
        node: layer_id,
        enabled: visible,
    };
    let edit = compensate_effects_edit(st.session.head(), st.output, &raw_edit)
        .map_err(|e| EditorError::from_engine("レイヤーの表示を切り替えられません", e))?
        .unwrap_or(raw_edit);
    editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("レイヤーの表示を切り替えられません", e))?;
    Ok(Vec::new())
}

/// `Step::SetLayerBlend`：合成モード（通過⇔分離 1 操作変換含む）・不透明度変更。
pub(in crate::edit::editor) fn set_layer_blend(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    mode: Option<LayerMode>,
    opacity: Option<f64>,
    commit_mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if let Some(op) = opacity
        && (!op.is_finite() || !(0.0..=1.0).contains(&op))
    {
        return Err(invalid("不透明度は 0.0〜1.0 の範囲で指定してください"));
    }
    let g_head = st.session.head().to_graph();
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if layer.locked {
        return Err(invalid(
            "ロックされたレイヤーの合成モード・不透明度は変更できません",
        ));
    }
    if layer.selection_transform {
        return Err(invalid(
            "選択部分の変形の合成モード・不透明度は変更できません",
        ));
    }

    let is_group = matches!(
        layer.kind,
        LayerKind::IsolatedGroup | LayerKind::PassThroughGroup
    );
    if mode == Some(LayerMode::PassThrough) && !is_group {
        return Err(invalid("通過モードはグループにだけ設定できます"));
    }

    // 1. 通過グループ ⇔ 分離グループの切替（1 Undo 単位）
    if is_group
        && let Some(target_mode) = mode
        && ((layer.kind == LayerKind::PassThroughGroup
            && matches!(target_mode, LayerMode::Blend(_)))
            || (layer.kind == LayerKind::IsolatedGroup && target_mode == LayerMode::PassThrough))
    {
        let next_opacity = opacity.unwrap_or(layer.opacity);
        let mut g = g_head;
        match target_mode {
            LayerMode::Blend(blend_mode) => {
                // PassThroughGroup → IsolatedGroup
                let (w, h, fmt) = canvas_blank_spec(st)?;
                let g0 = push_node(
                    &mut g,
                    "image.blank",
                    1,
                    Vec::new(),
                    blank_params_json(w, h, fmt),
                    None,
                )?;
                let children = parsed
                    .chain(ChainTarget::Group(layer_id))
                    .map(|c| c.items.clone())
                    .unwrap_or_default();
                if children.is_empty() {
                    if let Some(gn) = g.nodes.iter_mut().find(|n| n.id == layer_id) {
                        gn.inputs[1] = PortRef::Node { id: g0 };
                    }
                } else {
                    let first_child = parsed
                        .layer(children[0])
                        .ok_or_else(|| EditorError::Failed("先頭子レイヤーがありません".into()))?;
                    let first_unit = extract_unit(&g, &parsed, first_child)?;
                    rewire_entry_ports(&mut g, &first_unit.entry_ports, PortRef::Node { id: g0 })?;
                }
                let gn = g
                    .nodes
                    .iter_mut()
                    .find(|n| n.id == layer_id)
                    .ok_or_else(|| EditorError::NotFound(format!("グループ {}", layer_id.0)))?;
                gn.v = 2;
                gn.params = blend_params_json(
                    blend_mode,
                    next_opacity,
                    IPoint { x: 0, y: 0 },
                    LayerComposite::Over,
                )?;
                let mut meta = gn.meta.clone().unwrap_or_default();
                meta.role = Some(LayerRole::IsolatedGroup);
                gn.meta = NodeMeta::normalize(Some(meta), layer_id).map_err(|issue| {
                    EditorError::Invalid {
                        message: issue.message.clone(),
                        issues: vec![issue],
                    }
                })?;
            }
            LayerMode::PassThrough => {
                // IsolatedGroup → PassThroughGroup
                if layer.clipped || layer.clipped_base {
                    return Err(invalid(
                        "クリッピング中の分離グループは通過グループへ切り替えられません",
                    ));
                }
                if layer.has_branch_transform() {
                    return Err(invalid(
                        "変形や拡大縮小が付いた分離グループは通過グループへ切り替えられません",
                    ));
                }
                if layer.effects_node.is_some() {
                    return Err(invalid(
                        "レイヤー効果が付いた分離グループは通過グループへ切り替えられません",
                    ));
                }
                if layer.offset != (IPoint { x: 0, y: 0 }) {
                    apply_offset_delta_to_group_children(
                        &mut g,
                        st.output,
                        layer_id,
                        layer.offset,
                    )?;
                }
                let children = parsed
                    .chain(ChainTarget::Group(layer_id))
                    .map(|c| c.items.clone())
                    .unwrap_or_default();
                if children.is_empty() {
                    if let Some(gn) = g.nodes.iter_mut().find(|n| n.id == layer_id) {
                        gn.inputs[1] = layer.prev;
                    }
                } else {
                    let first_child = parsed
                        .layer(children[0])
                        .ok_or_else(|| EditorError::Failed("先頭子レイヤーがありません".into()))?;
                    let first_unit = extract_unit(&g, &parsed, first_child)?;
                    rewire_entry_ports(&mut g, &first_unit.entry_ports, layer.prev)?;
                }
                let gn = g
                    .nodes
                    .iter_mut()
                    .find(|n| n.id == layer_id)
                    .ok_or_else(|| EditorError::NotFound(format!("グループ {}", layer_id.0)))?;
                gn.v = 2;
                gn.params = blend_params_json(
                    LayerBlendMode::Normal,
                    next_opacity,
                    IPoint { x: 0, y: 0 },
                    LayerComposite::Mix,
                )?;
                let mut meta = gn.meta.clone().unwrap_or_default();
                meta.role = Some(LayerRole::PassThroughGroup);
                gn.meta = NodeMeta::normalize(Some(meta), layer_id).map_err(|issue| {
                    EditorError::Invalid {
                        message: issue.message.clone(),
                        issues: vec![issue],
                    }
                })?;
            }
        }
        prune_unreachable(&mut g, st.output);
        g.sort_dfs()
            .map_err(|e| EditorError::from_engine("グループ変換の並びを整列できません", e))?;
        return preview_or_commit_edit(
            editor,
            st,
            Edit::Replace { graph: g },
            commit_mode,
            "グループの合成モードを切り替えられません",
        );
    }

    // 2. 既存単独線形操作の昇格（モードまたは不透明度変更時）
    if layer.standalone {
        let target_mode = match mode {
            Some(LayerMode::Blend(m)) => m,
            _ => LayerBlendMode::Normal,
        };
        let target_op = opacity.unwrap_or(1.0);
        let mut g = g_head;
        let new_id = promote_standalone_to_blend(
            &mut g,
            st.output,
            layer_id,
            target_mode,
            target_op,
            LayerComposite::Over,
        )?;
        prune_unreachable(&mut g, st.output);
        g.sort_dfs()
            .map_err(|e| EditorError::from_engine("レイヤー昇格の並びを整列できません", e))?;
        let mut created = preview_or_commit_edit(
            editor,
            st,
            Edit::Replace { graph: g },
            commit_mode,
            "合成モードを変更できません",
        )?;
        if matches!(commit_mode, HandleMode::Commit(_)) {
            created = vec![new_id];
        }
        return Ok(created);
    }

    // 3. 高速経路：`Edit::SetMultiParams`（Preview / Merge / Step すべて O(1)）
    let mut updates = Vec::new();
    if let Some(LayerMode::Blend(m)) = mode
        && layer.kind != LayerKind::PassThroughGroup
    {
        let mode_json = serde_json::to_value(m)
            .map_err(|e| EditorError::Failed(format!("mode を直列化できません: {e}")))?;
        updates.push(NodeParamUpdate {
            node: layer_id,
            key: "mode".into(),
            value: mode_json,
        });
    }
    if let Some(op) = opacity {
        updates.push(NodeParamUpdate {
            node: layer_id,
            key: "opacity".into(),
            value: json!(op),
        });
    }
    if updates.is_empty() {
        return Ok(Vec::new());
    }
    preview_or_commit_edit(
        editor,
        st,
        Edit::SetMultiParams { updates },
        commit_mode,
        "レイヤーの合成モード・不透明度を変更できません",
    )
}

/// `Step::AddLayerMask`：任意のレイヤーへレイヤーマスク（全白／全黒／現在の選択範囲）を 1 操作で追加する。
pub(in crate::edit::editor) fn add_layer_mask(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    init: LayerMaskInit,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声エディタではレイヤーマスクを追加できません"));
    }
    let head = st.session.head().clone();
    let mut g = head.to_graph();
    let head_shapes = st.shapes_for(&head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if layer.locked {
        return Err(invalid("ロックされたレイヤーにはマスクを追加できません"));
    }
    if layer.selection_transform {
        return Err(invalid("選択部分の変形にはマスクを追加できません"));
    }
    if layer.mask_port.is_some() {
        return Err(invalid("このレイヤーにはすでにマスクが付いています"));
    }

    let (sel_expr, sel_full) = if init == LayerMaskInit::FromSelection {
        selection::ensure_downstream_identity_for_layer(
            &head_plan,
            &g,
            st.output,
            layer_id,
            "このレイヤーへ選択範囲からマスクを追加できません",
            "後ろに大きさや向きを変える操作や移動・拡大縮小付きグループがあるため、選択範囲からマスクを追加できません",
        )?;
        let (w, h, _) = canvas_blank_spec(st)?;
        let expr = st
            .selection
            .effective_expr()
            .cloned()
            .ok_or_else(|| invalid("選択範囲がありません"))?;
        expr.check_limits()?;
        (Some(expr), Some((u64::from(w), u64::from(h))))
    } else {
        (None, None)
    };

    // 全白マスクの矩形寸法は出力 0 ではなく、対象レイヤーの合成基準ポート `layer.prev` の
    // `head_plan` 上の実寸から決定する（下流に `image.crop` 等があっても対象位置の正確な寸法に揃う）。
    let reveal_dims = if init == LayerMaskInit::RevealAll {
        let ref_shape =
            crate::edit::editor::histogram::port_shape(&head_plan, &head_shapes, layer.prev)
                .ok_or_else(|| EditorError::Failed("レイヤー入力の形を推論できません".into()))?;
        let Shape::Image {
            w: Dim::Exact(rw),
            h: Dim::Exact(rh),
            ..
        } = ref_shape
        else {
            return Err(invalid(
                "幅と高さが確定した画像レイヤーにだけ全白マスクを追加できます",
            ));
        };
        Some((rw, rh))
    } else {
        None
    };

    // 単独線形調整ならダイヤモンドへ昇格してからマスクを付ける
    let target_blend = if layer.standalone {
        promote_standalone_to_blend(
            &mut g,
            st.output,
            layer_id,
            LayerBlendMode::Normal,
            1.0,
            LayerComposite::Over,
        )?
    } else {
        layer_id
    };

    let ref_port = g
        .nodes
        .iter()
        .find(|n| n.id == target_blend)
        .and_then(|n| n.inputs.first().copied())
        .ok_or_else(|| EditorError::Failed("レイヤーの入力 0 がありません".into()))?;

    let mask_tail = match init {
        LayerMaskInit::RevealAll => {
            let (rw, rh) = reveal_dims
                .ok_or_else(|| EditorError::Failed("マスクの寸法を取得できません".into()))?;
            let (Some(fw), Some(fh)) = (rw.checked_mul(256), rh.checked_mul(256)) else {
                return Err(EditorError::TooLarge("画像が大きすぎます".into()));
            };
            let shape_id = push_node(
                &mut g,
                "mask.shape",
                1,
                vec![ref_port],
                json!({
                    "kind": "rect",
                    "rect": { "x": 0, "y": 0, "w": fw, "h": fh },
                    "path": [],
                    "fillRule": "nonzero",
                    "antialias": false,
                    "format": "gray8",
                }),
                None,
            )?;
            push_node(
                &mut g,
                "mask.refine",
                1,
                vec![PortRef::Node { id: shape_id }],
                json!({ "morph": 0, "feather": 0.0, "invert": false }),
                None,
            )?
        }
        LayerMaskInit::HideAll => {
            let shape_id = push_node(
                &mut g,
                "mask.shape",
                1,
                vec![ref_port],
                json!({
                    "kind": "empty",
                    "rect": { "x": 0, "y": 0, "w": 0, "h": 0 },
                    "path": [],
                    "fillRule": "nonzero",
                    "antialias": false,
                    "format": "gray8",
                }),
                None,
            )?;
            push_node(
                &mut g,
                "mask.refine",
                1,
                vec![PortRef::Node { id: shape_id }],
                json!({ "morph": 0, "feather": 0.0, "invert": false }),
                None,
            )?
        }
        LayerMaskInit::FromSelection => {
            let expr = sel_expr
                .as_ref()
                .ok_or_else(|| invalid("選択範囲がありません"))?;
            let (tail, _, _) = selection::expand_expr_into_graph(expr, &mut g, ref_port, false)?;
            tail
        }
    };

    let bn = g
        .nodes
        .iter_mut()
        .find(|n| n.id == target_blend)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", target_blend.0)))?;
    if bn.inputs.len() == 2 {
        bn.inputs.push(PortRef::Node { id: mask_tail });
    } else if bn.inputs.len() >= 3 {
        bn.inputs[2] = PortRef::Node { id: mask_tail };
    } else {
        return Err(EditorError::Failed("layer.blend の入力が足りません".into()));
    }

    prune_unreachable(&mut g, st.output);
    g.sort_dfs()
        .map_err(|e| EditorError::from_engine("マスク追加の並びを整列できません", e))?;

    if let (Some(expr), Some(full)) = (sel_expr, sel_full) {
        let before_rev = st.session.head_rev();
        let committed = editor
            .runtime
            .preview(|e| commit_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
            .map_err(|e| EditorError::from_engine("選択範囲からマスクを追加できません", e))?;
        selection::finish_selection_apply(editor, st, before_rev, committed, expr, full);
        Ok(vec![target_blend])
    } else {
        editor
            .runtime
            .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
            .map_err(|e| EditorError::from_engine("レイヤーマスクを追加できません", e))?;
        Ok(vec![target_blend])
    }
}

/// `Step::RemoveLayerMask`：レイヤー本体を残したままマスクポートとプライベートマスクブランチを 1 操作で外す。
pub(in crate::edit::editor) fn remove_layer_mask(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
) -> Result<Vec<NodeId>, EditorError> {
    let mut g = st.session.head().to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?;
    if layer.locked {
        return Err(invalid("ロックされたレイヤーのマスクは外せません"));
    }
    if layer.mask_port.is_none() {
        return Err(invalid("このレイヤーにはマスクがありません"));
    }
    let bn = g
        .nodes
        .iter_mut()
        .find(|n| n.id == layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?;
    if bn.op != "layer.blend" || bn.inputs.len() < 3 {
        return Err(invalid(
            "この操作からレイヤーマスクだけを外すことはできません",
        ));
    }
    bn.inputs.truncate(2);
    commit_graph_replace(editor, st, g, Vec::new())
}
