//! 包絡線の部品（M18 段 1。docs/editing.md §18.8）：検出・経路（リンク・M/S）・サイドチェーンのフィルタ・利得の計算（静的な
//! 曲線）・平滑（attack・release・hold・入力に応じた release）。どれも f64 のサンプルごとの部品で、状態は呼び出し側が `f64` の列で
//! 持つ（状態の表 `audio::state` に載せる）。超越関数は作るときに 1 度だけ `crate::math` で求め、サンプルごとの計算は四則と
//! IEEE の `sqrt` と、近似の log2・exp2（`math::log2_approx`・`exp2_approx`。四則だけで書いた凍結する多項式）だけ。
//!
//! 式は**凍結**した（M18 段 2。`audio.compress` v1 が [`Machine`] を使う。ADR-244）。変えるときは使う操作のバージョンを上げ、旧バージョンの
//! 実装を残す。利得の計算の形（毎サンプル・間引かない・近似の対数・しきい値の下と圧縮量 0 で省く）と小さい圧縮量を 0 にする境
//! [`SNAP_DB`] は、段 1 の実測で決めた（docs/editing.md §18.8 の「段 1 で作ったもの」。ADR-243）。試験の操作 `test.dyn`
//! （登録しない）も同じ部品を使う。
//!
//! - 時定数 t（秒）の係数 α = exp(−1/(t·レート))（t ≤ 0 は 0：すぐ追う）。1 次の平滑 y ← α·y + (1 − α)·x のステップの応答は
//!   t 秒で 1 − 1/e。
//! - 検出（線形の水準 e ≥ 0）：ピークは |s|、RMS は ms ← α·ms + (1 − α)·s²（α は RMS の窓の時定数）で e = √ms。
//! - 利得の計算（Giannoulis ら 2012 の滑らかなニー。dB の領域）：入力の水準 x（dB）・しきい値 T・比 R（∞ 可）・ニーの幅 W から
//!   圧縮量 x_L ≥ 0：2(x − T) ≤ −W なら 0、|2(x − T)| < W なら (1 − 1/R)(x − T + W/2)²/(2W)、それより上なら
//!   (1 − 1/R)(x − T)。range（圧縮量の上限）で止める。
//! - 平滑（対数の領域の滑らかな分岐）：x_L が今の y より大きければ attack（y ← α_A·y + (1 − α_A)·x_L）で hold を数え直し、
//!   小さければ hold を数え終えてから release。入力に応じた release（オプト）は、y が深いほど速い α・浅いほど遅い α
//!   （y / depth で 2 つの α の間を直線で補う。サンプルごとの exp なし）。release の 1 歩の y が [`SNAP_DB`] より小さく x_L が 0
//!   なら y を 0 にする（release の末尾を細らせ続けない。サブノーマルも出ない）。
//! - 水準の dB は 20·log10(2)·log2 の近似（[`level_db`]）、利得 g = 10^(−y/20) は 2^(−y·log2(10)/20) の近似
//!   （[`reduction_gain`]）。どちらも正確な式と 1e-4 dB より近い。水準がニーの下端の倍率以下なら dB を求めずに x_L = 0
//!   （[`Curve::reduction_of`]）、y = 0 なら g = 1。

use serde::{Deserialize, Serialize};

use crate::audio::biquad::{Section, df1};
use crate::audio::state::{Feed, Outs, Stateful};
use crate::math;

/// 時定数（秒）を 1 サンプルの平滑の係数にする：α = exp(−1/(t·rate))。t ≤ 0・有限でない t は 0（すぐ追う）。
pub fn coeff(seconds: f64, rate: u32) -> f64 {
    let n = seconds * f64::from(rate.max(1));
    if n.is_finite() && n > 0.0 {
        math::exp(-1.0 / n)
    } else {
        0.0
    }
}

/// ミリ秒をフレームの数にする（⌊ms·rate/1,000⌋。ms·rate を先に求めるので、整数のフレームになる長さは丸めで 1 つ減らない。
/// 負・有限でないものは 0。`audio.compress` の先読みと hold）。
pub fn frames_of_ms(ms: f64, rate: u32) -> u64 {
    let n = ms * f64::from(rate.max(1)) / 1_000.0;
    if n.is_finite() && n > 0.0 {
        math::min(n.floor(), 9.0e15) as u64
    } else {
        0
    }
}

/// 秒をフレームの数にする（切り捨て。負・有限でないものは 0）。
pub fn frames_of(seconds: f64, rate: u32) -> u64 {
    let n = seconds * f64::from(rate.max(1));
    if n.is_finite() && n > 0.0 {
        // 2⁵³ を超える長さは使わない（引数の範囲で拒否する）
        math::min(n.floor(), 9.0e15) as u64
    } else {
        0
    }
}

/// 検出の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detection {
    /// ピーク（|s|）。
    Peak,
    /// RMS（1 次の平滑の 2 乗平均の平方根）。
    Rms,
}

/// 検出器。状態は 1 語（RMS の 2 乗平均。ピークは使わない）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Detector {
    kind: Detection,
    alpha: f64,
}

impl Detector {
    /// 状態の語の数。
    pub const STATE: usize = 1;

    /// 検出器を作る（`rms_time` は RMS の窓の時定数。秒）。
    pub fn new(kind: Detection, rms_time: f64, rate: u32) -> Self {
        Self {
            kind,
            alpha: coeff(rms_time, rate),
        }
    }

    /// 1 サンプルの検出値（線形の水準 ≥ 0）。
    #[inline]
    pub fn step(&self, ms: &mut f64, s: f64) -> f64 {
        match self.kind {
            Detection::Peak => s.abs(),
            Detection::Rms => {
                *ms = self.alpha * *ms + (1.0 - self.alpha) * (s * s);
                ms.sqrt()
            }
        }
    }
}

/// 組のチャンネルの検出値をリンクする（λ は 0〜1）：e_c ← (1 − λ)·e_c + λ·max e。λ = 0 は独立、1 は全チャンネルの最大。
#[inline]
pub fn link(levels: &mut [f64], lambda: f64) {
    if lambda <= 0.0 || levels.len() < 2 {
        return;
    }
    let mut top = 0.0f64;
    for e in levels.iter() {
        top = math::max(top, *e);
    }
    for e in levels.iter_mut() {
        *e = (1.0 - lambda) * *e + lambda * top;
    }
}

/// L・R を M・S にする（M = (L + R)·0.5、S = (L − R)·0.5。`audio.eq` と同じ式）。
#[inline]
pub fn to_ms(l: f64, r: f64) -> (f64, f64) {
    ((l + r) * 0.5, (l - r) * 0.5)
}

/// M・S を L・R に戻す（L = M + S、R = M − S。`audio.eq` と同じ式）。
#[inline]
pub fn from_ms(m: f64, s: f64) -> (f64, f64) {
    (m + s, m - s)
}

/// サイドチェーンのフィルタ（検出の経路だけに適用する 2 次の段の列。DF-I。`audio.eq` の段と同じ演算）。状態は段ごとに 4 語。
#[derive(Debug, Clone, PartialEq)]
pub struct SideFilter {
    sections: Vec<Section>,
}

impl SideFilter {
    /// 段の列から作る（空は素通し）。
    pub fn new(sections: Vec<Section>) -> Self {
        Self { sections }
    }

    /// 状態の語の数。
    pub fn state_len(&self) -> usize {
        self.sections.len() * 4
    }

    /// 段がないか。
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }

    /// 1 サンプルを通す（`st` は長さ `state_len`）。
    #[inline]
    pub fn step(&self, st: &mut [f64], x: f64) -> f64 {
        let mut v = x;
        for (i, s) in self.sections.iter().enumerate() {
            v = df1(s, &mut st[i * 4..i * 4 + 4], v);
        }
        v
    }
}

/// 利得の計算の静的な曲線（dB の領域。Giannoulis ら 2012 の滑らかなニー）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Curve {
    threshold: f64,
    knee: f64,
    /// 1 − 1/R（R = ∞ は 1、R ≤ 1 は 0）。
    slope: f64,
    range: f64,
    /// 圧縮が掛かり始める水準（T − W/2。dB）。
    onset: f64,
    /// `onset` の倍率（これ以下の線形の水準は dB を求めずに圧縮量 0）。
    onset_gain: f64,
}

impl Curve {
    /// しきい値・比（1 以上。∞ 可）・ニーの幅（0 以上）・range（圧縮量の上限。正。∞ 可）から作る。
    pub fn new(threshold_db: f64, ratio: f64, knee_db: f64, range_db: f64) -> Self {
        let slope = if ratio.is_infinite() && ratio > 0.0 {
            1.0
        } else if ratio > 1.0 {
            1.0 - 1.0 / ratio
        } else {
            0.0
        };
        let knee = math::max(knee_db, 0.0);
        let onset = threshold_db - 0.5 * knee;
        Self {
            threshold: threshold_db,
            knee,
            slope,
            range: math::max(range_db, 0.0),
            onset,
            onset_gain: math::db_to_gain(onset),
        }
    }

    /// 圧縮が掛かり始める水準（dB）。これ以下の水準の圧縮量は 0。
    pub fn onset_db(&self) -> f64 {
        self.onset
    }

    /// 圧縮をしない曲線か（比 1 か range 0）。
    pub fn is_flat(&self) -> bool {
        self.slope == 0.0 || self.range == 0.0
    }

    /// 入力の水準 x（dB。−∞ 可）の圧縮量（dB。0 以上・range 以下）。
    #[inline]
    pub fn reduction(&self, x: f64) -> f64 {
        let d = x - self.threshold;
        let r = if 2.0 * d <= -self.knee {
            0.0
        } else if self.knee > 0.0 && 2.0 * d < self.knee {
            let u = d + 0.5 * self.knee;
            self.slope * (u * u) / (2.0 * self.knee)
        } else {
            self.slope * d
        };
        if r > self.range { self.range } else { r }
    }

    /// 線形の水準 e（0 以上）の圧縮量：e がニーの下端の倍率以下なら dB を求めずに 0、ほかは `reduction(level_db(e))`。
    #[inline]
    pub fn reduction_of(&self, e: f64) -> f64 {
        if e <= self.onset_gain {
            0.0
        } else {
            self.reduction(level_db(e))
        }
    }
}

/// 小さい圧縮量を 0 にする境（dB。凍結）：release の 1 歩の y がこれより小さく、x_L が 0 なら y = 0。
pub const SNAP_DB: f64 = 1e-4;

/// 平滑（対数の領域の滑らかな分岐・hold・入力に応じた release）。状態は 2 語（y・hold の残り）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Smoother {
    attack: f64,
    /// 浅い箇所（y = 0）の release の α。
    release: f64,
    /// 深い箇所（y ≥ depth）の release の α（入力に応じた release。使わなければ `release` と同じ）。
    release_deep: f64,
    /// 深さ（dB。0 は入力に応じない）。
    depth: f64,
    hold: f64,
}

impl Smoother {
    /// 状態の語の数。
    pub const STATE: usize = 2;

    /// attack・release（秒）・hold（フレーム）から作る。
    pub fn new(attack: f64, release: f64, hold: u64, rate: u32) -> Self {
        let r = coeff(release, rate);
        Self {
            attack: coeff(attack, rate),
            release: r,
            release_deep: r,
            depth: 0.0,
            hold: hold as f64,
        }
    }

    /// 入力に応じた release（オプト）：圧縮量が `depth_db` 以上の箇所は `fast`（秒）の release、0 に近づくほど元の
    /// release に寄る（2 つの α の間を y / depth で直線に補う）。
    pub fn with_program_release(mut self, fast: f64, depth_db: f64, rate: u32) -> Self {
        if depth_db > 0.0 && depth_db.is_finite() {
            self.release_deep = coeff(fast, rate);
            self.depth = depth_db;
        }
        self
    }

    /// 1 サンプル：圧縮量 x_L（dB、0 以上）から平滑した圧縮量 y を求める（`st` は [y, hold の残り]）。
    #[inline]
    pub fn step(&self, st: &mut [f64], x_l: f64) -> f64 {
        let y = st[0];
        let next = if x_l > y {
            st[1] = self.hold;
            self.attack * y + (1.0 - self.attack) * x_l
        } else if st[1] > 0.0 {
            st[1] -= 1.0;
            y
        } else {
            let a = if self.depth > 0.0 {
                let k = y / self.depth;
                let k = if k > 1.0 { 1.0 } else { k };
                self.release + (self.release_deep - self.release) * k
            } else {
                self.release
            };
            let v = a * y + (1.0 - a) * x_l;
            if x_l == 0.0 && v < SNAP_DB { 0.0 } else { v }
        };
        st[0] = next;
        next
    }
}

/// 線形の水準を dB にする（20·log10(2)·log2 の近似。[`math::log2_approx`]。0 以下は −∞）。
#[inline]
pub fn level_db(e: f64) -> f64 {
    if e > 0.0 {
        DB_PER_OCTAVE * math::log2_approx(e)
    } else {
        f64::NEG_INFINITY
    }
}

/// 圧縮量 y（dB）を倍率にする（2^(−y·log2(10)/20) の近似。[`math::exp2_approx`]。y = 0 は 1）。
#[inline]
pub fn reduction_gain(y: f64) -> f64 {
    if y == 0.0 {
        1.0
    } else {
        math::exp2_approx(-y * OCTAVES_PER_DB)
    }
}

/// 組み立てる処理の設定（時間は秒・フレームに変換したもの。[`Machine`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct Design {
    pub detection: Detection,
    /// RMS の窓の時定数（秒）。
    pub rms_seconds: f64,
    pub attack_seconds: f64,
    pub release_seconds: f64,
    pub hold_frames: u64,
    /// 入力に応じた release（速い側の時定数（秒）, 深さ（dB））。None は使わない。
    pub program_release: Option<(f64, f64)>,
    /// リンク λ（0〜1。M/S のときは適用しない）。
    pub link: f64,
    /// M/S（2 チャンネルのときだけ効く）。
    pub mid_side: bool,
    /// サイドチェーンのフィルタの段（検出の経路だけ）。
    pub sidechain: Vec<Section>,
    /// 先読み（フレーム）。
    pub lookahead: u64,
    pub threshold_db: f64,
    /// 比（1 以上。∞ 可）。
    pub ratio: f64,
    pub knee_db: f64,
    pub range_db: f64,
    /// 帰還型（1 サンプル前の利得を検出の信号に掛ける）。
    pub feedback: bool,
}

/// 検出の信号ごとの状態の語（サイドチェーンの段の状態はこの後ろ）：RMS の 2 乗平均・y・hold の残り・1 サンプル前の g。
const MS: usize = 0;
const Y: usize = 1;
const HOLD: usize = 2;
const GFB: usize = 3;
const BASE: usize = 4;

/// 部品を組んだ状態を運ぶ処理（`audio::state::Stateful`。`audio.compress` と試験の操作 `test.dyn` が使う）。
///
/// - 組：M/S（2 チャンネルだけ）なら 2 チャンネルが 1 組で検出の信号は M・S、リンク（λ > 0）なら全チャンネルが 1 組、ほかは
///   チャンネルごと。
/// - 検出の信号ごとに、消費した入力 x（M/S なら M・S）から s = サイドチェーン(x)（帰還型は s ← g₋₁·s）、e = 検出(s)、組の e を
///   リンクし（M/S の組には適用しない：M と S はいつも別々に圧縮する。ADR-244）、x_L = 曲線(e)（[`Curve::reduction_of`]）、y = 平滑(x_L)、g = [`reduction_gain`]\(y)。
/// - 出力 i（入力 i + L を消費したとき）= mix·(makeup·x(i)·g) + (1 − mix)·x(i)。x(i) は読み直す過去（`history` = L）から読む。
///   M/S は M・S に g を掛けて L・R に戻した値が x(i)·g。系列 i = 0 − y（dB。検出の信号ごと）。
/// - 状態は検出の信号ごとに (2 乗平均, y, hold の残り, g₋₁, サイドチェーンの段の状態)。makeup・mix は出力だけに効く。
pub struct Machine {
    channels: usize,
    width: usize,
    ms: bool,
    link: f64,
    det: Detector,
    side: SideFilter,
    curve: Curve,
    smooth: Smoother,
    feedback: bool,
    lookahead: u64,
    makeup: f64,
    mix: f64,
}

impl Machine {
    /// 処理を作る（`makeup`（倍率）・`mix` は出力だけに効く。表を作るときは何でもよい）。
    pub fn new(d: &Design, channels: usize, rate: u32, makeup: f64, mix: f64) -> Self {
        let ms = d.mid_side && channels == 2;
        let width = if ms || (d.link > 0.0 && channels > 1) {
            channels.max(1)
        } else {
            1
        };
        let mut smooth = Smoother::new(d.attack_seconds, d.release_seconds, d.hold_frames, rate);
        if let Some((fast, depth)) = d.program_release {
            smooth = smooth.with_program_release(fast, depth, rate);
        }
        Self {
            channels,
            width,
            ms,
            link: d.link,
            det: Detector::new(d.detection, d.rms_seconds, rate),
            side: SideFilter::new(d.sidechain.clone()),
            curve: Curve::new(d.threshold_db, d.ratio, d.knee_db, d.range_db),
            smooth,
            feedback: d.feedback,
            lookahead: d.lookahead,
            makeup,
            mix,
        }
    }

    /// 組の幅。
    pub fn width(&self) -> usize {
        self.width
    }

    fn per(&self) -> usize {
        BASE + self.side.state_len()
    }

    /// 1 つの検出の信号の利得の計算（e → x_L → y → g）。`st` はその信号の状態。
    #[inline]
    fn gain(&self, st: &mut [f64], e: f64) -> (f64, f64) {
        let y = self
            .smooth
            .step(&mut st[Y..=HOLD], self.curve.reduction_of(e));
        (y, reduction_gain(y))
    }
}

impl Stateful for Machine {
    fn channels(&self) -> usize {
        self.channels
    }

    fn lane_width(&self) -> usize {
        self.width
    }

    fn state_len(&self) -> usize {
        self.width * self.per()
    }

    fn after(&self) -> u64 {
        self.lookahead
    }

    fn history(&self) -> u64 {
        self.lookahead
    }

    fn series(&self) -> usize {
        self.width
    }

    fn init(&self, _lane: usize, st: &mut [f64]) {
        st.fill(0.0);
        let per = self.per();
        for c in 0..self.width {
            st[c * per + GFB] = 1.0;
        }
    }

    fn run(
        &self,
        _lane: usize,
        st: &mut [f64],
        _pos: u64,
        input: &Feed<'_>,
        out: &mut Outs<'_, '_>,
    ) {
        let w = input.width();
        let per = self.per();
        let l = usize::try_from(self.lookahead).unwrap_or(usize::MAX);
        // 作業の列（組の幅。呼ぶたびに 1 度だけ確保する）
        let mut v = vec![0f64; w];
        let mut e = vec![0f64; w];
        let mut y = vec![0f64; w];
        let mut g = vec![0f64; w];
        for t in 0..input.len() {
            for (c, x) in v.iter_mut().enumerate() {
                *x = f64::from(input.eaten(c)[t]);
            }
            if self.ms {
                (v[0], v[1]) = to_ms(v[0], v[1]);
            }
            for c in 0..w {
                let s = &mut st[c * per..(c + 1) * per];
                let mut d = self.side.step(&mut s[BASE..], v[c]);
                if self.feedback {
                    d *= s[GFB];
                }
                e[c] = self.det.step(&mut s[MS], d);
            }
            // M/S の組にはリンクを適用しない（M・S を別々に圧縮する。ADR-244）
            if !self.ms {
                link(&mut e, self.link);
            }
            for c in 0..w {
                let s = &mut st[c * per..(c + 1) * per];
                (y[c], g[c]) = self.gain(s, e[c]);
                s[GFB] = g[c];
            }
            if let Some(o) = out.audio.as_mut() {
                for (c, x) in v.iter_mut().enumerate() {
                    *x = f64::from(input.back(c, t, l));
                }
                let dry = [
                    v.first().copied().unwrap_or(0.0),
                    v.get(1).copied().unwrap_or(0.0),
                ];
                if self.ms {
                    let (m, s) = to_ms(v[0], v[1]);
                    (v[0], v[1]) = from_ms(m * g[0], s * g[1]);
                } else {
                    for (x, gc) in v.iter_mut().zip(&g) {
                        *x *= *gc;
                    }
                }
                for (c, plane) in o.iter_mut().enumerate().take(w) {
                    let x = if self.ms {
                        dry[c]
                    } else {
                        f64::from(input.back(c, t, l))
                    };
                    plane[t] = (self.mix * (self.makeup * v[c]) + (1.0 - self.mix) * x) as f32;
                }
            }
            if let Some(sr) = out.series.as_mut() {
                for (c, plane) in sr.iter_mut().enumerate().take(w) {
                    plane[t] = (0.0 - y[c]) as f32;
                }
            }
        }
    }
}

/// 20·log10(2)。
const DB_PER_OCTAVE: f64 = 6.020_599_913_279_624;
/// log2(10)/20。
const OCTAVES_PER_DB: f64 = 0.166_096_404_744_368_13;

#[cfg(test)]
mod tests {
    use super::*;

    /// 時定数のステップの応答は t 秒で 1 − 1/e（48 kHz・10 ms）。t ≤ 0 はすぐ追う。
    #[test]
    fn time_constants_reach_one_minus_one_over_e() {
        let rate = 48_000;
        let a = coeff(0.01, rate);
        let mut y = 0.0f64;
        for _ in 0..480 {
            y = a * y + (1.0 - a);
        }
        let want = 1.0 - 1.0 / std::f64::consts::E;
        assert!((y - want).abs() < 1e-12, "{y} {want}");
        assert_eq!(coeff(0.0, rate), 0.0);
        assert_eq!(coeff(-1.0, rate), 0.0);
        assert_eq!(coeff(f64::NAN, rate), 0.0);
        assert_eq!(frames_of(0.005, 48_000), 240);
        assert_eq!(frames_of(-1.0, 48_000), 0);
    }

    /// 静的な曲線：ニーの両端で続き、ニーの上は (1 − 1/R)(x − T)、比 ∞ はしきい値で止め、range で止まる。
    #[test]
    fn the_static_curve() {
        let c = Curve::new(-20.0, 4.0, 6.0, 100.0);
        assert_eq!(c.reduction(f64::NEG_INFINITY), 0.0);
        assert_eq!(c.reduction(-23.0), 0.0);
        assert!((c.reduction(-17.0) - 0.75 * 3.0).abs() < 1e-12);
        assert!((c.reduction(-10.0) - 0.75 * 10.0).abs() < 1e-12);
        // ニーの中は単調で、両端の値に続く
        let mut prev = 0.0;
        for i in 0..=600 {
            let x = -23.0 + f64::from(i) * 0.01;
            let r = c.reduction(x);
            assert!(r >= prev, "{x}");
            prev = r;
        }
        assert!((c.reduction(-23.0 + 1e-9)).abs() < 1e-9);
        // ニー 0 は折れ線
        let hard = Curve::new(-20.0, 2.0, 0.0, 100.0);
        assert_eq!(hard.reduction(-20.0), 0.0);
        assert!((hard.reduction(-10.0) - 5.0).abs() < 1e-12);
        // 比 ∞
        let lim = Curve::new(-6.0, f64::INFINITY, 0.0, f64::INFINITY);
        assert!((lim.reduction(0.0) - 6.0).abs() < 1e-12);
        // range
        let r = Curve::new(-30.0, f64::INFINITY, 0.0, 12.0);
        assert_eq!(r.reduction(0.0), 12.0);
        // 比 1・range 0 は圧縮しない
        assert!(Curve::new(-30.0, 1.0, 0.0, 10.0).is_flat());
        assert!(Curve::new(-30.0, 4.0, 0.0, 0.0).is_flat());
        assert_eq!(Curve::new(-30.0, 1.0, 6.0, 10.0).reduction(0.0), 0.0);
        assert_eq!(c.onset_db(), -23.0);
    }

    /// 平滑：attack で追い、hold の間は保ち、そのあと release。入力に応じた release は深い箇所ほど速い。小さい圧縮量は 0 に。
    #[test]
    fn smoothing_holds_and_releases() {
        let rate = 1_000;
        let s = Smoother::new(0.0, 0.1, 5, rate);
        let mut st = [0.0f64; 2];
        assert_eq!(s.step(&mut st, 10.0), 10.0);
        for _ in 0..5 {
            assert_eq!(s.step(&mut st, 0.0), 10.0);
        }
        let y = s.step(&mut st, 0.0);
        assert!(y < 10.0 && y > 9.0, "{y}");
        // 新しいピークで hold を数え直す
        s.step(&mut st, 20.0);
        assert_eq!(s.step(&mut st, 0.0), 20.0);
        // 入力に応じた release：深い箇所は速く、浅い箇所は元の速さ
        let p = Smoother::new(0.0, 1.0, 0, rate).with_program_release(0.01, 10.0, rate);
        let mut deep = [20.0f64, 0.0];
        let mut shallow = [1.0f64, 0.0];
        let d = 20.0 - p.step(&mut deep, 0.0);
        let sh = 1.0 - p.step(&mut shallow, 0.0);
        assert!(d / 20.0 > sh * 5.0, "{d} {sh}");
        // 小さい圧縮量は 0 に（境の手前の値は残り、x_L が 0 でなければ 0 にしない）
        let z = Smoother::new(0.0, 0.1, 0, rate);
        let mut st = [2.0 * SNAP_DB, 0.0];
        let mut n = 0;
        while st[0] > 0.0 {
            let before = st[0];
            let y = z.step(&mut st, 0.0);
            assert!(y == 0.0 || y >= SNAP_DB, "{before} → {y}");
            n += 1;
            assert!(n < 1_000);
        }
        assert_eq!(st[0], 0.0);
        let mut st = [2.0 * SNAP_DB, 0.0];
        for _ in 0..1_000 {
            z.step(&mut st, 1e-9);
        }
        assert!(st[0] > 0.0);
    }

    /// リンク 0 は独立、1 は全チャンネルの最大。M/S は行って戻ると元の値。
    #[test]
    fn link_and_mid_side() {
        let mut e = [0.2, 0.8];
        link(&mut e, 0.0);
        assert_eq!(e, [0.2, 0.8]);
        link(&mut e, 1.0);
        assert_eq!(e, [0.8, 0.8]);
        let mut e = [0.2, 0.8];
        link(&mut e, 0.5);
        assert!((e[0] - 0.5).abs() < 1e-15 && e[1] == 0.8);
        for (l, r) in [(0.25, -0.5), (1.0, 1.0), (0.75, 0.25)] {
            let (m, s) = to_ms(l, r);
            assert_eq!(from_ms(m, s), (l, r));
        }
        let (m, s) = to_ms(0.1, 0.3);
        let (l, r) = from_ms(m, s);
        assert!((l - 0.1).abs() < 1e-16 && (r - 0.3).abs() < 1e-16);
    }

    /// 検出：ピークは |s|、RMS の正弦波は振幅/√2 に近づく。
    #[test]
    fn detection() {
        let p = Detector::new(Detection::Peak, 0.0, 48_000);
        let mut ms = 0.0;
        assert_eq!(p.step(&mut ms, -0.5), 0.5);
        let r = Detector::new(Detection::Rms, 0.05, 48_000);
        let mut e = 0.0;
        for i in 0..48_000 {
            let s = math::sin(f64::from(i) * 2.0 * std::f64::consts::PI * 1_000.0 / 48_000.0);
            e = r.step(&mut ms, s);
        }
        assert!((e - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-3, "{e}");
    }

    /// サイドチェーンの段は `audio.eq` の段と同じ演算（DF-I）。空は素通し。
    #[test]
    fn side_filter_is_the_eq_step() {
        let s = Section {
            b0: 0.5,
            b1: 0.1,
            b2: -0.2,
            a1: -0.3,
            a2: 0.05,
        };
        let f = SideFilter::new(vec![s, s]);
        assert_eq!(f.state_len(), 8);
        let mut st = vec![0.0; 8];
        let mut a = [0.0f64; 4];
        let mut b = [0.0f64; 4];
        for i in 0..100 {
            let x = math::sin(f64::from(i) * 0.37);
            let want = df1(&s, &mut b, df1(&s, &mut a, x));
            assert_eq!(f.step(&mut st, x).to_bits(), want.to_bits());
        }
        let id = SideFilter::new(Vec::new());
        assert!(id.is_empty());
        assert_eq!(id.step(&mut [], 0.25), 0.25);
    }

    /// 近似の dB と倍率は、正確な式（`math` の log10・pow）と 1e-4 dB より近い（−150〜+30 dB・圧縮量 0〜120 dB を細かく見る）。
    #[test]
    fn approximations_are_close() {
        let mut worst = 0.0f64;
        for i in 0..200_000 {
            let e = math::db_to_gain(-150.0 + f64::from(i) * 0.000_9);
            worst = math::max(worst, (level_db(e) - math::gain_to_db(e)).abs());
        }
        assert!(worst < 1e-4, "{worst}");
        let mut worst = 0.0f64;
        for i in 0..200_000 {
            let y = f64::from(i) * 0.000_6;
            let (a, b) = (reduction_gain(y), math::db_to_gain(-y));
            worst = math::max(worst, (math::gain_to_db(a) - math::gain_to_db(b)).abs());
        }
        assert!(worst < 1e-4, "{worst}");
        assert_eq!(level_db(0.0), f64::NEG_INFINITY);
        assert_eq!(level_db(-1.0), f64::NEG_INFINITY);
        assert_eq!(reduction_gain(0.0), 1.0);
    }

    /// 線形の水準の圧縮量：ニーの下端の倍率以下は 0、上は dB の曲線のまま。
    #[test]
    fn reduction_of_skips_below_the_knee() {
        let c = Curve::new(-20.0, 4.0, 6.0, 100.0);
        let low = math::db_to_gain(-23.0);
        assert_eq!(c.reduction_of(low), 0.0);
        assert_eq!(c.reduction_of(0.0), 0.0);
        for db in [-22.9, -20.0, -10.0, 0.0, 6.0] {
            let e = math::db_to_gain(db);
            assert_eq!(
                c.reduction_of(e).to_bits(),
                c.reduction(level_db(e)).to_bits(),
                "{db}"
            );
        }
    }
}
