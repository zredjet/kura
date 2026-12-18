//! `adjust.tone` v1：トーン（明るさ・コントラスト・ハイライト・シャドウ・白・黒。docs/editing.md §19.2）。4 つの段を
//! この順に重ねた 1 本の曲線 T を、符号化された値の R・G・B に同じく当てる表の操作。グレーはグレーのまま。
//!
//! 曲線 T（各段のあとで [0, 1] に切る。t_X は引数 X / 100。引数が 0 の段は飛ばす（式の上でも恒等）。凍結する）：
//! 1. 白・黒（端点）：`x0 = 0.25·max(0, −t_K)`・`y0 = 0.25·max(0, t_K)`・`x1 = 1 − 0.25·max(0, t_W)`・
//!    `y1 = 1 − 0.25·max(0, −t_W)` で `y0 + (y1 − y0)·clamp((v − x0)/(x1 − x0))`。
//! 2. シャドウ・ハイライト：`v + a·t_S·v(1 − v)² + a·t_H·v²(1 − v)`（[`SH_GAIN`] a = 0.75）。
//! 3. 明るさ：`v^(2^(−t_B))`。
//! 4. コントラスト：`p = 2^(t_C)`、v < 0.5 で `0.5·(2v)^p`、ほかは `1 − 0.5·(2(1 − v))^p`。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
use crate::imaging::lut;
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

/// シャドウ・ハイライトの山の高さ a（凍結する。a < 1 なら曲線は単調）。
pub const SH_GAIN: f64 = 0.75;

/// 白・黒が端点を動かす幅（凍結する）。
pub const ENDPOINT_RANGE: f64 = 0.25;

/// 引数（各 −100〜100）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct ToneParams {
    pub brightness: f64,
    pub contrast: f64,
    pub highlights: f64,
    pub shadows: f64,
    pub whites: f64,
    pub blacks: f64,
}

impl OpParams for ToneParams {
    fn schema() -> ParamSchema {
        let pct = |key| {
            spec(
                key,
                ParamKind::Float {
                    min: -100.0,
                    max: 100.0,
                    step: 1.0,
                },
                Unit::None,
                json!(0.0),
            )
        };
        ParamSchema {
            params: vec![
                pct("brightness"),
                pct("contrast"),
                pct("highlights"),
                pct("shadows"),
                pct("whites"),
                pct("blacks"),
            ],
        }
    }
}

impl ToneParams {
    /// 曲線 T（符号化された値 v（0〜1）→ 0〜1）。
    pub fn curve(&self, v: f64) -> f64 {
        let t = |x: f64| x / 100.0;
        let (tb, tc, th, ts, tw, tk) = (
            t(self.brightness),
            t(self.contrast),
            t(self.highlights),
            t(self.shadows),
            t(self.whites),
            t(self.blacks),
        );
        let mut v = lut::clamp01(v);
        // 1. 白・黒（端点）
        if tw != 0.0 || tk != 0.0 {
            let x0 = ENDPOINT_RANGE * math::max(0.0, -tk);
            let y0 = ENDPOINT_RANGE * math::max(0.0, tk);
            let x1 = 1.0 - ENDPOINT_RANGE * math::max(0.0, tw);
            let y1 = 1.0 - ENDPOINT_RANGE * math::max(0.0, -tw);
            v = lut::clamp01(y0 + (y1 - y0) * lut::clamp01((v - x0) / (x1 - x0)));
        }
        // 2. シャドウ・ハイライト
        if ts != 0.0 || th != 0.0 {
            let u = 1.0 - v;
            v = lut::clamp01(v + SH_GAIN * ts * v * u * u + SH_GAIN * th * v * v * u);
        }
        // 3. 明るさ
        if tb != 0.0 && v > 0.0 {
            v = lut::clamp01(math::pow(v, math::pow(2.0, -tb)));
        }
        // 4. コントラスト（0.5 を中心の S 字）
        if tc != 0.0 {
            let p = math::pow(2.0, tc);
            v = if v < 0.5 {
                0.5 * math::pow(2.0 * v, p)
            } else {
                1.0 - 0.5 * math::pow(2.0 * (1.0 - v), p)
            };
            v = lut::clamp01(v);
        }
        v
    }
}

impl Adjust for ToneParams {
    const NAME: &'static str = Tone::ID;

    fn identity(&self) -> bool {
        *self == Self::default()
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        adjust::encoded_luts(src, out_fmt, mon, pick, true, |_, v| self.curve(v))
    }
}

/// トーン。
pub struct Tone;

impl Op for Tone {
    const ID: &'static str = "adjust.tone";
    const VERSION: u16 = 1;
    type Params = ToneParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &ToneParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &ToneParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &ToneParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<ToneParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "all-six-rgba8-across-tiles",
                params: ToneParams {
                    brightness: 20.0,
                    contrast: 35.0,
                    highlights: -40.0,
                    shadows: 55.0,
                    whites: 15.0,
                    blacks: -25.0,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 71)],
            },
            Example {
                name: "darker-flatter-rgb16",
                params: ToneParams {
                    brightness: -60.0,
                    contrast: -50.0,
                    whites: -30.0,
                    blacks: 40.0,
                    ..ToneParams::default()
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 72)],
            },
            Example {
                name: "grayA8-stays-gray",
                params: ToneParams {
                    contrast: 80.0,
                    ..ToneParams::default()
                },
                inputs: vec![noise(33, 29, PixelFormat::GrayA8, 73)],
            },
            Example {
                name: "indexed-frames-palette",
                params: ToneParams {
                    shadows: -70.0,
                    highlights: 90.0,
                    ..ToneParams::default()
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 74,
                }],
            },
        ]
    }

    fn effect(p: &ToneParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &ToneParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &ToneParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &ToneParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(v: f64) -> ToneParams {
        ToneParams {
            brightness: v,
            contrast: v,
            highlights: v,
            shadows: v,
            whites: v,
            blacks: v,
        }
    }

    /// 恒等の引数は恒等の曲線で、どの引数でも曲線は単調で [0, 1] に収まる（ChaCha8 で引数を選ぶ）。
    #[test]
    fn curve_is_identity_at_zero_and_monotone_everywhere() {
        use rand_chacha::rand_core::Rng;
        let zero = ToneParams::default();
        for i in 0..=1000 {
            let v = f64::from(i) / 1000.0;
            assert_eq!(zero.curve(v), v);
        }
        let mut r = crate::determinism::rng(19);
        let mut pick = || f64::from(r.next_u32() % 201) - 100.0;
        let mut cases = vec![all(100.0), all(-100.0)];
        for _ in 0..200 {
            cases.push(ToneParams {
                brightness: pick(),
                contrast: pick(),
                highlights: pick(),
                shadows: pick(),
                whites: pick(),
                blacks: pick(),
            });
        }
        for p in cases {
            let mut prev = 0.0;
            for i in 0..=2000 {
                let y = p.curve(f64::from(i) / 2000.0);
                assert!((0.0..=1.0).contains(&y), "{p:?}");
                assert!(y >= prev, "{p:?} {i}");
                prev = y;
            }
        }
    }

    /// 各段の向き：明るさ・白は明るく、黒は暗く、コントラストは 0.5 の上下を広げる。
    #[test]
    fn each_stage_moves_the_right_way() {
        let one = |f: fn(&mut ToneParams), v| {
            let mut p = ToneParams::default();
            f(&mut p);
            p.curve(v)
        };
        assert!(one(|p| p.brightness = 50.0, 0.4) > 0.4);
        assert!(one(|p| p.brightness = -50.0, 0.4) < 0.4);
        assert!(one(|p| p.contrast = 50.0, 0.3) < 0.3);
        assert!(one(|p| p.contrast = 50.0, 0.7) > 0.7);
        assert_eq!(one(|p| p.contrast = 50.0, 0.5), 0.5);
        assert!(one(|p| p.shadows = 50.0, 0.2) > 0.2);
        assert!(one(|p| p.highlights = -50.0, 0.8) < 0.8);
        assert_eq!(one(|p| p.whites = 100.0, 0.75), 1.0);
        assert_eq!(one(|p| p.blacks = -100.0, 0.25), 0.0);
        assert_eq!(one(|p| p.blacks = 100.0, 0.0), 0.25);
    }
}
