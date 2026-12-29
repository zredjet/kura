//! `filter.vignette` v1：ビネット（docs/editing.md §19.4）。
//!
//! 中心からの正規化座標で楕円・円・角丸の距離 `d` を求め、`smoothstep` の強さ `e` を線形光で掛ける
//! （`a < 0` は `L·(1 + a·e)`、`a > 0` は `L + (1 − L)·a·e`）。戻りは `imaging::linear::encode`。
//! 色チャンネルだけを変え、アルファは変えない。`amount = 0` は入力をそのまま返す。
//! グレーはグレーのまま、`Indexed8` は `Rgba8` になる。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::linear;
use crate::imaging::lut;
use crate::imaging::pixels::{is_16, is_gray};
use crate::imaging::resample::smooth_format;
use crate::math;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Numeric, Op, OpParams, ParamKind, ParamSchema,
    Signature, Unit, spec,
};
use crate::ops::filter;
use crate::ops::util::{image_of, warn_assumed_linear};
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, Tiles, base_image, pick_of};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, TILE, Value};

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VignetteParams {
    /// 強さ（−100〜100。負で暗く、正で明るく。既定 −50）。
    pub amount: f64,
    /// 中間点（0〜100。既定 50）。
    pub midpoint: f64,
    /// 丸さ（−100〜100。正で円、負で角を残す。既定 0）。
    pub roundness: f64,
    /// ぼかし幅（0〜100。既定 50）。
    pub feather: f64,
}

impl Default for VignetteParams {
    fn default() -> Self {
        Self {
            amount: -50.0,
            midpoint: 50.0,
            roundness: 0.0,
            feather: 50.0,
        }
    }
}

impl VignetteParams {
    fn identity(&self) -> bool {
        self.amount == 0.0
    }
}

impl OpParams for VignetteParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "amount",
                    ParamKind::Float {
                        min: -100.0,
                        max: 100.0,
                        step: 1.0,
                    },
                    Unit::None,
                    json!(-50.0),
                ),
                spec(
                    "midpoint",
                    ParamKind::Float {
                        min: 0.0,
                        max: 100.0,
                        step: 1.0,
                    },
                    Unit::None,
                    json!(50.0),
                ),
                spec(
                    "roundness",
                    ParamKind::Float {
                        min: -100.0,
                        max: 100.0,
                        step: 1.0,
                    },
                    Unit::None,
                    json!(0.0),
                ),
                spec(
                    "feather",
                    ParamKind::Float {
                        min: 0.0,
                        max: 100.0,
                        step: 1.0,
                    },
                    Unit::None,
                    json!(50.0),
                ),
            ],
        }
    }
}

/// 事前計算済みの座標表と境界しきい値。
struct VignettePlan {
    ux: Vec<f64>,
    wy: Vec<f64>,
    a: f64,
    p: f64,
    inv_p: f64,
    e0: f64,
    span: f64,
    /// `s ≤ s_lo` なら `d < e0` が保証されて `e = 0`（`pow`/`sqrt` を省ける）。
    s_lo: f64,
    /// `s ≥ s_hi` なら `d > e1` が保証されて `e = 1`（`pow`/`sqrt` を省ける）。
    s_hi: f64,
}

impl VignettePlan {
    fn new(p: &VignetteParams, w: u32, h: u32) -> Result<Self, EngineError> {
        let wf = f64::from(w);
        let hf = f64::from(h);
        let half_w = wf * 0.5;
        let half_h = hf * 0.5;
        let a = p.amount / 100.0;
        let mp = p.midpoint / 100.0;
        let r = p.roundness / 100.0;
        let ft = p.feather / 100.0;

        let (sx, sy, exp_p) = if r > 0.0 {
            let m = math::min(wf, hf);
            (1.0 + (wf / m - 1.0) * r, 1.0 + (hf / m - 1.0) * r, 2.0)
        } else if r < 0.0 {
            (1.0, 1.0, 2.0 + 6.0 * (-r))
        } else {
            (1.0, 1.0, 2.0)
        };

        let mut ux = Vec::new();
        ux.try_reserve_exact(w as usize).map_err(|_| {
            EngineError::Limit(format!("{} バイトを確保できません", w as usize * 8))
        })?;
        for x in 0..w {
            let u = ((f64::from(x) + 0.5 - half_w) / half_w) * sx;
            let au = u.abs();
            let val = if exp_p == 2.0 {
                au * au
            } else if au == 0.0 {
                0.0
            } else {
                math::pow(au, exp_p)
            };
            ux.push(val);
        }

        let mut wy = Vec::new();
        wy.try_reserve_exact(h as usize).map_err(|_| {
            EngineError::Limit(format!("{} バイトを確保できません", h as usize * 8))
        })?;
        for y in 0..h {
            let wy0 = ((f64::from(y) + 0.5 - half_h) / half_h) * sy;
            let aw = wy0.abs();
            let val = if exp_p == 2.0 {
                aw * aw
            } else if aw == 0.0 {
                0.0
            } else {
                math::pow(aw, exp_p)
            };
            wy.push(val);
        }

        let m0 = 0.4 + 1.0 * mp;
        let f0 = 0.05 + 1.45 * ft;
        let e0 = m0 - 0.5 * f0;
        let e1 = m0 + 0.5 * f0;
        let span = e1 - e0;

        // 安全余裕 1e-12 により、毎回 pow/sqrt を呼ぶ式とビット単位で一致する
        let s_lo = if e0 > 0.0 {
            let base = if exp_p == 2.0 {
                e0 * e0
            } else {
                math::pow(e0, exp_p)
            };
            base * (1.0 - 1e-12)
        } else {
            -1.0
        };
        let s_hi = {
            let base = if exp_p == 2.0 {
                e1 * e1
            } else {
                math::pow(e1, exp_p)
            };
            base * (1.0 + 1e-12)
        };

        Ok(Self {
            ux,
            wy,
            a,
            p: exp_p,
            inv_p: 1.0 / exp_p,
            e0,
            span,
            s_lo,
            s_hi,
        })
    }

    #[inline]
    fn strength(&self, x: usize, y: usize) -> f64 {
        let s = self.ux[x] + self.wy[y];
        if s <= self.s_lo {
            return 0.0;
        }
        if s >= self.s_hi {
            return 1.0;
        }
        let d = if self.p == 2.0 {
            s.sqrt()
        } else if s == 0.0 {
            0.0
        } else {
            math::pow(s, self.inv_p)
        };
        let t = lut::clamp01((d - self.e0) / self.span);
        t * t * (3.0 - 2.0 * t)
    }
}

#[cfg(test)]
#[inline]
fn apply_linear(l: f64, a: f64, e: f64) -> f64 {
    if a < 0.0 {
        l * (1.0 + a * e)
    } else {
        l + (1.0 - l) * (a * e)
    }
}

fn apply_vignette_raster(
    src: &Raster,
    plan: &VignettePlan,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
) -> Result<Raster, EngineError> {
    let in_fmt = src.format();
    let out_fmt = smooth_format(in_fmt);
    let six = is_16(out_fmt);
    let tables = linear::tables(six);
    let dec = tables.dec.as_slice();
    let in_bpp = in_fmt.bytes_per_pixel();
    let out_bpp = out_fmt.bytes_per_pixel();
    let has_alpha = out_fmt.has_alpha();
    let nc = if is_gray(out_fmt) { 1usize } else { 3 };
    let pal = src.palette().map(|p| p.colors.as_slice());
    let a = plan.a;
    let same_fmt = in_fmt == out_fmt;

    let tile_fn = |t: crate::geom::IRect, out: &mut [u8]| -> Result<(), EngineError> {
        let (tx, ty) = ((t.x as u32) / TILE, (t.y as u32) / TILE);
        let input = src.tile(tx, ty);
        let tw = t.w as usize;
        let th = t.h as usize;
        if input.len() != tw * th * in_bpp || out.len() != tw * th * out_bpp {
            return Err(EngineError::Internal(
                "ビネットのタイルの大きさが合いません".into(),
            ));
        }
        let x0 = t.x as usize;
        let y0 = t.y as usize;

        for dy in 0..th {
            let y = y0 + dy;
            let in_row = &input[dy * tw * in_bpp..(dy + 1) * tw * in_bpp];
            let out_row = &mut out[dy * tw * out_bpp..(dy + 1) * tw * out_bpp];
            for (dx, (ip, op)) in in_row
                .chunks_exact(in_bpp)
                .zip(out_row.chunks_exact_mut(out_bpp))
                .enumerate()
            {
                let e = plan.strength(x0 + dx, y);
                if e == 0.0 {
                    if same_fmt {
                        op.copy_from_slice(ip);
                    } else {
                        // Indexed8 → Rgba8
                        let c = pal.and_then(|p| p.get(usize::from(ip[0]))).ok_or_else(|| {
                            EngineError::Internal("パレットにない番号の画素があります".into())
                        })?;
                        op.copy_from_slice(c);
                    }
                    continue;
                }
                let ae = a * e;
                let dark = a < 0.0;
                let factor = 1.0 + ae;
                if in_fmt == PixelFormat::Indexed8 {
                    let c = pal.and_then(|p| p.get(usize::from(ip[0]))).ok_or_else(|| {
                        EngineError::Internal("パレットにない番号の画素があります".into())
                    })?;
                    for k in 0..3 {
                        let l = f64::from(dec[usize::from(c[k])]);
                        let lp = if dark { l * factor } else { l + (1.0 - l) * ae };
                        op[k] = tables.encode(lp as f32) as u8;
                    }
                    op[3] = c[3];
                } else if six {
                    for k in 0..nc {
                        let c = usize::from(u16::from_le_bytes([ip[k * 2], ip[k * 2 + 1]]));
                        let l = f64::from(dec[c]);
                        let lp = if dark { l * factor } else { l + (1.0 - l) * ae };
                        let out_c = tables.encode(lp as f32) as u16;
                        op[k * 2..k * 2 + 2].copy_from_slice(&out_c.to_le_bytes());
                    }
                    if has_alpha {
                        op[nc * 2..nc * 2 + 2].copy_from_slice(&ip[nc * 2..nc * 2 + 2]);
                    }
                } else {
                    for k in 0..nc {
                        let l = f64::from(dec[usize::from(ip[k])]);
                        let lp = if dark { l * factor } else { l + (1.0 - l) * ae };
                        op[k] = tables.encode(lp as f32) as u8;
                    }
                    if has_alpha {
                        op[nc] = ip[nc];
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

fn apply_vignette_value(
    p: &VignetteParams,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    if p.identity() {
        return filter::apply_identity(inputs, cx.mon, region);
    }
    let img = image_of(inputs[0], Vignette::ID)?;
    warn_assumed_linear(cx, &img.meta, None);
    let src = &img.px;
    let plan = VignettePlan::new(p, src.width(), src.height())?;
    let pick_pair = match region {
        None => None,
        Some((tiles, base)) => Some((
            pick_of(tiles, 0, src.width(), src.height()),
            base_image(base)?,
        )),
    };
    let pick_ref: Option<(&_, Option<&Raster>)> = pick_pair.as_ref().map(|(t, b)| (t, *b));
    let px = apply_vignette_raster(src, &plan, cx.mon, pick_ref)?;
    Ok(filter::wrap_image(px, img.meta.clone()))
}

/// ビネット。
pub struct Vignette;

impl Op for Vignette {
    const ID: &'static str = "filter.vignette";
    const VERSION: u16 = 1;
    type Params = VignetteParams;

    fn signature() -> Signature {
        filter::signature(Numeric::Float)
    }

    fn numeric_for(p: &VignetteParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &VignetteParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        filter::infer(p.identity(), false, inputs, &Self::signature())
    }

    fn apply(
        p: &VignetteParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        apply_vignette_value(p, inputs, cx, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<VignetteParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "darken-rgba8-across-tiles",
                params: VignetteParams::default(),
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 221)],
            },
            Example {
                name: "brighten-square-rgb16",
                params: VignetteParams {
                    amount: 65.0,
                    midpoint: 40.0,
                    roundness: -60.0,
                    feather: 70.0,
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 222)],
            },
            Example {
                name: "circular-gray8",
                params: VignetteParams {
                    amount: -80.0,
                    midpoint: 55.0,
                    roundness: 80.0,
                    feather: 30.0,
                },
                inputs: vec![noise(45, 25, PixelFormat::Gray8, 223)],
            },
            Example {
                name: "indexed-frames-to-rgba8",
                params: VignetteParams {
                    amount: -40.0,
                    midpoint: 50.0,
                    roundness: 0.0,
                    feather: 50.0,
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 11,
                    h: 9,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 224,
                }],
            },
            Example {
                name: "identity-zero-amount",
                params: VignetteParams {
                    amount: 0.0,
                    ..VignetteParams::default()
                },
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 225)],
            },
        ]
    }

    fn effect(p: &VignetteParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &VignetteParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &VignetteParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(apply_vignette_value(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &VignetteParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;

    /// 短絡（`s_lo`/`s_hi` と `e == 0` コピー）が、毎回 `pow`/`sqrt` と `dec`/`encode` を通す素朴式とビット一致する。
    #[test]
    fn fast_paths_are_bit_exact_against_naive_formula() {
        let (w, h) = (37u32, 29u32);
        for fmt in [PixelFormat::Rgb8, PixelFormat::Rgb16] {
            let six = is_16(fmt);
            let t = linear::tables(six);
            let v = InputGen::Noise {
                w,
                h,
                fmt,
                seed: 123,
            }
            .generate()
            .unwrap();
            let Value::Image(src_img) = &v else { panic!() };
            for &roundness in &[-100.0, -50.0, 0.0, 50.0, 100.0] {
                for &(midpoint, feather) in &[
                    (0.0, 100.0),
                    (37.0, 17.0),
                    (50.0, 50.0),
                    (63.0, 33.0),
                    (100.0, 0.0),
                ] {
                    for &amount in &[-100.0, -35.0, 45.0, 100.0] {
                        let p = VignetteParams {
                            amount,
                            midpoint,
                            roundness,
                            feather,
                        };
                        let plan = VignettePlan::new(&p, w, h).unwrap();
                        let got =
                            apply_vignette_raster(&src_img.px, &plan, &NoMonitor, None).unwrap();

                        let wf = f64::from(w);
                        let hf = f64::from(h);
                        let a = amount / 100.0;
                        let mp = midpoint / 100.0;
                        let r = roundness / 100.0;
                        let ft = feather / 100.0;
                        let (sx, sy, exp_p) = if r > 0.0 {
                            let m = math::min(wf, hf);
                            (1.0 + (wf / m - 1.0) * r, 1.0 + (hf / m - 1.0) * r, 2.0)
                        } else if r < 0.0 {
                            (1.0, 1.0, 2.0 + 6.0 * (-r))
                        } else {
                            (1.0, 1.0, 2.0)
                        };
                        let m0 = 0.4 + mp;
                        let f0 = 0.05 + 1.45 * ft;
                        let (e0, e1) = (m0 - 0.5 * f0, m0 + 0.5 * f0);

                        for y in 0..h {
                            let wy0 = ((f64::from(y) + 0.5 - hf * 0.5) / (hf * 0.5)) * sy;
                            let aw = wy0.abs();
                            let wy = if exp_p == 2.0 {
                                aw * aw
                            } else if aw == 0.0 {
                                0.0
                            } else {
                                math::pow(aw, exp_p)
                            };
                            for x in 0..w {
                                let u0 = ((f64::from(x) + 0.5 - wf * 0.5) / (wf * 0.5)) * sx;
                                let au = u0.abs();
                                let ux = if exp_p == 2.0 {
                                    au * au
                                } else if au == 0.0 {
                                    0.0
                                } else {
                                    math::pow(au, exp_p)
                                };
                                let s = ux + wy;
                                let d = if exp_p == 2.0 {
                                    s.sqrt()
                                } else if s == 0.0 {
                                    0.0
                                } else {
                                    math::pow(s, 1.0 / exp_p)
                                };
                                let tt = lut::clamp01((d - e0) / (e1 - e0));
                                let e = tt * tt * (3.0 - 2.0 * tt);
                                let sp = src_img.px.pixel(x, y).unwrap();
                                let gp = got.pixel(x, y).unwrap();
                                for k in 0..3 {
                                    let c = if six {
                                        usize::from(u16::from_le_bytes([sp[k * 2], sp[k * 2 + 1]]))
                                    } else {
                                        usize::from(sp[k])
                                    };
                                    let l = f64::from(t.dec[c]);
                                    let want = linear::encode(apply_linear(l, a, e) as f32, &t.enc);
                                    let actual = if six {
                                        u32::from(u16::from_le_bytes([gp[k * 2], gp[k * 2 + 1]]))
                                    } else {
                                        u32::from(gp[k])
                                    };
                                    assert_eq!(
                                        actual, want,
                                        "{fmt:?} ({x},{y}) k={k} r={roundness} mp={midpoint} ft={feather} a={amount}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
