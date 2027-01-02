//! 一括加工ジョブ（[`super::batch`]）の純粋状態機械・段階的判断ロジック（ADR-305）。
//!
//! DB・FS・スレッド・時刻などの副作用を一切持たず、以下を単一の決定論的ソースとして定義する：
//! - 要求正規化（重複排除・別名テンプレート NFC/空白検査・入力バージョン選択）と
//!   トランザクション内行投入計画（`with_open_item` + `enqueue_then` の内側で評価）
//! - 短絡読み取り順を厳守する段階的遅延スキップ評価（`Gone -> Trashed -> Kind -> Open -> SavePending -> Draft`）
//!   および元に戻す一括のバージョン一致判定（`Gone` / `Changed`）
//! - 粘着停止優先順位 FSM（`Cancel > Pause > Yield`）と条件付きキャンセル行動（`WHERE state = 'pending'`）
//! - ワーカー配分・バッチコミット区切り・ドレイン判定（`process` ループ）
//! - 競合リトライ（`attempt == 0` 1 回のみ）・`BindError` 分類・別名フォールバック形式・別名命名・集計・後続ジョブ選定

use std::collections::BTreeSet;
use std::time::Duration;

use kura_engine::recipe::BindError;
use serde_json::json;

use super::batch::{BatchMode, GROUP_ITEMS, GROUP_TIME, NAME_PLACEHOLDER};
use super::from_engine;
use crate::import::MediaKind;
use crate::jobs::{Control, JobKind, JobState};
use crate::text::nfc;
use crate::{CoreError, Result};

/// ジョブ入力バージョン（v1 既存互換 / v2 ML・事前解析拡張）。
pub(crate) const PLAN_INPUT_V1: u32 = 1;
pub(crate) const PLAN_INPUT_V2: u32 = 2;

/// 対応するジョブ入力バージョンか。
pub(crate) const fn is_supported_input_version(v: u32) -> bool {
    v == PLAN_INPUT_V1 || v == PLAN_INPUT_V2
}

/// 選択順を保ったまま重複 ID を排除する（先出優先）。
pub(crate) fn dedup_item_ids(items: &[i64]) -> Vec<i64> {
    let mut seen = BTreeSet::new();
    items
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .collect()
}

/// 正規化済みの投入要求モード。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NormalizedBatchMode {
    Overwrite,
    SaveAs { name: String },
}

/// 正規化済みの一括加工投入要求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NormalizedBatchRequest {
    pub(crate) items: Vec<i64>,
    pub(crate) mode: NormalizedBatchMode,
    pub(crate) input_v: u32,
}

/// 一括加工要求を副作用ゼロで正規化・検証する。
pub(crate) fn normalize_batch_request(
    items: &[i64],
    mode: &BatchMode,
    recipe_is_v2: bool,
) -> Result<NormalizedBatchRequest> {
    let mode = match mode {
        BatchMode::Overwrite => NormalizedBatchMode::Overwrite,
        BatchMode::SaveAs { name } => {
            let trimmed = nfc(name.trim());
            if trimmed.is_empty() {
                return Err(CoreError::Invalid("別名の名前の型が空です".into()));
            }
            NormalizedBatchMode::SaveAs { name: trimmed }
        }
    };
    let deduped = dedup_item_ids(items);
    if deduped.is_empty() {
        return Err(CoreError::Invalid("適用するアイテムがありません".into()));
    }
    let input_v = if recipe_is_v2 {
        PLAN_INPUT_V2
    } else {
        PLAN_INPUT_V1
    };
    Ok(NormalizedBatchRequest {
        items: deduped,
        mode,
        input_v,
    })
}

/// 投入トランザクション内で `batch_items` へ挿入する 1 行の初期状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnqueueRowState {
    Pending,
    SkippedOpen {
        code: &'static str,
        message: &'static str,
    },
}

/// 投入トランザクション内で挿入する 1 行の計画（`with_open_item` + `enqueue_then` の内側で評価する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlannedEnqueueRow {
    pub(crate) ord: i64,
    pub(crate) item_id: i64,
    pub(crate) state: EnqueueRowState,
}

/// 実在確認済みターゲット列と、ロック下で取得した `open_item` から `batch_items` 挿入行計画を作る。
pub(crate) fn plan_enqueue_rows(
    existing_targets: &[i64],
    open_item: Option<i64>,
) -> Vec<PlannedEnqueueRow> {
    existing_targets
        .iter()
        .enumerate()
        .map(|(idx, &item_id)| {
            let state = if open_item == Some(item_id) {
                EnqueueRowState::SkippedOpen {
                    code: "Open",
                    message: "エディタで開いているのでスキップしました",
                }
            } else {
                EnqueueRowState::Pending
            };
            PlannedEnqueueRow {
                ord: idx as i64,
                item_id,
                state,
            }
        })
        .collect()
}

// ===== 段階的遅延スキップ判定・Undo バージョン検証 =====

/// モード別のスキップ方針。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BatchSkipPolicy {
    pub(crate) skip_open: bool,
    pub(crate) skip_drafts: bool,
}

impl BatchSkipPolicy {
    pub(crate) const fn new(skip_open: bool, skip_drafts: bool) -> Self {
        Self {
            skip_open,
            skip_drafts,
        }
    }

    pub(crate) const fn for_overwrite(include_drafts: bool) -> Self {
        Self {
            skip_open: true,
            skip_drafts: !include_drafts,
        }
    }

    pub(crate) const fn for_save_as() -> Self {
        Self {
            skip_open: true,
            skip_drafts: false,
        }
    }

    /// N → 1 統合は元を変更せず読むだけのため `open=false, drafts=false`（ADR-198）。
    pub(crate) const fn for_merge() -> Self {
        Self {
            skip_open: false,
            skip_drafts: false,
        }
    }

    /// 元に戻す一括は下書きの土台を通知なしに古くしないため常に `drafts=true`。
    pub(crate) const fn for_undo() -> Self {
        Self {
            skip_open: true,
            skip_drafts: true,
        }
    }
}

/// スキップ判定に必要なヘッド属性の最小射影。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SkipHeadFacts {
    pub(crate) trashed: bool,
    pub(crate) kind: MediaKind,
}

/// 行単位のスキップ／失敗理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowReason {
    pub(crate) state: &'static str,
    pub(crate) code: String,
    pub(crate) message: String,
}

impl RowReason {
    pub(crate) fn skipped(code: &str, message: String) -> Self {
        Self {
            state: "skipped",
            code: code.to_string(),
            message,
        }
    }

    pub(crate) fn failed(e: &CoreError) -> Self {
        Self {
            state: "failed",
            code: e.code().to_string(),
            message: e.to_string(),
        }
    }
}

/// 段階的遅延スキップ評価の判定結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StagedSkipDecision<H> {
    Proceed(H),
    Reject(RowReason),
}

/// 厳密な短絡読み取り順（`head -> trashed -> kind -> open -> pending_edit_job -> draft`）で
/// 1 件の適用可否を遅延評価する。前段で棄却したときは後段のクロージャを一切呼ばない。
pub(crate) fn evaluate_skip_staged<H, FHead, FFacts, FOpen, FPending, FDraft>(
    policy: BatchSkipPolicy,
    load_head: FHead,
    extract_facts: FFacts,
    is_open: FOpen,
    has_pending_edit: FPending,
    has_draft: FDraft,
) -> StagedSkipDecision<H>
where
    FHead: FnOnce() -> Result<Option<H>>,
    FFacts: FnOnce(&H) -> SkipHeadFacts,
    FOpen: FnOnce() -> bool,
    FPending: FnOnce() -> Result<bool>,
    FDraft: FnOnce() -> Result<bool>,
{
    let head = match load_head() {
        Ok(Some(h)) => h,
        Ok(None) => {
            return StagedSkipDecision::Reject(RowReason::skipped(
                "Gone",
                "アイテムがありません".into(),
            ));
        }
        Err(e) => return StagedSkipDecision::Reject(RowReason::failed(&e)),
    };
    let facts = extract_facts(&head);
    if facts.trashed {
        return StagedSkipDecision::Reject(RowReason::skipped(
            "Trashed",
            "ゴミ箱にあるのでスキップしました".into(),
        ));
    }
    if !matches!(facts.kind, MediaKind::Image | MediaKind::Audio) {
        return StagedSkipDecision::Reject(RowReason::skipped(
            "Kind",
            format!(
                "{} には適用できません（画像と音声だけ）",
                facts.kind.as_str()
            ),
        ));
    }
    if policy.skip_open && is_open() {
        return StagedSkipDecision::Reject(RowReason::skipped(
            "Open",
            "エディタで開いているのでスキップしました".into(),
        ));
    }
    match has_pending_edit() {
        Ok(true) => {
            return StagedSkipDecision::Reject(RowReason::skipped(
                "SavePending",
                "前の保存が終わっていないのでスキップしました".into(),
            ));
        }
        Ok(false) => {}
        Err(e) => return StagedSkipDecision::Reject(RowReason::failed(&e)),
    }
    if policy.skip_drafts {
        match has_draft() {
            Ok(true) => {
                return StagedSkipDecision::Reject(RowReason::skipped(
                    "Draft",
                    "保存していない下書きがあるのでスキップしました".into(),
                ));
            }
            Ok(false) => {}
            Err(e) => return StagedSkipDecision::Reject(RowReason::failed(&e)),
        }
    }
    StagedSkipDecision::Proceed(head)
}

/// 元に戻す一括のバージョン一致判定結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UndoVersionTarget {
    pub(crate) at: i64,
    pub(crate) before: Option<i64>,
}

/// 元の一括行 `(at, before)` と現在の `head_version` を突き合わせて `Gone` / `Changed` を判定する。
pub(crate) fn evaluate_undo_version_match(
    head_version: i64,
    orig_row: Option<(i64, Option<i64>)>,
) -> std::result::Result<UndoVersionTarget, RowReason> {
    let Some((at, before)) = orig_row else {
        return Err(RowReason::skipped(
            "Gone",
            "元の一括処理で追加したバージョンがありません".into(),
        ));
    };
    if head_version != at {
        return Err(RowReason::skipped(
            "Changed",
            format!(
                "一括処理のあとに変わったのでスキップしました（一括処理のバージョン {at}、今はバージョン {head_version}）"
            ),
        ));
    }
    Ok(UndoVersionTarget { at, before })
}

// ===== 粘着停止優先順位 FSM（Cancel > Pause > Yield）とイベントループ判定 =====

/// 一括ジョブの停止種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BatchStop {
    Finished,
    Paused,
    Yield,
    Canceled,
}

/// 停止遷移に伴う条件付きキャンセル副作用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelAction {
    None,
    /// `stop` が初めて `Canceled` に遷移した瞬間のみ：`ready` を破棄し `WHERE state = 'pending'` の行だけ `canceled` にする。
    CancelPendingRowsAndDropReady,
}

/// 停止観測の純粋遷移結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StopTransition {
    pub(crate) next: Option<BatchStop>,
    pub(crate) cancel_action: CancelAction,
    pub(crate) set_yielding: bool,
}

/// 止める指示を粘着優先順位 `Cancel > Pause > Yield` で合成する（ADR-194）。
/// `should_yield` クロージャは `control == Continue` かつ `prev.is_none()` のときのみ遅延評価される。
pub(crate) fn observe_stop(
    control: Control,
    should_yield: impl FnOnce() -> bool,
    prev: Option<BatchStop>,
) -> StopTransition {
    let next = match control {
        Control::Cancel => Some(BatchStop::Canceled),
        _ if prev == Some(BatchStop::Canceled) => prev,
        Control::Pause => Some(BatchStop::Paused),
        Control::Continue => match prev {
            Some(s) => Some(s),
            None if should_yield() => Some(BatchStop::Yield),
            None => None,
        },
    };
    let cancel_action = if next == Some(BatchStop::Canceled) && prev != Some(BatchStop::Canceled) {
        CancelAction::CancelPendingRowsAndDropReady
    } else {
        CancelAction::None
    };
    StopTransition {
        next,
        cancel_action,
        set_yielding: next == Some(BatchStop::Yield),
    }
}

/// `process` ループ配分後の行動判定入力（実測の `in_flight`・`queue_len`・最新 `group_elapsed` を渡す）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ProcessActionInput {
    pub(crate) stop: Option<BatchStop>,
    pub(crate) in_flight: usize,
    pub(crate) queue_len: usize,
    pub(crate) ready_len: usize,
    pub(crate) group_elapsed: Option<Duration>,
}

/// `process` ループ 1 ティックの次行動。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProcessAction {
    FlushCommitGroup,
    ExitLoop(BatchStop),
    PollWorker,
}

/// ワーカーへの新規配分件数を決定する（`max_workers` は最低 1 にクランプ）。
pub(crate) fn plan_dispatch_count(
    stop: Option<BatchStop>,
    max_workers: usize,
    in_flight: usize,
    queue_len: usize,
) -> usize {
    if stop.is_none() {
        max_workers.max(1).saturating_sub(in_flight).min(queue_len)
    } else {
        0
    }
}

/// 配分実行後の実状態からコミット区切り・終了ドレイン・待機行動を決定する。
///
/// 活性不変条件: `ExitLoop` でも `FlushCommitGroup` でもない `PollWorker` を返すのは、
/// 処理中ワーカーが存在する（`in_flight > 0`）か、未配分残があり通常継続中のときだけ。
pub(crate) fn plan_process_action(input: ProcessActionInput) -> ProcessAction {
    let canceled = input.stop == Some(BatchStop::Canceled);
    let drained = input.in_flight == 0 && (input.queue_len == 0 || input.stop.is_some());
    let due = !canceled
        && input.ready_len > 0
        && (input.ready_len >= GROUP_ITEMS
            || input.group_elapsed.is_some_and(|d| d >= GROUP_TIME)
            || drained
            || matches!(input.stop, Some(BatchStop::Paused | BatchStop::Yield)));
    if due {
        ProcessAction::FlushCommitGroup
    } else if drained && (input.ready_len == 0 || canceled) {
        ProcessAction::ExitLoop(input.stop.unwrap_or(BatchStop::Finished))
    } else {
        ProcessAction::PollWorker
    }
}

/// 1 件のエラーに対する次行動（リトライ・スキップ・失敗）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RowErrorDecision {
    Retry { next_attempt: u8 },
    Finish(RowReason),
}

/// 準備フェーズ（`try_prepare`）の `Saver::prepare_graph` 失敗を分類する。
pub(crate) fn decide_prepare_error(err: &CoreError, attempt: u8) -> RowErrorDecision {
    match err {
        CoreError::Unwritable(why) => {
            RowErrorDecision::Finish(RowReason::skipped("FormatUnavailable", why.clone()))
        }
        CoreError::Conflict(_) if attempt == 0 => RowErrorDecision::Retry { next_attempt: 1 },
        CoreError::Conflict(_) => {
            RowErrorDecision::Finish(RowReason::skipped("Conflict", err.to_string()))
        }
        CoreError::Unfit(_) => {
            RowErrorDecision::Finish(RowReason::skipped("NotApplicable", err.to_string()))
        }
        _ => RowErrorDecision::Finish(RowReason::failed(err)),
    }
}

/// コミットフェーズ（`commit_group`）の `Saver::commit` 失敗を分類する。
pub(crate) fn decide_commit_error(err: &CoreError, attempt: u8) -> RowErrorDecision {
    match err {
        CoreError::Conflict(_) if attempt == 0 => RowErrorDecision::Retry { next_attempt: 1 },
        CoreError::Conflict(_) => {
            RowErrorDecision::Finish(RowReason::skipped("Conflict", err.to_string()))
        }
        _ => RowErrorDecision::Finish(RowReason::failed(err)),
    }
}

/// 元に戻す一括（`prepare_undo`）のエラーを分類する。
pub(crate) fn decide_undo_error(err: &CoreError, attempt: u8) -> RowErrorDecision {
    decide_commit_error(err, attempt)
}

/// 結び付けエラー（`BindError`）を `skipped(NotApplicable)` または `failed` へ分類する。
pub(crate) fn decide_bind_failure(err: BindError) -> RowReason {
    match err {
        BindError::Recipe(e) => RowReason::failed(&from_engine("レシピを適用できません", e)),
        BindError::Kind => RowReason::failed(&CoreError::Invalid(err.to_string())),
        other => RowReason::skipped("NotApplicable", other.to_string()),
    }
}

/// ライター不在（`CoreError::Unwritable`）時の代替出力形式候補を返す（上書きは空、ADR-190 (6)）。
pub(crate) const fn decide_unwritable_fallbacks(
    overwrite: bool,
    kind: MediaKind,
) -> &'static [&'static str] {
    if overwrite {
        return &[];
    }
    match kind {
        MediaKind::Audio => &["ogg", "wav"],
        _ => &["png"],
    }
}

/// 別名保存時の `(表示名, 語幹)` を決める（NFC・空白トリム・空フォールバック・`/`/`\0` 置換）。
pub(crate) fn plan_save_as_names(template: &str, title: &str) -> (String, String) {
    let name = nfc(template.replace(NAME_PLACEHOLDER, title).trim());
    let name = if name.is_empty() {
        "コピー".to_string()
    } else {
        name
    };
    let stem = name.replace(['/', '\0'], "_");
    (name, stem)
}

/// ジョブ状態が終了状態（`Done` / `Failed` / `Canceled`）か。
pub(crate) const fn is_terminal_job_state(state: JobState) -> bool {
    matches!(
        state,
        JobState::Done | JobState::Failed | JobState::Canceled
    )
}

/// 元に戻す一括の投入前整合チェック（元一括が未終了なら先行 undo 走査を短絡して即時 `Busy` を返す）。
pub(crate) fn check_undo_enqueue_preconditions<F>(
    source_state: Option<JobState>,
    load_earlier_undo_states: F,
) -> Result<()>
where
    F: FnOnce() -> Result<Vec<JobState>>,
{
    if !source_state.is_some_and(is_terminal_job_state) {
        return Err(CoreError::Busy(
            "一括が終わってから元に戻せます（一時停止中なら中止してから）".into(),
        ));
    }
    let earlier_undo_states = load_earlier_undo_states()?;
    if earlier_undo_states
        .iter()
        .any(|&s| !is_terminal_job_state(s))
    {
        return Err(CoreError::Busy(
            "この一括処理を元に戻す処理が、まだ終わっていません".into(),
        ));
    }
    Ok(())
}

/// 失敗・中止した一括の再実行（`job_retry`）前整合チェック（ADR-196。元一括未終了時は後続走査を短絡）。
pub(crate) fn check_batch_retry_preconditions<F>(
    is_undo: bool,
    source_state: Option<JobState>,
    load_related_undo_states: F,
) -> Result<()>
where
    F: FnOnce() -> Result<Vec<JobState>>,
{
    if is_undo {
        if !source_state.is_some_and(is_terminal_job_state) {
            return Err(CoreError::Busy(
                "元の一括が終わってから、元に戻す一括をやり直せます".into(),
            ));
        }
        let related_undo_states = load_related_undo_states()?;
        if related_undo_states
            .iter()
            .any(|&s| !is_terminal_job_state(s))
        {
            return Err(CoreError::Busy(
                "同じ一括処理を元に戻すほかの処理が、まだ終わっていません".into(),
            ));
        }
    } else {
        let related_undo_states = load_related_undo_states()?;
        if related_undo_states
            .iter()
            .any(|&s| !is_terminal_job_state(s))
        {
            return Err(CoreError::Busy(
                "この一括処理を元に戻す処理が終わってから、やり直せます".into(),
            ));
        }
    }
    Ok(())
}

/// 状態別集計行から固定 7 状態の JSON サマリを組み立てる。
pub(crate) fn build_summary_json(rows: &[(String, i64)]) -> serde_json::Value {
    let mut counts = serde_json::Map::new();
    for state in [
        "saved",
        "unchanged",
        "existing",
        "skipped",
        "failed",
        "canceled",
        "pending",
    ] {
        let n = rows.iter().find(|(s, _)| s == state).map_or(0, |(_, n)| *n);
        counts.insert(state.to_string(), json!(n));
    }
    json!({ "v": 1, "counts": counts })
}

/// 保存されたメディア種別群から後続ジョブ種別を決定論的順で選定する。
pub(crate) fn decide_follow_up_jobs(kinds: &[MediaKind]) -> Vec<JobKind> {
    if kinds.is_empty() {
        return Vec::new();
    }
    let mut follow = vec![JobKind::Thumbnail];
    if kinds
        .iter()
        .any(|k| matches!(k, MediaKind::Image | MediaKind::Audio))
    {
        follow.push(JobKind::Analyze);
    }
    if kinds.iter().any(|k| k.needs_proxy()) {
        follow.push(JobKind::Proxy);
    }
    follow
}
