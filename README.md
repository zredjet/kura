# Kura

画像・音楽・動画をひとつのライブラリで管理し、種類を混ぜたプレイリストで再生する、個人用の macOS アプリです。
ゲームなどに使う素材（ドット絵・スプライト・効果音・フォント・3D モデル）の保管場所も兼ねていて、画像・音声の編集、
レシピでの一括加工、ライセンスとクレジットの記録、Godot・Unity のプロジェクトへの持ち出しまでを 1 つのアプリで行います。
Tauri 2（Rust）と React / TypeScript で作っています。名前の「Kura」は仮称です。今のバージョンは 0.4.0 です。

![ライブラリ画面：ジャスティファイ表示のグリッドと、タグ・フォルダ・取得元・メモを表示するインスペクタ](docs/images/library.jpg)

## 特長

### ライブラリ

- **元のファイルを壊さない取り込み**：ファイルはライブラリへコピーし（同じボリュームなら APFS クローンで容量を使わない）、取り込み元は移動も変更もしない。内容のハッシュ（BLAKE3）で重複を見分ける。
- **整理**：仮想フォルダ（1 つのアイテムを複数のフォルダに入れられる）、名前空間・別名・親子関係を持つタグ、評価・メモ、まとめて扱う「ユニット」、スマートフォルダ（保存した検索）。
- **検索**：⌘K のパレットで、`夜景 種類:画像 評価>=4` のような検索言語で絞り込む。素材の情報（`種類:フォント`・`透過:あり`・`ループ:あり`・`ラウドネス`・`ライセンス` など）でも絞り込める。
- **混ぜて再生**：画像・音楽・動画を 1 つのプレイリストに並べ、画像の間も直前の音楽を流し続けられる。ファイル単位とユニット単位を切り替えられ、シャッフルはシードを固定して再現できる。
- **取得**：URL を貼ると yt-dlp / gallery-dl で取得して取り込み、投稿者・タグなどのメタデータも反映する。Web ページのキャプチャもできる。
- **速さ**：10 万件のライブラリで、起動から操作できるまで 1.5 秒以内、グリッドのスクロール 60fps を目標に作っている。重い処理は Rust 側で行う。

### 素材

- **種類**：画像・音楽・動画のほかに、フォント（ttf・otf・ttc・woff・woff2）、3D モデル（glb）、PSD・PSB・aseprite・SVG を取り込み、サムネイルと情報を出す。
- **表示**：透過のある画像は市松模様の上に、ドット絵は最近傍法で拡大して表示する。スプライトシートと aseprite のアニメーションを再生し、短い効果音は選ぶとすぐ鳴る。波形を出し、ループ点でループを試聴できる。
- **素材の情報**：透過の有無・2 のべき乗・色数・サンプルレート・ビット深度・チャンネル・ラウドネス・ループ点を解析して表示する。

### 編集

- **画像エディタ**：切り抜き、キャンバスの大きさ、リサイズ（ドット絵は最近傍法）、任意角度の回転（水平線の提案つき）・反転、自由変形（拡大縮小・回転・傾け・遠近・線形光補間）、制御格子ワープ（プリセット・格子分割）、遠近の補正（縦横傾きスライダー自動切り抜き・4 点正面化）、ゆがみ（押し出し・膨張・収縮・渦・復元、追記差分のリアルタイム反映）、透明な余白のトリム、形式の変換、スプライトの分割・結合、移動・拡大縮小、ドットペン・消しゴム・塗りつぶし・スポイトに加えて、柔らかいブラシ／柔らかい消しゴム（形・硬さ・間隔・流量・不透明度・手ぶれ補正・15 合成モード・実寸輪郭カーソル）、グラデーション（線形・円形・角度・多点ストップ・ブルーノイズディザ）、修正ツール 6 種（指先・コピースタンプ・スポット／ソース修復・覆い焼き／焼き込み・スポンジ・ぼかし／シャープ、ドラッグ中ストリーミング反映）、文字レイヤー（OS フォントのオンデマンド重複排除取り込み、横／縦書き・ボックス折り返し・可変フォント・補助フォントフォールバック・インライン編集・OS フォント非依存 1 ビット再現）、図形 7 種（矩形・角丸・楕円・多角形・星・線・矢印）とベクターペン（3 次ベジェパス・塗り／線・破線・ベクターパス変換）、レイヤー効果 4 種（境界線・ドロップシャドウ・外側光彩・内側光彩）、レイヤー編集（画素・画像・文字・図形・調整・分離／通過グループ、全 20 種の合成モード、不透明度、可視、レイヤーマスク、クリッピング、結合・平坦化、右パネルのレイヤー一覧＋フローティング編集パネル、PSD・1 コマ aseprite のレイヤー展開読み込み、レイヤー付き PSD 書き出し）、選択範囲のツール 7 種（矩形・楕円・投げ縄・多角形・自動選択・色域・ブラシで選ぶ）と Apple Vision による被写体・人物選択および非破壊「背景を削除」（別プロセス隔離・固定マスク素材化・上流変更時の明示作り直し・別環境 1 ビット再現）、動く点線・オーバーレイ表示・境界の整え（ぼかし・広げる／狭める・反転）・選択範囲と選択部分の変形、明るさ・トーン・カーブ・レベル・ホワイトバランス（グレー点スポイト）・色相彩度明度・自然な彩度・カラーバランス・チャンネルミキサー等の色調整、ガウスぼかし・アンシャープマスク・ビネット・ノイズの効果。選択範囲からのマスク付き調整／効果・塗り・消し・切り抜きと確定後のマスク再編集（オーバーレイ表示・ブラシで修正・境界の整え・変形・レシピ化）、ヒストグラムと自動補正、元／操作の前とのホールド比較、Display P3 の広色域表示、調整プリセット（レシピ流用）に対応。
- **音声エディタ**：トリム、フェード、ゲイン、ラウドネスの正規化、ループ点、モノラル化、サンプルレートの変換、形式の変換（WAV → Ogg Vorbis など）、イコライザ（最小位相・直線位相・ダイナミック EQ）、コンプレッサー、トゥルーピークのリミッター。スペクトル（アナライザ）の上で点をドラッグして調整し、スペクトログラムや波形への圧縮量の重ね・伝達の曲線・メーターでも見られる。バンドのソロ・操作を外して聞く・音量を合わせて聞くで試聴できる。60 分の音声も区間ごとに読んで扱い、重い編集操作の間も表示と再生を止めない。
- **バージョン**：編集は「元のファイルに対する操作の列」として持ち、上書き・別名で保存・元に戻す・途中のバージョンに戻すができる。同じ操作の列と同じ元からは、いつ作り直しても同じ結果になる（操作エンジン `kura-engine`。Ogg Vorbis のエンコーダも自前で移植した）。
- **一括加工**：エディタの操作の列をレシピにして、選んだ多数のアイテムにまとめて適用する。適用する前の事前チェック、一時停止・再開、アイテムごとに変わる引数（幅の 50% など）、スプライトシートへのまとめ。

### 持ち出し

- **ライセンスとクレジット**：素材ごとにライセンス・作者・作品・出典・表記の文を記録し、使った素材のクレジットの一覧（テキスト・Markdown）を書き出す。
- **プロジェクト**：Godot・Unity のプロジェクトのフォルダを登録すると、どの素材をどのプロジェクトで使ったかを、ファイルの内容で照合して記録する。
- **書き出しとドラッグアウト**：命名規則（snake_case・PascalCase など）と形式の変換（PSD → PNG、FLAC → WAV など）を指定して書き出せる。グリッドからプロジェクトのフォルダへ直接ドラッグしても、同じ名前と形式のファイルができる。

## 画面

| シアター再生と「次に再生」 | ⌘K 検索パレット |
| --- | --- |
| ![シアター再生：動画を再生中のプレーヤーと、画像・音楽・動画が混ざったキュー](docs/images/player.jpg) | ![⌘K 検索パレット：検索条件のチップ、一致件数、保存済みの検索、書き方の例](docs/images/search.jpg) |

画面に写っている画像・動画・音楽は、すべてこのリポジトリのために図形と合成音で生成したダミーです。写真は 0.1 の時点のもので、エディタ・一括加工・持ち出しの画面はまだ載せていません。

## 動作環境

- macOS 26 以降、Apple Silicon
- 配布用のビルドは公開していません。下の手順でソースからビルドしてください。

### 外部ツール（任意）

ダウンロード・再生用プロキシ・キャプチャなどの機能は、次のツールを呼び出して動きます。
Kura にはどれも同梱しておらず、利用者が入れたものを別のプロセスとして実行するだけです。
`/opt/homebrew/bin` と `/usr/local/bin` から探し、見つからないときは設定で場所を指定できます。

```bash
brew install yt-dlp gallery-dl deno ffmpeg
```

| ツール | 使う機能 | ライセンス（参考） |
|---|---|---|
| [yt-dlp](https://github.com/yt-dlp/yt-dlp) | 動画・音楽のダウンロード | Unlicense |
| [gallery-dl](https://github.com/mikf/gallery-dl) | 画像のダウンロード | GPL-2.0 |
| [deno](https://deno.com/) | yt-dlp が一部のサイトで使う JavaScript の実行 | MIT |
| [FFmpeg](https://ffmpeg.org/)（ffmpeg / ffprobe） | 再生用プロキシの作成、メディア情報、エディタで直接読めない音声（Opus など）の読み込みと MP3 での保存 | LGPL-2.1 以降または GPL（ビルドによる） |
| [Google Chrome](https://www.google.com/chrome/) | Web ページのキャプチャ | Google の利用規約 |
| [mpv](https://mpv.io/) | 外部プレイヤーで開く | GPL-2.0 以降 / LGPL-2.1 以降 |

ダウンロード・キャプチャは、自分に権利があるか利用が許されたコンテンツに対して、各サイトの利用規約に従って使ってください。

## ビルド

必要なもの：

- Xcode（Swift ヘルパーのビルド）
- Rust 1.99.0（`rustup`。リポジトリの `rust-toolchain.toml` で固定していて、`rustup` が自動で入れる。ADR-165）
- Node.js（LTS）と pnpm（`corepack enable`）
- [cargo-about](https://github.com/EmbarkStudios/cargo-about)（依存ライブラリのライセンス一覧の生成。`cargo install --locked cargo-about`）

```bash
pnpm install
```

```bash
pnpm tauri dev
```

配布用のビルドは `pnpm tauri build` です。`target/release/bundle/macos/Kura.app` と `target/release/bundle/dmg/Kura_0.4.0_aarch64.dmg` ができます。
署名はアドホック署名だけで、公証はしていません。自分の Mac でビルドしたものは `/Applications` にコピーすればそのまま開けますが、ほかの Mac に渡すと Gatekeeper に止められます（システム設定 › プライバシーとセキュリティの「このまま開く」で開けます）。

## 開発

| 目的 | コマンド |
|---|---|
| 開発起動 | `pnpm tauri dev` |
| Rust のテスト | `cargo test --workspace` |
| 操作エンジンのテスト | `cargo test -p kura-engine -p kura-test-support -p kura-engine-tests`（結合テストの 1 ファイルだけは `cargo test -p kura-engine-tests --test suite -- <ファイル名>::`） |
| Swift ヘルパーのテスト | `swift test --package-path crates/kura-mac/swift`（macOS 専用） |
| Rust の lint | `cargo clippy --workspace --all-targets -- -D warnings` |
| 整形 | `cargo fmt --all` と `pnpm run format` |
| 型チェック | `pnpm run typecheck` |
| フロントのテスト | `pnpm test` |
| 依存ライブラリのライセンス一覧 | `pnpm run licenses`（確認だけなら `pnpm run licenses:check`） |
| ダミーライブラリの生成 | `cargo run -p kura-devtools -- seed --items 100000 --out /tmp/bench.kuralib` |
| ファズ | [`fuzz/README.md`](fuzz/README.md)（`cargo +nightly fuzz …`） |

開発は [Claude Code](https://claude.com/claude-code) で進めています。プロジェクトの指示は [`CLAUDE.md`](CLAUDE.md)、ファイルの種類ごとのルールと手順は [`.claude/`](.claude) にあります。
上の確認をまとめて回すのは `/verify`（Claude Code のスキル）で、手元で 10〜11 分ほどです。
作業は [`docs/roadmap.md`](docs/roadmap.md) のマイルストーン単位で進めています。M0〜M26 まで実装しています（M11 の表示、M19 の Display P3 の実写真見え方は利用者確認が残っています）。

CI（[`.github/workflows/ci.yml`](.github/workflows/ci.yml)）は、push と PR では Ubuntu で最低限（整形、ゴールデンの追記だけの検査、エンジンの依存の feature 検査、`kura-engine` の `specta` なしビルド検査、lint、Linux と macOS で同じ値になるはずのゴールデン）とフロントの検証（整形・lint・型チェック・テスト・`vite build`）を並べて回します（ADR-276）。全部の Rust テスト（Ubuntu と macOS）は、Actions から手動で起動したときに回します（ADR-209。Linux・macOS とも 4 つに分けて並べて回す。ADR-212・ADR-214。`src-tauri` のテストは手元の `/verify` で回し、フロントの検証は push と PR の `frontend` ジョブで回す）。

### リポジトリ構成

```text
crates/kura-core/      OS に依存しないドメインロジック（DB、取り込み、検索、ユニット、プレイリスト、ジョブ、保存とバージョン、一括加工、プロジェクトとクレジット）
crates/kura-engine/    編集の操作エンジン（文書・操作・描画・解析・コーデック・3D。OS と DB に依存しない）
crates/kura-mac/       macOS 専用の機能（サムネイル、メディア情報、スナップショット、ImageIO・AudioToolbox のコーデック、ドラッグアウト。Swift ヘルパー）
crates/vorbis-tables/  Ogg Vorbis のエンコーダの表（aoTuV から生成）と照合用の C
crates/aac-tables/     AAC の符号表とバンドの区切り（symphonia-codec-aac から値を変えずにコピーしたもの）
crates/kura-devtools/  ダミーライブラリの生成とベンチマーク
src-tauri/             Tauri アプリ本体（コマンド、kura:// プロトコル、ウインドウ）
src/                   React のフロントエンド
fuzz/                  ファズの対象
scripts/               CI の検査と、ライセンス一覧の生成
docs/                  仕様と設計
```

### ドキュメント

- [`docs/requirements.md`](docs/requirements.md)：機能要件・非機能要件・対象外
- [`docs/architecture.md`](docs/architecture.md)：構成、IPC、`kura://` プロトコル、ジョブ、外部ツール
- [`docs/data-model.md`](docs/data-model.md)：SQLite のスキーマ
- [`docs/playlists.md`](docs/playlists.md)：ユニットとプレイリスト、シャッフル、再生
- [`docs/search-query.md`](docs/search-query.md)：検索言語と ⌘K パレット
- [`docs/editing.md`](docs/editing.md)：操作エンジン（文書・決定性とバージョン・コーデック・描画・解析・保存）
- [`docs/design.md`](docs/design.md)：デザインの方針と部品（モックは [`docs/design/mockups/`](docs/design/mockups)）
- [`docs/roadmap.md`](docs/roadmap.md)：マイルストーンと完了条件
- [`docs/current/README.md`](docs/current/README.md)：現行仕様（300 行以内のトピック別要約・自動索引は [`SPEC_INDEX.md`](docs/current/SPEC_INDEX.md)）
- [`docs/decisions/INDEX.md`](docs/decisions/INDEX.md)：設計判断の統合索引（ADR-297 以降は `docs/decisions/NNNN-*.md`、ADR-01〜296 は凍結済み [`docs/decisions.md`](docs/decisions.md)）

### まだ決めていないこと

- アプリ名（「Kura」は仮称。バンドル ID は `dev.kura.Kura` に決めた。ADR-18）
- ライトモードの有無（v1 はダークのみ）
- ユニットの画面上の呼び名（「ユニット」で仮置き）

## ライセンス

Kura は次のどちらかのライセンスを選んで利用できます（二重ライセンス）。

- MIT License（[LICENSE-MIT](LICENSE-MIT)）
- Apache License 2.0（[LICENSE-APACHE](LICENSE-APACHE)）

例外として、次のものは元のライセンスに従います。

- `crates/vorbis-tables/` と `crates/kura-engine/src/codec/vorbis/`・`crates/kura-engine/src/codec/ogg.rs`（aoTuV・libvorbis・libogg のエンコーダを移したもの）：BSD-3-Clause（aoTuV の Aoyumi と Xiph.org Foundation の著作権表示。[crates/vorbis-tables/LICENSE](crates/vorbis-tables/LICENSE)）。そのため `kura-engine` のライセンスは `(MIT OR Apache-2.0) AND BSD-3-Clause`。
- `crates/aac-tables/`（symphonia-codec-aac 0.6.1 の AAC の符号表とバンドの区切りを、値を変えずにコピーしたもの）：MPL-2.0（[crates/aac-tables/LICENSE](crates/aac-tables/LICENSE)）。

このリポジトリに送られた貢献は、明示しない限り、Apache License 2.0 の定義に従い、追加の条件なしに上と同じ二重ライセンスで提供されるものとします。

配布する `Kura.app` に含まれる第三者のライブラリのライセンス表記は [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) にまとめています（`pnpm run licenses` で生成し、アプリの `Contents/Resources` にも入ります）。
