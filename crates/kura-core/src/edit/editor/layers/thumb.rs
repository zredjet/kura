//! レイヤーサムネイル配信（`edit_layer_thumb`＋`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`。
//! M22 段 2。docs/editing.md §22.3）。
//!
//! 既存の `edit_mask_view`（M21 段 4）と同じ lock-free 公開・32 MiB 予算 LRU・`relieve` 優先解放設計に従い、
//! 長辺 96 px 目標の最粗プレビューレベルでレイヤーのブランチ出力を描いて RGBA8 タイルで配る。

use std::time::Instant;

use kura_engine::doc::{NodeId, PortRef};
use kura_engine::ops::layer::blend::{BlendParams, LayerComposite};
use kura_engine::render::area::AreaRequest;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, PartialValue, VIEW_TILE};
use kura_engine::shape::Dim;
use kura_engine::value::PixelFormat;
use kura_engine::{EngineError, Monitor, Shape};

use crate::edit::editor::histogram::{
    SeamLastGuard, coarse_level_for_long_edge, compile_port_plan, plan_inputs,
};
use crate::edit::editor::view::{DisplayColorSpace, display_color_space_with_working, shape_size};
use crate::edit::editor::{EditorEnv, EditorError, Problem, ProblemCode, editor_of, settle};
use crate::library::hex;

/// レイヤーサムネイルの目標長辺（px。右パネル `32×24px` ＠ Retina 2x〜3x を十分に覆う最も粗いレベル）。
pub const LAYER_THUMB_LONG_EDGE: u32 = 96;

/// 公開レイヤーサムネイル LRU の最大件数。
pub const PUBLISHED_LAYER_THUMB_LRU: usize = 64;
/// 公開レイヤーサムネイル LRU の合計バイト上限（対話予算計上・`relieve()` 優先解放対象）。
pub const PUBLISHED_LAYER_THUMB_MAX_BYTES: u64 = 32 * 1024 * 1024;

/// `Editor::published.layer_thumbs` に保持する公開済みレイヤーサムネイル。
pub(in crate::edit::editor) struct PublishedLayerThumb {
    pub(in crate::edit::editor) key: String,
    pub(in crate::edit::editor) node: NodeId,
    pub(in crate::edit::editor) level: u8,
    pub(in crate::edit::editor) bytes: u64,
    pub(in crate::edit::editor) value: PartialValue,
}

/// `edit_layer_thumb` が返すサムネイル情報（`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`）。
#[derive(Debug, Clone, PartialEq)]
pub struct LayerThumbInfo {
    /// 出力指紋の先頭 8 バイトの小文字 16 進（16 文字・immutable キー）。
    pub key: String,
    /// 描いた時点の文書の rev。
    pub rev: u64,
    /// 対象レイヤーの代表ノード ID。
    pub node: NodeId,
    /// 選んだプレビューレベル（0〜3）。
    pub level: u8,
    /// 等倍のブランチ出力の大きさ。
    pub full: (u64, u64),
    /// レベルのキャンバスの大きさ。
    pub canvas: (u64, u64),
    /// タイルの 1 辺（256）。
    pub tile: u32,
    /// 非透明（描画すべき）タイルの `[tx, ty]` 一覧。空なら完全透明（タイル取得不要）。
    pub tiles: Vec<[u32; 2]>,
    /// 全面透明（`tiles.is_empty()`）。
    pub empty: bool,
    /// 表示色空間（Display P3 のとき `DisplayP3`、ほかは `Srgb`）。
    pub color_space: DisplayColorSpace,
    /// 描くのにかかった時間（ミリ秒）。
    pub ms: f64,
}

/// `edit_layer_thumb` の結果。
#[derive(Debug, Clone, PartialEq)]
pub enum LayerThumbOutcome {
    Shown(Box<LayerThumbInfo>),
    Superseded,
    Failed(Problem),
}

/// 値 `value` の非透明タイル一覧をスキャンする。
/// アルファなし形式（`Rgb*` / `Gray*`）の `Tile::Zero` は不透明黒 `[0, 0, 0, 255]` のためスキップしない。
fn scan_layer_tiles(value: &PartialValue) -> Vec<[u32; 2]> {
    let Some(rect) = value.frame_rect(0) else {
        return Vec::new();
    };
    let Some(valid) = value.valid(0) else {
        return Vec::new();
    };
    let fmt = value.format().unwrap_or(PixelFormat::Rgba8);
    let zero_is_transparent = match fmt {
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {
            true
        }
        PixelFormat::Indexed8 => value
            .palette()
            .and_then(|p| p.colors.first())
            .is_some_and(|c| c[3] == 0),
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => false,
    };
    let cols = rect.w.div_ceil(VIEW_TILE);
    let rows = rect.h.div_ceil(VIEW_TILE);
    let mut out = Vec::new();
    for ty in 0..rows {
        for tx in 0..cols {
            if !valid.contains(tx, ty) {
                continue;
            }
            if zero_is_transparent && value.is_zero_tile(0, tx, ty) {
                continue;
            }
            if !zero_is_transparent {
                out.push([tx, ty]);
                continue;
            }
            if tile_has_nonzero_alpha(value, tx, ty, fmt) {
                out.push([tx, ty]);
            }
        }
    }
    out
}

fn tile_has_nonzero_alpha(value: &PartialValue, tx: u32, ty: u32, fmt: PixelFormat) -> bool {
    let Ok(bytes) = value.tile(0, tx, ty) else {
        return false;
    };
    match fmt {
        PixelFormat::Rgba8 => bytes.as_chunks::<4>().0.iter().any(|px| px[3] != 0),
        PixelFormat::Rgba16 => bytes
            .as_chunks::<8>()
            .0
            .iter()
            .any(|px| px[6] != 0 || px[7] != 0),
        PixelFormat::GrayA8 => bytes.as_chunks::<2>().0.iter().any(|px| px[1] != 0),
        PixelFormat::GrayA16 => bytes
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[2] != 0 || px[3] != 0),
        PixelFormat::Indexed8 => {
            let Some(pal) = value.palette() else {
                return true;
            };
            bytes
                .iter()
                .any(|&i| pal.colors.get(usize::from(i)).is_some_and(|c| c[3] != 0))
        }
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => true,
    }
}

/// 指定レイヤー `node` のサムネイルを長辺 96 px 目標の最も粗いレベルで評価して公開する（`edit_layer_thumb` の本体）。
/// 複数行の並列サムネイル要求を潰さないよう `layer_thumb_latest` で間引かず `cancel` のみ監視する。
pub fn layer_thumb(
    env: &EditorEnv<'_>,
    session: &str,
    node: NodeId,
) -> Result<LayerThumbOutcome, EditorError> {
    let editor = editor_of(env, session)?;
    let ticket = editor.layer_thumb_latest.issue(editor.cancel.clone());
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if ticket.canceled() {
        return Err(EditorError::Canceled);
    }
    if st.plan_rev != st.session.rev() {
        return Ok(LayerThumbOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        }));
    }
    let started = Instant::now();
    let snap = st.session.current().clone();
    let Some(n) = snap.nodes().find(|n| n.id == node) else {
        return Ok(LayerThumbOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: format!("レイヤーノード {} が見つかりません", node.0),
            issues: Vec::new(),
        }));
    };

    // layer.blend（非 PassThrough）はそのレイヤー自身のブランチ出力（inputs[1]）を描き、
    // 通過グループ・単独ノードはその出力（通過グループは inputs[1] = グループ末尾）を描く。
    let target_port = if n.op == "layer.blend" {
        let params_val = match n.params {
            kura_engine::session::ParamsView::Json(v) => v,
            kura_engine::session::ParamsView::Log { shell, .. } => shell,
        };
        let is_mix = serde_json::from_value::<BlendParams>(params_val.clone())
            .is_ok_and(|bp| bp.composite == LayerComposite::Mix);
        if is_mix {
            n.inputs
                .get(1)
                .copied()
                .unwrap_or(PortRef::Node { id: node })
        } else {
            match n.inputs.get(1).copied() {
                Some(p) => p,
                None => {
                    return Ok(LayerThumbOutcome::Failed(Problem {
                        code: ProblemCode::Invalid,
                        message: format!("レイヤーノード {} のブランチ入力がありません", node.0),
                        issues: Vec::new(),
                    }));
                }
            }
        }
    } else {
        PortRef::Node { id: node }
    };

    let thumb_plan = match compile_port_plan(&editor, st, &snap, target_port) {
        Ok(p) => p,
        Err(e) => {
            return Ok(LayerThumbOutcome::Failed(
                EditorError::from_engine("レイヤーサムネイルの計画を作れません", e).problem(),
            ));
        }
    };
    let Some(full_shape) = thumb_plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
    else {
        return Ok(LayerThumbOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "レイヤーサムネイルの出力がありません".into(),
            issues: Vec::new(),
        }));
    };
    if !matches!(full_shape, Shape::Image { .. }) {
        return Ok(LayerThumbOutcome::Failed(Problem {
            code: ProblemCode::Invalid,
            message: "レイヤーサムネイルは 1 枚の画像にだけ使えます".into(),
            issues: Vec::new(),
        }));
    }

    // Dim::AtMost（text.render ブランチ）は上界ではなく実寸からサムネイルのレベル・等倍寸法を決定する（M25 段 4）
    let limits = editor.runtime.preview(|e| e.limits().clone());
    let resolved_full_shape = match full_shape {
        Shape::Image {
            w: Dim::Exact(_),
            h: Dim::Exact(_),
            ..
        } => full_shape,
        _ => {
            let g_now = snap.to_graph();
            super::tree::resolve_port_image_dims_and_fmt(
                &g_now,
                &st.plan,
                &st.shapes,
                &st.inputs,
                &limits,
                target_port,
            )
            .map(|(rw, rh, fmt)| Shape::Image {
                w: Dim::Exact(rw),
                h: Dim::Exact(rh),
                fmt,
            })
            .unwrap_or(full_shape)
        }
    };

    let want = coarse_level_for_long_edge(&resolved_full_shape, LAYER_THUMB_LONG_EDGE);
    let lp = match editor.runtime.preview(|e| e.plan_level(&thumb_plan, want)) {
        Ok(lp) => lp,
        Err(e) => {
            return Ok(LayerThumbOutcome::Failed(
                EditorError::from_engine("レイヤーサムネイルのレベルの計画を作れません", e)
                    .problem(),
            ));
        }
    };
    let level = lp.plan.level();
    let lp_inputs = plan_inputs(&lp.plan, &st.inputs);
    let fps = match editor
        .runtime
        .preview(|e| e.fingerprints(&lp.plan, &lp_inputs))
    {
        Ok(fps) => fps,
        Err(e) => {
            return Ok(LayerThumbOutcome::Failed(
                EditorError::from_engine("レイヤーサムネイルの指紋を求められません", e).problem(),
            ));
        }
    };
    let Some(out_fp) = fps
        .outputs
        .iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, fp)| *fp)
    else {
        return Ok(LayerThumbOutcome::Failed(Problem {
            code: ProblemCode::Failed,
            message: "レイヤーサムネイルの出力指紋がありません".into(),
            issues: Vec::new(),
        }));
    };
    let key = hex(&out_fp.0.0[..8]);
    let full = shape_size(&resolved_full_shape);

    // 同じ (key, level) が公開 LRU にあれば再描画せず即返す
    let wcs = st.session.current().working_color_space();
    if let Some(cached) = editor.published_layer_thumb_value(&key, level) {
        let canvas = shape_size(&cached.shape());
        let icc = cached.image_meta().and_then(|m| m.icc.as_deref());
        let color_space =
            display_color_space_with_working(cached.format(), icc.map(Vec::as_slice), wcs);
        let tiles = scan_layer_tiles(&cached);
        return Ok(LayerThumbOutcome::Shown(Box::new(LayerThumbInfo {
            key,
            rev: st.session.rev().0,
            node,
            level,
            full,
            canvas,
            tile: VIEW_TILE,
            empty: tiles.is_empty(),
            tiles,
            color_space,
            ms: started.elapsed().as_secs_f64() * 1000.0,
        })));
    }

    let spec = EstimateSpec::new(0).all_inputs(&lp.plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &lp.plan,
        spec.clone(),
        &lp_inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        let problem = editor.admit_problem(&lp.plan, spec, st, e);
        settle(st);
        return Ok(LayerThumbOutcome::Failed(problem));
    }
    let req = AreaRequest {
        output: st.output,
        area: Area::All,
    };
    let seams = lp.plan.seam_node_ids();
    let rendered = {
        let guard = SeamLastGuard::new(&mut st.cache, &seams);
        editor
            .runtime
            .preview(|e| e.render_area(&lp.plan, &lp_inputs, guard.cache, &req, None, &ticket))
    };
    settle(st);
    match rendered {
        Ok(ar) => {
            let canvas = shape_size(&ar.value.shape());
            let icc = ar.value.image_meta().and_then(|m| m.icc.as_deref());
            let color_space =
                display_color_space_with_working(ar.value.format(), icc.map(Vec::as_slice), wcs);
            let tiles = scan_layer_tiles(&ar.value);
            let bytes = ar.value.resident_bytes();
            editor.publish_layer_thumb(
                st,
                PublishedLayerThumb {
                    key: key.clone(),
                    node,
                    level,
                    bytes,
                    value: ar.value,
                },
            );
            Ok(LayerThumbOutcome::Shown(Box::new(LayerThumbInfo {
                key,
                rev: st.session.rev().0,
                node,
                level,
                full,
                canvas,
                tile: VIEW_TILE,
                empty: tiles.is_empty(),
                tiles,
                color_space,
                ms: started.elapsed().as_secs_f64() * 1000.0,
            })))
        }
        Err(e) if matches!(e.root(), EngineError::Canceled) => Err(EditorError::Canceled),
        Err(e) => Ok(LayerThumbOutcome::Failed(
            EditorError::from_engine("レイヤーサムネイルを描けません", e).problem(),
        )),
    }
}
