//! `mask.fill` v1：マスク領域を指定色で直接塗る（M21 段 2。docs/editing.md §21.3）。
//!
//! - 入力：0 `base: Image`（必須）・1 `mask: Image[Gray8|Gray16]`（必須）。`MetaAccess::Map`（`SpaceMap::Identity`・
//!   `TimeMap::Identity`）。
//! - 恒等時（`opacity_u16 == 0` または `blend == "over" && color[3] == 0`）は `base` の形式をそのまま維持して
//!   ゼロコピー通過する。
//! - `"over"` は `layer.blend` v1 の `blend_normal` と完全一致、`"replace"` は透明下地での黒フリンジを防ぐ
//!   乗算済み重み補間で凍結する（`Numeric::Exact`）。
//! - マスク範囲外または `Tile::Zero` タイルかつ出力形式が `base` と一致するときは O(1) で `base` タイルを共有する。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::pixels::{self, up8};
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, expect_inputs, spec,
};
use crate::ops::layer::blend::{
    blend_normal, copy_base_tile, opacity_u16, read_pixel_at_depth, write_out_pixel,
};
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

/// 塗りの合成方法。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MaskFillBlend {
    /// 通常合成（`layer.blend` v1 と完全一致）。
    #[default]
    Over,
    /// 置き換え（乗算済み重み補間）。
    Replace,
}

fn default_color() -> [u8; 4] {
    [0, 0, 0, 255]
}

fn default_opacity() -> f64 {
    1.0
}

/// `mask.fill` の引数（すべて `Origin::Free`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillParams {
    /// 塗る色 RGBA8（既定 `[0, 0, 0, 255]`）。
    #[serde(default = "default_color")]
    pub color: [u8; 4],
    /// 不透明度（`0.0..=1.0`、既定 `1.0`）。
    #[serde(default = "default_opacity")]
    pub opacity: f64,
    /// 塗りの合成方法（`"over"` / `"replace"`、既定 `"over"`）。
    #[serde(default)]
    pub blend: MaskFillBlend,
}

impl Default for FillParams {
    fn default() -> Self {
        Self {
            color: default_color(),
            opacity: default_opacity(),
            blend: MaskFillBlend::Over,
        }
    }
}

impl OpParams for FillParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "color",
                    ParamKind::Color { alpha: true },
                    Unit::None,
                    json!([0, 0, 0, 255]),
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
                    "blend",
                    ParamKind::Enum {
                        values: &["over", "replace"],
                    },
                    Unit::None,
                    json!("over"),
                ),
            ],
        }
    }
}

/// 選択範囲を塗る。
pub struct MaskFill;

const INPUTS: &[PortSpec] = &[
    PortSpec::required("base", &[ValueKind::Image]),
    PortSpec::required("mask", &[ValueKind::Image]),
];

#[inline]
fn is_identity(p: &FillParams) -> bool {
    opacity_u16(p.opacity) == 0 || (p.blend == MaskFillBlend::Over && p.color[3] == 0)
}

/// 出力の画素形式を決める（docs/editing.md §21.3）。
pub fn out_format(p: &FillParams, base_fmt: PixelFormat) -> PixelFormat {
    if is_identity(p) {
        return base_fmt;
    }
    if base_fmt == PixelFormat::Indexed8 {
        return PixelFormat::Rgba8;
    }
    let is_16 = pixels::is_16(base_fmt);
    let is_gray_color = p.color[0] == p.color[1] && p.color[1] == p.color[2];
    let is_color = !pixels::is_gray(base_fmt) || !is_gray_color;
    let has_alpha = base_fmt.has_alpha() || (p.blend == MaskFillBlend::Replace && p.color[3] < 255);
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

/// `"replace"` の 1 画素凍結式（乗算済み重み補間・docs/editing.md §21.3）。
#[inline]
fn fill_replace(b: [u32; 4], src: [u32; 4], o: u64, m: u64) -> [u32; 4] {
    const D: u64 = 65_535;
    let m_eff = if o == D {
        m
    } else if m == D {
        o
    } else {
        round_div_u64(o * m, D)
    };
    if m_eff == 0 {
        return b;
    }
    let w_s = u64::from(src[3]) * m_eff;
    let w_b = u64::from(b[3]) * (D - m_eff);
    let w_out = w_s + w_b;
    let a_out = round_div_u64(w_out, D) as u32;
    if a_out == 0 {
        return [0, 0, 0, 0];
    }
    [
        round_div_u64(u64::from(src[0]) * w_s + u64::from(b[0]) * w_b, w_out) as u32,
        round_div_u64(u64::from(src[1]) * w_s + u64::from(b[1]) * w_b, w_out) as u32,
        round_div_u64(u64::from(src[2]) * w_s + u64::from(b[2]) * w_b, w_out) as u32,
        a_out,
    ]
}

fn fill_raster(
    base: &Raster,
    mask: &Raster,
    p: &FillParams,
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
    let max: u64 = if out_16 { 65_535 } else { 255 };
    let base_bpp = base.bpp();
    let out_bpp = out_fmt.bytes_per_pixel();
    let base_pal = base.palette().map(|pal| pal.colors.as_slice());
    let mask_fmt = mask.format();
    let mask_bpp = mask.bpp();
    let mask_w = i64::from(mask.width());
    let mask_h = i64::from(mask.height());
    let o = opacity_u16(p.opacity);
    let src_color = if out_16 {
        [
            up8(u32::from(p.color[0])),
            up8(u32::from(p.color[1])),
            up8(u32::from(p.color[2])),
            up8(u32::from(p.color[3])),
        ]
    } else {
        [
            u32::from(p.color[0]),
            u32::from(p.color[1]),
            u32::from(p.color[2]),
            u32::from(p.color[3]),
        ]
    };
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
                    let out = if m == 0 {
                        b
                    } else {
                        match p.blend {
                            MaskFillBlend::Over => blend_normal(b, src_color, o, m, max),
                            MaskFillBlend::Replace => fill_replace(b, src_color, o, m),
                        }
                    };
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

impl Op for MaskFill {
    const ID: &'static str = "mask.fill";
    const VERSION: u16 = 1;
    type Params = FillParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Map,
        }
    }

    fn infer(p: &FillParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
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
        p: &FillParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let base_img = image_of(inputs[0], Self::ID)?;
        let mask_img = image_of(inputs[1], Self::ID)?;
        let px = fill_raster(&base_img.px, &mask_img.px, p, None, None, cx.mon)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: base_img.meta.clone(),
        }))))
    }

    const REGION: bool = true;

    fn reach(_p: &FillParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn reach_for(p: &FillParams, inputs: &[Shape], port: usize) -> Reach {
        match port {
            0 => Reach::Same,
            1 => mask_port_reach(is_identity(p), inputs),
            _ => Reach::Global,
        }
    }

    fn effect(p: &FillParams, inputs: &[Shape]) -> Area {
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

    fn param_change(old: &FillParams, new: &FillParams, inputs: &[Shape]) -> Area {
        if let Some(Shape::Image { fmt, .. }) = inputs.first()
            && out_format(old, *fmt) != out_format(new, *fmt)
        {
            return Area::All;
        }
        if is_identity(old) && is_identity(new) {
            return Area::Empty;
        }
        if old.color == new.color
            && old.blend == new.blend
            && opacity_u16(old.opacity) == opacity_u16(new.opacity)
        {
            return Area::Empty;
        }
        mask_active_area(inputs)
    }

    fn apply_region(
        p: &FillParams,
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
            let px = fill_raster(&base_img.px, &mask_img.px, p, Some(&pick), prev, cx.mon)?;
            Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: base_img.meta.clone(),
            }))))
        })())
    }

    fn preview(_p: &FillParams) -> Preview {
        Preview::Scaled
    }

    fn examples() -> Vec<Example<FillParams>> {
        vec![
            Example {
                name: "over-rgba8-gray8-mask",
                params: FillParams {
                    color: [220, 60, 40, 200],
                    opacity: 0.8,
                    blend: MaskFillBlend::Over,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 24,
                        h: 20,
                        fmt: PixelFormat::Rgba8,
                        seed: 361,
                    },
                    InputGen::Noise {
                        w: 24,
                        h: 20,
                        fmt: PixelFormat::Gray8,
                        seed: 364,
                    },
                ],
            },
            Example {
                name: "replace-transparent-base-no-fringe",
                params: FillParams {
                    color: [255, 100, 20, 255],
                    opacity: 1.0,
                    blend: MaskFillBlend::Replace,
                },
                inputs: vec![
                    InputGen::Sprite {
                        w: 24,
                        h: 20,
                        rect: crate::geom::IRect::new(6, 5, 10, 8),
                    },
                    InputGen::Noise {
                        w: 24,
                        h: 20,
                        fmt: PixelFormat::Gray8,
                        seed: 365,
                    },
                ],
            },
            Example {
                name: "replace-gray8-promote-rgba8",
                params: FillParams {
                    color: [40, 180, 240, 128],
                    opacity: 1.0,
                    blend: MaskFillBlend::Replace,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 24,
                        h: 20,
                        fmt: PixelFormat::Gray8,
                        seed: 362,
                    },
                    InputGen::Noise {
                        w: 16,
                        h: 16,
                        fmt: PixelFormat::Gray16,
                        seed: 366,
                    },
                ],
            },
            Example {
                name: "identity-zero-opacity-preserves-indexed8",
                params: FillParams {
                    color: [255, 0, 0, 255],
                    opacity: 0.0,
                    blend: MaskFillBlend::Replace,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 20,
                        h: 16,
                        fmt: PixelFormat::Indexed8,
                        seed: 363,
                    },
                    InputGen::Noise {
                        w: 20,
                        h: 16,
                        fmt: PixelFormat::Gray8,
                        seed: 367,
                    },
                ],
            },
        ]
    }
}
