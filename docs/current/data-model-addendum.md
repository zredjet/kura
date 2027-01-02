---
id: data-model-addendum
title: データモデル現行追記・スキーマ変更台帳
status: active
updated: 2027-01-02
spec_ids:
  - SPEC-DATA-001
adrs:
  - ADR-303
related_paths:
  - docs/data-model.md
  - crates/kura-core/migrations/
  - crates/kura-core/src/db/
  - .claude/rules/database.md
---

# データモデル現行追記・スキーマ変更台帳

## `SPEC-DATA-001`: 現行スキーマ変更の追記規約

- `docs/data-model.md` は 0001〜現行ベースラインまでのスキーマ正本として R9（追記禁止）で凍結する。
- 今後の新規マイグレーション（`crates/kura-core/migrations/NNNN_*.sql`）を追加する際は、既存の適用済みマイグレーションを一切改変せず、追加テーブル・列・索引・トリガ・`ledger::REFERRERS` 変更点を本書（`docs/current/data-model-addendum.md`）へ追記する。
- 既存のコア不変条件（`PRAGMA journal_mode=WAL`、`foreign_keys=ON`、単一ライター、台帳 7 系統参照、`ingest_exclusive` → `ledger::announce` → FS 配置/削除 → 登録/解放＋`clear_pending` の 2-Tx クラッシュ復旧プロトコル）は `docs/data-model.md` §2〜§5 および `.claude/rules/database.md` を引き続き正本とする。
