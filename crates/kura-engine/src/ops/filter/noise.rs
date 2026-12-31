//! `filter.noise` v1：ノイズ（docs/editing.md §19.4）。
//!
//! 整数だけで Irwin–Hall（4 つの `u32` の和から平均 `2^33 − 2` を引く）のノイズを加える（`Numeric::Exact`）。
//! 乱数は `determinism::rng_at(seed, y, x * k)`（モノクロ `k = 4`、色 `k = 12` でチャンネル c は `x*12 + c*4`）に従い、
//! 行区間の先頭で 1 回だけ生成器を作って順に読む（タイル・並列・範囲描画によらずビット一致）。
//! 色チャンネルだけを変え、アルファは変えない。`amount = 0` は入力をそのまま返す。
//! モノクロはグレーのまま、色ノイズはグレーを RGB に広げる。`Indexed8` は `Rgba8` になる。

use rand_chacha::rand_core::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::determinism;
use crate::error::{EngineError, Issues};
use crate::imaging::pixels::{channel_max, is_16, is_gray};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Numeric, Op, OpParams, ParamKind, ParamSchema,
    Signature, Unit, spec,
};
use crate::ops::filter;
use crate::ops::util::image_of;
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, Tiles, base_image, pick_of};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, TILE, Value};

/// `⌊(√3 / 4) · 2^32 + 0.5⌋`（凍結定数。標準偏差が `0.25 · (amount / 100) · M` になる）。
pub const NOISE_K: i128 = 1_859_775_393;
/// 4 つの `u32` の和の厳密な平均 `4 · (2^32 − 1) / 2 = 2^33 − 2`。
const IRWIN_HALL_MEAN: i128 = 8_589_934_590;

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NoiseParams {
    /// 量（0〜100、小数。既定 10）。プレビューレベル k では `2^k` で割る。
    pub amount: f64,
    /// モノクロ（真：R・G・B に同じ値、グレーはグレーのまま。偽：チャンネル別に別の値、グレーは RGB に広げる）。既定 真。
    pub monochrome: bool,
}

impl Default for NoiseParams {
    fn default() -> Self {
        Self {
            amount: 10.0,
            monochrome: true,
        }
    }
}

impl NoiseParams {
    fn identity(&self) -> bool {
        self.amount <= 0.0
    }

    fn widen(&self) -> bool {
        !self.monochrome
    }
}

impl OpParams for NoiseParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "amount",
                    ParamKind::Float {
                        min: 0.0,
                        max: 100.0,
                        step: 0.1,
                    },
                    Unit::None,
                    json!(10.0),
                ),
                spec("monochrome", ParamKind::Bool, Unit::None, json!(true)),
            ],
        }
    }
}

/// 4 つの `u32` から整数ノイズ変位 `n` を求める。
#[inline]
fn next_delta(rng: &mut rand_chacha::ChaCha8Rng, scale_akm: i128) -> i128 {
    let u0 = i128::from(rng.next_u32());
    let u1 = i128::from(rng.next_u32());
    let u2 = i128::from(rng.next_u32());
    let u3 = i128::from(rng.next_u32());
    let d = (u0 + u1 + u2 + u3) - IRWIN_HALL_MEAN;
    (d * scale_akm + (1i128 << 79)) >> 80
}

fn apply_noise_raster(
    src: &Raster,
    out_fmt: PixelFormat,
    amount: f64,
    monochrome: bool,
    seed: u64,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
) -> Result<Raster, EngineError> {
    let in_fmt = src.format();
    let six = is_16(out_fmt);
    let max_u32 = channel_max(out_fmt);
    let max_i128 = i128::from(max_u32);
    // f64 四則と floor のみ（mul_add なし）でターゲット間ビット一致
    let a_int = ((amount * 65_536.0) / 100.0 + 0.5).floor() as i128;
    // A · K · M はタイル内で不変（|D·A·K·M| < 2^96 ≪ i128::MAX）
    let scale_akm = a_int * NOISE_K * max_i128;

    let in_bpp = in_fmt.bytes_per_pixel();
    let out_bpp = out_fmt.bytes_per_pixel();
    let in_gray = is_gray(in_fmt);
    let out_gray = is_gray(out_fmt);
    let has_alpha = out_fmt.has_alpha();
    let pal = src.palette().map(|p| p.colors.as_slice());
    let words_per_px: u128 = if monochrome { 4 } else { 12 };

    let tile_fn = |t: crate::geom::IRect, out: &mut [u8]| -> Result<(), EngineError> {
        let (tx, ty) = ((t.x as u32) / TILE, (t.y as u32) / TILE);
        let input = src.tile(tx, ty);
        let tw = t.w as usize;
        let th = t.h as usize;
        if input.len() != tw * th * in_bpp || out.len() != tw * th * out_bpp {
            return Err(EngineError::Internal(
                "ノイズのタイルの大きさが合いません".into(),
            ));
        }
        let x0 = t.x as u32;
        let y0 = t.y as u32;
        let start_word = u128::from(x0) * words_per_px;

        for dy in 0..th {
            let y = y0 + dy as u32;
            let mut rng = determinism::rng_at(seed, u64::from(y), start_word);
            let in_row = &input[dy * tw * in_bpp..(dy + 1) * tw * in_bpp];
            let out_row = &mut out[dy * tw * out_bpp..(dy + 1) * tw * out_bpp];
            for (ip, op) in in_row
                .chunks_exact(in_bpp)
                .zip(out_row.chunks_exact_mut(out_bpp))
            {
                // 入力色 (r, g, b) と α を読む
                let (r, g, b, a_raw): (i128, i128, i128, u32) = match in_fmt {
                    PixelFormat::Indexed8 => {
                        let c = pal.and_then(|p| p.get(usize::from(ip[0]))).ok_or_else(|| {
                            EngineError::Internal("パレットにない番号の画素があります".into())
                        })?;
                        (
                            i128::from(c[0]),
                            i128::from(c[1]),
                            i128::from(c[2]),
                            u32::from(c[3]),
                        )
                    }
                    _ if six => {
                        if in_gray {
                            let yv = i128::from(u16::from_le_bytes([ip[0], ip[1]]));
                            let av = if has_alpha {
                                u32::from(u16::from_le_bytes([ip[2], ip[3]]))
                            } else {
                                max_u32
                            };
                            (yv, yv, yv, av)
                        } else {
                            let rv = i128::from(u16::from_le_bytes([ip[0], ip[1]]));
                            let gv = i128::from(u16::from_le_bytes([ip[2], ip[3]]));
                            let bv = i128::from(u16::from_le_bytes([ip[4], ip[5]]));
                            let av = if has_alpha {
                                u32::from(u16::from_le_bytes([ip[6], ip[7]]))
                            } else {
                                max_u32
                            };
                            (rv, gv, bv, av)
                        }
                    }
                    _ => {
                        if in_gray {
                            let yv = i128::from(ip[0]);
                            let av = if has_alpha { u32::from(ip[1]) } else { max_u32 };
                            (yv, yv, yv, av)
                        } else {
                            let av = if has_alpha { u32::from(ip[3]) } else { max_u32 };
                            (i128::from(ip[0]), i128::from(ip[1]), i128::from(ip[2]), av)
                        }
                    }
                };

                let (nr, ng, nb) = if monochrome {
                    let n = next_delta(&mut rng, scale_akm);
                    (n, n, n)
                } else {
                    let dr = next_delta(&mut rng, scale_akm);
                    let dg = next_delta(&mut rng, scale_akm);
                    let db = next_delta(&mut rng, scale_akm);
                    (dr, dg, db)
                };

                let cr = (r + nr).clamp(0, max_i128) as u32;
                if out_gray {
                    if six {
                        op[0..2].copy_from_slice(&(cr as u16).to_le_bytes());
                        if has_alpha {
                            op[2..4].copy_from_slice(&(a_raw as u16).to_le_bytes());
                        }
                    } else {
                        op[0] = cr as u8;
                        if has_alpha {
                            op[1] = a_raw as u8;
                        }
                    }
                } else {
                    let cg = (g + ng).clamp(0, max_i128) as u32;
                    let cb = (b + nb).clamp(0, max_i128) as u32;
                    if six {
                        op[0..2].copy_from_slice(&(cr as u16).to_le_bytes());
                        op[2..4].copy_from_slice(&(cg as u16).to_le_bytes());
                        op[4..6].copy_from_slice(&(cb as u16).to_le_bytes());
                        if has_alpha {
                            op[6..8].copy_from_slice(&(a_raw as u16).to_le_bytes());
                        }
                    } else {
                        op[0] = cr as u8;
                        op[1] = cg as u8;
                        op[2] = cb as u8;
                        if has_alpha {
                            op[3] = a_raw as u8;
                        }
                    }
                }
            }
        }
        Ok(())
    };

    let (w, h) = (src.width(), src.height());
    match pick {
        None => Raster::from_tile_fn(w, h, out_fmt, None, mon, tile_fn),
        Some((tiles, base)) => {
            Raster::from_tiles_picked(w, h, out_fmt, None, mon, tiles, base, tile_fn)
        }
    }
}

fn apply_noise_value(
    p: &NoiseParams,
    inputs: &[&Value],
    cx: &ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    if p.identity() {
        return filter::apply_identity(inputs, cx.mon, region);
    }
    let img = image_of(inputs[0], Noise::ID)?;
    let src = &img.px;
    let out_fmt = filter::out_format(src.format(), false, p.widen());
    let pick_pair = match region {
        None => None,
        Some((tiles, base)) => Some((
            pick_of(tiles, 0, src.width(), src.height()),
            base_image(base)?,
        )),
    };
    let pick_ref: Option<(&_, Option<&Raster>)> = pick_pair.as_ref().map(|(t, b)| (t, *b));
    let px = apply_noise_raster(
        src,
        out_fmt,
        p.amount,
        p.monochrome,
        cx.seed,
        cx.mon,
        pick_ref,
    )?;
    Ok(filter::wrap_image(px, img.meta.clone()))
}

/// ノイズ。
pub struct Noise;

impl Op for Noise {
    const ID: &'static str = "filter.noise";
    const VERSION: u16 = 1;
    type Params = NoiseParams;

    fn signature() -> Signature {
        filter::signature(Numeric::Exact)
    }

    fn infer(p: &NoiseParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        filter::infer(p.identity(), p.widen(), inputs, &Self::signature())
    }

    fn apply(
        p: &NoiseParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        apply_noise_value(p, inputs, cx, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<NoiseParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "mono-rgba8-across-tiles",
                params: NoiseParams {
                    amount: 12.0,
                    monochrome: true,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 231)],
            },
            Example {
                name: "color-rgb16",
                params: NoiseParams {
                    amount: 25.0,
                    monochrome: false,
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 232)],
            },
            Example {
                name: "color-gray8-widens-to-rgb8",
                params: NoiseParams {
                    amount: 15.0,
                    monochrome: false,
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 233)],
            },
            Example {
                name: "mono-gray8-stays-gray",
                params: NoiseParams {
                    amount: 18.0,
                    monochrome: true,
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 234)],
            },
            Example {
                name: "indexed-frames-to-rgba8",
                params: NoiseParams {
                    amount: 10.0,
                    monochrome: true,
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 11,
                    h: 9,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 235,
                }],
            },
            Example {
                name: "identity-zero-amount",
                params: NoiseParams {
                    amount: 0.0,
                    monochrome: false,
                },
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 236)],
            },
        ]
    }

    fn effect(p: &NoiseParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &NoiseParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &NoiseParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(apply_noise_value(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &NoiseParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &NoiseParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> NoiseParams {
        NoiseParams {
            amount: filter::scale_positive(p.amount, level),
            monochrome: p.monochrome,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;

    /// 画素ごとの `rng_at(seed, y, x*k)` と行先頭からの順次読みがビット単位で一致する（タイル境界またぎ含む）。
    #[test]
    fn row_sequential_rng_matches_per_pixel_rng_at() {
        let seed = 0x1234_5678_9abc_def0;
        let src_r = Raster::filled(270, 260, PixelFormat::Rgb8, None, &[128, 128, 128]).unwrap();
        for monochrome in [true, false] {
            let amount = 20.0;
            let out_r = apply_noise_raster(
                &src_r,
                PixelFormat::Rgb8,
                amount,
                monochrome,
                seed,
                &NoMonitor,
                None,
            )
            .unwrap();

            let a_int = ((amount * 65_536.0) / 100.0 + 0.5).floor() as i128;
            let scale_akm = a_int * NOISE_K * 255;
            let k: u128 = if monochrome { 4 } else { 12 };
            for &(x, y) in &[(0u32, 0u32), (255, 0), (256, 0), (269, 255), (260, 259)] {
                let mut rng = determinism::rng_at(seed, u64::from(y), u128::from(x) * k);
                let px = out_r.pixel(x, y).unwrap();
                if monochrome {
                    let d = next_delta(&mut rng, scale_akm);
                    let want = (128 + d).clamp(0, 255) as u8;
                    assert_eq!(px, &[want, want, want]);
                } else {
                    let dr = next_delta(&mut rng, scale_akm);
                    let dg = next_delta(&mut rng, scale_akm);
                    let db = next_delta(&mut rng, scale_akm);
                    assert_eq!(
                        px,
                        &[
                            (128 + dr).clamp(0, 255) as u8,
                            (128 + dg).clamp(0, 255) as u8,
                            (128 + db).clamp(0, 255) as u8,
                        ]
                    );
                }
            }
        }
    }

    /// 中間灰色画像に適用したノイズの標準偏差が `0.25 · (amount / 100) · M` に一致する。
    #[test]
    fn noise_standard_deviation_matches_formula() {
        // 16 ビット中央値（32768）なら飽和せず標準偏差を精密に測れる
        let mid = 32_768u16.to_le_bytes();
        let raster = Raster::filled(256, 256, PixelFormat::Gray16, None, &mid).unwrap();
        let amount = 20.0;
        let out_r = apply_noise_raster(
            &raster,
            PixelFormat::Gray16,
            amount,
            true,
            42,
            &NoMonitor,
            None,
        )
        .unwrap();
        let mut sum = 0.0f64;
        let mut sum_sq = 0.0f64;
        let n = 256.0 * 256.0;
        for y in 0..256 {
            for x in 0..256 {
                let p = out_r.pixel(x, y).unwrap();
                let diff = f64::from(u16::from_le_bytes([p[0], p[1]])) - 32_768.0;
                sum += diff;
                sum_sq += diff * diff;
            }
        }
        let mean = sum / n;
        let std = (sum_sq / n - mean * mean).sqrt();
        let expected = 0.25 * (amount / 100.0) * 65_535.0; // = 3276.75
        assert!(mean.abs() < 40.0, "平均が 0 からずれています: {mean}");
        let rel = (std - expected).abs() / expected;
        assert!(
            rel < 0.02,
            "標準偏差が式と合いません: got={std:.2} want={expected:.2} (rel={rel:.4})"
        );
    }

    /// 極小 `amount > 0`（プレビューの粗いレベル等で `A == 0` になる値）でも、推論どおり形式を広げて返す（`Internal` にならない）。
    #[test]
    fn tiny_positive_amount_still_widens_format() {
        let gray = Raster::filled(8, 8, PixelFormat::Gray8, None, &[50]).unwrap();
        let out_r =
            apply_noise_raster(&gray, PixelFormat::Rgb8, 1e-6, false, 1, &NoMonitor, None).unwrap();
        assert_eq!(out_r.format(), PixelFormat::Rgb8);
        assert_eq!(out_r.pixel(0, 0).unwrap(), &[50, 50, 50]);
    }
}
