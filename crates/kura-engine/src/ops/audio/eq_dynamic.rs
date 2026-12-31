//! `audio.eq` v2 の動くバンド（ダイナミック EQ。M18 段 4。docs/editing.md §18.8、ADR-246）。
//!
//! 動くバンド（ベル・シェルフ）の式（f64・サンプルごと。凍結）：
//!
//! - **検出**：EQ の入力（バンドの列の前。M/S のバンドは入力の M = (L+R)·0.5・S = (L−R)·0.5）を、バンドの形のフィルタ
//!   （ベルはバンドパス（同じ w0・Q）、ローシェルフはローパス・ハイシェルフはハイパス（同じ w0・Q 1/√2））に DF-I で通し、
//!   その絶対値（ピーク）を水準 e にする。
//! - **動く量（格子ごとに間引く）**：格子 [n − G, n) の水準の最大 p を、格子の先頭 n で x_L = `Curve`（しきい値・比・ニー
//!   [`DYN_KNEE_DB`]・上限 |range|）の `reduction_of`(p) にし、y を `Smoother`（attack・release を G で割った時定数・hold 0。
//!   格子 1 つで 1 歩。α = exp(−G/(t·レート))）で 1 歩進める（`audio::dynamics`。コンプと同じ部品）。利得が変わるのは格子の
//!   先頭だけなので、y は格子の先頭の値だけが効く。G = 1 なら毎サンプルの包絡線と同じ。
//! - **係数（引数の領域）**：絶対位置 n が格子 [`DYN_GRID`] の倍数のとき、上の 1 歩のあとの y を刻み [`DYN_STEP_DB`] で丸めて段
//!   k = ⌊y / Δ + 0.5⌋（|range| / Δ を丸めたものまで）にし、状態に持つ。格子 [n, n + G) は利得
//!   g_k = clamp(g0 + sign(range)·min(k·Δ, |range|), ±30) で `resolve` と同じ式で設計した係数で描く（k = 0 は動いていない
//!   ときの段そのもの）。係数は段 k ごとに初めて使うときに作って保持する（値は引数だけで決まる純粋な関数）。
//! - **順**：1 サンプルごとに、(1) 格子の先頭なら平滑を 1 歩進め（p は 0 に戻す）、k を決め直す、(2) 検出のフィルタを 1 歩進め、
//!   p = max(p, |s|)、(3) バンドの列を
//!   `EqMachine` と同じ順・同じ式で通す（動かないバンドは同じ係数、動くバンドは段 k の係数）、(4) 出力の利得を掛けて f32。
//!   動くバンドのない組は `EqMachine` とビット単位で同じ。
//! - **状態**：組ごとに、段の状態（4 語）をバンドの列の順に並べ、そのあとに動くスロットごとに検出のフィルタ（4 語）・平滑
//!   （2 語）・段 k（1 語）・格子の中の最大 p（1 語）。先読み・過去は 0。
//! - **値**（M18 段 4 の計測。ADR-246）：G = 32・Δ = 0.05 dB。毎サンプルの包絡線は 60 分のチェーン（動く EQ → コンプ → リミッター）で
//!   目標の 20 秒を超えたので、格子ごとに間引く形にした（計算コストは約半分）。

use std::sync::OnceLock;

use crate::audio::biquad::{self, Section, df1};
use crate::audio::dynamics::{Curve, SideFilter, Smoother};
use crate::audio::state::{Feed, Outs, Stateful};
use crate::error::EngineError;
use crate::math;

use super::eq::{BandType, DEFAULT_Q, GAIN_MAX, Resolved, ResolvedDynamic, Target};

/// 係数を作り直す格子（フレーム。絶対位置に結ぶ。凍結）。
pub const DYN_GRID: u64 = 32;
/// 動く量を丸める刻み（dB。凍結）。
pub const DYN_STEP_DB: f64 = 0.05;
/// ニーの幅（dB。固定）。
pub const DYN_KNEE_DB: f64 = 6.0;
/// 係数のキャッシュ 1 段の大きさの見込み（バイト。`work_bytes`）。
pub const STEP_BYTES: u64 = 48;

/// 係数を作り直す格子と、動く量を丸める刻み（凍結した値は [`Quant::FROZEN`]。ほかの値は段 4 の計測だけに使う）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quant {
    /// 格子（フレーム。1 以上）。
    pub grid: u64,
    /// 刻み（dB。正）。
    pub step_db: f64,
}

impl Quant {
    /// 凍結した値（`audio.eq` v2）。
    pub const FROZEN: Quant = Quant {
        grid: DYN_GRID,
        step_db: DYN_STEP_DB,
    };
}

/// 動く量 y（dB）の段 k（⌊y / Δ + 0.5⌋。`top` まで）。
pub fn step_of(y: f64, top: usize, step_db: f64) -> usize {
    let k = (y / step_db + 0.5).floor();
    if k.is_nan() || k <= 0.0 {
        0
    } else if k >= top as f64 {
        top
    } else {
        k as usize
    }
}

/// 段 k の利得（dB）：clamp(g0 + sign(range)·min(k·Δ, |range|), ±30)。
pub fn gain_of(d: &ResolvedDynamic, k: usize, step_db: f64) -> f64 {
    let range = d.dynamic.range_db;
    let moved = math::min(k as f64 * step_db, range.abs());
    let g = if range < 0.0 {
        d.gain_db - moved
    } else {
        d.gain_db + moved
    };
    math::min(math::max(g, -GAIN_MAX), GAIN_MAX)
}

/// 利得 `gain_db` の係数（`resolve` と同じ式）。
pub fn design(d: &ResolvedDynamic, gain_db: f64) -> Section {
    match d.kind {
        BandType::LowShelf => biquad::shelf(d.w0, d.q, gain_db, d.fs, false),
        BandType::HighShelf => biquad::shelf(d.w0, d.q, gain_db, d.fs, true),
        _ => biquad::peaking(d.w0, d.q, gain_db),
    }
}

/// 検出のフィルタの段（ベルはバンドパス、ローシェルフはローパス、ハイシェルフはハイパス）。
pub fn side_sections(d: &ResolvedDynamic) -> Vec<Section> {
    match d.kind {
        BandType::LowShelf => vec![biquad::lowpass(d.w0, DEFAULT_Q)],
        BandType::HighShelf => vec![biquad::highpass(d.w0, DEFAULT_Q)],
        _ => vec![biquad::bandpass(d.w0, d.q)],
    }
}

/// 段の数（0〜`top`）：|range| / Δ を丸めたもの。
pub fn top_step(d: &ResolvedDynamic, step_db: f64) -> usize {
    step_of(d.dynamic.range_db.abs(), usize::MAX, step_db)
}

/// 動くバンド 1 つ（検出のフィルタ・曲線・平滑・係数のキャッシュ）。
pub struct DynBand {
    side: SideFilter,
    curve: Curve,
    /// 平滑（格子 1 つで 1 歩。時定数は attack・release を G で割ったもの）。
    smoother: Smoother,
    design: ResolvedDynamic,
    /// 動いていないときの段（k = 0）。
    base: Section,
    step_db: f64,
    top: usize,
    /// 段 k（1〜top）の係数のキャッシュ（添字 k − 1）。
    steps: Vec<OnceLock<Section>>,
}

impl DynBand {
    fn new(
        d: &ResolvedDynamic,
        base: Section,
        rate: u32,
        step_db: f64,
        grid: u64,
    ) -> Result<Self, EngineError> {
        let top = top_step(d, step_db);
        let mut steps = Vec::new();
        steps.try_reserve_exact(top).map_err(|_| {
            EngineError::Limit(format!("{top} 段の係数のキャッシュを確保できません"))
        })?;
        steps.extend((0..top).map(|_| OnceLock::new()));
        let p = &d.dynamic;
        Ok(Self {
            side: SideFilter::new(side_sections(d)),
            curve: Curve::new(p.threshold_db, p.ratio, DYN_KNEE_DB, p.range_db.abs()),
            smoother: Smoother::new(
                p.attack_ms / 1_000.0 / grid as f64,
                p.release_ms / 1_000.0 / grid as f64,
                0,
                rate,
            ),
            design: *d,
            base,
            step_db,
            top,
            steps,
        })
    }

    /// 段 k の係数（初めてなら作って保持する。0 と、段のない部分は静的な係数）。
    fn section(&self, k: usize) -> Section {
        let k = k.min(self.top);
        match k.checked_sub(1).and_then(|i| self.steps.get(i)) {
            Some(c) => {
                *c.get_or_init(|| design(&self.design, gain_of(&self.design, k, self.step_db)))
            }
            None => self.base,
        }
    }

    /// 段 k の適用している利得の差（dB。表示だけの系列の値。M18 段 5）。k = 0 は 0。
    fn delta(&self, k: usize) -> f32 {
        (gain_of(&self.design, k.min(self.top), self.step_db) - self.design.gain_db) as f32
    }
}

/// 段 1 つ（係数は動かないか、動くスロットの番号）。
#[derive(Debug, Clone, Copy)]
struct Slot {
    section: Section,
    /// 動くなら組の動くスロットの番号。
    moving: Option<usize>,
    signal: usize,
    /// 状態の位置（`st` の語）と、組の中の段の番号（`run` の手元の状態）。
    at: usize,
    idx: usize,
}

#[derive(Debug, Clone)]
struct LaneBand {
    ms: bool,
    slots: Vec<Slot>,
}

/// 動くスロット（動くバンドの、適用する信号 1 つ）：バンドの番号・検出の信号・状態の位置。
#[derive(Debug, Clone, Copy)]
struct Moving {
    band: usize,
    signal: usize,
    ms: bool,
    det: usize,
    sm: usize,
    k: usize,
    /// 格子の中の水準の最大の位置。
    p: usize,
}

#[derive(Debug, Clone)]
struct Lane {
    bands: Vec<LaneBand>,
    moving: Vec<Moving>,
    /// 段の数（`Slot::idx` は 0〜slots − 1）。
    slots: usize,
}

/// `run` の間の動くスロットの手元の状態（`st` から読み、終わりに書き戻す）。
struct Live<'a> {
    band: &'a DynBand,
    signal: usize,
    ms: bool,
    det: [f64; 4],
    y: [f64; Smoother::STATE],
    k: usize,
    cur: Section,
    /// 今の格子の |s| の最大。
    p: f64,
    /// 系列の番号（動くバンド × 組の幅 ＋ 信号）と、段 k の適用している利得の差（dB。系列の値）。
    series: usize,
    delta: f32,
}

/// 動くバンドを持つイコライザ（`audio::state::Stateful`）。
pub struct DynEqMachine {
    channels: usize,
    grid: u64,
    width: usize,
    lanes: Vec<Lane>,
    state_len: usize,
    gain: f64,
    bands: Vec<DynBand>,
}

/// 動くバンドのあるイコライザの系列の並び（M18 段 5。[`crate::op::Op::series_layout`]）：[`DynEqMachine`] の組の
/// 並びと同じ。幅 1（M/S のバンドがないか、ステレオでない）なら組はチャンネルで、系列はチャンネル × 動くバンド
/// （チャンネル c のバンド b が c × 動くバンドの数 ＋ b）。幅 2 なら組は 1 つで、バンド b の信号 i が b × 2 ＋ i
/// （M/S のバンドの信号は M・S、ほかは L・R）。バンドが掛からない枠は `active` が偽（値はいつも 0）。
pub fn series_layout(r: &Resolved, channels: usize) -> Vec<crate::op::SeriesSlot> {
    use crate::op::{SeriesSignal, SeriesSlot};
    let moving: Vec<_> = r
        .bands
        .iter()
        .filter(|b| b.dynamic.is_some() && !b.sections.is_empty())
        .collect();
    let band_no = |b: &&super::eq::ResolvedBand| u16::try_from(b.index).ok();
    let ch = |c: usize| SeriesSignal::Channel(u16::try_from(c).unwrap_or(u16::MAX));
    let mut out = Vec::new();
    if r.has_ms() && channels == 2 {
        for b in &moving {
            for i in 0..2usize {
                // M/S のバンドの信号 0・1 は M・S（掛かるのは自分の信号だけ）、ほかは L・R
                let ms = if i == 0 {
                    SeriesSignal::Mid
                } else {
                    SeriesSignal::Side
                };
                let (signal, active) = match b.target {
                    Target::Mid => (ms, i == 0),
                    Target::Side => (ms, i == 1),
                    Target::All => (ch(i), true),
                    Target::Channel(c) => (ch(i), c == i),
                };
                out.push(SeriesSlot {
                    band: band_no(b),
                    signal,
                    active,
                });
            }
        }
    } else {
        for c in 0..channels {
            for b in &moving {
                let active = match b.target {
                    Target::All => true,
                    Target::Channel(t) => t == c,
                    Target::Mid | Target::Side => false,
                };
                out.push(SeriesSlot {
                    band: band_no(b),
                    signal: ch(c),
                    active,
                });
            }
        }
    }
    out
}

impl DynEqMachine {
    /// 推論を通したバンドから作る（`gain` は出力の利得の倍率。表を作るときは何でもよい）。
    pub fn new(r: &Resolved, channels: usize, gain: f64, rate: u32) -> Result<Self, EngineError> {
        Self::with_quant(r, channels, gain, rate, Quant::FROZEN)
    }

    /// 格子と刻みを指定して作る（段 4 の計測用。操作は [`Quant::FROZEN`] の `new`）。
    pub fn with_quant(
        r: &Resolved,
        channels: usize,
        gain: f64,
        rate: u32,
        q: Quant,
    ) -> Result<Self, EngineError> {
        let width = if r.has_ms() && channels == 2 { 2 } else { 1 };
        let lane_count = channels / width.max(1);
        let mut bands = Vec::new();
        let mut band_of = Vec::with_capacity(r.bands.len());
        for b in &r.bands {
            match (&b.dynamic, b.sections.first()) {
                (Some(d), Some(base)) => {
                    band_of.push(Some(bands.len()));
                    bands.push(DynBand::new(d, *base, rate, q.step_db, q.grid.max(1))?);
                }
                _ => band_of.push(None),
            }
        }
        let mut lanes = Vec::with_capacity(lane_count);
        let mut state_len = 0;
        for lane in 0..lane_count {
            let mut at = 0usize;
            let mut idx = 0usize;
            let mut list = Vec::new();
            let mut moving = Vec::new();
            for (b, dyn_band) in r.bands.iter().zip(&band_of) {
                let signals: Vec<usize> = match (width, b.target) {
                    (2, Target::All) => vec![0, 1],
                    (2, Target::Channel(c)) => vec![c],
                    (2, Target::Mid) => vec![0],
                    (2, Target::Side) => vec![1],
                    (_, Target::All) => vec![0],
                    (_, Target::Channel(c)) if c == lane => vec![0],
                    _ => Vec::new(),
                };
                if signals.is_empty() {
                    continue;
                }
                let ms = matches!(b.target, Target::Mid | Target::Side);
                let mut slots = Vec::new();
                for &signal in &signals {
                    for s in &b.sections {
                        let m = dyn_band.map(|band| {
                            moving.push(Moving {
                                band,
                                signal,
                                ms,
                                det: 0,
                                sm: 0,
                                k: 0,
                                p: 0,
                            });
                            moving.len() - 1
                        });
                        slots.push(Slot {
                            section: *s,
                            moving: m,
                            signal,
                            at,
                            idx,
                        });
                        at += 4;
                        idx += 1;
                    }
                }
                list.push(LaneBand { ms, slots });
            }
            for m in &mut moving {
                m.det = at;
                m.sm = at + 4;
                m.k = at + 4 + Smoother::STATE;
                at += 4 + Smoother::STATE + 1;
                m.p = at;
                at += 1;
            }
            state_len = state_len.max(at);
            lanes.push(Lane {
                bands: list,
                moving,
                slots: idx,
            });
        }
        Ok(Self {
            channels,
            grid: q.grid.max(1),
            width,
            lanes,
            state_len,
            gain,
            bands,
        })
    }

    /// 組の幅。
    pub fn width(&self) -> usize {
        self.width
    }

    /// 係数のキャッシュの大きさの上限（バイト。`work_bytes`）。
    pub fn memo_bytes(&self) -> u64 {
        self.bands
            .iter()
            .map(|b| b.top as u64 * STEP_BYTES)
            .fold(0u64, u64::saturating_add)
    }
}

impl Stateful for DynEqMachine {
    fn channels(&self) -> usize {
        self.channels
    }

    fn lane_width(&self) -> usize {
        self.width
    }

    fn state_len(&self) -> usize {
        self.state_len
    }

    fn after(&self) -> u64 {
        0
    }

    /// 組の系列（M18 段 5。表示だけ）：動くバンド b の信号 i が b × 幅 ＋ i で、値は適用している段 k の利得の差
    /// `gain_of(k) − g0`（dB。符号つき・±30 に止めたあと・刻み Δ。格子の中は同じ値）。組にない（バンド, 信号）は 0。
    fn series(&self) -> usize {
        self.bands.len() * self.width
    }

    fn init(&self, _lane: usize, st: &mut [f64]) {
        st.fill(0.0);
    }

    fn run(&self, lane: usize, st: &mut [f64], pos: u64, input: &Feed<'_>, out: &mut Outs<'_, '_>) {
        let Some(l) = self.lanes.get(lane) else {
            return;
        };
        let m = input.len();
        let w = self.width.min(2);
        let xs = [input.eaten(0), input.eaten(1)];
        // 状態を手元に読む（式・順は `st` の上で回すのと同じ。終わりに書き戻す）
        let word = |i: usize| st.get(i).copied().unwrap_or(0.0);
        let quad = |at: usize| [word(at), word(at + 1), word(at + 2), word(at + 3)];
        let mut live: Vec<Live<'_>> = l
            .moving
            .iter()
            .filter_map(|d| {
                let band = self.bands.get(d.band)?;
                let k = word(d.k) as usize;
                Some(Live {
                    band,
                    signal: d.signal,
                    ms: d.ms,
                    det: quad(d.det),
                    y: [word(d.sm), word(d.sm + 1)],
                    k,
                    cur: band.section(k),
                    p: word(d.p),
                    series: d.band * self.width + d.signal,
                    delta: band.delta(k),
                })
            })
            .collect();
        if live.len() != l.moving.len() {
            return;
        }
        let mut cs: Vec<[f64; 4]> = vec![[0.0; 4]; l.slots];
        for b in &l.bands {
            for slot in &b.slots {
                if let Some(c) = cs.get_mut(slot.idx) {
                    *c = quad(slot.at);
                }
            }
        }
        // 系列：組にない（バンド, 信号）は 0（動くスロットの部分はサンプルごとに書く）
        if let Some(s) = out.series.as_mut() {
            for plane in s.iter_mut() {
                plane[..m].fill(0.0);
            }
        }
        let mut v = [0f64; 2];
        let mut phase = pos % self.grid;
        for t in 0..m {
            for (c, x) in xs.iter().enumerate().take(w) {
                v[c] = f64::from(x[t]);
            }
            if !live.is_empty() {
                // (1) 格子の先頭：前の格子の最大で平滑を 1 歩進め、段 k を決め直す（同じ段なら係数はそのまま）
                if phase == 0 {
                    for d in &mut live {
                        let x_l = d.band.curve.reduction_of(d.p);
                        d.band.smoother.step(&mut d.y, x_l);
                        d.p = 0.0;
                        let k = step_of(d.y[0], d.band.top, d.band.step_db);
                        if k != d.k {
                            d.k = k;
                            d.cur = d.band.section(k);
                            d.delta = d.band.delta(k);
                        }
                    }
                }
                if let Some(s) = out.series.as_mut() {
                    for d in &live {
                        if let Some(plane) = s.get_mut(d.series) {
                            plane[t] = d.delta;
                        }
                    }
                }
                // (2) 検出（EQ の入力）：格子の中の最大
                for d in &mut live {
                    let x = if d.ms {
                        if d.signal == 0 {
                            (v[0] + v[1]) * 0.5
                        } else {
                            (v[0] - v[1]) * 0.5
                        }
                    } else {
                        v[d.signal]
                    };
                    let s = d.band.side.step(&mut d.det, x);
                    d.p = math::max(d.p, s.abs());
                }
            }
            phase += 1;
            if phase == self.grid {
                phase = 0;
            }
            // (3) バンドの列（EqMachine と同じ順・同じ式）
            let mut ms = false;
            for b in &l.bands {
                if w == 2 && b.ms != ms {
                    let (x0, x1) = (v[0], v[1]);
                    if b.ms {
                        v[0] = (x0 + x1) * 0.5;
                        v[1] = (x0 - x1) * 0.5;
                    } else {
                        v[0] = x0 + x1;
                        v[1] = x0 - x1;
                    }
                    ms = b.ms;
                }
                for slot in &b.slots {
                    let section = match slot.moving.and_then(|j| live.get(j)) {
                        Some(d) => &d.cur,
                        None => &slot.section,
                    };
                    if let Some(c) = cs.get_mut(slot.idx) {
                        let x = v[slot.signal];
                        v[slot.signal] = df1(section, c, x);
                    }
                }
            }
            if ms {
                let (x0, x1) = (v[0], v[1]);
                v[0] = x0 + x1;
                v[1] = x0 - x1;
            }
            if let Some(o) = out.audio.as_mut() {
                for (c, plane) in o.iter_mut().enumerate().take(w) {
                    plane[t] = (v[c] * self.gain) as f32;
                }
            }
        }
        // 書き戻す
        let mut put = |at: usize, vals: &[f64]| {
            if let Some(dst) = st.get_mut(at..at + vals.len()) {
                dst.copy_from_slice(vals);
            }
        };
        for b in &l.bands {
            for slot in &b.slots {
                if let Some(c) = cs.get(slot.idx) {
                    put(slot.at, c);
                }
            }
        }
        for (d, live) in l.moving.iter().zip(&live) {
            put(d.det, &live.det);
            put(d.sm, &live.y);
            put(d.k, &[live.k as f64]);
            put(d.p, &[live.p]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::audio::eq::{Dynamic, ResolvedDynamic};

    fn d(range_db: f64, gain_db: f64) -> ResolvedDynamic {
        ResolvedDynamic {
            kind: BandType::Bell,
            w0: 0.1,
            q: 1.0,
            fs: 48_000.0,
            gain_db,
            dynamic: Dynamic {
                range_db,
                ..crate::ops::audio::eq::DYN_DEFAULT
            },
        }
    }

    /// 段は ⌊y / Δ + 0.5⌋ で、上限で止まる。利得は幅の向きへ |幅| まで動き、±30 dB に止まる。
    #[test]
    fn steps_and_gains() {
        assert_eq!(step_of(0.0, 120, DYN_STEP_DB), 0);
        assert_eq!(step_of(0.024, 120, DYN_STEP_DB), 0);
        assert_eq!(step_of(0.025, 120, DYN_STEP_DB), 1);
        assert_eq!(step_of(f64::NAN, 120, DYN_STEP_DB), 0);
        assert_eq!(step_of(1e9, 120, DYN_STEP_DB), 120);
        assert_eq!(top_step(&d(-6.0, 0.0), DYN_STEP_DB), 120);
        assert_eq!(top_step(&d(6.0, 0.0), DYN_STEP_DB), 120);
        assert_eq!(gain_of(&d(-6.0, 2.0), 0, DYN_STEP_DB), 2.0);
        assert_eq!(gain_of(&d(-6.0, 2.0), 120, DYN_STEP_DB), -4.0);
        assert_eq!(gain_of(&d(6.0, 2.0), 120, DYN_STEP_DB), 8.0);
        assert_eq!(gain_of(&d(30.0, 20.0), 600, DYN_STEP_DB), GAIN_MAX);
        assert_eq!(gain_of(&d(-30.0, -20.0), 600, DYN_STEP_DB), -GAIN_MAX);
        // レベル 0 の設計は動いていないときの段とビット単位で同じ
        let r = d(-6.0, 3.0);
        assert_eq!(
            design(&r, gain_of(&r, 0, DYN_STEP_DB)),
            biquad::peaking(0.1, 1.0, 3.0)
        );
    }
}
