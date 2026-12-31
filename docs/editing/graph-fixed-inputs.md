> [← docs/editing.md（編集エンジン仕様・目次）](../editing.md)

## 20. 分岐の文書と固定の素材（M20 の計画）

M20（分岐の文書と固定の素材・UI なし）で作るものの仕様（2026-12-20 の計画。ADR-249・ADR-260）。段ごとに実装し、段の中で決めること（§20.9）と実測をこの節（§20.10）に書き足す。今ある規則（§4.1 のスキーマ 3・§5.2 の「v1 では色の変換をしない」・§12.5 の 2 つ目からの入力の全体要求・§12.7 の `NotLinear`・§12.12 の線形構造の編集操作・§14 の単一入力保存）は、それぞれを改める段までは今のものが正で、改め方をここに書く。計画と各段は M19 と同じく「受け入れテストを先に失敗する形で書く → 実装 → `/verify` → 独立したレビュー → 修正 → コミット」で進める。

- **ねらい**：マスク（M21）・レイヤー（M22）・文字と図形（M25）・機械学習の結果（M26）の土台として、メインチェーン（今の線形の操作のチェーン）にブランチを `layer.blend` でつなぐ DAG 文書を、線形のチェーンと同じように速く・少ないメモリで描けるようにし、固定の素材（`InputRole::Fixed`）の永続化・GC 保護・再構築と、行列＋TRC プロファイルの ICC 色管理を、決定性とバージョンの契約（§8）の上で固める。
- **対象外（M20）**：UI（レイヤーパネル・選択ツール・色空間切替の画面は M21・M22 以降）／通常以外の合成モード（乗算・スクリーン等は M22）／固定の素材をまとめるレシピのファイル（`.kurarecipe` のバンドル。§15 は M22 に回す）／PSD・aseprite のレイヤー展開読み込みと PSD 書き出し（M22）／CMYK・印刷・HDR・32 ビット浮動小数の画像・RAW の現像・CLUT（`A2B*`/`B2A*`）ICC プロファイルの変換（ADR-249 (5)）／フレームの列に対する `layer.blend` の持ち上げ（v1 は `Lift::None` で 1 枚の画像だけ）。
- **後の候補**：通常以外の合成モードとグループ・クリッピング（M22）、マスク生成・整形ノード群（M21）、`layer.blend` のフレームの列対応（アニメレイヤー）、固定素材のレシピバンドル（M22 の PSD 書き出しの束設計と統合）、出力色空間の明示選択 UI（M22）。

### 20.1 疎なゼロタイル・`image.blank`・任意入力ポート・`layer.blend` v1（段 1）

- **疎なゼロタイル（`value::raster`）**：
  - `Raster` の各タイルを、全バイトが `0` の `Tile::Zero` と、ヒープ上のバイト列を持つ `Tile::Data(Arc<Vec<u8>>)` で表す。
  - **Straight Alpha とダイジェストの不変**：§5.2 の「アルファは常にストレートで、α = 0 でも RGB を保持する」および `kura-img-v1` ダイジェスト（§8.6）を 1 ビットも変えないため、**全バイトが `0` のタイルだけ**を `Tile::Zero` にする（α = 0 でも RGB が非ゼロのタイルは `Tile::Data` のまま保つ）。
  - `Tile::Zero` の読み取りは、最大タイル容量（`256 × 256 × 8 = 512 KiB`）の静的ゼロ配列スライスからそのタイルの実バイト長を切り出して返し、ヒープ確保を **0 バイト**にする。`Raster::try_tile_mut` や `Raster::update_tiles` で書き換える瞬間にだけ `alloc_zeroed` で CoW 実体化する（`Raster::tile_mut` でも同様に CoW 実体化する）。
  - `Value::chunks`（`NodeCache` のメモリ数え上げ。§12.3）は `Tile::Zero` を出力せず 0 バイト計上とする。これにより、24MP RGBA8 の空レイヤーや一部だけ描いた画素レイヤーのメモリ消費は非ゼロタイルの数に比例する。
  - `Raster::shares_tile` と `delta::refine`（§12.6）は、`Tile::Zero` 同士を共有とみなす（ただしどちらかが `holes` で無効なタイルなら共有とみなさない従来の規則を厳守する）。`Raster::is_zero_tile(tx, ty)` を用意し、下流の `layer.blend` 等が O(1) で透明タイル短絡を行えるようにする。
  - `Raster::from_tile_fn`・`from_tiles_picked`・`update_tiles` 等のタイル生成口で、書き上がったタイルが全バイト `0` なら自動的に `Tile::Zero` として格納する（値・ダイジェストを変えず、既存の `image.canvas`・`image.pad`・`image.rotate`・`paint.actions` 等も疎タイルの恩恵を受ける）。
- **0 入力生成操作 `image.blank` v1**（`ops/image/blank.rs`）：
  - 空の画素レイヤーブランチ（M22）やテスト用のブランチの起点となる 0 入力操作。`Signature { inputs: &[], lift: Lift::None, numeric: Numeric::Exact, meta: MetaAccess::Write }`。
  - 引数（既定値あり、`deny_unknown_fields`）：
    - `width`：`ParamKind::Int { min: 1, max: COORD_LIMIT, step: 1 }`、`Unit::Px`、既定 `256`、`Origin::Source`（推論で `Limits::max_dim`・`max_value_bytes` を検証）。
    - `height`：同左。
    - `format`：`ParamKind::Enum`（`"gray8" | "grayA8" | "rgb8" | "rgba8" | "gray16" | "grayA16" | "rgb16" | "rgba16"`、既定 `"rgba8"`。パレットを持たないため `Indexed8` は受けない）。
    - `color`：`ParamKind::Color { alpha: true }`、既定 `[0, 0, 0, 0]`（8 ビット RGBA）。既存の `imaging::pixels::color_bytes(format, color)` で検証・変換する（16 ビット形式は §5.2 の深さ変換 `× 257` で展開、グレー形式は `r == g == b` のみ、アルファなし形式は `a == 255` のみ。`rgba8`/`rgba16`/`grayA8`/`grayA16` の `[0, 0, 0, 0]` や `rgb*`/`gray*` の黒 `[0, 0, 0, 255]` など、形式の 1 画素表現が全バイト `0` になる場合は全タイルを `Tile::Zero` とし、24MP でもヒープ確保 ≒ 0 B で生成する）。
  - `REGION = true`（`apply_region` は要求タイルだけを生成または `Tile::Zero` を置く）、`Preview::Scaled`（`preview_params` で `width`・`height` を `⌈n / 2^k⌉` に縮める）、`work_bytes` は `Work::ZERO`。
  - **0 入力ノードの境界安全性**：入力 0 を持たない操作は `enabled = false` を `compile`（および `EditSession`）で拒否する（入出力の型が同じ操作だけ外せる §4.1 の規則どおり）。また `Plan::space_chain`・`Plan::time_chain`・`pass_through` 等が 0 入力ノードを安全に扱えること（入力 0 がなければ `None`／エラー、メインチェーン走査でブランチ先の 0 入力ノードを踏まないこと）を単体テストで固定する。
- **任意入力ポート（`PortSpec::optional`）**：
  - `op::PortSpec` に `pub optional: bool`（既存操作はすべて `false`）を足し、末尾の連続する任意ポートを省略できるようにする（途中のポートだけ `optional: true` で後ろに必須ポートがある定義は登録表・適合テストで拒否する）。
  - `op::expect_inputs` は `必須数 <= inputs.len() <= sig.inputs.len()` を確認し、渡されたポートごとに `accepts` を照合する。`specta` の型出力（`src/ipc/bindings.ts`）に `optional: boolean` を反映する。
- **合成操作 `layer.blend` v1**（`ops/layer/blend.rs`）：
  - `Signature`：入力 0 `base`（必須、`Image`）・入力 1 `top`（必須、`Image`）・入力 2 `mask`（任意 `optional: true`、`Image`。推論で `Gray8`・`Gray16` のみ許可し、それ以外は `BadInput`）。`Lift::None`、`MetaAccess::Map`、`Numeric::Exact`（整数凍結式により全ターゲットでゴールデン `*`）。
  - 引数（既定値あり、`deny_unknown_fields`）：
    - `mode`：`ParamKind::Enum(&["normal"])`、既定 `"normal"`（M20 は通常のみ。M22 で他モードを追加）。
    - `opacity`：`ParamKind::Float { min: 0.0, max: 1.0, step: 0.01 }`、既定 `1.0`（`0.0`〜`1.0` の有限値のみ）。
    - `offset`：`ParamKind::Point`（`IPoint`）、既定 `{ "x": 0, "y": 0 }`、`Origin::Source`（`base` 座標系における `top` 左上の配置位置）。
  - **座標系・出力サイズ・メタデータ**：
    - 出力の大きさは常に `base` と同じ（`SpaceMap::Identity`、`TimeMap::Identity`）。`base` のメタデータ（格子・ピボット・スライス・ICC・EXIF）を引き継ぐ。
    - `top` の画素 `(tx, ty)` は `base` の `(tx + offset.x, ty + offset.y)` に重なる。`base` の範囲外はクリップし、`top` が覆わない領域は透明（`α_top = 0`）とみなす。
    - `mask`（任意）は **`base` 原点 `(0, 0)` 基準**で `(x, y)` を参照し、`mask` の範囲外は `0`（非適用）とする（M21 の部分マスク・疎マスクをそのまま接続できる）。`mask` 省略時は全画素最大値（`65535`）と同等。
  - **出力の画素形式（推論で決定）**：
    - ビット深度：`base`・`top` のいずれかが 16 ビットなら 16 ビット、そうでなければ 8 ビット。
    - 色／グレー：`base`・`top` のいずれかが `Rgb*`・`Rgba*`・`Indexed8` ならカラー、両方 `Gray*`・`GrayA*` ならグレー。
    - アルファ有無：**`base` が不透明形式（`Rgb8`・`Rgb16`・`Gray8`・`Gray16`）のときは、不透明下地の上に何を合成しても出力は常に不透明になるため、出力も不透明形式を維持する**（例：`Rgb8 + Rgba8 → Rgb8`、`Rgb16 + Rgba8 → Rgb16`、`Gray8 + Rgba8 → Rgb8`、`Gray8 + GrayA8 → Gray8`）。`base` がアルファ付き（`Rgba*`・`GrayA*`）または `Indexed8` のときはアルファ付き（`Rgba8`/`Rgba16`/`GrayA8`/`GrayA16`）とする。これにより写真編集での 33% メモリ増と JPEG 保存時の `Loss::Alpha` 誤警告を防ぐ。
  - **通常合成の凍結式（作業色空間の符号化値・Straight Alpha・整数凍結）**：
    - 作業色空間（§20.6）の符号化値上で計算する（Photoshop・Pixelmator 慣例および M22 PSD 互換。ADR-251 (1) と整合）。
    - 出力ビット深度の最大値を $M$（8 ビットは $255$、16 ビットは $65535$）とし、入力の深さ変換（8 → 16 は $\times 257$）・グレー→RGB（$R=G=B$）・`Indexed8` パレット展開は §5.2 の凍結式を使う。不透明入力のアルファは $M$ とする。
    - 不透明度の整数化：$o = \lfloor \text{opacity} \cdot 65535 + 0.5 \rfloor \in [0, 65535]$（`u32`）。マスク値 $m \in [0, 65535]$（`Gray16` はそのまま、`Gray8` は $v \times 257$、省略時は $65535$、範囲外は $0$）。
    - 整数丸め除算 $\text{round\_div}(n, d) = \lfloor (2n + d) / (2d) \rfloor$（`u128`／`u64`）を用いて、実効ソースアルファを $a_s = \text{round\_div}(a_{\text{top}} \cdot o \cdot m,\; 65535^2) \in [0, M]$ とする。
    - 画素ごとの出力：
      1. $a_s == 0$ のとき：出力は `base` を出力形式へ広げた画素そのまま（`base` の $\alpha = 0$ 時の RGB も保持する）。
      2. $a_s == M$ のとき：$a_{\text{out}} = M$、$c_{\text{out}} = c_{\text{top}}$。
      3. $a_b == M$ かつ $0 < a_s < M$（不透明下地を含む）のとき：$a_{\text{out}} = M$、$c_{\text{out}} = \text{round\_div}(c_{\text{top}} \cdot a_s + c_b \cdot (M - a_s),\; M)$。
      4. $a_b == 0$ かつ $0 < a_s < M$ のとき：$a_{\text{out}} = a_s$、$c_{\text{out}} = c_{\text{top}}$。
      5. 一般（$0 < a_b < M$ かつ $0 < a_s < M$）のとき：乗算済み重み $w_s = a_s \cdot M$、$w_b = a_b \cdot (M - a_s)$、$w_{\text{out}} = w_s + w_b$ とし、$a_{\text{out}} = \text{round\_div}(w_{\text{out}},\; M) \in [1, M]$、各色チャンネル $c_{\text{out}} = \text{round\_div}(c_{\text{top}} \cdot w_s + c_b \cdot w_b,\; w_{\text{out}}) \in [0, M]$。
      6. なお $a_{\text{out}} == 0$ となる合成結果は常に全チャンネル `0` を返し、疎な `Tile::Zero` 性を保つ（`"normal"` では規則 1 に包含され、M22 で追加する他合成モードでも崩さないための不変条件。規則 1 で `base` の既存 `α = 0` RGB を保つ場合を除く）。
  - **タイル単位の高速短絡（ビット完全一致）**：
    - 出力形式が `base` と同じとき、`opacity == 0.0`・出力タイルが `top` の配置矩形と交差しない・出力タイル位置の `mask` が範囲外または `Tile::Zero`・出力タイルが重なる `top` 側タイル（`offset` が 256 の倍数でない任意位置でも最大 4 枚）のすべてが範囲外または `Tile::Zero` のいずれかなら、O(1) 判定で **`base` タイルを `Arc` のままゼロコピー共有**する（規則 1 とビット完全一致）。
    - `REGION = true`（`apply_region` 対応）、`Preview::Scaled`（`preview_params` で `offset` を `scale_point` でレベル `level` へ縮める。`mode`・`opacity` はそのまま）。`enabled = false` は入力 0（`base`）をそのまま通す（レイヤー非表示と同等）。
- **多入力ノードの `!node.enabled` パススルー修正と 0〜N 入力への周辺一般化（段 1）**：
  - **実行器の `!node.enabled` パススルー**：`render/area.rs`（`region_needs`）と `render/cache.rs`（`needed_for_outputs`）は `!node.enabled` のとき `inputs[0]` だけを描画対象にして `inputs[1..]`（`top`・`mask` ブランチ）をスキップする一方、現行の実行ループ（`area.rs:654-658, 702`・`cache.rs:1027-1029`・`render/mod.rs:314, 897`）は全 `node.inputs` を引いてしまい `Internal("入力の値がありません")` や誤った `ins_exact`／`release_schedule` を起こしうる。段 1 で **`!node.enabled` 時は `inputs[0]` のみを参照・`exact` 判定・`release_schedule` 登録**するよう統一する（0 入力操作の `enabled = false` は上で述べたとおり `compile` で拒否する）。
  - **現行 UI `addableOps` の単一必須入力ガードとテスト基盤の 0〜N 入力一般化**：`src/features/editor/opsCatalog.ts` の `addableOps()` は現状 `inputs[0]` のみを見ており 2 入力の `layer.blend` が現行の線形「操作を追加」メニューへ漏れ出るため、段 1 で **`inputs.filter(p => !p.optional).length === 1` の操作だけ**を `addableOps` に出すガード（および `EDIT_CATALOG` を全走査するテスト・`ja.ts` との整合）を入れる。また `crates/kura-engine/src/ops/mod.rs` および `crates/kura-engine/tests/{conformance,golden,random_docs,fuzz_smoke}.rs` 等の単一入力前提を 0〜N 入力（`image.blank` 0 入力・`layer.blend` 2〜3 入力）へ一般化する。

### 20.2 入力ごとの `Reach`・範囲の描画・変わった範囲の多入力対応（段 2）

- **入力ポートごとの `Reach` 申告（`op.rs`）**：
  - `Op` trait に `fn reach_for(p: &Self::Params, inputs: &[Shape], port: usize) -> Reach` を足す（既定実装は `port == 0` なら既存の `Self::reach(p, inputs)` を呼び、`port >= 1` は `Reach::Global`）。`DynOp` も同様に `reach_for` を公開する。既存操作の変更は不要。
  - `layer.blend` の `reach_for`：
    - `port == 0`（`base`）：`Reach::Same`（`opacity == 0` や範囲外でも保守的に `Same` で十分軽い）。
    - `port == 1`（`top`）：`opacity_u16(p.opacity) == 0` なら `Reach::Empty`（上流の不要計算を完全に省く）。それ以外で `base` と `top` の大きさが確定（`Exact`）のときは `Reach::Affine { m: IntAffine::translate(ox, oy), in_size: top_size, out_size }`（`out_size` は確定 `mask` があれば `min(base_size, mask_size)`、なければ `base_size`。`Reach::Affine.m` は入力→出力の順方向写像で、逆写像が出力 `[x0, x1) × [y0, y1)` を `top` 座標 `[x0 − ox, x1 − ox) × [y0 − oy, y1 − oy)` へ写像し、`top` の範囲外はクリップされ空になりうる）。大きさが `Dim::AtMost` のときは保守的に `Reach::Global`。
    - `port == 2`（`mask`）：`opacity_u16(p.opacity) == 0` なら `Reach::Empty`。それ以外で `base` と `mask` の大きさが確定（`Exact`）のときは `Reach::Affine { m: IntAffine::translate(0, 0), in_size: mask_size, out_size: base_size }` でマスク外タイルの不要評価を省き、`Dim::AtMost` のときは `Reach::Same` とする。
- **範囲の描画（`render/area.rs`）**：
  - `region_needs` の後ろからの走査で、`image_regional` が真のノードは `node.inputs` の各ポート `k` ごとに `reach_for(..., k)` の `backward_in` で必要範囲を逆写像して上流へ加算する（従来の「入力 0 だけ逆写像し、2 つ目以降は一律 `Area::All`」を改める）。
  - `image_regional` は、`node.op.region()` が真・申告解析なし・音声でないことに加え、**全入力ポートの `reach_for` が `Reach::Global` でない**こと（または 0 入力の `image.blank` であること）を条件とする（1 つでも `Global` のポートがあれば全体描画へ落とす）。
  - `apply_region` の検証：`holes_read` 検査は全入力 `ins` に対してすでに走っている（`area.rs:709`）ため、どの入力ポートの依存外タイルを読んでも `PassError::Hole` で安全に全体描き直しへ落ち、テストは `fallbacks == 0` を確認する。
- **変わった範囲（`render/delta.rs`）**：
  - `delta::forward` の「2 つ目からの入力が非空なら一律 `Area::All`」を改め、各入力ポート `k` の上流変化範囲 `ins[k]`（非空のもの）を `reach_for(..., k).forward_in` で出力座標系へ写像した**和集合**を返す（`Indexed8` 入力のパレット変更は `pixels_only` に従い `All` を維持する）。
  - `layer.blend` の `param_change`・`effect`：`opacity` のみの変更や `enabled` 切替では、`top` の配置矩形（`mask` があればその交差）に絞った範囲を返す（`offset` 変更時は旧配置矩形 ∪ 新配置矩形）。
- **性質テスト拡張**：`tests/region.rs` の `reach_is_sound` を全入力ポート（`port = 0..inputs.len()`）で依存外を破壊して検証する形に広げ、E18・E31 のランダム文書生成（`testing::region`）に分岐・`layer.blend`・`image.blank` を加える。

### 20.3 プレビューのレベル（`plan_level`）の分岐 DAG 対応（段 3）

- **`LevelFallback::NotLinear` の撤廃**：
  - `Engine::plan_level` の「主入力 1 つ・出力 1 つ・各ノードの入力が直前の 1 つ」の制限を外し、複数入力（`Primary`＋`Fixed`）・0 入力ノード（`image.blank`）・合流ノード（`layer.blend`）・ダイヤモンド構造（マスク付き調整 `blend(下, op(下), mask)`）を含む一般の DAG をレベル 1〜3 で計画できるようにする（出力は従来どおり量子化しない 1 枚の画像出力 1 つを前提とし、音声・量子化・複数出力は `NotImage` 等でレベル 0 に落とす）。
- **複数 `Downscale` 継ぎ目の非衝突設計**：
  - ブランチごとに継ぎ目が入りうるため、単一定数 `SEAM_NODE = NodeId(u32::MAX)` だけでは複数継ぎ目を表せない。また `u32::MAX - k` のような単純減算は、外部 JSON が `next_id == u32::MAX` 付近のノード ID を持つ文書と衝突するおそれがある。
  - **対策**：
    - 文書ノードの ID 空間と合成継ぎ目ノードの ID 空間を構造的に分離する（例：文書ノードの最大 ID 上限を `MAX_USER_NODE_ID = u32::MAX - 0x10000` と明示して `check_structure`・`doc::load` で予約領域を保護し、`Downscale` 継ぎ目ノードは予約帯または `Plan` 内の継ぎ目表 `(source: PortRef, level: u8) -> NodeId` で一意割り当てする。線形文書で継ぎ目が 1 つだけのときは従来の `SEAM_NODE`（先頭スロット）を使い、既存テストとの互換も保つ）。
    - `LevelPlan` に全継ぎ目の対応（`seams: Vec<(PortRef, NodeId)>`。単一継ぎ目互換の `seam` 補助も残す）を持たせ、`cache.rs` の `DOWNSCALE_ID` 差分再縮小判定は `node.op.id() == DOWNSCALE_ID`（既に ID ではなく操作 ID で判定済み）と各継ぎ目ノード自身の `LastRun` を使う。
    - `kura-core/src/edit/editor/histogram.rs` の `SeamLastGuard` および `image_tools.rs` は単一の `SEAM_NODE` ではなく、粗いレベルの計画が生成する**すべての `DOWNSCALE_ID` 継ぎ目ノード**（`plan.seam_node_ids()`）の `cache.last` を退避・復元する形に一般化する。
- **ダイヤモンド × `ScaledFullAnalysis` の 2 パス規則**：
  - M21 のマスク付き自動補正（`base` が `adjust.auto_levels` と `layer.blend` の両方に分かれ、さらに `blend` の下で別の調整・合成が続く形）で 24MP `base` を二重縮小せず、かつ `ScaledFullAnalysis` の `need_ports` が常に等倍（レベル 0）を指すことを保証するため、次の 2 パスで計画を組む：
    1. **パス 1（`full_set` の決定）**：等倍の計画（位相順）で、以下をすべて等倍必須集合 `full_set`（ポート集合：入力＋ノード）に入れる：
       - 有効な `Preview::FullOnly` ノードと、そのすべての祖先ポート。
       - 有効かつ解析を申告する `Preview::ScaledFullAnalysis` ノードの解析入力ポート（`need_ports` が指す上流ポート）と、そのすべての祖先ポート。
       - レベル 1 以上で推論できない・`Preview::Scaled` で解析を申告する等、フォールバック条件の事前検査対象。
       - （帰結：自動補正レイヤーの直下にある `base` 側の合成チェーンは `full_set` に入り等倍で評価される。自動補正の引数ドラッグ時は解析キャッシュ＋共有継ぎ目ヒットで高速パスに入り、上流変更時は等倍再計算で NFR-11 対象外となる点は M19 段 5 と一貫する。）
    2. **パス 2（共有継ぎ目挿入とレベル k 構築）**：`full_set` 内のノードは等倍のまま共有し、`full_set` のポート `P` が `full_set` 外（レベル k で描くノード）から参照される**境界出力ポート `P` ごとに、`Downscale` 継ぎ目ノードを高々 1 つだけ生成・共有**する（同じ `base` を複数ノードがレベル k で読むダイヤモンドでも縮小は 1 回だけ）。`full_set` 外のノードは、レベル k 入力の形と等倍入力の形を渡して `preview_params`・再推論を行う（`ScaledFullAnalysis` の `need_ports` は元の等倍ポート `P` をそのまま指す）。
- **ブランチ別 `Indexed8` の扱い**：
  - 従来はチェーンのどこかに `Indexed8` があると計画全体が `LevelFallback::Indexed` でレベル 0 に落ちていた。分岐文書では、ドット絵スタンプ等の `Indexed8` 固定素材枝が 24MP 写真のメインチェーン全体をレベル 0 へ落とさないよう切り分ける。
  - **規則**：最終出力またはレベル k で `Indexed8` のまま扱う必要があるチェーンは従来どおり `LevelFallback::Indexed` でレベル 0 に落とすが、`Indexed8` のポートが `full_set` の境界にある場合、その下流（例：`layer.blend` が `Rgba8`/`Rgb8` へ広げる）でパレット番号の意味を保たなくてよいなら、`Downscale`（`smooth_format(Indexed8) == Rgba8`）を通してレベル k の `Rgba8` に縮めて合成に参加させる。パレット操作（`palette.replace` 等）や最終出力が `Indexed8` のままの経路は従来どおりレベル 0 に落とす。
- **部分計画（`compile_port_plan`）の入力射影整合**：
  - `histogram.rs` や `Step::AutoAdjust` が中間ポートまでの部分計画を組む際、到達可能なノードと**到達可能な `InputId` のみ**を部分計画の `inputs` に含める（または呼び出し側が `inputs` マップを部分計画の `plan.inputs` でフィルタして渡す）ことで、固定素材が複数ある文書でも `inputs.len() != plan.inputs.len()` エラーを起こさずに部分計画を描画できる。

### 20.4 キャッシュ戦略・DFS トポロジ順の見積もり・エディタの予約枠（段 4）

- **メインチェーン合成結果のキャッシュピン保持（`render/cache.rs`）**：
  - 現状の `focus_pins` は `focus` ノード自身の入力・出力・解析しか固定しないため、上のブランチのノードを編集中に、合流先の `layer.blend` の入力 0（下のメインチェーンすべての合成結果）や固定マスクが LRU から追い出されうる。
  - **改定**：`focus` ノードが指定されているとき、`focus` から出力へ至る依存経路（下流）をたどり、経路上で合流する多入力ノード（`layer.blend` 等）について、**`focus` の子孫ではない側の入力ポート（＝下のメインチェーンの合成結果・変更されないマスク・他枝の出力）の指紋も `focus_pins` に含める**。
  - **メモリ圧迫の安全弁（確定）**：レベル 1〜3 の縮小計画ではキャッシュ上限の 75%（24MP レベル 2 は 1 枚約 6 MiB のため 10〜20 レイヤー分すべてが余裕で収まる）、レベル 0（等倍、24MP RGBA8 で 1 枚 96 MiB）ではキャッシュ上限の 50% を追加ピンの安全弁とし、`focus` に最も近い合流点（ポート番号昇順＝メインチェーン優先）から固定して、超過する追加ピンは張らない（既存の `focus` 自身の入出力・解析ピンは常に最優先）。`unpin_after` でも描画後の実チャンク量に対して安全弁を再評価するため、疎なゼロタイルを含む層は実バイト数（数 MiB／0 B）で正確に計上される。
- **DFS トポロジ順と `estimate.peak` の抑制（`render/mod.rs`・`render/incremental.rs`・`render/preview.rs`・`render/estimate.rs`・`session`）**：
  - DAG のノード配列を幅優先（すべてのブランチの中間ラスタを先に作り、最後に `layer.blend` を並べる）にすると、`release_schedule` が全枝の中間値を合流まで解放できず、`estimate.peak` がレイヤー数 $L$ に比例して $O(L)$ 爆発する（24MP 10 レイヤーで 1 GiB 超）。
  - **標準順序（深さ優先・合流直前配置）**：`compile`・`compile_snapshot`・`plan_level` が `dfs_order`（明示的反復スタックの後行順 DFS）で計画ノード列を決定的に正規化し、さらに `EditSession` の DAG 構造の編集操作（§20.5）も DFS 順で文書を生成する（`Primary → spine_op → [branch_1_nodes] → blend_1 → [branch_2_nodes] → blend_2 → ...`）。合流ノード直前でブランチを消費し `release_schedule` で即座に中間ラスタを落とすため、生きている中間値は常に「メインチェーンの現在値 1 枚＋現在評価中のブランチ 1 本分」の $O(1)$ に収まる（疎なゼロタイルにより空／部分レイヤーは実メモリも極小）。
  - 見積もり（`estimate.rs`・`Op::output_bytes`）は、全バイト 0 の `image.blank` を 0 B として扱い、`CacheProbe` ヒット済みのメインチェーンノードと合わせて過大な `TooLarge` 誤拒否と実測超過の両方を防ぐ。
- **エディタの予約枠（`budget::default_reserved`）の見直し（確定：現行 `min(1 GiB, 予算 / 2)` を維持）**：
  - 段 4 の 24MP 実測（§20.10）により、24MP 10 レイヤー RGBA8 でキャッシュ 150.9〜158.3 MiB・20 レイヤー RGBA8 で 211.2〜218.5 MiB・24MP フルサイズ固定素材 3 枚追加（外部入力計 343.3 MiB）でも 425.6〜432.9 MiB（すべて 1,024 MiB 枠内・追い出し 0 件、8 GB Mac 予算 2 GiB でも `admit_cached` 通過）に収まることを確認したため、8 GB Mac の保存／一括予算を圧迫しないよう現行の `min(1 GiB, 予算 / 2)` を維持する。

### 20.5 セッションの編集操作（`EditSession` の DAG ブランチ操作。段 5）

- **既存線形 3 操作のメインチェーン互換維持**：
  - 既存の `Edit::AddNode`・`RemoveNode`・`MoveNode` は、分岐のある文書でも**メインチェーン（主入力 `Primary` から各ノードの入力 0 をたどって出力 0 へ至る主チェーン）に対する操作**として一般化する（ブランチに属するノードをメインチェーンとして誤削除・誤接続しない。ブランチを持つ `layer.blend` の `MoveNode` は、そのブランチごと合流直前の DFS 順を保ってメインチェーン上を移動する）。これにより既存の線形 UI・既存テスト（E33・E4）がそのまま動作する。
- **最小 DAG 構造の編集操作（`Edit` へ追加。1 操作＝1 Undo 単位）**：
  - M21（マスク付き調整のダイヤモンドを 1 操作で差し込む）・M22（レイヤー追加・共有メインチェーンを消さないプライベート部分木削除・レイヤー順移動・マスク付け替え）・固定入力管理を `Edit::Replace` に頼らず差分計画（`compile_snapshot`）と安全検証の上で 1 Undo 単位として実行できるよう、次の最小プリミティブを `Edit`（serde `camelCase`・`specta` 対応）に追加する：
    1. **`InsertSubgraph`**：新規ノード列（`nodes: Vec<SubgraphNode>`。入力は `SubgraphPort::{Input, Node, New}` で既存ポートおよび配列内相対添字を記述）と、任意のつなぎ先（`splice: Option<SubgraphSplice>`。`Output`・`NodeInput`［末尾添字なら任意ポート追加］・`ReplaceConsumers`［この編集操作で足す新規ノード以外の全既存消費先を差し替え］の 3 種）を 1 操作で挿入し、反復 3 色 DFS で循環を検証して DFS 順へ整列する。`Committed.created` につなぎ先（なければ末尾）のルート／合流ノード ID を返す。
    2. **`RemoveSubgraph`**：指定ノード（`node`）を削除し、必要なら下流参照を `replacement: Option<PortRef>` へつなぎ直したうえで（参照が残るのに `replacement: None` なら `BadGraph`）、対象ノードの厳密な祖先のうち**他から参照されなくなったプライベートな上流枝ノードだけ**を逆位相順 1 パスで回収する（共有メインチェーン・共有ブランチ・無関係ノードは絶対に消さない）。
    3. **`RewireNode`**：既存ノードの入力ポート列（`inputs: Vec<PortRef>`）を付け替える（例：M22 のマスク任意ポート着脱・差し替え、入力接続先変更）。存在しないポート・自己参照・閉路・0 入力無効化・DFS 位相順再整列を検証し、無変更時は noop とする。
    4. **`AddInput` / `RemoveUnusedInputs`**：文書に非 `Primary` 入力スロット（`role: InputRole`・`decode: DecodeOptions`、`InputRole::Primary` は `BadGraph` で拒否）を既存最大 ID ＋ 1 で追加する編集操作（`reuse_existing: true` で同一 `(role, decode)` の既存スロットがあれば noop、`Committed.created_input` に新規追加 ID、`Snapshot::find_input` で検索可）と、どのノード・出力からも参照されていない非 `Primary` 入力スロットを掃除する編集操作（`InputRole::Primary` は絶対に消さない、無変更時は noop）。
- **検証・差分計画・テスト**：
  - `session/edit.rs` は変更部分の検証＋位相順（DFS 順）・非循環・`MAX_DOC_BYTES`・予約ノード ID の範囲の保護・E8 を確認する。
  - `Engine::compile_snapshot` は変更されないブランチ・メインチェーンの `PlannedNode` を `Arc` 共有する。
  - 受け入れテスト E33（素朴な参照モデルとの一致）と E4（エディタ経路 vs 一括経路の完全一致）に、ブランチ追加・ダイヤモンド挿入・部分木削除・入力付け替え・固定入力追加を混ぜたランダム編集列を追加する。

### 20.6 色の管理：ICC 行列＋TRC 変換と作業の色空間（段 6）

§5.2 の「v1 では色の変換をしない」をこの段で改める（ADR-249 (5)・ADR-260）。

- **文書スキーマ 4 と完全後方互換**：
  - `doc::SCHEMA` を `3 → 4` に上げ、`Graph` に `pub working_color_space: Option<WorkingColorSpace>`（JSON は `workingColorSpace`、スキーマ 3 の `doc_parts` ダイジェスト［E34］を不変に保つため `#[serde(default, skip_serializing_if = "Option::is_none")]`）を追加する。
  - `SCHEMA_STEPS` の `3 → 4` 移行は `workingColorSpace: None` を入れるだけ（形のみ移行）。また `Engine::delta` は前後の計画で `working_color_space` が変わったら出力全体を再描画（`everything(next)`）とする。
  - **`working_color_space == None`（既存スキーマ 3 文書すべて）**：色変換を一切行わない（v1 と完全同一の出力。既存の全ゴールデン・E2・E6・E7・過去版の作り直しが 1 ビットも変わらない）。
- **作業の色空間（`WorkingColorSpace`）**：
  - 値：`Srgb`・`DisplayP3` の 2 種（`#[serde(rename_all = "camelCase")]`：`"srgb"`・`"displayP3"`）。
  - **既定の選び方**（エディタで色管理を有効にして開く／固定素材を追加するときの規則）：文書の全入力が sRGB・GraySrgb・ICC なしなら `Srgb`、いずれかの入力が Display P3・Adobe RGB・ProPhoto（または sRGB 色域を超える有効な Matrix+TRC）なら **`DisplayP3`** を選ぶ（文書上で明示変更も可）。
  - **利点**：`Srgb`・`DisplayP3` はともに sRGB 伝達関数（TRC）を持つため、単一入力の Adobe RGB・ProPhoto 写真も入力境界で `DisplayP3` へ変換されることで、M19 の全線形光操作（`imaging::linear`）・全調整／効果・WKWebView `display-p3` 表示（ADR-257）がそのまま正確に機能し、4 空間では `ColorSpaceAssumed` 警告も出なくなる。
- **ICC 行列＋TRC パーサーと決定的変換（`imaging::icc` 拡張）**：
  - **解析対象**：ICC v2 / v4 の RGB Matrix+TRC プロファイル（ヘッダ色空間 `RGB `、PCS `XYZ `、CLUT タグ `A2B0..2`/`B2A0..2`/`D2B0`/`B2D0` なし、`rXYZ`/`gXYZ`/`bXYZ`＋`rTRC`/`gTRC`/`bTRC` を持つ有効プロファイル。sRGB・Display P3・Adobe RGB (1998)・ProPhoto RGB を含む一般の Matrix+TRC）および `GRAY`＋`kTRC` プロファイル。
  - **TRC の完全解析**（超越関数は `crate::math::pow` のみ、OS libm 禁止）：
    - `curv`：`n == 0`（線形 $y = x$）、`n == 1`（`u8Fixed8Number` の純粋ガンマ $y = x^{\gamma}$。Adobe RGB の `0x0233 = 563/256 ≈ 2.19921875`・ProPhoto RGB の `1.8` 等を正確に読む）、`n >= 2`（16 ビット表の区間線形補間）。
    - `para`：`funcType` 0〜4（負の底・0 除算・非有限値は破損として却下）。
  - **原色行列と色順応（凍結）**：
    - ICC PCS は D50 基準。`rXYZ`・`gXYZ`・`bXYZ` の符号付き `s15Fixed16Number` 列ベクトルで 3×3 行列 $M_{\text{src}}$ を組み、行列式が特異でないこと・白点の和が D50（`[0.9642, 1.0, 0.8249]`）と妥当範囲内であることを検証する。変換先の標準行列 $M_{\text{sRGB}}$・$M_{\text{P3}}$・$M_{\text{AdobeRGB}}$（Bradford D65→D50 順応済みの定数）および $M_{\text{ProPhoto}}$（D50 原生）と各逆行列を f64 定数で凍結する。
  - **変換式（Relative Colorimetric・D50 PCS・凍結）**：
    1. 入力の符号化値（8 ビット $v \in [0..255]$・16 ビット $v \in [0..65535]$）を、ソース TRC から f64 で構築した 1D 復号表（256 または 65,536 項目）で線形光 $(R_s, G_s, B_s)$ に変換する。
    2. 合成行列 $M = M_{\text{dst}}^{-1} \cdot M_{\text{src}}$（f64）を掛け、$[0.0, 1.0]$ へクランプして作業空間の線形光 $(R_d, G_d, B_d)$ を得る。
    3. 変換先 TRC（作業空間 `Srgb`/`DisplayP3` なら既存の `imaging::linear::Tables::encode` とビット一致；`AdobeRGB`/`ProPhoto` はそれぞれの凍結符号化関数・表）で 8/16 ビット整数へ戻す。
    4. アルファは変換せずそのまま保つ。`Indexed8` はパレットの各色（最大 256 色）へ同じ変換を適用して `Indexed8` のまま保つ。`Gray*` は `kTRC` を線形光化して作業空間 TRC へ変換する（`GraySrgb` → `Srgb`/`DisplayP3` は恒等近道）。
    5. ソースと変換先が同一プロファイル種別（例：`Srgb`→`Srgb`、`DisplayP3`→`DisplayP3`）なら恒等近道で画素を触らずタイル共有する。
    6. **変換不能プロファイル**：CLUT（`A2B*`/`B2A*`）・CMYK・破損・特異行列などの `Other` プロファイルは変換せず元の画素・ICC のまま通し、入力境界で `ColorSpaceAssumed` 警告（`node: None`）を 1 回出す（落ちない。ファズ `icc` ターゲットで破損入力耐性を検証）。なお、その下流に線形光で計算する調整／フィルタ操作がある場合は、元の非対応 ICC がそのまま届くため操作側でも sRGB TRC 仮定の `ColorSpaceAssumed` 警告（`node: Some(id)`）が別途出る。
- **入力境界での適用・保存時の出力 ICC・明示的変換操作 `color.convert` v1**：
  - **入力境界変換**：`plan.working_color_space == Some(ws)` の計画では、実行器（`render`・`render_cached`・`render_area`・`plan_level`）が画像入力（`Primary`・`Fixed`）をノードへ渡す前に `ws` へ変換し、`ImageMeta.icc` を更新する（段 6 確定規則：恒等近道［無印→`Srgb`・`Srgb`→`Srgb`・`DisplayP3`→`DisplayP3`・`Gray*` sRGB TRC→`Srgb`/`DisplayP3`］ではゼロコピーで元 `ImageMeta.icc` をそのまま保ち、別色空間から変換したときだけ凍結最小 ICC v4 プロファイル［`standard_icc(ws)`／グレーは `standard_gray_icc(ws)`］を付与する。これにより無印 PNG・ドット絵へ不要な `iCCP` を増やさず、Display P3 や Adobe RGB・ProPhoto 変換後には必ず正確な `iCCP`/`APP2`/`ICCP` が付く）。入力境界変換の結果は派生指紋 `working_input_fingerprint(raw, ws)` で `NodeCache` へ静かにキャッシュし、1 操作ごとに再変換せず、未キャッシュかつ未使用の入力（縮小レベルキャッシュヒット時等）は画素変換を省く。
  - **明示的変換操作 `color.convert` v1**（`ops/color/convert.rs`）：作業色空間（例：`DisplayP3`）で編集した結果を出力直前に別プロファイル（`target: "srgb" | "displayP3" | "adobeRgb" | "proPhoto"`）へ明示的に変換・ICC 付与したい用途のための操作（`accepts: &[Image, Frames]`、`Lift::None`、`Reach::Same`、`REGION = true`、`Preview::Scaled`、`MetaAccess::Write` で画像・フレーム列とも `meta.icc` を凍結標準 ICC へ更新）。`working_color_space` と同じ凍結変換核を共有する。M20 は UI なしのため線形追加メニュー（`addableOps`）からは隠し、文言・カタログ・バインディングのみ同期する。

### 20.7 固定の素材（`InputRole::Fixed`）の永続化・GC・保存・エディタ API（段 7）

- **マイグレーション `0018_fixed_inputs.sql`**（`Plain`、新列＋新表のみ。`docs/data-model.md` §3・§4 も同時に更新）：
  - 現状は `item_version_inputs` に `blobs` への外部キーがなく、固定素材の参照元アイテムがゴミ箱から空にされると `files/` の実ファイルが消えて過去版や下書きが作り直せなくなる。これを防ぐため、**3 系統の参照すべて**を `blobs(id)` の外部キー（`ON DELETE` なし）として持ち、**すべて `library::ledger::REFERRERS` に登録**する（テスト `release_sees_every_table_that_references_the_ledger` が監視する）：
    1. **バージョン（`item_version_inputs`）**：`ALTER TABLE item_version_inputs ADD COLUMN blob_id INTEGER REFERENCES blobs(id)`＋索引 `idx_item_version_inputs_blob`（`role = 'fixed'` の行は必ず非 NULL の `blobs.id` を指す。既存行はすべて `primary` のため NULL のままでよく、10 万件でも一瞬で終わる）。
    2. **未保存の下書き（`edit_draft_blobs`）**：`(item_id INTEGER NOT NULL REFERENCES edit_drafts(item_id) ON DELETE CASCADE, blob_id INTEGER NOT NULL REFERENCES blobs(id), PRIMARY KEY (item_id, blob_id)) WITHOUT ROWID`＋索引 `idx_edit_draft_blobs_blob`。下書き保存時（`drafts::save`）に文書の全 `InputRole::Fixed` の `blob_id` を同期し、下書き破棄・保存完了・アイテム削除（CASCADE）で消す。
    3. **保存ジョブ（`edit_job_blobs`）**：`(job_id INTEGER NOT NULL, blob_id INTEGER NOT NULL REFERENCES blobs(id), PRIMARY KEY (job_id, blob_id)) WITHOUT ROWID`＋索引 `idx_edit_job_blobs_blob`。`start_save` がジョブと文書部品を投入する同じトランザクションで固定素材の `blob_id` を登録し、ジョブ完了（コミット後はバージョンの `item_version_inputs.blob_id` が引き継ぐ）または失敗・中止後の保持期間（7 日。`gc::GRACE_MS`、部品のルートと同じ寿命）を過ぎたときに GC が行を消して `ledger::release` を通す。
- **ゴミ箱を空にする処理・GC での解放と孤立ゼロ**：
  - `items::plan_empty_trash` および `items::delete_trashed`（`crates/kura-core/src/items.rs`）の解放候補ハッシュ収集・`'delete'` 予告に、削除対象アイテムの `item_version_inputs.blob_id`（`fixed`）および `edit_draft_blobs.blob_id` を追加する。
  - これにより、固定素材を参照する最後のアイテムをゴミ箱から空にしたとき・最後のバージョンが消えたとき・下書きを捨てたとき・失敗ジョブが 7 日を過ぎたときに、参照ゼロとなった固定素材ブロブが確実に解放・ファイル削除され、`integrity` チェックの `unreferenced == 0` を厳守する。
- **保存・バージョンに戻す・GC 照合・アンカー・退役デコーダ（`kura-core/src/edit/`）**：
  - `save::check_doc` を「`Primary` がちょうど 1 つ（`input == 0`）、`Fixed` が 0 個以上、`Selection` なし、出力が `Expand::One` 1 つ」へ広げる。
  - **読み取りとアンカー**：保存・バージョンに戻す・GC 照合とも、`Primary` とすべての `Fixed` 入力を同じ手順（アンカーがあればアンカー、なければ台帳 `blobs` から `source_hash` でファイル解決してデコード、再現しない Platform/External デコーダなら `Fixed` 入力にもアンカーを作成）で読み、全入力を `item_version_inputs` へ記録する。
  - **TOCTOU 対策（保存ステップ 6）**：台帳のゲート（`Library::ingest_exclusive`）を取ったトランザクション 1 で、読んだすべての `Fixed` 入力の `blobs.id`（および既存アンカー）がまだ存在することを再確認し、描いている間に消えていれば `Conflict` を返す。
  - **同ハッシュ・別拡張子の再取り込み整合**：元アイテムが削除されて固定素材ブロブだけが台帳に残っている状態で、同一ハッシュ・別拡張子のファイルが再取り込みされても、`ledger::register`・`import::store::find_owner` が台帳の拡張子規則と矛盾しないよう検証・テストする。
  - **`edit::retire`（退役デコーダ移行）** と **`versions::check_invariants`**：`item_version_inputs` の `role = 'fixed'` 行も対象に含める（`fixed` 行は `blob_id IS NOT NULL` かつ `blobs.hash == source_hash` であることを不変条件で検査）。
- **エディタの固定素材口とプール（`kura-core/src/edit/editor/`）**：
  - エディタの `State` に固定素材プール（`BTreeMap<Digest, LoadedFixed>`：デコード済みの `FingerprintedInput`・`Shape`・参照元 `blob_id`）を持つ。
  - Undo・Redo やノード削除で一時的に文書から外れた `Fixed` 入力を即座に再デコードし直さずに済むよう、セッション中はプールで保持して現在の `plan.inputs` へ射影してエンジンへ渡す（セッションを閉じるとき、または明示的な不要素材整理時に `unregister_external` で一括解放し、追加時は対話予算で読み取り見積もりを確保してから `register_external` で計上する）。
  - 台帳のハッシュ（またはアイテム ID）から固定素材を解決してエディタへ足す内部口（`editor::add_fixed_input` 等の `kura-core` API）を用意し、保存・下書き・バージョンの復元までを結合テストで貫通させる（UI・新規フロント画面は M21・M22）。
- **固定の素材を使うレシピのバンドル（§15）の扱い**：
  - M20 では作らず **M22（レイヤー付き書き出しの束設計。ADR-249 (7)）に回す**（ADR-260）。`Recipe::new`・`Recipe::from_doc`・`Engine::load_recipe` は引き続き `InputRole::Fixed` を拒否し、回帰テストで守る。

### 20.8 受け入れテスト・計測・NFR（段 8）

- **受け入れテスト**（§17 に E63〜、§14.1 に S25〜 として段ごとに追加）：
  - **E63（段 1）**：疎なゼロタイル（全バイト 0 のみ `Tile::Zero`、Straight Alpha `α = 0` RGB 保持、既存ダイジェスト完全一致、`Value::chunks` 0 バイト計上）、`image.blank` v1（0 入力・24MP 全ゼロのヒープ ≒ 0・`enabled = false` 拒否）、任意 `PortSpec`、`layer.blend` v1 のゴールデン・適合・性質（不透明下地維持・`α_eff == 0` での `base` 保持と任意 `offset` のタイル共有短絡・マスク範囲外 0・`offset` 境界、`top` ブランチを持つ `layer.blend(enabled = false)` の `render`／`render_area`／`render_cached` パススルー）。
  - **E64（段 2）**：多入力の `Op::reach_for`・`render_area`・`render_view`・`delta` が分岐文書で全体描画とビット一致、`fallbacks == 0`・`rebased == 0`、全入力ポートの `reach_is_sound`。
  - **E65（段 3）**：分岐 DAG の `plan_level`（複数継ぎ目非衝突、ダイヤモンド × `ScaledFullAnalysis` 共有継ぎ目 1 個、ブランチ別 `Indexed8`、E32 近似精度・レベル 0 一致・保存拒否、`SeamLastGuard` 複数継ぎ目保護）。
  - **E66（段 4）**：メインチェーンキャッシュピンによる上のブランチ編集時の下層ヒット（再計算 0 回）、DFS トポロジ順での `estimate.peak` 非爆発（10 レイヤー 24MP が予算内）、`mem_smoke` 24MP 多レイヤー。
  - **E67（段 5）**：DAG `EditSession`（メインチェーン互換 3 操作＋ブランチ挿入・プライベート部分木削除・接続変更・固定入力管理）の素朴参照モデル一致（E33 拡張）とエディタ／一括完全一致（E4 拡張）。
  - **E68（段 6）**：ICC Matrix+TRC（sRGB・Display P3・Adobe RGB・ProPhoto・`curv` `n=0/1/LUT`・`para` 0..4）の決定的変換・往復精度・作業色空間（`Srgb`/`DisplayP3`）・`color.convert` v1・スキーマ 3 完全互換・CLUT/破損の無変換警告とファズ `icc` 耐性。
  - **S25〜S29（段 7）**：固定素材を含む上書き・別名保存・バージョンの復元（GC 後再構築）・元アイテムをゴミ箱から空にしても固定素材が消えないこと・最後の参照消滅（ゴミ箱空にし／下書き破棄／7 日後の失敗ジョブ掃除）で固定素材が解放され `unreferenced == 0` になること・`Fixed` 入力のアンカー作成と OS デコーダなし再構築・`Fixed` 入力の退役デコーダ移行（`retire`）・`crash-loop` 強制終了で食い違い 0 件・`Recipe` での `Fixed` 拒否維持。
- **ベンチマークと確定した目標（段 8 で実測し、利用者承認により NFR-11・NFR-17・NFR-28 を `docs/requirements.md` に確定。ADR-261）**：
  - 基準構成：**24MP（6000×4000）・10 レイヤー構成**（24MP JPEG 写真［`Rgb8` 下地、`layer.blend` の不透明下地維持］1＋`Rgba8` 疎な画素［非ゼロタイル充填率 5〜10%］／`InputRole::Fixed` PNG 素材［面積 ~6.25%］レイヤー 5＋ダイヤモンドのマスク付き調整を含む調整レイヤー 4）。純 `Rgba8` メインチェーンは `mem_smoke` の `jpeg-24mp-10layer-rgba-bfs-png` およびエディタ予約枠検証 `reserved-check` で別途確認。
  - 計測条件は NFR-11〜17・27 と同じ（Apple M4 Max・リリースビルド・`MallocSpaceEfficient=1`・プール 3 スレッド・`QUIET_LOAD < 8.0`、4・16 スレッド比較付き）。

### 20.9 性能の目標（確定値）と、段の中で決めたこと

| 項目 | 確定目標（`docs/requirements.md`・ADR-261） | 段 8 実測（3 スレッド静穏回 3 回の幅） |
|---|---|---|
| 24MP・10 レイヤー構成の最上段のブランチの 1 操作（レベル 2 プレビュー、`photo-layers10-top`） | **NFR-11**（p95 25 ms 以内） | p95 **2.24〜2.81 ms**（`misses = 2`、達成） |
| 24MP・10 レイヤー構成＋Display P3 作業色空間（Adobe RGB 主入力＋sRGB 固定素材 2＋ブランチの `color.convert`）の最上段 1 操作（`photo-layers10-p3-top`） | **NFR-11**（p95 25 ms 以内） | p95 **2.20〜3.32 ms**（`misses = 2`、達成） |
| 24MP・20 レイヤー構成の最上段のブランチの 1 操作（レベル 2 プレビュー、`photo-layers20-top`） | **NFR-11**（p95 25 ms 以内） | p95 **2.43〜2.58 ms**（`misses = 2`、達成） |
| 24MP・10 レイヤー構成の中段編集（5 層目 `adjust.hsl`、`photo-layers10-mid`） | 参考記録 | p95 **10.72〜12.61 ms**（`misses = 4`） |
| 24MP・10 レイヤー構成の等倍保存（JPEG q90）増分（`photo-save-layers10`） | **NFR-28**（中央値 **500 ms** 以内） | 中央値 **311.3〜335.8 ms**（達成） |
| 24MP・10 レイヤー構成＋Display P3 作業色空間＋出力 `color.convert(srgb)` の等倍保存（JPEG q90）増分（`photo-save-layers10-p3`） | **NFR-28**（中央値 **900 ms** 以内） | 中央値 **579.1〜612.9 ms**（達成） |
| 24MP・20 レイヤー構成の等倍保存（JPEG q90）増分（`photo-save-layers20`） | **NFR-28**（中央値 **1,000 ms** 以内） | 中央値 **597.0〜648.5 ms**（達成） |
| 24MP・10/20 レイヤー・Display P3＋固定素材のメモリ（保存通し `mem_smoke`・エディタ予約枠） | **NFR-17**（予算 4 GiB 内、見積もり × 1.25 ＋ 4 MiB 以内、狭予算 `Limit`） | 通し **189.7〜285.8 MiB**・エディタ予約枠 `min(1 GiB, 予算 / 2)` 維持・狭予算 128 MiB `Limit` 達成 |

段の中で決めたこと：

- 疎なゼロタイルの静的ゼロ領域の配置と自動圧縮コスト → 段 1 で確定（512 KiB `.bss` 静的ゼロ配列 `ZERO_TILE`、8 バイト単位 `is_all_zero` 自動圧縮）。
- 予約ノード ID 上限 `MAX_USER_NODE_ID` と複数継ぎ目 `LevelPlan` API → 段 3 で確定（`MAX_USER_NODE_ID = u32::MAX - 0x10000`、`LevelPlan.seams: Vec<(PortRef, NodeId)>`）。
- レベル 0 でのメインチェーンキャッシュ追加ピンの上限割合とエディタの予約枠 `default_reserved` → 段 4 で確定（レベル 0 は 50%・レベル 1〜3 は 75% 安全弁、`default_reserved = min(1 GiB, 予算 / 2)` 維持）。
- `WorkingColorSpace::Srgb` 時の出力 `ImageMeta.icc` 方針 → 段 6 で確定（無印入力→`Srgb` は恒等近道で無印のまま保持、他空間からの変換時と `color.convert` 明示変換時は凍結最小 ICC v4 プロファイル `standard_icc` / `standard_gray_icc` を付与）。
- 固定素材ブロブの 10 万件ライブラリでの `0018` マイグレーション時間と `EXPLAIN QUERY PLAN` → 段 7 で実測確定（`0018_fixed_inputs` 単体 **0.42〜0.43 ms**、v6→v18 合計 1,008〜1,030 ms、新規 3 索引を含む計 6 索引すべて `SEARCH ... USING INDEX`・意図外 `SCAN` 0 件）。
- 最終的な NFR-11・NFR-17・NFR-28 の数値 → 段 8 の実測後に利用者承認で確定（NFR-11 に 10 層・Display P3 10 層・20 層の最上段 1 操作を追加、NFR-28 は 500 / 900 / 1,000 ms で凍結。ADR-261）。

危うい箇所：

- Straight Alpha の「α = 0 の RGB 保持」を破って α = 0 タイルを無条件に `Tile::Zero` 化すると既存ドット絵のダイジェストが壊れる → 全バイト `0` のタイルだけを `Tile::Zero` にする制約で防ぐ（段 1）。
- 外部 JSON の `NodeId` と合成継ぎ目ノード ID の衝突 → 予約帯または明示的上限で構造的に分離する（段 3）。
- ダイヤモンド構造＋`ScaledFullAnalysis` で `base` の二重縮小やレベル 0/レベル k 混在が起きる → `full_set` 2 パス規則で境界出力ポートごとに共有継ぎ目を高々 1 つだけ置く（段 3）。
- 幅優先のノード順で中間ラスタが合流まで生き残り 24MP 10 レイヤーでメモリが爆発する → DFS トポロジ順を標準にしてブランチごとに解放する（段 4）。
- 固定素材を参照するバージョン・下書き・待機中保存ジョブのいずれかが `REFERRERS` から漏れると GC／ゴミ箱空にしで素材が消失し、逆に解放候補収集から漏れると孤立ブロブが残り続ける → 3 系統すべてを `REFERRERS` と `empty_trash`／GC 解放候補の両方に登録し、`integrity` 検査と `crash-loop` で検証する（段 7）。

### 20.10 段の記録

**段 1（疎なゼロタイル・`image.blank` v1・任意入力ポート・`layer.blend` v1）**（2026-12-20。ADR-260）：

- **疎なゼロタイル（`crates/kura-engine/src/value/raster.rs`）**：
  - `Tile::{Zero, Data(Arc<Vec<u8>>)}` と静的ゼロ配列 `ZERO_TILE: [u8; 256 * 256 * 8]`（.bss 配置・512 KiB、全 9 形式の最大タイル容量を被覆）を導入した。
  - 全バイト `0` のタイルのみ `Tile::Zero` として格納し（`is_all_zero` の 8 バイト単位検査）、`from_tile_fn`・`from_tiles_picked`・`from_ready_tiles`・`update_tiles`・`RasterBuilder::flush_band`・`paint::apply_mask`（`try_tile_mut`＋`compact_tile`）で自動圧縮する。Straight Alpha の `α == 0, RGB != 0` は `Tile::Data` のまま保持し、既存全ゴールデンが 1 ビットも変わらないことを確認した。
  - `Value::chunks` は `Tile::Zero` を計上せず（24MP `rgba8` 透明画像で `NodeCache` 計上 **0 B**）、`Raster::is_zero_tile` は無効タイル（`holes`）で `touch` 記録後に `false` を返し、`Raster::shares_tile` と `delta::refine`・`preview::rescale_tiles` は無効タイルを共有と誤認しない。タイル単位ゼロコピー共有・全ゼロ短絡向けの汎用生成口 `Raster::from_tile_choices`（`TileChoice::{Zero, Share, Data}`）を追加した。
- **`image.blank` v1（`ops/image/blank.rs`）と任意入力 `PortSpec.optional`（`op.rs`）**：
  - 0 入力操作 `image.blank` v1（`width`・`height`・`format`［`Indexed8` 以外の 8 形式］・`color`、`REGION = true`、`Preview::Scaled`、`Numeric::Exact`）を実装し、全バイト 0 時は `Raster::zeroed`／`zeroed_picked` でヒープ確保 ≒ 0 B とした。`goldens/image.blank/v1.jsonl`（5 行すべて `*`）を凍結した。
  - `PortSpec.optional: bool`（`PortSpec::required`・`PortSpec::optional`）と `Registry::insert` での末尾連続検査・0 入力 `Lift::PerFrame` 拒否、`expect_inputs` の任意ポート対応を実装した。
- **`layer.blend` v1（`ops/layer/blend.rs`）**：
  - 入力 `(base: Image, top: Image, mask?: Image[Gray8・Gray16])`・引数 `mode: "normal"`・`opacity: 0.0..=1.0`・`offset: IPoint`・出力形式昇格表（不透明 `base` 維持）・§20.1 凍結整数 Straight Alpha 式（`u64`、オーバーフロー最大 $2 \cdot 65535^3 + 65535^2 < 6 \times 10^{14} \ll \text{u64::MAX}$）・`REGION = true`・`Preview::Scaled` を実装し、`goldens/layer.blend/v1.jsonl`（6 行すべて `*`）を凍結した。
  - O(1) タイル短絡は `opacity == 0`・非交差・ゼロマスク・最大 4 枚の重なり `top` タイルすべてが `Tile::Zero` のときに `TileChoice::Share` で `base` タイルをゼロコピー共有する。ただし不透明形式（`Rgb*`・`Gray*`）および `palette[0].a != 0` の `Indexed8` の `Tile::Zero` は透明ではなく不透明黒／パレット 0 番色であるため、`top_zero_is_transparent` でアルファ付き（または透明 0 番 `Indexed8`）のみを透明短絡対象とした。
- **多入力 `!node.enabled` パススルーと周辺一般化**：
  - `render/mod.rs`（`release_schedule`・`render_with_solver`・`pass_through_port`）・`render/cache.rs`・`render/area.rs` を修正し、`!node.enabled` 時は `inputs[0]` のみ参照・`exact` 判定・`release_schedule` 登録とした（`session/edit.rs` でも 0 入力ノードの `SetEnabled(false)` を `BadInput` で拒否）。
  - エンジン共通テスト（`testing.rs` `multi_node_graph`/`render_multi_*`、`conformance`・`golden`・`region`・`preview`・`cache`・`budget`・`e4`・`analysis_ops`・`audio_region`・`fuzz_smoke`）を 0〜N 入力へ一般化し、受け入れテスト `tests/m20_stage1.rs`（E63）を追加した。
  - `src/ipc/bindings.ts` を再生成し、`src/features/editor/opsCatalog.ts` の `addableOps()` に必須入力数 `=== 1` ガードを追加、`src/i18n/ja.ts` に `image.blank`・`layer.blend` の文言を揃えた。
  - `NodeCache` の 0 バイト計上不変条件を補強した（`insert` の `capacity == 0` 拒否、`evict_to` の `limit == 0` 全追い出しと安全上限 `MAX_ENTRIES = 4096`、`unregister_external` の `Arc::ptr_eq` 優先照合で全ゼロ別インスタンスの取り違えを防止）。

**段 2（入力ごとの `Reach`・`render_area`・`delta` の多入力対応）**（2026-12-20。ADR-260）：

- **ポート別 `Reach` と `Reach::Empty`（`render/region.rs`・`op.rs`・`ops/layer/blend.rs`）**：
  - `Reach::Empty`（その入力ポートに一切依らない申告：`backward`・`forward` とも `Area::Empty`）と `Op::reach_for(p, inputs, port)`（既定：`port == 0` は `Op::reach`、`port >= 1` は `Reach::Global`）・`DynOp::reach_for` を追加した。
  - `layer.blend` に `reach_for`（`port 0 → Same`、`port 1 → opacity_u16 == 0` なら `Empty`、確定サイズなら `Affine { translate(ox, oy), in_size: top_size, out_size: min(base_size, mask_size) }`、`AtMost` なら `Global`、`port 2 → opacity_u16 == 0` なら `Empty`、確定サイズなら `Affine { translate(0, 0), in_size: mask_size, out_size: base_size }`、`AtMost` なら `Same`）および `effect` / `param_change`（`active_area` による `top ∩ base ∩ mask` 矩形・`offset` 移動時の旧 ∪ 新矩形）を実装した。
- **範囲の描画と変わった範囲の多入力一般化（`render/area.rs`・`render/delta.rs`）**：
  - `area.rs` に `image_reaches` を新設して全入力ポートの `reach_for != Global`（0 入力 `image.blank` を含む）で `image_regional` を判定し、`region_needs` で各ポートへ `reach_for(..., k).backward_in` を適用した。非交差・`opacity == 0` で `Area::Empty` が伝播した上流の局所枝（`filter.gaussian_blur`・`image.blank` 等）は `Tiles::none`（0 タイル描画・0 バイト確保）で通過し、形・メタデータ契約を崩さず不要計算を完全に省く。
  - `delta.rs` の `forward` を全入力ポート `0..ins.len()` の `reach_for(..., k).forward_in` 和集合へ一般化した（`Indexed8` パレット変更の `pixels_only` 保守維持、`Reach::Empty` のみ空）。
- **性質テスト・ランダム DAG・E64（`testing/region.rs`・`tests/{region,delta,m20_stage2}.rs`）**：
  - `testing::region` に分岐 DAG 生成器 `random_dag` とトポロジ維持編集器 `random_dag_edit`（ダイヤモンド共有・任意マスク・`image.blank`・`layer.blend` 含む）を追加し、ファズ補助 `check_region_and_delta` も非線形文書で `random_dag_edit` を使うよう拡張した。
  - `tests/region.rs` の `reach_is_sound`・`region_equals_full_crop`・`region_declarations_match_the_implementation` を全入力ポートへ拡張し、`layer.blend` 境界ケース 5 件と `render_area_matches_full_on_branching_dags`・`tests/delta.rs` の `inferred_delta_contains_actual_on_branching_dags`・受け入れテスト `tests/m20_stage2.rs`（E64）を追加した。

**段 3（`plan_level` の分岐 DAG 対応）**（2026-12-20。ADR-260）：

- **非衝突合成 ID 予約帯（`doc.rs`・`session/edit.rs`）**：
  - `doc::MAX_USER_NODE_ID = u32::MAX - 0x10000`（`0xFFFE_FFFF`）を導入し、`Graph::check_structure`・`doc::load_value`・`Graph::push_linear`・`doc::compose_at`・`Edit::AddNode` ですべてのユーザーノードを `< MAX_USER_NODE_ID`（`next_id <= MAX_USER_NODE_ID`）に制約した。合成 `Downscale` 継ぎ目ノードは `SEAM_NODE`（`u32::MAX`）から降順（上限 `MAX_SEAMS = 0x10000`）で予約帯のみを使うため、外部 JSON とも絶対に衝突せず、単一継ぎ目の先頭スロットは従来どおり `SEAM_NODE` を保つ。`PortRef` に `PartialOrd, Ord` を導出した。
- **2 パス DAG `plan_level`・共有継ぎ目・ブランチ別 `Indexed8`（`render/preview.rs`・`render/mod.rs`・`testing/preview.rs`）**：
  - `LevelFallback::NotLinear` を撤廃し（複数出力・量子化は `LevelFallback::NotImage(SEAM_NODE)`）、`LevelPlan` に `seams: Vec<(PortRef, NodeId)>`（単一継ぎ目互換補助 `seam` は維持）、`Plan` に `seam_node_ids()`・`input_ids()` を追加した。
  - 出力から到達可能なノードのみを対象に、パス 1 で `FullOnly`・`ScaledFullAnalysis` の `need_ports`・中間 `Indexed8`／非画像ノードをシードとして逆位相順 1 走査で `full_set` を上向き閉包し、パス 2 で `SeamBuilder` により境界ポートごとに共有 `Downscale` を高々 1 個だけ挿入する。無効ノードの `pass()` も変換済み `mapped_inputs` 全体を保持し、有効／無効切替時の `delta` 整合を保った。
  - ブランチ別 `Indexed8`：最終出力が `Indexed8` の経路は `LevelFallback::Indexed` でレベル 0 に落とし、中間ブランチの `Indexed8` ノード（`palette.replace` 等）は `full_set` に残して等倍評価したのち非 `Indexed8` 合流境界の `Downscale`（`smooth_format(Indexed8) == Rgba8`）でレベル k へ展開することで、大きな `Rgb8` メインチェーンがレベル 0 へ落ちないようにした。
  - `testing::preview::check_levels` を複数継ぎ目の全等倍祖先検証へ拡張し、受け入れテスト `tests/m20_stage3.rs`（E65。ランダム分岐 DAG 60 件 × 3 レベル = 180 描画で異常・フォールバック 0 件）を追加した。
- **エディタ複数継ぎ目保護と部分計画入力射影（`render/cache.rs`・`kura-core/src/edit/editor/{view,histogram,image_tools,tests}.rs`）**：
  - `NodeCache::seam_last_ids()` を追加し、`SeamLastGuard::new(cache, &plan.seam_node_ids())` が `cache.seam_last_ids()` と今回計画の継ぎ目の和集合を退避・復元するように一般化した（`compare_view` の `render_view` → `unpin_after` でもメインキャンバスの第 2 継ぎ目以降が消されないことを単体テストで検証）。
  - `compile_port_plan` が到達可能な入力スロット（主入力は種共有のため常に残す）へ絞り、共通ヘルパ `plan_inputs` で `histogram`・`auto_apply_node`・`compare_view`・`pick_white_balance` の入力マップを計画の `input_ids()` へ射影するよう整合させた。`fallback_name` から `NotLinear` を削除した。

**段 4（キャッシュ戦略・DFS トポロジ順の見積もり・予約枠見直し）**（2026-12-20。ADR-260）：

- **メインチェーン合成結果のキャッシュピン保持（`render/cache.rs`・`render/view.rs`）**：
  - `merge_pin_candidates` と `NodeCache::select_focus_pins` を実装した。`focus` ノードから順方向 BFS で影響集合 `affected` と最短ホップ数 `dist` を求め、出力到達集合 `reaches_output` との交差にある有効な多入力合流ノードを `(dist, 位相順)` 昇順で走査し、各合流ノードの `affected` に含まれない入力ポート（ポート 0＝下のメインチェーン合成結果を最優先、次いで不変マスク・他枝）を重複除去して収集する。
  - 安全弁はレベル 0 が `capacity / 2`（50%）、レベル 1〜3 が `capacity * 3 / 4`（75%）とし、既存の `focus` 自身の入出力・解析ピンは常に維持した上で超過する追加ピンを張らない。`unpin_after` で描画後の実チャンク量に対して安全弁を再評価するため、疎なゼロタイルを含む層は実メモリどおりに計上され、レベル 0 小容量キャッシュでの `admit_cached` 破綻も起きない。
- **決定的 DFS トポロジ順正規化と疎な出力見積もり（`render/{mod,incremental,preview,estimate}.rs`・`op.rs`・`ops/image/blank.rs`）**：
  - `render::dfs_order`（明示的反復スタックによる後行順 DFS。10,000 ノードの深い線形チェーンでもスタックあふれせず、線形チェーン・既 DFS 文書では元の順と完全一致、未到達ノードは末尾に元の順で保持）を `Engine::compile`・`Engine::compile_snapshot`・`Engine::plan_level` の 3 箇所すべてに適用した（`plan_level` では `Downscale` 継ぎ目が等倍ソース直後に配置され、次枝へ移る前に等倍中間値を解放する）。
  - `Op::output_bytes`（既定 `out.value_bytes()`）を追加し、`image.blank` が全バイト 0 塗り時に `0` を返すよう実装、`estimate.rs` の `render_stage` と `tests/budget.rs` へ反映した。幅優先 24MP 10 レイヤーの `estimate.peak` は正規化前の 1,056 MB（1,007 MiB）から 264 MB（252 MiB）へ削減され、20 レイヤーでも完全同値（$O(1)$）であることを `tests/m20_stage4.rs`（E66）で確認した。
- **24MP 多レイヤー実測と `budget::default_reserved` 結論（`crates/kura-devtools/src/mem_smoke.rs`、Apple M4 Max・release・3 スレッド）**：
  - 常時スモーク `jpeg-multilayer-bfs-png`（1024×768・幅優先 10 レイヤー）と重い 24MP ケース 3 本・エディタ予約枠検証を追加して実測した：
    - `jpeg-24mp-10layer-sparse-jpeg`（RGB8 メインチェーン＋疎 5＋調整 4 → JPEG）：読む 138.5 MiB（見積 274.7）・通し **189.5 MiB**（見積 801.1、描く見積 **320.4 MiB**）
    - `jpeg-24mp-10layer-rgba-bfs-png`（RGBA8 メインチェーン＋幅優先 10 層 → PNG）：読む 138.5 MiB（見積 274.7）・通し **237.6 MiB**（見積 670.3、描く見積 **366.2 MiB**）
    - `jpeg-24mp-20layer-sparse-jpeg`（幅優先 20 層 → JPEG）：読む 138.5 MiB（見積 274.7）・通し **195.7 MiB**（見積 801.1、描く見積 **320.4 MiB**。10 層比 +6.2 MiB、見積は完全同値）
  - エディタ予約枠（`default_reserved = min(1 GiB, 予算 / 2)`、8 GB Mac 2 GiB 予算・16 GB Mac 4 GiB 予算）：
    - 24MP 10 レイヤー RGBA8：外部入力 68.7 MiB、レベル 2 キャッシュ **150.9 MiB**（ピン 9.0 MiB、追い出し 0、最上段 1 回のドラッグ **1.78〜2.20 ms**・下層 0 再計算）、レベル 0 100% 部分表示キャッシュ **158.3 MiB**（ピン 6.5 MiB）、レベル 0 全体見積 **274.7 MiB**。
    - 24MP 20 レイヤー RGBA8：レベル 2 キャッシュ **211.2 MiB**（ピン 8.3 MiB、追い出し 0、最上段ドラッグ **1.87〜2.25 ms**・下層 0 再計算）、レベル 0 全体見積 **274.7 MiB**。
    - 24MP 10 レイヤー RGBA8＋フルサイズ 24MP RGBA8 固定素材 3 枚（外部入力計 343.3 MiB）：レベル 2 キャッシュ **425.6 MiB**（追い出し 0、最上段ドラッグ **1.74〜2.17 ms**）、レベル 0 部分キャッシュ **432.9 MiB**、レベル 0 全体も `admit_cached` 通過。
  - **結論**：疎なゼロタイル＋DFS 解放＋メインチェーンピンにより 1 GiB 枠に対して 57% 以上の余力を残して動作するため、`budget::default_reserved` は現行の `min(1 GiB, 予算 / 2)` を維持する。

**段 5（セッションの編集操作：`EditSession` の DAG ブランチ操作）**（2026-12-20。ADR-260）：

- **既存線形 3 操作のメインチェーン互換一般化（`crates/kura-engine/src/session/edit.rs`）**：
  - `backbone_chain`（出力 0 から入力 0 をたどって文書の入力に着く主チェーンを $O(N \log N)$ で抽出）と、反復 3 色 DFS による非再帰循環検査＋決定的 DFS トポロジ順整列 `topo_dfs_indices`／`reorder_snodes` を導入した。
  - `AddNode`・`RemoveNode`・`MoveNode` は分岐文書でもメインチェーンに対して互換動作し、ブランチ付き `layer.blend` の `MoveNode` はブランチノード列ごと合流直前の DFS 順で移動する。0 入力根文書・メインチェーン外ノード・他枝やダイヤモンド子孫から参照されるノードの削除・循環を生む移動はすべて `IssueCode::BadGraph` で無汚染拒否する。
- **最小 DAG 構造の編集操作 5 種とバインディング同期（`session/{mod,edit,snapshot}.rs`・`src/ipc/bindings.ts`）**：
  - `SubgraphPort::{Input, Node, New}`・`SubgraphNode`・`SubgraphSplice::{Output, NodeInput, ReplaceConsumers}` と、`Edit::{InsertSubgraph, RemoveSubgraph, RewireNode, AddInput, RemoveUnusedInputs}`（すべて serde `camelCase`・`deny_unknown_fields`・`specta::Type`）を追加した。
  - `Committed.created_input: Option<InputId>` と `Snapshot::find_input` を追加し、`export_bindings` で `src/ipc/bindings.ts` を同期した。
  - どの構造の編集操作も未変更ノードの `Arc<SNode>` を共有し、差分計画 `Engine::compile_snapshot` で `Arc<PlannedNode>` 共有および `NodeCache` ヒットが維持されることを確認した。
- **受け入れ・性質テスト（`tests/m20_stage5.rs`・`tests/session.rs`・`tests/e4.rs`）**：
  - E67（`tests/m20_stage5.rs` 5 本）：レイヤーブランチ追加・ブランチ上 `AppendItems`/`SetParam`・メインチェーン 3 操作・マスク任意ポート着脱・レイヤー順入れ替え・M21 マスク付き調整ダイヤモンドの 1 操作挿入／1 回の Undo・`RemoveSubgraph` 共有保護・`AddInput`/`RemoveUnusedInputs`（`Primary` 絶対保護）と Undo/Redo・不正操作および型不一致 `preview_if` 無汚染拒否・ブランチ上巨大 `paint.actions` の `Arc<SNode>`/`Arc<PlannedNode>` 共有を検証した。
  - E33（`tests/session.rs`）：素朴参照モデルとランダム生成を全 14 操作・分岐 DAG へ拡張し、16 シード × 180 操作＝2,880 操作で全操作の `ok`・`invalid`・`noop`・`limit` 網羅と 100% 一致を確認した。
  - E4（`tests/e4.rs` `editor_path_matches_batch_path_on_branching_dag_edits`）：4 キャッシュ上限（0・4 KiB・64 KiB・1 GiB）× 45 操作の分岐 DAG ランダム編集列で、エディタ経路（3 スレッド・差分計画・キャッシュ）と一括経路（別エンジン `load → compile → render`・1/8 スレッド）の計画・ダイジェスト・警告・PNG 書き出しバイト列がすべての編集操作で一致することを確認した。

**段 6（色の管理：ICC 行列＋TRC 変換と作業の色空間）**（2026-12-20。ADR-260）：

- **文書スキーマ `3 → 4` と `WorkingColorSpace`（`doc.rs`・`session/`・`doc_parts.rs`・`recipe/`）**：
  - `doc::SCHEMA = 4`、`SCHEMA_STEPS` に `schema_3_to_4`（形のみ移行、`workingColorSpace` 省略＝`None`）、`WorkingColorSpace::{Srgb, DisplayP3}`、`Graph.working_color_space: Option<WorkingColorSpace>`（`#[serde(default, skip_serializing_if = "Option::is_none")]`）を追加した。既存スキーマ 3 文書は `working_color_space == None` の無変換互換を保ち、E34 `doc_parts::tests::parts_format_is_frozen` の凍結ダイジェストが 1 ビットも変わらないことを確認した。
  - `Snapshot::working_color_space()`・`Head.working_color_space`（`SnapshotDiff::head_changed` 連動）・`Edit::SetWorkingColorSpace` を追加し、E33（`tests/session.rs`）を全 15 編集操作へ拡張した。`doc::compose_at` は `base.working_color_space` を継承し、`Recipe::from_doc` はレシピ側に特定画像の作業色空間を持ち込まない（`None`）。
- **決定的 ICC Matrix+TRC 解析・変換核と標準プロファイル（`imaging/color.rs`・`imaging/icc.rs`）**：
  - `ColorSpace::{Srgb, DisplayP3, AdobeRgb, ProPhoto}`・`Trc`（`curv` `n=0` 線形・`n=1` `u8Fixed8Number` ガンマ・`n=2..=65536` 1D LUT・`para` `funcType 0..=4`、超越関数は `crate::math::pow` のみ、全区間 `[0, 1]` の解析的区間検証 `validate_trc` で負底・範囲外を入口拒否）・`parse_profile` を実装した。ICC の `rXYZ`/`gXYZ`/`bXYZ` は仕様上 PCS D50 順応済みのため二重 Bradford を行わず、`r+g+b ≈ D50`（`WHITE_SUM_TOL = 0.02`）と非特異性（`|det| > 1e-6`）を検証したうえで各原色の色度を保つ列スケーリングにより `WHITE_D50_EXACT = [63190/65536, 1.0, 54061/65536]` へ白点正規化し、4 標準色空間および macOS 実機 ColorSync プロファイル（`sRGB Profile`・`Display P3`・`AdobeRGB1998`・`ROMM RGB`）で白 `(1,1,1)` と無彩色グレー軸の 8/16 ビット完全保存を確認した。
  - 変換先符号化は `Srgb`/`DisplayP3` で既存 `imaging::linear::Tables::encode` を共有し、`AdobeRgb`（`563/256`）・`ProPhoto`（ISO 22028-2 `1.8`＋`1/16` 低輝度直線区間）も同方式の `OnceLock` しきい値高速表（全 256／65,536 値で `encode(decode(v)) == v` 完全一致）を採用した。タイル変換は `Raster::tile` ゼロコピー読み取り・`try_reserve_exact` で一時確保を省き、`Indexed8` はパレット変換のみ（タイル無複製）、`Gray*` は `kTRC` または 3ch 同一 TRC の RGB ICC を変換、`Gray` ICC を引き継いだ RGB 画像も sRGB 原色＋`kTRC` として受理、アルファ完全保存、`Tile::Zero` は `lut[0] == 0.0` 時高速通過、CLUT・CMYK・破損・特異行列・不正 TRC は無変換で `ColorSpaceAssumed` 警告を 1 回出す。
  - 凍結最小 ICC v4.3 ビルダー `standard_icc` / `standard_gray_icc`（`OnceLock<Arc<Vec<u8>>>`）と既定選定 `default_working_color_space`（非グレー画像に sRGB 原色以外の有効な Matrix+TRC が含まれれば `DisplayP3`、それ以外は `Srgb`）を実装した。
- **入力境界変換・キャッシュ分離・見積もり・`color.convert` v1（`render/`・`ops/color/convert.rs`）**：
  - `Plan.working_color_space`・`working_input_fingerprint`（`None` は生指紋のまま、`Some(ws)` は `kura-input-wcs-v1` 派生指紋）・`Fingerprints.inputs`／`Fingerprints::port` を導入し、`Engine::delta` で `working_color_space` 変化時は `everything(next)` を返す。
  - `render`・`render_cached`・`render_area`・`render_view`・`spoit`・`plan_level` すべてで同一の入力境界変換（`prepare_inputs_direct` / `prepare_inputs_cached`）を適用し、変換済み入力は `NodeCache::get_value_silent`／`insert_input_converted` で予算内に静かにキャッシュ（未キャッシュかつ未使用の入力は画素変換を省き、変換不能警告のみ O(1) で全入力から収集）し、`unpin_after` でも安全弁 `cap` 内で優先ピン維持する。`Engine::estimate`（`account_working_color_inputs`）も作業色空間変換が確保するラスタ分を計上する（キャッシュ済み・恒等近道・スキーマ 3 は 0 B）。
  - 明示的変換操作 `color.convert` v1（`accepts: &[Image, Frames]`、`Lift::None`、`MetaAccess::Write`、`REGION = true`、`Reach::Same`、`Preview::Scaled`、`Numeric::Float`）を実装し、`goldens/color.convert/v1.jsonl`（6 行・`aarch64-macos`）とスキーマ 4 の作り直し見本 `schema4-color-managed`（`goldens-replay/replay.jsonl` 追記）を凍結した。
- **`kura-core` 既定作業色空間・フロント同期・ファズ・E68**：
  - `kura-core/src/edit/editor/mod.rs`（`finish_open`）で未編集の新規画像オープン時に `default_working_color_space` を設定し（既存保存版・下書き・レシピ見本・音声は不変）、`histogram.rs` の入力指紋と直接値ショートカットも作業色空間変換と整合させた。`editor/tests.rs` の `display_p3_view_info_and_png_tile_icc` を Adobe RGB 自動 `DisplayP3` 変換（`unmanaged == None`・警告なし・Display P3 タイル `iCCP`）と CLUT／破損 ICC の非管理警告検証へ更新した。
  - `export_bindings` で `src/ipc/bindings.ts` を同期し、`src/i18n/ja.ts` に `color.convert` 文言を追加、`src/features/editor/opsCatalog.ts` は `opCategory('color.convert') === 'convert'` としつつ M20「UI なし」に従って `addableOps` から隠した。
  - `testing::fuzz_icc` を `parse_profile`＋小画像 RGB/Gray 変換まで拡張し、受け入れテスト `tests/m20_stage6.rs`（E68 10 本）および `tests/preview.rs` `scaled_params_infer`・`tests/replay.rs` スキーマ 4 見本を追加した。

**段 7（固定の素材 `InputRole::Fixed` の永続化・GC・保存・バージョンの復元・エディタ API）**（2026-12-20。ADR-260）：

- **マイグレーション `0018_fixed_inputs.sql` と 6 系統 `REFERRERS`（`kura-core/migrations/0018_fixed_inputs.sql`・`db/`・`library/ledger.rs`）**：
  - `item_version_inputs.blob_id`（`REFERENCES blobs(id)`＋`idx_item_version_inputs_blob`）、`edit_draft_blobs`（`item_id` CASCADE＋`blob_id`＋`idx_edit_draft_blobs_blob`）、`edit_job_blobs`（`job_id`＋`blob_id`＋`idx_edit_job_blobs_blob`）を Plain マイグレーションで追加し、3 表すべてを `library::ledger::REFERRERS` へ登録して `ledger::blob_of`・`ledger::blob_by_id` を追加した。
  - `db::migrate_tests`・`library::ledger`・`items`・`edit::drafts`・`edit::gc` の各 `EXPLAIN QUERY PLAN` テストで新規問い合わせがすべて索引検索（意図外 `SCAN` 0 件）であることを検証し、10 万件合成ライブラリ（`kura-devtools bench migrate --items 100000 --history --runs 3`、M4 Max・release）で `0018_fixed_inputs` **0.420〜0.429 ms**（v6→v18 合計 1,008〜1,030 ms、外部キー違反 0・FTS/quick_check ok）を実測した。
- **全参照消滅経路での厳密解放と複数入力保存・バージョンの復元・GC・退役移行（`items.rs`・`edit/{versions,drafts,save,gc,retire}.rs`・`edit/save/{read,revert,retire}.rs`）**：
  - `items::plan_empty_trash`／`delete_trashed` に `item_version_inputs.blob_id` と `edit_draft_blobs.blob_id` の予告・回収・`ledger::release` を追加した。`drafts::put_draft` で `edit_draft_blobs` を同期し、`drafts::save_in`／`discard_in` は常に `ingest_exclusive()` の中で旧参照を確認して（TOCTOU 防止、旧参照なし時は 1 トランザクション高速経路）参照ゼロとなった固定素材を `'delete'` 予告→解放→ファイル削除する。さらに `commit_overwrite`・`commit_save_as`・`commit_revert`・`revert_reuse` でも `announce`（Tx1）で `edit_job_blobs`／`edit_draft_blobs` 候補を `'delete'` 予告し、Tx2 で `settle_after_save` が返す外れた下書きブロブと `edit_job_blobs` をまとめて `ledger::release` し、コミット後に実ファイル削除＋`'delete'` 予告消去を行うよう統一した。
  - `save::check_doc` を「`Primary` 1 個（`InputId(0)`）＋`Fixed` 0..N 個＋`Selection` なし＋`Expand::One` 1 出力」へ拡張し、`start_save` は `jobs.enqueue_then`（自ジョブ ID を除外する `pending_save_other`）で `edit_job_blobs` を同一トランザクション登録し、コミット／`Tx1::Existing`（`finish_existing`：解放と `committed` 途中経過の同一トランザクション記録による直後強制終了からの冪等復帰つき）で掃除・解放する。失敗・中止した保存ジョブの `edit_job_blobs` は最古バックアップを考慮した `cutoff`（`gc::due` と `gc::sweep_job_blobs` の両方で一致）により解放し、`EditHandler::check_retry` が再試行時に文書・全固定素材の存在を確認して `edit_job_blobs` 保護を復活させる。`gc::SHARED` も 6 系統すべてを索引検索する。
  - `save::read::read_multi_inputs` に全入力の形読み→計画・予算確保→全入力の値読み＆アンカー化を統合し、保存・バージョンの復元（`revert::rebuild`）・GC 照合（`verify_version`）のすべてで `Primary` と全 `Fixed` 入力（アンカー含む）を共通処理した。保存段 6 `announce`（`ingest_exclusive` 下）で全 `Fixed` 入力の `blob_id` および既存アンカーの存在を再確認（消失時は `Conflict`）する TOCTOU 防御を入れた。
  - `versions::check_invariants` に `role = 'fixed'` の `blob_id IS NOT NULL`・`blobs.hash == source_hash` 検査を追加し、`edit::retire`＋`save::retire` を `role = 'fixed'`（`ledger::blob_by_id` 解決）と退役画像デコーダ（`promote_recorded_image` → PNG アンカー）へ拡張した。
- **エディタの固定素材プールと入力射影（`kura-engine/src/session/`・`edit/editor/{mod,autosave,histogram,image_tools,formats}.rs`）**：
  - `Edit::AddInput` に任意の `promote_working_color_space` を追加して広色域固定素材追加による `Srgb → DisplayP3` 自動昇格を 1 Undo 単位へ統合し（`reuse_existing` 再利用 noop 時は昇格なし、`bindings.ts`・E33 参照モデル同期）、`EditSession::referenced_inputs` で履歴全体（Undo・現在・Redo・仮の値）の入力スロットを列挙できるようにした。
  - `editor::State` に `fixed_pool: BTreeMap<(Digest, [u8; 32]), LoadedFixed>`・`explicit_color_space`（`finish_open` でも既存保存版・下書きの明示 `Srgb` を自動復元）・`shapes_for`・`sync_inputs_for_current`・`plan_inputs` を実装し、`open` 時の既存版・下書き `Fixed` 読み込みから、`editor::add_fixed_input`・`editor::add_fixed_item`（音声セッション拒否・対話予算確保・`register_fixed_external` による `TooLarge`/`Busy` 厳密判定とロールバック）・`editor::prune_fixed_pool`（`referenced_inputs` により履歴内素材を保持し履歴外のみ解放）・閉鎖時の外部入力解放まで一貫させた。`render`・`sample`・`histogram`・`compare_view`・`auto_adjust`・`white_balance`・`save` の全経路が現在の `plan.inputs` 射影を通る。
- **受け入れテスト S25〜S29 と実機 SIGKILL `crash-loop --fixed`（`edit/fixed_tests.rs`・`kura-devtools/src/crash_loop.rs`）**：
  - `kura-core/src/edit/fixed_tests.rs` に S25〜S29（9 テスト：上書き／別名／GC 後バージョンの復元／4 段強制終了復帰・全参照消滅経路・`SaveAs`／`settle_after_save`／`Tx1::Existing` 冪等復帰・最古バックアップ考慮 `cutoff` ＆ `check_retry`・`Fixed` アンカー／OS デコーダなし再構築／`edit::retire`／TOCTOU・同ハッシュ別拡張子再取り込み＆`Recipe` 拒否維持・エディタ固定素材プール一連動作＆1 操作昇格／履歴保護 `prune_fixed_pool`／予算・音声ガード）を実装し、全件 `assert_consistent`（`unreferenced == 0`）通過を確認した。
  - `kura-devtools edit crash-loop --fixed`（固定素材 `stamp.png` の元アイテムをゴミ箱から空にした状態で `layer.blend` 保存・下書き・バージョンの復元・+8 日 GC を反復しつつ子プロセスを SIGKILL し、さらに `stale_job_blobs == 0` を検査）をリリースビルドで 20 回完走（`mismatches: 0`・`childExitedEarly: 0`・総バージョン数 146・バージョンの復元 37・GC 解放 144・保存ジョブ 145・GC ジョブ 74）。

**段 8（計測・NFR 確定・ファズ・締め）**（2026-12-20。ADR-261）：

- **多レイヤーベンチマークハーネスと NFR-11・NFR-28 凍結（`kura-engine/src/testing/bench.rs`・`kura-devtools/src/bench_edit.rs`・`kura-devtools/src/bench_edit/{editor,batch,layers,report}.rs`・`tests/bench_edit.rs`）**：
  - `Editor::open_multi`・`batch::save_once_multi_timed`・`batch::save_fresh_multi` と新モジュール `bench_edit::layers`（`--only 28`）を実装した。24MP JPEG 写真（`Rgb8` 下地、`layer.blend` 不透明下地維持）＋`Rgba8` 疎レイヤー（非ゼロタイル充填率 5〜10% を単体テストで検証）＋`InputRole::Fixed` PNG 2 枚（面積 ~6.25%）＋ダイヤモンドのマスク付き調整を含む調整レイヤー構成で、初期値非交差・40 回一意・下層再計算 0 回（`misses <= 2`）・色管理時無警告を単体テストで常時検証する。
  - リリース実測（Apple M4 Max・`MallocSpaceEfficient=1`・3 スレッド静穏回 3 回の幅、`load = 4.24〜7.43 < 8.0`、4・16 スレッド比較付き）により、24MP レベル 2 プレビューの 10 層最上段（p95 2.24〜2.81 ms）・Display P3 10 層最上段（2.20〜3.32 ms）・20 層最上段（2.43〜2.58 ms）の 3 件を NFR-11（25 ms）判定対象、中段編集（10.72〜12.61 ms）を参考記録とし、等倍保存増分（311.3〜335.8・579.1〜612.9・597.0〜648.5 ms）に安全余裕約 1.47〜1.54 倍を持たせた **NFR-28（500 / 900 / 1,000 ms）** を利用者承認で確定して `testing::bench::TARGETS`・`docs/requirements.md`・`docs/architecture.md §13` に凍結した。NFR-16 決定性照合（5 ケース × 3 回＝15/15、1/3/16 スレッド）も全件一致を確認した。
- **24MP 色管理＋固定素材 `mem_smoke` 最終確認（`kura-devtools/src/mem_smoke.rs`）**：
  - `photo_24mp_multilayer_color_fixed_stays_within_the_estimate`（24MP Adobe RGB 主入力＋sRGB `InputRole::Fixed` 2 枚＋`WorkingColorSpace::DisplayP3`＋10 層＋`color.convert(srgb)`：読む 132.4 MiB［見積 297.5］・通し 285.8 MiB［見積 904.1］・狭予算 128 MiB `Limit` 拒否）および `photo_24mp_multilayer_editor_reserved_check` への Display P3＋固定素材 2 枚追加（8 GB / 16 GB Mac でキャッシュ 226.7 MiB・ピン 88.1 MiB・追い出し 0・ドラッグ 2.17〜2.50 ms）を実測通過し、`default_reserved = min(1 GiB, 予算 / 2)` 維持を最終確認した。
- **構造化ファズ `m20_args`・多入力 `fuzz_document` 拡張・リリース長時間ファズ（`testing/m20_args.rs`・`testing/{mod,region,snapshot}.rs`・`tests/fuzz_smoke.rs`・`fuzz/`）**：
  - M20 全 3 操作（`image.blank`・`layer.blend`・`color.convert`）の構造化ファズ `m20_args`（凍結範囲外拒否・決定性・`render_cached`・`apply == apply_region`・`plan_level(1)/(2)`・0 入力 `enabled = false` 拒否）を新設し、`fuzz_document`・`check_region_and_delta_multi`・`check_snapshot` を 0〜N 入力（`InputRole::Fixed`・`workingColorSpace`）対応へ拡張、`document`・`doc_parts`・`recipe`・`icc` にスキーマ 4・分岐・固定素材・ICC 各種のシードを追加した。
  - リリース長時間ファズ 5 対象 × 30 秒（`m20_args` 54,297・`document` 2,388,373・`doc_parts` 5,549,704・`recipe` 2,698,966・`icc` 11,849,788＝計 22,541,128 回）で異常・panic 0 件を確認し、段 7 の軽微整理（`revert_reuse` での `Out::reused` 先行化）も反映した。
