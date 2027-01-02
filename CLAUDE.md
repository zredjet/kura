# Kura（仮称）— Mac 用メディアライブラリ

画像・音楽・動画をライブラリへコピーして管理し、仮想フォルダ・タグ・ユニット（管理単位）で整理し、
種類を混ぜたプレイリストで再生する個人用 macOS アプリ。Tauri 2（Rust）＋ React / TypeScript。

## 最優先の原則

1. **性能**：10 万件のライブラリで、起動から操作可能まで 1.5 秒以内、グリッドのスクロール 60fps。重い処理はすべて Rust 側で行う。
2. **元ファイルを壊さない**：取り込みは常にコピー（同一ボリュームでは APFS クローン）。取り込み元の移動・変更・削除は一切しない。
3. **デザイン**：`docs/design.md` のトークンと部品だけで組む。UI ライブラリや CSS フレームワークは追加しない。
4. **仕様は docs が正**：実装と docs が食い違ったら、勝手に仕様を変えない。質問するか、docs の更新案を出す。

## 技術スタック

- アプリ：Tauri 2.x（最新安定版）、macOS 専用（Apple Silicon、macOS 26 以降を想定）
- Rust：cargo workspace。rusqlite（bundled, WAL）、tokio、rayon、blake3、reflink-copy、thiserror、tracing、rand_chacha
- macOS ネイティブ：Swift ヘルパー（ImageIO / AVFoundation / AudioToolbox / CoreText / WebKit）を C API（`extern "C"`。編集のコーデックは `kura_mac_ffi.h`）で呼ぶ。swift-rs はビルド時のリンクだけ（`crates/kura-mac`）
- 編集の操作エンジン：`crates/kura-engine`（OS・DB 非依存。正本は `docs/editing.md`、規則は `.claude/rules/engine.md`）
- フロント：React + TypeScript + Vite、状態は Zustand、仮想スクロールは TanStack Virtual、スタイルは CSS Modules + CSS 変数
- 型付き IPC：tauri-specta＋`src-tauri/src/ipc_split/`（デバッグ起動・`export_bindings` テストで `src/ipc/generated/*.ts` へドメイン別 2 層 DAG 出力）
- 外部ツール（同梱しない）：yt-dlp、gallery-dl、deno、ffmpeg / ffprobe、Google Chrome（キャプチャ用）、mpv（任意）

## リポジトリ構成

```
Cargo.toml                 # workspace
crates/kura-fs-os/         # std 専用・外部依存ゼロの POSIX 低水準 OS 隔離（open フラグ, パス別名正規化, dirfd）
crates/kura-ml-models/     # Core ML モデル取得・SHA-256 検証・原子的配置・2 段階 flock 協調（OS 非依存・forbid(unsafe_code)）
crates/kura-core/          # OS 非依存・forbid(unsafe_code) のドメインロジック（DB, 取り込み, 検索, ユニット, プレイリスト, ジョブ, 編集の保存/GC/一括/EditorStorage/ffmpeg・実行コンテキスト, SVG ワーカー）
crates/kura-core/migrations/  # SQL マイグレーション（連番、既存は編集禁止）
crates/kura-edit-contract/ # ゼロ DB・ゼロ kura-core のエディタ共有契約（ActiveEditor, Reservation, タイル/レイヤ/トリム契約型）
crates/kura-editor-runtime/# 対話型エディタ実行層（セッション, 表示, タイル, 音声, レイヤ, 選択, ML 対話。OS・rusqlite 本番非依存、EditorStorage 経由）
crates/kura-core-test-support/ # kura-core 公開 API 上のテスト支援（kura-editor-runtime dev-dependencies 専用）
crates/kura-engine/        # 編集の操作エンジン：文書・操作・描画・解析・コーデック・3D（glb）のリーダーと描画・エディタのセッション（OS・DB 非依存）
crates/kura-test-support/  # エンジン系テスト支援（testing::*・testfiles・model_build。本番アプリには入らない）
crates/kura-engine-tests/  # エンジン結合テスト一式（suite・ゴールデン 5 本・ヒープ計測 4 本。不動の goldens*/fixtures/vectors は kura-engine/ 配下に維持）
crates/vorbis-tables/      # Ogg Vorbis のエンコーダの表（aoTuV から生成。BSD-3）と照合用の C の組み方（oracle/）
crates/aac-tables/         # AAC の符号表とバンドの区切り（symphonia-codec-aac から値を変えずにコピーしたもの。MPL-2.0）
crates/kura-mac/           # macOS 専用：サムネイル, メディア情報, スナップショット, 編集の Platform のコーデック（Swift ヘルパー）, 大きな確保を OS へすぐ返す確保器（アプリの global_allocator）
crates/kura-devtools/      # ダミーライブラリ生成・ベンチマーク
src-tauri/                 # Tauri アプリ本体：main.rs（--kura-svg-worker で起動されたら SVG のワーカー）, commands/, dto/（ドメイン別 DTO）, ipc_split/（TS 2 層 DAG 分割生成）, protocol.rs（kura://）, navigation.rs（main の窓と移動の制限）, engine.rs（エンジンの部品を作る API）, state.rs（開いているライブラリ）, error.rs（AppError と code）, config.rs, shortcut.rs, logging.rs
src/                       # React フロント：features/, components/, styles/, ipc/（generated/*.ts は自動生成）, stores/
docs/                      # 仕様・設計（下記）
```

## コマンド

| 目的 | コマンド |
|---|---|
| 開発起動 | `pnpm tauri dev` |
| 全チェック | `/verify` スキル |
| Rust テスト | `cargo test --workspace` |
| エンジンのテスト | `cargo test -p kura-engine -p kura-test-support -p kura-engine-tests`（結合テストの 1 ファイルだけは `cargo test -p kura-engine-tests --test suite -- <ファイル名>::`） |
| Swift ヘルパーのテスト | `swift test --package-path crates/kura-mac/swift`（macOS 専用） |
| Rust lint | `cargo clippy --workspace --all-targets -- -D warnings` |
| 整形 | `cargo fmt --all` と `pnpm run format` |
| 型チェック | `pnpm run typecheck` |
| フロントのテスト | `pnpm test` |
| 構造ラチェット検査 | `pnpm run ratchet:check`（改善時は `pnpm run ratchet:down`） |
| フォーカス検証（反復用） | `pnpm run verify:focus <domain>` / `pnpm run verify:changed`（履歴 Recall 計測は `pnpm run verify:eval-focus`） |
| ドキュメント索引・整合検査 | `pnpm run docs:check`（更新は `pnpm run docs:index`、ブリーフは `pnpm run docs:brief -- --diff` または `--feature <domain>`） |
| target/incremental GC | `pnpm run target:gc`（dry-run。適用は `pnpm run target:gc -- --apply`） |
| 変更コスト台帳（摩擦分析） | `pnpm run friction:report` |
| 依存のライセンス一覧 | `pnpm run licenses`（依存を変えたら実行。`THIRD_PARTY_LICENSES.md` を作り直す。要 cargo-about） |
| ダミーデータ生成 | `cargo run -p kura-devtools -- seed --items 100000 --out /tmp/bench.kuralib` |
| リリースビルド | `pnpm tauri build` |

## 実装ルール（全体）

- **IPC**：コマンドは `src-tauri/src/commands/` に薄く書き、ロジックは `kura-core` に置く。戻り値は `Result<T, AppError>`。
- **メディアを IPC で送らない**：サムネイル・本体・再生用プロキシは `kura://localhost/...`（カスタムプロトコル、Range 対応）で配信する。base64 化は禁止。
- **一覧は ID 先取り**：検索結果は ID 列だけを先に返し、画面に表示されている範囲の詳細だけを取得する。全件の詳細を JS に載せない。
- **長い処理はジョブ**：取り込み・サムネイル・プロキシ生成・ダウンロード・キャプチャ・解析・編集の保存・一括加工は `jobs` テーブル経由。進捗は Channel / イベントで送る。ただし、利用者がその場で待つ表示の用意（試聴の PCM・アニメのストリップ・エディタの元の読み。直接読めない形式の長い音声の作業用のファイル作り（60 分で約 3 秒）を含む）と、一括の事前チェック（描かずに確認する。進捗のイベントと中止つき。ADR-195）と、ドラッグアウトの用意（回ごとの専用のスレッド。ADR-207）は除く（`spawn_blocking` と予算の対話の枠で作り、足りなければ拒否する。docs/architecture.md §4・ADR-178）。
- **編集**：操作は `kura-engine` に置き、決定性とバージョンの契約（`docs/editing.md` §8）を守る。エディタとの通信で送るのは文書（操作の列）だけ。
- **ブロックしない**：SQLite・ハッシュ計算・ファイル I/O は専用スレッドか `spawn_blocking`。DB 書き込みは単一ライター。
- **DB**：スキーマ変更は新しいマイグレーションの追加のみ。変更仕様は `docs/current/data-model-addendum.md` に追記する（`docs/data-model.md` は R9 追記禁止の基準正本）。
- **OS 依存の分離**：macOS 専用コードは `kura-mac` に閉じ込める。`cargo test -p kura-core` は Linux でも通ること（macOS の振る舞いを前提にするテストは、Mac のテストを変えずに CI の Linux で外す。ADR-211）。
- **外部ツールのパス**：GUI アプリはシェルの PATH を引き継がない。`/opt/homebrew/bin`・`/usr/local/bin` を探し、設定で上書き可能にする。
- **乱数**：シャッフル等は必ずシード付き ChaCha8（`docs/playlists.md`）。`thread_rng` や `StdRng` は使わない。

## デザインルール

- 色・余白・角丸・文字サイズは `src/styles/tokens.css` の変数のみ（直書きの色コード禁止）。
- ガラス表現は浮いている部品（サイドバー、インスペクタ、再生バー、ダイアログ）だけ。コンテンツ領域には使わない。
- ボタンは `<button>`、リンクは `<a>`、入力は `<input>` + `<label>`。アイコンだけのボタンには `aria-label`。
- アイコンはインライン SVG（stroke 1.8〜2.0、`currentColor`）。絵文字は使わない。
- UI 文言は日本語。ドメイン別辞書（`src/i18n/ja/{app,library,kinds}.ts`・`src/i18n/ja/workflows/*.ts`・`src/i18n/ja/editor/*.ts`）へ直接 import して参照する（モノリシックバレル `src/i18n/ja.ts` は ADR-304 で廃止）。

## 作業の進め方

- 作業は `docs/roadmap.md` のマイルストーン単位で進める。着手前に該当マイルストーンと関連 docs を読み、計画を提示してから実装する。
- 新しいロジックには必ずテストを書く。検索・ユニット・プレイリスト・取り込みは純粋関数に分けてテストする。
- 終える前に `/verify` を実行し、すべて通るまで完了としない。
- UI を変更したら `pnpm tauri dev` で表示を確認する（できない環境ならその旨を報告する）。
- 仕様判断が必要な点は推測で実装せず質問する。決まったことは `docs/decisions/NNNN-<slug>.md` に起票し、`pnpm run docs:index` で索引を更新する（`docs/decisions.md` は ADR-01〜296 で凍結済み）。
- 変更着手前に `pnpm run docs:brief -- <ファイル...>`（または `--diff`・`--feature <domain>`）で該当する現行仕様・有効 ADR・フォーカス検証コマンド・ラチェット上限を確認できる。
- コミットは小さく、`feat(playlist): ユニット単位のシャッフルを追加` の形式で書く。

## ドキュメント（必要なときに読む）

- `docs/requirements.md` — 機能要件・非機能要件・対象外
- `docs/architecture.md` — 構成、IPC コマンド、kura:// プロトコル、ジョブ、外部ツール、キャプチャ
- `docs/data-model.md` — SQLite スキーマ、インデックス、クエリ方針
- `docs/playlists.md` — **ユニット単位／ファイル単位**、シャッフル、再生仕様（プレイリスト・再生に触るときは必読）
- `docs/editing.md` — **操作エンジン**（文書・決定性とバージョン・コーデック・描画・解析・保存の意味）。編集・解析・コーデックに触るときは必読
- `docs/search-query.md` — 検索クエリ言語と ⌘K パレット
- `docs/design.md`、`docs/design/tokens.css`、`docs/design/mockups/` — デザイン
- `docs/roadmap.md` — マイルストーンと完了条件
- `docs/current/` — 現行仕様（AI / 開発者の一次参照。索引は `docs/current/SPEC_INDEX.md`）
- `docs/decisions/` — ADR-297 以降の個別設計判断（全 ADR の一覧索引は `docs/decisions/INDEX.md`）
- `docs/decisions.md` — 設計判断の記録（ADR-01〜296・凍結済み）
- `docs/archive/` — 過去マイルストーン・廃止手順などのアーカイブ

## 用語

- **アイテム**：ライブラリ内の 1 ファイル（`items`）
- **ユニット（管理単位）**：アイテムのまとまり。`set`（ファイル群）と `folder`（フォルダ群）の 2 種類
- **仮想フォルダ**：ライブラリ内の論理フォルダ。実ファイルの置き場所とは無関係
- **単位（granularity）**：プレイリストの扱い方。`file`（ファイル単位）または `unit`（ユニット単位）
- **ライブラリ**：`*.kuralib` フォルダ。DB・実ファイル・サムネイル・プロキシを含む
- **文書**：編集の操作のノードの並び。常にアイテムの「元」（最初に取り込んだファイル）に対する累積で持つ
- **元／今／バージョン**：元は最初に取り込んだファイル、今は `items.hash` のファイル、バージョンは保存 1 回分の記録（途中のバージョンは文書から作り直す）

## やってはいけないこと

- 取り込み元ファイルの変更・移動・削除
- `files/` 配下を DB を通さずに削除・改名
- メディアの base64 化（`data:` URL を含む）
- `localStorage` へのライブラリデータ保存（表示設定などの軽いものは可）
- UI ライブラリ・CSS フレームワークの追加
- 適用済みマイグレーションの編集
- 本番コードでの `unwrap()` / `expect()`（テストと起動時の自明な不変条件を除く）
- 編集のゴールデン（`crates/kura-engine/goldens/`）の既存の値の書き換え（追記だけ）
- 操作の旧バージョンの実装の削除（`legacy` に残す。docs/editing.md §8.4）
- `kura-engine` で OS の libm の超越関数・`HashMap`／`HashSet`・ChaCha8 以外の乱数を使うこと
