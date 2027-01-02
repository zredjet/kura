//! エディタ実行層（`kura-editor-runtime`）向けに明示公開する `kura-core` ホスト境界（ADR-301）。
//!
//! `kura-editor-runtime` は本モジュールおよび `kura-edit-contract` を通じて `kura-core` の
//! 基盤サービス（エンジンランタイム・予算・PCM・台帳・保存・ML アセット等）を利用する。

pub use super::batch::facts_of;
pub use super::from_engine;
pub use super::services::Sam2CacheUseGuard;
pub use crate::asset::pcm::acquire as acquire_pcm_budget;
pub use crate::project::sync_status::{O_NOFOLLOW, O_NONBLOCK};
