//! ガウスぼかしとアンシャープマスクで共有する分離ぼかしカーネル（docs/editing.md §19.4）。
//!
//! - 内部表現は乗算済みの固定小数 `u32`（`SCALE = 2^24`）。和は `u64` で取り、足す順によらず一致する。
//! - `σ ≥ 2.0`：W3C Filter Effects の `feGaussianBlur`（3 回ボックスぼかし：横 3 回・縦 3 回）。
//! - `0 < σ < 2.0`：本物の分離ガウスカーネル（半径 `⌈3σ⌉`、重み和 `2^16`：横 1 回・縦 1 回）。
//! - 画像の外は入力のレベルで端の画素を延長し、ボックスぼかしの 3 回も延長した値へそのまま適用する（偶数の `d` の半画素寄せが
//!   端でも打ち消し、`σ = 2.0` の境で本物のガウスと連続し、窓・バンドの分け方に一切依らない）。
//! - 縦方向はリングバッファの流し処理で、画像全体の作業平面を持たない（最大半径 σ=250 でも 1 処理あたり 12 MiB 以下）。

use std::sync::OnceLock;

use crate::determinism::par_blocks;
use crate::error::EngineError;
use crate::imaging::linear;
use crate::imaging::pixels::{channel_max, is_16, is_gray};
use crate::imaging::resample::smooth_format;
use crate::math;
use crate::monitor::Monitor;
use crate::op::Work;
use crate::render::region::{Reach, Tiles};
use crate::shape::Shape;
use crate::value::{PixelFormat, Raster, TILE};

/// 固定小数の倍率（2^24）。
pub const SCALE: u32 = 1 << 24;
/// 固定小数の倍率（f64）。
pub const SCALE_F64: f64 = 16_777_216.0;
/// `1 / 2^24`（2 の冪なので乗算と除算が IEEE 754 でビット一致する）。
pub const INV_SCALE_F64: f64 = 1.0 / SCALE_F64;

/// 1 タイルごとから縦帯（最大 2 タイル列）へ切り替える実支持半径の境。
pub(crate) const STRIP_THRESHOLD_R: u32 = 64;
/// 縦帯の最大幅（タイル列の数：2 列 = 最大 512 px）。
pub(crate) const STRIP_TILE_COLS: u32 = 2;

/// 固定小数へ変換する空間。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlurSpace {
    /// 線形光の乗算済み（`filter.gaussian_blur`）。
    Linear,
    /// 符号化された値の乗算済み（`filter.unsharp_mask`）。
    Encoded,
}

/// 半径 σ から決まる 1 次元ぼかしの計画。
#[derive(Debug, Clone, Copy)]
pub enum BlurPlan {
    /// `σ ≥ 2.0`：3 回のボックスぼかし。
    Box3 {
        /// 各パスの `(左半径, 右半径)`。幅は `l + r + 1`。
        passes: [(u32, u32); 3],
        /// 実支持半径（奇数 `d` は `3(d-1)/2`、偶数 `d` は `3d/2 - 1`）。
        support: u32,
        /// `Reach::Neighborhood` 用の保守的半径 `⌈3d/2⌉`。
        reach: u32,
    },
    /// `0 < σ < 2.0`：本物のガウスカーネル（和 `2^16`）。
    Gaussian {
        /// 半径 `r = ⌈3σ⌉`（`1..=6`）。
        radius: u32,
        /// 重み `w[0..=r]`（`w[0] + 2·Σ_{k=1..=r} w[k] == 65_536`）。
        weights: [u32; 7],
    },
}

impl BlurPlan {
    /// 半径 σ（px）から計画を作る。`σ ≤ 0` または非有限なら `None`（恒等）。
    pub fn new(sigma: f64) -> Option<Self> {
        if !sigma.is_finite() || sigma <= 0.0 {
            return None;
        }
        if sigma >= 2.0 {
            let factor = 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0;
            let d = ((sigma * factor + 0.5).floor() as u32).max(1);
            let (passes, support) = if d % 2 == 1 {
                let h = (d - 1) / 2;
                ([(h, h), (h, h), (h, h)], 3 * h)
            } else {
                let h = d / 2;
                ([(h, h - 1), (h - 1, h), (h, h)], 3 * h - 1)
            };
            let reach = (3 * d).div_ceil(2);
            Some(Self::Box3 {
                passes,
                support,
                reach,
            })
        } else {
            let r = ((3.0 * sigma).ceil() as u32).clamp(1, 6);
            let denom = 2.0 * sigma * sigma;
            let mut raw = [0.0f64; 7];
            raw[0] = 1.0;
            let mut side_raw = 0.0f64;
            if denom > 0.0 {
                let inv_2s2 = 1.0 / denom;
                for (k, slot) in raw.iter_mut().enumerate().take(r as usize + 1).skip(1) {
                    let kf = k as f64;
                    let w = math::exp(-(kf * kf) * inv_2s2);
                    *slot = w;
                    side_raw += w;
                }
            }
            let total = raw[0] + 2.0 * side_raw;
            let mut weights = [0u32; 7];
            let mut side_sum = 0u32;
            for k in 1..=r as usize {
                let wk = (raw[k] / total * 65_536.0 + 0.5).floor() as u32;
                weights[k] = wk;
                side_sum += wk;
            }
            weights[0] = 65_536u32.saturating_sub(2 * side_sum);
            Some(Self::Gaussian { radius: r, weights })
        }
    }

    /// 実際に参照する最大半径（入力拡張幅）。
    pub fn support(&self) -> u32 {
        match *self {
            Self::Box3 { support, .. } => support,
            Self::Gaussian { radius, .. } => radius,
        }
    }

    /// `Reach::Neighborhood` 用の保守的な半径。
    pub fn reach_radius(&self) -> u32 {
        match *self {
            Self::Box3 { reach, .. } => reach,
            Self::Gaussian { radius, .. } => radius,
        }
    }

    /// 縦方向のリングに確保する行数の合計。
    fn ring_rows(&self) -> u64 {
        match *self {
            Self::Box3 { passes, .. } => passes
                .iter()
                .map(|(l, r)| u64::from(*l) + u64::from(*r) + 1)
                .sum(),
            Self::Gaussian { radius, .. } => u64::from(radius) * 2 + 1,
        }
    }

    /// 縦方向の和バッファ（`u64`）の本数。
    fn sum_rows(&self) -> u64 {
        match *self {
            Self::Box3 { .. } => 3,
            Self::Gaussian { .. } => 0,
        }
    }
}

/// 半径 σ から `Reach` を返す（`σ ≤ 0` は `Same`）。
pub fn blur_reach(sigma: f64) -> Reach {
    match BlurPlan::new(sigma) {
        None => Reach::Same,
        Some(plan) => {
            let r = plan.reach_radius();
            Reach::Neighborhood { rx: r, ry: r }
        }
    }
}

/// ぼかしの作業領域の見積もり（`Op::work_bytes` 用）。
pub fn blur_work_bytes(sigma: f64, inputs: &[Shape], out: &Shape) -> Work {
    let Some(plan) = BlurPlan::new(sigma) else {
        return Work::ZERO;
    };
    let (Some(input), Some(out)) = (
        inputs.first().and_then(|s| s.frame_image().or(Some(*s))),
        out.frame_image().or(Some(*out)),
    ) else {
        return Work::ZERO;
    };
    let (Shape::Image { w, .. }, Shape::Image { fmt: out_fmt, .. }) = (input, out) else {
        return Work::ZERO;
    };
    let w_max = w.max();
    if w_max == 0 {
        return Work::ZERO;
    }
    let ch = internal_channels(out_fmt) as u64;
    let support = u64::from(plan.support());
    let bw_cap = if plan.support() > STRIP_THRESHOLD_R {
        u64::from(TILE * STRIP_TILE_COLS)
    } else {
        u64::from(TILE)
    };
    let bw = w_max.min(bw_cap);
    let stride = bw.saturating_mul(ch);
    let ring_bytes = plan.ring_rows().saturating_mul(stride).saturating_mul(4);
    let sums_bytes = plan.sum_rows().saturating_mul(stride).saturating_mul(8);
    let h_win = bw.saturating_add(support.saturating_mul(2));
    let hbuf_bytes = 2u64
        .saturating_mul(h_win)
        .saturating_mul(ch)
        .saturating_mul(4);
    // 水平キャッシュ行 + リング間の中継行（最大 4 本）
    let scratch_bytes = 4u64.saturating_mul(stride).saturating_mul(4);
    let per_task = ring_bytes
        .saturating_add(sums_bytes)
        .saturating_add(hbuf_bytes)
        .saturating_add(scratch_bytes);
    Work {
        shared: 0,
        per_task,
    }
}

/// 出力形式に対する内部固定小数チャンネル数（非アルファは色のみ、アルファ付きは色＋α）。
pub fn internal_channels(out_fmt: PixelFormat) -> usize {
    let colors = if is_gray(out_fmt) { 1 } else { 3 };
    if out_fmt.has_alpha() {
        colors + 1
    } else {
        colors
    }
}

/// 不透明画素の線形光 → `2^24` 固定小数の変換表（8 / 16 ビット）。
fn linear_u24(sixteen: bool) -> &'static [u32] {
    static L8: OnceLock<Vec<u32>> = OnceLock::new();
    static L16: OnceLock<Vec<u32>> = OnceLock::new();
    let build = |six: bool| {
        linear::tables(six)
            .dec
            .iter()
            .map(|&l| (f64::from(l) * SCALE_F64 + 0.5) as u32)
            .collect()
    };
    if sixteen {
        L16.get_or_init(|| build(true))
    } else {
        L8.get_or_init(|| build(false))
    }
}

/// 符号化値（またはアルファ） → `2^24` 固定小数の変換表（8 / 16 ビット）。
fn encoded_u24(sixteen: bool) -> &'static [u32] {
    static E8: OnceLock<Vec<u32>> = OnceLock::new();
    static E16: OnceLock<Vec<u32>> = OnceLock::new();
    let build = |max: u64| {
        (0..=max)
            .map(|c| (((c << 24) + max / 2) / max) as u32)
            .collect()
    };
    if sixteen {
        E16.get_or_init(|| build(65_535))
    } else {
        E8.get_or_init(|| build(255))
    }
}

/// 失敗時に `Limit` を返す 0 埋め確保。
pub(crate) fn try_vec_zeroed<T: Copy + Default>(len: usize) -> Result<Vec<T>, EngineError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| {
        EngineError::Limit(format!(
            "{} バイトを確保できません",
            len.saturating_mul(std::mem::size_of::<T>())
        ))
    })?;
    v.resize(len, T::default());
    Ok(v)
}

/// `x / width` を厳密一致で求めるための乗算逆数（`x * (width - 1) < 2^64` の範囲で完全一致）。
#[inline]
fn div_recip(width: u64) -> u128 {
    (1u128 << 64).div_ceil(u128::from(width))
}

/// 1 パス分の縦方向スライディングボックスぼかしリング。
struct BoxRing {
    width: usize,
    stride: usize,
    ring: Vec<u32>,
    sums: Vec<u64>,
    head: usize,
    filled: usize,
    recip: u128,
    half: u64,
}

impl BoxRing {
    fn new(width: u32, stride: usize) -> Result<Self, EngineError> {
        let w = width as usize;
        let ring_len = w
            .checked_mul(stride)
            .ok_or_else(|| EngineError::Internal("ぼかしリングの大きさが溢れました".into()))?;
        let ring = try_vec_zeroed::<u32>(ring_len)?;
        let sums = try_vec_zeroed::<u64>(stride)?;
        Ok(Self {
            width: w,
            stride,
            ring,
            sums,
            head: 0,
            filled: 0,
            recip: div_recip(u64::from(width)),
            half: u64::from(width / 2),
        })
    }

    /// 1 行を投入し、窓が満ちたら `out` に出力を書いて `true` を返す。
    #[inline]
    fn push(&mut self, row: &[u32], out: &mut [u32]) -> bool {
        let stride = self.stride;
        let recip = self.recip;
        let half = self.half;
        if self.filled < self.width {
            let start = self.filled * stride;
            let slot = &mut self.ring[start..start + stride];
            slot.copy_from_slice(row);
            for (s, &v) in self.sums.iter_mut().zip(row.iter()) {
                *s += u64::from(v);
            }
            self.filled += 1;
            if self.filled == self.width {
                for (o, &s) in out.iter_mut().zip(self.sums.iter()) {
                    *o = ((u128::from(s + half) * recip) >> 64) as u32;
                }
                self.head = 0;
                return true;
            }
            return false;
        }
        let start = self.head * stride;
        let slot = &mut self.ring[start..start + stride];
        for (((s, slot_v), &new_v), o) in self
            .sums
            .iter_mut()
            .zip(slot.iter_mut())
            .zip(row.iter())
            .zip(out.iter_mut())
        {
            let old_v = *slot_v;
            *slot_v = new_v;
            let next = *s + u64::from(new_v) - u64::from(old_v);
            *s = next;
            *o = ((u128::from(next + half) * recip) >> 64) as u32;
        }
        self.head += 1;
        if self.head == self.width {
            self.head = 0;
        }
        true
    }
}

/// 縦方向の分離ガウスカーネルリング（`σ < 2.0`、`r ∈ 1..=6`）。
struct GaussianRing {
    radius: usize,
    width: usize,
    stride: usize,
    weights: [u32; 7],
    ring: Vec<u32>,
    head: usize,
    filled: usize,
}

impl GaussianRing {
    fn new(radius: u32, weights: [u32; 7], stride: usize) -> Result<Self, EngineError> {
        let r = radius as usize;
        let width = 2 * r + 1;
        let ring_len = width
            .checked_mul(stride)
            .ok_or_else(|| EngineError::Internal("ガウスリングの大きさが溢れました".into()))?;
        let ring = try_vec_zeroed::<u32>(ring_len)?;
        Ok(Self {
            radius: r,
            width,
            stride,
            weights,
            ring,
            head: 0,
            filled: 0,
        })
    }

    #[inline]
    fn push(&mut self, row: &[u32], out: &mut [u32]) -> bool {
        let stride = self.stride;
        if self.filled < self.width {
            let start = self.filled * stride;
            self.ring[start..start + stride].copy_from_slice(row);
            self.filled += 1;
            if self.filled == self.width {
                self.head = 0;
                self.emit(out);
                return true;
            }
            return false;
        }
        let start = self.head * stride;
        self.ring[start..start + stride].copy_from_slice(row);
        self.head += 1;
        if self.head == self.width {
            self.head = 0;
        }
        self.emit(out);
        true
    }

    #[inline]
    fn emit(&self, out: &mut [u32]) {
        let w = self.width;
        let stride = self.stride;
        let center_slot = (self.head + self.radius) % w;
        let center = &self.ring[center_slot * stride..(center_slot + 1) * stride];
        let w0 = u64::from(self.weights[0]);
        let r = self.radius;
        // 対称タップを順に足す（r ≤ 6）
        let mut pairs: [(&[u32], &[u32], u64); 6] = [(&[], &[], 0); 6];
        for (idx, pair) in pairs.iter_mut().enumerate().take(r) {
            let d = idx + 1;
            let lo = (center_slot + w - d) % w;
            let hi = (center_slot + d) % w;
            *pair = (
                &self.ring[lo * stride..(lo + 1) * stride],
                &self.ring[hi * stride..(hi + 1) * stride],
                u64::from(self.weights[d]),
            );
        }
        for (k, o) in out.iter_mut().enumerate() {
            let mut sum = w0 * u64::from(center[k]);
            for &(lo, hi, wk) in pairs.iter().take(r) {
                sum += wk * (u64::from(lo[k]) + u64::from(hi[k]));
            }
            *o = ((sum + (1 << 15)) >> 16) as u32;
        }
    }
}

/// 1 次元水平ボックスぼかし 1 パス（`src` 長 `in_n * CH` → `dst` 長 `(in_n - (width - 1)) * CH`）。
#[inline]
fn box_pass_1d<const CH: usize>(src: &[u32], dst: &mut [u32], in_n: usize, width: usize) {
    let out_n = in_n - (width - 1);
    let recip = div_recip(width as u64);
    let half = (width / 2) as u64;
    let mut sum = [0u64; CH];
    for i in 0..width {
        let base = i * CH;
        for c in 0..CH {
            sum[c] += u64::from(src[base + c]);
        }
    }
    for c in 0..CH {
        dst[c] = ((u128::from(sum[c] + half) * recip) >> 64) as u32;
    }
    for j in 1..out_n {
        let leave = (j - 1) * CH;
        let enter = (j + width - 1) * CH;
        let out = j * CH;
        for c in 0..CH {
            let s = sum[c] + u64::from(src[enter + c]) - u64::from(src[leave + c]);
            sum[c] = s;
            dst[out + c] = ((u128::from(s + half) * recip) >> 64) as u32;
        }
    }
}

/// 1 次元水平ガウスカーネル畳み込み（`src` 長 `(out_n + 2*r) * CH` → `dst` 長 `out_n * CH`）。
#[inline]
fn gauss_pass_1d<const CH: usize>(
    src: &[u32],
    dst: &mut [u32],
    out_n: usize,
    r: usize,
    weights: &[u32; 7],
) {
    let w0 = u64::from(weights[0]);
    for j in 0..out_n {
        let center = (j + r) * CH;
        let out = j * CH;
        let mut sum = [0u64; CH];
        for c in 0..CH {
            sum[c] = w0 * u64::from(src[center + c]);
        }
        for (d, &w) in weights.iter().enumerate().take(r + 1).skip(1) {
            let wk = u64::from(w);
            let lo = (j + r - d) * CH;
            let hi = (j + r + d) * CH;
            for c in 0..CH {
                sum[c] += wk * (u64::from(src[lo + c]) + u64::from(src[hi + c]));
            }
        }
        for c in 0..CH {
            dst[out + c] = ((sum[c] + (1 << 15)) >> 16) as u32;
        }
    }
}

/// 1 行分の水平ぼかしを実行し、`out`（長さ `out_n * ch`）へ書く。
fn blur_h_row(
    plan: &BlurPlan,
    ch: usize,
    out_n: usize,
    buf_a: &mut [u32],
    buf_b: &mut [u32],
    out: &mut [u32],
) {
    match *plan {
        BlurPlan::Box3 {
            passes, support, ..
        } => {
            let w1 = (passes[0].0 + passes[0].1 + 1) as usize;
            let w2 = (passes[1].0 + passes[1].1 + 1) as usize;
            let w3 = (passes[2].0 + passes[2].1 + 1) as usize;
            let n0 = out_n + 2 * support as usize;
            let n1 = n0 - (w1 - 1);
            let n2 = n1 - (w2 - 1);
            macro_rules! run_box {
                ($c:expr) => {{
                    box_pass_1d::<$c>(buf_a, buf_b, n0, w1);
                    box_pass_1d::<$c>(buf_b, buf_a, n1, w2);
                    box_pass_1d::<$c>(buf_a, out, n2, w3);
                }};
            }
            match ch {
                1 => run_box!(1),
                2 => run_box!(2),
                3 => run_box!(3),
                _ => run_box!(4),
            }
        }
        BlurPlan::Gaussian { radius, weights } => {
            let r = radius as usize;
            match ch {
                1 => gauss_pass_1d::<1>(buf_a, out, out_n, r, &weights),
                2 => gauss_pass_1d::<2>(buf_a, out, out_n, r, &weights),
                3 => gauss_pass_1d::<3>(buf_a, out, out_n, r, &weights),
                _ => gauss_pass_1d::<4>(buf_a, out, out_n, r, &weights),
            }
        }
    }
}

/// 1 行の入力画素を `[bx - support, bx + bw + support)` 分読み（端は延長）、固定小数 `u32` へ変換して `dst` に詰める。
#[allow(clippy::too_many_arguments)]
fn load_h_row(
    src: &Raster,
    y: u32,
    bx: u32,
    bw: u32,
    support: u32,
    space: BlurSpace,
    ch: usize,
    dst: &mut [u32],
) -> Result<(), EngineError> {
    let img_w = src.width();
    let fmt = src.format();
    let six = is_16(fmt);
    let bpp = fmt.bytes_per_pixel();
    let pal = src.palette().map(|p| p.colors.as_slice());
    let dec = linear::tables(six).dec.as_slice();
    let dec_u24 = linear_u24(six);
    let enc_u24 = encoded_u24(six);
    let max_u32 = channel_max(fmt);
    let max_f64 = f64::from(max_u32);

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
        let out = &mut dst[dst_px * ch..(dst_px + seg_px) * ch];
        decode_segment(
            fmt, pal, space, dec, dec_u24, enc_u24, max_u32, max_f64, raw, out,
        )?;
        x = seg_end;
        dst_px += seg_px;
    }

    // 左端の延長
    if left_pad > 0 {
        let first_off = left_pad * ch;
        let mut first = [0u32; 4];
        first[..ch].copy_from_slice(&dst[first_off..first_off + ch]);
        for px in 0..left_pad {
            dst[px * ch..px * ch + ch].copy_from_slice(&first[..ch]);
        }
    }
    // 右端の延長
    let right_start = left_pad + real_n;
    if right_start < win_w {
        let last_off = (right_start - 1) * ch;
        let mut last = [0u32; 4];
        last[..ch].copy_from_slice(&dst[last_off..last_off + ch]);
        for px in right_start..win_w {
            dst[px * ch..px * ch + ch].copy_from_slice(&last[..ch]);
        }
    }
    Ok(())
}

/// 連続した生バイト列の画素を固定小数 `u32` へ変換する。
#[allow(clippy::too_many_arguments)]
fn decode_segment(
    fmt: PixelFormat,
    pal: Option<&[[u8; 4]]>,
    space: BlurSpace,
    dec: &[f32],
    dec_u24: &[u32],
    enc_u24: &[u32],
    max_u32: u32,
    max_f64: f64,
    raw: &[u8],
    out: &mut [u32],
) -> Result<(), EngineError> {
    let lut = match space {
        BlurSpace::Linear => dec_u24,
        BlurSpace::Encoded => enc_u24,
    };
    let premul_ch = |c: usize, a_f: f64| -> u32 {
        match space {
            BlurSpace::Linear => (f64::from(dec[c]) * a_f * SCALE_F64 + 0.5) as u32,
            BlurSpace::Encoded => ((c as f64 / max_f64) * a_f * SCALE_F64 + 0.5) as u32,
        }
    };
    match fmt {
        PixelFormat::Gray8 => {
            for (&p, o) in raw.iter().zip(out.iter_mut()) {
                *o = lut[usize::from(p)];
            }
        }
        PixelFormat::Rgb8 => {
            for (p, o) in raw
                .as_chunks::<3>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<3>().0)
            {
                o[0] = lut[usize::from(p[0])];
                o[1] = lut[usize::from(p[1])];
                o[2] = lut[usize::from(p[2])];
            }
        }
        PixelFormat::GrayA8 => {
            for (p, o) in raw
                .as_chunks::<2>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<2>().0)
            {
                let a = u32::from(p[1]);
                if a == 0 {
                    o[0] = 0;
                    o[1] = 0;
                } else if a == max_u32 {
                    o[0] = lut[usize::from(p[0])];
                    o[1] = SCALE;
                } else {
                    let a_f = f64::from(a) / max_f64;
                    o[0] = premul_ch(usize::from(p[0]), a_f);
                    o[1] = enc_u24[a as usize];
                }
            }
        }
        PixelFormat::Rgba8 => {
            for (p, o) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<4>().0)
            {
                let a = u32::from(p[3]);
                if a == 0 {
                    o.fill(0);
                } else if a == max_u32 {
                    o[0] = lut[usize::from(p[0])];
                    o[1] = lut[usize::from(p[1])];
                    o[2] = lut[usize::from(p[2])];
                    o[3] = SCALE;
                } else {
                    let a_f = f64::from(a) / max_f64;
                    o[0] = premul_ch(usize::from(p[0]), a_f);
                    o[1] = premul_ch(usize::from(p[1]), a_f);
                    o[2] = premul_ch(usize::from(p[2]), a_f);
                    o[3] = enc_u24[a as usize];
                }
            }
        }
        PixelFormat::Gray16 => {
            for (p, o) in raw.as_chunks::<2>().0.iter().zip(out.iter_mut()) {
                let v = usize::from(u16::from_le_bytes([p[0], p[1]]));
                *o = lut[v];
            }
        }
        PixelFormat::Rgb16 => {
            for (p, o) in raw
                .as_chunks::<6>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<3>().0)
            {
                o[0] = lut[usize::from(u16::from_le_bytes([p[0], p[1]]))];
                o[1] = lut[usize::from(u16::from_le_bytes([p[2], p[3]]))];
                o[2] = lut[usize::from(u16::from_le_bytes([p[4], p[5]]))];
            }
        }
        PixelFormat::GrayA16 => {
            for (p, o) in raw
                .as_chunks::<4>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<2>().0)
            {
                let c = usize::from(u16::from_le_bytes([p[0], p[1]]));
                let a = u32::from(u16::from_le_bytes([p[2], p[3]]));
                if a == 0 {
                    o[0] = 0;
                    o[1] = 0;
                } else if a == max_u32 {
                    o[0] = lut[c];
                    o[1] = SCALE;
                } else {
                    let a_f = f64::from(a) / max_f64;
                    o[0] = premul_ch(c, a_f);
                    o[1] = enc_u24[a as usize];
                }
            }
        }
        PixelFormat::Rgba16 => {
            for (p, o) in raw
                .as_chunks::<8>()
                .0
                .iter()
                .zip(out.as_chunks_mut::<4>().0)
            {
                let a = u32::from(u16::from_le_bytes([p[6], p[7]]));
                if a == 0 {
                    o.fill(0);
                } else if a == max_u32 {
                    o[0] = lut[usize::from(u16::from_le_bytes([p[0], p[1]]))];
                    o[1] = lut[usize::from(u16::from_le_bytes([p[2], p[3]]))];
                    o[2] = lut[usize::from(u16::from_le_bytes([p[4], p[5]]))];
                    o[3] = SCALE;
                } else {
                    let a_f = f64::from(a) / max_f64;
                    o[0] = premul_ch(usize::from(u16::from_le_bytes([p[0], p[1]])), a_f);
                    o[1] = premul_ch(usize::from(u16::from_le_bytes([p[2], p[3]])), a_f);
                    o[2] = premul_ch(usize::from(u16::from_le_bytes([p[4], p[5]])), a_f);
                    o[3] = enc_u24[a as usize];
                }
            }
        }
        PixelFormat::Indexed8 => {
            let colors = pal.ok_or_else(|| EngineError::Internal("パレットがありません".into()))?;
            for (&idx, o) in raw.iter().zip(out.as_chunks_mut::<4>().0) {
                let c = colors.get(usize::from(idx)).ok_or_else(|| {
                    EngineError::Internal("パレットにない番号の画素があります".into())
                })?;
                let a = u32::from(c[3]);
                if a == 0 {
                    o.fill(0);
                } else if a == 255 {
                    o[0] = lut[usize::from(c[0])];
                    o[1] = lut[usize::from(c[1])];
                    o[2] = lut[usize::from(c[2])];
                    o[3] = SCALE;
                } else {
                    let a_f = f64::from(a) / 255.0;
                    o[0] = premul_ch(usize::from(c[0]), a_f);
                    o[1] = premul_ch(usize::from(c[1]), a_f);
                    o[2] = premul_ch(usize::from(c[2]), a_f);
                    o[3] = enc_u24[a as usize];
                }
            }
        }
    }
    Ok(())
}

/// 処理する連続タイル矩形（すべての含まれるタイルが要求対象）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Strip {
    pub(crate) tx0: u32,
    pub(crate) tx1: u32,
    pub(crate) ty0: u32,
    pub(crate) ty1: u32,
}

/// 要求されたタイル集合を、未要求タイルを 1 つも含まない縦帯へ分割する。
pub(crate) fn build_strips(
    tx_n: u32,
    ty_n: u32,
    support: u32,
    pick: Option<&Tiles>,
) -> Result<Vec<Strip>, EngineError> {
    let mut strips = Vec::new();
    if support <= STRIP_THRESHOLD_R {
        match pick {
            None => {
                let cap = tx_n as usize * ty_n as usize;
                strips.try_reserve_exact(cap).map_err(|_| {
                    EngineError::Limit(format!("{cap} タイル分の領域を確保できません"))
                })?;
                for ty in 0..ty_n {
                    for tx in 0..tx_n {
                        strips.push(Strip {
                            tx0: tx,
                            tx1: tx + 1,
                            ty0: ty,
                            ty1: ty + 1,
                        });
                    }
                }
            }
            Some(tiles) => {
                for (tx, ty) in tiles.iter() {
                    strips.push(Strip {
                        tx0: tx,
                        tx1: tx + 1,
                        ty0: ty,
                        ty1: ty + 1,
                    });
                }
            }
        }
        return Ok(strips);
    }

    // 大半径：最大 2 タイル列 × 連続タイル行の縦帯にまとめる
    let mut tx = 0;
    while tx < tx_n {
        let tx_end = (tx + STRIP_TILE_COLS).min(tx_n);
        match pick {
            None => {
                strips.push(Strip {
                    tx0: tx,
                    tx1: tx_end,
                    ty0: 0,
                    ty1: ty_n,
                });
            }
            Some(tiles) => {
                // 各行の要求パターン（bit 0 = tx, bit 1 = tx+1）が同じ連続区間を 1 つのバンドにする
                let mut ty = 0;
                while ty < ty_n {
                    let mask = |r: u32| -> u8 {
                        let m0 = u8::from(tiles.contains(tx, r));
                        let m1 = u8::from(tx + 1 < tx_end && tiles.contains(tx + 1, r));
                        m0 | (m1 << 1)
                    };
                    let m = mask(ty);
                    if m == 0 {
                        ty += 1;
                        continue;
                    }
                    let ty0 = ty;
                    ty += 1;
                    while ty < ty_n && mask(ty) == m {
                        ty += 1;
                    }
                    let (s_tx0, s_tx1) = match m {
                        0b01 => (tx, tx + 1),
                        0b10 => (tx + 1, tx + 2),
                        _ => (tx, tx_end),
                    };
                    strips.push(Strip {
                        tx0: s_tx0,
                        tx1: s_tx1,
                        ty0,
                        ty1: ty,
                    });
                }
            }
        }
        tx = tx_end;
    }
    Ok(strips)
}

/// 縦帯ごとに分離ぼかしを実行し、出力行ごとに `write_tile_row(tx, ty, y_global, blurred_slice, dst_row_bytes)` を呼んで
/// 出力の [`Raster`] を組み立てる。
pub fn apply_blur<F>(
    src: &Raster,
    plan: &BlurPlan,
    space: BlurSpace,
    mon: &dyn Monitor,
    pick: Option<(&Tiles, Option<&Raster>)>,
    write_tile_row: F,
) -> Result<Raster, EngineError>
where
    F: Fn(u32, u32, u32, &[u32], &mut [u8]) -> Result<(), EngineError> + Sync + Send,
{
    let (w, h) = (src.width(), src.height());
    let out_fmt = smooth_format(src.format());
    let out_bpp = out_fmt.bytes_per_pixel();
    let ch = internal_channels(out_fmt);
    let support = plan.support();
    let (tx_n, ty_n) = (src.tiles_x(), src.tiles_y());

    // `Raster::from_tiles_picked` と同じく、計算前にタイルの格子と前の値の形を確認する
    let (pick_tiles, base) = match pick {
        None => (None, None),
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
            (Some(t), b)
        }
    };
    let strips = build_strips(tx_n, ty_n, support, pick_tiles)?;
    if mon.canceled() {
        return Err(EngineError::Canceled);
    }
    if strips.is_empty() {
        return Raster::from_ready_tiles(w, h, out_fmt, None, base, Vec::new());
    }

    let parts = par_blocks(strips.len(), mon, |si| {
        let strip = strips[si];
        run_strip(src, strip, plan, space, ch, out_bpp, mon, &write_tile_row)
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

/// 1 つの縦帯（`strip.tx0..strip.tx1` × `strip.ty0..strip.ty1`）を流し処理してタイル群を返す。
#[allow(clippy::too_many_arguments)]
fn run_strip<F>(
    src: &Raster,
    strip: Strip,
    plan: &BlurPlan,
    space: BlurSpace,
    ch: usize,
    out_bpp: usize,
    mon: &dyn Monitor,
    write_tile_row: &F,
) -> Result<Vec<(u32, u32, Vec<u8>)>, EngineError>
where
    F: Fn(u32, u32, u32, &[u32], &mut [u8]) -> Result<(), EngineError>,
{
    let (img_w, img_h) = (src.width(), src.height());
    let support = plan.support();
    let bx = strip.tx0 * TILE;
    let bx_end = (strip.tx1 * TILE).min(img_w);
    let bw = bx_end - bx;
    let by = strip.ty0 * TILE;
    let by_end = (strip.ty1 * TILE).min(img_h);
    let bh = by_end - by;
    let stride = bw as usize * ch;
    let win_w = bw as usize + 2 * support as usize;

    let mut h_a = try_vec_zeroed::<u32>(win_w * ch)?;
    let mut h_b = try_vec_zeroed::<u32>(win_w * ch)?;
    let mut h_out = try_vec_zeroed::<u32>(stride)?;

    let cols = (strip.tx1 - strip.tx0) as usize;
    let mut out_tiles: Vec<(u32, u32, Vec<u8>)> =
        Vec::with_capacity(cols * (strip.ty1 - strip.ty0) as usize);

    // 現在組み立て中のタイル行（最大 2 タイル）
    let mut cur_ty = strip.ty0;
    let mut cur_tile_bufs = alloc_tile_row(img_w, img_h, strip.tx0, strip.tx1, cur_ty, out_bpp)?;

    // 1 行だけの画像は縦ぼかしが厳密に恒等なのでリングを確保しない
    if img_h == 1 {
        load_h_row(src, 0, bx, bw, support, space, ch, &mut h_a)?;
        blur_h_row(plan, ch, bw as usize, &mut h_a, &mut h_b, &mut h_out);
        emit_output_row(
            src,
            strip,
            cur_ty,
            0,
            ch,
            out_bpp,
            &h_out,
            &mut cur_tile_bufs,
            write_tile_row,
        )?;
        for (ci, buf) in cur_tile_bufs.into_iter().enumerate() {
            out_tiles.push((strip.tx0 + ci as u32, cur_ty, buf));
        }
        return Ok(out_tiles);
    }

    // 縦方向の流しリングを準備
    struct Box3Pipe {
        r1: BoxRing,
        r2: BoxRing,
        r3: BoxRing,
        t1: Vec<u32>,
        t2: Vec<u32>,
        t3: Vec<u32>,
    }

    enum VertPipe {
        Box3(Box<Box3Pipe>),
        Gaussian { r: GaussianRing, t: Vec<u32> },
    }

    let mut pipe = match *plan {
        BlurPlan::Box3 { passes, .. } => VertPipe::Box3(Box::new(Box3Pipe {
            r1: BoxRing::new(passes[0].0 + passes[0].1 + 1, stride)?,
            r2: BoxRing::new(passes[1].0 + passes[1].1 + 1, stride)?,
            r3: BoxRing::new(passes[2].0 + passes[2].1 + 1, stride)?,
            t1: try_vec_zeroed::<u32>(stride)?,
            t2: try_vec_zeroed::<u32>(stride)?,
            t3: try_vec_zeroed::<u32>(stride)?,
        })),
        BlurPlan::Gaussian { radius, weights } => VertPipe::Gaussian {
            r: GaussianRing::new(radius, weights, stride)?,
            t: try_vec_zeroed::<u32>(stride)?,
        },
    };

    let total_in_rows = i64::from(bh) + 2 * i64::from(support);
    let y_start = i64::from(by) - i64::from(support);
    let mut cached_y: Option<u32> = None;
    let mut y_out = by;

    for i in 0..total_in_rows {
        let y_clamped = (y_start + i).clamp(0, i64::from(img_h) - 1) as u32;
        if cached_y != Some(y_clamped) {
            load_h_row(src, y_clamped, bx, bw, support, space, ch, &mut h_a)?;
            blur_h_row(plan, ch, bw as usize, &mut h_a, &mut h_b, &mut h_out);
            cached_y = Some(y_clamped);
        }

        let ready_row: Option<&[u32]> = match &mut pipe {
            VertPipe::Box3(bp) => {
                if bp.r1.push(&h_out, &mut bp.t1)
                    && bp.r2.push(&bp.t1, &mut bp.t2)
                    && bp.r3.push(&bp.t2, &mut bp.t3)
                {
                    Some(bp.t3.as_slice())
                } else {
                    None
                }
            }
            VertPipe::Gaussian { r, t } => {
                if r.push(&h_out, t) {
                    Some(t.as_slice())
                } else {
                    None
                }
            }
        };

        if let Some(blurred) = ready_row {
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
            emit_output_row(
                src,
                strip,
                cur_ty,
                y_out,
                ch,
                out_bpp,
                blurred,
                &mut cur_tile_bufs,
                write_tile_row,
            )?;
            y_out += 1;
        }
    }

    for (ci, buf) in cur_tile_bufs.into_iter().enumerate() {
        out_tiles.push((strip.tx0 + ci as u32, cur_ty, buf));
    }
    Ok(out_tiles)
}

/// 1 タイル行ぶんの出力タイルバッファ（最大 2 列）を確保する。
pub(crate) fn alloc_tile_row(
    img_w: u32,
    img_h: u32,
    tx0: u32,
    tx1: u32,
    ty: u32,
    out_bpp: usize,
) -> Result<Vec<Vec<u8>>, EngineError> {
    let mut bufs = Vec::with_capacity((tx1 - tx0) as usize);
    let th = (img_h - ty * TILE).min(TILE) as usize;
    for tx in tx0..tx1 {
        let tw = (img_w - tx * TILE).min(TILE) as usize;
        bufs.push(try_vec_zeroed::<u8>(tw * th * out_bpp)?);
    }
    Ok(bufs)
}

/// ぼかし済みの 1 行を、バンドの各列タイルへ書き出す。
#[allow(clippy::too_many_arguments)]
fn emit_output_row<F>(
    src: &Raster,
    strip: Strip,
    ty: u32,
    y_out: u32,
    ch: usize,
    out_bpp: usize,
    blurred: &[u32],
    tile_bufs: &mut [Vec<u8>],
    write_tile_row: &F,
) -> Result<(), EngineError>
where
    F: Fn(u32, u32, u32, &[u32], &mut [u8]) -> Result<(), EngineError>,
{
    let local_y = (y_out - ty * TILE) as usize;
    let mut px_off = 0usize;
    for (ci, buf) in tile_bufs.iter_mut().enumerate() {
        let tx = strip.tx0 + ci as u32;
        let tw = src.tile_rect(tx, ty).w as usize;
        let row_bytes = tw * out_bpp;
        let dst = &mut buf[local_y * row_bytes..(local_y + 1) * row_bytes];
        let slice = &blurred[px_off * ch..(px_off + tw) * ch];
        write_tile_row(tx, ty, y_out, slice, dst)?;
        px_off += tw;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reciprocal_division_matches_exact_division() {
        // ボックス幅 1..=471・境界値と最大近辺で厳密一致する
        for w in [1u64, 2, 3, 4, 5, 7, 17, 64, 117, 118, 255, 470, 471] {
            let recip = div_recip(w);
            let half = w / 2;
            let max_sum = w * u64::from(SCALE);
            for &s in &[
                0u64,
                1,
                w / 2,
                w - 1,
                w,
                w + 1,
                123_456_789,
                max_sum / 2,
                max_sum - 1,
                max_sum,
            ] {
                let got = ((u128::from(s + half) * recip) >> 64) as u32;
                let want = ((s + half) / w) as u32;
                assert_eq!(got, want, "w={w} s={s}");
            }
        }
    }

    #[test]
    fn encoded_lut_matches_f64_formula_for_all_codes() {
        for (six, max) in [(false, 255u32), (true, 65_535u32)] {
            let lut = encoded_u24(six);
            let max_f = f64::from(max);
            for c in 0..=max {
                let want = ((f64::from(c) / max_f) * SCALE_F64 + 0.5) as u32;
                assert_eq!(lut[c as usize], want, "six={six} c={c}");
            }
        }
    }

    #[test]
    fn plan_weights_and_bounds() {
        assert!(BlurPlan::new(0.0).is_none());
        assert!(BlurPlan::new(-1.0).is_none());
        // σ < 2.0：和が常に 65_536、極小半径も安全に縮退
        for &sigma in &[0.0125, 0.05, 0.1, 0.5, 1.0, 1.5, 1.999] {
            let Some(BlurPlan::Gaussian { radius, weights }) = BlurPlan::new(sigma) else {
                panic!("sigma={sigma}");
            };
            assert!((1..=6).contains(&radius));
            let sum: u32 = weights[0] + 2 * weights[1..=radius as usize].iter().sum::<u32>();
            assert_eq!(sum, 65_536, "sigma={sigma}");
            assert!(weights[0] > 0);
        }
        // σ ≥ 2.0：d・実支持半径・保守半径の照合
        let Some(BlurPlan::Box3 {
            passes,
            support,
            reach,
        }) = BlurPlan::new(2.0)
        else {
            panic!();
        };
        assert_eq!(passes, [(2, 1), (1, 2), (2, 2)]); // d = 4
        assert_eq!(support, 5);
        assert_eq!(reach, 6);

        let Some(BlurPlan::Box3 {
            passes,
            support,
            reach,
        }) = BlurPlan::new(250.0)
        else {
            panic!();
        };
        assert_eq!(passes, [(235, 234), (234, 235), (235, 235)]); // d = 470
        assert_eq!(support, 704);
        assert_eq!(reach, 705);
        assert!(reach >= support);
    }

    #[test]
    fn build_strips_covers_exact_picked_tiles_without_extras() {
        let mut pick = Tiles::none(1500, 1000, TILE);
        // 混合パターン：2 列そろう行・左だけの行・右だけの行・飛び行
        for &(tx, ty) in &[
            (0, 0),
            (1, 0),
            (0, 1),
            (1, 1),
            (0, 2),
            (1, 3),
            (3, 1),
            (4, 0),
            (5, 0),
            (5, 2),
        ] {
            pick.insert(tx, ty);
        }
        let strips = build_strips(6, 4, 200, Some(&pick)).unwrap();
        let mut seen = Tiles::none(1500, 1000, TILE);
        for s in strips {
            for ty in s.ty0..s.ty1 {
                for tx in s.tx0..s.tx1 {
                    assert!(pick.contains(tx, ty), "未要求タイル ({tx}, {ty}) を含む");
                    assert!(!seen.contains(tx, ty), "重複タイル ({tx}, {ty})");
                    seen.insert(tx, ty);
                }
            }
        }
        assert_eq!(seen, pick);
    }

    #[test]
    fn apply_blur_validates_pick_base_and_cancel_before_work() {
        use crate::monitor::{CancelFlag, NoMonitor};
        let src = Raster::filled(64, 48, PixelFormat::Rgb8, None, &[10, 20, 30]).unwrap();
        let plan = BlurPlan::new(2.0).unwrap();
        let noop = |_: u32, _: u32, _: u32, _: &[u32], _: &mut [u8]| Ok(());

        // 格子サイズ不一致（大半径でも小半径でも事前拒否）
        let bad_grid = Tiles::all(64, 48, 128);
        assert!(matches!(
            apply_blur(
                &src,
                &plan,
                BlurSpace::Linear,
                &NoMonitor,
                Some((&bad_grid, None)),
                noop
            ),
            Err(EngineError::Internal(_))
        ));
        // 寸法不一致（support ≤ 64 でアンダーフローせず拒否）
        let bad_dim = Tiles::all(600, 600, TILE);
        assert!(matches!(
            apply_blur(
                &src,
                &plan,
                BlurSpace::Linear,
                &NoMonitor,
                Some((&bad_dim, None)),
                noop
            ),
            Err(EngineError::Internal(_))
        ));
        // base 形式不一致
        let ok_pick = Tiles::all(64, 48, TILE);
        let bad_base = Raster::filled(64, 48, PixelFormat::Gray8, None, &[0]).unwrap();
        assert!(matches!(
            apply_blur(
                &src,
                &plan,
                BlurSpace::Linear,
                &NoMonitor,
                Some((&ok_pick, Some(&bad_base))),
                noop
            ),
            Err(EngineError::Internal(_))
        ));
        // 空 pick でも中止を返す
        let empty = Tiles::none(64, 48, TILE);
        let flag = CancelFlag::default();
        flag.cancel();
        assert!(matches!(
            apply_blur(
                &src,
                &plan,
                BlurSpace::Linear,
                &flag,
                Some((&empty, None)),
                noop
            ),
            Err(EngineError::Canceled)
        ));
    }
}
