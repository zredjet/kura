//! `image.perspective` v1：遠近の補正（垂直・水平・縦横比スライダー＋4 点正面化。M24 段 1。docs/editing.md §24.2）。
//!
//! - `sliders` モード：垂直（`vertical`）・水平（`horizontal`）・縦横比（`aspect`）の 3 スライダー（各 `-100..=100`）で
//!   あおり・傾きを補正する。傾斜係数 $k_v = 0.35 \cdot v/100,\; k_h = 0.35 \cdot h/100$ は $|k_v| + |k_h| \le 0.70 < 1$
//!   のため 4 隅すべてで分母 $\ge 0.30$ が保証され、特異点が一切生じない。
//!   - `canvas: crop`（既定）：元縦横比 $W:H$ を保つ中心発の最大内接矩形を純 `f64` 四則で求め、端延長（`clamp`）・
//!     不透明形式維持で透明余白ゼロに仕上げる。
//!   - `canvas: keep` / `expand`：外透明・アルファ付き形式へ昇格する。
//! - `quad` モード（4 点正面化）：元画像上の歪んだ凸四角形 `quad`（`[-1.0, 2.0]` 範囲の厳密凸四角形）を、対辺長平均で
//!   求めた出力矩形 `[0, ow) × [0, oh)` へ直接逆写像する。全 4 点が `[0, 1]²` 内なら `clamp`（不透明維持）、画面外ピンが
//!   あれば `transparent` へ昇格する。
//! - 隠し引数 `size: Option<Size>`（`Preview::Scaled` 用）：レベル `k ≥ 1` で等倍出力の `scale_len` を引き渡す。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, IssueCode, Issues};
use crate::geom::Size;
use crate::imaging::pixels::with_alpha;
use crate::imaging::resample::smooth_format;
use crate::imaging::warp::{
    Homography, OutsideFill, UNIT_QUAD, WarpFilter, homography_work_bytes, validate_quad,
    warp_homography_raster,
};
use crate::mapping::{SpaceMap, TimeMap};
use crate::math;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::image::rotate::RotateCanvas;
use crate::ops::util::{bad_param, image_of, param_issue, warn_assumed_linear};
use crate::render::preview::{Preview, scale_len};
use crate::render::region::{
    Area, FrameTiles, Reach, Tiles, base_image, exact_image_size, pick_of,
};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Image, PixelFormat, Raster, Value};

/// `image.perspective` `quad` モードの正規化座標許容下限。
pub const PERSPECTIVE_QUAD_MIN: f64 = -1.0;
/// `image.perspective` `quad` モードの正規化座標許容上限。
pub const PERSPECTIVE_QUAD_MAX: f64 = 2.0;

/// 遠近補正の入力モード（docs/editing.md §24.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PerspectiveMode {
    /// 垂直・水平・縦横比スライダー（既定）。
    #[default]
    Sliders,
    /// 元画像上の 4 点指定による正面化。
    Quad,
}

/// 遠近の補正の引数（docs/editing.md §24.2）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PerspectiveParams {
    /// 補正のやり方（既定 `sliders`）。
    pub mode: PerspectiveMode,
    /// 垂直の傾き補正（−100〜100 %。既定 0）。
    pub vertical: f64,
    /// 水平の傾き補正（−100〜100 %。既定 0）。
    pub horizontal: f64,
    /// 縦横比の補正（−100〜100 %。既定 0）。
    pub aspect: f64,
    /// 4 点正面化モードの元画像上 4 隅（`TL, TR, BR, BL`、正規化座標 `[-1.0, 2.0]`）。
    pub quad: [[f64; 2]; 4],
    /// `sliders` モードのキャンバス決め方（既定 `crop`）。
    pub canvas: RotateCanvas,
    /// 補間フィルタ（既定 `lanczos3`）。
    pub filter: WarpFilter,
    /// 出力の大きさの固定指定（プレビューレベル用。画面には出さない。既定 `null`）。
    pub size: Option<Size>,
}

impl Default for PerspectiveParams {
    fn default() -> Self {
        Self {
            mode: PerspectiveMode::Sliders,
            vertical: 0.0,
            horizontal: 0.0,
            aspect: 0.0,
            quad: UNIT_QUAD,
            canvas: RotateCanvas::Crop,
            filter: WarpFilter::Lanczos3,
            size: None,
        }
    }
}

impl OpParams for PerspectiveParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum {
                        values: &["sliders", "quad"],
                    },
                    Unit::None,
                    json!("sliders"),
                ),
                spec(
                    "vertical",
                    ParamKind::Float {
                        min: -100.0,
                        max: 100.0,
                        step: 0.1,
                    },
                    Unit::Percent,
                    json!(0.0),
                )
                .when("mode", &["sliders"]),
                spec(
                    "horizontal",
                    ParamKind::Float {
                        min: -100.0,
                        max: 100.0,
                        step: 0.1,
                    },
                    Unit::Percent,
                    json!(0.0),
                )
                .when("mode", &["sliders"]),
                spec(
                    "aspect",
                    ParamKind::Float {
                        min: -100.0,
                        max: 100.0,
                        step: 0.1,
                    },
                    Unit::Percent,
                    json!(0.0),
                )
                .when("mode", &["sliders"]),
                spec("quad", ParamKind::Quad, Unit::None, json!(UNIT_QUAD)).when("mode", &["quad"]),
                spec(
                    "canvas",
                    ParamKind::Enum {
                        values: &["crop", "keep", "expand"],
                    },
                    Unit::None,
                    json!("crop"),
                )
                .when("mode", &["sliders"]),
                spec(
                    "filter",
                    ParamKind::Enum {
                        values: &["nearest", "bilinear", "lanczos3"],
                    },
                    Unit::None,
                    json!("lanczos3"),
                ),
                spec("size", ParamKind::Size, Unit::Px, json!(null))
                    .source()
                    .advanced()
                    .hidden(),
            ],
        }
    }
}

/// 遠近の補正（`image.perspective` v1）。
pub struct Perspective;

/// 完全恒等（入力を形式・タイルともそのまま返す）となる引数か。
pub fn is_identity(p: &PerspectiveParams) -> bool {
    p.size.is_none()
        && match p.mode {
            PerspectiveMode::Sliders => p.vertical == 0.0 && p.horizontal == 0.0 && p.aspect == 0.0,
            PerspectiveMode::Quad => p.quad == UNIT_QUAD,
        }
}

/// `quad` の 4 隅すべてが元画像 `[0, 1]²` の中にあるか。
fn quad_all_in_bounds(quad: &[[f64; 2]; 4]) -> bool {
    quad.iter()
        .all(|&[x, y]| (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y))
}

/// モードと引数から決まる外側領域の扱い。
fn outside_for(p: &PerspectiveParams) -> OutsideFill {
    match p.mode {
        PerspectiveMode::Sliders => match p.canvas {
            RotateCanvas::Crop => OutsideFill::Clamp,
            RotateCanvas::Keep | RotateCanvas::Expand => OutsideFill::Transparent,
        },
        PerspectiveMode::Quad => {
            if quad_all_in_bounds(&p.quad) {
                OutsideFill::Clamp
            } else {
                OutsideFill::Transparent
            }
        }
    }
}

/// 推論・実行の出力画素形式。
fn out_format(p: &PerspectiveParams, fmt: PixelFormat) -> PixelFormat {
    if is_identity(p) {
        return fmt;
    }
    match outside_for(p) {
        OutsideFill::Clamp => smooth_format(fmt),
        OutsideFill::Transparent => with_alpha(smooth_format(fmt)),
        OutsideFill::Mask => fmt,
    }
}

/// 引数の明示検証。
fn check_params(p: &PerspectiveParams, max_dim: u64) -> Result<(), Issues> {
    for (key, val) in [
        ("vertical", p.vertical),
        ("horizontal", p.horizontal),
        ("aspect", p.aspect),
    ] {
        if !val.is_finite() || !(-100.0..=100.0).contains(&val) {
            return Err(param_issue(
                key,
                IssueCode::OutOfRange,
                format!("{key} が範囲の外です"),
            ));
        }
    }
    validate_quad(&p.quad, PERSPECTIVE_QUAD_MIN, PERSPECTIVE_QUAD_MAX, "quad")?;
    if let Some(s) = p.size {
        if s.w == 0 || s.h == 0 {
            return Err(bad_param("size", "大きさは 1 以上にします"));
        }
        if u64::from(s.w) > max_dim || u64::from(s.h) > max_dim {
            return Err(param_issue(
                "size",
                IssueCode::TooLarge,
                "出力が大きすぎます",
            ));
        }
    }
    Ok(())
}

/// `sliders` モードの変形後正規化 4 隅（`[0, 1]` 基準の座標。外接・内接計算にも共用）。
fn sliders_corners_norm(vertical: f64, horizontal: f64, aspect: f64) -> [[f64; 2]; 4] {
    let kv = 0.35 * (vertical / 100.0);
    let kh = 0.35 * (horizontal / 100.0);
    let sa = math::pow(2.0, 0.5 * aspect / 100.0);
    const REF: [(f64, f64); 4] = [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)];
    let mut out = [[0.0f64; 2]; 4];
    for (k, &(xi, eta)) in REF.iter().enumerate() {
        let denom = 1.0 + kh * xi + kv * eta;
        let xi_p = (xi * sa) / denom;
        let eta_p = (eta / sa) / denom;
        out[k] = [(xi_p + 1.0) * 0.5, (eta_p + 1.0) * 0.5];
    }
    out
}

/// 凸四角形 `q`（時計回り・y 下向き）の中心 `(iw/2, ih/2)` 発・縦横比 `iw:ih` の最大内接スケール $s_{\max}$。
fn inscribed_scale(q: &[[f64; 2]; 4], iw: f64, ih: f64) -> f64 {
    let xc = iw * 0.5;
    let yc = ih * 0.5;
    let mut s_max = f64::INFINITY;
    for i in 0..4 {
        let p = q[i];
        let r = q[(i + 1) % 4];
        let ex = r[0] - p[0];
        let ey = r[1] - p[1];
        // y 下向き画面座標の時計回り辺に対する内向き法線 (-ey, ex)
        let a = -ey;
        let b = ex;
        let c = -(a * p[0] + b * p[1]);
        let num = a * xc + b * yc + c;
        let den = a.abs() * xc + b.abs() * yc;
        if den > 0.0 {
            s_max = math::min(s_max, num / den);
        }
    }
    if !s_max.is_finite() || s_max < 0.0 {
        0.0
    } else {
        s_max
    }
}

/// 確定入力寸法 `(iw, ih)` に対する出力寸法 `(ow, oh)` を算出する。
pub fn out_size_exact(p: &PerspectiveParams, iw: u64, ih: u64) -> (u64, u64) {
    if let Some(s) = p.size {
        return (u64::from(s.w), u64::from(s.h));
    }
    if iw == 0 || ih == 0 {
        return (iw.max(1), ih.max(1));
    }
    let (wf, hf) = (iw as f64, ih as f64);
    match p.mode {
        PerspectiveMode::Sliders => {
            let norm = sliders_corners_norm(p.vertical, p.horizontal, p.aspect);
            let q = [
                [norm[0][0] * wf, norm[0][1] * hf],
                [norm[1][0] * wf, norm[1][1] * hf],
                [norm[2][0] * wf, norm[2][1] * hf],
                [norm[3][0] * wf, norm[3][1] * hf],
            ];
            match p.canvas {
                RotateCanvas::Keep => (iw, ih),
                RotateCanvas::Crop => {
                    let s = inscribed_scale(&q, wf, hf);
                    let ow = ((s * wf).floor() as u64).clamp(1, iw);
                    let oh = ((s * hf).floor() as u64).clamp(1, ih);
                    (ow, oh)
                }
                RotateCanvas::Expand => {
                    let mut min_x = f64::INFINITY;
                    let mut max_x = f64::NEG_INFINITY;
                    let mut min_y = f64::INFINITY;
                    let mut max_y = f64::NEG_INFINITY;
                    for &[px, py] in &q {
                        min_x = math::min(min_x, px);
                        max_x = math::max(max_x, px);
                        min_y = math::min(min_y, py);
                        max_y = math::max(max_y, py);
                    }
                    if !min_x.is_finite()
                        || !max_x.is_finite()
                        || !min_y.is_finite()
                        || !max_y.is_finite()
                    {
                        return (u64::MAX, u64::MAX);
                    }
                    let ow = (max_x.ceil() as i64)
                        .saturating_sub(min_x.floor() as i64)
                        .max(1) as u64;
                    let oh = (max_y.ceil() as i64)
                        .saturating_sub(min_y.floor() as i64)
                        .max(1) as u64;
                    (ow, oh)
                }
            }
        }
        PerspectiveMode::Quad => {
            let p_phys = [
                [p.quad[0][0] * wf, p.quad[0][1] * hf],
                [p.quad[1][0] * wf, p.quad[1][1] * hf],
                [p.quad[2][0] * wf, p.quad[2][1] * hf],
                [p.quad[3][0] * wf, p.quad[3][1] * hf],
            ];
            let dist = |a: [f64; 2], b: [f64; 2]| -> f64 {
                let dx = b[0] - a[0];
                let dy = b[1] - a[1];
                (dx * dx + dy * dy).sqrt()
            };
            let avg_w = (dist(p_phys[0], p_phys[1]) + dist(p_phys[3], p_phys[2])) * 0.5;
            let avg_h = (dist(p_phys[0], p_phys[3]) + dist(p_phys[1], p_phys[2])) * 0.5;
            let to_u64 = |v: f64| -> u64 {
                if !v.is_finite() || v >= u64::MAX as f64 {
                    u64::MAX
                } else {
                    (v.round_ties_even() as u64).max(1)
                }
            };
            (to_u64(avg_w), to_u64(avg_h))
        }
    }
}

/// 確定寸法に対するホモグラフィと出力寸法 `(ow, oh)` を構築する。
fn build_homography(p: &PerspectiveParams, iw: u64, ih: u64) -> Option<(Homography, u64, u64)> {
    let (ow, oh) = out_size_exact(p, iw, ih);
    let (wf, hf) = (iw as f64, ih as f64);
    let (ow_f, oh_f) = (ow as f64, oh as f64);
    match p.mode {
        PerspectiveMode::Sliders => {
            let norm = sliders_corners_norm(p.vertical, p.horizontal, p.aspect);
            let q_abs = [
                [norm[0][0] * wf, norm[0][1] * hf],
                [norm[1][0] * wf, norm[1][1] * hf],
                [norm[2][0] * wf, norm[2][1] * hf],
                [norm[3][0] * wf, norm[3][1] * hf],
            ];
            let (ox, oy) = match p.canvas {
                RotateCanvas::Crop | RotateCanvas::Keep => {
                    (wf * 0.5 - ow_f * 0.5, hf * 0.5 - oh_f * 0.5)
                }
                RotateCanvas::Expand => {
                    let mut min_x = f64::INFINITY;
                    let mut max_x = f64::NEG_INFINITY;
                    let mut min_y = f64::INFINITY;
                    let mut max_y = f64::NEG_INFINITY;
                    for &[px, py] in &q_abs {
                        min_x = math::min(min_x, px);
                        max_x = math::max(max_x, px);
                        min_y = math::min(min_y, py);
                        max_y = math::max(max_y, py);
                    }
                    if p.size.is_some() {
                        (
                            (min_x + max_x) * 0.5 - ow_f * 0.5,
                            (min_y + max_y) * 0.5 - oh_f * 0.5,
                        )
                    } else {
                        (min_x.floor(), min_y.floor())
                    }
                }
            };
            let q_local = [
                [q_abs[0][0] - ox, q_abs[0][1] - oy],
                [q_abs[1][0] - ox, q_abs[1][1] - oy],
                [q_abs[2][0] - ox, q_abs[2][1] - oy],
                [q_abs[3][0] - ox, q_abs[3][1] - oy],
            ];
            let homog = Homography::from_forward_quad(&q_local, wf, hf)?;
            Some((homog, ow, oh))
        }
        PerspectiveMode::Quad => {
            let src_pins = [
                [p.quad[0][0] * wf, p.quad[0][1] * hf],
                [p.quad[1][0] * wf, p.quad[1][1] * hf],
                [p.quad[2][0] * wf, p.quad[2][1] * hf],
                [p.quad[3][0] * wf, p.quad[3][1] * hf],
            ];
            let homog = Homography::from_rectify_quad(&src_pins, wf, hf, ow_f, oh_f)?;
            Some((homog, ow, oh))
        }
    }
}

/// 出力の `Dim` を推論する（`Dim::AtMost` 入力時の保守的上界）。
fn infer_dims(p: &PerspectiveParams, w: Dim, h: Dim, max_dim: u64) -> (Dim, Dim) {
    if let Some(s) = p.size {
        return (Dim::Exact(u64::from(s.w)), Dim::Exact(u64::from(s.h)));
    }
    if let (Some(iw), Some(ih)) = (w.exact(), h.exact()) {
        let (ow, oh) = out_size_exact(p, iw, ih);
        return (Dim::Exact(ow), Dim::Exact(oh));
    }
    let cap = max_dim.max(1);
    match p.mode {
        PerspectiveMode::Sliders => match p.canvas {
            RotateCanvas::Keep => (w, h),
            RotateCanvas::Crop => (Dim::AtMost(w.max()), Dim::AtMost(h.max())),
            RotateCanvas::Expand => {
                let norm = sliders_corners_norm(p.vertical, p.horizontal, p.aspect);
                let mut min_cx = f64::INFINITY;
                let mut max_cx = f64::NEG_INFINITY;
                let mut min_cy = f64::INFINITY;
                let mut max_cy = f64::NEG_INFINITY;
                for &[cx, cy] in &norm {
                    min_cx = math::min(min_cx, cx);
                    max_cx = math::max(max_cx, cx);
                    min_cy = math::min(min_cy, cy);
                    max_cy = math::max(max_cy, cy);
                }
                let ew_f = (math::max(0.0, max_cx - min_cx) * (w.max() as f64)).ceil();
                let eh_f = (math::max(0.0, max_cy - min_cy) * (h.max() as f64)).ceil();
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
        },
        PerspectiveMode::Quad => {
            let (ew, eh) = out_size_exact(p, w.max(), h.max());
            (Dim::AtMost(ew.min(cap)), Dim::AtMost(eh.min(cap)))
        }
    }
}

/// 全体の描画と範囲の描画の共通本体。
fn perspective_value(
    p: &PerspectiveParams,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Applied, EngineError> {
    cx.check()?;
    let img = image_of(inputs[0], Perspective::ID)?;
    if let Err(issues) = check_params(p, cx.limits.max_dim) {
        return Err(if issues.0.iter().any(|i| i.code == IssueCode::TooLarge) {
            EngineError::Limit("出力が大きすぎます".into())
        } else {
            EngineError::Invalid(issues)
        });
    }
    let (iw, ih) = (img.px.width(), img.px.height());
    let (ow_u64, oh_u64) = out_size_exact(p, u64::from(iw), u64::from(ih));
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

    let Some((homog, _, _)) = build_homography(p, u64::from(iw), u64::from(ih)) else {
        let key = match p.mode {
            PerspectiveMode::Sliders => "vertical",
            PerspectiveMode::Quad => "quad",
        };
        return Err(EngineError::Invalid(bad_param(
            key,
            "特異な遠近設定のため変換できません",
        )));
    };

    if p.filter != WarpFilter::Nearest {
        warn_assumed_linear(cx, &img.meta, None);
    }

    let outside = outside_for(p);
    let region_ref = region_picked.as_ref().map(|(pick, base)| (pick, *base));
    let px = warp_homography_raster(
        &img.px, homog, p.filter, outside, ow, oh, out_fmt, cx.mon, region_ref, false, false,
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

impl Op for Perspective {
    const ID: &'static str = "image.perspective";
    const VERSION: u16 = 1;
    type Params = PerspectiveParams;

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

    fn infer(
        p: &PerspectiveParams,
        inputs: &[Shape],
        cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        check_params(p, cx.limits.max_dim)?;

        if !is_identity(p) {
            let ok = match (w.exact(), h.exact()) {
                (Some(iw), Some(ih)) => build_homography(p, iw, ih).is_some(),
                _ => build_homography(p, w.max().max(1), h.max().max(1)).is_some(),
            };
            if !ok {
                let key = match p.mode {
                    PerspectiveMode::Sliders => "vertical",
                    PerspectiveMode::Quad => "quad",
                };
                return Err(bad_param(key, "特異な遠近設定のため変換できません"));
            }
        }

        let (ow, oh) = infer_dims(p, w, h, cx.limits.max_dim);
        let out_fmt = out_format(p, fmt);
        let key = if p.size.is_some() {
            "size"
        } else if p.mode == PerspectiveMode::Quad {
            "quad"
        } else {
            "vertical"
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
        p: &PerspectiveParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        perspective_value(p, inputs, cx, None)
    }

    fn numeric_for(p: &PerspectiveParams) -> Numeric {
        if is_identity(p) {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn work_bytes(p: &PerspectiveParams, inputs: &[Shape], _out: &Shape) -> Work {
        if is_identity(p) {
            return Work::ZERO;
        }
        let Some(Shape::Image { w, h, fmt }) = inputs.first().copied() else {
            return Work::ZERO;
        };
        homography_work_bytes(w.max(), h.max(), fmt, p.filter, outside_for(p))
    }

    fn examples() -> Vec<Example<PerspectiveParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "identity-sliders",
                params: PerspectiveParams::default(),
                inputs: vec![noise(24, 16, PixelFormat::Rgb8, 270)],
            },
            Example {
                name: "identity-quad",
                params: PerspectiveParams {
                    mode: PerspectiveMode::Quad,
                    ..PerspectiveParams::default()
                },
                inputs: vec![noise(24, 16, PixelFormat::Rgb8, 271)],
            },
            Example {
                name: "sliders-crop-across-tiles",
                params: PerspectiveParams {
                    mode: PerspectiveMode::Sliders,
                    vertical: 45.0,
                    horizontal: -20.0,
                    aspect: 10.0,
                    canvas: RotateCanvas::Crop,
                    filter: WarpFilter::Bilinear,
                    ..PerspectiveParams::default()
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgb8, 272)],
            },
            Example {
                name: "sliders-keep-lanczos3-rgba16",
                params: PerspectiveParams {
                    mode: PerspectiveMode::Sliders,
                    vertical: -60.0,
                    horizontal: 35.0,
                    aspect: -15.0,
                    canvas: RotateCanvas::Keep,
                    filter: WarpFilter::Lanczos3,
                    ..PerspectiveParams::default()
                },
                inputs: vec![noise(44, 32, PixelFormat::Rgba16, 273)],
            },
            Example {
                name: "sliders-expand-gray8",
                params: PerspectiveParams {
                    mode: PerspectiveMode::Sliders,
                    vertical: 40.0,
                    horizontal: 25.0,
                    aspect: 0.0,
                    canvas: RotateCanvas::Expand,
                    filter: WarpFilter::Lanczos3,
                    ..PerspectiveParams::default()
                },
                inputs: vec![noise(36, 28, PixelFormat::Gray8, 274)],
            },
            Example {
                name: "quad-rectify-in-bounds",
                params: PerspectiveParams {
                    mode: PerspectiveMode::Quad,
                    quad: [[0.15, 0.12], [0.82, 0.18], [0.92, 0.88], [0.08, 0.84]],
                    filter: WarpFilter::Lanczos3,
                    ..PerspectiveParams::default()
                },
                inputs: vec![noise(64, 48, PixelFormat::Rgb8, 275)],
            },
            Example {
                name: "quad-rectify-out-of-bounds",
                params: PerspectiveParams {
                    mode: PerspectiveMode::Quad,
                    quad: [[-0.1, 0.05], [1.1, 0.1], [0.95, 0.95], [0.05, 1.05]],
                    filter: WarpFilter::Bilinear,
                    ..PerspectiveParams::default()
                },
                inputs: vec![noise(48, 36, PixelFormat::Rgb8, 276)],
            },
            Example {
                name: "quad-nearest-indexed",
                params: PerspectiveParams {
                    mode: PerspectiveMode::Quad,
                    quad: [[0.1, 0.1], [0.9, 0.2], [0.85, 0.9], [0.15, 0.85]],
                    filter: WarpFilter::Nearest,
                    ..PerspectiveParams::default()
                },
                inputs: vec![noise(32, 24, PixelFormat::Indexed8, 277)],
            },
            Example {
                name: "explicit-size-sliders-crop",
                params: PerspectiveParams {
                    mode: PerspectiveMode::Sliders,
                    vertical: 30.0,
                    horizontal: 0.0,
                    aspect: 0.0,
                    canvas: RotateCanvas::Crop,
                    filter: WarpFilter::Bilinear,
                    size: Some(Size { w: 24, h: 18 }),
                    ..PerspectiveParams::default()
                },
                inputs: vec![noise(32, 24, PixelFormat::GrayA16, 278)],
            },
        ]
    }

    const REGION: bool = true;

    fn reach(p: &PerspectiveParams, inputs: &[Shape]) -> Reach {
        if is_identity(p) {
            return Reach::Same;
        }
        let Some(in_size) = inputs.first().and_then(exact_image_size) else {
            return Reach::Global;
        };
        let Some((homog, ow_u64, oh_u64)) =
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
            clamp_edge: outside_for(p).clamp_edge(),
            in_size,
            out_size: Size { w: ow, h: oh },
        }
    }

    fn effect(p: &PerspectiveParams, _inputs: &[Shape]) -> Area {
        if is_identity(p) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn param_change(old: &PerspectiveParams, new: &PerspectiveParams, _inputs: &[Shape]) -> Area {
        if old == new || (is_identity(old) && is_identity(new)) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn apply_region(
        p: &PerspectiveParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(perspective_value(p, inputs, cx, Some((tiles, base))))
    }

    fn preview(_p: &PerspectiveParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &PerspectiveParams,
        level: u8,
        _inputs: &[Shape],
        full: &[Shape],
    ) -> PerspectiveParams {
        let filter = match p.filter {
            WarpFilter::Lanczos3 => WarpFilter::Bilinear,
            other => other,
        };
        if is_identity(p) {
            return PerspectiveParams {
                filter,
                ..p.clone()
            };
        }
        if let Some(Shape::Image {
            w: Dim::Exact(iw),
            h: Dim::Exact(ih),
            ..
        }) = full.first().copied()
        {
            let (ow, oh) = out_size_exact(p, iw, ih);
            let w = scale_len(u32::try_from(ow).unwrap_or(u32::MAX), level);
            let h = scale_len(u32::try_from(oh).unwrap_or(u32::MAX), level);
            return PerspectiveParams {
                filter,
                size: Some(Size { w, h }),
                ..p.clone()
            };
        }
        let size = p.size.map(|s| Size {
            w: scale_len(s.w, level),
            h: scale_len(s.h, level),
        });
        PerspectiveParams {
            filter,
            size,
            ..p.clone()
        }
    }
}
