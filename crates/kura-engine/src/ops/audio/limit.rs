//! `audio.limit` v1：トゥルーピークを見るリミッター（M18 段 3。docs/editing.md §18.8、ADR-245）。
//!
//! - 引数：上限（dBTP）・入力の利得（dB）・先読み（ms。attack の傾きを兼ねる）・release（ms）・リンク（%）。mix・M/S・
//!   サイドチェーン・attack・hold・スタイルは持たない（並列にすると上限を保証できない。規約は L・R のチャンネルごと）。
//! - 式（凍結）：部品 `audio::limiter`。主の段（[`LimitMachine`]：トゥルーピークの検出 → 先読みの区間の最大を保つ → 先読みの
//!   長さのボックスで平均 → release）と、出力を同じ関数で計測して修正する段（[`LimitKernel`]：ブロック [`FIX_BLOCK`]・回数の上限
//!   [`crate::audio::limiter::FIX_PASSES`]・重なり [`FIX_OVERLAP`]、上限 × (1 − 2^−20)）。先読みは ⌊ms·rate/1,000⌋ フレーム（[`frames_of_ms`]。
//!   0 は 1 とみなす）、しきい値は上限 − 入力の利得、リンク λ = link/100。出力は遅れない。
//! - 規約：修正が収まったブロックでは、出力の f32 をラウドネスと同じ関数（終わりの後ろの流し切りを含む）で計測したトゥルー
//!   ピークが上限以下。届かずまとめて下げたブロックは、内の窓は上限以下、境をまたぐ窓は理論上の規約がない（E56 で数える）。
//!   ディザ・非可逆の書き出し・下流の操作は規約の外。
//! - 状態は内部用の解析 `audio.limit_state` v1 の表（引数は状態に効くものだけ：しきい値・先読み・release・リンク）。カーネルは
//!   表から主の段を描いて修正する（`LimitKernel`）。有限でない入力は 0 として検出・計測、その位置は元の値（警告
//!   `NonFiniteSamples`）。何も変えない引数はない。
//! - 表示だけの系列は主の段の圧縮量 −y（dB）を検出の信号ごと（独立は各チャンネル、リンクは組の幅の本数）。修正する段の圧縮量は
//!   入れない。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::analysis::Need;
use crate::analysis::audio::limit_state::{LimitState, LimitStateParams};
use crate::audio::AudioKernel;
use crate::audio::dynamics::frames_of_ms;
use crate::audio::limiter::{
    FIX_BLOCK, FIX_OVERLAP, Fix, LimitDesign, LimitKernel, LimitMachine, fix_work,
};
use crate::audio::render_all;
use crate::audio::state::{STATE_GRID, Stateful, stateful_work};
use crate::error::{EngineError, Issue, IssueCode, Issues};
use crate::mapping::{SpaceMap, TimeMap};
use crate::op::{
    Applied, ApplyCx, Example, InferCx, Inferred, Lift, MetaAccess, Numeric, Op, OpParams,
    ParamKind, ParamSchema, ParamSpec, PortSpec, Signature, Unit, Work, expect_inputs, spec,
};
use crate::ops::util::{audio_of, audio_shape};
use crate::render::region::{Area, Reach};
use crate::shape::{Dim, Shape, ValueKind};
use crate::testgen::{InputGen, NonFiniteSample};
use crate::value::{AUDIO_CHUNK, Value};

/// 引数（書いていない引数は既定の値）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct LimitParams {
    /// 上限（dBTP）。
    pub ceiling_db: f64,
    /// 入力の利得（dB）。
    pub input_gain_db: f64,
    /// 先読み（ms）。
    pub lookahead_ms: f64,
    pub release_ms: f64,
    /// リンク（%）。
    pub link: f64,
}

impl Default for LimitParams {
    fn default() -> Self {
        Self {
            ceiling_db: -1.0,
            input_gain_db: 0.0,
            lookahead_ms: 5.0,
            release_ms: 100.0,
            link: 100.0,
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

impl OpParams for LimitParams {
    fn schema() -> ParamSchema {
        ParamSchema {
            params: vec![
                spec("ceilingDb", float(-30.0, 0.0, 0.1), Unit::DbTp, json!(-1.0)),
                spec("inputGainDb", float(0.0, 24.0, 0.1), Unit::Db, json!(0.0)),
                spec("lookaheadMs", float(0.0, 20.0, 0.01), Unit::Ms, json!(5.0)),
                spec(
                    "releaseMs",
                    float(1.0, 1_000.0, 1.0),
                    Unit::Ms,
                    json!(100.0),
                ),
                advanced(spec(
                    "link",
                    float(0.0, 100.0, 1.0),
                    Unit::Percent,
                    json!(100.0),
                )),
            ],
        }
    }
}

/// 状態に効く引数から主の段の設定を作る。
pub fn design(p: &LimitStateParams, rate: u32) -> LimitDesign {
    LimitDesign {
        threshold_db: p.threshold_db,
        lookahead: frames_of_ms(p.lookahead_ms, rate),
        release_seconds: p.release_ms / 1_000.0,
        link: p.link / 100.0,
    }
}

/// 主の段の処理を作る（`gain_in`（倍率）は出力だけに効く。表を作るときは何でもよい）。
pub fn machine(
    p: &LimitStateParams,
    rate: u32,
    channels: usize,
    gain_in: f64,
) -> Result<LimitMachine, EngineError> {
    LimitMachine::new(&design(p, rate), channels, rate, gain_in)
}

/// リミッター。
pub struct Limit;

impl Limit {
    /// 入力の形のレート・チャンネル（音声でなければ None）。
    fn rate_channels(inputs: &[Shape]) -> Option<(u32, usize)> {
        inputs
            .first()
            .and_then(audio_shape)
            .map(|(rate, ch, _)| (rate, usize::from(ch)))
    }

    /// 長さの決まった音声の形の、主の段の先読み（after）・ボックスの長さと長さ。
    fn stateful_reach(p: &LimitParams, inputs: &[Shape]) -> Option<(u64, u64, u64)> {
        match inputs.first().and_then(audio_shape) {
            Some((rate, ch, Dim::Exact(n))) => {
                let m = machine(&LimitStateParams::of(p), rate, usize::from(ch), 1.0).ok()?;
                Some((m.after(), m.box_len(), n))
            }
            _ => None,
        }
    }

    fn kernel(
        p: &LimitParams,
        input: &Value,
        cx: &mut ApplyCx<'_>,
    ) -> Result<Box<dyn AudioKernel>, EngineError> {
        let audio = audio_of(input, Self::ID)?;
        let state = LimitStateParams::of(p);
        let table = cx.analysis::<LimitState>(0, input, &state)?;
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
            crate::math::db_to_gain(p.input_gain_db),
        )?;
        Ok(Box::new(LimitKernel::new(
            Arc::new(m),
            STATE_GRID,
            table,
            audio.clone(),
            p.ceiling_db,
            Fix::FROZEN,
        )?))
    }
}

impl Op for Limit {
    const ID: &'static str = "audio.limit";
    const VERSION: u16 = 1;
    type Params = LimitParams;
    const NEEDS: &'static [(&'static str, u16)] = &[("audio.limit_state", 1)];

    fn needs(p: &LimitParams, inputs: &[Shape]) -> Result<Vec<Need>, Issues> {
        if Self::rate_channels(inputs).is_none() {
            return Ok(Vec::new());
        }
        Ok(vec![Need::of::<LimitState>(0, &LimitStateParams::of(p))?])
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

    fn infer(p: &LimitParams, inputs: &[Shape], _cx: &InferCx<'_>) -> Result<Inferred, Issues> {
        expect_inputs(inputs, &Self::signature())?;
        let Some((rate, channels, frames)) = audio_shape(&inputs[0]) else {
            return Err(Issues::none());
        };
        if machine(&LimitStateParams::of(p), rate, usize::from(channels), 1.0).is_err() {
            return Err(Issues::one(
                Issue::error(IssueCode::OutOfRange, "先読みが長すぎます").param("lookaheadMs"),
            ));
        }
        Ok(Inferred {
            shape: inputs[0],
            space: SpaceMap::Identity,
            time: TimeMap::Identity,
            cost: frames
                .max()
                .saturating_mul(u64::from(channels))
                .saturating_mul(COST_PER_SAMPLE),
        })
    }

    fn apply(
        p: &LimitParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Result<Applied, EngineError> {
        cx.check()?;
        let audio = audio_of(inputs[0], Self::ID)?;
        let k = Self::kernel(p, inputs[0], cx)?;
        Ok(Applied::value(render_all(
            k.as_ref(),
            audio.meta.clone(),
            cx.mon,
        )?))
    }

    fn audio_kernel(
        p: &LimitParams,
        inputs: &[&Value],
        cx: &mut ApplyCx<'_>,
    ) -> Option<Result<Box<dyn AudioKernel>, EngineError>> {
        Some(Self::kernel(p, inputs[0], cx))
    }

    /// 系列はチャンネルごとの主の段の圧縮量（チャンネルの数）。
    fn series_layout(_p: &Self::Params, inputs: &[Shape]) -> Vec<crate::op::SeriesSlot> {
        Self::rate_channels(inputs).map_or_else(Vec::new, |(_, channels)| {
            crate::op::channel_slots(channels, false)
        })
    }

    fn work_bytes(p: &Self::Params, inputs: &[Shape], out: &Shape) -> Work {
        let Some((rate, channels)) = Self::rate_channels(inputs) else {
            return crate::audio::render_all_work(out);
        };
        let Ok(m) = machine(&LimitStateParams::of(p), rate, channels, 1.0) else {
            return crate::audio::render_all_work(out);
        };
        let w = m.width().max(1);
        let lanes = (channels / w) as u64;
        let base = stateful_work(out, w as u64, lanes, m.state_len() as u64, m.history());
        let chunk = match out {
            Shape::Audio { frames, .. } => frames.max().min(AUDIO_CHUNK as u64),
            _ => 0,
        };
        let fix = fix_work(w as u64, lanes, chunk, m.box_len(), Fix::FROZEN);
        Work {
            shared: base.shared.saturating_add(fix.shared),
            per_task: base.per_task.saturating_add(fix.per_task),
        }
    }

    fn reach(p: &LimitParams, inputs: &[Shape]) -> Reach {
        match Self::stateful_reach(p, inputs) {
            Some((after, _, frames)) => Reach::Prefix {
                after: after + FIX_BLOCK + FIX_OVERLAP,
                frames,
            },
            None => Reach::Global,
        }
    }

    fn audio_reach(p: &LimitParams, inputs: &[Shape]) -> Reach {
        match Self::stateful_reach(p, inputs) {
            Some((after, lb, frames)) => Reach::Aligned {
                grid: STATE_GRID,
                before: FIX_BLOCK + FIX_OVERLAP,
                lead: lb + 10,
                after: after + FIX_BLOCK + FIX_OVERLAP,
                frames,
            },
            None => Reach::Global,
        }
    }

    fn audio_length_change(
        old: &LimitParams,
        new: &LimitParams,
        _old_in: &[Shape],
        _new_in: &[Shape],
    ) -> Option<Area> {
        (old == new).then_some(Area::Empty)
    }

    fn examples() -> Vec<Example<LimitParams>> {
        examples()
    }
}

/// 推論の計算コスト（サンプルあたり）。段 3 の実測で、全体の流し（表から描いて修正する）がコンプ（32）の約 2 倍だった。
pub const COST_PER_SAMPLE: u64 = 64;

/// 例（ゴールデン・適合テスト・状態の表の解析の例）。
pub fn examples() -> Vec<Example<LimitParams>> {
    let base = LimitParams {
        input_gain_db: 6.0,
        ..LimitParams::default()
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
        // 既定（上限 −1 dBTP・先読み 5 ms・リンク 100%）に 6 dB 押し込む
        ex(
            "default-linked",
            base.clone(),
            noise(48_000, 2, 20_000, 301),
        ),
        // 独立・先読み 0（ボックス 1）・release 1 ms（修正する段がよく働く）
        ex(
            "independent-no-lookahead",
            LimitParams {
                lookahead_ms: 0.0,
                release_ms: 1.0,
                link: 0.0,
                input_gain_db: 12.0,
                ceiling_db: 0.0,
            },
            noise(44_100, 2, 12_000, 302),
        ),
        // 3 チャンネル・リンク 50%・22.05 kHz
        ex(
            "three-channels-half-link",
            LimitParams {
                link: 50.0,
                ..base.clone()
            },
            noise(22_050, 3, 9_000, 303),
        ),
        // 深い上限と最大の入力の利得
        ex(
            "deep-ceiling",
            LimitParams {
                ceiling_db: -30.0,
                input_gain_db: 24.0,
                release_ms: 1_000.0,
                ..base.clone()
            },
            noise(8_000, 1, 7_000, 304),
        ),
        // 先読み 20 ms・96 kHz（ボックスがブロックより長い）
        ex(
            "long-lookahead",
            LimitParams {
                lookahead_ms: 20.0,
                ..base.clone()
            },
            noise(96_000, 1, 10_000, 305),
        ),
        // 格子とチャンクをまたぐ（G = C）
        ex(
            "across-the-grid",
            LimitParams {
                lookahead_ms: 1.5,
                release_ms: 30.0,
                ..base.clone()
            },
            noise(8_000, 2, c + 5_000, 306),
        ),
        // 衝撃の繰り返し（無音から立ち上がる）
        ex(
            "bursts",
            LimitParams {
                ceiling_db: -3.0,
                input_gain_db: 9.0,
                lookahead_ms: 2.0,
                ..base.clone()
            },
            InputGen::Bursts {
                rate: 48_000,
                channels: 2,
                frames: 20_000,
                period: 6_000,
                seed: 307,
            },
        ),
        // 上限に届かない入力（主の段は何もしない）
        ex(
            "below-the-ceiling",
            LimitParams {
                ceiling_db: 0.0,
                input_gain_db: 0.0,
                ..base.clone()
            },
            InputGen::SineLevels {
                rate: 48_000,
                freq: 1_000,
                segments: vec![(6_000, -12)],
            },
        ),
        // 補間の窓より短い入力（流し切りの窓だけ）
        ex("tiny", base.clone(), noise(48_000, 1, 5, 308)),
        // NaN・∞ を含む：0 として検出し、その位置は元の値のまま（警告）
        ex(
            "non-finite-samples",
            LimitParams {
                lookahead_ms: 0.5,
                ..base
            },
            InputGen::NonFinite {
                base: Box::new(noise(8_000, 2, 9_000, 309)),
                at: vec![
                    (0, 10, NonFiniteSample::Nan),
                    (1, 4_000, NonFiniteSample::Inf),
                    (0, 8_999, NonFiniteSample::NegInf),
                ],
            },
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 引数の読み書き：書いていない引数は既定（記述の既定と同じ）、未知のキーは拒否する。表の引数のしきい値は上限 − 入力の
    /// 利得で、上限と入力の利得を同じだけ動かしても表は同じ。
    #[test]
    fn params_read_and_write() {
        let d: LimitParams = serde_json::from_value(LimitParams::schema().defaults()).unwrap();
        assert_eq!(d, LimitParams::default());
        let e: LimitParams = serde_json::from_value(json!({})).unwrap();
        assert_eq!(e, LimitParams::default());
        assert!(serde_json::from_value::<LimitParams>(json!({ "mix": 50.0 })).is_err());
        let a = LimitStateParams::of(&LimitParams {
            ceiling_db: -1.0,
            input_gain_db: 6.0,
            ..LimitParams::default()
        });
        let b = LimitStateParams::of(&LimitParams {
            ceiling_db: -3.0,
            input_gain_db: 4.0,
            ..LimitParams::default()
        });
        assert_eq!(a, b);
        assert_eq!(a.threshold_db, -7.0);
    }

    /// 届く範囲：先読み 5 ms・48 kHz（L_b 240）は after = 250、lead = 250、K + V = 1,123。
    #[test]
    fn reaches() {
        let shape = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: Dim::Exact(100_000),
        };
        let p = LimitParams::default();
        assert_eq!(
            Limit::reach(&p, &[shape]),
            Reach::Prefix {
                after: 250 + 1_123,
                frames: 100_000
            }
        );
        assert_eq!(
            Limit::audio_reach(&p, &[shape]),
            Reach::Aligned {
                grid: STATE_GRID,
                before: 1_123,
                lead: 250,
                after: 250 + 1_123,
                frames: 100_000
            }
        );
        let open = Shape::Audio {
            rate: 48_000,
            channels: 2,
            frames: Dim::AtMost(100_000),
        };
        assert_eq!(Limit::audio_reach(&p, &[open]), Reach::Global);
    }
}
