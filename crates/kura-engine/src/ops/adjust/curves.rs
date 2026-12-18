//! `adjust.curves` v1：カーブ（docs/editing.md §19.2）。点の列を単調な 3 次のエルミート（Fritsch–Carlson）で補間し、
//! R・G・B のチャンネルを先に、全体（`master`）を後に f64 のまま重ねた表の操作。最初の点より左・最後の点より右は端の y。
//! R・G・B がどれも既定ならグレーはグレーのまま、どれかが既定でなければ RGB に広げる。
//!
//! 補間（凍結する）：割線 `d_k = (y_{k+1} − y_k)/(x_{k+1} − x_k)`。接線は内側 `m_k = (d_{k−1} + d_k)/2`（`d_{k−1}·d_k ≤ 0`
//! なら 0）、端 `m_0 = d_0`・`m_n = d_{n−1}`。区間を k の小さい順に、`d_k = 0` なら `m_k = m_{k+1} = 0`、そうでなければ
//! `α = m_k/d_k`・`β = m_{k+1}/d_k` で `α² + β² > 9` なら `τ = 3/√(α² + β²)` を `m_k`・`m_{k+1}` に掛ける。区間の値は
//! 3 次のエルミートで求め、両端の y の間に切る（浮動小数の誤差ではみ出さないため。式の上では収まる）。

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

/// 点の数の範囲。
pub const MIN_POINTS: usize = 2;
pub const MAX_POINTS: usize = 16;

/// 点の列（`ParamKind::Curve`。`[[x, y], …]`）。
pub type Points = Vec<[f64; 2]>;

/// 既定の点の列（恒等）。
pub fn identity_points() -> Points {
    vec![[0.0, 0.0], [1.0, 1.0]]
}

/// 範囲の中か（2〜16 点、どれも 0〜1 の有限の数、x は狭義の増加）。
pub fn valid(points: &[[f64; 2]]) -> bool {
    (MIN_POINTS..=MAX_POINTS).contains(&points.len())
        && points
            .iter()
            .all(|p| p.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)))
        && points.windows(2).all(|w| w[0][0] < w[1][0])
}

/// `ParamKind::Curve` の値が範囲の外か（読めない形は false。型の違いは serde の読みに任せる）。
pub fn out_of_range(v: &serde_json::Value) -> bool {
    serde_json::from_value::<Points>(v.clone()).is_ok_and(|p| !valid(&p))
}

/// 補間した曲線（点と接線）。
#[derive(Debug, Clone, PartialEq)]
pub struct Spline {
    x: Vec<f64>,
    y: Vec<f64>,
    m: Vec<f64>,
}

impl Spline {
    /// 点の列（[`valid`] を満たすもの）から接線を求める。
    pub fn new(points: &[[f64; 2]]) -> Self {
        let x: Vec<f64> = points.iter().map(|p| p[0]).collect();
        let y: Vec<f64> = points.iter().map(|p| p[1]).collect();
        let n = x.len();
        if n < 2 {
            return Self {
                x,
                y,
                m: vec![0.0; n],
            };
        }
        let d: Vec<f64> = (0..n - 1)
            .map(|k| (y[k + 1] - y[k]) / (x[k + 1] - x[k]))
            .collect();
        let mut m = vec![0.0; n];
        m[0] = d[0];
        m[n - 1] = d[n - 2];
        for k in 1..n - 1 {
            m[k] = if d[k - 1] * d[k] <= 0.0 {
                0.0
            } else {
                (d[k - 1] + d[k]) / 2.0
            };
        }
        for k in 0..n - 1 {
            if d[k] == 0.0 {
                m[k] = 0.0;
                m[k + 1] = 0.0;
            } else {
                let (a, b) = (m[k] / d[k], m[k + 1] / d[k]);
                let s = a * a + b * b;
                if s > 9.0 {
                    let tau = 3.0 / s.sqrt();
                    m[k] *= tau;
                    m[k + 1] *= tau;
                }
            }
        }
        Self { x, y, m }
    }

    /// v（0〜1）の値。
    pub fn eval(&self, v: f64) -> f64 {
        let n = self.x.len();
        if n == 0 {
            return v;
        }
        if v <= self.x[0] {
            return self.y[0];
        }
        if v >= self.x[n - 1] {
            return self.y[n - 1];
        }
        // x_k ≤ v < x_{k+1} の区間（点は 16 までなので順に探す）
        let mut k = 0;
        while k + 2 < n && v >= self.x[k + 1] {
            k += 1;
        }
        let h = self.x[k + 1] - self.x[k];
        let t = (v - self.x[k]) / h;
        let (t2, t3) = (t * t, t * t * t);
        let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
        let h10 = t3 - 2.0 * t2 + t;
        let h01 = -2.0 * t3 + 3.0 * t2;
        let h11 = t3 - t2;
        let (y0, y1) = (self.y[k], self.y[k + 1]);
        let s = h00 * y0 + h10 * h * self.m[k] + h01 * y1 + h11 * h * self.m[k + 1];
        math::min(math::max(s, math::min(y0, y1)), math::max(y0, y1))
    }
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CurvesParams {
    pub master: Points,
    pub red: Points,
    pub green: Points,
    pub blue: Points,
}

impl Default for CurvesParams {
    fn default() -> Self {
        Self {
            master: identity_points(),
            red: identity_points(),
            green: identity_points(),
            blue: identity_points(),
        }
    }
}

impl OpParams for CurvesParams {
    fn schema() -> ParamSchema {
        let ch = |key| {
            spec(
                key,
                ParamKind::Curve,
                Unit::None,
                json!([[0.0, 0.0], [1.0, 1.0]]),
            )
        };
        ParamSchema {
            params: vec![ch("master"), ch("red"), ch("green"), ch("blue")],
        }
    }
}

impl Adjust for CurvesParams {
    const NAME: &'static str = Curves::ID;

    fn identity(&self) -> bool {
        *self == Self::default()
    }

    fn widen(&self) -> bool {
        let id = identity_points();
        !(self.red == id && self.green == id && self.blue == id)
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        let id = identity_points();
        let spline = |p: &Points| (*p != id).then(|| Spline::new(p));
        let master = spline(&self.master);
        let chans = [spline(&self.red), spline(&self.green), spline(&self.blue)];
        adjust::encoded_luts(src, out_fmt, mon, pick, !self.widen(), |ch, v| {
            let v = chans[ch.min(2)].as_ref().map_or(v, |s| s.eval(v));
            master.as_ref().map_or(v, |s| s.eval(v))
        })
    }
}

/// カーブ。
pub struct Curves;

impl Op for Curves {
    const ID: &'static str = "adjust.curves";
    const VERSION: u16 = 1;
    type Params = CurvesParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &CurvesParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &CurvesParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &CurvesParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<CurvesParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        vec![
            Example {
                name: "s-curve-rgba8-across-tiles",
                params: CurvesParams {
                    master: vec![[0.0, 0.0], [0.25, 0.18], [0.75, 0.86], [1.0, 1.0]],
                    ..CurvesParams::default()
                },
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 91)],
            },
            Example {
                name: "channels-rgb16",
                params: CurvesParams {
                    red: vec![[0.1, 0.0], [0.5, 0.62], [0.9, 1.0]],
                    blue: vec![[0.0, 0.2], [1.0, 0.8]],
                    master: vec![[0.0, 0.05], [0.4, 0.5], [0.6, 0.5], [1.0, 0.95]],
                    ..CurvesParams::default()
                },
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 92)],
            },
            Example {
                name: "gray8-widens-for-a-channel",
                params: CurvesParams {
                    green: vec![[0.0, 1.0], [1.0, 0.0]],
                    ..CurvesParams::default()
                },
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 93)],
            },
            Example {
                name: "non-monotone-grayA16-stays-gray",
                params: CurvesParams {
                    master: vec![[0.0, 0.0], [0.3, 0.9], [0.6, 0.1], [1.0, 1.0]],
                    ..CurvesParams::default()
                },
                inputs: vec![noise(19, 23, PixelFormat::GrayA16, 94)],
            },
            Example {
                name: "indexed-frames-palette",
                params: CurvesParams {
                    master: vec![[0.0, 1.0], [0.5, 0.4], [1.0, 0.0]],
                    ..CurvesParams::default()
                },
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 95,
                }],
            },
        ]
    }

    fn effect(p: &CurvesParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &CurvesParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &CurvesParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &CurvesParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand_chacha::ChaCha8Rng;
    use rand_chacha::rand_core::Rng;

    /// ChaCha8 で選んだ点の列（2〜16 点、x は狭義の増加）。
    fn random_points(r: &mut ChaCha8Rng, monotone: bool) -> Points {
        let n = 2 + (r.next_u32() % 15) as usize;
        let mut xs: Vec<u32> = Vec::new();
        while xs.len() < n {
            let x = r.next_u32() % 1001;
            if !xs.contains(&x) {
                xs.push(x);
            }
        }
        xs.sort();
        let mut ys: Vec<u32> = (0..n).map(|_| r.next_u32() % 1001).collect();
        if monotone {
            ys.sort();
        }
        xs.iter()
            .zip(&ys)
            .map(|(x, y)| [f64::from(*x) / 1000.0, f64::from(*y) / 1000.0])
            .collect()
    }

    /// 曲線は点を通り、区間の値は両端の y の間に収まり、y が減らない点の列なら単調。
    #[test]
    fn passes_points_stays_inside_and_keeps_monotone() {
        let mut r = crate::determinism::rng(23);
        for case in 0..400 {
            let monotone = case % 2 == 0;
            let pts = random_points(&mut r, monotone);
            assert!(valid(&pts));
            let s = Spline::new(&pts);
            for p in &pts {
                assert!((s.eval(p[0]) - p[1]).abs() < 1e-12, "{pts:?}");
            }
            let mut prev = -1.0;
            for i in 0..=2000 {
                let v = f64::from(i) / 2000.0;
                let y = s.eval(v);
                let k = pts.iter().rposition(|p| p[0] <= v);
                let (lo, hi) = match k {
                    None => (pts[0][1], pts[0][1]),
                    Some(k) if k + 1 == pts.len() => (pts[k][1], pts[k][1]),
                    Some(k) => (
                        math::min(pts[k][1], pts[k + 1][1]),
                        math::max(pts[k][1], pts[k + 1][1]),
                    ),
                };
                assert!(y >= lo && y <= hi, "{pts:?} {v} {y}");
                if monotone {
                    assert!(y >= prev, "{pts:?} {v}");
                }
                prev = y;
            }
        }
    }

    /// 2 点の直線は直線（恒等の点の列は恒等）、端の外は端の y。
    #[test]
    fn line_and_ends() {
        let s = Spline::new(&identity_points());
        for i in 0..=255 {
            let v = f64::from(i) / 255.0;
            assert!((s.eval(v) - v).abs() < 1e-15);
        }
        let s = Spline::new(&[[0.2, 0.3], [0.8, 0.6]]);
        assert_eq!(s.eval(0.0), 0.3);
        assert_eq!(s.eval(1.0), 0.6);
    }

    /// 範囲：点の数・x の狭義の増加・0〜1。
    #[test]
    fn ranges() {
        assert!(valid(&identity_points()));
        assert!(!valid(&[[0.0, 0.0]]));
        assert!(!valid(&[[0.5, 0.5]; 2]));
        assert!(!valid(&[[0.6, 0.0], [0.5, 1.0]]));
        assert!(!valid(&[[0.0, 0.0], [1.0, 1.1]]));
        assert!(!valid(&[[0.0, f64::NAN], [1.0, 1.0]]));
        let many: Points = (0..17).map(|i| [f64::from(i) / 16.0, 0.5]).collect();
        assert!(!valid(&many));
        assert!(valid(&many[..16]));
        assert!(out_of_range(&json!([[0.0, 0.0]])));
        assert!(!out_of_range(&json!("x")));
    }
}
