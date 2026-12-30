//! プロジェクト同期所有権（`project_sync_links`）と読み取り専用ドリフト分類（M31a。docs/data-model.md §4、ADR-284）。
//!
//! - 照らし直しで消える `project_files` やハッシュ一致のみ（`UnownedMatch`）とは分離し、Kura が書き出したファイル
//!   （`ownership = 'export'`）と利用者が明示的に採用したファイル（`ownership = 'adopted'`）だけを永続管理する。
//! - M31a はプロジェクトのフォルダ配下に対して厳密に読み取り専用（ファイルの書き込み・改名・削除を一切しない）。
//! - パス検証・ファイル読み込みは各セグメントを `symlink_metadata` で検証し、Unix `O_NOFOLLOW` ＋ 開いた記述子の
//!   `(dev, ino)` 照合でシンボリックリンク経由の脱出と TOCTOU を遮断する。

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::get as get_project;
use crate::db::Db;
use crate::error::{CoreError, Result};
use crate::import::format_id;
use crate::time::now_ms;

/// 読み込み・ハッシュ計算の塊サイズ（64 KiB）。
const HASH_CHUNK_BYTES: usize = 64 * 1024;

/// Unix `O_NOFOLLOW` フラグ（OS・アーキテクチャごとに定数が異なる）。
#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "ios"
))]
pub(crate) const O_NOFOLLOW: i32 = 0x0100;

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
pub(crate) const O_NOFOLLOW: i32 = 0o100_000;

#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "aarch64", target_arch = "arm"))
))]
pub(crate) const O_NOFOLLOW: i32 = 0o400_000;

#[cfg(not(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "ios",
    target_os = "linux"
)))]
pub(crate) const O_NOFOLLOW: i32 = 0;

/// 同期リンクの所有権種別。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOwnership {
    /// Kura の書き出しジョブが配置したファイル。
    Export,
    /// 利用者が明示的に同期対象として採用したファイル。
    Adopted,
}

impl SyncOwnership {
    /// DB の値。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Export => "export",
            Self::Adopted => "adopted",
        }
    }

    /// DB の値から変換する。
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "export" => Ok(Self::Export),
            "adopted" => Ok(Self::Adopted),
            other => Err(CoreError::Invalid(format!(
                "同期所有権の値が違います: {other}"
            ))),
        }
    }
}

/// 形式変換書き出し時の設定記録（`project_sync_links.convert_settings_json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConvertSettings {
    /// 変換先の形式 ID（`png`・`webp`・`ogg`・`psd` など）。
    pub format: String,
    /// 変換時の詳細オプション（将来の M31b 拡張用）。
    #[serde(default)]
    pub options: serde_json::Value,
}

/// 所有済み同期リンクのドリフト分類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncDriftState {
    /// ディスク上の実ファイルが `expected_dest_hash` と一致し、かつアイテム本体も未変更。
    UpToDate,
    /// ディスク上の実ファイルは未改変だが、コピー元のアイテム本体が更新された。
    OutdatedCopy,
    /// ディスク上の実ファイルは未改変だが、変換元のアイテム本体が更新された。
    OutdatedConvert,
    /// ディスク上の実ファイルが Kura の期待ハッシュから外部変更された（`source_changed` でアイテム側変更も併記）。
    ExternalConflict,
    /// ディスク上からファイルが消失した（またはシンボリックリンク／非通常ファイルへ置換された）。
    MissingOnDisk,
}

/// 永続リンクの 1 行（採用直後や DB 参照用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncLink {
    pub id: i64,
    pub project_id: i64,
    pub rel_path: String,
    pub item_id: i64,
    pub item_title: String,
    pub item_ext: String,
    pub item_trashed: bool,
    pub ownership: SyncOwnership,
    pub expected_dest_hash: [u8; 32],
    pub dest_ext: String,
    pub convert_settings_json: Option<String>,
    pub source_hash_at_sync: [u8; 32],
    pub missing_since: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 評価済みの所有済み同期リンク 1 件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncLinkStatus {
    pub id: i64,
    pub project_id: i64,
    pub rel_path: String,
    pub item_id: i64,
    pub item_title: String,
    pub item_ext: String,
    pub item_trashed: bool,
    pub ownership: SyncOwnership,
    pub state: SyncDriftState,
    /// `items.hash != source_hash_at_sync`（Kura 側の元アイテムが同期時点から変化したか）。
    pub source_changed: bool,
    pub dest_ext: String,
    pub convert_settings_json: Option<String>,
    pub missing_since: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// `project_files` でハッシュ一致したが `project_sync_links` 未登録の候補（厳密に読み取り専用・自動上書き対象外）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnownedMatch {
    pub rel_path: String,
    pub item_id: i64,
    pub item_title: String,
    pub item_ext: String,
    pub matched: String,
    pub size_bytes: i64,
}

/// プロジェクト同期状況の件数サマリー。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncSummary {
    pub up_to_date: u32,
    pub outdated_copy: u32,
    pub outdated_convert: u32,
    pub external_conflict: u32,
    pub missing_on_disk: u32,
    pub unowned_matches: u32,
}

/// プロジェクト同期状況の評価結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSyncStatus {
    pub project_id: i64,
    pub project_root: String,
    pub root_missing: bool,
    pub summary: SyncSummary,
    pub links: Vec<SyncLinkStatus>,
    pub unowned_matches: Vec<UnownedMatch>,
}

/// 書き出しジョブからの同期リンク自動記録入力。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportLinkInput {
    pub project_id: i64,
    pub rel_path: String,
    /// 大文字小文字の修正前の旧相対パス（あれば削除して入れ替える）。
    pub old_rel_path: Option<String>,
    pub item_id: i64,
    pub expected_dest_hash: [u8; 32],
    pub dest_ext: String,
    pub convert_settings_json: Option<String>,
    pub source_hash_at_sync: [u8; 32],
}

/// 相対パス（POSIX `/` 区切り）の厳密な検証。
/// 空・先頭/末尾スラッシュ・`//`・`\`・NUL・`.`・`..` を拒否する。
pub(crate) fn validate_rel_path(rel_path: &str) -> Result<()> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.ends_with('/')
        || rel_path.contains('\\')
        || rel_path.contains('\0')
    {
        return Err(CoreError::Invalid(format!(
            "プロジェクト内の相対パスが不正です: {rel_path}"
        )));
    }
    for segment in rel_path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(CoreError::Invalid(format!(
                "プロジェクト内の相対パスが不正です: {rel_path}"
            )));
        }
    }
    Ok(())
}

/// 安全な非シンボリックリンク通常ファイルオープン結果。
pub(crate) enum OpenRegular {
    Opened(File, u64),
    Missing,
    SymlinkOrNonRegular,
    Unreadable(std::io::Error),
}

fn is_eloop(err: &std::io::Error) -> bool {
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "ios"
    ))]
    if err.raw_os_error() == Some(62) {
        return true;
    }
    #[cfg(target_os = "linux")]
    if err.raw_os_error() == Some(40) {
        return true;
    }
    let _ = err;
    false
}

/// `root` 配下の `rel_path` をシンボリックリンクを一切たどらずに通常ファイルとして開く。
/// 各コンポーネントで `symlink_metadata` を確認し、`O_NOFOLLOW` で開いた後 `fstat` の `(dev, ino)` 一致を検証する。
pub(crate) fn open_regular_nofollow(root: &Path, rel_path: &str) -> OpenRegular {
    if validate_rel_path(rel_path).is_err() {
        return OpenRegular::SymlinkOrNonRegular;
    }
    let segments: Vec<&str> = rel_path.split('/').collect();
    let mut cur = PathBuf::from(root);
    for (idx, seg) in segments.iter().enumerate() {
        cur.push(seg);
        let is_last = idx + 1 == segments.len();
        let meta = match std::fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound
                    || err.kind() == std::io::ErrorKind::NotADirectory =>
            {
                return OpenRegular::Missing;
            }
            Err(err) => return OpenRegular::Unreadable(err),
        };
        if meta.file_type().is_symlink() {
            return OpenRegular::SymlinkOrNonRegular;
        }
        if is_last {
            if !meta.file_type().is_file() {
                return OpenRegular::SymlinkOrNonRegular;
            }
            let expected_id = (meta.dev(), meta.ino());
            let mut opts = OpenOptions::new();
            opts.read(true);
            if O_NOFOLLOW != 0 {
                opts.custom_flags(O_NOFOLLOW);
            }
            let file = match opts.open(&cur) {
                Ok(f) => f,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    return OpenRegular::Missing;
                }
                Err(err) if is_eloop(&err) => return OpenRegular::SymlinkOrNonRegular,
                Err(err) => return OpenRegular::Unreadable(err),
            };
            let fmeta = match file.metadata() {
                Ok(m) => m,
                Err(err) => return OpenRegular::Unreadable(err),
            };
            if !fmeta.file_type().is_file() || (fmeta.dev(), fmeta.ino()) != expected_id {
                return OpenRegular::SymlinkOrNonRegular;
            }
            return OpenRegular::Opened(file, fmeta.len());
        } else if !meta.file_type().is_dir() {
            return OpenRegular::SymlinkOrNonRegular;
        }
    }
    OpenRegular::Missing
}

/// 開いたファイルの BLAKE3 ハッシュをストリーミング計算する。
fn hash_opened_file(file: &mut File) -> std::io::Result<[u8; 32]> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; HASH_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(*hasher.finalize().as_bytes())
}

fn parse_hash32(bytes: Vec<u8>, label: &str) -> Result<[u8; 32]> {
    bytes
        .try_into()
        .map_err(|_| CoreError::Invalid(format!("{label} のハッシュが 32 バイトではありません")))
}

/// 書き出しジョブがプロジェクト配下へ配置したファイルを `ownership = 'export'` として永続記録する。
/// 書き出し途中にプロジェクトやアイテムが削除された場合は何もせず `Ok(false)` を返す（書き出し本体を失敗させない）。
pub fn upsert_export_sync_link(
    conn: &Connection,
    input: &ExportLinkInput,
    now: i64,
) -> Result<bool> {
    validate_rel_path(&input.rel_path)?;
    if let Some(old) = &input.old_rel_path {
        validate_rel_path(old)?;
    }
    let project_exists: bool = conn
        .prepare_cached("SELECT 1 FROM projects WHERE id = ?1")?
        .query_row([input.project_id], |_| Ok(()))
        .optional()?
        .is_some();
    if !project_exists {
        return Ok(false);
    }
    let item_exists: bool = conn
        .prepare_cached("SELECT 1 FROM items WHERE id = ?1")?
        .query_row([input.item_id], |_| Ok(()))
        .optional()?
        .is_some();
    if !item_exists {
        return Ok(false);
    }
    if let Some(old) = input
        .old_rel_path
        .as_deref()
        .filter(|old| *old != input.rel_path)
    {
        conn.prepare_cached(
            "DELETE FROM project_sync_links WHERE project_id = ?1 AND rel_path = ?2",
        )?
        .execute(params![input.project_id, old])?;
    }
    let dest_ext = input.dest_ext.to_ascii_lowercase();
    conn.prepare_cached(
        "INSERT INTO project_sync_links
           (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext,
            convert_settings_json, source_hash_at_sync, missing_since, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'export', ?4, ?5, ?6, ?7, NULL, ?8, ?8)
         ON CONFLICT(project_id, rel_path) DO UPDATE SET
           item_id = excluded.item_id,
           ownership = 'export',
           expected_dest_hash = excluded.expected_dest_hash,
           dest_ext = excluded.dest_ext,
           convert_settings_json = excluded.convert_settings_json,
           source_hash_at_sync = excluded.source_hash_at_sync,
           missing_since = NULL,
           updated_at = excluded.updated_at",
    )?
    .execute(params![
        input.project_id,
        input.rel_path,
        input.item_id,
        &input.expected_dest_hash[..],
        dest_ext,
        input.convert_settings_json,
        &input.source_hash_at_sync[..],
        now
    ])?;
    Ok(true)
}

struct LoadedLink {
    id: i64,
    project_id: i64,
    rel_path: String,
    item_id: i64,
    ownership: SyncOwnership,
    expected_dest_hash: [u8; 32],
    dest_ext: String,
    convert_settings_json: Option<String>,
    source_hash_at_sync: [u8; 32],
    missing_since: Option<i64>,
    created_at: i64,
    updated_at: i64,
    item_title: String,
    item_ext: String,
    current_item_hash: [u8; 32],
    item_trashed: bool,
}

struct SyncSnapshot {
    project_id: i64,
    project_root: String,
    links: Vec<LoadedLink>,
    unowned_matches: Vec<UnownedMatch>,
}

fn load_sync_snapshot(conn: &Connection, project_id: i64) -> Result<SyncSnapshot> {
    let project = get_project(conn, project_id)?;
    let mut stmt = conn.prepare_cached(
        "SELECT l.id, l.project_id, l.rel_path, l.item_id, l.ownership,
                l.expected_dest_hash, l.dest_ext, l.convert_settings_json,
                l.source_hash_at_sync, l.missing_since, l.created_at, l.updated_at,
                i.title, i.ext, i.hash, i.trashed_at IS NOT NULL
           FROM project_sync_links l
           JOIN items i ON i.id = l.item_id
          WHERE l.project_id = ?1
          ORDER BY l.rel_path, l.id",
    )?;
    let rows = stmt.query_map([project_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, Vec<u8>>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, Vec<u8>>(8)?,
            r.get::<_, Option<i64>>(9)?,
            r.get::<_, i64>(10)?,
            r.get::<_, i64>(11)?,
            r.get::<_, String>(12)?,
            r.get::<_, String>(13)?,
            r.get::<_, Vec<u8>>(14)?,
            r.get::<_, bool>(15)?,
        ))
    })?;
    let mut links = Vec::new();
    let mut owned_paths = HashSet::new();
    for row in rows {
        let (
            id,
            pid,
            rel_path,
            item_id,
            ownership,
            expected_dest_hash,
            dest_ext,
            convert_settings_json,
            source_hash_at_sync,
            missing_since,
            created_at,
            updated_at,
            item_title,
            item_ext,
            current_item_hash,
            item_trashed,
        ) = row?;
        owned_paths.insert(rel_path.clone());
        links.push(LoadedLink {
            id,
            project_id: pid,
            rel_path,
            item_id,
            ownership: SyncOwnership::parse(&ownership)?,
            expected_dest_hash: parse_hash32(expected_dest_hash, "expected_dest_hash")?,
            dest_ext,
            convert_settings_json,
            source_hash_at_sync: parse_hash32(source_hash_at_sync, "source_hash_at_sync")?,
            missing_since,
            created_at,
            updated_at,
            item_title,
            item_ext,
            current_item_hash: parse_hash32(current_item_hash, "items.hash")?,
            item_trashed,
        });
    }

    let mut unowned_stmt = conn.prepare_cached(
        "SELECT f.path, f.item_id, i.title, i.ext, COALESCE(f.matched, 'current'), f.size_bytes
           FROM project_files f
           JOIN items i ON i.id = f.item_id
          WHERE f.project_id = ?1
            AND f.item_id IS NOT NULL
            AND i.trashed_at IS NULL
          ORDER BY f.path",
    )?;
    let unowned_rows = unowned_stmt.query_map([project_id], |r| {
        Ok(UnownedMatch {
            rel_path: r.get(0)?,
            item_id: r.get(1)?,
            item_title: r.get(2)?,
            item_ext: r.get(3)?,
            matched: r.get(4)?,
            size_bytes: r.get(5)?,
        })
    })?;
    let mut unowned_matches = Vec::new();
    for row in unowned_rows {
        let entry = row?;
        if !owned_paths.contains(&entry.rel_path) {
            unowned_matches.push(entry);
        }
    }

    Ok(SyncSnapshot {
        project_id: project.id,
        project_root: project.root,
        links,
        unowned_matches,
    })
}

/// 墓石（`missing_since`）の更新内容：(link_id, 期待していた旧値, 新しい値)。
type TombstoneUpdate = (i64, Option<i64>, Option<i64>);

fn evaluate_snapshot(
    snapshot: SyncSnapshot,
    now: i64,
) -> (ProjectSyncStatus, Vec<TombstoneUpdate>) {
    let root = Path::new(&snapshot.project_root);
    let root_ok = std::fs::metadata(root).is_ok_and(|m| m.is_dir());
    let mut summary = SyncSummary {
        unowned_matches: u32::try_from(snapshot.unowned_matches.len()).unwrap_or(u32::MAX),
        ..SyncSummary::default()
    };
    let mut tombstones = Vec::new();
    let mut evaluated = Vec::with_capacity(snapshot.links.len());

    for link in snapshot.links {
        let source_changed = link.current_item_hash != link.source_hash_at_sync;
        let mut missing_since = link.missing_since;
        let mut updated_at = link.updated_at;

        let state = if !root_ok {
            // プロジェクトのルート自体が欠落している間は既存の missing_since を汚さず MissingOnDisk として報告する
            SyncDriftState::MissingOnDisk
        } else {
            match open_regular_nofollow(root, &link.rel_path) {
                OpenRegular::Missing | OpenRegular::SymlinkOrNonRegular => {
                    if missing_since.is_none() {
                        tombstones.push((link.id, None, Some(now)));
                        missing_since = Some(now);
                        updated_at = now;
                    }
                    SyncDriftState::MissingOnDisk
                }
                OpenRegular::Unreadable(_) => {
                    // 通常ファイル自体は存在するが読めない場合は安全側（ExternalConflict）とし墓石は書き換えない
                    SyncDriftState::ExternalConflict
                }
                OpenRegular::Opened(mut file, _) => match hash_opened_file(&mut file) {
                    Ok(disk_hash) => {
                        if let Some(prev) = missing_since {
                            tombstones.push((link.id, Some(prev), None));
                            missing_since = None;
                            updated_at = now;
                        }
                        if disk_hash != link.expected_dest_hash {
                            SyncDriftState::ExternalConflict
                        } else if !source_changed {
                            SyncDriftState::UpToDate
                        } else if link.convert_settings_json.is_none() {
                            SyncDriftState::OutdatedCopy
                        } else {
                            SyncDriftState::OutdatedConvert
                        }
                    }
                    Err(_) => SyncDriftState::ExternalConflict,
                },
            }
        };

        match state {
            SyncDriftState::UpToDate => summary.up_to_date = summary.up_to_date.saturating_add(1),
            SyncDriftState::OutdatedCopy => {
                summary.outdated_copy = summary.outdated_copy.saturating_add(1);
            }
            SyncDriftState::OutdatedConvert => {
                summary.outdated_convert = summary.outdated_convert.saturating_add(1);
            }
            SyncDriftState::ExternalConflict => {
                summary.external_conflict = summary.external_conflict.saturating_add(1);
            }
            SyncDriftState::MissingOnDisk => {
                summary.missing_on_disk = summary.missing_on_disk.saturating_add(1);
            }
        }

        evaluated.push(SyncLinkStatus {
            id: link.id,
            project_id: link.project_id,
            rel_path: link.rel_path,
            item_id: link.item_id,
            item_title: link.item_title,
            item_ext: link.item_ext,
            item_trashed: link.item_trashed,
            ownership: link.ownership,
            state,
            source_changed,
            dest_ext: link.dest_ext,
            convert_settings_json: link.convert_settings_json,
            missing_since,
            created_at: link.created_at,
            updated_at,
        });
    }

    (
        ProjectSyncStatus {
            project_id: snapshot.project_id,
            project_root: snapshot.project_root,
            root_missing: !root_ok,
            summary,
            links: evaluated,
            unowned_matches: snapshot.unowned_matches,
        },
        tombstones,
    )
}

fn apply_tombstones(conn: &Connection, tombstones: &[TombstoneUpdate], now: i64) -> Result<()> {
    if tombstones.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "UPDATE project_sync_links
            SET missing_since = ?2, updated_at = ?3
          WHERE id = ?1 AND missing_since IS ?4",
    )?;
    for &(id, prev, next) in tombstones {
        stmt.execute(params![id, next, now, prev])?;
    }
    Ok(())
}

/// プロジェクトの同期状況とドリフト分類を読み取り専用で評価する（`missing_since` 墓石の更新のみ DB へ反映）。
pub fn project_sync_status(conn: &Connection, project_id: i64) -> Result<ProjectSyncStatus> {
    project_sync_status_at(conn, project_id, now_ms())
}

/// 時刻指定でプロジェクトの同期状況を評価する（テスト用）。
pub fn project_sync_status_at(
    conn: &Connection,
    project_id: i64,
    now: i64,
) -> Result<ProjectSyncStatus> {
    let snapshot = load_sync_snapshot(conn, project_id)?;
    let (status, tombstones) = evaluate_snapshot(snapshot, now);
    apply_tombstones(conn, &tombstones, now)?;
    Ok(status)
}

/// `Db` プール経由で同期状況を評価する（ファイルハッシュ計算中に DB ロックを持たない）。
pub fn project_sync_status_db(db: &Db, project_id: i64) -> Result<ProjectSyncStatus> {
    let now = now_ms();
    let snapshot = db.read(move |conn| load_sync_snapshot(conn, project_id))?;
    let (status, tombstones) = evaluate_snapshot(snapshot, now);
    if !tombstones.is_empty() {
        db.write(move |tx| apply_tombstones(tx, &tombstones, now))?;
    }
    Ok(status)
}

fn ext_of_rel_path(rel_path: &str) -> String {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn convert_settings_for_adopted(item_ext: &str, dest_ext: &str) -> Result<Option<String>> {
    let src_fmt = format_id(item_ext);
    let dst_fmt = format_id(dest_ext);
    if !dest_ext.is_empty()
        && let Some(dst) = dst_fmt
        && src_fmt != Some(dst)
    {
        let settings = SyncConvertSettings {
            format: dst.to_string(),
            options: serde_json::json!({}),
        };
        return Ok(Some(serde_json::to_string(&settings)?));
    }
    Ok(None)
}

fn hash_adopted_target(root: &Path, rel_path: &str) -> Result<[u8; 32]> {
    validate_rel_path(rel_path)?;
    if !std::fs::metadata(root).is_ok_and(|m| m.is_dir()) {
        return Err(CoreError::NotFound(format!(
            "プロジェクトのフォルダが見つかりません: {}",
            root.display()
        )));
    }
    match open_regular_nofollow(root, rel_path) {
        OpenRegular::Opened(mut file, _) => Ok(hash_opened_file(&mut file)?),
        OpenRegular::Missing => Err(CoreError::NotFound(format!(
            "採用対象のファイルが見つかりません: {rel_path}"
        ))),
        OpenRegular::SymlinkOrNonRegular => Err(CoreError::Invalid(format!(
            "シンボリックリンクや通常ファイル以外は同期対象に採用できません: {rel_path}"
        ))),
        OpenRegular::Unreadable(err) => Err(CoreError::Io(err)),
    }
}

fn write_adopted_link(
    conn: &Connection,
    project_id: i64,
    rel_path: &str,
    item_id: i64,
    expected_dest_hash: [u8; 32],
    now: i64,
) -> Result<SyncLink> {
    get_project(conn, project_id)?;
    let item_row: Option<(String, String, Vec<u8>, bool)> = conn
        .prepare_cached("SELECT title, ext, hash, trashed_at IS NOT NULL FROM items WHERE id = ?1")?
        .query_row([item_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((item_title, item_ext, item_hash_vec, item_trashed)) = item_row else {
        return Err(CoreError::NotFound(format!("アイテム {item_id}")));
    };
    if item_trashed {
        return Err(CoreError::Invalid(
            "ゴミ箱の中のアイテムは同期対象に採用できません".into(),
        ));
    }
    let source_hash_at_sync = parse_hash32(item_hash_vec, "items.hash")?;
    let dest_ext = ext_of_rel_path(rel_path);
    let convert_settings_json = convert_settings_for_adopted(&item_ext, &dest_ext)?;

    conn.prepare_cached(
        "INSERT INTO project_sync_links
           (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext,
            convert_settings_json, source_hash_at_sync, missing_since, created_at, updated_at)
         VALUES (?1, ?2, ?3, 'adopted', ?4, ?5, ?6, ?7, NULL, ?8, ?8)
         ON CONFLICT(project_id, rel_path) DO UPDATE SET
           item_id = excluded.item_id,
           ownership = 'adopted',
           expected_dest_hash = excluded.expected_dest_hash,
           dest_ext = excluded.dest_ext,
           convert_settings_json = excluded.convert_settings_json,
           source_hash_at_sync = excluded.source_hash_at_sync,
           missing_since = NULL,
           updated_at = excluded.updated_at",
    )?
    .execute(params![
        project_id,
        rel_path,
        item_id,
        &expected_dest_hash[..],
        dest_ext,
        convert_settings_json,
        &source_hash_at_sync[..],
        now
    ])?;

    let (id, created_at, updated_at): (i64, i64, i64) = conn
        .prepare_cached(
            "SELECT id, created_at, updated_at
               FROM project_sync_links
              WHERE project_id = ?1 AND rel_path = ?2",
        )?
        .query_row(params![project_id, rel_path], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;

    Ok(SyncLink {
        id,
        project_id,
        rel_path: rel_path.to_string(),
        item_id,
        item_title,
        item_ext,
        item_trashed: false,
        ownership: SyncOwnership::Adopted,
        expected_dest_hash,
        dest_ext,
        convert_settings_json,
        source_hash_at_sync,
        missing_since: None,
        created_at,
        updated_at,
    })
}

/// 利用者の明示操作で `rel_path` を `ownership = 'adopted'` として DB のみに記録する（ディスクには一切書き込まない）。
pub fn adopt_sync_link(
    conn: &Connection,
    project_id: i64,
    rel_path: &str,
    item_id: i64,
) -> Result<SyncLink> {
    adopt_sync_link_at(conn, project_id, rel_path, item_id, now_ms())
}

/// 時刻指定の採用処理（テスト用）。
pub fn adopt_sync_link_at(
    conn: &Connection,
    project_id: i64,
    rel_path: &str,
    item_id: i64,
    now: i64,
) -> Result<SyncLink> {
    validate_rel_path(rel_path)?;
    let project = get_project(conn, project_id)?;
    let expected_dest_hash = hash_adopted_target(Path::new(&project.root), rel_path)?;
    write_adopted_link(conn, project_id, rel_path, item_id, expected_dest_hash, now)
}

/// `Db` プール経由での採用処理（ファイルハッシュ計算中に DB ロックを持たない）。
pub fn adopt_sync_link_db(
    db: &Db,
    project_id: i64,
    rel_path: &str,
    item_id: i64,
) -> Result<SyncLink> {
    validate_rel_path(rel_path)?;
    let project = db.read(move |conn| get_project(conn, project_id))?;
    let expected_dest_hash = hash_adopted_target(Path::new(&project.root), rel_path)?;
    let rel_owned = rel_path.to_string();
    let now = now_ms();
    db.write(move |tx| {
        write_adopted_link(tx, project_id, &rel_owned, item_id, expected_dest_hash, now)
    })
}

/// 同期リンクを DB から解除する（プロジェクト内のファイルには一切触れない）。削除できたら `true`。
pub fn unlink_sync_link(conn: &Connection, project_id: i64, rel_path: &str) -> Result<bool> {
    validate_rel_path(rel_path)?;
    get_project(conn, project_id)?;
    let n = conn
        .prepare_cached("DELETE FROM project_sync_links WHERE project_id = ?1 AND rel_path = ?2")?
        .execute(params![project_id, rel_path])?;
    Ok(n > 0)
}

/// 指定したアイテム群それぞれに紐づく永続同期プロジェクト数（`COUNT(DISTINCT project_id)`）を返す。
/// 0 件のアイテムはマップに含めない（M30 重複整理警告などで再利用する）。
pub fn linked_project_counts(conn: &Connection, item_ids: &[i64]) -> Result<HashMap<i64, u32>> {
    let mut out = HashMap::new();
    if item_ids.is_empty() {
        return Ok(out);
    }
    let mut seen = HashSet::with_capacity(item_ids.len());
    let mut stmt = conn.prepare_cached(
        "SELECT COUNT(DISTINCT project_id) FROM project_sync_links WHERE item_id = ?1",
    )?;
    for &item_id in item_ids {
        if !seen.insert(item_id) {
            continue;
        }
        let count: i64 = stmt.query_row([item_id], |r| r.get(0))?;
        if count > 0 {
            out.insert(item_id, u32::try_from(count).unwrap_or(u32::MAX));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_conn;
    use crate::project::{Engine, add as add_project};

    fn insert_item(conn: &Connection, body: &[u8], ext: &str, title: &str) -> (i64, [u8; 32]) {
        let hash = *blake3::hash(body).as_bytes();
        conn.execute(
            "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
             VALUES (?1, ?2, 'image', ?3, ?4, ?5, 1, 1)",
            params![
                &hash[..],
                ext,
                body.len() as i64,
                title,
                format!("{title}.{ext}")
            ],
        )
        .unwrap();
        (conn.last_insert_rowid(), hash)
    }

    fn update_item_hash(conn: &Connection, item_id: i64, new_body: &[u8]) -> [u8; 32] {
        let new_hash = *blake3::hash(new_body).as_bytes();
        conn.execute(
            "UPDATE items SET hash = ?2, size_bytes = ?3, updated_at = 999 WHERE id = ?1",
            params![item_id, &new_hash[..], new_body.len() as i64],
        )
        .unwrap();
        new_hash
    }

    fn write_file(root: &Path, rel: &str, body: &[u8]) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn drift_classification_matrix_tombstones_recovery_and_unowned_matches() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        std::fs::create_dir_all(&root).unwrap();
        let root_c = std::fs::canonicalize(&root).unwrap();
        let conn = test_conn();
        let project_id =
            add_project(&conn, root_c.to_str().unwrap(), Engine::Godot, None, 10).unwrap();

        let (item_ok, h_ok) = insert_item(&conn, b"ok-v1", "png", "Hero");
        let (item_copy, h_copy) = insert_item(&conn, b"copy-v1", "png", "Enemy");
        let (item_conv, h_conv) = insert_item(&conn, b"conv-v1-psd", "psd", "Boss");
        let (item_conf_disk, h_conf_disk) = insert_item(&conn, b"disk-v1", "png", "Tile");
        let (item_conf_both, h_conf_both) = insert_item(&conn, b"both-v1", "png", "Icon");
        let (item_miss, h_miss) = insert_item(&conn, b"miss-v1", "png", "Prop");
        let (item_trashed, h_trashed) = insert_item(&conn, b"trash-v1", "png", "OldProp");
        let (item_unowned, h_unowned) = insert_item(&conn, b"unowned-v1", "png", "Imported");

        // ディスクに配置
        write_file(&root_c, "sprites/hero.png", b"ok-v1");
        write_file(&root_c, "sprites/enemy.png", b"copy-v1");
        let conv_out_hash = *blake3::hash(b"conv-out-png").as_bytes();
        write_file(&root_c, "sprites/boss.png", b"conv-out-png");
        write_file(&root_c, "sprites/tile.png", b"edited-externally");
        write_file(&root_c, "sprites/icon.png", b"edited-externally-2");
        write_file(&root_c, "sprites/old.png", b"trash-v1");
        write_file(&root_c, "sprites/imported.png", b"unowned-v1");
        // sprites/prop.png は欠落させる

        for input in [
            ExportLinkInput {
                project_id,
                rel_path: "sprites/hero.png".into(),
                old_rel_path: None,
                item_id: item_ok,
                expected_dest_hash: h_ok,
                dest_ext: "png".into(),
                convert_settings_json: None,
                source_hash_at_sync: h_ok,
            },
            ExportLinkInput {
                project_id,
                rel_path: "sprites/enemy.png".into(),
                old_rel_path: None,
                item_id: item_copy,
                expected_dest_hash: h_copy,
                dest_ext: "png".into(),
                convert_settings_json: None,
                source_hash_at_sync: h_copy,
            },
            ExportLinkInput {
                project_id,
                rel_path: "sprites/boss.png".into(),
                old_rel_path: None,
                item_id: item_conv,
                expected_dest_hash: conv_out_hash,
                dest_ext: "png".into(),
                convert_settings_json: Some(r#"{"format":"png","options":{}}"#.into()),
                source_hash_at_sync: h_conv,
            },
            ExportLinkInput {
                project_id,
                rel_path: "sprites/tile.png".into(),
                old_rel_path: None,
                item_id: item_conf_disk,
                expected_dest_hash: h_conf_disk,
                dest_ext: "png".into(),
                convert_settings_json: None,
                source_hash_at_sync: h_conf_disk,
            },
            ExportLinkInput {
                project_id,
                rel_path: "sprites/icon.png".into(),
                old_rel_path: None,
                item_id: item_conf_both,
                expected_dest_hash: h_conf_both,
                dest_ext: "png".into(),
                convert_settings_json: None,
                source_hash_at_sync: h_conf_both,
            },
            ExportLinkInput {
                project_id,
                rel_path: "sprites/prop.png".into(),
                old_rel_path: None,
                item_id: item_miss,
                expected_dest_hash: h_miss,
                dest_ext: "png".into(),
                convert_settings_json: None,
                source_hash_at_sync: h_miss,
            },
            ExportLinkInput {
                project_id,
                rel_path: "sprites/old.png".into(),
                old_rel_path: None,
                item_id: item_trashed,
                expected_dest_hash: h_trashed,
                dest_ext: "png".into(),
                convert_settings_json: None,
                source_hash_at_sync: h_trashed,
            },
        ] {
            assert!(upsert_export_sync_link(&conn, &input, 100).unwrap());
        }

        // project_files に所有済み・未管理一致の両方を入れる
        conn.execute(
            "INSERT INTO project_files (project_id, path, size_bytes, mtime_ns, hash, item_id, matched, seen_at)
             VALUES (?1, 'sprites/hero.png', 5, 1, ?2, ?3, 'current', 100),
                    (?1, 'sprites/imported.png', 10, 1, ?4, ?5, 'current', 100)",
            params![project_id, &h_ok[..], item_ok, &h_unowned[..], item_unowned],
        )
        .unwrap();

        // Kura 側更新 & ゴミ箱
        update_item_hash(&conn, item_copy, b"copy-v2");
        update_item_hash(&conn, item_conv, b"conv-v2-psd");
        update_item_hash(&conn, item_conf_both, b"both-v2");
        conn.execute(
            "UPDATE items SET trashed_at = 500 WHERE id = ?1",
            [item_trashed],
        )
        .unwrap();

        // 1 回目スキャン（時刻 1000）
        let s1 = project_sync_status_at(&conn, project_id, 1000).unwrap();
        assert!(!s1.root_missing);
        assert_eq!(s1.summary.up_to_date, 2); // hero + old (trashed flagged)
        assert_eq!(s1.summary.outdated_copy, 1);
        assert_eq!(s1.summary.outdated_convert, 1);
        assert_eq!(s1.summary.external_conflict, 2);
        assert_eq!(s1.summary.missing_on_disk, 1);
        assert_eq!(s1.summary.unowned_matches, 1);

        let by_path = |status: &ProjectSyncStatus, path: &str| {
            status
                .links
                .iter()
                .find(|l| l.rel_path == path)
                .unwrap()
                .clone()
        };
        assert_eq!(
            by_path(&s1, "sprites/hero.png").state,
            SyncDriftState::UpToDate
        );
        assert!(!by_path(&s1, "sprites/hero.png").item_trashed);
        assert_eq!(
            by_path(&s1, "sprites/old.png").state,
            SyncDriftState::UpToDate
        );
        assert!(by_path(&s1, "sprites/old.png").item_trashed);
        assert_eq!(
            by_path(&s1, "sprites/enemy.png").state,
            SyncDriftState::OutdatedCopy
        );
        assert!(by_path(&s1, "sprites/enemy.png").source_changed);
        assert_eq!(
            by_path(&s1, "sprites/boss.png").state,
            SyncDriftState::OutdatedConvert
        );
        assert!(by_path(&s1, "sprites/boss.png").source_changed);
        let tile = by_path(&s1, "sprites/tile.png");
        assert_eq!(tile.state, SyncDriftState::ExternalConflict);
        assert!(!tile.source_changed);
        let icon = by_path(&s1, "sprites/icon.png");
        assert_eq!(icon.state, SyncDriftState::ExternalConflict);
        assert!(icon.source_changed);
        let prop = by_path(&s1, "sprites/prop.png");
        assert_eq!(prop.state, SyncDriftState::MissingOnDisk);
        assert_eq!(prop.missing_since, Some(1000));
        assert_eq!(s1.unowned_matches.len(), 1);
        assert_eq!(s1.unowned_matches[0].rel_path, "sprites/imported.png");

        // 2 回目スキャン（時刻 2000）：missing_since は初回 1000 のまま保持され、行も消えない
        let s2 = project_sync_status_at(&conn, project_id, 2000).unwrap();
        assert_eq!(by_path(&s2, "sprites/prop.png").missing_since, Some(1000));

        // 消失ファイルをシンボリックリンクにすり替えても MissingOnDisk のまま（脱出禁止）
        let outside = dir.path().join("secret.png");
        std::fs::write(&outside, b"miss-v1").unwrap();
        std::os::unix::fs::symlink(&outside, root_c.join("sprites/prop.png")).unwrap();
        let s3 = project_sync_status_at(&conn, project_id, 3000).unwrap();
        assert_eq!(
            by_path(&s3, "sprites/prop.png").state,
            SyncDriftState::MissingOnDisk
        );
        assert_eq!(by_path(&s3, "sprites/prop.png").missing_since, Some(1000));

        // 通常ファイルとして再出現したら missing_since が NULL に戻る
        std::fs::remove_file(root_c.join("sprites/prop.png")).unwrap();
        write_file(&root_c, "sprites/prop.png", b"miss-v1");
        let s4 = project_sync_status_at(&conn, project_id, 4000).unwrap();
        let recovered = by_path(&s4, "sprites/prop.png");
        assert_eq!(recovered.state, SyncDriftState::UpToDate);
        assert_eq!(recovered.missing_since, None);
    }

    #[test]
    fn adopt_unlink_symlink_rejection_cascade_and_linked_project_counts() {
        let dir = tempfile::tempdir().unwrap();
        let root_a = dir.path().join("proj-a");
        let root_b = dir.path().join("proj-b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        let root_a = std::fs::canonicalize(&root_a).unwrap();
        let root_b = std::fs::canonicalize(&root_b).unwrap();

        let conn = test_conn();
        let proj_a =
            add_project(&conn, root_a.to_str().unwrap(), Engine::Godot, Some("A"), 1).unwrap();
        let proj_b =
            add_project(&conn, root_b.to_str().unwrap(), Engine::Unity, Some("B"), 2).unwrap();
        let (item_1, _) = insert_item(&conn, b"asset-1", "png", "Hero");
        let (item_2, _) = insert_item(&conn, b"asset-2", "png", "Unused");
        let (item_trashed, _) = insert_item(&conn, b"asset-3", "png", "Trashed");
        conn.execute(
            "UPDATE items SET trashed_at = 50 WHERE id = ?1",
            [item_trashed],
        )
        .unwrap();

        write_file(&root_a, "sprites/hero.png", b"asset-1");
        write_file(&root_a, "sprites/hero_copy.png", b"asset-1");
        write_file(&root_b, "Assets/Hero.png", b"asset-1");
        let outside = dir.path().join("outside.png");
        std::fs::write(&outside, b"asset-1").unwrap();
        std::os::unix::fs::symlink(&outside, root_a.join("sprites/link.png")).unwrap();

        // パストラバーサル・シンボリックリンク・ゴミ箱アイテムは採用拒否
        assert!(matches!(
            adopt_sync_link_at(&conn, proj_a, "../outside.png", item_1, 10),
            Err(CoreError::Invalid(_))
        ));
        assert!(matches!(
            adopt_sync_link_at(&conn, proj_a, "/etc/passwd", item_1, 10),
            Err(CoreError::Invalid(_))
        ));
        assert!(matches!(
            adopt_sync_link_at(&conn, proj_a, "sprites/link.png", item_1, 10),
            Err(CoreError::Invalid(_))
        ));
        assert!(matches!(
            adopt_sync_link_at(&conn, proj_a, "sprites/hero.png", item_trashed, 10),
            Err(CoreError::Invalid(_))
        ));

        // 正常採用（DB のみ、ファイル内容は不変）
        let adopted_a1 =
            adopt_sync_link_at(&conn, proj_a, "sprites/hero.png", item_1, 100).unwrap();
        assert_eq!(adopted_a1.ownership, SyncOwnership::Adopted);
        assert_eq!(adopted_a1.dest_ext, "png");
        assert_eq!(adopted_a1.convert_settings_json, None);
        assert_eq!(
            std::fs::read(root_a.join("sprites/hero.png")).unwrap(),
            b"asset-1"
        );

        // 同一プロジェクト内で 2 ファイル + 別プロジェクトで 1 ファイル採用 → distinct project count = 2
        adopt_sync_link_at(&conn, proj_a, "sprites/hero_copy.png", item_1, 101).unwrap();
        adopt_sync_link_at(&conn, proj_b, "Assets/Hero.png", item_1, 102).unwrap();

        let counts = linked_project_counts(&conn, &[item_1, item_2, item_1]).unwrap();
        assert_eq!(counts.get(&item_1), Some(&2));
        assert_eq!(counts.get(&item_2), None);

        // unlink は DB 行だけ消し、ディスクのファイルは触らない
        assert!(unlink_sync_link(&conn, proj_b, "Assets/Hero.png").unwrap());
        assert!(!unlink_sync_link(&conn, proj_b, "Assets/Hero.png").unwrap());
        assert!(root_b.join("Assets/Hero.png").exists());
        let counts_after = linked_project_counts(&conn, &[item_1]).unwrap();
        assert_eq!(counts_after.get(&item_1), Some(&1));

        // アイテム削除で CASCADE 掃除
        conn.execute("DELETE FROM items WHERE id = ?1", [item_1])
            .unwrap();
        let remaining: i64 = conn
            .query_row("SELECT count(*) FROM project_sync_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 0);
    }
}
