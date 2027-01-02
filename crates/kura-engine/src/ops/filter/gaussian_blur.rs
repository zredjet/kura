//! `filter.gaussian_blur` v1：ガウスぼかし（docs/editing.md §19.4）。
//!
//! 線形光の乗算済みを固定小数（`2^24` 倍・`u32`）にして分離畳み込みを行い（`σ ≥ 2` は W3C `feGaussianBlur` の
//! 3 回ボックスぼかし、`0 < σ < 2` は本物のガウスカーネル）、アルファで割って `imaging::linear::encode` で戻す。
//! 半径 0 は入力をそのまま返す。グレーはグレーのまま、`Indexed8` は `Rgba8` になる。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::linear;
use crate::imaging::pixels::{channel_max, is_16, is_gray};
use crate::imaging::resample::smooth_format;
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
use crate::ops::util::{image_of, warn_assumed_linear};
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, base_image, pick_of};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GaussianBlurParams {
    /// ぼかしの半径 σ（px。0〜250、0.1 刻み。既定 2.0）。
    pub radius: f64,
}

impl Default for GaussianBlurParams {
    fn default() -> Self {
        Self { radius: 2.0 }
    }
}

impl GaussianBlurParams {
    fn identity(&self) -> bool {
        self.radius <= 0.0
    }
}

impl OpParams for GaussianBlurParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "radius",
                ParamKind::Float {
                    min: 0.0,
                    max: 250.0,
                    step: 0.1,
                },
                Unit::Px,
                json!(2.0),
            )],
        }
    }
}

/// ぼかし済みの 1 行（固定小数線形光乗算済み）を、出力形式の 1 行バイト列へ符号化して書く。
fn write_blurred_row(
    out_fmt: PixelFormat,
    tables: &linear::Tables,
    blurred: &[u32],
    dst: &mut [u8],
) -> Result<(), EngineError> {
    let six = is_16(out_fmt);
    let max_u64 = u64::from(channel_max(out_fmt));
    let has_alpha = out_fmt.has_alpha();
    let nc = if is_gray(out_fmt) { 1usize } else { 3 };
    let ch = if has_alpha { nc + 1 } else { nc };
    let bpp = out_fmt.bytes_per_pixel();

    for (src_px, dst_px) in blurred.chunks_exact(ch).zip(dst.chunks_exact_mut(bpp)) {
        if has_alpha {
            let pa = src_px[nc];
            if pa == 0 {
                dst_px.fill(0);
                continue;
            }
            let inv_pa = if pa == SCALE {
                INV_SCALE_F64
            } else {
                1.0 / f64::from(pa)
            };
            let a_out = ((u64::from(pa) * max_u64 + (1 << 23)) >> 24) as u32;
            if six {
                for k in 0..nc {
                    let l = (f64::from(src_px[k].min(pa)) * inv_pa) as f32;
                    let c = tables.encode(l) as u16;
                    dst_px[k * 2..k * 2 + 2].copy_from_slice(&c.to_le_bytes());
                }
                dst_px[nc * 2..nc * 2 + 2].copy_from_slice(&(a_out as u16).to_le_bytes());
            } else {
                for k in 0..nc {
                    let l = (f64::from(src_px[k].min(pa)) * inv_pa) as f32;
                    dst_px[k] = tables.encode(l) as u8;
                }
                dst_px[nc] = a_out as u8;
            }
        } else if six {
            for k in 0..nc {
                let l = (f64::from(src_px[k].min(SCALE)) * INV_SCALE_F64) as f32;
                let c = tables.encode(l) as u16;
                dst_px[k * 2..k * 2 + 2].copy_from_slice(&c.to_le_bytes());
            }
        } else {
            for k in 0..nc {
                let l = (f64::from(src_px[k].min(SCALE)) * INV_SCALE_F64) as f32;
                dst_px[k] = tables.encode(l) as u8;
            }
        }
    }
    Ok(())
}

fn apply_blur_value(
    p: &GaussianBlurParams,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    let Some(plan) = BlurPlan::new(p.radius) else {
        return filter::apply_identity(inputs, cx.mon, region);
    };
    let img = image_of(inputs[0], GaussianBlur::ID)?;
    warn_assumed_linear(cx, &img.meta, None);
    let src = &img.px;
    let out_fmt = smooth_format(src.format());
    let tables = linear::tables(is_16(out_fmt));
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
        BlurSpace::Linear,
        cx.mon,
        pick_ref,
        |_tx, _ty, _y, blurred, dst| write_blurred_row(out_fmt, tables, blurred, dst),
    )?;
    Ok(filter::wrap_image(px, img.meta.clone()))
}

/// ガウスぼかし。
pub struct GaussianBlur;

impl Op for GaussianBlur {
    const ID: &'static str = "filter.gaussian_blur";
    const VERSION: u16 = 1;
    type Params = GaussianBlurParams;

    fn signature() -> Signature {
        filter::signature(Numeric::Float)
    }

    fn numeric_for(p: &GaussianBlurParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(
        p: &GaussianBlurParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        filter::infer(p.identity(), false, inputs, &Self::signature())
    }

    fn apply(
        p: &GaussianBlurParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        apply_blur_value(p, inputs, cx, None).map(Applied::value)
    }

    fn work_bytes(p: &GaussianBlurParams, inputs: &[Shape], out: &Shape) -> Work {
        blur_work_bytes(p.radius, inputs, out)
    }

    fn examples() -> Vec<Example<GaussianBlurParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "box-rgba8-across-tiles",
                params: GaussianBlurParams { radius: 3.5 },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 201)],
            },
            Example {
                name: "gaussian-rgb16",
                params: GaussianBlurParams { radius: 1.2 },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 202)],
            },
            Example {
                name: "gray8-boundary-sigma2",
                params: GaussianBlurParams { radius: 2.0 },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 203)],
            },
            Example {
                name: "indexed-frames-to-rgba8",
                params: GaussianBlurParams { radius: 1.5 },
                inputs: vec![InputGen::NoiseFrames {
                    w: 11,
                    h: 9,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 204,
                }],
            },
            Example {
                name: "identity-grayA16",
                params: GaussianBlurParams { radius: 0.0 },
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 205)],
            },
        ]
    }

    fn effect(p: &GaussianBlurParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(p: &GaussianBlurParams, _inputs: &[Shape]) -> Reach {
        blur_reach(p.radius)
    }

    fn apply_region(
        p: &GaussianBlurParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(apply_blur_value(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &GaussianBlurParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &GaussianBlurParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> GaussianBlurParams {
        GaussianBlurParams {
            radius: filter::scale_positive(p.radius, level),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::pixels::color_bytes;
    use crate::monitor::NoMonitor;
    use crate::render::region::Tiles;
    use crate::test_helpers::render_single;
    use crate::value::{Image, ImageMeta, TILE};

    fn blur_test(
        p: &GaussianBlurParams,
        inputs: &[&Value],
        region: Option<(&FrameTiles, Option<&Value>)>,
    ) -> Value {
        let limits = crate::limits::Limits::default();
        let mut cx = ApplyCx::new(&NoMonitor, &limits, 0, crate::doc::RULES);
        apply_blur_value(p, inputs, &mut cx, region).unwrap()
    }

    /// 一様な不透明画像は、ガウスカーネル（σ<2）でも 3 回ボックスぼかし（σ≥2・大半径含む）でも変わらない。
    #[test]
    fn uniform_opaque_image_is_unchanged() {
        let cases: &[(PixelFormat, [u8; 4])] = &[
            (PixelFormat::Gray8, [123, 123, 123, 255]),
            (PixelFormat::GrayA8, [77, 77, 77, 255]),
            (PixelFormat::Rgb8, [42, 180, 211, 255]),
            (PixelFormat::Rgba8, [17, 99, 240, 255]),
            (PixelFormat::Gray16, [200, 200, 200, 255]),
            (PixelFormat::GrayA16, [55, 55, 55, 255]),
            (PixelFormat::Rgb16, [12, 128, 250, 255]),
            (PixelFormat::Rgba16, [254, 1, 130, 255]),
        ];
        for &(fmt, color) in cases {
            let px_bytes = color_bytes(fmt, color).unwrap();
            let raster = Raster::filled(31, 27, fmt, None, &px_bytes).unwrap();
            let v = Value::Image(std::sync::Arc::new(Image {
                px: raster,
                meta: ImageMeta::default(),
            }));
            for &radius in &[0.3, 1.5, 2.0, 5.0, 40.0] {
                let out = blur_test(&GaussianBlurParams { radius }, &[&v], None);
                assert_eq!(
                    out.digest().unwrap(),
                    v.digest().unwrap(),
                    "{fmt:?} radius={radius}"
                );
            }
        }
    }

    /// 偶数の d でも左右対称・上下対称を保つ（端の延長で半画素寄せが打ち消す）。
    #[test]
    fn even_box_blur_preserves_mirror_symmetry_at_edges() {
        // [0, 255] の 2×1 画像を σ=2.0 (d=4) でぼかすと、左右が鏡対称になる（値も本物のガウスに近い）
        let mut r = Raster::filled(2, 1, PixelFormat::Gray8, None, &[0]).unwrap();
        r.update_tiles(
            &NoMonitor,
            |_| true,
            |_, buf| {
                buf[0] = 0;
                buf[1] = 255;
                Ok(())
            },
        )
        .unwrap();
        let v = Value::Image(std::sync::Arc::new(Image {
            px: r,
            meta: ImageMeta::default(),
        }));
        let out = blur_test(&GaussianBlurParams { radius: 2.0 }, &[&v], None);
        let Value::Image(img) = out else { panic!() };
        let left = img.px.pixel(0, 0).unwrap()[0];
        let right = img.px.pixel(1, 0).unwrap()[0];
        // 線形光で 0 と 1 の対称位置（約 0.41 と 0.59）→ 符号化値でも厳密に left < right かつ
        // 左右反転した入力のぼかしと一致する
        assert!(
            left > 0 && left < right && right < 255,
            "left={left} right={right}"
        );

        let mut r_rev = Raster::filled(2, 1, PixelFormat::Gray8, None, &[0]).unwrap();
        r_rev
            .update_tiles(
                &NoMonitor,
                |_| true,
                |_, buf| {
                    buf[0] = 255;
                    buf[1] = 0;
                    Ok(())
                },
            )
            .unwrap();
        let v_rev = Value::Image(std::sync::Arc::new(Image {
            px: r_rev,
            meta: ImageMeta::default(),
        }));
        let out_rev = blur_test(&GaussianBlurParams { radius: 2.0 }, &[&v_rev], None);
        let Value::Image(img_rev) = out_rev else {
            panic!()
        };
        assert_eq!(img_rev.px.pixel(0, 0).unwrap()[0], right);
        assert_eq!(img_rev.px.pixel(1, 0).unwrap()[0], left);
    }

    /// 大半径（縦帯経路 r > 64）での部分タイル範囲描画（単一・穴あき縦列・L 文字・複数列）が、全体描画とビット単位で一致する。
    #[test]
    fn large_radius_strip_region_matches_full_render() {
        let (w, h) = (600u32, 780u32); // 3×4 タイル
        let input = InputGen::Noise {
            w,
            h,
            fmt: PixelFormat::Rgba8,
            seed: 99,
        }
        .generate()
        .unwrap();
        let p = GaussianBlurParams { radius: 40.0 }; // d=75, support=111 > 64
        let full = blur_test(&p, &[&input], None);
        let Value::Image(fimg) = &full else { panic!() };

        let patterns: &[&[(u32, u32)]] = &[
            &[(1, 1)],
            // 縦に穴の空いたタイル集合（(0,1) が抜け）
            &[(0, 0), (0, 2)],
            // L 字型（連続行＋片列欠け）
            &[(0, 0), (0, 1), (1, 1), (0, 2)],
            // 複数列の飛び集合
            &[(0, 0), (1, 0), (1, 2), (2, 1), (2, 3)],
        ];
        for &coords in patterns {
            let mut pick = Tiles::none(w, h, TILE);
            for &(tx, ty) in coords {
                pick.insert(tx, ty);
            }
            let region_map = std::collections::BTreeMap::from([(0, pick.clone())]);
            let part = blur_test(&p, &[&input], Some((&region_map, None)));
            let Value::Image(pimg) = &part else { panic!() };
            for ty in 0..fimg.px.tiles_y() {
                for tx in 0..fimg.px.tiles_x() {
                    if pick.contains(tx, ty) {
                        assert!(!pimg.px.is_hole(tx, ty));
                        assert_eq!(
                            fimg.px.tile(tx, ty),
                            pimg.px.tile(tx, ty),
                            "pattern={coords:?} tile=({tx},{ty})"
                        );
                    } else {
                        assert!(pimg.px.is_hole(tx, ty));
                    }
                }
            }
        }
    }

    /// 透明画素（α=0）の色は乗算済みで 0 になり、周囲へ色が滲まない。
    #[test]
    fn transparent_pixel_color_does_not_bleed() {
        let out = render_single(
            GaussianBlur::ID,
            1,
            json!({ "radius": 2.0 }),
            &[InputGen::Noise {
                w: 8,
                h: 8,
                fmt: PixelFormat::Rgba8,
                seed: 5,
            }],
        )
        .unwrap();
        assert!(out.is_complete());
        // 左半分：不透明赤 (255,0,0,255)、右半分：透明緑 (0,255,0,0) → ぼかしても緑は 0 のまま
        let mut r = Raster::filled(8, 4, PixelFormat::Rgba8, None, &[0, 0, 0, 0]).unwrap();
        r.update_tiles(
            &NoMonitor,
            |_| true,
            |rect, buf| {
                for y in 0..rect.h as usize {
                    for x in 0..rect.w as usize {
                        let off = (y * rect.w as usize + x) * 4;
                        if x < 4 {
                            buf[off..off + 4].copy_from_slice(&[255, 0, 0, 255]);
                        } else {
                            buf[off..off + 4].copy_from_slice(&[0, 255, 0, 0]);
                        }
                    }
                }
                Ok(())
            },
        )
        .unwrap();
        let v = Value::Image(std::sync::Arc::new(Image {
            px: r,
            meta: ImageMeta::default(),
        }));
        let out = blur_test(&GaussianBlurParams { radius: 1.5 }, &[&v], None);
        let Value::Image(img) = out else { panic!() };
        for y in 0..4 {
            for x in 0..8 {
                let px = img.px.pixel(x, y).unwrap();
                assert_eq!(px[1], 0, "透明緑が ({x},{y}) へ滲みました: {px:?}");
            }
        }
    }
}
