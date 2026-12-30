//! 所有済みプロジェクト同期リンクの原子的再同期（`JobKind::Project` の `SyncApply`）と
//! 起動時クラッシュ復旧（`reconcile_sync_intents`）（M31b。docs/data-model.md §4、ADR-286）。
//!
//! ## 安全不変条件（`CLAUDE.md`・ADR-286）
//! - 書き込み対象は `project_sync_links` に存在する `ownership IN ('export', 'adopted')` のみ。
//!   未管理一致（`UnownedMatch`）や取り込み元ファイルは絶対に上書きしない。
//! - 既定（`allow_conflict_overwrite == false`）ではディスク上の実ファイルが `expected_dest_hash`
//!   と一致する `OutdatedCopy` / `OutdatedConvert` のみ更新し、`ExternalConflict` / `MissingOnDisk` は
//!   安全にスキップする。明示的な `allow_conflict_overwrite == true` 指定時のみ上書き・再作成する。
//! - 出力拡張子は常に `dest_ext` と一致させ、拡張子の変更や `.meta` / `.import` / `.uid` サイドカーへの
//!   接触・改名・削除を一切行わない。
//! - プロジェクトルートを `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` ＋ `(dev, ino)` で固定し、
//!   各親ディレクトリを `openat(O_DIRECTORY | O_NOFOLLOW)` で 1 セグメントずつ走査したうえで、
//!   同一ディレクトリ内に `.kura-sync-*.part` を `O_CREAT | O_EXCL | O_NOFOLLOW` で作成 → `sync_all` →
//!   SQLite 事前インテント（`project_sync_intents`）永続化 → `renameat` 原子置換 → `fsync(parent_fd)` →
//!   単一トランザクションで `project_sync_links` / `project_files` 更新＋インテント削除を行う。

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::get as get_project;
use super::sync_status::{
    SyncConvertSettings, SyncOwnership, ext_of_rel_path, parse_hash32, project_alive,
    validate_rel_path,
};
use crate::db::Db;
use crate::edit::save::{Flow, UnitCx};
use crate::edit::services::EngineServices;
use crate::error::{CoreError, Result};
use crate::import::format_id;
use crate::jobs::{Control, JobContext, JobEnd, JobId, JobKind, JobManager, save_partial};
use crate::library::Library;
use crate::time::now_ms;

/// 1 回の再同期要求で受け付ける最大ターゲット数。
pub const MAX_SYNC_APPLY_TARGETS: usize = 4_096;

/// 再同期用一時ファイルの接頭辞・接尾辞（ドット始まりのため `walk.rs`・Godot・Unity が無視する）。
pub const SYNC_TEMP_PREFIX: &str = ".kura-sync-";
pub const SYNC_TEMP_SUFFIX: &str = ".part";
const MAX_TEMP_NAME_LEN: usize = 128;

/// ストリーミングコピー・ハッシュ計算の塊サイズ（64 KiB）と中断確認間隔（4 MiB）。
const IO_CHUNK_BYTES: usize = 64 * 1024;
const CANCEL_CHECK_INTERVAL: usize = 4 * 1024 * 1024;

static SYNC_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 再同期対象 1 件の指定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncApplyTarget {
    pub rel_path: String,
    /// `ExternalConflict` / `MissingOnDisk` に対して利用者が明示確認のうえ上書き・再作成する場合のみ `true`。
    #[serde(default)]
    pub allow_conflict_overwrite: bool,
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
    pub failed: u32,
    /// 一時停止・終了からの再開位置。
    #[serde(default)]
    pub cursor: u32,
    #[serde(default)]
    pub details: Vec<SyncTargetDetail>,
}

/// 起動時クラッシュ復旧（`reconcile_sync_intents`）の集計結果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    /// `renameat` 完了後・DB 更新前クラッシュを検出し `project_sync_links` を前進確定した件数。
    pub committed: u64,
    /// `renameat` 前クラッシュを検出しロールバック（インテント削除のみ）した件数。
    pub rolled_back: u64,
    /// 外部変更や消失のため `project_sync_links` を触らずインテントのみ削除した件数。
    pub cleared_other: u64,
    /// プロジェクトルート不在／外付けボリューム未接続等のため保留した件数。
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

fn next_sync_temp_name() -> String {
    let seq = SYNC_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "{SYNC_TEMP_PREFIX}{}-{}-{seq}{SYNC_TEMP_SUFFIX}",
        std::process::id(),
        now_ms().max(0)
    )
}

fn split_rel_path(rel_path: &str) -> Result<(Vec<&str>, &str)> {
    validate_rel_path(rel_path)?;
    let mut parts: Vec<&str> = rel_path.split('/').collect();
    let file_name = parts.pop().ok_or_else(|| {
        CoreError::Invalid(format!("プロジェクト内の相対パスが不正です: {rel_path}"))
    })?;
    Ok((parts, file_name))
}

fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

/// 出力拡張子（`produced_ext`）がリンクの `dest_ext` と互換（完全一致または同コンテナ形式の別名拡張子）か検査する。
fn ext_matches_dest(produced_ext: &str, dest_ext: &str) -> bool {
    if dest_ext.is_empty() || produced_ext.is_empty() {
        return false;
    }
    if produced_ext.eq_ignore_ascii_case(dest_ext) {
        return true;
    }
    matches!(
        (format_id(produced_ext), format_id(dest_ext)),
        (Some(a), Some(b)) if a == b
    )
}

/// Unix `openat` / `renameat` / `unlinkat` / `mkdirat` / `fsync` による段階的 TOCTOU 防御レイヤ。
/// 追加クレート依存ゼロで macOS (arm64/x86_64) と Linux (x86_64/aarch64) の両方で安全に動作する。
mod dirfd {
    use std::ffi::{CString, OsStr, c_char, c_int, c_uint};
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "ios"
    ))]
    mod consts {
        use std::ffi::c_int;

        pub const O_RDONLY: c_int = 0x0000;
        pub const O_WRONLY: c_int = 0x0001;
        pub const O_CREAT: c_int = 0x0200;
        pub const O_EXCL: c_int = 0x0800;
        pub const O_DIRECTORY: c_int = 0x0010_0000;
        pub const O_NOFOLLOW: c_int = 0x0100;
        pub const O_NONBLOCK: c_int = 0x0004;
        pub const O_CLOEXEC: c_int = 0x0100_0000;
        pub const ELOOP_RAW: i32 = 62;
        pub const ENOTDIR_RAW: i32 = 20;
        pub const EISDIR_RAW: i32 = 21;
        pub type ModeT = u16;
    }

    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
    mod consts {
        use std::ffi::c_int;

        pub const O_RDONLY: c_int = 0o0;
        pub const O_WRONLY: c_int = 0o1;
        pub const O_CREAT: c_int = 0o100;
        pub const O_EXCL: c_int = 0o200;
        pub const O_DIRECTORY: c_int = 0o40_000;
        pub const O_NOFOLLOW: c_int = 0o100_000;
        pub const O_NONBLOCK: c_int = 0o4_000;
        pub const O_CLOEXEC: c_int = 0o2_000_000;
        pub const ELOOP_RAW: i32 = 40;
        pub const ENOTDIR_RAW: i32 = 20;
        pub const EISDIR_RAW: i32 = 21;
        pub type ModeT = u32;
    }

    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "aarch64", target_arch = "arm"))
    ))]
    mod consts {
        use std::ffi::c_int;

        pub const O_RDONLY: c_int = 0o0;
        pub const O_WRONLY: c_int = 0o1;
        pub const O_CREAT: c_int = 0o100;
        pub const O_EXCL: c_int = 0o200;
        pub const O_DIRECTORY: c_int = 0o200_000;
        pub const O_NOFOLLOW: c_int = 0o400_000;
        pub const O_NONBLOCK: c_int = 0o4_000;
        pub const O_CLOEXEC: c_int = 0o2_000_000;
        pub const ELOOP_RAW: i32 = 40;
        pub const ENOTDIR_RAW: i32 = 20;
        pub const EISDIR_RAW: i32 = 21;
        pub type ModeT = u32;
    }

    unsafe extern "C" {
        fn open(path: *const c_char, oflag: c_int, ...) -> c_int;
        fn openat(dirfd: c_int, path: *const c_char, oflag: c_int, ...) -> c_int;
        fn renameat(
            olddirfd: c_int,
            oldpath: *const c_char,
            newdirfd: c_int,
            newpath: *const c_char,
        ) -> c_int;
        fn unlinkat(dirfd: c_int, path: *const c_char, flag: c_int) -> c_int;
        fn mkdirat(dirfd: c_int, path: *const c_char, mode: consts::ModeT) -> c_int;
        fn fsync(fd: c_int) -> c_int;
    }

    fn retry_eintr(mut op: impl FnMut() -> c_int) -> io::Result<c_int> {
        loop {
            let rc = op();
            if rc >= 0 {
                return Ok(rc);
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
    }

    fn cstring_os(s: &OsStr) -> io::Result<CString> {
        CString::new(s.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "パスに NUL が含まれています"))
    }

    fn cstring_seg(seg: &str) -> io::Result<CString> {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('/') || seg.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("不正なパスセグメントです: {seg}"),
            ));
        }
        CString::new(seg.as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "セグメントに NUL が含まれています",
            )
        })
    }

    fn is_eloop(err: &io::Error) -> bool {
        err.raw_os_error() == Some(consts::ELOOP_RAW)
    }

    fn is_enotdir(err: &io::Error) -> bool {
        err.kind() == io::ErrorKind::NotADirectory
            || err.raw_os_error() == Some(consts::ENOTDIR_RAW)
    }

    fn is_eisdir(err: &io::Error) -> bool {
        err.kind() == io::ErrorKind::IsADirectory || err.raw_os_error() == Some(consts::EISDIR_RAW)
    }

    fn fd_metadata(fd: OwnedFd) -> io::Result<(OwnedFd, std::fs::Metadata)> {
        let file = File::from(fd);
        let meta = file.metadata()?;
        Ok((OwnedFd::from(file), meta))
    }

    /// プロジェクトルートのピン留め結果。
    pub enum PinnedRoot {
        Opened(OwnedFd, (u64, u64)),
        Missing,
        SymlinkRejected,
        NotDirectory,
        Io(io::Error),
    }

    /// プロジェクトルートを `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` で固定し、
    /// `fstat` による `(dev, ino)` 検証とディレクトリ確認を行う。
    pub fn open_pinned_root(root: &Path) -> PinnedRoot {
        if !root.is_absolute() {
            return PinnedRoot::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "プロジェクトルートが絶対パスではありません",
            ));
        }
        let c_root = match cstring_os(root.as_os_str()) {
            Ok(c) => c,
            Err(err) => return PinnedRoot::Io(err),
        };
        let flags = consts::O_RDONLY | consts::O_DIRECTORY | consts::O_NOFOLLOW | consts::O_CLOEXEC;
        let raw = match retry_eintr(|| unsafe { open(c_root.as_ptr(), flags) }) {
            Ok(fd) => fd,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return PinnedRoot::Missing,
            Err(err) if is_eloop(&err) => return PinnedRoot::SymlinkRejected,
            Err(err) if is_enotdir(&err) => {
                // Linux/macOS でシンボリックリンクが ENOTDIR となるケースを O_NOFOLLOW で確実に判別する
                let probe_flags =
                    consts::O_RDONLY | consts::O_NOFOLLOW | consts::O_NONBLOCK | consts::O_CLOEXEC;
                match retry_eintr(|| unsafe { open(c_root.as_ptr(), probe_flags) }) {
                    Ok(fd) => {
                        let _owned = unsafe { OwnedFd::from_raw_fd(fd) };
                        return PinnedRoot::NotDirectory;
                    }
                    Err(probe_err) if is_eloop(&probe_err) => return PinnedRoot::SymlinkRejected,
                    Err(_) => return PinnedRoot::NotDirectory,
                }
            }
            Err(err) => return PinnedRoot::Io(err),
        };
        let owned = unsafe { OwnedFd::from_raw_fd(raw) };
        let (owned, meta) = match fd_metadata(owned) {
            Ok(v) => v,
            Err(err) => return PinnedRoot::Io(err),
        };
        if !meta.is_dir() {
            return PinnedRoot::NotDirectory;
        }
        let id = (meta.dev(), meta.ino());
        // パス上のルート自体が別ディレクトリ・シンボリックリンクへ差し替わっていないことを (dev, ino) で照合する
        match std::fs::symlink_metadata(root) {
            Ok(smeta) => {
                if smeta.file_type().is_symlink() {
                    return PinnedRoot::SymlinkRejected;
                }
                if !smeta.is_dir() || (smeta.dev(), smeta.ino()) != id {
                    return PinnedRoot::Io(io::Error::other(
                        "プロジェクトルートの実体確認（dev/ino）が一致しませんでした",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return PinnedRoot::Missing,
            Err(err) => return PinnedRoot::Io(err),
        }
        PinnedRoot::Opened(owned, id)
    }

    /// プロジェクトルートが現在もピン留め時の `(dev, ino)` と同一ディレクトリを指しているか再検証する。
    pub fn verify_root_identity(root: &Path, expected_id: (u64, u64)) -> bool {
        match std::fs::symlink_metadata(root) {
            Ok(meta) => {
                !meta.file_type().is_symlink()
                    && meta.is_dir()
                    && (meta.dev(), meta.ino()) == expected_id
            }
            Err(_) => false,
        }
    }

    /// 走査済み親ディレクトリ記述子（ルート直下の場合は `root_fd` を借用）。
    pub enum ParentDir<'a> {
        Root(&'a OwnedFd),
        Sub(OwnedFd),
    }

    impl ParentDir<'_> {
        pub fn as_raw_fd(&self) -> RawFd {
            match self {
                Self::Root(fd) => fd.as_raw_fd(),
                Self::Sub(fd) => fd.as_raw_fd(),
            }
        }
    }

    /// 親ディレクトリ走査の結果。
    pub enum ParentOpen<'a> {
        Opened(ParentDir<'a>),
        Missing,
        SymlinkRejected,
        NotDirectory,
        Io(io::Error),
    }

    /// `root_fd` から `segments` を 1 セグメントずつ `openat(O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` で辿る。
    /// `create_missing == true` の場合のみ欠落セグメントを `mkdirat` + `openat(O_DIRECTORY | O_NOFOLLOW)` で安全に作成する。
    pub fn open_parent_dir_nofollow<'a>(
        root_fd: &'a OwnedFd,
        segments: &[&str],
        create_missing: bool,
    ) -> ParentOpen<'a> {
        if segments.is_empty() {
            return ParentOpen::Opened(ParentDir::Root(root_fd));
        }
        let dir_flags =
            consts::O_RDONLY | consts::O_DIRECTORY | consts::O_NOFOLLOW | consts::O_CLOEXEC;
        let mut current: Option<OwnedFd> = None;

        for &seg in segments {
            let c_seg = match cstring_seg(seg) {
                Ok(c) => c,
                Err(err) => return ParentOpen::Io(err),
            };
            let cur_fd = current
                .as_ref()
                .map_or(root_fd.as_raw_fd(), AsRawFd::as_raw_fd);
            let next_raw =
                match retry_eintr(|| unsafe { openat(cur_fd, c_seg.as_ptr(), dir_flags) }) {
                    Ok(fd) => fd,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        if !create_missing {
                            return ParentOpen::Missing;
                        }
                        match retry_eintr(|| unsafe { mkdirat(cur_fd, c_seg.as_ptr(), 0o755) }) {
                            Ok(_) => {}
                            Err(mk_err) if mk_err.kind() == io::ErrorKind::AlreadyExists => {}
                            Err(mk_err) => return ParentOpen::Io(mk_err),
                        }
                        match retry_eintr(|| unsafe { openat(cur_fd, c_seg.as_ptr(), dir_flags) }) {
                            Ok(fd) => fd,
                            Err(err2) if is_eloop(&err2) => return ParentOpen::SymlinkRejected,
                            Err(err2) if is_enotdir(&err2) => {
                                return classify_enotdir_at(cur_fd, &c_seg);
                            }
                            Err(err2) => return ParentOpen::Io(err2),
                        }
                    }
                    Err(err) if is_eloop(&err) => return ParentOpen::SymlinkRejected,
                    Err(err) if is_enotdir(&err) => return classify_enotdir_at(cur_fd, &c_seg),
                    Err(err) => return ParentOpen::Io(err),
                };
            let next_owned = unsafe { OwnedFd::from_raw_fd(next_raw) };
            let (next_owned, meta) = match fd_metadata(next_owned) {
                Ok(v) => v,
                Err(err) => return ParentOpen::Io(err),
            };
            if !meta.is_dir() {
                return ParentOpen::NotDirectory;
            }
            current = Some(next_owned);
        }

        match current {
            Some(fd) => ParentOpen::Opened(ParentDir::Sub(fd)),
            None => ParentOpen::Opened(ParentDir::Root(root_fd)),
        }
    }

    fn classify_enotdir_at<'a>(dir_fd: RawFd, c_seg: &CString) -> ParentOpen<'a> {
        let probe_flags =
            consts::O_RDONLY | consts::O_NOFOLLOW | consts::O_NONBLOCK | consts::O_CLOEXEC;
        match retry_eintr(|| unsafe { openat(dir_fd, c_seg.as_ptr(), probe_flags) }) {
            Ok(fd) => {
                let _owned = unsafe { OwnedFd::from_raw_fd(fd) };
                ParentOpen::NotDirectory
            }
            Err(err) if is_eloop(&err) => ParentOpen::SymlinkRejected,
            Err(_) => ParentOpen::NotDirectory,
        }
    }

    /// `parent_fd` 配下の対象ファイル検証・オープン結果。
    pub enum TargetOpen {
        Opened(File, std::fs::Metadata),
        Missing,
        SymlinkRejected,
        DirectoryRejected,
        NonRegularRejected,
        Unreadable(io::Error),
    }

    /// `parent_fd` 配下の `file_name` を `openat(O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)` ＋
    /// `fstat`（`File::metadata`）で安全に検証して開く。シンボリックリンク・ディレクトリ・非通常ファイルを即拒否する。
    pub fn open_target_nofollow(parent: &ParentDir<'_>, file_name: &str) -> TargetOpen {
        let c_name = match cstring_seg(file_name) {
            Ok(c) => c,
            Err(err) => return TargetOpen::Unreadable(err),
        };
        let flags = consts::O_RDONLY | consts::O_NOFOLLOW | consts::O_NONBLOCK | consts::O_CLOEXEC;
        let raw =
            match retry_eintr(|| unsafe { openat(parent.as_raw_fd(), c_name.as_ptr(), flags) }) {
                Ok(fd) => fd,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return TargetOpen::Missing,
                Err(err) if is_eloop(&err) => return TargetOpen::SymlinkRejected,
                Err(err) if is_eisdir(&err) => return TargetOpen::DirectoryRejected,
                Err(err) => return TargetOpen::Unreadable(err),
            };
        let file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
        let meta = match file.metadata() {
            Ok(m) => m,
            Err(err) => return TargetOpen::Unreadable(err),
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            return TargetOpen::SymlinkRejected;
        }
        if ft.is_dir() {
            return TargetOpen::DirectoryRejected;
        }
        if !ft.is_file() {
            return TargetOpen::NonRegularRejected;
        }
        TargetOpen::Opened(file, meta)
    }

    /// `parent_fd` 内に作成済みの一時ファイルを失敗・中断時に必ず `unlinkat` する RAII ガード。
    pub struct TempAtGuard<'a> {
        parent: &'a ParentDir<'a>,
        temp_name: CString,
        armed: bool,
    }

    impl<'a> TempAtGuard<'a> {
        pub fn disarm(&mut self) {
            self.armed = false;
        }
    }

    impl Drop for TempAtGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                let _ = retry_eintr(|| unsafe {
                    unlinkat(self.parent.as_raw_fd(), self.temp_name.as_ptr(), 0)
                });
            }
        }
    }

    /// `parent_fd` 内に一時ファイルを `openat(O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o644)` で排他作成する。
    pub fn create_temp_at<'a>(
        parent: &'a ParentDir<'a>,
        temp_name: &str,
    ) -> io::Result<(File, TempAtGuard<'a>)> {
        let c_temp = cstring_seg(temp_name)?;
        let flags = consts::O_WRONLY
            | consts::O_CREAT
            | consts::O_EXCL
            | consts::O_NOFOLLOW
            | consts::O_CLOEXEC;
        let raw = retry_eintr(|| unsafe {
            openat(parent.as_raw_fd(), c_temp.as_ptr(), flags, 0o644 as c_uint)
        })?;
        let file = File::from(unsafe { OwnedFd::from_raw_fd(raw) });
        let guard = TempAtGuard {
            parent,
            temp_name: c_temp,
            armed: true,
        };
        Ok((file, guard))
    }

    /// `parent_fd` 内で `temp_name` → `file_name` を原子置換（`renameat`）する。
    pub fn rename_at(parent: &ParentDir<'_>, temp_name: &str, file_name: &str) -> io::Result<()> {
        let c_temp = cstring_seg(temp_name)?;
        let c_dst = cstring_seg(file_name)?;
        retry_eintr(|| unsafe {
            renameat(
                parent.as_raw_fd(),
                c_temp.as_ptr(),
                parent.as_raw_fd(),
                c_dst.as_ptr(),
            )
        })?;
        Ok(())
    }

    /// `parent_fd` 内の `name` を削除（`unlinkat`）する。存在しなければ `Ok(false)`、削除できたら `Ok(true)`。
    pub fn unlink_at(parent: &ParentDir<'_>, name: &str) -> io::Result<bool> {
        let c_name = cstring_seg(name)?;
        match retry_eintr(|| unsafe { unlinkat(parent.as_raw_fd(), c_name.as_ptr(), 0) }) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// 親ディレクトリの変更を可能な範囲で永続化（ベストエフォート `fsync(parent_fd)`）。
    pub fn fsync_dir_best_effort(parent: &ParentDir<'_>) {
        let _ = retry_eintr(|| unsafe { fsync(parent.as_raw_fd()) });
    }
}

use dirfd::{
    ParentDir, ParentOpen, PinnedRoot, TargetOpen, create_temp_at, fsync_dir_best_effort,
    open_parent_dir_nofollow, open_pinned_root, open_target_nofollow, rename_at, unlink_at,
    verify_root_identity,
};

fn hash_file_cancellable(
    file: &mut File,
    is_canceled: &dyn Fn() -> bool,
) -> std::io::Result<Option<[u8; 32]>> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; IO_CHUNK_BYTES];
    let mut since = 0usize;
    loop {
        if since >= CANCEL_CHECK_INTERVAL {
            since = 0;
            if is_canceled() {
                return Ok(None);
            }
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        since += n;
    }
    Ok(Some(*hasher.finalize().as_bytes()))
}

fn stream_copy_and_hash(
    src_path: &Path,
    dst: &mut File,
    is_canceled: &dyn Fn() -> bool,
) -> Result<Option<([u8; 32], u64)>> {
    let mut src = File::open(src_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CoreError::NotFound(format!(
                "ライブラリのファイルが見つかりません: {}",
                src_path.display()
            ))
        } else {
            CoreError::Io(err)
        }
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; IO_CHUNK_BYTES];
    let mut total = 0u64;
    let mut since = 0usize;
    loop {
        if since >= CANCEL_CHECK_INTERVAL {
            since = 0;
            if is_canceled() {
                return Ok(None);
            }
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
        since += n;
    }
    dst.sync_all()?;
    Ok(Some((*hasher.finalize().as_bytes(), total)))
}

/// 所有済み同期リンクに対して原子的再同期ジョブ（`JobKind::Project`）を積む。
///
/// すべての対象がライブな `project_sync_links` 行（`ownership IN ('export', 'adopted')`）であることを
/// ジョブ挿入と同一の SQLite 書き込みトランザクションで検証し、1 件でも未管理が含まれれば即 `Conflict` で拒否する。
pub fn queue_sync_apply(
    db: &Db,
    jobs: &JobManager,
    project_id: i64,
    targets: Vec<SyncApplyTarget>,
) -> Result<SyncApplyQueued> {
    if targets.is_empty() {
        return Err(CoreError::Invalid(
            "再同期する対象を 1 件以上指定してください".into(),
        ));
    }
    if targets.len() > MAX_SYNC_APPLY_TARGETS {
        return Err(CoreError::Invalid(format!(
            "一度に再同期できる対象は {MAX_SYNC_APPLY_TARGETS} 件までです"
        )));
    }
    let mut seen = HashSet::with_capacity(targets.len());
    for target in &targets {
        validate_rel_path(&target.rel_path)?;
        if !seen.insert(target.rel_path.clone()) {
            return Err(CoreError::Invalid(format!(
                "再同期対象に重複したパスが含まれています: {}",
                target.rel_path
            )));
        }
    }

    let project = db.read(move |conn| get_project(conn, project_id))?;
    let expected_root = project.root.clone();
    let expected_created_at = project.created_at;
    let target_count = u32::try_from(targets.len()).unwrap_or(u32::MAX);
    let check_paths: Vec<String> = targets.iter().map(|t| t.rel_path.clone()).collect();
    let input = ProjectJobInput::SyncApply(SyncApplyInput {
        project_id: project.id,
        expected_root: expected_root.clone(),
        expected_created_at,
        targets,
    });
    let input_json = serde_json::to_string(&input)?;

    let job_id = jobs.enqueue_with(JobKind::Project, input_json, move |tx| {
        if !project_alive(tx, project_id, &expected_root, expected_created_at)? {
            return Err(CoreError::Conflict(
                "プロジェクトの場所が変更されたか削除されたため再同期を中止しました".into(),
            ));
        }
        let mut stmt = tx.prepare_cached(
            "SELECT ownership
               FROM project_sync_links
              WHERE project_id = ?1 AND rel_path = ?2",
        )?;
        for rel_path in &check_paths {
            let ownership: Option<String> = stmt
                .query_row(params![project_id, rel_path], |r| r.get(0))
                .optional()?;
            match ownership.as_deref().map(SyncOwnership::parse) {
                Some(Ok(SyncOwnership::Export | SyncOwnership::Adopted)) => {}
                _ => {
                    return Err(CoreError::Conflict(format!(
                        "未管理のファイルは再同期できません（先に同期対象へ採用してください）: {rel_path}"
                    )));
                }
            }
        }
        Ok(())
    })?;

    Ok(SyncApplyQueued {
        job_id,
        target_count,
    })
}

struct PendingIntent {
    id: i64,
    project_id: i64,
    project_root: String,
    project_created_at: i64,
    link_id: i64,
    rel_path: String,
    item_id: i64,
    dest_ext: Option<String>,
    prev_expected_dest_hash: [u8; 32],
    new_expected_dest_hash: [u8; 32],
    new_source_hash: [u8; 32],
    temp_name: String,
}

fn load_pending_intents(
    conn: &Connection,
    only_project: Option<i64>,
) -> Result<Vec<PendingIntent>> {
    let sql = if only_project.is_some() {
        "SELECT i.id, i.project_id, p.root, p.created_at, i.link_id, i.rel_path, i.item_id,
                l.dest_ext, i.prev_expected_dest_hash, i.new_expected_dest_hash,
                i.new_source_hash, i.temp_name
           FROM project_sync_intents i
           JOIN projects p ON p.id = i.project_id
           LEFT JOIN project_sync_links l ON l.id = i.link_id
          WHERE i.project_id = ?1
          ORDER BY i.id"
    } else {
        "SELECT i.id, i.project_id, p.root, p.created_at, i.link_id, i.rel_path, i.item_id,
                l.dest_ext, i.prev_expected_dest_hash, i.new_expected_dest_hash,
                i.new_source_hash, i.temp_name
           FROM project_sync_intents i
           JOIN projects p ON p.id = i.project_id
           LEFT JOIN project_sync_links l ON l.id = i.link_id
          ORDER BY i.id"
    };
    type RawRow = (
        i64,
        i64,
        String,
        i64,
        i64,
        String,
        i64,
        Option<String>,
        Vec<u8>,
        Vec<u8>,
        Vec<u8>,
        String,
    );
    let mut stmt = conn.prepare_cached(sql)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<RawRow> {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
            r.get(9)?,
            r.get(10)?,
            r.get(11)?,
        ))
    };
    let raw_rows: Vec<RawRow> = match only_project {
        Some(pid) => stmt
            .query_map([pid], map_row)?
            .collect::<rusqlite::Result<_>>()?,
        None => stmt
            .query_map([], map_row)?
            .collect::<rusqlite::Result<_>>()?,
    };

    let mut out = Vec::with_capacity(raw_rows.len());
    for (
        id,
        project_id,
        project_root,
        project_created_at,
        link_id,
        rel_path,
        item_id,
        dest_ext,
        prev_h,
        new_h,
        src_h,
        temp_name,
    ) in raw_rows
    {
        let Ok(prev_expected_dest_hash) = parse_hash32(prev_h, "prev_expected_dest_hash") else {
            continue;
        };
        let Ok(new_expected_dest_hash) = parse_hash32(new_h, "new_expected_dest_hash") else {
            continue;
        };
        let Ok(new_source_hash) = parse_hash32(src_h, "new_source_hash") else {
            continue;
        };
        out.push(PendingIntent {
            id,
            project_id,
            project_root,
            project_created_at,
            link_id,
            rel_path,
            item_id,
            dest_ext,
            prev_expected_dest_hash,
            new_expected_dest_hash,
            new_source_hash,
            temp_name,
        });
    }
    Ok(out)
}

fn delete_intent(conn: &Connection, intent_id: i64) -> Result<()> {
    conn.prepare_cached("DELETE FROM project_sync_intents WHERE id = ?1")?
        .execute([intent_id])?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn commit_synced_link_tx(
    tx: &Connection,
    project_id: i64,
    expected_root: &str,
    expected_created_at: i64,
    link_id: i64,
    rel_path: &str,
    item_id: i64,
    dest_ext: &str,
    prev_expected_dest_hash: &[u8; 32],
    new_expected_dest_hash: &[u8; 32],
    new_source_hash: &[u8; 32],
    disk_meta: Option<(i64, i64)>,
    intent_id: Option<i64>,
    now: i64,
) -> Result<bool> {
    if !project_alive(tx, project_id, expected_root, expected_created_at)? {
        if let Some(iid) = intent_id {
            delete_intent(tx, iid)?;
        }
        return Ok(false);
    }
    let updated = tx
        .prepare_cached(
            "UPDATE project_sync_links
                SET expected_dest_hash = ?2,
                    source_hash_at_sync = ?3,
                    missing_since = NULL,
                    updated_at = ?4
              WHERE id = ?1
                AND expected_dest_hash = ?5",
        )?
        .execute(params![
            link_id,
            &new_expected_dest_hash[..],
            &new_source_hash[..],
            now,
            &prev_expected_dest_hash[..],
        ])?;

    if updated > 0 {
        if let Some((size_bytes, mtime)) = disk_meta {
            let matched = if new_expected_dest_hash == new_source_hash {
                "current"
            } else {
                "output"
            };
            tx.prepare_cached(
                "UPDATE project_files
                    SET hash = ?3,
                        size_bytes = ?4,
                        mtime_ns = ?5,
                        item_id = ?6,
                        matched = ?7,
                        seen_at = ?8
                  WHERE project_id = ?1 AND path = ?2",
            )?
            .execute(params![
                project_id,
                rel_path,
                &new_expected_dest_hash[..],
                size_bytes,
                mtime,
                item_id,
                matched,
                now
            ])?;
        }
        if new_expected_dest_hash != new_source_hash && !dest_ext.is_empty() {
            let size_bytes = disk_meta.map_or(0, |(s, _)| s);
            tx.prepare_cached(
                "INSERT INTO item_outputs (hash, item_id, source_hash, ext, size_bytes, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(hash, item_id) DO NOTHING",
            )?
            .execute(params![
                &new_expected_dest_hash[..],
                item_id,
                &new_source_hash[..],
                dest_ext.to_ascii_lowercase(),
                size_bytes,
                now
            ])?;
        }
    }

    if let Some(iid) = intent_id {
        delete_intent(tx, iid)?;
    }
    Ok(updated > 0)
}

/// 起動時のクラッシュ復旧：未完了の `project_sync_intents` を安全に照合・掃除する。
///
/// - 外付けボリューム未接続等でプロジェクトルートが見つからない／読めない場合はインテントを残して非致命終了する。
/// - アクセス可能なルートは `O_DIRECTORY | O_NOFOLLOW` で段階走査し、検証済みの `.kura-sync-*.part` を `unlinkat` したうえで
///   `rel_path` の実ファイルハッシュと照合し、`new_expected_dest_hash` 一致なら前進確定、`prev_expected_dest_hash` 一致なら
///   ロールバック、それ以外は `project_sync_links` を変更せずインテントのみ削除する。
pub fn reconcile_sync_intents(db: &Db) -> Result<ReconcileReport> {
    reconcile_intents_inner(db, None)
}

/// 特定プロジェクトの未完了インテントのみを復旧する（再同期ジョブ開始時の遅延ボリューム復旧用）。
pub fn reconcile_project_sync_intents(db: &Db, project_id: i64) -> Result<ReconcileReport> {
    reconcile_intents_inner(db, Some(project_id))
}

fn reconcile_intents_inner(db: &Db, only_project: Option<i64>) -> Result<ReconcileReport> {
    let intents = db.read(move |conn| load_pending_intents(conn, only_project))?;
    if intents.is_empty() {
        return Ok(ReconcileReport::default());
    }

    let mut report = ReconcileReport::default();
    let now = now_ms();

    for intent in intents {
        let Ok((parent_segs, file_name)) = split_rel_path(&intent.rel_path) else {
            tracing::warn!(
                intent_id = intent.id,
                rel_path = %intent.rel_path,
                "不正な相対パスの再同期インテントを削除します"
            );
            let iid = intent.id;
            db.write(move |tx| delete_intent(tx, iid))?;
            report.cleared_other += 1;
            continue;
        };

        let root_path = Path::new(&intent.project_root);
        let root_fd = match open_pinned_root(root_path) {
            PinnedRoot::Opened(fd, _id) => fd,
            PinnedRoot::Missing | PinnedRoot::NotDirectory => {
                tracing::info!(
                    intent_id = intent.id,
                    project_id = intent.project_id,
                    root = %intent.project_root,
                    "プロジェクトルート不在のため再同期インテントの復旧を保留します"
                );
                report.deferred_offline += 1;
                continue;
            }
            PinnedRoot::Io(err) => {
                tracing::warn!(
                    intent_id = intent.id,
                    project_id = intent.project_id,
                    %err,
                    "プロジェクトルートへアクセスできないため再同期インテントの復旧を保留します"
                );
                report.deferred_offline += 1;
                continue;
            }
            PinnedRoot::SymlinkRejected => {
                tracing::warn!(
                    intent_id = intent.id,
                    project_id = intent.project_id,
                    "プロジェクトルートがシンボリックリンクのため再同期インテントを破棄します"
                );
                let iid = intent.id;
                db.write(move |tx| delete_intent(tx, iid))?;
                report.cleared_other += 1;
                continue;
            }
        };

        let parent = match open_parent_dir_nofollow(&root_fd, &parent_segs, false) {
            ParentOpen::Opened(dir) => dir,
            ParentOpen::Missing => {
                let iid = intent.id;
                db.write(move |tx| delete_intent(tx, iid))?;
                report.cleared_other += 1;
                continue;
            }
            ParentOpen::SymlinkRejected | ParentOpen::NotDirectory => {
                tracing::warn!(
                    intent_id = intent.id,
                    rel_path = %intent.rel_path,
                    "親ディレクトリにシンボリックリンク／非ディレクトリを検出したため再同期インテントを破棄します"
                );
                let iid = intent.id;
                db.write(move |tx| delete_intent(tx, iid))?;
                report.cleared_other += 1;
                continue;
            }
            ParentOpen::Io(err) => {
                tracing::warn!(
                    intent_id = intent.id,
                    rel_path = %intent.rel_path,
                    %err,
                    "親ディレクトリを開けないため再同期インテントの復旧を保留します"
                );
                report.deferred_offline += 1;
                continue;
            }
        };

        // 1. 検証済みの一時ファイル名のみ unlinkat で安全に削除する
        if is_valid_sync_temp_name(&intent.temp_name) {
            match unlink_at(&parent, &intent.temp_name) {
                Ok(true) => report.temp_removed += 1,
                Ok(false) => {}
                Err(err) => {
                    tracing::warn!(
                        intent_id = intent.id,
                        temp_name = %intent.temp_name,
                        %err,
                        "一時ファイルを削除できないため再同期インテントの復旧を保留します"
                    );
                    report.deferred_offline += 1;
                    continue;
                }
            }
        } else {
            tracing::warn!(
                intent_id = intent.id,
                temp_name = %intent.temp_name,
                "不正な一時ファイル名のため unlinkat をスキップします"
            );
        }

        // 2. rel_path を O_NOFOLLOW | O_NONBLOCK で開いてハッシュ照合する
        match open_target_nofollow(&parent, file_name) {
            TargetOpen::Opened(mut file, meta) => {
                let disk_hash = match hash_file_cancellable(&mut file, &|| false) {
                    Ok(Some(h)) => h,
                    Ok(None) => continue,
                    Err(err) => {
                        tracing::warn!(
                            intent_id = intent.id,
                            rel_path = %intent.rel_path,
                            %err,
                            "対象ファイルを読めないため再同期インテントの復旧を保留します"
                        );
                        report.deferred_offline += 1;
                        continue;
                    }
                };
                if disk_hash == intent.new_expected_dest_hash {
                    let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
                    let mtime = mtime_ns(&meta);
                    let dest_ext = intent
                        .dest_ext
                        .clone()
                        .unwrap_or_else(|| ext_of_rel_path(&intent.rel_path));
                    let pid = intent.project_id;
                    let root_str = intent.project_root.clone();
                    let created_at = intent.project_created_at;
                    let link_id = intent.link_id;
                    let rel_path = intent.rel_path.clone();
                    let item_id = intent.item_id;
                    let prev_h = intent.prev_expected_dest_hash;
                    let new_h = intent.new_expected_dest_hash;
                    let src_h = intent.new_source_hash;
                    let iid = intent.id;
                    db.write(move |tx| {
                        commit_synced_link_tx(
                            tx,
                            pid,
                            &root_str,
                            created_at,
                            link_id,
                            &rel_path,
                            item_id,
                            &dest_ext,
                            &prev_h,
                            &new_h,
                            &src_h,
                            Some((size, mtime)),
                            Some(iid),
                            now,
                        )?;
                        Ok(())
                    })?;
                    report.committed += 1;
                } else if disk_hash == intent.prev_expected_dest_hash {
                    let iid = intent.id;
                    db.write(move |tx| delete_intent(tx, iid))?;
                    report.rolled_back += 1;
                } else {
                    let iid = intent.id;
                    db.write(move |tx| delete_intent(tx, iid))?;
                    report.cleared_other += 1;
                }
            }
            TargetOpen::Missing
            | TargetOpen::SymlinkRejected
            | TargetOpen::DirectoryRejected
            | TargetOpen::NonRegularRejected => {
                let iid = intent.id;
                db.write(move |tx| delete_intent(tx, iid))?;
                report.cleared_other += 1;
            }
            TargetOpen::Unreadable(err) => {
                tracing::warn!(
                    intent_id = intent.id,
                    rel_path = %intent.rel_path,
                    %err,
                    "対象ファイルを開けないため再同期インテントの復旧を保留します"
                );
                report.deferred_offline += 1;
            }
        }
    }

    Ok(report)
}

struct SyncUnit<'a> {
    ctx: &'a JobContext,
}

impl UnitCx for SyncUnit<'_> {
    fn library(&self) -> &Library {
        self.ctx.library()
    }

    fn control(&self) -> Control {
        self.ctx.control()
    }

    fn progress(&self, _progress: f64, _message: &str) {}

    fn log(&self, line: &str) {
        self.ctx.log(line);
    }

    fn mark(&self, _result_json: &str, _progress: f64, _message: &str) -> Result<()> {
        Ok(())
    }

    fn job(&self) -> i64 {
        self.ctx.id()
    }

    fn version_job(&self) -> Option<i64> {
        None
    }

    fn sync_file(&self, _file: &std::fs::File) -> std::io::Result<()> {
        Ok(())
    }

    fn tag(&self) -> String {
        format!("project-sync-{}", self.ctx.id())
    }
}

struct LiveLink {
    id: i64,
    rel_path: String,
    item_id: i64,
    expected_dest_hash: [u8; 32],
    dest_ext: String,
    convert_settings_json: Option<String>,
    source_hash_at_sync: [u8; 32],
    missing_since: Option<i64>,
    item_hash: [u8; 32],
    item_ext: String,
    item_trashed: bool,
}

fn load_live_owned_link(
    conn: &Connection,
    project_id: i64,
    expected_root: &str,
    expected_created_at: i64,
    rel_path: &str,
) -> Result<Option<LiveLink>> {
    if !project_alive(conn, project_id, expected_root, expected_created_at)? {
        return Err(CoreError::Conflict(
            "プロジェクトの場所が変更されたか削除されたため再同期を中止しました".into(),
        ));
    }
    type Row = (
        i64,
        String,
        i64,
        String,
        Vec<u8>,
        String,
        Option<String>,
        Vec<u8>,
        Option<i64>,
        Vec<u8>,
        String,
        bool,
    );
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT l.id, l.rel_path, l.item_id, l.ownership, l.expected_dest_hash, l.dest_ext,
                    l.convert_settings_json, l.source_hash_at_sync, l.missing_since,
                    i.hash, i.ext, i.trashed_at IS NOT NULL
               FROM project_sync_links l
               JOIN items i ON i.id = l.item_id
              WHERE l.project_id = ?1
                AND l.rel_path = ?2
                AND l.ownership IN ('export', 'adopted')",
        )?
        .query_row(params![project_id, rel_path], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
            ))
        })
        .optional()?;
    let Some((
        id,
        rel_path,
        item_id,
        ownership,
        expected_dest_hash,
        dest_ext,
        convert_settings_json,
        source_hash_at_sync,
        missing_since,
        item_hash,
        item_ext,
        item_trashed,
    )) = row
    else {
        return Ok(None);
    };
    let _ = SyncOwnership::parse(&ownership)?;
    Ok(Some(LiveLink {
        id,
        rel_path,
        item_id,
        expected_dest_hash: parse_hash32(expected_dest_hash, "expected_dest_hash")?,
        dest_ext,
        convert_settings_json,
        source_hash_at_sync: parse_hash32(source_hash_at_sync, "source_hash_at_sync")?,
        missing_since,
        item_hash: parse_hash32(item_hash, "items.hash")?,
        item_ext,
        item_trashed,
    }))
}

/// 変換出力のステージング一時ファイルを保持し、コピー完了後に Drop で掃除するための列挙。
enum PreparedPayload {
    Copy {
        path: std::path::PathBuf,
        expected_hash: [u8; 32],
    },
    Converted {
        written: Box<crate::edit::save::Written>,
        expected_hash: [u8; 32],
    },
    ConvertedPsd {
        staged: crate::edit::export_psd::StagedPsd,
        expected_hash: [u8; 32],
    },
}

impl PreparedPayload {
    fn source_path(&self) -> &Path {
        match self {
            Self::Copy { path, .. } => path.as_path(),
            Self::Converted { written, .. } => written.part(),
            Self::ConvertedPsd { staged, .. } => staged.part(),
        }
    }

    fn expected_hash(&self) -> [u8; 32] {
        match self {
            Self::Copy { expected_hash, .. }
            | Self::Converted { expected_hash, .. }
            | Self::ConvertedPsd { expected_hash, .. } => *expected_hash,
        }
    }
}

fn prepare_payload(
    ctx: &JobContext,
    engine: Option<&Arc<EngineServices>>,
    link: &LiveLink,
) -> Result<Flow<PreparedPayload>> {
    let library = ctx.library();
    match &link.convert_settings_json {
        None => {
            if !ext_matches_dest(&link.item_ext, &link.dest_ext) {
                return Err(CoreError::Invalid(format!(
                    "元アイテムの拡張子（.{}）と同期先の拡張子（.{}）が一致しないためコピー再同期できません",
                    link.item_ext, link.dest_ext
                )));
            }
            let src = library
                .layout()
                .content_path(&link.item_hash, &link.item_ext);
            match std::fs::metadata(&src) {
                Ok(m) if m.is_file() => Ok(Flow::Go(PreparedPayload::Copy {
                    path: src,
                    expected_hash: link.item_hash,
                })),
                _ => Err(CoreError::NotFound(format!(
                    "ライブラリの元ファイルが見つかりません: {}",
                    src.display()
                ))),
            }
        }
        Some(raw_json) => {
            let settings: SyncConvertSettings = serde_json::from_str(raw_json).map_err(|err| {
                CoreError::Invalid(format!(
                    "変換設定（convert_settings_json）が不正です: {err}"
                ))
            })?;
            let fmt = settings.format.trim().to_ascii_lowercase();
            if fmt.is_empty() || kura_engine::codec::formats::format_by_id(&fmt).is_none() {
                return Err(CoreError::Invalid(format!(
                    "未対応の変換先形式です: {}",
                    settings.format
                )));
            }
            if format_id(&link.dest_ext) != Some(fmt.as_str()) {
                return Err(CoreError::Invalid(format!(
                    "変換先形式（{fmt}）が同期先の拡張子（.{}）と一致しません",
                    link.dest_ext
                )));
            }
            let unit = SyncUnit { ctx };
            if fmt == "psd" {
                let staged = match crate::edit::export_psd::export_item_to_psd_staged(
                    engine,
                    &unit,
                    link.item_id,
                    false,
                )? {
                    Flow::Go(s) => s,
                    Flow::Stop(end) => return Ok(Flow::Stop(end)),
                };
                if !ext_matches_dest("psd", &link.dest_ext) {
                    return Err(CoreError::Invalid(format!(
                        "変換出力拡張子（.psd）が同期先の拡張子（.{}）と一致しません",
                        link.dest_ext
                    )));
                }
                let expected_hash = staged.out_hash();
                return Ok(Flow::Go(PreparedPayload::ConvertedPsd {
                    staged,
                    expected_hash,
                }));
            }
            let row = crate::export::item_row(library, link.item_id)?;
            let written = match crate::export::render_converted_with_options(
                engine,
                &unit,
                link.item_id,
                &row,
                &fmt,
                &settings.options,
                false,
            )? {
                Flow::Go(w) => w,
                Flow::Stop(end) => return Ok(Flow::Stop(end)),
            };
            let out_ext = written.out_ext();
            if !ext_matches_dest(&out_ext, &link.dest_ext) {
                return Err(CoreError::Invalid(format!(
                    "変換出力拡張子（.{out_ext}）が同期先の拡張子（.{}）と一致しません",
                    link.dest_ext
                )));
            }
            let expected_hash = written.out_hash();
            Ok(Flow::Go(PreparedPayload::Converted {
                written: Box::new(written),
                expected_hash,
            }))
        }
    }
}

fn detail(rel_path: &str, outcome: SyncTargetOutcome, reason: Option<String>) -> SyncTargetDetail {
    SyncTargetDetail {
        rel_path: rel_path.to_string(),
        outcome,
        reason,
    }
}

fn target_halted(ctx: &JobContext) -> bool {
    !matches!(ctx.control(), Control::Continue) || ctx.should_yield()
}

fn halt_end(ctx: &JobContext) -> JobEnd {
    match ctx.control() {
        Control::Cancel => JobEnd::Canceled { result_json: None },
        Control::Pause => JobEnd::Paused,
        Control::Continue => JobEnd::Yield,
    }
}

type DiskProbe = Option<([u8; 32], std::fs::Metadata)>;

fn probe_disk_state_for_apply(
    ctx: &JobContext,
    parent: &ParentDir<'_>,
    file_name: &str,
    link: &LiveLink,
    allow_conflict_overwrite: bool,
) -> std::result::Result<Flow<DiskProbe>, SyncTargetDetail> {
    let rel = &link.rel_path;
    match open_target_nofollow(parent, file_name) {
        TargetOpen::SymlinkRejected => Err(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("シンボリックリンクは上書きできません（SymlinkRejected）".into()),
        )),
        TargetOpen::DirectoryRejected => Err(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("ディレクトリは上書きできません".into()),
        )),
        TargetOpen::NonRegularRejected => Err(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("通常ファイル以外は上書きできません".into()),
        )),
        TargetOpen::Unreadable(err) => Err(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some(format!("対象ファイルを読めません: {err}")),
        )),
        TargetOpen::Missing => {
            if !allow_conflict_overwrite {
                Err(detail(
                    rel,
                    SyncTargetOutcome::SkippedMissing,
                    Some("ディスク上にファイルが見つからないためスキップしました".into()),
                ))
            } else {
                Ok(Flow::Go(None))
            }
        }
        TargetOpen::Opened(mut file, meta) => {
            let halt = || target_halted(ctx);
            let disk_hash = match hash_file_cancellable(&mut file, &halt) {
                Ok(Some(h)) => h,
                Ok(None) => return Ok(Flow::Stop(halt_end(ctx))),
                Err(err) => {
                    return Err(detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some(format!("対象ファイルのハッシュ検証に失敗しました: {err}")),
                    ));
                }
            };
            if disk_hash != link.expected_dest_hash && !allow_conflict_overwrite {
                return Err(detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some("ディスク上で外部変更されているためスキップしました".into()),
                ));
            }
            Ok(Flow::Go(Some((disk_hash, meta))))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_one_target(
    ctx: &JobContext,
    engine: Option<&Arc<EngineServices>>,
    root_fd: &std::os::fd::OwnedFd,
    root_id: (u64, u64),
    input: &SyncApplyInput,
    target: &SyncApplyTarget,
) -> Result<Flow<SyncTargetDetail>> {
    let rel = &target.rel_path;
    let (parent_segs, file_name) = match split_rel_path(rel) {
        Ok(v) => v,
        Err(err) => {
            return Ok(Flow::Go(detail(
                rel,
                SyncTargetOutcome::Failed,
                Some(err.to_string()),
            )));
        }
    };

    if !verify_root_identity(Path::new(&input.expected_root), root_id) {
        return Err(CoreError::Conflict(
            "再同期中にプロジェクトルートが変更されたか切断されました".into(),
        ));
    }

    // 1. 所有済みリンクとアイテムを DB から再読み込み（未管理は即座に SkippedUnowned）
    let db = ctx.library().db();
    let pid = input.project_id;
    let exp_root = input.expected_root.clone();
    let exp_created = input.expected_created_at;
    let rel_owned = rel.clone();
    let Some(link) =
        db.read(move |conn| load_live_owned_link(conn, pid, &exp_root, exp_created, &rel_owned))?
    else {
        return Ok(Flow::Go(detail(
            rel,
            SyncTargetOutcome::SkippedUnowned,
            Some("同期リンクが見つからないか未管理のためスキップしました".into()),
        )));
    };

    if link.item_trashed {
        return Ok(Flow::Go(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("ゴミ箱の中のアイテムは再同期できません".into()),
        )));
    }
    if link.dest_ext.is_empty()
        || !ext_of_rel_path(&link.rel_path).eq_ignore_ascii_case(&link.dest_ext)
    {
        return Ok(Flow::Go(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("同期先の拡張子（dest_ext）とファイル名が一致しないため中止しました".into()),
        )));
    }

    // 2. 親ディレクトリを O_DIRECTORY | O_NOFOLLOW で 1 セグメントずつ走査
    let parent = match open_parent_dir_nofollow(root_fd, &parent_segs, false) {
        ParentOpen::Opened(dir) => dir,
        ParentOpen::Missing => {
            if !target.allow_conflict_overwrite {
                return Ok(Flow::Go(detail(
                    rel,
                    SyncTargetOutcome::SkippedMissing,
                    Some("親ディレクトリが見つからないためスキップしました".into()),
                )));
            }
            match open_parent_dir_nofollow(root_fd, &parent_segs, true) {
                ParentOpen::Opened(dir) => dir,
                ParentOpen::SymlinkRejected => {
                    return Ok(Flow::Go(detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some(
                            "親ディレクトリにシンボリックリンクを検出しました（SymlinkRejected）"
                                .into(),
                        ),
                    )));
                }
                ParentOpen::NotDirectory => {
                    return Ok(Flow::Go(detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some("親パスにディレクトリ以外が存在します".into()),
                    )));
                }
                ParentOpen::Missing | ParentOpen::Io(_) => {
                    return Ok(Flow::Go(detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some("欠落した親ディレクトリを作成できませんでした".into()),
                    )));
                }
            }
        }
        ParentOpen::SymlinkRejected => {
            return Ok(Flow::Go(detail(
                rel,
                SyncTargetOutcome::Failed,
                Some("親ディレクトリにシンボリックリンクを検出しました（SymlinkRejected）".into()),
            )));
        }
        ParentOpen::NotDirectory => {
            return Ok(Flow::Go(detail(
                rel,
                SyncTargetOutcome::Failed,
                Some("親パスにディレクトリ以外が存在します".into()),
            )));
        }
        ParentOpen::Io(err) => {
            return Ok(Flow::Go(detail(
                rel,
                SyncTargetOutcome::Failed,
                Some(format!("親ディレクトリを開けません: {err}")),
            )));
        }
    };

    // 3. 既存ファイルの事前検証（変換前に Symlink / Directory / ExternalConflict / MissingOnDisk / UpToDate を早期判定）
    let pre_disk = match probe_disk_state_for_apply(
        ctx,
        &parent,
        file_name,
        &link,
        target.allow_conflict_overwrite,
    ) {
        Ok(Flow::Go(v)) => v,
        Ok(Flow::Stop(end)) => return Ok(Flow::Stop(end)),
        Err(skip_or_fail) => return Ok(Flow::Go(skip_or_fail)),
    };

    if let Some((disk_hash, _)) = &pre_disk
        && *disk_hash == link.expected_dest_hash
        && link.item_hash == link.source_hash_at_sync
    {
        // すでにディスク・DB ともに最新：mtime を汚さず必要なら墓石のみクリアする
        if link.missing_since.is_some() {
            let lid = link.id;
            let expected = link.expected_dest_hash;
            let now = now_ms();
            db.write(move |tx| {
                tx.prepare_cached(
                    "UPDATE project_sync_links
                        SET missing_since = NULL, updated_at = ?3
                      WHERE id = ?1 AND expected_dest_hash = ?2",
                )?
                .execute(params![lid, &expected[..], now])?;
                Ok(())
            })?;
        }
        return Ok(Flow::Go(detail(
            rel,
            SyncTargetOutcome::AlreadyUpToDate,
            None,
        )));
    }

    // 4. ペイロード準備（Copy は元 blob 検証、Convert は既存パイプライン＋MemoryBudget 下で変換）
    let payload = match prepare_payload(ctx, engine, &link) {
        Ok(Flow::Go(p)) => p,
        Ok(Flow::Stop(end)) => return Ok(Flow::Stop(end)),
        Err(err) => {
            return Ok(Flow::Go(detail(
                rel,
                SyncTargetOutcome::Failed,
                Some(err.to_string()),
            )));
        }
    };

    let expected_new_hash = payload.expected_hash();

    // 変換後の中身がすでにディスクと完全一致していれば、ディスク書込を省いて DB のみ更新する（mtime 保護）
    if let Some((disk_hash, ref meta)) = pre_disk
        && disk_hash == expected_new_hash
    {
        let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
        let mtime = mtime_ns(meta);
        drop(payload);
        let now = now_ms();
        let exp_root = input.expected_root.clone();
        let rel_owned = link.rel_path.clone();
        let dest_ext = link.dest_ext.clone();
        let lid = link.id;
        let item_id = link.item_id;
        let prev_h = link.expected_dest_hash;
        let src_h = link.item_hash;
        db.write(move |tx| {
            commit_synced_link_tx(
                tx,
                pid,
                &exp_root,
                exp_created,
                lid,
                &rel_owned,
                item_id,
                &dest_ext,
                &prev_h,
                &expected_new_hash,
                &src_h,
                Some((size, mtime)),
                None,
                now,
            )?;
            Ok(())
        })?;
        return Ok(Flow::Go(detail(rel, SyncTargetOutcome::Applied, None)));
    }

    // 5. 同一親ディレクトリ内に .kura-sync-*.part を O_CREAT | O_EXCL | O_NOFOLLOW で作成・書込・sync_all
    let temp_name = next_sync_temp_name();
    debug_assert!(is_valid_sync_temp_name(&temp_name));
    let (mut temp_file, mut temp_guard) = match create_temp_at(&parent, &temp_name) {
        Ok(pair) => pair,
        Err(err) => {
            return Ok(Flow::Go(detail(
                rel,
                SyncTargetOutcome::Failed,
                Some(format!("一時ファイルを作成できませんでした: {err}")),
            )));
        }
    };

    let halt = || target_halted(ctx);
    let written_hash = match stream_copy_and_hash(payload.source_path(), &mut temp_file, &halt) {
        Ok(Some((h, _bytes))) => h,
        Ok(None) => {
            drop(temp_file);
            drop(temp_guard);
            return Ok(Flow::Stop(halt_end(ctx)));
        }
        Err(err) => {
            drop(temp_file);
            drop(temp_guard);
            return Ok(Flow::Go(detail(
                rel,
                SyncTargetOutcome::Failed,
                Some(err.to_string()),
            )));
        }
    };
    drop(temp_file);
    drop(payload);

    if written_hash != expected_new_hash {
        drop(temp_guard);
        return Ok(Flow::Go(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("書き出し元ファイルのハッシュがライブラリの記録と一致しません".into()),
        )));
    }

    // 6. インテント永続化・renameat 直前にディスク対象を再検証（変換中の外部変更・シンボリックリンク置換を遮断）
    match probe_disk_state_for_apply(
        ctx,
        &parent,
        file_name,
        &link,
        target.allow_conflict_overwrite,
    ) {
        Ok(Flow::Go(_)) => {}
        Ok(Flow::Stop(end)) => {
            drop(temp_guard);
            return Ok(Flow::Stop(end));
        }
        Err(skip_or_fail) => {
            drop(temp_guard);
            return Ok(Flow::Go(skip_or_fail));
        }
    }

    if !verify_root_identity(Path::new(&input.expected_root), root_id) {
        drop(temp_guard);
        return Err(CoreError::Conflict(
            "再同期中にプロジェクトルートが変更されたか切断されました".into(),
        ));
    }

    // 7. renameat 直前に SQLite へ project_sync_intents を永続化
    let intent_now = now_ms();
    let exp_root_i = input.expected_root.clone();
    let rel_i = link.rel_path.clone();
    let temp_i = temp_name.clone();
    let lid = link.id;
    let item_id = link.item_id;
    let prev_h = link.expected_dest_hash;
    let new_src_h = link.item_hash;
    let intent_res: Result<Option<i64>> = db.write(move |tx| {
        if !project_alive(tx, pid, &exp_root_i, exp_created)? {
            return Err(CoreError::Conflict(
                "プロジェクトの場所が変更されたか削除されたため再同期を中止しました".into(),
            ));
        }
        let still_owned: Option<i64> = tx
            .prepare_cached(
                "SELECT id
                   FROM project_sync_links
                  WHERE id = ?1
                    AND project_id = ?2
                    AND rel_path = ?3
                    AND item_id = ?4
                    AND ownership IN ('export', 'adopted')
                    AND expected_dest_hash = ?5",
            )?
            .query_row(params![lid, pid, &rel_i, item_id, &prev_h[..]], |r| {
                r.get(0)
            })
            .optional()?;
        if still_owned.is_none() {
            return Ok(None);
        }
        tx.prepare_cached(
            "INSERT INTO project_sync_intents
               (project_id, link_id, rel_path, item_id, prev_expected_dest_hash,
                new_expected_dest_hash, new_source_hash, temp_name, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(project_id, rel_path) DO UPDATE SET
               link_id = excluded.link_id,
               item_id = excluded.item_id,
               prev_expected_dest_hash = excluded.prev_expected_dest_hash,
               new_expected_dest_hash = excluded.new_expected_dest_hash,
               new_source_hash = excluded.new_source_hash,
               temp_name = excluded.temp_name,
               created_at = excluded.created_at",
        )?
        .execute(params![
            pid,
            lid,
            &rel_i,
            item_id,
            &prev_h[..],
            &written_hash[..],
            &new_src_h[..],
            &temp_i,
            intent_now,
        ])?;
        let intent_id: i64 = tx
            .prepare_cached(
                "SELECT id FROM project_sync_intents WHERE project_id = ?1 AND rel_path = ?2",
            )?
            .query_row(params![pid, &rel_i], |r| r.get(0))?;
        Ok(Some(intent_id))
    });

    let intent_id = match intent_res {
        Ok(Some(id)) => id,
        Ok(None) => {
            drop(temp_guard);
            return Ok(Flow::Go(detail(
                rel,
                SyncTargetOutcome::SkippedUnowned,
                Some("同期リンクが変更または解除されたためスキップしました".into()),
            )));
        }
        Err(err) => {
            drop(temp_guard);
            return Err(err);
        }
    };

    // 8. renameat で同一ディレクトリ内原子置換（.meta / .import / .uid は完全非接触）
    if let Err(err) = rename_at(&parent, &temp_name, file_name) {
        drop(temp_guard);
        let _ = db.write(move |tx| delete_intent(tx, intent_id));
        return Ok(Flow::Go(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some(format!("ファイルの原子置換に失敗しました: {err}")),
        )));
    }
    temp_guard.disarm();
    fsync_dir_best_effort(&parent);

    // 9. 新ファイルのサイズ・更新時刻を読み取り、単一トランザクションで link / project_files 更新＋インテント削除
    let disk_meta = match open_target_nofollow(&parent, file_name) {
        TargetOpen::Opened(_f, meta) => Some((
            i64::try_from(meta.len()).unwrap_or(i64::MAX),
            mtime_ns(&meta),
        )),
        _ => None,
    };
    let commit_now = now_ms();
    let exp_root_c = input.expected_root.clone();
    let rel_c = link.rel_path.clone();
    let dest_ext = link.dest_ext.clone();
    db.write(move |tx| {
        commit_synced_link_tx(
            tx,
            pid,
            &exp_root_c,
            exp_created,
            lid,
            &rel_c,
            item_id,
            &dest_ext,
            &prev_h,
            &written_hash,
            &new_src_h,
            disk_meta,
            Some(intent_id),
            commit_now,
        )?;
        Ok(())
    })?;

    Ok(Flow::Go(detail(rel, SyncTargetOutcome::Applied, None)))
}

fn save_sync_partial(ctx: &JobContext, state: &SyncApplyResult) -> Result<()> {
    let json = serde_json::to_string(state)?;
    let id = ctx.id();
    let total = state.total.max(1);
    let progress = f64::from(state.cursor) / f64::from(total);
    let message = format!("再同期中: {} / {} 件", state.cursor, state.total);
    ctx.library()
        .db()
        .write(move |tx| save_partial(tx, id, &json, progress, &message))
}

fn format_summary_message(state: &SyncApplyResult) -> String {
    let mut extras = Vec::new();
    if state.already_up_to_date > 0 {
        extras.push(format!("最新 {}", state.already_up_to_date));
    }
    if state.skipped_conflict > 0 {
        extras.push(format!("競合スキップ {}", state.skipped_conflict));
    }
    if state.skipped_missing > 0 {
        extras.push(format!("消失スキップ {}", state.skipped_missing));
    }
    if state.skipped_unowned > 0 {
        extras.push(format!("未管理スキップ {}", state.skipped_unowned));
    }
    if state.failed > 0 {
        extras.push(format!("失敗 {}", state.failed));
    }
    if extras.is_empty() {
        format!("{} 件を再同期しました", state.applied)
    } else {
        format!(
            "{} 件を再同期しました（{}）",
            state.applied,
            extras.join("・")
        )
    }
}

/// `JobKind::Project` の `SyncApply` ジョブを実行する。
pub(crate) fn run_sync_apply(
    ctx: &JobContext,
    engine: Option<&Arc<EngineServices>>,
    input: SyncApplyInput,
) -> Result<JobEnd> {
    let db = ctx.library().db();
    let pid = input.project_id;
    let exp_root = input.expected_root.clone();
    let exp_created = input.expected_created_at;
    let alive = db.read(move |conn| project_alive(conn, pid, &exp_root, exp_created))?;
    if !alive {
        return Err(CoreError::Conflict(
            "プロジェクトの場所が変更されたか削除されたため再同期を中止しました".into(),
        ));
    }

    // 起動時に外付けボリューム未接続で保留されていたインテントがあれば先に復旧する
    if let Err(err) = reconcile_project_sync_intents(db, input.project_id) {
        tracing::warn!(project_id = input.project_id, %err, "事前インテント復旧に失敗しました");
    }

    let (root_fd, root_id) = match open_pinned_root(Path::new(&input.expected_root)) {
        PinnedRoot::Opened(fd, id) => (fd, id),
        PinnedRoot::Missing => {
            return Err(CoreError::NotFound(format!(
                "プロジェクトのフォルダが見つかりません: {}",
                input.expected_root
            )));
        }
        PinnedRoot::SymlinkRejected => {
            return Err(CoreError::Invalid(
                "プロジェクトのフォルダがシンボリックリンクのため再同期できません".into(),
            ));
        }
        PinnedRoot::NotDirectory => {
            return Err(CoreError::Invalid(format!(
                "プロジェクトのフォルダが無効です: {}",
                input.expected_root
            )));
        }
        PinnedRoot::Io(err) => return Err(CoreError::Io(err)),
    };

    let mut state: SyncApplyResult = match ctx.partial() {
        Some(json) => serde_json::from_str(json).unwrap_or_else(|_| SyncApplyResult {
            project_id: input.project_id,
            total: u32::try_from(input.targets.len()).unwrap_or(u32::MAX),
            ..SyncApplyResult::default()
        }),
        None => SyncApplyResult {
            project_id: input.project_id,
            total: u32::try_from(input.targets.len()).unwrap_or(u32::MAX),
            ..SyncApplyResult::default()
        },
    };
    state.project_id = input.project_id;
    state.total = u32::try_from(input.targets.len()).unwrap_or(u32::MAX);

    let total = input.targets.len();
    let mut cursor = (state.cursor as usize).min(total);
    ctx.progress(
        cursor as f64 / total.max(1) as f64,
        &format!("再同期中: {cursor} / {total} 件"),
    );

    while cursor < total {
        match ctx.control() {
            Control::Cancel => {
                return Ok(JobEnd::Canceled {
                    result_json: Some(serde_json::to_string(&state)?),
                });
            }
            Control::Pause => {
                save_sync_partial(ctx, &state)?;
                return Ok(JobEnd::Paused);
            }
            Control::Continue if ctx.should_yield() => {
                save_sync_partial(ctx, &state)?;
                return Ok(JobEnd::Yield);
            }
            Control::Continue => {}
        }

        let target = &input.targets[cursor];
        match apply_one_target(ctx, engine, &root_fd, root_id, &input, target)? {
            Flow::Stop(JobEnd::Canceled { .. }) => {
                return Ok(JobEnd::Canceled {
                    result_json: Some(serde_json::to_string(&state)?),
                });
            }
            Flow::Stop(end) => {
                save_sync_partial(ctx, &state)?;
                return Ok(end);
            }
            Flow::Go(d) => {
                match d.outcome {
                    SyncTargetOutcome::Applied => state.applied = state.applied.saturating_add(1),
                    SyncTargetOutcome::AlreadyUpToDate => {
                        state.already_up_to_date = state.already_up_to_date.saturating_add(1);
                    }
                    SyncTargetOutcome::SkippedConflict => {
                        state.skipped_conflict = state.skipped_conflict.saturating_add(1);
                    }
                    SyncTargetOutcome::SkippedMissing => {
                        state.skipped_missing = state.skipped_missing.saturating_add(1);
                    }
                    SyncTargetOutcome::SkippedUnowned => {
                        state.skipped_unowned = state.skipped_unowned.saturating_add(1);
                    }
                    SyncTargetOutcome::Failed => state.failed = state.failed.saturating_add(1),
                }
                if let Some(reason) = &d.reason {
                    ctx.log(&format!("{} ({:?}): {reason}", d.rel_path, d.outcome));
                }
                state.details.push(d);
            }
        }

        cursor += 1;
        state.cursor = u32::try_from(cursor).unwrap_or(u32::MAX);
        ctx.progress(
            cursor as f64 / total.max(1) as f64,
            &format!("再同期中: {cursor} / {total} 件"),
        );
    }

    let message = format_summary_message(&state);
    Ok(JobEnd::Done {
        result_json: serde_json::to_string(&state)?,
        message: Some(message),
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::edit::services::fake::FakeEngineFactory;
    use crate::jobs::{EventSink, JobHandler, JobState};
    use crate::library::{LibrarySession, Services};
    use crate::media::fake::FakeBackend;
    use crate::project::scan::{ProjectHandler, ScanResult};
    use crate::project::sync_status::{
        ExportLinkInput, SyncDriftState, project_sync_status_db, upsert_export_sync_link,
    };
    use crate::project::{Engine, add as add_project, queue_scan};

    const WAIT: Duration = Duration::from_secs(30);

    struct SyncEnv {
        dir: tempfile::TempDir,
        library: Arc<Library>,
        jobs: JobManager,
    }

    impl SyncEnv {
        fn new(with_engine: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let library = Arc::new(Library::create(&dir.path().join("L.kuralib")).unwrap());
            let engine = with_engine.then(|| {
                Arc::new(EngineServices::new(
                    Arc::new(FakeEngineFactory::default()),
                    library
                        .layout()
                        .staging_dir()
                        .join(crate::edit::ENGINE_WORK_DIR),
                ))
            });
            let sink: EventSink = Arc::new(|_| {});
            let jobs = JobManager::new(
                library.clone(),
                vec![(
                    JobKind::Project,
                    Arc::new(ProjectHandler::new(engine)) as Arc<dyn JobHandler>,
                )],
                sink,
            )
            .unwrap();
            jobs.start().unwrap();
            Self { dir, library, jobs }
        }

        fn make_project(&self, name: &str) -> (i64, PathBuf, i64) {
            let raw = self.dir.path().join(name);
            std::fs::create_dir_all(&raw).unwrap();
            std::fs::write(raw.join("project.godot"), b"[application]\n").unwrap();
            let root = std::fs::canonicalize(&raw).unwrap();
            let root_str = root.to_str().unwrap().to_string();
            let created_at = 100i64;
            let pid = self
                .library
                .db()
                .write(move |tx| add_project(tx, &root_str, Engine::Godot, None, created_at))
                .unwrap();
            (pid, root, created_at)
        }

        fn insert_item(&self, title: &str, ext: &str, body: &[u8]) -> (i64, [u8; 32]) {
            let hash = *blake3::hash(body).as_bytes();
            let blob_path = self.library.layout().content_path(&hash, ext);
            std::fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
            std::fs::write(&blob_path, body).unwrap();
            let ext_s = ext.to_string();
            let title_s = title.to_string();
            let orig = format!("{title}.{ext}");
            let len = body.len() as i64;
            let id = self
                .library
                .db()
                .write(move |tx| {
                    tx.execute(
                        "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
                         VALUES (?1, ?2, 'image', ?3, ?4, ?5, 10, 10)",
                        params![&hash[..], ext_s, len, title_s, orig],
                    )?;
                    Ok(tx.last_insert_rowid())
                })
                .unwrap();
            (id, hash)
        }

        fn update_item(&self, item_id: i64, ext: &str, new_body: &[u8]) -> [u8; 32] {
            let hash = *blake3::hash(new_body).as_bytes();
            let blob_path = self.library.layout().content_path(&hash, ext);
            std::fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
            std::fs::write(&blob_path, new_body).unwrap();
            let ext_s = ext.to_string();
            let len = new_body.len() as i64;
            self.library
                .db()
                .write(move |tx| {
                    tx.execute(
                        "UPDATE items SET hash = ?2, ext = ?3, size_bytes = ?4, updated_at = 200 WHERE id = ?1",
                        params![item_id, &hash[..], ext_s, len],
                    )?;
                    Ok(())
                })
                .unwrap();
            hash
        }

        #[allow(clippy::too_many_arguments)]
        fn link(
            &self,
            project_id: i64,
            root: &Path,
            created_at: i64,
            rel_path: &str,
            item_id: i64,
            expected_dest_hash: [u8; 32],
            dest_ext: &str,
            convert_settings_json: Option<&str>,
            source_hash_at_sync: [u8; 32],
        ) {
            let input = ExportLinkInput {
                project_id,
                expected_root: root.to_str().unwrap().to_string(),
                expected_created_at: created_at,
                rel_path: rel_path.into(),
                old_rel_path: None,
                item_id,
                expected_dest_hash,
                dest_ext: dest_ext.into(),
                convert_settings_json: convert_settings_json.map(str::to_string),
                source_hash_at_sync,
                preserve_adopted: false,
            };
            self.library
                .db()
                .write(move |tx| {
                    assert!(upsert_export_sync_link(tx, &input, 50)?);
                    Ok(())
                })
                .unwrap();
        }

        fn run_apply(&self, project_id: i64, targets: Vec<SyncApplyTarget>) -> SyncApplyResult {
            let queued =
                queue_sync_apply(self.library.db(), &self.jobs, project_id, targets).unwrap();
            assert!(self.jobs.wait_idle(WAIT));
            let rec = self.jobs.get(queued.job_id).unwrap();
            assert_eq!(
                rec.state,
                JobState::Done,
                "{:?} {:?}",
                rec.error_code,
                rec.message
            );
            serde_json::from_str(rec.result_json.as_deref().unwrap()).unwrap()
        }
    }

    fn write_rel(root: &Path, rel: &str, body: &[u8]) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    fn make_png(rgba: [u8; 4]) -> Vec<u8> {
        let px = kura_engine::value::Raster::filled(
            2,
            2,
            kura_engine::value::PixelFormat::Rgba8,
            None,
            &rgba,
        )
        .unwrap();
        let img = kura_engine::value::Image {
            px,
            meta: kura_engine::value::ImageMeta::default(),
        };
        kura_engine::codec::CodecSet::pinned()
            .encode_bytes(
                &kura_engine::value::Value::Image(Arc::new(img)),
                "png",
                &serde_json::json!({}),
                &kura_engine::NoMonitor,
            )
            .unwrap()
            .0
    }

    #[test]
    fn outdated_copy_resyncs_atomically_preserving_sidecars_and_clearing_intents() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot");
        let (item_id, h_v1) = env.insert_item("Hero", "png", b"hero-v1");
        write_rel(&root, "sprites/hero.png", b"hero-v1");
        write_rel(
            &root,
            "sprites/hero.png.import",
            b"[remap]\nuid=\"uid://hero\"\n",
        );
        write_rel(&root, "sprites/hero.png.meta", b"guid: abcdef123456\n");
        write_rel(&root, "sprites/hero.png.uid", b"uid://hero\n");

        let meta_before = std::fs::metadata(root.join("sprites/hero.png.meta")).unwrap();
        let import_before = std::fs::metadata(root.join("sprites/hero.png.import")).unwrap();
        let uid_before = std::fs::metadata(root.join("sprites/hero.png.uid")).unwrap();

        env.link(
            pid,
            &root,
            created,
            "sprites/hero.png",
            item_id,
            h_v1,
            "png",
            None,
            h_v1,
        );
        let h_v2 = env.update_item(item_id, "png", b"hero-v2-updated");

        let st_before = project_sync_status_db(env.library.db(), pid).unwrap();
        assert_eq!(st_before.summary.outdated_copy, 1);

        let res = env.run_apply(
            pid,
            vec![SyncApplyTarget {
                rel_path: "sprites/hero.png".into(),
                allow_conflict_overwrite: false,
            }],
        );
        assert_eq!(res.applied, 1);
        assert_eq!(res.failed, 0);
        assert_eq!(
            std::fs::read(root.join("sprites/hero.png")).unwrap(),
            b"hero-v2-updated"
        );

        // サイドカー（.meta / .import / .uid）は中身・inode・mtime が 100% 無傷
        for (rel, before, expected_bytes) in [
            (
                "sprites/hero.png.meta",
                &meta_before,
                &b"guid: abcdef123456\n"[..],
            ),
            (
                "sprites/hero.png.import",
                &import_before,
                &b"[remap]\nuid=\"uid://hero\"\n"[..],
            ),
            ("sprites/hero.png.uid", &uid_before, &b"uid://hero\n"[..]),
        ] {
            let after = std::fs::metadata(root.join(rel)).unwrap();
            assert_eq!(after.ino(), before.ino(), "{rel} inode changed");
            assert_eq!(
                after.modified().unwrap(),
                before.modified().unwrap(),
                "{rel} mtime changed"
            );
            assert_eq!(std::fs::read(root.join(rel)).unwrap(), expected_bytes);
        }

        // 一時ファイル残留ゼロ＆project_sync_intents クリア済み
        let names: Vec<String> = std::fs::read_dir(root.join("sprites"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!names.iter().any(|n| n.starts_with(SYNC_TEMP_PREFIX)));
        let intent_count: i64 = env
            .library
            .db()
            .read(|c| {
                Ok(
                    c.query_row("SELECT count(*) FROM project_sync_intents", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(intent_count, 0);

        // 再同期後は UpToDate になる
        let st_after = project_sync_status_db(env.library.db(), pid).unwrap();
        assert_eq!(st_after.summary.up_to_date, 1);
        assert_eq!(st_after.summary.outdated_copy, 0);
        let stored_hash: Vec<u8> = env
            .library
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT expected_dest_hash FROM project_sync_links WHERE project_id = ?1",
                    [pid],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(stored_hash, h_v2);
    }

    #[test]
    fn outdated_convert_reconverts_preserving_dest_ext_and_rejects_mismatch() {
        let env = SyncEnv::new(true);
        let (pid, root, created) = env.make_project("unity");
        let png_v1 = make_png([255, 0, 0, 255]);
        let png_v2 = make_png([0, 255, 0, 255]);
        let (item_id, h_v1) = env.insert_item("Boss", "png", &png_v1);
        let old_webp = b"old-webp-placeholder";
        let old_webp_hash = *blake3::hash(old_webp).as_bytes();
        write_rel(&root, "Assets/boss.webp", old_webp);
        write_rel(&root, "Assets/boss.webp.meta", b"guid: boss-meta\n");

        env.link(
            pid,
            &root,
            created,
            "Assets/boss.webp",
            item_id,
            old_webp_hash,
            "webp",
            Some(r#"{"format":"webp","options":{}}"#),
            h_v1,
        );
        env.update_item(item_id, "png", &png_v2);

        let st_before = project_sync_status_db(env.library.db(), pid).unwrap();
        assert_eq!(st_before.summary.outdated_convert, 1);

        let res = env.run_apply(
            pid,
            vec![SyncApplyTarget {
                rel_path: "Assets/boss.webp".into(),
                allow_conflict_overwrite: false,
            }],
        );
        assert_eq!(res.applied, 1, "{res:?}");
        assert_eq!(res.failed, 0);
        let out_bytes = std::fs::read(root.join("Assets/boss.webp")).unwrap();
        assert!(out_bytes.starts_with(b"RIFF"), "WebP 形式で書き出される");
        assert_eq!(
            std::fs::read(root.join("Assets/boss.webp.meta")).unwrap(),
            b"guid: boss-meta\n"
        );
        let st_after = project_sync_status_db(env.library.db(), pid).unwrap();
        assert_eq!(st_after.summary.up_to_date, 1);

        // convert_settings の形式と dest_ext が食い違うリンクは厳格に拒否される
        let png_v3 = make_png([0, 0, 255, 255]);
        let png_v4 = make_png([255, 255, 0, 255]);
        let (item_bad, h_bad) = env.insert_item("Bad", "png", &png_v3);
        write_rel(&root, "Assets/bad.png", b"orig");
        let h_orig = *blake3::hash(b"orig").as_bytes();
        env.link(
            pid,
            &root,
            created,
            "Assets/bad.png",
            item_bad,
            h_orig,
            "png",
            Some(r#"{"format":"webp","options":{}}"#),
            h_bad,
        );
        env.update_item(item_bad, "png", &png_v4);
        let res_bad = env.run_apply(
            pid,
            vec![SyncApplyTarget {
                rel_path: "Assets/bad.png".into(),
                allow_conflict_overwrite: false,
            }],
        );
        assert_eq!(res_bad.failed, 1);
        assert_eq!(std::fs::read(root.join("Assets/bad.png")).unwrap(), b"orig");
    }

    #[test]
    fn unowned_target_is_strictly_rejected_and_disk_untouched() {
        let env = SyncEnv::new(false);
        let (pid, root, _created) = env.make_project("godot");
        let (_item_id, _h) = env.insert_item("Imported", "png", b"kura-v2");
        write_rel(&root, "sprites/source.png", b"original-source-file");

        let err = queue_sync_apply(
            env.library.db(),
            &env.jobs,
            pid,
            vec![SyncApplyTarget {
                rel_path: "sprites/source.png".into(),
                allow_conflict_overwrite: true,
            }],
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::Conflict(_)), "{err:?}");
        assert_eq!(
            std::fs::read(root.join("sprites/source.png")).unwrap(),
            b"original-source-file"
        );
    }

    #[test]
    fn external_conflict_and_missing_require_explicit_opt_in() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot");
        let (item_conf, h_conf_v1) = env.insert_item("Tile", "png", b"tile-v1");
        let (item_miss, h_miss_v1) = env.insert_item("Prop", "png", b"prop-v1");
        write_rel(&root, "sprites/tile.png", b"externally-edited-by-artist");
        env.link(
            pid,
            &root,
            created,
            "sprites/tile.png",
            item_conf,
            h_conf_v1,
            "png",
            None,
            h_conf_v1,
        );
        env.link(
            pid,
            &root,
            created,
            "nested/sub/prop.png",
            item_miss,
            h_miss_v1,
            "png",
            None,
            h_miss_v1,
        );
        env.update_item(item_conf, "png", b"tile-v2-from-kura");
        env.update_item(item_miss, "png", b"prop-v2-from-kura");

        // 既定（allow_conflict_overwrite == false）では安全スキップしディスク無傷
        let res_safe = env.run_apply(
            pid,
            vec![
                SyncApplyTarget {
                    rel_path: "sprites/tile.png".into(),
                    allow_conflict_overwrite: false,
                },
                SyncApplyTarget {
                    rel_path: "nested/sub/prop.png".into(),
                    allow_conflict_overwrite: false,
                },
            ],
        );
        assert_eq!(res_safe.applied, 0);
        assert_eq!(res_safe.skipped_conflict, 1);
        assert_eq!(res_safe.skipped_missing, 1);
        assert_eq!(
            std::fs::read(root.join("sprites/tile.png")).unwrap(),
            b"externally-edited-by-artist"
        );
        assert!(!root.join("nested/sub/prop.png").exists());

        // 明示許可（allow_conflict_overwrite == true）で上書き＆欠落親ディレクトリ再作成
        let res_force = env.run_apply(
            pid,
            vec![
                SyncApplyTarget {
                    rel_path: "sprites/tile.png".into(),
                    allow_conflict_overwrite: true,
                },
                SyncApplyTarget {
                    rel_path: "nested/sub/prop.png".into(),
                    allow_conflict_overwrite: true,
                },
            ],
        );
        assert_eq!(res_force.applied, 2, "{res_force:?}");
        assert_eq!(
            std::fs::read(root.join("sprites/tile.png")).unwrap(),
            b"tile-v2-from-kura"
        );
        assert_eq!(
            std::fs::read(root.join("nested/sub/prop.png")).unwrap(),
            b"prop-v2-from-kura"
        );
        let st = project_sync_status_db(env.library.db(), pid).unwrap();
        assert_eq!(st.summary.up_to_date, 2);
    }

    #[test]
    fn symlink_target_and_symlink_parent_are_strictly_rejected() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot");
        let outside_dir = env.dir.path().join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();
        let secret_file = outside_dir.join("secret.png");
        std::fs::write(&secret_file, b"do-not-touch-secret").unwrap();
        let secret_in_dir = outside_dir.join("victim.png");
        std::fs::write(&secret_in_dir, b"do-not-touch-victim").unwrap();

        let (item_a, h_a) = env.insert_item("A", "png", b"a-v1");
        let (item_b, h_b) = env.insert_item("B", "png", b"b-v1");
        std::fs::create_dir_all(root.join("sprites")).unwrap();
        std::os::unix::fs::symlink(&secret_file, root.join("sprites/link_target.png")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, root.join("linked_dir")).unwrap();

        env.link(
            pid,
            &root,
            created,
            "sprites/link_target.png",
            item_a,
            h_a,
            "png",
            None,
            h_a,
        );
        env.link(
            pid,
            &root,
            created,
            "linked_dir/victim.png",
            item_b,
            h_b,
            "png",
            None,
            h_b,
        );
        env.update_item(item_a, "png", b"a-v2-overwrite");
        env.update_item(item_b, "png", b"b-v2-overwrite");

        // allow_conflict_overwrite == true でもシンボリックリンク先／親シンボリックリンク先は絶対に拒否
        let res = env.run_apply(
            pid,
            vec![
                SyncApplyTarget {
                    rel_path: "sprites/link_target.png".into(),
                    allow_conflict_overwrite: true,
                },
                SyncApplyTarget {
                    rel_path: "linked_dir/victim.png".into(),
                    allow_conflict_overwrite: true,
                },
            ],
        );
        assert_eq!(res.applied, 0);
        assert_eq!(res.failed, 2, "{res:?}");
        assert!(res.details.iter().all(|d| {
            d.reason
                .as_deref()
                .is_some_and(|r| r.contains("SymlinkRejected"))
        }));
        assert_eq!(std::fs::read(&secret_file).unwrap(), b"do-not-touch-secret");
        assert_eq!(
            std::fs::read(&secret_in_dir).unwrap(),
            b"do-not-touch-victim"
        );
    }

    #[test]
    fn startup_reconcile_recovers_post_rename_pre_rename_and_offline_roots() {
        let dir = tempfile::tempdir().unwrap();
        let lib_path = dir.path().join("L.kuralib");
        let game_raw = dir.path().join("game");
        std::fs::create_dir_all(game_raw.join("sprites")).unwrap();
        let game = std::fs::canonicalize(&game_raw).unwrap();
        let offline_root = dir.path().join("disconnected-drive").join("proj");

        let (pid, _offline_pid, h_v1, h_v2) = {
            let session = LibrarySession::create(
                &lib_path,
                Arc::new(|_| {}),
                Services::new(Arc::new(FakeBackend)),
            )
            .unwrap();
            session.wait_ready();
            let db = session.library().db();

            let h_v1 = *blake3::hash(b"v1").as_bytes();
            let h_v2 = *blake3::hash(b"v2").as_bytes();
            let game_str = game.to_str().unwrap().to_string();
            let offline_str = offline_root.to_str().unwrap().to_string();

            let (pid, offline_pid) = db
                .write(move |tx| {
                    let pid = add_project(tx, &game_str, Engine::Godot, Some("Game"), 10)?;
                    let offline_pid =
                        add_project(tx, &offline_str, Engine::Godot, Some("Offline"), 11)?;
                    tx.execute(
                        "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
                         VALUES (?1, 'png', 'image', 2, 'Hero', 'hero.png', 1, 1)",
                        params![&h_v2[..]],
                    )?;
                    let item_id = tx.last_insert_rowid();

                    for (p, rel) in [
                        (pid, "sprites/post_rename.png"),
                        (pid, "sprites/pre_rename.png"),
                        (offline_pid, "sprites/offline.png"),
                    ] {
                        let root_for_p = if p == pid { &game_str } else { &offline_str };
                        let created = if p == pid { 10 } else { 11 };
                        upsert_export_sync_link(
                            tx,
                            &ExportLinkInput {
                                project_id: p,
                                expected_root: root_for_p.clone(),
                                expected_created_at: created,
                                rel_path: rel.into(),
                                old_rel_path: None,
                                item_id,
                                expected_dest_hash: h_v1,
                                dest_ext: "png".into(),
                                convert_settings_json: None,
                                source_hash_at_sync: h_v1,
                                preserve_adopted: false,
                            },
                            20,
                        )?;
                        let link_id: i64 = tx.query_row(
                            "SELECT id FROM project_sync_links WHERE project_id = ?1 AND rel_path = ?2",
                            params![p, rel],
                            |r| r.get(0),
                        )?;
                        let temp_name = format!(".kura-sync-crash-{link_id}.part");
                        tx.execute(
                            "INSERT INTO project_sync_intents
                             (project_id, link_id, rel_path, item_id, prev_expected_dest_hash,
                              new_expected_dest_hash, new_source_hash, temp_name, created_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 30)",
                            params![
                                p,
                                link_id,
                                rel,
                                item_id,
                                &h_v1[..],
                                &h_v2[..],
                                &h_v2[..],
                                temp_name,
                                ],
                        )?;
                    }
                    Ok((pid, offline_pid))
                })
                .unwrap();

            // 1. post_rename: rename 完了後・DB コミット前クラッシュ（ディスクは v2）
            write_rel(&game, "sprites/post_rename.png", b"v2");
            // 2. pre_rename: rename 前クラッシュ（ディスクは v1 ＋ 孤立 .part 残留）
            write_rel(&game, "sprites/pre_rename.png", b"v1");
            write_rel(&game, "sprites/.kura-sync-crash-2.part", b"v2-partial");
            session.close();
            (pid, offline_pid, h_v1, h_v2)
        };

        // LibrarySession::open が起動時に reconcile_sync_intents を自動実行する（オフラインルートがあっても非致命）
        let reopened = LibrarySession::open(
            &lib_path,
            Arc::new(|_| {}),
            Services::new(Arc::new(FakeBackend)),
        )
        .unwrap();
        reopened.wait_ready();

        // 孤立 .part は削除済み
        assert!(!game.join("sprites/.kura-sync-crash-2.part").exists());

        // post_rename は v2 へ前進確定（UpToDate）、pre_rename は v1 のままロールバック（OutdatedCopy）
        let status = project_sync_status_db(reopened.library().db(), pid).unwrap();
        let post = status
            .links
            .iter()
            .find(|l| l.rel_path == "sprites/post_rename.png")
            .unwrap();
        let pre = status
            .links
            .iter()
            .find(|l| l.rel_path == "sprites/pre_rename.png")
            .unwrap();
        assert_eq!(post.state, SyncDriftState::UpToDate);
        assert_eq!(pre.state, SyncDriftState::OutdatedCopy);

        // オフラインプロジェクトのインテントは保留され 1 件だけ残っている
        let remaining_intents: Vec<String> = reopened
            .library()
            .db()
            .read(|c| {
                let mut stmt =
                    c.prepare("SELECT rel_path FROM project_sync_intents ORDER BY id")?;
                let rows = stmt.query_map([], |r| r.get(0))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        assert_eq!(remaining_intents, vec!["sprites/offline.png".to_string()]);
        let (post_hash, pre_hash): (Vec<u8>, Vec<u8>) = reopened
            .library()
            .db()
            .read(move |c| {
                let h_post: Vec<u8> = c.query_row(
                    "SELECT expected_dest_hash FROM project_sync_links WHERE project_id = ?1 AND rel_path = 'sprites/post_rename.png'",
                    [pid],
                    |r| r.get(0),
                )?;
                let h_pre: Vec<u8> = c.query_row(
                    "SELECT expected_dest_hash FROM project_sync_links WHERE project_id = ?1 AND rel_path = 'sprites/pre_rename.png'",
                    [pid],
                    |r| r.get(0),
                )?;
                Ok((h_post, h_pre))
            })
            .unwrap();
        assert_eq!(post_hash, h_v2);
        assert_eq!(pre_hash, h_v1);
        reopened.close();
    }

    #[test]
    fn job_kind_project_keeps_scan_backward_compatibility_and_runs_sync_apply() {
        assert_eq!(
            parse_project_job_input("{}").unwrap(),
            ProjectJobInput::Scan
        );
        assert_eq!(parse_project_job_input("").unwrap(), ProjectJobInput::Scan);
        assert_eq!(
            parse_project_job_input(r#"{"op":"scan"}"#).unwrap(),
            ProjectJobInput::Scan
        );

        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot");
        let (item_id, h_v1) = env.insert_item("Hero", "png", b"v1");
        write_rel(&root, "sprites/hero.png", b"v1");
        env.link(
            pid,
            &root,
            created,
            "sprites/hero.png",
            item_id,
            h_v1,
            "png",
            None,
            h_v1,
        );

        // 旧フォーマット "{}" の Scan ジョブがそのまま動作する
        let scan_id = queue_scan(&env.jobs).unwrap().unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let scan_rec = env.jobs.get(scan_id).unwrap();
        assert_eq!(scan_rec.state, JobState::Done);
        let scan_res: ScanResult =
            serde_json::from_str(scan_rec.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(scan_res.matched, 1);

        // 続いて同一 JobKind::Project キューで SyncApply が動作する
        env.update_item(item_id, "png", b"v2");
        let sync_res = env.run_apply(
            pid,
            vec![SyncApplyTarget {
                rel_path: "sprites/hero.png".into(),
                allow_conflict_overwrite: false,
            }],
        );
        assert_eq!(sync_res.applied, 1);
        assert_eq!(std::fs::read(root.join("sprites/hero.png")).unwrap(), b"v2");
    }
}
