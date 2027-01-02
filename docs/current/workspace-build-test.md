---
id: workspace-build-test
title: ワークスペース構成・テスト高速化・構造ラチェット運用
status: active
updated: 2027-01-02
spec_ids:
  - SPEC-DEV-001
  - SPEC-DEV-002
  - SPEC-DEV-003
  - SPEC-DEV-004
  - SPEC-DEV-005
  - SPEC-DEV-006
  - SPEC-DEV-007
adrs:
  - ADR-297
  - ADR-298
  - ADR-300
  - ADR-301
related_paths:
  - Cargo.toml
  - crates/kura-engine/
  - crates/kura-test-support/
  - crates/kura-engine-tests/
  - crates/kura-edit-contract/
  - crates/kura-core/Cargo.toml
  - crates/kura-editor-runtime/
  - crates/kura-core-test-support/
  - scripts/check-debug-stack.sh
  - scripts/check-engine-features.sh
  - scripts/check-goldens-append-only.sh
  - scripts/check-ratchet.mjs
  - scripts/check-test-budgets.mjs
  - scripts/target-gc.mjs
  - scripts/verify-focus.mjs
  - vite.config.ts
  - eslint.config.js
  - .github/workflows/ci.yml
  - .claude/skills/verify/SKILL.md
---

# ワークスペース構成・テスト高速化・構造ラチェット運用

## `SPEC-DEV-001`: エンジン系・コア・エディタ実行層クレートの責務分離と不動資産

- **`crates/kura-engine/`**：編集コア本番コード（`testgen.rs`・`font_gen.rs`・`#[cfg(test)] pub(crate) mod test_helpers;` を含む）。非 `#[cfg(test)]` のテスト支援コードや結合テスト専用依存を持たない。
- **`crates/kura-test-support/`**：`testing::*`・`testfiles`・`model_build` を集約するテスト支援クレート。本番アプリ（`src-tauri`）の通常依存には入らない。`kura-engine` には `default-features = false` で依存し、`kura-core --no-default-features` や `fuzz/` に `specta` を漏らさない。
- **`crates/kura-engine-tests/`**：結合テスト一式（10 本の `[[test]]` バイナリ、`autotests = false`）。`suite.rs` の `every_test_file_is_built` が直下・サブディレクトリ（`codec_diff/`・`engine_unit_compat/`・`analysis/`）および `crates/kura-engine/tests/*.rs` の未登録・孤立を禁止する。
- **`crates/kura-edit-contract/`**：ゼロ DB・ゼロ `kura-core` 依存の共有契約（`ActiveEditor`・`Reservation`・純粋検証ヘルパ・タイル／レイヤ／トリム契約型）。`#![forbid(unsafe_code)]`・Linux 互換・`--no-default-features` で `specta` 非依存。
- **`crates/kura-editor-runtime/`**：対話型エディタ実行層（セッション・表示・タイル・音声・レイヤ・選択・ML 対話）。`kura-core` は本クレートへ一切依存せず（逆方向依存禁止）、`src-tauri` と `kura-devtools` が直接利用する。`#![forbid(unsafe_code)]`・Linux 互換・ワークスペースルート `clippy.toml` 継承。
- **`crates/kura-core-test-support/`**：`kura-core` 公開 API 上に構築するテスト支援クレート（`kura-editor-runtime` の `[dev-dependencies]` 専用。`kura-core` 自身や本番クレートの依存には入れない）。
- **不動資産**：`crates/kura-engine/goldens*`・`fixtures/`・`tests/vectors/` および `crates/kura-core/tests/vectors/`・`crates/kura-core/goldens-ffmpeg-args/` は移動・改変禁止（`scripts/check-goldens-append-only.sh`）。
- **決定性・安全性**：エンジン系 3 クレートは同一の `clippy.toml`（`rules::clippy_toml_matches_engine`）と `#![forbid(unsafe_code)]`（ヒープ計測 4 バイナリ除く）を維持し、`PartialValue::value()` は `pub(crate)` を守る（`rules::partial_value_does_not_expose_raw_value`）。

## `SPEC-DEV-002`: テスト時 `opt-level = 2` 最適化と `opt-level = 0` デバッグスタック保証

- ルート `Cargo.toml` の `[profile.test.package.kura-engine] opt-level = 2` により、`dev` プロファイル（`pnpm tauri dev`・`cargo check`）を `opt-level = 0` に保ったまま全テスト実行を高速化する。
- `kura-core` と `kura-engine-tests` の既定 feature は `default = ["specta", "kura-engine/default"]` として `--workspace` と feature 集合を完全一致させ、`kura-engine` の二重コンパイルを防ぐ。
- 2 MiB デバッグスタック前提の再帰深度テスト 5 件（SVG・`digest`・`doc`・`stateful`・`aseprite`）は `scripts/check-debug-stack.sh` により `opt-level = 0` で厳密件数検証（3 + 2 件）を `/verify` と CI で必ず実行する。

## `SPEC-DEV-003`: 構造ラチェット R1〜R8 と 30 日 Waiver

- `pnpm run ratchet:check`（`scripts/check-ratchet.mjs`）が R1（行数）・R2（履歴名テスト）・R3（Vitest 規約）・R4（IPC 境界）・R5（OS 非依存）・R6（テスト支援非混入・逆方向依存禁止）・R7（`docs/decisions.md` 凍結）・R8（`kura-editor-runtime` 本番コード内 DB/`Library` 結合参照数凍結）を検査し、`/verify` と CI `frontend` ジョブで強制する。
- 既存超過値は `scripts/ratchet-baselines.json` に凍結し、改善時は `pnpm run ratchet:down` で縮小方向のみ更新する。
- 例外が必要な場合は `scripts/ratchet-waivers.json` に `rule`・`path`・`reason`・`expiresAt`（最大 30 日先まで）を明記する。期限切れ・30 日超は失敗し、有効中は毎回標準出力に表示される。

## `SPEC-DEV-004`: Vitest `*.dom.test.ts` 命名規約

- DOM・ブラウザ API に依存する TS テストは `*.dom.test.ts`（コンポーネントは `*.test.tsx`）と命名し、`vite.config.ts` の `jsdom` プロジェクト（`setupFiles: ['./src/test/setup.ts']`）へ自動配分する。
- `.test.ts` への `// @vitest-environment jsdom` 記載および手動配列 `JSDOM_TS_TESTS` の再導入は R3 で禁止する。

## `SPEC-DEV-005`: アドバイザリ・テスト時間予算

- `scripts/check-test-budgets.mjs` と `scripts/test-budgets.json` により、Rust（バイナリ／スイート単位）・Vitest・Swift の実行時間を基準値と比較するアドバイザリ報告を提供する（環境ジッターによる誤失敗を避けるため CI ハード失敗にはしない）。
- 1 マイルストーンあたりの `/verify` 純増目安は **+15 秒以内** とする。

## `SPEC-DEV-006`: Swift `KuraMacTests` テスト編入

- macOS 環境の `/verify`（Track A）および CI `macos` ジョブ（`matrix.key == 'mac'`）で `swift test --package-path crates/kura-mac/swift` を必ず実行する。ビルド生成物 `/crates/kura-mac/swift/.build/` は `.gitignore` で除外する。

## `SPEC-DEV-007`: 機能廃止・リタイア手続き

- 編集操作・コーデックなど保存文書の再現契約に属する資産は `docs/editing.md` §8.4（`legacy` / `RETIRED_DECODERS` / `RETIRED_ENCODERS`）に従う。
- 開発用・実験用の内部機能や UI を廃止する際は、(1) 新規 ADR に廃止理由・移行先と `supersedes` を記録し、対象が構造化 ADR（ADR-297 以降）なら旧 ADR の `superseded_by` を更新する（凍結済みの ADR-01〜296 は編集せず、新 ADR の `supersedes` から `INDEX.md` へ逆引き表示する）、(2) `docs/current/*.md` の該当 `SPEC-*` とコード側タグを整理、(3) 実装・テスト削除後に `pnpm run ratchet:down && pnpm run docs:index` を実行、(4) `/verify` 全通過を確認する。
