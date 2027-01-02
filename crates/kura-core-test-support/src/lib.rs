//! `kura-core` 公開 API 上に構築するテスト支援クレート（ADR-301）。
//!
//! `kura-editor-runtime` の `[dev-dependencies]` 専用。`kura-core` 自身の `[dev-dependencies]` や
//! 本番クレートの `[dependencies]` には絶対に追加しない（R6 ラチェットで強制）。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod env;
pub mod fake_backend;
pub mod fake_engine;
pub mod fake_tools;

pub use env::{
    DAY, EditTestEnv, TestClock, WAIT, add_audio, add_item, assert_consistent, assert_done,
    base_of, count, doc, files, flip, hash_of, head, insert_anchor_row, insert_item,
    install_fake_ready_model, one, render_png, render_value_png, result_of, sprite, staged, states,
    versions_of,
};
pub use fake_backend::FakeBackend;
pub use fake_engine::FakeEngineFactory;
pub use fake_tools::{FakeTools, script, sq, warm};
