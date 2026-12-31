//! `adjust.local_tone` v1：ガイドフィルタによる局所トーン（明瞭度・シャドウ・ハイライト・半径。M33a）。
//!
//! - 符号化 sRGB 輝度 `Y`（厳密整数 Rec. 709）へ自己ガイドフィルタ `base = GF(Y, Y, r, ε = 0.02)` を
//!   有界メモリの縦帯流し処理（[`guided_core::apply_self_guided`]）で適用し、`detail = Y - base` へ分解する。
//! - ベース層 `base` に端点固定・厳密単調な局所シャドウ／ハイライト曲線（`LOCAL_SH_GAIN = 0.90`）を掛け、
//!   ディテール層 `detail` に明瞭度ゲイン `(1 + clarity / 100)` を掛けて合成 `Y_new` を求める。
//! - 色相・彩度を保つ比率スケール（飽和クリップ時は輝度保存の彩度圧縮、暗部 `Y < 1e-3` は加算との滑らかな混合）で
//!   RGB を再構成する。グレーはグレーのまま、`Indexed8` は非恒等時のみ `Rgba8` に広げる。元のアルファは不変。
//! - `clarity == 0 && shadows == 0 && highlights == 0` は恒等（入力タイル共有・`Numeric::Exact`・`Reach::Same`）。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::imaging::lut;
use crate::imaging::pixels::{channel_max, is_16, is_gray};
use crate::imaging::resample::smooth_format;
use crate::math;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Numeric, Op, OpParams, ParamKind, ParamSchema,
    Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::filter::{
    self,
    guided_core::{
        INV_FP_ONE_F64, MAX_GUIDED_R, apply_self_guided, encoded_fp, eval_guided, luma_fp,
        self_guided_work_bytes,
    },
};
use crate::ops::util::image_of;
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, base_image, pick_of};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, TILE, Value};

/// 自己ガイドフィルタの平滑化正則化定数 ε（v1 に凍結）。
pub const GUIDED_EPS: f64 = 0.02;

/// ベース層シャドウ／ハイライト曲線の山の高さ（v1 に凍結。`< 1.0` なので `[0, 1]` で厳密単調増加）。
pub const LOCAL_SH_GAIN: f64 = 0.90;

/// 局所トーンの引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct LocalToneParams {
    /// 明瞭度（−100〜100、1 刻み、既定 0）。正で局所コントラスト強調、負で軟調化。
    pub clarity: f64,
    /// 局所シャドウ（−100〜100、1 刻み、既定 0）。正で暗部を持ち上げ、負で締める。
    pub shadows: f64,
    /// 局所ハイライト（−100〜100、1 刻み、既定 0）。負で明部を抑え、正で明るくする。
    pub highlights: f64,
    /// ガイドフィルタ半径（px。2〜64、1 刻み、既定 16）。
    pub radius: f64,
}

impl Default for LocalToneParams {
    fn default() -> Self {
        Self {
            clarity: 0.0,
            shadows: 0.0,
            highlights: 0.0,
            radius: 16.0,
        }
    }
}

impl LocalToneParams {
    /// 恒等（明瞭度・シャドウ・ハイライトすべて 0）か。
    pub fn identity(&self) -> bool {
        self.clarity == 0.0 && self.shadows == 0.0 && self.highlights == 0.0
    }
}

impl OpParams for LocalToneParams {
    fn schema() -> ParamSchema {
        let tone_param = |key| {
            spec(
                key,
                ParamKind::Float {
                    min: -100.0,
                    max: 100.0,
                    step: 1.0,
                },
                Unit::None,
                json!(0.0),
            )
        };
        ParamSchema {
            params: vec![
                tone_param("clarity"),
                tone_param("shadows"),
                tone_param("highlights"),
                spec(
                    "radius",
                    ParamKind::Float {
                        min: 2.0,
                        max: 64.0,
                        step: 1.0,
                    },
                    Unit::Px,
                    json!(16.0),
                ),
            ],
        }
    }
}

/// 半径（px）から整数箱半径 `r ∈ 1..=64` を求める（v1 に凍結）。
#[inline]
pub fn box_radius(radius: f64) -> u32 {
    if !radius.is_finite() || radius <= 1.0 {
        1
    } else {
        ((radius + 0.5).floor() as u32).clamp(1, MAX_GUIDED_R)
    }
}

/// ベース層輝度 `base ∈ [0, 1]` に局所シャドウ／ハイライト曲線を当てる（v1 に凍結）。
/// `shadows, highlights ∈ [-100, 100]` に対し、`f(0) = 0`, `f(1) = 1`, `f'(b) ≥ 0.10 > 0`（厳密単調増加）。
#[inline]
pub fn tone_base(base: f64, shadows: f64, highlights: f64) -> f64 {
    let b = lut::clamp01(base);
    let s = shadows / 100.0;
    let h = highlights / 100.0;
    let u = 1.0 - b;
    lut::clamp01(b + LOCAL_SH_GAIN * s * b * u * u + LOCAL_SH_GAIN * h * b * b * u)
}

/// 目標輝度 `y_new` へ色相と彩度を保って RGB を再構成する（v1 に凍結）。
#[inline]
pub fn reconstruct_rgb(rgb: [f64; 3], y: f64, y_new: f64) -> [f64; 3] {
    if rgb[0] == rgb[1] && rgb[1] == rgb[2] {
        return [y_new, y_new, y_new];
    }
    let delta = y_new - y;
    let add = [
        lut::clamp01(rgb[0] + delta),
        lut::clamp01(rgb[1] + delta),
        lut::clamp01(rgb[2] + delta),
    ];
    if y <= 0.0 {
        return add;
    }
    let ratio = y_new / y;
    let mut sc = [rgb[0] * ratio, rgb[1] * ratio, rgb[2] * ratio];
    let max_c = math::max(sc[0], math::max(sc[1], sc[2]));
    if max_c > 1.0 {
        let denom = max_c - y_new;
        let t = if denom > 0.0 {
            lut::clamp01((1.0 - y_new) / denom)
        } else {
            0.0
        };
        sc = [
            lut::clamp01(y_new + (sc[0] - y_new) * t),
            lut::clamp01(y_new + (sc[1] - y_new) * t),
            lut::clamp01(y_new + (sc[2] - y_new) * t),
        ];
    }
    if y >= 1e-3 {
        sc
    } else {
        let w = y * 1000.0;
        [
            lut::clamp01(add[0] + (sc[0] - add[0]) * w),
            lut::clamp01(add[1] + (sc[1] - add[1]) * w),
            lut::clamp01(add[2] + (sc[2] - add[2]) * w),
        ]
    }
}

/// 1 タイル行分の出力画素を書き出す。
#[allow(clippy::too_many_arguments)]
fn write_local_tone_row(
    src: &Raster,
    out_fmt: PixelFormat,
    p: &LocalToneParams,
    tx: u32,
    ty: u32,
    y_global: u32,
    sa: &[i64],
    sb: &[i64],
    area: u64,
    dst: &mut [u8],
) -> Result<(), EngineError> {
    let in_fmt = src.format();
    let six = is_16(out_fmt);
    let max_f64 = f64::from(channel_max(out_fmt));
    let inv_max = 1.0 / max_f64;
    let has_alpha = out_fmt.has_alpha();
    let gray = is_gray(out_fmt);
    let in_bpp = in_fmt.bytes_per_pixel();
    let out_bpp = out_fmt.bytes_per_pixel();
    let pal = src.palette().map(|pal| pal.colors.as_slice());
    let fp_lut = encoded_fp(six);
    let clarity_gain = 1.0 + p.clarity / 100.0;

    let tr = src.tile_rect(tx, ty);
    let local_y = (y_global - ty * TILE) as usize;
    let in_tile = src.tile(tx, ty);
    let in_row_start = local_y * tr.w as usize * in_bpp;
    let in_row = &in_tile[in_row_start..in_row_start + tr.w as usize * in_bpp];

    for (((raw_px, &sa_v), &sb_v), dst_px) in in_row
        .chunks_exact(in_bpp)
        .zip(sa.iter())
        .zip(sb.iter())
        .zip(dst.chunks_exact_mut(out_bpp))
    {
        if gray {
            let (g_u32, a_u32) = match in_fmt {
                PixelFormat::Gray8 => (u32::from(raw_px[0]), 0u32),
                PixelFormat::GrayA8 => (u32::from(raw_px[0]), u32::from(raw_px[1])),
                PixelFormat::Gray16 => (u32::from(u16::from_le_bytes([raw_px[0], raw_px[1]])), 0),
                PixelFormat::GrayA16 => (
                    u32::from(u16::from_le_bytes([raw_px[0], raw_px[1]])),
                    u32::from(u16::from_le_bytes([raw_px[2], raw_px[3]])),
                ),
                _ => unreachable!(),
            };
            let y_fp = fp_lut[g_u32 as usize];
            let base_fp = eval_guided(sa_v, sb_v, y_fp, area);
            let y_f = f64::from(y_fp) * INV_FP_ONE_F64;
            let base_f = f64::from(base_fp) * INV_FP_ONE_F64;
            let base_t = tone_base(base_f, p.shadows, p.highlights);
            let y_new = lut::clamp01(base_t + (y_f - base_f) * clarity_gain);
            let q = lut::quantize(six, y_new);
            if six {
                dst_px[0..2].copy_from_slice(&(q as u16).to_le_bytes());
                if has_alpha {
                    dst_px[2..4].copy_from_slice(&(a_u32 as u16).to_le_bytes());
                }
            } else {
                dst_px[0] = q as u8;
                if has_alpha {
                    dst_px[1] = a_u32 as u8;
                }
            }
        } else {
            let (r_u32, g_u32, b_u32, a_u32) = match in_fmt {
                PixelFormat::Rgb8 => (
                    u32::from(raw_px[0]),
                    u32::from(raw_px[1]),
                    u32::from(raw_px[2]),
                    0u32,
                ),
                PixelFormat::Rgba8 => (
                    u32::from(raw_px[0]),
                    u32::from(raw_px[1]),
                    u32::from(raw_px[2]),
                    u32::from(raw_px[3]),
                ),
                PixelFormat::Rgb16 => (
                    u32::from(u16::from_le_bytes([raw_px[0], raw_px[1]])),
                    u32::from(u16::from_le_bytes([raw_px[2], raw_px[3]])),
                    u32::from(u16::from_le_bytes([raw_px[4], raw_px[5]])),
                    0,
                ),
                PixelFormat::Rgba16 => (
                    u32::from(u16::from_le_bytes([raw_px[0], raw_px[1]])),
                    u32::from(u16::from_le_bytes([raw_px[2], raw_px[3]])),
                    u32::from(u16::from_le_bytes([raw_px[4], raw_px[5]])),
                    u32::from(u16::from_le_bytes([raw_px[6], raw_px[7]])),
                ),
                PixelFormat::Indexed8 => {
                    let c = pal
                        .and_then(|colors| colors.get(usize::from(raw_px[0])))
                        .ok_or_else(|| {
                            EngineError::Internal("パレットにない番号の画素があります".into())
                        })?;
                    (
                        u32::from(c[0]),
                        u32::from(c[1]),
                        u32::from(c[2]),
                        u32::from(c[3]),
                    )
                }
                _ => unreachable!(),
            };
            let y_fp = luma_fp(
                fp_lut[r_u32 as usize],
                fp_lut[g_u32 as usize],
                fp_lut[b_u32 as usize],
            );
            let base_fp = eval_guided(sa_v, sb_v, y_fp, area);
            let y_f = f64::from(y_fp) * INV_FP_ONE_F64;
            let base_f = f64::from(base_fp) * INV_FP_ONE_F64;
            let base_t = tone_base(base_f, p.shadows, p.highlights);
            let y_new = lut::clamp01(base_t + (y_f - base_f) * clarity_gain);
            let rgb_in = [
                f64::from(r_u32) * inv_max,
                f64::from(g_u32) * inv_max,
                f64::from(b_u32) * inv_max,
            ];
            let rgb_out = reconstruct_rgb(rgb_in, y_f, y_new);
            let ro = lut::quantize(six, rgb_out[0]);
            let go = lut::quantize(six, rgb_out[1]);
            let bo = lut::quantize(six, rgb_out[2]);
            if six {
                dst_px[0..2].copy_from_slice(&(ro as u16).to_le_bytes());
                dst_px[2..4].copy_from_slice(&(go as u16).to_le_bytes());
                dst_px[4..6].copy_from_slice(&(bo as u16).to_le_bytes());
                if has_alpha {
                    dst_px[6..8].copy_from_slice(&(a_u32 as u16).to_le_bytes());
                }
            } else {
                dst_px[0] = ro as u8;
                dst_px[1] = go as u8;
                dst_px[2] = bo as u8;
                if has_alpha {
                    dst_px[3] = a_u32 as u8;
                }
            }
        }
    }
    Ok(())
}

fn apply_local_tone_value(
    p: &LocalToneParams,
    inputs: &[&Value],
    mon: &dyn Monitor,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    if p.identity() {
        return filter::apply_identity(inputs, mon, region);
    }
    let img = image_of(inputs[0], LocalTone::ID)?;
    let src = &img.px;
    let out_fmt = smooth_format(src.format());
    let r = box_radius(p.radius);

    let pick_pair = match region {
        None => None,
        Some((tiles, base)) => Some((
            pick_of(tiles, 0, src.width(), src.height()),
            base_image(base)?,
        )),
    };
    let pick_ref: Option<(&_, Option<&Raster>)> = pick_pair.as_ref().map(|(t, b)| (t, *b));
    let px = apply_self_guided(
        src,
        r,
        GUIDED_EPS,
        mon,
        pick_ref,
        |tx, ty, y, sa, sb, area, dst| {
            write_local_tone_row(src, out_fmt, p, tx, ty, y, sa, sb, area, dst)
        },
    )?;
    Ok(filter::wrap_image(px, img.meta.clone()))
}

/// 局所トーン。
pub struct LocalTone;

impl Op for LocalTone {
    const ID: &'static str = "adjust.local_tone";
    const VERSION: u16 = 1;
    type Params = LocalToneParams;

    fn signature() -> Signature {
        filter::signature(Numeric::Float)
    }

    fn numeric_for(p: &LocalToneParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &LocalToneParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        for (key, val) in [
            ("clarity", p.clarity),
            ("shadows", p.shadows),
            ("highlights", p.highlights),
        ] {
            if !val.is_finite() || !(-100.0..=100.0).contains(&val) {
                return Err(Issues::one(
                    Issue::error(
                        IssueCode::OutOfRange,
                        format!("{key} は -100〜100 の範囲で指定してください"),
                    )
                    .param(key),
                ));
            }
        }
        // プレビュー縮小段（level 1..=3）では半径を 1.0 まで縮めるため、`> 0.0 && <= 64.0` を受理する
        if !p.radius.is_finite() || p.radius <= 0.0 || p.radius > 64.0 {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::OutOfRange,
                    "radius は正の有限値（64 以下）で指定してください",
                )
                .param("radius"),
            ));
        }
        filter::infer(p.identity(), false, inputs, &Self::signature())
    }

    fn apply(
        p: &LocalToneParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        apply_local_tone_value(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn work_bytes(p: &LocalToneParams, inputs: &[Shape], out: &Shape) -> Work {
        if p.identity() {
            Work::ZERO
        } else {
            self_guided_work_bytes(box_radius(p.radius), inputs, out)
        }
    }

    fn examples() -> Vec<Example<LocalToneParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "clarity-shadows-highlights-rgba8-across-tiles",
                params: LocalToneParams {
                    clarity: 45.0,
                    shadows: 50.0,
                    highlights: -40.0,
                    radius: 16.0,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 331)],
            },
            Example {
                name: "soften-rgb16",
                params: LocalToneParams {
                    clarity: -60.0,
                    shadows: -25.0,
                    highlights: 30.0,
                    radius: 8.0,
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 332)],
            },
            Example {
                name: "gray8-stays-gray",
                params: LocalToneParams {
                    clarity: 60.0,
                    shadows: 40.0,
                    highlights: -30.0,
                    radius: 12.0,
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 333)],
            },
            Example {
                name: "indexed-frames-to-rgba8",
                params: LocalToneParams {
                    clarity: 50.0,
                    shadows: 35.0,
                    highlights: -20.0,
                    radius: 6.0,
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 11,
                    h: 9,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 334,
                }],
            },
            Example {
                name: "identity-graya16",
                params: LocalToneParams::default(),
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 335)],
            },
        ]
    }

    fn effect(p: &LocalToneParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(p: &LocalToneParams, _inputs: &[Shape]) -> Reach {
        if p.identity() {
            Reach::Same
        } else {
            let r = box_radius(p.radius);
            Reach::Neighborhood {
                rx: 2 * r,
                ry: 2 * r,
            }
        }
    }

    fn apply_region(
        p: &LocalToneParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(apply_local_tone_value(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &LocalToneParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &LocalToneParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> LocalToneParams {
        LocalToneParams {
            clarity: p.clarity,
            shadows: p.shadows,
            highlights: p.highlights,
            radius: filter::scale_positive(p.radius, level),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::imaging::pixels::color_bytes;
    use crate::monitor::NoMonitor;
    use crate::render::region::Tiles;
    use crate::value::{Image, ImageMeta};

    /// ベース曲線は恒等で一致、端点 0/1 を固定、全引数範囲で厳密単調増加。
    #[test]
    fn tone_base_is_monotone_and_anchors_endpoints() {
        for i in 0..=1000 {
            let b = f64::from(i) / 1000.0;
            assert_eq!(tone_base(b, 0.0, 0.0), b);
        }
        for s in [-100.0, -50.0, 0.0, 50.0, 100.0] {
            for h in [-100.0, -50.0, 0.0, 50.0, 100.0] {
                assert_eq!(tone_base(0.0, s, h), 0.0);
                assert_eq!(tone_base(1.0, s, h), 1.0);
                let mut prev = 0.0;
                for i in 1..=1000 {
                    let b = f64::from(i) / 1000.0;
                    let y = tone_base(b, s, h);
                    assert!(y > prev, "s={s} h={h} b={b} y={y} prev={prev}");
                    assert!((0.0..=1.0).contains(&y));
                    prev = y;
                }
            }
        }
        // 正のシャドウは暗部を持ち上げ、負のハイライトは明部を抑える
        assert!(tone_base(0.2, 60.0, 0.0) > 0.2);
        assert!(tone_base(0.2, -60.0, 0.0) < 0.2);
        assert!(tone_base(0.8, 0.0, -60.0) < 0.8);
        assert!(tone_base(0.8, 0.0, 60.0) > 0.8);
    }

    /// 明瞭度のみの適用では一様画像が不変で、アルファは常に不変。
    #[test]
    fn clarity_only_preserves_uniform_and_alpha_always_untouched() {
        let px_bytes = color_bytes(PixelFormat::Rgb16, [40, 130, 200, 255]).unwrap();
        let raster = Raster::filled(25, 21, PixelFormat::Rgb16, None, &px_bytes).unwrap();
        let v = Value::Image(Arc::new(Image {
            px: raster,
            meta: ImageMeta::default(),
        }));
        let out = apply_local_tone_value(
            &LocalToneParams {
                clarity: 100.0,
                shadows: 0.0,
                highlights: 0.0,
                radius: 8.0,
            },
            &[&v],
            &NoMonitor,
            None,
        )
        .unwrap();
        assert_eq!(out.digest().unwrap(), v.digest().unwrap());

        // アルファ保持
        let noisy = InputGen::Noise {
            w: 29,
            h: 23,
            fmt: PixelFormat::Rgba8,
            seed: 42,
        }
        .generate()
        .unwrap();
        let out = apply_local_tone_value(
            &LocalToneParams {
                clarity: 80.0,
                shadows: 60.0,
                highlights: -50.0,
                radius: 6.0,
            },
            &[&noisy],
            &NoMonitor,
            None,
        )
        .unwrap();
        let (Value::Image(src_img), Value::Image(dst_img)) = (&noisy, &out) else {
            panic!()
        };
        for y in 0..23 {
            for x in 0..29 {
                assert_eq!(
                    src_img.px.pixel(x, y).unwrap()[3],
                    dst_img.px.pixel(x, y).unwrap()[3]
                );
            }
        }
    }

    /// 大半径（縦帯経路 support = 2*r > 64）での部分タイル範囲描画が全体描画とビット一致する。
    #[test]
    fn large_radius_strip_region_matches_full_render() {
        let (w, h) = (600u32, 560u32);
        let input = InputGen::Noise {
            w,
            h,
            fmt: PixelFormat::Rgba8,
            seed: 339,
        }
        .generate()
        .unwrap();
        let p = LocalToneParams {
            clarity: 55.0,
            shadows: 40.0,
            highlights: -35.0,
            radius: 40.0, // support = 80 > 64 -> 縦帯経路
        };
        let full = apply_local_tone_value(&p, &[&input], &NoMonitor, None).unwrap();
        let Value::Image(fimg) = &full else { panic!() };
        let mut pick = Tiles::none(w, h, TILE);
        for &(tx, ty) in &[(0u32, 0u32), (1, 1), (2, 0), (0, 2)] {
            pick.insert(tx, ty);
        }
        let region_map = std::collections::BTreeMap::from([(0, pick.clone())]);
        let part =
            apply_local_tone_value(&p, &[&input], &NoMonitor, Some((&region_map, None))).unwrap();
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

    /// プレビュー縮小段 3 で下限 radius = 2.0 が 0.25 へ縮んでも推論が通り、`box_radius` が 1 以上を保つ。
    #[test]
    fn preview_params_scales_min_radius_and_preserves_identity() {
        let limits = crate::limits::Limits::default();
        let cx = InferCx { limits: &limits };
        let full = [Shape::Image {
            w: crate::shape::Dim::Exact(64),
            h: crate::shape::Dim::Exact(64),
            fmt: PixelFormat::Rgb8,
        }];
        let lvl = [Shape::Image {
            w: crate::shape::Dim::Exact(8),
            h: crate::shape::Dim::Exact(8),
            fmt: PixelFormat::Rgb8,
        }];
        let p = LocalToneParams {
            clarity: 40.0,
            shadows: 20.0,
            highlights: -10.0,
            radius: 2.0,
        };
        let scaled = LocalTone::preview_params(&p, 3, &lvl, &full);
        assert_eq!(scaled.radius, 0.25);
        assert_eq!(box_radius(scaled.radius), 1);
        assert!(!scaled.identity());
        assert!(LocalTone::infer(&scaled, &lvl, &cx).is_ok());

        let id = LocalToneParams::default();
        assert!(LocalTone::preview_params(&id, 3, &lvl, &full).identity());
    }
}
