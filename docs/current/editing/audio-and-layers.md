---
id: editing-audio-and-layers
title: 音声ソース・音声エディタ実行層・レイヤー DAG 規約
status: active
updated: 2027-01-02
spec_ids:
  - SPEC-EDIT-008
  - SPEC-EDIT-009
  - SPEC-EDIT-010
adrs:
  - ADR-301
  - ADR-302
related_paths:
  - crates/kura-engine/src/audio/source.rs
  - crates/kura-core/src/edit/work_pcm.rs
  - crates/kura-editor-runtime/src/audio/
  - crates/kura-editor-runtime/src/layers/
  - src/features/editor/audio/
  - src/features/editor/image/
  - docs/editing.md
  - docs/editing/layers.md
---

# 音声ソース・音声エディタ実行層・レイヤー DAG 規約

旧 `docs/editing.md` §9.11・§12.12（音声部）・§22 の現行運用正本。

## `SPEC-EDIT-008`: 遅延音声ソース・読み通し・作業用 f32 WAV・入力貸し出し

- **遅延ソース（`kura_engine::audio::source::AudioSource`）**：WAV・AIFF・アンカー f32 WAV は全展開せずチャンク単位でシーク読込し、`ChunkLru`（予算計上 `resident_bytes`）でキャッシュする。値は `decode` とビット一致する（E36）。
- **読み通し（`ReadMode::Through`）**：バックグラウンド処理（波形レベル・ラウドネス・スペクトル）の読込は主 LRU へ入れず上限内のストリーミング領域（最大 `min(上限/4, (STREAM_CHUNKS+2)*ch*256KiB)`）に分離し、表示区間のチャンク追い出しを防ぐ。全体が上限に収まる短い音声は段を分けない。`EngineRuntime` プール入口は常に `Keep` に初期化する。
- **エディタ開始の 3 経路**：(1) アンカー f32 WAV 遅延ソース（DB 記録一致時）、(2) 固定段 WAV/AIFF 直接遅延ソース、(3) その他（FLAC/MP3/AAC/Platform 等）は段ごとに予算確保して形を読み、閾値（`min(64 MiB, 丸ごと上限)`）以下なら丸ごと、超過なら `WorkPcmStore`（`staging/pcm/` の封済み f32 WAV、空き容量確認＋参照寿命管理）へストリーミング生成して遅延ソース化する。
- **保存への入力貸し出し（S21・S24）**：音声エディタは描画・オープン成功確認後にのみ遅延入力を `EngineServices::lend_input` で貸し（作業用 WAV・アンカー遅延・記録一致 WAV/AIFF のみ、丸ごと読込や記録不明 WAV は非貸出）、閉鎖時に `withdraw_input` で回収する。保存が既に借りた参照はエディタ閉鎖後も保存完了まで生存する。

## `SPEC-EDIT-009`: 音声エディタ実行層（ハンドル・波形・バックグラウンド・解析面）

- **ハンドル編集（`Step::Handle`）**：`Trim` / `FadeIn` / `FadeOut` / `Loop` の出力フレーム座標を下流時間写像（`time_chain`）の逆変換（`back` / `back_end`）で対象ノード引数へ変換し、1 操作（または `Merge`）で適用する。
- **波形レベル（`audio::peaks`）**：5 段階（256〜65,536）を単調増加世代番号付き immutable タイル `/edit/{s}/{gen}/peaks/{bin}/{tile}`（リトルエンディアン `kpt1` 32 バイトヘッダ＋`count × C × [min i16, max i16]`、共有ベクタ `crates/kura-core/tests/vectors/edit/peaks_tile.json`、TS 側 `src/features/editor/audio/peakTiles.ts`）で配信。短い変化は同期更新、長い音声は `edit_view { work: true }` の 40 ms スライス（`Pace` チャンク単位締切）で表示付近から漸進構築し、進行ゼロ時は `workStalled` でフロントのバックオフを促す。
- **ラウドネス・ゼロ交差・書出形式**：`edit_measure` は短い音声を即時計算、長い音声はバックグラウンド窓ストリーミングで `analyze_stream` を進める（E35/E39）。`edit_snap` は最大半径 4,096 フレーム内でゼロ交差を検索。`edit_formats` は確定ヘッド計画から再 compile せずに現コーデックセットの書出可否と代替形式を返す。
- **ストリーミング求解・試聴・スペクトル・ダイナミクス**：推定 25 ms 超または出力 32 MiB 超の未求解解析は `PresolveJob` として `work: true` で漸進実行し、完了まで直前保持計画（`Held`）で表示を維持する。スペクトル（`kura-spec/1`）・スペクトログラム・圧縮量ダイナミクス系列・区間平均は 16 MiB LRU ストア（`extra` 計上）からロック外配信する。

## `SPEC-EDIT-010`: レイヤー DAG・`BackboneUnit`・PSD/Aseprite 入出力

- **詳細仕様ポインタ**：レイヤー機能の完全設計・数式・受入記録は [docs/editing/layers.md](../../editing/layers.md)（M22・§22.1〜§22.9）を正本とする。
- **核心不変条件**：
  - レイヤーは独立値型にせず、DAG のメインチェーンとブランチ（`layer.blend` v2 全 20 合成モード、`over`/`atop`/`mix`、`NodeMeta`・`SetMultiParams`（文書スキーマ 5 で導入、現行スキーマは `LayerRole::{Text, Shape}` 追加後の 6））で表現する。
  - `LayerTree`・`ChainTarget`（契約型は `crates/kura-edit-contract/src/lib.rs`、構築・編集操作は `crates/kura-editor-runtime/src/layers/`）と `BackboneUnit`（TS `src/features/editor/backboneGraph.ts`）がメインチェーン単位の追加・移動・削除・グループ化・クリッピング・結合/平坦化を 1:1 規則で扱う。
  - PSD / 1 コマ Aseprite は 1 パス展開でレイヤー文書として開き（未対応要素は警告バナー、`flattenLayers` で合成済み再オープン可）、確定頭はセッション状態を変えずに `psd-kura-enc/1` でレイヤー付き PSD へ書き出せる。
