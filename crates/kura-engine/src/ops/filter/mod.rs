//! 画像の効果（M19 段 3。docs/editing.md §19.1・§19.4）。
//!
//! - すべて入力 1 つ（画像。フレームの列は各フレームに持ち上げ：`Lift::PerFrame`）、メタデータは保つ。
//! - 恒等の引数は、形式も含めて入力をそのまま返す（推論も入力の形のまま）。
//! - 位置か近傍に依るため、非恒等時の `Indexed8` は `Rgba8` になる。
//! - グレーの入力は、色ノイズ（`filter.noise` の `monochrome = false`）だけ RGB に広げ（`lut::widened`）、ほかはグレーのまま。

pub(crate) mod blur_core;
pub mod gaussian_blur;
pub(crate) mod guided_core;
pub mod noise;
pub mod unsharp_mask;
pub mod vignette;

use std::sync::Arc;

use crate::error::{EngineError, Issues};
use crate::imaging::lut;
use crate::imaging::resample::smooth_format;
use crate::mapping::{SpaceMap, TimeMap};
use crate::monitor::Monitor;
use crate::op::{Inferred, Lift, MetaAccess, Numeric, PortSpec, Signature, expect_inputs};
use crate::render::region::{FrameTiles, splice_value};
use crate::shape::{Shape, ValueKind};
use crate::value::{Image, ImageMeta, PixelFormat, Raster, Value};

/// 効果の入力（画像。フレームの列は各フレームに持ち上げる）。
const INPUTS: &[PortSpec] = &[PortSpec {
    name: "image",
    accepts: &[ValueKind::Image],
    optional: false,
}];

/// 効果の記述（入力 1 つ・各フレームに持ち上げる・メタデータを写像する）。
pub fn signature(numeric: Numeric) -> Signature {
    Signature {
        inputs: INPUTS,
        lift: Lift::PerFrame,
        numeric,
        meta: MetaAccess::Map,
    }
}

/// 効果の出力形式（恒等なら入力のまま。非恒等なら Indexed8 → Rgba8、必要ならグレーを RGB に広げる）。
pub fn out_format(in_fmt: PixelFormat, identity: bool, widen_gray: bool) -> PixelFormat {
    if identity {
        return in_fmt;
    }
    let fmt = smooth_format(in_fmt);
    if widen_gray { lut::widened(fmt) } else { fmt }
}

/// 推論：大きさは入力と同じ、形式は [`out_format`] で決まる。
pub fn infer(
    identity: bool,
    widen_gray: bool,
    inputs: &[Shape],
    sig: &Signature,
) -> Result<Inferred, Issues> {
    expect_inputs(inputs, sig)?;
    let Shape::Image { w, h, fmt } = inputs[0] else {
        return Err(Issues::none());
    };
    Ok(Inferred {
        shape: Shape::Image {
            w,
            h,
            fmt: out_format(fmt, identity, widen_gray),
        },
        space: SpaceMap::Identity,
        time: TimeMap::Identity,
        cost: w.max().saturating_mul(h.max()),
    })
}

/// 恒等の近道（中止を確認して入力をそのまま返す。範囲の描画はタイルを共有して継ぐ）。
pub fn apply_identity(
    inputs: &[&Value],
    mon: &dyn Monitor,
    region: Option<(&FrameTiles, Option<&Value>)>,
) -> Result<Value, EngineError> {
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    match region {
        None => Ok(inputs[0].clone()),
        Some((tiles, base)) => splice_value(inputs[0], tiles, base),
    }
}

/// 画像値へ包む。
pub fn wrap_image(px: Raster, meta: ImageMeta) -> Value {
    Value::Image(Arc::new(Image { px, meta }))
}

/// プレビューレベル `level` の縮小倍率 `2^level`（f64）。
pub fn level_divisor(level: u8) -> f64 {
    f64::from(1u32 << u32::from(level.min(30)))
}

/// 正の小数引数をプレビューレベル `level` で `2^level` で割る。元の値が正なら、サブノーマルのアンダーフローで
/// `0.0`（恒等）へ反転しないよう最小の正値 `f64::from_bits(1)` で下止めする。
pub fn scale_positive(v: f64, level: u8) -> f64 {
    if v > 0.0 {
        let scaled = v / level_divisor(level);
        if scaled > 0.0 {
            scaled
        } else {
            f64::from_bits(1)
        }
    } else {
        v
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::monitor::NoMonitor;
    use crate::render::Engine;
    use crate::test_helpers::{render_with, single_node_graph};
    use crate::testgen::InputGen;
    use crate::value::PixelFormat;

    /// 効果 4 操作の、全 9 形式に対する形式変換・恒等不変・メタデータ保持の共通性質。
    #[test]
    fn all_filters_respect_formats_and_identity() {
        let engine = Engine::new().unwrap();
        let cases: &[(&str, serde_json::Value, serde_json::Value, bool)] = &[
            (
                "filter.gaussian_blur",
                json!({ "radius": 0.0 }),
                json!({ "radius": 2.5 }),
                false,
            ),
            (
                "filter.unsharp_mask",
                json!({ "amount": 0.0, "radius": 1.5, "threshold": 0 }),
                json!({ "amount": 120.0, "radius": 1.5, "threshold": 4 }),
                false,
            ),
            (
                "filter.vignette",
                json!({ "amount": 0.0 }),
                json!({ "amount": -60.0, "midpoint": 45.0, "roundness": -25.0, "feather": 50.0 }),
                false,
            ),
            (
                "filter.noise",
                json!({ "amount": 0.0, "monochrome": false }),
                json!({ "amount": 15.0, "monochrome": true }),
                false,
            ),
            (
                "filter.noise",
                json!({ "amount": 0.0, "monochrome": false }),
                json!({ "amount": 15.0, "monochrome": false }),
                true,
            ),
        ];

        for &(id, ref ident, ref active, widen) in cases {
            for fmt in PixelFormat::ALL {
                let input = InputGen::Noise {
                    w: 17,
                    h: 13,
                    fmt,
                    seed: 71,
                }
                .generate()
                .unwrap();

                // 恒等：形式も含めてビット一致
                let g_id = single_node_graph(id, 1, ident.clone()).unwrap();
                let out_id = render_with(
                    &engine,
                    &g_id,
                    input.clone(),
                    Default::default(),
                    &NoMonitor,
                )
                .unwrap();
                assert_eq!(
                    out_id.digest().unwrap(),
                    input.digest().unwrap(),
                    "{id} 恒等 {fmt:?}"
                );

                // 非恒等：推論どおりの形式
                let g_act = single_node_graph(id, 1, active.clone()).unwrap();
                let out_act = render_with(
                    &engine,
                    &g_act,
                    input.clone(),
                    Default::default(),
                    &NoMonitor,
                )
                .unwrap();
                let want_fmt = super::out_format(fmt, false, widen);
                let crate::Value::Image(img) = &out_act else {
                    panic!();
                };
                assert_eq!(img.px.format(), want_fmt, "{id} 非恒等 {fmt:?}");
                assert_eq!(img.px.width(), 17);
                assert_eq!(img.px.height(), 13);
            }
        }
    }

    /// 正の極小サブノーマル値（`5e-324`）でも `preview_params` が `0.0`（恒等）へアンダーフローせず、
    /// 等倍と同じ出力形式のまま推論・描画できる。
    #[test]
    fn preview_params_preserves_positive_subnormals() {
        use crate::limits::Limits;
        use crate::op::{InferCx, Op};
        use crate::shape::{Dim, Shape};

        let tiny = f64::from_bits(1);
        let limits = Limits::default();
        let cx = InferCx { limits: &limits };
        let full_shape = [Shape::Image {
            w: Dim::Exact(64),
            h: Dim::Exact(64),
            fmt: PixelFormat::Gray8,
        }];
        let lvl_shape = [Shape::Image {
            w: Dim::Exact(8),
            h: Dim::Exact(8),
            fmt: PixelFormat::Gray8,
        }];

        // 色 noise：Gray8 → Rgb8 の非恒等性がレベル 3 でも保たれる
        let np = super::noise::NoiseParams {
            amount: tiny,
            monochrome: false,
        };
        let np_s = super::noise::Noise::preview_params(&np, 3, &lvl_shape, &full_shape);
        assert!(np_s.amount > 0.0);
        let inf_full = super::noise::Noise::infer(&np, &full_shape, &cx).unwrap();
        let inf_lvl = super::noise::Noise::infer(&np_s, &lvl_shape, &cx).unwrap();
        assert_eq!(
            inf_full.shape,
            Shape::Image {
                w: Dim::Exact(64),
                h: Dim::Exact(64),
                fmt: PixelFormat::Rgb8
            }
        );
        assert_eq!(
            inf_lvl.shape,
            Shape::Image {
                w: Dim::Exact(8),
                h: Dim::Exact(8),
                fmt: PixelFormat::Rgb8
            }
        );

        // gaussian_blur：Indexed8 → Rgba8 の非恒等性がレベル 3 でも保たれ、BlurPlan も安全
        let idx_full = [Shape::Image {
            w: Dim::Exact(64),
            h: Dim::Exact(64),
            fmt: PixelFormat::Indexed8,
        }];
        let idx_lvl = [Shape::Image {
            w: Dim::Exact(8),
            h: Dim::Exact(8),
            fmt: PixelFormat::Indexed8,
        }];
        let bp = super::gaussian_blur::GaussianBlurParams { radius: tiny };
        let bp_s = super::gaussian_blur::GaussianBlur::preview_params(&bp, 3, &idx_lvl, &idx_full);
        assert!(bp_s.radius > 0.0);
        let b_inf = super::gaussian_blur::GaussianBlur::infer(&bp_s, &idx_lvl, &cx).unwrap();
        assert_eq!(
            b_inf.shape,
            Shape::Image {
                w: Dim::Exact(8),
                h: Dim::Exact(8),
                fmt: PixelFormat::Rgba8
            }
        );
        let plan = super::blur_core::BlurPlan::new(bp_s.radius).unwrap();
        assert_eq!(plan.support(), 1);

        // unsharp_mask：極小 radius も 0.0 に落ちず安全
        let up = super::unsharp_mask::UnsharpMaskParams {
            amount: 100.0,
            radius: tiny,
            threshold: 0,
        };
        let up_s = super::unsharp_mask::UnsharpMask::preview_params(&up, 3, &idx_lvl, &idx_full);
        assert!(up_s.radius > 0.0);
        assert!(super::blur_core::BlurPlan::new(up_s.radius).is_some());
    }
}
