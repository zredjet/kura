> [← docs/editing.md（編集エンジン仕様・目次）](../editing.md)

## 26. 機械学習による選択と非破壊切り抜き（M26 の計画）

M26 段 2 以降で作る機械学習機能（第 1 弾：被写体選択・人物選択・非破壊「背景を削除」、および将来の Core ML 機能へ拡張可能な固定素材基盤）の仕様（2026-12-25 策定・利用者承認 D1〜D5、ADR-249 (3)・ADR-250・ADR-272）。台帳の正本は `docs/data-model.md` §3・§4、ワーカーと IPC は `docs/architecture.md` §3・§7、画面の正本は `docs/design.md` §3.1、確認用モックは `docs/design/mockups/ImageMlSubject.html`。

### 26.1 境界原則と生成器一覧（D1：案 M-A）

- **`kura-engine` の完全非接触（ADR-249 (3)）**：`kura-engine` は OS・Apple Vision・Core ML を一切知らず、M26 で新規操作・スキーマ変更・ゴールデン変更を一切行わない。ML の計算は `kura-mac`（別プロセスワーカー経由）で 1 回だけ実行し、結果を決定的な `Gray8` PNG 固定素材（`blobs`）として保存し、文書 JSON は既存の `InputRole::Fixed { hash }` のみで指す。文書 JSON に OS 版・ANE/GPU 装置名・推論時刻を一切含めないため、同一文書と固定素材からは別 Mac・OS 更新後・Linux CI のどこでも 1 ビット完全一致で描画・バージョンの復元できる。
- **第 1 弾生成器（macOS 26 Apple Vision 標準 API・同梱モデル 0 MB・新規外部クレート 0）**：
  - `vision.foreground/1`：`VNGenerateForegroundInstanceMaskRequest` を `VNImageRequestHandler(cgImage:orientation:.up)` で実行し、`obs.allInstances` が非空なら `obs.generateScaledMaskForImage(forInstances: obs.allInstances, from: handler)` で入力等倍 `(w, h)` のマスクを取得する。`OneComponent32Float` 読出時は **`v.isFinite` 防御**（非有限値・`NaN` は `0`）と `0.0..=1.0` クランプのうえ `UInt8((clamped * 255.0).rounded())` で `Gray8` 化する（`OneComponent8` 出力もそのまま受容する）。
  - `vision.person/1`：`VNGeneratePersonSegmentationRequest`（`qualityLevel = .accurate`・`outputPixelFormat = kCVPixelFormatType_OneComponent8`）を実行し、出力 `CVPixelBuffer`（`mw × mh`、複数人物統合。`mw == 0 || mh == 0` は即エラー拒否。macOS 26 実機では人物不在画像でも外周に `1..4 / 255`［`< 2%`］の微弱な sigmoid 残留ノイズが出るため、Swift 側で最大画素値 `maxVal < 128`［信頼度 50% 未満］は未検出 `Empty` とみなし、検出時は全画素のソフト `0..255` アルファ値を無改変のまま保持する）をワーカー内の Rust **純整数凍結双線形補間**（x86_64／arm64 1 ビット一致）で入力厳密等倍 `(w, h)` の `Gray8` へ拡大・縮小する：
    - 出力画素 $(x, y) \in [0, w) \times [0, h)$ に対し、符号付き 64 ビット整数分子 $n_x = (2x + 1) \cdot mw - w$（分母 $2w$）を $[0, 2w(mw - 1)]$ へクランプし、整数添字 $x_0 = \lfloor n_x / (2w) \rfloor$・$x_1 = \min(x_0 + 1, mw - 1)$・重み $f_x = n_x \bmod (2w) \in [0, 2w)$ とする（$y$ も $2h$ で同様に $y_0, y_1, f_y$）。4 近傍値 $p_{00}, p_{10}, p_{01}, p_{11} \in [0, 255]$ から $S = p_{00}(2w - f_x)(2h - f_y) + p_{10} f_x (2h - f_y) + p_{01}(2w - f_x) f_y + p_{11} f_x f_y$（`u128` 非オーバーフロー）を算出し、$\text{out} = \lfloor (S + 2wh) / (4wh) \rfloor \in [0, 255]$（四捨五入・half-up）とする。
  - **入力色空間と画素形式変換**：`Graph.working_color_space` が `DisplayP3` なら `CGColorSpace.displayP3`、`Srgb` なら `CGColorSpace.sRGB` を使用する。`working_color_space == None` のときは入力画像の `meta.icc` から既知プロファイル（Display P3 判定）を解決し、それ以外は `sRGB` へフォールバックする。16 ビット（`Rgb16`/`Rgba16`/`Gray16`/`GrayA16`）は `down16`、グレーは `r = g = b = y`、`Indexed8` はパレット展開してストレート `Rgba8` 化したのち、Swift／Vision 受け渡し用に `r' = round(r * a / 255)` 乗算済み `Rgba8`（`CGImageAlphaInfo.premultipliedLast`）へ変換する。
- **拡張予約（②〜④）**：将来の ② 内容に応じた修復（`coreml.lama/1`）・③ クリック選択（`coreml.sam2/1`）・④ 高品質切り抜き（`coreml.birefnet/1`）も、同一のワーカーワイヤ規約と `edit_ml_assets` 由来表へ `generator` 識別子と正規 `params_json` を追加するだけで統合できる。
- **対象範囲と未検出の扱い**：
  - 対象は 1 コマ静止画のみ（最大辺 `16,384 px`・最大画素数 `64,000,000`［64MP］）。複数フレーム（アニメ）・音声エディタ・ロック中対象（祖先グループロック `is_effectively_locked` を含む）・`SelectionTransform` は理由付きで無効化・拒否する。
  - 検出インスタンス 0 件、出力 `Gray8` マスクが全画素 `0`（`nonZeroPixels == 0`）、または `vision.person/1` で最大画素値が `128` 未満（`< 50%`：人物不在画像に対する Apple Vision `.accurate` の `< 2%` シグモイド底雑音を弾く閾値。`>= 128` 検出時は `0..255` 軟調アルファを無改変のまま保持する）のときは `Empty`（未検出）として扱い、`blobs` や文書・選択範囲を一切汚さず「被写体が見つかりませんでした」／「人物が見つかりませんでした」と案内する。

### 26.2 別プロセスワーカー `--kura-ml-worker`（D2：案 W-A）

Vision／Core ML のテンソル確保は Rust の `ReturningAllocator` の外で行われ、推論中の途中中断 API も持たない（ADR-250 (2)）。そのため、`--kura-svg-worker`（§9.5・ADR-164）と同型の別プロセスワーカー `crates/kura-core/src/ml_worker/` で推論を完全隔離する。

- **起動と同時実行上限**：`src-tauri/src/main.rs` は `kura_core::ml_worker::is_worker_invocation()`（引数 `--kura-ml-worker` のみ）を検知すると Tauri もログも起動せず `ml_worker::serve(&kura_mac::ml::VisionMlBackend, ALLOC.meter())` を実行して 1 リクエスト処理後に即終了する。プロセス終了時に macOS が Vision／ANE／Metal メモリを 100% 回収する。**同時実行する ML ワーカーは常に最大 1 本**（実行中の重複要求は `Busy` で即拒否）。
- **24MP 受け渡し（一時ファイル方式）**：24MP `Rgba8`（96 MiB）を標準入力パイプへ流すと 2 倍のメモリ複写が生じるため、親は `library.layout().staging_dir()` 配下に呼び出しごとの専用ディレクトリ `ml-<pid>-<seq>/`（パーミッション `0700`）を作成し、そこへ乗算済み `Rgba8` 生バイト列 `input.raw` を書き出して親側の一時バッファ（実メモリ）を解放してからワーカーを起動する。
  - 親→子（`stdin`・長さ付き JSON ヘッダ、上限 64 KiB、ワイヤプロトコル v2［M32b-1・ADR-288］）：`{ protocol: 2, stamp, generator, params, width, height, colorSpace, inputPath, outputPath, deadlineMs, outputKind?, modelDir?, maskPath?, embeddingDir? }`（Vision 時は任意項目省略可、`outputKind` 既定 `"maskGray8"`、旧 `protocol: 1` は `Foreign` 拒否）。
  - 子は `build_stamp`（`core` 版・`engine` 版・`profile`・`arch`・`protocol: 2`）を照合し、未実装生成器および未対応 `outputKind` をパス検査・確保より先に `Unsupported` 拒否した上で、`AllocMeter` 上限 **`max(input_bytes + w * h, w * h * 3) + 64 MiB`**（64MP でも `input_buf` 解放後の `Raster`＋PNG 符号化が枯渇しない式）と `exit_after(deadline + 2s)` 自発終了（終了コード `75`）を設定、`symlink_metadata` および開いた `File` fd 上の `metadata().file_type().is_file()` による非シンボリックリンク通常ファイル検証と `inputPath` の厳密バイト長（`w * h * 4`）を検証して推論を実行する。**Vision 完了直後に `input_buf` を明示 `drop()` してから** `Gray8` `Raster` 構築と `CodecSet::pinned().encode_bytes(&val, "png", &json!({}), &NoMonitor)`（`PngCodec` `png-kura-enc/1`）による決定的 PNG 符号化を行い、`outputPath`（親フォルダの `symlink_metadata` 通常ディレクトリ検証＋`OpenOptions::create_new(true).mode(0o600)`［POSIX `O_CREAT | O_EXCL`：既存ファイルおよび壊れリンクを含むシンボリックリンク非追従を `kura-core` 内の `#[cfg(target_os)]` ゼロで保証］）へ書き出す（親側も `output.png` 読込時に `symlink_metadata` と開いた `File` fd の `is_file()`・サイズ上限を再検証し、台帳登録 `ml_assets::register_png` は登録時に 1 回だけ完全 PNG 復号＋画素形式［`Gray8` / `Rgba8`］検証、キャッシュヒット時はストリーミング BLAKE3＋ヘッダのみ `shape_path` 形式・寸法検証を行う）。
  - 子→親（`stdout`・長さ付き JSON 応答、上限 64 KiB）：`{ stamp, status: "ok" | "empty" | "error", width, height, nonZeroPixels, osVersion, computeDevice, elapsedMs, outputKind?, bbox?, errorCode?, message? }`（`MaskGray8` 応答での予期せぬ `bbox` は親側で拒否する）。
- **中止・時間上限・一時ファイル掃除・NFR-17 予算・エラー層対応**：
  - 親は `tools::run_binary_kill`（環境変数消去・新プロセスグループ・`tools::spawn` ロック・`mon.canceled()` ポーリング・既定上限 `deadline = 30s`［初回 ANE 準備と M1 相当 24MP を見込む］）で実行し、ユーザー中止（`edit_cancel_ml`）・時間切れ時にプロセスグループごと即 `SIGKILL` して確実に `wait()` 回収する。
  - RAII ガード `TempDirGuard` が正常・エラー・中止・パニック全経路で `staging/ml-<pid>-<seq>/` を即削除する。親自体が `SIGKILL` された場合も次回ライブラリオープン時の **`library::integrity::clean_staging`** で確実回収される。
  - **親側 NFR-17 予算保持**：親は `input.raw` 生成前に `MemoryBudget`（`Class::Interactive`）で親側ピーク枠（`w * h * 4` 抽出枠＋`w * h` 出力 PNG デコード枠＝24MP 時 `120 MiB`）を事前予約し、**ワーカー終了および `output.png` の読込・デコード完了まで予約を保持**してから解放する（他ジョブとの予算競合による過確保を防止）。予約超過時はワーカーを起動せず、エンジン／ワーカー層の `EngineError::Limit` を `editor::ml`／IPC 層で総予算超過は `EditorError::TooLarge`（IPC `TooLarge`）、一時的な空き不足や重複実行は `EditorError::Busy`（IPC `Busy`）へ一貫対応付ける。
- **Linux CI と異常系テスト**：`MlMaskProvider` トレイト（本番 `ProcessMlMaskProvider`／単体テスト用インプロセス偽実装）と OS 非依存テストバイナリ `crates/kura-core/src/bin/kura-ml-worker.rs`（決定的合成マスク＋テスト用異常注入モード：遅延中止・時間切れ・異常終了・破損 JSON・未検出）を用意し、Linux CI でも全隔離・台帳・GC・エディタテストを回す。

### 26.3 固定素材台帳 `edit_ml_assets`・`edit_ml_asset_keys`・ピン保護・GC（D3：案 L-A）

- **SQLite マイグレーション `0019_ml_assets.sql`（Plain DDL）**：
  - 主表 `edit_ml_assets(id PRIMARY KEY, blob_id NOT NULL REFERENCES blobs(id), generator, params_json, input_digest BLOB(32), os_version, compute_device, created_at, UNIQUE(input_digest, generator, params_json))`＋索引 `idx_edit_ml_assets_blob(blob_id)`。
  - 子表 **`edit_ml_asset_keys(asset_id INTEGER NOT NULL REFERENCES edit_ml_assets(id) ON DELETE CASCADE, input_key BLOB(32) NOT NULL, PRIMARY KEY (asset_id, input_key)) WITHOUT ROWID`**＋索引 **`idx_edit_ml_asset_keys_key(input_key, asset_id)`**。
  - **2 段分離の理由**：① 露出微調整前後など異なる `input_digest` から 1 バイト同一のマスク PNG（同一 `blob_id`）が生じうるため `blob_id` を非一意とする。② 同一 `input_digest`（同一画素）であっても構造指紋 `input_key` が異なる複数レイヤー・別文書がキャッシュヒットした際、単一 `input_key` 列を上書きすると片方が偽 `stale` 化するため、子表 `edit_ml_asset_keys` への `INSERT OR IGNORE` で多対一に同時新鮮保持する。
  - `library::ledger::REFERRERS` へ `("edit_ml_assets", "blob_id", "id")`（7 表目）を登録する。これにより、選択範囲状態（まだ下書き `edit_draft_blobs` へ入っていない段階）やセッション Undo 履歴のみが保持する ML マスクでも常時 `unreferenced == 0` を満たす。
- **キャッシュ再利用・O(1) 鮮度判定・同一 `blob_id` 異 `generator` 解決規則**：
  - `input_digest` は対象入力画像の正規 `Value::digest()`（32B）。推論前に `(input_digest, generator, params_json)` で `edit_ml_assets` を索引検索し、既存行かつ `blobs` 存在なら推論をスキップして既存 `blob_id` を即時再利用し、`INSERT OR IGNORE INTO edit_ml_asset_keys (asset_id, input_key)` で現 `input_key` を 1 文追記する。
  - `input_key` は対象入力ポートの構造指紋（`Plan::fingerprint`＋配置 `(body_offset, prev_dims)` の BLAKE3、32B）。`build_layer_tree` の `LayerSummary` 構築時は `idx_edit_ml_asset_keys_key`＋`idx_edit_ml_assets_blob`（＋セッション内キャッシュ `st.ml_meta_cache`）で **`EXISTS(SELECT 1 FROM edit_ml_assets a JOIN edit_ml_asset_keys k ON k.asset_id = a.id WHERE a.blob_id = ?1 AND k.input_key = ?2)`** を **O(1)（~0.01 ms・画素描画 0）** で照合し、`ml_mask_stale: bool` を返す（NFR-11 劣化ゼロ）。
  - **同一 `blob_id` 異 `generator` 解決規則**（単一人物写真で `vision.foreground/1` と `vision.person/1` が偶然同一マスク PNG を生成した場合等）：① 新鮮時（`ml_mask_stale == false`）は `(a.blob_id = ?1 AND k.input_key = ?2)` に一致する行の `generator`（複数一致時はセッション内記録→`ORDER BY a.created_at DESC, a.id DESC LIMIT 1`）を採用、② `stale` 時はセッション内で対象レイヤー／マスクへ直近適用した `generator` を優先し、セッション再開後など未記憶時は `SELECT generator FROM edit_ml_assets WHERE blob_id = ?1 ORDER BY created_at DESC, id DESC LIMIT 1` の決定的タイブレークで解決する。
- **開中セッション保護（`Library` RAII `BlobPin`）・ロック階層・3 経路回収（`missing == orphan == unreferenced == 0` ＆ 未参照由来行 `0`）**：
  - **Pin-before-commit**：`Library` にインメモリの参照カウンタ保護口 `pin_blob(hash) -> BlobPin`（`Drop` で自動解除）を設け、新規 ML ブロブ登録時は **DB 登録トランザクション開始前（または同一 `ingest_guard` 保持中）に `BlobPin` を先行取得** することで、登録直後の隙間での並行 `empty_trash` / `JobKind::Gc` による誤 sweep を原理的に排除する。`Editor` の `SelectionState`（`current`・`provisional`・`undo_stack`・`redo_stack`）および `EditSession`（`fixed_pool`・Undo/Redo 履歴）が保持する全 ML 固定素材ハッシュをピン保護する。
  - **デッドロック防止ロック階層（凍結）**：`Editor::close` はセッションロック（`State` ロック）を解放した **外** で `BlobPin` を drop し、すべての DB／台帳経路で単方向順序 **`ingest_*`（`ingest_guard` / `ingest_exclusive`）→ `BlobPin` ロック → `Db::write()`** を厳守する。
  - **3 経路回収**：`edit::ml_assets::sweep_unreferenced` は、`item_version_inputs`・`edit_draft_blobs`・`edit_job_blobs` のいずれからも参照されず、かつ `Library` にピンされていない `edit_ml_assets` 行を 2 相 `'delete'` 手順（`ingest_exclusive()` → `'delete'` 予告 → `edit_ml_assets` 削除［`edit_ml_asset_keys` は CASCADE 自動削除］→ `ledger::release` → 実ファイル削除 → 予告消去）で解放する。
    1. `Editor::close`／`discard_draft`／`prune_fixed_pool`：セッションから脱落した ML ハッシュを即回収。
    2. `Library::empty_trash`：同一 `ingest_exclusive` トランザクション内で **`ledger::release` より先に** 削除対象アイテムから外れた未参照・未ピン `edit_ml_assets` 行を削除してから `ledger::release` を実行。
    3. `JobKind::Gc`：`gc.rs::SHARED` に `edit_ml_assets` 7 表目を整合（またはバージョン GC 前の ML 未参照 sweep 実施）し、ML 登録トランザクション内で立てる `settings` フラグ `gc.ml_assets` により 10 万件走査なしで発動する。**`gc.ml_assets` 早消し防止**：`BlobPin` 保護中のためスキップした永続未参照行が 1 件でも残っている間は `gc.ml_assets` フラグを消さず維持し（`gc.parts` 同型）、アプリ `SIGKILL` 後の再起動 GC で確実に 0 件まで回収する。

### 26.4 M21 マスクチェーン統合・非破壊「背景を削除」・上流変更時の作り直し

- **`SelectionExpr::FixedMask { hash: Digest }`**（`crates/kura-core/src/edit/editor/selection.rs`）：
  - `SelectionExpr::PrimaryMask` と同型で、`reads_image_pixels() == false`（露出等の変更で自動再計算しない）。
  - `expand_into` は `InputRole::Fixed { hash }` スロットを解決（既存スロット再利用または新規追加）して `mask.refine(0, 0, false)` を接続する（`mask.paint`／`mask.refine`／`mask.combine`／`image.transform`／`image.warp` へ直結）。
  - `parse_mask_expr` は `PortRef::Input { id }` が `InputRole::Fixed`（`Gray8`／`Gray16`）のとき `SelectionExpr::FixedMask { hash }` へ逆変換する。これにより、生成した選択範囲・レイヤーマスクのすべてで **4 結合モード（新規／足す `⇧`／引く `⌥`／重なり `⇧⌥`）**・**`［整える ▾］`**・**`［ブラシで修正］`**・**`［選択範囲を変形］`**・**`［選択範囲に戻す］`**・**PSD `-2` ユーザーマスク書き出し** がそのまま動作する。
- **被写体選択・人物選択（`edit_ml_select`）**：
  - 出力 0（現キャンバス合成結果、`full_w × full_h`）をセッションロック内で短時間取得（または等倍描画）したのち **セッションロックを解放して** `--kura-ml-worker` を実行する（推論中もキャンセルや UI 応答を妨げない）。完了時に `session` 生存・`rev`・**`selection_gen`**・出力寸法不変を照合し、いずれかが変化していた場合（`Superseded`）または中止された場合（`Canceled`）は **`output.png` を `blobs`/`edit_ml_assets` へ登録せず即破棄** する。一致時のみ Pin-before-commit で台帳登録し、`combine_selection` で選択範囲へ反映する。
- **非破壊「背景を削除」（`edit_ml_remove_background`）**：
  - **対象が背景（`root_input` が `Input(0)` の平坦文書またはレイヤー文書背景）のとき**：
    - **昇格対象範囲と `canvas_blank` 寸法・形式**：対象は `ParsedTree.root_chain_entry`（背景プリアンブルがあればその末尾、平坦文書でメインチェーン上に `crop`/`resize`/`adjust` 等の単独操作がある場合は `Input(0)` 起点の `root_chain_entry` を昇格し、既存の上流・下流メインチェーン操作を壊さず上層として維持する）。`canvas_blank = image.blank(w, h, fmt, [0, 0, 0, 0])` の `(w, h)` は `resolve_port_image_dims_and_fmt` で解決した `root_chain_entry` の等倍実寸、画素形式 `fmt` は対象が 16 ビット（`Rgb16`/`Rgba16`/`Gray16`/`GrayA16`）なら `rgba16`、それ以外（`Rgb8`/`Rgba8`/`Gray8`/`GrayA8`/`Indexed8`）なら `rgba8` とする。
    - 1 操作（Undo 1 操作）で `canvas_blank` を新しい `root_input` に立て、既存の背景チェーンを最下層 `LayerKind::Image`（名前「背景」、`layer.blend(canvas_blank, old_root_chain_entry, mask_refine(Fixed(hash)))`）へ昇格し、上層があれば入口を繋ぎ替える。`Input(0)` は複製も変更もせず市松模様上への透過切り抜き・下層への新背景挿入・`［マスクを外す］` による元背景復帰・1 回の Undo が成立する。
    - **ライブ表示 Display P3 維持および通常保存 `save.rs`・バージョン照合 `save::verify_version`／`Revert` での出力 `ImageMeta` 補完（後方互換フラグ付き）**：透明 `image.blank` が `inputs[0]` になると `layer.blend` の出力 `meta` は `ImageMeta::default()` となるため、以下 2 点を厳守する（`kura-engine` は非接触のまま維持）：
      1. **ライブ表示の Display P3 維持**：`editor/mod.rs`・`tile.rs` でも `layers/merge.rs`・`export_psd.rs` と同様に、`value.image_meta().icc == None` かつ RGB 系形式かつ `working_color_space == Some(DisplayP3)` のときは `standard_icc(DisplayP3)` へフォールバックし、「背景を削除」実行直後のライブキャンバス表示で Display P3 から sRGB への色落ちを起こさない。
      2. **保存・バージョン照合・バージョンの復元の後方互換補完（`VersionRecord.output_meta_resolved`）**：M22〜M25 の既存 PSD 展開版は既に `root_input = image.blank`＋`Primary` で `ImageMeta::default()` のまま符号化・保存されているため、無条件に `resolve_output_meta` を掛けると既存版が `save::verify_version` で `Verdict::Mismatch`（`kept`）になる。そこで `VersionRecord` に加法任意フラグ **`#[serde(default, skip_serializing_if = "is_false")] output_meta_resolved: bool`** を追加し、`save.rs` は `drop(render_inputs)` 前に `export_psd.rs::resolve_output_meta` と同一規則（`working_color_space`＋`Primary`［`Input(0)`］から Display P3 ICC・EXIF・DPI・格子等を決定的に継承）を適用して符号化しつつ `value_digest` にはエンジン生出力の `out.digest` をそのまま記録する。`save::verify_version` および `Revert` は `out.digest` 照合後に **`record.output_meta_resolved == true` のバージョンにのみ** 同じ `resolve_output_meta` を掛けて再符号化する。
    - **レイヤー効果（ドロップシャドウ等）との順序関係**：現行 DAG では `layer.effects` は `layer.blend` の `inputs[1]`（ポート 2 のレイヤーマスクより上流）に位置するため、マスク付きレイヤー本体へ直接 `fx` を付けるとマスク前の矩形へ掛かりマスクでクリップされる。切り抜きシルエットに対してドロップシャドウや外側境界線を掛けたい場合は、対象レイヤーを **分離グループ（`⌘G`）で包んでグループへ `fx` を付与** する（M22/M25 既存仕様どおり）。効果タブでは適格なマスク付きレイヤーに対し、合成モード・不透明度・可視状態および既存 `layer.effects` の移設までを 1 操作（`⌘Z` で完全復元）で行う「切り抜きシルエットに効果を適用」（`Step::WrapMaskedLayerForEffects`）も利用できる。
  - **対象が `LayerKind::{Image, Pixel, IsolatedGroup}` レイヤー `L` のとき**：
    - `L` の `content_tail`（`tw × th`）を原解像度で Vision へ渡し、得られた `Gray8` マスクを **`L.body_offset()`**（有効な `layer.effects` 付き通常レイヤーの `(-pad_l, -pad_t)` シフトを除いた本体左上位置）基準で、**`L.prev` の解決済み実寸 `(bw, bh)`**（ルート直下はキャンバス実寸、分離グループ子レイヤーは親グループ寸法）の `Gray8` PNG へ交差クリップ埋込する（`[0, bw) × [0, bh)` と完全非交差なら未検出／空扱い）。全画面 `(0, 0)` かつ `(tw, th) == (bw, bh)` のときは `params_json = "{}"` で選択と 100% キャッシュ共有し、それ以外は `{"canvas":[bw,bh],"offset":[ox,oy]}` とする。
    - `L` にマスクがなければ付与し、既存マスクがあれば 1 操作で置換する（1 回の Undo で旧マスクへ 1 ビット復帰）。
  - **非同期競合検証と未登録破棄（`edit_ml_remove_background` / `edit_ml_regenerate_mask` 共通）**：`edit_ml_select` と同じくセッションロック外でのワーカー推論完了時に `session` 生存・`rev`・対象 `layer_id` 生存（背景時は背景構成不変）・ロック不変・`input_key` 不変を照合し、いずれかが変化していた場合（`Superseded`）または中止された場合（`Canceled`）は **`output.png` を `blobs`/`edit_ml_assets` へ登録せず即破棄** する。
  - **拒否対象**：`Adjustment`・`PassThroughGroup`・`Text`・`Shape`・`SelectionTransform`・ロック中レイヤー（祖先グループロック `is_effectively_locked` を含む）・複数フレームアニメ・音声セッションは理由付きで拒否する。
- **上流変更検知と明示 `［マスクを作り直す］`（`edit_ml_regenerate_mask`）**：
  - 上流の描画・変形・色調整・配置移動で `input_key` が変化しても、**自動再計算は一切行わず**既存の固定マスクで決定的に描画し続ける。
  - **単一 ML ルートの境界**：対象レイヤーのマスクチェーンが「単一の `InputRole::Fixed`（`edit_ml_assets` 登録済み）→ 0 個以上の `mask.paint` → 任意の末尾 `mask.refine`」の線形形であるときのみ `ml_mask_generator: Some(...)` および `ml_mask_stale` を報告し `edit_ml_regenerate_mask` の対象とする。複数の `Fixed` を混ぜた `mask.combine` チェーンや `image.transform`/`image.warp` を含む複合マスクチェーンは単一 ML ルートではないため `ml_mask_generator = None`・`ml_mask_stale = false` とし、`edit_ml_regenerate_mask` は明確な理由付きで対象外拒否する。
  - 利用者が L4 `マスク` タブの `［マスクを作り直す］` を明示クリックしたときだけ、同じ `generator` で現入力を再推論し、下流の `mask.refine`（ぼかし・拡縮・反転）や `mask.paint`（ブラシ修正）をすべて保ったままルートの `InputRole::Fixed` スロットのみを新ハッシュへ 1 操作で差し替える（1 回の Undo で旧マスクへ 1 ビット復帰）。

### 26.5 レシピの扱い（D4：案 B-A）

- `RECIPE_SCHEMA` は `1` のまま維持する。ML 生成マスク（`InputRole::Fixed`）は写真個体固有の固定素材であるため、M20 の配置画像・M25 の固定フォントと同じく `recipe_create`／`.kurarecipe` 書き出しで対象外として明快な日本語案内を返して拒否する。

### 26.6 画面設計と IPC（D5：案 U-A）

- 画面仕様の正本は `docs/design.md` §3.1、インタラクティブ確認用モックは `docs/design/mockups/ImageMlSubject.html`（`1280×800`・`960×600` 全状態＋L4×トースト／全ポップオーバー `?audit=1` 検証済み）。
- 推論中（`mlBusy`）は `edit_step`・他ツール操作・レイヤー切替等の競合編集を抑止し、キャンバス上部のガラス進捗ピルの `［中止］` または `Esc` による明示キャンセルを受け付ける。
- 新規 IPC（`docs/architecture.md` §3）：
  - `edit_ml_select(session, generator, combine, viewport)` → `EditMlSelectOutcomeDto`（`applied { selection }` / `empty { message }` / `canceled` / `superseded` / `failed { problem }`）
  - `edit_ml_remove_background(session, target, viewport)` → `EditMlStepOutcomeDto`（`applied { result }` / `empty { message }` / `canceled` / `superseded` / `failed { problem }`）
  - `edit_ml_regenerate_mask(session, layer, viewport)` → `EditMlStepOutcomeDto`
  - `edit_cancel_ml(session)` → `bool`（実行中の `--kura-ml-worker` を即 `SIGKILL` して `true`）

### 26.7 性能・メモリ・決定性の目標と実測（2026-12-26・段 5 完了・ADR-273）

- **NFR-11・NFR-16（達成）**：`MallocSpaceEfficient=1 ./target/release/kura-devtools bench edit --only 11,16 --group ml --threads 4,16 --runs 3`（Apple M4 Max・3 スレッド判定・静穏回 3 回 loadavg `3.57〜4.08`・Busy 0 件）において、固定 ML `Gray8` マスク適用後の 24MP レベル 2 編集全 6 ケース（背景削除マスク整え `7.36〜7.40 ms`・ML マスクブラシ修正 `3.46〜3.49 ms`・被写体レイヤー移動 `1.26〜1.29 ms`・差し替え背景トーン調整 `2.72〜2.92 ms`・被写体カーブ調整 `2.19〜2.38 ms`・10 層最上段 ML レイヤー編集 `4.24〜4.26 ms`）が **18 / 18 全達成（p95 ≤ 25 ms）**、NFR-16（エディタ 3T ⇔ 別エンジン・キャッシュなし一括 1/3/16T＋PNG 1 バイト一致）も **18 / 18 全一致**（詳細は `docs/architecture.md` §13「M26 の実測」）。
- **NFR-17・実機 Vision 隔離回収（達成）**：実機 macOS 26.7.0 / Apple Vision `--kura-ml-worker` の 24MP `6000×4000` 推論で、`vision.foreground/1` は初回 `825.4 ms`（子側 `329 ms`）・2〜3 回目 `270.8〜294.9 ms`（子側 `249〜273 ms`）、`vision.person/1`（人物不在 24MP 全画素推論）は `205.2 / 150.3 ms`。子プロセス単体ピーク **707.7 MiB** の Vision／ANE／Metal メモリは終了時に 100% OS へ返却され、親プロセス増分ピークは **183.5 MiB**（Vision 非ロード・`staging` 残留 0 件・終了後 `0 B`）に収まった。24MP 3 入力 `mem_smoke` も通し保存 **307.8 MiB**（見積 `899.2 MiB`・終了後 `0 B`）・レイヤーエディタのレベル 2＋100% 等倍ズーム **334.3 MiB**（見積最大 `413.0 MiB`・終了後 `0 / 0 B`）・狭予算 `128 MiB` `Limit` 安全拒否を達成。
- **別環境 1 ビット決定性・異常系耐久・台帳衛生・ファズ（達成）**：`ml_tests::e94_cross_env_os_independent_1bit_determinism_without_vision` で `PanicIfCalledMlProvider`（呼出 0 回）・文書 JSON 環境語 0 件・別ライブラリ複製＋8 日後 GC `save::verify_version` `Released`＋強制フル再構築 `Revert` PNG＆PSD 1 バイト一致＋独立 1/3/16T エンジン一致を実証し、`tests/ml_worker.rs::e94_worker_fault_endurance_and_parent_crash_recovery` で 6 異常系 × 3 周＝18 連続サブプロセス異常後の正常 1 バイト一致・親強制終了復旧（`clean_staging`＋`sweep_unreferenced` 残留 0 件・`missing == orphan == unreferenced == 0`）を確認した。構造化ファズ `ml_wire`（`cargo +nightly fuzz run ml_wire` 65 秒［実経過 66 秒］・ASan＋デバッグ検査）も **105,649 回**（`exec/s: 1,600`、`cov: 5,452`、`ft: 12,591`）で異常 0 件。

### 26.8 段割り計画と進捗

- **段 0（2026-12-25・完了）**：ADR-272・正本仕様ドキュメント更新・インタラクティブ確認モック `docs/design/mockups/ImageMlSubject.html` 作成＆`?audit=1` 全組み合わせ PASS（利用者承認済み）。
- **段 2（2026-12-25・実装済み）**：`0019_ml_assets` 台帳マイグレーション（`edit_ml_assets`＋`edit_ml_asset_keys`、合成 10 万件 `--history` `bench migrate --runs 3` **0.18〜0.20 ms**・FK 違反 0・`EXPLAIN` 全ホットパス索引検索、`ledger::REFERRERS` 7 表目・`gc.rs::SHARED` 7 表目）・`Library` RAII `BlobPin`・`edit::ml_assets`（並行 2 スレッド登録・多 `input_key` 新鮮保持・異入力同 PNG 非衝突・同 `blob_id` 異 `generator` 解決・2 相 `'delete'` 掃除＋`GcHandler` 統合）・`ml_worker`（`MlMaskProvider`／`ProcessMlMaskProvider`・同時実行 1 本 `Busy`・`staging/ml-*` `0700` 一時ファイル＋子起動前 `input` 解放・純整数凍結双線形リサイズ・`AllocMeter`・テストバイナリ `kura-ml-worker`）・`kura-mac` `MlMask.swift`（`KURA_FFI_ABI = 3`・23 関数照合・`VisionMlBackend` 実機 macOS 26 検証）・`src-tauri/src/main.rs`＆`kura-devtools/src/main.rs` `--kura-ml-worker` 分岐・`src-tauri/tests/ml_worker.rs` 実バイナリ検証（E91、`crates/kura-engine/` 完全非接触・`crates/kura-core/` `#[cfg(target_os)]` ゼロ）。
- **段 3（2026-12-26・実装済み）**：`kura-core`／IPC 統合（`SelectionExpr::FixedMask { hash }`・`editor::ml`［`ml_select`・`ml_remove_background`・`ml_regenerate_mask`・`cancel_ml`、セッションロック外推論・`MemoryBudget` `Class::Interactive` 完了まで保持・`Superseded`/`Canceled`/`Empty` 0 書込］・背景 1 操作昇格＆ライブ Display P3 フォールバック＆`VersionRecord.output_meta_resolved` 出力メタ補完・`L.body_offset()`＋`L.prev` 実寸埋込・O(1) `ml_mask_stale` 検知＆ルート `Fixed` 1 操作で差し替え・`Editor::close`/`empty_trash`/`save.rs`・`revert.rs` 全 `ledger::release` 経路/`JobKind::Gc` 厳密回収・PSD `-2` 往復・`RECIPE_SCHEMA 1` 固定素材拒否・4 Tauri コマンド＋DTO＆`bindings.ts` 同期、`edit::editor::ml_tests` E92 15 本＋`kura-app` DTO 往復テスト、`crates/kura-engine/` 非接触・`crates/kura-core/` `#[cfg(target_os)]` ゼロ）。
- **段 4（2026-12-26・実装済み）**：承認モック `ImageMlSubject.html` 準拠フロントエンド UI（`src/ipc/edit.ts` 4 IPC ラッパー・`RequestQueue.nextExternalSeq`＋`EditorAdapterContext::{setMlBusy, applyExternalResult}`・`imageStore` 非同期 ML 実行／`prepareForMlOperation`／`whenEditorSettled` 外側待機＋`enqueueSerial`／`cancelMlOperation`／遅延応答破棄・左レール 12 枠 `462px` 不変のまま枠 5 `色・ブラシ・被写体選択` へ `selectSubject` 追加＆`⇧W` 4 巡回・専用下部カプセル＆図形／パス選択 `MlQuickPopover` `［被写体 ▾］`［WAI-ARIA・ネスト `Esc`・狭窓 `maxHeight` クランプ］・レイヤーパネル既存 `.blendActionGroup` 4 ボタン＆ヒストグラム維持の上で不透明度スライダー直下 `［背景を削除］` クイック行＋レイヤー／背景行右クリック＋`⋯`＋`appMenu.ts` ネイティブメニュー＋12 条件対象判定 1:1・進捗ピル＋`［中止］(Esc)`＋`mlBusy` 全競合抑止＋`Tab`/`Enter`/`Space` a11y 維持・疎結合 `LayerEditorBody` 配下 `ImageMaskPane` の由来チップ＆`stale` カード＆`［マスクを作り直す］`・狭窓 `960×600` `--floating-top-dodge` 非衝突、`src/features/editor/image/ImageMlSubjectStage4.test.tsx` E93 22 本、`crates/kura-engine/`・`tokens.css` 非接触・`.floatingEditor` 子孫セレクタ 0 件）。
- **段 5（2026-12-26・実装済み）**：24MP 実測（`bench_edit/ml.rs` 6 ケース静穏 3 回 18/18 p95 `1.26〜7.40 ms`・NFR-16 18/18 一致）・実機 Apple Vision 24MP 計測（`vision.foreground/1` cold `825.4 ms` / warm `270.8〜294.9 ms`、親増分ピーク `183.5 MiB` vs 子単体 `707.7 MiB` 100% OS 返却）・別環境 1 ビット決定性（`ml_tests` E94）・異常系耐久＆親強制終了復旧（`tests/ml_worker.rs` E94 18 連続異常）・24MP＆常時 CI `mem_smoke`（通し保存 `307.8 MiB`・レイヤーエディタ `334.3 MiB`・終了後 `0 / 0 B`・狭予算 `128 MiB` `Limit`）・構造化ファズ `ml_wire`（`kura-core::ml_worker::fuzz`＋`fuzz/fuzz_targets/ml_wire.rs`、`cargo +nightly fuzz run ml_wire` 65 秒［実経過 66 秒］ **105,649 回**［`exec/s: 1,600`・`cov: 5,452`・`ft: 12,591`］ASan 異常 0 件）・締めドキュメント一式（E94・ADR-273、`crates/kura-engine/` 完全非接触・`crates/kura-core/` `#[cfg(target_os)]` ゼロ）。

### 26.9 内容に応じた修復（`coreml.lama/1`・M32b-2・ADR-289）

- **計算装置ピン留めと NaN/Inf 遮断**：`kura-mac` の `MlLama.swift`（`KURA_FFI_ABI = 5`・28 関数）が `LaMa512.mlmodelc` を **`MLComputeUnits.cpuAndGPU` 固定** でロードする（`.cpuAndNeuralEngine` は実機スパイクでマゼンタ破損のため禁止）。全出力要素（`786,432` 値）に `isFinite` 検査を Swift／Rust 両層で課し、非有限値は即エラーとして破損画素を一切出力しない。
- **決定的な切り抜き・前処理・合成（`kura_core::ml_worker::inpaint`・`preprocessVersion = 1`）**：
  - `mask > 0` の外接矩形へ対称パディング（`pad = max(64, max(mw, mh) / 2)`、正方文脈辺 `S = min(max(W, H), max(512, max(mw, mh) + 2*pad))`）を加えて `[bx, by, bw, bh]` を決定的に算出する。
  - **ストレートアルファ一貫規約**：`kura-engine` の `png-kura-enc/1` および `layer.blend` v2 はストレートアルファ `source-over` のため、LaMa 経路（`MlOutputKind::PatchRgba8`）は Vision 経路（乗算済み）と分離してストレート RGB `[0, 1]` を入出力する。マスクは最大プーリング縮小＋2 px チェビシェフ膨張で 1 px 細線の欠落を防ぎ、出力パッチは元マスクのアルファ値を保持しつつマスク外を厳密 `[0, 0, 0, 0]` に固定する（非マスク画素の 1 ビット完全保存・半透明境界の暗縁ゼロ）。
- **正規 `params_json` とキャッシュ衝突防止**：
  - キー昇順固定：`{"bbox":[bx,by,bw,bh],"maskDigest":"<blake3-64hex>","modelSha256":"<manifest-64hex>","preprocessVersion":1}`。
  - 同一ベース・同一マスクは `edit_ml_assets`（`MlAssetFormat::Rgba8`）でキャッシュヒットし、別マスク同士は `maskDigest`／`bbox` により衝突ゼロで保存される。
- **文書構成・鮮度検知・作り直し・レシピ安全性**：
  - `edit_ml_inpaint(session, viewport)` は `layer.blend` v2（`inputs: [prev_head, Fixed(patch_hash)]`、`offset: (bx, by)`、`name: "修復"`、`role: LayerRole::Pixel`）を 1 操作で重ねて選択範囲を自動解除する（単一 Undo でレイヤー削除＋選択復元）。
  - `layers/tree.rs` は `inputs[1]` が `coreml.lama/1` に解決されるレイヤーに `ml_patch_generator`／`ml_patch_stale`（`ml_mask_*` とは独立）を算出する。
  - `edit_ml_regenerate_patch(session, layer, viewport)` は既存パッチ PNG のアルファチャネルを `offset` 位置へ戻してマスクを復元し、現在のベースに対して再推論し、`inputs[1]` と `offset` のみを 1 操作で更新する（名前・不透明度・合成モード・マスク保持）。
  - `coreml.lama/1` は `SUPPORTED_ML_GENERATORS` 外のため、`recipes.rs` および `SaveRecipeSheet` は固定パッチレイヤーとしてバッチ対象から除外・拒否する。
- **モデル未導入・破損時の構造化エラー**：`ModelError::NotInstalled`／`Corrupt` は `MlWorkerError::ModelUnavailable` → `ProblemCode::ModelUnavailable` → `AppErrorCode::ModelUnavailable` として返り、フロントはトースト内の `［AIモデル設定を開く］` から設定画面 `models` タブへ直接誘導する。
- **推論リース保護**：`ProcessMlMaskProvider::generate_patch` は子プロセス起動前に `MlModelManager::acquire_inference_lease(MlModelId::Lama)` を取得し、完了まで保持することで推論中の `delete()` を `Busy` 拒否する。

### 26.10 クリック選択（`coreml.sam2/1`・M32b-3・ADR-290）

- **二段階ステートレス設計＋`staging/sam2-emb/` 8.00 MiB キャッシュ（常駐デーモン不要）**：
  - Stage 1（`OutputKind::Embedding`）：`kura-mac` の `MlSam2.swift`（`KURA_FFI_ABI = 6`・30 関数）が `SAM2_1TinyImageEncoderFLOAT16.mlmodelc` を **`MLComputeUnits.cpuAndNeuralEngine` 固定**でロードし、入力ストレート RGBA8（sRGB 前提；末尾行パディングなしの行詰め入力 `(H-1)*stride + W*4` も受理）を決定的双線形リサイズで `1024×1024` BGRA（`A=255`）`CVPixelBuffer` へ詰めて推論する。出力 3 テンソル（`feats_s0` `[1, 32, 256, 256]` = `4,194,304 B`、`feats_s1` `[1, 64, 128, 128]` = `2,097,152 B`、`image_embedding` `[1, 256, 64, 64]` = `2,097,152 B`、計 `8.00 MiB`）の全 Float16 要素を `withUnsafeBytes`＋非重複正ストライド検証＋`loadUnaligned`＋`isFinite` で検査し、`O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW`（`0600`）で一時ディレクトリへ書き出す。親は 3 ファイルの厳密サイズ・全要素 `isFinite`・BLAKE3 を検証して `meta.json` とともに `staging/sam2-emb/<key>/` へ原子的リネーム配置（`AlreadyExists`/`DirectoryNotEmpty` 競合時は既存エントリ再検証へフォールバック、`O_NOFOLLOW` ディレクトリ fsync）し、最大 4 エントリ（`SAM2_CACHE_MAX_ENTRIES = 4`）で LRU 追出しする。キャッシュの全体掃除は `EngineServices` の活性エディタ集合＋進行中 SAM 推論ガード（`Sam2CacheUseGuard`）で調停し、最後のエディタ終了かつ進行中 SAM 操作が 0 件のときのみ実行する。
  - Stage 2（`OutputKind::MaskGray8`・**`input.raw` 書出ゼロ**）：`SAM2_1TinyPromptEncoderFLOAT16.mlmodelc` と `SAM2_1TinyMaskDecoderFLOAT16.mlmodelc` を **`MLComputeUnits.cpuOnly` 固定**でロードする（`.all` は毎回 ~1,065 ms のリロード遅延が生じるため禁止）。キャッシュ済み 3 `.f16` ファイルを `O_RDONLY | O_NOFOLLOW | O_NONBLOCK`＋厳密サイズ＋形状一致＋`isFinite` 検証つきで `MLMultiArray` へ読み込み、`PromptEncoder` の複数形出力 `dense_embeddings`／`sparse_embeddings` の形状・型・論理要素 `isFinite` を検証してから `MaskDecoder` の単数形入力 **`dense_embedding`／`sparse_embedding`** へ対応付けて推論する。`scores` `[1, 3]` の `argmax` で最良マスクを選び、`low_res_masks` `[1, 3, 256, 256]` の全 3 プレーン論理要素の `isFinite` を検査したうえでオーバーフロー安全 `sigmoid` を掛けて `Gray8`（`256×256`）を生成する。極低確率の背景ノイズ裾（量子化 `< 16`、概ね `logit <= -2.7`）は厳密 `0` へ落とし（LaMa 修復時の全画面穴誤認を防止）、少なくとも 1 画素が `logit > 0`（`u8 >= 128`）であることを非空検出条件とする（未検出なら `Empty`）。子プロセス内で決定的双線形リサイズ `resize_gray8_bilinear` により実寸 `(W, H)` `Gray8` PNG（上限 `128 MiB`）へ書き出す。2 打目以降の未変更文書クリックでは `Editor::State::last_ml_head_digest` の O(1) 指紋メモ化により画素描画・全画素ダイジェスト走査・`input.raw` 書出・ImageEncoder 実行をすべて 0 回に省略できる。
- **点数上限（最大 14 点）と連続座標正規化**：
  - `MaskDecoder.sparse_embedding` の列挙形状が `[1, 2..15, 256]` かつ `PromptEncoder` が末尾パディング 1 トークンを加えて `N + 1` トークンを出力するため、入力点は厳密に **`1 <= N <= 14`**（`SAM2_MAX_POINTS = 14`）とする。
  - 各点は有限座標・`0 <= x <= W`・`0 <= y <= H` を検証して `0.1 px` 単位へ量子化し、連続画素端座標 **`(x * 1024 / W).clamp(0, 1024)`**（半画素オフセット `+0.5` なし：`1×1` の中心 `(0.5, 0.5)` や `16×16` の中心 `(8.0, 8.0)` が厳密に `(512.0, 512.0)` へ写像）でモデル座標へ変換する。
- **正規 `params_json`・基準選択セッション `S0`・キャッシュ階層・鮮度検知・レシピ除外**：
  - キー昇順固定（元画像寸法を含む）：`{"height":H,"modelSha256":"<manifest-64hex>","points":[[x10,y10,1],...],"preprocessVersion":1,"width":W}`。
  - `SelectionState::sam_session` が SAM プロンプト開始前の基準選択 `S0` を保持（`FixedMask` の GC ピン保全対象）し、同一合成モードの複数クリック・負例クリック・ピン削除のたびに常に `combine(S0, SAM(allPoints))` を評価する（`Replace`/`Add`/`Subtract`/`Intersect` すべてで画素厳密）。空選択での `Subtract`／`Intersect` は推論前に即時拒否し、全ピン削除・`［点をクリア］`・`Esc` は `edit_ml_sam_end(session, true, viewport)` で `S0` を復元、`［確定］`・ツール切替・合成モード切替は `edit_ml_sam_end(session, false, viewport)` で選択を維持したままセッションを閉じる。
  - Phase 1 で `edit_ml_assets`（`MlAssetFormat::Gray8`）キャッシュを最優先照合（ヒット時はアービタ・ワーカー・画素描画ゼロ、`canvas_pixels + png_len` を厳密予約）、ミス時は `MlArbiter(Interactive) → MemoryBudget` の厳密ロック順で Stage 1（キャッシュミス時のみ）→ Stage 2 を実行し、不要な PNG 複製なしで同時ピーク（復号マスク＋台帳検証＋圧縮 PNG）を予約して `SelectionExpr::FixedMask { hash }`（1 回の Undo）へ適用する。
  - `edit_ml_sam_select(session, points, combine, viewport, op_id)` は `op_id` キャンセル相関・`Dim::AtMost` 解決・`is_provisional()` 拒否・レシピ見本モード拒否・`ModelUnavailable` 誘導（設定 `models` タブ）をすべて備える。
  - クリック座標は画像固有のため `coreml.sam2/1` は `SUPPORTED_ML_GENERATORS` 外とし、`recipes.rs`（曖昧な複数生成器共有をフィルタ前に拒否）・`batch.rs`（デコード前に早期拒否）・`SaveRecipeSheet`（非対応チェックボックスを理由付きで無効化、`keepSet` 混入抑止）でバッチ対象から除外・拒否する。レイヤーマスク化した場合は由来チップ「AI クリック選択」を表示し、`ml_regenerate_mask` はレシピ見本モード・仮プレビュー・曖昧プロンプト由来・元寸法不一致（点が範囲内に収まる縮小／切り抜き後を含む）をすべて拒否し、一意かつ同寸の元プロンプトのみ再推論する。

### 26.11 高精度背景削除・切り抜き（`coreml.birefnet/1`・M32b-4・ADR-291）

- **計算装置ピン留めと ImageNet 前処理（`MlBiRefNet.swift`・`KURA_FFI_ABI = 7`・31 関数）**：
  - `kura-mac` の `MlBiRefNet.swift`（`kura_ml_birefnet_run`、既存 `MlMaskHandle`／`kura_ml_mask_copy`／`kura_ml_mask_close` を再利用）が `birefnet-lite.mlmodelc`（MIT `Thuul/birefnet-lite-coreml`）を **`MLComputeUnits.cpuAndGPU` 厳密固定** でロードする。
  - 入力ストレート RGBA8（sRGB 前提。最終行タイト `(height - 1) * stride + width * 4 <= len` を許容）を `1024×1024` RGB `[0.0, 1.0]` へリサイズ（縮小軸はエリア／ボックス平均、拡大軸は画素中心基準の双線形、`a == 0` 画素は `[0, 0, 0]` 固定）し、ImageNet 平均 `(0.485, 0.456, 0.406)`・標準偏差 `(0.229, 0.224, 0.225)` で正規化して `image` `[1, 3, 1024, 1024]` `Float32` へ `withUnsafeMutableBytes`（非重複ストライド検証・整列安全 `copyBytes`）経由で書き込む。
- **軟エッジ保持量子化と `isFinite` 防御**：
  - 出力 `logits` `[1, 1, 1024, 1024]`（`Float32`／`Float16`）を `withUnsafeBytes`（単一チャネル `sc == 0` を許容する非重複ストライド検証・`loadUnaligned`）で読み出し、全論理要素の `isFinite` を検証する。
  - 数値安定 `sigmoid(x)` を `u8` (`0..=255`) へ量子化し、髪や毛の半透明エッジ（`3..=254`）を保持したまま極低確率の背景ノイズ（`rawQ < 3`、概ね `sigmoid < 0.01`）のみ厳密に `0` へ落とす。少なくとも 1 画素が `logit > 0 && rawQ >= 128` であることを非空検出条件とする（全背景時は `Empty`）。
- **推論リース保護と `ml_worker` 統合**：
  - `ProcessMlMaskProvider::generate_mask` は `MlGenerator::BiRefNet` のとき `BusyGuard` 取得後に `acquire_inference_lease_cancellable(MlModelId::BiRefNet, Some(mon))` を子プロセス完了まで保持し、推論中のモデル削除を `Busy` 拒否する。子プロセスは `modelDir` と `birefnet-lite.mlmodelc` の非シンボリックリンク実在を検証（欠損・不正は `ModelUnavailable`）し、`resize_gray8_bilinear` で入力実寸 `(W, H)` の決定的 `Gray8` PNG へ変換する。
- **キャッシュキーのポータビリティとエディタ⇔一括 100% 共有**：
  - `edit_ml_assets.params_json` は全画面で `{"modelSha256":"<64-hex>"}`、配置レイヤーで `{"canvas":[bw,bh],"modelSha256":"<64-hex>","offset":[ox,oy]}`（キー昇順固定）。
  - `.kurarecipe`（`MlInputSlot.params_json`）では **`"{}"`** に正規化され（`recipes.rs::lookup_ml_asset_meta` が配置パラメータを拒否維持しつつ全画面 `modelSha256` のみ受理・正規化）、`batch.rs::materialize_ml_inputs` が実行時マニフェストダイジェストから `{"modelSha256":"<64-hex>"}` を導出するため、エディタと一括加工でキャッシュを 100% 共有し、モデル更新後も既存レシピがそのまま再利用できる。
- **スターターレシピ・事前チェック・UI 導線**：
  - `schema: 2` 組み込みスターター **`hq-cutout-trim-png`**（「高品質切り抜き＋透明余白トリム（BiRefNet・PNG）」、計 10 種）を追加。
  - `batch/precheck.rs` が `coreml.birefnet/1` スロットを含むレシピでモデル未導入・破損を検知し、`BatchPrecheckDto.modelUnavailable` 経由で `ApplySheet` に警告と `［AIモデル設定を開く］` CTA を表示する。
  - 画像エディタは `edit_ml_select` / `edit_ml_remove_background`（省略時 `vision.foreground/1`） / `edit_ml_regenerate_mask` すべてで `coreml.birefnet/1` に対応し、`is_provisional()` ガード・`Dim::AtMost` 実寸同期・由来チップ「AI 切り抜き (BiRefNet)」・`ModelUnavailable` トーストからの設定 `models` タブ誘導を備える。
