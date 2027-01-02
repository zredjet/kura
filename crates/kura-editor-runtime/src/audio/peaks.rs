//! エディタの波形のレベル（M13 段 4。docs/editing.md §11.4・§12.8・§12.13）。
//!
//! - **持ち方**：部分更新の元にできるレベル（`done`）と、そこから今の出力までに変わりうる区間（`dirty`。今の出力の座標）。
//! - **公開と世代**：レベルは公開のたびにセッションの中で増やす**レベルの世代**の番号を付けて公開し（今と直前）、
//!   `/edit/{s}/{世代}/peaks/{bin}/{tile}`（immutable）で配る。番号は文書の rev ではなく、同じ番号で違う内容を二度と公開しない
//!   （取り消しで同じサンプルに戻っても新しい世代）。表示の情報の `peaks.rev` がこの番号。
//! - **土台**（開くとき）：ヘッドが元（バージョン 0）・入力の記録の値のダイジェストが事実の行と同じ・出力に量子化がない、をすべて満たせば、
//!   ライブラリの解析のレベルのファイル（`peaks/ab/<hash>.peaks`）を最初の世代として公開し、空の文書から今の文書までに変わった区間
//!   （`Engine::delta`）を `dirty` にする（編集操作を適用していなければ空で、開いた瞬間に概観が出る）。下書きから開いて `dirty` が
//!   空でなければ、土台は編集操作の前の波形を出す仮のレベル（`pending`）で、修正し終えたら新しい世代で公開する。ライブラリのレベルは解析の
//!   ジョブの引数（`analysis::plan::peaks_params(frames)`）なので、約 22 秒を超える音声では粗いレベルだけ：それを仮のレベルとして
//!   出し（`peaks.bins` は持っているレベルだけ）、部分更新の元にはせず全体を作る。ほかは全体を作る。
//! - **編集操作のあと**：表示の変わった区間を `dirty` に足す（レート・チャンネルが変われば全体。長さの変化は `PeaksPatch` が末尾を足す）。
//! - **直す**（[`Editor::advance_peaks`]。操作中は何もしない）：`PeaksPatch` を作り、R のうち表示の値で有効なチャンクはコピーせずに
//!   渡し、残りが [`PEAKS_SYNC_FRAMES`] 以下なら流して修正する。それを超える部分は、`edit_view { work: true }` のたびに
//!   [`WORK_SLICE`] まで、見えている区間に重なる窓から流す（バックグラウンド処理。別のスレッドは使わない。窓の途中でもチャンクごとに
//!   締め切りを見て止め、続きは次の区切り：[`super::slice`]。ストリーミングの読み取りはソースの LRU に入れない：`read_through`）。修正し終えたら
//!   新しい世代で公開し、それまでは前のレベルを出す（`pending`）。流せない（ソースの読みのエラー・予算の拒否）ときは組みかけを残して
//!   止め、次の区切りで続きから試す（進捗は戻らないので、読めない間は 1 チャンクも進まず、表示の情報の `work_stalled` が立つ）。
//!   warn は失敗が続く間は最初の 1 回だけ（流せたら数え直す）。
//! - **予算**：公開したレベル 2 つと組んでいるレベルの部分を、表示の値と一緒に `CacheLease::extra` で数える。

use std::sync::Arc;
use std::time::{Duration, Instant};

use kura_engine::analysis::audio::peaks::{PEAK_BINS, Peaks, PeaksParams, PeaksPatch};
use kura_engine::analysis::output::AnalysisOutput;
use kura_engine::audio::source::read_through;
use kura_engine::audio::stream::stream_windows;
use kura_engine::monitor::Ticket;
use kura_engine::render::estimate::{EstimateSpec, Source};
use kura_engine::render::region::{Area, PartialValue, Spans};
use kura_engine::value::AUDIO_CHUNK;
use kura_engine::{EngineError, Monitor};

use super::super::{Editor, State, TileError, settle};
use super::slice::{Limit, Pace, WorkProgress};
use super::{ChangedSpans, chunk_runs};
use kura_core::edit::EngineServices;

/// 編集操作の中で流して修正する、表示の外の汚れの上限（フレーム）。
pub const PEAKS_SYNC_FRAMES: u64 = 1 << 21;
/// バックグラウンド処理を 1 回の `edit_view` で進める時間。
pub const WORK_SLICE: Duration = Duration::from_millis(40);
/// 波形のレベルのタイル 1 枚のビンの数。
pub const TILE_BINS: u32 = 1_024;
/// タイルの並びの magic とバージョン。
const TILE_MAGIC: &[u8; 4] = b"kpt1";

/// 変わりうる区間（今の出力の座標）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dirty {
    All,
    Spans(Spans),
}

impl Dirty {
    fn none() -> Self {
        Self::Spans(Spans::new())
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Spans(s) if s.is_empty())
    }

    fn add(&mut self, other: &Dirty) {
        match (&mut *self, other) {
            (Self::All, _) => {}
            (_, Self::All) => *self = Self::All,
            (Self::Spans(a), Self::Spans(b)) => a.union_with(b),
        }
    }

    /// エンジンの範囲から（画像の範囲は全体）。
    pub(crate) fn of_area(a: &Area) -> Self {
        match a {
            Area::Empty => Self::none(),
            Area::Samples(s) => Self::Spans(s.clone()),
            Area::All | Area::Pixels(_) => Self::All,
        }
    }

    fn of(c: &ChangedSpans) -> Self {
        match c {
            ChangedSpans::All => Self::All,
            ChangedSpans::Spans(list) => {
                let mut s = Spans::new();
                for (a, b) in list {
                    s.push(*a, *b);
                }
                Self::Spans(s)
            }
        }
    }

    fn report(&self) -> ChangedSpans {
        match self {
            Self::All => ChangedSpans::All,
            Self::Spans(s) => ChangedSpans::Spans(s.spans().to_vec()),
        }
    }
}

/// 組んでいる途中のレベル（`target_rev` の出力のもの）。
struct Run {
    target_rev: u64,
    patch: PeaksPatch,
}

/// レベルの形（レート・チャンネル数・長さ・レベルのビン）。変わったらフロントに全体を取り直させる。
type Form = (u32, u16, u64, Vec<u32>);

fn form_of(p: &Peaks) -> Form {
    (
        p.rate,
        p.channels,
        p.frames,
        p.levels.iter().map(|l| l.bin).collect(),
    )
}

/// 波形のレベルの処理の状態（`AudioState` が持つ）。
pub(crate) struct PeaksJob {
    params: PeaksParams,
    /// 部分更新の元にできるレベル（`params` のレベルがすべてそろい、`dirty` の外は今の出力のレベルと同じ）。
    done: Option<Arc<Peaks>>,
    /// `done` から今の出力までに変わりうる区間。
    dirty: Dirty,
    /// 今の出力の (rate, channels, frames)。
    shape: Option<(u32, u16, u64)>,
    run: Option<Run>,
    /// 公開した今のレベル（レベルの世代とレベル）。修正している途中は古いレベル・仮のレベル（土台）のことがある。
    shown: Option<(u64, Arc<Peaks>)>,
    /// 次に公開するレベルの世代（セッションの中で公開のたびに増やす）。
    next_gen: u64,
    /// 前に返した世代から、公開したレベルで変わった区間（返したら空にする）。
    changed_since_reported: Dirty,
    /// 前に返したレベルの形（変わったら全体を取り直させる）。
    reported: Option<Form>,
    /// 次の表示の変わりを足さない（開いたときの最初の表示。土台からの差分は開くときに入れた）。
    skip_next: bool,
    /// バックグラウンド処理で 1 チャンクを流す時間の見積もり（区切りの中で流す数を決める。段 7）。
    pub(crate) pace: Pace,
    /// 修正できないエラーが続いている（warn は最初の 1 回だけ。流せたら戻す）。
    failing: bool,
    /// エラーの warn を出した数（テスト）。
    #[cfg(test)]
    pub(crate) warned: u32,
}

/// 表示の情報に載せる波形のレベルの状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeaksInfo {
    /// 公開した今のレベルの世代（`/edit/{s}/{rev}/peaks/{bin}/{tile}` の番号。なければ None）。文書の rev とは別の数で、
    /// セッションの中で公開のたびに増え、同じ番号のレベルの内容は変わらない。修正している途中（`pending`）は、前の文書のレベルか、
    /// 開いたときの仮のレベル（ライブラリの解析のレベル）のことがある。
    pub rev: Option<u64>,
    /// そのレベルのレート・チャンネル数・長さ。
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// そのレベルが持つレベルのビンのフレーム数（細かい順）。
    pub bins: Vec<u32>,
    /// タイル 1 枚のビンの数。
    pub tile_bins: u32,
    /// 前に返した世代のレベルから変わった区間（フレーム。この区間に掛かるタイルを取り直す）。
    pub changed: ChangedSpans,
    /// 修正している途中（古いレベル・仮のレベルを出している）。
    pub pending: bool,
}

impl PeaksJob {
    /// 土台（ライブラリのレベル。変わりうる区間つき）から始める。土台は最初の世代として公開する（`dirty` が空でなければ
    /// 修正し終えるまでの仮のレベル）。レベルがすべてそろっていない土台（長い音声のライブラリの粗いレベルだけ）は仮のレベルとして出すだけで、
    /// 部分更新の元にはしない（全体を作る）。土台がなければ全体を作る。
    pub(crate) fn new(base: Option<(Arc<Peaks>, Dirty)>) -> Self {
        let params = PeaksParams::default();
        let mut job = Self {
            params,
            done: None,
            dirty: Dirty::All,
            shape: None,
            run: None,
            shown: None,
            next_gen: 0,
            changed_since_reported: Dirty::All,
            reported: None,
            skip_next: true,
            pace: Pace::default(),
            failing: false,
            #[cfg(test)]
            warned: 0,
        };
        if let Some((peaks, dirty)) = base {
            if form_of(&peaks).3 == params.bins() {
                job.done = Some(peaks.clone());
                job.dirty = dirty;
            }
            job.publish(peaks);
        }
        job
    }

    /// 修正できないエラーを記す（warn は失敗が続く間は最初の 1 回だけ。バックグラウンドの要求のたびにログを増やさない）。
    fn note_failure(&mut self, what: &str, err: &EngineError) {
        if self.failing {
            tracing::debug!(%err, "{what}");
            return;
        }
        self.failing = true;
        #[cfg(test)]
        {
            self.warned += 1;
        }
        tracing::warn!(%err, "{what}");
    }

    /// レベルを新しい世代で今のレベルにし、その世代を返す。
    fn publish(&mut self, peaks: Arc<Peaks>) -> u64 {
        let generation = self.next_gen;
        self.next_gen = self.next_gen.saturating_add(1);
        self.shown = Some((generation, peaks));
        generation
    }

    /// 公開した今のレベル（世代とレベル。開いたときの土台を配るのに使う）。
    pub(crate) fn shown(&self) -> Option<(u64, Arc<Peaks>)> {
        self.shown.clone()
    }

    /// 修正している途中か（`dirty` が残る・組んでいる途中）。
    pub(crate) fn pending(&self) -> bool {
        !self.dirty.is_empty() || self.run.is_some()
    }

    /// 組んでいるレベルがまだ受けていないチャンクの数（テスト）。
    #[cfg(test)]
    pub(crate) fn missing_chunks(&self) -> Option<usize> {
        self.run.as_ref().map(|r| r.patch.missing().count())
    }

    /// 組んでいるレベルの持つバイト数。
    pub(crate) fn run_bytes(&self) -> u64 {
        self.run.as_ref().map_or(0, |r| r.patch.fresh_bytes())
    }

    /// 表示を描いた：今の出力の形と変わった区間を受ける。
    pub(crate) fn note(&mut self, rev: u64, shape: (u32, u16, u64), changed: &ChangedSpans) {
        let same_kind = self
            .done
            .as_ref()
            .is_none_or(|p| p.rate == shape.0 && p.channels == shape.1);
        if self.skip_next {
            self.skip_next = false;
        } else {
            self.dirty.add(&Dirty::of(changed));
        }
        if !same_kind {
            self.dirty = Dirty::All;
        }
        self.shape = Some(shape);
        if self.run.as_ref().is_some_and(|r| r.target_rev != rev) {
            self.run = None;
        }
    }

    /// 今の状態を返す形にし、返したことにする。
    pub(crate) fn report(&mut self) -> PeaksInfo {
        let pending = self.pending();
        let Some((generation, p)) = &self.shown else {
            return PeaksInfo {
                rev: None,
                rate: 0,
                channels: 0,
                frames: 0,
                bins: self.params.bins(),
                tile_bins: TILE_BINS,
                changed: ChangedSpans::All,
                pending,
            };
        };
        let form = form_of(p);
        let changed = if self.reported.as_ref() != Some(&form) {
            ChangedSpans::All
        } else {
            self.changed_since_reported.report()
        };
        self.changed_since_reported = Dirty::none();
        let bins = form.3.clone();
        self.reported = Some(form);
        PeaksInfo {
            rev: Some(*generation),
            rate: p.rate,
            channels: p.channels,
            frames: p.frames,
            bins,
            tile_bins: TILE_BINS,
            changed,
            pending,
        }
    }

    /// 組んでいるレベルが R をすべて受けていれば組み、新しい世代にして返す（配るストアへの公開は呼び出し側）。まだ受けていない・
    /// 組めなければ None。中止（新しい要求・閉じる）は組みかけを残し（次の呼び出しで組み直す）、ほかのエラーは捨てる（次の
    /// 呼び出しで最初から作り直す）。
    fn complete(&mut self, mon: &dyn Monitor) -> Option<(u64, Arc<Peaks>)> {
        let run = self.run.as_ref()?;
        if !run.patch.missing().is_empty() {
            return None;
        }
        match run.patch.assemble(mon) {
            Ok(peaks) => {
                let target = run.patch.target().clone();
                let peaks = Arc::new(peaks);
                let generation = self.finish(peaks.clone(), &target);
                Some((generation, peaks))
            }
            Err(err) if matches!(err.root(), EngineError::Canceled) => None,
            Err(err) => {
                self.note_failure("波形のレベルを作れません", &err);
                self.run = None;
                None
            }
        }
    }

    /// 組み終えたレベルを受けて新しい世代にし、その世代を返す（配るストアへの公開は呼び出し側）。変わった区間は、前に公開したレベルと
    /// 形が同じなら R、違えば全体。
    fn finish(&mut self, peaks: Arc<Peaks>, target: &kura_engine::value::ChunkSet) -> u64 {
        let frames = peaks.frames;
        let same_form = self
            .shown
            .as_ref()
            .is_some_and(|(_, p)| form_of(p) == form_of(&peaks));
        if same_form {
            let mut s = Spans::new();
            for (a, b) in chunk_runs(target, frames) {
                s.push(a, b);
            }
            self.changed_since_reported.add(&Dirty::Spans(s));
        } else {
            self.changed_since_reported = Dirty::All;
        }
        self.done = Some(peaks.clone());
        self.dirty = Dirty::none();
        self.run = None;
        self.failing = false;
        self.publish(peaks)
    }
}

/// 窓を流した結果（[`Editor::stream_peaks_window`]）。
enum WindowEnd {
    Streamed,
    /// 中止（新しい要求・閉じる）。
    Canceled,
    /// 予算が空いていない・読めない（組みかけは残し、次の区切りで続きから試す）。
    Blocked,
}

/// 窓を、見えている区間に重なるものから順に並べる（重ならないものは先頭から）。
fn order_windows(windows: Vec<(u64, u64)>, visible: Option<(u64, u64)>) -> Vec<(u64, u64)> {
    let Some((va, vb)) = visible else {
        return windows;
    };
    let (mut near, mut far): (Vec<_>, Vec<_>) =
        windows.into_iter().partition(|(a, b)| *a < vb && va < *b);
    near.append(&mut far);
    near
}

impl Editor {
    /// 波形のレベルを修正する（モジュールの説明）。`value` は公開した今の表示の値、`drawn` はその表示で描いた範囲（ここに掛かる有効な
    /// チャンクだけを値から渡す。遅延の入力のチャンクを読み回さないため）。`limit` はバックグラウンド処理の区切り（`work` の要求だけ。
    /// 呼び出し側が決め、残りで長い音声の計測を進める。窓の途中でもチャンクごとに見て止める：[`super::slice`]）。中止（新しい
    /// 要求）は途中で止め、組み立てたものは残す。進捗は `progress` に足す。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn advance_peaks(
        &self,
        st: &mut State,
        rev: u64,
        value: &PartialValue,
        drawn: &Area,
        vp: &super::AudioViewport,
        limit: Option<&mut Limit>,
        progress: &mut WorkProgress,
        ticket: &Ticket,
    ) {
        let Some(shape) = st.audio.as_ref().and_then(|a| a.peaks.shape) else {
            return;
        };
        if vp.interacting {
            return;
        }
        let Some(audio) = st.audio.as_mut() else {
            return;
        };
        let job = &mut audio.peaks;
        if job.run.is_none() {
            if job.dirty.is_empty() {
                return;
            }
            let (rate, channels, frames) = shape;
            let patch = match (&job.done, &job.dirty) {
                (Some(old), Dirty::Spans(spans))
                    if old.rate == rate && old.channels == channels =>
                {
                    PeaksPatch::new(old.clone(), job.params, frames, spans)
                }
                _ => PeaksPatch::fresh(job.params, rate, channels, frames),
            };
            job.run = Some(Run {
                target_rev: rev,
                patch,
            });
        }
        let Some(run) = job.run.as_mut() else {
            return;
        };
        // 表示で描いた範囲の有効なチャンクはコピーせずに渡す
        if let Some(valid) = value.audio_valid() {
            let channels = usize::from(shape.1);
            let frames = usize::try_from(shape.2).unwrap_or(usize::MAX);
            let drawn = kura_engine::render::audio::chunks_covering(drawn, frames);
            for k in run
                .patch
                .missing()
                .iter()
                .filter(|k| valid.contains(*k) && drawn.contains(*k))
            {
                let data: Result<Vec<_>, EngineError> =
                    (0..channels).map(|ch| value.audio_chunk(ch, k)).collect();
                let fed = data.and_then(|d| {
                    let views: Vec<&[f32]> = d.iter().map(|c| &**c).collect();
                    run.patch.feed_chunk(k, &views)
                });
                match fed {
                    Ok(()) => progress.moved += 1,
                    Err(err) => {
                        job.note_failure("波形のレベルに表示の値を渡せません", &err);
                        job.run = None;
                        // 組みかけを捨てたので、ここまでの進捗は残らない
                        *progress = WorkProgress {
                            moved: 0,
                            blocked: true,
                        };
                        return;
                    }
                }
            }
        }
        let remaining = run.patch.missing().count() as u64 * AUDIO_CHUNK as u64;
        // バックグラウンド処理の区切りなら、その中だけ流す（残りが少なくても区切りを守る）。編集操作の中では、修正できる量なら区切らずに流し、
        // 超える部分はバックグラウンド処理に回す
        let mut limit = match limit {
            Some(l) => Some(l),
            None if remaining <= PEAKS_SYNC_FRAMES => None,
            None => return,
        };
        let windows = order_windows(
            stream_windows(run.patch.frames(), Some(&run.patch.missing_spans())),
            vp.visible,
        );
        let plan = st.plan.clone();
        let output = st.output;
        let c = AUDIO_CHUNK as u64;
        'windows: for (a, b) in windows {
            let mut at = a;
            while at < b {
                // 窓の途中でも、締め切りまでに流せるチャンクの数だけにする（続きは次の区切り）
                let max = (b - at).div_ceil(c);
                let n = match limit.as_deref_mut() {
                    Some(l) => {
                        let pace = st.audio.as_ref().map(|a| a.peaks.pace).unwrap_or_default();
                        l.grant(&pace, max)
                    }
                    None => max,
                };
                if n == 0 {
                    break 'windows;
                }
                let end = at.saturating_add(n * c).min(b);
                let started = Instant::now();
                match self.stream_peaks_window(st, &plan, output, Spans::one(at, end), ticket) {
                    WindowEnd::Streamed => progress.moved += n,
                    WindowEnd::Canceled => return,
                    WindowEnd::Blocked => {
                        progress.blocked = true;
                        return;
                    }
                }
                if let Some(a) = st.audio.as_mut() {
                    a.peaks.pace.note(n, started.elapsed());
                }
                if ticket.canceled() {
                    return;
                }
                at = end;
            }
        }
        let Some(audio) = st.audio.as_mut() else {
            return;
        };
        match audio.peaks.complete(ticket) {
            Some((generation, peaks)) => self.publish_peaks(generation, peaks),
            // 組めずに組みかけを捨てた：ここまでの進捗は残らない
            None if audio.peaks.run.is_none() => {
                *progress = WorkProgress {
                    moved: 0,
                    blocked: true,
                };
            }
            None => {}
        }
    }

    /// 波形のレベルの窓（区間 `spans`）を 1 つ流す（区間だけの見積もりで確保してから。空いていなければあとにする）。止めるとき
    /// （予算が空いていない・読めない・中止）は組みかけを残し、次の区切りで続きから試す（流せなかった窓は受けていない。
    /// `stream_audio` は窓を描き終えてから受け手に渡す）。
    fn stream_peaks_window(
        &self,
        st: &mut State,
        plan: &kura_engine::Plan,
        output: kura_engine::doc::OutputId,
        spans: Spans,
        ticket: &Ticket,
    ) -> WindowEnd {
        let spec = EstimateSpec::new(0)
            .all_inputs(plan, Source::Held)
            .area(output, Area::samples(spans.clone()));
        if let Err(err) =
            self.runtime
                .admit_preview(plan, spec, &st.inputs, &mut st.cache, &mut st.lease)
        {
            tracing::debug!(%err, "波形のレベルを修正する予算が空いていないので、あとにします");
            settle(st);
            return WindowEnd::Blocked;
        }
        let Some(run) = st.audio.as_mut().and_then(|a| a.peaks.run.as_mut()) else {
            settle(st);
            return WindowEnd::Canceled;
        };
        let (inputs, cache) = (&st.inputs, &mut st.cache);
        // ストリーミングで読む読みはソースの LRU に入れない（見えている区間のチャンクを追い出さない。段 7）
        let r = self.runtime.preview(|e| {
            read_through(|| {
                e.stream_audio(
                    plan,
                    inputs,
                    cache,
                    output,
                    Some(&spans),
                    &mut run.patch.partial(),
                    ticket,
                )
            })
        });
        settle(st);
        match r {
            Ok(_) => {
                if let Some(a) = st.audio.as_mut() {
                    a.peaks.failing = false;
                }
                WindowEnd::Streamed
            }
            Err(err) if matches!(err.root(), EngineError::Canceled) => WindowEnd::Canceled,
            Err(err) => {
                if let Some(a) = st.audio.as_mut() {
                    a.peaks
                        .note_failure("波形のレベルを修正できません（あとでやり直します）", &err);
                }
                WindowEnd::Blocked
            }
        }
    }
}

/// ライブラリの解析のジョブが長さ `frames` の音声に書くレベルの引数（`analysis::plan::peaks_params`。約 22 秒（256 × 4,096
/// フレーム）を超えると、細かいレベルを書かない）。
fn library_params(frames: u64) -> Option<PeaksParams> {
    serde_json::from_value(kura_core::analysis::plan::peaks_params(frames)).ok()
}

/// ライブラリの解析のレベルのファイルを土台として読む。レベルの並びがエディタのレベル（`PeaksParams::default()`）か、解析のジョブが
/// その長さに書くレベル（[`library_params`]。既定のレベルの列の後ろ寄りの一部）で、入力の形と同じときだけ。ほかは None。
pub(crate) fn read_base(
    path: &std::path::Path,
    rate: u32,
    channels: u16,
    frames: u64,
) -> Option<Arc<Peaks>> {
    let bytes = std::fs::read(path).ok()?;
    let p = Peaks::from_canonical(&bytes).ok()?;
    let bins: Vec<u32> = p.levels.iter().map(|l| l.bin).collect();
    let known = bins == PeaksParams::default().bins()
        || library_params(frames).is_some_and(|l| bins == l.bins());
    (known && p.rate == rate && p.channels == channels && p.frames == frames).then(|| Arc::new(p))
}

/// 波形のレベルのタイルの並び（リトルエンディアン。`crates/kura-core/tests/vectors/edit/peaks_tile.json` が正）：
/// `"kpt1"`・u16 チャンネル数・u16 0・u32 bin・u32 tile・u32 count・u32 0・u64 frames・count × C × [min i16, max i16]。
/// レベル `bin` がない・タイルが範囲の外なら None。
pub fn tile_bytes(p: &Peaks, bin: u32, tile: u32) -> Option<Vec<u8>> {
    let level = p.levels.iter().find(|l| l.bin == bin)?;
    let c = usize::from(p.channels);
    let n = level.data.len() / (2 * c.max(1));
    let first = (tile as usize).checked_mul(TILE_BINS as usize)?;
    if first >= n {
        return None;
    }
    let count = (n - first).min(TILE_BINS as usize);
    let mut out = Vec::with_capacity(32 + count * c * 4);
    out.extend_from_slice(TILE_MAGIC);
    out.extend_from_slice(&p.channels.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&bin.to_le_bytes());
    out.extend_from_slice(&tile.to_le_bytes());
    out.extend_from_slice(&(count as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&p.frames.to_le_bytes());
    for v in level.data.get(first * c * 2..(first + count) * c * 2)? {
        out.extend_from_slice(&v.to_le_bytes());
    }
    Some(out)
}

/// `/edit/{s}/{世代}/peaks/{bin}/{tile}` の内容（モジュールの説明。公開した今か直前の世代のレベルだけ。ロックを待たない）。
pub fn serve_peaks(
    engine: &EngineServices,
    session: &str,
    generation: u64,
    bin: u32,
    tile: u32,
) -> Result<Vec<u8>, TileError> {
    let editor = super::super::editor_for(engine, session)
        .ok_or_else(|| TileError::NotFound(format!("エディタ {session}")))?;
    let peaks = editor
        .published_peaks(generation)
        .ok_or_else(|| TileError::NotFound(format!("世代 {generation} の波形のレベル")))?;
    if !PEAK_BINS.contains(&bin) {
        return Err(TileError::NotFound(format!("レベル {bin}")));
    }
    tile_bytes(&peaks, bin, tile)
        .ok_or_else(|| TileError::NotFound(format!("レベル {bin} のタイル {tile}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kura_engine::analysis::audio::peaks::PeakLevel;

    fn small() -> Peaks {
        Peaks {
            rate: 8_000,
            channels: 2,
            frames: 600,
            levels: vec![
                PeakLevel {
                    bin: 256,
                    data: vec![-3, 4, -1, 2, -5, 6, 0, 0, -7, 8, -9, 10],
                },
                PeakLevel {
                    bin: 1_024,
                    data: vec![-7, 8, -9, 10],
                },
            ],
        }
    }

    /// タイルの並びは共有のベクタ（`tests/vectors/edit/peaks_tile.json`）と同じ。範囲の外・ないレベルは None。
    #[test]
    fn tiles_match_the_shared_vector() {
        let raw = include_str!("../../../kura-core/tests/vectors/edit/peaks_tile.json");
        let v: serde_json::Value = serde_json::from_str(raw).unwrap();
        let p = &v["peaks"];
        let peaks = Peaks {
            rate: p["rate"].as_u64().unwrap() as u32,
            channels: p["channels"].as_u64().unwrap() as u16,
            frames: p["frames"].as_u64().unwrap(),
            levels: p["levels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| PeakLevel {
                    bin: l["bin"].as_u64().unwrap() as u32,
                    data: l["data"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|x| x.as_i64().unwrap() as i16)
                        .collect(),
                })
                .collect(),
        };
        assert_eq!(peaks, small(), "ベクタのレベル");
        for t in v["tiles"].as_array().unwrap() {
            let bin = t["bin"].as_u64().unwrap() as u32;
            let tile = t["tile"].as_u64().unwrap() as u32;
            let got = tile_bytes(&peaks, bin, tile).map(|b| kura_core::library::hex(&b));
            assert_eq!(got.as_deref(), t["hex"].as_str(), "{bin}/{tile}");
        }
    }

    #[test]
    fn tiles_split_the_level_by_1024_bins() {
        let n = 2_500usize;
        let p = Peaks {
            rate: 8_000,
            channels: 1,
            frames: (n * 256) as u64,
            levels: vec![PeakLevel {
                bin: 256,
                data: (0..n)
                    .flat_map(|i| [-(i as i16 % 100), i as i16 % 100])
                    .collect(),
            }],
        };
        let counts: Vec<u32> = (0..3)
            .map(|t| {
                let b = tile_bytes(&p, 256, t).unwrap();
                u32::from_le_bytes(b[16..20].try_into().unwrap())
            })
            .collect();
        assert_eq!(counts, vec![1_024, 1_024, 452]);
        assert!(tile_bytes(&p, 256, 3).is_none());
        assert!(tile_bytes(&p, 1_024, 0).is_none());
        let b = tile_bytes(&p, 256, 2).unwrap();
        assert_eq!(b.len(), 32 + 452 * 4);
        assert_eq!(
            &b[32..36],
            &[(-48i16).to_le_bytes(), 48i16.to_le_bytes()].concat()[..]
        );
    }

    #[test]
    fn windows_near_the_visible_span_come_first() {
        let w = vec![(0, 10), (10, 20), (20, 30)];
        assert_eq!(order_windows(w.clone(), None), w);
        assert_eq!(
            order_windows(w, Some((15, 25))),
            vec![(10, 20), (20, 30), (0, 10)]
        );
    }

    /// 組み立て（assemble）が中止（新しい要求に取って代わられた）で止まっても、受けたチャンク（組みかけ）は残し、次の
    /// 呼び出しで組み直して新しい世代で出す。
    #[test]
    fn canceled_assembly_keeps_the_run() {
        let c = AUDIO_CHUNK as u64;
        let frames = 2 * c + 5;
        let data: Vec<f32> = (0..frames)
            .map(|i| (i % 200) as f32 / 100.0 - 1.0)
            .collect();
        let mut job = PeaksJob::new(None);
        let mut patch = PeaksPatch::fresh(PeaksParams::default(), 8_000, 1, frames);
        for k in patch.missing().iter() {
            let a = k * AUDIO_CHUNK;
            let b = (a + AUDIO_CHUNK).min(data.len());
            patch.feed_chunk(k, &[&data[a..b]]).unwrap();
        }
        job.run = Some(Run {
            target_rev: 0,
            patch,
        });
        let canceled = kura_engine::monitor::CancelFlag::default();
        canceled.cancel();
        assert!(job.complete(&canceled).is_none());
        assert!(job.run.is_some(), "中止では組みかけを残す");
        assert!(job.pending());
        let (generation, peaks) = job.complete(&kura_engine::NoMonitor).unwrap();
        assert!(job.run.is_none());
        assert!(!job.pending());
        assert_eq!(job.shown().map(|(g, _)| g), Some(generation));
        assert_eq!(peaks.frames, frames);
        assert_eq!(peaks.levels.len(), PEAK_BINS.len());
    }

    #[test]
    fn dirty_accumulates() {
        let mut d = Dirty::none();
        assert!(d.is_empty());
        d.add(&Dirty::of(&ChangedSpans::Spans(vec![(0, 5)])));
        d.add(&Dirty::of(&ChangedSpans::Spans(vec![(3, 9)])));
        assert_eq!(d.report(), ChangedSpans::Spans(vec![(0, 9)]));
        d.add(&Dirty::All);
        assert_eq!(d.report(), ChangedSpans::All);
        d.add(&Dirty::none());
        assert_eq!(d, Dirty::All);
    }
}
