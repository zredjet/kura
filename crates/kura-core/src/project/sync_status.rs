//! プロジェクト同期所有権（`project_sync_links`）と読み取り専用ドリフト分類（M31a。docs/data-model.md §4、ADR-284）。
//!
//! - 再照合で消える `project_files` やハッシュ一致のみ（`UnownedMatch`）とは分離し、Kura が書き出したファイル
//!   （`ownership = 'export'`）と利用者が明示的に採用したファイル（`ownership = 'adopted'`）だけを永続管理する。
//! - M31a はプロジェクトのフォルダ配下に対して厳密に読み取り専用（ファイルの書き込み・改名・削除を一切しない）。
//! - パス検証・ファイル読み込みは各セグメントを `symlink_metadata` で検証し、Unix `O_NOFOLLOW | O_NONBLOCK` ＋
//!   開いた記述子の `(dev, ino)` 照合でシンボリックリンク脱出・FIFO 無限ブロック・リーフ TOCTOU を遮断する。
//!   （親ディレクトリ差し替えに対する完全な段階走査は書き込みを伴う M31b 側で `openat` により強化する。ADR-284）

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

/// 読み込み・ハッシュ計算のチャンクサイズ（64 KiB）。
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

/// Unix `O_NONBLOCK` フラグ（FIFO 差し替え時の `open()` 無限ブロックを防ぐ）。
#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "ios"
))]
pub(crate) const O_NONBLOCK: i32 = 0x0004;

#[cfg(target_os = "linux")]
pub(crate) const O_NONBLOCK: i32 = 0o4000;

#[cfg(not(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "ios",
    target_os = "linux"
)))]
pub(crate) const O_NONBLOCK: i32 = 0;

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
    /// 通常ファイル自体は存在するが権限不足（`EACCES` 等）や I/O 障害でハッシュを検証できない。
    Unreadable,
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
    /// ディスク上の実ファイルを読み取れた場合の BLAKE3 ハッシュ（小文字 16 進 64 桁）。消失／読取不可時は `None`。
    pub disk_hash: Option<String>,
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
    /// ライブラリ内いずれかのアイテムの `items.original_path`（取り込み元実体）と一致する保護対象ファイルか。
    pub is_import_source: bool,
}

/// プロジェクト同期状況の件数サマリー。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncSummary {
    pub up_to_date: u32,
    pub outdated_copy: u32,
    pub outdated_convert: u32,
    pub external_conflict: u32,
    pub missing_on_disk: u32,
    pub unreadable: u32,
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
    /// 書き出し開始時点で確認したプロジェクトの正規化ルート（場所変更・ID 再利用の検知に使う）。
    pub expected_root: String,
    /// 書き出し開始時点で確認したプロジェクトの `created_at`（ID 再利用の検知に使う）。
    pub expected_created_at: i64,
    pub rel_path: String,
    /// 大文字小文字の修正前の旧相対パス（あれば削除して入れ替える）。
    pub old_rel_path: Option<String>,
    pub item_id: i64,
    pub expected_dest_hash: [u8; 32],
    pub dest_ext: String,
    pub convert_settings_json: Option<String>,
    pub source_hash_at_sync: [u8; 32],
    /// `same == true`（実ファイル書込なし）のとき `true`：既存の `'adopted'` 所有権を `'export'` へ上書きしない。
    pub preserve_adopted: bool,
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

/// プロジェクトルートディレクトリの存在とアクセス可否を厳密に区別する。
/// - 実際に欠落（`NotFound` / `NotADirectory` / 非ディレクトリ）のみ `Ok(false)`。
/// - `PermissionDenied` 等の I/O 障害は `Err(CoreError::Io(_))` として返し、全行 `MissingOnDisk` へ誤分類しない。
pub(crate) fn probe_project_root(root: &Path) -> Result<bool> {
    let meta = match std::fs::metadata(root) {
        Ok(m) => m,
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound
                || err.kind() == std::io::ErrorKind::NotADirectory =>
        {
            return Ok(false);
        }
        Err(err) => return Err(CoreError::Io(err)),
    };
    if !meta.is_dir() {
        return Ok(false);
    }
    // POSIX では `chmod 000 root` でも `stat(root)` 自体は親ディレクトリの権限で成功するため、
    // `read_dir(root)` でルート自体の読み取り権限（EACCES）を確実に検知する。
    match std::fs::read_dir(root) {
        Ok(_) => Ok(true),
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound
                || err.kind() == std::io::ErrorKind::NotADirectory =>
        {
            Ok(false)
        }
        Err(err) => Err(CoreError::Io(err)),
    }
}

/// `root` 配下の `rel_path` をシンボリックリンクを一切たどらずに通常ファイルとして開く。
/// 各コンポーネントで `symlink_metadata` を確認し、`O_NOFOLLOW | O_NONBLOCK` で開いた後
/// `fstat` の `(dev, ino)` 一致を検証する。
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
            let flags = O_NOFOLLOW | O_NONBLOCK;
            if flags != 0 {
                opts.custom_flags(flags);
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

/// 開いたファイルの BLAKE3 ハッシュをストリーミング計算する（中断確認付き）。
fn hash_opened_file(
    file: &mut File,
    is_canceled: &dyn Fn() -> bool,
) -> std::result::Result<Option<[u8; 32]>, std::io::Error> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; HASH_CHUNK_BYTES];
    let mut since_check = 0usize;
    loop {
        if since_check >= 4 * 1024 * 1024 {
            since_check = 0;
            if is_canceled() {
                return Ok(None);
            }
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        since_check += n;
    }
    Ok(Some(*hasher.finalize().as_bytes()))
}

pub(crate) fn parse_hash32(bytes: Vec<u8>, label: &str) -> Result<[u8; 32]> {
    bytes
        .try_into()
        .map_err(|_| CoreError::Invalid(format!("{label} のハッシュが 32 バイトではありません")))
}

/// `items` テーブルの変更検知用ウォーターマーク（書込トランザクション内は FS syscall なしで一致確認する）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ItemsWatermark {
    pub count: i64,
    pub max_id: i64,
    pub max_imported_at: i64,
}

/// `items` の件数・最大 ID・最新取込時刻をインデックス利用の純 SQL で取得する（FS syscall ゼロ）。
pub(crate) fn load_items_watermark(conn: &Connection) -> Result<ItemsWatermark> {
    let (count, max_id, max_imported_at): (i64, i64, i64) = conn
        .prepare_cached(
            "SELECT
               (SELECT COUNT(*) FROM items),
               COALESCE((SELECT MAX(id) FROM items), 0),
               COALESCE((SELECT MAX(imported_at) FROM items WHERE trashed_at IS NULL), 0)",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(ItemsWatermark {
        count,
        max_id,
        max_imported_at,
    })
}

/// 4,096 件バッチの内側ループ向け O(log N) ウォーターマーク（全件カウントせず PK・index 末尾のみ確認）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FastItemsWatermark {
    pub max_id: i64,
    pub max_imported_at: i64,
    pub tail_orig: Option<String>,
}

pub(crate) fn load_fast_items_watermark(conn: &Connection) -> Result<FastItemsWatermark> {
    let (max_id, max_imported_at, tail_orig): (i64, i64, Option<String>) = conn
        .prepare_cached(
            "SELECT
               COALESCE((SELECT MAX(id) FROM items), 0),
               COALESCE((SELECT MAX(imported_at) FROM items WHERE trashed_at IS NULL), 0),
               (SELECT original_path FROM items ORDER BY id DESC LIMIT 1)",
        )?
        .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(FastItemsWatermark {
        max_id,
        max_imported_at,
        tail_orig,
    })
}

#[cfg(test)]
thread_local! {
    static IMPORT_GUARD_STAT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_import_guard_stat_calls() {
    IMPORT_GUARD_STAT_CALLS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn import_guard_stat_calls() -> usize {
    IMPORT_GUARD_STAT_CALLS.with(|c| c.get())
}

fn clean_abs_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}

/// FS syscall を一切呼ばずに正規化パスおよび macOS 既知シンボリックリンク接頭辞（`/var`↔`/private/var` 等）
/// の文字列バリアントを生成する。
fn pure_string_path_variants(path: &Path) -> Vec<PathBuf> {
    let cleaned = clean_abs_path(path);
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let mut variants = vec![cleaned.clone()];
        if let Some(s) = cleaned.to_str() {
            const PAIRS: [(&str, &str); 3] = [
                ("/private/var", "/var"),
                ("/private/tmp", "/tmp"),
                ("/private/etc", "/etc"),
            ];
            for (priv_prefix, short_prefix) in PAIRS {
                if s == priv_prefix {
                    variants.push(PathBuf::from(short_prefix));
                } else if let Some(rest) = s.strip_prefix(&format!("{priv_prefix}/")) {
                    variants.push(PathBuf::from(format!("{short_prefix}/{rest}")));
                } else if s == short_prefix {
                    variants.push(PathBuf::from(priv_prefix));
                } else if let Some(rest) = s.strip_prefix(&format!("{short_prefix}/")) {
                    variants.push(PathBuf::from(format!("{priv_prefix}/{rest}")));
                }
            }
        }
        variants
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        vec![cleaned]
    }
}

fn paths_equal_platform(a: &Path, b: &Path) -> bool {
    let va = pure_string_path_variants(a);
    let vb = pure_string_path_variants(b);
    for pa in &va {
        for pb in &vb {
            if pa == pb {
                return true;
            }
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if let (Some(sa), Some(sb)) = (pa.to_str(), pb.to_str())
                && sa.to_lowercase() == sb.to_lowercase()
            {
                return true;
            }
        }
    }
    false
}

/// 対象プロジェクト配下の `items.original_path` のみを純インメモリ文字列照合する O(1) インデックス。
/// 構築・照合ともに **FS syscall を一切呼ばない**（10 万件ライブラリでも高速・書込ロック内で安全）。
pub(crate) struct ImportSourcePathIndex {
    root: PathBuf,
    root_aliases: Vec<PathBuf>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    root_lower_aliases: Vec<String>,
    exact_paths: HashSet<PathBuf>,
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    lower_paths: HashSet<String>,
}

impl ImportSourcePathIndex {
    fn new(root: &Path) -> Self {
        let cleaned_root = clean_abs_path(root);
        let root_aliases = pure_string_path_variants(&cleaned_root);
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let root_lower_aliases = root_aliases
            .iter()
            .filter_map(|p| p.to_str().map(str::to_lowercase))
            .collect();
        Self {
            root: cleaned_root,
            root_aliases,
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            root_lower_aliases,
            exact_paths: HashSet::new(),
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            lower_paths: HashSet::new(),
        }
    }

    fn is_under_root(&self, variant: &Path) -> bool {
        if self.root_aliases.iter().any(|r| variant.starts_with(r)) {
            return true;
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if let Some(s) = variant.to_str() {
            let lower = s.to_lowercase();
            for alias in &self.root_lower_aliases {
                if lower == *alias
                    || (lower.len() > alias.len()
                        && lower.starts_with(alias.as_str())
                        && lower.as_bytes()[alias.len()] == b'/')
                {
                    return true;
                }
            }
        }
        false
    }

    fn insert_if_relevant(&mut self, raw: &str) {
        if raw.is_empty() {
            return;
        }
        let variants = pure_string_path_variants(Path::new(raw));
        if !variants.iter().any(|v| self.is_under_root(v)) {
            return;
        }
        for v in variants {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if let Some(s) = v.to_str() {
                self.lower_paths.insert(s.to_lowercase());
            }
            self.exact_paths.insert(v);
        }
    }

    /// `items.original_path` から `root` 配下に該当する文字列だけを O(1) 照合セットへ読み込む（FS syscall ゼロ）。
    pub(crate) fn load_for_root(conn: &Connection, root: &Path) -> Result<Self> {
        let mut idx = Self::new(root);
        let mut stmt = conn.prepare_cached(
            "SELECT original_path
               FROM items
              WHERE original_path IS NOT NULL AND original_path != ''",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            idx.insert_if_relevant(&row?);
        }
        Ok(idx)
    }

    /// プロジェクト相対パス `rel_path` が純文字列照合で取り込み元と一致するか（O(1)、FS syscall ゼロ）。
    pub(crate) fn matches_rel(&self, rel_path: &str) -> bool {
        let abs = rel_path
            .split('/')
            .fold(self.root.clone(), |p, seg| p.join(seg));
        self.matches_abs(&abs)
    }

    pub(crate) fn matches_abs(&self, abs: &Path) -> bool {
        for v in pure_string_path_variants(abs) {
            if self.exact_paths.contains(&v) {
                return true;
            }
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if let Some(s) = v.to_str()
                && self.lower_paths.contains(&s.to_lowercase())
            {
                return true;
            }
        }
        false
    }
}

/// 対象ファイルの `size_bytes`（`idx_items_size` インデックス利用）および対象 `item_id`（主キー利用）で
/// `(dev, ino)` / シンボリックリンク別名照合が必要な少数の `items.original_path` 候補だけを SQL で抽出する。
/// 10 万件ライブラリでもサイズ一致・対象 ID の数行だけを返し、FS syscall は一切呼ばない。
pub(crate) fn load_alias_candidates(
    conn: &Connection,
    sizes: &[i64],
    item_ids: &[i64],
) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if !sizes.is_empty() {
        let mut seen_sizes = HashSet::with_capacity(sizes.len());
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT original_path
               FROM items
              WHERE size_bytes = ?1
                AND original_path IS NOT NULL
                AND original_path != ''",
        )?;
        for &size in sizes {
            if !seen_sizes.insert(size) {
                continue;
            }
            let rows = stmt.query_map([size], |r| r.get::<_, String>(0))?;
            for row in rows {
                let p = row?;
                if seen.insert(p.clone()) {
                    out.push(p);
                }
            }
        }
    }

    if !item_ids.is_empty() {
        let mut seen_ids = HashSet::with_capacity(item_ids.len());
        let mut stmt = conn.prepare_cached(
            "SELECT original_path
               FROM items
              WHERE id = ?1
                AND original_path IS NOT NULL
                AND original_path != ''",
        )?;
        for &id in item_ids {
            if !seen_ids.insert(id) {
                continue;
            }
            if let Some(p) = stmt.query_row([id], |r| r.get::<_, String>(0)).optional()?
                && seen.insert(p.clone())
            {
                out.push(p);
            }
        }
    }

    Ok(out)
}

/// 候補 `original_path` 1 件の実体 `(dev, ino)` と正規化パス（DB 書込ロック外でのみ取得する）。
#[derive(Debug, Clone, Default)]
pub(crate) struct CandidateStat {
    dev_inos: Vec<(u64, u64)>,
    canon_paths: Vec<PathBuf>,
}

impl CandidateStat {
    pub(crate) fn matches(
        &self,
        root: &Path,
        rel_path: &str,
        target_dev_ino: Option<(u64, u64)>,
    ) -> bool {
        if let Some(id) = target_dev_ino
            && self.dev_inos.contains(&id)
        {
            return true;
        }
        let target_abs = rel_path
            .split('/')
            .fold(clean_abs_path(root), |p, seg| p.join(seg));
        self.canon_paths
            .iter()
            .any(|cp| paths_equal_platform(cp, &target_abs))
    }
}

/// DB 書込ロックの**外**で、SQL で絞り込んだ少数の `original_path` 候補だけを `stat` する。
pub(crate) fn stat_candidate_path(raw: &str) -> CandidateStat {
    #[cfg(test)]
    IMPORT_GUARD_STAT_CALLS.with(|c| c.set(c.get().saturating_add(1)));

    let mut out = CandidateStat::default();
    if raw.is_empty() {
        return out;
    }
    let p = Path::new(raw);
    if let Ok(meta) = std::fs::metadata(p) {
        out.dev_inos.push((meta.dev(), meta.ino()));
        if let Ok(canon) = std::fs::canonicalize(p) {
            out.canon_paths.push(canon);
        }
    }
    if let Ok(smeta) = std::fs::symlink_metadata(p) {
        let id = (smeta.dev(), smeta.ino());
        if !out.dev_inos.contains(&id) {
            out.dev_inos.push(id);
        }
    }
    if let (Some(parent), Some(name)) = (p.parent(), p.file_name())
        && let Ok(canon_parent) = std::fs::canonicalize(parent)
    {
        let joined = canon_parent.join(name);
        if !out.canon_paths.contains(&joined) {
            out.canon_paths.push(joined);
        }
    }
    out
}

/// 絞り込んだ候補群（`candidates`）のうち、いずれかが対象ファイルの実体 `(dev, ino)` または正規化パスと一致するか。
/// 必ず DB 書込ロック外で呼び出すこと。
pub(crate) fn candidates_match_target(
    candidates: &[String],
    root: &Path,
    rel_path: &str,
    target_dev_ino: Option<(u64, u64)>,
    stat_cache: &mut HashMap<String, CandidateStat>,
    is_canceled: &dyn Fn() -> bool,
) -> Result<bool> {
    for (idx, cand) in candidates.iter().enumerate() {
        if idx % 64 == 0 && is_canceled() {
            return Err(CoreError::Canceled);
        }
        let st = stat_cache
            .entry(cand.clone())
            .or_insert_with(|| stat_candidate_path(cand));
        if st.matches(root, rel_path, target_dev_ino) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 4,096 件規模の再同期バッチ全体で使い回す取り込み元保護ガード（必ず DB 書込ロック外で使う）。
/// - ① 純インメモリ文字列照合（`ImportSourcePathIndex`、FS syscall ゼロ）を O(1) で判定し、
/// - ② `(dev, ino)` / シンボリックリンク別名照合が必要な場合のみ `size_bytes` / `item_id` で SQL 絞り込みして
///   該当数行だけを `stat`（＋キャッシュ）する。
/// - バッチ途中の並行取り込みは O(log N) の `FastItemsWatermark` で検知して差分反映する。
pub(crate) struct BatchImportSourceGuard {
    root: PathBuf,
    watermark: FastItemsWatermark,
    path_index: ImportSourcePathIndex,
    size_candidates: HashMap<i64, Vec<String>>,
    item_candidates: HashMap<i64, Option<String>>,
    stat_cache: HashMap<String, CandidateStat>,
}

impl BatchImportSourceGuard {
    pub(crate) fn load(db: &Db, root: &Path) -> Result<Self> {
        let root_buf = clean_abs_path(root);
        let root_for_read = root_buf.clone();
        let (watermark, path_index) = db.read(move |conn| {
            let wm = load_fast_items_watermark(conn)?;
            let idx = ImportSourcePathIndex::load_for_root(conn, &root_for_read)?;
            Ok((wm, idx))
        })?;
        Ok(Self {
            root: root_buf,
            watermark,
            path_index,
            size_candidates: HashMap::new(),
            item_candidates: HashMap::new(),
            stat_cache: HashMap::new(),
        })
    }

    fn refresh_if_changed(&mut self, db: &Db) -> Result<()> {
        let now_wm = db.read(load_fast_items_watermark)?;
        if now_wm == self.watermark {
            return Ok(());
        }
        if now_wm.max_id > self.watermark.max_id
            && now_wm.max_imported_at >= self.watermark.max_imported_at
        {
            let prev_max = self.watermark.max_id;
            let new_paths = db.read(move |conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT original_path
                       FROM items
                      WHERE id > ?1
                        AND original_path IS NOT NULL
                        AND original_path != ''",
                )?;
                let rows = stmt.query_map([prev_max], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                Ok(out)
            })?;
            for p in &new_paths {
                self.path_index.insert_if_relevant(p);
            }
            self.size_candidates.clear();
            self.item_candidates.clear();
            self.watermark = now_wm;
        } else {
            let root_for_read = self.root.clone();
            let idx =
                db.read(move |conn| ImportSourcePathIndex::load_for_root(conn, &root_for_read))?;
            self.path_index = idx;
            self.size_candidates.clear();
            self.item_candidates.clear();
            self.stat_cache.clear();
            self.watermark = now_wm;
        }
        Ok(())
    }

    /// 対象 1 件が取り込み元（`items.original_path` の文字列一致または `(dev, ino)`・symlink 別名）に該当するか判定する。
    /// `fresh_stat = true` のときは絞り込んだ少数候補の `stat` 結果だけを再計測し、置換直前のオンディスク差し替えも捉える。
    pub(crate) fn matches_target(
        &mut self,
        db: &Db,
        rel_path: &str,
        item_id: i64,
        target_disk: Option<((u64, u64), u64)>,
        extra_size_hint: Option<u64>,
        fresh_stat: bool,
    ) -> Result<bool> {
        self.refresh_if_changed(db)?;
        if self.path_index.matches_rel(rel_path) {
            return Ok(true);
        }

        let mut needed_sizes = Vec::new();
        if let Some((_, sz)) = target_disk {
            let sz_i = i64::try_from(sz).unwrap_or(i64::MAX);
            if !self.size_candidates.contains_key(&sz_i) {
                needed_sizes.push(sz_i);
            }
        }
        if let Some(hint) = extra_size_hint {
            let hint_i = i64::try_from(hint).unwrap_or(i64::MAX);
            if !self.size_candidates.contains_key(&hint_i) && !needed_sizes.contains(&hint_i) {
                needed_sizes.push(hint_i);
            }
        }
        let need_item = !self.item_candidates.contains_key(&item_id);

        if !needed_sizes.is_empty() || need_item {
            let sizes_q = needed_sizes.clone();
            let (fetched_sizes, fetched_item) = db.read(move |conn| {
                let mut by_size = Vec::with_capacity(sizes_q.len());
                if !sizes_q.is_empty() {
                    let mut stmt = conn.prepare_cached(
                        "SELECT DISTINCT original_path
                           FROM items
                          WHERE size_bytes = ?1
                            AND original_path IS NOT NULL
                            AND original_path != ''",
                    )?;
                    for s in sizes_q {
                        let rows = stmt.query_map([s], |r| r.get::<_, String>(0))?;
                        let mut paths = Vec::new();
                        for r in rows {
                            paths.push(r?);
                        }
                        by_size.push((s, paths));
                    }
                }
                let item_orig = if need_item {
                    conn.prepare_cached(
                        "SELECT original_path
                           FROM items
                          WHERE id = ?1
                            AND original_path IS NOT NULL
                            AND original_path != ''",
                    )?
                    .query_row([item_id], |r| r.get::<_, String>(0))
                    .optional()?
                } else {
                    None
                };
                Ok((by_size, item_orig))
            })?;
            for (s, paths) in fetched_sizes {
                self.size_candidates.insert(s, paths);
            }
            if need_item {
                self.item_candidates.insert(item_id, fetched_item);
            }
        }

        let mut candidates: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        if let Some(Some(p)) = self.item_candidates.get(&item_id)
            && seen.insert(p.clone())
        {
            candidates.push(p.clone());
        }
        if let Some((_, sz)) = target_disk {
            let sz_i = i64::try_from(sz).unwrap_or(i64::MAX);
            if let Some(paths) = self.size_candidates.get(&sz_i) {
                for p in paths {
                    if seen.insert(p.clone()) {
                        candidates.push(p.clone());
                    }
                }
            }
        }
        if let Some(hint) = extra_size_hint {
            let hint_i = i64::try_from(hint).unwrap_or(i64::MAX);
            if let Some(paths) = self.size_candidates.get(&hint_i) {
                for p in paths {
                    if seen.insert(p.clone()) {
                        candidates.push(p.clone());
                    }
                }
            }
        }

        let target_dev_ino = target_disk.map(|(di, _)| di);
        for cand in &candidates {
            let matched = if fresh_stat {
                let s = stat_candidate_path(cand);
                let hit = s.matches(&self.root, rel_path, target_dev_ino);
                self.stat_cache.insert(cand.clone(), s);
                hit
            } else {
                self.stat_cache
                    .entry(cand.clone())
                    .or_insert_with(|| stat_candidate_path(cand))
                    .matches(&self.root, rel_path, target_dev_ino)
            };
            if matched {
                return Ok(true);
            }
        }

        Ok(false)
    }
}

/// プロジェクト行が `(id, root, created_at)` のすべてで同一か確認する（`project/scan.rs::alive` と統一）。
pub(crate) fn project_alive(
    conn: &Connection,
    id: i64,
    root: &str,
    created_at: i64,
) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM projects WHERE id = ?1 AND root = ?2 AND created_at = ?3")?
        .query_row(params![id, root, created_at], |_| Ok(()))
        .optional()?
        .is_some())
}

/// 書き出しジョブがプロジェクト配下へ配置したファイルを `project_sync_links` へ永続記録する。
/// 書き出し途中にプロジェクトが移動・削除・ID 再利用された場合、またはアイテムが削除された場合は何もせず `Ok(false)` を返す。
pub fn upsert_export_sync_link(
    conn: &Connection,
    input: &ExportLinkInput,
    now: i64,
) -> Result<bool> {
    validate_rel_path(&input.rel_path)?;
    if let Some(old) = &input.old_rel_path {
        validate_rel_path(old)?;
    }
    if !project_alive(
        conn,
        input.project_id,
        &input.expected_root,
        input.expected_created_at,
    )? {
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

    let mut carried_adopted = false;
    if let Some(old) = input
        .old_rel_path
        .as_deref()
        .filter(|old| *old != input.rel_path)
    {
        if input.preserve_adopted {
            let old_owner: Option<String> = conn
                .prepare_cached(
                    "SELECT ownership FROM project_sync_links WHERE project_id = ?1 AND rel_path = ?2",
                )?
                .query_row(params![input.project_id, old], |r| r.get(0))
                .optional()?;
            carried_adopted = old_owner.as_deref() == Some("adopted");
        }
        conn.prepare_cached(
            "DELETE FROM project_sync_links WHERE project_id = ?1 AND rel_path = ?2",
        )?
        .execute(params![input.project_id, old])?;
    }

    let dest_ext = input.dest_ext.to_ascii_lowercase();
    let initial_ownership = if input.preserve_adopted && carried_adopted {
        "adopted"
    } else {
        "export"
    };

    if input.preserve_adopted {
        conn.prepare_cached(
            "INSERT INTO project_sync_links
               (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext,
                convert_settings_json, source_hash_at_sync, missing_since, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?9, ?4, ?5, ?6, ?7, NULL, ?8, ?8)
             ON CONFLICT(project_id, rel_path) DO UPDATE SET
               item_id = excluded.item_id,
               ownership = CASE
                 WHEN project_sync_links.ownership = 'adopted' THEN 'adopted'
                 ELSE excluded.ownership
               END,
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
            now,
            initial_ownership
        ])?;
    } else {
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
    }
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
    project_created_at: i64,
    links: Vec<LoadedLink>,
    unowned_matches: Vec<UnownedMatch>,
    import_path_index: Option<ImportSourcePathIndex>,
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
            is_import_source: false,
        })
    })?;
    let mut unowned_matches = Vec::new();
    for row in unowned_rows {
        let entry = row?;
        if !owned_paths.contains(&entry.rel_path) {
            unowned_matches.push(entry);
        }
    }
    let import_path_index = if unowned_matches.is_empty() {
        None
    } else {
        Some(ImportSourcePathIndex::load_for_root(
            conn,
            Path::new(&project.root),
        )?)
    };

    Ok(SyncSnapshot {
        project_id: project.id,
        project_root: project.root,
        project_created_at: project.created_at,
        links,
        unowned_matches,
        import_path_index,
    })
}

/// 墓石（`missing_since`）の厳密 CAS 更新内容。
struct TombstoneUpdate {
    id: i64,
    prev_missing_since: Option<i64>,
    next_missing_since: Option<i64>,
    prev_updated_at: i64,
    item_id: i64,
    ownership: &'static str,
    expected_dest_hash: [u8; 32],
}

struct UnownedAliasProbe {
    index: usize,
    rel_path: String,
    item_id: i64,
    dev_ino: (u64, u64),
    size_bytes: i64,
}

fn evaluate_snapshot(
    snapshot: SyncSnapshot,
    now: i64,
    is_canceled: &dyn Fn() -> bool,
) -> Result<(
    ProjectSyncStatus,
    Vec<TombstoneUpdate>,
    i64,
    Vec<UnownedAliasProbe>,
)> {
    if is_canceled() {
        return Err(CoreError::Canceled);
    }
    let root = Path::new(&snapshot.project_root);
    let root_ok = probe_project_root(root)?;
    let mut summary = SyncSummary {
        unowned_matches: u32::try_from(snapshot.unowned_matches.len()).unwrap_or(u32::MAX),
        ..SyncSummary::default()
    };
    let mut tombstones = Vec::new();
    let mut evaluated = Vec::with_capacity(snapshot.links.len());

    for link in snapshot.links {
        if is_canceled() {
            return Err(CoreError::Canceled);
        }
        let source_changed = link.current_item_hash != link.source_hash_at_sync;
        let orig_missing_since = link.missing_since;
        let orig_updated_at = link.updated_at;
        let mut missing_since = orig_missing_since;
        let mut updated_at = orig_updated_at;
        let mut disk_hash_hex: Option<String> = None;

        let state = if !root_ok {
            // プロジェクトのルート自体が欠落している間は既存の missing_since を汚さず MissingOnDisk として報告する
            SyncDriftState::MissingOnDisk
        } else {
            match open_regular_nofollow(root, &link.rel_path) {
                OpenRegular::Missing | OpenRegular::SymlinkOrNonRegular => {
                    if missing_since.is_none() {
                        tombstones.push(TombstoneUpdate {
                            id: link.id,
                            prev_missing_since: None,
                            next_missing_since: Some(now),
                            prev_updated_at: orig_updated_at,
                            item_id: link.item_id,
                            ownership: link.ownership.as_str(),
                            expected_dest_hash: link.expected_dest_hash,
                        });
                        missing_since = Some(now);
                        updated_at = now;
                    }
                    SyncDriftState::MissingOnDisk
                }
                OpenRegular::Unreadable(_) => {
                    // 通常ファイル自体は存在するが権限等で読めない：ExternalConflict とは分離し墓石も書き換えない
                    SyncDriftState::Unreadable
                }
                OpenRegular::Opened(mut file, _) => {
                    match hash_opened_file(&mut file, is_canceled) {
                        Ok(None) => return Err(CoreError::Canceled),
                        Ok(Some(disk_hash)) => {
                            disk_hash_hex = Some(crate::library::hex(&disk_hash));
                            if let Some(prev) = missing_since {
                                tombstones.push(TombstoneUpdate {
                                    id: link.id,
                                    prev_missing_since: Some(prev),
                                    next_missing_since: None,
                                    prev_updated_at: orig_updated_at,
                                    item_id: link.item_id,
                                    ownership: link.ownership.as_str(),
                                    expected_dest_hash: link.expected_dest_hash,
                                });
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
                        Err(_) => SyncDriftState::Unreadable,
                    }
                }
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
            SyncDriftState::Unreadable => {
                summary.unreadable = summary.unreadable.saturating_add(1);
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
            disk_hash: disk_hash_hex,
            dest_ext: link.dest_ext,
            convert_settings_json: link.convert_settings_json,
            missing_since,
            created_at: link.created_at,
            updated_at,
        });
    }

    let mut unowned_matches = snapshot.unowned_matches;
    let mut alias_probes = Vec::new();
    for (idx, entry) in unowned_matches.iter_mut().enumerate() {
        if is_canceled() {
            return Err(CoreError::Canceled);
        }
        // ① 純インメモリ文字列照合（O(1)・FS syscall ゼロ）
        if snapshot
            .import_path_index
            .as_ref()
            .is_some_and(|pi| pi.matches_rel(&entry.rel_path))
        {
            entry.is_import_source = true;
            continue;
        }
        // ② ハードリンク／シンボリックリンク経由の (dev, ino) 照合が必要な対象だけ実サイズと inode を記録する
        if root_ok
            && let OpenRegular::Opened(file, _) = open_regular_nofollow(root, &entry.rel_path)
            && let Ok(meta) = file.metadata()
        {
            alias_probes.push(UnownedAliasProbe {
                index: idx,
                rel_path: entry.rel_path.clone(),
                item_id: entry.item_id,
                dev_ino: (meta.dev(), meta.ino()),
                size_bytes: i64::try_from(meta.len()).unwrap_or(i64::MAX),
            });
        }
    }

    // 墓石反映直前にルート存在を再確認（走査中に外付けボリュームが外れた場合は墓石を破棄する）
    let mut root_missing = !root_ok;
    if root_ok && !tombstones.is_empty() && !probe_project_root(root)? {
        tombstones.clear();
        root_missing = true;
    }

    Ok((
        ProjectSyncStatus {
            project_id: snapshot.project_id,
            project_root: snapshot.project_root,
            root_missing,
            summary,
            links: evaluated,
            unowned_matches,
        },
        tombstones,
        snapshot.project_created_at,
        alias_probes,
    ))
}

fn apply_unowned_alias_matches(
    unowned_matches: &mut [UnownedMatch],
    root: &Path,
    probes: &[UnownedAliasProbe],
    candidates: &[String],
    is_canceled: &dyn Fn() -> bool,
) -> Result<()> {
    if probes.is_empty() || candidates.is_empty() {
        return Ok(());
    }
    let mut stat_cache = HashMap::with_capacity(candidates.len());
    for probe in probes {
        if is_canceled() {
            return Err(CoreError::Canceled);
        }
        if candidates_match_target(
            candidates,
            root,
            &probe.rel_path,
            Some(probe.dev_ino),
            &mut stat_cache,
            is_canceled,
        )? {
            unowned_matches[probe.index].is_import_source = true;
        }
    }
    Ok(())
}

fn apply_tombstones(
    conn: &Connection,
    project_id: i64,
    expected_root: &str,
    expected_created_at: i64,
    tombstones: &[TombstoneUpdate],
    now: i64,
) -> Result<()> {
    if tombstones.is_empty() {
        return Ok(());
    }
    if !project_alive(conn, project_id, expected_root, expected_created_at)? {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "UPDATE project_sync_links
            SET missing_since = ?2, updated_at = ?3
          WHERE id = ?1
            AND missing_since IS ?4
            AND updated_at = ?5
            AND item_id = ?6
            AND ownership = ?7
            AND expected_dest_hash = ?8",
    )?;
    for u in tombstones {
        stmt.execute(params![
            u.id,
            u.next_missing_since,
            now,
            u.prev_missing_since,
            u.prev_updated_at,
            u.item_id,
            u.ownership,
            &u.expected_dest_hash[..]
        ])?;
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
    let (mut status, tombstones, created_at, alias_probes) =
        evaluate_snapshot(snapshot, now, &|| false)?;
    if !alias_probes.is_empty() {
        let sizes: Vec<i64> = alias_probes.iter().map(|p| p.size_bytes).collect();
        let ids: Vec<i64> = alias_probes.iter().map(|p| p.item_id).collect();
        let candidates = load_alias_candidates(conn, &sizes, &ids)?;
        apply_unowned_alias_matches(
            &mut status.unowned_matches,
            Path::new(&status.project_root),
            &alias_probes,
            &candidates,
            &|| false,
        )?;
    }
    apply_tombstones(
        conn,
        status.project_id,
        &status.project_root,
        created_at,
        &tombstones,
        now,
    )?;
    Ok(status)
}

/// `Db` プール経由で同期状況を評価する（ファイルハッシュ計算中に DB ロックを持たない）。
pub fn project_sync_status_db(db: &Db, project_id: i64) -> Result<ProjectSyncStatus> {
    project_sync_status_db_cancellable(db, project_id, &|| false)
}

/// 中断フラグ対応の `Db` プール経由同期状況評価（セッション終了時に即中断する）。
pub fn project_sync_status_db_cancellable(
    db: &Db,
    project_id: i64,
    is_canceled: &dyn Fn() -> bool,
) -> Result<ProjectSyncStatus> {
    if is_canceled() {
        return Err(CoreError::Canceled);
    }
    let now = now_ms();
    let snapshot = db.read(move |conn| load_sync_snapshot(conn, project_id))?;
    let (mut status, tombstones, created_at, alias_probes) =
        evaluate_snapshot(snapshot, now, is_canceled)?;
    if !alias_probes.is_empty() {
        if is_canceled() {
            return Err(CoreError::Canceled);
        }
        let sizes: Vec<i64> = alias_probes.iter().map(|p| p.size_bytes).collect();
        let ids: Vec<i64> = alias_probes.iter().map(|p| p.item_id).collect();
        let candidates = db.read(move |conn| load_alias_candidates(conn, &sizes, &ids))?;
        apply_unowned_alias_matches(
            &mut status.unowned_matches,
            Path::new(&status.project_root),
            &alias_probes,
            &candidates,
            is_canceled,
        )?;
    }
    if !tombstones.is_empty() {
        if is_canceled() {
            return Err(CoreError::Canceled);
        }
        let pid = status.project_id;
        let root_str = status.project_root.clone();
        let vanished = db.write(move |tx| {
            // 書込直前にもルート存在を再確認（ハッシュ完了〜書込直前の取り外しにも対応し I/O エラーは伝播する）
            if !probe_project_root(Path::new(&root_str))? {
                return Ok(true);
            }
            apply_tombstones(tx, pid, &root_str, created_at, &tombstones, now)?;
            Ok(false)
        })?;
        if vanished {
            status.root_missing = true;
        }
    }
    Ok(status)
}

pub(crate) fn ext_of_rel_path(rel_path: &str) -> String {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

fn convert_settings_for_format(format: &str) -> Result<String> {
    let settings = SyncConvertSettings {
        format: format.to_string(),
        options: serde_json::json!({}),
    };
    Ok(serde_json::to_string(&settings)?)
}

fn hash_adopted_target(root: &Path, rel_path: &str) -> Result<([u8; 32], (u64, u64), i64)> {
    validate_rel_path(rel_path)?;
    if !probe_project_root(root)? {
        return Err(CoreError::NotFound(format!(
            "プロジェクトのフォルダが見つかりません: {}",
            root.display()
        )));
    }
    match open_regular_nofollow(root, rel_path) {
        OpenRegular::Opened(mut file, _) => {
            let meta = file.metadata()?;
            let dev_ino = (meta.dev(), meta.ino());
            let size_bytes = i64::try_from(meta.len()).unwrap_or(i64::MAX);
            match hash_opened_file(&mut file, &|| false)? {
                Some(hash) => Ok((hash, dev_ino, size_bytes)),
                None => Err(CoreError::Canceled),
            }
        }
        OpenRegular::Missing => Err(CoreError::NotFound(format!(
            "採用対象のファイルが見つかりません: {rel_path}"
        ))),
        OpenRegular::SymlinkOrNonRegular => Err(CoreError::Invalid(format!(
            "シンボリックリンクや通常ファイル以外は同期対象に採用できません: {rel_path}"
        ))),
        OpenRegular::Unreadable(err) => Err(CoreError::Io(err)),
    }
}

/// 採用対象ファイルの `disk_hash` が `item_id` に由来するか検証し、由来に応じた
/// `(source_hash_at_sync, convert_settings_json)` を決定する。
fn resolve_adopted_provenance(
    conn: &Connection,
    item_id: i64,
    item_hash: [u8; 32],
    item_ext: &str,
    dest_ext: &str,
    disk_hash: [u8; 32],
) -> Result<([u8; 32], Option<String>)> {
    // 1. current（現在の items.hash と一致）
    if disk_hash == item_hash {
        return Ok((item_hash, None));
    }
    // 2. original / past version（item_versions.output_hash と一致 → source_hash_at_sync = disk_hash で Outdated 判定）
    let version_ext: Option<String> = conn
        .prepare_cached(
            "SELECT ext
               FROM item_versions
              WHERE output_hash = ?1 AND item_id = ?2
              ORDER BY version <> 0, version DESC
              LIMIT 1",
        )?
        .query_row(params![&disk_hash[..], item_id], |r| r.get(0))
        .optional()?;
    if version_ext.is_some() {
        let convert = if !dest_ext.is_empty()
            && let Some(dst_fmt) = format_id(dest_ext)
            && format_id(item_ext) != Some(dst_fmt)
        {
            Some(convert_settings_for_format(dst_fmt)?)
        } else {
            None
        };
        return Ok((disk_hash, convert));
    }
    // 3. output（item_outputs の変換出力と一致 → source_hash_at_sync = item_outputs.source_hash）
    let output_row: Option<(Vec<u8>, String)> = conn
        .prepare_cached(
            "SELECT source_hash, ext
               FROM item_outputs
              WHERE hash = ?1 AND item_id = ?2
              LIMIT 1",
        )?
        .query_row(params![&disk_hash[..], item_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    if let Some((src_hash_vec, out_ext)) = output_row {
        let src_hash = parse_hash32(src_hash_vec, "item_outputs.source_hash")?;
        let fmt = format_id(&out_ext)
            .or_else(|| format_id(dest_ext))
            .unwrap_or(&out_ext);
        let convert = if fmt.is_empty() {
            None
        } else {
            Some(convert_settings_for_format(fmt)?)
        };
        return Ok((src_hash, convert));
    }
    Err(CoreError::Conflict(
        "ディスク上のファイルが指定アイテムの現在・元・過去版・書き出し出力のいずれとも一致しないため採用できません".into(),
    ))
}

enum AdoptWrite {
    Written(Box<SyncLink>),
    NeedsRecheck,
}

/// 書き込みトランザクション内で `adopted` リンクを確定する（**FS syscall を一切呼ばない**）。
/// 直前のロック外検証以降に `items` のウォーターマークが変化し未検証の別名候補が増えた場合のみ
/// `Ok(AdoptWrite::NeedsRecheck)` を返してロック外での再検証を促す。
#[allow(clippy::too_many_arguments)]
fn write_adopted_link(
    conn: &Connection,
    project_id: i64,
    expected_root: &str,
    expected_created_at: i64,
    rel_path: &str,
    item_id: i64,
    expected_dest_hash: [u8; 32],
    target_size: i64,
    pre_watermark: ItemsWatermark,
    checked_candidates: &HashSet<String>,
    now: i64,
) -> Result<AdoptWrite> {
    if !project_alive(conn, project_id, expected_root, expected_created_at)? {
        return Err(CoreError::Conflict(
            "プロジェクトの場所が変更されたか削除されたため採用を中止しました".into(),
        ));
    }
    // 取り込み元保護（CLAUDE.md 絶対規約）：書込トランザクション内は FS syscall ゼロの純 SQL のみで再確認
    let current_watermark = load_items_watermark(conn)?;
    if current_watermark != pre_watermark {
        let path_idx = ImportSourcePathIndex::load_for_root(conn, Path::new(expected_root))?;
        if path_idx.matches_rel(rel_path) {
            return Err(CoreError::Conflict(format!(
                "取り込み元ファイルは同期対象に採用できません（元ファイル保護）: {rel_path}"
            )));
        }
        let latest_candidates = load_alias_candidates(conn, &[target_size], &[item_id])?;
        if latest_candidates
            .iter()
            .any(|cand| !checked_candidates.contains(cand))
        {
            return Ok(AdoptWrite::NeedsRecheck);
        }
    }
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
    let item_hash = parse_hash32(item_hash_vec, "items.hash")?;
    let dest_ext = ext_of_rel_path(rel_path);
    let (source_hash_at_sync, convert_settings_json) = resolve_adopted_provenance(
        conn,
        item_id,
        item_hash,
        &item_ext,
        &dest_ext,
        expected_dest_hash,
    )?;

    // Insert-only：既存の 'export' / 'adopted' 行を通知なしに上書きせず Conflict で拒否する
    let inserted = conn
        .prepare_cached(
            "INSERT INTO project_sync_links
               (project_id, rel_path, item_id, ownership, expected_dest_hash, dest_ext,
                convert_settings_json, source_hash_at_sync, missing_since, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'adopted', ?4, ?5, ?6, ?7, NULL, ?8, ?8)
             ON CONFLICT(project_id, rel_path) DO NOTHING",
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
    if inserted == 0 {
        return Err(CoreError::Conflict(format!(
            "このパスはすでに同期リンクとして管理されています: {rel_path}"
        )));
    }

    let id = conn.last_insert_rowid();
    Ok(AdoptWrite::Written(Box::new(SyncLink {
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
        created_at: now,
        updated_at: now,
    })))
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
    let root_path = Path::new(&project.root);
    let (expected_dest_hash, target_dev_ino, target_size) =
        hash_adopted_target(root_path, rel_path)?;

    let watermark = load_items_watermark(conn)?;
    let path_idx = ImportSourcePathIndex::load_for_root(conn, root_path)?;
    if path_idx.matches_rel(rel_path) {
        return Err(CoreError::Conflict(format!(
            "取り込み元ファイルは同期対象に採用できません（元ファイル保護）: {rel_path}"
        )));
    }
    let candidates = load_alias_candidates(conn, &[target_size], &[item_id])?;
    let mut stat_cache = HashMap::with_capacity(candidates.len());
    if candidates_match_target(
        &candidates,
        root_path,
        rel_path,
        Some(target_dev_ino),
        &mut stat_cache,
        &|| false,
    )? {
        return Err(CoreError::Conflict(format!(
            "取り込み元ファイルは同期対象に採用できません（元ファイル保護）: {rel_path}"
        )));
    }
    let checked_set: HashSet<String> = candidates.into_iter().collect();
    match write_adopted_link(
        conn,
        project_id,
        &project.root,
        project.created_at,
        rel_path,
        item_id,
        expected_dest_hash,
        target_size,
        watermark,
        &checked_set,
        now,
    )? {
        AdoptWrite::Written(link) => Ok(*link),
        AdoptWrite::NeedsRecheck => Err(CoreError::Conflict(
            "取り込み元の確認中にライブラリが更新されました。もう一度お試しください".into(),
        )),
    }
}

/// `Db` プール経由での採用処理（ファイルハッシュ計算・別名 `stat` 中に DB 書込ロックを持たない）。
pub fn adopt_sync_link_db(
    db: &Db,
    project_id: i64,
    rel_path: &str,
    item_id: i64,
) -> Result<SyncLink> {
    validate_rel_path(rel_path)?;
    let project = db.read(move |conn| get_project(conn, project_id))?;
    let (expected_dest_hash, target_dev_ino, target_size) =
        hash_adopted_target(Path::new(&project.root), rel_path)?;

    const MAX_ATTEMPTS: usize = 3;
    let mut stat_cache = HashMap::new();
    for _ in 0..MAX_ATTEMPTS {
        let root_for_read = project.root.clone();
        let (watermark, path_idx, candidates) = db.read(move |conn| {
            let wm = load_items_watermark(conn)?;
            let idx = ImportSourcePathIndex::load_for_root(conn, Path::new(&root_for_read))?;
            let cands = load_alias_candidates(conn, &[target_size], &[item_id])?;
            Ok((wm, idx, cands))
        })?;
        if path_idx.matches_rel(rel_path) {
            return Err(CoreError::Conflict(format!(
                "取り込み元ファイルは同期対象に採用できません（元ファイル保護）: {rel_path}"
            )));
        }
        if candidates_match_target(
            &candidates,
            Path::new(&project.root),
            rel_path,
            Some(target_dev_ino),
            &mut stat_cache,
            &|| false,
        )? {
            return Err(CoreError::Conflict(format!(
                "取り込み元ファイルは同期対象に採用できません（元ファイル保護）: {rel_path}"
            )));
        }
        let checked_set: HashSet<String> = candidates.into_iter().collect();
        let rel_owned = rel_path.to_string();
        let expected_root = project.root.clone();
        let expected_created_at = project.created_at;
        let now = now_ms();
        match db.write(move |tx| {
            write_adopted_link(
                tx,
                project_id,
                &expected_root,
                expected_created_at,
                &rel_owned,
                item_id,
                expected_dest_hash,
                target_size,
                watermark,
                &checked_set,
                now,
            )
        })? {
            AdoptWrite::Written(link) => return Ok(*link),
            AdoptWrite::NeedsRecheck => continue,
        }
    }
    Err(CoreError::Conflict(
        "取り込み元の確認中にライブラリが更新されました。もう一度お試しください".into(),
    ))
}

/// 同期リンクを DB から解除する（プロジェクト内のファイルには一切触れない）。削除できたら `true`。
/// 進行中または未復旧の再同期インテント（`project_sync_intents`）が存在するパスは `Conflict` で拒否する。
pub fn unlink_sync_link(conn: &Connection, project_id: i64, rel_path: &str) -> Result<bool> {
    validate_rel_path(rel_path)?;
    get_project(conn, project_id)?;
    let has_intent: bool = conn
        .prepare_cached(
            "SELECT 1 FROM project_sync_intents WHERE project_id = ?1 AND rel_path = ?2 LIMIT 1",
        )?
        .query_row(params![project_id, rel_path], |_| Ok(()))
        .optional()?
        .is_some();
    if has_intent {
        return Err(CoreError::Conflict(format!(
            "このパスの再同期が進行中または復旧待ちのためリンクを解除できません: {rel_path}"
        )));
    }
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
    use crate::project::{Engine, add as add_project, relocate as relocate_project};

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
        let root_str = root_c.to_str().unwrap().to_string();
        let conn = test_conn();
        let project_id = add_project(&conn, &root_str, Engine::Godot, None, 10).unwrap();

        let (item_ok, h_ok) = insert_item(&conn, b"ok-v1", "png", "Hero");
        let (item_copy, h_copy) = insert_item(&conn, b"copy-v1", "png", "Enemy");
        let (item_conv, h_conv) = insert_item(&conn, b"conv-v1-psd", "psd", "Boss");
        let (item_conf_disk, h_conf_disk) = insert_item(&conn, b"disk-v1", "png", "Tile");
        let (item_conf_both, h_conf_both) = insert_item(&conn, b"both-v1", "png", "Icon");
        let (item_miss, h_miss) = insert_item(&conn, b"miss-v1", "png", "Prop");
        let (item_trashed, h_trashed) = insert_item(&conn, b"trash-v1", "png", "OldProp");
        let (item_unowned, h_unowned) = insert_item(&conn, b"unowned-v1", "png", "Imported");

        write_file(&root_c, "sprites/hero.png", b"ok-v1");
        write_file(&root_c, "sprites/enemy.png", b"copy-v1");
        let conv_out_hash = *blake3::hash(b"conv-out-png").as_bytes();
        write_file(&root_c, "sprites/boss.png", b"conv-out-png");
        write_file(&root_c, "sprites/tile.png", b"edited-externally");
        write_file(&root_c, "sprites/icon.png", b"edited-externally-2");
        write_file(&root_c, "sprites/old.png", b"trash-v1");
        write_file(&root_c, "sprites/imported.png", b"unowned-v1");

        let mk = |rel: &str, item_id, expected_dest_hash, conv: Option<&str>, src_hash| {
            ExportLinkInput {
                project_id,
                expected_root: root_str.clone(),
                expected_created_at: 10,
                rel_path: rel.into(),
                old_rel_path: None,
                item_id,
                expected_dest_hash,
                dest_ext: "png".into(),
                convert_settings_json: conv.map(str::to_string),
                source_hash_at_sync: src_hash,
                preserve_adopted: false,
            }
        };

        for input in [
            mk("sprites/hero.png", item_ok, h_ok, None, h_ok),
            mk("sprites/enemy.png", item_copy, h_copy, None, h_copy),
            mk(
                "sprites/boss.png",
                item_conv,
                conv_out_hash,
                Some(r#"{"format":"png","options":{}}"#),
                h_conv,
            ),
            mk(
                "sprites/tile.png",
                item_conf_disk,
                h_conf_disk,
                None,
                h_conf_disk,
            ),
            mk(
                "sprites/icon.png",
                item_conf_both,
                h_conf_both,
                None,
                h_conf_both,
            ),
            mk("sprites/prop.png", item_miss, h_miss, None, h_miss),
            mk("sprites/old.png", item_trashed, h_trashed, None, h_trashed),
        ] {
            assert!(upsert_export_sync_link(&conn, &input, 100).unwrap());
        }

        conn.execute(
            "INSERT INTO project_files (project_id, path, size_bytes, mtime_ns, hash, item_id, matched, seen_at)
             VALUES (?1, 'sprites/hero.png', 5, 1, ?2, ?3, 'current', 100),
                    (?1, 'sprites/imported.png', 10, 1, ?4, ?5, 'current', 100)",
            params![project_id, &h_ok[..], item_ok, &h_unowned[..], item_unowned],
        )
        .unwrap();

        update_item_hash(&conn, item_copy, b"copy-v2");
        update_item_hash(&conn, item_conv, b"conv-v2-psd");
        update_item_hash(&conn, item_conf_both, b"both-v2");
        conn.execute(
            "UPDATE items SET trashed_at = 500 WHERE id = ?1",
            [item_trashed],
        )
        .unwrap();

        let s1 = project_sync_status_at(&conn, project_id, 1000).unwrap();
        assert!(!s1.root_missing);
        assert_eq!(s1.summary.up_to_date, 2);
        assert_eq!(s1.summary.outdated_copy, 1);
        assert_eq!(s1.summary.outdated_convert, 1);
        assert_eq!(s1.summary.external_conflict, 2);
        assert_eq!(s1.summary.missing_on_disk, 1);
        assert_eq!(s1.summary.unreadable, 0);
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

        // 2 回目スキャン（時刻 2000）：missing_since は初回 1000 のまま保持
        let s2 = project_sync_status_at(&conn, project_id, 2000).unwrap();
        assert_eq!(by_path(&s2, "sprites/prop.png").missing_since, Some(1000));

        // 消失ファイルをシンボリックリンクにすり替えても MissingOnDisk のまま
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
    fn adopt_verifies_provenance_source_hash_insert_only_and_relocate_conflict() {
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

        let (item_1, h1_v1) = insert_item(&conn, b"asset-1-v1", "png", "Hero");
        let (item_2, _) = insert_item(&conn, b"asset-2", "png", "Unused");
        let (item_trashed, _) = insert_item(&conn, b"asset-3", "png", "Trashed");
        conn.execute(
            "UPDATE items SET trashed_at = 50 WHERE id = ?1",
            [item_trashed],
        )
        .unwrap();

        // item_1 に過去版 v0 (original = h1_v1) と変換出力 (webp) を作り、現在を v2 へ進める
        let h1_webp = *blake3::hash(b"asset-1-v1-webp").as_bytes();
        let v0_blob = crate::library::ledger::register(&conn, &h1_v1, "png", 10, 1).unwrap();
        conn.execute(
            "INSERT INTO item_versions (item_id, version, kind, output_hash, ext, size_bytes, record, file_blob_id, file_state, replaced_at, created_at)
             VALUES (?1, 0, 'original', ?2, 'png', 10, '{}', ?3, 'waiting', 5, 1)",
            params![item_1, &h1_v1[..], v0_blob],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO item_outputs (hash, item_id, source_hash, ext, size_bytes, created_at)
             VALUES (?1, ?2, ?3, 'webp', 15, 2)",
            params![&h1_webp[..], item_1, &h1_v1[..]],
        )
        .unwrap();
        let h1_v2 = update_item_hash(&conn, item_1, b"asset-1-v2");

        write_file(&root_a, "sprites/current.png", b"asset-1-v2");
        write_file(&root_a, "sprites/from_v0.png", b"asset-1-v1");
        write_file(&root_a, "sprites/from_output.webp", b"asset-1-v1-webp");
        write_file(
            &root_a,
            "sprites/unrelated.png",
            b"completely-different-bytes",
        );
        write_file(&root_b, "Assets/Hero.png", b"asset-1-v2");
        let outside = dir.path().join("outside.png");
        std::fs::write(&outside, b"asset-1-v2").unwrap();
        std::os::unix::fs::symlink(&outside, root_a.join("sprites/link.png")).unwrap();

        // パストラバーサル・シンボリックリンク・ゴミ箱・無関係ハッシュはすべて拒否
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
            adopt_sync_link_at(&conn, proj_a, "sprites/current.png", item_trashed, 10),
            Err(CoreError::Invalid(_))
        ));
        assert!(matches!(
            adopt_sync_link_at(&conn, proj_a, "sprites/unrelated.png", item_1, 10),
            Err(CoreError::Conflict(_))
        ));

        // 1. current 採用 → source_hash_at_sync == h1_v2 → UpToDate
        let adopted_cur =
            adopt_sync_link_at(&conn, proj_a, "sprites/current.png", item_1, 100).unwrap();
        assert_eq!(adopted_cur.ownership, SyncOwnership::Adopted);
        assert_eq!(adopted_cur.source_hash_at_sync, h1_v2);
        assert_eq!(adopted_cur.convert_settings_json, None);

        // 既存所有行への再採用は Insert-only のため Conflict で拒否（上書き禁止）
        assert!(matches!(
            adopt_sync_link_at(&conn, proj_a, "sprites/current.png", item_1, 101),
            Err(CoreError::Conflict(_))
        ));

        // 2. 過去版 (original/version) 採用 → source_hash_at_sync == h1_v1 → OutdatedCopy
        let adopted_v0 =
            adopt_sync_link_at(&conn, proj_a, "sprites/from_v0.png", item_1, 102).unwrap();
        assert_eq!(adopted_v0.source_hash_at_sync, h1_v1);
        assert_eq!(adopted_v0.convert_settings_json, None);

        // 3. 古い変換出力 (output) 採用 → source_hash_at_sync == h1_v1 + convert JSON → OutdatedConvert
        let adopted_out =
            adopt_sync_link_at(&conn, proj_a, "sprites/from_output.webp", item_1, 103).unwrap();
        assert_eq!(adopted_out.source_hash_at_sync, h1_v1);
        assert!(
            adopted_out
                .convert_settings_json
                .as_deref()
                .is_some_and(|j| j.contains("\"webp\""))
        );

        let st = project_sync_status_at(&conn, proj_a, 200).unwrap();
        let state_of = |p: &str| st.links.iter().find(|l| l.rel_path == p).unwrap().state;
        assert_eq!(state_of("sprites/current.png"), SyncDriftState::UpToDate);
        assert_eq!(
            state_of("sprites/from_v0.png"),
            SyncDriftState::OutdatedCopy
        );
        assert_eq!(
            state_of("sprites/from_output.webp"),
            SyncDriftState::OutdatedConvert
        );

        // linked_project_counts & unlink & CASCADE
        adopt_sync_link_at(&conn, proj_b, "Assets/Hero.png", item_1, 104).unwrap();
        let counts = linked_project_counts(&conn, &[item_1, item_2, item_1]).unwrap();
        assert_eq!(counts.get(&item_1), Some(&2));
        assert_eq!(counts.get(&item_2), None);
        assert!(unlink_sync_link(&conn, proj_b, "Assets/Hero.png").unwrap());
        assert!(!unlink_sync_link(&conn, proj_b, "Assets/Hero.png").unwrap());
        assert!(root_b.join("Assets/Hero.png").exists());

        // プロジェクト relocate 後の旧 root による write_adopted_link / upsert_export_sync_link は拒否／no-op
        let root_b2 = dir.path().join("proj-b-moved");
        std::fs::create_dir_all(&root_b2).unwrap();
        let root_b2 = std::fs::canonicalize(&root_b2).unwrap();
        relocate_project(&conn, proj_b, root_b2.to_str().unwrap(), Engine::Unity, 300).unwrap();
        let wm = load_items_watermark(&conn).unwrap();
        let empty_checked = HashSet::new();
        assert!(matches!(
            write_adopted_link(
                &conn,
                proj_b,
                root_b.to_str().unwrap(),
                2,
                "Assets/Hero.png",
                item_1,
                h1_v2,
                0,
                wm,
                &empty_checked,
                301
            ),
            Err(CoreError::Conflict(_))
        ));
        let stale_export = upsert_export_sync_link(
            &conn,
            &ExportLinkInput {
                project_id: proj_b,
                expected_root: root_b.to_str().unwrap().to_string(),
                expected_created_at: 2,
                rel_path: "Assets/Hero.png".into(),
                old_rel_path: None,
                item_id: item_1,
                expected_dest_hash: h1_v2,
                dest_ext: "png".into(),
                convert_settings_json: None,
                source_hash_at_sync: h1_v2,
                preserve_adopted: false,
            },
            302,
        )
        .unwrap();
        assert!(!stale_export);

        conn.execute("DELETE FROM items WHERE id = ?1", [item_1])
            .unwrap();
        let remaining: i64 = conn
            .query_row("SELECT count(*) FROM project_sync_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn tombstone_cas_prevents_stale_overwrite_and_separates_unreadable_from_conflict_and_eacces() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        std::fs::create_dir_all(&root).unwrap();
        let root_c = std::fs::canonicalize(&root).unwrap();
        let root_str = root_c.to_str().unwrap().to_string();

        let conn = test_conn();
        let project_id = add_project(&conn, &root_str, Engine::Godot, None, 10).unwrap();
        let (item_1, h1) = insert_item(&conn, b"hero-v1", "png", "Hero");
        let (item_2, h2) = insert_item(&conn, b"locked-v1", "png", "Locked");
        write_file(&root_c, "sprites/locked.png", b"locked-v1");
        // sprites/hero.png は不在にして墓石候補にする

        for (rel, iid, h) in [
            ("sprites/hero.png", item_1, h1),
            ("sprites/locked.png", item_2, h2),
        ] {
            upsert_export_sync_link(
                &conn,
                &ExportLinkInput {
                    project_id,
                    expected_root: root_str.clone(),
                    expected_created_at: 10,
                    rel_path: rel.into(),
                    old_rel_path: None,
                    item_id: iid,
                    expected_dest_hash: h,
                    dest_ext: "png".into(),
                    convert_settings_json: None,
                    source_hash_at_sync: h,
                    preserve_adopted: false,
                },
                100,
            )
            .unwrap();
        }

        // 1. 並行更新（export で updated_at 変更）後の古い墓石 CAS は上書きしない
        let snap = load_sync_snapshot(&conn, project_id).unwrap();
        let (_, tombstones, created_at, _) = evaluate_snapshot(snap, 500, &|| false).unwrap();
        assert_eq!(tombstones.len(), 1);
        // 並行 export が updated_at を 600 に進めて再配置した想定
        upsert_export_sync_link(
            &conn,
            &ExportLinkInput {
                project_id,
                expected_root: root_str.clone(),
                expected_created_at: 10,
                rel_path: "sprites/hero.png".into(),
                old_rel_path: None,
                item_id: item_1,
                expected_dest_hash: h1,
                dest_ext: "png".into(),
                convert_settings_json: None,
                source_hash_at_sync: h1,
                preserve_adopted: false,
            },
            600,
        )
        .unwrap();
        apply_tombstones(&conn, project_id, &root_str, created_at, &tombstones, 500).unwrap();
        let (ms, upd): (Option<i64>, i64) = conn
            .query_row(
                "SELECT missing_since, updated_at FROM project_sync_links WHERE rel_path = 'sprites/hero.png'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            ms, None,
            "並行更新済みの行を古い墓石 CAS が上書きしてはいけない"
        );
        assert_eq!(upd, 600);

        // 2. 個別ファイルの権限不足は ExternalConflict でなく Unreadable
        let locked_path = root_c.join("sprites/locked.png");
        std::fs::set_permissions(&locked_path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let st_unreadable = project_sync_status_at(&conn, project_id, 700).unwrap();
        std::fs::set_permissions(&locked_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let locked_link = st_unreadable
            .links
            .iter()
            .find(|l| l.rel_path == "sprites/locked.png")
            .unwrap();
        assert_eq!(locked_link.state, SyncDriftState::Unreadable);
        assert_eq!(st_unreadable.summary.unreadable, 1);
        assert_eq!(st_unreadable.summary.external_conflict, 0);

        // 3. ルート自体の EACCES は MissingOnDisk に誤分類せず Io エラーとして返す
        std::fs::set_permissions(&root_c, std::fs::Permissions::from_mode(0o000)).unwrap();
        let err = project_sync_status_at(&conn, project_id, 800).unwrap_err();
        std::fs::set_permissions(&root_c, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(err, CoreError::Io(_)),
            "ルート EACCES は Io エラー: {err}"
        );

        // 4. プロジェクトルート削除（実際の NotFound）は root_missing = true で墓石を汚さない
        let (ms_before,): (Option<i64>,) = conn
            .query_row(
                "SELECT missing_since FROM project_sync_links WHERE rel_path = 'sprites/locked.png'",
                [],
                |r| Ok((r.get(0)?,)),
            )
            .unwrap();
        assert_eq!(ms_before, None);
        std::fs::remove_dir_all(&root_c).unwrap();
        let st_missing_root = project_sync_status_at(&conn, project_id, 900).unwrap();
        assert!(st_missing_root.root_missing);
        let (ms_after,): (Option<i64>,) = conn
            .query_row(
                "SELECT missing_since FROM project_sync_links WHERE rel_path = 'sprites/locked.png'",
                [],
                |r| Ok((r.get(0)?,)),
            )
            .unwrap();
        assert_eq!(ms_after, None, "ルート欠落時に既存墓石を書き換えない");
    }
}
