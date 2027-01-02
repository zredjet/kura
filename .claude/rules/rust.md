---
paths:
  - "crates/**/*.rs"
  - "src-tauri/**/*.rs"
---

# Rust のルール

- エラーは `kura-core` では `thiserror` の列挙型、Tauri 境界では `AppError { code, message }` に変換して返す。
- 本番コードで `unwrap()` / `expect()` / `panic!` を使わない。
- ログは `tracing`（`info!` / `warn!` / `error!`）。`println!` は使わない。
- async の中で SQLite・ハッシュ計算・大きなファイル I/O を直接呼ばない。`spawn_blocking` か専用スレッドへ。
- DB へのアクセスは `kura_core::db` 経由のみ。SQL は `prepare_cached` を使い、文字列連結で値を埋め込まない。
- 時刻は UTC の Unix ミリ秒（`i64`）で保存・受け渡しする。
- `kura-core`（ライブラリ本体）・`kura-ml-models`・`kura-editor-runtime` に `#[cfg(target_os)]` / `#[cfg(target_vendor)]` や `unsafe` を書かない（`#![forbid(unsafe_code)]`・R5=0・R6 で機械監視。`kura-core` の独立ワーカー bin 2 本にある `unsafe impl GlobalAlloc` のみ例外）。macOS 固有 API は `kura-mac`、POSIX 低水準 OS 差異（`open` フラグ・`dirfd`・パス別名正規化）は `std` 専用の `kura-fs-os` へ隔離する。
- `kura-editor-runtime` 本番コードから `Library` / `Db` / `rusqlite::Connection` を直接触らない（`kura_core::edit::storage::EditorStorage` 経由・R6/R8=0）。
- テストは同じファイル内の `#[cfg(test)] mod tests`、またはファイルが大きくなる場合は `#[cfg(test)] mod <name>_tests;` の別ファイルへ分離する（本番コードの行数ラチェット対象から切り離すため、非 `#[cfg(test)]` のテスト支援ファイルは `kura-test-support` へ置く。ADR-298）。DB を使うテストはインメモリ（`:memory:`）でマイグレーションを流してから行う。
- 公開関数には 1〜2 行の doc コメント（日本語可）を付ける。
- 新しい依存クレートを追加する前に、既存の依存で済まないか確認し、理由を作業報告に書く。
