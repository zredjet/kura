//! プロジェクトと使った記録（M15 段 2。docs/data-model.md §4「プロジェクトと使った記録（M15）」、ADR-202・204）：登録・一覧・
//! 名前・場所の選び直し・外す・照らし直しを積む・使っているアイテム・アイテムを使っているプロジェクト。ロジックは
//! `kura_core::project`。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use kura_core::project::sync_status::{
    ProjectSyncStatus, SyncDriftState, SyncLink, SyncLinkStatus, SyncOwnership, SyncSummary,
    UnownedMatch, adopt_sync_link_db, project_sync_status_db_cancellable, unlink_sync_link,
};
use kura_core::project::unused::{
    DynamicLoadWarning, DynamicRootAsset, ProjectUnusedReport, ScanCoverage, UnresolvedAsset,
    UnusedCandidate, UnusedScanStatus, scan_project_unused_db_cancellable,
};
use kura_core::project::{self, Engine, ItemUse, Project};

use super::export::ExportPresetDto;
use super::items::session_for;
use kura_core::time::now_ms;
use serde::Serialize;
use specta::Type;
use tauri::State;

use super::blocking;
use crate::error::AppError;
use crate::state::AppState;

/// プロジェクトのエンジン。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum EngineDto {
    Godot,
    Unity,
    /// どのエンジンでもないフォルダ。
    Folder,
}

impl From<Engine> for EngineDto {
    fn from(e: Engine) -> Self {
        match e {
            Engine::Godot => Self::Godot,
            Engine::Unity => Self::Unity,
            Engine::Folder => Self::Folder,
        }
    }
}

/// 登録したプロジェクト 1 つ。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: i64,
    pub name: String,
    /// 正規化した絶対パス。
    pub root: String,
    pub engine: EngineDto,
    /// 最後の照らしでフォルダが見つからなかった（使った記録は残っている）。
    pub missing: bool,
    /// 最後に照らし終えた時刻（まだなら null）。
    pub scanned_at: Option<i64>,
    /// 照らしたファイルの数。
    pub files: i64,
    /// 使っているアイテムの数。
    pub items: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<Project> for ProjectDto {
    fn from(p: Project) -> Self {
        Self {
            id: p.id,
            name: p.name,
            root: p.root,
            engine: p.engine.into(),
            missing: p.missing,
            scanned_at: p.scanned_at,
            files: p.files,
            items: p.items,
            created_at: p.created_at,
            updated_at: p.updated_at,
        }
    }
}

/// アイテムを使っているプロジェクト 1 つ。
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemProjectDto {
    pub project_id: i64,
    pub name: String,
    pub missing: bool,
    /// そのアイテムと一致したファイル（ルートからの相対パス）。
    pub paths: Vec<String>,
}

impl From<ItemUse> for ItemProjectDto {
    fn from(u: ItemUse) -> Self {
        Self {
            project_id: u.project_id,
            name: u.name,
            missing: u.missing,
            paths: u.paths,
        }
    }
}

/// 登録・場所の選び直しのあとに照らし直しを積む。積めなくても登録は残すので、誤りは記録だけにする（次に開いたときに積む）。
fn queue(session: &kura_core::library::LibrarySession) {
    if let Err(err) = project::queue_scan(session.jobs()) {
        tracing::warn!(%err, "プロジェクトの照らし直しを積めませんでした");
    }
}

/// 登録したプロジェクトの一覧（並びの順）。
#[tauri::command]
#[specta::specta]
pub async fn projects_list(state: State<'_, AppState>) -> Result<Vec<ProjectDto>, AppError> {
    let session = state.session()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .read(project::list)?
            .into_iter()
            .map(Into::into)
            .collect())
    })
    .await
}

/// `path`（書き出し先などのフォルダ）を中に含むプロジェクト（なければ null。書き出しのシートが既定を選ぶ。M15 段 6）。
#[tauri::command]
#[specta::specta]
pub async fn project_for_dest(
    state: State<'_, AppState>,
    path: String,
) -> Result<Option<ProjectDto>, AppError> {
    let session = state.session()?;
    blocking(move || {
        let projects = session.library().db().read(project::list)?;
        Ok(project::containing(&projects, &PathBuf::from(path)).map(|p| p.clone().into()))
    })
    .await
}

/// フォルダをプロジェクトとして登録し、照らし直しを積む（エンジンはフォルダの中身で見分ける。`name` が null ならフォルダの
/// 名前）。ない・フォルダでない・ライブラリの中か外側は Invalid／NotFound、ほかのプロジェクトと重なれば Conflict。
#[tauri::command]
#[specta::specta]
pub async fn project_add(
    state: State<'_, AppState>,
    path: String,
    name: Option<String>,
) -> Result<ProjectDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let library = session.library();
        let existing = library.db().read(project::list)?;
        let (root, engine) = project::prepare_root(
            &PathBuf::from(path),
            library.layout().root(),
            &existing,
            None,
        )?;
        let now = now_ms();
        let id = library
            .db()
            .write(move |tx| project::add(tx, &root, engine, name.as_deref(), now))?;
        queue(&session);
        Ok(library.db().read(move |c| project::get(c, id))?.into())
    })
    .await
}

/// 名前を変える。
#[tauri::command]
#[specta::specta]
pub async fn project_rename(
    state: State<'_, AppState>,
    id: i64,
    name: String,
) -> Result<(), AppError> {
    let session = state.session()?;
    blocking(move || {
        let now = now_ms();
        Ok(session
            .library()
            .db()
            .write(move |tx| project::rename(tx, id, &name, now))?)
    })
    .await
}

/// 場所を選び直し（使った記録は残す）、照らし直しを積む。
#[tauri::command]
#[specta::specta]
pub async fn project_relocate(
    state: State<'_, AppState>,
    id: i64,
    path: String,
) -> Result<ProjectDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        let library = session.library();
        let existing = library.db().read(project::list)?;
        let (root, engine) = project::prepare_root(
            &PathBuf::from(path),
            library.layout().root(),
            &existing,
            Some(id),
        )?;
        let now = now_ms();
        library
            .db()
            .write(move |tx| project::relocate(tx, id, &root, engine, now))?;
        queue(&session);
        Ok(library.db().read(move |c| project::get(c, id))?.into())
    })
    .await
}

/// 登録を外す（使った記録も消える。プロジェクトのフォルダには触れない）。
#[tauri::command]
#[specta::specta]
pub async fn project_remove(state: State<'_, AppState>, id: i64) -> Result<(), AppError> {
    let session = state.session()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .write(move |tx| project::remove(tx, id))?)
    })
    .await
}

/// 登録したプロジェクト全部の照らし直しを積む（待っているものがあれば積まず null）。
#[tauri::command]
#[specta::specta]
pub async fn projects_scan(state: State<'_, AppState>) -> Result<Option<i64>, AppError> {
    let session = state.session()?;
    blocking(move || Ok(project::queue_scan(session.jobs())?)).await
}

/// プロジェクトで使っているアイテム（ID の順。クレジットの一覧の対象）。
#[tauri::command]
#[specta::specta]
pub async fn project_items(state: State<'_, AppState>, id: i64) -> Result<Vec<i64>, AppError> {
    let session = state.session()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .read(move |c| project::used_items(c, id))?)
    })
    .await
}

/// アイテムを使っているプロジェクト（並びの順。一致したファイルのパスつき）。
#[tauri::command]
#[specta::specta]
pub async fn item_projects(
    state: State<'_, AppState>,
    item: i64,
) -> Result<Vec<ItemProjectDto>, AppError> {
    let session = state.session()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .read(move |c| project::item_projects(c, item))?
            .into_iter()
            .map(Into::into)
            .collect())
    })
    .await
}

/// プロジェクトの持ち出しの既定（命名・形式・JSON。まだ決めていなければエンジンごとの既定）。
#[tauri::command]
#[specta::specta]
pub async fn project_settings(
    state: State<'_, AppState>,
    id: i64,
) -> Result<ExportPresetDto, AppError> {
    let session = state.session()?;
    blocking(move || {
        Ok(session
            .library()
            .db()
            .read(move |c| project::settings(c, id))?
            .into())
    })
    .await
}

/// プロジェクトの持ち出しの既定を書く（名前のテンプレートと形式を確かめる）。
#[tauri::command]
#[specta::specta]
pub async fn project_settings_set(
    state: State<'_, AppState>,
    id: i64,
    preset: ExportPresetDto,
) -> Result<(), AppError> {
    let session = state.session()?;
    let preset: kura_core::export::ExportPreset = preset.into();
    blocking(move || {
        let now = now_ms();
        Ok(session
            .library()
            .db()
            .write(move |tx| project::set_settings(tx, id, &preset, now))?)
    })
    .await
}

// ===== M31a：読み取り専用プロジェクト同期所有権・未使用素材参照スキャン =====

/// 同期リンクの所有権種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SyncOwnershipDto {
    Export,
    Adopted,
}

impl From<SyncOwnership> for SyncOwnershipDto {
    fn from(o: SyncOwnership) -> Self {
        match o {
            SyncOwnership::Export => Self::Export,
            SyncOwnership::Adopted => Self::Adopted,
        }
    }
}

/// 同期リンクのドリフト状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SyncDriftStateDto {
    UpToDate,
    OutdatedCopy,
    OutdatedConvert,
    ExternalConflict,
    MissingOnDisk,
    Unreadable,
}

impl From<SyncDriftState> for SyncDriftStateDto {
    fn from(s: SyncDriftState) -> Self {
        match s {
            SyncDriftState::UpToDate => Self::UpToDate,
            SyncDriftState::OutdatedCopy => Self::OutdatedCopy,
            SyncDriftState::OutdatedConvert => Self::OutdatedConvert,
            SyncDriftState::ExternalConflict => Self::ExternalConflict,
            SyncDriftState::MissingOnDisk => Self::MissingOnDisk,
            SyncDriftState::Unreadable => Self::Unreadable,
        }
    }
}

/// 同期状況の件数サマリー。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SyncSummaryDto {
    pub up_to_date: u32,
    pub outdated_copy: u32,
    pub outdated_convert: u32,
    pub external_conflict: u32,
    pub missing_on_disk: u32,
    pub unreadable: u32,
    pub unowned_matches: u32,
}

impl From<SyncSummary> for SyncSummaryDto {
    fn from(s: SyncSummary) -> Self {
        Self {
            up_to_date: s.up_to_date,
            outdated_copy: s.outdated_copy,
            outdated_convert: s.outdated_convert,
            external_conflict: s.external_conflict,
            missing_on_disk: s.missing_on_disk,
            unreadable: s.unreadable,
            unowned_matches: s.unowned_matches,
        }
    }
}

/// 採用・作成された永続同期リンク 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSyncLinkDto {
    pub id: i64,
    pub project_id: i64,
    pub rel_path: String,
    pub item_id: i64,
    pub item_title: String,
    pub item_ext: String,
    pub item_trashed: bool,
    pub ownership: SyncOwnershipDto,
    pub dest_ext: String,
    pub convert_settings_json: Option<String>,
    pub missing_since: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<SyncLink> for ProjectSyncLinkDto {
    fn from(l: SyncLink) -> Self {
        Self {
            id: l.id,
            project_id: l.project_id,
            rel_path: l.rel_path,
            item_id: l.item_id,
            item_title: l.item_title,
            item_ext: l.item_ext,
            item_trashed: l.item_trashed,
            ownership: l.ownership.into(),
            dest_ext: l.dest_ext,
            convert_settings_json: l.convert_settings_json,
            missing_since: l.missing_since,
            created_at: l.created_at,
            updated_at: l.updated_at,
        }
    }
}

/// 評価済みの所有済み同期リンク 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSyncLinkStatusDto {
    pub id: i64,
    pub project_id: i64,
    pub rel_path: String,
    pub item_id: i64,
    pub item_title: String,
    pub item_ext: String,
    pub item_trashed: bool,
    pub ownership: SyncOwnershipDto,
    pub state: SyncDriftStateDto,
    pub source_changed: bool,
    pub dest_ext: String,
    pub convert_settings_json: Option<String>,
    pub missing_since: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<SyncLinkStatus> for ProjectSyncLinkStatusDto {
    fn from(l: SyncLinkStatus) -> Self {
        Self {
            id: l.id,
            project_id: l.project_id,
            rel_path: l.rel_path,
            item_id: l.item_id,
            item_title: l.item_title,
            item_ext: l.item_ext,
            item_trashed: l.item_trashed,
            ownership: l.ownership.into(),
            state: l.state.into(),
            source_changed: l.source_changed,
            dest_ext: l.dest_ext,
            convert_settings_json: l.convert_settings_json,
            missing_since: l.missing_since,
            created_at: l.created_at,
            updated_at: l.updated_at,
        }
    }
}

/// 未管理のハッシュ一致候補 1 件（厳密に読み取り専用）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUnownedMatchDto {
    pub rel_path: String,
    pub item_id: i64,
    pub item_title: String,
    pub item_ext: String,
    pub matched: String,
    pub size_bytes: i64,
}

impl From<UnownedMatch> for ProjectUnownedMatchDto {
    fn from(u: UnownedMatch) -> Self {
        Self {
            rel_path: u.rel_path,
            item_id: u.item_id,
            item_title: u.item_title,
            item_ext: u.item_ext,
            matched: u.matched,
            size_bytes: u.size_bytes,
        }
    }
}

/// プロジェクトの同期状況・ドリフト評価結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSyncStatusDto {
    pub project_id: i64,
    pub project_root: String,
    pub root_missing: bool,
    pub summary: SyncSummaryDto,
    pub links: Vec<ProjectSyncLinkStatusDto>,
    pub unowned_matches: Vec<ProjectUnownedMatchDto>,
}

impl From<ProjectSyncStatus> for ProjectSyncStatusDto {
    fn from(s: ProjectSyncStatus) -> Self {
        Self {
            project_id: s.project_id,
            project_root: s.project_root,
            root_missing: s.root_missing,
            summary: s.summary.into(),
            links: s.links.into_iter().map(Into::into).collect(),
            unowned_matches: s.unowned_matches.into_iter().map(Into::into).collect(),
        }
    }
}

/// 未使用素材スキャンの完了状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum UnusedScanStatusDto {
    Completed,
    AbortedBinarySerialization,
    UnsupportedEngine,
    RootMissing,
}

impl From<UnusedScanStatus> for UnusedScanStatusDto {
    fn from(s: UnusedScanStatus) -> Self {
        match s {
            UnusedScanStatus::Completed => Self::Completed,
            UnusedScanStatus::AbortedBinarySerialization => Self::AbortedBinarySerialization,
            UnusedScanStatus::UnsupportedEngine => Self::UnsupportedEngine,
            UnusedScanStatus::RootMissing => Self::RootMissing,
        }
    }
}

/// 未使用素材スキャンの網羅率情報。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ScanCoverageDto {
    pub scanned_files: u64,
    pub unreadable_files: u64,
    pub skipped_large_files: u64,
    pub unscanned_references: u64,
    pub truncated: bool,
    pub complete: bool,
}

impl From<ScanCoverage> for ScanCoverageDto {
    fn from(c: ScanCoverage) -> Self {
        Self {
            scanned_files: c.scanned_files,
            unreadable_files: c.unreadable_files,
            skipped_large_files: c.skipped_large_files,
            unscanned_references: c.unscanned_references,
            truncated: c.truncated,
            complete: c.complete,
        }
    }
}

/// 未参照候補の素材 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnusedCandidateDto {
    pub rel_path: String,
    pub item_id: Option<i64>,
    pub item_title: Option<String>,
    pub size_bytes: u64,
}

impl From<UnusedCandidate> for UnusedCandidateDto {
    fn from(c: UnusedCandidate) -> Self {
        Self {
            rel_path: c.rel_path,
            item_id: c.item_id,
            item_title: c.item_title,
            size_bytes: c.size_bytes,
        }
    }
}

/// `.meta` 欠落・破損等により参照判定できない素材 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnresolvedAssetDto {
    pub rel_path: String,
    pub item_id: Option<i64>,
    pub item_title: Option<String>,
    pub size_bytes: u64,
    pub reason: String,
}

impl From<UnresolvedAsset> for UnresolvedAssetDto {
    fn from(a: UnresolvedAsset) -> Self {
        Self {
            rel_path: a.rel_path,
            item_id: a.item_id,
            item_title: a.item_title,
            size_bytes: a.size_bytes,
            reason: a.reason,
        }
    }
}

/// 動的ロード領域配下の素材 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DynamicRootAssetDto {
    pub rel_path: String,
    pub item_id: Option<i64>,
    pub item_title: Option<String>,
    pub size_bytes: u64,
    pub reason: String,
}

impl From<DynamicRootAsset> for DynamicRootAssetDto {
    fn from(d: DynamicRootAsset) -> Self {
        Self {
            rel_path: d.rel_path,
            item_id: d.item_id,
            item_title: d.item_title,
            size_bytes: d.size_bytes,
            reason: d.reason,
        }
    }
}

/// 動的ロード呼び出し警告 1 件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DynamicLoadWarningDto {
    pub rel_path: String,
    pub line: u32,
    pub kind: String,
    pub snippet: String,
}

impl From<DynamicLoadWarning> for DynamicLoadWarningDto {
    fn from(w: DynamicLoadWarning) -> Self {
        Self {
            rel_path: w.rel_path,
            line: w.line,
            kind: w.kind,
            snippet: w.snippet,
        }
    }
}

/// 未使用素材参照スキャンの結果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUnusedReportDto {
    pub project_id: i64,
    pub project_root: String,
    pub engine: EngineDto,
    pub status: UnusedScanStatusDto,
    pub serialization_mode: Option<i32>,
    pub status_reason: Option<String>,
    pub unreferenced_candidates: Vec<UnusedCandidateDto>,
    pub unresolved_assets: Vec<UnresolvedAssetDto>,
    pub dynamic_roots: Vec<DynamicRootAssetDto>,
    pub dynamic_load_warnings: Vec<DynamicLoadWarningDto>,
    pub dynamic_load_warnings_truncated: bool,
    pub coverage: ScanCoverageDto,
}

impl From<ProjectUnusedReport> for ProjectUnusedReportDto {
    fn from(r: ProjectUnusedReport) -> Self {
        Self {
            project_id: r.project_id,
            project_root: r.project_root,
            engine: r.engine.into(),
            status: r.status.into(),
            serialization_mode: r.serialization_mode,
            status_reason: r.status_reason,
            unreferenced_candidates: r
                .unreferenced_candidates
                .into_iter()
                .map(Into::into)
                .collect(),
            unresolved_assets: r.unresolved_assets.into_iter().map(Into::into).collect(),
            dynamic_roots: r.dynamic_roots.into_iter().map(Into::into).collect(),
            dynamic_load_warnings: r
                .dynamic_load_warnings
                .into_iter()
                .map(Into::into)
                .collect(),
            dynamic_load_warnings_truncated: r.dynamic_load_warnings_truncated,
            coverage: r.coverage.into(),
        }
    }
}

const MAX_CANCELED_TOKENS: usize = 64;

struct ActiveUnusedScan {
    seq: u64,
    client_token: Option<u64>,
    flag: Arc<AtomicBool>,
}

/// 進行中のオンデマンド未使用素材スキャンの中断レジストリ（セッション ID ＋クライアントトークン単位で隔離）。
/// ライブラリ A や旧操作の遅延キャンセルがライブラリ B や新規スキャンを誤中断しないようスコープする。
#[derive(Default)]
struct UnusedScanRegistry {
    active_by_session: HashMap<u64, ActiveUnusedScan>,
    /// `begin` 到達直前に届いたトークン指定キャンセルを取りこぼさないための有界記憶。
    canceled_tokens: VecDeque<(u64, u64)>,
}

impl UnusedScanRegistry {
    fn begin(&mut self, session_id: u64, seq: u64, client_token: Option<u64>) -> Arc<AtomicBool> {
        if let Some(prev) = self.active_by_session.remove(&session_id) {
            prev.flag.store(true, Ordering::Release);
        }
        let already_canceled = client_token.is_some_and(|tok| {
            if let Some(pos) = self
                .canceled_tokens
                .iter()
                .position(|&entry| entry == (session_id, tok))
            {
                self.canceled_tokens.remove(pos);
                true
            } else {
                false
            }
        });
        let flag = Arc::new(AtomicBool::new(already_canceled));
        self.active_by_session.insert(
            session_id,
            ActiveUnusedScan {
                seq,
                client_token,
                flag: flag.clone(),
            },
        );
        flag
    }

    fn cancel(&mut self, session_id: u64, client_token: Option<u64>) {
        if let Some(active) = self.active_by_session.get(&session_id) {
            if client_token.is_none() || active.client_token == client_token {
                active.flag.store(true, Ordering::Release);
            }
            return;
        }
        if let Some(tok) = client_token
            && !self.canceled_tokens.contains(&(session_id, tok))
        {
            if self.canceled_tokens.len() >= MAX_CANCELED_TOKENS {
                self.canceled_tokens.pop_front();
            }
            self.canceled_tokens.push_back((session_id, tok));
        }
    }

    fn finish(&mut self, session_id: u64, seq: u64) {
        if self
            .active_by_session
            .get(&session_id)
            .is_some_and(|active| active.seq == seq)
        {
            self.active_by_session.remove(&session_id);
        }
    }
}

static UNUSED_SCAN_SEQ: AtomicU64 = AtomicU64::new(1);
static UNUSED_SCANS: LazyLock<Mutex<UnusedScanRegistry>> =
    LazyLock::new(|| Mutex::new(UnusedScanRegistry::default()));

struct UnusedScanGuard {
    session_id: u64,
    seq: u64,
    flag: Arc<AtomicBool>,
}

impl UnusedScanGuard {
    fn start(session_id: u64, client_token: Option<u64>) -> Self {
        let seq = UNUSED_SCAN_SEQ.fetch_add(1, Ordering::Relaxed);
        let flag = UNUSED_SCANS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .begin(session_id, seq, client_token);
        Self {
            session_id,
            seq,
            flag,
        }
    }
}

impl Drop for UnusedScanGuard {
    fn drop(&mut self) {
        UNUSED_SCANS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .finish(self.session_id, self.seq);
    }
}

/// セッション ID を照合したうえで `(active_session_id, session)` を単一ロックで返す。
fn session_with_id_for(
    state: &AppState,
    session_id: Option<u64>,
) -> Result<(u64, Arc<kura_core::library::LibrarySession>), AppError> {
    let (active_id, session) = state.session_with_id()?;
    if let Some(expected) = session_id
        && expected != active_id
    {
        return Err(AppError::new(
            crate::error::AppErrorCode::Conflict,
            "ライブラリが切り替わったため操作を中止しました",
        ));
    }
    Ok((active_id, session))
}

/// 本番 IPC と単体テストで共有する `project_sync_status` 実処理。
fn exec_sync_status(
    session: &kura_core::library::LibrarySession,
    project_id: i64,
) -> Result<ProjectSyncStatusDto, AppError> {
    let closing = session.closing_flag();
    let is_canceled = move || closing.load(Ordering::Acquire);
    Ok(
        project_sync_status_db_cancellable(session.library().db(), project_id, &is_canceled)?
            .into(),
    )
}

/// 本番 IPC と単体テストで共有する `project_sync_adopt` 実処理。
fn exec_sync_adopt(
    session: &kura_core::library::LibrarySession,
    project_id: i64,
    rel_path: &str,
    item_id: i64,
) -> Result<ProjectSyncLinkDto, AppError> {
    Ok(adopt_sync_link_db(session.library().db(), project_id, rel_path, item_id)?.into())
}

/// 本番 IPC と単体テストで共有する `project_sync_unlink` 実処理。
fn exec_sync_unlink(
    session: &kura_core::library::LibrarySession,
    project_id: i64,
    rel_path: String,
) -> Result<bool, AppError> {
    Ok(session
        .library()
        .db()
        .write(move |tx| unlink_sync_link(tx, project_id, &rel_path))?)
}

/// 本番 IPC と単体テストで共有する `project_unused_scan` 実処理（セッション終了＋要求中断フラグを実接続）。
fn exec_unused_scan(
    session: &kura_core::library::LibrarySession,
    project_id: i64,
    guard: UnusedScanGuard,
) -> Result<ProjectUnusedReportDto, AppError> {
    let closing = session.closing_flag();
    let req_cancel = guard.flag.clone();
    let is_canceled = move || req_cancel.load(Ordering::Acquire) || closing.load(Ordering::Acquire);
    let report =
        scan_project_unused_db_cancellable(session.library().db(), project_id, &is_canceled)?;
    drop(guard);
    Ok(report.into())
}

/// 本番 IPC と単体テストで共有する `project_unused_cancel` 実処理（`session_id` 検証＋セッション／トークン隔離）。
fn exec_unused_cancel(
    state: &AppState,
    session_id: Option<u64>,
    scan_token: Option<u64>,
) -> Result<(), AppError> {
    let (active_id, _) = session_with_id_for(state, session_id)?;
    UNUSED_SCANS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancel(active_id, scan_token);
    Ok(())
}

/// プロジェクトの同期所有権とドリフト状態を読み取り専用で評価する（M31a）。
#[tauri::command]
#[specta::specta]
pub async fn project_sync_status(
    state: State<'_, AppState>,
    project_id: i64,
    session_id: Option<u64>,
) -> Result<ProjectSyncStatusDto, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || exec_sync_status(&session, project_id)).await
}

/// 未管理の一致ファイルを同期所有権（`ownership = 'adopted'`）へ DB のみで明示採用する（M31a）。
#[tauri::command]
#[specta::specta]
pub async fn project_sync_adopt(
    state: State<'_, AppState>,
    project_id: i64,
    rel_path: String,
    item_id: i64,
    session_id: Option<u64>,
) -> Result<ProjectSyncLinkDto, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || exec_sync_adopt(&session, project_id, &rel_path, item_id)).await
}

/// 同期所有権リンクを DB から解除する（プロジェクト内のファイルには触れない。M31a）。
#[tauri::command]
#[specta::specta]
pub async fn project_sync_unlink(
    state: State<'_, AppState>,
    project_id: i64,
    rel_path: String,
    session_id: Option<u64>,
) -> Result<bool, AppError> {
    let session = session_for(&state, session_id)?;
    blocking(move || exec_sync_unlink(&session, project_id, rel_path)).await
}

/// プロジェクト内の未使用素材参照スキャンをオンデマンド実行する（読み取り専用・有界・中断可能。M31a）。
#[tauri::command]
#[specta::specta]
pub async fn project_unused_scan(
    state: State<'_, AppState>,
    project_id: i64,
    session_id: Option<u64>,
    scan_token: Option<u64>,
) -> Result<ProjectUnusedReportDto, AppError> {
    let (active_id, session) = session_with_id_for(&state, session_id)?;
    let guard = UnusedScanGuard::start(active_id, scan_token);
    blocking(move || exec_unused_scan(&session, project_id, guard)).await
}

/// 実行中の未使用素材参照スキャンへ即座に中断フラグを立てる（`session_id` ＋任意 `scan_token` でスコープ隔離。M31a）。
#[tauri::command]
#[specta::specta]
pub async fn project_unused_cancel(
    state: State<'_, AppState>,
    session_id: Option<u64>,
    scan_token: Option<u64>,
) -> Result<(), AppError> {
    exec_unused_cancel(&state, session_id, scan_token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AppErrorCode;
    use crate::state::LibraryTarget;
    use kura_core::library::Services;
    use kura_core::media::NoBackend;
    use std::sync::Arc;

    #[test]
    fn sync_and_unused_commands_round_trip_cancel_and_reject_mismatched_session_id() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(dir.path().join("app.json"));
        let (id_a, session_a) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-a")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();

        let game = dir.path().join("godot-game");
        std::fs::create_dir_all(game.join("sprites")).unwrap();
        std::fs::write(game.join("project.godot"), b"[application]\n").unwrap();
        std::fs::write(game.join("sprites/hero.png"), b"hero-bytes").unwrap();
        let game_c = std::fs::canonicalize(&game).unwrap();

        let hash = kura_core::import::hash_file(&game.join("sprites/hero.png")).unwrap();
        let hex_hash = kura_core::library::hex(&hash);
        let (project_id, item_id) = session_a
            .library()
            .db()
            .write(move |tx| {
                let pid = project::add(tx, game_c.to_str().unwrap(), Engine::Godot, None, 1)?;
                tx.execute(
                    &format!(
                        "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
                         VALUES (X'{hex_hash}', 'png', 'image', 10, 'Hero', 'hero.png', 1, 1)"
                    ),
                    [],
                )?;
                let iid = tx.last_insert_rowid();
                Ok((pid, iid))
            })
            .unwrap();

        // 共有本番ハンドラで 4 コマンドすべて正常往復
        let s_ok = session_for(&state, Some(id_a)).unwrap();
        let adopted = exec_sync_adopt(&s_ok, project_id, "sprites/hero.png", item_id).unwrap();
        assert_eq!(adopted.ownership, SyncOwnershipDto::Adopted);
        assert_eq!(adopted.rel_path, "sprites/hero.png");

        let status = exec_sync_status(&s_ok, project_id).unwrap();
        assert_eq!(status.summary.up_to_date, 1);
        assert_eq!(status.links.len(), 1);

        let unused =
            exec_unused_scan(&s_ok, project_id, UnusedScanGuard::start(id_a, Some(10))).unwrap();
        assert_eq!(unused.status, UnusedScanStatusDto::Completed);
        assert_eq!(unused.unreferenced_candidates.len(), 1);

        // レジストリ中断（exec_unused_cancel）が同一セッション・同一トークンへ即伝搬し、exec_unused_scan が即 Conflict で戻る
        let canceled_guard = UnusedScanGuard::start(id_a, Some(11));
        exec_unused_cancel(&state, Some(id_a), Some(11)).unwrap();
        assert!(canceled_guard.flag.load(Ordering::Acquire));
        assert_eq!(
            exec_unused_scan(&s_ok, project_id, canceled_guard)
                .unwrap_err()
                .code,
            AppErrorCode::Conflict
        );

        // 旧トークンの遅延キャンセルは新しいスキャン（別トークン）を誤中断しない
        let guard_new = UnusedScanGuard::start(id_a, Some(22));
        exec_unused_cancel(&state, Some(id_a), Some(21)).unwrap();
        assert!(!guard_new.flag.load(Ordering::Acquire));
        // 新規スキャン開始が同一セッションの前回スキャンを自動中断する
        let guard_newer = UnusedScanGuard::start(id_a, Some(23));
        assert!(guard_new.flag.load(Ordering::Acquire));
        assert!(!guard_newer.flag.load(Ordering::Acquire));
        drop(guard_newer);
        drop(guard_new);

        // begin 到着前に届いたトークン指定キャンセルも取りこぼさない
        exec_unused_cancel(&state, Some(id_a), Some(30)).unwrap();
        let pre_canceled = UnusedScanGuard::start(id_a, Some(30));
        assert!(pre_canceled.flag.load(Ordering::Acquire));
        drop(pre_canceled);

        assert!(exec_sync_unlink(&s_ok, project_id, "sprites/hero.png".into()).unwrap());

        // セッション切替（旧セッション close）後は旧 session_id を Conflict で拒否し、
        // ライブラリ A の遅延キャンセルはライブラリ B の新規スキャンを絶対に中断しない
        let (id_b, _) = state
            .replace_session(
                LibraryTarget::Create(&dir.path().join("lib-b")),
                |_| Arc::new(|_| {}),
                Services::new(Arc::new(NoBackend)),
                false,
            )
            .unwrap();
        assert_ne!(id_a, id_b);
        assert!(session_a.closing_flag().load(Ordering::Acquire));
        let guard_b = UnusedScanGuard::start(id_b, Some(1));
        assert_eq!(
            exec_unused_cancel(&state, Some(id_a), Some(1))
                .unwrap_err()
                .code,
            AppErrorCode::Conflict
        );
        assert!(!guard_b.flag.load(Ordering::Acquire));
        drop(guard_b);
        assert_eq!(
            exec_sync_status(&session_a, project_id).unwrap_err().code,
            AppErrorCode::Conflict
        );
        assert_eq!(
            exec_unused_scan(&session_a, project_id, UnusedScanGuard::start(id_a, None))
                .unwrap_err()
                .code,
            AppErrorCode::Conflict
        );
        assert_eq!(
            session_for(&state, Some(id_a)).err().unwrap().code,
            AppErrorCode::Conflict
        );
        state.close();
    }
}
