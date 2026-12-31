//! `audio.compress` v1：コンプレッサー（M18 段 2。docs/editing.md §18.8、ADR-231 (8)・ADR-243・ADR-244）。
//!
//! - 引数：スタイル（クリーン・パンチ・オプト）・検出（ピーク・RMS）・しきい値・比（1〜100 か ∞）・ニー・range（圧縮量の
//!   上限）・attack・release・hold・先読み・リンク（%）・M/S・サイドチェーンのフィルタ（`audio.eq` のバンド）・mix（%）・
//!   出力の利得。
//! - 式（凍結）：部品 `audio::dynamics`（[`Machine`]）。RMS の窓は [`RMS_MS`]、先読みと hold は ⌊ms·rate/1,000⌋ フレーム
//!   （[`frames_of_ms`]）、リンク λ = link/100、mix = mix/100、出力の利得 G = 10^(gainDb/20) は圧縮した側だけに掛ける
//!   （出力 = mix·(G·g·x) + (1 − mix)·x）。
//!   - クリーン：前向き。対数の領域の滑らかな attack・release（hold・小さい圧縮量を 0 にする境 `SNAP_DB`）。
//!   - パンチ：帰還型（1 サンプル前の利得を検出の信号に掛ける）。先読みは使わない（値を持っていても 0。欄は出さない）。静的な
//!     曲線は帰還の式（定常で y = 曲線(x − y)。実効の比 (2R − 1)/R、∞ は 2:1）で、引数の曲線より緩い（ADR-244）。
//!   - オプト：前向き ＋ 入力に応じた release（深さ [`OPTO_DEPTH_DB`] 以上は release × [`OPTO_FAST`] の時定数、0 に近づくほど
//!     release の時定数へ、2 つの係数の間を直線で補う）。
//! - 推論の扱い（凍結）：サイドチェーンのバンドはチャンネルの指定を見ず（すべてとして）1 チャンネルに割り当てる（ナイキストの
//!   扱いは `audio.eq` と同じ：ローカット・バンドパスは拒否し、ハイカット・ノッチは外し、ほかは止めて警告）。M/S は 2 チャンネル
//!   だけで、ほかは無視して警告（`MidSideIgnored`）。
//! - 何も変えない引数（mix 0、または比 1・range 0 で出力の利得 0 dB）は入力のまま（`Identity`）、比 1・range 0 で利得だけが
//!   残るなら倍率 mix·G + (1 − mix) のカーネル（`GainKernel`）で、どちらも状態の表を申告しない。
//! - 状態は内部用の解析 `audio.compress_state` v1 の表（引数は状態に効くものだけ。mix・出力の利得は入れない）。カーネルは表から
//!   区間を描く（`StatefulKernel`）。有限でない入力は 0 として検出し、その位置は元の値（警告 `NonFiniteSamples`）。
//! - 表示だけの系列は圧縮量 −y（dB）を検出の信号ごと（独立は各チャンネル、リンク・M/S は組の幅の本数）。

use std::fmt;
use std::sync::Arc;

use serde::de::{self, Deserializer, Unexpected, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;

use crate::analysis::Need;
use crate::analysis::audio::compress_state::{CompressState, CompressStateParams};
use crate::audio::biquad::Section;
use crate::audio::dynamics::{Design, Detection, Machine, frames_of_ms};
use crate::audio::state::{STATE_GRID, Stateful, StatefulKernel, stateful_work};
use crate::audio::{AudioKernel, Identity, render_all};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, ParamSpec, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::audio::eq::{Band, BandChannel, BandType, EqParams, Phase, band, resolve};
use crate::ops::audio::gain::GainKernel;
use crate::ops::util::{audio_of, audio_shape};
use crate::render::region::{Area, Reach};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::{InputGen, NonFiniteSample};
use crate::value::{AUDIO_CHUNK, Value};

/// 比の上限（これより大きい比は ∞ を選ぶ）。
pub const RATIO_MAX: f64 = 100.0;
/// RMS の窓の時定数（ms。凍結）。
pub const RMS_MS: f64 = 10.0;
/// オプトの速い側の release の割合（release × これ。凍結。ピークの列の圧縮量の軌跡を見て利用者が決めた：release 500 ms・13.5 dB
/// から半分まで 65 ms・1 dB まで 399 ms。ADR-244）。
pub const OPTO_FAST: f64 = 0.1;
/// オプトの release が速い側になる圧縮量（dB。凍結。ADR-244）。
pub const OPTO_DEPTH_DB: f64 = 12.0;

/// スタイル。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Style {
    /// 前向き。対数の領域の滑らかな attack・release。
    #[default]
    Clean,
    /// 帰還型（出力から検出）。先読みなし。
    Punch,
    /// 前向き ＋ 入力に応じて伸びる release。
    Opto,
}

/// 比（1 以上の数か ∞）。JSON は数か文字列 `"inf"`（引数の型 `ParamKind::CompressionRatio`）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ratio {
    Finite(f64),
    Infinite,
}

impl Ratio {
    /// 曲線に渡す値（∞ は `f64::INFINITY`）。
    pub fn value(self) -> f64 {
        match self {
            Self::Finite(r) => r,
            Self::Infinite => f64::INFINITY,
        }
    }
}

impl Serialize for Ratio {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Finite(r) => s.serialize_f64(*r),
            Self::Infinite => s.serialize_str("inf"),
        }
    }
}

impl<'de> Deserialize<'de> for Ratio {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = Ratio;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("比（数か \"inf\"）")
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Ratio, E> {
                Ok(Ratio::Finite(v))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Ratio, E> {
                Ok(Ratio::Finite(v as f64))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Ratio, E> {
                Ok(Ratio::Finite(v as f64))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Ratio, E> {
                if v == "inf" {
                    Ok(Ratio::Infinite)
                } else {
                    Err(E::invalid_value(Unexpected::Str(v), &self))
                }
            }
        }
        d.deserialize_any(V)
    }
}

/// 引数（書いていない引数は既定の値）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct CompressParams {
    pub style: Style,
    pub detection: Detection,
    pub threshold_db: f64,
    pub ratio: Ratio,
    pub knee_db: f64,
    /// 圧縮量の上限（dB）。
    pub range_db: f64,
    pub attack_ms: f64,
    pub release_ms: f64,
    pub hold_ms: f64,
    /// 先読み（ms。パンチでは使わない）。
    pub lookahead_ms: f64,
    /// リンク（%）。
    pub link: f64,
    pub mid_side: bool,
    /// サイドチェーンのフィルタ（`audio.eq` のバンド。チャンネルの指定は見ない）。
    pub sidechain: Vec<Band>,
    /// 並列の割合（%）。
    pub mix: f64,
    /// 出力の利得（dB。圧縮した側だけ）。
    pub gain_db: f64,
}

impl Default for CompressParams {
    fn default() -> Self {
        Self {
            style: Style::Clean,
            detection: Detection::Peak,
            threshold_db: -18.0,
            ratio: Ratio::Finite(4.0),
            knee_db: 6.0,
            range_db: 60.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            hold_ms: 0.0,
            lookahead_ms: 0.0,
            link: 100.0,
            mid_side: false,
            sidechain: Vec::new(),
            mix: 100.0,
            gain_db: 0.0,
        }
    }
}

fn float(min: f64, max: f64, step: f64) -> ParamKind {
    ParamKind::Float { min, max, step }
}

fn advanced(s: ParamSpec) -> ParamSpec {
    ParamSpec {
        advanced: true,
        ..s
    }
}

impl OpParams for CompressParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec(
                    "style",
                    ParamKind::Enum {
                        values: &["clean", "punch", "opto"],
                    },
                    Unit::None,
                    json!("clean"),
                ),
                spec(
                    "detection",
                    ParamKind::Enum {
                        values: &["peak", "rms"],
                    },
                    Unit::None,
                    json!("peak"),
                ),
                spec(
                    "thresholdDb",
                    float(-60.0, 0.0, 0.1),
                    Unit::Db,
                    json!(-18.0),
                ),
                spec(
                    "ratio",
                    ParamKind::CompressionRatio {
                        min: 1.0,
                        max: RATIO_MAX,
                        step: 0.1,
                    },
                    Unit::Times,
                    json!(4.0),
                ),
                spec("kneeDb", float(0.0, 72.0, 0.1), Unit::Db, json!(6.0)),
                spec("rangeDb", float(0.0, 60.0, 0.1), Unit::Db, json!(60.0)),
                spec(
                    "attackMs",
                    float(0.005, 250.0, 0.005),
                    Unit::Ms,
                    json!(10.0),
                ),
                spec(
                    "releaseMs",
                    float(10.0, 2_500.0, 1.0),
                    Unit::Ms,
                    json!(100.0),
                ),
                advanced(spec("holdMs", float(0.0, 500.0, 0.1), Unit::Ms, json!(0.0))),
                spec("lookaheadMs", float(0.0, 20.0, 0.01), Unit::Ms, json!(0.0))
                    .when("style", &["clean", "opto"]),
                advanced(spec(
                    "link",
                    float(0.0, 100.0, 1.0),
                    Unit::Percent,
                    json!(100.0),
                )),
                advanced(spec("midSide", ParamKind::Bool, Unit::None, json!(false))),
                advanced(spec(
                    "sidechain",
                    ParamKind::EqBands { dynamic: false },
                    Unit::None,
                    json!([]),
                )),
                spec("mix", float(0.0, 100.0, 1.0), Unit::Percent, json!(100.0)),
                spec("gainDb", float(-24.0, 24.0, 0.1), Unit::Db, json!(0.0)),
            ],
        }
    }
}

impl CompressParams {
    /// 状態の表を使わずに描ける引数なら、出力の倍率（1 は入力のまま）：mix 0 は 1、曲線が平ら（比 1 か range 0）なら
    /// mix·G + (1 − mix)。
    pub fn plain_factor(&self) -> Option<f64> {
        let m = self.mix / 100.0;
        if m == 0.0 {
            return Some(1.0);
        }
        let flat = self.range_db <= 0.0 || matches!(self.ratio, Ratio::Finite(r) if r <= 1.0);
        flat.then(|| m * crate::math::db_to_gain(self.gain_db) + (1.0 - m))
    }
}

/// サイドチェーンのバンドを段にする（チャンネルの指定は見ずに 1 チャンネルとして `audio.eq` の推論の扱いを適用する。全バンドの
/// 段を順に）。戻り値は（段, 警告）。拒否する周波数はエラー（引数 `sidechain`）。
pub fn sidechain_sections(bands: &[Band], rate: u32) -> Result<(Vec<Section>, Vec<Issue>), Issues> {
    if bands.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let p = EqParams {
        bands: bands
            .iter()
            .map(|b| Band {
                channel: BandChannel::All,
                ..b.clone()
            })
            .collect(),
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
    let warnings = r
        .warnings
        .into_iter()
        .map(|w| w.param("sidechain"))
        .collect();
    Ok((
        r.bands.into_iter().flat_map(|b| b.sections).collect(),
        warnings,
    ))
}

/// 状態に効く引数から処理の設定を作る（推論で拒否する引数はエラー）。
pub fn design(p: &CompressStateParams, rate: u32) -> Result<Design, Issues> {
    let (sections, _) = sidechain_sections(&p.sidechain, rate)?;
    let punch = p.style == Style::Punch;
    Ok(Design {
        detection: p.detection,
        rms_seconds: RMS_MS / 1_000.0,
        attack_seconds: p.attack_ms / 1_000.0,
        release_seconds: p.release_ms / 1_000.0,
        hold_frames: frames_of_ms(p.hold_ms, rate),
        program_release: (p.style == Style::Opto)
            .then(|| (p.release_ms * OPTO_FAST / 1_000.0, OPTO_DEPTH_DB)),
        link: p.link / 100.0,
        mid_side: p.mid_side,
        sidechain: sections,
        lookahead: if punch {
            0
        } else {
            frames_of_ms(p.lookahead_ms, rate)
        },
        threshold_db: p.threshold_db,
        ratio: p.ratio.value(),
        knee_db: p.knee_db,
        range_db: p.range_db,
        feedback: punch,
    })
}

/// 処理を作る（`makeup`（倍率）・`mix`（0〜1）は出力だけに効く。表を作るときは何でもよい）。
pub fn machine(
    p: &CompressStateParams,
    rate: u32,
    channels: usize,
    makeup: f64,
    mix: f64,
) -> Result<Machine, EngineError> {
    let d = design(p, rate).map_err(EngineError::Invalid)?;
    Ok(Machine::new(&d, channels, rate, makeup, mix))
}

/// コンプレッサー。
pub struct Compress;

impl Compress {
    /// 入力の形のレート・チャンネル（音声でなければ None）。
    fn rate_channels(inputs: &[Shape]) -> Option<(u32, usize)> {
        inputs
            .first()
            .and_then(audio_shape)
            .map(|(rate, ch, _)| (rate, usize::from(ch)))
    }

    /// 長さの決まった音声の形の、状態の表を使うときの先読み（フレーム）と長さ。
    fn stateful_reach(p: &CompressParams, inputs: &[Shape]) -> Option<(u64, u64)> {
        if p.plain_factor().is_some() {
            return None;
        }
        match inputs.first().and_then(audio_shape) {
            Some((rate, _, Dim::Exact(n))) => {
                let l = if p.style == Style::Punch {
                    0
                } else {
                    frames_of_ms(p.lookahead_ms, rate)
                };
                Some((l, n))
            }
            _ => None,
        }
    }

    fn kernel(
        p: &CompressParams,
        input: &Value,
        cx: &mut ApplyCx<'_>,
    ) -> Result<Box<dyn AudioKernel>, EngineError> {
        let audio = audio_of(input, Self::ID)?;
        if let Some(k) = p.plain_factor() {
            return Ok(if k == 1.0 {
                Box::new(Identity(audio.clone()))
            } else {
                Box::new(GainKernel::with_factor(audio.clone(), k))
            });
        }
        let (_, warnings) =
            sidechain_sections(&p.sidechain, audio.rate()).map_err(EngineError::Invalid)?;
        for w in warnings {
            cx.warn(w);
        }
        if p.mid_side && audio.channels() != 2 {
            cx.warn(
                Issue::warning(
                    IssueCode::MidSideIgnored,
                    format!(
                        "M/S は 2 チャンネルの音声だけに使えるので、{} チャンネルの音声では使いませんでした",
                        audio.channels()
                    ),
                )
                .param("midSide"),
            );
        }
        let state = CompressStateParams::of(p);
        let table = cx.analysis::<CompressState>(0, input, &state)?;
        if table.non_finite() {
            cx.warn(Issue::warning(
                IssueCode::NonFiniteSamples,
                "NaN・∞ のサンプルを 0 として検出し、その位置は元の値のまま出しました",
            ));
        }
        let m = machine(
            &state,
            audio.rate(),
            audio.channels(),
            crate::math::db_to_gain(p.gain_db),
            p.mix / 100.0,
        )?;
        Ok(Box::new(StatefulKernel::new(
            Arc::new(m),
            STATE_GRID,
            table,
            audio.clone(),
        )?))
    }
}

impl Op for Compress {
    const ID: &'static str = "audio.compress";
    const VERSION: u16 = 1;
    type Params = CompressParams;
    const NEEDS: &'static [(&'static str, u16)] = &[("audio.compress_state", 1)];

    fn needs(p: &CompressParams, inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        if p.plain_factor().is_some() || Self::rate_channels(inputs).is_none() {
            return Ok(Vec::new());
        }
        Ok(vec![Need::of::<CompressState>(
            0,
            &CompressStateParams::of(p),
        )?])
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

    fn infer(p: &CompressParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Some((rate, channels, frames)) = audio_shape(&inputs[0]) else {
            return Err(Issues::none());
        };
        let (sections, _) = sidechain_sections(&p.sidechain, rate)?;
        let per = if p.plain_factor().is_some() {
            1
        } else {
            32 + 2 * sections.len() as u64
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
        p: &CompressParams,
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
        p: &CompressParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>> {
        Some(Self::kernel(p, inputs[0], cx))
    }

    /// 系列はチャンネルごとの圧縮量（組の幅 × 組の数 ＝ チャンネルの数）。何も変えない引数は系列なし。
    fn series_layout(p: &Self::Params, inputs: &[Shape]) -> Vec<crate::op::SeriesSlot> {
        match Self::rate_channels(inputs) {
            Some((_, channels)) if p.plain_factor().is_none() => {
                crate::op::channel_slots(channels, p.mid_side)
            }
            _ => Vec::new(),
        }
    }

    fn work_bytes(p: &Self::Params, inputs: &[Shape], out: &Shape) -> Work {
        let Some((rate, channels)) = Self::rate_channels(inputs) else {
            return crate::audio::render_all_work(out);
        };
        if p.plain_factor().is_some() {
            return crate::audio::render_all_work(out);
        }
        let Ok(m) = machine(&CompressStateParams::of(p), rate, channels, 1.0, 1.0) else {
            return crate::audio::render_all_work(out);
        };
        let w = m.width().max(1);
        stateful_work(
            out,
            w as u64,
            (channels / w) as u64,
            m.state_len() as u64,
            m.history(),
        )
    }

    fn reach(p: &CompressParams, inputs: &[Shape]) -> Reach {
        if inputs.first().and_then(audio_shape).is_none() {
            return Reach::Global;
        }
        if p.plain_factor().is_some() {
            return Reach::SameTime;
        }
        match Self::stateful_reach(p, inputs) {
            Some((after, frames)) => Reach::Prefix { after, frames },
            None => Reach::Global,
        }
    }

    fn audio_reach(p: &CompressParams, inputs: &[Shape]) -> Reach {
        if inputs.first().and_then(audio_shape).is_none() {
            return Reach::Global;
        }
        if p.plain_factor().is_some() {
            return Reach::SameTime;
        }
        match Self::stateful_reach(p, inputs) {
            Some((after, frames)) => Reach::Aligned {
                grid: STATE_GRID,
                before: 0,
                lead: 0,
                after,
                frames,
            },
            None => Reach::Global,
        }
    }

    fn audio_length_change(
        old: &CompressParams,
        new: &CompressParams,
        _old_in: &[Shape],
        _new_in: &[Shape],
    ) -> Option<Area> {
        (old == new).then_some(Area::Empty)
    }

    fn examples() -> Vec<Example<CompressParams>> {
        examples()
    }
}

/// 例（ゴールデン・適合テスト・状態の表の解析の例）。
#[allow(clippy::too_many_lines)]
pub fn examples() -> Vec<Example<CompressParams>> {
    let base = CompressParams {
        threshold_db: -12.0,
        attack_ms: 1.0,
        release_ms: 50.0,
        ..CompressParams::default()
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
    let c = AUDIO_CHUNK as u64;
    vec![
        // クリーン・ピーク・リンク 100%（既定）
        ex("clean-peak", base.clone(), noise(48_000, 2, 20_000, 201)),
        // クリーン・RMS・独立・先読み・hold・mix・出力の利得
        ex(
            "clean-rms-independent-lookahead",
            CompressParams {
                detection: Detection::Rms,
                link: 0.0,
                lookahead_ms: 1.5,
                hold_ms: 2.0,
                mix: 80.0,
                gain_db: 3.0,
                ..base.clone()
            },
            noise(8_000, 2, 40_000, 202),
        ),
        // パンチ（帰還型）・比 ∞・range・ニーなし。先読みは持っていても使わない
        ex(
            "punch-infinite-range",
            CompressParams {
                style: Style::Punch,
                ratio: Ratio::Infinite,
                threshold_db: -6.0,
                knee_db: 0.0,
                range_db: 12.0,
                lookahead_ms: 5.0,
                ..base.clone()
            },
            noise(22_050, 1, 12_000, 203),
        ),
        // オプト（入力に応じた release）・RMS・M/S・サイドチェーン
        ex(
            "opto-mid-side-sidechain",
            CompressParams {
                style: Style::Opto,
                detection: Detection::Rms,
                mid_side: true,
                sidechain: vec![
                    band(BandType::LowCut, 200.0, 0.0, 0.707),
                    band(BandType::Bell, 3_000.0, 6.0, 1.0),
                ],
                release_ms: 400.0,
                lookahead_ms: 0.2,
                ..base.clone()
            },
            noise(44_100, 2, 30_000, 204),
        ),
        // 広いニー・リンク 50%・3 チャンネル・チャンクの境をまたぐ長さ（2C + 1）
        ex(
            "wide-knee-half-link-three-channels",
            CompressParams {
                knee_db: 24.0,
                link: 50.0,
                ratio: Ratio::Finite(2.5),
                ..base.clone()
            },
            noise(8_000, 3, 2 * c + 1, 205),
        ),
        // 先読みが入力より長い（終わりの後ろの 0 で流し切る）
        ex(
            "lookahead-past-the-end",
            CompressParams {
                lookahead_ms: 20.0,
                ..base.clone()
            },
            noise(44_100, 2, 600, 206),
        ),
        // 衝撃のあとの無音：release の末尾が境（1e-4 dB）で 0 に落ちる
        ex(
            "release-tail-snaps",
            CompressParams {
                release_ms: 10.0,
                lookahead_ms: 0.1,
                ..base.clone()
            },
            InputGen::Bursts {
                rate: 48_000,
                channels: 2,
                frames: 20_000,
                period: 6_000,
                seed: 207,
            },
        ),
        // NaN・∞ を含む：0 として検出し、その位置は元の値のまま（警告）
        ex(
            "non-finite-samples",
            CompressParams {
                lookahead_ms: 0.5,
                ..base.clone()
            },
            InputGen::NonFinite {
                base: Box::new(noise(8_000, 2, 9_000, 208)),
                at: vec![
                    (0, 10, NonFiniteSample::Nan),
                    (1, 4_000, NonFiniteSample::Inf),
                    (0, 8_999, NonFiniteSample::NegInf),
                ],
            },
        ),
        // モノラルの M/S（無視して警告）とサイドチェーンのナイキストの扱い（ハイカットは外し、ベルは止めて警告）
        ex(
            "mono-ignores-mid-side",
            CompressParams {
                mid_side: true,
                sidechain: vec![
                    band(BandType::HighCut, 12_000.0, 0.0, 0.707),
                    band(BandType::Bell, 11_000.0, 4.0, 1.0),
                ],
                ..base.clone()
            },
            noise(22_050, 1, 6_000, 211),
        ),
        // 比 1 で出力の利得だけ（利得のカーネル。表を申告しない）
        ex(
            "gain-only",
            CompressParams {
                ratio: Ratio::Finite(1.0),
                gain_db: -3.0,
                mix: 50.0,
                ..base.clone()
            },
            noise(8_000, 2, 5_000, 209),
        ),
        // 何も変えない（mix 0。Identity。表を申告しない）
        ex(
            "identity",
            CompressParams { mix: 0.0, ..base },
            noise(8_000, 2, 5_000, 210),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Limits;
    use crate::analysis::{Analysis, AnalyzeCx};
    use crate::monitor::NoMonitor;
    use crate::testing::dynamics::{DynParams, reference};
    use crate::value::Audio;

    fn planes(a: &Audio) -> Vec<Vec<f32>> {
        (0..a.channels())
            .map(|c| {
                let mut p = vec![0f32; a.frames()];
                a.read(c, 0, &mut p).unwrap();
                p
            })
            .collect()
    }

    fn bits(p: &[Vec<f32>]) -> Vec<Vec<u32>> {
        p.iter()
            .map(|c| c.iter().map(|x| x.to_bits()).collect())
            .collect()
    }

    /// 試験の操作 `test.dyn` の引数にコピーする（素朴な参照で照合するため）。hold が参照の切り捨てと同じフレームになることを確認する。
    fn to_dyn(p: &CompressParams, rate: u32, channels: usize) -> DynParams {
        assert_eq!(
            crate::audio::dynamics::frames_of(p.hold_ms / 1_000.0, rate),
            frames_of_ms(p.hold_ms, rate),
            "hold のフレームが参照と違う"
        );
        DynParams::of_compress(p, rate, channels)
    }

    fn kernel(p: &CompressParams, a: &Arc<Audio>) -> StatefulKernel {
        let limits = Limits::default();
        let cx = AnalyzeCx {
            mon: &NoMonitor,
            limits: &limits,
        };
        let state = CompressStateParams::of(p);
        let t = CompressState::run(&state, &Value::Audio(a.clone()), &cx).unwrap();
        let m = machine(
            &state,
            a.rate(),
            a.channels(),
            crate::math::db_to_gain(p.gain_db),
            p.mix / 100.0,
        )
        .unwrap();
        StatefulKernel::new(Arc::new(m), STATE_GRID, Arc::new(t), a.clone()).unwrap()
    }

    /// すべての例で、エンジンで描いた値が素朴な参照（`test.dyn` の参照に引数をコピーしたもの。状態の表を使わない）とビット一致し、
    /// 警告が推論の扱いのとおり。表を使う例は、カーネルの系列も参照と一致し、7 フレームずつ逆順に描いても同じ。
    #[test]
    fn examples_match_the_reference() {
        let engine = crate::Engine::new().unwrap();
        for ex in examples() {
            let input = ex.inputs[0].generate().unwrap();
            let Value::Audio(a) = &input else { panic!() };
            let x = planes(a);
            let graph = crate::testing::single_node_graph(
                Compress::ID,
                1,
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
            let codes: Vec<IssueCode> = r.warnings.iter().map(|w| w.code).collect();
            let want_codes: &[IssueCode] = match ex.name {
                "non-finite-samples" => &[IssueCode::NonFiniteSamples],
                "mono-ignores-mid-side" => &[
                    IssueCode::BandDropped,
                    IssueCode::FrequencyClamped,
                    IssueCode::MidSideIgnored,
                ],
                _ => &[],
            };
            assert_eq!(codes, want_codes, "{}", ex.name);
            if let Some(k) = ex.params.plain_factor() {
                let want: Vec<Vec<f32>> = x
                    .iter()
                    .map(|c| c.iter().map(|v| (f64::from(*v) * k) as f32).collect())
                    .collect();
                assert_eq!(bits(&planes(got)), bits(&want), "{}", ex.name);
                continue;
            }
            let (want, want_series) =
                reference(&to_dyn(&ex.params, a.rate(), a.channels()), a).unwrap();
            assert_eq!(bits(&planes(got)), bits(&want), "{} 出力", ex.name);
            assert!(
                want_series.iter().flatten().any(|y| *y < -0.5),
                "{} 圧縮が掛かっていない",
                ex.name
            );
            let k = kernel(&ex.params, a);
            let n = a.frames() as u64;
            let series = crate::audio::render_series_span(&k, 0, n, &NoMonitor).unwrap();
            assert_eq!(bits(&series), bits(&want_series), "{} 系列", ex.name);
            // 7 フレームずつ逆順（キャッシュの使えない経路）に音を描いても同じ。区間ごとに格子の先頭から流し直すので、先頭の 210
            // フレームと、チャンクの境・終わりの前後 21 フレームずつ
            let c = AUDIO_CHUNK as u64;
            let mut ranges = vec![(0, n.min(210))];
            ranges.extend(
                (1..=n / c)
                    .map(|k| k * c)
                    .chain([n])
                    .map(|b| (b.saturating_sub(21), (b + 21).min(n))),
            );
            ranges.reverse();
            let w = k.lane_width();
            let mut back = vec![vec![f32::NAN; a.frames()]; a.channels()];
            for lane in 0..a.channels() / w {
                for &(from, to) in &ranges {
                    let mut starts: Vec<u64> = (from..to).step_by(7).collect();
                    starts.reverse();
                    for st in starts {
                        let e = (st + 7).min(to) as usize;
                        let mut refs: Vec<&mut [f32]> = back[lane * w..(lane + 1) * w]
                            .iter_mut()
                            .map(|b| &mut b[st as usize..e])
                            .collect();
                        k.render_lane(lane, st, &mut refs).unwrap();
                    }
                }
            }
            for &(from, to) in &ranges {
                let (f, t) = (from as usize, to as usize);
                for (ch, (got, want)) in back.iter().zip(&want).enumerate() {
                    assert_eq!(
                        bits(&[got[f..t].to_vec()]),
                        bits(&[want[f..t].to_vec()]),
                        "{} チャンネル {ch} の [{from}, {to}) 7 ずつ逆順",
                        ex.name
                    );
                }
            }
        }
    }

    /// 引数の読み書き：書いていない引数は既定（記述の既定と同じ）、比 ∞ は "inf"、未知の文字列・キーは拒否する。
    #[test]
    fn params_read_and_write() {
        let d: CompressParams =
            serde_json::from_value(CompressParams::schema().defaults()).unwrap();
        assert_eq!(d, CompressParams::default());
        let e: CompressParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(e, CompressParams::default());
        let inf: CompressParams = serde_json::from_value(json!({ "ratio": "inf" })).unwrap();
        assert_eq!(inf.ratio, Ratio::Infinite);
        assert_eq!(serde_json::to_value(&inf).unwrap()["ratio"], json!("inf"));
        let two: CompressParams = serde_json::from_value(json!({ "ratio": 2 })).unwrap();
        assert_eq!(two.ratio, Ratio::Finite(2.0));
        assert_eq!(serde_json::to_value(&two).unwrap()["ratio"], json!(2.0));
        for bad in [
            json!({ "ratio": "Inf" }),
            json!({ "ratio": null }),
            json!({ "ratio": true }),
            json!({ "style": "vintage" }),
            json!({ "makeupDb": 3.0 }),
        ] {
            assert!(
                serde_json::from_value::<CompressParams>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    /// 状態の表を使わない引数：mix 0 は入力のまま、比 1・range 0 は mix·G + (1 − mix)。比 ∞ と比 1 より大きい値は使う。
    #[test]
    fn plain_factors() {
        let p = |ratio, range_db, mix, gain_db| CompressParams {
            ratio,
            range_db,
            mix,
            gain_db,
            ..CompressParams::default()
        };
        assert_eq!(
            p(Ratio::Finite(4.0), 60.0, 0.0, 6.0).plain_factor(),
            Some(1.0)
        );
        assert_eq!(
            p(Ratio::Finite(1.0), 60.0, 100.0, 0.0).plain_factor(),
            Some(1.0)
        );
        assert_eq!(
            p(Ratio::Finite(4.0), 0.0, 100.0, 0.0).plain_factor(),
            Some(1.0)
        );
        let g = crate::math::db_to_gain(-6.0);
        assert_eq!(
            p(Ratio::Finite(1.0), 60.0, 50.0, -6.0).plain_factor(),
            Some(0.5 * g + 0.5)
        );
        assert_eq!(
            p(Ratio::Finite(1.01), 60.0, 100.0, 0.0).plain_factor(),
            None
        );
        assert_eq!(p(Ratio::Infinite, 60.0, 100.0, 0.0).plain_factor(), None);
    }

    /// パンチは先読みを使わない：先読みの値によらず同じ表・同じ届く範囲（after 0）。クリーン・オプトは先読みが効く。
    #[test]
    fn punch_ignores_the_lookahead() {
        let shape = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: Dim::Exact(100_000),
        };
        let p = |style, look| CompressParams {
            style,
            lookahead_ms: look,
            ..CompressParams::default()
        };
        for look in [0.0, 5.0, 20.0] {
            assert_eq!(
                Compress::reach(&p(Style::Punch, look), &[shape]),
                Reach::Prefix {
                    after: 0,
                    frames: 100_000
                }
            );
            assert_eq!(
                CompressStateParams::of(&p(Style::Punch, look)),
                CompressStateParams::of(&p(Style::Punch, 0.0))
            );
        }
        for style in [Style::Clean, Style::Opto] {
            assert_eq!(
                Compress::audio_reach(&p(style, 5.0), &[shape]),
                Reach::Aligned {
                    grid: STATE_GRID,
                    before: 0,
                    lead: 0,
                    after: 240,
                    frames: 100_000
                }
            );
        }
    }

    /// 静的な曲線（Giannoulis ら 2012 の滑らかなニー・range。部品を使わずに書く）：水準 x（dB）の圧縮量。
    fn static_reduction(x: f64, t: f64, ratio: Ratio, knee: f64, range: f64) -> f64 {
        let slope = match ratio {
            Ratio::Finite(r) => 1.0 - 1.0 / r,
            Ratio::Infinite => 1.0,
        };
        let d = x - t;
        let gr = if 2.0 * d < -knee {
            0.0
        } else if knee > 0.0 && 2.0 * d <= knee {
            slope * (d + knee / 2.0) * (d + knee / 2.0) / (2.0 * knee)
        } else {
            slope * d
        };
        crate::math::min(gr, range)
    }

    /// 帰還型の定常：y = 曲線(x − y) を解く（左辺 − 右辺は y について増えるので、[0, range] の 2 分探索）。
    fn feedback_reduction(x: f64, t: f64, ratio: Ratio, knee: f64, range: f64) -> f64 {
        let (mut lo, mut hi) = (0.0f64, range);
        for _ in 0..200 {
            let mid = 0.5 * (lo + hi);
            if mid - static_reduction(x - mid, t, ratio, knee, range) < 0.0 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    }

    /// E55 静的な曲線：定常の 1 kHz の正弦（48 kHz。ピーク A dBFS。50 ms で立ち上げて 150 ms 保つ）で、落ち着いた位置の圧縮量が曲線と ±0.1 dB。ピークの検出は
    /// ピークのレベル A、実効値の検出は実効値のレベル A − 3.01 dB と照合する。attack 0.005 ms・release 2,500 ms（ピークの間の
    /// release の戻りを 0.01 dB 以下にする）で、しきい値・比（∞ を含む）・ニー・range・水準を振る。クリーンとオプト（入力に
    /// 応じた release でもピークの間の戻りは 0.05 dB 以下）は引数の曲線と、パンチは帰還の式（y = 曲線(x − y)。ADR-244）と照合する。
    #[test]
    fn e55_static_curve_within_a_tenth_of_a_db() {
        const RAMP: usize = 2_400;
        let rate = 48_000u32;
        let n = 9_600usize;
        let mut worst = 0f64;
        let mut cases = 0;
        for level in [-50.0, -32.0, -26.0, -21.0, -17.0, -12.0, -6.0, -1.0] {
            // 50 ms かけて −80 dB から dB で直線に立ち上げる（帰還型は速い attack で前向きの圧縮量まで行き過ぎ、遅い release
            // で戻るので、急に始めると落ち着かない）
            let x: Vec<f32> = (0..n)
                .map(|i| {
                    let t = i as f64 / f64::from(rate);
                    let db = if i < RAMP {
                        -80.0 + (level + 80.0) * i as f64 / RAMP as f64
                    } else {
                        level
                    };
                    let amp = crate::math::db_to_gain(db);
                    (amp * crate::math::sin(2.0 * std::f64::consts::PI * 1_000.0 * t)) as f32
                })
                .collect();
            let a = Arc::new(
                Audio::new(rate, vec![Arc::new(x)], crate::value::AudioMeta::default()).unwrap(),
            );
            for style in [Style::Clean, Style::Opto, Style::Punch] {
                for detection in [Detection::Peak, Detection::Rms] {
                    for threshold_db in [-40.0, -20.0, -6.0] {
                        for ratio in [
                            Ratio::Finite(1.5),
                            Ratio::Finite(4.0),
                            Ratio::Finite(20.0),
                            Ratio::Infinite,
                        ] {
                            for knee_db in [0.0, 12.0] {
                                for range_db in [60.0, 9.0] {
                                    let p = CompressParams {
                                        style,
                                        detection,
                                        threshold_db,
                                        ratio,
                                        knee_db,
                                        range_db,
                                        attack_ms: 0.005,
                                        release_ms: 2_500.0,
                                        ..CompressParams::default()
                                    };
                                    let reference = match detection {
                                        Detection::Peak => level,
                                        Detection::Rms => level - 10.0 * crate::math::log10(2.0),
                                    };
                                    let curve = if style == Style::Punch {
                                        feedback_reduction
                                    } else {
                                        static_reduction
                                    };
                                    let want =
                                        curve(reference, threshold_db, ratio, knee_db, range_db);
                                    let k = kernel(&p, &a);
                                    let series = crate::audio::render_series_span(
                                        &k,
                                        (n - 480) as u64,
                                        n as u64,
                                        &NoMonitor,
                                    )
                                    .unwrap();
                                    let got = -series[0].iter().map(|v| f64::from(*v)).sum::<f64>()
                                        / series[0].len() as f64;
                                    let err = (got - want).abs();
                                    assert!(
                                        err <= 0.1,
                                        "{style:?} {detection:?} 水準 {level} しきい値 {threshold_db} 比 {ratio:?} ニー {knee_db} range {range_db}：{got} dB（曲線 {want} dB）"
                                    );
                                    worst = crate::math::max(worst, err);
                                    cases += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 8 * 3 * 2 * 3 * 4 * 2 * 2);
        // 検出のピークと谷の間の戻りで 0 にはならない（2026-12-06 の実測で最大 0.034 dB）
        assert!(worst > 0.0 && worst < 0.05, "{worst}");
        // パンチの比 ∞ は 2:1 の曲線（しきい値より 20 dB 上で 10 dB）
        assert!((feedback_reduction(0.0, -20.0, Ratio::Infinite, 0.0, 60.0) - 10.0).abs() < 1e-9);
    }

    /// M/S の組にはリンクを適用しない（ADR-244）：ステレオの M/S はリンクの値によらず同じ値・同じ系列。M/S を無視する 3 チャンネル
    /// ではリンクが効く。
    #[test]
    fn mid_side_ignores_the_link() {
        let draw = |channels: u16, link: f64| {
            let input = InputGen::AudioNoise {
                rate: 48_000,
                channels,
                frames: 6_000,
                seed: 211,
            }
            .generate()
            .unwrap();
            let Value::Audio(a) = &input else { panic!() };
            let p = CompressParams {
                mid_side: true,
                link,
                threshold_db: -20.0,
                ..CompressParams::default()
            };
            let k = kernel(&p, a);
            let n = a.frames() as u64;
            let Value::Audio(out) =
                render_all(&k, crate::value::AudioMeta::default(), &NoMonitor).unwrap()
            else {
                panic!()
            };
            let series = crate::audio::render_series_span(&k, 0, n, &NoMonitor).unwrap();
            (bits(&planes(&out)), bits(&series))
        };
        let (out0, series0) = draw(2, 0.0);
        let (out1, series1) = draw(2, 100.0);
        assert_eq!(out0, out1);
        assert_eq!(series0, series1);
        // M と S は別々に圧縮される（系列が違う）
        assert_ne!(series0[0], series0[1]);
        assert_ne!(draw(3, 0.0).0, draw(3, 100.0).0);
    }

    /// 先読み・hold のフレームは ⌊ms·rate/1,000⌋（整数になる長さは丸めで減らない）。
    #[test]
    fn milliseconds_to_frames() {
        assert_eq!(frames_of_ms(1.5, 48_000), 72);
        assert_eq!(frames_of_ms(20.0, 44_100), 882);
        assert_eq!(frames_of_ms(1.5, 44_100), 66);
        assert_eq!(frames_of_ms(0.0, 48_000), 0);
        assert_eq!(frames_of_ms(-1.0, 48_000), 0);
        // 小数の ms も、ms·rate を先に求めるので 48 kHz の 1 ms = 48 フレームの比どおり
        for ms in [0.1f64, 0.3, 0.7, 1.1, 2.3, 3.3, 7.7, 19.99] {
            let want = (ms * 1_000.0).round() as u64 * 48 / 1_000;
            assert_eq!(frames_of_ms(ms, 48_000), want, "{ms}");
        }
    }
}
