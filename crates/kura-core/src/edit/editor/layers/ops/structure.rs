//! レイヤーの追加・削除・複製・移動・グループ化・解除・クリッピング編集。

use std::collections::{BTreeMap, BTreeSet};

use kura_engine::doc::{
    DecodeOptions, InputId, InputRole as DocRole, InputSlot, LayerRole, MAX_NODE_META_NAME_CHARS,
    Node, NodeId, NodeMeta, PortRef, WorkingColorSpace,
};
use kura_engine::geom::{IPoint, coord_ok};
use kura_engine::imaging::pixels::is_16;
use kura_engine::ops::layer::blend::{LayerBlendMode, LayerComposite};
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::PixelFormat;
use kura_engine::{Digest, EngineError, Shape, Value};
use serde_json::Value as Json;

use super::super::tree::{
    LayerUnit, extract_unit, mask_port_reads_prev_pixels, parse_graph, prune_unreachable,
    resolve_port_image_dims_and_fmt,
};
use super::super::{ChainTarget, LayerKind, LayerMode};
use super::graph::{
    alloc_node_id, attach_unit, blank_params_json, blend_params_json, canvas_blank_spec,
    check_target_depth, collapse_clipped_base_if_empty, commit_graph_replace, detach_unit,
    ensure_clipped_base, head_plan_for, invalid, neutral_input_port, parse_blend_params,
    promote_standalone_to_blend, push_node, rewire_entry_ports, set_blend_composite,
    validate_target_for_insert,
};
use super::transform::{
    apply_offset_delta_to_group_children, ensure_downstream_identity_for_insert,
};
use crate::edit::editor::selection;
use crate::edit::editor::{
    Editor, EditorEnv, EditorError, LoadedFixed, State, commit_checked, commit_doc_checked,
    register_fixed_external, source,
};
use crate::edit::{anchors, versions};
use crate::import::format_id;
use crate::library::{hex, ledger};

// ===== 1. 追加系 =====

/// `Step::AddPixelLayer`：空の画素レイヤー（疎 `image.blank` 0 B）を 1 操作で追加する。
pub(in crate::edit::editor) fn add_pixel_layer(
    editor: &Editor,
    st: &mut State,
    target: ChainTarget,
    at: Option<usize>,
    name: Option<String>,
) -> Result<Vec<NodeId>, EditorError> {
    let blank_spec = canvas_blank_spec(st)?;
    let (w, h, fmt) = blank_spec;
    let mut g = st.session.head().to_graph();
    let composite = validate_target_for_insert(&mut g, st.output, target, blank_spec, 0)?;

    let blank_id = push_node(
        &mut g,
        "image.blank",
        1,
        Vec::new(),
        blank_params_json(w, h, fmt),
        None,
    )?;
    let dummy_prev = neutral_input_port(&g);
    let blend_id = push_node(
        &mut g,
        "layer.blend",
        2,
        vec![dummy_prev, PortRef::Node { id: blank_id }],
        blend_params_json(
            LayerBlendMode::Normal,
            1.0,
            IPoint { x: 0, y: 0 },
            composite,
        )?,
        Some(NodeMeta {
            name,
            locked: false,
            role: Some(LayerRole::Pixel),
        }),
    )?;
    let unit = LayerUnit {
        rep: blend_id,
        prev: dummy_prev,
        nodes: BTreeSet::from([blank_id, blend_id]),
        entry_ports: vec![(blend_id, 0)],
    };
    attach_unit(&mut g, st.output, target, at, &unit)?;
    commit_graph_replace(editor, st, g, vec![blend_id])
}

/// `Step::AddImageLayer`：ライブラリのアイテム `item_id` を固定の素材として読み込み、画像レイヤーを 1 Undo 単位で追加する。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor) fn add_image_layer(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    item_id: i64,
    target: ChainTarget,
    at: Option<usize>,
    offset: IPoint,
    name: Option<String>,
) -> Result<Vec<NodeId>, EditorError> {
    if !coord_ok(offset.x) || !coord_ok(offset.y) {
        return Err(invalid("オフセット座標が範囲外です"));
    }
    let blank_spec = canvas_blank_spec(st)?;
    let db = env.library.db();
    let head = db
        .read(|c| versions::head(c, item_id))?
        .ok_or_else(|| EditorError::NotFound(format!("アイテム {item_id}")))?;
    if head.trashed {
        return Err(EditorError::Conflict(
            "ゴミ箱のアイテムは画像レイヤーとして追加できません".into(),
        ));
    }
    let default_title: Option<String> = db.read(|c| {
        use rusqlite::OptionalExtension;
        let mut stmt = c.prepare_cached("SELECT title FROM items WHERE id = ?1")?;
        Ok(stmt.query_row([item_id], |r| r.get(0)).optional()?)
    })?;
    let layer_name = name.or(default_title).map(|s| clamp_meta_name(&s));
    add_image_layer_by_hash(
        env, editor, st, head.hash, target, at, offset, layer_name, blank_spec,
    )
}

/// 固定素材ハッシュ `hash` から画像レイヤーを 1 Undo 単位で追加する共通本体。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor::layers) fn add_image_layer_by_hash(
    env: &EditorEnv<'_>,
    editor: &Editor,
    st: &mut State,
    hash: [u8; 32],
    target: ChainTarget,
    at: Option<usize>,
    offset: IPoint,
    name: Option<String>,
    blank_spec: (u32, u32, PixelFormat),
) -> Result<Vec<NodeId>, EditorError> {
    let db = env.library.db();
    let layout = env.library.layout();
    let (blob_id, ext, _) = db
        .read(|c| ledger::blob_of(c, &hash))?
        .ok_or_else(|| EditorError::NotFound(format!("固定の素材（{}）", hex(&hash))))?;
    let format =
        format_id(&ext).ok_or_else(|| invalid(format!("固定の素材の形式（{ext}）を読めません")))?;
    let decode = DecodeOptions::default();
    let options_digest = anchors::options_digest(&decode)?;
    let key = (Digest(hash), options_digest);

    let inserted_into_pool = if !st.fixed_pool.contains_key(&key) {
        let anchor = db
            .read(|c| anchors::find(c, &hash, &options_digest))?
            .map(|a| {
                let path = layout.content_path(&a.hash, &a.ext);
                (a, path)
            });
        let limits = editor.runtime.preview(|e| e.limits().clone());
        let original_path = layout.content_path(&hash, &ext);
        let read = source::read(&source::SourceCx {
            runtime: &editor.runtime,
            codecs: &editor.codecs,
            original: &original_path,
            source: Digest(hash),
            format,
            opts: &decode,
            anchor,
            limits: &limits,
            mon: editor.cancel.as_ref(),
            shape: None,
            check_whole: false,
        })?;
        if !matches!(read.value, Value::Image(_)) {
            return Err(invalid(
                "画像レイヤーとして追加できるのは 1 枚の画像だけです",
            ));
        }
        let shape = read.value.shape();
        let input = FingerprintedInput::decoded(read.value, Digest(hash), &read.decoded);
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
        true
    } else {
        false
    };

    let res = (|| -> Result<Vec<NodeId>, EditorError> {
        let mut g = st.session.head().to_graph();
        let composite = validate_target_for_insert(&mut g, st.output, target, blank_spec, 0)?;

        // 作業色空間自動引き上げ（M20 §20.6 と一致）
        if !st.explicit_color_space
            && g.working_color_space == Some(WorkingColorSpace::Srgb)
            && let Some(loaded) = st.fixed_pool.get(&key)
            && kura_engine::imaging::color::default_working_color_space(std::iter::once(
                &loaded.input.value,
            )) == WorkingColorSpace::DisplayP3
        {
            g.working_color_space = Some(WorkingColorSpace::DisplayP3);
        }

        // 既存 Fixed スロットがあれば再利用、なければ新規割り当て
        let role = DocRole::Fixed { hash: Digest(hash) };
        let input_id = if let Some(slot) = g
            .inputs
            .iter()
            .find(|s| s.role == role && s.decode == decode)
        {
            slot.id
        } else {
            let next_id = g
                .inputs
                .iter()
                .map(|s| s.id.0)
                .max()
                .map_or(Some(0), |m| m.checked_add(1))
                .ok_or_else(|| {
                    EditorError::TooLarge("入力スロットの ID を使い切りました".into())
                })?;
            let id = InputId(next_id);
            g.inputs.push(InputSlot { id, role, decode });
            id
        };

        let dummy_prev = neutral_input_port(&g);
        let blend_id = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![dummy_prev, PortRef::Input { id: input_id }],
            blend_params_json(LayerBlendMode::Normal, 1.0, offset, composite)?,
            Some(NodeMeta {
                name,
                locked: false,
                role: Some(LayerRole::Image),
            }),
        )?;
        let unit = LayerUnit {
            rep: blend_id,
            prev: dummy_prev,
            nodes: BTreeSet::from([blend_id]),
            entry_ports: vec![(blend_id, 0)],
        };
        attach_unit(&mut g, st.output, target, at, &unit)?;
        commit_graph_replace(editor, st, g, vec![blend_id])
    })();

    if res.is_err()
        && inserted_into_pool
        && let Some(removed) = st.fixed_pool.remove(&key)
    {
        st.cache.unregister_external(&removed.input.value);
        let _ = st.lease.settle(&mut st.cache);
    }
    res
}

/// `Step::AddAdjustmentLayer`：調整・効果レイヤー（任意で現在の画面選択範囲をマスクとして添付）を 1 操作で追加する。
#[allow(clippy::too_many_arguments)]
pub(in crate::edit::editor) fn add_adjustment_layer(
    editor: &Editor,
    st: &mut State,
    op: String,
    v: u16,
    params: Json,
    target: ChainTarget,
    at: Option<usize>,
    name: Option<String>,
    attach_selection: bool,
) -> Result<Vec<NodeId>, EditorError> {
    let blank_spec = canvas_blank_spec(st)?;
    let full = (u64::from(blank_spec.0), u64::from(blank_spec.1));
    let base_shape = st
        .plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    editor
        .runtime
        .preview(|e| selection::check_masked_adjust_op(e, &op, v, &params, base_shape))?;

    let active_sel = if attach_selection {
        st.selection.effective_expr().cloned()
    } else {
        None
    };
    if let Some(expr) = &active_sel {
        expr.check_limits()?;
    }

    let head = st.session.head().clone();
    let mut g = head.to_graph();
    if active_sel.is_some() {
        let head_shapes = st.shapes_for(&head);
        let head_plan = if st.plan_rev == st.session.head_rev() {
            st.plan.clone()
        } else {
            editor
                .runtime
                .preview(|e| e.compile_snapshot(&head, &head_shapes, Some(&st.plan)))
                .map_err(|e| {
                    EditorError::from_engine("計画を作れません", EngineError::Invalid(e))
                })?
        };
        ensure_downstream_identity_for_insert(
            &head_plan,
            &g,
            st.output,
            target,
            at,
            "この文書へ選択範囲付きの調整レイヤーを追加できません",
            "後ろに大きさや向きを変える操作や移動・拡大縮小付きグループがあるため、選択範囲を添付した調整レイヤーを追加できません",
        )?;
    }
    let composite = validate_target_for_insert(&mut g, st.output, target, blank_spec, 0)?;

    let dummy_prev = neutral_input_port(&g);
    let op_id = push_node(&mut g, &op, v, vec![dummy_prev], params, None)?;
    let mut entry_ports = vec![(op_id, 0)];
    let mut unit_nodes = BTreeSet::from([op_id]);

    let mut blend_inputs = vec![dummy_prev, PortRef::Node { id: op_id }];
    if let Some(expr) = &active_sel {
        let (mask_id, mask_nodes, mask_entries) =
            selection::expand_expr_into_graph(expr, &mut g, dummy_prev, false)?;
        blend_inputs.push(PortRef::Node { id: mask_id });
        unit_nodes.extend(mask_nodes);
        entry_ports.extend(mask_entries);
    }
    let blend_id = push_node(
        &mut g,
        "layer.blend",
        2,
        blend_inputs,
        blend_params_json(
            LayerBlendMode::Normal,
            1.0,
            IPoint { x: 0, y: 0 },
            composite,
        )?,
        Some(NodeMeta {
            name,
            locked: false,
            role: Some(LayerRole::Adjustment),
        }),
    )?;
    unit_nodes.insert(blend_id);
    entry_ports.push((blend_id, 0));

    let unit = LayerUnit {
        rep: blend_id,
        prev: dummy_prev,
        nodes: unit_nodes,
        entry_ports,
    };
    attach_unit(&mut g, st.output, target, at, &unit)?;
    prune_unreachable(&mut g, st.output);
    g.sort_dfs()
        .map_err(|e| EditorError::from_engine("レイヤー文書の並びを整列できません", e))?;

    if let Some(expr) = active_sel {
        let before_rev = st.session.head_rev();
        let committed = editor
            .runtime
            .preview(|e| commit_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
            .map_err(|e| EditorError::from_engine("調整レイヤーを追加できません", e))?;
        selection::finish_selection_apply(editor, st, before_rev, committed, expr, full);
        Ok(vec![blend_id])
    } else {
        editor
            .runtime
            .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
            .map_err(|e| EditorError::from_engine("調整レイヤーを追加できません", e))?;
        Ok(vec![blend_id])
    }
}

/// `Step::AddGroupLayer`：空の分離グループまたは通過グループを 1 操作で追加する。
pub(in crate::edit::editor) fn add_group_layer(
    editor: &Editor,
    st: &mut State,
    target: ChainTarget,
    at: Option<usize>,
    pass_through: bool,
    name: Option<String>,
) -> Result<Vec<NodeId>, EditorError> {
    if pass_through && matches!(target, ChainTarget::Clip(_)) {
        return Err(invalid(
            "通過グループはクリッピングの子レイヤーにはできません",
        ));
    }
    let blank_spec = canvas_blank_spec(st)?;
    let (w, h, fmt) = blank_spec;
    let mut g = st.session.head().to_graph();
    let composite = validate_target_for_insert(&mut g, st.output, target, blank_spec, 0)?;

    let dummy_prev = neutral_input_port(&g);
    let (group_id, unit) = if pass_through {
        let gid = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![dummy_prev, dummy_prev],
            blend_params_json(
                LayerBlendMode::Normal,
                1.0,
                IPoint { x: 0, y: 0 },
                LayerComposite::Mix,
            )?,
            Some(NodeMeta {
                name,
                locked: false,
                role: Some(LayerRole::PassThroughGroup),
            }),
        )?;
        (
            gid,
            LayerUnit {
                rep: gid,
                prev: dummy_prev,
                nodes: BTreeSet::from([gid]),
                entry_ports: vec![(gid, 0), (gid, 1)],
            },
        )
    } else {
        let g0 = push_node(
            &mut g,
            "image.blank",
            1,
            Vec::new(),
            blank_params_json(w, h, fmt),
            None,
        )?;
        let gid = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![dummy_prev, PortRef::Node { id: g0 }],
            blend_params_json(
                LayerBlendMode::Normal,
                1.0,
                IPoint { x: 0, y: 0 },
                composite,
            )?,
            Some(NodeMeta {
                name,
                locked: false,
                role: Some(LayerRole::IsolatedGroup),
            }),
        )?;
        (
            gid,
            LayerUnit {
                rep: gid,
                prev: dummy_prev,
                nodes: BTreeSet::from([g0, gid]),
                entry_ports: vec![(gid, 0)],
            },
        )
    };
    attach_unit(&mut g, st.output, target, at, &unit)?;
    commit_graph_replace(editor, st, g, vec![group_id])
}

// ===== 2. 削除・複製・移動・グループ化・クリッピング =====

/// `Step::RemoveLayer`：指定レイヤー（グループなら子孫ごと、基底ならクリップ子ごと）を 1 Undo 単位で削除する。
pub(in crate::edit::editor) fn remove_layer(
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
    if parsed.subtree_has_locked(layer_id) {
        return Err(invalid(
            "ロックされたレイヤー（または配下にロックされたレイヤーを含むグループ）は削除できません",
        ));
    }
    let parent_clip_base = match layer.chain {
        ChainTarget::Clip(base_id) => Some(base_id),
        _ => None,
    };

    let (unit, _, _) = detach_unit(&mut g, st.output, layer_id)?;
    g.nodes.retain(|n| !unit.nodes.contains(&n.id));
    if let Some(base_id) = parent_clip_base {
        collapse_clipped_base_if_empty(&mut g, st.output, base_id)?;
    }
    commit_graph_replace(editor, st, g, Vec::new())
}

/// `Step::DuplicateLayer`：指定レイヤーを直上へ 1 操作複製する（`InputRole::Fixed` は 0 B 共有）。
pub(in crate::edit::editor) fn duplicate_layer(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
) -> Result<Vec<NodeId>, EditorError> {
    let mut g = st.session.head().to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    let unit = extract_unit(&g, &parsed, &layer)?;

    // 単位内ノードを元の順序のまま新しい ID へ複製
    let mut remap: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let orig_nodes: Vec<Node> = g
        .nodes
        .iter()
        .filter(|n| unit.nodes.contains(&n.id))
        .cloned()
        .collect();
    for orig in &orig_nodes {
        let new_id = alloc_node_id(&mut g)?;
        remap.insert(orig.id, new_id);
    }

    let mut dup_nodes = BTreeSet::new();
    let mut dup_entries = Vec::new();
    for mut node in orig_nodes {
        let old_id = node.id;
        let new_id = remap[&old_id];
        node.id = new_id;
        for (k, inp) in node.inputs.iter_mut().enumerate() {
            if let PortRef::Node { id } = *inp
                && let Some(&mapped) = remap.get(&id)
            {
                *inp = PortRef::Node { id: mapped };
            }
            if unit.entry_ports.contains(&(old_id, k)) {
                dup_entries.push((new_id, k));
            }
        }
        if old_id == layer_id {
            let mut meta = node.meta.clone().unwrap_or_default();
            meta.locked = false;
            if let Some(ref existing_name) = meta.name {
                meta.name = Some(append_copy_suffix(existing_name));
            }
            node.meta =
                NodeMeta::normalize(Some(meta), new_id).map_err(|issue| EditorError::Invalid {
                    message: issue.message.clone(),
                    issues: vec![issue],
                })?;
        }
        dup_nodes.insert(new_id);
        g.nodes.push(node);
    }

    let dup_rep = remap[&layer_id];
    let dup_unit = LayerUnit {
        rep: dup_rep,
        prev: layer.prev,
        nodes: dup_nodes,
        entry_ports: dup_entries,
    };
    attach_unit(
        &mut g,
        st.output,
        layer.chain,
        Some(layer.index_in_chain + 1),
        &dup_unit,
    )?;
    commit_graph_replace(editor, st, g, vec![dup_rep])
}

fn clamp_meta_name(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NODE_META_NAME_CHARS)
        .collect();
    cleaned
}

fn append_copy_suffix(name: &str) -> String {
    const SUFFIX: &str = " のコピー";
    let max_prefix = MAX_NODE_META_NAME_CHARS.saturating_sub(SUFFIX.chars().count());
    let prefix: String = name.chars().take(max_prefix).collect();
    let candidate = format!("{prefix}{SUFFIX}");
    if candidate.len() <= kura_engine::doc::MAX_NODE_META_NAME_BYTES {
        candidate
    } else {
        clamp_meta_name(name)
    }
}

fn default_layer_base_name(kind: LayerKind) -> &'static str {
    match kind {
        LayerKind::Pixel => "画素レイヤー",
        LayerKind::Image => "画像レイヤー",
        LayerKind::Text => "文字レイヤー",
        LayerKind::Shape => "図形レイヤー",
        LayerKind::Adjustment => "調整レイヤー",
        LayerKind::IsolatedGroup | LayerKind::PassThroughGroup => "グループ",
    }
}

fn append_effects_group_suffix(base: &str) -> String {
    const SUFFIX: &str = "（効果）";
    let cleaned = clamp_meta_name(base);
    let max_prefix = MAX_NODE_META_NAME_CHARS.saturating_sub(SUFFIX.chars().count());
    let mut prefix: String = cleaned.chars().take(max_prefix).collect();
    while !prefix.is_empty()
        && prefix.len() + SUFFIX.len() > kura_engine::doc::MAX_NODE_META_NAME_BYTES
    {
        prefix.pop();
    }
    let candidate = format!("{prefix}{SUFFIX}");
    if candidate.len() <= kura_engine::doc::MAX_NODE_META_NAME_BYTES {
        candidate
    } else {
        cleaned
    }
}

/// `Step::WrapMaskedLayerForEffects`：マスク付きレイヤーを 1 Undo 単位で分離グループへ包み、
/// 合成モード・不透明度・可視状態および既存の排他 `layer.effects`（`effects_pad` 補償込み）を外殻へ移す（M27-2）。
/// 下流チェーンの一時短縮再解析を避け、`layer.prev` 寸法から透明下地 `g0` を作ってその場で `gid` へ差し替える。
pub(in crate::edit::editor) fn wrap_masked_layer_for_effects(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではレイヤー操作を使えません"));
    }
    let head = st.session.head().clone();
    let (head_plan, head_shapes) = head_plan_for(editor, st, &head)?;
    let out_shape = head_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    if !matches!(out_shape, Shape::Image { .. }) {
        return Err(invalid("レイヤー操作は 1 枚の画像にだけ使えます"));
    }
    let head_inputs = st.fingerprinted_inputs_for(&head);
    let limits = editor.runtime.preview(|e| e.limits().clone());

    let mut g = head.to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();

    if parsed.is_effectively_locked(layer_id) {
        return Err(invalid("ロックされたレイヤーは分離グループで包めません"));
    }
    if layer.selection_transform {
        return Err(invalid("選択部分の変形は分離グループで包めません"));
    }
    if layer.kind == LayerKind::Adjustment {
        return Err(invalid(
            "調整レイヤーは切り抜きシルエット効果の対象にできません",
        ));
    }
    if matches!(
        layer.kind,
        LayerKind::IsolatedGroup | LayerKind::PassThroughGroup
    ) {
        return Err(invalid(
            "グループレイヤーはすでにグループ単位で効果を扱えます",
        ));
    }
    if layer.standalone {
        return Err(invalid(
            "単独操作ノードは切り抜きシルエット効果の対象にできません",
        ));
    }
    if layer.clipped {
        return Err(invalid(
            "クリッピング中のレイヤーは分離グループで包めません（先にクリッピングを解除してください）",
        ));
    }
    if layer.clipped_base {
        return Err(invalid(
            "クリッピングの基底レイヤーは分離グループで包めません（先にクリップ子を解除してください）",
        ));
    }
    if layer.mask_port.is_none() {
        return Err(invalid(
            "マスクのないレイヤーには通常の効果をそのまま使えます",
        ));
    }
    if mask_port_reads_prev_pixels(&g, layer.prev, layer.mask_port) {
        return Err(invalid(
            "下地の画素を参照するマスク（自動選択・色域選択）は分離グループで包めません",
        ));
    }
    if let ChainTarget::Group(parent_id) = layer.chain
        && let Some(parent) = parsed.layer(parent_id)
        && parent.kind == LayerKind::IsolatedGroup
        && parsed
            .chain(ChainTarget::Group(parent_id))
            .is_some_and(|ch| ch.items.len() == 1)
    {
        return Err(invalid("すでに分離グループで包まれています"));
    }

    check_target_depth(&parsed, layer.chain, parsed.subtree_height(layer_id) + 1)?;

    let (prev_w, prev_h, prev_fmt) = resolve_port_image_dims_and_fmt(
        &g,
        &head_plan,
        &head_shapes,
        &head_inputs,
        &limits,
        layer.prev,
    )
    .ok_or_else(|| invalid("下地の大きさを確定できないため分離グループで包めません"))?;
    let w = u32::try_from(prev_w)
        .map_err(|_| EditorError::TooLarge("下地の幅が大きすぎます".into()))?;
    let h = u32::try_from(prev_h)
        .map_err(|_| EditorError::TooLarge("下地の高さが大きすぎます".into()))?;
    let fmt = if is_16(prev_fmt) {
        PixelFormat::Rgba16
    } else {
        PixelFormat::Rgba8
    };

    let outer_mode = match layer.mode {
        LayerMode::Blend(m) => m,
        LayerMode::PassThrough => {
            return Err(invalid(
                "通過モードのレイヤーは切り抜きシルエット効果の対象にできません",
            ));
        }
    };
    let inner_body_offset = layer.body_offset()?;
    if !coord_ok(inner_body_offset.x) || !coord_ok(inner_body_offset.y) {
        return Err(invalid("オフセット座標が範囲外です"));
    }

    let fx_info = if let Some(fx_id) = layer.effects_node {
        let fx_in0 = g
            .nodes
            .iter()
            .find(|n| n.id == fx_id)
            .and_then(|n| n.inputs.first().copied())
            .ok_or_else(|| EditorError::Failed("レイヤー効果ノードの入力 0 がありません".into()))?;
        let pad = layer.effects_pad.unwrap_or([0, 0, 0, 0]);
        let ox = i64::from(pad[0])
            .checked_neg()
            .filter(|&v| coord_ok(v))
            .ok_or_else(|| invalid("効果オフセット X が範囲外です"))?;
        let oy = i64::from(pad[1])
            .checked_neg()
            .filter(|&v| coord_ok(v))
            .ok_or_else(|| invalid("効果オフセット Y が範囲外です"))?;
        Some((fx_id, fx_in0, IPoint { x: ox, y: oy }))
    } else {
        None
    };

    let base_name = layer
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_layer_base_name(layer.kind));
    let group_name = append_effects_group_suffix(base_name);

    // 1. 内部ノードの共有参照を検証し、`layer.prev` と全外部接続先（ノード・出力）を事前捕捉
    let inner_unit = extract_unit(&g, &parsed, &layer)?;
    let orig_prev = layer.prev;
    let target_port = PortRef::Node { id: layer_id };
    let node_consumers: Vec<(NodeId, usize)> = g
        .nodes
        .iter()
        .filter(|n| !inner_unit.nodes.contains(&n.id))
        .flat_map(|n| {
            n.inputs
                .iter()
                .enumerate()
                .filter(|&(_, &p)| p == target_port)
                .map(move |(port_idx, _)| (n.id, port_idx))
        })
        .collect();
    let output_consumers: Vec<kura_engine::doc::OutputId> = g
        .outputs
        .iter()
        .filter(|o| o.from == target_port)
        .map(|o| o.id)
        .collect();
    if node_consumers.is_empty() && output_consumers.is_empty() {
        return Err(EditorError::Failed(
            "対象レイヤーの下流接続先がありません".into(),
        ));
    }

    // 2. 外殻分離グループ用の透明下地 `g0`（`layer.prev` 実寸・ビット深度一致）を作り内側入口を接続
    let g0 = push_node(
        &mut g,
        "image.blank",
        1,
        Vec::new(),
        blank_params_json(w, h, fmt),
        None,
    )?;
    rewire_entry_ports(&mut g, &inner_unit.entry_ports, PortRef::Node { id: g0 })?;

    // 3. 既存 `layer.effects` があれば内側レイヤーから外殻分離グループへ移設し、offset を 0 ドリフト補償
    let (group_top, group_offset) = if let Some((fx_id, fx_in0, outer_offset)) = fx_info {
        let inner = g
            .nodes
            .iter_mut()
            .find(|n| n.id == layer_id)
            .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?;
        inner.v = 2;
        inner.enabled = true;
        inner.inputs[1] = fx_in0;
        inner.params = blend_params_json(
            LayerBlendMode::Normal,
            1.0,
            inner_body_offset,
            LayerComposite::Over,
        )?;
        let fx = g
            .nodes
            .iter_mut()
            .find(|n| n.id == fx_id)
            .ok_or_else(|| EditorError::Failed("レイヤー効果ノードが見つかりません".into()))?;
        fx.inputs[0] = PortRef::Node { id: layer_id };
        (PortRef::Node { id: fx_id }, outer_offset)
    } else {
        let inner = g
            .nodes
            .iter_mut()
            .find(|n| n.id == layer_id)
            .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?;
        inner.v = 2;
        inner.enabled = true;
        inner.params = blend_params_json(
            LayerBlendMode::Normal,
            1.0,
            inner_body_offset,
            LayerComposite::Over,
        )?;
        (PortRef::Node { id: layer_id }, IPoint { x: 0, y: 0 })
    };

    // 4. 外側 `IsolatedGroup` を作成し、その場で `orig_prev` → `gid` → 全下流接続先へ差し替える
    let gid = push_node(
        &mut g,
        "layer.blend",
        2,
        vec![orig_prev, group_top],
        blend_params_json(
            outer_mode,
            layer.opacity,
            group_offset,
            LayerComposite::Over,
        )?,
        Some(NodeMeta {
            name: Some(group_name),
            locked: false,
            role: Some(LayerRole::IsolatedGroup),
        }),
    )?;
    if !layer.visible
        && let Some(gn) = g.nodes.iter_mut().find(|n| n.id == gid)
    {
        gn.enabled = false;
    }

    let group_port = PortRef::Node { id: gid };
    for (cid, port_idx) in node_consumers {
        if let Some(n) = g.nodes.iter_mut().find(|n| n.id == cid)
            && let Some(slot) = n.inputs.get_mut(port_idx)
        {
            *slot = group_port;
        }
    }
    for oid in output_consumers {
        if let Some(o) = g.outputs.iter_mut().find(|o| o.id == oid) {
            o.from = group_port;
        }
    }

    commit_graph_replace(editor, st, g, vec![gid])
}

/// `Step::MoveLayer`：同一チェーン内の並べ替えおよび階層跨ぎ移動（循環・深さ 64 超・不正クリッピングは拒否）。
/// `at` は対象レイヤーを切り離した後の挿入先チェーンにおける 0 始まり添字（`0..=dest_len`）。
pub(in crate::edit::editor) fn move_layer(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    target: ChainTarget,
    at: usize,
) -> Result<Vec<NodeId>, EditorError> {
    let mut g = st.session.head().to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if layer.locked {
        return Err(invalid("ロックされたレイヤーは移動できません"));
    }

    // 循環移動を禁止（自身または子孫の中へ移動不可）
    if let ChainTarget::Group(dest_id) | ChainTarget::Clip(dest_id) = target
        && parsed.is_ancestor_or_self(layer_id, dest_id)
    {
        return Err(invalid(
            "レイヤーを自分自身または子孫の中へ移動することはできません",
        ));
    }

    // 深さ上限（64 段）チェック
    let sub_h = parsed.subtree_height(layer_id);
    check_target_depth(&parsed, target, sub_h)?;

    // 同一位置なら noop
    if target == layer.chain && at == layer.index_in_chain {
        return Ok(Vec::new());
    }

    // 移動先のロック・クリッピング適合性チェック
    match target {
        ChainTarget::Root => {}
        ChainTarget::Group(gid) => {
            let group = parsed
                .layer(gid)
                .ok_or_else(|| EditorError::NotFound(format!("グループ {}", gid.0)))?;
            if !matches!(
                group.kind,
                LayerKind::IsolatedGroup | LayerKind::PassThroughGroup
            ) {
                return Err(invalid(format!(
                    "ノード {} はグループではありません",
                    gid.0
                )));
            }
            if parsed.is_effectively_locked(gid) {
                return Err(invalid("ロックされたグループへは移動できません"));
            }
        }
        ChainTarget::Clip(bid) => {
            if layer.selection_transform {
                return Err(invalid("選択部分の変形はクリップ子レイヤーにできません"));
            }
            if layer.kind == LayerKind::PassThroughGroup {
                return Err(invalid("通過グループはクリップ子レイヤーにできません"));
            }
            if layer.clipped_base {
                return Err(invalid(
                    "すでにクリップ子を持つ基底レイヤーを別のレイヤーへクリップできません",
                ));
            }
            let base = parsed
                .layer(bid)
                .ok_or_else(|| EditorError::NotFound(format!("基底レイヤー {}", bid.0)))?;
            if parsed.is_effectively_locked(bid) {
                return Err(invalid("ロックされたレイヤーへクリップできません"));
            }
            if !base.clipped_base
                && !matches!(
                    base.kind,
                    LayerKind::Pixel
                        | LayerKind::Image
                        | LayerKind::IsolatedGroup
                        | LayerKind::Text
                        | LayerKind::Shape
                )
            {
                return Err(invalid(
                    "クリッピングの基底にできるのは画素・画像・文字・図形・分離グループレイヤーだけです",
                ));
            }
        }
    }

    // 移動前に単独線形調整を Clip へ入れるならダイヤモンドへ昇格
    let effective_id = if matches!(target, ChainTarget::Clip(_)) && layer.standalone {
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

    let old_clip_base = match layer.chain {
        ChainTarget::Clip(bid) => Some(bid),
        _ => None,
    };

    // 1. 切り離し
    let (unit, _, _) = detach_unit(&mut g, st.output, effective_id)?;

    // 2. 移動元がクリッピングチェーンで空になったなら ClippedBase を単独形へ戻す
    if let Some(old_bid) = old_clip_base
        && target != ChainTarget::Clip(old_bid)
    {
        collapse_clipped_base_if_empty(&mut g, st.output, old_bid)?;
    }

    // 3. 移動先がクリッピングチェーンなら基底を ClippedBase へ昇格し、移動対象の composite を更新
    if let ChainTarget::Clip(new_bid) = target {
        let blank_spec = canvas_blank_spec(st)?;
        ensure_clipped_base(&mut g, st.output, new_bid, blank_spec)?;
        set_blend_composite(&mut g, effective_id, LayerComposite::Atop)?;
    } else if layer.clipped {
        set_blend_composite(&mut g, effective_id, LayerComposite::Over)?;
    }

    // 4. 移動先へ接続
    attach_unit(&mut g, st.output, target, Some(at), &unit)?;
    let created = if effective_id != layer_id {
        vec![effective_id]
    } else {
        Vec::new()
    };
    commit_graph_replace(editor, st, g, created)
}

/// `Step::GroupLayers`（`⌘G`）：同一チェーン上の 1 つ以上のレイヤーを 1 つの分離／通過グループへ 1 Undo 単位でまとめる。
pub(in crate::edit::editor) fn group_layers(
    editor: &Editor,
    st: &mut State,
    layer_ids: Vec<NodeId>,
    pass_through: bool,
    name: Option<String>,
) -> Result<Vec<NodeId>, EditorError> {
    if layer_ids.is_empty() {
        return Err(invalid("グループ化するレイヤーを選んでください"));
    }
    let blank_spec = canvas_blank_spec(st)?;
    let (w, h, fmt) = blank_spec;
    let mut g = st.session.head().to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;

    // 重複排除・存在確認・ロック確認・同一チェーン確認
    let unique: BTreeSet<NodeId> = layer_ids.iter().copied().collect();
    let mut target_chain: Option<ChainTarget> = None;
    let mut max_sub_h = 0usize;
    let mut ordered: Vec<(usize, NodeId)> = Vec::with_capacity(unique.len());
    for &id in &unique {
        let l = parsed
            .layer(id)
            .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", id.0)))?;
        if l.locked {
            return Err(invalid("ロックされたレイヤーはグループ化できません"));
        }
        if let Some(c) = target_chain {
            if c != l.chain {
                return Err(invalid(
                    "異なる階層のレイヤーを一度にグループ化することはできません",
                ));
            }
        } else {
            target_chain = Some(l.chain);
        }
        max_sub_h = max_sub_h.max(parsed.subtree_height(id));
        ordered.push((l.index_in_chain, id));
    }
    ordered.sort_by_key(|&(idx, _)| idx);

    let chain_target = target_chain.ok_or_else(|| invalid("グループ化するレイヤーがありません"))?;
    if pass_through && matches!(chain_target, ChainTarget::Clip(_)) {
        return Err(invalid(
            "クリッピングチェーンの中のレイヤーは通過グループにできません（分離グループにしてください）",
        ));
    }
    check_target_depth(&parsed, chain_target, max_sub_h + 1)?;

    // 最前面に選んだレイヤーの後ろ（切り離し後の位置）にグループを置く
    let top_orig_idx = ordered.last().map_or(0, |&(i, _)| i);
    let insert_idx = top_orig_idx + 1 - ordered.len();

    // 背面→前面の順で全選択レイヤーを切り離す（順番を保ったまま退避）
    let mut detached: Vec<LayerUnit> = Vec::with_capacity(ordered.len());
    for &(_, id) in &ordered {
        let (unit, _, _) = detach_unit(&mut g, st.output, id)?;
        if matches!(chain_target, ChainTarget::Clip(_)) {
            // 分離グループ内では通常 over 合成に戻す
            set_blend_composite(&mut g, id, LayerComposite::Over)?;
        }
        detached.push(unit);
    }

    // 新規グループを作成し、親チェーンの insert_idx へ挿入
    let group_composite = if matches!(chain_target, ChainTarget::Clip(_)) {
        LayerComposite::Atop
    } else if pass_through {
        LayerComposite::Mix
    } else {
        LayerComposite::Over
    };
    let dummy_prev = neutral_input_port(&g);
    let (group_id, group_unit) = if pass_through {
        let gid = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![dummy_prev, dummy_prev],
            blend_params_json(
                LayerBlendMode::Normal,
                1.0,
                IPoint { x: 0, y: 0 },
                LayerComposite::Mix,
            )?,
            Some(NodeMeta {
                name,
                locked: false,
                role: Some(LayerRole::PassThroughGroup),
            }),
        )?;
        (
            gid,
            LayerUnit {
                rep: gid,
                prev: dummy_prev,
                nodes: BTreeSet::from([gid]),
                entry_ports: vec![(gid, 0), (gid, 1)],
            },
        )
    } else {
        let g0 = push_node(
            &mut g,
            "image.blank",
            1,
            Vec::new(),
            blank_params_json(w, h, fmt),
            None,
        )?;
        let gid = push_node(
            &mut g,
            "layer.blend",
            2,
            vec![dummy_prev, PortRef::Node { id: g0 }],
            blend_params_json(
                LayerBlendMode::Normal,
                1.0,
                IPoint { x: 0, y: 0 },
                group_composite,
            )?,
            Some(NodeMeta {
                name,
                locked: false,
                role: Some(LayerRole::IsolatedGroup),
            }),
        )?;
        (
            gid,
            LayerUnit {
                rep: gid,
                prev: dummy_prev,
                nodes: BTreeSet::from([g0, gid]),
                entry_ports: vec![(gid, 0)],
            },
        )
    };
    attach_unit(
        &mut g,
        st.output,
        chain_target,
        Some(insert_idx),
        &group_unit,
    )?;

    // 退避した子レイヤーを背面→前面の順で新グループ内へ接続
    for unit in &detached {
        attach_unit(&mut g, st.output, ChainTarget::Group(group_id), None, unit)?;
    }
    commit_graph_replace(editor, st, g, vec![group_id])
}

/// `Step::UngroupLayer`（`⇧⌘G`）：グループを解除し、子レイヤーを親のチェーンへ展開する（1 Undo 単位）。
pub(in crate::edit::editor) fn ungroup_layer(
    editor: &Editor,
    st: &mut State,
    group_id: NodeId,
) -> Result<Vec<NodeId>, EditorError> {
    let mut g = st.session.head().to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let group = parsed
        .layer(group_id)
        .ok_or_else(|| EditorError::NotFound(format!("グループ {}", group_id.0)))?
        .clone();
    if !matches!(
        group.kind,
        LayerKind::IsolatedGroup | LayerKind::PassThroughGroup
    ) {
        return Err(invalid("グループではないレイヤーはグループ解除できません"));
    }
    if group.locked {
        return Err(invalid("ロックされたグループは解除できません"));
    }
    if group.clipped_base {
        return Err(invalid(
            "クリップされた子レイヤーが付いたグループは先にクリッピングを解除してください",
        ));
    }
    if group.kind == LayerKind::IsolatedGroup && group.has_branch_transform() {
        return Err(invalid(
            "変形や拡大縮小が付いた分離グループはグループ解除できません",
        ));
    }
    if group.kind == LayerKind::IsolatedGroup && group.effects_node.is_some() {
        return Err(invalid(
            "レイヤー効果が付いた分離グループはグループ解除できません",
        ));
    }

    let child_ids: Vec<NodeId> = parsed
        .chain(ChainTarget::Group(group_id))
        .map(|c| c.items.clone())
        .unwrap_or_default();

    // 親がクリッピングチェーンのとき、通過グループの子が含まれていたら拒否
    if matches!(group.chain, ChainTarget::Clip(_)) {
        for &cid in &child_ids {
            if let Some(cl) = parsed.layer(cid)
                && (cl.kind == LayerKind::PassThroughGroup || cl.clipped_base)
            {
                return Err(invalid(
                    "クリッピングチェーンの中へ通過グループやクリッピング基底を展開できません",
                ));
            }
        }
    }

    // 分離グループに非ゼロ offset がある場合、展開前に配下レイヤーへ offset を引き継ぐ
    if group.kind == LayerKind::IsolatedGroup && group.offset != (IPoint { x: 0, y: 0 }) {
        apply_offset_delta_to_group_children(&mut g, st.output, group_id, group.offset)?;
    }

    // 単一子分離グループで、その子が既定合成（Normal / 1.0 / visible = true）なら、
    // グループの合成モード・不透明度・可視状態を子へ復元する（Wrap → 効果削除 → Ungroup の無損失往復）。
    let restore_group_attrs = if group.kind == LayerKind::IsolatedGroup && child_ids.len() == 1 {
        parsed.layer(child_ids[0]).and_then(|child| {
            if !child.standalone
                && !child.selection_transform
                && !child.locked
                && child.mode == LayerMode::Blend(LayerBlendMode::Normal)
                && (child.opacity - 1.0).abs() < 1e-12
                && child.visible
                && let LayerMode::Blend(g_mode) = group.mode
                && (g_mode != LayerBlendMode::Normal
                    || (group.opacity - 1.0).abs() >= 1e-12
                    || !group.visible)
            {
                Some((g_mode, group.opacity, group.visible))
            } else {
                None
            }
        })
    } else {
        None
    };

    // 親がクリッピングチェーンのとき、直接子に単独ノードの調整・効果レイヤーが含まれていれば
    // `layer.blend(composite = "atop")` 包みへ昇格してから展開する
    let mut effective_child_ids = Vec::with_capacity(child_ids.len());
    for &cid in &child_ids {
        if matches!(group.chain, ChainTarget::Clip(_)) {
            let p_now = parse_graph(&g, st.output)
                .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
            if p_now.layer(cid).is_some_and(|l| l.standalone) {
                let promoted = promote_standalone_to_blend(
                    &mut g,
                    st.output,
                    cid,
                    LayerBlendMode::Normal,
                    1.0,
                    LayerComposite::Atop,
                )?;
                effective_child_ids.push(promoted);
                continue;
            }
        }
        effective_child_ids.push(cid);
    }

    // 全子レイヤーを背面→前面でグループ内から切り離す
    let mut detached_children = Vec::with_capacity(effective_child_ids.len());
    for &cid in &effective_child_ids {
        let (u, _, _) = detach_unit(&mut g, st.output, cid)?;
        if matches!(group.chain, ChainTarget::Clip(_)) {
            set_blend_composite(&mut g, cid, LayerComposite::Atop)?;
        }
        detached_children.push(u);
    }

    // 空になったグループ自身を親チェーンから切り離して削除
    let (group_unit, parent_chain, insert_base) = detach_unit(&mut g, st.output, group_id)?;
    g.nodes.retain(|n| !group_unit.nodes.contains(&n.id));

    // 子レイヤーを親チェーンの元のグループ位置へ背面→前面で接続
    for (i, u) in detached_children.iter().enumerate() {
        attach_unit(&mut g, st.output, parent_chain, Some(insert_base + i), u)?;
    }
    if let ChainTarget::Clip(base_id) = parent_chain
        && detached_children.is_empty()
    {
        collapse_clipped_base_if_empty(&mut g, st.output, base_id)?;
    }

    if let Some((g_mode, g_opacity, g_visible)) = restore_group_attrs
        && let Some(&sole_id) = effective_child_ids.first()
        && let Some(child_node) = g.nodes.iter_mut().find(|n| n.id == sole_id)
        && child_node.op == "layer.blend"
    {
        let bp = parse_blend_params(child_node)?;
        if bp.composite != LayerComposite::Mix {
            child_node.v = 2;
            child_node.params = blend_params_json(g_mode, g_opacity, bp.offset, bp.composite)?;
            child_node.enabled = g_visible;
        }
    }

    commit_graph_replace(editor, st, g, effective_child_ids)
}

/// `Step::SetLayerClipped`（`⌥⌘G`）：直下のレイヤーへのクリッピングを 1 Undo 単位で ON/OFF する。
pub(in crate::edit::editor) fn set_layer_clipped(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    clipped: bool,
) -> Result<Vec<NodeId>, EditorError> {
    let g = st.session.head().to_graph();
    let parsed = parse_graph(&g, st.output)
        .ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    if layer.locked {
        return Err(invalid(
            "ロックされたレイヤーのクリッピングは変更できません",
        ));
    }

    if clipped {
        if layer.clipped {
            return Ok(Vec::new());
        }
        if layer.selection_transform {
            return Err(invalid("選択部分の変形はクリッピングできません"));
        }
        if layer.kind == LayerKind::PassThroughGroup {
            return Err(invalid("通過グループはクリッピングできません"));
        }
        if layer.clipped_base {
            return Err(invalid(
                "すでにクリップ子を持つ基底レイヤーをさらにクリップできません",
            ));
        }
        let chain = parsed
            .chain(layer.chain)
            .ok_or_else(|| EditorError::Failed("チェーンが見つかりません".into()))?;
        if layer.index_in_chain == 0 {
            return Err(invalid("下にクリッピング先のレイヤーがありません"));
        }
        let below_id = chain.items[layer.index_in_chain - 1];
        let clip_len = parsed
            .chain(ChainTarget::Clip(below_id))
            .map_or(0, |c| c.items.len());
        return move_layer(editor, st, layer_id, ChainTarget::Clip(below_id), clip_len);
    }

    // クリッピング解除
    if !layer.clipped {
        return Ok(Vec::new());
    }
    let ChainTarget::Clip(base_id) = layer.chain else {
        return Err(invalid("クリッピング先の基底レイヤーが見つかりません"));
    };
    let base = parsed
        .layer(base_id)
        .ok_or_else(|| EditorError::Failed("基底レイヤーが見つかりません".into()))?
        .clone();
    // 基底の直上へ戻す（基底のチェーンでは基底の直後 = base.index_in_chain + 1）
    move_layer(editor, st, layer_id, base.chain, base.index_in_chain + 1)
}
