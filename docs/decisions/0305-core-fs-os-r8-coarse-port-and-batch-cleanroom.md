---
id: ADR-305
title: kura-fs-os による R5=0・EditorStorage 粗粒度境界・kura-ml-models 実証抽出・batch_plan Cleanroom
status: active
date: 2027-01-02
supersedes: []
superseded_by: null
specs:
  - SPEC-DEV-003
  - SPEC-EDIT-001
  - SPEC-EDIT-007
related_paths:
  - scripts/core-arch-audit.mjs
  - crates/kura-fs-os/
  - crates/kura-ml-models/
  - crates/kura-core/src/lib.rs
  - crates/kura-core/src/db/trace.rs
  - crates/kura-core/src/edit/storage.rs
  - crates/kura-core/src/edit/storage_tests.rs
  - crates/kura-editor-runtime/Cargo.toml
  - crates/kura-core/src/edit/batch_plan.rs
  - crates/kura-core/src/edit/batch_plan_tests.rs
  - crates/kura-core/src/edit/batch_plan_db_tests.rs
  - crates/kura-core/src/edit/batch.rs
  - crates/kura-core/src/edit/batch/undo.rs
---

# ADR-305: `kura-fs-os` による R5=0・`EditorStorage` 粗粒度境界・`kura-ml-models` 実証抽出・`batch_plan` Cleanroom

## 背景

`scripts/core-arch-audit.mjs` による静的監査の結果、`kura-core` には以下の構造課題が判明した：
- 35 モジュールのうち 20 モジュールが単一の強連結成分（SCC）を形成しており、独立抽出可能な準葉モジュールは `ml_models`（3,913 本番行・`deps=[time]`）のみだった。
- `kura-core` に残存していた `target_os = "macos"`（R5 = 29 件）と `unsafe`（`dirfd` FFI）が OS 非依存境界と `#![forbid(unsafe_code)]` の導入を阻んでいた。
- `kura-editor-runtime` が 15 ファイル・54 箇所で生の `Library` / `Db` / `rusqlite::Connection` を直接参照し、`[dependencies]` に `rusqlite` を抱えていた。
- `crates/kura-core/src/edit/batch.rs`（3,451 行）に一括加工の状態機械・スキップ規則・停止優先順位・競合リトライ判断が I/O・SQL と密結合していた。

## 決定

1. **`std` 専用クレート `crates/kura-fs-os` の新設と `kura-core` の R5=0 / `#![forbid(unsafe_code)]` 化**：
   - 外部依存ゼロ（R6 で強制）の `crates/kura-fs-os` へ `open_flags`・`path_alias`（ボリューム大小文字方針＋NFC 照合対応）・`dirfd`（`#![deny(unsafe_code)]`＋`dirfd.rs` 限定 `#[allow(unsafe_code)]`、親 `dirfd` 同一性再検証付き）を隔離し、`kura-core` の R5 を **29 → 0** に到達、`crates/kura-core/src/lib.rs` へ `#![forbid(unsafe_code)]` を付与した（R5 は `target_os` / `target_vendor` 全般を禁止、R6 は `kura-core` / `kura-ml-models` / `kura-editor-runtime` の `#![forbid(unsafe_code)]` を機械監視。独立ワーカー bin `kura-ml-worker` / `kura-svg-worker` の `unsafe impl GlobalAlloc` のみ別クレート単位の例外として明記）。
2. **順序付き副作用トレースと粗粒度ドメイン境界 `EditorStorage` による R8=0・`rusqlite` 脱依存**：
   - `Library` / `Db` / `BlobPinTable` / `EditorStorage` へ世代分離済み単一 `AtomicU64` 高速経路の `SideEffectRecorder`（`crates/kura-core/src/db/trace.rs`）と `Db::write` panic 隔離＋`Db::read_snapshot` を追加し、2-Tx クラッシュ安全 CAS＋台帳プロトコル（全段イベント列・障害注入含む）および単方向ロック順（`ingest -> BlobPin -> Db::write -> commit -> ingest release`）を自動テストで固定した（`edit::storage_tests`、push/PR CI 組み込み済）。
   - `EditorStorage`（`crates/kura-core/src/edit/storage.rs`・公開メソッド 37 本）へ `kura-editor-runtime` 全 15 ファイルを移行し、R8 を **54 → 0**（`.library(` 迂回・`#[path]`・インライン `mod` 含む閉鎖検査）、`rusqlite` を `[dev-dependencies]` へ降格して R6 で本番再混入を禁止した。
3. **`crates/kura-ml-models` の R1 分解と 30% 中止ゲート付き実証抽出**：
   - `ml_models/manager.rs`（`HEAD` 時点 5,566 行 / 本番 3,129 行）を 8 本番ファイル（各 ≤ 625 行）＋ 4 テストファイル（各 ≤ 810 行）へ R1 準拠分解したうえで、`#![forbid(unsafe_code)]`・R5=0・`specta` ゼロの独立リーフクレート `crates/kura-ml-models` を試行抽出した（`kura_core::ml_models` として再エクスポートし破壊ゼロ）。起動時 `.old-*` 掃除では `ReceiptError::Io` / `rename` 失敗時に唯一の有効バックアップを保護する。
   - 3 回ウォーム再ビルド中央値（`receipt.rs` 編集 → 単体テスト実行）：**6.615s → 1.607s（-75.7%・4.12× 高速化）** と 30% ゲートを大きく上回り、非回帰確認（`kura-core` 1.285s→1.382s、`kura-editor-runtime` 0.417s→0.437s、`kura-app` 1.603s→1.517s）も満たしたため抽出を採用し、R5=0・R6・`check-engine-features.sh`・CI・フォーカス検証マップへ組み込んだ。
4. **`edit/batch.rs` の Shadow ChangeSet Cleanroom（`crates/kura-core/src/edit/batch_plan.rs`）**：
   - DB/FS 非依存の純粋 FSM・段階的判断モジュール `batch_plan.rs`（要求正規化、`with_open_item`+`enqueue_then` 内の行投入計画、短絡順遅延スキップ評価、遅延 yield 評価の粘着停止 FSM `Cancel > Pause > Yield`、配分＋`process` アクション決定、競合リトライ・`BindError`・フォールバック・別名命名・集計・後続ジョブ選定）を実装した。
   - 本切替前に `batch_tests.rs`（6,852 行）全件＋非空虚性変異プローブによる Shadow 並走検証を実施し、全 12 カテゴリ計 **3,040 回** の一致検証で **0 件の不一致**（かつ既存テストで未観測だった `undo_err` の欠落を検出して実競合リトライ試験を追加し 12/12 カバレッジ達成）を確認したうえで切替を完了した。
   - 3 系統独立オラクル単体テスト（`batch_plan_tests.rs`）と実 DB・本番投入配線・ロック順・一過性譲り復帰統合テスト（`batch_plan_db_tests.rs`）を固定し、push/PR CI へ組み込んだ。
