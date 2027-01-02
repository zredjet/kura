---
id: ADR-304
title: IPC 配線 SSOT・ja 辞書解体・独立永続互換ロック・UI 階層宣言
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-IPC-001
  - SPEC-IPC-004
related_paths:
  - src-tauri/src/ipc_registry.rs
  - src-tauri/src/lib.rs
  - src-tauri/src/ipc_split/domains.rs
  - src-tauri/src/ipc_split/mod.rs
  - src/ipc/edit.ts
  - src/i18n/ja/
  - crates/kura-engine/tests/compat/ops_compat.lock.json
  - crates/kura-engine/src/ops/compat_lock_tests.rs
  - src/features/editor/opPresentation.ts
  - src/features/editor/opPresentation.test.ts
  - .github/workflows/ci.yml
---

# ADR-304: IPC 配線 SSOT・ja 辞書解体・独立永続互換ロック・UI 階層宣言

## 背景

Wave 3 の摩擦台帳で上位に現れた変更ホットスポット（`src/i18n/ja.ts` 39 回、`src-tauri/src/lib.rs` 31 回、`src/ipc/edit.ts` 29 回、`opsCatalog.test.ts` 25 回）には以下の構造課題があった：
- Tauri コマンド 227 件が `src-tauri/src/lib.rs`（`collect_commands![]`）と `src-tauri/src/ipc_split/domains.rs`（`command_domain()`）の 2 箇所へ二重登録されており、`export_bindings` テストにチェックアウト非破壊の鮮度検査モードがなかった。
- `src/i18n/ja.ts` が 4,846 行の全辞書を単一オブジェクトへ集約し、起動チャンク（`result-*.js` 188 KB）へエディタ用辞書（`ja/editor/*` 2,380 行）と遅延ワークフロー辞書（`ja/workflows.ts` 1,050 行）を巻き込んでいた。
- `kura-engine` の操作互換性を配線 SSOT とは独立に検証する永続互換ロックが存在せず、UI 専用パネル一覧も `ImageOpBody.tsx` と `OpsPanel.tsx` に散在していた。

## 決定

1. **IPC コマンド配線 SSOT（`src-tauri/src/ipc_registry.rs`）と非破壊鮮度検証**：
   - 生識別子タプル `("domain", module, func)` の単一表 `with_ipc_commands!` から `collect_commands()` と `command_domain()` を同時生成する（ドメイン内順序は `SPEC-IPC-004` 維持のため保持）。
   - `KURA_CHECK_BINDINGS_FRESH=1` 指定時は `verify_generated_dir_fresh` でチェックアウトを変更せず 31 ファイルの完全一致を検査する。
   - `src/ipc/edit.ts`（676 行）を `src/ipc/edit/{types,session,tools}.ts` へ分割し、`src/ipc/edit.ts` は薄い再エクスポート窓口へ縮小する。
2. **`src/i18n/ja.ts` モノリシックバレルの撤去（TS 所有維持）**：
   - 日本語辞書は TypeScript 所有を維持（日本語文言修正で Rust 再ビルドを起こさない）し、`src/i18n/ja/kinds.ts`・`src/i18n/ja/editor/timeField.ts`・`src/i18n/ja/workflows/{projects,export,credits,downloads,recipes,nearDup}.ts` へ細粒度分割して全 312 ファイルから直接 import へ移行、`src/i18n/ja.ts` と `src/i18n/ja/workflows.ts` を廃止する。
   - 実測により `dist/assets/result-*.js` は **188 KB → 13.3 KB（-93%）** へ縮小し、`editor-*.js`（81.8 KB）は起動チャンクから完全分離された。
3. **独立永続互換ロック（`crates/kura-engine/tests/compat/ops_compat.lock.json`）**：
   - `Registry::all()` ベースで全 Op の `lifecycle`・`migrated`・完全な `Signature`・`append_field`・永続パラメータ型/範囲/列挙値/既定値・代表 `examples()` JSON の `resolve`/`parse`/`infer` プローブをロックし、非永続 UI メタデータ（`origin`/`binds`/`hidden`）は除外、正規 `current -> legacy/retired` および `migrate` 遷移は許可する。
   - Ubuntu push/PR CI（default および `--no-default-features`）でベースコミットのロックに対する非破壊検査を常時実行する。
4. **実 UI 3 階層宣言（`src/features/editor/opPresentation.ts`）**：
   - 本体置換 6 操作・フィールド併用 3 操作・専用ツール面の 3 階層を `opPresentation.ts` に一元化し、`ImageOpBody.tsx`・`OpsPanel.tsx` の描画分岐と `opPresentation.test.ts` の全カタログ不変条件（フォールバックなしの辞書完備・再帰的有限性・可視性分割・`editableSpec` 整合）を単一ソース化した。
