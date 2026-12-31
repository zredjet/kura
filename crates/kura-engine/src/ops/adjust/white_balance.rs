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

/// 線形光 RGB `[L_R, L_G, L_B]`（各 > 0）を中立グレー（`L'_R == L'_G == L'_B`）にする `(temperature, tint)` を逆算する。
///
/// - 順変換 `g_R = 2^(K_T·t_T), g_G = 2^(−K_G·t_U), g_B = 2^(−K_T·t_T)` から
///   `t_T = log2(L_B / L_R) / (2·K_T)`、`t_U = (log2(L_G) − 0.5·(log2(L_R) + log2(L_B))) / K_G` を求める
///   （`auto_white_balance` と同じ対称式）。
/// - 0 以下や非有限チャンネルを含む画素は逆算不能のため `None` を返す。
/// - 結果は `[-100, 100]` にクランプし、`0.1` 刻みに丸めて `-0.0` を `0.0` に正規化する。
pub fn solve_gray_point(linear_rgb: [f64; 3]) -> Option<(f64, f64)> {
    let [lr, lg, lb] = linear_rgb;
    if !(lr.is_finite() && lg.is_finite() && lb.is_finite()) || lr <= 0.0 || lg <= 0.0 || lb <= 0.0
    {
        return None;
    }
    let log_r = math::log2(lr);
    let log_g = math::log2(lg);
    let log_b = math::log2(lb);
    let tt = (log_b - log_r) / (2.0 * K_T);
    let tu = (log_g - 0.5 * (log_r + log_b)) / K_G;
    if !(tt.is_finite() && tu.is_finite()) {
        return None;
    }
    let round_tenth = |v: f64| {
        let clamped = math::min(math::max(v, -100.0), 100.0);
        let r = (clamped * 10.0).round() / 10.0;
        if r == 0.0 { 0.0 } else { r }
    };
    Some((round_tenth(tt * 100.0), round_tenth(tu * 100.0)))
}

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
    /// 線形光に掛ける (R, G, B) の倍率 `g_c / n`（0 の引数は冪をスキップして利得 1）。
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

    /// `solve_gray_point`：8bit / 16bit・単一チャンネル飽和・クランプ・ゼロ/NaN・グレーの往復検証。
    #[test]
    fn solve_gray_point_inverts_linear_gains_and_handles_edges() {
        // グレーは常に (0.0, 0.0)
        assert_eq!(solve_gray_point([0.2, 0.2, 0.2]), Some((0.0, 0.0)));
        // 0・負・非有限は None
        assert_eq!(solve_gray_point([0.0, 0.5, 0.5]), None);
        assert_eq!(solve_gray_point([0.5, -0.1, 0.5]), None);
        assert_eq!(solve_gray_point([f64::NAN, 0.5, 0.5]), None);
        assert_eq!(solve_gray_point([f64::INFINITY, 0.5, 0.5]), None);

        // 8bit 往復（クランプされない範囲で中立グレーへ ±1 LSB 以内に収まる）
        let t8 = tables(false);
        for px in [[210u32, 180, 140], [130, 175, 205], [160, 152, 165]] {
            let lin = [
                f64::from(t8.dec[px[0] as usize]),
                f64::from(t8.dec[px[1] as usize]),
                f64::from(t8.dec[px[2] as usize]),
            ];
            let (temp, tint) = solve_gray_point(lin).unwrap();
            let f = wb(temp, tint).factors();
            let out: Vec<u32> = (0..3)
                .map(|c| lut::linear_entry(false, px[c], |l| math::min(l * f[c], 1.0)))
                .collect();
            let diff = out.iter().copied().max().unwrap() - out.iter().copied().min().unwrap();
            assert!(diff <= 1, "8bit {px:?} -> ({temp}, {tint}) -> {out:?}");
        }
        // 色かぶり上限（K_G = 0.25）を超えるマゼンタ寄りは tint = -100 にクランプしつつ R/B は中立化する
        let clamped_tint_lin = [
            f64::from(t8.dec[160]),
            f64::from(t8.dec[140]),
            f64::from(t8.dec[165]),
        ];
        let (ct_temp, ct_tint) = solve_gray_point(clamped_tint_lin).unwrap();
        assert_eq!(ct_tint, -100.0);
        let ct_f = wb(ct_temp, ct_tint).factors();
        let ct_r = lut::linear_entry(false, 160, |l| math::min(l * ct_f[0], 1.0));
        let ct_b = lut::linear_entry(false, 165, |l| math::min(l * ct_f[2], 1.0));
        assert!(ct_r.abs_diff(ct_b) <= 1, "R={ct_r} B={ct_b}");

        // 16bit 往復（±128 / 65535 以内）
        let t16 = tables(true);
        let px16 = [42_000u32, 36_000, 31_000];
        let lin16 = [
            f64::from(t16.dec[px16[0] as usize]),
            f64::from(t16.dec[px16[1] as usize]),
            f64::from(t16.dec[px16[2] as usize]),
        ];
        let (temp16, tint16) = solve_gray_point(lin16).unwrap();
        let f16 = wb(temp16, tint16).factors();
        let out16: Vec<u32> = (0..3)
            .map(|c| lut::linear_entry(true, px16[c], |l| math::min(l * f16[c], 1.0)))
            .collect();
        let diff16 = out16.iter().copied().max().unwrap() - out16.iter().copied().min().unwrap();
        assert!(diff16 <= 128, "16bit ({temp16}, {tint16}) -> {out16:?}");

        // 単一チャンネル飽和 (255, 210, 190)：負の色温度方向へ冷やしつつ有効値を返す
        let sat = [
            f64::from(t8.dec[255]),
            f64::from(t8.dec[210]),
            f64::from(t8.dec[190]),
        ];
        let (sat_t, _sat_u) = solve_gray_point(sat).unwrap();
        assert!(sat_t < 0.0 && (-100.0..=100.0).contains(&sat_t));

        // 極端な偏りは [-100, 100] にクランプ
        let (ct, cu) = solve_gray_point([0.001, 0.9, 0.9]).unwrap();
        assert_eq!(ct, 100.0);
        assert_eq!(cu, 100.0);
    }
}
