//! `mask.color_range` v1：色域選択マスクを生成する（M21 段 2。docs/editing.md §21.3）。
//!
//! - 全引数が `Origin::Free` であり、異サイズの複数画像への一括レシピ適用がそのまま機能する。
//! - 完全透明（`a == 0`）の画素は常にマスク値 `0`。
//! - 凍結整数式（`Numeric::Exact`）：RGB ユークリッド距離 `d = isqrt(dr² + dg² + db²)`（16bit 入力は基準色・
//!   `tolerance`・`softness` を `× 257`）、`d ≤ T` で `M`、`d ≥ T + S` で `0`、中間は `round_div((T + S - d)·M, S)`。
//! - 非一致タイルは自動で `Tile::Zero` 化する。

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
use crate::ops::mask::{MaskFormat, round_div_u64};
use crate::ops::util::{bad_input, image_of};
use crate::render::preview::Preview;
use crate::render::region::{FrameTiles, Reach, Tiles, base_image, pick_of};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, ImageMeta, PixelFormat, Raster, TileChoice, Value};

fn default_color() -> [u8; 3] {
    [0, 128, 255]
}

fn default_tolerance() -> u8 {
    32
}

fn default_softness() -> u8 {
    16
}

/// `mask.color_range` の引数（すべて `Origin::Free`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColorRangeParams {
    /// 基準色 RGB8（既定 `[0, 128, 255]`）。
    #[serde(default = "default_color")]
    pub color: [u8; 3],
    /// 完全選択の許容距離（`0..=255`、既定 `32`）。
    #[serde(default = "default_tolerance")]
    pub tolerance: u8,
    /// 境界の滑らかさ幅（`0..=255`、既定 `16`）。
    #[serde(default = "default_softness")]
    pub softness: u8,
    /// 出力マスクの深さ（`"gray8"` / `"gray16"`、既定 `"gray8"`）。
    #[serde(default)]
    pub format: MaskFormat,
}

impl Default for ColorRangeParams {
    fn default() -> Self {
        Self {
            color: default_color(),
            tolerance: default_tolerance(),
            softness: default_softness(),
            format: MaskFormat::Gray8,
        }
    }
}

impl OpParams for ColorRangeParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "color",
                    ParamKind::Color { alpha: false },
                    Unit::None,
                    json!([0, 128, 255]),
                ),
                spec(
                    "tolerance",
                    ParamKind::Int {
                        min: 0,
                        max: 255,
                        step: 1,
                    },
                    Unit::None,
                    json!(32),
                ),
                spec(
                    "softness",
                    ParamKind::Int {
                        min: 0,
                        max: 255,
                        step: 1,
                    },
                    Unit::None,
                    json!(16),
                ),
                spec(
                    "format",
                    ParamKind::Enum {
                        values: &["gray8", "gray16"],
                    },
                    Unit::None,
                    json!("gray8"),
                )
                .advanced(),
            ],
        }
    }
}

/// 色域選択マスク生成。
pub struct MaskColorRange;

const INPUTS: &[PortSpec] = &[PortSpec::required("image", &[ValueKind::Image])];

#[inline]
fn eval_distance(d: u64, tol: u64, soft: u64, max_val: u64) -> u32 {
    if d <= tol {
        max_val as u32
    } else if soft == 0 || d >= tol + soft {
        0
    } else {
        round_div_u64((tol + soft - d) * max_val, soft) as u32
    }
}

#[inline]
fn eval_pixel_8(rgba: [u8; 4], target: [u8; 3], tol: u64, soft: u64, max_val: u64) -> u32 {
    if rgba[3] == 0 {
        return 0;
    }
    let dr = u64::from(rgba[0].abs_diff(target[0]));
    let dg = u64::from(rgba[1].abs_diff(target[1]));
    let db = u64::from(rgba[2].abs_diff(target[2]));
    let d = (dr * dr + dg * dg + db * db).isqrt();
    eval_distance(d, tol, soft, max_val)
}

#[inline]
fn eval_pixel_16(rgba: [u16; 4], target16: [u64; 3], tol16: u64, soft16: u64, max_val: u64) -> u32 {
    if rgba[3] == 0 {
        return 0;
    }
    let dr = u64::from(rgba[0]).abs_diff(target16[0]);
    let dg = u64::from(rgba[1]).abs_diff(target16[1]);
    let db = u64::from(rgba[2]).abs_diff(target16[2]);
    let d = (dr * dr + dg * dg + db * db).isqrt();
    eval_distance(d, tol16, soft16, max_val)
}

#[inline]
fn u16_le(px: &[u8], ch: usize) -> u16 {
    u16::from_le_bytes([px[ch * 2], px[ch * 2 + 1]])
}

#[inline]
fn write_mask(buf: &mut [u8], idx: usize, v: u32, out_16: bool) {
    if out_16 {
        let bytes = (v as u16).to_le_bytes();
        buf[idx * 2] = bytes[0];
        buf[idx * 2 + 1] = bytes[1];
    } else {
        buf[idx] = v as u8;
    }
}

/// 入力の「全バイト 0 画素」がマスク値 0 になるか（`Tile::Zero` の O(1) 短絡判定）。
fn zero_tile_yields_zero(src: &Raster, p: &ColorRangeParams, max_val: u64) -> bool {
    let fmt = src.format();
    match fmt {
        PixelFormat::Rgba8 | PixelFormat::Rgba16 | PixelFormat::GrayA8 | PixelFormat::GrayA16 => {
            true
        }
        PixelFormat::Indexed8 => src
            .palette()
            .and_then(|pal| pal.colors.first())
            .is_some_and(|&c| {
                eval_pixel_8(
                    c,
                    p.color,
                    u64::from(p.tolerance),
                    u64::from(p.softness),
                    max_val,
                ) == 0
            }),
        PixelFormat::Gray8 | PixelFormat::Rgb8 => {
            eval_pixel_8(
                [0, 0, 0, 255],
                p.color,
                u64::from(p.tolerance),
                u64::from(p.softness),
                max_val,
            ) == 0
        }
        PixelFormat::Gray16 | PixelFormat::Rgb16 => {
            let target16 = [
                u64::from(p.color[0]) * 257,
                u64::from(p.color[1]) * 257,
                u64::from(p.color[2]) * 257,
            ];
            eval_pixel_16(
                [0, 0, 0, 65_535],
                target16,
                u64::from(p.tolerance) * 257,
                u64::from(p.softness) * 257,
                max_val,
            ) == 0
        }
    }
}

fn render_color_range(
    src: &Raster,
    p: &ColorRangeParams,
    pick: Option<&Tiles>,
    prev_base: Option<&Raster>,
    mon: &dyn Monitor,
) -> Result<Raster, EngineError> {
    let in_fmt = src.format();
    let in_bpp = src.bpp();
    let in_16 = pixels::is_16(in_fmt);
    let palette = src.palette().map(|pal| pal.colors.as_slice());
    let out_fmt = p.format.pixel_format();
    let out_16 = out_fmt == PixelFormat::Gray16;
    let out_bpp = if out_16 { 2 } else { 1 };
    let max_val: u64 = if out_16 { 65_535 } else { 255 };

    let target8 = p.color;
    let tol8 = u64::from(p.tolerance);
    let soft8 = u64::from(p.softness);
    let target16 = [
        u64::from(p.color[0]) * 257,
        u64::from(p.color[1]) * 257,
        u64::from(p.color[2]) * 257,
    ];
    let tol16 = tol8 * 257;
    let soft16 = soft8 * 257;
    let zero_short = zero_tile_yields_zero(src, p, max_val);

    Raster::from_tile_choices(
        src.width(),
        src.height(),
        out_fmt,
        None,
        mon,
        pick,
        prev_base,
        None,
        |tx, ty, rect| {
            if zero_short && src.is_zero_tile(tx, ty) {
                return Ok(TileChoice::Zero);
            }
            let src_tile = src.tile(tx, ty);
            let n = rect.w as usize * rect.h as usize;
            let mut buf = alloc_zeroed(n * out_bpp)?;
            let mut any_nonzero = false;
            if in_16 {
                for (i, px) in src_tile.chunks_exact(in_bpp).enumerate() {
                    let rgba = match in_fmt {
                        PixelFormat::Gray16 => {
                            let y = u16_le(px, 0);
                            [y, y, y, 65_535]
                        }
                        PixelFormat::GrayA16 => {
                            let y = u16_le(px, 0);
                            [y, y, y, u16_le(px, 1)]
                        }
                        PixelFormat::Rgb16 => [u16_le(px, 0), u16_le(px, 1), u16_le(px, 2), 65_535],
                        PixelFormat::Rgba16 => {
                            [u16_le(px, 0), u16_le(px, 1), u16_le(px, 2), u16_le(px, 3)]
                        }
                        _ => [0, 0, 0, 0],
                    };
                    let v = eval_pixel_16(rgba, target16, tol16, soft16, max_val);
                    if v != 0 {
                        any_nonzero = true;
                        write_mask(&mut buf, i, v, out_16);
                    }
                }
            } else {
                for (i, px) in src_tile.chunks_exact(in_bpp).enumerate() {
                    let rgba = match in_fmt {
                        PixelFormat::Gray8 => [px[0], px[0], px[0], 255],
                        PixelFormat::GrayA8 => [px[0], px[0], px[0], px[1]],
                        PixelFormat::Rgb8 => [px[0], px[1], px[2], 255],
                        PixelFormat::Rgba8 => [px[0], px[1], px[2], px[3]],
                        PixelFormat::Indexed8 => {
                            let &entry = palette
                                .and_then(|pal| pal.get(usize::from(px[0])))
                                .ok_or_else(|| {
                                    EngineError::Internal(
                                        "パレットにない番号の画素があります".into(),
                                    )
                                })?;
                            entry
                        }
                        _ => [0, 0, 0, 0],
                    };
                    let v = eval_pixel_8(rgba, target8, tol8, soft8, max_val);
                    if v != 0 {
                        any_nonzero = true;
                        write_mask(&mut buf, i, v, out_16);
                    }
                }
            }
            if !any_nonzero {
                Ok(TileChoice::Zero)
            } else {
                Ok(TileChoice::Data(buf))
            }
        },
    )
}

impl Op for MaskColorRange {
    const ID: &'static str = "mask.color_range";
    const VERSION: u16 = 1;
    type Params = ColorRangeParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Write,
        }
    }

    fn infer(
        p: &ColorRangeParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Shape::Image { w, h, .. } = inputs[0] else {
            return Err(bad_input("image は画像にしてください"));
        };
        Ok(Inferred {
            shape: Shape::Image {
                w,
                h,
                fmt: p.format.pixel_format(),
            },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: w.max().saturating_mul(h.max()).max(1),
        })
    }

    fn apply(
        p: &ColorRangeParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let img = image_of(inputs[0], Self::ID)?;
        let px = render_color_range(&img.px, p, None, None, cx.mon)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }))))
    }

    const REGION: bool = true;

    fn reach(_p: &ColorRangeParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &ColorRangeParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some((|| {
            cx.check()?;
            let img = image_of(inputs[0], Self::ID)?;
            let pick = pick_of(tiles, 0, img.px.width(), img.px.height());
            let prev = base_image(base)?;
            let px = render_color_range(&img.px, p, Some(&pick), prev, cx.mon)?;
            Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))))
        })())
    }

    fn preview(_p: &ColorRangeParams) -> Preview {
        Preview::Scaled
    }

    fn examples() -> Vec<Example<ColorRangeParams>> {
        vec![
            Example {
                name: "rgb8-soft-feather-gray8",
                params: ColorRangeParams {
                    color: [120, 160, 200],
                    tolerance: 40,
                    softness: 48,
                    format: MaskFormat::Gray8,
                },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgb8,
                    seed: 351,
                }],
            },
            Example {
                name: "rgba8-transparent-excluded",
                params: ColorRangeParams {
                    color: [0, 0, 0],
                    tolerance: 255,
                    softness: 0,
                    format: MaskFormat::Gray8,
                },
                inputs: vec![InputGen::Sprite {
                    w: 20,
                    h: 16,
                    rect: crate::geom::IRect::new(4, 3, 10, 8),
                }],
            },
            Example {
                name: "rgb16-gray16-output",
                params: ColorRangeParams {
                    color: [128, 64, 192],
                    tolerance: 30,
                    softness: 30,
                    format: MaskFormat::Gray16,
                },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgb16,
                    seed: 352,
                }],
            },
            Example {
                name: "indexed8-hard-edge",
                params: ColorRangeParams {
                    color: [200, 100, 50],
                    tolerance: 60,
                    softness: 0,
                    format: MaskFormat::Gray8,
                },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Indexed8,
                    seed: 353,
                }],
            },
        ]
    }
}
