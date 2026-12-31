//! `color.convert` v1：画像・フレームの列を指定した標準色空間（sRGB / Display P3 / Adobe RGB / ProPhoto RGB）へ
//! 明示的に変換し、出力の `ImageMeta.icc` を更新する（M20 段 6。docs/editing.md §20.6）。
//!
//! - 入力境界の作業色空間変換（`imaging::color`）と完全に同一の凍結行列＋TRC カーネルを共有する。
//! - アルファは変換せずそのまま保ち、`Indexed8` はパレットの色を変換して `Indexed8` のまま保つ。
//! - CLUT・CMYK・破損などの変換不能 ICC は画素・ICC を変えずに通し、`ColorSpaceAssumed` 警告を 1 回出す。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::color::{self, ColorSpace};
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, expect_inputs, spec,
};
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Value};

/// 引数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColorConvertParams {
    /// 変換先の色空間。
    pub target: ColorSpace,
}

impl OpParams for ColorConvertParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "target",
                ParamKind::Enum {
                    values: &["srgb", "displayP3", "adobeRgb", "proPhoto"],
                },
                Unit::None,
                json!("srgb"),
            )],
        }
    }
}

/// 色空間の変換（`color.convert` v1）。
pub struct Convert;

impl Op for Convert {
    const ID: &'static str = "color.convert";
    const VERSION: u16 = 1;
    type Params = ColorConvertParams;

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "image",
                accepts: &[ValueKind::Image, ValueKind::Frames],
                optional: false,
            }],
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Write,
        }
    }

    fn infer(
        _p: &ColorConvertParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let cost = match inputs[0] {
            Shape::Image { w, h, .. } => w.max().saturating_mul(h.max()),
            Shape::Frames { count, w, h, .. } => {
                w.max().saturating_mul(h.max()).saturating_mul(count.max())
            }
            Shape::Audio { .. } | Shape::Font { .. } | Shape::Lut { .. } => 0,
        };
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost,
        })
    }

    const REGION: bool = true;

    fn reach(_p: &ColorConvertParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn param_change(old: &ColorConvertParams, new: &ColorConvertParams, _inputs: &[Shape]) -> Area {
        if old.target == new.target {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn preview(_p: &ColorConvertParams) -> Preview {
        Preview::Scaled
    }

    fn apply(
        p: &ColorConvertParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let (value, warn) = color::convert_value(inputs[0], p.target, false, cx.mon)?;
        if let Some(w) = warn {
            cx.warn(w);
        }
        Ok(Applied::value(value))
    }

    fn apply_region(
        p: &ColorConvertParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some((|| {
            cx.check()?;
            let (value, warn) =
                color::convert_value_region(inputs[0], p.target, tiles, base, cx.mon)?;
            if let Some(w) = warn {
                cx.warn(w);
            }
            Ok(Applied::value(value))
        })())
    }

    fn examples() -> Vec<Example<ColorConvertParams>> {
        vec![
            Example {
                name: "rgba8-to-display-p3",
                params: ColorConvertParams {
                    target: ColorSpace::DisplayP3,
                },
                inputs: vec![InputGen::Noise {
                    w: 64,
                    h: 48,
                    fmt: PixelFormat::Rgba8,
                    seed: 601,
                }],
            },
            Example {
                name: "rgb16-to-adobe-rgb",
                params: ColorConvertParams {
                    target: ColorSpace::AdobeRgb,
                },
                inputs: vec![InputGen::Noise {
                    w: 40,
                    h: 32,
                    fmt: PixelFormat::Rgb16,
                    seed: 602,
                }],
            },
            Example {
                name: "rgba8-to-prophoto",
                params: ColorConvertParams {
                    target: ColorSpace::ProPhoto,
                },
                inputs: vec![InputGen::Noise {
                    w: 48,
                    h: 36,
                    fmt: PixelFormat::Rgba8,
                    seed: 603,
                }],
            },
            Example {
                name: "indexed8-to-display-p3",
                params: ColorConvertParams {
                    target: ColorSpace::DisplayP3,
                },
                inputs: vec![InputGen::Noise {
                    w: 48,
                    h: 32,
                    fmt: PixelFormat::Indexed8,
                    seed: 604,
                }],
            },
            Example {
                name: "gray8-to-adobe-rgb",
                params: ColorConvertParams {
                    target: ColorSpace::AdobeRgb,
                },
                inputs: vec![InputGen::Noise {
                    w: 48,
                    h: 32,
                    fmt: PixelFormat::Gray8,
                    seed: 605,
                }],
            },
            Example {
                name: "frames-to-display-p3",
                params: ColorConvertParams {
                    target: ColorSpace::DisplayP3,
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 32,
                    h: 24,
                    fmt: PixelFormat::Rgba8,
                    count: 2,
                    seed: 606,
                }],
            },
        ]
    }
}
