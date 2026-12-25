# アーキテクチャ

## 1. 全体像

```text
┌──────────────────────── Kura.app (Tauri 2 / macOS) ─────────────────────────┐
│ WKWebView（React）                                                          │
│   features/library  search  playlists  player  import  downloads           │
│        │ invoke（型付き, tauri-specta）     │ <img>/<video>/<audio>         │
│        │ Channel / イベント（進捗）          │  kura://localhost/...        │
├────────┼────────────────────────────────────┼────────────────────────────────┤
│ src-tauri（薄い層）                                                          │
│   commands/  protocol.rs（kura://・Range 対応）  navigation.rs（main の窓） │
│   engine.rs（エンジンの部品）  state.rs  dto.rs（型・イベント）  config.rs  │
│   error.rs（AppError と code）  shortcut.rs  logging.rs                     │
├────────┼────────────────────────────────────────────────────────────────────┤
│ kura-core（OS 非依存・テスト容易）                                             │
│   db/  import/  query/（検索言語）  unit/  playlist/  jobs/  download/  capture/ │
│        │  kura-engine（編集の操作エンジン。OS 非依存。§15・docs/editing.md）    │
│        │                           │                                         │
│ kura-mac（macOS 専用）              │ 外部プロセス                             │
│   Swift ヘルパー：ImageIO,          │   yt-dlp（+ deno, ffmpeg）               │
│   AVFoundation, CoreText, WebKit   │   gallery-dl                            │
│                                     │   ffmpeg / ffprobe（プロキシ・情報）       │
│                                     │   Google Chrome（headless, CDP）          │
└─────────────────────────────────────────────────────────────────────────────┘
           │
   Kura Library.kuralib/（library.sqlite, library.lock, files/, thumbs/, proxies/, staging/ …）
```

## 2. クレート構成と責務

| クレート | 責務 | 依存してよいもの |
|---|---|---|
| `kura-core` | DB、マイグレーション、取り込み、ハッシュ、検索言語の解析と SQL 生成、ユニット、プレイリスト（純粋関数）、ジョブ管理、ダウンロード・キャプチャの手順、編集の ffmpeg の段（`codec_ext::ffmpeg`。段 9）、SVG を別のプロセスで読む働き手（`codec_ext::svg_worker`。M11 の決定 23：親の側のデコーダ・やり取りの形・子の本体。§7）、編集のエンジンの実行の場（`edit::runtime` の `EngineRuntime`：エンジン 1 つ・プレビューと一括の 2 つのスレッドプール・メモリの予算。段 10、§15）と、それとコーデックの組をライブラリごとに持つ `edit::services` の `EngineServices`（M11）。M11 で足したもの：解析（`analysis`：計画・事実の投影・ドット絵の判定 v1・読み書き・ジョブ。§5）、素材の欄（`asset`：事実と設定と実効値、試聴の PCM `asset::pcm`、アニメの帯 `asset::anim`）、サムネイルの道と作り方の指紋（`media::route`）・エンジンの道（`media::engine_thumbs`）・作っている途中の印（`media::inflight`）・キャッシュの容量（`media::usage`）（§7）、台帳（`library::ledger`）、DB を新しい版にするときの空きの確かめと知らせ（`library::upgrade`。§14）、ライブラリのロック（`library::LibraryLock`。M12。§3）、kura:// の経路と受け付けの判定（`serve`・`serve::access`。§4） | kura-engine, rusqlite, blake3, reflink-copy, rand_chacha, rayon, serde, thiserror, tracing, tokio |
| `kura-engine` | 編集の操作エンジン：文書・値・形・メタデータの写し方・操作と登録・描画・解析・コーデック（固定の Rust のもの）・実行とプレビュー・エディタの履歴。段 10 の部品は、実行器の `render/`（ノードのキャッシュ `cache`・差分の計画と差分の適用 `incremental`・範囲 `region`・範囲の描画とスポイト `area`・変わった範囲 `delta`・エディタの表示の経路 `view`（`Engine::render_view`）・プレビューの段 `preview`・メモリの見積もり `estimate`）、エディタのセッション `session/`（`EditSession`）、メモリの予算 `budget`、予約の部品（`monitor` の `Latest`・`Ticket`）、ベンチのワークロード `testing::bench`。M11 で 3D（glb）の読み手とソフトウェアの描画 `model`（SceneKit を使わない。決定 9。ファズの対象 `model_glb`。docs/editing.md §9.10）と、SVG の文字を描くフォントの入れ物を受ける口（`codec::SvgFonts`。中身は kura-mac が渡す）を足した。スレッドプールは作らない（呼び手のプールの中で描く）。DB・ジョブ・Tauri を知らない（ADR-134・154、§15） | serde, serde_json, thiserror, blake3, rayon, rand_chacha, libm と、版を固定したコーデックのクレート（docs/editing.md §9）。specta は feature |
| `kura-mac` | `MediaBackend` trait の macOS 実装（サムネイル生成、メディア情報、音楽のジャケット取得、WKWebView のスナップショット、「透明度を下げる」設定の取得）と、ffmpeg との振り分け。編集の Platform の段のコーデック（ImageIO・AudioToolbox の読み取り、AudioToolbox の AAC の書き出し、`kura_codec_caps`。段 9、ADR-153）と、アプリのコーデックの組 `full_codec_set`。物理メモリの大きさ `physical_memory`（編集のメモリの予算の既定に渡す。段 10）。M11 で足したもの：ImageIO のアルファを保つサムネイル・CoreText のフォントのサムネイルと情報（`thumbs`）、SVG の文字を描くシステムのフォント（`fonts`：mmap して `pinned_options` で渡す）、1 MiB 以上の確保を OS へすぐ返す確保器（`alloc` の `ReturningAllocator`。アプリと kura-devtools の `#[global_allocator]`。§7、ADR-163）と、libmalloc に解放した領域をすぐ返させる環境変数の名前 `SPACE_EFFICIENT_ENV`（M13 段 7。ADR-183） | kura-core, kura-engine, serde, serde_json, tracing, libc（macOS のみ。mmap）, swift-rs（ビルド時のリンクのみ） |
| `kura-devtools` | ダミーライブラリの生成、ベンチマーク（編集の `bench edit`。NFR-11〜17）、コマンドラインからの取り込みと確認、編集のメモリの見積もりの煙のテスト（`mem_smoke`）。M11 で形式の見本（`assets`）、kura:// と CSP の自己点検のライブラリ（`selftest-library`）、`bench thumbs-job`・`bench svg-worker`・`bench analyze`・`bench migrate`・`bench query --fake-facts`、M12 でアプリの道の `bench editor`・`bench save`、M14 で一括加工のジョブの通しの `bench batch`、M15 でプロジェクトの照らし直しの `bench project`（§13） | kura-core, kura-engine, kura-mac |
| `src-tauri`（`kura-app`） | コマンド（戻り値の `AppError` と code は `error.rs`。§3）、kura:// プロトコル、ウィンドウ（main の移動の制限 `navigation`。§11）、イベント、状態の保持（開く処理の鍵 `AppState::opening`）、エンジンの部品を作る口（`engine` の `MacEngineFactory`。§15）。`main` は `--kura-svg-worker` で起動されたら Tauri を始めずに SVG の働き手として動く（§7） | すべて |

`kura-core` は `MediaBackend` trait（`probe`、`image_thumbnails`、`video_thumbnails`、`audio_artwork`、`font_thumbnails`（M11））と、エンジンの部品を作る口 `edit::EngineFactory`（M11。§15）だけを知り、実装（`kura_mac::media_backend()`・`MacEngineFactory`）はライブラリを開くときに注入します。テストでは偽物の実装（`media::fake::FakeBackend`）を使います。Linux 上でも `kura-core` のテストが通るようにします。

## 3. IPC コマンド一覧（初期）

戻り値はすべて `Result<T, AppError>`。`AppError { code: string, message: string }`。code の例：`NotFound`、`InvalidQuery`、`Invalid`、`ToolMissing`、`Io`、`Db`、`Conflict`、`Internal`。ライブラリを新しい版にできずに開けないときは `LibraryTooNew`（新しい版の Kura で作られた）・`NoSpace`（空き容量）・`BackupFailed`（当てる前のバックアップ）・`UpgradeFailed`（当てる失敗。失敗した 1 つを戻した。それより前に当てたものは残り、途中の版なら `message` がそう言う）で、フロントは code で文言を選び、`message` を説明に出す（M11。docs/data-model.md §5）。ほかのアプリ（Kura を 2 つ動かした・開発版と本番版・`kura-devtools`）が同じライブラリを開いているときは `LibraryInUse`（ライブラリのロック `library.lock` を取れない。開く側は DB・バックアップ・staging の掃除・知らせのどれもしない。画面は見出し「このライブラリはほかのアプリで開かれています」と、もう一方を終了してから開き直す説明を `ja.ts` から出す。`message` は見出しを含むので説明には使わない）（M12。docs/data-model.md §1）。別のライブラリへ切り替えるとき（`library_open`）は、Rust が今のライブラリを閉じる前に開く先のロックを取り（`AppState::replace_session`）、取れなければ今のライブラリを開いたまま `LibraryInUse` を返す（フロントは知らせの一行）。開いているのと同じライブラリを開き直すとき（場所の書き方が違っても、ロックファイルのデバイスと i ノードで見分ける）は、閉じてから開く。作るとき・ライブラリでない場所を開くときの失敗は、今までどおり前のライブラリも閉じている。その場で用意する表示（アニメの帯）が大きすぎるときは `TooLarge`（1 辺 8,192・16M 画素・メモリの予算の全体を超える。やり直しても同じ）、メモリの予算が空いていないときは `Busy`（少し待てば通る。画面は「混んでいます。もう一度押してください」）（M11）。保存（M12）の kura-core のエラーは、`TooLarge`（文書・値・メモリの予算の全体を超える）が `TooLarge`、`Unsupported`（書けない出力の形式など）が `Invalid`、`Mismatch`（途中の版を作り直した値が記録と合わない・アンカーが壊れている）が `Conflict`、`Canceled`（中止。作業用の PCM を作る途中など。M13）が `Conflict` になる。エディタを開く（`edit_open`）は、同じアイテムの前の保存が終わっていなければ `SavePending`（ADR-189。`Busy` と違い、予算ではなく保存を待つ。画面は「前の保存が終わっていません」のシート）。エディタの保存（`edit_save`）は、文書の出力の形式をこの環境で書けなければ（MP3 で ffmpeg がない、など）、保存を積む前に `FormatUnavailable` で断る（M13 段 3。`message` に代わりの形式が入る：音声は Ogg Vorbis、Ogg Vorbis に書けない形（9 チャンネル以上・8〜192 kHz の外）なら WAV、画像は PNG。画面は形式を選ぶシートを出す。docs/editing.md §14）。

| 領域 | コマンド | 説明 |
|---|---|---|
| ライブラリ | `library_create(path)` / `library_open(path)` / `library_info()` | ライブラリの作成・オープン・概要 |
| | `library_restore()` → `{ info, lastPath, error? }` | 起動時に前回のライブラリ（`KURA_LIBRARY` があればそれ）を開く。前回の場所が見つからなければ `info` も `error` も空で前回の場所を返し、開けなければ `error`（`AppError`。上の code）に理由を入れて返す（失敗にはしない） |
| | イベント `library://upgrade`（`{ phase: started \| finished \| failed, path, fromVersion, toVersion, dbBytes, elapsedMs, error }`） | `library_restore`・`library_open` の中で DB を新しい版にするとき、`started` のあと `finished` か `failed` を 1 つ送る（当てるものがない・新しいライブラリでは送らない）。フロントは `started` から 300ms を超えたら「ライブラリを更新しています」を出す（M11 の決定 1。`stores/upgradeStore`）。知らせは開く IPC の中で来るので、フロントは開く IPC より先に購読し（`watchUpgrades`）、`library_restore` は起動の間に 1 回だけ呼ぶ（`libraryStore.restore`）。Rust は開く・作る・戻す処理を 1 つの鍵（`AppState::opening`）で直列にする |
| | `library_check_location(path)` → `{ path, status, syncService }` | 置き場所の確認（`.kuralib` の補完、`new` / `existingLibrary` / `occupied`、同期フォルダの中か） |
| 取り込み | `import_preview(paths)` | 種類別件数・合計サイズ・重複の見込み・フォルダ木を返す |
| | `import_start(paths, options)` → `JobId` | 取り込みジョブを開始 |
| 一覧 | `items_query_ids(utcOffsetMinutes, view?, collapseUnits?, query?, sort?)` → 生バイト | 一覧の ID と縦横比を並び順で、日付見出しのグループ付きで返す。`[件数 u32][id u32 × N][縦横比×1000 u16 × N][グループ数 u32][開始位置 u32 × G][日 i32 × G]`（LE）。縦横比が分からないもの（音楽など）は 1000。日は `utcOffsetMinutes` の時差で区切った 1970-01-01 からの日数。tauri-specta を通さず `tauri::ipc::Response` で返す（フロントには ArrayBuffer で届く。ラッパーは `src/ipc/items.ts`。ADR-33） |
| | （`view`） | `{ kind: 'all' \| 'recent' \| 'unsorted' \| 'untagged' \| 'trash' }`、`{ kind: 'random', seed }`、`{ kind: 'folder', id }`（子孫フォルダの分も含む）、`{ kind: 'unit', id }`（ユニットの並び順）、`{ kind: 'smart', id }`（スマートフォルダ）、`{ kind: 'project', id }`（登録したプロジェクトで今使っている素材。照らし直しで一致したファイルのアイテム。ゴミ箱は除く。M15 段 6）。`query` は検索の文字列（docs/search-query.md。解析できなければ `InvalidQuery`）で、一覧の種類の条件に AND で重ねる。`sort` は `{ key: imported \| captured \| name \| rating \| duration \| size, desc }`。日付の見出しは追加日・撮影日で並べたときだけ（撮影日のないものは日 `-2147483648` のグループ）。ランダム・ユニットの中は見出しなし、ゴミ箱は入れた日の新しい順で、並び順は使わない |
| | （`collapseUnits` が true のとき） | set ユニットに属するアイテムを、最初に一致したメンバーの位置で 1 件のユニットにまとめる。ユニットは `0x8000_0000 \| unit_id` で表し、縦横比は表紙のもの。ゴミ箱とユニットの中ではまとめない |
| | `items_get(ids)` → `ItemSummary[]` / `units_get(ids)` → `UnitSummary[]` | 最大 200 件。要求した順で返し、ないものは省く。M11：概要に素材の表示の値（`thumbRev`・`analysisState`・`alpha`・`pixelArt`（実効値）・`pixelArtSetting`（null は自動）・`animated`・`frameCount`（格子があれば帯で使う数）・`hasLoop`）を足し、ユニットの表紙（`cover`）にも `thumbRev`・`analysisState`・`alpha`・`pixelArt`。実効値は素材の欄（`item_asset_get`）と同じ関数（`kura_core::asset::effective`）で決める |
| | `item_detail(id)` → `ItemDetail` | タグ・フォルダ・ユニット（set のメンバー、または参照フォルダに入っている folder ユニット）・取得元を含む |
| 素材（M11） | `item_asset_get(itemId)` → `AssetDto` | インスペクタの素材の欄：解析の進み具合（`analysisState`。DB の綴り）、解析の事実（`facts`：画像は透過・色数・ドット絵の倍率と自動の判定・コマの数、音声はラウドネス・ピーク・ループ点・レート・チャンネル・ビット。台帳の行を経て `media_facts` から。未解析は null。音声の長さ `frames`（M13）は解析の読み取りの記録 `kura.read`（analysis_results）の今の版の値で、なければ null。試聴のループの長さ超えの表示と波形の区間に使い、試聴は /pcm の応答の長さを使う）、利用者の設定（`settings`：ドット絵・倍率・格子・コマの長さ・ピボット・タグ・試聴のループ（M13）。`asset_settings`）、実効値（`effective`：ドット絵は「設定 ?? 自動 ?? 偽」、アニメとして回せるか、コマの数）、格子の推定（`gridEstimate`。M12：解析の結果 `image.sprite_grid` が今のエンジンの版のときだけ、最良の候補の格子・列・行・中身のあるセルの数。使うコマの数は中身のあるセルの数で、すべてに中身があれば null。版違い・候補なし・読めない・画像の大きさに合わないものは null。格子のシートの「推定を使う」が使い、自動では当てない）、フォントの情報（`font`：書体名・スタイル・字の数・形式）、3D の情報（`model`：頂点・三角形・材質・大きさ（範囲の max − min。`codec_info` の `model.size`）・描けない拡張）。DB だけを読む |
| | `item_asset_settings_set(ids, patch)` → 変えた数 | 右クリックとメニューバーの「ドット絵として表示 ▸」の複数の選択にも使う（一覧のキャッシュにない ID もそのまま送る）。画像の欄は画像だけ、試聴のループ（`loopRange`。M13）は音声だけに付ける（ほかの種類の ID・欄、ない ID は飛ばす）。`patch` は省いた項目を変えない：`pixelArt`（`auto`・`yes`・`no`）、`pixelScale`・`frameMs`（0 は自動）、`grid`・`pivot`・`loopRange`（`"clear"` か `{ set }`。`loopRange` の `set` は `{ start, end }` のフレームの半開区間）、`animTag`（空文字は自動）。セルが 1 つもできない格子・セルの数を超えるコマの数・始め ≥ 終わりの試聴のループ・解析の読み取りの記録（`kura.read`）で分かる長さを超える試聴のループがあれば、どれも変えずに `Invalid`。すべて自動に戻れば行を消す。試聴のループのシートは 1 件で呼ぶ |
| | `item_anim_get(itemId)` → `AnimDto` | アニメの帯の情報（`hash`・`version`・`rev`・`canvasW`・`canvasH`・`cols`・`frameCount`・`durations`（ms。0 はそのまま）・`tags`（`name`・`from`・`to`・`direction`（`forward`・`reverse`・`pingPong`・`pingPongReverse`）・`repeat`））。帯がなければその場で作って `anim/ab/<hash>-1.png` に書く（ジョブにしない。§4）。コマ f の左上は `((f % cols) × canvasW, ⌊f / cols⌋ × canvasH)`。帯は `/anim/{hash}/{version}`、`rev` が 0 でなければ `?r={rev}` を付ける（格子を変えると変わる）。1 枚の画像で格子もなければ `Invalid`、大きすぎれば `TooLarge`、混んでいれば `Busy` |
| | `items_selection_info(ids)` → `SelectionInfo` | 複数選択のインスペクタ用：評価とメモ（全件が同じときだけ）、タグとフォルダ（付いている件数付き） |
| | `library_counts()` → `{ all, recent, unsorted, untagged, trash, captures }` | サイドバーの件数。グリッドを出したあとに別に取る（NFR-01 に響かないように） |
| エディタ（M12・M13・M22） | `edit_open(itemId, viewport, fromDraft?, flattenLayers?)` → `{ session, itemId, baseVersion, source, originalFormat, pixelArt, draft: { exists, fresh, updatedAt, opened }, result, recipe, layersUnfolded, layerImportWarnings }` | 画像・音声のエディタを開く（ライブラリに 1 つ。前のエディタは閉じる。画像と音声だけ。音声は M13 段 4）。元を読み（アンカーがあればアンカー。音声の WAV・AIFF・アンカーは遅延の源で全体を読まず、直接読めない形式の長い音声は作業用のファイルにしてから開く。docs/editing.md §9.11。M22 段 3 で未編集の PSD・1 コマ Aseprite は `flattenLayers: true` でない限り §22.3 標準形レイヤー文書へ自動展開し、初回 `dirty = false`・`layersUnfolded: true`・未対応要素の警告一覧 `layerImportWarnings` を返す。`flattenLayers: true` で合成済み 1 枚画像として開き直せる）、予算の取り置きを立てる。`source` は元の形の要約（`kind`・`width`・`height`・`frames`・`format`（画素の形式。ファイルの形式ではない）・`audio: { rate, channels, frames, bits, float, loop, decoder, lazy }`（音声だけ））、`originalFormat` は元のファイルの形式（版 0 の拡張子の形式。出力の形式の「元と同じ」が書く形式で、元と違う形式で保存したアイテムでは今の拡張子と違う）。下書きがあれば `draft.exists`（`fresh` が偽なら、その土台で保存すると `Conflict`）。`fromDraft: true` なら下書きの文書と土台で開く（保存していない文書）。同じアイテムの保存のジョブが終わっていなければ（待ち・実行中・一時停止。別名で保存・版に戻すも元のアイテムで数える）、`fromDraft` によらず開かずに `SavePending`（セッションを作らないので手は届かず、下書きは変わらない。ADR-189）。`result` は下の `edit_step` と同じ形（文書は全体）。読む予算が全体を超えれば `TooLarge`、空いていなければ `Busy`。直接読めない形式の長い音声は作業用のファイルを作る間（60 分の FLAC で約 3 秒）返らず、その間に閉じる（下の `edit_cancel_open`）・ほかを開く・ライブラリを閉じると `Conflict`（中止。書きかけを消す）、ディスクの空きがなければ `NoSpace`、流しの道具がなければ `ToolMissing` |
| | `edit_open_recipe(itemId, viewport, recipe)` → `edit_open` と同じ形と `recipe: { id, name, description, bindings, withFormat }` | レシピの見本のモード（M14 段 7。docs/editing.md §4.3「見本で編集」、ADR-199）：見本のアイテムの元（版 0 の空の文書）にレシピ `recipe` を継ぎ足して開く（結び付けはエディタの文書のノードに付け替えて返す）。下書きは置かず・開かず（`draft.exists` は偽）、`edit_save` は上書き・別名・版に戻すのどれも `Invalid` で断る。中身は `recipe_replace` でレシピへ戻す。N → 1 のレシピ・今の Kura で当てられないレシピは `Invalid`、ないレシピは `NotFound`、前の保存が終わっていない見本は `SavePending`（ふだんの開き方と同じ）。ふだんの `edit_open` の返り値の `recipe` は null |
| | `edit_step(session, steps, viewport)` → `{ status, created, rejected, doc, view, selection, notices }` | 手をまとめて当て、描くのは最後に 1 回（docs/editing.md §12.12）。手は `commit { edit, mode }`（`edit` は kura-engine の `Edit`、`mode` は `step`・`merge`。M25 段 4 で `layer.effects` ノードに対する `SetEnabled`・`RemoveNode`・`SetParam`・`SetParams`・`SetMultiParams` は親 `layer.blend.offset` を `effects_pad` 差分だけ 1 手原子補償する）・`preview { edit }`（`layer.effects` 0 ドリフト補償を含む）・`commitPreview { mode }`・`cancelPreview`・`undo`・`redo`・`seal`・`paint { actions, target?, targetLayer? }`（描画・修正の動作を 1 手で確定：M23 段 4 で `target: EditPaintTargetDto`［`{ type: "backboneTail" }`（平坦文書互換：末尾が有効な `paint.actions` なら追記・ほかなら末尾追加）・`{ type: "background" }`（背景 `root_paint_node` へ追記／初回は真の根直後へ挿入＋先頭レイヤー入口繋ぎ替え）・`{ type: "layer", node }`（対象画素・画像レイヤーへ累積 `offset` 逆写像［`delta` 非シフト］して追記／`image.resize` 下流へ新規追加）］を追加。旧 `targetLayer` も後方互換で受理し、`target` と `targetLayer` の同時指定は `Invalid` で拒否）・`paintStream { actions, target? }`（M23 段 4。`EditSession::preview_continue_if` で同一ターゲットの仮描画ストリームへチャンク追記し、別ターゲットや無関係な未確定プレビューがある場合は `head()` から新規開始。ポインタ離上は `commitPreview { mode: "step" }` で 1 手確定、中断は `cancelPreview` で 0 汚染破棄）・`autoAdjust { node }`（M19 段 5。`adjust.levels`・`adjust.white_balance` のノードの入力 0 を等倍解析して自動補正の引数を `SetParams` の 1 手として確定する。1 枚の画像だけ。`adjust.levels` は `master` を設定し `red`・`green`・`blue` を既定恒等へ戻す。M21 段 4 でマスク付き調整ダイヤモンド内の `op_node` にも対応）・`whiteBalancePick { node, frame, x, y, inNodeSpace }`（M19 段 7。`adjust.white_balance` のノード入力の等倍 1 画素の線形 RGB から色温度・色かぶりを逆算し `SetParams` 1 手で反映する。`inNodeSpace` が偽のときは出力座標を `Plan::space_chain` で逆写像する。M21 段 4 でマスク付き調整ダイヤモンド内の `op_node` にも対応）・`applyPreset { recipeId, at }`（M19 段 7。画像 `each` レシピを `doc::compose_at(..., ComposeOutput::KeepBase)`＋`Edit::Replace` で位置 `at` へ 1 手挿入する）・`applySelectionAdjust { op, v, params, at? }`・`applySelectionFill { color, opacity, blend, at? }`・`applySelectionErase { opacity, at? }`・`applySelectionCrop`（M21 段 4。画面状態の選択範囲 `SelectionState` からマスク鎖＋末尾 `mask.refine` を展開し、`InsertSubgraph` 1 手でマスク付き調整・塗り・消し・切り抜き［単一整数矩形は `image.crop` 1 ノード、非矩形・ぼかし・反転は反転 `mask.erase`＋`image.crop`］を挿入して選択を自動解除する。1 枚画像専用）・`paintNodeMask { node, actions }`・`removeNodeMask { node }`（M21 段 4・段 6 向け。確定済みマスク付き操作のマスク枝への筆加筆と、`layer.blend` のマスク解除＋調整ノード昇格を 1 手で行う）・`unifiedUndo`・`unifiedRedo`（M21 段 4。選択操作・文書操作・適用［1 回で文書 Undo と適用直前の選択復元］を 1 本のタイムラインで戻す・やり直す）・`addPixelLayer`・`addImageLayer`・`addAdjustmentLayer`・`addGroupLayer`・`removeLayer`・`duplicateLayer`・`moveLayer`・`groupLayers`・`ungroupLayer`・`setLayerClipped`・`setLayerMeta`・`setLayerVisible`・`setLayerBlend`・`addLayerMask`・`removeLayerMask`・`setLayerTransform`・`mergeDown`・`mergeLayers`・`flattenLayers`（M22 段 2。`ChainTarget::{root, group, clip}` 鎖への 4 種レイヤー追加・複製 0 B 共有・階層跨ぎ移動・グループ化／解除・クリッピング座標不変条件・非描画 `SetNodeMeta`・通過⇔分離 1 手変換・レイヤーマスク・軸平行拡大縮小／通過グループ一括移動・可逆 PNG 一時固定ブロブ結合／平坦化）・`setLayerFreeTransform`・`setLayerWarp`・`applyPerspective`・`liquifyStream`・`transformNodeMask`・`warpNodeMask`・`transformSelectedPixels`（M24 段 4。平坦背骨・背景［`canvas: keep` 固定］・画素／画像／分離グループへの自由変形・ワープ［`Limits` 事前クランプ・末尾同種ノード `SetMultiParams` 再編集＆`base_offset` 0 ドリフト復元・通過グループ案内拒否］、背骨末尾／指定ノードの遠近の補正、`preview_continue_if` によるゆがみストリーミング［`StreamKind::Liquify` 独立管理・オフセット逆写像］、レイヤーマスク／確定済みマスク枝への `outside: mask` 自由変形・ワープ、および外殻 `layer.blend(prev, F, normal, 1.0, (0,0), mix, role = SelectionTransform)` 包摂の選択画素切抜 1 単位ダイヤモンド変形［`Preview` 選択維持・`Commit` 1 手 Undo＋自動解除］）・`addTextLayer`・`updateTextLayer`・`addShapeLayer`・`updateShapeLayer`・`convertShapeToPath`・`setLayerEffects`・`removeLayerEffects`（M25 段 4。ライブラリ `font` アイテムの `InputRole::Fixed` 参照による文字レイヤー追加・非破壊更新［書式／フォント切替・アンカー原点 0 ドリフト補償］、図形レイヤー追加・非破壊更新（段 6 で任意 `anchorDelta` を追加しハンドル拡縮時のオフセット原子補償に対応）・`shape_to_vector_path` 1 手等価パス変換、および文字／図形／画素／画像／分離グループ／`ClippedBase` への `layer.effects` 追加・更新・撤去［`effects_pad` 差分 0 ドリフト 1 手原子補償・調整レイヤー／通過グループ拒否］）・`handle { handle, node, mode }`（M13 段 4。音声のハンドル：`handle` は `{ type: "trim", start, end }`・`{ type: "fadeIn", end }`・`{ type: "fadeOut", start }`・`{ type: "loop", range: { start, end } \| null }` で、どれも表示している出力のフレーム。`node` のノードの引数にし（Rust が下流の時間の写しを逆にたどる。外したノードは有効に戻す）、null なら末尾に足す。`mode` は `preview`・`step`・`merge`。写せない・操作の違うノードは断る）。`viewport` は種類の和で、画像は `{ type: "image", frame, rect（等倍のキャンバスの座標。null は全体）, scale（等倍の 1 画素あたりの装置の画素）, interacting, focus }`（段は Rust が決める）、音声は `{ type: "audio", visible, spans, interacting, focus, work, spec?, spectro?, dynamics? }`（区間は出力のフレームの `{ start, end }`。`spans` は描いて配ってほしい区間で 4 つまで、先のものほど優先。短い音声（出力の値が 32 MiB 以下）は全体を描くので見ない。`visible` は見えている区間で、波形の段の作り直しを見えている所から進める順と、スペクトログラムの段と作る区間に使う。`spec`（M17 段 4。省けば空）はスペクトルのタイルの頼み `[{ node（null は文書の出力で向きは "output"。ノードは出力の時間の写しの連鎖にあるもの）, side: "input" \| "output", channel: { type: "index", index } \| { type: "mid" \| "side" \| "sum" }, spans（出力のフレーム。先のものほど先に作る） }]` で 2 つまで（前と後）。`spectro`（M17 段 8。省けば null）はスペクトログラムの頼み `{ node, side, channels: { type: "split" } \| { type: "one", channel }, width（面の幅。CSS の画素）, anchor（作り始める所。出力のフレーム。null は見えている区間の頭） }` で、段は Rust が `visible` と `width` から選ぶ。`dynamics`（M18 段 5。省けば null）は圧縮量の段の頼み `{ node, width（面の幅。CSS の画素）, anchor（作り始める所。再生位置か、止まっていればカーソル。出力のフレーム。null は見えている区間の頭） }`）。`status` は `{ rev, head, provisional, canUndo, canRedo, dirty, saving, needsReopen }`、`doc` は前に返した文書からの差分（`base`・`order`・変わったノード［`id`・`op`・`v`・`enabled`・`inputs`（M21 段 4、`PortRef[]`）・`params`・追記の配列は数だけ・`meta?`（M22 段 1）］・`outputs`）、`view` は `shown { view }`・`superseded`（新しい要求に取って代わられた。手は残る）・`failed { problem }`（手は当たったまま）、`selection` は 1 枚画像エディタの現在の画面選択要約 `EditSelectionDto \| null`（M21 段 4）。`view` も種類の和で、画像は `{ type: "image", rev, level, …, spaceReset, nodes: [{ id, inFormat, outFormat, mappableFromOutput }], layers?: EditLayerTreeDto, changed }`（`nodes` は M19 段 7。`Plan::space_chain` 由来のノードごとの画素形式遷移と出力座標からの逆写像可否。M21 段 4 でマスク付き調整ダイヤモンド内の `op_node` を `blend` と同一座標空間として透過反映。`layers` は M22 段 2 のレイヤー階層ツリー要約。M23 段 4〜5 で `EditLayerTreeDto` に背景描画ノード ID `rootPaintNode: number \| null`・背景アルファ有無 `rootHasAlpha: boolean`・背景画素形式 `rootFormat: string \| null` を、`EditLayerSummaryDto` に枝出力画素形式 `format: string \| null` を追加。M24 段 4 で `EditImageViewDto` に親背骨 `SpaceMap::Reset` 有無 `spaceReset: boolean` を、`EditLayerTreeDto` に `rootTransformNode`・`rootWarpNode`・`rootLiquifyNode` を、`EditLayerSummaryDto` に末尾排他 `transformNode`・`warpNode`・`liquifyNode` を追加。M25 段 4〜5 で `EditLayerKindDto` に `"text"`・`"shape"` を、`EditLayerSummaryDto` に省略可能フィールド `textNode`・`shapeNode`・`effectsNode`・`effectsEnabled`・`effectsPad`・`textOrigin`・`shapeOrigin`・`hasDownstreamTransform`・`textFontHashes` を追加し、`Dim::AtMost` の `text.render` 枝も `resolve_port_image_dims_and_fmt` で冷キャッシュ実寸法を供給）、音声は `{ type: "audio", rev, rate, channels, frames, loop, markers, samplesId, changed（{ type: "all" } か { type: "spans", spans }。出力のフレーム）, metaChanged, valid（PCM を取れる区間）, peaks: { rev（段の世代）, rate, channels, frames, bins, tileBins, changed, pending }, sourceMap（元への写しの区分。null なら聞き比べを出さない）, nodes: [{ id, op, enabled, inRate, inFrames, marks }], loudness, work, workStalled, warnings, drawnNodes, ms, solving, spec: [{ node, side, channel, key, rate, frames, n, hop, bands, map（出力 → ポートの写しの区分）, maxChunks（1 回の頼みで受け付けるチャンクの数。超えた分は頼みの順で切る）, ready（置き場にあるチャンクの番号の区間）, pending }], specAverage: [{ request, key, phase: { type: "idle" \| "measuring" (progress) \| "ready" \| "failed" (message) } }], spectro: { node, side, portChannels, channels（作るチャンネル。選べないものを頼めば空）, key, rate, frames, n, hop, bands, map, level（時間の縮小の段）, perColumn（1 列の STFT のフレームの数）, ready（置き場にそろった段のタイルの番号の区間）, pending, wanted, built（頼んだチャンクの数と、そろった数） } \| null, dynamics: { node, key, rate, frames, inChannels, outChannels, layout（系列 i が表すもの：{ band（ダイナミック EQ のバンドの番号。ダイナミクスは null）, signal: { type: "channel", index } \| { type: "mid" \| "side" }, active } の並び）, map, bin（見えている区間のために選んだ段のビン）, ready（置き場にある選んだ段のタイルの番号の区間）, fine（置き場にあるビン 256 のタイルの番号の区間。メーター）, pending, extent（作ったチャンクの系列の最も低い値・最も高い値。0.01 dB。{ low, high } \| null）, complete } \| null }`（意味は docs/editing.md §12.8・§12.12）。計画を作れない手は `rejected { index, problem }` で断り、状態を変えない（指摘はノード・引数つき）。画像は `changed` のタイルを、音声は `valid` の区間の PCM と `peaks.rev` のタイルを §4 の `/edit` で取り直す |
| | `edit_view(session, viewport)` → 同上 | 表示だけ（パン・ズーム・段の変更・音声の区間の変更）。保存のジョブが終わったあとの状態（土台・`dirty`・`needsReopen`）もこれで取り直す。音声のビューポートの `work: true`（操作中でない）は、裏の仕事（波形の段の作り直し・長い音声のラウドネスの計り）を 1 回 40 ms まで進める（波形の段が先）。表示の `work` が真か計っている間は、フロントが手が止まってから頼み直す。その頼みで誤り・予算の断りのために 1 チャンクも進まなければ `workStalled` が真で、フロントは待ってから頼み直す（docs/editing.md §12.12）。申告した解析の流し解きが重い手の間（M17 段 3）は、その流し解きも同じ区切りで（操作中でも）進め、表示は最後に公開した rev の計画で描く：表示の情報の `solving`（進み 0〜1）が立ち、表示の `rev` は `status.rev` より古い（docs/editing.md §18.3） |
| | `edit_sample(session, frame, x, y)` → `{ rgba, index }?` | スポイト：今の rev の等倍の値の 1 画素（キャンバスの座標。画像の外は null）。描いている途中の表示（`edit_step`・`edit_view`）は止めない（表示の要求ではないので、`superseded` を起こさない） |
| | `edit_histogram(session, frame, target?)` → `{ rev, frame, node, r, g, b, y, count }?` | 表示用ヒストグラム（M19 段 5・段 7。docs/editing.md §19.3・§19.7）：`target`（省けば `{ type: "output" }`、または `{ type: "nodeInput", node }`）の `frame` 全体を粗い段（長辺 ≥ 512 px の最粗段。段に描けない値は等倍）で描き、`image.histogram` と同じ関数で 256 ビンの `r`・`g`・`b`・`y` と `count`・`node`（出力は null、ノード入力はその ID）を数えて返す（解析キャッシュには登録しない。出力指紋 × 段 × フレームで最大 16 件キャッシュ）。表示（`edit_step`・`edit_view`）を止めず、新しい手・表示の要求が来たらすぐ中断して null を返す（フロントは古い `rev` や null を破棄する）。予算が空いていなければ `Busy` |
| | `edit_compare_view(session, viewport, target)` → `shown { view }` \| `superseded` \| `failed { problem }` | 画像エディタの非破壊比較表示（M19 段 7。docs/editing.md §19.7）：`target` は `{ type: "original" }`（元の画像）または `{ type: "nodeInput", node }`（指定ノードの直前。M21 段 4 でマスク付き調整ダイヤモンド内の `op_node` にも対応）。通常の表示キャッシュ・`EditSession`・`RequestQueue` を一切汚さない独立経路で比較タイルを用意し、`EditImageCompareViewDto { key, level, fullWidth, fullHeight, tile, frames, format, colorSpace, mapping: { scaleX, scaleY, offsetX, offsetY } \| null, fallback }` を返す（`mapping` は `Plan::space_chain` 由来の軸平行アフィン対応、非可逆・回転・トリミング等は null）。タイルは下の `/edit/{session}/compare/...` から配信する |
| | `edit_selection_op(session, op, viewport)` → `shown { selection }` \| `superseded` \| `failed { problem }` | 画像エディタの画面状態選択範囲（`SelectionState`。M21 段 4・M24 段 4。docs/editing.md §21.5・§24.5）：`EditSession`（`rev`・`dirty`・下書き・保存）を一切変更せずに `op`（`shape`・`wand`・`colorRange`・`paint`・`refine`・`transform`・`warp`・`commitPreview`・`cancelPreview`・`selectAll`・`invert`・`clear`・`undo`・`redo`・`loadFromNode`・`view`）を独立キューで評価し、`EditSelectionDto { active, provisional, gen, level, fullWidth, fullHeight, width, height, tile, bounds, tiles, empty, refine, canUndo, canRedo, unifiedCanUndo, unifiedCanRedo }` を返す（1 枚画像専用。音声・フレーム列は `Invalid`）。非空タイルは下の `/edit/{session}/selection/...` から配信する |
| | `edit_mask_view(session, node, viewport)` → `shown { view }` \| `superseded` \| `failed { problem }` | 確定済みマスク付き操作（`layer.blend`・`mask.fill`・`mask.erase`）のマスク枝を評価して右パネルのマスクサムネイルや覆い表示向けにタイル配信可能にする（M21 段 4・段 6。`EditSession` は変更しない）。`EditMaskViewDto { key, rev, node, level, fullWidth, fullHeight, width, height, tile, tiles, empty, ms }`（`key` は 16 桁小文字 16 進）を返し、タイルは下の `/edit/{session}/mask/...`（最大 16 件・32 MiB 上限 LRU、同一 `(node, level)` は置換、`register_external`＋`lease.extra` で対話予算計上）から配信する |
| | `edit_layer_thumb(session, node)` → `shown { thumb }` \| `superseded` \| `failed { problem }` | 指定レイヤーの枝出力を長辺 96 px 目標の最粗プレビュー段で評価して右パネルのレイヤーサムネイル向けにタイル配信可能にする（M22 段 2。`EditSession` は変更しない・`SeamLastGuard` 保護）。`EditLayerThumbDto { key, rev, node, level, fullWidth, fullHeight, width, height, tile, tiles, empty, colorSpace, ms }`（`key` は 16 桁小文字 16 進）を返し、タイルは下の `/edit/{session}/layer/...`（最大 64 件・32 MiB 上限 LRU、同一 `(node, level)` は置換、`register_external`＋`lease.extra` で対話予算計上、`relieve()` 優先解放）から配信する |
| | `edit_detect_horizon(session, node, frame)` → `{ angle, confidence }?` | 傾き・回転の［水平を提案］（M19 段 7。docs/editing.md §19.7）：`image.rotate` ノードの入力 0 を粗い段（最小長辺 1,024 px・上限 2,048 px）で描画し中立灰合成 RGBX8 バッファへ詰めたうえでセッション錠を解放し、`kura-mac` の Apple Vision `VNDetectHorizonRequest` へ渡す。検出時は時計回り正の度（`[-180, 180]`）と信頼度を返し、未検出・非水平画像は null。決定的な文書計算には一切関与しない |
| | `edit_snap(session, frame, radius)` → `{ frame, found }` | 音声のエディタ（M13 段 4）：今の rev の出力で、`frame` に最も近いゼロ交差（チャンネルの和の符号が変わる所。半径 `radius` フレーム、4,096 で切る。なければ `found: false` で `frame` のまま）。表示の外なら区間だけを描いて読む。描いている途中の表示は止めない。予算が空いていなければ `Busy` |
| | `edit_eq_curve({ params, rate, channels, points })` → `{ freqs, total, bands: [{ index, db, sections }], fir }` | イコライザの曲線（M17 段 2。docs/editing.md §18.5）：`audio.eq` の引数（ドラッグの仮の値でよい）とそのノードの入力のレート・チャンネルの数で、20 Hz〜ナイキストの対数の格子（`points` 点、2〜2,048）のバンドごと・合成（全バンドの和 ＋ 出力の利得）の利得（dB）と段の係数 `[b0, b1, b2, a1, a2]` を返す。直線位相（M17 段 7。§18.6）の合成は実際の FIR の応答で、`fir`（`{ taps, delayFrames, capped }`。最小位相・段がないときは null）に長さ・遅れ（前のリンギングの最大）・上限に届いたかを添える。式は Rust だけにあり、フロントは点を描くだけ。描かず、セッションも描画の錠も待たない。引数が読めない・範囲の外・推論で断る（ナイキスト以上のローカットなど）なら `Invalid` |
| | `edit_spec_average(session, { node, side, channel, start, end })` → `{ type: "measuring", progress } \| { type: "ready", frames, mean: [dB], max: [dB] } \| { type: "failed", message }` | 音声のエディタ（M17 段 4）：今の rev の出力の区間 [start, end)（出力のフレーム）の、`kura-spec/1` の帯ごとの平均（パワーの領域）と最大（dB。−120 で止める。`frames` が 0 なら空）。ノードの入力・出力も指せる（区間は時間の写しでポートに写す）。求めるチャンクが少なければその場で `ready`、多ければ予約して `measuring` を返し、裏の仕事（`edit_view { work: true }`）で求める（表示の `specAverage` が `ready` になったら頼み直すと、覚えた値（8 件）が返る）。描いている途中の表示は止めない |
| | `edit_measure(session, target?)` → `{ type: "idle" } \| { type: "measuring", samplesId, progress } \| { type: "ready", samplesId, loudness: { loudness, loudnessReason, loudnessRange, truePeak, samplePeak } } \| { type: "failed", samplesId, message }` | 音声のエディタ（M13 段 4）：今の rev の出力（量子化のあと）のラウドネス。出力の指紋（`samplesId`）ごとに覚える。短い音声はその場で計って `ready`、長い音声（出力か、全体を描くときに作るどれかのノードの値が 32 MiB を超える）は計りを予約して `measuring` を返し、裏の仕事（`edit_view { work: true }`）で計る（表示の `loudness` に `measuring { progress }` → `ready` が載る）。値の意味は `item_asset_get` の音声の事実と同じ。描いている途中の表示は止めない。`target`（M17 段 6。`output`（既定）・`input`・`audition`）で、元（全部のノードを外した計画の出力）と外して聞く音（試聴の計画の出力。外して聞いていなければ invalid）も計る（音量を合わせて聞く。表示の `inputLoudness`・`audition.loudness` に載る） |
| | `edit_formats(session)` → `{ formats: [{ format, ext, available, missingTool, lossless, loopPoints, markers, highBitDepth }], current, fallback }` | 音声・画像のエディタ（M13 段 4）：確定した頭の出力の形を、今のコーデックの組（保存のジョブ・`edit_save` の確かめと同じ組）で書けるか。形式の表のアイテムの種類の行すべて（書けない行も。選択肢はフロントの表が決める）。`missingTool` は書けない理由が道具のないこと（今は MP3 の `"ffmpeg"`）のときの道具の名前で、書き手はあるが出力の形（レート・チャンネル数など）が合わない・書けるときは null。`current` は今の出力の形式（「元と同じ」は元の形式）、`fallback` は今の出力の形式に書けないときの代わり（音声は Ogg Vorbis、それに書けない形なら WAV、画像は PNG。書ければ null）。`edit_save` が `FormatUnavailable` で断ったときに、形式を選ぶシートが読む。エディタを開いたとき・設定のシートを閉じたとき・手を含む確定の結果のあと（プレビューの途中は読まない。手を待たせない）にも読み、右パネルの出力の形式の行を今の出力の形に合わせて書けない形式を押せなくする（読めなければ今の行のまま。開いたときに読めなければ形式の表だけ。M13 段 7。docs/design.md §3.1） |
| | `edit_close(session)` | 閉じる（中止 → 保存に貸していた音声の入力を引き上げる → キャッシュを空に → 確保を落とす → 取り置きを 0。待っている下書きは置く）。今のセッションでなければ何もしない。ライブラリを閉じる・切り替える・終了でも同じことをする |
| | `edit_cancel_open(itemId)` | 開く途中のエディタを止める（F15・docs の検証の直し。利用者の決定）。セッションは `edit_open` が返るまで分からないので、アイテムで指す：そのアイテムを開いている途中（開き終える前）なら、`edit_close` と同じ道で閉じ、止められた `edit_open` は `Conflict`（kura-core の `Canceled`）で返る（作業用のファイルの書きかけ・取り置き・確保を残さない）。開き終えたエディタ・別のアイテム・ライブラリがないときは何もしない。フロントは「開いています…」の間に閉じると送り（ほかを開くときは次の `edit_open` が前を止めるので送らない）、止めた `edit_open` の `Conflict` は出さない。止めが間に合わず開き終えたら、届いたセッションを `edit_close` で閉じる。止めの応えが来る前に次の `edit_open` を送らない（遅れて届いた止めが、同じアイテムを開き直した新しい開く途中を止めないように） |
| | `edit_save(session, mode, format?)` → `{ job, status, doc, lengths, spaceReset }` | 保存のジョブを積む（`mode` は `overwrite`・`saveAs { title, stem }`・`revert { to }`。`format` は kura-engine の `FormatChoice` で、渡すと先に出力の形式を変える手を確定する）。保存の間も編集を続けられ、同じアイテムの保存が待っている間（DB の保存のジョブで見る）は次の保存を `Busy` で断る。版に戻す以外は、出力の形式をこの環境で書けなければ積まずに `FormatUnavailable`（今のコーデックの組で確かめる。`message` に代わりの形式。画像の保存も確かめる。M13 段 3）。終わったら `edit_view` で状態を取り直す（版に戻したら `needsReopen` が真になるので開き直す）。`lengths` は音声の上書き・版に戻すの前（アイテムの今）と後の長さ `{ before: { frames, rate }, after: { frames, rate } }`（画像・別名・文書を描けなければ null。フロントが「長さが変わりました」の比べに使う）。`spaceReset`（M24 段 4）は保存対象文書の親背骨空間写像連鎖が `SpaceMap::Reset` を含むか（`overwrite`・`revert` で評価、`saveAs` は偽。フロント `editorSave.ts` が同寸法のままのワープ・ゆがみ等でも素材設定確認トーストを出すために使う） |
| | `edit_export_psd(session, path)` → `{ path, sizeBytes, width, height, depth, layerCount }` | 開いている静止画エディタの現在の文書をレイヤー付き PSD v1（`psd-kura-enc/1`、8 ビット直接／16 ビット `Lr16`、調整レイヤーは承認案 E1 の適用後画素レイヤー焼き込み）としてライブラリ外（`.kuralib`・シンボリックリンク先も拒否）の `path` へ一時ファイル経由で原子的に書き出す（M22 段 4。docs/editing.md §22.5・ADR-264）。通常保存（`edit_save`／`CodecSet::encoders`）とは分離し、`EditSession` や版・下書きは変更しない（書き出し前に追い出し可能なプレビューキャッシュを一時解放して予算を返却し、終了後に戻す）。`layerCount` は PSD レイヤーレコード数（グループ開始／終了区切りを含む）。同時実行中なら `Busy`、中止時は一時ファイルを削除して `Conflict`（`Canceled`）を返す |
| | `edit_cancel_export_psd(session)` → bool | 実行中の `edit_export_psd` へ中止フラグを立てる（M22 段 4。該当セッションで書き出し中なら真、そうでなければ何もしないで偽を返す） |
| | `edit_versions(itemId)` → `EditVersionDto[]` | 版の一覧（版の順。`version`・`kind`（`original`・`edit`・`revert`）・`revertTo`・`ext`・`format`・大きさ・`fileState`・`createdAt`。まだ保存していなければ空） |
| | `edit_pending_saves()` → `EditPendingSaveDto[]` | 終わっていない保存のジョブ（古い順。`job`・`itemId`・`itemTitle`（行がなければ null）・`mode`（`overwrite`・`saveAs { title }`・`revert`）・`state`・`progress`・`message`）。`jobs_list` は入力を返さないので、アイテムと名前はここで読む。ライブラリを開いた・替えたとき、エディタを開いたとき、エディタが `SavePending` で断られたとき（前の保存のシートが読む）、保存が `Busy` で断られたときに読む（ADR-189） |
| | `edit_draft_discard(itemId)` → bool | 下書きを捨てる（あったら真。開いているエディタの待っている下書きも取り消す） |
| フォント（M25 段 4） | `fonts_list_system()` → `SystemFontDto[]` | `kura-mac` CoreText（`CTFontManagerCopyAvailableFontURLs`＋`CTFontManagerCreateFontDescriptorsFromURL`）で OS にインストールされたシステムフォントを決定的な順（`family`・`style`・`postscriptName`・`path`・`faceIndex`）で列挙し、`FontCodec`（`font-kura-dec/1`）による文字レイヤー対応可否（`supported`・`unsupportedReason`：WOFF2・`sbix`/`CBDT`/`EBDT` 等のビットマップ専用絵文字・`128 MiB` 超過・破損を理由付きで非対応判定）を添えて返す（非 macOS では空配列） |
| | `fonts_import_system(path)` → `ImportedFontDto` | 指定絶対パス（ライブラリ外・通常ファイル・`1..=128 MiB`・TTF/OTF/TTC/WOFF マジック）のフォント 1 ファイルだけを `staging/` へ APFS `reflink_or_copy`＋BLAKE3 算出後にコピー側を `FontCodec` 実復号検証し（TOCTOU・非フォント偽装・ビットマップ専用を拒否、元ファイル非接触）、`ingest_guard`＋`find_owner` 重複排除で同期取り込みして `{ itemId, hash, ext, alreadyExisted }` を返す（既存再利用またはゴミ箱復元・新規時はサムネイルジョブ投入） |
| | `fonts_list_library()` → `LibraryFontDto[]` | 開いているライブラリ内のゴミ箱外 `kind = 'font'` アイテム一覧と、`FontCodec` による文字レイヤー対応可否（`supported`・`unsupportedReason`・`faces`・`variable`・書体メタ情報）を返す |
| レシピ（M14 段 3） | `recipes_list()` → `RecipeSummaryDto[]` | レシピの一覧（並びの順。`id`・`name`・`description`・`kind`（`each`・`merge`）・`nodes`（操作の数）・`ops`（文書の順の操作 ID の並び。M19 段 7 の画像プリセット抽出・プレビュー用）・`bindings`（結び付けの数）・日時） |
| | `recipe_get(id)` → `RecipeDto` | 1 件（見本の値の文書 `graph`・結び付け・今の版でない操作の印 `notes`・当てられない理由 `problem`） |
| | `recipe_create(session, name, description, keep, withFormat, bindings)` → id | エディタの頭の文書からレシピを作る（`keep` のノードだけ。`withFormat` が偽なら出力は「元と同じ」。結び付けはエディタの文書のノードで指す。名前は前後の空白を除いて NFC、1〜256 バイト、重なってよい。ADR-192） |
| | `recipe_replace(id, session, keep, withFormat, bindings)` | 中身（文書・結び付け）をエディタの頭の文書から作り直して差し替える（ID・名前・説明・並びはそのまま。見本で編集の保存） |
| | `recipe_rename(id, name)` / `recipe_describe(id, description)` | 名前・説明を変える |
| | `recipes_reorder(ids)` | 並びを変える（`ids` の順。含まれないものは後ろに今の順で） |
| | `recipe_duplicate(id)` → id | 複製（「{名前} のコピー」を元のすぐ後ろに。文書の部品は共有する） |
| | `recipe_delete(id)` | すぐ消す（画面は確かめてから。動いている一括はジョブの入力の写しで続く。ADR-192 (3)） |
| | `recipe_export(id, path)` / `recipe_import(path)` → `{ id, notes }` | `.kurarecipe` を書き出す・読み込む（ダイアログで選んだ絶対パス。ライブラリの中は断る。読み込みは 4 MiB まで・`Engine::load_recipe` の確かめを通ったものだけ足し、旧版の操作の印を返す） |
| 一括加工（M14 段 5） | `batch_precheck(token, request)` → `BatchPrecheckDto` | 事前チェック（描かずに。docs/editing.md §14.2「事前チェック」）。`request` は `{ source: { type: "recipe", id } \| { type: "job", job }, items, mode: { type: "overwrite" } \| { type: "saveAs", name }, includeDrafts }`。結果は群にまとめて ID の列だけ：確かめた件数 `total` とライブラリにないアイテム `missing`・当てる見込み `apply`・飛ばす／失敗する見込み `skips`（状態・code・言葉ごと）・確かめきれなかった `unchecked`（当てる側に数える。Busy・NoLength）・出力の形式ごと `outputs`（代わりの形式か・例 3 件・大きさの変わる件数）・失うもの `losses`・編集済みに継ぎ足す `composed`・ディスクの目安 `disk`（`newBytes`・`replacedBytes`）・メモリの見積もりの最大と予算・結び付けで読む値の例 `bound`・旧版の印 `notes`。spawn_blocking で動かし、進みはイベント `batch://precheck`（`{ token, done, total }`。100ms ごとと最後。done は増える順）。同じ `token` が動いていれば `Busy` |
| | `batch_precheck_cancel(token)` | 事前チェックを止める（止めた `batch_precheck` は code `Conflict`。シートを閉じたとき。まだ始まっていなければ 64 件まで覚えておき、始まったらすぐ `Conflict`） |
| | `batch_start(request)` → job id | 一括のジョブを積む（`source` が `job` なら、その一括を積んだときのレシピの写しで当てる：結果のシートの［やり直す］）。レシピが読んだあとに変わったら `Conflict`、当てられないレシピ・N → 1・元に戻した一括の写し・対象がない・別名の名前の型が空なら `Invalid`、写しの文書が片付けられていれば `NotFound` |
| | `batch_result(job)` → `BatchResultDto` | 結果のシート：向き（上書き・別名・元に戻す・N → 1）・レシピの名前・状態・件数・状態と理由ごとの群（ID の列）・別名・N → 1 で作ったアイテム `created`・この一括を戻した一括 `undoneBy`・元に戻せる件数 `undoAvailable`・ジョブの警告 `warnings` |
| | `batch_rows(job, rowState, code, offset, limit)` → `BatchRowDto[]` | 1 件ずつの行（行の順。状態・理由で絞る。limit は 1〜1,000。見えている分だけ取る） |
| | `batch_undo(job)` → job id | 一括の［元に戻す…］を積む（docs/editing.md §14.2「元に戻す」）。元の一括か、同じ一括を戻す一括が終わっていなければ `Busy`、戻す一括を戻す・戻すものがなければ `Invalid` |
| | `merge_precheck(token, request)` → `BatchPrecheckDto` | N → 1（スプライトシート。M14 段 6）の事前チェック。`request` は `{ items（並べる順）, name（`{名前}` は最初のアイテムの表示名。既定「{名前} のシート」）, sheet: { columns?, gapX, gapY, fill?, anchor（9 点。既定 center） } }`。元ごとの飛ばす理由と、シートの見込み `sheet`（大きさ・フレームの数・1 行の数・セル・上限か）・メモリ・ディスク。進み・中止は `batch_precheck` と同じ |
| | `merge_start(request)` → job id | N → 1 の一括を積む（作ったアイテムは結果の `created`、警告は `warnings`。［元に戻す…］は `batch_undo`）。名前が空・どれもライブラリにない・シートの引数が範囲の外（間隔 0〜4,096・1 行の数 1〜4,096）なら `Invalid`。待っている間も、並べる元は開ける・保存できる |
| ライセンスとクレジット（M15 段 1） | `licenses_list()` → `LicenseDto[]` | ライセンスの一覧（並びの順。既定の 13 行が先。`builtin`（既定の行の鍵。null は利用者の行）・`name`・`spdx`・`url`・`attribution`（`required`・`optional`・`none`）・`commercial`・`modify`（`yes`・`no`・`unknown`）・`shareAlike`・`note`・`items`（付けた件数）・日時）。docs/data-model.md §4「ライセンスとクレジット（M15）」 |
| | `license_create(input)` → id / `license_update(id, input)` | 利用者のライセンスを足す（並びの最後）・変える。名前は大文字小文字を問わず一意（`Conflict`）。既定の行は変えられない（`Invalid`） |
| | `license_delete(id)` → 未設定に戻した件数 | 利用者のライセンスを消す（既定の行は `Invalid`）。使っていたアイテムは未設定に戻る（画面は `items` の件数で確かめてから。ADR-202 の段 1 の決定 4） |
| | `item_credit_get(item)` → `ItemCreditDto` | 1 件のクレジット（`licenseId`・`author`・`work`（作品・素材集）・`url`（出典。null なら取り込み元の URL）・`credit`（表記の文）。付けていなければ全部 null） |
| | `item_credits_summary(itemIds, unitIds)` → `CreditSummaryDto` | 複数選択の集計（ユニットはメンバー全員。項目ごとに `{ mixed, value }`） |
| | `item_credits_set(itemIds, unitIds, patch)` → `{ items, changed }` | まとめて付ける（ユニットはメンバー全員。省いた項目はアイテムごとのまま、文の空文字は消す、`license` は `{ type: "set", id }`・`{ type: "unset" }`。中身が同じものは書かない） |
| | `credits_collect(items)` → `CreditsDto` | 使ったアイテムのクレジットを、来歴の元（別名・N → 1）をたどって集める（同じ表記の行は 1 つ。`lines`（ライセンスの並び → 鍵の順。`items`・`used`）・`licenses`・`unset`（未設定）・`lost`（元が消えた）） |
| | `credits_render(scope, options)` → `{ text, lines, omittedOptional, omittedNone, warnings }` | クレジットの一覧を作る（M15 段 4。見本・クリップボードへのコピー）。`scope` は `{ type: "project", id }`（今使っている素材）か `{ type: "items", itemIds, unitIds }`。`options` は `{ lang（ja・en）, format（markdown・text）, includeOptional, includeNone, listItems }`（画面の既定は日本語・Markdown・任意は載せる・不要は載せない・素材の名前は添えない）。ライセンスごとの見出しと表記の行、要確認の節（未設定・元が消えた・記入が足りない）。docs/data-model.md §4「ライセンスとクレジット（M15）」 |
| | `item_credit_preview(item, lang)` → `{ lines, unset, unsetSources, lost }` | 1 件のアイテムの表記の見本（来歴の元をたどる。テキストの行（同じ文は 1 つ）と、自身が未設定か・来歴の元のうち未設定の数・消えた元の数。インスペクタ。M15 段 6） |
| | `credits_save(path, scope, options)` → 同じ | 一覧を作って `path`（保存のダイアログで選んだ絶対パス）に書く（同じフォルダの一時ファイルから名前を替えて置き換える。ライブラリの中は `Invalid`） |
| プロジェクト（M15 段 2） | `projects_list()` → `ProjectDto[]` | 登録したプロジェクト（並びの順。`name`・`root`（正規化した絶対パス）・`engine`（`godot`・`unity`・`folder`）・`missing`（最後の照らしでフォルダがなかった。記録は残る）・`scannedAt`・`files`（照らしたファイル）・`items`（使っているアイテム）・日時）。docs/data-model.md §4「プロジェクトと使った記録（M15）」 |
| | `project_add(path, name?)` → `ProjectDto` | フォルダを登録して照らし直しを積む（エンジンは中身で見分ける。`name` が null ならフォルダの名前）。ない・フォルダでない・ライブラリの中か外側は `NotFound`・`Invalid`、ほかのプロジェクトと同じ・中・外側は `Conflict` |
| | `project_rename(id, name)` / `project_relocate(id, path)` → `ProjectDto` / `project_remove(id)` | 名前を変える・場所を選び直す（使った記録は残し、照らし直しを積む）・登録を外す（使った記録も消える。フォルダには触れない） |
| | `projects_scan()` → job id \| null | 登録したプロジェクト全部の照らし直しを積む（`kind = 'project'`。待っているものがあれば null） |
| | `project_items(id)` → id[] / `item_projects(item)` → `ItemProjectDto[]` | プロジェクトで使っているアイテム（ID の順。クレジットの一覧の対象）・アイテムを使っているプロジェクト（`projectId`・`name`・`missing`・一致したファイルの `paths`） |
| 編集 | `items_update(ids, patch)` | タイトル（1 件のときだけ）・評価・メモ（全件に同じ値）。メモの空文字は消す |
| | `entries_update(itemIds, unitIds, { rating?, note?, addTags?, removeTags? })` → `{ itemIds, members }` | 選択（アイテムとユニット）に評価・メモ・タグをまとめて付け外しする。ユニットはユニット自体とメンバー全員に（docs/playlists.md §2.1）。1 つのトランザクション。返すのは変えたアイテム（重複なし）と、そのうちメンバーの数。タグの名前は「名前」か「名前空間:名前」（全角の「：」も可、NFC）で、なければ作り、別名なら正式タグに置き換える |
| | `items_trash(ids)` / `items_restore(ids)` → 件数 / `trash_empty()` → `{ items, bytes, failed }` | ゴミ箱。空にするときは台帳の門（`Library::ingest_exclusive`。取り込みとはライブラリの 1 つの鍵で直列にする）を持って、(1) 消すアイテム（ゴミ箱の部分索引）と消しうる中身（アイテムの今・版が持つファイル・版の入力が使うアンカーのファイル）を `'delete'` で予告してコミット → (2) 行を消し、どの表からも参照されなくなった台帳の行を解放し（`ledger::release`）、編集したアイテムの版・アンカー・文書の部品も片付けてコミット（猶予中のファイル・元・アンカーも照合せずに消す。M12 の決定 6）→ (3) 解放した中身の実ファイルと派生のファイル（サムネイル・ジャケット・プロキシ・波形の段・アニメの帯。`Layout::derived_paths`）を消す → (4) 予告を行の ID で消す。途中で落ちても開くときの予告の照合（`ledger::settle_pending`）が片付ける（ADR-170 (6)、docs/data-model.md §4「保存と版（M12）」の「ゴミ箱を空にする処理」）。`failed` は消せなかったファイルの数 |
| タグ | `tags_suggest(prefix, limit)` → `{ tag, count, alias }[]` | 前方一致 → 部分一致、使われている数の多い順。「名前空間:名前」なら名前空間で絞る。別名でも一致する |
| | `tag_detail(id)` / `tag_update(id, patch)` / `tag_merge(from, into)` / `tag_delete(id)` | 名前空間・名前・色・別名・親タグ（`aliases`・`parents` は置き換え、循環は不可）。統合すると `from` の名前は別名として残る |
| フォルダ | `folders_tree(withCounts?)` | すべてのフォルダ（木はフロントで組む）。件数は子孫フォルダの分を含み、同じアイテムは 1 回（ADR-40）。参照する folder ユニットの ID も返す |
| | `folder_create(parentId, name)` / `folder_update(id, { name?, color? })` / `folder_move(id, parentId, beforeId)` / `folder_delete(id)` | 同じ親の下で名前は重複不可（`Conflict`）、「/」は不可。自分の中へは移せない。削除は中のフォルダごと（アイテムは残る。参照がなくなった folder ユニットも消す） |
| | `items_set_folders(itemIds, add, remove)` | フォルダへの所属の付け外し |
| ユニット | `unit_detail(id)` / `units_list(filter, kind?, limit)` | インスペクタ用の詳細、選ぶための一覧（更新の新しい順） |
| | `unit_create_set(name, itemIds)` / `unit_create_folder(name, folders)` | set は渡した順＝manual、表紙は先頭。folder は名前順 |
| | `unit_update(id, patch)` | 名前・表紙・並び順・逆順・ユニット内シャッフル・画像の表示時間（0 で既定）。folder は manual にできない。評価・メモ・タグは `entries_update` で（メンバーにも付ける） |
| | `unit_add_items(id, itemIds)` / `unit_remove_items(id, itemIds)` / `unit_reorder(id, itemIds)` / `unit_set_folders(id, folders)` / `unit_delete(id)` | set のメンバーの追加・削除・並べ替え（並べ替えると manual になる）、folder の参照フォルダの置き換え、解除（アイテムは残る）。`docs/playlists.md` §2 |
| スマートフォルダ | `smart_folders_list(withCounts?, utcOffsetMinutes)` / `smart_folder_save(name, query)` / `smart_folder_update(id, name?, query?)` / `smart_folder_delete(id)` | 条件は検索の文字列のまま保存（解析できない条件は保存しない）。件数は一致するアイテムの数 |
| 検索 | `query_parse(text, view?, utcOffsetMinutes)` → `{ error?, clauses, counts? }` | ⌘K のチップ・件数・エラー表示用。`error` は位置（UTF-16）と理由、`clauses` はいちばん外側の AND の条件、`counts` は開いている一覧の中で一致する種類ごとの件数 |
| | `query_suggest(word, limit)` → `Suggestion[]` | 入力中の語の候補：タグ → フィールド名・値 → 保存済みの検索（`kind` / `insert` / `prefix` / `label` / `count` / `id`） |
| プレイリスト | `playlists_list()` → `PlaylistSummary[]` / `playlist_get(id)` → `Playlist` | サイドバーの一覧（並び順・件数）と、画面用の設定一式（保存した再開の位置 `resume` を含む） |
| | `playlists_reorder(ids)` | サイドバーの並びを変える（`ids` の順。含まれないものは後ろに今の順で。M9） |
| | `playlist_create(name, kind, granularity)` / `playlist_update(id, patch)` / `playlist_delete(id)` | smart は作るとき シャッフル・条件なし（すべて）・上限 50 件で始める。`patch` は名前・設定・条件（`rule`：`{ match, clauses }`、解析できなければ `InvalidQuery`）・上限・並び順。画像の表示時間は 1〜60 秒 |
| | `playlist_set_granularity(id, granularity)` | 非破壊（§3.4）。値を変えるだけ |
| | `playlist_contents(id)` → `{ rows, flatEntryIds, flatItemIds, itemCount, images, audios, videos, fonts, models, totalMs }` | 画面の一覧：エントリごとの行（名前・表紙・件数・長さ・種類、unit / folder は中身のアイテム）と、展開後のアイテムとそのエントリ（ファイル単位の一覧。並び順）・件数・合計。種類ごとの件数のうちフォント・3D（`fonts`・`models`。M11）は、一覧には出すがキューには入らないもの |
| | `playlist_add(id, sources, invert, groupName?, before?)` → `{ entryIds, unitId? }` | §3.5 の表どおりに追加する（`invert` は ⌥、`groupName` は「1 つのユニットにまとめて追加」で set ユニットを作る）。`before` のエントリの前に、なければ末尾に |
| | `playlist_move(id, entryIds, before?)` / `playlist_remove(id, entryIds)` | 並べ替え（pos の中間値、差が 1e-9 未満なら振り直す）・削除 |
| | `playlist_snapshot_to_files(id, entryIds?)` → 元のエントリ / `playlist_restore_entries(id, entries)` | 「ファイルに固定」（省けば全体）と、その取り消し（ADR-82） |
| | `playlist_regenerate(id, utcOffsetMinutes)` | smart の並びを新しいシードで作り直す（「作り直す」。ADR-79） |
| | `playlist_save_state(id, state?)` | 再開の位置（シード・スロット番号・アイテム・再生位置）を保存する。null で消す（§6.5、ADR-86） |
| 再生 | `playback_support_set(entries)` | 起動時にフロントが `canPlayType` で作った「入れ物 × コーデック」の表（§8）。表が前回と変わっていれば、作り済み以外のプロキシの判定をやり直す |
| | `play_queue(source, request, utcOffsetMinutes)` → `Queue` | 再生するキューを作る（M6 で `player_queue` を置き換え）。`source` は `playlist { id }`（その設定どおり。シード・smart の並びを保存する）、`selection { entries }`（アイテムと `0x8000_0000 \| unit_id` を並び順のまま。ユニットを含めばユニット単位）、`view { view, query, collapseUnits }`（⌘K の ⇧↵：開いている一覧の中で条件に合うもの）。`request` は `resume`・`shuffle`（S で切り替え）・`reseed`（並べ直す）・`startItem`（そのアイテムのユニットを先頭に）・`fromItem`（並びはそのままでそこから。キューにない種類（フォント・3D）なら、一覧でその行より後ろの最初に再生できるものから。ユニット単位のエントリの行と開いた中身の先頭のメンバーの行は、そのエントリの最初のスロットから。docs/playlists.md §1.1）・`fromEntry`（`fromItem` を押した一覧の行のエントリ。同じアイテムが複数のエントリにあっても、その行のエントリで探す。M11）・`seed`。`Queue` は Slot 列を列ごとの配列で持つ：`itemIds` / `unitIds` / `indexInUnit` / `unitLen` / `imageDurationMs`（音楽・動画は null）と、ユニット単位のときのまとまり `groups`・`groupIndex`、`seed`（16 進）・`startIndex`・`startPositionMs`・`totalMs`、プレイリストならその設定 `playlist`（ADR-84） |
| | `playback_report({ itemId, unitId, unitStart, playlistId, playedMs, completed, durationMs })` → 記録したか | スロットを離れたときに送る。再生済みの判定（playlists.md §6.4）は Rust がし、再生済みなら `play_events` と回数・日時を更新する |
| | `proxy_request(ids, force)` | 再生キューの今と次のプロキシを先に作ってもらう。`force` は元のまま再生できなかったものを作成待ちに戻す（§8） |
| | `open_external(hash)` → `mpv` \| `quickTime` | 元のファイルを外部プレイヤーで開く（mpv があれば mpv） |
| | `player_prefs_get()` / `player_prefs_set(prefs)` | 再生の設定（音量・画像の間も直前の音楽を流す・BGM をループ・画像の表示時間の既定値・選んだ短い音声をすぐ鳴らす `sfxAudition`（M11。既定でオン。前の app.json にない場合もオン））。app.json に保存 |
| ジョブ | `jobs_list(filter)` / `job_cancel(id)` / `job_pause(id)` / `job_resume(id)` / `job_retry(id)` / `job_log(id)` | 進捗はイベント `job://progress` |
| 解析 | `request_analysis(ids)` → 待っているか | インスペクタで選んだものを先に解析する（まだなら解析のジョブを積む。取り込み・サムネイルが動いている間はそれを待つ。§5） |
| | `retry_analysis(ids)` → 戻した数 | 解析できなかったもの（failed）を解析待ちに戻し、先に解く |
| 書き出し | `export_start(dest, entries, options?)` → JobId | 選んだもの（一覧の ID。ユニットは印付き）を書き出すジョブを積む。書き出し先はあるフォルダで、ライブラリの中は受け付けない（§14）。`options`（M15 段 3）は `{ name: { template, style（keep・snake・kebab・pascal・camel）, ascii }, image, audio（`{ type: "original" }`・`{ type: "playable" }`・`{ type: "to", format }`）, manifest, project }`。null なら M9 と同じ（元の名前・形式はそのまま・JSON を添える）。`project` があれば、書き出し先がそのプロジェクトのフォルダの中であることを確かめる（`Invalid`）。知らない語のテンプレート・種類の違う形式は `Invalid` |
| | `export_formats(entries?)` → `{ image, audio }` | 書き出しで選べる形式（形式の表の順。今の環境で書けるもの。M15 段 3）。省略可能な `entries`（一覧の ID・ユニットは印付き）を渡した場合、対象に現行版がレイヤー文書を持つ画像アイテム（または未編集のレイヤー付き PSD／1 コマ多層 Aseprite）が 1 件以上含まれるときのみ `image` 末尾に `"psd"`（レイヤー付き PSD 書き出し `psd-kura-enc/1`）を追加する（M22 段 4） |
| | `export_preview(entries, options)` → `{ names: PreviewNameDto[], total }` | 書き出す名前と形式の見本（一覧の ID。ユニットは印付き）。書き出しのジョブと同じ並び（ばらのアイテムが先、続いてユニット）・番号（ゴミ箱の中・見つからないものも数える）・ユニットのフォルダ（`name` は `フォルダ/名前`）で、先頭の 50 件（`itemId`・`name`・`convert`（形式を変えるならその形式））と、書き出す件数 `total`（ゴミ箱の中・見つからないものを除く）。同じ名前の番号は見ない（M15 段 6 の検証の直し） |
| | `project_settings(id)` → `ExportPresetDto` / `project_settings_set(id, preset)` | プロジェクトの持ち出しの既定（`{ name, image, audio, manifest }`。まだ決めていなければエンジンごとの既定：godot は snake_case、unity は PascalCase、ほかはそのまま。形式は「変えない（書けない形式は変える）」、JSON は添えない） |
| | `dragout_start(entries)` → `{ started, dir, skipped }` | ドラッグアウト（M15 段 5。§14）：アプリの中のドラッグが窓の外へ出たら呼ぶ。選んだもの（一覧の ID。ユニットは印付き）の名前と形式を持ち出し先のプロジェクトの既定で決め、一時置き場 `dir`（`staging/dragout/<回>`）に作り始めて OS のドラッグに切り替える。マウスのボタンが離れていれば始めない（`started` が false）。飛ばしたもの（ゴミ箱の中・見つからない）は `skipped`。作るものがない・選んだもの（ユニットのメンバーを含む）が 1,000 件を超えるときは `Invalid`。終わるとイベント `dragout://ended`（`{ dir, delivered, missed, incomplete }`。`missed` は落とす先が求めたのに渡せなかった項目、`incomplete` は渡したフォルダの中で作れなかったファイル） |
| | `project_for_dest(path)` → `ProjectDto \| null` | `path`（書き出し先などのフォルダ）を中に含む登録したプロジェクト（正規化して、ボリューム・inode も見る。書き出しのシートが持ち出しの既定を入れる。M15 段 6） |
| | `dragout_target()` → `{ chosen, effective }` / `dragout_target_set(project)` | 持ち出し先のプロジェクト（ドラッグアウトの名前と形式に使う。設定 `project.dragout`。選んでいなければ、登録が 1 つならそれ。`effective` が null なら名前も形式もそのまま）。ないプロジェクトは `NotFound` |
| バックアップ | `backups_list()` → `Backup[]` / `backup_now()` → `Backup` | DB のバックアップの一覧（新しい順）と、今すぐ作る（§14） |
| | `reveal_path(path)` | Finder で見せる（書き出したもの・バックアップ・ライブラリ） |
| タグ | `tags_list()` → `TagListEntry[]` | すべてのタグと、付いているアイテムの数（ゴミ箱を除く）・そのうち自動で付いた数（`item_tags.source` が download / capture）・ユニットの数・絞り込みの条件。名前空間なしを後ろに、名前空間ごとに付いている数の多い順（ADR-126） |
| 設定 | `library_usage()` → `{ libraryBytes, volumeTotalBytes?, volumeAvailableBytes? }` / `library_check()` → `Integrity` | ライブラリのファイルの合計（ゴミ箱を含む）とボリュームの容量・空き、整合性チェックをいま行う（M9） |
| | `library_cache_usage()` → `{ thumbsBytes, thumbsFiles, peaksBytes, peaksFiles, animBytes, animFiles }` | 中身から作ったキャッシュの大きさ：サムネイル（`thumbs/` と `art/`）・波形（`peaks/`）・アニメの帯（`anim/`）。ファイルを数えるので設定の画面を開いたときだけ呼ぶ（ゴミ箱の分を含む。M11 の決定 4。§7） |
| | `download_archives()` → `ArchiveStatus[]` / `download_archive_clear(tool)` | 取得済みの記録の件数と、消す（`archives/` のツールごとの 1 ファイル。M9） |
| ダウンロード | `download_detect(url)` → `{ url, site, siteLabel, tool, rule?, playlist, toolFound, capture?, previous? }` | URL の取得方法（規則 → サイトの表 → yt-dlp の汎用）。`previous` は前に同じものをダウンロードしたとき（ジョブ・題名・日時・入れた数・今ライブラリにある数。ADR-132）。§9 |
| | `download_defaults()` / `download_enqueue(url, options, redownload)` → JobId | 前回の選択（ライブラリの settings）と、取得を積む（選んだ内容を次回の既定にする）。`options` は画質（best / 1080 / 720 / 480）・音声のみ・保存先のフォルダ・自動タグ（投稿者・サイトのタグ）・再生リストをユニットに。`redownload` は取得済みの記録にあるものも取り直す（ADR-132） |
| | `downloads_list(limit?)` → `DownloadJob[]` | ダウンロードのジョブを新しい順に（URL・サイト・ツール・題名・件数・入れたアイテムとユニット） |
| | `download_prefs_get()` / `download_prefs_set(prefs)` | Cookie の読み込み元と規則（app.json。規則の正規表現と引数を確かめる。ADR-99） |
| ジョブ | `job_retry(id)` / `job_prioritize(id)` / `job_log(id)` → 文字 | 再試行・先に取得・ログの末尾 256KB（ADR-103） |
| キャプチャ | `capture_rules_list()` / `capture_rule_save(id?, rule)` / `capture_rule_delete(id)` / `capture_rules_reorder(ids)` | ルール（名前・URL パターン・撮り方・対象・非表示・幅・スクロール・待ち・保存先・有効）。保存のときに確かめる（http(s) のパターン、要素のみなら対象が要る、幅 320〜3840） |
| | `capture_run(url, ruleId)` → JobId | 撮影のジョブを積む（`download_detect` の `capture` に一致したルールが入る） |
| | `capture_login(url?)` / `capture_login_status()` → bool / `capture_login_snapshot(fullPage)` → `{ title, url, itemIds, added, ruleName?, truncated }` / `capture_login_close()` | ログイン用の Chrome を開く（開いていれば新しいタブで URL）、開いているか、前面のタブを撮る、閉じる（ADR-111）。開いているあいだは ⌃⌥⌘C でも撮れ、結果はイベント `capture://login-shot`（`{ ok, message, result? }`。ADR-112） |
| | `browser_open(url)` / `browser_status()` → URL? / `browser_close()` / `browser_snapshot()` → 同上 | 見たままキャプチャ（アプリ内ブラウザ。ADR-109） |
| ツール | `tools_status()` → `ToolInfo[]` / `tools_set_path(tool, path?)` / `tools_update()` → `{ brewCommand?, outputs }` | 版・場所・Homebrew 版か。場所の指定（app.json）。「更新を確認」（ADR-100） |
| 設定 | `settings_get(keys)` / `settings_set(map)` | |
| 外観 | `appearance_get()` → `Appearance` | OS の表示設定（「透明度を下げる」）。起動時に `<html data-reduce-transparency>` へ反映する（§11） |
| 開発 | `bench_report(name, result)` | `VITE_KURA_BENCH=1` で起動したときのスクロール計測と、`VITE_KURA_SELFTEST=1` の自己点検（§4.2）・`VITE_KURA_CHECK=1` の試聴の継ぎ目の自己点検（`audition-seam`）・エディタのタイルの形式の自己点検（`edit-tiles`。M12）・音声エディタの自己点検（`edit-seam`・`edit-crossfade`・`edit-wave`・`edit-roundtrip`・`edit-fetch`・`edit-context`。M13）の結果をログに書く（§13） |

変更（patch）の型は、省いた項目を変えない。色・メモの空文字は「消す」の意味（`Option<Option<T>>` を JSON で表しにくいため）。

bindings.ts には、コマンドとイベントのほかに Rust の表を定数で出す（`Builder::constant`。M11）：`ITEM_KINDS`（種類の順・キューに入るか・プロキシ・長さ。フロントは `src/ipc/kinds.ts` だけが読む）、`QUERY_FIELD_NAMES`（検索のフィールドの名前）・`QUERY_KIND_WORDS`（種類の語）・`QUERY_SYMBOLS`（半角と同じに扱う記号）（docs/search-query.md §3）、`ANALYSIS_ERROR_CODES`（解析の失敗の理由。`AssetFactsDto.errorCode` の値で、フロントは `src/ipc/asset.ts` から読み、理由ごとの文言と照らす）、`EDIT_OPS`（M12。編集の操作のカタログ：今の版の操作の ID・版・入力（`signature`）・引数の記述（`schema`：種類・範囲・単位・既定値・表示の条件 `visible`）・今の版へ値を変えずに移せる古い版（`migrated`。M18 段 4。エディタの欄とレシピの行の要約は、この版のノードを今の版の記述で読む）。エディタの「操作を追加」と汎用の引数パネルはこれを読む。docs/editing.md §7.2）。エディタとの境界の型（手 `Edit`・`CommitMode`・文書 `Graph`・`OutputSpec`・`FormatChoice`・指摘 `Issue`・カタログ `OpDescriptor`）は、kura-engine の feature `specta` で出す（引数の JSON は `JsonValue`）。

コマンドの追加は `.claude/skills/add-command` の手順で行い、この表に追記します。

## 4. kura:// プロトコル

`tauri::Builder::register_asynchronous_uri_scheme_protocol("kura", …)` で登録します。macOS では `kura://localhost/<path>` の形で参照します。

| パス | 返すもの | ヘッダ |
|---|---|---|
| `/thumb/{hash}/s` | 長辺 512px サムネイル（`png`、`jpg` の順に探す。M11） | `Cache-Control: public, max-age=31536000, immutable` |
| `/thumb/{hash}/l` | 長辺 1600px サムネイル | 同上 |
| `/art/{hash}` | 音楽のジャケット | 同上 |
| `/file/{hash}` | 元ファイル | `Accept-Ranges: bytes`、Range があれば 206 と `Content-Range` |
| `/play/{hash}` | 再生用：プロキシがあればプロキシ、なければ元ファイル | 同上 |
| `/peaks/{hash}` | 波形の段（`kura-peaks` 版 1。`peaks/ab/<hash>.peaks`。解析のジョブが書く。M11） | `immutable`。解析していなければ 404 |
| `/pcm/{hash}/{start}-{end}` | 試聴用の PCM（WAV。フレーム `[start, end)`。その場で作る。M11） | キャッシュしない（`no-store`）。Range は見ない |
| `/anim/{hash}/{版}` | アニメの帯の PNG（`anim/ab/<hash>-<版>.png`。`item_anim_get` が書く。今の版は 1。M11） | `immutable`（格子の帯は `?r={rev}` で区別する） |
| `/wave/{hash}/{版}` | グリッドの実波形（48 本の棒のアルファの PNG、576 × 132。波形の段のファイルからその場で作る。今の形の版は 1。M13） | `immutable`。段のファイルがなければ 404 |
| `/edit/{session}/{rev}/{段}/{frame}/{tx}/{ty}` | エディタの表示のタイル（1 辺 256・フレームの画像の座標の RGBA8。`{ty}` か `{ty}.rgba` は行を詰めた非圧縮、`{ty}.png` は PNG［表示色空間が Display P3 のとき元 ICC を `iCCP` 埋め込み］。その場で表示の値から作る。M12・M19 段 6） | `immutable`。Range は見ない |
| `/edit/{session}/compare/{key}/{段}/{frame}/{tx}/{ty}` | 画像エディタの比較表示タイル（`edit_compare_view` で用意した元画像／ノード入力の 1 辺 256 RGBA8。`{ty}`・`{ty}.rgba`・`{ty}.png` 対応、Display P3 時は元 ICC 埋め込み。`{key}` は 16 桁小文字 16 進。通常表示の `published` とは独立した比較キャッシュから返す。M19 段 7） | `immutable`。Range は見ない |
| `/edit/{session}/selection/{gen}/{段}/{tx}/{ty}` | 画像エディタの画面状態選択範囲マスクタイル（`edit_selection_op` で用意した 1 辺 256 の生 `Gray8` バイト列、`application/octet-stream`、最大 64 KiB。`Tile::Zero` の空タイルや古い世代は 404。M21 段 4） | `immutable`。Range は見ない |
| `/edit/{session}/mask/{key}/{段}/{tx}/{ty}` | 確定済みマスク付き操作のマスク枝プレビュータイル（`edit_mask_view` で用意した 1 辺 256 の生 `Gray8` バイト列［`Gray16` は `down16`］、`application/octet-stream`、最大 64 KiB。`{key}` は 16 桁小文字 16 進。最大 16 件の独立 LRU から返し、`Tile::Zero`・追い出し済みは 404。M21 段 4・段 6） | `immutable`。Range は見ない |
| `/edit/{session}/layer/{key}/{段}/{tx}/{ty}` | レイヤーサムネイルタイル（`edit_layer_thumb` で用意した長辺 96 px 目標最粗段の 1 辺 256 生 RGBA8 バイト列、`application/octet-stream`。`{key}` は 16 桁小文字 16 進。最大 64 件・32 MiB 独立 LRU から lock-free で返し、透明 `Tile::Zero`・追い出し済みは 404、不透明形式 `Rgb*`/`Gray*` の `Tile::Zero` は不透明黒 `[0, 0, 0, 255]` で 200 を返す。M22 段 2） | `immutable`。Range は見ない |
| `/edit/{session}/{rev}/pcm/{start}-{end}` | 音声のエディタの出力の PCM（WAV。フレーム `[start, end)`。公開した今か直前の表示の値から、その場で作る。M13） | キャッシュしない（`no-store`）。Range は見ない |
| `/edit/{session}/input/pcm/{start}-{end}` | 音声のエディタの元（文書の入力）の PCM（WAV。聞き比べの「元」。M13） | 同上 |
| `/edit/{session}/audition/{auditionId}/pcm/{start}-{end}` | 音声のエディタの試聴の PCM（WAV。一時的に外して聞く音。公開した今か直前の試聴の値から、その場で作る。M17 段 6） | 同上 |
| `/edit/{session}/{世代}/peaks/{bin}/{tile}` | 音声のエディタの波形の段のタイル（`kpt1` の並び。1,024 ビンずつ。公開した段から作る。M13） | `immutable`。Range は見ない |
| `/edit/{session}/dyn/{key}/{bin}/{tile}` | 音声のエディタの圧縮量の段のタイル（`kdy1` の並び。ビン `{bin}`（256〜65,536）の 1,024 列ずつ。1 列は系列ごとの［最も低い値, 最も高い値］と入力・出力の dBFS（0.01 dB の i16）。表示の頼みの `dynamics` で作って置き場に置いたもの。M18 段 5） | `immutable`。Range は見ない。置き場になければ 404 |
| `/edit/{session}/spec/{key}/{channel}/{level}/{tile}` | 音声のエディタのスペクトルのタイル（`kst1` の並び。式 `kura-spec/1`。時間の縮小の段 `level` のタイル `tile` は、ポートのチャンク（65,536 フレーム）f_l 個の列を束ねたもの。表示の頼みの `spec`（アナライザ。段 0）・`spectro`（スペクトログラム）で作って置き場に置いたもの。M17 段 4・8） | `immutable`。Range は見ない。置き場になければ 404 |

- Range は 1 区間だけ対応（`bytes=start-end` / `bytes=start-` / `bytes=-末尾の長さ`）。範囲外・不正な Range は 416。応答本体は最大 4MB ずつ返す（`bytes=start-` には先頭から 4MB だけ）。
- `{hash}` は 64 桁の小文字 16 進だけを受け付ける。それ以外とファイルがないものは 404、ライブラリが開かれていなければ 503。`/pcm` の `{start}-{end}` は `start < end` の 10 進（u64 にあふれるもの・逆の範囲・片側だけは 404）。
- 実際の置き場所：`thumbs/ab/<hash>_s.{png,jpg}`・`_l.{png,jpg}`（透明のあるものは PNG。両方あれば PNG を返す）、`art/ab/<hash>.jpg`、`proxies/ab/<hash>.mp4`、`peaks/ab/<hash>.peaks`、`anim/ab/<hash>-1.png`、`files/ab/cd/<hash>.<ext>`（`/file`・`/play` は拡張子が分からないので `files/ab/cd/` の中を探す）。帯の版が今のもの（1）でなければ 404。
- **`/pcm`（試聴の PCM。kura-core の `asset::pcm`）**：files/ の音声のファイルを、ライブラリのエンジンのコーデックの組（解析と同じ）で読み、区間を WAV にする。並びは `RIFF`・`fmt `（16 バイト。形式 1 = 16 ビット整数か 3 = 32 ビット浮動小数）・`kura`・`data` の順で、`kura` チャンク（版 1）に開始フレーム・元のフレーム数・ループ点・デコーダの識別子を入れる（同じ読み取りの値。試聴は DB ではなくこれを使う。正は `crates/kura-core/tests/vectors/pcm/wav.json`、TS は `src/lib/asset/wav.ts`）。元が 16 ビット以下の整数で、区間の標本がすべて 16 ビットの格子の上にあれば 16 ビット、ほかは浮動小数（非可逆の形式は浮動小数）。ループ点は「始まり < 終わり ≤ 長さ」のものだけ。
  - 読んだ結果は (ライブラリ, ハッシュ, デコーダの識別子) で直近の 1 件だけ覚える（前奏と本体・継ぎ目の前後を続けて取るので、2 回目からは読まない。読むのは 1 つずつ）。覚えている間はそのライブラリの予算（対話）を持つ。置き場はライブラリごと（`EngineServices::pcm_cache`）で、ライブラリを閉じる・切り替えるとすぐ手放す（予算を 2 つにしない。M11 の検証 E2）。音声のエディタを開くときにも空にする（エディタと元を 2 回持たない。docs/editing.md §9.11）。
  - 元の読み方（M13 段 4）：WAV・AIFF（`CodecSet::open_audio_source` が開けるもの）は全体を読まずに源（チャンクを読むときにファイルから読む遅延の値）として覚え、予算は源の LRU の上限（エディタと同じ `lru_bytes`。音声の全体の値で頭打ち）だけを持つ。ほかの形式は、段ごとにその段で形を読む分を対話の枠で確保してから形を読み（形を読むのにファイル全体・埋め込みの画像を読む段があるので、予算の外で読まない）、値が min(64 MiB, 丸ごと読む上限 min(取り置き/2, 512 MiB)) 以下なら丸ごと読み、超えればエディタと同じ鍵の作業用の f32 WAV（`staging/pcm`。エディタが開いていれば同じファイルを使い回す。作る間の予算は段ごとの見積もりで、対話の枠で待たずに確保する）を遅延の源で開いて覚える（覚えている間は作業用のファイルの参照を持つ）。どの道でも値・kura チャンクは丸ごと読んだものとバイト列まで同じ。`decodes()` は「開いた数」。
  - フロント（`src/lib/assetAudio.ts` の `Audition.startProbed`）は、まず `[0, 1)` を取って `kura` チャンクの長さ・ループ点を知り、それで計画した区間（本体・前奏・継ぎ目の前後）を取る。長さ（フレーム）は items・media_facts の列になく（DB では解析の読み取りの記録 `kura.read`（analysis_results）にだけある。`item_asset_get` の `facts.audio.frames`（M13）もその解析のときの値）、PCM と同じ読み取りの長さ・ループ点を使えば、デコーダが変わっても標本がずれないため。試聴のループ（素材の設定。M13）は、応答の長さに収まるときだけファイルのループ点の代わりに回す（応答と比べ直すのはファイルのループ点）。最初の要求で読んで覚えるので、続く要求は読まない（M11）。覚えている間は値の分の予算（対話）を持ち、60 秒使わなければ捨てる。
  - 音声でない・ファイルがなければ 404、範囲が音声の外か、浮動小数で 64 MiB を超える長さは 416、エンジンがない・予算（対話。待たない）が空いていなければ 503、ディスクの空きが足りず長い音声の作業用のファイルを作れず、丸ごと読みにも落とせなければ 507（M13 段 4。本文なし。丸ごと読む見積もりが丸ごと読む上限に収まり今すぐ確保できるときだけ丸ごと読みに落とす。フロントは「ディスクの空き容量が足りません」を出す。空きを作るまで通らない）、読んでいる途中にライブラリを閉じた・切り替えたら 409（M13 段 7。下の「長い音声の作業用のファイルもジョブにしない」）、読めなければ 500。どれも §4.1 の 4 つのヘッダを付ける。
- **`/wave`（グリッドの実波形。kura-core の `asset::wave`。M13）**：ジャケットのない音楽のタイルに出す小さな波形。波形の段のファイル（`/peaks` と同じもの）の見出しと段の表、それに段 1 つ（ビンの数が 48 以上の段のうちいちばん粗いもの。なければいちばん細かい段。3 分なら最も粗い段の 121 ビンで 1 KB ほど）だけを読み、48 本の棒（チャンネルをまとめ、min・max の絶対値の大きいほうで上下対称。いちばん大きい棒に合わせ、−40 dBFS より静かなものは持ち上げない）を GrayA8 の PNG（灰は 0、形はアルファ）にする。大きさは最大のタイル（300px）の波形の枠（左右 10px を除いた幅・高さ 22%）を DPR 2 で 1:1 以上に覆う 576 × 132（棒の間隔 12・幅 6）。毎回作り（ファイルを増やさない）、棒を数えて PNG に書くのはエンジンのプレビューのプールの中（release・M4 Max で 1 枚 0.12 ms、PNG は約 5.6 KB）。大きさが音声の長さによらず 1 MiB 未満なので予算は確保しない（断ると飾りの波形に戻るだけ）。形の版が今のもの（1）でない・段のファイルがなければ 404、エンジンがなければ 503、段のファイルが壊れていれば 500。どれも §4.1 の 4 つのヘッダを付ける。フロントは `mask-image` で色を付け、最初の 1 回だけ同じ URL を `crossOrigin="anonymous"` の隠した `<img>` で読んで 404 を知り（mask の画像は CORS で読むので、同じ読み方にしてメモリのキャッシュで分け合う。§4.2 の P7）、飾りの波形に戻す（docs/design.md §3.1 の「波形」）。
- **`/edit`（エディタのタイル。kura-core の `edit::editor::tile`。docs/editing.md §12.13・§19.7・§21.5・§22.3）**：`{session}` は `edit_open` が返す値（小文字の 16 進、1〜64 文字）、`{段}` は 0〜3、ほかは符号・空白のない 10 進。応えるのは、rev と段がエディタの表示した今か直前の表示と同じで、そのタイルが有効なときだけ（`edit_step`・`edit_view` の `view.rev`・`view.level` で取る）。比較表示ルート `/edit/{session}/compare/{key}/{段}/{frame}/{tx}/{ty}`（`{key}` は 16 桁小文字 16 進。`.rgba`/`.png` 対応）は通常の `published` とは独立した比較表示の公開値から返し、通常タイル表を一切汚さない。選択範囲マスクルート `/edit/{session}/selection/{gen}/{段}/{tx}/{ty}`（`gen` は 1 以上の 10 進）および確定マスク枝ルート `/edit/{session}/mask/{key}/{段}/{tx}/{ty}`（`key` は 16 桁小文字 16 進、最大 16 件 LRU）は 1 辺 256 の生 `Gray8` バイト列（`application/octet-stream`・最大 64 KiB）を独立した公開スロットから返し、`Tile::Zero` の空タイル・古い世代・範囲外は 404 を返す。レイヤーサムネイルルート `/edit/{session}/layer/{key}/{段}/{tx}/{ty}`（`key` は 16 桁小文字 16 進、最大 64 件・32 MiB LRU、`relieve()` 優先解放）は生 RGBA8 バイト列を lock-free で返し、透明 `Tile::Zero` は 404・不透明黒 `Tile::Zero` は 200 を返す。古い rev・一致しない key・違う段・範囲の外・閉じた（知らない）セッション・読めない綴りは 404、エンジンがなければ 503。中身は (セッション, rev または key・gen, 段, フレーム, タイル) で決まるので immutable。描いている途中の錠を待たない。非圧縮か PNG かは段 5 で WebKit で測って決める。
- **`/edit` の音声のルート**（M13 段 4。kura-core の `edit::editor::audio::serve`・`audio::peaks`。docs/editing.md §12.13）：
  - `/edit/{session}/{rev}/pcm/{start}-{end}`：エディタが公開した今か直前の表示のうち、rev が同じで区間を有効なチャンクで覆うもの（今を先に）の出力の PCM。並びは `/pcm` と同じ WAV で、`kura` チャンクは開始フレーム・今の出力の長さ・出力のループ点・デコーダの識別子 `kura-edit/1:{samplesId}`（`edit_step`・`edit_view` の音声の表示の `samplesId`）。フロントは表示の `valid` に入った区間だけを取る（ビューポートの `spans` で頼んでから取るので、往復が 1 回増える）。キャッシュしない（no-store）。
  - `/edit/{session}/input/pcm/{start}-{end}`：元（文書の入力）の PCM（遅延の値なら源の LRU を通って読む）。`kura` チャンクは元の長さ・元のループ点・元の読み取りのデコーダの識別子。no-store。
  - `/edit/{session}/audition/{auditionId}/pcm/{start}-{end}`（M17 段 6。docs/editing.md §18.7）：エディタが公開した今か直前の試聴の値（一時的に外して聞く音。表示の頼みの `audition` で頼む）のうち、`auditionId`（試聴の計画の出力の指紋の先頭 8 バイトの小文字の 16 進。表示の `auditionId`）が同じで区間を有効なチャンクで覆うもの（今を先に）の PCM。並びは `/edit/{session}/{rev}/pcm` と同じで、`kura` チャンクのデコーダは `kura-edit/1:{auditionId}`。id が同じなら中身も同じなので rev は付けない。フロントは `auditionId` が `samplesId` と違うときだけ、表示の `audition.valid` に入った区間を取る（同じなら今の `/edit/{session}/{rev}/pcm`）。試聴をやめると片付けるので 404。キャッシュしない（no-store）。
  - `/edit/{session}/{世代}/peaks/{bin}/{tile}`：公開した今か直前の波形の段（世代は表示の `peaks.rev`。文書の rev ではなく、公開のたびに増え、同じ番号の中身は変わらない）の、段 `bin`（256・1,024・4,096・16,384・65,536 のどれか）のタイル `tile`（1,024 ビンずつ）。`application/octet-stream`。並び（`kpt1`・チャンネル数・bin・tile・count・frames と [min, max] の i16）は `crates/kura-core/tests/vectors/edit/peaks_tile.json` が正で、TS の読み手は `src/features/editor/audio/peakTiles.ts`。immutable。
  - `/edit/{session}/spec/{key}/{channel}/{level}/{tile}`（M17 段 4・8。docs/editing.md §12.12 の「スペクトル」・§18.4）：表示の頼み（`viewport.spec`・`viewport.spectro`）で作り、エディタの公開の置き場（16 MiB の LRU。アナライザとスペクトログラムで分け合う）に置いたスペクトルのタイル。`{key}` は表示の情報の `spec[].key`・`spectro.key`（ポートの指紋の頭 16 バイト。小文字の 16 進 32 字）、`{channel}` はチャンネルの番号の 10 進（頭に 0 を付けない）・`m`・`s`・`sum`、`{level}` は時間の縮小の段（0 から。段 l の 1 列は f_l = min(4^l, 1 チャンクのフレームの数) フレーム。アナライザは 0）、`{tile}` は段のタイルの番号（チャンク [tile·f_l, (tile+1)·f_l) の列を束ねる。段 0 はチャンクの番号と同じ）。どちらも頭に 0 を付けない。`application/octet-stream`。並び（`kst1`・式の番号・チャンネルの符号・レート・N・hop・帯の数・1 列のフレーム数（f_l）・最初のフレーム・列の数と、列 × 帯の u8（dB = q/2 − 120））は `crates/kura-core/tests/vectors/edit/spec_tile.json`（段 0）と `spec_tile_levels.json`（段つき）が正で、TS の読み手は `src/features/editor/audio/specTiles.ts`。束ねるチャンクが 1 つでも欠けていれば 404。鍵が中身を決めるので immutable。置き場から追い出された・作っていない・閉じたセッション・読めない綴りは 404（フロントは表示を頼み直す）。描かない・状態の錠を待たない。
  - `/edit/{session}/dyn/{key}/{bin}/{tile}`（M18 段 5。docs/editing.md §12.12 の「圧縮量の段」・§18.8 の「段 5 で作ったもの」）：表示の頼み（`viewport.dynamics`）で作り、エディタの公開の置き場（8 MiB の LRU。スペクトルの置き場とは分ける）に置いた圧縮量の段のタイル。`{key}` は表示の情報の `dynamics.key`（ノードの出力のポートの指紋の頭 16 バイト。小文字の 16 進 32 字）、`{bin}` は段のビン（256・1,024・4,096・16,384・65,536 のどれか）、`{tile}` は段のタイルの番号（列 [tile·1,024, (tile+1)·1,024)。頭に 0 を付けない）。`application/octet-stream`。並び（`kdy1`・幅（2 × 系列の数 ＋ 2）・ビン・タイル・列の数・ノードの出力の長さと、列 × 幅の i16。無音の水準は −32,768）は `crates/kura-core/tests/vectors/edit/dyn_tile.json` が正で、TS の読み手は `src/features/editor/audio/dynTiles.ts`。束ねるチャンクが 1 つでも欠けていれば 404。鍵が中身を決めるので immutable。置き場から追い出された・作っていない・閉じたセッション・読めない綴りは 404（フロントは表示を頼み直す）。描かない・状態の錠を待たない。
  - PCM は、エディタがない・セッションが違う・音声でない・rev が公開した今か直前でない・区間が有効なチャンクに覆われないと 404、`start < end ≤ 長さ` でない・浮動小数で 64 MiB を超えると 416、エンジンがない・予算（写す分と書く分。対話で待たない）が空いていなければ 503（作業用のファイルを作らないので 507 にはならない）。波形の段は、その世代の段が公開されていない・ない段・範囲の外のタイルは 404、エンジンがなければ 503。読めない綴りは 404（区間は `/pcm` と同じく `start < end` の 10 進）。どれも描いている途中の錠を待たず、§4.1 の 4 つのヘッダを付ける。
- **`/pcm` と `item_anim_get` をジョブにしない理由**（M11 の決定 8）：利用者がその場で待つ短い表示の用意で、長くても 0.4 秒ほど（release・M4 Max の実測：3 分の 44.1kHz ステレオの最初の要求が WAV 91ms・FLAC 177ms・Ogg Vorbis 144ms、2 回目から 0.1〜0.6ms。帯は GIF 64 コマ 128² が 25ms、APNG 64 コマ 256² が 80ms、上限いっぱいの 8,192 × 2,048 が 189ms、すでにあれば 0.1ms 未満）。`spawn_blocking` で読み、予算は対話（`Class::Interactive`。待たない）で確保し、足りなければ 503 か `Busy`・`TooLarge` で返す。ジョブの列に並べると、解析・サムネイルのジョブの後ろで待たされる。ステレオの Opus はアプリの組では AudioToolbox が読み、3 分（48kHz）の最初の要求が 0.32 秒。例外：AudioToolbox が断って ffmpeg に回る形式（多チャンネルの Opus・Ogg の FLAC と Speex・圧縮の WAV と AIFF・MP3 の layer 1・2。docs/editing.md §9.2）は ffmpeg を 2 回起こす（形を数える回と読む回）ので遅く、3 分の最初の要求が Ogg の FLAC（ステレオ）で約 0.3 秒、6 チャンネルの Opus で約 1.4 秒かかる（2026-10-20、release・M4 Max、ffmpeg 9.0.2。アプリと同じ `full_codec_set` で `asset::pcm::serve` を呼んで測った）。
  - **長い音声の作業用のファイルもジョブにしない**（M13 段 4 のあとの利用者の決定。ADR-178）：直接読めない形式（FLAC・Ogg・MP3・AAC・Platform・External）で値が min(64 MiB, 丸ごと読む上限) を超える長い音声は、試聴の `/pcm` の最初の要求とエディタを開く（`edit_open`）ときに、作業用の f32 WAV（`staging/pcm`）を流して書いてから読むので、0.4 秒では済まない（60 分の 48 kHz ステレオの FLAC で約 3 秒・1.3 GB。段 4 の手測り。docs/editing.md §9.11）。それでもジョブにせず、`spawn_blocking` の中で作る：利用者がその場で待つ（エディタは「開いています…」を出す。試聴は押したボタンの応え）、ジョブの列に並べると解析・サムネイルのジョブの後ろで待たされる、作ったファイルは鍵が同じなら試聴とエディタ（と保存）で使い回すので 2 回目からは作らない。予算は今までどおり対話の枠で待たずに確保し（空いていなければ 503・`Busy`、全体を超えれば `TooLarge`）、ディスクの空きが足りなければ `/pcm` は 507、エディタは `NoSpace`。エディタを開く途中は中止できる（閉じる・ほかを開く・ライブラリを閉じると、kura-core の `Canceled`（IPC の code は `Conflict`）で返り、書きかけの .part を消す。開く途中に閉じるときはセッションがまだ分からないので、フロントが `edit_cancel_open` でアイテムを指す。§3）。試聴の `/pcm` の作り途中は、応えを捨てただけ（試聴を止めた）では止めない（作り終えて置き場に残り、エディタ・次の試聴が使う。3 時間で約 9 秒の見込み）。ライブラリを閉じる・切り替える（終了を含む。どれも `AppState::close` → `LibrarySession::close`）ときは止める（M13 段 7）：ライブラリの開いている間だけ有効な中止の印（`EngineServices::closing`。`LibrarySession::close` が最初に `begin_close` で立て、部品を捨てるときにも立てる。戻さない）を、`/pcm` の読み（形の読み・丸ごと読み・作業用のファイル作り）の見張りに渡す。止まると書きかけの .part を消し、覚えずに 409（`PcmError::Canceled`。中止の写しはエディタ・ジョブの `Canceled` の IPC の code `Conflict` に合わせた）を返す。閉じる前にセッションを取っていて読みに入る前に閉じられた要求は、読まずに 409（閉じたあとに届いた要求はセッションが外れているので 503。切り替えたあとは新しいライブラリが答える）。エディタの開く途中の中止（`edit_cancel_open`・エディタを閉じる）とは別の道で、エディタの作業用のファイル作りはエディタの中止（ライブラリを閉じるときは `close_editor`）で止まる。
- **ドラッグアウトの用意もジョブにしない**（M15 段 5。ADR-207）：OS のドラッグのあいだに、落とす先が求めるまでにファイルを作る用意で、ジョブの列に並べると取り込み・解析の後ろで待たされ、ドラッグが終われば要らない。回ごとに 1 本の専用のスレッドで作り（`spawn_blocking` でなく、片付けの係が待つ）、形式を変える描きの予算は対話の枠で待たずに確保し、今すぐ確保できなければその 1 件は作らない（段 5 の検証の直し・利用者の決定）。落とす先を待つのは回の最初に求められてから 20 秒まで、ドラッグの終わり・ライブラリを閉じるときに作るのをやめる。§14。
- **一括の事前チェックもジョブにしない**（M14 段 5 の利用者の決定。ADR-195）：当てるシートを開いたまま利用者が結果を待つ確かめで、描かない（見出しを読んで compile し、書き手と見積もりを照らすだけ。件数に比例し、10 万件では数十秒かかりうる）。ジョブの列に並べると解析・サムネイルの後ろで待たされ、結果は積む前の見込みで残す意味がない。`batch_precheck` が spawn_blocking の中で、一括のプールのスレッドの数だけ並べて読み、見出しを読む分は対話の枠で待たずに確保する（今は空いていなければそのアイテムは「確かめきれなかった」に入れて当てる側に数え、予算の全体を超えるなら失敗の見込み）。1 件の panic はその 1 件の失敗の見込みにする。進みは `batch://precheck`、シートを閉じたら `batch_precheck_cancel` で止める（code `Conflict`）。読む前の印（`decoding`）は置かない。
- WKWebView の `<video>` はサンプル単位の小さな Range（数百バイト）を多数送ってくる（60 秒・1.4MB の MOV の再生で約 3,000 回）。今は 1 回ごとにファイルを開いて読む。大きな動画での負荷は M5 で測る。
- `RUST_LOG=kura_app_lib=debug` で要求ごとに label・method・uri・Origin・range・status・bytes をログに出す。
- `Content-Type` は拡張子から決める。`nosniff` を付けるので、`<img>` で出す SVG は `image/svg+xml` で返す（`application/octet-stream` では表示されない）。
- ファイルを開く処理は `spawn_blocking` で行う。受け付けの判定はその前に行う。

### 4.1 受け付けと応答のヘッダ（M11）

判定と付けるヘッダは `kura-core` の `serve`（`admit`・`response_headers`・`AppOrigin`）に純粋な関数として置き、kura-core の単体テスト（Linux でも通る）で回す。src-tauri はそれを HTTP の型に写すだけ。

| 要求 | 応答 | CORS のヘッダ |
|---|---|---|
| main 以外の WebView（`capture-browser` など。`UriSchemeContext::webview_label()`。ページから偽れない） | 403。ファイルに触れない（`spawn_blocking` の前に返す） | 付けない |
| main から、`Origin` があってアプリの origin と違う（`null` を含む） | 403 | 付ける |
| main から `OPTIONS` | 204（`Access-Control-Allow-Methods: GET, HEAD, OPTIONS`・`Access-Control-Allow-Headers: Range`・`Access-Control-Max-Age: 600`）。WebKit は独自の scheme に事前確認を送らないが、来ても害がないように答える | 付ける |
| main から `GET`・`HEAD`・`OPTIONS` 以外 | 405（`Allow: GET, HEAD, OPTIONS`）。kura:// は読むだけ | 付ける |
| main から `GET`・`HEAD`（`Origin` なし、またはアプリの origin） | 200・206・404・409・416・500・503・507（409・507 は `/pcm` だけ。`HEAD` は本体なし） | 付ける |

main への応答には、エラーを含めてすべて次を付ける（エラーに ACAO がないと、fetch が状態を読めず TypeError になる）。

| ヘッダ | 値 | 理由 |
|---|---|---|
| `Access-Control-Allow-Origin` | アプリの origin（起動時に 1 回決める固定の値。`tauri dev` なら devUrl の `scheme://host:port`、それ以外は `tauri://localhost`）。`*` は使わない | fetch・`crossorigin` の要素・`getImageData`・`decodeAudioData`・CSS の `mask-image` が読める。`*` だとどの origin からでも読める |
| `Access-Control-Expose-Headers` | `Content-Range, Accept-Ranges, Content-Length` | Range の fetch で位置を読む |
| `Content-Security-Policy` | `sandbox` | kura:// の SVG が文書として開かれても、スクリプトが動かない（`<img>`・fetch・フォント・音声・動画・デコードには効かないことを確かめた） |
| `X-Content-Type-Options` | `nosniff` | 中身から型を推測させない |

アプリの origin は `url::Url::origin()` に任せない（`tauri:` に対して opaque を返すので、Tauri と同じく手で組む）。

**CSP**（`tauri.conf.json` の `app.security.csp`。`csp_problems` が足りない点を返し、tauri.conf.json を読むテストが見張る）：

```
default-src 'self' ipc: http://ipc.localhost; img-src 'self' kura:; media-src 'self' kura:;
connect-src 'self' ipc: http://ipc.localhost kura:; font-src 'self' kura:; style-src 'self' 'unsafe-inline';
object-src 'none'; frame-src 'none'
```

- `connect-src` は `default-src` を上書きするので、`ipc: http://ipc.localhost` を書き直す（書かないと invoke が止まる）。
- `blob:`・`data:`・`*` は足さない（メディアの base64 を禁じるのと同じ向き）。`script-src`（なければ `default-src`）に `kura:` を入れない。
- 外部のフォントや CDN は読み込まない（書体は SF Pro とヒラギノのみ）。例外は、ライブラリのフォントを試し表示するときの kura:// の `FontFace`（`font-src kura:`）。
- `pnpm tauri dev` では CSP が付かない（devUrl から読むため。実測）。CSP は `pnpm tauri build --debug --no-bundle` で確かめる。

### 4.2 WebKit での合否の基準（selftest。M11）

`kura-devtools selftest-library` で作ったライブラリを `KURA_LIBRARY` で開き、`VITE_KURA_SELFTEST=1` のフロント（`src/dev/selftest.ts`）が次を順に試して `bench_report('selftest', …)` でログに書く（§13）。`build`＝`pnpm tauri build --debug --no-bundle`（tauri://localhost から読み、CSP が付く）、`dev`＝`pnpm tauri dev`（http://localhost:1430、CSP なし）。合格の条件は、P1〜P9 が両方で通り、F1〜F4 が両方で止まり、予期しない CSP の違反（`securitypolicyviolation`）が 0 件で、main への応答のログすべてに ACAO があること。1 つでも外れたら種類の追加に進まない。

**通るべきもの**

| | 読み方 | 期待する結果 | 効く CSP の行・ヘッダ |
|---|---|---|---|
| P1 | `<img>`（crossorigin なし）で `/thumb/{hash}/s`（JPEG）と `/file/{hash}`（アルファ付き PNG・`<script>` 入りの SVG） | `load` し、`naturalWidth` > 0 | `img-src kura:`。SVG は `image/svg+xml` |
| P2 | `fetch`：`/file/{hash}` の全体と `Range: bytes=0-99`、`/peaks/{hash}` | 全体は 200 で長さと先頭のマジック（`RIFF`・`glTF`）が合う。Range は 206 で `Content-Range` を読める。`/peaks` は 200 なら先頭が `kurapeak`（解析していなければ 404） | `connect-src kura:`、ACAO・ACEH |
| P3 | `fetch`：ない中身の `/file/{hash}` と、経路の外 | 状態 404 を読める（TypeError にならない） | `connect-src kura:`、エラーにも ACAO |
| P4 | `new FontFace(name, 'url(kura://…/file/{ttf})')` を `load` して `document.fonts` に足す | `loaded` になり、代わりの書体と字の幅が変わる | `font-src kura:` |
| P5 | `fetch` した WAV を `decodeAudioData`、`<audio crossorigin="anonymous">` で `/play/{hash}` | 長さ（フレーム数）が合う。`loadedmetadata` で長さが合う | `connect-src kura:`・`media-src kura:`、ACAO |
| P6 | `<img crossOrigin="anonymous">` で PNG を読み、canvas の `getImageData` | 汚れずに読め、左上の画素が [255, 0, 0, 128] | `img-src kura:`、ACAO |
| P7 | CSS の `mask-image: url(kura://…/file/{png})`（フォントのサムネイルの色付けと同じ形） | 違反がなく、要求が `Origin` 付きで 200・ACAO がアプリの origin（ログの `p=P7`。CSS の画像の読み込みはページから見えず、WebKit は kura:// の Resource Timing を残さない） | `img-src kura:`、ACAO（mask の画像は CORS で読む） |
| P8 | 既存の invoke（`appearance_get`）と、結果の報告（`bench_report`） | 通る | `connect-src ipc: http://ipc.localhost` |
| P9 | Display P3 表示の自動検証（M19 段 6）：`getContext('2d', { colorSpace: 'display-p3' })`、双方向 sRGB↔P3、`createImageBitmap(ImageData('display-p3'))`、筆の仮描画、`kura://` の `iCCP`・`cICP` P3 PNG、同一 canvas 初回ロック、CSS `color(display-p3 …)`・`linear-gradient(in display-p3 to right, …)`、実エディタ `editOpen` → `/edit/...` RGBA8・PNG タイル → `image.convert(gray8)` の sRGB 切替 | 双方向変換で sRGB 赤 `[234,51,35,255]`・P3 赤 `[255,0,0,255]` を識別でき、RGBA8・PNG 両タイル経路とも `[255,0,0,255]`（±2）を保持し、`gray8` 変換で `srgb` へ切り替わる | `connect-src kura:`・`img-src kura:`・ACAO・`connect-src ipc:` |

**止まるべきもの**

| | 読み方 | 期待する結果 | 効くもの |
|---|---|---|---|
| F1 | よその origin：`sandbox="allow-scripts"` の `srcdoc` の iframe（`Origin: null`）から kura:// を fetch | 読めない（枠が開かないか、403） | 移動の制限（§11。`about:srcdoc` を止める）、`admit` の Origin の判定 |
| F2 | ほかの WebView：アプリ内ブラウザ（`capture-browser`）で開いた http のページから kura:// の `<img>` と fetch | 403・CORS のヘッダなし（ログに `label=capture-browser`）。`<img>` は `error`、fetch は TypeError | `admit` のラベルの判定 |
| F3 | `GET`・`HEAD`・`OPTIONS` 以外：main から `POST`・`PUT`・`DELETE` の fetch | 405 を読める（中身を返さない）。`OPTIONS` は 204、`HEAD` は 200 で本体なし（`Content-Length` は読める） | `admit` のメソッドの判定 |
| F4 | main の外への移動：main を kura:// の SVG と https のページへ移す、iframe に kura:// の SVG | 移動は `on_navigation` が止め（ログ）、ページはそのまま。iframe は `frame-src` の違反（build）か移動の制限（dev）で開かず、SVG のスクリプトは動かない | `frame-src 'none'`、移動の制限（§11）、応答の `CSP: sandbox` |

**結果**（M11 の段 1。macOS 26.7・tauri 2.12.2・wry 0.57.0。`kura-devtools selftest-library` のライブラリ。両方とも合格）

| | build（tauri://localhost、CSP あり） | dev（http://localhost:1430、CSP なし） |
|---|---|---|
| P1 | 通る（サムネイル 64・PNG 4・SVG 32px） | 同じ |
| P2 | 通る（WAV 200・44,144 バイト・`RIFF`、glb 200・`glTF`、Range 206・`bytes 0-99/44144`、`/peaks` は段 3 まで 404） | 同じ |
| P3 | 通る（ない中身・経路の外とも 404 を読める） | 同じ |
| P4 | 通る（`loaded`、字の幅 244.34 → 240.04） | 同じ |
| P5 | 通る（`decodeAudioData` 22,050 フレーム、`<audio crossorigin>` 0.5 秒。Range で 206 が 11 回） | 同じ |
| P6 | 通る（[255, 0, 0, 128]） | 同じ |
| P7 | 通る（違反なし。ログで `Origin: tauri://localhost`・200・ACAO 一致） | 通る（`Origin: http://localhost:1430`・200・ACAO 一致） |
| P8 | 通る | 同じ |
| F1 | 止まる（`about:srcdoc` を `on_navigation` が止め、枠が開かない） | 同じ |
| F2 | 止まる（`<img>`・fetch とも 403・ACAO なし。ページでは `error`・TypeError） | 同じ |
| F3 | 止まる（POST・PUT・DELETE は 405、OPTIONS は 204、HEAD は 200・本体 0） | 同じ |
| F4 | 止まる（iframe は `frame-src` の違反。main の kura:// と https への移動は `on_navigation` が止め、ページはそのまま。SVG のスクリプトは一度も動かない） | 止まる（iframe も `on_navigation` が止める。ほかは同じ） |
| 予期しない違反 | 0 件（予期したものは F4 の `frame-src` の 1 件） | 0 件 |
| main への応答のログ | 33 件すべてに ACAO（`tauri://localhost`） | 33 件すべてに ACAO（`http://localhost:1430`） |

- WKWebView は iframe の読み込みにも移動の判定（`decidePolicyForNavigationAction`）を呼ぶので、`on_navigation` は枠にも効く（wry は main の枠かどうかを見ずに渡す）。
- 独自の scheme には事前確認（OPTIONS）を送らない（POST・PUT・DELETE もそのまま届いた。M11 の調べと同じ）。OPTIONS が来るのはページが自分で送ったときだけ。
- 通常のビルド（`VITE_KURA_SELFTEST` なし）の出力には selftest のコードが入らない（条件の中の動的 import が消える）。
- M11 の最後のコミットでも build（`VITE_KURA_SELFTEST=1 VITE_KURA_CHECK=1`）で確かめた：P1〜P8 が通り、F1・F3・F4 が止まり、予期しない違反 0 件、main への応答 34 件すべてに ACAO。F2 はビルドのときに `VITE_KURA_SELFTEST_F2` を渡さなかったので見送った（受け付けの判定は段 1 から変えていない）。
- M19 段 6（2026-12-20）で `P9` を追加し、macOS 26 実機 build（`tauri://localhost`・CSP 有効）で P1〜P9 合格・F1/F3/F4 遮断・予期しない違反 0 件・`stayed: true` を確認した（実エディタ E2E Probe G で RGBA8 タイル `[255,0,0,255]`・PNG タイル `[255,0,0,255]`・`gray8` 変換 `srgb` 切替を確認。なお `createImageBitmap(p3Canvas)` のみ `[234,51,35,255]` へクランプされるため使わない。`docs/editing.md` §19.10・ADR-257）。

## 5. ジョブ

- `jobs` テーブルに記録し、アプリ再起動後も `queued` / `paused` を再開できるようにする（`running` で終わっていたものは `queued` に戻す）。
- アプリの終了・ライブラリの切り替えでは、実行中のジョブを区切りで止めて `queued` に戻す（次回の起動で自動で再開）。ユーザーが一時停止したものは `paused` のまま。
- 再開に必要な途中経過は、ジョブ自身が作業と同じトランザクションで `result_json` に保存する。
- ライブラリを開くときは、ライブラリのロック（`library.lock`。取れなければ何もせずに `LibraryInUse`。§3）→ staging の掃除 → 台帳の予告の照合（M12。`ledger::settle_pending`。保存・GC が途中で落ちて台帳にないファイルを片付ける。docs/data-model.md §4）→ 整合性チェック → ジョブの開始、の順にする（チェック中に取り込みが進むと食い違いを誤って数えるため）。閉じるときは、ジョブを止めて DB を閉じてからロックを放す（`LibrarySession::close`）。
- 種類ごとの同時実行数：import 1、thumbnail 1（ジョブの中で CPU コア数の並列。ADR-31）、proxy 1、download 2、capture 1、export 1、analyze 1、edit 1（M12 の保存）、gc 1（M12 の段 3）、batch 1（M14 の一括。中は一括のプールとメモリの予算で並列にする）、project 1（M15 のプロジェクトの照らし直し。中のハッシュは 64 件ずつ並べる）、retire 1（M16 段 5 の退役する読み手の移し替え）。
- 後続のジョブは `ensure_queued(kind, input)` で積む（同じ種類が `queued` ならもう積まない。そのライブラリで動かす種類（ハンドラ）がなければ積まない。analyze は一時停止中のものがあれば積まない：利用者の一時停止を次の取り込みが勝手に外さない）。サムネイルのジョブは、取り込みのバッチを書いたあとと、ライブラリを開いたとき（起動のスレッドで前回の途中の印を片付けて作り方の指紋を照らしたあと、`pending`・`stale`・疑わしいもの（settings の `thumbs.suspects`）が残っていれば。`media::prepare_on_open`。§7）に積む。
- **譲る**（M11）：種類ごとに譲る相手を網羅の match で決める（`JobKind::yields_to`。今は analyze が import と thumbnail（NFR-05・NFR-04 を守るため）と edit（M12 の保存。同じ一括のプールと予算を使い、利用者が待っている）と batch（M14 の一括。同じプールと予算）に譲り、gc（M12 の段 3。急がない片付け）が import・thumbnail・edit・analyze・export・download・capture・batch に譲り（照合の作り直しは一括のプールと予算を使い、消すときは台帳の門を書きの側で持つので、取り込み・ダウンロード・キャプチャを待たせない。proxy は再生の都合で動くので譲らない）、batch が edit に譲る（その場で待つ 1 件の保存を、何千件の一括の後ろに並ばせない。ADR-193 (3)）、project が import に譲る（プロジェクトのファイルを読んでハッシュするので、取り込みの速さ NFR-05 を守る。M15 段 2）、retire（M16 段 5。急がない移し替え）が gc と同じ相手と gc に譲る。download はネットワーク待ちなので、edit は利用者が待つので譲らない）。譲る相手が動いている・待っている間はスケジューラが取り出さず、動いているジョブは `should_yield` で知って区切りで `JobEnd::Yield` を返す（`queued` に戻り、相手が終わると続きから動く。一時停止にはしない）。譲ると決めたあとに受けた中止・一時停止は落とさない：管理が指示の受け口を外して受けた指示を読み、同じ錠の中で状態を書く（中止なら canceled にして、待ちのまま中止したときと同じ後始末 `canceled_while_idle` を同じトランザクションで呼ぶ。一時停止なら paused。M14 段 4 の検証の直し）。
- **やり直しの門**（M14 段 5）：`job_retry` は、状態を queued に戻すのと同じトランザクションで種類の処理の `JobHandler::check_retry` を呼び、断られたら戻さない（既定は何もしない。一括は、同じ一括を戻す一括と重ならないように確かめる。docs/editing.md §14.2「元に戻す」）。
- **処理の panic**：ジョブの処理（`JobHandler::run`）の panic は管理が受け止めてジョブの失敗（code `Invalid`）にする（スレッドが黙って終わると、実行中の数と指示の受け口が戻らず、取り出しも終了も止まる。M14 段 4 の検証の直し）。一括の働き手の 1 件の panic は、その行の失敗（code `Internal`）にして先へ進む。
- **解析のジョブ**（`kind = 'analyze'`、M11。`kura-core/src/analysis/`）：エンジンの部品のあるライブラリだけで動く。取り込み・ダウンロード・キャプチャのバッチを書いたあと、ライブラリを開いたとき（起動のスレッドで整合性チェックのあとに計画の指紋 `analysis.plan` を比べ、変わった種類と扱いの変わった形式（決定 15 の更新では、形式から書いていた HEIC・HEIF）を `pending` に戻したうえで、待っているものか、投影の版・ドット絵の規則が変わった印 `analysis.reproject` があれば）、`request_analysis`・`retry_analysis`、外部ツールの場所を変えたとき（デコーダの指紋を比べ直す）に積む。`pending` を新しい順に（優先の指定を先に）16 件ずつ取り出し、1 件ずつヘッダだけ読んで見積もり（値の 2 倍＋デコーダの作業領域）、min(予算/2, 1 GiB) を超えれば確保せずに失敗、収まれば一括の予算（Class::Bulk）をプールの外で確保して一括のプールで読んで解く（決定 2）。音声は値を持たずに流して解く（M13 段 2：`CodecSet::decode_stream_path` を `Engine::analyze_stream` に流す。見積もりは実際に読む段のデコーダの流れの作業領域（読み手が持つ埋め込みの画像などを含む）＋窓 2 つ＋結果＋ダイジェストで長さによらず、`too_large` は `Limits` を超えるときと見積もりが上限を超えるときだけ。形は段の順に読み、段ごとにその段で形を読む分（ファイル全体を読む MP3・AudioToolbox は長さ）を先に確保する。M13 より前の版の `too_large` の音声は settings の `analysis.retry` で一度だけ解き直す）。JPEG は読まずに形式から事実を書く（決定 5）。HEIC・HEIF は見出し（Platform の段の形 `CodecSet::shape_path`。ImageIO が開くだけで展開しない `CGImage` のアルファの扱い）を読み、アルファを持つものだけをほかの画像と同じく読んで解き、ほかと見出しを読めないものは形式から書く（決定 15。12MP の HEIC で見出しは 1 件 p50 0.62 ms・1,000 件のジョブ全体で 0.74 秒）。同じ中身の結果がそろい、それを読んだデコーダが今の組にあれば読まない（デコーダの識別子が変わって戻したものは読み直す）。16 件か 500 ms ごとに 1 つのトランザクションで書く（`WHERE id = ? AND hash = ? AND analysis_state = 'pending'`）。波形の段は `peaks/ab/<hash>.peaks` に一時ファイルから改名してコミットの前に置く。OS のデコーダ（Platform の段）を通りうる形式（コーデックの組にその形式の Platform のデコーダがあるもの。どの段が読むかによらない。アプリの組では HEIC・HEIF の見出しと AVIF・TIFF・BMP、固定の段が先に読む PSD・WAV・AIFF・Ogg・Opus・m4a・AAC）を読むときは、読む前に処理中の印（settings の `analysis.inflight`）をコミットし、書いたら消す。次に動いたときに印が残っていれば、そのアイテムで落ちたとみなして `failed`（`crashed`）にして先へ進む（同じファイルで落ち続けない。印は強制終了・電源断と見分けないので、そのときもその 1 件は、固定の段が読んでいても `crashed` になる。M11 の確かめ C1）。失敗は記録し、指紋が変わるか利用者が頼むまで解き直さない（docs/data-model.md §4「解析の読み書き」）。
- **プロジェクトの照らし直しのジョブ**（`kind = 'project'`、M15 段 2。`kura-core/src/project/`）：登録したプロジェクト全部を照らす（入力 `{}`）。登録・場所の選び直し・ライブラリを開いたとき（登録があれば、起動のスレッドで）・`projects_scan` で積む。取り込みに譲る。取り込める形式のファイルだけを、500 件ずつ、大きさと更新時刻が変わったものだけハッシュして（専用の 4 スレッドまでのプール。64 件か 256 MiB ずつ、大きなファイルも 64 MiB ごとに止める指示を見る）アイテムの今・元・過去の版と持ち出した出力と照らして書き、見えなくなった行を最後に消す（読み切れなかったフォルダの下は残す）。フォルダが見つからなければ `missing` にして記録を残す。一時停止・中止・譲るは区切りで止め、次は初めから（ハッシュした分は残る）（docs/data-model.md §4「プロジェクトと使った記録（M15）」）。
- **保存のジョブ**（`kind = 'edit'`、M12 の段 2。`kura-core/src/edit/save.rs`。手順と意味は docs/editing.md §14、表は docs/data-model.md §4「保存と版（M12）」）：エンジンの部品のあるライブラリだけで動く（`LibrarySession` が登録する）。積む口は `edit::start_save`（上書き・別名で保存・版に戻す）。入力は小さく、文書は積む前に内容アドレスの部品で DB に置いて根のダイジェストだけを書く（`{"v":1,"itemId","base":{"hash","version"},"action":{"type":"overwrite"|"saveAs"|"revert",…}}`）。結果は `{"outcome":"saved"|"unchanged"|"existing",…}`（版に戻すは `revert` も）。同時に 1 本で、誰にも譲らない（利用者が待っている）。解析は保存に譲る（同じ一括のプールと予算）。描く・書く間は台帳の門を持たず、予告 → 配置 → コミット → 後始末だけ取り込みの鍵の書きの側（`Library::ingest_exclusive`）を持つ（取り込み・ダウンロード・キャプチャは読みの側。ゴミ箱を空にする処理・段 3 の GC も書きの側）。途中の確かめ（`decoding`。印だけで、進捗と一言は DB に書かない。再開は初めから書き直すので、DB に残すと一時停止・再開のイベントが前の回の値に戻す）と結果（`committed`）は `result_json` に作業と同じトランザクションで書き、再開ではこのジョブの版（`item_versions.job_id`）があれば Done。強制終了は開く順の staging の掃除と予告の照合が片付け、ジョブは初めからやり直す（`kura-devtools edit crash-loop` で確かめる。§13）。手順は 1 件ずつの単位に切り出してある（M14 段 2。`edit::save::Saver`）：1 件の場（`UnitCx`：ライブラリ・止める指示・進み・ログ・読む前の印・持ち主のジョブ・書きかけの印）で、準備（読む・描く・staging に書く。`prepare`・版に戻すの作り直し `prepare_rebuild`）は 1 件ごとに並べてよく、コミット（門を持って予告 → 配置 → トランザクション 2。`commit`・版に戻すの使い直し `revert_reuse`）は順に呼ぶ。結果の記録（`Record`）は呼び手がトランザクション 2 の中で書き（保存のジョブは途中経過の `committed`、一括のジョブはアイテムの行。記録が失敗すれば版も残らない）、0 の再開の確かめと後のジョブを積むのも呼び手。保存のジョブ（`EditHandler`）は自分の文脈を `JobUnit` で包んで 1 件を動かすだけ。1 本のジョブで何件もコミットする一括（M14 段 4）は、版に書く持ち主を空にし（`UnitCx::version_job`。版は `batch_items.version_id` で引く）、トランザクション 2 はその 1 件が書いた台帳の予告だけを行の ID で消す（ADR-192）。下書き（`edit::drafts`）はジョブではなく、エディタが置く（docs/editing.md §12.12）。保存のジョブは、入力が指す文書の部品を置くのと同じトランザクションで積む（`JobManager::enqueue_with`）。音声は値に組まずに流して書く（M13 段 3。`edit/save/stream.rs`。遅延の入力（アンカー・WAV/AIFF の源・作業用の PCM `staging/pcm`）から計画の出力を窓ごとに描いてエンコーダが流して書き、一時停止の再開は初めから。docs/editing.md §14）。画面の入口（ADR-189。design.md §3.1「保存の一時停止・再開・中止」）：エディタの ▾ とグリッドの下のカプセルが `job_pause`・`job_resume`・`job_cancel` を呼ぶ。終わっていない保存の表は `jobsStore`（`saves`）が持つ：積んだときに載せ、`job://progress` で進み、終わったら消す。`jobs_list` は入力を返さないので、アイテムと名前は `edit_pending_saves` で読む（ライブラリを開いた・替えたときは読み直し、エディタを開いたとき・`Busy` で断られたときは合わせる。頼む前から知っていて一覧にないジョブは、イベントを取りこぼしたものとして消す）。ジョブの進捗（`JobContext::progress`）は DB に書かないので、一時停止のイベントは進捗を持たず、画面が前の値を引き継ぐ。`status.saving` はそのセッションで積んだ保存だけで、前の保存が終わっていないアイテムは開かない（`edit_open` の `SavePending`。画面は前の保存のシートでこの表のジョブを出し、終わったら開き直す。ADR-189）。中止は `sync_save` が失敗の言葉にせず「保存を中止しました」と知らせる。
- **退役する読み手の移し替えのジョブ**（`kind = 'retire'`、M16 段 5。`kura-core/src/edit/retire.rs`・`edit/save/retire.rs`。意味は docs/editing.md §9.4「退役する読み手の移し替え」、表と SQL は docs/data-model.md §4「退役する読み手の移し替え（M16）」、ADR-222）：エンジンの部品のあるライブラリだけで動く。後の版で外す旧版の読み手（`CodecSet::retiring_ids`）で読んだ、アンカーのない版の入力に、その読み手で 1 度だけアンカーを作って結び付ける（移したアンカーの鍵は別のドメインなので、新しい保存・エディタ・一括は今の読み手で読む）。**積む時**：ライブラリを開いたあと（起動のスレッドで、GC を積むかを見たあと）、退役の識別子の一覧が移し終えた印（settings の `edit.retired`）と違うときだけ（版の入力がなければ印だけ置く）。終われば、移せないもの・1 件の失敗が残っても印を置き（開くたびに読み直さない。やり直すときは `kura-devtools retired --again` が印を消す）、ジョブが失敗した（空き・DB）・中止したら置かない（次に開いたときにまた積む）。**譲る相手**は上の「譲る」。1 件ごとに一時停止・中止・譲るを見て、カーソルと数を 1 件ごとのトランザクションで `result_json` に書き、再開はカーソルの次から。アンカーを置くときは保存と同じく台帳の門を持ち、'place' の予告 → 配置 → 台帳とアンカーの行・結び付け・予告の消去を 1 トランザクション。残りは `kura-devtools retired --library <path>` で数える（段 10 の前に 0 を確かめる）。
- **GC のジョブ**（`kind = 'gc'`、M12 の段 3。`kura-core/src/edit/gc.rs`。意味は docs/editing.md §14「GC のジョブ」、表と SQL は docs/data-model.md §4「保存と版（M12）」）：エンジンの部品のあるライブラリだけで動く（`LibrarySession` が登録する。照合で作り直すため）。置き換えから 7 日たち、かつ置き換えより前に作ったバックアップが残っていない消し待ちの版を、照合してから消し（ほかが台帳の行を持つ版も照合してから released にする。合わなければ kept、照らせなければ次回へ。ADR-170 (2)）、参照されないアンカーと、根（版・下書き・レシピ `edit_recipes`（M14）・終わっていない保存のジョブの入力）から辿れない文書の部品を片付ける（レシピを消す・中身を差し替えると部品の印を置く）。**積む時**：ライブラリを開いたあと（起動のスレッドで、整合性チェック・ジョブの開始・解析の計画の照合のあと）、保存のジョブのコミットのあと（保存の後続のジョブと一緒に）、バックアップの係の 1 時間ごとの確かめのあと（`backup::Scheduler` の `on_check`。バックアップが増える・古いものが消えると、消してよい版が変わる）。どれも候補（部分索引 `idx_item_versions_waiting` の 1 行か、文書の部品の印 settings の `gc.parts`）があるときだけ `ensure_queued` で積む（`gc::queue_if_due`）。**譲る相手**は上の「譲る」。候補ごとに一時停止・中止・譲るを見て、カーソルを候補ごとのトランザクションで `result_json` に書き、再開はカーソルの次から。消すときだけ台帳の門（`Library::ingest_exclusive`）を持ち、'delete' の予告 → 台帳から外すコミット → ファイルを消す → 予告を消す（落ちても開く順の予告の照合が片付ける）。照合で OS のデコーダは呼ばない（アンカーが使えないときは次回へ）。時計とバックアップの一覧は `GcClock` で差し替えられる（アプリは本物。`kura-devtools edit crash-loop` の子だけが 8 日進めた時計を `Services::with_gc_clock` で渡す）。ゴミ箱を空にする処理（`Library::empty_trash`）も同じ部品（'delete' の予告・`ledger::remove_files`・`gc::sweep_parts`）で消す。
- **一括加工のジョブ**（`kind = 'batch'`、M14 段 4。`kura-core/src/edit/batch.rs`。意味は docs/editing.md §14.2、表は docs/data-model.md §4「一括加工（M14）」、ADR-190・192・193）：エンジンの部品のあるライブラリだけで動く（`LibrarySession` が登録する）。積む口は `edit::batch::start_batch`（レシピの文書の根と結び付けを入力に写し、同じトランザクションで対象の行 `batch_items` を pending で入れる。`JobManager::enqueue_then`）。同時に 1 本で、保存のジョブに譲り、解析・GC は一括に譲る。1 件ずつの保存の口（`edit::save::Saver`。M14 段 2）を、一括のプールのスレッドの数だけの働き手が並べて準備し（`prepare_graph`：頭の文書にレシピを継ぎ足して結び付けた文書。部品はトランザクション 2 で置く。頭の文書の読み込み・継ぎ足し・結び付けも一括のプールで行い、エディタのプレビューのプールを使わない）、ジョブのスレッドが 32 件か 1 秒ごとに区切りの同期（`EngineFactory::durability`。kura-mac は F_FULLFSYNC）を取ってから直列にコミットする（記録が行を書く。版の `job_id` は空）。一時停止・譲るは書き終えた分をコミットしてから止まり（準備の途中のものは落とし、行は pending のまま）、中止は見たときにすぐ残りの行を canceled にする（このあと落ちても、開き直した一括は残りを当てずに中止で終える）。待ち・一時停止のまま中止すると、一時停止で残した作業用の PCM も捨てる。強制終了は pending の行から続ける（`kura-devtools edit crash-loop --batch N [--save-as]` で確かめる。§13）。一括の［元に戻す…］（M14 段 5。`edit::batch::start_undo`）も同じ種類のジョブで（入力の向きが `undo`。レシピを持たない）、行は元の一括で中身を変えたアイテム（別名なら作ったアイテム）。上書きは一括の前の版へ戻し（前の版のファイルがあれば働き手が台帳の門を持ってそのままコミットし、なければ作り直してまとまりでコミットする）、別名は未編集の作ったアイテムをゴミ箱へ入れる（どちらも行と同じトランザクション）。一括の結果（`edit::batch::result`・`rows`）は行から読む。N → 1（M14 段 6。`edit::batch::start_merge`）も同じ種類のジョブ（入力の向きが `merge`）で、働き手に配らずに 1 本の単位として、並べるアイテムの今の中身を読んでスプライトシートを描き、新しいアイテム・来歴 `item_sources`・格子の設定・行を 1 つのトランザクションで書く（docs/editing.md §14.2「N → 1」）。
- 各ジョブはキャンセルトークンを持つ。外部プロセスはキャンセル時に SIGTERM、5 秒後に SIGKILL（編集のコーデックの ffmpeg（`tools::run_binary`）は 2 秒後に 1 回。docs/editing.md §9.8）。
- **子の起動の鍵**（M11 の 3 回目の確認 W1。ADR-164 (6)）：kura の本番のコード（kura-core・kura-mac・src-tauri）は、外部ツール・Chrome・mpv・SVG の働き手などの子をすべて `tools::spawn`・`tools::status`（プロセスで 1 つの鍵の中で `Command::spawn`。待つのは鍵の外）で起動する（`tools::run_with_timeout`・`run_streaming`・`run_binary` もこれを通る）。macOS の std はパイプを `pipe()` で作ってから別の呼び出しで FD_CLOEXEC を付けるので、鍵がないと、その間に別のスレッドが起動した子がパイプの端を受け継ぎ、パイプの相手の EOF が来なくなる。`tools` のテストが src を見張り（鍵の外の `.spawn()`・`.status()`・`.output()` を断る）、`kura-core/tests/spawn_lock.rs` が子の開いているファイル記述子で漏れがないことを確かめる。
- 進捗は `job://progress` イベント（`{ id, kind, state, progress, message, resultJson }`）を 200ms 以上の間隔で間引いて送る（状態の変わり目は間引かない）。
- ログは `logs/job-<id>.log` に書き、UI の「ログ」から開ける。

## 6. 取り込みパイプライン

```text
import_preview:  走査（walkdir）→ 対応拡張子で絞る → 種類別件数・合計サイズ
                 重複の見込み：(サイズ, 先頭と末尾 64KB の BLAKE3) で既存と照合（同じ取り込みの中の重なりも数える）
import_start:    ジョブとして実行
  1. 走査（隠しファイル、*.kuralib・*.photoslibrary などのパッケージ、シンボリックリンクは除く。
     名前の自然順に並べるので、再開しても同じ順になる）
  2. 500 件（または合計 1GB）ずつ、最大 6 並列で（ADR-21）
     a. staging/import-<job>-<n>.<ext> へ reflink（APFS クローン、異なるボリュームなら通常コピー）
     b. コピーした側の BLAKE3（1MB 以上は mmap で並列）。コピー後に取るので、名前と中身が必ず一致する（ADR-19）
     c. files/ab/cd/<hash>.<ext> へ rename（原子的。同じものがすでにあればコピーを消す）
     d. メディア情報（MediaBackend::probe）：幅・高さ・長さ・撮影日時・コーデック、音楽はアーティスト・アルバム・曲名、
        フォントは書体名など。OS のデコーダで読むので、バッチの前に処理中の印を付けてから a〜d を続けて並列に行う
        （§7 の「取り込み・ダウンロード・キャプチャの probe の印」。media::inflight::ProbeBatch。M11 の検証 S2）
  3. バッチごとに 1 トランザクションで：
     - 既存（同じハッシュ）なら、オプションのフォルダ・タグ・ユニットへの所属だけ追加して「重複」と数える
       （「何もしない」を選んだら所属も足さない。ゴミ箱にあれば戻す）
     - 新規なら items と所属を挿入
     - 再開位置と途中の件数を jobs.result_json に保存
  4. 新しいアイテムがあればサムネイルのジョブを積む（`ensure_queued`。プロキシの判定は M5）
  5. 結果（追加数・重複数・失敗数と明細）を result_json に
```

- 対応拡張子：画像 `jpg jpeg png apng gif webp aseprite ase psd psb svg heic heif avif tif tiff bmp`、動画 `mp4 m4v mov webm mkv avi`、音楽 `mp3 m4a aac flac wav aif aiff ogg opus`、フォント `ttf otf ttc woff woff2`、3D `glb`（M11）。それ以外はスキップして件数を報告する。
  - 拡張子・種類・MIME は kura-engine の形式の表（`codec::formats::FORMATS`）が正で、`import::kind` の `classify`・`mime_for`・`format_id` と kura:// の Content-Type はそこから引く（行を足すと取り込める形式が増える）。取り込み・ダウンロード・キャプチャは同じ `classify_file` を通す。
  - `.ase`・`.aseprite` は先頭のバイト（4 バイト目からのマジック 0xA5E0）で Aseprite かを見分け、違えば取り込まない（`.ase` は Adobe の色見本と拡張子が重なる）。スキップの件数に含め、理由を result_json の `rejected` とジョブのログに出す。
  - 種類の文字列（`items.kind`）は `MediaKind`（`FromSql`・`parse`）で読み、知らない値を既定の種類に落とさない。種類の表はフロントにも bindings の定数 `ITEM_KINDS`（順・キューに入るか・プロキシ・長さ）で出す。
- オプション：取り込み先フォルダ、フォルダ構成の再現、フォルダ名をタグに、ファイル情報からタグ（`アーティスト:`・`アルバム:`。撮影日・撮影地は付けない。ADR-30）、全件に付けるタグ、フォルダごとにユニット作成。
  - フォルダ構成の再現：ドロップしたフォルダを取り込み先に対応させ、その下にサブフォルダを作る（旅行2026/鎌倉 → 写真/2026 旅行/鎌倉）。取り込み先がなければ、ドロップしたフォルダ名でいちばん上に作る（ADR-24）。
  - フォルダ名をタグに：ドロップしたフォルダからファイルの親までの各フォルダ名（ADR-24）。
  - フォルダごとにユニット：末端フォルダ（下にフォルダを持たないもの）ごとに set ユニット（origin = import、並びはファイル名の自然順）。
  - ファイル名・フォルダ名・タグは NFC に正規化する（ADR-25）。
- 起動時の整合性チェック：`staging/` の残骸を削除。DB にあってファイルがないもの、ファイルがあって DB にないものを数えて設定画面に出す（自動では消さない）。設定の「いま確かめる」（`library_check`）も同じ `library::check_integrity` を通り、加えて items の台帳の行の ID の写し（`blob_id`）の食い違いを直し（M12）、GC の照合が合わずに残した版（`keptVersions`）と 7 日を過ぎた消し待ちの版（`overdueVersions`）を数える（M12 の段 3。問題には数えない。起動時は null）。
  - 取り込み中に落ちた場合、配置済みで DB に入る前のファイルは「DB にないファイル」として残るが、再開した取り込みがそのまま使う（内容アドレスなので置き直しは不要）。
- 動作確認：`cargo run -p kura-devtools -- import --library <path> [--create] <src>...` でコマンドラインから取り込める（強制終了の試験用。`check --library <path>` で件数と食い違いを表示）。

## 7. サムネイルとメディア情報（kura-mac・kura-engine）

- Swift ヘルパー（`crates/kura-mac/swift`、Swift 5 の言語モード）が C 互換関数を公開し、Rust から `extern "C"` で呼ぶ（swift-rs はビルド時のリンクにだけ使う）。書き先はどれも拡張子のない stem（`thumbs/ab/<hash>_l`・`_s`。kura-core の `media::ThumbTargets`）で、書いた形式の拡張子を足す（M11）。戻り値は 0 成功（サムネイルは JPEG を書いた）・1 扱えない形式・2 失敗・3 ジャケットなし・4 PNG を書いた：
  - `kura_image_thumbnails(path, out_l_stem, out_s_stem, 1600, 512, keep_alpha)`：ImageIO の `CGImageSourceCreateThumbnailAtIndex`（HEIC・RAW・AVIF も扱える。向きを反映）。`keep_alpha` が 0 でなく、元がアルファを持ち（`kCGImagePropertyHasAlpha` かアルファの列）、sRGB の premultipliedLast に描き直した長辺 1600 に透明な画素（α < 255）が 1 つでもあれば PNG を書いて 4 を返す（M11 の決定 3・4）。そうでなければ JPEG（品質 0.82）で 0。`MediaBackend::image_thumbnails`（`MacBackend`）はいつも `keep_alpha = 1`（`kura_mac::image_thumbnails_keep_alpha` と同じ）
  - `kura_font_thumbnails(path, samples, out_l_stem, out_s_stem, 1600, 512)`（M11）：CoreText。先頭のバイトで ttf・otf・ttc・woff・woff2 だけを読む。見本の字は `samples`（改行で区切った候補「永あAa」「Aa」）のうち書体がすべての字を持つもの（なければ字の番号 1 から形のある字を 4 つ）。正方形の透明の地に、形の範囲が幅の 80%・高さの 70% に収まる大きさで真ん中に、字の形だけのアルファ（グレーとアルファ、字は黒）で描いた PNG を書いて 4 を返す。色は表示の側が CSS の mask-image で付ける（`MediaBackend::font_thumbnails`・`kura_mac::font_thumbnails`）
  - `kura_video_thumbnails(path, at_sec, out_l_stem, out_s_stem, 1600, 512)`：AVFoundation の `AVAssetImageGenerator`（長さの 10% 地点。長さが分からなければ 1 秒）。いつも JPEG
  - `kura_audio_artwork(path, out_art, out_l_stem, out_s_stem, 1600, 512)`：AVAsset のメタデータからジャケット（元の画像を `art/`、縮小を `thumbs/` に。いつも JPEG）
  - `kura_probe(path, kind)` → JSON（`kura_free_string` で解放）：幅・高さ・長さ・撮影日時・コーデック・アーティスト・アルバム・曲名。`kind` は 0 画像・1 動画・2 音楽・3 フォント（M11。`{"codec": 形式, "font": {"family","style","fullName","postscriptName","glyphs","faces","variable"}}`。`MacBackend::probe(Font)`・`kura_mac::probe_font`）。知らない種類は NULL
  - `kura_reduce_transparency()` → bool
- `MediaBackend`（kura-core の trait。M11 の形）：`probe`・`image_thumbnails`（書いた形式 `ThumbFormat` を返す）・`video_thumbnails`（JPEG）・`audio_artwork`（`Option<ThumbFormat>`。ジャケットがなければ None）・`font_thumbnails`（PNG）。新しいメソッドには既定の実装を置かない（`ChainBackend`・`RoutedBackend`・`NoBackend`・`FfmpegBackend`・`MacBackend`・テストの偽物のすべてに書く。転送の書き忘れをコンパイルで見つける）。ffmpeg の道はいつも JPEG で、フォントは扱えない。
- メディア情報（`media::MediaInfo`）はフォントの `font`（書体名・スタイル・字の数・書体の数・可変か）と 3D の `model`（頂点・三角形・メッシュ・材質・テクスチャ・アニメ・スキン・ノードの数、大きさ（範囲の max − min）、作った道具、必須の拡張、描けない理由 `unsupported`）を持ち、`items.codec_info` の JSON の `font`・`model` に入れる（M11 の既定。フォント・3D の幅・高さは空）。フォントは取り込みの probe（CoreText）で、3D はサムネイルのジョブが kura-engine の glb の読み手で、見出しと JSON の塊だけを読んで数える（BIN は読まない）。
- 3D モデル（glb）の情報とサムネイルは kura-mac ではなく kura-engine の `model`（自前の読み手とソフトウェアの描画。SceneKit を使わない。M11 の決定 9。docs/editing.md §9.10）。描けないもの（必須の Draco・meshopt・知らない拡張・スキン）は情報だけ入れて `failed`（種類の絵）。
- SVG の文字を描くフォント（M11 の決定 12）：`kura_mac::pinned_options()` が、`/System/Library/Fonts` と `Supplemental` の ttf・otf・ttc を読み取り専用のボリュームなら mmap してエンジンの `SvgFonts` に渡す（文字を含む SVG を初めて読むときに作る。プロセスで 1 つを共通に使う。370 ファイル・787 書体で物理フットプリント +2.6 MiB）。`codec_set`・`full_codec_set` にはこれを渡す。unsafe は `src/fonts.rs` の写像の中だけ。
- **SVG を別のプロセスで読む**（M11 の決定 23。ADR-164。正本は docs/editing.md §9.5）：usvg・resvg には見積もりをすり抜けて数十秒〜数時間止まる形があり、どちらも中止を見ないので、アプリのコーデックの組（`MacEngineFactory::codecs`・kura-devtools の `app_codecs`）は固定の段の SVG のデコーダを、同じ識別子のまま kura-core の `codec_ext::svg_worker::SvgWorkerDecoder` に差し替える。形も値も、呼ぶたびにアプリ自身を `--kura-svg-worker` 付きで起動した子に頼む（環境変数を消す・新しいプロセスグループ。`tools::run_binary_kill`。起動は `tools::spawn` の鍵の中）。実行ファイルは起動のたびに kura-mac の `current_executable`（`proc_pidpath`。動いているアプリを移す・改名しても今の場所を返す。`std::env::current_exe` は起動したときのパスのまま）で求める（`WorkerCommand::own_exe`）。頼みと返事の先頭に親と子のビルドの印（`svg_worker::build_stamp`：SVG のデコーダの識別子・kura-core と kura-engine の版・ビルドの種類・CPU・フォントの有無と総称の書体）を入れ、子も親も照らす。子は `main` の最初で Tauri もログも始めずに `svg_worker::serve(&kura_mac::pinned_options(), ALLOC.meter())` を呼び、標準入力の頼みを 1 つ処理して終わる。時間の上限は形 2 秒・値 10 秒（超えたら子をグループごと SIGKILL して `Limit`）、ジョブの中止（ライブラリを閉じるとき）でも子を止める。子の起動は 1 回 約 5 ms。サムネイルは時間切れの SVG を ImageIO へ回さず `failed`（種類の絵）にし、解析は `too_large` にして先へ進む。起動できない・実行ファイルが分からない・別のビルドは、アイテムのせいではない一時的な誤り（`CodecMissing`。`svg_worker::is_unavailable`）で、サムネイル・解析のジョブはその SVG を失敗にせず（`pending`・`stale` のまま）、その回のほかの結果を書いてから、ジョブを失敗（`ToolFailed`。説明は理由と「アプリを動かしたまま移動・置き換えたときは開き直す」案内）にして止める。同じアイテムを拾い続けず、次にジョブが積まれたとき（ライブラリを開く・取り込む・解析を頼むなど）にやり直す。子の数は同時の呼び出しの数まで（サムネイルは一括のプールの並列）。子のメモリは予算の外で、入力の 16 MiB とエンジンの見積もりに加え、子の確保の総量の上限で抑える（ADR-164 (4)）：アプリの確保器 `kura_mac::ReturningAllocator` が目印（`svg_worker::AllocMeter`）を持ち、`main` が `serve(&kura_mac::pinned_options(), ALLOC.meter())` で渡す。働き手だけが数え、上限（エンジンの見積もりの口 `svg::PlanHook` で、木を作る前と描く前に見積もりから広げる）を超える確保を断る。断られた子は落ちるか読めないエラーを返し、親は `Decode`（「SVG を読むのにメモリを使いすぎます」）にする。
- 編集の Platform の段のコーデック（段 9。ADR-153）は、上の C 文字列の関数とは別の口（`swift/Sources/KuraMacC/include/kura_mac_ffi.h`、ABI の版 1）で呼ぶ：不透明なハンドルと 2 段の呼び出し（Swift が開いて形を返す → Rust が上限を確かめて確保 → Swift がそこへ書く）、状態の番号 0〜6（OK・扱えない・失敗・中止・誤った呼び出し・食い違い・上限。kura-engine の `codec::platform` と同じ値）、Rust が渡す文言のバッファ、中止のコールバック。Platform のコーデックの unsafe は `src/bridge.rs` だけ。詳しくは docs/editing.md §9.8。
- Swift のランタイムは OS のもの（`/usr/lib/swift`）を使う。リンクする実行ファイル（kura-mac のテスト、src-tauri、kura-devtools）の build.rs で rpath を足す。
- 形式ごとの試す順（`kura_mac::media_backend()`）：flac・ogg・opus・mkv・webm・avi は ffmpeg / ffprobe を先に、それ以外は macOS を先に。前の実装が「扱えない形式」と答えたときだけ次を試す（ADR-32）。
- ffmpeg / ffprobe は `/opt/homebrew/bin` → `/usr/local/bin` → PATH の順で探す（`kura_core::tools`。設定での上書きは M8）。外部プロセスは時間制限付きで動かす。
- サムネイルのジョブ（`media::ThumbnailHandler`）：`thumb_state = 'pending'` を新しい順に 64 件ずつ取り出し（`idx_items_thumb_pending`）、なくなったら `'stale'`（作り方が変わったので、今の絵を出したまま作り直すもの。`idx_items_thumb_stale`）を取り出す。M1 で取り込んだものは、ここで probe して幅・高さなどの空欄（と 0。ImageIO は SVG を 0×0 と読む）を埋める。ジャケットのない音楽は `failed`（グリッドでは音楽の絵を出す。ADR-34）。
  - **道の割り振り**（M11 の決定 3。純粋な関数 `media::thumb_route`）：

    | 形式 | 道 |
    |---|---|
    | png（apng）・gif・webp・aseprite（ase）・psd（psb）・svg | エンジン（`media::engine_thumbs`。kura-engine のコーデックの組で読む） |
    | jpeg・heic・heif・avif・tiff・bmp（形式の表にない画像も） | ImageIO（アルファを保つ。`MediaBackend::image_thumbnails`） |
    | ttf・otf・ttc・woff・woff2 | CoreText（`MediaBackend::font_thumbnails`） |
    | glb | kura-engine の `model`（ソフトウェアの描画。`media::engine_thumbs`） |
    | 動画・音楽 | 今までの道（AVFoundation・ffmpeg） |

  - **エンジンの道**：ジョブのスレッド（プールの外）で 1 件ずつ形を読んで（`shape_path_monitored`。別のプロセスで読む SVG の子はジョブの中止で止める。glb は見出しと JSON の塊）見積もり、同時の確保が 256 MiB（M11 の決定 2。`INFLIGHT_CAP`。予算の全体のほうが小さければそちら）に収まる小分けにして（順は保つ。1 件で 256 MiB を超えるものは 1 件だけの小分けにし、同時の確保はその 1 件の分になる。予算の全体を超えるものは確保で断られて ImageIO の道へ回る）、一括の予算（`Class::Bulk`）から確保してから、実行の場（`EngineServices`）の一括のプール（`kura-edit-bulk-*`）の中でアイテムを並べて描く。サムネイルのプール（`kura-thumb-*`）の中ではエンジンを呼ばない。先頭のフレームをキャンバスに置き（offset の外は透明）、Box で長辺 1600・512 に縮める（拡大しない。ドット絵の拡大は表示の側）。長辺 1600 に透明な画素があれば PNG（`compression: fast`）、なければ JPEG（品質 82。Rgb8 に落として書く）。色の ICC は引き継ぐ（グレーのものは捨てる）。値が 1 GiB を超えるもの・`Limit`・`Unsupported`・読めないもの・予算に収まらないものは ImageIO の道へ回し、理由をジョブのログに残す（aseprite・svg は ImageIO も読めないので `failed`）。ただし SVG の時間切れ（「SVG を読むのに時間がかかりすぎます」）は回さずに `failed`。glb は描けなければ `failed`。見積もりの小分けは `media::engine_thumbs::{image_estimate, model_estimate}`。エンジンの部品はライブラリを開いただけでは作らず、エンジンの道のアイテムに最初に出会ったときに作る。
  - **書き方**：OS の道はサムネイルのプールで CPU コア数の並列。結果は 1 トランザクションで書き、書いたら `thumb_rev` を +1（URL の `?r=`）。UPDATE は `WHERE id = ? AND hash = ?`（読んだあとに中身が変わっていたら書かない）。書いたら別の形式の古いファイルを消す（`ThumbTargets::remove_others`）。`stale` を作り直せなかったときは、前の絵のまま `ready` に戻す（`thumb_rev` は変えない）。`kura://…/thumb/{hash}/{s,l}` は png、jpg の順に探す（§4）。
  - **作り方の指紋**（settings の `'thumbs.plan'`。`media::route::sync_plan`）：形式の表の行ごとの作り方の名前（`engine-thumbs/1`・`imageio-alpha/1`・`imageio/1`（jpeg）・`coretext/1`・`model-kura-render/1`・`video/1`・`audio/1`）。ライブラリを開くとき（ジョブを動かす前に）前回と比べ、変わった形式の `ready` を `stale` に、`failed` を `pending` に戻す。指紋のないライブラリ（M10 まで）は「画像はすべて ImageIO の JPEG、フォント・3D は作らない」と比べる（png・gif・webp・aseprite・psd・svg・heic・heif・avif・tiff・bmp とフォント・3D が作り直しになり、jpeg・動画・音楽は変わらない）。指紋が変わったときだけの全件の走査（10 万件の seed で png・heic の 46,860 件を stale にして 70ms）。
  - **作っている途中の印**（critic 8。`media::inflight`）：OS のデコーダ（ImageIO・CoreText・AVFoundation）とエンジンの Platform の段はアプリのプロセスの中で動くので、壊れたファイルでプロセスごと落ちうる。作る前に作っているアイテムを settings の `'thumbs.inflight'`（`{solo, ids}`）に書き、結果と同じトランザクションで消す。開くときに残っていれば、まとめての印（64 件）は疑わしいもの（`'thumbs.suspects'`）にして 1 件ずつ・1 件だけの印で作り直し、1 件だけの印のアイテムは `failed`（`stale` は前の絵のまま `ready`）にして先へ進む（同じファイルで落ちるのは多くても 2 回）。開く道は `media::prepare_on_open`（印の片付け → 指紋 → pending・stale・疑わしいものがあればジョブを積む）。
  - **取り込み・ダウンロード・キャプチャの probe の印**（M11 の検証 S2。`media::inflight::ProbeBatch`）：取り込みの probe（CoreText のフォント・ImageIO・AVFoundation）も同じプロセスで読むので、印がないと、落ちたジョブが次の起動で同じ範囲をやり直して同じファイルで落ち続けた（CoreText の読み込みを abort に差し替えると、開くたびに落ちた）。ファイルはまだアイテムでないので取り込み元のパス（取り込みの再開・ダウンロードのやり直しで同じになる）で覚え、バッチ（500 件）の前に、まとめて読むファイルのパスをジョブごとの印として settings の `'probe.inflight'`（`[{job, solo, paths}]`）に書いてコミットし、コピー・ハッシュ・配置・読み取りを続けて並列に行い、結果を書くトランザクションで消す（`settle_probes`）。開くときに残っていれば（サムネイルの印と同じ `inflight::recover`）、まとめての印のファイルは `'probe.suspects'` にして次に 1 件ずつ・1 件だけの印で読み、1 件だけの印のファイルは `'probe.crashed'` にしてもう読まない（情報なしで入れ、サムネイルは `failed`。作り終えた絵は変えない）。同じ差し替えで、落ちるのは 2 回で止まり、3 回目からは開ける。同じファイルで落ちるのは多くても 2 回。印の書き込みはバッチごとに 1 回で、取り込みの速さは変わらない（4,000 件の JPEG で直す前 7,030〜7,270 件/秒・直したあと 7,050〜7,220 件/秒）。
  - **キャッシュの容量**（M11 の決定 4 で ADR-122 を広げる）：`library_cache_usage`（§3）がサムネイル（`thumbs/` と `art/`）・波形（`peaks/`）・アニメ（`anim/`）のファイルを別々に数える（`media::usage`。1 段目のフォルダを最大 8 本のスレッドで。10 万件の seed のサムネイル 21 万個で 251〜328ms（温まった状態））。
- 目標：画像サムネイル 50 枚/秒以上（NFR-04）。実測は §13。M11（`bench thumbs-job`）：PNG の多い組（`assets --bench 24`：2048² のアルファ付き PNG・3000×2000 の不透明な PNG・JPEG を 24 枚ずつ、64² のスプライト 96 枚の 168 件）で 105〜112 枚/秒。大きな透過 PNG だけ（48 件）では 31 枚/秒（同時の確保 512 MiB なら 46 枚/秒）で、エンジンを使わない（M10 の ImageIO の JPEG）と 194 枚/秒。大きな透過 PNG の多いライブラリでは NFR-04 を下回る（M11 の決定 2。判定の範囲は requirements.md の NFR-04）。
- **大きな確保を OS へすぐ返す確保器**（M11。ADR-163。`kura_mac::ReturningAllocator`）：アプリ（src-tauri）と kura-devtools の `#[global_allocator]`。1 MiB 以上の確保だけを `mmap` で取り、解放したら `munmap` ですぐ返す。それより小さいもの（エンジンの 256² のタイル・音声のブロックなど）と、ページより大きな揃えは今までどおり `System`（libmalloc）。どちらの道かは `Layout` の大きさと揃えだけで決まる（解放・取り直しでも同じ `Layout` が渡るので目印を持たない）。`mmap` の領域は 0 で埋まっているので、0 で埋めた確保は書かない。macOS 以外は `System` のまま。確保の量を数える目印（`svg_worker::AllocMeter`）も持ち、SVG の働き手のときだけ数えて上限を付ける（ADR-164 (4)。アプリの本体は確保ごとに旗を 1 度読むだけ）。
  - 理由：解析・エンジンのサムネイルは数 MB〜数百 MB を確保しては捨てる。libmalloc は解放した大きな領域（large cache）を使い回し用に抱えたままにし、ジョブのあとも 150 秒たってアプリ 588 MB（うち空の MALLOC_LARGE 445 MB）・合計 712 MB のまま、NFR-07 の 500 MB に戻らなかった。`malloc_zone_pressure_relief` でも 48 KB しか返らない。large cache を切る設定（環境変数 `MallocLargeCache`）は文書にないので使わない。確保器を入れたあとは、ジョブのあとアプリ 124 MB・合計 253 MB に戻り、解析の速さは −1.6%（誤差の範囲。§13 の M11 の実測）。
  - 1 MiB より小さい確保の抱え込み（M13 段 7。利用者の決定。ADR-183。docs/editing.md §12.10）：音声のチャンク（1 チャンネル 256 KiB）は libmalloc の道なので、エディタの裏の仕事・音声の保存のように窓ごとに確保しては捨てると、解放した領域を libmalloc が抱える（`mem_smoke` の通しが見積もりを上回る）。アプリは libmalloc の設定 `MallocSpaceEfficient=1`（解放した領域をすぐ OS へ返す）で動く：`src-tauri/Info.plist` の `LSEnvironment` で渡し（LaunchServices の起動だけに効くので `pnpm tauri dev` には効かない。環境を消さずに起動する子（サムネイル・プロキシの ffmpeg、yt-dlp・gallery-dl、Chrome、mpv）は受け継ぎ、環境を消して起動する子（ffmpeg のコーデックの段、SVG の働き手）は受け継がない）、kura-devtools は付けて自分を起こし直し（計測をアプリに合わせる。比べるときは値を `0` にして起動する）、`mem_smoke` の子にも付ける。`man malloc` にない設定で、上の `MallocLargeCache` を使わなかった理由と同じ弱みがある（Apple が変えれば効かなくなる。動きは変わらずメモリが増えるだけで、`mem_smoke` の見積もりとの照らしが落ちて気づく）が、効きが大きいので利用者の決定で使う。比べ（2026-11-06、release・M4 Max・ロード 4〜5。「なし → あり」）：`mem_smoke` の通しは 60 分のエディタ 187〜257 → 97 MiB、保存は FLAC 163 → 25.5・ogg 196 → 34.5・WAV 158 → 25.4 MiB（判定の余裕 96 MiB を外した）。代償は、5 分の曲の gain の手 p50 2.35 → 5.2〜6.1 ms・正規化 2.42 → 5.4〜6.2 ms（解放したチャンクのページを 0 で埋め直す）、60 分のエディタの gain 5.4 → 6.2〜6.4 ms、裏の仕事は約 1 割（波形の段 648 → 730 ms）、保存は 5〜12%（FLAC 29 → 30〜31.5 秒・ogg 15.3 → 17.1〜17.6 秒・WAV 4.05 → 4.42 秒）、1 回の区切りの最大は 41.1 → 41.3〜41.6 ms。画像は pixel-nearest の p50 が 12.3 → 13.4〜13.8 ms のほかは変わらない。退けた案：`malloc_zone_pressure_relief`（macOS 26 で 0 バイトしか返さない。256 KiB を 128 個解放して 32 MiB を抱えたまま）、`LARGE` を 256 KiB に下げる（通し 152〜167 MiB・保存 84〜116 MiB で設定より多く、1 回の区切りの最大が 70〜88 ms に延びる。ロード 14〜17 の中の測り）。
  - `#[global_allocator]` を置くのはアプリと kura-devtools の `main.rs` だけなので、kura-core・kura-engine・kura-mac などのテストは libmalloc のまま。メモリを測るもの（`bench analyze`・`bench thumbs-job`、kura-devtools のテストの `mem_smoke` の子）は kura-devtools の中なので、アプリと同じ確保器で測る。

## 8. 再生とプロキシ

- 再生は WKWebView の `<video>` / `<audio>` / `<img>` で行う（デザインを崩さないため）。
- 起動時に `canPlayType` で再生可能な形式の表を作って Rust に渡す。取り込み時に ffprobe の結果と照合し、`proxy_state` を決める。
- 再生できない形式はプロキシを作る：
  - コーデックが対応済み（例：mkv に入った H.264 / AAC）→ `ffmpeg -c copy` で mp4 に入れ替え（数秒）
  - それ以外 → VideoToolbox でハードウェアエンコード（`-c:v h264_videotoolbox` など）、音声は AAC 256kbps
- プロキシ作成中・失敗時は「外部プレイヤー（mpv または QuickTime Player）で開く」を出す。

### 8.1 実装（M5）

- **再生可否の表**：フロント（`src/features/player/support.ts`）が「入れ物（mp4・webm・ogg・mp3・flac・wav・aiff・aac）× ffprobe のコーデック名」ごとに `canPlayType` を調べ、空でなければ再生できるとする。表はアプリのメモリに持ち、ライブラリを開くたびに渡す。表の指紋を `settings` の `playback.support` に記録し、変わっていれば `not_needed` / `pending` / `failed` の動画・音楽を `unknown` に戻す（ADR-61）。
- **判定**（`kura_core::playback::support::plan`、純粋関数）：入れ物は拡張子で決める（mov・m4v・m4a は mp4、opus は ogg、mkv・avi などは「その他」）。元の入れ物で映像・音声とも再生できれば `not_needed`。そうでなければ `pending` で、プロキシ（mp4）では mp4 で再生できるストリームはコピー、できないストリームだけ変換する（ADR-63）。映像も音声もなければ `failed`。動画・音楽（`video`・`audio`）以外の種類（画像・フォント・3D）はプロキシを作らない（取り込み時に `not_needed`、ADR-65。M11 で種類を足したので「画像は」から広げた。プロキシの SQL は `+kind IN ('video','audio')`、表の制約 `items_proxy_av`）。
- **プロキシのジョブ**（`kind = 'proxy'`、同時に 1 つ）：取り込みのあとに積む。`unknown` を新しい順に 16 件ずつ ffprobe（4 並列）で判定し、`pending` を 1 件ずつ作る。再生キューの今と次 3 件（`proxy_request`）を先に処理する。一時ファイル（`.mp4.part`）に書いてから置き換え、一時停止・中止・アプリの終了では ffmpeg を止める（`pending` のまま残り、次回に続きから）。ffmpeg の進み具合が 2 分止まったら失敗にする。ffmpeg がなければ何もしない（`unknown` のまま、元のファイルで再生を試す）。
- **ffmpeg の引数**：`-map 0:<映像> -map 0:<音声>`（ジャケット・字幕・データは落とす）、コピーは `-c copy`（HEVC は `-tag:v hvc1`）、映像の変換は `h264_videotoolbox -b:v 5M/10M/30M（720p/1080p/それ以上）-pix_fmt yuv420p -allow_sw 1`、音声の変換は `aac -b:a 256k`、`-movflags +faststart -f mp4`。
- **再生できなかったとき**：`not_needed` / `unknown` のものが再生エラーになったら `proxy_request(force)` で `pending` に戻し、判定が「不要」でもすべて変換する。プロキシでもだめなら「外部プレイヤーで開く」「もう一度変換する」を出す（ADR-64）。
- **配信**：`/play/{hash}` はプロキシがあればプロキシ、なければ元ファイル。作り直したプロキシは `?a=<回数>` を付けて読み直す。`.opus` は `audio/ogg` で配る（ADR-73）。
- **再生**（`src/features/player/engine/PlaybackController.ts`）：キューを順に再生するだけ（playlists.md §6）。`<video>` はシアターに置いたものを使い、BGM 用の `<audio>` 2 つと先読み用の要素はコントローラが作る。シアターは再生中ずっと DOM に残し、ミニプレーヤーのときは隠す（ADR-71）。ウィンドウが隠れても止まらないよう、WebView のバックグラウンドの抑制を切る（§11、ADR-72）。

### 8.2 プレイリストの再生（M6）

- **キュー**（`kura_core::playlist`）：`play_queue` がプレイリスト・選択・開いている一覧からエントリを作り、`resolve`（DB から読んだスナップショットを展開）→ `build_queue`（純粋関数、playlists.md §5）でスロット列にする。プレイリストはシードと smart の並びを保存するので書き込みのトランザクションで作る（ADR-79・84）。
- **フロント**：`PlaybackController` は受け取ったキューを順に再生するだけ。シャッフル（S）・並べ直す・リピートの全体で先頭に戻るときは、`play_queue` にもう一度頼んで作り直す（`startItem` で今のアイテムを先頭に、`reseed` で新しいシード）。ユニット単位のときはキューの `groups` / `groupIndex` で「ユニット 3 / 12 · 2 / 10」・⇧← ⇧→・キューの折りたたみを出す。
- **再開**：プレイリストの再生中は位置を 5 秒ごと・スロットが変わったとき・閉じたときに `playlist_save_state` で保存する（ADR-86）。

## 9. ダウンロード

| 段階 | 内容 |
|---|---|
| 判定 | URL のホストからツールを選ぶ。youtube.com / youtu.be / nicovideo.jp / soundcloud.com など → yt-dlp。pixiv.net / x.com / 各種 booru など → gallery-dl。ユーザー定義の規則（正規表現 → ツール＋追加引数）を優先 |
| 実行 | `staging/dl-<job>/` に保存。download-archive は `archives/` に置き、再取得を防ぐ |
| 進捗 | yt-dlp は `--newline` と `--progress-template` で 1 行ずつ機械可読に、gallery-dl はファイル完了ごとに数える（引数は実装時に各ツールの `--help` で確認） |
| メタデータ | yt-dlp は `--write-info-json`、gallery-dl は `--write-metadata` |
| 登録 | 取り込みパイプラインに渡す。タグ化：投稿者 → `投稿者:<名前>`、pixiv の作者 → `作者:<名前>`、各サイトのタグ → タグ、タイトル → title、URL → source_url、投稿日 → captured_at |
| ユニット | 複数ファイルの投稿は投稿ごとに set ユニット。再生リストは設定に従う |
| 認証 | Cookie は「Firefox から読む」を推奨（Safari・Chrome も選べるが、キーチェーンや権限の確認が出る）。pixiv は gallery-dl の OAuth（`gallery-dl oauth:pixiv`）を、手順を表示してユーザーにターミナルで実行してもらう |
| ツールの場所 | `/opt/homebrew/bin` → `/usr/local/bin` → 設定値の順に探す。見つからなければ `brew install yt-dlp gallery-dl deno ffmpeg` を案内 |
| 更新 | 「更新を確認」で `yt-dlp -U`（Homebrew 版なら `brew upgrade` を案内） |

### 9.1 実装（M7）

- **判定**（`kura_core::download::detect`、純粋関数）：規則（正規表現）→ ホストの表（youtube・niconico・soundcloud・vimeo・twitch・bilibili・tiktok・bandcamp は yt-dlp、pixiv・fanbox・x・bluesky・misskey・instagram・tumblr・deviantart・artstation・imgur・reddit・各種 booru は gallery-dl）→ 表にないホストは yt-dlp の汎用。YouTube の再生リストのページは中の動画をまとめて、再生リストの中の 1 本の URL は `--no-playlist`。
- **ジョブ**（`kind = 'download'`、同時に 2 つ）：`staging/dl-<job>/` にツールで取得し、終わったら作業フォルダのメディアのファイルを取り込みと同じ方法で配置して、1 つのトランザクションで登録する（ADR-92）。進捗は `KURA` のタブ区切りの行（ADR-93）。一時停止・中止はプロセスグループごと止める（ADR-94）。子プロセスの PATH には指定した場所と Homebrew の場所を足す（yt-dlp が ffmpeg・deno を、gallery-dl がうごイラの変換に ffmpeg を見つけられるように）。
- **yt-dlp の引数**：`--newline --color never --progress --progress-delta 0.5 --no-mtime --write-info-json --progress-template … --print before_dl:… --print after_move:… -o %(id)s.%(ext)s -P <作業フォルダ> --download-archive archives/yt-dlp.txt --ffmpeg-location <ffmpeg> --js-runtimes deno:<deno> -S res,ext:mp4:m4a`（画質・音声のみは ADR-97）、Cookie は `--cookies-from-browser`。
- **gallery-dl の引数**：`--no-colors --write-metadata --no-mtime --ugoira mp4 -D <作業フォルダ> --download-archive archives/gallery-dl.sqlite3 --Print prepare:… --Print after:… --Print skip:…`、Cookie は `--cookies-from-browser`。pixiv は `gallery-dl oauth:pixiv` を一度ターミナルで実行してもらう。
- **登録**（`download::meta`・`register`）：ADR-96。タグは `item_tags.source = 'download'`、ユニットは `units.origin = 'download'` と URL、`remote_sources` にサイト・ID・ページ番号。
- **ツールの場所**：`kura_core::tools::find` は app.json の指定 → `/opt/homebrew/bin` → `/usr/local/bin` → PATH の順。ffmpeg・ffprobe・mpv の場所の指定もプロキシ・外部プレイヤーに効く。
- **再ダウンロード**（ADR-132）：`download_detect` が `download::history::find_previous` でダウンロードのジョブの履歴から同じものを指す URL を探す（`target_key`：YouTube は動画・再生リストの ID、ほかはホスト（`www.`・`m.` を除く）・パス・追跡用を除いたクエリ。twitter.com は x.com）。ライブラリに入れたことのあるジョブのいちばん新しいもの、なければ取得済みとして飛ばしたジョブ。見つかれば画面が「スキップして追加」「再ダウンロード」を聞く。再ダウンロードのジョブ（入力の `redownload`）は、`--download-archive` に作業フォルダの中の空の記録（`.kura-archive.txt`・`.kura-archive.sqlite3`）を渡し、ツールが終わったら（失敗でも）その中身をふだんの記録に足す（`archive::merge`。重複は足さない）。一時停止から再開したときは、その記録で取り終えたものを飛ばす。

## 10. キャプチャ

- **ルールで自動キャプチャ**：インストール済みの Google Chrome をアプリ専用のプロファイル（`~/Library/Application Support/<bundle id>/capture-profile`）でヘッドレス起動し、DevTools（CDP）で操作する。CDP のクライアントは小さな自作のもの（ADR-104。当初は chromiumoxide）。WebSocket も M16 段 9 から自作の `capture::ws`（RFC 6455 のクライアントの握手と SHA-1・マスク・分割・ping・close、フレーム 16 MiB・メッセージ 64 MiB まで。ADR-226。前は tungstenite）。
  1. ルールの `viewport_width` で開く → `wait_ms` 待つ（または対象セレクタの出現）
  2. `hide_selectors` を非表示にする
  3. `scroll_times` 回スクロールして遅延読み込みを発火させ、先頭に戻す
  4. `element`：対象要素の範囲を clip して撮影。`full_page`：`captureBeyondViewport` でページ全体。`viewport`：表示範囲
  5. PNG を staging に保存 → 取り込み（タグ `キャプチャ`、`サイト:<ホスト>`、source_url）
- **ログイン**：「ログイン用に開く」で同じプロファイルの Chrome を画面ありで起動し、ユーザーにログインしてもらう。開いているページはそのまま撮れる（ADR-111）。
- **見たままキャプチャ**：アプリ内の別ウィンドウ（WebviewWindow）でページを開き、ボタンで WKWebView の `takeSnapshot` を呼んで表示範囲を保存する（v1 は表示範囲のみ）。

### 10.1 実装（M8）

- **ルール**（`kura_core::capture::rules`）：`capture_rules` の CRUD と並べ替え。URL パターンの `*` は `/` を含む任意の文字列（大文字小文字は区別しない）。URL の欄ではキャプチャのルールをダウンロードより先に見る（ADR-105）。
- **ジョブ**（`kind = 'capture'`、同時に 1 つ）：Chrome を `--headless --remote-debugging-port=0` で起動 → プロファイルの `DevToolsActivePort` の 127.0.0.1 に接続 → 新しいページを作って手順 1〜4（`capture::shoot`。ADR-108）→ Chrome をプロセスグループごと止める → PNG を取り込みと同じ方法で配置して登録（`item_tags.source = 'capture'`、`source_site = 'capture'`）。ルールの `last_run_at` / `last_status`（`ok` / `failed`）も記録する。ログイン用の Chrome がプロファイルを使っていれば撮らない。
- **ログイン用の Chrome**（`capture::login`）：DevTools を 127.0.0.1 の空いているポートで開いて起動し、アプリがつないだまま持つ（`AppState`）。前面のタブを `shoot_live`（読み込み・画面の大きさを変えず、隠す要素は撮るあいだだけ）で撮り、その場で登録する。アプリを終えるとき・「閉じる」で閉じる（ADR-111）。
- **⌃⌥⌘C**（`src-tauri/src/shortcut.rs`）：`tauri-plugin-global-shortcut` で、ログイン用の Chrome を開いたときに登録し、閉じたとき（「閉じる」・Chrome が閉じられたのを `capture_login_status` で見つけたとき）に外す。押されたら別のスレッドで、前面のアプリのプロセス（kura-mac の `frontmost_pid`。NSWorkspace）がログイン用の Chrome か確かめ、`capture_login_snapshot` と同じ処理で撮る。シャッター音・エラーの音（kura-mac の `play_capture_sound`。NSSound）を鳴らし、`capture://login-shot` で画面に知らせる（ADR-112）。
- **見たままキャプチャ**：`browser_open` でラベル `capture-browser` のウィンドウを開く（アプリの権限なし、http / https だけ）。`browser_snapshot` で Swift の `kura_snapshot_webview` が PNG を書き、その場で登録する（ADR-109）。
- **セキュリティ**：ADR-107。
- **確認**：`cargo test -p kura-core capture -- --ignored` で、127.0.0.1 の小さなページを本物の Chrome で撮る（ヘッドレスの要素のみ・ページ全体・表示範囲と、ログイン用の Chrome の開いているタブ）。

## 11. ウィンドウと macOS 固有の設定

- `tauri.conf.json` のウィンドウ：`titleBarStyle: "Overlay"`、`hiddenTitle: true`、`trafficLightPosition: { "x": 25, "y": 35 }`（サイドバーの中に信号機を置く）、`minWidth: 960`、`minHeight: 600`。
  - 信号機の位置は macOS 26 で実測して決めた。ネイティブの信号機は直径 14px・間隔 23px で、モックの絵（12px・20px）と寸法が違うため、1 つ目の左端（x=25）と縦の中心（y=33、サイドバー先頭の 24px 行の中央）をモックに合わせている。`y` と実際の上端の関係は「上端 = y − 9」。
- **main の移動の制限**（M11）：main を kura:// の SVG などへ移すと、そのページのスクリプトから invoke が通ってしまう（M11 の調べで実測）。そこで main の窓は `tauri.conf.json` では `"create": false` にし、setup の最後（`AppState` を manage したあと）で `navigation::create_main_window` が `WebviewWindowBuilder::from_config`（Tauri が設定の窓を作るときと同じ口なので、上の属性はそのまま）に `on_navigation` を付けて作る。許すのはアプリの origin の中だけ（`tauri build` は `tauri://localhost`、`tauri dev` は devUrl の origin。判定は kura-core の `AppOrigin::allows_navigation`）で、kura:// ・ほかの http(s)・`about:`・`data:`・`blob:`・`file:` は止めてログ（warn）に残す。WKWebView は iframe の読み込みにも同じ判定を呼ぶので、枠も開かない（`frame-src 'none'` と重ねる）。アプリ内ブラウザ（`capture-browser`）は別の窓で、http(s) だけを許す（§10.1）。
- ガラス表現は CSS の `backdrop-filter` で行う（`docs/decisions.md` ADR-12）。ウィンドウの透明化・private API は使わない。ネイティブの `NSGlassEffectView` は M9 で試作して見送った（ADR-124）。
- 「透明度を下げる」がオンなら `<html data-reduce-transparency="true">` を付け、ガラスを不透明な面に置き換える。
- ファイルのドラッグ＆ドロップは `getCurrentWebview().onDragDropEvent` で受ける（`enter` で重ね表示、`drop` で取り込みシート）。
- フルスクリーン（M9 のあと。ADR-128）：シアターのボタン・F・緑のボタン・メニューのどれでも、ウィンドウの大きさの変化で状態を読み（`watchFullscreen`）、シアターの右のパネルを閉じる・戻す。出入りが終わったら kura-mac の `keep_webview_focus_on_fullscreen` が WKWebView にキーボードのフォーカスを戻す（そうしないと esc などが届かない）。
- 窓を閉じるときの画像エディタの未保存の見張り（M12）：エディタに保存していない変更（応えの来ていない手も）がある間だけ、フロントが main の窓の `onCloseRequested` を受けて閉じるのを止め、「編集を保存しますか？」のシートを出す（`editorSave.ts` の `watchWindowClose`）。答えが出たら（［保存しない］は下書きを捨て終えてから、［保存］は保存が終わってから）受け口を外して `destroy()` で窓を壊す（閉じる要求の受け口があると Tauri は窓を閉じないため）。そのために main の窓の権限（`capabilities/default.json`。main だけ）に `core:window:allow-destroy` を足した。⌘Q（アプリの終了）は止めず、Rust がエディタを閉じるときに置く下書きで次に戻せる。
- `backgroundThrottling: "disabled"`（M5）：既定では、ウィンドウがほかのウィンドウに隠れると WebKit が動画の再生開始や CSS アニメーションを止め、再生キューが動画のところで止まる。メディアプレーヤーなので隠れていても再生を続ける（ADR-72）。
- メニューバーはフロントで組む（`src/app/appMenu.ts`）。文言は ja.ts。「すべてを選択」（⌘A）だけは自前の項目で、入力欄なら文字、それ以外は一覧のすべてを選ぶ（ADR-76）。Kura の操作の項目は、押すとそのキーのイベントをフォーカスのある要素から送る（`replayKey`）ので、キーの処理と同じ条件で動く。表示形式・まとめて表示のチェックとサイドバーの項目の文字は、表示の設定に合わせて書き換える（ADR-116）。「項目 › ドット絵として表示 ▸」（M11）はキーを送らず、一覧で選んでいる画像に直接当てる（`pixelArtMenu.ts` の `applyPixelArtToSelection`。右クリックの ▸ と同じ当て方）。▸ の無効とチェックは、選択・表示・一覧のキャッシュの変化を 100ms にまとめて合わせ直す（`pixelArtSyncer`。ADR-160 (3)）。アプリの言語は `src-tauri/Info.plist` で日本語と宣言し、OS が出す文言も日本語にする（ADR-77）。
- 署名は個人利用なのでアドホック署名（`bundle.macOS.signingIdentity: "-"`）。App Store には出さない。
  - リリース（M9。ADR-123。0.2.0 は ADR-210、0.3.0 は ADR-229）：`pnpm tauri build` で `target/release/bundle/macos/Kura.app` と `bundle/dmg/Kura_<版>_aarch64.dmg` ができる。`codesign -dv` は `Signature=adhoc`（flags adhoc,runtime）、`codesign --verify --deep --strict` は通る。公証はしないので `spctl --assess` は rejected になる。
  - 自分の Mac でビルドしたものは隔離の属性が付かないので、`/Applications` にコピー（`ditto`）すればそのまま開ける。ほかの Mac へ dmg で渡すと Gatekeeper に止められるので、システム設定 › プライバシーとセキュリティの「このまま開く」で開く。
  - 新しい版で既存のライブラリを開くと、足りないマイグレーションを当てる（M9 は 0005、M11 は 0007〜0009）。当てる前に空きを確かめてバックアップを作り（§14）、300ms を超えたら「ライブラリを更新しています」を出す（§3）。当てたあとは前の版では開けない（「新しい版の Kura で作られています」）。
- 書類・デスクトップ・ダウンロードを「ファイルを選択」で開くと macOS の許可ダイアログが出る。ドラッグ＆ドロップした項目は許可なしで読める。

## 12. 状態管理（フロント）

- Zustand のストアを機能ごとに分ける：`libraryStore`（開いているライブラリ・検索結果の ID 列）、`viewStore`（選択・表示の設定）、`itemCache`（ID → 詳細の LRU）、`playerStore`（キュー・現在位置・再生状態）、`jobsStore`（イベントで更新）。
- 検索結果の ID 列は `Uint32Array` で保持する。
- ジャスティファイ配置は「行の高さ目標・コンテナ幅・各アイテムの縦横比」から行分割を計算する純粋関数（`src/features/library/layout/justify.ts`）にし、テストする。縦横比は `items_query_ids` が ID と一緒に全件分返すので、詳細を取得する前に全体の高さと行分割が決まる（音楽は 1.0、不明は 1.0 として扱う）。
- `itemCache` は 4,000 件の LRU（アイテムとユニットで 1 つずつ）。見えている行の ID を 200 件ずつまとめて `items_get`・`units_get` する。編集したものは捨てずに取り直す（届くまで前の内容を出す）。取り込み中の一覧の取り直しは 1 秒、サムネイルのイベントでの取り直しは 0.5 秒（`pending` と作り直し中の `stale`）、解析のイベント（`analyze`）での取り直しは 1 秒（`analysisState` が `pending` のアイテムと表紙）にまとめる。取り直して中身が変わらなければ前の行のまま（描き直さない）。
- サムネイルを出す所はすべて `components/MediaImage`（M11）：`thumbUrl` に `thumbRev` を付け、`stale` も今の絵を出し（あるかは `hasThumb`）、解析で透過と分かった画像に市松模様、ドット絵を広げるときだけ最近傍（プレビューは装置の画素の整数倍）、フォントは mask で色を付ける（docs/design.md §3.1）。アニメの画像は、シアターとクイックルックで元のファイルを `<img>` に置かない（WebKit が回すので、`stillOriginal` で大きいサムネイルにする）。`thumbUrl` を呼ぶのは MediaImage だけで、`media.test.ts` がほかのファイルでの呼び出し・`kura://` の組み立て・`thumbState === 'ready'` だけの判定を見張る（.claude/rules/frontend.md）。
- **種類**（M11）：種類の型・並び・述語（キューに入るか・長さを持つか）は `src/ipc/kinds.ts` だけが bindings の定数 `ITEM_KINDS` から作る（画面ごとに `'image' | 'video' | 'audio'` を書かない）。ラベルは `ja.kinds`、検索の語は `QUERY_KIND_WORDS`。
- **ライブラリの更新**（M11）：`upgradeStore` がイベント `library://upgrade` を受け、`started` から 300ms を超えたら「ライブラリを更新しています」を出す（§3）。開けなかった理由は知らせではなく開く IPC の戻り値（`libraryStore.restoreError`）で出す。開いているライブラリから別のライブラリを開く・作るのに失敗したら、`library_info` で確かめ、どれも開いていなければ（Rust は前のライブラリを閉じてから開く）初回の画面に戻して `restoreError` に理由と場所を持つ。
- **試聴と効果音**（M11）：ループの試聴は `features/asset/auditionStore`（素材の欄のボタン・L のキー・メニューが同じ口を通す。一度に 1 つ。始めるとプレーヤーを一時停止し、効果音を止める。クイックルック中は始めない。プレーヤーが鳴り始めたとき・その試聴のボタンのある素材の欄（シアターの情報のパネルを含む）が消えたときに止める）。鳴らし方は `src/lib/assetAudio.ts` の `Audition`（本体だけのバッファを `loop` で回す。`/pcm` の `kura` チャンクの長さ・ループ点を使う `startProbed`。素材の設定の試聴のループがあれば、応答の長さに収まるときだけそれを回す。M13）。効果音の即再生は `useSfxOnSelect`（`PlayerPrefs.sfxAudition`）。どちらも `features/asset/audioRuntime` の文脈（元のレートごと、`ContextPool`。上限 3。15 秒鳴らさなければ閉じ、ライブラリの画面を離れたらすぐ閉じる）を分け合う。素材の欄の値は `useAssetData`（解析待ちなら `request_analysis` を 1 回、解析のジョブの知らせで 500ms にまとめて読み直す）。
- 選択は「選んだ順の ID・範囲の基点・注目している ID」を持つ純粋関数（`src/features/library/selection.ts`）。選んだ順は ⌘G のユニットの並び順に使う。
- 編集は `src/features/library/actions.ts` に集め、IPC のあとで画面のデータを読み直す：`revisionStore` を進める（インスペクタ・サイドバーが読み直す）、変わったアイテム・ユニットを取り直す、一覧はその変更で中身が変わる種類（未分類・タグなし・フォルダなど）を開いているときだけ読み直す。失敗は `noticeStore` の一行で知らせる。
- サイドバーの件数とフォルダの木は `sidebarStore`（開いているフォルダだけ `localStorage` の `kura.sidebar`）。
- 右クリックのメニュー（`components/Menu`）と、名前の入力・確認・候補から選ぶダイアログ（`components/Overlay` の `askText`・`askConfirm`・`askPick`）は 1 か所で描き、どこからでも開ける。
- アプリの中のドラッグ（タイル → フォルダ、フォルダの移動、ユニットの中の並べ替え）はポインタイベントで自前に行う（`dragState.ts`）。Tauri のファイルドロップの処理が WebView の HTML5 ドラッグのイベントをすべて受け取り、JS に `dragover` / `drop` が届かないため（ADR-44）。タイル・リストの行のドラッグが窓の外へ出たら OS のドラッグに切り替える（ドラッグアウト。M15 段 5。§14）。
- WebKit ではボタンを押してもフォーカスが移らないので、タイルとサイドバーの行は押したときにフォーカスを移す（続けて押したキーがそこに届くように）。
- 検索の条件は `viewStore.filter`（チップの文字列の列）。⌘K パレット（`features/search`）・ツールバーの検索欄・フィルタバーは、どれもこの列を読み書きする。一覧を切り替えると外し、ユニットを開いたら預けて、戻ったら戻す（ADR-53）。パレットの開き方（新しいスマートフォルダ・条件の編集）は `searchStore`。
- 並び順は `viewStore.sort`（表示の設定として `localStorage` の `kura.view` に残す）。
- `viewStore` は選択中の ID・サムネイルの大きさ（行の高さ 110 / 140 / 180 / 230 / 300px の 5 段階）・インスペクタの開閉・クイックルックを持つ。大きさとインスペクタの開閉だけを `localStorage`（`kura.view`）に残す。

## 13. 開発用のツールと計測

| コマンド・環境変数 | 用途 |
|---|---|
| `cargo run --release -p kura-devtools -- seed --items 100000 --out <path> [--analysis pending\|ready]` | ダミーライブラリを作る（画像 7・動画 2・音楽 1、2,000 タグ、60 フォルダ、200 件ごとに 10 件の set ユニット、ひな形 JPEG をクローンで配置、シード付き ChaCha8）。10 万件で約 28 秒。M11：今の作り方の指紋（サムネイルの `thumbs.plan`・解析の `analysis.plan`）をいつも置く（置かないと、初めて開いたときに M10 の作り方と比べて png・heic などの約 47% が作り直しになり、計測にジョブが混ざる）。`--analysis ready` は画像・音声に偽の事実（透過・色数・ドット絵・アニメ・ラウドネス・ループ）を解析のジョブと同じ書き込み（`analysis::store::write`）で入れて解析済みにする（NFR-02・03・07 の計測用。JPEG・HEIC は形式からの事実）。既定の `pending` は解析待ちのまま。M13：`--analysis ready` の音声には波形の段のファイル（4 秒〜8 分の 8 つのひな形をクローンで）も置く。`--audio <百分率>` は音楽の割合（残りは画像 7・動画 2。省けば前と同じ引き方）、`--no-art` は音楽にジャケットを付けない（サムネイルのファイルなし・`thumb_state` は failed）。グリッドの実波形の NFR-02 は `seed --items 100000 --audio 100 --no-art --analysis ready` で測る |
| `kura-devtools bench query --library <path> [--fake-facts]` | 開く・`query_ids`・`items_get`（200 件）・`item_detail`、サイドバーの一覧の種類・件数・タグの候補・タグの一覧の中央値（タグの一覧は 10 万件・タグ 2,000 個で 19〜22ms）。`--fake-facts`（M11）は画像・音声に擬似の事実（`media_facts`。`decoder = 'kura-devtools-fake'`）と素材の設定を入れて、素材のフィールド（透過・ドット絵・色数・レート・ラウドネス・ループ・アニメなど）の一覧とパレットの件数も測り、終わったら消す（本物の事実のあるライブラリでは断る。`analysis_state` は pending のままなので、「未解析 N 件」はいちばん重い場合） |
| `kura-devtools bench thumbs --src <dir> [--threads N]` | 画像サムネイルの生成速度（枚/秒。ジョブを通さず `kura_mac::media_backend()` の `image_thumbnails` を並べて呼ぶので、M11 ではいつも ImageIO の道。エンジンの道は `bench thumbs-job`） |
| `kura-devtools bench thumbs-job --src <dir> [--threads N] [--engine-cap <MiB>] [--no-engine] [--svg-in-process] [--out <dir>]` | サムネイルのジョブの速さ（M11。NFR-04）：`--src` を新しいライブラリにアプリと同じ渡しもので取り込み、できたサムネイルを消して pending に戻してから、サムネイルのジョブだけを動かす（道の割り振り・エンジンの一括の予算と一括のプールも本番と同じ）。道ごとの件数と作れなかった数を出す。`--engine-cap` は同時の確保の上限（既定 256 MiB）、`--no-engine` はエンジンの道を使わない（M10 の ImageIO の道と比べる）。メモリのピークは `/usr/bin/time -l` で外から測る。測り終えたらライブラリを消す。`--svg-in-process` は SVG を別のプロセスで読まない組で比べる（M11 の決定 23） |
| `kura-devtools bench svg-worker [--src <dir>] [--limit N] [--parallel N] [--spawns N] [--each] [--deadline-ms N] [--memory]` | SVG の働き手の手間（M11 の決定 23）：子の起動 1 回の時間（小さな SVG の形を `--spawns` 回）と、`--src` の SVG を 1 件ずつプロセスの中と働き手で読んだ時間（p50・p95・最大）・結果（値・記録・エラー）の一致。`--parallel` は働き手で N 件ずつ同時に、`--each` は 1 件ずつの形と値の時間（時間の上限を決める実測。`--deadline-ms` で上限を変える）。`--memory` は代わりに、`--src` の SVG を 1 件ずつプロセスの中で（働き手と同じデコーダ・同じ確保器の目印で数えて）読み、前段・木を作る段・描く段の確保のいちばん大きい量と働き手の確保の上限、その割合を出す（確保の上限を決める実測。ADR-164 (4)）。M4 Max の実測は docs/editing.md §9.5 |
| `kura-devtools assets --out <dir> [--bench <N>]` | 形式の見本を書く（M11。形式の表の画像・フォント・3D の行ごとに 1 つ以上：アルファ付きの PNG・ドット絵・タグ付きの aseprite・アニメの WebP・GIF・APNG・PSD・PSB・文字のある SVG・JPEG、`sips` で作るアルファ付きの HEIC・HEIF・AVIF・TIFF・BMP、システムのフォントの写しと包み直した WOFF・WOFF2、見本の glb。動画・音声は ffmpeg（mp4・mp3・aac・flac・opus・aiff）と kura-engine の書き手（10 秒以下の効果音・ループ点付きの Ogg Vorbis・smpl 付きの WAV））。macOS のテスト `every_image_font_and_model_format_gets_a_thumbnail_and_probe` がこれを取り込んで、行ごとにサムネイルと情報ができることを確かめる。`--bench <N>` は代わりに `bench thumbs-job` 用の PNG の多い組（2048² のアルファ付き PNG・3000×2000 の不透明な PNG・JPEG を N 枚ずつ、64² のスプライトを 4N 枚）を書く。作れなかったもの（`sips` が HEIC を書けない環境・ffmpeg がない）は理由を出す |
| `kura-devtools bench migrate (--library <path> \| --items <件数> [--history]) [--runs 3] [--work <dir>] [--json <file>]` | マイグレーションの時間と照合（M11。docs/data-model.md §5）：既存のライブラリの DB の写し（元には触らない）か、合成したスキーマ 6 の DB（`--history` で再生の記録・エントリ・取得元も）を `Library::open` で開き（当てる前のバックアップ → 当てる → TRUNCATE。空きの確かめはアプリが渡すものなので、ここではしない）、段ごとの時間・DB と WAL の大きさ・開き直す時間（更新後の 2 回目）を出す。最後の写しで、表ごとの行数が当てる前と同じ・`foreign_key_check` が空・FTS の照合・`quick_check`・台帳と items の 1 対 1 を確かめ、外れたら失敗にする |
| `kura-devtools bench import --src <dir> [--threads N] [--out <dir>]` | 取り込みの速さ（MB/秒・件/秒）と、同じファイルをハッシュだけした速さ。新しいライブラリを `--out`（既定は `--src` と同じ場所）に作って入れ、測り終えたら消す（M9） |
| `kura-devtools bench backup --library <path>` | DB のバックアップを 1 つ作る速さ（10 万件・58MB で 0.25 秒。M9） |
| `kura-devtools bench analyze --kind image\|audio [--limit N] [--src <dir>] [--work <dir>] [--json <file>]` | 解析のジョブの速さとメモリ（M11）：作業フォルダに見本のライブラリを作り（`--src` のファイルか、中身の違う合成の見本）、自分を子プロセスとして `/usr/bin/time -l` で起こして、アプリと同じエンジンの部品（物理メモリからの予算・`full_codec_set`）で解析のジョブを 1 本動かす。通しの件数/秒、読んで解いた 1 件の p50・p95・最大（ジョブの結果の `readMs`）、HEIC・HEIF の見出しの読み取りの件数・p50・p95・最大（`headerMs` の `header_*`。決定 15）、peak memory footprint を 1 行の JSON で出す |
| `kura-devtools import [--close-after-ms N]` / `check` | コマンドラインからの取り込みと整合性の確認（§6）。`--close-after-ms` は N ms 待ってジョブの途中でライブラリを閉じ、閉じるのにかかった時間を出す（M11 の決定 23 の確かめ） |
| `kura-devtools download --library <path> <url>...` | アプリと同じダウンロードのジョブで取得して入れる（§9。既定の選択・Cookie なし） |
| `kura-devtools retired --library <kuralib> [--again]` | 退役する読み手の移し替えの残り（M16 段 5。ADR-222）：DB を読み取り専用で開き（アプリを閉じてから。ジョブもマイグレーションも動かさない）、退役する読み手（`CodecSet::pinned().retiring_ids()`）で読んだアンカーのない版の入力の数を（記録の識別子, 版のファイルの状態）ごとに、先頭の 20 件（アイテム・版）・移し終えた印 `edit.retired`・移したアンカーの数と大きさの合計・最後の移し替えのジョブの状態と結果とともに JSON で出す。残りがあれば失敗で終わる。段 10 で旧版の読み手を外す前に、利用者のライブラリで残りが 0 であることを確かめる。`--again` は先に印を消す（ライブラリを開いてロックを取る。次にアプリで開くとジョブをまた積む。元や記録を直したあとのやり直し） |
| `kura-devtools edit crash-loop --library <新しい場所> [--runs 50] [--seed 1] [--min-ms 10] [--max-ms 500] [--audio-minutes 0] [--fixed] [--batch [N] [--save-as]]` | 保存の本当に落とす試験（M12 の段 2。docs/editing.md §14・§14.1）：`--library` の場所に新しいライブラリを作り（もう何かあれば断る。本物のライブラリを指さない）、ドット絵の PNG を 1 つ取り込む。回ごとに自分を子として起こし（`edit crash-loop-child`。アプリと同じ渡しもの）、子は保存を繰り返す（ふだんは塗りつぶし・反転の上書き、版が 2 つ以上あれば 4 回に 1 回は版に戻す）。子だけ GC の時計を 8 日進めて開くので（`Services::with_gc_clock(GcClock::shifted(..))`。M12 の段 3）、開いたあと・保存のコミットのあとに GC が積まれ、置き換えたばかりの版を照合して消す（GC は保存に譲るので、2 回に 1 回は GC が動き終えるのを待ってから次の保存を積む）。親は ChaCha8 で決めた 10〜500 ms 待って SIGKILL し、落とした直後の DB と staging を見て（実行中の保存・GC のジョブ・台帳の予告（うち 'delete'）・staging の書きかけ）から開き直し（親の時計は本物なので GC は版を消さない）、ジョブが動き終えたあとに食い違いを数える：開いたときと終わったあとの整合性（ファイルのない台帳の行・DB にないファイル・参照されない台帳の行）、台帳のファイルの中身と hash、版の不変条件（`check_invariants`）、予告の行、staging のファイル、動き終えていない・失敗した保存と GC のジョブ、照合が合わずに残した版（固定の段のコーデックなので 0 のはず）、保存したと答えたのに版のないジョブ、アイテムの数。結果は 1 つの JSON（`mismatches`・`atCrash`・回ごとの `perRun`）で標準出力に書き、食い違いがあれば失敗で終わる。子のログは `<ライブラリ>.crash-loop.log`。M4 Max・debug のビルドで 50 回ずつ（2026-10-24）：seed 1 は食い違い 0（保存の途中で落ちた回 45・staging に書きかけ 19、版 461 のうち版に戻す 127、約 29 秒）、seed 2 は食い違い 0（保存の途中 39・予告のあとコミットの前 2・staging に書きかけ 18、版 623 のうち版に戻す 149、約 29 秒）。GC を混ぜた段 3（2026-10-24、ほかのビルドが走って負荷の高い同じ機械）：seed 1 は食い違い 0（保存の途中 37・GC の途中 7・予告 1・staging に書きかけ 14、版 299 のうち版に戻す 85・GC のジョブ 159 本・released 295・kept 0、約 27 秒）、seed 2 は食い違い 0（保存の途中 27・GC の途中 4・予告 2（うち GC の 'delete' 1）・staging に書きかけ 14、版 425 のうち版に戻す 97・GC のジョブ 201 本・released 420・kept 0、約 26 秒）、seed 3 を 200 回でも食い違い 0（保存の途中 144・GC の途中 39・予告 5（うち 'delete' 2）・staging に書きかけ 20、版 725・GC のジョブ 421 本・kept 0、約 132 秒）。M13 段 3 の `--audio-minutes n`（既定 0。確かめるときは 6）：親は n 分の 44.1 kHz ステレオの合成の FLAC も取り込み、子は画像と音声を交互に保存する（音声はランダムな trim・gain・fade・normalize を flac・ogg・wav に流して書く。作業用の PCM を通る）。落とす時刻の上限は max(`--max-ms`, n × 1,000 ms)。確かめに「開き直したあとの `staging/pcm` が空」と「アイテムが 2 個」を足す。release・負荷の高い機械（2026-10-31）：`--runs 10 --audio-minutes 1` で食い違い 0（保存の途中 7・GC の途中 3・staging に書きかけ 3、版 18・GC のジョブ 12 本・kept 0、約 10 秒）。M20 段 7 の `--fixed`（`--batch` とは併用しない）：親は `sprite.png` と固定素材 `stamp.png` の 2 枚を取り込み、版 1 を `stamp.png` の `InputRole::Fixed`＋`layer.blend` で保存したうえで `stamp.png` の元アイテムをゴミ箱から空にし（`stamp.png` は `item_version_inputs.blob_id` だけで保護される状態）、子は `layer.blend` の上書き保存・下書き更新・版戻し・+8 日 GC を繰り返す。親は既存の不変条件に加え「終わっていない保存ジョブのない `edit_job_blobs` 残存（`stale_job_blobs`）が 0」と「アイテム数が 1 のまま固定素材ブロブが保護・再構築され続けること」を確かめる。release（2026-12-20）：`--runs 20 --seed 1 --fixed` で食い違い 0（`childExitedEarly: 0`、版 146［うち版戻し 37］・GC 解放 144・保存ジョブ 145・GC ジョブ 74・失敗 0・kept 0）。 M14 段 4 の `--batch [N]`（既定 1,000。`--audio-minutes` とは併用しない）：親は種を変えたドット絵の PNG を N 個取り込み、NFR-14 と同じ「トリム・4 倍」のレシピを入れ、アイテムごとに 1 回当てた中身を先に求めておく（2 回当てると 16 倍になるので二重の適用は中身で分かる）。子はアプリと同じ渡しもの（`MacDurability` を含む）で開き、一括のジョブがなければ上書きで積み、あれば再開したものを動かす。親は落とした回ごとにエンジンを渡さずに開き直し（一括は進めず、開く順の片付けだけ）、整合性・台帳・版の不変条件・予告・staging に加えて、一括の版がアイテムごとに 1 つまで・済んだ行の `version_id` がその版を指し記録の `$.batch.job` がこのジョブ・pending の行に一括の版がない・頭の中身が「済んだ行は 1 回当てた結果、pending は元のまま」・前の回に済んだ行が同じ版を指したまま、を数え、最後にアプリと同じ渡しもので開き直して終わらせ、全行が saved・全アイテムの一括の版がちょうど 1 つを求める。debug のビルド（2026-11-20）：1,000 件・30 回・`--min-ms 200 --max-ms 390` で seed 1 は食い違い 0（落とした 30 回のうち一括の途中 26、予告が残った回 11・staging に書きかけ 21、約 19 秒）、seed 2 も食い違い 0（一括の途中 22・予告 7・書きかけ 20）。1,000 件・30 回・300〜600 ms と 100 件・10 回でも食い違い 0。debug でも子を起こしてから最初のコミットまで約 250 ms、1,000 件を約 1.6 秒で当てるので、遅れの幅は狭く取る。`--save-as`（`--batch` と一緒のときだけ）を足すと、子は別名の一括（「{名前} のコピー」）を積み、確かめを別名に合わせる（元のアイテムは変わらず一括の版がない、saved の行の `out_item_id` はそれぞれ別のコピーを指してその頭は 1 回当てた結果、コピーの数は saved の行の数で行が指さないコピーがない、アイテムは N ＋ saved の数、前の回に済んだ行は同じ版とコピーを指したまま、最後はコピーがちょうど N 個）。検証の直しのあと（2026-11-20、debug・負荷の低い機械）：別名 1,000 件・30 回・200〜330 ms で seed 1 は食い違い 0（一括の途中 29・予告が残った回 17・書きかけ 29、約 18 秒）、seed 2 も 0（途中 30・予告 12・書きかけ 29）、200〜350 ms でも 0。上書きは 200〜390 ms と 200〜330 ms で食い違い 0（途中 15・25）。直しで一括が速くなり（積んでから 1,000 件を約 1.95 秒）、200〜390 ms では後半の回が終わったあとに落ちるので、今は 200〜330 ms が向く。コミットが 32 件のまとまりなので、約 215 ms より前に落とすと 1 行も進まない回がある |
| `kura-devtools edit shape --in <file>` / `edit caps` / `edit render --doc <文書.json> --in <file> --out <file> [--format <形式>] [--options <JSON>]` | 編集のエンジンを手で確かめる（形式と形の表示、今の環境の能力の表、文書を当てて書き出し、ダイジェスト・記録・警告を表示。コーデックはアプリと同じ `full_codec_set`（固定の段 → macOS → ffmpeg）。docs/editing.md） |
| `kura-devtools bench edit [--preview-threads 3] [--bulk-threads 3] [--threads 4,16] [--budget 4GiB] [--photo <file>] [--quick] [--only 11,12] [--group masks] [--runs 3] [--json <file>] [--markdown <file\|->] [--audio-minutes N]` | 編集の性能（NFR-11〜17・20〜22・27〜28・E30。docs/editing.md §16・§18.9・§19.9・§20.8・§21.7）を、アプリと同じ `EngineRuntime`（§15）と `full_codec_set` で測る（`--group` で `editor`/`adjust`/`layers`/`masks`/`audio`/`eq`/`dynamics`/`batch`/`mem` の絞込み可）。判定はプレビュー・一括のプールを 3 スレッドにしたもの（ADR-154）で、`--threads` に並べた数は記録だけ。NFR-11・12 は表示の経路（`Engine::render_view`。24MP の写真は段 2 で判定し、段 1 も記録）で、慣らし 10 回のあと 30 回（p95 は最近順位法）、回の前後とケースごとにロードアベレージを記録する。NFR-11 の音声（5 分の 44.1 kHz ステレオ。`testing::bench::cases::audio_sweeps`）は利得・フェードインの長さ・正規化の目標と、レート変換（M13 段 7。`audio-resample`：利得 → `audio.resample`（44.1 → 48 kHz）の文書で手前の利得を 0.1 dB ずつ動かし、変換を毎回全体で描き直す。NFR-11 の対象外で範囲外として記録する（ADR-187）。`--quick` は 8 kHz → 9.6 kHz）。NFR-16 は最後の文書・結果を別のエンジン・キャッシュなしの一括の経路（1・3・16 スレッド）で作り直して照らす。NFR-17 は自分を子プロセスとして `/usr/bin/time -l` で起こし、peak memory footprint から基準を引く。表（標準出力）・JSON・Markdown（下の M10 の表の形）で出す。判定は達成・未達・範囲外（決めた目標の範囲の外：太さ 32px を超える筆と、減色のプレビュー、文書にレート変換があるプレビュー。測っても達成・未達にしない。JSON の `verdict` は `out_of_scope`）・記録・見送り。`--quick` は極小の煙のテスト（debug でも回る。筆は 1・8・64px で、範囲外の記録の道も通す）。実写真は `--photo` で渡す（なければ合成の写真）。NFR-11 には音声のエディタのケース（M13 段 4C の F15。`bench_edit::audio`）もある：`--audio-minutes`（1〜180 分。既定は 5 分・48 kHz、`--quick` は 2 秒・8 kHz）の WAV を一時の場所の新しいライブラリにアプリの取り込みのジョブで入れ、kura-core の `edit::editor`（`editor::step`）で区間 48 チャンクの表示で開いて、gain の引数・フェードインの終わり・trim の終わり・ループ点の 4 種の手の往復（手 → 表示の区間の値）を判定する。末尾にレート変換があるときの gain の手（`audio-editor-<長さ>-gain-resample`。M13 段 7）は範囲外の記録。開く時間と、全体に効く手のあとに波形の段・ラウドネスが裏の仕事で揃うまでの時間は記録だけ。イコライザ（M17 段 9。`bench_edit::eq`。60 Hz〜8 kHz のベル 8 つ・Q 1.2。`--quick` は 8 kHz で周波数をレートに比例して下げる）：NFR-11 は 15 秒（`--quick` は 2 秒）の音声に最小位相のイコライザを足し、バンドの利得の手の往復（`audio-editor-15s-eq-gain`。境の内なので手の中で状態の表を流し直して描く）。NFR-20 は 5 分・60 分（`--quick` は 150 秒。8 kHz でも境の外になる長さ）で、利得の手から `work: true` の表示を続けて頼んで解き終えた表示が返るまで（`audio-eq-<長さ>-settle`。5 回）と、その間の手の応え（`-step`。利得の手と、解いている間に区切り 4 回ごとに挟んだパン（区間を 1〜2 チャンクずらした表示）。最後に公開した rev の表示）・裏の仕事の途中の区切り（`-slice`）と、解き終えて新しい rev の表示を描く最後の区切り（`-publish`。判定の外で記録。ADR-241）。`--only 21` はスペクトルの記録だけを回す。60 分（`--quick` はどの長さでも）では、アナライザのタイル（出力・和）の最初の頼みと 48 チャンク、スペクトログラムの全体（幅 1,200 px・チャンネルを分ける）の最初の頼みと作り終えるまでを記録する（NFR-21 の Rust の側。判定は画面）。NFR-22 は 60 分・48 kHz ステレオの合成の源（`--quick` は 30 秒・8 kHz）を trim → fade → normalize → gain → set_loop の文書で FLAC に流して書く時間を、イコライザなし・最小位相・直線位相（正規化の前に挟む）で同じ回に続けて測り（3 つの文書を 30 秒で 1 回ずつ慣らしたあと 3 回。回ごとに始める文書をずらす）、イコライザで増えた時間の中央値で 7 秒と比べて判定する（直線位相は記録。保存のジョブの DB・fsync はどちらも同じなので含めない）。NFR-19 は画面だけで測るので出さない |
| `kura-devtools bench editor --work <dir> [--preview-threads 3] [--threads 4,16] [--runs 3] [--quick] [--only pixel,photo,stroke,nearest,fill,mem] [--json <file>] [--markdown <file\|->] [--keep] [--tile-format rgba\|png\|both] [--viewport <幅>x<高さ>] [--no-tiles]` | エディタのアプリの道（M12 の段 6。NFR-11・12 のエンジンの外の分と NFR-17。docs/editing.md §16.5）：`--work` の下に新しいライブラリを作り（もう何かあれば断る）、bench edit と同じ生成器の入力（ドット絵 2048² の Rgba8・Indexed8 の PNG、合成の 24MP の JPEG、単色の 4096²・1024²・2048² の PNG）をアプリと同じ取り込みのジョブで入れる（サムネイル・解析が動き終えるまで待つ）。スレッドの数ごとに、プレビューのプールをその数にしたエンジンの部品（`bench_app::BenchFactory`。予算・コーデックの組はアプリと同じ）で開き直し、ケースごとに `edit::editor::open` → 文書を 1 手で入れる（`Edit::Replace`。bench edit と同じ文書・ノードの ID）→ bench edit と同じ手（スライダーは `Step::Preview`、筆・塗りつぶしは描画のノードへの `AppendItems` の確定）を慣らし 10 回のあと 30 回。1 手ごとに `editor::step` の時間（手を受けてから表示の値と変わったタイルの一覧ができるまで）・その中の表示の時間（`ViewInfo.ms`）・変わったタイルを `tile::serve` で書き出す時間（RGBA8・PNG。フロントの `MAX_LOADS` と同じく 6 本同時）を測り、ケースごとに開く時間と 1 タイルあたりの時間（最初の表示のタイルを順に）も出す。表示する範囲は出力の全体（bench edit と同じ）。閉じたあと予算の使用量が開く前と同じかを数え、回の最後に自分を子として `/usr/bin/time -l` で起こして（`--child base\|photo`）、24MP を開いて段 2 と等倍で手を当てたときの予算で数えた使用量の最大（200 µs ごと）と peak memory footprint（基準の子との差）を記録する。音声はエディタが M13 なので測らない。測り終えたらライブラリを消す（`--keep` で残す）。切り分けの口：`--tile-format` は 1 手のあとに書き出すタイルの形（既定は両方。判定はフロントの今の既定の `rgba` で回す）、`--viewport` は等倍で見るケースの表示する範囲（左上からの幅×高さ。なければ出力の全体）、`--no-tiles` はタイルを書き出さない |
| `kura-devtools bench save --work <dir> [--bulk-threads 3] [--threads 4,16] [--runs 3] [--quick] [--only engine,overwrite,second,rebuild,revert0,saveas,png] [--json <file>] [--markdown <file\|->] [--keep]` | 保存のジョブの全体（M12 の段 6。NFR-13 のアプリの道の分。docs/editing.md §16.5）：回 × スレッドの数ごとに新しいライブラリを作り（一括のプールをその数に、プレビューは 3）、中身の違う合成の 24MP の JPEG 18 枚と 2048² のドット絵の PNG 6 枚を取り込む。`start_save` の直前から保存のジョブの終わりの知らせ（`JobEvent` の Done）までを測り、動き始めの知らせで待ち行列と本体に分ける（保存のあとのサムネイル・解析・GC は次の保存の前に動き終えるまで待ち、測らない）。判定は Lanczos3 50% → JPEG q90 の上書き（それぞれのアイテムの最初の保存。慣らし 2 回のあと 10 回の中央値。bench edit と同じ）で、同じ写真・同じ実行の場で bench edit の道（`bench_edit::batch::save_once`）も測って並べる。参考に 2 回目の上書き（bilinear）・途中の版に戻す（作り直し）・元に戻す（使い直し）・別名で保存・PNG の上書き（筆 20 本）。作り直しを起こすため、このライブラリだけ GC の時計を 8 日進め、バックアップを数えない（`bench_app::shifted_gc_clock`） |
| `kura-devtools bench batch --work <dir> [--items 1000] [--bulk-threads 3] [--threads 4,16] [--runs 3] [--e4 20] [--audio\|--adjust\|--mask] [--quick] [--json <file>] [--markdown <file\|->] [--keep]` | 一括加工のジョブの通し（M14 段 8。NFR-14 のアプリの道と E4。docs/editing.md §16.6、ADR-201；`--audio` は M18 音声ダイナミクス、`--adjust` は M19 画像 10 操作、`--mask` は M21 異サイズ PNG 色域マスク付き調整＋塗り＋消し DAG レシピ）：ドット絵の PNG（`sprite_batch`。bench edit の NFR-14 と同じ絵・同じ PNG の設定）を書き、回 × スレッドの数ごとに新しいライブラリ（アプリのコーデックの組・アプリと同じ耐久 `MacDurability`・一括のプールをその数）にアプリと同じ取り込みのジョブで入れ、レシピ「トリム・4 倍」（`bulk_doc`）を表に入れる。反転の別名で慣らしてから、`start_batch` の直前から一括のジョブの終わりの知らせ（`JobEvent` の Done）までを測る（上書きで判定。別名は同じ中身のコピーが上書きを「同じ中身」にするので、もう 1 つの新しいライブラリで測って記録）。後のジョブ（サムネイル・解析）が動き終えるまでは別の行。どの行も saved になったことを確かめる。判定は 3 スレッドの上書きの通しの、回をまたいだ最大 ≤ 5 秒。最後の回の 3 スレッドのあと、`--e4` 件の元だけを新しいライブラリに入れ、エディタ（`editor::open` → 同じ文書 → `editor::save` の上書き）で保存して、頭のファイルのバイト列が一括の結果と同じかを確かめる（違えば失敗で終わる） |
| `kura-devtools bench project --library <kuralib> --out <dir> [--files 20000] [--bytes 4000000000] [--matched N] [--runs 3] [--json <file>]` | プロジェクトの照らし直しの時間（M15 段 8。NFR-18。ADR-215）：`--out` に合成の Godot のプロジェクト（素材 `--files` 個・合計約 `--bytes`・うち `--matched` 個（既定は 4 分の 1）は同じハッシュのアイテムをライブラリに足して結び付ける。素材ごとの `.import` の添えファイルと照らさないキャッシュも置く）を作り（同じ大きさで作ったものなら使い直す。相対パスでもよい）、登録してアプリと同じ照らし直しのジョブで、初めて・変わっていない `--runs` 回・1% を書き換えたあとを測る（ジョブを積んでから Done まで）。どの回も数え方を確かめ、合わなければ JSON に `"ok": false` と問題を入れて失敗にする。ライブラリは `seed` で作ったものを渡す（プロジェクトの登録・照らしの行・結び付けるアイテムを書くので、利用者の本物のライブラリは渡さない。照らし直しは登録したプロジェクトを全部照らすので、ほかのプロジェクトが登録されたライブラリは作る前に断る） |
| `cargo test -p kura-devtools mem_smoke` | 編集のメモリの見積もりの煙のテスト（段 10）：固定の小さな入力（プログレッシブの JPEG → 回転・縮小 → PNG、PNG → Indexed8 → PNG、WAV → 音量 → Ogg Vorbis、層の多いアニメの aseprite（256²・8 層・4 フレーム・リンクあり）→ 反転 → APNG、1px の市松の 2048² の PNG → 8 連結の塗りつぶし → PNG）を子プロセスで回し、peak memory footprint から基準（同じ子で、ファイルに触れる前に終えるもの）を引いた量がエンジンの見積もり（`Engine::estimate`。読むファイルの長さも渡す）× 1.25 ＋ 4 MiB 以下かを確かめる（読む段だけの量も）。macOS の CI で回る（`/usr/bin/time -l` のない Linux では見送る）。重いケースは `#[ignore]` で `--release` で回す：60 分の音声の 1 手・解析・保存・エディタ（M13）と、一括加工 1,000 件（M14 段 8。`batch_1000_stays_within_the_budget`：上書き・別名を予算 128 MiB で待って全部当て、N → 1 は 1 枚のシートが大きいので予算の上限 4 GiB で当てる。上書き 1 MiB では入る絵だけ当てて残りを、N → 1 64 MiB では全部を、落ちずに TooLarge で失敗させる。当てるケースは通しが予算 × 1.25 ＋ 4 MiB 以下（上書き 1 MiB は予算に依らない一括の固定の分があるので比べない）。予算で数えた一括の使用量が予算を超えないのは予算の仕組みの不変条件で、加えて当てるケースでは一括が予算を通って確保したこと、128 MiB では予算が足りずに待ったことを確かめる） |
| `KURA_LIBRARY=<path>` | アプリをこのライブラリで起動する（「前回のライブラリ」は書き換えない）。まだコミットしていないマイグレーションのある dev・debug のビルドは、必ずこれで seed か写しのライブラリに向ける（identifier が release と同じで、なければ app.json の前回のライブラリ＝本物を開いて当ててしまう。当てたものは直しても当て直されず、前の版では開けなくなる） |
| `VITE_KURA_BENCH=1` | グリッドを自動でスクロールし、フレーム時間を `bench_report` でログに書く |
| `kura-devtools selftest-library --out <path> [--web <dir>] [--font <ttf>]` | kura:// と CSP の自己点検用のライブラリを作る（M11。§4.2）。アルファ付き PNG・JPEG・WAV は DB に入れ、`<script>` 入りの SVG・ttf（システムのフォントの写し）・glb は `files/` に直に置き、WAV の `kura-peaks` と、中身のハッシュの目録（決まった名前 `5e1f7e57…` で `/file` から読める）も置く。`--web` には F2 のページ `f2.html` を書く。整合性の確かめでは、DB にないファイルが 4 つ孤立して数えられる |
| `VITE_KURA_CHECK=1`（音声エディタ） | 音声エディタの自己点検（M13 段 6。`src/dev/waveCheck.ts`・`seamCheck.ts`。エディタで音声を開くたびに `attach`。通常のビルドには入らない）。結果は console.warn と `bench_report` に出す。(1) `edit-seam`：エディタの置き方（区間ごとのバッファを前の区間の終わりのフレームに続けて置く・ループの折り返し）を OfflineAudioContext で描き、PCM をつないだものと 1 標本ずつ照らす（`{ rate, channels, segments, seams, frames, mismatches, inexact, maxDiff, first, ms }`。合格は mismatches = 0。違いは聞こえない差 `SEAM_TOLERANCE`（2^-24）を超えたものだけを数え、1 標本ずつは一致しなかったフレームの数を `inexact`、差の最大を `maxDiff` に出す。理由は下の「継ぎ目の点検の許す幅」。44.1・48・96 kHz の音声で。1 回の起動で 6 回まで）。(2) `edit-crossfade`：手のあとの差し替えで、替える位置 T の前後 20 ms の隣り合う標本の差の最大を、交差フェードあり（withFade）と T で切り替えたとき（hardCut）で比べる（`{ rate, withFade, hardCut, ok, ms }`）。合格は withFade ≤ hardCut（1e-6 の許し）、または T で切り替えても跳びが 1e-3 未満のとき（前後の中身がほぼ同じ）。耳でも確かめる。(3) `edit-wave`：続けてパン・ズームしたとき（240 フレーム）の 1 フレームの描く時間（p95 ≤ 16.7 ms）・取ったタイルの数・手元の表の大きさ。30 分以上の音声を開いて段が届いたら 1 回、ほかは devtools で `__kuraWaveCheck()`。WebContent のメモリは WebKit から読めないので、測っている間に `footprint -p <WebContent の pid>` かアクティビティモニタで見る。(4) `edit-roundtrip`：文書を変える手を含む `edit_step` を送ってから表示が届くまで（手の種類ごと。20 回ごとにまとめる。NFR-11 の 50 ms）。(5) `edit-fetch`：`/edit/…/pcm`・`/edit/…/peaks` の 1 回の取得の時間（20 回ごと）。(6) `edit-context`：鳴らしている間に devtools で `__kuraContextCheck()`。ほかのレートの文脈を作っても（効果音・試聴の分）、エディタの文脈が閉じられず使用中の印があること（`ContextPool.peek(rate)` が鳴らしている文脈と同じ）。(7) `edit-spectrum`（M17 段 5・9）：スペクトルの面を出して `__kuraSpectrumCheck()`（再生しながらでも）。面を 240 フレーム描き直したときの 1 回の描く時間（p95 ≤ 16.7 ms。NFR-19・21）・16.7 ms を超えた回数、選んだイコライザの曲線の往復（`edit_eq_curve`。512 点を 10 回。NFR-19）、再生中ならアナライザが出したフレームと再生位置のずれ（hop。NFR-21 は 1 hop の内）とタイルがなかった回数。(8) `edit-spectrogram`（M17 段 8）：スペクトログラムの面を出して `__kuraSpectrogramCheck()`。波形の面と同じ並びでパン・ズームしたときの 1 フレームの描く時間（波形の面と下の面の合計。p95 ≤ 16.7 ms。NFR-21）・描いたタイルの数・タイル 1 枚を塗る時間・取ったタイル（取る時間は `edit-fetch` の kind: spec）。(9) 面の点検のキー（M17 段 9）：リリースのビルド（`VITE_KURA_CHECK=1 pnpm tauri build`）では devtools を開けないので、⌃⌥⇧M で今の面の点検（波形は `edit-wave`、スペクトルは `edit-spectrum`、スペクトログラムは `edit-spectrogram`）を回す（回っている間は次を受けない）。数は `~/Library/Logs/dev.kura.Kura/` の `計測` の行から読む |
| `VITE_KURA_CHECK=1` | ループの試聴の継ぎ目の自己点検（M11。`src/dev/seamCheck.ts`）。試聴を始めるたびに、同じ PCM と同じ組み立て（本体を loop・前奏のあとに本体・継ぎ目の前後を続けて。始める時刻はフレームの境、バッファの中の始まりは「フレーム ÷ レート」の秒）を OfflineAudioContext で描き、PCM を計画の順につないだ期待の標本と 1 標本ずつ照らして、`bench_report('audition-seam', {hash, mode, rate, channels, windows, seams, frames, mismatches, first, ms})` でログに書く（M13 のあとは `inexact`・`maxDiff` も）。完了条件は `mismatches` が 0（聞こえない差 `SEAM_TOLERANCE` を超えた違いの数。下の「継ぎ目の点検の許す幅」）。本物との違い：始める時刻の起点は 0（本物は文脈の今の時刻の少し先）。描く長さは窓ごとに 30 秒まで（前奏と本体が長ければ、前奏の終わりの 1 秒前からの窓と本体の継ぎ目の 1 秒前からの窓に分ける）。通常のビルドには入らない（条件の中の動的 import が消える。`src/dev/seamCheck.test.ts` が読み込む所を見張る）。画像エディタのタイルの形式の自己点検（M12 の段 5。`src/dev/tileCheck.ts`）：エディタを開いて最初の表示が届いたら、その表示の有効なタイル（見えているものを先に 24 枚まで）を非圧縮の RGBA8（拡張子なし）と PNG（`.png`）の両方で `no-store` で読み、`fetch` と解く時間（RGBA8 は `ImageData`＋`createImageBitmap`、PNG は `createImageBitmap(blob)`）だけを 1 枚ずつと全部同時に、形式の順を入れ替えて 3 回測り、`bench_report('edit-tiles', …)` と console.warn に出す（窓が隠れていても測れるよう描画・rAF は使わない）。既定の形式（`src/features/editor/image/tiles.ts` の `TILE_FORMAT`）はこの結果で決める |
| `VITE_KURA_SELFTEST=1`（と任意の `VITE_KURA_SELFTEST_F2=<f2.html の URL>`） | 起動時に §4.2 の P1〜P8・F1〜F4 を試し、`bench_report('selftest')` と `selftest-nav` でログに書く。selftest のライブラリを `KURA_LIBRARY` で開き、`RUST_LOG=info,kura_app_lib=debug` で要求ごとのログ（label・Origin・status・ACAO）も出す。CSP は `VITE_KURA_SELFTEST=1 pnpm tauri build --debug --no-bundle` で作った `target/debug/kura-app` で確かめる（`pnpm tauri dev` には CSP が付かない）。F2 のページは `python3 -m http.server 18432 --bind 127.0.0.1 -d <dir>` などで配る |

- **継ぎ目の点検の許す幅**（`audition-seam`・`edit-seam`。M13 のあとの利用者の決定。ADR-179）：もとは 1 標本ずつの一致（`===`）を合格にしていたが、実機の WebKit で音声エディタの `edit-seam` を回すと、6 回とも mismatches が 20〜144 になった（2026-11-01、48 kHz ステレオの再生。デバッグのバンドル）。違ったのはどれも期待が 0 ちょうどの標本で、描いた値は 1e-14 ほど（約 −280 dBFS）、0 でない標本は一致していた。見立て：Web Audio は鳴らし始める時刻と、バッファの中の始まりを秒で受けるので、フレーム `at` を `at / rate` 秒で渡しても `at / rate × rate` が整数に戻らないことがあり、WebKit はそのとき標本の途中から補間して鳴らす。補間の差は 1 ulp より小さいので、0 でない標本は float32 に丸めると元の値に戻るが、0 の標本には極小の値が残る。区間を秒で置く限り（`AudioBufferSourceNode.start`）これは避けられず、耳でも、書き出す形式でも区別できない（標本を書き出すのは Rust の値で、Web Audio の再生は試聴だけ）。そこで、違いは差が `SEAM_TOLERANCE` = 2^-24（≈ 6.0e-8。−144 dBFS。書き出す整数の形式でいちばん細かい 24 ビットの 1 段 2^-23 より小さい）を超えたものだけを数える。1 標本ずつの一致を見張るため、幅の内の違いも `inexact`（一致しなかったフレームの数）と `maxDiff`（差の最大）に出す。本当の継ぎ目の誤り（1 フレームずれる・欠ける・重なる）は差が音の振幅ほどになるので、幅で見逃すことはない（`src/dev/seamCheck.test.ts` が、1e-14 の残りは合格・2^-23 の差は不合格になることを確かめる）。

M2 の実測（Apple Silicon・16 コア、リリースビルド、10 万件）：

| 項目 | 結果 | 目標 |
|---|---|---|
| `query_ids` | 18ms（606KB） | — |
| `items_get`（200 件） | 0.16ms | — |
| 起動から最初の `items_get` まで | 628ms | NFR-01：1.5 秒以内 |
| スクロール（601 フレーム） | p50 17ms・p99 18ms、20ms 超え 0 | NFR-02：60fps |
| 画像サムネイル（4000×3000 の JPEG・HEIC） | 1 並列 27・4 並列 101・8 並列 185・16 並列 211 枚/秒 | NFR-04：50 枚/秒以上 |

M3 の実測（同じ環境、10 万件・ユニット 500 個、`bench query` の中央値。2 回測った幅）：

| 一覧・件数 | 結果 |
|---|---|
| 未分類（約 5 万件） | 21〜24ms |
| タグなし（約 1.7 万件） | 20〜24ms |
| フォルダ（子孫を含む、約 5 千件） | 3ms |
| ランダム（10 万件） | 9〜12ms |
| まとめて表示（10 万件 → 95,500 件） | 20〜30ms |
| サイドバーの件数（ライブラリの 5 項目＋フォルダ 60 個） | 40〜64ms（グリッドのあとに別に取る） |
| タグの候補（2,000 個から） | 6〜10ms |

M4 の実測（同じ環境、10 万件、`bench query` の検索の中央値）：

| 検索 | 一致 | 結果 | 目標 |
|---|---|---|---|
| タグ 3 つの AND（よく使うタグ） | 32 件 | 1.0ms | NFR-03：50ms 以内 |
| タグ 3 つの AND（名前空間なし） | 5 件 | 0.7ms | 同上 |
| タグ 3 つの AND（珍しいタグを含む） | 0 件 | 0.5ms | 同上 |
| 全文検索（3 文字以上、FTS5 trigram） | 6 件 | 0.2ms | NFR-03：100ms 以内 |
| 全文検索（2 文字、LIKE） | 3,691 件 | 21ms | 同上 |
| 種類・評価・追加日の組み合わせ | 10,439 件 | 7.5ms | — |
| OR・除外・種類の組み合わせ | 5,763 件 | 15ms | — |
| 名前順（10 万件、自然順） | — | 135ms | — |
| 撮影日順（10 万件） | — | 53ms | — |

M5 の実測（同じ環境）：

| 項目 | 結果 |
|---|---|
| 10 万件の選択からキューを作る（`player_queue` の中身） | 25ms＋合計の長さ 13ms（`cargo test --release -p kura-core queue -- --ignored`） |
| 起動から判定とプロキシの作成まで（動画・音楽 8 件、mkv 2 件の入れ替え・avi 1 件の変換） | 0.5 秒 |
| 混在キュー 12 件（mkv×2・webm・ogg・opus・flac・avi・mp4・画像 4、ウィンドウは隠した状態） | 途中で止まらず全件を「最後まで再生」で記録。スロットの切り替えは画像 0〜0.1 秒・音楽と動画 0.5〜1.4 秒（読み込み） |

M6 の実測（同じ環境、リリースビルド。`cargo test --release -p kura-core t15 -- --ignored --nocapture`、3 回の幅）：

| 項目 | 結果 | 目標 |
|---|---|---|
| 1 万エントリ・5 万アイテムの `resolve + build_queue`（ファイル単位、シャッフル・重み付き・連続制限） | 11〜14ms | playlists.md §5.6：50ms 以内 |
| 同じ（ユニット単位） | 6〜9ms | 同上 |

M9 の実測（NFR-01〜07。Apple M4 Max（高性能 12・高効率 4 コア）、内蔵 SSD、リリースビルド、10 万件のダミーライブラリ。ほかのアプリが動いている状態（ロードアベレージ 5〜9）で測った）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 01 | 起動から最初のタイルの詳細を返すまで（起動した時刻からログの時刻まで、3 回） | 0.41〜0.60 秒 | 1.5 秒以内 | 達成 |
| 02 | `VITE_KURA_BENCH=1` の自動スクロール（547 フレーム） | 59.8fps・p50 17ms・p99 20ms、20ms 超え 5 | 60fps | 達成 |
| 02 | 同じ（表示形式を入れたあと、601 フレーム） | ジャスティファイ 60fps・p99 18ms・20ms 超え 1、グリッド 60.1fps・p99 20ms・20ms 超え 0 | 60fps | 達成 |
| 03 | タグ 3 つの AND／全文検索（3 文字・2 文字） | 0.5〜0.9ms／0.19ms・20ms | 50ms／100ms 以内 | 達成 |
| 04 | 画像サムネイル（4000×3000、8 並列） | JPEG 165 枚/秒、HEIC（ImageIO で書いたもの）52〜61 枚/秒、HEIC（Photoshop で書いたもの）34〜38 枚/秒 | 50 枚/秒以上 | JPEG と一般的な HEIC は達成。HEIC はデコードが上限（4 並列で頭打ち。下の注） |
| 05 | 取り込み（大きいファイル 1GB×4、6 並列） | 1.07 → **3.45 GB/秒**（ハッシュの読み方を直した。ADR-113）。ハッシュだけなら 5.2〜6.9 GB/秒、ディスクの読み込み（キャッシュなし）は 5.9〜7.1 GB/秒 | ディスクの速度が上限 | 直して達成 |
| 05 | 取り込み（284KB の JPEG×8,000、6 並列、3 回） | 3,000〜3,700 件/秒（0.84〜1.05 GB/秒）。ハッシュだけなら 7.5 GB/秒 | 同上 | 達成（ハッシュではなく、1 件ごとのクローン・rename・メディア情報の読み取りが上限） |
| 06 | 1 万エントリ・5 万アイテムのキュー（3 回） | ファイル単位 10〜17ms、ユニット単位 6〜10ms | 50ms 以内 | 達成 |
| 07 | 10 万件を表示（アプリ＋WebContent＋GPU＋Networking の phys_footprint の合計） | 自動スクロールのあと 296MB、末尾までスクロールしたあと 379MB（表示形式を入れたあとの自動スクロールのあと 306MB） | 500MB 以内 | 達成 |

- NFR-04 の HEIC：`CGImageSourceCreateThumbnailAtIndex` を通さずにデコードだけしても同じ速さで、縮小しながらのデコード（`kCGImageSourceSubsampleFactor`）も速くならない。HEVC のデコードが上限なので、アプリ側では変えない。
- NFR-05 の小さいファイル：並列数 6 と 8 は誤差の範囲、16 は遅い（APFS のクローンと rename の取り合い）。ADR-21 の 6 並列のままにする（ADR-114）。HDD はこの環境にないので測っていない。
- 乱数のデータで作った画像・動画は、メディア情報の読み取りが ffprobe へのフォールバック（プロセスの起動）になり、1 件ごとに遅くなる。取り込みの計測には中身の正しいファイルを使う。

M10 の実測（NFR-11〜17。`kura-devtools bench edit --runs 3`。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、リリースビルド、プレビューのプール 3・一括のプール 3（判定の条件。ADR-154）、予算 4 GiB（取り置き 1 GiB）、合成の入力（ChaCha8）、コミット d1ce160、ロードアベレージ 4.8〜6.4（各回の始め。ケースごとの記録は 3.6〜10.4）で測った。3 回の幅。NFR-11・12 の時間は「エンジンの中」（編集を受けてから、表示の経路（`Engine::render_view`。docs/editing.md §12.8）でプレビューの値と変わったタイルの一覧ができるまで。セッションの手・差分の計画・写真の段の計画・予算の確保を含み、ダイジェスト・エンコード・IPC・WebKit を含めない。表示する範囲は出力の全体）。24MP の写真は段 2 で判定し、段 1 は記録）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | ドット絵 2048²：パレットの色の差し替え（Indexed8） | p50 0.03・p95 0.04 ms | p95 25 ms | 達成 |
| 11 | ドット絵 2048²：形式の変換（Rgba8 → Rgb8 の下地の色） | p50 9.54〜10.2・p95 13.6〜14.6 ms | p95 25 ms | 達成 |
| 11 | ドット絵 2048²：キャンバスの大きさ | p50 3.33〜3.34・p95 3.60〜3.76 ms | p95 25 ms | 達成 |
| 11 | ドット絵 2048²：最近傍の拡大 | p50 12.6〜13.4・p95 13.9〜14.1 ms | p95 25 ms | 達成 |
| 11 | ドット絵 2048²：透明な縁のトリム | p50 1.37〜1.45・p95 1.96〜2.05 ms | p95 25 ms | 達成 |
| 11 | ドット絵 2048²：格子の分割 | p50 1.65〜1.82・p95 2.03〜2.70 ms | p95 25 ms | 達成 |
| 11 | ドット絵 2048²：減色（16 色のスプライトを Rgba8 → Indexed8、色の数を変える） | p50 21.5〜22.0・p95 22.6〜22.8 ms | 対象外（requirements.md の NFR-11） | 範囲外 |
| 11 | 5 分の 44.1 kHz ステレオ：利得 | p50 8.75〜9.51・p95 10.3〜12.2 ms | p95 25 ms | 達成 |
| 11 | 同じ：フェードインの長さ | p50 12.4〜12.9・p95 12.7〜14.7 ms | p95 25 ms | 達成 |
| 11 | 同じ：正規化の目標（解析はキャッシュに当たる） | p50 37.5〜38.8・p95 38.4〜40.1 ms | p95 25 ms | 未達（下の注） |
| 11 | 24MP の写真・段 2：切り抜きの位置 | p50 0.11〜0.19・p95 0.16〜0.23 ms | p95 25 ms | 達成 |
| 11 | 同じ：Lanczos3 の縮小（40〜60%） | p50 16.2〜16.4・p95 18.6〜19.2 ms | p95 25 ms | 達成 |
| 11 | 同じ：鎖（切り抜き → Lanczos3 50% → グレー）の切り抜き | p50 16.5〜16.8・p95 16.8〜17.2 ms | p95 25 ms | 達成 |
| 11 | 24MP の写真・段 1：切り抜き・Lanczos3・鎖 | p95 0.49〜0.79・64.0〜64.8・67.8〜72.2 ms | — | 記録 |
| 12 | 4096² の筆 1 本（500 点）の確定：1・8・32px（前の筆 0・999・5 万本） | p95 0.20〜0.29・0.48〜0.59・5.74〜6.17 ms（本数によらない） | p95 8 ms | 達成 |
| 12 | 同じ：64px | p50 22.3〜23.4・p95 23.3〜24.6 ms | p95 8 ms（太さ 32px まで。requirements.md の NFR-12） | 範囲外 |
| 12 | 筆のあとに最近傍 ×4 が続く文書（1024² → 4096²・前の筆 999 本）：8px | p50 1.31〜1.37・p95 1.86〜2.17 ms | p95 8 ms | 達成 |
| 12 | 同じ：32px | p50 6.51〜6.61・p95 7.62〜8.04 ms | p95 8 ms | 未達（3 回のうち 1 回。下の注） |
| 12 | 同じ（2048² → 8192²）：8・32px | p95 2.13〜2.15・7.73〜7.88 ms | — | 記録 |
| 12 | 全面の塗りつぶし 4096²：4 連結のつながった全面・画像全体の同じ色 | p95 33.2〜33.7・32.7〜33.1 ms | p95 30 ms | 未達（下の注） |
| 13 | 保存：合成の写真 6000×4000 の JPEG → 線形光で 50%（Lanczos3）→ JPEG q90（ファイルの読み書き・元のハッシュ・予算の確保・出力のダイジェストを含む） | 中央値 414〜420・最大 418〜426 ms（bilinear は中央値 289〜294 ms） | 中央値 0.5 秒 | 達成 |
| 14 | 一括：ドット絵の PNG 1,000 件（トリム → 最近傍 ×4、メモリの中で読み書き） | 通し 468〜510 ms（各回の最大） | 5 秒 | 達成 |
| 15 | 5 分の 44.1 kHz ステレオの読み取り ＋ 波形・ラウドネス（トゥルーピーク）：WAV・FLAC | 中央値 195〜198・336〜346 ms | 中央値 2 秒 | 達成 |
| 16 | 23 ケース（NFR-11〜15 の判定の条件の最後の文書・結果） | エディタの経路（3 スレッド・キャッシュ・差分。等倍の全体を描いたダイジェスト）と、別のエンジンで作り直した一括の経路（1・3・16 スレッド）で、値のダイジェスト・固定のコーデックの PNG と WAV のバイト列・保存の JPEG・一括の PNG のバイト列・解析の正規の形がすべて一致 | 一致 | 達成 |
| 17 | 保存の通し（6000×4000 → Lanczos3 50% → JPEG、予算の確保つき） | 実測 187〜188 MiB（見積もり 364.5 MiB） | 予算 4 GiB 以内 | 達成 |
| 17 | エディタ（4096² ＋ 筆 999 本 ＋ 8px を 20 本、キャッシュの確保つき） | 実測 163.5〜163.8 MiB（見積もり 206.8 MiB） | 予算 4 GiB 以内 | 達成 |
| 17 | 小さい予算：保存（128 MiB）・6000×4000 の写真をエディタで開く（64 MiB） | どちらも落ちずに Limit | 超える入力はエラー | 達成 |

スレッドの数による違い（`--threads 4,16 --only 11,12,13,14,15`、1 回、ロードアベレージ 4.1〜5.2。p50／p95、ms。保存・解析は中央値、一括は通し）：

| 項目 | 3 | 4 | 16 |
|---|---|---|---|
| ドット絵 2048²：形式の変換・最近傍の拡大 | 9.97／14.4・12.6／13.8 | 7.42／7.63・9.53／10.1 | 2.61／2.89・3.20／3.56 |
| ドット絵 2048²：減色 | 21.6／22.7 | 21.6／22.2 | 21.6／22.2 |
| 正規化の目標 | 38.3／39.7 | 37.5／37.9 | 35.8／36.3 |
| 24MP の写真・段 2：Lanczos3・鎖 | 16.3／18.8・16.8／17.1 | 11.9／12.2・15.9／16.4 | 11.9／12.1・9.00／9.15 |
| 24MP の写真・段 1：Lanczos3・鎖 | 59.6／64.5・65.8／68.3 | 54.8／56.5・50.4／51.4 | 17.8／20.2・18.5／20.8 |
| 筆（前の筆 5 万本）：8・32・64px | 0.50／0.56・5.84／6.14・23.6／24.2 | 0.46／0.54・5.80／6.03・23.5／24.0 | 0.47／0.55・5.84／6.01・23.4／24.1 |
| 筆のあとに最近傍 ×4（1024²）：8・32px | 1.33／1.96・6.79／7.61 | 1.04／1.46・6.56／7.25 | 0.89／1.11・6.31／6.88 |
| 全面の塗りつぶし：連結・画像全体の同じ色 | 28.3／35.6・26.6／33.3 | 20.1／21.1・19.7／20.0 | 7.21／7.49・6.73／6.92 |
| 保存（Lanczos3） | 420 | 358 | 227 |
| 一括 1,000 件 | 503 | 365 | 119 |
| 解析（WAV） | 199 | 171 | 136 |

- 筆・正規化・減色は、スレッドの数でほぼ変わらない。24MP の写真は段 2（各軸 1/4。bench edit の `PHOTO_LEVEL`）で判定する（段 1 は 3 スレッドで p95 64〜72 ms）。
- 段 10 の途中（コミット c8286e7。`render_cached` で等倍の全体を描いていたとき）との比較（p95）：筆のあとに最近傍 ×4 の 1024²・8px は 18.1〜19.3 → 1.86〜2.17 ms、32px は 23.0〜23.6 → 7.62〜8.04 ms、2048² は 60〜72 → 2.1〜7.9 ms。24MP の写真の鎖は、等倍で描いた仮の値 266〜268 ms → 段 2 で 16.8〜17.2 ms。
- NFR-11 の正規化：ラウドネスの解析そのものはキャッシュに当たる（解いた回数 0）が、目標の利得を求める `analysis::loudness::Measured::gain_to` が候補ごとに積分ラウドネスを全ブロック（5 分で 2,997 ブロック）で数え直し（O(ブロック²)）、32〜38 ms かかる（使い捨てのテストで確かめた）。操作そのものの時間で、16 スレッドでも p95 36 ms。速くするには、値を変えずに数え直しを減らす並べ方が要る（後の段）。
- NFR-12 の 64px の筆と全面の塗りつぶし：差分の計画と実行器はどちらも 0.1 ms 未満で、残りは描く操作そのもの。64px は範囲外（目標の範囲は筆 32px まで）で、記録だけにして判定しない。塗りつぶしは 4 スレッドで p95 約 21 ms、16 スレッドで約 7 ms。
- NFR-12 の 32px の筆のあとに最近傍 ×4 が続く文書：表示の経路で、筆は差分の適用、下流の最近傍 ×4 は変わったタイル（筆 1 本あたり平均 19 枚）だけを描く。32px の筆そのものが 5.5〜5.9 ms、最近傍のタイルが 1〜2 ms で、p95 7.62〜8.04 ms（3 回のうち 1 回が 0.04 ms 超え。境目）。実行器の側で値を変えずに減らせるものは入れ終えた（さらに縮めるには、筆か最近傍の範囲の描画の実装を速くする）。4・16 スレッドでは p95 7.25・6.88 ms。
- 減色（Indexed8 への変換）は 2048² の 16 色のスプライトでは目標に入るが、色の多い最悪の形（1024² の乱数を 256 色に。docs/editing.md §16 の段 5 の実測で 316〜496 ms）では届かないので、プレビューの対象外にした（古い結果を出したまま、描けたら差し替える）。表の判定は範囲外（記録だけで判定しない）。
- NFR-17 の判定は「実測 ≤ 予算」。実測が見積もり × 1.25 ＋ 4 MiB を超えたら注を出す（今回はなし）。基準は、実行の場を作るだけの子（保存のケースはアプリのコーデックの組 `full_codec_set` も作る子）で、保存で 8.3〜8.4 MiB、エディタで 2.5 MiB。エディタの実測には、開いた文書（筆 999 本）とセッションの履歴も入る。
- 負荷：2 回目の途中でケースごとのロードアベレージが 10.4 まで上がった（正規化・写真・筆のケース）が、p95 は 1・3 回目と大きく変わらない（違いは最大で段 1 の鎖の約 4 ms）。32px の筆のあとに最近傍 ×4 の 8 ms 超えは、いちばん負荷の低い 1 回目（ケースのロードアベレージ 3.6）で出た。段 10 の最初の試し（ロードアベレージ 12.8〜16.3）では、5 万本の筆の p95 が 8〜15 ms に跳ねた。

M11 の実測（NFR-01〜07 の測り直しと M11 の計測。2026-10-20。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、コミット fbd7580（確保器 `kura_mac::ReturningAllocator` を入れたあと。NFR-05 の M10 は d6edff9）。ほかのアプリが動いている状態（ロードアベレージ 3.4〜7）で測った。seed は 2 つ：更新後の初回は M10 の seed 10 万件（スキーマ 6。DB 51.8 MB ＋ WAL 10 MB）の APFS の写し、落ち着いた状態は M11 の seed 10 万件（`seed --items 100000 --analysis ready`。画像 70,151 件・音声 9,968 件に偽の事実、作り方の指紋あり））：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 01 | 起動から最初のタイルの詳細を返すまで（M11 の seed、4 回。1 回目は初めて開いたとき） | 0.40〜0.58 秒（0.581・0.401・0.410・0.397） | 1.5 秒以内 | 達成 |
| 01 | 更新後の初回（M10 の seed の写し、3 回。スキーマ 6 → 9 を含む） | 1.39〜1.43 秒（うち更新 0.86〜0.90 秒：当てる前の確かめとバックアップ約 0.15 秒・0007〜0009・TRUNCATE。ログの `upgrade_ms`。サムネイルの作り方の指紋で 46,860 件を stale にする 71 ms は、開いたあとに起動のスレッドで最初のタイルの詳細と並んで動き、この時間には入らない） | NFR-01 の外（M11 の決定 1） | 記録（1.5 秒にも収まった） |
| 01 | 更新直後の 2 回目（同じ写し、3 回。サムネイルの作り直しと解析が走っている） | 0.39 秒（0.390・0.394・0.391） | 1.5 秒以内 | 達成 |
| 02 | `VITE_KURA_BENCH=1` の自動スクロール（M11 の seed、601 フレーム、有効な 3 回） | 60〜60.1fps・p50 17ms・p95 17ms・p99 18ms、20ms 超え 0 | 60fps | 達成 |
| 03 | 素材の事実のフィールドで一致が数千件まで（`bench query --fake-facts`。`透過:あり`・`ドット絵:あり`・`色数<=16`・`アニメ:あり`・`レート:48k`・`ビット:24`・`チャンネル:ステレオ`・`ラウドネス>-14`・`ピーク>-1`・`ループ:あり`・組み合わせ） | 一覧 0.6〜9.6 ms・パレット 10〜24 ms | 50 ms（計画の目安） | 達成 |
| 03 | 素材の事実のフィールドで一致が 6〜9 万件（広い条件） | `-透過:あり` 43 ms（パレット 51 ms）、`透過!=あり` 72 ms（75 ms）、`ドット絵:なし` 91 ms（114 ms） | 50 ms（計画の目安） | 目安を超える（下の注。M12 で直す：決定 17） |
| 03 | タグ 3 つの AND／全文検索 | 0.5〜0.9 ms／0.16〜19 ms | 50 ms／100 ms 以内 | 達成 |
| 04 | サムネイルのジョブ（`bench thumbs-job`、`assets --bench 24` の 168 件：2048² のアルファ付き PNG・3000×2000 の不透明な PNG・JPEG を 24 枚ずつ、64² のスプライト 96 枚。エンジン 144・ImageIO 24） | 105〜112 枚/秒 | 50 枚/秒以上 | 達成 |
| 04 | 大きな透過 PNG だけ（48 件。同時の確保 256 MiB） | 31 枚/秒（512 MiB なら 46 枚/秒）。エンジンを使わない（M10 の ImageIO の JPEG）と 194 枚/秒 | 50 枚/秒以上 | 下回る（判定の範囲。requirements.md の NFR-04） |
| 05 | 取り込み（35 KB の JPEG 4,000 件、M10 と M11 を交互に 3 回ずつ） | M10 7,561〜7,880 件/秒、M11 7,450〜7,666 件/秒（−2%） | ディスクの速度が上限 | 達成（誤差の範囲。台帳のトリガで遅くならない） |
| 07 | 10 万件を表示（自動スクロールのあと、アプリ＋WebContent＋GPU＋Networking の phys_footprint の合計、有効な 3 回） | 334〜339 MB（アプリ 53〜57・WebContent 248〜249・GPU 27〜28・Networking 5） | 500 MB 以内 | 達成 |
| 07 | ジョブが動いている間（225 件のライブラリで、サムネイル 206 件と解析 217 件を GUI で走らせる。5 分の曲 5 本を含む） | 最大 553 MB（アプリ 150 MB）。ジョブのあとアプリ 124 MB・合計 253 MB に戻る | NFR-07 の外（NFR-17 の一括の予算で数える。M11 の決定 2） | 記録 |
| 07 | 同じ、確保器を入れる前（libmalloc のまま） | 最大 956〜968 MB（アプリ 588 MB）。ジョブのあとも 150 秒たってアプリ 588 MB・合計 712 MB のまま（空の MALLOC_LARGE 445 MB を libmalloc が抱えたまま） | — | 確保器で直した（§7、ADR-163） |

- **マイグレーション**（`bench migrate --runs 3`、M10 の seed 10 万件）：開く処理の全体 713〜715 ms（バックアップ 42〜43 ms、0007 667〜671 ms、0008 1 ms、0009 0.2 ms、TRUNCATE 0.7 ms）。21 表の行数 504,767 が当てる前と同じ、`foreign_key_check` 0 件、FTS の照合と `quick_check` は ok、台帳と items は 1 対 1（10 万行）。段 1 の値（ロードアベレージ 9〜12）は docs/data-model.md §5。
- **NFR-01 の測り方**：開いたことのログ（「起動から前回のライブラリを開くまで」「起動から最初のタイルの詳細を返すまで」）の `upgraded`・`upgrade_ms` で、更新後の初回と 2 回目以降を分ける（docs/data-model.md §5）。
- **NFR-03 の広い条件**：遅いのは、数万件の 32 バイトのハッシュで items を引くところ（一致する事実の集合を作るだけなら 5 ms）。整数の鍵で引けば約 13.5 ms の見込み（seed で台帳の ID と items の ID がたまたま一致することを使って測った値。列を足したときの値は推測）。比べると、既存の `種類:画像`（7 万件）は 9〜18 ms。M12 で台帳と版の表を触るときに items に `blob_id` を持たせて直す（M11 の検証のあとのユーザーの決定 17。roadmap.md の M12・ADR-161）。 **M12 で直した**（ADR-166）：`items.blob_id`（0010）で引き、⌘K の件数と未解析の件数を接続 2 つで同時に数えて、広い条件も一覧 27〜37 ms・パレット 25〜40 ms（2026-10-24、同じ写し・同じ機械で M11 の形は 44〜103 ms・53〜127 ms）。
- **アニメの検索を「格子の設定 ?? 解析のコマ」にしたあと**（M11 の決定 16。2026-10-20、同じ写しに擬似の格子 719 件を足して設定は 1,436 件。ロードアベレージ 9〜10、3 回。コミット a67c536）：`アニメ:あり`（4,233 件）一覧 7.8〜8.4 ms・パレット 26〜27 ms、`種類:画像 アニメ:あり` 7.7〜8.6 ms・27〜28 ms、`透過:あり アニメ:あり` 10〜11 ms・22〜23 ms、`透過:あり アニメ:なし` 11〜12 ms・29〜30 ms、`種類:画像 ドット絵:あり` 3.2〜3.9 ms・26〜28 ms（同じ AND の種類を `+i.kind` にする前は、`種類:画像 アニメ:あり` 27 ms・46 ms、`種類:画像 ドット絵:あり` 22 ms・45 ms）。広い条件の `アニメ:なし`（65,918 件）は 90〜93 ms・98〜102 ms、`-アニメ:あり`（95,767 件）は 50〜51 ms・67〜68 ms、`種類:画像 ドット絵:なし` は 96 ms・120 ms（種類の索引を使えば 84 ms・101 ms）で、上の広い条件と同じ原因なので M12 で直す。
- **一覧の概要**（`items_get` の 200 件。M11 の seed、素材の値を JOIN する）：0.25〜0.27 ms（M2 は 0.16 ms）。
- **解析**（`bench analyze --src`。実ファイルの見本。確保器を入れたあと。予算 4 GiB・一括のプール 12）：画像 17 件（JPEG 2 件は読まない）で 136 件/秒・1 件の p50 3.0 ms・p95 38 ms（2048² の PSD・PNG）・ピーク 43 MB。音声 10 件（5 分の曲 5 本を含む）で 7.06 件/秒・p50 30 ms・p95 329 ms・ピーク 150 MB（確保器を入れる前は 483 MB。速さは −1.6% で誤差の範囲）。
- **HEIC の見出し**（決定 15。`bench analyze --src`、ImageIO で書いた中身の違う 4032×3024 の不透明な HEIC（平均 2.71 MB）。ページキャッシュに載った状態。ロードアベレージ 11〜12）：1 件のジョブで見出し 2.1〜2.3 ms（ImageIO の最初の呼び出しを含む）。1,000 件のジョブで、見出しは p50 0.62〜0.63 ms・p95 0.70〜0.72 ms・最大 2.1〜2.2 ms、ジョブ全体（1 件ごとに処理中の印と書き込みの 2 回のコミットを含む）は 0.73〜0.74 秒（約 1,350 件/秒）、ピーク 19 MB。うちファイル全体を読むのは p50 0.15 ms（Platform の段の形は入力を全体読んで ImageIO に渡す）。8064×6048（6.2 MB）の見出しは 1 件で 2.9 ms。アルファのある 3000×2000 の HEIC は見出し 2.0 ms ＋ 読んで解くのに 128 ms・ピーク 111 MB。ページキャッシュにないとき（`purge` は管理者の権限が要るので測っていない）は、ファイルを読む分が増える。
- **試聴の PCM・アニメの帯**：§4 の「`/pcm` と `item_anim_get` をジョブにしない理由」。
- **kura:// と CSP の自己点検**：§4.2（最後のコミットでも build で確かめた）。
- **形式の見本**（`assets`・`assets --bench 24` の出力と解析の計測の実ファイル、合わせて 227 件を `kura-devtools import`）：取り込み・サムネイル・解析が 5 秒で終わる。サムネイルを作れなかった 18 件はすべてジャケットのない音声（ADR-34）で、画像・フォント・3D はすべて作れた。透過があるのにサムネイルが JPEG のものは 0 件。

M12 の実測（NFR-11〜13・17 のアプリの道。M12 の段 6。2026-10-24。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、コミット e5eda84 にベンチ（`bench editor`・`bench save`）を足したもの、予算 4 GiB（取り置き 1 GiB）、合成の入力（ChaCha8。bench edit と同じ生成器・同じ文書・同じ手）。画面（IPC・WebKit）は含めない。エディタは `bench editor --threads 4,16 --runs 3 --tile-format rgba`（タイルはフロントの今の既定の RGBA8。ケースごとのロードアベレージ 3.0〜4.5）、保存は `bench save --threads 4,16 --runs 3`（4.2〜8.7。1 回目の始めが 8.7）。判定はプレビュー・一括のプールを 3 スレッドにしたもの（ADR-154）。3 回の幅。生の結果は作業用の scratchpad の `m12/bench/`）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | エディタの 1 手（`edit::editor::step`：手を受けてから表示の値と変わったタイルの一覧ができるまで）：ドット絵 2048² のパレット・形式の変換・キャンバス・最近傍・トリム・格子の分割 | p95 0.05〜0.08・14.4〜15.0・3.57〜3.72・13.8〜14.1・1.97〜2.18・2.57〜3.10 ms | エンジンの中 p95 25 ms | 達成 |
| 11 | 同：24MP の写真・段 2（切り抜き・Lanczos3 40〜60%・鎖の切り抜き） | p95 0.12〜0.24・18.2〜18.7・16.9 ms（段 1 は記録：0.57〜0.84・63.7〜64.5・67.6〜68.6 ms） | 同上 | 達成 |
| 11 | 同：減色（16 色のスプライトを Indexed8 に） | p95 27.3〜29.2 ms | 対象外 | 範囲外 |
| 11 | `edit::editor` の上乗せ（1 手 − その中の表示の時間 `ViewInfo.ms`。手の適用と計画は両方に入る） | 0.03〜0.05 ms（下書きの依頼・文書の差分・表示の情報・配信用の表示の差し替え） | — | 記録 |
| 11 | 1 手 ＋ 変わったタイルの書き出し（`tile::serve`、RGBA8、フロントと同じ 6 本同時）＝ 50 ms のうち Rust の中の分 | p95 最大 18.9 ms（写真の Lanczos3）。ドット絵の最近傍は 256 枚（64 MiB）を 1.2〜1.5 ms、写真の段 2 は 6〜24 枚を 0.07〜0.21 ms で書き出す | 50 ms（IPC・WebKit を含む全体） | 記録（残り約 31 ms が IPC・WebKit の枠。全体は画面で測る） |
| 12 | 筆 1 本（500 点）の確定、4096²・前の筆 0・999・5 万本：1・8・32px | p95 0.18〜0.30・0.48〜0.75・5.87〜6.41 ms（64px は範囲外で 23.6〜25.0 ms） | 8 ms | 達成 |
| 12 | 筆のあとに最近傍 ×4（1024² → 4096²・前の筆 999 本）：8・32px | p95 1.88〜2.00・7.78〜8.01 ms | 8 ms | 未達（32px で 3 回のうち 1 回が 0.01 ms 超え。M10 と同じ境目） |
| 12 | 全面の塗りつぶし 4096²：4 連結のつながった全面・画像全体の同じ色 | p95 35.1〜35.2・29.7〜39.9 ms | 30 ms | 未達（M10 と同じ。操作そのもの） |
| 13 | 保存のジョブ全体（`start_save` → ジョブ → 読む → 描く → 書く（fsync）→ 置く → コミット → Done の知らせ）：24MP の JPEG → 線形光で Lanczos3 50% → JPEG q90 の上書き（そのアイテムの最初の保存） | 中央値 454〜470・最大 468〜965 ms（965 ms はロードアベレージ 8.1 の 1 回目の 1 件。2・3 回目の最大は 475・468 ms） | 中央値 0.5 秒 | 達成（余裕 30〜46 ms） |
| 13 | 同じ写真・同じ実行の場で M10 の道（`bench_edit::batch::save_once`：エンジンの中の読み・描き・書き） | 中央値 414〜423 ms（負荷の高い 1 回目は 515 ms） | — | 記録（ジョブの上乗せ 33〜49 ms） |
| 13 | うち積んでから動き始めの知らせまで・`start_save` の呼び出し | 中央値 0.56〜1.09・0.35〜0.75 ms | — | 記録 |
| 13 | 参考：2 回目の上書き（bilinear 50%）・途中の版に戻す（作り直し）・別名で保存・元に戻す（使い直し）・ドット絵 2048² の PNG の上書き（筆 20 本） | 中央値 333〜339・451〜462・458〜467・2.2〜5.6・95〜103 ms | — | 記録 |
| 17 | エディタを閉じたあとの予算の使用量 | 19 ケース × 3 回 × 3 つのスレッドの数で、すべて開く前と同じ（取り置き・対話・持ち続ける分・一括が 0） | 戻る | 達成 |
| 17 | 開いている間の取り置き・手のあとに持ち続けた確保 | 1024 MiB・1024 MiB（キャッシュの確保は上限＝取り置きの量で立てる） | — | 記録 |
| 17 | 24MP の JPEG を開いて段 2 で鎖の切り抜きを 10 手、等倍に切り替えて 11 手、閉じる（子プロセス） | 予算で数えた使用量の最大 1032 MiB（段 2）・1111 MiB（等倍まで。200 µs ごとに見た値）、peak memory footprint − 基準の子 1166〜1187 MiB | 予算 4 GiB 以内 | 達成 |

スレッドの数による違い（p50／p95、ms。回の中央の値。保存は中央値／最大）：

| 項目 | 3 | 4 | 16 |
|---|---|---|---|
| ドット絵 2048²：形式の変換・最近傍の拡大 | 10.2／14.8・12.7／14.0 | 7.55／7.87・9.40／9.91 | 2.56／2.90・3.16／3.55 |
| 24MP の写真・段 2：Lanczos3・鎖 | 15.9／18.3・16.5／16.9 | 11.8／12.0・15.5／15.8 | 11.8／12.0・8.96／9.12 |
| 24MP の写真・段 1：Lanczos3・鎖 | 58.9／63.8・64.8／67.7 | 47.2／55.3・50.0／51.4 | 18.2／20.1・18.8／23.2 |
| 筆（前の筆 5 万本）32px・筆のあとに最近傍 ×4（1024²）32px | 5.93／6.31・6.65／7.80 | 5.88／6.41・6.44／7.26 | 5.88／6.08・6.36／6.81 |
| 全面の塗りつぶし：連結・画像全体の同じ色 | 29.4／35.2・28.0／34.1 | 21.5／22.1・20.6／21.0 | 8.09／11.6・7.23／8.16 |
| 保存のジョブ全体（Lanczos3） | 456／475 | 400／412 | 272／282 |
| 同じ写真の M10 の道（`save_once`） | 423／428 | 356／361 | 231／238 |

- **エンジンの外の上乗せはほとんどない**：1 手の時間は M10 の「エンジンの中」（§13 の M10 の表）とほぼ同じで、`edit::editor` が足す分（手の受け付け・下書きの依頼・文書の差分・表示の情報・配信用の表示の差し替え）は 0.03〜0.05 ms。タイルの書き出しをしない形（`--no-tiles`、2 回）でも同じ値（最近傍 p50 12.1〜12.7、写真の Lanczos3 15.8〜16.1、32px の筆 5.7〜5.8 ms）。
- **PNG のタイルは次の手を遅くする**（`bench editor --runs 3` で RGBA8 と PNG を両方書き出した記録。ロードアベレージ 3.9〜11.1。負荷の低い 1・3 回目で比べる）：1 手のあとに PNG を書き出すと（PNG はプレビューのプールで書く。`tile::serve`）、次の手が 20〜35% 遅くなる（最近傍 p50 12.7 → 17.0〜17.9 ms、写真の Lanczos3 16 → 20.3 ms、32px の筆 5.8 → 7.1〜7.6 ms で p95 は 3 回のうち 2 回 8 ms 超え、塗りつぶし 29 → 34〜38 ms）。PNG そのものも 1 枚 0.1〜0.6 ms かかる（写真のタイルは 0.41〜0.55 ms・約 70〜100 KB、ドット絵は 0.1〜0.2 ms・3.5〜42 KB）。6 本同時で、写真の段 2 の 24 枚が 3.2〜3.7 ms、段 1 の 96 枚が 13.4〜14.0 ms、4096² の 256 枚が 6.4〜7.0 ms（RGBA8 は 1 枚 0.02〜0.07 ms・256 KiB、256 枚で 1.2〜2.0 ms）。タイルの形式の判断（段 5 で WebKit で測る。`src/features/editor/image/tiles.ts` の `TILE_FORMAT`。今は RGBA8）の材料：RGBA8 は書き出しが速く次の手を遅くしないが、1 回で送るバイトが大きい（4096² の全面が変わると 64 MiB）。
- **見える範囲だけを描く形**（`--viewport 1600x1000`、等倍で見るケースだけ、2 回）：ドット絵の 6 操作は p95 0.05〜6.5 ms（見える 28 枚。最近傍は 2.1〜2.2 ms）。塗りつぶしは p95 34.5〜40.9 ms で変わらない（塗る区間を決めるのに画像の全体を見るので、範囲を絞っても描く量が減らない）。
- **確保器（ADR-163）の影響**：bench edit（エンジンの中）を確保器ありと、`#[global_allocator]` を外した一時のビルドで 2 組ずつ比べると、音声の手は確保器ありで約 5 ms 遅い（利得 p50 8.4〜8.7 → 13.9〜14.0、フェード 12.1〜12.7 → 17.1〜17.3、正規化 36.1〜37.6 → 41.7〜42.1 ms）。減色も同じく約 5 ms 遅い（20.2〜20.3 → 25.5〜26.2 ms）。5 分のステレオの値（約 100 MiB）など 1 MiB 以上の確保を毎手 `mmap` で取り直し、ページを 0 で埋め直すため。画像のタイル（256 KiB）は libmalloc のままなので、ドット絵・写真・筆は変わらない。M12 のエディタは画像だけなので NFR-11・12 の判定は変わらないが、M13 の音声エディタで効く（正規化の p95 は M10 の 38〜40 ms（未達）から 43〜44 ms に）。
- **保存のジョブの上乗せ 33〜49 ms**（同じ回・同じスレッドの数の M10 の道との中央値の差。スレッドの数によらない）の内訳：待ち行列 0.6〜1.1 ms、`start_save` 0.35〜0.75 ms、出力の `sync_all`（macOS では `F_FULLFSYNC`。3.5 MB を同じボリュームに書いて別に測ると p50 7.5 ms、`fsync` なら 0.5 ms）。DB は `synchronous = NORMAL`（WAL）なのでコミットは同期しない。残りの約 25〜40 ms（ファイルから流して読む・文書を DB から読む・予告と配置とコミットのトランザクション・後のジョブを積む・ジョブの終わりの書き込み）は段ごとに分けて測っていない。
- **NFR-17**：予算で数える使用量は、開くとキャッシュの確保（上限 1 GiB）が立ち、手の間は 1024 MiB、等倍の 24MP を描く間の最大が 1111 MiB。実際のフットプリントは 1166〜1187 MiB（予算で数えた最大より 55〜76 MiB 多い。デコードの一時の領域など。見積もり × 1.25 ＋ 4 MiB の注の線の内）。どれも予算 4 GiB の内で、閉じると取り置き・確保が 0 に戻る。エディタの値とキャッシュは NFR-07 の外（NFR-17 の予算で数える。ADR-154）。
- **画面を使わないと測れずに残ったもの**：NFR-11 の 50 ms の全体（`edit_step` の IPC の往復と DTO・kura:// でのタイルの取得・`ImageData`／`createImageBitmap`・キャンバスへの描画）、NFR-07 のエディタを開いたとき（ライブラリの表示の分：アプリ＋WebContent＋GPU。WebContent が持つタイルの `ImageBitmap` を含む）、保存のボタンから終わりの知らせが画面に出るまで、音声の NFR-11（エディタは M13）。

M13 の実測（音声エディタ。M13 段 7。2026-11-06。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26、内蔵 SSD、リリースビルド。プールは 3 スレッド（判定の条件）。アプリは `MallocSpaceEfficient=1`（ADR-183）で動き、`bench edit`・`mem_smoke` も同じ設定で測る。ロードアベレージ 4〜9。`bench edit` は 3 回の幅）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 01 | 10 万件（seed ＋ 60 分・3 分の音声）：起動から一覧の ID まで・最初のタイルの詳細まで | 498 ms・511 ms | 1.5 秒 | 達成 |
| 02 | `VITE_KURA_BENCH=1` の自動スクロール（601 フレーム。`/wave` を出すようにしたあと） | 60fps・p50 17ms・p95 17ms・p99 18ms、20ms 超え 0 | 60fps | 達成 |
| 07 | 10 万件を表示（自動スクロールのあと、アプリ＋WebContent＋GPU＋Networking） | 295 MB（アプリ 52・WebContent 215・GPU 22・Networking 5.8） | 500 MB | 達成 |
| 07 | 同じライブラリで 60 分のエディタを開いて落ち着いた間 | 397 MB（アプリ 60・WebContent 307・GPU 24・Networking 5.8）。開いた直後の 3〜5 秒だけ合計 約 690 MB（GPU 278〜281・WebContent 338。5 秒で GPU 46、20 秒で 24 MB に戻る）。閉じると 312 MB | ライブラリの表示の分は 500 MB（エディタの値は NFR-17） | 達成（直後の山は記録） |
| 11 | 画面の往復（`edit-roundtrip`。手を含む `edit_step` を送ってから表示が届くまで）：60 分の gain の数の欄（前にフェード） | p50 4・p95 4・最大 5 ms | p95 50 ms | 達成 |
| 11 | 同じ：フェードのハンドル | p50 1〜2・p95 3〜5・最大 7 ms | p95 50 ms | 達成 |
| 11 | 同じ：操作を足す手（`addNode`）。WAV の遅延の源で 1 ms、FLAC の作業用のファイルで 131 ms（1 回） | 記録（下の「記録だけにしたもの」） | - | 記録 |
| 11 | 60 分の波形の面（`edit-wave`。続けてパン・ズーム） | 182〜199 フレーム、1 フレームの描画 p50 2〜3・p95 3〜4・最大 4 ms、16 ms 超え 0、段のタイルの取得 p50 1・p95 1〜6・最大 7 ms | 16.7 ms | 達成 |
| 11 | 手を止めてから揃うまで（画面。60 分） | gain：波形 約 1 秒・ラウドネス 約 3 秒（150 ms ごとの頼み直しのときは約 4 秒・約 20 秒。ADR-186）。フェードのハンドル：波形は手の中で直し、ラウドネス 約 2.3 秒 | - | 記録 |
| 11 | エンジンの中：音声 5 分の全体（`audio-gain`・`audio-fade`・`audio-normalize`） | p95 7.04〜7.47・0.14〜0.15・7.24〜7.76 ms（正規化は段 1 の前の 38〜40 ms から達成に） | p95 25 ms | 達成 |
| 11 | エンジンの中：60 分のエディタの区間 48 チャンク（fade・trim の終わり・ループ点・gain） | p95 1.93〜2.13・0.30〜0.35・0.29〜0.37・7.29〜7.61 ms。開く p50 15.1〜15.5 ms | p95 25 ms | 達成 |
| 11 | 同じ：180 分 | p95 4.38・0.67・0.66・9.03 ms。開く 15.2 ms | p95 25 ms | 達成 |
| 11 | 裏の仕事の計算（60 分・180 分。`work: true` を続けて頼む） | 波形の段 773〜813 ms・2,345〜2,386 ms、ラウドネスまで 2,833〜2,883 ms・8,940〜8,945 ms、1 回の区切りの最大 41.4〜45.6 ms・42.0 ms | - | 記録 |
| 11 | レート変換があるプレビュー：5 分の全体（44.1 → 48 kHz）、60 分のエディタの区間（48 → 44.1 kHz。末尾にレート変換があるときの gain） | p50 945〜949・p95 958〜971 ms、p50 231〜234・p95 329〜332 ms | 対象外（ADR-187） | 範囲外 |
| 12 | 全面の塗りつぶし（4096²）：つながった全面・画像全体の同じ色 | p95 36.2〜36.9・36.0〜40.1 ms（設定なしで 33.6〜35.0・28.0〜33.1 ms） | p95 30 ms | 未達 |
| 12 | 筆のあとに最近傍 ×4（1024² → 4096²・32px） | p95 7.77〜8.10 ms（設定なしで 7.14〜7.66 ms） | p95 8 ms | 未達（3 回のうち 1 回） |
| 13 | 保存：24MP の JPEG → 線形光で 50%（lanczos3）→ JPEG q90 | 中央値 418〜430 ms | 0.5 秒 | 達成 |
| 14 | 一括：ドット絵の PNG 1,000 件 | 通し 486〜508 ms | 5 秒 | 達成 |
| 15 | 5 分の曲の解析：WAV・FLAC | 中央値 219〜225・338〜351 ms（設定なしで 211〜214・327 ms） | 2 秒 | 達成 |
| 16 | 正しさの照らし（エディタ＝一括、スレッド 1・3・16。音声の全ケースを含む） | 一致 | 一致 | 達成 |
| 17 | `mem_smoke`（余裕なし。見積もり × 1.25 ＋ 4 MiB と N の両方以下）：60 分のエディタ | 通し 96.8〜97.0 MiB（N 262・見積もり 181.7） | 達成 | 達成 |
| 17 | 同じ：60 分の保存（3 回）：FLAC・ogg・WAV | 25.5・34.2〜34.3・25.4〜26.5 MiB（N 192）。時間は FLAC 約 30 秒・ogg 17.2〜17.5 秒・WAV 4.3〜4.4 秒 | 達成 | 達成 |
| 17 | 同じ：60 分の 1 手・解析 | 36.4〜36.9 MiB（N 128）・9.3〜9.4 MiB（N 96。2.56〜2.60 秒） | 達成 | 達成 |
| 17 | アプリの通し（footprint）：60 分の WAV を開く・手のあと、60 分の FLAC を開いて上書き | 34 MB、40〜42 MB（山 53 MB）、開く 2,966 ms（作業用のファイル 1.38 GB）、保存の山 79 MB、終わって 29 MB | 予算 4 GiB | 達成 |

- 強制終了の試験（`edit crash-loop --runs 40 --seed 7 --audio-minutes 6`）：40 回落として食い違い 0（保存 146 件・GC 95 件が終わり、失敗 0。落とした時点で動いていた保存 14 回・GC 25 回・staging の書きかけ 36 回）。A18（`long_tests`）は release で通る（開いて 8 手を当てるまでの源の読みは区間の 48 チャンクだけ）。
- 省メモリの設定の比べ（なし → あり）は確保器の項（§7。ADR-183）。`bench edit` の表の見出しに `MallocSpaceEfficient=` の値を出す。比べるときは値を `0` にして起動する。
- `LSEnvironment` が Finder と同じ起動の道（`open`）で効くことは、`ps eww` で確かめた。隠れた窓では WebKit が `requestAnimationFrame` を止めるので、波形の面は前に出るまで描かれない（不具合ではない。自動の操作で測るときは窓を前に出す）。
- **記録だけにしたもの**（M13 段 7 の利用者の決定：実測で目に見えて遅くなく、予算を超えなければ記録だけ）：
  - 操作を足す手（`addNode`）は全体の推論と波形の段の作り直しになる：60 分の WAV で 1 ms、FLAC で 1 回 131 ms（手を動かす間には起きない）。作り直しは裏の仕事で約 0.8 秒。
  - AAC の出力はメモリに持つ（`aac_max_output` まで。docs/editing.md §9.8）：60 分の m4a の保存は通し 252.7 MiB（ファイル 130.7 MB を含む）・22 秒で、予算 4 GiB に対して小さい。3 時間なら約 500 MiB の見込み。
  - 開いたファイルの handle を源に預けない（`OpenedSource`。docs/editing.md §9.11）：開くのは 60 分で 15 ms なので差は見えない。
  - 予算より大きい一括の要求の駐車（docs/editing.md §12.10）：小さい予算のときの動きで、既定の予算では起きない。今の形で十分。

M14 の実測（一括加工。M14 段 8。2026-11-21。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、コミット 25691f6 にベンチの検証の直し（後のジョブの時間・E4 の選び方・`mem_smoke` の確かめ）を足したもの、アプリと同じ渡しもの（アプリのコーデックの組・`MacDurability`・`MallocSpaceEfficient=1`）。判定は一括のプールを 3 スレッドにしたもの。`bench batch --threads 4,16 --runs 3`（ケースごとのロードアベレージ 4.4〜6.7）の 3 回の幅。生の結果は作業用の scratchpad の `m14/s8/`）：

| NFR | 項目 | 実測 | 目標 | 判定 |
|---|---|---|---|---|
| 14 | 一括：ドット絵の PNG 1,000 件（トリム → 最近傍 ×4）の上書き。`start_batch` から一括のジョブの終わり（Done）まで（読み書き・1 件ずつの fsync・区切りの F_FULLFSYNC・コミットを含む） | 2,701〜2,780 ms（待ち行列 8 ms ほど） | 5 秒 | 達成 |
| 14 | 同じ：別名（参考） | 2,857〜2,898 ms | — | 記録 |
| 14 | 同じ：一括の終わりから、後のジョブ（サムネイル・解析）が動き終えてジョブが最初に空になるまで（参考） | 1,360〜1,403 ms | — | 記録 |
| 14 | 同じ：4・16 スレッド（上書き・別名） | 2,318〜2,324・2,443〜2,487 ms、1,207〜1,250・1,373〜1,409 ms | — | 記録 |
| E4 | 一括の結果と、エディタで同じ手を保存した結果のファイルのバイト列（等間隔の 20 件。RGBA とパレットの PNG を半分ずつ） | 違い 0 件 | 一致 | 達成 |
| 17 | `mem_smoke`（予算を小さくして 1,000 件。通しが予算 × 1.25 ＋ 4 MiB 以下・予算で数えた一括の使用量が予算以下）：上書き・別名（予算 128 MiB） | 通し 12.4・13.2 MiB（予算で数えた最大 128.0・128.0 MiB。予算が足りずに待った要求は最大 3）、2.85・2.99 秒で全部当てた | 予算以下 | 達成 |
| 17 | 同じ：N → 1（1,000 コマのシート。予算 4 GiB） | 通し 548 MiB（予算で数えた最大 1,577 MiB）、1.01 秒 | 予算以下 | 達成 |
| 17 | 同じ：入らない予算（上書き 1 MiB・N → 1 64 MiB） | 落ちずに、入る小さな絵 200 件を当てて残り 800 件と N → 1 は TooLarge で失敗 | 落ちずにエラー | 達成 |

- エンジンの中の通し（M10 の `bench edit` の NFR-14。メモリの中で読み書き）は 0.5 秒ほどで、ジョブの通しとの差（約 2.2 秒）は、ファイルの読み書き（アプリのコーデックの組）・1 件ずつの fsync（約 0.5 ms × 1,000）・32 件ごとの F_FULLFSYNC（約 7.5 ms × 32）・行と版のコミット・後のジョブを積む分。16 スレッドでは 1.2〜1.25 秒。
- 予算で数える量は実際の確保より大きい（1 件ずつの一括は予算 128 MiB を使い切って数えても、通しは 12 MiB。N → 1 は 3 倍ほど）。見積もりは描く前の上限なので、小さな予算では待つ回数が増えるだけで、通しは 128 MiB でも 4 GiB でもほぼ同じ速さ（2.7〜3.0 秒）だった。予算で数えた使用量が予算を超えないのは予算の仕組みの不変条件なので、`mem_smoke` はそれに加えて、当てるケースで一括が予算を通って確保したこと、128 MiB で予算が足りずに待ったことを確かめる。
- 予算に依らない一括の固定の分（DB・行・スレッドの山）が 10 MiB ほどあるので、1 MiB のような予算では通しが予算を上回る（予算を超える入力は TooLarge で落ちずに失敗する）。判定は予算に入るケースで行う。

M15 の実測（プロジェクトの照らし直し。M15 段 8。2026-11-22。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド。`kura-devtools bench project --runs 5` を 2 回）：

| NFR | 項目 | 実測 | 目標 | 判定 |
|---|---|---|---|---|
| 18 | 素材 2 万ファイル・4.0 GB（うち 5,000 がアイテムと結び付く）、合成 10 万件のライブラリ：初めての照らし（2 万をハッシュ。ページキャッシュから読む） | 933・930 ms | 5 秒 | 達成 |
| 18 | 同じ：変わっていない照らし直し（5 回ずつ。ハッシュ 0） | 248〜294 ms（中央値 255・289 ms） | 1 秒 | 達成 |
| 18 | 同じ：素材の 1%（200 ファイル）を同じ大きさの別の中身に書き換えたあと（200 をハッシュ） | 310・315 ms | 1 秒 | 達成 |

- 合成のプロジェクトは、素材 2 万（画像・音声・フォント・3D・PSD・aseprite を重みで混ぜた乱数の中身。大きさは 16 KiB〜2 MiB の対数一様の重みを合計 4 GB に縮めたもので、実際は約 7.5 KiB〜0.94 MiB・中央値 約 84 KiB）、素材ごとの `.import` の添えファイル 2 万（照らさない形式）、照らさないキャッシュ `.godot/imported/` の 1,000。結び付く 5,000 は、同じハッシュのアイテムを計測用のライブラリに足してある（`seed` の実ファイルは共通のひな形で、アイテムのハッシュと中身が合わない）。
- 変わっていない照らし直しでも、4 万余りの項目（素材と添えファイル）を一覧にして、取り込める形式の素材 2 万だけの大きさと時刻を見て、2 万行すべてを中身の持ち主と照らし直して書き直す（`seen_at` を付け、付かなかった行を見えなくなったものとして消すため）。内訳は測っていない。目標に対して 3 倍以上の余裕があるので、書く行や照らす行を絞る直しはしない。
- 測り方の条件：変わっていない照らし直しは、初めての照らしの直後に続けて回したもので、ファイルのメタデータはキャッシュに乗っている。ほかのジョブは動かしていない。2 回目の実行はプロジェクトを作り直さずに使い直した（JSON の `reused`。初めての照らしも、直前の回で読んだファイルをページキャッシュから読む）。
- 段 8 の検証の直しのあとに、同じプロジェクトを使い直して 3 回目を測った（判定をすべての回の等しさにした道具で `ok: true`）：初めて 2,250 ms・変わっていない 212〜254 ms（中央値 250 ms）・1% を書き換えたあと 267 ms。初めてが 1・2 回目より遅い理由は確かめていない（間にビルドやアプリの確かめをしていたので、ページキャッシュから外れたファイルをディスクから読んだ可能性がある）。どれも目標の内。

M16 の実測（依存の自作化の前後。M16 段 11。2026-11-23〜24。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド。前はコミット b4c6ba9（M16 の計画を書いたコミット。コードは M16 の前と同じ）、後は e3b4d8e（段 10 まで）を、同じ機械で続けて測った。機械ではほかの処理も動いていて、ロードアベレージはベンチの間 9〜19、組み立ての間 7.5〜22.5 だった。組み立てと 60 分の FLAC の保存の測り直しは前と後を交互に回し、ベンチ（`bench edit`・`bench batch`・`mem_smoke`）は後 → 前の順に 1 回ずつ回した。前の `bench edit` は NFR-13・14・15 だけ、前の `mem_smoke` は 60 分の保存だけを回した（スレッドの数などの条件は同じ））：

| 項目 | 前 | 後 | 注 |
|---|---|---|---|
| アプリ（`kura-app`）が連れてくるクレート（名前と版。ワークスペースのクレートを含む。`cargo tree -e normal`・aarch64-apple-darwin） | 327 | 301 | 外れた：symphonia の 9 つ（段 10 で外した直接の 7 つと、それらが連れていた common・metadata）と、それらが連れていた num-complex・num-traits・regex-lite、gif・weezl、md-5、tungstenite とその依存（sha1・httparse・data-encoding・rand・chacha20 など）。足した：aac-tables |
| kura-engine・kura-core が連れてくるクレート（同じ数え方） | 102・136 | 82・104 | png・miniz_oxide は直接の依存でなくなった（残るのは Tauri の muda・tauri-codegen と resvg の tiny-skia が連れてくる分） |
| Cargo.lock のクレート（dev 依存を含む） | 576 | 565 | 照合の相手（png・gif・weezl・miniz_oxide・fdeflate・tungstenite）は dev 依存に残る。symphonia・md-5 はロックファイルからも消えた |
| 第三者のライセンスの一覧（`THIRD_PARTY_LICENSES.md` の件数） | 343 | 317 | MPL-2.0 は 14 → 6（symphonia の 9 つが外れ、aac-tables が入った） |
| アプリの release の組み立て（ターゲットを消してから。`cargo build --release -p kura-app`、前と後を交互に 2 回） | 173・190 秒（組むクレート 342） | 169・206 秒（316） | 差はロードアベレージの揺れの内（どちらも約 3 分） |
| アプリのバイナリ（strip 済み） | 35,514,288 バイト | 34,850,704 バイト | −663,584 バイト（−1.9%） |

| NFR | 項目 | 前 | 後 | 目標 | 判定 |
|---|---|---|---|---|---|
| 13 | 保存：6000×4000 の JPEG → Lanczos3 50% → JPEG q90（中央値） | 427〜441 ms | 424〜425 ms | 0.5 秒 | 達成 |
| 14 | 一括のジョブの通し（`bench batch --runs 3`。ドット絵の PNG 1,000 件・トリム → 最近傍 ×4 の上書き。積んでから Done まで） | 2,765〜2,802 ms | 2,712〜2,742 ms | 5 秒 | 達成 |
| 14 | 同じ：後のジョブ（サムネイル・解析）が動き終えるまで（参考） | 1,444〜1,463 ms | 1,142〜1,152 ms | — | 記録 |
| 14 | 同じ：E4（エディタで同じ手を保存した結果とのバイト列の違い） | 0 件 | 0 件 | 一致 | 達成 |
| 14 | エンジンの中の一括（`bench edit` の bulk。メモリの中で PNG を読み書き） | 498〜506 ms | 442〜465 ms | — | 記録 |
| 15 | 5 分の 44.1 kHz ステレオの読み取り ＋ 波形・ラウドネス（トゥルーピーク）：WAV・FLAC（中央値） | 227〜229・350〜426 ms | 225〜227・330〜338 ms | 2 秒 | 達成 |
| 17 | 60 分の保存（`mem_smoke` の `audio_60min_save_stays_within_n`。合成の 48 kHz ステレオの源から書くので、M16 で変わったのは FLAC の書き出しの MD5 だけ）：FLAC・ogg・WAV の通しと時間 | 25.4・34.3・25.3 MiB、31.4・17.7・4.5 秒 | 25.4・34.6・25.4 MiB、32.4・17.9・4.6 秒 | N 192 MiB | 達成 |

- 後の `bench edit --runs 3`（全部。前は NFR-13・14・15 だけなので、ほかは M10〜M13 の記録と比べる）：NFR-16 はすべて一致、NFR-17 は予算以内・小さい予算で Limit。未達は 3 つあり、どれもコーデックを通らない（M16 で触っていない）操作。1 つは M10 から同じ所の全面の塗りつぶし 4096²（2 つの p95 が 35.2〜122 ms）。2 つ目は筆のあとに最近傍 ×4 の 32px（p95 7.91〜8.11 ms。今回は 3 回のうち 2 回、前の記録は 3 回のうち 1 回）。3 つ目は、M10 では達成していた Lanczos3 の縮小（p95 39.2 ms）と鎖（切り抜き → Lanczos3 → グレー。p95 28.5 ms）の 3 回目だけで、そのケースのロードアベレージは 14.4・13.7（ほかの回は 9.6〜12.0）。
- 後の `mem_smoke`（`--include-ignored`、13 件。うち 6 件は子のプロセスの入口）：すべて達成。60 分のエディタ 96.9 MiB（N 262）・1 手 37.2 MiB（N 128）・解析 9.5 MiB（N 96。2.67 秒）、一括 1,000 件の上書き・別名 10.4・12.8 MiB（予算 128 MiB）。
- 60 分の FLAC の保存は書いたバイト数が同じ（570,243,618 バイト）。上の表の 1 回では後が 1 秒ほど長かったが、前と後を交互に 2 回ずつ測り直すと前 51.5・69.5 秒、後 43.4・42.1 秒で（どちらも上の表より遅く、揺れが大きい）、後が遅いとは言えない。MD5 を md-5 0.11 から自作（`codec/md5.rs`）に替えた分も、60 分の標本と同じ大きさ（691 MB）の乱数のバイト列を 16 KiB ずつ渡して 3 回、自作 376〜679 MB/s・md-5 370〜614 MB/s で、遅くなっていない。
- 長いファズ（M16 で触った読み手・書き手の 14 対象。種は `export_seeds`）：stable の変異（release、各 60 秒）で合わせて約 6,132 万回、cargo-fuzz（release ＋デバッグの検査 ＋ ASan、`-fork=4`、4 対象ずつ並べて各 30 分）で合わせて約 6,617 万回回し、どれも何も見つかっていない（crash・oom・timeout が 0。`fuzz/artifacts/` に新しい入力はない）。
  - cargo-fuzz：lzw 約 2,780 万回・audio_source 約 1,467 万回・inflate 約 896 万回・png_write 約 394 万回・decode_ogg 約 288 万回・decode_flac 約 245 万回・decode_anchor 約 219 万回・decode_png 約 108 万回・deflate 約 106 万回・decode_m4a 約 69 万回・decode_aac 約 23 万回・decode_psd 約 18 万回・decode_aseprite 約 2.2 万回・decode_gif 約 1.9 万回。2 組目（decode_png・decode_gif・decode_aseprite・decode_psd）と 3 組目の始めはロードアベレージが 200〜400 に上がっていた。そのため decode_gif・decode_aseprite・decode_anchor は、30 分でも M10 の 10 分の回数（2.3 万・2.2 万・764 万回）に届かなかった。この 3 つは、rayon を 1 本にしてもう一度 30 分ずつ回した：decode_gif 約 6.6 万回・decode_aseprite 約 2.5 万回・decode_anchor 約 1,465 万回で、どれも M10 の 10 分の回数を超え、何も見つかっていない（この間もロードアベレージは 30〜98 で、decode_gif・decode_aseprite は最初の種の流しに 12〜13 分かかった）。
  - stable の変異：anchor 約 1,344 万回・aseprite 約 1,209 万回・lzw 約 1,199 万回・gif 約 538 万回・ogg 約 515 万回・psd 約 389 万回・inflate 約 255 万回・png_write 約 192 万回・png 約 153 万回・audio_source 約 143 万回・flac 約 130 万回・deflate 約 36 万回・m4a 約 20 万回・aac 約 8 万回。
  - stable の変異の GIF の約 538 万回は、M10（gif クレート）の約 1,207 万回の半分ほど（段 8 のあとは 419 万回）。段 8 から途中で切れた GIF も読む（ADR-225 (1)）ので、読めて解析まで進む入力が増えたため。同じ入力（育ったコーパス 1,448 本と、それぞれを 1/4・1/2・3/4 で切ったもの。合わせて 5,792 本）を前と後の `fuzz_decode` に流すと、読めたのは前 638 本（11%）・後 3,226 本（56%）だった。前と後がともに読めた 638 本だけで比べると、後の時間は前の 0.62〜0.82 倍（2 回。ロードアベレージの高い中で測った）で、1 本の読み取りは遅くなっていない。

M17 の実測（スペクトルとイコライザ。M17 段 9。2026-12-05。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド。`bench edit --runs 3 --threads 4,16`（コミット 9e2e513。ロードアベレージ 5.4〜35。3 回目の始めにほかのプロジェクトの処理が重なった）と、NFR-20 の最後の区切りを分けたあとの `bench edit --only 20 --runs 3`（5.6〜6.1）の 3 回の幅。判定はプール 3 スレッド（ADR-154）。画面は `VITE_KURA_CHECK=1` のリリース版を利用者が動かし（アプリの既定のプール：この機械で表示 4・まとめ 12）、ログの `計測` の行から読んだ。`mem_smoke` はほかの処理がある中で 1 回。ADR-241）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 07 | 60 分のエディタでスペクトログラムの面を出して落ち着いた間（アプリ＋WebContent＋GPU） | 363 MB（アプリ 50・WebContent 282・GPU 31） | ライブラリの表示の分は 500 MB（エディタの値は NFR-17） | 記録 |
| 11 | エンジンの中：15 秒・8 段の最小位相のイコライザのバンドの利得の手（境の内なので、手の中で状態の表を流し直して全体を描く。`audio-editor-15s-eq-gain`） | p50 15.5〜16.0・p95 17.8〜18.7 ms（4・16 スレッドで p95 14.7・12.0〜13.0 ms） | p95 25 ms | 達成 |
| 11 | 画面の往復（`edit-roundtrip`）：15 秒の曲でイコライザの点のドラッグ（20 回） | p50 5・p95 13 ms（setParam p95 13・commitPreview p95 7） | p95 50 ms | 達成 |
| 11 | 同じ：60 分の曲（境の外）で 8 段のイコライザの点のドラッグ（20 回） | setParam p95 4・commitPreview p95 2 ms、操作を足す手 12 ms | p95 50 ms | 達成 |
| 19 | 曲線（512 点。`edit_eq_curve`）の往復（画面の `edit-spectrum`。9 回 × 10） | p50 1〜2・p95 1〜5・最大 5 ms | p95 16.7 ms | 達成 |
| 19 | スペクトルの面の 1 回の描画（同じ。1 回 240〜480 フレーム） | p50 0〜1・p95 1〜2・最大 2 ms、16.7 ms 超え 0 | p95 16.7 ms | 達成 |
| 20 | 利得の手から、流し解きを終えて新しい rev の表示まで（`audio-eq-<長さ>-settle`。5 回の最大）：5 分・60 分 | 271〜295 ms・3,064〜3,167 ms（全部を回した回は 261〜267 ms・2,882〜3,338 ms。60 分は 4・16 スレッドで 2.7・2.6 秒） | 0.5 秒・5 秒 | 達成 |
| 20 | 解き終えるまでの間の手（利得の手と、区切り 4 回ごとに挟んだパン。最後に公開した rev の表示）：5 分・60 分 | 最大 2.2〜2.4 ms・p95 2.4〜2.6 ms | p95 25 ms | 達成 |
| 20 | 裏の仕事の途中の区切り：5 分・60 分 | 最大 42.0〜43.3・43.8〜44.0 ms | 50 ms | 達成 |
| 20 | 解き終えて新しい rev の表示を描く最後の区切り（`-publish`）：5 分・60 分 | p50 42〜60・最大 62〜86 ms、p50 52〜67・最大 64〜82 ms | - | 記録（ADR-241 (7)） |
| 21 | 60 分のスペクトルの面を再生しながら（`edit-spectrum`。5 回） | 描画 p95 1・最大 2 ms、再生位置とのずれ p95 0.47〜0.5・最大 0.5 hop、タイルのなかった描画 0 | p95 16.7 ms・1 hop | 達成 |
| 21 | 60 分のスペクトログラムのパン・ズーム（`edit-spectrogram`。全体が埋まったあと 2 回） | 180〜181 フレーム、描画 p50 2・p95 3・最大 4 ms、16.7 ms 超え 0、描いたタイル p95 72・最大 84 | p95 16.7 ms | 達成 |
| 21 | Rust の側（`bench edit`）：アナライザのタイル（出力・和）の最初の頼み・48 チャンクを作り終えるまで、スペクトログラムの全体（幅 1,200 px・チャンネルを分ける）の最初の頼み・作り終えるまで | 9.9〜13.2 ms・153〜160 ms（区切り 4 回・最大 43.7 ms）、10.0〜11.7 ms・13.8〜14.5 秒（段 3・1 列 64 フレーム・区切り 312〜328 回・最大 48.8 ms） | - | 記録 |
| 22 | 60 分の FLAC の保存で、正規化の前に挟んだ 8 段の最小位相のイコライザで増える時間（同じ回のイコライザなしとの差の中央値） | 5,735〜6,408 ms（イコライザなし 31.0〜32.6 秒・あり 37.0〜38.0 秒。4・16 スレッドで 5.0〜5.5・3.5〜3.6 秒） | 7 秒 | 達成 |
| 22 | 同じ：直線位相 | 8,779〜9,028 ms（4・16 スレッドで 6.0〜6.5・2.7〜2.8 秒） | - | 記録 |
| 17 | `mem_smoke`：60 分の保存（最小位相・直線位相のイコライザ） | 33.5・23.2 MiB（見積もり 136.1・142.3）、38.3・40.3 秒 | N 192 MiB | 達成 |
| 17 | `mem_smoke`：60 分のエディタの通しのあとに、イコライザ・アナライザ・スペクトログラムの全体を出す | 通し 96.7 MiB、持ち続ける分 70.9 MiB（イコライザなしの同じ通しで 66.6 MiB）、流し解き 2.7〜3.3 秒、スペクトログラムの全体 14.4〜18.7 秒 | 持ち続ける分 86 MiB・N 278 MiB | 達成（ADR-241 (6)） |

- 3 回目の始めにほかの処理が重なり（ロードアベレージ 29〜35）、その回だけ既存の NFR-11 の 2 つ（最近傍の拡大 p95 95.5 ms・正規化の目標 p95 89.5 ms）が未達になった。ほかの 2 回は p95 14.0〜14.4・5.3〜5.5 ms で達成。NFR-12 の未達（全面の塗りつぶし 4096² の p95 36.2〜38.5 ms と、筆のあとの最近傍 ×4 の 3 回のうち 2 回）は M10 から同じ所で、M17 では触っていない。NFR-13〜17 はすべて達成（NFR-16 は 24 件とも一致）。
- NFR-20 の最後の区切り：全部を回した回では、区切りの最大（5 分 51.1〜58.9 ms・60 分 74.3〜80.7 ms）が目標の 50 ms を超えた。区切りごとの時間を出して確かめると、45 ms を超えたのはどの回も解き終えた最後の区切り（流し解きの残りと、新しい計画で見えている区間を描く分）だけだった。利用者の決定で、途中の区切りで判定し、最後の区切りは別の行に記録する（ADR-241 (7)）。
- NFR-22 の差の内訳（見立て）：イコライザを正規化の前に置くと、イコライザは状態の表の流し解き 1 回（60 分・8 段で約 2.5 秒）に加えて、正規化の計り（入力の全体を流す）と書き出しで 2 回描かれる。案の 5 秒は描く 1 回の見込みだったので、利用者の決定で 7 秒にした（ADR-241 (7)）。
- 画面の測り：1 回目はスペクトル・スペクトログラムの点検のキー（⌃⌥⇧M）を押し違えていたので、その分だけやり直した。継ぎ目の照らし（`edit-seam`）は食い違い 0（1 か所は 2e-13 の差の inexact）、交差フェード（`edit-crossfade`）は 12 回とも ok、タイル・PCM の取得（`edit-fetch`）は p95 1〜6 ms。窓が別の操作スペースにある間は WebKit が `requestAnimationFrame` を止めるので点検も止まり、窓が出ると続く（Claude が裏から送ったキーの 1 回は、285 秒かかったので表に使っていない）。
- 長いファズ（docs/editing.md §12 の M17 段 9）：nightly の cargo-fuzz で eq_args（10 分を 2 回）・document・recipe・state_table を各 10 分回し、何も見つかっていない。

M18 の実測（ダイナミクス。M18 段 6。2026-12-06。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド。`bench edit --runs 3 --threads 4,16`。NFR-23・25 は裏の仕事の区切りを直したあと（1 回目はロードアベレージ 13.6 で始まって 5〜6 に下がり、2 回目 6.3、3 回目 5.0 で始まった。3 回目の途中で外の処理が重なり、一時 34 まで上がった）、NFR-24 は直す前の回（保存の道は区切りの直しで変わらない。3 スレッドの 3 回はロードアベレージ 4.2〜6.4）、NFR-11 は推定の係数を直したあと（1 回目は組み立ての直後でロードアベレージ 11 で始まり、一時 16.9 まで上がった。2・3 回目は 5.0〜8.2）。判定はプール 3 スレッド（ADR-154）、時間の判定はロードアベレージ 8 未満の回（`QUIET_LOAD`。8 以上の回は「記録（負荷）」）。画面は `VITE_KURA_CHECK=1` のリリース版（8089dfe）を Claude が裏の操作で動かし（窓 1440×960。ほかのセッションのテスト・ベンチが回っていてロードアベレージ 20〜32）、ログの `計測` の行から読んだ。`mem_smoke`・`bench batch --audio` はほかの処理がある中で 1 回（ロードアベレージ 15〜50）。ADR-248）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | エンジンの中：短い音声（手の中で解く境の近くの長さ。48 kHz ステレオ）のダイナミクスの 1 手（手の中で状態の表を流し直して全体を描く）：コンプ（クリーン・リンク）10 秒のしきい値（`audio-editor-10s-compress-clean`）、リミッター（先読み 5 ms・リンク）7 秒の上限（`-7s-limiter`） | p50 16.9〜17.0・p95 18.1〜18.3 ms、p50 16.7〜17.9・p95 17.6〜18.8 ms（4・16 スレッドで p95 17.1〜17.3・15.4〜15.7 ms、15.1〜16.1・14.5〜14.9 ms） | p95 25 ms | 達成 |
| 11 | 同じ：ダイナミック EQ（8 バンドのうち 4 つ動く）の頭の動くバンドのしきい値、独立 9 秒（`-9s-eq-dynamic`）・M/S 3 秒（`-3s-eq-dynamic-ms`） | p50 17.1〜17.3・p95 19.8〜20.0 ms、p50 13.4〜13.7・p95 13.6〜14.0 ms（4・16 スレッドで p95 15.8〜16.2・13.7〜15.6 ms、13.5〜14.1・13.5〜14.2 ms） | p95 25 ms | 達成 |
| 11 | 同じ回：15 秒・8 段の最小位相のイコライザのバンドの利得（`audio-editor-15s-eq-gain`。M17 と同じケース） | p50 15.7〜16.3・p95 18.5〜18.8 ms（4・16 スレッドで p95 13.9〜14.3・11.2〜11.6 ms） | p95 25 ms | 達成 |
| 23 | 手（コンプのしきい値・リミッターの上限・ダイナミック EQ のしきい値・鎖の頭のイコライザの利得）から、流し解きを終えて新しい rev の表示まで（`audio-<ケース>-<長さ>-settle`。3 つの手の最大）：コンプ（クリーン・オプト・パンチ）5 分・60 分 | クリーン 0.55〜0.59・6.30〜6.48 秒、オプト 0.59〜0.64・7.04〜7.53 秒、パンチ 1.01〜1.07・11.86〜12.25 秒（パンチの 60 分の 3 回目は外の処理が重なり 20.8 秒。記録（負荷））。4・16 スレッドもほぼ同じ | 1 秒・8 秒、パンチ 1.2 秒・14 秒 | 達成 |
| 23 | 同じ：リミッター（上限） | 1.08〜1.19・12.40〜12.62 秒（4・16 スレッドで 1.03〜1.08・12.4〜12.9 秒、0.98〜1.09・12.6 秒） | 1.5 秒・16 秒 | 達成 |
| 23 | 同じ：ダイナミック EQ（8 バンドのうち 4 つ動く）独立・M/S | 0.49〜0.52・5.50〜5.80 秒、1.18〜1.22・13.40〜14.20 秒 | 1 秒・8 秒、1.5 秒・16 秒 | 達成 |
| 23 | 同じ：鎖（8 段のイコライザ → コンプ → リミッター → 音量。3 つの表を解き直す） | 2.29〜2.47・26.05〜28.12 秒（4・16 スレッドで 2.08〜2.33・24.1〜25.4 秒、1.96〜2.08・23.8〜24.7 秒） | 3 秒・30 秒 | 達成 |
| 23 | 解き終えるまでの間の手（引数の手と、区切り 4 回ごとに挟んだパン。最後に公開した rev の表示）：すべてのケース | p95（20 回未満は最大）2.8〜16.1 ms（コンプ・ダイナミック EQ 3〜6 ms、リミッター・鎖 13〜16 ms） | p95 25 ms | 達成 |
| 23 | 裏の仕事の途中の区切り：5 分・60 分 | 最大 41.8〜45.7 ms・42.7〜49.0 ms、p95 45.2 ms 以下。60 分の鎖の 3 回のうち 1 回だけ 53.3 ms（1,817 回のうち 1 回。ほかの 2 回は 46.4・46.6 ms） | 50 ms | 60 分の鎖だけ未達（3 回のうち 1 回。ADR-248 (11)）、ほかは達成 |
| 23 | 解き終えて新しい rev の表示を描く最後の区切り（`-publish`） | 最大 75〜261 ms（コンプ・ダイナミック EQ 75〜131 ms、リミッター 186〜261 ms・鎖 198〜254 ms。4・16 スレッドで 50〜179・42〜114 ms） | - | 記録 |
| 25 | コンプ（クリーン −24 dB・4:1）のしきい値の手のあと、流し解きを終えてから圧縮量の段（幅 1,200 px で曲の全体）を頼み、作り始める所のメーターのタイルまで：5 分・60 分 | 42.5〜43.0・41.9〜42.9 ms（どれも最初の頼みの区切りの内） | 100 ms | 達成 |
| 25 | 同じ：曲の全体の段ができるまで（波形の段・ラウドネスの作り直しと区切りを分け合う） | 0.66〜0.72・9.48〜9.97 秒（4・16 スレッドで 0.54〜0.67・7.84〜8.02 秒、0.47〜0.55・7.30〜7.49 秒。16 スレッドの 1 回はロードアベレージ 10.3 で 20.3 秒） | 2 秒・20 秒 | 達成 |
| 25 | 同じ：その間の区切り | 最大 42.8〜43.0・43.5〜43.6 ms | 50 ms | 達成 |
| 25 | 波形の作り直しを先に終えてから頼む形（あとでコンプを選んだとき）：メーター・曲の全体・区切りの最大、5 分・60 分 | 41.5〜42.7 ms・0.40〜0.42 秒・43.4 ms、40.9〜43.4 ms・5.22〜5.33 秒・47.2 ms | - | 記録 |
| 24 | 60 分の FLAC の保存で、8 段の最小位相のイコライザ → コンプ（正規化の前）とリミッター（後ろ）で増える時間（同じ回のダイナミクスなしとの差の中央値） | 33,825〜39,449 ms（なし 30.4〜31.1 秒・あり 64.2〜70.8 秒。4・16 スレッドで 28.4〜30.2・19.9〜24.6 秒） | 40 秒 | 達成 |
| 24 | 同じ：イコライザだけ（NFR-22 の文書）との差 | 27,921〜31,190 ms（4・16 スレッドで 23.5〜25.6・16.5〜25.7 秒） | - | 記録 |
| 26 | 60 分の曲を再生しながら（コンプ：クリーン −24 dB・4:1。3 か所から ⌃⌥⇧M）：重ねを含む波形の 1 回の描画（`edit-wave`。153〜182 回） | p50 2〜3・p95 3・最大 3〜5 ms、16.7 ms 超え 0 | p95 16.7 ms | 達成 |
| 26 | 同じ：伝達の曲線とメーターの 1 回の描画（`edit-dynamics`。列が替わった回、240 回） | p50 0・p95 1・最大 1 ms、16.7 ms 超え 0 | p95 16.7 ms | 達成 |
| 26 | 同じ：曲線のドラッグ（しきい値の点を左右 ±24 px で 2 往復・120 回）で曲線と点を描き終えるまで | p50 4・p95 4〜5・最大 5〜7 ms、次の描く時刻に遅れた 0・取りこぼし 0（仮の値の手の往復 p95 4〜18 ms） | 次の描画の内 | 達成 |
| 26 | 同じ：リミッター（上限 −1 dBTP・入力の利得 6 dB。点で入力の利得・上限） | 波形 p95 2・曲線とメーター p95 1・ドラッグ p95 4 ms、遅れ 0・取りこぼし 0 | 同じ | 達成 |
| 17 | `mem_smoke`：60 分のエディタの通しのあとにコンプを足して流し解き、圧縮量の段を幅 1,200 px で頼み切る（`audio-editor-60min-dyn`） | 通し 96.8 MiB、持ち続ける分の最大 66.8 MiB（段の終わり 62.3 MiB）、流し解き 6.17 秒、メーター 40 ms・曲の全体の段 7.42 秒（区切り 168 回）。閉じたら予算と作業用のファイルが戻る | 持ち続ける分 78 MiB・N 270 MiB | 達成（ADR-248） |
| 17 | `mem_smoke`：保存 `wav-compress-flac`（パンチ・実効値・比 ∞・M/S・サイドチェーン 2 段・mix 80%） | 通し 4.2 MiB（見積もり 15.6 MiB） | 見積もりの内 | 達成 |
| 17 | `mem_smoke`：一括 1,000 件（10 秒・48 kHz ステレオの WAV。コンプ → リミッター）の上書き・別名 | 通し 23.3・22.4 MiB、予算の一括の使用量の最大 119.0 MiB、待った要求 0、1,000 件とも当てた（53.5・69.9 秒） | 予算 128 MiB × 1.25 ＋ 4 MiB = 164 MiB | 達成 |
| - | `bench batch --audio --runs 3 --threads 4,16`（同じ 1,000 件、レシピ「コンプ（クリーン −24 dB・4:1）→ リミッター（−1 dBTP）」） | 上書き 38.3〜47.0 秒・別名 37.4〜102.1 秒（102 秒はロードアベレージ 50 の回）。4 スレッドで 29.4〜57.6 秒・16 スレッドで 18.0〜22.1 秒。E4（エディタで保存した 20 件とのバイト列の違い）0 件 | 時間は記録・E4 は 0 件 | 記録・達成 |

- NFR-11：推定の係数を直す前（ロードアベレージ 6）は、境の内だったコンプ 14 秒の手が p95 29.0 ms・動く EQ 12 秒が 31.6 ms で未達だった（ADR-248 (5)）。直したあとの回は 1 回目（ロードアベレージ 8〜11）が記録（負荷）で、値はほかの回と同じ程度（p95 13.6〜18.2 ms）。同じ回のほかの NFR-11 の行（画素・写真・音声の手）は M17 と同じ判定で、未達なし（減色・レート変換は範囲外。ADR-154・187）。
- 区切りの直し：直す前の `bench edit`（1 回目。ロードアベレージ 28〜30 で始まり 8 前後に下がった）では、60 分のリミッター・パンチ・鎖・M/S の途中の区切りが p95 48〜60 ms・最大 73〜93 ms だった。1 チャンクの重さが信号の大きさ（試験の信号は 1 秒ごとに大きさが段になる）と鎖の段で揺れ、見積もりが遅れて追い、握る計画の表示を流し解きのあとに描いていたので。見積もりをすぐ上げる・残りの半分ずつ刻む・仕事の頭で測り直す・表示を先に描く、にした（docs/editing.md §18.8 の段 6）。直したあとは 3 スレッドで p95 45 ms 以下・最大 49 ms 以下（60 分の鎖の 1 回の 53.3 ms を除く。利用者の決定で未達として記録。ADR-248 (11)）。4・16 スレッド（記録）では、静かな回にも 50〜67 ms が数回あった（鎖・リミッター・M/S・パンチの 60 分。どれも 1 チャンクの重さが見積もりの 2〜3 倍に跳ねたとき）。
- 60 分のパンチの 3 回目（始めのロードアベレージ 6.5）は、同じ回の握る表示を描くだけの手が p95 44.7 ms・最大 66 ms（ほかの回は 5 ms）、区切りが最大 80.3 ms、解き終えるまで 20.8 秒だった。2 つあとのケースがロードアベレージ 34 で始まったので、外の処理が途中で重なったとして「記録（負荷）」に入れた（ADR-248 (12)）。
- 最後の区切り（`-publish`）は、流し解きの残りと、新しい計画で見えている区間を描く分。リミッター（トゥルーピークの 4 倍の補間と確かめて直す段）と鎖は区間を描くのが重く、190〜260 ms になる。その回のあいだに届いた手は最大でその時間だけ待つ（NFR-20 と同じく判定の外で記録）。
- NFR-24 の差の内訳（見立て）：イコライザとコンプは正規化の前にあるので、状態の表の流し解き 1 回ずつに加えて、正規化の計り（入力の全体を流す）と書き出しで 2 回描かれる。リミッターは正規化の後ろなので、表の流し解き 1 回（トゥルーピークの検出は 4 倍の補間）と書き出しで 1 回。イコライザだけとの差（28〜31 秒）がダイナミクスの分。案は測ってから決めることにしていて、実測を見て 40 秒にした（ADR-248 (7)）。
- 画面の測り：WebKit は `performance.now()` を 1 ms に丸めるので、1 ms 以下の値は粗い。曲線のドラッグは最後に pointercancel でやめるので、文書は変わらない。測ったときはほかの処理が重なっていて（ロードアベレージ 20〜32）、静かな時の値ではないが、どれも目標に大きな余裕がある。リリース版の右パネルで、常に出るスクロールバー（中身の幅 約 293px）だとメーターの 3 本目が切れていたので、メーターを曲線の下へ送るようにした（design.md）。
- 長いファズ（docs/editing.md §13 の M18 段 6）：nightly の cargo-fuzz（ASan・プール 3 スレッド・ロードアベレージ 25〜38）で dyn_args（10 分を 2 回。約 2.5 万・4.3 万回）・document（約 182 万回）・recipe（約 217 万回）・state_table（約 289 万回）を各 10 分回し、crash・oom・timeout は 0。dyn_args の最初の回の slow-unit 4 件（リミッターを 1 フレームの区切りで 4,600 フレーム）は誤りではなく、ハーネスの区切りを直した回には出ていない。

M19 の実測（画像の調整と効果・任意角度回転・自動補正。M19 段 8。2026-12-20。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、`MallocSpaceEfficient=1`、判定はプール 3 スレッド・ロードアベレージ 1 分値 8 未満の静穏回 `QUIET_LOAD`、3 回の幅。`bench edit --only 11,16,27` の 3 スレッド判定回［NFR-27 は 3 回ともロードアベレージ 5.4〜7.8、NFR-11 は全項目 `load < 8.0` の静穏回で達成（表は 5.2〜9.2 の 3 回全幅）］と 3・4・16 スレッド比較回、24MP `mem_smoke`、および `bench batch --adjust`［100 件、ロードアベレージ 5.5〜6.0］。ADR-259）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | 24MP 写真・段 2（1500×1000）：典型 6 操作鎖（`exposure → tone → curves → hsl → vibrance → vignette`）の先頭 `exposure` 変更（8 ビット、`photo-adjust-chain-8bit`） | p50 18.21〜19.42・p95 18.80〜21.31 ms（4・16 スレッドで p95 14.68〜14.83・7.04〜7.32 ms） | p95 25 ms | 達成 |
| 11 | 同じ：16 ビット（`photo-adjust-chain-16bit`） | p50 31.09〜31.43・p95 31.70〜32.23 ms（4・16 スレッドで p95 25.37〜26.57・12.34〜12.81 ms） | —（ADR-254） | 記録 |
| 11 | 24MP 写真・段 2：16 ビット `adjust.levels`（`red`・`blue` 非恒等により 65,536 × 3 LUT を毎回再構築、`photo-adjust-lut-16bit`） | p50 4.84〜4.94・p95 4.94〜5.47 ms（4・16 スレッドで p95 3.87〜4.04・2.37〜2.58 ms） | p95 25 ms | 達成 |
| 11 | 24MP 写真・段 2：ガウスぼかし σ = 50（`photo-blur-50`）・σ = 250 8 ビット（`photo-blur-250`）・σ = 250 16 ビット（`photo-blur-250-16bit`） | p95 9.10〜10.87・9.59〜9.83・17.65〜17.73 ms（4 スレッド 7.15〜8.02・9.75〜10.94・17.61〜20.00 ms、16 スレッド 3.45〜3.66・9.60〜9.74・17.75〜18.04 ms） | p95 25 ms | 達成 |
| 11 | 24MP 写真・段 2：任意角度回転 12.5° Lanczos3（段 2 は `bilinear`）：`crop`（`photo-rotate-crop`）・`expand`（`photo-rotate-expand`） | p95 8.61〜8.75・11.86〜12.07 ms（4 スレッド 5.37〜5.78・9.21〜9.97 ms、16 スレッド 2.84〜2.93・4.02〜4.43 ms） | p95 25 ms | 達成 |
| 11 | 24MP 写真・段 2：`exposure → auto_levels → tone` の `auto_levels.clip` 変更（解析キャッシュヒット 0 回解決、`photo-auto-levels-param`） | p50 1.88〜1.93・p95 2.00〜2.09 ms（4・16 スレッドで p95 1.60〜1.67・1.04〜1.15 ms） | p95 25 ms | 達成 |
| 11 | 同じ鎖の上流 `exposure.ev` 変更（`ScaledFullAnalysis` 等倍ヒストグラム 30/30 回再計算、`photo-auto-levels-upstream`） | p50 89.61〜95.97・p95 92.32〜102.03 ms（4・16 スレッドで p95 71.48〜75.92・30.21〜31.95 ms） | 対象外（ADR-256） | 範囲外 |
| 27 | 24MP 等倍保存（JPEG q90）の増分：ガウスぼかし σ = 50（`photo-save-blur50`） | 中央値 90.2〜93.0・最大 94.0〜98.4 ms（描画 168.9〜169.5［+133］・符号化 132.4〜133.0［−43］ms。4・16 スレッドの符号付き差 +57.1〜+58.2・−2.6〜+1.4 ms） | 中央値 200 ms | 達成 |
| 27 | 同じ：ガウスぼかし σ = 250（`photo-save-blur250`） | 中央値 133.4〜137.1・最大 142.8〜188.9 ms（描画 216.9〜217.9［+182］・符号化 129.7〜131.5［−45］ms。4・16 スレッドの符号付き差 +91.3〜+95.8・+8.5〜+12.3 ms） | 中央値 250 ms | 達成 |
| 27 | 同じ：任意角度回転 12.5° `crop` Lanczos3（`photo-save-rotate-crop`） | 中央値 211.7〜216.7・最大 242.3〜257.7 ms（描画 324.0〜324.6［+288］・符号化 99.9〜101.9［−75］ms。4・16 スレッドの符号付き差 +137.8〜+141.9・−15.9〜−8.4 ms） | 中央値 350 ms | 達成 |
| 27 | 同じ：典型 6 操作鎖（参考、`photo-save-typical-chain`） | 中央値 287.8〜290.4・最大 296.0〜324.6 ms（描画 321.8〜324.7［+288］・符号化 174.5〜176.2［差 0］ms。4・16 スレッド +219.5〜+222.4・+76.1〜+81.5 ms） | — | 記録 |
| 27 | 24MP 等倍保存（PNG fast）の増分：任意角度回転 12.5° `expand` Lanczos3（参考、`photo-save-rotate-expand`、PNG fast 基準 291〜295 ms との差） | 中央値 646.4〜648.2・最大 686.9〜916.9 ms（描画 607.6〜609.4・符号化 195.5〜199.2 vs 基準 125.2 ms。4・16 スレッド +496.3〜+497.5・+237.1〜+245.9 ms） | — | 記録 |
| 16 | M19 主要プレビュー・保存 9 ケースの決定性（エディタ／保存の 3 スレッド経路と別エンジン 1・3・16 スレッドのバイト列・ダイジェスト照合） | 9 ケースすべて一致 | 一致 | 達成 |
| 17 | `mem_smoke`（24MP 5 ケース、予算 4 GiB、3 スレッド、基準の子 2.4 MiB）：`blur250-jpeg`・`rgba-blur250-png`・`m19-chain-auto-jpeg`・`rotate-crop-jpeg`・`rotate-expand-png` | 通し実測 209.4（見積 643.1）・276.1（589.3）・208.2（686.6）・138.4（469.4）・182.0（571.1）MiB（デコードはいずれも 138.4〜138.5 MiB、見積 274.7 MiB） | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内 | 達成 |
| — | `bench batch --adjust`（640×480 JPEG 100 件、M19 10 操作レシピ［自動レベル・自動 WB・露出・トーン・カーブ・自然な彩度・任意角度回転 crop・ぼかし・ビネット・種つきノイズ］、`MacDurability`） | 上書き 3/4/16 スレッド 1,733・1,340・532 ms（後のジョブ 15 ms）、別名 1,747・1,342・544 ms。E4（10 件を実エディタ保存と照合）違い 0 件 | 時間は記録・E4 は 0 件 | 記録・達成 |

- **NFR-11 スイープの厳密性**：全 10 プレビューケースの引数スイープは `Editor::open` の初期パラメータと絶対に交差しない設計とし（単体テスト `preview_sweeps_never_hit_initial_params_and_levels16_widens` で常時検証）、キャッシュヒット混入 0 回で計測した。`photo-adjust-lut-16bit` は `red`・`blue` に非恒等パラメータを与え、`widen() == true` の 65,536 × 3 表を毎手再構築して 3 スレッド p95 4.94〜5.47 ms であることを確認した。
- **NFR-27 の純描画増分と JPEG 符号化短縮の内訳**：同じ回の基準空グラフ JPEG q90 保存（3 スレッド中央値 337.6〜340.8 ms：純描画 35.5〜35.9・符号化 174.8〜176.4 ms）に対し、ぼかしは高周波成分の減少で符号化が 43〜45 ms 短縮され、回転 `crop` は画素数 41% 減で符号化が 75 ms 短縮される。そのため 16 スレッドでは符号化短縮が純描画増分（+40〜+65 ms）を上回り、クランプ前の符号付き差 `delta_signed_p50_ms` が負（`blur50` −2.6〜+1.4 ms、`rotate-crop` −15.9〜−8.4 ms）になる。目標値（200 / 250 / 350 ms）は壁時計増分と純描画増分（+133 / +182 / +288 ms）の両方に余裕を持つ値として凍結した（ADR-259）。
- **長いファズ**（リリースビルド `cargo test --release -p kura-engine --test suite fuzz_smoke::long -- --ignored`）：新設した構造化引数ファズ `m19_args`（60 秒・515,699 回。M19 全 19 操作の境界・非有限・極端な引数耐性＋有効域の決定性・`apply == apply_region`・`plan_level(1)` を検査）と、M19 種を拡充した `document`（30 秒・2,536,366 回）・`doc_parts`（30 秒・4,396,866 回）・`recipe`（30 秒・3,093,308 回）・`icc`（30 秒・64,567,670 回）の計 7,510 万回超を実行し、crash・oom・timeout 0 件を確認した。

M20 の実測（枝分かれの文書・固定の素材・色の管理。M20 段 8。2026-12-20。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、`MallocSpaceEfficient=1`、予算 4 GiB、判定はプール 3 スレッド・ロードアベレージ 1 分値 8 未満の静穏回 `QUIET_LOAD`、3 回の幅。`bench edit --only 11,16,28 --threads 4,16 --runs 3`［3 スレッド判定回は全 3 回ともロードアベレージ 4.24〜7.43 の静穏回、Busy 0 件］、24MP `mem_smoke` 4 ケース＋エディタ取り置き `reserved-check`、`bench migrate --items 100000 --history --runs 3`、および `edit crash-loop --fixed`。ADR-261）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | 24MP 写真・段 2（1500×1000）：10 レイヤー構成（24MP JPEG 写真［`Rgb8` 下地、`layer.blend` の不透明下地維持］1＋`Rgba8` 疎／`InputRole::Fixed` PNG 素材 5＋ダイヤモンドマスク付き調整を含む調整 4）の最上段の枝の 1 手（`photo-layers10-top`） | p50 2.03〜2.62・p95 2.24〜2.81 ms（4・16 スレッドで p95 1.86〜1.88・1.20〜1.74 ms。再計算 `misses = 2`・下層 0 回、キャッシュ 240.9 / ピン 8.0 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：`WorkingColorSpace::DisplayP3`（Adobe RGB 24MP 主入力＋sRGB 固定素材 2＋枝の `color.convert`）の最上段 1 手（`photo-layers10-p3-top`） | p50 2.03〜2.44・p95 2.20〜3.32 ms（4・16 スレッドで p95 1.92〜2.25・1.37〜2.28 ms。`misses = 2`・下層および変換入力 0 回、キャッシュ 321.7 / ピン 88.1 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：10 レイヤー中段（5 層目 `adjust.hsl`）の 1 手（参考、`photo-layers10-mid`） | p50 10.24〜11.91・p95 10.72〜12.61 ms（4・16 スレッドで p95 9.32〜9.76・6.22〜8.51 ms。`misses = 4`・下半分 0 回、キャッシュ 561.1 / ピン 11.0 MiB） | — | 記録 |
| 11 | 24MP 写真・段 2：20 レイヤー構成（背景 1＋疎／固定 10＋調整 9）の最上段の枝の 1 手（`photo-layers20-top`） | p50 2.19〜2.22・p95 2.43〜2.58 ms（4・16 スレッドで p95 2.07〜2.63・1.65〜1.93 ms。`misses = 2`・下層 0 回、キャッシュ 268.2 / ピン 6.8 MiB） | p95 25 ms | 達成 |
| 28 | 24MP 等倍保存（JPEG q90）の増分：10 レイヤー構成（`photo-save-layers10`、同回の空グラフ JPEG q90 基準 375.5〜415.7 ms との差の中央値） | 中央値 311.3〜335.8 ms（符号付き差同値、合計 682.2〜742.9・純描画 319.2〜343.3・符号化 205.1〜227.6 ms、見積 824.0 MiB。4・16 スレッド 256.3〜263.0・111.1〜127.4 ms） | 中央値 500 ms | 達成 |
| 28 | 同じ：10 レイヤー構成＋`WorkingColorSpace::DisplayP3`（Adobe RGB 主入力＋sRGB 固定素材 2＋出力 `color.convert(srgb)`、`photo-save-layers10-p3`） | 中央値 579.1〜612.9 ms（符号付き差同値、合計 967.0〜994.0・純描画 578.5〜592.3・符号化 211.1〜235.6 ms、見積 904.1 MiB。4・16 スレッド 433.1〜454.6・180.2〜215.6 ms） | 中央値 900 ms | 達成 |
| 28 | 同じ：20 レイヤー構成（`photo-save-layers20`） | 中央値 597.0〜648.5 ms（符号付き差同値、合計 965.0〜1,050.4・純描画 589.8〜644.5・符号化 218.1〜241.7 ms、見積 824.0 MiB［10 層と同値 $O(1)$］。4・16 スレッド 456.9〜504.6・224.7〜258.9 ms） | 中央値 1,000 ms | 達成 |
| 16 | M20 枝分かれ多レイヤー・固定素材・Display P3・`color.convert` 5 ケースの決定性（プレビュー 2＋保存 3、3 スレッド経路＝別エンジン 1・3・16 スレッド、全 3 回） | 5 ケース × 3 回＝15 / 15 すべて一致（全 3 回で単一ダイジェスト） | 一致 | 達成 |
| 17 | `mem_smoke`（24MP 4 ケース、予算 4 GiB、3 スレッド）：`10layer-sparse-jpeg`・`10layer-rgba-bfs-png`（純 `Rgba8` 背骨）・`20layer-sparse-jpeg`・`10layer-p3-fixed-jpeg`（Display P3＋Adobe RGB 主入力＋sRGB `Fixed` 2＋`color.convert`） | 通し実測 189.7（見積 801.1）・241.0（670.3）・194.9（801.1）・285.8（904.1）MiB（読む 132.4〜138.5 MiB ≪ 見積 274.7〜297.5 MiB）。狭予算 128 MiB で `EngineError::Limit` 安全拒否を確認 | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・狭予算 `Limit` | 達成 |
| 17 | エディタ取り置き `reserved-check`（`default_reserved = min(1 GiB, 予算 / 2)`、8 GB Mac 2 GiB / 16 GB Mac 4 GiB）：10 層 `Rgba8`・20 層 `Rgba8`・10 層＋24MP 固定素材 3 枚・10 層 Display P3＋sRGB 固定素材 2 枚 | 段 2 キャッシュ 150.9・211.2・425.6・226.7 MiB（追い出し全ケース **0**、最上段 1 手ドラッグ 1.95〜2.85 ms、`misses = 2`）、段 0 全体見積 228.9〜274.7 MiB | 1 GiB 取り置き内で追い出し 0・`admit_cached` 通過 | 達成（`default_reserved` 維持） |
| — | マイグレーション `0018_fixed_inputs`（10 万件合成ライブラリ、`bench migrate --items 100000 --history --runs 3`） | `0018_fixed_inputs` 単体 **0.420〜0.429 ms**（v6→v18 合計 1,008〜1,030 ms）、新規 3 索引を含む計 6 索引すべて `SEARCH ... USING INDEX`（意図外 `SCAN` 0 件）、FK 違反 0 | 索引検索・整合性異常 0 件 | 記録・達成 |
| — | 実機 SIGKILL `kura-devtools edit crash-loop --fixed`（固定素材元アイテム削除後の保存・下書き・版戻し・GC 反復を 20 回強制終了） | `mismatches: 0`・`childExitedEarly: 0`・`stale_job_blobs: 0`・`unreferenced: 0`（総版 146・版戻し 37・GC 解放 144・保存ジョブ 145・GC ジョブ 74） | 食い違い 0 件・孤立ブロブ 0 件 | 達成 |

- **NFR-11・NFR-28 の背骨形式とスイープ検証**：`bench edit` の 24MP 基準構成は JPEG 写真（`Rgb8` 下地、`layer.blend` の不透明下地維持）＋`Rgba8` 疎／固定レイヤー＋調整レイヤーで、純 `Rgba8` 背骨のメモリと通しは `mem_smoke` の `jpeg-24mp-10layer-rgba-bfs-png`（通し 241.0 MiB）および `reserved-check`（10 層・20 層・24MP 固定素材 3 枚）で別途検証した。全プレビュースイープは `Editor::open_multi` の初期値と交差せず 40 回すべて一意であること、24MP 疎レイヤーの非ゼロタイル充填率が 5〜10% 内であること、色管理ケースで警告 0 件であることを単体テストで常時検証している。
- **長いファズ**（リリースビルド `KURA_FUZZ_SECS=30 KURA_FUZZ_ONLY=m20_args,document,doc_parts,recipe,icc cargo test --release -p kura-engine --test suite fuzz_smoke::long -- --ignored`）：新設した構造化引数ファズ `m20_args`（54,297 回。`image.blank`・`layer.blend`・`color.convert` の凍結範囲外拒否・決定性・`render_cached` 一致・`apply == apply_region`・`plan_level(1)/(2)` を検査）と、スキーマ 4・枝分かれ DAG・固定素材複数入力・`WorkingColorSpace`・ICC 各種を拡充した `document`（2,388,373 回）・`doc_parts`（5,549,704 回）・`recipe`（2,698,966 回）・`icc`（11,849,788 回）の計 **2,254 万回超（22,541,128 回）** を実行し、crash・oom・timeout・panic 0 件を確認した。

M21 の実測（選択範囲とマスク。M21 段 7。2026-12-21。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、`MallocSpaceEfficient=1`、予算 4 GiB、判定はプール 3 スレッド・ロードアベレージ 1 分値 8 未満の静穏回 `QUIET_LOAD`、3 回の幅。`bench edit --only 11,16 --group masks --threads 4,16 --runs 3`［3 スレッド判定回は全 3 回ともロードアベレージ 4.19〜4.48 の静穏回、Busy 0 件］、24MP `mem_smoke` 3 ケース、`bench batch --mask --items 100 --e4 10 --threads 4,16 --runs 1`［異サイズ PNG 100 件、ロードアベレージ 3.62〜4.47］。ADR-263）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | 24MP 写真・段 2（1500×1000）：選択の手・矩形選択（`mask.shape rect`、`photo-mask-rect`） | p50 0.34〜0.40・p95 0.36〜0.46 ms（4・16 スレッド p95 0.36〜0.41・0.44〜0.47 ms。`misses = 1`、キャッシュ 96.8 / ピン 0.8 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：楕円選択（`mask.shape ellipse`、`photo-mask-ellipse`） | p50 0.42〜0.51・p95 0.47〜0.57 ms（4・16 スレッド p95 0.42〜0.45・0.45〜0.49 ms。`misses = 1`、キャッシュ 92.3 / ピン 0.6 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：投げ縄／多角形（`mask.shape path` 64 頂点、`photo-mask-path`） | p50 0.77〜1.00・p95 1.09〜1.35 ms（4・16 スレッド p95 0.71〜0.77・0.57〜0.60 ms。`misses = 1`、キャッシュ 102.0 / ピン 0.6 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：自動選択・隣接連結（`mask.wand contiguous=true`、`Preview::FullOnly` 等倍 BFS＋`Downscale` ゼロタイル短絡、`photo-mask-wand-contiguous`） | p50 3.31〜4.02・p95 7.89〜9.82 ms（4・16 スレッド p95 7.44〜8.85・6.81〜6.89 ms。`misses = 2`、キャッシュ 149.9 / ピン 4.5 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：自動選択・全域（`mask.wand contiguous=false`、`Preview::Scaled`、`photo-mask-wand-global`） | p50 0.42〜0.49・p95 0.53〜0.61 ms（4・16 スレッド p95 0.38〜0.40・0.52〜0.57 ms。`misses = 1`、キャッシュ 122.1 / ピン 5.7 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：色域選択（`mask.color_range`、`Preview::Scaled`、`photo-mask-color-range`） | p50 1.52〜1.88・p95 1.65〜2.00 ms（4・16 スレッド p95 1.19〜1.26・0.65〜0.74 ms。`misses = 1`、キャッシュ 105.4 / ピン 5.4 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：筆で選ぶ（`mask.shape(empty) → mask.paint` 1 ストローク `AppendItems`、`Preview::FullOnly` 差分 `apply_appended`、`photo-mask-paint`） | p50 9.27〜10.74・p95 9.81〜11.92 ms（4・16 スレッド p95 9.52〜11.40・9.61〜9.81 ms。`misses = 1`、キャッシュ 89.9 / ピン 5.3 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：整える（`mask.refine` `morph`＋`feather=12` 併用、`photo-mask-refine`） | p50 4.76〜5.84・p95 4.97〜6.18 ms（4・16 スレッド p95 3.81〜4.18・1.74〜2.09 ms。`misses = 1`、キャッシュ 106.2 / ピン 1.7 MiB） | p95 25 ms | 達成 |
| 11 | 24MP 写真・段 2：マスク付き調整ダイヤモンド（`adjust.curves`＋`mask.refine`）の調整本体ドラッグ 1 手（`photo-masked-adjust-drag`） | p50 2.84〜3.55・p95 3.60〜4.42 ms（4・16 スレッド p95 2.37〜2.51・1.41〜1.51 ms。`misses = 2`・マスク枝再計算 0 回、キャッシュ 353.3 / ピン 9.4 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：末尾 `mask.refine`（`morph=12` 固定＋`feather`）ドラッグ 1 手（`photo-masked-refine-drag`） | p50 6.75〜8.25・p95 7.72〜9.45 ms（4・16 スレッド p95 5.47〜5.74・2.60〜2.90 ms。`misses = 2`・調整本体／`mask.shape` ヒット、キャッシュ 225.9 / ピン 10.3 MiB） | p95 25 ms | 達成 |
| 11 | 同じ：上流背骨 `adjust.tone` ドラッグ 1 手（`Reach::Empty` 形指紋確認、`photo-masked-upstream-drag`） | p50 3.69〜4.56・p95 4.58〜5.53 ms（4・16 スレッド p95 3.01〜3.27・1.82〜1.86 ms。`misses = 3`・`mask.shape → mask.refine` 再計算 0 回、キャッシュ 525.0 / ピン 8.6 MiB） | p95 25 ms | 達成 |
| — | 参考：24MP 等倍保存（JPEG q90）増分・マスク付き調整ダイヤモンド＋`mask.fill`（`photo-save-masked-diamond-fill`、同回の空グラフ基準 329.5〜334.4 ms との差の中央値） | 中央値 124.37〜129.99 ms（合計 455.4〜461.9・純描画 157.3〜161.4・符号化 172.6〜174.4 ms、見積 778.2 MiB。4・16 スレッド 89.79〜90.42・33.87〜34.96 ms） | — | 記録 |
| 16 | M21 選択・マスク付き調整・塗り・消し 12 ケースの決定性（プレビュー 10＋保存 2［JPEG・PNG］、3 スレッド経路＝別エンジン 1・3・16 スレッド、全 3 回） | 12 ケース × 3 回＝36 / 36 すべて一致 | 一致 | 達成 |
| 17 | `mem_smoke`（24MP 3 ケース、予算 4 GiB、3 スレッド、基準の子 2.4 MiB）：`mask-refine-jpeg`・`mask-wand-fill-jpeg`・`mask-erase-png`（自動 `Rgba8` 昇格） | 通し実測 153.0（見積 709.5）・184.3（784.8）・225.1（487.2）MiB（読む 138.0〜138.5 MiB ≪ 見積 274.7 MiB）。3 ケースとも狭予算 128 MiB で `EngineError::Limit` 安全拒否を確認 | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・狭予算 `Limit` | 達成 |
| — | `bench batch --mask`（異サイズ PNG 100 件［`640×480`・`480×360`・`512×384`］、色域マスク付き調整＋塗り＋消し DAG レシピ、`MacDurability`） | 上書き 3/4/16 スレッド 2,035・1,732・580 ms（後のジョブ 376 ms）、別名 2,100・1,733・585 ms。E4（10 件を実エディタ保存と照合）違い **0 件** | 時間は記録・E4 は 0 件 | 記録・達成 |

- **`mask.wand(contiguous = true)` 1 ビット不変高速化による NFR-11 達成（§21.8・ADR-263）**：初回の 24MP 実測では `photo-mask-wand-contiguous` が 3 スレッド p50 23.80・p95 30.86 ms（`tol=60` で 40.98 ms：`fill_mask` 16.44 ms＋`Downscale` 23.81 ms）と 25 ms を超過していた。原因は ① `paint/fill.rs` が全 384 タイル（2,400 万画素）を汎用スライス比較で一括走査し、145 MiB の固定キューを一括確保していた点、② `imaging/resample.rs` の `smooth` が 1 枚でも非ゼロ元タイルを含む出力タイルで全 100 万元画素を汎用浮動小数ループで回していた点にあった。①を形式別特化 `Matcher`・タイル遅延一致 `LazyMatch`（未到達タイルを読まない）・48 KiB チャンク化 `SpanStack`（上限は従来 `queue_cap` 厳守）へ、②を非負重み `Gray8 → Gray8` 専用ゼロタイル行／列スキップ＋単調 `y_cursor`（`smooth_gray8_nonneg_tile`）へ 1 ビットも出力を変えずに最適化（全 9 形式・3 フィルタ・全ゴールデンで完全一致を検証）した結果、3 スレッド **p50 3.31〜4.02・p95 7.89〜9.82 ms**（約 3.1〜3.9 倍高速化）となり、`Preview::FullOnly` の厳密等倍連結を保ったまま NFR-11 を余裕で達成した。
- **スイープ厳密性と `Reach::Empty` 実証**：全 11 プレビューケースの 40 回スイープが初期値と交差せず全回一意であること、および `mask.shape(empty) → mask.paint` が背骨を段 2 に保ち、`photo-masked-upstream-drag` が `Reach::Empty` 形指紋によりマスク枝再計算 0 回（`misses = 3`）であることを単体テスト `preview_sweeps_never_hit_initial_params_and_reach_empty_keeps_mask_hits` で常時検証している。
- **長いファズ**（リリースビルド `KURA_FUZZ_SECS=60 KURA_FUZZ_ONLY=m21_args` および `KURA_FUZZ_SECS=30 KURA_FUZZ_ONLY=document,doc_parts,recipe cargo test --release -p kura-engine --test suite fuzz_smoke::long -- --ignored`）：新設した構造化引数ファズ `m21_args`（60 秒・**873,312 回**。M21 全 8 操作の `FixedRect`/`FixedPath` 不正文字列・`MaskStrokes`・`Indexed8` `wand` 制約・凍結範囲外拒否・決定性・`render_cached`・`apply == apply_region`［`260×260` 複数タイル角含む］・`plan_level(1)/(2)`［`Reach::Empty` ダミーキャリア含む］・`mask.paint` `apply_appended` 一致を検査）と、M21 マスク DAG 文書・レシピの種を追加した `document`（30 秒・2,191,519 回）・`doc_parts`（30 秒・5,896,077 回）・`recipe`（30 秒・2,463,141 回）の計 **1,142 万回超（11,424,049 回）** を実行し、crash・oom・timeout・panic 0 件を確認した（`fuzz/fuzz_targets/m21_args.rs` の nightly コンパイルも確認済み）。

M22 の実測（レイヤー。M22 段 7。2026-12-21。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、`MallocSpaceEfficient=1`、予算 4 GiB、判定はプール 3 スレッド・ロードアベレージ 1 分値 8 未満の静穏回 `QUIET_LOAD`、3 回の幅。`bench edit --only 11,16 --group layers --threads 4,16 --runs 3`［全 3 回ともロードアベレージ 3.83〜6.31 の静穏回、Busy 0 件］および 24MP 多レイヤー PSD 書き出し・展開読込 `mem_smoke` 2 ケース。ADR-265）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | 24MP 写真・段 2（1500×1000）：M22 10 レイヤー（非通常整数モード：乗算／スクリーン／オーバーレイ／ハードライト／差の絶対値）最上段全面 `overlay` 調整の 1 手（`photo-layers10-blend-int-top`） | p50 7.66〜9.41・p95 8.17〜10.02 ms（4・16 スレッド p95 5.97〜6.61・2.51〜2.82 ms。`misses = 2`・背骨ピン保持） | p95 25 ms | 達成 |
| 11 | 同じ：M22 10 レイヤー（非通常浮動小数・HSL モード：ソフトライト／色相／彩度／輝度／カラー）最上段全面 `color` 調整の 1 手（`photo-layers10-blend-hsl-top`） | p50 10.17〜10.48・p95 10.45〜11.08 ms（4・16 スレッド p95 7.83〜8.70・3.19〜3.58 ms。`misses = 2`・背骨ピン保持） | p95 25 ms | 達成 |
| 11 | 同じ：M22 10 レイヤー（§22.3 `ClippedBase` 疎 `B0`＋`L0_place`＋`atop` クリップ子鎖）最上段クリップ子（`softLight`）の 1 手（`photo-layers10-clip-top`） | p50 3.32〜3.36・p95 3.50〜3.83 ms（4・16 スレッド p95 2.92〜3.27・1.74〜1.79 ms。`misses ≤ 3`・背骨／クリップ基底／下位子ピン保持） | p95 25 ms | 達成 |
| 11 | 同じ：M22 10 レイヤー（§22.3 分離グループ `IsolatedGroup`＋マスク［面積 36%］＋`hardLight`）内最上段子（`luminosity`）の 1 手（`photo-layers10-group-iso`） | p50 5.48〜5.71・p95 5.73〜6.07 ms（4・16 スレッド p95 4.78〜5.08・2.86〜3.07 ms。`misses ≤ 3`・背骨／下位子／グループマスクピン保持） | p95 25 ms | 達成 |
| 11 | 同じ：M22 10 レイヤー（§22.3 通過グループ `PassThroughGroup` `composite = "mix"`＋マスク［面積 49%］）の `Edit::SetMultiParams` 一括移動 1 手（`photo-layers10-group-pass-move`） | p50 9.81〜10.36・p95 10.54〜11.21 ms（4・16 スレッド p95 7.91〜8.44・4.10〜4.34 ms。`misses ≤ 5`・下層背骨／固定素材／マスクピン保持） | p95 25 ms | 達成 |
| 11 | 24MP 写真・段 2：M22 20 レイヤー全混載（非通常モード＋クリップ＋通過／分離グループ）最上段 `softLight` レイヤーの `offset` 移動 1 手（`photo-layers20-m22-top`） | p50 0.93〜1.07・p95 1.05〜1.21 ms（4・16 スレッド p95 0.95〜1.19・1.02〜1.10 ms。下層 19 層すべて背骨ピン保持・最上段の差分タイルのみ再計算） | p95 25 ms | 達成 |
| 11 | 同じ回（M20 既存 4 件の再計測）：`photo-layers10-top`・`photo-layers10-p3-top`・`photo-layers20-top`（判定）・`photo-layers10-mid`（参考） | 3 スレッド p95 2.14〜2.50・2.20〜2.79・2.16〜2.79・10.99〜14.33 ms（退行 0 件） | p95 25 ms（中段は記録） | 達成 |
| 16 | M20/M22 多レイヤー・非通常モード・クリッピング・分離／通過グループ・保存 11 ケースの決定性（プレビュー 8＋保存 3、3 スレッド経路＝別エンジン 1・3・16 スレッド、全 3 回） | 11 ケース × 3 回＝**33 / 33** すべて一致 | 一致 | 達成 |
| 17 | `mem_smoke`（24MP 11 層 PSD 書き出し `psd-kura-enc/1`、予算 4 GiB、3 スレッド、`psd_export_24mp_multilayer_stays_within_budget`） | 通し実測 **471.6 MiB**（基準 2.3 MiB・出力 PSD 455.7 MiB・11 層・5.89 秒）。狭予算 128 MiB で `EngineError::Limit` 即時安全拒否（ピーク 139.2 MiB・0.00 秒・一時ファイル残存 0 件） | 予算 4 GiB 以内・狭予算 `Limit` | 達成 |
| 17 | `mem_smoke`（24MP 11 層 PSD 展開読込＋1 パス `shapes_batch`/`decode_batch`＋描画、予算 4 GiB、3 スレッド、`psd_read_24mp_multilayer_stays_within_budget`） | 通し実測 **765.1 MiB**（基準 2.3 MiB）・見積 **1,925.4 MiB**（読込 1,719.4 MiB vs 非重複排除 7,280.9 MiB）・入力 463.5 MiB・13 スロット・1.28 秒。狭予算 128 MiB で `EngineError::Limit` 即時安全拒否（ピーク 0.4 MiB・0.00 秒） | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・狭予算 `Limit` | 達成 |

- **スイープ厳密性と `Edit::SetMultiParams`・実画素変化検証**：全 10 プレビューケース（M20 4 件＋M22 6 件）のスイープが初期値と交差せず全回一意であり、`offset` 移動ケースを段 2（1/4 縮小）でも毎手必ず変化するよう `4 px` 刻みにしたうえで、初期状態および各スイープ手のプレビュー出力画素ダイジェストが互いにすべて異なること（空振り合成 0 件）・下層背骨ピン保持（`misses <= expect_max_misses`）であることを単体テスト `preview_sweeps_never_hit_initial_params_and_keep_spine_hits` で常時検証している。
- **`EstimateSpec` 同一ファイル `file_groups` 重複排除の実証**：24MP 11 層 PSD（463.5 MiB・13 スロット）の展開読み込みでは、ファイル長重複排除がない場合の読込見積もりが **7,280.9 MiB**（7.1 GiB）となり 4 GiB 予算を超過するが、`EstimateSpec` の同一ファイル 1 回計上により **1,719.4 MiB**（全体見積 1,925.4 MiB、通し実測 765.1 MiB）へ抑えられ、1.28 秒で全層描画まで完了することを確認した。
- **長いファズ**（リリースビルド `KURA_FUZZ_SECS=60 KURA_FUZZ_ONLY=m22_args,psd_layers` および `KURA_FUZZ_SECS=30 KURA_FUZZ_ONLY=document,doc_parts,recipe cargo test --release -p kura-engine --test suite fuzz_smoke::long -- --ignored`）：新設した構造化引数ファズ `m22_args`（60 秒・**1,539,932 回**。`layer.blend` v2 全 20 モード × 3 `composite` × 全 9 形式 × `260×260` 複数タイル角 × `AtMost` 曖昧拒否、`Op::migrate(1)`、スキーマ 5 `NodeMeta`［構造化 JSON 検証］、`Edit::SetMultiParams` を検査）と `psd_layers`（60 秒・**1,551,653 回**。PSD v1 / PSB v2・圧縮 0/1/2/3・16bit `Lr16`・20/28/36/38B マスク `-2`/`-3`・66 段 `lsct` 拒否・不正 `luni`・1 パス一致・`psd-kura-enc/1` R2 決定性＆空グループ／2 段ネスト／グループ内クリッピング含む往復を明示スタック走査で検査）、およびスキーマ 5 種を拡充した `document`（30 秒・2,428,093 回）・`doc_parts`（30 秒・7,268,106 回）・`recipe`（30 秒・2,686,285 回）の計 **1,547 万回超（15,474,069 回）** を実行し、crash・oom・timeout・panic 0 件を確認した（`fuzz/fuzz_targets/{m22_args,psd_layers}.rs` の nightly コンパイルも確認済み）。
- **実アプリ確認用サンプル PSD**：全要素（背景グラデーション＋手描き乗算＋固定素材スクリーン＋E1 焼き込みソフトライト調整＋クリッピングマスク＋分離グループ＋通過グループ＋`-2` フェザーマスク＋日本語名 `luni`＋Display P3 ICC `1039`）を含む検証用 PSD（`notes.local/m22-verify-sample/kura-m22-layers-sample.psd`、1,376,333 バイト・15 レイヤーレコード、git 管理外・`generate_m22_verify_sample` で再生成可）と比較用参照 PNG（`kura-m22-layers-reference.png`）を出力し、`psd-kura-dec/1` 読み戻し再合成の全画素 1 ビット完全一致および ICC/DPI 保持を自動確認したうえで、2026-12-21 に利用者が Pixelmator で表示内容・PSD の内容（レイヤー構造）とも問題ないことを実機確認済み。

M23 の実測（筆と修正。M23 段 7。2026-12-21。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、`MallocSpaceEfficient=1`、予算 4 GiB、判定はプール 3 スレッド・ロードアベレージ 1 分値 8 未満の静穏回 `QUIET_LOAD`、3 回の幅。`bench edit --only 12,16 --group brush --threads 4,16 --runs 3`［全 3 回ともロードアベレージ 3.15〜5.26［4・16T 記録込み 3.09〜5.26］の静穏回、Busy 0 件］および 24MP `mem_smoke` 3 経路＋狭予算 128 MiB 2 経路。ADR-267）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 12 | 柔らかい筆 1 本（500 点・太さ 32px・硬さ 50%・間隔 15%・流量 60%・不透明度 80%・4096² RGBA8、`apply_appended`、`soft-stroke-4096-32px`） | p50 4.03〜4.36・p95 **4.27〜4.78 ms**（4・16 スレッド p95 4.19〜6.17・4.41〜5.45 ms） | p95 15 ms | 達成 |
| 12 | 柔らかい筆 1 本（200 点・太さ 64px・硬さ 50%・間隔 15%・24MP 段 2 縮小更新込み、`soft-stroke-24mp-64px`） | p50 10.78〜11.21・p95 **11.19〜11.92 ms**（4・16 スレッド p95 11.00〜15.74・12.31〜13.71 ms） | p95 25 ms | 達成 |
| 12 | グラデーション 1 回（4096² RGBA8・3 点・64×64 ブルーノイズ RPDF ディザ有り）：線形（`gradient-4096-linear`） | p50 13.66〜16.21・p95 **14.22〜17.18 ms**（4・16 スレッド p95 11.00〜18.38・4.60〜5.70 ms） | p95 25 ms | 達成 |
| 12 | 同じ：円形（`gradient-4096-radial`） | p50 8.14〜8.49・p95 **8.68〜9.15 ms**（4・16 スレッド p95 6.82〜13.16・3.28〜3.97 ms） | p95 25 ms | 達成 |
| 12 | 同じ：角度（`gradient-4096-angular`） | p50 16.66〜17.14・p95 **17.16〜20.81 ms**（4・16 スレッド p95 13.39〜27.58・5.03〜6.22 ms） | p95 25 ms | 達成 |
| 12 | 修正 1 チャンク（4096² テクスチャ RGBA8・16 点・32px・`apply_appended`、`retouch-chunk-4096-32px-*`）：指先・コピースタンプ・覆い焼き・スポンジ・ぼかし | 3 スレッド p95 **0.50〜0.62・0.54〜0.68・0.35〜0.45・0.36〜0.39・0.52〜0.63 ms**（4T 0.38〜1.12・16T 0.35〜0.72 ms） | p95 25 ms | 達成（5/5） |
| 12 | 修正 1 チャンク（24MP 段 2・16 点・64px・`apply_appended`＋`downscale_changed`、`retouch-chunk-24mp-64px-*`）：指先・コピースタンプ・覆い焼き・スポンジ・ぼかし | 3 スレッド p95 **8.95〜12.17・9.29〜13.79・8.50〜9.05・8.76〜11.34・9.14〜10.61 ms**（4T 8.98〜15.54・16T 8.59〜11.14 ms） | p95 25 ms | 達成（5/5） |
| 12 | 修復ブラシ（24MP 段 2・直径 64px・動的 V-cycle `f64` Poisson＋`downscale_changed`）：スポット（`heal-spot-24mp-64px`）・ソース指定（`heal-source-24mp-64px`） | p50 10.87〜11.52 / p95 **11.20〜11.98 ms**、p50 9.54〜12.72 / p95 **9.80〜13.84 ms**（4T 12.22〜15.75・16T 9.94〜12.28 ms） | p95 40 ms | 達成（2/2） |
| 12 | 同じ：スポット修復 直径 128px（参考、`heal-spot-24mp-128px`） | p50 16.59〜18.04・p95 **16.74〜20.01 ms**（4・16 スレッド p95 16.62〜20.76・14.64〜17.47 ms） | p95 40 ms（参考） | 記録 |
| 16 | M23 全 18 ケースの決定性（3 スレッドのエディタ経路［キャッシュ・`apply_appended`］＝別エンジン一括 1・3・16 スレッド＋PNG バイト列、全 3 回） | 18 ケース × 3 回＝**54 / 54** すべて一致 | 一致 | 達成 |
| 17 | `mem_smoke`（24MP 写真通し保存 2 経路、予算 4 GiB、3 スレッド、`photo_24mp_m23_brush_and_heal_stays_within_budget`）：柔らかい筆＋角度グラデ＋ぼかし（`soft-flat`）・大型修復 Poisson ~938×938（`heal-near-max`、`MAX_HEAL_BBOX_AREA` 近傍） | 通し実測 **165.3 MiB**（見積 430.4・上限 542.0 MiB・0.50 秒）・**139.3 MiB**（見積 472.0・上限 594.0 MiB・0.43 秒）、基準 2.3 MiB、終了後予算使用 0 B。狭予算 128 MiB で `EngineError::Limit` 安全拒否（ピーク 0.4 MiB・0.00 秒・終了後 0 B） | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・狭予算 `Limit` | 達成 |
| 17 | `mem_smoke`（24MP レイヤー文書エディタ経路：背景 `root_paint_node`＋画像レイヤー `LayerKind::Image`＋大型修復 ~898×898、段 2、`editor-layered`） | 通し実測 **139.3 MiB**（基準 2.3 MiB・見積最大 199.8・上限 253.8 MiB・0.42 秒）、クローズ後の予算使用量 **0 B**・取り置き **0 B**。狭予算 128 MiB で `EngineError::Limit` 安全拒否（ピーク 144.5 MiB・終了後使用／取り置き 0/0 B）。常時 CI スモーク 2 経路（`jpeg-soft-brush-gradient-png` 1.9 / 見積 6.0 MiB・`jpeg-heal-poisson-png` 1.3 / 見積 7.1 MiB）も通過 | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・終了後 0 復帰・狭予算 `Limit` | 達成 |

- **1 ビット不変高速化による 4096² グラデーション 3 スレッド p95 安定達成（ADR-267）**：初回 3 回実測では 16 判定ケースが余裕達成だった一方、`gradient-4096-angular` の 3 回目のみ 3 スレッド p95 29.48 ms（4 スレッドでは 13.28〜14.95 ms）と 25 ms を超過した。原因は ① `apply_gradient` が全ストップ不透明・通常合成・不透明度 100% の全面上書き時にも `Raster::update_tiles`（`Arc::make_mut`）でキャッシュ共有中 256 タイル＝64 MiB の旧画素を無駄に `memcpy` していた点、② `determinism::par_blocks` の Rayon 既定 2 分割が 3 スレッド時に 256 タイルを 64 タイル単位の偏りチャンクへ割り当てて tail p95 を跳ね上げていた点にあった。①を独自所有タイルは再利用・共有タイルのみ旧画素コピーなしで新規確保する `Raster::overwrite_tiles` へ切り替え、②を `with_max_len(count.div_ceil(32).max(1))` による動的ワークスティール均等化へ改め、さらに線形高速経路を 2 段分離（`t_row`＋`write_opaque_rgba8_row`）した結果、全ゴールデン・共有テストベクタを 1 ビットも変えずに `gradient-4096-angular` 3T p95 **17.16〜20.81 ms**・`radial` **8.68〜9.15 ms**・`linear` **14.22〜17.18 ms** となり、全 17 判定ケース × 3 回＝**51 / 51 全達成**した。
- **空振りゼロ・`apply_appended` 厳密性の常時検証**：単体テスト `bench_edit::editor::tests::m23_paint_cases_produce_unique_non_noop_digests_and_appended_path` により、全 18 ケースすべてが毎手 `stats.appended == 1`・段フォールバックなし・互いに一意な出力画素ダイジェスト（空振り 0 件）であることを常時強制検証している（修正 5 種は 4096² 側へテクスチャ付き RGBA8 キャンバスを使い、修復 3 種は 24MP 上の非重複格子配置で毎手新鮮な領域を修復する）。
- **長いファズ**（リリースビルド `KURA_FUZZ_SECS=60 KURA_FUZZ_ONLY=m23_args` および `KURA_FUZZ_SECS=30 KURA_FUZZ_ONLY=document,doc_parts,recipe cargo test --release -p kura-engine --test suite fuzz_smoke::long -- --ignored`）：新設した構造化引数ファズ `m23_args`（60 秒・**919,803 回**。`paint.actions` v2 の柔らかい筆／消しゴム全 15 合成×全 9 形式×`260×260` 複数タイル、グラデーション 3 種＆32 点＆同位置ハードステップ、修正 6 種＆0 ダブ区間込みチャンク分割 E21 1 ビット一致＆`Heal` 透明隣接 Neumann／狭ネック／孤立島／`MAX_HEAL_BBOX_AREA` 厳密 `Ok`/`TooLarge` 境界、`Op::migrate(1)` の `UnknownVersion` 厳密検証、`EditSession::preview_continue_if` ランダム編集列、凍結範囲外独立検査 `out_of_frozen_range`［無効ノード・`prevDab` 座標範囲・JSON 整数浮動小数表記 `8.0` 正規化対応］を検査）と、M23 v2 種を拡充した `document`（30 秒・2,187,617 回）・`doc_parts`（30 秒・7,492,168 回）・`recipe`（30 秒・2,608,839 回）の計 **1,320 万回超（13,208,427 回）** を実行し、crash・oom・timeout・panic 0 件を確認した（`fuzz/fuzz_targets/m23_args.rs` の nightly コンパイルも確認済み）。

M24 の実測（変形。M24 段 7。2026-12-25。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、`MallocSpaceEfficient=1`、予算 4 GiB、判定はプール 3 スレッド・ロードアベレージ 1 分値 8 未満の静穏回 `QUIET_LOAD`、3 回の幅。`bench edit --only 11,16 --group transform --threads 4,16 --runs 3`［全 3 回ともロードアベレージ 3.84〜5.77（4・16T 記録込み 3.79〜5.77）の静穏回、Busy 0 件］、異サイズ変形レシピ一括 E4 `bench batch --transform --items 20 --e4 20 --runs 1`、および 24MP `mem_smoke` 2 経路＋狭予算 128 MiB 2 経路。ADR-269）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | 自由変形（`image.transform` `expand`・`Lanczos3`）射影ハンドル 1 手（24MP 段 2、`photo-transform-free-expand`） | p50 13.54〜13.58・p95 **14.00〜14.45 ms**（4・16 スレッド p95 11.13〜11.33・4.60〜4.87 ms） | p95 25 ms | 達成 |
| 11 | 10 層レイヤー最上段の自由変形（`SetMultiParams`＋`offset` 同時更新・下層 9 層背骨ピン保持 `misses = 2`、24MP 段 2、`photo-transform-layers10-top`） | p50 2.38〜2.47・p95 **2.48〜2.56 ms**（4・16 スレッド p95 2.42〜2.46・2.49〜2.51 ms） | p95 25 ms | 達成 |
| 11 | 遠近の補正（`image.perspective` `sliders`・最大内接矩形自動 `crop`）垂直／水平 1 手（24MP 段 2、`photo-perspective-sliders`） | p50 9.57〜9.84・p95 **10.24〜10.49 ms**（4・16 スレッド p95 7.93〜8.04・3.49〜3.53 ms） | p95 25 ms | 達成 |
| 11 | 遠近の補正（`image.perspective` `quad`・4 点正面化）ピン移動 1 手（24MP 段 2、`photo-perspective-quad`） | p50 9.03〜9.18・p95 **9.41〜9.56 ms**（4・16 スレッド p95 7.61〜7.73・3.38〜3.39 ms） | p95 25 ms | 達成 |
| 11 | ワープ（`image.warp` 3×3 制御格子・`expand`・双 3 次 Bézier 凸包＋32 分割三角メッシュ逆写像）制御点ドラッグ 1 手（24MP 段 2、`photo-warp-3x3`） | p50 18.67〜19.04・p95 **19.13〜19.53 ms**（4・16 スレッド p95 14.69〜14.79・6.44〜6.78 ms） | p95 25 ms | 達成 |
| 11 | ワープ（`image.warp` 8×8 最大格子 64 セル・`keep`）制御点ドラッグ 1 手（24MP 段 2、`photo-warp-8x8`） | p50 18.76〜19.01・p95 **19.24〜19.48 ms**（4・16 スレッド p95 14.63〜14.68・6.60〜6.85 ms） | p95 25 ms | 達成 |
| 11 | ゆがみ 1 チャンク（`image.liquify` `push` 64px・16 点・`AppendItems`→`apply_appended_with_inputs`＋疎変位場 `OpState`、24MP 段 2、`photo-liquify-push-chunk`） | p50 0.84〜0.87・p95 **0.94〜0.98 ms**（4・16 スレッド p95 0.96〜0.98・0.97〜1.02 ms） | p95 25 ms | 達成 |
| 11 | 同じ：渦（`image.liquify` `twirlCw` 64px・16 点、`photo-liquify-twirl-chunk`） | p50 0.95〜0.97・p95 **1.07〜1.11 ms**（4・16 スレッド p95 1.07〜1.08・1.09〜1.10 ms） | p95 25 ms | 達成 |
| 11 | 同じ：復元（`image.liquify` `reconstruct` 64px・16 点・全 0 タイル `None` 再圧縮、`photo-liquify-reconstruct-chunk`） | p50 0.99〜1.00・p95 **1.07〜1.26 ms**（4・16 スレッド p95 1.08〜1.11・1.09〜1.11 ms） | p95 25 ms | 達成 |
| 16 | M24 全 9 ケースの決定性（3 スレッドのエディタ経路［キャッシュ・差分］＝別エンジン一括 1・3・16 スレッド＋PNG バイト列、全 3 回） | 9 ケース × 3 回＝**27 / 27** すべて一致 | 一致 | 達成 |
| 17 | `mem_smoke`（24MP 写真変形通し保存：`image.transform(expand)`＋`image.warp(8×8)`＋`image.liquify` 多ストローク、予算 4 GiB、3 スレッド、`photo_24mp_m24_transform_stays_within_budget`） | 通し実測 **147.4 MiB**（基準 2.3・見積 634.5・上限 797.1 MiB・終了後使用 0 B・2.44 秒）。狭予算 128 MiB で `EngineError::Limit` 安全拒否（ピーク 0.3 MiB・終了後 0 B・0.01 秒） | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・狭予算 `Limit` | 達成 |
| 17 | `mem_smoke`（24MP 変形レイヤー文書エディタ：背景 `image.liquify` `OpState`＋画像レイヤー `transform`/`warp`＋`SelectionTransform`、段 2＋100% 等倍ズーム、予算 4 GiB） | 通し実測 **307.9 MiB**（基準 2.3・見積最大 486.9・上限 612.7 MiB・1.66 秒）、クローズ後の予算使用量 **0 B**・取り置き **0 B**（`SparseDispField` リーク 0）。狭予算 128 MiB で `EngineError::Limit` 安全拒否（ピーク 143.0 MiB・0.72 秒・終了後使用／取り置き 0/0 B）。常時 CI スモーク `jpeg-transform-warp-liquify-png`（512×384 4 操作通し：読む 1.3 / 見積 2.2 MiB・通し 5.8 / 見積 20.9 MiB・基準 3.7 MiB）も通過 | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・終了後 0 復帰・狭予算 `Limit` | 達成 |

- **スイープ一意性・高速経路厳密性の常時検証**：単体テスト `bench_edit::transform::tests::transform_bench_cases_are_unique_and_hit_fast_paths`（および `quick_m24_transform_bench_runs`）により、全 9 ケースの 79 周期スイープが初期値・相互とも非重複で出力画素ダイジェストがすべて一意であること（空振り 0 件）、10 層レイヤー最上段が厳密 10 層構成かつ `SetMultiParams` 1 手で下層 9 層再計算 0（`misses <= 2`）であること、およびゆがみ 3 種すべてが毎手 `stats.appended == 1`・`OpState` キャッシュ活用であることを常時強制検証している。
- **異サイズ変形レシピ一括加工 E4**（`MallocSpaceEfficient=1 kura-devtools bench batch --transform --items 20 --e4 20 --runs 1`）：5 種の異サイズ・異アスペクト比 PNG（`640×480`・`480×640`・`512×320`・`720×405`・`360×480`、計 20 件）へ `image.perspective` → `image.transform(expand)` → `image.warp(3×3)` → `image.liquify` → `SelectionTransform` 外殻 `mix` ダイヤモンド（`Origin::Free` `mask.color_range` 起点）のレシピを適用し、上書き `png×20` **1,962 ms**（後のジョブ 169 ms）・別名 `png×20` **1,547 ms**、全 20 件の実エディタ保存との 1 バイト照合で **不一致 0 / 20 件（20 / 20 完全一致）** を達成した（常時単体テスト `bench_app::batch::tests::quick_transform_run_applies_m24_recipe_and_matches_the_editor` も通過）。
- **長いファズ**（リリースビルド `KURA_FUZZ_SECS=60 KURA_FUZZ_ONLY=m24_args` および `KURA_FUZZ_SECS=30 KURA_FUZZ_ONLY=document,doc_parts,recipe cargo test --release -p kura-engine --test suite fuzz_smoke::long -- --ignored`）：新設した構造化引数ファズ `m24_args`（60 秒・**69,386 回**。変形 4 操作 × 全 9 形式 × 複数タイル角境界 `260×260` × 無効化ノード × 隠し引数 `previewBounds`/`previewLevel`/`scaleLevel`/`size`、独立凍結範囲判定 `out_of_frozen_range`［浮動小数整数 `8.0` 正規化・`prevDab` 座標範囲・隠し引数・無効化ノード］、`render_area` `fallbacks == 0` ＆上流ホールタイル `adjust.exposure -> op` 鎖、`image.liquify` 0 ダブ微小チャンク分割 E21 `stats.appended == 1` ＆動的 `val_bytes + 1024` `OpState` 単独退避フォールバック、`SelectionTransform` 外殻 `mix` ダイヤモンド［`260×260`・`[` 生 JSON・エラー伝播］、`SpaceMap::Reset` メタデータ破棄を検査）と、M24 種を拡充した `document`（30 秒・847,041 回）・`doc_parts`（30 秒・4,646,959 回）・`recipe`（30 秒・1,528,848 回）の計 **709 万回超（7,092,234 回）** を実行し、crash・oom・timeout・panic 0 件を確認した（`fuzz/fuzz_targets/m24_args.rs` の nightly コンパイルも確認済み）。

M25 の実測（文字と図形。M25 段 7。2026-12-25。Apple M4 Max（高性能 12・高効率 4 コア）、128 GB、macOS 26.7、内蔵 SSD、リリースビルド、`MallocSpaceEfficient=1`、予算 4 GiB、判定はプール 3 スレッド・ロードアベレージ 1 分値 8 未満の静穏回 `QUIET_LOAD`、3 回の幅。`bench edit --only 11,16 --group text_shapes --threads 4,16 --runs 3`［全 3 回ともロードアベレージ 2.77〜4.29 の静穏回、Busy 0 件］、異サイズ図形＆効果レシピ一括 E4 `bench batch --text-shapes --items 20 --e4 20 --runs 1`［ロードアベレージ 2.5〜3.0］、および 24MP `mem_smoke` 2 経路＋狭予算 128 MiB 2 経路。ADR-271）：

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 11 | 横書き 40 字ボックス折り返し（`text.render` 線形グラデ＋外側縁取り、`SetMultiParams` `offset` 同期、`misses = 2`、24MP 段 2、`photo-text-box-horiz-40ch`） | p50 1.50〜1.57・p95 **1.59〜1.65 ms**（4・16 スレッド p95 1.60〜1.62・1.70〜1.78 ms） | p95 25 ms | 達成 |
| 11 | 縦書き文字（`text.render` `vertical`・`vrt2`/`vert` 日英混在、`SetMultiParams` 同期、`misses = 2`、24MP 段 2、`photo-text-vertical`） | p50 0.91〜0.93・p95 **0.97〜0.99 ms**（4・16 スレッド p95 0.97〜1.16・1.10〜1.14 ms） | p95 25 ms | 達成 |
| 11 | 10 層レイヤー最上段文字（主＋補助フォントフォールバック・下層 9 層背骨ピン保持 `misses = 2`、24MP 段 2、`photo-text-layers10-top`） | p50 0.59〜0.59・p95 **0.62〜0.63 ms**（4・16 スレッド p95 0.61〜0.61・0.71〜0.73 ms） | p95 25 ms | 達成 |
| 11 | 大判角丸図形プリミティブ（`shape.render` 3 点線形グラデ＋`outside` ストローク、`SetMultiParams` 同期、`misses = 2`、24MP 段 2、`photo-shape-grad-outside`） | p50 4.05〜4.09・p95 **4.35〜4.50 ms**（4・16 スレッド p95 3.56〜3.73・2.10〜2.11 ms） | p95 25 ms | 達成 |
| 11 | 16 頂点 3 次ベジェ複合パス（`shape.render` 2 閉サブパス `evenOdd`＋円形グラデ＋破線、`SetMultiParams` 同期、`misses = 2`、24MP 段 2、`photo-shape-bezier16-dash`） | p50 3.42〜3.43・p95 **3.52〜3.60 ms**（4・16 スレッド p95 2.91〜2.99・1.74〜1.81 ms） | p95 25 ms | 達成 |
| 11 | レイヤー効果 4 種同時（`layer.effects` 境界線＋影＋外側／内側光彩・`SetMultiParams` `effects_pad` 同期、`misses = 2`、24MP 段 2、`photo-effects-all4-sync`） | p50 5.28〜5.33・p95 **5.51〜5.53 ms**（4・16 スレッド p95 5.43〜5.71・5.50〜5.62 ms） | p95 25 ms | 達成 |
| 11 | 文字＋レイヤー効果連結枝（下層図形＋効果キャッシュ保持・文字→効果→合成 3 ノード更新 `misses = 3`、24MP 段 2、`photo-text-shape-effects-chain`） | p50 4.28〜4.36・p95 **4.56〜4.59 ms**（4・16 スレッド p95 4.42〜4.55・4.52〜4.64 ms） | p95 25 ms | 達成 |
| 16 | M25 全 7 ケースの決定性（3 スレッドのエディタ経路［キャッシュ・差分］＝別エンジン一括 1・3・16 スレッド＋PNG バイト列、全 3 回） | 7 ケース × 3 回＝**21 / 21** すべて一致 | 一致 | 達成 |
| 17 | `mem_smoke`（24MP 文字・図形・効果通し保存：固定フォント＋横／縦文字＋大判図形＋4 種同時レイヤー効果、予算 4 GiB、3 スレッド、`photo_24mp_m25_text_shapes_stays_within_budget`） | 通し実測 **139.3 MiB**（基準 2.4・見積 531.8・上限 668.7 MiB・終了後使用 0 B・0.53 秒）。狭予算 128 MiB で `EngineError::Limit` 安全拒否（ピーク 0.5 MiB・終了後 0 B・0.00 秒） | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・狭予算 `Limit` | 達成 |
| 17 | `mem_smoke`（24MP 文字・図形・効果レイヤー文書エディタ：段 2 編集 3 手＋100% 等倍ズーム、予算 4 GiB） | 通し実測 **139.3 MiB**（基準 2.4・見積最大 272.8・上限 345.0 MiB・0.54 秒）、クローズ後の予算使用量 **0 B**・取り置き **0 B**。狭予算 128 MiB で `EngineError::Limit` 安全拒否（ピーク 139.3 MiB・0.40 秒・終了後使用／取り置き 0/0 B）。常時 CI スモーク `jpeg-text-shape-effects-png`（512×384 図形＋4 効果：読む 1.3 / 見積 2.2 MiB・通し 3.4 / 見積 13.0 MiB・基準 3.8 MiB）も通過 | 見積もり × 1.25 ＋ 4 MiB・予算 4 GiB 以内・終了後 0 復帰・狭予算 `Limit` | 達成 |

- **OS フォント非依存 1 ビット決定性とスイープ厳密性の常時検証**：受け入れテスト `kura-engine` `tests/m25_stage7.rs::e90_os_font_independent_1bit_determinism`（独立エンジン間・1/3/16 スレッド間・TTF ⇔ WOFF 1.0 同一 SFNT 間・canonical JSON 往復間・`shape_to_vector_path` 変換前後）および `kura-core` `text_shapes_tests::e90_os_font_independent_determinism_across_libraries`（2 つの独立ライブラリ間・TTF vs WOFF1）により、OS フォント DB を一切呼ばず 1 ビット（PNG 1 バイト）完全一致することを常時検証している。あわせて `bench_edit::text_shapes::tests::text_shapes_bench_cases_are_unique_and_hit_fast_paths`（および `quick_m25_text_shapes_bench_runs`）で全 7 ケースの空振り 0・下層ピン保持（`misses <= 2..=3`）・エディタ等倍⇔一括 1 ビット一致を常時検証している。
- **異サイズ図形＆効果レシピ一括加工 E4**（`kura-devtools bench batch --text-shapes --items 20 --e4 20 --runs 1`）：5 種の異サイズ PNG（`640×480`・`480×640`・`512×320`・`720×405`・`360×480`、計 20 件）へ角丸図形（グラデ＋`outside` ストローク）→ 4 種 `layer.effects`＋3 次ベジェ複合パス（`evenOdd`＋破線）→ `layer.effects` の全 `Origin::Free` レシピを適用し、上書き `png×20` **249 ms**（後のジョブ 135 ms）・別名 `png×20` **252 ms**、全 20 件の実エディタ保存との 1 バイト照合で **不一致 0 / 20 件（20 / 20 完全一致）** を達成した（常時単体テスト `bench_app::batch::tests::quick_text_shapes_run_applies_m25_recipe_and_matches_the_editor` も通過）。
- **長いファズ**（リリースビルド `KURA_FUZZ_SECS=60 KURA_FUZZ_ONLY=m25_args`、`KURA_FUZZ_SECS=60 KURA_FUZZ_ONLY=font_decode`、および `KURA_FUZZ_SECS=30 KURA_FUZZ_ONLY=document,doc_parts,recipe cargo test --release -p kura-engine --test suite fuzz_smoke::long -- --ignored`）：新設した構造化引数ファズ `m25_args`（60 秒・**91,324 回**。`text.render` v1・`shape.render` v1［全 7 図形 `shape_to_vector_path` 1 ビット一致不変条件含む］・`layer.effects` v1［全 9 形式 × `260×260` 上流穴あきタイル E18 `fallbacks == 0`］・`text.render -> layer.effects` `Dim::AtMost` 鎖、および独立凍結範囲判定 `out_of_frozen_range` を検査）と `font_decode`（60 秒・**2,420,660 回**。TTF/OTF/TTC/WOFF 1.0/WOFF2/`sbix` 復号＋成功時 `skrifa`/`harfrust`/`text.render` 通過・2 回決定性を検査し、上流 `read-fonts` の `glyf` パニックを含め全件 `catch_unwind` で安全捕捉）、およびスキーマ 6 種を拡充した `document`（30 秒・1,238,834 回）・`doc_parts`（30 秒・7,797,026 回）・`recipe`（30 秒・2,199,112 回）の計 **1,374 万回超（13,746,956 回）** を実行し、crash・oom・timeout・panic 0 件を確認した（`fuzz/fuzz_targets/{m25_args,font_decode}.rs` の nightly コンパイルも確認済み）。

## 14. 書き出しとバックアップ（M9）

- **書き出し**（`kura_core::export`、ジョブ `kind = 'export'`。ADR-120）：
  - 選んだアイテム（重ねて選んだものは 1 回）を書き出し先のフォルダへ、ユニットはユニット名のフォルダの中に並び順でコピーする。読むのはライブラリの `files/` だけで、同じボリュームならクローン。
  - ファイル名は元のファイル名（`/`・`:`・制御文字は `_`、先頭の `.` は `_`、255 バイトまで）。ただし元のファイル名の拡張子が今の中身（`items.ext`）と違う形式なら（形式を変えて上書きした・M12。`original_name` は変えない）、元の名前の語幹に今の拡張子を付ける（`jpg` と `jpeg` のように形式の表の ID が同じなら元の名前のまま。`export::names::export_name`）。書き出し先の既存のファイル・フォルダは上書きしない：一時ファイル（`.kura-export-<job>-<n>.part`）にコピーしてから、すでにあれば失敗するハードリンクで名前を付ける（あれば「名前 2.jpg」）。ハードリンクが使えないボリュームでは、ないことを確かめて名前を変える。ユニットのフォルダは `create_dir`（あれば「鎌倉 2」）。
  - 最後に `kura-export.json`（あれば「kura-export 2.json」）を書く：`{ app, version, exportedAt, items: [{ file, originalName, title, kind, hash, sizeBytes, width, height, durationMs, rating, note, tags, folders, units, sourceSite, sourceUrl, capturedAt, importedAt }] }`。日時は ISO 8601 の UTC、タグは「名前空間:名前」、フォルダはいちばん上からの名前の列。
  - 一時停止・再開できる（位置・書いたファイル・ユニットのフォルダの名前を `result_json` に保存）。中止しても書いたファイルは消さない。ライブラリのファイルがないものは失敗として数えて続ける。
  - 入口：ファイル › 書き出す…（⌘⇧E）、項目のメニュー。進捗は取り込みと同じカプセルに出し、終わったら「Finder で表示」。
  - **名前の規則と形式の変換**（M15 段 3。ADR-205。`export::names`・`export::formats`。ジョブの入力の `options`。省けば上のとおり）：
    - 名前：テンプレート（`{名前}`・`{元の名前}`・`{番号}`（書き出す順、3 桁）・`{ユニット}`・`{幅}`・`{高さ}`。null なら元のファイル名。前から 1 回だけ置き換え、入れた値の中の `{…}` は置き換えない）、書き方（そのまま・snake_case・kebab-case・PascalCase・camelCase。区切りは空白・`_`・`-`・`.`・全角の空白と ASCII の大文字小文字の境目）、ASCII だけにする（書き方の前に、ASCII でない文字の並びを語の区切りにし、それでできた続いた区切りと両端だけを詰める。もともと ASCII の名前は変えない。空になれば `item-<ID>` に書き方を当てたもの）。ユニットのフォルダにも書き方と ASCII を当てる（空になれば `unit-<ID>` に書き方を当てたもの）。255 バイトを超える名前は語幹の側を詰めて拡張子を残す。最後に上の `safe_name`。
    - 形式：画像・音声ごとに `original`（そのまま写す。M9）・`playable`（変えない。ただしゲームエンジンが読める表（画像は PNG・JPEG・WebP、音声は WAV・Ogg Vorbis・MP3）にない形式は、画像は PNG、音声は可逆（FLAC・AIFF・ALAC の m4a）なら WAV・非可逆（AAC・Opus など）なら Ogg Vorbis（書けなければもう一方）に変える。段 3 の検証の直し・利用者の決定）・`to`（その形式。同じ形式なら写す）。動画・フォント・3D はいつも写す。変えるときは、一括と同じく元＋頭の文書の出力の形式を変えた文書を、保存の準備の段（`Saver::prepare_graph`。予算・プール・音声は流して書く・SVG の働き手も同じ。コミットしない描きなのでアンカーは作らない（あるアンカーは使う））で staging に描き、書き出し先へ置いてから staging を捨てる（版は足さない。固定の段のデコーダとエンコーダなら、同じ設定で同じバイト列。OS・外部ツールの段を通る形式は約束しない）。エンジンの部品がないライブラリでは、形式を変える 1 件は `Unsupported`。OS のデコーダで読む前後は途中経過の `decoding` に位置を DB にだけ書き（画面へは送らない）、落ちたらその 1 件を次の回に失敗にする。ゴミ箱の中のアイテムは書き出さずに飛ばし、結果の `skipped` に数える（⌘⇧E と項目のメニューもゴミ箱では出さない）。形式を変えた出力の中身は `item_outputs` に記録する（今と同じ中身なら書かない。プロジェクトの照らし直しが「持ち出した出力」として一致させる）。
    - 同じ名前があるとき（段 3 の検証の直し・利用者の決定。ADR-205 (6)）：そのファイルの中身が書く中身と同じなら書かない（時刻を変えず、エンジンが読み直さない。大文字小文字だけ違う名前なら名前を直す）。Kura がこのアイテムとして書いた記録（`export_files`）どおりのまま（大きさ・更新時刻・中身が記録と同じで、この回に書いたものでない）なら、一時ファイルを rename で入れ替えて置き換える。ほかのファイル（取り込み元のファイル・利用者が直したもの・ほかのアイテムとして書いたもの・読めないもの）は壊さず「名前 2」。ユニットのフォルダは、同じ名前のフォルダの中にそのユニットのアイテムの記録があれば使い直し、ほかは「名前 2」。一時ファイルは書くと決めてから作る。置き換えた（または同じ中身で書かなかった）数は結果の `replaced`、形式を変えた数は `converted`。`kura-export.json` の `hash`・`sizeBytes` は M9 のとおりアイテムの今の中身（形式を変えたファイルの中身ではない）。
    - `manifest` が偽なら `kura-export.json` を添えない（登録したプロジェクトの中へは既定で添えない。段 3 の決定 4）。`project` があれば、終わったあとにプロジェクトの照らし直しを積む。
- **ドラッグアウト**（M15 段 5。ADR-202・207。`kura_core::export::dragout`・`kura_mac::begin_drag`・Swift の `DragOut.swift`）：
  - タイル・リストの行のアプリの中のドラッグ（`dragState.ts`）が窓の外へ出たら（ページの座標が表示範囲の外）、アプリの中のドラッグを終えて `dragout_start` を呼ぶ。Rust は名前と形式を決めて（下）一時置き場 `staging/dragout/<回>/` に作り始め、メインスレッドで WKWebView から `NSDraggingSession` を始める（今のマウスの位置で合成した `leftMouseDragged`。ボタンが離れていれば始めない）。窓に戻ってもアプリの中のドラッグには戻らない。「窓の外」は Kura の窓の枠の外（ほかのアプリの窓が上に重なっていても、枠の中なら切り替えない）。OS のドラッグが終わったら、WebView に離した位置で合成の `leftMouseUp` を渡す（ページの中のドラッグの途中で引き継いだので、渡さないと WebKit が押したままと思い、次のクリック・ドラッグを取り違える。2026-11-21 にアプリで確かめた）。押したタイルの上で離すとこの離しにクリックが続くので、画面は切り替えたあとの次の離しに続くクリックを捨てる（離しが届かずに次の押しが来たら捨てない）。`with_webview` が 5 秒で答えなければ始めなかったことにし、そのあとでメインスレッドが回っても始めない（門を持ったまま始める）。
  - 名前と形式は持ち出し先のプロジェクト（設定 `project.dragout`。選んでいなければ、登録が 1 つならそれ）の持ち出しの既定（`project_settings`）。なければ名前も形式もそのまま（M9 と同じ名前）。書き出しと同じ名前の規則と形式の変換（`render_converted`。版を足さず、出力の中身を `item_outputs` に記録する）。ばらのアイテムは回のフォルダに、ユニットはユニット名のフォルダ（中は並び順）。回の中で同じ名前は「名前 2」（大文字小文字と Unicode の正規化を問わない。ばらのファイルとユニットのフォルダは同じ名前の空間）。置くところにもう何かあれば書かない（上書き・削除しない）。ゴミ箱の中・見つからないアイテムとユニットは飛ばして数える。1 回は選んだもの（ユニットのメンバーを含め、飛ばすものも数える）が 1,000 件まで。ジョブにはしない（利用者がその場で待つ用意。§4）。形式を変える描きの予算は対話の枠で待たずに確保し、今すぐ確保できなければその 1 件は作らない（`GraphExtra::interactive`・`EngineRuntime::admit_with`。段 5 の検証の直し・利用者の決定）。写しはクローン、できなければ（APFS でないボリューム）空き（ファイル ＋ 64 MiB）を確かめてから 8 MiB ずつ写し、回の中止で止める。
  - 作るのは回ごとに 1 本のスレッド（写しを先、形式を変えるものを後に）。項目ごとの `NSPasteboardItem` は `public.file-url` の data provider で、落とす先が求めたら（メインスレッド）その項目ができるまで、回の最初に求められてから 20 秒まで待つ（過ぎたら渡さない。フォルダは中が全部終わり、どれかができていれば渡し、作れなかったファイルは数えて知らせる。段 5 の検証の直し・利用者の決定）。形式を変えたものは、置いたら渡せるようにしてから出力を記録する。ドラッグの見た目は小さなサムネイル（なければ種類のアイコン、ユニットはフォルダのアイコン）。
  - source の操作はアプリの外だけ「コピー」（⌥・⌘ は効かない）。ドラッグのあいだ、Kura の窓のドラッグを受ける view（Tauri のファイルドロップの受け手の WebView など）を落とす先から外し、終わったら戻す（受けると取り込みの重ね表示が出て、data provider が渡さずに返した約束を wry 0.57 が unwrap して落ちる。段 5 の検証の直し）。data provider は渡さずに返すとその回のあいだ二度と求められないので、ほかのアプリには待って渡す。画面も一時置き場のファイルのドロップを捨てる（NFC にそろえて比べる。Kura 自身に落としても取り込まない）。渡すファイルの URL は Rust が作った名前のバイト列のまま作る（`fileURLWithFileSystemRepresentation`。`fileURLWithPath` は NFD に分解し、落とす先の名前が変わる）。
  - 終わったら（`draggingSession:endedAt:`）、1 つでも渡した回は 2 秒後に照らし直し（`project::queue_if_registered`）を積み、10 分後に回のフォルダを消す。渡さなかった回はすぐ消す。落ちたかは AppKit の `operation` でなく渡したかで決める（受け取っても NO を返す先がある。Finder は上を通っただけでもデータを求めるので、その回も渡したとみなす）。まだ作っていないものは作るのをやめる。片付けの係（1 本のスレッド）が時を見る。ライブラリを閉じるときは作るのをやめて `staging/dragout` を消し（最初の close だけ。閉じたあとに同じライブラリを開き直した一時置き場を、古いセッションの Drop が消さない）、開くときは staging の掃除で消える。終わりの知らせ `dragout://ended` は、落とす先が求めたのに渡せなかった項目（`missed`）と、渡したフォルダの中で作れなかったファイル（`incomplete`）を画面に知らせる。
- **バックアップ**（`kura_core::library::backup`。ADR-121）：
  - SQLite の backup API で、読み取り専用の別の接続から `backups/library-YYYYMMDD-HHMMSS.sqlite`（UTC）へ少しずつ写す（書き込みは止めない）。一時ファイルに写してから名前を変え、1 つのファイルで開けるよう `journal_mode = DELETE` にする。
  - 開いて 20 秒後と、そのあと 1 時間ごとに確かめ、前回から 24 時間以上たっていれば作る。新しい 7 個を残し、`backups/` の中のこの形の名前のものだけ消す。設定画面から今すぐ作れる。
  - 戻すのはアプリの外で手で行う（docs/data-model.md §1）。
- **マイグレーションの前**（M11。docs/data-model.md §5、ADR-156）：未適用のマイグレーションがある既存のライブラリ（版 1 以上）を開くときは、当てる前に次の順で確かめる。
  1. 空き：DB の大きさ（頁の数 × 頁の大きさ）から要る空きを見積もる（`library::upgrade::space_needed`＝DB の 3 倍 ＋ 64 MiB。当てる前のバックアップ 1 つと、作り直す表を DB の中と WAL に 1 つずつ）。ボリュームの空き（アプリが渡す `UpgradeHooks::free_space`。macOS は kura-mac の `volume_capacity` の「使用可能」）が足りなければ、バックアップも取らずに断る（`NoSpace`。ライブラリは変えない）。空きが読めなければ確かめずに進む（ログに warn）。10 万件の seed（DB 51.8 MB）で測った増え方の最大は 119.6 MB（DB の 2.31 倍）で、見積もり（約 222 MB）に収まる。
  2. バックアップ：書き込みの接続から backup API で、いつもの名前（`backups/library-YYYYMMDD-HHMMSS.sqlite`・DELETE モード）に一度に写す。7 個の保持に乗る。失敗したら当てずに開くのを失敗にする（ディスクの空きが足りなければ `NoSpace`、ほかは `BackupFailed`。当てる途中で空きが尽きたときも `NoSpace`）。新しいライブラリ（版 0）では作らない。
  - 当てる・知らせ・失敗の code は §3（`library://upgrade`・`LibraryTooNew`・`NoSpace`・`BackupFailed`・`UpgradeFailed`）と docs/data-model.md §5。

## 15. 編集（M10〜。正本は docs/editing.md）

- **クレート**：`kura-engine` がエンジン本体（ADR-134）。kura-core は保存・版・GC・解析と一括加工のジョブと DB（M11 以降）と ffmpeg の段（段 9）、kura-mac は ImageIO・AudioToolbox によるコーデック（Platform の段。段 9）、src-tauri はコマンドと kura:// の `/edit`・`/peaks`（M11・M12）を受け持つ。
- **文書**：元に対する累積の操作のノードの並び（docs/editing.md §4、ADR-135）。エディタとの通信で送るのは文書だけで、画素・波形は Rust が描いて kura:// で配る。
- **決定性と版**：docs/editing.md §8（ADR-136・138）。kura-engine の `clippy.toml` で禁じる API を機械的に強制し、ゴールデンは追記だけにする。
- **コーデック**：Pinned（Rust）→ Platform（kura-mac）→ External（ffmpeg）の順。C のライブラリは同梱せず、足りないエンコーダは自作する（ADR-137）。
- **実行の場**（段 10。ADR-154、docs/editing.md §12）：kura-core の `edit::EngineRuntime` が、エンジン 1 つ・プレビュー（エディタ）と一括（保存・一括加工のジョブ）の 2 つのスレッドプール・メモリの予算（`kura_engine::budget::MemoryBudget`）を持つ。
- **エンジンの部品**（M11）：開いているライブラリごとに `edit::EngineServices` を 1 つ持つ（`LibrarySession::engine`）。中身は実行の場（`OnceLock`）とコーデックの組（固定の段 → Platform → ffmpeg）で、どちらも最初に使うとき（解析・エンジンのサムネイルのジョブ、試聴の PCM・アニメの帯の `spawn_blocking`）に作り、ライブラリを開くだけでは作らない（NFR-01 の起動の道に載せない）。作る口（`edit::EngineFactory`）はアプリが `Services { media, engine, upgrade }` で `LibrarySession::open`・`create` に渡す（src-tauri の `MacEngineFactory` と kura-devtools の同じもの：予算は `kura_mac::physical_memory`、コーデックの組は `kura_mac::full_codec_set(&kura_mac::pinned_options(), staging/engine)`）。ライブラリを切り替えると別物になり（ffmpeg の一時ファイルはそのライブラリの `staging/engine`。開くときの掃除で消え、閉じるときに空なら消す）、外部ツールの場所を変えると（`tools_set_path`）コーデックの組だけを次に使うときに作り直す（ffmpeg を探し直す。実行の場は作り直さず、予算を 2 つにしない。ノードのキャッシュは作ったエンジンに縛られるので、ライブラリを開いている間はエンジンを作り直さない）。プールの大きさの既定は `pool_sizes`（プレビュー max(1, ⌊コア/4⌋)、一括 max(1, コア − プレビュー)。16 コアで 4・12。スレッド名は `kura-edit-preview-N`・`kura-edit-bulk-N`）、予算の既定は `default_total(kura_mac::physical_memory())`（min(物理メモリ/4, 4 GiB)。分からなければ 2 GiB）。エンジンはスレッドプールを作らず、`Engine` には `preview`・`bulk` の閉包の中からだけ触れる（値はプール・スレッドの数によらない。NFR-16）。
- **予算の確保の口**（どれもプールの外で呼ぶ。待つことのある `admit_bulk` と描く前の `admit_preview` は、プールの中から呼ぶと debug のビルドで止める。`open_cache` は待たず、確かめていない）：一括は `admit_bulk`（見積もって全体を超えれば何も確保せずに Limit、収まれば確保できるまで待つ。中止できる。エディタの取り置きとキャッシュの確保のもとで通りえない一括は駐車して、後ろの収まる一括を塞がない）で確保し、返したものを `bulk` で描き・書き終えるまで持つ。エディタは開くときに `open_cache`（キャッシュの上限の分を `CacheLease` で確保。デコードした元の値は `NodeCache::register_external` で数え、替えるときは `unregister_external` で外す）、描くたびに `admit_preview`（待たない。足りなければキャッシュの固定していないものを追い出し、それでも足りなければ Limit。Limit のときはキャッシュの上限と確保を戻す）、描いたあとに `CacheLease::settle`（戻した確保を、手の合間も持ち続ける対話として予算に申告する。駐車の条件に入る）。見積もりの並列の数は、描くプールのスレッドの数。エディタを開いている間の取り置き（`MemoryBudget::set_reserved`。既定は `default_reserved`＝min(1 GiB, 予算/2)）は、M12 のエディタ（`edit::editor`）が開く・閉じるときに置く・外す。エディタを開くときの元の読みも、読む段の見積もりを対話で待たずに確保する（足りなければ `Busy`・`TooLarge`）。編集の値とキャッシュは NFR-17 の予算で数え、NFR-07 には数えない（エディタを閉じたら捨てる）。
- **表示の経路**（段 10。docs/editing.md §12.8）：エディタは 1 手ごとに `Engine::render_view` を呼ぶ。前回の表示（`View`）から変わりうる範囲を推論し（`delta`）、表示する範囲（ビューポート）を、前回の表示の値に変わりうるタイルだけを描き直して継ぎはぎし（`render_area`）、変わったタイルの一覧を返す（`refine`）。値は表示する範囲のタイルで `render` とビット単位で同じで、配信にだけ使う（保存・一括・照合は `render`・`render_cached`）。配信に要るもの（形式・パレット・メタデータ・フレームの表示時間と繰り返し）は、表示の値（`PartialValue`）の読むだけの口で取る（音声は `exact()`）。M12 のフロントはビューポートを渡し、変わったタイルだけを kura:// で取り直す。
- **保存と版**（M12 の段 2。正本は docs/editing.md §12.12・§14、表は docs/data-model.md §4「保存と版（M12）」）：kura-core の `edit::save`（保存のジョブ `EditHandler`・積む口 `start_save`。上書き・別名で保存・版に戻す（`save/revert.rs`）。§5）、`edit::store`（文書を内容アドレスの部品 `edit_objects`・`edit_edges` で置く・読む）、`edit::versions`（版の行・入力・不変条件 `check_invariants`）、`edit::anchors`（アンカーの行）、`edit::drafts`（下書き：頭の文書と土台をアイテムごとに 1 つ）、`edit::gc`（M12 の段 3：GC のジョブ `GcHandler`・時計 `GcClock`・候補 `due`・文書の部品の片付け `sweep_parts`。照合は `save::verify_version`。§5）。台帳の予告と照合は `library::ledger`、重複の判定は `import::store::find_owner`。エディタのセッションは次の項目。
- **エディタのセッション**（M12 の段 4。正本は docs/editing.md §12.12・§12.13）：kura-core の `edit::editor`（`open`・`step`・`view`・`sample`・`save`・`close`・`cancel_open`・`discard_draft`・`version_list`、配信の `tile::serve`）。開いているライブラリに 1 つで `EngineServices` が持ち（`current_editor`・`editor_for`・`close_editor`）、kura:// の `/edit` もそこから引く。中身は `EditSession`・ノードのキャッシュと確保（`CacheLease`）・入力・版ごとの計画の LRU・前回の表示・表示した今と直前の表示（配信用）・下書きのスレッド（`kura-edit-draft`）。IPC（§3 の `edit_*`）は src-tauri の `commands/edit.rs`（DTO もそこ）で、どれも `spawn_blocking`（ジョブにしない。保存だけが保存のジョブを積む）。閉じるのは `edit_close`・`edit_cancel_open`（開く途中。`editor::cancel_open`）・`LibrarySession::close`（ライブラリを閉じる・切り替える・終了）・`EngineServices` の drop で、どれも同じ（中止 → キャッシュを空に → 確保を落とす → 取り置きを 0）。
- **ベンチ**：`kura-devtools bench edit`（§13。NFR-11〜17・E30）は同じ `EngineRuntime` で、アプリと同じ順（プレビューのプールでセッションの手を当てて計画（写真は段の計画）を作る → プールの外で `admit_preview` → プレビューのプールで表示の経路（`render_view`）→ `settle`）に回す。NFR-16 の照合は、同じエディタの経路で等倍の全体を描いた（`render_cached`）ダイジェストで行う。見積もりの倍率が実装の変更で足りなくなるのは、`mem_smoke`（§13）が手元の /verify（と手で起こす全部の CI の macOS）で捕まえる。M12 のアプリの道（`edit::editor` の手と `/edit` のタイル、保存のジョブの全体）は `bench editor`・`bench save`（§13。M12 の段 6）が、アプリと同じ部品（`LibrarySession`・取り込みと保存のジョブ）で測る。音声のエディタの手（M13）は、`bench edit` の NFR-11 の音声のエディタのケース（取り込みのジョブで入れて `editor::step`）と `mem_smoke` の `audio-editor-60min` が測る（`bench editor` は画像だけ）。
- **CI**（`.github/workflows/ci.yml`。ADR-142・ADR-209）：push・PR では ubuntu の 1 本で最低限だけ回す（整形、ゴールデンの追記だけの検査、エンジンの依存の SIMD の feature の検査、kura-engine・kura-core・vorbis-tables の clippy、ターゲットをまたいで同じ値になるはずのゴールデン `golden`・`codec_golden`・`analysis_golden`・`model_golden`・`replay`）。同じブランチの古い実行は取り消す。全部のテスト（ubuntu の kura-engine・kura-core・vorbis-tables と、macOS の kura-mac・kura-devtools を含む 5 つ。ffmpeg の実物のテストつき）は手で起こすときだけ（`workflow_dispatch`。Actions の「Run workflow」か `gh workflow run ci.yml --ref <ブランチ>`）。Linux・macOS とも、同じ分け方の 4 つの段に分けて並べて回す（ADR-212・ADR-214：kura-engine の suite の重いモジュール（workflow の env の `SUITE_HEAVY`）、suite の残り（同じものを `--skip`。漏れも重なりもない）、kura-core（macOS は kura-devtools も）、残り（macOS は kura-mac・vorbis-tables・kura-engine の lib と suite でない結合テスト・clippy、Linux は整形・clippy・2 つの検査・vorbis-tables・kura-engine の lib と suite でない結合テスト・doctest））。ほかのテストは手元の /verify が回す。macOS の振る舞いを前提にするテストは、Mac のテストを変えずに CI の Linux の段で `--skip` で外す（ADR-211。kura-core には `cfg(target_os)` を書かない）。
- **テストのバイナリ**（ADR-209）：kura-engine の結合テストは `tests/suite.rs` の 1 つのバイナリにまとめる（ファイルは `tests/` のまま `pub mod` で並べる。`autotests = false`）。別にするのは CI のゴールデン 5 本と、`#[global_allocator]` で確保を数える `model_json_heap`・`stream_held`（`Cargo.toml` の `[[test]]`）。1 つのファイルだけ回すのは `cargo test -p kura-engine --test suite <ファイル名>::`。dev（test）のビルドは `split-debuginfo = "off"`・行番号だけのデバッグ情報（ワークスペースの `Cargo.toml`）。
- 実装の進み具合は docs/roadmap.md の M10 を見る。実測は §13 に足す。
