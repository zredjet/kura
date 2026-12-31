//! `filter.unsharp_mask` v1：アンシャープマスク（docs/editing.md §19.4）。
//!
//! 符号化された値 `v` とアルファ `α` から、ガウスぼかしと同じ分離ぼかしカーネル（線形変換なし）で
//! `B = blur(v·α)`・`Bα = blur(α)` を作り、`b = B / Bα`（`Bα = 0` なら `b = v`）との差 `diff = v − b` を
//! チャンネルごとにしきい値（8 ビット尺度、16 ビットは 257 倍）と比べて `v′ = clamp(v + amount·diff)` にする。
//! アルファは変えない。`amount = 0` は入力をそのまま返す。グレーはグレーのまま、`Indexed8` は `Rgba8` になる。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::lut;
use crate::imaging::pixels::{channel_max, is_16, is_gray};
use crate::imaging::resample::smooth_format;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Numeric, Op, OpParams, ParamKind, ParamSchema,
    Signature, Unit, Work, spec,
};
use crate::ops::filter::{
    self,
    blur_core::{
        BlurPlan, BlurSpace, INV_SCALE_F64, SCALE, apply_blur, blur_reach, blur_work_bytes,
    },
};
use crate::ops::util::image_of;
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, base_image, pick_of};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, TILE, Value};

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UnsharpMaskParams {
    /// 適用量（%。0〜500、1 刻み。既定 100）。
    pub amount: f64,
    /// ぼかしの半径 σ（px。0.1〜250、0.1 刻み。既定 1.0）。
    pub radius: f64,
    /// しきい値（0〜255、1 刻み。8 ビット尺度、16 ビットは 257 倍して比べる。既定 0）。
    pub threshold: u32,
}

impl Default for UnsharpMaskParams {
    fn default() -> Self {
        Self {
            amount: 100.0,
            radius: 1.0,
            threshold: 0,
        }
    }
}

impl UnsharpMaskParams {
    fn identity(&self) -> bool {
        self.amount <= 0.0 || self.radius <= 0.0
    }
}

impl OpParams for UnsharpMaskParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "amount",
                    ParamKind::Float {
                        min: 0.0,
                        max: 500.0,
                        step: 1.0,
                    },
                    Unit::Percent,
                    json!(100.0),
                ),
                spec(
                    "radius",
                    ParamKind::Float {
                        min: 0.1,
                        max: 250.0,
                        step: 0.1,
                    },
                    Unit::Px,
                    json!(1.0),
                ),
                spec(
                    "threshold",
                    ParamKind::Int {
                        min: 0,
                        max: 255,
                        step: 1,
                    },
                    Unit::None,
                    json!(0),
                ),
            ],
        }
    }
}

/// 1 タイル行のぼかし済み固定小数と元の画素から、アンシャープマスクの出力行を作る。
#[allow(clippy::too_many_arguments)]
fn write_unsharp_row(
    src: &Raster,
    out_fmt: PixelFormat,
    tx: u32,
    ty: u32,
    y_global: u32,
    amount_factor: f64,
    thresh_m: f64,
    blurred: &[u32],
    dst: &mut [u8],
) -> Result<(), EngineError> {
    let in_fmt = src.format();
    let six = is_16(out_fmt);
    let max_u32 = channel_max(out_fmt);
    let max_f64 = f64::from(max_u32);
    let inv_max = 1.0 / max_f64;
    let has_alpha = out_fmt.has_alpha();
    let nc = if is_gray(out_fmt) { 1usize } else { 3 };
    let ch = if has_alpha { nc + 1 } else { nc };
    let in_bpp = in_fmt.bytes_per_pixel();
    let out_bpp = out_fmt.bytes_per_pixel();
    let pal = src.palette().map(|p| p.colors.as_slice());

    let tr = src.tile_rect(tx, ty);
    let local_y = (y_global - ty * TILE) as usize;
    let in_tile = src.tile(tx, ty);
    let in_row_start = local_y * tr.w as usize * in_bpp;
    let in_row = &in_tile[in_row_start..in_row_start + tr.w as usize * in_bpp];

    for ((raw_px, b_px), dst_px) in in_row
        .chunks_exact(in_bpp)
        .zip(blurred.chunks_exact(ch))
        .zip(dst.chunks_exact_mut(out_bpp))
    {
        // 元画素を (色[0..nc], α) として読む
        let mut orig = [0u32; 4];
        match in_fmt {
            PixelFormat::Gray8 => orig[0] = u32::from(raw_px[0]),
            PixelFormat::GrayA8 => {
                orig[0] = u32::from(raw_px[0]);
                orig[1] = u32::from(raw_px[1]);
            }
            PixelFormat::Rgb8 => {
                orig[0] = u32::from(raw_px[0]);
                orig[1] = u32::from(raw_px[1]);
                orig[2] = u32::from(raw_px[2]);
            }
            PixelFormat::Rgba8 => {
                orig[0] = u32::from(raw_px[0]);
                orig[1] = u32::from(raw_px[1]);
                orig[2] = u32::from(raw_px[2]);
                orig[3] = u32::from(raw_px[3]);
            }
            PixelFormat::Gray16 => {
                orig[0] = u32::from(u16::from_le_bytes([raw_px[0], raw_px[1]]));
            }
            PixelFormat::GrayA16 => {
                orig[0] = u32::from(u16::from_le_bytes([raw_px[0], raw_px[1]]));
                orig[1] = u32::from(u16::from_le_bytes([raw_px[2], raw_px[3]]));
            }
            PixelFormat::Rgb16 => {
                orig[0] = u32::from(u16::from_le_bytes([raw_px[0], raw_px[1]]));
                orig[1] = u32::from(u16::from_le_bytes([raw_px[2], raw_px[3]]));
                orig[2] = u32::from(u16::from_le_bytes([raw_px[4], raw_px[5]]));
            }
            PixelFormat::Rgba16 => {
                orig[0] = u32::from(u16::from_le_bytes([raw_px[0], raw_px[1]]));
                orig[1] = u32::from(u16::from_le_bytes([raw_px[2], raw_px[3]]));
                orig[2] = u32::from(u16::from_le_bytes([raw_px[4], raw_px[5]]));
                orig[3] = u32::from(u16::from_le_bytes([raw_px[6], raw_px[7]]));
            }
            PixelFormat::Indexed8 => {
                let c = pal
                    .and_then(|p| p.get(usize::from(raw_px[0])))
                    .ok_or_else(|| {
                        EngineError::Internal("パレットにない番号の画素があります".into())
                    })?;
                orig[0] = u32::from(c[0]);
                orig[1] = u32::from(c[1]);
                orig[2] = u32::from(c[2]);
                orig[3] = u32::from(c[3]);
            }
        }

        let ba = if has_alpha { b_px[nc] } else { SCALE };
        let inv_ba = if ba == 0 {
            0.0
        } else if ba == SCALE {
            INV_SCALE_F64
        } else {
            1.0 / f64::from(ba)
        };

        for k in 0..nc {
            let c_out = if ba == 0 {
                // Bα = 0 なら b = v → diff = 0 で元のまま
                orig[k]
            } else {
                let v = f64::from(orig[k]) * inv_max;
                let b = f64::from(b_px[k].min(ba)) * inv_ba;
                let diff = v - b;
                if (diff * max_f64).abs() < thresh_m {
                    orig[k]
                } else {
                    lut::quantize(six, v + amount_factor * diff)
                }
            };
            if six {
                dst_px[k * 2..k * 2 + 2].copy_from_slice(&(c_out as u16).to_le_bytes());
            } else {
                dst_px[k] = c_out as u8;
            }
        }
        // アルファは元画素そのまま
        if has_alpha {
            if six {
                dst_px[nc * 2..nc * 2 + 2].copy_from_slice(&(orig[nc] as u16).to_le_bytes());
            } else {
                dst_px[nc] = orig[nc] as u8;
            }
        }
    }
    Ok(())
}

fn apply_unsharp_value(
    p: &UnsharpMaskParams,
    inputs: &[&Value],
    mon: &dyn Monitor,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    if p.identity() {
        return filter::apply_identity(inputs, mon, region);
    }
    let Some(plan) = BlurPlan::new(p.radius) else {
        return filter::apply_identity(inputs, mon, region);
    };
    let img = image_of(inputs[0], UnsharpMask::ID)?;
    let src = &img.px;
    let out_fmt = smooth_format(src.format());
    let six = is_16(out_fmt);
    let amount_factor = p.amount / 100.0;
    let thresh_m = f64::from(p.threshold.min(255)) * if six { 257.0 } else { 1.0 };

    let pick_pair = match region {
        None => None,
        Some((tiles, base)) => Some((
            pick_of(tiles, 0, src.width(), src.height()),
            base_image(base)?,
        )),
    };
    let pick_ref: Option<(&_, Option<&Raster>)> = pick_pair.as_ref().map(|(t, b)| (t, *b));
    let px = apply_blur(
        src,
        &plan,
        BlurSpace::Encoded,
        mon,
        pick_ref,
        |tx, ty, y, blurred, dst| {
            write_unsharp_row(
                src,
                out_fmt,
                tx,
                ty,
                y,
                amount_factor,
                thresh_m,
                blurred,
                dst,
            )
        },
    )?;
    Ok(filter::wrap_image(px, img.meta.clone()))
}

/// アンシャープマスク。
pub struct UnsharpMask;

impl Op for UnsharpMask {
    const ID: &'static str = "filter.unsharp_mask";
    const VERSION: u16 = 1;
    type Params = UnsharpMaskParams;

    fn signature() -> Signature {
        filter::signature(Numeric::Float)
    }

    fn numeric_for(p: &UnsharpMaskParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(
        p: &UnsharpMaskParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        filter::infer(p.identity(), false, inputs, &Self::signature())
    }

    fn apply(
        p: &UnsharpMaskParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        apply_unsharp_value(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn work_bytes(p: &UnsharpMaskParams, inputs: &[Shape], out: &Shape) -> Work {
        if p.identity() {
            Work::ZERO
        } else {
            blur_work_bytes(p.radius, inputs, out)
        }
    }

    fn examples() -> Vec<Example<UnsharpMaskParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "sharpen-rgba8-across-tiles",
                params: UnsharpMaskParams {
                    amount: 120.0,
                    radius: 1.5,
                    threshold: 0,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 211)],
            },
            Example {
                name: "threshold-rgb16-box",
                params: UnsharpMaskParams {
                    amount: 200.0,
                    radius: 3.0,
                    threshold: 12,
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 212)],
            },
            Example {
                name: "gray8-stays-gray",
                params: UnsharpMaskParams {
                    amount: 80.0,
                    radius: 1.0,
                    threshold: 2,
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 213)],
            },
            Example {
                name: "indexed-frames-to-rgba8",
                params: UnsharpMaskParams {
                    amount: 150.0,
                    radius: 1.2,
                    threshold: 0,
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 11,
                    h: 9,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 214,
                }],
            },
            Example {
                name: "identity-zero-amount",
                params: UnsharpMaskParams {
                    amount: 0.0,
                    radius: 2.0,
                    threshold: 0,
                },
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 215)],
            },
        ]
    }

    fn effect(p: &UnsharpMaskParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(p: &UnsharpMaskParams, _inputs: &[Shape]) -> Reach {
        if p.identity() {
            Reach::Same
        } else {
            blur_reach(p.radius)
        }
    }

    fn apply_region(
        p: &UnsharpMaskParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(apply_unsharp_value(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &UnsharpMaskParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &UnsharpMaskParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> UnsharpMaskParams {
        UnsharpMaskParams {
            amount: p.amount,
            radius: filter::scale_positive(p.radius, level),
            threshold: p.threshold,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::pixels::color_bytes;
    use crate::monitor::NoMonitor;
    use crate::value::{Image, ImageMeta};

    /// 一様な不透明画像は変わらない。また、アルファはどんな入力でも不変。
    #[test]
    fn uniform_unchanged_and_alpha_preserved() {
        let px_bytes = color_bytes(PixelFormat::Rgb16, [30, 120, 210, 255]).unwrap();
        let raster = Raster::filled(25, 21, PixelFormat::Rgb16, None, &px_bytes).unwrap();
        let v = Value::Image(std::sync::Arc::new(Image {
            px: raster,
            meta: ImageMeta::default(),
        }));
        let out = apply_unsharp_value(
            &UnsharpMaskParams {
                amount: 300.0,
                radius: 2.5,
                threshold: 0,
            },
            &[&v],
            &NoMonitor,
            None,
        )
        .unwrap();
        assert_eq!(out.digest().unwrap(), v.digest().unwrap());

        // アルファ保持の確認
        let noisy = InputGen::Noise {
            w: 23,
            h: 19,
            fmt: PixelFormat::Rgba8,
            seed: 42,
        }
        .generate()
        .unwrap();
        let out = apply_unsharp_value(
            &UnsharpMaskParams {
                amount: 250.0,
                radius: 1.5,
                threshold: 0,
            },
            &[&noisy],
            &NoMonitor,
            None,
        )
        .unwrap();
        let (Value::Image(src_img), Value::Image(dst_img)) = (&noisy, &out) else {
            panic!()
        };
        for y in 0..19 {
            for x in 0..23 {
                assert_eq!(
                    src_img.px.pixel(x, y).unwrap()[3],
                    dst_img.px.pixel(x, y).unwrap()[3]
                );
            }
        }
    }

    /// 高いしきい値（255）ではエッジ以外は一切変わらない。また、プレビューの粗いレベルの極小半径（< 0.1）でも安全に動く。
    #[test]
    fn high_threshold_and_tiny_preview_radius() {
        let noisy = InputGen::Noise {
            w: 17,
            h: 15,
            fmt: PixelFormat::Rgb8,
            seed: 7,
        }
        .generate()
        .unwrap();
        // threshold = 255 では |diff| < 255 が常に成り立ち、元と一致
        let out = apply_unsharp_value(
            &UnsharpMaskParams {
                amount: 500.0,
                radius: 3.0,
                threshold: 255,
            },
            &[&noisy],
            &NoMonitor,
            None,
        )
        .unwrap();
        assert_eq!(out.digest().unwrap(), noisy.digest().unwrap());

        // プレビューレベル 3 で radius = 0.1 / 8 = 0.0125 になっても推論・描画できる
        let tiny = UnsharpMaskParams {
            amount: 100.0,
            radius: 0.0125,
            threshold: 0,
        };
        let out_tiny = apply_unsharp_value(&tiny, &[&noisy], &NoMonitor, None).unwrap();
        assert_eq!(out_tiny.digest().unwrap(), noisy.digest().unwrap());
    }

    /// 大半径（縦帯経路 r > 64）での穴あき・L 文字の部分タイル範囲描画が、全体描画とビット一致する。
    #[test]
    fn large_radius_strip_region_matches_full_render() {
        use crate::render::region::Tiles;
        let (w, h) = (600u32, 780u32);
        let input = InputGen::Noise {
            w,
            h,
            fmt: PixelFormat::Rgb8,
            seed: 109,
        }
        .generate()
        .unwrap();
        let p = UnsharpMaskParams {
            amount: 160.0,
            radius: 40.0,
            threshold: 3,
        };
        let full = apply_unsharp_value(&p, &[&input], &NoMonitor, None).unwrap();
        let Value::Image(fimg) = &full else { panic!() };
        let mut pick = Tiles::none(w, h, TILE);
        for &(tx, ty) in &[(0u32, 0u32), (0, 2), (1, 1), (1, 2)] {
            pick.insert(tx, ty);
        }
        let region_map = std::collections::BTreeMap::from([(0, pick.clone())]);
        let part =
            apply_unsharp_value(&p, &[&input], &NoMonitor, Some((&region_map, None))).unwrap();
        let Value::Image(pimg) = &part else { panic!() };
        for ty in 0..fimg.px.tiles_y() {
            for tx in 0..fimg.px.tiles_x() {
                if pick.contains(tx, ty) {
                    assert_eq!(fimg.px.tile(tx, ty), pimg.px.tile(tx, ty));
                } else {
                    assert!(pimg.px.is_hole(tx, ty));
                }
            }
        }
    }
}
