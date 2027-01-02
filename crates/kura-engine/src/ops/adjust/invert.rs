//! `adjust.invert` v1：反転（docs/editing.md §19.2）。`c′ = M − c` の整数の表の操作（`Numeric::Exact`）。アルファは変えない。
//! グレーはグレーのまま、Indexed8 はパレットの色に適用する。

use serde::{Deserialize, Serialize};

use crate::error::{EngineError, Issues};
use crate::imaging::lut::{self, Luts};
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Numeric, Op, OpParams, ParamSchema, Signature,
};
use crate::ops::adjust::{self, Adjust};
use crate::render::preview::Preview;
use crate::render::region::{FrameTiles, Reach, Tiles};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// 引数（なし）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct InvertParams {}

impl OpParams for InvertParams {
    fn schema() -> ParamSchema {
        ParamSchema { params: vec![] }
    }
}

impl Adjust for InvertParams {
    const NAME: &'static str = Invert::ID;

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
        let m = if six { 65_535 } else { 255 };
        let luts = Luts::build(six, true, mon, |_, c| m - c)?;
        lut::apply(src, out_fmt, &luts, mon, pick)
    }
}

/// 反転。
pub struct Invert;

impl Op for Invert {
    const ID: &'static str = "adjust.invert";
    const VERSION: u16 = 1;
    type Params = InvertParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Exact)
    }

    fn infer(p: &InvertParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &InvertParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<InvertParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "rgba8-across-tiles",
                params: InvertParams {},
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 101)],
            },
            Example {
                name: "grayA16",
                params: InvertParams {},
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 102)],
            },
            Example {
                name: "indexed-frames-palette",
                params: InvertParams {},
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 103,
                }],
            },
        ]
    }

    const REGION: bool = true;

    fn reach(_p: &InvertParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &InvertParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &InvertParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::render_single;

    /// 2 回の反転で元に戻り、アルファは変わらない。
    #[test]
    fn twice_is_identity() {
        for fmt in [PixelFormat::Rgba16, PixelFormat::GrayA8, PixelFormat::Rgb8] {
            let g = InputGen::Noise {
                w: 20,
                h: 10,
                fmt,
                seed: 4,
            };
            let input = g.generate().unwrap();
            let once = render_single(Invert::ID, 1, serde_json::json!({}), &[g]).unwrap();
            let Value::Image(a) = &once else { panic!() };
            let Value::Image(src) = &input else { panic!() };
            let (s, o) = (src.px.pixel(3, 4).unwrap(), a.px.pixel(3, 4).unwrap());
            if fmt.has_alpha() {
                let bpp = fmt.bytes_per_pixel();
                assert_eq!(s[bpp - 1], o[bpp - 1], "{fmt:?}");
            }
            assert_ne!(s, o, "{fmt:?}");
            let limits = crate::limits::Limits::default();
            let mut cx = ApplyCx::new(&crate::monitor::NoMonitor, &limits, 0, crate::doc::RULES);
            let twice = adjust::apply(&InvertParams {}, &[&once], &mut cx, None).unwrap();
            assert_eq!(twice.digest().unwrap(), input.digest().unwrap(), "{fmt:?}");
        }
    }
}
