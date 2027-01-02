//! OS・アーキテクチャ別の Unix `open` フラグ定数および `errno` 判定（`unsafe` なし）。

use std::io;

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly",
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "arm")
    )
)))]
compile_error!(
    "kura_fs_os::open_flags は検証済みターゲット（macOS/iOS/BSD・Linux x86_64/aarch64/arm）以外ではビルドできません"
);

/// Unix `O_NOFOLLOW` フラグ（OS・アーキテクチャごとに定数が異なる）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
pub const O_NOFOLLOW: i32 = 0x0100;

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
pub const O_NOFOLLOW: i32 = 0o100_000;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const O_NOFOLLOW: i32 = 0o400_000;

/// Unix `O_NONBLOCK` フラグ（FIFO 差し替え時の `open()` 無限ブロックを防ぐ）。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
pub const O_NONBLOCK: i32 = 0x0004;

#[cfg(target_os = "linux")]
pub const O_NONBLOCK: i32 = 0o4_000;

/// Unix `ELOOP` の生 errno 値。
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
pub const ELOOP_RAW: i32 = 62;

#[cfg(target_os = "linux")]
pub const ELOOP_RAW: i32 = 40;

/// `err` が `O_NOFOLLOW` 等による `ELOOP` か判定する。
pub fn is_eloop(err: &io::Error) -> bool {
    err.raw_os_error() == Some(ELOOP_RAW)
}

/// OS 別にハードリンク（`link`）非対応エラーを判定する（ファイルシステム非対応時のコピーフォールバック用）。
pub fn is_hard_link_unsupported(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        // ENOTSUP (45) | ENOSYS (78) | EOPNOTSUPP (102)
        matches!(err.raw_os_error(), Some(45 | 78 | 102))
    }
    #[cfg(target_os = "linux")]
    {
        // EPERM (1) | ENOSYS (38) | EOPNOTSUPP (95)
        matches!(err.raw_os_error(), Some(1 | 38 | 95))
    }
}

/// OS 別に `flock` 非対応エラーのみを判定する（`ENOLCK` 等の一時／資源枯渇エラーは絶対に呑み込まない）。
pub fn is_flock_unsupported(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        // ENOTSUP (45), ENOSYS (78), EOPNOTSUPP (102) のみ。ENOLCK (77)・EALREADY (37)・EMULTIHOP (95) は除外
        matches!(err.raw_os_error(), Some(45 | 78 | 102))
    }
    #[cfg(target_os = "linux")]
    {
        // ENOSYS (38), EOPNOTSUPP/ENOTSUP (95) のみ。ENOLCK (37)・EPERM (1) 等は除外
        matches!(err.raw_os_error(), Some(38 | 95))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_eloop_matches_platform_errno() {
        assert!(is_eloop(&io::Error::from_raw_os_error(ELOOP_RAW)));
        assert!(!is_eloop(&io::Error::from_raw_os_error(2)));
    }

    #[test]
    fn is_flock_unsupported_excludes_enolck_and_accepts_platform_unsupported_errnos() {
        assert!(is_flock_unsupported(&io::Error::from(
            io::ErrorKind::Unsupported
        )));
        assert!(!is_flock_unsupported(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));

        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        {
            for code in [45, 78, 102] {
                assert!(
                    is_flock_unsupported(&io::Error::from_raw_os_error(code)),
                    "BSD/macOS unsupported errno {code} should return true"
                );
            }
            for code in [1, 37, 77, 95, 5, 13] {
                assert!(
                    !is_flock_unsupported(&io::Error::from_raw_os_error(code)),
                    "BSD/macOS errno {code} (including ENOLCK=77) must NEVER be treated as unsupported"
                );
            }
        }

        #[cfg(target_os = "linux")]
        {
            for code in [38, 95] {
                assert!(
                    is_flock_unsupported(&io::Error::from_raw_os_error(code)),
                    "Linux unsupported errno {code} should return true"
                );
            }
            for code in [1, 37, 45, 77, 102, 5, 13] {
                assert!(
                    !is_flock_unsupported(&io::Error::from_raw_os_error(code)),
                    "Linux errno {code} (including ENOLCK=37, EPERM=1) must NEVER be treated as unsupported"
                );
            }
        }
    }

    #[test]
    fn is_hard_link_unsupported_matches_platform_errno_set() {
        assert!(is_hard_link_unsupported(&io::Error::from(
            io::ErrorKind::Unsupported
        )));
        assert!(!is_hard_link_unsupported(&io::Error::from(
            io::ErrorKind::AlreadyExists
        )));

        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        {
            for code in [45, 78, 102] {
                assert!(is_hard_link_unsupported(&io::Error::from_raw_os_error(
                    code
                )));
            }
            assert!(!is_hard_link_unsupported(&io::Error::from_raw_os_error(1)));
        }

        #[cfg(target_os = "linux")]
        {
            for code in [1, 38, 95] {
                assert!(is_hard_link_unsupported(&io::Error::from_raw_os_error(
                    code
                )));
            }
            assert!(!is_hard_link_unsupported(&io::Error::from_raw_os_error(13)));
        }
    }
}
