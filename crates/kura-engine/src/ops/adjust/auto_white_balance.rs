//! `adjust.auto_white_balance` v1：自動ホワイトバランス（docs/editing.md §19.3）。
//!
//! - 解析 `image.histogram` v1 を申告し（§11.2）、純粋関数 [`auto_white_balance_params`] で
//!   中間ビン（8〜247）の線形光平均から `adjust.white_balance`（`K_T = 1.0`, `K_G = 0.25`）の逆算解を求め、
//!   [`WhiteBalanceParams::raster`] と同じ表の操作で適用する。
//! - 1 枚の画像だけを受け付け（`Lift::None`）、グレー入力と `amount == 0` は常に恒等（解析を申告しない・グレーのまま保つ）。
//!   Indexed8 はパレットのみ書き換え、形式を保つ。
//! - プレビューのレベルは [`Preview::ScaledFullAnalysis`]（等倍入力で解析し、レベル k の画素へ LUT を適用する）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::analysis::image::histogram::{Histogram, HistogramOutput};
use crate::analysis::{Need, NoParams};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::imaging::{linear, pixels};
use crate::mapping::{SpaceMap, TimeMap};
use crate::math;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, expect_inputs, spec,
};
use crate::ops::adjust::{
    Adjust,
    white_balance::{K_G, K_T, WhiteBalanceParams},
};
use crate::ops::util::{image_of, warn_assumed_linear};
use crate::render::preview::Preview;
use crate::render::region::{Area, Reach};
use crate::shape::{Shape, ValueKind};
use crate::testgen::InputGen;
use crate::value::{Image, PixelFormat, Value};

/// 1 枚の画像だけの入力（持ち上げなし）。
const INPUTS: &[PortSpec] = &[PortSpec {
    name: "image",
    accepts: &[ValueKind::Image],
    optional: false,
}];

/// 自動ホワイトバランスの引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct AutoWhiteBalanceParams {
    /// 適用量（0〜100%、1 刻み、既定 100）。0 は恒等。
    pub amount: f64,
}

impl Default for AutoWhiteBalanceParams {
    fn default() -> Self {
        Self { amount: 100.0 }
    }
}

impl OpParams for AutoWhiteBalanceParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![spec(
                "amount",
                ParamKind::Float {
                    min: 0.0,
                    max: 100.0,
                    step: 1.0,
                },
                Unit::Percent,
                json!(100.0),
            )],
        }
    }
}

/// 1 チャンネルの中間ビン（8..=247）の線形光切り詰め平均。サンプル数 0 または非正・非有限なら None。
fn mid_linear_mean(bins: &[u64; 256], dec: &[f32]) -> Option<f64> {
    let mut num = 0.0f64;
    let mut den = 0u128;
    for b in 8..=247 {
        let n = bins[b];
        if n != 0 {
            num += f64::from(dec[b]) * (n as f64);
            den = den.saturating_add(u128::from(n));
        }
    }
    if den == 0 {
        return None;
    }
    let m = num / (den as f64);
    (m > 0.0 && m.is_finite()).then_some(m)
}

/// ヒストグラムから自動ホワイトバランスの [`WhiteBalanceParams`] を求める純粋関数（v1 に凍結。docs/editing.md §19.3）。
/// ホワイトバランスの［自動］ボタンと `adjust.auto_white_balance` v1 が共有する。
pub fn auto_white_balance_params(hist: &HistogramOutput, amount: f64) -> WhiteBalanceParams {
    if !amount.is_finite() || amount <= 0.0 {
        return WhiteBalanceParams::default();
    }
    let dec = &linear::tables(false).dec;
    let (Some(mr), Some(mg), Some(mb)) = (
        mid_linear_mean(&hist.r, dec),
        mid_linear_mean(&hist.g, dec),
        mid_linear_mean(&hist.b, dec),
    ) else {
        return WhiteBalanceParams::default();
    };
    // `t_u` は必ずクランプ前の `t_t` から計算する（ホワイトバランスの式の一意逆算）
    let tt = math::log2(mb / mr) / (2.0 * K_T);
    let tu = (math::log2(mg / mr) - K_T * tt) / K_G;
    let finish = |t: f64| {
        let v = t * (amount / 100.0) * 100.0;
        if v.is_finite() {
            v.clamp(-100.0, 100.0)
        } else {
            0.0
        }
    };
    WhiteBalanceParams {
        temperature: finish(tt),
        tint: finish(tu),
    }
}

/// 入力 0 がグレー形式か。
fn is_gray_input(inputs: &[Shape]) -> bool {
    matches!(inputs.first(), Some(Shape::Image { fmt, .. }) if pixels::is_gray(*fmt))
}

/// 自動ホワイトバランス。
pub struct AutoWhiteBalance;

impl Op for AutoWhiteBalance {
    const ID: &'static str = "adjust.auto_white_balance";
    const VERSION: u16 = 1;
    type Params = AutoWhiteBalanceParams;
    const NEEDS: &'static [(&'static str, u16)] = &[("image.histogram", 1)];

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn numeric_for(p: &AutoWhiteBalanceParams) -> Numeric {
        if p.amount == 0.0 {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn needs(p: &AutoWhiteBalanceParams, inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        if p.amount == 0.0 || is_gray_input(inputs) {
            return Ok(Vec::new());
        }
        if matches!(inputs.first(), Some(Shape::Image { .. })) {
            Ok(vec![Need::of::<Histogram>(0, &NoParams {})?])
        } else {
            Ok(Vec::new())
        }
    }

    fn infer(
        p: &AutoWhiteBalanceParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        if !p.amount.is_finite() || !(0.0..=100.0).contains(&p.amount) {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::OutOfRange,
                    "amount は 0〜100 の範囲で指定してください",
                )
                .param("amount"),
            ));
        }
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        Ok(Inferred {
            shape: Shape::Image { w, h, fmt },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: if p.amount == 0.0 || pixels::is_gray(fmt) {
                0
            } else {
                w.max().saturating_mul(h.max())
            },
        })
    }

    fn apply(
        p: &AutoWhiteBalanceParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        if cx.mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let img = image_of(inputs[0], Self::ID)?;
        if p.amount == 0.0 || pixels::is_gray(img.px.format()) {
            return Ok(Applied::value(inputs[0].clone()));
        }
        let hist = cx.analysis::<Histogram>(0, inputs[0], &NoParams {})?;
        let wb = auto_white_balance_params(&hist, p.amount);
        if wb.identity() {
            return Ok(Applied::value(inputs[0].clone()));
        }
        warn_assumed_linear(cx, &img.meta, None);
        let px = wb.raster(&img.px, img.px.format(), cx.mon, None)?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: img.meta.clone(),
        }))))
    }

    fn preview(_p: &AutoWhiteBalanceParams) -> Preview {
        Preview::ScaledFullAnalysis
    }

    fn preview_params(
        p: &AutoWhiteBalanceParams,
        _level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> AutoWhiteBalanceParams {
        p.clone()
    }

    fn reach(p: &AutoWhiteBalanceParams, inputs: &[Shape]) -> Reach {
        if p.amount == 0.0 || is_gray_input(inputs) {
            Reach::Same
        } else {
            Reach::Global
        }
    }

    fn effect(p: &AutoWhiteBalanceParams, inputs: &[Shape]) -> Area {
        if p.amount == 0.0 || is_gray_input(inputs) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn param_change(
        old: &AutoWhiteBalanceParams,
        new: &AutoWhiteBalanceParams,
        inputs: &[Shape],
    ) -> Area {
        if old == new || is_gray_input(inputs) {
            Area::Empty
        } else {
            Area::All
        }
    }

    fn examples() -> Vec<Example<AutoWhiteBalanceParams>> {
        vec![
            Example {
                name: "full-photo",
                params: AutoWhiteBalanceParams { amount: 100.0 },
                inputs: vec![InputGen::Photo {
                    w: 64,
                    h: 48,
                    seed: 71,
                }],
            },
            Example {
                name: "half-rgba8",
                params: AutoWhiteBalanceParams { amount: 50.0 },
                inputs: vec![InputGen::PixelSprite {
                    w: 48,
                    h: 36,
                    fmt: PixelFormat::Rgba8,
                    seed: 72,
                }],
            },
            Example {
                name: "rgb16-noise",
                params: AutoWhiteBalanceParams { amount: 80.0 },
                inputs: vec![InputGen::Noise {
                    w: 40,
                    h: 30,
                    fmt: PixelFormat::Rgb16,
                    seed: 73,
                }],
            },
            Example {
                name: "indexed8-palette",
                params: AutoWhiteBalanceParams { amount: 100.0 },
                inputs: vec![InputGen::Noise {
                    w: 31,
                    h: 19,
                    fmt: PixelFormat::Indexed8,
                    seed: 74,
                }],
            },
            Example {
                name: "gray8-stays-gray",
                params: AutoWhiteBalanceParams { amount: 100.0 },
                inputs: vec![InputGen::Noise {
                    w: 24,
                    h: 16,
                    fmt: PixelFormat::Gray8,
                    seed: 75,
                }],
            },
            Example {
                name: "identity",
                params: AutoWhiteBalanceParams { amount: 0.0 },
                inputs: vec![InputGen::Photo {
                    w: 32,
                    h: 24,
                    seed: 76,
                }],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 逆算した利得を (m_R, m_G, m_B) に掛けると 3 チャンネルが揃う（ホワイトバランスの式の正確な逆算）。
    #[test]
    fn inverse_equalizes_linear_means() {
        let mut h = HistogramOutput::default();
        // クランプ ±100 の内側に収まる色かぶり
        h.r[180] = 100;
        h.g[155] = 100;
        h.b[130] = 100;
        h.count = 100;
        let dec = &linear::tables(false).dec;
        let mr = f64::from(dec[180]);
        let mg = f64::from(dec[155]);
        let mb = f64::from(dec[130]);
        let wb = auto_white_balance_params(&h, 100.0);
        assert!(wb.temperature < 0.0 && wb.temperature > -100.0, "{wb:?}");
        assert!(wb.tint.abs() < 100.0, "{wb:?}");
        let [fr, fg, fb] = wb.factors();
        let (rr, gg, bb) = (mr * fr, mg * fg, mb * fb);
        assert!((rr - gg).abs() < 1e-12, "{rr} vs {gg}");
        assert!((rr - bb).abs() < 1e-12, "{rr} vs {bb}");
    }

    /// 中間ビン（8..=247）の外だけの画像は恒等。
    #[test]
    fn outside_mid_bins_yields_identity() {
        let mut h = HistogramOutput::default();
        h.r[0] = 50;
        h.r[255] = 50;
        h.g[128] = 100;
        h.b[128] = 100;
        h.count = 100;
        assert_eq!(
            auto_white_balance_params(&h, 100.0),
            WhiteBalanceParams::default()
        );
    }

    /// `t_T` が ±100 を超えてクランプされる強い色かぶりでも、`t_U` はクランプ前の `t_T` から計算される。
    #[test]
    fn tint_uses_unclamped_temperature() {
        let mut h = HistogramOutput::default();
        // R = 240, G = 128, B = 10 → m_B / m_R が極小で |t_T| > 1.0（±100 でクランプされる）
        h.r[240] = 100;
        h.g[128] = 100;
        h.b[10] = 100;
        h.count = 100;
        let dec = &linear::tables(false).dec;
        let (mr, mg, mb) = (f64::from(dec[240]), f64::from(dec[128]), f64::from(dec[10]));
        let tt_raw = math::log2(mb / mr) / (2.0 * K_T);
        assert!(tt_raw.abs() > 1.0);
        let tu_want = ((math::log2(mg / mr) - K_T * tt_raw) / K_G * 100.0).clamp(-100.0, 100.0);
        let got = auto_white_balance_params(&h, 100.0);
        assert_eq!(got.temperature, -100.0);
        assert!(
            (got.tint - tu_want).abs() < 1e-12,
            "{} vs {tu_want}",
            got.tint
        );
    }
}
