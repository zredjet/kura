//! `adjust.white_balance` v1：ホワイトバランス（docs/editing.md §19.2）。線形光で、利得 `g_R = 2^(k_t·t_T)`・
//! `g_G = 2^(−k_g·t_U)`・`g_B = 2^(−k_t·t_T)` を `n = 0.2126g_R + 0.7152g_G + 0.0722g_B` で割って掛け（灰色の輝度を保つ）、
//! 1 で切って符号化に戻す表の操作（チャンネルごとに独立）。色温度・色かぶりは元の光源によらない相対の値（ケルビンにしない）。
//! 恒等でない引数ではグレーを RGB に広げる。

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
use crate::ops::adjust::{self, Adjust, LUMA};
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, Tiles};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// 色温度の強さ k_t（`temperature` ±100 で R/B の比が 2^(±2k_t) 倍。凍結する）。
pub const K_T: f64 = 1.0;

/// 色かぶりの強さ k_g（`tint` ±100 で G が 2^(∓k_g) 倍。凍結する）。
pub const K_G: f64 = 0.25;

/// 引数（各 −100〜100）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct WhiteBalanceParams {
    /// 色温度（正で暖かく＝R を上げて B を下げる）。
    pub temperature: f64,
    /// 色かぶり（正でマゼンタ＝G を下げる）。
    pub tint: f64,
}

impl OpParams for WhiteBalanceParams {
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
            params: vec![pct("temperature"), pct("tint")],
        }
    }
}

impl WhiteBalanceParams {
    /// 線形光に掛ける (R, G, B) の倍率 `g_c / n`（0 の引数は冪を飛ばして利得 1）。
    pub fn factors(&self) -> [f64; 3] {
        let tt = self.temperature / 100.0;
        let tu = self.tint / 100.0;
        let (gr, gb) = if tt == 0.0 {
            (1.0, 1.0)
        } else {
            (math::pow(2.0, K_T * tt), math::pow(2.0, -K_T * tt))
        };
        let gg = if tu == 0.0 {
            1.0
        } else {
            math::pow(2.0, -K_G * tu)
        };
        let n = LUMA[0] * gr + LUMA[1] * gg + LUMA[2] * gb;
        [gr / n, gg / n, gb / n]
    }
}

impl Adjust for WhiteBalanceParams {
    const NAME: &'static str = WhiteBalance::ID;
    const LINEAR: bool = true;

    fn identity(&self) -> bool {
        self.temperature == 0.0 && self.tint == 0.0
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
        let six = adjust::sixteen(src);
        let f = self.factors();
        let luts = Luts::build(six, false, mon, |ch, c| {
            let k = f[ch.min(2)];
            lut::linear_entry(six, c, |l| math::min(l * k, 1.0))
        })?;
        lut::apply(src, out_fmt, &luts, mon, pick)
    }
}

/// ホワイトバランス。
pub struct WhiteBalance;

impl Op for WhiteBalance {
    const ID: &'static str = "adjust.white_balance";
    const VERSION: u16 = 1;
    type Params = WhiteBalanceParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &WhiteBalanceParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(
        p: &WhiteBalanceParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &WhiteBalanceParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<WhiteBalanceParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "warmer-rgba8-across-tiles",
                params: WhiteBalanceParams {
                    temperature: 45.0,
                    tint: -20.0,
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 131)],
            },
            Example {
                name: "cooler-rgb16",
                params: WhiteBalanceParams {
                    temperature: -100.0,
                    tint: 0.0,
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 132)],
            },
            Example {
                name: "tint-gray8-widens",
                params: WhiteBalanceParams {
                    temperature: 0.0,
                    tint: 70.0,
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 133)],
            },
            Example {
                name: "indexed-frames-palette",
                params: WhiteBalanceParams {
                    temperature: 30.0,
                    tint: 15.0,
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 134,
                }],
            },
            Example {
                name: "identity-grayA16",
                params: WhiteBalanceParams::default(),
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 135)],
            },
        ]
    }

    fn effect(p: &WhiteBalanceParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &WhiteBalanceParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &WhiteBalanceParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &WhiteBalanceParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imaging::linear::{encode, tables};

    fn wb(temperature: f64, tint: f64) -> WhiteBalanceParams {
        WhiteBalanceParams { temperature, tint }
    }

    /// 倍率は灰色の輝度を保ち（Σ w_c·f_c = 1）、色温度の ±100 で R/B の比が 2^(±2k_t) 倍、色かぶりの +100 で G/R が
    /// 2^(−k_g) 倍になる。0 の引数は利得 1。
    #[test]
    fn factors_keep_gray_luminance_and_follow_the_gains() {
        for (t, u) in [(100.0, 0.0), (-100.0, 0.0), (0.0, 100.0), (37.0, -64.0)] {
            let f = wb(t, u).factors();
            let y = LUMA[0] * f[0] + LUMA[1] * f[1] + LUMA[2] * f[2];
            assert!((y - 1.0).abs() < 1e-12, "{t} {u} {y}");
        }
        let f = wb(100.0, 0.0).factors();
        assert!((f[0] / f[2] - math::pow(2.0, 2.0 * K_T)).abs() < 1e-12);
        let f = wb(-100.0, 0.0).factors();
        assert!((f[2] / f[0] - math::pow(2.0, 2.0 * K_T)).abs() < 1e-12);
        let f = wb(0.0, 100.0).factors();
        assert_eq!(f[0], f[2]);
        assert!((f[1] / f[0] - math::pow(2.0, -K_G)).abs() < 1e-12);
        assert_eq!(wb(0.0, 0.0).factors(), [1.0, 1.0, 1.0]);
    }

    /// 表の項目は `encode(f32(min(dec[c]·f, 1)))`（線形光で掛けて 1 で切る）で、チャンネルごとに単調。
    #[test]
    fn tables_follow_the_linear_light_formula_and_are_monotone() {
        for six in [false, true] {
            let n = if six { 65_536u32 } else { 256 };
            for p in [wb(100.0, -100.0), wb(-100.0, 100.0), wb(12.0, 3.0)] {
                let f = p.factors();
                let t = tables(six);
                for (ch, k) in f.iter().enumerate() {
                    let mut prev = 0;
                    for c in 0..n {
                        let v = lut::linear_entry(six, c, |l| math::min(l * k, 1.0));
                        assert!(v >= prev, "{six} {ch} {c}");
                        prev = v;
                    }
                    let c = n / 3;
                    let l = math::min(f64::from(t.dec[c as usize]) * k, 1.0) as f32;
                    assert_eq!(
                        lut::linear_entry(six, c, |l| math::min(l * k, 1.0)),
                        encode(l, &t.enc)
                    );
                }
            }
        }
    }
}
