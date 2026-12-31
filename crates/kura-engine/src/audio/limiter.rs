//! トゥルーピークを見るリミッターの部品（M18 段 3。docs/editing.md §18.8、ADR-245）：主の利得の処理 [`LimitMachine`]
//! （`audio::state::Stateful`。状態の表に載せる）と、出力を同じ関数で計測して修正する段 [`LimitKernel`]（`AudioKernel`）。
//! `audio.limit` v1 が使う。式は**凍結**（変えるときは操作と表のバージョンを上げ、旧バージョンの実装を残す）。
//!
//! 主の段（f64・サンプルごと。L は先読みのフレーム、L_b = max(L, 1)）：
//!
//! - 窓 m（入力 x[m − 11..=m]。0 より前・有限でないサンプルは 0）の水準 p(m) = max(4 相の補間の値の絶対値の最大, |x[m]|)。
//!   補間はラウドネスのトゥルーピークと同じ関数（`analysis::loudness::interpolated_peak`）。組（リンク λ > 0 で 2 チャンネル
//!   以上なら全チャンネル）では p をリンクする（`dynamics::link`）。
//! - 要る圧縮量 x_L(m) = p ≤ θ なら 0、ほかは min(max(`level_db`(p) − T, 0), 1,000)（T = 上限 − 入力の利得（dB）、
//!   θ = 10^(T/20)）。量子化 q(m) = ⌈x_L·2^24⌉（整数）。
//! - 保つ H(k) = max_{m ∈ [k, k + L_b + 11)} q(m)（出力 k を含むどの補間の窓 m ∈ [k, k + 11] も覆う）、ボックス
//!   B(n) = (Σ_{k ∈ [n − L_b + 1, n]} H(k)) / L_b · 2^−24（和は整数でちょうど、割り算は 1 回の丸めなので、B(n) は出力 n を
//!   含むどの窓の x_L 以上）。
//! - release：y(n) = B(n) ≥ v なら B(n)、ほかは v（v = α·y(n − 1) + (1 − α)·B(n)、α = `coeff(release)`。B = 0 で
//!   v < `SNAP_DB` なら 0）。
//! - 出力 z(n) = f32((x(n)·G_in)·`reduction_gain`(y(n)))（G_in は入力の利得の倍率）、系列は −y(n)（dB。検出の信号ごと）。
//! - 出力 n は入力 n + L_b + 10 を消費したときに出る（after = L_b + 10）。読み直す過去は 2·L_b + 20（after を超える
//!   L_b + 10 は格子の先頭より前を読む。届く範囲 `Aligned` の `lead`）。状態は検出の信号ごとに y の 1 語。保つための列とボックスの和は
//!   `run` の先頭で読み直した過去から作り直す（表に持たない）。
//!
//! 確認して修正する段（チャンネルごと。c_t = 10^(上限/20)·(1 − 2^−20)）：
//!
//! - 絶対位置に結んだブロック（長さ [`FIX_BLOCK`]）ごとに、前後に [`FIX_OVERLAP`] を足した範囲の z を描く。
//! - s ← 1 から [`FIX_PASSES`] 回まで：o = f32(z·s) の各窓 m（終わりの後ろの流し切り m ∈ [n, n + 11) を含む。有限でない z は
//!   0 として計測する）の値 v(m) = max(補間の値の最大, |o[m]|) を計測し、v(m) > c_t の窓の 12 サンプルに c_t / v(m) を求め、各サンプルは
//!   求められた値の最小を s に掛ける。超える窓がなくなれば終わる。
//! - 1 回で効くのは半径 11 の内なので、ブロックの中の値は全体を順に変換した値と同じ（区間の切り方によらない。E18）。
//! - 回数の上限のあとも、ブロックに触れる窓（m ∈ [jK, (j + 1)K + 11)）が超えていれば、ブロックの全体に c_t / max v を掛ける
//!   （「まとめて下げる」：出力 = f32((z·s)·σ)）。
//! - 主の段の状態には戻さない。有限でない z の位置は z（元の値）をそのまま出す。系列は主の段の −y だけ。

use std::sync::{Arc, Mutex};

use crate::analysis::loudness::{interpolated_peak, true_peak_coefficients};
use crate::audio::AudioKernel;
use crate::audio::dynamics::{SNAP_DB, coeff, level_db, link, reduction_gain};
use crate::audio::state::{Feed, Outs, StateTable, Stateful, StatefulKernel};
use crate::codec::try_vec;
use crate::error::EngineError;
use crate::math;
use crate::value::Audio;

/// 確認して修正する段のブロックの長さ K（フレーム。凍結）。
pub const FIX_BLOCK: u64 = 1_024;
/// 確認して修正する段の回数の上限 N（凍結）。
pub const FIX_PASSES: usize = 8;
/// 補間の窓の半径（窓は 12 サンプル）。
pub const WINDOW_RADIUS: u64 = 11;
/// 確認して修正する段の前後の重なり V = 11·(N + 1)（フレーム。凍結）。
pub const FIX_OVERLAP: u64 = WINDOW_RADIUS * (FIX_PASSES as u64 + 1);
/// 上限に掛ける余裕（1 − 2^−20。確認する値 c_t = 上限 × これ。ラウドネスの計測の dB の丸めの誤差。凍結）。
pub const CEILING_MARGIN: f64 = 1.0 - 1.0 / 1_048_576.0;
/// 主の段が狙う上限の手前の余裕（dB。主の段のしきい値は T − これ。凍結）。主の段は定常の信号でいちばん高い窓をしきい値に
/// ちょうど合わせるので、余裕がないと、修正する段がわずかな段差（約 0.001 dB）で隣の窓を押し上げ、超えが 1 回ごとに 11 サンプルずつ
/// 前へ歩いて回数の上限に届く（矩形・クリップした正弦。E56 の計測）。0.005 dB なら修正する段はどの組でも高々 1 回。
pub const MAIN_MARGIN_DB: f64 = 0.005;
/// 修正するときに狙う値の c_t に対する比（1 − 2^−13。約 −0.001 dB。ちょうど c_t を狙うと f32 に丸めた値の半分ほどが c_t を
/// わずかに超え、次の回でまた追うことになるので、少し下を狙う。凍結）。
pub const FIX_AIM: f64 = 1.0 - 1.0 / 8_192.0;
/// 圧縮量の量子化（2^24 分の 1 dB）。
const QUANT: f64 = 16_777_216.0;
/// 圧縮量の上限（dB）。
const MAX_REDUCTION_DB: f64 = 1_000.0;

/// 補間の係数の絶対値の和の相ごとの最大に、和の丸めの余裕を掛けたもの（窓の |x| の最大にこれを掛けた値は、補間の値の
/// 絶対値の最大と |x[m]| のどちらも上回る。計測する前に省くため）。
fn spread(coef: &[[f64; 12]; 4]) -> f64 {
    let mut top = 1.0f64;
    for cq in coef {
        let mut s = 0.0f64;
        for c in cq {
            s += c.abs();
        }
        top = math::max(top, s);
    }
    top * (1.0 + 1e-6)
}

/// 主の段の設定（[`LimitMachine`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct LimitDesign {
    /// しきい値 T（dB。上限 − 入力の利得）。
    pub threshold_db: f64,
    /// 先読み L（フレーム）。
    pub lookahead: u64,
    pub release_seconds: f64,
    /// リンク λ（0〜1）。
    pub link: f64,
}

/// 主の利得の処理（モジュールの先頭の式）。
pub struct LimitMachine {
    channels: usize,
    width: usize,
    link: f64,
    /// ボックスの長さ L_b。
    lb: usize,
    threshold_db: f64,
    theta: f64,
    release: f64,
    gain_in: f64,
    coef: [[f64; 12]; 4],
    spread: f64,
}

impl LimitMachine {
    /// 処理を作る（`gain_in` は入力の利得の倍率で、出力だけに効く。表を作るときは何でもよい）。先読みが大きすぎれば `Limit`。
    pub fn new(
        d: &LimitDesign,
        channels: usize,
        rate: u32,
        gain_in: f64,
    ) -> Result<Self, EngineError> {
        let lb = usize::try_from(d.lookahead.max(1))
            .ok()
            .filter(|l| *l <= 1 << 24)
            .ok_or_else(|| EngineError::Limit("リミッターの先読みが長すぎます".into()))?;
        let width = if d.link > 0.0 && channels > 1 {
            channels
        } else {
            1
        };
        let coef = true_peak_coefficients();
        Ok(Self {
            channels,
            width,
            link: d.link,
            lb,
            threshold_db: d.threshold_db - MAIN_MARGIN_DB,
            theta: math::db_to_gain(d.threshold_db - MAIN_MARGIN_DB),
            release: coeff(d.release_seconds, rate),
            gain_in,
            spread: spread(&coef),
            coef,
        })
    }

    /// 組の幅。
    pub fn width(&self) -> usize {
        self.width
    }

    /// ボックスの長さ L_b（フレーム）。
    pub fn box_len(&self) -> u64 {
        self.lb as u64
    }

    /// 窓 1 つの水準 p（`win` は x[m − 11..=m]）。
    #[inline]
    fn level(&self, win: &[f64; 12]) -> f64 {
        math::max(interpolated_peak(win, &self.coef), win[11].abs())
    }

    /// 窓の |x| の最大に [`spread`] を掛けた値が θ 以下なら、どのチャンネルの水準も θ 以下（計測せずに q = 0）。
    #[inline]
    fn quiet(&self, win: &[f64; 12]) -> bool {
        let mut top = 0f64;
        for x in win {
            top = math::max(top, x.abs());
        }
        top * self.spread <= self.theta
    }

    /// 水準 e から量子化した要る圧縮量 q。
    #[inline]
    fn need(&self, e: f64) -> i64 {
        if e <= self.theta {
            return 0;
        }
        let x = level_db(e) - self.threshold_db;
        if x > 0.0 {
            (math::min(x, MAX_REDUCTION_DB) * QUANT).ceil() as i64
        } else {
            0
        }
    }
}

/// 両端キューで、長さ `win` の窓の最大を `src` の先頭から順に求める（`out[i]` = max src[i..i + win]。`out` の長さだけ）。
fn sliding_max(src: &[i64], win: usize, out: &mut [i64]) {
    let mut dq: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    let mut next = 0usize;
    for (i, o) in out.iter_mut().enumerate() {
        let end = (i + win).min(src.len());
        while next < end {
            while let Some(&b) = dq.back() {
                if src[b] <= src[next] {
                    dq.pop_back();
                } else {
                    break;
                }
            }
            dq.push_back(next);
            next += 1;
        }
        while let Some(&f) = dq.front() {
            if f < i {
                dq.pop_front();
            } else {
                break;
            }
        }
        *o = dq.front().map_or(0, |&f| src[f]);
    }
}

impl Stateful for LimitMachine {
    fn channels(&self) -> usize {
        self.channels
    }

    fn lane_width(&self) -> usize {
        self.width
    }

    fn state_len(&self) -> usize {
        self.width
    }

    fn after(&self) -> u64 {
        self.lb as u64 + WINDOW_RADIUS - 1
    }

    fn history(&self) -> u64 {
        2 * self.lb as u64 + 2 * (WINDOW_RADIUS - 1)
    }

    fn series(&self) -> usize {
        self.width
    }

    fn init(&self, _lane: usize, st: &mut [f64]) {
        st.fill(0.0);
    }

    fn run(
        &self,
        _lane: usize,
        st: &mut [f64],
        _pos: u64,
        input: &Feed<'_>,
        out: &mut Outs<'_, '_>,
    ) {
        let (w, m, past, lb) = (input.width(), input.len(), input.past(), self.lb);
        // 窓 i（絶対位置 pos − 2·L_b − 9 + i）の x[m] は平面の添字 off + i（off = past − 2·L_b − 9 = 11）
        let Some(off) = past
            .checked_sub(2 * lb + 9)
            .filter(|o| *o >= WINDOW_RADIUS as usize)
        else {
            return;
        };
        if m == 0 || w == 0 {
            return;
        }
        let count = m + 2 * lb + 9;
        let hold = lb + WINDOW_RADIUS as usize;
        let planes: Vec<&[f32]> = (0..w).map(|c| input.with_past(c)).collect();
        // 窓の先頭から読むサンプルを 1 度だけ f64 にする（値は同じ）
        let wide: Vec<Vec<f64>> = planes
            .iter()
            .map(|p| {
                p[off - WINDOW_RADIUS as usize..off + count]
                    .iter()
                    .map(|x| f64::from(*x))
                    .collect()
            })
            .collect();
        // q（チャンネルごと）
        let mut q = vec![vec![0i64; count]; w];
        let mut e = vec![0f64; w];
        // q はチャンネルごとの列で、i は窓の位置（同じ位置を全チャンネルで書く）
        #[allow(clippy::needless_range_loop)]
        for i in 0..count {
            let taps = |c: usize| wide[c][i..].first_chunk::<12>();
            if w == 1 {
                if let Some(win) = taps(0)
                    && !self.quiet(win)
                {
                    q[0][i] = self.need(self.level(win));
                }
                continue;
            }
            if (0..w).all(|c| taps(c).is_none_or(|win| self.quiet(win))) {
                continue;
            }
            for (c, ec) in e.iter_mut().enumerate() {
                *ec = taps(c).map_or(0.0, |win| self.level(win));
            }
            link(&mut e, self.link);
            for (c, ec) in e.iter().enumerate() {
                q[c][i] = self.need(*ec);
            }
        }
        // 保つ（H の添字 i は窓 i..i + hold）とボックスの和（出力 t は H[t..t + L_b]）
        let mut hs = vec![vec![0i64; m + lb - 1]; w];
        for (qc, hc) in q.iter().zip(hs.iter_mut()) {
            sliding_max(qc, hold, hc);
        }
        let mut sums: Vec<i64> = hs.iter().map(|hc| hc[..lb].iter().sum()).collect();
        let len = lb as f64;
        // 出力 t（絶対位置 pos − after + t）のサンプル x は wide の添字 t + L_b + 10（窓 t + L_b − 1 の x[m]）
        let x_at = lb + WINDOW_RADIUS as usize - 1;
        let mut ys = vec![0f64; w];
        for t in 0..m {
            for c in 0..w {
                let b = (sums[c] as f64 / len) / QUANT;
                let v = self.release * st[c] + (1.0 - self.release) * b;
                let y = if b >= v {
                    b
                } else if b == 0.0 && v < SNAP_DB {
                    0.0
                } else {
                    v
                };
                st[c] = y;
                ys[c] = y;
            }
            if let Some(o) = out.audio.as_mut() {
                for (c, plane) in o.iter_mut().enumerate().take(w) {
                    plane[t] = (wide[c][t + x_at] * self.gain_in * reduction_gain(ys[c])) as f32;
                }
            }
            if let Some(sr) = out.series.as_mut() {
                for (c, plane) in sr.iter_mut().enumerate().take(w) {
                    plane[t] = (0.0 - ys[c]) as f32;
                }
            }
            if t + 1 < m {
                for (s, hc) in sums.iter_mut().zip(&hs) {
                    *s += hc[t + lb] - hc[t];
                }
            }
        }
    }
}

/// 確認して修正する段の値（[`FIX_BLOCK`]・[`FIX_PASSES`]。試験では揃わないブロックも選ぶ）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fix {
    pub block: u64,
    pub passes: usize,
}

impl Fix {
    /// 凍結した値。
    pub const FROZEN: Self = Self {
        block: FIX_BLOCK,
        passes: FIX_PASSES,
    };

    /// 前後の重なり V = 11·(N + 1)。
    pub fn overlap(&self) -> u64 {
        WINDOW_RADIUS * (self.passes as u64 + 1)
    }
}

/// 修正したことの数え（試験・計測で使う。値に効かない）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FixStats {
    /// 修正した回数ごとのブロックの描画の数（添字 = 回数。0 は修正しなかった）。
    pub passes: [u64; FIX_PASSES + 2],
    /// まとめて下げたブロックの数。
    pub lowered: u64,
}

/// 1 チャンネルを確認して修正する（`z` は位置 `e0` からの主の段の出力。`blocks` のブロックの最終の値を `out` に書く。`out` の
/// 長さはブロックの範囲（[j0·K, min(j1·K, n))）。`target` は確認する値 c_t、`goal` は修正するときに狙う値 c_t·`FIX_AIM`。
/// 戻り値は修正した回数とまとめて下げたブロックの数）。列はすべて上限ちょうどを先に確保する（[`fix_work`] の式）。
#[allow(clippy::too_many_arguments)]
fn fix_channel(
    z: &[f32],
    e0: u64,
    n: u64,
    (j0, j1): (u64, u64),
    fix: Fix,
    (target, goal): (f64, f64),
    coef: &[[f64; 12]; 4],
    spread: f64,
    out: &mut [f32],
) -> Result<(usize, u64), EngineError> {
    const R: usize = WINDOW_RADIUS as usize;
    let len = z.len();
    let at_start = e0 == 0;
    let at_end = e0.saturating_add(len as u64) == n;
    let mut s = try_vec(len, 1f64)?;
    let mut o = try_vec(len, 0f32)?;
    for (d, v) in o.iter_mut().zip(z) {
        if v.is_finite() {
            *d = *v;
        }
    }
    // サンプル i は o64[i + 11]。前後の 11 は 0（先頭・終わりの外なら本当の 0、そうでなければ読まない）
    let mut o64 = try_vec(len + 2 * R, 0f64)?;
    for (d, v) in o64[R..].iter_mut().zip(&o) {
        *d = f64::from(*v);
    }
    // 有効なサンプルの範囲 [vlo, vhi)（先頭・終わりの側は 0 が分かっているので縮めない）
    let (mut vlo, mut vhi) = (0usize, len);
    let windows = |vlo: usize, vhi: usize| -> (usize, usize) {
        let lo = if at_start { 0 } else { vlo + R };
        let hi = if at_end { len + R } else { vhi };
        (lo, hi)
    };
    // 窓 mi（サンプル mi − 11..=mi）の値。超えうる窓だけ計測する（超えなければ None）
    let measure = |o64: &[f64], mi: usize| -> Option<f64> {
        let win = o64.get(mi..mi + 12)?.first_chunk::<12>()?;
        let mut top = 0f64;
        for x in win {
            top = math::max(top, x.abs());
        }
        if top * spread <= target {
            return None;
        }
        let v = math::max(interpolated_peak(win, coef), win[11].abs());
        (v > target).then_some(v)
    };
    let mut factor = try_vec(len, 1f64)?;
    // 修正したサンプルは 1 回に高々 len 個、超えた窓・最後の窓は高々 len + 11 個
    let mut touched: Vec<usize> = try_list(len)?;
    let mut dirty = try_vec(len + R, true)?;
    let mut exceed: Vec<(usize, f64)> = try_list(len + R)?;
    let mut done = 0usize;
    let mut settled = false;
    for _ in 0..fix.passes {
        let (lo, hi) = windows(vlo, vhi);
        exceed.clear();
        for (mi, d) in dirty.iter_mut().enumerate().take(hi).skip(lo) {
            if !*d {
                continue;
            }
            *d = false;
            if let Some(v) = measure(&o64, mi) {
                exceed.push((mi, v));
            }
        }
        if exceed.is_empty() {
            settled = true;
            break;
        }
        done += 1;
        dirty.fill(false);
        for &(mi, v) in &exceed {
            let f = goal / v;
            let lo = mi.saturating_sub(R);
            let hi = mi.min(len.saturating_sub(1));
            for (i, fi) in factor.iter_mut().enumerate().take(hi + 1).skip(lo) {
                if *fi == 1.0 {
                    touched.push(i);
                }
                *fi = math::min(*fi, f);
            }
        }
        for &i in &touched {
            s[i] *= factor[i];
            factor[i] = 1.0;
            if z[i].is_finite() {
                o[i] = (f64::from(z[i]) * s[i]) as f32;
                o64[i + R] = f64::from(o[i]);
            }
            for d in &mut dirty[i..(i + R + 1).min(len + R)] {
                *d = true;
            }
        }
        touched.clear();
        if !at_start {
            vlo += R;
        }
        if !at_end {
            vhi = vhi.saturating_sub(R);
        }
    }
    // 回数の上限のあと：最後に変換した箇所の窓を確認する（ほかのウインドウは修正する前に計測して超えていない）
    let mut last: Vec<(usize, f64)> = if settled {
        Vec::new()
    } else {
        try_list(len + R)?
    };
    if !settled {
        let (lo, hi) = windows(vlo, vhi);
        for (mi, d) in dirty.iter().enumerate().take(hi).skip(lo) {
            if *d && let Some(v) = measure(&o64, mi) {
                last.push((mi, v));
            }
        }
    }
    let mut lowered = 0u64;
    let k = fix.block;
    // ブロックの先頭（j·K）は区間 [e0, e0 + len] の中にある（カーネルが確認する）
    let at = |j: u64| -> usize {
        usize::try_from(j.saturating_mul(k).min(n).saturating_sub(e0)).map_or(len, |i| i.min(len))
    };
    let base = at(j0);
    for j in j0..j1 {
        let (b0, b1) = (at(j), at(j.saturating_add(1)));
        let mut top = 0f64;
        for &(mi, v) in &last {
            if mi >= b0 && mi < b1 + R {
                top = math::max(top, v);
            }
        }
        let sigma = (top > 0.0).then(|| goal / top);
        if sigma.is_some() {
            lowered += 1;
        }
        for i in b0..b1 {
            out[i - base] = if !z[i].is_finite() {
                z[i]
            } else if let Some(sg) = sigma {
                ((f64::from(z[i]) * s[i]) * sg) as f32
            } else {
                o[i]
            };
        }
    }
    Ok((done, lowered))
}

/// 長さ 0 で、`cap` 個をちょうど先に確保した列。
fn try_list<T>(cap: usize) -> Result<Vec<T>, EngineError> {
    let mut v = Vec::new();
    v.try_reserve_exact(cap)
        .map_err(|_| EngineError::Limit(format!("{cap} 個の領域を確保できません")))?;
    Ok(v)
}

/// キャッシュ：組の直前に描いた最後のブロックの最終の値。
struct BlockMemo {
    block: u64,
    planes: Vec<Vec<f32>>,
}

/// リミッターのカーネル：表から主の段を描き（[`StatefulKernel`]）、ブロックごとに確認して修正する（モジュールの先頭の式）。
pub struct LimitKernel {
    inner: StatefulKernel,
    width: usize,
    frames: u64,
    fix: Fix,
    target: f64,
    coef: [[f64; 12]; 4],
    spread: f64,
    memo: Vec<Mutex<Option<BlockMemo>>>,
    stats: Mutex<FixStats>,
}

impl LimitKernel {
    /// カーネルを作る（`ceiling_db` は上限。`fix` は凍結した値 [`Fix::FROZEN`]。試験では揃わない値も選ぶ）。
    pub fn new(
        machine: Arc<LimitMachine>,
        grid: u64,
        table: Arc<StateTable>,
        input: Arc<Audio>,
        ceiling_db: f64,
        fix: Fix,
    ) -> Result<Self, EngineError> {
        if fix.block == 0 {
            return Err(EngineError::Internal(
                "リミッターのブロックの長さが 0 です".into(),
            ));
        }
        let width = machine.width();
        let frames = input.frames() as u64;
        let lanes = machine.channels() / width.max(1);
        let coef = true_peak_coefficients();
        let inner = StatefulKernel::new(machine, grid, table, input)?;
        Ok(Self {
            inner,
            width,
            frames,
            fix,
            target: math::db_to_gain(ceiling_db) * CEILING_MARGIN,
            spread: spread(&coef),
            coef,
            memo: (0..lanes).map(|_| Mutex::new(None)).collect(),
            stats: Mutex::new(FixStats::default()),
        })
    }

    /// 修正したことの数え（試験・計測）。
    pub fn stats(&self) -> FixStats {
        self.stats.lock().map(|s| *s).unwrap_or_default()
    }

    /// 組 `lane` の出力 [a, a + m) を描く。
    fn draw(&self, lane: usize, a: u64, outs: &mut [&mut [f32]]) -> Result<(), EngineError> {
        let m = outs.first().map_or(0, |o| o.len());
        if outs.len() != self.width || outs.iter().any(|o| o.len() != m) {
            return Err(EngineError::Internal(
                "組の出力の数が幅と違うか、長さがそろっていません".into(),
            ));
        }
        if m == 0 {
            return Ok(());
        }
        let b = a
            .checked_add(m as u64)
            .filter(|b| *b <= self.frames)
            .ok_or_else(|| EngineError::Internal("カーネルの区間が長さを超えています".into()))?;
        let slot = self
            .memo
            .get(lane)
            .ok_or_else(|| EngineError::Internal(format!("カーネルに組 {lane} はありません")))?;
        let k = self.fix.block;
        let (j0, j1) = (a / k, (b - 1) / k + 1);
        // ブロックの先頭 j·K（j ≤ j1）は a ≤ 長さの近くにあり、掛け算は溢れない（溢れたら飽和して区間の確認で拒否する）
        let (lo, hi) = (j0 * k, j1.saturating_mul(k).min(self.frames));
        // 1 つのブロックの中で、キャッシュがそのブロックならコピーする
        if j1 == j0 + 1
            && let Ok(memo) = slot.lock()
            && let Some(mm) = memo.as_ref()
            && mm.block == j0
        {
            let off = usize::try_from(a - lo).unwrap_or(0);
            if mm.planes.iter().all(|p| p.len() >= off + m) {
                for (o, p) in outs.iter_mut().zip(&mm.planes) {
                    o.copy_from_slice(&p[off..off + m]);
                }
                return Ok(());
            }
        }
        let v = self.fix.overlap();
        let e0 = lo.saturating_sub(v);
        let e1 = hi.saturating_add(v).min(self.frames);
        let len = usize::try_from(e1 - e0)
            .map_err(|_| EngineError::Limit("リミッターの区間が長すぎます".into()))?;
        let mut z: Vec<Vec<f32>> = (0..self.width)
            .map(|_| crate::codec::try_vec(len, 0f32))
            .collect::<Result<_, _>>()?;
        {
            let mut refs: Vec<&mut [f32]> = z.iter_mut().map(|p| p.as_mut_slice()).collect();
            self.inner.render_lane(lane, e0, &mut refs)?;
        }
        let span = usize::try_from(hi - lo)
            .map_err(|_| EngineError::Limit("リミッターの区間が長すぎます".into()))?;
        let mut fin: Vec<Vec<f32>> = (0..self.width)
            .map(|_| crate::codec::try_vec(span, 0f32))
            .collect::<Result<_, _>>()?;
        let mut stats = FixStats::default();
        for (zc, fc) in z.iter().zip(fin.iter_mut()) {
            let (done, lowered) = fix_channel(
                zc,
                e0,
                self.frames,
                (j0, j1),
                self.fix,
                (self.target, self.target * FIX_AIM),
                &self.coef,
                self.spread,
                fc,
            )?;
            stats.passes[done.min(FIX_PASSES + 1)] += 1;
            stats.lowered += lowered;
        }
        let off = usize::try_from(a - lo).unwrap_or(0);
        for (o, p) in outs.iter_mut().zip(&fin) {
            o.copy_from_slice(&p[off..off + m]);
        }
        // 最後のブロックを保持する（コピーは幅 × K × 4 まで。`fix_work` に数える）
        let from = usize::try_from((j1 - 1 - j0) * k).unwrap_or(0).min(span);
        let mut planes: Vec<Vec<f32>> = Vec::with_capacity(fin.len());
        for p in &fin {
            let mut c = try_list(span - from)?;
            c.extend_from_slice(&p[from..]);
            planes.push(c);
        }
        if let Ok(mut memo) = slot.lock() {
            *memo = Some(BlockMemo {
                block: j1 - 1,
                planes,
            });
        }
        if let Ok(mut s) = self.stats.lock() {
            for (d, x) in s.passes.iter_mut().zip(stats.passes) {
                *d += x;
            }
            s.lowered += stats.lowered;
        }
        Ok(())
    }
}

impl AudioKernel for LimitKernel {
    fn rate(&self) -> u32 {
        self.inner.rate()
    }

    fn channels(&self) -> usize {
        self.inner.channels()
    }

    fn frames(&self) -> u64 {
        self.frames
    }

    fn lane_width(&self) -> usize {
        self.width
    }

    fn render(&self, ch: usize, start: u64, out: &mut [f32]) -> Result<(), EngineError> {
        let w = self.width;
        if ch >= self.channels() {
            return Err(EngineError::Internal(format!(
                "カーネルにチャンネル {ch} はありません"
            )));
        }
        let (lane, at) = (ch / w, ch % w);
        if w == 1 {
            return self.draw(lane, start, &mut [out]);
        }
        let mut others: Vec<Vec<f32>> = (0..w)
            .map(|c| crate::codec::try_vec(if c == at { 0 } else { out.len() }, 0f32))
            .collect::<Result<_, _>>()?;
        let mut outs: Vec<&mut [f32]> = Vec::with_capacity(w);
        let mut out = Some(out);
        for (c, o) in others.iter_mut().enumerate() {
            if c == at {
                if let Some(x) = out.take() {
                    outs.push(x);
                }
            } else {
                outs.push(o.as_mut_slice());
            }
        }
        self.draw(lane, start, &mut outs)
    }

    fn render_lane(
        &self,
        lane: usize,
        start: u64,
        outs: &mut [&mut [f32]],
    ) -> Result<(), EngineError> {
        self.draw(lane, start, outs)
    }

    fn series_width(&self) -> usize {
        self.inner.series_width()
    }

    fn render_series(
        &self,
        lane: usize,
        start: u64,
        outs: &mut [&mut [f32]],
    ) -> Result<(), EngineError> {
        self.inner.render_series(lane, start, outs)
    }
}

/// リミッターの作業領域の足し分（`Op::work_bytes`。`stateful_work` に足す。`lb` はボックスの長さ L_b）。
///
/// - 組ごと（`shared`）：キャッシュ（幅 × K × 4）。
/// - 処理ごと（`per_task`）：区間 E（チャンク ＋ 2K ＋ 2V）の主の段の出力 z と最終の値（幅 × E × 4 × 2）・キャッシュのコピー（幅 ×
///   K × 4）・修正する段の列（(E ＋ 22) × 69：s 8・o 4・o64 8・係数 8・フラグ 1・修正したサンプル 8・超えた窓 16・最後の窓 16。チャンネルは
///   1 つずつ）・主の段の `run` の列（読み ＋ 窓の水準 q：幅 × (`BLOCK` ＋ 2L_b ＋ 20) × 16、保つ H：幅 × (`BLOCK` ＋ L_b) × 8）。
pub fn fix_work(width: u64, lanes: u64, chunk: u64, lb: u64, fix: Fix) -> crate::op::Work {
    let block = crate::audio::state::BLOCK as u64;
    let span = chunk
        .saturating_add(fix.block.saturating_mul(2))
        .saturating_add(fix.overlap().saturating_mul(2));
    let values = width.saturating_mul(span).saturating_mul(4 * 2);
    let memo = width.saturating_mul(fix.block).saturating_mul(4);
    let lists = span
        .saturating_add(2 * WINDOW_RADIUS)
        .saturating_mul(8 + 4 + 8 + 8 + 1 + 8 + 16 + 16);
    let main = width
        .saturating_mul(
            block
                .saturating_add(lb.saturating_mul(2))
                .saturating_add(2 * WINDOW_RADIUS - 2),
        )
        .saturating_mul(16)
        .saturating_add(
            width
                .saturating_mul(block.saturating_add(lb))
                .saturating_mul(8),
        );
    crate::op::Work {
        shared: lanes.saturating_mul(memo),
        per_task: values
            .saturating_add(memo)
            .saturating_add(lists)
            .saturating_add(main),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sliding_max_matches_the_naive_max() {
        let src: Vec<i64> = (0..300).map(|i| (i * 7919 % 101) as i64).collect();
        for win in [1usize, 2, 5, 12, 64] {
            let n = src.len() + 1 - win;
            let mut out = vec![0i64; n];
            sliding_max(&src, win, &mut out);
            for (i, o) in out.iter().enumerate() {
                assert_eq!(*o, *src[i..i + win].iter().max().unwrap(), "{win} {i}");
            }
        }
    }

    #[test]
    fn frozen_values() {
        assert_eq!(FIX_OVERLAP, 99);
        assert_eq!(Fix::FROZEN.overlap(), FIX_OVERLAP);
        let coef = true_peak_coefficients();
        let s = spread(&coef);
        assert!(s > 2.02 && s < 2.03, "{s}");
    }
}
