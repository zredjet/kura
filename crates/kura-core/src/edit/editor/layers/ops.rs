//! レイヤーの 1 Undo 手編集操作・画素描画ルーティング・軸平行拡大縮小・通過グループ一括移動
//! （M22 段 2。docs/editing.md §22.3）。

use std::collections::{BTreeMap, BTreeSet};

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole as DocRole, InputSlot, LayerRole,
    MAX_NODE_META_NAME_CHARS, MAX_USER_NODE_ID, Node, NodeId, NodeMeta, OutputId, PortRef,
    WorkingColorSpace,
};
use kura_engine::error::{Issue, IssueCode, Issues};
use kura_engine::geom::{FixedRect, IPoint, Length, coord_ok, fixed_coord_ok};
use kura_engine::imaging::pixels::{is_16, with_alpha};
use kura_engine::imaging::resample::smooth_format;
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas, WarpFilter};
use kura_engine::mapping::SpaceMap;
use kura_engine::ops::image::liquify::{LiquifyEdge, LiquifyStroke};
use kura_engine::ops::image::perspective::{PerspectiveMode, PerspectiveParams};
use kura_engine::ops::image::resize::{ResizeFilter, ResizeParams};
use kura_engine::ops::image::rotate::RotateCanvas;
use kura_engine::ops::image::transform::TransformParams;
use kura_engine::ops::image::warp::WarpParams;
use kura_engine::ops::layer::blend::{BlendParams, LayerBlendMode, LayerComposite};
use kura_engine::ops::layer::effects::{LayerEffectsParams, effects_pad};
use kura_engine::ops::mask::paint::{MaskActionList, MaskPaintAction, MaskPaintParams};
use kura_engine::ops::mask::shape::{ShapeKind, ShapeParams};
use kura_engine::ops::mask::wand::WandParams;
use kura_engine::ops::shape::render::{
    ShapeKind as VectorShapeKind, ShapeRenderParams, shape_bounds, shape_to_vector_path,
};
use kura_engine::ops::text::render::{TextRenderParams, text_layout_metrics};
use kura_engine::paint::{FixedPointList, PaintAction, PointList};
use kura_engine::render::cache::FingerprintedInput;
use kura_engine::session::{
    CommitMode, Edit, NodeParamUpdate, Snapshot, SubgraphNode, SubgraphSplice,
};
use kura_engine::value::{FontData, PixelFormat};
use kura_engine::{Digest, Dim, EngineError, Shape, Value};
use serde_json::{Value as Json, json};

use super::tree::{
    ChainExit, LayerUnit, ParsedLayer, ParsedTree, collect_node_fonts, extract_unit, parse_graph,
    prune_unreachable, resolve_port_image_dims_and_fmt,
};
use super::{
    ChainTarget, LayerInterpolation, LayerKind, LayerMaskInit, LayerMode, LayerResizeSpec,
    MAX_LAYER_DEPTH, PaintTarget,
};
use crate::edit::editor::audio::handles::HandleMode;
use crate::edit::editor::selection;
use crate::edit::editor::{
    ActivePaintStream, Editor, EditorEnv, EditorError, LoadedFixed, State, StreamKind,
    commit_checked, commit_doc_checked, ensure_plan, paint_edit, preview_checked,
    preview_continue_checked, register_fixed_external, source,
};
use crate::edit::{anchors, versions};
use crate::import::format_id;
use crate::library::{hex, ledger};

fn invalid(msg: impl Into<String>) -> EditorError {
    EditorError::Invalid {
        message: msg.into(),
        issues: Vec::new(),
    }
}

fn alloc_node_id(g: &mut Graph) -> Result<NodeId, EditorError> {
    if g.next_id >= MAX_USER_NODE_ID {
        return Err(EditorError::TooLarge("ノードの ID を使い切りました".into()));
    }
    let id = NodeId(g.next_id);
    g.next_id += 1;
    Ok(id)
}

fn push_node(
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

fn blend_params_json(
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

fn parse_blend_params(node: &Node) -> Result<BlendParams, EditorError> {
    serde_json::from_value(node.params.clone())
        .map_err(|e| EditorError::Failed(format!("layer.blend の引数を読めません: {e}")))
}

/// 出力 0 が確定寸法の 1 枚画像であることを検証し、`image.blank` 用の `(W, H, rgba8|rgba16)` を返す。
pub(super) fn canvas_blank_spec(st: &State) -> Result<(u32, u32, PixelFormat), EditorError> {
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
        Shape::Frames { .. } | Shape::Audio { .. } | Shape::Font { .. } => {
            Err(invalid("レイヤー操作は 1 枚の画像にだけ使えます"))
        }
    }
}

fn blank_params_json(w: u32, h: u32, fmt: PixelFormat) -> Json {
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

fn rewire_exit(g: &mut Graph, exit: ChainExit, new_port: PortRef) -> Result<(), EditorError> {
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

fn rewire_entry_ports(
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
fn detach_unit(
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
        .ok_or_else(|| EditorError::Failed("レイヤーの所属鎖が見つかりません".into()))?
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
fn neutral_input_port(g: &Graph) -> PortRef {
    PortRef::Input {
        id: g.inputs.first().map_or(InputId(0), |s| s.id),
    }
}

/// 切り離された（または新規作成した）`unit` を `target` の鎖の `at` 番目（`0..=items.len()`）へ接続する。
fn attach_unit(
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
        .ok_or_else(|| invalid("指定された挿入先の鎖が存在しません"))?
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

    // 2. 挿入位置の直後の要素（または鎖の出口）を unit_port へ接続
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
fn ensure_clipped_base(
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
fn collapse_clipped_base_if_empty(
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

/// 既存 M19/M21 の単独線形調整・効果ノード `node_id` を `layer.blend` v2 ダイヤモンドへ 1 手昇格する。
fn promote_standalone_to_blend(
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
        .ok_or_else(|| EditorError::Failed("鎖が見つかりません".into()))?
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

fn set_blend_composite(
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

/// 書き換えた `Graph` を未到達剪定＋DFS 整列し、`Edit::Replace` 1 Undo 手で確定する。
pub(super) fn commit_graph_replace(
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

fn preview_or_commit_edit(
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

fn check_target_depth(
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

fn validate_target_for_insert(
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

// ===== 1. 追加系 =====

/// `Step::AddPixelLayer`：空の画素レイヤー（疎 `image.blank` 0 B）を 1 手で追加する。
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

/// `Step::AddImageLayer`：ライブラリのアイテム `item_id` を固定の素材として読み込み、画像レイヤーを 1 Undo 手で追加する。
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

/// 固定素材ハッシュ `hash` から画像レイヤーを 1 Undo 手で追加する共通本体。
#[allow(clippy::too_many_arguments)]
pub(super) fn add_image_layer_by_hash(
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

/// `Step::AddAdjustmentLayer`：調整・効果レイヤー（任意で現在の画面選択範囲をマスクとして添付）を 1 手で追加する。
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

/// `Step::AddGroupLayer`：空の分離グループまたは通過グループを 1 手で追加する。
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

/// `Step::RemoveLayer`：指定レイヤー（グループなら子孫ごと、基底ならクリップ子ごと）を 1 Undo 手で削除する。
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

/// `Step::DuplicateLayer`：指定レイヤーを直上へ 1 手複製する（`InputRole::Fixed` は 0 B 共有）。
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

/// `Step::MoveLayer`：同一鎖内の並べ替えおよび階層跨ぎ移動（循環・深さ 64 超・不正クリッピングは拒否）。
/// `at` は対象レイヤーを切り離した後の挿入先鎖における 0 始まり添字（`0..=dest_len`）。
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

    // 2. 移動元がクリッピング鎖で空になったなら ClippedBase を単独形へ戻す
    if let Some(old_bid) = old_clip_base
        && target != ChainTarget::Clip(old_bid)
    {
        collapse_clipped_base_if_empty(&mut g, st.output, old_bid)?;
    }

    // 3. 移動先がクリッピング鎖なら基底を ClippedBase へ昇格し、移動対象の composite を更新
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

/// `Step::GroupLayers`（`⌘G`）：同一鎖上の 1 つ以上のレイヤーを 1 つの分離／通過グループへ 1 Undo 手でまとめる。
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

    // 重複排除・存在確認・ロック確認・同一鎖確認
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
            "クリッピング鎖の中のレイヤーは通過グループにできません（分離グループにしてください）",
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

    // 新規グループを作成し、親鎖の insert_idx へ挿入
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

/// `Step::UngroupLayer`（`⇧⌘G`）：グループを解除し、子レイヤーを親の鎖へ展開する（1 Undo 手）。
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

    // 親がクリッピング鎖のとき、通過グループの子が含まれていたら拒否
    if matches!(group.chain, ChainTarget::Clip(_)) {
        for &cid in &child_ids {
            if let Some(cl) = parsed.layer(cid)
                && (cl.kind == LayerKind::PassThroughGroup || cl.clipped_base)
            {
                return Err(invalid(
                    "クリッピング鎖の中へ通過グループやクリッピング基底を展開できません",
                ));
            }
        }
    }

    // 分離グループに非ゼロ offset がある場合、展開前に配下レイヤーへ offset を引き継ぐ
    if group.kind == LayerKind::IsolatedGroup && group.offset != (IPoint { x: 0, y: 0 }) {
        apply_offset_delta_to_group_children(&mut g, st.output, group_id, group.offset)?;
    }

    // 親がクリッピング鎖のとき、直接子に単独ノードの調整・効果レイヤーが含まれていれば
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

    // 空になったグループ自身を親鎖から切り離して削除
    let (group_unit, parent_chain, insert_base) = detach_unit(&mut g, st.output, group_id)?;
    g.nodes.retain(|n| !group_unit.nodes.contains(&n.id));

    // 子レイヤーを親鎖の元のグループ位置へ背面→前面で接続
    for (i, u) in detached_children.iter().enumerate() {
        attach_unit(&mut g, st.output, parent_chain, Some(insert_base + i), u)?;
    }
    if let ChainTarget::Clip(base_id) = parent_chain
        && detached_children.is_empty()
    {
        collapse_clipped_base_if_empty(&mut g, st.output, base_id)?;
    }

    commit_graph_replace(editor, st, g, effective_child_ids)
}

/// `Step::SetLayerClipped`（`⌥⌘G`）：直下のレイヤーへのクリッピングを 1 Undo 手で ON/OFF する。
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
            .ok_or_else(|| EditorError::Failed("鎖が見つかりません".into()))?;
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
    // 基底の直上へ戻す（基底の鎖では基底の直後 = base.index_in_chain + 1）
    move_layer(editor, st, layer_id, base.chain, base.index_in_chain + 1)
}

// ===== 3. 属性（メタ・可視・合成モード／不透明度・レイヤーマスク） =====

/// `Step::SetLayerMeta`：`Edit::SetNodeMeta` による 0 タイル再描画のリネーム・ロック切替（1 Undo 手）。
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

/// `Step::SetLayerVisible`：可視 ON/OFF（`Edit::SetEnabled` 1 手。対象が `layer.effects` ノードなら `effects_pad` も原子補償）。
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

/// `Step::SetLayerBlend`：合成モード（通過⇔分離 1 手変換含む）・不透明度変更。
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

    // 1. 通過グループ ⇔ 分離グループの切替（1 Undo 手）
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

/// `Step::AddLayerMask`：任意のレイヤーへレイヤーマスク（全白／全黒／現在の選択範囲）を 1 手で追加する。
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
            super::super::histogram::port_shape(&head_plan, &head_shapes, layer.prev)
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

/// `Step::RemoveLayerMask`：レイヤー本体を残したままマスクポートとプライベートマスク枝を 1 手で外す。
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

// ===== 4. 描画・修正ルーティング（平坦文書・背景 root_paint_node・画素／画像レイヤー・ストリーミング） =====

/// 描画・修正の実行モード（単発 1 手確定 vs `EditSession::preview_continue_if` ストリーミング仮追記）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::edit::editor) enum PaintExecMode {
    /// 確定した頭へ適用し 1 手 Undo として即確定する（`Step::Paint`）。
    Commit,
    /// 現在の仮の値（なければ頭）へ積み重ねて仮更新する（`Step::PaintStream`）。
    Stream,
}

/// 解決済みの描画実行経路（`Commit` 確定 / `StreamStart` `head()` から新規仮開始 / `StreamContinue` 同一ターゲット継続）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolvedPaintMode {
    Commit,
    StreamStart,
    StreamContinue,
}

impl ResolvedPaintMode {
    fn uses_current(self) -> bool {
        matches!(self, Self::StreamContinue)
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_stream_edit(
    editor: &Editor,
    st: &mut State,
    kind: StreamKind,
    target: PaintTarget,
    edit: Edit,
    mode: ResolvedPaintMode,
    what: &str,
    explicit_created: Option<NodeId>,
) -> Result<Vec<NodeId>, EditorError> {
    match mode {
        ResolvedPaintMode::Commit => {
            let committed = editor
                .runtime
                .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
                .map_err(|e| EditorError::from_engine(what, e))?;
            if let Some(id) = committed.created {
                Ok(vec![id])
            } else if !committed.noop {
                Ok(explicit_created.into_iter().collect())
            } else {
                Ok(Vec::new())
            }
        }
        ResolvedPaintMode::StreamContinue => {
            let prev_created = st.paint_stream.and_then(|s| s.created);
            editor
                .runtime
                .preview(|e| preview_continue_checked(e, st, edit))
                .map_err(|e| EditorError::from_engine(what, e))?;
            st.paint_stream = st.session.is_provisional().then(|| ActivePaintStream {
                kind,
                rev: st.session.rev(),
                target,
                created: prev_created.or(explicit_created),
            });
            Ok(Vec::new())
        }
        ResolvedPaintMode::StreamStart => {
            // 無関係な未確定プレビューや別種／別ターゲットの仮ストリームは呑み込まず `head()` から新規開始する
            editor
                .runtime
                .preview(|e| preview_checked(e, st, edit))
                .map_err(|e| EditorError::from_engine(what, e))?;
            st.paint_stream = st.session.is_provisional().then(|| ActivePaintStream {
                kind,
                rev: st.session.rev(),
                target,
                created: explicit_created,
            });
            Ok(Vec::new())
        }
    }
}

/// `Step::Paint` / `Step::PaintStream` の統合描画・修正ルーティング（M22 段 2・M23 段 4）。
pub(in crate::edit::editor) fn paint_target(
    editor: &Editor,
    st: &mut State,
    target: PaintTarget,
    raw_actions: Vec<Json>,
    exec_mode: PaintExecMode,
) -> Result<Vec<NodeId>, EditorError> {
    if raw_actions.is_empty() {
        return Ok(Vec::new());
    }
    let mode = match exec_mode {
        PaintExecMode::Commit => ResolvedPaintMode::Commit,
        PaintExecMode::Stream if st.can_continue_stream(StreamKind::Paint, target) => {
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
            let edit = editor
                .runtime
                .preview(|e| paint_edit(e, &base_snap, raw_actions))
                .map_err(|e| EditorError::from_engine("手を当てられません", e))?;
            apply_stream_edit(
                editor,
                st,
                StreamKind::Paint,
                target,
                edit,
                mode,
                "手を当てられません",
                None,
            )
        }
        PaintTarget::Background => paint_on_background(editor, st, raw_actions, mode),
        PaintTarget::Layer(layer_id) => paint_on_layer(editor, st, layer_id, raw_actions, mode),
    }
}

/// 背景プリアンブル末尾（`parsed.root_chain_entry`）直後へ新ノード `new_id` を挿入し、
/// `Root.items[0]` の全 `entry_ports`（空なら `Root.exit_consumer`）を原子的に繋ぎ替える共通補助。
pub(in crate::edit::editor) fn splice_after_root_preamble(
    g: &mut Graph,
    parsed: &ParsedTree,
    new_id: NodeId,
) -> Result<(), EditorError> {
    let root_chain = parsed
        .chain(ChainTarget::Root)
        .ok_or_else(|| invalid("背景の接続先が見つかりません"))?
        .clone();
    let first_entry_ports = if let Some(&first_id) = root_chain.items.first() {
        let first_layer = parsed
            .layer(first_id)
            .ok_or_else(|| EditorError::Failed("先頭レイヤーが見つかりません".into()))?;
        Some(extract_unit(g, parsed, first_layer)?.entry_ports)
    } else {
        None
    };
    if let Some(entry_ports) = first_entry_ports {
        rewire_entry_ports(g, &entry_ports, PortRef::Node { id: new_id })?;
    } else {
        rewire_exit(g, root_chain.exit_consumer, PortRef::Node { id: new_id })?;
    }
    Ok(())
}

/// 背景（`ParsedTree.root_paint_node`）への非破壊描画・修正（M23 段 4。docs/editing.md §23.6）。
fn paint_on_background(
    editor: &Editor,
    st: &mut State,
    raw_actions: Vec<Json>,
    mode: ResolvedPaintMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタでは背景へ描画できません"));
    }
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

    if let Some(paint_id) = parsed.root_paint_node {
        if !parsed.root_paint_enabled {
            return Err(invalid(
                "背景の描画操作が無効になっているため描画できません。操作タブで有効に戻すか削除してください",
            ));
        }
        selection::ensure_downstream_identity(
            &base_plan,
            st.output,
            paint_id,
            "背景へ描画できません",
            "後ろに大きさや向きを変える操作があるため、キャンバス座標から背景へ描画できません",
        )?;
        let edit = Edit::AppendItems {
            node: paint_id,
            field: "actions".into(),
            items: raw_actions,
        };
        return apply_stream_edit(
            editor,
            st,
            StreamKind::Paint,
            PaintTarget::Background,
            edit,
            mode,
            "背景へ描画できません",
            None,
        );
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
            "背景へ描画できません",
            "後ろに大きさや向きを変える操作があるため、キャンバス座標から背景へ描画できません",
        )?;
    } else if base_plan.spine_space_chain(st.output).is_none() {
        return Err(invalid("背景へ描画できません"));
    }

    let v = editor
        .runtime
        .preview(|e| e.registry().current_version("paint.actions"))
        .ok_or_else(|| EditorError::Failed("paint.actions がありません".into()))?;
    let mut next_g = g;
    let p_id = push_node(
        &mut next_g,
        "paint.actions",
        v,
        vec![parsed.root_chain_entry],
        json!({ "actions": raw_actions }),
        None,
    )?;
    splice_after_root_preamble(&mut next_g, &parsed, p_id)?;
    prune_unreachable(&mut next_g, st.output);
    next_g
        .sort_dfs()
        .map_err(|e| EditorError::from_engine("背景描画の並びを整列できません", e))?;
    apply_stream_edit(
        editor,
        st,
        StreamKind::Paint,
        PaintTarget::Background,
        Edit::Replace { graph: next_g },
        mode,
        "背景へ描画できません",
        Some(p_id),
    )
}

/// 画素・画像レイヤー向け描画ルーティング（`LayerKind::Pixel`・`LayerKind::Image` 許可、
/// ロック／非表示／調整／グループ／下流幾何／拡大縮小済み分離グループ内は拒否）。
fn paint_on_layer(
    editor: &Editor,
    st: &mut State,
    layer_id: NodeId,
    raw_actions: Vec<Json>,
    mode: ResolvedPaintMode,
) -> Result<Vec<NodeId>, EditorError> {
    if st.audio.is_some() {
        return Err(invalid("音声のエディタではレイヤーへ描画できません"));
    }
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

    // 自身および全祖先（グループ・クリッピング基底）の実効ロック・実効可視を検査
    let mut check_id = Some(layer_id);
    let mut check_hops = 0usize;
    while let Some(cid) = check_id {
        check_hops += 1;
        if check_hops > parsed.layers.len() + 1 {
            break;
        }
        if let Some(cl) = parsed.layer(cid) {
            if cl.locked {
                return Err(invalid("ロックされたレイヤーには描画できません"));
            }
            if !cl.visible {
                return Err(invalid("非表示のレイヤーには描画できません"));
            }
            check_id = cl.parent;
        } else {
            break;
        }
    }

    if !matches!(layer.kind, LayerKind::Pixel | LayerKind::Image) {
        return Err(invalid(
            "直接描画できるのは背景・画素・画像レイヤーだけです（文字・図形・調整・グループレイヤーには描画できません）",
        ));
    }
    // 出力 0 座標系との整合を確認（Root 祖先より下流に幾何操作があれば不可）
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
        "この文書へ描画できません",
        "後ろに大きさや向きを変える操作があるため、キャンバス座標からレイヤーへ描画できません",
    )?;

    // 累積オフセット（自身の本体位置 + 自身が「グループ内子」として属する祖先分離グループの本体位置）を算出。
    // `layer.effects` がある場合も本体位置（`body_offset`）で逆写像し、描画を効果より上流へ正確に落とす。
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
                        "変形や拡大縮小されたグループ内のレイヤーへは直接描画できません",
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

    // 非ゼロオフセット時のみ各 PaintAction を (-ox, -oy) 逆写像（delta は非シフト厳守）
    let shifted_actions = if ox != 0 || oy != 0 {
        shift_paint_actions(&raw_actions, -ox, -oy)?
    } else {
        raw_actions
    };

    let (consumer_node, consumer_port) = layer
        .content_consumer
        .or(layer.branch_consumer)
        .ok_or_else(|| EditorError::Failed("レイヤーの枝接続先がありません".into()))?;
    let branch_tail = layer
        .content_tail
        .or(layer.branch_tail)
        .ok_or_else(|| EditorError::Failed("レイヤーの枝出力がありません".into()))?;

    // 枝末尾が有効・排他の paint.actions ならそこへ O(1) AppendItems、
    // それ以外（空の image.blank / image.resize 直後 / Input(Fixed|Primary) 直後）は枝末尾（image.resize の下流！）へ新規 paint.actions を積む
    let edit = if let Some(paint_id) = layer.paint_node {
        Edit::AppendItems {
            node: paint_id,
            field: "actions".into(),
            items: shifted_actions,
        }
    } else {
        let v = editor
            .runtime
            .preview(|e| e.registry().current_version("paint.actions"))
            .ok_or_else(|| EditorError::Failed("paint.actions がありません".into()))?;
        Edit::InsertSubgraph {
            nodes: vec![SubgraphNode {
                op: "paint.actions".into(),
                v,
                params: json!({ "actions": shifted_actions }),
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
        StreamKind::Paint,
        PaintTarget::Layer(layer_id),
        edit,
        mode,
        "レイヤーへ描画できません",
        None,
    )
}

fn shift_paint_actions(raw: &[Json], dx: i64, dy: i64) -> Result<Vec<Json>, EditorError> {
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let mut action: PaintAction = serde_json::from_value(item.clone())
            .map_err(|e| invalid(format!("描画の動作が正しくありません: {e}")))?;
        if dx != 0 || dy != 0 {
            match &mut action {
                PaintAction::Stroke { points, .. } => {
                    for pt in &mut points.0 {
                        let nx =
                            pt.x.checked_add(dx)
                                .filter(|&v| coord_ok(v))
                                .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                        let ny =
                            pt.y.checked_add(dy)
                                .filter(|&v| coord_ok(v))
                                .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                        pt.x = nx;
                        pt.y = ny;
                    }
                }
                PaintAction::Fill { at, .. } => {
                    let nx =
                        at.x.checked_add(dx)
                            .filter(|&v| coord_ok(v))
                            .ok_or_else(|| invalid("塗りつぶし座標が範囲外です"))?;
                    let ny =
                        at.y.checked_add(dy)
                            .filter(|&v| coord_ok(v))
                            .ok_or_else(|| invalid("塗りつぶし座標が範囲外です"))?;
                    at.x = nx;
                    at.y = ny;
                }
                PaintAction::SoftStroke { points, .. } => {
                    let fdx = dx
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                    let fdy = dy
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                    for pt in &mut points.0 {
                        let nx =
                            pt.x.checked_add(fdx)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                        let ny =
                            pt.y.checked_add(fdy)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("描画座標が範囲外です"))?;
                        pt.x = nx;
                        pt.y = ny;
                    }
                }
                PaintAction::Gradient { start, end, .. } => {
                    let fdx = dx
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("グラデーション座標が範囲外です"))?;
                    let fdy = dy
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("グラデーション座標が範囲外です"))?;
                    for pt in [start, end] {
                        let nx =
                            pt.x.checked_add(fdx)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("グラデーション座標が範囲外です"))?;
                        let ny =
                            pt.y.checked_add(fdy)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("グラデーション座標が範囲外です"))?;
                        pt.x = nx;
                        pt.y = ny;
                    }
                }
                PaintAction::Retouch {
                    points, prev_dab, ..
                } => {
                    // 絶対座標（points / prev_dab）のみ逆写像し、相対ベクトル（Clone.delta / Heal::Source.delta）は絶対にシフトしない
                    let fdx = dx
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                    let fdy = dy
                        .checked_mul(kura_engine::geom::FIXED_SCALE)
                        .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                    for pt in &mut points.0 {
                        let nx =
                            pt.x.checked_add(fdx)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                        let ny =
                            pt.y.checked_add(fdy)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                        pt.x = nx;
                        pt.y = ny;
                    }
                    if let Some(pd) = prev_dab {
                        let nx =
                            pd.x.checked_add(fdx)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                        let ny =
                            pd.y.checked_add(fdy)
                                .filter(|&v| kura_engine::geom::fixed_coord_ok(v))
                                .ok_or_else(|| invalid("修正座標が範囲外です"))?;
                        pd.x = nx;
                        pd.y = ny;
                    }
                }
            }
        }
        let val = serde_json::to_value(&action)
            .map_err(|e| EditorError::Failed(format!("描画動作を直列化できません: {e}")))?;
        out.push(val);
    }
    Ok(out)
}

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

/// `Step::SetLayerTransform`：移動・軸平行拡大縮小・通過グループ一括平行移動（`Edit::SetMultiParams` 1 手）。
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
                    // プレビュー中に (0, 0) へ戻ったら元の仮値を解除して頭に合わせる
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

            // 既に枝末尾に排他 image.resize があれば SetMultiParams 1 手で同時更新（ドラッグプレビュー・数値 Merge 高速化）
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

            // まだ枝末尾（layer.effects 上流）に image.resize がない場合：
            // 現在の本体実寸法と同じなら冗長な image.resize を入れず offset だけ更新する
            let (head_plan, head_shapes) = head_plan_for(editor, st, &head)?;
            let head_inputs = st.fingerprinted_inputs_for(&head);
            let limits = editor.runtime.preview(|e| e.limits().clone());
            let content_tail = layer
                .content_tail
                .or(layer.branch_tail)
                .ok_or_else(|| EditorError::Failed("レイヤーの枝出力がありません".into()))?;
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

            // 枝末尾（paint.actions がある場合はその下流・layer.effects がある場合はその上流）へ新規 image.resize を差し込み、同時に offset も更新（1 手）
            let (cons_node, cons_port) = layer
                .content_consumer
                .or(layer.branch_consumer)
                .ok_or_else(|| EditorError::Failed("レイヤーの枝接続先がありません".into()))?;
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

/// 通過グループ配下の全画素／画像／分離グループ（およびクリッピング鎖・図形マスク）に対する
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
                                        invalid("マスク筆ストロークの X 座標が範囲外です")
                                    })?;
                            let ny =
                                pt.y.checked_add(delta.y)
                                    .filter(|&v| coord_ok(v))
                                    .ok_or_else(|| {
                                        invalid("マスク筆ストロークの Y 座標が範囲外です")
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
fn ensure_downstream_identity_for_insert(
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
                .ok_or_else(|| invalid("指定された挿入先の鎖が存在しません"))?;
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
                .ok_or_else(|| invalid("指定された挿入先の鎖が存在しません"))?;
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
fn apply_offset_delta_to_group_children(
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

// ===== 6. 自由変形・ワープ・遠近の補正・ゆがみストリーミング（M24 段 4。docs/editing.md §24.5） =====

fn cancel_preview_only(editor: &Editor, st: &mut State) -> Result<Vec<NodeId>, EditorError> {
    st.paint_stream = None;
    if st.session.cancel_preview().is_some() {
        editor
            .runtime
            .preview(|e| ensure_plan(e, st))
            .map_err(|e| EditorError::from_engine("計画を作れません", EngineError::Invalid(e)))?;
    }
    Ok(Vec::new())
}

fn preview_or_commit_with_created(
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

fn head_plan_for(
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

fn node_consumer_count(g: &Graph, id: NodeId) -> usize {
    let target = PortRef::Node { id };
    let node_refs = g
        .nodes
        .iter()
        .map(|n| n.inputs.iter().filter(|&&p| p == target).count())
        .sum::<usize>();
    let out_refs = g.outputs.iter().filter(|o| o.from == target).count();
    node_refs + out_refs
}

fn checked_offset_sub(a: IPoint, dx: i64, dy: i64) -> Result<IPoint, EditorError> {
    let x =
        a.x.checked_sub(dx)
            .ok_or_else(|| invalid("基準オフセット X があふれます"))?;
    let y =
        a.y.checked_sub(dy)
            .ok_or_else(|| invalid("基準オフセット Y があふれます"))?;
    Ok(IPoint { x, y })
}

fn checked_offset_add(a: IPoint, dx: i64, dy: i64) -> Result<IPoint, EditorError> {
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

/// `Step::SetLayerFreeTransform`：平坦背骨・背景・画素／画像／分離グループへの自由変形（`image.transform` v1）。
/// 枝末尾が同種の `image.transform` なら `SetMultiParams` で `offset` と同時再編集し、`base_offset = current_offset - prev_expand_origin`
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
                .ok_or_else(|| EditorError::Failed("レイヤーの枝出力がありません".into()))?;
            let (cons_node, cons_port) = layer
                .content_consumer
                .or(layer.branch_consumer)
                .ok_or_else(|| EditorError::Failed("レイヤーの枝接続先がありません".into()))?;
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

/// `Step::SetLayerWarp`：平坦背骨・背景・画素／画像／分離グループへの制御格子ワープ（`image.warp` v1）。
/// 枝末尾が同種の `image.warp` なら `SetMultiParams` で `offset` と同時再編集し、`base_offset` でドリフトを 0 に保つ。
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
                .ok_or_else(|| EditorError::Failed("レイヤーの枝出力がありません".into()))?;
            let (cons_node, cons_port) = layer
                .content_consumer
                .or(layer.branch_consumer)
                .ok_or_else(|| EditorError::Failed("レイヤーの枝接続先がありません".into()))?;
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

/// `Step::ApplyPerspective`：背骨末尾（または指定 `image.perspective` ノード）への遠近の補正（`image.perspective` v1）。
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

/// `Step::LiquifyStream`：平坦背骨・背景・レイヤー（画素／画像／分離グループ）へのゆがみストリーミング追記・確定。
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
        .ok_or_else(|| EditorError::Failed("レイヤーの枝接続先がありません".into()))?;
    let branch_tail = layer
        .content_tail
        .or(layer.branch_tail)
        .ok_or_else(|| EditorError::Failed("レイヤーの枝出力がありません".into()))?;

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

/// `Step::AddTextLayer`：文字レイヤー（`text.render` v1＋`layer.blend` v2、`InputRole::Fixed` フォント）を 1 手追加する（M25 段 4）。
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

    // フォント入れ替えなし：O(1) SetMultiParams で text.render 引数と offset 差分を 1 手原子更新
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

    // フォント入れ替えあり：新フォントをロードし Edit::Replace 1 手で差し替え＋未使用スロット自動剪定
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

/// `Step::AddShapeLayer`：図形レイヤー（`shape.render` v1＋`layer.blend` v2）を 1 手追加する（M25 段 4）。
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

/// `Step::ConvertShapeToPath`：図形レイヤーの基本図形を等価な 3 次ベジェパスへ 1 Undo 手で変換する（M25 段 4）。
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

/// `Step::SetLayerEffects`：レイヤー効果（`layer.effects` v1）を追加・更新し `effects_pad` 差分を 1 手原子補償する（M25 段 4）。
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
            // 有効な既存 layer.effects あり：O(1) SetMultiParams で効果引数＋外側 blend.offset を 1 手原子更新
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

        // 無効化されていた既存 layer.effects を再有効化＋引数更新＋offset 補償を 1 手で適用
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

/// `Step::RemoveLayerEffects`：レイヤー効果ノードを撤去し、外側 `layer.blend.offset` を 1 Undo 手で復元する（M25 段 4）。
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
/// 親レイヤー（通常枝または `ClippedBase`）の `layer.blend.offset` を `effects_pad` 差分だけ
/// 1 手で原子補償する `Edit` へ書き換える（M25 段 4。docs/editing.md §25.5）。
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
                // 呼び手が既に親 layer.id の offset を同時更新している場合は二重追加しない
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
