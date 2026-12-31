//! 知覚ハッシュによる類似画像検出・安全整理の IPC コマンド（M30。ADR-285）。
//!
//! すべてのコマンドは `session_for()` でクロスライブラリ誤操作を遮断し、
//! SQLite・MIH 探索は `spawn_blocking` 上で実行する。

use std::sync::Arc;

use kura_core::library::LibrarySession;
use kura_core::near_dup::{
    self, NearDupCleanupResult, NearDupCredit, NearDupGroup, NearDupGroupsResult, NearDupItem,
    NearDupStatus,
};
use kura_core::time::now_ms;
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::State;

use super::asset::AssetAlphaDto;
use super::blocking;
use super::items::session_for;
use crate::error::AppError;
use crate::state::AppState;

/// 類似解析バックフィルの状況。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct NearDupStatusDto {
    pub total_eligible: u32,
    pub hashed_count: u32,
    pub stale_count: u32,
    pub pending_count: u32,
    pub job_running: bool,
}

impl From<NearDupStatus> for NearDupStatusDto {
    fn from(s: NearDupStatus) -> Self {
        Self {
            total_eligible: u32::try_from(s.total_eligible).unwrap_or(u32::MAX),
            hashed_count: u32::try_from(s.hashed_count).unwrap_or(u32::MAX),
            stale_count: u32::try_from(s.stale_count).unwrap_or(u32::MAX),
            pending_count: u32::try_from(s.pending_count).unwrap_or(u32::MAX),
            job_running: s.job_running,
        }
    }
}

/// 類似整理 UI 向けのクレジット要約。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct NearDupCreditDto {
    pub license_id: Option<i64>,
    pub license_name: Option<String>,
    pub author: Option<String>,
    pub work: Option<String>,
    pub url: Option<String>,
    pub credit: Option<String>,
}

impl From<NearDupCredit> for NearDupCreditDto {
    fn from(c: NearDupCredit) -> Self {
        Self {
            license_id: c.license_id,
            license_name: c.license_name,
            author: c.author,
            work: c.work,
            url: c.url,
            credit: c.credit,
        }
    }
}

/// 整理確認時点の `(item_id, blob_id)` スナップショット（TOCTOU 検知用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ExpectedBlobDto {
    pub item_id: i64,
    pub blob_id: i64,
}

/// 類似グループ内の 1 アイテム。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct NearDupItemDto {
    pub item_id: i64,
    pub blob_id: i64,
    pub hash: String,
    pub title: String,
    pub original_name: String,
    pub ext: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub size_bytes: f64,
    pub rating: i64,
    pub thumb_state: String,
    pub thumb_rev: i64,
    pub alpha: Option<AssetAlphaDto>,
    pub pixel_art: bool,
    pub imported_at: f64,
    pub unit_id: Option<i64>,
    pub unit_ids: Vec<i64>,
    pub project_link_count: u32,
    pub credit: Option<NearDupCreditDto>,
}

impl From<NearDupItem> for NearDupItemDto {
    fn from(i: NearDupItem) -> Self {
        Self {
            item_id: i.item_id,
            blob_id: i.blob_id,
            hash: i.hash,
            title: i.title,
            original_name: i.original_name,
            ext: i.ext,
            width: i.width,
            height: i.height,
            size_bytes: i.size_bytes as f64,
            rating: i.rating,
            thumb_state: i.thumb_state,
            thumb_rev: i.thumb_rev,
            alpha: i.alpha.map(Into::into),
            pixel_art: i.pixel_art,
            imported_at: i.imported_at as f64,
            unit_id: i.unit_id,
            unit_ids: i.unit_ids,
            project_link_count: i.project_link_count,
            credit: i.credit.map(Into::into),
        }
    }
}

/// 類似／完全一致グループ。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct NearDupGroupDto {
    pub group_key: String,
    pub items: Vec<NearDupItemDto>,
    pub blob_ids: Vec<i64>,
    pub total_blob_count: u32,
    pub truncated_blobs: bool,
    pub distance: u32,
    pub exact_duplicate: bool,
    pub suggested_best: i64,
    pub has_credit_conflict: bool,
}

impl From<NearDupGroup> for NearDupGroupDto {
    fn from(g: NearDupGroup) -> Self {
        Self {
            group_key: g.group_key,
            items: g.items.into_iter().map(Into::into).collect(),
            blob_ids: g.blob_ids,
            total_blob_count: g.total_blob_count,
            truncated_blobs: g.truncated_blobs,
            distance: g.distance,
            exact_duplicate: g.exact_duplicate,
            suggested_best: g.suggested_best,
            has_credit_conflict: g.has_credit_conflict,
        }
    }
}

/// 類似グループ検索結果。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct NearDupGroupsDto {
    pub threshold: u32,
    pub include_low_var: bool,
    pub total_groups: u32,
    pub truncated: bool,
    pub groups: Vec<NearDupGroupDto>,
}

impl From<NearDupGroupsResult> for NearDupGroupsDto {
    fn from(r: NearDupGroupsResult) -> Self {
        Self {
            threshold: r.threshold,
            include_low_var: r.include_low_var,
            total_groups: r.total_groups,
            truncated: r.truncated,
            groups: r.groups.into_iter().map(Into::into).collect(),
        }
    }
}

/// 「最良を残してゴミ箱へ」の結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct NearDupCleanupResultDto {
    pub kept_item_id: i64,
    pub trashed_ids: Vec<i64>,
    pub merged_tags: u32,
    pub merged_folders: u32,
    pub project_linked_trashed_count: u32,
}

impl From<NearDupCleanupResult> for NearDupCleanupResultDto {
    fn from(r: NearDupCleanupResult) -> Self {
        Self {
            kept_item_id: r.kept_item_id,
            trashed_ids: r.trashed_ids,
            merged_tags: r.merged_tags,
            merged_folders: r.merged_folders,
            project_linked_trashed_count: r.project_linked_trashed_count,
        }
    }
}

pub(crate) fn exec_status(session: &Arc<LibrarySession>) -> Result<NearDupStatusDto, AppError> {
    Ok(session.library().db().read(near_dup::status)?.into())
}

pub(crate) fn exec_start_backfill(session: &Arc<LibrarySession>) -> Result<bool, AppError> {
    Ok(session.start_phash_backfill()?)
}

pub(crate) fn exec_groups(
    session: &Arc<LibrarySession>,
    threshold: u32,
    include_low_var: bool,
    limit: u32,
) -> Result<NearDupGroupsDto, AppError> {
    Ok(near_dup::find_groups_db(session.library().db(), threshold, include_low_var, limit)?.into())
}

pub(crate) fn exec_dismiss(
    session: &Arc<LibrarySession>,
    blob_ids: Vec<i64>,
) -> Result<u32, AppError> {
    let now = now_ms();
    Ok(session
        .library()
        .db()
        .write(move |tx| near_dup::dismiss(tx, &blob_ids, now))?)
}

pub(crate) fn exec_keep_best_trash_rest(
    session: &Arc<LibrarySession>,
    keep_item_id: i64,
    trash_item_ids: Vec<i64>,
    expected_blobs: Vec<ExpectedBlobDto>,
    credit_source_item_id: Option<i64>,
) -> Result<NearDupCleanupResultDto, AppError> {
    let now = now_ms();
    let expected: Vec<(i64, i64)> = expected_blobs
        .into_iter()
        .map(|e| (e.item_id, e.blob_id))
        .collect();
    Ok(session
        .library()
        .db()
        .write(move |tx| {
            near_dup::keep_best_trash_rest(
                tx,
                keep_item_id,
                &trash_item_ids,
                &expected,
                credit_source_item_id,
                now,
            )
        })?
        .into())
}

/// 類似解析バックフィルの状況を返す。
#[tauri::command]
#[specta::specta]
pub async fn near_dup_status(
    state: State<'_, AppState>,
    session_id: Option<u64>,
) -> Result<NearDupStatusDto, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || exec_status(&session)).await
}

/// 知覚ハッシュ計算のバックフィルジョブを投入する（すでに待機中・実行中なら false）。
#[tauri::command]
#[specta::specta]
pub async fn near_dup_start_backfill(
    state: State<'_, AppState>,
    session_id: Option<u64>,
) -> Result<bool, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || exec_start_backfill(&session)).await
}

/// 類似画像および完全一致グループを検索して返す。
#[tauri::command]
#[specta::specta]
pub async fn near_dup_groups(
    state: State<'_, AppState>,
    threshold: u32,
    include_low_var: bool,
    limit: u32,
    session_id: Option<u64>,
) -> Result<NearDupGroupsDto, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || exec_groups(&session, threshold, include_low_var, limit)).await
}

/// グループ内の全 blob ペアを「類似ではない」として記録する。
#[tauri::command]
#[specta::specta]
pub async fn near_dup_dismiss(
    state: State<'_, AppState>,
    blob_ids: Vec<i64>,
    session_id: Option<u64>,
) -> Result<u32, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || exec_dismiss(&session, blob_ids)).await
}

/// 1 件を残して残りをゴミ箱へ移し、タグ・フォルダを非破壊マージし、明示選択クレジットを適用する。
#[tauri::command]
#[specta::specta]
pub async fn near_dup_keep_best_trash_rest(
    state: State<'_, AppState>,
    keep_item_id: i64,
    trash_item_ids: Vec<i64>,
    expected_blobs: Vec<ExpectedBlobDto>,
    credit_source_item_id: Option<i64>,
    session_id: Option<u64>,
) -> Result<NearDupCleanupResultDto, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || {
        exec_keep_best_trash_rest(
            &session,
            keep_item_id,
            trash_item_ids,
            expected_blobs,
            credit_source_item_id,
        )
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AppErrorCode;
    use crate::state::LibraryTarget;
    use kura_core::credits::item::{CreditPatch, set as set_credit};
    use kura_core::library::Services;
    use kura_core::media::NoBackend;
    use kura_core::project::{Engine as ProjectEngine, add as add_project};

    fn seed_pair(session: &Arc<LibrarySession>) -> (i64, i64, i64, i64) {
        session
            .library()
            .db()
            .write(|tx| {
                let by: i64 = tx.query_row(
                    "SELECT id FROM licenses WHERE builtin = 'cc-by-4.0'",
                    [],
                    |r| r.get(0),
                )?;
                let mit: i64 = tx.query_row(
                    "SELECT id FROM licenses WHERE builtin = 'mit'",
                    [],
                    |r| r.get(0),
                )?;
                let h1 = format!("x'{}'", "11".repeat(32));
                let h2 = format!("x'{}'", "22".repeat(32));
                tx.execute_batch(&format!(
                    "INSERT INTO blobs (hash, ext, size_bytes, created_at) VALUES ({h1}, 'png', 5000, 1), ({h2}, 'jpg', 1200, 1);"
                ))?;
                let b1: i64 = tx.query_row(&format!("SELECT id FROM blobs WHERE hash = {h1}"), [], |r| r.get(0))?;
                let b2: i64 = tx.query_row(&format!("SELECT id FROM blobs WHERE hash = {h2}"), [], |r| r.get(0))?;
                tx.execute_batch(&format!(
                    "INSERT INTO items (hash, blob_id, ext, kind, width, height, size_bytes, rating, title, original_name, imported_at, updated_at, thumb_state, thumb_rev)
                     VALUES ({h1}, {b1}, 'png', 'image', 1000, 1000, 5000, 4, 'A', 'a.png', 1, 1, 'ready', 1);"
                ))?;
                let i1 = tx.last_insert_rowid();
                tx.execute_batch(&format!(
                    "INSERT INTO items (hash, blob_id, ext, kind, width, height, size_bytes, rating, title, original_name, imported_at, updated_at, thumb_state, thumb_rev)
                     VALUES ({h2}, {b2}, 'jpg', 'image', 500, 500, 1200, 2, 'B', 'b.jpg', 1, 1, 'ready', 1);"
                ))?;
                let i2 = tx.last_insert_rowid();
                tx.execute_batch(&format!(
                    "INSERT INTO blob_phashes (blob_id, algo_ver, thumb_gen, dhash64, phash64, alpha_hash64, luma_var, flags, computed_at)
                     VALUES ({b1}, 1, 'rev1:png:1:1', 10, 20, 0, 0.2, 0, 1),
                            ({b2}, 1, 'rev1:jpg:1:1', 10, 21, 0, 0.2, 0, 1);"
                ))?;
                set_credit(
                    tx,
                    &[i1],
                    &CreditPatch {
                        license: Some(Some(by)),
                        author: Some(Some("Alice".into())),
                        ..CreditPatch::default()
                    },
                    1,
                )?;
                set_credit(
                    tx,
                    &[i2],
                    &CreditPatch {
                        license: Some(Some(mit)),
                        author: Some(Some("Bob".into())),
                        ..CreditPatch::default()
                    },
                    1,
                )?;
                let proj = add_project(tx, "/tmp/m30-ipc-proj", ProjectEngine::Godot, Some("P"), 1)?;
                tx.execute_batch(&format!(
                    "INSERT INTO project_sync_links (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext, source_hash_at_sync, created_at, updated_at)
                     VALUES ({proj}, 'ui/b.png', {i2}, 'export', {h2}, 'png', {h2}, 1, 1);"
                ))?;
                Ok((i1, i2, b1, b2))
            })
            .unwrap()
    }

    #[test]
    fn shared_handlers_round_trip_and_reject_mismatched_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("app.json"));
        let (id_a, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-a")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        let session_a = session_for(&state, Some(id_a)).unwrap();
        session_a.wait_ready();
        let (i1, i2, b1, b2) = seed_pair(&session_a);

        // 5 コマンドの正常系（status / start_backfill / groups / keep_best_trash_rest / dismiss）
        let st = exec_status(&session_a).unwrap();
        assert_eq!(st.total_eligible, 2);
        assert_eq!(st.hashed_count, 2);

        let started = exec_start_backfill(&session_a).unwrap();
        assert!(started);

        let groups = exec_groups(&session_a, 6, false, 100).unwrap();
        assert_eq!(groups.groups.len(), 1);
        assert!(groups.groups[0].has_credit_conflict);
        assert_eq!(
            groups.groups[0]
                .items
                .iter()
                .find(|i| i.item_id == i2)
                .unwrap()
                .project_link_count,
            1
        );

        let expected = vec![
            ExpectedBlobDto {
                item_id: i1,
                blob_id: b1,
            },
            ExpectedBlobDto {
                item_id: i2,
                blob_id: b2,
            },
        ];

        // TOCTOU: blob_id 不一致は Conflict
        assert_eq!(
            exec_keep_best_trash_rest(
                &session_a,
                i1,
                vec![i2],
                vec![
                    ExpectedBlobDto {
                        item_id: i1,
                        blob_id: b1 + 99
                    },
                    ExpectedBlobDto {
                        item_id: i2,
                        blob_id: b2
                    },
                ],
                Some(i2)
            )
            .unwrap_err()
            .code,
            AppErrorCode::Conflict
        );

        // クレジット競合ありで未選択は Conflict
        assert_eq!(
            exec_keep_best_trash_rest(&session_a, i1, vec![i2], expected.clone(), None)
                .unwrap_err()
                .code,
            AppErrorCode::Conflict
        );

        // 却下テスト（却下済みペアは cleanup も拒否される）
        assert_eq!(exec_dismiss(&session_a, vec![b1, b2]).unwrap(), 1);
        assert!(
            exec_groups(&session_a, 6, false, 100)
                .unwrap()
                .groups
                .is_empty()
        );
        assert_eq!(
            exec_keep_best_trash_rest(&session_a, i1, vec![i2], expected.clone(), Some(i2))
                .unwrap_err()
                .code,
            AppErrorCode::Conflict
        );

        // 却下を消して明示選択すれば cleanup が通り、project_linked_trashed_count が返る
        session_a
            .library()
            .db()
            .write(|tx| {
                tx.execute("DELETE FROM near_dup_dismissed", [])?;
                Ok(())
            })
            .unwrap();
        let res = exec_keep_best_trash_rest(&session_a, i1, vec![i2], expected, Some(i2)).unwrap();
        assert_eq!(res.kept_item_id, i1);
        assert_eq!(res.project_linked_trashed_count, 1);

        // ライブラリ切替後は旧 session_id が全 5 コマンドで Conflict になる
        let (id_b, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-b")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        assert_ne!(id_a, id_b);
        for _ in 0..5 {
            assert_eq!(
                session_for(&state, Some(id_a)).err().unwrap().code,
                AppErrorCode::Conflict
            );
        }
        state.close();
    }
}
