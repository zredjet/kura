//! `kura-engine` の結合・ゴールデン・適合・性質テストスイート用クレート（ADR-297）。
//!
//! ゴールデン・フィクスチャ・共有ベクタの実体パス（`crates/kura-engine/goldens*`・`fixtures/`・`tests/vectors/`）は
//! `scripts/check-goldens-append-only.sh` の保護対象であるため動かさず、[`engine_root`] から参照する。

#![forbid(unsafe_code)]

use std::path::PathBuf;

/// 保護資産（`goldens*`・`fixtures`・`tests/vectors`）および `kura-engine/src` のルートディレクトリを返す。
pub fn engine_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../kura-engine")
}
