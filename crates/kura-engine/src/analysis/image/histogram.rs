//! `image.histogram` v1：1 枚の画像の R・G・B・輝度 Y の 256 段階ヒストグラムと数えた画素の数 N。
//!
//! 定義（凍結する。docs/editing.md §11.3・§19.3）：
//! - 出力は `r`・`g`・`b`・`y`（各 256 のビンの数）と `count`（数えた画素の総数 N）。
//! - 16 ビットの各チャンネルは §5.2 の深さの変換（`imaging::pixels::down16(v) = (2*v + 257) / 514`）で
//!   8 ビットのビン（0..=255）へ落とす。
//! - 輝度 Y は 8 ビットのビンの値から整数 Rec. 709（`imaging::pixels::luma(r, g, b)`）で求める
//!   （16 ビットも `luma(down16(r), down16(g), down16(b))` に凍結し、R・G・B のビンと整合させる）。
//! - グレー（`Gray8`・`GrayA8`・`Gray16`・`GrayA16`）は `R = G = B = Y`。
//! - `Indexed8` はタイルごとに番号ごとの数を数えてから、使われている番号のパレット色（8 ビット RGBA）で数える。
//! - アルファ 0 の画素は数えない（16 ビットは元の 16 ビット値 `a == 0` で判定する。`image.alpha` と同じ）。
//!   アルファ非 0 の画素は重み付けせずに 1 つとして数える。
//! - フレームの列は受けない（v1）。
//! - 整数だけ（`Numeric::Exact`）。タイルごとに並列に数えてタイルの順に足す。
//! - 画素を数える関数（[`count_raster`]・[`count_partial`]）は表示用ヒストグラム（§19.3）と共有する。

use serde::{Deserialize, Serialize};

use crate::analysis::image::{shape_pixels, tile_at, tile_count};
use crate::analysis::{Analysis, AnalysisExample, AnalyzeCx, Estimate, NoParams};
use crate::determinism::par_blocks;
use crate::error::EngineError;
use crate::geom::IRect;
use crate::imaging::pixels::{down16, luma};
use crate::monitor::Monitor;
use crate::op::Numeric;
use crate::render::region::PartialValue;
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// 256 要素の整数配列の serde（要素数 256 を厳密に検証する）。
mod bins_serde {
    use std::fmt;

    use serde::de::{SeqAccess, Visitor};
    use serde::ser::SerializeTuple;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bins: &[u64; 256], s: S) -> Result<S::Ok, S::Error> {
        let mut tup = s.serialize_tuple(256)?;
        for &v in bins {
            tup.serialize_element(&v)?;
        }
        tup.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u64; 256], D::Error> {
        struct BinsVisitor;
        impl<'de> Visitor<'de> for BinsVisitor {
            type Value = [u64; 256];

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("256 個の非負整数からなる配列")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<[u64; 256], A::Error> {
                let mut out = [0u64; 256];
                for (i, slot) in out.iter_mut().enumerate() {
                    *slot = seq
                        .next_element()?
                        .ok_or_else(|| serde::de::Error::invalid_length(i, &self))?;
                }
                if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    return Err(serde::de::Error::invalid_length(257, &self));
                }
                Ok(out)
            }
        }
        d.deserialize_tuple(256, BinsVisitor)
    }
}

/// ヒストグラム解析の結果（各 256 段階の度数と数えた画素総数）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HistogramOutput {
    #[serde(with = "bins_serde")]
    pub r: [u64; 256],
    #[serde(with = "bins_serde")]
    pub g: [u64; 256],
    #[serde(with = "bins_serde")]
    pub b: [u64; 256],
    #[serde(with = "bins_serde")]
    pub y: [u64; 256],
    /// 数えた画素の総数 N（アルファ 0 の画素を除く）。
    pub count: u64,
}
crate::json_output!(HistogramOutput);

impl Default for HistogramOutput {
    fn default() -> Self {
        Self {
            r: [0; 256],
            g: [0; 256],
            b: [0; 256],
            y: [0; 256],
            count: 0,
        }
    }
}

/// 1 タイル分の RGB + Y 度数（1 タイルは最大 256×256 = 65,536 画素なので u32 に収まる）。
struct TileRgby {
    r: [u32; 256],
    g: [u32; 256],
    b: [u32; 256],
    y: [u32; 256],
    count: u32,
}

impl TileRgby {
    fn new() -> Self {
        Self {
            r: [0; 256],
            g: [0; 256],
            b: [0; 256],
            y: [0; 256],
            count: 0,
        }
    }

    #[inline]
    fn push(&mut self, r: u8, g: u8, b: u8) {
        self.r[usize::from(r)] += 1;
        self.g[usize::from(g)] += 1;
        self.b[usize::from(b)] += 1;
        self.y[luma(u32::from(r), u32::from(g), u32::from(b)) as usize] += 1;
        self.count += 1;
    }
}

/// 1 枚の `Raster` からヒストグラムを数える（タイルごとに並列に数え、タイルの順に足す）。
/// 解析 `image.histogram` と表示用ヒストグラム（§19.3）の共有実装。
pub fn count_raster(px: &Raster, mon: &dyn Monitor) -> Result<HistogramOutput, EngineError> {
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    if !px.is_complete() {
        return Err(EngineError::Internal(
            "無効なタイルのある画素からヒストグラムは数えません".into(),
        ));
    }
    let tiles = tile_count(px);
    let fmt = px.format();
    match fmt {
        PixelFormat::Gray8 | PixelFormat::GrayA8 | PixelFormat::Gray16 | PixelFormat::GrayA16 => {
            let parts = par_blocks(tiles, mon, |i| {
                let (_, tile) = tile_at(px, i);
                let mut bins = [0u32; 256];
                let mut count = 0u32;
                match fmt {
                    PixelFormat::Gray8 => {
                        for &v in tile {
                            bins[usize::from(v)] += 1;
                        }
                        count = tile.len() as u32;
                    }
                    PixelFormat::GrayA8 => {
                        for p in tile.as_chunks::<2>().0 {
                            if p[1] != 0 {
                                bins[usize::from(p[0])] += 1;
                                count += 1;
                            }
                        }
                    }
                    PixelFormat::Gray16 => {
                        for p in tile.as_chunks::<2>().0 {
                            let v = down16(u32::from(u16::from_le_bytes([p[0], p[1]]))) as usize;
                            bins[v] += 1;
                        }
                        count = (tile.len() / 2) as u32;
                    }
                    PixelFormat::GrayA16 => {
                        for p in tile.as_chunks::<4>().0 {
                            let a = u16::from_le_bytes([p[2], p[3]]);
                            if a != 0 {
                                let v =
                                    down16(u32::from(u16::from_le_bytes([p[0], p[1]]))) as usize;
                                bins[v] += 1;
                                count += 1;
                            }
                        }
                    }
                    _ => unreachable!(),
                }
                Ok((bins, count))
            })?;
            let mut gray = [0u64; 256];
            let mut total = 0u64;
            for (bins, count) in parts {
                for (dst, v) in gray.iter_mut().zip(bins) {
                    *dst += u64::from(v);
                }
                total += u64::from(count);
            }
            Ok(HistogramOutput {
                r: gray,
                g: gray,
                b: gray,
                y: gray,
                count: total,
            })
        }
        PixelFormat::Rgb8 | PixelFormat::Rgba8 | PixelFormat::Rgb16 | PixelFormat::Rgba16 => {
            let parts = par_blocks(tiles, mon, |i| {
                let (_, tile) = tile_at(px, i);
                let mut h = TileRgby::new();
                match fmt {
                    PixelFormat::Rgb8 => {
                        for p in tile.as_chunks::<3>().0 {
                            h.push(p[0], p[1], p[2]);
                        }
                    }
                    PixelFormat::Rgba8 => {
                        for p in tile.as_chunks::<4>().0 {
                            if p[3] != 0 {
                                h.push(p[0], p[1], p[2]);
                            }
                        }
                    }
                    PixelFormat::Rgb16 => {
                        for p in tile.as_chunks::<6>().0 {
                            let r = down16(u32::from(u16::from_le_bytes([p[0], p[1]]))) as u8;
                            let g = down16(u32::from(u16::from_le_bytes([p[2], p[3]]))) as u8;
                            let b = down16(u32::from(u16::from_le_bytes([p[4], p[5]]))) as u8;
                            h.push(r, g, b);
                        }
                    }
                    PixelFormat::Rgba16 => {
                        for p in tile.as_chunks::<8>().0 {
                            let a = u16::from_le_bytes([p[6], p[7]]);
                            if a != 0 {
                                let r = down16(u32::from(u16::from_le_bytes([p[0], p[1]]))) as u8;
                                let g = down16(u32::from(u16::from_le_bytes([p[2], p[3]]))) as u8;
                                let b = down16(u32::from(u16::from_le_bytes([p[4], p[5]]))) as u8;
                                h.push(r, g, b);
                            }
                        }
                    }
                    _ => unreachable!(),
                }
                Ok(h)
            })?;
            let mut out = HistogramOutput::default();
            for part in parts {
                for i in 0..256 {
                    out.r[i] += u64::from(part.r[i]);
                    out.g[i] += u64::from(part.g[i]);
                    out.b[i] += u64::from(part.b[i]);
                    out.y[i] += u64::from(part.y[i]);
                }
                out.count += u64::from(part.count);
            }
            Ok(out)
        }
        PixelFormat::Indexed8 => {
            let palette = px
                .palette()
                .ok_or_else(|| EngineError::Internal("Indexed8 にパレットがありません".into()))?;
            let parts = par_blocks(tiles, mon, |i| {
                let (_, tile) = tile_at(px, i);
                let mut idx = [0u32; 256];
                for &b in tile {
                    idx[usize::from(b)] += 1;
                }
                Ok(idx)
            })?;
            let mut total_idx = [0u64; 256];
            for part in parts {
                for (dst, v) in total_idx.iter_mut().zip(part) {
                    *dst += u64::from(v);
                }
            }
            let mut out = HistogramOutput::default();
            for (i, &n) in total_idx.iter().enumerate() {
                if n == 0 {
                    continue;
                }
                let color = palette.colors.get(i).ok_or_else(|| {
                    EngineError::Internal("パレットにない番号の画素があります".into())
                })?;
                if color[3] == 0 {
                    continue;
                }
                out.r[usize::from(color[0])] += n;
                out.g[usize::from(color[1])] += n;
                out.b[usize::from(color[2])] += n;
                out.y[luma(
                    u32::from(color[0]),
                    u32::from(color[1]),
                    u32::from(color[2]),
                ) as usize] += n;
                out.count += n;
            }
            Ok(out)
        }
    }
}

/// 表示用ヒストグラム：`PartialValue` の型バリアを保ったまま、指定フレームの全タイルが揃っていることを確認して
/// [`count_raster`] で数える（解析キャッシュには登録しない。縮小レベル・範囲描画の値から呼ばれる）。
pub fn count_partial(
    pv: &PartialValue,
    frame: u32,
    mon: &dyn Monitor,
) -> Result<HistogramOutput, EngineError> {
    match pv.value() {
        Value::Image(img) => {
            if frame != 0 {
                return Err(EngineError::Internal(format!(
                    "1 枚の画像にフレーム {frame} は指定できません"
                )));
            }
            count_raster(&img.px, mon)
        }
        Value::Frames(fr) => {
            let f = fr
                .frames()
                .get(frame as usize)
                .ok_or_else(|| EngineError::Internal(format!("フレーム {frame} がありません")))?;
            count_raster(&f.px, mon)
        }
        Value::Audio(_) | Value::Font(_) | Value::Lut(_) => Err(EngineError::Unsupported(
            "画像以外のヒストグラムは数えません".into(),
        )),
    }
}

/// 1 枚の画像の R・G・B・輝度 Y の 256 段階ヒストグラム解析。
pub struct Histogram;

impl Analysis for Histogram {
    const ID: &'static str = "image.histogram";
    const VERSION: u16 = 1;
    const ACCEPTS: &'static [ValueKind] = &[ValueKind::Image];
    const NUMERIC: Numeric = Numeric::Exact;
    type Params = NoParams;
    type Output = HistogramOutput;

    fn run(_p: &NoParams, v: &Value, cx: &AnalyzeCx<'_>) -> Result<HistogramOutput, EngineError> {
        cx.check()?;
        let Value::Image(img) = v else {
            return Err(EngineError::Internal(format!(
                "{} は 1 枚の画像だけを受け付けます",
                Self::ID
            )));
        };
        count_raster(&img.px, cx.mon)
    }

    fn examples() -> Vec<AnalysisExample<NoParams>> {
        let ex = |name, input| AnalysisExample {
            name,
            params: NoParams {},
            input,
        };
        vec![
            ex(
                "photo-rgb8",
                InputGen::Photo {
                    w: 64,
                    h: 48,
                    seed: 51,
                },
            ),
            ex(
                "rgba8-with-clear",
                InputGen::Sprite {
                    w: 300,
                    h: 280,
                    rect: IRect::new(200, 180, 90, 90),
                },
            ),
            ex(
                "gray8-noise",
                InputGen::Noise {
                    w: 37,
                    h: 29,
                    fmt: PixelFormat::Gray8,
                    seed: 52,
                },
            ),
            ex(
                "graya16-deep",
                InputGen::Noise {
                    w: 33,
                    h: 17,
                    fmt: PixelFormat::GrayA16,
                    seed: 53,
                },
            ),
            ex(
                "rgba16-noise",
                InputGen::Noise {
                    w: 41,
                    h: 23,
                    fmt: PixelFormat::Rgba16,
                    seed: 54,
                },
            ),
            ex(
                "indexed8-palette",
                InputGen::Noise {
                    w: 29,
                    h: 19,
                    fmt: PixelFormat::Indexed8,
                    seed: 55,
                },
            ),
        ]
    }

    fn estimate(_p: &NoParams, input: &Shape) -> Estimate {
        let (pixels, _, _, _) = shape_pixels(input);
        // 4 × 256 個の u64 ＋ count の JSON（各 20 桁 + 区切りでも 22 KiB 未満）
        Estimate {
            cost: pixels,
            bytes: 24_576,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::analysis::image::test_util::run;
    use crate::imaging::pixels::read_rgba;
    use crate::monitor::NoMonitor;
    use crate::value::{Image, ImageMeta, Palette};

    /// すべての形式の 16 ビット→8 ビット・アルファ 0 除外・パレット畳み込みが画素単位の定義と一致する。
    #[test]
    fn matches_per_pixel_definition_for_all_formats() {
        for fmt in [
            PixelFormat::Gray8,
            PixelFormat::GrayA8,
            PixelFormat::Rgb8,
            PixelFormat::Rgba8,
            PixelFormat::Gray16,
            PixelFormat::GrayA16,
            PixelFormat::Rgb16,
            PixelFormat::Rgba16,
            PixelFormat::Indexed8,
        ] {
            let v = (InputGen::Noise {
                w: 270,
                h: 35,
                fmt,
                seed: 99,
            })
            .generate()
            .unwrap();
            let got = run::<Histogram>(&NoParams {}, &v);
            let Value::Image(img) = &v else { panic!() };
            let px = &img.px;
            let pal = px.palette().map(|p| p.colors.clone());
            let mut want = HistogramOutput::default();
            for y in 0..px.height() {
                for x in 0..px.width() {
                    let c = read_rgba(fmt, pal.as_deref(), px.pixel(x, y).unwrap()).unwrap();
                    if c[3] == 0 {
                        continue;
                    }
                    let (r, g, b) = if crate::imaging::pixels::is_16(fmt) {
                        (down16(c[0]) as u8, down16(c[1]) as u8, down16(c[2]) as u8)
                    } else {
                        (c[0] as u8, c[1] as u8, c[2] as u8)
                    };
                    want.r[usize::from(r)] += 1;
                    want.g[usize::from(g)] += 1;
                    want.b[usize::from(b)] += 1;
                    want.y[luma(u32::from(r), u32::from(g), u32::from(b)) as usize] += 1;
                    want.count += 1;
                }
            }
            assert_eq!(got, want, "{fmt:?}");
            assert_eq!(got.r.iter().sum::<u64>(), got.count, "{fmt:?}");
            assert_eq!(got.g.iter().sum::<u64>(), got.count, "{fmt:?}");
            assert_eq!(got.b.iter().sum::<u64>(), got.count, "{fmt:?}");
            assert_eq!(got.y.iter().sum::<u64>(), got.count, "{fmt:?}");
        }
    }

    /// 16 ビットのアルファ = 1 は `down16(1) == 0` だが、元の 16 ビット値が非 0 なので数える。アルファ = 0 だけ省く。
    #[test]
    fn sixteen_bit_alpha_uses_native_zero() {
        let mut rows = Vec::new();
        // 画素 0: a = 0（除外）
        for v in [1000u16, 2000, 3000, 0] {
            rows.extend_from_slice(&v.to_le_bytes());
        }
        // 画素 1: a = 1（数える）
        for v in [65535u16, 0, 32768, 1] {
            rows.extend_from_slice(&v.to_le_bytes());
        }
        let px = Raster::from_rows(2, 1, PixelFormat::Rgba16, None, &rows).unwrap();
        let got = count_raster(&px, &NoMonitor).unwrap();
        assert_eq!(got.count, 1);
        assert_eq!(got.r[255], 1);
        assert_eq!(got.g[0], 1);
        assert_eq!(got.b[down16(32768) as usize], 1);
    }

    /// Indexed8 は使われていないパレット色を数えず、Rgba8 へ広げたものと一致する。
    #[test]
    fn indexed8_ignores_unused_and_transparent_palette_entries() {
        let pal = Palette {
            colors: vec![
                [10, 20, 30, 255],    // 使用・不透明
                [200, 100, 50, 0],    // 使用・透明（除外）
                [255, 255, 255, 255], // 未使用（除外）
            ],
        };
        let px = Raster::from_rows(3, 1, PixelFormat::Indexed8, Some(pal), &[0, 1, 0]).unwrap();
        let got = count_raster(&px, &NoMonitor).unwrap();
        assert_eq!(got.count, 2);
        assert_eq!(got.r[10], 2);
        assert_eq!(got.g[20], 2);
        assert_eq!(got.b[30], 2);
        assert_eq!(got.y[luma(10, 20, 30) as usize], 2);
        assert_eq!(got.r[200], 0);
        assert_eq!(got.r[255], 0);
    }

    /// すべて透明なら count = 0、全ビン 0。
    #[test]
    fn all_transparent_yields_zero_count() {
        let px =
            Raster::from_rows(2, 2, PixelFormat::Rgba8, None, &[10, 20, 30, 0].repeat(4)).unwrap();
        let v = Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }));
        let got = run::<Histogram>(&NoParams {}, &v);
        assert_eq!(got, HistogramOutput::default());
    }

    /// `count_partial` は欠けた（未完）タイルを持つ `PartialValue` を `Internal` で拒否する。
    #[test]
    fn count_partial_refuses_incomplete_tiles() {
        use crate::geom::IRect;
        use crate::render::cache::Origin;
        use crate::render::region::{Area, invalidate};

        let v = (InputGen::Noise {
            w: 300,
            h: 20,
            fmt: PixelFormat::Rgb8,
            seed: 42,
        })
        .generate()
        .unwrap();
        let holed = invalidate(&v, &Area::rect(0, IRect::new(0, 0, 16, 16))).unwrap();
        assert!(!holed.is_complete());
        let pv = PartialValue::new(holed, Origin::Partial);
        let err = count_partial(&pv, 0, &NoMonitor).unwrap_err();
        assert!(matches!(err, EngineError::Internal(_)), "{err:?}");
    }

    /// `count_partial` はフレームの列で `frame != 0` の指定フレームを正しく数え、範囲外は `Internal` で拒否する。
    #[test]
    fn count_partial_counts_nonzero_frame_of_frames() {
        use crate::render::cache::Origin;

        let v = (InputGen::NoiseFrames {
            w: 24,
            h: 18,
            fmt: PixelFormat::Rgba8,
            count: 3,
            seed: 43,
        })
        .generate()
        .unwrap();
        let Value::Frames(fs) = &v else { panic!() };
        let want1 = count_raster(&fs.frames()[1].px, &NoMonitor).unwrap();
        let want2 = count_raster(&fs.frames()[2].px, &NoMonitor).unwrap();
        let pv = PartialValue::new(v.clone(), Origin::Exact);
        assert_eq!(count_partial(&pv, 1, &NoMonitor).unwrap(), want1);
        assert_eq!(count_partial(&pv, 2, &NoMonitor).unwrap(), want2);
        assert!(matches!(
            count_partial(&pv, 3, &NoMonitor),
            Err(EngineError::Internal(_))
        ));
    }
}
