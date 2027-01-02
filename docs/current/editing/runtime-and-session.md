---
id: editing-runtime-and-session
title: エディタ実行層・メモリ予算・プール・セッション・配信規約
status: active
updated: 2027-01-02
spec_ids:
  - SPEC-EDIT-001
  - SPEC-EDIT-002
  - SPEC-EDIT-003
  - SPEC-EDIT-004
adrs:
  - ADR-297
  - ADR-301
  - ADR-302
related_paths:
  - crates/kura-edit-contract/
  - crates/kura-editor-runtime/
  - crates/kura-core/src/edit/
  - crates/kura-engine/src/session/
  - src-tauri/src/protocol.rs
  - docs/editing.md
---

# エディタ実行層・メモリ予算・プール・セッション・配信規約

旧 `docs/editing.md` §12.9〜§12.13 の現行運用正本。

## `SPEC-EDIT-001`: 世代予約（`monitor::Latest`）と非汚染キャンセル

- `monitor::Latest` は描画要求ごとに単調増加する世代番号を払い出し、`supersede(g)` で古い世代の描画を `Canceled` で止める（時刻非依存）。
- 中止された描画は `NodeCache` や公開済み表示を一切汚染しない（E24）。
- スポイト（`editor::sample`）・ラウドネス計測（`edit_measure`）・ゼロ交差吸着（`edit_snap`）は `Latest` の世代を払い出さず、進行中のプレビュー描画を止めない。

## `SPEC-EDIT-002`: メモリ予算（`MemoryBudget`）・予約枠・待機（`parked`）

- 1 つの予算（既定 `min(物理メモリ / 4, 4 GiB)`、不明時 2 GiB）を対話（`Class::Interactive`）と一括（`Class::Bulk`）で共有し、描画前に見積もり（`Engine::estimate`）で `Lease` を確保、Drop で必ず返却する。
- **予約枠と待機**：エディタ開中は `min(1 GiB, 予算 / 2)` を予約（`set_reserved`）し、一括は `予算 - max(予約枠, 対話使用量)` 以内で動く。予約枠や持ち続ける対話（`standing`）のために通りえない一括は `parked` 状態で列に残し、後ろの収まる一括（エディタ開中の保存等）を塞がない。
- **エディタは待たない**：`admit_cached` は空き不足時にキャッシュの非固定項目を古い順に追い出して再試行し、不足なら `Limit`（上限と確保は呼出前へ復元）。開く際の元読込・形読込も対話枠で予算内確保する（予算外の形読込禁止）。
- **音声の保持量（`CacheLease::extra`）**：音声エディタは公開中の表示値（今・直前）・波形レベル 2 世代・スペクトル/ダイナミクスストア（16 MiB LRU）を `extra` として申告し、待機判定へ含める。
- **macOS 確保器**：アプリ・`kura-devtools` は 1 MiB 以上を即時 `munmap` する `kura_mac::ReturningAllocator` を `#[global_allocator]` に使用し、1 MiB 未満の音声チャンク断片は `MallocSpaceEfficient=1`（Info.plist `LSEnvironment`）で OS へ返却する（NFR-17・`mem_smoke`）。

## `SPEC-EDIT-003`: 2 プール分離（`EngineRuntime` `preview` / `bulk`）

- `kura-engine` はスレッドプールを一切作らない（`crates/kura-engine-tests/tests/rules.rs` と `clippy.toml` で強制）。
- `kura-core::edit::EngineRuntime` がライブラリごとに 1 組の `preview`（`max(1, cores / 4)`）・`bulk`（`max(1, cores - preview)`）プールを保持し、すべてのエンジン実行は `preview(|e| …)` / `bulk(|e| …)` 閉包内で行う。
- 待機しうる予算確保（`admit_bulk` 等）は**必ずプールの外**（ジョブスレッド・要求スレッド）で済ませてから閉包に入る。

## `SPEC-EDIT-004`: `EditSession`・`kura-editor-runtime` 寿命・`ActiveEditor`・`kura://` 配信

- **`EditSession`（`kura-engine`）**：OS・時刻・スレッド非依存の純粋なスナップショット履歴（上限 1,000 操作または非共有 JSON 64 MiB）。メインチェーン 3 操作＋DAG・入力 5 操作＋属性・文書 9 操作の計 17 種の `Edit` と `CommitMode::{Step, Merge}` / `preview` / `Rev` / `mark_saved_at(rev)` を提供する。
- **クレート境界（ADR-301）**：対話型セッション実装は `crates/kura-editor-runtime` に分離し、`kura-core` からはゼロ DB 契約 `kura_edit_contract::ActiveEditor`（`into_any_arc` による復元可能）のみでスロット管理する。`kura-core` は `kura-editor-runtime` に一切依存しない（R6 で強制）。
- **開始・閉鎖・キャンセル**：
  - 同一アイテムに未完了の保存ジョブ（待ち・実行中・一時停止）または待機中の一括（N→1 除く）がある場合はセッションを作らず `SavePending` で拒否し、下書きを保護する（ADR-189）。
  - 開く途中の閉鎖は `edit_cancel_open(item_id)` で止め、描画失敗・キャンセル時は貸出入力・予約枠・確保を 0 に戻す（`open.rs` で `render` 成功確認後にのみ `lend_audio_input` と公開状態を確定する）。
  - 予約枠は立てたセッション所有権（`Reservation`）のみが解放でき、旧セッション閉鎖が新セッション予約枠を消さない。
  - 下書き自動保存スレッド（`autosave.rs`）は 3 秒間引き＋`close()` 時の `Condvar` 完了待機（RAII ガード付き）で最終ヘッドを確実に DB へ書いて終了する。
- **`kura://` 配信（`src-tauri/src/protocol.rs`・`kura-editor-runtime`）**：
  - タイル・マスク・比較・レイヤーサムネイル・波形レベル・スペクトル・ダイナミクス・PCM は `kura://localhost/edit/{session}/...` でバイナリ配信し、base64 IPC を行わない。
  - 公開済みスナップショット参照（`Published`）は状態のロック外で読み取り、不正 WebView は 403、閉鎖・未描画・追い出し済みは 404、範囲外は 416 を返す。
