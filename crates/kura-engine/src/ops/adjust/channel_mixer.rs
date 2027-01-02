//! `adjust.channel_mixer` v1：チャンネルミキサー（docs/editing.md §19.2）。画素ごとに色を混ぜる操作（式を凍結する。
//! ADR-249 (8)）。出力のチャンネルごとに `v′_o = m_or·v_r + m_og·v_g + m_ob·v_b + k_o`（m・k は行の値 / 100。左から足す）
//! を求めて切る。色のモードは R・G・B の 3 行、モノクロは `gray` の 1 行の値を R・G・B に書く（RGB の入力は形式を変えず、
//! グレーの入力はグレーのまま）。色のモードの恒等でない引数ではグレーを RGB に広げる。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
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

/// 出力の行 1 つ（`ParamKind::MixerRow`。%）。行ごとに既定が違うので、4 つの項目は欠かせない。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixerRow {
    /// 入力の R の割合（−200〜200）。
    pub r: f64,
    /// 入力の G の割合（−200〜200）。
    pub g: f64,
    /// 入力の B の割合（−200〜200）。
    pub b: f64,
    /// 足す定数（−100〜100）。
    pub constant: f64,
}

impl MixerRow {
    const fn new(r: f64, g: f64, b: f64) -> Self {
        Self {
            r,
            g,
            b,
            constant: 0.0,
        }
    }

    /// 範囲の中か（有限の数で、r・g・b は −200〜200、constant は −100〜100）。
    pub fn valid(&self) -> bool {
        let within = |x: f64, lim: f64| x.is_finite() && (-lim..=lim).contains(&x);
        within(self.r, 200.0)
            && within(self.g, 200.0)
            && within(self.b, 200.0)
            && within(self.constant, 100.0)
    }

    /// JSON の既定値。
    fn json(&self) -> serde_json::Value {
        json!({ "r": self.r, "g": self.g, "b": self.b, "constant": self.constant })
    }

    /// 掛ける係数 (m_r, m_g, m_b, k)（値 / 100）。
    fn coefficients(&self) -> [f64; 4] {
        [
            self.r / 100.0,
            self.g / 100.0,
            self.b / 100.0,
            self.constant / 100.0,
        ]
    }
}

/// `ParamKind::MixerRow` の値が範囲の外か（読めない形は false。型の違い・欠けた項目は serde の読みに任せる）。
pub fn out_of_range(v: &serde_json::Value) -> bool {
    serde_json::from_value::<MixerRow>(v.clone()).is_ok_and(|r| !r.valid())
}

/// 既定の R の行（単位の行列）。
const RED: MixerRow = MixerRow::new(100.0, 0.0, 0.0);
/// 既定の G の行。
const GREEN: MixerRow = MixerRow::new(0.0, 100.0, 0.0);
/// 既定の B の行。
const BLUE: MixerRow = MixerRow::new(0.0, 0.0, 100.0);
/// モノクロの既定（Rec. 709 の輝度の係数の %）。
const GRAY: MixerRow = MixerRow::new(21.26, 71.52, 7.22);

/// モード。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum MixerMode {
    /// R・G・B の 3 行。
    #[default]
    Color,
    /// `gray` の 1 行を R・G・B に。
    Monochrome,
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ChannelMixerParams {
    pub mode: MixerMode,
    pub red: MixerRow,
    pub green: MixerRow,
    pub blue: MixerRow,
    pub gray: MixerRow,
}

impl Default for ChannelMixerParams {
    fn default() -> Self {
        Self {
            mode: MixerMode::Color,
            red: RED,
            green: GREEN,
            blue: BLUE,
            gray: GRAY,
        }
    }
}

/// 色のモードの引数を出す条件。
const COLOR: &[&str] = &["color"];
/// モノクロの引数を出す条件。
const MONOCHROME: &[&str] = &["monochrome"];

impl OpParams for ChannelMixerParams {
    fn schema() -> ParamSchema {
        let row = |key, d: MixerRow| spec(key, ParamKind::MixerRow, Unit::Percent, d.json());
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum {
                        values: &["color", "monochrome"],
                    },
                    Unit::None,
                    json!("color"),
                ),
                row("red", RED).when("mode", COLOR),
                row("green", GREEN).when("mode", COLOR),
                row("blue", BLUE).when("mode", COLOR),
                row("gray", GRAY).when("mode", MONOCHROME),
            ],
        }
    }
}

/// 行の係数を掛けて足す（`m_r·v_r + m_g·v_g + m_b·v_b + k` を左から。切るのは戻すとき）。
fn dot(c: &[f64; 4], v: [f64; 3]) -> f64 {
    c[0] * v[0] + c[1] * v[1] + c[2] * v[2] + c[3]
}

/// 3 つの行を画素の色に適用する（(R, G, B) の順）。
fn map_with(m: &[[f64; 4]; 3], v: [f64; 3]) -> [f64; 3] {
    [dot(&m[0], v), dot(&m[1], v), dot(&m[2], v)]
}

impl ChannelMixerParams {
    /// 適用する行の係数（色のモードは R・G・B、モノクロは `gray` を 3 つ）。
    fn rows(&self) -> [[f64; 4]; 3] {
        match self.mode {
            MixerMode::Color => [
                self.red.coefficients(),
                self.green.coefficients(),
                self.blue.coefficients(),
            ],
            MixerMode::Monochrome => [self.gray.coefficients(); 3],
        }
    }

    /// 画素の色（符号化された値 0〜1）に適用する。
    pub fn map(&self, v: [f64; 3]) -> [f64; 3] {
        map_with(&self.rows(), v)
    }
}

impl Adjust for ChannelMixerParams {
    const NAME: &'static str = ChannelMixer::ID;

    fn identity(&self) -> bool {
        self.mode == MixerMode::Color && self.red == RED && self.green == GREEN && self.blue == BLUE
    }

    fn widen(&self) -> bool {
        self.mode == MixerMode::Color
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        let m = self.rows();
        adjust::mix(src, out_fmt, mon, pick, |v| map_with(&m, v))
    }
}

/// チャンネルミキサー。
pub struct ChannelMixer;

impl Op for ChannelMixer {
    const ID: &'static str = "adjust.channel_mixer";
    const VERSION: u16 = 1;
    type Params = ChannelMixerParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &ChannelMixerParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(
        p: &ChannelMixerParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &ChannelMixerParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<ChannelMixerParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        let row = |r, g, b, constant| MixerRow { r, g, b, constant };
        vec![
            Example {
                name: "swap-and-offset-rgba8-across-tiles",
                params: ChannelMixerParams {
                    red: row(20.0, 90.0, -10.0, 5.0),
                    blue: row(-50.0, 0.0, 150.0, -12.0),
                    ..ChannelMixerParams::default()
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 171)],
            },
            Example {
                name: "extremes-rgb16",
                params: ChannelMixerParams {
                    red: row(200.0, -200.0, 0.0, 100.0),
                    green: row(-200.0, 200.0, 200.0, -100.0),
                    blue: row(33.3, 33.3, 33.4, 0.0),
                    ..ChannelMixerParams::default()
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 172)],
            },
            Example {
                name: "monochrome-rgb8-keeps-format",
                params: ChannelMixerParams {
                    mode: MixerMode::Monochrome,
                    gray: row(40.0, 40.0, 20.0, 0.0),
                    ..ChannelMixerParams::default()
                },
                inputs: vec![noise(29, 23, PixelFormat::Rgb8, 173)],
            },
            Example {
                name: "monochrome-grayA16-stays-gray",
                params: ChannelMixerParams {
                    mode: MixerMode::Monochrome,
                    ..ChannelMixerParams::default()
                },
                inputs: vec![noise(27, 31, PixelFormat::GrayA16, 174)],
            },
            Example {
                name: "color-gray8-widens",
                params: ChannelMixerParams {
                    green: row(0.0, 60.0, 0.0, 20.0),
                    ..ChannelMixerParams::default()
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 175)],
            },
            Example {
                name: "indexed-frames-palette",
                params: ChannelMixerParams {
                    red: row(0.0, 0.0, 100.0, 0.0),
                    blue: row(100.0, 0.0, 0.0, 0.0),
                    ..ChannelMixerParams::default()
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 176,
                }],
            },
            Example {
                name: "identity-rgba8",
                params: ChannelMixerParams {
                    gray: row(10.0, 10.0, 10.0, 0.0),
                    ..ChannelMixerParams::default()
                },
                inputs: vec![noise(19, 23, PixelFormat::Rgba8, 177)],
            },
        ]
    }

    fn effect(p: &ChannelMixerParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &ChannelMixerParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &ChannelMixerParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &ChannelMixerParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::IssueCode;
    use crate::imaging::lut;

    /// 単位の行は値を変えず（係数 1・0 の積と和は丸めない）、行を入れ替えればチャンネルが入れ替わる。モノクロの既定は
    /// 輝度の係数。
    #[test]
    fn rows_mix_channels() {
        let v = [0.3, 0.6, 0.9];
        let unit = ChannelMixerParams::default();
        assert_eq!(unit.map(v), v);
        let swap = ChannelMixerParams {
            red: BLUE,
            blue: RED,
            ..ChannelMixerParams::default()
        };
        assert_eq!(swap.map(v), [0.9, 0.6, 0.3]);
        let mono = ChannelMixerParams {
            mode: MixerMode::Monochrome,
            ..ChannelMixerParams::default()
        };
        let o = mono.map(v);
        assert!((o[0] - adjust::luma_f(v)).abs() < 1e-15);
        assert!(o[0] == o[1] && o[1] == o[2]);
        let offset = ChannelMixerParams {
            green: MixerRow {
                constant: -100.0,
                ..GREEN
            },
            ..ChannelMixerParams::default()
        };
        assert_eq!(lut::quantize(false, offset.map(v)[1]), 0);
    }

    /// 範囲の外・欠けた項目・未知の項目を拒否する（欠けた項目は読みで、範囲は `out_of_range` で）。
    #[test]
    fn rows_are_checked() {
        assert!(!out_of_range(
            &json!({ "r": 200, "g": -200, "b": 0, "constant": 100 })
        ));
        assert!(out_of_range(
            &json!({ "r": 200.5, "g": 0, "b": 0, "constant": 0 })
        ));
        assert!(out_of_range(
            &json!({ "r": 0, "g": 0, "b": 0, "constant": -101 })
        ));
        assert!(serde_json::from_value::<MixerRow>(json!({ "r": 1, "g": 0, "b": 0 })).is_err());
        assert!(
            serde_json::from_value::<MixerRow>(
                json!({ "r": 1, "g": 0, "b": 0, "constant": 0, "x": 1 })
            )
            .is_err()
        );
        // エンジンの読み込みでも、欠けた項目は引数のエラー、範囲の外は範囲の指摘になる
        let code = |raw: serde_json::Value| {
            let engine = crate::render::Engine::new().unwrap();
            let g = crate::test_helpers::single_node_graph(ChannelMixer::ID, 1, raw).unwrap();
            let shape = Shape::Image {
                w: crate::shape::Dim::Exact(4),
                h: crate::shape::Dim::Exact(4),
                fmt: PixelFormat::Rgb8,
            };
            let shapes = std::collections::BTreeMap::from([(crate::doc::InputId(0), shape)]);
            engine.compile(&g, &shapes).err().map(|i| i.0[0].code)
        };
        assert_eq!(
            code(json!({ "red": { "r": 50.0, "g": 50.0, "b": 0.0 } })),
            Some(IssueCode::BadParams)
        );
        assert_eq!(
            code(json!({ "red": { "r": 250.0, "g": 0.0, "b": 0.0, "constant": 0.0 } })),
            Some(IssueCode::OutOfRange)
        );
        assert_eq!(
            code(json!({ "red": { "r": 50.0, "g": 50.0, "b": 0.0, "constant": 0.0 } })),
            None
        );
        // 引数の欠けた行は行ごとの既定
        let p: ChannelMixerParams =
            serde_json::from_value(json!({ "mode": "monochrome" })).unwrap();
        assert_eq!(p.red, RED);
        assert_eq!(p.gray, GRAY);
    }
}
