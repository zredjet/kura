> [← docs/editing.md（編集エンジン仕様・目次）](../editing.md)

## 21. 選択範囲とマスク（M21 の計画）

M21（選択範囲とマスク）で作るものの仕様（2026-12-20 の計画。ADR-249・ADR-262。画面は `docs/design.md` §3.1・§4・§6、承認モックは `docs/design/mockups/ImageSelection.html`）。段ごとに実装し、段の中で決めること（§21.8）と実測をこの節（§21.9）に書き足す。今ある規則（§20.5 の単一ノード単位のメインチェーン 3 操作、`doc::compose_at` の線形途中挿入制限、`Recipe::from_doc` の単純付け替え、`NodeSummary` の入力ポート省略）は、それぞれを改める段までは今のものが正で、改め方をここに書く。計画と各段は M19・M20 と同じく「受け入れテストを先に失敗する形で書く → 実装 → `/verify` → 独立したレビュー → 修正 → コミット」で進める。

- **ねらい**：M20 で整備した分岐 DAG・疎なゼロタイル・メインチェーンピン保持の上に、値としてのマスク（`Gray8` / `Gray16`）を作る・組み合わせる・整える・適用する操作群（`mask.*`）と、画面の状態としての「選択範囲」（動く点線・オーバーレイ表示・7 種の選択ツール・選択範囲への編集操作）を載せ、各調整・効果操作にマスクを通知せずに（ADR-249 (2)）24MP で NFR-11（≤ 25 ms）と E4（マスク付きレシピの一括一致）を達成する。
- **対象外（M21）**：レイヤーパネル・通常以外の合成モード・クリッピング・PSD レイヤー書き出し（M22）／柔らかいブラシ（硬さ・間隔・流量・手ぶれ補正・下の画素を読むブラシは M23。M21 の「ブラシで選ぶ」は既存ハードブラシ＋`mask.refine` の境界ぼかしで組む）／選択範囲の自由変形（M24）／被写体・人物選択（Vision）やクリック選択（SAM 2.1）などの機械学習選択（M26 段 2 以降）／フレームの列（アニメ）に対する選択範囲とマスク操作（全 `mask.*` は `Lift::None` で 1 枚の画像だけ）。
- **後の候補**：レイヤーマスクへの接続（M22）、柔らかいブラシでのマスク加筆（M23）、選択範囲の自由変形（M24）、機械学習マスクを固定素材として読み込む API（M26）。

### 21.1 マスクの値・深さ・`Reach::Empty` の指紋と `plan_level` 最適化（段 1）

- **マスクの値と画素形式**：
  - 既存の `Value::Image`（`PixelFormat::Gray8` または `PixelFormat::Gray16`）をそのままマスクの値とし、新しい `Value` 種別は増やさない（ADR-249 (2)）。
  - 範囲外の `0` タイルはすべて `Tile::Zero`（M20 段 1）として保持し、24MP でも小さな選択範囲のヒープ消費と合成コストを非ゼロタイル数に比例させる。
  - 生成操作（`mask.shape`・`mask.wand`・`mask.color_range`）の出力形式は任意引数 `format: "gray8" | "gray16"`（既定 `"gray8"`・`advanced`）で明示凍結する。既定は省メモリな `Gray8`（24MP で最大 24 MiB、疎領域はさらに小）、高精度グラデーション境界が必要な場合は `Gray16` も直接生成できる。
  - `mask.paint`・`mask.combine`・`mask.refine`・`mask.fill`・`mask.erase` はすべて `Gray8`・`Gray16` 両対応とする。`mask.combine` は 2 入力の片方が `Gray16` なら `Gray16` へ昇格する（8→16 ビットは §5.2 の `× 257`）。
  - 全 8 操作とも `Lift::None`（1 枚の画像のみ対象）、生成・加工のうち 5 操作（`mask.shape`・`mask.wand`・`mask.color_range`・`mask.combine`・`mask.refine`）は `MetaAccess::Write`（メタデータなしの純マスク画像）、`mask.paint` は `apply_appended` 共有（`render/incremental.rs`・`.claude/rules/engine.md`）のため `MetaAccess::Map`（`SpaceMap::Identity`・`TimeMap::Identity`）、適用 2 操作（`mask.fill`・`mask.erase`）も `MetaAccess::Map`（`base` のメタデータと `SpaceMap::Identity`・`TimeMap::Identity` を引き継ぐ）。
- **`Reach::Empty` の指紋分離と `plan_level` 閉包（段 1）**：
  - `mask.shape` のような「入力ポート 0 の確定寸法（`Shape`）だけを参照し、画素値・メタデータに一切依らない（`reach_for(0) == Reach::Empty` かつポート 0 は `MetaAccess::Write`）」操作をメインチェーンへ繋いだとき、上流の調整スライダーを動かすたびにマスクや `mask.refine` が再計算されないよう、実行器に次の 3 規則を導入する：
    1. **`Dim::Exact` 確定寸法でのみ `Reach::Empty`**：`mask.shape::reach_for(p, inputs, 0)` は、`inputs[0]` が `Dim::Exact` 確定寸法の画像のときのみ `Reach::Empty` を返し、`Dim::AtMost` を含むとき（`image.trim_alpha` 等の下流で実行時寸法が変わりうるとき）は `Reach::Global` を返す（`delta.rs`・`cache.rs`・`preview.rs`・`area.rs` の 4 箇所すべてで健全性を保つため）。
    2. **指紋の `Shape` 分離（`render/cache.rs`・`render/area.rs`）**：`Engine::fingerprints` で **`node.enabled == true` かつ `!node.lifted` かつ `n.op.reach_for(params, in_shapes, k) == Reach::Empty` かつ `in_shapes[k]` が `Dim::Exact` 確定形（かつ `k == 0` は `MetaAccess::Write`）** のときに限り、そのポートの画素指紋を混ぜず、`Shape`（幅・高さ・形式）のみから導出する専用の `Fingerprint::of_shape(shape)`（`Hasher::new("kura-fp-shape-v1")`）をノード指紋へ混ぜる（`!node.enabled` パススルー時は従来どおり `ins[0]` の画素指紋をそのまま通す）。同じ条件で `render/area.rs` も部分描画時に当該ポートを完全・正確扱いとする（実行後 `holes_read` 検査は維持）。これにより、`base` の寸法が変われば確実に再計算され、上流の画素だけが変わったときは `mask.shape`・`mask.refine`・`layer.blend(opacity = 0)` が 100% キャッシュヒットする（`verify_hits: true` で健全性を検証する）。
    3. **`plan_level` の `full_set` 閉包とパス 2 ダミーキャリア（`render/preview.rs`）**：パス 1 の `full_set` 上向き閉包では、上記と同じ `Dim::Exact` の形参照のみ `Reach::Empty` 辺を上流へ辿らない。これにより、新規筆マスク（`mask.shape(kind = "empty", ref = base) → mask.paint`）のように下流に `Preview::FullOnly` の `mask.paint` が付いても、`mask.shape` 自体は `full_set` に入るが `base`（メインチェーン画像）は `full_set` へ引きずり込まれずレベル 2 プレビューを維持する。さらにパス 2 で、`n ∈ full_set` の当該 `Reach::Empty` ポート `k` が `src ∉ full_set`（縮小側ノード）を指すときは、`SeamBuilder` の予約 ID の範囲に 0 入力の `image.blank(W_full, H_full, src_fmt, color)`（アルファ付きは `[0, 0, 0, 0]`・不透明形式は `[0, 0, 0, 255]`。いずれも全タイル `Tile::Zero`・ヒープ 0 B で、同一 `(W_full, H_full, src_fmt)` は共有する。`Indexed8` は常に `full_set` に入るため `src ∉ full_set` は必ず `image.blank` 対応 8 形式）を合成して `n.inputs[k]` を差し替え、縮小済み `base` が等倍 `mask.shape` へ渡って `check_node_shape` で落ちるのを防ぐ。また差し替えで出力 0 から未到達になったレベルのノード・継ぎ目はパス 2 末尾で剪定する。

### 21.2 マスクノード前半：図形・パス・ブラシ・組み合わせ・整え（段 1）

1. **`mask.shape` v1**（`ops/mask/shape.rs`：空・矩形・楕円・パスから `Gray8` / `Gray16` マスクを生成）
   - **入力**：1 入力 `ref: Image`（寸法の基準のみ参照。`Dim::Exact` 確定寸法の画像は `Reach::Empty`、`Dim::AtMost` を含むときは `Reach::Global`、`REGION = true`、`Preview::Scaled`、`Numeric::Exact`）。
   - **引数**（`deny_unknown_fields`、既定値あり）：
     - `kind`：`ParamKind::Enum(&["empty", "rect", "ellipse", "path"])`、既定 `"rect"`（`Origin::Free`）。`"empty"` は全面 `0`（全タイル `Tile::Zero`、ヒープ 0 B、`Op::output_bytes == 0`。サイズ追従する新規筆マスクの起点）。
     - `rect`（`when("kind", ["rect", "ellipse"])`）：新 `ParamKind::FixedRect`（`Origin::Source`、`Unit::None`）。単位 **`1/256 px`** の固定小数点整数 `{ x: i64, y: i64, w: u64, h: u64 }`（`x, y ∈ [-2^31·256, 2^31·256]`、`w, h ∈ [0, 2^31·256]`、範囲外は読み込みで拒否する。既定 `{ x: 0, y: 0, w: 0, h: 0 }`。有効値域 $\pm 2^{39}$ は JS 安全整数 $\pm(2^{53}-1)$ 内に完全に収まるため、`specta` TS バインディングでも `number` でロスレスに往復する）。幅または高さが `0` のときは空マスク（全タイル `Tile::Zero`）。
     - `path`（`when("kind", ["path"])`）：新 `ParamKind::FixedPath`（`Origin::Source`、`Unit::None`）。閉じたサブパスの列（各サブパスは `1/256 px` 固定小数点整数点列。既存 `paint::points` と同形式の zigzag LEB128 ＋ base64url 詰め文字列 `FixedPointList` で保存し、往復正規形のみ受理。サブパス上限 1,024・総頂点数上限 262,144・座標範囲 `±2^31·256`）。頂点数 3 未満のサブパスは面積 0 として無視する。
     - `fillRule`（`when("kind", ["path"])`）：`ParamKind::Enum(&["nonzero", "evenodd"])`、既定 `"nonzero"`（`Origin::Free`）。
     - `antialias`：`ParamKind::Bool`、既定 `true`（`Origin::Free`）。
     - `format`：`ParamKind::Enum(&["gray8", "gray16"])`、既定 `"gray8"`（`advanced`、`Origin::Free`）。
   - **整数凍結ラスタライズ式（`Numeric::Exact`、全ターゲットでゴールデン `*`）**：
     - 出力最大値を $M$（`Gray8` は `255`、`Gray16` は `65535`）、画像外への矩形・頂点座標は安全にクリップする（エラーにしない。異サイズ一括適用でも落ちない）。外接矩形と交わらないタイルは O(1) で `Tile::Zero` とする。
     - **`antialias == false` の共通規則**：矩形・楕円・パスすべてで **画素中心点包含**（`1/256 px` 座標で $(256x + 128,\; 256y + 128)$、`1/512 px` 座標で $(512x + 256,\; 512y + 256)$）に統一する。
     - **矩形（`"rect"`）**：
       - `antialias == false`：画素中心 $(256x + 128,\; 256y + 128)$ が $[r_x, r_x + r_w) \times [r_y, r_y + r_h)$ に含まれれば $M$、外なら $0$。
       - `antialias == true`：画素領域 $[256x, 256(x+1)) \times [256y, 256(y+1))$ と矩形の重なり幅 $o_x \in [0, 256]$・高さ $o_y \in [0, 256]$ から $\operatorname{round\_div}(o_x \cdot o_y \cdot M,\; 65536)$（整数座標矩形 $r_x, r_y, r_w, r_h \equiv 0 \pmod{256}$ では `antialias == true` でも全画素厳密に $0$ または $M$）。
     - **楕円（`"ellipse"`）・パス（`"path"`）**：8 本の水平サブスキャンラインによる **8×8 整数解析カバレッジ** で凍結する：
       - 各画素行 $y$ に対し、サブ走査線 $s \in 0..8$ の Y 座標を $y_s = 256y + 32s + 16$ とする（`antialias == false` のときは画素中心の 1 本 $y_c = 256y + 128$ のみ）。
       - **楕円（`1/512 px` 整数座標）**：奇数の $r_w$ や $dx$ で `/ 2` 丸め曖昧さを出さないよう `/ 2` を行わず、`1/512 px` 整数座標のまま $dy = 2 y_s - (2 r_y + r_h)$（中心走査線では $2 y_c = 512y + 256$）とし、$|dy| < r_h$ のとき $dx = \operatorname{isqrt}\!\left(\lfloor r_w^2 \cdot (r_h^2 - dy^2) / r_h^2 \rfloor\right)$（256 ビット整数乗除＋整数平方根により巨大座標でもオーバーフローしない）から厳密な水平区間 $[L, R] = [2 r_x + r_w - dx,\; 2 r_x + r_w + dx]$ を求める。`antialias == true` では $[L, R]$ と画素列 $[512x,\; 512(x+1))$ の整数重なり長 $c_s^{(512)} \in [0, 512]$ を 8 本合計した $C^{(512)} = \sum_{s=0}^{7} c_s^{(512)} \in [0, 4096]$ から $\operatorname{round\_div}(C^{(512)} \cdot M,\; 4096)$ とする。`antialias == false` では中心 $512x + 256$ が $[L, R]$ に含まれるか（$|dy| < r_h$ かつ $L \le 512x + 256 \le R$）で $M$ / $0$ を決める。
       - **パス（`1/256 px` 整数座標・`i128` 交点）**：各閉サブパスの辺 $(p_i \to p_{i+1})$（末尾は始点へ閉じる）について水平辺（$y_i == y_{i+1}$）をスキップし、端点を $y_0 < y_1$ に正規化（元の向きが下向きなら巻数 $+1$、上向きなら $-1$）する。半開区間 $[y_0, y_1)$ に走査線 $y_s$ を含む辺との交点 X 座標を、既存 `crate::geom::div_round_half_even` の **`i128`** バージョンで
         $x_{\text{int}} = x_0 + \operatorname{div\_round\_half\_even}\!\left(\text{i128}(x_1 - x_0) \cdot \text{i128}(y_s - y_0),\; \text{i128}(y_1 - y_0)\right)$
         として求める（最大 $2^{80}$ の積でもオーバーフローせず負数でも左右対称）。交点を X 昇順にソートして `evenodd`（奇偶切替）または `nonzero`（巻数 $\ne 0$）の内側水平区間 $[x_l, x_r)$ を得る。`antialias == true` では各サブ走査線の $[x_l, x_r)$ と画素列 $[256x, 256(x+1))$ の重なり長 $c_s \in [0, 256]$ を 8 本合計した $C = \sum_{s=0}^{7} c_s \in [0, 2048]$ から $\operatorname{round\_div}(C \cdot M,\; 2048)$ とする。`antialias == false` では中心走査線 $y_c$ の内側区間 $[x_l, x_r)$ に画素中心 $256x + 128$ が含まれるか（$x_l \le 256x + 128 < x_r$）で $M$ / $0$ を決める。
   - **プレビューレベル（`Preview::Scaled`）**：`rect` の各成分・`path` の各頂点座標を `div_round_half_even(v, 2^level)` で縮小する（元の幅／高さが非ゼロで縮小後 0 になった場合も安全に空マスクとして推論通過する）。

2. **`mask.paint` v1**（`ops/mask/paint.rs`：ブラシでマスクに足し引きする）
   - **入力**：1 入力 `mask: Image`（推論で `Gray8`・`Gray16` のみ許可。`Reach::Same`、`REGION = false`［`paint.actions` と同じ CoW タイル更新＋`apply_appended`］、`Preview::FullOnly`、`Numeric::Exact`）。
   - **起点規則**：新規の「ブラシで選ぶ」マスクは常に **`mask.shape(kind = "empty", ref = base) → mask.paint`** の 2 ノードで構成する（メインチェーン画像を `mask.paint` へ直接繋がないため、§21.1 の `Reach::Empty` 閉包によりメインチェーンが `full_set` に落ちない）。既存マスクへの加筆は既存マスク出力をそのまま `mask.paint` へ繋ぐ。
   - **引数**（`deny_unknown_fields`）：
     - `actions`：新 `ParamKind::MaskStrokes`（`ParamSchema::append_field()` が `ParamKind::Strokes | ParamKind::MaskStrokes` のどちらも追記配列として扱う、`Origin::Source`）。`ActionList` と同じ 64 要素チャンク共有構造で追記 O(追加分 ＋ チャンク数)・`AppendItems`・`parse_appended`・`infer_appended`・`apply_appended`・`param_change`・`effect`・`MAX_PAINT_WORK`・`work_bytes` をすべて共有する。
     - 各動作要素 `MaskPaintAction`：`{ mode: "add" | "subtract", value: u8 (既定 255), brush: Brush { shape: Square | Circle, size: 1..=255 }, points: PointList }`。
     - **凍結適用規則**：`paint::stroke`（ブレゼンハム線＋ブラシスタンプ和集合、1 ストローク内は重複加算せず 1 回だけ適用）をそのまま共有し、各対象画素に対し `add` は `min(M, dst + v)`、`subtract` は `dst.saturating_sub(v)`（`Gray16` は `v = value * 257`）を適用する。書き込み後に全バイト `0` となったタイルは自動で `Tile::Zero` へ再圧縮する。

3. **`mask.combine` v1**（`ops/mask/combine.rs`：2 つのマスクを組み合わせる）
   - **入力**：2 入力 `a: Image[Gray8|Gray16]`・`b: Image[Gray8|Gray16]`（どちらも必須、`Reach::Same`、`REGION = true`、`Preview::Scaled`、`Numeric::Exact`）。
   - **出力**：大きさは `a` 基準（`b` の範囲外は `0`）、形式は片方が `Gray16` なら `Gray16`、両方 `Gray8` なら `Gray8`。
   - **引数**：`mode: ParamKind::Enum(&["add", "subtract", "intersect"])`、既定 `"add"`（`Origin::Free`）。
   - **凍結整数式**（出力最大値 $M \in \{255, 65535\}$、8→16 昇格は $\times 257$）：
     - `"add"`（足す）：$\min(M,\; a + b)$（`b` タイルが `Zero` かつ同形式なら `a` タイル共有、`a` タイルが `Zero` かつ同形式・同サイズ内なら `b` タイル共有）。
     - `"subtract"`（引く）：$a.\text{saturating\_sub}(b)$（`a` タイルが `Zero` なら `Tile::Zero`、`b` タイルが `Zero` かつ同形式なら `a` タイル共有）。
     - `"intersect"`（重なり）：$\operatorname{round\_div}(a \cdot b,\; M)$（`a` または `b` が範囲外／`Zero` なら即 `Tile::Zero`）。

4. **`mask.refine` v1**（`ops/mask/refine.rs`：広げる・狭める・境界のぼかし・反転）
   - **入力**：1 入力 `mask: Image[Gray8|Gray16]`（`REGION = true`、`Preview::Scaled`）。
   - **出力**：入力と同サイズ・同形式（`Gray8` / `Gray16`）。
   - **引数**（`deny_unknown_fields`、すべて既定値で恒等、`Origin::Free`）：
     - `morph`：`ParamKind::Int { min: -100, max: 100, step: 1 }`、`Unit::Px`、既定 `0`（正＝広げる［膨張］、負＝狭める［収縮］）。
     - `feather`：`ParamKind::Float { min: 0.0, max: 250.0, step: 0.5 }`、`Unit::Px`、既定 `0.0`（境界のぼかし半径 $\sigma$）。
     - `invert`：`ParamKind::Bool`、既定 `false`（反転：$M - v$）。
   - **適用順序（凍結）**：**`morph` → `feather` → `invert`**。全引数が既定（`0, 0.0, false`）のときは恒等近道（入力タイル `Arc` 共有、`Reach::Same`、`Numeric::Exact`）。`numeric_for` は `feather > 0.0` のとき `Numeric::Float`、それ以外は `Numeric::Exact`。
   - **`morph` の凍結式（正 8 角形 4 パス分離 Van Herk–Gil–Werman・純整数）**：
     - 半径 $r = |\text{morph}| \in 1..=100$ に対し、整数ステップ組 $(r_{\text{hv}}, r_{\text{diag}})$ を次で凍結する：
       - $r \le 2$ のとき：$r_{\text{diag}} = 0,\; r_{\text{hv}} = r$
       - $r \ge 3$ のとき：$r_{\text{diag}} = \min\!\left(\lfloor (r \cdot 293 + 500) / 1000 \rfloor,\; \lfloor (r - 1) / 2 \rfloor\right),\; r_{\text{hv}} = r - 2 r_{\text{diag}}$
     - $r \ge 1$ で常に $r_{\text{hv}} \ge 1$（対角パリティによる市松穴あきを数学的に根絶）かつ **$r_{\text{hv}} + 2 r_{\text{diag}} = r$** が恒等的に成り立つ。
     - 画像外を端の画素で延長（`clamp-to-edge`）した無限平面上で、次の 4 つの 1 次元対称線分構造要素の Minkowski 合成（`morph > 0` は最大値 `max`、`morph < 0` は最小値 `min`）を Van Herk–Gil–Werman 1D 固定窓アルゴリズム（1 画素あたり比較 3 回、半径 $r$ に依らず厳密 $O(1)/\text{px}$）で順に適用する：
       1. 水平 $S_H = \{ (k, 0) \mid -r_{\text{hv}} \le k \le r_{\text{hv}} \}$
       2. 垂直 $S_V = \{ (0, k) \mid -r_{\text{hv}} \le k \le r_{\text{hv}} \}$
       3. $+45^\circ$ 対角 $S_{D+} = \{ (k, k) \mid -r_{\text{diag}} \le k \le r_{\text{diag}} \}$
       4. $-45^\circ$ 対角 $S_{D-} = \{ (k, -k) \mid -r_{\text{diag}} \le k \le r_{\text{diag}} \}$
     - **単一入力窓クランプ規則（`apply`・`apply_region` 同一カーネル凍結）**：4 パス間で画像端 `[0, W) × [0, H)` に都度再クランプすると斜めパス合成で画像角の値が `apply` と `apply_region` で食い違うため、**`clamp-to-edge` はパス 1 に入る前の $(w_T + 2r) \times (h_T + 2r)$ 入力窓読み込み時の 1 回のみ**とし、パス 1〜4 は中間クランプなしで有効マージンを縮める（パス 1 水平で横マージン $r \to 2 r_{\text{diag}}$、パス 2 垂直で縦マージン $r \to 2 r_{\text{diag}}$、パス 3 $+45^\circ$ で縦横 $2 r_{\text{diag}} \to r_{\text{diag}}$、パス 4 $-45^\circ$ で縦横 $r_{\text{diag}} \to 0$。最大窓バッファ $(256 + 200)^2 \times 2\text{ B} \approx 406\text{ KiB}$）。**`apply` と `apply_region` の両方で完全に同一のタイル窓カーネルを実行する**ことで、画像角でも 1 ビットの誤差も生じない。入力窓と重なる全タイルが `Tile::Zero` なら即 `Tile::Zero` を返す（膨張・収縮とも全 0 入力は 0）。
   - **`feather` の凍結式**：M19 段 3 の `ops::filter::blur_core` を **`BlurSpace::Encoded`**（カバレッジは線形量なのでガンマ復号しない）・端延長のまま再利用する。要求タイルの近傍支持領域がすべて `Tile::Zero` のときは `Tile::Zero` 短絡で計算を省く。
   - **`Reach`・`work_bytes`・`Preview::Scaled`**：
     - `morph != 0` と `feather > 0.0` を両方指定した場合は、段間の中間 `Raster`（`morph` 出力）を介して `feather` を適用し、`Reach::Neighborhood { rx, ry }` の厳密半径を $rx = ry = |\text{morph}| + \text{blur\_reach}(\text{feather})$ とする（`morph` のみなら $|\text{morph}|$、`feather` のみなら $\text{blur\_reach}(\text{feather})$、両方 0 なら `Reach::Same`）。`apply_region` で両方非ゼロのときは、`blur_core` が `PassError::Hole` を起こさず、かつ外周ハロータイルで `Reach` 外の入力穴を踏まないよう、中間 `morph` ラスタを「要求 `pick` を `blur_reach(feather)` 広げた支持矩形（`blur_support`）と重なる部分矩形のみ」で計算してから `blur_core` へ渡す。
     - `work_bytes`：両方が非ゼロのときは中間 `Gray8`/`Gray16` 1 枚分を `shared` に計上し、`morph` のタイル窓バッファ（`per_task`）と `blur_work_bytes` を合算申告する。
     - `preview_params`：`morph` は符号を保ちつつ `scale_len(|morph|, level)`（元が非ゼロなら 1 未満に潰さず符号付き `±1` を維持して等倍と非恒等性を揃える）、`feather` は `feather / 2^level`（`filter.gaussian_blur` と同じ `scale_positive` 規則）。

### 21.3 マスクノード後半：色系マスクと塗り／消し（段 2）

5. **`mask.wand` v1**（`ops/mask/wand.rs`：自動選択）
   - **入力**：1 入力 `image: Image`（全 9 画素形式を受理、`Numeric::Exact`）。
   - **引数**（`deny_unknown_fields`）：
     - `at`：`ParamKind::Point`（`IPoint`）、既定 `{ x: 0, y: 0 }`、`Origin::Source`。起点が画像外のときは空マスク（全タイル `Tile::Zero`）。
     - `tolerance`：`ParamKind::Int { min: 0, max: 255, step: 1 }`、既定 `32`（`Origin::Free`）。`Indexed8` 入力では `paint::fill` と同じくパレット番号一致のため `tolerance == 0` のみ許可し、非ゼロは推論で `BadParams` 拒否する（エディタの自動選択ツールは `Indexed8` 画像では許容差を 0 固定／無効表示にする）。
     - `connectivity`：`ParamKind::Enum(&["four", "eight"])`、既定 `"four"`（`Origin::Free`）。
     - `contiguous`：`ParamKind::Bool`、既定 `true`（`Origin::Free`）。`false` は画像全体の同色選択。
     - `format`：`ParamKind::Enum(&["gray8", "gray16"])`、既定 `"gray8"`（`advanced`、`Origin::Free`）。
   - **実装・`Reach`・`Preview`・`work_bytes`**：
     - 既存の `crate::paint::fill::fill_mask`（64 ビット語スパン BFS、E22 凍結済み）および `fill_work`（`work_bytes` 申告）をそのまま共有し、ビット `Mask` から `Gray8`/`Gray16` `Raster`（選択外タイルは `Tile::Zero`）を生成する。
     - `REGION = false`・`Reach::Global` を無条件に固定し、動的分岐は `Op::preview(p)` のみとする：
       - **`contiguous == true`**：1px 境界線からの漏れ・保存結果との食い違いを防ぐため `Preview::FullOnly` とする（上流の調整スライダー変更時は M19 自動補正の上流変更と同じく NFR-11 対象外。自動選択の実行と下流マスク付き調整ドラッグは NFR-11 25 ms 内を目標とする）。
       - **`contiguous == false`**：`Preview::Scaled` とする。`preview_params` で `scale_point(at, level)` をレベルの入力範囲 `[0, lw - 1] × [0, lh - 1]` へクランプするのは **等倍の `at` が `[0, full_w) × [0, full_h)` の内側にあるときのみ** とし、等倍で画像外だったときは画像外座標のまま保って空マスクを維持する。
     - **`Downscale` のゼロタイル短絡（段 2）**：`render::preview::downscale`（`imaging::resample` の `Filter::Box`）で入力が `Gray8`/`Gray16` のとき、出力タイルに対応する入力タイルすべてが `Tile::Zero` なら計算をスキップして `Tile::Zero` を返す短絡を追加し、`mask.wand` 後の縮小コストを最小化する。

6. **`mask.color_range` v1**（`ops/mask/color_range.rs`：色域選択）
   - **入力**：1 入力 `image: Image`（全 9 画素形式を受理、`Reach::Same`、`REGION = true`、`Preview::Scaled`、`Numeric::Exact`）。
   - **引数**（`deny_unknown_fields`、**全引数が `Origin::Free`** であり、別サイズの複数画像への一括レシピ適用がそのまま機能する）：
     - `color`：`ParamKind::Color { alpha: false }`、既定 `[0, 128, 255]`（基準色 RGB8 の 3 要素配列。既存の `image.convert` `matte`・フロント `makeColor(rgba, false)` と同じ `ParamKind::Color { alpha: false }` 契約に統一）。
     - `tolerance`：`ParamKind::Int { min: 0, max: 255, step: 1 }`、既定 `32`。
     - `softness`：`ParamKind::Int { min: 0, max: 255, step: 1 }`、既定 `16`。
     - `format`：`ParamKind::Enum(&["gray8", "gray16"])`、既定 `"gray8"`（`advanced`）。
   - **凍結整数式（`Numeric::Exact`）**：
     - 各画素のアルファが `0`（完全透明、`GrayA*`/`Rgba*`/`Indexed8` パレット `a == 0`）のときはマスク値 `0` とする。
     - 8 ビット入力（`Gray8` は $R=G=B=Y$、`Indexed8` はパレット展開）は RGB 差 $(dr, dg, db)$ から $d = \operatorname{isqrt}(dr^2 + dg^2 + db^2) \in [0, 441]$、しきい値 $T = \text{tolerance}$、フェザー幅 $S = \text{softness}$ とする。16 ビット入力は基準色・$T$・$S$ を $\times 257$ して同じ整数ユークリッド距離 $d = \operatorname{isqrt}(dr^2 + dg^2 + db^2)$（`u64`）で計算する。
     - $d \le T$ なら $M$、$d \ge T + S$（または $S == 0$ かつ $d > T$）なら $0$、$T < d < T + S$ なら $\operatorname{round\_div}((T + S - d) \cdot M,\; S)$。非一致タイルは自動 `Tile::Zero` 圧縮。

7. **`mask.fill` v1**（`ops/mask/fill.rs`：選択範囲を塗る）
   - **入力**：2 入力 `base: Image`（必須）・`mask: Image[Gray8|Gray16]`（必須）。`REGION = true`、`Preview::Scaled`、`Numeric::Exact`、`MetaAccess::Map`（`SpaceMap::Identity`、`TimeMap::Identity`）。
   - **出力形式**：`opacity == 0.0` または `blend == "over" && color[3] == 0` の恒等時は `mask.erase` と同様に入力画素形式をそのまま維持する。それ以外のときは `base` と同じ形式を基本とし、`Indexed8` は `Rgba8` へ展開、`Gray*`/`GrayA*` に有彩色（`!(r == g == b)`）を塗るときは `Rgb*`/`Rgba*` へ昇格する（`base` が不透明なら `blend == "replace"` で半透明色を塗るときのみアルファ付きへ昇格、`"over"` や不透明色なら不透明を維持）。
   - **引数**（`deny_unknown_fields`、`Origin::Free`）：
     - `color`：`ParamKind::Color { alpha: true }`、既定 `[0, 0, 0, 255]`。
     - `opacity`：`ParamKind::Float { min: 0.0, max: 1.0, step: 0.01 }`、既定 `1.0`。
     - `blend`：`ParamKind::Enum(&["over", "replace"])`、既定 `"over"`。
   - **凍結式**：24MP で全面の一時塗りラスタを作らず、各タイル上で直接合成する（チャンネル最大値 $M \in \{255, 65535\}$、16 ビット時は `color` の各成分を $\times 257$、実効マスク係数 $m_{\text{eff}} = \operatorname{round\_div}(o \cdot m,\; 65535) \in [0, 65535]$）。`"over"` は `layer.blend` v1 の `blend_normal` と完全一致とする。`"replace"` は透明下地との境界での黒ずみを防ぐため乗算済み重み補間とし、$m_{\text{eff}} == 0$ は `base` 画素をそのまま維持、$m_{\text{eff}} > 0$ は $w_s = a_{\text{src}} \cdot m_{\text{eff}},\; w_b = a_b \cdot (65535 - m_{\text{eff}}),\; w_{\text{out}} = w_s + w_b,\; a_{\text{out}} = \operatorname{round\_div}(w_{\text{out}},\; 65535)$（不透明下地では $a_b = M$）を求め、$a_{\text{out}} == 0$ は `[0, 0, 0, 0]`、$a_{\text{out}} > 0$ は各色チャンネルを $c_{\text{out}} = \operatorname{round\_div}(c_{\text{src}} \cdot w_s + c_b \cdot w_b,\; w_{\text{out}})$ とする。`opacity == 0` または `mask` が範囲外／`Tile::Zero` かつ同形式のタイルは O(1) で `base` タイルを `Arc` ゼロコピー共有する。
   - **`Reach`**：`port 0 (base) → Reach::Same`、`port 1 (mask) → opacity == 0` で `Reach::Empty`・サイズ確定時は `Reach::Affine(translate(0, 0), mask_size, base_size)`・`AtMost` 時は `Reach::Same`。

8. **`mask.erase` v1**（`ops/mask/erase.rs`：選択範囲を消す）
   - **入力**：2 入力 `base: Image`（必須）・`mask: Image[Gray8|Gray16]`（必須）。`REGION = true`、`Preview::Scaled`、`Numeric::Exact`、`MetaAccess::Map`（`SpaceMap::Identity`、`TimeMap::Identity`）。
   - **出力形式（不透明自動昇格）**：`opacity == 0.0` の恒等時を除き、アルファのない形式は自動でアルファ付きへ昇格する（`Rgb8 → Rgba8`、`Rgb16 → Rgba16`、`Gray8 → GrayA8`、`Gray16 → GrayA16`、`Indexed8 → Rgba8`。既存 `formatWiden` バッジ `RGBA へ`・JPEG 保存時の `Loss::Alpha` 警告にそのまま連動する）。
   - **引数**（`deny_unknown_fields`、`Origin::Free`）：
     - `opacity`：`ParamKind::Float { min: 0.0, max: 1.0, step: 0.01 }`、既定 `1.0`。
   - **凍結式**：$m_{\text{eff}} = \operatorname{round\_div}(o \cdot m,\; 65535) \in [0, 65535]$ とし、各画素の出力アルファを $a_{\text{out}} = \operatorname{round\_div}(a_{\text{in}} \cdot (65535 - m_{\text{eff}}),\; 65535)$ とする。$a_{\text{out}} == 0$ かつ元の $a_{\text{in}} > 0$（新たに完全に消えた画素）は全チャンネル `[0, 0, 0, 0]` として疎な `Tile::Zero` 性を保つ（元から $a_{\text{in}} == 0$ だった画素や $m_{\text{eff}} == 0$ の画素は元の RGB を保持する）。`m_eff == 0` かつ同形式のタイルは O(1) で `base` タイルを `Arc` 共有する。`Reach` は `mask.fill` と同じ。

### 21.4 セッションのメインチェーン単位（`BackboneUnit`）・レシピ・一括の DAG マスク対応（段 3）

- **メインチェーン単位 `BackboneUnit` による `AddNode`・`RemoveNode`・`MoveNode`・`doc::compose_at` の一般化**：
  - M20 §20.5 ではメインチェーン上の単一ノードだけを線形 3 操作の対象としていたが、M21 でマスク付き調整ダイヤモンド `layer.blend(prev, op(prev), mask_branch(prev))` や `mask.fill(prev, mask_branch(prev))`・`mask.erase(prev, mask_branch(prev))` をメインチェーン上で自在に追加・削除・並べ替えできるよう、段 3 で **メインチェーン単位（`BackboneUnit`）** の規則へ拡張する：
    - **単位の形**：メインチェーン（出力 0 から各ノードの入力 0 をたどる主チェーン）上の代表ノード `R`（直前のメインチェーンポートを `prev` とする）について、`R` が通常ノードなら `{R}` 単独、`R` が `layer.blend`・`mask.fill`・`mask.erase` かつ `R` の入力 `1..` から上流へたどる部分木のうち `prev` 以前（`prev` 自身を含む）と他単位から共有されるノードを除いた**プライベートブランチノード集合**がすべて `prev` のみをメインチェーン入口として参照している場合、その `{R} ∪ プライベートブランチ` を 1 つの `BackboneUnit` として扱う。
    - **`AddNode` / `RemoveNode` / `MoveNode`**：
      - 単位境界への挿入（`AddNode`）・単位代表の削除（`RemoveNode`：プライベートブランチも一括回収し、後続単位の `prev` 参照ポート群をまとめて直前メインチェーンポートへ張り替え）・単位の並べ替え（`MoveNode`：移動単位および元の後続単位・新位置の後続単位それぞれの `prev` 参照ポート群を一括張り替えして DFS 順へ整列）を 1 Undo 単位で行う。
      - 単位に収まらない非標準の共有分岐点（例：複数レイヤーで共有されている中間ノード）に対する `RemoveNode`・`MoveNode` は、従来どおり `IssueCode::BadGraph` で無汚染拒否する（E67 の分岐点保護は非 `BackboneUnit` 共有ブランチでの検証へ揃える）。
    - **`doc::compose_at` の途中挿入一般化**：`at < base.nodes.len()`（プリセット適用 `Step::ApplyPreset`）でも、`base` のメインチェーン単位列の `at` 番目の境界へレシピを挿入し、後続単位の `prev` 参照ポート群をレシピ出力へ張り替えられるようにする。
- **レシピ保存（`Recipe::from_doc`）と結び付け（`recipe/bind.rs`）**：
  - `Recipe::from_doc` で `keep` に含まれないノードを外したあと、出力 0 から到達不可能な孤立ノードを自動的に剪定する（0 入力ノードであっても出力から未到達なら `BadGraph` にせず安全に除外する）。
  - `recipe/bind.rs` の結び付け走査で `base.nodes.len() + index` ではなくシフト後の `NodeId` 位置引きを使うことで、DFS 再整列後の DAG 文書でも結び付けが正しく解決するようにする。
  - `kura-core` 一括加工（`batch.rs`・`precheck.rs`・`recipes.rs`）で、マスク付き調整・`mask.fill`・`mask.erase`・異サイズ画像に対する `mask.color_range` レシピの一括適用がエディタ保存と完全ビット一致（E4）し、事前チェックの形式拡張・`Loss::Alpha`・メモリ見積もりが実結果と一致することを **B19・C7** で検証する。

### 21.5 画面状態の選択範囲 `SelectionState`・`kura://` 配信・適用コマンド（段 4）

- **セッション外の `SelectionState`（`kura-core/src/edit/editor/selection.rs`）**：
  - ADR-249 (8) に従い、選択範囲は `EditSession`（文書の履歴・`dirty`・下書き・保存対象）から完全に分離した画面状態 `SelectionState` として `editor::State` 内に持つ（比較表示 `compare_view` と同じ独立設計）。
  - 内容は、そのまま `mask.*` サブグラフへ 1:1 展開できる式木 **`SelectionExpr`**（`Shape`・`Wand`・`ColorRange`・`Paint`・`Combine { mode, a, b }`・`Refine { base, morph, feather, invert }`）と、選択専用の軽量履歴（最大 32 操作）、および直近の評価結果（世代 `gen: u64`・評価した出力 `rev`・評価したレベル `level`・等倍出力寸法 `(w, h)`・`Gray8` マスクの `PartialValue`・等倍外接矩形 `bounds: Option<IRect>`・非空タイル座標一覧 `tiles: Vec<[u32; 2]>`・全画素空か `empty: bool`）。
  - **座標系と出力寸法変化**：`SelectionExpr` は常に**現在の出力 0 の等倍座標系**で持つ。編集操作や Undo/Redo によって出力 0 の寸法が変わったとき（`crop`・`resize`・`rotate`・`pad` 等）は `SelectionState` を自動クリアし、フロントへ同期する。色系選択（`Wand`・`ColorRange`）の基準画素は現在の出力 0 の評価結果から読む。
- **マスクタイルの `kura://` 不変配信**：
  - `kura-core/src/serve.rs`・`src-tauri/src/protocol.rs`・`editor/selection.rs` に **`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`** を新設する（`Cache-Control: immutable`、`application/octet-stream`、1 タイル最大 `256 × 256 × 1 = 64 KiB` の生 `Gray8` バイト列）。
  - `Tile::Zero` の空タイルは `tiles` 一覧に含めないため、フロントは非空タイルだけを取得する。1 回のタイル取得からフロントは「動く点線（`v >= 128` の 4 近傍境界）」と「保護領域の半透明赤／暗幕オーバーレイ（`255 - v` の強度）」の両方を 0 追加通信で描画する。
- **選択範囲への編集操作（すべて `Edit::InsertSubgraph` 1 操作＝1 Undo 単位）**：
  - **マスク付き調整・効果を適用する**：対象操作は「必須入力 1 つ（`Image` 受理）かつ `SpaceMap::Identity`・`TimeMap::Identity`・`Lift` 問わず 1 枚画像で寸法を変えない調整／効果操作」に限定する（`image.crop`/`resize`/`rotate` 等の幾何操作は選択範囲マスク調整の対象外）。`SelectionExpr` を展開したマスクチェーンの末尾に常に恒等または設定済みの **`mask.refine` を 1 個配置**（後から 1 操作 `SetParam` だけでぼかし・広げる／狭める・反転を整えられる構造）し、`op(base)` と `layer.blend(base, op, mask_refine)` を `InsertSubgraph` 1 操作で挿入する。
  - **選択範囲を塗る**：`SelectionExpr` 展開（末尾 `mask.refine`）＋ `mask.fill(base, mask_refine)` を `InsertSubgraph` 1 操作で挿入する。
  - **選択範囲を消す**：`SelectionExpr` 展開（末尾 `mask.refine`）＋ `mask.erase(base, mask_refine)` を `InsertSubgraph` 1 操作で挿入する。
  - **選択範囲で切り抜く**：
    - `SelectionExpr` が「単一矩形（整数座標・`morph == 0`・`feather == 0`・`invert == false`）」なら、外接矩形 `bounds` で通常の **`image.crop(rect: bounds)`** 1 ノードだけを追加する（元の不透明形式を維持する）。
    - 非矩形・ぼかしあり・反転ありのときは、`SelectionExpr` 展開（末尾の `mask.refine` で `invert` を反転）→ `mask.erase(base, mask_inv)` → `image.crop(rect: bounds)` を `InsertSubgraph` 1 操作で挿入する（`bounds` が空のときは何もしない）。
  - **適用後の選択範囲と統合 `⌘Z`**：
    - 上記いずれかの適用操作が成功したら画面の選択範囲を自動解除する。
    - 選択操作と文書操作はフロント／エディタの**統合 `⌘Z` タイムライン**（`appMenu.ts` の「取り消す」／「やり直す」と完全連動）で管理し、① 選択を足し引きしている途中の `⌘Z` は直前の選択 1 歩を戻し、② 選択を操作へ適用した直後の `⌘Z` は **1 回で文書ノードの取り消しと同時に適用直前の選択範囲を復元** し、③ 選択範囲を残したまま右パネルで既存操作の引数を変えた直後の `⌘Z` はタイムライン末尾の文書編集を先に 1 操作戻して選択範囲はそのまま維持する（選択解除直後の `⌘Z` も選択を再復元し、選択履歴が空になったら通常の文書 Undo へそのまま繋がる）。
- **`NodeSummary.inputs` とダイヤモンド内ノードの既存ツール透過**：
  - `NodeSummary`（`kura-core/src/edit/editor/view.rs`・`src-tauri/src/dto.rs`・`src/ipc/bindings.ts`）に `inputs: Vec<PortRef>` を追加し、フロントがメインチェーン単位（マスク付き調整・マスク塗り・マスク消し）を構造的に認識できるようにする。
  - `image_tools.rs`（`build_node_infos`・`compute_compare_mapping`・`white_balance_pick_step`・`histogram`）と `Step::AutoAdjust` が、マスク付き調整ダイヤモンド内の `op_node`（`layer.blend` の入力 1 かつ `op_node.inputs[0] == blend.inputs[0]`）をメインチェーン `blend` と同一座標空間として透過的に扱うようにする。これによりマスク付きレベル補正の［自動］・マスク付きホワイトバランスの［グレー点スポイト］・［操作の前と比較］・形式拡張バッジがすべてそのまま動作する。

### 21.6 画面（ツールレール・選択ツール・動く点線・右パネル。段 5〜段 6）

画面レイアウト・操作・ショートカット・アクセシビリティの正本は `docs/design.md` §3.1・§4・§6 および承認モック `docs/design/mockups/ImageSelection.html` とする（ADR-262）。

- **段 5（キャンバス側）**：左端の縦ガラスツールレール（案 1C：幅 `44px`・角丸 `--radius-2xl`［22px］・余白 `--space-1`［4px］・9 枠・グループボタンの右下小三角と再クリック／長押し `320ms`／右クリック／キーボード展開）、選択ツール 7 種（矩形・楕円・投げ縄・多角形・自動選択・色域・ブラシで選ぶ）と `⇧`/`⌥` 組み合わせ修飾、下部ガラスカプセル 2 段構成（案 2A：選択中のみアクションバーを上段に出す）、専用オーバーレイ `<canvas>` による白黒 2 重破線（縮小〜等倍はタイル境界パターン、高ズーム時は 1 CSS px ピクセル辺線分、`prefers-reduced-motion` で静止）と保護側半透明赤／暗幕のオーバーレイ表示（`Q`、ブラシ系選択・マスクブラシ編集時は自動 ON）、統合 `⌘Z`・`Esc` 連鎖・`⌫` 5 段階優先順位。
- **段 6（右パネル側）**：案 A インライン・アコーディオンのメインチェーン単位集約（案 3A：マスク付き調整を 1 行＋`24×18px` マスクサムネイルで表示し、展開内に `［調整｜マスク］` 2 タブを置き、`調整` タブ下端にも不透明度 1 行［`layer.blend.opacity`］を添え、`マスク` タブ側でも不透明度・`mask.refine` 3 欄・`［選択範囲に戻す］`・`［ブラシで修正］`・`［マスクを外す］` を操作できる）、`mask.fill` / `mask.erase` 行のインライン編集、`［＋ 操作を追加］` の選択範囲自動連携、レシピ保存シートでのメインチェーン単位グループ選択。

### 21.7 受け入れテスト・性能目標・ファズ（段 7）

- **受け入れテスト**：
  - **E69（段 1）**：`mask.shape`・`mask.paint`・`mask.combine`・`mask.refine` のゴールデン・適合・`FixedPointList` 往復・新 `ParamKind` E53・8×8 スキャンライン素朴参照一致・正 8 角形 4 パス VHGW の全半径（$r = 1..=100$、穴なし・`Reach::Neighborhood` 厳密一致・タイル分割一致）・`Reach::Empty` 指紋分離キャッシュヒット 100% ＆ `plan_level` メインチェーン `full_set` 非汚染・`mask.paint` `apply_appended` E21・疎ゼロタイル・`work_bytes` と `mem_smoke`。
  - **E70（段 2）**：`mask.wand`（E22 連結一致・`Indexed8` 許容差 0・`contiguous` の `FullOnly`/`Scaled` 分岐・`Downscale` ゼロタイル短絡）・`mask.color_range`（全引数 `Origin::Free`・16bit スケール・滑らかさ単調性）・`mask.fill`・`mask.erase`（全 9 形式・不透明自動昇格・`a_out == 0` ゼロタイル化）のゴールデン・適合・マスク付き調整ダイヤモンド E18/E31/E32/E4 結合。
  - **E71（段 3）**：`BackboneUnit` の `AddNode`/`RemoveNode`/`MoveNode`・`doc::compose_at` 途中挿入・非単位共有分岐点拒否・E33 参照モデル拡張・`Recipe::from_doc` 未到達剪定・`recipe/bind.rs` DAG 結び付け、および `kura-core` の **B19**（マスク付き調整・異サイズ `color_range`・`fill`/`erase` レシピの一括適用 E4 バイト一致）・**C7**（事前チェック形式拡張・`Loss::Alpha`・見積もり一致）。
- **性能・メモリ確認（段 7、`kura-devtools bench edit`・`mem_smoke`）**：
  - 24MP（6000×4000）・Apple M4 Max・リリース・`MallocSpaceEfficient=1`・3 スレッド静穏回（`load < 8.0`）で、① 選択の編集操作（矩形・楕円・投げ縄・自動選択・色域・ブラシ・整え）と ② マスク付き調整の引数ドラッグ 1 操作・マスク整えドラッグ 1 操作が **NFR-11（p95 ≤ 25 ms）** を満たすこと、NFR-16（1/3/16 スレッド一致）、NFR-17（24MP `mask.refine`・`mask.wand`・マスク付き調整の `mem_smoke`）を確認する。
- **ファズ（段 7）**：M21 全 8 操作の構造化ファズ **`m21_args`**（`FixedRect`・`FixedPath`・`FixedPointList`・`MaskStrokes`・範囲外拒否・決定性・`apply == apply_region`・`plan_level`）を新設し、`document`・`doc_parts`・`recipe` へマスク DAG のシードを追加してリリース長時間ファズを実行する。

### 21.8 段の中で測って・確認して決めること

- **`mask.wand(contiguous = true)` の 24MP 実測（レベル 2・段 7）**：段 7 で 24MP 実測を行い、1 ビット不変の高速化（`paint/fill.rs` の形式別 `Matcher`・タイル遅延一致 `LazyMatch`・48 KiB チャンク化 `SpanStack`、および `imaging/resample.rs` の非負重み `Gray8` 専用ゼロタイル行／列スキップ＋単調 `y_cursor`）により 3 スレッド静穏回で p50 3.31〜4.02・p95 **7.89〜9.82 ms**（最適化前 p95 30.86 ms から 3 倍超高速化）となった。操作中だけ粗いレベルで近似する処理は不要とし、`Preview::FullOnly` の厳密等倍連結をそのまま維持する（ADR-263）。
- **NFR-11 判定ケースと保存増分の登録（段 7）**：24MP 選択の編集操作 8 件・マスク付き調整ダイヤモンド 3 件の全 11 件を `kura-devtools bench edit`（`bench_edit::masks`、`--group masks`）の NFR-11 判定対象（`testing::bench::target(11, "preview")`）および NFR-16（12 ケース）へ登録し、マスク付き調整＋`mask.fill` の 24MP 等倍保存増分を参考記録として `docs/requirements.md`・`docs/architecture.md §13` へ記録した（ADR-263）。

### 21.9 各段で作ったもの（実装に応じて追記）

- **段 1（2026-12-20）**：
  - **`Reach::Empty` 最適化**（`render/cache.rs`・`render/preview.rs`・`render/area.rs`・`render/mod.rs`）：`Fingerprint::of_shape`（`kura-fp-shape-v1`）と共通判定 `is_shape_only_empty_port`（`node.enabled && !node.lifted && Dim::Exact && (port > 0 || MetaAccess::Write) && reach_for(port) == Reach::Empty`）を導入し、上流画素変化での `mask.shape`・`mask.refine`・`layer.blend(opacity = 0)` の 100% キャッシュヒットと部分描画 `Origin::Exact` キャッシュ登録を実現した（`draw_miss` で `cache.insert` 前に `!ins.iter().any(Value::holes_read)` を検証し、万一の穴タイル読み出しによるキャッシュ汚染も防ぐ）。`plan_level` ではパス 1 で同辺の `full_set` 上向き伝播を止め、パス 2 で `SeamBuilder::ensure_blank_carrier` により共有 0 入力 `image.blank` ダミーキャリア（`Tile::Zero`・ヒープ 0 B）へ差し替え、差し替えで孤立したレベルのノード・継ぎ目を剪定する仕組みを実装した。
  - **新規引数型とフロント同期**（`geom.rs`・`paint/{points,list,mod}.rs`・`op.rs`・`value/raster.rs`・`src/ipc/bindings.ts`・`src/features/editor/opsCatalog.ts`・`src/i18n/ja.ts`）：`FixedRect`・`FixedPointList`（zigzag LEB128 ＋ base64url 正規形、上限 1,024 サブパス・262,144 頂点・`±2^31·256`、`unbase64` 前の最大文字数ガード）・`ChunkedList<T>` 汎用化・`ParamKind::{FixedRect, FixedPath, MaskStrokes}`・`Raster::share_tile`（二次入力からの `TileChoice::ShareTile` O(1) ゼロコピー共有）を追加し、`opsCatalog.ts` で `mask.*` を現行線形 `addableOps` から除外して型・テストを同期した。
  - **マスク操作前半 4 種とゴールデン**（`ops/mask/{mod,shape,paint,combine,refine}.rs`、`goldens/mask.{shape,paint,combine,refine}/v1.jsonl`）：
    - `mask.shape` v1（`empty`/`rect`/`ellipse`/`path`、256 ビット乗除 `1/512 px` 楕円 AA、`i128` `div_round_half_even` パス交点、非 AA 画素中心点包含、`Dim::Exact` のみ `Reach::Empty`、`path` の `Op::work_bytes` 申告・`u32` 辺添字化・`try_reserve_exact`・空交差タイル先行確保回避）
    - `mask.paint` v1（`Gray8`/`Gray16` 専用、`MetaAccess::Map`、`paint::stroke`・`AppendItems`・`apply_appended` 共有、8 タイル超並列での `Tiles` 絞り込みによる減算ゼロタイル非実体化＋`Tile::Zero` 再圧縮）
    - `mask.combine` v1（`add`/`subtract`/`intersect`、8+16→`Gray16` 昇格、`Tile::Zero`・`Share`/`ShareTile` 短絡）
    - `mask.refine` v1（正 8 角形 4 パス単一入力窓クランプ VHGW `morph` → `blur_core` `BlurSpace::Encoded` `feather`［`apply_region` 併用時は外周ハロータイルで全面早期終了・包含重複排除のうえ `blur_support` 重なり部分矩形のみで計算し `Reach` 外穴読み 0］→ `invert`）
  - **受け入れ検証・24MP メモリ実測**（`tests/m21_stage1.rs`・`crates/kura-devtools/src/mem_smoke.rs`）：E69 全 12 テスト（楕円・パス・正 8 角形モルフォロジーの素朴参照一致、4 タイル幅ハロー穴・大 `feather` 重複排除回帰、`BlurSpace::Encoded` 線形検証、`Reach::Empty` 100% キャッシュヒット・偽 `Reach::Empty` 非汚染回帰・`plan_level` メインチェーンレベル 2 維持・`trim_alpha` `Dim::AtMost` 追従、`mask.shape(path)` `work_bytes` 狭予算拒否、`mask.paint` `apply_appended` E21、疎ゼロタイル）、E53 新 `ParamKind` 適合、新規ゴールデン 4 種すべて通過。24MP `mem_smoke`（`jpeg-24mp-mask-refine-jpeg`、Apple M4 Max・リリース・3 スレッド）は読む `137.9 MiB`（見積 274.7）・通し `153.3 MiB`（見積 709.5）で予算内を確認した。
- **段 2（2026-12-20）**：
  - **マスク操作後半 4 種とゴールデン**（`ops/mask/{wand,color_range,fill,erase}.rs`、`goldens/mask.{wand,color_range,fill,erase}/v1.jsonl`［計 16 行、すべて `*`］）：
    - `mask.wand` v1：`paint::fill::fill_mask`・`fill_work`（`Op::work_bytes` 申告）を共有し、全 9 形式・`Indexed8` `tolerance == 0` 強制（非ゼロは `IssueCode::BadParams`）・画像外起点 `Tile::Zero`・`contiguous` の `Preview::FullOnly`/`Scaled` 分岐（`preview_params` で等倍画像内のみクランプし画像外座標はレベルでも画像外を維持）を実装した。
    - `mask.color_range` v1：全引数 `Origin::Free`（`color` は既存 `ParamKind::Color { alpha: false }` 契約どおり 3 要素 RGB8 `[0, 128, 255]`）、透明画素除外・16bit `× 257`・整数ユークリッド距離＋線形フェザー・`Tile::Zero` 短絡を実装した。
    - `mask.fill` v1：`layer.blend` の `blend_normal`・`opacity_u16`・`copy_base_tile` を共有し、`"over"` の `layer.blend` 完全一致、`"replace"` の乗算済み重み補間（透明下地黒フリンジゼロ）、恒等時形式維持・形式昇格規則、マスク外／`Tile::Zero` マスクの `TileChoice::Share` ゼロコピー共有、不透明黒 `Tile::Zero` の非誤短絡、ポート別 `reach_for`/`effect`/`param_change`（形式変化時 `Area::All`）を実装した。
    - `mask.erase` v1：不透明形式の自動アルファ昇格・恒等時形式維持・新規完全消去 `[0, 0, 0, 0]` ゼロタイル再圧縮・既存透明 RGB 保持・ポート別 `reach_for`/`effect`/`param_change` を実装した。
  - **`Downscale` / `resize_smooth` のゼロタイル短絡**（`imaging/resample.rs`）：`smooth` を `Raster::from_tile_choices` 化し、縮小フィルタの実際のサポート窓 `[cx0, cx1) × [ry0, ry1)` に重なるすべての元タイルが `Tile::Zero` である出力タイルのみ O(1) で `Tile::Zero` とした（`Indexed8` 非ゼロパレット 0 は除外。全 9 形式 × `Box`/`Bilinear`/`Lanczos3` × タイル境界ハローで短絡なし実装と 1 ビット完全一致を単体テストで確認）。
  - **受け入れ検証・フロント同期**（`tests/m21_stage2.rs`・`tests/{region,preview}.rs`・`testing/region.rs`・`src/ipc/bindings.ts`・`src/i18n/ja.ts`・`src/features/editor/opsCatalog.test.ts`）：E70 全 6 テスト（全 9 形式・`Downscale` 短絡・マスク付き調整ダイヤモンド E18/E31/E32/E4 結合）および `random_dag` 組み込み・全ポート `reach_is_sound`・`bindings.ts`/`ja.ts` 同期を通過した。
- **段 3（2026-12-20）**：
  - **共通 `BackboneUnit`・`EditSession`・`doc::compose_at` の一般化**（`crates/kura-engine/src/doc.rs`・`session/edit.rs`）：決定的反復後行 DFS `topo_dfs_indices` とメインチェーン単位ヘルパー（`backbone_chain_refs`・`backbone_unit_refs`・`check_exclusive_backbone_consumer`・公開 `doc::backbone_prefix`）を `doc.rs` に一元化し、合流操作 `layer.blend`・`mask.fill`・`mask.erase` のプライベートブランチと全 `prev` 参照入口 `entry_ports` を 1 単位として扱うよう `Edit::{AddNode, RemoveNode, MoveNode}` と `doc::compose_at` を一般化した。入力の変わらない内部枝ノードは `Arc<SNode>` 共有を保ち、非単位の共有ブランチ・古いメインチェーン境界（`idx > 0` の先頭入力含む）跨ぎ・複数出力・孤立ノード参照は `IssueCode::BadGraph` で無汚染拒否する（`doc::compose` は 0 入力根を含む非メインチェーン文書の末尾追記と E49 結合則を維持）。
  - **レシピ保存の未到達剪定と DAG 結び付け**（`crates/kura-engine/src/recipe/{mod,bind}.rs`・`crates/kura-core/src/edit/editor/image_tools.rs`）：`Recipe::from_doc` で外したノードの入力 0 バイパス後に出力から逆向き到達可能なノードだけを残し、孤立した 0 入力 `image.blank`・外された合流ブランチ・未使用の非主入力（外した固定素材）を自動剪定するようにした（到達可能な 0 入力欠落は `BadGraph`、剪定ノード結び付けは `BadParams` で拒否）。`recipe/bind.rs` にシフト後 `NodeId` 位置引き・上流到達サブグラフ抽出 `prefix_for`（未使用非主入力の射影込み）・`Engine::instantiate_at` を実装し、`kura-core` の `Step::ApplyPreset`（`apply_preset_step`）も `doc::backbone_prefix`＋`Engine::instantiate_at` へ統合してマスク付き文書への途中プリセット挿入・結び付けに対応した。
  - **受け入れ検証（E71・E33・E4・B19・C7）**（`tests/m21_stage3.rs`・`tests/{session,e4,m20_stage5}.rs`・`kura-core/src/edit/{batch_tests,editor/tests}.rs`）：E71 全 5 テスト、E33 素朴参照モデルの `BackboneUnit` 同期＋`m21_backbone_unit_random_sequences_match_model`、E4 `editor_path_matches_batch_path_on_m21_backbone_unit_edits`、E67 の非 `BackboneUnit` 共有分岐点保護整合、B19（異サイズ・JPEG/PNG/Gray8/Rgb16/Display P3 の 5 アイテムに対するマスク調整・`mask.fill`・`mask.erase` 一括保存と実エディタ保存の E4 バイト一致・`create_from_editor` 剪定・`.kurarecipe` 往復・1 vs 4 スレッド決定性）、C7（`precheck` 形式拡張 2 倍／3 倍・JPEG `Loss::Alpha`・`mask.wand`/`mask.refine`/`mask.shape(path)` `work_bytes` 狭予算 `TooLarge`・`Audio`/`Frames` `NotApplicable` 一致）、および `m21_stage3_apply_preset_mid_insert_into_masked_document` を通過した。
- **段 4（2026-12-20）**：
  - **セッション外 `SelectionState` とマスク評価**（`crates/kura-core/src/edit/editor/selection.rs`・`crates/kura-engine/src/render/region.rs`）：`EditSession` の `rev`・`dirty`・下書き・保存を一切汚さない `SelectionState`（式木 `SelectionExpr`［`Shape`/`Wand`/`ColorRange`/`Paint`/`Combine`/`Refine`］・選択専用履歴最大 32 操作・統合 `⌘Z`/`⇧⌘Z` タイムライン［`Selection`/`Doc`/`Apply`、`Committed` の `merged`/`noop`/初期値戻し消滅および選択時の `st.session.seal()` と `save`/`add_fixed_input` を含む全確定経路で厳密同期］・1 枚画像専用ガード［`Audio`/`Frames` を `EditorError::Invalid` で安全拒否］）を実装した。`View`・`preview: true` の仮評価だけを独立 `selection_latest` で supersede し、確定操作（`preview: false`・`Paint`・`CommitPreview`・`CancelPreview`・`SelectAll`・`Invert`・`Clear`・`Undo`・`Redo`・`LoadFromNode`）は古いプレビューを止めつつ `editor.cancel` で完走させて確定消失を防ぐ。`admit_preview`＋`SeamLastGuard`＋`settle` で評価し、図形系のみの選択はヒープ 0 B の `Raster::zeroed` ダミー参照を使って主文書を再計算せず評価し、色系（`Wand`/`ColorRange`）は現在出力 0 の画素から評価して画素変化時にライブ再評価・寸法変化時は自動クリアする（`Dim::AtMost` 文書では `State::resolved_sizes` LRU にレベル 0 実寸を記録し、未確定 `Superseded` 時の誤クリア保留と Undo 時選択復元を両立）。評価失敗時は古い公開マスクもクリアして食い違いを防ぎ、`PartialValue::is_zero_tile` による O(1) 空タイル除外で非空タイル座標一覧 `tiles` と外接矩形 `bounds` を生成する。
  - **選択適用・確定マスク編集・統合履歴の `Step` 群と IPC・`kura://` 配信**（`kura-engine/src/doc.rs`・`editor/{selection,tile,mod,view}.rs`・`serve.rs`・`src-tauri/src/{protocol.rs,commands/edit.rs,lib.rs}`・`src/ipc/{bindings.ts,edit.ts,media.ts}`）：
    - `Step::{ApplySelectionAdjust, ApplySelectionFill, ApplySelectionErase, ApplySelectionCrop}` をすべて `Edit::InsertSubgraph` 1 操作（末尾 `mask.refine` 常設・`ApplySelectionAdjust` は 1 必須 `Image` 入力かつ `SpaceMap::Identity`・`TimeMap::Identity`・同寸法プローブ検証、途中挿入時は下流 `SpaceMap::Identity` および `doc::check_backbone_insert_exclusive` による `BackboneUnit` 排他消費検証、`ApplySelectionCrop` は単一整数非ぼかし非反転矩形なら `image.crop` 1 ノードで不透明形式維持・それ以外はレベル 0 厳密 `bounds` と反転 `mask.refine` → `mask.erase` → `image.crop`）として実装し、適用後の選択自動解除と統合 `UnifiedUndo`/`UnifiedRedo`（`head_rev` 検証つき、適用直後 1 回で文書 Undo＋選択復元、選択中文書変更は文書優先 Undo）を実装した。
    - 段 6 向け確定マスク API として `SelectionOp::LoadFromNode`（下流 `SpaceMap::Identity` 検証つき逆展開）・`edit_mask_view`（最大 16 件・32 MiB 上限 LRU、同一 `(node, level)` 置換）・`Step::PaintNodeMask`（`!enabled || !invert` 判定による `mask.paint` 追記／挿入）・`Step::RemoveNodeMask`（非孤立・`offset == (0, 0)`・単一入力 op 検証のうえ `Edit::RemoveSubgraph` で調整ノードをメインチェーン昇格）を先行実装した。
    - 公開マスク（`selection_now`・`selection_before`・`masks`）は `exact()` 値を `st.cache.register_external`/`unregister_external`、`Origin::Scaled` 値を `st.lease.set_extra` で対話予算へ計上し、`Editor::relieve()` の早期リターン前に `masks` と `selection_before` を優先解放する。
    - `Route::EditSelection`（`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`、`gen >= 1`）と `Route::EditMask`（`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）を `serve.rs`・`protocol.rs`・`editor/tile.rs`（状態のロックを待たない lock-free、`Gray8` 生バイト列、`Gray16` は `down16`、`Tile::Zero`/古い世代 404、`immutable`、§4.1 4 ヘッダ・HEAD 対応）へ追加し、`src/ipc/media.ts` に `editSelectionTileUrl`（`gen >= 1`）・`editMaskTileUrl` を用意した。
  - **`NodeSummary.inputs` とダイヤモンド内 `op_node` ツール透過**（`editor/{view,image_tools}.rs`・`commands/edit.rs`・フロントモック同期）：`NodeSummary`・`EditNodeDto` へ `inputs: Vec<PortRef>` を追加して `doc_delta` 張り替え追従を保証し、`image_tools.rs`（`build_node_infos`・`compute_compare_mapping`・`map_output_to_node_input`・`histogram_target`・`AutoAdjust`・`WhiteBalancePick`）がマスク付き調整ダイヤモンド（`layer.blend(prev, op_node(prev), mask)`、`offset == (0, 0)`、`op_node` `SpaceMap::Identity`）の `op_node` を `blend` と同一座標空間として透過的に扱うようにした。
  - **受け入れ検証**（`editor/selection_tests.rs`・`editor/view.rs`・`serve.rs`・`protocol.rs`・`commands/edit.rs`・`src/ipc/media.test.ts`）：コア結合 14 テスト（選択操作・`Tile::Zero` 404・`Audio`/`Frames` 拒否・32 操作履歴・統合 `⌘Z`/`⇧⌘Z` 全パターンおよび Redo 切り捨て／`Merge` 消滅／選択跨ぎ `seal`／`add_fixed_item`・形式変更コミット同期・公開マスク予算計上と 32 MiB 上限・`relieve` 優先解放・確定選択非 supersede・途中挿入 `BackboneUnit` 排他検証・`image.trim_alpha` `Dim::AtMost` 実寸復元と `Superseded` 保留・評価失敗時クリア・`RemoveNodeMask`/`PaintNodeMask` 境界・ダイヤモンド内ツール透過・段 6 向け確定マスク 4 API・E4 保存一致・lock-free タイル配信・縮小表示中のレベル 0 厳密 `bounds` 切り抜き）および HTTP プロトコル・DTO・フロント全 175 ファイル 3,446 テストを通過した。
- **段 5（2026-12-20）**：
  - **デザイントークン・アイコン・文言同期**（`src/styles/tokens.css`・`docs/design/tokens.css`・`src/components/icons/{SelectRect,SelectEllipse,Lasso,PolygonLasso,MagicWand,ColorRange,SelectBrush,CombineReplace,CombineAdd,CombineSubtract,CombineIntersect,MaskOverlay}Icon.tsx`・`src/i18n/ja.ts`）：新トークン 4 種（`--selection-stroke-light`・`--selection-stroke-dark`・`--mask-overlay`・`--mask-overlay-scrim`）を両 `tokens.css` へ完全同一で追加し（`styles.test.ts` 57 テスト通過）、専用 SVG アイコン 12 種と選択 UI 日本語文言を揃えた。
  - **案 1C 左端縦ガラスツールレールと上部比較バー整理**（`src/features/editor/{Editor.tsx,Editor.module.css,editorKinds.ts,OpsPanel.tsx}`・`src/features/editor/image/{ImageToolRail.tsx,ImageParts.tsx,imageKind.ts,EditorCanvas.tsx}`）：上部中央を比較カプセルのみにし（旧 `.tools`/`.tool` 削除）、`.canvasHost` を `isolation: isolate; z-index: 0` で封じ込め、左端に幅 44px・角丸 `--radius-2xl`・余白 `--space-1` の縦ガラスレール 9 枠（選択 3 組＋右下小三角・`data-key-owner="true"`・未選択時即切替／選択中再クリック・長押し 320ms［閉鎖・外離し時の `suppressClickGroup` 確実にクリア］・右クリック・キーボード `Space`/`↓`/`→` による `role="menu"` グループポップオーバー展開・`Escape` フォーカス復帰・複数フレーム画像での無効化と理由表示）を配置した。`EditorCanvas` の `measureInsets` が `[data-editor-rail]` 幅を `left` 余白へ組み込み、`[data-editor-capsule]` の 2 段切替も `ResizeObserver` で追従する。macOS WebKit のフォーカス同期のため、キャンバス `pointerdown`・左ツールレール／下部カプセル非入力操作時は `syncStageFocus` で右パネル残留フォーカスを舞台 `[data-editor-stage]` へ戻し、右パネル行クリックは該当ボタンへ `focus({ preventScroll: true })` を行う。
  - **選択ツール 7 種・直列化・適用の編集操作・統合 `⌘Z`・ショートカット**（`src/features/editor/{editorStore.ts,opsCatalog.ts}`・`src/features/editor/image/{toolStore.ts,imageStore.ts,imageKeys.ts}`・`src/app/appMenu.ts`）：
    - 矩形・楕円（整数スナップによる単一矩形 `image.crop` 1 ノード維持、`pointerdown` の `⇧`/`⌥`/`⇧⌥` 組み合わせ修飾とドラッグ後 `⇧` 1:1・`⌥` 中心展開の共存）・投げ縄・多角形（始点スナップ／`dblclick` 重複頂点抑止／`↵` 確定／`⌫` 1 頂点戻し／`Esc` 中止）・自動選択（`indexed8` 許容差 0 固定無効・短縮「隣接」トグル）・色域選択（クリック基準色取得＋`role="img"` チップ＋許容差／滑らかさライブ更新）・ブラシで選ぶ（`⌥`/`⇧` 一時切替、自動オーバーレイ ON と退出時自動戻し）を実装し、`startCrop` / `toggleWhiteBalancePick` 開始時も未確定の `selectionDraft` をクリアする。
    - `imageStore.ts` の単一 FIFO 直列化チェーン `serialTail`（アイドル時同期起動・ビジー時直列待機）へ `preview: true` も単一スロット最新合流（`pendingPreview`）で載せ、確定 `edit_selection_op`（`preview: false`・`cancelPreview` 等）や `stepEdit` が投入された瞬間に未送信の待機プレビューを即破棄・世代更新し、送信済み in-flight プレビューの完了後に確定 IPC を送ることで Rust への到達順逆転を完全に防止した。適用の編集操作（`applySelectionAdjust`/`Fill`/`Erase`/`Crop`）はすべて `at: null` で末尾挿入し、実 Rust が返す `created: [blend_id]` から `layer.blend.inputs[1]` を辿って追加した調整本体（`selectCreatedOp`）を選択する。
    - `editorUndo`/`editorRedo` を `unifiedUndo`/`unifiedRedo` へ接続し、`appMenu.ts` の「取り消す」／「やり直す」有効判定も `selection.unifiedCanUndo`/`unifiedCanRedo` へ連動させた。`imageKeys.ts` で `M`/`⇧M`・`L`/`⇧L`（`isReplayed` 無視）・`W`/`⇧W`・`Q`・`⌘A`（複数フレーム時も背後の一覧選択へ落とさず通知）・`⌘D`（`!shiftKey`）・`⇧⌘I`・`[`/`]`（ブラシで選ぶの大きさ増減）・`⌥` 選択ツール非横取りを実装し、`preDown` で `Escape` 優先順（比較解除 → 作成中パス中止 → WB）および多角形 `⌫`/`↵`（`isKeyControl` 優先順位③より前の優先順位②）を `docs/design.md` §6 と厳密一致させた。
  - **案 2A 下部 2 段ガラスカプセルと専用オーバーレイ `<canvas>`**（`src/features/editor/image/{ToolSettings.tsx,selectionDraw.ts,SelectionOverlay.tsx}`）：選択中のみ上段アクションバー（`［調整・効果 ▾］`［同サイズ 1 入力 `maskableAdjustOps()` のみ］・`［塗る］`・`［消す］`・`［切り抜く］`・`［整える ▾］`［`morph`/`feather`/`invert` 3 欄ライブプレビュー・確定・取消・既定戻し・アンマウント時仮破棄］・`［反転］`・`［解除］`）を表示し、下段に組み合わせ 4 択・ツール別設定・`［オーバーレイ］(Q)` と半透明赤（`--mask-overlay`）⇔ 無彩色暗幕（`--mask-overlay-scrim`）色調切替を置いた。`SelectionOverlay` は単一 `useLayoutEffect([openId, session])` 内でキャッシュ生成・ストア／コントローラ購読・初回＋`ResizeObserver` のみの `sizeCanvas()`・タイル到着 1 rAF 合流を完結し、60fps ループ内のリフローや `draft` 変更時の `phase` リセットを排除した（筆仮描き単独・比較ホールド・切り抜き中・`prefers-reduced-motion: reduce` では点線 rAF を回さない）。`SelectionTileCache` は表示範囲＋周囲 1 タイル環カリング・同時 6 本上限（`MAX_MASK_TILE_LOADS = 6`）・整数キー `Uint8Array` 直接参照によるタイル単位増分輪郭キャッシュを備え、`drawSelectionOverlay` は `parseCssRgba` 直書きフォールバックなし・オフスクリーン 1 回転写の $O(\text{頂点数})$ 選択ブラシ仮プレビューを描画する。
  - **受け入れ検証**（`src/features/editor/image/ImageSelection.test.tsx`・`src/features/editor/{editorStore,editorKeys,Editor}.test.ts*`・`src/features/editor/image/toolStore.test.ts`・`src/features/editor/audio/audioKeys.test.ts`・`src/app/appMenu.test.ts`・`src/styles/styles.test.ts`）：新規 16 テスト（初回マウント rAF・24MP 384 タイルカリング＆同時 6 本＆増分輪郭・O(頂点数) 大ブラシ不透明スクラッチ仮描き＆解放・WebKit 右パネル残留フォーカス復帰・暗幕 scrim 切替・整える反転・`preview: true` 単一スロット合流＆`previewRunnerGen` 確定直列化＆`viewEdit` 非破棄・`created=[blendId]` `inputs[1]` 選択・`Escape` 比較優先・多角形 `⌫` vs `data-key-owner` 優先順を含む）とフロント全 176 ファイル 3,535 テスト・`prettier`・`eslint`・`tsc`・`cargo fmt`・`cargo clippy`・`check-goldens-append-only`・`check-engine-features` をすべて通過した。
- **段 6（2026-12-20）**：
  - **フロントエンド `BackboneUnit` 構造認識とメインチェーンインデックス整合・Rust メインチェーン描画／下流幾何保護**（`crates/kura-engine/src/session/snapshot.rs`・`crates/kura-core/src/edit/editor/{mod,selection}.rs`・`src/features/editor/backboneUnits.ts`・`src/features/editor/editorStore.ts`・`src/features/editor/image/formatWiden.ts`・`src/features/editor/image/imageStore.ts`）：
    - Rust に `Snapshot::backbone_chain` を追加し、`editor::paint_edit`（`Step::Paint`）をメインチェーン末尾 `chain.last()`／`at: chain.len()` へ統一してマスク付き調整後のペン・消しゴム・塗りつぶし描画（新規＆追記）を保証した。また `selection::ensure_downstream_identity` を共通化し、`extract_selection_from_node` に加えて `paint_node_mask`（`Step::PaintNodeMask`）でも下流非恒等変換を `EditorError::Invalid` で拒否するようにした。
    - フロントに Rust `doc.rs`／`selection.rs` と 1:1 一致する `parseBackboneUnits`・`findUnitForNode`・`backboneRepIds`・`insertionBackboneIndex`・`hasDownstreamGeometry`・`unclaimedNodeIds`・`unitDisplayName`・`unitSummary` を実装し、`editorStore.ts`（`selectAdjacent`・`removeNode`・`moveNode`・`moveNodeTo`・`addOp`［`selectCreatedOp = null` リセット込み］・`applyPreset`）・`imageStore.ts`（`focusNode`・`confirmCrop`・`startCrop` 下流幾何判定・`startCompare`）・`formatWiden.ts`（`findFirstWidenNode`・`insertFormatAt`）をすべてメインチェーン単位基準へ統一した。
  - **案 3A 右パネル `OpsPanel`・マスクサムネイル・マスクタブ・`［ブラシで修正］` 連動**（`src/features/editor/OpsPanel.tsx`・`src/features/editor/AddOpPopover.tsx`・`src/features/editor/image/{MaskThumbnail.tsx,ImageMaskPane.tsx,ImageParts.tsx,EditorCanvas.tsx,ToolSettings.tsx,selectionDraw.ts,SelectionOverlay.tsx,imageKeys.ts}`・`src/features/editor/Editor.module.css`・`src/i18n/ja.ts`）：
    - マスク付き操作行をメインチェーン 1 行＋非入れ子兄弟の `24×18px` マスクサムネイルボタン（クリックで展開＋`マスク` タブ直行）に集約し、有効スイッチ・削除・並べ替えは代表ノード ID へ送り、問題・形式拡張バッジは単位全体を集約した。`MaskThumbnail` は長辺 192px 目標の粗いレベル `edit_mask_view`＋`editMaskTileUrl` 取得を `(session, rev, nodeId)` 単位で重複排除・LRU 64 件・最大 `MAX_THUMB_CONCURRENCY = 4` 並列キューで制御し（Rust 16 枠 LRU の 17 行超自己追い出し防止）、404／バイト長不足／通信例外／`view.rev !== status.rev` 不一致時はキャッシュせず真っ黒・異版汚染を防ぐ。
    - 展開本体に WAI-ARIA Tabs（`role="tablist"`/`role="tab"`/`role="tabpanel"`・`data-key-owner="true"`・roving `tabIndex`・`←`/`→`/`Home`/`End` 移動）の `［調整｜マスク］` 2 タブを設けた。`調整` タブでは `maskedAdjust`・`mask.fill`・`mask.erase` のすべてで不透明度を `0..100%` `OpacityRow` に統一し、`マスク` タブでは `96×64px` サムネイル（`maskThumbLabel`）・`［キャンバスにオーバーレイを表示］`・不透明度・`mask.refine` 3 欄（`境界のぼかし` `0..250 px`・`広げる／狭める` `-100..100 px`・`マスクを反転`、`preview`→`commitPreview`／`Escape` キャンセル・`ticket` 追跡による拒否時張り付き防止）・`［選択範囲に戻す］`・`［ブラシで修正］`・`［マスクを外す］`（`maskedAdjust` のみ）を実装した。下流に有効な幾何操作があるノードではオーバーレイ・ブラシ編集・選択復元を無効化して理由注記（`downstreamGeometryMaskHint`）を表示する。
    - 確定済みマスクのキャンバスオーバーレイ表示（`nodeMaskOverlay`、`forViewRev`/`forViewLevel` 記録による無駄再取得抑止、常にビューポートカリング維持）と `［ブラシで修正］` モード（自動でオーバーレイ ON、上部バナー＋`data-cursor="selectBrush"`＋`⌥`/`⇧` 一時切替、下部カプセル切替）を実装した。`createImageAdapter` の `useEditorStore.subscribe`（`dispose` で解除）で `⌘I` 情報パネル切替・選択外れ・ノード消滅・下流幾何付与時の自動解除を保証し、確定マスクオーバーレイ表示中は背後の選択点線描画と 60fps `rAF` を抑止する。ブラシ編集中の `Q` はオーバーレイ色調切替（確定オーバーレイ単独時は解除）、`⌘A`/`⌘D`/`⇧⌘I`・`⌥` 一時スポイト・キャンバス側 `⌫`・ドラッグ中 `\`/`⇧\` 比較割り込みを抑止する。
    - 右パネル「操作を追加」ポップオーバー（`AddOpPopover`）は画像エディタで空でない選択範囲があるとき上部に「現在の選択範囲をマスクにして追加します」バナー（開くたび既定 ON）と対象調整・効果への `マスク付き` タグを出し、ON のまま選ぶと選択中メインチェーン単位の直後（下流に有効な幾何操作がある場合は末尾 `at: null` へフォールバック）へ `applySelectionAdjust` を呼ぶ。
  - **レシピ保存シート・レシピ詳細画面のメインチェーン単位対応**（`src/features/recipes/{SaveRecipeSheet.tsx,recipeModel.ts,RecipeView.tsx,Recipes.module.css}`）：`SaveRecipeSheet` を `BackboneUnit` 単位（＋未帰属ノードフォールバック）の 1 行チェック＋`マスク付き` バッジへ改め、1 回のトグルで単位内全メンバーノード ID を原子的に `keep` 出し入れし、既定レシピ名・プリセット保存の調整／効果既定チェックはメインチェーン単位のみを対象にした。`recipeRows` に `outputs` 引き受けと `BackboneUnit` 集約を追加し、`RecipeView` でマスク付き調整を 1 行＋`マスク付き` バッジとして表示するようにした。
  - **受け入れ検証**（`crates/kura-core/src/edit/editor/selection_tests.rs`・`src/features/editor/backboneUnits.test.ts`・`src/features/editor/image/ImageMaskPanel.test.tsx`・`src/features/editor/editorStore.test.ts`・`src/styles/styles.test.ts`）：Rust 結合テスト（`m21_stage6_paint_node_mask_rejects_downstream_geometry_and_step_paint_appends_at_backbone_tail`：マスク付き文書での `Step::Paint` 新規＆追記・下流幾何 `Step::PaintNodeMask` 拒否＆無効化復帰）およびフロント新規 24 テスト（メインチェーン単位集約・安全ガード・`formatWiden`・`recipeRows`・案 3A サムネイル直行・粗いレベル 4 並列キュー＆404/別 `rev` 非キャッシュ・WAI-ARIA Tabs キーボード操作・`MaskParamSlider` チケット解除・下流幾何 3 操作無効化・`mask.erase` 不透明度統一・`［ブラシで修正］` 連動＆`Q`/`⌘A`/`⌥`/`⌫`/`\` 保護・`⌘I` パネル切替自動解除・`nodeMaskOverlay` 時点線 rAF 抑止・`AddOpPopover`・`SaveRecipeSheet`・`RecipeView`）を含め、フロント全 178 ファイル 3,571 テスト・Rust ワークスペーステスト・`prettier`・`eslint`・`tsc`・`cargo fmt`・`cargo clippy`・`check-goldens-append-only`・`check-engine-features` をすべて通過した。
- **段 7（2026-12-21）**：
  - **1 ビット不変高速化による `mask.wand(contiguous = true)` 24MP NFR-11 達成**（`crates/kura-engine/src/paint/fill.rs`・`crates/kura-engine/src/imaging/resample.rs`）：初回 24MP 実測（3 スレッド p95 30.86 ms）の律速だった ① 全 384 タイル一括走査＋145 MiB キュー先行確保を、形式別特化 `Matcher`・タイル遅延一致 `LazyMatch`・48 KiB チャンク化 `SpanStack`（上限は `queue_cap` 厳守）へ、② 縮小 `smooth` の汎用浮動小数ループを非負重み `Gray8 → Gray8` 専用ゼロタイル行／列スキップ＋単調 `y_cursor`（`smooth_gray8_nonneg_tile`）へ 1 ビット不変で最適化し、全 9 形式・3 フィルタ・全ゴールデンで完全一致を単体テストで確認したうえで 3 スレッド p95 **7.89〜9.82 ms**（3.1〜3.9 倍高速化）を達成した。
  - **24MP ベンチマーク・`mem_smoke`・一括 E4 照合**（`crates/kura-devtools/src/bench_edit.rs`・`bench_edit/masks.rs`・`mem_smoke.rs`・`bench_app/batch.rs`）：`bench edit --group masks` に選択の編集操作 8 件＋マスク付き調整ダイヤモンド 3 件（NFR-11 全 11 件、3 スレッド静穏回 3 回 p95 **0.36〜11.92 ms** 全達成、NFR-16 12 ケース × 3 回＝36/36 全一致）と 24MP 保存参考記録（`photo-save-masked-diamond-fill` 中央値 124.4〜130.0 ms）を追加した。24MP `mem_smoke` 3 ケース（`mask-refine-jpeg` 通し 153.0 / 見積 709.5・`mask-wand-fill-jpeg` 184.3 / 784.8・`mask-erase-png` 225.1 / 487.2 MiB、各狭予算 128 MiB `Limit` 拒否確認）および `bench batch --mask`（異サイズ PNG 100 件・`MacDurability`、3 スレッド上書き 2,035 ms・別名 2,100 ms・実エディタ E4 照合 0/10 不一致）を通過した。
  - **構造化ファズ `m21_args` 新設と長時間ファズ・締め**（`crates/kura-engine/src/testing/m21_args.rs`・`testing.rs`・`tests/fuzz_smoke.rs`・`fuzz/{Cargo.toml,README.md,fuzz_targets/m21_args.rs}`・`docs/{requirements,architecture,editing,decisions,roadmap}.md`・`README.md`）：M21 全 8 操作を網羅する構造化ファズ `m21_args` と、`document`・`doc_parts`・`recipe` への M21 マスク DAG シードを追加し、リリース長時間ファズ（`m21_args` 60 秒 873,312 回＋3 対象各 30 秒、計 **11,424,049 回**）で crash・oom・timeout・panic 0 件および nightly コンパイルを確認して ADR-263 と締めドキュメントを記録した。
