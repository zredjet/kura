//! `adjust.auto_levels` v1：自動レベル（docs/editing.md §19.3）。
//!
//! - 解析 `image.histogram` v1 を申告し（§11.2）、純粋関数 [`auto_levels_params`] で [`LevelsParams`] を求めて
//!   符号化値の LUT で適用する（`gamma` は常に 1.0）。
//! - 1 枚の画像だけを受け付け（`Lift::None`）、グレー入力はグレーのまま保つ（R = G = B = Y のため `perChannel: true`
//!   でも全チャンネル同じ写像になる）。Indexed8 はパレットのみ書き換え、形式を保つ。
//! - プレビューのレベルは [`Preview::ScaledFullAnalysis`]（等倍入力で解析し、レベル k の画素へ LUT を適用する）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::analysis::image::histogram::{Histogram, HistogramOutput};
use crate::analysis::{Need, NoParams};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::imaging::pixels;
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, expect_inputs, spec,
};
use crate::ops::adjust::{
    self, Adjust,
    levels::{LevelsChannel, LevelsParams},
};
use crate::ops::util::image_of;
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

/// 自動レベルの引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct AutoLevelsParams {
    /// 上下から切り捨てる画素の割合（%、0〜10、0.01 刻み、既定 0.1）。
    pub clip: f64,
    /// 真なら R・G・B 各チャンネル個別に伸ばし、偽なら輝度 Y から `master` のみ伸ばす。
    pub per_channel: bool,
}

impl Default for AutoLevelsParams {
    fn default() -> Self {
        Self {
            clip: 0.1,
            per_channel: false,
        }
    }
}

impl OpParams for AutoLevelsParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "clip",
                    ParamKind::Float {
                        min: 0.0,
                        max: 10.0,
                        step: 0.01,
                    },
                    Unit::Percent,
                    json!(0.1),
                ),
                spec("perChannel", ParamKind::Bool, Unit::None, json!(false)),
            ],
        }
    }
}

/// 1 チャンネル分の自動レベル区間（`threshold = clip_bp * N`）。端の条件は恒等に落とす。
fn channel_levels(bins: &[u64; 256], threshold: u128) -> LevelsChannel {
    let mut cum = 0u128;
    let mut b_lo = None;
    for (b, &n) in bins.iter().enumerate() {
        cum = cum.saturating_add(u128::from(n));
        if cum.saturating_mul(10_000) > threshold {
            b_lo = Some(b);
            break;
        }
    }
    let mut cum = 0u128;
    let mut b_hi = None;
    for (b, &n) in bins.iter().enumerate().rev() {
        cum = cum.saturating_add(u128::from(n));
        if cum.saturating_mul(10_000) > threshold {
            b_hi = Some(b);
            break;
        }
    }
    match (b_lo, b_hi) {
        (Some(lo), Some(hi)) if hi > lo => LevelsChannel {
            in_black: lo as f64 / 255.0,
            in_white: hi as f64 / 255.0,
            gamma: 1.0,
            out_black: 0.0,
            out_white: 1.0,
        },
        _ => LevelsChannel::default(),
    }
}

/// ヒストグラムから自動レベルの [`LevelsParams`] を求める純粋関数（v1 に凍結。docs/editing.md §19.3）。
/// レベルの［自動］ボタンと `adjust.auto_levels` v1 が共有する。
pub fn auto_levels_params(hist: &HistogramOutput, clip: f64, per_channel: bool) -> LevelsParams {
    if hist.count == 0 || !clip.is_finite() {
        return LevelsParams::default();
    }
    let clip_bp = (clip.clamp(0.0, 10.0) * 100.0 + 0.5).floor() as u64;
    let threshold = u128::from(clip_bp).saturating_mul(u128::from(hist.count));
    if per_channel {
        LevelsParams {
            master: LevelsChannel::default(),
            red: channel_levels(&hist.r, threshold),
            green: channel_levels(&hist.g, threshold),
            blue: channel_levels(&hist.b, threshold),
        }
    } else {
        LevelsParams {
            master: channel_levels(&hist.y, threshold),
            red: LevelsChannel::default(),
            green: LevelsChannel::default(),
            blue: LevelsChannel::default(),
        }
    }
}

/// 自動レベル。
pub struct AutoLevels;

impl Op for AutoLevels {
    const ID: &'static str = "adjust.auto_levels";
    const VERSION: u16 = 1;
    type Params = AutoLevelsParams;
    const NEEDS: &'static [(&'static str, u16)] = &[("image.histogram", 1)];

    fn signature() -> Signature {
        Signature {
            inputs: INPUTS,
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn needs(_p: &AutoLevelsParams, inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        if matches!(inputs.first(), Some(Shape::Image { .. })) {
            Ok(vec![Need::of::<Histogram>(0, &NoParams {})?])
        } else {
            Ok(Vec::new())
        }
    }

    fn infer(
        p: &AutoLevelsParams,
        inputs: &[Shape],
        _cx: &InferCx<'_>,
    ) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        if !p.clip.is_finite() || !(0.0..=10.0).contains(&p.clip) {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::OutOfRange,
                    "clip は 0〜10 の範囲で指定してください",
                )
                .param("clip"),
            ));
        }
        let Shape::Image { w, h, fmt } = inputs[0] else {
            return Err(Issues::none());
        };
        Ok(Inferred {
            shape: Shape::Image { w, h, fmt },
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: w.max().saturating_mul(h.max()),
        })
    }

    fn apply(
        p: &AutoLevelsParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        if cx.mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let img = image_of(inputs[0], Self::ID)?;
        let hist = cx.analysis::<Histogram>(0, inputs[0], &NoParams {})?;
        let lp = auto_levels_params(&hist, p.clip, p.per_channel);
        if lp.identity() {
            return Ok(Applied::value(inputs[0].clone()));
        }
        let src = &img.px;
        let out_fmt = src.format();
        // グレー入力は R = G = B = Y のため perChannel でも全チャンネル同一（形式をグレーのまま保つ）
        let same = pixels::is_gray(out_fmt) || !lp.widen();
        let px = adjust::encoded_luts(src, out_fmt, cx.mon, None, same, |ch, v| lp.map(ch, v))?;
        Ok(Applied::value(Value::Image(Arc::new(Image {
            px,
            meta: img.meta.clone(),
        }))))
    }

    fn preview(_p: &AutoLevelsParams) -> Preview {
        Preview::ScaledFullAnalysis
    }

    fn preview_params(
        p: &AutoLevelsParams,
        _level: u8,
        _inputs: &[Shape],
        _full: &[Shape],
    ) -> AutoLevelsParams {
        p.clone()
    }

    fn reach(_p: &AutoLevelsParams, _inputs: &[Shape]) -> Reach {
        // 入力の 1 画素の変化でヒストグラム全体が変わり全出力画素に効く（delta の保守性）
        Reach::Global
    }

    fn effect(_p: &AutoLevelsParams, _inputs: &[Shape]) -> Area {
        Area::All
    }

    fn param_change(old: &AutoLevelsParams, new: &AutoLevelsParams, _inputs: &[Shape]) -> Area {
        if old == new { Area::Empty } else { Area::All }
    }

    fn examples() -> Vec<Example<AutoLevelsParams>> {
        vec![
            Example {
                name: "master-photo",
                params: AutoLevelsParams {
                    clip: 2.0,
                    per_channel: false,
                },
                inputs: vec![InputGen::Photo {
                    w: 64,
                    h: 48,
                    seed: 61,
                }],
            },
            Example {
                name: "per-channel-photo",
                params: AutoLevelsParams {
                    clip: 2.0,
                    per_channel: true,
                },
                inputs: vec![InputGen::Photo {
                    w: 64,
                    h: 48,
                    seed: 62,
                }],
            },
            Example {
                name: "gray8-per-channel-stays-gray",
                params: AutoLevelsParams {
                    clip: 1.0,
                    per_channel: true,
                },
                inputs: vec![InputGen::Noise {
                    w: 37,
                    h: 23,
                    fmt: PixelFormat::Gray8,
                    seed: 63,
                }],
            },
            Example {
                name: "rgb16-default",
                params: AutoLevelsParams::default(),
                inputs: vec![InputGen::Noise {
                    w: 40,
                    h: 30,
                    fmt: PixelFormat::Rgb16,
                    seed: 64,
                }],
            },
            Example {
                name: "indexed8-palette",
                params: AutoLevelsParams {
                    clip: 1.5,
                    per_channel: false,
                },
                inputs: vec![InputGen::Noise {
                    w: 31,
                    h: 19,
                    fmt: PixelFormat::Indexed8,
                    seed: 65,
                }],
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_flat_histograms_yield_identity() {
        assert_eq!(
            auto_levels_params(&HistogramOutput::default(), 0.1, false),
            LevelsParams::default()
        );
        let mut flat = HistogramOutput::default();
        flat.r[120] = 100;
        flat.g[120] = 100;
        flat.b[120] = 100;
        flat.y[120] = 100;
        flat.count = 100;
        assert_eq!(
            auto_levels_params(&flat, 0.1, false),
            LevelsParams::default()
        );
        assert_eq!(
            auto_levels_params(&flat, 0.1, true),
            LevelsParams::default()
        );
    }

    #[test]
    fn exact_basis_point_boundaries() {
        let mut h = HistogramOutput::default();
        // 10,000 画素：ビン 10 に 10 個（ちょうど 0.1%）、ビン 20 に 1 個、ビン 230 に 1 個、ビン 240 に 10 個、残りビン 128
        h.y[10] = 10;
        h.y[20] = 1;
        h.y[128] = 9_978;
        h.y[230] = 1;
        h.y[240] = 10;
        h.count = 10_000;
        // clip = 0.1% → clip_bp = 10 → threshold = 100_000
        // ビン 10 累計 10 → 10 * 10_000 = 100_000 は > 100_000 でない → ビン 20 が b_lo
        // ビン 240 累計 10 → 100_000 は > 100_000 でない → ビン 230 が b_hi
        let p = auto_levels_params(&h, 0.1, false);
        assert_eq!(p.master.in_black, 20.0 / 255.0);
        assert_eq!(p.master.in_white, 230.0 / 255.0);
        assert_eq!(p.master.gamma, 1.0);
        assert!(p.red.is_default() && p.green.is_default() && p.blue.is_default());
        // clip = 0.0% → threshold = 0 → ビン 10 とビン 240
        let p0 = auto_levels_params(&h, 0.0, false);
        assert_eq!(p0.master.in_black, 10.0 / 255.0);
        assert_eq!(p0.master.in_white, 240.0 / 255.0);
    }

    #[test]
    fn out_of_range_clip_is_rejected() {
        let shape = Shape::Image {
            w: crate::shape::Dim::Exact(16),
            h: crate::shape::Dim::Exact(16),
            fmt: PixelFormat::Rgb8,
        };
        let limits = crate::Limits::default();
        let cx = InferCx { limits: &limits };
        for bad in [-0.01, 10.01, f64::NAN, f64::INFINITY] {
            let p = AutoLevelsParams {
                clip: bad,
                per_channel: false,
            };
            assert!(AutoLevels::infer(&p, &[shape], &cx).is_err(), "{bad}");
        }
    }
}
