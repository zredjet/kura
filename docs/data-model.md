# データモデル

ライブラリは 1 つのフォルダ（`<名前>.kuralib`）で完結します。DB は SQLite 1 ファイル。
この文書のスキーマが正本です。変更は `.claude/skills/add-migration` の手順で行い、ここも更新します。

## 1. ライブラリのフォルダ構成

```text
Kura Library.kuralib/
  library.sqlite            # DB（-wal, -shm も同居）
  library.lock              # ライブラリのロック（内容は空。開いている間 flock を持つ。2 つ目のアプリは開けない。M12。下の注）
  files/ab/cd/<blake3>.<ext>    # 実ファイル（内容アドレス。ハッシュ先頭 2 文字 / 次の 2 文字）。1 つに台帳 blobs の 1 行。アイテムの今の
                                #   ほか、M12 から編集したアイテムの元・猶予中のバージョン（置き換えから 7 日。段 3 の GC が消す）・アンカー
                                #   （再現を保証しないデコーダで読んだ元の読み取り結果。PNG・APNG・f32 の WAV）も置く
  thumbs/ab/<blake3>_s.{jpg,png}  # サムネイル 長辺 512px（グリッド用）。透明のないものは JPEG、透明のあるものは PNG（M11）
  thumbs/ab/<blake3>_l.{jpg,png}  # サムネイル 長辺 1600px（インスペクタ・プレビュー用）
  art/ab/<blake3>.jpg           # 音楽のジャケット画像
  proxies/ab/<blake3>.mp4       # 再生用プロキシ（WKWebView で再生できない形式だけ）
  peaks/ab/<blake3>.peaks       # 音声の波形のレベル（kura-peaks バージョン 1。解析のジョブが staging/peaks-<blake3>.part に書いてから改名する。M11）
  anim/ab/<blake3>-1.png        # アニメのストリップ（見たときにその場で作る。末尾はストリップの並べ方のバージョン ANIM_V。tEXt `kura-anim` にストリップの情報と作った元のキー。
                                #   staging/anim-<pid>-<連番>.png.part に書いてから改名する。M11）
  staging/                      # 取り込み・ダウンロード・キャプチャの一時フォルダ。M11 から、波形のレベル・アニメのストリップの書きかけと、
                                #   エンジンの ffmpeg の段の一時ファイル（staging/engine/）も置く。M13 から、作業用の PCM
                                #   （staging/pcm/<元のハッシュ>-<キー>.wav。アンカーの形の f32 WAV。DB に置かず、閉じるときに消す）も置く。
                                #   M12 から、保存のジョブの書きかけ
                                #   （staging/edit-<job>-out.<ext>.part・staging/edit-<job>-anchor.<png|wav>.part。sync_all してから
                                #   files/ へ同じボリュームの中で改名する）も置く。M13 から、GC の照合の作り直しの書きかけ
                                #   （staging/gc-<job>-verify-<バージョンの id>.part。音声をストリーミングで書き、照合したら消す）も置く。開くときに消す
  archives/                     # yt-dlp / gallery-dl の download-archive
  logs/                         # ジョブのログ
  backups/library-YYYYMMDD-HHMMSS.sqlite  # DB のバックアップ（UTC。新しい 7 個。FR-SYS-03・ADR-121。マイグレーションの前のものも同じ名前。§5）
```

- `files/` のファイル名はハッシュなので、元のファイル名は DB（`original_name`）にだけ残る。
- `thumbs/`・`art/`・`proxies/`・`peaks/`・`anim/` は内容から作った派生のファイル（`Layout::derived_paths`：サムネイルは jpg・png の
  両方の名前、ジャケット、プロキシ、波形のレベル、今のバージョンのアニメのストリップ）。台帳の行を解放したとき（ゴミ箱を空にしたとき）に、実ファイルと
  一緒に消す。派生のファイルは整合性チェックの対象の外。
- サムネイルは 1 つの内容に 1 つの形式だけを置く（作り直して形式が変わったら、ほかの形式の古いファイルを消す）。書くたびに
  `items.thumb_rev` を 1 上げ、URL の `?r=` にする（作り直すと同じ名前のファイルを書き換えるため。docs/architecture.md §4）。
- `thumbs/`（`art/` を含む）・`peaks/`・`anim/` の大きさは、設定の容量にライブラリのファイルとは別の行で出す（ファイルを数える。
  ゴミ箱のアイテムも含む。`media::usage`）。
- 既定の場所は初回起動時にユーザーが選ぶ（候補：`~/Pictures/Kura Library.kuralib`）。外付けディスクも可。
- iCloud Drive など同期フォルダの中は非推奨（SQLite の WAL と相性が悪い）。選ばれたら警告する。
- マイグレーションを適用する前にも、いつもの名前でバックアップを作る（7 個の保持に乗る。§5）。
- **ライブラリのロック**（`library::LibraryLock`。M12、ADR-156 (6)・M11 の決定 22）：開くときは、何より先に（足りないフォルダを
  作り直す・DB を開く・適用する前のバックアップ・マイグレーション・staging の掃除・更新の通知より前に）`library.lock` を開き
  （なければ作り）、排他のロックを取る（std の `File::try_lock`。macOS・Linux とも `flock(LOCK_EX | LOCK_NB)`）。ほかのアプリ
  （Kura を 2 つ動かした・開発版と本番版・`kura-devtools`）が持っていれば `CoreError::LibraryInUse`（アプリの code も
  `LibraryInUse`）で拒否し、ライブラリには何もしない。新しいライブラリはルートのフォルダを作ってから取る。DB のファイル自体には
  掛けない（SQLite の fcntl のロックと干渉しうる）。flock は開いたファイルごとなので、同じプロセスでも別々に開けばぶつかる。
  閉じるとき（`LibrarySession::close` の最後の `Library::close`）は、DB を閉じてから明示的に放す（IPC が `Arc` で保持した
  ライブラリが残っても、開き直しが自分のロックと競合しない）。プロセスが落ちれば OS が放す。std はファイルを `O_CLOEXEC` で
  開くので、ジョブが起動する子プロセス（ffmpeg・SVG のワーカーなど）には継がれない。ロックファイルは消さない（消すと、消す前に
  開いた側と作り直した側が別々のファイルでロックを取れてしまう）。flock が使えないファイルシステム（ENOTSUP・ENOLCK など）
  では、警告をログに残してロックなしで開く（そのときは §5 の 3 の読み直しだけが守る）。
- **バックアップから戻す**（アプリには入れない。ADR-121）：Kura を終了し、`library.sqlite`・`library.sqlite-wal`・`library.sqlite-shm` を別の場所へ移してから、`backups/` の戻したいファイルを `library.sqlite` という名前でライブラリのフォルダへコピーして開く。バックアップより後に取り込んだファイルは `files/` に残り、開いたときの整合性チェックで「DB にないファイル」として数えられる（消えはしない）。

## 2. 共通方針

- 時刻：UTC の Unix ミリ秒（INTEGER）。
- 真偽値：INTEGER 0/1。
- 並び順：`pos REAL`（間に挿入できるように）。
- 論理削除：アイテムは `trashed_at` を立てる。ゴミ箱を空にしたときに行とファイルを消す。
- 接続時の PRAGMA：`journal_mode=WAL`、`synchronous=NORMAL`、`foreign_keys=ON`、`temp_store=MEMORY`、`mmap_size=268435456`、`cache_size=-65536`。
- 閉じるときは読み取りの接続を先に閉じ、書き込みの接続を最後にする（最後に閉じた接続が WAL を本体へ移して消す）。
- **CHECK の名前**（0007〜）：列の CHECK は `<表>_<列>`（`items_kind`）、表の制約は `<表>_<意味>`（`items_proxy_av`）。
  違反したときのエラーの文に名前が出る。値を足すときは作り直さずに
  `ALTER TABLE <表> DROP CONSTRAINT <名前>; ALTER TABLE <表> ADD CONSTRAINT <名前> CHECK (…);` で入れ替える
  （同梱の SQLite 3.53 以上。テスト `named_checks_can_be_widened_without_a_rebuild` がバージョンを監視する）。
- CHECK 付きの `ADD COLUMN` は全行を確認する（10 万件で約 150ms）。表を作り直すついでに足すか、CHECK なしにする。
- **ほかの表から外部キーで参照される表**（`items`・`blobs`・`folders`・`tags`・`units`・`playlists` など）を作り直すときは
  Rebuild で適用する（§5）。`INSERT OR REPLACE INTO items`（`REPLACE INTO items`）は使わない（REPLACE は行を消してから入れるので、
  子の行が CASCADE で消える）。
- **内容ごととアイテムごと**：内容（ファイルのバイト列）から決まるもの（台帳・事実・解析の結果）は `blobs.id` をキーにし、
  利用者がアイテムに決めたもの（素材の設定）は `items.id` をキーにする。内容に依る書き込み（解析・サムネイル・プロキシの結果）は
  `WHERE id = ? AND hash = ?` のようにハッシュを条件にする（読んだあとに内容が変わっていたら書かない）。M11 で解析
  （`analysis::store::write`）とサムネイル（`media::job` の結果の書き込み）に入れた。M12 でプロキシ（`playback::proxy` の判定と
  作った結果の書き込み）にも入れた。

## 3. スキーマ（`0001_init.sql` と、それ以降のマイグレーションを反映したもの）

| マイグレーション | 内容 |
|---|---|
| `0001_init` | 初期スキーマ |
| `0002_thumb_pending_index` | `idx_items_thumb_pending`（サムネイル未作成を新しい順に取り出す部分索引） |
| `0003_proxy_todo_index` | 画像の `proxy_state` を `not_needed` にし、`idx_items_proxy_unknown` / `idx_items_proxy_pending`（プロキシの判定・作成を待つものを新しい順に取り出す部分索引）を足す |
| `0004_playlist_generation` | `playlists.generated_at` / `sort_key` / `sort_desc`（スマートの並びを作った日時と、シャッフルしないときの並び順）と `playlist_state.item_id`（再開するアイテム）を足す |
| `0005_export_job` | `jobs.kind` に `export`（書き出し。FR-SYS-02）を足す。CHECK を変えるため `jobs` を作り直して内容を移す |
| `0006_unit_order_reverse` | `units.order_reverse`（並びを逆にする。ADR-130）を足す。今あるユニットは 0 |
| `0007_blobs_and_kinds`（Rebuild） | 実ファイルの台帳 `blobs` を items から作り、`items` を作り直す：`kind` に `font`・`model`、名前付きの CHECK、表の制約 `items_proxy_av`、`thumb_state` に `stale`、末尾に `analysis_state`（画像・音声は `pending`、ほかは `not_needed`）と `thumb_rev`。`items.hash` → `blobs.hash` の外部キーと台帳のトリガ `items_blob_bi`・`items_blob_bu`。索引 9 つと FTS のトリガを作り直し、`idx_items_thumb_stale`・`idx_items_analysis_pending` を足す。意味のない `proxy_state`（画像で pending など）は `not_needed` に正す |
| `0008_jobs_named_checks` | `jobs` を作り直し、`jobs_kind`（`analyze` を足す）・`jobs_state` に名前を付ける |
| `0009_analysis` | 内容ごとの事実 `media_facts`・解析の結果 `analysis_results`（どちらも `blob_id` がキーで、台帳の行を消すと CASCADE）と、アイテムごとの素材の設定 `asset_settings`（`item_id` がキーで CASCADE） |
| `0010_items_blob_id` | `items.blob_id`（台帳の行の ID のコピー。CHECK・外部キーなしの `ADD COLUMN`）を足して hash から埋め、`idx_items_blob` と、入れる・hash を変えるときに台帳から引いて入れる AFTER のトリガ `items_blob_id_ai`・`items_blob_id_au` を作る（M12。検索の事実の条件を整数のキーで引く。M11 の決定 17。10 万件で約 0.2 秒） |
| `0011_edit_versions` | 保存とバージョン（M12 の段 2。docs/editing.md §4.4・§9.4・§14）：文書の部品 `edit_objects`・`edit_edges`、バージョン `item_versions`、バージョンの入力 `item_version_inputs`、アンカー `edit_anchors`、来歴 `item_derivations`、下書き `edit_drafts`、台帳の予告 `ledger_pending` を足し、`jobs_kind` に `edit`・`gc` を足す（名前付きの CHECK の入れ替え）。新しい表だけなので Plain。バージョン 0（元）は最初の保存のときに足すので、既存のアイテムには行を足さない（10 万件でも表を作るだけ。合成 10 万件 `--history` で 1.18〜1.21 ms。`bench migrate --runs 3`、2026-10-24）。台帳を参照する列（`item_versions.file_blob_id`・`edit_anchors.blob_id`）は ON DELETE なし（`ledger::REFERRERS` に足した）、items を参照する列は CASCADE（来歴の元だけ SET NULL） |
| `0012_batch` | 一括加工の表と API（M14 段 3。docs/editing.md §4.3、ADR-190・192）：レシピ `edit_recipes`（文書は `edit_objects` の部品、結び付けは `recipe::bindings_json` の正規の JSON、並びは `pos`）と、一括の対象と結果 `batch_items`（1 件ずつのコミットと同じトランザクションで行を書く。一括のバージョンは `item_versions.job_id` を空にしてこの行の `version_id` で引く）を足し、`jobs_kind` に `batch` を足す（名前付きの CHECK の入れ替え）。新しい表だけなので Plain（合成 10 万件 `--history` で 0.67〜0.70 ms。`bench migrate --runs 3`、2026-11-19）。`batch_items.job_id` は外部キーにしない（`jobs` を参照される表にしない）。対象のアイテムを消すと行も消え（CASCADE）、バージョン・別名で作ったアイテムを消すと NULL（SET NULL） |
| `0013_item_sources` | N → 1 の来歴（M14 段 6。docs/editing.md §4.5・§14.2「N → 1」、ADR-197）：選んだ N 件から作ったスプライトシート（新しいアイテム。元はできたファイル）の元を、選んだ順に元のアイテム・読んだときのヘッドのバージョン・読んだ内容・並べたフレームの数で持つ `item_sources`（別名で保存の来歴 `item_derivations` は元 1 つなので別の表）。新しい表だけなので Plain（合成 10 万件 `--history` で 0.15〜0.18 ms。`bench migrate --runs 3`、2026-11-20）。作ったアイテムを消すと行も消え（CASCADE）、元のアイテムを消すと NULL（SET NULL） |
| `0014_credits` | ライセンスとクレジット（M15 段 1。§4「ライセンスとクレジット（M15）」、ADR-202・203）：ライセンスの表 `licenses`（既定の 13 行を入れる。`builtin` にキー、名前は大文字小文字を問わず一意、表記義務 `attribution`（required・optional・none）・商用・改変・継承のフラグ）と、アイテムごとのクレジット `item_credits`（ライセンス・作者・作品・出典・表記の文。何か入っているアイテムにだけ行がある）を足す。新しい表だけなので Plain（合成 10 万件 `--history` で 0.17〜0.18 ms。照合の差 0。`bench migrate --runs 3`、2026-11-21）。アイテムを消すとクレジットも消え（CASCADE）、自作のライセンスを消すと未設定に戻る（SET NULL） |
| `0015_projects` | プロジェクトと使った記録（M15 段 2。§4「プロジェクトと使った記録（M15）」、ADR-202・204）：登録したプロジェクト `projects`（名前・正規化した絶対パス（一意）・エンジン（godot・unity・folder）・持ち出しの既定 `settings`（段 3）・並び・見つからないフラグ `missing`・照合し終えた時刻）、再照合が見たファイル `project_files`（相対パス・大きさ・更新時刻・ハッシュ・一致したアイテムと何と一致したか）、持ち出した出力 `item_outputs`（段 3・5 が書く内容とアイテム）を足し、`jobs_kind` に `project`（再照合）を足す（名前付きの CHECK の入れ替え）。新しい表と CHECK の入れ替えだけなので Plain（合成 10 万件 `--history` で 0.83〜0.84 ms。jobs の CHECK の入れ替えが全行を確認する時間。照合の差 0。`bench migrate --runs 3`、2026-11-21）。プロジェクトを消すとファイルの行も消え（CASCADE）、アイテムを消すとファイルの行は残って未一致（SET NULL）、持ち出した出力は消える（CASCADE） |
| `0016_export_files` | Kura が書き出したファイルの記録（M15 段 3 の検証後の修正。§4「プロジェクトと使った記録（M15）」の「書き出したファイル」、ADR-205 (6)）：書いたファイルの絶対パス（書き出し先を正規化したフォルダ＋書いた名前）・アイテム・内容・大きさ・書いた直後の更新時刻・書いたジョブ `export_files`。書き出し先の同じ名前のファイルは、この記録どおりのままのものだけを置き換える。新しい表だけなので Plain（合成 10 万件 `--history` で 0.06〜0.07 ms。照合の差 0。`bench migrate --runs 3`、2026-11-21）。アイテムを消すと記録も消える（CASCADE） |
| `0017_retire_job` | 退役するリーダーの記録をアンカーへ移すジョブ（M16 段 5。§4「退役するリーダーの移し替え（M16）」、docs/editing.md §9.4、ADR-222）：`jobs_kind` に `retire` を足す（名前付きの CHECK の入れ替えだけ。表・列・索引は足さない。移したアンカーは `edit_anchors` の行で、キーの `options_digest` を別のドメインにする）。Plain（合成 10 万件 `--history` で 0.60〜0.61 ms。照合の差 0。`bench migrate --runs 3`、2026-11-23） |
| `0018_fixed_inputs` | 固定の素材（`InputRole::Fixed`）の参照保護（M20 段 7。docs/editing.md §20.7、ADR-260）：バージョンの入力 `item_version_inputs` に台帳 `blobs(id)` への外部キー `blob_id` と索引 `idx_item_version_inputs_blob` を足し（既存行はすべて `primary` のため NULL のまま、表の書き換えなし）、未保存の下書き `edit_draft_blobs`（`item_id` は `edit_drafts(item_id)` へ CASCADE、`blob_id` は ON DELETE なし）と保存ジョブ `edit_job_blobs`（`job_id` は外部キーなし、`blob_id` は ON DELETE なし）および各 `blob_id` 索引を足す。3 表すべてを `library::ledger::REFERRERS` へ登録。Plain（合成 10 万件 `--history` で **0.42〜0.43 ms**。照合の差 0。`bench migrate --runs 3`、2026-12-20） |
| `0019_ml_assets` | 機械学習で生成した固定素材の由来台帳 `edit_ml_assets` と構造指紋子表 `edit_ml_asset_keys`（M26 段 2。docs/editing.md §26.3、ADR-272）：`edit_ml_assets` は `blob_id`（`blobs(id)` への ON DELETE なし外部キー、`library::ledger::REFERRERS` 7 表目へ登録。異入力から同一マスク PNG が生成された場合に衝突しないよう `blob_id` は非一意）・`generator`・`params_json`・`input_digest`（32B）・`os_version`・`compute_device`・`created_at` と `UNIQUE(input_digest, generator, params_json)`・`idx_edit_ml_assets_blob` を持ち、同一 `input_digest` へ複数の構造指紋 `input_key`（別文書・別レイヤー）がキャッシュヒットしても互いに `stale` 化しないよう `edit_ml_asset_keys(asset_id REFERENCES edit_ml_assets(id) ON DELETE CASCADE, input_key BLOB(32), PRIMARY KEY(asset_id, input_key)) WITHOUT ROWID` と `idx_edit_ml_asset_keys_key(input_key, asset_id)` へ 1 対多分離する。新しい表だけなので Plain（表の書き換えなし。合成 10 万件 `--history` で **0.18〜0.20 ms**。照合の差 0・FK 違反 0・`fts`/`quick_check` ok。`bench migrate --runs 3`、2026-12-25） |
| `0020_project_sync_links` | プロジェクト同期所有権の永続リンク `project_sync_links`（M31a。§4「プロジェクトと使った記録（M15）」、ADR-284）：再照合で消える `project_files` やハッシュ一致のみとは分離し、Kura が書き出したファイル（`ownership = 'export'`）と利用者が明示採用したファイル（`ownership = 'adopted'`）を `(project_id, rel_path)` 一意で永続管理する。`expected_dest_hash`・`dest_ext`・`convert_settings_json`・`source_hash_at_sync`・`missing_since`（消失墓石。再出現で NULL 復帰）を持ち、`projects(id)` と `items(id)` へ `ON DELETE CASCADE`（`blobs` は直接参照しないため `ledger::REFERRERS` は 7 系統のまま）、索引は `idx_project_sync_links_project`・`idx_project_sync_links_item`。新しい表と索引だけなので Plain |
| `0021_perceptual_hashes` | 知覚ハッシュ類似画像検出 `blob_phashes`・`near_dup_dismissed` と `jobs_kind` CHECK 拡張（M30。ADR-285）：`blob_phashes`（`algo_ver`・`thumb_gen`・`dhash64`・`phash64`・`alpha_hash64`・`luma_var`・`flags`・`computed_at`）と `near_dup_dismissed`（`CHECK (blob_a < blob_b)`、`idx_near_dup_dismissed_b`）はいずれも `blobs(id) ON DELETE CASCADE` のため `ledger::REFERRERS` は 7 系統のまま。`jobs_kind` 名前付き CHECK 制約に `'phash'` を追加し 13 種に拡張（表作り直しなし、Plain） |
| `0022_project_sync_intents` | 所有済みプロジェクト同期リンクの原子的再同期インテント `project_sync_intents`（M31b。§4「プロジェクトと使った記録（M15）」、ADR-286）：一時ファイル作成前の `'staging'` 段階から `(project_id, rel_path)` 一意のインテント行（`link_id`・`expected_root`・`item_id`・`phase`［`staging`/`committing` CHECK］・`job_id`・`prev_expected_dest_hash`・`new_expected_dest_hash`・`new_source_hash`・ドット始まり一時ファイル名 `temp_name`・`created_at`）を `ON CONFLICT DO NOTHING` で永続化し、書込・`sync_all()` 後に `'committing'` へ遷移してから置換する。アプリ異常終了・強制終了後の起動時 `reconcile_sync_intents` で `expected_root == projects.root` 検証のうえ `.kura-sync-*.part` の片付けと rename 後／rename 前の安全なコミット／ロールバックを行う。`projects(id)`・`project_sync_links(id)`・`items(id)` へ `ON DELETE CASCADE`（`blobs` は直接参照しないため `ledger::REFERRERS` は 7 系統のまま）、索引は `idx_project_sync_intents_project`。新しい表と索引だけなので Plain |
| `0023_recipe_ml_inputs` | ML バッチレシピ拡張（`RECIPE_SCHEMA 2`）と行スコープ固定素材ピン（M32a。docs/editing.md §4.3・§26、ADR-287）：`edit_recipes` に NULL 許容の `ml_inputs TEXT` / `pre_steps TEXT` 列を追加し（既存行は NULL のまま）、`edit_job_blobs` に `row_ord INTEGER NOT NULL DEFAULT -1`（単発保存ジョブは既定 `-1`、一括加工ジョブは `batch_items.ord >= 0`）を加えて `PRIMARY KEY (job_id, row_ord, blob_id)` へ再構築（`idx_edit_job_blobs_blob` 再作成）。行 `k` のコミット時に行 `k+1` の実体化 ML ブロブピンを解放しない行スコープ所有権とし、`blobs` 台帳への参照表は `edit_job_blobs` のままのため `ledger::REFERRERS` は 7 系統で不変。被参照のない表のため Plain |

```sql
-- ===== 実ファイルの台帳（0007。files/ab/cd/<hash>.<ext> 1 つに 1 行）=====
CREATE TABLE blobs (
  id          INTEGER PRIMARY KEY,                  -- 事実・結果（と M12 のバージョン）が整数で参照する
  hash        BLOB    NOT NULL UNIQUE,              -- BLAKE3 32 バイト
  ext         TEXT    NOT NULL,                     -- files/ のファイルの拡張子（小文字）
  size_bytes  INTEGER NOT NULL CONSTRAINT blobs_size CHECK (size_bytes >= 0),
  created_at  INTEGER NOT NULL                      -- 台帳に載せた時刻（0007 では取り込んだ時刻）
);
CREATE INDEX idx_blobs_size ON blobs(size_bytes);   -- 容量（覆う索引）・重複の見込み（サイズで候補を絞る）

-- ===== アイテム（0007 で作り直した形）=====
CREATE TABLE items (
  id              INTEGER PRIMARY KEY,
  hash            BLOB    NOT NULL UNIQUE REFERENCES blobs(hash),  -- BLAKE3 32 バイト。台帳の行のコピー
  ext             TEXT    NOT NULL,                 -- 小文字。例 'jpg'（台帳の行のコピー）
  kind            TEXT    NOT NULL CONSTRAINT items_kind CHECK (kind IN ('image','video','audio','font','model')),
  mime            TEXT,
  size_bytes      INTEGER NOT NULL,                 -- 台帳の行のコピー
  width           INTEGER,
  height          INTEGER,
  duration_ms     INTEGER,                          -- 音楽・動画
  codec_info      TEXT,                             -- 要約 JSON（下の「codec_info の形」）
  title           TEXT    NOT NULL,                 -- 表示名（初期値は元ファイル名から拡張子を除いたもの）
  original_name   TEXT    NOT NULL,
  original_path   TEXT,                             -- 取り込み元（参考情報。アクセスはしない）
  source_url      TEXT,
  source_site     TEXT,                             -- 'local','youtube','pixiv','x','capture' など
  rating          INTEGER NOT NULL DEFAULT 0 CONSTRAINT items_rating CHECK (rating BETWEEN 0 AND 5),
  note            TEXT,
  captured_at     INTEGER,                          -- 撮影・投稿日時
  imported_at     INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL,
  trashed_at      INTEGER,
  play_count      INTEGER NOT NULL DEFAULT 0,
  last_played_at  INTEGER,
  thumb_state     TEXT    NOT NULL DEFAULT 'pending'
                  CONSTRAINT items_thumb_state CHECK (thumb_state IN ('pending','ready','stale','failed')),
                                                    -- stale：今の画像を出したまま作り直す（作り方が変わった。M11）
  proxy_state     TEXT    NOT NULL DEFAULT 'unknown'
                  CONSTRAINT items_proxy_state CHECK (proxy_state IN ('unknown','not_needed','pending','ready','failed')),
                                                    -- 判定前／元のまま再生できる（動画・音声以外は常にこれ）／作成待ち／作成済み／読めない・作れない（architecture §8.1）
  analysis_state  TEXT    NOT NULL DEFAULT 'pending'
                  CONSTRAINT items_analysis_state CHECK (analysis_state IN ('pending','ready','failed','not_needed')),
                                                    -- 解析の進み具合（M11）。解析するのは画像・音声だけ。動画・フォント・3D は not_needed
  thumb_rev       INTEGER NOT NULL DEFAULT 0,       -- サムネイルを作り直した回数（URL の ?r=。0 なら付けない。M11）
  blob_id         INTEGER,                          -- 台帳の行の ID（blobs.id）のコピー（0010。M12）。下のトリガが hash から引いて入れる。
                                                    -- CHECK・外部キーなし（正は hash の外部キー）。事実・解析の結果を整数のキーで引くのに使う
  -- プロキシを作るのは video・audio だけ（ADR-140）。ほかの種類は作成待ち・作成済み・失敗にならない（既定の unknown は許す）
  CONSTRAINT items_proxy_av CHECK (kind IN ('video','audio') OR proxy_state IN ('unknown','not_needed'))
);
CREATE INDEX idx_items_imported ON items(imported_at DESC, id DESC) WHERE trashed_at IS NULL;
CREATE INDEX idx_items_kind     ON items(kind, imported_at DESC) WHERE trashed_at IS NULL;
CREATE INDEX idx_items_rating   ON items(rating) WHERE trashed_at IS NULL;
CREATE INDEX idx_items_played   ON items(last_played_at);
CREATE INDEX idx_items_trashed  ON items(trashed_at) WHERE trashed_at IS NOT NULL;
CREATE INDEX idx_items_size     ON items(size_bytes);
CREATE INDEX idx_items_thumb_pending ON items(imported_at DESC, id DESC) WHERE thumb_state = 'pending'; -- 0002：サムネイルのジョブが新しい順に取り出す
CREATE INDEX idx_items_proxy_unknown ON items(imported_at DESC, id DESC) WHERE proxy_state = 'unknown'; -- 0003：プロキシのジョブが判定するもの
CREATE INDEX idx_items_proxy_pending ON items(imported_at DESC, id DESC) WHERE proxy_state = 'pending'; -- 0003：プロキシのジョブが作るもの
CREATE INDEX idx_items_thumb_stale   ON items(imported_at DESC, id DESC) WHERE thumb_state = 'stale';    -- 0007：pending がなくなったら作り直すもの
CREATE INDEX idx_items_analysis_pending ON items(imported_at DESC, id DESC) WHERE analysis_state = 'pending'; -- 0007：解析のジョブが新しい順に取り出す
CREATE INDEX idx_items_blob ON items(blob_id); -- 0010：事実の集合（台帳の行の ID）からアイテムを引く
-- プロキシのジョブの条件は `+kind IN ('video','audio')` と書く（`+` で kind の索引を使わせず、上の部分索引を新しい順に読む。
-- 素の `kind IN (…)` は TEMP B-TREE に退行する）

-- 台帳への自動の登録（0007）。items の (hash, ext, size_bytes) は台帳の行のコピー。入れる・変えるときに台帳になければ載せ、
-- あって拡張子かサイズが食い違えば 'items_blob_mismatch' で拒否する（外部キーは文の終わりに確認するので、BEFORE で先に載せる）。
-- 台帳の行を消すのは library::ledger::release だけ（どの表からも参照されない行だけ。参照されている行は外部キーで消せない）。
CREATE TRIGGER items_blob_bi BEFORE INSERT ON items BEGIN
  SELECT RAISE(ABORT, 'items_blob_mismatch: 台帳の拡張子・サイズと食い違います')
   WHERE EXISTS (SELECT 1 FROM blobs WHERE hash = new.hash AND (ext <> new.ext OR size_bytes <> new.size_bytes));
  INSERT INTO blobs (hash, ext, size_bytes, created_at)
    SELECT new.hash, new.ext, new.size_bytes, new.imported_at WHERE NOT EXISTS (SELECT 1 FROM blobs WHERE hash = new.hash);
END;
-- items_blob_bu：BEFORE UPDATE OF hash, ext, size_bytes。同じ形で、作った時刻は new.updated_at
-- （M12 の保存はハッシュ・拡張子・サイズを 1 つの UPDATE で変える）

-- blob_id のコピー（0010）。BEFORE のトリガは NEW を書き換えられないので AFTER で入れる（台帳への登録は上の BEFORE が先に済ませる）。
-- ライターは blob_id を書かない。食い違いは設定の「いま確認する」（`library_check`）で直す（items の全件の走査なので起動ごとには走らせない）
CREATE TRIGGER items_blob_id_ai AFTER INSERT ON items BEGIN
  UPDATE items SET blob_id = (SELECT b.id FROM blobs b WHERE b.hash = new.hash) WHERE id = new.id;
END;
-- items_blob_id_au：AFTER UPDATE OF hash。同じ形

-- codec_info の形（JSON。`media::MediaInfo::codec_json`。どれもなければ NULL。リーダーは知らない欄を無視する）：
--   画像・動画・音楽：{"codec": 主なコーデック}（例 'h264'・'aac'・'jpeg'）。プロキシの判定後は {"codec", "video", "audio"}
--   フォント（M11）：{"codec": 形式（'ttf'・'otf'・'ttc'・'woff'・'woff2'）, "font": {"family", "style", "fullName",
--     "postscriptName", "glyphs"（文字数）, "faces"（ファイルの中の書体の数。コレクションは 2 以上）, "variable"}}
--     （取り込みの probe が kura-mac の CoreText で読む。読めなかったものはサムネイルのジョブが読み直す）
--   3D（M11）：{"codec": "glb", "model": {"vertices", "triangles", "meshes", "materials", "textures", "animations", "skins",
--     "nodes", "size"（範囲の max − min。[x, y, z]。メートル。数えられなければ null）, "generator", "extensionsRequired",
--     "unsupported"（描けない理由：必須の Draco・meshopt・未知の拡張の名前と 'skin'。空なら描ける）}}
--     （サムネイルのジョブが kura-engine の glb のリーダーで読む。docs/editing.md §9.10）
--   フォント・3D の幅・高さ・長さは空。サムネイルのジョブは codec_info が空のときだけ書く（`coalesce(codec_info, ?)`）

-- ===== 仮想フォルダ =====
CREATE TABLE folders (
  id          INTEGER PRIMARY KEY,
  parent_id   INTEGER REFERENCES folders(id) ON DELETE CASCADE,
  name        TEXT    NOT NULL,
  color       TEXT,                                 -- トークン名（'blue','violet','amber','teal'）
  pos         REAL    NOT NULL,
  created_at  INTEGER NOT NULL
);
-- ルート（parent_id IS NULL）でも名前の重複を防ぐため式インデックスにする
CREATE UNIQUE INDEX idx_folders_name ON folders(ifnull(parent_id, 0), name);

CREATE TABLE item_folders (
  folder_id   INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
  item_id     INTEGER NOT NULL REFERENCES items(id)   ON DELETE CASCADE,
  pos         REAL,
  PRIMARY KEY (folder_id, item_id)
) WITHOUT ROWID;
CREATE INDEX idx_item_folders_item ON item_folders(item_id);

-- ===== タグ =====
CREATE TABLE tags (
  id          INTEGER PRIMARY KEY,
  namespace   TEXT    NOT NULL DEFAULT '',          -- '作者','場所','投稿者' など。空は名前空間なし
  name        TEXT    NOT NULL,
  color       TEXT,
  created_at  INTEGER NOT NULL,
  UNIQUE (namespace, name)
);
CREATE TABLE tag_aliases (                          -- 別名 → 正式タグ
  alias       TEXT    PRIMARY KEY,
  tag_id      INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE
);
CREATE TABLE tag_parents (                          -- 子タグを付けると親タグも付いているとみなす
  child_id    INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
  parent_id   INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
  PRIMARY KEY (child_id, parent_id)
) WITHOUT ROWID;
CREATE TABLE item_tags (
  tag_id      INTEGER NOT NULL REFERENCES tags(id)  ON DELETE CASCADE,
  item_id     INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  source      TEXT    NOT NULL DEFAULT 'user' CHECK (source IN ('user','import','download','capture')),
  PRIMARY KEY (tag_id, item_id)
) WITHOUT ROWID;
CREATE INDEX idx_item_tags_item ON item_tags(item_id);

-- ===== ユニット（管理単位）=====
CREATE TABLE units (
  id                 INTEGER PRIMARY KEY,
  kind               TEXT    NOT NULL CHECK (kind IN ('set','folder')),
  name               TEXT    NOT NULL,
  cover_item_id      INTEGER REFERENCES items(id) ON DELETE SET NULL,
  order_mode         TEXT    NOT NULL CHECK (order_mode IN ('manual','name','imported','captured','duration')),
  order_reverse      INTEGER NOT NULL DEFAULT 0 CHECK (order_reverse IN (0, 1)),  -- 0006：1 なら並び全体を逆にする（ADR-130）
  inner_shuffle      INTEGER NOT NULL DEFAULT 0,
  image_duration_ms  INTEGER,
  rating             INTEGER NOT NULL DEFAULT 0 CHECK (rating BETWEEN 0 AND 5),
  note               TEXT,
  origin             TEXT    NOT NULL DEFAULT 'user' CHECK (origin IN ('user','import','download')),
  source_url         TEXT,
  created_at         INTEGER NOT NULL,
  updated_at         INTEGER NOT NULL,
  play_count         INTEGER NOT NULL DEFAULT 0,
  last_played_at     INTEGER
);
CREATE INDEX idx_units_name ON units(name);

CREATE TABLE unit_items (                           -- kind = 'set' のメンバー
  unit_id     INTEGER NOT NULL REFERENCES units(id) ON DELETE CASCADE,
  item_id     INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  pos         REAL    NOT NULL,
  PRIMARY KEY (unit_id, item_id)
) WITHOUT ROWID;
CREATE INDEX idx_unit_items_item ON unit_items(item_id);

CREATE TABLE unit_folders (                         -- kind = 'folder' の参照フォルダ
  unit_id     INTEGER NOT NULL REFERENCES units(id)   ON DELETE CASCADE,
  folder_id   INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
  recursive   INTEGER NOT NULL DEFAULT 1,
  pos         REAL    NOT NULL,
  PRIMARY KEY (unit_id, folder_id)
) WITHOUT ROWID;

CREATE TABLE unit_tags (
  tag_id      INTEGER NOT NULL REFERENCES tags(id)  ON DELETE CASCADE,
  unit_id     INTEGER NOT NULL REFERENCES units(id) ON DELETE CASCADE,
  PRIMARY KEY (tag_id, unit_id)
) WITHOUT ROWID;

-- ===== スマートフォルダ（保存した検索）=====
CREATE TABLE smart_folders (
  id          INTEGER PRIMARY KEY,
  name        TEXT    NOT NULL,
  query       TEXT    NOT NULL,                     -- 検索クエリ文字列（docs/search-query.md）
  sort        TEXT    NOT NULL DEFAULT 'imported_desc',
  pos         REAL    NOT NULL,
  created_at  INTEGER NOT NULL
);

-- ===== プレイリスト =====
CREATE TABLE playlists (
  id                   INTEGER PRIMARY KEY,
  name                 TEXT    NOT NULL,
  kind                 TEXT    NOT NULL CHECK (kind IN ('manual','smart')),
  granularity          TEXT    NOT NULL DEFAULT 'file' CHECK (granularity IN ('file','unit')),
  shuffle              INTEGER NOT NULL DEFAULT 0,
  shuffle_seed         INTEGER,
  seed_locked          INTEGER NOT NULL DEFAULT 0,
  regenerate_on_play   INTEGER NOT NULL DEFAULT 1,
  weight_by_rating     INTEGER NOT NULL DEFAULT 1,
  max_same_kind_run    INTEGER NOT NULL DEFAULT 2,
  dedup_items          INTEGER NOT NULL DEFAULT 1,
  image_duration_ms    INTEGER NOT NULL DEFAULT 8000,
  bgm_through_images   INTEGER NOT NULL DEFAULT 1,
  repeat_mode          TEXT    NOT NULL DEFAULT 'off' CHECK (repeat_mode IN ('off','all','one')),
  rule_json            TEXT,                        -- smart のみ。{"match":"all|any","clauses":["検索の文字列", …]}（ADR-78）
  limit_kind           TEXT    CHECK (limit_kind IN ('count','duration')),
  limit_value          INTEGER,
  unit_match           TEXT    NOT NULL DEFAULT 'any' CHECK (unit_match IN ('any','all','unit_only')),
  include_loose_items  INTEGER NOT NULL DEFAULT 0,
  pos                  REAL    NOT NULL,
  created_at           INTEGER NOT NULL,
  updated_at           INTEGER NOT NULL,
  generated_at         INTEGER,                     -- 0004：smart の並びを最後に作った日時（ADR-79）
  sort_key             TEXT    NOT NULL DEFAULT 'imported'   -- 0004：smart でシャッフルしないときの並び順
                       CHECK (sort_key IN ('imported','captured','name','rating','duration','size')),
  sort_desc            INTEGER NOT NULL DEFAULT 1   -- 0004：1 なら降順
);

CREATE TABLE playlist_entries (                    -- 手動のエントリと、smart が作った並び（ADR-79）
  id                 INTEGER PRIMARY KEY,
  playlist_id        INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
  pos                REAL    NOT NULL,
  entry_type         TEXT    NOT NULL CHECK (entry_type IN ('item','unit','folder')),
  item_id            INTEGER REFERENCES items(id)   ON DELETE CASCADE,
  unit_id            INTEGER REFERENCES units(id)   ON DELETE CASCADE,
  folder_id          INTEGER REFERENCES folders(id) ON DELETE CASCADE,
  recursive          INTEGER NOT NULL DEFAULT 1,     -- folder のときだけ意味を持つ
  image_duration_ms  INTEGER,
  start_ms           INTEGER,
  end_ms             INTEGER,
  CHECK (
    (entry_type = 'item'   AND item_id   IS NOT NULL AND unit_id IS NULL AND folder_id IS NULL) OR
    (entry_type = 'unit'   AND unit_id   IS NOT NULL AND item_id IS NULL AND folder_id IS NULL) OR
    (entry_type = 'folder' AND folder_id IS NOT NULL AND item_id IS NULL AND unit_id   IS NULL)
  )
);
CREATE INDEX idx_playlist_entries_pos ON playlist_entries(playlist_id, pos);

CREATE TABLE playlist_state (                       -- 再開用
  playlist_id   INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE,
  seed          INTEGER NOT NULL,
  slot_index    INTEGER NOT NULL,
  position_ms   INTEGER NOT NULL DEFAULT 0,
  updated_at    INTEGER NOT NULL,
  item_id       INTEGER                             -- 0004：その時のアイテム。スロットがずれていたらこのアイテムから（ADR-86）
);

CREATE TABLE play_events (                          -- 再生済みになったスロットごとに 1 行（playlists.md §6.4）
  id            INTEGER PRIMARY KEY,
  item_id       INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  unit_id       INTEGER REFERENCES units(id)     ON DELETE SET NULL,  -- ユニットとして再生したとき
  playlist_id   INTEGER REFERENCES playlists(id) ON DELETE SET NULL,  -- M6（選択から作ったキューでは NULL）
  played_at     INTEGER NOT NULL,
  played_ms     INTEGER NOT NULL,                   -- 実際に再生・表示した時間（シークで飛ばした部分は除く）
  completed     INTEGER NOT NULL                    -- 最後まで再生・表示したか
);
CREATE INDEX idx_play_events_item ON play_events(item_id, played_at DESC);

-- ===== ジョブ =====
CREATE TABLE jobs (                                -- 0008 で作り直した形
  id            INTEGER PRIMARY KEY,
  kind          TEXT    NOT NULL                    -- 0005：export、0008：analyze（M11 の解析）、0011：edit（M12 の保存）・gc（M12 の段 3）、0012：batch（M14 の一括）、0015：project（M15 のプロジェクトの再照合）、0017：retire（M16 段 5 の退役するリーダーの移し替え）、0021：phash（M30 の知覚ハッシュ計算）
                CONSTRAINT jobs_kind CHECK (kind IN ('import','thumbnail','proxy','download','capture','export','analyze','edit','gc','batch','project','retire','phash')),
  state         TEXT    NOT NULL
                CONSTRAINT jobs_state CHECK (state IN ('queued','running','paused','done','failed','canceled')),
  priority      INTEGER NOT NULL DEFAULT 0,
  input_json    TEXT    NOT NULL,
  progress      REAL,                               -- 0.0〜1.0
  message       TEXT,                               -- 画面に出す一行（例：'38 / 112 枚'）
  error_code    TEXT,
  log_path      TEXT,
  result_json   TEXT,
  created_at    INTEGER NOT NULL,
  started_at    INTEGER,
  finished_at   INTEGER
);
CREATE INDEX idx_jobs_queue ON jobs(state, priority DESC, created_at);

-- ===== ダウンロード元とアイテムの対応（M7。取得したファイルごとに 1 行。同じ投稿を取り直すと unit_id のユニットへ足す。ADR-96）=====
CREATE TABLE remote_sources (
  site          TEXT    NOT NULL,                   -- 'youtube','pixiv' など
  remote_id     TEXT    NOT NULL,                   -- 動画 ID・作品 ID
  item_id       INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  unit_id       INTEGER REFERENCES units(id) ON DELETE SET NULL,
  page_index    INTEGER,                            -- 複数ページ作品のページ番号
  fetched_at    INTEGER NOT NULL,
  PRIMARY KEY (site, remote_id, item_id)
) WITHOUT ROWID;
CREATE INDEX idx_remote_sources_item ON remote_sources(item_id);

-- ===== キャプチャのルール =====
CREATE TABLE capture_rules (
  id                INTEGER PRIMARY KEY,
  name              TEXT    NOT NULL,
  url_pattern       TEXT    NOT NULL,               -- '*' ワイルドカード
  mode              TEXT    NOT NULL CHECK (mode IN ('element','full_page','viewport')),
  target_selector   TEXT,                           -- mode = element のとき
  hide_selectors    TEXT,                           -- JSON 配列
  viewport_width    INTEGER NOT NULL DEFAULT 1200,
  scroll_times      INTEGER NOT NULL DEFAULT 0,
  wait_ms           INTEGER NOT NULL DEFAULT 1500,
  dest_folder_id    INTEGER REFERENCES folders(id) ON DELETE SET NULL,
  enabled           INTEGER NOT NULL DEFAULT 1,
  last_run_at       INTEGER,
  last_status       TEXT,                           -- 'ok' / 'failed'（M8）
  pos               REAL    NOT NULL
);

-- ===== 設定 =====
CREATE TABLE settings (
  key    TEXT PRIMARY KEY,
  value  TEXT NOT NULL                              -- JSON
);
-- キー：'playback.support' = プロキシの判定に使った再生可否の表の指紋（文字列。変われば判定をやり直す。M5）
--       'download.defaults' = ダウンロードの前回の選択（画質・音声のみ・保存先・自動タグ・再生リストをユニットに。M7、ADR-98）
--       'analysis.plan'     = 解析の計画の指紋（計画・投影・ドット絵の規則・読み取りの記録のバージョンと、種類ごとの解析 ID のバージョンと既定の
--                             引数の正規の形、形式ごとの扱い（読む以外のもの：formats = {"jpeg":"fromFormat","heic":"byHeader",
--                             "heif":"byHeader"}。決定 15）。起動のスレッドで比べ、解析のバージョン・計画が変わった種類と、扱いが変わった
--                             形式だけ pending に戻す。formats のない前の指紋は JPEG・HEIC・HEIF をすべて fromFormat と読む。M11）
--       'analysis.reproject'= 投影の作り直しのフラグ（true。'analysis.plan' の投影のバージョン・ドット絵の規則が変わったときに起動のスレッドが
--                             置き、解析のジョブが投影の古い事実の行を結果の表から作り直し終えたら消す。M11 の検証 D3）
--       'analysis.decoders' = 解析で読む形式（見出しで決める HEIC・HEIF を含む）ごとの、段の順のデコーダの識別子（解析のジョブが
--                             コーデックセットを作ったときに比べ、今の組にないデコーダで読んだものと、並びが変わった形式で失敗して
--                             いたもの・読まずに形式から書いたもの（decoder が NULL）を pending に戻す。M11）
--       'analysis.pinned'   = 固定の段のデコーダだけの 'analysis.decoders' と同じ形の指紋（CodecSet::pinned() から作る。起動の
--                             スレッドが比べ、違えば置き換えて解析のジョブを投入する（前の指紋がなければ、'analysis.decoders' が
--                             あるときだけ投入する）。投入したジョブが 'analysis.decoders' を比べて読み直す。固定の段のリーダーを替えた
--                             更新のあと、取り込みも保存もしなくても読み直すため。M16 段 5）
--       'edit.retired'      = 退役するリーダーの移し替えを終えた退役の識別子の一覧（["ogg-vorbis-symphonia-dec/3", …]。移し替えの
--                             ジョブが終わったとき（移せないもの・1 件の失敗が残っても）に置く。ジョブが失敗・中止したら置かない。
--                             開いたときに今の退役の識別子の一覧と違えばジョブを投入する（一覧が空なら投入せず、フラグも変えない。M16 段 10
--                             で symphonia を外したあとの固定のセット）。バージョンの入力がひとつもないライブラリは投入せずに置く。kura-devtools の
--                             `retired --again` が消す。M16 段 5）
--       'analysis.retry'    = 一度きりの解き直しのフラグ（{"v":1}。M13 段 2。起動のスレッドの sync_plan が、置いたバージョンより新しいバージョンの
--                             UPDATE を一度だけ適用する。v1 は前のバージョンで too_large になった音声を pending に戻す。事実の表の全件の
--                             走査はバージョンが上がったときだけ）
--       'analysis.inflight' = 解析のジョブが OS のデコーダ（Platform の段）を通りうる形式を読んでいるアイテム（{"id","hash"}。
--                             1 件ずつ解くので 1 件だけ。コーデックセットにその形式の Platform のデコーダがあれば、どの段が読むかに
--                             よらず読む前（HEIC・HEIF の見出しを読む前も）にコミットし、書いたら・落ちずに失敗したら消す。アプリの
--                             組では HEIC・HEIF・AVIF・TIFF・BMP と、固定の段が先に読む PSD・WAV・AIFF・Ogg・Opus・m4a・AAC。
--                             PNG・GIF・WebP・aseprite・SVG・MP3・FLAC には付けない。
--                             解析のジョブが次に動いたときに残っていれば、そのアイテムを failed（crashed）にする。M11）
--       'thumbs.plan'       = サムネイルの経路の指紋（{"v":1,"formats":{形式の表の ID: 作り方の名前}}。作り方の名前は
--                             'engine-thumbs/1'・'imageio-alpha/1'・'imageio/1'（jpeg）・'video/1'・'audio/1'・'coretext/1'・
--                             'model-kura-render/1'。開くたびに比べ、変わった形式の ready を stale に、failed を pending に戻す。
--                             指紋のないライブラリ（M10 まで）は「画像はすべて ImageIO の JPEG、フォント・3D は作らない」と比べる。M11）
--       'thumbs.inflight'   = サムネイルを作っている途中のアイテム（{"solo": 1 件だけか, "ids": [ID…]}。まとめて作る 64 件か、
--                             疑わしいものの 1 件。作る前にコミットし、結果を書くトランザクションで消す。並べて作るので、まとめての
--                             フラグではどれで落ちたかは分からない。M11）
--       'thumbs.suspects'   = 前回まとめて作っている途中で終わったときのアイテム（[ID…]）。次に開いたときに 'thumbs.inflight' から
--                             移し、サムネイルのジョブが先に 1 件ずつ作る。1 件だけのフラグが残っていれば、そのアイテムで落ちたとみなし、
--                             pending は failed に、stale は ready（前の画像のまま）に戻す（同じファイルで落ちるのは多くても 2 回。M11）
--       'probe.inflight'    = 取り込み・ダウンロード・キャプチャがメディア情報（OS のデコーダ）を読んでいる途中のファイル
--                             （[{"job": ジョブ ID, "solo": 1 件だけか, "paths": [取り込み元のパス…]}]。ジョブごと。バッチの前に
--                             コミットし、結果を書くトランザクションで消す。M11 の検証 S2）
--       'probe.suspects'    = 前回まとめて読んでいる途中で終わったときのファイル（[取り込み元のパス…]。4,096 件まで）。次に開いた
--                             ときに 'probe.inflight' から移し、次の取り込みなどで 1 件ずつ・1 件だけのフラグで読む。入れたら外す
--       'probe.crashed'     = 前回 1 件だけで読んでいる途中で終わったファイル（[取り込み元のパス…]。4,096 件まで）。もう読まずに
--                             入れ、そのアイテムのサムネイルを failed にする（pending のときだけ）。入れたら外す
--       'gc.parts'          = 文書の部品が孤立したかもしれないフラグ（true。下書きを置き換えた・捨てた、上書き・別名の保存のジョブが
--                             バージョンを足さずに終わった（待ち・一時停止のまま中止されたときも）、バージョン 0 に戻した保存が空の文書の下書きを
--                             消したときに置く。あれば削除待ちのバージョンがなくても GC を投入し、GC が部品を片付けたトランザクションで、
--                             終わっていない保存のジョブも 7 日以内に失敗・中止した保存のジョブもなければ消す。M12 の段 3。
--                             §4「保存とバージョン（M12）」）
--       'project.dragout'   = 持ち出し先のプロジェクト（ドラッグアウトの名前と形式に使うプロジェクトの ID。そのプロジェクトの登録を
--                             外すと同じトランザクションで消す（ID は使い回されうる）。M15 段 5。§4「プロジェクトと使った記録
--                             （M15）」、ADR-207）

-- ===== 内容ごとの事実（0009。検索と表示の列。台帳の 1 行に 1 行。解析の結果から純粋な関数で作る）=====
CREATE TABLE media_facts (
  blob_id          INTEGER PRIMARY KEY REFERENCES blobs(id) ON DELETE CASCADE,
  state            TEXT    NOT NULL CONSTRAINT media_facts_state CHECK (state IN ('ok','failed')),
  error_code       TEXT,                   -- failed：'unsupported'・'too_large'・'decode'・'crashed'（OS のデコーダを通りうる形式を読んでいる途中で終わった。固定の段が読んでいても）。一覧は analysis::store::error_code::ALL（bindings の ANALYSIS_ERROR_CODES）
  decoder          TEXT,                   -- 読んだデコーダの識別子。形式だけで決めたとき（JPEG と、アルファのない HEIC・HEIF）は NULL
  reproducible     INTEGER,                -- 0/1
  value_digest     BLOB,                   -- 読んだ値のダイジェスト（32 バイト）
  env              TEXT,                   -- 再現を保証しないデコーダの環境（OS のバージョンなど）
  facts_v          INTEGER NOT NULL,       -- 投影のバージョン（上がれば analysis_results から作り直す。読み直さない）
  alpha            INTEGER,                -- 画像：0 なし・1 二値（透明か不透明だけ）・2 半透明あり。NULL は計測していない
  colors           INTEGER,                -- 違う色の数 1〜257（257 は「257 色以上」。アルファ 0 の色も RGB が違えば別）
  visible_colors   INTEGER,                -- アルファ 0 の色を 1 つにまとめた数（1〜257。ドット絵の判定に使う）
  pixel_kx         INTEGER, pixel_ky INTEGER, pixel_lossless INTEGER,  -- 軸ごとの倍率 k と、可逆か（image.pixel_scale）
  pixel_art        INTEGER,                -- 自動の判定（0/1。pixel_rule のバージョンの規則で。材料が足りなければ NULL）
  pixel_rule       INTEGER,                -- ドット絵の判定のバージョン（今は 1。上がれば読み直さずに作り直す）
  frame_count      INTEGER,                -- コマの数（1 枚の画像は 1。アニメの画像は 2 以上）
  -- JPEG は読まずに形式から書く（決定 5）：alpha 0・colors と visible_colors は NULL（計測しない）・pixel_art 0・
  -- frame_count 1（静止画として扱う）・decoder NULL。HEIC・HEIF は見出しでアルファを持つものだけを読んで解析し、ほか
  -- （と見出しを読めないもの）は JPEG と同じく形式から書く（決定 15。HEIC の連続した画像も先頭だけ）
  loudness         REAL,                   -- 音声：積分ラウドネス（LUFS）。計測できなければ NULL で loudness_reason
  loudness_reason  TEXT,
  loudness_range   REAL, true_peak REAL, sample_peak REAL,
  has_loop         INTEGER,                -- 0/1
  loop_start       INTEGER, loop_end INTEGER,  -- サンプル
  sample_rate      INTEGER, channels INTEGER,
  bits             INTEGER,                -- 非可逆の形式は NULL
  clip_runs        INTEGER,
  font_family      TEXT, glyph_count INTEGER, vertex_count INTEGER, triangle_count INTEGER,
                                           -- フォント・3D（M11 では items.codec_info に入れ、ここは使わない）
  analyzed_at      INTEGER NOT NULL
);
-- 部分索引の WHERE は検索の条件から導ける形にする（比較は IS NOT NULL を導くが、colors <= 16 は colors <= 256 を導かない）
CREATE INDEX idx_media_facts_alpha     ON media_facts(alpha) WHERE alpha IS NOT NULL;
CREATE INDEX idx_media_facts_colors    ON media_facts(colors) WHERE colors IS NOT NULL;
CREATE INDEX idx_media_facts_loudness  ON media_facts(loudness) WHERE loudness IS NOT NULL;
CREATE INDEX idx_media_facts_pixel_art ON media_facts(pixel_art) WHERE pixel_art = 1;
CREATE INDEX idx_media_facts_loop      ON media_facts(has_loop) WHERE has_loop = 1;

-- ===== 解析の結果（0009。正本。内容 × 解析 ID ごとに今のバージョン・正規の引数の 1 行）=====
CREATE TABLE analysis_results (
  id          INTEGER PRIMARY KEY,
  blob_id     INTEGER NOT NULL REFERENCES blobs(id) ON DELETE CASCADE,
  analysis    TEXT    NOT NULL,            -- 'image.alpha' など。'kura.read' は kura-core の読み取りの記録（値の種類・大きさ・長さ）
  version     INTEGER NOT NULL,
  params      TEXT    NOT NULL,            -- 正規の引数（正規の JSON）
  encoding    TEXT    NOT NULL CONSTRAINT analysis_results_encoding CHECK (encoding IN ('json','binary')),
  output      BLOB,                        -- 結果の正規の形。ファイルに置くもの（波形のレベルは peaks/）は NULL
  output_len  INTEGER NOT NULL,
  digest      BLOB    NOT NULL,            -- kura-analysis-v1
  created_at  INTEGER NOT NULL,
  UNIQUE (blob_id, analysis)
);

-- ===== 素材の設定（0009。利用者の決定。アイテムごと、変えたアイテムにだけ行がある）=====
-- 画像の欄は画像だけ、試聴のループ（loop_*）は音声だけに付ける（`asset::set_settings` がほかの種類の ID・欄をスキップする。M13）。
-- すべての欄が自動（NULL）に戻れば行を消す。
CREATE TABLE asset_settings (
  item_id      INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  pixel_art    INTEGER CONSTRAINT asset_settings_pixel_art CHECK (pixel_art IN (0, 1)),   -- NULL は自動
  pixel_scale  INTEGER CONSTRAINT asset_settings_pixel_scale CHECK (pixel_scale BETWEEN 1 AND 64),
  grid_json    TEXT,                       -- スプライトシートの格子（バージョン 1）：{"v":1,"cellW","cellH","offsetX","offsetY","gapX","gapY",
                                           -- "count"}（画素の整数。count は使うコマの数で、null はすべて。セルの切り方は
                                           -- sprite.split_grid と同じ）。未対応のバージョン・未知の欄・壊れたものは格子なしとして読む
  frame_ms     INTEGER CONSTRAINT asset_settings_frame_ms CHECK (frame_ms > 0),
  pivot_x      REAL, pivot_y REAL,
  loop_start   INTEGER, loop_end INTEGER,  -- 試聴のループ（フレームの半開区間。音声だけ。M13 段 7 の試聴のループのシートが書く）。
                                           -- ファイルは変えない。試聴と波形のループの区間に、長さに収まるときだけファイルの
                                           -- ループ点（media_facts.loop_*）より先に使う。書くときに kura.read の長さで
                                           -- 終わり ≤ 長さを確認する（分かるときだけ）。検索の `ループ` は見ない
  anim_tag     TEXT,                       -- aseprite の再生するタグ
  updated_at   INTEGER NOT NULL,
  CONSTRAINT asset_settings_loop CHECK (   -- NULL を含む比較は CHECK を通ってしまうので、片方だけ NULL を明示して拒否する
    (loop_start IS NULL AND loop_end IS NULL)
    OR (loop_start IS NOT NULL AND loop_end IS NOT NULL AND loop_start >= 0 AND loop_start < loop_end))
);
CREATE INDEX idx_asset_settings_pixel_art ON asset_settings(pixel_art) WHERE pixel_art IS NOT NULL;
CREATE INDEX idx_asset_settings_loop      ON asset_settings(item_id) WHERE loop_start IS NOT NULL;

-- ===== 文書の部品（0011。M12 の段 2。docs/editing.md §4.4 の doc・node・chunk。同じ内容の部品は 1 行）=====
CREATE TABLE edit_objects (
  id          INTEGER PRIMARY KEY,
  digest      BLOB    NOT NULL UNIQUE,               -- 部品のダイジェスト（ドメイン付き BLAKE3。本文から求め直して照合する）
  kind        TEXT    NOT NULL CONSTRAINT edit_objects_kind CHECK (kind IN ('doc','node','chunk')),
  body        BLOB    NOT NULL,                      -- 正規の JSON（UTF-8）。子は 16 進のダイジェストで書く
  created_at  INTEGER NOT NULL
);
CREATE TABLE edit_edges (                          -- 親の部品 → 子の部品（本文に書いた順。同じ子が 2 度出てもよい）
  parent_id   INTEGER NOT NULL REFERENCES edit_objects(id) ON DELETE CASCADE,
  ord         INTEGER NOT NULL CONSTRAINT edit_edges_ord CHECK (ord >= 0),
  child_id    INTEGER NOT NULL REFERENCES edit_objects(id),   -- 参照されている部品は消せない（片付けは段 3 の GC。親から順に消す）
  PRIMARY KEY (parent_id, ord)
) WITHOUT ROWID;
CREATE INDEX idx_edit_edges_child ON edit_edges(child_id);

-- ===== アンカー（0011。元のファイル × 読み方の設定ごとに 1 行。docs/editing.md §9.4）=====
CREATE TABLE edit_anchors (
  id              INTEGER PRIMARY KEY,
  source_hash     BLOB    NOT NULL,                  -- 元のファイルの内容
  options_digest  BLOB    NOT NULL,                  -- 読み方の設定（DecodeOptions の正規の JSON）のダイジェスト。移したアンカー
                                                     --（M16 段 5）は読み方の設定と記録の識別子の、別のドメインのダイジェスト
  options         TEXT    NOT NULL,
  decoded         TEXT    NOT NULL,                  -- 元を読んだ記録（DecodeStamp の正規の JSON）
  value_digest    BLOB    NOT NULL,
  blob_id         INTEGER NOT NULL REFERENCES blobs(id),       -- アンカーのファイル（ON DELETE なし。REFERRERS）
  created_at      INTEGER NOT NULL,
  UNIQUE (source_hash, options_digest)
);
CREATE INDEX idx_edit_anchors_blob ON edit_anchors(blob_id);

-- ===== バージョン（0011。アイテムごとに 0..n。バージョン 0＝元は最初の保存のときに足す。行がなければ「バージョン 0 は暗に今、ヘッドは 0」）=====
CREATE TABLE item_versions (
  id            INTEGER PRIMARY KEY,
  item_id       INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  version       INTEGER NOT NULL CONSTRAINT item_versions_version CHECK (version >= 0),
  kind          TEXT    NOT NULL CONSTRAINT item_versions_kind CHECK (kind IN ('original','edit','revert')),
  doc_id        INTEGER REFERENCES edit_objects(id),  -- 文書のルートの部品。バージョン 0 と、バージョン 0 に戻したバージョンは NULL（空の文書）
  base_version  INTEGER,                              -- 保存したときの土台のバージョン
  revert_to     INTEGER,                              -- 戻した先のバージョン（revert だけ）
  output_hash   BLOB    NOT NULL,                     -- 出力の内容（items.hash と同じ生の BLAKE3）
  ext           TEXT    NOT NULL,
  size_bytes    INTEGER NOT NULL CONSTRAINT item_versions_size CHECK (size_bytes >= 0),
  format        TEXT,
  value_digest  BLOB,                                 -- 描いた値のダイジェスト（作り直しの照合）
  width         INTEGER,
  height        INTEGER,
  duration_ms   INTEGER,
  record        TEXT    NOT NULL,                     -- VersionRecord（JSON。エンジンのバージョン・エンコーダ・読み取りの記録・メディア情報・警告・一括の出どころ `batch`（M14））
  file_blob_id  INTEGER REFERENCES blobs(id),         -- このバージョンが持つファイル（released なら NULL。ON DELETE なし。REFERRERS）
  file_state    TEXT    NOT NULL CONSTRAINT item_versions_file_state
                CHECK (file_state IN ('hold','waiting','kept','released')),
                -- hold：今か元（消さない）／waiting：ヘッドでなくなった（7 日と、置き換えより前のバックアップの条件で段 3 の GC が消す）／
                -- kept：GC の照合が合わず残す（もう GC の候補にならない）／released：もうファイルを持たない
  replaced_at   INTEGER,                              -- ヘッドでなくなった時刻（hold のときだけ NULL）
  job_id        INTEGER,                              -- ヘッドになった行を作った保存のジョブ（再開でバージョンを 2 つ足さない）
  created_at    INTEGER NOT NULL,
  UNIQUE (item_id, version),
  CONSTRAINT item_versions_original CHECK ((version = 0) = (kind = 'original')),
  CONSTRAINT item_versions_lineage CHECK (
       (kind = 'original' AND doc_id IS NULL AND base_version IS NULL AND revert_to IS NULL)
    OR (kind = 'edit'     AND doc_id IS NOT NULL AND base_version IS NOT NULL AND revert_to IS NULL)
    OR (kind = 'revert'   AND base_version IS NOT NULL AND revert_to IS NOT NULL AND revert_to < version)),
  CONSTRAINT item_versions_file     CHECK ((file_state = 'released') = (file_blob_id IS NULL)),
  CONSTRAINT item_versions_replaced CHECK ((file_state = 'hold') = (replaced_at IS NULL))
);
CREATE INDEX idx_item_versions_output    ON item_versions(output_hash);       -- 重複の判定（find_owner）
CREATE INDEX idx_item_versions_file_blob ON item_versions(file_blob_id);      -- 台帳の行が参照されているか（REFERRERS）
CREATE INDEX idx_item_versions_doc       ON item_versions(doc_id);
CREATE INDEX idx_item_versions_waiting   ON item_versions(replaced_at) WHERE file_state = 'waiting';   -- 段 3 の GC の候補
CREATE UNIQUE INDEX idx_item_versions_job ON item_versions(job_id) WHERE job_id IS NOT NULL;
-- 不変条件（`edit::versions::check_invariants`。§4「保存とバージョン（M12）」の「不変条件」に全部）：バージョンの行は 0 個か 2 個以上で 0..n に欠けなく並ぶ。
-- バージョン 0 とヘッドは hold（ほかのバージョンは hold でない）。ヘッドの output_hash・ext は items.hash・ext に等しい。hold・waiting・kept の file_blob_id が指す
-- 台帳の行の hash は output_hash と同じ。土台は 1 つ前のバージョン。edit は入力 0 を持ち、revert は戻した先と文書・値・入力の数が同じ

-- ===== バージョンの入力（0011、0018 で blob_id を追加。バージョンごとの入力の記録）=====
CREATE TABLE item_version_inputs (
  version_id    INTEGER NOT NULL REFERENCES item_versions(id) ON DELETE CASCADE,
  input         INTEGER NOT NULL CONSTRAINT item_version_inputs_input CHECK (input >= 0),
  role          TEXT    NOT NULL CONSTRAINT item_version_inputs_role CHECK (role IN ('primary','fixed','selection')),
  source_hash   BLOB    NOT NULL,
  value_digest  BLOB    NOT NULL,
  recorded      TEXT    NOT NULL,                    -- RecordedInput の正規の JSON
  anchor_id     INTEGER REFERENCES edit_anchors(id), -- 読んだアンカー（あれば）
  blob_id       INTEGER REFERENCES blobs(id),        -- 0018。固定素材（role = 'fixed'）が指す台帳の行（primary は NULL。ON DELETE なし。REFERRERS）
  PRIMARY KEY (version_id, input)
) WITHOUT ROWID;
CREATE INDEX idx_item_version_inputs_anchor ON item_version_inputs(anchor_id);
CREATE INDEX idx_item_version_inputs_blob   ON item_version_inputs(blob_id);   -- 0018。台帳の行が固定素材として参照されているか（REFERRERS）

-- ===== 来歴（0011。別名で保存したアイテムが、どのアイテムのどのバージョンから作られたか）=====
CREATE TABLE item_derivations (
  item_id         INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  source_item_id  INTEGER REFERENCES items(id) ON DELETE SET NULL,
  source_version  INTEGER NOT NULL,
  source_hash     BLOB    NOT NULL,
  created_at      INTEGER NOT NULL
);
CREATE INDEX idx_item_derivations_source ON item_derivations(source_item_id);

-- ===== N → 1 の来歴（0013。M14 段 6。選んだ N 件から作ったスプライトシートの元。§4「一括加工（M14）」）=====
CREATE TABLE item_sources (
  item_id         INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,     -- 作ったアイテム
  ord             INTEGER NOT NULL CONSTRAINT item_sources_ord CHECK (ord >= 0),  -- 選んだ順（シートの並び）
  source_item_id  INTEGER REFERENCES items(id) ON DELETE SET NULL,
  source_version  INTEGER NOT NULL,                    -- 読んだときのヘッドのバージョン
  source_hash     BLOB    NOT NULL,                    -- 読んだ内容（今）
  frames          INTEGER NOT NULL CONSTRAINT item_sources_frames CHECK (frames >= 1),  -- この元から並べたフレームの数
  created_at      INTEGER NOT NULL,
  PRIMARY KEY (item_id, ord)
) WITHOUT ROWID;
CREATE INDEX idx_item_sources_source ON item_sources(source_item_id);

-- ===== 下書き（0011。アイテムごとに保存していない文書 1 つ。docs/editing.md §12.12）=====
CREATE TABLE edit_drafts (
  item_id       INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  doc_id        INTEGER NOT NULL REFERENCES edit_objects(id),
  base_hash     BLOB    NOT NULL,                    -- 編集を始めたときの今
  base_version  INTEGER NOT NULL,
  after_job     INTEGER,                             -- 土台を待っている保存のジョブ（コミットすると土台がそのバージョンに付け替わる）
  updated_at    INTEGER NOT NULL
);
CREATE INDEX idx_edit_drafts_doc ON edit_drafts(doc_id);

-- ===== 下書きが参照する固定素材（0018。M20 段 7。未保存の下書きが指す固定素材ブロブを保護。REFERRERS）=====
CREATE TABLE edit_draft_blobs (
  item_id INTEGER NOT NULL REFERENCES edit_drafts(item_id) ON DELETE CASCADE,
  blob_id INTEGER NOT NULL REFERENCES blobs(id),     -- ON DELETE なし（REFERRERS）
  PRIMARY KEY (item_id, blob_id)
) WITHOUT ROWID;
CREATE INDEX idx_edit_draft_blobs_blob ON edit_draft_blobs(blob_id);

-- ===== 保存ジョブが参照する固定素材（0018／0023 拡張。M20 段 7・M32a。行スコープ row_ord：単発保存は -1、一括加工は batch_items.ord >= 0。REFERRERS）=====
CREATE TABLE edit_job_blobs (
  job_id  INTEGER NOT NULL,                          -- 保存／一括ジョブ（jobs を参照される表にしないため外部キーなし）
  row_ord INTEGER NOT NULL DEFAULT -1,               -- 0023：行スコープ所有権（行 k 解放時に行 k+1 を保護）
  blob_id INTEGER NOT NULL REFERENCES blobs(id),     -- ON DELETE なし（REFERRERS）
  PRIMARY KEY (job_id, row_ord, blob_id)
) WITHOUT ROWID;
CREATE INDEX idx_edit_job_blobs_blob ON edit_job_blobs(blob_id);

-- ===== 機械学習で生成した固定素材の由来台帳（0019。M26 段 2。docs/editing.md §26.3、ADR-272。REFERRERS 7 表目）=====
-- 異入力から同一マスク PNG（同一 blob_id）が生成されうるため blob_id は非一意とし、キャッシュ再利用キー (input_digest, generator, params_json) を UNIQUE とする。
CREATE TABLE edit_ml_assets (
  id             INTEGER PRIMARY KEY,
  blob_id        INTEGER NOT NULL REFERENCES blobs(id), -- ON DELETE なし（REFERRERS。選択状態・開中セッション含む常時 unreferenced == 0 保証）
  generator      TEXT    NOT NULL,                      -- 例 'vision.foreground/1', 'vision.person/1'（将来 'coreml.lama/1' 等）
  params_json    TEXT    NOT NULL,                      -- 正規 JSON（全画面 (0,0) は '{}'、配置レイヤーは '{"canvas":[bw,bh],"offset":[ox,oy]}'）
  input_digest   BLOB    NOT NULL,                      -- 計算入力画像の 32 バイト Value::digest
  os_version     TEXT    NOT NULL,                      -- 計算時の OS 版（監査・記録用。文書 JSON には一切含めない）
  compute_device TEXT    NOT NULL,                      -- 計算装置情報（同上）
  created_at     INTEGER NOT NULL,
  UNIQUE (input_digest, generator, params_json)
);
CREATE INDEX idx_edit_ml_assets_blob ON edit_ml_assets(blob_id); -- REFERRERS・由来逆引き・GC 回収

-- 同一 input_digest に複数の構造指紋 input_key（別レイヤー・別文書）が紐づく多対一を衝突なく保持する子表（O(1) ml_mask_stale 判定用）。
CREATE TABLE edit_ml_asset_keys (
  asset_id  INTEGER NOT NULL REFERENCES edit_ml_assets(id) ON DELETE CASCADE,
  input_key BLOB    NOT NULL,                           -- 計算入力ポートの構造指紋＋配置 32 バイト BLAKE3
  PRIMARY KEY (asset_id, input_key)
) WITHOUT ROWID;
CREATE INDEX idx_edit_ml_asset_keys_key ON edit_ml_asset_keys(input_key, asset_id); -- O(1) 鮮度照合（走査なし）

-- ===== 台帳の予告（0011。台帳にまだない内容を files/ に置く・台帳から外した内容を消す前に書く。§4「保存とバージョン（M12）」）=====
CREATE TABLE ledger_pending (                      -- 索引なし（実行中の保存・GC の範囲だけの小さな表。§4 の例外）
  id          INTEGER PRIMARY KEY,
  hash        BLOB    NOT NULL,
  ext         TEXT    NOT NULL,
  kind        TEXT    NOT NULL CONSTRAINT ledger_pending_kind CHECK (kind IN ('place','delete')),
  job_id      INTEGER,
  created_at  INTEGER NOT NULL
);

-- ===== レシピ（0012／0023 拡張。M14・M32a。docs/editing.md §4.3・§26。§4「一括加工（M14）」）=====
CREATE TABLE edit_recipes (
  id           INTEGER PRIMARY KEY,
  name         TEXT    NOT NULL,                     -- 1〜256 バイト・制御文字なし（recipe::check_text。前後の空白を除いて NFC）。重なってよい
  description  TEXT    NOT NULL DEFAULT '',          -- 4,096 バイトまで（改行・タブだけ可）
  kind         TEXT    NOT NULL CONSTRAINT edit_recipes_kind CHECK (kind IN ('each','merge')),
  doc_id       INTEGER NOT NULL REFERENCES edit_objects(id),   -- 文書のルートの部品（部品の片付けのルート）
  bindings     TEXT    NOT NULL DEFAULT '[]',        -- 結び付け（recipe::bindings_json の正規の JSON。64 個・64 KiB まで）
  ml_inputs    TEXT,                                 -- 0023：記号 ML 入力スロット（recipe::ml_inputs_json。NULL は拡張なし）
  pre_steps    TEXT,                                 -- 0023：事前解析ステップ（recipe::pre_steps_json。NULL は拡張なし）
  pos          REAL    NOT NULL,                     -- サイドバーの並び（プレイリストと同じ）
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
);
CREATE INDEX idx_edit_recipes_doc ON edit_recipes(doc_id);

-- ===== 一括の対象と結果（0012。M14。1 本の batch のジョブの 1 件ずつ。§4「一括加工（M14）」）=====
CREATE TABLE batch_items (
  job_id        INTEGER NOT NULL,                    -- 一括のジョブ（外部キーにしない。jobs を参照される表にしない）
  ord           INTEGER NOT NULL CONSTRAINT batch_items_ord CHECK (ord >= 0),   -- 選んだ順
  item_id       INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,       -- 消えたら行も消える（ADR-192 (4)）
  state         TEXT    NOT NULL DEFAULT 'pending' CONSTRAINT batch_items_state
                CHECK (state IN ('pending','saved','unchanged','existing','skipped','failed','canceled')),
  decoding      INTEGER NOT NULL DEFAULT 0 CONSTRAINT batch_items_decoding CHECK (decoding IN (0, 1)),  -- OS のデコーダで読んでいるフラグ
  base_hash     BLOB,                                -- 処理したときのヘッド（末尾に連結した土台）
  base_version  INTEGER,
  version_id    INTEGER REFERENCES item_versions(id) ON DELETE SET NULL,   -- 足したバージョン（一括のバージョンは item_versions.job_id が NULL）
  out_item_id   INTEGER REFERENCES items(id) ON DELETE SET NULL,          -- 別名・N → 1 で作ったアイテム（N → 1 は同じ内容の既存のアイテムも）
  code          TEXT,                                -- スキップした・失敗した理由（AppError の code）
  message       TEXT,
  finished_at   INTEGER,
  PRIMARY KEY (job_id, ord),
  UNIQUE (job_id, item_id),
  CONSTRAINT batch_items_finished CHECK ((state = 'pending') = (finished_at IS NULL))
) WITHOUT ROWID;
CREATE INDEX idx_batch_items_item     ON batch_items(item_id);
CREATE INDEX idx_batch_items_version  ON batch_items(version_id);
CREATE INDEX idx_batch_items_out_item ON batch_items(out_item_id);

-- ===== ライセンス（0014。M15 段 1。§4「ライセンスとクレジット（M15）」）=====
CREATE TABLE licenses (
  id           INTEGER PRIMARY KEY,
  builtin      TEXT,                                   -- 既定の行のキー（'cc-by-4.0' など。名前とフラグを変えられず消せない）。利用者の行は NULL
  name         TEXT    NOT NULL,                       -- 表示名。大文字小文字を問わず一意（idx_licenses_name）
  spdx         TEXT,                                   -- SPDX の識別子（'CC-BY-4.0'）
  url          TEXT,
  attribution  TEXT    NOT NULL CONSTRAINT licenses_attribution CHECK (attribution IN ('required','optional','none')),  -- 表記義務
  commercial   TEXT    NOT NULL CONSTRAINT licenses_commercial CHECK (commercial IN ('yes','no','unknown')),
  modify       TEXT    NOT NULL CONSTRAINT licenses_modify CHECK (modify IN ('yes','no','unknown')),
  share_alike  INTEGER NOT NULL DEFAULT 0 CONSTRAINT licenses_share_alike CHECK (share_alike IN (0, 1)),
  note         TEXT,
  pos          REAL    NOT NULL,                       -- 並び（§2。既定の行が 0〜12、利用者の行は最後に足す）
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_licenses_builtin ON licenses(builtin) WHERE builtin IS NOT NULL;
CREATE UNIQUE INDEX idx_licenses_name ON licenses(name COLLATE NOCASE);
-- 既定の行（pos の順）：cc0-1.0（CC0 1.0・不要）・cc-by-4.0・cc-by-3.0（CC BY・必要）・cc-by-sa-4.0・cc-by-sa-3.0（継承）・
-- cc-by-nc-4.0・cc-by-nc-sa-4.0（商用 no）・oga-by-3.0・ofl-1.1（SIL OFL 1.1。継承）・mit・apache-2.0（必要）・
-- public-domain（パブリックドメイン・不要）・own（自作・不要）

-- ===== アイテムのクレジット（0014。M15 段 1。何か 1 つでも入っているアイテムにだけ行がある）=====
CREATE TABLE item_credits (
  item_id     INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  license_id  INTEGER REFERENCES licenses(id) ON DELETE SET NULL,  -- NULL は未設定（自作のライセンスを消すと戻る）
  author      TEXT,                                    -- 作者
  work        TEXT,                                    -- 作品・素材集の名前
  url         TEXT,                                    -- 出典（NULL なら items.source_url）
  credit      TEXT,                                    -- 表記の文（NULL なら作者・作品・出典・ライセンスから組む）
  updated_at  INTEGER NOT NULL
);
CREATE INDEX idx_item_credits_license ON item_credits(license_id);

-- ===== プロジェクト（0015。M15 段 2。§4「プロジェクトと使った記録（M15）」）=====
CREATE TABLE projects (
  id          INTEGER PRIMARY KEY,
  name        TEXT    NOT NULL,                        -- 表示名（既定はフォルダの名前。NFC・200 文字まで）
  root        TEXT    NOT NULL,                        -- 正規化した絶対パス（一意。ほかのプロジェクトと重ならない）
  engine      TEXT    NOT NULL CONSTRAINT projects_engine CHECK (engine IN ('godot','unity','folder')),
  settings    TEXT    NOT NULL DEFAULT '{}',           -- 持ち出しの既定（`export::ExportPreset` の JSON：name・image・audio・manifest。'{}' はエンジンの既定。段 3）
  pos         REAL    NOT NULL,
  missing     INTEGER NOT NULL DEFAULT 0 CONSTRAINT projects_missing CHECK (missing IN (0, 1)),  -- 最後の照合でフォルダがなかった
  scanned_at  INTEGER,                                 -- 最後に照合し終えた時刻（この回のフラグ。前の回より必ず大きい）
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);
CREATE UNIQUE INDEX idx_projects_root ON projects(root);

-- ===== 再照合が見たファイル（0015。取り込める形式だけ。使った記録は item_id のある行）=====
CREATE TABLE project_files (
  project_id  INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  path        TEXT    NOT NULL,                        -- ルートからの相対パス（/ 区切り）
  size_bytes  INTEGER NOT NULL CONSTRAINT project_files_size CHECK (size_bytes >= 0),
  mtime_ns    INTEGER NOT NULL,                        -- 更新時刻（Unix ナノ秒。大きさと合わせてハッシュを使い直す）
  hash        BLOB    NOT NULL,
  item_id     INTEGER REFERENCES items(id) ON DELETE SET NULL,  -- 一致したアイテム（再照合で付け直す）
  matched     TEXT    CONSTRAINT project_files_matched CHECK (matched IN ('current','original','version','output')),
  seen_at     INTEGER NOT NULL,                        -- 最後に見た照合のフラグ（projects.scanned_at と同じ値）
  PRIMARY KEY (project_id, path)
) WITHOUT ROWID;
CREATE INDEX idx_project_files_item ON project_files(item_id);

-- ===== 持ち出した出力（0015。段 3 の書き出し・段 5 のドラッグアウトで形式を変えて作ったファイルの内容）=====
CREATE TABLE item_outputs (
  hash         BLOB    NOT NULL,
  item_id      INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  source_hash  BLOB    NOT NULL,                       -- 描いたときのアイテムの今
  ext          TEXT    NOT NULL,
  size_bytes   INTEGER NOT NULL CONSTRAINT item_outputs_size CHECK (size_bytes >= 0),
  created_at   INTEGER NOT NULL,
  PRIMARY KEY (hash, item_id)
) WITHOUT ROWID;
CREATE INDEX idx_item_outputs_item ON item_outputs(item_id);

-- ===== 書き出したファイル（0016。M15 段 3 の検証後の修正。置き換えてよいファイルの記録）=====
CREATE TABLE export_files (
  path        TEXT    NOT NULL PRIMARY KEY,              -- 書いたファイルの絶対パス（書き出し先を正規化したフォルダ＋書いた名前）
  item_id     INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  hash        BLOB    NOT NULL,                          -- 書いた内容
  size_bytes  INTEGER NOT NULL CONSTRAINT export_files_size CHECK (size_bytes >= 0),
  mtime_ns    INTEGER NOT NULL,                          -- 書いた直後の更新時刻
  job_id      INTEGER NOT NULL,                          -- 書いた書き出しのジョブ（同じ回に書いたものは置き換えない）
  written_at  INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX idx_export_files_item ON export_files(item_id);

-- ===== プロジェクト同期所有権リンク（0020。M31a。ADR-284）=====
CREATE TABLE project_sync_links (
  id                    INTEGER PRIMARY KEY,
  project_id            INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  rel_path              TEXT    NOT NULL,                -- プロジェクトルートからの正規化 POSIX 相対パス（/ 区切り）
  item_id               INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  ownership             TEXT    NOT NULL CONSTRAINT project_sync_links_ownership CHECK (ownership IN ('export', 'adopted')),
  expected_dest_hash    BLOB    NOT NULL,                -- 配置時の実ファイル BLAKE3 32 バイト
  dest_ext              TEXT    NOT NULL,                -- 出力ファイル拡張子（小文字）
  convert_settings_json TEXT,                            -- NULL=コピー、非NULL=変換設定 JSON（{"format":...,"options":...}）
  source_hash_at_sync   BLOB    NOT NULL,                -- 同期時点の items.hash（32 バイト）
  missing_since         INTEGER,                         -- 消失を初めて検知した Unix ms 墓石（再出現で NULL 復帰）
  created_at            INTEGER NOT NULL,
  updated_at            INTEGER NOT NULL,
  UNIQUE(project_id, rel_path)
);
CREATE INDEX idx_project_sync_links_project ON project_sync_links(project_id);
CREATE INDEX idx_project_sync_links_item ON project_sync_links(item_id);

-- ===== プロジェクト原子的再同期インテント（0022。M31b。ADR-286）=====
CREATE TABLE project_sync_intents (
  id                      INTEGER PRIMARY KEY,
  project_id              INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  link_id                 INTEGER NOT NULL REFERENCES project_sync_links(id) ON DELETE CASCADE,
  rel_path                TEXT    NOT NULL,              -- プロジェクトルートからの正規化 POSIX 相対パス
  expected_root           TEXT    NOT NULL,              -- インテント作成時点の projects.root（移動後の誤削除防止）
  item_id                 INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  phase                   TEXT    NOT NULL CONSTRAINT project_sync_intents_phase CHECK (phase IN ('staging', 'committing')),
  job_id                  INTEGER,                       -- 実行中ジョブ ID（外部キーなし）
  prev_expected_dest_hash BLOB    NOT NULL,              -- 置換前の expected_dest_hash（32 バイト）
  new_expected_dest_hash  BLOB,                          -- 'committing' 遷移後の期待出力ハッシュ（32 バイト）
  new_source_hash         BLOB,                          -- 'committing' 遷移後の再同期元 items.hash（32 バイト）
  temp_name               TEXT    NOT NULL,              -- 同一ディレクトリ内の .kura-sync-<token>.part（ファイル名のみ）
  created_at              INTEGER NOT NULL,
  CONSTRAINT project_sync_intents_committing_hashes CHECK (
    phase = 'staging' OR (new_expected_dest_hash IS NOT NULL AND new_source_hash IS NOT NULL)
  ),
  UNIQUE(project_id, rel_path)
);
CREATE INDEX idx_project_sync_intents_project ON project_sync_intents(project_id);

-- ===== 知覚ハッシュ・却下ペア（0021。M30。ADR-285）=====
CREATE TABLE blob_phashes (
  blob_id      INTEGER PRIMARY KEY REFERENCES blobs(id) ON DELETE CASCADE,
  algo_ver     INTEGER NOT NULL,
  thumb_gen    TEXT    NOT NULL,
  dhash64      INTEGER NOT NULL,
  phash64      INTEGER NOT NULL,
  alpha_hash64 INTEGER NOT NULL,
  luma_var     REAL    NOT NULL,
  flags        INTEGER NOT NULL,
  computed_at  INTEGER NOT NULL
);

CREATE TABLE near_dup_dismissed (
  blob_a       INTEGER NOT NULL REFERENCES blobs(id) ON DELETE CASCADE,
  blob_b       INTEGER NOT NULL REFERENCES blobs(id) ON DELETE CASCADE,
  dismissed_at INTEGER NOT NULL,
  PRIMARY KEY (blob_a, blob_b),
  CONSTRAINT near_dup_dismissed_order CHECK (blob_a < blob_b)
);
CREATE INDEX idx_near_dup_dismissed_b ON near_dup_dismissed(blob_b);

-- ===== 全文検索（外部コンテンツ FTS5、trigram）=====
CREATE VIRTUAL TABLE items_fts USING fts5(
  title, original_name, note, source_url,
  content = 'items', content_rowid = 'id',
  tokenize = 'trigram'
);
-- items の INSERT / UPDATE / DELETE に合わせて items_fts を更新するトリガー（items_fts_ai / _ad / _au）を同じマイグレーションで作る
-- （0007 で items を作り直したときに作り直した。items_fts は rowid = items.id を保ったのでそのまま）
```

## 4. クエリ方針

### タグの AND / OR / NOT

```sql
-- AND（タグ 3 つ）
SELECT item_id FROM item_tags WHERE tag_id IN (?1, ?2, ?3)
GROUP BY item_id HAVING COUNT(*) = 3;

-- NOT
... AND i.id NOT IN (SELECT item_id FROM item_tags WHERE tag_id IN (?))
```

- 親タグ：検索語のタグ ID を「そのタグ＋子孫タグ」の集合に展開してから使う。タグの親子関係はメモリ上にキャッシュし、変更時に作り直す。
- 別名：入力を `tag_aliases` で正式タグに置き換えてから使う。

### 仮想フォルダ（子孫を含む）

再帰 CTE で子孫フォルダ ID を求め、`item_folders` と結合する。フォルダ木全体は小さいのでメモリにキャッシュしてよい。

### 一覧の取得（ID 先取り）

1. `items_query_ids(query, sort)` で条件に合う ID と縦横比だけを並び順で返す（`tauri::ipc::Response` で生バイト。形式は `docs/architecture.md` §3）。縦横比は `width / height`、音楽と不明は 1.0。
2. フロントは見えている範囲の ID だけ `items_get(ids)` で詳細を取る（最大 200 件ずつ）。
   - M11：タイルの素材の表示（市松模様・ドット絵・アニメとループのフラグ）のため、`items i LEFT JOIN media_facts f ON f.blob_id = i.blob_id
     LEFT JOIN asset_settings s ON s.item_id = i.id WHERE i.id IN (…)` で引く（主キーだけを引き、200 件でも全件を走査しない。
     `summaries_join_facts_and_settings_without_scanning`。M11 は台帳を `blobs.hash` の UNIQUE で通っていたが、M12 の 0010 から
     `items.blob_id` で直に引く）。
     ドット絵の実効値は「設定 ?? 自動 ?? 偽」（素材の欄と同じ関数 `asset::effective_pixel_art`。表示のため、どちらもないものは偽）。
     検索は「設定 ?? 自動」で比べ、どちらもないものは `ドット絵:なし`・`ドット絵!=あり` に入れず、除外にだけ入れる（下の「事実で引く」、
     docs/search-query.md §4。`ドット絵:あり` の集合は表示の実効値が真のものと同じ）。アニメの実効値は「格子の設定 ?? 解析のコマが
     2 つ以上」（`asset::effective_animated`。タイルのフラグ）で、検索の `アニメ:あり` の集合と同じ（下の「事実で引く」）。ユニットの表紙も
     同じ形で 1 件引く。

### サイドバーの一覧（M3）

- すべて・最近の取り込み・未分類・タグなしは `idx_items_imported` の順に読み、未分類・タグなしは `NOT EXISTS (… item_folders / item_tags …)` で絞る（それぞれ `idx_item_folders_item`・`idx_item_tags_item` を引く）。
- フォルダは再帰 CTE で子孫フォルダを求め、`id IN (SELECT item_id FROM item_folders WHERE folder_id IN …)` で絞る。
- 「ユニットをまとめて表示」は、ゴミ箱以外の set ユニットの所属（`unit_items`）を一度読んで、Rust で最初に現れた位置にまとめる。
- フォルダの件数は `item_folders` を `item_id` 順に一度読み、祖先へ数え上げる（同じアイテムは 1 回）。
- プロジェクト（M15 段 6）はプロジェクトが主キーであるかを確認してから、`i.id IN (SELECT f.item_id FROM project_files f WHERE f.project_id = ? AND f.item_id IS NOT NULL)`（主キー `(project_id, path)` の前の方）で絞り、ゴミ箱は除く。サイドバーの件数（`projects` の一覧の `items`）も、一致したファイルのアイテムのうちゴミ箱にないものを数える（一覧と同じ数）。

### 全文検索

- 3 文字以上：`items_fts MATCH ?`（語は `"…"` で囲んだ句として渡す）。
- 1〜2 文字：`title` / `original_name` / `note` / `source_url` の `LIKE '%…%' ESCAPE '\'`（インデックスは効かないが、10 万件で 21ms）。

### 検索の条件（M4）

- 検索言語（docs/search-query.md）の AST を `items i` に対する WHERE に変換し、一覧の種類の条件に AND で重ねる。値はすべてバインド変数。
- タグの AND は `i.id IN (SELECT item_id FROM item_tags WHERE tag_id IN (…) INTERSECT …)`（主キー `(tag_id, item_id)` の範囲を交わらせる）。
- スマートフォルダは `smart_folders.query` に検索の文字列をそのまま保存し、開くたびに解析・変換する（相対の日付が今の時刻で解決されるように）。

### 台帳で数える（M11）

- 容量：`SELECT coalesce(sum(size_bytes), 0) FROM blobs`（覆う索引 `idx_blobs_size`）。ゴミ箱のものも含む。
- 取り込みの重複の見込み：`SELECT hash, ext FROM blobs WHERE size_bytes = ?`（`idx_blobs_size`）。重複の判定は M12 から
  `import::store::find_owner`（アイテムの今 → 元 → 過去のバージョン。下の「保存とバージョン（M12）」。M11 は items の `find_by_hash` だけ）。
- 整合性チェック：`files/` にあるはずのファイルは台帳の `(hash, ext)` から作る。どの表からも参照されない台帳の行も数える
  （`unreferencedBlobs`）。起動時と設定の「いま確認する」は同じ `library::check_integrity` で、いま確認するとき（`Full`）だけ
  `items.blob_id` が hash の台帳の行と食い違うアイテムを修正し（`repair_blob_ids`。M12）、GC が残したバージョン・7 日を過ぎた削除待ちのバージョンを
  数える（M12 の段 3。下の「保存とバージョン（M12）」の「整合性の数」）。
- ゴミ箱を空にする：items の行を消したのと同じトランザクションで、どの表からも参照されなくなった台帳の行を `ledger::release` で
  消す（事実・結果は CASCADE）。編集したアイテム（M12）は、バージョンの行が持つファイルとアンカーも解放し、文書の部品も片付ける。消しうる
  内容は先に 'delete' で予告してコミットし、コミットのあとで解放した内容の実ファイルと派生のファイルを消してから予告を消す（M12 の
  段 3。手順は下の「保存とバージョン（M12）」の「ゴミ箱を空にする処理」。落ちても開くときの予告の照合が片付ける）。
  取り込み（files/ に置く → DB に書く）とは `Library` の 1 つのロックで直列にする（置いたばかりの同じ内容を消さないように。
  ゴミ箱を空にする処理は書きの側 `Library::ingest_exclusive`、取り込みは読みの側 `ingest_guard`）。
- 「どの表からも参照されない」は、`blobs` を参照する CASCADE でない外部キーをすべて見る（`ledger::REFERRERS`：`items.hash`・
  `item_versions.file_blob_id`・`edit_anchors.blob_id`（M12）・`item_version_inputs.blob_id`・`edit_draft_blobs.blob_id`・
  `edit_job_blobs.blob_id`（M20 段 7、0018）・および `edit_ml_assets.blob_id`（M26 段 2、0019）。各 NOT EXISTS はそれぞれ `sqlite_autoindex_items_1`・
  `idx_item_versions_file_blob`・`idx_edit_anchors_blob`・`idx_item_version_inputs_blob`・`idx_edit_draft_blobs_blob`・
  `idx_edit_job_blobs_blob`・`idx_edit_ml_assets_blob` で引く。表を足すとテスト `release_sees_every_table_that_references_the_ledger` が落ちる。`edit_ml_assets` の参照切れ行は `Library` の RAII `BlobPin`（Pin-before-commit・ロック順 `ingest_* → BlobPin ロック → Db::write()`）で開中セッション保護しつつ、`Editor::close`・`empty_trash`（同一 `ingest_exclusive` 内で `ledger::release` より先に削除）・`JobKind::Gc`［`gc.rs::SHARED` 7 表目整合＋`gc.ml_assets` フラグ（`BlobPin` スキップ残存時は消さない）］が 2 相 `'delete'` 手順で解放し、子表 `edit_ml_asset_keys` は CASCADE で同時掃除される）。
- 取り込み・ダウンロード・キャプチャで置いたコピー（`files/<hash>.<取り込んだ拡張子>`）は、書き込みのトランザクションの中で台帳と
  比べ、台帳にその内容が同じ拡張子で載っているときだけ残す。違う拡張子のコピーと、持ち主（今・元・過去のバージョン）がいるのに台帳に
  行がない（消えた過去のバージョンと同じ内容の）コピーは消す（取り込みはコミットのあと、ダウンロード・キャプチャはトランザクションの
  中で）。持ち主がいなくても台帳に行がある内容（アンカーのファイルなど）は、台帳の拡張子で新しいアイテムを入れる（items の
  トリガ `items_blob_mismatch` が拡張子の食い違いを拒否するため）。

### 保存とバージョン（M12。`crates/kura-core/src/edit/`・`library/ledger.rs`・`import/store.rs`）

段 2 の A（重複の判定・台帳のゲート・予告と照合・文書の部品・ゴミ箱を空にする処理）、B（バージョンの読み書き・アンカー・保存のジョブの上書きと別名）、
C（バージョンに戻す・下書き・不変条件）と、段 3（GC・ゴミ箱を空にする処理の作り直し。`edit::gc`）で入れたもの。

- **重複の判定**（`import::store::find_owner`。取り込み・ダウンロード・キャプチャ）：今 → 元 → 過去のバージョンの順に、2 段の問い合わせで
  探す（どちらも索引。テスト `find_owner_looks_at_current_then_original_then_past_versions` の EXPLAIN）。

  ```sql
  SELECT id, ext, trashed_at IS NOT NULL FROM items WHERE hash = ?1;                     -- sqlite_autoindex_items_1
  SELECT v.item_id, i.ext, i.trashed_at IS NOT NULL, v.version
    FROM item_versions v JOIN items i ON i.id = v.item_id
   WHERE v.output_hash = ?1                                                              -- idx_item_versions_output
   ORDER BY v.version <> 0, v.item_id, v.version DESC LIMIT 1;
  ```

  持ち主が見つかれば（どの役割でも）そのアイテムの重複（所属・タグを追加し、ゴミ箱から戻す）。置いたコピーの扱いは上の「台帳で数える」。
- **台帳のゲート**：台帳にまだない内容を `files/` に置いて台帳に載せる処理（保存の「予告 → 配置 → コミット → 後始末」）と、台帳から外して
  ファイルを消す処理（ゴミ箱を空にする・GC）は、取り込みのロックの書き込みの側（`Library::ingest_exclusive`）を持つ。取り込み・
  ダウンロード・キャプチャは「置いてから DB に書く」まで読みの側を持つので、取り込みが「もう置いてある」と判断した同じ内容を、
  保存が台帳に載せる前に消すことがない。描く・エンコードする間は持たない。
- **予告と照合**（`ledger::announce`・`clear_announced`・`clear_pending`・`settle_pending`）：台帳にない内容を置く前に `ledger_pending` に
  `(hash, ext, 'place', job)` を書いてコミットし、'place' の予告は台帳に載せるトランザクションで、その 1 件が書いた予告だけを行の ID で
  消す（`DELETE FROM ledger_pending WHERE id = ?`。主キー。M14 段 3 までは `WHERE job_id = ?` でジョブの予告をまとめて消していたが、
  1 本のジョブで何件もコミットする一括で、前の 1 件が消せずに残した予告まで消して孤立したファイルを残すので改めた。ADR-192 (5)）。台帳から外す処理（段 3 の GC・ゴミ箱を空にする処理）は、外す前に消しうる内容を `'delete'` で予告してコミットし（`announce` は
  行の ID を返す。ゴミ箱を空にする処理は `job_id` が NULL）、外したトランザクションのコミットのあとでファイルを消し終えてから、
  その予告を行の ID で消す（`DELETE FROM ledger_pending WHERE id = ?`。主キー。消せなかったファイルの予告は残し、同じジョブのほかの
  予告を消さない）。外さなかった内容（ほかが参照していた）の予告は、照合で行だけ消える。ライブラリを開くとき、staging の掃除の直後・
  整合性チェックとジョブの前に同期で照合する（`LibrarySession::start`。片付けた数はログ）：

  ```sql
  SELECT p.id, p.hash, p.ext,
         EXISTS (SELECT 1 FROM blobs b WHERE b.hash = p.hash AND b.ext = p.ext),   -- 置き終えて載せた（消すのをやめた）
         EXISTS (SELECT 1 FROM blobs b WHERE b.hash = p.hash)                      -- ほかの拡張子で載っている
    FROM ledger_pending p ORDER BY p.id;
  ```

  同じ拡張子で台帳にあれば予告の行だけを消す。なければ `files/<hash>.<ext>` を消し、どの拡張子でも台帳にない内容なら派生の
  ファイル（`Layout::derived_paths`）も消してから予告の行を消す（ほかの拡張子で載っている内容の派生は、そのアイテムのもの）。
  消せなかったファイルの予告は残し、次に開くときにやり直す。電源断で DB の最後のコミットを失っても、残りうるのは「DB にない
  ファイル」だけ（置く前に `sync_all`）。
- **索引なしの例外**：`ledger_pending` は実行中の保存・GC・ゴミ箱を空にする処理の範囲だけの小さな表なので索引を持たず、開くときの照合と
  `DELETE FROM ledger_pending WHERE job_id = ?` は走査する（`announcements_are_cleared_by_job` の EXPLAIN。台帳の側は hash の一意の
  索引で引く。'delete' の予告を ID で消すのは主キー：`delete_announcements_are_cleared_by_id`）。
- **台帳に載せる**（`ledger::register`）：items のトリガを通らないファイル（バージョンの出力・アンカー）は
  `INSERT INTO blobs … ON CONFLICT(hash) DO NOTHING` のあと行を読み、拡張子・サイズが食い違えば items のトリガと同じ言葉
  （`items_blob_mismatch`）の Conflict。
- **文書の部品**（`edit::store`。部品の形は docs/editing.md §4.4）：置く（`put_doc`）ときは子から順に
  `INSERT INTO edit_objects … ON CONFLICT(digest) DO NOTHING` → `SELECT id FROM edit_objects WHERE digest = ?`、新しく入れた親の範囲だけ
  `edit_edges` を足す（すでにある部品の辺はもうある）。ストローク 200 本の文書に 10 本足して置くと、新しい行は最後の切れ目・描画のノード・
  ルートの 3 行と、その辺だけ（`appending_ten_strokes_writes_only_the_last_chunk_the_node_and_the_root`）。読む（`load_doc_bytes`）ときは
  ルートから 2 段の子を 1 つの問い合わせで集め、`doc_parts::join` で本文からダイジェストを求め直して照合してつなぐ（`load_doc` は
  さらに `Engine::load`）。ルートのダイジェストから行を引くのは `SELECT id FROM edit_objects WHERE digest = ? AND kind = 'doc'`。

  ```sql
  WITH RECURSIVE t(id, depth) AS (
    SELECT ?1, 0
    UNION
    SELECT e.child_id, t.depth + 1 FROM edit_edges e JOIN t ON e.parent_id = t.id WHERE t.depth < 2)   -- 辺は主キーで引く
  SELECT o.id, o.digest, o.kind, o.body FROM edit_objects o WHERE o.id IN (SELECT id FROM t);         -- 部品は行の ID で引く
  ```

- **バージョンを読む**（`edit::versions`）：ヘッドは `SELECT i.hash, i.ext, i.kind, i.trashed_at IS NOT NULL, (SELECT coalesce(max(v.version), 0)
  FROM item_versions v WHERE v.item_id = i.id) FROM items i WHERE i.id = ?`（バージョンの行がなければバージョン 0。max は `UNIQUE(item_id, version)` の
  索引）。元はバージョン 0 の行、なければアイテムの今。再開の確認は `WHERE job_id = ?`（部分の一意の索引 `idx_item_versions_job`）。バージョンの一覧は
  `WHERE item_id = ? ORDER BY version`、入力は主キー `(version_id, input)`（テスト `queries_use_their_indexes` の EXPLAIN）。
  不変条件の確認（`check_invariants`）はバージョンの表を走査する（テストと整合性の確認だけ。起動の経路では呼ばない）。
- **アンカー**（`edit::anchors`）：引くのは `SELECT … FROM edit_anchors a JOIN blobs b ON b.id = a.blob_id WHERE a.source_hash = ?1 AND
  a.options_digest = ?2`（`UNIQUE(source_hash, options_digest)` の索引）。足すのは保存のトランザクション 2 で、`ledger::register` のあと
  `INSERT … ON CONFLICT(source_hash, options_digest) DO NOTHING` → 行を読み、別のファイルを指す行が先にあれば Conflict（参照されない台帳の
  行を残さない）。`options` と `decoded` は正規の JSON、`value_digest` は元を読んだ記録の値のダイジェスト。移し替えのジョブ（M16 段 5。
  下の「退役するリーダーの移し替え」）が作るアンカーはキーを `anchors::retired_key`（ドメイン `kura-decode-options-retired-v1` の、読み方の
  設定の正規の JSON と記録の識別子のダイジェスト）にするので、保存・エディタ・一括が元 × 読み方で引いても該当せず、バージョンの入力の
  `anchor_id` から `anchors::get` でだけ引ける。
- **保存のトランザクション 1（予告）**（`edit::save`。台帳のゲートを持って）：土台（`versions::head`）を再確認し、読んだすべての
  固定素材（`InputRole::Fixed`。M20 段 7）の `blobs.id` が台帳にまだ残っていることを `ledger::blob_by_id` で再確認し、さらに読んだ
  アンカー（前からあったもの。Primary・Fixed 共通）の行がまだ同じ台帳の行を指して残っていることを `anchors::get` で再確認し（描いている
  間にゴミ箱を空にして片付けられていれば、何も置かずに Conflict。トランザクション 2 の外部キーのエラーにしない）、出力の内容 H の持ち主を
  `find_owner` で引いて決める（上書き：ほかのアイテムの今なら Conflict、自分の今ならバージョンだけ足す、元・過去のバージョンなら通す。別名：持ち主が
  いれば existing。別名で existing に落ちたときも台帳のゲートの中で `finish_existing` がそのジョブの `edit_job_blobs` を掃除・`ledger::release` し、
  単発保存ジョブなら同一トランザクションで `committed` 途中経過を書いて直後の強制終了でも冪等に完了できるようにする）。拡張子は台帳に H の行があればその拡張子（`ledger::ext_of`。items のトリガが食い違いで拒否しないように）、形式が今と
  同じなら今の拡張子、ほかは形式の代表。台帳にない H と今回作ったアンカー（Primary・Fixed とも）を `'place'` 予告し、トランザクション 2 で外れうる
  `edit_job_blobs` と `edit_draft_blobs` 候補を `'delete'` 予告する（トランザクション 2 で `ledger::release` し、コミット後に実ファイルを消してから
  `'delete'` 予告を消す）。なお保存を投入する `start_save` は `JobManager::enqueue_then` を使い、文書の部品・ジョブ行と同じトランザクションで文書内の全 `Fixed` 入力の
  `blob_id` を `edit_job_blobs` に書き（待機中・一時停止中・期限内失敗／中止の保護。同じアイテムの待機チェックは新しい自ジョブ ID を除いて判定）、
  トランザクション 2 のコミットで `edit_job_blobs` の行を消す。期限後 GC で `edit_job_blobs` が消えた失敗保存ジョブを再試行するときは、
  `EditHandler::check_retry` が文書・対象アイテム・全 `Fixed` ブロブの残存を確認して `edit_job_blobs` を再登録する（消失済みなら `NotFound` で拒否）。
- **置き換えの UPDATE**（上書きのトランザクション 2）：土台を再確認し、`SELECT id FROM items WHERE hash = ?H AND id <> ?1`（ゴミ箱を含む
  ほかのアイテムの今。hash の一意の索引）があれば Conflict。最初の保存ならバージョン 0（出力＝今、`file_blob_id`＝今の台帳の行、hold。
  メディア情報と元を読んだ記録をコピーする）を足してから、

  ```sql
  UPDATE items SET hash = ?2, ext = ?3, size_bytes = ?4, mime = ?5, width = ?6, height = ?7, duration_ms = ?8,
         codec_info = NULL, thumb_state = 'pending',
         proxy_state = CASE WHEN kind IN ('video','audio') THEN 'unknown' ELSE 'not_needed' END,
         analysis_state = CASE WHEN kind IN ('image','audio') THEN 'pending' ELSE 'not_needed' END,
         updated_at = ?9
   WHERE id = ?1 AND hash = ?10 AND trashed_at IS NULL;   -- 1 行でなければ Conflict（台帳への登録は items_blob_bu が行う）
  ```

  H が今と同じなら `UPDATE items SET updated_at = ? WHERE id = ?` だけ。title・original_name・取り込み日時・再生の記録・素材の設定・
  thumb_rev・kind は変えない（形式が変わる上書きでも。段 2 の決定 10・11）。codec_info は空にし、サムネイル・プロキシのジョブが読み直す。
- **前のヘッド**：ヘッドのバージョン n が 1 以上なら、新しいヘッドを足す前に

  ```sql
  UPDATE item_versions SET file_state = ?3,                                   -- 出力が H かバージョン 0 と同じなら 'released'、ほかは 'waiting'
         file_blob_id = CASE WHEN ?3 = 'released' THEN NULL ELSE file_blob_id END, replaced_at = ?4
   WHERE item_id = ?1 AND version = ?2;
  ```

  （released の行のファイルは新しいヘッドかバージョン 0 が持つので、台帳の行は参照されたまま）。最初の保存（n = 0）では前の今は元そのもので、
  バージョン 0 が hold で持つ。新しいヘッドは `kind = 'edit'`・`doc_id`＝ルートの行・`base_version = n`・`file_blob_id`＝H の台帳の行・hold・
  `job_id`（保存のジョブ。部分の一意の索引で、再開でバージョンを 2 つ足さない。一括のバージョンは NULL で、`batch_items.version_id` で引く。
  ADR-192 (1)）。バージョンの入力（Primary）は `source_hash`＝元、`value_digest`＝元を読んだ値、`recorded`＝`RecordedInput` の正規の JSON、
  `anchor_id`。最後にこの 1 件の予告を行の ID で消し（`DELETE FROM ledger_pending WHERE id = ?`）、結果を呼び出し側の行に書く（保存の
  ジョブは途中経過 `{"v":1,"committed":{…結果…}}`（`jobs.result_json`）、一括はアイテムの行。どちらも同じトランザクション。M14 段 2 の
  `Record`）。
- **別名のコピー方法**（別名のトランザクション 2）：元のアイテム A の土台を再確認し、H の持ち主がいないことを再確認してから、新しい
  アイテム B を `import::store::insert_item` で入れ（original_name は「語幹．拡張子」、original_path は NULL、幅・高さ・長さは出力から）、

  ```sql
  UPDATE items SET rating = (SELECT rating FROM items WHERE id = ?A), note = (SELECT note FROM items WHERE id = ?A),
         source_site = (SELECT source_site FROM items WHERE id = ?A), source_url = (SELECT source_url FROM items WHERE id = ?A),
         captured_at = (SELECT captured_at FROM items WHERE id = ?A)
   WHERE id = ?B;
  INSERT INTO item_tags (tag_id, item_id, source) SELECT tag_id, ?B, source FROM item_tags WHERE item_id = ?A;        -- idx_item_tags_item
  INSERT INTO item_folders (folder_id, item_id, pos) SELECT folder_id, ?B, pos FROM item_folders WHERE item_id = ?A; -- idx_item_folders_item
  INSERT INTO item_credits (item_id, license_id, author, work, url, credit, updated_at)                              -- M15 段 1
    SELECT ?B, license_id, author, work, url, credit, ? FROM item_credits WHERE item_id = ?A;                         -- 主キー
  INSERT INTO item_derivations (item_id, source_item_id, source_version, source_hash, created_at) VALUES (?B, ?A, ?土台のバージョン, ?A の今, ?);
  ```

  B のバージョン 0 は A の元（出力・拡張子・大きさ・メディア情報は A の元のもの、`file_blob_id`＝A の元の台帳の行。A を消しても B のバージョン 0 が台帳の
  行を参照し続ける）、バージョン 1 は描いたバージョン（`base_version = 0`）。ユニット・プレイリスト・再生の記録・素材の設定（`asset_settings`）はコピーしない
  （決定 4、段 2 の決定 9）。A にはバージョンの行を足さない。
- **保存をやめるとき**（トランザクション 2 が Conflict など）：台帳のゲートを持ったまま、`SELECT p.hash, p.ext FROM ledger_pending p WHERE
  p.job_id = ? AND NOT EXISTS (SELECT 1 FROM blobs b WHERE b.hash = p.hash AND b.ext = p.ext)` のファイルを消し、予告を消す（予告の表は
  走査の例外）。
- **ゴミ箱を空にする処理**（`Library::empty_trash`・`items::plan_empty_trash`・`items::delete_trashed`。段 3 で GC と同じ部品の上に作り
  直した。利用者の決定 6：猶予中のファイル・元・アンカーも照合せずにすぐ消す）：台帳のゲートを持って、
  1. トランザクション 1：消すアイテム（ゴミ箱の部分索引 `idx_items_trashed` の順に `SELECT id FROM items WHERE trashed_at IS NOT NULL
     ORDER BY trashed_at, id`。`ORDER BY id` にすると items を走査する）と、消しうる内容（アイテムの今・バージョンが持つファイル・バージョンの入力が
     使うアンカーのファイル・バージョンの固定素材入力 `item_version_inputs.blob_id`・下書きの固定素材 `edit_draft_blobs.blob_id`［M20 段 7］）を
     集め、`'delete'` で予告してコミット（このあとゴミ箱に入れられたものは、次に空にするまで残す）。
  2. トランザクション 2：決めたアイテムを 1 件ずつ（主キー・`UNIQUE(item_id, version)`・入力の主キー・下書きの主キーで）消す前に、バージョンが持つ
     ファイルの hash・バージョンの固定素材入力と下書きの固定素材の hash・入力が使うアンカーの ID・バージョンと下書きの文書のルートを集めてから行を消す
     （バージョン・入力・下書き・`edit_draft_blobs` は CASCADE）。どの入力からも
     参照されなくなったアンカーの行を消し（`edit::anchors::sweep_unreferenced`。`idx_item_version_inputs_anchor`）、items ∪ バージョン ∪
     固定素材（バージョン・下書き） ∪ アンカーの hash を `ledger::release` に渡す。消したアイテムのバージョン・下書きの文書の部品のうち、ほかから辿れないものを消す
     （`gc::sweep_parts` のルートの範囲。下の「文書の部品の片付け」）。予告していない内容を解放したら（ないはずだが）同じトランザクションで
     予告する。
  3. コミットのあとで、解放した内容の実ファイルと派生のファイルを消し（`ledger::remove_files`）、4. 予告を行の ID で消す（消せない
     ファイルがあれば予告を残し、次に開くときの照合が消す）。

  ほかのアイテムのバージョンが持つ同じ内容（別名で保存したアイテムのバージョン 0 が持つ元のアイテムの元）・ほかのバージョンの入力が使うアンカー・ほかのバージョンや下書きや
  保存ジョブが使う固定素材（`item_version_inputs.blob_id`・`edit_draft_blobs.blob_id`・`edit_job_blobs.blob_id`）は REFERRERS で
  解放されない。途中で落ちても、2 のあとなら開くときの照合が台帳にないファイルを消す（`s16_emptying_the_trash_of_edited_items`・`s26`）。

  ```sql
  -- 1 の消しうる内容（ゴミ箱の部分索引からたどる。CROSS JOIN で結ぶ順を決める。統計のない小さな表でバージョンの表を走査しないよう）
  SELECT b.hash, b.ext FROM items i CROSS JOIN blobs b ON b.hash = i.hash WHERE i.trashed_at IS NOT NULL
  UNION
  SELECT b.hash, b.ext FROM items i CROSS JOIN item_versions v ON v.item_id = i.id
    JOIN blobs b ON b.id = v.file_blob_id WHERE i.trashed_at IS NOT NULL
  UNION
  SELECT b.hash, b.ext FROM items i CROSS JOIN item_versions v ON v.item_id = i.id
    CROSS JOIN item_version_inputs n ON n.version_id = v.id JOIN edit_anchors a ON a.id = n.anchor_id
    JOIN blobs b ON b.id = a.blob_id WHERE i.trashed_at IS NOT NULL
  UNION
  SELECT b.hash, b.ext FROM items i CROSS JOIN item_versions v ON v.item_id = i.id
    CROSS JOIN item_version_inputs n ON n.version_id = v.id JOIN blobs b ON b.id = n.blob_id
   WHERE i.trashed_at IS NOT NULL AND n.blob_id IS NOT NULL
  UNION
  SELECT b.hash, b.ext FROM items i CROSS JOIN edit_draft_blobs d ON d.item_id = i.id
    JOIN blobs b ON b.id = d.blob_id WHERE i.trashed_at IS NOT NULL;
  -- 2 のアイテムごと
  SELECT b.hash FROM item_versions v JOIN blobs b ON b.id = v.file_blob_id WHERE v.item_id = ?1
  UNION
  SELECT b.hash FROM item_versions v CROSS JOIN item_version_inputs n ON n.version_id = v.id
    JOIN blobs b ON b.id = n.blob_id WHERE v.item_id = ?1 AND n.blob_id IS NOT NULL
  UNION
  SELECT b.hash FROM edit_draft_blobs d JOIN blobs b ON b.id = d.blob_id WHERE d.item_id = ?1;
  SELECT n.anchor_id FROM item_versions v CROSS JOIN item_version_inputs n ON n.version_id = v.id
   WHERE v.item_id = ?1 AND n.anchor_id IS NOT NULL;
  SELECT doc_id FROM item_versions WHERE item_id = ?1 AND doc_id IS NOT NULL UNION SELECT doc_id FROM edit_drafts WHERE item_id = ?1;
  DELETE FROM edit_anchors WHERE id = ?1
     AND NOT EXISTS (SELECT 1 FROM item_version_inputs i WHERE i.anchor_id = edit_anchors.id) RETURNING blob_id;
  ```

- **GC の候補**（`edit::gc`。意味は docs/editing.md §14「GC のジョブ」）：消してよい置き換えの時刻の上限 `cutoff` は
  `min(今 − 7 日, 残っているいちばん古いバックアップの作成時刻 − 1)`（バックアップがなければ `今 − 7 日`。`gc::cutoff`。バックアップは
  `backups/` の名前の UTC。秒の単位）。投入するかは部分索引の 1 行で決める（`gc::due`。バージョンの表を走査しない）：

  ```sql
  SELECT EXISTS (SELECT 1 FROM item_versions WHERE file_state = 'waiting' AND replaced_at <= ?cutoff);   -- idx_item_versions_waiting
  -- ほかに settings の 'gc.parts'（文書の部品のフラグ）か、終わった・7 日を過ぎた失敗/中止の edit_job_blobs 行があれば投入する（M20 段 7）
  ```

  候補は、カーソル（置き換えの時刻とバージョンの行の ID）の次から 16 個ずつ、置き換えの古い順に読む（共有していても候補にする。共有は照合が
  一致したあとにゲートの中で見る。下の「GC の手順」）：

  ```sql
  SELECT v.id, v.item_id, v.version, v.replaced_at, v.file_blob_id, b.hash, b.ext
    FROM item_versions v JOIN blobs b ON b.id = v.file_blob_id
   WHERE v.file_state = 'waiting' AND v.replaced_at <= ?1 AND (v.replaced_at, v.id) > (?2, ?3)
   ORDER BY v.replaced_at, v.id LIMIT ?4;
  -- 共有（ほかの hold のバージョン・アイテムの今・アンカー・固定素材［バージョン・下書き・保存ジョブ］が同じ台帳の行を参照する。ゲートの中で。6 つの EXISTS は
  -- sqlite_autoindex_items_1・idx_item_versions_file_blob・idx_edit_anchors_blob・idx_item_version_inputs_blob・
  -- idx_edit_draft_blobs_blob・idx_edit_job_blobs_blob。candidates_follow_the_cursor_and_sharing_uses_indexes の EXPLAIN）
  SELECT EXISTS (SELECT 1 FROM items i WHERE i.hash = ?hash)
      OR EXISTS (SELECT 1 FROM item_versions w WHERE w.file_blob_id = ?blob AND w.file_state = 'hold')
      OR EXISTS (SELECT 1 FROM edit_anchors a WHERE a.blob_id = ?blob)
      OR EXISTS (SELECT 1 FROM item_version_inputs n WHERE n.blob_id = ?blob)
      OR EXISTS (SELECT 1 FROM edit_draft_blobs d WHERE d.blob_id = ?blob)
      OR EXISTS (SELECT 1 FROM edit_job_blobs j WHERE j.blob_id = ?blob);
  ```

- **GC の手順**（候補ごと。途中経過 `{"v":1,"phase","cursor","released","shared","kept","deferred","anchors","parts","files"}` は候補ごとの
  トランザクションで書く）：
  - どの候補も（共有しているものも）、ゲートの外で照合する（`save::verify_version`）。共有を照合せずに `released` にすると、共有相手が
    消えたときに照合していないバージョンのファイルが消えるため（ADR-170 (2)）。合わなければ
    `UPDATE item_versions SET file_state = 'kept' WHERE id = ? AND file_state = 'waiting' AND file_blob_id = ?`（台帳の行を参照し続ける）、
    照合できなければ何も変えない（カーソルだけ進める）。一致すれば台帳のゲートを取り、トランザクション 1 で
    `SELECT file_state, file_blob_id FROM item_versions WHERE id = ?` で再確認し、共有していれば（前からか、作り直している間に使われた）
    下の UPDATE で `released` にするだけ（ファイルは消さない）、していなければ `ledger::announce(hash, ext, 'delete', job)` をコミット、
    トランザクション 2 で

    ```sql
    UPDATE item_versions SET file_state = 'released', file_blob_id = NULL
     WHERE id = ?1 AND file_state = 'waiting' AND file_blob_id = ?2;   -- 1 行なら ledger::release(hash)
    ```

    をコミットしてから、解放した内容の実ファイルと派生のファイルを消し、予告を ID で消す。
  - アンカーと保存ジョブの固定素材：`SELECT a.id, b.hash, b.ext FROM edit_anchors a JOIN blobs b ON b.id = a.blob_id WHERE NOT EXISTS (SELECT 1 FROM item_version_inputs n
    WHERE n.anchor_id = a.id)`（アンカーの表は元 × 読み方の設定ごとの小さな表なので走査する。入力は `idx_item_version_inputs_anchor`）を
    同じく予告 → `sweep_unreferenced` と `ledger::release` → ファイル → 予告の順で片付ける。続けて同じフェーズで、終わった・消えた・
    `cutoff`（7 日経過かつ最古バックアップ以前）以前に失敗／中止した保存ジョブの `edit_job_blobs` 行（小さな表。`jobs`・`blobs` は整数主キーで引く）も
    台帳のゲートの中で予告 → 行の削除と `ledger::release` → ファイル → 予告の順で片付ける（`sweep_job_blobs`。M20 段 7）。
- **文書の部品の片付け**（`gc::sweep_parts`。1 つのトランザクション）：ルートはバージョンの `doc_id`・下書きの `doc_id` と、保存のジョブの入力の
  `action.doc`（ルートのダイジェスト）のうち、終わっていないものと 7 日以内に失敗・中止したもの（`save::gc_roots`。利用者がやり直せるように）：

  ```sql
  SELECT input_json FROM jobs WHERE state IN ('queued', 'running', 'paused') AND kind = 'edit'
  UNION ALL
  SELECT input_json FROM jobs WHERE state IN ('failed', 'canceled') AND kind = 'edit' AND finished_at >= ?1;   -- どちらも idx_jobs_queue
  ```

  範囲（GC はすべて：親の辺のない部品＝文書のルートと孤立したノード・切れ目。`edit_objects` を走査する（部品のフラグか削除待ちの候補が
  あって GC が動くときだけ）。ゴミ箱を空にする処理は消したアイテムのバージョン・下書きの文書のルート）の部品のうち、ルートでなく、どこからも
  参照されないものを消し、その子へ進む（`edit_edges.child_id` は ON DELETE なしなので親から順に。親を消すと親の辺は CASCADE で消え、
  子は残った辺がなくなったときに消える。部品の深さは 2 まで）：

  ```sql
  SELECT EXISTS (SELECT 1 FROM edit_edges WHERE child_id = ?1)          -- idx_edit_edges_child
      OR EXISTS (SELECT 1 FROM item_versions WHERE doc_id = ?1)        -- idx_item_versions_doc
      OR EXISTS (SELECT 1 FROM edit_drafts WHERE doc_id = ?1);         -- idx_edit_drafts_doc
  SELECT child_id FROM edit_edges WHERE parent_id = ?1;                 -- 主キー
  DELETE FROM edit_objects WHERE id = ?1;
  ```

  部品が孤立しうるとき（下書きを置き換える・捨てる、上書き・別名の保存のジョブがバージョンを足さずに終わる（待ち・一時停止のまま中止されたときは、
  ハンドラを通らないので `JobHandler::canceled_while_idle` が中止と同じトランザクションで置く）、バージョン 0 に戻した保存が空の文書の下書きを消す）は
  settings の `'gc.parts'` を置き、GC が片付けたトランザクションで

  ```sql
  DELETE FROM settings WHERE key = 'gc.parts'
     AND NOT EXISTS (SELECT 1 FROM jobs WHERE state IN ('queued','running','paused') AND kind IN ('edit','batch'))
     AND NOT EXISTS (SELECT 1 FROM jobs WHERE state IN ('failed','canceled') AND kind IN ('edit','batch') AND finished_at >= ?since);  -- どちらも idx_jobs_queue
  ```

  （終わっていない保存・一括と、7 日以内（`?since` はルートと同じ今 − 7 日）に失敗・中止した保存・一括はルートとして残すので、その部品があとで孤立
  しうるのでフラグを残す。7 日を過ぎてルートから外れると、残したフラグで GC が投入されて片付け、フラグも消える。`the_parts_mark_outlives_failed_saves_until_their_roots_expire`。
  一括のルート（下の「一括のルート」）は M14 段 4 の検証後の修正）。
  保存をキューに追加する API（`start_save`）は、同じアイテムの終わっていない保存のジョブがあれば何も置かずに `Busy` で拒否する（`save::pending_save`：
  `SELECT id, input_json FROM jobs WHERE state IN ('queued','running','paused') AND kind = 'edit'`（`idx_jobs_queue`）の入力のアイテムを比べる。
  部品を置くのと同じトランザクション）。保存のジョブは、入力が指す部品を置くのと同じトランザクションで
  投入する（`JobManager::enqueue_with`。間に片付けが入っても、投入したジョブのルートとして残る）。
- **整合性の数**（M12 の段 3。問題には数えない）：設定の「いま確認する」で、GC の照合が合わずに残したバージョン
  `SELECT count(*) FROM item_versions WHERE file_state = 'kept'`（バージョンの表を走査する。いま確認するときだけ）と、7 日とバックアップの条件を
  満たしたのに削除待ちのままのバージョン `SELECT count(*) FROM item_versions WHERE file_state = 'waiting' AND replaced_at <= ?cutoff`（部分索引）を
  `IntegrityReport` の `keptVersions`・`overdueVersions` に入れる（起動時は GC のジョブの前なので数えず null）。
- **バージョンに戻す**（`edit::save` の `revert`。意味は docs/editing.md §14「バージョンに戻す」）：戻す先 k は 0 以上・ヘッドのバージョンより前。バージョン k の行は
  `UNIQUE(item_id, version)`、入力は主キーで引く。
  - 使い直す（バージョン k の内容が台帳にあってファイルがある）：台帳のゲートを持って `ledger::ext_of`（hash の一意の索引）とファイルを確認し、
    そのまま下のトランザクション 2 だけを行う（予告・配置なし）。作り直す：保存と同じ予告 → 配置 → トランザクション 2。
  - トランザクション 2：土台（`versions::head`）と、`SELECT id FROM items WHERE hash = ?H AND id <> ?1`（別のアイテムの今なら Conflict）を
    再確認し、`ledger::register`（作り直したものはここで台帳に載る。使い直すならもうある）のあと、

    ```sql
    UPDATE items SET hash = ?2, ext = ?3, size_bytes = ?4, mime = ?5, width = ?6, height = ?7, duration_ms = ?8,
           codec_info = ?9, thumb_state = 'pending',                      -- mime・codec_info はバージョン k の記録（内容が変わったら拡張子から・空）
           proxy_state = CASE WHEN kind IN ('video','audio') THEN 'unknown' ELSE 'not_needed' END,
           analysis_state = CASE WHEN kind IN ('image','audio') THEN 'pending' ELSE 'not_needed' END,
           updated_at = ?10
     WHERE id = ?1 AND hash = ?11 AND trashed_at IS NULL;   -- 1 行でなければ Conflict。H が今と同じなら updated_at だけ（unchanged）
    ```

    前のヘッドは上書きと同じ（出力が H かバージョン 0 と同じなら released、ほかは waiting）。バージョン k の行は変えない。新しいヘッドは
    `kind = 'revert'`・`revert_to = k`・`base_version = n`・`doc_id`＝バージョン k の `doc_id`（バージョン 0 と、バージョン 0 に戻したバージョンは NULL）・
    `value_digest`＝バージョン k の値・`file_blob_id`＝H の台帳の行・hold・`job_id`。記録（`record`）はバージョン k の書き出しの記録（作り直したら
    新しい記録）・バージョン 0 なら元を読んだ記録・メディア情報・警告と `revert: {to, reused, rebuilt}`。入力はバージョン k の行をコピーする
    （`INSERT INTO item_version_inputs … ` をバージョン k の行ごとに。アンカーの参照もコピーするので、アンカーは参照されたまま）。下書きの片付け・予告の
    消去・途中経過は上書きと同じ。
- **下書き**（`edit::drafts`。意味は docs/editing.md §12.12）：アイテムごとに 1 行（主キー `item_id`）。置く（`drafts::save` / `drafts::save_in`）ときは文書を
  `put_doc` で部品にしてから `INSERT … ON CONFLICT(item_id) DO UPDATE`（`REPLACE` は使わないので `edit_draft_blobs` の CASCADE は走らない）し、
  同じトランザクションで文書内の全 `InputRole::Fixed` の `blob_id` を `edit_draft_blobs` と同期する（M20 段 7）。`after_job` のジョブがもう
  コミットしていれば（`versions::by_job`）、そのとき付け替える。下書きの更新で固定素材が外れたとき（`drafts::save_in`）・下書きを捨てるとき（`drafts::discard_in`）・
  保存／別名保存／バージョンの復元コミットの `settle_after_save` で下書きが消えたときに、参照されなくなった固定素材ブロブは常に台帳のゲート（`ingest_exclusive`）の中で
  `'delete'` 予告 → `ledger::release` → ファイル削除 → 予告消去で即座に解放する。開く（`drafts::open`）ときは `SELECT … FROM edit_drafts d JOIN edit_objects o ON o.id = d.doc_id WHERE d.item_id = ?`
  と、fresh の判定に `versions::head` と `SELECT state IN ('queued','running','paused') FROM jobs WHERE id = ?after_job`（どれも主キー）。
  保存のトランザクション 2 の片付け（`settle_after_save`。保存した文書のルートの行 `?saved`。バージョン 0 に戻したときは空の文書のルートの行）：

  ```sql
  DELETE FROM edit_drafts WHERE item_id = ?1 AND doc_id = ?saved AND (after_job IS NULL OR after_job = ?job);
  UPDATE edit_drafts SET base_hash = ?new_hash, base_version = ?new_version, after_job = NULL
   WHERE item_id = ?1 AND after_job = ?job;
  ```

  別名で保存では元のアイテム A の下書きに同じ規則を適用する（土台は A のヘッドのまま）。下書きの部品の行は消さない（置き換える・捨てると
  `'gc.parts'` のフラグを置き、GC が片付ける。上の「文書の部品の片付け」）。
- **不変条件**（`edit::versions::check_invariants`。表を走査するので、テスト・crash-loop・整合性の確認だけで呼び、起動の経路では呼ばない）：
  1. バージョンの行は 0 個か 2 個以上で 0..n に欠けなく並ぶ。バージョン 0 とヘッドは hold、ほかのバージョンは hold でない。ヘッドの output_hash・ext は items.hash・ext。
  2. released でない行の `file_blob_id` が指す台帳の行の hash は output_hash と同じ。
  3. バージョン 0 でないバージョンの `base_version` は `version - 1`。文書を持つバージョン・下書き・レシピ（M14）の文書はルート（`kind = 'doc'`）の部品で、部品をつなぎ直せる
     （`load_doc_bytes`。本文からダイジェストを求め直す）。
  4. edit のバージョンは入力 0（primary）の行を持つ。revert のバージョンは戻した先のバージョンがそのアイテムにあり、文書・値のダイジェスト・入力の数が同じ。
  5. 入力の `anchor_id` はアンカーの行を指し、アンカーは台帳の行を持ち、元（`source_hash`）が入力の元と同じ。どの入力からも参照されない
     アンカーはない（ゴミ箱を空にする処理が片付ける。残っていれば GC も）。`role = 'fixed'` の入力は `blob_id IS NOT NULL` で、指す台帳の行の
     `hash` が `source_hash` と一致する（M20 段 7）。
  6. 終わっていない（待ち・実行中・一時停止の）保存のジョブの入力の文書は、ルートの部品があってつなぎ直せる（GC の部品の片付けが消さない。
     段 3）。

### 一括加工（M14。`crates/kura-core/src/edit/recipes.rs`・`edit/save/`・`edit/batch.rs`・`edit/batch/`。docs/editing.md §4.3・§14.2、ADR-190・192〜195）

- **レシピの読み書き**（`edit::recipes`）：一覧は並びの順に、操作の数を文書のルートの子の数（部品の辺を主キーで引く）、結び付けの数を JSON の
  配列の長さで数える。レシピは利用者が作る小さな表なので、プレイリストと同じく表を走査する（`a_recipe_made_from_the_editor_round_trips`
  の EXPLAIN は部品の辺を走査しないことを見る）：

  ```sql
  SELECT r.id, r.name, r.description, r.kind, json_array_length(r.bindings), r.created_at, r.updated_at,
         (SELECT count(*) FROM edit_edges e WHERE e.parent_id = r.doc_id)          -- edit_edges の主キー
    FROM edit_recipes r ORDER BY r.pos, r.id;
  ```

  1 件は行と文書の部品（`store::load_doc_bytes`）を読み、エンジンで今のスキーマへ移して読み、適用する前の確認（`Engine::check_recipe`）の
  旧バージョンのフラグか、適用できない理由を付ける。足すときは文書を部品で置き（`store::put_doc`）、末尾に並べる（`pos = max(pos) + 1`）。複製は
  同じ文書・結び付けを指す行を元のすぐ後ろに足す（`pos` は元と次の中間。名前は「{名前} のコピー」を 256 バイトに詰める）。名前・説明は
  前後の空白を除いて NFC にし、エンジンの `recipe::check_text` で確認する（名前は重なってよい。ADR-192 (2)）。内容の差し替え（同じ ID の
  まま文書・結び付け・種類）と消す（すぐ消す。ADR-192 (3)）は、古い文書の部品が孤立しうるので GC の部品のフラグ（`gc::mark_parts`）を置く。
  `.kurarecipe` の読み込みは `Engine::load_recipe` の確認を通ったものだけを足す（4 MiB を超えるファイルは読まずに拒否する）。
- **部品の片付けのルート**：`edit_recipes.doc_id` も参照に数える（`sweep_parts` の `EXISTS (SELECT 1 FROM edit_recipes WHERE doc_id = ?)`。
  `idx_edit_recipes_doc`）。レシピを指している間は部品が残り、`edit_recipes.doc_id` は ON DELETE を持たないので、片付けが誤って消そうと
  しても外部キーで拒否される。動いている一括のジョブの入力のコピー（レシピの文書のルート）もルートに数える（下の「一括のルート」）。
- **一括の対象と結果**（`batch_items`。M14 段 4。`edit::batch`）：一括のジョブを投入するのと同じトランザクションで（`JobManager::enqueue_then`
  がジョブの行を入れてから、その ID で）、選んだ順に `state = 'pending'` の行を入れる（ないアイテムは入れない。エディタで開いている
  アイテムは `skipped`（Open）で入れる）。動くときは、前回 OS のデコーダで読んでいる途中で落ちた行を
  `UPDATE batch_items SET state = 'failed', code = 'Crashed', … WHERE job_id = ? AND state = 'pending' AND decoding = 1` で失敗にし、
  残りを `SELECT ord, item_id FROM batch_items WHERE job_id = ? AND state = 'pending' ORDER BY ord`（主キー。一時の B ツリーを作らない）で
  取る。あるアイテムを待っている一括は `SELECT b.job_id FROM batch_items b JOIN jobs j ON j.id = b.job_id WHERE b.item_id = ? AND
  b.state = 'pending' AND j.state IN ('queued','running','paused') AND json_extract(j.input_json, '$.mode.type') IS NOT 'merge'`
  （`idx_batch_items_item`。N → 1 は元を読むだけなので数えない。ADR-198。`save::pending_save` が保存のジョブと
  一緒に見て、エディタを開かない（`SavePending`）・保存を投入しない（Busy））。1 件ずつのコミットのトランザクション 2 の中で、結果の記録
  （`save::Record`）が `UPDATE batch_items SET state = ?, base_hash = ?, base_version = ?, version_id = ?, out_item_id = ?, finished_at = ?
  WHERE job_id = ? AND ord = ? AND state = 'pending'` を書き、1 行でなければ（対象のアイテムが消えて行も消えた）Conflict でトランザクション
  ごと戻す（バージョンと行が同じトランザクションなので、落ちても「バージョンがあるのに pending」「done なのにバージョンがない」にならない）。スキップした・失敗した・
  同じ内容の行は、同じ形で `state`・`code`・`message`・`finished_at` を書く（pending のときだけ）。中止（実行中・待ちのまま）は残りの
  pending の行を canceled にする（実行中なら中止を見たときにすぐ。開き直した一括は、動く前に `SELECT EXISTS (SELECT 1 FROM batch_items
  WHERE job_id = ? AND state = 'canceled')`（主キーの先頭で引く）が真なら、中止を書いたあとに落ちたものとして残りを適用せずに中止で終える）。OS のデコーダで読む前後のフラグは行の `decoding` に置く（`UPDATE batch_items SET decoding = ? WHERE
  job_id = ? AND ord = ?`。主キー）。結果は `SELECT state, count(*) FROM batch_items WHERE job_id = ? GROUP BY state`（主キーの先頭で引く）。
- **一括のルート**：GC の部品の片付けは、終わっていない（と 7 日以内に失敗・中止した）一括のジョブの入力がコピーしたレシピの文書のルートも残す
  （`save::gc_roots`・`live_roots` が `kind IN ('edit','batch')` を読む。部品のフラグを消す条件も同じ種類を見る：上の「文書の部品の片付け」）。
- **一括のバージョンの持ち主**（ADR-192 (1)）：一括で足したバージョンは `item_versions.job_id` を NULL にし（1 件の実行コンテキストの `UnitCx::version_job` が None）、
  `batch_items.version_id` で引く。保存のジョブの 1 ジョブ 1 バージョン（`idx_item_versions_job`・再開の `versions::by_job`）は変えない。台帳の
  予告の持ち主は一括のジョブで、トランザクション 2 はその 1 件の予告だけを行の ID で消す（上の「予告と照合」）。
- **N → 1**（M14 段 6。`edit::batch::merge`）：一括のジョブの向き `merge` の行は並べるアイテム（`ord` が並べる順）。作るトランザクションで
  `INSERT INTO items …`（`import::store::insert_item`。台帳はトリガで載る）・`INSERT INTO item_sources (item_id, ord, source_item_id,
  source_version, source_hash, frames, created_at)`（選んだ順。`ord` は作ったアイテムの中の順）・素材の設定の格子（`asset::set_settings`）・
  `UPDATE batch_items SET state = 'saved', base_hash = ?, base_version = ?, out_item_id = ? … WHERE job_id = ? AND ord = ? AND state =
  'pending'`（1 行でなければ戻す）と予告の片付け（`ledger::clear_pending`）を 1 つで行う（バージョンの行は書かない。作ったアイテムはバージョン 0 の
  まま）。予告のトランザクションで `SELECT count(*) FROM batch_items WHERE job_id = ? AND state = 'pending'`（主キーの先頭）が 0 なら作らない
  （中止のあと）。作ったアイテムの元は `SELECT … FROM item_sources WHERE item_id = ? ORDER BY ord`（主キー）、元から作ったシートは
  `idx_item_sources_source` で引く。元に戻すは、元の一括の `out_item_id`（`idx_batch_items_out_item`）で作ったアイテムを引き、ヘッドのバージョンが
  0 のときだけゴミ箱へ入れる。
- **結果と元に戻す**（M14 段 5。表は変えない）：結果のシートは `SELECT item_id, state, code, out_item_id FROM batch_items WHERE job_id = ?
  ORDER BY ord`（主キー）で状態と理由ごとに群にし、1 件ずつの行は `... WHERE job_id = ?1 AND (?2 IS NULL OR state = ?2) AND (?3 IS NULL
  OR code = ?3) ORDER BY ord LIMIT ? OFFSET ?`（主キーの先頭）。元に戻す一括（`jobs.input_json` の `mode.type = 'undo'`・`mode.of` が元の
  一括）の行も `batch_items` に持ち、`item_id` は戻すアイテム（別名なら作ったアイテム）、`base_hash`・`base_version` は処理したときのヘッド、
  `version_id` は戻したバージョン（kind = revert。別名をゴミ箱へ入れた行は NULL）。投入するときは元の一括の `SELECT item_id, out_item_id FROM
  batch_items WHERE job_id = ? AND state IN ('saved','unchanged') AND (version_id IS NOT NULL OR ?N→1) ORDER BY ord`（N → 1 の行は
  バージョンを持たないので、作ったアイテムを 1 つにまとめて対象にする）から、前に戻した一括で
  saved・unchanged の行（`UNIQUE (job_id, item_id)`）を除く。ある一括を戻す一括は `SELECT id, state FROM jobs WHERE kind = 'batch' AND
  json_extract(input_json, '$.mode.type') = 'undo' AND json_extract(input_json, '$.mode.of') = ?`（ジョブの表は小さいので走査する）。
  1 件を戻すときは元の行を `WHERE job_id = ? AND item_id = ?`（上書き。`UNIQUE (job_id, item_id)`）・`WHERE out_item_id = ? AND job_id = ?`
  （別名。`idx_batch_items_out_item`）で引き、`item_versions` を ID で結んで一括のバージョンの番号を読む。別名の戻しは、ヘッドを照合してからゴミ箱へ
  入れ（`UPDATE items SET trashed_at = ?`）、行を saved にするのを 1 つのトランザクションで行う。

### ライセンスとクレジット（M15。`crates/kura-core/src/credits/`。ADR-202・203）

- **ライセンスの表**：既定の 13 行（0014 が入れる。`builtin` にキー）と利用者の行。既定の行は名前とフラグを変えられず消せない
  （`credits::licenses` が `Invalid` で拒否する）。名前は前後の空白を除いた NFC で、大文字小文字を問わず一意（`Conflict`。ASCII 以外も
  比べるよう、Rust の小文字で全行と比べる。索引 `idx_licenses_name` の NOCASE は ASCII だけの守り）。名前に引用符（`"`・`“`・`”`・`＂`）と
  制御文字は入れない（検索の値の書き方で逃がせない）。利用者の行は並びの最後（`max(pos) + 1`）に足す。既定の行を後のマイグレーションで
  足すときは、同じ名前（大文字小文字を問わない）の利用者の行の扱いを決め、利用者の行の `pos` を後ろへずらしてから足す。一覧は `SELECT … , (SELECT count(*) FROM item_credits c WHERE c.license_id = l.id) FROM licenses l
  ORDER BY l.pos, l.id`（付けた件数は `idx_item_credits_license`）。利用者の行を消すと、使っていたアイテムは `ON DELETE SET NULL` で
  未設定に戻る（画面は件数で確認してから消す。段 1 の決定 4）。ライセンスのほかに何も入っていなかったアイテムは、同じトランザクションで
  先にクレジットの行ごと消す（行は何か入っているアイテムにだけある）。
- **アイテムのクレジット**：行は何か 1 つでも入っているアイテムにだけある。まとめて付ける（`credits::item::set`）は、アイテムと
  ユニット（メンバー全員。`unit::members`）を重なりを除いた列にし、1 件ずつ今の行を読んでパッチの項目だけを変え、変わったものだけ
  `INSERT … ON CONFLICT(item_id) DO UPDATE` で書く（全部空になれば `DELETE`）。文の項目は前後の空白を除いた NFC、空は NULL、
  4,000 文字まで。ない ID はスキップし、ないライセンスは `NotFound`。`items.updated_at` は変えない。
- **別名で保存**は、評価・メモ・出どころと同じトランザクションでクレジットの行をコピーする（全部空の行はコピーしない。§4「保存とバージョン（M12）」の「別名のコピー方法」。
  段 1 の決定 2）。N → 1 で作ったシートにはコピーしない（元が N 件あり、一覧では `item_sources` の元からたどる）。
- **集める**（`credits::collect`）：使ったアイテムから、`item_derivations`（別名の元）と `item_sources`（N → 1 の元。`ord` の順）を
  主キーでたどり（`SELECT … FROM items i LEFT JOIN item_credits c ON c.item_id = i.id WHERE i.id = ?`。どれも主キー・`idx` を引く）、
  ライセンスのあるクレジットを（ライセンス・作品・作者・出典（`coalesce(c.url, i.source_url)`）・表記の文）のキーでまとめる。来歴の元が
  なくライセンスも未設定のアイテムは「未設定」、元のアイテムが消えた（`source_item_id` が NULL）アイテムは「元が消えた」として返す。
  元の元もたどり、ライセンスのあるアイテムの元もたどる（改変したものも元の表記が要る）。並びはライセンスの `pos` → キーの順。
- **一覧**（`credits::render`。M15 段 4、ADR-206）：範囲（プロジェクトの `project::used_items` か、選んだアイテムとユニットの
  メンバー）を集め（上の「集める」）、使った素材・要確認の素材の表示名を主キーで読み、純粋な `render` で文にする。ライセンスごとに
  見出し（名前と URL）を立て、その下に表記の行（表記の文があればそのまま、なければ日本語は「「作品」 作者（出典）」、英語は
  `"Work" by Author (URL)`。ライセンスは見出しにあるので行に付けない）。表記が必要なものはいつも、任意は `includeOptional`、不要は
  `includeNone` のときだけ載せる。同じライセンスの中で文が同じ行は 1 つにまとめる（表記の文が同じで出典だけが違う素材など）。
  `listItems` なら行の下に使った素材の名前（自然な順。名前が同じ別のアイテムは `（#ID）` を添える）。要確認の節はいつも載せる：
  ライセンスが未設定・元のアイテムが消えた・表記が必要なのに作者・作品・表記の文がない（そのクレジットを持つアイテム。来歴の元を
  含む直す相手）と、プロジェクトの範囲では、まだ照合し終えていない・フォルダが見つからない（前の記録で作った）の一言。英語の一覧
  では既定の行の「パブリックドメイン」「自作」を Public domain・Original work と書く。Markdown は利用者の文の記号（行の先頭の `#`・
  `-`・`+`・`数字.`・`数字)` も）を逃がし、制御文字は空白、絶対 URI の出典・ライセンスの URL だけを `<…>` にする。書くときは同じ
  フォルダに毎回違う名前の一時ファイル（`.kura-credits-<pid>-<n>.part`）を新しく作って書き、名前を替える（ライブラリの中は拒否する）。
- **検索**（docs/search-query.md §3）：`ライセンス`・`表記`・`クレジット` は、アイテム自身の行で
  `i.id IN (SELECT c.item_id FROM item_credits c WHERE …)` の集合の部分問い合わせにする（相関しない。ライセンスと表記は
  `idx_item_credits_license` で引く）。来歴の元は見ない。

### プロジェクトと使った記録（M15。`crates/kura-core/src/project/`。ADR-202・204）

- **登録**（`project::prepare_root`・`add`）：ファイルシステムを見るのは DB のライターの外。絶対パスを `canonicalize` で正規化し
  （シンボリックリンク・`..` をたどる）、フォルダで、UTF-8 で、ライブラリの中でもライブラリを含むフォルダでもなく、ほかのプロジェクトと
  同じ・中・外側でもないことを確認する（ない・途中がファイル・読めない・フォルダでないは `NotFound`・`Invalid`、重なりは `Conflict`）。
  中・外側の判定は、パスの文字のほか、祖先のどれかが相手と同じボリュームと inode か（`(dev, ino)`）でも見る（APFS の大文字小文字を
  区別しない名前・ファームリンク `/System/Volumes/Data`・改名で文字が食い違っても気づく）。ライターの中の `add`・`relocate` もパスの文字で
  重なりを再確認する。名前を省けばフォルダの名前（NFC。200 文字で切る）。エンジンは
  内容で見分ける（`project.godot` → godot、`ProjectSettings/ProjectVersion.txt` と `Assets/` → unity、ほかは folder。照合するたびに見分け直す）。
  登録・場所の選び直し（`relocate`。使った記録は残し、`missing` を 0 に）のあとに再照合を投入する。外す（`remove`）とファイルの行も消える。
- **再照合**（ジョブ `kind = 'project'`。`project::scan`。入力 `{}`。登録したプロジェクト全部を照合する。`ensure_queued` で重ねない）：
  登録したとき・場所を選び直したとき・ライブラリを開いたとき（登録があれば。起動のスレッドで）・利用者が要求したときに投入する（段 2 の決定 2。
  登録・選び直しのあとに投入できなくても登録は残し、記録だけにする）。取り込みに譲る。プロジェクトごとに、今の行（ジョブの初めの一覧ではなく）
  を読み直し、その ID・ルート・作った時刻が変わったら（照合の間に外した・選び直した）書かずに終える。
  1. フォルダがなければ（読めなければ）`missing = 1` にして行は残す（段 2 の決定 4）。
  2. ファイルを集める（`project::walk`）：取り込める形式（`import::classify`）のファイルだけ。`.` で始まる名前と、ルートの直下のエンジンの
     キャッシュ（unity の `Library`・`Temp`・`Logs`・`obj`・`Build`・`Builds`・`UserSettings`・`MemoryCaptures`。godot の `.godot` は隠し）を
     見ない（unity のキャッシュの名前は大文字小文字を問わない）。パッケージ（`.app`・`.kuralib` など。取り込みと同じ）には入らない。
     シンボリックリンクはたどらない（段 2 の決定 1）。中を読み切れなかったフォルダ（許されていない・照合の間に外れた）は保持しておく。
  3. 前の回の行（`SELECT path, size_bytes, mtime_ns, hash FROM project_files WHERE project_id = ?`。主キー）と大きさ・更新時刻が同じならハッシュを
     使い直す。
  4. 500 件ずつ、ほかのファイルを 64 件か 256 MiB ずつ並べてハッシュし（専用の 4 スレッドまでのプール。大きなファイルも 64 MiB ごとに
     止める指示を見る。照合の間に消えたファイルは記録しない。変わったファイルが読めなければ前の行（大きさ・更新時刻・ハッシュ）のまま残し、次の回は大きさか時刻が違うので読み直す。前の行のない新しいファイルは書かない。ADR-215 (3)）、その 500 件を内容の持ち主と照合して
     （`project::scan::match_hash`：今 → 元 → 過去のバージョンは取り込みの重複の判定と同じ `find_owner`、なければ `item_outputs` の ID の小さい
     アイテム。段 2 の決定 3）`INSERT … ON CONFLICT(project_id, path) DO UPDATE` で書く（`seen_at` はこの回のフラグ = max(今, 前の `scanned_at` + 1)）。
     止めてもハッシュした部分は書く（次の回で大きさと時刻で使い直す）。
  5. フォルダがまだあることを再確認し（なければ `missing = 1` にして何も消さない）、`seen_at` がこの回のフラグより古い行のうち、読み切れな
     かったフォルダの下でないものを消し（見えなくなったファイル。使った記録は今あるもの）、`missing = 0`・エンジン・`scanned_at` を
     1 つのトランザクションで書く。
  一時停止・中止・譲るは区切りで止め（止めた理由は止めたときに保持したもの）、次は初めから（変わっていないファイルと止める前にハッシュ
  した部分はハッシュし直さない。見えなくなった行は最後まで照合した回だけが消す）。結果は `{ projects, missing, files, hashed, matched, removed, skipped }`。
- **使った記録**：プロジェクトで使っているアイテムは `SELECT DISTINCT item_id FROM project_files WHERE project_id = ? AND item_id IS NOT NULL`
  （主キー。クレジットの一覧の対象。段 4）、アイテムを使っているプロジェクトは `idx_project_files_item`。アイテムを消すと行は残って未一致に
  なり、次の照合で付け直す（同じ内容のほかのアイテムがあればそれ）。`matched` は `item_id` があるときだけ意味を持つ（アイテムを消した
  直後は前の値が残るので、リーダーは `item_id` で絞る）。
- **持ち出した出力** `item_outputs` は段 3 の書き出し（形式を変えて書いた 1 件ごとに `INSERT … ON CONFLICT(hash, item_id) DO NOTHING`。今と同じ内容なら書かない）と段 5 のドラッグアウト（同じ文。一時フォルダに描いた 1 件ごと）が書く。
- **持ち出し先のプロジェクト**（段 5。ADR-207）：設定 `project.dragout` にプロジェクトの ID を置く（`export::dragout::set_target`。ないプロジェクトは拒否し、null は行を消す）。`dragout::target` は、置いた ID のプロジェクトが `projects` に主キーであればそれ、なければ（選んでいない）`SELECT id FROM projects LIMIT 2` が 1 行だけならそれを使う。`project::remove` は、外すプロジェクトが選んだものなら同じトランザクションで設定の行を消す（`projects.id` は AUTOINCREMENT でなく、最大の ID を外すと次の登録が同じ ID になるので、残すと次の登録を選んだことになる。段 5 の検証後の修正）。ドラッグアウトの名前と形式はそのプロジェクトの持ち出しの既定（なければ名前も形式もそのまま）。
- **書き出したファイル** `export_files`（0016。段 3 の検証後の修正・利用者の決定）：書き出しが新しく置いた・置き換えたファイルを、正規化した絶対パスをキーに `INSERT … ON CONFLICT(path) DO UPDATE` で記録する（大文字小文字を修正したら古いパスの行を消す）。書き出し先に同じ名前のファイルがあれば、実際の名前（大文字小文字を問わず探す）の行を主キーで引き、記録が同じアイテムで、この回のジョブでなく、大きさ・更新時刻・内容が記録と同じときだけ置き換える（取り込み元のファイル・利用者が修正したファイル・ほかのアイテムとして書いたファイルは置き換えない）。ユニットのフォルダは、同じ名前のフォルダの中（`path > 'フォルダ/' AND path < 'フォルダ0'`。主キーの範囲）にそのユニットのアイテムの記録があれば使い直す。消えたファイルの記録は残る（同じ名前の新しいファイルは内容が記録と違うので置き換えない）。
- **持ち出しの既定** `projects.settings`（段 3）：`project::settings` が `export::ExportPreset::from_json` で読む（`'{}'`・読めないものはエンジンの既定：godot は snake_case、unity は PascalCase、folder はそのまま。形式は「変えない（書けない形式は変える）」、JSON は添えない）。`set_settings` は名前のテンプレートと形式を確認してから書く。
- **プロジェクト同期所有権リンク** `project_sync_links`（0020。M31a。ADR-284）：`ExportHandler` が登録済みプロジェクト配下（`project::within` の `(dev, ino)` 照合）へ新規作成・置換したファイル、または `export_files` の `item_id`・`hash`・サイズ・mtime が完全一致する既存 Kura 書き出しのみ `ownership = 'export'` で自動 upsert する（未管理の既存ファイルとハッシュが偶然一致しても所有権を奪わず、実書込なしの `same` 分岐では既存の `'adopted'` を `'export'` へ上書きしない。`(id, root, created_at)` 一致も検証）。読み取り専用の `project_sync_status` は `WHERE project_id = ?1`（`idx_project_sync_links_project` / `sqlite_autoindex_project_sync_links_1`）と `project_files`（主キー `(project_id, path)`）を引き、DB ロック外で各セグメントの `symlink_metadata` ＋ `O_NOFOLLOW | O_NONBLOCK` ＋ `fstat (dev, ino)` 照合により実ファイルをハッシュして `UpToDate` / `OutdatedCopy` / `OutdatedConvert` / `ExternalConflict`（`source_changed` 併記）/ `MissingOnDisk`（`missing_since` 墓石を 6 条件 CAS＋ルート存在再確認で保持・再出現で NULL クリア。行は削除しない）/ `Unreadable` と未管理一致 `UnownedMatch` へ分類する。利用者の明示採用 `adopt_sync_link`（DB のみ、insert-only `ownership = 'adopted'`、ディスク内容の `current`/`original`/`version`/`output` 由来検証［`idx_item_versions_output` / `item_outputs` 主キー利用］＋由来別 `source_hash_at_sync` 設定・既存所有行は `Conflict`）・解除 `unlink_sync_link`（DB のみ）も `sqlite_autoindex_project_sync_links_1` を使い、M30 重複整理警告向け `linked_project_counts` は `idx_project_sync_links_item` で `COUNT(DISTINCT project_id)` を引く（全クエリが索引検索、テーブルスキャンなし）。
- **プロジェクト原子的再同期インテント** `project_sync_intents`（0022。M31b。ADR-286）：`JobKind::Project` の `SyncApply` モードは、単一キュー直列実行のもと `ownership IN ('export', 'adopted')` の所有済みリンクのみを対象に、取り込み元（`items.original_path` の実体・`(dev, ino)` エイリアス含む）の採用・投入・実行 3 段拒否、リンク世代固定（`expected_link_id`/`expected_item_id`/`expected_link_updated_at`）、型安全なポリシー分離（`ExpectedHash` 楽観ロック置換／`CreateMissing` 非置換原子作成［macOS `renameatx_np(RENAME_EXCL)`・POSIX `linkat`+`unlinkat`］）、およびルート祖先を含むシンボリックリンク拒否（macOS `O_NOFOLLOW_ANY`／Linux `/` からの `O_PATH`＋`O_NOFOLLOW` 段階走査）を適用する。親ディレクトリ作成（`mkdirat`）は `prepare_payload`（変換時は描画元ハッシュ一致＋`dest_ext` 不変を検証）成功後に遅延し、一時ファイル作成前に `'staging'` インテントを `ON CONFLICT DO NOTHING` で永続化（進行中インテントがあるパスの `unlink_sync_link` は `Conflict` 拒否）→ `0o600` で `.kura-sync-<token>.part` を作成・`fchmod` 権限引き継ぎ（既存 `mode & 0o777`／新規 `0o644 & ~umask`）・`sync_all()` → `'committing'` 遷移 → 直前再検証（ルート・一時ファイル `(dev, ino)`・対象 `(dev, ino, size, mtime_ns)`／非存在・取り込み元）→ 原子置換／非置換作成（`.meta`/`.import`/`.uid` 非接触）＆`fsync(parent_fd)` → 単一書込トランザクションで `project_sync_links`（厳格 CAS 戻り値確認）・`project_files`・`export_files`（`ownership = 'export'` 時）・`item_outputs`（変換時）更新・インテント削除・`jobs.result_json` カーソル永続化を完結させる。`LibrarySession::open` は `ledger::settle_pending` 直後に `reconcile_sync_intents` を実行し（SQLite `WAL` / `synchronous = NORMAL` の範囲でアプリ異常終了・強制終了から復旧。移動済み `expected_root != projects.root` は別フォルダへ触れずインテントのみ削除、未接続ボリュームや起動時サイズ上限超過は非致命保留）、検証済み `.kura-sync-*.part` の `unlinkat` 成功後に `'staging'` は即ロールバック、`'committing'` は有界ハッシュ照合で前進確定（`export_files` 含む）／ロールバック／外部変更時クリアを行う。
- **知覚ハッシュ類似画像検出** `blob_phashes`・`near_dup_dismissed`（0021。M30。ADR-285）：`JobKind::Phash` は `idx_items_blob` 駆動のカーソル走査で正規 `_s` サムネイル（`thumbs/ab/<hash>_s.{png,jpg}`）のみを入力に `CodecSet::pinned()` でデコードし、`thumb_gen`（`rev{max_thumb_rev}:{ext}:{len}:{mtime_ns}`）と `algo_ver` で世代管理する。両表とも `blobs(id) ON DELETE CASCADE` のため `ledger::REFERRERS` には加えず、孤立 blob 解放時に自動整理される。`near_dup_keep_best_trash_rest` は単一トランザクションで非ゴミ箱検証・`expected_blobs` TOCTOU 完全一致検証・却下済みペア混入拒否・タグ／フォルダ非破壊マージ（`INSERT OR IGNORE`）・実効 URL（`coalesce(ic.url, i.source_url)`）を含む異なる非空 `item_credits` 競合時の明示選択強制（未選択／グループ外／空クレジットは `Conflict`、ドナー URL が空なら `keep.source_url` も NULL 化）・M31a `linked_project_counts` 集計・ソフトゴミ箱移動を行う。

### 退役するリーダーの移し替え（M16 段 5。`crates/kura-core/src/edit/retire.rs`・`edit/save/retire.rs`。docs/editing.md §9.4、ADR-222）

- **対象**（ジョブ `kind = 'retire'`。入力 `{}`）：退役する識別子（`CodecSet::retiring_ids()`。段 5 では `ogg-vorbis-symphonia-dec/3`・
  `m4a-aac-symphonia-dec/2`・`aac-adts-symphonia-dec/2`。段 10 でそれらを外した（`RETIRED_DECODERS`）ので、今の固定のセットでは空で、
  ジョブは投入されない）で読んだ、アンカーのないバージョンの入力。バージョンの行の ID・入力の番号の順に 16 件ずつ、
  カーソルの次から：

  ```sql
  SELECT i.version_id, i.input, v.item_id, i.recorded
    FROM item_version_inputs i JOIN item_versions v ON v.id = i.version_id
   WHERE (i.version_id, i.input) > (?cursor_version, ?cursor_input)
     AND +i.anchor_id IS NULL
     AND CASE WHEN json_valid(i.recorded) THEN json_extract(i.recorded, '$.decoded.codec') END
         IN (SELECT value FROM json_each(?ids))
   ORDER BY i.version_id, i.input LIMIT 16;
  ```

  主キーの範囲で引き（`+` で `idx_item_version_inputs_anchor` を使わせない）、記録の識別子は行ごとに見る（JSON として壊れた記録は
  `json_extract` が問い合わせごと失敗させるので、`json_valid` で守って対象にしない）。バージョンの入力の全件の走査で、
  移し終えたフラグ（settings の `'edit.retired'`）が今の退役の識別子の一覧と同じになるまでの一度きり（例外。`target_queries_use_the_primary_key`）。
  進み具合の数え上げ（同じ条件の `count(*)`）も、ジョブを始める・再開するときだけ。
- **1 件**：`primary` は記録の元がアイテムの元（`versions::original`）と同じか確認し、`fixed`（M20 段 7）は `item_version_inputs.blob_id` から
  `ledger::blob_by_id` で台帳のファイルを引きハッシュ一致を確認する。退役のキー（`anchors::retired_key`）のアンカーがあれば、記録の
  読み取りの記録（`DecodeStamp` の全体）が同じで、アンカーのファイルがあるときだけ結び付ける（書くトランザクションの中で
  `anchors::get` で再確認し、決めたあとに片付けられていれば、もう一度決めて作る）。なければ元を記録の識別子のデコーダで読み直す（音声は作業用の PCM へストリーミングで読み `files/<hash>.wav`、画像は `CodecSet::decode_with_path` で読み `files/<hash>.png`［M20 段 7］）、値の
  ダイジェストと封の読み取りの記録がバージョンの記録と同じなら（進捗はジョブが対象の数で送り、読みの回は送らない）、staging にコピーして照合し（音声は `anchor::verify_stream`、画像は `anchor::write`）、台帳のゲートを持って
  予告（`ledger::announce(…, 'place', job)`）→ `files/<hash>.<wav|png>` へ置く → 1 つのトランザクションで `ledger::register`・アンカーの行
  （退役のキー）・結び付け・予告の消去（`ledger::clear_pending`）・途中経過。結び付けは、同じアイテムのバージョンの入力のうちアンカーがなく、記録
  の元・形式・読み方・読み取りの記録が同じもの（戻したバージョンのコピーを含む）にまとめて `anchor_id` と記録の `anchor` を付ける：

  ```sql
  SELECT i.version_id, i.input, i.recorded
    FROM item_versions v JOIN item_version_inputs i ON i.version_id = v.id
   WHERE v.item_id = ?1 AND +i.anchor_id IS NULL;              -- バージョンの行は item_id の索引、入力はバージョンの行の主キー
  UPDATE item_version_inputs SET anchor_id = ?1, recorded = ?2
   WHERE version_id = ?3 AND input = ?4 AND anchor_id IS NULL;
  ```

  結び付ける入力がもうなければ（読んでいる間にゴミ箱を空にした）、アンカーの行も途中経過も書かず、置いたファイルと予告を片付ける
  （不変条件 5「参照されないアンカーはない」）。途中で落ちたら、開くときの `ledger::settle_pending` が片付ける（保存と同じ）。
- **移せないもの**（触らずに数える。結果の `left` に理由ごと）：`badRecord`（記録を読めない）・`noOriginal`（元が記録と違う・ない・
  バージョンがなくなった）・`missing`（元のファイルがない）・`noDecoder`（記録のリーダーがない）・`mismatch`（読み直した値・記録が違う）・
  `otherAnchor`（退役のキーに別の記録のアンカー）・`brokenAnchor`（移したアンカーのファイルがない）。エラー（読めない元など）は
  `failed` に数えて次へ進む。どちらが残っても、終わればフラグを置く（やり直しても同じになりうるので、開くたびに全件を走査して読み直さ
  ない。修正したあとは `retired --again`）。ディスクの空き・DB のエラーはジョブを失敗にし、フラグを置かない（次に開いたときにまた投入する）。
- **結果**（`result_json`）：`{v, ids, cursor?, anchored, linked, left?, failed}`。1 件ごとのトランザクションで途中経過に書き、一時停止の
  再開はカーソルの次から（数は引き継ぐ。組の退役の識別子の一覧が変わっていれば初めから）。中止は途中までの数を結果に残す。
- **数え上げ**（`retire::remaining_in`。kura-devtools の `retired --library <path>`）：DB を読み取り専用で開き、残っている対象を
  （記録の識別子, バージョンのファイルの状態）ごとに数え、先頭の 20 件（アイテム・バージョン）・フラグ・移したアンカーの数と大きさの合計・最後の移し替えの
  ジョブを出す（全件の走査。手動で実行する確認だけ。残りがあれば失敗で終わる）。段 10 で旧バージョンのリーダーを外す前に、利用者のライブラリで 0 を
  確認する。`--again` はフラグを消す（`retire::forget`）。
- **ディスク**：移したアンカーは元を全部読んだ f32 の WAV（ステレオ 44.1 kHz で 1 分あたり約 21 MB。5 分で約 106 MB。Ogg・AAC の元の
  10〜20 倍）で、編集した旧バージョンの音声の元ごとに 1 つ、ゴミ箱を空にして参照されなくなるまで残る。作業用の PCM を書く前に、要る量
  （形の上限のサンプル ＋ 16 MiB ＋ 余裕 1 GiB）より空きが少なければ `NoSpace` でジョブを失敗にする。

### 解析の読み書き（M11。`crates/kura-core/src/analysis/`）

- **取り出し**：`SELECT id, hash, ext, kind FROM items WHERE analysis_state = 'pending' ORDER BY imported_at DESC, id DESC LIMIT 16`
  （`idx_items_analysis_pending` だけを読む）。インスペクタで選んだもの（`request_analysis`）は ID で引いて先に解く。
- **計画**：画像は透過・色数・倍率（段 1）と、1 枚の画像で透過があるか 256 色以下ならスプライトの格子の推定（段 2）。音声は
  ラウドネス・ループ・無音・波形のレベル（最も細かいレベルはビンが 4,096 以下になるレベル、粗い方は 65,536 フレーム）。JPEG は
  読まずに形式から事実を書く（透過なし・色数は計測しない・ドット絵でない・1 コマ。`decoder` は NULL）。HEIC・HEIF は見出し
  （Platform の段の形。ImageIO が開くだけで展開しない `CGImage` のアルファの扱い）を読み、アルファを持つものだけを読んで
  ほかの画像と同じく解析し、ほかと見出しを読めないものは JPEG と同じく形式から書く（決定 15。見出しを読む前にも処理中のフラグを
  付ける）。動画・フォント・3D は `not_needed`。
- **結果のキー**：台帳の行 × 解析 ID（`UNIQUE(blob_id, analysis)`）。バージョンと正規の引数は列で、計画の要求と照合する。同じ内容の結果
  （計画の要求の ID・バージョン・正規の引数と、読み取りの記録 `kura.read`）がそろい、それを読んだデコーダ（事実の `decoder`）が今の組で
  その形式を読むもののどれかなら、読まずに使う。再現を保証しないデコーダの結果も「その環境で読んだ事実」として持ち、OS の更新
  では解き直さず、デコーダの識別子が変わったときだけ解き直す（`analysis.decoders`。戻したものは今の組にないデコーダで読んだ
  ものなので、結果を使い回さずに読み直す。テスト `a_decoder_change_rereads_instead_of_reusing_old_results`）。
- **書き込み**：16 件か 500 ms ごとに 1 つのトランザクションで、アイテムごとに
  `UPDATE items SET analysis_state = ? WHERE id = ? AND hash = ? AND analysis_state = 'pending'` が 1 行変えたときだけ、
  `blob_id` をそのトランザクションの中で `blobs.hash` から引いて、結果（`ON CONFLICT (blob_id, analysis) DO UPDATE`）と
  事実（`ON CONFLICT (blob_id) DO UPDATE`）を書き、今の計画にない解析の行を消す。読まずに作ったときは、事実の読み取りの
  記録の列（decoder・reproducible・value_digest・env）を変えない。
- **波形のレベル**：結果の行は `output` が NULL（`output_len`・`digest` だけ）で、内容は `peaks/ab/<hash>.peaks`（kura-peaks バージョン 1。
  `/peaks` でそのまま配る）。DB に書く前に置く（書き込みが失敗してもファイルが残るだけ。次に解くときに置き換える）。
- **投影**：`facts_v`（投影のバージョン）か `pixel_rule`（ドット絵の判定のバージョン）が古い行は、読み直さずに結果の表から作り直す
  （`media_facts` を `blob_id` の順に 500 件ずつ。`state = 'ok'` の行だけ。読み取りの記録 `kura.read` のない JPEG・HEIC・HEIF は
  形式から）。古い行を探すのは、計画の指紋の投影のバージョン・ドット絵の
  規則が変わって起動のスレッドが作り直しのフラグ（settings の `analysis.reproject`）を置いたときだけで、作り直し終えたら消す
  （途中で止めたらフラグは残り、次の実行で初めから探す）。ふだんの起動・ジョブは事実の表を走査しない。
- **失敗**：事実の行に `state = 'failed'` と `error_code` を書き、items は `failed`。計画・デコーダの指紋が変わるか、利用者が要求する
  （`retry_analysis`：`failed` を `pending` に戻す）まで解き直さない。ただし M13 より前のバージョンで `too_large` になった音声は、
  更新のあと一度だけ `pending` に戻す（settings の `analysis.retry`。下の「一度きりの全件の走査」）。見積もりが
  min(予算/2, 1 GiB) を超えるものは、予算を確保せずに `too_large`：画像の見積もりは値の 2 倍＋デコーダの作業領域。音声は値を
  持たずにストリーミングで解き（M13 段 2）、見積もりは実際に読む段のデコーダのストリームの作業領域（リーダーが持つ埋め込みの画像などを含む）＋
  窓 2 つ＋結果＋ダイジェストで長さによらない（`analysis::job::estimate_stream`）。形を読む前にも、段ごとにその段で形を読む
  分（ファイル全体を読む MP3・AudioToolbox は長さ）を確保し、上限を超えれば `too_large`。音声の `too_large` は、`Limits` を
  超える長さ（48 kHz で 3 時間）と、見積もりが上限を超えるもの（多チャンネルの窓・巨大な埋め込みの画像など）だけ。
  中止・一時停止・強制終了（電源断・ほかの部品の異常終了を
  含む）では、書くまでは `pending` のまま。ただし OS のデコーダ（Platform の段）を通りうる形式（コーデックセットにその形式の Platform の
  デコーダがあるもの。アプリのコーデックセットでは HEIC・HEIF の見出しと AVIF・TIFF・BMP、固定の段が先に読む PSD・WAV・AIFF・Ogg・Opus・m4a・AAC）を
  読んでいる 1 件は、固定の段が読んでいても、読む前にコミットした処理中のフラグ（settings の `analysis.inflight`）が残るので、強制終了でも
  次にジョブが動いたときに `failed`（`crashed`）になる（フラグは落ちたのか止められたのかを見分けず、どの段が読むかも読む前には分からない。
  `retry_analysis` で戻せる。M11 の確認 C1）。
- **一度きりの全件の走査**（例外）：計画の指紋が変わった種類を戻す `UPDATE items … WHERE kind = ? AND analysis_state IN ('ready','failed')`
  と扱いが変わった形式を戻す `UPDATE items … WHERE lower(ext) IN (…) AND analysis_state IN ('ready','failed')`（決定 15 の更新で、
  形式から書いていた HEIC・HEIF を一度だけ見直す）、デコーダの指紋で戻す `UPDATE … WHERE … hash IN (SELECT b.hash FROM media_facts f JOIN blobs b …)` は全件を走査する
  （指紋が変わったときだけ。10 万件で約 70 ms）。投影の古い行を探す `stale_facts`（`media_facts` を主キーの範囲で読み、残りの
  条件で絞る）も、古い行がなければ表の終わりまで読む（作り直しのフラグがあるときだけ。8 万行で約 3〜7 ms）。M13 段 2 の一度きりの解き直し（`store::retry_once`）の
  `UPDATE items … WHERE kind = 'audio' AND analysis_state = 'failed' AND hash IN (SELECT b.hash FROM media_facts f JOIN blobs b …
  WHERE f.state = 'failed' AND f.error_code = 'too_large')` も `media_facts` を全件走査する（settings の `analysis.retry` のバージョンが
  上がったときだけ。フラグを置いたあとの起動では走査しない）。テスト `sync_plan_reset_is_a_one_time_full_scan`。

### サムネイルの作り直し（M11。`crates/kura-core/src/media/`）

- **取り出し**：`thumb_state = 'pending'` を新しい順に 64 件（`idx_items_thumb_pending`）。pending がなくなったら `stale` を新しい順に
  （`idx_items_thumb_stale`）。疑わしいもの（settings の `thumbs.suspects`）があれば、それを先に 1 件ずつ。
- **書き込み**：64 件を 1 つのトランザクションで、`UPDATE items SET … thumb_state = ?, thumb_rev = thumb_rev + ? … WHERE id = ? AND hash = ?`。
  作れたら ready で `thumb_rev` を 1 上げる。作り直し（stale）を作れなかったときは、前の画像のまま ready に戻す（rev は変えない）。
  読んだメディア情報は空の列だけ埋める。
- **作り方の指紋**（`media::route::sync_plan`。ライブラリを開くとき、ジョブを動かす前）：settings の `thumbs.plan` と今の作り方を
  形式ごとに比べ、変わった形式の拡張子の `ready` を `stale`、`failed` を `pending` にする。
- **一度きりの全件の走査**（例外）：この 2 つの `UPDATE items … WHERE thumb_state = 'ready'（'failed'） AND lower(ext) IN (…)` は
  `ready`・`failed` に索引がないので全件を走査する（指紋が変わったときだけ。M10 の seed 10 万件で 46,860 件を stale にして 71 ms。
  テスト `plan_updates_scan_items_only_when_the_plan_changes`）。

### 事実で引く（M11）

- 事実の条件は `i.blob_id IN (SELECT f.blob_id FROM media_facts f WHERE …)` の形にする（部分索引から台帳の行の ID の集合を作り、
  `idx_items_blob` で items を引く。EXISTS の相関した問い合わせにしない。M11 は `i.hash IN (SELECT b.hash … JOIN blobs b …)` で、
  M12 の 0010 で整数のキーにした）。
- 検索の実効値は「設定 ?? 自動」：ドット絵は `asset_settings.pixel_art` があればそれ、なければ `media_facts.pixel_art`。
  どちらもない（未解析か、解析しても材料が足りず NULL）ものは決まっていないので、`:あり`・`:なし`・`!=` のどれにも入れない
  （表示の実効値は「?? 偽」で偽にする。上の「一覧の取得」。テスト `pixel_art_search_follows_the_effective_value_of_the_asset_panel`）。
- アニメも「設定 ?? 事実」（M11 のユーザーの決定 16）：`asset_settings.grid_json` の格子があればアニメ、なければ
  `media_facts.frame_count` が 2 以上。`アニメ:あり` は `i.id IN (格子のあるアイテム) OR i.blob_id IN (… frame_count > 1)`、
  `アニメ:なし` は `i.blob_id IN (… frame_count <= 1) AND i.id NOT IN (格子のあるアイテム)`（AND の中ではコマの側を事実の
  部分問い合わせにまとめる）。格子のあるアイテムは `asset::grid_items_sql`（`grid_json` がバージョン 1 の JSON。壊れたもの・未対応のバージョンは
  素材の欄と同じく格子なし。バージョン 1 の中の欄の欠け・未知の欄までは SQL で見ない：ライター `asset::set_settings` はバージョン 1 のそろった形
  だけを書く）で、`asset_settings` を索引なしで読む（変えたアイテムにだけ行があるので小さい。items は主キーで引き、
  走査しない。テスト `anim_search_follows_the_effective_value_of_the_asset_panel`・`anim_conditions_find_items_without_scanning_them`）。
  ドット絵・アニメと同じ AND の種類の条件は `+i.kind` にする（種類の索引で画像を全部たどらない。10 万件で、種類の索引を使うと
  `種類:画像 アニメ:あり` 27 ms・`種類:画像 ドット絵:あり` 22 ms、使わなければ 7.7 ms・3.2 ms。一致が 6 万件を超える
  `種類:画像 ドット絵:なし` は 84 ms から 96 ms に延びたが、下の広い条件として M12 で直した。ADR-166）。
- 2 のべき乗は列を持たず、`width & (width - 1) = 0` のビット演算で求める。
- まだ解析していないもの・計測できない値は、肯定・`!=`・大小の比較のどれにも入れない（除外だけが含む。docs/search-query.md §4）。
  色数の打ち切りの 257 は、結果が決まる比較（`>`・`!=` は 256 以下、`>=` は 257 以下の値）のときだけ入れ、ほかは
  `f.colors < 257` を足して除く。
- 一致が 6〜9 万件の広い条件（`透過!=あり`・`ドット絵:なし`・`アニメ:なし`・`-透過:あり` など）は、M11 の形（数万件の 32 バイトの
  ハッシュで items を引く）では 10 万件で 43〜114 ms かかった。M12 で items に台帳の行の ID（`blob_id`。0010）を持たせ、事実の集合を
  整数のキーで引く形にした（M11 のユーザーの決定 17。ADR-166）。同じ機械・同じ seed で、広い条件の一覧は 44〜103 ms から 27〜37 ms、
  狭い条件も 0.7〜12 ms から 0.3〜9.8 ms になった（`bench query --fake-facts` の 26 の条件）。
- ⌘K の件数（`query::check_db`）は、種類ごとの件数と「未解析 N 件」を読み取りの接続 2 つで同時に数える（どちらも広い条件で
  30 ms 前後かかり、順に数えると和で 50 ms を超える。結果は 1 つの接続で順に数える `query::check` と同じ。`check_db_matches_check`）。
  広い条件で 25〜40 ms（M11 の形で 53〜127 ms）。

### ユニットの集計

set ユニットの件数・合計時間・種類は表示のたびに集計してよい（数百件程度）。遅くなったら `units` に集計列を追加し、トリガーで更新する。

### 遅くなったら

10 万件超でタグ検索が 50ms を超えるようになったら、起動時に「タグ ID → アイテム ID の Roaring Bitmap」をメモリに作り、集合演算で絞り込む方式を追加する（DB はそのまま正本）。

## 5. マイグレーションの適用方法（M11。`crates/kura-core/src/db/migrate.rs`）

`Library::open` が `Db::open_with` で適用する。バージョンは `PRAGMA user_version`（適用したマイグレーションの数）。その前にライブラリのロック
（`library.lock`。§1）を取り、ほかのアプリが開いていれば以下のどれもせずに `LibraryInUse` で拒否する（M12）。

1. **DB の方が新しい**（バージョンがこの Kura の知るより大きい）なら、適用せずに開くのを失敗にする。
2. **空き容量の確認**：未適用のマイグレーションがある既存の DB（バージョン 1 以上）では、まず要る空きを DB の大きさ（ページの数 × ページの大きさ）
   から見積もり（`library::upgrade::space_needed`：バックアップ 1 ＋ 作り直す表を DB の中と WAL に 1 つずつで、DB の 3 倍 ＋ 64MiB）、
   ボリュームの空き（アプリが渡す。macOS は kura-mac の `volume_capacity` の「使用可能」）が足りなければ、バックアップも取らずに拒否する
   （`UpgradeError::NoSpace`。ライブラリは変えない）。10 万件の seed（DB 51.8MB）で測った増え方の最大は 119.6MB（DB の 2.31 倍：
   バックアップ 51.8MB、DB の伸び 34.1MB、WAL の伸び 33.7MB）で、見積もり（約 222MB）に収まる。
   **適用する前のバックアップ**：続けて、書き込みの接続から backup API で
   `backups/library-YYYYMMDD-HHMMSS.sqlite`（いつもの名前・DELETE モード）へ一度にコピーし、7 個の保持に乗せる。
   失敗したら（空き容量など）適用せずに開くのを失敗にする。新しいライブラリ（バージョン 0）では作らない。書きかけの一時ファイルは
   `.<名前>.<プロセス ID>-<通し番号>.part` で、同じ秒に同じライブラリを開くほかのプロセスと取り合わない。同じ秒の名前の
   バックアップがあってバージョンが違えば（同時に開いた別のプロセスが、先に適用する前の内容を残してから適用し始めた）、それを置き換えない。
3. **適用する**：1 つずつ、それぞれ 1 つのトランザクション（`BEGIN IMMEDIATE`）で適用する。トランザクションの中でバージョンを読み直し、
   すでに適用されていればスキップし、1 つ前のバージョンでなければ拒否する（別のプロセスが同じライブラリを同時に開くと、バージョンを読んでから適用するまでの
   間に先に適用していることがある。再適用してバージョンを下げない。テスト `a_migration_another_connection_applied_is_skipped_without_lowering_the_version`）。
   - `Plain`：そのまま適用する。
   - `Rebuild`（ほかの表から参照される表の作り直し。0007）：トランザクションの中からは拒否する。トランザクションの外で `foreign_keys` を
     切り（読み直して確認する）、`BEGIN IMMEDIATE` → SQL → `PRAGMA foreign_key_check` → 違反がなければバージョンを上げてコミット。
     違反があるときだけいったん戻し、適用する前からあった違反と比べ（同じ行の数も比べる）、新しい違反があれば適用しない。
     前からの違反だけなら再適用して警告を残す。成功しても失敗しても `foreign_keys` を戻す。事前の確認はしない（10 万件で約 160ms を省く）。
   - 作り直しの SQL は「新しい表を作る → 移す → 古い表を DROP → 新しい表を RENAME」。古い表を先に改名しない。
4. **WAL を空にする**：1 つでも適用したら `PRAGMA wal_checkpoint(TRUNCATE)`（しないと次に開くときに WAL を読み直す）。
5. 適用できなかったら、失敗したマイグレーションのトランザクションは戻り、それより前に適用したものは残る（バージョンはそこまで上がる。
   0007・0008 が通って 0009 で失敗すればバージョン 8）。理由は `CoreError::Upgrade`（新しいバージョン・空き容量・バックアップ・適用する失敗）の
   言葉で返す。適用する失敗の言葉は、1 つも適用していなければ「前のバージョンのまま」、途中のバージョンまで適用していれば「途中のバージョン（スキーマ N）まで
   適用したので前のバージョンの Kura ではもう開けない・原因を取り除いて開き直すと続きを適用する・適用する前のバックアップが backups にある」と
   言う（`UpgradeError::Apply` の `from`・`reached`）。新しいライブラリ（バージョン 0 から適用する。`library_create`）は「新しいライブラリを
   作る途中で止まりました。開き直すと続きを適用します」と言う（前のバージョンの Kura も適用する前のバックアップもないので、前のバージョン・途中のバージョンの
   言葉は使わない。作りかけの DB は上がったバージョンのまま残り、同じ場所を開く・作ると続きを適用する。M11 の確認 C3）。SQL の本文は言葉に入れず（SQLite の言葉と位置だけ。`CoreError::short`）、
   ログに全文を残す（テスト `a_late_failure_says_the_library_is_now_at_a_middle_version`）。アプリはこれを `AppError` の code
   `LibraryTooNew`・`NoSpace`・`BackupFailed`・`UpgradeFailed` にし、`library_open` は失敗として、`library_restore` は
   `error` に入れて返す（docs/architecture.md §3）。開く前に適用するかどうかは `library::needs_upgrade` で分かる。
6. **通知**：適用し始めたら（空きの確認の前）`UpgradeEvent::Started`、終わったら `Finished`、適用できなかったら `Failed` を、
   アプリが渡した受け手（`library::UpgradeHooks`）に通知する。アプリはイベント `library://upgrade` にしてフロントへ送り、フロントは
   300ms を超えたら「ライブラリを更新しています」を出す。新しいライブラリ・適用するものがないとき・新しいバージョンの DB では通知しない。
   開いたことのログ（「起動から前回のライブラリを開くまで」「起動から最初のタイルの詳細を返すまで」）に `upgraded`（この起動で
   新しいバージョンにした）と `upgrade_ms` を付け、更新後の初回を NFR-01 の外として 2 回目以降と分けて記録できるようにする。
7. アプリの中では `quick_check`・FTS の照合・VACUUM をしない。照合はテストと `kura-devtools bench migrate` で行う。
8. アプリはライブラリを開く・作る・戻すを 1 つのロック（`AppState::opening`）で順に行う。起動の restore と開く操作が重なっても、
   新しいバージョンにするのとその前のバックアップは 1 回だけ（2 回目は適用し終えたバージョンを開く。src-tauri の
   `opening_the_same_library_in_parallel_upgrades_once`）。別のプロセス（Kura を 2 つ動かした・開発版と本番版）が同じライブラリを
   開くのは、M12 からライブラリのロック（§1）が 2 つ目を `LibraryInUse` で拒否する（`a_library_held_by_another_app_is_refused_before_anything_happens`）。
   flock が使えないファイルシステムでロックなしに同時に開いたときは、3 の読み直しとバックアップの一時ファイルの名前で、どちらも
   開け、バージョンは下がらない（`two_processes_opening_the_same_library_at_once_both_open_and_keep_the_version`。スレッドごとの接続と
   ロックなしの開き方で代わりに確認する）。遅れた側は、先の側の適用している途中のバージョンから適用する前のバックアップを作ることがある
   （秒が同じなら作らない）。

**10 万件の時間**（2026-10-20、M4 Max、同梱の SQLite 3.53、ページキャッシュは温まった状態、ほかの作業でロードアベレージ 9〜12。
`bench migrate --runs 3`。開くところから数えた時間）：

| 元の DB | バックアップ | 0007 | 0008 | 0009 | TRUNCATE | 開くまでの合計 | 適用したあと | 2 回目に開く |
|---|---|---|---|---|---|---|---|---|
| seed 10 万件（スキーマ 6、51.8MB ＋ WAL 10MB） | 47〜49ms | 711〜738ms | 1.1〜1.2ms | 0.2〜0.3ms | 0.8〜2.6ms | 764〜792ms | DB 85.9MB・WAL 0 | 1.9〜2.2ms |
| 合成 10 万件 `--history`（再生の記録 20 万・エントリ 1 万・取得元 1 万、60.1MB） | 52〜62ms | 751〜779ms | 1.0〜1.1ms | 0.3ms | 0.6〜0.7ms | 807〜839ms | DB 95.9MB・WAL 0 | 1.8〜2.0ms |

どちらも、すべての表の行数が適用する前と同じ、`foreign_key_check` が空、FTS の照合（rank=1）と `quick_check` が ok、台帳と items が
1 対 1（10 万行）だった。更新後の初回の起動にだけ載る一度きりの作業で、NFR-01 の外として別に記録する（2 回目以降は 1.5 秒を保つ）。

確保器を入れたあとのコミット（fbd7580。ロードアベレージ 3.4〜7）で、seed 10 万件を再計測した（`bench migrate --runs 3`）：開く処理の全体
713〜715ms（バックアップ 42〜43ms、0007 667〜671ms、0008 1ms、0009 0.2ms、TRUNCATE 0.7ms）。21 表の行数 504,767 が適用する前と同じ、
`foreign_key_check` が空、FTS の照合と `quick_check` が ok、台帳と items が 1 対 1。アプリで更新後の初回を開くと、起動から最初の
タイルの詳細を返すまで 1.39〜1.43 秒（うち更新 0.86〜0.90 秒：適用する前の確認とバックアップ約 0.15 秒・0007〜0009・TRUNCATE。
ログの `upgrade_ms` で、`MigrationReport::total_ms`）、更新直後の 2 回目は 0.39 秒だった（docs/requirements.md の NFR-01）。
サムネイルの作り方の指紋で 46,860 件を stale にする 71ms（§4「サムネイルの作り直し」）は、DB を開き終えたあとに起動のスレッド
（`media::prepare_on_open`）で最初のタイルの詳細と並んで動くので、更新の時間には入らない。

M20 段 7 の `0018_fixed_inputs` を足したあと（2026-12-20、M4 Max、release、`bench migrate --items 100000 --history --runs 3`）：
`0018_fixed_inputs` 単体は **0.420〜0.429 ms**（0.42〜0.43 ms）、スキーマ 6 → 18 の合計は **1,008〜1,030 ms**（バックアップ 53.0〜54.3 ms、
2 回目に開く 2.40〜2.60 ms、適用したあと DB 95.94 MB・WAL 0、726,484 行、台帳 100,000 行、`foreign_key_check` 0 件・FTS ok・`quick_check` ok）。
