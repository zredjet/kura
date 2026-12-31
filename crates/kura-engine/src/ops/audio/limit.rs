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
    use crate::Limits;
    use crate::analysis::{Analysis, AnalyzeCx};
    use crate::audio::limiter::{FIX_PASSES, FixStats};
    use crate::monitor::NoMonitor;
    use crate::testing::limiter::reference;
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

    fn kernel(p: &LimitParams, a: &Arc<Audio>, fix: Fix) -> LimitKernel {
        let limits = Limits::default();
        let cx = AnalyzeCx {
            mon: &NoMonitor,
            limits: &limits,
        };
        let state = LimitStateParams::of(p);
        let t = LimitState::run(&state, &Value::Audio(a.clone()), &cx).unwrap();
        let m = machine(
            &state,
            a.rate(),
            a.channels(),
            crate::math::db_to_gain(p.input_gain_db),
        )
        .unwrap();
        LimitKernel::new(
            Arc::new(m),
            STATE_GRID,
            Arc::new(t),
            a.clone(),
            p.ceiling_db,
            fix,
        )
        .unwrap()
    }

    /// 区間を 7 フレームずつ逆順に描く（先頭の 210 フレームと、ブロック・チャンクの境・終わりの前後 21 フレームずつ）。
    fn draw_back(k: &LimitKernel, a: &Audio, block: u64) -> (Vec<Vec<f32>>, Vec<(u64, u64)>) {
        let n = a.frames() as u64;
        let c = AUDIO_CHUNK as u64;
        let mut ranges = vec![(0, n.min(210))];
        let mut edges: Vec<u64> = (1..=n / c).map(|k| k * c).collect();
        edges.extend((1..=(n / block).min(6)).map(|j| j * block));
        edges.push(n);
        ranges.extend(
            edges
                .into_iter()
                .map(|b| (b.saturating_sub(21), (b + 21).min(n))),
        );
        ranges.reverse();
        (draw_ranges(k, a, &ranges), ranges)
    }

    /// 区間ごとに 7 フレームずつ逆順に描く（描かない部分は NaN）。
    fn draw_ranges(k: &LimitKernel, a: &Audio, ranges: &[(u64, u64)]) -> Vec<Vec<f32>> {
        let w = k.lane_width();
        let mut back = vec![vec![f32::NAN; a.frames()]; a.channels()];
        for lane in 0..a.channels() / w {
            for &(from, to) in ranges {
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
        back
    }

    fn assert_ranges(got: &[Vec<f32>], want: &[Vec<f32>], ranges: &[(u64, u64)], what: &str) {
        for &(from, to) in ranges {
            let (f, t) = (from as usize, to as usize);
            for (ch, (g, w)) in got.iter().zip(want).enumerate() {
                assert_eq!(
                    bits(&[g[f..t].to_vec()]),
                    bits(&[w[f..t].to_vec()]),
                    "{what} チャンネル {ch} の [{from}, {to}) 7 ずつ逆順"
                );
            }
        }
    }

    /// すべての例で、エンジンで描いた値が素朴な参照（全体を順に流して修正する）とビット一致し、警告が推論の扱いのとおり。
    /// カーネルの系列も参照と一致し、7 フレームずつ逆順に描いても同じ。トゥルーピークは上限以下（まとめて下げたブロックがない
    /// とき）。
    #[test]
    fn examples_match_the_reference() {
        let engine = crate::Engine::new().unwrap();
        for ex in examples() {
            let input = ex.inputs[0].generate().unwrap();
            let Value::Audio(a) = &input else { panic!() };
            let graph = crate::testing::single_node_graph(
                Limit::ID,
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
                _ => &[],
            };
            assert_eq!(codes, want_codes, "{}", ex.name);
            let want = reference(&ex.params, a, FIX_BLOCK, FIX_PASSES).unwrap();
            assert_eq!(bits(&planes(got)), bits(&want.audio), "{} 出力", ex.name);
            if ex.name != "below-the-ceiling" {
                assert!(
                    want.series.iter().flatten().any(|y| *y < -0.5),
                    "{} 圧縮が掛かっていない",
                    ex.name
                );
            }
            assert_eq!(want.lowered, 0, "{} まとめて下げた", ex.name);
            if ex.name != "non-finite-samples" {
                let m = crate::analysis::loudness::analyze(got, &NoMonitor).unwrap();
                assert!(
                    m.loudness.true_peak_db <= ex.params.ceiling_db,
                    "{} トゥルーピーク {} > {}",
                    ex.name,
                    m.loudness.true_peak_db,
                    ex.params.ceiling_db
                );
            }
            let k = kernel(&ex.params, a, Fix::FROZEN);
            let n = a.frames() as u64;
            let series = crate::audio::render_series_span(&k, 0, n, &NoMonitor).unwrap();
            assert_eq!(bits(&series), bits(&want.series), "{} 系列", ex.name);
            let (back, ranges) = draw_back(&k, a, FIX_BLOCK);
            assert_ranges(&back, &want.audio, &ranges, ex.name);
        }
    }

    /// 凍結した値と違うブロック（C を割り切らない・短い）と回数の上限（1・2）でも、カーネルは参照とビット一致し、区間の切り方に
    /// よらない。回数 0 ではまとめて下げる経路を通る（参照も同じブロックを下げる）。
    #[test]
    fn other_blocks_and_passes_match_the_reference() {
        let hard = LimitParams {
            ceiling_db: 0.0,
            input_gain_db: 18.0,
            lookahead_ms: 0.0,
            release_ms: 1.0,
            link: 0.0,
        };
        let input = (InputGen::AudioNoise {
            rate: 44_100,
            channels: 2,
            frames: 6_000,
            seed: 331,
        })
        .generate()
        .unwrap();
        let Value::Audio(a) = &input else { panic!() };
        let mut lowered = 0;
        for (block, passes) in [(777u64, 8usize), (37, 2), (300, 0), (5_000, 1), (1_024, 0)] {
            let fix = Fix { block, passes };
            let want = reference(&hard, a, block, passes).unwrap();
            lowered += want.lowered;
            let k = kernel(&hard, a, fix);
            let n = a.frames() as u64;
            let all = crate::audio::render_all(&k, a.meta.clone(), &NoMonitor).unwrap();
            let Value::Audio(all) = all else { panic!() };
            assert_eq!(
                bits(&planes(&all)),
                bits(&want.audio),
                "{block} {passes} 全体"
            );
            let (back, ranges) = draw_back(&k, a, block);
            assert_ranges(&back, &want.audio, &ranges, &format!("{block} {passes}"));
            assert!(n > block || block == 5_000);
        }
        assert!(lowered > 0, "まとめて下げる経路を通っていない");
    }

    /// 先読み 20 ms・48 kHz（L_b 960。過去 1,940 が格子の先頭より前に届く）で、状態の格子の境 65,536 をまたぐ箇所を描いても参照と
    /// ビット一致する（境のすぐ前・すぐ後・境より前の lead と K ＋ V の端、境をまたぐ 1 度の描画）。
    #[test]
    fn long_lookahead_crosses_the_state_grid() {
        let p = LimitParams {
            ceiling_db: -1.0,
            input_gain_db: 12.0,
            lookahead_ms: 20.0,
            release_ms: 50.0,
            link: 100.0,
        };
        let input = (InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 70_000,
            seed: 333,
        })
        .generate()
        .unwrap();
        let Value::Audio(a) = &input else { panic!() };
        let want = reference(&p, a, FIX_BLOCK, FIX_PASSES).unwrap();
        assert_eq!(want.lowered, 0);
        let k = kernel(&p, a, Fix::FROZEN);
        let g = STATE_GRID;
        let lead = 960 + 10;
        let reach = FIX_BLOCK + FIX_OVERLAP;
        let ranges: Vec<(u64, u64)> = [g - reach - lead, g - reach, g - lead, g, g + reach]
            .into_iter()
            .rev()
            .map(|b| (b - 21, b + 21))
            .collect();
        let back = draw_ranges(&k, a, &ranges);
        assert_ranges(&back, &want.audio, &ranges, "格子の境");
        // 境をまたぐ 1 度の描画
        let (from, to) = (g - 3_000, g + 3_000);
        let mut once = vec![vec![0f32; (to - from) as usize]; 2];
        {
            let mut refs: Vec<&mut [f32]> = once.iter_mut().map(|o| o.as_mut_slice()).collect();
            k.render_lane(0, from, &mut refs).unwrap();
        }
        for (ch, (o, w)) in once.iter().zip(&want.audio).enumerate() {
            assert_eq!(
                bits(std::slice::from_ref(o)),
                bits(&[w[from as usize..to as usize].to_vec()]),
                "チャンネル {ch} の境をまたぐ描画"
            );
        }
    }

    /// 主の段の規約：出力 n の圧縮量 y(n) は、n を含むどの補間の窓の要る圧縮量（量子化の前。しきい値は上限 − 入力の利得 −
    /// 余裕 `MAIN_MARGIN_DB`）以上（ボックスの平均・整数の和・
    /// 割り算の丸めの向き）。リンクしても各チャンネルの圧縮量は独立より小さくならない。
    #[test]
    fn the_envelope_covers_every_window() {
        let input = (InputGen::AudioNoise {
            rate: 48_000,
            channels: 2,
            frames: 12_000,
            seed: 332,
        })
        .generate()
        .unwrap();
        let Value::Audio(a) = &input else { panic!() };
        let x = planes(a);
        let coef = crate::analysis::loudness::true_peak_coefficients();
        let n = a.frames();
        for lookahead_ms in [0.0, 0.3, 5.0] {
            let p = LimitParams {
                ceiling_db: -2.0,
                input_gain_db: 9.0,
                lookahead_ms,
                release_ms: 20.0,
                link: 0.0,
            };
            let free = reference(&p, a, FIX_BLOCK, FIX_PASSES).unwrap();
            let linked = reference(
                &LimitParams {
                    link: 100.0,
                    ..p.clone()
                },
                a,
                FIX_BLOCK,
                FIX_PASSES,
            )
            .unwrap();
            let t = p.ceiling_db - p.input_gain_db - crate::audio::limiter::MAIN_MARGIN_DB;
            for (c, xc) in x.iter().enumerate() {
                for m in 0..n + 11 {
                    let mut win = [0f64; 12];
                    for (j, w) in win.iter_mut().enumerate() {
                        let i = m as i64 - 11 + j as i64;
                        *w = if i < 0 || i >= n as i64 {
                            0.0
                        } else {
                            f64::from(xc[i as usize])
                        };
                    }
                    let e = crate::math::max(
                        crate::analysis::loudness::interpolated_peak(&win, &coef),
                        win[11].abs(),
                    );
                    let need = crate::audio::dynamics::level_db(e) - t;
                    if need <= 0.0 {
                        continue;
                    }
                    for i in m.saturating_sub(11)..=m.min(n - 1) {
                        let y = -f64::from(free.series[c][i]);
                        assert!(
                            y >= need - 1e-6,
                            "{lookahead_ms} {c} 窓 {m} サンプル {i}: {y} < {need}"
                        );
                    }
                }
                for i in 0..n {
                    assert!(
                        linked.series[c][i] <= free.series[c][i],
                        "{lookahead_ms} {c} {i}: リンクで圧縮量が減った"
                    );
                }
            }
        }
    }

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
        let _ = FixStats::default();
    }
}
