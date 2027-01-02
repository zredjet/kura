---
id: ADR-299
title: ドキュメント 2 層化・仕様 ID 自動索引・AI ブリーフ CLI と IPC ファサード統一
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-IPC-001
  - SPEC-IPC-002
  - SPEC-IPC-003
  - SPEC-IPC-004
related_paths:
  - docs/decisions.md
  - docs/current/README.md
  - docs/current/workspace-build-test.md
  - docs/current/ipc-boundaries.md
  - docs/archive/README.md
  - scripts/docs-index.mjs
  - scripts/docs-index.test.mjs
  - scripts/docs-brief.mjs
  - scripts/docs-brief.test.mjs
  - src/ipc/queryConstants.ts
  - src/ipc/bench.ts
  - CLAUDE.md
  - package.json
---

# ADR-299: ドキュメント 2 層化・仕様 ID 自動索引・AI ブリーフ CLI と IPC ファサード統一

## 判断

1. **ドキュメントを「現行仕様（`docs/current/`）」と「決定履歴（`docs/decisions/`）」の 2 層へ分離する**：
   - 従来の `docs/decisions.md`（変更回数 264 回・全リポジトリ最多、ADR-01〜296）を冒頭案内追記のうえで **R7（ハッシュ凍結）** し、ADR-297 以降は 1 件 1 ファイル（YAML フロントマター付き・300 行以内）の `docs/decisions/NNNN-<slug>.md` に起票する。
   - 現行の運用仕様・不変条件は `docs/current/<topic>.md`（各 300 行以内、`SPEC-<DOMAIN>-NNN` ID 付き）に要約し、過去の議論や廃止記録は `docs/archive/` へ退避する。まずは開発基盤（`workspace-build-test.md`）と IPC 境界（`ipc-boundaries.md`）の 2 本をパイロット導入し、既存の大型仕様書（`editing.md`・`architecture.md` 等）は段階的に移管する。
2. **仕様 ID 逆引き索引と整合検証 CLI（`scripts/docs-index.mjs`）を導入する**：
   - バッククォート・エスケープ考慮の表パーサにより、旧 `docs/decisions.md` の全 296 行（2 列行の `ADR-173`/`ADR-227`、数式内 `|` の 17 行、`\|` エスケープの 9 行を含む）を欠落ゼロで解析し、新形式 ADR と統合した `docs/decisions/INDEX.md` および `docs/current/SPEC_INDEX.md` を決定的に生成する。
   - `pnpm run docs:check`（`--check` モード）は、索引鮮度・ADR ID 重複ゼロ・構造化 ADR の `superseded_by` 実在＆非循環・`related_paths` 全実在・コード／テスト内 `SPEC-*` タグの実在＆`active` 性を 1 秒未満で検証し、`/verify` と CI `frontend` ジョブで強制する。生成索引ファイル自身は R1 と `SPEC-*` 逆引き走査から除外する。
3. **AI / 開発者向け最小ブリーフ CLI（`scripts/docs-brief.mjs`）を導入する**：
   - 変更ファイル指定、`--diff`（ステージ済・未ステージ・未追跡）、`--base <ref>`（`merge-base..HEAD`）から該当する現行仕様・有効 ADR・ラチェット上限・関連テストを 2〜5 KB の Markdown ブリーフへ合成し、巨大 docs の全量読込を不要にする。
4. **フロントエンドの IPC 境界を 100% `src/ipc/` ファサード経由へ統一する（`SPEC-IPC-001`〜`004`）**：
   - `src/ipc/`・`src/dev/` 外に残っていた 11 件の `src/ipc/bindings.ts` 直接 import をすべて解消した。
   - 複数テストで丸ごとモックされている `src/ipc/search.ts` との衝突を避けるため、`QUERY_FIELD_NAMES`・`QUERY_SYMBOLS` は純粋定数モジュール `src/ipc/queryConstants.ts` へ分離した（`SPEC-IPC-002`）。
   - `commands.benchReport` は `commands` 全体を再公開せず専用ラッパー `src/ipc/bench.ts` に閉じ込めた（`SPEC-IPC-003`）。残る 7 件の型 import は既存の `recipes.ts`・`import.ts`・`edit.ts`・`player.ts`・`asset.ts` から再エクスポートした。

## 検討した代案

- `docs/decisions.md` の既存 296 行を 296 ファイルへ一括分割する案：git blame の断絶と移行コストが大きく、検索性は `INDEX.md` 自動生成で十分に確保できるため凍結＋新形式併用とした。
- `QUERY_FIELD_NAMES` を `src/ipc/search.ts` から再エクスポートする案：`App.test.tsx` 等 5 テストが `vi.mock('../../ipc/search', () => ...)` で丸ごとモックしており即座に破壊するため却下。
