---
name: verify
description: Rust とフロントの整形・lint・型チェック・テストをまとめて実行し、結果を要約する。作業の完了前、コミット前、「チェックして」と依頼されたときに使う。
---

用途に応じて 2 段階で使い分ける。失敗したら修正してから次へ進む。修正できない失敗は原因と対処案を報告する。

## 1. 開発中の軽量確認（Quick Dev Check）

編集中のフィードバック用。変更した範囲に絞って素早く回す。

- 開発反復時はクロススタック・フォーカス検証 `pnpm run verify:focus <domain...>` または `pnpm run verify:changed` を使える（横断ハブ変更時は自動的にフル `/verify` へエスカレーション）。
- Rust: 変更したクレート限定の `cargo check -p <crate>` / `cargo test -p <crate>`
- Front: `pnpm run typecheck`（インクリメンタル約 1 秒）と変更関連の `pnpm exec vitest run <file>`

## 2. コミット・PR 前のフル確認（Full `/verify` — 必須）

**Track A (Rust)** と **Track B (Frontend)** を並列で実行する（ツールの並列呼び出し、またはシェルのバックグラウンド実行＋`wait`）。実行前に `src/ipc/generated/*.ts` 全ファイルの決定論的マニフェストハッシュを記録しておく：
`BEFORE=$(node scripts/ipc-manifest-hash.mjs)`

- **Track A (Rust / Swift)**:
  - `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && pnpm run verify:rust -- --check-bindings-fresh`（`scripts/verify-rust.mjs` による 2 レーン隔離並列実行＋全件パリティ検査＋非破壊バインディング鮮度検査＋`--doc`。直列比較したい場合は `pnpm run verify:rust -- --serial --check-bindings-fresh`）
  - 続けて 2 MiB デバッグスタック前提の再帰深度テスト 5 件を `opt-level = 0` で厳密件数検証する：
    `scripts/check-debug-stack.sh`
  - macOS 環境では Swift ヘルパー単体テストも実行する：
    `swift test --package-path crates/kura-mac/swift`
  - `cargo fmt` が失敗したら `cargo fmt --all` を実行して再確認する。
  - macOS 以外の環境で `kura-mac` や `src-tauri` がビルドできない場合は、`kura-engine`・`kura-test-support`・`kura-engine-tests`・`kura-core`・`vorbis-tables`・`aac-tables` のテストに切り替え、その旨を明記する。
- **Track B (Frontend / 構造・文書検査)**:
  - `pnpm run format:check && pnpm run lint && pnpm run typecheck && pnpm test && pnpm run ratchet:check && pnpm run docs:check && pnpm run licenses:check`
  - `format:check` が失敗したら `pnpm run format`、`docs:check` が索引鮮度で失敗したら `pnpm run docs:index`、`licenses:check` は macOS 専用（`about.toml`）のため非 macOS では省略する。失敗時は `pnpm run licenses` で `THIRD_PARTY_LICENSES.md` を作り直す（`cargo-about` がなければ `cargo install --locked cargo-about`）。
  - 各コマンドは互いに独立なので、必要に応じ Track B 内でも並列化してよい。

**合流後ガード（必須・`SPEC-IPC-004`）**: 両トラック終了後に `AFTER=$(node scripts/ipc-manifest-hash.mjs)` を取り、`[ "$BEFORE" != "$AFTER" ]` の場合は Track B の成否を問わず `pnpm run typecheck && pnpm test && pnpm run ratchet:check && pnpm run docs:check`（および Track B で短絡スキップされた残り検査）を再実行して鮮度を保証する（`export_bindings()` は同じディレクトリの一時ファイルからの `rename` で変更ファイルのみ原子的に置き換える）。

任意メンテ: ローカルの `target/` 肥大化を防ぐため、`pnpm run target:gc`（`target/debug/incremental/` の安全回収）や `cargo sweep --time 7`（`deps/` の整理）を使ってよい。

最後に次の形で 5 行以内に報告する：

```
verify: OK / NG
Rust: fmt ✓ clippy ✓ test ✓（N 件）
Front: format ✓ lint ✓ typecheck ✓ test ✓（N 件） licenses ✓
修正したこと: …
残課題: …
```
