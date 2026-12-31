//! `adjust.lut_3d` v1：3D LUT（`.cube`）適用（M33b）。
//!
//! - 入力 0：`Image`（フレームの列は `Lift::PerFrame` で各フレームへ持ち上げ）。
//! - 入力 1：`Lut`（`Value::Lut`、Adobe Cube LUT 1.0）。
//! - 6 四面体補間（Tetrahedral Interpolation）を `f64` で厳密に行い、`intensity`（0〜100%）で元画素と混合する。
//! - `intensity == 0.0` のときはタイル共有のビット完全素通し（`Indexed8`・`Gray*` を含む全形式で入力そのまま）。
//! - `intensity > 0.0` のとき、`Indexed8` はパレット色だけを書き換えてタイル番号・パレットアルファを完全保持し、
//!   `Gray*` は `Rgb*` へ広げる。元画像のアルファはビット単位で保持する。
//! - `colorSpace` が `"srgb"` / `"displayP3"` で作業色空間と異なるときは `imaging::color::rgb_to_rgb_matrix` で
//!   変換して LUT を評価し、元の作業色空間へ戻す。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::color::{self, ColorSpace};
use crate::imaging::icc;
use crate::imaging::linear::{linear_to_srgb, srgb_to_linear};
use crate::imaging::lut::{self, clamp01};
use crate::imaging::pixels::is_16;
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, expect_inputs, spec,
};
use crate::ops::util::warn_assumed_linear;
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, base_image, pick_of, splice_value};
use crate::shape::{Shape, ValueKind};
use crate::testgen::{InputGen, LutPreset};
use crate::value::{Image, Lut3d, PixelFormat, Value};

/// 3D LUT が想定する色空間。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LutColorSpace {
    /// 文書の作業色空間のまま適用（既定）。
    #[default]
    Working,
    /// sRGB 空間の LUT（作業色空間と異なる場合に往復変換）。
    Srgb,
    /// Display P3 空間の LUT（作業色空間と異なる場合に往復変換）。
    DisplayP3,
}

impl LutColorSpace {
    fn as_color_space(self) -> Option<ColorSpace> {
        match self {
            Self::Working => None,
            Self::Srgb => Some(ColorSpace::Srgb),
            Self::DisplayP3 => Some(ColorSpace::DisplayP3),
        }
    }
}

/// `adjust.lut_3d` の引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct Lut3dParams {
    /// 適用強さ（0〜100%、既定 100%）。
    pub intensity: f64,
    /// LUT の想定色空間（既定 `working`）。
    pub color_space: LutColorSpace,
}

impl Default for Lut3dParams {
    fn default() -> Self {
        Self {
            intensity: 100.0,
            color_space: LutColorSpace::Working,
        }
    }
}

impl OpParams for Lut3dParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "intensity",
                    ParamKind::Float {
                        min: 0.0,
                        max: 100.0,
                        step: 1.0,
                    },
                    Unit::Percent,
                    json!(100.0),
                ),
                spec(
                    "colorSpace",
                    ParamKind::Enum {
                        values: &["working", "srgb", "displayP3"],
                    },
                    Unit::None,
                    json!("working"),
                ),
            ],
        }
    }
}

const INPUTS: &[PortSpec] = &[
    PortSpec::required("image", &[ValueKind::Image]),
    PortSpec::required("lut", &[ValueKind::Lut]),
];

/// `f64` の 3×3 行列を RGB ベクトルへ掛ける。
#[inline]
fn mul3(m: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// 6 四面体補間（`f64`）で 3D LUT を 1 点評価する。
pub fn eval_tetrahedral(lut: &Lut3d, rgb: [f64; 3]) -> [f64; 3] {
    let size = lut.size();
    let max_idx = f64::from(size - 1);
    let dmin = lut.domain_min();
    let dmax = lut.domain_max();

    let norm = |v: f64, c: usize| -> f64 {
        let lo = f64::from(dmin[c]);
        let hi = f64::from(dmax[c]);
        clamp01((v - lo) / (hi - lo))
    };

    let sr = norm(rgb[0], 0) * max_idx;
    let sg = norm(rgb[1], 1) * max_idx;
    let sb = norm(rgb[2], 2) * max_idx;

    let r0 = (sr.floor() as u32).min(size - 1);
    let g0 = (sg.floor() as u32).min(size - 1);
    let b0 = (sb.floor() as u32).min(size - 1);
    let r1 = (r0 + 1).min(size - 1);
    let g1 = (g0 + 1).min(size - 1);
    let b1 = (b0 + 1).min(size - 1);

    let fr = sr - f64::from(r0);
    let fg = sg - f64::from(g0);
    let fb = sb - f64::from(b0);

    let load = |r: u32, g: u32, b: u32| -> [f64; 3] {
        let e = lut.at(r, g, b);
        [f64::from(e[0]), f64::from(e[1]), f64::from(e[2])]
    };

    let c000 = load(r0, g0, b0);
    let c111 = load(r1, g1, b1);

    let mut out = [0.0; 3];
    if fr >= fg {
        if fg >= fb {
            // fr >= fg >= fb
            let c100 = load(r1, g0, b0);
            let c110 = load(r1, g1, b0);
            for k in 0..3 {
                out[k] = c000[k]
                    + fr * (c100[k] - c000[k])
                    + fg * (c110[k] - c100[k])
                    + fb * (c111[k] - c110[k]);
            }
        } else if fr >= fb {
            // fr >= fb > fg
            let c100 = load(r1, g0, b0);
            let c101 = load(r1, g0, b1);
            for k in 0..3 {
                out[k] = c000[k]
                    + fr * (c100[k] - c000[k])
                    + fb * (c101[k] - c100[k])
                    + fg * (c111[k] - c101[k]);
            }
        } else {
            // fb > fr >= fg
            let c001 = load(r0, g0, b1);
            let c101 = load(r1, g0, b1);
            for k in 0..3 {
                out[k] = c000[k]
                    + fb * (c001[k] - c000[k])
                    + fr * (c101[k] - c001[k])
                    + fg * (c111[k] - c101[k]);
            }
        }
    } else if fr >= fb {
        // fg > fr >= fb
        let c010 = load(r0, g1, b0);
        let c110 = load(r1, g1, b0);
        for k in 0..3 {
            out[k] = c000[k]
                + fg * (c010[k] - c000[k])
                + fr * (c110[k] - c010[k])
                + fb * (c111[k] - c110[k]);
        }
    } else if fg >= fb {
        // fg >= fb > fr
        let c010 = load(r0, g1, b0);
        let c011 = load(r0, g1, b1);
        for k in 0..3 {
            out[k] = c000[k]
                + fg * (c010[k] - c000[k])
                + fb * (c011[k] - c010[k])
                + fr * (c111[k] - c011[k]);
        }
    } else {
        // fb > fg > fr
        let c001 = load(r0, g0, b1);
        let c011 = load(r0, g1, b1);
        for k in 0..3 {
            out[k] = c000[k]
                + fb * (c001[k] - c000[k])
                + fg * (c011[k] - c001[k])
                + fr * (c111[k] - c011[k]);
        }
    }
    out
}

fn source_color_space(cx: &ApplyCx<'_>, meta: &crate::value::ImageMeta) -> ColorSpace {
    if let Some(ws) = cx.working_color_space {
        return ColorSpace::from(ws);
    }
    if meta
        .icc
        .as_deref()
        .is_some_and(|icc| icc::is_display_p3(icc))
    {
        return ColorSpace::DisplayP3;
    }
    ColorSpace::Srgb
}

fn run(
    p: &Lut3dParams,
    inputs: &[&Value],
    cx: &mut ApplyCx<'_>,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    if p.intensity == 0.0 {
        if cx.mon.canceled() {
            return Err(EngineError::Canceled);
        }
        return match region {
            None => Ok(inputs[0].clone()),
            Some((tiles, base)) => splice_value(inputs[0], tiles, base),
        };
    }
    let Value::Image(img) = inputs[0] else {
        return Err(EngineError::Internal(
            "adjust.lut_3d の入力 0 が画像ではありません".into(),
        ));
    };
    let Value::Lut(lut) = inputs[1] else {
        return Err(EngineError::Internal(
            "adjust.lut_3d の入力 1 が 3D LUT ではありません".into(),
        ));
    };

    if p.color_space == LutColorSpace::Working {
        warn_assumed_linear(cx, &img.meta, None);
    }

    let mats = p.color_space.as_color_space().and_then(|lut_cs| {
        let src_cs = source_color_space(cx, &img.meta);
        if src_cs == lut_cs {
            None
        } else {
            Some((
                color::rgb_to_rgb_matrix(src_cs, lut_cs),
                color::rgb_to_rgb_matrix(lut_cs, src_cs),
            ))
        }
    });

    let src = &img.px;
    let out_fmt = lut::widened(src.format());
    let six = is_16(src.format());
    let max_val = if six { 65_535.0 } else { 255.0 };
    let t = clamp01(p.intensity / 100.0);
    let inv_t = 1.0 - t;
    let lut_ref = lut.as_ref();

    let eval_px = |c: [usize; 3]| -> [u16; 3] {
        let orig = [
            f64::from(c[0] as u32) / max_val,
            f64::from(c[1] as u32) / max_val,
            f64::from(c[2] as u32) / max_val,
        ];
        let mapped = if let Some((to_lut, from_lut)) = mats.as_ref() {
            let lin_src = [
                srgb_to_linear(orig[0]),
                srgb_to_linear(orig[1]),
                srgb_to_linear(orig[2]),
            ];
            let lin_lut = mul3(to_lut, lin_src);
            let enc_lut = [
                linear_to_srgb(clamp01(lin_lut[0])),
                linear_to_srgb(clamp01(lin_lut[1])),
                linear_to_srgb(clamp01(lin_lut[2])),
            ];
            let looked = eval_tetrahedral(lut_ref, enc_lut);
            let lin_out = [
                srgb_to_linear(clamp01(looked[0])),
                srgb_to_linear(clamp01(looked[1])),
                srgb_to_linear(clamp01(looked[2])),
            ];
            let lin_back = mul3(from_lut, lin_out);
            [
                linear_to_srgb(clamp01(lin_back[0])),
                linear_to_srgb(clamp01(lin_back[1])),
                linear_to_srgb(clamp01(lin_back[2])),
            ]
        } else {
            let looked = eval_tetrahedral(lut_ref, orig);
            [clamp01(looked[0]), clamp01(looked[1]), clamp01(looked[2])]
        };
        [
            lut::quantize(six, inv_t * orig[0] + t * mapped[0]) as u16,
            lut::quantize(six, inv_t * orig[1] + t * mapped[1]) as u16,
            lut::quantize(six, inv_t * orig[2] + t * mapped[2]) as u16,
        ]
    };

    cx.check()?;
    let px = match region {
        None => lut::apply_with(src, out_fmt, cx.mon, None, eval_px)?,
        Some((tiles, base)) => {
            let pick = pick_of(tiles, 0, src.width(), src.height());
            lut::apply_with(
                src,
                out_fmt,
                cx.mon,
                Some((&pick, base_image(base)?)),
                eval_px,
            )?
        }
    };
    cx.check()?;
    Ok(Value::Image(Arc::new(Image {
        px,
        meta: img.meta.clone(),
    })))
}

/// 3D LUT 適用操作。
pub struct Lut3dOp;

impl Op for Lut3dOp {
    const ID: &'static str = "adjust.lut_3d";
    const VERSION: u16 = 1;
    type Params = Lut3dParams;
    const NEEDS: &'static [(&'static str, u16)] = &[];

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::PerFrame,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn numeric_for(p: &Lut3dParams) -> Numeric {
        if p.intensity == 0.0 {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &Lut3dParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        let out_fmt = if p.intensity == 0.0 {
            fmt
        } else {
            lut::widened(fmt)
        };
        Ok(Inferred {
            shape: Shape::Image { w, h, fmt: out_fmt },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: w.max().saturating_mul(h.max()),
        })
    }

    fn apply(
        p: &Lut3dParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        run(p, inputs, cx, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<Lut3dParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "warm-rgba8-across-tiles",
                params: Lut3dParams {
                    intensity: 75.0,
                    color_space: LutColorSpace::Working,
                },
                inputs: vec![
                    noise(300, 270, PixelFormat::Rgba8, 331),
                    InputGen::Lut {
                        preset: LutPreset::WarmFilm4,
                    },
                ],
            },
            Example {
                name: "invert-rgb16-display-p3",
                params: Lut3dParams {
                    intensity: 100.0,
                    color_space: LutColorSpace::DisplayP3,
                },
                inputs: vec![
                    noise(37, 29, PixelFormat::Rgb16, 332),
                    InputGen::Lut {
                        preset: LutPreset::Invert3,
                    },
                ],
            },
            Example {
                name: "identity-zero-gray8",
                params: Lut3dParams {
                    intensity: 0.0,
                    color_space: LutColorSpace::Working,
                },
                inputs: vec![
                    noise(33, 25, PixelFormat::Gray8, 333),
                    InputGen::Lut {
                        preset: LutPreset::Identity2,
                    },
                ],
            },
            Example {
                name: "indexed8-palette-preserved",
                params: Lut3dParams {
                    intensity: 100.0,
                    color_space: LutColorSpace::Srgb,
                },
                inputs: vec![
                    noise(40, 32, PixelFormat::Indexed8, 334),
                    InputGen::Lut {
                        preset: LutPreset::WarmFilm4,
                    },
                ],
            },
            Example {
                name: "graya8-widens-to-rgba8",
                params: Lut3dParams {
                    intensity: 60.0,
                    color_space: LutColorSpace::Working,
                },
                inputs: vec![
                    noise(29, 23, PixelFormat::GrayA8, 335),
                    InputGen::Lut {
                        preset: LutPreset::WarmFilm4,
                    },
                ],
            },
        ]
    }

    fn effect(p: &Lut3dParams, _inputs: &[Shape]) -> Area {
        if p.intensity == 0.0 {
            Area::Empty
        } else {
            Area::All
        }
    }

    const REGION: bool = true;

    fn reach(_p: &Lut3dParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &Lut3dParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(run(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &Lut3dParams) -> Preview {
        Preview::Scaled
    }

    fn preview_params(
        p: &Lut3dParams,
        _level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> Lut3dParams {
        p.clone()
    }
}
