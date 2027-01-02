# ファズ（cargo-fuzz）

kura-engine の外から来る入力を読むコード（デコーダと文書の読み込み・描画）を、カバレッジを見ながら変異させて試す。
自前のエンコーダの書き出し（外から来た値のサンプルを書く）も試す。
対象の本体は `kura_test_support::testing::fuzz_decode`・`fuzz_encode`・`fuzz_document`・`fuzz_doc_parts`・`fuzz_peaks`・`fuzz_model`・`fuzz_svg_text`・`fuzz_recipe`・`fuzz_eq_args`・`fuzz_dyn_args`・`fuzz_icc`・`fuzz_m19_args`・`fuzz_m20_args`・`fuzz_m21_args`・`fuzz_m22_args`・`fuzz_psd_layers`・`fuzz_m23_args`・`fuzz_m24_args`・`fuzz_m25_args`・`fuzz_font_decode` および `kura_core::ml_worker::fuzz::fuzz_ml_wire`（自前のコードの panic・形と内容の食い違い・`Internal` を見つける）。
対象は `fuzz_targets/` のファイル名（`decode_png`・`decode_jpeg`・`decode_gif`・`decode_webp`・`decode_aseprite`・`decode_psd`・`decode_svg`・`decode_svg_text`・`decode_wav`・`decode_aiff`・`decode_flac`・`decode_mp3`・`decode_ogg`・`decode_m4a`・`decode_aac`・`encode_ogg`・`document`・`doc_parts`・`decode_peaks`・`decode_anchor`・`model_glb`・`audio_source`・`recipe`・`eq_args`・`dyn_args`・`icc`・`m19_args`・`m20_args`・`m21_args`・`m22_args`・`psd_layers`・`m23_args`・`m24_args`・`m25_args`・`font_decode`・`ml_wire`）。

- `decode_peaks`：波形のレベルのバイナリ（`kura-peaks`。解析 `audio.peaks` の正規の形で、kura-core がキャッシュから読み直すときのパーサー）を読み、読めたなら書き直すと同じバイト列に戻ることを確認する（`tests/fuzz_smoke.rs` の対象の名前は `peaks`）。
- `model_glb`：3D モデル（glb。M11。`kura_engine::model`）の情報を読み（JSON のチャンクだけ）、焼き込み（accessor・ノードのツリー・埋め込みのテクスチャ）、2 つの向きで 24px に描く。情報と焼き込みの食い違い（情報が読めないのに焼き込めた・描けないフラグがあるのに焼き込めた）と描いた画像の形も見る。シードは `model::sample_glbs`（`tests/fuzz_smoke.rs` の対象の名前も `model_glb`）。
- `decode_svg_text`：文字を含む SVG を、小さなフォント 2 つ（`testing::fuzz_svg_fonts`。書体にない文字は代わりを探す）を渡した svg のデコーダで読む（M11 の検証 S1。文字のレイアウト・代わりのフォント・レイアウトの計算コストの見積もりと、textPath の拡大の上限の経路。`decode_svg` はフォントを渡さないので通らない）。遅い入力（見積もりの漏れ）は `-timeout` で見る（`tests/fuzz_smoke.rs` の対象の名前は `svg_text`）。
- `doc_parts`：文書の部品（M12 の段 2。`kura_engine::doc_parts`。DB に内容アドレスで置いた文書を読み直すときの外の本文）。`{` で始まる入力は文書の JSON として読み、分けてつなぎ直すと正規の JSON に戻ること、ほかは「種類 1 バイト ‖ 長さ（u32 LE）‖ 本文」の並び（ルートは最後。`testing::fuzz_doc_parts_input`）としてつなぎ、つないだ文書を分け直すと同じルートになることを確認する（`tests/fuzz_smoke.rs` の対象の名前も `doc_parts`）。
- `decode_anchor`：アンカー（段 9。PNG・APNG・f32 の WAV に私用のチャンクのヘッダを足したもの。`codec::anchor`）を読む。ヘッダのダイジェスト・正規の形・中の固定のデコーダ・値のダイジェストの照合の経路（`tests/fuzz_smoke.rs` の対象の名前は `anchor`）。
- `recipe`：レシピのファイル（`.kurarecipe`。M14 段 1。`Engine::load_recipe`）を上限を絞ったエンジンで読み、読めたなら書いて読み直すと同じレシピ・同じバイト列になること、決まったヘッドの文書 2 つ・入力の形（画像・フレームの列・音声）・素材の設定 2 通り（全部ある・全部ない）で適用し（`Engine::instantiate`）、適用した文書が保存の形にでき、読み直して compile できることを確認する（`tests/fuzz_smoke.rs` の対象の名前も `recipe`）。
- `audio_source`：音声のソース（M13 段 1。`CodecSet::open_audio_source`）。WAV・AIFF・アンカーを、チャンクごとにシークして読む遅延の値として開き、全チャンクを読む。`decode` が通るなら同じ値（ダイジェスト）になること、`decode` が通るのにソースで開けない・読めないもの、ソースで読めるのに `decode` が通らないもの（アンカーは値のダイジェストを照合するので除く）を見つける（`tests/fuzz_smoke.rs` の対象の名前も `audio_source`）。
- `eq_args`：イコライザ（`audio.eq` v2。M17 段 9・動くバンドは M18 段 4）の引数だけを変異させる。先頭の 12 バイト（`testing::eq_args::EqArgsHead`）でレート（8〜768 kHz）・チャンネル（1〜3）・長さ（0〜6,000 フレーム、または状態の表の格子をまたぐ長さ）・信号（NaN・±∞ を混ぜる）・区切り・位相を決め、残りを 8 バイトずつのバンド（範囲の外の値・NaN・本数の超過・未知の項目・動き（`dynamic`）を含む）か、`{` で始まるなら引数の JSON そのものとして読む。検査が拒否するか、拒否しなければ曲線と描いた値が有限（有限でない入力の位置は元の値）・カーネルを 2 通りの区切りと部分の区間で描いてもビット一致（E18）・描く間の確保のピークが見積もり（`work_bytes`）の内であることを確認する（このバイナリの確保を数える。`RAYON_NUM_THREADS` で見積もりの処理の数が決まる）。シードは `testing::eq_args::eq_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `eq_args`）。
- `dyn_args`：ダイナミクス（`audio.compress` v1・`audio.limit` v1・`audio.eq` v2 の動くバンド。M18 段 6）の引数だけを変異させる。先頭の 13 バイト（`testing::dyn_args::DynArgsHead`。先頭の 12 バイトは `eq_args` の見出しと同じで、13 バイト目が操作）でレート・チャンネル・長さ・信号・区切りを決め、残りを操作ごとの記録（コンプはスタイル・検出・数の引数 11 個（比は `"inf"` も）・M/S・省くフラグと 8 バイトずつのサイドチェーンのバンド、リミッターは数の引数 5 個、イコライザは 14 バイトずつの動きを持つバンド。数は凍結した範囲の中・両端・すぐ外・NaN・`1e999`・型の違い・`null`）か、`{` で始まるなら引数の JSON そのものとして読む。凍結した引数の外（引数の記述と別に書いた表 `COMPRESS_RANGES`・`LIMIT_RANGES`・`DYNAMIC_RANGES` とバンドの列の範囲・型の違い・未知の項目・未知の綴り。`out_of_frozen_range`）を受け付けないこと、描いた値が有限（有限でない入力の位置は元の値）・状態の表を使わない引数は倍率を掛けた値とビット一致・新しいエンジンで描き直しても同じ（値・警告・圧縮量の系列。決定的）・カーネルを区切りを変えて描いてもビット一致（E18）・圧縮量の系列の数が申告と同じで有限（コンプ・リミッターは 0 以下）・描く間の確保のピークが見積もりの内であることを確認する。シードは `testing::dyn_args::dyn_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `dyn_args`）。
- `icc`：ICC プロファイル読み取り・分類・Matrix+TRC 解析と小画像の色空間変換（M19 段 6・M20 段 6・段 8。`imaging::icc`・`imaging::color`）。`classify`・`is_srgb`・`is_display_p3`・`has_srgb_transfer`・`description` に加えて、`parse_profile` および RGB/Gray 小画像の `convert_value`（sRGB・Display P3 向け）に任意のバイト列を流し、panic・分類関数同士の食い違い・説明文の長さ上限超え・変換エラーを見つける（`tests/fuzz_smoke.rs` の対象の名前も `icc`）。
- `m19_args`：画像の調整・効果・任意角回転・自動補正の全 19 操作（M19 段 8。`testing::m19_args`）の引数だけを変異させる。先頭の 8 バイト（`M19ArgsHead`）で操作・9 形式の画素形式・1〜24 px の大きさ・絵柄・シード・切り出し矩形・ICC 付与を決め、残りを操作ごとの構造化記録（凍結した範囲の中・両端・すぐ外・NaN・`1e999`・型の違い・項目の省き・未知の項目、`curves` の 2〜16 点、`levels` の 4 チャンネル、`channel_mixer` の 4 行、`rotate` の非表示 `size` を含む）か、`{` で始まるなら引数の JSON そのものとして読む。凍結した範囲の外（`out_of_frozen_range`）を受け付けないこと、落ちないこと、出力の形が `plan.output_shapes()` と一致すること、新しいエンジンで描き直してもダイジェスト・警告が一致すること（決定的）、`render_area` による部分描画が全体描画とビット一致すること、プレビューレベル 1（`plan_level(1)`）の計画・描画が落ちずに終わることを確認する。シードは `testing::m19_args::m19_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `m19_args`）。
- `m20_args`：M20 で新設した全 3 操作（0 入力 `image.blank` v1・2〜3 入力 `layer.blend` v1・1 入力 `color.convert` v1。M20 段 8。`testing::m20_args`）の引数・形式組・任意マスク・ICC プロファイル・作業色空間を変異させる。先頭の 12 バイト（`M20ArgsHead`）で操作・`base`/`top` 各 9 形式の画素形式・1〜24 px の大きさ・絵柄・シード・切り出し矩形・`image.blank` の `enabled = false` 拒否フラグ・任意マスク（なし／`Gray8`／小 `Gray16`／全ゼロ／不正 `Rgb8`）・8 種の ICC（sRGB・Display P3・Adobe RGB・ProPhoto・GraySrgb・CLUT・破損・なし）・作業色空間（`None`／`Srgb`／`DisplayP3`）を決め、残りを構造化記録または `{` 始まりの生 JSON として読む。凍結した範囲の外（`out_of_frozen_range`）や 0 入力 `enabled = false` を受け付けないこと、推論形一致、決定性（ダイジェスト・警告）、`render_cached` 一致、`apply == apply_region`（`fallbacks == 0`）、プレビューレベル 1・レベル 2（`plan_level(1)`・`plan_level(2)`）の無パニック完了を確認する。シードは `testing::m20_args::m20_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `m20_args`）。
- `m21_args`：M21 で新設した全 8 マスク操作（`mask.shape`・`mask.paint`・`mask.combine`・`mask.refine`・`mask.wand`・`mask.color_range`・`mask.fill`・`mask.erase`。M21 段 7。`testing::m21_args`）の引数・形式組・`FixedRect`・`FixedPath`（不正 `FixedPointList` 文字列含む）・`MaskStrokes`・`Indexed8` `wand` 制約を変異させる。先頭の 12 バイト（`M21ArgsHead`）で操作・主入力全 9 形式・副マスク形式（`Gray8`/`Gray16`/不正 `Rgb8`）・1〜24 px または複数タイル角境界 `260×260`・絵柄・シード・切り出し矩形・`Reach::Empty` ダミーキャリア検証フラグを決め、残りを構造化記録または `{` 始まりの生 JSON として読む。凍結した範囲の外（`out_of_frozen_range`）や `Indexed8` `wand` 非ゼロ許容差を受け付けないこと、推論形一致、決定性、`render_cached`（`verify_hits: true`）一致、`apply == apply_region`（`REGION = true` 操作は `fallbacks == 0`、複数タイル `mask.refine` の `morph`＋`feather` 角タイル含む）、`plan_level(1)`/`plan_level(2)`（`Reach::Empty` ダミーキャリア含む）、`mask.paint` の `apply_appended` 一致を確認する。シードは `testing::m21_args::m21_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `m21_args`）。
- `m22_args`：M22 で導入した `layer.blend` v2 全 20 合成モード × 3 `composite`（`over`/`atop`/`mix`［不正組 `BadParams`・曖昧 `Dim::AtMost` `BadInput` 含む］）× 全 9 画素形式 × オフセット × マスク × `Op::migrate(1)`（v1 正当移行の v2 1 ビット一致 vs v2 専用キー `UnknownVersion` 拒否）・スキーマ 5 非描画 `NodeMeta`（128 文字／512 バイト／制御文字・`locked`・`role`・空正規化・`Edit::SetNodeMeta` の `Engine::delta == Area::Empty`・0 ミス）・`Edit::SetMultiParams`（原子的複数更新・重複拒否・無汚染ロールバック）を変異させる（M22 段 7。`testing::m22_args`）。凍結範囲外拒否（`out_of_frozen_range`）、決定性、`render_cached`（`verify_hits: true`）、`apply == apply_region`（`260×260` 複数タイル角境界含む）、`plan_level(1)`/`plan_level(2)` を確認する。シードは `testing::m22_args::m22_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `m22_args`）。
- `psd_layers`：PSD v1 / PSB v2 のレイヤー構造解析・1 パス一括口・エンコーダ往復をまとめて検証する（M22 段 7。`testing::psd_layers_fuzz`）。生バイト列（Raw 0 / PackBits 1 / ZIP 2 / ZIP+予測 3・8/16bit `Lr16`・極端／負座標外接矩形・20/28/36/38B マスク `-2`/`-3`・深い／不均衡 `lsct`/`lsdk`［>64 段拒否］・不正 UTF-16BE `luni`・クリッピング・未対応要素）で panic / OOM / `Internal` を起こさないこと、`inspect_layers` 成功時に 1 パス `shapes_batch`/`decode_batch` と個別 `shape`/`decode` が 1 ビット完全一致すること、および先頭 `KPSD` の構造化入力で `psd-kura-enc/1` の R2 決定性（2 回 1 バイト一致）と `psd-kura-dec/1` 往復整合を確認する。シードは `testing::psd_layers_fuzz::psd_layers_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `psd_layers`）。
- `m23_args`：M23 で拡張した `paint.actions` v2 の全動作（柔らかいブラシ／柔らかい消しゴム［全 15 合成モード × 全 9 形式 × 複数タイル `260×260`］・グラデーション［線形／円形／角度＋ブルーノイズ RPDF ディザ・2〜32 点・同位置ハードステップ］・修正 6 種［指先／コピースタンプ／修復 Poisson／覆い焼き・焼き込み／スポンジ／ぼかし・シャープ・0 ダブ微小区間込みチャンク分割 E21 1 ビット一致・`Heal` 透明隣接 Neumann／狭ネック／孤立島／`MAX_HEAL_BBOX_AREA` 境界］）・`Op::migrate(1)`（v1 正当移行 vs v2 専用動作 `UnknownVersion` 拒否）・`EditSession::preview_continue_if` ランダム編集列（`merge == None` 固定・`created` 引き継ぎ・`same_content(head)` 仮値消去・エラー無汚染・E4 描画一致）を変異させる（M23 段 7。`testing::m23_args`）。凍結範囲外拒否（`out_of_frozen_range`）、`Op::numeric_for` 一致、決定性、`render_cached`（`verify_hits: true`）・`apply_appended` 一致、`render_area` 一致、`plan_level(1)`/`plan_level(2)` を確認する。シードは `testing::m23_args::m23_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `m23_args`）。
- `m24_args`：M24 で新設した変形 4 操作（`image.transform` v1・`image.perspective` v1・`image.warp` v1・`image.liquify` v1）を全 9 画素形式 × 複数タイル角境界 `260×260` × 無効化ノード × 隠し引数（`previewBounds`/`previewLevel`/`scaleLevel`/`size`）で網羅変異させ、`SelectionTransform` 外殻 `mix` ダイヤモンドおよび `SpaceMap::Reset` メタデータ破棄契約も併せて検証する（M24 段 7。`testing::m24_args`）。独立の凍結範囲検査（`out_of_frozen_range`：浮動小数整数 `8.0` 正規化・`prevDab` 座標範囲・隠し引数・無効化ノードを含む）、出力形一致、決定性、`render_cached`（`verify_hits: true`）、`render_area` 1 ビット一致、`plan_level(1)`/`plan_level(2)`、`image.liquify` の 0 ダブ微小チャンク分割 E21 1 ビット一致および小容量／0 容量 `NodeCache` での `OpState`（`SparseDispField`）退避フォールバック一致を確認する。シードは `testing::m24_args::m24_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `m24_args`）。
- `m25_args`：M25 で新設した 3 操作（`text.render` v1・`shape.render` v1・`layer.effects` v1）と `text.render`/`shape.render` → `layer.effects` 連結チェーンを構造化入力および生 JSON の両面から網羅変異させる（M25 段 7。`testing::m25_args`）。`text.render` の横／縦・点／ボックス・禁則・BiDi・可変軸・主＋補助フォント・TTC `faceIndex`・塗り／縁取り・`scaleLevel`・`text_layout_metrics` 寸法一致、`shape.render` の全 7 図形＋複合 3 次ベジェパス・**`shape_to_vector_path` 変換前後 1 ビット完全一致不変条件**・3 配置ストローク・奇数長／負オフセット破線・0 長さ退化、`layer.effects` の 4 効果 × 全 9 形式 × `260×260` 複数タイル境界（上流 `adjust.exposure` 穴あきタイルチェーン含む）× `Tile::Zero` × `previewPad` の E18 `render_area` 1 ビット一致＆`fallbacks == 0`、`Dim::AtMost` チェーンの `SpaceMap` 確定・`plan_level(1)`/`plan_level(2)`、および独立凍結範囲判定（`out_of_frozen_range`）を確認する。シードは `testing::m25_args::m25_args_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `m25_args`）。
- `font_decode`：M25 で新設した純 Rust フォントデコーダ `FontCodec`（`font-kura-dec/1`：TTF / OTF / TTC / WOFF 1.0 / WOFF2 / `sbix`）へ変異・破損・悪意あるバイト列（重複／循環 TTC オフセット・過剰 `numFaces`/`numTables`・WOFF 1.0 展開爆弾／サイズ不一致／重複・未ソートタグ／末尾ゴミ／`compLength > origLength`）を投入する（M25 段 7。`testing::font_decode_fuzz`）。`shape`/`decode` の整合・上限遵守・2 回復号決定性、さらに復号成功時は `skrifa`/`harfrust`/`text.render` v1 描画まで通してパニック 0（上流クレートの破損 `glyf` パニック含む `catch_unwind` 防護）・`Internal` 0・100% 決定的動作を確認する。シードは `testing::font_decode_fuzz::font_decode_seeds`（`tests/fuzz_smoke.rs` の対象の名前も `font_decode`）。
- `ml_wire`：M26 で新設した別プロセス ML ワーカー `--kura-ml-worker`（`kura-core` 側・`kura-engine` 完全非接触。M26 段 5。`kura_core::ml_worker::fuzz::fuzz_ml_wire`）のワイヤプロトコル・純整数双線形リサイズ・ハーメティック子側 `serve_request`・`CodecSet::pinned()` による小寸 `Gray8` PNG 符号化決定性＆復号 1 ビット往復一致・`alloc_limit_bytes` を構造化変異で網羅検証する。生フレーム（チャンク分割不変性・マジック前置のペイロード一致長／巨大長ヘッダ検査）、構造化 `RequestHead`/`ReplyHead`（往復一致・末尾ゴミ拒否）、`resize_gray8_bilinear`（異常寸法／巨大寸法早期拒否・2 回決定性・値域 `[min, max]` 保持・恒等性・水平＆垂直反転対称性）、ホスト任意 FS に一切触れないハーメティック `child::serve_request`（`input_path`/`output_path` を固定相対パスへサニタイズした応答整合）、小寸 `1..=64 × 1..=64`（上限 `4,096 px`）`Gray8` PNG の `CodecSet::pinned()` 2 回符号化 1 バイト一致＋復号 1 ビット一致（上限 `128 px / 4,096 px`）および任意破損バイト列の PNG 無パニック復号、`alloc_limit_bytes` 単調性＆`MlGenerator::parse` で panic・オーバーフロー・不変条件違反がないことを確認する（常時スモークは `crates/kura-core/tests/ml_worker.rs::e94_ml_wire_fuzz_smoke`、シードは `ml_wire_seeds`）。

- `encode_ogg`：先頭の 19 バイト（`kura_test_support::testing::FUZZ_ENCODE_HEADER`）で設定（品質 −1〜10・レート・チャンネル 1〜9・長さ 0〜16,384 フレーム）とメタデータ（ループ点：なし・(a, b)・始まりか終わりが u64 の端に近いもの。長さの外・長さ 0・逆向きを含む。タグ：0〜4 個。既知の名前とその別名（DESCRIPTION・小文字ちょうどの `cprt`）・大文字と小文字だけが違う名前・書けない名前と、空・`=` を含む・NUL・4,096 バイトの前後・70,000 バイトの値）を決め、残りを f32 のビット列（NaN・∞・巨大な値を含む）としてサンプルにし、自作の Ogg Vorbis のエンコーダで書いて、すべての ogg のデコーダで読み直す（長さ・レート・チャンネルが元と同じか）。書けない形（レート・チャンネルの範囲の外）は拒否すること、書けると応答した形は拒否しないことも確認する。メタデータは、書いたコメントヘッダを読んで、LOOPSTART・LOOPLENGTH が `start < end ≤ 長さ` のときだけ正しい値で書かれること、読み取りが同じタグにまとめる名前（大文字と小文字だけの違い・DESCRIPTION と COMMENT・小文字ちょうどの `cprt` と COPYRIGHT）が重複しないこと、`ENCODER=ogg-vorbis-kura-enc/1` があること、読み直したループ点が書いたものと同じこと、読み直したタグを書き直したときのコメントが書いたものと同じこと（読み取りが同じタグにまとめる名前の違いを除いて）を確認する。見出しの並びは `kura_test_support::testing::fuzz_encode` の説明、シードの作り方は `fuzz_encode_input`・`fuzz_encode_input_meta`。

## 用意

- nightly と cargo-fuzz、カバレッジの集計には llvm-tools が要る。ルートのワークスペースには入れていない。

```bash
rustup toolchain install nightly --profile minimal --component llvm-tools-preview
```

```bash
cargo install --locked cargo-fuzz
```

- シード：`crates/kura-engine-tests/tests/fuzz_smoke.rs` の `targets()`（各形式の小さなファイル・`fixtures/`・自作のエンコーダの出力・`encode_ogg` の見出しとサンプル）、デコーダのゴールデンに凍結した作り方（`FileGen`）、登録されたすべての操作の例（1 ノードの文書）。`fuzz/corpus/<対象>/` に書き出す（git には入れない）：

```bash
cargo test -p kura-engine-tests --test suite fuzz_smoke::export_seeds -- --ignored
```

## 回す

1 つの対象を回す（`fuzz/` で）：

```bash
cargo +nightly fuzz run decode_svg -- -max_total_time=1800 -rss_limit_mb=4096 -timeout=20
```

- 落ちても止めずに続けるときは `-fork=1 -ignore_crashes=1 -ignore_ooms=1 -ignore_timeouts=1` を足す。見つけた入力は `fuzz/artifacts/<対象>/` に残る。
- 既定のビルドは release ＋デバッグの検査（整数のあふれも panic になる）＋ AddressSanitizer。
- 見つけた入力は stable の再生のテストでも流せる（`target/fuzz-smoke/<形式>-<名前>.bin` に置いて `replay`）。修正したら、`crates/kura-engine` のテスト（壊れた入力の回帰テスト）に足す。

## カバレッジを集計する

育ったシード（`fuzz/corpus/<対象>/`）で、どの行に届いたかを集計する：

```bash
cargo +nightly fuzz coverage decode_svg
```

```bash
LLVM_COV=$(rustc +nightly --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/llvm-cov; $LLVM_COV report target/aarch64-apple-darwin/coverage/aarch64-apple-darwin/release/decode_svg -instr-profile=coverage/decode_svg/coverage.profdata -ignore-filename-regex='(\.cargo/registry|rustc/|fuzz_targets)'
```

- 1 つのファイルの届いていない行（回数が 0 の行）を見る：

```bash
$LLVM_COV show target/aarch64-apple-darwin/coverage/aarch64-apple-darwin/release/decode_psd -instr-profile=coverage/decode_psd/coverage.profdata ../crates/kura-engine/src/codec/psd.rs | grep -E '^ +[0-9]+\| +0\|'
```

- 届いていないところにシードで届くなら、`fuzz_smoke.rs` のシード（`targets()`・`FileGen`・操作の例）を足して書き出し直す。

## nightly がないとき

同じ対象を stable で変異させる `crates/kura-engine-tests/tests/fuzz_smoke.rs` を回す（カバレッジは見ない）：

```bash
KURA_FUZZ_SECS=60 cargo test --release -p kura-engine-tests --test suite fuzz_smoke::long -- --ignored --nocapture
```

- `KURA_FUZZ_ONLY=svg,wav` で対象を選べる。見つけた入力は `target/fuzz-smoke/<対象>-<回>.bin` に残る。
- 修正したら、残った入力を流し直して確認する：

```bash
cargo test --release -p kura-engine-tests --test suite fuzz_smoke::replay -- --ignored --nocapture
```
