//! `image.rotate` v1：任意の角度の回転（傾きの補正。docs/editing.md §19.5）。
//!
//! - 正の角度は画面で時計回り（y は下向き）、回転中心は画像の中心 `(W/2, H/2)`。
//! - 90° の倍数（`0°`・`±90°`・`±180°`）は補間せず整数だけで大きさと配置を決める（`Numeric::Exact`）。
//!   `size == None` で `expand` の `±90°`・全 `canvas` の `±180°` は `image.rotate90` と画素・形式・メタデータ
//!   （`SpaceMap::Affine`）とも完全に一致する。`0°`（`size == None`）は入力をそのまま返す（タイル共有）。
//!   `±90°` の `crop`/`keep` や `size` 指定時の中心揃えは `geom::anchor_offset(outer, inner, 1)` で凍結する。
//! - 任意の角度は `crate::math` の `sin`/`cos` で逆写しを行う（`Numeric::Float`）。
//!   - `nearest`：逆に写した点を含む画素 1 つ（`⌊x⌋, ⌊y⌋`）。
//!   - `bilinear`・`lanczos3`：線形光の乗算済み `f32`（`imaging::linear::tables` の `dec` と `Tables::encode`）で
//!     横→縦の順に 2 次元分離畳み込みを行う。`lanczos3` は `f > 0.5` の折り返し（対称・桁落ち回避）と
//!     軸ごと 3 回の三角関数（`sin(πg)`・`sin(πg/3)`・`cos(πg/3)`）の加法定理で重みを凍結する。
//! - `canvas` の出力大きさと外の扱い：
//!   - `crop`（既定）：`s = min(W/(W|cos θ| + H|sin θ|), H/(W|sin θ| + H|cos θ|))`、`max(1, ⌊sW⌋) × max(1, ⌊sH⌋)`（`floor`）。
//!     画像の外は端の画素を延ばす（clamp-to-edge）。
//!   - `keep`：`W × H`。画像の外は透明 `(0, 0, 0, 0)` として畳む。
//!   - `expand`：`max(1, ⌈W|cos θ| + H|sin θ|⌉) × max(1, ⌈W|sin θ| + H|cos θ|⌉)`（`ceil`）。画像の外は透明として畳む。
//! - 隠し引数 `size`（`Option<Size>`、`hidden: true`、`Origin::Source`）：指定時はその大きさで中心揃えにする
//!   （プレビュー段 `k ≥ 1` で等倍出力の `⌈n/2^k⌉` を指定するために用いる。段 1 以上では `lanczos3` を `bilinear` へ替える）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, IssueCode, Issues};
use crate::geom::{IRect, Size, anchor_offset};
use crate::imaging::convert::convert_pixel;
use crate::imaging::linear;
use crate::imaging::pixels::{channel_max, is_16, is_gray, with_alpha};
use crate::imaging::resample::smooth_format;
use crate::mapping::{IntAffine, SpaceMap, TimeMap};
use crate::math;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::image::rotate90::{Turn, rotate_raster, rotate_raster_picked};
use crate::ops::util::{bad_param, exact_size, image_of, param_issue, warn_assumed_linear};
use crate::render::preview::{Preview, scale_len};
use crate::render::region::{
    Area, FrameTiles, Reach, Tiles, base_image, exact_image_size, pick_of, rotate_backward_rect,
};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Image, PixelFormat, Raster, TILE, Value};

/// 補間フィルタ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RotateFilter {
    Nearest,
    #[default]
    Bilinear,
    Lanczos3,
}

impl RotateFilter {
    /// `Reach::Rotate`・タイル切り出し用の核の半径。
    fn radius(self) -> u32 {
        match self {
            Self::Nearest => 0,
            Self::Bilinear => 1,
            Self::Lanczos3 => 3,
        }
    }
}

/// キャンバスの決め方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RotateCanvas {
    /// 回した画像の中に入る元と同じ縦横比の最大矩形（端の画素を延ばす）。
    #[default]
    Crop,
    /// 元の大きさのまま（外は透明）。
    Keep,
    /// 回した画像の外接矩形（外は透明）。
    Expand,
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RotateParams {
    /// 回転角（度。−180〜180、時計回りが正。既定 0）。
    pub angle: f64,
    /// キャンバスの決め方（既定 `crop`）。
    pub canvas: RotateCanvas,
    /// 補間（既定 `bilinear`）。
    pub filter: RotateFilter,
    /// 出力の大きさの固定指定（プレビュー段用。画面には出さない。既定 `null`）。
    pub size: Option<Size>,
}

impl Default for RotateParams {
    fn default() -> Self {
        Self {
            angle: 0.0,
            canvas: RotateCanvas::Crop,
            filter: RotateFilter::Bilinear,
            size: None,
        }
    }
}

impl OpParams for RotateParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "angle",
                    ParamKind::Float {
                        min: -180.0,
                        max: 180.0,
                        step: 0.01,
                    },
                    Unit::Degrees,
                    json!(0.0),
                ),
                spec(
                    "canvas",
                    ParamKind::Enum {
                        values: &["crop", "keep", "expand"],
                    },
                    Unit::None,
                    json!("crop"),
                ),
                spec(
                    "filter",
                    ParamKind::Enum {
                        values: &["nearest", "bilinear", "lanczos3"],
                    },
                    Unit::None,
                    json!("bilinear"),
                ),
                spec("size", ParamKind::Size, Unit::Px, json!(null))
                    .source()
                    .advanced()
                    .hidden(),
            ],
        }
    }
}

/// 任意の角度の回転。
pub struct Rotate;

/// 90° の倍数の分類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightAngle {
    Zero,
    Cw90,
    Ccw90,
    Half180,
}

fn right_angle(angle: f64) -> Option<RightAngle> {
    if angle == 0.0 {
        Some(RightAngle::Zero)
    } else if angle == 90.0 {
        Some(RightAngle::Cw90)
    } else if angle == -90.0 {
        Some(RightAngle::Ccw90)
    } else if angle == 180.0 || angle == -180.0 {
        Some(RightAngle::Half180)
    } else {
        None
    }
}

/// 完全恒等（入力を形式・タイルともそのまま返す）となる引数か。
fn is_identity(p: &RotateParams) -> bool {
    p.angle == 0.0 && p.size.is_none()
}

/// `image.rotate90` と画素・形式・メタデータ（`SpaceMap::Affine`）とも完全に一致する引数か。
fn rotate90_turn(p: &RotateParams) -> Option<Turn> {
    if p.size.is_some() {
        return None;
    }
    match right_angle(p.angle)? {
        RightAngle::Half180 => Some(Turn::Half),
        RightAngle::Cw90 if p.canvas == RotateCanvas::Expand => Some(Turn::Cw),
        RightAngle::Ccw90 if p.canvas == RotateCanvas::Expand => Some(Turn::Ccw),
        _ => None,
    }
}

/// 推論・実行の出力形式（引数と入力形式だけで一意に決まる）。
fn out_format(p: &RotateParams, fmt: PixelFormat) -> PixelFormat {
    if is_identity(p) || rotate90_turn(p).is_some() {
        return fmt;
    }
    if right_angle(p.angle).is_some() {
        return match p.canvas {
            // 90° の倍数の crop は補間も透明余白も生じない（切り抜き・端延長コピーのみ）
            RotateCanvas::Crop => fmt,
            RotateCanvas::Keep | RotateCanvas::Expand => with_alpha(smooth_format(fmt)),
        };
    }
    match p.canvas {
        RotateCanvas::Crop => smooth_format(fmt),
        RotateCanvas::Keep | RotateCanvas::Expand => with_alpha(smooth_format(fmt)),
    }
}

/// 回転角を `[0°, 90°]` に折り返してから `( |cos θ|, |sin θ| )` を求める（`±angle`・`180° − angle` の対称性をビット単位で保つ）。
fn abs_cos_sin(angle: f64) -> (f64, f64) {
    let a = angle.abs();
    let a = if a > 90.0 { 180.0 - a } else { a };
    let theta = a * std::f64::consts::PI / 180.0;
    (math::cos(theta).abs(), math::sin(theta).abs())
}

/// 非負 `f64` の切り上げを `u64` に飽和変換（1 以上）。
fn ceil_u64_pos(v: f64) -> u64 {
    if !v.is_finite() || v >= u64::MAX as f64 {
        u64::MAX
    } else if v <= 1.0 {
        1
    } else {
        (v.ceil() as u64).max(1)
    }
}

/// 出力連続座標 `(ox, oy)`（画素 `(x, y)` の中心は `(x + 0.5, y + 0.5)`）を、入力連続座標 `(sx, sy)` へ逆写像する。
///
/// - 恒等（`0°` かつ `size` なし）・90° 倍数（`rotate90` 経路および `rotate_right_centered` の `anchor_offset` 整数中心揃え）・
///   任意角の 3 経路すべてと 1 画素のズレもなく一致する。
/// - 透明余白（`!clamp_edge` かつ入力範囲外）に落ちる場合は `None`、`clamp_edge`（`RotateCanvas::Crop`）時は端画素へ丸める。
pub fn inverse_point(
    p: &RotateParams,
    iw: u32,
    ih: u32,
    ow: u32,
    oh: u32,
    ox: f64,
    oy: f64,
) -> Option<(f64, f64)> {
    if iw == 0
        || ih == 0
        || ow == 0
        || oh == 0
        || !ox.is_finite()
        || !oy.is_finite()
        || ox < 0.0
        || ox >= f64::from(ow)
        || oy < 0.0
        || oy >= f64::from(oh)
    {
        return None;
    }
    let clamp_edge = p.canvas == RotateCanvas::Crop;
    let (iw_f, ih_f) = (f64::from(iw), f64::from(ih));

    // 1. 0° かつ size なし：完全恒等
    if is_identity(p) {
        if ox < 0.0 || ox >= iw_f || oy < 0.0 || oy >= ih_f {
            return None;
        }
        return Some((ox, oy));
    }

    // 2. 90° 倍数（rotate90 互換経路および rotate_right_centered 整数中心揃え経路）
    if let Some(ra) = right_angle(p.angle) {
        let (_, rw, rh) = right_angle_affine(ra, iw, ih);
        let off_x = anchor_offset(i64::from(ow), i64::from(rw), 1)? as f64;
        let off_y = anchor_offset(i64::from(oh), i64::from(rh), 1)? as f64;
        let mut rx = ox - off_x;
        let mut ry = oy - off_y;
        let (rw_f, rh_f) = (f64::from(rw), f64::from(rh));
        if rx < 0.0 || rx >= rw_f || ry < 0.0 || ry >= rh_f {
            if !clamp_edge {
                return None;
            }
            if rx < 0.0 {
                rx = 0.5;
            } else if rx >= rw_f {
                rx = rw_f - 0.5;
            }
            if ry < 0.0 {
                ry = 0.5;
            } else if ry >= rh_f {
                ry = rh_f - 0.5;
            }
        }
        let (sx, sy) = match ra {
            RightAngle::Zero => (rx, ry),
            RightAngle::Cw90 => (ry, ih_f - rx),
            RightAngle::Ccw90 => (iw_f - ry, rx),
            RightAngle::Half180 => (iw_f - rx, ih_f - ry),
        };
        return Some((sx, sy));
    }

    // 3. 任意角（rotate_arbitrary と同一の逆写像）
    let theta = p.angle * std::f64::consts::PI / 180.0;
    let cos_t = math::cos(theta);
    let sin_t = math::sin(theta);
    let dx = ox - f64::from(ow) * 0.5;
    let dy = oy - f64::from(oh) * 0.5;
    let mut sx = iw_f * 0.5 + cos_t * dx + sin_t * dy;
    let mut sy = ih_f * 0.5 - sin_t * dx + cos_t * dy;
    if sx < 0.0 || sx >= iw_f || sy < 0.0 || sy >= ih_f {
        if !clamp_edge {
            return None;
        }
        if sx < 0.0 {
            sx = 0.5;
        } else if sx >= iw_f {
            sx = iw_f - 0.5;
        }
        if sy < 0.0 {
            sy = 0.5;
        } else if sy >= ih_f {
            sy = ih_f - 0.5;
        }
    }
    Some((sx, sy))
}

/// 確定した入力大きさ `(iw, ih)` に対する出力大きさ `(ow, oh)`（上限は呼び手が確認する）。
pub(crate) fn out_size_exact(p: &RotateParams, iw: u64, ih: u64) -> (u64, u64) {
    if let Some(s) = p.size {
        return (u64::from(s.w), u64::from(s.h));
    }
    if iw == 0 || ih == 0 {
        return (iw.max(1), ih.max(1));
    }
    if let Some(ra) = right_angle(p.angle) {
        return match ra {
            RightAngle::Zero | RightAngle::Half180 => (iw, ih),
            RightAngle::Cw90 | RightAngle::Ccw90 => match p.canvas {
                RotateCanvas::Expand => (ih, iw),
                RotateCanvas::Keep => (iw, ih),
                RotateCanvas::Crop => {
                    let (w128, h128) = (u128::from(iw), u128::from(ih));
                    if iw >= ih {
                        let oh = ((h128 * h128) / w128).max(1) as u64;
                        (ih, oh.min(ih))
                    } else {
                        let ow = ((w128 * w128) / h128).max(1) as u64;
                        (ow.min(iw), iw)
                    }
                }
            },
        };
    }
    match p.canvas {
        RotateCanvas::Keep => (iw, ih),
        RotateCanvas::Expand => {
            let (c, s_ang) = abs_cos_sin(p.angle);
            let (wf, hf) = (iw as f64, ih as f64);
            (
                ceil_u64_pos(wf * c + hf * s_ang),
                ceil_u64_pos(wf * s_ang + hf * c),
            )
        }
        RotateCanvas::Crop => {
            let (c, s_ang) = abs_cos_sin(p.angle);
            let (wf, hf) = (iw as f64, ih as f64);
            let denom_w = wf * c + hf * s_ang;
            let denom_h = wf * s_ang + hf * c;
            let scale = math::min(wf / denom_w, hf / denom_h);
            let ow = ((scale * wf).floor() as u64).clamp(1, iw);
            let oh = ((scale * hf).floor() as u64).clamp(1, ih);
            (ow, oh)
        }
    }
}

/// 90° 倍数の回転アフィン（入力座標 → 回転直後座標）と回転直後の大きさ `(rw, rh)`。
fn right_angle_affine(ra: RightAngle, iw: u32, ih: u32) -> (IntAffine, u32, u32) {
    match ra {
        RightAngle::Zero => (IntAffine::translate(0, 0), iw, ih),
        RightAngle::Cw90 => (IntAffine::rotate_cw(ih), ih, iw),
        RightAngle::Ccw90 => (IntAffine::rotate_ccw(iw), ih, iw),
        RightAngle::Half180 => (
            IntAffine {
                a: -1,
                b: 0,
                c: i64::from(iw),
                d: 0,
                e: -1,
                f: i64::from(ih),
            },
            iw,
            ih,
        ),
    }
}

/// `image.rotate90` と等価な `SpaceMap::Affine`。
fn rotate90_space(turn: Turn, iw: u32, ih: u32) -> SpaceMap {
    let ra = match turn {
        Turn::Cw => RightAngle::Cw90,
        Turn::Ccw => RightAngle::Ccw90,
        Turn::Half => RightAngle::Half180,
    };
    let (m, ow, oh) = right_angle_affine(ra, iw, ih);
    SpaceMap::Affine {
        m,
        out: Size { w: ow, h: oh },
    }
}

/// `size` の明示指定を検証する。
fn check_size_param(size: Option<Size>, max_dim: u64) -> Result<(), Issues> {
    if let Some(s) = size {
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

/// 出力の `Dim` を推論する（`AtMost` 入力時の `crop` 非単調性を踏まえ保守的に上界を返す）。
fn infer_dims(p: &RotateParams, w: Dim, h: Dim, max_dim: u64) -> (Dim, Dim) {
    if let Some(s) = p.size {
        return (Dim::Exact(u64::from(s.w)), Dim::Exact(u64::from(s.h)));
    }
    if let (Some(iw), Some(ih)) = (w.exact(), h.exact()) {
        let (ow, oh) = out_size_exact(p, iw, ih);
        return (Dim::Exact(ow), Dim::Exact(oh));
    }
    let cap = max_dim.max(1);
    if let Some(ra) = right_angle(p.angle) {
        return match ra {
            RightAngle::Zero | RightAngle::Half180 => (w, h),
            RightAngle::Cw90 | RightAngle::Ccw90 => match p.canvas {
                RotateCanvas::Expand => (h, w),
                RotateCanvas::Keep => (w, h),
                // crop は (W, H) に対して単調増加でないため、常に成立する保守的上界 (w.max, h.max) を使う
                RotateCanvas::Crop => (Dim::AtMost(w.max()), Dim::AtMost(h.max())),
            },
        };
    }
    match p.canvas {
        RotateCanvas::Keep => (w, h),
        RotateCanvas::Crop => (Dim::AtMost(w.max()), Dim::AtMost(h.max())),
        RotateCanvas::Expand => {
            let (ew, eh) = out_size_exact(p, w.max(), h.max());
            (Dim::AtMost(ew.min(cap)), Dim::AtMost(eh.min(cap)))
        }
    }
}

/// `try_reserve_exact` で 0 初期化バッファを確保する（確保失敗は `EngineError::Limit`）。
fn alloc_vec<T: Clone>(len: usize, val: T) -> Result<Vec<T>, EngineError> {
    let mut v = Vec::new();
    let bytes = len.saturating_mul(std::mem::size_of::<T>());
    v.try_reserve_exact(len)
        .map_err(|_| EngineError::Limit(format!("{bytes} バイトを確保できません")))?;
    v.resize(len, val);
    Ok(v)
}

/// 連続座標 `coord` に対する `lanczos3` の 1 軸 6 タップの重み（`docs/editing.md` §19.5 凍結式）。
///
/// 画素 `base - 2 ..= base + 3` の 6 タップに対応する正規化済み `f32` 重み（和 1.0）を返す。
/// - `u = coord - 0.5`、`base = floor(u)`、`f = u - base`。IEEE 754 丸めで `u ∈ [-2^-53, 0)` のとき
///   `f == 1.0` となる特異点は `base += 1; f = 0` に正規化する。
/// - `f > 0.5` のときは `g = 1 - f ∈ [0, 0.5]` で計算してから 6 要素を逆順反転し、
///   `f → 1` 近傍の桁落ちを根絶するとともに左右対称性をビット単位で保証する。
/// - `g ≤ 1e-15` のときは `0/0 = NaN` を防ぎ中心タップ 1 点へ厳密収束させる。
pub(crate) fn lanczos3_weights(coord: f64) -> (i64, [f32; 6]) {
    let u = coord - 0.5;
    let mut base_f = u.floor();
    let mut f = u - base_f;
    if f >= 1.0 {
        base_f += 1.0;
        f = 0.0;
    }
    let base = base_f as i64;
    let flip = f > 0.5;
    let g = if flip { 1.0 - f } else { f };
    if g <= 1e-15 {
        let mut w = [0.0f32; 6];
        w[if flip { 3 } else { 2 }] = 1.0;
        return (base, w);
    }
    const SQRT3_HALF: f64 = 0.866_025_403_784_438_6; // √3 / 2
    let pi_g = std::f64::consts::PI * g;
    let pi_g3 = pi_g / 3.0;
    let s1 = math::sin(pi_g);
    let s3 = math::sin(pi_g3);
    let c3 = math::cos(pi_g3);
    let hc3 = SQRT3_HALF * c3;
    let half_s3 = 0.5 * s3;
    // m ∈ {-2, -1, 0, 1, 2, 3}、距離 d = m - g。定数 3/π² は正規化で約分されるため省略して凍結。
    let num = [
        (-s1) * (-hc3 + half_s3),
        s1 * (-hc3 - half_s3),
        (-s1) * (-s3),
        s1 * (hc3 - half_s3),
        (-s1) * (hc3 + half_s3),
        s1 * s3,
    ];
    let mut raw = [0.0f64; 6];
    let mut sum = 0.0f64;
    for (idx, m) in (-2..=3).enumerate() {
        let d = f64::from(m) - g;
        let v = num[idx] / (d * d);
        raw[idx] = v;
        sum += v;
    }
    let mut w = [0.0f32; 6];
    for i in 0..6 {
        w[i] = (raw[i] / sum) as f32;
    }
    if flip {
        w.reverse();
    }
    (base, w)
}

/// 連続座標 `coord` に対する `bilinear` の 1 軸 2 タップ分解（画素 `base`・`base + 1` と重み `[1 - f, f]`）。
#[inline]
fn bilinear_weights(coord: f64) -> (i64, f32, f32) {
    let u = coord - 0.5;
    let mut base_f = u.floor();
    let mut f = u - base_f;
    if f >= 1.0 {
        base_f += 1.0;
        f = 0.0;
    }
    (base_f as i64, (1.0 - f) as f32, f as f32)
}

#[inline]
fn clamp01(x: f32) -> f32 {
    if x > 1.0 {
        1.0
    } else if x >= 0.0 {
        x
    } else {
        0.0
    }
}

/// 90° 倍数で `rotate90` と完全等価でない経路（`±90° crop/keep`・`size` 指定時）の整数タイル描画。
#[allow(clippy::too_many_arguments)]
fn rotate_right_centered(
    px: &Raster,
    ra: RightAngle,
    ow: u32,
    oh: u32,
    out_fmt: PixelFormat,
    clamp_edge: bool,
    mon: &dyn Monitor,
    region: Option<(&Tiles, Option<&Raster>)>,
) -> Result<Raster, EngineError> {
    let (iw, ih) = (px.width(), px.height());
    let in_fmt = px.format();
    let (in_bpp, out_bpp) = (px.bpp(), out_fmt.bytes_per_pixel());
    let in_palette = px.palette().map(|p| p.colors.as_slice());
    let out_palette = (out_fmt == PixelFormat::Indexed8)
        .then(|| px.palette().map(|p| (**p).clone()))
        .flatten();
    let (_, rw, rh) = right_angle_affine(ra, iw, ih);
    let ox = anchor_offset(i64::from(ow), i64::from(rw), 1)
        .ok_or_else(|| EngineError::Internal("中心の位置があふれました".into()))?;
    let oy = anchor_offset(i64::from(oh), i64::from(rh), 1)
        .ok_or_else(|| EngineError::Internal("中心の位置があふれました".into()))?;
    let (rw_i, rh_i) = (i64::from(rw), i64::from(rh));
    let (iw_i, ih_i) = (i64::from(iw), i64::from(ih));

    let map_to_src = move |rx: i64, ry: i64| -> (i64, i64) {
        match ra {
            RightAngle::Zero => (rx, ry),
            RightAngle::Cw90 => (ry, ih_i - 1 - rx),
            RightAngle::Ccw90 => (iw_i - 1 - ry, rx),
            RightAngle::Half180 => (iw_i - 1 - rx, ih_i - 1 - ry),
        }
    };

    let tile = move |t: IRect, out: &mut [u8]| -> Result<(), EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        // タイル内の回転後座標範囲 [rx0, rx1) × [ry0, ry1)
        let (rx0, rx1) = (t.x - ox, t.right() - ox);
        let (ry0, ry1) = (t.y - oy, t.bottom() - oy);
        let (vx0, vx1, vy0, vy1) = if clamp_edge {
            (
                rx0.clamp(0, rw_i - 1),
                (rx1 - 1).clamp(0, rw_i - 1),
                ry0.clamp(0, rh_i - 1),
                (ry1 - 1).clamp(0, rh_i - 1),
            )
        } else {
            let ax0 = rx0.max(0);
            let ax1 = rx1.min(rw_i);
            let ay0 = ry0.max(0);
            let ay1 = ry1.min(rh_i);
            if ax0 >= ax1 || ay0 >= ay1 {
                out.fill(0);
                return Ok(());
            }
            (ax0, ax1 - 1, ay0, ay1 - 1)
        };
        let corners = [
            map_to_src(vx0, vy0),
            map_to_src(vx1, vy0),
            map_to_src(vx0, vy1),
            map_to_src(vx1, vy1),
        ];
        let sx0 = corners.iter().map(|c| c.0).min().unwrap_or(0);
        let sx1 = corners.iter().map(|c| c.0).max().unwrap_or(0);
        let sy0 = corners.iter().map(|c| c.1).min().unwrap_or(0);
        let sy1 = corners.iter().map(|c| c.1).max().unwrap_or(0);
        let src_rect = IRect::new(sx0, sy0, (sx1 - sx0 + 1) as u32, (sy1 - sy0 + 1) as u32);
        let raw_len = src_rect.w as usize * src_rect.h as usize * in_bpp;
        let mut raw = alloc_vec(raw_len, 0u8)?;
        px.read_rect(src_rect, &mut raw)?;
        if !clamp_edge {
            out.fill(0);
        }
        let src_row = src_rect.w as usize * in_bpp;
        let out_row = t.w as usize * out_bpp;
        for dy in 0..t.h as usize {
            if dy % 64 == 63 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let ry_raw = t.y + dy as i64 - oy;
            let ry = if clamp_edge {
                ry_raw.clamp(0, rh_i - 1)
            } else if ry_raw < 0 || ry_raw >= rh_i {
                continue;
            } else {
                ry_raw
            };
            let dst_line = &mut out[dy * out_row..(dy + 1) * out_row];
            for dx in 0..t.w as usize {
                let rx_raw = t.x + dx as i64 - ox;
                let rx = if clamp_edge {
                    rx_raw.clamp(0, rw_i - 1)
                } else if rx_raw < 0 || rx_raw >= rw_i {
                    continue;
                } else {
                    rx_raw
                };
                let (sx, sy) = map_to_src(rx, ry);
                let s = (sy - sy0) as usize * src_row + (sx - sx0) as usize * in_bpp;
                let d = dx * out_bpp;
                if in_fmt == out_fmt {
                    dst_line[d..d + out_bpp].copy_from_slice(&raw[s..s + in_bpp]);
                } else {
                    convert_pixel(
                        in_fmt,
                        in_palette,
                        &raw[s..s + in_bpp],
                        out_fmt,
                        [0, 0, 0],
                        &mut dst_line[d..d + out_bpp],
                    )?;
                }
            }
        }
        Ok(())
    };

    match region {
        None => Raster::from_tile_fn(ow, oh, out_fmt, out_palette, mon, tile),
        Some((pick, base)) => {
            Raster::from_tiles_picked(ow, oh, out_fmt, out_palette, mon, pick, base, tile)
        }
    }
}

/// 任意角度のタイル 1 枚を描く本体（`force_safe` はテスト用：内部高速パスと境界安全パスのビット一致照合に使う）。
#[allow(clippy::too_many_arguments)]
fn rotate_arbitrary(
    px: &Raster,
    angle: f64,
    filter: RotateFilter,
    ow: u32,
    oh: u32,
    out_fmt: PixelFormat,
    clamp_edge: bool,
    mon: &dyn Monitor,
    region: Option<(&Tiles, Option<&Raster>)>,
    force_safe: bool,
) -> Result<Raster, EngineError> {
    let (iw, ih) = (px.width(), px.height());
    let in_size = Size { w: iw, h: ih };
    let out_size = Size { w: ow, h: oh };
    let in_fmt = px.format();
    let in_bpp = px.bpp();
    let out_bpp = out_fmt.bytes_per_pixel();
    let palette = px.palette().map(|p| p.colors.as_slice());
    let gray = is_gray(in_fmt);
    let nc: usize = if gray { 1 } else { 3 };
    let ch = nc + 1;
    let src_max = channel_max(in_fmt) as f32;
    let dst_max = channel_max(out_fmt);
    let src_t = linear::tables(is_16(in_fmt));
    let dst_t = linear::tables(is_16(out_fmt));
    let radius = filter.radius();
    let theta = angle * std::f64::consts::PI / 180.0;
    let cos_t = math::cos(theta);
    let sin_t = math::sin(theta);
    let half_iw = f64::from(iw) * 0.5;
    let half_ih = f64::from(ih) * 0.5;
    let half_ow = f64::from(ow) * 0.5;
    let half_oh = f64::from(oh) * 0.5;
    let iw_i = i64::from(iw);
    let ih_i = i64::from(ih);

    let tile = move |t: IRect, out: &mut [u8]| -> Result<(), EngineError> {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let Some(read_rect) = rotate_backward_rect(t, angle, radius, clamp_edge, in_size, out_size)
        else {
            return Err(EngineError::Internal(
                "回転の入力範囲を求められませんでした".into(),
            ));
        };
        if read_rect.w == 0 || read_rect.h == 0 {
            out.fill(0);
            return Ok(());
        }

        let (rx0, ry0) = (read_rect.x, read_rect.y);
        let (rw, rh) = (read_rect.w as usize, read_rect.h as usize);
        let raw_len = rw
            .checked_mul(rh)
            .and_then(|n| n.checked_mul(in_bpp))
            .ok_or_else(|| EngineError::Limit("作業領域の大きさが上限を超えます".into()))?;
        let mut raw = alloc_vec(raw_len, 0u8)?;
        px.read_rect(read_rect, &mut raw)?;

        let out_row = t.w as usize * out_bpp;

        // 最近傍は線形光へ変換せず、読んだ raw から直接写す
        if filter == RotateFilter::Nearest {
            if !clamp_edge {
                out.fill(0);
            }
            let src_row = rw * in_bpp;
            let (rx_end, ry_end) = (rx0 + rw as i64 - 1, ry0 + rh as i64 - 1);
            for oy in 0..t.h as usize {
                if oy % 32 == 31 && mon.canceled() {
                    return Err(EngineError::Canceled);
                }
                let dy = (t.y as f64 + oy as f64 + 0.5) - half_oh;
                let base_sx = half_iw + sin_t * dy;
                let base_sy = half_ih + cos_t * dy;
                let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];
                for ox in 0..t.w as usize {
                    let dx = (t.x as f64 + ox as f64 + 0.5) - half_ow;
                    let sx = base_sx + cos_t * dx;
                    let sy = base_sy - sin_t * dx;
                    let ix = sx.floor() as i64;
                    let iy = sy.floor() as i64;
                    let (cx, cy) = if clamp_edge {
                        (ix.clamp(0, iw_i - 1), iy.clamp(0, ih_i - 1))
                    } else if ix < 0 || ix >= iw_i || iy < 0 || iy >= ih_i {
                        continue;
                    } else {
                        (ix, iy)
                    };
                    let lx = (cx.clamp(rx0, rx_end) - rx0) as usize;
                    let ly = (cy.clamp(ry0, ry_end) - ry0) as usize;
                    let s = ly * src_row + lx * in_bpp;
                    let d = ox * out_bpp;
                    if in_fmt == out_fmt {
                        dst_line[d..d + out_bpp].copy_from_slice(&raw[s..s + in_bpp]);
                    } else {
                        convert_pixel(
                            in_fmt,
                            palette,
                            &raw[s..s + in_bpp],
                            out_fmt,
                            [0, 0, 0],
                            &mut dst_line[d..d + out_bpp],
                        )?;
                    }
                }
            }
            return Ok(());
        }

        // 平滑フィルタ（bilinear・lanczos3）：有効入力矩形 read_rect のみを線形光乗算済み f32 へ展開
        let lin_len = rw
            .checked_mul(rh)
            .and_then(|n| n.checked_mul(ch))
            .ok_or_else(|| EngineError::Limit("作業領域の大きさが上限を超えます".into()))?;
        let mut lin = alloc_vec(lin_len, 0.0f32)?;
        decode_to_linear(in_fmt, palette, &src_t.dec, src_max, &raw, &mut lin)?;
        drop(raw);

        // タイル 4 隅の逆回転像から、全タップが [rx0, rx0+rw) × [ry0, ry0+rh) かつ [0, W) × [0, H) に
        // 完全内包される「内部タイル」かを判定（境界分岐を省く高速パス）
        let inner = !force_safe && {
            let corners = [
                (t.x as f64, t.y as f64),
                (t.right() as f64, t.y as f64),
                (t.x as f64, t.bottom() as f64),
                (t.right() as f64, t.bottom() as f64),
            ];
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for (px_c, py_c) in corners {
                let dx = px_c - half_ow;
                let dy = py_c - half_oh;
                let sx = half_iw + cos_t * dx + sin_t * dy;
                let sy = half_ih - sin_t * dx + cos_t * dy;
                min_x = math::min(min_x, sx);
                max_x = math::max(max_x, sx);
                min_y = math::min(min_y, sy);
                max_y = math::max(max_y, sy);
            }
            let (neg_r, pos_r) = match filter {
                RotateFilter::Bilinear => (1.0, 2.0),
                RotateFilter::Lanczos3 => (3.0, 4.0),
                RotateFilter::Nearest => (0.0, 1.0),
            };
            let lo_x = (min_x - neg_r).floor() as i64;
            let hi_x = (max_x + pos_r).ceil() as i64;
            let lo_y = (min_y - neg_r).floor() as i64;
            let hi_y = (max_y + pos_r).ceil() as i64;
            lo_x >= rx0
                && hi_x < rx0 + rw as i64
                && lo_y >= ry0
                && hi_y < ry0 + rh as i64
                && lo_x >= 0
                && hi_x < iw_i
                && lo_y >= 0
                && hi_y < ih_i
        };

        let rx_max = rx0 + rw as i64 - 1;
        let ry_max = ry0 + rh as i64 - 1;
        let lin_row = rw * ch;
        let iw_f = f64::from(iw);
        let ih_f = f64::from(ih);
        let safe_x_min = rx0.max(0);
        let safe_x_max = rx_max.min(iw_i - 1);
        let safe_y_min = ry0.max(0);
        let safe_y_max = ry_max.min(ih_i - 1);

        for oy in 0..t.h as usize {
            if oy % 32 == 31 && mon.canceled() {
                return Err(EngineError::Canceled);
            }
            let dy = (t.y as f64 + oy as f64 + 0.5) - half_oh;
            let base_sx = half_iw + sin_t * dy;
            let base_sy = half_ih + cos_t * dy;
            let dst_line = &mut out[oy * out_row..(oy + 1) * out_row];

            match filter {
                RotateFilter::Bilinear => {
                    for ox in 0..t.w as usize {
                        let dx = (t.x as f64 + ox as f64 + 0.5) - half_ow;
                        let sx = base_sx + cos_t * dx;
                        let sy = base_sy - sin_t * dx;
                        let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                        if !clamp_edge
                            && (sx < -1.5 || sx > iw_f + 1.5 || sy < -1.5 || sy > ih_f + 1.5)
                        {
                            dst_px.fill(0);
                            continue;
                        }
                        let (bx, wx0, wx1) = bilinear_weights(sx);
                        let (by, wy0, wy1) = bilinear_weights(sy);
                        if !clamp_edge && (bx + 1 < 0 || bx >= iw_i || by + 1 < 0 || by >= ih_i) {
                            dst_px.fill(0);
                            continue;
                        }
                        let in_bounds = inner
                            || (!force_safe
                                && bx >= safe_x_min
                                && bx < safe_x_max
                                && by >= safe_y_min
                                && by < safe_y_max);
                        let acc = if in_bounds {
                            let lx0 = (bx - rx0) as usize * ch;
                            let ly0 = (by - ry0) as usize * lin_row;
                            let r0 = &lin[ly0..ly0 + lin_row];
                            let r1 = &lin[ly0 + lin_row..ly0 + 2 * lin_row];
                            if ch == 4 {
                                bilinear_inner_4(r0, r1, lx0, wx0, wx1, wy0, wy1)
                            } else {
                                bilinear_inner_2(r0, r1, lx0, wx0, wx1, wy0, wy1)
                            }
                        } else {
                            let mut acc = [0.0f32; 4];
                            let wx = [wx0, wx1];
                            let wy = [wy0, wy1];
                            for (j, &wy_j) in wy.iter().enumerate() {
                                let iy = by + j as i64;
                                let row_off = if clamp_edge {
                                    let clamped = iy.clamp(0, ih_i - 1);
                                    debug_assert!(
                                        (ry0..=ry_max).contains(&clamped),
                                        "bilinear y {clamped} outside [{ry0}..={ry_max}]"
                                    );
                                    let cy = clamped.clamp(ry0, ry_max);
                                    Some((cy - ry0) as usize * lin_row)
                                } else if iy >= 0 && iy < ih_i {
                                    debug_assert!(
                                        (ry0..=ry_max).contains(&iy),
                                        "bilinear y {iy} outside [{ry0}..={ry_max}]"
                                    );
                                    Some((iy.clamp(ry0, ry_max) - ry0) as usize * lin_row)
                                } else {
                                    None
                                };
                                let Some(row_off) = row_off else {
                                    continue;
                                };
                                let mut h = [0.0f32; 4];
                                for (i, &wx_i) in wx.iter().enumerate() {
                                    let ix = bx + i as i64;
                                    let col = if clamp_edge {
                                        let clamped = ix.clamp(0, iw_i - 1);
                                        debug_assert!(
                                            (rx0..=rx_max).contains(&clamped),
                                            "bilinear x {clamped} outside [{rx0}..={rx_max}]"
                                        );
                                        let cx = clamped.clamp(rx0, rx_max);
                                        Some((cx - rx0) as usize * ch)
                                    } else if ix >= 0 && ix < iw_i {
                                        debug_assert!(
                                            (rx0..=rx_max).contains(&ix),
                                            "bilinear x {ix} outside [{rx0}..={rx_max}]"
                                        );
                                        Some((ix.clamp(rx0, rx_max) - rx0) as usize * ch)
                                    } else {
                                        None
                                    };
                                    if let Some(col) = col {
                                        let p = &lin[row_off + col..row_off + col + ch];
                                        for k in 0..ch {
                                            h[k] += wx_i * p[k];
                                        }
                                    }
                                }
                                for k in 0..ch {
                                    acc[k] += wy_j * h[k];
                                }
                            }
                            acc
                        };
                        write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
                    }
                }
                RotateFilter::Lanczos3 => {
                    for ox in 0..t.w as usize {
                        let dx = (t.x as f64 + ox as f64 + 0.5) - half_ow;
                        let sx = base_sx + cos_t * dx;
                        let sy = base_sy - sin_t * dx;
                        let dst_px = &mut dst_line[ox * out_bpp..(ox + 1) * out_bpp];
                        // 全 6 タップが入力矩形の完全に外（`base + 3 < 0` または `base - 2 >= dim`）なら三角関数を省く
                        if !clamp_edge
                            && (sx < -3.5 || sx > iw_f + 3.5 || sy < -3.5 || sy > ih_f + 3.5)
                        {
                            dst_px.fill(0);
                            continue;
                        }
                        let (bx, wx) = lanczos3_weights(sx);
                        let (by, wy) = lanczos3_weights(sy);
                        if !clamp_edge
                            && (bx + 3 < 0 || bx - 2 >= iw_i || by + 3 < 0 || by - 2 >= ih_i)
                        {
                            dst_px.fill(0);
                            continue;
                        }
                        let in_bounds = inner
                            || (!force_safe
                                && bx - 2 >= safe_x_min
                                && bx + 3 <= safe_x_max
                                && by - 2 >= safe_y_min
                                && by + 3 <= safe_y_max);
                        let acc = if in_bounds {
                            let lx_start = (bx - 2 - rx0) as usize * ch;
                            let ly_start = (by - 2 - ry0) as usize;
                            if ch == 4 {
                                lanczos3_inner_4(&lin, lin_row, lx_start, ly_start, &wx, &wy)
                            } else {
                                lanczos3_inner_2(&lin, lin_row, lx_start, ly_start, &wx, &wy)
                            }
                        } else {
                            let mut acc = [0.0f32; 4];
                            for (j, &wy_j) in wy.iter().enumerate() {
                                let iy = by - 2 + j as i64;
                                let row_off = if clamp_edge {
                                    let clamped = iy.clamp(0, ih_i - 1);
                                    debug_assert!(
                                        (ry0..=ry_max).contains(&clamped),
                                        "lanczos3 y {clamped} outside [{ry0}..={ry_max}]"
                                    );
                                    let cy = clamped.clamp(ry0, ry_max);
                                    Some((cy - ry0) as usize * lin_row)
                                } else if iy >= 0 && iy < ih_i {
                                    debug_assert!(
                                        (ry0..=ry_max).contains(&iy),
                                        "lanczos3 y {iy} outside [{ry0}..={ry_max}]"
                                    );
                                    Some((iy.clamp(ry0, ry_max) - ry0) as usize * lin_row)
                                } else {
                                    None
                                };
                                let Some(row_off) = row_off else {
                                    continue;
                                };
                                let mut h = [0.0f32; 4];
                                for (i, &wx_i) in wx.iter().enumerate() {
                                    let ix = bx - 2 + i as i64;
                                    let col = if clamp_edge {
                                        let clamped = ix.clamp(0, iw_i - 1);
                                        debug_assert!(
                                            (rx0..=rx_max).contains(&clamped),
                                            "lanczos3 x {clamped} outside [{rx0}..={rx_max}]"
                                        );
                                        let cx = clamped.clamp(rx0, rx_max);
                                        Some((cx - rx0) as usize * ch)
                                    } else if ix >= 0 && ix < iw_i {
                                        debug_assert!(
                                            (rx0..=rx_max).contains(&ix),
                                            "lanczos3 x {ix} outside [{rx0}..={rx_max}]"
                                        );
                                        Some((ix.clamp(rx0, rx_max) - rx0) as usize * ch)
                                    } else {
                                        None
                                    };
                                    if let Some(col) = col {
                                        let p = &lin[row_off + col..row_off + col + ch];
                                        for k in 0..ch {
                                            h[k] += wx_i * p[k];
                                        }
                                    }
                                }
                                for k in 0..ch {
                                    acc[k] += wy_j * h[k];
                                }
                            }
                            acc
                        };
                        write_linear_pixel(out_fmt, dst_t, dst_max, acc, dst_px);
                    }
                }
                RotateFilter::Nearest => unreachable!(),
            }
        }
        Ok(())
    };

    match region {
        None => Raster::from_tile_fn(ow, oh, out_fmt, None, mon, tile),
        Some((pick, base)) => {
            Raster::from_tiles_picked(ow, oh, out_fmt, None, mon, pick, base, tile)
        }
    }
}

/// 入力矩形 `raw` を線形光乗算済み `f32`（`ch = 2` または `4`）へ展開する（形式特化・ビット一致）。
fn decode_to_linear(
    in_fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    dec: &[f32],
    src_max: f32,
    raw: &[u8],
    lin: &mut [f32],
) -> Result<(), EngineError> {
    match in_fmt {
        PixelFormat::Rgb8 => {
            for (p, l) in raw
                .as_chunks::<3>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<4>().0.iter_mut())
            {
                l[0] = dec[usize::from(p[0])];
                l[1] = dec[usize::from(p[1])];
                l[2] = dec[usize::from(p[2])];
                l[3] = 1.0;
            }
        }
        PixelFormat::Rgba8 => {
            for (p, l) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<4>().0.iter_mut())
            {
                let a = f32::from(p[3]) / src_max;
                l[0] = dec[usize::from(p[0])] * a;
                l[1] = dec[usize::from(p[1])] * a;
                l[2] = dec[usize::from(p[2])] * a;
                l[3] = a;
            }
        }
        PixelFormat::Rgb16 => {
            for (p, l) in raw
                .as_chunks::<6>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<4>().0.iter_mut())
            {
                l[0] = dec[usize::from(u16::from_le_bytes([p[0], p[1]]))];
                l[1] = dec[usize::from(u16::from_le_bytes([p[2], p[3]]))];
                l[2] = dec[usize::from(u16::from_le_bytes([p[4], p[5]]))];
                l[3] = 1.0;
            }
        }
        PixelFormat::Rgba16 => {
            for (p, l) in raw
                .as_chunks::<8>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<4>().0.iter_mut())
            {
                let a = f32::from(u16::from_le_bytes([p[6], p[7]])) / src_max;
                l[0] = dec[usize::from(u16::from_le_bytes([p[0], p[1]]))] * a;
                l[1] = dec[usize::from(u16::from_le_bytes([p[2], p[3]]))] * a;
                l[2] = dec[usize::from(u16::from_le_bytes([p[4], p[5]]))] * a;
                l[3] = a;
            }
        }
        PixelFormat::Gray8 => {
            for (&p, l) in raw.iter().zip(lin.as_chunks_mut::<2>().0.iter_mut()) {
                l[0] = dec[usize::from(p)];
                l[1] = 1.0;
            }
        }
        PixelFormat::GrayA8 => {
            for (p, l) in raw
                .as_chunks::<2>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<2>().0.iter_mut())
            {
                let a = f32::from(p[1]) / src_max;
                l[0] = dec[usize::from(p[0])] * a;
                l[1] = a;
            }
        }
        PixelFormat::Gray16 => {
            for (p, l) in raw
                .as_chunks::<2>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<2>().0.iter_mut())
            {
                l[0] = dec[usize::from(u16::from_le_bytes([p[0], p[1]]))];
                l[1] = 1.0;
            }
        }
        PixelFormat::GrayA16 => {
            for (p, l) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(lin.as_chunks_mut::<2>().0.iter_mut())
            {
                let a = f32::from(u16::from_le_bytes([p[2], p[3]])) / src_max;
                l[0] = dec[usize::from(u16::from_le_bytes([p[0], p[1]]))] * a;
                l[1] = a;
            }
        }
        PixelFormat::Indexed8 => {
            let colors =
                palette.ok_or_else(|| EngineError::Internal("パレットがありません".into()))?;
            for (&idx, l) in raw.iter().zip(lin.as_chunks_mut::<4>().0.iter_mut()) {
                let c = colors.get(usize::from(idx)).ok_or_else(|| {
                    EngineError::Internal("パレットにない番号の画素があります".into())
                })?;
                let a = f32::from(c[3]) / src_max;
                l[0] = dec[usize::from(c[0])] * a;
                l[1] = dec[usize::from(c[1])] * a;
                l[2] = dec[usize::from(c[2])] * a;
                l[3] = a;
            }
        }
    }
    Ok(())
}

#[inline]
fn bilinear_inner_4(
    r0: &[f32],
    r1: &[f32],
    lx0: usize,
    wx0: f32,
    wx1: f32,
    wy0: f32,
    wy1: f32,
) -> [f32; 4] {
    let p00 = &r0[lx0..lx0 + 4];
    let p01 = &r0[lx0 + 4..lx0 + 8];
    let p10 = &r1[lx0..lx0 + 4];
    let p11 = &r1[lx0 + 4..lx0 + 8];
    let mut acc = [0.0f32; 4];
    for k in 0..4 {
        let h0 = wx0 * p00[k] + wx1 * p01[k];
        let h1 = wx0 * p10[k] + wx1 * p11[k];
        acc[k] = wy0 * h0 + wy1 * h1;
    }
    acc
}

#[inline]
fn bilinear_inner_2(
    r0: &[f32],
    r1: &[f32],
    lx0: usize,
    wx0: f32,
    wx1: f32,
    wy0: f32,
    wy1: f32,
) -> [f32; 4] {
    let h00 = wx0 * r0[lx0] + wx1 * r0[lx0 + 2];
    let h10 = wx0 * r1[lx0] + wx1 * r1[lx0 + 2];
    let h01 = wx0 * r0[lx0 + 1] + wx1 * r0[lx0 + 3];
    let h11 = wx0 * r1[lx0 + 1] + wx1 * r1[lx0 + 3];
    [wy0 * h00 + wy1 * h10, wy0 * h01 + wy1 * h11, 0.0, 0.0]
}

#[inline]
fn lanczos3_inner_4(
    lin: &[f32],
    lin_row: usize,
    lx_start: usize,
    ly_start: usize,
    wx: &[f32; 6],
    wy: &[f32; 6],
) -> [f32; 4] {
    let mut acc = [0.0f32; 4];
    for (j, &wy_j) in wy.iter().enumerate() {
        let r = &lin[(ly_start + j) * lin_row + lx_start..];
        let mut h = [0.0f32; 4];
        for (i, &wx_i) in wx.iter().enumerate() {
            let p = &r[i * 4..i * 4 + 4];
            h[0] += wx_i * p[0];
            h[1] += wx_i * p[1];
            h[2] += wx_i * p[2];
            h[3] += wx_i * p[3];
        }
        acc[0] += wy_j * h[0];
        acc[1] += wy_j * h[1];
        acc[2] += wy_j * h[2];
        acc[3] += wy_j * h[3];
    }
    acc
}

#[inline]
fn lanczos3_inner_2(
    lin: &[f32],
    lin_row: usize,
    lx_start: usize,
    ly_start: usize,
    wx: &[f32; 6],
    wy: &[f32; 6],
) -> [f32; 4] {
    let mut acc = [0.0f32; 4];
    for (j, &wy_j) in wy.iter().enumerate() {
        let r = &lin[(ly_start + j) * lin_row + lx_start..];
        let mut h0 = 0.0f32;
        let mut h1 = 0.0f32;
        for (i, &wx_i) in wx.iter().enumerate() {
            let o = i * 2;
            h0 += wx_i * r[o];
            h1 += wx_i * r[o + 1];
        }
        acc[0] += wy_j * h0;
        acc[1] += wy_j * h1;
    }
    acc
}

/// 線形光乗算済み畳み込み結果 `acc` を出力画素バイト列へ符号化する（形式特化・ビット一致）。
#[inline]
fn write_linear_pixel(
    out_fmt: PixelFormat,
    dst_t: &linear::Tables,
    dst_max: u32,
    acc: [f32; 4],
    dst_px: &mut [u8],
) {
    match out_fmt {
        PixelFormat::Rgb8 => {
            let a = clamp01(acc[3]);
            if a > 0.0 {
                dst_px[0] = dst_t.encode(clamp01(acc[0] / a)) as u8;
                dst_px[1] = dst_t.encode(clamp01(acc[1] / a)) as u8;
                dst_px[2] = dst_t.encode(clamp01(acc[2] / a)) as u8;
            } else {
                dst_px[0] = 0;
                dst_px[1] = 0;
                dst_px[2] = 0;
            }
        }
        PixelFormat::Rgba8 => {
            let a = clamp01(acc[3]);
            if a > 0.0 {
                dst_px[0] = dst_t.encode(clamp01(acc[0] / a)) as u8;
                dst_px[1] = dst_t.encode(clamp01(acc[1] / a)) as u8;
                dst_px[2] = dst_t.encode(clamp01(acc[2] / a)) as u8;
                dst_px[3] = ((a * dst_max as f32 + 0.5) as u32).min(dst_max) as u8;
            } else {
                dst_px.fill(0);
            }
        }
        PixelFormat::Rgb16 => {
            let a = clamp01(acc[3]);
            if a > 0.0 {
                let r = dst_t.encode(clamp01(acc[0] / a)) as u16;
                let g = dst_t.encode(clamp01(acc[1] / a)) as u16;
                let b = dst_t.encode(clamp01(acc[2] / a)) as u16;
                dst_px[0..2].copy_from_slice(&r.to_le_bytes());
                dst_px[2..4].copy_from_slice(&g.to_le_bytes());
                dst_px[4..6].copy_from_slice(&b.to_le_bytes());
            } else {
                dst_px.fill(0);
            }
        }
        PixelFormat::Rgba16 => {
            let a = clamp01(acc[3]);
            if a > 0.0 {
                let r = dst_t.encode(clamp01(acc[0] / a)) as u16;
                let g = dst_t.encode(clamp01(acc[1] / a)) as u16;
                let b = dst_t.encode(clamp01(acc[2] / a)) as u16;
                let av = ((a * dst_max as f32 + 0.5) as u32).min(dst_max) as u16;
                dst_px[0..2].copy_from_slice(&r.to_le_bytes());
                dst_px[2..4].copy_from_slice(&g.to_le_bytes());
                dst_px[4..6].copy_from_slice(&b.to_le_bytes());
                dst_px[6..8].copy_from_slice(&av.to_le_bytes());
            } else {
                dst_px.fill(0);
            }
        }
        PixelFormat::Gray8 => {
            let a = clamp01(acc[1]);
            dst_px[0] = if a > 0.0 {
                dst_t.encode(clamp01(acc[0] / a)) as u8
            } else {
                0
            };
        }
        PixelFormat::GrayA8 => {
            let a = clamp01(acc[1]);
            if a > 0.0 {
                dst_px[0] = dst_t.encode(clamp01(acc[0] / a)) as u8;
                dst_px[1] = ((a * dst_max as f32 + 0.5) as u32).min(dst_max) as u8;
            } else {
                dst_px[0] = 0;
                dst_px[1] = 0;
            }
        }
        PixelFormat::Gray16 => {
            let a = clamp01(acc[1]);
            let y = if a > 0.0 {
                dst_t.encode(clamp01(acc[0] / a)) as u16
            } else {
                0
            };
            dst_px[0..2].copy_from_slice(&y.to_le_bytes());
        }
        PixelFormat::GrayA16 => {
            let a = clamp01(acc[1]);
            if a > 0.0 {
                let y = dst_t.encode(clamp01(acc[0] / a)) as u16;
                let av = ((a * dst_max as f32 + 0.5) as u32).min(dst_max) as u16;
                dst_px[0..2].copy_from_slice(&y.to_le_bytes());
                dst_px[2..4].copy_from_slice(&av.to_le_bytes());
            } else {
                dst_px.fill(0);
            }
        }
        PixelFormat::Indexed8 => {
            // 任意角平滑フィルタの出力形式は必ず非パレット形式（smooth_format）のため到達しない
            dst_px.fill(0);
        }
    }
}

/// 全体の描画と範囲の描画の共通本体（値・写し方・上限チェックを共有）。
fn rotate_value(
    p: &RotateParams,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Applied, EngineError> {
    cx.check()?;
    let img = image_of(inputs[0], Rotate::ID)?;
    if let Err(issues) = check_size_param(p.size, cx.limits.max_dim) {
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
    // 極端なアスペクト比の expand（例：32768×1 の 45° → 23171×23171）を含め、確保前に上限を必ず確認する
    cx.limits.check(&out_shape).map_err(EngineError::Limit)?;
    let (ow, oh) = (
        u32::try_from(ow_u64).map_err(|_| EngineError::Limit("出力が大きすぎます".into()))?,
        u32::try_from(oh_u64).map_err(|_| EngineError::Limit("出力が大きすぎます".into()))?,
    );

    let region_picked: Option<(Tiles, Option<&Raster>)> = match region {
        Some((tiles, base)) => Some((pick_of(tiles, 0, ow, oh), base_image(base)?)),
        None => None,
    };

    // 1. 0° かつ size なし：完全恒等（タイル共有）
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
        });
    }

    // 2. image.rotate90 と完全等価（expand ±90°・全 canvas ±180°、size なし）
    if let Some(turn) = rotate90_turn(p) {
        let px = match &region_picked {
            None => rotate_raster(&img.px, turn, cx.mon)?,
            Some((pick, base)) => rotate_raster_picked(&img.px, turn, cx.mon, pick, *base)?,
        };
        return Ok(Applied {
            value: Value::Image(Arc::new(Image {
                px,
                meta: img.meta.clone(),
            })),
            space: Some(rotate90_space(turn, iw, ih)),
            time: None,
        });
    }

    let clamp_edge = p.canvas == RotateCanvas::Crop;
    let region_ref = region_picked.as_ref().map(|(pick, base)| (pick, *base));

    // 3. その他の 90° 倍数（±90° crop/keep、または size 指定時）：整数コピー＋中心揃え
    let px = if let Some(ra) = right_angle(p.angle) {
        rotate_right_centered(&img.px, ra, ow, oh, out_fmt, clamp_edge, cx.mon, region_ref)?
    } else {
        // 4. 任意角度（平滑フィルタのみ線形光で畳み込む）
        if p.filter != RotateFilter::Nearest {
            warn_assumed_linear(cx, &img.meta, None);
        }
        rotate_arbitrary(
            &img.px, p.angle, p.filter, ow, oh, out_fmt, clamp_edge, cx.mon, region_ref, false,
        )?
    };

    Ok(Applied {
        value: Value::Image(Arc::new(Image {
            px,
            meta: img.meta.clone(),
        })),
        space: Some(SpaceMap::Reset),
        time: None,
    })
}

impl Op for Rotate {
    const ID: &'static str = "image.rotate";
    const VERSION: u16 = 1;
    type Params = RotateParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "image",
                accepts: &[ValueKind::Image],
                optional: false,
            }],
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn infer(p: &RotateParams, inputs: &[Shape], cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        check_size_param(p.size, cx.limits.max_dim)?;
        let (ow, oh) = infer_dims(p, w, h, cx.limits.max_dim);
        let out_fmt = out_format(p, fmt);
        let key = if p.size.is_some() { "size" } else { "angle" };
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
        } else if let Some(turn) = rotate90_turn(p) {
            match exact_size(w, h) {
                Some(s) => rotate90_space(turn, s.w, s.h),
                None => SpaceMap::Unknown,
            }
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
        p: &RotateParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        rotate_value(p, inputs, cx, None)
    }

    fn numeric_for(p: &RotateParams) -> Numeric {
        if right_angle(p.angle).is_some() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn work_bytes(p: &RotateParams, inputs: &[Shape], _out: &Shape) -> Work {
        if is_identity(p) || right_angle(p.angle).is_some() {
            return Work::ZERO;
        }
        let Some(Shape::Image { w, h, fmt }) = inputs.first().copied() else {
            return Work::ZERO;
        };
        // 45° 回転で 256×256 タイルを逆写しした最大切り出し窓の 1 辺：⌈256√2⌉ + 2(r + 1) + 2
        let r = u64::from(p.filter.radius());
        let max_side = 363u64
            .saturating_add(2 * (r + 1))
            .saturating_add(2)
            .max(u64::from(TILE));
        let win_w = w.max().min(max_side);
        let win_h = h.max().min(max_side);
        let win_px = win_w.saturating_mul(win_h);
        let raw_bytes = win_px.saturating_mul(fmt.bytes_per_pixel() as u64);
        let per_task = match p.filter {
            RotateFilter::Nearest => raw_bytes,
            RotateFilter::Bilinear | RotateFilter::Lanczos3 => {
                let ch = if is_gray(fmt) { 2u64 } else { 4u64 };
                let lin_bytes = win_px.saturating_mul(ch * 4);
                raw_bytes.saturating_add(lin_bytes)
            }
        };
        Work {
            shared: 0,
            per_task,
        }
    }

    fn examples() -> Vec<Example<RotateParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "identity-zero",
                params: RotateParams::default(),
                inputs: vec![noise(24, 16, PixelFormat::Rgb8, 240)],
            },
            Example {
                name: "cw90-expand-sheet",
                params: RotateParams {
                    angle: 90.0,
                    canvas: RotateCanvas::Expand,
                    filter: RotateFilter::Bilinear,
                    size: None,
                },
                inputs: vec![InputGen::Sheet {
                    cols: 3,
                    rows: 2,
                    cell: 8,
                }],
            },
            Example {
                name: "half180-indexed",
                params: RotateParams {
                    angle: 180.0,
                    canvas: RotateCanvas::Keep,
                    filter: RotateFilter::Nearest,
                    size: None,
                },
                inputs: vec![noise(13, 9, PixelFormat::Indexed8, 241)],
            },
            Example {
                name: "ccw90-crop-nonsquare",
                params: RotateParams {
                    angle: -90.0,
                    canvas: RotateCanvas::Crop,
                    filter: RotateFilter::Bilinear,
                    size: None,
                },
                inputs: vec![noise(31, 17, PixelFormat::Rgba8, 242)],
            },
            Example {
                name: "cw90-keep-rgb16",
                params: RotateParams {
                    angle: 90.0,
                    canvas: RotateCanvas::Keep,
                    filter: RotateFilter::Bilinear,
                    size: None,
                },
                inputs: vec![noise(20, 11, PixelFormat::Rgb16, 243)],
            },
            Example {
                name: "crop-bilinear-across-tiles",
                params: RotateParams {
                    angle: 12.5,
                    canvas: RotateCanvas::Crop,
                    filter: RotateFilter::Bilinear,
                    size: None,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgb8, 244)],
            },
            Example {
                name: "keep-lanczos3-rgba16",
                params: RotateParams {
                    angle: -23.75,
                    canvas: RotateCanvas::Keep,
                    filter: RotateFilter::Lanczos3,
                    size: None,
                },
                inputs: vec![noise(40, 30, PixelFormat::Rgba16, 245)],
            },
            Example {
                name: "expand-lanczos3-gray8",
                params: RotateParams {
                    angle: 37.25,
                    canvas: RotateCanvas::Expand,
                    filter: RotateFilter::Lanczos3,
                    size: None,
                },
                inputs: vec![noise(33, 21, PixelFormat::Gray8, 246)],
            },
            Example {
                name: "nearest-indexed-expand",
                params: RotateParams {
                    angle: -15.0,
                    canvas: RotateCanvas::Expand,
                    filter: RotateFilter::Nearest,
                    size: None,
                },
                inputs: vec![noise(18, 14, PixelFormat::Indexed8, 247)],
            },
            Example {
                name: "explicit-size-crop",
                params: RotateParams {
                    angle: 18.0,
                    canvas: RotateCanvas::Crop,
                    filter: RotateFilter::Bilinear,
                    size: Some(Size { w: 48, h: 36 }),
                },
                inputs: vec![noise(24, 20, PixelFormat::GrayA16, 248)],
            },
            Example {
                name: "obtuse-expand-lanczos3",
                params: RotateParams {
                    angle: -125.0,
                    canvas: RotateCanvas::Expand,
                    filter: RotateFilter::Lanczos3,
                    size: None,
                },
                inputs: vec![noise(35, 22, PixelFormat::Rgb8, 249)],
            },
        ]
    }

    const REGION: bool = true;

    fn reach(p: &RotateParams, inputs: &[Shape]) -> Reach {
        if is_identity(p) {
            return Reach::Same;
        }
        let Some(in_size) = inputs.first().and_then(exact_image_size) else {
            return Reach::Global;
        };
        let (ow_u64, oh_u64) = out_size_exact(p, u64::from(in_size.w), u64::from(in_size.h));
        let (Ok(ow), Ok(oh)) = (u32::try_from(ow_u64), u32::try_from(oh_u64)) else {
            return Reach::Global;
        };
        if ow == 0 || oh == 0 {
            return Reach::Global;
        }
        let out_size = Size { w: ow, h: oh };
        let clamp_edge = p.canvas == RotateCanvas::Crop;
        if let Some(ra) = right_angle(p.angle) {
            let (base_m, rw, rh) = right_angle_affine(ra, in_size.w, in_size.h);
            // crop で出力が回転後サイズを超える（端延長が発生する）場合は端クランプ対応の Reach::Rotate を使う
            if clamp_edge && (ow > rw || oh > rh) {
                return Reach::Rotate {
                    angle: p.angle,
                    radius: 0,
                    clamp_edge: true,
                    in_size,
                    out_size,
                };
            }
            let (Some(ox), Some(oy)) = (
                anchor_offset(i64::from(ow), i64::from(rw), 1),
                anchor_offset(i64::from(oh), i64::from(rh), 1),
            ) else {
                return Reach::Global;
            };
            let (Some(c), Some(f)) = (base_m.c.checked_add(ox), base_m.f.checked_add(oy)) else {
                return Reach::Global;
            };
            let m = IntAffine { c, f, ..base_m };
            return Reach::Affine {
                m,
                in_size,
                out_size,
            };
        }
        Reach::Rotate {
            angle: p.angle,
            radius: p.filter.radius(),
            clamp_edge,
            in_size,
            out_size,
        }
    }

    fn effect(p: &RotateParams, _inputs: &[Shape]) -> Area {
        if is_identity(p) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn param_change(old: &RotateParams, new: &RotateParams, _inputs: &[Shape]) -> Area {
        if old == new || (is_identity(old) && is_identity(new)) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn apply_region(
        p: &RotateParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(rotate_value(p, inputs, cx, Some((tiles, base))))
    }

    fn preview(_p: &RotateParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &RotateParams,
        level: u8,
        _inputs: &[Shape],
        full: &[Shape],
    ) -> RotateParams {
        let filter = match p.filter {
            RotateFilter::Lanczos3 => RotateFilter::Bilinear,
            other => other,
        };
        // 90° 倍数かつ size なしのうち、±90° crop 以外は段入力から自然に ⌈等倍/2^k⌉ になるため size: None を維持
        if p.size.is_none()
            && let Some(ra) = right_angle(p.angle)
            && !(matches!(ra, RightAngle::Cw90 | RightAngle::Ccw90)
                && p.canvas == RotateCanvas::Crop)
        {
            return RotateParams {
                angle: p.angle,
                canvas: p.canvas,
                filter,
                size: None,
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
            return RotateParams {
                angle: p.angle,
                canvas: p.canvas,
                filter,
                size: Some(Size { w, h }),
            };
        }
        let size = p.size.map(|s| Size {
            w: scale_len(s.w, level),
            h: scale_len(s.h, level),
        });
        RotateParams {
            angle: p.angle,
            canvas: p.canvas,
            filter,
            size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{Graph, InputId};
    use crate::limits::Limits;
    use crate::monitor::NoMonitor;
    use crate::ops::image::rotate90::{Rotate90, Rotate90Params};
    use crate::render::{Engine, InputValue};
    use crate::testing::{render_single, render_value};
    use std::collections::BTreeMap;

    fn naive_lanczos3(t: f64) -> f64 {
        if t == 0.0 {
            1.0
        } else if t.abs() < 3.0 {
            let pt = std::f64::consts::PI * t;
            let pt3 = pt / 3.0;
            (math::sin(pt) / pt) * (math::sin(pt3) / pt3)
        } else {
            0.0
        }
    }

    /// `lanczos3_weights` の特異点（`u ∈ [-2^-53, 0)`・整数中心・`f = 0.5`・`f → 1`）で NaN が出ず、
    /// 素朴な `sinc(t)·sinc(t/3)` と一致し、左右対称性をビット単位で満たす。
    #[test]
    fn lanczos3_weights_match_reference_and_are_symmetric() {
        let specials = [
            0.5 - f64::from_bits(0x3ca0_0000_0000_0000), // u = -2^-53
            0.5 - 1e-16,
            0.5 - 1e-15,
            0.5,
            0.5 + 1e-16,
            0.5 + 1e-15,
            1.0, // f = 0.5
            1.5 - 1e-16,
            1.5 - 1e-15,
            1.5,
            -0.5,
            -0.5 + 1e-16,
            -10.25,
        ];
        for &c in &specials {
            let (base, w) = lanczos3_weights(c);
            assert!(w.iter().all(|v| v.is_finite()), "c={c:?} w={w:?}");
            let sum: f32 = w.iter().sum();
            assert!((sum - 1.0).abs() < 1e-5, "c={c:?} sum={sum}");
            // 素朴参照と照合
            let mut r = [0.0f64; 6];
            let mut rsum = 0.0;
            for (i, m) in (-2..=3).enumerate() {
                let d = (base + m) as f64 + 0.5 - c;
                r[i] = naive_lanczos3(d);
                rsum += r[i];
            }
            for i in 0..6 {
                let want = (r[i] / rsum) as f32;
                assert!(
                    (w[i] - want).abs() <= 1e-6,
                    "c={c:?} i={i} got={} want={want}",
                    w[i]
                );
            }
        }
        // 0..1 を密に走査して対称性と精度を検証
        for k in 1..1000 {
            let f = f64::from(k) / 1000.0;
            let (b1, w1) = lanczos3_weights(10.5 + f);
            let (b2, mut w2) = lanczos3_weights(10.5 + (1.0 - f));
            assert_eq!((b1, b2), (10, 10));
            w2.reverse();
            assert_eq!(w1, w2, "f={f}");
        }
    }

    /// 0°（size なし）は全 9 形式・全 canvas で入力そのまま（タイル共有）。
    #[test]
    fn zero_degrees_is_exact_identity_with_shared_tiles() {
        for fmt in PixelFormat::ALL {
            let input = InputGen::Noise {
                w: 17,
                h: 13,
                fmt,
                seed: 5,
            }
            .generate()
            .unwrap();
            for canvas in [RotateCanvas::Crop, RotateCanvas::Keep, RotateCanvas::Expand] {
                let out = render_value(
                    Rotate::ID,
                    1,
                    serde_json::to_value(RotateParams {
                        angle: 0.0,
                        canvas,
                        filter: RotateFilter::Lanczos3,
                        size: None,
                    })
                    .unwrap(),
                    input.clone(),
                )
                .unwrap();
                assert_eq!(out, input, "{fmt:?} {canvas:?}");
                if let (Value::Image(a), Value::Image(b)) = (&input, &out) {
                    assert!(a.px.shares_tile(&b.px, 0, 0), "{fmt:?} {canvas:?}");
                }
            }
        }
    }

    /// `expand ±90°`・全 `canvas` の `±180°` は `image.rotate90` と画素・形式・メタデータとも完全一致する。
    #[test]
    fn right_angles_match_rotate90_exact() {
        let inputs = [
            InputGen::Noise {
                w: 23,
                h: 11,
                fmt: PixelFormat::Rgb8,
                seed: 1,
            },
            InputGen::Noise {
                w: 19,
                h: 29,
                fmt: PixelFormat::Indexed8,
                seed: 2,
            },
            InputGen::Noise {
                w: 15,
                h: 15,
                fmt: PixelFormat::Gray16,
                seed: 3,
            },
            InputGen::Sheet {
                cols: 3,
                rows: 2,
                cell: 8,
            },
        ];
        let cases = [
            (90.0, RotateCanvas::Expand, Turn::Cw),
            (-90.0, RotateCanvas::Expand, Turn::Ccw),
            (180.0, RotateCanvas::Crop, Turn::Half),
            (-180.0, RotateCanvas::Crop, Turn::Half),
            (180.0, RotateCanvas::Keep, Turn::Half),
            (180.0, RotateCanvas::Expand, Turn::Half),
        ];
        for make in &inputs {
            let v = make.generate().unwrap();
            for (angle, canvas, turn) in cases {
                let got = render_value(
                    Rotate::ID,
                    1,
                    serde_json::to_value(RotateParams {
                        angle,
                        canvas,
                        filter: RotateFilter::Lanczos3,
                        size: None,
                    })
                    .unwrap(),
                    v.clone(),
                )
                .unwrap();
                let want = render_value(
                    Rotate90::ID,
                    1,
                    serde_json::to_value(Rotate90Params { turn }).unwrap(),
                    v.clone(),
                )
                .unwrap();
                assert_eq!(got, want, "{make:?} {angle} {canvas:?}");
                assert_eq!(
                    got.digest().unwrap(),
                    want.digest().unwrap(),
                    "{make:?} {angle} {canvas:?}"
                );
            }
        }
    }

    /// 出力大きさの対称性（`±θ`・`180° − θ`・転置）・細長い画像の `crop`・`±90° crop` の整数式・`anchor_offset` 中心揃え。
    #[test]
    fn size_symmetry_and_edge_cases() {
        let atan34 = math::atan(3.0 / 4.0) * 180.0 / std::f64::consts::PI; // ≈ 36.86989764584402°
        for &(w, h) in &[
            (6000u64, 4000u64),
            (3, 1),
            (1, 1000),
            (1000, 1),
            (1, 1),
            (37, 23),
        ] {
            for canvas in [RotateCanvas::Crop, RotateCanvas::Keep, RotateCanvas::Expand] {
                for &angle in &[
                    0.01,
                    15.0,
                    atan34,
                    36.86989764584402,
                    45.0,
                    60.0,
                    89.99,
                    90.0,
                    135.0,
                    180.0,
                ] {
                    let p_pos = RotateParams {
                        angle,
                        canvas,
                        ..RotateParams::default()
                    };
                    let p_neg = RotateParams {
                        angle: -angle,
                        canvas,
                        ..RotateParams::default()
                    };
                    let (ow1, oh1) = out_size_exact(&p_pos, w, h);
                    let (ow2, oh2) = out_size_exact(&p_neg, w, h);
                    assert_eq!((ow1, oh1), (ow2, oh2), "{w}×{h} {angle} {canvas:?}");
                    assert!(ow1 >= 1 && oh1 >= 1);
                    let (sw, sh) = out_size_exact(&p_pos, h, w);
                    assert_eq!((ow1, oh1), (sh, sw), "transpose {w}×{h} {angle} {canvas:?}");
                    if angle > 0.0 && angle < 90.0 {
                        let p_sup = RotateParams {
                            angle: 180.0 - angle,
                            canvas,
                            ..RotateParams::default()
                        };
                        let p_sup_neg = RotateParams {
                            angle: -(180.0 - angle),
                            canvas,
                            ..RotateParams::default()
                        };
                        assert_eq!(
                            (ow1, oh1),
                            out_size_exact(&p_sup, w, h),
                            "180-θ {w}×{h} {angle} {canvas:?}"
                        );
                        assert_eq!(
                            (ow1, oh1),
                            out_size_exact(&p_sup_neg, w, h),
                            "-(180-θ) {w}×{h} {angle} {canvas:?}"
                        );
                    }
                }
            }
        }
        // ゼロ入力に対する防御（推論が弾くが直接呼ばれてもパニック・ゼロ除算しない）
        assert_eq!(out_size_exact(&RotateParams::default(), 0, 10), (1, 10));
        assert_eq!(out_size_exact(&RotateParams::default(), 10, 0), (10, 1));
        // 6000×4000 の 90° crop：4000 × ⌊16_000_000 / 6000⌋ = 4000 × 2666
        let p90c = RotateParams {
            angle: 90.0,
            canvas: RotateCanvas::Crop,
            ..RotateParams::default()
        };
        assert_eq!(out_size_exact(&p90c, 6000, 4000), (4000, 2666));
        assert_eq!(out_size_exact(&p90c, 4000, 6000), (2666, 4000));
        // 180° crop でも sin(π) 誤差で縮まない
        let p180c = RotateParams {
            angle: 180.0,
            canvas: RotateCanvas::Crop,
            ..RotateParams::default()
        };
        assert_eq!(out_size_exact(&p180c, 6000, 4000), (6000, 4000));
    }

    /// `Dim::AtMost` 入力（`trim_alpha` の後ろ）で `crop` 非単調ケース `(1000, 200) → 実 (200, 200)` が通る。
    #[test]
    fn at_most_crop_non_monotonic_input_admits_actual_shape() {
        let engine = Engine::new().unwrap();
        let mut g = Graph::new_single();
        g.push_linear(
            "image.trim_alpha",
            1,
            json!({ "threshold": 0, "mode": "union" }),
            0,
        )
        .unwrap();
        g.push_linear(
            "image.rotate",
            1,
            json!({ "angle": 45.0, "canvas": "crop", "filter": "bilinear" }),
            0,
        )
        .unwrap();
        // 1000×200 のキャンバスに 200×200 の不透明領域（trim 後に 200×200 になる）
        let input = InputGen::Sprite {
            w: 1000,
            h: 200,
            rect: IRect::new(100, 0, 200, 200),
        }
        .generate()
        .unwrap();
        let plan = engine
            .compile(&g, &BTreeMap::from([(InputId(0), input.shape())]))
            .unwrap();
        let out = engine
            .render(
                &plan,
                &BTreeMap::from([(
                    InputId(0),
                    InputValue {
                        value: input,
                        source: Default::default(),
                    },
                )]),
                &NoMonitor,
            )
            .unwrap();
        let Value::Image(img) = &out.outputs[0].value else {
            panic!()
        };
        assert_eq!((img.px.width(), img.px.height()), (141, 141));
        assert!(
            plan.output_shapes()[0]
                .1
                .admits(&out.outputs[0].value.shape())
        );
    }

    /// 極端なアスペクト比 `32768×1` の `45° expand`（23171×23171 = 5.37億画素）が `infer`・`apply` とも上限で断られる。
    #[test]
    fn extreme_aspect_expand_rejected_by_limits() {
        let limits = Limits::default();
        let cx = InferCx { limits: &limits };
        let p = RotateParams {
            angle: 45.0,
            canvas: RotateCanvas::Expand,
            filter: RotateFilter::Bilinear,
            size: None,
        };
        let shape = Shape::Image {
            w: Dim::Exact(32_768),
            h: Dim::Exact(1),
            fmt: PixelFormat::Rgba8,
        };
        let issues = Rotate::infer(&p, &[shape], &cx).unwrap_err();
        assert_eq!(issues.0[0].code, IssueCode::TooLarge);

        // 直接 apply を厳しい上限で呼んでも確保前に Limit で断る
        let small = InputGen::Noise {
            w: 20,
            h: 1,
            fmt: PixelFormat::Rgba8,
            seed: 0,
        }
        .generate()
        .unwrap();
        let tight = Limits {
            max_pixels: 100,
            ..Limits::default()
        };
        let mut acx = ApplyCx::new(&NoMonitor, &tight, 0, crate::doc::RULES);
        let err = Rotate::apply(&p, &[&small], &mut acx).unwrap_err();
        assert!(matches!(err, EngineError::Limit(_)), "{err:?}");
    }

    /// 極小入力に大きい `size`（10×10 → 600×600）でも OOM・パニックせず全組み合わせで描ける。
    #[test]
    fn small_input_with_large_explicit_size_is_safe() {
        let input = InputGen::Noise {
            w: 10,
            h: 10,
            fmt: PixelFormat::Rgb8,
            seed: 12,
        }
        .generate()
        .unwrap();
        for canvas in [RotateCanvas::Crop, RotateCanvas::Keep, RotateCanvas::Expand] {
            for filter in [
                RotateFilter::Nearest,
                RotateFilter::Bilinear,
                RotateFilter::Lanczos3,
            ] {
                for &angle in &[0.0, 90.0, 25.0] {
                    let out = render_value(
                        Rotate::ID,
                        1,
                        serde_json::to_value(RotateParams {
                            angle,
                            canvas,
                            filter,
                            size: Some(Size { w: 600, h: 600 }),
                        })
                        .unwrap(),
                        input.clone(),
                    )
                    .unwrap();
                    let Value::Image(img) = out else { panic!() };
                    assert_eq!((img.px.width(), img.px.height()), (600, 600));
                }
            }
        }
    }

    /// 内部タイル高速パスと境界安全パスがビット単位で完全一致し（`ch == 4` および `ch == 2` のグレー系）、
    /// 一様色不変・透明画素の滲みなしを満たす。
    #[test]
    fn fast_inner_path_matches_safe_path_and_preserves_uniform_and_alpha() {
        for &(in_fmt, out_fmt_clamp, out_fmt_alpha) in &[
            (PixelFormat::Rgba8, PixelFormat::Rgba8, PixelFormat::Rgba8),
            (PixelFormat::Gray8, PixelFormat::Gray8, PixelFormat::GrayA8),
            (
                PixelFormat::GrayA16,
                PixelFormat::GrayA16,
                PixelFormat::GrayA16,
            ),
        ] {
            let v = InputGen::Noise {
                w: 400,
                h: 360,
                fmt: in_fmt,
                seed: 99,
            }
            .generate()
            .unwrap();
            let Value::Image(src) = &v else { panic!() };
            for filter in [RotateFilter::Bilinear, RotateFilter::Lanczos3] {
                for (clamp_edge, out_fmt) in [(true, out_fmt_clamp), (false, out_fmt_alpha)] {
                    let fast = rotate_arbitrary(
                        &src.px, 17.25, filter, 300, 280, out_fmt, clamp_edge, &NoMonitor, None,
                        false,
                    )
                    .unwrap();
                    let safe = rotate_arbitrary(
                        &src.px, 17.25, filter, 300, 280, out_fmt, clamp_edge, &NoMonitor, None,
                        true,
                    )
                    .unwrap();
                    assert_eq!(fast, safe, "{in_fmt:?} {filter:?} clamp={clamp_edge}");
                }
            }
        }

        // 一様色不変（crop）
        for fmt in [PixelFormat::Rgb8, PixelFormat::Rgba8, PixelFormat::Gray16] {
            let color: Vec<u8> = match fmt {
                PixelFormat::Rgb8 => vec![180, 90, 40],
                PixelFormat::Rgba8 => vec![180, 90, 40, 255],
                PixelFormat::Gray16 => 30_000u16.to_le_bytes().to_vec(),
                _ => unreachable!(),
            };
            let px = Raster::filled(40, 30, fmt, None, &color).unwrap();
            let input = Value::Image(Arc::new(Image {
                px,
                meta: Default::default(),
            }));
            for filter in [RotateFilter::Bilinear, RotateFilter::Lanczos3] {
                let Value::Image(out) = render_value(
                    Rotate::ID,
                    1,
                    serde_json::to_value(RotateParams {
                        angle: 21.5,
                        canvas: RotateCanvas::Crop,
                        filter,
                        size: None,
                    })
                    .unwrap(),
                    input.clone(),
                )
                .unwrap() else {
                    panic!()
                };
                for y in 0..out.px.height() {
                    for x in 0..out.px.width() {
                        assert_eq!(
                            out.px.pixel(x, y),
                            Some(color.as_slice()),
                            "{fmt:?} {filter:?}"
                        );
                    }
                }
            }
        }

        // 透明画素の色滲みなし（左半が赤α255、右半が緑α0 → 回しても緑チャンネルは 0 のまま）
        let mut rows = vec![0u8; 20 * 20 * 4];
        for y in 0..20 {
            for x in 0..20 {
                let i = (y * 20 + x) * 4;
                if x < 10 {
                    rows[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
                } else {
                    rows[i..i + 4].copy_from_slice(&[0, 255, 0, 0]);
                }
            }
        }
        let px = Raster::from_rows(20, 20, PixelFormat::Rgba8, None, &rows).unwrap();
        let input = Value::Image(Arc::new(Image {
            px,
            meta: Default::default(),
        }));
        for filter in [RotateFilter::Bilinear, RotateFilter::Lanczos3] {
            let Value::Image(out) = render_value(
                Rotate::ID,
                1,
                serde_json::to_value(RotateParams {
                    angle: 15.0,
                    canvas: RotateCanvas::Expand,
                    filter,
                    size: None,
                })
                .unwrap(),
                input.clone(),
            )
            .unwrap() else {
                panic!()
            };
            for y in 0..out.px.height() {
                for x in 0..out.px.width() {
                    let p = out.px.pixel(x, y).unwrap();
                    assert_eq!(p[1], 0, "{filter:?} ({x},{y})={p:?}");
                }
            }
        }
    }

    /// `preview_params` の全分岐（0°・±180°・±90° keep/expand は size=None 維持、±90° crop と任意角は size 注入、
    /// Lanczos3→Bilinear、`AtMost` でも Lanczos3→Bilinear・既存 size を縮小）。
    #[test]
    fn preview_params_preserve_identity_and_scale_correctly() {
        let full_exact = [Shape::Image {
            w: Dim::Exact(600),
            h: Dim::Exact(400),
            fmt: PixelFormat::Rgb8,
        }];
        let scaled_in = [Shape::Image {
            w: Dim::Exact(150),
            h: Dim::Exact(100),
            fmt: PixelFormat::Rgb8,
        }];
        // 0°・180°・90° keep/expand は size: None を維持
        for &(angle, canvas) in &[
            (0.0, RotateCanvas::Crop),
            (0.0, RotateCanvas::Expand),
            (180.0, RotateCanvas::Crop),
            (90.0, RotateCanvas::Keep),
            (-90.0, RotateCanvas::Expand),
        ] {
            let p = RotateParams {
                angle,
                canvas,
                filter: RotateFilter::Lanczos3,
                size: None,
            };
            let got = Rotate::preview_params(&p, 2, &scaled_in, &full_exact);
            assert_eq!(got.size, None, "{angle} {canvas:?}");
            assert_eq!(got.filter, RotateFilter::Bilinear);
        }
        // 90° crop は size を注入
        let p90c = RotateParams {
            angle: 90.0,
            canvas: RotateCanvas::Crop,
            filter: RotateFilter::Lanczos3,
            size: None,
        };
        let got = Rotate::preview_params(&p90c, 2, &scaled_in, &full_exact);
        assert_eq!(got.size, Some(Size { w: 100, h: 67 })); // 400×266 → ⌈400/4⌉×⌈266/4⌉ = 100×67
        // AtMost 入力でも Lanczos3→Bilinear・既存 size を縮小
        let at_most = [Shape::Image {
            w: Dim::AtMost(600),
            h: Dim::AtMost(400),
            fmt: PixelFormat::Rgb8,
        }];
        let p_at = RotateParams {
            angle: 12.0,
            canvas: RotateCanvas::Crop,
            filter: RotateFilter::Lanczos3,
            size: Some(Size { w: 201, h: 101 }),
        };
        let got_at = Rotate::preview_params(&p_at, 2, &scaled_in, &at_most);
        assert_eq!(got_at.filter, RotateFilter::Bilinear);
        assert_eq!(got_at.size, Some(Size { w: 51, h: 26 }));
    }

    /// 範囲外・不正 `size`（0 や範囲外角度）・フレーム列入力を断る。
    #[test]
    fn rejects_invalid_params_and_frames() {
        let img = InputGen::Noise {
            w: 16,
            h: 16,
            fmt: PixelFormat::Rgb8,
            seed: 0,
        };
        assert!(
            render_single(
                Rotate::ID,
                1,
                json!({ "angle": 181.0 }),
                std::slice::from_ref(&img)
            )
            .is_err()
        );
        assert!(
            render_single(
                Rotate::ID,
                1,
                json!({ "size": { "w": 0, "h": 10 } }),
                std::slice::from_ref(&img)
            )
            .is_err()
        );
        let frames = InputGen::NoiseFrames {
            w: 8,
            h: 8,
            fmt: PixelFormat::Rgba8,
            count: 2,
            seed: 0,
        };
        assert!(render_single(Rotate::ID, 1, json!({ "angle": 15.0 }), &[frames]).is_err());
    }

    /// `inverse_point`：恒等・90° 倍数（crop / keep / expand / size 指定の奇数サイズ中心揃え）・任意角の 3 経路で、
    /// 実際に Nearest 描画した画素（座標を R=x, G=y に符号化）と 1 画素のズレもなく一致する。
    #[test]
    fn inverse_point_matches_all_three_rotate_paths() {
        let (iw, ih) = (19u32, 13u32);
        let mut raw = Vec::with_capacity((iw * ih * 4) as usize);
        for y in 0..ih {
            for x in 0..iw {
                raw.extend_from_slice(&[x as u8, y as u8, 200, 255]);
            }
        }
        let src = Value::Image(Arc::new(Image {
            px: Raster::from_rows(iw, ih, PixelFormat::Rgba8, None, &raw).unwrap(),
            meta: crate::value::ImageMeta::default(),
        }));
        let cases = [
            RotateParams {
                angle: 0.0,
                canvas: RotateCanvas::Crop,
                filter: RotateFilter::Nearest,
                size: None,
            },
            RotateParams {
                angle: 0.0,
                canvas: RotateCanvas::Keep,
                filter: RotateFilter::Nearest,
                size: Some(Size { w: 24, h: 16 }),
            },
            RotateParams {
                angle: 90.0,
                canvas: RotateCanvas::Expand,
                filter: RotateFilter::Nearest,
                size: None,
            },
            RotateParams {
                angle: 90.0,
                canvas: RotateCanvas::Keep,
                filter: RotateFilter::Nearest,
                size: None,
            },
            RotateParams {
                angle: -90.0,
                canvas: RotateCanvas::Crop,
                filter: RotateFilter::Nearest,
                size: None,
            },
            RotateParams {
                angle: 180.0,
                canvas: RotateCanvas::Keep,
                filter: RotateFilter::Nearest,
                size: Some(Size { w: 15, h: 11 }),
            },
            RotateParams {
                angle: 17.5,
                canvas: RotateCanvas::Expand,
                filter: RotateFilter::Nearest,
                size: None,
            },
            RotateParams {
                angle: -28.25,
                canvas: RotateCanvas::Crop,
                filter: RotateFilter::Nearest,
                size: None,
            },
            RotateParams {
                angle: 123.0,
                canvas: RotateCanvas::Keep,
                filter: RotateFilter::Nearest,
                size: None,
            },
        ];
        for p in cases {
            let out = render_value(
                Rotate::ID,
                1,
                serde_json::to_value(&p).unwrap(),
                src.clone(),
            )
            .unwrap();
            let Value::Image(img) = out else {
                panic!("image expected");
            };
            let (ow, oh) = (img.px.width(), img.px.height());
            let mut buf = vec![0u8; (ow * oh * 4) as usize];
            img.px
                .read_rect(IRect::new(0, 0, ow, oh), &mut buf)
                .unwrap();
            for y in 0..oh {
                for x in 0..ow {
                    let off = ((y * ow + x) * 4) as usize;
                    let px = &buf[off..off + 4];
                    let inv =
                        inverse_point(&p, iw, ih, ow, oh, f64::from(x) + 0.5, f64::from(y) + 0.5);
                    if px[3] == 0 {
                        assert!(
                            inv.is_none(),
                            "{p:?} ({x},{y}) transparent in output but inverse_point returned {inv:?}"
                        );
                    } else {
                        let (sx, sy) = inv.unwrap_or_else(|| {
                            panic!(
                                "{p:?} ({x},{y}) opaque ({px:?}) but inverse_point returned None"
                            )
                        });
                        assert_eq!(
                            (sx.floor() as i64, sy.floor() as i64),
                            (i64::from(px[0]), i64::from(px[1])),
                            "{p:?} ({x},{y})"
                        );
                    }
                }
            }
        }
    }

    /// `inverse_point`：出力矩形 `[0, ow) × [0, oh)` 外は全経路で `None` を返し、任意角 `crop` 端クランプ下端は `0.5`（`(0, iw)` 内）になること。
    #[test]
    fn inverse_point_rejects_output_out_of_bounds_and_clamps_to_half() {
        let cases = [
            RotateParams {
                angle: 0.0,
                canvas: RotateCanvas::Crop,
                filter: RotateFilter::Nearest,
                size: None,
            },
            RotateParams {
                angle: 90.0,
                canvas: RotateCanvas::Crop,
                filter: RotateFilter::Nearest,
                size: None,
            },
            RotateParams {
                angle: 15.0,
                canvas: RotateCanvas::Crop,
                filter: RotateFilter::Bilinear,
                size: Some(Size { w: 32, h: 32 }),
            },
            RotateParams {
                angle: 15.0,
                canvas: RotateCanvas::Expand,
                filter: RotateFilter::Bilinear,
                size: None,
            },
        ];
        for p in cases {
            let (ow, oh) = out_size_exact(&p, 32, 32);
            let (ow, oh) = (ow as u32, oh as u32);
            for (ox, oy) in [
                (-0.5, 5.0),
                (5.0, -0.5),
                (f64::from(ow), 5.0),
                (5.0, f64::from(oh)),
                (f64::from(ow) + 10.0, f64::from(oh) + 10.0),
            ] {
                assert_eq!(
                    inverse_point(&p, 32, 32, ow, oh, ox, oy),
                    None,
                    "{p:?} out-of-bounds ({ox},{oy}) must return None"
                );
            }
        }
        // 任意角 15° crop（size 強制 32×32）で四隅が入力矩形外に落ちてクランプされても (0, iw) × (0, ih) の厳密内部に収まる
        let crop_forced = RotateParams {
            angle: 15.0,
            canvas: RotateCanvas::Crop,
            filter: RotateFilter::Bilinear,
            size: Some(Size { w: 32, h: 32 }),
        };
        let mut clamped_low = false;
        for (ox, oy) in [(0.5, 0.5), (31.5, 0.5), (0.5, 31.5), (31.5, 31.5)] {
            let (sx, sy) = inverse_point(&crop_forced, 32, 32, 32, 32, ox, oy).unwrap();
            assert!(
                sx > 0.0 && sx < 32.0 && sy > 0.0 && sy < 32.0,
                "corner ({ox},{oy}) mapped to ({sx},{sy}) outside (0, 32)"
            );
            if sx == 0.5 || sy == 0.5 {
                clamped_low = true;
            }
        }
        assert!(clamped_low, "端クランプ下端 0.5 の経路を通ること");
    }
}
