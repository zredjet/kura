//! 選択式木の評価グラフ構築・タイル走査・`selection_op`・固定マスク選択適用。

use std::collections::BTreeMap;
use std::sync::Arc;

use kura_engine::doc::{
    DecodeOptions, Graph, InputId, InputRole, InputSlot, Node, NodeId, OutputId, PortRef,
};
use kura_engine::geom::{FixedRect, IRect};
use kura_engine::imaging::pixels::down16;
use kura_engine::imaging::warp::{OutsideFill, TransformCanvas};
use kura_engine::ops::image::transform::TransformParams;
use kura_engine::ops::image::warp::WarpParams;
use kura_engine::ops::mask::MaskFormat;
use kura_engine::ops::mask::color_range::ColorRangeParams;
use kura_engine::ops::mask::combine::CombineMode;
use kura_engine::ops::mask::paint::{MaskPaintAction, MaskPaintMode};
use kura_engine::ops::mask::shape::{FillRule, ShapeKind, ShapeParams};
use kura_engine::ops::mask::wand::WandParams;
use kura_engine::render::area::AreaRequest;
use kura_engine::render::cache::{Fingerprint, FingerprintedInput};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, PartialValue, VIEW_TILE};
use kura_engine::session::SubgraphPort;
use kura_engine::value::{Image, ImageMeta, PixelFormat, Raster, Value};
use kura_engine::{Digest, Dim, EngineError, Monitor, Shape};
use serde_json::Value as Json;

use super::super::histogram::{SeamLastGuard, admit_err, plan_inputs};
use super::super::view::{ImageViewport, shape_size, view_level};
use super::super::{
    Editor, EditorEnv, EditorError, Problem, ProblemCode, State, editor_of, settle,
};
use super::apply::port_to_subgraph;
use super::expr::{
    MaskSlotRequest, SELECTION_HISTORY_MAX, SelectionCombineMode, SelectionExpr, SelectionOp,
    SelectionOpOutcome, SelectionSummary,
};
use super::mask_view::extract_selection_from_node;
use super::state::{
    EvalMeta, ImageSizeStatus, PublishedSelection, TimelineEntry, auto_clear_for_size_change,
    image_size_status, require_single_image,
};

/// 選択範囲の式木に新しいリーフを `combine` モードで組み合わせる。
fn combine_expr(
    cur: Option<SelectionExpr>,
    leaf: SelectionExpr,
    combine: SelectionCombineMode,
) -> Option<SelectionExpr> {
    match combine {
        SelectionCombineMode::Replace => Some(leaf),
        SelectionCombineMode::Add => match cur {
            Some(a) => Some(SelectionExpr::Combine {
                mode: CombineMode::Add,
                a: Box::new(a),
                b: Box::new(leaf),
            }),
            None => Some(leaf),
        },
        SelectionCombineMode::Subtract => cur.map(|a| SelectionExpr::Combine {
            mode: CombineMode::Subtract,
            a: Box::new(a),
            b: Box::new(leaf),
        }),
        SelectionCombineMode::Intersect => cur.map(|a| SelectionExpr::Combine {
            mode: CombineMode::Intersect,
            a: Box::new(a),
            b: Box::new(leaf),
        }),
    }
}

/// 幾何専用選択のダミー参照入力（全タイル `Tile::Zero`・ヒープ 0 B・寸法だけで指紋が決まる）。
fn dummy_ref_input(w: u64, h: u64) -> Result<(FingerprintedInput, Shape), EditorError> {
    let w32 = u32::try_from(w).map_err(|_| EditorError::TooLarge("画像が大きすぎます".into()))?;
    let h32 = u32::try_from(h).map_err(|_| EditorError::TooLarge("画像が大きすぎます".into()))?;
    let px = Raster::zeroed(w32, h32, PixelFormat::Gray8, None)
        .map_err(|e| EditorError::from_engine("選択範囲の基準を作れません", e))?;
    let value = Value::Image(Arc::new(Image {
        px,
        meta: ImageMeta::default(),
    }));
    let shape = Shape::Image {
        w: Dim::Exact(w),
        h: Dim::Exact(h),
        fmt: PixelFormat::Gray8,
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"kura-selection-dummy-ref-v1");
    hasher.update(&w.to_le_bytes());
    hasher.update(&h.to_le_bytes());
    let digest = Digest(*hasher.finalize().as_bytes());
    let fp = Fingerprint(digest);
    Ok((
        FingerprintedInput {
            value,
            source: digest,
            fingerprint: fp,
        },
        shape,
    ))
}

/// 選択式木を評価するために組み立てたグラフ・入力・形。
struct SelectionEvalGraph {
    graph: Graph,
    inputs: BTreeMap<InputId, FingerprintedInput>,
    shapes: BTreeMap<InputId, Shape>,
}

/// グラフ `g` の `inputs` に指定 `(Primary, decode)` があればその `InputId` を返し、無ければ新しいスロットを追加する。
pub(super) fn ensure_primary_slot_in_graph(
    g: &mut Graph,
    decode: &DecodeOptions,
) -> Result<InputId, EditorError> {
    if let Some(slot) = g
        .inputs
        .iter()
        .find(|s| s.role == InputRole::Primary && &s.decode == decode)
    {
        return Ok(slot.id);
    }
    let next_raw = g
        .inputs
        .iter()
        .map(|s| s.id.0)
        .max()
        .map_or(0, |m| m.saturating_add(1));
    if g.inputs.iter().any(|s| s.id.0 == next_raw) {
        return Err(EditorError::TooLarge(
            "入力スロット数が上限を超えています".into(),
        ));
    }
    let id = InputId(next_raw);
    g.inputs.push(InputSlot {
        id,
        role: InputRole::Primary,
        decode: decode.clone(),
    });
    Ok(id)
}

/// グラフ `g` 内に `InputRole::Fixed { hash }`（既定の `DecodeOptions`）スロットがあれば再利用し、なければ末尾に 1 つ足す（M26 段 3）。
pub(in crate::edit::editor) fn ensure_fixed_slot_in_graph(
    g: &mut Graph,
    hash: Digest,
) -> Result<InputId, EditorError> {
    let default_decode = DecodeOptions::default();
    if let Some(slot) = g
        .inputs
        .iter()
        .find(|s| s.role == InputRole::Fixed { hash } && s.decode == default_decode)
    {
        return Ok(slot.id);
    }
    let next_raw = g
        .inputs
        .iter()
        .map(|s| s.id.0)
        .max()
        .map_or(0, |m| m.saturating_add(1));
    if g.inputs.iter().any(|s| s.id.0 == next_raw) {
        return Err(EditorError::TooLarge(
            "入力スロット数が上限を超えています".into(),
        ));
    }
    let id = InputId(next_raw);
    g.inputs.push(InputSlot {
        id,
        role: InputRole::Fixed { hash },
        decode: default_decode,
    });
    Ok(id)
}

/// `fixed_pool` から `InputRole::Fixed { hash }`（既定 `DecodeOptions`）の読み込み済み値を取り出し、
/// 評価用グラフ・入力・形へ登録する。
fn resolve_fixed_for_eval(
    st: &State,
    g: &mut Graph,
    inputs: &mut BTreeMap<InputId, FingerprintedInput>,
    shapes: &mut BTreeMap<InputId, Shape>,
    hash: Digest,
) -> Result<InputId, EditorError> {
    let opt_digest = crate::edit::anchors::options_digest(&DecodeOptions::default())?;
    let loaded = st
        .fixed_pool
        .get(&(hash, opt_digest))
        .ok_or_else(|| EditorError::Invalid {
            message: "固定マスク素材がセッションへ読み込まれていません".into(),
            issues: Vec::new(),
        })?;
    let slot_id = ensure_fixed_slot_in_graph(g, hash)?;
    inputs
        .entry(slot_id)
        .or_insert_with(|| loaded.input.clone());
    shapes.entry(slot_id).or_insert(loaded.shape);
    Ok(slot_id)
}

/// 選択式木 `expr` を評価するためのグラフ・入力・形を組む。
/// - 画素を読まない式（図形・ブラシ・元ファイルマスク・固定マスクのみ）：0 B ダミー入力の極小グラフ（必要なら `primary_pool`/`fixed_pool` から追加）。
/// - 画素を読む式（`Wand`・`ColorRange` を含む）：現在の文書グラフの末尾へ式木を末尾に連結する（主入力・固定素材・作業色空間を継承）。
fn build_selection_eval_graph(
    st: &State,
    expr: &SelectionExpr,
    full: (u64, u64),
) -> Result<SelectionEvalGraph, EditorError> {
    expr.check_limits()?;
    if !expr.reads_image_pixels() {
        let (dummy, shape) = dummy_ref_input(full.0, full.1)?;
        let mut g = Graph::new_single();
        let mut inputs = BTreeMap::from([(InputId(0), dummy)]);
        let mut shapes = BTreeMap::from([(InputId(0), shape)]);
        let mut sub_nodes = Vec::new();
        let mut fixed_hashes: Vec<Digest> = Vec::new();
        let mut primary_decodes: Vec<DecodeOptions> = Vec::new();
        // 先に式木から必要な Primary / Fixed スロットを確定してから展開する
        let root_idx = expr.expand_into(
            SubgraphPort::Input { id: InputId(0) },
            &mut sub_nodes,
            &mut |req| match req {
                MaskSlotRequest::Primary(decode) => {
                    let opt_digest = crate::edit::anchors::options_digest(decode)?;
                    if !st.primary_pool.contains_key(&opt_digest) {
                        return Err(EditorError::Invalid {
                            message: "元のマスク入力が読み込まれていません".into(),
                            issues: Vec::new(),
                        });
                    }
                    let slot_id = ensure_primary_slot_in_graph(&mut g, decode)?;
                    primary_decodes.push(decode.clone());
                    Ok(slot_id)
                }
                MaskSlotRequest::Fixed(hash) => {
                    let opt_digest =
                        crate::edit::anchors::options_digest(&DecodeOptions::default())?;
                    if !st.fixed_pool.contains_key(&(hash, opt_digest)) {
                        return Err(EditorError::Invalid {
                            message: "固定マスク素材がセッションへ読み込まれていません".into(),
                            issues: Vec::new(),
                        });
                    }
                    let slot_id = ensure_fixed_slot_in_graph(&mut g, hash)?;
                    fixed_hashes.push(hash);
                    Ok(slot_id)
                }
            },
        )?;
        for decode in primary_decodes {
            let opt_digest = crate::edit::anchors::options_digest(&decode)?;
            if let Some(loaded) = st.primary_pool.get(&opt_digest)
                && let Some(slot) = g
                    .inputs
                    .iter()
                    .find(|s| s.role == InputRole::Primary && s.decode == decode)
            {
                inputs
                    .entry(slot.id)
                    .or_insert_with(|| loaded.input.clone());
                shapes.entry(slot.id).or_insert(loaded.shape);
            }
        }
        for hash in fixed_hashes {
            let _ = resolve_fixed_for_eval(st, &mut g, &mut inputs, &mut shapes, hash)?;
        }
        let base_id = g.next_id;
        let added = sub_nodes.len() as u32;
        for (i, sn) in sub_nodes.into_iter().enumerate() {
            let id = NodeId(base_id + i as u32);
            let node_inputs = sn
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
            g.nodes.push(Node {
                id,
                op: sn.op,
                v: sn.v,
                params: sn.params,
                inputs: node_inputs,
                seed: sn.seed.unwrap_or(u64::from(id.0)),
                enabled: sn.enabled,
                meta: None,
            });
        }
        g.next_id = base_id.saturating_add(added);
        if let Some(out) = g.outputs.iter_mut().find(|o| o.id == OutputId(0)) {
            out.from = PortRef::Node {
                id: NodeId(base_id + root_idx as u32),
            };
            out.quantize = None;
        }
        return Ok(SelectionEvalGraph {
            graph: g,
            inputs,
            shapes,
        });
    }

    let snap = st.session.current();
    let mut g = snap.to_graph();
    let mut shapes = st.shapes_for(snap);
    let mut inputs = st.inputs.clone();
    let base_port = g
        .outputs
        .iter()
        .find(|o| o.id == st.output)
        .map(|o| o.from)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    let sub_base = port_to_subgraph(base_port);
    let mut sub_nodes = Vec::new();
    let mut primary_decodes: Vec<DecodeOptions> = Vec::new();
    let mut fixed_hashes: Vec<Digest> = Vec::new();
    let root_idx = expr.expand_into(sub_base, &mut sub_nodes, &mut |req| match req {
        MaskSlotRequest::Primary(decode) => {
            let opt_digest = crate::edit::anchors::options_digest(decode)?;
            if !st.primary_pool.contains_key(&opt_digest) {
                return Err(EditorError::Invalid {
                    message: "元のマスク入力が読み込まれていません".into(),
                    issues: Vec::new(),
                });
            }
            let slot_id = ensure_primary_slot_in_graph(&mut g, decode)?;
            primary_decodes.push(decode.clone());
            Ok(slot_id)
        }
        MaskSlotRequest::Fixed(hash) => {
            let opt_digest = crate::edit::anchors::options_digest(&DecodeOptions::default())?;
            if !st.fixed_pool.contains_key(&(hash, opt_digest)) {
                return Err(EditorError::Invalid {
                    message: "固定マスク素材がセッションへ読み込まれていません".into(),
                    issues: Vec::new(),
                });
            }
            let slot_id = ensure_fixed_slot_in_graph(&mut g, hash)?;
            fixed_hashes.push(hash);
            Ok(slot_id)
        }
    })?;
    for decode in primary_decodes {
        let opt_digest = crate::edit::anchors::options_digest(&decode)?;
        if let Some(loaded) = st.primary_pool.get(&opt_digest)
            && let Some(slot) = g
                .inputs
                .iter()
                .find(|s| s.role == InputRole::Primary && s.decode == decode)
        {
            inputs
                .entry(slot.id)
                .or_insert_with(|| loaded.input.clone());
            shapes.entry(slot.id).or_insert(loaded.shape);
        }
    }
    for hash in fixed_hashes {
        let _ = resolve_fixed_for_eval(st, &mut g, &mut inputs, &mut shapes, hash)?;
    }
    let base_id = g.next_id;
    let added = sub_nodes.len() as u32;
    for (i, sn) in sub_nodes.into_iter().enumerate() {
        let id = NodeId(base_id + i as u32);
        let node_inputs = sn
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
        g.nodes.push(Node {
            id,
            op: sn.op,
            v: sn.v,
            params: sn.params,
            inputs: node_inputs,
            seed: sn.seed.unwrap_or(u64::from(id.0)),
            enabled: sn.enabled,
            meta: None,
        });
    }
    g.next_id = base_id.saturating_add(added);
    g.outputs.retain(|o| o.id == st.output);
    if let Some(out) = g.outputs.iter_mut().find(|o| o.id == st.output) {
        out.from = PortRef::Node {
            id: NodeId(base_id + root_idx as u32),
        };
        out.quantize = None;
    }
    Ok(SelectionEvalGraph {
        graph: g,
        inputs,
        shapes,
    })
}

/// マスク値 `pv`（`Gray8` または `Gray16`）を走査し、非空タイル一覧（`Tile::Zero` と全ゼロを除外）と等倍座標系の外接矩形を求める。
/// `gray8_delivery` が真のとき、`Gray16` 画素は `down16(v) > 0` で非空判定する（`serve_mask` の 404 条件と一致）。
pub(in crate::edit::editor) fn scan_mask_tiles(
    pv: &PartialValue,
    full: (u64, u64),
    level: u8,
    gray8_delivery: bool,
) -> (Vec<[u32; 2]>, Option<IRect>) {
    let (Some(rect), Some(valid)) = (pv.frame_rect(0), pv.valid(0)) else {
        return (Vec::new(), None);
    };
    let fmt = pv.format().unwrap_or(PixelFormat::Gray8);
    let is_g16 = fmt == PixelFormat::Gray16;
    let mut tiles = Vec::new();
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut any = false;

    for ty in 0..valid.tiles_y() {
        for tx in 0..valid.tiles_x() {
            if !valid.contains(tx, ty) || pv.is_zero_tile(0, tx, ty) {
                continue;
            }
            let Ok(bytes) = pv.tile(0, tx, ty) else {
                continue;
            };
            let ox = tx.saturating_mul(VIEW_TILE);
            let oy = ty.saturating_mul(VIEW_TILE);
            if ox >= rect.w || oy >= rect.h {
                continue;
            }
            let tw = VIEW_TILE.min(rect.w - ox);
            let th = VIEW_TILE.min(rect.h - oy);
            let mut tile_any = false;
            if is_g16 {
                for ly in 0..th {
                    let row = (ly as usize) * (tw as usize) * 2;
                    for lx in 0..tw {
                        let off = row + (lx as usize) * 2;
                        if off + 1 >= bytes.len() {
                            break;
                        }
                        let v16 = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
                        let nonzero = if gray8_delivery {
                            down16(u32::from(v16)) > 0
                        } else {
                            v16 > 0
                        };
                        if nonzero {
                            tile_any = true;
                            let x = ox + lx;
                            let y = oy + ly;
                            min_x = min_x.min(x);
                            min_y = min_y.min(y);
                            max_x = max_x.max(x);
                            max_y = max_y.max(y);
                        }
                    }
                }
            } else {
                for ly in 0..th {
                    let row = (ly as usize) * (tw as usize);
                    for lx in 0..tw {
                        let off = row + (lx as usize);
                        if off >= bytes.len() {
                            break;
                        }
                        if bytes[off] > 0 {
                            tile_any = true;
                            let x = ox + lx;
                            let y = oy + ly;
                            min_x = min_x.min(x);
                            min_y = min_y.min(y);
                            max_x = max_x.max(x);
                            max_y = max_y.max(y);
                        }
                    }
                }
            }
            if tile_any {
                any = true;
                tiles.push([tx, ty]);
            }
        }
    }

    if !any {
        return (tiles, None);
    }
    let shift = u32::from(level.min(16));
    let x0 = (u64::from(min_x) << shift).min(full.0);
    let y0 = (u64::from(min_y) << shift).min(full.1);
    let x1 = (u64::from(max_x + 1) << shift).min(full.0);
    let y1 = (u64::from(max_y + 1) << shift).min(full.1);
    let bounds = if x1 > x0 && y1 > y0 {
        match (
            i64::try_from(x0),
            i64::try_from(y0),
            u32::try_from(x1 - x0),
            u32::try_from(y1 - y0),
        ) {
            (Ok(x), Ok(y), Ok(w), Ok(h)) => Some(IRect::new(x, y, w, h)),
            _ => None,
        }
    } else {
        None
    };
    (tiles, bounds)
}

/// 選択式木の評価結果。
pub(in crate::edit::editor) struct EvaluatedSelection {
    pub(in crate::edit::editor) value: PartialValue,
    pub(super) level: u8,
    pub(super) canvas: (u64, u64),
    pub(super) bounds: Option<IRect>,
    pub(super) tiles: Vec<[u32; 2]>,
}

/// 選択式木 `expr` を指定したレベル `want_level` で評価する。
/// 予算確保（`admit_preview`）は必ずプレビュープールの外で行い、`SeamLastGuard` で通常表示の継ぎ目を保護する。
pub(in crate::edit::editor) fn evaluate_selection_expr(
    editor: &Editor,
    st: &mut State,
    expr: &SelectionExpr,
    full: (u64, u64),
    want_level: u8,
    mon: &dyn Monitor,
) -> Result<EvaluatedSelection, EditorError> {
    let eval = build_selection_eval_graph(st, expr, full)?;
    let out_id = if expr.reads_image_pixels() {
        st.output
    } else {
        OutputId(0)
    };
    let plan = editor
        .runtime
        .preview(|e| e.compile(&eval.graph, &eval.shapes))
        .map_err(|e| {
            EditorError::from_engine("選択範囲の計画を作れません", EngineError::Invalid(e))
        })?;
    let lp = editor
        .runtime
        .preview(|e| e.plan_level(&plan, want_level))
        .map_err(|e| EditorError::from_engine("選択範囲のレベルの計画を作れません", e))?;
    let level = lp.plan.level();
    let lp_inputs = plan_inputs(&lp.plan, &eval.inputs);
    let spec = EstimateSpec::new(0).all_inputs(&lp.plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &lp.plan,
        spec.clone(),
        &lp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        return Err(admit_err(editor, &lp.plan, spec, st, e));
    }
    let req = AreaRequest {
        output: out_id,
        area: Area::All,
    };
    let seams = lp.plan.seam_node_ids();
    let rendered = {
        let guard = SeamLastGuard::new(&mut st.cache, &seams);
        editor
            .runtime
            .preview(|e| e.render_area(&lp.plan, &lp_inputs, guard.cache, &req, None, mon))
    };
    settle(st);
    let ar = rendered.map_err(|e| EditorError::from_engine("選択範囲を描けません", e))?;
    let canvas = shape_size(&ar.value.shape());
    let (tiles, bounds) = scan_mask_tiles(&ar.value, full, level, true);
    Ok(EvaluatedSelection {
        value: ar.value,
        level,
        canvas,
        bounds,
        tiles,
    })
}

/// 選択式木を評価して `st.selection.eval` と `Editor::published` を更新する。
fn evaluate_and_publish(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
    mon: &dyn Monitor,
) -> Result<(), EditorError> {
    let Some(expr) = st.selection.effective_expr().cloned() else {
        st.selection.eval = None;
        editor.clear_published_selection(st);
        return Ok(());
    };
    let (full, full_shape) = require_single_image(st)?;
    let want = view_level(&full_shape, vp.scale, vp.interacting, st.pixel_art);
    let eval = evaluate_selection_expr(editor, st, &expr, full, want, mon)?;
    let generation = st.selection.alloc_gen();
    let empty = eval.tiles.is_empty();
    editor.publish_selection(
        st,
        PublishedSelection {
            generation,
            level: eval.level,
            value: eval.value,
        },
    );
    st.selection.canvas = Some(full);
    st.selection.eval = Some(EvalMeta {
        generation,
        rev: st.session.rev(),
        level: eval.level,
        full,
        canvas: eval.canvas,
        bounds: eval.bounds,
        tiles: eval.tiles,
        empty,
    });
    Ok(())
}

/// 選択式木を評価して公開する。失敗時は古い世代の公開マスクが残って新しい式と食い違わないようクリアする（M3）。
pub(in crate::edit::editor) fn evaluate_and_publish_or_clear(
    editor: &Editor,
    st: &mut State,
    vp: &ImageViewport,
    mon: &dyn Monitor,
) -> Result<(), EditorError> {
    if let Err(e) = evaluate_and_publish(editor, st, vp, mon) {
        st.selection.eval = None;
        editor.clear_published_selection(st);
        return Err(e);
    }
    Ok(())
}

/// `MaskPaintAction` の JSON 配列を検証・復号する。
pub(super) fn parse_mask_paint_actions(
    raw: Vec<Json>,
) -> Result<Vec<MaskPaintAction>, EditorError> {
    if raw.is_empty() {
        return Err(EditorError::Invalid {
            message: "ブラシの動作がありません".into(),
            issues: Vec::new(),
        });
    }
    let mut actions = Vec::with_capacity(raw.len());
    for v in raw {
        let a: MaskPaintAction = serde_json::from_value(v).map_err(|e| EditorError::Invalid {
            message: format!("マスクブラシの引数が正しくありません：{e}"),
            issues: Vec::new(),
        })?;
        a.check().map_err(|msg| EditorError::Invalid {
            message: msg,
            issues: Vec::new(),
        })?;
        actions.push(a);
    }
    Ok(actions)
}

/// 選択範囲の操作（`edit_selection_op` の本体）。
/// `EditSession`（文書履歴・`dirty`・下書き）を一切変えず、`View`・`preview: true` の仮評価だけを独立 `selection_latest` で間引く。
/// 確定操作は古いプレビューを止めつつ自身は `editor.cancel` で完走し、後続の `View` やプレビューで確定状態が失われないようにする（C3）。
pub fn selection_op(
    env: &EditorEnv<'_>,
    session: &str,
    op: SelectionOp,
    vp: &ImageViewport,
) -> Result<SelectionOpOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let supersedeable = op.is_supersedeable();
    let ticket = editor.selection_latest.issue(editor.cancel.clone());
    editor.selection_latest.supersede(ticket.generation());
    let (res, evicted_pins) = {
        let mut guard = editor.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        let res = selection_op_locked(&editor, st, op, vp, supersedeable, &ticket);
        let evicted = super::super::sync_ml_pins(st);
        (res, evicted)
    };
    super::super::drop_ml_pins_outside_lock(&editor.library, evicted_pins);
    res
}

fn selection_op_locked(
    editor: &Editor,
    st: &mut State,
    op: SelectionOp,
    vp: &ImageViewport,
    supersedeable: bool,
    ticket: &kura_engine::monitor::Ticket,
) -> Result<SelectionOpOutcome, EditorError> {
    if editor.cancel.canceled() {
        return Err(EditorError::Canceled);
    }
    if supersedeable && ticket.canceled() {
        return Ok(SelectionOpOutcome::Superseded);
    }
    let mon: &dyn Monitor = if supersedeable {
        ticket
    } else {
        editor.cancel.as_ref()
    };
    let (full, full_shape) = match require_single_image(st) {
        Ok(ok) => ok,
        Err(e) => return Ok(SelectionOpOutcome::Failed(e.problem())),
    };
    let want = view_level(&full_shape, vp.scale, vp.interacting, st.pixel_art);

    // 確定済みの寸法が前回の選択範囲と異なっていれば先に自動クリア（Dim::AtMost の未確定 rev では保留）
    if matches!(image_size_status(st), ImageSizeStatus::Exact(exact_full) if st.selection.canvas.is_some_and(|prev| prev != exact_full))
    {
        auto_clear_for_size_change(editor, st);
    }

    // 1 つの網羅的 match で制御系と式木生成系を処理する（unreachable!() なし・M3）
    let (candidate, is_preview): (Option<SelectionExpr>, bool) = match op {
        SelectionOp::View => {
            if let Err(e) = evaluate_and_publish(editor, st, vp, mon) {
                return selection_err_to_outcome(editor, e);
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::CommitPreview => {
            if st.selection.sam_session.take().is_some() {
                st.selection.bump_change_seq();
            }
            if let Some(prov) = st.selection.provisional.take() {
                st.selection.bump_change_seq();
                let prev = st.selection.current.clone();
                if prev.as_ref() != Some(&prov) {
                    st.session.seal();
                    st.selection.push_selection_undo(prev.clone());
                    st.selection.push_timeline(TimelineEntry::Selection {
                        before: prev,
                        after: Some(prov.clone()),
                        canvas: full,
                    });
                    st.selection.current = Some(prov);
                }
                // 直前に同じレベルで評価済みなら再評価せずそのまま確定できる
                if st
                    .selection
                    .eval
                    .as_ref()
                    .is_none_or(|ev| ev.level != want || ev.full != full)
                    && let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon)
                {
                    return selection_err_to_outcome(editor, e);
                }
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::CancelPreview => {
            if st.selection.sam_session.take().is_some() {
                st.selection.bump_change_seq();
            }
            if st.selection.provisional.take().is_some() {
                st.selection.bump_change_seq();
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::Undo => {
            if st.selection.sam_session.take().is_some() {
                st.selection.bump_change_seq();
            }
            let had_prov = st.selection.provisional.take().is_some();
            if let Some(prev) = st.selection.undo_stack.pop_back() {
                st.selection.bump_change_seq();
                st.session.seal();
                let cur = st.selection.current.replace_with_opt(prev.clone());
                st.selection.redo_stack.push(cur.clone());
                // 統合タイムライン末尾も純粋選択なら同期して移動する
                if matches!(
                    st.selection.timeline_undo.back(),
                    Some(TimelineEntry::Selection { .. })
                ) && let Some(e) = st.selection.timeline_undo.pop_back()
                {
                    st.selection.timeline_redo.push(e);
                }
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            } else if had_prov {
                st.selection.bump_change_seq();
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::Redo => {
            if st.selection.sam_session.take().is_some() {
                st.selection.bump_change_seq();
            }
            let had_prov = st.selection.provisional.take().is_some();
            if let Some(next) = st.selection.redo_stack.pop() {
                st.selection.bump_change_seq();
                st.session.seal();
                let cur = st.selection.current.replace_with_opt(next.clone());
                if st.selection.undo_stack.len() >= SELECTION_HISTORY_MAX {
                    st.selection.undo_stack.pop_front();
                }
                st.selection.undo_stack.push_back(cur);
                if matches!(
                    st.selection.timeline_redo.last(),
                    Some(TimelineEntry::Selection { .. })
                ) && let Some(e) = st.selection.timeline_redo.pop()
                {
                    st.selection.timeline_undo.push_back(e);
                }
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            } else if had_prov {
                st.selection.bump_change_seq();
                if let Err(e) = evaluate_and_publish_or_clear(editor, st, vp, mon) {
                    return selection_err_to_outcome(editor, e);
                }
            }
            return Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
                full,
                st.session.can_undo(),
                st.session.can_redo(),
            ))));
        }
        SelectionOp::Shape {
            kind,
            rect,
            path,
            fill_rule,
            antialias,
            combine,
            preview,
        } => {
            let leaf = SelectionExpr::Shape(ShapeParams {
                kind,
                rect,
                path,
                fill_rule,
                antialias,
                format: MaskFormat::Gray8,
            });
            (
                combine_expr(st.selection.current.clone(), leaf, combine),
                preview,
            )
        }
        SelectionOp::Wand {
            at,
            tolerance,
            connectivity,
            contiguous,
            combine,
            preview,
        } => {
            let leaf = SelectionExpr::Wand(WandParams {
                at,
                tolerance,
                connectivity,
                contiguous,
                format: MaskFormat::Gray8,
            });
            (
                combine_expr(st.selection.current.clone(), leaf, combine),
                preview,
            )
        }
        SelectionOp::ColorRange {
            color,
            tolerance,
            softness,
            combine,
            preview,
        } => {
            let leaf = SelectionExpr::ColorRange(ColorRangeParams {
                color,
                tolerance,
                softness,
                format: MaskFormat::Gray8,
            });
            (
                combine_expr(st.selection.current.clone(), leaf, combine),
                preview,
            )
        }
        SelectionOp::Paint { actions: raw } => {
            let actions = match parse_mask_paint_actions(raw) {
                Ok(a) => a,
                Err(e) => return Ok(SelectionOpOutcome::Failed(e.problem())),
            };
            let next = match st.selection.current.clone() {
                Some(SelectionExpr::Paint {
                    base,
                    actions: mut existing,
                }) => {
                    existing.extend(actions);
                    Some(SelectionExpr::Paint {
                        base,
                        actions: existing,
                    })
                }
                Some(other) => Some(SelectionExpr::Paint {
                    base: Some(Box::new(other)),
                    actions,
                }),
                None => {
                    // 空選択への減算ストロークのみなら空のまま（無意味なノードを追加しない）
                    if actions.iter().all(|a| a.mode == MaskPaintMode::Subtract) {
                        None
                    } else {
                        Some(SelectionExpr::Paint {
                            base: None,
                            actions,
                        })
                    }
                }
            };
            (next, false)
        }
        SelectionOp::Refine {
            morph,
            feather,
            invert,
            preview,
        } => {
            if !(-100..=100).contains(&morph)
                || !feather.is_finite()
                || !(0.0..=250.0).contains(&feather)
            {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "選択範囲の整え引数が範囲の外です".into(),
                    issues: Vec::new(),
                }));
            }
            let Some(cur) = st.selection.current.clone() else {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "整える選択範囲がありません".into(),
                    issues: Vec::new(),
                }));
            };
            let base = match cur {
                SelectionExpr::Refine { base, .. } => *base,
                other => other,
            };
            let next = if morph == 0 && feather <= 0.0 && !invert {
                Some(base)
            } else {
                Some(SelectionExpr::Refine {
                    base: Box::new(base),
                    morph,
                    feather,
                    invert,
                })
            };
            (next, preview)
        }
        SelectionOp::Transform {
            corners,
            filter,
            preview,
        } => {
            let Some(cur) = st.selection.current.clone() else {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "変形する選択範囲がありません".into(),
                    issues: Vec::new(),
                }));
            };
            let params = TransformParams {
                corners,
                canvas: TransformCanvas::Keep,
                outside: OutsideFill::Mask,
                filter,
                preview_bounds: None,
            };
            let next = if kura_engine::ops::image::transform::is_identity(&params) {
                Some(cur)
            } else {
                Some(SelectionExpr::Transform {
                    base: Box::new(cur),
                    params,
                })
            };
            (next, preview)
        }
        SelectionOp::Warp {
            cols,
            rows,
            points,
            filter,
            preview,
        } => {
            let Some(cur) = st.selection.current.clone() else {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::Invalid,
                    message: "変形する選択範囲がありません".into(),
                    issues: Vec::new(),
                }));
            };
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
            let next = if kura_engine::ops::image::warp::is_identity(&params) {
                Some(cur)
            } else {
                Some(SelectionExpr::Warp {
                    base: Box::new(cur),
                    params,
                })
            };
            (next, preview)
        }
        SelectionOp::SelectAll => {
            let (Some(fw), Some(fh)) = (full.0.checked_mul(256), full.1.checked_mul(256)) else {
                return Ok(SelectionOpOutcome::Failed(Problem {
                    code: ProblemCode::TooLarge,
                    message: "画像が大きすぎます".into(),
                    issues: Vec::new(),
                }));
            };
            let leaf = SelectionExpr::Shape(ShapeParams {
                kind: ShapeKind::Rect,
                rect: FixedRect {
                    x: 0,
                    y: 0,
                    w: fw,
                    h: fh,
                },
                path: Vec::new(),
                fill_rule: FillRule::Nonzero,
                antialias: false,
                format: MaskFormat::Gray8,
            });
            (Some(leaf), false)
        }
        SelectionOp::Invert => {
            let next = match st.selection.current.clone() {
                None => {
                    let (Some(fw), Some(fh)) = (full.0.checked_mul(256), full.1.checked_mul(256))
                    else {
                        return Ok(SelectionOpOutcome::Failed(Problem {
                            code: ProblemCode::TooLarge,
                            message: "画像が大きすぎます".into(),
                            issues: Vec::new(),
                        }));
                    };
                    Some(SelectionExpr::Shape(ShapeParams {
                        kind: ShapeKind::Rect,
                        rect: FixedRect {
                            x: 0,
                            y: 0,
                            w: fw,
                            h: fh,
                        },
                        path: Vec::new(),
                        fill_rule: FillRule::Nonzero,
                        antialias: false,
                        format: MaskFormat::Gray8,
                    }))
                }
                Some(SelectionExpr::Refine {
                    base,
                    morph,
                    feather,
                    invert,
                }) => {
                    let flipped = !invert;
                    if morph == 0 && feather <= 0.0 && !flipped {
                        Some(*base)
                    } else {
                        Some(SelectionExpr::Refine {
                            base,
                            morph,
                            feather,
                            invert: flipped,
                        })
                    }
                }
                Some(other) => Some(SelectionExpr::Refine {
                    base: Box::new(other),
                    morph: 0,
                    feather: 0.0,
                    invert: true,
                }),
            };
            (next, false)
        }
        SelectionOp::Clear => (None, false),
        SelectionOp::LoadFromNode { node, combine } => {
            let loaded = match extract_selection_from_node(st, node) {
                Ok(e) => e,
                Err(e) => return Ok(SelectionOpOutcome::Failed(e.problem())),
            };
            (
                combine_expr(st.selection.current.clone(), loaded, combine),
                false,
            )
        }
    };

    // 候補を先に評価（コンパイル・検証・描画）。失敗・中断時は状態を一切変更しない
    let eval_res = match &candidate {
        Some(expr) => match evaluate_selection_expr(editor, st, expr, full, want, mon) {
            Ok(v) => Some(v),
            Err(e) => return selection_err_to_outcome(editor, e),
        },
        None => None,
    };

    if st.selection.sam_session.take().is_some() {
        st.selection.bump_change_seq();
    }
    if is_preview {
        if st.selection.provisional != candidate {
            st.selection.bump_change_seq();
        }
        st.selection.provisional = candidate;
    } else {
        let had_prov = st.selection.provisional.take().is_some();
        let prev = st.selection.current.clone();
        if prev != candidate {
            st.selection.bump_change_seq();
            st.session.seal();
            st.selection.push_selection_undo(prev.clone());
            st.selection.push_timeline(TimelineEntry::Selection {
                before: prev,
                after: candidate.clone(),
                canvas: full,
            });
            st.selection.current = candidate;
        } else if had_prov {
            st.selection.bump_change_seq();
        }
    }

    match eval_res {
        Some(eval) => {
            let generation = st.selection.alloc_gen();
            let empty = eval.tiles.is_empty();
            editor.publish_selection(
                st,
                PublishedSelection {
                    generation,
                    level: eval.level,
                    value: eval.value,
                },
            );
            st.selection.canvas = Some(full);
            st.selection.eval = Some(EvalMeta {
                generation,
                rev: st.session.rev(),
                level: eval.level,
                full,
                canvas: eval.canvas,
                bounds: eval.bounds,
                tiles: eval.tiles,
                empty,
            });
        }
        None => {
            st.selection.eval = None;
            st.selection.canvas = None;
            editor.clear_published_selection(st);
        }
    }

    Ok(SelectionOpOutcome::Shown(Box::new(st.selection.summary(
        full,
        st.session.can_undo(),
        st.session.can_redo(),
    ))))
}

/// 固定素材マスク `hash`（`fixed_pool` に読込済み）を現在の画面選択範囲へ `combine` モードで合成し、
/// 選択履歴・統合タイムライン・公開タイルを更新する（M26 段 3 `edit_ml_select` 専用）。
pub(in crate::edit::editor) fn apply_fixed_mask_selection(
    editor: &Editor,
    st: &mut State,
    hash: Digest,
    combine: SelectionCombineMode,
    vp: &ImageViewport,
    mon: &dyn Monitor,
) -> Result<SelectionSummary, EditorError> {
    st.selection.sam_session = None;
    let base_expr = st.selection.current.clone();
    apply_fixed_mask_selection_from_base(editor, st, base_expr, hash, combine, vp, mon)
}

/// 基準選択式 `base_expr`（`S0`）に対して固定素材マスク `hash` を `combine` モードで合成し、
/// 選択履歴・統合タイムライン・公開タイルを更新する（M32b-3 H1：SAM 2.1 の複数クリック絞り込み用）。
pub(in crate::edit::editor) fn apply_fixed_mask_selection_from_base(
    editor: &Editor,
    st: &mut State,
    base_expr: Option<SelectionExpr>,
    hash: Digest,
    combine: SelectionCombineMode,
    vp: &ImageViewport,
    mon: &dyn Monitor,
) -> Result<SelectionSummary, EditorError> {
    let (full, full_shape) = require_single_image(st)?;
    let want = view_level(&full_shape, vp.scale, vp.interacting, st.pixel_art);
    if matches!(image_size_status(st), ImageSizeStatus::Exact(exact_full) if st.selection.canvas.is_some_and(|prev| prev != exact_full))
    {
        auto_clear_for_size_change(editor, st);
    }
    let leaf = SelectionExpr::FixedMask { hash };
    let candidate = combine_expr(base_expr, leaf, combine);
    commit_selection_expr(editor, st, candidate, full, want, mon)
}

/// 任意の選択式 `target`（`S0` 復元用、`None` なら選択解除）を評価・確定して公開タイルと履歴を更新する（M32b-3 H1）。
pub(in crate::edit::editor) fn restore_selection_expr(
    editor: &Editor,
    st: &mut State,
    target: Option<SelectionExpr>,
    vp: &ImageViewport,
    mon: &dyn Monitor,
) -> Result<SelectionSummary, EditorError> {
    let (full, full_shape) = require_single_image(st)?;
    let want = view_level(&full_shape, vp.scale, vp.interacting, st.pixel_art);
    if matches!(image_size_status(st), ImageSizeStatus::Exact(exact_full) if st.selection.canvas.is_some_and(|prev| prev != exact_full))
    {
        auto_clear_for_size_change(editor, st);
    }
    commit_selection_expr(editor, st, target, full, want, mon)
}

fn commit_selection_expr(
    editor: &Editor,
    st: &mut State,
    candidate: Option<SelectionExpr>,
    full: (u64, u64),
    want: u8,
    mon: &dyn Monitor,
) -> Result<SelectionSummary, EditorError> {
    let eval_res = match &candidate {
        Some(expr) => Some(evaluate_selection_expr(editor, st, expr, full, want, mon)?),
        None => None,
    };

    let had_prov = st.selection.provisional.take().is_some();
    let prev = st.selection.current.clone();
    if prev != candidate {
        st.selection.bump_change_seq();
        st.session.seal();
        st.selection.push_selection_undo(prev.clone());
        st.selection.push_timeline(TimelineEntry::Selection {
            before: prev,
            after: candidate.clone(),
            canvas: full,
        });
        st.selection.current = candidate;
    } else if had_prov {
        st.selection.bump_change_seq();
    }

    match eval_res {
        Some(eval) => {
            let generation = st.selection.alloc_gen();
            let empty = eval.tiles.is_empty();
            editor.publish_selection(
                st,
                PublishedSelection {
                    generation,
                    level: eval.level,
                    value: eval.value,
                },
            );
            st.selection.canvas = Some(full);
            st.selection.eval = Some(EvalMeta {
                generation,
                rev: st.session.rev(),
                level: eval.level,
                full,
                canvas: eval.canvas,
                bounds: eval.bounds,
                tiles: eval.tiles,
                empty,
            });
        }
        None => {
            st.selection.eval = None;
            st.selection.canvas = None;
            editor.clear_published_selection(st);
        }
    }

    Ok(st
        .selection
        .summary(full, st.session.can_undo(), st.session.can_redo()))
}

fn selection_err_to_outcome(
    editor: &Editor,
    e: EditorError,
) -> Result<SelectionOpOutcome, EditorError> {
    if matches!(e, EditorError::Canceled) {
        if editor.cancel.canceled() {
            Err(EditorError::Canceled)
        } else {
            Ok(SelectionOpOutcome::Superseded)
        }
    } else {
        Ok(SelectionOpOutcome::Failed(e.problem()))
    }
}

/// 補助トレイト：`Option<T>` を別の `Option<T>` で差し替えて前の値を返す。
trait ReplaceOpt<T> {
    fn replace_with_opt(&mut self, next: Option<T>) -> Option<T>;
}

impl<T> ReplaceOpt<T> for Option<T> {
    fn replace_with_opt(&mut self, next: Option<T>) -> Option<T> {
        std::mem::replace(self, next)
    }
}
