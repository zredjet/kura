//! 超越関数（docs/editing.md §8.2）。
//!
//! OS の libm はバージョンや OS で結果が変わることがあるので、結果に効く計算はここの関数だけを使う。
//! 内容は `libm` クレート（バージョンを `=` で固定し、CPU 固有の実装を外している）。
//! `sqrt`・`mul_add`・`round_ties_even` など IEEE で一意に決まるものは std をそのまま使ってよい。

/// x の y 乗。
pub fn pow(x: f64, y: f64) -> f64 {
    libm::pow(x, y)
}

/// e の x 乗。
pub fn exp(x: f64) -> f64 {
    libm::exp(x)
}

/// e の x 乗 − 1（x が 0 に近くても桁落ちしない。イコライザの極の 1 − r。M17 段 2）。
pub fn expm1(x: f64) -> f64 {
    libm::expm1(x)
}

/// 自然対数。
pub fn ln(x: f64) -> f64 {
    libm::log(x)
}

/// 常用対数。
pub fn log10(x: f64) -> f64 {
    libm::log10(x)
}

/// 2 を底とする対数（自動ホワイトバランスなどの正確な対数。サンプルごとの近似は [`log2_approx`]）。
pub fn log2(x: f64) -> f64 {
    libm::log2(x)
}

/// 正弦。
pub fn sin(x: f64) -> f64 {
    libm::sin(x)
}

/// 余弦。
pub fn cos(x: f64) -> f64 {
    libm::cos(x)
}

/// 正接。
pub fn tan(x: f64) -> f64 {
    libm::tan(x)
}

/// 逆正接（Vorbis のエンコーダの Bark の写像 `toBARK` が使う。libvorbis の scales.h:78）。
pub fn atan(x: f64) -> f64 {
    libm::atan(x)
}

/// 2 引数の逆正接 `atan2(y, x)`（`[-π, π]`。`libm::atan2` の正確な値）。
pub fn atan2(y: f64, x: f64) -> f64 {
    libm::atan2(y, x)
}

/// 有限かつ非ゼロかつ `1e-50 <= max(|x|, |y|) <= 1e50` に対する純 IEEE-754 四則 `atan2` 近似核（`mul_add`・`libm` 不使用）。
///
/// 八分円還元（`mn = min(|x|, |y|)`, `mx = max(|x|, |y|)`）と `[5/4]` 斉次有理式
/// `mn * (A0*mx^4 + mn^2*(A1*mx^2 + A2*mn^2)) / (mx * (mx^4 + mn^2*(B1*mx^2 + B2*mn^2)))` により
/// 分岐なし・単一除算で計算する（最大誤差 `< 3e-7 rad`、`u16` 1 LSB の 1/300 以下、軸上は厳密一致、45° は 2 のべき乗スケールで厳密一致・一般スケールでも数 ULP 以内）。
/// 式と係数は凍結する（TS `src/lib/paint.ts` の `atan2Approx` と 1 ビット完全一致）。
#[inline(always)]
pub(crate) fn atan2_approx_finite(y: f64, x: f64) -> f64 {
    const A0: f64 = 0.999_998_940_972_245_4;
    const A1: f64 = 0.656_803_503_300_333_4;
    const A2: f64 = 0.040_648_131_115_477_58;
    const B1: f64 = 0.990_082_327_183_604_2;
    const B2: f64 = 0.171_178_870_633_925_03;

    let ax = x.abs();
    let ay = y.abs();
    let swap = ay > ax;
    let mn = if swap { ax } else { ay };
    let mx = if swap { ay } else { ax };
    let m2 = mn * mn;
    let mx2 = mx * mx;
    let mx4 = mx2 * mx2;
    let num = mn * (A0 * mx4 + m2 * (A1 * mx2 + A2 * m2));
    let den = mx * (mx4 + m2 * (B1 * mx2 + B2 * m2));
    let r0 = num / den;
    let r1 = if swap {
        std::f64::consts::FRAC_PI_2 - r0
    } else {
        r0
    };
    let r2 = if x < 0.0 {
        std::f64::consts::PI - r1
    } else {
        r1
    };
    if y.is_sign_negative() { -r2 } else { r2 }
}

/// 2 引数の逆正接の純 IEEE-754 `f64` 四則近似（M23 段 2。角度グラデーション。docs/editing.md §23.3）。
///
/// `+ - * /` と `abs` のみ（`mul_add`・`libm` 不使用）で計算するため、Rust（arm64/x86_64）と
/// TypeScript（V8/WebKit JSC）で 1 ビット完全一致する。最大誤差 `< 3 × 10⁻⁷ rad`（`u16` 1 LSB の 1/300 以下）。
/// 軸上（`x == 0`・`y == 0`）は厳密一致、45°（`|x| == |y|`）は 2 のべき乗スケールで厳密一致（一般スケールでも数 ULP 以内）。式は凍結する（変えるなら使う操作のバージョンを上げる）。
#[inline]
pub fn atan2_approx(y: f64, x: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        return f64::NAN;
    }
    let ax = x.abs();
    let ay = y.abs();
    if ax == 0.0 && ay == 0.0 {
        return if x.is_sign_negative() {
            if y.is_sign_negative() {
                -std::f64::consts::PI
            } else {
                std::f64::consts::PI
            }
        } else if y.is_sign_negative() {
            -0.0
        } else {
            0.0
        };
    }
    if ax.is_infinite() || ay.is_infinite() {
        let r = if ax.is_infinite() && ay.is_infinite() {
            if x < 0.0 {
                3.0 * std::f64::consts::FRAC_PI_4
            } else {
                std::f64::consts::FRAC_PI_4
            }
        } else if ay.is_infinite() {
            std::f64::consts::FRAC_PI_2
        } else if x < 0.0 {
            std::f64::consts::PI
        } else {
            0.0
        };
        return if y.is_sign_negative() { -r } else { r };
    }
    let mx = if ay > ax { ay } else { ax };
    if !(1e-50..=1e50).contains(&mx) {
        return atan2_approx_finite(y / mx, x / mx);
    }
    atan2_approx_finite(y, x)
}

/// √(x² + y²)（途中であふれない）。
pub fn hypot(x: f64, y: f64) -> f64 {
    libm::hypot(x, y)
}

/// x · 2^n（正確。Vorbis の codebook の `_float32_unpack` が使う。libvorbis の sharedbook.c:79）。
pub fn ldexp(x: f64, n: i32) -> f64 {
    libm::ldexp(x, n)
}

/// 大きいほう（IEEE 754-2019 の maximumNumber）。NaN は捨ててもう一方を返す。-0 < +0 として扱う
/// （std の `f64::max` は ±0 のどちらを返すか決まっていないので使わない）。
pub fn max(a: f64, b: f64) -> f64 {
    // 等しい（±0）なら +0 を選ぶ
    if a.is_nan() {
        b
    } else if b.is_nan() || a > b || (a == b && a.is_sign_positive()) {
        a
    } else {
        b
    }
}

/// 小さいほう（IEEE 754-2019 の minimumNumber）。NaN は捨ててもう一方を返す。-0 < +0 として扱う。
pub fn min(a: f64, b: f64) -> f64 {
    // 等しい（±0）なら -0 を選ぶ
    if a.is_nan() {
        b
    } else if b.is_nan() || a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}

/// `max` の f32 版。
pub fn max32(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a > b || (a == b && a.is_sign_positive()) {
        a
    } else {
        b
    }
}

/// `min` の f32 版。
pub fn min32(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}

/// デシベルを振幅の倍率にする（10 の dB/20 乗）。
pub fn db_to_gain(db: f64) -> f64 {
    pow(10.0, db / 20.0)
}

/// 振幅の倍率をデシベルにする（20 log10）。0 以下は負の無限大。
pub fn gain_to_db(gain: f64) -> f64 {
    if gain <= 0.0 {
        f64::NEG_INFINITY
    } else {
        20.0 * log10(gain)
    }
}

/// 2 を底とする対数の近似（M18 段 1。ダイナミクスの検出の dB。docs/editing.md §18.8）。IEEE の四則とビット操作だけで決まる
/// （`mul_add` を使わない）：x = m·2^e（m は [√½, √2)）、s = (m − 1)/(m + 1)、ln m = 2s(1 + s²/3 + s⁴/5 + s⁶/7)。
/// 誤差は 5·10⁻⁸ 以下（dB で 3·10⁻⁷）。0 は −∞、負・NaN は NaN、+∞ は +∞。式は凍結する（変えるなら使う操作のバージョンを上げる）。
pub fn log2_approx(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    // サブノーマルは 2⁵⁴ 倍して正規化する（正確）
    let (x, bias) = if x < f64::MIN_POSITIVE {
        (x * 18_014_398_509_481_984.0, 54i64)
    } else {
        (x, 0)
    };
    let bits = x.to_bits();
    let mut e = ((bits >> 52) & 0x7FF) as i64 - 1023 - bias;
    let mut m = f64::from_bits((bits & 0x000F_FFFF_FFFF_FFFF) | 0x3FF0_0000_0000_0000);
    if m > std::f64::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let s = (m - 1.0) / (m + 1.0);
    let z = s * s;
    let p = 1.0 + z * (1.0 / 3.0 + z * (0.2 + z * (1.0 / 7.0)));
    e as f64 + 2.0 * s * p * std::f64::consts::LOG2_E
}

/// 2 の y 乗の近似（M18 段 1。ダイナミクスの利得の倍率。docs/editing.md §18.8）。IEEE の四則とビット操作だけで決まる
/// （`mul_add` を使わない）：y = n + f（n は最も近い整数・f は [−½, ½)）、2^f = e^z（z = f·ln 2）の 7 次の Taylor、2^n は
/// 指数のビット。相対誤差は 10⁻⁸ 以下（dB で 10⁻⁷）。y < −1022 は 0、y ≥ 1024 は +∞、NaN は NaN。式は凍結する。
pub fn exp2_approx(y: f64) -> f64 {
    if y.is_nan() {
        return f64::NAN;
    }
    if y >= 1024.0 {
        return f64::INFINITY;
    }
    if y < -1022.0 {
        return 0.0;
    }
    let n = (y + 0.5).floor();
    let z = (y - n) * std::f64::consts::LN_2;
    let p = 1.0
        + z * (1.0
            + z * (0.5
                + z * (1.0 / 6.0
                    + z * (1.0 / 24.0
                        + z * (1.0 / 120.0 + z * (1.0 / 720.0 + z * (1.0 / 5_040.0)))))));
    // n は [−1022, 1024]。1024 は 2¹⁰²³·2 で表す
    let n = n as i64;
    if n > 1023 {
        return p * 2.0 * f64::from_bits(((1023 + 1023) as u64) << 52);
    }
    p * f64::from_bits(((n + 1023) as u64) << 52)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ±0 と NaN の扱いを決めた max・min（引数の順によらない）。
    #[test]
    fn max_min_define_signed_zero_and_nan() {
        let bits = |x: f64| x.to_bits();
        for (a, b) in [(0.0, -0.0), (-0.0, 0.0)] {
            assert_eq!(bits(max(a, b)), bits(0.0));
            assert_eq!(bits(min(a, b)), bits(-0.0));
            assert_eq!(max32(a as f32, b as f32).to_bits(), 0.0f32.to_bits());
            assert_eq!(min32(a as f32, b as f32).to_bits(), (-0.0f32).to_bits());
        }
        assert_eq!(max(f64::NAN, 1.0), 1.0);
        assert_eq!(max(1.0, f64::NAN), 1.0);
        assert_eq!(min(f64::NAN, -1.0), -1.0);
        assert!(max(f64::NAN, f64::NAN).is_nan());
        assert_eq!((max(1.0, 2.0), max(2.0, 1.0)), (2.0, 2.0));
        assert_eq!((min(1.0, 2.0), min(2.0, 1.0)), (1.0, 1.0));
        assert_eq!(max(f64::NEG_INFINITY, -1.0), -1.0);
        assert_eq!(max32(f32::NAN, 3.0), 3.0);
    }

    /// 実装を凍結する：この値が変わったら、libm のバージョンを上げたか実装を変えたということ（ADR-136）。
    /// 値はこの実装で一度計算して書き写したもの。真の値との差が 1 ULP 以内であることも確認する。
    #[test]
    fn frozen_bits() {
        let cases: [(&str, f64, f64, u64); 10] = [
            (
                "exp(1)",
                exp(1.0),
                std::f64::consts::E,
                0x4005_bf0a_8b14_576a,
            ),
            (
                "ln(10)",
                ln(10.0),
                std::f64::consts::LN_10,
                0x4002_6bb1_bbb5_5516,
            ),
            (
                "log10(2)",
                log10(2.0),
                std::f64::consts::LOG10_2,
                0x3fd3_4413_509f_79ff,
            ),
            (
                "log2(3)",
                log2(3.0),
                1.584_962_500_721_156_3,
                0x3ff9_5c01_a39f_bd68,
            ),
            (
                "sin(1)",
                sin(1.0),
                0.841_470_984_807_896_5,
                0x3fea_ed54_8f09_0cee,
            ),
            (
                "cos(1)",
                cos(1.0),
                0.540_302_305_868_139_8,
                0x3fe1_4a28_0fb5_068c,
            ),
            (
                "db_to_gain(-6)",
                db_to_gain(-6.0),
                0.501_187_233_627_272_2,
                0x3fe0_09b9_cf33_4252,
            ),
            (
                "atan(0.5)",
                atan(0.5),
                0.463_647_609_000_806_1,
                0x3fdd_ac67_0561_bb4f,
            ),
            (
                "hypot(1, 2)",
                hypot(1.0, 2.0),
                2.236_067_977_499_79,
                0x4001_e377_9b97_f4a8,
            ),
            (
                "ldexp(1.5, -3)",
                ldexp(1.5, -3),
                0.1875,
                0x3fc8_0000_0000_0000,
            ),
        ];
        let mut report = String::new();
        for (name, value, truth, _) in &cases {
            report.push_str(&format!("{name}: {value:?} {:#018x}\n", value.to_bits()));
            assert!(
                (value.to_bits() as i64 - truth.to_bits() as i64).abs() <= 1,
                "{name}: {value} と {truth} が 1 ULP より離れています"
            );
        }
        for (name, value, _, bits) in &cases {
            assert_eq!(value.to_bits(), *bits, "{name}\n{report}");
        }
    }

    /// `atan2` の実装を凍結する（ADR-136・M23 段 2）。
    #[test]
    fn frozen_atan2_bits() {
        let cases: [(&str, f64, f64, u64); 3] = [
            (
                "atan2(1, 2)",
                atan2(1.0, 2.0),
                0.463_647_609_000_806_1,
                0x3fdd_ac67_0561_bb4f,
            ),
            (
                "atan2(-1, -2)",
                atan2(-1.0, -2.0),
                -2.677_945_044_588_987,
                0xc005_6c6e_7397_f5ae,
            ),
            (
                "atan2(0, -1)",
                atan2(0.0, -1.0),
                std::f64::consts::PI,
                0x4009_21fb_5444_2d18,
            ),
        ];
        for (name, value, truth, bits) in cases {
            assert!(
                (value.to_bits() as i64 - truth.to_bits() as i64).abs() <= 1,
                "{name}: {value} と {truth} が 1 ULP より離れています"
            );
            assert_eq!(
                value.to_bits(),
                bits,
                "{name}: got {:#018x}",
                value.to_bits()
            );
        }
    }

    #[test]
    fn db_round_trip_is_close() {
        for db in [-60.0, -6.0, 0.0, 3.0, 12.0] {
            assert!((gain_to_db(db_to_gain(db)) - db).abs() < 1e-9);
        }
        assert_eq!(db_to_gain(0.0), 1.0);
        assert_eq!(gain_to_db(0.0), f64::NEG_INFINITY);
    }

    /// 近似の log2・exp2：正確な値との差の上限、端の値、サブノーマル。
    #[test]
    fn approximations_hold_their_bounds() {
        let mut worst = 0.0f64;
        let mut x = 1e-300f64;
        while x < 1e300 {
            let d = (log2_approx(x) - libm::log2(x)).abs();
            worst = max(worst, d);
            x *= 1.000_37;
        }
        assert!(worst < 5e-8, "log2 {worst}");
        for k in -1074..1024 {
            let x = ldexp(1.0, k);
            assert_eq!(log2_approx(x), f64::from(k), "{k}");
        }
        assert!((log2_approx(f64::from_bits(1)) + 1074.0).abs() < 1e-9);
        assert_eq!(log2_approx(0.0), f64::NEG_INFINITY);
        assert!(log2_approx(-1.0).is_nan() && log2_approx(f64::NAN).is_nan());
        assert_eq!(log2_approx(f64::INFINITY), f64::INFINITY);
        let mut worst = 0.0f64;
        let mut y = -1000.0f64;
        while y < 1000.0 {
            let want = libm::exp2(y);
            worst = max(worst, ((exp2_approx(y) - want) / want).abs());
            y += 0.000_731;
        }
        assert!(worst < 1e-8, "exp2 {worst}");
        for k in -1022..1024 {
            assert_eq!(exp2_approx(f64::from(k)), ldexp(1.0, k), "{k}");
        }
        assert_eq!(exp2_approx(-1023.0), 0.0);
        assert_eq!(exp2_approx(1024.0), f64::INFINITY);
        assert!(exp2_approx(f64::NAN).is_nan());
        assert!((exp2_approx(1023.4) / libm::exp2(1023.4) - 1.0).abs() < 1e-8);
    }

    /// `atan2_approx`：全周誤差 `< 3e-7 rad`、軸・45°・符号付きゼロ・極大／極小値・無限大・NaN。
    #[test]
    fn atan2_approx_holds_its_bounds_and_exact_axes() {
        let mut worst = 0.0f64;
        // 360° 全周 100,000 点
        for i in 0..100_000 {
            let theta =
                -std::f64::consts::PI + std::f64::consts::TAU * (f64::from(i) + 0.37) / 100_000.0;
            let x = cos(theta);
            let y = sin(theta);
            let got = atan2_approx(y, x);
            let want = libm::atan2(y, x);
            let mut diff = (got - want).abs();
            if diff > std::f64::consts::PI {
                diff = (std::f64::consts::TAU - diff).abs();
            }
            worst = max(worst, diff);
        }
        assert!(worst < 3e-7, "atan2_approx 最大誤差超過: {worst:.3e}");

        // 軸と 45° 対角は厳密一致
        assert_eq!(atan2_approx(0.0, 1.0), 0.0);
        assert_eq!(atan2_approx(1.0, 1.0), std::f64::consts::FRAC_PI_4);
        assert_eq!(atan2_approx(1.0, 0.0), std::f64::consts::FRAC_PI_2);
        assert_eq!(atan2_approx(0.0, -1.0), std::f64::consts::PI);
        assert_eq!(atan2_approx(-1.0, 0.0), -std::f64::consts::FRAC_PI_2);
        assert_eq!(atan2_approx(-1.0, 1.0), -std::f64::consts::FRAC_PI_4);
        assert_eq!(atan2_approx(0.0, 0.0).to_bits(), 0.0f64.to_bits());
        assert_eq!(atan2_approx(-0.0, 0.0).to_bits(), (-0.0f64).to_bits());
        assert_eq!(atan2_approx(0.0, -0.0), std::f64::consts::PI);
        assert_eq!(atan2_approx(-0.0, -0.0), -std::f64::consts::PI);
        // 極大値・極小値・サブノーマルでも mx^5 があふれず・アンダーフローしない
        assert_eq!(atan2_approx(1e308, 1e308), std::f64::consts::FRAC_PI_4);
        assert_eq!(atan2_approx(1e-300, 1e-300), std::f64::consts::FRAC_PI_4);
        assert_eq!(
            atan2_approx(f64::from_bits(1), f64::from_bits(1)),
            std::f64::consts::FRAC_PI_4
        );
        assert_eq!(
            atan2_approx(f64::INFINITY, f64::INFINITY),
            std::f64::consts::FRAC_PI_4
        );
        assert!(atan2_approx(f64::NAN, 1.0).is_nan());
        assert!(atan2_approx(1.0, f64::NAN).is_nan());
    }
}
