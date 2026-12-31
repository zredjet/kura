//! レイヤーチェーン編集の共通グラフ書き換え・検証プリミティブ。

use std::collections::BTreeMap;

use kura_engine::doc::{
    Graph, InputId, LayerRole, MAX_USER_NODE_ID, Node, NodeId, NodeMeta, OutputId, PortRef,
};
use kura_engine::geom::{IPoint, coord_ok};
use kura_engine::imaging::pixels::is_16;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::session::{CommitMode, Edit};
use kura_engine::value::PixelFormat;
use kura_engine::{Dim, EngineError, Shape};
use serde_json::{Value as Json, json};

use super::super::tree::{
    ChainExit, LayerUnit, ParsedTree, extract_unit, parse_graph, prune_unreachable,
};
use super::super::{ChainTarget, LayerKind, MAX_LAYER_DEPTH};
use crate::edit::editor::audio::handles::HandleMode;
use crate::edit::editor::{
    Editor, EditorError, State, commit_doc_checked, ensure_plan, preview_checked,
};

pub(super) fn invalid(msg: impl Into<String>) -> EditorError {
    EditorError::Invalid {
        message: msg.into(),
        issues: Vec::new(),
    }
}

pub(super) fn alloc_node_id(g: &mut Graph) -> Result<NodeId, EditorError> {
    if g.next_id >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let id = NodeId(g.next_id);
    g.next_id += 1;
    Ok(id)
}

pub(super) fn push_node(
    g: &mut Graph,
    op: &str,
    v: u16,
    inputs: Vec<PortRef>,
    params: Json,
    meta: Option<NodeMeta>,
) -> Result<NodeId, EditorError> {
    let id = alloc_node_id(g)?;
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

pub(super) fn blend_params_json(
    mode: LayerBlendMode,
    opacity: f64,
    offset: IPoint,
    composite: LayerComposite,
) -> Result<Json, EditorError> {
    serde_json::to_value(BlendParams {
        mode,
        opacity,
        offset,
        composite,
    })
    .map_err(|e| EditorError::Failed(format!("layer.blend の引数を直列化できません: {e}")))
}

pub(super) fn parse_blend_params(node: &Node) -> Result<BlendParams, EditorError> {
    serde_json::from_value(node.params.clone())
        .map_err(|e| EditorError::Failed(format!("layer.blend の引数を読めません: {e}")))
}

/// 出力 0 が確定寸法の 1 枚画像であることを検証し、`image.blank` 用の `(W, H, rgba8|rgba16)` を返す。
pub(in crate::edit::editor::layers) fn canvas_blank_spec(
    st: &State,
) -> Result<(u32, u32, PixelFormat), EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではレイヤー操作を使えません"));
    }
    let full = st
        .plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    match full {
        Shape::Image {
            w: Dim::Exact(w),
            h: Dim::Exact(h),
            fmt,
        } => {
            let w = u32::try_from(w)
                .map_err(|_| EditorError::TooLarge("キャンバスの幅が大きすぎます".into()))?;
            let h = u32::try_from(h)
                .map_err(|_| EditorError::TooLarge("キャンバスの高さが大きすぎます".into()))?;
            let blank_fmt = if is_16(fmt) {
                PixelFormat::Rgba16
            } else {
                PixelFormat::Rgba8
            };
            Ok((w, h, blank_fmt))
        }
        Shape::Image { .. } => Err(invalid("大きさが未確定の画像にはレイヤーを追加できません")),
        Shape::Frames { .. } | Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => {
            Err(invalid("レイヤー操作は 1 枚の画像にだけ使えます"))
        }
    }
}

pub(super) fn blank_params_json(w: u32, h: u32, fmt: PixelFormat) -> Json {
    let fmt_str = match fmt {
        PixelFormat::Rgba16 => "rgba16",
        _ => "rgba8",
    };
    json!({
        "width": w,
        "height": h,
        "format": fmt_str,
        "color": [0, 0, 0, 0],
    })
}

pub(super) fn rewire_exit(
    g: &mut Graph,
    exit: ChainExit,
    new_port: PortRef,
) -> Result<(), EditorError> {
    match exit {
        ChainExit::Output(out_id) => {
            let out = g
                .outputs
                .iter_mut()
                .find(|o| o.id == out_id)
                .ok_or_else(|| EditorError::Failed(format!("出力 {} がありません", out_id.0)))?;
            out.from = new_port;
            Ok(())
        }
        ChainExit::NodeInput { node, port } => {
            let n =
                g.nodes.iter_mut().find(|n| n.id == node).ok_or_else(|| {
                    EditorError::Failed(format!("ノード {} がありません", node.0))
                })?;
            let slot = n.inputs.get_mut(port).ok_or_else(|| {
                EditorError::Failed(format!("ノード {} の入力 {} がありません", node.0, port))
            })?;
            *slot = new_port;
            Ok(())
        }
    }
}

pub(super) fn rewire_entry_ports(
    g: &mut Graph,
    entry_ports: &[(NodeId, usize)],
    new_prev: PortRef,
) -> Result<(), EditorError> {
    let by_node: BTreeMap<NodeId, Vec<usize>> = {
        let mut map: BTreeMap<NodeId, Vec<usize>> = BTreeMap::new();
        for &(nid, idx) in entry_ports {
            map.entry(nid).or_default().push(idx);
        }
        map
    };
    for n in &mut g.nodes {
        if let Some(ports) = by_node.get(&n.id) {
            for &idx in ports {
                if let Some(slot) = n.inputs.get_mut(idx) {
                    *slot = new_prev;
                }
            }
        }
    }
    Ok(())
}

/// グラフ `g` からレイヤー `layer_id` の単位を切り離す（ノード本体はまだ `g.nodes` に残し、`LayerUnit` を返す）。
pub(super) fn detach_unit(
    g: &mut Graph,
    output: OutputId,
    layer_id: NodeId,
) -> Result<(LayerUnit, ChainTarget, usize), EditorError> {
    let parsed =
        parse_graph(g, output).ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(layer_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", layer_id.0)))?
        .clone();
    let chain = parsed
        .chain(layer.chain)
        .ok_or_else(|| EditorError::Failed("レイヤーの所属チェーンが見つかりません".into()))?
        .clone();
    let unit = extract_unit(g, &parsed, &layer)?;

    // 下流の接続先を layer.prev へつなぎ直す
    if layer.index_in_chain + 1 < chain.items.len() {
        let next_id = chain.items[layer.index_in_chain + 1];
        let next_layer = parsed
            .layer(next_id)
            .ok_or_else(|| EditorError::Failed("次のレイヤーが見つかりません".into()))?;
        let next_unit = extract_unit(g, &parsed, next_layer)?;
        rewire_entry_ports(g, &next_unit.entry_ports, layer.prev)?;
    } else {
        rewire_exit(g, chain.exit_consumer, layer.prev)?;
    }

    // 切り離した単位が元の prev（他レイヤーの内部ノード等）を宙ぶらりん参照し続けないよう中立ポートへ退避する
    rewire_entry_ports(g, &unit.entry_ports, neutral_input_port(g))?;

    Ok((unit, layer.chain, layer.index_in_chain))
}

/// 文書内の有効な入力スロットから仮配線用の中立入力ポートを得る（`InputId(0)` が剪定済みでも安全）。
pub(super) fn neutral_input_port(g: &Graph) -> PortRef {
    PortRef::Input {
        id: g.inputs.first().map_or(InputId(0), |s| s.id),
    }
}

/// 切り離された（または新規作成した）`unit` を `target` のチェーンの `at` 番目（`0..=items.len()`）へ接続する。
pub(super) fn attach_unit(
    g: &mut Graph,
    output: OutputId,
    target: ChainTarget,
    at: Option<usize>,
    unit: &LayerUnit,
) -> Result<(), EditorError> {
    let parsed =
        parse_graph(g, output).ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let chain = parsed
        .chain(target)
        .ok_or_else(|| invalid("指定された挿入先のチェーンが存在しません"))?
        .clone();
    let idx = at.unwrap_or(chain.items.len());
    if idx > chain.items.len() {
        return Err(invalid(format!(
            "挿入位置 {idx} が範囲外です（長さ {}）",
            chain.items.len()
        )));
    }
    let dest_prev = if idx == 0 {
        chain.entry
    } else {
        PortRef::Node {
            id: chain.items[idx - 1],
        }
    };
    let unit_port = PortRef::Node { id: unit.rep };

    // 1. 挿入単位の入口ポートを dest_prev へ接続
    rewire_entry_ports(g, &unit.entry_ports, dest_prev)?;

    // 2. 挿入位置の直後の要素（またはチェーンの出口）を unit_port へ接続
    if idx < chain.items.len() {
        let next_id = chain.items[idx];
        let next_layer = parsed
            .layer(next_id)
            .ok_or_else(|| EditorError::Failed("挿入先の次レイヤーが見つかりません".into()))?;
        let next_unit = extract_unit(g, &parsed, next_layer)?;
        rewire_entry_ports(g, &next_unit.entry_ports, unit_port)?;
    } else {
        rewire_exit(g, chain.exit_consumer, unit_port)?;
    }

    Ok(())
}

/// クリッピング基底になれる種類（画素・画像・分離グループ）のレイヤー `base_id` を、
/// 疎なキャンバス下地 `B0 = image.blank` ＋配置合流 `L0_place` を挟んだ `ClippedBase` へ昇格させる。
/// 既に `ClippedBase` なら何もしない。
pub(super) fn ensure_clipped_base(
    g: &mut Graph,
    output: OutputId,
    base_id: NodeId,
    blank_spec: (u32, u32, PixelFormat),
) -> Result<(), EditorError> {
    let parsed =
        parse_graph(g, output).ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let base = parsed
        .layer(base_id)
        .ok_or_else(|| EditorError::NotFound(format!("基底レイヤー {}", base_id.0)))?
        .clone();
    if base.clipped_base {
        return Ok(());
    }
    if base.clipped {
        return Err(invalid(
            "すでに別のレイヤーへクリップされているレイヤーを基底にはできません",
        ));
    }
    let orig_role = match base.kind {
        LayerKind::Pixel => LayerRole::Pixel,
        LayerKind::Image => LayerRole::Image,
        LayerKind::IsolatedGroup => LayerRole::IsolatedGroup,
        LayerKind::Text => LayerRole::Text,
        LayerKind::Shape => LayerRole::Shape,
        LayerKind::Adjustment | LayerKind::PassThroughGroup => {
            return Err(invalid(
                "クリッピングの基底にできるのは画素・画像・文字・図形・分離グループレイヤーだけです",
            ));
        }
    };
    let (w, h, fmt) = blank_spec;
    let base_node_idx = g
        .nodes
        .iter()
        .position(|n| n.id == base_id)
        .ok_or_else(|| EditorError::NotFound(format!("ノード {}", base_id.0)))?;
    let bp = parse_blend_params(&g.nodes[base_node_idx])?;
    let body_offset = base.body_offset()?;
    let (inner_branch, fx_node_id, outer_offset) =
        if let Some(fx_id) = base.effects_node {
            let fx =
                g.nodes.iter().find(|n| n.id == fx_id).ok_or_else(|| {
                    EditorError::Failed("レイヤー効果ノードが見つかりません".into())
                })?;
            let inner = *fx.inputs.first().ok_or_else(|| {
                EditorError::Failed("レイヤー効果ノードの入力 0 がありません".into())
            })?;
            let pad = base.effects_pad.unwrap_or([0, 0, 0, 0]);
            (
                inner,
                Some(fx_id),
                IPoint {
                    x: -i64::from(pad[0]),
                    y: -i64::from(pad[1]),
                },
            )
        } else {
            let l0_branch = *g.nodes[base_node_idx]
                .inputs
                .get(1)
                .ok_or_else(|| EditorError::Failed("基底レイヤーの入力 1 がありません".into()))?;
            (l0_branch, None, IPoint { x: 0, y: 0 })
        };

    let b0 = push_node(
        g,
        "image.blank",
        1,
        Vec::new(),
        blank_params_json(w, h, fmt),
        None,
    )?;
    let l0_place = push_node(
        g,
        "layer.blend",
        2,
        vec![PortRef::Node { id: b0 }, inner_branch],
        blend_params_json(
            LayerBlendMode::Normal,
            1.0,
            body_offset,
            LayerComposite::Over,
        )?,
        Some(NodeMeta {
            name: None,
            locked: false,
            role: Some(orig_role),
        }),
    )?;

    // 既存の layer.effects があれば外側 layer.blend 直前へ維持し、入力 0 を L0_place へ繋ぐ（0 ドリフト）
    if let Some(fx_id) = fx_node_id
        && let Some(fx) = g.nodes.iter_mut().find(|n| n.id == fx_id)
    {
        fx.inputs[0] = PortRef::Node { id: l0_place };
    }

    // 元の基底ノード ID を保ったまま ClippedBase へ変換（name / locked / mode / opacity / mask / enabled を維持）
    let outer = g
        .nodes
        .iter_mut()
        .find(|n| n.id == base_id)
        .ok_or_else(|| EditorError::NotFound(format!("ノード {}", base_id.0)))?;
    outer.v = 2;
    outer.inputs[1] = if let Some(fx_id) = fx_node_id {
        PortRef::Node { id: fx_id }
    } else {
        PortRef::Node { id: l0_place }
    };
    outer.params = blend_params_json(bp.mode, bp.opacity, outer_offset, LayerComposite::Over)?;
    let mut meta = outer.meta.clone().unwrap_or_default();
    meta.role = Some(LayerRole::ClippedBase);
    outer.meta =
        NodeMeta::normalize(Some(meta), base_id).map_err(|issue| EditorError::Invalid {
            message: issue.message.clone(),
            issues: vec![issue],
        })?;
    Ok(())
}

/// `Clip(base_id)` の子レイヤーが空になっていれば、中間 `B0` / `L0_place` を撤去して単独レイヤー形へ戻す。
pub(super) fn collapse_clipped_base_if_empty(
    g: &mut Graph,
    output: OutputId,
    base_id: NodeId,
) -> Result<(), EditorError> {
    let parsed =
        parse_graph(g, output).ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let Some(base) = parsed.layer(base_id).cloned() else {
        return Ok(());
    };
    if !base.clipped_base {
        return Ok(());
    }
    let empty = parsed
        .chain(ChainTarget::Clip(base_id))
        .is_none_or(|c| c.items.is_empty());
    if !empty {
        return Ok(());
    }
    let Some(l0_place_id) = base.clip_place else {
        return Ok(());
    };
    let (l0_branch, l0_offset, l0_role) = {
        let lp = g
            .nodes
            .iter()
            .find(|n| n.id == l0_place_id)
            .ok_or_else(|| EditorError::Failed("配置合流ノードが見つかりません".into()))?;
        let bp = parse_blend_params(lp)?;
        let branch = *lp
            .inputs
            .get(1)
            .ok_or_else(|| EditorError::Failed("配置合流ノードの入力 1 がありません".into()))?;
        let role = lp
            .meta
            .as_ref()
            .and_then(|m| m.role)
            .unwrap_or(match base.kind {
                LayerKind::Pixel => LayerRole::Pixel,
                LayerKind::IsolatedGroup => LayerRole::IsolatedGroup,
                LayerKind::Text => LayerRole::Text,
                LayerKind::Shape => LayerRole::Shape,
                _ => LayerRole::Image,
            });
        (branch, bp.offset, role)
    };
    let (next_top, next_offset) = if let Some(fx_id) = base.effects_node {
        if let Some(fx) = g.nodes.iter_mut().find(|n| n.id == fx_id) {
            fx.inputs[0] = l0_branch;
        }
        let pad = base.effects_pad.unwrap_or([0, 0, 0, 0]);
        let compensated = checked_offset_sub(l0_offset, i64::from(pad[0]), i64::from(pad[1]))?;
        (PortRef::Node { id: fx_id }, compensated)
    } else {
        (l0_branch, l0_offset)
    };
    let outer = g
        .nodes
        .iter_mut()
        .find(|n| n.id == base_id)
        .ok_or_else(|| EditorError::NotFound(format!("ノード {}", base_id.0)))?;
    let outer_bp = parse_blend_params(outer)?;
    outer.v = 2;
    outer.inputs[1] = next_top;
    outer.params = blend_params_json(
        outer_bp.mode,
        outer_bp.opacity,
        next_offset,
        LayerComposite::Over,
    )?;
    let mut meta = outer.meta.clone().unwrap_or_default();
    meta.role = Some(l0_role);
    outer.meta =
        NodeMeta::normalize(Some(meta), base_id).map_err(|issue| EditorError::Invalid {
            message: issue.message.clone(),
            issues: vec![issue],
        })?;
    Ok(())
}

/// 既存 M19/M21 の単独線形調整・効果ノード `node_id` を `layer.blend` v2 ダイヤモンドへ 1 操作昇格する。
pub(super) fn promote_standalone_to_blend(
    g: &mut Graph,
    output: OutputId,
    node_id: NodeId,
    mode: LayerBlendMode,
    opacity: f64,
    composite: LayerComposite,
) -> Result<NodeId, EditorError> {
    let parsed =
        parse_graph(g, output).ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    let layer = parsed
        .layer(node_id)
        .ok_or_else(|| EditorError::NotFound(format!("レイヤー {}", node_id.0)))?
        .clone();
    if !layer.standalone {
        return Ok(node_id);
    }
    let op_name = layer.op_name.as_deref().unwrap_or("");
    if !(op_name.starts_with("adjust.") || op_name.starts_with("filter.")) {
        return Err(invalid(format!(
            "操作 {op_name} はレイヤー合成へ変換できません"
        )));
    }
    let chain = parsed
        .chain(layer.chain)
        .ok_or_else(|| EditorError::Failed("チェーンが見つかりません".into()))?
        .clone();
    let old_meta = g
        .nodes
        .iter_mut()
        .find(|n| n.id == node_id)
        .and_then(|n| n.meta.take());
    let mut new_meta = old_meta.unwrap_or_default();
    new_meta.role = Some(LayerRole::Adjustment);

    let blend_id = push_node(
        g,
        "layer.blend",
        2,
        vec![layer.prev, PortRef::Node { id: node_id }],
        blend_params_json(mode, opacity, IPoint { x: 0, y: 0 }, composite)?,
        Some(new_meta),
    )?;

    // 下流の接続先を node_id から blend_id へ張り替え
    let new_port = PortRef::Node { id: blend_id };
    if layer.index_in_chain + 1 < chain.items.len() {
        let next_id = chain.items[layer.index_in_chain + 1];
        let next_layer = parsed
            .layer(next_id)
            .ok_or_else(|| EditorError::Failed("次のレイヤーが見つかりません".into()))?;
        let next_unit = extract_unit(g, &parsed, next_layer)?;
        rewire_entry_ports(g, &next_unit.entry_ports, new_port)?;
    } else {
        rewire_exit(g, chain.exit_consumer, new_port)?;
    }
    Ok(blend_id)
}

pub(super) fn set_blend_composite(
    g: &mut Graph,
    node_id: NodeId,
    composite: LayerComposite,
) -> Result<(), EditorError> {
    let n = g
        .nodes
        .iter_mut()
        .find(|n| n.id == node_id)
        .ok_or_else(|| EditorError::NotFound(format!("ノード {}", node_id.0)))?;
    if n.op != "layer.blend" {
        return Err(invalid("合流ノードではないため合成方式を変更できません"));
    }
    let bp = parse_blend_params(n)?;
    n.v = 2;
    n.params = blend_params_json(bp.mode, bp.opacity, bp.offset, composite)?;
    Ok(())
}

/// 書き換えた `Graph` を未到達剪定＋DFS 整列し、`Edit::Replace` 1 Undo 単位で確定する。
pub(in crate::edit::editor::layers) fn commit_graph_replace(
    editor: &Editor,
    st: &mut State,
    mut g: Graph,
    created: Vec<NodeId>,
) -> Result<Vec<NodeId>, EditorError> {
    prune_unreachable(&mut g, st.output);
    g.sort_dfs()
        .map_err(|e| EditorError::from_engine("レイヤー文書の並びを整列できません", e))?;
    editor
        .runtime
        .preview(|e| commit_doc_checked(e, st, Edit::Replace { graph: g }, CommitMode::Step))
        .map_err(|e| EditorError::from_engine("レイヤー編集を適用できません", e))?;
    Ok(created)
}

pub(super) fn preview_or_commit_edit(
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

pub(super) fn check_target_depth(
    parsed: &ParsedTree,
    target: ChainTarget,
    added_height: usize,
) -> Result<(), EditorError> {
    let base_depth = parsed
        .child_depth_of(target)
        .ok_or_else(|| invalid("指定された挿入先が見つかりません"))?;
    if base_depth.saturating_add(added_height) >= usize::from(MAX_LAYER_DEPTH) {
        return Err(invalid(format!(
            "レイヤーの入れ子が上限（{MAX_LAYER_DEPTH} 段）を超えます"
        )));
    }
    Ok(())
}

pub(super) fn validate_target_for_insert(
    g: &mut Graph,
    output: OutputId,
    target: ChainTarget,
    blank_spec: (u32, u32, PixelFormat),
    added_height: usize,
) -> Result<LayerComposite, EditorError> {
    let parsed =
        parse_graph(g, output).ok_or_else(|| invalid("この文書のレイヤー構造を解析できません"))?;
    check_target_depth(&parsed, target, added_height)?;
    match target {
        ChainTarget::Root => Ok(LayerComposite::Over),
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
                return Err(invalid("ロックされたグループ内には追加できません"));
            }
            Ok(LayerComposite::Over)
        }
        ChainTarget::Clip(bid) => {
            let _base = parsed
                .layer(bid)
                .ok_or_else(|| EditorError::NotFound(format!("基底レイヤー {}", bid.0)))?;
            if parsed.is_effectively_locked(bid) {
                return Err(invalid("ロックされたレイヤーへクリップできません"));
            }
            ensure_clipped_base(g, output, bid, blank_spec)?;
            Ok(LayerComposite::Atop)
        }
    }
}

pub(super) fn cancel_preview_only(
    editor: &Editor,
    st: &mut State,
) -> Result<Vec<NodeId>, EditorError> {
    st.paint_stream = None;
    if st.session.cancel_preview().is_some() {
        editor
            .runtime
            .preview(|e| ensure_plan(e, st))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?;
    }
    Ok(Vec::new())
}

pub(super) fn preview_or_commit_with_created(
    editor: &Editor,
    st: &mut State,
    edit: Edit,
    mode: HandleMode,
    what: &str,
    explicit_created: Option<NodeId>,
) -> Result<Vec<NodeId>, EditorError> {
    editor
        .runtime
        .preview(|e| match mode {
            HandleMode::Preview => preview_checked(e, st, edit).map(|()| Vec::new()),
            HandleMode::Commit(m) => commit_doc_checked(e, st, edit, m).map(|c| {
                if let Some(id) = c.created {
                    vec![id]
                } else if !c.noop {
                    explicit_created.into_iter().collect()
                } else {
                    Vec::new()
                }
            }),
        })
        .map_err(|e| EditorError::from_engine(what, e))
}

pub(super) fn head_plan_for(
    editor: &Editor,
    st: &State,
    head: &kura_engine::session::Snapshot,
) -> Result<(kura_engine::Plan, BTreeMap<InputId, Shape>), EditorError> {
    let head_shapes = st.shapes_for(head);
    let head_plan = if st.plan_rev == st.session.head_rev() {
        st.plan.clone()
    } else {
        editor
            .runtime
            .preview(|e| e.compile_snapshot(head, &head_shapes, Some(&st.plan)))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?
    };
    Ok((head_plan, head_shapes))
}

pub(super) fn node_consumer_count(g: &Graph, id: NodeId) -> usize {
    let target = PortRef::Node { id };
    let node_refs = g
        .nodes
        .iter()
        .map(|n| n.inputs.iter().filter(|&&p| p == target).count())
        .sum::<usize>();
    let out_refs = g.outputs.iter().filter(|o| o.from == target).count();
    node_refs + out_refs
}

pub(super) fn checked_offset_sub(a: IPoint, dx: i64, dy: i64) -> Result<IPoint, EditorError> {
    let x =
        a.x.checked_sub(dx)
            .ok_or_else(|| invalid("基準オフセット X があふれます"))?;
    let y =
        a.y.checked_sub(dy)
            .ok_or_else(|| invalid("基準オフセット Y があふれます"))?;
    Ok(IPoint { x, y })
}

pub(super) fn checked_offset_add(a: IPoint, dx: i64, dy: i64) -> Result<IPoint, EditorError> {
    let x =
        a.x.checked_add(dx)
            .filter(|&v| coord_ok(v))
            .ok_or_else(|| invalid("オフセット X が範囲外です（±2^31 以内）"))?;
    let y =
        a.y.checked_add(dy)
            .filter(|&v| coord_ok(v))
            .ok_or_else(|| invalid("オフセット Y が範囲外です（±2^31 以内）"))?;
    Ok(IPoint { x, y })
}
