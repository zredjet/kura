//! 所有済みプロジェクト同期リンクの原子的再同期（`JobKind::Project` の `SyncApply`）と
//! 起動時クラッシュ復旧（`reconcile_sync_intents`）（M31b。docs/data-model.md §4、ADR-286）。
//!
//! ## 安全不変条件（`CLAUDE.md`・ADR-286）
//! - 書き込み対象は `project_sync_links` に存在する `ownership IN ('export', 'adopted')` のみ。
//!   未管理一致（`UnownedMatch`）や取り込み元（`items.original_path` の実体・`(dev, ino)` エイリアス含む）は
//!   採用・投入・実行の 3 段すべてで拒否し、絶対に上書きしない。
//! - ポリシーを型安全に分離（[`SyncTargetPolicy`]）：
//!   - [`SyncTargetPolicy::ExpectedHash`] はディスク上の実ハッシュが指定ハッシュと一致する場合のみ原子置換する
//!     （既定の `OutdatedCopy`/`OutdatedConvert` と確認済み `ExternalConflict` の双方で楽観ロックを強制）。
//!   - [`SyncTargetPolicy::CreateMissing`] は `MissingOnDisk` 再作成専用で、既存ファイルがあれば絶対に上書きせず
//!     非置換原子作成（macOS `renameatx_np(RENAME_EXCL)` / POSIX `linkat`+`unlinkat`）を使う。
//! - リンク世代（`expected_link_id` / `expected_item_id` / `expected_link_updated_at`）を固定し、
//!   キュー待機中の解除・再採用による古い許可の流用を防ぐ。
//! - 出力拡張子は常に `dest_ext` と一致させ、拡張子の変更や `.meta` / `.import` / `.uid` サイドカーへの
//!   接触・改名・削除を一切行わない。
//! - プロジェクトルートは macOS/iOS ではカーネル原子的な `O_NOFOLLOW_ANY`、Linux では `/` から
//!   `openat(O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` で 1 段ずつ走査して全祖先＋末尾の
//!   シンボリックリンクを拒否しつつ fd をピン留めし、親ディレクトリも 1 セグメントずつ
//!   `O_DIRECTORY | O_NOFOLLOW` で走査したうえで、
//!   一時ファイル作成前に `'staging'` インテントを永続化 → `0o600` で `.kura-sync-*.part` を作成 →
//!   書込・権限引き継ぎ（`fchmod`）・`sync_all()` → `'committing'` 遷移 → 直前再検証 → 原子置換／非置換作成 →
//!   `fsync(parent_fd)` → 単一トランザクションで `project_sync_links` / `project_files` / `export_files` /
//!   `item_outputs` 更新・インテント削除・ジョブカーソル永続化を完結させる。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::get as get_project;
use super::sync_status::{
    BatchImportSourceGuard, ImportSourcePathIndex, SyncConvertSettings, SyncOwnership,
    candidates_match_target, ext_of_rel_path, load_alias_candidates, load_items_watermark,
    parse_hash32, project_alive, validate_rel_path,
};
use crate::db::Db;
use crate::edit::save::{Flow, UnitCx};
use crate::edit::services::EngineServices;
use crate::error::{CoreError, Result};
use crate::import::format_id;
use crate::jobs::{Control, JobContext, JobEnd, JobId, JobKind, JobManager, save_partial};
use crate::library::{Library, parse_hex32};
use crate::time::now_ms;

/// 1 回の再同期要求で受け付ける最大ターゲット数。
pub const MAX_SYNC_APPLY_TARGETS: usize = 4_096;

/// 再同期用一時ファイルの接頭辞・接尾辞（ドット始まりのため `walk.rs`・Godot・Unity が無視する）。
pub const SYNC_TEMP_PREFIX: &str = ".kura-sync-";
pub const SYNC_TEMP_SUFFIX: &str = ".part";
const MAX_TEMP_NAME_LEN: usize = 128;

/// ストリーミングコピー・ハッシュ計算のチャンクサイズ（64 KiB）と中断確認間隔（4 MiB）。
const IO_CHUNK_BYTES: usize = 64 * 1024;
const CANCEL_CHECK_INTERVAL: usize = 4 * 1024 * 1024;

/// 起動時クラッシュ復旧（`reconcile_sync_intents`）で同期ハッシュする最大ファイルサイズ（256 MiB）。
/// これを超える巨大ファイルは起動ブロックを避けてログ記録のうえ保留し、バックグラウンド再同期時に復旧する。
const MAX_STARTUP_RECONCILE_HASH_BYTES: u64 = 256 * 1024 * 1024;

/// バックグラウンド再同期前のインテント復旧で読む最大ファイルサイズ（4 GiB）。
const MAX_JOB_RECONCILE_HASH_BYTES: u64 = 4 * 1024 * 1024 * 1024;

static SYNC_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// 対象 1 件に対する再同期書き込みポリシー（上書きと再作成を型で分離）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SyncTargetPolicy {
    /// ディスク上の既存ファイルが `expected_disk_hash`（小文字 16 進 64 桁）と一致する場合のみ原子置換する。
    /// 既定の再同期では `expected_dest_hash` を、確認済み外部競合の上書きでは確認時点の実ディスクハッシュを指定する。
    ExpectedHash {
        #[serde(rename = "expectedDiskHash")]
        expected_disk_hash: String,
    },
    /// `MissingOnDisk` の再作成専用。実行時に同名ファイルが存在すれば絶対に上書きせず、
    /// 非置換原子作成（`RENAME_EXCL` / `linkat`+`unlinkat`）のみで作成する。
    CreateMissing,
}

impl SyncTargetPolicy {
    fn parse_expected_hash(&self) -> Result<Option<[u8; 32]>> {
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
    fn record(&mut self, detail: SyncTargetDetail) {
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

/// Unix `openat` / `renameat` / `renameatx_np` / `linkat` / `unlinkat` / `mkdirat` / `fchmod` / `fsync`
/// による段階的 TOCTOU 防御レイヤ。
/// 追加クレート依存ゼロで検証済みの macOS/iOS および Linux (x86_64/aarch64/arm) で安全に動作する。
mod dirfd {
    use std::ffi::{CString, OsStr, c_char, c_int, c_uint};
    use std::fs::{DirBuilder, File};
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    use std::path::{Component, Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm")
        )
    )))]
    compile_error!(
        "project::sync_apply::dirfd の POSIX 定数は検証済みターゲット（macOS/iOS・Linux x86_64/aarch64/arm）以外ではビルドできません"
    );

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    mod consts {
        use std::ffi::{c_int, c_uint};

        pub const O_RDONLY: c_int = 0x0000;
        pub const O_WRONLY: c_int = 0x0001;
        pub const O_CREAT: c_int = 0x0200;
        pub const O_EXCL: c_int = 0x0800;
        pub const O_DIRECTORY: c_int = 0x0010_0000;
        pub const O_NOFOLLOW: c_int = 0x0100;
        pub const O_NOFOLLOW_ANY: c_int = 0x2000_0000;
        pub const O_NONBLOCK: c_int = 0x0004;
        pub const O_CLOEXEC: c_int = 0x0100_0000;
        pub const ELOOP_RAW: i32 = 62;
        pub const ENOTDIR_RAW: i32 = 20;
        pub const EISDIR_RAW: i32 = 21;
        pub const ENOTSUP_RAW: i32 = 45;
        pub const ENOSYS_RAW: i32 = 78;
        pub const EINVAL_RAW: i32 = 22;
        pub const RENAME_EXCL: c_uint = 0x0000_0004;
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
        pub const O_PATH: c_int = 0o10_000_000;
        pub const ELOOP_RAW: i32 = 40;
        pub const ENOTDIR_RAW: i32 = 20;
        pub const EISDIR_RAW: i32 = 21;
        pub type ModeT = u32;
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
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
        pub const O_PATH: c_int = 0o10_000_000;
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
        fn linkat(
            olddirfd: c_int,
            oldpath: *const c_char,
            newdirfd: c_int,
            newpath: *const c_char,
            flag: c_int,
        ) -> c_int;
        fn unlinkat(dirfd: c_int, path: *const c_char, flag: c_int) -> c_int;
        fn mkdirat(dirfd: c_int, path: *const c_char, mode: consts::ModeT) -> c_int;
        fn fchmod(fd: c_int, mode: consts::ModeT) -> c_int;
        fn fsync(fd: c_int) -> c_int;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        fn renameatx_np(
            fromfd: c_int,
            from: *const c_char,
            tofd: c_int,
            to: *const c_char,
            flags: c_uint,
        ) -> c_int;
    }

    static UMASK_PROBE_SEQ: AtomicU64 = AtomicU64::new(1);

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

    fn cstring_os_seg(s: &OsStr) -> io::Result<CString> {
        let bytes = s.as_bytes();
        if bytes.is_empty()
            || bytes == b"."
            || bytes == b".."
            || bytes.contains(&b'/')
            || bytes.contains(&0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "不正なパスセグメントです",
            ));
        }
        CString::new(bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "セグメントに NUL が含まれています",
            )
        })
    }

    fn cstring_seg(seg: &str) -> io::Result<CString> {
        cstring_os_seg(OsStr::new(seg))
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

    /// プロセス全体のグローバル `umask` を一切変更せず、アプリ管理の一時領域（`probe_base`）内に
    /// `0o700` の一時プライベートディレクトリを作って `openat(..., O_CREAT | O_EXCL, 0o644)` → `fstat` → 即削除
    /// することで、他スレッドへ一切影響を与えずに live `umask` を反映した新規ファイル権限を取得する。
    fn probe_create_mode_via_private_dir(probe_base: &Path) -> io::Result<u32> {
        std::fs::create_dir_all(probe_base)?;
        let seq = UMASK_PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir_name = format!(".kura-umask-{}-{seq}", std::process::id());
        let probe_dir = probe_base.join(&dir_name);

        DirBuilder::new().mode(0o700).create(&probe_dir)?;
        struct ProbeDirGuard(PathBuf);
        impl Drop for ProbeDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let _dir_guard = ProbeDirGuard(probe_dir.clone());

        let c_dir = CString::new(probe_dir.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "一時プローブディレクトリに NUL が含まれています",
            )
        })?;
        let dir_raw = retry_eintr(|| unsafe {
            open(
                c_dir.as_ptr(),
                consts::O_RDONLY | consts::O_DIRECTORY | consts::O_NOFOLLOW | consts::O_CLOEXEC,
            )
        })?;
        let dir_fd = unsafe { OwnedFd::from_raw_fd(dir_raw) };

        let c_file = cstring_seg("p")?;
        let file_flags = consts::O_WRONLY
            | consts::O_CREAT
            | consts::O_EXCL
            | consts::O_NOFOLLOW
            | consts::O_CLOEXEC;
        let file_raw = retry_eintr(|| unsafe {
            openat(
                dir_fd.as_raw_fd(),
                c_file.as_ptr(),
                file_flags,
                0o644 as c_uint,
            )
        })?;
        let file = File::from(unsafe { OwnedFd::from_raw_fd(file_raw) });
        let mode_res = file.metadata().map(|m| m.mode() & 0o644);
        drop(file);
        let _ = retry_eintr(|| unsafe { unlinkat(dir_fd.as_raw_fd(), c_file.as_ptr(), 0) });
        drop(dir_fd);
        mode_res
    }

    /// 現在のプロセスの live `umask` を反映した新規作成権限（`0o644 & ~umask`）を返す。
    /// - Linux: `/proc/self/status` の `Umask:` をロックレス読み取り（失敗時はプライベート `0o700` ディレクトリ計測）。
    /// - macOS/iOS: グローバル `umask()` を一切呼ばず、アプリ管理領域 `probe_base` 内の `0o700` 一時ディレクトリで
    ///   `0o644` の 0 バイトファイルを排他作成→`fstat`→即削除する（プロセス全体への競合ゼロ）。
    pub fn default_create_mode(probe_base: &Path) -> u32 {
        #[cfg(target_os = "linux")]
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("Umask:")
                    && let Ok(mask) = u32::from_str_radix(rest.trim(), 8)
                {
                    return 0o644 & !(mask & 0o777);
                }
            }
        }
        match probe_create_mode_via_private_dir(probe_base) {
            Ok(mode) => mode,
            Err(err) => {
                tracing::warn!(
                    %err,
                    "live umask の計測に失敗したため安全な既定権限 0o600 にフォールバックします"
                );
                0o600
            }
        }
    }

    /// 開いているファイル記述子の権限ビット（`mode & 0o777`）を設定する。
    pub fn fchmod_file(file: &File, mode: u32) -> io::Result<()> {
        let bits = (mode & 0o777) as consts::ModeT;
        retry_eintr(|| unsafe { fchmod(file.as_raw_fd(), bits) })?;
        Ok(())
    }

    /// プロジェクトルートのピン留め結果。
    pub enum PinnedRoot {
        Opened(OwnedFd, (u64, u64)),
        Missing,
        SymlinkRejected,
        NotDirectory,
        Io(io::Error),
    }

    /// プロジェクトルートおよび全祖先ディレクトリにシンボリックリンクが一切含まれないことを検証してルート fd を固定する。
    /// - macOS/iOS: XNU カーネル原子的の `O_NOFOLLOW_ANY`（全祖先＋末尾シンボリックリンクをカーネル内で即時 `ELOOP` 拒否。
    ///   サンドボックス・TCC・`0o111` 祖先でも動作する）を使用。
    /// - Linux: `/` から各祖先を `openat(O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` で 1 段ずつ走査し、
    ///   末尾ルートのみ `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` で開く。
    pub fn open_pinned_root(root: &Path) -> PinnedRoot {
        if !root.is_absolute() {
            return PinnedRoot::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "プロジェクトルートが絶対パスではありません",
            ));
        }
        let mut segs: Vec<&OsStr> = Vec::new();
        for comp in root.components() {
            match comp {
                Component::RootDir => {}
                Component::Normal(s) => segs.push(s),
                Component::CurDir | Component::ParentDir | Component::Prefix(_) => {
                    return PinnedRoot::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "プロジェクトルートに未正規化セグメントが含まれています",
                    ));
                }
            }
        }

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            let _ = segs;
            let c_root = match CString::new(root.as_os_str().as_bytes()) {
                Ok(c) => c,
                Err(_) => {
                    return PinnedRoot::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "プロジェクトルートに NUL が含まれています",
                    ));
                }
            };
            // XNU では O_NOFOLLOW_ANY 単体で全祖先＋末尾のシンボリックリンクを原子的 ELOOP 拒否する
            // （O_NOFOLLOW と同時指定すると XNU が EINVAL を返すため O_NOFOLLOW_ANY のみ指定する）
            let flags =
                consts::O_RDONLY | consts::O_DIRECTORY | consts::O_NOFOLLOW_ANY | consts::O_CLOEXEC;
            let raw = match retry_eintr(|| unsafe { open(c_root.as_ptr(), flags) }) {
                Ok(fd) => fd,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return PinnedRoot::Missing,
                Err(err) if is_eloop(&err) => return PinnedRoot::SymlinkRejected,
                Err(err) if is_enotdir(&err) => {
                    let probe_flags = consts::O_RDONLY
                        | consts::O_NOFOLLOW_ANY
                        | consts::O_NONBLOCK
                        | consts::O_CLOEXEC;
                    return match retry_eintr(|| unsafe { open(c_root.as_ptr(), probe_flags) }) {
                        Ok(fd) => {
                            let _owned = unsafe { OwnedFd::from_raw_fd(fd) };
                            PinnedRoot::NotDirectory
                        }
                        Err(pe) if is_eloop(&pe) => PinnedRoot::SymlinkRejected,
                        Err(_) => PinnedRoot::NotDirectory,
                    };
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
            PinnedRoot::Opened(owned, (meta.dev(), meta.ino()))
        }

        #[cfg(target_os = "linux")]
        {
            let step_flags =
                consts::O_PATH | consts::O_DIRECTORY | consts::O_NOFOLLOW | consts::O_CLOEXEC;
            let final_flags =
                consts::O_RDONLY | consts::O_DIRECTORY | consts::O_NOFOLLOW | consts::O_CLOEXEC;
            let slash = c"/";
            let root_open_flags = if segs.is_empty() {
                consts::O_RDONLY | consts::O_DIRECTORY | consts::O_CLOEXEC
            } else {
                consts::O_PATH | consts::O_DIRECTORY | consts::O_CLOEXEC
            };
            let root_raw = match retry_eintr(|| unsafe { open(slash.as_ptr(), root_open_flags) }) {
                Ok(fd) => fd,
                Err(err) => return PinnedRoot::Io(err),
            };
            let mut current = unsafe { OwnedFd::from_raw_fd(root_raw) };
            let mut last_meta = match fd_metadata(current) {
                Ok((fd, meta)) => {
                    current = fd;
                    meta
                }
                Err(err) => return PinnedRoot::Io(err),
            };

            let len = segs.len();
            for (idx, seg) in segs.into_iter().enumerate() {
                let c_seg = match cstring_os_seg(seg) {
                    Ok(c) => c,
                    Err(err) => return PinnedRoot::Io(err),
                };
                let flags = if idx + 1 == len {
                    final_flags
                } else {
                    step_flags
                };
                let next_raw = match retry_eintr(|| unsafe {
                    openat(current.as_raw_fd(), c_seg.as_ptr(), flags)
                }) {
                    Ok(fd) => fd,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        return PinnedRoot::Missing;
                    }
                    Err(err) if is_eloop(&err) => return PinnedRoot::SymlinkRejected,
                    Err(err) if is_enotdir(&err) => {
                        return match classify_enotdir_at(current.as_raw_fd(), &c_seg) {
                            ParentOpen::SymlinkRejected => PinnedRoot::SymlinkRejected,
                            _ => PinnedRoot::NotDirectory,
                        };
                    }
                    Err(err) => return PinnedRoot::Io(err),
                };
                let next_owned = unsafe { OwnedFd::from_raw_fd(next_raw) };
                let (next_owned, meta) = match fd_metadata(next_owned) {
                    Ok(v) => v,
                    Err(err) => return PinnedRoot::Io(err),
                };
                if !meta.is_dir() {
                    return PinnedRoot::NotDirectory;
                }
                current = next_owned;
                last_meta = meta;
            }

            PinnedRoot::Opened(current, (last_meta.dev(), last_meta.ino()))
        }
    }

    /// `/` からの段階的 `openat(O_NOFOLLOW)` を再実行し、プロジェクトルートが現在も祖先を含め
    /// シンボリックリンクなしでピン留め時の `(dev, ino)` と一致しているか検証する。
    pub fn verify_root_identity(root: &Path, expected_id: (u64, u64)) -> bool {
        matches!(open_pinned_root(root), PinnedRoot::Opened(_, id) if id == expected_id)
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

    /// `parent_fd` 内に一時ファイルを `0o600`（`O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC`）で排他作成する。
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
            openat(parent.as_raw_fd(), c_temp.as_ptr(), flags, 0o600 as c_uint)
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

    /// `parent_fd` 内で `file_name` が存在しない場合のみ `temp_name` → `file_name` を非置換原子作成する。
    /// 既存ファイル・シンボリックリンク・ディレクトリがあれば `ErrorKind::AlreadyExists` で失敗し絶対に上書きしない。
    pub fn create_excl_at(
        parent: &ParentDir<'_>,
        temp_name: &str,
        file_name: &str,
    ) -> io::Result<()> {
        let c_temp = cstring_seg(temp_name)?;
        let c_dst = cstring_seg(file_name)?;
        let pfd = parent.as_raw_fd();

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            match retry_eintr(|| unsafe {
                renameatx_np(
                    pfd,
                    c_temp.as_ptr(),
                    pfd,
                    c_dst.as_ptr(),
                    consts::RENAME_EXCL,
                )
            }) {
                Ok(_) => return Ok(()),
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(consts::ENOTSUP_RAW | consts::ENOSYS_RAW | consts::EINVAL_RAW)
                    ) =>
                {
                    // 非 APFS/HFS+ 等で renameatx_np 未対応の場合のみ linkat + unlinkat へフォールバック
                }
                Err(err) => return Err(err),
            }
        }

        // POSIX linkat は移動先が存在すれば（通常ファイル・symlink・ディレクトリ問わず）EEXIST で失敗する
        retry_eintr(|| unsafe { linkat(pfd, c_temp.as_ptr(), pfd, c_dst.as_ptr(), 0) })?;
        // linkat 成功後は temp_name を削除する（仮にここでクラッシュしても reconcile_sync_intents が掃除する）
        match retry_eintr(|| unsafe { unlinkat(pfd, c_temp.as_ptr(), 0) }) {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => {
                tracing::warn!(
                    temp_name,
                    %err,
                    "非置換作成（linkat）後の一時ファイル削除（unlinkat）に失敗しました（次回復旧で掃除されます）"
                );
                Ok(())
            }
        }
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
    ParentDir, ParentOpen, PinnedRoot, TargetOpen, create_excl_at, create_temp_at,
    default_create_mode, fchmod_file, fsync_dir_best_effort, open_parent_dir_nofollow,
    open_pinned_root, open_target_nofollow, rename_at, unlink_at, verify_root_identity,
};

enum HashRead {
    Hashed([u8; 32]),
    Canceled,
    LimitExceeded,
}

fn hash_file_bounded(
    file: &mut File,
    max_bytes: Option<u64>,
    is_canceled: &dyn Fn() -> bool,
) -> std::io::Result<HashRead> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; IO_CHUNK_BYTES];
    let mut total = 0u64;
    let mut since = 0usize;
    loop {
        if since >= CANCEL_CHECK_INTERVAL {
            since = 0;
            if is_canceled() {
                return Ok(HashRead::Canceled);
            }
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if let Some(limit) = max_bytes
            && total > limit
        {
            return Ok(HashRead::LimitExceeded);
        }
        hasher.update(&buf[..n]);
        since += n;
    }
    Ok(HashRead::Hashed(*hasher.finalize().as_bytes()))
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
    Ok(Some((*hasher.finalize().as_bytes(), total)))
}

/// 所有済み同期リンクに対して原子的再同期ジョブ（`JobKind::Project`）を投入する。
///
/// - すべての対象がライブな `project_sync_links` 行（`ownership IN ('export', 'adopted')`）かつ
///   指定されたリンク世代（`expected_link_id` / `expected_item_id` / `expected_link_updated_at`）と一致すること、
/// - およびライブラリ内いずれかのアイテムの `items.original_path`（取り込み元実体・`(dev, ino)` エイリアス含む）に
///   一致しないことを検証し、1 件でも違反があれば即 `Conflict` で拒否する。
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
        let _ = target.policy.parse_expected_hash()?;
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

    // 段階 ② 取り込み元保護の準備（ロック外で対象ファイルの (dev, ino) とサイズだけをピン留め dirfd 経由で収集）
    let root_path = Path::new(&expected_root);
    let pinned_root_fd = match open_pinned_root(root_path) {
        PinnedRoot::Opened(fd, _) => Some(fd),
        _ => None,
    };
    struct ProbedTarget {
        rel_path: String,
        expected_link_id: i64,
        expected_item_id: i64,
        expected_link_updated_at: i64,
        dev_ino: Option<(u64, u64)>,
        size_bytes: Option<i64>,
    }
    let mut probed: Vec<ProbedTarget> = Vec::with_capacity(targets.len());
    let mut distinct_sizes = Vec::new();
    let mut seen_sizes = HashSet::new();
    let mut distinct_item_ids = Vec::new();
    let mut seen_item_ids = HashSet::new();
    for target in &targets {
        let disk_info = if let Some(ref rfd) = pinned_root_fd
            && let Ok((segs, fname)) = split_rel_path(&target.rel_path)
            && let ParentOpen::Opened(parent) = open_parent_dir_nofollow(rfd, &segs, false)
            && let TargetOpen::Opened(_f, meta) = open_target_nofollow(&parent, fname)
        {
            let sz = i64::try_from(meta.len()).unwrap_or(i64::MAX);
            if seen_sizes.insert(sz) {
                distinct_sizes.push(sz);
            }
            Some(((meta.dev(), meta.ino()), sz))
        } else {
            None
        };
        if seen_item_ids.insert(target.expected_item_id) {
            distinct_item_ids.push(target.expected_item_id);
        }
        probed.push(ProbedTarget {
            rel_path: target.rel_path.clone(),
            expected_link_id: target.expected_link_id,
            expected_item_id: target.expected_item_id,
            expected_link_updated_at: target.expected_link_updated_at,
            dev_ino: disk_info.map(|(di, _)| di),
            size_bytes: disk_info.map(|(_, sz)| sz),
        });
    }
    drop(pinned_root_fd);

    let target_count = u32::try_from(targets.len()).unwrap_or(u32::MAX);
    let input = ProjectJobInput::SyncApply(SyncApplyInput {
        project_id: project.id,
        expected_root: expected_root.clone(),
        expected_created_at,
        targets,
    });
    let input_json = serde_json::to_string(&input)?;

    // ロック外で純文字列照合＋サイズ/ID 絞り込み候補の stat を実行し、
    // enqueue_with 書込トランザクション内は FS syscall を一切呼ばずウォーターマーク＋純 SQL のみで検証する。
    const MAX_ENQUEUE_ATTEMPTS: usize = 3;
    let mut stat_cache = HashMap::new();
    for attempt in 0..MAX_ENQUEUE_ATTEMPTS {
        let root_for_read = expected_root.clone();
        let sizes_for_read = distinct_sizes.clone();
        let ids_for_read = distinct_item_ids.clone();
        let (pre_watermark, path_idx, candidates) = db.read(move |conn| {
            let wm = load_items_watermark(conn)?;
            let idx = ImportSourcePathIndex::load_for_root(conn, Path::new(&root_for_read))?;
            let cands = load_alias_candidates(conn, &sizes_for_read, &ids_for_read)?;
            Ok((wm, idx, cands))
        })?;

        for spec in &probed {
            if path_idx.matches_rel(&spec.rel_path) {
                return Err(CoreError::Conflict(format!(
                    "取り込み元ファイルは再同期で上書きできません（元ファイル保護）: {}",
                    spec.rel_path
                )));
            }
            if !candidates.is_empty()
                && (spec.dev_ino.is_some() || spec.size_bytes.is_none())
                && candidates_match_target(
                    &candidates,
                    root_path,
                    &spec.rel_path,
                    spec.dev_ino,
                    &mut stat_cache,
                    &|| false,
                )?
            {
                return Err(CoreError::Conflict(format!(
                    "取り込み元ファイルは再同期で上書きできません（元ファイル保護）: {}",
                    spec.rel_path
                )));
            }
        }

        let checked_candidates: HashSet<String> = candidates.into_iter().collect();
        let needs_retry = Arc::new(AtomicBool::new(false));
        let needs_retry_tx = needs_retry.clone();
        let tx_root = expected_root.clone();
        let tx_sizes = distinct_sizes.clone();
        let tx_item_ids = distinct_item_ids.clone();
        let tx_specs: Vec<(String, i64, i64, i64)> = probed
            .iter()
            .map(|p| {
                (
                    p.rel_path.clone(),
                    p.expected_link_id,
                    p.expected_item_id,
                    p.expected_link_updated_at,
                )
            })
            .collect();

        let enqueue_res = jobs.enqueue_with(JobKind::Project, input_json.clone(), move |tx| {
            if !project_alive(tx, project_id, &tx_root, expected_created_at)? {
                return Err(CoreError::Conflict(
                    "プロジェクトの場所が変更されたか削除されたため再同期を中止しました".into(),
                ));
            }
            // 書込トランザクション内は FS syscall ゼロ：ウォーターマーク一致を確認し、変化時のみ純 SQL で再確認
            let now_wm = load_items_watermark(tx)?;
            if now_wm != pre_watermark {
                let tx_path_idx = ImportSourcePathIndex::load_for_root(tx, Path::new(&tx_root))?;
                for (rel_path, _, _, _) in &tx_specs {
                    if tx_path_idx.matches_rel(rel_path) {
                        return Err(CoreError::Conflict(format!(
                            "取り込み元ファイルは再同期で上書きできません（元ファイル保護）: {rel_path}"
                        )));
                    }
                }
                let latest_cands = load_alias_candidates(tx, &tx_sizes, &tx_item_ids)?;
                if latest_cands
                    .iter()
                    .any(|cand| !checked_candidates.contains(cand))
                {
                    needs_retry_tx.store(true, Ordering::Release);
                    return Err(CoreError::Conflict(
                        "取り込み元の確認中にライブラリが更新されました。もう一度お試しください"
                            .into(),
                    ));
                }
            }
            let mut stmt = tx.prepare_cached(
                "SELECT id, item_id, ownership, updated_at
                   FROM project_sync_links
                  WHERE project_id = ?1 AND rel_path = ?2",
            )?;
            for (rel_path, exp_link_id, exp_item_id, exp_updated_at) in &tx_specs {
                let row: Option<(i64, i64, String, i64)> = stmt
                    .query_row(params![project_id, rel_path], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .optional()?;
                let Some((link_id, item_id, ownership, updated_at)) = row else {
                    return Err(CoreError::Conflict(format!(
                        "未管理のファイルは再同期できません（先に同期対象へ採用してください）: {rel_path}"
                    )));
                };
                match SyncOwnership::parse(&ownership) {
                    Ok(SyncOwnership::Export | SyncOwnership::Adopted) => {}
                    Err(_) => {
                        return Err(CoreError::Conflict(format!(
                            "未管理のファイルは再同期できません（先に同期対象へ採用してください）: {rel_path}"
                        )));
                    }
                }
                if link_id != *exp_link_id
                    || item_id != *exp_item_id
                    || updated_at != *exp_updated_at
                {
                    return Err(CoreError::Conflict(format!(
                        "同期リンクの状態が変化したため再同期を中止しました。同期状況を再確認してください: {rel_path}"
                    )));
                }
            }
            Ok(())
        });

        match enqueue_res {
            Ok(job_id) => {
                return Ok(SyncApplyQueued {
                    job_id,
                    target_count,
                });
            }
            Err(_) if needs_retry.load(Ordering::Acquire) && attempt + 1 < MAX_ENQUEUE_ATTEMPTS => {
                continue;
            }
            Err(err) => return Err(err),
        }
    }

    Err(CoreError::Conflict(
        "取り込み元の確認中にライブラリが更新されました。もう一度お試しください".into(),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IntentPhase {
    Staging,
    Committing,
}

impl IntentPhase {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "staging" => Some(Self::Staging),
            "committing" => Some(Self::Committing),
            _ => None,
        }
    }
}

struct PendingIntent {
    id: i64,
    project_id: i64,
    project_root: String,
    project_created_at: i64,
    expected_root: String,
    link_id: i64,
    rel_path: String,
    item_id: i64,
    phase: IntentPhase,
    job_id: Option<i64>,
    ownership: Option<SyncOwnership>,
    dest_ext: Option<String>,
    prev_expected_dest_hash: [u8; 32],
    new_expected_dest_hash: Option<[u8; 32]>,
    new_source_hash: Option<[u8; 32]>,
    temp_name: String,
}

fn load_pending_intents(
    conn: &Connection,
    only_project: Option<i64>,
) -> Result<Vec<PendingIntent>> {
    let sql = if only_project.is_some() {
        "SELECT i.id, i.project_id, p.root, p.created_at, i.expected_root, i.link_id, i.rel_path,
                i.item_id, i.phase, i.job_id, l.ownership, l.dest_ext,
                i.prev_expected_dest_hash, i.new_expected_dest_hash, i.new_source_hash, i.temp_name
           FROM project_sync_intents i
           JOIN projects p ON p.id = i.project_id
           LEFT JOIN project_sync_links l ON l.id = i.link_id
          WHERE i.project_id = ?1
          ORDER BY i.id"
    } else {
        "SELECT i.id, i.project_id, p.root, p.created_at, i.expected_root, i.link_id, i.rel_path,
                i.item_id, i.phase, i.job_id, l.ownership, l.dest_ext,
                i.prev_expected_dest_hash, i.new_expected_dest_hash, i.new_source_hash, i.temp_name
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
        String,
        i64,
        String,
        i64,
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
        Vec<u8>,
        Option<Vec<u8>>,
        Option<Vec<u8>>,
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
            r.get(12)?,
            r.get(13)?,
            r.get(14)?,
            r.get(15)?,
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
        expected_root,
        link_id,
        rel_path,
        item_id,
        phase_str,
        job_id,
        ownership_str,
        dest_ext,
        prev_h,
        new_h,
        src_h,
        temp_name,
    ) in raw_rows
    {
        let Some(phase) = IntentPhase::parse(&phase_str) else {
            continue;
        };
        let Ok(prev_expected_dest_hash) = parse_hash32(prev_h, "prev_expected_dest_hash") else {
            continue;
        };
        let new_expected_dest_hash = match new_h {
            Some(bytes) => parse_hash32(bytes, "new_expected_dest_hash").ok(),
            None => None,
        };
        let new_source_hash = match src_h {
            Some(bytes) => parse_hash32(bytes, "new_source_hash").ok(),
            None => None,
        };
        let ownership = ownership_str
            .as_deref()
            .and_then(|s| SyncOwnership::parse(s).ok());
        out.push(PendingIntent {
            id,
            project_id,
            project_root,
            project_created_at,
            expected_root,
            link_id,
            rel_path,
            item_id,
            phase,
            job_id,
            ownership,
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

/// 同期完了時の DB 確定パラメータ（`project_sync_links` / `project_files` / `export_files` / `item_outputs` /
/// インテント削除 / ジョブ途中経過の単一トランザクション更新）。
struct CommitSyncLink<'a> {
    project_id: i64,
    expected_root: &'a str,
    expected_created_at: i64,
    link_id: i64,
    rel_path: &'a str,
    item_id: i64,
    ownership: SyncOwnership,
    dest_ext: &'a str,
    prev_expected_dest_hash: &'a [u8; 32],
    expected_updated_at: Option<i64>,
    new_expected_dest_hash: &'a [u8; 32],
    new_source_hash: &'a [u8; 32],
    disk_meta: Option<(i64, i64)>,
    intent_id: Option<i64>,
    job_id: Option<i64>,
    checkpoint: Option<(i64, &'a str, f64, &'a str)>,
    now: i64,
}

fn commit_synced_link_tx(tx: &Connection, c: &CommitSyncLink<'_>) -> Result<bool> {
    if !project_alive(tx, c.project_id, c.expected_root, c.expected_created_at)? {
        if let Some(iid) = c.intent_id {
            delete_intent(tx, iid)?;
        }
        return Ok(false);
    }

    let updated = match c.expected_updated_at {
        Some(exp_upd) => tx
            .prepare_cached(
                "UPDATE project_sync_links
                    SET expected_dest_hash = ?2,
                        source_hash_at_sync = ?3,
                        missing_since = NULL,
                        updated_at = ?4
                  WHERE id = ?1
                    AND project_id = ?5
                    AND rel_path = ?6
                    AND item_id = ?7
                    AND ownership = ?8
                    AND expected_dest_hash = ?9
                    AND updated_at = ?10",
            )?
            .execute(params![
                c.link_id,
                &c.new_expected_dest_hash[..],
                &c.new_source_hash[..],
                c.now,
                c.project_id,
                c.rel_path,
                c.item_id,
                c.ownership.as_str(),
                &c.prev_expected_dest_hash[..],
                exp_upd,
            ])?,
        None => tx
            .prepare_cached(
                "UPDATE project_sync_links
                    SET expected_dest_hash = ?2,
                        source_hash_at_sync = ?3,
                        missing_since = NULL,
                        updated_at = ?4
                  WHERE id = ?1
                    AND project_id = ?5
                    AND rel_path = ?6
                    AND item_id = ?7
                    AND ownership = ?8
                    AND expected_dest_hash = ?9",
            )?
            .execute(params![
                c.link_id,
                &c.new_expected_dest_hash[..],
                &c.new_source_hash[..],
                c.now,
                c.project_id,
                c.rel_path,
                c.item_id,
                c.ownership.as_str(),
                &c.prev_expected_dest_hash[..],
            ])?,
    };

    if updated > 0 {
        if let Some((size_bytes, mtime)) = c.disk_meta {
            let matched = if c.new_expected_dest_hash == c.new_source_hash {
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
                c.project_id,
                c.rel_path,
                &c.new_expected_dest_hash[..],
                size_bytes,
                mtime,
                c.item_id,
                matched,
                c.now
            ])?;

            // ownership = 'export' は export_files も同一トランザクションで同期し、
            // 次回の通常書き出しが番号付き重複ファイルを作らないようにする
            if c.ownership == SyncOwnership::Export {
                let abs = super::absolute(c.expected_root, c.rel_path);
                if let Some(key) = abs.to_str() {
                    tx.prepare_cached(
                        "INSERT INTO export_files (path, item_id, hash, size_bytes, mtime_ns, job_id, written_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                         ON CONFLICT(path) DO UPDATE SET
                           item_id = excluded.item_id,
                           hash = excluded.hash,
                           size_bytes = excluded.size_bytes,
                           mtime_ns = excluded.mtime_ns,
                           job_id = excluded.job_id,
                           written_at = excluded.written_at",
                    )?
                    .execute(params![
                        key,
                        c.item_id,
                        &c.new_expected_dest_hash[..],
                        size_bytes,
                        mtime,
                        c.job_id.unwrap_or(0),
                        c.now
                    ])?;
                }
            }
        }
        if c.new_expected_dest_hash != c.new_source_hash && !c.dest_ext.is_empty() {
            let size_bytes = c.disk_meta.map_or(0, |(s, _)| s);
            tx.prepare_cached(
                "INSERT INTO item_outputs (hash, item_id, source_hash, ext, size_bytes, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(hash, item_id) DO NOTHING",
            )?
            .execute(params![
                &c.new_expected_dest_hash[..],
                c.item_id,
                &c.new_source_hash[..],
                c.dest_ext.to_ascii_lowercase(),
                size_bytes,
                c.now
            ])?;
        }
        if let Some((jid, json, progress, message)) = c.checkpoint {
            save_partial(tx, jid, json, progress, message)?;
        }
    }

    if let Some(iid) = c.intent_id {
        delete_intent(tx, iid)?;
    }
    Ok(updated > 0)
}

/// 起動時のクラッシュ復旧：未完了の `project_sync_intents` を安全に照合・掃除する。
///
/// - `expected_root != projects.root`（プロジェクト移動済み）の場合は別フォルダへ一切触れずインテントのみ削除する。
/// - 外付けボリューム未接続等でルートへ到達できない場合はインテントを残して非致命終了する。
/// - 検証済みの `.kura-sync-*.part` の `unlinkat` が成功した後にのみインテントを削除する。
/// - `'staging'` 段階は一時ファイル削除のみでロールバック、`'committing'` 段階は有界サイズ保護付きで
///   ハッシュ照合し、前進確定（`project_sync_links` + `export_files` 更新）／ロールバック／外部変更時クリアを行う。
pub fn reconcile_sync_intents(db: &Db) -> Result<ReconcileReport> {
    reconcile_intents_inner(db, None, Some(MAX_STARTUP_RECONCILE_HASH_BYTES))
}

/// 特定プロジェクトの未完了インテントのみを復旧する（再同期ジョブ開始時の遅延ボリューム復旧用）。
pub fn reconcile_project_sync_intents(db: &Db, project_id: i64) -> Result<ReconcileReport> {
    reconcile_intents_inner(db, Some(project_id), Some(MAX_JOB_RECONCILE_HASH_BYTES))
}

fn reconcile_intents_inner(
    db: &Db,
    only_project: Option<i64>,
    max_hash_bytes: Option<u64>,
) -> Result<ReconcileReport> {
    let intents = db.read(move |conn| load_pending_intents(conn, only_project))?;
    if intents.is_empty() {
        return Ok(ReconcileReport::default());
    }

    let mut report = ReconcileReport::default();
    let now = now_ms();

    for intent in intents {
        // プロジェクトの移動後（expected_root != projects.root）は別フォルダのファイルを絶対に触らずインテントのみ削除する
        if intent.expected_root != intent.project_root {
            tracing::warn!(
                intent_id = intent.id,
                project_id = intent.project_id,
                expected_root = %intent.expected_root,
                current_root = %intent.project_root,
                "プロジェクトが移動済みのため別フォルダへ触れず再同期インテントを隔離削除します"
            );
            let iid = intent.id;
            db.write(move |tx| delete_intent(tx, iid))?;
            report.cleared_other += 1;
            continue;
        }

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

        let root_path = Path::new(&intent.expected_root);
        let root_fd = match open_pinned_root(root_path) {
            PinnedRoot::Opened(fd, _id) => fd,
            PinnedRoot::Missing | PinnedRoot::NotDirectory => {
                tracing::info!(
                    intent_id = intent.id,
                    project_id = intent.project_id,
                    root = %intent.expected_root,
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
                    "プロジェクトルートまたは祖先にシンボリックリンクを検出したため再同期インテントを破棄します"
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

        // 1. 検証済みの一時ファイル名のみ unlinkat で安全に削除する（削除に失敗した場合はインテントを残して保留）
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

        // 2. 'staging' 段階は置換前のクラッシュなので一時ファイル削除のみで確実にロールバックできる
        if intent.phase == IntentPhase::Staging {
            let iid = intent.id;
            db.write(move |tx| delete_intent(tx, iid))?;
            report.rolled_back += 1;
            continue;
        }

        // 3. 'committing' 段階：rel_path を O_NOFOLLOW | O_NONBLOCK で開いて有界サイズ保護付きでハッシュ照合する
        let (Some(new_expected_dest_hash), Some(new_source_hash), Some(ownership)) = (
            intent.new_expected_dest_hash,
            intent.new_source_hash,
            intent.ownership,
        ) else {
            let iid = intent.id;
            db.write(move |tx| delete_intent(tx, iid))?;
            report.cleared_other += 1;
            continue;
        };

        match open_target_nofollow(&parent, file_name) {
            TargetOpen::Opened(mut file, meta) => {
                if let Some(limit) = max_hash_bytes
                    && meta.len() > limit
                {
                    tracing::warn!(
                        intent_id = intent.id,
                        rel_path = %intent.rel_path,
                        size = meta.len(),
                        limit,
                        "ファイルサイズが復旧ハッシュ上限を超えるため保留します"
                    );
                    report.deferred_offline += 1;
                    continue;
                }
                let disk_hash = match hash_file_bounded(&mut file, max_hash_bytes, &|| false) {
                    Ok(HashRead::Hashed(h)) => h,
                    Ok(HashRead::LimitExceeded) => {
                        tracing::warn!(
                            intent_id = intent.id,
                            rel_path = %intent.rel_path,
                            "ハッシュ計算中にサイズ上限を超えたため復旧を保留します"
                        );
                        report.deferred_offline += 1;
                        continue;
                    }
                    Ok(HashRead::Canceled) => continue,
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
                if disk_hash == new_expected_dest_hash {
                    let size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
                    let mtime = mtime_ns(&meta);
                    let dest_ext = intent
                        .dest_ext
                        .clone()
                        .unwrap_or_else(|| ext_of_rel_path(&intent.rel_path));
                    let pid = intent.project_id;
                    let root_str = intent.expected_root.clone();
                    let created_at = intent.project_created_at;
                    let link_id = intent.link_id;
                    let rel_path = intent.rel_path.clone();
                    let item_id = intent.item_id;
                    let prev_h = intent.prev_expected_dest_hash;
                    let iid = intent.id;
                    let job_id = intent.job_id;
                    let committed = db.write(move |tx| {
                        commit_synced_link_tx(
                            tx,
                            &CommitSyncLink {
                                project_id: pid,
                                expected_root: &root_str,
                                expected_created_at: created_at,
                                link_id,
                                rel_path: &rel_path,
                                item_id,
                                ownership,
                                dest_ext: &dest_ext,
                                prev_expected_dest_hash: &prev_h,
                                expected_updated_at: None,
                                new_expected_dest_hash: &new_expected_dest_hash,
                                new_source_hash: &new_source_hash,
                                disk_meta: Some((size, mtime)),
                                intent_id: Some(iid),
                                job_id,
                                checkpoint: None,
                                now,
                            },
                        )
                    })?;
                    if committed {
                        report.committed += 1;
                    } else {
                        report.cleared_other += 1;
                    }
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
    ownership: SyncOwnership,
    expected_dest_hash: [u8; 32],
    dest_ext: String,
    convert_settings_json: Option<String>,
    source_hash_at_sync: [u8; 32],
    missing_since: Option<i64>,
    updated_at: i64,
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
        i64,
        Vec<u8>,
        String,
        bool,
    );
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT l.id, l.rel_path, l.item_id, l.ownership, l.expected_dest_hash, l.dest_ext,
                    l.convert_settings_json, l.source_hash_at_sync, l.missing_since, l.updated_at,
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
                r.get(12)?,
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
        updated_at,
        item_hash,
        item_ext,
        item_trashed,
    )) = row
    else {
        return Ok(None);
    };
    let ownership = SyncOwnership::parse(&ownership)?;
    Ok(Some(LiveLink {
        id,
        rel_path,
        item_id,
        ownership,
        expected_dest_hash: parse_hash32(expected_dest_hash, "expected_dest_hash")?,
        dest_ext,
        convert_settings_json,
        source_hash_at_sync: parse_hash32(source_hash_at_sync, "source_hash_at_sync")?,
        missing_since,
        updated_at,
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
        source_hash: [u8; 32],
    },
    Converted {
        written: Box<crate::edit::save::Written>,
        expected_hash: [u8; 32],
        source_hash: [u8; 32],
    },
    ConvertedPsd {
        staged: crate::edit::export_psd::StagedPsd,
        expected_hash: [u8; 32],
        source_hash: [u8; 32],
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

    fn source_hash(&self) -> [u8; 32] {
        match self {
            Self::Copy { source_hash, .. }
            | Self::Converted { source_hash, .. }
            | Self::ConvertedPsd { source_hash, .. } => *source_hash,
        }
    }
}

enum PrepareError {
    SourceChangedDuringConvert,
    Core(CoreError),
}

impl From<CoreError> for PrepareError {
    fn from(err: CoreError) -> Self {
        Self::Core(err)
    }
}

fn prepare_payload(
    ctx: &JobContext,
    engine: Option<&Arc<EngineServices>>,
    link: &LiveLink,
) -> std::result::Result<Flow<PreparedPayload>, PrepareError> {
    let library = ctx.library();
    match &link.convert_settings_json {
        None => {
            if !ext_matches_dest(&link.item_ext, &link.dest_ext) {
                return Err(CoreError::Invalid(format!(
                    "元アイテムの拡張子（.{}）と同期先の拡張子（.{}）が一致しないためコピー再同期できません",
                    link.item_ext, link.dest_ext
                ))
                .into());
            }
            let src = library
                .layout()
                .content_path(&link.item_hash, &link.item_ext);
            match std::fs::metadata(&src) {
                Ok(m) if m.is_file() => Ok(Flow::Go(PreparedPayload::Copy {
                    path: src,
                    expected_hash: link.item_hash,
                    source_hash: link.item_hash,
                })),
                _ => Err(CoreError::NotFound(format!(
                    "ライブラリの元ファイルが見つかりません: {}",
                    src.display()
                ))
                .into()),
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
                ))
                .into());
            }
            if format_id(&link.dest_ext) != Some(fmt.as_str()) {
                return Err(CoreError::Invalid(format!(
                    "変換先形式（{fmt}）が同期先の拡張子（.{}）と一致しません",
                    link.dest_ext
                ))
                .into());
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
                    ))
                    .into());
                }
                let actual_source_hash = staged.source_hash();
                if actual_source_hash != link.item_hash {
                    return Err(PrepareError::SourceChangedDuringConvert);
                }
                let expected_hash = staged.out_hash();
                return Ok(Flow::Go(PreparedPayload::ConvertedPsd {
                    staged,
                    expected_hash,
                    source_hash: actual_source_hash,
                }));
            }
            let row = crate::export::item_row(library, link.item_id)?;
            if row.hash != link.item_hash {
                return Err(PrepareError::SourceChangedDuringConvert);
            }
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
                ))
                .into());
            }
            let actual_source_hash = written.base().hash;
            if actual_source_hash != link.item_hash {
                return Err(PrepareError::SourceChangedDuringConvert);
            }
            let expected_hash = written.out_hash();
            Ok(Flow::Go(PreparedPayload::Converted {
                written: Box::new(written),
                expected_hash,
                source_hash: actual_source_hash,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TargetStat {
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i64,
    mode: u32,
}

impl TargetStat {
    fn from_meta(meta: &std::fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.len(),
            mtime_ns: mtime_ns(meta),
            mode: meta.mode() & 0o777,
        }
    }

    fn matches_identity(&self, meta: &std::fs::Metadata) -> bool {
        self.dev == meta.dev()
            && self.ino == meta.ino()
            && self.size == meta.len()
            && self.mtime_ns == mtime_ns(meta)
    }
}

type DiskProbe = Option<([u8; 32], TargetStat)>;

#[cfg(test)]
type AfterPrepareHook = Box<dyn Fn(&Path, &str) + Send + Sync>;

#[cfg(test)]
static AFTER_PREPARE_HOOKS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<std::path::PathBuf, AfterPrepareHook>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

#[cfg(test)]
fn invoke_after_prepare_hook(root: &Path, rel: &str) {
    let hook = AFTER_PREPARE_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(root);
    if let Some(f) = hook {
        f(root, rel);
    }
}

#[allow(clippy::too_many_arguments)]
fn probe_disk_state_for_apply(
    ctx: &JobContext,
    db: &Db,
    parent: &ParentDir<'_>,
    file_name: &str,
    link: &LiveLink,
    expected_disk_hash: Option<[u8; 32]>,
    batch_guard: &mut BatchImportSourceGuard,
) -> Result<std::result::Result<Flow<DiskProbe>, SyncTargetDetail>> {
    let rel = &link.rel_path;
    match open_target_nofollow(parent, file_name) {
        TargetOpen::SymlinkRejected => Ok(Err(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("シンボリックリンクは上書きできません（SymlinkRejected）".into()),
        ))),
        TargetOpen::DirectoryRejected => Ok(Err(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("ディレクトリは上書きできません".into()),
        ))),
        TargetOpen::NonRegularRejected => Ok(Err(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some("通常ファイル以外は上書きできません".into()),
        ))),
        TargetOpen::Unreadable(err) => Ok(Err(detail(
            rel,
            SyncTargetOutcome::Failed,
            Some(format!("対象ファイルを読めません: {err}")),
        ))),
        TargetOpen::Missing => match expected_disk_hash {
            Some(_) => Ok(Err(detail(
                rel,
                SyncTargetOutcome::SkippedMissing,
                Some("ディスク上にファイルが見つからないためスキップしました".into()),
            ))),
            None => {
                if batch_guard.matches_target(db, rel, link.item_id, None, None, false)? {
                    Ok(Err(detail(
                        rel,
                        SyncTargetOutcome::SkippedOriginalSource,
                        Some(
                            "取り込み元パスと一致するため再作成できません（元ファイル保護）".into(),
                        ),
                    )))
                } else {
                    Ok(Ok(Flow::Go(None)))
                }
            }
        },
        TargetOpen::Opened(mut file, meta) => {
            let stat = TargetStat::from_meta(&meta);
            if batch_guard.matches_target(
                db,
                rel,
                link.item_id,
                Some(((stat.dev, stat.ino), stat.size)),
                None,
                false,
            )? {
                return Ok(Err(detail(
                    rel,
                    SyncTargetOutcome::SkippedOriginalSource,
                    Some("取り込み元ファイルは再同期で上書きできません（元ファイル保護）".into()),
                )));
            }
            let Some(expected_hash) = expected_disk_hash else {
                // CreateMissing ポリシーでは既存ファイルを絶対に上書きしない
                return Ok(Err(detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some(
                        "再作成対象パスにファイルが既に存在するため上書きせずスキップしました"
                            .into(),
                    ),
                )));
            };
            let halt = || target_halted(ctx);
            let disk_hash = match hash_file_bounded(&mut file, None, &halt) {
                Ok(HashRead::Hashed(h)) => h,
                Ok(HashRead::Canceled) => return Ok(Ok(Flow::Stop(halt_end(ctx)))),
                Ok(HashRead::LimitExceeded) => unreachable!("unbounded hash"),
                Err(err) => {
                    return Ok(Err(detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some(format!("対象ファイルのハッシュ検証に失敗しました: {err}")),
                    )));
                }
            };
            if disk_hash != expected_hash {
                return Ok(Err(detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some(
                        "ディスク上のファイルが確認時点から変更されているためスキップしました"
                            .into(),
                    ),
                )));
            }
            Ok(Ok(Flow::Go(Some((disk_hash, stat)))))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromoteOutcome {
    Promoted,
    LinkChanged,
    ProjectGone,
}

/// `'staging'` インテントを `'committing'` へ昇格する。
/// `project_alive == false` やリンク変更時は同じトランザクション内で `delete_intent` を実行し
/// `Ok(PromoteOutcome::...)` で**コミット**してから、呼び出し側でエラー／スキップを返す
/// （`Err(...)` をクロージャ内で返すと `delete_intent` までロールバックされるのを防ぐ）。
#[allow(clippy::too_many_arguments)]
fn promote_staging_intent_to_committing(
    db: &Db,
    intent_id: i64,
    project_id: i64,
    expected_root: &str,
    expected_created_at: i64,
    link_id: i64,
    rel_path: &str,
    item_id: i64,
    ownership: SyncOwnership,
    prev_expected_dest_hash: [u8; 32],
    expected_updated_at: i64,
    written_hash: [u8; 32],
    actual_source_hash: [u8; 32],
) -> Result<PromoteOutcome> {
    let exp_root_u = expected_root.to_string();
    let rel_u = rel_path.to_string();
    db.write(move |tx| {
        if !project_alive(tx, project_id, &exp_root_u, expected_created_at)? {
            delete_intent(tx, intent_id)?;
            return Ok(PromoteOutcome::ProjectGone);
        }
        let still_owned: Option<i64> = tx
            .prepare_cached(
                "SELECT id
                   FROM project_sync_links
                  WHERE id = ?1
                    AND project_id = ?2
                    AND rel_path = ?3
                    AND item_id = ?4
                    AND ownership = ?5
                    AND expected_dest_hash = ?6
                    AND updated_at = ?7",
            )?
            .query_row(
                params![
                    link_id,
                    project_id,
                    &rel_u,
                    item_id,
                    ownership.as_str(),
                    &prev_expected_dest_hash[..],
                    expected_updated_at
                ],
                |r| r.get(0),
            )
            .optional()?;
        if still_owned.is_none() {
            delete_intent(tx, intent_id)?;
            return Ok(PromoteOutcome::LinkChanged);
        }
        let n = tx
            .prepare_cached(
                "UPDATE project_sync_intents
                    SET phase = 'committing',
                        new_expected_dest_hash = ?2,
                        new_source_hash = ?3
                  WHERE id = ?1 AND phase = 'staging'",
            )?
            .execute(params![
                intent_id,
                &written_hash[..],
                &actual_source_hash[..]
            ])?;
        if n > 0 {
            Ok(PromoteOutcome::Promoted)
        } else {
            delete_intent(tx, intent_id)?;
            Ok(PromoteOutcome::LinkChanged)
        }
    })
}

fn preview_applied_checkpoint(
    state: &SyncApplyResult,
    rel_path: &str,
) -> Result<(String, f64, String)> {
    let mut next = state.clone();
    next.record(detail(rel_path, SyncTargetOutcome::Applied, None));
    let json = serde_json::to_string(&next)?;
    let total = next.total.max(1);
    let progress = f64::from(next.cursor) / f64::from(total);
    let message = format!("再同期中: {} / {} 件", next.cursor, next.total);
    Ok((json, progress, message))
}

#[allow(clippy::too_many_arguments)]
fn apply_one_target(
    ctx: &JobContext,
    engine: Option<&Arc<EngineServices>>,
    root_fd: &std::os::fd::OwnedFd,
    root_id: (u64, u64),
    input: &SyncApplyInput,
    target: &SyncApplyTarget,
    state: &SyncApplyResult,
    batch_guard: &mut BatchImportSourceGuard,
) -> Result<Flow<(SyncTargetDetail, bool)>> {
    let rel = &target.rel_path;
    let (parent_segs, file_name) = match split_rel_path(rel) {
        Ok(v) => v,
        Err(err) => {
            return Ok(Flow::Go((
                detail(rel, SyncTargetOutcome::Failed, Some(err.to_string())),
                false,
            )));
        }
    };
    let expected_disk_hash = match target.policy.parse_expected_hash() {
        Ok(v) => v,
        Err(err) => {
            return Ok(Flow::Go((
                detail(rel, SyncTargetOutcome::Failed, Some(err.to_string())),
                false,
            )));
        }
    };

    let root_path = Path::new(&input.expected_root);
    if !verify_root_identity(root_path, root_id) {
        return Err(CoreError::Conflict(
            "再同期中にプロジェクトルートが変更されたか切断されました".into(),
        ));
    }

    // 1. 所有済みリンク・世代・アイテムを DB から再読み込み
    let db = ctx.library().db();
    let pid = input.project_id;
    let exp_root = input.expected_root.clone();
    let exp_created = input.expected_created_at;
    let rel_owned = rel.clone();
    let maybe_link =
        db.read(move |conn| load_live_owned_link(conn, pid, &exp_root, exp_created, &rel_owned))?;
    let Some(link) = maybe_link else {
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::SkippedUnowned,
                Some("同期リンクが見つからないか未管理のためスキップしました".into()),
            ),
            false,
        )));
    };

    if link.id != target.expected_link_id
        || link.item_id != target.expected_item_id
        || link.updated_at != target.expected_link_updated_at
    {
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::SkippedConflict,
                Some("キュー待機中に同期リンクが変更・再採用されたためスキップしました".into()),
            ),
            false,
        )));
    }

    if link.item_trashed {
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::Failed,
                Some("ゴミ箱の中のアイテムは再同期できません".into()),
            ),
            false,
        )));
    }
    if link.dest_ext.is_empty()
        || !ext_of_rel_path(&link.rel_path).eq_ignore_ascii_case(&link.dest_ext)
    {
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::Failed,
                Some("同期先の拡張子（dest_ext）とファイル名が一致しないため中止しました".into()),
            ),
            false,
        )));
    }

    if batch_guard.matches_target(db, rel, link.item_id, None, None, false)? {
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::SkippedOriginalSource,
                Some("取り込み元ファイルは再同期で上書きできません（元ファイル保護）".into()),
            ),
            false,
        )));
    }

    // 2. 親ディレクトリを O_DIRECTORY | O_NOFOLLOW で 1 セグメントずつ走査（mkdirat は prepare_payload 成功後へ遅延）
    let mut parent_opt = match open_parent_dir_nofollow(root_fd, &parent_segs, false) {
        ParentOpen::Opened(dir) => Some(dir),
        ParentOpen::Missing => {
            if expected_disk_hash.is_some() {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::SkippedMissing,
                        Some("親ディレクトリが見つからないためスキップしました".into()),
                    ),
                    false,
                )));
            }
            None
        }
        ParentOpen::SymlinkRejected => {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some(
                        "親ディレクトリにシンボリックリンクを検出しました（SymlinkRejected）"
                            .into(),
                    ),
                ),
                false,
            )));
        }
        ParentOpen::NotDirectory => {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some("親パスにディレクトリ以外が存在します".into()),
                ),
                false,
            )));
        }
        ParentOpen::Io(err) => {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some(format!("親ディレクトリを開けません: {err}")),
                ),
                false,
            )));
        }
    };

    // 3. 既存ファイルの事前検証（変換前に Symlink / Directory / 取り込み元 / 競合 / 消失 / 最新を早期判定）
    let pre_disk: DiskProbe = match &parent_opt {
        Some(parent) => match probe_disk_state_for_apply(
            ctx,
            db,
            parent,
            file_name,
            &link,
            expected_disk_hash,
            batch_guard,
        )? {
            Ok(Flow::Go(v)) => v,
            Ok(Flow::Stop(end)) => return Ok(Flow::Stop(end)),
            Err(skip_or_fail) => return Ok(Flow::Go((skip_or_fail, false))),
        },
        None => None,
    };

    if let Some((disk_hash, _)) = &pre_disk
        && *disk_hash == link.expected_dest_hash
        && link.item_hash == link.source_hash_at_sync
    {
        if link.missing_since.is_some() {
            let lid = link.id;
            let expected = link.expected_dest_hash;
            let exp_upd = link.updated_at;
            let now = now_ms();
            db.write(move |tx| {
                tx.prepare_cached(
                    "UPDATE project_sync_links
                        SET missing_since = NULL, updated_at = ?3
                      WHERE id = ?1 AND expected_dest_hash = ?2 AND updated_at = ?4",
                )?
                .execute(params![lid, &expected[..], now, exp_upd])?;
                Ok(())
            })?;
        }
        return Ok(Flow::Go((
            detail(rel, SyncTargetOutcome::AlreadyUpToDate, None),
            false,
        )));
    }

    // 4. ペイロード準備（Copy は元 blob 検証、Convert は既存パイプライン＋MemoryBudget 下で変換＋由来ハッシュ一致検証）
    let payload = match prepare_payload(ctx, engine, &link) {
        Ok(Flow::Go(p)) => p,
        Ok(Flow::Stop(end)) => return Ok(Flow::Stop(end)),
        Err(PrepareError::SourceChangedDuringConvert) => {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some("変換中にライブラリ内の元アイテムが更新されたためスキップしました".into()),
                ),
                false,
            )));
        }
        Err(PrepareError::Core(err)) => {
            return Ok(Flow::Go((
                detail(rel, SyncTargetOutcome::Failed, Some(err.to_string())),
                false,
            )));
        }
    };

    if target_halted(ctx) {
        return Ok(Flow::Stop(halt_end(ctx)));
    }

    #[cfg(test)]
    invoke_after_prepare_hook(root_path, rel);

    let expected_new_hash = payload.expected_hash();
    let actual_source_hash = payload.source_hash();

    // 変換後の内容がすでにディスクと完全一致していれば、ディスク書込を省いて DB のみ更新する（mtime 保護）。
    // ただし変換中に外部変更・消失・シンボリックリンク差し替え・ルート変更・並行取り込みが起きていないか直前再検証する。
    if let Some((disk_hash, stat)) = pre_disk
        && disk_hash == expected_new_hash
    {
        drop(payload);
        if !verify_root_identity(root_path, root_id) {
            return Err(CoreError::Conflict(
                "再同期中にプロジェクトルートが変更されたか切断されました".into(),
            ));
        }
        let Some(parent) = parent_opt.as_ref() else {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedMissing,
                    Some("変換中に親ディレクトリが消失したためスキップしました".into()),
                ),
                false,
            )));
        };
        let now_disk = match open_target_nofollow(parent, file_name) {
            TargetOpen::Opened(_f, now_meta) => {
                if !stat.matches_identity(&now_meta) {
                    return Ok(Flow::Go((
                        detail(
                            rel,
                            SyncTargetOutcome::SkippedConflict,
                            Some("変換中に対象ファイルが外部変更されたためスキップしました".into()),
                        ),
                        false,
                    )));
                }
                ((now_meta.dev(), now_meta.ino()), now_meta.len())
            }
            TargetOpen::Missing => {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::SkippedMissing,
                        Some("変換中に対象ファイルが消失したためスキップしました".into()),
                    ),
                    false,
                )));
            }
            TargetOpen::SymlinkRejected => {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some("シンボリックリンクは上書きできません（SymlinkRejected）".into()),
                    ),
                    false,
                )));
            }
            TargetOpen::DirectoryRejected => {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some("ディレクトリは上書きできません".into()),
                    ),
                    false,
                )));
            }
            TargetOpen::NonRegularRejected => {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some("通常ファイル以外は上書きできません".into()),
                    ),
                    false,
                )));
            }
            TargetOpen::Unreadable(err) => {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some(format!("変換後に対象ファイルを読めませんでした: {err}")),
                    ),
                    false,
                )));
            }
        };
        if batch_guard.matches_target(
            db,
            rel,
            link.item_id,
            Some(now_disk),
            Some(stat.size),
            true,
        )? {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedOriginalSource,
                    Some("取り込み元ファイルは再同期で上書きできません（元ファイル保護）".into()),
                ),
                false,
            )));
        }
        let (cp_json, cp_prog, cp_msg) = preview_applied_checkpoint(state, rel)?;
        let size = i64::try_from(stat.size).unwrap_or(i64::MAX);
        let mtime = stat.mtime_ns;
        let now = now_ms();
        let exp_root = input.expected_root.clone();
        let rel_owned = link.rel_path.clone();
        let dest_ext = link.dest_ext.clone();
        let lid = link.id;
        let item_id = link.item_id;
        let ownership = link.ownership;
        let prev_h = link.expected_dest_hash;
        let exp_upd = link.updated_at;
        let jid = ctx.id();
        let committed = db.write(move |tx| {
            commit_synced_link_tx(
                tx,
                &CommitSyncLink {
                    project_id: pid,
                    expected_root: &exp_root,
                    expected_created_at: exp_created,
                    link_id: lid,
                    rel_path: &rel_owned,
                    item_id,
                    ownership,
                    dest_ext: &dest_ext,
                    prev_expected_dest_hash: &prev_h,
                    expected_updated_at: Some(exp_upd),
                    new_expected_dest_hash: &expected_new_hash,
                    new_source_hash: &actual_source_hash,
                    disk_meta: Some((size, mtime)),
                    intent_id: None,
                    job_id: Some(jid),
                    checkpoint: Some((jid, &cp_json, cp_prog, &cp_msg)),
                    now,
                },
            )
        })?;
        if !committed {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some("同期リンクの状態が変化したため DB を更新できませんでした".into()),
                ),
                false,
            )));
        }
        return Ok(Flow::Go((
            detail(rel, SyncTargetOutcome::Applied, None),
            true,
        )));
    }

    // 5. CreateMissing で親ディレクトリが欠落している場合のみ、prepare_payload 成功＆Control 確認後に mkdirat を実行
    let parent = match parent_opt.take() {
        Some(dir) => dir,
        None => match open_parent_dir_nofollow(root_fd, &parent_segs, true) {
            ParentOpen::Opened(dir) => dir,
            ParentOpen::SymlinkRejected => {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some(
                            "親ディレクトリにシンボリックリンクを検出しました（SymlinkRejected）"
                                .into(),
                        ),
                    ),
                    false,
                )));
            }
            ParentOpen::NotDirectory => {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some("親パスにディレクトリ以外が存在します".into()),
                    ),
                    false,
                )));
            }
            ParentOpen::Missing | ParentOpen::Io(_) => {
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::Failed,
                        Some("欠落した親ディレクトリを作成できませんでした".into()),
                    ),
                    false,
                )));
            }
        },
    };

    // 6. 一時ファイル作成前に 'staging' インテントを INSERT（既存未解決インテントがあれば上書きせず拒否し旧 .part 孤立を防ぐ）
    let temp_name = next_sync_temp_name();
    debug_assert!(is_valid_sync_temp_name(&temp_name));
    let stage_now = now_ms();
    let exp_root_s = input.expected_root.clone();
    let rel_s = link.rel_path.clone();
    let temp_s = temp_name.clone();
    let lid = link.id;
    let item_id = link.item_id;
    let ownership = link.ownership;
    let prev_h = link.expected_dest_hash;
    let exp_upd = link.updated_at;
    let jid = ctx.id();

    enum StageInsert {
        Inserted(i64),
        LinkChanged,
        ExistingIntent,
    }

    let stage_res = db.write(move |tx| {
        if !project_alive(tx, pid, &exp_root_s, exp_created)? {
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
                    AND ownership = ?5
                    AND expected_dest_hash = ?6
                    AND updated_at = ?7",
            )?
            .query_row(
                params![
                    lid,
                    pid,
                    &rel_s,
                    item_id,
                    ownership.as_str(),
                    &prev_h[..],
                    exp_upd
                ],
                |r| r.get(0),
            )
            .optional()?;
        if still_owned.is_none() {
            return Ok(StageInsert::LinkChanged);
        }
        let inserted = tx
            .prepare_cached(
                "INSERT INTO project_sync_intents
                   (project_id, link_id, rel_path, expected_root, item_id, phase, job_id,
                    prev_expected_dest_hash, new_expected_dest_hash, new_source_hash, temp_name, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'staging', ?6, ?7, NULL, NULL, ?8, ?9)
                 ON CONFLICT(project_id, rel_path) DO NOTHING",
            )?
            .execute(params![
                pid,
                lid,
                &rel_s,
                &exp_root_s,
                item_id,
                jid,
                &prev_h[..],
                &temp_s,
                stage_now,
            ])?;
        if inserted == 0 {
            return Ok(StageInsert::ExistingIntent);
        }
        Ok(StageInsert::Inserted(tx.last_insert_rowid()))
    })?;

    let intent_id = match stage_res {
        StageInsert::Inserted(id) => id,
        StageInsert::LinkChanged => {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some("同期リンクが変更または解除されたためスキップしました".into()),
                ),
                false,
            )));
        }
        StageInsert::ExistingIntent => {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some("このパスには未解決の再同期インテントが残っているため中止しました".into()),
                ),
                false,
            )));
        }
    };

    // 7. 同一親ディレクトリ内に 0o600 で .kura-sync-*.part を作成・書込・権限引き継ぎ・sync_all
    let (mut temp_file, mut temp_guard) = match create_temp_at(&parent, &temp_name) {
        Ok(pair) => pair,
        Err(err) => {
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some(format!("一時ファイルを作成できませんでした: {err}")),
                ),
                false,
            )));
        }
    };

    let halt = || target_halted(ctx);
    let written_hash = match stream_copy_and_hash(payload.source_path(), &mut temp_file, &halt) {
        Ok(Some((h, _bytes))) => h,
        Ok(None) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Stop(halt_end(ctx)));
        }
        Err(err) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(rel, SyncTargetOutcome::Failed, Some(err.to_string())),
                false,
            )));
        }
    };
    drop(payload);

    if written_hash != expected_new_hash {
        drop(temp_file);
        drop(temp_guard);
        let _ = db.write(move |tx| delete_intent(tx, intent_id));
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::Failed,
                Some("書き出し元ファイルのハッシュがライブラリの記録と一致しません".into()),
            ),
            false,
        )));
    }

    // 既存ファイルの権限（mode & 0o777）または新規作成権限（0o644 & ~umask）を fchmod で設定してから sync_all
    let target_mode = match pre_disk {
        Some((_, stat)) => stat.mode,
        None => default_create_mode(&ctx.library().layout().staging_dir()),
    };
    if let Err(err) = fchmod_file(&temp_file, target_mode).and_then(|()| temp_file.sync_all()) {
        drop(temp_file);
        drop(temp_guard);
        let _ = db.write(move |tx| delete_intent(tx, intent_id));
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::Failed,
                Some(format!(
                    "一時ファイルの権限設定または同期に失敗しました: {err}"
                )),
            ),
            false,
        )));
    }
    let temp_id = match temp_file.metadata() {
        Ok(m) => (m.dev(), m.ino()),
        Err(err) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some(format!("一時ファイルの属性を確認できませんでした: {err}")),
                ),
                false,
            )));
        }
    };

    // 8. インテントを 'staging' → 'committing' へ昇格（new_expected_dest_hash / new_source_hash を永続化）
    let promoted = promote_staging_intent_to_committing(
        db,
        intent_id,
        pid,
        &input.expected_root,
        exp_created,
        lid,
        &link.rel_path,
        item_id,
        ownership,
        prev_h,
        exp_upd,
        written_hash,
        actual_source_hash,
    );

    match promoted {
        Ok(PromoteOutcome::Promoted) => {}
        Ok(PromoteOutcome::ProjectGone) => {
            drop(temp_file);
            drop(temp_guard);
            return Err(CoreError::Conflict(
                "プロジェクトの場所が変更されたか削除されたため再同期を中止しました".into(),
            ));
        }
        Ok(PromoteOutcome::LinkChanged) => {
            drop(temp_file);
            drop(temp_guard);
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some("同期リンクが変更または解除されたためスキップしました".into()),
                ),
                false,
            )));
        }
        Err(err) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Err(err);
        }
    }

    // 9. インテント確定後・置換直前の最終再検証（TOCTOU 縮小：ルート・一時ファイル (dev,ino)・対象ファイル stat・取り込み元）
    if !verify_root_identity(root_path, root_id) {
        drop(temp_file);
        drop(temp_guard);
        let _ = db.write(move |tx| delete_intent(tx, intent_id));
        return Err(CoreError::Conflict(
            "再同期中にプロジェクトルートが変更されたか切断されました".into(),
        ));
    }

    match open_target_nofollow(&parent, &temp_name) {
        TargetOpen::Opened(_f, tmeta) if (tmeta.dev(), tmeta.ino()) == temp_id => {}
        _ => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some(
                        "一時ファイルの実体（dev/ino）が置換直前に変化したため中止しました".into(),
                    ),
                ),
                false,
            )));
        }
    }

    let final_target_disk = match (&pre_disk, open_target_nofollow(&parent, file_name)) {
        (Some((_, pre_stat)), TargetOpen::Opened(_f, now_meta)) => {
            if !pre_stat.matches_identity(&now_meta) {
                drop(temp_file);
                drop(temp_guard);
                let _ = db.write(move |tx| delete_intent(tx, intent_id));
                return Ok(Flow::Go((
                    detail(
                        rel,
                        SyncTargetOutcome::SkippedConflict,
                        Some("置換直前に対象ファイルが変更されたためスキップしました".into()),
                    ),
                    false,
                )));
            }
            Some(((now_meta.dev(), now_meta.ino()), now_meta.len()))
        }
        (Some(_), TargetOpen::Missing) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedMissing,
                    Some("置換直前に対象ファイルが消失したためスキップしました".into()),
                ),
                false,
            )));
        }
        (None, TargetOpen::Missing) => None,
        (None, TargetOpen::Opened(_, _)) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some(
                        "再作成直前に同名ファイルが作成されたため上書きせずスキップしました".into(),
                    ),
                ),
                false,
            )));
        }
        (_, TargetOpen::SymlinkRejected) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some("シンボリックリンクは上書きできません（SymlinkRejected）".into()),
                ),
                false,
            )));
        }
        (_, TargetOpen::DirectoryRejected) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some("ディレクトリは上書きできません".into()),
                ),
                false,
            )));
        }
        (_, TargetOpen::NonRegularRejected) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some("通常ファイル以外は上書きできません".into()),
                ),
                false,
            )));
        }
        (_, TargetOpen::Unreadable(err)) => {
            drop(temp_file);
            drop(temp_guard);
            let _ = db.write(move |tx| delete_intent(tx, intent_id));
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::Failed,
                    Some(format!("置換直前に対象ファイルを読めませんでした: {err}")),
                ),
                false,
            )));
        }
    };

    // 段階 ③ 取り込み元保護の直前再照合（バッチ再利用ガード＋絞り込み候補のみ fresh stat）
    if batch_guard.matches_target(
        db,
        rel,
        link.item_id,
        final_target_disk,
        pre_disk.map(|(_, s)| s.size),
        true,
    )? {
        drop(temp_file);
        drop(temp_guard);
        let _ = db.write(move |tx| delete_intent(tx, intent_id));
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::SkippedOriginalSource,
                Some("取り込み元ファイルは再同期で上書きできません（元ファイル保護）".into()),
            ),
            false,
        )));
    }

    // 10. ポリシー別の原子コミット（ExpectedHash は renameat、CreateMissing は非置換 create_excl_at）
    let commit_fs = if expected_disk_hash.is_some() {
        rename_at(&parent, &temp_name, file_name)
    } else {
        create_excl_at(&parent, &temp_name, file_name)
    };
    if let Err(err) = commit_fs {
        drop(temp_file);
        drop(temp_guard);
        let _ = db.write(move |tx| delete_intent(tx, intent_id));
        if expected_disk_hash.is_none() && err.kind() == std::io::ErrorKind::AlreadyExists {
            return Ok(Flow::Go((
                detail(
                    rel,
                    SyncTargetOutcome::SkippedConflict,
                    Some(
                        "再作成中に同名ファイルが既に作成されていたため上書きせずスキップしました"
                            .into(),
                    ),
                ),
                false,
            )));
        }
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::Failed,
                Some(format!("ファイルの原子置換に失敗しました: {err}")),
            ),
            false,
        )));
    }
    temp_guard.disarm();
    drop(temp_file);
    fsync_dir_best_effort(&parent);

    // 11. 新ファイルのサイズ・更新時刻を読み取り、単一トランザクションで link / project_files / export_files 更新＋
    //     インテント削除＋ジョブカーソル永続化を原子確定する
    let disk_meta = match open_target_nofollow(&parent, file_name) {
        TargetOpen::Opened(_f, meta) => Some((
            i64::try_from(meta.len()).unwrap_or(i64::MAX),
            mtime_ns(&meta),
        )),
        _ => None,
    };
    let (cp_json, cp_prog, cp_msg) = preview_applied_checkpoint(state, rel)?;
    let commit_now = now_ms();
    let exp_root_c = input.expected_root.clone();
    let rel_c = link.rel_path.clone();
    let dest_ext = link.dest_ext.clone();
    let committed = db.write(move |tx| {
        commit_synced_link_tx(
            tx,
            &CommitSyncLink {
                project_id: pid,
                expected_root: &exp_root_c,
                expected_created_at: exp_created,
                link_id: lid,
                rel_path: &rel_c,
                item_id,
                ownership,
                dest_ext: &dest_ext,
                prev_expected_dest_hash: &prev_h,
                expected_updated_at: Some(exp_upd),
                new_expected_dest_hash: &written_hash,
                new_source_hash: &actual_source_hash,
                disk_meta,
                intent_id: Some(intent_id),
                job_id: Some(jid),
                checkpoint: Some((jid, &cp_json, cp_prog, &cp_msg)),
                now: commit_now,
            },
        )
    })?;

    if !committed {
        return Ok(Flow::Go((
            detail(
                rel,
                SyncTargetOutcome::Failed,
                Some(
                    "ファイル置換後に同期リンクの状態が変化していたため DB を確定できませんでした"
                        .into(),
                ),
            ),
            false,
        )));
    }

    Ok(Flow::Go((
        detail(rel, SyncTargetOutcome::Applied, None),
        true,
    )))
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
    if state.skipped_original_source > 0 {
        extras.push(format!(
            "取り込み元保護スキップ {}",
            state.skipped_original_source
        ));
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

    // 起動時に外付けボリューム未接続・サイズ超過等で保留されていたインテントがあれば先に復旧する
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
                "プロジェクトのフォルダまたは祖先にシンボリックリンクが含まれるため再同期できません"
                    .into(),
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

    let mut batch_guard = BatchImportSourceGuard::load(db, Path::new(&input.expected_root))?;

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
        let step = apply_one_target(
            ctx,
            engine,
            &root_fd,
            root_id,
            &input,
            target,
            &state,
            &mut batch_guard,
        );
        match step {
            Err(err) => {
                // 途中エラー時も適用済みの件数・詳細を失わないようベストエフォートで永続化する
                let _ = save_sync_partial(ctx, &state);
                return Err(err);
            }
            Ok(Flow::Stop(JobEnd::Canceled { .. })) => {
                return Ok(JobEnd::Canceled {
                    result_json: Some(serde_json::to_string(&state)?),
                });
            }
            Ok(Flow::Stop(end)) => {
                save_sync_partial(ctx, &state)?;
                return Ok(end);
            }
            Ok(Flow::Go((d, already_checkpointed))) => {
                if let Some(reason) = &d.reason {
                    ctx.log(&format!("{} ({:?}): {reason}", d.rel_path, d.outcome));
                }
                state.record(d);
                cursor = state.cursor as usize;
                if !already_checkpointed {
                    save_sync_partial(ctx, &state)?;
                }
                ctx.progress(
                    cursor as f64 / total.max(1) as f64,
                    &format!("再同期中: {cursor} / {total} 件"),
                );
            }
        }
    }

    let message = format_summary_message(&state);
    Ok(JobEnd::Done {
        result_json: serde_json::to_string(&state)?,
        message: Some(message),
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::edit::services::fake::FakeEngineFactory;
    use crate::export::names::NameRule;
    use crate::export::{ExportHandler, ExportInput, ExportOptions, FormatTarget};
    use crate::jobs::{EventSink, JobHandler, JobState};
    use crate::library::{LibrarySession, Services, hex};
    use crate::media::fake::FakeBackend;
    use crate::project::scan::{ProjectHandler, ScanResult};
    use crate::project::sync_status::{
        ExportLinkInput, SyncDriftState, adopt_sync_link_db, project_sync_status_db,
        unlink_sync_link, upsert_export_sync_link,
    };
    use crate::project::{Engine, add as add_project, queue_scan, relocate as relocate_project};

    const WAIT: Duration = Duration::from_secs(30);

    struct SyncEnv {
        dir: tempfile::TempDir,
        library: Arc<Library>,
        jobs: JobManager,
    }

    impl SyncEnv {
        fn new(with_engine: bool) -> Self {
            Self::new_with_start(with_engine, true)
        }

        fn new_with_start(with_engine: bool, start: bool) -> Self {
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
                vec![
                    (
                        JobKind::Project,
                        Arc::new(ProjectHandler::new(engine.clone())) as Arc<dyn JobHandler>,
                    ),
                    (
                        JobKind::Export,
                        Arc::new(ExportHandler::new(engine)) as Arc<dyn JobHandler>,
                    ),
                ],
                sink,
            )
            .unwrap();
            if start {
                jobs.start().unwrap();
            }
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
            self.insert_item_with_orig(title, ext, body, None)
        }

        fn insert_item_with_orig(
            &self,
            title: &str,
            ext: &str,
            body: &[u8],
            original_path: Option<&Path>,
        ) -> (i64, [u8; 32]) {
            let hash = *blake3::hash(body).as_bytes();
            let blob_path = self.library.layout().content_path(&hash, ext);
            std::fs::create_dir_all(blob_path.parent().unwrap()).unwrap();
            std::fs::write(&blob_path, body).unwrap();
            let ext_s = ext.to_string();
            let title_s = title.to_string();
            let orig = format!("{title}.{ext}");
            let orig_path = original_path.map(|p| p.to_str().unwrap().to_string());
            let len = body.len() as i64;
            let id = self
                .library
                .db()
                .write(move |tx| {
                    tx.execute(
                        "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, original_path, imported_at, updated_at)
                         VALUES (?1, ?2, 'image', ?3, ?4, ?5, ?6, 10, 10)",
                        params![&hash[..], ext_s, len, title_s, orig, orig_path],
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
        ) -> (i64, i64) {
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
            let rel = rel_path.to_string();
            self.library
                .db()
                .write(move |tx| {
                    assert!(upsert_export_sync_link(tx, &input, 50)?);
                    let (id, updated_at): (i64, i64) = tx.query_row(
                        "SELECT id, updated_at FROM project_sync_links WHERE project_id = ?1 AND rel_path = ?2",
                        params![project_id, rel],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    Ok((id, updated_at))
                })
                .unwrap()
        }

        fn target_expected(
            &self,
            project_id: i64,
            rel_path: &str,
            expected_disk_hash: &[u8; 32],
        ) -> SyncApplyTarget {
            let rel = rel_path.to_string();
            let (id, item_id, updated_at): (i64, i64, i64) = self
                .library
                .db()
                .read(move |c| {
                    Ok(c.query_row(
                        "SELECT id, item_id, updated_at FROM project_sync_links WHERE project_id = ?1 AND rel_path = ?2",
                        params![project_id, rel],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?)
                })
                .unwrap();
            SyncApplyTarget {
                rel_path: rel_path.into(),
                expected_link_id: id,
                expected_item_id: item_id,
                expected_link_updated_at: updated_at,
                policy: SyncTargetPolicy::ExpectedHash {
                    expected_disk_hash: hex(expected_disk_hash),
                },
            }
        }

        fn target_create_missing(&self, project_id: i64, rel_path: &str) -> SyncApplyTarget {
            let rel = rel_path.to_string();
            let (id, item_id, updated_at): (i64, i64, i64) = self
                .library
                .db()
                .read(move |c| {
                    Ok(c.query_row(
                        "SELECT id, item_id, updated_at FROM project_sync_links WHERE project_id = ?1 AND rel_path = ?2",
                        params![project_id, rel],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?)
                })
                .unwrap();
            SyncApplyTarget {
                rel_path: rel_path.into(),
                expected_link_id: id,
                expected_item_id: item_id,
                expected_link_updated_at: updated_at,
                policy: SyncTargetPolicy::CreateMissing,
            }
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
        assert_eq!(
            st_before.links[0].disk_hash.as_deref(),
            Some(hex(&h_v1).as_str())
        );

        let res = env.run_apply(
            pid,
            vec![env.target_expected(pid, "sprites/hero.png", &h_v1)],
        );
        assert_eq!(res.applied, 1);
        assert_eq!(res.failed, 0);
        assert_eq!(
            std::fs::read(root.join("sprites/hero.png")).unwrap(),
            b"hero-v2-updated"
        );

        // サイドカー（.meta / .import / .uid）は内容・inode・mtime が 100% 無傷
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

        // 一時ファイル残留ゼロ＆project_sync_intents クリア済み＆export_files も v2 へ同期済み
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

        let export_key = root.join("sprites/hero.png").to_str().unwrap().to_string();
        let exported_hash: Vec<u8> = env
            .library
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT hash FROM export_files WHERE path = ?1",
                    [export_key],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(exported_hash, h_v2);

        let st_after = project_sync_status_db(env.library.db(), pid).unwrap();
        assert_eq!(st_after.summary.up_to_date, 1);
        assert_eq!(st_after.summary.outdated_copy, 0);
    }

    #[test]
    fn outdated_convert_reconverts_preserving_dest_ext_and_syncs_export_files() {
        let env = SyncEnv::new(true);
        let (pid, root, created) = env.make_project("unity");
        let png_v1 = make_png([255, 0, 0, 255]);
        let png_v2 = make_png([0, 255, 0, 255]);
        let (item_id, h_v1) = env.insert_item("boss", "png", &png_v1);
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
        let h_v2 = env.update_item(item_id, "png", &png_v2);

        let st_before = project_sync_status_db(env.library.db(), pid).unwrap();
        assert_eq!(st_before.summary.outdated_convert, 1);

        let res = env.run_apply(
            pid,
            vec![env.target_expected(pid, "Assets/boss.webp", &old_webp_hash)],
        );
        assert_eq!(res.applied, 1, "{res:?}");
        assert_eq!(res.failed, 0);
        let out_bytes = std::fs::read(root.join("Assets/boss.webp")).unwrap();
        assert!(out_bytes.starts_with(b"RIFF"), "WebP 形式で書き出される");
        let out_hash = *blake3::hash(&out_bytes).as_bytes();
        assert_eq!(
            std::fs::read(root.join("Assets/boss.webp.meta")).unwrap(),
            b"guid: boss-meta\n"
        );

        // item_outputs.source_hash と project_sync_links.source_hash_at_sync が実際の描画元（h_v2）と一致
        let (link_src, output_src): (Vec<u8>, Vec<u8>) = env
            .library
            .db()
            .read(move |c| {
                let ls: Vec<u8> = c.query_row(
                    "SELECT source_hash_at_sync FROM project_sync_links WHERE project_id = ?1 AND rel_path = 'Assets/boss.webp'",
                    [pid],
                    |r| r.get(0),
                )?;
                let os: Vec<u8> = c.query_row(
                    "SELECT source_hash FROM item_outputs WHERE hash = ?1 AND item_id = ?2",
                    params![&out_hash[..], item_id],
                    |r| r.get(0),
                )?;
                Ok((ls, os))
            })
            .unwrap();
        assert_eq!(link_src, h_v2);
        assert_eq!(output_src, h_v2);

        // export_files が同期されているため、その後の通常書き出し（別内容 v3）でも番号付き重複（boss-2.webp）を作らず上書きできる
        let png_v3 = make_png([0, 128, 255, 255]);
        env.update_item(item_id, "png", &png_v3);
        let export_input = ExportInput {
            dest: root.join("Assets"),
            entries: vec![item_id],
            options: ExportOptions {
                name: NameRule::default(),
                image: FormatTarget::To {
                    format: "webp".into(),
                },
                audio: FormatTarget::Original,
                manifest: false,
                project: Some(pid),
            },
        };
        let export_id = crate::export::start_export(&env.jobs, &export_input).unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        assert_eq!(env.jobs.get(export_id).unwrap().state, JobState::Done);
        assert!(!root.join("Assets/boss-2.webp").exists());
        assert!(!root.join("Assets/boss (2).webp").exists());

        // convert_settings の形式と dest_ext が食い違うリンクは厳格に拒否される
        let png_v4 = make_png([0, 0, 255, 255]);
        let png_v5 = make_png([255, 255, 0, 255]);
        let (item_bad, h_bad) = env.insert_item("Bad", "png", &png_v4);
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
        env.update_item(item_bad, "png", &png_v5);
        let res_bad = env.run_apply(
            pid,
            vec![env.target_expected(pid, "Assets/bad.png", &h_orig)],
        );
        assert_eq!(res_bad.failed, 1);
        assert_eq!(std::fs::read(root.join("Assets/bad.png")).unwrap(), b"orig");
    }

    #[test]
    fn unowned_target_is_strictly_rejected_and_disk_untouched() {
        let env = SyncEnv::new(false);
        let (pid, root, _created) = env.make_project("godot");
        let (item_id, h) = env.insert_item("Imported", "png", b"kura-v2");
        write_rel(&root, "sprites/source.png", b"original-source-file");

        let err = queue_sync_apply(
            env.library.db(),
            &env.jobs,
            pid,
            vec![SyncApplyTarget {
                rel_path: "sprites/source.png".into(),
                expected_link_id: 999,
                expected_item_id: item_id,
                expected_link_updated_at: 1,
                policy: SyncTargetPolicy::ExpectedHash {
                    expected_disk_hash: hex(&h),
                },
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
    fn original_path_import_source_is_blocked_at_adopt_queue_and_apply_including_aliases() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot");
        write_rel(&root, "sprites/orig_direct.png", b"orig-direct-v1");
        write_rel(&root, "sprites/orig_hardlink.png", b"orig-hardlink-v1");
        write_rel(&root, "sprites/orig_late.png", b"orig-late-v1");

        // ハードリンク別名（別ディレクトリから同じ inode を指す original_path）
        let alias_dir = env.dir.path().join("external_import_dir");
        std::fs::create_dir_all(&alias_dir).unwrap();
        let hardlink_alias = alias_dir.join("imported_alias_name.png");
        std::fs::hard_link(root.join("sprites/orig_hardlink.png"), &hardlink_alias).unwrap();

        let (item_direct, h_direct) = env.insert_item_with_orig(
            "Direct",
            "png",
            b"orig-direct-v1",
            Some(&root.join("sprites/orig_direct.png")),
        );
        let (item_alias, h_alias) =
            env.insert_item_with_orig("Alias", "png", b"orig-hardlink-v1", Some(&hardlink_alias));
        let (item_late, h_late) = env.insert_item("Late", "png", b"orig-late-v1");

        // Scan して project_files に載せ、project_sync_status の is_import_source を確認
        let scan_id = queue_scan(&env.jobs).unwrap().unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        assert_eq!(env.jobs.get(scan_id).unwrap().state, JobState::Done);

        let st = project_sync_status_db(env.library.db(), pid).unwrap();
        let direct_m = st
            .unowned_matches
            .iter()
            .find(|m| m.rel_path == "sprites/orig_direct.png")
            .unwrap();
        let alias_m = st
            .unowned_matches
            .iter()
            .find(|m| m.rel_path == "sprites/orig_hardlink.png")
            .unwrap();
        let late_m = st
            .unowned_matches
            .iter()
            .find(|m| m.rel_path == "sprites/orig_late.png")
            .unwrap();
        assert!(direct_m.is_import_source, "直接パス一致が検出される");
        assert!(
            alias_m.is_import_source,
            "ハードリンク (dev, ino) 一致が検出される"
        );
        assert!(!late_m.is_import_source);

        // 段階 ①：adopt_sync_link が直接パス・ハードリンク別名の双方を Conflict で拒否
        assert!(matches!(
            adopt_sync_link_db(
                env.library.db(),
                pid,
                "sprites/orig_direct.png",
                item_direct
            ),
            Err(CoreError::Conflict(_))
        ));
        assert!(matches!(
            adopt_sync_link_db(
                env.library.db(),
                pid,
                "sprites/orig_hardlink.png",
                item_alias
            ),
            Err(CoreError::Conflict(_))
        ));

        // 段階 ②：万一所有リンクが存在しても queue_sync_apply が直接パス・別名の双方を Conflict で拒否
        env.link(
            pid,
            &root,
            created,
            "sprites/orig_direct.png",
            item_direct,
            h_direct,
            "png",
            None,
            h_direct,
        );
        env.link(
            pid,
            &root,
            created,
            "sprites/orig_hardlink.png",
            item_alias,
            h_alias,
            "png",
            None,
            h_alias,
        );
        assert!(matches!(
            queue_sync_apply(
                env.library.db(),
                &env.jobs,
                pid,
                vec![env.target_expected(pid, "sprites/orig_direct.png", &h_direct)]
            ),
            Err(CoreError::Conflict(_))
        ));
        assert!(matches!(
            queue_sync_apply(
                env.library.db(),
                &env.jobs,
                pid,
                vec![env.target_expected(pid, "sprites/orig_hardlink.png", &h_alias)]
            ),
            Err(CoreError::Conflict(_))
        ));

        // 段階 ③：キュー投入後に別アイテムが original_path を登録しても apply_one_target が SkippedOriginalSource で保護
        let env_stopped = SyncEnv::new_with_start(false, false);
        let (pid2, root2, created2) = env_stopped.make_project("godot2");
        write_rel(&root2, "sprites/late.png", b"late-v1");
        let (item2, h2_v1) = env_stopped.insert_item("Late2", "png", b"late-v1");
        env_stopped.link(
            pid2,
            &root2,
            created2,
            "sprites/late.png",
            item2,
            h2_v1,
            "png",
            None,
            h2_v1,
        );
        env_stopped.update_item(item2, "png", b"late-v2-overwrite");
        let queued = queue_sync_apply(
            env_stopped.library.db(),
            &env_stopped.jobs,
            pid2,
            vec![env_stopped.target_expected(pid2, "sprites/late.png", &h2_v1)],
        )
        .unwrap();
        // キュー待機中にこのファイルを指す original_path が登録される
        env_stopped.insert_item_with_orig(
            "ConcurrentImport",
            "png",
            b"other-body",
            Some(&root2.join("sprites/late.png")),
        );
        env_stopped.jobs.start().unwrap();
        assert!(env_stopped.jobs.wait_idle(WAIT));
        let rec = env_stopped.jobs.get(queued.job_id).unwrap();
        assert_eq!(rec.state, JobState::Done);
        let summary: SyncApplyResult =
            serde_json::from_str(rec.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(summary.applied, 0);
        assert_eq!(summary.skipped_original_source, 1, "{summary:?}");
        assert_eq!(
            std::fs::read(root2.join("sprites/late.png")).unwrap(),
            b"late-v1",
            "取り込み元ファイルは一切上書きされない"
        );
        let _ = (item_late, h_late);
    }

    #[test]
    fn root_ancestor_symlink_is_strictly_rejected_from_slash() {
        let env = SyncEnv::new(false);
        let real_base = std::fs::canonicalize(env.dir.path()).unwrap();
        let real_parent = real_base.join("real_parent");
        let real_proj = real_parent.join("game");
        std::fs::create_dir_all(real_proj.join("sprites")).unwrap();
        std::fs::write(real_proj.join("sprites/hero.png"), b"v1").unwrap();

        let sym_parent = real_base.join("sym_parent");
        std::os::unix::fs::symlink(&real_parent, &sym_parent).unwrap();
        let aliased_root = sym_parent.join("game");

        // 直接 open_pinned_root は祖先シンボリックリンクを検出して SymlinkRejected を返す
        assert!(matches!(
            open_pinned_root(&aliased_root),
            PinnedRoot::SymlinkRejected
        ));

        // 登録済みプロジェクトの祖先が後からシンボリックリンクに差し替わった場合も SyncApply が失敗しディスク無傷
        let aliased_str = aliased_root.to_str().unwrap().to_string();
        let pid = env
            .library
            .db()
            .write(move |tx| add_project(tx, &aliased_str, Engine::Godot, Some("SymGame"), 100))
            .unwrap();
        let (item_id, h_v1) = env.insert_item("Hero", "png", b"v1");
        env.link(
            pid,
            &aliased_root,
            100,
            "sprites/hero.png",
            item_id,
            h_v1,
            "png",
            None,
            h_v1,
        );
        env.update_item(item_id, "png", b"v2-should-not-write");

        let queued = queue_sync_apply(
            env.library.db(),
            &env.jobs,
            pid,
            vec![env.target_expected(pid, "sprites/hero.png", &h_v1)],
        )
        .unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let rec = env.jobs.get(queued.job_id).unwrap();
        assert_eq!(rec.state, JobState::Failed);
        assert_eq!(
            std::fs::read(real_proj.join("sprites/hero.png")).unwrap(),
            b"v1"
        );
    }

    #[test]
    fn create_missing_and_expected_hash_policies_prevent_stale_overwrites() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot");
        let (item_conf, h_conf_v1) = env.insert_item("Tile", "png", b"tile-v1");
        let (item_miss, h_miss_v1) = env.insert_item("Prop", "png", b"prop-v1");
        let (item_race, h_race_v1) = env.insert_item("Race", "png", b"race-v1");
        write_rel(&root, "sprites/tile.png", b"externally-edited-v1");
        let h_ext_v1 = *blake3::hash(b"externally-edited-v1").as_bytes();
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
        env.link(
            pid,
            &root,
            created,
            "sprites/race.png",
            item_race,
            h_race_v1,
            "png",
            None,
            h_race_v1,
        );
        env.update_item(item_conf, "png", b"tile-v2-from-kura");
        env.update_item(item_miss, "png", b"prop-v2-from-kura");
        env.update_item(item_race, "png", b"race-v2-from-kura");

        // 1. ExpectedHash(expected_dest_hash) は外部変更を SkippedConflict、消失を SkippedMissing でスキップ
        let res_safe = env.run_apply(
            pid,
            vec![
                env.target_expected(pid, "sprites/tile.png", &h_conf_v1),
                env.target_expected(pid, "nested/sub/prop.png", &h_miss_v1),
            ],
        );
        assert_eq!(res_safe.applied, 0);
        assert_eq!(res_safe.skipped_conflict, 1);
        assert_eq!(res_safe.skipped_missing, 1);
        assert_eq!(
            std::fs::read(root.join("sprites/tile.png")).unwrap(),
            b"externally-edited-v1"
        );
        assert!(!root.join("nested").exists());

        // 2. 確認済みハッシュと異なるさらなる外部変更（v1→v2）が入った場合は ExpectedHash(h_ext_v1) でも拒否！
        write_rel(&root, "sprites/tile.png", b"externally-edited-v2");
        let h_ext_v2 = *blake3::hash(b"externally-edited-v2").as_bytes();
        let res_stale_conf = env.run_apply(
            pid,
            vec![env.target_expected(pid, "sprites/tile.png", &h_ext_v1)],
        );
        assert_eq!(res_stale_conf.applied, 0);
        assert_eq!(res_stale_conf.skipped_conflict, 1);
        assert_eq!(
            std::fs::read(root.join("sprites/tile.png")).unwrap(),
            b"externally-edited-v2"
        );

        // 3. CreateMissing は実行時に後発ファイルが存在すれば絶対に上書きせず SkippedConflict！
        write_rel(&root, "sprites/race.png", b"newly-created-by-user");
        let res_race = env.run_apply(
            pid,
            vec![env.target_create_missing(pid, "sprites/race.png")],
        );
        assert_eq!(res_race.applied, 0);
        assert_eq!(res_race.skipped_conflict, 1);
        assert_eq!(
            std::fs::read(root.join("sprites/race.png")).unwrap(),
            b"newly-created-by-user"
        );

        // 4. 確認済み最新ハッシュでの ExpectedHash 上書き ＆ 真に欠落しているパスの CreateMissing 再作成は成功
        let res_ok = env.run_apply(
            pid,
            vec![
                env.target_expected(pid, "sprites/tile.png", &h_ext_v2),
                env.target_create_missing(pid, "nested/sub/prop.png"),
            ],
        );
        assert_eq!(res_ok.applied, 2, "{res_ok:?}");
        assert_eq!(
            std::fs::read(root.join("sprites/tile.png")).unwrap(),
            b"tile-v2-from-kura"
        );
        assert_eq!(
            std::fs::read(root.join("nested/sub/prop.png")).unwrap(),
            b"prop-v2-from-kura"
        );
    }

    #[test]
    fn queued_link_replacement_is_rejected_and_active_intent_blocks_unlink() {
        let env = SyncEnv::new_with_start(false, false);
        let (pid, root, created) = env.make_project("godot");
        let (item_a, h_a) = env.insert_item("A", "png", b"item-a-v1");
        let (item_b, h_b) = env.insert_item("B", "png", b"item-b-v1");
        write_rel(&root, "sprites/shared.png", b"item-a-v1");
        env.link(
            pid,
            &root,
            created,
            "sprites/shared.png",
            item_a,
            h_a,
            "png",
            None,
            h_a,
        );
        env.update_item(item_a, "png", b"item-a-v2");

        let target = env.target_expected(pid, "sprites/shared.png", &h_a);
        let queued = queue_sync_apply(env.library.db(), &env.jobs, pid, vec![target]).unwrap();

        // キュー待機中にリンクを解除し、別アイテム B で再登録する（リンク ID / item_id が差し替わる）
        env.library
            .db()
            .write(move |tx| unlink_sync_link(tx, pid, "sprites/shared.png"))
            .unwrap();
        write_rel(&root, "sprites/shared.png", b"item-b-v1");
        let (new_link_id, _) = env.link(
            pid,
            &root,
            created,
            "sprites/shared.png",
            item_b,
            h_b,
            "png",
            None,
            h_b,
        );

        env.jobs.start().unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let rec = env.jobs.get(queued.job_id).unwrap();
        let res: SyncApplyResult =
            serde_json::from_str(rec.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(res.applied, 0);
        assert_eq!(res.skipped_conflict, 1, "{res:?}");
        assert_eq!(
            std::fs::read(root.join("sprites/shared.png")).unwrap(),
            b"item-b-v1"
        );

        // 進行中の project_sync_intents があるリンクは unlink_sync_link が Conflict で拒否する
        let root_str = root.to_str().unwrap().to_string();
        env.library
            .db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO project_sync_intents
                     (project_id, link_id, rel_path, expected_root, item_id, phase, job_id,
                      prev_expected_dest_hash, new_expected_dest_hash, new_source_hash, temp_name, created_at)
                     VALUES (?1, ?2, 'sprites/shared.png', ?3, ?4, 'staging', NULL, ?5, NULL, NULL, '.kura-sync-lock.part', 99)",
                    params![pid, new_link_id, root_str, item_b, &h_b[..]],
                )?;
                Ok(())
            })
            .unwrap();
        let unlink_err = env
            .library
            .db()
            .write(move |tx| unlink_sync_link(tx, pid, "sprites/shared.png"))
            .unwrap_err();
        assert!(
            matches!(unlink_err, CoreError::Conflict(_)),
            "{unlink_err:?}"
        );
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

        // ExpectedHash でも CreateMissing でもシンボリックリンク先／親シンボリックリンク先は絶対に拒否
        let res = env.run_apply(
            pid,
            vec![
                env.target_create_missing(pid, "sprites/link_target.png"),
                env.target_expected(pid, "linked_dir/victim.png", &h_b),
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
    fn startup_reconcile_recovers_staging_committing_relocated_and_offline_roots() {
        let dir = tempfile::tempdir().unwrap();
        let lib_path = dir.path().join("L.kuralib");
        let game_raw = dir.path().join("game");
        let relocated_old_raw = dir.path().join("relocated_old");
        let relocated_new_raw = dir.path().join("relocated_new");
        std::fs::create_dir_all(game_raw.join("sprites")).unwrap();
        std::fs::create_dir_all(relocated_old_raw.join("sprites")).unwrap();
        std::fs::create_dir_all(relocated_new_raw.join("sprites")).unwrap();
        let game = std::fs::canonicalize(&game_raw).unwrap();
        let relocated_old = std::fs::canonicalize(&relocated_old_raw).unwrap();
        let relocated_new = std::fs::canonicalize(&relocated_new_raw).unwrap();
        let offline_root = std::fs::canonicalize(dir.path())
            .unwrap()
            .join("disconnected-drive")
            .join("proj");

        let (pid, _reloc_pid, _offline_pid, h_v1, h_v2) = {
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
            let old_str = relocated_old.to_str().unwrap().to_string();
            let new_str = relocated_new.to_str().unwrap().to_string();
            let offline_str = offline_root.to_str().unwrap().to_string();

            let (pid, reloc_pid, offline_pid) = db
                .write(move |tx| {
                    let pid = add_project(tx, &game_str, Engine::Godot, Some("Game"), 10)?;
                    let reloc_pid =
                        add_project(tx, &old_str, Engine::Godot, Some("Reloc"), 11)?;
                    let offline_pid =
                        add_project(tx, &offline_str, Engine::Godot, Some("Offline"), 12)?;
                    tx.execute(
                        "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
                         VALUES (?1, 'png', 'image', 2, 'Hero', 'hero.png', 1, 1)",
                        params![&h_v2[..]],
                    )?;
                    let item_id = tx.last_insert_rowid();

                    for (p, rel, root_s, created, phase, temp_name) in [
                        (
                            pid,
                            "sprites/staging_crash.png",
                            &game_str,
                            10,
                            "staging",
                            ".kura-sync-staging.part",
                        ),
                        (
                            pid,
                            "sprites/post_rename.png",
                            &game_str,
                            10,
                            "committing",
                            ".kura-sync-post.part",
                        ),
                        (
                            pid,
                            "sprites/pre_rename.png",
                            &game_str,
                            10,
                            "committing",
                            ".kura-sync-pre.part",
                        ),
                        (
                            reloc_pid,
                            "sprites/reloc.png",
                            &old_str,
                            11,
                            "staging",
                            ".kura-sync-reloc.part",
                        ),
                        (
                            offline_pid,
                            "sprites/offline.png",
                            &offline_str,
                            12,
                            "committing",
                            ".kura-sync-offline.part",
                        ),
                    ] {
                        upsert_export_sync_link(
                            tx,
                            &ExportLinkInput {
                                project_id: p,
                                expected_root: root_s.clone(),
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
                        let (nh, sh): (Option<&[u8]>, Option<&[u8]>) = if phase == "staging" {
                            (None, None)
                        } else {
                            (Some(&h_v2[..]), Some(&h_v2[..]))
                        };
                        tx.execute(
                            "INSERT INTO project_sync_intents
                             (project_id, link_id, rel_path, expected_root, item_id, phase, job_id,
                              prev_expected_dest_hash, new_expected_dest_hash, new_source_hash, temp_name, created_at)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 42, ?7, ?8, ?9, ?10, 30)",
                            params![p, link_id, rel, root_s, item_id, phase, &h_v1[..], nh, sh, temp_name],
                        )?;
                    }
                    // reloc_pid のルートを relocated_new へ移動する（expected_root != projects.root）
                    relocate_project(tx, reloc_pid, &new_str, Engine::Godot, 40)?;
                    Ok((pid, reloc_pid, offline_pid))
                })
                .unwrap();

            // 1. staging_crash: コピー中クラッシュ（元ファイル v1 ＋ 書きかけ .part 残留）
            write_rel(&game, "sprites/staging_crash.png", b"v1");
            write_rel(&game, "sprites/.kura-sync-staging.part", b"half-written");
            // 2. post_rename: rename 完了後・DB コミット前クラッシュ（ディスクは v2）
            write_rel(&game, "sprites/post_rename.png", b"v2");
            // 3. pre_rename: rename 前クラッシュ（ディスクは v1 ＋ .part 残留）
            write_rel(&game, "sprites/pre_rename.png", b"v1");
            write_rel(&game, "sprites/.kura-sync-pre.part", b"v2-partial");
            // 4. relocated: 新旧双方のフォルダに同名の一時ファイルが置かれていても一切消さない
            write_rel(&relocated_old, "sprites/.kura-sync-reloc.part", b"keep-old");
            write_rel(&relocated_new, "sprites/.kura-sync-reloc.part", b"keep-new");

            session.close();
            (pid, reloc_pid, offline_pid, h_v1, h_v2)
        };

        let reopened = LibrarySession::open(
            &lib_path,
            Arc::new(|_| {}),
            Services::new(Arc::new(FakeBackend)),
        )
        .unwrap();
        reopened.wait_ready();

        // staging / pre_rename の孤立 .part は削除済み
        assert!(!game.join("sprites/.kura-sync-staging.part").exists());
        assert!(!game.join("sprites/.kura-sync-pre.part").exists());
        // 移動済みプロジェクトのフォルダは新旧どちらも一切触らない
        assert_eq!(
            std::fs::read(relocated_old.join("sprites/.kura-sync-reloc.part")).unwrap(),
            b"keep-old"
        );
        assert_eq!(
            std::fs::read(relocated_new.join("sprites/.kura-sync-reloc.part")).unwrap(),
            b"keep-new"
        );

        let status = project_sync_status_db(reopened.library().db(), pid).unwrap();
        let find = |rel: &str| {
            status
                .links
                .iter()
                .find(|l| l.rel_path == rel)
                .unwrap()
                .state
        };
        assert_eq!(
            find("sprites/staging_crash.png"),
            SyncDriftState::OutdatedCopy
        );
        assert_eq!(find("sprites/post_rename.png"), SyncDriftState::UpToDate);
        assert_eq!(find("sprites/pre_rename.png"), SyncDriftState::OutdatedCopy);

        // post_rename の export_files も復旧コミットで v2 へ更新済み
        let post_export_key = game
            .join("sprites/post_rename.png")
            .to_str()
            .unwrap()
            .to_string();
        let post_ef_hash: Vec<u8> = reopened
            .library()
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT hash FROM export_files WHERE path = ?1",
                    [post_export_key],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(post_ef_hash, h_v2);

        // オフラインプロジェクトのインテント 1 件だけが保留されている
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
        let _ = h_v1;
        reopened.close();
    }

    #[test]
    fn per_target_cursor_persists_across_resume_and_fatal_err_preserves_partial_result() {
        // 1. 事前カーソル cursor = 1 から再開した場合、0 番目（既に完了済みの CreateMissing）は再実行されない
        let env = SyncEnv::new_with_start(false, false);
        let (pid, root, created) = env.make_project("godot");
        let (item1, h1_v1) = env.insert_item("One", "png", b"one-v1");
        let (item2, h2_v1) = env.insert_item("Two", "png", b"two-v1");
        write_rel(&root, "sprites/one.png", b"one-already-resynced");
        write_rel(&root, "sprites/two.png", b"two-v1");
        env.link(
            pid,
            &root,
            created,
            "sprites/one.png",
            item1,
            h1_v1,
            "png",
            None,
            h1_v1,
        );
        env.link(
            pid,
            &root,
            created,
            "sprites/two.png",
            item2,
            h2_v1,
            "png",
            None,
            h2_v1,
        );
        env.update_item(item1, "png", b"one-v2");
        env.update_item(item2, "png", b"two-v2");

        let queued = queue_sync_apply(
            env.library.db(),
            &env.jobs,
            pid,
            vec![
                env.target_create_missing(pid, "sprites/one.png"),
                env.target_expected(pid, "sprites/two.png", &h2_v1),
            ],
        )
        .unwrap();

        // 1 件目完了直後の途中経過（cursor = 1, applied = 1）を jobs.result_json に仕込んで再開を再現
        let partial = SyncApplyResult {
            project_id: pid,
            total: 2,
            applied: 1,
            cursor: 1,
            details: vec![detail("sprites/one.png", SyncTargetOutcome::Applied, None)],
            ..SyncApplyResult::default()
        };
        let partial_json = serde_json::to_string(&partial).unwrap();
        let jid = queued.job_id;
        env.library
            .db()
            .write(move |tx| save_partial(tx, jid, &partial_json, 0.5, "再同期中: 1 / 2 件"))
            .unwrap();

        env.jobs.start().unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        let rec = env.jobs.get(jid).unwrap();
        assert_eq!(rec.state, JobState::Done);
        let done: SyncApplyResult =
            serde_json::from_str(rec.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(done.cursor, 2);
        assert_eq!(done.applied, 2);
        assert_eq!(done.skipped_conflict, 0);
        // 0 番目は再実行されていない（内容維持）、1 番目だけ v2 へ更新された
        assert_eq!(
            std::fs::read(root.join("sprites/one.png")).unwrap(),
            b"one-already-resynced"
        );
        assert_eq!(
            std::fs::read(root.join("sprites/two.png")).unwrap(),
            b"two-v2"
        );

        // 2. バッチ途中の致命的 Err（1 件目完了直後のイベントでプロジェクトを移動し 2 件目を Conflict 失敗させる）でも
        //    1 件目の適用結果（applied = 1, cursor = 1）が jobs.result_json に保存されて失われない
        let dir2 = tempfile::tempdir().unwrap();
        let lib2 = Arc::new(Library::create(&dir2.path().join("L2.kuralib")).unwrap());
        let proj_raw = dir2.path().join("proj_mid_err");
        let moved_raw = dir2.path().join("proj_moved_away");
        std::fs::create_dir_all(&proj_raw).unwrap();
        std::fs::create_dir_all(&moved_raw).unwrap();
        let proj_root = std::fs::canonicalize(&proj_raw).unwrap();
        let moved_root = std::fs::canonicalize(&moved_raw).unwrap();
        let proj_str = proj_root.to_str().unwrap().to_string();
        let moved_str = moved_root.to_str().unwrap().to_string();
        let pid2 = lib2
            .db()
            .write(move |tx| add_project(tx, &proj_str, Engine::Godot, None, 100))
            .unwrap();
        let h_a1 = *blake3::hash(b"a1").as_bytes();
        let h_a2 = *blake3::hash(b"a2").as_bytes();
        let h_b1 = *blake3::hash(b"b1").as_bytes();
        let h_b2 = *blake3::hash(b"b2").as_bytes();
        for (h, body) in [(h_a2, b"a2".as_slice()), (h_b2, b"b2".as_slice())] {
            let bp = lib2.layout().content_path(&h, "png");
            std::fs::create_dir_all(bp.parent().unwrap()).unwrap();
            std::fs::write(&bp, body).unwrap();
        }
        write_rel(&proj_root, "sprites/a.png", b"a1");
        write_rel(&proj_root, "sprites/b.png", b"b1");
        let (t1, t2) = lib2
            .db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
                     VALUES (?1, 'png', 'image', 2, 'A', 'a.png', 1, 1)",
                    params![&h_a2[..]],
                )?;
                let i1 = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, imported_at, updated_at)
                     VALUES (?1, 'png', 'image', 2, 'B', 'b.png', 1, 1)",
                    params![&h_b2[..]],
                )?;
                let i2 = tx.last_insert_rowid();
                let root_s = proj_root.to_str().unwrap().to_string();
                upsert_export_sync_link(
                    tx,
                    &ExportLinkInput {
                        project_id: pid2,
                        expected_root: root_s.clone(),
                        expected_created_at: 100,
                        rel_path: "sprites/a.png".into(),
                        old_rel_path: None,
                        item_id: i1,
                        expected_dest_hash: h_a1,
                        dest_ext: "png".into(),
                        convert_settings_json: None,
                        source_hash_at_sync: h_a1,
                        preserve_adopted: false,
                    },
                    50,
                )?;
                let l1: i64 = tx.query_row(
                    "SELECT id FROM project_sync_links WHERE project_id = ?1 AND rel_path = 'sprites/a.png'",
                    [pid2],
                    |r| r.get(0),
                )?;
                upsert_export_sync_link(
                    tx,
                    &ExportLinkInput {
                        project_id: pid2,
                        expected_root: root_s,
                        expected_created_at: 100,
                        rel_path: "sprites/b.png".into(),
                        old_rel_path: None,
                        item_id: i2,
                        expected_dest_hash: h_b1,
                        dest_ext: "png".into(),
                        convert_settings_json: None,
                        source_hash_at_sync: h_b1,
                        preserve_adopted: false,
                    },
                    50,
                )?;
                let l2: i64 = tx.query_row(
                    "SELECT id FROM project_sync_links WHERE project_id = ?1 AND rel_path = 'sprites/b.png'",
                    [pid2],
                    |r| r.get(0),
                )?;
                Ok((
                    SyncApplyTarget {
                        rel_path: "sprites/a.png".into(),
                        expected_link_id: l1,
                        expected_item_id: i1,
                        expected_link_updated_at: 50,
                        policy: SyncTargetPolicy::ExpectedHash {
                            expected_disk_hash: hex(&h_a1),
                        },
                    },
                    SyncApplyTarget {
                        rel_path: "sprites/b.png".into(),
                        expected_link_id: l2,
                        expected_item_id: i2,
                        expected_link_updated_at: 50,
                        policy: SyncTargetPolicy::ExpectedHash {
                            expected_disk_hash: hex(&h_b1),
                        },
                    },
                ))
            })
            .unwrap();

        let relocated_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lib2_cb = lib2.clone();
        let moved_cb = moved_str;
        let sink2: EventSink = Arc::new(move |ev| {
            if ev.kind == JobKind::Project
                && ev.state == JobState::Running
                && ev.progress.is_some_and(|p| (0.5..1.0).contains(&p))
                && !relocated_once.swap(true, Ordering::AcqRel)
            {
                let ms = moved_cb.clone();
                let _ = lib2_cb
                    .db()
                    .write(move |tx| relocate_project(tx, pid2, &ms, Engine::Godot, 200));
            }
        });
        let jobs2 = JobManager::new(
            lib2.clone(),
            vec![(
                JobKind::Project,
                Arc::new(ProjectHandler::new(None)) as Arc<dyn JobHandler>,
            )],
            sink2,
        )
        .unwrap();
        jobs2.set_progress_interval(0);
        jobs2.start().unwrap();

        let q2 = queue_sync_apply(lib2.db(), &jobs2, pid2, vec![t1, t2]).unwrap();
        assert!(jobs2.wait_idle(WAIT));
        let rec2 = jobs2.get(q2.job_id).unwrap();
        assert_eq!(rec2.state, JobState::Failed);
        let partial_saved: SyncApplyResult =
            serde_json::from_str(rec2.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(
            partial_saved.applied, 1,
            "途中失敗でも 1 件目の適用結果が残る"
        );
        assert_eq!(partial_saved.cursor, 1);
        assert_eq!(partial_saved.details.len(), 1);
        assert_eq!(partial_saved.details[0].outcome, SyncTargetOutcome::Applied);

        // 3. 変換中に items.hash が変化した場合は SourceChangedDuringConvert でズレを遮断する
        let env3 = SyncEnv::new(true);
        let (pid3, root3, created3) = env3.make_project("unity_drift");
        let png_a = make_png([10, 20, 30, 255]);
        let png_b = make_png([40, 50, 60, 255]);
        let (item_d, h_d1) = env3.insert_item("Drift", "png", &png_a);
        let h_d2 = env3.update_item(item_d, "png", &png_b);
        assert_ne!(h_d1, h_d2);
        let drift_link = LiveLink {
            id: 1,
            rel_path: "Assets/drift.webp".into(),
            item_id: item_d,
            ownership: SyncOwnership::Export,
            expected_dest_hash: h_d1,
            dest_ext: "webp".into(),
            convert_settings_json: Some(r#"{"format":"webp","options":{}}"#.into()),
            source_hash_at_sync: h_d1,
            missing_since: None,
            updated_at: 50,
            item_hash: h_d1, // DB 上の最新は h_d2 なので不一致になる
            item_ext: "png".into(),
            item_trashed: false,
        };
        let engine3 = Arc::new(EngineServices::new(
            Arc::new(FakeEngineFactory::default()),
            env3.library
                .layout()
                .staging_dir()
                .join(crate::edit::ENGINE_WORK_DIR),
        ));
        let probe_handler = Arc::new(SourceDriftProbe {
            link: drift_link,
            engine: engine3,
            hit_drift: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        let hit_flag = probe_handler.hit_drift.clone();
        let probe_jobs = JobManager::new(
            env3.library.clone(),
            vec![(JobKind::Project, probe_handler as Arc<dyn JobHandler>)],
            Arc::new(|_| {}),
        )
        .unwrap();
        probe_jobs.start().unwrap();
        probe_jobs.enqueue(JobKind::Project, "{}".into()).unwrap();
        assert!(probe_jobs.wait_idle(WAIT));
        assert!(
            hit_flag.load(Ordering::Acquire),
            "変換元の items.hash ズレが SourceChangedDuringConvert として確実に遮断される"
        );
        let _ = (pid3, root3, created3);
    }

    struct SourceDriftProbe {
        link: LiveLink,
        engine: Arc<EngineServices>,
        hit_drift: Arc<std::sync::atomic::AtomicBool>,
    }

    impl JobHandler for SourceDriftProbe {
        fn run(&self, ctx: &JobContext) -> Result<JobEnd> {
            let res = prepare_payload(ctx, Some(&self.engine), &self.link);
            if matches!(res, Err(PrepareError::SourceChangedDuringConvert)) {
                self.hit_drift.store(true, Ordering::Release);
            }
            Ok(JobEnd::Done {
                result_json: "{}".into(),
                message: None,
            })
        }
    }

    #[test]
    fn sync_apply_queued_does_not_suppress_queue_scan_and_serializes_op_contract() {
        assert_eq!(
            parse_project_job_input("{}").unwrap(),
            ProjectJobInput::Scan
        );
        assert_eq!(parse_project_job_input("").unwrap(), ProjectJobInput::Scan);
        assert_eq!(
            parse_project_job_input(r#"{"op":"scan"}"#).unwrap(),
            ProjectJobInput::Scan
        );

        let env = SyncEnv::new_with_start(false, false);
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
        env.update_item(item_id, "png", b"v2");

        // SyncApply を待機状態で投入する（シリアライズ契約が {"op":"syncApply",...} であることを確認）
        let sync_q = queue_sync_apply(
            env.library.db(),
            &env.jobs,
            pid,
            vec![env.target_expected(pid, "sprites/hero.png", &h_v1)],
        )
        .unwrap();
        let sync_rec = env.jobs.get(sync_q.job_id).unwrap();
        let val: serde_json::Value = serde_json::from_str(&sync_rec.input_json).unwrap();
        assert_eq!(val["op"], "syncApply");

        // SyncApply 待機中でも queue_scan は Scan ジョブを落とさずに投入する！
        let scan1 = queue_scan(&env.jobs).unwrap();
        assert!(
            scan1.is_some(),
            "SyncApply 待機中に Scan がスキップされてはならない"
        );
        // 既に Scan が待機中なら 2 回目は重複抑止される
        let scan2 = queue_scan(&env.jobs).unwrap();
        assert!(scan2.is_none(), "Scan 待機中の重複 Scan は抑止される");

        // 両方とも同一キューで直列に完了する
        env.jobs.start().unwrap();
        assert!(env.jobs.wait_idle(WAIT));
        assert_eq!(env.jobs.get(sync_q.job_id).unwrap().state, JobState::Done);
        let scan_rec = env.jobs.get(scan1.unwrap()).unwrap();
        assert_eq!(scan_rec.state, JobState::Done);
        let scan_res: ScanResult =
            serde_json::from_str(scan_rec.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(scan_res.matched, 1);
        assert_eq!(std::fs::read(root.join("sprites/hero.png")).unwrap(), b"v2");
    }

    #[test]
    fn posix_permissions_preserved_on_replace_and_umask_applied_on_create_missing() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot");
        let (item_600, h_600) = env.insert_item("Secret", "png", b"secret-v1");
        let (item_755, h_755) = env.insert_item("Exec", "png", b"exec-v1");
        let (item_new, h_new) = env.insert_item("New", "png", b"new-v1");

        write_rel(&root, "sprites/secret.png", b"secret-v1");
        std::fs::set_permissions(
            root.join("sprites/secret.png"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        write_rel(&root, "sprites/exec.png", b"exec-v1");
        std::fs::set_permissions(
            root.join("sprites/exec.png"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        env.link(
            pid,
            &root,
            created,
            "sprites/secret.png",
            item_600,
            h_600,
            "png",
            None,
            h_600,
        );
        env.link(
            pid,
            &root,
            created,
            "sprites/exec.png",
            item_755,
            h_755,
            "png",
            None,
            h_755,
        );
        env.link(
            pid,
            &root,
            created,
            "sprites/new.png",
            item_new,
            h_new,
            "png",
            None,
            h_new,
        );
        env.update_item(item_600, "png", b"secret-v2");
        env.update_item(item_755, "png", b"exec-v2");
        env.update_item(item_new, "png", b"new-v2");

        let res = env.run_apply(
            pid,
            vec![
                env.target_expected(pid, "sprites/secret.png", &h_600),
                env.target_expected(pid, "sprites/exec.png", &h_755),
                env.target_create_missing(pid, "sprites/new.png"),
            ],
        );
        assert_eq!(res.applied, 3, "{res:?}");

        let m_600 = std::fs::metadata(root.join("sprites/secret.png"))
            .unwrap()
            .mode()
            & 0o777;
        let m_755 = std::fs::metadata(root.join("sprites/exec.png"))
            .unwrap()
            .mode()
            & 0o777;
        let m_new = std::fs::metadata(root.join("sprites/new.png"))
            .unwrap()
            .mode()
            & 0o777;
        assert_eq!(m_600, 0o600, "既存 0o600 権限が保持される");
        assert_eq!(m_755, 0o755, "既存 0o755 権限が保持される");
        let staging = env.library.layout().staging_dir();
        let expected_mode = default_create_mode(&staging);
        assert_eq!(
            m_new, expected_mode,
            "CreateMissing はグローバル umask を変更せず計測した 0o644 & ~umask で作成される"
        );
        // 複数スレッド並列呼び出しでも一貫した権限を返し、.kura-umask-* 残骸を残さない
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let s = staging.clone();
                std::thread::spawn(move || default_create_mode(&s))
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().unwrap(), expected_mode);
        }
        let leftovers: Vec<_> = std::fs::read_dir(&staging)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.starts_with(".kura-umask-"))
            })
            .collect();
        assert!(
            leftovers.is_empty(),
            "umask プローブ一時ディレクトリが残っていないこと: {leftovers:?}"
        );
    }

    #[test]
    fn delayed_mkdirat_leaves_no_empty_dirs_on_prepare_failure() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("unity");
        let (item_id, h_v1) = env.insert_item("MissingBlob", "png", b"v1");
        env.link(
            pid,
            &root,
            created,
            "Assets/Deep/NewFolder/icon.png",
            item_id,
            h_v1,
            "png",
            None,
            h_v1,
        );
        // ライブラリの元 blob ファイルを消して prepare_payload を必ず失敗させる
        let blob_path = env.library.layout().content_path(&h_v1, "png");
        std::fs::remove_file(&blob_path).unwrap();

        let res = env.run_apply(
            pid,
            vec![env.target_create_missing(pid, "Assets/Deep/NewFolder/icon.png")],
        );
        assert_eq!(res.applied, 0);
        assert_eq!(res.failed, 1);
        assert!(
            !root.join("Assets").exists(),
            "prepare_payload 失敗時に空ディレクトリが作成されてはならない"
        );
    }

    #[test]
    fn promote_staging_intent_commits_delete_when_project_relocated() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot_reloc");
        let moved_raw = env.dir.path().join("godot_reloc_moved");
        std::fs::create_dir_all(&moved_raw).unwrap();
        let moved_root = std::fs::canonicalize(&moved_raw).unwrap();

        let (item_id, h_v1) = env.insert_item("Hero", "png", b"v1");
        let h_v2 = env.update_item(item_id, "png", b"v2");
        let (link_id, updated_at) = env.link(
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

        let root_str = root.to_str().unwrap().to_string();
        let intent_id = env
            .library
            .db()
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO project_sync_intents
                       (project_id, link_id, rel_path, expected_root, item_id, phase, job_id,
                        prev_expected_dest_hash, new_expected_dest_hash, new_source_hash, temp_name, created_at)
                     VALUES (?1, ?2, 'sprites/hero.png', ?3, ?4, 'staging', NULL, ?5, NULL, NULL, '.kura-sync-reloc.part', 100)",
                    params![pid, link_id, root_str, item_id, &h_v1[..]],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap();

        // プロジェクトを移動して project_alive == false にする（ON DELETE CASCADE は起きない）
        let moved_str = moved_root.to_str().unwrap().to_string();
        env.library
            .db()
            .write(move |tx| relocate_project(tx, pid, &moved_str, Engine::Godot, 200))
            .unwrap();

        let outcome = promote_staging_intent_to_committing(
            env.library.db(),
            intent_id,
            pid,
            root.to_str().unwrap(),
            created,
            link_id,
            "sprites/hero.png",
            item_id,
            SyncOwnership::Export,
            h_v1,
            updated_at,
            h_v2,
            h_v2,
        )
        .unwrap();
        assert_eq!(outcome, PromoteOutcome::ProjectGone);

        // delete_intent がロールバックされず確実にコミットされていること
        let remaining: i64 = env
            .library
            .db()
            .read(|c| {
                Ok(
                    c.query_row("SELECT COUNT(*) FROM project_sync_intents", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(
            remaining, 0,
            "ProjectGone 時に staging インテントの削除がロールバックされずコミットされる"
        );
    }

    #[test]
    fn noop_fast_path_rechecks_disk_identity_before_committing_db() {
        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot_noop");
        let (item_id, h_v1) = env.insert_item("Hero", "png", b"hero-v1");
        let h_v2 = env.update_item(item_id, "png", b"hero-v2-same-body");
        // ディスク上は既に v2 と同内容だがリンクの expected_dest_hash は v1 のまま →
        // ExpectedHash(h_v2) で no-op 高速パス（disk_hash == expected_new_hash）へ入る
        write_rel(&root, "sprites/hero.png", b"hero-v2-same-body");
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

        // prepare_payload 完了直後に外部編集が割り込んだケースを決定的に再現
        AFTER_PREPARE_HOOKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                root.clone(),
                Box::new(|r, rel| {
                    std::fs::write(r.join(rel), b"external-edit-during-prepare-long-body").unwrap();
                }),
            );

        let res = env.run_apply(
            pid,
            vec![env.target_expected(pid, "sprites/hero.png", &h_v2)],
        );
        assert_eq!(res.applied, 0, "no-op 直前再検証で外部変更を検知: {res:?}");
        assert_eq!(res.skipped_conflict, 1, "{res:?}");
        assert_eq!(res.details[0].outcome, SyncTargetOutcome::SkippedConflict);

        // ディスクは上書きされず、DB の expected_dest_hash も v1 のまま保護される
        assert_eq!(
            std::fs::read(root.join("sprites/hero.png")).unwrap(),
            b"external-edit-during-prepare-long-body"
        );
        let stored_hash: Vec<u8> = env
            .library
            .db()
            .read(move |c| {
                Ok(c.query_row(
                    "SELECT expected_dest_hash FROM project_sync_links WHERE project_id = ?1 AND rel_path = 'sprites/hero.png'",
                    [pid],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(stored_hash, h_v1);
    }

    #[test]
    fn import_source_guard_scales_to_100k_items_with_bounded_stats_and_catches_aliases() {
        use crate::project::sync_status::{import_guard_stat_calls, reset_import_guard_stat_calls};

        let env = SyncEnv::new(false);
        let (pid, root, created) = env.make_project("godot_100k");

        // 10 万件のダミー original_path（到達不能パス・別サイズ）を一括挿入
        let bulk_start = std::time::Instant::now();
        env.library
            .db()
            .write(|tx| {
                let mut stmt = tx.prepare(
                    "INSERT INTO items (hash, ext, kind, size_bytes, title, original_name, original_path, imported_at, updated_at)
                     VALUES (?1, 'png', 'image', ?2, 'Bulk', 'b.png', ?3, 1, 1)",
                )?;
                let mut hash = [0u8; 32];
                for i in 0u32..100_000 {
                    hash[..4].copy_from_slice(&i.to_le_bytes());
                    hash[4] = 0xAA;
                    // 対象ファイル（サイズ 17..35 バイト）と衝突しない大きなサイズを割り当てる
                    let sz = 10_000_000i64 + i64::from(i);
                    let path = format!("/nonexistent_nas_100k/bucket_{}/item_{i}.png", i / 1000);
                    stmt.execute(params![&hash[..], sz, path])?;
                }
                Ok(())
            })
            .unwrap();
        assert!(
            bulk_start.elapsed() < Duration::from_secs(30),
            "100k テスト投入が妥当時間で完了"
        );

        // 実ファイル：
        // (1) 直接パス一致の取り込み元（23 バイト）
        write_rel(&root, "sprites/direct_src.png", b"direct-source-body-0001");
        let (direct_item, direct_h) = env.insert_item_with_orig(
            "DirectSrc",
            "png",
            b"direct-source-body-0001",
            Some(&root.join("sprites/direct_src.png")),
        );
        // (2) ハードリンク別名（25 バイト：別フォルダの original_path と同一 inode）
        let external_dir = env.dir.path().join("external_art_100k");
        std::fs::create_dir_all(&external_dir).unwrap();
        let hard_orig = std::fs::canonicalize(&external_dir)
            .unwrap()
            .join("hard_orig.png");
        std::fs::write(&hard_orig, b"hardlink-source-body-0002").unwrap();
        std::fs::create_dir_all(root.join("sprites")).unwrap();
        std::fs::hard_link(&hard_orig, root.join("sprites/hard_alias.png")).unwrap();
        let (hard_item, hard_h) = env.insert_item_with_orig(
            "HardSrc",
            "png",
            b"hardlink-source-body-0002",
            Some(&hard_orig),
        );
        // (3) 通常の書き出し済みファイル（19 バイト：取り込み元ではない）
        write_rel(&root, "sprites/safe_copy.png", b"safe-export-body-v1");
        let (safe_item, safe_h1) = env.insert_item("Safe", "png", b"safe-export-body-v1");
        env.link(
            pid,
            &root,
            created,
            "sprites/safe_copy.png",
            safe_item,
            safe_h1,
            "png",
            None,
            safe_h1,
        );
        env.update_item(safe_item, "png", b"safe-export-body-v2");

        // project_files に unowned 候補（直接・ハードリンク・通常）を登録
        write_rel(&root, "sprites/unowned_ok.png", b"unowned-non-source-3");
        let (unowned_item, unowned_h) =
            env.insert_item("UnownedOk", "png", b"unowned-non-source-3");
        env.library
            .db()
            .write(move |tx| {
                for (path, hash, sz, iid) in [
                    ("sprites/direct_src.png", direct_h, 23i64, direct_item),
                    ("sprites/hard_alias.png", hard_h, 25i64, hard_item),
                    ("sprites/unowned_ok.png", unowned_h, 20i64, unowned_item),
                ] {
                    tx.execute(
                        "INSERT INTO project_files (project_id, path, hash, size_bytes, mtime_ns, item_id, matched, seen_at)
                         VALUES (?1, ?2, ?3, ?4, 1, ?5, 'current', 100)",
                        params![pid, path, &hash[..], sz, iid],
                    )?;
                }
                Ok(())
            })
            .unwrap();

        // 1. project_sync_status_db：10 万件あっても stat は候補数行のみ・直接＆ハードリンク双方を検知
        reset_import_guard_stat_calls();
        let t0 = std::time::Instant::now();
        let status = project_sync_status_db(env.library.db(), pid).unwrap();
        let status_elapsed = t0.elapsed();
        let status_stats = import_guard_stat_calls();
        assert!(
            status_stats <= 4,
            "10 万件あっても stat は絞り込み候補の数行のみ（実測: {status_stats}）"
        );
        assert!(
            status_elapsed < Duration::from_secs(5),
            "10 万件ライブラリの project_sync_status が高速に完了（{status_elapsed:?}）"
        );
        let is_src = |rel: &str| {
            status
                .unowned_matches
                .iter()
                .find(|u| u.rel_path == rel)
                .unwrap()
                .is_import_source
        };
        assert!(is_src("sprites/direct_src.png"));
        assert!(is_src("sprites/hard_alias.png"));
        assert!(!is_src("sprites/unowned_ok.png"));

        // 2. adopt_sync_link_db：直接一致は 0 stat で即拒否、ハードリンク別名は数 stat で拒否
        reset_import_guard_stat_calls();
        assert!(matches!(
            adopt_sync_link_db(env.library.db(), pid, "sprites/direct_src.png", direct_item),
            Err(CoreError::Conflict(_))
        ));
        assert_eq!(
            import_guard_stat_calls(),
            0,
            "直接パス一致は純文字列照合のみで FS stat ゼロで拒否"
        );

        reset_import_guard_stat_calls();
        assert!(matches!(
            adopt_sync_link_db(env.library.db(), pid, "sprites/hard_alias.png", hard_item),
            Err(CoreError::Conflict(_))
        ));
        assert!(
            import_guard_stat_calls() <= 2,
            "ハードリンク別名もサイズ絞り込み候補のみ stat（実測: {}）",
            import_guard_stat_calls()
        );

        // 3. queue_sync_apply + run_sync_apply：10 万件ライブラリでも高速かつ stat 最小で再同期完了
        reset_import_guard_stat_calls();
        let t1 = std::time::Instant::now();
        let res = env.run_apply(
            pid,
            vec![env.target_expected(pid, "sprites/safe_copy.png", &safe_h1)],
        );
        let apply_elapsed = t1.elapsed();
        assert_eq!(res.applied, 1, "{res:?}");
        assert!(
            import_guard_stat_calls() <= 4,
            "10 万件ライブラリの再同期でも stat は最小限（実測: {}）",
            import_guard_stat_calls()
        );
        assert!(
            apply_elapsed < Duration::from_secs(5),
            "10 万件ライブラリの再同期が高速に完了（{apply_elapsed:?}）"
        );
        assert_eq!(
            std::fs::read(root.join("sprites/safe_copy.png")).unwrap(),
            b"safe-export-body-v2"
        );
    }
}
