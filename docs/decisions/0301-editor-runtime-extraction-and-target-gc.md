---
id: ADR-301
title: エディタ実行層クレート分離（kura-edit-contract / kura-editor-runtime）と target/incremental 安全 GC
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-DEV-001
  - SPEC-DEV-003
  - SPEC-EDIT-004
related_paths:
  - Cargo.toml
  - crates/kura-edit-contract/
  - crates/kura-editor-runtime/
  - crates/kura-core-test-support/
  - crates/kura-core/src/edit/
  - scripts/check-ratchet.mjs
  - scripts/check-ratchet.test.mjs
  - scripts/target-gc.mjs
  - scripts/target-gc.test.mjs
  - scripts/check-engine-features.sh
  - scripts/check-test-budgets.mjs
  - .github/workflows/ci.yml
---

# ADR-301: エディタ実行層クレート分離（`kura-edit-contract` / `kura-editor-runtime`）と `target/incremental` 安全 GC

## 判断

1. **対話型エディタ実行層を `kura-core` から 2 段構成で分離する**：
   - **`crates/kura-edit-contract`**：ゼロ DB・ゼロ `kura-core` 依存の共有契約（`ActiveEditor`＋`into_any_arc`、`Reservation`、タイル・レイヤ・トリム純粋契約型と検証ヘルパ）。`#![forbid(unsafe_code)]`・Linux 互換・`--no-default-features` で `specta` 非混入。
   - **`crates/kura-editor-runtime`**：旧 `kura-core/src/edit/editor/` 本番コード（約 48K 行）を移設。`kura-core` 側の必要入口は `kura_core::edit::host` に集約し、`src-tauri` と `kura-devtools` から直接参照する（`kura-core` に互換再公開を残さず、`kura-core` → `kura-editor-runtime` 逆方向依存を R6 で禁止）。ワークスペースルート `clippy.toml` を継承し `#![forbid(unsafe_code)]`・Linux 互換を維持する。
   - **`crates/kura-core-test-support`**：`kura-core` 公開 API 上のテスト支援クレート。`kura-editor-runtime` の `[dev-dependencies]` 専用とし、`kura-core` 自身へ feature 追加や二重コンパイルを持ち込まない。`#[cfg(test)]` フック依存のホワイトボックステストは `kura-core` に維持し、不動資産 `crates/kura-core/tests/vectors/` は移動せず相対参照する。
2. **構造ラチェット R5/R6/R8 と CI を同時拡張する**：
   - R5 を新クレートへ拡大、R6 に全ワークスペース本番マニフェスト（`[build-dependencies]`・ターゲット依存・リネーム依存含む）に対する `kura-core-test-support` / `kura-test-support` 非混入と逆方向依存禁止を追加。
   - R8 として `crates/kura-editor-runtime/src/` 本番コード内の `rusqlite`・`kura_core::db`・`Connection`・`Library` 結合参照数（15 ファイル）を凍結し、純減のみ許可する。
   - CI の `minimal` ジョブで全 Linux 互換クレートの `--no-default-features` と `cargo tree -i specta` 非混入を fail-closed 検査し、`core` ジョブへ新クレートと `KURA_FFMPEG_REQUIRED=1` を組み込んだ。
3. **`target/debug/incremental/` 限定の安全 GC（`scripts/target-gc.mjs`）を導入する**：
   - 独自削除による `.fingerprint` 破損を防ぐため削除対象を `target/debug/incremental/` のみに限定する（`deps/` は `cargo sweep` に委任）。
   - 全祖先シンボリックリンク検証、全 `.cargo*lock*` の `flock(LOCK_EX|LOCK_NB)` 取得＆保持下での `dir_fd` + `O_NOFOLLOW` 削除（TOCTOU 排除・fail-closed）、および付随 `s-<id>.lock` 片付けを単体テストで保証する。

## 検討した代案

- `kura-core` に `test-support` feature を足してテスト支援を共有する案：`--workspace` 時に feature 集合が分裂し `kura-core` が二重コンパイルされるため却下し、独立クレート `kura-core-test-support` とした。
- `target-gc.mjs` で `target/debug/deps/` も独自削除する案：Cargo 内部の `.fingerprint` 参照と複数版依存を壊す危険が高いため `incremental/` 専用に限定した。
