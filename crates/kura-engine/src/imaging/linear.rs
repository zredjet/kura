//! 線形光への行き来（sRGB の伝達関数。docs/editing.md §5.2・§19.1）。リサイズ（`imaging::resample`）と M19 の線形光の操作
//! （露出・ホワイトバランス・ぼかし・ビネット・回転）が同じ部品を使う。値は凍結する（M19 段 1 で resample から値を変えずに
//! 切り出した。変えるなら使う操作の版を上げる）。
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

/// 行き来の表。
pub struct Tables {
    /// `dec[v]`：符号化の値 v の線形光（f32）。長さ M + 1。
    pub dec: Vec<f32>,
    /// `enc[v] = decode((v + 0.5)/M)`。線形光の値 l は、`enc[v] ≤ l` となる v の数に符号化する。長さ M。
    pub enc: Vec<f32>,
}

/// 8 ビット（`sixteen` が偽）か 16 ビットの表（初めて使うときに 1 度だけ作る）。
pub fn tables(sixteen: bool) -> &'static Tables {
    static T8: OnceLock<Tables> = OnceLock::new();
    static T16: OnceLock<Tables> = OnceLock::new();
    let build = |max: u32| Tables {
        dec: (0..=max)
            .map(|v| srgb_to_linear(f64::from(v) / f64::from(max)) as f32)
            .collect(),
        enc: (0..max)
            .map(|v| srgb_to_linear((f64::from(v) + 0.5) / f64::from(max)) as f32)
            .collect(),
    };
    if sixteen {
        T16.get_or_init(|| build(65_535))
    } else {
        T8.get_or_init(|| build(255))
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
