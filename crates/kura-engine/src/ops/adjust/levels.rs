//! `adjust.levels` v1：レベル（docs/editing.md §19.2）。チャンネルごとに `x = clamp((v − ib)/(iw − ib))`、
//! `v′ = ob + (ow − ob)·x^(1/γ)`。R・G・B のチャンネルを先に、全体（`master`）を後に f64 のまま重ねた表の操作。
//! R・G・B がどれも既定ならグレーはグレーのまま、どれかが既定でなければ RGB に広げる。γ = 1 は冪をスキップする（式の上でも恒等）。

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

/// 入力の黒と白の最小の差（f64 では隣り合う 8 ビットの値の差が 1/255 を下回ることがあるので、半分の幅で比べる）。
pub const MIN_INPUT_SPAN: f64 = 0.5 / 255.0;

/// チャンネル 1 つのレベル（`ParamKind::Levels`）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct LevelsChannel {
    pub in_black: f64,
    pub in_white: f64,
    pub gamma: f64,
    pub out_black: f64,
    pub out_white: f64,
}

impl Default for LevelsChannel {
    fn default() -> Self {
        Self {
            in_black: 0.0,
            in_white: 1.0,
            gamma: 1.0,
            out_black: 0.0,
            out_white: 1.0,
        }
    }
}

impl LevelsChannel {
    /// 範囲の中か（値は 0〜1 の有限の数、gamma は 0.1〜10、`iw − ib ≥ 0.5/255`。`ob > ow` は許す）。
    pub fn valid(&self) -> bool {
        let unit = |x: f64| x.is_finite() && (0.0..=1.0).contains(&x);
        unit(self.in_black)
            && unit(self.in_white)
            && unit(self.out_black)
            && unit(self.out_white)
            && self.gamma.is_finite()
            && (0.1..=10.0).contains(&self.gamma)
            && self.in_white - self.in_black >= MIN_INPUT_SPAN
    }

    /// 既定（恒等）か。
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// v（0〜1）に適用する。
    pub fn map(&self, v: f64) -> f64 {
        if self.is_default() {
            return v;
        }
        let x = lut::clamp01((v - self.in_black) / (self.in_white - self.in_black));
        let x = if self.gamma == 1.0 || x == 0.0 {
            x
        } else {
            math::pow(x, 1.0 / self.gamma)
        };
        self.out_black + (self.out_white - self.out_black) * x
    }
}

/// `ParamKind::Levels` の値が範囲の外か（読めない形は false。型の違いは serde の読みに任せる）。
pub fn out_of_range(v: &serde_json::Value) -> bool {
    serde_json::from_value::<LevelsChannel>(v.clone()).is_ok_and(|c| !c.valid())
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct LevelsParams {
    pub master: LevelsChannel,
    pub red: LevelsChannel,
    pub green: LevelsChannel,
    pub blue: LevelsChannel,
}

impl OpParams for LevelsParams {
    fn schema() -> ParamSchema {
        let ch = |key| {
            spec(
                key,
                ParamKind::Levels,
                Unit::None,
                json!({ "inBlack": 0.0, "inWhite": 1.0, "gamma": 1.0, "outBlack": 0.0, "outWhite": 1.0 }),
            )
        };
        ParamSchema {
            params: vec![ch("master"), ch("red"), ch("green"), ch("blue")],
        }
    }
}

impl LevelsParams {
    /// チャンネル ch（0 = R・1 = G・2 = B）の値 v に、チャンネルを先に、全体を後に適用する。
    pub fn map(&self, ch: usize, v: f64) -> f64 {
        let c = match ch {
            0 => &self.red,
            1 => &self.green,
            _ => &self.blue,
        };
        self.master.map(c.map(v))
    }
}

impl Adjust for LevelsParams {
    const NAME: &'static str = Levels::ID;

    fn identity(&self) -> bool {
        *self == Self::default()
    }

    fn widen(&self) -> bool {
        !(self.red.is_default() && self.green.is_default() && self.blue.is_default())
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        adjust::encoded_luts(src, out_fmt, mon, pick, !self.widen(), |ch, v| {
            self.map(ch, v)
        })
    }
}

/// レベル。
pub struct Levels;

impl Op for Levels {
    const ID: &'static str = "adjust.levels";
    const VERSION: u16 = 1;
    type Params = LevelsParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &LevelsParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &LevelsParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &LevelsParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<LevelsParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        let lv = |ib, iw, gamma, ob, ow| LevelsChannel {
            in_black: ib,
            in_white: iw,
            gamma,
            out_black: ob,
            out_white: ow,
        };
        vec![
            Example {
                name: "master-rgba8-across-tiles",
                params: LevelsParams {
                    master: lv(0.1, 0.85, 1.4, 0.05, 0.95),
                    ..LevelsParams::default()
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 81)],
            },
            Example {
                name: "channels-rgb16",
                params: LevelsParams {
                    master: lv(0.0, 0.9, 0.8, 0.0, 1.0),
                    red: lv(0.2, 1.0, 1.0, 0.0, 1.0),
                    blue: lv(0.0, 1.0, 2.5, 0.1, 0.9),
                    ..LevelsParams::default()
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 82)],
            },
            Example {
                name: "gray8-widens-for-a-channel",
                params: LevelsParams {
                    green: lv(0.0, 1.0, 1.0, 1.0, 0.0),
                    ..LevelsParams::default()
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 83)],
            },
            Example {
                name: "grayA16-stays-gray-for-master",
                params: LevelsParams {
                    master: lv(0.25, 0.75, 0.5, 0.0, 1.0),
                    ..LevelsParams::default()
                },
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 84)],
            },
            Example {
                name: "indexed-frames-palette",
                params: LevelsParams {
                    master: lv(0.05, 0.6, 1.0, 0.2, 1.0),
                    red: lv(0.0, 0.5, 1.0, 0.0, 1.0),
                    ..LevelsParams::default()
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 85,
                }],
            },
        ]
    }

    fn effect(p: &LevelsParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &LevelsParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &LevelsParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &LevelsParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::render_single;

    /// 範囲：0〜1・gamma 0.1〜10・入力の黒と白の差は 0.5/255 以上（隣り合う 8 ビットの値は通る）。出力の反転は通る。
    #[test]
    fn ranges_and_the_input_span() {
        let schema = LevelsParams::schema();
        let ok = |v: serde_json::Value| schema.check_ranges(&json!({ "master": v })).is_empty();
        assert!(ok(json!({})));
        assert!(ok(json!({ "outBlack": 1.0, "outWhite": 0.0 })));
        assert!(ok(json!({ "gamma": 0.1 })));
        assert!(ok(json!({ "gamma": 10 })));
        for b in 0..255u32 {
            let (ib, iw) = (f64::from(b) / 255.0, f64::from(b + 1) / 255.0);
            assert!(ok(json!({ "inBlack": ib, "inWhite": iw })), "{b}");
        }
        for bad in [
            json!({ "inBlack": 0.5, "inWhite": 0.5 }),
            json!({ "inBlack": 0.6, "inWhite": 0.5 }),
            json!({ "gamma": 0.09 }),
            json!({ "gamma": 10.5 }),
            json!({ "outWhite": 1.01 }),
            json!({ "inBlack": -0.01 }),
        ] {
            assert!(!ok(bad.clone()), "{bad}");
        }
        // 型の違い・未知の項目は読みで拒否する（範囲では見ない）
        assert!(ok(json!({ "gamma": "x" })));
        assert!(
            render_single(
                Levels::ID,
                1,
                json!({ "master": { "gama": 1.0 } }),
                &[InputGen::Noise {
                    w: 2,
                    h: 2,
                    fmt: PixelFormat::Rgb8,
                    seed: 1
                }]
            )
            .is_err()
        );
    }

    /// 単調な引数（ob ≤ ow）の表は単調で、チャンネルを先に、全体を後に適用する。
    #[test]
    fn monotone_and_channel_then_master() {
        let p = LevelsParams {
            master: LevelsChannel {
                in_black: 0.1,
                in_white: 0.7,
                gamma: 1.7,
                out_black: 0.05,
                out_white: 0.9,
            },
            red: LevelsChannel {
                gamma: 0.4,
                ..LevelsChannel::default()
            },
            ..LevelsParams::default()
        };
        for ch in 0..3 {
            let mut prev = -1.0;
            for i in 0..=1000 {
                let v = p.map(ch, f64::from(i) / 1000.0);
                assert!(v >= prev);
                prev = v;
            }
        }
        let v = 0.3;
        assert_eq!(p.map(0, v), p.master.map(p.red.map(v)));
        assert_eq!(p.map(1, v), p.master.map(v));
        // 順で値が変わる組を手計算で求めた値と比べる：R の入力の白 0.5・全体の γ 2 で v = 0.25 は、R が先なら
        // 0.25/0.5 = 0.5 → 0.5^(1/2) ≈ 0.7071、全体が先なら 0.25^(1/2) = 0.5 → 0.5/0.5 = 1
        let q = LevelsParams {
            master: LevelsChannel {
                gamma: 2.0,
                ..LevelsChannel::default()
            },
            red: LevelsChannel {
                in_white: 0.5,
                ..LevelsChannel::default()
            },
            ..LevelsParams::default()
        };
        assert!(
            (q.map(0, 0.25) - 0.5f64.sqrt()).abs() < 1e-12,
            "{}",
            q.map(0, 0.25)
        );
        assert!((q.map(1, 0.25) - 0.5).abs() < 1e-12);
    }

    /// 単調な引数（ob ≤ ow）なら、ChaCha8 で選んだどの引数でも 8・16 ビットの表は単調で 0〜M に収まる。γ の両端と、
    /// 入力の黒と白の差が許す最小（0.5/255）ちょうどの組も含める。
    #[test]
    fn random_parameters_keep_tables_monotone() {
        use rand_chacha::rand_core::Rng;
        let mut r = crate::determinism::rng(29);
        let mut unit = || f64::from(r.next_u32()) / f64::from(u32::MAX);
        let channel = |u: &mut dyn FnMut() -> f64| {
            let (a, b) = (u(), u());
            let in_black = a * (1.0 - MIN_INPUT_SPAN);
            let in_white = in_black + MIN_INPUT_SPAN + b * (1.0 - in_black - MIN_INPUT_SPAN);
            let gamma = match (u() * 4.0) as u32 {
                0 => 0.1,
                1 => 10.0,
                _ => 0.1 + u() * 9.9,
            };
            let (c, d) = (u(), u());
            LevelsChannel {
                in_black,
                in_white: math::min(in_white, 1.0),
                gamma,
                out_black: math::min(c, d),
                out_white: math::max(c, d),
            }
        };
        let mut cases = vec![LevelsParams {
            master: LevelsChannel {
                // 差がちょうど 0.5/255（黒を 0 にして、浮動小数の差が丸めで最小を割らないように）
                in_black: 0.0,
                in_white: MIN_INPUT_SPAN,
                gamma: 0.1,
                ..LevelsChannel::default()
            },
            red: LevelsChannel {
                gamma: 10.0,
                ..LevelsChannel::default()
            },
            ..LevelsParams::default()
        }];
        for _ in 0..120 {
            cases.push(LevelsParams {
                master: channel(&mut unit),
                red: channel(&mut unit),
                green: channel(&mut unit),
                blue: channel(&mut unit),
            });
        }
        for p in &cases {
            for c in [&p.master, &p.red, &p.green, &p.blue] {
                assert!(c.valid(), "{c:?}");
            }
            for six in [false, true] {
                let m: u32 = if six { 65535 } else { 255 };
                for ch in 0..3 {
                    let mut prev = 0;
                    for c in 0..=m {
                        let v = f64::from(c) / f64::from(m);
                        let q = lut::quantize(six, p.map(ch, v));
                        assert!(q >= prev && q <= m, "{p:?} {ch} {c}");
                        prev = q;
                    }
                }
            }
        }
    }

    /// グレーは R・G・B が既定ならグレーのまま、どれかが既定でなければ RGB に広げる（値は R = G = B を入れたもの）。
    #[test]
    fn gray_stays_or_widens() {
        let run = |params: serde_json::Value| {
            let Value::Image(img) = render_single(
                Levels::ID,
                1,
                params,
                &[InputGen::Noise {
                    w: 5,
                    h: 4,
                    fmt: PixelFormat::GrayA8,
                    seed: 3,
                }],
            )
            .unwrap() else {
                panic!()
            };
            img
        };
        assert_eq!(
            run(json!({ "master": { "gamma": 2.0 } })).px.format(),
            PixelFormat::GrayA8
        );
        let img = run(json!({ "blue": { "outBlack": 1.0, "outWhite": 0.0 } }));
        assert_eq!(img.px.format(), PixelFormat::Rgba8);
        let src = InputGen::Noise {
            w: 5,
            h: 4,
            fmt: PixelFormat::GrayA8,
            seed: 3,
        }
        .generate()
        .unwrap();
        let Value::Image(src) = src else { panic!() };
        let (s, o) = (src.px.pixel(2, 3).unwrap(), img.px.pixel(2, 3).unwrap());
        assert_eq!(o, &[s[0], s[0], 255 - s[0], s[1]]);
    }
}
