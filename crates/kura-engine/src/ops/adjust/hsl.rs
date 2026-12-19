//! `adjust.hsl` v1：色相・彩度・明度（docs/editing.md §19.2）。画素ごとに色を混ぜる操作（式を凍結する。ADR-249 (8)）。
//!
//! - 調整のモード（`adjust`）：Filter Effects の `feColorMatrix` の `hueRotate`・`saturate` と同じ形の行列を輝度の係数
//!   w = (0.2126, 0.7152, 0.0722) で作り、積 `Sat·H` を f64 で 1 つの行列にして掛け、[0, 1] に切る。続けて明度
//!   （[`adjust::lighten`]）。色相 0・彩度 0 の行列は単位の行列（掛けない。式の上でも恒等）。灰色の軸を保つので、グレーは
//!   グレーのまま（灰色 (v, v, v) を入れて 1 行目を書く。f64 では行の和がちょうど 1 にならないので、RGB に広げてから当てた
//!   値とは四捨五入の境で 1 違いうる）。
//! - 色付けのモード（`colorize`）：輝度 Y に明度を当てて明度とし、`colorHue`・`colorSaturation / 100` を色相・彩度として
//!   CSS Color 4 の HSL → RGB で作る。グレーは RGB に広げる。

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
use crate::ops::adjust::{self, Adjust, LUMA};
use crate::render::preview::Preview;
use crate::render::region::{Area, FrameTiles, Reach, Tiles};
use crate::shape::Shape;
use crate::testgen::InputGen;
use crate::value::{PixelFormat, Raster, Value};

/// 3 × 3 の行列（行ごと）。
pub type Matrix = [[f64; 3]; 3];

/// 単位の行列。
const IDENTITY: Matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

/// モード。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum HslMode {
    /// 色相・彩度・明度を動かす。
    #[default]
    Adjust,
    /// 1 つの色相で色を付ける。
    Colorize,
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct HslParams {
    pub mode: HslMode,
    /// 色相の回転（度。−180〜180。調整のモード）。
    pub hue: f64,
    /// 彩度（−100〜100。調整のモード）。
    pub saturation: f64,
    /// 色付けの色相（度。0〜360）。
    pub color_hue: f64,
    /// 色付けの彩度（0〜100）。
    pub color_saturation: f64,
    /// 明度（−100〜100。両方のモード）。
    pub lightness: f64,
}

impl Default for HslParams {
    fn default() -> Self {
        Self {
            mode: HslMode::Adjust,
            hue: 0.0,
            saturation: 0.0,
            color_hue: 0.0,
            color_saturation: 25.0,
            lightness: 0.0,
        }
    }
}

/// 調整のモードの引数を出す条件。
const ADJUST: &[&str] = &["adjust"];
/// 色付けのモードの引数を出す条件。
const COLORIZE: &[&str] = &["colorize"];

impl OpParams for HslParams {
    fn schema() -> ParamSchema {
        let float = |key, min, max, unit, default| {
            spec(
                key,
                ParamKind::Float {
                    min,
                    max,
                    step: 1.0,
                },
                unit,
                json!(default),
            )
        };
        ParamSchema {
            params: vec![
                spec(
                    "mode",
                    ParamKind::Enum {
                        values: &["adjust", "colorize"],
                    },
                    Unit::None,
                    json!("adjust"),
                ),
                float("hue", -180.0, 180.0, Unit::Degrees, 0.0).when("mode", ADJUST),
                float("saturation", -100.0, 100.0, Unit::None, 0.0).when("mode", ADJUST),
                float("colorHue", 0.0, 360.0, Unit::Degrees, 0.0).when("mode", COLORIZE),
                float("colorSaturation", 0.0, 100.0, Unit::None, 25.0).when("mode", COLORIZE),
                float("lightness", -100.0, 100.0, Unit::None, 0.0),
            ],
        }
    }
}

/// 3 行とも w の行列 L の (i, j)。
fn l(j: usize) -> f64 {
    LUMA[j]
}

/// 単位の行列 I の (i, j)。
fn id(i: usize, j: usize) -> f64 {
    if i == j { 1.0 } else { 0.0 }
}

/// 輝度の係数 w の色相の回転の S（各行の和が 0・wᵀS = 0。描画では w = [`LUMA`]）。
pub fn hue_s(w: [f64; 3]) -> Matrix {
    let [wr, wg, wb] = w;
    [
        [-wr, -wg, 1.0 - wb],
        [
            (wr * wr + wb * (1.0 - wr)) / wg,
            wr - wb,
            -(wr * (1.0 - wb) + wb * wb) / wg,
        ],
        [-(1.0 - wr), wg, wb],
    ]
}

/// 色相の回転 `H = L + cos h·(I − L) + sin h·S`（h は度。0 は単位の行列）。
pub fn hue_matrix(degrees: f64) -> Matrix {
    if degrees == 0.0 {
        return IDENTITY;
    }
    let h = degrees * std::f64::consts::PI / 180.0;
    let (c, s) = (math::cos(h), math::sin(h));
    let sm = hue_s(LUMA);
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = l(j) + c * (id(i, j) - l(j)) + s * sm[i][j];
        }
    }
    m
}

/// 彩度 `Sat(s) = L + s·(I − L)`（s = 1 + t_S。t_S = 0 は単位の行列）。
pub fn saturation_matrix(t: f64) -> Matrix {
    if t == 0.0 {
        return IDENTITY;
    }
    let s = 1.0 + t;
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = l(j) + s * (id(i, j) - l(j));
        }
    }
    m
}

/// 行列の積 a·b（(i, j) は `a[i][0]·b[0][j] + a[i][1]·b[1][j] + a[i][2]·b[2][j]` を左から足す）。
pub fn mul(a: &Matrix, b: &Matrix) -> Matrix {
    let mut m = [[0.0; 3]; 3];
    for (i, row) in m.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    m
}

/// 行列を掛けて [0, 1] に切る（各行は左から足す）。
pub fn apply_matrix(m: &Matrix, v: [f64; 3]) -> [f64; 3] {
    let row = |r: &[f64; 3]| lut::clamp01(r[0] * v[0] + r[1] * v[1] + r[2] * v[2]);
    [row(&m[0]), row(&m[1]), row(&m[2])]
}

/// CSS Color 4 の HSL → RGB（h は度 0〜360、s・l は 0〜1）。`k = (n + h/30) mod 12`、`a = s·min(l, 1 − l)`、
/// `f(n) = l − a·max(−1, min(k − 3, 9 − k, 1))` の (f(0), f(8), f(4))。
pub fn hsl_to_rgb(h: f64, s: f64, l: f64) -> [f64; 3] {
    let hk = h / 30.0;
    let a = s * math::min(l, 1.0 - l);
    let f = |n: f64| {
        // h は 0〜360 なので n + h/30 は 0〜20。12 を 1 度引けば 0〜12 に入る（引き算は丸めない）
        let mut k = n + hk;
        if k >= 12.0 {
            k -= 12.0;
        }
        l - a * math::max(-1.0, math::min(math::min(k - 3.0, 9.0 - k), 1.0))
    };
    [f(0.0), f(8.0), f(4.0)]
}

impl HslParams {
    /// 調整のモードの行列 `Sat·H`（色相・彩度がどちらも 0 なら None＝掛けない）。
    pub fn matrix(&self) -> Option<Matrix> {
        if self.hue == 0.0 && self.saturation == 0.0 {
            return None;
        }
        Some(mul(
            &saturation_matrix(self.saturation / 100.0),
            &hue_matrix(self.hue),
        ))
    }

    /// 画素の色（符号化された値 0〜1）に当てる。
    pub fn map(&self, m: Option<&Matrix>, v: [f64; 3]) -> [f64; 3] {
        let tl = self.lightness / 100.0;
        match self.mode {
            HslMode::Adjust => {
                let v = match m {
                    Some(m) => apply_matrix(m, v),
                    None => v,
                };
                v.map(|x| adjust::lighten(x, tl))
            }
            HslMode::Colorize => {
                let y = adjust::lighten(lut::clamp01(adjust::luma_f(v)), tl);
                hsl_to_rgb(self.color_hue, self.color_saturation / 100.0, y)
            }
        }
    }
}

impl Adjust for HslParams {
    const NAME: &'static str = Hsl::ID;

    fn identity(&self) -> bool {
        self.mode == HslMode::Adjust
            && self.hue == 0.0
            && self.saturation == 0.0
            && self.lightness == 0.0
    }

    fn widen(&self) -> bool {
        self.mode == HslMode::Colorize
    }

    fn raster(
        &self,
        src: &Raster,
        out_fmt: PixelFormat,
        mon: &dyn Monitor,
        pick: Option<(&Tiles, Option<&Raster>)>,
    ) -> Result<Raster, EngineError> {
        let m = self.matrix();
        adjust::mix(src, out_fmt, mon, pick, |v| self.map(m.as_ref(), v))
    }
}

/// 色相・彩度・明度。
pub struct Hsl;

impl Op for Hsl {
    const ID: &'static str = "adjust.hsl";
    const VERSION: u16 = 1;
    type Params = HslParams;

    fn signature() -> Signature {
        adjust::signature(Numeric::Float)
    }

    fn numeric_for(p: &HslParams) -> Numeric {
        if p.identity() {
            Numeric::Exact
        } else {
            Numeric::Float
        }
    }

    fn infer(p: &HslParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        adjust::infer(p, inputs, &Self::signature())
    }

    fn apply(
        p: &HslParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        adjust::apply(p, inputs, cx.mon, None).map(Applied::value)
    }

    fn examples() -> Vec<Example<HslParams>> {
        let noise = |w, h, fmt, seed| InputGen::Noise { w, h, fmt, seed };
        let adjust = |hue, saturation, lightness| HslParams {
            hue,
            saturation,
            lightness,
            ..HslParams::default()
        };
        let colorize = |color_hue, color_saturation, lightness| HslParams {
            mode: HslMode::Colorize,
            color_hue,
            color_saturation,
            lightness,
            ..HslParams::default()
        };
        vec![
            Example {
                name: "hue-saturation-rgba8-across-tiles",
                params: adjust(73.0, 35.0, -20.0),
                inputs: vec![noise(300, 270, PixelFormat::Rgba8, 141)],
            },
            Example {
                name: "desaturate-lighten-rgb16",
                params: adjust(-150.0, -60.0, 40.0),
                inputs: vec![noise(41, 37, PixelFormat::Rgb16, 142)],
            },
            Example {
                name: "saturation-gray8-stays-gray",
                params: adjust(0.0, 80.0, 15.0),
                inputs: vec![noise(33, 29, PixelFormat::Gray8, 143)],
            },
            Example {
                name: "colorize-grayA16-widens",
                params: colorize(210.0, 45.0, -10.0),
                inputs: vec![noise(27, 31, PixelFormat::GrayA16, 144)],
            },
            Example {
                name: "colorize-indexed-frames-palette",
                params: colorize(35.0, 80.0, 25.0),
                inputs: vec![InputGen::NoiseFrames {
                    w: 9,
                    h: 7,
                    fmt: PixelFormat::Indexed8,
                    count: 2,
                    seed: 145,
                }],
            },
            Example {
                name: "lightness-only-rgb8",
                params: adjust(0.0, 0.0, -55.0),
                inputs: vec![noise(23, 19, PixelFormat::Rgb8, 146)],
            },
            Example {
                name: "identity-rgba16",
                params: HslParams::default(),
                inputs: vec![noise(19, 23, PixelFormat::Rgba16, 147)],
            },
        ]
    }

    fn effect(p: &HslParams, _inputs: &[Shape]) -> Area {
        if p.identity() { Area::Empty } else { Area::All }
    }

    const REGION: bool = true;

    fn reach(_p: &HslParams, _inputs: &[Shape]) -> Reach {
        Reach::Same
    }

    fn apply_region(
        p: &HslParams,
        inputs: &[&Value],
        tiles: &FrameTiles,
        base: Option<&Value>,
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Applied, EngineError>> {
        Some(adjust::apply(p, inputs, cx.mon, Some((tiles, base))).map(Applied::value))
    }

    fn preview(_p: &HslParams) -> Preview {
        Preview::Scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f64; 3], b: [f64; 3], tol: f64) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
    }

    /// S は各行の和が 0 で wᵀS = 0。w = (0.213, 0.715, 0.072) なら Filter Effects の hueRotate の sin の項の 9 つの値に
    /// なる（仕様の値は小数 3 桁に丸めてあるので 1.5e-3 で合う）。
    #[test]
    fn hue_s_keeps_gray_and_luminance() {
        let s = hue_s(LUMA);
        for row in &s {
            assert!((row[0] + row[1] + row[2]).abs() < 1e-15);
        }
        let [r, g, b] = s;
        for ((x, y), z) in r.iter().zip(g).zip(b) {
            let c = LUMA[0] * x + LUMA[1] * y + LUMA[2] * z;
            assert!(c.abs() < 1e-15, "{c}");
        }
        let fe = [
            [-0.213, -0.715, 0.928],
            [0.143, 0.140, -0.283],
            [-0.787, 0.715, 0.072],
        ];
        for (row, want) in hue_s([0.213, 0.715, 0.072]).iter().zip(fe) {
            assert!(close(*row, want, 1.5e-3), "{row:?} {want:?}");
        }
    }

    /// 回転は足し算になる：H(50)·H(70) = H(120)（S の大きさが違えば成り立たない）。
    #[test]
    fn hue_rotations_compose() {
        let m = mul(&hue_matrix(50.0), &hue_matrix(70.0));
        for (row, want) in m.iter().zip(hue_matrix(120.0)) {
            assert!(close(*row, want, 1e-14), "{row:?} {want:?}");
        }
    }

    /// 色相の回転と彩度の行列は灰色と輝度を保ち、色相 180° を 2 回で元に戻り、彩度 −100 は輝度の灰色になる。
    #[test]
    fn matrices_keep_gray_and_luminance() {
        let red = [1.0, 0.2, 0.1];
        for deg in [-180.0, -73.0, 0.0, 41.0, 120.0, 180.0] {
            let h = hue_matrix(deg);
            let g = [0.37, 0.37, 0.37];
            let o = [0, 1, 2].map(|i| h[i][0] * g[0] + h[i][1] * g[1] + h[i][2] * g[2]);
            assert!(close(o, g, 1e-15), "{deg} {o:?}");
            let o = [0, 1, 2].map(|i| h[i][0] * red[0] + h[i][1] * red[1] + h[i][2] * red[2]);
            assert!(
                (adjust::luma_f(o) - adjust::luma_f(red)).abs() < 1e-15,
                "{deg}"
            );
        }
        let twice = mul(&hue_matrix(180.0), &hue_matrix(180.0));
        for (i, row) in twice.iter().enumerate() {
            for (j, v) in row.iter().enumerate() {
                assert!((v - id(i, j)).abs() < 1e-12, "{i} {j} {v}");
            }
        }
        let gray = saturation_matrix(-1.0);
        let y = adjust::luma_f(red);
        let o = [0, 1, 2].map(|i| gray[i][0] * red[0] + gray[i][1] * red[1] + gray[i][2] * red[2]);
        assert!(close(o, [y; 3], 1e-15), "{o:?}");
        assert_eq!(hue_matrix(0.0), IDENTITY);
        assert_eq!(saturation_matrix(0.0), IDENTITY);
    }

    /// 色相 +120° は赤を緑の側へ回す（Filter Effects と同じ向き）。彩度を上げると色の差が広がる。
    #[test]
    fn hue_rotates_forward_and_saturation_spreads() {
        let p = HslParams {
            hue: 120.0,
            ..HslParams::default()
        };
        let m = p.matrix().unwrap();
        let o = p.map(Some(&m), [0.8, 0.2, 0.2]);
        assert!(o[1] > o[0] && o[1] > o[2], "{o:?}");
        let p = HslParams {
            saturation: 50.0,
            ..HslParams::default()
        };
        let m = p.matrix().unwrap();
        let o = p.map(Some(&m), [0.6, 0.4, 0.3]);
        assert!(o[0] > 0.6 && o[2] < 0.3, "{o:?}");
    }

    /// 明度は t > 0 で白へ、t < 0 で黒へ直線で寄せる。
    #[test]
    fn lightness_moves_toward_white_or_black() {
        assert_eq!(adjust::lighten(0.4, 0.5), 0.7);
        assert_eq!(adjust::lighten(0.4, -0.5), 0.2);
        assert_eq!(adjust::lighten(0.4, 0.0), 0.4);
        assert_eq!(adjust::lighten(0.4, 1.0), 1.0);
        assert_eq!(adjust::lighten(0.4, -1.0), 0.0);
    }

    /// CSS Color 4 の HSL → RGB：原色・灰色（彩度 0）・明度 0.5 の色相 360 は 0 と同じ。
    #[test]
    fn hsl_to_rgb_matches_css() {
        assert_eq!(hsl_to_rgb(0.0, 1.0, 0.5), [1.0, 0.0, 0.0]);
        assert_eq!(hsl_to_rgb(120.0, 1.0, 0.5), [0.0, 1.0, 0.0]);
        assert_eq!(hsl_to_rgb(240.0, 1.0, 0.5), [0.0, 0.0, 1.0]);
        assert_eq!(hsl_to_rgb(60.0, 1.0, 0.5), [1.0, 1.0, 0.0]);
        assert_eq!(hsl_to_rgb(360.0, 1.0, 0.5), hsl_to_rgb(0.0, 1.0, 0.5));
        assert_eq!(hsl_to_rgb(200.0, 0.0, 0.3), [0.3, 0.3, 0.3]);
        // CSS の例：hsl(30 100% 25%) は rgb(50% 25% 0%)
        assert!(close(hsl_to_rgb(30.0, 1.0, 0.25), [0.5, 0.25, 0.0], 1e-15));
    }

    /// 色付けは輝度の灰色（彩度 0）なら R = G = B = 明度を当てた Y。
    #[test]
    fn colorize_uses_luminance() {
        let p = HslParams {
            mode: HslMode::Colorize,
            color_saturation: 0.0,
            lightness: 20.0,
            ..HslParams::default()
        };
        let v = [0.9, 0.3, 0.1];
        let y = adjust::lighten(adjust::luma_f(v), 0.2);
        assert_eq!(p.map(None, v), [y; 3]);
    }
}
