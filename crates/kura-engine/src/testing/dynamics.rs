//! 試験用のダイナミクスの操作（M18 段 1。登録しない。docs/editing.md §18.8）：`test.dyn` v1 と、その状態の表の内部用の解析
//! `test.dyn_state` v1。包絡線の部品（`audio::dynamics`）を状態の表に載せ、読み直す過去（先読み）・表示だけの系列（圧縮量）・
//! 利得の計算の形（測りのための ①〜④）を、実物の `audio.compress`（段 2）の前に確かめて測るためのもの。
//!
//! - 組：M/S（2 チャンネルだけ）なら 2 チャンネルが 1 組で検出の信号は M・S、リンク（λ > 0）なら全チャンネルが 1 組、ほかは
//!   チャンネルごと。
//! - 検出の信号ごとに、食べた入力 x（M/S なら M・S）から s = サイドチェーンのフィルタ(x)（帰還型は s ← g₋₁·s）、
//!   e = 検出(s)、組の e をリンクし、x_L = 曲線(dB(e))、y = 平滑(x_L)、g = 10^(−y/20)。
//! - 出力 i（入力 i + L を食べたとき）= mix·(makeup·x(i)·g) + (1 − mix)·x(i)。x(i) は遅らせた入力で、読み直す過去
//!   （`Stateful::history` = L）から読む。M/S は M・S に掛けて L・R に戻す。系列 i = 0 − y（dB。検出の信号ごと）。
//! - 利得の計算の形（[`GainForm`]）：① `exact` は毎標本 `math` の log10・pow、② `skip` はしきい値・ニーの下（e が
//!   10^(onset/20) 以下）で log を、y = 0 で pow を省く、③ `approx` は ② ＋ `math::log2_approx`・`exp2_approx`、④ `decimate`
//!   は絶対位置の 16 フレームの格子ごとに、格子の中の e の最大から x_L・y（係数は 16 倍の時間で）・g を求め、次の格子で前の
//!   g から直線で補う（最大 32 フレーム遅れる）。
//! - 状態は検出の信号ごとの (RMS の 2 乗平均, y, hold の残り, g₋₁, 格子の e の最大, 補う g の始め, 終わり, サイドチェーンの
//!   段の状態) で、表の解析の引数は状態に効くもの（makeup・mix のほかすべて）。
//! - 比 1（`limit` でない）・makeup 0 dB・mix 1 なら入力のまま（`Identity`。解析を申告しない）。
//! - [`reference`] は全体を先頭から順に流す素朴な参照（テストの正。`audio::state`・`audio::dynamics` を使わずに書いた）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::analysis::{Analysis, AnalysisExample, AnalyzeCx, AudioStream, Estimate, Need};
use crate::audio::biquad::{Section, df1};
use crate::audio::dynamics::{
    Curve, Detection, Detector, SideFilter, Smoother, frames_of, from_ms, level_db,
    level_db_approx, link, reduction_gain, reduction_gain_approx, to_ms,
};
use crate::audio::state::{
    Feed, Outs, STATE_GRID, StateTable, Stateful, StatefulKernel, TableBuilder, stateful_work,
    table_estimate, table_stream,
};
use crate::audio::{AudioKernel, Identity, render_all};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::mapping::{SpaceMap, TimeMap};
use crate::math;
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::audio::eq::{Band, BandType, EqParams, Phase, band, resolve};
use crate::ops::util::{audio_of, audio_shape};
use crate::render::region::{Area, Reach};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::{InputGen, NonFiniteSample};
use crate::value::{AUDIO_CHUNK, Audio, Value};

/// 操作の ID。
pub const OP_ID: &str = "test.dyn";
/// 表の解析の ID。
pub const STATE_ID: &str = "test.dyn_state";

/// ④ の格子（フレーム。絶対位置）。
pub const DECIMATE: u64 = 16;

/// 表を解いた回数（状態に効く引数の正規の JSON ごと）。測り（鎖の流し解きの数）とテストが使う。
static SOLVES: std::sync::Mutex<std::collections::BTreeMap<String, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn solve_key(p: &DynStateParams) -> String {
    serde_json::to_string(p).unwrap_or_default()
}

fn count_solve(p: &DynStateParams) {
    if let Ok(mut m) = SOLVES.lock() {
        *m.entry(solve_key(p)).or_default() += 1;
    }
}

/// 引数 `p` の表を解いた回数（このプロセスで）。
pub fn solves(p: &DynStateParams) -> u64 {
    SOLVES
        .lock()
        .map(|m| m.get(&solve_key(p)).copied().unwrap_or(0))
        .unwrap_or(0)
}

/// 解き終えたら数える流れ。
struct Counted {
    inner: Box<dyn AudioStream>,
    params: DynStateParams,
}

impl AudioStream for Counted {
    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        cx: &AnalyzeCx<'_>,
    ) -> Result<(), EngineError> {
        self.inner.feed(start, planes, cx)
    }

    fn finish(
        self: Box<Self>,
        end: &crate::audio::stream::StreamEnd,
        cx: &AnalyzeCx<'_>,
    ) -> Result<crate::analysis::AnyOutput, EngineError> {
        let out = self.inner.finish(end, cx)?;
        count_solve(&self.params);
        Ok(out)
    }
}

/// 利得の計算の形（測りのため。段 2 で 1 つに決める）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GainForm {
    /// ① 毎標本 `math` の log10・pow。
    #[default]
    Exact,
    /// ② しきい値・ニーの下と圧縮量 0 で省く。
    Skip,
    /// ③ ② ＋ 近似の log2・exp2。
    Approx,
    /// ④ 16 フレームの格子ごとに求めて補う。
    Decimate,
}

/// 状態に効く引数（表の解析の引数）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DynStateParams {
    pub detection: Detection,
    /// RMS の窓の時定数（ms）。
    pub rms_ms: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub hold_ms: f64,
    /// 入力に応じた release の速い側（ms。0 は使わない）。
    pub program_release_ms: f64,
    /// 入力に応じた release が速い側になる圧縮量（dB）。
    pub program_depth_db: f64,
    /// リンク（0〜1）。
    pub link: f64,
    pub mid_side: bool,
    /// サイドチェーンのフィルタのバンド（`audio.eq` のバンド。チャンネルの指定は見ない）。
    pub sidechain: Vec<Band>,
    /// 先読み（フレーム）。
    pub lookahead: u64,
    pub threshold_db: f64,
    pub ratio: f64,
    /// 比 ∞（リミッターの形）。
    pub limit: bool,
    pub knee_db: f64,
    pub range_db: f64,
    /// 帰還型（1 標本前の利得を検出の信号に掛ける）。
    pub feedback: bool,
    pub form: GainForm,
    /// 小さい圧縮量を 0 にする境（dB。0 は使わない）。
    pub snap_db: f64,
    /// 表の格子（フレーム）。
    pub grid: u64,
}

impl Default for DynStateParams {
    fn default() -> Self {
        Self {
            detection: Detection::Peak,
            rms_ms: 10.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            hold_ms: 0.0,
            program_release_ms: 0.0,
            program_depth_db: 6.0,
            link: 0.0,
            mid_side: false,
            sidechain: Vec::new(),
            lookahead: 0,
            threshold_db: -20.0,
            ratio: 4.0,
            limit: false,
            knee_db: 0.0,
            range_db: 100.0,
            feedback: false,
            form: GainForm::Exact,
            snap_db: 0.0,
            grid: STATE_GRID,
        }
    }
}

fn f(min: f64, max: f64, step: f64) -> ParamKind {
    ParamKind::Float { min, max, step }
}

/// 状態に効く引数の記述（操作と解析で同じ）。
fn state_specs() -> Vec<crate::op::ParamSpec> {
    vec![
        spec(
            "detection",
            ParamKind::Enum {
                values: &["peak", "rms"],
            },
            Unit::None,
            json!("peak"),
        ),
        spec("rmsMs", f(0.0, 1_000.0, 0.1), Unit::Ms, json!(10.0)),
        spec("attackMs", f(0.0, 1_000.0, 0.01), Unit::Ms, json!(10.0)),
        spec("releaseMs", f(0.0, 10_000.0, 0.1), Unit::Ms, json!(100.0)),
        spec("holdMs", f(0.0, 1_000.0, 0.1), Unit::Ms, json!(0.0)),
        spec(
            "programReleaseMs",
            f(0.0, 10_000.0, 0.1),
            Unit::Ms,
            json!(0.0),
        ),
        spec("programDepthDb", f(0.1, 60.0, 0.1), Unit::Db, json!(6.0)),
        spec("link", f(0.0, 1.0, 0.01), Unit::None, json!(0.0)),
        spec("midSide", ParamKind::Bool, Unit::None, json!(false)),
        spec("sidechain", ParamKind::EqBands, Unit::None, json!([])),
        spec(
            "lookahead",
            ParamKind::Int {
                min: 0,
                max: 8_192,
                step: 1,
            },
            Unit::Samples,
            json!(0),
        ),
        spec("thresholdDb", f(-96.0, 0.0, 0.1), Unit::Db, json!(-20.0)),
        spec("ratio", f(1.0, 100.0, 0.1), Unit::Times, json!(4.0)),
        spec("limit", ParamKind::Bool, Unit::None, json!(false)),
        spec("kneeDb", f(0.0, 48.0, 0.1), Unit::Db, json!(0.0)),
        spec("rangeDb", f(0.0, 100.0, 0.1), Unit::Db, json!(100.0)),
        spec("feedback", ParamKind::Bool, Unit::None, json!(false)),
        spec(
            "form",
            ParamKind::Enum {
                values: &["exact", "skip", "approx", "decimate"],
            },
            Unit::None,
            json!("exact"),
        ),
        spec("snapDb", f(0.0, 1.0, 0.000_001), Unit::Db, json!(0.0)),
        spec(
            "grid",
            ParamKind::Int {
                min: 1,
                max: 1 << 20,
                step: 1,
            },
            Unit::Samples,
            json!(STATE_GRID),
        ),
    ]
}

impl OpParams for DynStateParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: state_specs(),
        }
    }
}

/// 操作の引数（状態に効く引数 ＋ makeup・mix）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DynParams {
    pub detection: Detection,
    pub rms_ms: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub hold_ms: f64,
    pub program_release_ms: f64,
    pub program_depth_db: f64,
    pub link: f64,
    pub mid_side: bool,
    pub sidechain: Vec<Band>,
    pub lookahead: u64,
    pub threshold_db: f64,
    pub ratio: f64,
    pub limit: bool,
    pub knee_db: f64,
    pub range_db: f64,
    pub feedback: bool,
    pub form: GainForm,
    pub snap_db: f64,
    pub grid: u64,
    /// 出力の利得（dB。表の外）。
    pub makeup_db: f64,
    /// 混ぜる割合（0〜1。表の外）。
    pub mix: f64,
}

impl DynParams {
    /// 状態に効く引数を既定の値から作る（makeup 0 dB・mix 1）。
    pub fn of(s: &DynStateParams) -> Self {
        Self {
            detection: s.detection,
            rms_ms: s.rms_ms,
            attack_ms: s.attack_ms,
            release_ms: s.release_ms,
            hold_ms: s.hold_ms,
            program_release_ms: s.program_release_ms,
            program_depth_db: s.program_depth_db,
            link: s.link,
            mid_side: s.mid_side,
            sidechain: s.sidechain.clone(),
            lookahead: s.lookahead,
            threshold_db: s.threshold_db,
            ratio: s.ratio,
            limit: s.limit,
            knee_db: s.knee_db,
            range_db: s.range_db,
            feedback: s.feedback,
            form: s.form,
            snap_db: s.snap_db,
            grid: s.grid,
            makeup_db: 0.0,
            mix: 1.0,
        }
    }

    /// 状態に効く引数。
    pub fn state(&self) -> DynStateParams {
        DynStateParams {
            detection: self.detection,
            rms_ms: self.rms_ms,
            attack_ms: self.attack_ms,
            release_ms: self.release_ms,
            hold_ms: self.hold_ms,
            program_release_ms: self.program_release_ms,
            program_depth_db: self.program_depth_db,
            link: self.link,
            mid_side: self.mid_side,
            sidechain: self.sidechain.clone(),
            lookahead: self.lookahead,
            threshold_db: self.threshold_db,
            ratio: self.ratio,
            limit: self.limit,
            knee_db: self.knee_db,
            range_db: self.range_db,
            feedback: self.feedback,
            form: self.form,
            snap_db: self.snap_db,
            grid: self.grid,
        }
    }

    /// 何も変えない引数か（比 1・makeup 0 dB・mix 1）。
    pub fn is_identity(&self) -> bool {
        !self.limit && self.ratio == 1.0 && self.makeup_db == 0.0 && self.mix == 1.0
    }
}

impl OpParams for DynParams {
    fn schema() -> ParamSchema {
        let mut params = state_specs();
        params.push(spec("makeupDb", f(-24.0, 24.0, 0.1), Unit::Db, json!(0.0)));
        params.push(spec("mix", f(0.0, 1.0, 0.01), Unit::None, json!(1.0)));
        ParamSchema { params }
    }
}

/// サイドチェーンのバンドを段にする（`audio.eq` の推論の扱い。1 チャンネルとして解き、全バンドの段を順に）。
pub fn sidechain_sections(bands: &[Band], rate: u32) -> Result<Vec<Section>, Issues> {
    if bands.is_empty() {
        return Ok(Vec::new());
    }
    let p = EqParams {
        bands: bands.to_vec(),
        phase: Phase::Minimum,
        gain_db: 0.0,
    };
    let r = resolve(&p, rate, 1).map_err(|e| {
        let mut out = Issues::none();
        for i in e.0 {
            out.push(i.param("sidechain"));
        }
        out
    })?;
    Ok(r.bands.into_iter().flat_map(|b| b.sections).collect())
}

/// 検出の信号ごとの状態の語（サイドチェーンの段の状態はこの後ろ）。
const MS: usize = 0;
const Y: usize = 1;
const HOLD: usize = 2;
const GFB: usize = 3;
const BMAX: usize = 4;
const G0: usize = 5;
const G1: usize = 6;
const BASE: usize = 7;

/// 状態を運ぶ処理（`audio::state::Stateful`）。
pub struct Dyn {
    channels: usize,
    width: usize,
    ms: bool,
    link: f64,
    det: Detector,
    side: SideFilter,
    curve: Curve,
    onset: f64,
    smooth: Smoother,
    smooth16: Smoother,
    form: GainForm,
    feedback: bool,
    lookahead: u64,
    makeup: f64,
    mix: f64,
}

impl Dyn {
    /// 処理を作る（`makeup`（倍率）・`mix` は出力だけに効く。表を作るときは何でもよい）。
    pub fn new(
        channels: usize,
        rate: u32,
        p: &DynStateParams,
        makeup: f64,
        mix: f64,
    ) -> Result<Self, EngineError> {
        let sections = sidechain_sections(&p.sidechain, rate)
            .map_err(|e| EngineError::Internal(format!("{OP_ID} のサイドチェーン：{e:?}")))?;
        let ms = p.mid_side && channels == 2;
        let width = if ms || (p.link > 0.0 && channels > 1) {
            channels.max(1)
        } else {
            1
        };
        let ratio = if p.limit { f64::INFINITY } else { p.ratio };
        let curve = Curve::new(p.threshold_db, ratio, p.knee_db, p.range_db);
        let hold = frames_of(p.hold_ms / 1_000.0, rate);
        let (a, r) = (p.attack_ms / 1_000.0, p.release_ms / 1_000.0);
        let mut smooth = Smoother::new(a, r, hold, p.snap_db, rate);
        let d = DECIMATE as f64;
        let mut smooth16 = Smoother::new(a / d, r / d, hold / DECIMATE, p.snap_db, rate);
        if p.program_release_ms > 0.0 {
            let fast = p.program_release_ms / 1_000.0;
            smooth = smooth.with_program_release(fast, p.program_depth_db, rate);
            smooth16 = smooth16.with_program_release(fast / d, p.program_depth_db, rate);
        }
        Ok(Self {
            channels,
            width,
            ms,
            link: p.link,
            det: Detector::new(p.detection, p.rms_ms / 1_000.0, rate),
            side: SideFilter::new(sections),
            curve,
            onset: math::db_to_gain(curve.onset_db()),
            smooth,
            smooth16,
            form: p.form,
            feedback: p.feedback,
            lookahead: p.lookahead,
            makeup,
            mix,
        })
    }

    /// 組の幅。
    pub fn width(&self) -> usize {
        self.width
    }

    fn per(&self) -> usize {
        BASE + self.side.state_len()
    }

    /// 1 つの検出の信号の利得の計算（x_L → y → g。④ は絶対位置 `p` の格子で）。`st` はその信号の状態。
    #[inline]
    fn gain(&self, st: &mut [f64], e: f64, p: u64) -> (f64, f64) {
        match self.form {
            GainForm::Exact => {
                let xl = self.curve.reduction(level_db(e));
                let y = self.smooth.step(&mut st[Y..=HOLD], xl);
                (y, reduction_gain(y))
            }
            GainForm::Skip => {
                let xl = if e <= self.onset {
                    0.0
                } else {
                    self.curve.reduction(level_db(e))
                };
                let y = self.smooth.step(&mut st[Y..=HOLD], xl);
                (y, if y == 0.0 { 1.0 } else { reduction_gain(y) })
            }
            GainForm::Approx => {
                let xl = if e <= self.onset {
                    0.0
                } else {
                    self.curve.reduction(level_db_approx(e))
                };
                let y = self.smooth.step(&mut st[Y..=HOLD], xl);
                (
                    y,
                    if y == 0.0 {
                        1.0
                    } else {
                        reduction_gain_approx(y)
                    },
                )
            }
            GainForm::Decimate => {
                st[BMAX] = math::max(st[BMAX], e);
                let phase = p % DECIMATE;
                let k = (phase + 1) as f64 / DECIMATE as f64;
                let g = st[G0] + (st[G1] - st[G0]) * k;
                if phase == DECIMATE - 1 {
                    let xl = self.curve.reduction(level_db(st[BMAX]));
                    let y = self.smooth16.step(&mut st[Y..=HOLD], xl);
                    st[G0] = st[G1];
                    st[G1] = reduction_gain(y);
                    st[BMAX] = 0.0;
                }
                (st[Y], g)
            }
        }
    }
}

impl Stateful for Dyn {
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
            let s = &mut st[c * per..(c + 1) * per];
            s[GFB] = 1.0;
            s[G0] = 1.0;
            s[G1] = 1.0;
        }
    }

    fn run(
        &self,
        _lane: usize,
        st: &mut [f64],
        pos: u64,
        input: &Feed<'_>,
        out: &mut Outs<'_, '_>,
    ) {
        let w = input.width();
        let per = self.per();
        let l = self.lookahead as usize;
        let past = input.past();
        let mut v = vec![0f64; w];
        let mut e = vec![0f64; w];
        let mut y = vec![0f64; w];
        let mut g = vec![0f64; w];
        for t in 0..input.len() {
            let p = pos + t as u64;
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
            link(&mut e, self.link);
            for c in 0..w {
                let s = &mut st[c * per..(c + 1) * per];
                (y[c], g[c]) = self.gain(s, e[c], p);
                s[GFB] = g[c];
            }
            if let Some(o) = out.audio.as_mut() {
                for (c, x) in v.iter_mut().enumerate() {
                    *x = f64::from(input.with_past(c)[past + t - l]);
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
                        f64::from(input.with_past(c)[past + t - l])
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

/// 表の解析（内部用）。
pub struct DynState;

impl Analysis for DynState {
    const ID: &'static str = STATE_ID;
    const VERSION: u16 = 1;
    const ACCEPTS: &'static [ValueKind] = &[ValueKind::Audio];
    const NUMERIC: Numeric = Numeric::Float;
    const INTERNAL: bool = true;
    type Params = DynStateParams;
    type Output = StateTable;

    fn run(p: &DynStateParams, v: &Value, cx: &AnalyzeCx<'_>) -> Result<StateTable, EngineError> {
        let Value::Audio(a) = v else {
            return Err(EngineError::Internal(format!(
                "{STATE_ID} の入力が音声ではありません"
            )));
        };
        let m = Dyn::new(a.channels(), a.rate(), p, 1.0, 1.0)?;
        let t = TableBuilder::solve(Arc::new(m), p.grid, v, cx)?;
        count_solve(p);
        Ok(t)
    }

    fn stream(p: &DynStateParams, input: &Shape) -> Option<Box<dyn AudioStream>> {
        let Shape::Audio { rate, channels, .. } = *input else {
            return None;
        };
        let m = Dyn::new(usize::from(channels), rate, p, 1.0, 1.0).ok()?;
        let inner = table_stream(Arc::new(m), p.grid, input)?;
        Some(Box::new(Counted {
            inner,
            params: p.clone(),
        }))
    }

    fn examples() -> Vec<AnalysisExample<DynStateParams>> {
        DynOp::examples()
            .into_iter()
            .filter(|e| !e.params.is_identity())
            .map(|e| AnalysisExample {
                name: e.name,
                params: e.params.state(),
                input: e.inputs[0].clone(),
            })
            .collect()
    }

    fn estimate(p: &DynStateParams, input: &Shape) -> Estimate {
        let Shape::Audio { rate, channels, .. } = *input else {
            return Estimate::default();
        };
        let Ok(m) = Dyn::new(usize::from(channels), rate, p, 1.0, 1.0) else {
            return Estimate::default();
        };
        let lanes = (usize::from(channels) / m.width().max(1)) as u64;
        table_estimate(p.grid, input, lanes, m.state_len() as u64, 8)
    }
}

/// 操作。
pub struct DynOp;

impl DynOp {
    /// 核（表を申告して受け取る。何も変えない引数は `Identity`）。
    fn kernel(
        p: &DynParams,
        input: &Value,
        cx: &mut ApplyCx<'_>,
    ) -> Result<Box<dyn AudioKernel>, EngineError> {
        let audio = audio_of(input, Self::ID)?;
        if p.is_identity() {
            return Ok(Box::new(Identity(audio.clone())));
        }
        let table = cx.analysis::<DynState>(0, input, &p.state())?;
        if table.non_finite() {
            cx.warn(Issue::warning(
                IssueCode::NonFiniteSamples,
                "NaN・∞ の標本を 0 として検出し、その位置は元の値のまま出しました",
            ));
        }
        let m = Dyn::new(
            audio.channels(),
            audio.rate(),
            &p.state(),
            math::db_to_gain(p.makeup_db),
            p.mix,
        )?;
        Ok(Box::new(StatefulKernel::new(
            Arc::new(m),
            p.grid,
            table,
            audio.clone(),
        )?))
    }

    /// 長さの決まった音声の形なら（チャンネルの数, 長さ）。
    fn exact(inputs: &[Shape]) -> Option<(usize, u64)> {
        match inputs.first().and_then(audio_shape) {
            Some((_, ch, Dim::Exact(n))) => Some((usize::from(ch), n)),
            _ => None,
        }
    }
}

impl Op for DynOp {
    const ID: &'static str = OP_ID;
    const VERSION: u16 = 1;
    type Params = DynParams;
    const NEEDS: &'static [(&'static str, u16)] = &[(STATE_ID, 1)];

    fn needs(p: &DynParams, _inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        if p.is_identity() {
            return Ok(Vec::new());
        }
        Ok(vec![Need::of::<DynState>(0, &p.state())?])
    }

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "audio",
                accepts: &[ValueKind::Audio],
            }],
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn infer(p: &DynParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Some((rate, channels, frames)) = audio_shape(&inputs[0]) else {
            return Err(Issues::none());
        };
        if p.mid_side && channels != 2 {
            return Err(Issues::one(
                Issue::error(
                    IssueCode::OutOfRange,
                    format!("M/S は 2 チャンネルだけです（{channels} チャンネル）"),
                )
                .param("midSide"),
            ));
        }
        sidechain_sections(&p.sidechain, rate)?;
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: frames
                .max()
                .saturating_mul(u64::from(channels))
                .saturating_mul(32),
        })
    }

    fn apply(
        p: &DynParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let audio = audio_of(inputs[0], Self::ID)?;
        if p.is_identity() {
            return Ok(Applied::value(Value::Audio(audio.clone())));
        }
        let k = Self::kernel(p, inputs[0], cx)?;
        Ok(Applied::value(render_all(
            k.as_ref(),
            audio.meta.clone(),
            cx.mon,
        )?))
    }

    fn audio_kernel(
        p: &DynParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>> {
        Some(Self::kernel(p, inputs[0], cx))
    }

    fn work_bytes(p: &Self::Params, inputs: &[Shape], out: &Shape) -> Work {
        let (rate, channels) = inputs
            .first()
            .and_then(audio_shape)
            .map_or((48_000, 1), |(r, c, _)| (r, usize::from(c)));
        let Ok(m) = Dyn::new(channels, rate, &p.state(), 1.0, 1.0) else {
            return Work::default();
        };
        let w = m.width().max(1);
        stateful_work(
            out,
            w as u64,
            (channels / w) as u64,
            m.state_len() as u64,
            p.lookahead,
        )
    }

    fn reach(p: &DynParams, inputs: &[Shape]) -> Reach {
        match (p.is_identity(), Self::exact(inputs)) {
            (true, _) => Reach::SameTime,
            (false, Some((_, n))) => Reach::Prefix {
                after: p.lookahead,
                frames: n,
            },
            _ => Reach::Global,
        }
    }

    fn audio_reach(p: &DynParams, inputs: &[Shape]) -> Reach {
        match (p.is_identity(), Self::exact(inputs)) {
            (true, _) => Reach::SameTime,
            (false, Some((_, n))) => Reach::Aligned {
                grid: p.grid,
                before: 0,
                after: p.lookahead,
                frames: n,
            },
            _ => Reach::Global,
        }
    }

    fn audio_length_change(
        old: &DynParams,
        new: &DynParams,
        _old_in: &[Shape],
        _new_in: &[Shape],
    ) -> Option<Area> {
        (old == new).then_some(Area::Empty)
    }

    fn examples() -> Vec<Example<DynParams>> {
        let base = DynParams {
            attack_ms: 1.0,
            release_ms: 50.0,
            threshold_db: -12.0,
            knee_db: 6.0,
            ..DynParams::of(&DynStateParams::default())
        };
        let noise = |rate, channels, frames, seed| InputGen::AudioNoise {
            rate,
            channels,
            frames,
            seed,
        };
        let ex = |name, params, input| Example {
            name,
            params,
            inputs: vec![input],
        };
        vec![
            ex("peak-stereo", base.clone(), noise(48_000, 2, 20_000, 91)),
            // RMS・リンク 50%・先読み・C を割り切らない格子（3·4,096）・hold・makeup・mix
            ex(
                "rms-link-lookahead-small-grid",
                DynParams {
                    detection: Detection::Rms,
                    rms_ms: 5.0,
                    link: 0.5,
                    lookahead: 37,
                    grid: 3 * 4_096,
                    hold_ms: 2.0,
                    makeup_db: 3.0,
                    mix: 0.8,
                    ..base.clone()
                },
                noise(8_000, 2, 40_000, 92),
            ),
            // M/S・サイドチェーンのフィルタ・入力に応じた release
            ex(
                "mid-side-sidechain-program",
                DynParams {
                    mid_side: true,
                    sidechain: vec![
                        band(BandType::LowCut, 200.0, 0.0, 0.707),
                        band(BandType::Bell, 3_000.0, 6.0, 1.0),
                    ],
                    program_release_ms: 20.0,
                    program_depth_db: 6.0,
                    release_ms: 400.0,
                    lookahead: 9,
                    grid: 10_000,
                    ..base.clone()
                },
                noise(44_100, 2, 30_000, 93),
            ),
            // 帰還型・比 ∞・range
            ex(
                "feedback-limit-range",
                DynParams {
                    feedback: true,
                    limit: true,
                    threshold_db: -6.0,
                    knee_db: 0.0,
                    range_db: 12.0,
                    grid: 5_000,
                    ..base.clone()
                },
                noise(22_050, 1, 12_000, 94),
            ),
            // C より大きい格子（2C）でチャンクの境をまたぐ
            ex(
                "large-grid-crosses-chunks",
                DynParams {
                    lookahead: 5,
                    grid: 2 * AUDIO_CHUNK as u64,
                    ..base.clone()
                },
                noise(8_000, 2, 140_001, 95),
            ),
            // 格子 1（すべてのフレームに状態）
            ex(
                "grid-one",
                DynParams {
                    grid: 1,
                    lookahead: 3,
                    ..base.clone()
                },
                noise(22_050, 1, 3_000, 96),
            ),
            // 先読みが入力より長い（終わりの後ろの 0 で流し切る）・リンク 100%・3 チャンネル
            ex(
                "lookahead-past-the-end",
                DynParams {
                    lookahead: 4_096,
                    grid: 1_000,
                    link: 1.0,
                    ..base.clone()
                },
                noise(44_100, 3, 3_000, 97),
            ),
            // NaN・∞ を含む：0 として検出し、その位置は元の値のまま（警告）
            ex(
                "non-finite-samples",
                DynParams {
                    grid: 4_000,
                    lookahead: 2,
                    ..base.clone()
                },
                InputGen::NonFinite {
                    base: Box::new(noise(8_000, 2, 9_000, 98)),
                    at: vec![
                        (0, 10, NonFiniteSample::Nan),
                        (1, 4_000, NonFiniteSample::Inf),
                        (0, 8_999, NonFiniteSample::NegInf),
                    ],
                },
            ),
            // 利得の計算の形 ②〜④（④ は 16 を割り切らない格子で絶対位置の格子を確かめる）
            ex(
                "form-skip-snap",
                DynParams {
                    form: GainForm::Skip,
                    snap_db: 0.001,
                    grid: 7_000,
                    ..base.clone()
                },
                noise(48_000, 2, 15_000, 99),
            ),
            ex(
                "form-approx",
                DynParams {
                    form: GainForm::Approx,
                    detection: Detection::Rms,
                    lookahead: 11,
                    grid: 6_000,
                    ..base.clone()
                },
                noise(48_000, 2, 15_000, 100),
            ),
            ex(
                "form-decimate",
                DynParams {
                    form: GainForm::Decimate,
                    lookahead: 20,
                    grid: 1_000,
                    hold_ms: 1.0,
                    ..base.clone()
                },
                noise(8_000, 1, 10_000, 101),
            ),
            // 何も変えない（Identity。申告しない）
            ex(
                "identity",
                DynParams { ratio: 1.0, ..base },
                noise(8_000, 2, 5_000, 102),
            ),
        ]
    }
}

/// 出力の平面と系列の平面の組（[`reference`] の戻り値）。
pub type Planes2 = (Vec<Vec<f32>>, Vec<Vec<f32>>);

/// 素朴な参照（テストの正）：全体を先頭から順に 1 標本ずつ流す。`audio::state`・`audio::dynamics` を使わない（サイドチェーン
/// の段は `audio.eq` と同じ DF-I、係数は `sidechain_sections`）。有限でない入力は 0 として食べ、出力のその位置は元の値。
/// 戻り値は（出力の平面, 系列の平面（組 k の i 本目は k·w + i））。
#[allow(clippy::too_many_lines)]
pub fn reference(p: &DynParams, a: &Audio) -> Result<Planes2, EngineError> {
    let channels = a.channels();
    let n = a.frames();
    let rate = a.rate();
    let mut x = vec![vec![0f32; n]; channels];
    for (ch, plane) in x.iter_mut().enumerate() {
        a.read(ch, 0, plane)?;
    }
    if p.is_identity() {
        return Ok((x, Vec::new()));
    }
    let sections = sidechain_sections(&p.sidechain, rate)
        .map_err(|e| EngineError::Internal(format!("{e:?}")))?;
    let ms = p.mid_side && channels == 2;
    let w = if ms || (p.link > 0.0 && channels > 1) {
        channels.max(1)
    } else {
        1
    };
    let l = p.lookahead as usize;
    let fs = f64::from(rate.max(1));
    let alpha = |sec: f64| {
        let k = sec * fs;
        if k.is_finite() && k > 0.0 {
            math::exp(-1.0 / k)
        } else {
            0.0
        }
    };
    let dec = p.form == GainForm::Decimate;
    let tdiv = if dec { DECIMATE as f64 } else { 1.0 };
    let a_rms = alpha(p.rms_ms / 1_000.0);
    let a_att = alpha(p.attack_ms / 1_000.0 / tdiv);
    let a_rel = alpha(p.release_ms / 1_000.0 / tdiv);
    let (a_deep, depth) = if p.program_release_ms > 0.0 {
        (
            alpha(p.program_release_ms / 1_000.0 / tdiv),
            p.program_depth_db,
        )
    } else {
        (a_rel, 0.0)
    };
    let hold_frames = {
        let k = p.hold_ms / 1_000.0 * fs;
        if k.is_finite() && k > 0.0 {
            math::min(k.floor(), 9.0e15) as u64
        } else {
            0
        }
    };
    let hold = if dec {
        hold_frames / DECIMATE
    } else {
        hold_frames
    } as f64;
    let slope = if p.limit {
        1.0
    } else if p.ratio > 1.0 {
        1.0 - 1.0 / p.ratio
    } else {
        0.0
    };
    let knee = math::max(p.knee_db, 0.0);
    let range = math::max(p.range_db, 0.0);
    let snap = math::max(p.snap_db, 0.0);
    let onset_db = p.threshold_db - 0.5 * knee;
    let onset = math::db_to_gain(onset_db);
    let curve = |lv: f64| {
        let d = lv - p.threshold_db;
        let r = if 2.0 * d <= -knee {
            0.0
        } else if knee > 0.0 && 2.0 * d < knee {
            let u = d + 0.5 * knee;
            slope * (u * u) / (2.0 * knee)
        } else {
            slope * d
        };
        if r > range { range } else { r }
    };
    let to_db = |e: f64| {
        if e <= 0.0 {
            f64::NEG_INFINITY
        } else {
            20.0 * math::log10(e)
        }
    };
    let to_db_approx = |e: f64| {
        if e > 0.0 {
            6.020_599_913_279_624 * math::log2_approx(e)
        } else {
            f64::NEG_INFINITY
        }
    };
    let makeup = math::db_to_gain(p.makeup_db);
    let mut out = vec![vec![0f32; n]; channels];
    let mut series = vec![vec![0f32; n]; channels];
    for lane in 0..channels / w {
        let chans: Vec<usize> = (lane * w..(lane + 1) * w).collect();
        // 信号ごとの状態
        let mut msq = vec![0f64; w];
        let mut yv = vec![0f64; w];
        let mut hv = vec![0f64; w];
        let mut gfb = vec![1f64; w];
        let mut bmax = vec![0f64; w];
        let mut g0 = vec![1f64; w];
        let mut g1 = vec![1f64; w];
        let mut side = vec![vec![[0f64; 4]; sections.len()]; w];
        let at = |c: usize, q: usize| -> f64 {
            let v = if q < n { x[c][q] } else { 0.0 };
            if v.is_finite() { f64::from(v) } else { 0.0 }
        };
        for q in 0..n + l {
            let mut v: Vec<f64> = chans.iter().map(|&c| at(c, q)).collect();
            if ms {
                let (l0, r0) = (v[0], v[1]);
                v[0] = (l0 + r0) * 0.5;
                v[1] = (l0 - r0) * 0.5;
            }
            let mut e = vec![0f64; w];
            for c in 0..w {
                let mut d = v[c];
                for (s, st) in sections.iter().zip(side[c].iter_mut()) {
                    d = df1(s, st, d);
                }
                if p.feedback {
                    d *= gfb[c];
                }
                e[c] = match p.detection {
                    Detection::Peak => d.abs(),
                    Detection::Rms => {
                        msq[c] = a_rms * msq[c] + (1.0 - a_rms) * (d * d);
                        msq[c].sqrt()
                    }
                };
            }
            if p.link > 0.0 && w >= 2 {
                let mut top = 0.0f64;
                for v in &e {
                    top = math::max(top, *v);
                }
                for v in e.iter_mut() {
                    *v = (1.0 - p.link) * *v + p.link * top;
                }
            }
            let mut g = vec![1f64; w];
            for c in 0..w {
                let smooth = |y: f64, h: &mut f64, xl: f64| -> f64 {
                    if xl > y {
                        *h = hold;
                        a_att * y + (1.0 - a_att) * xl
                    } else if *h > 0.0 {
                        *h -= 1.0;
                        y
                    } else {
                        let ar = if depth > 0.0 {
                            let k = y / depth;
                            let k = if k > 1.0 { 1.0 } else { k };
                            a_rel + (a_deep - a_rel) * k
                        } else {
                            a_rel
                        };
                        let r = ar * y + (1.0 - ar) * xl;
                        if xl == 0.0 && r < snap { 0.0 } else { r }
                    }
                };
                match p.form {
                    GainForm::Exact => {
                        yv[c] = smooth(yv[c], &mut hv[c], curve(to_db(e[c])));
                        g[c] = math::db_to_gain(-yv[c]);
                    }
                    GainForm::Skip | GainForm::Approx => {
                        let approx = p.form == GainForm::Approx;
                        let xl = if e[c] <= onset {
                            0.0
                        } else if approx {
                            curve(to_db_approx(e[c]))
                        } else {
                            curve(to_db(e[c]))
                        };
                        yv[c] = smooth(yv[c], &mut hv[c], xl);
                        g[c] = if yv[c] == 0.0 {
                            1.0
                        } else if approx {
                            math::exp2_approx(-yv[c] * 0.166_096_404_744_368_13)
                        } else {
                            math::db_to_gain(-yv[c])
                        };
                    }
                    GainForm::Decimate => {
                        bmax[c] = math::max(bmax[c], e[c]);
                        let phase = q as u64 % DECIMATE;
                        let k = (phase + 1) as f64 / DECIMATE as f64;
                        g[c] = g0[c] + (g1[c] - g0[c]) * k;
                        if phase == DECIMATE - 1 {
                            yv[c] = smooth(yv[c], &mut hv[c], curve(to_db(bmax[c])));
                            g0[c] = g1[c];
                            g1[c] = math::db_to_gain(-yv[c]);
                            bmax[c] = 0.0;
                        }
                    }
                }
                gfb[c] = g[c];
            }
            if q < l {
                continue;
            }
            let i = q - l;
            let dry: Vec<f64> = chans.iter().map(|&c| at(c, i)).collect();
            let wet: Vec<f64> = if ms {
                let (m, s) = ((dry[0] + dry[1]) * 0.5, (dry[0] - dry[1]) * 0.5);
                let (m, s) = (m * g[0], s * g[1]);
                vec![m + s, m - s]
            } else {
                dry.iter().zip(&g).map(|(x, g)| x * g).collect()
            };
            for c in 0..w {
                let raw = x[chans[c]][i];
                out[chans[c]][i] = if raw.is_finite() {
                    (p.mix * (makeup * wet[c]) + (1.0 - p.mix) * dry[c]) as f32
                } else {
                    raw
                };
                series[lane * w + c][i] = (0.0 - yv[c]) as f32;
            }
        }
    }
    Ok((out, series))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Limits;
    use crate::analysis::Analysis;
    use crate::analysis::output::AnalysisOutput;
    use crate::audio::state::StateTable;
    use crate::monitor::NoMonitor;

    fn audio(v: &Value) -> Arc<Audio> {
        match v {
            Value::Audio(a) => a.clone(),
            _ => panic!("音声ではありません"),
        }
    }

    fn bits(p: &[Vec<f32>]) -> Vec<Vec<u32>> {
        p.iter()
            .map(|c| c.iter().map(|x| x.to_bits()).collect())
            .collect()
    }

    fn kernel(p: &DynParams, a: &Arc<Audio>) -> StatefulKernel {
        let limits = Limits::default();
        let cx = AnalyzeCx {
            mon: &NoMonitor,
            limits: &limits,
        };
        let t = DynState::run(&p.state(), &Value::Audio(a.clone()), &cx).unwrap();
        let m = Dyn::new(
            a.channels(),
            a.rate(),
            &p.state(),
            math::db_to_gain(p.makeup_db),
            p.mix,
        )
        .unwrap();
        StatefulKernel::new(Arc::new(m), p.grid, Arc::new(t), a.clone()).unwrap()
    }

    /// 全例（何も変えない例を除く）の核の出力と系列が、素朴な参照とビット一致（全体を 1 度に・7 フレームずつ逆順に）。
    /// 圧縮が掛かっている（系列が 0 でない所がある）。
    #[test]
    fn examples_match_the_reference() {
        for ex in DynOp::examples() {
            if ex.params.is_identity() {
                continue;
            }
            let a = audio(&ex.inputs[0].generate().unwrap());
            let (want, want_series) = reference(&ex.params, &a).unwrap();
            let k = kernel(&ex.params, &a);
            let n = a.frames() as u64;
            let mut got = crate::audio::render_all(&k, a.meta.clone(), &NoMonitor).unwrap();
            let Value::Audio(g) = &mut got else { panic!() };
            let mut planes = vec![vec![0f32; a.frames()]; a.channels()];
            for (ch, p) in planes.iter_mut().enumerate() {
                g.read(ch, 0, p).unwrap();
            }
            assert_eq!(bits(&planes), bits(&want), "{} 出力", ex.name);
            let series = crate::audio::render_series_span(&k, 0, n, &NoMonitor).unwrap();
            assert_eq!(bits(&series), bits(&want_series), "{} 系列", ex.name);
            assert!(
                want_series.iter().flatten().any(|y| *y < -0.5),
                "{} 圧縮が掛かっていない",
                ex.name
            );
            // 7 フレームずつ逆順（覚えの使えない道）
            if n <= 40_000 {
                let s = k.series_width();
                let lanes = a.channels() / k.lane_width();
                let mut back = vec![vec![f32::NAN; a.frames()]; lanes * s];
                let mut starts: Vec<u64> = (0..n).step_by(7).collect();
                starts.reverse();
                for lane in 0..lanes {
                    for &st in &starts {
                        let e = (st + 7).min(n) as usize;
                        let mut refs: Vec<&mut [f32]> = back[lane * s..(lane + 1) * s]
                            .iter_mut()
                            .map(|b| &mut b[st as usize..e])
                            .collect();
                        k.render_series(lane, st, &mut refs).unwrap();
                    }
                }
                assert_eq!(bits(&back), bits(&want_series), "{} 系列 7 ずつ", ex.name);
            }
        }
    }

    /// 表の正規の形は往復し、流して作った表（窓の切り方）が `run` と同じ。
    #[test]
    fn tables_round_trip_and_stream_the_same() {
        let limits = Limits::default();
        let cx = AnalyzeCx {
            mon: &NoMonitor,
            limits: &limits,
        };
        for ex in DynState::examples() {
            let v = ex.input.generate().unwrap();
            let t = DynState::run(&ex.params, &v, &cx).unwrap();
            let bytes = t.to_canonical().unwrap();
            assert_eq!(
                StateTable::from_canonical(&bytes).unwrap(),
                t,
                "{}",
                ex.name
            );
            let a = audio(&v);
            let n = a.frames() as u64;
            for win in [7usize, 4_096] {
                let s = Shape::Audio {
                    rate: a.rate(),
                    channels: a.channels() as u16,
                    frames: Dim::Exact(n),
                };
                let mut st = DynState::stream(&ex.params, &s).unwrap();
                let mut p = vec![vec![0f32; a.frames()]; a.channels()];
                for (ch, q) in p.iter_mut().enumerate() {
                    a.read(ch, 0, q).unwrap();
                }
                let mut at = 0usize;
                while at < a.frames() {
                    let end = (at + win).min(a.frames());
                    let refs: Vec<&[f32]> = p.iter().map(|q| &q[at..end]).collect();
                    st.feed(at as u64, &refs, &cx).unwrap();
                    at = end;
                }
                let end = crate::audio::stream::StreamEnd {
                    frames: n,
                    meta: a.meta.clone(),
                };
                let got = st.finish(&end, &cx).unwrap();
                let got = got.downcast_ref::<StateTable>().unwrap();
                assert_eq!(got.to_canonical().unwrap(), bytes, "{} 窓 {win}", ex.name);
            }
        }
    }

    /// 形 ②・③ は ① に近く（出力の差は小さい）、④ は遅れるぶん違う。どれも圧縮の量はおおむね同じ。
    #[test]
    fn gain_forms_are_close_to_the_exact_form() {
        let a = audio(
            &InputGen::AudioNoise {
                rate: 48_000,
                channels: 1,
                frames: 48_000,
                seed: 5,
            }
            .generate()
            .unwrap(),
        );
        let base = DynParams {
            threshold_db: -12.0,
            knee_db: 6.0,
            attack_ms: 1.0,
            release_ms: 50.0,
            ..DynParams::of(&DynStateParams::default())
        };
        let (exact, ys) = reference(&base, &a).unwrap();
        for (form, tol) in [
            (GainForm::Skip, 1e-6f32),
            (GainForm::Approx, 1e-4),
            (GainForm::Decimate, 0.5),
        ] {
            let p = DynParams {
                form,
                ..base.clone()
            };
            let (got, gs) = reference(&p, &a).unwrap();
            let worst = exact[0]
                .iter()
                .zip(&got[0])
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, math::max32);
            assert!(worst < tol, "{form:?} {worst}");
            let mean = |s: &[f32]| s.iter().map(|y| f64::from(*y)).sum::<f64>() / s.len() as f64;
            let (me, mg) = (mean(&ys[0]), mean(&gs[0]));
            assert!(
                (me - mg).abs() < 0.2 * math::max(me.abs(), 0.1),
                "{form:?} {me} {mg}"
            );
        }
    }

    /// M/S は 2 チャンネルだけ、サイドチェーンのバンドの誤りは推論で断る。何も変えない引数は申告しない。
    #[test]
    fn inference_refuses_bad_shapes() {
        let mono = Shape::Audio {
            rate: 48_000,
            channels: 1,
            frames: Dim::Exact(100),
        };
        let p = DynParams {
            mid_side: true,
            ..DynParams::of(&DynStateParams::default())
        };
        let limits = Limits::default();
        let cx = InferCx { limits: &limits };
        assert!(DynOp::infer(&p, &[mono], &cx).is_err());
        let bad = DynParams {
            sidechain: vec![band(BandType::LowCut, 30_000.0, 0.0, 0.7)],
            ..DynParams::of(&DynStateParams::default())
        };
        assert!(DynOp::infer(&bad, &[mono], &cx).is_err());
        let id = DynParams {
            ratio: 1.0,
            ..DynParams::of(&DynStateParams::default())
        };
        assert!(DynOp::needs(&id, &[mono]).unwrap().is_empty());
    }
}
