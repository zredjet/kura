//! シンボリックリンク非追従の POSIX `dirfd`（`openat` / `renameat` / `linkat` / `unlinkat` / `mkdirat`）プリミティブ。
//!
//! 本モジュールのみに `unsafe` FFI を局所化し、`kura-core` 本体の `#![forbid(unsafe_code)]` と
//! Linux / macOS 双方の TOCTOU 耐性を両立する（ADR-305）。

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
    "kura_fs_os::dirfd の POSIX 定数は検証済みターゲット（macOS/iOS・Linux x86_64/aarch64/arm）以外ではビルドできません"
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
    pub const _PC_CASE_SENSITIVE: c_int = 11;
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
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    fn pathconf(path: *const c_char, name: c_int) -> std::ffi::c_long;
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
    err.kind() == io::ErrorKind::NotADirectory || err.raw_os_error() == Some(consts::ENOTDIR_RAW)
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
/// 計測失敗時は安全な既定値 `0o600` と警告用の `Some(io::Error)` を返す（ログ出力は呼び出し側へ委譲）。
pub fn default_create_mode(probe_base: &Path) -> (u32, Option<io::Error>) {
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Umask:")
                && let Ok(mask) = u32::from_str_radix(rest.trim(), 8)
            {
                return (0o644 & !(mask & 0o777), None);
            }
        }
    }
    match probe_create_mode_via_private_dir(probe_base) {
        Ok(mode) => (mode, None),
        Err(err) => (0o600, Some(err)),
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
/// - macOS/iOS: XNU カーネル原子的な `O_NOFOLLOW_ANY`（全祖先＋末尾シンボリックリンクをカーネル内で即時 `ELOOP` 拒否）。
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
            let next_raw =
                match retry_eintr(|| unsafe { openat(current.as_raw_fd(), c_seg.as_ptr(), flags) })
                {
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

/// プロジェクトルートが現在も祖先を含めシンボリックリンクなしでピン留め時の `(dev, ino)` と一致しているか検証する。
pub fn verify_root_identity(root: &Path, expected_id: (u64, u64)) -> bool {
    matches!(open_pinned_root(root), PinnedRoot::Opened(_, id) if id == expected_id)
}

/// 指定パスの存在する最寄り祖先ボリュームが大文字小文字を区別しない（case-insensitive）かを返す。
/// - macOS/iOS: `pathconf(_PC_CASE_SENSITIVE)` で実ボリュームの大小文字区別を判定し、判定不能時は安全側（`true`）を返す。
/// - Linux 等その他: 常に `false`（厳密一致）。
pub fn is_case_insensitive_path(path: &Path) -> bool {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        for ancestor in path.ancestors() {
            let Ok(c_path) = CString::new(ancestor.as_os_str().as_bytes()) else {
                break;
            };
            let rc = unsafe { pathconf(c_path.as_ptr(), consts::_PC_CASE_SENSITIVE) };
            if rc == 1 {
                return false;
            }
            if rc == 0 {
                return true;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::NotFound || err.kind() == io::ErrorKind::NotADirectory {
                continue;
            }
            break;
        }
        true
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        let _ = path;
        false
    }
}

/// 再走査によるピン留めルート＋親ディレクトリ同一性検査の結果。
pub enum ParentIdentityCheck {
    Matched,
    RootChanged,
    ParentMoved,
    Missing,
    SymlinkRejected,
    NotDirectory,
    Io(io::Error),
}

fn parent_dev_ino(parent: &ParentDir<'_>) -> io::Result<(u64, u64)> {
    let cloned = match parent {
        ParentDir::Root(fd) => fd.try_clone()?,
        ParentDir::Sub(fd) => fd.try_clone()?,
    };
    let meta = File::from(cloned).metadata()?;
    Ok((meta.dev(), meta.ino()))
}

/// プロジェクトルートを再ピン留めして `(dev, ino)` 一致を検証したうえで、`parent_segs` を再走査し、
/// 保持中の `held_parent` が現在も同一ディレクトリを指しているか検証する（親ディレクトリ改名 TOCTOU 遮断）。
pub fn verify_parent_identity(
    root: &Path,
    expected_root_id: (u64, u64),
    parent_segs: &[&str],
    held_parent: &ParentDir<'_>,
) -> ParentIdentityCheck {
    let fresh_root = match open_pinned_root(root) {
        PinnedRoot::Opened(fd, id) if id == expected_root_id => fd,
        _ => return ParentIdentityCheck::RootChanged,
    };
    let held_id = match parent_dev_ino(held_parent) {
        Ok(id) => id,
        Err(err) => return ParentIdentityCheck::Io(err),
    };
    if parent_segs.is_empty() {
        return if held_id == expected_root_id {
            ParentIdentityCheck::Matched
        } else {
            ParentIdentityCheck::ParentMoved
        };
    }
    match open_parent_dir_nofollow(&fresh_root, parent_segs, false) {
        ParentOpen::Opened(fresh_parent) => match parent_dev_ino(&fresh_parent) {
            Ok(fresh_id) if fresh_id == held_id => ParentIdentityCheck::Matched,
            Ok(_) => ParentIdentityCheck::ParentMoved,
            Err(err) => ParentIdentityCheck::Io(err),
        },
        ParentOpen::Missing => ParentIdentityCheck::Missing,
        ParentOpen::SymlinkRejected => ParentIdentityCheck::SymlinkRejected,
        ParentOpen::NotDirectory => ParentIdentityCheck::NotDirectory,
        ParentOpen::Io(err) => ParentIdentityCheck::Io(err),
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
pub fn open_parent_dir_nofollow<'a>(
    root_fd: &'a OwnedFd,
    segments: &[&str],
    create_missing: bool,
) -> ParentOpen<'a> {
    if segments.is_empty() {
        return ParentOpen::Opened(ParentDir::Root(root_fd));
    }
    let dir_flags = consts::O_RDONLY | consts::O_DIRECTORY | consts::O_NOFOLLOW | consts::O_CLOEXEC;
    let mut current: Option<OwnedFd> = None;

    for &seg in segments {
        let c_seg = match cstring_seg(seg) {
            Ok(c) => c,
            Err(err) => return ParentOpen::Io(err),
        };
        let cur_fd = current
            .as_ref()
            .map_or(root_fd.as_raw_fd(), AsRawFd::as_raw_fd);
        let next_raw = match retry_eintr(|| unsafe { openat(cur_fd, c_seg.as_ptr(), dir_flags) }) {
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
/// `fstat`（`File::metadata`）で安全に検証して開く。
pub fn open_target_nofollow(parent: &ParentDir<'_>, file_name: &str) -> TargetOpen {
    let c_name = match cstring_seg(file_name) {
        Ok(c) => c,
        Err(err) => return TargetOpen::Unreadable(err),
    };
    let flags = consts::O_RDONLY | consts::O_NOFOLLOW | consts::O_NONBLOCK | consts::O_CLOEXEC;
    let raw = match retry_eintr(|| unsafe { openat(parent.as_raw_fd(), c_name.as_ptr(), flags) }) {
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
///
/// 戻り値: `Ok(None)` は完全成功、`Ok(Some(err))` は `linkat` による作成成功後に一時ファイルの `unlinkat` のみ
/// 失敗したことを示す（呼び出し側で警告ログを出す）。
pub fn create_excl_at(
    parent: &ParentDir<'_>,
    temp_name: &str,
    file_name: &str,
) -> io::Result<Option<io::Error>> {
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
            Ok(_) => return Ok(None),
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

    retry_eintr(|| unsafe { linkat(pfd, c_temp.as_ptr(), pfd, c_dst.as_ptr(), 0) })?;
    match retry_eintr(|| unsafe { unlinkat(pfd, c_temp.as_ptr(), 0) }) {
        Ok(_) => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Ok(Some(err)),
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

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn open_pinned_root_and_parent_reject_symlinks_and_verify_identity() {
        let tmp = tempfile::tempdir().unwrap();
        let real_base = tmp.path().canonicalize().unwrap();
        let root = real_base.join("proj");
        std::fs::create_dir(&root).unwrap();

        let (root_fd, root_id) = match open_pinned_root(&root) {
            PinnedRoot::Opened(fd, id) => (fd, id),
            _ => panic!("expected Opened"),
        };
        assert!(verify_root_identity(&root, root_id));

        // シンボリックリンクルートとシンボリックリンク中間ディレクトリを拒否
        let sym_root = real_base.join("sym-proj");
        symlink(&root, &sym_root).unwrap();
        assert!(matches!(
            open_pinned_root(&sym_root),
            PinnedRoot::SymlinkRejected
        ));

        let outside = real_base.join("outside");
        std::fs::create_dir(&outside).unwrap();
        symlink(&outside, root.join("esc")).unwrap();
        assert!(matches!(
            open_parent_dir_nofollow(&root_fd, &["esc"], false),
            ParentOpen::SymlinkRejected
        ));

        // 通常サブディレクトリ作成と対象シンボリックリンク拒否
        let parent = match open_parent_dir_nofollow(&root_fd, &["sub", "nested"], true) {
            ParentOpen::Opened(p) => p,
            _ => panic!("expected Opened"),
        };
        let target_file = root.join("sub/nested/ok.txt");
        std::fs::write(&target_file, b"hello").unwrap();
        assert!(matches!(
            open_target_nofollow(&parent, "ok.txt"),
            TargetOpen::Opened(_, _)
        ));

        symlink(&target_file, root.join("sub/nested/link.txt")).unwrap();
        assert!(matches!(
            open_target_nofollow(&parent, "link.txt"),
            TargetOpen::SymlinkRejected
        ));
    }

    #[test]
    fn temp_guard_cleans_up_and_create_excl_refuses_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let PinnedRoot::Opened(root_fd, _) = open_pinned_root(&root) else {
            panic!("expected Opened");
        };
        let ParentOpen::Opened(parent) = open_parent_dir_nofollow(&root_fd, &[], false) else {
            panic!("expected Root");
        };

        // 未 disarm の TempAtGuard は drop 時に一時ファイルを削除する
        {
            let (mut f, _guard) = create_temp_at(&parent, ".tmp-abort").unwrap();
            f.write_all(b"partial").unwrap();
        }
        assert!(!root.join(".tmp-abort").exists());

        // create_excl_at は新規作成でき、既存ファイル（または symlink）上書きは AlreadyExists で拒否
        let (mut f1, mut g1) = create_temp_at(&parent, ".tmp-1").unwrap();
        f1.write_all(b"v1").unwrap();
        drop(f1);
        assert!(
            create_excl_at(&parent, ".tmp-1", "out.txt")
                .unwrap()
                .is_none()
        );
        g1.disarm();
        assert_eq!(std::fs::read(root.join("out.txt")).unwrap(), b"v1");

        let (mut f2, _g2) = create_temp_at(&parent, ".tmp-2").unwrap();
        f2.write_all(b"v2").unwrap();
        drop(f2);
        let err = create_excl_at(&parent, ".tmp-2", "out.txt").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(root.join("out.txt")).unwrap(), b"v1");

        // default_create_mode と fchmod_file が正常動作
        let (mode, warn) = default_create_mode(&root.join("probe"));
        assert!(warn.is_none());
        assert_eq!(mode & !0o644, 0);
    }
}
