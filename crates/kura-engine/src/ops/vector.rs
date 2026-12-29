//! ベクター塗り・線・ラスタ化補助（`text.render`・`shape.render` 共用。M25 段 1〜2）。
//!
//! - `VectorFill`・`GradientStop`・`StrokeJoin` は `docs/editing.md` §25.2・§25.3 の共通仕様。
//! - `pixmap_to_raster` は `tiny_skia::Pixmap` の乗算済み RGBA8 を純整数最近丸めで
//!   決定的に逆乗算（`a == 0 => [0, 0, 0, 0]`）し、全ゼロタイルを `Tile::Zero` として
//!   256×256 タイル `Raster` へ収める。

use serde::{Deserialize, Serialize};
use tiny_skia::{
    Color, GradientStop as TsGradientStop, LineJoin, LinearGradient, Paint, Pixmap, Point,
    RadialGradient, Rect, SpreadMode, Transform,
};

use crate::error::{EngineError, IssueCode, Issues};
use crate::monitor::Monitor;
use crate::ops::util::param_issue;
use crate::value::{PixelFormat, Raster};

/// ベクターグラデーションの最小ストップ数。
pub const MIN_VECTOR_GRADIENT_STOPS: usize = 2;

/// ベクターグラデーションの最大ストップ数。
pub const MAX_VECTOR_GRADIENT_STOPS: usize = 32;

/// グラデーション正規化座標の許容絶対値上限（`[-100.0, 100.0]`）。
pub const MAX_GRADIENT_COORD: f64 = 100.0;

/// ベクターグラデーションの 1 ストップ（`offset ∈ [0.0, 1.0]`・ストレート RGBA8）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GradientStop {
    /// 正規化位置（`0.0..=1.0`）。
    pub offset: f64,
    /// ストレート RGBA8 色。
    pub color: [u8; 4],
}

/// ベクター塗り設定（`text.render`・`shape.render` 共通）。
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum VectorFill {
    /// 塗りなし。
    None,
    /// 単色塗り（ストレート RGBA8）。
    Solid { color: [u8; 4] },
    /// 線形グラデーション（外接矩形 `[0, 1]²` 正規化座標、2〜32 点）。
    LinearGradient {
        start: [f64; 2],
        end: [f64; 2],
        stops: Vec<GradientStop>,
    },
    /// 円形グラデーション（外接矩形 `[0, 1]²` 正規化座標、2〜32 点）。
    RadialGradient {
        center: [f64; 2],
        edge: [f64; 2],
        stops: Vec<GradientStop>,
    },
}

/// 内部タグ付き列挙の単位バリアント（`None`）でも知らない項目を確実に拒否するデシリアライズ用中間型。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
enum VectorFillWire {
    None {},
    Solid {
        color: [u8; 4],
    },
    LinearGradient {
        start: [f64; 2],
        end: [f64; 2],
        stops: Vec<GradientStop>,
    },
    RadialGradient {
        center: [f64; 2],
        edge: [f64; 2],
        stops: Vec<GradientStop>,
    },
}

impl<'de> Deserialize<'de> for VectorFill {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match VectorFillWire::deserialize(deserializer)? {
            VectorFillWire::None {} => Ok(Self::None),
            VectorFillWire::Solid { color } => Ok(Self::Solid { color }),
            VectorFillWire::LinearGradient { start, end, stops } => {
                Ok(Self::LinearGradient { start, end, stops })
            }
            VectorFillWire::RadialGradient {
                center,
                edge,
                stops,
            } => Ok(Self::RadialGradient {
                center,
                edge,
                stops,
            }),
        }
    }
}

impl Default for VectorFill {
    fn default() -> Self {
        Self::Solid {
            color: [255, 255, 255, 255],
        }
    }
}

/// ストロークの角の結合方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StrokeJoin {
    /// マイター（尖り）。
    Miter,
    /// ラウンド（丸み。既定）。
    #[default]
    Round,
    /// ベベル（面取り）。
    Bevel,
}

impl StrokeJoin {
    /// `tiny_skia::LineJoin` へ変換する。
    #[inline]
    pub fn to_tiny_skia(self) -> LineJoin {
        match self {
            Self::Miter => LineJoin::Miter,
            Self::Round => LineJoin::Round,
            Self::Bevel => LineJoin::Bevel,
        }
    }
}

fn coord_ok(p: [f64; 2]) -> bool {
    p[0].is_finite()
        && p[1].is_finite()
        && (-MAX_GRADIENT_COORD..=MAX_GRADIENT_COORD).contains(&p[0])
        && (-MAX_GRADIENT_COORD..=MAX_GRADIENT_COORD).contains(&p[1])
}

fn stops_ok(stops: &[GradientStop]) -> bool {
    if !(MIN_VECTOR_GRADIENT_STOPS..=MAX_VECTOR_GRADIENT_STOPS).contains(&stops.len()) {
        return false;
    }
    let mut prev = -1.0f64;
    for s in stops {
        if !s.offset.is_finite() || !(0.0..=1.0).contains(&s.offset) || s.offset < prev {
            return false;
        }
        prev = s.offset;
    }
    true
}

/// [`VectorFill`] の値域・単調性を検証する。
pub fn validate_vector_fill(fill: &VectorFill, field: &str) -> Result<(), Issues> {
    match fill {
        VectorFill::None | VectorFill::Solid { .. } => Ok(()),
        VectorFill::LinearGradient { start, end, stops } => {
            if !coord_ok(*start) || !coord_ok(*end) {
                return Err(param_issue(
                    field,
                    IssueCode::OutOfRange,
                    "グラデーションの始点・終点が範囲の外です",
                ));
            }
            if !stops_ok(stops) {
                return Err(param_issue(
                    field,
                    IssueCode::OutOfRange,
                    "グラデーションのストップは 2〜32 個・0..=1 の昇順で指定します",
                ));
            }
            Ok(())
        }
        VectorFill::RadialGradient {
            center,
            edge,
            stops,
        } => {
            if !coord_ok(*center) || !coord_ok(*edge) {
                return Err(param_issue(
                    field,
                    IssueCode::OutOfRange,
                    "グラデーションの中心・外周が範囲の外です",
                ));
            }
            if !stops_ok(stops) {
                return Err(param_issue(
                    field,
                    IssueCode::OutOfRange,
                    "グラデーションのストップは 2〜32 個・0..=1 の昇順で指定します",
                ));
            }
            Ok(())
        }
    }
}

/// `ParamSchema::check_ranges` 用の軽量 JSON 範囲検査（型不一致は serde に任せる）。
pub fn vector_fill_out_of_range(v: &serde_json::Value) -> bool {
    let Ok(fill) = serde_json::from_value::<VectorFill>(v.clone()) else {
        return false;
    };
    validate_vector_fill(&fill, "fill").is_err()
}

/// 塗りが 1 画素でも可視（アルファ > 0）になりうるか。
pub fn vector_fill_is_visible(fill: &VectorFill) -> bool {
    match fill {
        VectorFill::None => false,
        VectorFill::Solid { color } => color[3] > 0,
        VectorFill::LinearGradient { stops, .. } | VectorFill::RadialGradient { stops, .. } => {
            stops.iter().any(|s| s.color[3] > 0)
        }
    }
}

/// 塗りが完全不透明の単色か（縁取りの高速直接重ね判定に使う）。
pub fn vector_fill_is_opaque_solid(fill: &VectorFill) -> bool {
    matches!(fill, VectorFill::Solid { color } if color[3] == 255)
}

/// `VectorFill` からレイアウト座標系の `tiny_skia::Paint` を組む（`bbox` は正規化 `[0, 1]²` の基準外接矩形）。
pub fn make_fill_paint<'a>(fill: &VectorFill, bbox: Rect) -> Option<Paint<'a>> {
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    match fill {
        VectorFill::None => None,
        VectorFill::Solid { color } => {
            if color[3] == 0 {
                return None;
            }
            paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
            Some(paint)
        }
        VectorFill::LinearGradient { start, end, stops } => {
            if !stops.iter().any(|s| s.color[3] > 0) {
                return None;
            }
            let bw = crate::math::max(f64::from(bbox.width()), 1e-3);
            let bh = crate::math::max(f64::from(bbox.height()), 1e-3);
            let sx = (f64::from(bbox.left()) + start[0] * bw) as f32;
            let sy = (f64::from(bbox.top()) + start[1] * bh) as f32;
            let ex = (f64::from(bbox.left()) + end[0] * bw) as f32;
            let ey = (f64::from(bbox.top()) + end[1] * bh) as f32;
            let ts_stops: Vec<TsGradientStop> = stops
                .iter()
                .map(|s| {
                    TsGradientStop::new(
                        s.offset as f32,
                        Color::from_rgba8(s.color[0], s.color[1], s.color[2], s.color[3]),
                    )
                })
                .collect();
            if let Some(shader) = LinearGradient::new(
                Point::from_xy(sx, sy),
                Point::from_xy(ex, ey),
                ts_stops,
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                paint.shader = shader;
            } else {
                let last = stops.last()?;
                paint.set_color_rgba8(last.color[0], last.color[1], last.color[2], last.color[3]);
            }
            Some(paint)
        }
        VectorFill::RadialGradient {
            center,
            edge,
            stops,
        } => {
            if !stops.iter().any(|s| s.color[3] > 0) {
                return None;
            }
            let bw = crate::math::max(f64::from(bbox.width()), 1e-3);
            let bh = crate::math::max(f64::from(bbox.height()), 1e-3);
            let cx = f64::from(bbox.left()) + center[0] * bw;
            let cy = f64::from(bbox.top()) + center[1] * bh;
            let ex = f64::from(bbox.left()) + edge[0] * bw;
            let ey = f64::from(bbox.top()) + edge[1] * bh;
            let r = ((ex - cx) * (ex - cx) + (ey - cy) * (ey - cy)).sqrt() as f32;
            let ts_stops: Vec<TsGradientStop> = stops
                .iter()
                .map(|s| {
                    TsGradientStop::new(
                        s.offset as f32,
                        Color::from_rgba8(s.color[0], s.color[1], s.color[2], s.color[3]),
                    )
                })
                .collect();
            let c_pt = Point::from_xy(cx as f32, cy as f32);
            if r > 1e-6
                && let Some(shader) = RadialGradient::new(
                    c_pt,
                    0.0,
                    c_pt,
                    r,
                    ts_stops,
                    SpreadMode::Pad,
                    Transform::identity(),
                )
            {
                paint.shader = shader;
            } else {
                let last = stops.last()?;
                paint.set_color_rgba8(last.color[0], last.color[1], last.color[2], last.color[3]);
            }
            Some(paint)
        }
    }
}

/// `a ∈ 1..=254` に対する厳密逆数定数 $\lceil 2^{24} / a \rceil$。
///
/// 任意の `c ∈ 0..=255`, `a ∈ 1..=254` で `n = c * 255 + (a >> 1) <= 65_152` に対し
/// `((u64::from(n) * u64::from(UNPREMUL_RECIP[a])) >> 24)` が `n / a` と全 65,024 組で
/// 1 ビット完全一致する（`(a - 1) * 65_152 < 2^24`）。
const UNPREMUL_RECIP: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut a = 1usize;
    while a < 256 {
        t[a] = (1u64 << 24).div_ceil(a as u64) as u32;
        a += 1;
    }
    t
};

/// 乗算済み RGBA8 バイト列を決定的な純整数最近丸めでストレート RGBA8 へ逆乗算して書き込む。
#[inline]
pub fn unpremultiply_rgba8_slice(src: &[u8], dst: &mut [u8]) {
    for (sp, dp) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = sp[3];
        if a == 0 {
            *dp = [0, 0, 0, 0];
        } else if a == 255 {
            *dp = [sp[0], sp[1], sp[2], 255];
        } else {
            let half = u32::from(a >> 1);
            let recip = u64::from(UNPREMUL_RECIP[usize::from(a)]);
            dp[0] = (((u64::from(u32::from(sp[0]) * 255 + half) * recip) >> 24).min(255)) as u8;
            dp[1] = (((u64::from(u32::from(sp[1]) * 255 + half) * recip) >> 24).min(255)) as u8;
            dp[2] = (((u64::from(u32::from(sp[2]) * 255 + half) * recip) >> 24).min(255)) as u8;
            dp[3] = a;
        }
    }
}

/// 乗算済み RGBA8（`tiny_skia::Pixmap`）を決定的な純整数最近丸めでストレート RGBA8 へ逆乗算し、
/// 全ゼロタイルを `Tile::Zero` として 256×256 タイル `Raster` へ収める。
pub fn pixmap_to_raster(pm: &Pixmap, mon: &dyn Monitor) -> Result<Raster, EngineError> {
    let w = pm.width();
    let h = pm.height();
    let stride = w as usize * 4;
    let src = pm.data();
    Raster::from_tile_fn(w, h, PixelFormat::Rgba8, None, mon, |rect, out| {
        let rw = rect.w as usize;
        let rh = rect.h as usize;
        let rx = rect.x as usize;
        let ry = rect.y as usize;
        for row in 0..rh {
            let s_off = (ry + row) * stride + rx * 4;
            let d_off = row * rw * 4;
            unpremultiply_rgba8_slice(&src[s_off..s_off + rw * 4], &mut out[d_off..d_off + rw * 4]);
        }
        Ok(())
    })
}

/// `1×1` 完全透明 `Tile::Zero` の `Rgba8` `Raster` を作る（空文字・空図形ガード用）。
pub fn empty_transparent_raster(mon: &dyn Monitor) -> Result<Raster, EngineError> {
    Raster::from_tile_fn(1, 1, PixelFormat::Rgba8, None, mon, |_rect, out| {
        out.fill(0);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpremul_recip_matches_exact_division_for_all_u8_pairs() {
        for a in 1u8..=254 {
            let au = u32::from(a);
            let half = au / 2;
            let recip = u64::from(UNPREMUL_RECIP[usize::from(a)]);
            for c in 0u8..=255 {
                let exact = ((u32::from(c) * 255 + half) / au).min(255) as u8;
                let fast = (((u64::from(u32::from(c) * 255 + half) * recip) >> 24).min(255)) as u8;
                assert_eq!(fast, exact, "c={c}, a={a}");
            }
        }
    }
}
