//! Kura の OS 非依存なドメインロジック（DB、取り込み、検索、ユニット、プレイリスト、ジョブ）。
//!
//! macOS 固有の処理は `kura-mac`、OS 固有 POSIX `dirfd` / `open` フラグ / パス別名正規化は
//! `kura-fs-os` へ隔離し、このクレートには `cfg(target_os)` と `unsafe` を一切書かない（ADR-305）。

#![forbid(unsafe_code)]

pub mod analysis;
pub mod asset;
pub mod capture;
pub mod codec_ext;
pub mod credits;
pub mod db;
pub mod download;
pub mod edit;
pub mod entries;
pub mod error;
pub mod export;
pub mod folders;
pub mod import;
pub mod items;
pub mod jobs;
pub mod library;
pub mod media;
pub use kura_ml_models as ml_models;
pub mod ml_worker;
pub mod near_dup;
pub mod playback;
pub mod playlist;
pub mod project;
pub mod query;
pub mod queue;
pub mod random;
pub mod serve;
pub mod settings;
pub mod smart;
pub mod tags;
pub mod text;
pub mod time;
pub mod tools;
pub(crate) mod tools_grace;
pub mod unit;

pub use error::{CoreError, Result, UpgradeError};
