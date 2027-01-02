---
id: roadmap
title: 現行ロードマップ・技術負債解消計画
status: active
updated: 2027-01-02
spec_ids:
  - SPEC-DEV-008
adrs:
  - ADR-303
related_paths:
  - docs/roadmap.md
  - scripts/check-ratchet.mjs
  - scripts/verify-rust.mjs
  - scripts/target-gc.mjs
  - scripts/friction-ledger.mjs
---

# 現行ロードマップ・技術負債解消計画

## `SPEC-DEV-008`: レガシー巨大文書 5 本の追記禁止（R9）と現行仕様への移行

- 過去の巨大文書 5 本（`docs/architecture.md`・`docs/data-model.md`・`docs/design.md`・`docs/editing.md`・`docs/roadmap.md`）は R9 ラチェット（行数および UTF-8 バイト数の純増禁止）で凍結し、過去マイルストーン・設計履歴のアーカイブ参照として扱う。
- 新規マイルストーン・技術負債計画の追記は本書（`docs/current/roadmap.md`）へ、新規スキーマ変更の追記は `docs/current/data-model-addendum.md` へ、個別設計判断は `docs/decisions/NNNN-<slug>.md` へ記載する。

## Wave 3 進行中施策（開発生産性・保守性向上）

1. **検証高速化・`target/` 予算管理・摩擦台帳修復・R9 文書凍結・Ubuntu CI 拡大**（ADR-303）
   - 2 レーン隔離並列 Rust テストランナー（`scripts/verify-rust.mjs`）とテンプレート DB 複製ヘルパ。
   - `scripts/target-gc.mjs` の `--check-budget` / `--sweep-deps` 統合。
   - `scripts/friction-ledger.mjs` の事前フィルタ・`mtimeMs` 降順・プライバシー安全キャッシュ修復。
2. **IPC 配線 SSOT 一元化・`ja` 辞書解体・独立永続互換ロック・UI 階層宣言**（ADR-304）
3. **`kura-fs-os` による R5=0＆`#![forbid(unsafe_code)]`・`EditorStorage` R8 整理・中止条件付き試行抽出**（ADR-305）
4. **`edit/batch.rs` Shadow ChangeSet Cleanroom 判断ロジック置換**（ADR-305）
