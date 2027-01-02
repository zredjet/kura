---
id: ADR-298
title: Vitest 環境規約化・構造ラチェット R1〜R7・アドバイザリ時間予算・機能廃止手続き
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-DEV-003
  - SPEC-DEV-004
  - SPEC-DEV-005
  - SPEC-DEV-007
related_paths:
  - vite.config.ts
  - eslint.config.js
  - scripts/check-ratchet.mjs
  - scripts/check-ratchet.test.mjs
  - scripts/ratchet-baselines.json
  - scripts/ratchet-waivers.json
  - scripts/check-test-budgets.mjs
  - scripts/check-test-budgets.test.mjs
  - scripts/test-budgets.json
  - .claude/rules/frontend.md
  - .claude/rules/rust.md
---

# ADR-298: Vitest 環境規約化・構造ラチェット R1〜R7・アドバイザリ時間予算・機能廃止手続き

## 判断

1. **Vitest `jsdom` テストを `*.dom.test.ts` 命名規約へ統一する（`SPEC-DEV-004`）**：
   - `vite.config.ts` の手動配列 `JSDOM_TS_TESTS`（27 ファイル）を撤廃し、`.test.ts` に `@vitest-environment jsdom` を書いていた 2 ファイル（`playerActions.test.ts`・`themeStore.test.ts`）を含む計 **29 ファイル**を `*.dom.test.ts` へ改名した。
   - `node` プロジェクトは `src/**/*.dom.test.ts` を除外、`jsdom` プロジェクトは `src/**/*.test.tsx` と `src/**/*.dom.test.ts` を `setupFiles: ['./src/test/setup.ts']` 付きで実行する。
2. **構造ラチェット（`scripts/check-ratchet.mjs`）を `/verify` と CI `frontend` ジョブへ組み込む（`SPEC-DEV-003`）**：
   - 対象ファイルは `git ls-files --cached --others --exclude-standard`（未追跡含む・`.claude/**` 除外、CRLF 正規化）で列挙する。
   - **R1（行数）**：Rust 本番は `#[cfg(test)]` を除外して 800 行、Rust テスト 1,000 行、TS 本番 500 行、TS テスト 800 行、`docs/current/`・`docs/decisions/` 300 行。既存超過ファイルは `scripts/ratchet-baselines.json` で凍結し純増を禁止、`pnpm run ratchet:down` で縮小方向のみ更新する。自動生成物（`bindings.ts`・`THIRD_PARTY_LICENSES.md`・`INDEX.md`・`SPEC_INDEX.md`）、テーブルクレート、凍結資産は除外。
   - **R2（履歴名テスト禁止）**：新規の `m<N>_` / `Stage<N>` テスト追加を禁止（既存 32 件は凍結）。
   - **R3（Vitest 規約）**：`.test.ts` 内 `@vitest-environment jsdom` と `JSDOM_TS_TESTS` 再導入を禁止。
   - **R4（IPC 境界）**：`src/ipc/`・`src/dev/` 以外からの `bindings.ts` 直接 import を 0 件強制。
   - **R5（OS 非依存）**：エンジン系 3 クレートで `target_os = "macos"` を 0 件強制、`kura-core/src/` は既存 4 ファイル（Linux 互換 OS シム）のベースライン以下を維持。
   - **R6（テストハーネス非混入）**：`crates/kura-engine/src/` への非 `#[cfg(test)]` テスト支援ファイル混入を禁止し、`mod test_helpers;` の `#[cfg(test)]` ゲートを検査。
   - **R7（`docs/decisions.md` 凍結）**：SHA-256 ハッシュ一致と ADR-297 以降の行不在を強制。
   - **Waiver 制御**：`scripts/ratchet-waivers.json` は `rule`・`path`・`reason`・`expiresAt` 必須、最大 TTL 30 日、期限切れ／30 日超は失敗、有効中の waiver は毎回標準出力へ表示する。
   - `eslint.config.js` に `scripts/**/*.mjs`（`globals.node`）を追加し、保守スクリプト群も lint 対象とした。
3. **アドバイザリ・テスト時間予算を導入する（`SPEC-DEV-005`）**：
   - 安定版 Rust 1.99 の `libtest` は `--report-time` / `--format=json` をサポートしないため、`scripts/check-test-budgets.mjs` で標準出力の `finished in X.XXs`・Vitest `Duration`・`swift test` 時間を集計し `scripts/test-budgets.json` と比較するアドバイザリ運用とする（環境ジッターによる誤失敗を避けるため CI ハード失敗にはしない。1 マイルストーンあたりの `/verify` 純増目安は +15s 以内）。
4. **機能廃止・リタイア手続きを定める（`SPEC-DEV-007`）**：
   - 操作・コーデック等の契約資産は `docs/editing.md` §8.4（`legacy` / `RETIRED_DECODERS` / `RETIRED_ENCODERS`）に従う。内部開発機能や実験 UI を廃止する際は、(1) 新規 ADR に廃止理由と移行先を記録し旧 ADR の `superseded_by` を設定、(2) 関連 `docs/current/*.md` の `SPEC-*` ステータスを更新して参照を解消、(3) 実装・テストを削除したうえで `pnpm run ratchet:down && pnpm run docs:index` を実行、(4) `/verify` 全通過を確認してコミットする。

## 検討した代案

- 行数上限を一律ハードエラーにする案：既存 348 件の一斉分割は巨大なリスクを伴うため、既存凍結＋純増禁止のラチェット方式を採用。
- テスト時間予算を CI 必須ゲートにする案：共有ランナーの負荷変動で偽陽性が出やすいため、アドバイザリ報告＋`--strict` 任意実行とした。
