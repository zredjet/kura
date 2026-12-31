//! `audio.eq` v2：イコライザ（最小位相：M17 段 2、直線位相：M17 段 7、動くバンド：M18 段 4。docs/editing.md §18.5・§18.6・
//! §18.8、ADR-231 (5)(6)・ADR-234・ADR-239・ADR-246）。直線位相の設計とカーネルは [`super::eq_linear`]、動くバンドは
//! [`super::eq_dynamic`]。
//!
//! - v1（M17）は実装を消し、引数をそのまま動きのないバンドの v2 へ移す（`migrate`。値は同じ）。v1 のノードは触ったときに
//!   v2 へ上がる（セッション。§8.4）。
//! - ベル・シェルフのバンドは、入れ子の `dynamic`（しきい値・幅・attack・release・比。書かなければ動きなし）で入力の水準に
//!   応じて利得を動かせる。有効な動き（オン・幅 ≠ 0）があるバンドは 0 dB でも段を作る。直線位相との組は拒否する（`BadParams`）。
//!   動くバンドが残れば状態の表は `audio.eq_dynamic_state` v1（引数は動きを含むバンドの列）、なければ `audio.eq_state` v1
//!   （動きを外した引数。v1 と同じ値・同じ表）。
//!
//! - 引数はバンドの列（24 個まで）・位相（`minimum`・`linear`）・出力の利得。バンドは型（ベル・ローシェルフ・
//!   ハイシェルフ・ローカット・ハイカット・ノッチ・バンドパス・チルト）・周波数・利得・Q・傾き・チャンネル（すべて・L・R・
//!   M・S）・オン／オフ。2 次の段の数（カットは傾き ÷ 12 段、6 dB/oct の奇数倍は 1 次の段を 1 段と数える）は 48 まで。
//! - 推論の扱い（凍結）：周波数がナイキスト以上なら、ローカット・バンドパスは拒否し、ハイカット・ノッチは外して警告、ベル・
//!   シェルフ・チルトは 0.49 × レートに止めて警告。ナイキスト未満でも 0.49 × レートを超えれば止めて警告。モノラルでは S の
//!   バンドを外して警告し、L・R・M はそのチャンネルに割り当てる。3 チャンネル以上では L・R は 1・2 チャンネル目、M・S は外して
//!   警告。オフのバンドと、利得 0 dB のベル・シェルフ・チルトは段を作らない。段が 1 つも残らなければ、出力の利得だけのカーネル
//!   （0 dB なら `Identity`）で、状態の表を申告しない。
//! - 式は `audio::biquad`（凍結）。形は DF-I（サンプルが外・段が内、f64、最後に 1 回 f32）。縦続の順はバンドの列の順（カットは
//!   Butterworth の段の順）。M/S のバンドは、L/R の領域と M/S の領域が替わる箇所でだけ変換する（M = (L+R)·0.5、S = (L−R)·0.5、
//!   戻しは L = M+S、R = M−S）。「すべて」は L/R の領域で各チャンネルに割り当てる。M/S のバンドがあれば 2 チャンネルを 1 組に、
//!   なければ各チャンネルを独立に流す。
//! - 状態は内部用の解析 `audio.eq_state` v1 の表（`audio::state`。引数はバンドの列だけで、出力の利得は入れない）。カーネルは表から
//!   区間を描く（`StatefulKernel`）。有限でない入力は 0 としてフィルタに通し、その位置は元の値（警告 `NonFiniteSamples`）。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::analysis::Need;
use crate::analysis::audio::eq_dynamic_state::{EqDynamicState, EqDynamicStateParams};
use crate::analysis::audio::eq_state::{EqState, EqStateParams};
use crate::audio::biquad::{self, Section, df1};
use crate::audio::state::{Feed, Outs, STATE_GRID, Stateful, StatefulKernel, stateful_work};
use crate::audio::{AudioKernel, Identity, render_all};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::audio::eq_dynamic::DynEqMachine;
use crate::ops::audio::gain::GainKernel;
use crate::ops::util::{audio_of, audio_shape};
use crate::render::region::{Area, Reach};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::{InputGen, NonFiniteSample};
use crate::value::{AUDIO_CHUNK, Value};

/// バンドの数の上限。
pub const MAX_BANDS: usize = 24;
/// 2 次の段の数の上限（カットの 1 次の段も 1 段と数える）。
pub const MAX_SECTIONS: usize = 48;
/// 周波数の範囲（Hz）。
pub const FREQ_MIN: f64 = 10.0;
pub const FREQ_MAX: f64 = 30_000.0;
/// 利得の範囲（dB。バンドと出力）。
pub const GAIN_MAX: f64 = 30.0;
/// Q の範囲（ベル・ノッチ・バンドパス）と、シェルフの Q の上限。
pub const Q_MIN: f64 = 0.1;
pub const Q_MAX: f64 = 40.0;
pub const SHELF_Q_MAX: f64 = 4.0;
/// カットの傾き（dB/oct）。
pub const SLOPES: &[u32] = &[6, 12, 18, 24, 36, 48, 72, 96];
/// 周波数を止める上限（レートに対する比）。
pub const NYQUIST_GUARD: f64 = 0.49;
/// Q の既定（1/√2）。
pub const DEFAULT_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;
/// カットの傾きの既定（dB/oct）。
pub const DEFAULT_SLOPE: u32 = 12;
/// 動き（ダイナミック EQ。`audio.eq` v2）のしきい値の範囲（dB）。
pub const DYN_THRESHOLD_MIN: f64 = -60.0;
pub const DYN_THRESHOLD_MAX: f64 = 0.0;
/// 動く幅の上限（dB。−上限〜＋上限）。
pub const DYN_RANGE_MAX: f64 = 30.0;
/// attack・release の範囲（ms）。
pub const DYN_ATTACK_MIN: f64 = 0.1;
pub const DYN_ATTACK_MAX: f64 = 250.0;
pub const DYN_RELEASE_MIN: f64 = 10.0;
pub const DYN_RELEASE_MAX: f64 = 2_500.0;
/// 比の範囲（∞ はない）。
pub const DYN_RATIO_MIN: f64 = 1.0;
pub const DYN_RATIO_MAX: f64 = 100.0;
/// 動きの既定（しきい値・幅・attack・release・比）。
pub const DYN_DEFAULT: Dynamic = Dynamic {
    threshold_db: -24.0,
    range_db: -6.0,
    attack_ms: 10.0,
    release_ms: 150.0,
    ratio: 4.0,
};

/// バンドの型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BandType {
    Bell,
    LowShelf,
    HighShelf,
    LowCut,
    HighCut,
    Notch,
    BandPass,
    Tilt,
}

impl BandType {
    /// 利得を使う型。
    pub fn has_gain(self) -> bool {
        matches!(
            self,
            Self::Bell | Self::LowShelf | Self::HighShelf | Self::Tilt
        )
    }

    /// 動かせる型（ベル・シェルフ。`audio.eq` v2）。
    pub fn can_move(self) -> bool {
        matches!(self, Self::Bell | Self::LowShelf | Self::HighShelf)
    }
}

/// バンドのチャンネル。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BandChannel {
    #[default]
    All,
    Left,
    Right,
    Mid,
    Side,
}

/// 位相。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    #[default]
    Minimum,
    Linear,
}

fn default_q() -> f64 {
    DEFAULT_Q
}

fn default_slope() -> u32 {
    DEFAULT_SLOPE
}

fn yes() -> bool {
    true
}

fn default_threshold() -> f64 {
    DYN_DEFAULT.threshold_db
}

fn default_range() -> f64 {
    DYN_DEFAULT.range_db
}

fn default_attack() -> f64 {
    DYN_DEFAULT.attack_ms
}

fn default_release() -> f64 {
    DYN_DEFAULT.release_ms
}

fn default_ratio() -> f64 {
    DYN_DEFAULT.ratio
}

/// バンドの動き（ダイナミック EQ。`audio.eq` v2 のベル・シェルフだけ）：EQ の入力をバンドの形のフィルタで絞ってピークで
/// 検出し、しきい値を超過分を比で動く量にし（ニー 6 dB）、attack・release で平滑して、利得を幅の向きへ |幅| まで動かす。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Dynamic {
    /// しきい値（dB）。
    #[serde(default = "default_threshold")]
    pub threshold_db: f64,
    /// 動く幅（dB。負は超えたら下げ、正は超えたら上げる。0 は動かない）。
    #[serde(default = "default_range")]
    pub range_db: f64,
    #[serde(default = "default_attack")]
    pub attack_ms: f64,
    #[serde(default = "default_release")]
    pub release_ms: f64,
    /// 比（1〜100）。
    #[serde(default = "default_ratio")]
    pub ratio: f64,
}

/// バンド。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Band {
    #[serde(rename = "type")]
    pub kind: BandType,
    /// 周波数（Hz）。
    pub freq: f64,
    /// 利得（dB。ベル・シェルフ・チルト）。
    #[serde(default)]
    pub gain_db: f64,
    /// Q（ベル・ノッチ・バンドパス。シェルフは肩の形）。
    #[serde(default = "default_q")]
    pub q: f64,
    /// 傾き（dB/oct。カット）。
    #[serde(default = "default_slope")]
    pub slope: u32,
    #[serde(default)]
    pub channel: BandChannel,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// 動き（`audio.eq` v2 のベル・シェルフだけ。書かなければ動かない。`audio.eq_state` v1・コンプのサイドチェーンは拒否する）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<Dynamic>,
}

impl Band {
    /// 段を作らないバンド（オフ・動かない 0 dB のベル・シェルフ・チルト）。推論の扱いでスキップし、状態の表の引数にも入れない。
    pub fn is_inert(&self) -> bool {
        !self.enabled || (self.kind.has_gain() && self.gain_db == 0.0 && !self.is_dynamic())
    }

    /// 動くバンド（オンの、動かせる型で、幅が 0 でない動きを持つ）。
    pub fn is_dynamic(&self) -> bool {
        self.enabled && self.kind.can_move() && self.dynamic.is_some_and(|d| d.range_db != 0.0)
    }

    /// この型の 2 次の段の数（カットの 1 次の段も 1 段）。
    pub fn sections(&self) -> usize {
        match self.kind {
            BandType::LowCut | BandType::HighCut => {
                let order = (self.slope / 6).max(1) as usize;
                order / 2 + order % 2
            }
            _ => 1,
        }
    }
}

/// 引数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EqParams {
    /// バンドの列（順に適用する）。
    pub bands: Vec<Band>,
    #[serde(default)]
    pub phase: Phase,
    /// 出力の利得（dB）。
    #[serde(default)]
    pub gain_db: f64,
}

impl OpParams for EqParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "bands",
                    ParamKind::EqBands { dynamic: true },
                    Unit::None,
                    json!([]),
                ),
                spec(
                    "phase",
                    ParamKind::Enum {
                        values: &["minimum", "linear"],
                    },
                    Unit::None,
                    json!("minimum"),
                ),
                spec(
                    "gainDb",
                    ParamKind::Float {
                        min: -GAIN_MAX,
                        max: GAIN_MAX,
                        step: 0.1,
                    },
                    Unit::Db,
                    json!(0.0),
                ),
            ],
        }
    }
}

/// バンドの列の範囲の確認（`ParamSchema::check_ranges` が引数の JSON に適用する）：24 個まで、周波数・利得・Q・傾き・
/// 段の数。型・チャンネルの綴りと未知の項目は serde が拒否する。
pub fn bands_out_of_range(v: &serde_json::Value, dynamic: bool) -> bool {
    let Some(list) = v.as_array() else {
        return false;
    };
    if list.len() > MAX_BANDS {
        return true;
    }
    let num = |b: &serde_json::Value, k: &str| b.get(k).and_then(serde_json::Value::as_f64);
    let mut sections = 0usize;
    for b in list {
        let kind = b.get("type").and_then(serde_json::Value::as_str);
        let bad_f = |k: &str, lo: f64, hi: f64| {
            num(b, k).is_some_and(|x| !x.is_finite() || x < lo || x > hi)
        };
        let q_max = match kind {
            Some("lowShelf" | "highShelf") => SHELF_Q_MAX,
            _ => Q_MAX,
        };
        if bad_f("freq", FREQ_MIN, FREQ_MAX)
            || bad_f("gainDb", -GAIN_MAX, GAIN_MAX)
            || bad_f("q", Q_MIN, q_max)
        {
            return true;
        }
        let slope = b.get("slope").and_then(serde_json::Value::as_u64);
        if slope.is_some_and(|s| !SLOPES.iter().any(|x| u64::from(*x) == s)) {
            return true;
        }
        // 動き：許す箇所（`audio.eq` v2）の、動かせる型（ベル・シェルフ）だけ。数は範囲の中。許さない部分（凍結した v1 の
        // 契約）は項目そのもの（`null` も）を拒否する：v1 は知らない項目として拒否していた
        let d = match b.get("dynamic") {
            None => None,
            Some(serde_json::Value::Null) if dynamic => None,
            Some(d) => Some(d),
        };
        if let Some(d) = d {
            if !dynamic || !matches!(kind, Some("bell" | "lowShelf" | "highShelf")) {
                return true;
            }
            let bad_d = |k: &str, lo: f64, hi: f64| {
                num(d, k).is_some_and(|x| !x.is_finite() || x < lo || x > hi)
            };
            if bad_d("thresholdDb", DYN_THRESHOLD_MIN, DYN_THRESHOLD_MAX)
                || bad_d("rangeDb", -DYN_RANGE_MAX, DYN_RANGE_MAX)
                || bad_d("attackMs", DYN_ATTACK_MIN, DYN_ATTACK_MAX)
                || bad_d("releaseMs", DYN_RELEASE_MIN, DYN_RELEASE_MAX)
                || bad_d("ratio", DYN_RATIO_MIN, DYN_RATIO_MAX)
            {
                return true;
            }
        }
        let enabled = b.get("enabled").and_then(serde_json::Value::as_bool) != Some(false);
        if enabled {
            sections += match kind {
                Some("lowCut" | "highCut") => {
                    let order = (slope.unwrap_or(12) / 6).max(1) as usize;
                    order / 2 + order % 2
                }
                _ => 1,
            };
        }
    }
    sections > MAX_SECTIONS
}

/// 適用する信号（L/R の領域のチャンネルか、M/S の領域の M・S）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// すべてのチャンネル（L/R の領域）。
    All,
    /// チャンネル 1 つ（L/R の領域）。
    Channel(usize),
    Mid,
    Side,
}

impl Target {
    /// M・S の信号か。
    pub fn ms(self) -> bool {
        matches!(self, Self::Mid | Self::Side)
    }
}

/// 推論を通したバンド：引数の番号・適用する信号・段の係数・帯域（Hz。直線位相の長さを決める。M17 段 7）・動き（M18 段 4）。
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedBand {
    pub index: usize,
    pub target: Target,
    pub sections: Vec<Section>,
    /// 帯域（ベル・ノッチ・バンドパス・シェルフは f/Q、カットは f/(傾き/12 × 0.7)、チルトは 2f。止めた周波数で）。
    pub bandwidth: f64,
    /// 動くバンドなら、係数を作り直す材料（止めた周波数の角周波数など）。`sections` は動いていないとき（利得 g0）の段。
    pub dynamic: Option<ResolvedDynamic>,
}

/// 動くバンドの設計の材料（`ops::audio::eq_dynamic`）：型（ベル・シェルフ）・止めた周波数の角周波数 w0・Q・レート・
/// 動いていないときの利得 g0（dB）・動きの引数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedDynamic {
    pub kind: BandType,
    pub w0: f64,
    pub q: f64,
    pub fs: f64,
    pub gain_db: f64,
    pub dynamic: Dynamic,
}

/// 推論を通したイコライザ。
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub bands: Vec<ResolvedBand>,
    pub warnings: Vec<Issue>,
}

impl Resolved {
    /// M/S のバンドがあるか（2 チャンネルを 1 組で流す）。
    pub fn has_ms(&self) -> bool {
        self.bands.iter().any(|b| b.target.ms())
    }

    /// 動くバンドが残ったか（状態の表は `audio.eq_dynamic_state`。M18 段 4）。
    pub fn has_dynamic(&self) -> bool {
        self.bands.iter().any(|b| b.dynamic.is_some())
    }
}

/// 推論の扱い（凍結）でバンドを解く：レート `rate`・チャンネル `channels`。拒否するもの（ナイキスト以上のローカット・
/// バンドパス）は Issues。位相によらず同じ（段 6 までは直線位相を拒否していた。ADR-239）。
pub fn resolve(p: &EqParams, rate: u32, channels: usize) -> Result<Resolved, Issues> {
    let fs = f64::from(rate.max(1));
    let nyquist = 0.5 * fs;
    let guard = NYQUIST_GUARD * fs;
    let mut out = Resolved {
        bands: Vec::new(),
        warnings: Vec::new(),
    };
    let mut errors = Issues::none();
    // 直線位相に動くバンドは適用できない（§18.6。M18 段 4）
    if p.phase == Phase::Linear
        && let Some(i) = p.bands.iter().position(Band::is_dynamic)
    {
        return Err(Issues::one(
            Issue::error(
                IssueCode::BadParams,
                format!(
                    "バンド {} は動くバンドなので、直線位相のイコライザには使えません",
                    i + 1
                ),
            )
            .param("bands"),
        ));
    }
    for (index, b) in p.bands.iter().enumerate() {
        if b.is_inert() {
            continue;
        }
        let mut f = b.freq;
        if f >= nyquist {
            match b.kind {
                BandType::LowCut | BandType::BandPass => {
                    errors.push(
                        Issue::error(
                            IssueCode::OutOfRange,
                            format!(
                                "バンド {} の周波数 {f} Hz がナイキスト（{nyquist} Hz）以上です",
                                index + 1
                            ),
                        )
                        .param("bands"),
                    );
                    continue;
                }
                BandType::HighCut | BandType::Notch => {
                    out.warnings.push(Issue::warning(
                        IssueCode::BandDropped,
                        format!(
                            "バンド {} の周波数 {f} Hz がナイキスト以上なので外しました",
                            index + 1
                        ),
                    ));
                    continue;
                }
                _ => {}
            }
        }
        if f > guard {
            out.warnings.push(Issue::warning(
                IssueCode::FrequencyClamped,
                format!(
                    "バンド {} の周波数 {f} Hz を {guard} Hz に止めました",
                    index + 1
                ),
            ));
            f = guard;
        }
        let target = match (b.channel, channels) {
            (BandChannel::All, _) => Target::All,
            (BandChannel::Side, 1) | (BandChannel::Mid | BandChannel::Side, 3..) => {
                out.warnings.push(Issue::warning(
                    IssueCode::BandDropped,
                    format!(
                        "バンド {} の M/S は {channels} チャンネルの音声に適用できないので外しました",
                        index + 1
                    ),
                ));
                continue;
            }
            (_, 1) => Target::All,
            (BandChannel::Left, _) => Target::Channel(0),
            (BandChannel::Right, _) => Target::Channel(1),
            (BandChannel::Mid, _) => Target::Mid,
            (BandChannel::Side, _) => Target::Side,
        };
        let w0 = 2.0 * std::f64::consts::PI * f / fs;
        let sections = match b.kind {
            BandType::Bell => vec![biquad::peaking(w0, b.q, b.gain_db)],
            BandType::LowShelf => vec![biquad::shelf(w0, b.q, b.gain_db, fs, false)],
            BandType::HighShelf => vec![biquad::shelf(w0, b.q, b.gain_db, fs, true)],
            BandType::LowCut => biquad::cut(w0, b.slope, false),
            BandType::HighCut => biquad::cut(w0, b.slope, true),
            BandType::Notch => vec![biquad::notch(w0, b.q)],
            BandType::BandPass => vec![biquad::bandpass(w0, b.q)],
            BandType::Tilt => vec![biquad::tilt(w0, b.gain_db)],
        };
        let bandwidth = match b.kind {
            BandType::Bell
            | BandType::Notch
            | BandType::BandPass
            | BandType::LowShelf
            | BandType::HighShelf => f / b.q,
            BandType::LowCut | BandType::HighCut => f / (f64::from(b.slope) / 12.0 * 0.7),
            BandType::Tilt => 2.0 * f,
        };
        let dynamic = match b.dynamic {
            Some(d) if b.is_dynamic() => Some(ResolvedDynamic {
                kind: b.kind,
                w0,
                q: b.q,
                fs,
                gain_db: b.gain_db,
                dynamic: d,
            }),
            _ => None,
        };
        out.bands.push(ResolvedBand {
            index,
            target,
            sections,
            bandwidth,
            dynamic,
        });
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

/// 段 1 つの位置（組の中の信号の番号と、状態の語の始まり）。
#[derive(Debug, Clone, Copy)]
struct Slot {
    section: Section,
    /// 組の中の信号の番号（L/R の領域ならチャンネル、M/S の領域なら 0 = M・1 = S）。
    signal: usize,
    /// 状態（x1, x2, y1, y2）の始まり。
    at: usize,
}

/// バンド 1 つの、組の中での段の並び（領域と段）。
#[derive(Debug, Clone)]
struct LaneBand {
    ms: bool,
    slots: Vec<Slot>,
}

/// 状態を運ぶイコライザ（`audio::state::Stateful`）。
pub struct EqMachine {
    channels: usize,
    width: usize,
    /// 組ごとのバンドの並び。
    lanes: Vec<Vec<LaneBand>>,
    state_len: usize,
    gain: f64,
}

impl EqMachine {
    /// 推論を通したバンドから作る（`gain` は出力の利得の倍率。表を作るときは何でもよい）。
    pub fn new(r: &Resolved, channels: usize, gain: f64) -> Self {
        let width = if r.has_ms() && channels == 2 { 2 } else { 1 };
        let lane_count = channels / width.max(1);
        let mut lanes = Vec::with_capacity(lane_count);
        let mut state_len = 0;
        for lane in 0..lane_count {
            let mut at = 0usize;
            let mut list = Vec::new();
            for b in &r.bands {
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
                let mut slots = Vec::new();
                for &signal in &signals {
                    for s in &b.sections {
                        slots.push(Slot {
                            section: *s,
                            signal,
                            at,
                        });
                        at += 4;
                    }
                }
                list.push(LaneBand {
                    ms: b.target.ms(),
                    slots,
                });
            }
            state_len = state_len.max(at);
            lanes.push(list);
        }
        Self {
            channels,
            width,
            lanes,
            state_len,
            gain,
        }
    }
}

impl Stateful for EqMachine {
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

    fn init(&self, _lane: usize, st: &mut [f64]) {
        st.fill(0.0);
    }

    fn run(
        &self,
        lane: usize,
        st: &mut [f64],
        _pos: u64,
        input: &Feed<'_>,
        out: &mut Outs<'_, '_>,
    ) {
        let Some(bands) = self.lanes.get(lane) else {
            return;
        };
        let m = input.len();
        let w = self.width.min(2);
        let xs = [input.eaten(0), input.eaten(1)];
        let mut v = [0f64; 2];
        for t in 0..m {
            for (c, x) in xs.iter().enumerate().take(w) {
                v[c] = f64::from(x[t]);
            }
            let mut ms = false;
            for b in bands {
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
                    let x = v[slot.signal];
                    v[slot.signal] = df1(&slot.section, &mut st[slot.at..slot.at + 4], x);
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
    }
}

/// 曲線（`edit_eq_curve`。描かずに求める）：周波数 `freqs`（Hz）ごとの、バンドごとの利得（dB）と合成（全バンドの和 ＋ 出力の
/// 利得。チャンネルは分けない）、バンドの段の係数。推論の扱いは操作と同じ。直線位相の合成は、全バンドの目標を掛けた FIR の
/// 実際の応答（長さの上限に届くと目標からずれるため。M17 段 7）で、`fir` にその長さ・遅れを添える。
#[derive(Debug, Clone, PartialEq)]
pub struct Curve {
    pub total: Vec<f64>,
    pub bands: Vec<BandCurve>,
    /// 直線位相の FIR（最小位相・段がないときは None）。
    pub fir: Option<FirCurve>,
}

/// 直線位相の FIR の長さ・遅れ（曲線に添える）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FirCurve {
    /// タップの数 L。
    pub taps: usize,
    /// 遅れ D（フレーム。前のリンギングの最大の長さ。出力では補ってある）。
    pub delay_frames: usize,
    /// 長さの上限に届いた（低い帯域の形が目標から少しずれる）。
    pub capped: bool,
}

/// バンド 1 つの曲線。
#[derive(Debug, Clone, PartialEq)]
pub struct BandCurve {
    pub index: usize,
    pub db: Vec<f64>,
    pub sections: Vec<Section>,
}

/// 曲線を求める。
pub fn curve(p: &EqParams, rate: u32, channels: usize, freqs: &[f64]) -> Result<Curve, Issues> {
    let r = resolve(p, rate, channels)?;
    let fs = f64::from(rate.max(1));
    let w: Vec<f64> = freqs
        .iter()
        .map(|f| {
            2.0 * std::f64::consts::PI * crate::math::min(crate::math::max(*f, 0.0), 0.5 * fs) / fs
        })
        .collect();
    let mut total = vec![p.gain_db; freqs.len()];
    let mut bands = Vec::with_capacity(r.bands.len());
    for b in &r.bands {
        let db: Vec<f64> = w
            .iter()
            .map(|ww| b.sections.iter().map(|s| s.db(*ww)).sum::<f64>())
            .collect();
        for (t, d) in total.iter_mut().zip(&db) {
            *t += d;
        }
        bands.push(BandCurve {
            index: b.index,
            db,
            sections: b.sections.clone(),
        });
    }
    let mut fir = None;
    if p.phase == Phase::Linear && !r.bands.is_empty() {
        let (db, ladder, capped) =
            super::eq_linear::total_response(&r, rate, crate::math::db_to_gain(p.gain_db), freqs)
                .map_err(|e| {
                Issues::one(Issue::error(
                    IssueCode::TooLarge,
                    format!("直線位相の曲線を求められません：{e}"),
                ))
            })?;
        total = db;
        fir = Some(FirCurve {
            taps: ladder.taps(),
            delay_frames: ladder.delay(),
            capped,
        });
    }
    Ok(Curve { total, bands, fir })
}

/// 描き方（`Eq::path`）。
enum Path {
    /// 段がない（Identity か出力の利得だけ）・入力が音声でない・推論で拒否する。
    Plain,
    /// 最小位相（状態の表）。
    Stateful,
    /// 最小位相で動くバンドがある（動く EQ の状態の表。`super::eq_dynamic`）。
    Dynamic,
    /// 直線位相（FIR の長さのラダーの段・組の幅・チャンネル数）。
    Linear {
        ladder: crate::audio::fir::Ladder,
        width: usize,
        channels: usize,
    },
}

/// 直線位相の届く範囲：出力のブロック [jB, (j+1)B) は入力の [jB − D, (j+1)B + D) の全体に依る（§18.2・§18.6）。
fn linear_reach(ladder: crate::audio::fir::Ladder, frames: u64) -> Reach {
    Reach::Window {
        before: ladder.delay() as u64,
        after: ladder.delay() as u64,
        align: ladder.block() as u64,
        frames,
    }
}

/// イコライザ。
pub struct Eq;

impl Eq {
    /// 入力の形のレート・チャンネル（音声でなければ None）。
    fn rate_channels(inputs: &[Shape]) -> Option<(u32, usize)> {
        inputs
            .first()
            .and_then(audio_shape)
            .map(|(rate, ch, _)| (rate, usize::from(ch)))
    }

    /// 描き方（段がない・状態の表（最小位相）・直線位相。申告・届く範囲・作業領域で分け合う）。
    fn path(p: &EqParams, inputs: &[Shape]) -> Path {
        let Some((rate, ch)) = Self::rate_channels(inputs) else {
            return Path::Plain;
        };
        match resolve(p, rate, ch) {
            Ok(r) if r.bands.is_empty() => Path::Plain,
            Ok(r) if p.phase == Phase::Linear => {
                let (ladder, _) = super::eq_linear::ladder_of(&r, rate);
                Path::Linear {
                    ladder,
                    width: super::eq_linear::width_of(&r, ch),
                    channels: ch,
                }
            }
            Ok(r) if r.has_dynamic() => Path::Dynamic,
            Ok(_) => Path::Stateful,
            Err(_) => Path::Plain,
        }
    }

    fn kernel(
        p: &EqParams,
        input: &Value,
        cx: &mut ApplyCx<'_>,
    ) -> Result<Box<dyn AudioKernel>, EngineError> {
        let audio = audio_of(input, Self::ID)?;
        let r = resolve(p, audio.rate(), audio.channels()).map_err(EngineError::Invalid)?;
        for w in &r.warnings {
            cx.warn(w.clone());
        }
        if r.bands.is_empty() {
            return Ok(if p.gain_db == 0.0 {
                Box::new(Identity(audio.clone()))
            } else {
                Box::new(GainKernel::new(audio.clone(), p.gain_db))
            });
        }
        if p.phase == Phase::Linear {
            // 直線位相：表を申告しない。FIR を設計して（キャッシュにあればそれを）重なり保存で適用する（有限でないサンプルの警告は出さない。
            // ADR-239）
            let eq = super::eq_linear::designed(
                &r,
                audio.channels(),
                crate::math::db_to_gain(p.gain_db),
                audio.rate(),
            )?;
            return Ok(Box::new(super::eq_linear::LinearKernel::new(
                audio.clone(),
                eq,
            )));
        }
        let gain = crate::math::db_to_gain(p.gain_db);
        let warn_non_finite = |cx: &mut ApplyCx<'_>| {
            cx.warn(Issue::warning(
                IssueCode::NonFiniteSamples,
                "NaN・∞ のサンプルを 0 としてイコライザに通し、その位置は元の値のまま出しました",
            ));
        };
        if r.has_dynamic() {
            // 動くバンド（M18 段 4）：動く EQ の状態の表から描く
            let table = cx.analysis::<EqDynamicState>(0, input, &EqDynamicStateParams::of(p))?;
            if table.non_finite() {
                warn_non_finite(cx);
            }
            let m = DynEqMachine::new(&r, audio.channels(), gain, audio.rate())?;
            return Ok(Box::new(StatefulKernel::new(
                Arc::new(m),
                STATE_GRID,
                table,
                audio.clone(),
            )?));
        }
        let table = cx.analysis::<EqState>(0, input, &EqStateParams::of(p))?;
        if table.non_finite() {
            warn_non_finite(cx);
        }
        let m = EqMachine::new(&r, audio.channels(), gain);
        Ok(Box::new(StatefulKernel::new(
            Arc::new(m),
            STATE_GRID,
            table,
            audio.clone(),
        )?))
    }
}

impl Op for Eq {
    const ID: &'static str = "audio.eq";
    const VERSION: u16 = 2;
    type Params = EqParams;
    const NEEDS: &'static [(&'static str, u16)] =
        &[("audio.eq_state", 1), ("audio.eq_dynamic_state", 1)];

    fn needs(p: &EqParams, inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        match Self::path(p, inputs) {
            Path::Stateful => Ok(vec![Need::of::<EqState>(0, &EqStateParams::of(p))?]),
            Path::Dynamic => Ok(vec![Need::of::<EqDynamicState>(
                0,
                &EqDynamicStateParams::of(p),
            )?]),
            Path::Plain | Path::Linear { .. } => Ok(Vec::new()),
        }
    }

    /// v1（M17）の引数は、そのまま動きのないバンドの v2 の引数（v1 の実装は消した。M18 段 4・ADR-246）。v1 にない
    /// `dynamic` を持つバンドは移さない（v1 は知らない項目として拒否していた：v1 の文書で v2 の動きを通さない）。
    fn migrate(from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String> {
        match from {
            1 => {
                let has_dynamic = raw
                    .get("bands")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|bands| bands.iter().any(|b| b.get("dynamic").is_some()));
                if has_dynamic {
                    Err("v1 のバンドに dynamic はありません".to_owned())
                } else {
                    Ok(raw)
                }
            }
            _ => Err(format!("バージョン {from} からは移せません")),
        }
    }

    fn signature() -> Signature {
        Signature {
            inputs: &[PortSpec {
                name: "audio",
                accepts: &[ValueKind::Audio],
                optional: false,
            }],
            lift: Lift::None,
            numeric: Numeric::Float,
            meta: MetaAccess::Map,
        }
    }

    fn infer(p: &EqParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Some((rate, channels, frames)) = audio_shape(&inputs[0]) else {
            return Err(Issues::none());
        };
        let r = resolve(p, rate, usize::from(channels))?;
        let sections: usize = r.bands.iter().map(|b| b.sections.len()).sum();
        let moving = r.bands.iter().filter(|b| b.dynamic.is_some()).count();
        // 直線位相は 1 サンプルあたり順変換と逆変換（段の数 log2 N に比例）。動くバンドは検出のフィルタと格子ごとの曲線・平滑の
        // 分を足す（段 4 の実測で段 2 つ分ほど）
        let per = if p.phase == Phase::Linear && !r.bands.is_empty() {
            let (ladder, _) = super::eq_linear::ladder_of(&r, rate);
            u64::from(ladder.order + 1) * 4
        } else {
            sections.max(1) as u64 * 2 + moving as u64 * 4
        };
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: frames
                .max()
                .saturating_mul(u64::from(channels))
                .saturating_mul(per),
        })
    }

    fn apply(
        p: &EqParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let audio = audio_of(inputs[0], Self::ID)?;
        let k = Self::kernel(p, inputs[0], cx)?;
        if k.passthrough() == Some(0) {
            return Ok(Applied::value(Value::Audio(audio.clone())));
        }
        Ok(Applied::value(render_all(
            k.as_ref(),
            audio.meta.clone(),
            cx.mon,
        )?))
    }

    fn audio_kernel(
        p: &EqParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>> {
        Some(Self::kernel(p, inputs[0], cx))
    }

    /// 系列は動くバンドの適用している利得の差（M18 段 5。動くバンドの数 × チャンネルの数。`DynEqMachine::series`）。動くバンドの
    /// ない引数・直線位相は系列なし。
    fn series_layout(p: &Self::Params, inputs: &[Shape]) -> Vec<crate::op::SeriesSlot> {
        match (Self::path(p, inputs), Self::rate_channels(inputs)) {
            (Path::Dynamic, Some((rate, channels))) => resolve(p, rate, channels).map_or_else(
                |_| Vec::new(),
                |r| super::eq_dynamic::series_layout(&r, channels),
            ),
            _ => Vec::new(),
        }
    }

    fn work_bytes(p: &Self::Params, inputs: &[Shape], out: &Shape) -> Work {
        let Some((rate, channels)) = Self::rate_channels(inputs) else {
            return crate::audio::render_all_work(out);
        };
        if let Path::Linear {
            ladder,
            width,
            channels,
        } = Self::path(p, inputs)
        {
            return super::eq_linear::linear_work(ladder, channels, width);
        }
        match resolve(p, rate, channels) {
            Ok(r) if r.has_dynamic() => match DynEqMachine::new(&r, channels, 1.0, rate) {
                // 係数のキャッシュ（段の数 × 1 段）は描く間に 1 つ
                Ok(m) => {
                    let mut w = stateful_work(
                        out,
                        m.width() as u64,
                        (channels / m.width().max(1)) as u64,
                        m.state_len() as u64,
                        0,
                    );
                    w.shared = w.shared.saturating_add(m.memo_bytes());
                    w
                }
                Err(_) => crate::audio::render_all_work(out),
            },
            Ok(r) if !r.bands.is_empty() => {
                let m = EqMachine::new(&r, channels, 1.0);
                stateful_work(
                    out,
                    m.width as u64,
                    (channels / m.width.max(1)) as u64,
                    m.state_len as u64,
                    0,
                )
            }
            _ => crate::audio::render_all_work(out),
        }
    }

    /// 直線位相（M17 段 7）：48 kHz ステレオ 20 秒の 1 操作の実測（`tests/stateful.rs` の `eq_linear_step_timings` から設計の時間
    /// （`eq_linear_design_timings`）を引いたもの。M4 Max・release・3 スレッド）で、チャンネルあたり 7.1〜7.7 ns（k ≤ 12。FIR を
    /// 分け合う「すべて」も M/S の組も）、k = 14 で 12.6・13.8 ns、k = 16 で 17.8・23 ns。式はチャンネル × 8 ns ×
    /// (1 + 0.4 × max(0, k − 12))。最小位相・段なしは 0（軽い）。
    fn kernel_ns_per_frame(p: &EqParams, inputs: &[Shape]) -> f64 {
        match Self::path(p, inputs) {
            Path::Linear {
                ladder, channels, ..
            } => {
                let order = f64::from(ladder.order.saturating_sub(12));
                channels as f64 * 8.0 * (1.0 + 0.4 * order)
            }
            Path::Plain | Path::Stateful | Path::Dynamic => 0.0,
        }
    }

    /// 直線位相（M17 段 7）：FIR の設計（キャッシュになければ。`eq_linear::setup_ns`）。最小位相・段なしは 0。
    fn kernel_setup_ns(p: &EqParams, inputs: &[Shape]) -> f64 {
        let Path::Linear { channels, .. } = Self::path(p, inputs) else {
            return 0.0;
        };
        let Some((rate, _, _)) = inputs.first().and_then(audio_shape) else {
            return 0.0;
        };
        match resolve(p, rate, channels) {
            Ok(r) => {
                super::eq_linear::setup_ns(&r, channels, crate::math::db_to_gain(p.gain_db), rate)
            }
            Err(_) => 0.0,
        }
    }

    fn reach(p: &EqParams, inputs: &[Shape]) -> Reach {
        match (inputs.first().and_then(audio_shape), Self::path(p, inputs)) {
            (Some(_), Path::Plain) => Reach::SameTime,
            (Some((_, _, Dim::Exact(n))), Path::Stateful | Path::Dynamic) => Reach::Prefix {
                after: 0,
                frames: n,
            },
            (Some((_, _, Dim::Exact(n))), Path::Linear { ladder, .. }) => linear_reach(ladder, n),
            _ => Reach::Global,
        }
    }

    fn audio_reach(p: &EqParams, inputs: &[Shape]) -> Reach {
        match (inputs.first().and_then(audio_shape), Self::path(p, inputs)) {
            (Some(_), Path::Plain) => Reach::SameTime,
            (Some((_, _, Dim::Exact(n))), Path::Stateful | Path::Dynamic) => Reach::Aligned {
                grid: STATE_GRID,
                before: 0,
                lead: 0,
                after: 0,
                frames: n,
            },
            (Some((_, _, Dim::Exact(n))), Path::Linear { ladder, .. }) => linear_reach(ladder, n),
            _ => Reach::Global,
        }
    }

    fn audio_length_change(
        old: &EqParams,
        new: &EqParams,
        _old_in: &[Shape],
        _new_in: &[Shape],
    ) -> Option<Area> {
        (old == new).then_some(Area::Empty)
    }

    fn examples() -> Vec<Example<EqParams>> {
        examples()
    }
}

/// バンドを作る（例とテストの補助）。
pub fn band(kind: BandType, freq: f64, gain_db: f64, q: f64) -> Band {
    Band {
        kind,
        freq,
        gain_db,
        q,
        slope: 12,
        channel: BandChannel::All,
        enabled: true,
        dynamic: None,
    }
}

fn noise(rate: u32, channels: u16, frames: u64, seed: u64) -> InputGen {
    InputGen::AudioNoise {
        rate,
        channels,
        frames,
        seed,
    }
}

fn params(bands: Vec<Band>, gain_db: f64) -> EqParams {
    EqParams {
        bands,
        phase: Phase::Minimum,
        gain_db,
    }
}

/// 例（適合テストとゴールデンのシード）。
fn examples() -> Vec<Example<EqParams>> {
    use BandType::*;
    let cut = |kind, freq, slope| Band {
        slope,
        ..band(kind, freq, 0.0, 0.707)
    };
    let on = |mut b: Band, channel| {
        b.channel = channel;
        b
    };
    vec![
        Example {
            name: "bells-and-shelves",
            params: params(
                vec![
                    band(LowShelf, 120.0, 4.5, 0.707),
                    band(Bell, 950.0, -6.0, 2.5),
                    band(Bell, 3_200.0, 3.0, 0.9),
                    band(HighShelf, 9_000.0, -3.0, 1.2),
                ],
                -1.5,
            ),
            inputs: vec![noise(48_000, 2, 20_000, 91)],
        },
        Example {
            name: "cuts-notch-bandpass-tilt",
            params: params(
                vec![
                    cut(LowCut, 40.0, 18),
                    cut(HighCut, 15_000.0, 48),
                    band(Notch, 60.0, 0.0, 8.0),
                    band(BandPass, 2_000.0, 0.0, 0.6),
                    band(Tilt, 1_000.0, 4.0, 0.707),
                ],
                0.0,
            ),
            inputs: vec![noise(44_100, 2, 30_000, 92)],
        },
        // M/S と L・R のバンド（2 チャンネルを 1 組で流す）
        Example {
            name: "mid-side-and-sides",
            params: params(
                vec![
                    on(band(Bell, 500.0, 5.0, 1.0), BandChannel::Mid),
                    on(band(HighShelf, 6_000.0, -4.0, 0.707), BandChannel::Side),
                    on(band(Bell, 2_500.0, 3.0, 4.0), BandChannel::Left),
                    band(Bell, 120.0, -2.0, 1.4),
                    on(band(Bell, 7_000.0, 2.0, 2.0), BandChannel::Right),
                ],
                0.0,
            ),
            inputs: vec![noise(48_000, 2, 40_000, 93)],
        },
        // モノラル：S は外して警告、M・L は適用する
        Example {
            name: "mono-drops-side",
            params: params(
                vec![
                    on(band(Bell, 800.0, 6.0, 1.0), BandChannel::Mid),
                    on(band(Bell, 3_000.0, -6.0, 1.0), BandChannel::Side),
                    on(band(LowShelf, 200.0, 3.0, 0.707), BandChannel::Left),
                ],
                0.0,
            ),
            inputs: vec![noise(22_050, 1, 9_000, 94)],
        },
        // 3 チャンネル：L・R は 1・2 チャンネル目、M は外して警告
        Example {
            name: "three-channels",
            params: params(
                vec![
                    on(band(Bell, 1_000.0, 6.0, 1.0), BandChannel::Right),
                    on(band(Bell, 3_000.0, 6.0, 1.0), BandChannel::Mid),
                    band(HighCut, 6_000.0, 0.0, 0.707),
                ],
                0.0,
            ),
            inputs: vec![noise(16_000, 3, 8_000, 95)],
        },
        // ナイキストの近く・以上（8 kHz）：ベルは止め、ハイカット・ノッチは外す
        Example {
            name: "near-and-above-nyquist",
            params: params(
                vec![
                    band(Bell, 3_990.0, 6.0, 2.0),
                    band(HighShelf, 12_000.0, -6.0, 0.707),
                    cut(HighCut, 4_500.0, 24),
                    band(Notch, 4_000.0, 0.0, 4.0),
                    band(Bell, 300.0, -3.0, 40.0),
                ],
                0.0,
            ),
            inputs: vec![noise(8_000, 2, 8_000, 96)],
        },
        // チャンクの境をまたぐ長さ（状態の表の格子を 2 つまたぐ）
        Example {
            name: "crosses-audio-chunks",
            params: params(
                vec![
                    cut(LowCut, 25.0, 96),
                    band(Bell, 10.0, 12.0, 0.1),
                    band(Bell, 1_500.0, -30.0, 40.0),
                ],
                2.0,
            ),
            inputs: vec![noise(8_000, 2, 2 * AUDIO_CHUNK as u64 + 777, 97)],
        },
        // 信号のあとの無音を、遅い極（20 Hz の高い Q・48 dB/oct のローカット）に通す（サブノーマルの重さを測る形。F5）
        Example {
            name: "silence-after-signal",
            params: params(
                vec![
                    band(Bell, 20.0, 12.0, 18.0),
                    cut(LowCut, 20.0, 48),
                    band(LowShelf, 30.0, 6.0, 4.0),
                ],
                0.0,
            ),
            inputs: vec![InputGen::SineLevels {
                rate: 8_000,
                freq: 40,
                segments: vec![(4_000, -6), (60_000, -1_000)],
            }],
        },
        // NaN・∞：0 としてフィルタに通し、その位置は元の値（警告）
        Example {
            name: "non-finite-samples",
            params: params(vec![band(Bell, 1_000.0, 6.0, 1.0)], 0.0),
            inputs: vec![InputGen::NonFinite {
                base: Box::new(noise(8_000, 2, 9_000, 98)),
                at: vec![
                    (0, 10, NonFiniteSample::Nan),
                    (1, 4_000, NonFiniteSample::Inf),
                ],
            }],
        },
        // 何も変えない（Identity。申告しない）
        Example {
            name: "identity",
            params: params(
                vec![
                    band(Bell, 1_000.0, 0.0, 1.0),
                    Band {
                        enabled: false,
                        ..cut(LowCut, 100.0, 24)
                    },
                ],
                0.0,
            ),
            inputs: vec![noise(8_000, 2, 5_000, 99)],
        },
        // 出力の利得だけ（申告しない）
        Example {
            name: "gain-only",
            params: params(Vec::new(), -6.0),
            inputs: vec![noise(8_000, 1, 5_000, 100)],
        },
        // ---- 動くバンド（v2。M18 段 4。最小位相。`audio.eq_dynamic_state` を申告する） ----
        // 0 dB のベルを大きくなる音で下げる（動かないシェルフと混ぜる）
        Example {
            name: "dynamic-bell-cut",
            params: params(
                vec![
                    band(LowShelf, 120.0, 3.0, 0.707),
                    moving(band(Bell, 1_000.0, 0.0, 1.5), -30.0, -9.0, 5.0, 80.0, 4.0),
                ],
                -1.0,
            ),
            inputs: vec![InputGen::Swell {
                rate: 48_000,
                channels: 2,
                frames: 24_000,
                freqs: vec![1_000, 300],
                from_db: -40,
                to_db: 0,
            }],
        },
        // シェルフ：ローは超えたら上げ（比 2）、ハイは速い attack・比 100 で下げる（衝撃の繰り返し）
        Example {
            name: "dynamic-shelves",
            params: params(
                vec![
                    moving(
                        band(LowShelf, 200.0, -2.0, 0.707),
                        -24.0,
                        6.0,
                        1.0,
                        50.0,
                        2.0,
                    ),
                    moving(
                        band(HighShelf, 6_000.0, 0.0, 1.0),
                        -40.0,
                        -12.0,
                        0.1,
                        10.0,
                        100.0,
                    ),
                ],
                0.0,
            ),
            inputs: vec![InputGen::Bursts {
                rate: 44_100,
                channels: 2,
                frames: 30_000,
                period: 7_000,
                seed: 110,
            }],
        },
        // M/S の組：M と S のバンドは入力の M・S で検出する（L・すべてのバンドと混ぜる）
        Example {
            name: "dynamic-mid-side",
            params: params(
                vec![
                    cut(LowCut, 40.0, 12),
                    on(
                        moving(band(Bell, 800.0, 0.0, 1.0), -30.0, -6.0, 10.0, 150.0, 4.0),
                        BandChannel::Mid,
                    ),
                    on(
                        moving(
                            band(HighShelf, 5_000.0, 2.0, 0.707),
                            -36.0,
                            -10.0,
                            2.0,
                            100.0,
                            8.0,
                        ),
                        BandChannel::Side,
                    ),
                    on(band(Bell, 2_000.0, 3.0, 1.0), BandChannel::Left),
                ],
                0.0,
            ),
            inputs: vec![noise(48_000, 2, 30_000, 111)],
        },
        // L だけの動くバンド（チャンネルごとに独立。R は動かない）
        Example {
            name: "dynamic-left-only",
            params: params(
                vec![on(
                    moving(band(Bell, 1_000.0, 2.0, 2.0), -20.0, -8.0, 3.0, 60.0, 3.0),
                    BandChannel::Left,
                )],
                0.0,
            ),
            inputs: vec![InputGen::Swell {
                rate: 16_000,
                channels: 2,
                frames: 12_000,
                freqs: vec![1_000],
                from_db: -30,
                to_db: -3,
            }],
        },
        // モノラル：S の動くバンドは外して警告、M は適用する
        Example {
            name: "dynamic-mono-drops-side",
            params: params(
                vec![
                    on(
                        moving(band(Bell, 600.0, 0.0, 1.0), -24.0, -6.0, 5.0, 100.0, 4.0),
                        BandChannel::Mid,
                    ),
                    on(
                        moving(band(Bell, 3_000.0, 0.0, 1.0), -24.0, -6.0, 5.0, 100.0, 4.0),
                        BandChannel::Side,
                    ),
                ],
                0.0,
            ),
            inputs: vec![noise(22_050, 1, 9_000, 112)],
        },
        // 動いたあとの利得は ±30 dB に止める（26 dB ＋ 30 dB）
        Example {
            name: "dynamic-clamps-gain",
            params: params(
                vec![moving(
                    band(Bell, 500.0, 26.0, 1.0),
                    -60.0,
                    30.0,
                    0.1,
                    10.0,
                    100.0,
                )],
                -24.0,
            ),
            inputs: vec![noise(8_000, 1, 4_000, 113)],
        },
        // 幅 0 の動きは動きなし（`audio.eq_state` を申告し、値は動きのないバンドと同じ）
        Example {
            name: "dynamic-range-zero",
            params: params(
                vec![moving(
                    band(Bell, 1_000.0, 4.0, 1.0),
                    -30.0,
                    0.0,
                    10.0,
                    150.0,
                    4.0,
                )],
                0.0,
            ),
            inputs: vec![noise(8_000, 2, 5_000, 114)],
        },
        // チャンクの境をまたぐ長さ（速い動き）
        Example {
            name: "dynamic-crosses-chunks",
            params: params(
                vec![
                    moving(band(Bell, 300.0, 0.0, 0.7), -12.0, -12.0, 0.1, 10.0, 100.0),
                    moving(
                        band(HighShelf, 2_500.0, -3.0, 0.707),
                        -18.0,
                        9.0,
                        0.5,
                        30.0,
                        4.0,
                    ),
                ],
                0.0,
            ),
            inputs: vec![noise(8_000, 2, AUDIO_CHUNK as u64 + 999, 115)],
        },
        // NaN・∞：0 として検出とフィルタに通し、その位置は元の値（警告）
        Example {
            name: "dynamic-non-finite",
            params: params(
                vec![moving(
                    band(Bell, 1_000.0, 0.0, 1.0),
                    -24.0,
                    -6.0,
                    1.0,
                    50.0,
                    4.0,
                )],
                0.0,
            ),
            inputs: vec![InputGen::NonFinite {
                base: Box::new(noise(8_000, 2, 6_000, 116)),
                at: vec![
                    (0, 10, NonFiniteSample::Nan),
                    (1, 3_000, NonFiniteSample::Inf),
                ],
            }],
        },
        // ---- 直線位相（M17 段 7。状態の表を申告しない） ----
        // ベル・カット・シェルフと出力の利得（ローカットの帯域で L = 8,193・ブロック 8,192。ブロックを 3 つまたぐ）
        Example {
            name: "linear-bells-and-cut",
            params: linear(
                vec![
                    Band {
                        slope: 24,
                        ..band(LowCut, 200.0, 0.0, 0.707)
                    },
                    band(Bell, 1_000.0, 6.0, 1.0),
                    band(HighShelf, 8_000.0, -3.0, 0.707),
                ],
                -1.5,
            ),
            inputs: vec![noise(48_000, 2, 20_000, 101)],
        },
        // M/S と L・R・すべてのバンド（ビンごとの 2×2 の行列。FIR 4 本で 2 チャンネルを 1 組に）
        Example {
            name: "linear-mid-side",
            params: linear(
                vec![
                    on(band(Bell, 500.0, 5.0, 1.0), BandChannel::Mid),
                    on(band(HighShelf, 6_000.0, -4.0, 0.707), BandChannel::Side),
                    on(band(Bell, 2_500.0, 3.0, 4.0), BandChannel::Left),
                    band(Bell, 3_000.0, -2.0, 1.4),
                ],
                0.0,
            ),
            inputs: vec![noise(48_000, 2, 9_000, 102)],
        },
        // 3 チャンネル：L・R は 1・2 チャンネル目、M は外して警告（チャンネルごとの FIR。1・3 チャンネル目はハイカットだけの
        // FIR を分け合う）
        Example {
            name: "linear-three-channels",
            params: linear(
                vec![
                    on(band(Bell, 1_000.0, 6.0, 1.0), BandChannel::Right),
                    on(band(Bell, 3_000.0, 6.0, 1.0), BandChannel::Mid),
                    band(HighCut, 6_000.0, 0.0, 0.707),
                ],
                1.0,
            ),
            inputs: vec![noise(16_000, 3, 6_000, 103)],
        },
        // 遅れ（D = 2,048）より短い入力（窓は 0 で埋まる）
        Example {
            name: "linear-shorter-than-delay",
            params: linear(vec![cut(LowCut, 40.0, 12)], 0.0),
            inputs: vec![noise(8_000, 1, 1_500, 104)],
        },
        // 長さの上限に届く（20 Hz の Q 40。L = 65,537・ブロック = チャンク）。チャンクとブロックの境をまたぐ
        Example {
            name: "linear-capped-crosses-chunks",
            params: linear(
                vec![band(Bell, 20.0, 6.0, 40.0), band(Bell, 1_500.0, -6.0, 2.0)],
                0.0,
            ),
            inputs: vec![noise(8_000, 2, AUDIO_CHUNK as u64 + 4_321, 105)],
        },
        // NaN・∞：窓の中で 0 として通し、その位置は元の値（直線位相は警告しない）
        Example {
            name: "linear-non-finite",
            params: linear(vec![band(Bell, 1_000.0, 6.0, 1.0)], 0.0),
            inputs: vec![InputGen::NonFinite {
                base: Box::new(noise(8_000, 2, 3_000, 106)),
                at: vec![
                    (0, 10, NonFiniteSample::Nan),
                    (1, 1_000, NonFiniteSample::Inf),
                ],
            }],
        },
        // L だけのバンド：R はどのバンドも該当しないので FIR を作らず出力の利得だけ（最小位相と同じ値）
        Example {
            name: "linear-left-only",
            params: linear(
                vec![on(band(Bell, 2_000.0, 5.0, 1.5), BandChannel::Left)],
                -2.0,
            ),
            inputs: vec![noise(16_000, 2, 5_000, 108)],
        },
        // M/S の組と有限でないサンプル（片方のチャンネルだけ。もう片方へ広げない）
        Example {
            name: "linear-mid-side-non-finite",
            params: linear(
                vec![
                    on(band(Bell, 1_000.0, 6.0, 1.0), BandChannel::Mid),
                    on(band(HighShelf, 3_000.0, -4.0, 0.707), BandChannel::Side),
                ],
                0.0,
            ),
            inputs: vec![InputGen::NonFinite {
                base: Box::new(noise(8_000, 2, 3_000, 109)),
                at: vec![
                    (1, 300, NonFiniteSample::Nan),
                    (0, 2_000, NonFiniteSample::Inf),
                ],
            }],
        },
        // 何も変えない（位相によらず Identity）
        Example {
            name: "linear-identity",
            params: linear(vec![band(Bell, 1_000.0, 0.0, 1.0)], 0.0),
            inputs: vec![noise(8_000, 2, 3_000, 107)],
        },
    ]
}

/// 動きを付けたバンド（例とテストの補助）。
pub fn moving(
    b: Band,
    threshold_db: f64,
    range_db: f64,
    attack_ms: f64,
    release_ms: f64,
    ratio: f64,
) -> Band {
    Band {
        dynamic: Some(Dynamic {
            threshold_db,
            range_db,
            attack_ms,
            release_ms,
            ratio,
        }),
        ..b
    }
}

/// 直線位相の引数（例とテストの補助）。
fn linear(bands: Vec<Band>, gain_db: f64) -> EqParams {
    EqParams {
        phase: Phase::Linear,
        ..params(bands, gain_db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::NoMonitor;

    fn eq_json(bands: serde_json::Value) -> serde_json::Value {
        json!({ "bands": bands, "phase": "minimum", "gainDb": 0.0 })
    }

    /// 範囲の確認：24 個まで・周波数・利得・Q（シェルフは 4 まで）・傾き・段の数 48 まで。
    #[test]
    fn ranges_are_checked() {
        let schema = EqParams::schema();
        let bad = |b: serde_json::Value| !schema.check_ranges(&eq_json(b)).is_empty();
        assert!(!bad(
            json!([{ "type": "bell", "freq": 1000.0, "gainDb": 3.0, "q": 1.0 }])
        ));
        assert!(bad(json!([{ "type": "bell", "freq": 5.0 }])));
        assert!(bad(
            json!([{ "type": "bell", "freq": 1000.0, "gainDb": 31.0 }])
        ));
        assert!(bad(json!([{ "type": "bell", "freq": 1000.0, "q": 41.0 }])));
        assert!(bad(
            json!([{ "type": "lowShelf", "freq": 1000.0, "q": 4.5 }])
        ));
        assert!(!bad(json!([{ "type": "bell", "freq": 1000.0, "q": 4.5 }])));
        assert!(bad(
            json!([{ "type": "lowCut", "freq": 100.0, "slope": 30 }])
        ));
        let many: Vec<_> = (0..25)
            .map(|_| json!({ "type": "bell", "freq": 100.0 }))
            .collect();
        assert!(bad(json!(many)));
        // 96 dB/oct のカット 6 本（48 段）は通り、7 本（56 段）は拒否する。オフのバンドは数えない
        let cuts = |n: usize, off: usize| {
            let mut v: Vec<_> = (0..n)
                .map(|_| json!({ "type": "lowCut", "freq": 100.0, "slope": 96 }))
                .collect();
            v.extend((0..off).map(
                |_| json!({ "type": "lowCut", "freq": 100.0, "slope": 96, "enabled": false }),
            ));
            json!(v)
        };
        assert!(!bad(cuts(6, 3)));
        assert!(bad(cuts(7, 0)));
    }

    /// 推論の扱い：ナイキスト以上のローカット・バンドパスは拒否し、ハイカット・ノッチは外し、ベル・シェルフ・チルトは止める。
    /// 直線位相も同じに解く（段 6 までは拒否していた）。
    #[test]
    fn nyquist_and_channels_follow_the_rules() {
        use BandType::*;
        let p = |b: Band| params(vec![b], 0.0);
        assert!(resolve(&p(band(LowCut, 5_000.0, 0.0, 0.7)), 8_000, 2).is_err());
        assert!(resolve(&p(band(BandPass, 4_000.0, 0.0, 0.7)), 8_000, 2).is_err());
        let r = resolve(&p(band(HighCut, 4_000.0, 0.0, 0.7)), 8_000, 2).unwrap();
        assert!(r.bands.is_empty() && r.warnings[0].code == IssueCode::BandDropped);
        let r = resolve(&p(band(Notch, 6_000.0, 0.0, 0.7)), 8_000, 2).unwrap();
        assert!(r.bands.is_empty() && r.warnings[0].code == IssueCode::BandDropped);
        for kind in [Bell, LowShelf, HighShelf, Tilt] {
            let r = resolve(&p(band(kind, 9_000.0, 3.0, 0.7)), 8_000, 2).unwrap();
            assert_eq!(r.bands.len(), 1, "{kind:?}");
            assert_eq!(r.warnings[0].code, IssueCode::FrequencyClamped, "{kind:?}");
        }
        let mut lin = p(band(Bell, 1_000.0, 3.0, 1.0));
        lin.phase = Phase::Linear;
        assert_eq!(
            resolve(&lin, 48_000, 2).unwrap(),
            resolve(&p(band(Bell, 1_000.0, 3.0, 1.0)), 48_000, 2).unwrap()
        );
        // 0 dB のベル・オフのバンドは段を作らない
        let r = resolve(&p(band(Bell, 1_000.0, 0.0, 1.0)), 48_000, 2).unwrap();
        assert!(r.bands.is_empty() && r.warnings.is_empty());
        let mut off = band(Bell, 1_000.0, 6.0, 1.0);
        off.enabled = false;
        let r = resolve(&p(off), 48_000, 2).unwrap();
        assert!(r.bands.is_empty() && r.warnings.is_empty());
        // チャンネルの行き先：モノラルは L・R・M をすべてに、S は外す。ステレオは L・R を 1・2 チャンネル目に、M/S は
        // M/S の領域に。3 チャンネル以上は L・R を 1・2 チャンネル目に、M/S は外す。
        let to = |ch: BandChannel, channels: usize| {
            let mut b = band(Bell, 1_000.0, 3.0, 1.0);
            b.channel = ch;
            let r = resolve(&p(b), 48_000, channels).unwrap();
            (
                r.bands.first().map(|b| b.target),
                r.warnings.first().map(|w| w.code),
            )
        };
        use BandChannel as C;
        let dropped = (None, Some(IssueCode::BandDropped));
        for (ch, mono, stereo, three) in [
            (
                C::All,
                Some(Target::All),
                Some(Target::All),
                Some(Target::All),
            ),
            (
                C::Left,
                Some(Target::All),
                Some(Target::Channel(0)),
                Some(Target::Channel(0)),
            ),
            (
                C::Right,
                Some(Target::All),
                Some(Target::Channel(1)),
                Some(Target::Channel(1)),
            ),
            (C::Mid, Some(Target::All), Some(Target::Mid), None),
            (C::Side, None, Some(Target::Side), None),
        ] {
            for (channels, want) in [(1, mono), (2, stereo), (3, three), (6, three)] {
                let got = to(ch, channels);
                match want {
                    Some(t) => assert_eq!(got, (Some(t), None), "{ch:?} {channels}"),
                    None => assert_eq!(got, dropped, "{ch:?} {channels}"),
                }
            }
        }
    }

    /// 素朴な参照：バンドごと・チャンネルごとに、1 サンプルずつ DF-I を回す（M/S は毎サンプルで変換し直す形でなく、カーネルと同じ
    /// 「領域が替わる箇所だけ」の規則を素直に書いたもの）。
    fn reference(p: &EqParams, planes: &[Vec<f32>], rate: u32) -> Vec<Vec<f32>> {
        crate::testing::eq::reference(p, planes, rate).unwrap()
    }

    /// 最小位相のすべての例で、操作の値（表を解いてカーネルで描いたもの）が素朴な参照とビット一致し、警告が推論の扱いのとおり。
    #[test]
    fn examples_match_the_reference() {
        let engine = crate::Engine::new().unwrap();
        for ex in examples()
            .into_iter()
            .filter(|ex| ex.params.phase == Phase::Minimum)
        {
            let input = ex.inputs[0].generate().unwrap();
            let Value::Audio(a) = &input else { panic!() };
            let planes: Vec<Vec<f32>> = (0..a.channels())
                .map(|c| {
                    let mut p = vec![0f32; a.frames()];
                    a.read(c, 0, &mut p).unwrap();
                    p
                })
                .collect();
            let graph = crate::testing::single_node_graph(
                Eq::ID,
                Eq::VERSION,
                serde_json::to_value(&ex.params).unwrap(),
            )
            .unwrap();
            let r = crate::testing::render_full(
                &engine,
                &graph,
                input.clone(),
                crate::digest::Digest::default(),
                &NoMonitor,
            )
            .unwrap();
            let Value::Audio(got) = &r.outputs[0].value else {
                panic!()
            };
            let want = reference(&ex.params, &planes, a.rate());
            for (c, w) in want.iter().enumerate() {
                let mut g = vec![0f32; got.frames()];
                got.read(c, 0, &mut g).unwrap();
                assert!(
                    g.iter().zip(w).all(|(x, y)| x.to_bits() == y.to_bits()),
                    "{}：チャンネル {c}",
                    ex.name
                );
            }
            let codes: Vec<IssueCode> = r.warnings.iter().map(|w| w.code).collect();
            let want_codes: &[IssueCode] = match ex.name {
                "mono-drops-side" | "three-channels" | "dynamic-mono-drops-side" => {
                    &[IssueCode::BandDropped]
                }
                "near-and-above-nyquist" => &[
                    IssueCode::FrequencyClamped,
                    IssueCode::FrequencyClamped,
                    IssueCode::BandDropped,
                    IssueCode::BandDropped,
                ],
                "non-finite-samples" | "dynamic-non-finite" => &[IssueCode::NonFiniteSamples],
                _ => &[],
            };
            assert_eq!(codes, want_codes, "{}", ex.name);
        }
    }

    /// 動くバンドの例は本当に動く（動きを外した値と違う）。幅 0 の動きは動きのないバンドとビット単位で同じ。直線位相との組は
    /// 拒否する。動きはベル・シェルフだけに書け、範囲を確認する。
    #[test]
    fn dynamic_bands_move_and_are_checked() {
        let strip = |p: &EqParams| EqParams {
            bands: p
                .bands
                .iter()
                .map(|b| Band {
                    dynamic: None,
                    ..b.clone()
                })
                .collect(),
            ..p.clone()
        };
        for ex in examples()
            .into_iter()
            .filter(|ex| ex.params.bands.iter().any(|b| b.dynamic.is_some()))
        {
            let input = ex.inputs[0].generate().unwrap();
            let Value::Audio(a) = &input else { panic!() };
            let planes: Vec<Vec<f32>> = (0..a.channels())
                .map(|c| {
                    let mut p = vec![0f32; a.frames()];
                    a.read(c, 0, &mut p).unwrap();
                    p
                })
                .collect();
            let moved = reference(&ex.params, &planes, a.rate());
            let still = reference(&strip(&ex.params), &planes, a.rate());
            let same = moved
                .iter()
                .flatten()
                .zip(still.iter().flatten())
                .all(|(x, y)| x.to_bits() == y.to_bits());
            assert_eq!(same, ex.name == "dynamic-range-zero", "{}", ex.name);
        }
        // 直線位相と動くバンドは拒否する（幅 0 は動きなしなので通す）
        let mut lin = params(
            vec![moving(
                band(BandType::Bell, 1_000.0, 0.0, 1.0),
                -24.0,
                -6.0,
                10.0,
                150.0,
                4.0,
            )],
            0.0,
        );
        lin.phase = Phase::Linear;
        let e = resolve(&lin, 48_000, 2).unwrap_err();
        assert_eq!(e.0[0].code, IssueCode::BadParams);
        lin.bands[0].dynamic.as_mut().unwrap().range_db = 0.0;
        assert!(resolve(&lin, 48_000, 2).is_ok());
        // 範囲：ベル・シェルフだけ・各項目の上下限・未知の項目
        let schema = EqParams::schema();
        let bad = |b: serde_json::Value| !schema.check_ranges(&eq_json(b)).is_empty();
        let dynamic = |kind: &str, d: serde_json::Value| json!([{ "type": kind, "freq": 1000.0, "dynamic": d }]);
        for kind in ["bell", "lowShelf", "highShelf"] {
            assert!(!bad(dynamic(kind, json!({}))), "{kind}");
        }
        for kind in ["lowCut", "highCut", "notch", "bandPass", "tilt"] {
            assert!(bad(dynamic(kind, json!({}))), "{kind}");
        }
        for (key, lo, hi) in [
            ("thresholdDb", -60.5, 0.5),
            ("rangeDb", -30.5, 30.5),
            ("attackMs", 0.05, 250.5),
            ("releaseMs", 9.5, 2_500.5),
            ("ratio", 0.5, 100.5),
        ] {
            assert!(bad(dynamic("bell", json!({ key: lo }))), "{key}");
            assert!(bad(dynamic("bell", json!({ key: hi }))), "{key}");
        }
        let parsed: Result<EqParams, _> =
            serde_json::from_value(eq_json(dynamic("bell", json!({ "knee": 6.0 }))));
        assert!(parsed.is_err());
        // 書かない項目は既定値、動きのないバンドは `dynamic` を書かない（v1 と同じ正規の形）
        let p: EqParams = serde_json::from_value(eq_json(dynamic("bell", json!({})))).unwrap();
        assert_eq!(p.bands[0].dynamic, Some(DYN_DEFAULT));
        let p: EqParams =
            serde_json::from_value(eq_json(json!([{ "type": "bell", "freq": 1000.0 }]))).unwrap();
        assert!(
            serde_json::to_value(&p).unwrap()["bands"][0]
                .get("dynamic")
                .is_none()
        );
    }

    /// 正弦の掃引：定常の正弦の出力の振幅が、係数から求めたデジタルの応答と ±0.05 dB（各型・端の周波数）。
    #[test]
    fn sine_sweep_matches_the_digital_response() {
        use BandType::*;
        let rate = 48_000u32;
        let cases = vec![
            band(Bell, 1_000.0, 9.0, 1.5),
            band(Bell, 18_000.0, -12.0, 3.0),
            band(LowShelf, 300.0, 6.0, 2.0),
            band(HighShelf, 8_000.0, -9.0, 0.5),
            Band {
                slope: 36,
                ..band(LowCut, 200.0, 0.0, 0.7)
            },
            Band {
                slope: 18,
                ..band(HighCut, 5_000.0, 0.0, 0.7)
            },
            band(Notch, 2_000.0, 0.0, 2.0),
            band(BandPass, 700.0, 0.0, 1.0),
            band(Tilt, 1_000.0, 6.0, 0.7),
        ];
        for b in cases {
            let p = params(vec![b.clone()], 0.0);
            let r = resolve(&p, rate, 1).unwrap();
            for f in [60.0, 440.0, 1_000.0, 3_000.0, 9_000.0, 15_000.0] {
                let n = 48_000usize;
                let x: Vec<f32> = (0..n)
                    .map(|i| {
                        (0.25
                            * crate::math::sin(
                                2.0 * std::f64::consts::PI * f * i as f64 / f64::from(rate),
                            )) as f32
                    })
                    .collect();
                let y = &reference(&p, std::slice::from_ref(&x), rate)[0];
                // 後ろ半分の RMS の比（定常）
                let rms = |v: &[f32]| {
                    (v[n / 2..]
                        .iter()
                        .map(|s| f64::from(*s) * f64::from(*s))
                        .sum::<f64>()
                        / (n / 2) as f64)
                        .sqrt()
                };
                let got = 20.0 * crate::math::log10(rms(y) / rms(&x));
                let w = 2.0 * std::f64::consts::PI * f / f64::from(rate);
                let want: f64 = r.bands[0].sections.iter().map(|s| s.db(w)).sum();
                if want < -60.0 {
                    continue;
                }
                assert!((got - want).abs() < 0.05, "{b:?} {f} Hz：{got} と {want}");
            }
        }
    }

    /// 曲線は、推論を通したバンドの段の振幅の和で、合成は出力の利得を足す。
    #[test]
    fn curve_sums_the_sections() {
        use BandType::*;
        let p = params(
            vec![
                band(Bell, 1_000.0, 6.0, 1.0),
                band(Bell, 30_000.0, 3.0, 1.0),
            ],
            -2.0,
        );
        let freqs = [100.0, 1_000.0, 10_000.0];
        let c = curve(&p, 48_000, 2, &freqs).unwrap();
        assert_eq!(c.bands.len(), 2);
        assert!((c.bands[0].db[1] - 6.0).abs() < 1e-6);
        for (k, t) in c.total.iter().enumerate() {
            let sum: f64 = c.bands.iter().map(|b| b.db[k]).sum();
            assert!((t - (sum - 2.0)).abs() < 1e-9);
        }
    }
}
