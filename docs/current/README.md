# 現行仕様（`docs/current/`）

このディレクトリには、開発者・AI が「いま守るべき仕様と不変条件」を最小コストで参照できるよう、
トピックごとに **300 行以内** で整理した現行仕様を置きます（ADR-299）。

- **自動生成索引**：[`SPEC_INDEX.md`](SPEC_INDEX.md)（`pnpm run docs:index` で生成・`pnpm run docs:check` で鮮度検証）
- **最小ブリーフ抽出**：`pnpm run docs:brief -- <ファイル...>` または `pnpm run docs:brief -- --diff`
- **設計判断の履歴**：ADR-297 以降は [`../decisions/INDEX.md`](../decisions/INDEX.md)（ADR-01〜296 は凍結済み [`../decisions.md`](../decisions.md)）
- **既存の大型仕様書**：`docs/editing.md`・`docs/architecture.md`・`docs/data-model.md`・`docs/playlists.md` 等は引き続き正本として有効であり、変更頻度の高い領域から段階的に `docs/current/` へ要約・移管します。

## 規約

1. 各ファイル先頭に YAML フロントマター（`id`, `title`, `status`, `updated`, `spec_ids`, `adrs`, `related_paths`）を記載する。
2. 本文中で不変条件に `SPEC-<DOMAIN>-NNN` の ID を付与し、対応するテストやスクリプトのコメントに同 ID を記す。
3. 仕様書を変更したら `pnpm run docs:index` で `SPEC_INDEX.md` を更新する（R1 の行数上限 300 行以内を維持）。
