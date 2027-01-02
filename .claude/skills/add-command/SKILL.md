---
name: add-command
description: 新しい Tauri コマンド（フロントから呼ぶ Rust 関数）を、ロジック・テスト・型定義・フロントのラッパーまで一通り追加する手順。IPC を増やすときに使う。
---

コマンド名は `$ARGUMENTS`（例：`playlist_set_granularity`）。名前は `<対象>_<動詞>` のスネークケースにする。

1. **ロジック**：`crates/kura-core/src/<領域>/` に純粋関数またはサービス関数を書き、`#[cfg(test)]` でテストを書く。
2. **コマンド**：`src-tauri/src/commands/<領域>.rs` に薄いラッパーを書く。
   - 署名は `#[tauri::command] #[specta::specta] async fn name(state: State<'_, AppState>, ...) -> Result<T, AppError>`
   - 重い処理は `spawn_blocking`。30 秒以上かかりうる処理はジョブにして `JobId` を返す。
   - 引数・戻り値の型には `serde` と `specta::Type` を derive する。
3. **登録**：`src-tauri/src/ipc_registry.rs` の `with_ipc_commands!` に `("ドメイン名", モジュール名, 関数名),` を **1 行だけ** 追加する（`collect_commands![]` と `ipc_split::domains::command_domain` の両方が自動展開される）。
4. **権限**：必要なら `src-tauri/capabilities/default.json` を更新する。
5. **型定義**：`cargo test -p kura-app --lib export_bindings` で `src/ipc/generated/*.ts` を再生成する（`pnpm tauri dev` の起動時にも再生成される）。生成されたファイルは手動で編集しない。
6. **フロント**：`src/ipc/<領域>.ts` にラッパーを追加し、エラーは `AppError.code` で分岐する。
7. **ドキュメント**：必要な境界変更があれば `docs/current/ipc-boundaries.md` を更新する（`docs/architecture.md` は R9 凍結対象のため追記禁止）。
8. `/verify` を実行する（`KURA_CHECK_BINDINGS_FRESH=1` で鮮度も検査される）。
