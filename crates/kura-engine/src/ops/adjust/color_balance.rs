//! `adjust.color_balance` v1：カラーバランス（docs/editing.md §19.2）。画素ごとに色を混ぜる操作（式を凍結する。
//! ADR-249 (8)）。入力の輝度 Y で、シャドウ・中間・ハイライトの重み `w_s = (1 − Y)²`・`w_m = 2Y(1 − Y)`・`w_h = Y²`
//! （和が 1）を作り、`Δ = k_b·(w_s·t_s + w_m·t_m + w_h·t_h)`（t は範囲ごとの (シアン–レッド, マゼンタ–グリーン,
//! イエロー–ブルー) / 100）を (R, G, B) に足す。輝度を保つなら、足したあとの輝度 Y′ との差 `Y − Y′` を 3 つに同じく
//! 足してから切る。恒等でない引数ではグレーを RGB に広げる。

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

/// 色の動きの強さ k_b（引数 ±100 でその範囲の重み 1 の画素が ±k_b 動く。凍結する）。
pub const K_B: f64 = 0.3;

/// 引数（範囲ごとに 3 つ、各 −100〜100。輝度を保つか）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct ColorBalanceParams {
    pub shadows_cyan_red: f64,
    pub shadows_magenta_green: f64,
    pub shadows_yellow_blue: f64,
    pub midtones_cyan_red: f64,
    pub midtones_magenta_green: f64,
    pub midtones_yellow_blue: f64,
    pub highlights_cyan_red: f64,
    pub highlights_magenta_green: f64,
    pub highlights_yellow_blue: f64,
    pub preserve_luminosity: bool,
}

impl Default for ColorBalanceParams {
    fn default() -> Self {
        Self {
            shadows_cyan_red: 0.0,
            shadows_magenta_green: 0.0,
            shadows_yellow_blue: 0.0,
            midtones_cyan_red: 0.0,
            midtones_magenta_green: 0.0,
            midtones_yellow_blue: 0.0,
            highlights_cyan_red: 0.0,
            highlights_magenta_green: 0.0,
            highlights_yellow_blue: 0.0,
            preserve_luminosity: true,
        }
    }
}

impl OpParams for ColorBalanceParams {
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
                pct("shadowsCyanRed"),
                pct("shadowsMagentaGreen"),
                pct("shadowsYellowBlue"),
                pct("midtonesCyanRed"),
                pct("midtonesMagentaGreen"),
                pct("midtonesYellowBlue"),
                pct("highlightsCyanRed"),
                pct("highlightsMagentaGreen"),
                pct("highlightsYellowBlue"),
                spec(
                    "preserveLuminosity",
                    ParamKind::Bool,
                    Unit::None,
                    json!(true),
                ),
            ],
        }
    }
}

impl ColorBalanceParams {
    /// 範囲ごとの (R, G, B) の動き t（引数 / 100）。順はシャドウ・中間・ハイライト。
    fn ranges(&self) -> [[f64; 3]; 3] {
        let t = |x: f64| x / 100.0;
        [
            [
                t(self.shadows_cyan_red),
                t(self.shadows_magenta_green),
                t(self.shadows_yellow_blue),
            ],
            [
                t(self.midtones_cyan_red),
                t(self.midtones_magenta_green),
                t(self.midtones_yellow_blue),
            ],
            [
                t(self.highlights_cyan_red),
                t(self.highlights_magenta_green),
                t(self.highlights_yellow_blue),
            ],
        ]
    }

    /// 画素の色（符号化された値 0〜1）に当てる（`ranges` は [`Self::ranges`]。切るのは戻すとき）。
    fn map_with(&self, t: &[[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
        let y = adjust::luma_f(v);
        let u = 1.0 - y;
        let (ws, wm, wh) = (u * u, 2.0 * y * u, y * y);
        let d = |c: usize| K_B * (ws * t[0][c] + wm * t[1][c] + wh * t[2][c]);
        let o = [v[0] + d(0), v[1] + d(1), v[2] + d(2)];
        if self.preserve_luminosity {
            let dy = y - adjust::luma_f(o);
            o.map(|c| c + dy)
        } else {
            o
        }
    }

    /// 画素の色（符号化された値 0〜1）に当てる。
    pub fn map(&self, v: [f64; 3]) -> [f64; 3] {
        self.map_with(&self.ranges(), v)
    }
}

impl Adjust for ColorBalanceParams {
    const NAME: &'static str = ColorBalance::ID;

    fn identity(&self) -> bool {
        self.ranges().iter().flatten().all(|t| *t == 0.0)
    }

    fn widen(&self) -> bool {
        true
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        let t = self.ranges();
        adjust::mix(src, out_fmt, mon, pick, |v| self.map_with(&t, v))
    }
}

/// カラーバランス。
pub struct ColorBalance;

impl Op for ColorBalance {
    const ID: &'static str = "adjust.color_balance";
    const VERSION: u16 = 1;
    type Params = ColorBalanceParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &ColorBalanceParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(
        p: &ColorBalanceParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &ColorBalanceParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<ColorBalanceParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "teal-orange-rgba8-across-tiles",
                params: ColorBalanceParams {
                    shadows_cyan_red: -40.0,
                    shadows_yellow_blue: 35.0,
                    highlights_cyan_red: 30.0,
                    highlights_yellow_blue: -45.0,
                    midtones_magenta_green: 10.0,
                    ..ColorBalanceParams::default()
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 161)],
            },
            Example {
                name: "free-luminosity-rgb16",
                params: ColorBalanceParams {
                    midtones_cyan_red: 80.0,
                    midtones_magenta_green: -100.0,
                    highlights_magenta_green: 55.0,
                    preserve_luminosity: false,
                    ..ColorBalanceParams::default()
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 162)],
            },
            Example {
                name: "gray8-widens",
                params: ColorBalanceParams {
                    shadows_magenta_green: 60.0,
                    highlights_yellow_blue: 25.0,
                    ..ColorBalanceParams::default()
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 163)],
            },
            Example {
                name: "indexed-frames-palette",
                params: ColorBalanceParams {
                    midtones_yellow_blue: -70.0,
                    ..ColorBalanceParams::default()
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 164,
                }],
            },
            Example {
                name: "identity-without-luminosity-rgb8",
                params: ColorBalanceParams {
                    preserve_luminosity: false,
                    ..ColorBalanceParams::default()
                },
                inputs: vec![noise(19, 23, PixelFormat::Rgb8, 165)],
            },
        ]
    }

    fn effect(p: &ColorBalanceParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &ColorBalanceParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &ColorBalanceParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &ColorBalanceParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 重みは和が 1 で、シャドウの動きは暗い所、ハイライトの動きは明るい所に効く。輝度を保つと、切る前の輝度が
    /// 入力と同じ。
    #[test]
    fn weights_target_ranges_and_luminosity_is_kept() {
        let shadows = ColorBalanceParams {
            shadows_cyan_red: 100.0,
            preserve_luminosity: false,
            ..ColorBalanceParams::default()
        };
        let dark = [0.1, 0.1, 0.1];
        let light = [0.9, 0.9, 0.9];
        let dr = |p: &ColorBalanceParams, v: [f64; 3]| p.map(v)[0] - v[0];
        let y = adjust::luma_f(dark);
        assert!((dr(&shadows, dark) - K_B * (1.0 - y) * (1.0 - y)).abs() < 1e-15);
        assert!(dr(&shadows, dark) > 10.0 * dr(&shadows, light));
        let highlights = ColorBalanceParams {
            highlights_yellow_blue: -100.0,
            preserve_luminosity: false,
            ..ColorBalanceParams::default()
        };
        let db = |v: [f64; 3]| highlights.map(v)[2] - v[2];
        assert!(db(light) < 0.0 && db(light).abs() > 10.0 * db(dark).abs());
        // 中間の重みは Y = 0.5 で 0.5（3 つの重みの和は 1）
        let mid = ColorBalanceParams {
            midtones_magenta_green: 100.0,
            preserve_luminosity: false,
            ..ColorBalanceParams::default()
        };
        let v = [0.5; 3];
        assert!((mid.map(v)[1] - (0.5 + K_B * 0.5)).abs() < 1e-12);
        let keep = ColorBalanceParams {
            midtones_cyan_red: 60.0,
            highlights_magenta_green: -40.0,
            shadows_yellow_blue: 75.0,
            ..ColorBalanceParams::default()
        };
        for v in [[0.2, 0.5, 0.7], [0.9, 0.1, 0.4], [0.33, 0.33, 0.33]] {
            let o = keep.map(v);
            assert!(
                (adjust::luma_f(o) - adjust::luma_f(v)).abs() < 1e-12,
                "{v:?}"
            );
        }
    }

    /// 9 つがすべて 0 なら、輝度を保つかによらず恒等。
    #[test]
    fn identity_ignores_preserve_luminosity() {
        for preserve_luminosity in [false, true] {
            let p = ColorBalanceParams {
                preserve_luminosity,
                ..ColorBalanceParams::default()
            };
            assert!(p.identity());
        }
        assert!(
            !ColorBalanceParams {
                highlights_cyan_red: 1.0,
                ..ColorBalanceParams::default()
            }
            .identity()
        );
    }
}
