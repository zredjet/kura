---
id: ADR-302
title: IPC ドメイン分割・フロントエンド遅延ロード・変更コスト台帳・編集仕様 2 層移管
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-IPC-001
  - SPEC-IPC-002
  - SPEC-IPC-004
  - SPEC-EDIT-001
  - SPEC-EDIT-002
  - SPEC-EDIT-003
  - SPEC-EDIT-004
  - SPEC-EDIT-005
  - SPEC-EDIT-006
  - SPEC-EDIT-007
  - SPEC-EDIT-008
  - SPEC-EDIT-009
  - SPEC-EDIT-010
related_paths:
  - src-tauri/src/dto/
  - src-tauri/src/ipc_split/
  - src/ipc/generated/
  - src/ipc/editConstants.ts
  - src/app/App.tsx
  - src/app/appMenu.ts
  - src/features/editor/editorKinds.ts
  - src/features/editor/editorMenuBridge.ts
  - src/features/editor/opsCatalogBridge.ts
  - src/features/editor/backboneGraph.ts
  - src/features/editor/lazyLoading.test.tsx
  - src/features/recipes/recipeMeta.ts
  - scripts/friction-ledger.mjs
  - scripts/friction-ledger.test.mjs
  - scripts/docs-index.mjs
  - scripts/docs-brief.mjs
  - docs/current/editing/
  - docs/editing.md
---

# ADR-302: IPC ドメイン分割・フロントエンド遅延ロード・変更コスト台帳・編集仕様 2 層移管

## 判断

1. **Rust `dto/` と TS `src/ipc/generated/*.ts` を 2 層 DAG ドメイン分割し、単一 `src/ipc/bindings.ts` を廃止する**：
   - `src-tauri/src/dto.rs`（3,037 行）を 11 個のドメインモジュール `src-tauri/src/dto/*.rs`（全ファイル R1 上限 800 行未満）へ分割し、`dto/mod.rs` から `pub use` で既存パスを維持する。
   - `src-tauri/src/ipc_split/{mod,domains,parse}.rs` で単一 `specta_builder()` 出力を安全解析し、全 26 ドメイン＋`runtime.ts`・`common.ts`（非循環）・`events.ts`・`constants.ts`・`editConstants.ts`（`EDIT_OPS` 54.5 KB＋`EQ_LIMITS` を分離）へ出力する。コマンド未到達の 75 型を自動＋明示アンカーで 100% 保護し、227 コマンド・6 イベント・7 定数・478 型の欠落ゼロ・重複ゼロ・無変更時 mtime 不変・未知コマンド時 fail-closed を単体テストで強制する。
   - `/verify` の `SPEC-IPC-004` ガードを `src/ipc/generated/*.ts` 全ファイルのソート済みマニフェストハッシュ比較へ拡張し、R1 除外・R4 禁止対象・ESLint・Prettier を一括更新した。
2. **フロントエンド遅延ロードで初期 JS チャンクを 2,284.53 KB → 415.52 KB（-81.8%、Rolldown 警告 0 件）へ縮小する**：
   - `editorSave.ts`・`editorStore.ts` は初期チャンク常駐として起動直後・閉鎖後の保存完了／失敗通知とウインドウ閉鎖ガードを維持する。
   - `editorKinds.ts` の `openEditor()` は `await import(...)` 前に同期で `reserveEditorOpen()`（前セッション終了・`openToken` 発行・`sessionSeq`／フォーカス記録・`phase: 'opening'`）を行い、完了後にトークンと `sessionSeq` を照合して連打・ライブラリ切替のレースを根絶する（ロード済み種類は同期高速経路）。
   - `editorMenuBridge.ts`・`opsCatalogBridge.ts`・`backboneGraph.ts`・`recipeMeta.ts`・`src/ipc/editConstants.ts`・`onLibraryReset` 登録により、初期チャンクおよび全 `modulepreload` チャンクから `imageStore`・`audioStore`・`toolStore`・`EDIT_OPS`・`ModelViewer` を完全に排除した。
   - `App.tsx` で `<Editor />`・`<Theater />`・各種オーバーレイ・サブビュー・モーダルシートを条件マウント＋`React.lazy` 化し、`<Suspense>` フォールバックの `data-*` 属性＋`useLibraryKeys.ts` のストア状態ガードで待機中のキー漏洩を防止、さらに `PlaybackController` が `<video>` 接続前の初回再生を保持して `attachVideo` 時に即再生開始する。5 項目の回帰テスト（`lazyLoading.test.tsx`）で保護する。
3. **ローカル変更コスト台帳（`scripts/friction-ledger.mjs`）を導入する**：
   - `realpath(ROOT)` 所属が確認できたセッションログのみをシンボリックリンク除外・サイズ上限付きで読み取り専用集計し、会話本文やリポジトリ外パスを一切出力せず追跡ファイル相対パスと数値指標のみを報告する（`pnpm run friction:report`）。
4. **`docs/editing.md` の運用仕様を `docs/current/editing/*.md`（`SPEC-EDIT-001`〜`010`）へ移管し、`docs:brief --feature` を拡張する**：
   - `docs-index.mjs` の共有再帰走査 `listCurrentSpecFiles`（シンボリックリンク fail-closed）でサブディレクトリ仕様に対応し、`docs-brief.mjs` に `--feature <domain>` と節ごと上限配分（4.5 KB 内で `verify:focus` コマンドと R1/R5/R8 上限を必ず保持）を導入した。

## 検討した代案

- `src/ipc/bindings.ts` を残したまま Vite の `manualChunks` のみで分割する案：単一ファイルの 54.5 KB 定数と全コマンド定義が 1 モジュールに結合したままであり、TS 編集負荷・モック境界・型チェック増分も改善しないため、Rust 生成段階での 2 層 DAG 分割を採用した。
- `<Theater />` を初期チャンク常駐のまま残す案：`<video>` 接続待ちを `PlaybackController.attachVideo` で吸収することで、初回動画再生の信頼性を保ちながら `<Theater />` 自体も遅延ロード可能にした。
