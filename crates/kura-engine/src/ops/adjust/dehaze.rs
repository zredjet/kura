//! `adjust.dehaze` v1：暗チャンネル事前分布（DCP）＋ガイドフィルタ精緻化によるかすみの除去／追加（M33a）。
//!
//! - 解析 `image.dehaze_atmos` v1 を申告し（§11.2）、等倍入力で推定した大気光 `A = [Ar, Ag, Ab]` を受け取る。
//! - 1 枚の画像だけを受け付け（`Lift::None`）、プレビューのレベルは [`Preview::ScaledFullAnalysis`]
//!   （等倍入力で大気光を推定し、レベル k の画像へ縮小した `radius` で適用する）。
//! - 暗チャンネル最小値（半径 `r_dcp = clamp(⌊r_gf / 4⌋, 1, 7)`）と相互ガイドフィルタ（ガイド `Y`、半径 `r_gf`、
//!   `ε = 1e-3`）を単一の有界メモリ縦帯流し処理（[`guided_core::apply_dcp_guided`]）で実行する。
//!   1 画素の厳密な空間支持半径は `2 * r_gf + r_dcp`。
//! - `amount > 0`（かすみ除去）：`t_raw = clamp(1 − 0.95·(amount/100)·dark, 0.1, 1.0)` をガイドフィルタで精緻化して
//!   `J_c = clamp((I_c − A_c) / t + A_c, 0, 1)`。
//! - `amount < 0`（かすみ追加）：`k = (−amount / 100)·0.75`、暗チャンネル重み `veil_raw = k·(0.65 + 0.35·dark)` を
//!   ガイドフィルタで精緻化して `J_c = clamp(I_c·(1 − veil) + A_c·veil, 0, 1)`。
//! - `amount == 0` は恒等（入力そのまま返却・解析を申告しない・`Numeric::Exact`・`Reach::Same`・`Work::ZERO`）。
//! - グレーはグレーのまま、`Indexed8` は非恒等時のみ `Rgba8` に広げる。元のアルファは不変。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::analysis::image::dehaze_atmos::{AIRLIGHT_MIN, DehazeAtmos};
use crate::analysis::{Need, NoParams};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::imaging::lut;
use crate::imaging::pixels::{channel_max, is_16, is_gray};
use crate::imaging::resample::smooth_format;
use crate::math;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::filter::{
    self,
    guided_core::{
        FP_ONE, FP_ONE_F64, INV_FP_ONE_F64, MAX_DCP_R, MAX_GUIDED_R, apply_dcp_guided,
        dcp_guided_work_bytes, encoded_fp, eval_guided, luma_fp,
    },
};
use crate::ops::util::image_of;
use crate::render::preview::Preview;
use crate::render::region::{Area, Reach, Tiles};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Image, PixelFormat, Raster, TILE, Value};

/// 1 枚の画像だけの入力（持ち上げなし）。
const INPUTS: &[PortSpec] = &[PortSpec {
    name: "image",
    accepts: &[ValueKind::Image],
    optional: false,
}];

/// 相互ガイドフィルタの正則化定数 ε（v1 に凍結）。
pub const GUIDED_EPS: f64 = 1e-3;
/// 透過率の下限 t_min（v1 に凍結）。
pub const T_MIN: f64 = 0.1;
/// 最大かすみ除去率 ω_max（v1 に凍結）。
pub const OMEGA_MAX: f64 = 0.95;
/// 最大かすみ追加率（v1 に凍結）。
pub const VEIL_MAX: f64 = 0.75;

/// かすみ除去の引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct DehazeParams {
    /// 強さ（−100〜100、1 刻み、既定 0）。正でかすみ除去、負でかすみ追加。
    pub amount: f64,
    /// ガイドフィルタ精緻化半径 r_gf（px。4〜64、1 刻み、既定 16）。
    pub radius: f64,
}

impl Default for DehazeParams {
    fn default() -> Self {
        Self {
            amount: 0.0,
            radius: 16.0,
        }
    }
}

impl DehazeParams {
    /// 恒等（`amount == 0`）か。
    pub fn identity(&self) -> bool {
        self.amount == 0.0
    }
}

impl OpParams for DehazeParams {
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
                    json!(0.0),
                ),
                spec(
                    "radius",
                    ParamKind::Float {
                        min: 4.0,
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

/// 半径引数から `(r_gf, r_dcp)` を求める（v1 に凍結）。
#[inline]
pub fn guided_radii(radius: f64) -> (u32, u32) {
    let r_gf = if !radius.is_finite() || radius <= 2.0 {
        2
    } else {
        ((radius + 0.5).floor() as u32).clamp(2, MAX_GUIDED_R)
    };
    let r_dcp = (r_gf / 4).clamp(1, MAX_DCP_R);
    (r_gf, r_dcp)
}

#[inline]
fn sanitize_airlight(raw: [f64; 3]) -> ([f64; 3], f64) {
    let clamp = |v: f64| {
        if v.is_finite() {
            v.clamp(AIRLIGHT_MIN, 1.0)
        } else {
            1.0
        }
    };
    let a = [clamp(raw[0]), clamp(raw[1]), clamp(raw[2])];
    let a_gray = if a[0] == a[1] && a[1] == a[2] {
        a[0]
    } else {
        (0.2126 * a[0] + 0.7152 * a[1] + 0.0722 * a[2]).clamp(AIRLIGHT_MIN, 1.0)
    };
    (a, a_gray)
}

/// 1 タイル行分のかすみ除去／追加出力を書き出す。
#[allow(clippy::too_many_arguments)]
fn write_dehaze_row(
    src: &Raster,
    out_fmt: PixelFormat,
    remove: bool,
    airlight: [f64; 3],
    airlight_gray: f64,
    tx: u32,
    ty: u32,
    y_global: u32,
    sa: &[i64],
    sb: &[i64],
    sw2: &[u64],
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
    let pal = src.palette().map(|p| p.colors.as_slice());
    let fp_lut = encoded_fp(six);

    let tr = src.tile_rect(tx, ty);
    let local_y = (y_global - ty * TILE) as usize;
    let in_tile = src.tile(tx, ty);
    let in_row_start = local_y * tr.w as usize * in_bpp;
    let in_row = &in_tile[in_row_start..in_row_start + tr.w as usize * in_bpp];

    for ((((raw_px, &sa_v), &sb_v), &n2), dst_px) in in_row
        .chunks_exact(in_bpp)
        .zip(sa.iter())
        .zip(sb.iter())
        .zip(sw2.iter())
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
            if has_alpha && a_u32 == 0 {
                dst_px.copy_from_slice(raw_px);
                continue;
            }
            debug_assert!(n2 > 0);
            let y_fp = fp_lut[g_u32 as usize];
            let q_fp = eval_guided(sa_v, sb_v, y_fp, n2);
            let q = f64::from(q_fp) * INV_FP_ONE_F64;
            let v_in = f64::from(g_u32) * inv_max;
            let v_out = if remove {
                let t = math::max(T_MIN, q);
                lut::clamp01((v_in - airlight_gray) / t + airlight_gray)
            } else {
                let veil = q.clamp(0.0, 0.95);
                let keep = 1.0 - veil;
                lut::clamp01(v_in * keep + airlight_gray * veil)
            };
            let out_q = lut::quantize(six, v_out);
            if six {
                dst_px[0..2].copy_from_slice(&(out_q as u16).to_le_bytes());
                if has_alpha {
                    dst_px[2..4].copy_from_slice(&(a_u32 as u16).to_le_bytes());
                }
            } else {
                dst_px[0] = out_q as u8;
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
            if has_alpha && a_u32 == 0 {
                if in_fmt == PixelFormat::Indexed8 {
                    dst_px.copy_from_slice(&[r_u32 as u8, g_u32 as u8, b_u32 as u8, 0]);
                } else {
                    dst_px.copy_from_slice(raw_px);
                }
                continue;
            }
            debug_assert!(n2 > 0);
            let y_fp = luma_fp(
                fp_lut[r_u32 as usize],
                fp_lut[g_u32 as usize],
                fp_lut[b_u32 as usize],
            );
            let q_fp = eval_guided(sa_v, sb_v, y_fp, n2);
            let q = f64::from(q_fp) * INV_FP_ONE_F64;
            let c_in = [
                f64::from(r_u32) * inv_max,
                f64::from(g_u32) * inv_max,
                f64::from(b_u32) * inv_max,
            ];
            let c_out = if remove {
                let t = math::max(T_MIN, q);
                [
                    lut::clamp01((c_in[0] - airlight[0]) / t + airlight[0]),
                    lut::clamp01((c_in[1] - airlight[1]) / t + airlight[1]),
                    lut::clamp01((c_in[2] - airlight[2]) / t + airlight[2]),
                ]
            } else {
                let veil = q.clamp(0.0, 0.95);
                let keep = 1.0 - veil;
                [
                    lut::clamp01(c_in[0] * keep + airlight[0] * veil),
                    lut::clamp01(c_in[1] * keep + airlight[1] * veil),
                    lut::clamp01(c_in[2] * keep + airlight[2] * veil),
                ]
            };
            let ro = lut::quantize(six, c_out[0]);
            let go = lut::quantize(six, c_out[1]);
            let bo = lut::quantize(six, c_out[2]);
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

/// 与えられた大気光 `airlight` で DCP＋ガイドフィルタかすみ除去／追加を適用するカーネル（全体・部分タイル共有）。
pub(crate) fn apply_dehaze_raster(
    src: &Raster,
    amount: f64,
    radius: f64,
    raw_airlight: [f64; 3],
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
) -> Result<Raster, EngineError> {
    let out_fmt = smooth_format(src.format());
    let (r_gf, r_dcp) = guided_radii(radius);
    let (airlight, airlight_gray) = sanitize_airlight(raw_airlight);
    let remove = amount > 0.0;
    let omega = OMEGA_MAX * (amount / 100.0);
    let veil_k = (-amount / 100.0) * VEIL_MAX;

    apply_dcp_guided(
        src,
        r_gf,
        r_dcp,
        airlight,
        airlight_gray,
        GUIDED_EPS,
        mon,
        pick,
        |dark_fp| {
            let dark = f64::from(dark_fp) * INV_FP_ONE_F64;
            let p_val = if remove {
                (1.0 - omega * dark).clamp(T_MIN, 1.0)
            } else {
                (veil_k * (0.65 + 0.35 * dark)).clamp(0.0, 0.95)
            };
            ((p_val * FP_ONE_F64 + 0.5) as u32).min(FP_ONE)
        },
        |tx, ty, y, sa, sb, sw2, dst| {
            write_dehaze_row(
                src,
                out_fmt,
                remove,
                airlight,
                airlight_gray,
                tx,
                ty,
                y,
                sa,
                sb,
                sw2,
                dst,
            )
        },
    )
}

/// かすみの除去。
pub struct Dehaze;

impl Op for Dehaze {
    const ID: &'static str = "adjust.dehaze";
    const VERSION: u16 = 1;
    type Params = DehazeParams;
    const NEEDS: &'static [(&'static str, u16)] = &[("image.dehaze_atmos", 1)];

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn numeric_for(p: &DehazeParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn needs(p: &DehazeParams, inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        if p.identity() {
            return Ok(Vec::new());
        }
        if matches!(inputs.first(), Some(Shape::Image { .. })) {
            Ok(vec![Need::of::<DehazeAtmos>(0, &NoParams {})?])
        } else {
            Ok(Vec::new())
        }
    }

    fn infer(p: &DehazeParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        if !p.amount.is_finite() || !(-100.0..=100.0).contains(&p.amount) {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::OutOfRange,
                    "amount は -100〜100 の範囲で指定してください",
                )
                .param("amount"),
            ));
        }
        // プレビュー縮小レベル（level 1..=3）では `filter::scale_positive` により `radius / 2^level` へ縮小される
        // （例：`radius = 4.0` のレベル 3 は `0.5`）ため `> 0.0 && <= 64.0` を受理し、実計算の整数半径 `(r_gf, r_dcp)` は `guided_radii` で `(2, 1)` 以上へ丸める
        if !p.radius.is_finite() || p.radius <= 0.0 || p.radius > 64.0 {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::OutOfRange,
                    "radius は正の有限値（64 以下）で指定してください",
                )
                .param("radius"),
            ));
        }
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        Ok(Inferred {
            shape: Shape::Image {
                w,
                h,
                fmt: filter::out_format(fmt, p.identity(), false),
            },
            space: crate::mapping::SpaceMap::Identity,
            time: crate::mapping::TimeMap::Identity,
            cost: if p.identity() {
                0
            } else {
                w.max().saturating_mul(h.max())
            },
        })
    }

    fn apply(
        p: &DehazeParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        if p.identity() {
            return Ok(Applied::value(inputs[0].clone()));
        }
        let img = image_of(inputs[0], Self::ID)?;
        let atmos = cx.analysis::<DehazeAtmos>(0, inputs[0], &NoParams {})?;
        let px = apply_dehaze_raster(&img.px, p.amount, p.radius, atmos.airlight, cx.mon, None)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: img.meta.clone(),
        }))))
    }

    fn work_bytes(p: &DehazeParams, inputs: &[Shape], out: &Shape) -> Work {
        if p.identity() {
            Work::ZERO
        } else {
            let (r_gf, r_dcp) = guided_radii(p.radius);
            dcp_guided_work_bytes(r_gf, r_dcp, inputs, out)
        }
    }

    fn preview(_p: &DehazeParams) -> Preview {
        Preview::ScaledFullAnalysis
    }

    fn preview_params(
        p: &DehazeParams,
        level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> DehazeParams {
        DehazeParams {
            amount: p.amount,
            radius: filter::scale_positive(p.radius, level),
        }
    }

    fn reach(p: &DehazeParams, _inputs: &[Shape]) -> Reach {
        if p.identity() {
            Reach::Same
        } else {
            Reach::Global
        }
    }

    fn effect(p: &DehazeParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    fn param_change(old: &DehazeParams, new: &DehazeParams, _inputs: &[Shape]) -> Area {
        if old == new || (old.identity() && new.identity()) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn examples() -> Vec<Example<DehazeParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "remove-haze-photo-rgb8",
                params: DehazeParams {
                    amount: 70.0,
                    radius: 16.0,
                },
                inputs: vec![InputGen::Photo {
                    w: 64,
                    h: 48,
                    seed: 351,
                }],
            },
            Example {
                name: "remove-haze-rgba8-across-tiles",
                params: DehazeParams {
                    amount: 60.0,
                    radius: 12.0,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 352)],
            },
            Example {
                name: "add-haze-rgb16",
                params: DehazeParams {
                    amount: -50.0,
                    radius: 16.0,
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 353)],
            },
            Example {
                name: "gray8-stays-gray",
                params: DehazeParams {
                    amount: 55.0,
                    radius: 8.0,
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 354)],
            },
            Example {
                name: "indexed8-to-rgba8",
                params: DehazeParams {
                    amount: 65.0,
                    radius: 8.0,
                },
                inputs: vec![noise(31, 19, PixelFormat::Indexed8, 355)],
            },
            Example {
                name: "identity",
                params: DehazeParams::default(),
                inputs: vec![InputGen::Photo {
                    w: 32,
                    h: 24,
                    seed: 356,
                }],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::{Graph, InputId, InputRole, InputSlot, Node, NodeId, PortRef};
    use crate::geom::IRect;
    use crate::monitor::NoMonitor;
    use crate::render::Engine;
    use crate::render::region::Area;
    use crate::test_helpers::only_tiles;
    use crate::test_helpers::{render_with, single_node_graph};
    use crate::value::{ImageMeta, Palette};

    /// DCP+GF カーネルの任意タイル切り出し描画（5×5 タイル格子の内側タイル `(2, 2)`、厳密ハロー `2 * r_gf + r_dcp` の外は穴タイル＋書換）が、
    /// スレッド数 1・3・16 で全体 `apply()` と 1 ビット完全一致し、ハロー外を一切読まない。
    #[test]
    fn dcp_gf_tile_crop_with_exact_halo_is_bit_identical_across_threads() {
        let engine = Engine::new().unwrap();
        // 5×5 タイル（1280×1280）：内側タイル (2, 2) のハロー（最大 2*64+7=135 < 256）は 3×3 に収まり、外周 16 タイルが真の穴になる
        let (w, h) = (TILE * 5, TILE * 5);
        let input = InputGen::Noise {
            w,
            h,
            fmt: PixelFormat::Rgba8,
            seed: 359,
        }
        .generate()
        .unwrap();
        let Value::Image(in_img) = &input else {
            panic!()
        };

        for (amount, radius) in [(75.0, 40.0), (-60.0, 16.0)] {
            let (r_gf, r_dcp) = guided_radii(radius);
            let halo = 2 * r_gf + r_dcp;

            let atmos = engine
                .analyze::<DehazeAtmos>(&input, &NoParams {}, &NoMonitor)
                .unwrap();
            let g = single_node_graph(Dehaze::ID, 1, json!({ "amount": amount, "radius": radius }))
                .unwrap();
            let Value::Image(full_img) =
                render_with(&engine, &g, input.clone(), Default::default(), &NoMonitor).unwrap()
            else {
                panic!()
            };

            let mut pick = Tiles::none(w, h, TILE);
            pick.insert(2, 2);
            let tr = full_img.px.tile_rect(2, 2);
            let halo_rect = IRect::new(
                tr.x - i64::from(halo),
                tr.y - i64::from(halo),
                tr.w + 2 * halo,
                tr.h + 2 * halo,
            );
            let mut need_rects = crate::render::region::Rects::new();
            need_rects.push(halo_rect);
            let need_area = Area::frame(0, need_rects).expand(&input.shape());

            // 厳密ハローの 1 px 外側（隣接タイル (1,2)/(3,2)/(2,1)/(2,3) の内側も含む）を反転させたラスタを作る
            let mut mutated_rows = in_img.px.to_rows().unwrap();
            let hx0 = halo_rect.x as u32;
            let hy0 = halo_rect.y as u32;
            let hx1 = (halo_rect.x + i64::from(halo_rect.w)) as u32;
            let hy1 = (halo_rect.y + i64::from(halo_rect.h)) as u32;
            for y in 0..h {
                for x in 0..w {
                    if x < hx0 || x >= hx1 || y < hy0 || y >= hy1 {
                        let off = ((y * w + x) * 4) as usize;
                        for b in &mut mutated_rows[off..off + 4] {
                            *b ^= 0xFF;
                        }
                    }
                }
            }
            let mutated_val = Value::Image(Arc::new(Image {
                px: Raster::from_rows(w, h, PixelFormat::Rgba8, None, &mutated_rows).unwrap(),
                meta: ImageMeta::default(),
            }));

            for threads in [1usize, 3, 16] {
                let partial_input = only_tiles(&mutated_val, &need_area).unwrap();
                let Value::Image(part_in_img) = &partial_input else {
                    panic!()
                };
                assert!(
                    !part_in_img.px.is_complete() && part_in_img.px.is_hole(0, 0),
                    "5×5 格子で内側タイル (2,2) のハロー外に穴タイルがあるはず"
                );
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .build()
                    .unwrap();
                let got = pool
                    .install(|| {
                        apply_dehaze_raster(
                            &part_in_img.px,
                            amount,
                            radius,
                            atmos.airlight,
                            &NoMonitor,
                            Some((&pick, None)),
                        )
                    })
                    .unwrap();
                assert!(
                    !part_in_img.px.holes_read(),
                    "amount={amount} radius={radius} threads={threads}: ハロー {halo} の外を読んだ"
                );
                for ty in 0..full_img.px.tiles_y() {
                    for tx in 0..full_img.px.tiles_x() {
                        if pick.contains(tx, ty) {
                            assert_eq!(
                                got.tile(tx, ty),
                                full_img.px.tile(tx, ty),
                                "amount={amount} radius={radius} threads={threads} tile=({tx},{ty})"
                            );
                        } else {
                            assert!(got.is_hole(tx, ty));
                        }
                    }
                }
            }
        }
    }

    /// 合成かすみ画像（`I = J * t + A * (1 - t)`）へ正の amount を適用するとコントラストが回復し、
    /// 負の amount を適用すると大気光側へかすみが足される。またアルファは不変。
    #[test]
    fn dehaze_removes_and_adds_haze_and_preserves_alpha() {
        let engine = Engine::new().unwrap();
        // 左半分：暗い対象（かすみあり RGB=(120,130,140)）、右半分：明るい空（RGB=(235,238,242)）
        let (w, h) = (48u32, 32u32);
        let mut rows = vec![0u8; w as usize * h as usize * 4];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = (y * w as usize + x) * 4;
                let a = ((x * 7 + y * 13) % 256) as u8;
                if x < 24 {
                    rows[off..off + 4].copy_from_slice(&[120, 130, 140, a]);
                } else {
                    rows[off..off + 4].copy_from_slice(&[235, 238, 242, a.max(1)]);
                }
            }
        }
        let px = Raster::from_rows(w, h, PixelFormat::Rgba8, None, &rows).unwrap();
        let v = Value::Image(Arc::new(Image {
            px: px.clone(),
            meta: Default::default(),
        }));

        let g_rm =
            single_node_graph(Dehaze::ID, 1, json!({ "amount": 80.0, "radius": 8.0 })).unwrap();
        let Value::Image(rm) =
            render_with(&engine, &g_rm, v.clone(), Default::default(), &NoMonitor).unwrap()
        else {
            panic!()
        };
        let g_add =
            single_node_graph(Dehaze::ID, 1, json!({ "amount": -80.0, "radius": 8.0 })).unwrap();
        let Value::Image(added) =
            render_with(&engine, &g_add, v, Default::default(), &NoMonitor).unwrap()
        else {
            panic!()
        };

        // 暗い対象の中央（x=8, y=16）：除去で暗くコントラスト回復、追加で明るくかすむ
        assert!(rm.px.pixel(8, 16).unwrap()[0] < 120);
        assert!(added.px.pixel(8, 16).unwrap()[0] > 120);

        // 全画素のアルファが元のまま
        for y in 0..h {
            for x in 0..w {
                let orig_a = px.pixel(x, y).unwrap()[3];
                assert_eq!(rm.px.pixel(x, y).unwrap()[3], orig_a);
                assert_eq!(added.px.pixel(x, y).unwrap()[3], orig_a);
            }
        }
    }

    /// プレビュー縮小レベル 3 で下限 radius = 4.0 が 0.5 へ縮んでも推論が通り、`guided_radii` が `(2, 1)` 以上を保つ。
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
        let p = DehazeParams {
            amount: 50.0,
            radius: 4.0,
        };
        let scaled = Dehaze::preview_params(&p, 3, &lvl, &full);
        assert_eq!(scaled.radius, 0.5);
        assert_eq!(guided_radii(scaled.radius), (2, 1));
        assert_eq!(scaled.amount, 50.0);
        assert!(Dehaze::infer(&scaled, &lvl, &cx).is_ok());

        let id = DehazeParams::default();
        assert!(Dehaze::preview_params(&id, 3, &lvl, &full).identity());
    }

    /// H1：`a == 0` 透明画素の隠れ RGB（`[0,0,0,0]` vs `[255,0,255,0]` 等）が異なっても、
    /// `GrayA8`/`GrayA16`/`Rgba8`/`Rgba16`/`Indexed8` 全形式・正負両側で `a > 0` 出力が 0 LSB 完全一致し、
    /// `a == 0` 出力バイトが不変。さらに `mask.erase -> adjust.dehaze` で輪郭と内部が一致しハローが出ない。
    #[test]
    fn transparent_hidden_rgb_invariance_and_mask_erase_halo_free() {
        let engine = Engine::new().unwrap();
        let (w, h) = (40u32, 32u32);
        let mk_val = |px: Raster| {
            Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))
        };

        for fmt in [
            PixelFormat::GrayA8,
            PixelFormat::GrayA16,
            PixelFormat::Rgba8,
            PixelFormat::Rgba16,
            PixelFormat::Indexed8,
        ] {
            let (in_a, in_b) = match fmt {
                PixelFormat::GrayA8 => {
                    let mut a = vec![0u8; (w * h * 2) as usize];
                    let mut b = vec![0u8; (w * h * 2) as usize];
                    for y in 0..h {
                        for x in 0..w {
                            let off = ((y * w + x) * 2) as usize;
                            if x < 16 || y < 8 {
                                a[off..off + 2].copy_from_slice(&[0, 0]);
                                b[off..off + 2].copy_from_slice(&[255, 0]);
                            } else {
                                let g = ((x * 5 + y * 7) % 160 + 80) as u8;
                                let al = if (x + y) % 5 == 0 { 1 } else { 255 };
                                a[off..off + 2].copy_from_slice(&[g, al]);
                                b[off..off + 2].copy_from_slice(&[g, al]);
                            }
                        }
                    }
                    (
                        Raster::from_rows(w, h, fmt, None, &a).unwrap(),
                        Raster::from_rows(w, h, fmt, None, &b).unwrap(),
                    )
                }
                PixelFormat::GrayA16 => {
                    let mut a = vec![0u8; (w * h * 4) as usize];
                    let mut b = vec![0u8; (w * h * 4) as usize];
                    for y in 0..h {
                        for x in 0..w {
                            let off = ((y * w + x) * 4) as usize;
                            if x < 16 || y < 8 {
                                a[off..off + 4].fill(0);
                                b[off..off + 2].copy_from_slice(&65535u16.to_le_bytes());
                                b[off + 2..off + 4].copy_from_slice(&0u16.to_le_bytes());
                            } else {
                                let g = (((x * 137 + y * 211) % 40000) + 18000) as u16;
                                let al = if (x + y) % 5 == 0 { 1u16 } else { 65535u16 };
                                for buf in [&mut a, &mut b] {
                                    buf[off..off + 2].copy_from_slice(&g.to_le_bytes());
                                    buf[off + 2..off + 4].copy_from_slice(&al.to_le_bytes());
                                }
                            }
                        }
                    }
                    (
                        Raster::from_rows(w, h, fmt, None, &a).unwrap(),
                        Raster::from_rows(w, h, fmt, None, &b).unwrap(),
                    )
                }
                PixelFormat::Rgba8 => {
                    let mut a = vec![0u8; (w * h * 4) as usize];
                    let mut b = vec![0u8; (w * h * 4) as usize];
                    for y in 0..h {
                        for x in 0..w {
                            let off = ((y * w + x) * 4) as usize;
                            if x < 16 || y < 8 {
                                a[off..off + 4].copy_from_slice(&[0, 0, 0, 0]);
                                b[off..off + 4].copy_from_slice(&[255, 0, 255, 0]);
                            } else {
                                let px = [
                                    ((x * 6 + y * 3) % 150 + 85) as u8,
                                    ((x * 3 + y * 7) % 150 + 85) as u8,
                                    ((x * 5 + y * 5) % 150 + 85) as u8,
                                    if (x + y) % 7 == 0 { 1 } else { 255 },
                                ];
                                a[off..off + 4].copy_from_slice(&px);
                                b[off..off + 4].copy_from_slice(&px);
                            }
                        }
                    }
                    (
                        Raster::from_rows(w, h, fmt, None, &a).unwrap(),
                        Raster::from_rows(w, h, fmt, None, &b).unwrap(),
                    )
                }
                PixelFormat::Rgba16 => {
                    let mut a = vec![0u8; (w * h * 8) as usize];
                    let mut b = vec![0u8; (w * h * 8) as usize];
                    for y in 0..h {
                        for x in 0..w {
                            let off = ((y * w + x) * 8) as usize;
                            if x < 16 || y < 8 {
                                a[off..off + 8].fill(0);
                                b[off..off + 2].copy_from_slice(&65535u16.to_le_bytes());
                                b[off + 2..off + 4].copy_from_slice(&0u16.to_le_bytes());
                                b[off + 4..off + 6].copy_from_slice(&65535u16.to_le_bytes());
                                b[off + 6..off + 8].copy_from_slice(&0u16.to_le_bytes());
                            } else {
                                let ch = [
                                    (((x * 211 + y * 103) % 38000) + 20000) as u16,
                                    (((x * 131 + y * 257) % 38000) + 20000) as u16,
                                    (((x * 179 + y * 193) % 38000) + 20000) as u16,
                                    if (x + y) % 7 == 0 { 1u16 } else { 65535u16 },
                                ];
                                for buf in [&mut a, &mut b] {
                                    for (ci, v) in ch.iter().enumerate() {
                                        buf[off + ci * 2..off + ci * 2 + 2]
                                            .copy_from_slice(&v.to_le_bytes());
                                    }
                                }
                            }
                        }
                    }
                    (
                        Raster::from_rows(w, h, fmt, None, &a).unwrap(),
                        Raster::from_rows(w, h, fmt, None, &b).unwrap(),
                    )
                }
                PixelFormat::Indexed8 => {
                    let mut pal_a = vec![[0u8, 0, 0, 0]];
                    let mut pal_b = vec![[255u8, 0, 255, 0]];
                    for i in 1u8..=8 {
                        let c = [
                            80 + i * 20,
                            240 - i * 15,
                            90 + i * 16,
                            if i == 1 { 1 } else { 255 },
                        ];
                        pal_a.push(c);
                        pal_b.push(c);
                    }
                    let mut rows = vec![0u8; (w * h) as usize];
                    for y in 0..h {
                        for x in 0..w {
                            rows[(y * w + x) as usize] = if x < 16 || y < 8 {
                                0
                            } else {
                                (((x + y) % 8) + 1) as u8
                            };
                        }
                    }
                    (
                        Raster::from_rows(w, h, fmt, Some(Palette { colors: pal_a }), &rows)
                            .unwrap(),
                        Raster::from_rows(w, h, fmt, Some(Palette { colors: pal_b }), &rows)
                            .unwrap(),
                    )
                }
                _ => unreachable!(),
            };

            for amount in [75.0, -60.0] {
                let g =
                    single_node_graph(Dehaze::ID, 1, json!({ "amount": amount, "radius": 8.0 }))
                        .unwrap();
                let Value::Image(oa) = render_with(
                    &engine,
                    &g,
                    mk_val(in_a.clone()),
                    Default::default(),
                    &NoMonitor,
                )
                .unwrap() else {
                    panic!()
                };
                let Value::Image(ob) = render_with(
                    &engine,
                    &g,
                    mk_val(in_b.clone()),
                    Default::default(),
                    &NoMonitor,
                )
                .unwrap() else {
                    panic!()
                };
                for y in 0..h {
                    for x in 0..w {
                        let pa = oa.px.pixel(x, y).unwrap();
                        let pb = ob.px.pixel(x, y).unwrap();
                        if x < 16 || y < 8 {
                            if fmt == PixelFormat::Indexed8 {
                                assert_eq!(pa, &[0, 0, 0, 0], "{fmt:?} amt={amount} ({x},{y})");
                                assert_eq!(pb, &[255, 0, 255, 0], "{fmt:?} amt={amount} ({x},{y})");
                            } else {
                                assert_eq!(
                                    pa,
                                    in_a.pixel(x, y).unwrap(),
                                    "{fmt:?} amt={amount} ({x},{y})"
                                );
                                assert_eq!(
                                    pb,
                                    in_b.pixel(x, y).unwrap(),
                                    "{fmt:?} amt={amount} ({x},{y})"
                                );
                            }
                        } else {
                            assert_eq!(pa, pb, "隠れ色汚染: {fmt:?} amt={amount} ({x},{y})");
                        }
                    }
                }
            }
        }

        // `mask.erase -> adjust.dehaze`：明るい空ブロック（大気光のソース）から十分離れた位置（距離 > 2*r_gf + r_dcp = 18px）に
        // 一様な暗い不透明領域を置き、周囲を `mask.erase` で `[0,0,0,0]` 消去してかすみ除去しても、
        // 輪郭と内部が 0 LSB 完全一致（ハローゼロ・実際に暗く回復）かつ消去済み透明画素は [0,0,0,0] のまま
        let (cw, ch) = (96u32, 96u32);
        let mut base_rows = vec![0u8; (cw * ch * 4) as usize];
        let mut mask_rows = vec![255u8; (cw * ch) as usize];
        for y in 0..ch {
            for x in 0..cw {
                let off = ((y * cw + x) * 4) as usize;
                if x < 16 && y < 16 {
                    // 明るい空パッチ（大気光 ≈ [235, 240, 245] / 255）
                    base_rows[off..off + 4].copy_from_slice(&[235, 240, 245, 255]);
                    mask_rows[(y * cw + x) as usize] = 0;
                } else {
                    base_rows[off..off + 4].copy_from_slice(&[120, 130, 140, 255]);
                    if (48..88).contains(&x) && (48..88).contains(&y) {
                        mask_rows[(y * cw + x) as usize] = 0; // 40×40 の一様被写体を残す
                    }
                }
            }
        }
        let base_px = Raster::from_rows(cw, ch, PixelFormat::Rgba8, None, &base_rows).unwrap();
        let mask_px = Raster::from_rows(cw, ch, PixelFormat::Gray8, None, &mask_rows).unwrap();
        let mut g = Graph::new_single();
        g.inputs.push(InputSlot {
            id: InputId(1),
            role: InputRole::Fixed {
                hash: crate::digest::Digest([2; 32]),
            },
            decode: Default::default(),
        });
        let erase_id = NodeId(1);
        g.nodes.push(Node {
            id: erase_id,
            op: "mask.erase".into(),
            v: 1,
            inputs: vec![
                PortRef::Input { id: InputId(0) },
                PortRef::Input { id: InputId(1) },
            ],
            params: json!({ "opacity": 1.0 }),
            enabled: true,
            seed: 0,
            meta: None,
        });
        let dehaze_id = NodeId(2);
        g.nodes.push(Node {
            id: dehaze_id,
            op: Dehaze::ID.into(),
            v: 1,
            inputs: vec![PortRef::Node { id: erase_id }],
            params: json!({ "amount": 80.0, "radius": 8.0 }),
            enabled: true,
            seed: 0,
            meta: None,
        });
        g.next_id = 3;
        g.outputs[0].from = PortRef::Node { id: dehaze_id };
        let inputs = std::collections::BTreeMap::from([
            (
                InputId(0),
                crate::render::InputValue {
                    value: mk_val(base_px),
                    source: crate::digest::Digest([1; 32]),
                },
            ),
            (
                InputId(1),
                crate::render::InputValue {
                    value: mk_val(mask_px),
                    source: crate::digest::Digest([2; 32]),
                },
            ),
        ]);
        let plan = engine
            .compile(
                &g,
                &inputs.iter().map(|(&k, v)| (k, v.value.shape())).collect(),
            )
            .unwrap();
        let Value::Image(out) =
            &engine.render(&plan, &inputs, &NoMonitor).unwrap().outputs[0].value
        else {
            panic!()
        };
        let center = out.px.pixel(68, 68).unwrap();
        assert!(
            center[0] < 100,
            "かすみ除去が実際に効いているはず: center={center:?}"
        );
        for y in 0..ch {
            for x in 0..cw {
                let got = out.px.pixel(x, y).unwrap();
                if (48..88).contains(&x) && (48..88).contains(&y) {
                    assert_eq!(
                        got, center,
                        "切り抜き境界ハロー検出 ({x},{y}): {got:?} != {center:?}"
                    );
                } else if !(x < 16 && y < 16) {
                    assert_eq!(got, &[0, 0, 0, 0], "消去画素が書き換わった ({x},{y})");
                }
            }
        }
    }

    /// Low：グレー分岐と RGB 分岐の除算式（`/ t`）統一により、`Gray*` と同値無彩色 `Rgb*`/`Rgba*` が
    /// 正負両側で 1 ビット完全一致する。また `param_change` は恒等間の半径変更で `Area::Empty` を返す。
    #[test]
    fn gray_and_neutral_rgb_are_bit_identical_and_param_change_identity() {
        let engine = Engine::new().unwrap();
        let (w, h) = (37u32, 29u32);
        let mk = |px: Raster| {
            Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))
        };

        for (g_fmt, c_fmt) in [
            (PixelFormat::Gray8, PixelFormat::Rgb8),
            (PixelFormat::GrayA8, PixelFormat::Rgba8),
            (PixelFormat::Gray16, PixelFormat::Rgb16),
            (PixelFormat::GrayA16, PixelFormat::Rgba16),
        ] {
            let six = is_16(g_fmt);
            let has_a = g_fmt.has_alpha();
            let g_bpp = g_fmt.bytes_per_pixel();
            let c_bpp = c_fmt.bytes_per_pixel();
            let mut g_rows = vec![0u8; (w * h) as usize * g_bpp];
            let mut c_rows = vec![0u8; (w * h) as usize * c_bpp];
            for y in 0..h {
                for x in 0..w {
                    let idx = (y * w + x) as usize;
                    let transparent = has_a && x < 7 && y < 7;
                    if six {
                        let v = (((x * 541 + y * 997) % 55000) + 5000) as u16;
                        let a = if transparent { 0u16 } else { 65535u16 };
                        g_rows[idx * g_bpp..idx * g_bpp + 2].copy_from_slice(&v.to_le_bytes());
                        c_rows[idx * c_bpp..idx * c_bpp + 2].copy_from_slice(&v.to_le_bytes());
                        c_rows[idx * c_bpp + 2..idx * c_bpp + 4].copy_from_slice(&v.to_le_bytes());
                        c_rows[idx * c_bpp + 4..idx * c_bpp + 6].copy_from_slice(&v.to_le_bytes());
                        if has_a {
                            g_rows[idx * g_bpp + 2..idx * g_bpp + 4]
                                .copy_from_slice(&a.to_le_bytes());
                            c_rows[idx * c_bpp + 6..idx * c_bpp + 8]
                                .copy_from_slice(&a.to_le_bytes());
                        }
                    } else {
                        let v = ((x * 13 + y * 29) % 210 + 25) as u8;
                        let a = if transparent { 0u8 } else { 255u8 };
                        g_rows[idx * g_bpp] = v;
                        c_rows[idx * c_bpp] = v;
                        c_rows[idx * c_bpp + 1] = v;
                        c_rows[idx * c_bpp + 2] = v;
                        if has_a {
                            g_rows[idx * g_bpp + 1] = a;
                            c_rows[idx * c_bpp + 3] = a;
                        }
                    }
                }
            }
            let g_in = mk(Raster::from_rows(w, h, g_fmt, None, &g_rows).unwrap());
            let c_in = mk(Raster::from_rows(w, h, c_fmt, None, &c_rows).unwrap());

            for amount in [70.0, -55.0] {
                let graph =
                    single_node_graph(Dehaze::ID, 1, json!({ "amount": amount, "radius": 10.0 }))
                        .unwrap();
                let Value::Image(g_out) = render_with(
                    &engine,
                    &graph,
                    g_in.clone(),
                    Default::default(),
                    &NoMonitor,
                )
                .unwrap() else {
                    panic!()
                };
                let Value::Image(c_out) = render_with(
                    &engine,
                    &graph,
                    c_in.clone(),
                    Default::default(),
                    &NoMonitor,
                )
                .unwrap() else {
                    panic!()
                };
                for y in 0..h {
                    for x in 0..w {
                        let gp = g_out.px.pixel(x, y).unwrap();
                        let cp = c_out.px.pixel(x, y).unwrap();
                        if six {
                            assert_eq!(&cp[0..2], &gp[0..2], "{g_fmt:?} amt={amount} ({x},{y}) R");
                            assert_eq!(&cp[2..4], &gp[0..2], "{g_fmt:?} amt={amount} ({x},{y}) G");
                            assert_eq!(&cp[4..6], &gp[0..2], "{g_fmt:?} amt={amount} ({x},{y}) B");
                            if has_a {
                                assert_eq!(&cp[6..8], &gp[2..4], "{g_fmt:?} ({x},{y}) A");
                            }
                        } else {
                            assert_eq!(cp[0], gp[0], "{g_fmt:?} amt={amount} ({x},{y}) R");
                            assert_eq!(cp[1], gp[0], "{g_fmt:?} amt={amount} ({x},{y}) G");
                            assert_eq!(cp[2], gp[0], "{g_fmt:?} amt={amount} ({x},{y}) B");
                            if has_a {
                                assert_eq!(cp[3], gp[1], "{g_fmt:?} ({x},{y}) A");
                            }
                        }
                    }
                }
            }
        }

        let id_a = DehazeParams {
            amount: 0.0,
            radius: 8.0,
        };
        let id_b = DehazeParams {
            amount: 0.0,
            radius: 48.0,
        };
        let non_id = DehazeParams {
            amount: 25.0,
            radius: 16.0,
        };
        assert_eq!(Dehaze::param_change(&id_a, &id_b, &[]), Area::Empty);
        assert_eq!(Dehaze::param_change(&non_id, &non_id, &[]), Area::Empty);
        assert_eq!(Dehaze::param_change(&id_a, &non_id, &[]), Area::All);
    }
}
