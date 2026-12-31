//! 線形光への行き来（sRGB の伝達関数。docs/editing.md §5.2・§19.1）。リサイズ（`imaging::resample`）と M19 の線形光の操作
//! （露出・ホワイトバランス・ぼかし・ビネット・回転）が同じ部品を使う。値は凍結する（M19 段 1 で resample から値を変えずに
//! 切り出した。変えるなら使う操作のバージョンを上げる）。
//!
//! - 行き：8・16 ビットの `dec` の表（f32）。`dec[v] = f32(srgb_to_linear(v/M))`（f64 で求めて f32 に丸める）。
//! - 戻り：[`encode`]。`enc[v] = f32(srgb_to_linear((v + 0.5)/M))` のしきい値の表で、`enc[v] ≤ l` となる v の数（いちばん近い
//!   符号化の値）。Display P3 も伝達関数は同じ。

use std::sync::OnceLock;

use crate::math;

/// sRGB の伝達関数（符号化された値 → 線形光。f64）。
pub fn srgb_to_linear(v: f64) -> f64 {
    if v <= 0.040_45 {
        v / 12.92
    } else {
        math::pow((v + 0.055) / 1.055, 2.4)
    }
}

/// sRGB の逆伝達関数（線形光 → 符号化された値。f64、IEC 61966-2-1）。
pub fn linear_to_srgb(v: f64) -> f64 {
    if v <= 0.0 {
        0.0
    } else if v >= 1.0 {
        1.0
    } else if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * math::pow(v, 1.0 / 2.4) - 0.055
    }
}

/// 8 ビット符号化の探索を狭めるバケット数（2^12 = 4096。8 KiB の表で 94% が比較 0 回、残りが比較 1 回）。
const ENCODE_BUCKETS_8: usize = 4_096;
/// 16 ビット符号化の区分線形推定表の分割数（1024 分割 = 4 KiB の表で L1 に収まり、誤差 ±1 以内から 1〜2 回照合する）。
const ENCODE_EST_16: usize = 1_024;

/// `l ∈ (0, 1)` の単調非減少なバケット番号（`f32::sqrt` と 2 の冪乗算のみで IEEE 754 単調）。
#[inline]
fn encode_bucket8(l: f32) -> usize {
    ((l.sqrt() * ENCODE_BUCKETS_8 as f32) as usize).min(ENCODE_BUCKETS_8 - 1)
}

/// 高速符号化の補助表（8 ビットはバケット、16 ビットは 4 KiB の区分線形推定表）。
enum FastEncode {
    /// 8 ビット：`enc[v]` の範囲 `(lo, hi)`（`0..=255`、8 KiB）。
    Buckets8(Vec<(u8, u8)>),
    /// 16 ビット：`u = sqrt(l) ∈ [0, 1]` を `ENCODE_EST_16` 分割した推定値（4 KiB）。
    Est16(Vec<f32>),
}

/// 行き来の表。
pub struct Tables {
    /// `dec[v]`：符号化の値 v の線形光（f32）。長さ M + 1。
    pub dec: Vec<f32>,
    /// `enc[v] = decode((v + 0.5)/M)`。線形光の値 l は、`enc[v] ≤ l` となる v の数に符号化する。長さ M。
    pub enc: Vec<f32>,
    /// [`encode`] と全 `f32` でビット一致する高速化表。
    fast: FastEncode,
}

impl Tables {
    /// [`encode`] と全 `f32` 値でビット単位に一致する高速符号化。
    #[inline]
    pub fn encode(&self, l: f32) -> u32 {
        if l.is_nan() || l <= 0.0 {
            return 0;
        }
        let max = self.enc.len();
        if l >= 1.0 {
            return max as u32;
        }
        match &self.fast {
            FastEncode::Buckets8(brackets) => {
                let (b_lo, b_hi) = brackets[encode_bucket8(l)];
                let lo = usize::from(b_lo);
                let hi = usize::from(b_hi);
                let mut c = lo as u32;
                for &th in &self.enc[lo..hi] {
                    c += u32::from(th <= l);
                }
                c
            }
            FastEncode::Est16(est) => {
                let u = l.sqrt() * ENCODE_EST_16 as f32;
                let idx = (u as usize).min(ENCODE_EST_16 - 1);
                let frac = u - idx as f32;
                let e0 = est[idx];
                let e1 = est[idx + 1];
                let mut c = ((e0 + frac * (e1 - e0) + 0.5) as usize).min(max);
                while c > 0 && self.enc[c - 1] > l {
                    c -= 1;
                }
                while c < max && self.enc[c] <= l {
                    c += 1;
                }
                c as u32
            }
        }
    }
}

/// 8 ビット（`sixteen` が偽）か 16 ビットの表（初めて使うときに 1 度だけ作る）。
pub fn tables(sixteen: bool) -> &'static Tables {
    static T8: OnceLock<Tables> = OnceLock::new();
    static T16: OnceLock<Tables> = OnceLock::new();
    let build8 = || {
        let dec: Vec<f32> = (0..=255u32)
            .map(|v| srgb_to_linear(f64::from(v) / 255.0) as f32)
            .collect();
        let enc: Vec<f32> = (0..255u32)
            .map(|v| srgb_to_linear((f64::from(v) + 0.5) / 255.0) as f32)
            .collect();
        let mut brackets = vec![(0u8, 0u8); ENCODE_BUCKETS_8];
        let mut lo = 0usize;
        let mut hi = 0usize;
        for (b, slot) in brackets.iter_mut().enumerate() {
            while lo < enc.len() && encode_bucket8(enc[lo]) < b {
                lo += 1;
            }
            if hi < lo {
                hi = lo;
            }
            while hi < enc.len() && encode_bucket8(enc[hi]) <= b {
                hi += 1;
            }
            *slot = (lo as u8, hi as u8);
        }
        Tables {
            dec,
            enc,
            fast: FastEncode::Buckets8(brackets),
        }
    };
    let build16 = || {
        let dec: Vec<f32> = (0..=65_535u32)
            .map(|v| srgb_to_linear(f64::from(v) / 65_535.0) as f32)
            .collect();
        let enc: Vec<f32> = (0..65_535u32)
            .map(|v| srgb_to_linear((f64::from(v) + 0.5) / 65_535.0) as f32)
            .collect();
        let est: Vec<f32> = (0..=ENCODE_EST_16)
            .map(|k| {
                let u = k as f64 / ENCODE_EST_16 as f64;
                encode((u * u) as f32, &enc) as f32
            })
            .collect();
        Tables {
            dec,
            enc,
            fast: FastEncode::Est16(est),
        }
    };
    if sixteen {
        T16.get_or_init(build16)
    } else {
        T8.get_or_init(build8)
    }
}

/// しきい値の表で、線形光の値をいちばん近い符号化の値にする（表は狭義に増える）。
pub fn encode(l: f32, enc: &[f32]) -> u32 {
    let (mut lo, mut hi) = (0usize, enc.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if enc[mid] <= l {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Tables::encode` が 8・16 ビットとも、全しきい値とその前後 1 ULP・特殊値・一様サンプルで `encode` とビット一致する。
    #[test]
    fn fast_encode_matches_binary_search_everywhere() {
        for sixteen in [false, true] {
            let t = tables(sixteen);
            // 特殊値
            for &l in &[
                f32::NAN,
                f32::NEG_INFINITY,
                -1.0,
                -0.0,
                0.0,
                f32::MIN_POSITIVE,
                1.0,
                1.0f32.next_up(),
                2.0,
                f32::INFINITY,
            ] {
                assert_eq!(t.encode(l), encode(l, &t.enc), "six={sixteen} l={l:?}");
            }
            // 全しきい値とその前後 1 ULP
            for &th in &t.enc {
                for l in [th.next_down(), th, th.next_up()] {
                    assert_eq!(t.encode(l), encode(l, &t.enc), "six={sixteen} th={th:?}");
                }
            }
            // バケット境界近辺の 100 万点
            for i in 0..=1_000_000u32 {
                let s = i as f32 / 1_000_000.0;
                let l = s * s;
                assert_eq!(t.encode(l), encode(l, &t.enc), "six={sixteen} i={i}");
            }
        }
    }
}
