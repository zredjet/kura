//! `layer.blend` v1：2 枚の画像（任意でマスク付き）を通常モードで合成する（M20 段 1。docs/editing.md §20.1）。
//!
//! - 入力：0 `base`（必須・`Image`）、1 `top`（必須・`Image`）、2 `mask`（任意・`Image` の `Gray8` / `Gray16`）。
//! - 出力の大きさとメタデータは常に `base` 基準（`SpaceMap::Identity`・`TimeMap::Identity`）。
//! - 出力の画素形式は 8bit+16bit → 16bit、Gray+RGB → RGB、`Indexed8` → 展開とし、`base` が不透明形式
//!   （`Rgb8`・`Rgb16`・`Gray8`・`Gray16`）のときは合成後も常に不透明なので不透明形式を維持する。
//! - 作業色空間の符号化値での Straight Alpha 整数凍結式（`Numeric::Exact`）。
//! - 出力形式が `base` と同じで実効アルファが 0 のタイル（`opacity == 0`・`top` 範囲外・`mask` 範囲外／`Tile::Zero`・
//!   重なる最大 4 枚の `top` タイルがすべて透明な `Tile::Zero`）は O(1) で `base` タイルをゼロコピー共有する。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::geom::{IPoint, IRect, Size, coord_ok};
use crate::imaging::pixels::{self, up8};
use crate::mapping::{IntAffine, SpaceMap, TimeMap};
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
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, PixelFormat, Raster, TILE, TileChoice, Value};

/// 合成モード（M20 は通常のみ。M22 で拡張）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayerBlendMode {
    #[default]
    Normal,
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
    /// 合成モード（M20 は `"normal"` のみ）。
    #[serde(default)]
    pub mode: LayerBlendMode,
    /// 不透明度（`0.0..=1.0`、既定 `1.0`）。
    #[serde(default = "default_opacity")]
    pub opacity: f64,
    /// `base` 座標系における `top` 左上の配置位置（既定 `(0, 0)`）。
    #[serde(default = "default_offset")]
    pub offset: IPoint,
}

impl OpParams for BlendParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum {
                        values: &["normal"],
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
            ],
        }
    }
}

/// 2 枚の画像を通常モードで合成する（任意マスク付き）。
pub struct Blend;

const INPUTS: &[PortSpec] = &[
    PortSpec::required("base", &[ValueKind::Image]),
    PortSpec::required("top", &[ValueKind::Image]),
    PortSpec::optional("mask", &[ValueKind::Image]),
];

/// 出力の画素形式を決める（docs/editing.md §20.1）。
/// `base` が不透明形式なら不透明を維持し、`base`・`top` の広い方のビット深度・カラーへ昇格する。
pub fn out_format(base: PixelFormat, top: PixelFormat) -> PixelFormat {
    let is_16 = pixels::is_16(base) || pixels::is_16(top);
    let is_color = !pixels::is_gray(base) || !pixels::is_gray(top);
    let has_alpha = base.has_alpha() || base == PixelFormat::Indexed8;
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

/// 整数丸め除算：`⌊(2n + d) / (2d)⌋`。
#[inline]
fn round_div(n: u64, d: u64) -> u64 {
    (2 * n + d) / (2 * d)
}

/// 不透明度（`0.0..=1.0`）の整数化：`⌊opacity * 65535 + 0.5⌋ ∈ [0, 65535]`。
#[inline]
pub(crate) fn opacity_u16(opacity: f64) -> u64 {
    ((opacity * 65_535.0 + 0.5) as u64).min(65_535)
}

/// `p` が `base` 上で画素を変えうる領域（`top` の配置矩形と `base`・任意 `mask` の交差。`opacity == 0` や交差なしは
/// `Area::Empty`、`base`/`top` の大きさが `AtMost` なら保守的に `Area::All`。M20 段 2）。
fn active_area(p: &BlendParams, inputs: &[Shape]) -> Area {
    if opacity_u16(p.opacity) == 0 {
        return Area::Empty;
    }
    let (Some(base_size), Some(top_size)) = (
        inputs.first().and_then(exact_image_size),
        inputs.get(1).and_then(exact_image_size),
    ) else {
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

/// 1 画素の通常合成（docs/editing.md §20.1 凍結整数式・Straight Alpha）。
/// `b`・`t` は出力深さ（8bit: `0..=255`, 16bit: `0..=65535`）に揃えた `[r, g, b, a]`（グレーは `r == g == b`）。
#[inline]
pub(crate) fn blend_normal(b: [u32; 4], t: [u32; 4], o: u64, m: u64, max: u64) -> [u32; 4] {
    const D: u64 = 65_535;
    let a_s = if o == D && m == D {
        u64::from(t[3])
    } else if m == D {
        round_div(u64::from(t[3]) * o, D)
    } else {
        round_div(u64::from(t[3]) * o * m, D * D)
    };
    // 規則 1：実効アルファ 0 は base 画素そのまま（base の α == 0 時の RGB も保持）
    if a_s == 0 {
        return b;
    }
    // 規則 2：完全不透明の top で上書き
    if a_s == max {
        return [t[0], t[1], t[2], max as u32];
    }
    let a_b = u64::from(b[3]);
    // 規則 3：不透明下地（a_b == M）
    if a_b == max {
        let inv = max - a_s;
        return [
            round_div(u64::from(t[0]) * a_s + u64::from(b[0]) * inv, max) as u32,
            round_div(u64::from(t[1]) * a_s + u64::from(b[1]) * inv, max) as u32,
            round_div(u64::from(t[2]) * a_s + u64::from(b[2]) * inv, max) as u32,
            max as u32,
        ];
    }
    // 規則 4：透明下地（a_b == 0）
    if a_b == 0 {
        return [t[0], t[1], t[2], a_s as u32];
    }
    // 規則 5：一般（0 < a_b < M かつ 0 < a_s < M）
    let w_s = a_s * max;
    let w_b = a_b * (max - a_s);
    let w_out = w_s + w_b;
    let a_out = round_div(w_out, max) as u32;
    [
        round_div(u64::from(t[0]) * w_s + u64::from(b[0]) * w_b, w_out) as u32,
        round_div(u64::from(t[1]) * w_s + u64::from(b[1]) * w_b, w_out) as u32,
        round_div(u64::from(t[2]) * w_s + u64::from(b[2]) * w_b, w_out) as u32,
        a_out,
    ]
}

/// `top` の全バイト 0 タイルが「完全透明（α == 0）」を意味するか。
/// アルファ付き形式は常に真、`Indexed8` はパレット 0 番が α == 0 のときのみ真、不透明形式（Rgb*/Gray*）は偽（黒で不透明）。
fn top_zero_is_transparent(top: &Raster) -> bool {
    match top.format() {
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {
            true
        }
        PixelFormat::Indexed8 => top
            .palette()
            .and_then(|p| p.colors.first())
            .is_some_and(|c| c[3] == 0),
        PixelFormat::Rgb8 | PixelFormat::Rgb16 | PixelFormat::Gray8 | PixelFormat::Gray16 => false,
    }
}

/// `base` の全バイト 0 タイルを出力形式へ広げたときも全バイト 0 になるか。
fn base_zero_stays_zero(base: &Raster) -> bool {
    match base.format() {
        PixelFormat::Indexed8 => base
            .palette()
            .and_then(|p| p.colors.first())
            .is_some_and(|&c| c == [0, 0, 0, 0]),
        _ => true,
    }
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
    let (bw, bh) = (base.width(), base.height());
    let (tw, th) = (top.width(), top.height());
    let base_fmt = base.format();
    let top_fmt = top.format();
    let out_fmt = out_format(base_fmt, top_fmt);
    let out_is_16 = pixels::is_16(out_fmt);
    let max = if out_is_16 { 65_535u64 } else { 255u64 };
    let o = opacity_u16(p.opacity);
    let (ox, oy) = (p.offset.x, p.offset.y);
    let same_fmt = out_fmt == base_fmt;
    let share = same_fmt.then_some(base);
    let top_zero_trans = top_zero_is_transparent(top);
    let base_zero_zero = base_zero_stays_zero(base);
    let base_pal = base.palette().map(|pal| pal.colors.as_slice());
    let top_pal = top.palette().map(|pal| pal.colors.as_slice());
    let out_bpp = out_fmt.bytes_per_pixel();
    let top_bpp = top.bpp();
    let _mode = p.mode;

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
                || mask.is_some_and(|m| m.is_zero_tile(tx, ty))
                || (top_zero_trans
                    && all_overlapping_top_tiles_zero(top, ox, oy, ix0, iy0, ix1, iy1));
            if no_effect {
                if same_fmt {
                    return Ok(TileChoice::Share);
                }
                if base_zero_zero && base.is_zero_tile(tx, ty) {
                    return Ok(TileChoice::Zero);
                }
                let base_tile = base.tile(tx, ty);
                let mut buf = alloc_zeroed(rect.w as usize * rect.h as usize * out_bpp)?;
                copy_base_tile(base_fmt, base_pal, base_tile, out_fmt, &mut buf)?;
                return Ok(TileChoice::Data(buf));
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
                            let out_px = blend_normal(b_px, t_px, o, m_val, max);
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
    const VERSION: u16 = 1;
    type Params = BlendParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Map,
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
        let Shape::Image {
            w,
            h,
            fmt: base_fmt,
        } = inputs[0]
        else {
            return Err(bad_input("base は画像にしてください"));
        };
        let Shape::Image { fmt: top_fmt, .. } = inputs[1] else {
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
        let fmt = out_format(base_fmt, top_fmt);
        Ok(Inferred {
            shape: Shape::Image { w, h, fmt },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: w.max().saturating_mul(h.max()),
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
        }
    }

    fn examples() -> Vec<Example<BlendParams>> {
        vec![
            Example {
                name: "normal-rgba8-offset",
                params: BlendParams {
                    mode: LayerBlendMode::Normal,
                    opacity: 0.75,
                    offset: IPoint { x: 200, y: 180 },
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
                    mode: LayerBlendMode::Normal,
                    opacity: 0.6,
                    offset: IPoint { x: -4, y: 3 },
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
                    mode: LayerBlendMode::Normal,
                    opacity: 0.8,
                    offset: IPoint { x: 4, y: 2 },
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
                    mode: LayerBlendMode::Normal,
                    opacity: 0.5,
                    offset: IPoint { x: 2, y: 2 },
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
        ]
    }
}
