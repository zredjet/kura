//! `mask.erase` v1：マスク領域のアルファを削って消す（M21 段 2。docs/editing.md §21.3）。
//!
//! - 入力：0 `base: Image`（必須）・1 `mask: Image[Gray8|Gray16]`（必須）。`MetaAccess::Map`（`SpaceMap::Identity`・
//!   `TimeMap::Identity`）。
//! - 恒等時（`opacity_u16 == 0`）は `base` の形式を維持してゼロコピー通過。
//! - 非恒等時は不透明形式を自動でアルファ付きへ昇格する（`Rgb8/Indexed8 → Rgba8`、`Rgb16 → Rgba16`、
//!   `Gray8 → GrayA8`、`Gray16 → GrayA16`）。
//! - 凍結整数式（`Numeric::Exact`）：`m_eff = round_div(o·m, 65535)`、`a_out = round_div(a_in·(65535 - m_eff), 65535)`。
//!   新たに完全消去された画素（`a_in > 0 && a_out == 0`）は `[0, 0, 0, 0]` として疎な `Tile::Zero` 性を保ち、
//!   元から `a_in == 0` や `m_eff == 0` の画素は元の RGB を保持する。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::pixels;
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, expect_inputs, spec,
};
use crate::ops::layer::blend::{copy_base_tile, opacity_u16, read_pixel_at_depth, write_out_pixel};
use crate::ops::mask::{
    base_zero_stays_zero, expect_mask_shape, mask_active_area, mask_port_reach, read_mask_u16,
    round_div_u64,
};
use crate::ops::util::{bad_input, bad_param, image_of};
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, Tiles, base_image, pick_of};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, PixelFormat, Raster, TileChoice, Value};

fn default_opacity() -> f64 {
    1.0
}

/// `mask.erase` の引数（すべて `Origin::Free`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EraseParams {
    /// 消去の強さ（`0.0..=1.0`、既定 `1.0`）。
    #[serde(default = "default_opacity")]
    pub opacity: f64,
}

impl Default for EraseParams {
    fn default() -> Self {
        Self {
            opacity: default_opacity(),
        }
    }
}

impl OpParams for EraseParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "opacity",
                ParamKind::Float {
                    min: 0.0,
                    max: 1.0,
                    step: 0.01,
                },
                Unit::None,
                json!(1.0),
            )],
        }
    }
}

/// 選択範囲を消す。
pub struct MaskErase;

const INPUTS: &[PortSpec] = &[
    PortSpec::required("base", &[ValueKind::Image]),
    PortSpec::required("mask", &[ValueKind::Image]),
];

#[inline]
fn is_identity(p: &EraseParams) -> bool {
    opacity_u16(p.opacity) == 0
}

/// 出力の画素形式を決める（docs/editing.md §21.3：非恒等時は不透明をアルファ付きへ自動昇格）。
pub fn out_format(p: &EraseParams, base_fmt: PixelFormat) -> PixelFormat {
    if is_identity(p) {
        return base_fmt;
    }
    match base_fmt {
        PixelFormat::Gray8 | PixelFormat::GrayA8 => PixelFormat::GrayA8,
        PixelFormat::Gray16 | PixelFormat::GrayA16 => PixelFormat::GrayA16,
        PixelFormat::Rgb8 | PixelFormat::Rgba8 | PixelFormat::Indexed8 => PixelFormat::Rgba8,
        PixelFormat::Rgb16 | PixelFormat::Rgba16 => PixelFormat::Rgba16,
    }
}

#[inline]
fn erase_pixel(b: [u32; 4], o: u64, m: u64) -> [u32; 4] {
    const D: u64 = 65_535;
    let m_eff = if o == D {
        m
    } else if m == D {
        o
    } else {
        round_div_u64(o * m, D)
    };
    if m_eff == 0 || b[3] == 0 {
        return b;
    }
    let a_out = round_div_u64(u64::from(b[3]) * (D - m_eff), D) as u32;
    if a_out == 0 {
        [0, 0, 0, 0]
    } else {
        [b[0], b[1], b[2], a_out]
    }
}

fn erase_raster(
    base: &Raster,
    mask: &Raster,
    p: &EraseParams,
    pick: Option<&Tiles>,
    prev_px: Option<&Raster>,
    mon: &dyn Monitor,
) -> Result<Raster, EngineError> {
    if is_identity(p) {
        return match pick {
            None => Ok(base.clone()),
            Some(tiles) => Raster::splice(base, tiles, prev_px),
        };
    }

    let base_fmt = base.format();
    let out_fmt = out_format(p, base_fmt);
    let out_16 = pixels::is_16(out_fmt);
    let base_bpp = base.bpp();
    let out_bpp = out_fmt.bytes_per_pixel();
    let base_pal = base.palette().map(|pal| pal.colors.as_slice());
    let mask_fmt = mask.format();
    let mask_bpp = mask.bpp();
    let mask_w = i64::from(mask.width());
    let mask_h = i64::from(mask.height());
    let o = opacity_u16(p.opacity);
    let same_fmt = out_fmt == base_fmt;
    let share = same_fmt.then_some(base);
    let zero_stays_zero = base_zero_stays_zero(base, out_fmt);

    Raster::from_tile_choices(
        base.width(),
        base.height(),
        out_fmt,
        None,
        mon,
        pick,
        prev_px,
        share,
        |tx, ty, rect| {
            let outside_mask =
                tx >= mask.tiles_x() || ty >= mask.tiles_y() || mask.is_zero_tile(tx, ty);
            if outside_mask {
                if same_fmt {
                    return Ok(TileChoice::Share);
                }
                if zero_stays_zero && base.is_zero_tile(tx, ty) {
                    return Ok(TileChoice::Zero);
                }
                let tw = rect.w as usize;
                let th = rect.h as usize;
                let mut buf = alloc_zeroed(tw * th * out_bpp)?;
                copy_base_tile(base_fmt, base_pal, base.tile(tx, ty), out_fmt, &mut buf)?;
                return Ok(TileChoice::Data(buf));
            }
            if zero_stays_zero && base.is_zero_tile(tx, ty) {
                return Ok(TileChoice::Zero);
            }

            let tw = rect.w as usize;
            let th = rect.h as usize;
            let mut buf = alloc_zeroed(tw * th * out_bpp)?;
            let base_tile = base.tile(tx, ty);
            let mask_tile = mask.tile(tx, ty);
            let mtr = mask.tile_rect(tx, ty);
            let mtw = mtr.w as usize;
            let ix_end = rect.right().min(mask_w);
            let iy_end = rect.bottom().min(mask_h);
            let active_w = (ix_end - rect.x).max(0) as usize;
            let active_h = (iy_end - rect.y).max(0) as usize;

            for ly in 0..th {
                let b_row = &base_tile[ly * tw * base_bpp..(ly + 1) * tw * base_bpp];
                let d_row = &mut buf[ly * tw * out_bpp..(ly + 1) * tw * out_bpp];
                if ly >= active_h {
                    copy_base_tile(base_fmt, base_pal, b_row, out_fmt, d_row)?;
                    continue;
                }
                let m_row = &mask_tile[ly * mtw * mask_bpp..(ly + 1) * mtw * mask_bpp];
                for lx in 0..active_w {
                    let b = read_pixel_at_depth(
                        base_fmt,
                        base_pal,
                        &b_row[lx * base_bpp..(lx + 1) * base_bpp],
                        out_16,
                    )?;
                    let m = read_mask_u16(mask_fmt, &m_row[lx * mask_bpp..(lx + 1) * mask_bpp]);
                    let out = if m == 0 { b } else { erase_pixel(b, o, m) };
                    write_out_pixel(out_fmt, out, &mut d_row[lx * out_bpp..(lx + 1) * out_bpp]);
                }
                if active_w < tw {
                    copy_base_tile(
                        base_fmt,
                        base_pal,
                        &b_row[active_w * base_bpp..],
                        out_fmt,
                        &mut d_row[active_w * out_bpp..],
                    )?;
                }
            }
            Ok(TileChoice::Data(buf))
        },
    )
}

impl Op for MaskErase {
    const ID: &'static str = "mask.erase";
    const VERSION: u16 = 1;
    type Params = EraseParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Map,
        }
    }

    fn infer(p: &EraseParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        if !p.opacity.is_finite() || !(0.0..=1.0).contains(&p.opacity) {
            return Err(bad_param("opacity", "不透明度は 0〜1 の範囲で指定します"));
        }
        let Shape::Image {
            w,
            h,
            fmt: base_fmt,
        } = inputs[0]
        else {
            return Err(bad_input("base は画像にしてください"));
        };
        expect_mask_shape(inputs[1], "mask")?;
        let fmt = out_format(p, base_fmt);
        let cost = if is_identity(p) {
            1
        } else {
            w.max().saturating_mul(h.max()).max(1)
        };
        Ok(Inferred {
            shape: Shape::Image { w, h, fmt },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost,
        })
    }

    fn apply(
        p: &EraseParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let base_img = image_of(inputs[0], Self::ID)?;
        let mask_img = image_of(inputs[1], Self::ID)?;
        let px = erase_raster(&base_img.px, &mask_img.px, p, None, None, cx.mon)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: base_img.meta.clone(),
        }))))
    }

    const REGION: bool = true;

    fn reach(_p: &EraseParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn reach_for(p: &EraseParams, inputs: &[Shape], port: usize) -> Reach {
        match port {
            0 => Reach::Same,
            1 => mask_port_reach(is_identity(p), inputs),
            _ => Reach::Global,
        }
    }

    fn effect(p: &EraseParams, inputs: &[Shape]) -> Area {
        if is_identity(p) {
            return Area::Empty;
        }
        if let Some(Shape::Image { fmt, .. }) = inputs.first()
            && out_format(p, *fmt) != *fmt
        {
            return Area::All;
        }
        mask_active_area(inputs)
    }

    fn param_change(old: &EraseParams, new: &EraseParams, inputs: &[Shape]) -> Area {
        if let Some(Shape::Image { fmt, .. }) = inputs.first()
            && out_format(old, *fmt) != out_format(new, *fmt)
        {
            return Area::All;
        }
        if opacity_u16(old.opacity) == opacity_u16(new.opacity) {
            return Area::Empty;
        }
        mask_active_area(inputs)
    }

    fn apply_region(
        p: &EraseParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some((|| {
            cx.check()?;
            let base_img = image_of(inputs[0], Self::ID)?;
            let mask_img = image_of(inputs[1], Self::ID)?;
            let pick = pick_of(tiles, 0, base_img.px.width(), base_img.px.height());
            let prev = base_image(base)?;
            let px = erase_raster(&base_img.px, &mask_img.px, p, Some(&pick), prev, cx.mon)?;
            Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: base_img.meta.clone(),
            }))))
        })())
    }

    fn preview(_p: &EraseParams) -> Preview {
        Preview::Scaled
    }

    fn examples() -> Vec<Example<EraseParams>> {
        vec![
            Example {
                name: "rgb8-auto-promote-rgba8",
                params: EraseParams { opacity: 1.0 },
                inputs: vec![
                    InputGen::Noise {
                        w: 24,
                        h: 20,
                        fmt: PixelFormat::Rgb8,
                        seed: 371,
                    },
                    InputGen::Noise {
                        w: 24,
                        h: 20,
                        fmt: PixelFormat::Gray8,
                        seed: 374,
                    },
                ],
            },
            Example {
                name: "rgba16-partial-opacity-gray16-mask",
                params: EraseParams { opacity: 0.5 },
                inputs: vec![
                    InputGen::Noise {
                        w: 24,
                        h: 20,
                        fmt: PixelFormat::Rgba16,
                        seed: 372,
                    },
                    InputGen::Noise {
                        w: 16,
                        h: 16,
                        fmt: PixelFormat::Gray16,
                        seed: 375,
                    },
                ],
            },
            Example {
                name: "identity-zero-opacity-preserves-rgb8",
                params: EraseParams { opacity: 0.0 },
                inputs: vec![
                    InputGen::Noise {
                        w: 20,
                        h: 16,
                        fmt: PixelFormat::Rgb8,
                        seed: 373,
                    },
                    InputGen::Noise {
                        w: 20,
                        h: 16,
                        fmt: PixelFormat::Gray8,
                        seed: 376,
                    },
                ],
            },
        ]
    }
}
