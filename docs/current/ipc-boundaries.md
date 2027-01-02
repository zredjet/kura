---
id: ipc-boundaries
title: フロントエンド IPC 境界と生成バインディング（src/ipc/generated/）アクセス規約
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
  - ADR-302
  - ADR-304
related_paths:
  - src/ipc/
  - src-tauri/src/ipc_registry.rs
  - src-tauri/src/dto/
  - src-tauri/src/ipc_split/
  - .claude/rules/frontend.md
  - .claude/skills/add-command/SKILL.md
  - .claude/skills/verify/SKILL.md
---

# フロントエンド IPC 境界と生成バインディング（`src/ipc/generated/`）アクセス規約

## `SPEC-IPC-001`: `src/ipc/` ファサード経由の原則（R4 で強制）とコマンド登録 SSOT

- Tauri コマンドの登録は `src-tauri/src/ipc_registry.rs` の `with_ipc_commands!`（`("domain", module, func)` 単一表）を唯一の正とし、`specta_builder()` の `collect_commands![]` と `ipc_split::domains::command_domain()` の双方を自動展開する（ADR-304）。
- `src/ipc/generated/*.ts`（全 26 ドメイン＋`runtime.ts`・`common.ts`・`events.ts`・`constants.ts`・`editConstants.ts`）は `tauri-specta`＋`src-tauri/src/ipc_split/` が自動生成する低レベルバインディングであり、手動編集禁止（旧単一 `src/ipc/bindings.ts` は廃止）。
- `KURA_CHECK_BINDINGS_FRESH=1 cargo test -p kura-app --lib export_bindings` はチェックアウトを変更せず生成済み 31 ファイルの完全一致（欠落・余剰・1 バイト差分）を検証する。
- `src/ipc/` と開発用自己点検 `src/dev/` 以外のすべての `src/**/*.{ts,tsx}` から `src/ipc/generated/`（および旧 `bindings`）を直接 import してはならない（型のみの `import type` を含む）。
- 構造ラチェット R4（`scripts/check-ratchet.mjs`）が静的・動的 import・`vi.mock` ともに 0 件であることを `/verify` と CI で強制する。
- 新たな DTO 型・定数・コマンドを画面やストアから参照するときは、対応するドメインファサード（`src/ipc/<domain>.ts`）から再エクスポートまたは薄いラッパー関数として公開する。

## `SPEC-IPC-002`: モック非衝突・初期チャンク分離の純粋定数モジュール

- テストで丸ごとモックされる IPC コマンドモジュール（例：`src/ipc/search.ts`）に純粋定数（`QUERY_FIELD_NAMES`・`QUERY_SYMBOLS` 等）を同居させない。
- 起動用定数表は `src/ipc/generated/constants.ts`（`src/ipc/kinds.ts`・`src/ipc/queryConstants.ts` 経由）、エディタ専用巨大定数（`EDIT_OPS` 54.5 KB・`EQ_LIMITS`）は `src/ipc/generated/editConstants.ts` へ分離し、起動チャンクやモック境界を汚さない。

## `SPEC-IPC-003`: 計測コマンド専用ラッパー（`src/ipc/bench.ts`）

- `commands` オブジェクト全体を画面側へ再公開しない。スクロール計測などのログ送信用 IPC（`commands.benchReport`）は `src/ipc/bench.ts` の専用ラッパー `benchReport(name, result)` に閉じ込め、計測失敗で画面処理を止めない非例外契約を維持する。

## `SPEC-IPC-004`: `/verify` 合流後の `src/ipc/generated/` マニフェスト鮮度ガード

- `/verify` で Rust テストとフロント検査を並列実行する際、実行前後に `node scripts/ipc-manifest-hash.mjs` で `src/ipc/generated/*.ts` 全ファイルの決定論的 `(相対パス, sha256)` マニフェストハッシュ（シンボリックリンク・想定外ファイル・0 件はフェイルクローズ）を比較する。
- マニフェストハッシュが変化していた場合は、Track B の成否にかかわらず `pnpm run typecheck && pnpm test && pnpm run ratchet:check && pnpm run docs:check`（および短絡で未実行だった Track B 検査）を必ず再実行して型・テスト・索引の鮮度を保証する。
