//! `mask.wand` v1：自動選択マスクを生成する（M21 段 2。docs/editing.md §21.3）。
//!
//! - 既存の `crate::paint::fill::fill_mask`（64 ビット語スパン BFS、E22 凍結済み）および `fill_work` を共有する。
//! - `Indexed8` 入力では `tolerance == 0` のみ許可し、非ゼロは推論で `BadParams` 拒否する。
//! - 起点が画像外のときは空マスク（全タイル `Tile::Zero`・ヒープ 0 B）。
//! - `REGION = false`・`Reach::Global` 固定。`contiguous == true` は `Preview::FullOnly`、`false` は `Preview::Scaled`
//!   （等倍で画像内の起点はレベルの `[0, lw-1] × [0, lh-1]` へクランプ、等倍で画像外の起点はレベルでも画像外座標を維持）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, IssueCode, Issues};
use crate::geom::{IPoint, coord_ok};
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::mask::MaskFormat;
use crate::ops::util::{bad_input, bad_param, image_of, param_issue};
use crate::paint::fill::{Connectivity, fill_mask, fill_work};
use crate::paint::mask::Mask;
use crate::render::preview::{Preview, scale_point};
use crate::render::region::Reach;
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::raster::alloc_zeroed;
use crate::value::{Image, ImageMeta, PixelFormat, Raster, TileChoice, Value};

fn default_at() -> IPoint {
    IPoint { x: 0, y: 0 }
}

fn default_tolerance() -> u8 {
    32
}

fn default_connectivity() -> Connectivity {
    Connectivity::Four
}

fn default_true() -> bool {
    true
}

/// `mask.wand` の引数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WandParams {
    /// 自動選択の起点（入力画像座標、既定 `(0, 0)`）。画像外は空マスク。
    #[serde(default = "default_at")]
    pub at: IPoint,
    /// 各チャンネルの許容差（`0..=255`、既定 `32`。16bit は `× 257`、`Indexed8` は `0` のみ）。
    #[serde(default = "default_tolerance")]
    pub tolerance: u8,
    /// 連結の仕方（`"four"` / `"eight"`、既定 `"four"`）。
    #[serde(default = "default_connectivity")]
    pub connectivity: Connectivity,
    /// 隣接連結のみ選ぶか（`true`：`Preview::FullOnly`、`false`：画像全体同色・`Preview::Scaled`）。
    #[serde(default = "default_true")]
    pub contiguous: bool,
    /// 出力マスクの深さ（`"gray8"` / `"gray16"`、既定 `"gray8"`）。
    #[serde(default)]
    pub format: MaskFormat,
}

impl Default for WandParams {
    fn default() -> Self {
        Self {
            at: IPoint { x: 0, y: 0 },
            tolerance: default_tolerance(),
            connectivity: default_connectivity(),
            contiguous: true,
            format: MaskFormat::Gray8,
        }
    }
}

impl OpParams for WandParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec("at", ParamKind::Point, Unit::Px, json!({ "x": 0, "y": 0 })).source(),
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
                    "connectivity",
                    ParamKind::Enum {
                        values: &["four", "eight"],
                    },
                    Unit::None,
                    json!("four"),
                ),
                spec("contiguous", ParamKind::Bool, Unit::None, json!(true)),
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

/// 自動選択マスク生成。
pub struct MaskWand;

const INPUTS: &[PortSpec] = &[PortSpec::required("image", &[ValueKind::Image])];

fn statically_out_of_bounds(at: IPoint, shape: Shape) -> bool {
    match shape {
        Shape::Image {
            w: Dim::Exact(w),
            h: Dim::Exact(h),
            ..
        } => at.x < 0 || at.y < 0 || (at.x as u64) >= w || (at.y as u64) >= h,
        _ => at.x < 0 || at.y < 0,
    }
}

/// ビット `Mask` から `Gray8` / `Gray16` `Raster` を作る（選択画素のないタイルは O(1) で `Tile::Zero`）。
fn mask_to_raster(
    mask: &Mask,
    w: u32,
    h: u32,
    out_fmt: PixelFormat,
    mon: &dyn Monitor,
) -> Result<Raster, EngineError> {
    let is_16 = out_fmt == PixelFormat::Gray16;
    let bpp = if is_16 { 2 } else { 1 };
    Raster::from_tile_choices(w, h, out_fmt, None, mon, None, None, None, |_, _, rect| {
        if !mask.any_in(rect) {
            return Ok(TileChoice::Zero);
        }
        let tw = rect.w as usize;
        let th = rect.h as usize;
        let mut buf = alloc_zeroed(tw * th * bpp)?;
        // タイル左端 `rect.x` は常に TILE (256) の倍数＝64 ビット語境界に揃う
        let k0 = rect.x as usize / 64;
        let k1 = (rect.right() as usize).div_ceil(64);
        for ly in 0..th {
            let row = mask.row(rect.y as usize + ly);
            let row_off = ly * tw;
            for (wk, &word_raw) in row[k0..k1].iter().enumerate() {
                let mut word = word_raw;
                let base_lx = wk * 64;
                while word != 0 {
                    let bit = word.trailing_zeros() as usize;
                    let lx = base_lx + bit;
                    if lx < tw {
                        let px = row_off + lx;
                        if is_16 {
                            buf[px * 2] = 0xFF;
                            buf[px * 2 + 1] = 0xFF;
                        } else {
                            buf[px] = 0xFF;
                        }
                    }
                    word &= word - 1;
                }
            }
        }
        Ok(TileChoice::Data(buf))
    })
}

impl Op for MaskWand {
    const ID: &'static str = "mask.wand";
    const VERSION: u16 = 1;
    type Params = WandParams;

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Exact,
            meta: MetaAccess::Write,
        }
    }

    fn infer(p: &WandParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        if !coord_ok(p.at.x) || !coord_ok(p.at.y) {
            return Err(bad_param("at", "起点の座標が範囲の外です"));
        }
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(bad_input("image は画像にしてください"));
        };
        if fmt == PixelFormat::Indexed8 && p.tolerance != 0 {
            return Err(param_issue(
                "tolerance",
                IssueCode::BadParams,
                "Indexed8 画像の自動選択では許容差に 0 だけを指定できます",
            ));
        }
        let cost = if statically_out_of_bounds(p.at, inputs[0]) {
            1
        } else {
            w.max().saturating_mul(h.max()).max(1)
        };
        Ok(Inferred {
            shape: Shape::Image {
                w,
                h,
                fmt: p.format.pixel_format(),
            },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost,
        })
    }

    fn output_bytes(p: &WandParams, inputs: &[Shape], out: &Shape) -> u64 {
        if inputs
            .first()
            .is_some_and(|&s| statically_out_of_bounds(p.at, s))
        {
            0
        } else {
            out.value_bytes()
        }
    }

    fn work_bytes(p: &WandParams, inputs: &[Shape], _out: &Shape) -> Work {
        let Some(&shape) = inputs.first() else {
            return Work::ZERO;
        };
        if statically_out_of_bounds(p.at, shape) {
            return Work::ZERO;
        }
        let Shape::Image { w, h, .. } = shape else {
            return Work::ZERO;
        };
        Work::shared(fill_work(w.max(), h.max(), p.contiguous))
    }

    fn apply(
        p: &WandParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let img = image_of(inputs[0], Self::ID)?;
        let out_fmt = p.format.pixel_format();
        let (w, h) = (img.px.width(), img.px.height());
        let Some(mask) = fill_mask(
            &img.px,
            (p.at.x, p.at.y),
            p.tolerance,
            p.connectivity,
            p.contiguous,
            cx.mon,
        )?
        else {
            let px = Raster::zeroed(w, h, out_fmt, None)?;
            return Ok(Applied::value(Value::Image(Arc::new(Image {
                px,
                meta: ImageMeta::default(),
            }))));
        };
        let px = mask_to_raster(&mask, w, h, out_fmt, cx.mon)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: ImageMeta::default(),
        }))))
    }

    fn reach(_p: &WandParams, _inputs: &[Shape]) -> Reach {
        Reach::Global
    }

    fn preview(p: &WandParams) -> Preview {
        if p.contiguous {
            Preview::FullOnly
        } else {
            Preview::Scaled
        }
    }

    fn preview_params(p: &WandParams, level: u8, inputs: &[Shape], full: &[Shape]) -> WandParams {
        let at = match (full.first(), inputs.first()) {
            (Some(Shape::Image { w: fw, h: fh, .. }), Some(Shape::Image { w: lw, h: lh, .. })) => {
                let fw_max = fw.max();
                let fh_max = fh.max();
                let lw_max = lw.max();
                let lh_max = lh.max();
                let scaled = scale_point(p.at, level);
                let full_in = p.at.x >= 0
                    && p.at.y >= 0
                    && (p.at.x as u64) < fw_max
                    && (p.at.y as u64) < fh_max;
                if full_in {
                    IPoint {
                        x: scaled.x.clamp(0, lw_max.saturating_sub(1) as i64),
                        y: scaled.y.clamp(0, lh_max.saturating_sub(1) as i64),
                    }
                } else {
                    // 等倍で画像外だった軸は、縮小後のレベルでも必ず画像外（< 0 または >= lw/lh）に保つ
                    let map_oob = |orig: i64, sc: i64, f_bound: u64, l_bound: u64| -> i64 {
                        if orig < 0 {
                            sc.min(-1)
                        } else if (orig as u64) >= f_bound {
                            sc.max(l_bound as i64)
                        } else {
                            sc
                        }
                    };
                    IPoint {
                        x: map_oob(p.at.x, scaled.x, fw_max, lw_max),
                        y: map_oob(p.at.y, scaled.y, fh_max, lh_max),
                    }
                }
            }
            _ => scale_point(p.at, level),
        };
        WandParams {
            at,
            tolerance: p.tolerance,
            connectivity: p.connectivity,
            contiguous: p.contiguous,
            format: p.format,
        }
    }

    fn examples() -> Vec<Example<WandParams>> {
        vec![
            Example {
                name: "contiguous-four-rgba8",
                params: WandParams {
                    at: IPoint { x: 4, y: 4 },
                    tolerance: 40,
                    connectivity: Connectivity::Four,
                    contiguous: true,
                    format: MaskFormat::Gray8,
                },
                inputs: vec![InputGen::Checker {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgba8,
                    cell: 6,
                }],
            },
            Example {
                name: "contiguous-eight-gray16",
                params: WandParams {
                    at: IPoint { x: 8, y: 6 },
                    tolerance: 30,
                    connectivity: Connectivity::Eight,
                    contiguous: true,
                    format: MaskFormat::Gray16,
                },
                inputs: vec![InputGen::Checker {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Gray16,
                    cell: 5,
                }],
            },
            Example {
                name: "global-non-contiguous-rgb8",
                params: WandParams {
                    at: IPoint { x: 10, y: 8 },
                    tolerance: 48,
                    connectivity: Connectivity::Four,
                    contiguous: false,
                    format: MaskFormat::Gray8,
                },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgb8,
                    seed: 341,
                }],
            },
            Example {
                name: "indexed8-zero-tolerance",
                params: WandParams {
                    at: IPoint { x: 3, y: 3 },
                    tolerance: 0,
                    connectivity: Connectivity::Four,
                    contiguous: true,
                    format: MaskFormat::Gray8,
                },
                inputs: vec![InputGen::Noise {
                    w: 20,
                    h: 16,
                    fmt: PixelFormat::Indexed8,
                    seed: 342,
                }],
            },
            Example {
                name: "out-of-bounds-empty",
                params: WandParams {
                    at: IPoint { x: 100, y: 100 },
                    tolerance: 32,
                    connectivity: Connectivity::Four,
                    contiguous: false,
                    format: MaskFormat::Gray8,
                },
                inputs: vec![InputGen::Checker {
                    w: 24,
                    h: 20,
                    fmt: PixelFormat::Rgb8,
                    cell: 8,
                }],
            },
        ]
    }
}
