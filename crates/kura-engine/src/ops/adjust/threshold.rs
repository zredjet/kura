//! `adjust.threshold` v1：しきい値（docs/editing.md §19.2）。整数の輝度 Y（§5.2 のグレーへの変換の式。8 ビットの尺度で、
//! 16 ビットはしきい値を 257 倍して比べる）が `level` 以上なら M、未満なら 0 を R・G・B に書く（`Numeric::Exact`）。
//! 形式は変えない（RGB は R = G = B の RGB、グレーはグレー）。アルファは変えない。Indexed8 はパレットの色に当てる。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::lut;
use crate::imaging::pixels::luma;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Numeric, Op, OpParams, ParamKind, ParamSchema,
    Signature, Unit, spec,
};
use crate::ops::adjust::{self, Adjust};
use crate::render::preview::Preview;
use crate::render::region::{FrameTiles, Reach, Tiles};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// 引数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ThresholdParams {
    /// しきい値（1〜255。8 ビットの尺度）。
    pub level: u32,
}

impl Default for ThresholdParams {
    fn default() -> Self {
        Self { level: 128 }
    }
}

impl OpParams for ThresholdParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "level",
                ParamKind::Int {
                    min: 1,
                    max: 255,
                    step: 1,
                },
                Unit::None,
                json!(128),
            )],
        }
    }
}

impl Adjust for ThresholdParams {
    const NAME: &'static str = Threshold::ID;

    fn identity(&self) -> bool {
        false
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        let six = adjust::sixteen(src);
        // 読み込みで 1〜255 を確かめてある（範囲の外の値で掛け算があふれないよう、ここでも 255 までにする）
        let level = self.level.min(255);
        let (m, level) = if six {
            (65_535u16, level * 257)
        } else {
            (255, level)
        };
        lut::apply_with(src, out_fmt, mon, pick, |c| {
            let y = luma(c[0] as u32, c[1] as u32, c[2] as u32);
            let o = if y >= level { m } else { 0 };
            [o, o, o]
        })
    }
}

/// しきい値。
pub struct Threshold;

impl Op for Threshold {
    const ID: &'static str = "adjust.threshold";
    const VERSION: u16 = 1;
    type Params = ThresholdParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Exact)
    }

    fn infer(p: &ThresholdParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &ThresholdParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<ThresholdParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "middle-rgba8-across-tiles",
                params: ThresholdParams { level: 128 },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 121)],
            },
            Example {
                name: "low-rgb16",
                params: ThresholdParams { level: 40 },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 122)],
            },
            Example {
                name: "high-grayA8",
                params: ThresholdParams { level: 200 },
                inputs: vec![noise(33, 29, PixelFormat::GrayA8, 123)],
            },
            Example {
                name: "indexed-frames-palette",
                params: ThresholdParams { level: 90 },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 124,
                }],
            },
        ]
    }

    const REGION: bool = true;

    fn reach(_p: &ThresholdParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &ThresholdParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &ThresholdParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::pixels::read_rgba;
    use crate::testing::render_single;

    /// 出力の色は 0 か M の灰色だけで、輝度がしきい値以上の画素だけが白。16 ビットはしきい値の 257 倍で比べる。
    #[test]
    fn splits_by_integer_luma() {
        for (fmt, m, scale) in [
            (PixelFormat::Rgba8, 255u32, 1u32),
            (PixelFormat::Rgb16, 65_535, 257),
            (PixelFormat::Gray8, 255, 1),
        ] {
            let g = InputGen::Noise {
                w: 31,
                h: 17,
                fmt,
                seed: 5,
            };
            let Value::Image(src) = g.generate().unwrap() else {
                panic!()
            };
            let Value::Image(out) =
                render_single(Threshold::ID, 1, json!({ "level": 100 }), &[g]).unwrap()
            else {
                panic!()
            };
            assert_eq!(out.px.format(), fmt);
            for y in 0..17 {
                for x in 0..31 {
                    let a = read_rgba(fmt, None, src.px.pixel(x, y).unwrap()).unwrap();
                    let b = read_rgba(fmt, None, out.px.pixel(x, y).unwrap()).unwrap();
                    let white = luma(a[0], a[1], a[2]) >= 100 * scale;
                    let o = if white { m } else { 0 };
                    assert_eq!(b, [o, o, o, a[3]], "{fmt:?} ({x}, {y})");
                }
            }
        }
    }
}
