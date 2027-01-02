//! ラウドネスの問い合わせ（M13 段 4。`edit_measure`）。
//!
//! - 計測するのは今の rev の出力（量子化のあと）で、結果は出力の指紋（`samplesId`）ごとに保持する（[`RESULTS`] 件の LRU）。同じサンプル
//!   なら `samplesId` が同じなので、取り消しで戻った・仮の値と同じ確定の値は再計測しない。
//! - 短い音声：`edit_measure` の中で、キャッシュを引いて全体を描き（`render_cached`。全体の値なので解析に使える）、
//!   `audio.loudness` v1 を解いて、すぐ `Ready` を返す。「短い」は出力の大きさだけでなく、全体を描く見積もり（上流を含む）で
//!   決める（`whole_is_short`：出力と、全体を描くときに作るどのノードの値も `WHOLE_VIEW_BYTES` 以下）。長い元を gain → trim
//!   で短くした文書は、表示は区間だけを描けても、全体を描くと上流に長い値ができるので長い音声と同じ扱い。範囲の描画・
//!   継ぎはぎの表示の値は解析に使わない。
//! - 長い音声（`whole_is_short` が偽。M13 段 4B）：`edit_measure` は計測を予約して `Measuring { progress: 0 }` を返す（同じ
//!   出力を計測している途中ならその進み）。計測はバックグラウンド処理（`edit_view { work: true }` の区切り。別のスレッドは使わない）で、
//!   今の出力を窓（[`MEASURE_WINDOW_CHUNKS`] チャンクまで。締め切りが近ければ窓の途中まで：`slice`）ごとに先頭から
//!   `Engine::stream_audio` で流し（読みはソースの LRU に入れない：`read_through`）、ストリームの解析のファンアウト（`AnalysisFan`。
//!   `audio.loudness` v1）に渡して解く。窓の前に、その区間だけの見積もり（`.area`）で `admit_preview` する。結果は全体の値に
//!   適用した解析とビット単位で同じ（E35・E39。A16。窓の切り方によらない）で、結果の LRU に入れる。
//!   - 順と区切りの予算：1 回の区切り（`WORK_SLICE`）は波形のレベルを先に進め、残った時間で計測を進める（波形は画面の主で、
//!     どちらも同じ出力を全体に流すので、順に済ませたほうがどちらも早く済む。段 4B の決定）。
//!   - 操作中（`interacting`）は進めない。途中の計測を捨てるのは、操作中でない確定の表示（仮の値がない）で今の出力の
//!     `samplesId` が計測している出力と違うときと、`edit_measure` がほかの出力を予約したときだけ（ドラッグ中・仮の値の表示では
//!     残し、CancelPreview で同じ出力に戻れば続きから計測する。段 4B の検証後の修正）。確定の編集操作でサンプルが替わったあと取り消しで
//!     戻っても、再計測は `edit_measure` から。計測している間は表示の情報の `work` を真にする。バックグラウンド処理は `edit_view
//!     { work: true }` でしか進まないので、フロントは `Measuring` の間 `work: true` の表示を要求し続ける。
//! - `Latest` の世代を払い出さない（表示を止めない）。止まるのは閉じたときだけ。表示の情報の `loudness` にも、保持している状態を
//!   毎回載せる（計測している途中なら `Measuring`、保持していなければ `Idle`）。
//! - **計測する音の役**（M17 段 6。音量を合わせて聞く。[`MeasureTarget`]）：今の出力のほかに、元（全部のノードを外した計画の出力。
//!   入力の全体で、編集しても id は変わらない）と、外して聞く音（試聴の計画の出力）を計測できる。途中の計測は役ごとに 1 つ持ち
//!   （`retarget` は出力の途中の計測だけを捨てる）、バックグラウンド処理の区切りは出力 → 外して聞く音 → 元の順に進める。結果はどれも出力の
//!   指紋で同じ LRU に保持する。

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use kura_engine::analysis::audio::loudness::{LoudnessAnalysis, LoudnessReport, Unmeasured};
use kura_engine::analysis::output::json_from_canonical;
use kura_engine::analysis::stream::AnalysisFan;
use kura_engine::analysis::{Analysis, AnalysisRequest, Analyzed, NoParams, Reasoned};
use kura_engine::audio::source::read_through;
use kura_engine::audio::stream::{AudioSink, StreamEnd, StreamInfo};
use kura_engine::monitor::Ticket;
use kura_engine::render::Plan;
use kura_engine::render::cache::RenderOptions;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, Spans};
use kura_engine::value::{AUDIO_CHUNK, AudioMeta};
use kura_engine::{EngineError, Monitor, NoMonitor};

use super::super::{Editor, EditorEnv, EditorError, ProblemCode, State, editor_of, settle};
use super::slice::{Limit, Pace, WorkProgress};
use super::{WHOLE_VIEW_BYTES, audio_shape, is_short, samples_id};

/// 保持する結果の数。
pub const RESULTS: usize = 8;
/// 長い音声の計測で 1 度に流す窓のチャンクの数の上限（262,144 フレーム。48 kHz ステレオで 1 窓 10 ms ほど）。窓の途中でも
/// チャンクごとに締め切りを見る（`slice`。段 7）。値に効かない。
pub use kura_edit_contract::MEASURE_WINDOW_CHUNKS;

/// ラウドネスの値（M11 の素材の事実と同じ意味。計測できない値は None で、積分の理由は `loudness_reason`）。
#[derive(Debug, Clone, PartialEq)]
pub struct LoudnessValues {
    /// 積分ラウドネス（LUFS）。
    pub loudness: Option<f64>,
    /// 積分を計測できなかった理由（`tooShort`・`silent`・`belowGate`・`lowRate`・`nonFinite`）。
    pub loudness_reason: Option<String>,
    /// ラウドネスレンジ（LU）。
    pub loudness_range: Option<f64>,
    /// トゥルーピーク（dBTP）。
    pub true_peak: Option<f64>,
    /// サンプルピーク（dBFS）。
    pub sample_peak: Option<f64>,
}

/// ラウドネスの状態。
#[derive(Debug, Clone, PartialEq)]
pub enum LoudnessState {
    /// まだ計測していない。
    Idle,
    /// 計測している（バックグラウンド処理。段 4B）。
    Measuring {
        samples_id: String,
        progress: f64,
    },
    Ready {
        samples_id: String,
        values: LoudnessValues,
    },
    Failed {
        samples_id: String,
        message: String,
    },
}

/// 理由の名前（`analysis::facts` の事実の `loudness_reason` と同じ綴り）。
fn reason_name(r: Unmeasured) -> &'static str {
    match r {
        Unmeasured::TooShort => "tooShort",
        Unmeasured::Silent => "silent",
        Unmeasured::BelowGate => "belowGate",
        Unmeasured::LowRate => "lowRate",
        Unmeasured::NonFinite => "nonFinite",
    }
}

fn level(l: &Reasoned<f64, Unmeasured>) -> Option<f64> {
    l.value().copied().filter(|v| v.is_finite())
}

/// 解析の結果を値にする（`analysis::facts::project` と同じ変換方法）。
pub fn values_of(r: &LoudnessReport) -> LoudnessValues {
    LoudnessValues {
        loudness: level(&r.integrated),
        loudness_reason: r.integrated.reason().map(|x| reason_name(*x).to_string()),
        loudness_range: level(&r.range),
        true_peak: level(&r.true_peak),
        sample_peak: level(&r.sample_peak),
    }
}

/// 計測する音の役（M17 段 6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasureTarget {
    /// 今の出力（表示の `samplesId`）。
    Output,
    /// 元（全部のノードを外した計画の出力。聞き比べの「元」）。
    Input,
    /// 外して聞く音（試聴の計画の出力。`auditionId`）。
    Audition,
}

/// 長い音声の途中の計測（バックグラウンド処理で窓ごとに進める）。
struct MeasureRun {
    /// 計測する音の役と、流す計画。
    role: MeasureTarget,
    plan: Plan,
    /// 計測している出力の `samplesId`。
    samples_id: String,
    /// 出力の長さ（フレーム）。
    frames: u64,
    /// ストリームの解析のファンアウト（`Sync` でないのでロックで包む。触るのは状態のロックの中だけで、取り合わない）。
    fan: Mutex<AnalysisFan>,
    /// 流し終えたフレーム（先頭から。チャンクに揃う。次の窓はここから）。
    pos: u64,
    /// 出力のメタデータ（最初の窓の `begin` で保持する。ストリームの終わりに渡す）。
    meta: Option<AudioMeta>,
}

impl MeasureRun {
    fn progress(&self) -> f64 {
        if self.frames == 0 {
            1.0
        } else {
            self.pos as f64 / self.frames as f64
        }
    }
}

/// 計測の結果の LRU と、長い音声の途中の計測（`AudioState` が持つ）。
#[derive(Default)]
pub(crate) struct MeasureJob {
    /// (samplesId, 状態)。古い順。
    results: Vec<(String, LoudnessState)>,
    /// 途中の計測（役ごとに 1 つまで）。
    runs: Vec<MeasureRun>,
    /// 元を計測する計画の出力の id（一度計ると保持する。表示の情報の `inputLoudness` を引く）。
    pub(crate) input_id: Option<String>,
    /// バックグラウンド処理で 1 チャンクをストリーミングで計測する時間の見積もり（区切りの中で流す数を決める。段 7）。
    pub(crate) pace: Pace,
}

impl MeasureJob {
    /// 保持している状態（計測している途中なら `Measuring`、なければ `Idle`）。
    pub(crate) fn state(&self, id: &str) -> LoudnessState {
        if let Some(r) = self.runs.iter().find(|r| r.samples_id == id) {
            return LoudnessState::Measuring {
                samples_id: id.to_string(),
                progress: r.progress(),
            };
        }
        self.results
            .iter()
            .find(|(k, _)| k == id)
            .map_or(LoudnessState::Idle, |(_, s)| s.clone())
    }

    /// 出力 `id` を計測している途中か（バックグラウンド処理が残っている）。
    pub(crate) fn running(&self, id: &str) -> bool {
        self.runs.iter().any(|r| r.samples_id == id)
    }

    /// バックグラウンド処理が残っているか（今の出力 `id` の途中の計測か、元・外して聞く音の途中の計測）。
    pub(crate) fn has_work(&self, id: &str) -> bool {
        self.runs
            .iter()
            .any(|r| r.role != MeasureTarget::Output || r.samples_id == id)
    }

    /// 操作中でない確定の表示の出力が `id` になった：ほかの出力の途中の計測を捨てる（仮の表示では呼ばない。元・外して聞く音の
    /// 途中の計測は捨てない）。
    pub(crate) fn retarget(&mut self, id: &str) {
        self.retarget_role(MeasureTarget::Output, id);
    }

    /// 役 `role` の計測する音が `id` になった：その役のほかの音の途中の計測を捨てる。
    pub(crate) fn retarget_role(&mut self, role: MeasureTarget, id: &str) {
        self.runs.retain(|r| r.role != role || r.samples_id == id);
    }

    /// 役 `role` の途中の計測を捨てる（外して聞くのをやめた。M17 段 6）。
    pub(crate) fn drop_role(&mut self, role: MeasureTarget) {
        self.runs.retain(|r| r.role != role);
    }

    fn remember(&mut self, id: &str, state: LoudnessState) {
        self.results.retain(|(k, _)| k != id);
        self.results.push((id.to_string(), state));
        while self.results.len() > RESULTS {
            self.results.remove(0);
        }
    }

    /// 途中の計測の出力・流し終えたチャンクの数・チャンクの数（テスト）。
    #[cfg(test)]
    pub(crate) fn run_position(&self) -> Option<(String, usize, usize)> {
        let c = AUDIO_CHUNK as u64;
        self.runs.first().map(|r| {
            (
                r.samples_id.clone(),
                r.pos.div_ceil(c) as usize,
                r.frames.div_ceil(c) as usize,
            )
        })
    }
}

/// 窓のストリームをファンアウトに渡す包み（`begin` のメタデータを保持し、渡せたかを記す。`finish` は何もしない：窓ごとに `stream_audio` を
/// 呼ぶので、ストリームの終わりは呼び出し側が最後の窓のあとに渡す）。
struct FanFeed<'a> {
    fan: &'a mut AnalysisFan,
    meta: &'a mut Option<AudioMeta>,
    fed: bool,
}

impl AudioSink for FanFeed<'_> {
    fn begin(&mut self, info: &StreamInfo) -> Result<(), EngineError> {
        if self.meta.is_none() {
            *self.meta = Some(info.meta.clone());
        }
        Ok(())
    }

    fn feed(
        &mut self,
        start: u64,
        planes: &[&[f32]],
        mon: &dyn Monitor,
    ) -> Result<(), EngineError> {
        self.fan.feed(start, planes, mon)?;
        self.fed = true;
        Ok(())
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// ファンアウトの結果（要求は `audio.loudness` だけ）を状態にする。
fn finished(id: &str, results: Vec<Result<Analyzed, EngineError>>) -> LoudnessState {
    let report = results
        .into_iter()
        .next()
        .ok_or_else(|| EngineError::Internal("ラウドネスの結果がありません".into()))
        .and_then(|r| r)
        .and_then(|a| json_from_canonical::<LoudnessReport>(&a.output));
    match report {
        Ok(report) => LoudnessState::Ready {
            samples_id: id.to_string(),
            values: values_of(&report),
        },
        Err(e) => LoudnessState::Failed {
            samples_id: id.to_string(),
            message: EditorError::from_engine("ラウドネスを計測できません", e).to_string(),
        },
    }
}

impl Editor {
    /// 長い音声の計測をバックグラウンド処理で進める（モジュールの説明）。今の出力 `id` の途中の計測があれば、区切り `limit` の中で窓
    /// （[`MEASURE_WINDOW_CHUNKS`] まで。締め切りが近ければ窓の途中まで）を 1 つずつ先頭から流し（窓の前にその区間だけの見積もりで
    /// 確保する。空いていなければあとにする）、流し終えたら解いて結果の LRU に入れる。中止（新しい要求・閉じる）は窓の境で
    /// 止め、途中の計測を残す（途中で中止した窓は次の区切りで流し直す）。進捗は `progress` に足す。
    pub(super) fn advance_measure(
        &self,
        st: &mut State,
        id: &str,
        limit: &mut Limit,
        progress: &mut WorkProgress,
        ticket: &Ticket,
    ) {
        // 出力（今の出力の途中の計測だけ）→ 外して聞く音 → 元の順（M17 段 6）
        for role in [
            MeasureTarget::Output,
            MeasureTarget::Audition,
            MeasureTarget::Input,
        ] {
            let target = st.audio.as_ref().and_then(|a| {
                a.measure
                    .runs
                    .iter()
                    .find(|r| {
                        r.role == role && (role != MeasureTarget::Output || r.samples_id == id)
                    })
                    .map(|r| (r.samples_id.clone(), r.plan.clone()))
            });
            let Some((run_id, plan)) = target else {
                continue;
            };
            if !self.advance_run_measure(st, &run_id, &plan, limit, progress, ticket) {
                return;
            }
        }
    }

    /// 途中の計測 `id`（計画 `plan`）を区切りの中で流す。流し終えて解いたら真（続けて次の役の計測へ）、区切り・予算・中止・エラーで
    /// 止まったら偽。
    fn advance_run_measure(
        &self,
        st: &mut State,
        id: &str,
        plan: &Plan,
        limit: &mut Limit,
        progress: &mut WorkProgress,
        ticket: &Ticket,
    ) -> bool {
        let output = st.output;
        let c = AUDIO_CHUNK as u64;
        let find = |job: &mut MeasureJob| job.runs.iter().position(|r| r.samples_id == id);
        loop {
            let Some(job) = st.audio.as_mut().map(|a| &mut a.measure) else {
                return false;
            };
            let pace = job.pace;
            let Some(i) = find(job) else {
                return false;
            };
            let run = &mut job.runs[i];
            if run.pos >= run.frames {
                break;
            }
            if ticket.canceled() {
                return false;
            }
            // 窓の途中でも、締め切りまでに流せるチャンクの数だけにする（続きは次の区切り）
            let n = limit.grant(
                &pace,
                (run.frames - run.pos)
                    .div_ceil(c)
                    .min(MEASURE_WINDOW_CHUNKS),
            );
            if n == 0 {
                return false;
            }
            let (a, b) = (run.pos, run.pos.saturating_add(n * c).min(run.frames));
            let started = Instant::now();
            let spans = Spans::one(a, b);
            let spec = EstimateSpec::new(0)
                .all_inputs(plan, Source::Held)
                .area(output, Area::samples(spans.clone()));
            if let Err(err) =
                self.runtime
                    .admit_preview(plan, spec, &st.inputs, &mut st.cache, &mut st.lease)
            {
                tracing::debug!(%err, "ラウドネスを計測する予算が空いていないので、あとにします");
                settle(st);
                progress.blocked = true;
                return false;
            }
            let Some(run) = st
                .audio
                .as_mut()
                .and_then(|a| find(&mut a.measure).map(|i| &mut a.measure.runs[i]))
            else {
                settle(st);
                return false;
            };
            let (inputs, cache) = (&st.inputs, &mut st.cache);
            let mut feed = FanFeed {
                fan: run.fan.get_mut().unwrap_or_else(PoisonError::into_inner),
                meta: &mut run.meta,
                fed: false,
            };
            // ストリーミングで読む読みはソースの LRU に入れない（見えている区間のチャンクを追い出さない。段 7）
            let r = self.runtime.preview(|e| {
                read_through(|| {
                    e.stream_audio(plan, inputs, cache, output, Some(&spans), &mut feed, ticket)
                })
            });
            if feed.fed {
                run.pos = b;
            }
            settle(st);
            match r {
                Ok(_) => {
                    progress.moved += n;
                    if let Some(a) = st.audio.as_mut() {
                        a.measure.pace.note(n, started.elapsed());
                    }
                }
                Err(err) if matches!(err.root(), EngineError::Canceled) => return false,
                Err(err) => {
                    let state = LoudnessState::Failed {
                        samples_id: id.to_string(),
                        message: EditorError::from_engine("ラウドネスを計測できません", err)
                            .to_string(),
                    };
                    if let Some(a) = st.audio.as_mut() {
                        a.measure.runs.retain(|r| r.samples_id != id);
                        a.measure.remember(id, state);
                    }
                    progress.blocked = true;
                    return false;
                }
            }
        }
        // 流し終えた：解く（短い計算なので中止を見ない。新しい要求に取って代わられても途中の計測を無駄にしない）
        let Some(a) = st.audio.as_mut() else {
            return false;
        };
        let Some(i) = find(&mut a.measure) else {
            return false;
        };
        let MeasureRun {
            fan, frames, meta, ..
        } = a.measure.runs.remove(i);
        let mut fan = fan.into_inner().unwrap_or_else(PoisonError::into_inner);
        fan.set_end(&StreamEnd {
            frames,
            meta: meta.unwrap_or_default(),
        });
        let state = finished(id, fan.finish(&NoMonitor));
        a.measure.remember(id, state);
        true
    }
}

/// 計画 `plan` の出力の id（`samplesId` と同じ求め方）。
fn plan_id(editor: &super::super::Editor, st: &State, plan: &Plan) -> Result<String, EditorError> {
    let fps = editor
        .runtime
        .preview(|e| e.fingerprints(plan, &st.inputs))
        .map_err(|e| EditorError::from_engine("出力の指紋を求められません", e))?;
    fps.outputs
        .iter()
        .find(|(o, _)| *o == st.output)
        .map(|(_, fp)| samples_id(fp))
        .ok_or_else(|| EditorError::Failed("出力の指紋がありません".into()))
}

/// 全体を描いても長い値を作らないか：出力が短く（[`is_short`]）、上流を含む全体の描画の見積もりで、どのノードが新しく作る
/// 値も [`WHOLE_VIEW_BYTES`] 以下（モジュールの説明）。
fn whole_is_short(
    editor: &super::super::Editor,
    plan: &Plan,
    full: &kura_engine::Shape,
) -> Result<bool, EditorError> {
    if !is_short(full) {
        return Ok(false);
    }
    let spec = EstimateSpec::new(0).all_inputs(plan, Source::Held);
    let est = editor
        .runtime
        .preview(|e| e.estimate(plan, &spec, None))
        .map_err(|e| EditorError::from_engine("全体の描画を見積もれません", e))?;
    Ok(est.nodes.iter().all(|n| n.value <= WHOLE_VIEW_BYTES))
}

/// 今の rev の出力のラウドネス（モジュールの説明）。
pub fn measure(env: &EditorEnv<'_>, session: &str) -> Result<LoudnessState, EditorError> {
    measure_target(env, session, MeasureTarget::Output)
}

/// 役 `target` の音のラウドネス（モジュールの説明。M17 段 6）。外して聞く音は、外して聞いていなければ Invalid（もう外して
/// あるノードなら今の出力と同じ）。
pub fn measure_target(
    env: &EditorEnv<'_>,
    session: &str,
    target: MeasureTarget,
) -> Result<LoudnessState, EditorError> {
    let editor = editor_of(env, session)?;
    let mut guard = editor.lock_state();
    let st = guard.as_mut().ok_or(EditorError::NoSession)?;
    if st.plan_rev != st.session.rev() {
        return Err(EditorError::Invalid {
            message: "今の文書の計画を作れません".into(),
            issues: Vec::new(),
        });
    }
    if st.audio.is_none() {
        return Err(EditorError::Invalid {
            message: "音声ではありません".into(),
            issues: Vec::new(),
        });
    }
    let (plan, role) = match target {
        MeasureTarget::Output => (st.plan.clone(), MeasureTarget::Output),
        MeasureTarget::Input => (input_plan(&editor, st)?, MeasureTarget::Input),
        MeasureTarget::Audition => match audition_plan(st) {
            Some(Some(plan)) => (plan, MeasureTarget::Audition),
            // もう外してある：今の出力と同じ音
            Some(None) => (st.plan.clone(), MeasureTarget::Output),
            None => {
                return Err(EditorError::Invalid {
                    message: "外して聞いていません".into(),
                    issues: Vec::new(),
                });
            }
        },
    };
    let full = plan
        .output_shapes()
        .into_iter()
        .find(|(id, _)| *id == st.output)
        .map(|(_, s)| s)
        .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
    let id = plan_id(&editor, st, &plan)?;
    if let Some(a) = st.audio.as_mut() {
        if target == MeasureTarget::Input {
            a.measure.input_id = Some(id.clone());
        }
        let known = a.measure.state(&id);
        if !matches!(known, LoudnessState::Idle) {
            return Ok(known);
        }
    }
    // ストリーミング求解の間（M17 段 3）は短い音声でもその場で計測しない（今の計画で全体を描くとロックの中で入力の全体を流し直す）。予約して、
    // 解き終えたあとバックグラウンド処理で計測する（外して聞く音は試聴のストリーミング求解の間。元は状態の表が要らない）
    let solving = st.audio.as_ref().is_some_and(|a| match role {
        MeasureTarget::Output => a.solve.is_some(),
        MeasureTarget::Audition => a.audition.solve.is_some(),
        MeasureTarget::Input => false,
    });
    if solving || !whole_is_short(&editor, &plan, &full)? {
        // 長い音声：計測を予約する（バックグラウンド処理で窓ごとにストリーミングで解く）
        let frames = audio_shape(&full)
            .map(|(_, _, n)| n)
            .ok_or_else(|| EditorError::Failed("長さの分からない音声は計測できません".into()))?;
        let req = AnalysisRequest {
            id: LoudnessAnalysis::ID.into(),
            v: Some(LoudnessAnalysis::VERSION),
            params: serde_json::json!({}),
        };
        let fan = editor
            .runtime
            .preview(|e| e.analyze_stream(std::slice::from_ref(&req), &full));
        if let Some(a) = st.audio.as_mut() {
            a.measure.runs.retain(|r| r.role != role);
            a.measure.runs.push(MeasureRun {
                role,
                plan: plan.clone(),
                samples_id: id.clone(),
                frames,
                fan: Mutex::new(fan),
                pos: 0,
                meta: None,
            });
            return Ok(a.measure.state(&id));
        }
    }
    let spec = EstimateSpec::new(0).all_inputs(&plan, Source::Held);
    if let Err(e) = editor.runtime.admit_preview(
        &plan,
        spec.clone(),
        &st.inputs,
        &mut st.cache,
        &mut st.lease,
    ) {
        let problem = editor.admit_problem(&plan, spec, st, e);
        settle(st);
        return Err(match problem.code {
            ProblemCode::TooLarge => EditorError::TooLarge(problem.message),
            _ => EditorError::Busy(problem.message),
        });
    }
    let (inputs, cache, mon) = (&st.inputs, &mut st.cache, editor.cancel.as_ref());
    let output = st.output;
    let r = editor.runtime.preview(|e| {
        let rendered = e.render_cached(&plan, inputs, cache, &RenderOptions::default(), mon)?;
        let value = rendered
            .outputs
            .into_iter()
            .find(|o| o.id == output)
            .map(|o| o.value)
            .ok_or_else(|| kura_engine::EngineError::Internal("出力がありません".into()))?;
        e.analyze::<LoudnessAnalysis>(&value, &NoParams {}, mon)
    });
    settle(st);
    let state = match r {
        Ok(report) => LoudnessState::Ready {
            samples_id: id.clone(),
            values: values_of(&report),
        },
        Err(e) if matches!(e.root(), kura_engine::EngineError::Canceled) => {
            return Err(EditorError::Canceled);
        }
        Err(e) => LoudnessState::Failed {
            samples_id: id.clone(),
            message: EditorError::from_engine("ラウドネスを計測できません", e).to_string(),
        },
    };
    if let Some(a) = st.audio.as_mut() {
        a.measure.remember(&id, state.clone());
    }
    Ok(state)
}

/// 元を計測する計画：今の文書のコピーで、全部のノードを外したもの（出力は入力をそのまま通す。M17 段 6）。
fn input_plan(editor: &super::super::Editor, st: &State) -> Result<Plan, EditorError> {
    let mut g = st.session.current().to_graph();
    for n in &mut g.nodes {
        n.enabled = false;
    }
    editor
        .runtime
        .preview(|e| e.compile(&g, &st.shapes))
        .map_err(|issues| {
            EditorError::from_engine("元を計測する計画を作れません", EngineError::Invalid(issues))
        })
}

/// 外して聞く音の計画（外して聞いていなければ None、もう外してあるノードなら Some(None)）。
fn audition_plan(st: &State) -> Option<Option<Plan>> {
    let a = st.audio.as_ref()?;
    let (rev, _, built) = a.audition.built.as_ref()?;
    if *rev != st.session.rev().0 {
        return None;
    }
    match built {
        super::audition::Built::Plan(plan) => Some(Some(plan.clone())),
        super::audition::Built::Same => Some(None),
        super::audition::Built::Unavailable => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_are_kept_by_samples_id() {
        let mut job = MeasureJob::default();
        assert_eq!(job.state("a"), LoudnessState::Idle);
        for i in 0..10 {
            job.remember(
                &format!("{i}"),
                LoudnessState::Failed {
                    samples_id: format!("{i}"),
                    message: String::new(),
                },
            );
        }
        assert_eq!(job.results.len(), RESULTS);
        assert_eq!(job.state("0"), LoudnessState::Idle, "古いものから捨てる");
        assert!(matches!(job.state("9"), LoudnessState::Failed { .. }));
    }
}
