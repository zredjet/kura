//! `mask.combine` v1：2 つのマスク（`Gray8` / `Gray16`）を組み合わせる（M21 段 1。docs/editing.md §21.2）。
//!
//! - 出力の大きさは `a` 基準（`b` の範囲外は `0`）、形式は片方が `Gray16` なら `Gray16`（8→16 は `× 257`）。
//! - 凍結整数式（`Numeric::Exact`）：
//!   - `"add"`：`min(M, a + b)`
//!   - `"subtract"`：`a.saturating_sub(b)`
//!   - `"intersect"`：`round_div(a * b, M)`
//! - 疎な `Tile::Zero`・同形式タイルは O(1) でゼロまたは `Arc` 共有する。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::geom::IRect;
use crate::mapping::{IntAffine, SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, expect_inputs, spec,
};
use crate::ops::mask::{expect_mask_shape, round_div_u64};
use crate::ops::util::image_of;
use crate::render::preview::Preview;
use crate::render::region::{FrameTiles, Reach, Tiles, base_image, exact_image_size, pick_of};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, ImageMeta, PixelFormat, Raster, TileChoice, Value};

/// マスクの組み合わせ方。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CombineMode {
    #[default]
    Add,
    Subtract,
    Intersect,
}

/// 引数。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CombineParams {
    /// 組み合わせ方（既定 `"add"`）。
    #[serde(default)]
    pub mode: CombineMode,
}

impl OpParams for CombineParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "mode",
                ParamKind::Enum {
                    values: &["add", "subtract", "intersect"],
                },
                Unit::None,
                json!("add"),
            )],
        }
    }
}

/// 2 つのマスクを組み合わせる。
pub struct MaskCombine;

const INPUTS: &[PortSpec] = &[
    PortSpec::required("a", &[ValueKind::Image]),
    PortSpec::required("b", &[ValueKind::Image]),
];

fn out_format(a: PixelFormat, b: PixelFormat) -> PixelFormat {
    if a == PixelFormat::Gray16 || b == PixelFormat::Gray16 {
        PixelFormat::Gray16
    } else {
        PixelFormat::Gray8
    }
}

#[inline]
fn read_mask_val(tile: &[u8], idx: usize, src_is_16: bool, dst_is_16: bool) -> u32 {
    if src_is_16 {
        u32::from(u16::from_le_bytes([tile[idx * 2], tile[idx * 2 + 1]]))
    } else if dst_is_16 {
        u32::from(tile[idx]) * 257
    } else {
        u32::from(tile[idx])
    }
}

#[inline]
fn write_mask_val(buf: &mut [u8], idx: usize, val: u32, dst_is_16: bool) {
    if dst_is_16 {
        let bytes = (val as u16).to_le_bytes();
        buf[idx * 2] = bytes[0];
        buf[idx * 2 + 1] = bytes[1];
    } else {
        buf[idx] = val as u8;
    }
}

fn combine_rasters(
    mode: CombineMode,
    a: &Raster,
    b: &Raster,
    mon: &dyn Monitor,
    pick: Option<&Tiles>,
    prev_base: Option<&Raster>,
) -> Result<Raster, EngineError> {
    let aw = a.width();
    let ah = a.height();
    let bw = b.width();
    let bh = b.height();
    let a_fmt = a.format();
    let b_fmt = b.format();
    let dst_fmt = out_format(a_fmt, b_fmt);
    let dst_16 = dst_fmt == PixelFormat::Gray16;
    let a_16 = a_fmt == PixelFormat::Gray16;
    let b_16 = b_fmt == PixelFormat::Gray16;
    let a_same = a_fmt == dst_fmt;
    let b_same = b_fmt == dst_fmt;
    let max_val: u64 = if dst_16 { 65_535 } else { 255 };
    let dst_bpp = dst_fmt.bytes_per_pixel();
    let share_a = a_same.then_some(a);

    Raster::from_tile_choices(
        aw,
        ah,
        dst_fmt,
        None,
        mon,
        pick,
        prev_base,
        share_a,
        |tx: u32, ty: u32, rect: IRect| -> Result<TileChoice, EngineError> {
            let b_outside = rect.x >= i64::from(bw) || rect.y >= i64::from(bh);
            let b_zero = b_outside || b.is_zero_tile(tx, ty);

            if b_zero {
                return match mode {
                    CombineMode::Intersect => Ok(TileChoice::Zero),
                    CombineMode::Add | CombineMode::Subtract => {
                        if a_same {
                            Ok(TileChoice::Share)
                        } else if a.is_zero_tile(tx, ty) {
                            Ok(TileChoice::Zero)
                        } else {
                            let at = a.tile(tx, ty);
                            let px_n = rect.w as usize * rect.h as usize;
                            let mut buf = alloc_zeroed(px_n * dst_bpp)?;
                            for i in 0..px_n {
                                let v = read_mask_val(at, i, a_16, dst_16);
                                write_mask_val(&mut buf, i, v, dst_16);
                            }
                            Ok(TileChoice::Data(buf))
                        }
                    }
                };
            }

            if a.is_zero_tile(tx, ty) {
                return match mode {
                    CombineMode::Subtract | CombineMode::Intersect => Ok(TileChoice::Zero),
                    CombineMode::Add => {
                        let b_tr = b.tile_rect(tx, ty);
                        if b_same && b_tr == rect {
                            return Ok(TileChoice::ShareTile(b.share_tile(tx, ty)?));
                        }
                        let bt = b.tile(tx, ty);
                        let tw = rect.w as usize;
                        let th = rect.h as usize;
                        let ov_w = b_tr.w.min(rect.w) as usize;
                        let ov_h = b_tr.h.min(rect.h) as usize;
                        let bw_tile = b_tr.w as usize;
                        let mut buf = alloc_zeroed(tw * th * dst_bpp)?;
                        for y in 0..ov_h {
                            for x in 0..ov_w {
                                let v = read_mask_val(bt, y * bw_tile + x, b_16, dst_16);
                                write_mask_val(&mut buf, y * tw + x, v, dst_16);
                            }
                        }
                        Ok(TileChoice::Data(buf))
                    }
                };
            }

            let at = a.tile(tx, ty);
            let bt = b.tile(tx, ty);
            let b_tr = b.tile_rect(tx, ty);
            let tw = rect.w as usize;
            let th = rect.h as usize;
            let ov_w = b_tr.w.min(rect.w) as usize;
            let ov_h = b_tr.h.min(rect.h) as usize;
            let bw_tile = b_tr.w as usize;
            let mut buf = alloc_zeroed(tw * th * dst_bpp)?;

            for y in 0..th {
                let row_a = y * tw;
                if y < ov_h {
                    let row_b = y * bw_tile;
                    for x in 0..ov_w {
                        let va = read_mask_val(at, row_a + x, a_16, dst_16);
                        let vb = read_mask_val(bt, row_b + x, b_16, dst_16);
                        let out = match mode {
                            CombineMode::Add => va.saturating_add(vb).min(max_val as u32),
                            CombineMode::Subtract => va.saturating_sub(vb),
                            CombineMode::Intersect => {
                                round_div_u64(u64::from(va) * u64::from(vb), max_val) as u32
                            }
                        };
                        write_mask_val(&mut buf, row_a + x, out, dst_16);
                    }
                    if mode != CombineMode::Intersect {
                        for x in ov_w..tw {
                            let va = read_mask_val(at, row_a + x, a_16, dst_16);
                            write_mask_val(&mut buf, row_a + x, va, dst_16);
                        }
                    }
                } else if mode != CombineMode::Intersect {
                    for x in 0..tw {
                        let va = read_mask_val(at, row_a + x, a_16, dst_16);
                        write_mask_val(&mut buf, row_a + x, va, dst_16);
                    }
                }
            }
            Ok(TileChoice::Data(buf))
        },
    )
}

impl Op for MaskCombine {
    const ID: &'static str = "mask.combine";
    const VERSION: u16 = 1;
    type Params = CombineParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Write,
        }
    }

    fn infer(_p: &CombineParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let a_fmt = expect_mask_shape(inputs[0], "a")?;
        let b_fmt = expect_mask_shape(inputs[1], "b")?;
        let Shape::Image { w, h, .. } = inputs[0] else {
            return Err(Issues::none());
        };
        Ok(Inferred {
            shape: Shape::Image {
                w,
                h,
                fmt: out_format(a_fmt, b_fmt),
            },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: w.max().saturating_mul(h.max()).max(1),
        })
    }

    fn apply(
        p: &CombineParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let a = image_of(inputs[0], Self::ID)?;
        let b = image_of(inputs[1], Self::ID)?;
        let px = combine_rasters(p.mode, &a.px, &b.px, cx.mon, None, None)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }))))
    }

    const REGION: bool = true;

    fn reach(_p: &CombineParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn reach_for(_p: &CombineParams, inputs: &[Shape], port: usize) -> Reach {
        match port {
            0 => Reach::Same,
            1 => match (
                inputs.first().and_then(exact_image_size),
                inputs.get(1).and_then(exact_image_size),
            ) {
                (Some(a_size), Some(b_size)) => Reach::Affine {
                    m: IntAffine::translate(0, 0),
                    in_size: b_size,
                    out_size: a_size,
                },
                _ => Reach::Same,
            },
            _ => Reach::Global,
        }
    }

    fn apply_region(
        p: &CombineParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some((|| {
            cx.check()?;
            let a = image_of(inputs[0], Self::ID)?;
            let b = image_of(inputs[1], Self::ID)?;
            let pick = pick_of(tiles, 0, a.px.width(), a.px.height());
            let prev = base_image(base)?;
            let px = combine_rasters(p.mode, &a.px, &b.px, cx.mon, Some(&pick), prev)?;
            Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))))
        })())
    }

    fn preview(_p: &CombineParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &CombineParams,
        _level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> CombineParams {
        p.clone()
    }

    fn examples() -> Vec<Example<CombineParams>> {
        vec![
            Example {
                name: "add-gray8-across-tiles",
                params: CombineParams {
                    mode: CombineMode::Add,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 300,
                        h: 270,
                        fmt: PixelFormat::Gray8,
                        seed: 321,
                    },
                    InputGen::Noise {
                        w: 300,
                        h: 270,
                        fmt: PixelFormat::Gray8,
                        seed: 322,
                    },
                ],
            },
            Example {
                name: "subtract-gray8-gray16-diff-size",
                params: CombineParams {
                    mode: CombineMode::Subtract,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 40,
                        h: 32,
                        fmt: PixelFormat::Gray8,
                        seed: 323,
                    },
                    InputGen::Noise {
                        w: 24,
                        h: 20,
                        fmt: PixelFormat::Gray16,
                        seed: 324,
                    },
                ],
            },
            Example {
                name: "intersect-gray16",
                params: CombineParams {
                    mode: CombineMode::Intersect,
                },
                inputs: vec![
                    InputGen::Noise {
                        w: 32,
                        h: 28,
                        fmt: PixelFormat::Gray16,
                        seed: 325,
                    },
                    InputGen::Noise {
                        w: 48,
                        h: 36,
                        fmt: PixelFormat::Gray16,
                        seed: 326,
                    },
                ],
            },
        ]
    }
}
