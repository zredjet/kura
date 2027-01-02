//! `adjust.exposure` v1：露出（docs/editing.md §19.2）。線形光で `L′ = L·2^ev` を掛け、1 で切って符号化に戻す表の操作。
//! グレーはグレーのまま。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::lut::{self, Luts};
use crate::math;
use crate::monitor::Monitor;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Numeric, Op, OpParams, ParamKind, ParamSchema,
    Signature, Unit, spec,
};
use crate::ops::adjust::{self, Adjust};
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, Tiles};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct ExposureParams {
    /// 露出の段（EV。−5〜5）。
    pub ev: f64,
}

impl OpParams for ExposureParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "ev",
                ParamKind::Float {
                    min: -5.0,
                    max: 5.0,
                    step: 0.01,
                },
                Unit::Ev,
                json!(0.0),
            )],
        }
    }
}

impl Adjust for ExposureParams {
    const NAME: &'static str = Exposure::ID;
    const LINEAR: bool = true;

    fn identity(&self) -> bool {
        self.ev == 0.0
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        let six = adjust::sixteen(src);
        let gain = math::pow(2.0, self.ev);
        let luts = Luts::build(six, true, mon, |_, c| {
            lut::linear_entry(six, c, |l| math::min(l * gain, 1.0))
        })?;
        lut::apply(src, out_fmt, &luts, mon, pick)
    }
}

/// 露出。
pub struct Exposure;

impl Op for Exposure {
    const ID: &'static str = "adjust.exposure";
    const VERSION: u16 = 1;
    type Params = ExposureParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &ExposureParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &ExposureParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &ExposureParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<ExposureParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "brighter-rgba8-across-tiles",
                params: ExposureParams { ev: 1.25 },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 61)],
            },
            Example {
                name: "darker-rgb16",
                params: ExposureParams { ev: -2.5 },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 62)],
            },
            Example {
                name: "gray8-stays-gray",
                params: ExposureParams { ev: 0.7 },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 63)],
            },
            Example {
                name: "indexed-frames-palette",
                params: ExposureParams { ev: -0.4 },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 64,
                }],
            },
            Example {
                name: "identity-grayA16",
                params: ExposureParams { ev: 0.0 },
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 65)],
            },
        ]
    }

    fn effect(p: &ExposureParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &ExposureParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &ExposureParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &ExposureParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::render_single;

    fn run(ev: f64, fmt: PixelFormat) -> (Value, Value) {
        let gen_ = InputGen::Noise {
            w: 40,
            h: 30,
            fmt,
            seed: 9,
        };
        let out = render_single(
            Exposure::ID,
            1,
            json!({ "ev": ev }),
            std::slice::from_ref(&gen_),
        )
        .unwrap();
        (gen_.generate().unwrap(), out)
    }

    /// 0 EV は入力そのもの（タイルを共有）、+1 EV は線形光で 2 倍（1 で切る）、グレーはグレーのまま。
    #[test]
    fn doubles_linear_light_and_keeps_gray() {
        // 0 EV は入力をそのまま返す（同じ値。作り直した入力と比べるのでダイジェストで）
        let (input, out) = run(0.0, PixelFormat::Rgb8);
        assert_eq!(out.digest().unwrap(), input.digest().unwrap());
        let src = InputGen::Noise {
            w: 40,
            h: 30,
            fmt: PixelFormat::Rgb8,
            seed: 9,
        }
        .generate()
        .unwrap();
        let limits = crate::limits::Limits::default();
        let mut cx = ApplyCx::new(&crate::monitor::NoMonitor, &limits, 0, crate::doc::RULES);
        let same = adjust::apply(&ExposureParams { ev: 0.0 }, &[&src], &mut cx, None).unwrap();
        let (Value::Image(a), Value::Image(b)) = (&src, &same) else {
            panic!()
        };
        assert!(b.px.shares_tile(&a.px, 0, 0));
        let (input, out) = run(1.0, PixelFormat::Gray16);
        let (Value::Image(a), Value::Image(b)) = (&input, &out) else {
            panic!()
        };
        assert_eq!(b.px.format(), PixelFormat::Gray16);
        let t = crate::imaging::linear::tables(true);
        for (x, y) in [(0, 0), (39, 29), (17, 11)] {
            let c =
                u16::from_le_bytes([a.px.pixel(x, y).unwrap()[0], a.px.pixel(x, y).unwrap()[1]]);
            let o =
                u16::from_le_bytes([b.px.pixel(x, y).unwrap()[0], b.px.pixel(x, y).unwrap()[1]]);
            let l = math::min(f64::from(t.dec[usize::from(c)]) * 2.0, 1.0) as f32;
            assert_eq!(
                u32::from(o),
                crate::imaging::linear::encode(l, &t.enc),
                "({x}, {y})"
            );
        }
    }

    /// 表は単調（露出の段によらず、明るい値は明るいまま）。
    #[test]
    fn tables_are_monotone() {
        for ev in [-5.0, -1.3, 0.01, 2.0, 5.0] {
            for six in [false, true] {
                let n = if six { 65_536 } else { 256 };
                let gain = math::pow(2.0, ev);
                let mut prev = 0;
                for c in 0..n {
                    let v = lut::linear_entry(six, c, |l| math::min(l * gain, 1.0));
                    assert!(v >= prev, "{ev} {six} {c}");
                    prev = v;
                }
            }
        }
    }
}
