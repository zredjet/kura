//! 調整の表（M19。docs/editing.md §19.1 の「表の操作」）。チャンネルごとに独立で位置によらない調整（露出・ホワイトバランス・
//! トーン・レベル・カーブ）は、R・G・B ごとの表（8 ビットは 256、16 ビットは 65,536 の項目）を作り、適用するときは整数で引く。
//!
//! - 表の項目は出力の符号化の値（0..=M）。作り方は 2 通り：符号化された値の関数は [`quantize`]（f64 で
//!   `⌊clamp(f(c/M), 0, 1)·M + 0.5⌋`）、線形光の関数は [`linear_entry`]（`encode(f32(f(f64(dec[c]))))`。`imaging::linear`）。
//! - 項目は独立に求まるので、ブロックに分けて `par_blocks` で作る（値は分け方によらない）。
//! - 適用方法（[`apply`]）：アルファは変えない。グレーのまま描くときは R の表を使い、RGB に広げるときは R・G・B の表をそれぞれ
//!   適用する。Indexed8 はパレットの色（8 ビット）に適用し、番号とタイルはそのまま。表が恒等で形式が変わらなければ入力を
//!   そのまま返す（タイルを共有する。ビット単位で同じ）。表の深さは形式の深さ（Indexed8 は 8 ビット）。
//! - 画素ごとに色を混ぜる操作（しきい値、段 2 の色相彩度明度など）は [`apply_with`] で同じ経路を通る（グレーは (v, v, v) を
//!   入れて R を書く）。

use std::sync::Arc;

use crate::determinism::par_blocks;
use crate::error::EngineError;
use crate::geom::IRect;
use crate::imaging::linear::{encode, tables};
use crate::imaging::pixels::{is_16, is_gray};
use crate::math;
use crate::monitor::Monitor;
use crate::render::region::Tiles;
use crate::value::{Palette, PixelFormat, Raster, TILE};

/// 表を作るブロックの項目の数（並列の分け方。値には効かない）。
const BUILD_BLOCK: usize = 4_096;

/// R・G・B の表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Luts {
    sixteen: bool,
    t: [Arc<Vec<u16>>; 3],
}

impl Luts {
    /// チャンネル `ch`（0 = R・1 = G・2 = B）の符号化の値 `c` を、出力の符号化の値（0..=M）にする関数で作る。
    /// `same` が真なら 3 つのチャンネルに同じ関数（R の関数）を使い、1 つだけ作って共有する。
    pub fn build(
        sixteen: bool,
        same: bool,
        mon: &dyn Monitor,
        f: impl Fn(usize, u32) -> u32 + Sync + Send,
    ) -> Result<Self, EngineError> {
        let n = if sixteen { 65_536usize } else { 256 };
        let max = (n - 1) as u32;
        let one = |ch: usize| -> Result<Arc<Vec<u16>>, EngineError> {
            let blocks = n.div_ceil(BUILD_BLOCK);
            let parts = par_blocks(blocks, mon, |b| {
                let lo = b * BUILD_BLOCK;
                let hi = (lo + BUILD_BLOCK).min(n);
                (lo..hi)
                    .map(|c| {
                        let v = f(ch, c as u32);
                        if v > max {
                            return Err(EngineError::Internal(format!(
                                "表の値 {v} が範囲の外です"
                            )));
                        }
                        Ok(v as u16)
                    })
                    .collect::<Result<Vec<u16>, EngineError>>()
            })?;
            Ok(Arc::new(parts.concat()))
        };
        let r = one(0)?;
        let (g, b) = if same {
            (r.clone(), r.clone())
        } else {
            (one(1)?, one(2)?)
        };
        Ok(Self {
            sixteen,
            t: [r, g, b],
        })
    }

    /// 16 ビットの表か。
    pub fn sixteen(&self) -> bool {
        self.sixteen
    }

    /// チャンネル `ch` の表。
    pub fn table(&self, ch: usize) -> &[u16] {
        &self.t[ch.min(2)]
    }

    /// すべてのチャンネルで恒等か。
    pub fn is_identity(&self) -> bool {
        self.t
            .iter()
            .all(|t| t.iter().enumerate().all(|(i, v)| usize::from(*v) == i))
    }
}

/// 符号化された値の表の項目：関数の値 y（f64）を `⌊clamp(y, 0, 1)·M + 0.5⌋` にする（M は 255 か 65535）。
pub fn quantize(sixteen: bool, y: f64) -> u32 {
    let m = if sixteen { 65_535.0 } else { 255.0 };
    // clamp(y)·M + 0.5 は 0.5〜M + 0.5 の中なので、u32 に収まる
    (clamp01(y) * m + 0.5).floor() as u32
}

/// 線形光の表の項目：符号化の値 c を、線形光の関数 `f` で `encode(f32(f(f64(dec[c]))))` にする（resample と同じ行き来）。
/// c は 0..=M（M は 255 か 65535）。
pub fn linear_entry(sixteen: bool, c: u32, f: impl Fn(f64) -> f64) -> u32 {
    let t = tables(sixteen);
    let l = t.dec.get(c as usize).copied().unwrap_or(1.0);
    encode(f(f64::from(l)) as f32, &t.enc)
}

/// [0, 1] に切る（NaN は 0）。
pub fn clamp01(x: f64) -> f64 {
    math::min(math::max(x, 0.0), 1.0)
}

/// 表を適用したときの出力の形式：グレーを RGB に広げるなら広げた形式、ほかは入力のまま。
pub fn widened(fmt: PixelFormat) -> PixelFormat {
    match fmt {
        PixelFormat::Gray8 => PixelFormat::Rgb8,
        PixelFormat::GrayA8 => PixelFormat::Rgba8,
        PixelFormat::Gray16 => PixelFormat::Rgb16,
        PixelFormat::GrayA16 => PixelFormat::Rgba16,
        other => other,
    }
}

/// 画素に表を適用する。`out_fmt` は入力の形式か、グレーを RGB に広げた形式（[`widened`]。推論で決めたもの）。
/// `pick` があれば範囲の描画（そのタイルだけを描き、ほかは前の値 `base` のタイルか無効なタイル）。
/// 表が恒等で形式が変わらなければ、入力をそのまま返す（タイルを共有する）。
pub fn apply(
    src: &Raster,
    out_fmt: PixelFormat,
    luts: &Luts,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
) -> Result<Raster, EngineError> {
    if luts.sixteen() != is_16(src.format()) {
        return Err(EngineError::Internal("表の深さが画素と合いません".into()));
    }
    if out_fmt == src.format() && luts.is_identity() {
        return match pick {
            None => Ok(src.clone()),
            Some((tiles, base)) => Raster::splice(src, tiles, base),
        };
    }
    let (r, g, b) = (luts.table(0), luts.table(1), luts.table(2));
    apply_with(src, out_fmt, mon, pick, |c| [r[c[0]], g[c[1]], b[c[2]]])
}

/// 画素ごとの色の関数 `f`（入力の (R, G, B)（グレーは (v, v, v)。その形式の深さ、Indexed8 はパレットの 8 ビット）→
/// 出力の (R, G, B)（同じ深さ。グレーのまま描くときは R だけを書く））を適用する。アルファは変えない。Indexed8 はパレットの
/// 色に適用し、番号とタイルはそのまま。`out_fmt`・`pick` は [`apply`] と同じ。
pub fn apply_with<F>(
    src: &Raster,
    out_fmt: PixelFormat,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
    f: F,
) -> Result<Raster, EngineError>
where
    F: Fn([usize; 3]) -> [u16; 3] + Sync + Send,
{
    let in_fmt = src.format();
    if out_fmt != in_fmt && out_fmt != widened(in_fmt) {
        return Err(EngineError::Internal(format!(
            "調整の出力の形式 {out_fmt:?} は入力 {in_fmt:?} から作れません"
        )));
    }
    if in_fmt == PixelFormat::Indexed8 {
        let pal = src
            .palette()
            .ok_or_else(|| EngineError::Internal("パレットがありません".into()))?;
        let mut colors = Vec::with_capacity(pal.colors.len());
        for c in &pal.colors {
            let o = f([usize::from(c[0]), usize::from(c[1]), usize::from(c[2])]);
            let byte = |v: u16| {
                u8::try_from(v)
                    .map_err(|_| EngineError::Internal("パレットの色が 8 ビットを超えます".into()))
            };
            colors.push([byte(o[0])?, byte(o[1])?, byte(o[2])?, c[3]]);
        }
        let spliced;
        let from = match pick {
            None => src,
            Some((tiles, base)) => {
                spliced = Raster::splice(src, tiles, base)?;
                &spliced
            }
        };
        return from.with_palette(Palette { colors }, mon);
    }
    let tile = tile_fn(src, out_fmt, f);
    let (w, h) = (src.width(), src.height());
    match pick {
        None => Raster::from_tile_fn(w, h, out_fmt, None, mon, tile),
        Some((tiles, base)) => {
            Raster::from_tiles_picked(w, h, out_fmt, None, mon, tiles, base, tile)
        }
    }
}

/// 形式の並び（色のチャンネルの数・アルファがあるか・1 チャンネルのバイト数）。
fn layout(fmt: PixelFormat) -> (usize, bool, usize) {
    let colors = if is_gray(fmt) { 1 } else { 3 };
    (colors, fmt.has_alpha(), if is_16(fmt) { 2 } else { 1 })
}

/// 出力のタイル 1 枚を描く閉包（全体の描画と範囲の描画が同じものを使う）。
fn tile_fn<'a, F>(
    src: &'a Raster,
    out_fmt: PixelFormat,
    f: F,
) -> impl Fn(IRect, &mut [u8]) -> Result<(), EngineError> + Sync + Send + 'a
where
    F: Fn([usize; 3]) -> [u16; 3] + Sync + Send + 'a,
{
    let (ic, ia, d) = layout(src.format());
    let (oc, oa, _) = layout(out_fmt);
    let (ibpp, obpp) = (src.bpp(), out_fmt.bytes_per_pixel());
    move |t, out| {
        let (tx, ty) = ((t.x as u32) / TILE, (t.y as u32) / TILE);
        let input = src.tile(tx, ty);
        let n = t.w as usize * t.h as usize;
        if input.len() != n * ibpp || out.len() != n * obpp || ia != oa {
            return Err(EngineError::Internal(
                "調整の適用方法の大きさが合いません".into(),
            ));
        }
        let read = |px: &[u8], k: usize| -> usize {
            if d == 2 {
                usize::from(u16::from_le_bytes([px[k * 2], px[k * 2 + 1]]))
            } else {
                usize::from(px[k])
            }
        };
        let write = |px: &mut [u8], k: usize, v: u16| -> Result<(), EngineError> {
            if d == 2 {
                px[k * 2..k * 2 + 2].copy_from_slice(&v.to_le_bytes());
            } else {
                // 8 ビットの関数は 255 までを返す規約（表は作るときにも確認する。Indexed8 の経路と同じく、超えたらエラー）
                px[k] = u8::try_from(v)
                    .map_err(|_| EngineError::Internal("調整の値が 8 ビットを超えます".into()))?;
            }
            Ok(())
        };
        for (ip, op) in input.chunks_exact(ibpp).zip(out.chunks_exact_mut(obpp)) {
            let c = if ic == 1 {
                let v = read(ip, 0);
                [v, v, v]
            } else {
                [read(ip, 0), read(ip, 1), read(ip, 2)]
            };
            let o = f(c);
            for (k, v) in o.iter().enumerate().take(oc) {
                write(op, k, *v)?;
            }
            if ia {
                // アルファは最後のチャンネル（そのままコピーする）
                op[obpp - d..].copy_from_slice(&ip[ibpp - d..]);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;
    use crate::testgen::InputGen;
    use crate::value::Value;

    fn noise(fmt: PixelFormat) -> Raster {
        let Value::Image(img) = (InputGen::Noise {
            w: 300,
            h: 270,
            fmt,
            seed: 3,
        })
        .generate()
        .unwrap() else {
            panic!()
        };
        img.px.clone()
    }

    #[test]
    fn identity_shares_the_input_and_invert_matches_the_pixel_formula() {
        for fmt in [
            PixelFormat::Gray8,
            PixelFormat::GrayA16,
            PixelFormat::Rgb8,
            PixelFormat::Rgba16,
            PixelFormat::Indexed8,
        ] {
            let src = noise(fmt);
            let six = is_16(fmt);
            let id = Luts::build(six, true, &NoMonitor, |_, c| c).unwrap();
            assert!(id.is_identity());
            let out = apply(&src, fmt, &id, &NoMonitor, None).unwrap();
            assert!(out.shares_tile(&src, 0, 0), "{fmt:?}");
            let m = if six { 65_535 } else { 255 };
            let inv = Luts::build(six, true, &NoMonitor, |_, c| m - c).unwrap();
            let out = apply(&src, fmt, &inv, &NoMonitor, None).unwrap();
            for (x, y) in [(0, 0), (299, 269), (257, 13)] {
                let a = crate::imaging::pixels::read_rgba(
                    fmt,
                    src.palette().map(|p| p.colors.as_slice()),
                    src.pixel(x, y).unwrap(),
                )
                .unwrap();
                let b = crate::imaging::pixels::read_rgba(
                    fmt,
                    out.palette().map(|p| p.colors.as_slice()),
                    out.pixel(x, y).unwrap(),
                )
                .unwrap();
                let mm = if fmt == PixelFormat::Indexed8 { 255 } else { m };
                assert_eq!(
                    b,
                    [mm - a[0], mm - a[1], mm - a[2], a[3]],
                    "{fmt:?} ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn gray_widens_with_each_channel_table() {
        let src = noise(PixelFormat::GrayA8);
        let luts = Luts::build(
            false,
            false,
            &NoMonitor,
            |ch, c| if ch == 1 { 255 - c } else { c },
        )
        .unwrap();
        let out = apply(&src, PixelFormat::Rgba8, &luts, &NoMonitor, None).unwrap();
        assert_eq!(out.format(), PixelFormat::Rgba8);
        let (s, o) = (src.pixel(5, 7).unwrap(), out.pixel(5, 7).unwrap());
        assert_eq!(o, &[s[0], 255 - s[0], s[0], s[1]]);
        // 恒等でも、推論が広げた形式なら値を変えずに広げる
        let id = Luts::build(false, true, &NoMonitor, |_, c| c).unwrap();
        let out = apply(&src, PixelFormat::Rgba8, &id, &NoMonitor, None).unwrap();
        assert_eq!(out.pixel(5, 7).unwrap(), &[s[0], s[0], s[0], s[1]]);
    }

    #[test]
    fn quantized_and_linear_entries_round_and_clamp() {
        assert_eq!(
            [0.0, 64.0 / 255.0 * 2.0, 2.0, -1.0, f64::NAN].map(|y| quantize(false, y)),
            [0, 128, 255, 0, 0]
        );
        for c in [0u32, 1, 1_000, 40_000, 65_535] {
            assert_eq!(linear_entry(true, c, |l| l), c);
        }
        assert_eq!(linear_entry(false, 255, |l| l * 2.0), 255);
        assert!(linear_entry(false, 100, |l| l * 2.0) > 100);
    }
}
