//! 外部ツール実行（[`crate::tools`]）の猶予定数とテスト用注入型（ADR-300）。
//!
//! 本番の既定定数は一切変更せず、`#[cfg(test)]` からのみ短縮猶予を注入できるようにする。

use std::time::Duration;

/// `run_streaming`・`terminate_group` で SIGTERM のあと SIGKILL まで待つ時間（docs/architecture.md §5）。
pub(crate) const STREAM_TERM_GRACE: Duration = Duration::from_secs(5);
/// `run_streaming` で親プロセスが終わったあともパイプを開いたままの子孫が残っているときに、SIGKILL まで待つ時間。
pub(crate) const STREAM_EXIT_GRACE: Duration = Duration::from_secs(2);
/// `run_streaming`・`terminate_group` で SIGKILL のあとパイプの閉じを待つ上限（または SIGKILL 起動失敗時の再試行上限）。
pub(crate) const STREAM_LINGER_GRACE: Duration = Duration::from_secs(2);
/// 親未回収のまま送った 1 回目の SIGKILL の瞬間に `fork()` 中だった子孫が取りこぼされた場合、
/// 親を回収する前にもう 1 回だけ SIGKILL を送るまでの待機時間。
pub(crate) const REKILL_INTERVAL: Duration = Duration::from_millis(150);
/// `run_binary` 系で SIGTERM のあと SIGKILL まで待つ時間・終了後にパイプが残っているときの猶予（docs/architecture.md §5）。
pub(crate) const KILL_GRACE: Duration = Duration::from_secs(2);

/// `run_streaming_with` の各種猶予時間。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamGrace {
    pub(crate) term: Duration,
    pub(crate) exit: Duration,
    pub(crate) linger: Duration,
    pub(crate) rekill: Duration,
}

impl StreamGrace {
    pub(crate) const DEFAULT: Self = Self {
        term: STREAM_TERM_GRACE,
        exit: STREAM_EXIT_GRACE,
        linger: STREAM_LINGER_GRACE,
        rekill: REKILL_INTERVAL,
    };
}

/// `run_binary_with` の猶予時間（`run_binary` 系は再送を監視刻みで行うため `kill` のみを持つ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BinaryGrace {
    pub(crate) kill: Duration,
}

impl BinaryGrace {
    pub(crate) const DEFAULT: Self = Self { kill: KILL_GRACE };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本番の既定猶予定数がテスト高速化で意図せず変更されていないことを保証する。
    #[test]
    fn production_grace_defaults_are_unchanged() {
        assert_eq!(STREAM_TERM_GRACE, Duration::from_secs(5));
        assert_eq!(STREAM_EXIT_GRACE, Duration::from_secs(2));
        assert_eq!(STREAM_LINGER_GRACE, Duration::from_secs(2));
        assert_eq!(REKILL_INTERVAL, Duration::from_millis(150));
        assert_eq!(KILL_GRACE, Duration::from_secs(2));
        assert_eq!(
            StreamGrace::DEFAULT,
            StreamGrace {
                term: Duration::from_secs(5),
                exit: Duration::from_secs(2),
                linger: Duration::from_secs(2),
                rekill: Duration::from_millis(150),
            }
        );
        assert_eq!(
            BinaryGrace::DEFAULT,
            BinaryGrace {
                kill: Duration::from_secs(2),
            }
        );
    }
}
