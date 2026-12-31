//! 文字レイヤー・図形レイヤー・パス変換・レイヤー効果とそのオフセット補正（M25 段 4）。

use std::collections::BTreeSet;

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole as DocRole, InputSlot, LayerRole, NodeId, NodeMeta,
    OutputId, PortRef,
};
use kura_engine::error::{Issue, IssueCode, Issues};
use kura_engine::geom::{IPoint, coord_ok};
use kura_engine::ops::layer::blend::LayerBlendMode;
use kura_engine::ops::layer::effects::{LayerEffectsParams, effects_pad};
use kura_engine::ops::shape::render::{
    ShapeKind as VectorShapeKind, ShapeRenderParams, shape_bounds, shape_to_vector_path,
};
use kura_engine::ops::text::render::{TextRenderParams, text_layout_metrics};
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::session::{CommitMode, Edit, NodeParamUpdate, Snapshot};
use kura_engine::value::FontData;
use kura_engine::{Digest, EngineError, Value};
use serde_json::{Value as Json, json};

use super::super::tree::{
    LayerUnit, ParsedLayer, collect_node_fonts, parse_graph, prune_unreachable,
};
use super::super::{ChainTarget, LayerKind};
use super::graph::{
    attach_unit, blend_params_json, cancel_preview_only, canvas_blank_spec, checked_offset_add,
    checked_offset_sub, commit_graph_replace, invalid, neutral_input_port, parse_blend_params,
    preview_or_commit_edit, preview_or_commit_with_created, push_node, validate_target_for_insert,
};
use crate::edit::editor::audio::handles::HandleMode;
use crate::edit::editor::{
    Editor, EditorEnv, EditorError, LoadedFixed, State, register_fixed_external, source,
};
use crate::edit::{anchors, versions};
use crate::import::format_id;
use crate::library::{hex, ledger};

// ===== 7. 文字レイヤー・図形レイヤー・パス変換・レイヤー効果（M25 段 4。docs/editing.md §25.5） =====

const MAX_TEXT_FONT_SLOTS: usize = 8;

type FixedPoolKey = (Digest, [u8; 32]);

/// 読み込み済みフォント 1 スロット分の解決情報。
struct ResolvedFontSlot {
    hash: [u8; 32],
    pool_key: FixedPoolKey,
}

fn rollback_pool_keys(st: &mut State, inserted: &[FixedPoolKey]) {
    let mut changed = false;
    for key in inserted {
        if let Some(removed) = st.fixed_pool.remove(key) {
            st.cache.unregister_external(&removed.input.value);
            changed = true;
        }
    }
    if changed {
        let _ = st.lease.settle(&mut st.cache);
    }
}

/// ライブラリのフォントアイテム ID 列を `st.fixed_pool` へ読み込み、`Value::Font` であることを検証する。
/// 途中失敗時はこの呼び出しで新規登録したプール要素をすべて巻き戻す。
fn load_font_items_into_pool(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    item_ids: &[i64],
) -> Result<(Vec<ResolvedFontSlot>, Vec<FixedPoolKey>), EditorError> {
    if item_ids.is_empty() {
        return Err(invalid("主フォントを指定してください"));
    }
    if item_ids.len() > MAX_TEXT_FONT_SLOTS {
        return Err(invalid(format!(
            "フォントは主フォントとフォールバック合わせて最大 {MAX_TEXT_FONT_SLOTS} 個までです"
        )));
    }
    let db = env.library.db();
    let layout = env.library.layout();
    let decode = DecodeOptions::default();
    let options_digest = anchors::options_digest(&decode)?;
    let limits = editor.runtime.preview(|e| e.limits().clone());

    let mut slots = Vec::with_capacity(item_ids.len());
    let mut inserted_keys: Vec<(Digest, [u8; 32])> = Vec::new();
    let res = (|| -> Result<(), EditorError> {
        for &item_id in item_ids {
            let head = db
                .read(|c| versions::head(c, item_id))?
                .ok_or_else(|| EditorError::NotFound(format!("フォントアイテム {item_id}")))?;
            if head.trashed {
                return Err(EditorError::Conflict(
                    "ゴミ箱のフォントアイテムは文字レイヤーに使えません".into(),
                ));
            }
            let (blob_id, ext, _) = db
                .read(|c| ledger::blob_of(c, &head.hash))?
                .ok_or_else(|| EditorError::NotFound(format!("フォント（{}）", hex(&head.hash))))?;
            let format = format_id(&ext).ok_or_else(|| {
                invalid(format!("フォントの形式（{ext}）は文字レイヤーで使えません"))
            })?;
            if !matches!(format, "ttf" | "otf" | "ttc" | "woff") {
                return Err(invalid(format!(
                    "形式 {ext} は文字レイヤーでは使えません（TTF / OTF / TTC / WOFF に対応）"
                )));
            }
            let key = (Digest(head.hash), options_digest);
            if let Some(existing) = st.fixed_pool.get(&key) {
                if !matches!(existing.input.value, Value::Font(_)) {
                    return Err(invalid("指定されたアイテムはフォントではありません"));
                }
            } else {
                let anchor = db
                    .read(|c| anchors::find(c, &head.hash, &options_digest))?
                    .map(|a| {
                        let path = layout.content_path(&a.hash, &a.ext);
                        (a, path)
                    });
                let original_path = layout.content_path(&head.hash, &ext);
                let read = source::read(&source::SourceCx {
                    runtime: &editor.runtime,
                    codecs: &editor.codecs,
                    original: &original_path,
                    source: Digest(head.hash),
                    format,
                    opts: &decode,
                    anchor,
                    limits: &limits,
                    mon: editor.cancel.as_ref(),
                    shape: None,
                    check_whole: false,
                })?;
                if !matches!(read.value, Value::Font(_)) {
                    return Err(invalid("指定されたアイテムは有効なフォントではありません"));
                }
                let shape = read.value.shape();
                let input =
                    FingerprintedInput::decoded(read.value, Digest(head.hash), &read.decoded);
                register_fixed_external(st, &editor.runtime, &input.value)?;
                st.fixed_pool.insert(
                    key,
                    LoadedFixed {
                        input,
                        shape,
                        blob_id,
                        format,
                    },
                );
                inserted_keys.push(key);
            }
            slots.push(ResolvedFontSlot {
                hash: head.hash,
                pool_key: key,
            });
        }
        Ok(())
    })();
    if let Err(err) = res {
        rollback_pool_keys(st, &inserted_keys);
        return Err(err);
    }
    Ok((slots, inserted_keys))
}

fn ensure_fixed_input_slot(
    g: &mut Graph,
    hash: [u8; 32],
    decode: &DecodeOptions,
) -> Result<InputId, EditorError> {
    let role = DocRole::Fixed { hash: Digest(hash) };
    if let Some(slot) = g
        .inputs
        .iter()
        .find(|s| s.role == role && &s.decode == decode)
    {
        return Ok(slot.id);
    }
    let next_id = g
        .inputs
        .iter()
        .map(|s| s.id.0)
        .max()
        .map_or(Some(0), |m| m.checked_add(1))
        .ok_or_else(|| EditorError::TooLarge("入力スロットの ID を使い切りました".into()))?;
    let id = InputId(next_id);
    g.inputs.push(InputSlot {
        id,
        role,
        decode: decode.clone(),
    });
    Ok(id)
}

fn collect_pool_fonts<'a>(
    st: &'a State,
    slots: &[ResolvedFontSlot],
) -> Result<Vec<&'a FontData>, EditorError> {
    let mut fonts = Vec::with_capacity(slots.len());
    for s in slots {
        let loaded = st
            .fixed_pool
            .get(&s.pool_key)
            .ok_or_else(|| EditorError::Failed("フォントプールに値がありません".into()))?;
        let Value::Font(f) = &loaded.input.value else {
            return Err(invalid("フォントとして読み込めませんでした"));
        };
        fonts.push(f.as_ref());
    }
    Ok(fonts)
}

fn text_params_to_updates(
    node: NodeId,
    params: &TextRenderParams,
) -> Result<Vec<NodeParamUpdate>, EditorError> {
    let val = serde_json::to_value(params)
        .map_err(|e| EditorError::Failed(format!("text.render の引数を直列化できません: {e}")))?;
    let Some(map) = val.as_object() else {
        return Err(EditorError::Failed(
            "text.render の引数がオブジェクトではありません".into(),
        ));
    };
    let mut updates = Vec::with_capacity(map.len());
    for (k, v) in map {
        if k == "scaleLevel" {
            continue;
        }
        updates.push(NodeParamUpdate {
            node,
            key: k.clone(),
            value: v.clone(),
        });
    }
    Ok(updates)
}

/// `Step::AddTextLayer`：文字レイヤー（`text.render` v1＋`layer.blend` v2、`InputRole::Fixed` フォント）を 1 操作追加する（M25 段 4）。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor) fn add_text_layer(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    font_item_id: i64,
    fallback_font_item_ids: Vec<i64>,
    params_json: Json,
    anchor: IPoint,
    target: ChainTarget,
    at: Option<usize>,
    name: Option<String>,
) -> Result<Vec<NodeId>, EditorError> {
    let blank_spec = canvas_blank_spec(st)?;
    let mut params: TextRenderParams = serde_json::from_value(params_json)
        .map_err(|e| invalid(format!("text.render の引数が正しくありません: {e}")))?;
    params.scale_level = 0;

    let mut all_ids = Vec::with_capacity(1 + fallback_font_item_ids.len());
    all_ids.push(font_item_id);
    all_ids.extend(fallback_font_item_ids);
    let (slots, inserted_keys) = load_font_items_into_pool(env, editor, st, &all_ids)?;

    let res = (|| -> Result<Vec<NodeId>, EditorError> {
        let limits = editor.runtime.preview(|e| e.limits().clone());
        let fonts = collect_pool_fonts(st, &slots)?;
        let metrics = text_layout_metrics(&params, &fonts, &limits)
            .map_err(|e| EditorError::from_engine("文字レイヤーのレイアウトを計算できません", e))?;
        let offset = checked_offset_add(anchor, metrics.origin_x, metrics.origin_y)?;

        let mut g = st.session.head().to_graph();
        let composite = validate_target_for_insert(&mut g, st.output, target, blank_spec, 0)?;
        let decode = DecodeOptions::default();
        let mut text_inputs = Vec::with_capacity(slots.len());
        for s in &slots {
            let in_id = ensure_fixed_input_slot(&mut g, s.hash, &decode)?;
            text_inputs.push(PortRef::Input { id: in_id });
        }
        let params_val = serde_json::to_value(&params).map_err(|e| {
            EditorError::Failed(format!("text.render の引数を直列化できません: {e}"))
        })?;
        let text_id = push_node(&mut g, "text.render", 1, text_inputs, params_val, None)?;
        let dummy_prev = neutral_input_port(&g);
        let blend_id = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![dummy_prev, PortRef::Node { id: text_id }],
            blend_params_json(LayerBlendMode::Normal, 1.0, offset, composite)?,
            Some(NodeMeta {
                name,
                locked: false,
                role: Some(LayerRole::Text),
            }),
        )?;
        let unit = LayerUnit {
            rep: blend_id,
            prev: dummy_prev,
            nodes: BTreeSet::from([text_id, blend_id]),
            entry_ports: vec![(blend_id, 0)],
        };
        attach_unit(&mut g, st.output, target, at, &unit)?;
        commit_graph_replace(editor, st, g, vec![blend_id])
    })();

    if res.is_err() {
        rollback_pool_keys(st, &inserted_keys);
    }
    res
}

/// `Step::UpdateTextLayer`：文字レイヤーの内容・書式・フォントを非破壊更新する（0 ドリフト原子補償。M25 段 4）。
pub(in crate::edit::editor) fn update_text_layer(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    params_json: Json,
    font_item_ids: Option<Vec<i64>>,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタでは文字レイヤーを編集できません"));
    }
    let head = st.session.head().clone();
    let g_head = head.to_graph();
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if parsed.is_effectively_locked(layer_id) {
        return Err(invalid("ロックされた文字レイヤーは編集できません"));
    }
    if layer.kind != LayerKind::Text {
        return Err(invalid("文字レイヤーではありません"));
    }
    let text_id = layer
        .text_node
        .ok_or_else(|| EditorError::Failed("文字ノードが見つかりません".into()))?;
    let text_node = g_head
        .nodes
        .iter()
        .find(|n| n.id == text_id)
        .ok_or_else(|| EditorError::Failed("文字ノードが見つかりません".into()))?;

    let mut prev_params: TextRenderParams = serde_json::from_value(text_node.params.clone())
        .map_err(|e| invalid(format!("既存の text.render 引数を読めません: {e}")))?;
    prev_params.scale_level = 0;
    let mut next_params: TextRenderParams = serde_json::from_value(params_json)
        .map_err(|e| invalid(format!("text.render の引数が正しくありません: {e}")))?;
    next_params.scale_level = 0;

    let limits = editor.runtime.preview(|e| e.limits().clone());
    let head_inputs = st.fingerprinted_inputs_for(&head);
    let prev_fonts = collect_node_fonts(text_node, &head_inputs)
        .ok_or_else(|| EditorError::Failed("現在の文字フォント入力を読めません".into()))?;
    let prev_metrics = text_layout_metrics(&prev_params, &prev_fonts, &limits)
        .map_err(|e| EditorError::from_engine("現在の文字レイアウトを計算できません", e))?;

    // フォント入れ替えなし：O(1) SetMultiParams で text.render 引数と offset 差分を 1 操作原子更新
    let Some(new_font_ids) = font_item_ids else {
        let next_metrics = text_layout_metrics(&next_params, &prev_fonts, &limits)
            .map_err(|e| EditorError::from_engine("文字レイヤーのレイアウトを計算できません", e))?;
        let mut updates = text_params_to_updates(text_id, &next_params)?;
        if !layer.has_branch_transform() {
            let dx = next_metrics
                .origin_x
                .checked_sub(prev_metrics.origin_x)
                .ok_or_else(|| invalid("文字原点差分 X があふれます"))?;
            let dy = next_metrics
                .origin_y
                .checked_sub(prev_metrics.origin_y)
                .ok_or_else(|| invalid("文字原点差分 Y があふれます"))?;
            if dx != 0 || dy != 0 {
                let next_offset = checked_offset_add(layer.offset, dx, dy)?;
                updates.push(NodeParamUpdate {
                    node: layer.offset_node,
                    key: "offset".into(),
                    value: json!({ "x": next_offset.x, "y": next_offset.y }),
                });
            }
        }
        return preview_or_commit_edit(
            editor,
            st,
            Edit::SetMultiParams { updates },
            mode,
            "文字レイヤーを更新できません",
        );
    };

    // フォント入れ替えあり：新フォントをロードし Edit::Replace 1 操作で差し替え＋未使用スロット自動剪定
    let (slots, inserted_keys) = load_font_items_into_pool(env, editor, st, &new_font_ids)?;
    let res = (|| -> Result<Vec<NodeId>, EditorError> {
        let next_fonts = collect_pool_fonts(st, &slots)?;
        let next_metrics = text_layout_metrics(&next_params, &next_fonts, &limits)
            .map_err(|e| EditorError::from_engine("文字レイヤーのレイアウトを計算できません", e))?;
        let next_offset = if !layer.has_branch_transform() {
            let dx = next_metrics
                .origin_x
                .checked_sub(prev_metrics.origin_x)
                .ok_or_else(|| invalid("文字原点差分 X があふれます"))?;
            let dy = next_metrics
                .origin_y
                .checked_sub(prev_metrics.origin_y)
                .ok_or_else(|| invalid("文字原点差分 Y があふれます"))?;
            if dx != 0 || dy != 0 {
                Some(checked_offset_add(layer.offset, dx, dy)?)
            } else {
                None
            }
        } else {
            None
        };

        let mut next_g = g_head;
        let decode = DecodeOptions::default();
        let mut new_inputs = Vec::with_capacity(slots.len());
        for s in &slots {
            let in_id = ensure_fixed_input_slot(&mut next_g, s.hash, &decode)?;
            new_inputs.push(PortRef::Input { id: in_id });
        }
        let params_val = serde_json::to_value(&next_params).map_err(|e| {
            EditorError::Failed(format!("text.render の引数を直列化できません: {e}"))
        })?;
        if let Some(tn) = next_g.nodes.iter_mut().find(|n| n.id == text_id) {
            tn.inputs = new_inputs;
            tn.params = params_val;
        }
        if let Some(off) = next_offset
            && let Some(on) = next_g.nodes.iter_mut().find(|n| n.id == layer.offset_node)
        {
            let bp = parse_blend_params(on)?;
            on.v = 2;
            on.params = blend_params_json(bp.mode, bp.opacity, off, bp.composite)?;
        }
        prune_unreachable(&mut next_g, st.output);
        next_g
            .sort_dfs()
            .map_err(|e| EditorError::from_engine("文字レイヤー更新の並びを整列できません", e))?;
        preview_or_commit_with_created(
            editor,
            st,
            Edit::Replace { graph: next_g },
            mode,
            "文字レイヤーを更新できません",
            None,
        )
    })();

    if res.is_err() {
        rollback_pool_keys(st, &inserted_keys);
    }
    res
}

/// `Step::AddShapeLayer`：図形レイヤー（`shape.render` v1＋`layer.blend` v2）を 1 操作追加する（M25 段 4）。
pub(in crate::edit::editor) fn add_shape_layer(
    editor: &Editor,
    st: &mut State,
    params_json: Json,
    anchor: IPoint,
    target: ChainTarget,
    at: Option<usize>,
    name: Option<String>,
) -> Result<Vec<NodeId>, EditorError> {
    let blank_spec = canvas_blank_spec(st)?;
    let mut params: ShapeRenderParams = serde_json::from_value(params_json)
        .map_err(|e| invalid(format!("shape.render の引数が正しくありません: {e}")))?;
    params.scale_level = 0;
    let bounds = shape_bounds(&params)
        .map_err(|e| EditorError::from_engine("図形の外接矩形を計算できません", e))?;
    let offset = checked_offset_add(anchor, bounds.origin_x, bounds.origin_y)?;

    let mut g = st.session.head().to_graph();
    let composite = validate_target_for_insert(&mut g, st.output, target, blank_spec, 0)?;
    let params_val = serde_json::to_value(&params)
        .map_err(|e| EditorError::Failed(format!("shape.render の引数を直列化できません: {e}")))?;
    let shape_id = push_node(&mut g, "shape.render", 1, Vec::new(), params_val, None)?;
    let dummy_prev = neutral_input_port(&g);
    let blend_id = push_node(
        &mut g,
        "layer.blend",
        2,
        vec![dummy_prev, PortRef::Node { id: shape_id }],
        blend_params_json(LayerBlendMode::Normal, 1.0, offset, composite)?,
        Some(NodeMeta {
            name,
            locked: false,
            role: Some(LayerRole::Shape),
        }),
    )?;
    let unit = LayerUnit {
        rep: blend_id,
        prev: dummy_prev,
        nodes: BTreeSet::from([shape_id, blend_id]),
        entry_ports: vec![(blend_id, 0)],
    };
    attach_unit(&mut g, st.output, target, at, &unit)?;
    commit_graph_replace(editor, st, g, vec![blend_id])
}

/// `Step::UpdateShapeLayer`：図形レイヤーの形状・塗り・線を非破壊更新する（0 ドリフト原子補償＋任意アンカー移動差分。M25 段 4・段 6）。
pub(in crate::edit::editor) fn update_shape_layer(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    params_json: Json,
    anchor_delta: Option<IPoint>,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタでは図形レイヤーを編集できません"));
    }
    let g_head = st.session.head().to_graph();
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if parsed.is_effectively_locked(layer_id) {
        return Err(invalid("ロックされた図形レイヤーは編集できません"));
    }
    if layer.kind != LayerKind::Shape {
        return Err(invalid("図形レイヤーではありません"));
    }
    let shape_id = layer
        .shape_node
        .ok_or_else(|| EditorError::Failed("図形ノードが見つかりません".into()))?;
    let shape_node = g_head
        .nodes
        .iter()
        .find(|n| n.id == shape_id)
        .ok_or_else(|| EditorError::Failed("図形ノードが見つかりません".into()))?;

    let mut prev_params: ShapeRenderParams = serde_json::from_value(shape_node.params.clone())
        .map_err(|e| invalid(format!("既存の shape.render 引数を読めません: {e}")))?;
    prev_params.scale_level = 0;
    let mut next_params: ShapeRenderParams = serde_json::from_value(params_json)
        .map_err(|e| invalid(format!("shape.render の引数が正しくありません: {e}")))?;
    next_params.scale_level = 0;

    let prev_b = shape_bounds(&prev_params)
        .map_err(|e| EditorError::from_engine("現在の図形外接矩形を計算できません", e))?;
    let next_b = shape_bounds(&next_params)
        .map_err(|e| EditorError::from_engine("図形の外接矩形を計算できません", e))?;

    let mut updates = vec![
        NodeParamUpdate {
            node: shape_id,
            key: "shape".into(),
            value: serde_json::to_value(&next_params.shape)
                .map_err(|e| EditorError::Failed(format!("shape を直列化できません: {e}")))?,
        },
        NodeParamUpdate {
            node: shape_id,
            key: "fill".into(),
            value: serde_json::to_value(&next_params.fill)
                .map_err(|e| EditorError::Failed(format!("fill を直列化できません: {e}")))?,
        },
        NodeParamUpdate {
            node: shape_id,
            key: "stroke".into(),
            value: serde_json::to_value(&next_params.stroke)
                .map_err(|e| EditorError::Failed(format!("stroke を直列化できません: {e}")))?,
        },
    ];
    let has_nonzero_delta = anchor_delta.is_some_and(|d| d.x != 0 || d.y != 0);
    if layer.has_branch_transform() {
        if has_nonzero_delta {
            return Err(invalid(
                "下流に変形がある図形レイヤーではアンカー移動（anchor_delta）を指定できません",
            ));
        }
    } else {
        let origin_dx = next_b
            .origin_x
            .checked_sub(prev_b.origin_x)
            .ok_or_else(|| invalid("図形原点差分 X があふれます"))?;
        let origin_dy = next_b
            .origin_y
            .checked_sub(prev_b.origin_y)
            .ok_or_else(|| invalid("図形原点差分 Y があふれます"))?;
        let dx = origin_dx
            .checked_add(anchor_delta.map_or(0, |d| d.x))
            .ok_or_else(|| invalid("図形原点差分 X があふれます"))?;
        let dy = origin_dy
            .checked_add(anchor_delta.map_or(0, |d| d.y))
            .ok_or_else(|| invalid("図形原点差分 Y があふれます"))?;
        if dx != 0 || dy != 0 {
            let next_offset = checked_offset_add(layer.offset, dx, dy)?;
            updates.push(NodeParamUpdate {
                node: layer.offset_node,
                key: "offset".into(),
                value: json!({ "x": next_offset.x, "y": next_offset.y }),
            });
        }
    }
    preview_or_commit_edit(
        editor,
        st,
        Edit::SetMultiParams { updates },
        mode,
        "図形レイヤーを更新できません",
    )
}

/// `Step::ConvertShapeToPath`：図形レイヤーの基本図形を等価な 3 次ベジェパスへ 1 Undo 単位で変換する（M25 段 4）。
pub(in crate::edit::editor) fn convert_shape_to_path(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではパス変換できません"));
    }
    let g_head = st.session.head().to_graph();
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if parsed.is_effectively_locked(layer_id) {
        return Err(invalid("ロックされた図形レイヤーはパスへ変換できません"));
    }
    if layer.kind != LayerKind::Shape {
        return Err(invalid("図形レイヤーではありません"));
    }
    let shape_id = layer
        .shape_node
        .ok_or_else(|| EditorError::Failed("図形ノードが見つかりません".into()))?;
    let shape_node = g_head
        .nodes
        .iter()
        .find(|n| n.id == shape_id)
        .ok_or_else(|| EditorError::Failed("図形ノードが見つかりません".into()))?;

    let mut prev_params: ShapeRenderParams = serde_json::from_value(shape_node.params.clone())
        .map_err(|e| invalid(format!("既存の shape.render 引数を読めません: {e}")))?;
    prev_params.scale_level = 0;
    if matches!(prev_params.shape, VectorShapeKind::Path { .. }) {
        return Ok(Vec::new());
    }
    let prev_b = shape_bounds(&prev_params)
        .map_err(|e| EditorError::from_engine("図形の外接矩形を計算できません", e))?;
    let vec_path = shape_to_vector_path(&prev_params.shape);
    let next_shape = VectorShapeKind::Path { path: vec_path };
    let next_params = ShapeRenderParams {
        shape: next_shape.clone(),
        ..prev_params
    };
    let next_b = shape_bounds(&next_params)
        .map_err(|e| EditorError::from_engine("変換後パスの外接矩形を計算できません", e))?;

    let mut updates = vec![NodeParamUpdate {
        node: shape_id,
        key: "shape".into(),
        value: serde_json::to_value(&next_shape)
            .map_err(|e| EditorError::Failed(format!("shape を直列化できません: {e}")))?,
    }];
    if !layer.has_branch_transform() {
        let dx = next_b
            .origin_x
            .checked_sub(prev_b.origin_x)
            .ok_or_else(|| invalid("図形原点差分 X があふれます"))?;
        let dy = next_b
            .origin_y
            .checked_sub(prev_b.origin_y)
            .ok_or_else(|| invalid("図形原点差分 Y があふれます"))?;
        if dx != 0 || dy != 0 {
            let next_offset = checked_offset_add(layer.offset, dx, dy)?;
            updates.push(NodeParamUpdate {
                node: layer.offset_node,
                key: "offset".into(),
                value: json!({ "x": next_offset.x, "y": next_offset.y }),
            });
        }
    }
    preview_or_commit_edit(
        editor,
        st,
        Edit::SetMultiParams { updates },
        HandleMode::Commit(CommitMode::Step),
        "図形をパスへ変換できません",
    )
}

/// レイヤー効果更新時の外側 `layer.blend`（`layer.id`）の新しい `offset` を算出する。
fn outer_offset_for_effects_pad(
    layer: &ParsedLayer,
    new_pad: [u32; 4],
) -> Result<IPoint, EditorError> {
    if layer.clipped_base {
        let x = i64::from(new_pad[0])
            .checked_neg()
            .filter(|&v| coord_ok(v))
            .ok_or_else(|| invalid("効果オフセット X が範囲外です"))?;
        let y = i64::from(new_pad[1])
            .checked_neg()
            .filter(|&v| coord_ok(v))
            .ok_or_else(|| invalid("効果オフセット Y が範囲外です"))?;
        Ok(IPoint { x, y })
    } else {
        let body = layer.body_offset()?;
        checked_offset_sub(body, i64::from(new_pad[0]), i64::from(new_pad[1]))
    }
}

/// `Step::SetLayerEffects`：レイヤー効果（`layer.effects` v1）を追加・更新し `effects_pad` 差分を 1 操作原子補償する（M25 段 4）。
pub(in crate::edit::editor) fn set_layer_effects(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    params_json: Json,
    mode: HandleMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではレイヤー効果を設定できません"));
    }
    let g_head = st.session.head().to_graph();
    let parsed = parse_graph(&g_head, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if parsed.is_effectively_locked(layer_id) {
        return Err(invalid("ロックされたレイヤーには効果を設定できません"));
    }
    if layer.selection_transform
        || matches!(
            layer.kind,
            LayerKind::Adjustment | LayerKind::PassThroughGroup
        )
    {
        return Err(invalid(
            "調整レイヤーや通過グループにはレイヤー効果を設定できません",
        ));
    }

    let mut next_params: LayerEffectsParams = serde_json::from_value(params_json)
        .map_err(|e| invalid(format!("layer.effects の引数が正しくありません: {e}")))?;
    next_params.preview_pad = None;
    next_params.validate().map_err(|issues| {
        EditorError::from_engine(
            "layer.effects の引数が範囲外です",
            EngineError::Invalid(issues),
        )
    })?;

    let new_pad = effects_pad(&next_params);
    let next_outer_offset = outer_offset_for_effects_pad(&layer, new_pad)?;

    if let Some(fx_id) = layer.effects_node {
        let fx_enabled = g_head
            .nodes
            .iter()
            .find(|n| n.id == fx_id)
            .is_some_and(|n| n.enabled);
        if fx_enabled {
            // 有効な既存 layer.effects あり：O(1) SetMultiParams で効果引数＋外側 blend.offset を 1 操作原子更新
            let updates = vec![
                NodeParamUpdate {
                    node: fx_id,
                    key: "stroke".into(),
                    value: serde_json::to_value(&next_params.stroke).map_err(|e| {
                        EditorError::Failed(format!("stroke を直列化できません: {e}"))
                    })?,
                },
                NodeParamUpdate {
                    node: fx_id,
                    key: "dropShadow".into(),
                    value: serde_json::to_value(&next_params.drop_shadow).map_err(|e| {
                        EditorError::Failed(format!("dropShadow を直列化できません: {e}"))
                    })?,
                },
                NodeParamUpdate {
                    node: fx_id,
                    key: "outerGlow".into(),
                    value: serde_json::to_value(&next_params.outer_glow).map_err(|e| {
                        EditorError::Failed(format!("outerGlow を直列化できません: {e}"))
                    })?,
                },
                NodeParamUpdate {
                    node: fx_id,
                    key: "innerGlow".into(),
                    value: serde_json::to_value(&next_params.inner_glow).map_err(|e| {
                        EditorError::Failed(format!("innerGlow を直列化できません: {e}"))
                    })?,
                },
                NodeParamUpdate {
                    node: layer.id,
                    key: "offset".into(),
                    value: json!({ "x": next_outer_offset.x, "y": next_outer_offset.y }),
                },
            ];
            return preview_or_commit_edit(
                editor,
                st,
                Edit::SetMultiParams { updates },
                mode,
                "レイヤー効果を更新できません",
            );
        }

        // 無効化されていた既存 layer.effects を再有効化＋引数更新＋offset 補償を 1 操作で適用
        let params_val = serde_json::to_value(&next_params).map_err(|e| {
            EditorError::Failed(format!("layer.effects の引数を直列化できません: {e}"))
        })?;
        let mut next_g = g_head;
        if let Some(fx) = next_g.nodes.iter_mut().find(|n| n.id == fx_id) {
            fx.enabled = true;
            fx.params = params_val;
        }
        if let Some(outer) = next_g.nodes.iter_mut().find(|n| n.id == layer.id) {
            let bp = parse_blend_params(outer)?;
            outer.v = 2;
            outer.params = blend_params_json(bp.mode, bp.opacity, next_outer_offset, bp.composite)?;
        }
        prune_unreachable(&mut next_g, st.output);
        next_g
            .sort_dfs()
            .map_err(|e| EditorError::from_engine("レイヤー効果の並びを整列できません", e))?;
        return preview_or_commit_with_created(
            editor,
            st,
            Edit::Replace { graph: next_g },
            mode,
            "レイヤー効果を更新できません",
            None,
        );
    }

    // 新規追加：全効果無効なら冗長ノードを入れずに終了（プレビュー中なら解除）
    if !next_params.has_active() {
        return cancel_preview_only(editor, st);
    }
    let params_val = serde_json::to_value(&next_params)
        .map_err(|e| EditorError::Failed(format!("layer.effects の引数を直列化できません: {e}")))?;
    let mut next_g = g_head;
    let old_top = next_g
        .nodes
        .iter()
        .find(|n| n.id == layer.id)
        .and_then(|n| n.inputs.get(1).copied())
        .ok_or_else(|| EditorError::Failed("レイヤーの入力 1 がありません".into()))?;
    let fx_id = push_node(
        &mut next_g,
        "layer.effects",
        1,
        vec![old_top],
        params_val,
        None,
    )?;
    if let Some(outer) = next_g.nodes.iter_mut().find(|n| n.id == layer.id) {
        let bp = parse_blend_params(outer)?;
        outer.v = 2;
        outer.inputs[1] = PortRef::Node { id: fx_id };
        outer.params = blend_params_json(bp.mode, bp.opacity, next_outer_offset, bp.composite)?;
    }
    prune_unreachable(&mut next_g, st.output);
    next_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("レイヤー効果の並びを整列できません", e))?;
    preview_or_commit_with_created(
        editor,
        st,
        Edit::Replace { graph: next_g },
        mode,
        "レイヤー効果を追加できません",
        Some(fx_id),
    )
}

/// `Step::RemoveLayerEffects`：レイヤー効果ノードを撤去し、外側 `layer.blend.offset` を 1 Undo 単位で復元する（M25 段 4）。
pub(in crate::edit::editor) fn remove_layer_effects(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではレイヤー効果を外せません"));
    }
    let mut g = st.session.head().to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if parsed.is_effectively_locked(layer_id) {
        return Err(invalid("ロックされたレイヤーの効果は外せません"));
    }
    let fx_id = layer
        .effects_node
        .ok_or_else(|| invalid("このレイヤーにはレイヤー効果がありません"))?;
    detach_effects_node_from_graph(&mut g, &layer, fx_id)?;
    commit_graph_replace(editor, st, g, Vec::new())
}

fn detach_effects_node_from_graph(
    g: &mut Graph,
    layer: &ParsedLayer,
    fx_id: NodeId,
) -> Result<(), EditorError> {
    let fx_in = g
        .nodes
        .iter()
        .find(|n| n.id == fx_id)
        .and_then(|n| n.inputs.first().copied())
        .ok_or_else(|| EditorError::Failed("レイヤー効果ノードの入力 0 がありません".into()))?;
    let next_outer_offset = outer_offset_for_effects_pad(layer, [0, 0, 0, 0])?;
    let outer = g
        .nodes
        .iter_mut()
        .find(|n| n.id == layer.id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer.id.0)))?;
    let bp = parse_blend_params(outer)?;
    outer.v = 2;
    outer.inputs[1] = fx_in;
    outer.params = blend_params_json(bp.mode, bp.opacity, next_outer_offset, bp.composite)?;
    Ok(())
}

fn map_compensation_err(err: EditorError) -> EngineError {
    match err {
        EditorError::Invalid { message, issues } => {
            if issues.is_empty() {
                EngineError::Invalid(Issues::one(Issue::error(IssueCode::OutOfRange, message)))
            } else {
                EngineError::Invalid(Issues(issues))
            }
        }
        other => EngineError::Internal(other.to_string()),
    }
}

/// 操作タブ等から `layer.effects` ノードに対して直接 `Edit::SetEnabled` / `Edit::RemoveNode` /
/// `Edit::SetParam` / `Edit::SetParams` / `Edit::SetMultiParams` が発行されたとき、
/// 親レイヤー（通常ブランチまたは `ClippedBase`）の `layer.blend.offset` を `effects_pad` 差分だけ
/// 1 操作で原子補償する `Edit` へ書き換える（M25 段 4。docs/editing.md §25.5）。
pub(in crate::edit::editor) fn compensate_effects_edit(
    base: &Snapshot,
    output: OutputId,
    edit: &Edit,
) -> Result<Option<Edit>, EngineError> {
    let is_candidate = matches!(
        edit,
        Edit::SetEnabled { .. }
            | Edit::RemoveNode { .. }
            | Edit::SetParam { .. }
            | Edit::SetParams { .. }
            | Edit::SetMultiParams { .. }
    );
    if !is_candidate {
        return Ok(None);
    }
    let g_base = base.to_graph();
    let Some(parsed) = parse_graph(&g_base, output) else {
        return Ok(None);
    };
    let find_owner = |fx_id: NodeId| -> Option<&ParsedLayer> {
        parsed.layers.iter().find(|l| l.effects_node == Some(fx_id))
    };

    match edit {
        Edit::SetEnabled { node, enabled } => {
            let Some(layer) = find_owner(*node) else {
                return Ok(None);
            };
            let Some(fx_node) = g_base.nodes.iter().find(|n| n.id == *node) else {
                return Ok(None);
            };
            if fx_node.enabled == *enabled {
                return Ok(None);
            }
            let old_pad = layer.effects_pad.unwrap_or([0, 0, 0, 0]);
            let new_pad = if *enabled {
                let mut p: LayerEffectsParams =
                    serde_json::from_value(fx_node.params.clone()).unwrap_or_default();
                p.preview_pad = None;
                effects_pad(&p)
            } else {
                [0, 0, 0, 0]
            };
            if old_pad == new_pad {
                return Ok(None);
            }
            let next_outer_offset =
                outer_offset_for_effects_pad(layer, new_pad).map_err(map_compensation_err)?;
            let mut next_g = g_base;
            if let Some(fx) = next_g.nodes.iter_mut().find(|n| n.id == *node) {
                fx.enabled = *enabled;
            }
            if let Some(outer) = next_g.nodes.iter_mut().find(|n| n.id == layer.id) {
                let bp = parse_blend_params(outer).map_err(map_compensation_err)?;
                outer.v = 2;
                outer.params =
                    blend_params_json(bp.mode, bp.opacity, next_outer_offset, bp.composite)
                        .map_err(map_compensation_err)?;
            }
            Ok(Some(Edit::Replace { graph: next_g }))
        }
        Edit::RemoveNode { node } => {
            let Some(layer) = find_owner(*node) else {
                return Ok(None);
            };
            let mut next_g = g_base;
            detach_effects_node_from_graph(&mut next_g, layer, *node)
                .map_err(map_compensation_err)?;
            prune_unreachable(&mut next_g, output);
            next_g.sort_dfs()?;
            Ok(Some(Edit::Replace { graph: next_g }))
        }
        Edit::SetParam { node, key, value } => {
            let Some(layer) = find_owner(*node) else {
                return Ok(None);
            };
            let Some(fx_node) = g_base.nodes.iter().find(|n| n.id == *node) else {
                return Ok(None);
            };
            if !fx_node.enabled {
                return Ok(None);
            }
            let mut next_json = fx_node.params.clone();
            if let Some(obj) = next_json.as_object_mut() {
                obj.insert(key.clone(), value.clone());
            }
            let Ok(mut next_p) = serde_json::from_value::<LayerEffectsParams>(next_json) else {
                return Ok(None);
            };
            next_p.preview_pad = None;
            if next_p.validate().is_err() {
                return Ok(None);
            }
            let old_pad = layer.effects_pad.unwrap_or([0, 0, 0, 0]);
            let new_pad = effects_pad(&next_p);
            if old_pad == new_pad {
                return Ok(None);
            }
            let next_outer_offset =
                outer_offset_for_effects_pad(layer, new_pad).map_err(map_compensation_err)?;
            Ok(Some(Edit::SetMultiParams {
                updates: vec![
                    NodeParamUpdate {
                        node: *node,
                        key: key.clone(),
                        value: value.clone(),
                    },
                    NodeParamUpdate {
                        node: layer.id,
                        key: "offset".into(),
                        value: json!({ "x": next_outer_offset.x, "y": next_outer_offset.y }),
                    },
                ],
            }))
        }
        Edit::SetParams { node, params } => {
            // `Edit::SetParams` は `node.params` 全体の丸ごと置換（省略キーは既定値リセット、`{}` は全効果解除）のため、
            // 既存 JSON へ部分マージせず `params` 単独から新パディングを計算し `Edit::Replace` で原子置換する。
            let Some(layer) = find_owner(*node) else {
                return Ok(None);
            };
            let Some(fx_node) = g_base.nodes.iter().find(|n| n.id == *node) else {
                return Ok(None);
            };
            if !fx_node.enabled {
                return Ok(None);
            }
            if !params.is_object() {
                return Ok(None);
            }
            let Ok(mut next_p) = serde_json::from_value::<LayerEffectsParams>(params.clone())
            else {
                return Ok(None);
            };
            next_p.preview_pad = None;
            if next_p.validate().is_err() {
                return Ok(None);
            }
            let old_pad = layer.effects_pad.unwrap_or([0, 0, 0, 0]);
            let new_pad = effects_pad(&next_p);
            if old_pad == new_pad {
                return Ok(None);
            }
            let next_outer_offset =
                outer_offset_for_effects_pad(layer, new_pad).map_err(map_compensation_err)?;
            let mut next_g = g_base;
            if let Some(fx) = next_g.nodes.iter_mut().find(|n| n.id == *node) {
                fx.params = params.clone();
            }
            if let Some(outer) = next_g.nodes.iter_mut().find(|n| n.id == layer.id) {
                let bp = parse_blend_params(outer).map_err(map_compensation_err)?;
                outer.v = 2;
                outer.params =
                    blend_params_json(bp.mode, bp.opacity, next_outer_offset, bp.composite)
                        .map_err(map_compensation_err)?;
            }
            Ok(Some(Edit::Replace { graph: next_g }))
        }
        Edit::SetMultiParams { updates } => {
            let mut extra_offsets: Vec<NodeParamUpdate> = Vec::new();
            let mut checked_fx: BTreeSet<NodeId> = BTreeSet::new();
            for upd in updates {
                let Some(layer) = find_owner(upd.node) else {
                    continue;
                };
                if !checked_fx.insert(upd.node) {
                    continue;
                }
                // 呼び出し側が既に親 layer.id の offset を同時更新している場合は二重追加しない
                if updates
                    .iter()
                    .any(|u| u.node == layer.id && u.key == "offset")
                {
                    continue;
                }
                let Some(fx_node) = g_base.nodes.iter().find(|n| n.id == upd.node) else {
                    continue;
                };
                if !fx_node.enabled {
                    continue;
                }
                let mut next_json = fx_node.params.clone();
                if let Some(dst) = next_json.as_object_mut() {
                    for u in updates.iter().filter(|u| u.node == upd.node) {
                        dst.insert(u.key.clone(), u.value.clone());
                    }
                }
                let Ok(mut next_p) = serde_json::from_value::<LayerEffectsParams>(next_json) else {
                    continue;
                };
                next_p.preview_pad = None;
                if next_p.validate().is_err() {
                    continue;
                }
                let old_pad = layer.effects_pad.unwrap_or([0, 0, 0, 0]);
                let new_pad = effects_pad(&next_p);
                if old_pad == new_pad {
                    continue;
                }
                let next_outer_offset =
                    outer_offset_for_effects_pad(layer, new_pad).map_err(map_compensation_err)?;
                extra_offsets.push(NodeParamUpdate {
                    node: layer.id,
                    key: "offset".into(),
                    value: json!({ "x": next_outer_offset.x, "y": next_outer_offset.y }),
                });
            }
            if extra_offsets.is_empty() {
                return Ok(None);
            }
            let mut merged = updates.clone();
            merged.extend(extra_offsets);
            Ok(Some(Edit::SetMultiParams { updates: merged }))
        }
        _ => Ok(None),
    }
}
