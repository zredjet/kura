//! 厳密整数・有界メモリの 1 チャンネル・ガイドフィルタ核と 2 次元スライディング最小値核（M33a）。
//!
//! - `adjust.local_tone` v1（自己ガイド `p = I = Y`、支持半径 `2·r`）と
//!   `adjust.dehaze` v1（暗チャンネル最小値 `r_dcp` ＋ 相互ガイド `guide = Y, p = t_raw/veil_raw`、支持半径 `2·r_gf + r_dcp`）で共有する。
//! - 画素を固定小数 `u32`（`FP_SHIFT = 18`, `FP_ONE = 2^18 = 262,144`：16 ビットの 4 倍精度）へ写し、
//!   第 1 パス（`I, p, I², I·p` の 2 次元箱和）と第 2 パス（`a, b` の 2 次元箱和）の**すべての累積和を厳密な整数加減算**で行う。
//!   水平和を丸めずにそのまま縦リングへ渡すことで、2 次元窓（要素数 `N = (2r+1)²`）の厳密な整数和を得て、
//!   コーシー・シュワルツの不等式 `N·S_II ≥ S_I²` が整数として常に成立し、スレッド数・帯分割・タイル分割によるドリフトが 0 ビットになる。
//! - 縦方向はリングバッファの流し処理で画像全体の作業平面を持たず、作業メモリは画像高さに依らない `O(strip_width · r)`。
//! - 暗チャンネル用の 2 次元最小値は、水平 1 次元単調デック＋縦 2 スタック最小値キューにより画素あたり償却 `O(1)`・厳密一致で流し処理する。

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
/// 最大半径 `r = 64`（窓幅 `w = 129`, `N = 16,641`）で `S_II + H_II ≤ 16,770 · 2^36 < 2^50 ≪ u64::MAX`（14 ビット余裕）。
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

/// 第 2 パスの 2 次元和 `(sa, sb)` とガイド画素 `guide_fp` から、出力 `q ∈ 0..=FP_ONE` を厳密整数で評価する。
#[inline]
pub(crate) fn eval_guided(sa: i64, sb: i64, guide_fp: u32, area: u64) -> u32 {
    let num = i128::from(sa) * i128::from(guide_fp) + i128::from(sb) * i128::from(FP_ONE_I64);
    let den = i128::from(area) * i128::from(FP_ONE_I64);
    round_div_i128(num, den).clamp(0, i128::from(FP_ONE)) as u32
}

/// `eps` を `FP_ONE²` 尺度の整数 `eps_fp2` へ変換する（最小 1）。
#[inline]
fn eps_to_fp2(eps: f64) -> u128 {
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
    let win = 2 * r + 1;
    let in_w = bw.saturating_add(4 * r);
    let mid_w = bw.saturating_add(2 * r);

    // 入力行・水平和行（I: u32, II: u64）
    let h_bytes = in_w
        .saturating_mul(4)
        .saturating_add(mid_w.saturating_mul(4 + 8));
    // 第 1 パス縦リング（I: u32 + u64和, II: u64 + u64和）
    let pass1_bytes = win
        .saturating_mul(mid_w)
        .saturating_mul(4 + 8)
        .saturating_add(mid_w.saturating_mul(8 + 8));
    // a/b 行・水平和行（a, b 各 i32）
    let ab_bytes = mid_w.saturating_mul(8).saturating_add(bw.saturating_mul(8));
    // 第 2 パス縦リング（a, b 各 i32 + i64和）
    let pass2_bytes = 2u64.saturating_mul(
        win.saturating_mul(bw)
            .saturating_mul(4)
            .saturating_add(bw.saturating_mul(8)),
    );
    Work {
        shared: 0,
        per_task: h_bytes
            .saturating_add(pass1_bytes)
            .saturating_add(ab_bytes)
            .saturating_add(pass2_bytes),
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
    let win = 2 * r + 1;
    let w_dcp = 2 * rd + 1;
    let in_w = bw.saturating_add(4 * r);
    let mid_w = bw.saturating_add(2 * r);
    let raw_w = in_w.saturating_add(2 * rd);

    // DCP 水平・縦最小値＋ガイド遅延リング
    let dcp_bytes = raw_w
        .saturating_mul(4 + 16)
        .saturating_add(in_w.saturating_mul(4 * 3))
        .saturating_add((rd + 1).saturating_mul(in_w).saturating_mul(4))
        .saturating_add((2 * w_dcp + 1).saturating_mul(in_w).saturating_mul(4));
    // 第 1 パス水平和・縦リング（I, p: u32, II, Ip: u64）
    let pass1_bytes = mid_w
        .saturating_mul(4 * 2 + 8 * 2)
        .saturating_add(win.saturating_mul(mid_w).saturating_mul(4 * 2 + 8 * 2))
        .saturating_add(mid_w.saturating_mul(8 * 4));
    // 第 2 パス（a, b）
    let pass2_bytes = mid_w
        .saturating_mul(8)
        .saturating_add(bw.saturating_mul(8))
        .saturating_add(
            2u64.saturating_mul(
                win.saturating_mul(bw)
                    .saturating_mul(4)
                    .saturating_add(bw.saturating_mul(8)),
            ),
        );

    Work {
        shared: 0,
        per_task: dcp_bytes
            .saturating_add(pass1_bytes)
            .saturating_add(pass2_bytes),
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

/// 範囲描画のタイル格子と前の値の整合を確かめる（`blur_core::apply_blur` と同じ契約）。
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

/// 1 行分の輝度 `Y_fp`（`[bx - support, bx + bw + support)`、端は延長）を `dst` へ読み出す。
fn load_luma_row(
    src: &Raster,
    y: u32,
    bx: u32,
    bw: u32,
    support: u32,
    dst: &mut [u32],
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
        let out = &mut dst[dst_px..dst_px + seg_px];
        decode_luma_segment(fmt, pal, lut, raw, out)?;
        x = seg_end;
        dst_px += seg_px;
    }

    if left_pad > 0 {
        let first = dst[left_pad];
        dst[..left_pad].fill(first);
    }
    let right_start = left_pad + real_n;
    if right_start < win_w {
        let last = dst[right_start - 1];
        dst[right_start..win_w].fill(last);
    }
    Ok(())
}

/// 連続した生バイト列から輝度 `Y_fp`（`0..=FP_ONE`）を取り出す。
fn decode_luma_segment(
    fmt: PixelFormat,
    pal: Option<&[[u8; 4]]>,
    lut: &[u32],
    raw: &[u8],
    out: &mut [u32],
) -> Result<(), EngineError> {
    match fmt {
        PixelFormat::Gray8 => {
            for (&p, o) in raw.iter().zip(out.iter_mut()) {
                *o = lut[usize::from(p)];
            }
        }
        PixelFormat::GrayA8 => {
            for (p, o) in raw.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
                *o = lut[usize::from(p[0])];
            }
        }
        PixelFormat::Rgb8 => {
            for (p, o) in raw.as_chunks::<3>().0.iter().zip(out.iter_mut()) {
                *o = luma_fp(
                    lut[usize::from(p[0])],
                    lut[usize::from(p[1])],
                    lut[usize::from(p[2])],
                );
            }
        }
        PixelFormat::Rgba8 => {
            for (p, o) in raw.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                *o = luma_fp(
                    lut[usize::from(p[0])],
                    lut[usize::from(p[1])],
                    lut[usize::from(p[2])],
                );
            }
        }
        PixelFormat::Gray16 => {
            for (p, o) in raw.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
                *o = lut[usize::from(u16::from_le_bytes([p[0], p[1]]))];
            }
        }
        PixelFormat::GrayA16 => {
            for (p, o) in raw.as_chunks::<4>().0.iter().zip(out.iter_mut()) {
                *o = lut[usize::from(u16::from_le_bytes([p[0], p[1]]))];
            }
        }
        PixelFormat::Rgb16 => {
            for (p, o) in raw.as_chunks::<6>().0.iter().zip(out.iter_mut()) {
                *o = luma_fp(
                    lut[usize::from(u16::from_le_bytes([p[0], p[1]]))],
                    lut[usize::from(u16::from_le_bytes([p[2], p[3]]))],
                    lut[usize::from(u16::from_le_bytes([p[4], p[5]]))],
                );
            }
        }
        PixelFormat::Rgba16 => {
            for (p, o) in raw.as_chunks::<8>().0.iter().zip(out.iter_mut()) {
                *o = luma_fp(
                    lut[usize::from(u16::from_le_bytes([p[0], p[1]]))],
                    lut[usize::from(u16::from_le_bytes([p[2], p[3]]))],
                    lut[usize::from(u16::from_le_bytes([p[4], p[5]]))],
                );
            }
        }
        PixelFormat::Indexed8 => {
            let colors = pal.ok_or_else(|| EngineError::Internal("パレットがありません".into()))?;
            for (&idx, o) in raw.iter().zip(out.iter_mut()) {
                let c = colors.get(usize::from(idx)).ok_or_else(|| {
                    EngineError::Internal("パレットにない番号の画素があります".into())
                })?;
                *o = luma_fp(
                    lut[usize::from(c[0])],
                    lut[usize::from(c[1])],
                    lut[usize::from(c[2])],
                );
            }
        }
    }
    Ok(())
}

/// 1 行分の DCP 正規化最小値 `min_c(I_c / A_c)`（長さ `raw_w = bw + 4*r_gf + 2*r_dcp`）と
/// 中央区間の輝度 `Y_fp`（長さ `in_w = bw + 4*r_gf`）を同時に読み出す。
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
    let mut last_guide = 0u32;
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
            let (nm, yg) = match fmt {
                PixelFormat::Gray8 => {
                    let v = usize::from(p[0]);
                    (norm_gray_lut8[v], lut[v])
                }
                PixelFormat::GrayA8 => {
                    let v = usize::from(p[0]);
                    (norm_gray_lut8[v], lut[v])
                }
                PixelFormat::Rgb8 => {
                    let (r, g, b) = (usize::from(p[0]), usize::from(p[1]), usize::from(p[2]));
                    let nm = norm_lut8[0][r].min(norm_lut8[1][g]).min(norm_lut8[2][b]);
                    let yg = luma_fp(lut[r], lut[g], lut[b]);
                    (nm, yg)
                }
                PixelFormat::Rgba8 => {
                    let (r, g, b) = (usize::from(p[0]), usize::from(p[1]), usize::from(p[2]));
                    let nm = norm_lut8[0][r].min(norm_lut8[1][g]).min(norm_lut8[2][b]);
                    let yg = luma_fp(lut[r], lut[g], lut[b]);
                    (nm, yg)
                }
                PixelFormat::Gray16 | PixelFormat::GrayA16 => {
                    let v = u16::from_le_bytes([p[0], p[1]]);
                    let nm = ((f64::from(v) * inv_max_ag + 0.5) as u32).min(FP_ONE);
                    (nm, lut[usize::from(v)])
                }
                PixelFormat::Rgb16 | PixelFormat::Rgba16 => {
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
                    (nr.min(ng).min(nb), yg)
                }
                PixelFormat::Indexed8 => {
                    let c = pal
                        .and_then(|colors| colors.get(usize::from(p[0])))
                        .ok_or_else(|| {
                            EngineError::Internal("パレットにない番号の画素があります".into())
                        })?;
                    let (r, g, b) = (usize::from(c[0]), usize::from(c[1]), usize::from(c[2]));
                    let nm = norm_lut8[0][r].min(norm_lut8[1][g]).min(norm_lut8[2][b]);
                    let yg = luma_fp(lut[r], lut[g], lut[b]);
                    (nm, yg)
                }
            };
            let col = dst_px + i;
            dst_norm[col] = nm;
            if !have_any {
                first_guide = yg;
                have_any = true;
            }
            last_guide = yg;
            if col >= rd && col < rd + in_w {
                dst_guide[col - rd] = yg;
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
        }
    }
    let right_start = left_pad + real_n;
    if right_start < raw_w {
        let last_nm = dst_norm[right_start - 1];
        dst_norm[right_start..raw_w].fill(last_nm);
        if right_start < rd + in_w {
            let fill_start = right_start.saturating_sub(rd);
            dst_guide[fill_start..in_w].fill(last_guide);
        }
    }
    Ok(())
}

/// 出力行 `(sa, sb)` を帯の各列タイルへ渡す。
#[allow(clippy::too_many_arguments)]
fn emit_guided_row<F>(
    src: &Raster,
    strip: Strip,
    ty: u32,
    y_out: u32,
    out_bpp: usize,
    sa: &[i64],
    sb: &[i64],
    area: u64,
    tile_bufs: &mut [Vec<u8>],
    write_tile_row: &F,
) -> Result<(), EngineError>
where
    F: Fn(u32, u32, u32, &[i64], &[i64], u64, &mut [u8]) -> Result<(), EngineError>,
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
            area,
            dst,
        )?;
        px_off += tw;
    }
    Ok(())
}

/// 自己ガイドフィルタ（`guide = p = Y_fp`、半径 `r ∈ 1..=64`、正則化 `eps > 0`）を縦帯流し処理で実行する。
/// 出力行ごとに `write_tile_row(tx, ty, y_global, sa, sb, area, dst_row_bytes)` を呼ぶ。
pub(crate) fn apply_self_guided<F>(
    src: &Raster,
    r: u32,
    eps: f64,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
    write_tile_row: F,
) -> Result<Raster, EngineError>
where
    F: Fn(u32, u32, u32, &[i64], &[i64], u64, &mut [u8]) -> Result<(), EngineError> + Sync + Send,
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
    F: Fn(u32, u32, u32, &[i64], &[i64], u64, &mut [u8]) -> Result<(), EngineError>,
{
    let (img_w, img_h) = (src.width(), src.height());
    let support = 2 * r;
    let win = (2 * r + 1) as usize;
    let area = (win as u64) * (win as u64);
    let area_u128 = u128::from(area);
    let eps_term = eps_fp2 * area_u128 * area_u128;
    let b_den = i128::from(area) * i128::from(FP_ONE_I64);

    let bx = strip.tx0 * TILE;
    let bx_end = (strip.tx1 * TILE).min(img_w);
    let bw = (bx_end - bx) as usize;
    let by = strip.ty0 * TILE;
    let by_end = (strip.ty1 * TILE).min(img_h);
    let bh = by_end - by;

    let in_w = bw + 4 * r as usize;
    let mid_w = bw + 2 * r as usize;

    let mut in_i = try_vec_zeroed::<u32>(in_w)?;
    let mut h_i = try_vec_zeroed::<u32>(mid_w)?;
    let mut h_ii = try_vec_zeroed::<u64>(mid_w)?;
    let mut ring_i = SumRingU32::new(win, mid_w)?;
    let mut ring_ii = SumRingU64::new(win, mid_w)?;

    let mut a_row = try_vec_zeroed::<i32>(mid_w)?;
    let mut b_row = try_vec_zeroed::<i32>(mid_w)?;
    let mut h_a = try_vec_zeroed::<i32>(bw)?;
    let mut h_b = try_vec_zeroed::<i32>(bw)?;
    let mut ring_a = SumRingI32::new(win, bw)?;
    let mut ring_b = SumRingI32::new(win, bw)?;

    let cols = (strip.tx1 - strip.tx0) as usize;
    let mut out_tiles: Vec<(u32, u32, Vec<u8>)> =
        Vec::with_capacity(cols * (strip.ty1 - strip.ty0) as usize);
    let mut cur_ty = strip.ty0;
    let mut cur_tile_bufs = alloc_tile_row(img_w, img_h, strip.tx0, strip.tx1, cur_ty, out_bpp)?;

    let total_in_rows = i64::from(bh) + 2 * i64::from(support);
    let y_start = i64::from(by) - i64::from(support);
    let mut cached_y: Option<u32> = None;
    let mut y_out = by;

    for i in 0..total_in_rows {
        let y_clamped = (y_start + i).clamp(0, i64::from(img_h) - 1) as u32;
        if cached_y != Some(y_clamped) {
            load_luma_row(src, y_clamped, bx, bw as u32, support, &mut in_i)?;
            box_sum_1d_u32(&in_i, &mut h_i, win);
            box_sum_1d_sq_u64(&in_i, &mut h_ii, win);
            cached_y = Some(y_clamped);
        }

        let si_opt = ring_i.push(&h_i);
        let sii_opt = ring_ii.push(&h_ii);
        if let (Some(s_i), Some(s_ii)) = (si_opt, sii_opt) {
            for x in 0..mid_w {
                let si = u128::from(s_i[x]);
                let sii = u128::from(s_ii[x]);
                // 厳密 2 次元和のためコーシー・シュワルツにより area*sii >= si*si が必ず成立
                let var_num = (area_u128 * sii).saturating_sub(si * si);
                let denom = var_num + eps_term;
                // 自己ガイドでは cov == var ≥ 0、a ∈ [0, 1)
                let a_fp = ((var_num * u128::from(FP_ONE) + denom / 2) / denom) as i32;
                let b_num = i128::from(s_i[x]) * i128::from(FP_ONE_I64)
                    - i128::from(a_fp) * i128::from(s_i[x]);
                let b_fp = round_div_i128(b_num, b_den) as i32;
                a_row[x] = a_fp;
                b_row[x] = b_fp;
            }
            box_sum_1d_i32(&a_row, &mut h_a, win);
            box_sum_1d_i32(&b_row, &mut h_b, win);
            let sa_opt = ring_a.push(&h_a);
            let sb_opt = ring_b.push(&h_b);
            if let (Some(sa), Some(sb)) = (sa_opt, sb_opt) {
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
                    area,
                    &mut cur_tile_bufs,
                    write_tile_row,
                )?;
                y_out += 1;
            }
        }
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
    F: Fn(u32, u32, u32, &[i64], &[i64], u64, &mut [u8]) -> Result<(), EngineError> + Sync + Send,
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
    F: Fn(u32, u32, u32, &[i64], &[i64], u64, &mut [u8]) -> Result<(), EngineError>,
{
    let (img_w, img_h) = (src.width(), src.height());
    let support = 2 * r_gf + r_dcp;
    let win = (2 * r_gf + 1) as usize;
    let w_dcp = (2 * r_dcp + 1) as usize;
    let area = (win as u64) * (win as u64);
    let area_u128 = u128::from(area);
    let area_i128 = i128::from(area);
    let eps_term = eps_fp2 * area_u128 * area_u128;
    let b_den = area_i128 * i128::from(FP_ONE_I64);

    let bx = strip.tx0 * TILE;
    let bx_end = (strip.tx1 * TILE).min(img_w);
    let bw = (bx_end - bx) as usize;
    let by = strip.ty0 * TILE;
    let by_end = (strip.ty1 * TILE).min(img_h);
    let bh = by_end - by;

    let in_w = bw + 4 * r_gf as usize;
    let mid_w = bw + 2 * r_gf as usize;
    let raw_w = in_w + 2 * r_dcp as usize;

    let mut raw_norm = try_vec_zeroed::<u32>(raw_w)?;
    let mut deque: Vec<(usize, u32)> = Vec::new();
    deque
        .try_reserve_exact(raw_w)
        .map_err(|_| EngineError::Limit("最小値デックの領域を確保できません".into()))?;
    let mut h_min = try_vec_zeroed::<u32>(in_w)?;
    let mut cur_guide = try_vec_zeroed::<u32>(in_w)?;
    let mut dark_row = try_vec_zeroed::<u32>(in_w)?;
    let mut p_row = try_vec_zeroed::<u32>(in_w)?;

    let delay_len = r_dcp as usize + 1;
    let mut guide_delay =
        try_vec_zeroed::<u32>(delay_len.checked_mul(in_w).ok_or_else(|| {
            EngineError::Internal("ガイド遅延リングの大きさが溢れました".into())
        })?)?;
    let mut vert_min = VertMinQueue::new(w_dcp, in_w)?;

    let mut h_i = try_vec_zeroed::<u32>(mid_w)?;
    let mut h_p = try_vec_zeroed::<u32>(mid_w)?;
    let mut h_ii = try_vec_zeroed::<u64>(mid_w)?;
    let mut h_ip = try_vec_zeroed::<u64>(mid_w)?;
    let mut ring_i = SumRingU32::new(win, mid_w)?;
    let mut ring_p = SumRingU32::new(win, mid_w)?;
    let mut ring_ii = SumRingU64::new(win, mid_w)?;
    let mut ring_ip = SumRingU64::new(win, mid_w)?;

    let mut a_row = try_vec_zeroed::<i32>(mid_w)?;
    let mut b_row = try_vec_zeroed::<i32>(mid_w)?;
    let mut h_a = try_vec_zeroed::<i32>(bw)?;
    let mut h_b = try_vec_zeroed::<i32>(bw)?;
    let mut ring_a = SumRingI32::new(win, bw)?;
    let mut ring_b = SumRingI32::new(win, bw)?;

    let cols = (strip.tx1 - strip.tx0) as usize;
    let mut out_tiles: Vec<(u32, u32, Vec<u8>)> =
        Vec::with_capacity(cols * (strip.ty1 - strip.ty0) as usize);
    let mut cur_ty = strip.ty0;
    let mut cur_tile_bufs = alloc_tile_row(img_w, img_h, strip.tx0, strip.tx1, cur_ty, out_bpp)?;

    let total_raw_rows = (i64::from(bh) + 2 * i64::from(support)) as usize;
    let y_start = i64::from(by) - i64::from(support);
    let mut cached_y: Option<u32> = None;
    let mut y_out = by;

    for k in 0..total_raw_rows {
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
                &mut raw_norm,
                &mut cur_guide,
            )?;
            min_pass_1d(&raw_norm, &mut h_min, w_dcp, &mut deque);
            cached_y = Some(y_clamped);
        }

        // 現在行のガイドを遅延リングのスロット `k % (r_dcp + 1)` へ記録する
        let write_slot = (k % delay_len) * in_w;
        guide_delay[write_slot..write_slot + in_w].copy_from_slice(&cur_guide);

        if !vert_min.push(&h_min, &mut dark_row) {
            continue;
        }
        // `dark_row` の中心行は `k - r_dcp` 番目の入力行
        let read_slot = ((k - r_dcp as usize) % delay_len) * in_w;
        let aligned_guide = &guide_delay[read_slot..read_slot + in_w];

        for (p_slot, &d) in p_row.iter_mut().zip(dark_row.iter()) {
            *p_slot = dark_to_p(d);
        }

        box_sum_1d_u32(aligned_guide, &mut h_i, win);
        box_sum_1d_u32(&p_row, &mut h_p, win);
        box_sum_1d_sq_u64(aligned_guide, &mut h_ii, win);
        box_sum_1d_prod_u64(aligned_guide, &p_row, &mut h_ip, win);

        let si_opt = ring_i.push(&h_i);
        let sp_opt = ring_p.push(&h_p);
        let sii_opt = ring_ii.push(&h_ii);
        let sip_opt = ring_ip.push(&h_ip);
        if let (Some(s_i), Some(s_p), Some(s_ii), Some(s_ip)) = (si_opt, sp_opt, sii_opt, sip_opt) {
            for x in 0..mid_w {
                let si = u128::from(s_i[x]);
                let sii = u128::from(s_ii[x]);
                let var_num = (area_u128 * sii).saturating_sub(si * si);
                let denom = (var_num + eps_term) as i128;
                let cov_num =
                    area_i128 * i128::from(s_ip[x]) - i128::from(s_i[x]) * i128::from(s_p[x]);
                let a_raw = round_div_i128(cov_num * i128::from(FP_ONE_I64), denom);
                let a_fp = a_raw.clamp(-i128::from(MAX_A_FP), i128::from(MAX_A_FP)) as i32;
                let b_num = i128::from(s_p[x]) * i128::from(FP_ONE_I64)
                    - i128::from(a_fp) * i128::from(s_i[x]);
                let b_fp = round_div_i128(b_num, b_den) as i32;
                a_row[x] = a_fp;
                b_row[x] = b_fp;
            }
            box_sum_1d_i32(&a_row, &mut h_a, win);
            box_sum_1d_i32(&b_row, &mut h_b, win);
            let sa_opt = ring_a.push(&h_a);
            let sb_opt = ring_b.push(&h_b);
            if let (Some(sa), Some(sb)) = (sa_opt, sb_opt) {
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
                    area,
                    &mut cur_tile_bufs,
                    write_tile_row,
                )?;
                y_out += 1;
            }
        }
    }

    for (ci, buf) in cur_tile_bufs.into_iter().enumerate() {
        out_tiles.push((strip.tx0 + ci as u32, cur_ty, buf));
    }
    Ok(out_tiles)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::determinism::rng;
    use rand_chacha::rand_core::Rng;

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
            |_tx, _ty, _y, sa, sb, area, dst| {
                for ((&sa_v, &sb_v), d) in sa.iter().zip(sb.iter()).zip(dst.iter_mut()) {
                    let q = eval_guided(sa_v, sb_v, want_fp, area);
                    assert_eq!(q, want_fp);
                    *d = 137;
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(out, px);
    }
}
