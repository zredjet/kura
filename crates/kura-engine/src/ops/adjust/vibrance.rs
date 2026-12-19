//! `adjust.vibrance` v1：自然な彩度（docs/editing.md §19.2）。画素ごとに色を混ぜる操作（式を凍結する。ADR-249 (8)）。
//! `s = max − min`、`F = (1 + t_S)·(1 + t_V·(1 − s))`、`v′ = Y + F′·(v − Y)`。F > 1 のときは、どのチャンネルも [0, 1] を
//! 出ない最大の倍率 F_max で `F′ = min(F, F_max)`（色相を保つ。v_c = Y のチャンネルは制約に入れない）、F ≤ 1 は F′ = F。
//! 彩度の低い色ほど強く効く。グレーは何も変わらないのでグレーのまま。

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{EngineError, Issues};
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

/// 引数（各 −100〜100）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields, default)]
pub struct VibranceParams {
    /// 自然な彩度（彩度の低い色ほど強く効く）。
    pub vibrance: f64,
    /// 彩度（どの色にも同じく効く）。
    pub saturation: f64,
}

impl OpParams for VibranceParams {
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
            params: vec![pct("vibrance"), pct("saturation")],
        }
    }
}

impl VibranceParams {
    /// 画素の色（符号化された値 0〜1）に当てる。
    pub fn map(&self, v: [f64; 3]) -> [f64; 3] {
        let tv = self.vibrance / 100.0;
        let ts = self.saturation / 100.0;
        let mx = math::max(math::max(v[0], v[1]), v[2]);
        let mn = math::min(math::min(v[0], v[1]), v[2]);
        let f = (1.0 + ts) * (1.0 + tv * (1.0 - (mx - mn)));
        let y = adjust::luma_f(v);
        let f = if f > 1.0 {
            math::min(f, f_max(mx, mn, y))
        } else {
            f
        };
        v.map(|c| y + f * (c - y))
    }
}

/// `Y + F·(v_c − Y)` がどのチャンネルも [0, 1] を出ない最大の F（v_c = Y のチャンネルは入れない。どれも Y なら ∞）。
/// Y より大きいチャンネルの上限 `(1 − Y)/(v_c − Y)` は v_c が大きいほど小さく、小さいチャンネルの上限 `Y/(Y − v_c)` は
/// v_c が小さいほど小さい（浮動小数の引き算・割り算は単調）ので、最大 `mx` と最小 `mn` のチャンネルだけを見ればよい。
pub fn f_max(mx: f64, mn: f64, y: f64) -> f64 {
    let up = if mx > y {
        (1.0 - y) / (mx - y)
    } else {
        f64::INFINITY
    };
    let down = if mn < y { y / (y - mn) } else { f64::INFINITY };
    math::min(up, down)
}

impl Adjust for VibranceParams {
    const NAME: &'static str = Vibrance::ID;

    fn identity(&self) -> bool {
        self.vibrance == 0.0 && self.saturation == 0.0
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        adjust::mix(src, out_fmt, mon, pick, |v| self.map(v))
    }
}

/// 自然な彩度。
pub struct Vibrance;

impl Op for Vibrance {
    const ID: &'static str = "adjust.vibrance";
    const VERSION: u16 = 1;
    type Params = VibranceParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &VibranceParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &VibranceParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &VibranceParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<VibranceParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        let p = |vibrance, saturation| VibranceParams {
            vibrance,
            saturation,
        };
        vec![
            Example {
                name: "boost-rgba8-across-tiles",
                params: p(70.0, 10.0),
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 151)],
            },
            Example {
                name: "mute-rgb16",
                params: p(-60.0, -30.0),
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 152)],
            },
            Example {
                name: "full-saturation-rgb8",
                params: p(100.0, 100.0),
                inputs: vec![noise(29, 23, PixelFormat::Rgb8, 153)],
            },
            Example {
                name: "gray8-stays-gray",
                params: p(50.0, 50.0),
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 154)],
            },
            Example {
                name: "indexed-frames-palette",
                params: p(40.0, -20.0),
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 155,
                }],
            },
            Example {
                name: "identity-grayA8",
                params: VibranceParams::default(),
                inputs: vec![noise(19, 23, PixelFormat::GrayA8, 156)],
            },
        ]
    }

    fn effect(p: &VibranceParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &VibranceParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &VibranceParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &VibranceParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::determinism::rng;
    use rand_chacha::rand_core::Rng;

    /// 強めても [0, 1] を出ず（切る前の値で）、色相（輝度からの向き）と輝度を保つ。彩度 −100 は輝度の灰色、
    /// 自然な彩度は彩度の低い色ほど強く効く。
    #[test]
    fn stays_in_range_keeps_hue_and_favors_muted_colors() {
        let mut r = rng(31);
        let u =
            |r: &mut rand_chacha::ChaCha8Rng| f64::from(r.next_u32() >> 8) / f64::from(1u32 << 24);
        for _ in 0..2_000 {
            let v = [u(&mut r), u(&mut r), u(&mut r)];
            let p = VibranceParams {
                vibrance: (u(&mut r) * 200.0 - 100.0).round(),
                saturation: (u(&mut r) * 200.0 - 100.0).round(),
            };
            let o = p.map(v);
            let y = adjust::luma_f(v);
            for (c, x) in v.iter().zip(o) {
                assert!((-1e-12..=1.0 + 1e-12).contains(&x), "{v:?} {p:?} {o:?}");
                // 輝度からの向きは変わらない（F′ ≥ 0）
                assert!((c - y) * (x - y) >= -1e-15, "{v:?} {p:?} {o:?}");
            }
            assert!((adjust::luma_f(o) - y).abs() < 1e-12, "{v:?} {p:?}");
        }
        let gray = VibranceParams {
            vibrance: 0.0,
            saturation: -100.0,
        };
        let v = [0.9, 0.4, 0.2];
        let y = adjust::luma_f(v);
        assert_eq!(gray.map(v), [y; 3]);
        let p = VibranceParams {
            vibrance: 50.0,
            saturation: 0.0,
        };
        let spread = |v: [f64; 3], o: [f64; 3]| (o[0] - o[2]) / (v[0] - v[2]);
        let muted = [0.55, 0.5, 0.45];
        let vivid = [0.9, 0.5, 0.1];
        assert!(spread(muted, p.map(muted)) > spread(vivid, p.map(vivid)));
    }

    /// F_max はちょうど端に届く倍率で、どれも Y なら ∞。最大と最小のチャンネルだけで求めた値は、すべてのチャンネルの
    /// 上限の最小とビット単位で同じ。
    #[test]
    fn f_max_reaches_the_boundary_and_matches_every_channel() {
        let v = [0.8, 0.5, 0.3];
        let y = adjust::luma_f(v);
        let f = f_max(0.8, 0.3, y);
        let o = v.map(|c| y + f * (c - y));
        assert!(
            o.iter().any(|x| (x - 1.0).abs() < 1e-12 || x.abs() < 1e-12),
            "{o:?}"
        );
        assert_eq!(f_max(0.4, 0.4, 0.4), f64::INFINITY);
        let every = |v: [f64; 3], y: f64| {
            let mut out = f64::INFINITY;
            for c in v {
                if c > y {
                    out = math::min(out, (1.0 - y) / (c - y));
                } else if c < y {
                    out = math::min(out, y / (y - c));
                }
            }
            out
        };
        let mut r = rng(37);
        for _ in 0..100_000 {
            let v = [0, 1, 2].map(|_| f64::from(r.next_u32() % 256) / 255.0);
            let y = adjust::luma_f(v);
            let mx = math::max(math::max(v[0], v[1]), v[2]);
            let mn = math::min(math::min(v[0], v[1]), v[2]);
            assert_eq!(f_max(mx, mn, y).to_bits(), every(v, y).to_bits(), "{v:?}");
        }
    }
}
