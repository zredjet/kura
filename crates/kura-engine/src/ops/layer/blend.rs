//! `layer.blend` v2：2 枚の画像（任意でマスク付き）を全 20 合成モード・3 種合成方式（`over` / `atop` / `mix`）で
//! 合成する（M20 段 1 v1・M22 段 1 v2。docs/editing.md §20.1・§22.1・ADR-264）。
//!
//! - 入力：0 `base`（必須・`Image`）、1 `top`（必須・`Image`）、2 `mask`（任意・`Image` の `Gray8` / `Gray16`）。
//! - 版移行：`v1` 実装は持たず `Op::migrate(1)` で `v2`（既定 `composite: "over"`）へ移す（v1 に `composite` や
//!   非 `"normal"` の `mode` が混ざっていれば `Err` → `IssueCode::UnknownVersion`）。既存の `goldens/layer.blend/v1.jsonl`
//!   （6 行）を 1 ビット完全一致で保ち、Aseprite 用の `imaging/blend.rs` とは完全に分離温存する。
//! - 出力の大きさとメタデータは常に `base` 基準（`SpaceMap::Identity`・`TimeMap::Identity`）。
//! - 出力の画素形式は 8bit+16bit → 16bit、Gray+RGB → RGB、`Indexed8` → 展開とする。
//!   - `over` / `atop`：`base` が不透明形式（`Rgb8`・`Rgb16`・`Gray8`・`Gray16`）なら不透明を維持する。
//!   - `mix`：`base`・`top` とも不透明かつ実行時に `w_top >= w_base && h_top >= h_base` が保証されるときのみ不透明を維持し、
//!     それ以外はアルファ付きへ昇格する（不透明同士で `Dim::AtMost` により実行時まで大小が確定しない入力は `BadInput`）。
//! - 作業色空間の符号化値での W3C/PDF 1.7 凍結式：整数 15 モードは `Numeric::Exact`（16 ビット中間演算も `u64` 非オーバーフロー、
//!   `a_s` のみ `u128`）、`softLight`（`f64` 四則＋`sqrt`）と HSL 4 モード（`ClipColor` `0.0/0.0 = NaN` 防止 2 段ガード・
//!   `SetSat` 固定タイブレーク $R < G < B$）は `Numeric::Float`（超越関数・OS libm 呼び出し 0 回）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::geom::{IPoint, IRect, Size, coord_ok};
use crate::imaging::pixels::{self, up8};
use crate::mapping::{IntAffine, SpaceMap, TimeMap};
use crate::math;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, expect_inputs, spec,
};
use crate::ops::util::{bad_input, bad_param, image_of};
use crate::render::preview::{Preview, scale_point};
use crate::render::region::{
    Area, FrameTiles, Reach, Tiles, base_image, exact_image_size, pick_of,
};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, PixelFormat, Raster, TILE, TileChoice, Value};

/// 合成モード全 20 種（M22 段 1。docs/editing.md §22.1）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayerBlendMode {
    #[default]
    Normal,
    Darken,
    Multiply,
    ColorBurn,
    LinearBurn,
    Lighten,
    Screen,
    ColorDodge,
    LinearDodge,
    Overlay,
    SoftLight,
    HardLight,
    Difference,
    Exclusion,
    Subtract,
    Divide,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

impl LayerBlendMode {
    /// 全 20 合成モードの定義順一覧。
    pub const ALL: &'static [Self] = &[
        Self::Normal,
        Self::Darken,
        Self::Multiply,
        Self::ColorBurn,
        Self::LinearBurn,
        Self::Lighten,
        Self::Screen,
        Self::ColorDodge,
        Self::LinearDodge,
        Self::Overlay,
        Self::SoftLight,
        Self::HardLight,
        Self::Difference,
        Self::Exclusion,
        Self::Subtract,
        Self::Divide,
        Self::Hue,
        Self::Saturation,
        Self::Color,
        Self::Luminosity,
    ];

    /// 浮動小数（`Numeric::Float`）を使う 5 モードなら `true`、整数 15 モードなら `false`。
    #[inline]
    pub const fn is_float(self) -> bool {
        matches!(
            self,
            Self::SoftLight | Self::Hue | Self::Saturation | Self::Color | Self::Luminosity
        )
    }
}

/// 合成方式（M22 段 1。docs/editing.md §22.1）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayerComposite {
    /// 通常の重ね合わせ（W3C Straight Alpha source-over）。
    #[default]
    Over,
    /// クリッピング（W3C Straight Alpha source-atop：出力アルファは `base` を保持）。
    Atop,
    /// 通過グループ出口用の乗算済み重み補間（`mode == "normal"`・`offset == (0, 0)` 限定）。
    Mix,
}

fn default_opacity() -> f64 {
    1.0
}

fn default_offset() -> IPoint {
    IPoint { x: 0, y: 0 }
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlendParams {
    /// 合成モード（全 20 種、既定 `"normal"`）。
    #[serde(default)]
    pub mode: LayerBlendMode,
    /// 不透明度（`0.0..=1.0`、既定 `1.0`）。
    #[serde(default = "default_opacity")]
    pub opacity: f64,
    /// `base` 座標系における `top` 左上の配置位置（既定 `(0, 0)`）。
    #[serde(default = "default_offset")]
    pub offset: IPoint,
    /// 合成方式（`"over"` / `"atop"` / `"mix"`、既定 `"over"`）。
    #[serde(default)]
    pub composite: LayerComposite,
}

impl OpParams for BlendParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum {
                        values: &[
                            "normal",
                            "darken",
                            "multiply",
                            "colorBurn",
                            "linearBurn",
                            "lighten",
                            "screen",
                            "colorDodge",
                            "linearDodge",
                            "overlay",
                            "softLight",
                            "hardLight",
                            "difference",
                            "exclusion",
                            "subtract",
                            "divide",
                            "hue",
                            "saturation",
                            "color",
                            "luminosity",
                        ],
                    },
                    Unit::None,
                    json!("normal"),
                ),
                spec(
                    "opacity",
                    ParamKind::Float {
                        min: 0.0,
                        max: 1.0,
                        step: 0.01,
                    },
                    Unit::None,
                    json!(1.0),
                ),
                spec(
                    "offset",
                    ParamKind::Point,
                    Unit::Px,
                    json!({ "x": 0, "y": 0 }),
                )
                .source(),
                spec(
                    "composite",
                    ParamKind::Enum {
                        values: &["over", "atop", "mix"],
                    },
                    Unit::None,
                    json!("over"),
                )
                .advanced(),
            ],
        }
    }
}

/// 2 枚の画像を合成する（全 20 合成モード・`over`/`atop`/`mix`・任意マスク付き）。
pub struct Blend;

const INPUTS: &[PortSpec] = &[
    PortSpec::required("base", &[ValueKind::Image]),
    PortSpec::required("top", &[ValueKind::Image]),
    PortSpec::optional("mask", &[ValueKind::Image]),
];

fn combine_format(is_16: bool, is_color: bool, has_alpha: bool) -> PixelFormat {
    match (is_16, is_color, has_alpha) {
        (false, false, false) => PixelFormat::Gray8,
        (false, false, true) => PixelFormat::GrayA8,
        (false, true, false) => PixelFormat::Rgb8,
        (false, true, true) => PixelFormat::Rgba8,
        (true, false, false) => PixelFormat::Gray16,
        (true, false, true) => PixelFormat::GrayA16,
        (true, true, false) => PixelFormat::Rgb16,
        (true, true, true) => PixelFormat::Rgba16,
    }
}

/// `over` / `atop` 時の出力の画素形式を決める（docs/editing.md §20.1・§22.1）。
/// `base` が不透明形式なら不透明を維持し、`base`・`top` の広い方のビット深度・カラーへ昇格する。
pub fn out_format(base: PixelFormat, top: PixelFormat) -> PixelFormat {
    let is_16 = pixels::is_16(base) || pixels::is_16(top);
    let is_color = !pixels::is_gray(base) || !pixels::is_gray(top);
    let has_alpha = base.has_alpha() || base == PixelFormat::Indexed8;
    combine_format(is_16, is_color, has_alpha)
}

#[inline]
fn dim_min(d: Dim) -> u64 {
    match d {
        Dim::Exact(n) => n,
        Dim::AtMost(_) => 1,
    }
}

/// 推論時の出力の画素形式を決める（`composite = "mix"` の不透明維持・昇格規則を含む。docs/editing.md §22.1）。
fn infer_out_format(
    composite: LayerComposite,
    bw: Dim,
    bh: Dim,
    base: PixelFormat,
    tw: Dim,
    th: Dim,
    top: PixelFormat,
) -> Result<PixelFormat, Issues> {
    let is_16 = pixels::is_16(base) || pixels::is_16(top);
    let is_color = !pixels::is_gray(base) || !pixels::is_gray(top);
    let base_alpha = base.has_alpha() || base == PixelFormat::Indexed8;
    let has_alpha = match composite {
        LayerComposite::Over | LayerComposite::Atop => base_alpha,
        LayerComposite::Mix => {
            let top_alpha = top.has_alpha() || top == PixelFormat::Indexed8;
            if base_alpha || top_alpha {
                true
            } else {
                // 不透明同士：実行時に top が base を常に覆うなら不透明、常に欠けるならアルファ昇格。
                // Dim::AtMost により実行時まで大小が確定しない場合は infer と apply の形式一致契約を守るため拒否する。
                let always_covers = dim_min(tw) >= bw.max() && dim_min(th) >= bh.max();
                let never_covers = tw.max() < dim_min(bw) || th.max() < dim_min(bh);
                if always_covers {
                    false
                } else if never_covers {
                    true
                } else {
                    return Err(bad_input(
                        "mix 合成で不透明画像同士の寸法が実行時まで確定しない入力は扱えません（アルファ付き形式へ変換してください）",
                    ));
                }
            }
        }
    };
    Ok(combine_format(is_16, is_color, has_alpha))
}

/// 実行時の具体的な寸法から出力の画素形式を決める。
fn runtime_out_format(
    composite: LayerComposite,
    bw: u32,
    bh: u32,
    base: PixelFormat,
    tw: u32,
    th: u32,
    top: PixelFormat,
) -> PixelFormat {
    let is_16 = pixels::is_16(base) || pixels::is_16(top);
    let is_color = !pixels::is_gray(base) || !pixels::is_gray(top);
    let base_alpha = base.has_alpha() || base == PixelFormat::Indexed8;
    let has_alpha = match composite {
        LayerComposite::Over | LayerComposite::Atop => base_alpha,
        LayerComposite::Mix => {
            let top_alpha = top.has_alpha() || top == PixelFormat::Indexed8;
            base_alpha || top_alpha || tw < bw || th < bh
        }
    };
    combine_format(is_16, is_color, has_alpha)
}

/// 整数丸め除算：`⌊(2n + d) / (2d)⌋`（`u64` 非オーバーフロー範囲専用）。
#[inline]
fn round_div(n: u64, d: u64) -> u64 {
    (2 * n + d) / (2 * d)
}

/// 不透明度（`0.0..=1.0`）の整数化：`⌊opacity * 65535 + 0.5⌋ ∈ [0, 65535]`。
#[inline]
pub(crate) fn opacity_u16(opacity: f64) -> u64 {
    ((opacity * 65_535.0 + 0.5) as u64).min(65_535)
}

/// 実効ソースアルファ：`round_div(a_top * o * m, 65535^2) ∈ [0, M]`（`u128`）。
#[inline]
fn effective_alpha(t_a: u32, o: u64, m: u64) -> u64 {
    const D: u64 = 65_535;
    if o == D && m == D {
        u64::from(t_a)
    } else if m == D {
        round_div(u64::from(t_a) * o, D)
    } else {
        const D2: u128 = 65_535 * 65_535;
        let num = u128::from(t_a) * u128::from(o) * u128::from(m);
        ((2 * num + D2) / (2 * D2)) as u64
    }
}

/// 整数 15 モードのチャンネル独立合成式 $B(b, s) \in [0, M]$（docs/editing.md §22.1）。
#[inline]
fn blend_channel_int(mode: LayerBlendMode, b: u64, s: u64, max: u64) -> u64 {
    match mode {
        LayerBlendMode::Normal => s,
        LayerBlendMode::Darken => b.min(s),
        LayerBlendMode::Multiply => round_div(b * s, max),
        LayerBlendMode::ColorBurn => {
            if b == max {
                max
            } else if s == 0 {
                0
            } else {
                max - max.min(round_div((max - b) * max, s))
            }
        }
        LayerBlendMode::LinearBurn => (b + s).saturating_sub(max),
        LayerBlendMode::Lighten => b.max(s),
        LayerBlendMode::Screen => b + s - round_div(b * s, max),
        LayerBlendMode::ColorDodge => {
            if b == 0 {
                0
            } else if s == max {
                max
            } else {
                max.min(round_div(b * max, max - s))
            }
        }
        LayerBlendMode::LinearDodge => max.min(b + s),
        LayerBlendMode::HardLight => {
            if 2 * s <= max {
                round_div(b * (2 * s), max)
            } else {
                let s2 = 2 * s - max;
                b + s2 - round_div(b * s2, max)
            }
        }
        LayerBlendMode::Overlay => {
            if 2 * b <= max {
                round_div(s * (2 * b), max)
            } else {
                let b2 = 2 * b - max;
                s + b2 - round_div(s * b2, max)
            }
        }
        LayerBlendMode::Difference => b.abs_diff(s),
        LayerBlendMode::Exclusion => b + s - round_div(2 * b * s, max),
        LayerBlendMode::Subtract => b.saturating_sub(s),
        LayerBlendMode::Divide => {
            if b == 0 {
                0
            } else if s == 0 {
                max
            } else {
                max.min(round_div(b * max, s))
            }
        }
        LayerBlendMode::SoftLight
        | LayerBlendMode::Hue
        | LayerBlendMode::Saturation
        | LayerBlendMode::Color
        | LayerBlendMode::Luminosity => s,
    }
}

/// W3C Compositing Level 1 §10.1 `SoftLight`（`f64` 四則＋`sqrt` のみ）。
#[inline]
fn soft_light_channel(b: f64, s: f64) -> f64 {
    if s <= 0.5 {
        b - (1.0 - 2.0 * s) * b * (1.0 - b)
    } else {
        let d = if b <= 0.25 {
            ((16.0 * b - 12.0) * b + 4.0) * b
        } else {
            b.sqrt()
        };
        b + (2.0 * s - 1.0) * (d - b)
    }
}

/// PDF 1.7 / W3C Compositing Level 1 §10.2 輝度 `Lum(C)`。
#[inline]
fn lum(c: [f64; 3]) -> f64 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

/// PDF 1.7 / W3C Compositing Level 1 §10.2 彩度 `Sat(C)`。
#[inline]
fn sat(c: [f64; 3]) -> f64 {
    math::max(math::max(c[0], c[1]), c[2]) - math::min(math::min(c[0], c[1]), c[2])
}

/// PDF 1.7 / W3C `ClipColor(C)`（IEEE 754 `0.0/0.0 = NaN` 完全防止 2 段ガード。docs/editing.md §22.1）。
#[inline]
fn clip_color(mut c: [f64; 3]) -> [f64; 3] {
    let l = lum(c);
    let n = math::min(math::min(c[0], c[1]), c[2]);
    if n < 0.0 {
        if l <= 0.0 || l <= n {
            return [0.0, 0.0, 0.0];
        }
        let denom = l - n;
        c[0] = l + ((c[0] - l) * l) / denom;
        c[1] = l + ((c[1] - l) * l) / denom;
        c[2] = l + ((c[2] - l) * l) / denom;
    }
    let x = math::max(math::max(c[0], c[1]), c[2]);
    if x > 1.0 {
        if l >= 1.0 || x <= l {
            return [1.0, 1.0, 1.0];
        }
        let denom = x - l;
        c[0] = l + ((c[0] - l) * (1.0 - l)) / denom;
        c[1] = l + ((c[1] - l) * (1.0 - l)) / denom;
        c[2] = l + ((c[2] - l) * (1.0 - l)) / denom;
    }
    [
        c[0].clamp(0.0, 1.0),
        c[1].clamp(0.0, 1.0),
        c[2].clamp(0.0, 1.0),
    ]
}

/// PDF 1.7 / W3C `SetLum(C, l)`。
#[inline]
fn set_lum(c: [f64; 3], target_l: f64) -> [f64; 3] {
    let d = target_l - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

/// PDF 1.7 / W3C `SetSat(C, s)`（同値時の添字優先順を $R < G < B$ で固定凍結）。
#[inline]
fn set_sat(c: [f64; 3], s: f64) -> [f64; 3] {
    let mut idx = [0usize, 1, 2];
    if c[idx[1]] < c[idx[0]] {
        idx.swap(0, 1);
    }
    if c[idx[2]] < c[idx[1]] {
        idx.swap(1, 2);
        if c[idx[1]] < c[idx[0]] {
            idx.swap(0, 1);
        }
    }
    let [lo, mid, hi] = idx;
    let mut out = [0.0; 3];
    if c[hi] > c[lo] {
        out[mid] = ((c[mid] - c[lo]) * s) / (c[hi] - c[lo]);
        out[hi] = s;
    }
    out
}

/// 全 20 合成モードの RGB 色混合結果 $B(C_b, C_s) \in [0, M]^3$。
#[inline]
fn blend_rgb(mode: LayerBlendMode, b: [u32; 4], t: [u32; 4], max: u64) -> [u64; 3] {
    if !mode.is_float() {
        return [
            blend_channel_int(mode, u64::from(b[0]), u64::from(t[0]), max),
            blend_channel_int(mode, u64::from(b[1]), u64::from(t[1]), max),
            blend_channel_int(mode, u64::from(b[2]), u64::from(t[2]), max),
        ];
    }
    let mf = max as f64;
    // 仕様式どおり `c / M` で正規化（逆数乗算による 1 ULP ズレを避ける）
    let bf = [
        f64::from(b[0]) / mf,
        f64::from(b[1]) / mf,
        f64::from(b[2]) / mf,
    ];
    let sf = [
        f64::from(t[0]) / mf,
        f64::from(t[1]) / mf,
        f64::from(t[2]) / mf,
    ];
    let out_f = match mode {
        LayerBlendMode::SoftLight => [
            soft_light_channel(bf[0], sf[0]),
            soft_light_channel(bf[1], sf[1]),
            soft_light_channel(bf[2], sf[2]),
        ],
        LayerBlendMode::Hue => set_lum(set_sat(sf, sat(bf)), lum(bf)),
        LayerBlendMode::Saturation => set_lum(set_sat(bf, sat(sf)), lum(bf)),
        LayerBlendMode::Color => set_lum(sf, lum(bf)),
        LayerBlendMode::Luminosity => set_lum(bf, lum(sf)),
        _ => sf,
    };
    [
        ((out_f[0].clamp(0.0, 1.0) * mf + 0.5) as u64).min(max),
        ((out_f[1].clamp(0.0, 1.0) * mf + 0.5) as u64).min(max),
        ((out_f[2].clamp(0.0, 1.0) * mf + 0.5) as u64).min(max),
    ]
}

/// `p` が `base` 上で画素を変えうる領域（`opacity == 0` は `Area::Empty`、`over`/`atop` は
/// `base ∩ (top + offset) ∩ mask`、`mix` は `top` 外も透明側へ変化しうるため `base ∩ mask`）。
fn active_area(p: &BlendParams, inputs: &[Shape]) -> Area {
    if opacity_u16(p.opacity) == 0 {
        return Area::Empty;
    }
    let Some(base_size) = inputs.first().and_then(exact_image_size) else {
        return Area::All;
    };
    if p.composite == LayerComposite::Mix {
        let mut x1 = i64::from(base_size.w);
        let mut y1 = i64::from(base_size.h);
        if let Some(Shape::Image { w: mw, h: mh, .. }) = inputs.get(2) {
            x1 = x1.min(i64::try_from(mw.max()).unwrap_or(i64::MAX));
            y1 = y1.min(i64::try_from(mh.max()).unwrap_or(i64::MAX));
        }
        if x1 <= 0 || y1 <= 0 {
            return Area::Empty;
        }
        return Area::rect(0, IRect::new(0, 0, x1 as u32, y1 as u32));
    }
    let Some(top_size) = inputs.get(1).and_then(exact_image_size) else {
        return Area::All;
    };
    let Some(tx1) = p.offset.x.checked_add(i64::from(top_size.w)) else {
        return Area::All;
    };
    let Some(ty1) = p.offset.y.checked_add(i64::from(top_size.h)) else {
        return Area::All;
    };
    let x0 = p.offset.x.max(0);
    let y0 = p.offset.y.max(0);
    let mut x1 = tx1.min(i64::from(base_size.w));
    let mut y1 = ty1.min(i64::from(base_size.h));
    if let Some(Shape::Image { w: mw, h: mh, .. }) = inputs.get(2) {
        x1 = x1.min(i64::try_from(mw.max()).unwrap_or(i64::MAX));
        y1 = y1.min(i64::try_from(mh.max()).unwrap_or(i64::MAX));
    }
    if x0 >= x1 || y0 >= y1 {
        return Area::Empty;
    }
    Area::rect(0, IRect::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}

/// 1 画素の通常合成（docs/editing.md §20.1 凍結整数式・Straight Alpha。`mask.fill` からも共有）。
/// `b`・`t` は出力深さ（8bit: `0..=255`, 16bit: `0..=65535`）に揃えた `[r, g, b, a]`（グレーは `r == g == b`）。
#[inline]
pub(crate) fn blend_normal(b: [u32; 4], t: [u32; 4], o: u64, m: u64, max: u64) -> [u32; 4] {
    blend_over(LayerBlendMode::Normal, b, t, o, m, max)
}

/// 1 画素の `composite = "over"` 合成（全 20 モード・W3C Straight Alpha）。
#[inline]
fn blend_over(
    mode: LayerBlendMode,
    b: [u32; 4],
    t: [u32; 4],
    o: u64,
    m: u64,
    max: u64,
) -> [u32; 4] {
    let a_s = effective_alpha(t[3], o, m);
    // 規則 1：実効アルファ 0 は base 画素そのまま（base の α == 0 時の RGB も保持）
    if a_s == 0 {
        return b;
    }
    let a_b = u64::from(b[3]);
    // 規則 2：透明下地（a_b == 0）は全モードで top の色そのまま
    if a_b == 0 {
        return [t[0], t[1], t[2], a_s as u32];
    }
    let bl = blend_rgb(mode, b, t, max);
    // 規則 3：不透明下地（a_b == M）
    if a_b == max {
        if a_s == max {
            return [bl[0] as u32, bl[1] as u32, bl[2] as u32, max as u32];
        }
        let inv = max - a_s;
        return [
            round_div(bl[0] * a_s + u64::from(b[0]) * inv, max) as u32,
            round_div(bl[1] * a_s + u64::from(b[1]) * inv, max) as u32,
            round_div(bl[2] * a_s + u64::from(b[2]) * inv, max) as u32,
            max as u32,
        ];
    }
    // 規則 4：一般（0 < a_b < M かつ 0 < a_s <= M）
    // mode == Normal かつ a_s == M のとき、w_src + w_both = M^2、w_base = 0 で t そのままに恒等一致。
    let w_src = a_s * (max - a_b);
    let w_both = a_s * a_b;
    let w_base = a_b * (max - a_s);
    let w_out = w_src + w_both + w_base;
    let a_out = round_div(w_out, max) as u32;
    [
        round_div(
            u64::from(t[0]) * w_src + bl[0] * w_both + u64::from(b[0]) * w_base,
            w_out,
        ) as u32,
        round_div(
            u64::from(t[1]) * w_src + bl[1] * w_both + u64::from(b[1]) * w_base,
            w_out,
        ) as u32,
        round_div(
            u64::from(t[2]) * w_src + bl[2] * w_both + u64::from(b[2]) * w_base,
            w_out,
        ) as u32,
        a_out,
    ]
}

/// 1 画素の `composite = "atop"` 合成（クリッピング・全 20 モード・W3C Straight Alpha）。
#[inline]
fn blend_atop(
    mode: LayerBlendMode,
    b: [u32; 4],
    t: [u32; 4],
    o: u64,
    m: u64,
    max: u64,
) -> [u32; 4] {
    let a_s = effective_alpha(t[3], o, m);
    if a_s == 0 {
        return b;
    }
    if b[3] == 0 {
        return [0, 0, 0, 0];
    }
    let bl = blend_rgb(mode, b, t, max);
    if a_s == max {
        return [bl[0] as u32, bl[1] as u32, bl[2] as u32, b[3]];
    }
    let inv = max - a_s;
    [
        round_div(u64::from(b[0]) * inv + bl[0] * a_s, max) as u32,
        round_div(u64::from(b[1]) * inv + bl[1] * a_s, max) as u32,
        round_div(u64::from(b[2]) * inv + bl[2] * a_s, max) as u32,
        b[3],
    ]
}

/// 1 画素の `composite = "mix"` 合成（通過グループ出口・乗算済み重み補間）。
#[inline]
fn blend_mix(b: [u32; 4], t: [u32; 4], o: u64, m: u64) -> [u32; 4] {
    const D: u64 = 65_535;
    let tp = if o == D && m == D {
        D
    } else if m == D {
        o
    } else {
        round_div(o * m, D)
    };
    if tp == 0 {
        return b;
    }
    if tp == D {
        return t;
    }
    let s0 = D - tp;
    let s1 = tp;
    let w_b = u64::from(b[3]) * s0;
    let w_t = u64::from(t[3]) * s1;
    let w_out = w_b + w_t;
    let a_out = round_div(w_out, D) as u32;
    if a_out == 0 || w_out == 0 {
        return [0, 0, 0, 0];
    }
    [
        round_div(u64::from(b[0]) * w_b + u64::from(t[0]) * w_t, w_out) as u32,
        round_div(u64::from(b[1]) * w_b + u64::from(t[1]) * w_t, w_out) as u32,
        round_div(u64::from(b[2]) * w_b + u64::from(t[2]) * w_t, w_out) as u32,
        a_out,
    ]
}

/// ラスタの全バイト 0 タイルが「完全透明（α == 0）」を意味するか。
/// アルファ付き形式は常に真、`Indexed8` はパレット 0 番が α == 0 のときのみ真、不透明形式（Rgb*/Gray*）は偽（黒で不透明）。
fn zero_tile_is_transparent(r: &Raster) -> bool {
    match r.format() {
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {
            true
        }
        PixelFormat::Indexed8 => r
            .palette()
            .and_then(|p| p.colors.first())
            .is_some_and(|c| c[3] == 0),
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => false,
    }
}

/// ラスタの全バイト 0 タイルを出力形式 `out_fmt` へ広げたときも全バイト 0 になるか。
///
/// 不透明形式（`Rgb*`・`Gray*`）の全バイト 0 タイルは「不透明黒 `[0, 0, 0, M]`」を表すため、
/// アルファ付き `out_fmt`（全バイト 0 が完全透明 `[0, 0, 0, 0]`）へ昇格するときは `false` を返す。
fn zero_tile_stays_zero(r: &Raster, out_fmt: PixelFormat) -> bool {
    match r.format() {
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {
            out_fmt.has_alpha()
        }
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => {
            !out_fmt.has_alpha()
        }
        PixelFormat::Indexed8 => {
            out_fmt.has_alpha()
                && r.palette()
                    .and_then(|p| p.colors.first())
                    .is_some_and(|&c| c == [0, 0, 0, 0])
        }
    }
}

/// ラスタの全バイト 0 タイルが「完全透明な黒 `[0, 0, 0, 0]`」を意味するか（出力形式に依らない）。
fn zero_tile_is_transparent_black(r: &Raster) -> bool {
    match r.format() {
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {
            true
        }
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => false,
        PixelFormat::Indexed8 => r
            .palette()
            .and_then(|p| p.colors.first())
            .is_some_and(|&c| c == [0, 0, 0, 0]),
    }
}

/// マスクのタイル `(tx, ty)` が完全に範囲外、または `Tile::Zero` か。
fn mask_tile_is_empty(mask: &Raster, tx: u32, ty: u32, rect: IRect) -> bool {
    rect.x >= i64::from(mask.width())
        || rect.y >= i64::from(mask.height())
        || mask.is_zero_tile(tx, ty)
}

/// 出力矩形 `[ix0, ix1) × [iy0, iy1)`（非空、`top` 配置矩形内）に重なる `top` のタイル（最大 4 枚）がすべて `Tile::Zero` か。
fn all_overlapping_top_tiles_zero(
    top: &Raster,
    ox: i64,
    oy: i64,
    ix0: i64,
    iy0: i64,
    ix1: i64,
    iy1: i64,
) -> bool {
    let sx0 = (ix0 - ox) as u32;
    let sx1 = (ix1 - ox) as u32;
    let sy0 = (iy0 - oy) as u32;
    let sy1 = (iy1 - oy) as u32;
    let ttx0 = sx0 / TILE;
    let ttx1 = (sx1 - 1) / TILE;
    let tty0 = sy0 / TILE;
    let tty1 = (sy1 - 1) / TILE;
    (tty0..=tty1).all(|tty| (ttx0..=ttx1).all(|ttx| top.is_zero_tile(ttx, tty)))
}

#[inline]
fn u16_le(px: &[u8], ch: usize) -> u32 {
    u32::from(u16::from_le_bytes([px[ch * 2], px[ch * 2 + 1]]))
}

/// 1 画素を読み、必要なら 8→16 ビットへ広げて `[r, g, b, a]` を返す。
#[inline]
pub(crate) fn read_pixel_at_depth(
    fmt: PixelFormat,
    palette: Option<&[[u8; 4]]>,
    px: &[u8],
    out_is_16: bool,
) -> Result<[u32; 4], EngineError> {
    let mut c = match fmt {
        PixelFormat::Gray8 => {
            let y = u32::from(px[0]);
            [y, y, y, 255]
        }
        PixelFormat::GrayA8 => {
            let y = u32::from(px[0]);
            [y, y, y, u32::from(px[1])]
        }
        PixelFormat::Rgb8 => [u32::from(px[0]), u32::from(px[1]), u32::from(px[2]), 255],
        PixelFormat::Rgba8 => [
            u32::from(px[0]),
            u32::from(px[1]),
            u32::from(px[2]),
            u32::from(px[3]),
        ],
        PixelFormat::Gray16 => {
            let y = u16_le(px, 0);
            [y, y, y, 65_535]
        }
        PixelFormat::GrayA16 => {
            let y = u16_le(px, 0);
            [y, y, y, u16_le(px, 1)]
        }
        PixelFormat::Rgb16 => [u16_le(px, 0), u16_le(px, 1), u16_le(px, 2), 65_535],
        PixelFormat::Rgba16 => [u16_le(px, 0), u16_le(px, 1), u16_le(px, 2), u16_le(px, 3)],
        PixelFormat::Indexed8 => {
            let entry = palette
                .and_then(|p| p.get(usize::from(px[0])))
                .ok_or_else(|| {
                    EngineError::Internal("パレットにない番号の画素があります".into())
                })?;
            [
                u32::from(entry[0]),
                u32::from(entry[1]),
                u32::from(entry[2]),
                u32::from(entry[3]),
            ]
        }
    };
    if out_is_16 && !pixels::is_16(fmt) {
        c = [up8(c[0]), up8(c[1]), up8(c[2]), up8(c[3])];
    }
    Ok(c)
}

/// 出力形式（`Indexed8` 以外）の 1 画素を読む（深さはすでに一致）。
#[inline]
fn read_out_pixel(fmt: PixelFormat, px: &[u8]) -> [u32; 4] {
    match fmt {
        PixelFormat::Gray8 => {
            let y = u32::from(px[0]);
            [y, y, y, 255]
        }
        PixelFormat::GrayA8 => {
            let y = u32::from(px[0]);
            [y, y, y, u32::from(px[1])]
        }
        PixelFormat::Rgb8 => [u32::from(px[0]), u32::from(px[1]), u32::from(px[2]), 255],
        PixelFormat::Rgba8 => [
            u32::from(px[0]),
            u32::from(px[1]),
            u32::from(px[2]),
            u32::from(px[3]),
        ],
        PixelFormat::Gray16 => {
            let y = u16_le(px, 0);
            [y, y, y, 65_535]
        }
        PixelFormat::GrayA16 => {
            let y = u16_le(px, 0);
            [y, y, y, u16_le(px, 1)]
        }
        PixelFormat::Rgb16 => [u16_le(px, 0), u16_le(px, 1), u16_le(px, 2), 65_535],
        PixelFormat::Rgba16 => [u16_le(px, 0), u16_le(px, 1), u16_le(px, 2), u16_le(px, 3)],
        PixelFormat::Indexed8 => [0, 0, 0, 0],
    }
}

/// 出力形式（`Indexed8` 以外）の 1 画素を書く。
#[inline]
pub(crate) fn write_out_pixel(fmt: PixelFormat, c: [u32; 4], out: &mut [u8]) {
    match fmt {
        PixelFormat::Gray8 => out[0] = c[0] as u8,
        PixelFormat::GrayA8 => {
            out[0] = c[0] as u8;
            out[1] = c[3] as u8;
        }
        PixelFormat::Rgb8 => {
            out[0] = c[0] as u8;
            out[1] = c[1] as u8;
            out[2] = c[2] as u8;
        }
        PixelFormat::Rgba8 => {
            out[0] = c[0] as u8;
            out[1] = c[1] as u8;
            out[2] = c[2] as u8;
            out[3] = c[3] as u8;
        }
        PixelFormat::Gray16 => {
            out[0..2].copy_from_slice(&(c[0] as u16).to_le_bytes());
        }
        PixelFormat::GrayA16 => {
            out[0..2].copy_from_slice(&(c[0] as u16).to_le_bytes());
            out[2..4].copy_from_slice(&(c[3] as u16).to_le_bytes());
        }
        PixelFormat::Rgb16 => {
            out[0..2].copy_from_slice(&(c[0] as u16).to_le_bytes());
            out[2..4].copy_from_slice(&(c[1] as u16).to_le_bytes());
            out[4..6].copy_from_slice(&(c[2] as u16).to_le_bytes());
        }
        PixelFormat::Rgba16 => {
            out[0..2].copy_from_slice(&(c[0] as u16).to_le_bytes());
            out[2..4].copy_from_slice(&(c[1] as u16).to_le_bytes());
            out[4..6].copy_from_slice(&(c[2] as u16).to_le_bytes());
            out[6..8].copy_from_slice(&(c[3] as u16).to_le_bytes());
        }
        PixelFormat::Indexed8 => {}
    }
}

/// タイル 1 枚の `base` 画素を出力形式へ広げて `buf` に書く。
pub(crate) fn copy_base_tile(
    base_fmt: PixelFormat,
    base_pal: Option<&[[u8; 4]]>,
    base_tile: &[u8],
    out_fmt: PixelFormat,
    buf: &mut [u8],
) -> Result<(), EngineError> {
    if base_fmt == out_fmt {
        buf.copy_from_slice(base_tile);
        return Ok(());
    }
    let out_is_16 = pixels::is_16(out_fmt);
    let base_bpp = base_fmt.bytes_per_pixel();
    let out_bpp = out_fmt.bytes_per_pixel();
    for (src, dst) in base_tile
        .chunks_exact(base_bpp)
        .zip(buf.chunks_exact_mut(out_bpp))
    {
        let c = read_pixel_at_depth(base_fmt, base_pal, src, out_is_16)?;
        write_out_pixel(out_fmt, c, dst);
    }
    Ok(())
}

/// マスク（`Gray8` または `Gray16`）の 1 画素を `0..=65535` として読む。
#[inline]
fn read_mask_u16(mask_fmt: PixelFormat, mask_tile: &[u8], pixel_index: usize) -> u64 {
    match mask_fmt {
        PixelFormat::Gray8 => u64::from(mask_tile[pixel_index]) * 257,
        PixelFormat::Gray16 => {
            let off = pixel_index * 2;
            u64::from(u16::from_le_bytes([mask_tile[off], mask_tile[off + 1]]))
        }
        _ => 0,
    }
}

/// `base`・`top`・任意 `mask` をタイル並列に合成する（`apply` と `apply_region` が共有）。
#[allow(clippy::too_many_arguments)]
fn blend_raster(
    base: &Raster,
    top: &Raster,
    mask: Option<&Raster>,
    p: &BlendParams,
    pick: Option<&Tiles>,
    prev_base: Option<&Raster>,
    mon: &dyn Monitor,
) -> Result<Raster, EngineError> {
    if let Some(m) = mask
        && !matches!(m.format(), PixelFormat::Gray8 | PixelFormat::Gray16)
    {
        return Err(EngineError::Invalid(bad_input(
            "マスクは gray8 または gray16 の画像だけを受け付けます",
        )));
    }
    if p.composite == LayerComposite::Mix
        && (p.mode != LayerBlendMode::Normal || p.offset != IPoint { x: 0, y: 0 })
    {
        return Err(EngineError::Invalid(bad_param(
            "composite",
            "mix 合成は mode = normal・offset = (0, 0) のときだけ使えます",
        )));
    }
    let (bw, bh) = (base.width(), base.height());
    let (tw, th) = (top.width(), top.height());
    let base_fmt = base.format();
    let top_fmt = top.format();
    let out_fmt = runtime_out_format(p.composite, bw, bh, base_fmt, tw, th, top_fmt);
    let out_is_16 = pixels::is_16(out_fmt);
    let max = if out_is_16 { 65_535u64 } else { 255u64 };
    let o = opacity_u16(p.opacity);
    let (ox, oy) = (p.offset.x, p.offset.y);
    let same_fmt = out_fmt == base_fmt;
    let share = same_fmt.then_some(base);
    let top_zero_trans = zero_tile_is_transparent(top);
    let top_zero_stays = zero_tile_stays_zero(top, out_fmt);
    let top_zero_tb = zero_tile_is_transparent_black(top);
    let base_zero_stays = zero_tile_stays_zero(base, out_fmt);
    let base_zero_tb = zero_tile_is_transparent_black(base);
    let base_pal = base.palette().map(|pal| pal.colors.as_slice());
    let top_pal = top.palette().map(|pal| pal.colors.as_slice());
    let out_bpp = out_fmt.bytes_per_pixel();
    let top_bpp = top.bpp();
    let mode = p.mode;
    let composite = p.composite;

    Raster::from_tile_choices(
        bw,
        bh,
        out_fmt,
        None,
        mon,
        pick,
        prev_base,
        share,
        |tx: u32, ty: u32, rect: IRect| -> Result<TileChoice, EngineError> {
            // === composite = "mix" 専用経路（監査 C2 / C3：top ゼロタイル素通し短絡を厳禁） ===
            if composite == LayerComposite::Mix {
                // 短絡 ①：t_p == 0（opacity == 0 または mask 範囲外／Tile::Zero）
                if o == 0 || mask.is_some_and(|m| mask_tile_is_empty(m, tx, ty, rect)) {
                    if same_fmt {
                        return Ok(TileChoice::Share);
                    }
                    if base_zero_stays && base.is_zero_tile(tx, ty) {
                        return Ok(TileChoice::Zero);
                    }
                    let base_tile = base.tile(tx, ty);
                    let mut buf = alloc_zeroed(rect.w as usize * rect.h as usize * out_bpp)?;
                    copy_base_tile(base_fmt, base_pal, base_tile, out_fmt, &mut buf)?;
                    return Ok(TileChoice::Data(buf));
                }

                let tile_outside_top = rect.x >= i64::from(tw) || rect.y >= i64::from(th);

                // 短絡 ②：t_p == D（opacity == 1.0 かつ mask なし）
                if o == 65_535 && mask.is_none() {
                    if tile_outside_top {
                        // top 範囲外はすべて [0, 0, 0, 0]（tw < bw || th < bh より out_fmt はアルファ付き）
                        return Ok(TileChoice::Zero);
                    }
                    let top_tr = top.tile_rect(tx, ty);
                    if top_tr.w == rect.w && top_tr.h == rect.h {
                        if out_fmt == top_fmt {
                            return Ok(TileChoice::ShareTile(top.share_tile(tx, ty)?));
                        }
                        if top_zero_stays && top.is_zero_tile(tx, ty) {
                            return Ok(TileChoice::Zero);
                        }
                    }
                }

                // 短絡 ③：base・top ともに完全透明な黒 Tile::Zero
                if out_fmt.has_alpha()
                    && base_zero_tb
                    && base.is_zero_tile(tx, ty)
                    && (tile_outside_top || (top_zero_tb && top.is_zero_tile(tx, ty)))
                {
                    return Ok(TileChoice::Zero);
                }

                let tw_tile = rect.w as usize;
                let th_tile = rect.h as usize;
                let base_tile = base.tile(tx, ty);
                let mut buf = alloc_zeroed(tw_tile * th_tile * out_bpp)?;
                copy_base_tile(base_fmt, base_pal, base_tile, out_fmt, &mut buf)?;

                let mask_info = mask.and_then(|m| {
                    if rect.x >= i64::from(m.width()) || rect.y >= i64::from(m.height()) {
                        None
                    } else {
                        let mr = m.tile_rect(tx, ty);
                        Some((m.format(), m.tile(tx, ty), mr.w as usize, mr.h as usize))
                    }
                });
                let top_info = if tile_outside_top || (top_zero_tb && top.is_zero_tile(tx, ty)) {
                    None
                } else {
                    let tr = top.tile_rect(tx, ty);
                    Some((top.tile(tx, ty), tr.w as usize, tr.h as usize))
                };

                for by in 0..th_tile {
                    let out_row = by * tw_tile;
                    for bx in 0..tw_tile {
                        let m_val = match mask_info {
                            Some((mf, mt, mw, mh)) => {
                                if bx < mw && by < mh {
                                    read_mask_u16(mf, mt, by * mw + bx)
                                } else {
                                    0
                                }
                            }
                            None => {
                                if mask.is_some() {
                                    0
                                } else {
                                    65_535
                                }
                            }
                        };
                        if m_val == 0 {
                            continue;
                        }
                        let t_px = match top_info {
                            Some((tt, tw_t, th_t)) if bx < tw_t && by < th_t => {
                                let t_off = (by * tw_t + bx) * top_bpp;
                                read_pixel_at_depth(
                                    top_fmt,
                                    top_pal,
                                    &tt[t_off..t_off + top_bpp],
                                    out_is_16,
                                )?
                            }
                            _ => [0, 0, 0, 0],
                        };
                        let dst_off = (out_row + bx) * out_bpp;
                        let b_px = read_out_pixel(out_fmt, &buf[dst_off..dst_off + out_bpp]);
                        let out_px = blend_mix(b_px, t_px, o, m_val);
                        write_out_pixel(out_fmt, out_px, &mut buf[dst_off..dst_off + out_bpp]);
                    }
                }
                return Ok(TileChoice::Data(buf));
            }

            // === composite = "over" / "atop" 経路 ===
            let ix0 = rect.x.max(ox);
            let mut ix1 = rect.right().min(ox.saturating_add(i64::from(tw)));
            let iy0 = rect.y.max(oy);
            let mut iy1 = rect.bottom().min(oy.saturating_add(i64::from(th)));
            if let Some(m) = mask {
                ix1 = ix1.min(i64::from(m.width()));
                iy1 = iy1.min(i64::from(m.height()));
            }
            let no_effect = o == 0
                || ix0 >= ix1
                || iy0 >= iy1
                || mask.is_some_and(|m| mask_tile_is_empty(m, tx, ty, rect))
                || (top_zero_trans
                    && all_overlapping_top_tiles_zero(top, ox, oy, ix0, iy0, ix1, iy1));
            if no_effect {
                if same_fmt {
                    return Ok(TileChoice::Share);
                }
                if base_zero_stays && base.is_zero_tile(tx, ty) {
                    return Ok(TileChoice::Zero);
                }
                let base_tile = base.tile(tx, ty);
                let mut buf = alloc_zeroed(rect.w as usize * rect.h as usize * out_bpp)?;
                copy_base_tile(base_fmt, base_pal, base_tile, out_fmt, &mut buf)?;
                return Ok(TileChoice::Data(buf));
            }

            // atop 短絡：base タイルが完全透明な黒 Tile::Zero なら出力も必ず Tile::Zero
            if composite == LayerComposite::Atop
                && out_fmt.has_alpha()
                && base_zero_tb
                && base.is_zero_tile(tx, ty)
            {
                return Ok(TileChoice::Zero);
            }

            let tw_tile = rect.w as usize;
            let th_tile = rect.h as usize;
            let base_tile = base.tile(tx, ty);
            let mut buf = alloc_zeroed(tw_tile * th_tile * out_bpp)?;
            copy_base_tile(base_fmt, base_pal, base_tile, out_fmt, &mut buf)?;

            let mask_info =
                mask.map(|m| (m.format(), m.tile(tx, ty), m.tile_rect(tx, ty).w as usize));
            let sx0 = (ix0 - ox) as u32;
            let sx1 = (ix1 - ox) as u32;
            let sy0 = (iy0 - oy) as u32;
            let sy1 = (iy1 - oy) as u32;
            let ttx0 = sx0 / TILE;
            let ttx1 = (sx1 - 1) / TILE;
            let tty0 = sy0 / TILE;
            let tty1 = (sy1 - 1) / TILE;

            for tty in tty0..=tty1 {
                let sub_sy0 = sy0.max(tty * TILE);
                let sub_sy1 = sy1.min((tty + 1) * TILE);
                for ttx in ttx0..=ttx1 {
                    if top_zero_trans && top.is_zero_tile(ttx, tty) {
                        continue;
                    }
                    let sub_sx0 = sx0.max(ttx * TILE);
                    let sub_sx1 = sx1.min((ttx + 1) * TILE);
                    let top_tile = top.tile(ttx, tty);
                    let top_tr = top.tile_rect(ttx, tty);
                    let top_stride = top_tr.w as usize * top_bpp;
                    for sy in sub_sy0..sub_sy1 {
                        let by = (oy + i64::from(sy) - rect.y) as usize;
                        let ty_local = (sy - top_tr.y as u32) as usize;
                        let out_row = by * tw_tile;
                        let top_row = ty_local * top_stride;
                        for sx in sub_sx0..sub_sx1 {
                            let bx = (ox + i64::from(sx) - rect.x) as usize;
                            let m_val = match mask_info {
                                Some((mf, mt, mw)) => read_mask_u16(mf, mt, by * mw + bx),
                                None => 65_535,
                            };
                            if m_val == 0 {
                                continue;
                            }
                            let tx_local = (sx - top_tr.x as u32) as usize;
                            let t_off = top_row + tx_local * top_bpp;
                            let t_px = read_pixel_at_depth(
                                top_fmt,
                                top_pal,
                                &top_tile[t_off..t_off + top_bpp],
                                out_is_16,
                            )?;
                            if t_px[3] == 0 {
                                continue;
                            }
                            let dst_off = (out_row + bx) * out_bpp;
                            let b_px = read_out_pixel(out_fmt, &buf[dst_off..dst_off + out_bpp]);
                            let out_px = match composite {
                                LayerComposite::Over => blend_over(mode, b_px, t_px, o, m_val, max),
                                LayerComposite::Atop => blend_atop(mode, b_px, t_px, o, m_val, max),
                                LayerComposite::Mix => b_px,
                            };
                            write_out_pixel(out_fmt, out_px, &mut buf[dst_off..dst_off + out_bpp]);
                        }
                    }
                }
            }

            Ok(TileChoice::Data(buf))
        },
    )
}

impl Op for Blend {
    const ID: &'static str = "layer.blend";
    const VERSION: u16 = 2;
    type Params = BlendParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn numeric_for(p: &BlendParams) -> Numeric {
        if p.composite != LayerComposite::Mix && opacity_u16(p.opacity) > 0 && p.mode.is_float() {
            Numeric::Float
        } else {
            Numeric::Exact
        }
    }

    /// v1（M20）の正当な引数（`mode == "normal"` のみ・`composite` なし）を v2（既定 `composite: "over"`）へ移す。
    /// v1 に存在しなかった `composite` や `"normal"` 以外の `mode` が混ざっていれば断る（`Registry::resolve` は `UnknownVersion`）。
    fn migrate(from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String> {
        match from {
            1 => {
                let serde_json::Value::Object(mut map) = raw else {
                    return Err("v1 の引数がオブジェクトではありません".to_owned());
                };
                if map.contains_key("composite") {
                    return Err("v1 の引数に composite はありません".to_owned());
                }
                if let Some(mode) = map.get("mode")
                    && mode != &json!("normal")
                {
                    return Err("v1 の mode は normal のみです".to_owned());
                }
                map.insert("composite".into(), json!("over"));
                Ok(serde_json::Value::Object(map))
            }
            _ => Err(format!("版 {from} からは移せません")),
        }
    }

    fn infer(p: &BlendParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        if !p.opacity.is_finite() || !(0.0..=1.0).contains(&p.opacity) {
            return Err(bad_param("opacity", "不透明度は 0〜1 の範囲で指定します"));
        }
        if !coord_ok(p.offset.x) || !coord_ok(p.offset.y) {
            return Err(bad_param("offset", "位置が座標の上限を超えています"));
        }
        if p.composite == LayerComposite::Mix {
            if p.mode != LayerBlendMode::Normal {
                return Err(Issues::one(
                    Issue::error(
                        IssueCode::BadParams,
                        "mix 合成の合成モードは normal のみです",
                    )
                    .param("mode"),
                ));
            }
            if p.offset != (IPoint { x: 0, y: 0 }) {
                return Err(Issues::one(
                    Issue::error(IssueCode::BadParams, "mix 合成の位置は (0, 0) のみです")
                        .param("offset"),
                ));
            }
        }
        let Shape::Image {
            w: bw,
            h: bh,
            fmt: base_fmt,
        } = inputs[0]
        else {
            return Err(bad_input("base は画像にしてください"));
        };
        let Shape::Image {
            w: tw,
            h: th,
            fmt: top_fmt,
        } = inputs[1]
        else {
            return Err(bad_input("top は画像にしてください"));
        };
        if let Some(mask_shape) = inputs.get(2) {
            match *mask_shape {
                Shape::Image {
                    fmt: PixelFormat::Gray8 | PixelFormat::Gray16,
                    ..
                } => {}
                _ => {
                    return Err(bad_input(
                        "マスクは gray8 または gray16 の画像だけを受け付けます",
                    ));
                }
            }
        }
        let fmt = infer_out_format(p.composite, bw, bh, base_fmt, tw, th, top_fmt)?;
        Ok(Inferred {
            shape: Shape::Image { w: bw, h: bh, fmt },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: bw.max().saturating_mul(bh.max()),
        })
    }

    fn apply(
        p: &BlendParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let base_img = image_of(inputs[0], Self::ID)?;
        let top_img = image_of(inputs[1], Self::ID)?;
        let mask_img = inputs.get(2).map(|v| image_of(v, Self::ID)).transpose()?;
        let px = blend_raster(
            &base_img.px,
            &top_img.px,
            mask_img.map(|m| &m.px),
            p,
            None,
            None,
            cx.mon,
        )?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: base_img.meta.clone(),
        }))))
    }

    const REGION: bool = true;

    fn reach(_p: &BlendParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn reach_for(p: &BlendParams, inputs: &[Shape], port: usize) -> Reach {
        match port {
            0 => Reach::Same,
            1 => {
                if opacity_u16(p.opacity) == 0 {
                    return Reach::Empty;
                }
                let (Some(base_size), Some(top_size)) = (
                    inputs.first().and_then(exact_image_size),
                    inputs.get(1).and_then(exact_image_size),
                ) else {
                    return Reach::Global;
                };
                let out_size = match inputs.get(2).and_then(exact_image_size) {
                    Some(mask_size) => Size {
                        w: base_size.w.min(mask_size.w),
                        h: base_size.h.min(mask_size.h),
                    },
                    None => base_size,
                };
                Reach::Affine {
                    m: IntAffine::translate(p.offset.x, p.offset.y),
                    in_size: top_size,
                    out_size,
                }
            }
            2 => {
                if opacity_u16(p.opacity) == 0 {
                    return Reach::Empty;
                }
                match (
                    inputs.first().and_then(exact_image_size),
                    inputs.get(2).and_then(exact_image_size),
                ) {
                    (Some(base_size), Some(mask_size)) => Reach::Affine {
                        m: IntAffine::translate(0, 0),
                        in_size: mask_size,
                        out_size: base_size,
                    },
                    _ => Reach::Same,
                }
            }
            _ => Reach::Global,
        }
    }

    fn effect(p: &BlendParams, inputs: &[Shape]) -> Area {
        active_area(p, inputs)
    }

    fn param_change(old: &BlendParams, new: &BlendParams, inputs: &[Shape]) -> Area {
        if old.composite != new.composite {
            return Area::All;
        }
        let old_o = opacity_u16(old.opacity);
        let new_o = opacity_u16(new.opacity);
        if old_o == 0 && new_o == 0 {
            return Area::Empty;
        }
        if old.mode == new.mode && old_o == new_o && old.offset == new.offset {
            return Area::Empty;
        }
        active_area(old, inputs).union(&active_area(new, inputs))
    }

    fn apply_region(
        p: &BlendParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        let run = || -> Result<Applied, EngineError> {
            cx.check()?;
            let base_img = image_of(inputs[0], Self::ID)?;
            let top_img = image_of(inputs[1], Self::ID)?;
            let mask_img = inputs.get(2).map(|v| image_of(v, Self::ID)).transpose()?;
            let pick = pick_of(tiles, 0, base_img.px.width(), base_img.px.height());
            let prev_px = base_image(base)?;
            let px = blend_raster(
                &base_img.px,
                &top_img.px,
                mask_img.map(|m| &m.px),
                p,
                Some(&pick),
                prev_px,
                cx.mon,
            )?;
            Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: base_img.meta.clone(),
            }))))
        };
        Some(run())
    }

    fn preview(_p: &BlendParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &BlendParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> BlendParams {
        BlendParams {
            mode: p.mode,
            opacity: p.opacity,
            offset: scale_point(p.offset, level),
            composite: p.composite,
        }
    }

    fn examples() -> Vec<Example<BlendParams>> {
        let pair8 = |s1: u64, s2: u64| {
            vec![
                InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgba8,
                    seed: s1,
                },
                InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgba8,
                    seed: s2,
                },
            ]
        };
        let mut out = vec![
            Example {
                name: "normal-rgba8-offset",
                params: BlendParams {
                    mode: LayerBlendMode::Normal,
                    opacity: 0.75,
                    offset: IPoint { x: 200, y: 180 },
                    composite: LayerComposite::Over,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 300,
                        h: 260,
                        fmt: PixelFormat::Rgba8,
                        seed: 101,
                    },
                    InputGen::Noise {
                        w: 120,
                        h: 90,
                        fmt: PixelFormat::Rgba8,
                        seed: 102,
                    },
                ],
            },
            Example {
                name: "opaque-rgb8-preserves-format",
                params: BlendParams {
                    mode: LayerBlendMode::Normal,
                    opacity: 0.5,
                    offset: IPoint { x: 5, y: 5 },
                    composite: LayerComposite::Over,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 40,
                        h: 30,
                        fmt: PixelFormat::Rgb8,
                        seed: 103,
                    },
                    InputGen::Noise {
                        w: 20,
                        h: 15,
                        fmt: PixelFormat::Rgba8,
                        seed: 104,
                    },
                ],
            },
            Example {
                name: "with-mask-gray8",
                params: BlendParams {
                    mode: LayerBlendMode::Normal,
                    opacity: 1.0,
                    offset: IPoint { x: 0, y: 0 },
                    composite: LayerComposite::Over,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 32,
                        h: 24,
                        fmt: PixelFormat::Rgba8,
                        seed: 105,
                    },
                    InputGen::Noise {
                        w: 32,
                        h: 24,
                        fmt: PixelFormat::Rgba8,
                        seed: 106,
                    },
                    InputGen::Noise {
                        w: 20,
                        h: 16,
                        fmt: PixelFormat::Gray8,
                        seed: 107,
                    },
                ],
            },
            Example {
                name: "promote-16bit-and-gray16-mask",
                params: BlendParams {
                    mode: LayerBlendMode::Multiply,
                    opacity: 0.6,
                    offset: IPoint { x: -4, y: 3 },
                    composite: LayerComposite::Over,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 16,
                        h: 12,
                        fmt: PixelFormat::Gray8,
                        seed: 108,
                    },
                    InputGen::Noise {
                        w: 16,
                        h: 12,
                        fmt: PixelFormat::Rgba16,
                        seed: 109,
                    },
                    InputGen::Noise {
                        w: 16,
                        h: 12,
                        fmt: PixelFormat::Gray16,
                        seed: 110,
                    },
                ],
            },
            Example {
                name: "indexed8-base-and-top",
                params: BlendParams {
                    mode: LayerBlendMode::Screen,
                    opacity: 0.8,
                    offset: IPoint { x: 4, y: 2 },
                    composite: LayerComposite::Over,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 20,
                        h: 16,
                        fmt: PixelFormat::Indexed8,
                        seed: 111,
                    },
                    InputGen::Noise {
                        w: 12,
                        h: 10,
                        fmt: PixelFormat::Indexed8,
                        seed: 112,
                    },
                ],
            },
            Example {
                name: "gray-preserves-gray",
                params: BlendParams {
                    mode: LayerBlendMode::Overlay,
                    opacity: 0.5,
                    offset: IPoint { x: 2, y: 2 },
                    composite: LayerComposite::Over,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 16,
                        h: 12,
                        fmt: PixelFormat::GrayA8,
                        seed: 113,
                    },
                    InputGen::Noise {
                        w: 10,
                        h: 8,
                        fmt: PixelFormat::Gray16,
                        seed: 114,
                    },
                ],
            },
        ];

        // 残り全モードのゴールデン（整数 15 種は "*"・浮動小数 5 種はターゲットごと）
        let mode_cases: &[(&str, LayerBlendMode, u64)] = &[
            ("mode-darken", LayerBlendMode::Darken, 201),
            ("mode-color-burn", LayerBlendMode::ColorBurn, 202),
            ("mode-linear-burn", LayerBlendMode::LinearBurn, 203),
            ("mode-lighten", LayerBlendMode::Lighten, 204),
            ("mode-color-dodge", LayerBlendMode::ColorDodge, 205),
            ("mode-linear-dodge", LayerBlendMode::LinearDodge, 206),
            ("mode-soft-light", LayerBlendMode::SoftLight, 207),
            ("mode-hard-light", LayerBlendMode::HardLight, 208),
            ("mode-difference", LayerBlendMode::Difference, 209),
            ("mode-exclusion", LayerBlendMode::Exclusion, 210),
            ("mode-subtract", LayerBlendMode::Subtract, 211),
            ("mode-divide", LayerBlendMode::Divide, 212),
            ("mode-hue", LayerBlendMode::Hue, 213),
            ("mode-saturation", LayerBlendMode::Saturation, 214),
            ("mode-color", LayerBlendMode::Color, 215),
            ("mode-luminosity", LayerBlendMode::Luminosity, 216),
        ];
        for &(name, mode, seed) in mode_cases {
            out.push(Example {
                name,
                params: BlendParams {
                    mode,
                    opacity: 0.85,
                    offset: IPoint { x: 0, y: 0 },
                    composite: LayerComposite::Over,
                },
                inputs: pair8(seed, seed + 50),
            });
        }

        // composite = "atop"（クリッピング）と "mix"（通過グループ出口・不透明同寸／小 top 昇格）
        out.push(Example {
            name: "composite-atop-clipping",
            params: BlendParams {
                mode: LayerBlendMode::HardLight,
                opacity: 0.75,
                offset: IPoint { x: -3, y: 2 },
                composite: LayerComposite::Atop,
            },
            inputs: vec![
                InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgba8,
                    seed: 301,
                },
                InputGen::Noise {
                    w: 20,
                    h: 18,
                    fmt: PixelFormat::Rgba16,
                    seed: 302,
                },
                InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Gray8,
                    seed: 303,
                },
            ],
        });
        out.push(Example {
            name: "composite-mix-opaque-same-size",
            params: BlendParams {
                mode: LayerBlendMode::Normal,
                opacity: 0.6,
                offset: IPoint { x: 0, y: 0 },
                composite: LayerComposite::Mix,
            },
            inputs: vec![
                InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgb8,
                    seed: 304,
                },
                InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgb8,
                    seed: 305,
                },
            ],
        });
        out.push(Example {
            name: "composite-mix-small-top-alpha-promote",
            params: BlendParams {
                mode: LayerBlendMode::Normal,
                opacity: 0.5,
                offset: IPoint { x: 0, y: 0 },
                composite: LayerComposite::Mix,
            },
            inputs: vec![
                InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgb8,
                    seed: 306,
                },
                InputGen::Noise {
                    w: 14,
                    h: 12,
                    fmt: PixelFormat::Rgb8,
                    seed: 307,
                },
                InputGen::Noise {
                    w: 20,
                    h: 16,
                    fmt: PixelFormat::Gray8,
                    seed: 308,
                },
            ],
        });

        out
    }
}
