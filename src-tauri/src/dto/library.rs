//! ライブラリ・取り込み・書き出し・バックアップ関連の DTO。

use serde::{Deserialize, Serialize};
use specta::Type;

use kura_core::import::{DuplicatePolicy, ImportOptions, ImportPreview, ScanRoot};
use kura_core::library::{
    IntegrityReport, LibraryInfo, LocationCheck, LocationStatus, UpgradeEvent,
};

use super::ToolDto;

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
