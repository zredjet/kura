//! OS 固有 POSIX ファイル記述子（`dirfd`）・`open` フラグ／errno 判定・パス別名正規化の
//! `std` 専用隔離クレート（ADR-305）。
//!
//! `kura-core` からすべての `#[cfg(target_os = ...)]` と `unsafe` FFI を取り除き、
//! `kura-core` 本体を `#![forbid(unsafe_code)]` かつ R5 = 0 に保つための最下層境界。
//! 外部クレート（`tracing` / `rusqlite` / `specta` 等）には一切依存しない。

#![deny(unsafe_code)]

#[allow(unsafe_code)]
pub mod dirfd;
pub mod open_flags;
pub mod path_alias;
