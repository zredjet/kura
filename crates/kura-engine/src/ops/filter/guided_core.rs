//! 厳密整数・有界メモリの 1 チャンネル・ガイドフィルタカーネルと 2 次元スライディング最小値核（M33a）。
//!
//! - `adjust.local_tone` v1（自己ガイド `p = I = Y`、支持半径 `2·r`）と
//!   `adjust.dehaze` v1（暗チャンネル最小値 `r_dcp` ＋ 相互ガイド `guide = Y, p = t_raw/veil_raw`、支持半径 `2·r_gf + r_dcp`）で共有する。
//! - 画素を固定小数 `u32`（`FP_SHIFT = 18`, `FP_ONE = 2^18 = 262,144`：16 ビットの 4 倍精度）へコピー、
//!   有効画素の 2 値重み `w = (a > 0) as u32`（`0` または `1`）で正規化した第 1 パス
//!   （`N = Σw`, `S_I = Σ(w·I)`, `S_p = Σ(w·p)`, `S_II = Σ(w·I²)`, `S_Ip = Σ(w·I·p)`）と
//!   第 2 パス（`N2 = Σw2`, `S_a = Σ(w2·a)`, `S_b = Σ(w2·b)`）の**すべての累積和を厳密な整数加減算**で行う。
//!   水平和を丸めずにそのまま縦リングへ渡すことで 2 次元窓の厳密な整数和を得て、
//!   2 値重みゆえにコーシー・シュワルツの不等式 `N·S_II ≥ S_I²` が整数として常に成立し、
//!   透明画素（`a == 0`）の隠れ RGB が不透明画素へ漏れず、スレッド数・帯分割・タイル分割によるドリフトが 0 ビットになる。
//! - 縦方向はリングバッファの流し処理で画像全体の作業平面を持たず、作業メモリは画像高さに依らない `O(strip_width · r)`。
//! - 暗チャンネル用の 2 次元最小値は、透明画素へ最小値の中立元 `FP_ONE` を供給したうえで、
//!   水平 1 次元単調デック＋縦 2 スタック最小値キューにより画素あたり償却 `O(1)`・厳密一致で流し処理する。

use std::sync::OnceLock;

use crate::determinism::par_blocks;
use crate::error::EngineError;
use crate::imaging::resample::smooth_format;
use crate::monitor::Monitor;
use crate::op::Work;
use crate::ops::filter::blur_core::{
    STRIP_THRESHOLD_R, STRIP_TILE_COLS, Strip, alloc_tile_row, build_strips, try_vec_zeroed,
};
use crate::render::region::Tiles;
use crate::shape::Shape;
use crate::value::{PixelFormat, Raster, TILE};

/// 固定小数のシフト量（`2^18 = 262,144`：16 ビット 65,535 の 4 倍精度）。
/// 最大半径 `r = 64`（窓幅 `w = 129`, `N = 16,641`）で `S_II + H_II ≤ 16,770 · 2^36 < 2^51 ≪ u64::MAX`（13 ビット余裕）。
pub(crate) const FP_SHIFT: u32 = 18;
/// 固定小数の `1.0`（`262,144`）。
pub(crate) const FP_ONE: u32 = 1 << FP_SHIFT;
/// 固定小数の `1.0`（`i64`）。
pub(crate) const FP_ONE_I64: i64 = 1 << FP_SHIFT;
/// 固定小数の `1.0`（`f64`）。
pub(crate) const FP_ONE_F64: f64 = 262_144.0;
/// `1 / 2^18`（2 の冪なので IEEE 754 で正確）。
pub(crate) const INV_FP_ONE_F64: f64 = 1.0 / FP_ONE_F64;

/// ガイドフィルタ半径の上限。
pub(crate) const MAX_GUIDED_R: u32 = 64;
/// 暗チャンネル最小値半径の上限。
pub(crate) const MAX_DCP_R: u32 = 7;

/// 第 2 パスの係数 `a` の固定小数上限（`±16.0`）。
/// `eps ≥ 1e-3` では理論上 `|a| < 8.0` に収まるが、整数和 `H_a, H_b` が `i32` に確実に収まるための形式上の保護。
const MAX_A_FP: i32 = 16 * FP_ONE as i32;

const MAX_WIN_U64: u64 = 2 * (MAX_GUIDED_R as u64) + 1;
const MAX_AREA_U64: u64 = MAX_WIN_U64 * MAX_WIN_U64;
const MAX_B_FP: i64 = (MAX_A_FP as i64) + FP_ONE_I64;

// 最大半径 r = 64 でのすべての厳密整数中間和が無オーバーフローであることをコンパイル時に保証する。
const _: () = {
    let fp_u64 = FP_ONE as u64;
    let fp_sq = fp_u64 * fp_u64;
    // 第 1 パス水平和 H_I, H_p ≤ 129 · 2^18 < u32::MAX
    assert!(MAX_WIN_U64 * fp_u64 <= u32::MAX as u64);
    // 第 1 パス縦リング中間和 S_II + H_II ≤ 16,770 · 2^36 < 2^51 ≪ u64::MAX（13 ビット余裕）
    assert!((MAX_AREA_U64 + MAX_WIN_U64) * fp_sq < (1u64 << 51));
    // 第 2 パス水平和 |H_a| ≤ 129 · 16 · 2^18, |H_b| ≤ 129 · 17 · 2^18 < i32::MAX
    assert!((MAX_WIN_U64 as i64) * (MAX_A_FP as i64) <= i32::MAX as i64);
    assert!((MAX_WIN_U64 as i64) * MAX_B_FP <= i32::MAX as i64);
    // 第 2 パス縦リング中間和 |S_b| + |H_b| ≤ 16,770 · 17 · 2^18 ≪ i64::MAX
    assert!(((MAX_AREA_U64 + MAX_WIN_U64) as i128) * (MAX_B_FP as i128) <= i64::MAX as i128);
    // 第 1 パス分散・共分散分子 * FP_ONE ≤ N^2 · FP_ONE^3 ≪ i128::MAX
    let n_sq = (MAX_AREA_U64 as u128) * (MAX_AREA_U64 as u128);
    let fp_cu = (FP_ONE as u128) * (FP_ONE as u128) * (FP_ONE as u128);
    assert!(n_sq * fp_cu < (i128::MAX as u128) / 4);
};

/// 符号化値（8 / 16 ビット）→ 固定小数 `u32`（`0..=FP_ONE`）の変換表。
pub(crate) fn encoded_fp(sixteen: bool) -> &'static [u32] {
    static E8: OnceLock<Vec<u32>> = OnceLock::new();
    static E16: OnceLock<Vec<u32>> = OnceLock::new();
    let build = |max: u64| {
        (0..=max)
            .map(|c| (((c << FP_SHIFT) + max / 2) / max) as u32)
            .collect()
    };
    if sixteen {
        E16.get_or_init(|| build(65_535))
    } else {
        E8.get_or_init(|| build(255))
    }
}

/// 固定小数 RGB（`0..=FP_ONE`）の厳密整数 Rec. 709 輝度 `Y`（`0..=FP_ONE`）。
/// `r == g == b == v` のとき厳密に `v` を返す（グレーと RGB 拡張が完全一致）。
#[inline]
pub(crate) fn luma_fp(r_fp: u32, g_fp: u32, b_fp: u32) -> u32 {
    ((2126 * u64::from(r_fp) + 7152 * u64::from(g_fp) + 722 * u64::from(b_fp) + 5000) / 10_000)
        as u32
}

/// 対称四捨五入（0 から遠い側へ半整数を丸める）による `i128` 整数除算（`den > 0`）。
#[inline]
fn round_div_i128(num: i128, den: i128) -> i128 {
    debug_assert!(den > 0);
    let half = den / 2;
    if num >= 0 {
        (num + half) / den
    } else {
        -((-num + half) / den)
    }
}

/// 第 2 パスの 2 次元和 `(sa, sb)`・有効窓数 `n2` とガイド画素 `guide_fp` から、出力 `q ∈ 0..=FP_ONE` を厳密整数で評価する。
/// `n2 == 0`（完全透明領域の保護）時は `guide_fp` をそのまま返す。
#[inline]
pub(crate) fn eval_guided(sa: i64, sb: i64, guide_fp: u32, n2: u64) -> u32 {
    if n2 == 0 {
        return guide_fp;
    }
    let num = i128::from(sa) * i128::from(guide_fp) + i128::from(sb) * i128::from(FP_ONE_I64);
    let den = i128::from(n2) * i128::from(FP_ONE_I64);
    round_div_i128(num, den).clamp(0, i128::from(FP_ONE)) as u32
}

/// `eps` を `FP_ONE²` 尺度の整数 `eps_fp2` へ変換する（最小 1）。
#[inline]
fn eps_to_fp2(eps: f64) -> u128 {
    debug_assert!(eps.is_finite() && eps > 0.0);
    let scaled = eps * FP_ONE_F64 * FP_ONE_F64;
    ((scaled + 0.5).floor() as u128).max(1)
}

/// 1 次元水平スライディング和（`u32` → `u32`、丸めなし、`src.len() == dst.len() + win - 1`）。
#[inline]
fn box_sum_1d_u32(src: &[u32], dst: &mut [u32], win: usize) {
    debug_assert!(win >= 1 && src.len() == dst.len() + win - 1);
    let mut sum = 0u64;
    for &v in &src[..win] {
        sum += u64::from(v);
    }
    dst[0] = sum as u32;
    for j in 1..dst.len() {
        sum = sum + u64::from(src[j + win - 1]) - u64::from(src[j - 1]);
        dst[j] = sum as u32;
    }
}

/// 1 次元水平スライディング二乗和（`u32` の 2 乗 → `u64`、丸めなし）。
#[inline]
fn box_sum_1d_sq_u64(src: &[u32], dst: &mut [u64], win: usize) {
    debug_assert!(win >= 1 && src.len() == dst.len() + win - 1);
    let mut sum = 0u64;
    for &v in &src[..win] {
        let u = u64::from(v);
        sum += u * u;
    }
    dst[0] = sum;
    for j in 1..dst.len() {
        let enter = u64::from(src[j + win - 1]);
        let leave = u64::from(src[j - 1]);
        sum = sum + enter * enter - leave * leave;
        dst[j] = sum;
    }
}

/// 1 次元水平スライディング積和（`a[i] * b[i]` → `u64`、丸めなし）。
#[inline]
fn box_sum_1d_prod_u64(a: &[u32], b: &[u32], dst: &mut [u64], win: usize) {
    debug_assert!(win >= 1 && a.len() == b.len() && a.len() == dst.len() + win - 1);
    let mut sum = 0u64;
    for i in 0..win {
        sum += u64::from(a[i]) * u64::from(b[i]);
    }
    dst[0] = sum;
    for j in 1..dst.len() {
        let enter = u64::from(a[j + win - 1]) * u64::from(b[j + win - 1]);
        let leave = u64::from(a[j - 1]) * u64::from(b[j - 1]);
        sum = sum + enter - leave;
        dst[j] = sum;
    }
}

/// 1 次元水平スライディング和（符号付き `i32` → `i32`、丸めなし）。
#[inline]
fn box_sum_1d_i32(src: &[i32], dst: &mut [i32], win: usize) {
    debug_assert!(win >= 1 && src.len() == dst.len() + win - 1);
    let mut sum = 0i64;
    for &v in &src[..win] {
        sum += i64::from(v);
    }
    dst[0] = sum as i32;
    for j in 1..dst.len() {
        sum = sum + i64::from(src[j + win - 1]) - i64::from(src[j - 1]);
        dst[j] = sum as i32;
    }
}

/// 縦方向スライディング厳密整数和リング（`u32` 行 → `u64` 和）。
struct SumRingU32 {
    win: usize,
    stride: usize,
    ring: Vec<u32>,
    sums: Vec<u64>,
    head: usize,
    filled: usize,
}

impl SumRingU32 {
    fn new(win: usize, stride: usize) -> Result<Self, EngineError> {
        let ring_len = win
            .checked_mul(stride)
            .ok_or_else(|| EngineError::Internal("ガイドリングの大きさが溢れました".into()))?;
        Ok(Self {
            win,
            stride,
            ring: try_vec_zeroed::<u32>(ring_len)?,
            sums: try_vec_zeroed::<u64>(stride)?,
            head: 0,
            filled: 0,
        })
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> u64 {
        (self.ring.capacity() * size_of::<u32>() + self.sums.capacity() * size_of::<u64>()) as u64
    }

    #[inline]
    fn push(&mut self, row: &[u32]) -> Option<&[u64]> {
        let stride = self.stride;
        if self.filled < self.win {
            let start = self.filled * stride;
            self.ring[start..start + stride].copy_from_slice(row);
            for (s, &v) in self.sums.iter_mut().zip(row.iter()) {
                *s += u64::from(v);
            }
            self.filled += 1;
            if self.filled == self.win {
                self.head = 0;
                return Some(self.sums.as_slice());
            }
            return None;
        }
        let start = self.head * stride;
        let slot = &mut self.ring[start..start + stride];
        for ((s, slot_v), &new_v) in self.sums.iter_mut().zip(slot.iter_mut()).zip(row.iter()) {
            let old_v = *slot_v;
            *slot_v = new_v;
            *s = *s + u64::from(new_v) - u64::from(old_v);
        }
        self.head += 1;
        if self.head == self.win {
            self.head = 0;
        }
        Some(self.sums.as_slice())
    }
}

/// 縦方向スライディング厳密整数和リング（`u64` 行 → `u64` 和）。
struct SumRingU64 {
    win: usize,
    stride: usize,
    ring: Vec<u64>,
    sums: Vec<u64>,
    head: usize,
    filled: usize,
}

impl SumRingU64 {
    fn new(win: usize, stride: usize) -> Result<Self, EngineError> {
        let ring_len = win
            .checked_mul(stride)
            .ok_or_else(|| EngineError::Internal("ガイドリングの大きさが溢れました".into()))?;
        Ok(Self {
            win,
            stride,
            ring: try_vec_zeroed::<u64>(ring_len)?,
            sums: try_vec_zeroed::<u64>(stride)?,
            head: 0,
            filled: 0,
        })
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> u64 {
        (self.ring.capacity() * size_of::<u64>() + self.sums.capacity() * size_of::<u64>()) as u64
    }

    #[inline]
    fn push(&mut self, row: &[u64]) -> Option<&[u64]> {
        let stride = self.stride;
        if self.filled < self.win {
            let start = self.filled * stride;
            self.ring[start..start + stride].copy_from_slice(row);
            for (s, &v) in self.sums.iter_mut().zip(row.iter()) {
                *s += v;
            }
            self.filled += 1;
            if self.filled == self.win {
                self.head = 0;
                return Some(self.sums.as_slice());
            }
            return None;
        }
        let start = self.head * stride;
        let slot = &mut self.ring[start..start + stride];
        for ((s, slot_v), &new_v) in self.sums.iter_mut().zip(slot.iter_mut()).zip(row.iter()) {
            let old_v = *slot_v;
            *slot_v = new_v;
            *s = *s + new_v - old_v;
        }
        self.head += 1;
        if self.head == self.win {
            self.head = 0;
        }
        Some(self.sums.as_slice())
    }
}

/// 縦方向スライディング厳密整数和リング（符号付き `i32` 行 → `i64` 和）。
struct SumRingI32 {
    win: usize,
    stride: usize,
    ring: Vec<i32>,
    sums: Vec<i64>,
    head: usize,
    filled: usize,
}

impl SumRingI32 {
    fn new(win: usize, stride: usize) -> Result<Self, EngineError> {
        let ring_len = win
            .checked_mul(stride)
            .ok_or_else(|| EngineError::Internal("ガイドリングの大きさが溢れました".into()))?;
        Ok(Self {
            win,
            stride,
            ring: try_vec_zeroed::<i32>(ring_len)?,
            sums: try_vec_zeroed::<i64>(stride)?,
            head: 0,
            filled: 0,
        })
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> u64 {
        (self.ring.capacity() * size_of::<i32>() + self.sums.capacity() * size_of::<i64>()) as u64
    }

    #[inline]
    fn push(&mut self, row: &[i32]) -> Option<&[i64]> {
        let stride = self.stride;
        if self.filled < self.win {
            let start = self.filled * stride;
            self.ring[start..start + stride].copy_from_slice(row);
            for (s, &v) in self.sums.iter_mut().zip(row.iter()) {
                *s += i64::from(v);
            }
            self.filled += 1;
            if self.filled == self.win {
                self.head = 0;
                return Some(self.sums.as_slice());
            }
            return None;
        }
        let start = self.head * stride;
        let slot = &mut self.ring[start..start + stride];
        for ((s, slot_v), &new_v) in self.sums.iter_mut().zip(slot.iter_mut()).zip(row.iter()) {
            let old_v = *slot_v;
            *slot_v = new_v;
            *s = *s + i64::from(new_v) - i64::from(old_v);
        }
        self.head += 1;
        if self.head == self.win {
            self.head = 0;
        }
        Some(self.sums.as_slice())
    }
}

/// 1 次元スライディング最小値（単調デック、画素あたり厳密償却 `O(1)`、`src.len() == out.len() + win - 1`）。
pub(crate) fn min_pass_1d(src: &[u32], out: &mut [u32], win: usize, deque: &mut Vec<(usize, u32)>) {
    debug_assert!(win >= 1 && src.len() == out.len() + win - 1);
    deque.clear();
    let mut head = 0usize;
    for (i, &v) in src.iter().enumerate() {
        while deque.len() > head && deque[deque.len() - 1].1 >= v {
            deque.pop();
        }
        deque.push((i, v));
        if i + 1 >= win {
            let start = i + 1 - win;
            if deque[head].0 < start {
                head += 1;
            }
            out[start] = deque[head].1;
        }
    }
}

/// 縦方向スライディング最小値（2 スタック最小値キュー、画素あたり厳密償却 `O(1)`）。
pub(crate) struct VertMinQueue {
    win: usize,
    stride: usize,
    back_buf: Vec<u32>,
    front_buf: Vec<u32>,
    back_min: Vec<u32>,
    back_len: usize,
    front_len: usize,
}

impl VertMinQueue {
    pub(crate) fn new(win: usize, stride: usize) -> Result<Self, EngineError> {
        let cap = win
            .checked_mul(stride)
            .ok_or_else(|| EngineError::Internal("最小値キューの大きさが溢れました".into()))?;
        Ok(Self {
            win,
            stride,
            back_buf: try_vec_zeroed::<u32>(cap)?,
            front_buf: try_vec_zeroed::<u32>(cap)?,
            back_min: try_vec_zeroed::<u32>(stride)?,
            back_len: 0,
            front_len: 0,
        })
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> u64 {
        ((self.back_buf.capacity() + self.front_buf.capacity() + self.back_min.capacity())
            * size_of::<u32>()) as u64
    }

    /// 1 行を投入し、窓が満ちたら `out` に最小値行を書いて `true` を返す。
    #[inline]
    pub(crate) fn push(&mut self, row: &[u32], out: &mut [u32]) -> bool {
        let stride = self.stride;
        if self.win <= 1 {
            out.copy_from_slice(row);
            return true;
        }
        let dst_off = self.back_len * stride;
        self.back_buf[dst_off..dst_off + stride].copy_from_slice(row);
        if self.back_len == 0 {
            self.back_min.copy_from_slice(row);
        } else {
            for (m, &v) in self.back_min.iter_mut().zip(row.iter()) {
                if v < *m {
                    *m = v;
                }
            }
        }
        self.back_len += 1;

        if self.front_len + self.back_len < self.win {
            return false;
        }

        if self.front_len == 0 {
            let n = self.back_len;
            let last_src = (n - 1) * stride;
            self.front_buf[..stride].copy_from_slice(&self.back_buf[last_src..last_src + stride]);
            for j in 1..n {
                let b_off = (n - 1 - j) * stride;
                let prev_off = (j - 1) * stride;
                let cur_off = j * stride;
                for x in 0..stride {
                    let bv = self.back_buf[b_off + x];
                    let pv = self.front_buf[prev_off + x];
                    self.front_buf[cur_off + x] = bv.min(pv);
                }
            }
            self.front_len = n;
            self.back_len = 0;
        }

        let top_off = (self.front_len - 1) * stride;
        let front_top = &self.front_buf[top_off..top_off + stride];
        if self.back_len == 0 {
            out.copy_from_slice(front_top);
        } else {
            for ((o, &f), &b) in out
                .iter_mut()
                .zip(front_top.iter())
                .zip(self.back_min.iter())
            {
                *o = f.min(b);
            }
        }
        self.front_len -= 1;
        true
    }
}

/// 自己ガイドフィルタ 1 ストリップ分の実作業バッファ群。
struct SelfGuidedScratch {
    in_i: Vec<u32>,
    in_w1: Vec<u32>,
    h_i: Vec<u32>,
    h_w1: Vec<u32>,
    h_ii: Vec<u64>,
    ring_i: SumRingU32,
    ring_w1: SumRingU32,
    ring_ii: SumRingU64,
    a_row: Vec<i32>,
    b_row: Vec<i32>,
    w2_row: Vec<u32>,
    h_a: Vec<i32>,
    h_b: Vec<i32>,
    h_w2: Vec<u32>,
    ring_a: SumRingI32,
    ring_b: SumRingI32,
    ring_w2: SumRingU32,
}

impl SelfGuidedScratch {
    fn new(bw: usize, r: u32) -> Result<Self, EngineError> {
        let win = (2 * r + 1) as usize;
        let in_w = bw + 4 * r as usize;
        let mid_w = bw + 2 * r as usize;
        Ok(Self {
            in_i: try_vec_zeroed::<u32>(in_w)?,
            in_w1: try_vec_zeroed::<u32>(in_w)?,
            h_i: try_vec_zeroed::<u32>(mid_w)?,
            h_w1: try_vec_zeroed::<u32>(mid_w)?,
            h_ii: try_vec_zeroed::<u64>(mid_w)?,
            ring_i: SumRingU32::new(win, mid_w)?,
            ring_w1: SumRingU32::new(win, mid_w)?,
            ring_ii: SumRingU64::new(win, mid_w)?,
            a_row: try_vec_zeroed::<i32>(mid_w)?,
            b_row: try_vec_zeroed::<i32>(mid_w)?,
            w2_row: try_vec_zeroed::<u32>(mid_w)?,
            h_a: try_vec_zeroed::<i32>(bw)?,
            h_b: try_vec_zeroed::<i32>(bw)?,
            h_w2: try_vec_zeroed::<u32>(bw)?,
            ring_a: SumRingI32::new(win, bw)?,
            ring_b: SumRingI32::new(win, bw)?,
            ring_w2: SumRingU32::new(win, bw)?,
        })
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> u64 {
        let vec_bytes = (self.in_i.capacity() + self.in_w1.capacity()) * size_of::<u32>()
            + (self.h_i.capacity() + self.h_w1.capacity()) * size_of::<u32>()
            + self.h_ii.capacity() * size_of::<u64>()
            + (self.a_row.capacity() + self.b_row.capacity()) * size_of::<i32>()
            + self.w2_row.capacity() * size_of::<u32>()
            + (self.h_a.capacity() + self.h_b.capacity()) * size_of::<i32>()
            + self.h_w2.capacity() * size_of::<u32>();
        vec_bytes as u64
            + self.ring_i.allocated_bytes()
            + self.ring_w1.allocated_bytes()
            + self.ring_ii.allocated_bytes()
            + self.ring_a.allocated_bytes()
            + self.ring_b.allocated_bytes()
            + self.ring_w2.allocated_bytes()
    }
}

/// 暗チャンネル＋相互ガイドフィルタ 1 ストリップ分の実作業バッファ群。
struct DcpGuidedScratch {
    raw_norm: Vec<u32>,
    deque: Vec<(usize, u32)>,
    h_min: Vec<u32>,
    cur_guide: Vec<u32>,
    cur_w1: Vec<u32>,
    dark_row: Vec<u32>,
    p_row: Vec<u32>,
    guide_delay: Vec<u32>,
    w1_delay: Vec<u32>,
    vert_min: VertMinQueue,
    h_i: Vec<u32>,
    h_p: Vec<u32>,
    h_w1: Vec<u32>,
    h_ii: Vec<u64>,
    h_ip: Vec<u64>,
    ring_i: SumRingU32,
    ring_p: SumRingU32,
    ring_w1: SumRingU32,
    ring_ii: SumRingU64,
    ring_ip: SumRingU64,
    a_row: Vec<i32>,
    b_row: Vec<i32>,
    w2_row: Vec<u32>,
    h_a: Vec<i32>,
    h_b: Vec<i32>,
    h_w2: Vec<u32>,
    ring_a: SumRingI32,
    ring_b: SumRingI32,
    ring_w2: SumRingU32,
}

impl DcpGuidedScratch {
    fn new(bw: usize, r_gf: u32, r_dcp: u32) -> Result<Self, EngineError> {
        let win = (2 * r_gf + 1) as usize;
        let w_dcp = (2 * r_dcp + 1) as usize;
        let in_w = bw + 4 * r_gf as usize;
        let mid_w = bw + 2 * r_gf as usize;
        let raw_w = in_w + 2 * r_dcp as usize;
        let delay_len = r_dcp as usize + 1;
        let delay_elems = delay_len
            .checked_mul(in_w)
            .ok_or_else(|| EngineError::Internal("ガイド遅延リングの大きさが溢れました".into()))?;
        let mut deque: Vec<(usize, u32)> = Vec::new();
        deque
            .try_reserve_exact(raw_w)
            .map_err(|_| EngineError::Limit("最小値デックの領域を確保できません".into()))?;
        Ok(Self {
            raw_norm: try_vec_zeroed::<u32>(raw_w)?,
            deque,
            h_min: try_vec_zeroed::<u32>(in_w)?,
            cur_guide: try_vec_zeroed::<u32>(in_w)?,
            cur_w1: try_vec_zeroed::<u32>(in_w)?,
            dark_row: try_vec_zeroed::<u32>(in_w)?,
            p_row: try_vec_zeroed::<u32>(in_w)?,
            guide_delay: try_vec_zeroed::<u32>(delay_elems)?,
            w1_delay: try_vec_zeroed::<u32>(delay_elems)?,
            vert_min: VertMinQueue::new(w_dcp, in_w)?,
            h_i: try_vec_zeroed::<u32>(mid_w)?,
            h_p: try_vec_zeroed::<u32>(mid_w)?,
            h_w1: try_vec_zeroed::<u32>(mid_w)?,
            h_ii: try_vec_zeroed::<u64>(mid_w)?,
            h_ip: try_vec_zeroed::<u64>(mid_w)?,
            ring_i: SumRingU32::new(win, mid_w)?,
            ring_p: SumRingU32::new(win, mid_w)?,
            ring_w1: SumRingU32::new(win, mid_w)?,
            ring_ii: SumRingU64::new(win, mid_w)?,
            ring_ip: SumRingU64::new(win, mid_w)?,
            a_row: try_vec_zeroed::<i32>(mid_w)?,
            b_row: try_vec_zeroed::<i32>(mid_w)?,
            w2_row: try_vec_zeroed::<u32>(mid_w)?,
            h_a: try_vec_zeroed::<i32>(bw)?,
            h_b: try_vec_zeroed::<i32>(bw)?,
            h_w2: try_vec_zeroed::<u32>(bw)?,
            ring_a: SumRingI32::new(win, bw)?,
            ring_b: SumRingI32::new(win, bw)?,
            ring_w2: SumRingU32::new(win, bw)?,
        })
    }

    #[cfg(test)]
    fn allocated_bytes(&self) -> u64 {
        let vec_bytes = self.raw_norm.capacity() * size_of::<u32>()
            + self.deque.capacity() * size_of::<(usize, u32)>()
            + (self.h_min.capacity()
                + self.cur_guide.capacity()
                + self.cur_w1.capacity()
                + self.dark_row.capacity()
                + self.p_row.capacity()
                + self.guide_delay.capacity()
                + self.w1_delay.capacity())
                * size_of::<u32>()
            + (self.h_i.capacity() + self.h_p.capacity() + self.h_w1.capacity()) * size_of::<u32>()
            + (self.h_ii.capacity() + self.h_ip.capacity()) * size_of::<u64>()
            + (self.a_row.capacity() + self.b_row.capacity()) * size_of::<i32>()
            + self.w2_row.capacity() * size_of::<u32>()
            + (self.h_a.capacity() + self.h_b.capacity()) * size_of::<i32>()
            + self.h_w2.capacity() * size_of::<u32>();
        vec_bytes as u64
            + self.vert_min.allocated_bytes()
            + self.ring_i.allocated_bytes()
            + self.ring_p.allocated_bytes()
            + self.ring_w1.allocated_bytes()
            + self.ring_ii.allocated_bytes()
            + self.ring_ip.allocated_bytes()
            + self.ring_a.allocated_bytes()
            + self.ring_b.allocated_bytes()
            + self.ring_w2.allocated_bytes()
    }
}

/// 自己ガイドフィルタ 1 ストリップ（幅 `bw`・半径 `r`）の厳密バイト数。
fn self_guided_strip_bytes(bw: u64, r: u64) -> u64 {
    let win = 2 * r + 1;
    let in_w = bw.saturating_add(4 * r);
    let mid_w = bw.saturating_add(2 * r);

    // 入力行（in_i, in_w1）・第 1 パス水平和（h_i, h_w1: u32, h_ii: u64）
    let h_bytes = in_w
        .saturating_mul(4 * 2)
        .saturating_add(mid_w.saturating_mul(4 * 2 + 8));
    // 第 1 パス縦リング（ring_i, ring_w1: u32+u64和、ring_ii: u64+u64和）
    let pass1_bytes = win
        .saturating_mul(mid_w)
        .saturating_mul(4 * 2 + 8)
        .saturating_add(mid_w.saturating_mul(8 * 3));
    // a/b/w2 行・水平和行（各 4B × 3）
    let ab_bytes = mid_w
        .saturating_mul(4 * 3)
        .saturating_add(bw.saturating_mul(4 * 3));
    // 第 2 パス縦リング（ring_a, ring_b: i32+i64和、ring_w2: u32+u64和）
    let pass2_bytes = 3u64.saturating_mul(
        win.saturating_mul(bw)
            .saturating_mul(4)
            .saturating_add(bw.saturating_mul(8)),
    );
    h_bytes
        .saturating_add(pass1_bytes)
        .saturating_add(ab_bytes)
        .saturating_add(pass2_bytes)
}

/// 暗チャンネル＋相互ガイドフィルタ 1 ストリップ（幅 `bw`・半径 `r_gf`, `r_dcp`）の厳密バイト数。
fn dcp_guided_strip_bytes(bw: u64, r: u64, rd: u64) -> u64 {
    let win = 2 * r + 1;
    let w_dcp = 2 * rd + 1;
    let in_w = bw.saturating_add(4 * r);
    let mid_w = bw.saturating_add(2 * r);
    let raw_w = in_w.saturating_add(2 * rd);
    let deque_elem = size_of::<(usize, u32)>() as u64;

    // DCP（raw_norm, deque, h_min/cur_guide/cur_w1/dark_row/p_row, guide_delay/w1_delay, vert_min）
    let dcp_bytes = raw_w
        .saturating_mul(4 + deque_elem)
        .saturating_add(in_w.saturating_mul(4 * 5))
        .saturating_add((rd + 1).saturating_mul(in_w).saturating_mul(4 * 2))
        .saturating_add((2 * w_dcp + 1).saturating_mul(in_w).saturating_mul(4));
    // 第 1 パス水平和・縦リング（I, p, w1: u32, II, Ip: u64）
    let pass1_bytes = mid_w
        .saturating_mul(4 * 3 + 8 * 2)
        .saturating_add(win.saturating_mul(mid_w).saturating_mul(4 * 3 + 8 * 2))
        .saturating_add(mid_w.saturating_mul(8 * 5));
    // 第 2 パス（a, b, w2）
    let pass2_bytes = mid_w
        .saturating_mul(4 * 3)
        .saturating_add(bw.saturating_mul(4 * 3))
        .saturating_add(
            3u64.saturating_mul(
                win.saturating_mul(bw)
                    .saturating_mul(4)
                    .saturating_add(bw.saturating_mul(8)),
            ),
        );
    dcp_bytes
        .saturating_add(pass1_bytes)
        .saturating_add(pass2_bytes)
}

/// 自己ガイドフィルタの作業領域の見積もり（`Op::work_bytes` 用）。
pub(crate) fn self_guided_work_bytes(r: u32, inputs: &[Shape], out: &Shape) -> Work {
    let Some(w_max) = image_max_width(inputs, out) else {
        return Work::ZERO;
    };
    let r = u64::from(r.clamp(1, MAX_GUIDED_R));
    let support = 2 * r;
    let bw_cap = if support > u64::from(STRIP_THRESHOLD_R) {
        u64::from(TILE * STRIP_TILE_COLS)
    } else {
        u64::from(TILE)
    };
    let bw = w_max.min(bw_cap);
    Work {
        shared: 0,
        per_task: self_guided_strip_bytes(bw, r),
    }
}

/// 暗チャンネル＋相互ガイドフィルタの作業領域の見積もり（`Op::work_bytes` 用）。
pub(crate) fn dcp_guided_work_bytes(r_gf: u32, r_dcp: u32, inputs: &[Shape], out: &Shape) -> Work {
    let Some(w_max) = image_max_width(inputs, out) else {
        return Work::ZERO;
    };
    let r = u64::from(r_gf.clamp(1, MAX_GUIDED_R));
    let rd = u64::from(r_dcp.clamp(1, MAX_DCP_R));
    let support = 2 * r + rd;
    let bw_cap = if support > u64::from(STRIP_THRESHOLD_R) {
        u64::from(TILE * STRIP_TILE_COLS)
    } else {
        u64::from(TILE)
    };
    let bw = w_max.min(bw_cap);
    Work {
        shared: 0,
        per_task: dcp_guided_strip_bytes(bw, r, rd),
    }
}

fn image_max_width(inputs: &[Shape], out: &Shape) -> Option<u64> {
    let input = inputs.first().and_then(|s| s.frame_image().or(Some(*s)))?;
    let out = out.frame_image().or(Some(*out))?;
    let (Shape::Image { w, .. }, Shape::Image { .. }) = (input, out) else {
        return None;
    };
    let w_max = w.max();
    (w_max > 0).then_some(w_max)
}

/// 範囲描画のタイル格子と前の値の整合を確認する（`blur_core::apply_blur` と同じ契約）。
fn validate_pick<'a>(
    src: &Raster,
    out_fmt: PixelFormat,
    pick: Option<(&'a Tiles, Option<&'a Raster>)>,
) -> Result<(Option<&'a Tiles>, Option<&'a Raster>), EngineError> {
    let (w, h) = (src.width(), src.height());
    match pick {
        None => Ok((None, None)),
        Some((t, b)) => {
            if t.size() != TILE || t.width() != w || t.height() != h {
                return Err(EngineError::Internal(format!(
                    "範囲の描画のタイルの格子が値と合いません（{}×{}、1 辺 {}）",
                    t.width(),
                    t.height(),
                    t.size()
                )));
            }
            if let Some(b) = b
                && (b.width() != w
                    || b.height() != h
                    || b.format() != out_fmt
                    || b.palette().is_some())
            {
                return Err(EngineError::Internal(
                    "範囲の描画の前の値の大きさ・形式・パレットが違います".into(),
                ));
            }
            Ok((Some(t), b))
        }
    }
}

/// 1 行分の輝度 `w·Y_fp` と 2 値重み `w = (a > 0) as u32`（`[bx - support, bx + bw + support)`、端は延長）を読み出す。
#[allow(clippy::too_many_arguments)]
fn load_luma_row(
    src: &Raster,
    y: u32,
    bx: u32,
    bw: u32,
    support: u32,
    dst_i: &mut [u32],
    dst_w: &mut [u32],
) -> Result<(), EngineError> {
    let img_w = src.width();
    let fmt = src.format();
    let six = crate::imaging::pixels::is_16(fmt);
    let bpp = fmt.bytes_per_pixel();
    let pal = src.palette().map(|p| p.colors.as_slice());
    let lut = encoded_fp(six);

    let win_w = bw as usize + 2 * support as usize;
    let start_i = i64::from(bx) - i64::from(support);
    let end_i = i64::from(bx) + i64::from(bw) + i64::from(support);
    let left_pad = (-start_i).max(0) as usize;
    let x0 = start_i.clamp(0, i64::from(img_w) - 1) as u32;
    let x1 = end_i.clamp(1, i64::from(img_w)) as u32;
    let real_n = (x1 - x0) as usize;

    let ty = y / TILE;
    let mut x = x0;
    let mut dst_px = left_pad;
    while x < x1 {
        let tx = x / TILE;
        let tr = src.tile_rect(tx, ty);
        let seg_end = (tr.right() as u32).min(x1);
        let tile = src.tile(tx, ty);
        let stride_bytes = tr.w as usize * bpp;
        let row_off = (y - tr.y as u32) as usize * stride_bytes;
        let seg_start_b = row_off + (x - tr.x as u32) as usize * bpp;
        let seg_px = (seg_end - x) as usize;
        let raw = &tile[seg_start_b..seg_start_b + seg_px * bpp];
        let out_i = &mut dst_i[dst_px..dst_px + seg_px];
        let out_w = &mut dst_w[dst_px..dst_px + seg_px];
        decode_luma_segment(fmt, pal, lut, raw, out_i, out_w)?;
        x = seg_end;
        dst_px += seg_px;
    }

    if left_pad > 0 {
        let first_i = dst_i[left_pad];
        let first_w = dst_w[left_pad];
        dst_i[..left_pad].fill(first_i);
        dst_w[..left_pad].fill(first_w);
    }
    let right_start = left_pad + real_n;
    if right_start < win_w {
        let last_i = dst_i[right_start - 1];
        let last_w = dst_w[right_start - 1];
        dst_i[right_start..win_w].fill(last_i);
        dst_w[right_start..win_w].fill(last_w);
    }
    Ok(())
}

/// 連続した生バイト列から輝度 `w·Y_fp`（`0..=FP_ONE`）と有効重み `w ∈ {0, 1}` を取り出す。
/// `a == 0` の完全透明画素は `(0, 0)` とし、隠れた RGB を統計へ一切入れない。
fn decode_luma_segment(
    fmt: PixelFormat,
    pal: Option<&[[u8; 4]]>,
    lut: &[u32],
    raw: &[u8],
    out_i: &mut [u32],
    out_w: &mut [u32],
) -> Result<(), EngineError> {
    match fmt {
        PixelFormat::Gray8 => {
            for ((&p, oi), ow) in raw.iter().zip(out_i.iter_mut()).zip(out_w.iter_mut()) {
                *oi = lut[usize::from(p)];
                *ow = 1;
            }
        }
        PixelFormat::GrayA8 => {
            for ((p, oi), ow) in raw
                .as_chunks::<2>()
                .0
                .iter()
                .zip(out_i.iter_mut())
                .zip(out_w.iter_mut())
            {
                if p[1] == 0 {
                    *oi = 0;
                    *ow = 0;
                } else {
                    *oi = lut[usize::from(p[0])];
                    *ow = 1;
                }
            }
        }
        PixelFormat::Rgb8 => {
            for ((p, oi), ow) in raw
                .as_chunks::<3>()
                .0
                .iter()
                .zip(out_i.iter_mut())
                .zip(out_w.iter_mut())
            {
                *oi = luma_fp(
                    lut[usize::from(p[0])],
                    lut[usize::from(p[1])],
                    lut[usize::from(p[2])],
                );
                *ow = 1;
            }
        }
        PixelFormat::Rgba8 => {
            for ((p, oi), ow) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(out_i.iter_mut())
                .zip(out_w.iter_mut())
            {
                if p[3] == 0 {
                    *oi = 0;
                    *ow = 0;
                } else {
                    *oi = luma_fp(
                        lut[usize::from(p[0])],
                        lut[usize::from(p[1])],
                        lut[usize::from(p[2])],
                    );
                    *ow = 1;
                }
            }
        }
        PixelFormat::Gray16 => {
            for ((p, oi), ow) in raw
                .as_chunks::<2>()
                .0
                .iter()
                .zip(out_i.iter_mut())
                .zip(out_w.iter_mut())
            {
                *oi = lut[usize::from(u16::from_le_bytes([p[0], p[1]]))];
                *ow = 1;
            }
        }
        PixelFormat::GrayA16 => {
            for ((p, oi), ow) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(out_i.iter_mut())
                .zip(out_w.iter_mut())
            {
                if u16::from_le_bytes([p[2], p[3]]) == 0 {
                    *oi = 0;
                    *ow = 0;
                } else {
                    *oi = lut[usize::from(u16::from_le_bytes([p[0], p[1]]))];
                    *ow = 1;
                }
            }
        }
        PixelFormat::Rgb16 => {
            for ((p, oi), ow) in raw
                .as_chunks::<6>()
                .0
                .iter()
                .zip(out_i.iter_mut())
                .zip(out_w.iter_mut())
            {
                *oi = luma_fp(
                    lut[usize::from(u16::from_le_bytes([p[0], p[1]]))],
                    lut[usize::from(u16::from_le_bytes([p[2], p[3]]))],
                    lut[usize::from(u16::from_le_bytes([p[4], p[5]]))],
                );
                *ow = 1;
            }
        }
        PixelFormat::Rgba16 => {
            for ((p, oi), ow) in raw
                .as_chunks::<8>()
                .0
                .iter()
                .zip(out_i.iter_mut())
                .zip(out_w.iter_mut())
            {
                if u16::from_le_bytes([p[6], p[7]]) == 0 {
                    *oi = 0;
                    *ow = 0;
                } else {
                    *oi = luma_fp(
                        lut[usize::from(u16::from_le_bytes([p[0], p[1]]))],
                        lut[usize::from(u16::from_le_bytes([p[2], p[3]]))],
                        lut[usize::from(u16::from_le_bytes([p[4], p[5]]))],
                    );
                    *ow = 1;
                }
            }
        }
        PixelFormat::Indexed8 => {
            let colors = pal.ok_or_else(|| EngineError::Internal("パレットがありません".into()))?;
            for ((&idx, oi), ow) in raw.iter().zip(out_i.iter_mut()).zip(out_w.iter_mut()) {
                let c = colors.get(usize::from(idx)).ok_or_else(|| {
                    EngineError::Internal("パレットにない番号の画素があります".into())
                })?;
                if c[3] == 0 {
                    *oi = 0;
                    *ow = 0;
                } else {
                    *oi = luma_fp(
                        lut[usize::from(c[0])],
                        lut[usize::from(c[1])],
                        lut[usize::from(c[2])],
                    );
                    *ow = 1;
                }
            }
        }
    }
    Ok(())
}

/// 1 行分の DCP 正規化最小値 `min_c(I_c / A_c)`（長さ `raw_w = bw + 4*r_gf + 2*r_dcp`、`a == 0` は中立元 `FP_ONE`）と
/// 中央区間の輝度 `w·Y_fp`・重み `w ∈ {0, 1}`（長さ `in_w = bw + 4*r_gf`）を同時に読み出す。
#[allow(clippy::too_many_arguments)]
fn load_dcp_and_luma_row(
    src: &Raster,
    y: u32,
    bx: u32,
    bw: u32,
    r_gf: u32,
    r_dcp: u32,
    inv_a: [f64; 3],
    inv_a_gray: f64,
    norm_lut8: &[[u32; 256]; 3],
    norm_gray_lut8: &[u32; 256],
    dst_norm: &mut [u32],
    dst_guide: &mut [u32],
    dst_w: &mut [u32],
) -> Result<(), EngineError> {
    let img_w = src.width();
    let fmt = src.format();
    let six = crate::imaging::pixels::is_16(fmt);
    let bpp = fmt.bytes_per_pixel();
    let pal = src.palette().map(|p| p.colors.as_slice());
    let lut = encoded_fp(six);

    let support = 2 * r_gf + r_dcp;
    let raw_w = bw as usize + 2 * support as usize;
    let rd = r_dcp as usize;
    let in_w = dst_guide.len();

    let start_i = i64::from(bx) - i64::from(support);
    let end_i = i64::from(bx) + i64::from(bw) + i64::from(support);
    let left_pad = (-start_i).max(0) as usize;
    let x0 = start_i.clamp(0, i64::from(img_w) - 1) as u32;
    let x1 = end_i.clamp(1, i64::from(img_w)) as u32;
    let real_n = (x1 - x0) as usize;

    let inv_max_a = [
        inv_a[0] / 65_535.0 * FP_ONE_F64,
        inv_a[1] / 65_535.0 * FP_ONE_F64,
        inv_a[2] / 65_535.0 * FP_ONE_F64,
    ];
    let inv_max_ag = inv_a_gray / 65_535.0 * FP_ONE_F64;

    let ty = y / TILE;
    let mut x = x0;
    let mut dst_px = left_pad;
    let mut first_guide = 0u32;
    let mut first_w = 0u32;
    let mut last_guide = 0u32;
    let mut last_w = 0u32;
    let mut have_any = false;
    while x < x1 {
        let tx = x / TILE;
        let tr = src.tile_rect(tx, ty);
        let seg_end = (tr.right() as u32).min(x1);
        let tile = src.tile(tx, ty);
        let stride_bytes = tr.w as usize * bpp;
        let row_off = (y - tr.y as u32) as usize * stride_bytes;
        let seg_start_b = row_off + (x - tr.x as u32) as usize * bpp;
        let seg_px = (seg_end - x) as usize;
        let raw = &tile[seg_start_b..seg_start_b + seg_px * bpp];

        for i in 0..seg_px {
            let p = &raw[i * bpp..(i + 1) * bpp];
            let (nm, yg, w) = match fmt {
                PixelFormat::Gray8 => {
                    let v = usize::from(p[0]);
                    (norm_gray_lut8[v], lut[v], 1u32)
                }
                PixelFormat::GrayA8 => {
                    if p[1] == 0 {
                        (FP_ONE, 0, 0)
                    } else {
                        let v = usize::from(p[0]);
                        (norm_gray_lut8[v], lut[v], 1)
                    }
                }
                PixelFormat::Rgb8 => {
                    let (r, g, b) = (usize::from(p[0]), usize::from(p[1]), usize::from(p[2]));
                    let nm = norm_lut8[0][r].min(norm_lut8[1][g]).min(norm_lut8[2][b]);
                    let yg = luma_fp(lut[r], lut[g], lut[b]);
                    (nm, yg, 1)
                }
                PixelFormat::Rgba8 => {
                    if p[3] == 0 {
                        (FP_ONE, 0, 0)
                    } else {
                        let (r, g, b) = (usize::from(p[0]), usize::from(p[1]), usize::from(p[2]));
                        let nm = norm_lut8[0][r].min(norm_lut8[1][g]).min(norm_lut8[2][b]);
                        let yg = luma_fp(lut[r], lut[g], lut[b]);
                        (nm, yg, 1)
                    }
                }
                PixelFormat::Gray16 => {
                    let v = u16::from_le_bytes([p[0], p[1]]);
                    let nm = ((f64::from(v) * inv_max_ag + 0.5) as u32).min(FP_ONE);
                    (nm, lut[usize::from(v)], 1)
                }
                PixelFormat::GrayA16 => {
                    if u16::from_le_bytes([p[2], p[3]]) == 0 {
                        (FP_ONE, 0, 0)
                    } else {
                        let v = u16::from_le_bytes([p[0], p[1]]);
                        let nm = ((f64::from(v) * inv_max_ag + 0.5) as u32).min(FP_ONE);
                        (nm, lut[usize::from(v)], 1)
                    }
                }
                PixelFormat::Rgb16 => {
                    let r = u16::from_le_bytes([p[0], p[1]]);
                    let g = u16::from_le_bytes([p[2], p[3]]);
                    let b = u16::from_le_bytes([p[4], p[5]]);
                    let nr = ((f64::from(r) * inv_max_a[0] + 0.5) as u32).min(FP_ONE);
                    let ng = ((f64::from(g) * inv_max_a[1] + 0.5) as u32).min(FP_ONE);
                    let nb = ((f64::from(b) * inv_max_a[2] + 0.5) as u32).min(FP_ONE);
                    let yg = luma_fp(
                        lut[usize::from(r)],
                        lut[usize::from(g)],
                        lut[usize::from(b)],
                    );
                    (nr.min(ng).min(nb), yg, 1)
                }
                PixelFormat::Rgba16 => {
                    if u16::from_le_bytes([p[6], p[7]]) == 0 {
                        (FP_ONE, 0, 0)
                    } else {
                        let r = u16::from_le_bytes([p[0], p[1]]);
                        let g = u16::from_le_bytes([p[2], p[3]]);
                        let b = u16::from_le_bytes([p[4], p[5]]);
                        let nr = ((f64::from(r) * inv_max_a[0] + 0.5) as u32).min(FP_ONE);
                        let ng = ((f64::from(g) * inv_max_a[1] + 0.5) as u32).min(FP_ONE);
                        let nb = ((f64::from(b) * inv_max_a[2] + 0.5) as u32).min(FP_ONE);
                        let yg = luma_fp(
                            lut[usize::from(r)],
                            lut[usize::from(g)],
                            lut[usize::from(b)],
                        );
                        (nr.min(ng).min(nb), yg, 1)
                    }
                }
                PixelFormat::Indexed8 => {
                    let c = pal
                        .and_then(|colors| colors.get(usize::from(p[0])))
                        .ok_or_else(|| {
                            EngineError::Internal("パレットにない番号の画素があります".into())
                        })?;
                    if c[3] == 0 {
                        (FP_ONE, 0, 0)
                    } else {
                        let (r, g, b) = (usize::from(c[0]), usize::from(c[1]), usize::from(c[2]));
                        let nm = norm_lut8[0][r].min(norm_lut8[1][g]).min(norm_lut8[2][b]);
                        let yg = luma_fp(lut[r], lut[g], lut[b]);
                        (nm, yg, 1)
                    }
                }
            };
            let col = dst_px + i;
            dst_norm[col] = nm;
            if !have_any {
                first_guide = yg;
                first_w = w;
                have_any = true;
            }
            last_guide = yg;
            last_w = w;
            if col >= rd && col < rd + in_w {
                dst_guide[col - rd] = yg;
                dst_w[col - rd] = w;
            }
        }
        x = seg_end;
        dst_px += seg_px;
    }

    if left_pad > 0 {
        let first_nm = dst_norm[left_pad];
        dst_norm[..left_pad].fill(first_nm);
        if left_pad > rd {
            let fill_end = (left_pad - rd).min(in_w);
            dst_guide[..fill_end].fill(first_guide);
            dst_w[..fill_end].fill(first_w);
        }
    }
    let right_start = left_pad + real_n;
    if right_start < raw_w {
        let last_nm = dst_norm[right_start - 1];
        dst_norm[right_start..raw_w].fill(last_nm);
        if right_start < rd + in_w {
            let fill_start = right_start.saturating_sub(rd);
            dst_guide[fill_start..in_w].fill(last_guide);
            dst_w[fill_start..in_w].fill(last_w);
        }
    }
    Ok(())
}

/// 出力行 `(sa, sb, sw2)` をバンドの各列タイルへ渡す。
#[allow(clippy::too_many_arguments)]
fn emit_guided_row<F>(
    src: &Raster,
    strip: Strip,
    ty: u32,
    y_out: u32,
    out_bpp: usize,
    sa: &[i64],
    sb: &[i64],
    sw2: &[u64],
    tile_bufs: &mut [Vec<u8>],
    write_tile_row: &F,
) -> Result<(), EngineError>
where
    F: Fn(u32, u32, u32, &[i64], &[i64], &[u64], &mut [u8]) -> Result<(), EngineError>,
{
    let local_y = (y_out - ty * TILE) as usize;
    let mut px_off = 0usize;
    for (ci, buf) in tile_bufs.iter_mut().enumerate() {
        let tx = strip.tx0 + ci as u32;
        let tw = src.tile_rect(tx, ty).w as usize;
        let row_bytes = tw * out_bpp;
        let dst = &mut buf[local_y * row_bytes..(local_y + 1) * row_bytes];
        write_tile_row(
            tx,
            ty,
            y_out,
            &sa[px_off..px_off + tw],
            &sb[px_off..px_off + tw],
            &sw2[px_off..px_off + tw],
            dst,
        )?;
        px_off += tw;
    }
    Ok(())
}

/// 自己ガイドフィルタ（`guide = p = Y_fp`、半径 `r ∈ 1..=64`、正則化 `eps > 0`）を縦帯流し処理で実行する。
/// 出力行ごとに `write_tile_row(tx, ty, y_global, sa, sb, sw2, dst_row_bytes)` を呼ぶ。
pub(crate) fn apply_self_guided<F>(
    src: &Raster,
    r: u32,
    eps: f64,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
    write_tile_row: F,
) -> Result<Raster, EngineError>
where
    F: Fn(u32, u32, u32, &[i64], &[i64], &[u64], &mut [u8]) -> Result<(), EngineError>
        + Sync
        + Send,
{
    let (w, h) = (src.width(), src.height());
    let out_fmt = smooth_format(src.format());
    let out_bpp = out_fmt.bytes_per_pixel();
    let r = r.clamp(1, MAX_GUIDED_R);
    let support = 2 * r;
    let (pick_tiles, base) = validate_pick(src, out_fmt, pick)?;
    let strips = build_strips(src.tiles_x(), src.tiles_y(), support, pick_tiles)?;
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    if strips.is_empty() {
        return Raster::from_ready_tiles(w, h, out_fmt, None, base, Vec::new());
    }

    let eps_fp2 = eps_to_fp2(eps);
    let parts = par_blocks(strips.len(), mon, |si| {
        run_self_guided_strip(src, strips[si], r, eps_fp2, out_bpp, mon, &write_tile_row)
    })?;

    let total_tiles: usize = parts.iter().map(Vec::len).sum();
    let mut made = Vec::new();
    made.try_reserve_exact(total_tiles)
        .map_err(|_| EngineError::Limit(format!("{total_tiles} タイル分の領域を確保できません")))?;
    for part in parts {
        made.extend(part);
    }
    Raster::from_ready_tiles(w, h, out_fmt, None, base, made)
}

#[allow(clippy::too_many_arguments)]
fn run_self_guided_strip<F>(
    src: &Raster,
    strip: Strip,
    r: u32,
    eps_fp2: u128,
    out_bpp: usize,
    mon: &dyn Monitor,
    write_tile_row: &F,
) -> Result<Vec<(u32, u32, Vec<u8>)>, EngineError>
where
    F: Fn(u32, u32, u32, &[i64], &[i64], &[u64], &mut [u8]) -> Result<(), EngineError>,
{
    let (img_w, img_h) = (src.width(), src.height());
    let support = 2 * r;
    let win = (2 * r + 1) as usize;

    let bx = strip.tx0 * TILE;
    let bx_end = (strip.tx1 * TILE).min(img_w);
    let bw = (bx_end - bx) as usize;
    let by = strip.ty0 * TILE;
    let by_end = (strip.ty1 * TILE).min(img_h);
    let bh = by_end - by;
    let mid_w = bw + 2 * r as usize;

    let mut s = SelfGuidedScratch::new(bw, r)?;

    let cols = (strip.tx1 - strip.tx0) as usize;
    let tile_cap = cols
        .checked_mul((strip.ty1 - strip.ty0) as usize)
        .ok_or_else(|| EngineError::Internal("ストリップのタイル数が溢れました".into()))?;
    let mut out_tiles: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    out_tiles
        .try_reserve_exact(tile_cap)
        .map_err(|_| EngineError::Limit("出力タイル一覧の領域を確保できません".into()))?;
    let mut cur_ty = strip.ty0;
    let mut cur_tile_bufs = alloc_tile_row(img_w, img_h, strip.tx0, strip.tx1, cur_ty, out_bpp)?;

    let total_in_rows = (i64::from(bh) + 2 * i64::from(support)) as usize;
    let y_start = i64::from(by) - i64::from(support);
    let mut cached_y: Option<u32> = None;
    let mut y_out = by;

    for i in 0..total_in_rows {
        if (i & 15) == 0 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let y_clamped = (y_start + i as i64).clamp(0, i64::from(img_h) - 1) as u32;
        if cached_y != Some(y_clamped) {
            load_luma_row(
                src,
                y_clamped,
                bx,
                bw as u32,
                support,
                &mut s.in_i,
                &mut s.in_w1,
            )?;
            box_sum_1d_u32(&s.in_i, &mut s.h_i, win);
            box_sum_1d_u32(&s.in_w1, &mut s.h_w1, win);
            box_sum_1d_sq_u64(&s.in_i, &mut s.h_ii, win);
            cached_y = Some(y_clamped);
        }

        let si_opt = s.ring_i.push(&s.h_i);
        let sw1_opt = s.ring_w1.push(&s.h_w1);
        let sii_opt = s.ring_ii.push(&s.h_ii);
        if let (Some(s_i), Some(s_w1), Some(s_ii)) = (si_opt, sw1_opt, sii_opt) {
            for x in 0..mid_w {
                let n = s_w1[x];
                if n == 0 {
                    s.a_row[x] = 0;
                    s.b_row[x] = 0;
                    s.w2_row[x] = 0;
                    continue;
                }
                let n_u128 = u128::from(n);
                let si = u128::from(s_i[x]);
                let sii = u128::from(s_ii[x]);
                // 2 値重みの厳密 2 次元和のためコーシー・シュワルツにより n*sii >= si*si が必ず成立
                let var_num = (n_u128 * sii).saturating_sub(si * si);
                let denom = var_num + eps_fp2 * n_u128 * n_u128;
                // 自己ガイドでは cov == var ≥ 0、a ∈ [0, 1)
                let a_fp = ((var_num * u128::from(FP_ONE) + denom / 2) / denom) as i32;
                let b_num = i128::from(s_i[x]) * i128::from(FP_ONE_I64)
                    - i128::from(a_fp) * i128::from(s_i[x]);
                let b_den = i128::from(n) * i128::from(FP_ONE_I64);
                let b_fp = round_div_i128(b_num, b_den) as i32;
                s.a_row[x] = a_fp;
                s.b_row[x] = b_fp;
                s.w2_row[x] = 1;
            }
            box_sum_1d_i32(&s.a_row, &mut s.h_a, win);
            box_sum_1d_i32(&s.b_row, &mut s.h_b, win);
            box_sum_1d_u32(&s.w2_row, &mut s.h_w2, win);
            let sa_opt = s.ring_a.push(&s.h_a);
            let sb_opt = s.ring_b.push(&s.h_b);
            let sw2_opt = s.ring_w2.push(&s.h_w2);
            if let (Some(sa), Some(sb), Some(sw2)) = (sa_opt, sb_opt, sw2_opt) {
                let row_ty = y_out / TILE;
                if row_ty != cur_ty {
                    if mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    for (ci, buf) in cur_tile_bufs.into_iter().enumerate() {
                        out_tiles.push((strip.tx0 + ci as u32, cur_ty, buf));
                    }
                    cur_ty = row_ty;
                    cur_tile_bufs =
                        alloc_tile_row(img_w, img_h, strip.tx0, strip.tx1, cur_ty, out_bpp)?;
                }
                emit_guided_row(
                    src,
                    strip,
                    cur_ty,
                    y_out,
                    out_bpp,
                    sa,
                    sb,
                    sw2,
                    &mut cur_tile_bufs,
                    write_tile_row,
                )?;
                y_out += 1;
            }
        }
    }

    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    for (ci, buf) in cur_tile_bufs.into_iter().enumerate() {
        out_tiles.push((strip.tx0 + ci as u32, cur_ty, buf));
    }
    Ok(out_tiles)
}

/// 暗チャンネル最小値（半径 `r_dcp`）＋相互ガイドフィルタ（`guide = Y_fp`、`p = dark_to_p(dark_fp)`、半径 `r_gf`、正則化 `eps`）を
/// 単一の有界メモリ縦帯流し処理で実行する（総支持半径 `2 * r_gf + r_dcp`）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_dcp_guided<P, F>(
    src: &Raster,
    r_gf: u32,
    r_dcp: u32,
    airlight: [f64; 3],
    airlight_gray: f64,
    eps: f64,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
    dark_to_p: P,
    write_tile_row: F,
) -> Result<Raster, EngineError>
where
    P: Fn(u32) -> u32 + Sync + Send,
    F: Fn(u32, u32, u32, &[i64], &[i64], &[u64], &mut [u8]) -> Result<(), EngineError>
        + Sync
        + Send,
{
    let (w, h) = (src.width(), src.height());
    let out_fmt = smooth_format(src.format());
    let out_bpp = out_fmt.bytes_per_pixel();
    let r_gf = r_gf.clamp(1, MAX_GUIDED_R);
    let r_dcp = r_dcp.clamp(1, MAX_DCP_R);
    let support = 2 * r_gf + r_dcp;
    let (pick_tiles, base) = validate_pick(src, out_fmt, pick)?;
    let strips = build_strips(src.tiles_x(), src.tiles_y(), support, pick_tiles)?;
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    if strips.is_empty() {
        return Raster::from_ready_tiles(w, h, out_fmt, None, base, Vec::new());
    }

    let inv_a = [1.0 / airlight[0], 1.0 / airlight[1], 1.0 / airlight[2]];
    let inv_a_gray = 1.0 / airlight_gray;
    let mut norm_lut8 = [[0u32; 256]; 3];
    for c in 0..3 {
        let factor = inv_a[c] / 255.0 * FP_ONE_F64;
        for (v, slot) in norm_lut8[c].iter_mut().enumerate() {
            *slot = ((v as f64 * factor + 0.5) as u32).min(FP_ONE);
        }
    }
    let mut norm_gray_lut8 = [0u32; 256];
    let factor_g = inv_a_gray / 255.0 * FP_ONE_F64;
    for (v, slot) in norm_gray_lut8.iter_mut().enumerate() {
        *slot = ((v as f64 * factor_g + 0.5) as u32).min(FP_ONE);
    }

    let eps_fp2 = eps_to_fp2(eps);
    let parts = par_blocks(strips.len(), mon, |si| {
        run_dcp_guided_strip(
            src,
            strips[si],
            r_gf,
            r_dcp,
            inv_a,
            inv_a_gray,
            &norm_lut8,
            &norm_gray_lut8,
            eps_fp2,
            out_bpp,
            mon,
            &dark_to_p,
            &write_tile_row,
        )
    })?;

    let total_tiles: usize = parts.iter().map(Vec::len).sum();
    let mut made = Vec::new();
    made.try_reserve_exact(total_tiles)
        .map_err(|_| EngineError::Limit(format!("{total_tiles} タイル分の領域を確保できません")))?;
    for part in parts {
        made.extend(part);
    }
    Raster::from_ready_tiles(w, h, out_fmt, None, base, made)
}

#[allow(clippy::too_many_arguments)]
fn run_dcp_guided_strip<P, F>(
    src: &Raster,
    strip: Strip,
    r_gf: u32,
    r_dcp: u32,
    inv_a: [f64; 3],
    inv_a_gray: f64,
    norm_lut8: &[[u32; 256]; 3],
    norm_gray_lut8: &[u32; 256],
    eps_fp2: u128,
    out_bpp: usize,
    mon: &dyn Monitor,
    dark_to_p: &P,
    write_tile_row: &F,
) -> Result<Vec<(u32, u32, Vec<u8>)>, EngineError>
where
    P: Fn(u32) -> u32,
    F: Fn(u32, u32, u32, &[i64], &[i64], &[u64], &mut [u8]) -> Result<(), EngineError>,
{
    let (img_w, img_h) = (src.width(), src.height());
    let support = 2 * r_gf + r_dcp;
    let win = (2 * r_gf + 1) as usize;
    let w_dcp = (2 * r_dcp + 1) as usize;
    let delay_len = r_dcp as usize + 1;

    let bx = strip.tx0 * TILE;
    let bx_end = (strip.tx1 * TILE).min(img_w);
    let bw = (bx_end - bx) as usize;
    let by = strip.ty0 * TILE;
    let by_end = (strip.ty1 * TILE).min(img_h);
    let bh = by_end - by;

    let in_w = bw + 4 * r_gf as usize;
    let mid_w = bw + 2 * r_gf as usize;

    let mut s = DcpGuidedScratch::new(bw, r_gf, r_dcp)?;

    let cols = (strip.tx1 - strip.tx0) as usize;
    let tile_cap = cols
        .checked_mul((strip.ty1 - strip.ty0) as usize)
        .ok_or_else(|| EngineError::Internal("ストリップのタイル数が溢れました".into()))?;
    let mut out_tiles: Vec<(u32, u32, Vec<u8>)> = Vec::new();
    out_tiles
        .try_reserve_exact(tile_cap)
        .map_err(|_| EngineError::Limit("出力タイル一覧の領域を確保できません".into()))?;
    let mut cur_ty = strip.ty0;
    let mut cur_tile_bufs = alloc_tile_row(img_w, img_h, strip.tx0, strip.tx1, cur_ty, out_bpp)?;

    let total_raw_rows = (i64::from(bh) + 2 * i64::from(support)) as usize;
    let y_start = i64::from(by) - i64::from(support);
    let mut cached_y: Option<u32> = None;
    let mut y_out = by;

    for k in 0..total_raw_rows {
        if (k & 15) == 0 && mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let y_clamped = (y_start + k as i64).clamp(0, i64::from(img_h) - 1) as u32;
        if cached_y != Some(y_clamped) {
            load_dcp_and_luma_row(
                src,
                y_clamped,
                bx,
                bw as u32,
                r_gf,
                r_dcp,
                inv_a,
                inv_a_gray,
                norm_lut8,
                norm_gray_lut8,
                &mut s.raw_norm,
                &mut s.cur_guide,
                &mut s.cur_w1,
            )?;
            min_pass_1d(&s.raw_norm, &mut s.h_min, w_dcp, &mut s.deque);
            cached_y = Some(y_clamped);
        }

        // 現在行のガイドと有効重みを遅延リングのスロット `k % (r_dcp + 1)` へ記録する
        let write_slot = (k % delay_len) * in_w;
        s.guide_delay[write_slot..write_slot + in_w].copy_from_slice(&s.cur_guide);
        s.w1_delay[write_slot..write_slot + in_w].copy_from_slice(&s.cur_w1);

        if !s.vert_min.push(&s.h_min, &mut s.dark_row) {
            continue;
        }
        // `dark_row` の中心行は `k - r_dcp` 番目の入力行
        let read_slot = ((k - r_dcp as usize) % delay_len) * in_w;
        let aligned_guide = &s.guide_delay[read_slot..read_slot + in_w];
        let aligned_w1 = &s.w1_delay[read_slot..read_slot + in_w];

        for ((p_slot, &d), &w) in s
            .p_row
            .iter_mut()
            .zip(s.dark_row.iter())
            .zip(aligned_w1.iter())
        {
            *p_slot = if w == 0 { 0 } else { dark_to_p(d) };
        }

        box_sum_1d_u32(aligned_guide, &mut s.h_i, win);
        box_sum_1d_u32(&s.p_row, &mut s.h_p, win);
        box_sum_1d_u32(aligned_w1, &mut s.h_w1, win);
        box_sum_1d_sq_u64(aligned_guide, &mut s.h_ii, win);
        box_sum_1d_prod_u64(aligned_guide, &s.p_row, &mut s.h_ip, win);

        let si_opt = s.ring_i.push(&s.h_i);
        let sp_opt = s.ring_p.push(&s.h_p);
        let sw1_opt = s.ring_w1.push(&s.h_w1);
        let sii_opt = s.ring_ii.push(&s.h_ii);
        let sip_opt = s.ring_ip.push(&s.h_ip);
        if let (Some(s_i), Some(s_p), Some(s_w1), Some(s_ii), Some(s_ip)) =
            (si_opt, sp_opt, sw1_opt, sii_opt, sip_opt)
        {
            for x in 0..mid_w {
                let n = s_w1[x];
                if n == 0 {
                    s.a_row[x] = 0;
                    s.b_row[x] = 0;
                    s.w2_row[x] = 0;
                    continue;
                }
                let n_u128 = u128::from(n);
                let n_i128 = i128::from(n);
                let si = u128::from(s_i[x]);
                let sii = u128::from(s_ii[x]);
                let var_num = (n_u128 * sii).saturating_sub(si * si);
                let denom = (var_num + eps_fp2 * n_u128 * n_u128) as i128;
                let cov_num =
                    n_i128 * i128::from(s_ip[x]) - i128::from(s_i[x]) * i128::from(s_p[x]);
                let a_raw = round_div_i128(cov_num * i128::from(FP_ONE_I64), denom);
                let a_fp = a_raw.clamp(-i128::from(MAX_A_FP), i128::from(MAX_A_FP)) as i32;
                let b_num = i128::from(s_p[x]) * i128::from(FP_ONE_I64)
                    - i128::from(a_fp) * i128::from(s_i[x]);
                let b_den = n_i128 * i128::from(FP_ONE_I64);
                let b_fp = round_div_i128(b_num, b_den) as i32;
                s.a_row[x] = a_fp;
                s.b_row[x] = b_fp;
                s.w2_row[x] = 1;
            }
            box_sum_1d_i32(&s.a_row, &mut s.h_a, win);
            box_sum_1d_i32(&s.b_row, &mut s.h_b, win);
            box_sum_1d_u32(&s.w2_row, &mut s.h_w2, win);
            let sa_opt = s.ring_a.push(&s.h_a);
            let sb_opt = s.ring_b.push(&s.h_b);
            let sw2_opt = s.ring_w2.push(&s.h_w2);
            if let (Some(sa), Some(sb), Some(sw2)) = (sa_opt, sb_opt, sw2_opt) {
                let row_ty = y_out / TILE;
                if row_ty != cur_ty {
                    if mon.canceled() {
                        return Err(EngineError::Canceled);
                    }
                    for (ci, buf) in cur_tile_bufs.into_iter().enumerate() {
                        out_tiles.push((strip.tx0 + ci as u32, cur_ty, buf));
                    }
                    cur_ty = row_ty;
                    cur_tile_bufs =
                        alloc_tile_row(img_w, img_h, strip.tx0, strip.tx1, cur_ty, out_bpp)?;
                }
                emit_guided_row(
                    src,
                    strip,
                    cur_ty,
                    y_out,
                    out_bpp,
                    sa,
                    sb,
                    sw2,
                    &mut cur_tile_bufs,
                    write_tile_row,
                )?;
                y_out += 1;
            }
        }
    }

    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    for (ci, buf) in cur_tile_bufs.into_iter().enumerate() {
        out_tiles.push((strip.tx0 + ci as u32, cur_ty, buf));
    }
    Ok(out_tiles)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::determinism::rng;
    use crate::shape::Dim;
    use rand_chacha::rand_core::Rng;

    struct CancelAfter {
        limit: usize,
        polls: AtomicUsize,
    }

    impl CancelAfter {
        fn new(limit: usize) -> Self {
            Self {
                limit,
                polls: AtomicUsize::new(0),
            }
        }

        fn polls(&self) -> usize {
            self.polls.load(Ordering::Relaxed)
        }
    }

    impl Monitor for CancelAfter {
        fn canceled(&self) -> bool {
            self.polls.fetch_add(1, Ordering::Relaxed) >= self.limit
        }
    }

    #[test]
    fn min_pass_1d_and_vert_min_queue_match_bruteforce_2d() {
        let mut r = rng(3301);
        for (w, h, rad) in [(1, 1, 1), (7, 5, 2), (19, 13, 3), (33, 29, 7)] {
            let win = 2 * rad + 1;
            let mut grid = vec![0u32; w * h];
            for v in &mut grid {
                *v = r.next_u32() % (FP_ONE + 1);
            }
            let get = |x: i64, y: i64| -> u32 {
                let cx = x.clamp(0, w as i64 - 1) as usize;
                let cy = y.clamp(0, h as i64 - 1) as usize;
                grid[cy * w + cx]
            };

            let mut raw = vec![0u32; w + 2 * rad];
            let mut h_min = vec![0u32; w];
            let mut deque = Vec::new();
            let mut vq = VertMinQueue::new(win, w).unwrap();
            let mut out_row = vec![0u32; w];
            let mut got = Vec::new();

            for sy in -(rad as i64)..(h as i64 + rad as i64) {
                for (ix, sx) in (-(rad as i64)..(w as i64 + rad as i64)).enumerate() {
                    raw[ix] = get(sx, sy);
                }
                min_pass_1d(&raw, &mut h_min, win, &mut deque);
                if vq.push(&h_min, &mut out_row) {
                    got.extend_from_slice(&out_row);
                }
            }
            assert_eq!(got.len(), w * h);
            for y in 0..h {
                for x in 0..w {
                    let mut want = u32::MAX;
                    for dy in -(rad as i64)..=(rad as i64) {
                        for dx in -(rad as i64)..=(rad as i64) {
                            want = want.min(get(x as i64 + dx, y as i64 + dy));
                        }
                    }
                    assert_eq!(got[y * w + x], want, "w={w} h={h} rad={rad} ({x},{y})");
                }
            }
        }
    }

    #[test]
    fn encoded_fp_and_luma_fp_endpoints_and_gray_identity() {
        for (six, max) in [(false, 255usize), (true, 65_535usize)] {
            let lut = encoded_fp(six);
            assert_eq!(lut[0], 0);
            assert_eq!(lut[max], FP_ONE);
            for v in (0..=max).step_by(if six { 137 } else { 1 }) {
                let fp = lut[v];
                assert_eq!(luma_fp(fp, fp, fp), fp, "six={six} v={v}");
            }
        }
    }

    #[test]
    fn self_guided_preserves_constant_image_exactly() {
        use crate::monitor::NoMonitor;
        let px = Raster::filled(23, 19, PixelFormat::Gray8, None, &[137]).unwrap();
        let lut = encoded_fp(false);
        let want_fp = lut[137];
        let out = apply_self_guided(
            &px,
            5,
            0.02,
            &NoMonitor,
            None,
            |_tx, _ty, _y, sa, sb, sw2, dst| {
                for (((&sa_v, &sb_v), &n2), d) in
                    sa.iter().zip(sb.iter()).zip(sw2.iter()).zip(dst.iter_mut())
                {
                    let q = eval_guided(sa_v, sb_v, want_fp, n2);
                    assert_eq!(q, want_fp);
                    *d = 137;
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(out, px);
    }

    /// M2：`self_guided_work_bytes` と `dcp_guided_work_bytes` の見積もりが実確保バッファの合計と 1 バイト単位で一致し、
    /// 24MP・64MP でも画像高さに依存しない有界サイズに収まる。
    #[test]
    fn work_bytes_estimates_match_actual_scratch_allocations_exactly() {
        for &(w, h) in &[
            (256u32, 256u32),
            (512, 256),
            (6000, 4000), // 24MP
            (8000, 8000), // 64MP
        ] {
            let shape = Shape::Image {
                w: Dim::Exact(u64::from(w)),
                h: Dim::Exact(u64::from(h)),
                fmt: PixelFormat::Rgba8,
            };
            for r in [2u32, 16, 32, 64] {
                let support_self = 2 * r;
                let bw_cap_self = if support_self > STRIP_THRESHOLD_R {
                    TILE * STRIP_TILE_COLS
                } else {
                    TILE
                };
                let bw_self = w.min(bw_cap_self) as usize;
                let est_self = self_guided_work_bytes(r, &[shape], &shape);
                let actual_self = SelfGuidedScratch::new(bw_self, r)
                    .unwrap()
                    .allocated_bytes();
                assert_eq!(
                    est_self.per_task, actual_self,
                    "self_guided w={w} h={h} r={r}"
                );
                assert_eq!(est_self.shared, 0);
                assert!(
                    est_self.per_task < 4 * 1024 * 1024,
                    "self_guided per_task={}",
                    est_self.per_task
                );

                let r_dcp = (r / 4).clamp(1, MAX_DCP_R);
                let support_dcp = 2 * r + r_dcp;
                let bw_cap_dcp = if support_dcp > STRIP_THRESHOLD_R {
                    TILE * STRIP_TILE_COLS
                } else {
                    TILE
                };
                let bw_dcp = w.min(bw_cap_dcp) as usize;
                let est_dcp = dcp_guided_work_bytes(r, r_dcp, &[shape], &shape);
                let actual_dcp = DcpGuidedScratch::new(bw_dcp, r, r_dcp)
                    .unwrap()
                    .allocated_bytes();
                assert_eq!(
                    est_dcp.per_task, actual_dcp,
                    "dcp_guided w={w} h={h} r={r} r_dcp={r_dcp}"
                );
                assert_eq!(est_dcp.shared, 0);
                assert!(
                    est_dcp.per_task < 5 * 1024 * 1024,
                    "dcp_guided per_task={}",
                    est_dcp.per_task
                );
            }
        }
    }

    /// M1：単一タイル行（`512×256`、`ty_n == 1`）・大半径 `r = 64` でハロー初期化中および最終行直前の中止が即座に `Canceled` を返す。
    #[test]
    fn single_tile_row_strip_cancels_during_halo_and_at_strip_end() {
        let px = Raster::filled(512, 256, PixelFormat::Rgba8, None, &[80, 120, 160, 255]).unwrap();

        // 1. 自己ガイド：完全実行時のポーリング回数を計測し、ハロー初期化中（途中）と最終確認の双方で Canceled を検証
        let count_mon = CancelAfter::new(usize::MAX);
        apply_self_guided(&px, 64, 0.02, &count_mon, None, |_, _, _, _, _, _, dst| {
            dst.fill(0);
            Ok(())
        })
        .unwrap();
        let total_self = count_mon.polls();
        // 行ループ（512 / 16 = 32 回）＋前後確認があるため十分多数
        assert!(total_self >= 34, "total_self={total_self}");

        // ハロー初期化中（3 回目のポーリングで中止）
        let halo_mon = CancelAfter::new(3);
        let err = apply_self_guided(&px, 64, 0.02, &halo_mon, None, |_, _, _, _, _, _, dst| {
            dst.fill(0);
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(err, EngineError::Canceled));
        assert!(
            halo_mon.polls() <= 8,
            "ハロー中で止まっていません: {}",
            halo_mon.polls()
        );

        // 最終確認（完了直前の 1 回で中止）
        let end_mon = CancelAfter::new(total_self - 1);
        let err = apply_self_guided(&px, 64, 0.02, &end_mon, None, |_, _, _, _, _, _, dst| {
            dst.fill(0);
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(err, EngineError::Canceled));

        // 2. DCP＋相互ガイドでも同様に検証
        let count_dcp = CancelAfter::new(usize::MAX);
        apply_dcp_guided(
            &px,
            64,
            7,
            [0.9, 0.9, 0.9],
            0.9,
            1e-3,
            &count_dcp,
            None,
            |d| d,
            |_, _, _, _, _, _, dst| {
                dst.fill(0);
                Ok(())
            },
        )
        .unwrap();
        let total_dcp = count_dcp.polls();
        assert!(total_dcp >= 35, "total_dcp={total_dcp}");

        let halo_dcp = CancelAfter::new(3);
        let err = apply_dcp_guided(
            &px,
            64,
            7,
            [0.9, 0.9, 0.9],
            0.9,
            1e-3,
            &halo_dcp,
            None,
            |d| d,
            |_, _, _, _, _, _, dst| {
                dst.fill(0);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(matches!(err, EngineError::Canceled));
        assert!(
            halo_dcp.polls() <= 8,
            "ハロー中で止まっていません: {}",
            halo_dcp.polls()
        );

        let end_dcp = CancelAfter::new(total_dcp - 1);
        let err = apply_dcp_guided(
            &px,
            64,
            7,
            [0.9, 0.9, 0.9],
            0.9,
            1e-3,
            &end_dcp,
            None,
            |d| d,
            |_, _, _, _, _, _, dst| {
                dst.fill(0);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(matches!(err, EngineError::Canceled));
    }
}
