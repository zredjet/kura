//! フロントとやり取りする型。kura-core の型を TypeScript に出せる形（camelCase、specta）にする。

use serde::{Deserialize, Serialize};
use specta::Type;

use kura_core::entries::{EntryPatch, EntryUpdate};
use kura_core::folders::{FolderNode, FolderPatch};
use kura_core::import::{DuplicatePolicy, ImportOptions, ImportPreview, MediaKind, ScanRoot};
use kura_core::items::{
    FolderRef, ItemDetail, ItemPatch, ItemSort, ItemSummary, KindCounts, LibraryCounts,
    SelectionInfo, SortKey, TagRef, TriageScope, TriageSnapshot, UnitRef,
};
use kura_core::jobs::{JobEvent, JobFilter, JobKind, JobRecord, JobState};
use kura_core::library::{
    IntegrityReport, LibraryInfo, LocationCheck, LocationStatus, TrashEmptied, UpgradeEvent,
};
use kura_core::playback::{Container, PlayReport, SupportEntry};
use kura_core::playlist::add::AddSource;
use kura_core::playlist::play::{PlayQueue, PlayRequest, QueueInfo};
use kura_core::playlist::smart::{RuleMatch, SmartRule};
use kura_core::playlist::store::{EntryRow, PlayState, Playlist, PlaylistPatch};
use kura_core::playlist::{
    Entry, EntryTarget, Granularity, LimitKind, PlaylistKind, RepeatMode, UnitMatch,
};
use kura_core::query::QueryCheck;
use kura_core::queue::UnitKey;
use kura_mac::ExternalPlayer;

use crate::commands::asset::{AssetAlphaDto, AssetAnalysisStateDto};
use crate::config::PlayerPrefs;
use kura_core::asset::{Alpha, AnalysisState};
use kura_core::query::suggest::{Suggestion, SuggestionKind};
use kura_core::tags::{TagDetail, TagPatch, TagSuggestion};
use kura_core::unit::{Cover, OrderMode, UnitDetail, UnitKind, UnitPatch, UnitSummary};

/// ライブラリの概要。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryInfoDto {
    pub name: String,
    pub path: String,
    pub item_count: u64,
    pub integrity: Option<IntegrityDto>,
    /// 開いているライブラリセッションの単調増加 ID（同一パスの開き直し・切替直後の遅着イベント識別用）。
    pub session_id: u64,
}

/// 最近開いたライブラリの 1 件（FR-SYS-04）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct RecentLibraryDto {
    pub path: String,
    pub name: String,
    pub last_opened_at: i64,
    pub pinned: bool,
    pub exists: bool,
    pub active: bool,
}

impl LibraryInfoDto {
    /// セッション ID を付けて概要 DTO を組み立てる。
    pub fn from_info(info: LibraryInfo, session_id: u64) -> Self {
        Self {
            name: info.name,
            path: info.path.to_string_lossy().into_owned(),
            item_count: info.item_count,
            integrity: info.integrity.map(Into::into),
            session_id,
        }
    }
}

/// 起動時の整合性チェックの結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityDto {
    pub staging_removed: u64,
    pub missing_files: u64,
    pub orphan_files: u64,
    /// どの表からも参照されない台帳の行の数（M11。docs/data-model.md §4）。
    pub unreferenced_blobs: u64,
    /// GC の照合が合わずにファイルを残したバージョンの数（M12 の段 3。問題には数えない。設定の「いま確認する」だけで数え、起動時は
    /// null）。
    pub kept_versions: Option<u64>,
    /// 7 日とバックアップの条件を満たしたのに、まだ消していない削除待ちのバージョンの数（M12 の段 3。問題には数えない。いま確認する
    /// ときだけ数え、起動時は null）。
    pub overdue_versions: Option<u64>,
}

impl From<IntegrityReport> for IntegrityDto {
    fn from(r: IntegrityReport) -> Self {
        Self {
            staging_removed: r.staging_removed,
            missing_files: r.missing_files,
            orphan_files: r.orphan_files,
            unreferenced_blobs: r.unreferenced_blobs,
            kept_versions: r.kept_versions,
            overdue_versions: r.overdue_versions,
        }
    }
}

/// 前回のライブラリを開いた結果。`info` が空で `lastPath` があれば、前回の場所が見つからなかったか（`error` が空）、
/// 開けなかった（`error` に理由。`code` は `LibraryTooNew`・`NoSpace`・`BackupFailed`・`UpgradeFailed`・`LibraryInUse`
/// （ほかのアプリが開いている）など）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryRestoreDto {
    pub info: Option<LibraryInfoDto>,
    pub last_path: Option<String>,
    /// 前回のライブラリ（か `KURA_LIBRARY`）を開けなかった理由。
    #[specta(optional)]
    pub error: Option<crate::error::AppError>,
}

/// ライブラリの DB を新しいバージョンにする段階（イベント `library://upgrade`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum LibraryUpgradePhase {
    /// 適用し始めた（空きの確認とバックアップの前）。
    Started,
    /// 適用し終えた。
    Finished,
    /// 適用できなかった（失敗した 1 つは戻り、それより前に適用したものは残る。理由と今のバージョンは `error`。開く IPC も同じ理由で
    /// 失敗を返す）。
    Failed,
}

/// ライブラリの DB を新しいバージョンにする通知（イベント `library://upgrade`。M11 の決定 1）。開く IPC（`library_restore`・
/// `library_open`）が終わる前に、同じライブラリについて `started` のあと `finished` か `failed` が 1 つ来る。フロントは
/// `started` から 300ms を超えたら「ライブラリを更新しています」を出す。適用するものがない・新しいライブラリでは来ない。
#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
#[tauri_specta(event_name = "library://upgrade")]
pub struct LibraryUpgradeEvent {
    pub phase: LibraryUpgradePhase,
    /// ライブラリのフォルダ。
    pub path: String,
    /// 適用する前のスキーマのバージョン（user_version）。
    pub from_version: u32,
    /// 適用したあとのバージョン。
    pub to_version: u32,
    /// DB の大きさ（バイト。`started` だけ）。
    pub db_bytes: Option<u64>,
    /// 始まりからの時間（ミリ秒。`finished`・`failed` だけ）。
    pub elapsed_ms: Option<f64>,
    /// 適用できなかった理由（`failed` だけ）。
    pub error: Option<crate::error::AppError>,
}

impl From<&UpgradeEvent> for LibraryUpgradeEvent {
    fn from(event: &UpgradeEvent) -> Self {
        let version = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
        let base = |phase, path: &std::path::Path, from, to| Self {
            phase,
            path: path.to_string_lossy().into_owned(),
            from_version: version(from),
            to_version: version(to),
            db_bytes: None,
            elapsed_ms: None,
            error: None,
        };
        match event {
            UpgradeEvent::Started {
                path,
                from,
                to,
                db_bytes,
            } => Self {
                db_bytes: Some(*db_bytes),
                ..base(LibraryUpgradePhase::Started, path, *from, *to)
            },
            UpgradeEvent::Finished { path, from, to, ms } => Self {
                elapsed_ms: Some(*ms),
                ..base(LibraryUpgradePhase::Finished, path, *from, *to)
            },
            UpgradeEvent::Failed {
                path,
                from,
                to,
                ms,
                error,
            } => Self {
                elapsed_ms: Some(*ms),
                error: Some(kura_core::CoreError::Upgrade(error.clone()).into()),
                ..base(LibraryUpgradePhase::Failed, path, *from, *to)
            },
        }
    }
}

/// 場所の状態。
#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum LocationStatusDto {
    New,
    ExistingLibrary,
    Occupied,
}

/// ライブラリを置く場所の確認結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LocationCheckDto {
    pub path: String,
    pub status: LocationStatusDto,
    pub sync_service: Option<String>,
}

impl From<LocationCheck> for LocationCheckDto {
    fn from(c: LocationCheck) -> Self {
        Self {
            path: c.path.to_string_lossy().into_owned(),
            status: match c.status {
                LocationStatus::New => LocationStatusDto::New,
                LocationStatus::ExistingLibrary => LocationStatusDto::ExistingLibrary,
                LocationStatus::Occupied => LocationStatusDto::Occupied,
            },
            sync_service: c.sync_service,
        }
    }
}

/// ドロップされたもの。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ScanRootDto {
    pub name: String,
    pub is_dir: bool,
}

impl From<ScanRoot> for ScanRootDto {
    fn from(r: ScanRoot) -> Self {
        Self {
            name: r.name,
            is_dir: r.is_dir,
        }
    }
}

/// 取り込み前の確認。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreviewDto {
    pub total: u64,
    pub images: u64,
    pub videos: u64,
    pub audios: u64,
    pub fonts: u64,
    pub models: u64,
    pub total_bytes: u64,
    pub duplicates: u64,
    pub skipped: u64,
    pub roots: Vec<ScanRootDto>,
    pub subfolders: u64,
    pub sample_dirs: Vec<String>,
    pub errors: u64,
}

impl From<ImportPreview> for ImportPreviewDto {
    fn from(p: ImportPreview) -> Self {
        Self {
            total: p.total,
            images: p.kinds.image,
            videos: p.kinds.video,
            audios: p.kinds.audio,
            fonts: p.kinds.font,
            models: p.kinds.model,
            total_bytes: p.total_bytes,
            duplicates: p.duplicates,
            skipped: p.skipped,
            roots: p.roots.into_iter().map(Into::into).collect(),
            subfolders: p.subfolders,
            sample_dirs: p.sample_dirs,
            errors: p.errors,
        }
    }
}

/// 重複の扱い。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum DuplicatePolicyDto {
    #[default]
    AddMemberships,
    Ignore,
}

/// 取り込みオプション。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ImportOptionsDto {
    pub dest_folder_id: Option<i64>,
    pub reproduce_folders: bool,
    pub folder_names_as_tags: bool,
    pub units_per_folder: bool,
    pub file_info_tags: bool,
    pub tags: Vec<String>,
    pub duplicates: DuplicatePolicyDto,
}

impl From<ImportOptionsDto> for ImportOptions {
    fn from(o: ImportOptionsDto) -> Self {
        Self {
            dest_folder_id: o.dest_folder_id,
            reproduce_folders: o.reproduce_folders,
            folder_names_as_tags: o.folder_names_as_tags,
            units_per_folder: o.units_per_folder,
            file_info_tags: o.file_info_tags,
            tags: o.tags,
            duplicates: match o.duplicates {
                DuplicatePolicyDto::AddMemberships => DuplicatePolicy::AddMemberships,
                DuplicatePolicyDto::Ignore => DuplicatePolicy::Ignore,
            },
        }
    }
}

/// 書き出しの結果（`JobProgress.resultJson` を読むときの型。ADR-120）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ExportResultDto {
    /// 書き出し先のフォルダ。
    pub dest: String,
    pub total: u64,
    pub exported: u64,
    pub failed: u64,
    /// 形式を変えて書いた数（M15 段 3。それより前の結果にはない）。
    #[specta(optional)]
    pub converted: Option<u64>,
    /// Kura が書いた記録どおりのファイルを置き換えた数（内容が同じで書かなかったものを含む。M15 段 3）。
    #[specta(optional)]
    pub replaced: Option<u64>,
    /// スキップした数（ゴミ箱の中のアイテム。M15 段 3）。
    #[specta(optional)]
    pub skipped: Option<u64>,
    /// 書いた JSON の名前（終わったとき。添えない設定なら null）。
    pub manifest: Option<String>,
}

/// ライブラリの容量（サイドバーの下・設定画面）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryUsageDto {
    /// ライブラリのファイルの合計（ゴミ箱を含む）。
    pub library_bytes: u64,
    /// ライブラリのあるボリュームの容量と空き（読めなければ空）。
    pub volume_total_bytes: Option<u64>,
    pub volume_available_bytes: Option<u64>,
}

/// 内容から作ったキャッシュの大きさ（設定の「容量」の行。M11 の決定 4 で ADR-122 を広げる）。ファイルを数えるので、
/// サイドバーの `library_usage` とは別に、設定の画面を開いたときだけ読む。ゴミ箱のアイテムも含む。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCacheUsageDto {
    /// サムネイル（`thumbs/` の JPEG・PNG）と音楽のジャケット（`art/`）のバイト数とファイルの数。
    pub thumbs_bytes: u64,
    pub thumbs_files: u64,
    /// 音声の波形のレベル（`peaks/`）。
    pub peaks_bytes: u64,
    pub peaks_files: u64,
    /// アニメのストリップ（`anim/`）。
    pub anim_bytes: u64,
    pub anim_files: u64,
}

impl From<kura_core::media::usage::CacheUsage> for LibraryCacheUsageDto {
    fn from(u: kura_core::media::usage::CacheUsage) -> Self {
        Self {
            thumbs_bytes: u.thumbs.bytes,
            thumbs_files: u.thumbs.files,
            peaks_bytes: u.peaks.bytes,
            peaks_files: u.peaks.files,
            anim_bytes: u.anim.bytes,
            anim_files: u.anim.files,
        }
    }
}

#[cfg(test)]
mod cache_usage_tests {
    use kura_core::media::usage::{CacheUsage, DirUsage};

    use super::LibraryCacheUsageDto;

    /// フロント（設定の「容量」）へは camelCase の 6 つの数で送る。
    #[test]
    fn cache_usage_serializes_for_the_front() {
        let dto = LibraryCacheUsageDto::from(CacheUsage {
            thumbs: DirUsage {
                bytes: 1_234,
                files: 4,
            },
            peaks: DirUsage {
                bytes: 56,
                files: 1,
            },
            anim: DirUsage { bytes: 0, files: 0 },
        });
        assert_eq!(
            serde_json::to_value(&dto).unwrap(),
            serde_json::json!({
                "thumbsBytes": 1_234, "thumbsFiles": 4, "peaksBytes": 56, "peaksFiles": 1,
                "animBytes": 0, "animFiles": 0
            })
        );
    }
}

/// 取得済みの記録の状態（設定画面。ADR-95）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveStatusDto {
    pub tool: ToolDto,
    /// 記録の件数（読めなければ空）。
    pub entries: Option<u64>,
    pub size_bytes: u64,
}

impl From<kura_core::download::archive::ArchiveStatus> for ArchiveStatusDto {
    fn from(a: kura_core::download::archive::ArchiveStatus) -> Self {
        Self {
            tool: a.tool.into(),
            entries: a.entries,
            size_bytes: a.size_bytes,
        }
    }
}

/// DB のバックアップ 1 つ（FR-SYS-03。ADR-121）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct BackupDto {
    pub name: String,
    pub path: String,
    pub created_at: i64,
    pub size_bytes: u64,
}

impl From<kura_core::library::backup::BackupInfo> for BackupDto {
    fn from(b: kura_core::library::backup::BackupInfo) -> Self {
        Self {
            name: b.name,
            path: b.path.display().to_string(),
            created_at: b.created_at,
            size_bytes: b.size_bytes,
        }
    }
}

/// 取り込みの結果（`JobProgress.resultJson` を読むときの型）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ImportResultDto {
    pub cursor: u64,
    pub total: u64,
    pub added: u64,
    pub duplicates: u64,
    /// 対応していない形式・空のファイルの数（`rejected` を含む）。
    pub skipped: u64,
    pub failed: u64,
    pub failures: Vec<ImportFailureDto>,
    /// 拡張子は対応しているが内容が違うので取り込まなかったもの（Aseprite でない `.ase` など）と理由。
    /// M11 より前の結果にはない。
    #[specta(optional)]
    pub rejected: Vec<ImportFailureDto>,
}

/// 取り込みに失敗したファイル。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ImportFailureDto {
    pub path: String,
    pub reason: String,
}

/// ジョブの種類（analyze は M11 の解析。取り込み・サムネイル・保存に譲る。edit は M12 の編集の保存、gc は M12 の段 3 の
/// 置き換えたバージョンのファイルの片付け、batch は M14 の一括加工）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum JobKindDto {
    Import,
    Thumbnail,
    Proxy,
    Download,
    Capture,
    Export,
    Analyze,
    Edit,
    Gc,
    Batch,
    /// プロジェクトの再照合（M15 段 2）。
    Project,
    /// 退役する読み取り側の記録をアンカーへ移す（M16 段 5）。
    Retire,
    /// 知覚ハッシュ計算のバックフィル（M30）。
    Phash,
}

impl From<JobKind> for JobKindDto {
    fn from(k: JobKind) -> Self {
        match k {
            JobKind::Import => Self::Import,
            JobKind::Thumbnail => Self::Thumbnail,
            JobKind::Proxy => Self::Proxy,
            JobKind::Download => Self::Download,
            JobKind::Capture => Self::Capture,
            JobKind::Export => Self::Export,
            JobKind::Analyze => Self::Analyze,
            JobKind::Edit => Self::Edit,
            JobKind::Gc => Self::Gc,
            JobKind::Batch => Self::Batch,
            JobKind::Project => Self::Project,
            JobKind::Retire => Self::Retire,
            JobKind::Phash => Self::Phash,
        }
    }
}

impl From<JobKindDto> for JobKind {
    fn from(k: JobKindDto) -> Self {
        match k {
            JobKindDto::Import => Self::Import,
            JobKindDto::Thumbnail => Self::Thumbnail,
            JobKindDto::Proxy => Self::Proxy,
            JobKindDto::Download => Self::Download,
            JobKindDto::Capture => Self::Capture,
            JobKindDto::Export => Self::Export,
            JobKindDto::Analyze => Self::Analyze,
            JobKindDto::Edit => Self::Edit,
            JobKindDto::Gc => Self::Gc,
            JobKindDto::Batch => Self::Batch,
            JobKindDto::Project => Self::Project,
            JobKindDto::Retire => Self::Retire,
            JobKindDto::Phash => Self::Phash,
        }
    }
}

/// ジョブの状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum JobStateDto {
    Queued,
    Running,
    Paused,
    Done,
    Failed,
    Canceled,
}

impl From<JobState> for JobStateDto {
    fn from(s: JobState) -> Self {
        match s {
            JobState::Queued => Self::Queued,
            JobState::Running => Self::Running,
            JobState::Paused => Self::Paused,
            JobState::Done => Self::Done,
            JobState::Failed => Self::Failed,
            JobState::Canceled => Self::Canceled,
        }
    }
}

impl From<JobStateDto> for JobState {
    fn from(s: JobStateDto) -> Self {
        match s {
            JobStateDto::Queued => Self::Queued,
            JobStateDto::Running => Self::Running,
            JobStateDto::Paused => Self::Paused,
            JobStateDto::Done => Self::Done,
            JobStateDto::Failed => Self::Failed,
            JobStateDto::Canceled => Self::Canceled,
        }
    }
}

/// ジョブ 1 件。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct JobDto {
    pub id: i64,
    pub kind: JobKindDto,
    pub state: JobStateDto,
    pub progress: Option<f64>,
    pub message: Option<String>,
    pub error_code: Option<String>,
    pub result_json: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl From<JobRecord> for JobDto {
    fn from(r: JobRecord) -> Self {
        Self {
            id: r.id,
            kind: r.kind.into(),
            state: r.state.into(),
            progress: r.progress,
            message: r.message,
            error_code: r.error_code,
            result_json: r.result_json,
            created_at: r.created_at,
            started_at: r.started_at,
            finished_at: r.finished_at,
        }
    }
}

/// ジョブ一覧の絞り込み。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct JobFilterDto {
    pub kinds: Vec<JobKindDto>,
    pub states: Vec<JobStateDto>,
    pub limit: Option<u32>,
}

impl From<JobFilterDto> for JobFilter {
    fn from(f: JobFilterDto) -> Self {
        Self {
            kinds: f.kinds.into_iter().map(Into::into).collect(),
            states: f.states.into_iter().map(Into::into).collect(),
            limit: f.limit,
        }
    }
}

/// ジョブの進捗（イベント `job://progress`）。
#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
#[tauri_specta(event_name = "job://progress")]
pub struct JobProgress {
    pub id: i64,
    /// この進捗イベントを発行したライブラリセッションの単調増加 ID。
    pub session_id: u64,
    pub kind: JobKindDto,
    pub state: JobStateDto,
    pub progress: Option<f64>,
    pub message: Option<String>,
    pub result_json: Option<String>,
}

impl JobProgress {
    /// セッション ID を付けて進捗イベント DTO を組み立てる。
    pub fn from_event(e: JobEvent, session_id: u64) -> Self {
        Self {
            id: e.id,
            session_id,
            kind: e.kind.into(),
            state: e.state.into(),
            progress: e.progress,
            message: e.message,
            result_json: e.result_json,
        }
    }
}

/// 一覧の 1 件（グリッドのタイル）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemSummaryDto {
    pub id: i64,
    /// BLAKE3 の 16 進（`kura://localhost/thumb/{hash}/s` などに使う）。
    pub hash: String,
    pub ext: String,
    pub kind: ItemKindDto,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub duration_ms: Option<i64>,
    pub size_bytes: i64,
    pub title: String,
    pub rating: i64,
    pub source_site: Option<String>,
    pub imported_at: i64,
    pub captured_at: Option<i64>,
    /// `pending` / `ready` / `stale` / `failed`。`ready` と `stale`（作り直すまで今の画像を出す）のときサムネイルがある。
    pub thumb_state: String,
    pub proxy_state: String,
    pub last_played_at: Option<i64>,
    /// サムネイルを作り直した回数（`thumbUrl` の `rev`。0 より大きければ URL に `?r=`）。
    pub thumb_rev: i64,
    /// 解析の進み具合（`pending` のものは、解析のジョブが進んだら取り直す）。
    pub analysis_state: AssetAnalysisStateDto,
    /// 解析で分かった透過（未解析・画像でなければ null）。`binary`・`partial` なら市松模様を敷く。
    pub alpha: Option<AssetAlphaDto>,
    /// ドット絵として表示するか（実効値：設定 ?? 自動の判定 ?? 偽）。広げるときだけ最近傍。
    pub pixel_art: bool,
    /// ドット絵の設定（null は自動）。右クリックの「ドット絵として表示」のチェックに使う。
    pub pixel_art_setting: Option<bool>,
    /// アニメとして回せるか（コマが 2 つ以上か、格子を設定してある）。
    pub animated: bool,
    /// コマの数（格子があればバンドで使う数）。タイルの「8 コマ」。
    pub frame_count: Option<u32>,
    /// ループ点がある音声か。
    pub has_loop: bool,
}

impl From<Alpha> for AssetAlphaDto {
    fn from(a: Alpha) -> Self {
        match a {
            Alpha::None => Self::None,
            Alpha::Binary => Self::Binary,
            Alpha::Partial => Self::Partial,
        }
    }
}

impl From<AnalysisState> for AssetAnalysisStateDto {
    fn from(s: AnalysisState) -> Self {
        match s {
            AnalysisState::Pending => Self::Pending,
            AnalysisState::Ready => Self::Ready,
            AnalysisState::Failed => Self::Failed,
            AnalysisState::NotNeeded => Self::NotNeeded,
        }
    }
}

impl From<ItemSummary> for ItemSummaryDto {
    fn from(i: ItemSummary) -> Self {
        Self {
            id: i.id,
            hash: i.hash,
            ext: i.ext,
            kind: i.kind.into(),
            width: i.width,
            height: i.height,
            duration_ms: i.duration_ms,
            size_bytes: i.size_bytes,
            title: i.title,
            rating: i.rating,
            source_site: i.source_site,
            imported_at: i.imported_at,
            captured_at: i.captured_at,
            thumb_state: i.thumb_state,
            proxy_state: i.proxy_state,
            last_played_at: i.last_played_at,
            thumb_rev: i.thumb_rev,
            analysis_state: i.analysis_state.into(),
            alpha: i.alpha.map(Into::into),
            pixel_art: i.pixel_art,
            pixel_art_setting: i.pixel_art_setting,
            animated: i.animated,
            frame_count: i.frame_count,
            has_loop: i.has_loop,
        }
    }
}

/// タグ。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagRefDto {
    pub id: i64,
    pub namespace: String,
    pub name: String,
    /// 色のトークン名（`blue` / `violet` / `amber` / `teal`）。
    pub color: Option<String>,
}

impl From<TagRef> for TagRefDto {
    fn from(t: TagRef) -> Self {
        Self {
            id: t.id,
            namespace: t.namespace,
            name: t.name,
            color: t.color,
        }
    }
}

/// 所属する仮想フォルダ（いちばん上からのパス）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FolderRefDto {
    pub id: i64,
    pub path: Vec<String>,
}

impl From<FolderRef> for FolderRefDto {
    fn from(f: FolderRef) -> Self {
        Self {
            id: f.id,
            path: f.path,
        }
    }
}

/// 所属するユニット。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnitRefDto {
    pub id: i64,
    pub name: String,
    pub kind: UnitKindDto,
}

impl From<UnitRef> for UnitRefDto {
    fn from(u: UnitRef) -> Self {
        Self {
            id: u.id,
            name: u.name,
            kind: u.kind.into(),
        }
    }
}

/// インスペクタ用の詳細。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemDetailDto {
    pub item: ItemSummaryDto,
    pub mime: Option<String>,
    pub codec_info: Option<String>,
    pub original_name: String,
    pub original_path: Option<String>,
    pub source_url: Option<String>,
    pub note: Option<String>,
    pub trashed_at: Option<i64>,
    pub tags: Vec<TagRefDto>,
    pub folders: Vec<FolderRefDto>,
    pub units: Vec<UnitRefDto>,
}

impl From<ItemDetail> for ItemDetailDto {
    fn from(d: ItemDetail) -> Self {
        Self {
            item: d.summary.into(),
            mime: d.mime,
            codec_info: d.codec_info,
            original_name: d.original_name,
            original_path: d.original_path,
            source_url: d.source_url,
            note: d.note,
            trashed_at: d.trashed_at,
            tags: d.tags.into_iter().map(Into::into).collect(),
            folders: d.folders.into_iter().map(Into::into).collect(),
            units: d.units.into_iter().map(Into::into).collect(),
        }
    }
}

/// 仮想フォルダ 1 つ。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FolderNodeDto {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub color: Option<String>,
    pub pos: f64,
    /// 件数（子孫フォルダを含む。`folders_tree(withCounts)` のときだけ）。
    pub count: Option<i64>,
    /// このフォルダを参照する folder ユニット。
    pub unit_id: Option<i64>,
}

impl From<FolderNode> for FolderNodeDto {
    fn from(n: FolderNode) -> Self {
        Self {
            id: n.id,
            parent_id: n.parent_id,
            name: n.name,
            color: n.color,
            pos: n.pos,
            count: None,
            unit_id: n.unit_id,
        }
    }
}

/// 空文字を「消す」として読む（色・メモなど）。
fn clearable(value: Option<String>) -> Option<Option<String>> {
    value.map(|v| (!v.trim().is_empty()).then_some(v))
}

/// フォルダの変更（省略した項目は変えない。`color` の空文字は色を外す）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct FolderPatchDto {
    pub name: Option<String>,
    pub color: Option<String>,
}

impl From<FolderPatchDto> for FolderPatch {
    fn from(p: FolderPatchDto) -> Self {
        Self {
            name: p.name,
            color: clearable(p.color),
        }
    }
}

/// サイドバーの「ライブラリ」の件数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LibraryCountsDto {
    pub all: i64,
    pub recent: i64,
    pub unsorted: i64,
    pub untagged: i64,
    pub trash: i64,
    /// キャプチャで取り込んだもの。
    pub captures: i64,
}

impl From<LibraryCounts> for LibraryCountsDto {
    fn from(c: LibraryCounts) -> Self {
        Self {
            all: c.all,
            recent: c.recent,
            unsorted: c.unsorted,
            untagged: c.untagged,
            trash: c.trash,
            captures: c.captures,
        }
    }
}

/// 一覧の種類（`items_query_ids` の引数。生バイトのコマンドなので TS の型は `src/ipc/items.ts` に書く）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ItemViewDto {
    All,
    Recent,
    Unsorted,
    Untagged,
    Random {
        seed: u64,
    },
    Trash,
    Folder {
        id: i64,
    },
    Unit {
        id: i64,
    },
    Smart {
        id: i64,
    },
    /// 登録したプロジェクトで今使っている素材（M15 段 6）。
    Project {
        id: i64,
    },
}

/// トリアージ（未整理の仕分け）の絞り込みプリセット（M28-1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum TriageScopeDto {
    Unsorted,
    Untagged,
    Unrated,
    Unfoldered,
}

impl From<TriageScopeDto> for TriageScope {
    fn from(scope: TriageScopeDto) -> Self {
        match scope {
            TriageScopeDto::Unsorted => TriageScope::Unsorted,
            TriageScopeDto::Untagged => TriageScope::Untagged,
            TriageScopeDto::Unrated => TriageScope::Unrated,
            TriageScopeDto::Unfoldered => TriageScope::Unfoldered,
        }
    }
}

/// トリアージのキューのスナップショット結果（M28-1）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TriageSnapshotDto {
    pub ids: Vec<i64>,
    pub total: u64,
    pub truncated: bool,
}

impl From<TriageSnapshot> for TriageSnapshotDto {
    fn from(snapshot: TriageSnapshot) -> Self {
        Self {
            ids: snapshot.ids,
            total: snapshot.total,
            truncated: snapshot.truncated,
        }
    }
}

/// 並び順（`items_query_ids` の引数、プレイリストの並び順）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemSortDto {
    pub key: SortKeyDto,
    pub desc: bool,
}

/// 並べる基準。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SortKeyDto {
    Imported,
    Captured,
    Name,
    Rating,
    Duration,
    Size,
}

impl From<ItemSort> for ItemSortDto {
    fn from(s: ItemSort) -> Self {
        Self {
            key: match s.key {
                SortKey::Imported => SortKeyDto::Imported,
                SortKey::Captured => SortKeyDto::Captured,
                SortKey::Name => SortKeyDto::Name,
                SortKey::Rating => SortKeyDto::Rating,
                SortKey::Duration => SortKeyDto::Duration,
                SortKey::Size => SortKeyDto::Size,
            },
            desc: s.desc,
        }
    }
}

impl From<ItemSortDto> for ItemSort {
    fn from(s: ItemSortDto) -> Self {
        Self {
            key: match s.key {
                SortKeyDto::Imported => SortKey::Imported,
                SortKeyDto::Captured => SortKey::Captured,
                SortKeyDto::Name => SortKey::Name,
                SortKeyDto::Rating => SortKey::Rating,
                SortKeyDto::Duration => SortKey::Duration,
                SortKeyDto::Size => SortKey::Size,
            },
            desc: s.desc,
        }
    }
}

/// 解析のエラー（位置は入力の UTF-16 の文字位置）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ParseErrorDto {
    pub start: u32,
    pub end: u32,
    pub message: String,
}

/// チップに分けた条件。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ClauseDto {
    pub start: u32,
    pub end: u32,
    pub text: String,
    pub negated: bool,
    /// フィールドの条件なら英語名（`type` など）。
    pub field: Option<String>,
}

/// 種類ごとの件数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct KindCountsDto {
    pub image: u64,
    pub video: u64,
    pub audio: u64,
    pub font: u64,
    pub model: u64,
    pub total: u64,
}

impl From<KindCounts> for KindCountsDto {
    fn from(c: KindCounts) -> Self {
        Self {
            image: c.image,
            video: c.video,
            audio: c.audio,
            font: c.font,
            model: c.model,
            total: c.total(),
        }
    }
}

/// パレットに出す解析の結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct QueryCheckDto {
    pub error: Option<ParseErrorDto>,
    pub clauses: Vec<ClauseDto>,
    pub counts: Option<KindCountsDto>,
    /// 解析の事実（透過・ループ・ラウドネスなど）を使う条件のとき、解析がまだで一致が決まっていない件数
    /// （パレットの「未解析 N 件」）。使わない条件・解析できない入力では null。
    pub unanalyzed: Option<u64>,
}

fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl From<QueryCheck> for QueryCheckDto {
    fn from(c: QueryCheck) -> Self {
        Self {
            error: c.error.map(|e| ParseErrorDto {
                start: to_u32(e.start),
                end: to_u32(e.end),
                message: e.message,
            }),
            clauses: c
                .clauses
                .into_iter()
                .map(|c| ClauseDto {
                    start: to_u32(c.start),
                    end: to_u32(c.end),
                    text: c.text,
                    negated: c.negated,
                    field: c.field.map(str::to_string),
                })
                .collect(),
            counts: c.counts.map(Into::into),
            unanalyzed: c.unanalyzed,
        }
    }
}

/// 検索のフィールドの名前（bindings の定数 `QUERY_FIELD_NAMES`。docs/search-query.md §3）。
/// フロントの clauses.ts・ruleRows.ts はこの表で「フィールドの条件か、名前空間付きのタグか」を見分ける。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct QueryFieldNameDto {
    /// 英語名（AST の `field`・`ClauseDto.field`）。
    pub field: String,
    /// 入力で使える名前（日本語・英語。英語は大文字小文字を問わない）。
    pub names: Vec<String>,
}

/// フィールドの名前の表（`kura_core::query::FIELDS` の順）。
pub fn query_field_names() -> Vec<QueryFieldNameDto> {
    kura_core::query::FIELDS
        .iter()
        .map(|f| QueryFieldNameDto {
            field: f.key.to_string(),
            names: f.names.iter().map(|n| (*n).to_string()).collect(),
        })
        .collect()
}

/// 種類の検索の語（bindings の定数 `QUERY_KIND_WORDS`。`種類:フォント` の「フォント」）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct QueryKindWordDto {
    pub kind: ItemKindDto,
    pub word: String,
}

/// 種類の検索の語の表（`kura_core::query::KIND_WORDS` の順）。
pub fn query_kind_words() -> Vec<QueryKindWordDto> {
    kura_core::query::KIND_WORDS
        .iter()
        .map(|(word, kind)| QueryKindWordDto {
            kind: (*kind).into(),
            word: (*word).to_string(),
        })
        .collect()
}

/// 半角と同じに扱う記号（bindings の定数 `QUERY_SYMBOLS`。字句解析の表）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct QuerySymbolDto {
    pub from: String,
    pub to: String,
}

/// 記号の表（`kura_core::query::SYMBOLS` の順）。
pub fn query_symbols() -> Vec<QuerySymbolDto> {
    kura_core::query::SYMBOLS
        .iter()
        .map(|(from, to)| QuerySymbolDto {
            from: from.to_string(),
            to: to.to_string(),
        })
        .collect()
}

/// 解析の失敗の理由（bindings の定数 `ANALYSIS_ERROR_CODES`。`AssetFactsDto.errorCode` の値。
/// `kura_core::analysis::store::error_code::ALL` の順）。フロントは理由ごとの文言（`ja.asset.failureReasons`）と照合する。
pub fn analysis_error_codes() -> Vec<String> {
    kura_core::analysis::store::error_code::ALL
        .iter()
        .map(|code| (*code).to_string())
        .collect()
}

/// 候補の種類。
#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum SuggestionKindDto {
    Tag,
    Field,
    Value,
    Saved,
}

/// パレットの候補。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionDto {
    pub kind: SuggestionKindDto,
    /// 入力中の語と置き換える文字列（保存済みの検索は、その条件）。
    pub insert: String,
    /// 前に薄く出す部分（名前空間・フィールド名）。
    pub prefix: String,
    pub label: String,
    pub detail: Option<String>,
    pub count: Option<i64>,
    /// 保存済みの検索の ID。
    pub id: Option<i64>,
}

impl From<Suggestion> for SuggestionDto {
    fn from(s: Suggestion) -> Self {
        Self {
            kind: match s.kind {
                SuggestionKind::Tag => SuggestionKindDto::Tag,
                SuggestionKind::Field => SuggestionKindDto::Field,
                SuggestionKind::Value => SuggestionKindDto::Value,
                SuggestionKind::Saved => SuggestionKindDto::Saved,
            },
            insert: s.insert,
            prefix: s.prefix,
            label: s.label,
            detail: s.detail,
            count: s.count,
            id: s.id,
        }
    }
}

/// スマートフォルダ。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SmartFolderDto {
    pub id: i64,
    pub name: String,
    pub query: String,
    /// 一致する件数（`withCounts` のときだけ）。
    pub count: Option<i64>,
}

/// アイテムの変更（省略した項目は変えない。`note` の空文字はメモを消す）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ItemPatchDto {
    pub title: Option<String>,
    pub rating: Option<i64>,
    pub note: Option<String>,
}

impl From<ItemPatchDto> for ItemPatch {
    fn from(p: ItemPatchDto) -> Self {
        Self {
            title: p.title,
            rating: p.rating,
            note: clearable(p.note),
        }
    }
}

/// 選択（アイテムとユニット）にまとめて付ける評価・メモ・タグ（`note` の空文字はメモを消す）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct EntryPatchDto {
    pub rating: Option<i64>,
    pub note: Option<String>,
    pub add_tags: Vec<String>,
    pub remove_tags: Vec<i64>,
}

impl From<EntryPatchDto> for EntryPatch {
    fn from(p: EntryPatchDto) -> Self {
        Self {
            rating: p.rating,
            note: clearable(p.note),
            add_tags: p.add_tags,
            remove_tags: p.remove_tags,
        }
    }
}

/// まとめて変えた結果：変えたアイテムと、そのうちユニットのメンバーの数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EntriesUpdatedDto {
    pub item_ids: Vec<i64>,
    pub members: u32,
}

impl From<EntryUpdate> for EntriesUpdatedDto {
    fn from(u: EntryUpdate) -> Self {
        Self {
            item_ids: u.item_ids,
            members: u32::try_from(u.members).unwrap_or(u32::MAX),
        }
    }
}

/// タグと、付いている件数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagCountDto {
    pub tag: TagRefDto,
    pub count: u32,
}

/// フォルダと、入っている件数。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct FolderCountDto {
    pub folder: FolderRefDto,
    pub count: u32,
}

/// 複数選択のインスペクタに出す集計。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SelectionInfoDto {
    pub count: u32,
    /// 全件の評価が同じならその値。
    pub rating: Option<i64>,
    /// 全件のメモが同じか。
    pub same_note: bool,
    /// 全件が同じときのメモ。
    pub note: Option<String>,
    pub tags: Vec<TagCountDto>,
    pub folders: Vec<FolderCountDto>,
}

impl From<SelectionInfo> for SelectionInfoDto {
    fn from(s: SelectionInfo) -> Self {
        let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        Self {
            count: count(s.count),
            rating: s.rating,
            same_note: s.note.is_some(),
            note: s.note.flatten(),
            tags: s
                .tags
                .into_iter()
                .map(|(tag, n)| TagCountDto {
                    tag: tag.into(),
                    count: count(n),
                })
                .collect(),
            folders: s
                .folders
                .into_iter()
                .map(|(folder, n)| FolderCountDto {
                    folder: folder.into(),
                    count: count(n),
                })
                .collect(),
        }
    }
}

/// ゴミ箱を空にした結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TrashEmptiedDto {
    pub items: u64,
    pub bytes: u64,
    pub failed: u64,
}

impl From<TrashEmptied> for TrashEmptiedDto {
    fn from(t: TrashEmptied) -> Self {
        Self {
            items: t.items,
            bytes: t.bytes,
            failed: t.failed,
        }
    }
}

/// タグの候補。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagSuggestionDto {
    pub tag: TagRefDto,
    pub count: i64,
    /// 別名で一致したときの別名。
    pub alias: Option<String>,
}

impl From<TagSuggestion> for TagSuggestionDto {
    fn from(s: TagSuggestion) -> Self {
        Self {
            tag: s.tag.into(),
            count: s.count,
            alias: s.alias,
        }
    }
}

/// タグの一覧の 1 行（タグの一覧の画面）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagListEntryDto {
    pub tag: TagRefDto,
    /// 付いているアイテムの数（ゴミ箱を除く）。
    pub items: i64,
    /// そのうち、ダウンロード・キャプチャで自動で付いたもの。
    pub auto: i64,
    /// 付いているユニットの数。
    pub units: i64,
    /// このタグで絞り込む検索の条件（「作者:KR」など）。
    pub clause: String,
}

impl From<kura_core::tags::TagListEntry> for TagListEntryDto {
    fn from(e: kura_core::tags::TagListEntry) -> Self {
        let clause = kura_core::query::suggest::tag_clause(&e.tag.namespace, &e.tag.name);
        Self {
            tag: e.tag.into(),
            items: e.items,
            auto: e.auto,
            units: e.units,
            clause,
        }
    }
}

/// タグの編集画面の内容。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TagDetailDto {
    pub tag: TagRefDto,
    pub count: i64,
    pub aliases: Vec<String>,
    pub parents: Vec<TagRefDto>,
    pub children: Vec<TagRefDto>,
}

impl From<TagDetail> for TagDetailDto {
    fn from(d: TagDetail) -> Self {
        Self {
            tag: d.tag.into(),
            count: d.count,
            aliases: d.aliases,
            parents: d.parents.into_iter().map(Into::into).collect(),
            children: d.children.into_iter().map(Into::into).collect(),
        }
    }
}

/// タグの変更（省略した項目は変えない。`color` の空文字は色を外す。`aliases`・`parents` は置き換え）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct TagPatchDto {
    pub namespace: Option<String>,
    pub name: Option<String>,
    pub color: Option<String>,
    pub aliases: Option<Vec<String>>,
    pub parents: Option<Vec<i64>>,
}

impl From<TagPatchDto> for TagPatch {
    fn from(p: TagPatchDto) -> Self {
        Self {
            namespace: p.namespace,
            name: p.name,
            color: clearable(p.color),
            aliases: p.aliases,
            parents: p.parents,
        }
    }
}

/// ユニットの種類（`set` = ファイル群、`folder` = フォルダ群）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum UnitKindDto {
    Set,
    Folder,
}

impl From<UnitKind> for UnitKindDto {
    fn from(k: UnitKind) -> Self {
        match k {
            UnitKind::Set => Self::Set,
            UnitKind::Folder => Self::Folder,
        }
    }
}

impl From<UnitKindDto> for UnitKind {
    fn from(k: UnitKindDto) -> Self {
        match k {
            UnitKindDto::Set => Self::Set,
            UnitKindDto::Folder => Self::Folder,
        }
    }
}

/// ユニットのメンバーの並び順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum OrderModeDto {
    Manual,
    Name,
    Imported,
    Captured,
    Duration,
}

impl From<OrderMode> for OrderModeDto {
    fn from(m: OrderMode) -> Self {
        match m {
            OrderMode::Manual => Self::Manual,
            OrderMode::Name => Self::Name,
            OrderMode::Imported => Self::Imported,
            OrderMode::Captured => Self::Captured,
            OrderMode::Duration => Self::Duration,
        }
    }
}

impl From<OrderModeDto> for OrderMode {
    fn from(m: OrderModeDto) -> Self {
        match m {
            OrderModeDto::Manual => Self::Manual,
            OrderModeDto::Name => Self::Name,
            OrderModeDto::Imported => Self::Imported,
            OrderModeDto::Captured => Self::Captured,
            OrderModeDto::Duration => Self::Duration,
        }
    }
}

/// ユニットの表紙。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CoverDto {
    pub item_id: i64,
    pub hash: String,
    pub kind: ItemKindDto,
    pub thumb_state: String,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// サムネイルを作り直した回数（アイテムの概要の `thumbRev` と同じ）。
    pub thumb_rev: i64,
    /// 解析の進み具合（`pending` なら解析のジョブが進んだら取り直す）。
    pub analysis_state: AssetAnalysisStateDto,
    /// 解析で分かった透過（市松模様）。
    pub alpha: Option<AssetAlphaDto>,
    /// ドット絵として表示するか（実効値）。
    pub pixel_art: bool,
}

impl From<Cover> for CoverDto {
    fn from(c: Cover) -> Self {
        Self {
            item_id: c.item_id,
            hash: c.hash,
            kind: c.kind.into(),
            thumb_state: c.thumb_state,
            width: c.width,
            height: c.height,
            thumb_rev: c.thumb_rev,
            analysis_state: c.analysis_state.into(),
            alpha: c.alpha.map(Into::into),
            pixel_art: c.pixel_art,
        }
    }
}

/// グリッドのタイルに出すユニットの要約。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnitSummaryDto {
    pub id: i64,
    pub kind: UnitKindDto,
    pub name: String,
    pub cover: Option<CoverDto>,
    pub count: i64,
    /// 音楽・動画は長さ、画像は表示時間の合計（ミリ秒）。
    pub duration_ms: i64,
    /// メンバーの種類（`ITEM_KINDS` の順）。
    pub kinds: Vec<ItemKindDto>,
    /// 集計した評価（ユニットの評価、なければメンバーの平均）。
    pub rating: i64,
    /// ユニット自体の評価（0 は未評価）。
    pub own_rating: i64,
    /// `user` / `import` / `download`。
    pub origin: String,
    pub created_at: i64,
    pub last_played_at: Option<i64>,
}

impl From<UnitSummary> for UnitSummaryDto {
    fn from(u: UnitSummary) -> Self {
        Self {
            id: u.id,
            kind: u.kind.into(),
            name: u.name,
            cover: u.cover.map(Into::into),
            count: i64::try_from(u.stats.count).unwrap_or(i64::MAX),
            duration_ms: u.stats.duration_ms,
            kinds: u.stats.kinds.into_iter().map(Into::into).collect(),
            rating: u.stats.rating,
            own_rating: u.own_rating,
            origin: u.origin,
            created_at: u.created_at,
            last_played_at: u.last_played_at,
        }
    }
}

/// folder ユニットの参照フォルダ。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnitFolderDto {
    pub folder_id: i64,
    /// いちばん上からのパス（出力のときだけ）。
    #[serde(default)]
    pub path: Vec<String>,
    pub recursive: bool,
}

/// ユニットのインスペクタ用の詳細。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UnitDetailDto {
    pub unit: UnitSummaryDto,
    pub order_mode: OrderModeDto,
    /// 並びを逆にしているか。
    pub order_reverse: bool,
    pub inner_shuffle: bool,
    /// 画像の表示時間（なしはプレイリストや既定の値）。
    pub image_duration_ms: Option<i64>,
    pub note: Option<String>,
    pub source_url: Option<String>,
    pub tags: Vec<TagRefDto>,
    pub folders: Vec<UnitFolderDto>,
    pub play_count: i64,
    pub last_played_at: Option<i64>,
}

impl From<UnitDetail> for UnitDetailDto {
    fn from(d: UnitDetail) -> Self {
        Self {
            unit: d.summary.into(),
            order_mode: d.order_mode.into(),
            order_reverse: d.order_reverse,
            inner_shuffle: d.inner_shuffle,
            image_duration_ms: d.image_duration_ms,
            note: d.note,
            source_url: d.source_url,
            tags: d.tags.into_iter().map(Into::into).collect(),
            folders: d
                .folders
                .into_iter()
                .map(|f| UnitFolderDto {
                    folder_id: f.folder_id,
                    path: f.path,
                    recursive: f.recursive,
                })
                .collect(),
            play_count: d.play_count,
            last_played_at: d.last_played_at,
        }
    }
}

/// ユニットの変更（省略した項目は変えない。`imageDurationMs` の 0 は既定に戻す）。
/// 評価・メモ・タグはメンバーにも付けるので `entries_update` で変える（ADR-129）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct UnitPatchDto {
    pub name: Option<String>,
    pub cover_item_id: Option<i64>,
    pub order_mode: Option<OrderModeDto>,
    pub order_reverse: Option<bool>,
    pub inner_shuffle: Option<bool>,
    pub image_duration_ms: Option<i64>,
}

impl From<UnitPatchDto> for UnitPatch {
    fn from(p: UnitPatchDto) -> Self {
        Self {
            name: p.name,
            cover_item_id: p.cover_item_id.map(Some),
            order_mode: p.order_mode.map(Into::into),
            order_reverse: p.order_reverse,
            inner_shuffle: p.inner_shuffle,
            image_duration_ms: p.image_duration_ms.map(|ms| (ms != 0).then_some(ms)),
            ..UnitPatch::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_options_accept_partial_json() {
        let dto: ImportOptionsDto = serde_json::from_str(
            r#"{"reproduceFolders":true,"duplicates":"ignore","tags":["旅行"]}"#,
        )
        .unwrap();
        let options: ImportOptions = dto.into();
        assert!(options.reproduce_folders);
        assert_eq!(options.duplicates, DuplicatePolicy::Ignore);
        assert_eq!(options.tags, vec!["旅行".to_string()]);
    }

    #[test]
    fn progress_serializes_in_camel_case() {
        let event = JobProgress::from_event(
            JobEvent {
                id: 3,
                kind: JobKind::Import,
                state: JobState::Running,
                progress: Some(0.5),
                message: Some("1 / 2 項目".into()),
                result_json: None,
            },
            7,
        );
        let json = serde_json::to_value(event).unwrap();
        assert_eq!(json["sessionId"], 7);
        assert_eq!(json["kind"], "import");
        assert_eq!(json["state"], "running");
        assert_eq!(json["resultJson"], serde_json::Value::Null);
    }

    /// 更新の通知は、段階・バージョン・時間・理由（失敗のとき AppError の形）を camelCase で送る。
    #[test]
    fn upgrade_events_serialize_for_the_front() {
        let path = std::path::PathBuf::from("/L.kuralib");
        let started = LibraryUpgradeEvent::from(&UpgradeEvent::Started {
            path: path.clone(),
            from: 6,
            to: 9,
            db_bytes: 51_834_880,
        });
        assert_eq!(
            serde_json::to_value(&started).unwrap(),
            serde_json::json!({
                "phase": "started", "path": "/L.kuralib", "fromVersion": 6, "toVersion": 9,
                "dbBytes": 51_834_880, "elapsedMs": null, "error": null
            })
        );
        let finished = LibraryUpgradeEvent::from(&UpgradeEvent::Finished {
            path: path.clone(),
            from: 6,
            to: 9,
            ms: 812.5,
        });
        let json = serde_json::to_value(&finished).unwrap();
        assert_eq!(json["phase"], "finished");
        assert_eq!(json["elapsedMs"], 812.5);
        let failed = LibraryUpgradeEvent::from(&UpgradeEvent::Failed {
            path,
            from: 6,
            to: 9,
            ms: 3.0,
            error: kura_core::UpgradeError::NoSpace {
                needed: 300_000_000,
                available: 1,
            },
        });
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["phase"], "failed");
        assert_eq!(json["error"]["code"], "NoSpace");
        assert!(
            json["error"]["message"]
                .as_str()
                .unwrap()
                .contains("空き容量")
        );
    }

    /// `ITEM_KINDS` は `MediaKind::ALL` の順で、名前は items.kind と同じ。キューに入るのは画像・動画・音楽だけ。
    #[test]
    fn item_kinds_table_follows_the_core_kinds() {
        let json = serde_json::to_value(item_kinds()).unwrap();
        assert_eq!(
            json,
            serde_json::json!([
                { "kind": "image", "playable": true, "needsProxy": false, "hasDuration": false },
                { "kind": "video", "playable": true, "needsProxy": true, "hasDuration": true },
                { "kind": "audio", "playable": true, "needsProxy": true, "hasDuration": true },
                { "kind": "font", "playable": false, "needsProxy": false, "hasDuration": false },
                { "kind": "model", "playable": false, "needsProxy": false, "hasDuration": false },
            ])
        );
        for kind in MediaKind::ALL {
            let dto = ItemKindDto::from(kind);
            assert_eq!(serde_json::to_value(dto).unwrap(), kind.as_str());
            assert_eq!(MediaKind::from(dto), kind);
        }
    }

    /// 解析の失敗の理由（`ANALYSIS_ERROR_CODES`）は kura-core の一覧をそのまま出す（`crashed` を含む）。
    #[test]
    fn analysis_error_codes_follow_the_core_list() {
        assert_eq!(
            analysis_error_codes(),
            ["unsupported", "too_large", "decode", "crashed"]
        );
    }

    /// 検索の表（`QUERY_FIELD_NAMES`・`QUERY_KIND_WORDS`・`QUERY_SYMBOLS`）は kura-core の表をそのまま出す。
    #[test]
    fn query_tables_follow_the_core_tables() {
        let fields = serde_json::to_value(query_field_names()).unwrap();
        assert_eq!(
            fields[0],
            serde_json::json!({ "field": "type", "names": ["種類", "type"] })
        );
        let alpha = fields
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["field"] == "alpha")
            .unwrap();
        assert_eq!(alpha["names"], serde_json::json!(["透過", "alpha"]));
        assert_eq!(query_field_names().len(), kura_core::query::FIELDS.len());
        assert_eq!(
            serde_json::to_value(query_kind_words()).unwrap(),
            serde_json::json!([
                { "kind": "image", "word": "画像" },
                { "kind": "video", "word": "動画" },
                { "kind": "audio", "word": "音楽" },
                { "kind": "font", "word": "フォント" },
                { "kind": "model", "word": "3D" },
            ])
        );
        let symbols = serde_json::to_value(query_symbols()).unwrap();
        assert!(
            symbols
                .as_array()
                .unwrap()
                .contains(&serde_json::json!({ "from": "、", "to": "," }))
        );
        assert!(
            symbols
                .as_array()
                .unwrap()
                .contains(&serde_json::json!({ "from": "−", "to": "-" }))
        );
    }

    #[test]
    fn query_check_carries_the_unanalyzed_count() {
        let dto = QueryCheckDto::from(QueryCheck {
            error: None,
            clauses: Vec::new(),
            counts: None,
            unanalyzed: Some(3),
        });
        let json = serde_json::to_value(dto).unwrap();
        assert_eq!(json["unanalyzed"], 3);
    }
}

// ===== 再生（M5） =====

/// コンテナ（`kura_core::playback::Container`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum ContainerDto {
    Mp4,
    Webm,
    Ogg,
    Mp3,
    Flac,
    Wav,
    Aiff,
    Aac,
    Other,
}

impl From<ContainerDto> for Container {
    fn from(c: ContainerDto) -> Self {
        match c {
            ContainerDto::Mp4 => Self::Mp4,
            ContainerDto::Webm => Self::Webm,
            ContainerDto::Ogg => Self::Ogg,
            ContainerDto::Mp3 => Self::Mp3,
            ContainerDto::Flac => Self::Flac,
            ContainerDto::Wav => Self::Wav,
            ContainerDto::Aiff => Self::Aiff,
            ContainerDto::Aac => Self::Aac,
            ContainerDto::Other => Self::Other,
        }
    }
}

/// 再生可否の表の 1 行（フロントの `canPlayType` の結果）。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SupportEntryDto {
    pub container: ContainerDto,
    /// ffprobe のコーデック名。
    pub codec: String,
    pub playable: bool,
}

impl From<SupportEntryDto> for SupportEntry {
    fn from(e: SupportEntryDto) -> Self {
        Self {
            container: e.container.into(),
            codec: e.codec,
            playable: e.playable,
        }
    }
}

/// 1 スロット分の再生の報告（docs/playlists.md §6.4）。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlayReportDto {
    pub item_id: i64,
    pub unit_id: Option<i64>,
    pub unit_start: bool,
    pub played_ms: i64,
    pub completed: bool,
    pub duration_ms: Option<i64>,
    /// プレイリストから再生したとき。
    pub playlist_id: Option<i64>,
}

impl From<PlayReportDto> for PlayReport {
    fn from(r: PlayReportDto) -> Self {
        Self {
            item_id: r.item_id,
            unit_id: r.unit_id,
            unit_start: r.unit_start,
            playlist_id: r.playlist_id,
            played_ms: r.played_ms,
            completed: r.completed,
            duration_ms: r.duration_ms,
        }
    }
}

/// 再生の設定。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlayerPrefsDto {
    /// 音量（0〜100）。
    pub volume: u32,
    pub bgm_through_images: bool,
    pub bgm_loop: bool,
    pub image_duration_ms: i64,
    /// 選んだ短い音声をすぐ鳴らす（M11。既定でオン）。
    pub sfx_audition: bool,
}

impl From<PlayerPrefs> for PlayerPrefsDto {
    fn from(p: PlayerPrefs) -> Self {
        Self {
            volume: p.volume,
            bgm_through_images: p.bgm_through_images,
            bgm_loop: p.bgm_loop,
            image_duration_ms: p.image_duration_ms,
            sfx_audition: p.sfx_audition,
        }
    }
}

impl From<PlayerPrefsDto> for PlayerPrefs {
    fn from(p: PlayerPrefsDto) -> Self {
        Self {
            volume: p.volume,
            bgm_through_images: p.bgm_through_images,
            bgm_loop: p.bgm_loop,
            image_duration_ms: p.image_duration_ms,
            sfx_audition: p.sfx_audition,
        }
    }
}

/// 外部プレイヤー。
#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ExternalPlayerDto {
    Mpv,
    QuickTime,
}

impl From<ExternalPlayer> for ExternalPlayerDto {
    fn from(p: ExternalPlayer) -> Self {
        match p {
            ExternalPlayer::Mpv => Self::Mpv,
            ExternalPlayer::QuickTime => Self::QuickTime,
        }
    }
}

// ===== プレイリスト（M6） =====

/// シードを JS に渡す形（u64 は number では精度が落ちるので 16 進の文字列）。
pub fn seed_to_string(seed: u64) -> String {
    format!("{seed:016x}")
}

/// 16 進の文字列からシードへ（読めなければ None）。
pub fn seed_from_string(text: &str) -> Option<u64> {
    u64::from_str_radix(text, 16).ok()
}

macro_rules! simple_enum {
    ($dto:ident, $core:ty, { $($variant:ident),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
        #[serde(rename_all = "camelCase")]
        pub enum $dto {
            $($variant),+
        }

        impl From<$dto> for $core {
            fn from(v: $dto) -> Self {
                match v {
                    $($dto::$variant => Self::$variant),+
                }
            }
        }

        impl From<$core> for $dto {
            fn from(v: $core) -> Self {
                match v {
                    $(<$core>::$variant => Self::$variant),+
                }
            }
        }
    };
}

simple_enum!(PlaylistKindDto, PlaylistKind, { Manual, Smart });
simple_enum!(GranularityDto, Granularity, { File, Unit });
simple_enum!(RepeatModeDto, RepeatMode, { Off, All, One });
simple_enum!(UnitMatchDto, UnitMatch, { Any, All, UnitOnly });
simple_enum!(LimitKindDto, LimitKind, { Count, Duration });
simple_enum!(ItemKindDto, MediaKind, { Image, Video, Audio, Font, Model });

/// 種類の表の 1 行（bindings の定数 `ITEM_KINDS`。フロントの種類の型と述語はこの表から作る）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ItemKindInfoDto {
    pub kind: ItemKindDto,
    /// 再生のキュー・スマートの候補に入るか（画像・動画・音楽。フォント・3D は入らない）。
    pub playable: bool,
    /// 再生用プロキシの対象か（動画・音楽）。
    pub needs_proxy: bool,
    /// 長さを持つか（動画・音楽）。
    pub has_duration: bool,
}

/// 種類の表（`MediaKind::ALL` の順。グリッド・集計・フィルタの並びもこの順）。
pub fn item_kinds() -> Vec<ItemKindInfoDto> {
    MediaKind::ALL
        .into_iter()
        .map(|k| ItemKindInfoDto {
            kind: k.into(),
            playable: k.is_playable(),
            needs_proxy: k.needs_proxy(),
            has_duration: k.has_duration(),
        })
        .collect()
}
simple_enum!(RuleMatchDto, RuleMatch, { All, Any });

/// スマートの条件（検索の文字列を条件ごとに。docs/playlists.md §3.1・ADR）。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SmartRuleDto {
    #[serde(rename = "match")]
    pub match_mode: RuleMatchDto,
    pub clauses: Vec<String>,
}

impl From<SmartRule> for SmartRuleDto {
    fn from(r: SmartRule) -> Self {
        Self {
            match_mode: r.match_mode.into(),
            clauses: r.clauses,
        }
    }
}

impl From<SmartRuleDto> for SmartRule {
    fn from(r: SmartRuleDto) -> Self {
        Self {
            match_mode: r.match_mode.into(),
            clauses: r.clauses,
        }
    }
}

/// 上限（`kind` が null なら上限なし）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct LimitDto {
    pub kind: Option<LimitKindDto>,
    pub value: i64,
}

/// サイドバーの 1 行。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistSummaryDto {
    pub id: i64,
    pub name: String,
    pub kind: PlaylistKindDto,
    pub granularity: GranularityDto,
    /// 展開したアイテムの数。
    pub item_count: u32,
}

/// 再開できる位置。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlayStateDto {
    pub seed: String,
    pub slot_index: u32,
    pub item_id: Option<i64>,
    pub position_ms: i64,
}

impl From<PlayState> for PlayStateDto {
    fn from(s: PlayState) -> Self {
        Self {
            seed: seed_to_string(s.seed),
            slot_index: s.slot_index,
            item_id: s.item_id,
            position_ms: s.position_ms,
        }
    }
}

/// プレイリストの設定。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistDto {
    pub id: i64,
    pub name: String,
    pub kind: PlaylistKindDto,
    pub granularity: GranularityDto,
    pub shuffle: bool,
    pub seed: Option<String>,
    pub seed_locked: bool,
    pub regenerate_on_play: bool,
    pub weight_by_rating: bool,
    pub max_same_kind_run: u32,
    pub dedup_items: bool,
    pub image_duration_ms: i64,
    pub bgm_through_images: bool,
    pub repeat_mode: RepeatModeDto,
    pub rule: Option<SmartRuleDto>,
    pub limit: LimitDto,
    pub unit_match: UnitMatchDto,
    pub include_loose_items: bool,
    pub sort: ItemSortDto,
    pub generated_at: Option<i64>,
    /// 続きから再生できる位置（なければ null）。
    pub resume: Option<PlayStateDto>,
}

impl PlaylistDto {
    /// プレイリストと再開の状態から作る。
    pub fn new(p: Playlist, resume: Option<PlayState>) -> Self {
        Self {
            id: p.id,
            name: p.name,
            kind: p.kind.into(),
            granularity: p.granularity.into(),
            shuffle: p.shuffle,
            seed: p.shuffle_seed.map(seed_to_string),
            seed_locked: p.seed_locked,
            regenerate_on_play: p.regenerate_on_play,
            weight_by_rating: p.weight_by_rating,
            max_same_kind_run: p.max_same_kind_run,
            dedup_items: p.dedup_items,
            image_duration_ms: p.image_duration_ms,
            bgm_through_images: p.bgm_through_images,
            repeat_mode: p.repeat_mode.into(),
            rule: p.rule.map(Into::into),
            limit: LimitDto {
                kind: p.limit.map(|(k, _)| k.into()),
                value: p.limit.map_or(0, |(_, v)| v),
            },
            unit_match: p.unit_match.into(),
            include_loose_items: p.include_loose_items,
            sort: p.sort.into(),
            generated_at: p.generated_at,
            resume: resume.map(Into::into),
        }
    }
}

/// 変える項目（省いた項目は変えない）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaylistPatchDto {
    pub name: Option<String>,
    pub shuffle: Option<bool>,
    pub seed_locked: Option<bool>,
    pub regenerate_on_play: Option<bool>,
    pub weight_by_rating: Option<bool>,
    pub max_same_kind_run: Option<u32>,
    pub dedup_items: Option<bool>,
    pub image_duration_ms: Option<i64>,
    pub bgm_through_images: Option<bool>,
    pub repeat_mode: Option<RepeatModeDto>,
    pub rule: Option<SmartRuleDto>,
    pub limit: Option<LimitDto>,
    pub unit_match: Option<UnitMatchDto>,
    pub include_loose_items: Option<bool>,
    pub sort: Option<ItemSortDto>,
}

impl From<PlaylistPatchDto> for PlaylistPatch {
    fn from(p: PlaylistPatchDto) -> Self {
        Self {
            name: p.name,
            shuffle: p.shuffle,
            seed_locked: p.seed_locked,
            regenerate_on_play: p.regenerate_on_play,
            weight_by_rating: p.weight_by_rating,
            max_same_kind_run: p.max_same_kind_run,
            dedup_items: p.dedup_items,
            image_duration_ms: p.image_duration_ms,
            bgm_through_images: p.bgm_through_images,
            repeat_mode: p.repeat_mode.map(Into::into),
            rule: p.rule.map(Into::into),
            limit: p
                .limit
                .map(|l| l.kind.map(|k| (LimitKind::from(k), l.value))),
            unit_match: p.unit_match.map(Into::into),
            include_loose_items: p.include_loose_items,
            sort: p.sort.map(Into::into),
        }
    }
}

/// エントリが参照するもの。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum EntryTargetDto {
    Item { id: i64 },
    Unit { id: i64 },
    Folder { id: i64, recursive: bool },
}

impl From<EntryTarget> for EntryTargetDto {
    fn from(t: EntryTarget) -> Self {
        match t {
            EntryTarget::Item(id) => Self::Item { id },
            EntryTarget::Unit(id) => Self::Unit { id },
            EntryTarget::Folder {
                folder_id,
                recursive,
            } => Self::Folder {
                id: folder_id,
                recursive,
            },
        }
    }
}

impl From<EntryTargetDto> for EntryTarget {
    fn from(t: EntryTargetDto) -> Self {
        match t {
            EntryTargetDto::Item { id } => Self::Item(id),
            EntryTargetDto::Unit { id } => Self::Unit(id),
            EntryTargetDto::Folder { id, recursive } => Self::Folder {
                folder_id: id,
                recursive,
            },
        }
    }
}

/// エントリ（「ファイルに固定」の取り消しに使う）。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EntryDto {
    pub id: i64,
    pub pos: f64,
    pub target: EntryTargetDto,
    pub image_duration_ms: Option<i64>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
}

impl From<Entry> for EntryDto {
    fn from(e: Entry) -> Self {
        Self {
            id: e.id,
            pos: e.pos,
            target: e.target.into(),
            image_duration_ms: e.image_duration_ms,
            start_ms: e.start_ms,
            end_ms: e.end_ms,
        }
    }
}

impl From<EntryDto> for Entry {
    fn from(e: EntryDto) -> Self {
        Self {
            id: e.id,
            pos: e.pos,
            target: e.target.into(),
            image_duration_ms: e.image_duration_ms,
            start_ms: e.start_ms,
            end_ms: e.end_ms,
        }
    }
}

/// 一覧の 1 行（エントリ）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct EntryRowDto {
    pub entry_id: i64,
    pub target: EntryTargetDto,
    pub name: String,
    pub item_count: u32,
    pub duration_ms: i64,
    /// メンバーの種類（`ITEM_KINDS` の順。フォント・3D も出す）。
    pub kinds: Vec<ItemKindDto>,
    /// 表紙にするアイテム（先頭のメンバー）。
    pub cover_item_id: Option<i64>,
    pub image_duration_ms: Option<i64>,
}

/// プレイリストの内容。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistContentsDto {
    pub rows: Vec<EntryRowDto>,
    /// ファイル単位の一覧：展開したアイテムとそのエントリ（並び順）。
    pub flat_entry_ids: Vec<i64>,
    pub flat_item_ids: Vec<i64>,
    pub item_count: u32,
    pub total_ms: i64,
    pub images: u32,
    pub videos: u32,
    pub audios: u32,
    /// フォント・3D（一覧には出すが、キューには入らない）。
    pub fonts: u32,
    pub models: u32,
}

impl PlaylistContentsDto {
    /// エントリの行から作る。
    pub fn new(rows: Vec<EntryRow>) -> Self {
        let mut dto = Self {
            rows: Vec::with_capacity(rows.len()),
            flat_entry_ids: Vec::new(),
            flat_item_ids: Vec::new(),
            item_count: 0,
            total_ms: 0,
            images: 0,
            videos: 0,
            audios: 0,
            fonts: 0,
            models: 0,
        };
        for row in rows {
            for item in &row.items {
                dto.flat_entry_ids.push(row.entry.id);
                dto.flat_item_ids.push(*item);
            }
            let n = |kind: MediaKind| u32::try_from(row.kind_counts.get(kind)).unwrap_or(u32::MAX);
            dto.images = dto.images.saturating_add(n(MediaKind::Image));
            dto.videos = dto.videos.saturating_add(n(MediaKind::Video));
            dto.audios = dto.audios.saturating_add(n(MediaKind::Audio));
            dto.fonts = dto.fonts.saturating_add(n(MediaKind::Font));
            dto.models = dto.models.saturating_add(n(MediaKind::Model));
            dto.total_ms += row.duration_ms;
            dto.rows.push(EntryRowDto {
                entry_id: row.entry.id,
                target: row.entry.target.into(),
                name: row.name,
                item_count: u32::try_from(row.items.len()).unwrap_or(u32::MAX),
                duration_ms: row.duration_ms,
                kinds: row.kinds.iter().map(|k| (*k).into()).collect(),
                cover_item_id: row.items.first().copied(),
                image_duration_ms: row.entry.image_duration_ms,
            });
        }
        dto.item_count = u32::try_from(dto.flat_item_ids.len()).unwrap_or(u32::MAX);
        dto
    }
}

/// 追加するもの。
#[derive(Debug, Clone, Copy, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AddSourceDto {
    Item { id: i64 },
    Unit { id: i64 },
    Folder { id: i64 },
}

impl From<AddSourceDto> for AddSource {
    fn from(s: AddSourceDto) -> Self {
        match s {
            AddSourceDto::Item { id } => Self::Item(id),
            AddSourceDto::Unit { id } => Self::Unit(id),
            AddSourceDto::Folder { id } => Self::Folder(id),
        }
    }
}

/// 追加した結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AddedDto {
    pub entry_ids: Vec<i64>,
    pub unit_id: Option<i64>,
}

/// 再生するもの。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PlaySourceDto {
    /// 保存したプレイリスト。
    Playlist { id: i64 },
    /// ライブラリの選択（アイテムと `0x8000_0000 | unit_id`、並び順）。
    Selection { entries: Vec<i64> },
    /// 開いている一覧（⌘K の ⇧↵：結果をランダム再生）。
    View {
        view: ItemViewDto,
        query: Option<String>,
        #[serde(rename = "collapseUnits")]
        collapse_units: bool,
        #[serde(rename = "utcOffsetMinutes")]
        utc_offset_minutes: i32,
    },
}

/// 再生の依頼（省いた項目は既定値）。
#[derive(Debug, Clone, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase", default)]
pub struct PlayRequestDto {
    pub resume: bool,
    pub shuffle: Option<bool>,
    pub reseed: bool,
    pub start_item: Option<i64>,
    /// 並びはそのままで、このアイテムから始める（一覧の「ここから再生」）。
    pub from_item: Option<i64>,
    /// `from_item` を押した一覧の行のエントリ（同じアイテムが複数のエントリにあっても、その行から始める）。
    pub from_entry: Option<i64>,
    /// その場のキューを同じシードで作り直すとき（16 進）。
    pub seed: Option<String>,
}

impl From<&PlayRequestDto> for PlayRequest {
    fn from(r: &PlayRequestDto) -> Self {
        Self {
            resume: r.resume,
            shuffle: r.shuffle,
            reseed: r.reseed,
            start_item: r.start_item,
            from_item: r.from_item,
            from_entry: r.from_entry,
        }
    }
}

/// キューのまとまり（ユニット単位で再生するときのユニット・フォルダ・単体）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct GroupDto {
    pub entry_id: i64,
    pub target: EntryTargetDto,
    pub name: String,
    /// キューの何番目から何件か。
    pub start: u32,
    pub len: u32,
}

/// 再生しているプレイリストの設定（シアターで使う・変えるもの）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistPlayDto {
    pub id: i64,
    pub name: String,
    pub kind: PlaylistKindDto,
    pub shuffle: bool,
    pub seed_locked: bool,
    pub repeat_mode: RepeatModeDto,
    pub bgm_through_images: bool,
    pub max_same_kind_run: u32,
}

/// 再生するキュー（docs/playlists.md §5.1 の Slot 列を列ごとの配列で）。
#[derive(Debug, Clone, Default, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PlayQueueDto {
    pub item_ids: Vec<i64>,
    /// ユニットとして再生するスロットのユニット（ファイル単位・単体は null。再生回数に使う）。
    pub unit_ids: Vec<Option<i64>>,
    /// まとまりの中の位置（0 から）と件数。
    pub index_in_unit: Vec<u32>,
    pub unit_len: Vec<u32>,
    /// 画像の表示時間（音楽・動画は null）。
    pub image_duration_ms: Vec<Option<i64>>,
    /// トリム（item エントリの start_ms / end_ms）。
    pub start_ms: Vec<Option<i64>>,
    pub end_ms: Vec<Option<i64>>,
    /// ユニット単位のとき、スロットのまとまりの番号（`groups` の添字）。ファイル単位では空。
    pub group_index: Vec<u32>,
    pub groups: Vec<GroupDto>,
    pub total_ms: i64,
    pub seed: String,
    pub granularity: Option<GranularityDto>,
    pub start_index: u32,
    pub start_position_ms: i64,
    pub playlist: Option<PlaylistPlayDto>,
}

impl PlayQueueDto {
    /// キューと、そのまとまり・合計の長さから作る。
    pub fn new(queue: PlayQueue, info: QueueInfo, playlist: Option<Playlist>) -> Self {
        let by_unit = queue.granularity == Granularity::Unit;
        let mut dto = Self {
            total_ms: info.total_ms,
            seed: seed_to_string(queue.seed),
            granularity: Some(queue.granularity.into()),
            start_index: u32::try_from(queue.start_index).unwrap_or(0),
            start_position_ms: queue.start_ms,
            group_index: info
                .group_index
                .iter()
                .map(|g| u32::try_from(*g).unwrap_or(0))
                .collect(),
            groups: info
                .groups
                .into_iter()
                .map(|g| GroupDto {
                    entry_id: g.entry_id,
                    target: g.target.into(),
                    name: g.name,
                    start: u32::try_from(g.start).unwrap_or(0),
                    len: u32::try_from(g.len).unwrap_or(0),
                })
                .collect(),
            playlist: playlist.map(|p| PlaylistPlayDto {
                id: p.id,
                name: p.name,
                kind: p.kind.into(),
                shuffle: p.shuffle,
                seed_locked: p.seed_locked,
                repeat_mode: p.repeat_mode.into(),
                bgm_through_images: p.bgm_through_images,
                max_same_kind_run: p.max_same_kind_run,
            }),
            ..Self::default()
        };
        for slot in queue.slots {
            dto.item_ids.push(slot.item_id);
            // ユニットとして再生したスロットだけ、ユニットの再生回数に数える
            dto.unit_ids.push(match slot.unit_key {
                Some(UnitKey::Unit(id)) if by_unit => Some(id),
                _ => None,
            });
            dto.index_in_unit.push(slot.index_in_unit);
            dto.unit_len.push(slot.unit_len);
            dto.image_duration_ms.push(slot.image_duration_ms);
            dto.start_ms.push(slot.start_ms);
            dto.end_ms.push(slot.end_ms);
        }
        dto
    }
}

// ===== ダウンロード（docs/architecture.md §9） =====

simple_enum!(ToolDto, kura_core::download::Tool, { YtDlp, GalleryDl });
simple_enum!(CookieSourceDto, kura_core::download::CookieSource, { None, Firefox, Safari, Chrome });

/// 画質（`best` / `1080` / `720` / `480`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub enum QualityDto {
    #[serde(rename = "best")]
    Best,
    #[serde(rename = "1080")]
    P1080,
    #[serde(rename = "720")]
    P720,
    #[serde(rename = "480")]
    P480,
}

impl From<QualityDto> for kura_core::download::Quality {
    fn from(q: QualityDto) -> Self {
        match q {
            QualityDto::Best => Self::Best,
            QualityDto::P1080 => Self::P1080,
            QualityDto::P720 => Self::P720,
            QualityDto::P480 => Self::P480,
        }
    }
}

impl From<kura_core::download::Quality> for QualityDto {
    fn from(q: kura_core::download::Quality) -> Self {
        use kura_core::download::Quality;
        match q {
            Quality::Best => Self::Best,
            Quality::P1080 => Self::P1080,
            Quality::P720 => Self::P720,
            Quality::P480 => Self::P480,
        }
    }
}

/// 1 件のダウンロードの選択（画質・音声のみ・保存先・自動タグ）。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DownloadOptionsDto {
    pub quality: QualityDto,
    pub audio_only: bool,
    pub dest_folder_id: Option<i64>,
    pub tag_uploader: bool,
    pub tag_site_tags: bool,
    pub playlist_unit: bool,
}

impl From<DownloadOptionsDto> for kura_core::download::DownloadOptions {
    fn from(o: DownloadOptionsDto) -> Self {
        Self {
            quality: o.quality.into(),
            audio_only: o.audio_only,
            dest_folder_id: o.dest_folder_id,
            tag_uploader: o.tag_uploader,
            tag_site_tags: o.tag_site_tags,
            playlist_unit: o.playlist_unit,
        }
    }
}

impl From<kura_core::download::DownloadOptions> for DownloadOptionsDto {
    fn from(o: kura_core::download::DownloadOptions) -> Self {
        Self {
            quality: o.quality.into(),
            audio_only: o.audio_only,
            dest_folder_id: o.dest_folder_id,
            tag_uploader: o.tag_uploader,
            tag_site_tags: o.tag_site_tags,
            playlist_unit: o.playlist_unit,
        }
    }
}

/// URL の判定の結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DetectionDto {
    pub url: String,
    pub site: String,
    pub site_label: String,
    pub tool: ToolDto,
    /// 一致した規則の名前。
    pub rule: Option<String>,
    /// 再生リスト・まとめのページ。
    pub playlist: bool,
    /// ツールが見つかるか。
    pub tool_found: bool,
    /// キャプチャのルールに一致したら、そのルール（ダウンロードより先に撮る。ADR）。
    pub capture: Option<CaptureMatchDto>,
    /// 前に同じものをダウンロードしていれば、そのとき（「再ダウンロード」を選べるようにする。ADR-132）。
    pub previous: Option<PreviousDownloadDto>,
}

/// 前に取得したダウンロード。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct PreviousDownloadDto {
    pub job_id: i64,
    pub title: Option<String>,
    /// 取得した日時（Unix ミリ秒）。
    pub at: i64,
    /// そのときライブラリに入れたアイテムの数（取得済みとしてスキップしただけなら 0）。
    pub items: u64,
    /// そのうち今もライブラリにある数（ゴミ箱を除く）。
    pub in_library: u64,
}

impl From<kura_core::download::history::PreviousDownload> for PreviousDownloadDto {
    fn from(p: kura_core::download::history::PreviousDownload) -> Self {
        Self {
            job_id: p.job_id,
            title: p.title,
            at: p.at,
            items: p.items,
            in_library: p.in_library,
        }
    }
}

/// URL に一致したキャプチャのルール。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CaptureMatchDto {
    pub rule_id: i64,
    pub rule_name: String,
    pub mode: CaptureModeDto,
    /// Google Chrome が見つかるか。
    pub chrome_found: bool,
}

/// URL の規則。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRuleDto {
    pub name: String,
    pub pattern: String,
    pub tool: ToolDto,
    pub args: Vec<String>,
}

impl From<DownloadRuleDto> for kura_core::download::DownloadRule {
    fn from(r: DownloadRuleDto) -> Self {
        Self {
            name: r.name,
            pattern: r.pattern,
            tool: r.tool.into(),
            args: r.args,
        }
    }
}

impl From<kura_core::download::DownloadRule> for DownloadRuleDto {
    fn from(r: kura_core::download::DownloadRule) -> Self {
        Self {
            name: r.name,
            pattern: r.pattern,
            tool: r.tool.into(),
            args: r.args,
        }
    }
}

/// ダウンロードの設定（この Mac で共通）。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DownloadPrefsDto {
    pub cookies: CookieSourceDto,
    pub rules: Vec<DownloadRuleDto>,
}

impl From<crate::config::DownloadPrefs> for DownloadPrefsDto {
    fn from(p: crate::config::DownloadPrefs) -> Self {
        Self {
            cookies: p.cookies.into(),
            rules: p.rules.into_iter().map(Into::into).collect(),
        }
    }
}

impl From<DownloadPrefsDto> for crate::config::DownloadPrefs {
    fn from(p: DownloadPrefsDto) -> Self {
        Self {
            cookies: p.cookies.into(),
            rules: p.rules.into_iter().map(Into::into).collect(),
        }
    }
}

/// ダウンロードの一覧の 1 件（ジョブの入力と結果を読んだもの）。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct DownloadJobDto {
    pub id: i64,
    /// `download` か `capture`。
    pub kind: JobKindDto,
    pub state: JobStateDto,
    pub progress: Option<f64>,
    pub message: Option<String>,
    pub error_code: Option<String>,
    pub url: String,
    pub site_label: String,
    /// 使うツールの表示（`yt-dlp`・`gallery-dl`・`Chrome`）。
    pub tool_label: String,
    /// キャプチャのルールの名前。
    pub rule_name: Option<String>,
    pub audio_only: bool,
    /// 再ダウンロード（取得済みの記録にあるものも取り直す）。
    pub redownload: bool,
    /// 取得したものの題名（わかるまでは None）。
    pub title: Option<String>,
    pub files: u64,
    pub added: u64,
    pub duplicates: u64,
    pub skipped: u64,
    pub tags: u64,
    pub item_ids: Vec<i64>,
    pub unit_ids: Vec<i64>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
}

impl DownloadJobDto {
    /// ジョブの行から作る（ダウンロード・キャプチャでなければ None）。
    pub fn from_record(r: JobRecord) -> Option<Self> {
        match r.kind {
            JobKind::Download => Self::from_download(r),
            JobKind::Capture => Self::from_capture(r),
            _ => None,
        }
    }

    fn from_download(r: JobRecord) -> Option<Self> {
        let input: kura_core::download::DownloadInput = serde_json::from_str(&r.input_json).ok()?;
        let result: kura_core::download::DownloadResult = r
            .result_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default();
        Some(Self {
            id: r.id,
            kind: r.kind.into(),
            state: r.state.into(),
            progress: r.progress,
            message: r.message,
            error_code: r.error_code,
            url: input.detection.url,
            site_label: input.detection.site_label,
            tool_label: input.detection.tool.command().to_string(),
            rule_name: input.detection.rule,
            audio_only: input.options.audio_only,
            redownload: input.redownload,
            title: result.title,
            files: result.files,
            added: result.added,
            duplicates: result.duplicates,
            skipped: result.skipped,
            tags: result.tags,
            item_ids: result.item_ids,
            unit_ids: result.unit_ids,
            created_at: r.created_at,
            finished_at: r.finished_at,
        })
    }

    fn from_capture(r: JobRecord) -> Option<Self> {
        let input: kura_core::capture::CaptureInput = serde_json::from_str(&r.input_json).ok()?;
        let result: kura_core::capture::CaptureResult = r
            .result_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default();
        let site = kura_core::capture::job::host_of(&input.url).unwrap_or_default();
        Some(Self {
            id: r.id,
            kind: r.kind.into(),
            state: r.state.into(),
            progress: r.progress,
            message: r.message,
            error_code: r.error_code,
            url: input.url,
            site_label: site,
            tool_label: "Chrome".into(),
            rule_name: Some(input.rule.name),
            audio_only: false,
            redownload: false,
            title: result.title,
            files: result.added + result.duplicates,
            added: result.added,
            duplicates: result.duplicates,
            skipped: 0,
            tags: result.tags,
            item_ids: result.item_ids,
            unit_ids: Vec::new(),
            created_at: r.created_at,
            finished_at: r.finished_at,
        })
    }
}

/// 外部ツールの状態。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ToolInfoDto {
    pub name: String,
    pub path: Option<String>,
    pub version: Option<String>,
    /// Homebrew で入れたもの（更新は `brew upgrade`）。
    pub homebrew: bool,
    /// 設定で場所を指定している。
    pub overridden: bool,
}

impl From<kura_core::tools::ToolInfo> for ToolInfoDto {
    fn from(t: kura_core::tools::ToolInfo) -> Self {
        Self {
            name: t.name,
            path: t.path.map(|p| p.to_string_lossy().into_owned()),
            version: t.version,
            homebrew: t.homebrew,
            overridden: t.overridden,
        }
    }
}

/// 「更新を確認」の結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ToolsUpdateDto {
    /// Homebrew で入れたものを更新するコマンド（ターミナルで実行してもらう）。
    pub brew_command: Option<String>,
    /// 自分で更新できるツール（単体版の yt-dlp など）を実行した結果。
    pub outputs: Vec<ToolUpdateOutputDto>,
}

/// 1 つのツールの更新の結果。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ToolUpdateOutputDto {
    pub tool: String,
    pub ok: bool,
    pub text: String,
}

// ===== キャプチャ（docs/architecture.md §10） =====

simple_enum!(CaptureModeDto, kura_core::capture::CaptureMode, { Element, FullPage, Viewport });

/// キャプチャのルール。
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRuleDto {
    pub id: i64,
    pub name: String,
    pub url_pattern: String,
    pub mode: CaptureModeDto,
    pub target_selector: Option<String>,
    pub hide_selectors: Vec<String>,
    pub viewport_width: i64,
    pub scroll_times: i64,
    pub wait_ms: i64,
    pub dest_folder_id: Option<i64>,
    pub enabled: bool,
    pub last_run_at: Option<i64>,
    /// `ok` / `failed`。
    pub last_status: Option<String>,
}

impl From<kura_core::capture::CaptureRule> for CaptureRuleDto {
    fn from(r: kura_core::capture::CaptureRule) -> Self {
        Self {
            id: r.id,
            name: r.name,
            url_pattern: r.url_pattern,
            mode: r.mode.into(),
            target_selector: r.target_selector,
            hide_selectors: r.hide_selectors,
            viewport_width: r.viewport_width,
            scroll_times: r.scroll_times,
            wait_ms: r.wait_ms,
            dest_folder_id: r.dest_folder_id,
            enabled: r.enabled,
            last_run_at: r.last_run_at,
            last_status: r.last_status,
        }
    }
}

/// ルールを作る・変えるときの内容。
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct CaptureRuleInputDto {
    pub name: String,
    pub url_pattern: String,
    pub mode: CaptureModeDto,
    pub target_selector: Option<String>,
    pub hide_selectors: Vec<String>,
    pub viewport_width: i64,
    pub scroll_times: i64,
    pub wait_ms: i64,
    pub dest_folder_id: Option<i64>,
    pub enabled: bool,
}

impl From<CaptureRuleInputDto> for kura_core::capture::RuleInput {
    fn from(r: CaptureRuleInputDto) -> Self {
        Self {
            name: r.name,
            url_pattern: r.url_pattern,
            mode: r.mode.into(),
            target_selector: r.target_selector,
            hide_selectors: r.hide_selectors,
            viewport_width: r.viewport_width,
            scroll_times: r.scroll_times,
            wait_ms: r.wait_ms,
            dest_folder_id: r.dest_folder_id,
            enabled: r.enabled,
        }
    }
}

/// 見たままキャプチャ・ログイン用の Chrome の撮影の結果。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotResultDto {
    pub title: String,
    pub url: String,
    pub item_ids: Vec<i64>,
    pub added: u64,
    /// 使ったキャプチャのルール（URL が一致したとき）。
    pub rule_name: Option<String>,
    /// 長いページのため途中まで。
    pub truncated: bool,
}

/// ⌃⌥⌘C（ログイン用の Chrome を見ながら撮る）の結果（イベント `capture://login-shot`。ADR-112）。
#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
#[serde(rename_all = "camelCase")]
#[tauri_specta(event_name = "capture://login-shot")]
pub struct LoginShotEvent {
    pub ok: bool,
    /// 撮れなかったときの理由。
    pub message: String,
    pub result: Option<SnapshotResultDto>,
}
