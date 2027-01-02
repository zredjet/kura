//! `sync_apply` の公開型・入力エンベロープ・結果集計・親ディレクトリ同一性エラー変換。

use kura_fs_os::dirfd::ParentIdentityCheck;
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::jobs::JobId;
use crate::library::parse_hex32;

/// 1 回の再同期要求で受け付ける最大ターゲット数。
pub const MAX_SYNC_APPLY_TARGETS: usize = 4_096;

/// 再同期用一時ファイルの接頭辞・接尾辞（ドット始まりのため `walk.rs`・Godot・Unity が無視する）。
pub const SYNC_TEMP_PREFIX: &str = ".kura-sync-";
pub const SYNC_TEMP_SUFFIX: &str = ".part";
pub(super) const MAX_TEMP_NAME_LEN: usize = 128;

/// 対象 1 件に対する再同期書き込みポリシー（上書きと再作成を型で分離）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SyncTargetPolicy {
    /// ディスク上の既存ファイルが `expected_disk_hash`（小文字 16 進 64 桁）と一致する場合のみ原子置換する。
    ExpectedHash {
        #[serde(rename = "expectedDiskHash")]
        expected_disk_hash: String,
    },
    /// `MissingOnDisk` の再作成専用。実行時に同名ファイルが存在すれば絶対に上書きしない。
    CreateMissing,
}

impl SyncTargetPolicy {
    pub(super) fn parse_expected_hash(&self) -> Result<Option<[u8; 32]>> {
        match self {
            Self::ExpectedHash { expected_disk_hash } => {
                parse_hex32(expected_disk_hash).map(Some).ok_or_else(|| {
                    CoreError::Invalid(format!(
                        "期待ディスクハッシュが不正です（64 桁の 16 進文字列が必要です）: {expected_disk_hash}"
                    ))
                })
            }
            Self::CreateMissing => Ok(None),
        }
    }
}

/// 再同期対象 1 件の指定（リンク世代＋書き込みポリシーを固定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncApplyTarget {
    pub rel_path: String,
    pub expected_link_id: i64,
    pub expected_item_id: i64,
    pub expected_link_updated_at: i64,
    pub policy: SyncTargetPolicy,
}

/// `JobKind::Project` の再同期ジョブ入力（`jobs.input_json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncApplyInput {
    pub project_id: i64,
    pub expected_root: String,
    pub expected_created_at: i64,
    pub targets: Vec<SyncApplyTarget>,
}

/// `JobKind::Project` の入力エンベロープ（既存の `{}` / `op` なしペイロードは `Scan` として後方互換デシリアライズ）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum ProjectJobInput {
    Scan,
    SyncApply(SyncApplyInput),
}

/// `jobs.input_json` を `ProjectJobInput` へ後方互換デシリアライズする。
/// `{}` や `op` キーを持たない旧スキャン入力は `ProjectJobInput::Scan` として扱う。
pub fn parse_project_job_input(raw: &str) -> Result<ProjectJobInput> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Ok(ProjectJobInput::Scan);
    }
    let val: serde_json::Value = serde_json::from_str(trimmed)?;
    if val.as_object().is_some_and(|obj| !obj.contains_key("op")) {
        return Ok(ProjectJobInput::Scan);
    }
    Ok(serde_json::from_value(val)?)
}

/// 再同期ジョブのキュー登録結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncApplyQueued {
    pub job_id: JobId,
    pub target_count: u32,
}

/// 対象 1 件の再同期結果ステータス。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncTargetOutcome {
    Applied,
    AlreadyUpToDate,
    SkippedConflict,
    SkippedMissing,
    SkippedUnowned,
    SkippedOriginalSource,
    Failed,
}

/// 対象 1 件の再同期詳細。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncTargetDetail {
    pub rel_path: String,
    pub outcome: SyncTargetOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 再同期ジョブの完了・中断サマリー（`jobs.result_json` に格納）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncApplyResult {
    pub project_id: i64,
    pub total: u32,
    pub applied: u32,
    #[serde(default)]
    pub already_up_to_date: u32,
    pub skipped_conflict: u32,
    pub skipped_missing: u32,
    pub skipped_unowned: u32,
    #[serde(default)]
    pub skipped_original_source: u32,
    pub failed: u32,
    /// 一時停止・終了・クラッシュからの再開位置（1 件ごとに永続化）。
    #[serde(default)]
    pub cursor: u32,
    #[serde(default)]
    pub details: Vec<SyncTargetDetail>,
}

impl SyncApplyResult {
    pub(super) fn record(&mut self, detail: SyncTargetDetail) {
        match detail.outcome {
            SyncTargetOutcome::Applied => self.applied = self.applied.saturating_add(1),
            SyncTargetOutcome::AlreadyUpToDate => {
                self.already_up_to_date = self.already_up_to_date.saturating_add(1);
            }
            SyncTargetOutcome::SkippedConflict => {
                self.skipped_conflict = self.skipped_conflict.saturating_add(1);
            }
            SyncTargetOutcome::SkippedMissing => {
                self.skipped_missing = self.skipped_missing.saturating_add(1);
            }
            SyncTargetOutcome::SkippedUnowned => {
                self.skipped_unowned = self.skipped_unowned.saturating_add(1);
            }
            SyncTargetOutcome::SkippedOriginalSource => {
                self.skipped_original_source = self.skipped_original_source.saturating_add(1);
            }
            SyncTargetOutcome::Failed => self.failed = self.failed.saturating_add(1),
        }
        self.details.push(detail);
        self.cursor = self.cursor.saturating_add(1);
    }
}

/// 起動時クラッシュ復旧（`reconcile_sync_intents`）の集計結果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// `renameat` 完了後・DB 更新前クラッシュを検出し `project_sync_links` を前進確定した件数。
    pub committed: u64,
    /// `staging` または `renameat` 前クラッシュを検出しロールバック（インテント削除のみ）した件数。
    pub rolled_back: u64,
    /// 外部変更・消失・ルート移動等のため `project_sync_links` を触らずインテントのみ削除した件数。
    pub cleared_other: u64,
    /// プロジェクトルート不在／外付けボリューム未接続／起動時サイズ上限超過等のため保留した件数。
    pub deferred_offline: u64,
    /// 残留 `.kura-sync-*.part` を安全に削除した件数。
    pub temp_removed: u64,
}

impl ReconcileReport {
    /// 1 件以上処理または掃除したか。
    pub fn touched_any(&self) -> bool {
        self.committed > 0
            || self.rolled_back > 0
            || self.cleared_other > 0
            || self.temp_removed > 0
    }
}

/// 再同期用一時ファイル名の厳密検証（`unlinkat` の安全ゲート）。
pub fn is_valid_sync_temp_name(name: &str) -> bool {
    name.starts_with(SYNC_TEMP_PREFIX)
        && name.ends_with(SYNC_TEMP_SUFFIX)
        && name.len() > SYNC_TEMP_PREFIX.len() + SYNC_TEMP_SUFFIX.len()
        && name.len() <= MAX_TEMP_NAME_LEN
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.contains("..")
}

pub(super) fn detail(
    rel_path: &str,
    outcome: SyncTargetOutcome,
    reason: Option<String>,
) -> SyncTargetDetail {
    SyncTargetDetail {
        rel_path: rel_path.to_string(),
        outcome,
        reason,
    }
}

pub(super) fn parent_identity_mismatch(
    check: ParentIdentityCheck,
    rel: &str,
) -> Result<Option<SyncTargetDetail>> {
    match check {
        ParentIdentityCheck::Matched => Ok(None),
        ParentIdentityCheck::RootChanged => Err(CoreError::Conflict(
            "再同期中にプロジェクトルートが変更されたか切断されました".into(),
        )),
        ParentIdentityCheck::ParentMoved => Ok(Some(detail(
            rel,
            SyncTargetOutcome::SkippedConflict,
            Some("親ディレクトリが移動または差し替えられたためスキップしました".into()),
        ))),
        ParentIdentityCheck::Missing => Ok(Some(detail(
            rel,
            SyncTargetOutcome::SkippedMissing,
            Some("親ディレクトリが消失したためスキップしました".into()),
        ))),
        ParentIdentityCheck::SymlinkRejected => Ok(Some(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("親ディレクトリにシンボリックリンクを検出しました（SymlinkRejected）".into()),
        ))),
        ParentIdentityCheck::NotDirectory => Ok(Some(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("親パスにディレクトリ以外が存在します".into()),
        ))),
        ParentIdentityCheck::Io(err) => Ok(Some(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some(format!("親ディレクトリの再検証に失敗しました: {err}")),
        ))),
    }
}
