//! `kura-engine` 向けのテスト支援・ファイル生成・ファズハーネス・ベンチワークロード（ADR-297）。
//!
//! 本番バイナリ（`kura-app` の非テストビルド、`kura-core` / `kura-mac` の本番コード）からは依存しない。

#![forbid(unsafe_code)]

use std::path::PathBuf;

pub mod model_build;
pub mod testfiles;
pub mod testing;

/// 保護資産（`goldens*`・`fixtures`・`tests/vectors`）のある `crates/kura-engine` ルートを返す。
pub fn engine_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../kura-engine")
}
