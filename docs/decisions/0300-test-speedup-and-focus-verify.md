---
id: ADR-300
title: テスト実時間待機圧縮と履歴検証付きクロススタック・フォーカス検証
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-DEV-005
related_paths:
  - crates/kura-core/src/tools_grace.rs
  - crates/kura-core/src/tools.rs
  - crates/kura-core/src/download/job.rs
  - crates/kura-core/src/download/job_tests.rs
  - scripts/verify-focus-map.json
  - scripts/verify-focus.mjs
  - scripts/eval-verify-focus.mjs
  - scripts/verify-focus.test.mjs
  - package.json
---

# ADR-300: テスト実時間待機圧縮と履歴検証付きクロススタック・フォーカス検証

## 判断

1. **`tools.rs` と `download::job` の実時間待機をテスト時注入（`BinaryGrace` / `StreamGrace`）で圧縮する**：
   - 本番既定定数（`KILL_GRACE = 2s`, `STREAM_TERM_GRACE = 5s`, `STREAM_EXIT_GRACE = 2s`, `STREAM_LINGER_GRACE = 2s`, `REKILL_INTERVAL = 150ms`）は一切変更せず、定数不変ユニットテストで保護する。
   - `crates/kura-core/src/tools_grace.rs` へ `BinaryGrace` と `StreamGrace` を切り出し（`tools.rs` の R1 基準 1,951 行を悪化させない）、`#[cfg(test)]` 経由で個別テストおよび `DownloadHandler::with_stream_grace(...)`（プロセスグローバル禁止）から注入可能にした。
   - 実子プロセス・グループ kill・低速コンシューマ検証の品質を維持したまま、`tools::tests` 全体（42 件）を約 20s 帯から約 4.5s 帯へ短縮し、並列負荷下でのフレークゼロを確認した。
2. **クロススタック・フォーカス検証 CLI（`verify:focus` / `verify:changed`）と履歴評価器（`eval-verify-focus.mjs`）を導入する**：
   - `scripts/verify-focus-map.json` に全 16 ドメインの Rust / Vitest / Swift / 検査対応表と、横断ハブ変更時の強制フル `/verify` エスカレーション一覧を定義する。
   - `scripts/verify-focus.mjs` は Rust（`running 0 tests` / 合計 0 passed）・Vitest の **0 件実行を必ず失敗扱い** とし、フィルタミスによる偽合格を防ぐ。`--base` 指定時はコミット差分とワーキングツリー変更の和集合を対象にする。
   - `scripts/eval-verify-focus.mjs`（`pnpm run verify:eval-focus`）で過去コミット（`git log -M`）の直接選択 Recall とエスカレーション率を分離計測し、全グロブの実在一致チェック（`scripts/verify-focus.test.mjs`）とともに回帰監視する（直接 Recall 33/33 = 100.0%）。
   - フォーカス検証は開発反復専用であり、コミット・PR 前の最終フル `/verify` は一切省略しない。

## 検討した代案

- `tools.rs` の本番定数自体を環境変数で短縮する案：本番挙動や外部ツールの異常時終了保証へ影響するリスクがあるため却下し、`#[cfg(test)]` 限定の構造体注入を採用した。
- テスト実行を単純に並列度変更だけで高速化する案：単一テスト 20 秒超のロングテール（クリティカルパス）は並列度で縮まないため、待機猶予の安全な注入が必要だった。
