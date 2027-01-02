---
id: ipc-boundaries
title: フロントエンド IPC 境界と bindings.ts アクセス規約
status: active
updated: 2027-01-02
spec_ids:
  - SPEC-IPC-001
  - SPEC-IPC-002
  - SPEC-IPC-003
  - SPEC-IPC-004
adrs:
  - ADR-298
  - ADR-299
related_paths:
  - src/ipc/
  - .claude/rules/frontend.md
  - .claude/skills/verify/SKILL.md
---

# フロントエンド IPC 境界と `bindings.ts` アクセス規約

## `SPEC-IPC-001`: `src/ipc/` ファサード経由の原則（R4 で強制）

- `src/ipc/bindings.ts` は `tauri-specta` が自動生成する低レベルバインディングであり、手動編集禁止。
- `src/ipc/` と開発用自己点検 `src/dev/` 以外のすべての `src/**/*.{ts,tsx}` から `bindings.ts` を直接 import してはならない（型のみの `import type` を含む）。
- 構造ラチェット R4（`scripts/check-ratchet.mjs`）が静的・動的 import ともに 0 件であることを `/verify` と CI で強制する。
- 新たな DTO 型・定数・コマンドを画面やストアから参照するときは、対応するドメインファサード（`src/ipc/<domain>.ts`）から再エクスポートまたは薄いラッパー関数として公開する。

## `SPEC-IPC-002`: モック非衝突の純粋定数モジュール分離

- テストで丸ごとモックされる IPC コマンドモジュール（例：`src/ipc/search.ts`）に純粋定数（`QUERY_FIELD_NAMES`・`QUERY_SYMBOLS` 等）を同居させない。
- 定数表は `src/ipc/kinds.ts` や `src/ipc/queryConstants.ts` のようにコマンド呼び出しを持たない独立モジュールとして切り出し、テストモックの破壊を防ぐ。

## `SPEC-IPC-003`: 計測コマンド専用ラッパー（`src/ipc/bench.ts`）

- `commands` オブジェクト全体を画面側へ再公開しない。スクロール計測などのログ送信用 IPC（`commands.benchReport`）は `src/ipc/bench.ts` の専用ラッパー `benchReport(name, result)` に閉じ込め、計測失敗で画面処理を止めない非例外契約を維持する。

## `SPEC-IPC-004`: `/verify` 合流後の `bindings.ts` 鮮度ガード

- `/verify` で Rust テストとフロント検査を並列実行する際、実行前に `git hash-object src/ipc/bindings.ts` を記録し、両トラック終了後にハッシュ変化を検出した場合は `pnpm run typecheck && pnpm test` を再実行して型とテストの鮮度を保証する。
