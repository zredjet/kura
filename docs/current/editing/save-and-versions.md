---
id: editing-save-and-versions
title: 編集の保存・バージョン復元・GC・固定素材保護・一括加工規約
status: active
updated: 2027-01-02
spec_ids:
  - SPEC-EDIT-005
  - SPEC-EDIT-006
  - SPEC-EDIT-007
adrs:
  - ADR-301
  - ADR-302
related_paths:
  - crates/kura-core/src/edit/save.rs
  - crates/kura-core/src/edit/save/
  - crates/kura-core/src/edit/versions.rs
  - crates/kura-core/src/edit/gc.rs
  - crates/kura-core/src/edit/anchors.rs
  - crates/kura-core/src/edit/drafts.rs
  - crates/kura-core/src/edit/batch.rs
  - crates/kura-core/src/edit/batch/
  - docs/editing.md
---

# 編集の保存・バージョン復元・GC・固定素材保護・一括加工規約

旧 `docs/editing.md` §14〜§14.2 の現行運用正本（受け入れテスト S1〜S29・B1〜B15・C1〜C5・U1〜U8・M1〜M8）。

## `SPEC-EDIT-005`: 保存（上書き・別名・復元）・2 段階コミット・安全網 1〜3

- **元／今／バージョン**：実ファイルはアイテムごとに「元（v0）」と「今（`items.hash`）」を保持し、すべてのバージョン記録（文書・値ダイジェスト・出力ハッシュ・エンコーダ識別子）を残す。
- **保存ジョブ（`JobKind::Edit`・同時 1 本・非譲渡）**：
  - 0 確認（冪等復帰・`decoding` クラッシュ検出）→ 1 予算（ヘッダ読込＋一括予算確保）→ 2 読込（アンカー優先、不可時は記録デコーダ再読＋値照合）→ 3 アンカー作成（非再現デコーダの初回保存時のみ）→ 4 描画（必ず等倍完全 `Engine::render`、プレビュー・部分値禁止）→ 5 書出（`staging/` へ `sync_all`）→ 6 予告（台帳ゲート取得＋Tx1 で土台・アンカー残存・重複判定）→ 7 配置（同ボリューム改名）→ 8 コミット（Tx2 でバージョン追加・下書き整理 `settle_after_save`・予告削除）→ 9 後始末（派生ジョブ投入）。
  - 音声でストリーミング書出可能な形式は段 1〜5 を値化せず `edit/save/stream.rs` で流し、エディタ貸出入力（`EngineServices::lend_input`）があれば元を再読しない（S18〜S24）。
  - 書出不可形式（ffmpeg なし MP3 等）は投入前に現コーデックセットで検査し `FormatUnavailable`（代替既定：音声 Ogg Vorbis / WAV、画像 PNG）を返す（S22）。
- **上書き・別名・復元**：
  - 上書きは `items.id` とメタ（タグ・フォルダ・ユニット・プレイリスト・再生履歴・素材設定）を保持し、`items.hash` 依存列の UPDATE はすべて `WHERE id = ? AND hash = ?` 条件付き。別アイテムの今との衝突は `Conflict`（元・過去版との一致は台帳共有）。
  - 別名保存は元を継承した新規アイテム（タグ・フォルダ・評価・メモ・出どころ・クレジットをコピー、ユニット・プレイリスト・素材設定は非コピー）を作成し、既存アイテム一致時は `existing` を返す。
  - 復元（バージョン 0 / k）も新バージョン（`kind = 'revert'`）追加。台帳にファイルがあれば 1 Tx で再利用、消失後は文書と記録入力から再構築し値ダイジェストを厳密照合（不一致は `Mismatch` で無変更）。
- **安全網 1〜3**：(1) 置換済みファイルは「7 日経過 かつ 置換前バックアップ非残存」まで猶予（`waiting`）、(2) GC 削除直前に文書から再構築照合し不一致なら `kept` として永続保護、(3) 非再現デコーダの元には初回保存時にアンカーを作成。

## `SPEC-EDIT-006`: バージョン GC・部品回収・`Fixed` 入力 3 系統参照保護

- **バージョン GC（`JobKind::Gc`・同時 1 本）**：`waiting` 候補を古い順に再構築照合（共有ブロブも含め未照合のまま `released` にしない。OS デコーダは自動起動せず先送り、退いたエンコーダ `RETIRED_ENCODERS` は値一致で許容）し、ゲート取得→削除予告→`released` 化＆台帳解放→実ファイル／派生ファイル削除→予告削除の順で安全回収する（S10〜S13）。
- **文書部品 GC（`gc.parts`）**：バージョン・下書き・レシピ・未完了保存／一括・7 日以内失敗/中止保存のルートから到達不能な内容アドレス部品を回収する。
- **固定素材（`InputRole::Fixed`）保護（S25〜S29）**：固定素材ブロブは (1) `item_version_inputs.blob_id`、(2) `edit_draft_blobs`、(3) `edit_job_blobs` の 3 系統で参照保護し、元アイテムをゴミ箱から空にしても保持、全参照消滅経路および期限経過失敗ジョブ GC（最古バックアップ考慮）で漏れなく解放する（`unreferenced == 0`）。`Recipe` への `Fixed` 混入は常に拒否する。

## `SPEC-EDIT-007`: 一括加工（`JobKind::Batch`）・事前チェック・元に戻す・N → 1

- **1 件ずつ適用（`edit::batch`）**：投入 Tx 内でレシピ不変を検証して文書ルートと結び付けをスナップショット固定。エディタ開中アイテムは投入時スキップ、待機中アイテムはエディタ開始（`SavePending`）および個別保存（`Busy`）を排他する（N→1 は元読取のみのため非排他）。
- **並列準備＋区切り耐久コミット**：`bulk` プール並列で段 1〜5 を実行し、最大 32 件または 1 秒ごとに 1 回のバリア同期（macOS `F_FULLFSYNC`）後、直列で段 6〜8 をコミットする（B1〜B15）。一時停止・譲る・中止は 1 件も二重適用せず冪等に再開できる。
- **事前チェック（`precheck`）・やり直す・元に戻す（`undo`）**：事前チェックは描かずに一括と同一規則でスキップ・出力形式・損失・メモリ・ディスク目安を算出し、ジョブにせず進捗＋中止対応で返す（C1〜C5）。元に戻す一括は未変更ヘッドのみ前版復元／別名ゴミ箱化を行う（U1〜U8）。
- **N → 1 スプライトシート（`merge`）**：複数画像から 1 枚の PNG シートと来歴（`item_sources`）・格子設定を単一 Tx で生成する（M1〜M8）。
