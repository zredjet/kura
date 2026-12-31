//! 音声エディタの 1 クリック無音自動トリム（M27 段 3）。
//!
//! - 現在の確定出力（`st.plan`）に対して決定的なストリームの解析 `audio.silence` v1（`Analysis::stream`）を
//!   有界な窓（[`MEASURE_WINDOW_CHUNKS`] チャンク）でストリーミング、`MemoryBudget`（`admit_preview` + `settle`）と
//!   読み通し（`read_through`）を守りながら前後の無音区間を計測する。60 分級の音声でも全体を RAM へ展開しない。
//! - 全体が無音（または 0 フレーム）のときは `AllSilent` を返して文書・履歴を一切変えない。
//! - 削る前後無音が無い（`min_ms` 未満・`pad_ms` 適用後に全範囲と一致）ときは `NoChange` を返して
//!   Undo 履歴を汚さない。
//! - 削れる無音があるときだけ、具体的な `Dim::Exact` な `audio.trim { start, end }` を 1 操作として通常経路
//!   （`commit_doc_checked(..., CommitMode::Step)`）で確定し、下書き予約・再描画を行う。これにより 1 回の ⌘Z で
//!   完全に元へ戻り、表示も Ogg/WAV のストリーム書き出し（`output_stream`）も 100% `Dim::Exact` を保つ。

use kura_engine::analysis::audio::silence::{DEFAULT_THRESHOLD_DB, SilenceAnalysis, SilenceReport};
use kura_engine::analysis::output::json_from_canonical;
use kura_engine::analysis::stream::AnalysisFan;
use kura_engine::analysis::{Analysis, AnalysisRequest};
use kura_engine::audio::source::read_through;
use kura_engine::audio::stream::{AudioSink, StreamEnd, StreamInfo};
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, Spans};
use kura_engine::session::{CommitMode, Edit, Rev};
use kura_engine::value::{AUDIO_CHUNK, AudioMeta};
use kura_engine::{EngineError, Monitor};

use super::super::{
    AudioViewport, Editor, EditorEnv, EditorError, ProblemCode, State, Status, StepOutcome,
    Viewport, commit_doc_checked, editor_of, selection, settle,
};
use super::audio_shape;
use super::measure::MEASURE_WINDOW_CHUNKS;

/// 無音判定閾値の下限（dBFS。`SilenceParams::schema()` と一致）。
pub const MIN_THRESHOLD_DB: f64 = -120.0;
/// 無音判定閾値の上限（dBFS。`SilenceParams::schema()` と一致）。
pub const MAX_THRESHOLD_DB: f64 = 0.0;
/// 既定の無音判定閾値（−60.0 dBFS。`audio.silence` v1 の既定と一致）。
pub const DEFAULT_AUTO_TRIM_THRESHOLD_DB: f64 = DEFAULT_THRESHOLD_DB;

/// 無音自動トリムの引数。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AutoTrimSilenceParams {
    /// 無音とみなす閾値（dBFS、−120.0〜0.0。`None` は −60.0 dBFS）。
    pub threshold_db: Option<f64>,
    /// 削る対象とみなす最小無音長（ミリ秒。`None` は 0 ms）。
    pub min_ms: Option<u32>,
    /// 音の前後へ残す余白（ミリ秒。`None` は 0 ms）。
    pub pad_ms: Option<u32>,
}

/// 無音自動トリムの結果。
#[derive(Debug, Clone)]
pub enum AutoTrimSilenceOutcome {
    /// 前後の無音を具体的な `Dim::Exact` な `audio.trim` 1 操作として確定した。
    Applied {
        /// 切り出し開始フレーム（含む）。
        start: u64,
        /// 切り出し終了フレーム（含まない）。
        end: u64,
        /// トリム前の総フレーム数。
        original_frames: u64,
        /// 削ったフレーム数（`original_frames - (end - start)`）。
        trimmed_frames: u64,
        /// 出力のサンプルレート（Hz）。
        rate: u32,
        /// `audio.trim` 確定・再描画後の通常の編集結果。
        result: Box<StepOutcome>,
    },
    /// 全体が無音のためトリムできなかった（文書・履歴は無変更）。
    AllSilent {
        /// `sync_save` 反映後の最新エディタ状態。
        status: Status,
        /// `sync_save` 等が発した通知（保存完了・失敗など）。
        notices: Vec<String>,
    },
    /// 前後に削る無音が見つからなかった（文書・履歴は無変更）。
    NoChange {
        /// `sync_save` 反映後の最新エディタ状態。
        status: Status,
        /// `sync_save` 等が発した通知（保存完了・失敗など）。
        notices: Vec<String>,
    },
}

/// ミリ秒をサンプルレート `rate`（Hz）のフレーム数へ変換する（偶数丸め、`u128` でオーバーフロー防止）。
pub(crate) fn ms_to_frames(ms: u32, rate: u32) -> u64 {
    let num = u128::from(ms) * u128::from(rate);
    let q = num / 1_000;
    let r = num % 1_000;
    let rounded = if r > 500 || (r == 500 && q % 2 == 1) {
        q + 1
    } else {
        q
    };
    rounded as u64
}

/// 無音解析の報告からトリム区間 `[start, end)` を決める中間判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrimDecision {
    AllSilent,
    NoChange,
    Trim { start: u64, end: u64 },
}

/// `audio.silence` v1 の報告・サンプルレート・`min_ms`・`pad_ms` から安全で確定的なトリム区間を決める。
/// 返す `Trim { start, end }` は必ず `0 <= start < end <= report.frames` かつ全体と非一致を満たす。
pub(crate) fn decide_trim(
    report: &SilenceReport,
    rate: u32,
    min_ms: u32,
    pad_ms: u32,
) -> TrimDecision {
    let total = report.frames;
    let Some(content) = report.content else {
        return TrimDecision::AllSilent;
    };
    if total == 0 || content.start >= content.end || content.end > total {
        return TrimDecision::AllSilent;
    }
    let min_frames = ms_to_frames(min_ms, rate);
    let pad_frames = ms_to_frames(pad_ms, rate);

    let start = if report.lead > 0 && report.lead >= min_frames {
        content.start.saturating_sub(pad_frames)
    } else {
        0
    };
    let end = if report.trail > 0 && report.trail >= min_frames {
        content.end.saturating_add(pad_frames).min(total)
    } else {
        total
    };
    debug_assert!(start < end && end <= total);
    if start == 0 && end == total {
        TrimDecision::NoChange
    } else {
        TrimDecision::Trim { start, end }
    }
}

/// 窓ごとの `stream_audio` 出力を `AnalysisFan` へ流し込むシンク。
pub(crate) struct SilenceFanFeed<'a> {
    pub(crate) fan: &'a mut AnalysisFan,
    pub(crate) meta: &'a mut Option<AudioMeta>,
}

impl AudioSink for SilenceFanFeed<'_> {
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
        self.fan.feed(start, planes, mon)
    }

    fn finish(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
}

/// トリム区間 `[start, end)` を適用した後の長さ `end - start` に合わせて 1 区間をずらし・丸める。
fn shift_span(span: (u64, u64), start: u64, new_frames: u64) -> Option<(u64, u64)> {
    let a = span.0.saturating_sub(start).min(new_frames);
    let b = span.1.saturating_sub(start).min(new_frames);
    (a < b).then_some((a, b))
}

/// 一括加工などの非対話経路向けに、`audio.silence` v1 を有界な窓（[`MEASURE_WINDOW_CHUNKS`] チャンク）で
/// 流し走査して [`TrimDecision`] を返す（M32a。`Class::Bulk` 予算・`read_through`・`mon` 中断対応）。
///
/// 呼び出し元は事前に入力の常駐分 lease を保持せず、`resident_bytes` で渡すこと（単一の原子的確保で
/// `est.peak + resident_bytes` を予約し、ネストした予算確保によるデッドロックを防ぐ）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn scan_silence_bulk(
    runtime: &crate::edit::EngineRuntime,
    plan: &kura_engine::render::Plan,
    inputs: &std::collections::BTreeMap<
        kura_engine::doc::InputId,
        kura_engine::render::cache::FingerprintedInput,
    >,
    cache: &mut kura_engine::render::cache::NodeCache,
    output: kura_engine::doc::OutputId,
    full: &kura_engine::Shape,
    rate: u32,
    total_frames: u64,
    threshold_db: f64,
    min_ms: u32,
    pad_ms: u32,
    resident_bytes: u64,
    mon: &dyn Monitor,
) -> std::result::Result<TrimDecision, EngineError> {
    if total_frames == 0 {
        return Ok(TrimDecision::AllSilent);
    }
    let req = AnalysisRequest {
        id: SilenceAnalysis::ID.into(),
        v: Some(SilenceAnalysis::VERSION),
        params: serde_json::json!({ "thresholdDb": threshold_db }),
    };
    let mut fan = runtime.bulk(|e| e.analyze_stream(std::slice::from_ref(&req), full));
    let c = AUDIO_CHUNK as u64;
    let window_frames = MEASURE_WINDOW_CHUNKS.saturating_mul(c);
    let mut pos = 0u64;
    let mut meta: Option<AudioMeta> = None;
    while pos < total_frames {
        if mon.canceled() {
            return Err(EngineError::Canceled);
        }
        let next = pos.saturating_add(window_frames).min(total_frames);
        let spans = Spans::one(pos, next);
        let spec = EstimateSpec::new(runtime.bulk_threads() as u64)
            .all_inputs(
                plan,
                Source::Lazy {
                    resident: resident_bytes,
                },
            )
            .area(output, Area::samples(spans.clone()));
        let est = runtime.bulk(|e| e.estimate(plan, &spec, None))?;
        let need = est.peak.max(resident_bytes);
        let _lease = runtime
            .budget()
            .acquire(need, kura_engine::budget::Class::Bulk, mon)?;
        let mut feed = SilenceFanFeed {
            fan: &mut fan,
            meta: &mut meta,
        };
        read_through(|| {
            runtime
                .bulk(|e| e.stream_audio(plan, inputs, cache, output, Some(&spans), &mut feed, mon))
        })?;
        pos = next;
    }
    fan.set_end(&StreamEnd {
        frames: total_frames,
        meta: meta.unwrap_or_default(),
    });
    let report = runtime
        .bulk(|_| fan.finish(mon))
        .into_iter()
        .next()
        .ok_or_else(|| EngineError::Internal("無音の解析結果がありません".into()))?
        .and_then(|analyzed| json_from_canonical::<SilenceReport>(&analyzed.output))?;
    Ok(decide_trim(&report, rate, min_ms, pad_ms))
}

/// 元の表示区間が削られた前後無音に完全に収まっていた場合のフォールバック区間（トリム後の先頭または末尾へ寄せる）。
fn fallback_span_for(orig: (u64, u64), end: u64, new_frames: u64) -> Option<(u64, u64)> {
    if new_frames == 0 {
        return None;
    }
    let width = orig
        .1
        .saturating_sub(orig.0)
        .max(AUDIO_CHUNK as u64)
        .min(new_frames);
    if orig.0 >= end {
        Some((new_frames.saturating_sub(width), new_frames))
    } else {
        Some((0, width))
    }
}

/// 長い音声の前後無音へズームしたままトリムしても空表示にならないよう、表示要求の区間をトリム後の座標へずらし・クランプする。
pub(crate) fn clamp_viewport_for_trim(vp: &Viewport, start: u64, end: u64) -> Viewport {
    let new_frames = end.saturating_sub(start);
    let Viewport::Audio(avp) = vp else {
        return vp.clone();
    };
    let mut spans: Vec<(u64, u64)> = avp
        .spans
        .iter()
        .copied()
        .filter_map(|s| shift_span(s, start, new_frames))
        .collect();
    if spans.is_empty()
        && let Some(&first) = avp.spans.first()
        && let Some(fb) = fallback_span_for(first, end, new_frames)
    {
        spans.push(fb);
    }
    let visible = avp.visible.and_then(|vis| {
        shift_span(vis, start, new_frames).or_else(|| fallback_span_for(vis, end, new_frames))
    });
    let spec = avp
        .spec
        .iter()
        .cloned()
        .map(|mut req| {
            let orig_first = req.spans.first().copied();
            req.spans = req
                .spans
                .into_iter()
                .filter_map(|s| shift_span(s, start, new_frames))
                .collect();
            if req.spans.is_empty()
                && let Some(first) = orig_first
                && let Some(fb) = fallback_span_for(first, end, new_frames)
            {
                req.spans.push(fb);
            }
            req
        })
        .collect();
    let spectro = avp.spectro.clone().map(|mut req| {
        req.anchor = req.anchor.map(|a| a.saturating_sub(start).min(new_frames));
        req
    });
    let audition = avp.audition.clone().map(|mut req| {
        let orig_first = req.spans.first().copied();
        req.spans = req
            .spans
            .into_iter()
            .filter_map(|s| shift_span(s, start, new_frames))
            .collect();
        if req.spans.is_empty()
            && let Some(first) = orig_first
            && let Some(fb) = fallback_span_for(first, end, new_frames)
        {
            req.spans.push(fb);
        }
        req
    });
    let dynamics = avp.dynamics.clone().map(|mut req| {
        req.anchor = req.anchor.map(|a| a.saturating_sub(start).min(new_frames));
        req
    });
    Viewport::Audio(AudioViewport {
        visible,
        spans,
        interacting: avp.interacting,
        focus: avp.focus,
        work: avp.work,
        spec,
        spectro,
        audition,
        dynamics,
    })
}

/// 走査窓の間や確定前の再ロック時に、編集状態が走査開始時から変わっていないことを検証する。
fn ensure_scan_still_valid(st: &State, start_rev: Rev, start_head: Rev) -> Result<(), EditorError> {
    if st.needs_reopen
        || st.saving.is_some()
        || st.audio.is_none()
        || st.session.is_provisional()
        || st.session.rev() != start_rev
        || st.session.head_rev() != start_head
        || st.plan_rev != start_rev
        || st.audio.as_ref().is_some_and(|a| a.solve.is_some())
    {
        return Err(EditorError::Conflict(
            "無音の解析中に編集状態が変わりました".into(),
        ));
    }
    Ok(())
}

impl Editor {
    /// 現在の音声出力へ流れの `audio.silence` v1 をストリーミング、前後の無音を `Dim::Exact` な `audio.trim` 1 操作として確定する。
    pub fn auto_trim_silence(
        &self,
        env: &EditorEnv<'_>,
        params: AutoTrimSilenceParams,
        vp: &Viewport,
    ) -> Result<AutoTrimSilenceOutcome, EditorError> {
        self.auto_trim_silence_inner(env, params, vp, |_| {})
    }

    #[cfg(test)]
    pub(crate) fn auto_trim_silence_with_hook(
        &self,
        env: &EditorEnv<'_>,
        params: AutoTrimSilenceParams,
        vp: &Viewport,
        on_window_yield: impl FnMut(u64),
    ) -> Result<AutoTrimSilenceOutcome, EditorError> {
        self.auto_trim_silence_inner(env, params, vp, on_window_yield)
    }

    fn auto_trim_silence_inner(
        &self,
        env: &EditorEnv<'_>,
        params: AutoTrimSilenceParams,
        vp: &Viewport,
        mut on_window_yield: impl FnMut(u64),
    ) -> Result<AutoTrimSilenceOutcome, EditorError> {
        let threshold_db = params
            .threshold_db
            .unwrap_or(DEFAULT_AUTO_TRIM_THRESHOLD_DB);
        if !threshold_db.is_finite()
            || !(MIN_THRESHOLD_DB..=MAX_THRESHOLD_DB).contains(&threshold_db)
        {
            return Err(EditorError::Invalid {
                message: format!(
                    "無音の閾値は {MIN_THRESHOLD_DB}〜{MAX_THRESHOLD_DB} dBFS の範囲で指定してください"
                ),
                issues: Vec::new(),
            });
        }
        let min_ms = params.min_ms.unwrap_or(0);
        let pad_ms = params.pad_ms.unwrap_or(0);

        // 1. 初期検証とスナップショット取得。`sync_save` を消費してから静的検証でエラーに戻ると
        //    保存完了・失敗通知を握り潰すため、`sync_save` より前に静的検証と上限チェックを済ませる。
        let mut notices = Vec::new();
        let (start_rev, start_head, plan, output, full, rate, total_frames) = {
            let mut guard = self.lock_state();
            let st = guard.as_mut().ok_or(EditorError::NoSession)?;

            if st.needs_reopen {
                return Err(EditorError::Conflict(
                    "バージョンに戻したので、エディタを開き直してください".into(),
                ));
            }
            if st.audio.is_none() {
                return Err(EditorError::Invalid {
                    message: "音声ではありません".into(),
                    issues: Vec::new(),
                });
            }
            if st.session.is_provisional() {
                return Err(EditorError::Conflict(
                    "確定していない操作があるため無音の自動トリムを実行できません".into(),
                ));
            }
            if st.plan_rev != st.session.rev() {
                return Err(EditorError::Invalid {
                    message: "今の文書の計画を作れません".into(),
                    issues: Vec::new(),
                });
            }
            if st.audio.as_ref().is_some_and(|a| a.solve.is_some()) {
                return Err(EditorError::Busy(
                    "解析を実行中のため、完了してから無音の自動トリムを実行してください".into(),
                ));
            }

            let plan = st.plan.clone();
            let output = st.output;
            let full = plan
                .output_shapes()
                .into_iter()
                .find(|(id, _)| *id == output)
                .map(|(_, s)| s)
                .ok_or_else(|| EditorError::Failed("文書に出力がありません".into()))?;
            let Some((rate, _channels, total_frames)) = audio_shape(&full) else {
                return Err(EditorError::Invalid {
                    message: "長さの分からない音声には無音の自動トリムを使えません".into(),
                    issues: Vec::new(),
                });
            };
            if total_frames > 0
                && let Err(msg) = self.runtime.preview(|e| e.limits().check(&full))
            {
                return Err(EditorError::TooLarge(format!(
                    "無音を解析できません：{msg}"
                )));
            }

            self.sync_save(env, st, &mut notices);
            if st.needs_reopen {
                return Err(EditorError::Conflict(
                    "バージョンに戻したので、エディタを開き直してください".into(),
                ));
            }
            if st.saving.is_some() {
                return Err(EditorError::Busy(
                    "保存中は無音の自動トリムを実行できません".into(),
                ));
            }
            if total_frames == 0 {
                return Ok(AutoTrimSilenceOutcome::AllSilent {
                    status: Self::status(st),
                    notices,
                });
            }
            (
                st.session.rev(),
                st.session.head_rev(),
                plan,
                output,
                full,
                rate,
                total_frames,
            )
        };

        // 2. 流れの `audio.silence` v1 を有界な窓（MEASURE_WINDOW_CHUNKS チャンク）で走査する。
        //    各窓の間で `self.lock_state()` を解放し、長尺音声の走査中も他操作（状態確認・中止等）を飢餓させない。
        let req = AnalysisRequest {
            id: SilenceAnalysis::ID.into(),
            v: Some(SilenceAnalysis::VERSION),
            params: serde_json::json!({ "thresholdDb": threshold_db }),
        };
        let mut fan = self
            .runtime
            .preview(|e| e.analyze_stream(std::slice::from_ref(&req), &full));
        let c = AUDIO_CHUNK as u64;
        let window_frames = MEASURE_WINDOW_CHUNKS.saturating_mul(c);
        let mon = self.cancel.as_ref();
        let mut pos = 0u64;
        let mut meta: Option<AudioMeta> = None;
        while pos < total_frames {
            if mon.canceled() {
                return Err(EditorError::Canceled);
            }
            let next = pos.saturating_add(window_frames).min(total_frames);
            let spans = Spans::one(pos, next);
            {
                let mut guard = self.lock_state();
                let st = guard.as_mut().ok_or(EditorError::NoSession)?;
                ensure_scan_still_valid(st, start_rev, start_head)?;

                let spec = EstimateSpec::new(0)
                    .all_inputs(&plan, Source::Held)
                    .area(output, Area::samples(spans.clone()));
                if let Err(err) = self.runtime.admit_preview(
                    &plan,
                    spec.clone(),
                    &st.inputs,
                    &mut st.cache,
                    &mut st.lease,
                ) {
                    let problem = self.admit_problem(&plan, spec, st, err);
                    settle(st);
                    return Err(match problem.code {
                        ProblemCode::TooLarge => EditorError::TooLarge(problem.message),
                        _ => EditorError::Busy(problem.message),
                    });
                }
                let (inputs, cache) = (&st.inputs, &mut st.cache);
                let mut feed = SilenceFanFeed {
                    fan: &mut fan,
                    meta: &mut meta,
                };
                let r = self.runtime.preview(|e| {
                    read_through(|| {
                        e.stream_audio(&plan, inputs, cache, output, Some(&spans), &mut feed, mon)
                    })
                });
                settle(st);
                match r {
                    Ok(_) => pos = next,
                    Err(err) if matches!(err.root(), EngineError::Canceled) => {
                        return Err(EditorError::Canceled);
                    }
                    Err(err) => {
                        return Err(EditorError::from_engine("無音を解析できません", err));
                    }
                }
            }
            on_window_yield(pos);
        }
        fan.set_end(&StreamEnd {
            frames: total_frames,
            meta: meta.unwrap_or_default(),
        });
        let report = self
            .runtime
            .preview(|_| fan.finish(mon))
            .into_iter()
            .next()
            .ok_or_else(|| EditorError::Failed("無音の解析結果がありません".into()))?
            .and_then(|analyzed| json_from_canonical::<SilenceReport>(&analyzed.output))
            .map_err(|err| {
                if matches!(err.root(), EngineError::Canceled) {
                    EditorError::Canceled
                } else {
                    EditorError::from_engine("無音の解析結果を読めません", err)
                }
            })?;

        let decision = decide_trim(&report, rate, min_ms, pad_ms);

        // 3. 再ロックして走査中に状態が変わっていないことを検証したうえで結果返却または 1 操作確定を行う。
        let mut guard = self.lock_state();
        let st = guard.as_mut().ok_or(EditorError::NoSession)?;
        self.sync_save(env, st, &mut notices);
        ensure_scan_still_valid(st, start_rev, start_head)?;

        let (start, end) = match decision {
            TrimDecision::AllSilent => {
                return Ok(AutoTrimSilenceOutcome::AllSilent {
                    status: Self::status(st),
                    notices,
                });
            }
            TrimDecision::NoChange => {
                return Ok(AutoTrimSilenceOutcome::NoChange {
                    status: Self::status(st),
                    notices,
                });
            }
            TrimDecision::Trim { start, end } => (start, end),
        };

        let at = st
            .session
            .head()
            .backbone_chain()
            .map_err(|e| EditorError::from_engine("編集のチェーンを読めません", e))?
            .len();
        let edit = Edit::AddNode {
            at,
            op: "audio.trim".into(),
            v: 1,
            params: serde_json::json!({
                "start": start,
                "end": end,
            }),
            seed: None,
            extra_inputs: Vec::new(),
        };
        let head_before = st.session.head_rev();
        let committed = self
            .runtime
            .preview(|e| commit_doc_checked(e, st, edit, CommitMode::Step))
            .map_err(|err| EditorError::from_engine("無音の自動トリムを適用できません", err))?;
        if st.session.head_rev() != head_before {
            self.schedule_draft(st);
        }

        // 確定後のみ描画世代を更新し、古い表示要求を追い抜く（AllSilent / NoChange では不要に止めない）。
        // 末尾無音へズーム中だった場合でも空表示にならないよう、表示区間をトリム後の座標へ合わせて描画する。
        let clamped_vp = clamp_viewport_for_trim(vp, start, end);
        let ticket = self.latest.issue(self.cancel.clone());
        self.latest.supersede(ticket.generation());
        let view = self.render(st, &clamped_vp, &ticket)?;
        let selection = selection::sync_after_step(self, st, &clamped_vp.image());
        let trimmed_frames = total_frames.saturating_sub(end.saturating_sub(start));
        Ok(AutoTrimSilenceOutcome::Applied {
            start,
            end,
            original_frames: total_frames,
            trimmed_frames,
            rate,
            result: Box::new(StepOutcome {
                status: Self::status(st),
                created: committed.created.into_iter().collect(),
                rejected: None,
                doc: Self::report_doc(st),
                view,
                notices,
                selection,
            }),
        })
    }
}

/// セッション `session` の音声エディタで無音の自動トリムを実行する（[`Editor::auto_trim_silence`]）。
pub fn auto_trim_silence(
    env: &EditorEnv<'_>,
    session: &str,
    params: AutoTrimSilenceParams,
    vp: &Viewport,
) -> Result<AutoTrimSilenceOutcome, EditorError> {
    editor_of(env, session)?.auto_trim_silence(env, params, vp)
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use kura_engine::analysis::audio::FrameSpan;

    fn report(frames: u64, content: Option<(u64, u64)>) -> SilenceReport {
        let span = content.map(|(start, end)| FrameSpan { start, end });
        SilenceReport {
            frames,
            content: span,
            lead: span.map_or(frames, |c| c.start),
            trail: span.map_or(frames, |c| frames - c.end),
            clip_runs: 0,
            overs: 0,
            non_finite: 0,
        }
    }

    #[test]
    fn ms_to_frames_uses_half_even_rounding() {
        assert_eq!(ms_to_frames(0, 48_000), 0);
        assert_eq!(ms_to_frames(10, 48_000), 480);
        assert_eq!(ms_to_frames(30, 44_100), 1_323);
        // 5 ms * 100 Hz = 0.5 -> 0 (even)
        assert_eq!(ms_to_frames(5, 100), 0);
        // 15 ms * 100 Hz = 1.5 -> 2 (even)
        assert_eq!(ms_to_frames(15, 100), 2);
        // 25 ms * 100 Hz = 2.5 -> 2 (even)
        assert_eq!(ms_to_frames(25, 100), 2);
    }

    #[test]
    fn decide_trim_handles_pad_min_and_boundaries() {
        assert_eq!(
            decide_trim(&report(8_000, None), 8_000, 0, 0),
            TrimDecision::AllSilent
        );
        assert_eq!(
            decide_trim(&report(0, None), 8_000, 0, 0),
            TrimDecision::AllSilent
        );
        assert_eq!(
            decide_trim(&report(8_000, Some((0, 8_000))), 8_000, 0, 0),
            TrimDecision::NoChange
        );
        // pad 50ms = 400 frames at 8kHz swallows 200-frame edges -> NoChange
        assert_eq!(
            decide_trim(&report(8_000, Some((200, 7_800))), 8_000, 0, 50),
            TrimDecision::NoChange
        );
        // pad 50ms = 400 frames trims 2000-frame edges to [1600, 6400)
        assert_eq!(
            decide_trim(&report(8_000, Some((2_000, 6_000))), 8_000, 0, 50),
            TrimDecision::Trim {
                start: 1_600,
                end: 6_400,
            }
        );
        // min 200ms = 1600 frames: lead 2000 qualifies, trail 1000 does not
        assert_eq!(
            decide_trim(&report(8_000, Some((2_000, 7_000))), 8_000, 200, 25),
            TrimDecision::Trim {
                start: 1_800,
                end: 8_000,
            }
        );
        // 1-frame audio content stays valid (start < end)
        assert_eq!(
            decide_trim(&report(8_000, Some((4_000, 4_001))), 8_000, 0, 0),
            TrimDecision::Trim {
                start: 4_000,
                end: 4_001,
            }
        );
    }
}
