//! `image.transform` v1：自由変形（拡大縮小・回転・傾け・遠近。M24 段 1。docs/editing.md §24.1）。
//!
//! - 入力矩形 `[0, W] × [0, H]` の 4 隅（左上・右上・右下・左下）を正規化座標 `corners: [[f64; 2]; 4]` へ
//!   写像する閉形式ホモグラフィを純 IEEE-754 `f64` 四則のみで算出し、`imaging::warp` の共有線形光畳み込みカーネルで描く。
//! - 厳密凸四角形（鏡像反転を含む、全辺長 `≥ 1e-4`・連続外積同符号かつ絶対値 `> 1e-7`・座標 `[-4.0, 5.0]`）のみ受理し、
//!   凹・自己交差・3 点共線・極小面積は `infer` で事前拒否する。
//! - 重心符号正規化（$w_c > 0$）後の消失線裏側（$w \le 10^{-6} \cdot w_c$）は `outside: clamp` を含めて一律
//!   `[0, ..., 0]` とし、虚像・`NaN`・無限遠暴走を完全に防ぐ。
//! - `outside: mask` は `Gray8` / `Gray16` 入力専用：出力形式を `GrayA*` へ昇格せず維持し、sRGB 伝達関数を通さず
//!   直接線形カバレッジ補間する（`ColorSpaceAssumed` 警告も出さない）。
//! - 隠し引数 `previewBounds: Option<IRect>`（`Preview::Scaled` 用）：レベル `k ≥ 1` で等倍の `expand` 出力矩形を
//!   `scale_point`＋`scale_len` で引き渡し、`layer.blend::preview_params` と丸め規則を揃えてガタつきを抑える。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::{IPoint, IRect, Size, coord_ok};
use crate::imaging::pixels::with_alpha;
use crate::imaging::resample::smooth_format;
use crate::imaging::warp::{
    Homography, OutsideFill, TransformCanvas, UNIT_QUAD, WarpFilter, homography_work_bytes,
    is_mask_format, validate_quad, warp_homography_raster,
};
use crate::mapping::{SpaceMap, TimeMap};
use crate::math;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::util::{bad_param, image_of, param_issue, warn_assumed_linear};
use crate::render::preview::{Preview, scale_len, scale_point};
use crate::render::region::{
    Area, FrameTiles, Reach, Tiles, base_image, exact_image_size, pick_of,
};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Image, PixelFormat, Raster, Value};

/// `image.transform` の正規化 4 隅の許容下限。
pub const TRANSFORM_COORD_MIN: f64 = -4.0;
/// `image.transform` の正規化 4 隅の許容上限。
pub const TRANSFORM_COORD_MAX: f64 = 5.0;

/// 自由変形の引数（docs/editing.md §24.1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TransformParams {
    /// 変形後の 4 隅の正規化座標（`TL, TR, BR, BL`。既定は単位正方形）。
    pub corners: [[f64; 2]; 4],
    /// キャンバスの決め方（既定 `expand`）。
    pub canvas: TransformCanvas,
    /// 外側領域の扱い（既定 `transparent`）。
    pub outside: OutsideFill,
    /// 補間フィルタ（既定 `lanczos3`）。
    pub filter: WarpFilter,
    /// プレビューレベル用の出力矩形（原点＋大きさ。画面には出さない。既定 `null`）。
    #[serde(rename = "previewBounds")]
    pub preview_bounds: Option<IRect>,
}

impl Default for TransformParams {
    fn default() -> Self {
        Self {
            corners: UNIT_QUAD,
            canvas: TransformCanvas::Expand,
            outside: OutsideFill::Transparent,
            filter: WarpFilter::Lanczos3,
            preview_bounds: None,
        }
    }
}

impl OpParams for TransformParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec("corners", ParamKind::Quad, Unit::None, json!(UNIT_QUAD)),
                spec(
                    "canvas",
                    ParamKind::Enum {
                        values: &["expand", "keep"],
                    },
                    Unit::None,
                    json!("expand"),
                ),
                spec(
                    "outside",
                    ParamKind::Enum {
                        values: &["transparent", "clamp", "mask"],
                    },
                    Unit::None,
                    json!("transparent"),
                ),
                spec(
                    "filter",
                    ParamKind::Enum {
                        values: &["nearest", "bilinear", "lanczos3"],
                    },
                    Unit::None,
                    json!("lanczos3"),
                ),
                spec("previewBounds", ParamKind::Rect, Unit::Px, json!(null))
                    .source()
                    .advanced()
                    .hidden(),
            ],
        }
    }
}

/// 自由変形（`image.transform` v1）。
pub struct Transform;

/// 完全恒等（入力を形式・タイルともそのまま返す）となる引数か。
pub fn is_identity(p: &TransformParams) -> bool {
    p.corners == UNIT_QUAD && p.preview_bounds.is_none()
}

/// 推論・実行の出力画素形式。
fn out_format(p: &TransformParams, fmt: PixelFormat) -> PixelFormat {
    if is_identity(p) {
        return fmt;
    }
    match p.outside {
        OutsideFill::Transparent => with_alpha(smooth_format(fmt)),
        OutsideFill::Clamp => smooth_format(fmt),
        OutsideFill::Mask => fmt,
    }
}

/// `previewBounds` の明示指定を検証する（docs/editing.md §24.1）。
pub(crate) fn check_preview_bounds(bounds: Option<IRect>, max_dim: u64) -> Result<(), Issues> {
    let Some(r) = bounds else {
        return Ok(());
    };
    if r.w == 0 || r.h == 0 {
        return Err(param_issue(
            "previewBounds",
            IssueCode::OutOfRange,
            "previewBounds の幅と高さは 1 以上にします",
        ));
    }
    if u64::from(r.w) > max_dim || u64::from(r.h) > max_dim {
        return Err(param_issue(
            "previewBounds",
            IssueCode::TooLarge,
            "出力が大きすぎます",
        ));
    }
    let max_d = i64::try_from(max_dim).unwrap_or(i64::MAX);
    let min_xy = -4i64.saturating_mul(max_d);
    let max_xy = 5i64.saturating_mul(max_d);
    if !coord_ok(r.x)
        || !coord_ok(r.y)
        || r.x < min_xy
        || r.x > max_xy
        || r.y < min_xy
        || r.y > max_xy
        || r.x.checked_add(i64::from(r.w)).is_none()
        || r.y.checked_add(i64::from(r.h)).is_none()
    {
        return Err(param_issue(
            "previewBounds",
            IssueCode::OutOfRange,
            "previewBounds の位置が範囲の外です",
        ));
    }
    Ok(())
}

/// 引数と入力形式の基本検証。
fn check_params(p: &TransformParams, fmt: PixelFormat, max_dim: u64) -> Result<(), Issues> {
    if p.outside == OutsideFill::Mask && !is_mask_format(fmt) {
        return Err(Issues::one(Issue::error(
            IssueCode::BadInput,
            "outside: mask は Gray8 / Gray16 入力専用です",
        )));
    }
    validate_quad(
        &p.corners,
        TRANSFORM_COORD_MIN,
        TRANSFORM_COORD_MAX,
        "corners",
    )?;
    check_preview_bounds(p.preview_bounds, max_dim)?;
    Ok(())
}

/// 確定した入力寸法 `(iw, ih)` に対する出力原点 `(x0, y0)` と出力寸法 `(ow, oh)` を算出する。
pub fn output_bounds_exact(p: &TransformParams, iw: u64, ih: u64) -> (i64, i64, u64, u64) {
    if let Some(r) = p.preview_bounds {
        return (r.x, r.y, u64::from(r.w), u64::from(r.h));
    }
    if p.canvas == TransformCanvas::Keep || iw == 0 || ih == 0 {
        return (0, 0, iw.max(1), ih.max(1));
    }
    let (wf, hf) = (iw as f64, ih as f64);
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &[cx, cy] in &p.corners {
        let px = cx * wf;
        let py = cy * hf;
        min_x = math::min(min_x, px);
        max_x = math::max(max_x, px);
        min_y = math::min(min_y, py);
        max_y = math::max(max_y, py);
    }
    if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
        return (0, 0, u64::MAX, u64::MAX);
    }
    let x0 = min_x.floor() as i64;
    let y0 = min_y.floor() as i64;
    let x1 = max_x.ceil() as i64;
    let y1 = max_y.ceil() as i64;
    let ow = x1.saturating_sub(x0).max(1) as u64;
    let oh = y1.saturating_sub(y0).max(1) as u64;
    (x0, y0, ow, oh)
}

/// 確定寸法に対するホモグラフィと出力矩形を構築する。
fn build_homography(
    p: &TransformParams,
    iw: u64,
    ih: u64,
) -> Option<(Homography, i64, i64, u64, u64)> {
    let (x0, y0, ow, oh) = output_bounds_exact(p, iw, ih);
    let (iw_f, ih_f) = (iw as f64, ih as f64);
    let (x0_f, y0_f) = (x0 as f64, y0 as f64);
    let q = [
        [p.corners[0][0] * iw_f - x0_f, p.corners[0][1] * ih_f - y0_f],
        [p.corners[1][0] * iw_f - x0_f, p.corners[1][1] * ih_f - y0_f],
        [p.corners[2][0] * iw_f - x0_f, p.corners[2][1] * ih_f - y0_f],
        [p.corners[3][0] * iw_f - x0_f, p.corners[3][1] * ih_f - y0_f],
    ];
    let homog = Homography::from_forward_quad(&q, iw_f, ih_f)?;
    Some((homog, x0, y0, ow, oh))
}

/// 出力の `Dim` を推論する（`Dim::AtMost` 入力時は常に実出力を包含する保守的上界を返す）。
fn infer_dims(p: &TransformParams, w: Dim, h: Dim, max_dim: u64) -> (Dim, Dim) {
    if let Some(r) = p.preview_bounds {
        return (Dim::Exact(u64::from(r.w)), Dim::Exact(u64::from(r.h)));
    }
    if let (Some(iw), Some(ih)) = (w.exact(), h.exact()) {
        let (_, _, ow, oh) = output_bounds_exact(p, iw, ih);
        return (Dim::Exact(ow), Dim::Exact(oh));
    }
    match p.canvas {
        TransformCanvas::Keep => (w, h),
        TransformCanvas::Expand => {
            let cap = max_dim.max(1);
            let mut min_cx = f64::INFINITY;
            let mut max_cx = f64::NEG_INFINITY;
            let mut min_cy = f64::INFINITY;
            let mut max_cy = f64::NEG_INFINITY;
            for &[cx, cy] in &p.corners {
                min_cx = math::min(min_cx, cx);
                max_cx = math::max(max_cx, cx);
                min_cy = math::min(min_cy, cy);
                max_cy = math::max(max_cy, cy);
            }
            let span_x = math::max(0.0, max_cx - min_cx);
            let span_y = math::max(0.0, max_cy - min_cy);
            // 任意の W <= w_max に対し ceil(max*W) - floor(min*W) <= ceil((max - min) * w_max) + 1
            let ew_f = (span_x * (w.max() as f64)).ceil();
            let eh_f = (span_y * (h.max() as f64)).ceil();
            let ew = if ew_f.is_finite() && ew_f < u64::MAX as f64 {
                (ew_f as u64).saturating_add(1).max(1)
            } else {
                u64::MAX
            };
            let eh = if eh_f.is_finite() && eh_f < u64::MAX as f64 {
                (eh_f as u64).saturating_add(1).max(1)
            } else {
                u64::MAX
            };
            (Dim::AtMost(ew.min(cap)), Dim::AtMost(eh.min(cap)))
        }
    }
}

/// 全体の描画と範囲の描画の共通本体。
fn transform_value(
    p: &TransformParams,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Applied, EngineError> {
    cx.check()?;
    let img = image_of(inputs[0], Transform::ID)?;
    if let Err(issues) = check_params(p, img.px.format(), cx.limits.max_dim) {
        return Err(if issues.0.iter().any(|i| i.code == IssueCode::TooLarge) {
            EngineError::Limit("出力が大きすぎます".into())
        } else {
            EngineError::Invalid(issues)
        });
    }
    let (iw, ih) = (img.px.width(), img.px.height());
    let (_, _, ow_u64, oh_u64) = output_bounds_exact(p, u64::from(iw), u64::from(ih));
    let out_fmt = out_format(p, img.px.format());
    let out_shape = Shape::Image {
        w: Dim::Exact(ow_u64),
        h: Dim::Exact(oh_u64),
        fmt: out_fmt,
    };
    cx.limits.check(&out_shape).map_err(EngineError::Limit)?;
    let (ow, oh) = (
        u32::try_from(ow_u64).map_err(|_| EngineError::Limit("出力が大きすぎます".into()))?,
        u32::try_from(oh_u64).map_err(|_| EngineError::Limit("出力が大きすぎます".into()))?,
    );

    let region_picked: Option<(Tiles, Option<&Raster>)> = match region {
        Some((tiles, base)) => Some((pick_of(tiles, 0, ow, oh), base_image(base)?)),
        None => None,
    };

    if is_identity(p) {
        cx.check()?;
        let px = match &region_picked {
            None => img.px.clone(),
            Some((pick, base)) => Raster::splice(&img.px, pick, *base)?,
        };
        return Ok(Applied {
            value: Value::Image(Arc::new(Image {
                px,
                meta: img.meta.clone(),
            })),
            space: Some(SpaceMap::Identity),
            time: None,
            state: None,
        });
    }

    let Some((homog, _, _, _, _)) = build_homography(p, u64::from(iw), u64::from(ih)) else {
        return Err(EngineError::Invalid(bad_param(
            "corners",
            "特異な四角形のため変換できません",
        )));
    };

    if p.filter != WarpFilter::Nearest && !p.outside.is_mask() {
        warn_assumed_linear(cx, &img.meta, None);
    }

    let region_ref = region_picked.as_ref().map(|(pick, base)| (pick, *base));
    let px = warp_homography_raster(
        &img.px, homog, p.filter, p.outside, ow, oh, out_fmt, cx.mon, region_ref, false, false,
    )?;

    Ok(Applied {
        value: Value::Image(Arc::new(Image {
            px,
            meta: img.meta.clone(),
        })),
        space: Some(SpaceMap::Reset),
        time: None,
        state: None,
    })
}

impl Op for Transform {
    const ID: &'static str = "image.transform";
    const VERSION: u16 = 1;
    type Params = TransformParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "image",
                accepts: &[ValueKind::Image],
                optional: false,
            }],
            lift: Lift::PerFrame,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn infer(p: &TransformParams, inputs: &[Shape], cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        check_params(p, fmt, cx.limits.max_dim)?;

        // 確定サイズでも AtMost でもホモグラフィ非特異性を事前検証する
        if !is_identity(p) {
            let ok = match (w.exact(), h.exact()) {
                (Some(iw), Some(ih)) => build_homography(p, iw, ih).is_some(),
                _ => Homography::from_forward_quad(&p.corners, 1.0, 1.0).is_some(),
            };
            if !ok {
                return Err(bad_param("corners", "特異な四角形のため変換できません"));
            }
        }

        let (ow, oh) = infer_dims(p, w, h, cx.limits.max_dim);
        let out_fmt = out_format(p, fmt);
        let key = if p.preview_bounds.is_some() {
            "previewBounds"
        } else {
            "corners"
        };
        if ow.max() > cx.limits.max_dim || oh.max() > cx.limits.max_dim {
            return Err(param_issue(key, IssueCode::TooLarge, "出力が大きすぎます"));
        }
        let shape = Shape::Image {
            w: ow,
            h: oh,
            fmt: out_fmt,
        };
        if let Err(msg) = cx.limits.check(&shape) {
            return Err(param_issue(key, IssueCode::TooLarge, msg));
        }
        let space = if is_identity(p) {
            SpaceMap::Identity
        } else {
            SpaceMap::Reset
        };
        Ok(Inferred {
            shape,
            space,
            time: TimeMap::Identity,
            cost: ow.max().saturating_mul(oh.max()),
        })
    }

    fn apply(
        p: &TransformParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        transform_value(p, inputs, cx, None)
    }

    fn numeric_for(p: &TransformParams) -> Numeric {
        if is_identity(p) {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn work_bytes(p: &TransformParams, inputs: &[Shape], _out: &Shape) -> Work {
        if is_identity(p) {
            return Work::ZERO;
        }
        let Some(Shape::Image { w, h, fmt }) = inputs.first().copied() else {
            return Work::ZERO;
        };
        homography_work_bytes(w.max(), h.max(), fmt, p.filter, p.outside)
    }

    fn examples() -> Vec<Example<TransformParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "identity-unit",
                params: TransformParams::default(),
                inputs: vec![noise(24, 16, PixelFormat::Rgb8, 260)],
            },
            Example {
                name: "perspective-expand-across-tiles",
                params: TransformParams {
                    corners: [[0.08, 0.04], [0.96, 0.12], [1.05, 0.94], [-0.04, 0.88]],
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: None,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgb8, 261)],
            },
            Example {
                name: "keep-lanczos3-rgba16",
                params: TransformParams {
                    corners: [[0.12, 0.05], [0.92, 0.14], [0.85, 0.96], [0.04, 0.86]],
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Lanczos3,
                    preview_bounds: None,
                },
                inputs: vec![noise(40, 30, PixelFormat::Rgba16, 262)],
            },
            Example {
                name: "clamp-shear-rgb8",
                params: TransformParams {
                    corners: [[0.15, 0.0], [1.15, 0.0], [0.85, 1.0], [-0.15, 1.0]],
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Clamp,
                    filter: WarpFilter::Lanczos3,
                    preview_bounds: None,
                },
                inputs: vec![noise(36, 28, PixelFormat::Rgb8, 263)],
            },
            Example {
                name: "mask-gray8-bilinear",
                params: TransformParams {
                    corners: [[0.10, 0.08], [0.88, 0.16], [0.94, 0.92], [0.06, 0.84]],
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Mask,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: None,
                },
                inputs: vec![noise(48, 36, PixelFormat::Gray8, 264)],
            },
            Example {
                name: "mask-gray16-lanczos3",
                params: TransformParams {
                    corners: [[-0.05, 0.06], [0.95, -0.04], [1.04, 0.96], [0.04, 1.05]],
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Mask,
                    filter: WarpFilter::Lanczos3,
                    preview_bounds: None,
                },
                inputs: vec![noise(32, 24, PixelFormat::Gray16, 265)],
            },
            Example {
                name: "mirror-flip-convex",
                params: TransformParams {
                    corners: [[0.92, 0.06], [0.10, 0.12], [0.04, 0.94], [0.96, 0.88]],
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: None,
                },
                inputs: vec![noise(28, 20, PixelFormat::Rgba8, 266)],
            },
            Example {
                name: "nearest-indexed-expand",
                params: TransformParams {
                    corners: [[0.0, 0.1], [1.1, 0.0], [1.0, 0.95], [0.1, 1.05]],
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Nearest,
                    preview_bounds: None,
                },
                inputs: vec![noise(24, 18, PixelFormat::Indexed8, 267)],
            },
            Example {
                name: "vanishing-clamp-cutoff",
                params: TransformParams {
                    corners: [[0.40, 0.30], [0.60, 0.30], [0.90, 0.90], [0.10, 0.90]],
                    canvas: TransformCanvas::Keep,
                    outside: OutsideFill::Clamp,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: None,
                },
                inputs: vec![noise(32, 24, PixelFormat::Rgb8, 268)],
            },
            Example {
                name: "preview-bounds-explicit",
                params: TransformParams {
                    corners: [[-0.1, -0.05], [1.05, 0.05], [1.1, 1.05], [-0.05, 0.95]],
                    canvas: TransformCanvas::Expand,
                    outside: OutsideFill::Transparent,
                    filter: WarpFilter::Bilinear,
                    preview_bounds: Some(IRect::new(-4, -2, 38, 28)),
                },
                inputs: vec![noise(30, 22, PixelFormat::GrayA16, 269)],
            },
        ]
    }

    const REGION: bool = true;

    fn reach(p: &TransformParams, inputs: &[Shape]) -> Reach {
        if is_identity(p) {
            return Reach::Same;
        }
        let Some(in_size) = inputs.first().and_then(exact_image_size) else {
            return Reach::Global;
        };
        let Some((homog, _, _, ow_u64, oh_u64)) =
            build_homography(p, u64::from(in_size.w), u64::from(in_size.h))
        else {
            return Reach::Global;
        };
        let (Ok(ow), Ok(oh)) = (u32::try_from(ow_u64), u32::try_from(oh_u64)) else {
            return Reach::Global;
        };
        if ow == 0 || oh == 0 {
            return Reach::Global;
        }
        Reach::Transform {
            inv: homog.inv_px,
            fwd: homog.fwd_px,
            inv_w_center: homog.inv_w_center,
            fwd_w_center: homog.fwd_w_center,
            radius: p.filter.radius(),
            clamp_edge: p.outside.clamp_edge(),
            in_size,
            out_size: Size { w: ow, h: oh },
        }
    }

    fn effect(p: &TransformParams, _inputs: &[Shape]) -> Area {
        if is_identity(p) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn param_change(old: &TransformParams, new: &TransformParams, _inputs: &[Shape]) -> Area {
        if old == new || (is_identity(old) && is_identity(new)) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn apply_region(
        p: &TransformParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(transform_value(p, inputs, cx, Some((tiles, base))))
    }

    fn preview(_p: &TransformParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &TransformParams,
        level: u8,
        _inputs: &[Shape],
        full: &[Shape],
    ) -> TransformParams {
        let filter = match p.filter {
            WarpFilter::Lanczos3 => WarpFilter::Bilinear,
            other => other,
        };
        if is_identity(p) {
            return TransformParams {
                filter,
                ..p.clone()
            };
        }
        if let Some(r) = p.preview_bounds {
            let origin = scale_point(IPoint { x: r.x, y: r.y }, level);
            return TransformParams {
                filter,
                preview_bounds: Some(IRect::new(
                    origin.x,
                    origin.y,
                    scale_len(r.w, level),
                    scale_len(r.h, level),
                )),
                ..p.clone()
            };
        }
        if p.canvas == TransformCanvas::Expand
            && let Some(Shape::Image {
                w: Dim::Exact(iw),
                h: Dim::Exact(ih),
                ..
            }) = full.first().copied()
        {
            let (x0, y0, ow, oh) = output_bounds_exact(p, iw, ih);
            let origin = scale_point(IPoint { x: x0, y: y0 }, level);
            let sw = scale_len(u32::try_from(ow).unwrap_or(u32::MAX), level);
            let sh = scale_len(u32::try_from(oh).unwrap_or(u32::MAX), level);
            return TransformParams {
                filter,
                preview_bounds: Some(IRect::new(origin.x, origin.y, sw, sh)),
                ..p.clone()
            };
        }
        TransformParams {
            filter,
            ..p.clone()
        }
    }
}
