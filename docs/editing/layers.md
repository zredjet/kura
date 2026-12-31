> [← docs/editing.md（編集エンジン仕様・目次）](../editing.md)

## 22. レイヤー（M22 の計画）

M22「レイヤー」（`docs/roadmap.md` M22・ADR-249 (2)(7)・ADR-264。2026-12-21 の計画）の技術仕様と段割り。画面の正本は `docs/design.md` §3.1・§4・§6（承認モック：`docs/design/mockups/ImageLayers.html`・案 L4 正式採用）。

- **方針と非対象**：
  - **レイヤーは値にせず、文書のメインチェーンとブランチの DAG で表す**（ADR-249 (2)。`Value::Layered` と `layers.flatten` は作らない）。M20 の疎なゼロタイル・複数 `Downscale` 継ぎ目・メインチェーンキャッシュピン・作業色空間・固定素材、および M21 の `mask.*`・`BackboneUnit` の上にそのまま載せる。
  - **通常保存（`⌘S`）**は従来どおり平坦化した 1 枚画像をアイテムへ書き、レイヤー構造は文書（バージョン）に保持する。他アプリへレイヤーのまま渡す用途には **レイヤー付き PSD 書き出し（`psd-kura-enc/1`）** を用意する（§22.5）。
  - **M22 の対象外**：任意の回転・自由変形・傾け・遠近（M24。M22 は平行移動と軸平行の拡大縮小のみ）／レイヤー効果（ドロップシャドウ・境界線・光彩等）／スマートオブジェクト・ベクタ文字／図形レイヤー（M25）／PSD の調整レイヤーレコード（`levl`/`curv` 等）相互変換および Kura 同士の完全可逆束 `.kurabundle`（将来の専用束形式へ役割分離。§22.5）／2 コマ以上のアニメ画像でのレイヤー編集（複数フレームは従来どおり `Frames` のまま）。

### 22.1 `layer.blend` v2（全 20 合成モード・`over`/`atop`/`mix`・段 1）

- **バージョンの更新と完全後方互換（`Op::migrate(1)`）**：
  - `layer.blend` の現在版を `1 → 2` へ上げ、旧バージョン v1 の実装は持たず `Op::migrate(1)` で移行する（`audio.eq` v1→v2 と同じ規則。`.claude/rules/engine.md`）。
  - `migrate(1)` は v1 文書に v2 専用フィールド（`composite`）や `"normal"` 以外の `mode` が混ざっていれば `Err` を返し（`Registry::resolve` は `audio.eq` v1→v2 と同じく `IssueCode::UnknownVersion` として拒否する）、正当な v1 引数（`{ mode: "normal", opacity, offset }`）へ既定値 `composite: "over"` を補う。既存の `crates/kura-engine/goldens/layer.blend/v1.jsonl`（6 行）には 1 行も触れず v2 実装＋`migrate(1)` で全行 1 ビット完全一致を維持し、新たに `goldens/layer.blend/v2.jsonl` を追加する。
  - Aseprite デコーダ用の `crates/kura-engine/src/imaging/blend.rs` は `aseprite-kura-dec/1` の 1 ビット互換（`tests/aseprite_ref.rs`）を守るため完全に分離温存し、M22 の `layer.blend` v2 とは共有しない。
- **引数（`deny_unknown_fields`、既定値あり）**：
  - `mode`：`ParamKind::Enum` 全 **20 種**（既定 `"normal"`、`Origin::Free`）：
    - 通常系（1）：`"normal"`
    - 暗くする系（4）：`"darken"`・`"multiply"`・`"colorBurn"`・`"linearBurn"`
    - 明るくする系（4）：`"lighten"`・`"screen"`・`"colorDodge"`・`"linearDodge"`
    - コントラスト系（3）：`"overlay"`・`"softLight"`・`"hardLight"`
    - 比較・減算除算系（4）：`"difference"`・`"exclusion"`・`"subtract"`・`"divide"`
    - 色成分 HSL 系（4）：`"hue"`・`"saturation"`・`"color"`・`"luminosity"`
  - `opacity`：`ParamKind::Float { min: 0.0, max: 1.0, step: 0.01 }`、既定 `1.0`（有限値のみ、`Origin::Free`）。
  - `offset`：`ParamKind::Point`（`IPoint`）、既定 `{ "x": 0, "y": 0 }`（`Origin::Source`）。
  - `composite`：`ParamKind::Enum(&["over", "atop", "mix"])`、既定 `"over"`（`Origin::Free`、`advanced`）。
    - `"mix"` は **`mode == "normal"` かつ `offset == { x: 0, y: 0 }`** のときのみ許可し、それ以外の組み合わせは `infer` で `IssueCode::BadParams` とする（監査 C3）。
- **出力の画素形式（推論で決定）**：
  - ビット深度：`base`・`top` のいずれかが 16 ビットなら 16 ビット、そうでなければ 8 ビット。
  - 色／グレー：`base`・`top` のいずれかが `Rgb*`・`Rgba*`・`Indexed8` ならカラー、両方 `Gray*`・`GrayA*` ならグレー。
  - アルファ有無：
    - **`composite == "over"` または `"atop"`**：v1（§20.1）と同じく `base` が不透明（`Rgb8`/`Rgb16`/`Gray8`/`Gray16`）なら不透明形式を維持し、`base` がアルファ付き（`Rgba*`/`GrayA*`）または `Indexed8` ならアルファ付きとする。
    - **`composite == "mix"`（監査 C3）**：`top` 範囲外が `[0, 0, 0, 0]` となるため、不透明形式を維持するのは **`base`・`top` とも不透明かつ実行時に `w_top >= w_base && h_top >= h_base` が確定しているときのみ**（`Dim::Exact` 同士で `tw >= bw && th >= bh`）とする。いずれかがアルファ付き／`Indexed8`、または `w_top < w_base || h_top < h_base` が確定しているときはアルファ付き形式へ昇格する。不透明同士で `Dim::AtMost` を含み実行時まで `top` が `base` を覆うか確定しない組み合わせは、`Op::apply` の純粋性と推論形式一致を守るため `infer` で `IssueCode::BadInput` として拒否する（正規の通過グループは `top` と `base` が常に同寸のため、24MP `Rgb8` メインチェーンの性能劣化は起きず、通過グループ内で `mask.erase` 等が走った場合や小さい `top` の範囲外でもアルファを失わない）。
- **全 20 合成モードの凍結式 $B(C_b, C_s)$（作業色空間の符号化値、8 ビット $M = 255$・16 ビット $M = 65535$）**：
  - 入力の深さ変換（8→16 は $\times 257$）・グレー→RGB（$R=G=B=Y$）・`Indexed8` パレット展開は §5.2 の凍結式を使う。整数丸め除算は $\operatorname{round\_div}(n, d) = \lfloor (2n + d) / (2d) \rfloor$ とする（整数 15 モードの 16 ビット中間演算および合成式の分子は最大でも $2 \cdot 65535^3 + 65535^2 < 2^{50} \ll 2^{64}$ のため、すべて `u64` でオーバーフローせず計算できる；`a_s` の $a_{\text{top}} \cdot o \cdot m$ のみ `u128` を使う）。
  - **整数 15 モード（`Numeric::Exact`、全ターゲットでゴールデン `*`、チャンネル独立 $b, s \in [0, M]$）**：
    1. `normal`：$s$
    2. `darken`：$\min(b, s)$
    3. `multiply`：$\operatorname{round\_div}(b \cdot s,\; M)$
    4. `colorBurn`：$b = M \implies M$；さもなくば $s = 0 \implies 0$；さもなくば $M - \min\!\left(M,\; \operatorname{round\_div}((M - b) \cdot M,\; s)\right)$
    5. `linearBurn`：$(b + s).\text{saturating\_sub}(M)$
    6. `lighten`：$\max(b, s)$
    7. `screen`：$b + s - \operatorname{round\_div}(b \cdot s,\; M)$
    8. `colorDodge`：$b = 0 \implies 0$；さもなくば $s = M \implies M$；さもなくば $\min\!\left(M,\; \operatorname{round\_div}(b \cdot M,\; M - s)\right)$
    9. `linearDodge`：$\min(M,\; b + s)$
    10. `hardLight`：$2s \le M$ のとき $\operatorname{round\_div}(b \cdot 2s,\; M)$；$2s > M$ のとき $s' = 2s - M$ として $b + s' - \operatorname{round\_div}(b \cdot s',\; M)$
    11. `overlay`：$\operatorname{hardLight}(s, b)$
    12. `difference`：$|b - s|$
    13. `exclusion`：$b + s - \operatorname{round\_div}(2 \cdot b \cdot s,\; M)$
    14. `subtract`：$b.\text{saturating\_sub}(s)$
    15. `divide`：$b = 0 \implies 0$；さもなくば $s = 0 \implies M$；さもなくば $\min\!\left(M,\; \operatorname{round\_div}(b \cdot M,\; s)\right)$（`0/0 = 0`、`正/0 = M` を明示凍結）
  - **浮動小数 5 モード（`Numeric::Float`、ターゲットごとのゴールデン、IEEE 754 `f64` 四則＋`f64::sqrt` のみ、超越関数・OS `libm` 呼び出し 0 回）**：
    - 各チャンネルを $b = c_b / M,\; s = c_s / M \in [0.0, 1.0]$ へ正規化し、求めた各出力チャンネル $v$ を $\lfloor \operatorname{clamp}(v, 0.0, 1.0) \cdot M + 0.5 \rfloor \in [0, M]$ の整数へ量子化して下の共通整数合成式へ渡す（不透明同士では $C_o = B(C_b, C_s)$ そのものとなる）。
    16. `softLight`（W3C Compositing Level 1 §10.1、チャンネル独立）：
        - $s \le 0.5$ のとき：$b - (1.0 - 2.0 s) \cdot b \cdot (1.0 - b)$
        - $s > 0.5$ のとき：$D(b) = \bigl((16.0 b - 12.0) b + 4.0\bigr) b$（$b \le 0.25$）または $\sqrt{b}$（$b > 0.25$）を用いて $b + (2.0 s - 1.0) \cdot (D(b) - b)$
    17. `hue`・18. `saturation`・19. `color`・20. `luminosity`（W3C Compositing Level 1 §10.2 / PDF 1.7、非分離 RGB 3 成分。グレー＋グレー出力は $(Y, Y, Y)$ として計算し R=G=B の同一値から $Y$ を取る）：
        - $\operatorname{Lum}(r, g, b) = 0.3 r + 0.59 g + 0.11 b$、$\operatorname{Sat}(r, g, b) = \max(r, g, b) - \min(r, g, b)$。
        - $\operatorname{ClipColor}(r, g, b)$（IEEE 754 `f64` の `0.3 + 0.59 + 0.11 == 1 - 2^{-53}` による $0.0/0.0 = \text{NaN}$ 完全防止式で凍結）：
          1. $l = \operatorname{Lum}(r, g, b),\; n = \min(r, g, b)$ を求める。$n < 0.0$ のとき、**$l \le 0.0$ または $l \le n$ なら即 `(0.0, 0.0, 0.0)` を返す**。さもなくば各 $c \in \{r, g, b\}$ を $c \leftarrow l + ((c - l) \cdot l) / (l - n)$ で更新する。
          2. **手順 1 の更新後の $(r, g, b)$ から $x = \max(r, g, b)$ を求める**。$x > 1.0$ のとき、**$l \ge 1.0$ または $x \le l$ なら即 `(1.0, 1.0, 1.0)` を返す**。さもなくば各 $c \in \{r, g, b\}$ を $c \leftarrow l + ((c - l) \cdot (1.0 - l)) / (x - l)$ で更新する。
          3. 最後に $[0.0, 1.0]$ へクランプして整数量子化する（全 $[0, 65535]^3$ 入力で `NaN`/`±Inf` は 0 件）。
        - $\operatorname{SetLum}(C, l) = \operatorname{ClipColor}(r + d, g + d, b + d)$（$d = l - \operatorname{Lum}(C)$）。
        - $\operatorname{SetSat}(C, s)$：3 チャンネルの昇順添字 $(i_{\min}, i_{\text{mid}}, i_{\max})$ を **同値時は固定優先順 $R < G < B$** で決定し、$C[i_{\max}] > C[i_{\min}]$ なら $C'[i_{\text{mid}}] = ((C[i_{\text{mid}}] - C[i_{\min}]) \cdot s) / (C[i_{\max}] - C[i_{\min}])$・$C'[i_{\max}] = s$・$C'[i_{\min}] = 0.0$、同値なら $(0.0, 0.0, 0.0)$。
        - `hue` $= \operatorname{SetLum}(\operatorname{SetSat}(C_s, \operatorname{Sat}(C_b)), \operatorname{Lum}(C_b))$、`saturation` $= \operatorname{SetLum}(\operatorname{SetSat}(C_b, \operatorname{Sat}(C_s)), \operatorname{Lum}(C_b))$、`color` $= \operatorname{SetLum}(C_s, \operatorname{Lum}(C_b))$、`luminosity` $= \operatorname{SetLum}(C_b, \operatorname{Lum}(C_s))$。
  - `numeric_for`：`composite != "mix"` かつ `opacity_u16(opacity) > 0` かつ `mode` が浮動小数 5 モードのときのみ `Numeric::Float`、それ以外は `Numeric::Exact`。
- **3 種の `composite` 凍結合成式とタイル短絡規則（`D = 65535`・$o = \lfloor \text{opacity} \cdot D + 0.5 \rfloor$・マスク値 $m \in [0, D]$）**：
  1. **`"over"`（通常の重ね合わせ・W3C Straight Alpha）**：
     - $a_s = \operatorname{round\_div}(a_{\text{top}} \cdot o \cdot m,\; D^2) \in [0, M]$。
     - $a_s == 0$：`base` を出力形式へ広げた画素そのまま（`base` の $\alpha = 0$ RGB を保持）。
     - $a_b == 0$ かつ $a_s > 0$：$a_{\text{out}} = a_s,\; c_{\text{out}} = c_{\text{top}}$。
     - $a_b == M$ かつ $a_s == M$：$a_{\text{out}} = M,\; c_{\text{out}} = B(c_b, c_s)$。
     - $a_b == M$ かつ $0 < a_s < M$：$a_{\text{out}} = M,\; c_{\text{out}} = \operatorname{round\_div}(B(c_b, c_s) \cdot a_s + c_b \cdot (M - a_s),\; M)$。
     - 一般（$0 < a_b < M$ かつ $0 < a_s \le M$）：$w_{\text{out}} = a_s M + a_b (M - a_s)$、$a_{\text{out}} = \operatorname{round\_div}(w_{\text{out}},\; M) \in [1, M]$、$c_{\text{out}} = \operatorname{round\_div}\!\left(c_{\text{top}} \cdot a_s (M - a_b) + B(c_b, c_s) \cdot a_s a_b + c_b \cdot a_b (M - a_s),\; w_{\text{out}}\right)$（`mode == "normal"` では $B = c_{\text{top}}$ より v1 の $c_{\text{top}} \cdot a_s M + c_b \cdot a_b (M - a_s)$ と恒等一致）。
     - **短絡**：`out_fmt == base_fmt` で `opacity == 0`・`top` 矩形非交差・`mask` 範囲外／`Tile::Zero`・重なる全 `top` タイルが範囲外／アルファ付き `Tile::Zero` のいずれかなら、全 20 モードで `base` タイルを O(1) `Arc` 共有する。
  2. **`"atop"`（クリッピング・W3C Straight Alpha）**：
     - $a_s = \operatorname{round\_div}(a_{\text{top}} \cdot o \cdot m,\; D^2) \in [0, M]$。
     - $a_s == 0$：`base` を出力形式へ広げた画素そのまま（上の `"over"` 規則と同じく `base` タイル O(1) 共有と完全一致）。
     - $a_s > 0$ かつ $a_b == 0$：出力は全チャンネル `0`（`[0, 0, 0, 0]`）。
     - $a_s == M$ かつ $a_b > 0$：$a_{\text{out}} = a_b,\; c_{\text{out}} = B(c_b, c_s)$。
     - $0 < a_s < M$ かつ $a_b > 0$：$a_{\text{out}} = a_b,\; c_{\text{out}} = \operatorname{round\_div}\!\left(c_b \cdot (M - a_s) + B(c_b, c_s) \cdot a_s,\; M\right)$。
     - **短絡**：`"over"` と同じ `base` 共有短絡に加えて、`out_fmt.has_alpha()` かつ `base` の全バイト 0 タイルが完全透明な黒（`Rgba*`・`GrayA*`、またはパレット 0 番が `[0, 0, 0, 0]` の `Indexed8`）で `base` タイルが `Tile::Zero` のときは O(1) で `Tile::Zero` を返す。
  3. **`"mix"`（通過グループ出口・乗算済み重み補間・監査 C3）**：
     - 補間重み $t_p = \operatorname{round\_div}(o \cdot m,\; D) \in [0, D]$（`a_top` には依らない）、$s_0 = D - t_p,\; s_1 = t_p$。
     - $t_p == 0$：`base` を出力形式へ広げた画素そのまま。
     - $t_p == D$：`top` を出力形式へ広げた画素そのまま（`top` 範囲外は `[0, 0, 0, 0]`）。
     - $0 < t_p < D$：$w_b = a_b \cdot s_0,\; w_t = a_{\text{top}} \cdot s_1,\; w_{\text{out}} = w_b + w_t$ として、$a_{\text{out}} = \operatorname{round\_div}(w_{\text{out}},\; D)$、$a_{\text{out}} == 0$（または $w_{\text{out}} == 0$）なら `[0, 0, 0, 0]`、さもなくば $c_{\text{out}} = \operatorname{round\_div}(c_b \cdot w_b + c_{\text{top}} \cdot w_t,\; w_{\text{out}})$（透明下地や消去領域でも黒フリンジを生じない）。
     - **短絡（監査 C3 厳守）**：**`"over"` 用の `top == Tile::Zero ⇒ base 共有` 短絡は絶対に適用しない**。許可する短絡は次の 3 つのみ：① $t_p == 0$（`opacity == 0` または `mask` が範囲外／`Tile::Zero`）かつ `out_fmt == base_fmt` のときの `base` 共有、② $t_p == D$（`opacity == 1.0` かつ `mask` 省略）かつ `out_fmt == top_fmt` かつ **`top` の当該タイル `(tx, ty)` の実矩形 `(tw, th)` が `base` の同タイル矩形と一致するとき**（同寸 `w_top == w_base && h_top == h_base` を含む）の `TileChoice::ShareTile`（`top` が `Tile::Zero` なら `Tile::Zero`）、③ `base`・`top` ともアルファ付き `Tile::Zero` で `out_fmt` がアルファ付きのときの `Tile::Zero`。
- **`reach_for`・`effect`・`param_change`**：
  - `composite == "over" | "atop"` は v1（§20.2）と同じ規則。`composite == "mix"` では `port == 0` が `Reach::Same`、`port == 1` が `opacity_u16 == 0` で `Reach::Empty`・それ以外は `Affine(translate(0, 0))`（`AtMost` 時は `Same`/`Global`）、`port == 2` が `opacity_u16 == 0` で `Reach::Empty`・それ以外は `Affine(translate(0, 0))`（`AtMost` 時は `Same`）。
  - `composite == "mix"` の `effect` / `param_change` における有効変化領域（`active_area`）は、`opacity_u16 == 0` なら `Area::Empty`、それ以外は **`base ∩ mask`** とする（`top` の範囲外も透明側へ変化しうるため、`top` の矩形で狭めない）。また `composite` が変化したとき、または推論出力形式 `output_format` が変化したときは `param_change` で `Area::All` を返す。

### 22.2 文書スキーマ 5 と非描画メタデータ `NodeMeta`・複合の編集操作 `SetMultiParams`（段 1）

- **スキーマ `4 → 5` と `NodeMeta`（監査 C5）**：
  - `doc::SCHEMA` を `4 → 5` へ上げ、`SCHEMA_STEPS` に `4 → 5`（形のみ移行：`meta: None`）を追加する。
  - `Node` に `#[serde(default, skip_serializing_if = "Option::is_none")] pub meta: Option<NodeMeta>` を追加する。
  - `NodeMeta`（`#[serde(rename_all = "camelCase", deny_unknown_fields)]`）：
    - `name: Option<String>`（`skip_serializing_if = "Option::is_none"`。空文字列は `None` へ正規化、最大 128 文字［Unicode スカラー値］かつ最大 512 UTF-8 バイト、制御文字 `ch.is_control()` は `IssueCode::BadGraph`［セッション `SetNodeMeta` 検証時は `IssueCode::BadParams` または `IssueCode::BadGraph`］で拒否）。
    - `locked: bool`（既定 `false`、`skip_serializing_if = "is_false"`。UI 編集保護フラグ）。
    - `role: Option<LayerRole>`（`skip_serializing_if = "Option::is_none"`、`#[serde(rename_all = "camelCase")]`。`Pixel`・`Image`・`Adjustment`・`IsolatedGroup`・`PassThroughGroup`・`ClippedBase`・`Background`・`SelectionTransform`［M24 段 4 追加］の構造ヒント。グループ開閉 `collapsed` などの一時 UI 状態はここに入れず、フロントエンドセッション状態のみで保持する）。
  - **空正規化と E34 不変性**：`name.is_none() && !locked && role.is_none()` の `NodeMeta` は常に `None` へ正規化する。これにより既存スキーマ 4 文書の正規 JSON と E34 `doc_parts` 凍結ダイジェストは 100% 不変となる。
  - **厳密な非描画契約**：
    - `Node.meta` は **`Engine::fingerprints`・`Plan`（`PlannedNode`）・`Render`・`Estimate`・`Recipe` 値計算に一切混ぜない**。
    - `Edit::SetNodeMeta { node: NodeId, meta: Option<NodeMeta> }` は対象ノードの `SNode` だけを CoW 更新し、変更がなければ `noop`、`rev`・`dirty`・Undo/Redo・下書き・保存・PSD 書き出しに反映する一方で、`Engine::compile_snapshot` は `Arc<PlannedNode>` 共有を保ち、**`Engine::delta` は厳密に `Area::Empty`（再描画 0 タイル・キャッシュヒット 100%）** を返す。
    - `Recipe::from_doc` は `Node.meta` をレシピ部品へコピーしても値の一致（E4）に影響しない（既存の非レイヤーレシピは `meta: None` で完全互換）。
- **複数ノード一括引数更新 `Edit::SetMultiParams`（監査 M1・M5）**：
  - 軸平行の拡大縮小（ブランチの `image.resize`＋合流 `layer.blend.offset` の同時変更）や通過グループの移動（子孫の複数 `layer.blend.offset`・`mask.shape` 座標の一括平行移動）を 1 プレビュー／1 Undo 単位で原子的に実行するため、`Edit::SetMultiParams { updates: Vec<NodeParamUpdate> }`（`CommitMode::{Preview, Step, Merge}` 対応、重複 `(NodeId, key)` やいずれかの検証失敗時は無汚染ロールバック、全件無変更なら `noop`）を `EditSession` に追加する。

### 22.3 文書グラフ上のレイヤー構造・`ChainTarget` チェーン編集・描画・結合／平坦化（段 2）

- **4 種のレイヤーとクリッピングの標準 DAG 形**：
  1. **画素レイヤー（空から描く）**：`image.blank(W, H, rgba8またはrgba16, [0,0,0,0]) → paint.actions → … → [任意 image.resize → 追加 paint.actions] → layer.blend(base, branch, mask?, mode, opacity, offset, "over")`（`meta.role = Some(Pixel)`）。未使用タイルは `Tile::Zero`（ヒープ 0 B）。
  2. **画像レイヤー（ライブラリのアイテム）**：`Input(id, InputRole::Fixed)`（または PSD/Aseprite 展開時の追加 `Primary` スロット）`→ [任意調整/image.resize] → layer.blend(base, branch, mask?, mode, opacity, offset, "over")`（`meta.role = Some(Image)`）。
  3. **調整レイヤー**：M21 と同じく `layer.blend(base, op_chain(base), mask?, mode, opacity, (0,0), "over")`（`meta.role = Some(Adjustment)`）。任意の合成モード・不透明度・マスク・クリッピングに対応（メインチェーン上に 1 以上の調整・効果を持つブランチを結ぶ）。
  4. **グループ**：
     - **分離グループ（Isolated、`meta.role = Some(IsolatedGroup)`）**：グループ内下地 `image.blank(W, H, rgba8またはrgba16, [0,0,0,0])`（0 B）を起点に子レイヤー列を通常のメインチェーンと同じチェーンで合成し、その出口を親のチェーンへ `layer.blend(parent_base, group_out, group_mask?, mode, opacity, offset, "over")` で合流する。グループ内子レイヤーの合成モードはグループ内部に閉じる。
     - **通過グループ（Pass-Through、`meta.role = Some(PassThroughGroup)`）**：親のチェーン `P_in` をそのまま先頭子レイヤーの `base` として通し、末尾子レイヤーの出力 `P_end` と入口 `P_in` を出口ノード `layer.blend(P_in, P_end, group_mask?, "normal", opacity, (0,0), "mix")` で合流する（`opacity == 1.0` かつ `group_mask` なしのときは出力が `P_end` と O(1) タイル共有となり実行コスト 0）。グループ内の調整レイヤー・合成モードが下の親背景へ透過的に効きつつ、グループの不透明度・マスク・表示 ON/OFF・折りたたみ・一括移動が 1 単位で完結する。
  5. **クリッピングマスクの座標系不変条件（監査 C2）**：
     - クリッピング基底 `L0` になれるのは **画素レイヤー・画像レイヤー・分離グループ** に限定する（調整レイヤー・通過グループへのクリッピング設定は `Invalid` 拒否）。
     - 基底 `L0` に 1 つ以上のクリップ子 `L1..Lk` が付くとき、`L0` のブランチ出力を直接 `atop` の `base` に渡すと `L0.offset != (0, 0)` や `L0` がキャンバスより小さい場合に `L1..Lk` の座標系がずれる。これを構造的に防ぐため、クリップ子が付いた `L0` は次の標準形へ正規化する：
       1. キャンバス寸法の疎な透明下地 `B0 = image.blank(W_canvas, H_canvas, rgba8またはrgba16, [0,0,0,0])`（外周はすべて `Tile::Zero`・ヒープ 0 B）の上へ、`L0` のブランチ出力を `layer.blend(B0, L0_branch, None, "normal", 1.0, L0.offset, "over")` で配置する。
       2. クリップ子 `L1..Lk` をすべて **キャンバス座標系** の `layer.blend(prev, Li_branch, Li_mask?, Li.mode, Li.opacity, Li.offset, "atop")` で順に重ねる（クリップ子が調整レイヤーなら `Li_branch = op(prev)` として `prev` の透明外周を `atop` が自動保持）。
       3. クリップチェーンの最終出力を親のチェーンへ `layer.blend(parent_base, clip_tail, L0.mask?, L0.mode, L0.opacity, (0, 0), "over")`（`meta.role = Some(ClippedBase)`）で合流する。
     - 最後のクリップ子が解除されたときは中間 `B0` を自動撤去して通常の単独レイヤー形へ戻す（1 回の Undo）。
- **チェーンターゲットモデル `ChainTarget` とレイヤー編集 `Step` 群（監査 M2）**：
  - M21 の `BackboneUnit`（出力 0 の親メインチェーンのみ）を一般化し、親メインチェーン（`ChainTarget::Root`）・分離／通過グループ内の子チェーン（`ChainTarget::Group(blend_id)`）・クリッピングチェーン（`ChainTarget::Clip(base_blend_id)`）のいずれも同一規則で認識・編集できる `LayerTree` / `ChainTarget` モデルを `kura-core::edit::editor::layers` に実装する。
  - 追加・削除・複製（`⌘J`）・並べ替え・階層跨ぎ D&D 移動（循環・深さ 64 段超は拒否）・グループ化（`⌘G`：複数または単一選択を分離／通過グループへ包む）・グループ解除（`⇧⌘G`）・クリッピング切替（`⌥⌘G`）・リネーム（`SetNodeMeta`）・ロック切替・可視切替・合成モード／不透明度変更・レイヤーマスク追加／削除をすべて **1 Undo 単位** の `Step` として提供する。
- **画素レイヤーへの描画ルーティングと軸平行拡大縮小（監査 M1・M5）**：
  - **描画ルーティング**：ペン・消しゴム・塗りつぶし（`Step::Paint`）は、選択中のレイヤーが画素レイヤー（非ロック）であれば、そのブランチの末尾 `paint.actions` へ追記する（選択レイヤーが調整・画像・グループ・ロック中なら操作不可または案内を返す。非レイヤー文書は M21 と同じメインチェーン末尾）。
  - 画素レイヤーに `offset = (ox, oy)` があるときは、キャンバス座標 `(x, y)` を `(x - ox, y - oy)` へ逆写像して追記する。
  - **軸平行拡大縮小（`Step::SetLayerTransform`）**：画素・画像・分離グループ（または通過グループ内子孫の移動）の移動は `layer.blend.offset` を、拡大縮小はブランチ末尾の `image.resize`（幅・高さ・補間 `nearest`/`bilinear`/`lanczos3`）＋`layer.blend.offset` を `Edit::SetMultiParams` 1 操作（ドラッグ中プレビュー → 離して 1 回の Undo）で更新する。
  - **拡大縮小後の追加ブラシ描画（監査 M1）**：画素レイヤーを `image.resize` で拡大縮小した後にペン等で描き足す場合、既設 `image.resize` の上流に逆写像するとストロークが引き伸ばされ小数座標で誤差が出るため、**`image.resize` の下流へキャンバス座標系（`offset` のみ逆写像）の新しい `paint.actions` を 1 ノード追加**する。
  - **通過グループの移動（監査 M5）**：通過グループ自体の出口は `composite = "mix"` で `offset = (0, 0)` 固定のため、通過グループを `(dx, dy)` 移動したときは、配下のすべての画素／画像／分離グループレイヤーの `offset` および図形マスク座標（`mask.shape` `rect`/`path`）を `Edit::SetMultiParams` 1 操作で一括平行移動する。
- **非破壊グループ化 vs 破壊的結合／平坦化の整理と一時固定ブロブ GC（監査 C4）**：
  - 非破壊にまとめたい用途は **グループ化（`⌘G`）** を使う。
  - **「下のレイヤーと結合」「選択レイヤーを結合」「画像を統合（平坦化）」** は、対象レイヤー部分木を現在の作業色空間・8/16 ビット深度で決定的に描画し、`png-kura-enc/1`（可逆 PNG、作業色空間 ICC 付き）へエンコードして `blobs` 台帳へセッション一時固定素材（`InputRole::Fixed`）として登録し、対象レイヤー群をその固定素材 1 枚を読む画像／画素レイヤーへ **1 Undo 単位** で置換する：
    - セッション内は **`⌘Z` 1 回で元のレイヤー群へ完全復元**できる。
    - セッション中に作成された一時固定ブロブは `State.ephemeral_fixed_blobs` で追跡し、保存されずにセッションを閉じる・下書きを破棄する・Undo で結合前に戻して Redo ブランチが切り捨てられた瞬間に、`blobs` 台帳で他から参照されていないことを検証のうえ即座に解放する（**`unreferenced == 0` を厳守**）。
    - 上書き／別名保存されたときは M20 段 7 の `item_version_inputs.blob_id` / `edit_draft_blobs` / `edit_job_blobs` が自動的に保護を引き継ぎ、将来そのバージョンが GC されれば旧固定素材も解放可能になる。
- **レイヤーサムネイル配信（`kura://`）**：
  - 右パネルの `32×24px` レイヤーサムネイル用に、既存の `edit_mask_view`（§21.5・32 MiB 予算・lock-free・`relieve` 優先解放）と同設計の **`edit_layer_thumb`＋`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`**（長辺 96px 目標の最も粗いレベル、表示範囲＋LRU、RGBA8 タイル、透明は `Tile::Zero` 404）を追加する。

### 22.4 PSD・Aseprite のレイヤー読み込みと 1 パス一括口・複数 `Primary` スロット（段 3）

- **`DecodeOptions::layer` と既存互換**：
  - `DecodeOptions` に `#[serde(default, skip_serializing_if = "Option::is_none")] pub layer: Option<LayerDecode>`（`LayerDecode { index: u32, channel: LayerChannel }`、`LayerChannel::{Color, Mask}`）を追加する。既定 `DecodeOptions::default()` の正規 JSON `{}`・`options_digest`・既存 `psd-kura-dec/1` / `aseprite-kura-dec/1` の平坦デコード出力は **1 ビットも変わらない**。
- **同一ファイル 1 パス一括口 `shapes_batch` / `decode_batch` と `file_len` 重複排除（監査 C1・C6）**：
  - 100 レイヤーの PSD を入力スロットごとに 100 回開いてパースする $O(L^2)$ I/O・解析爆発を防ぐため、`Decoder` trait と `CodecSet` に同一ファイルから複数 `DecodeOptions` を 1 パスで読み出す既定フォールバック付きメソッド **`shapes_batch` / `decode_batch`**（およびファイルパス版）を追加する。
  - **決定性契約**：`decode_batch` が返す各要素の `(Value, DecodeStamp)` は、同じ `DecodeOptions` で個別 `decode` を呼んだ結果と **1 ビット完全一致**することを適合テスト（E74）で強制する（これにより E29 の個別再構築・アンカー照合と完全整合する）。
  - **`EstimateSpec` の同一ファイル `file_len` 重複排除（監査 C6）**：複数 `InputSlot` が同一の元ファイル（`Primary` の複数レイヤー、または同じ `Fixed` ブロブの複数参照）を指すとき、`EstimateSpec` はファイル実体（ハッシュまたはパス）ごとに `file_len` を **1 回だけ**計上し、100 レイヤー PSD で見積もりが 100 倍に誤膨張して `TooLarge` 誤拒否されるのを防ぐ。
- **複数 `InputRole::Primary` スロット対応（監査 C1）**：
  - 展開済み PSD/Aseprite 文書は、アイテム自身の v0 元ファイルを異なる `DecodeOptions::layer` で指す **複数の `InputRole::Primary` 入力スロット** を持つ（同じファイルなのでコピー増や `Fixed` 複製を作らない）。
  - これに伴い、`save::check_doc`（「`Primary` が 1 つ以上、全 `Primary` がアイテムの元ファイルを指す」）・`save.rs` の `Prepared::primary_decoded`（レイヤー 0 削除で `InputId(0)` が剪定される場合に備え `InputId(0)` 固定ではなく先頭の `Primary` スロットを参照）・`revert`・`versions::check_invariants`（`role = 'primary'` が 1 件以上、同一 `blob`/元ファイル参照）・`editor/mod.rs`・`Edit::RemoveUnusedInputs`（未使用になった削除済みレイヤーの `Primary` スロットを剪定、ただし最低 1 つまたは参照中の `Primary` は保護）・`Recipe::from_doc`（複数 `Primary` または `layer` 指定付き文書はレシピ化時に適切な案内で拒否／または未到達剪定後に単一既定 `Primary` なら許可）を一貫して更新する。
- **`PsdCodec`（`psd-kura-dec/1`）のレイヤー読み拡張**：
  - 圧縮形式：既存の Raw (0)・PackBits RLE (1) に加え、Kura 自前の `codec/zlib.rs` による **ZIP without prediction (2)** と **ZIP with prediction (3)**（水平差分予測デコード、8/16 ビット対応）を実装する（PSB 64 ビット長欄も両対応）。
  - 読み取るレイヤー情報：8 ビットおよび 16 ビット（`Lr16` 追加レイヤー情報ブロック）、レイヤー外接矩形（`offset = (left, top)`、空矩形は `Tile::Zero`）、透明チャンネル `-1`、ユーザーマスク `-2`（背景色 `default_color` 0/255 とマスク矩形［PSD 仕様どおりキャンバス絶対座標。`position_relative` 連動フラグは連動状態として保持］・無効・反転を考慮してキャンバス座標へ配置）、Unicode レイヤー名 `luni`（UTF-16BE、なければ Pascal 文字列）、グループ区切り `lsct` / `lsdk`（`1`・`2`＝開始［通常は分離、`pass` モードは通過グループ］、`3`＝閉じ。PSD 逆順を正しく木構造へ復元、入れ子上限 64 段）、クリッピング（`clipping == 1` を§22.3 の座標不変条件で展開）、合成モード（PSD 4 バイトキー `norm`/`mul `/… → `layer.blend` v2 の全 20 モード）、不透明度（`opacity / 255.0`）、可視フラグ（`flags & 2`）、ICC `1039`、DPI `1005`、EXIF `1058`。
  - **未対応要素とフォールバック**：テキスト（`TySh`）・スマートオブジェクト（`SoLd`/`PlLd`）・ベクタシェイプ（`vmsk`/`vsms`）・レイヤースタイル（`lfx2`/`lrFX`）・調整レイヤーレコード等の未対応要素を検出したときは、画素キャッシュがあれば画素レイヤーとして展開しつつ構造警告一覧を返し、エディタ上部に控えめな案内バナーと **［合成済み 1 枚画像として開き直す］** ボタンを出す（既定 `DecodeOptions::default()` での 1 枚開きに切替可）。
  - **初回展開時の `dirty = false`**：未編集の PSD / 1 コマ Aseprite をレイヤー展開で開いた直後の文書は「開いた基準状態」として扱い、利用者が最初の編集を行うまで `dirty = false`（未保存マークなし・閉じる確認なし）とする。
- **`AsepriteCodec`（`aseprite-kura-dec/1`）の 1 コマレイヤー展開**：
  - **1 コマ静止画の Aseprite** をエディタで開くときのみ、各レイヤー（セル画像・セル座標 `offset`・不透明度・可視・レイヤー名・Aseprite 合成モード→対応する `layer.blend` v2 モード・グループ［ヘッダ `flags & 2` に応じて分離／通過グループ］）をメインチェーンとブランチの文書へ展開する。2 コマ以上のアニメーション Aseprite は従来どおり `Frames` モードを維持する。

### 22.5 レイヤー付き PSD 書き出し `psd-kura-enc/1`（ADR-249 (7) 承認案 E1＋E3b・段 4）

- **位置づけと役割分離（ADR-249 (7)・ADR-264）**：
  - **他アプリ連携（Pixelmator Pro・Photoshop・Affinity Photo 等）**：レイヤー付き PSD 書き出し **`psd-kura-enc/1`**（純 Rust 自作、`crates/kura-engine/src/codec/psd_write.rs`）を実装する。
  - **調整・フィルタ・M25 文字・図形・レイヤー効果の扱い（承認案 E1。§25.5）**：
    - 各レイヤーブランチ内に付いた調整・フィルタはそのレイヤー自身の画素へ適用済みで書き出し、メインチェーン上に置かれた調整レイヤー（および単独フィルタノード）は **その位置での適用後出力を画素レイヤーとして焼き込んで書き出す**（下のレイヤーとマスク・合成モード・不透明度を維持したまま、外部アプリで開いたときに 100% Kura と同じ見た目になることを最優先する）。
  - **Kura 同士の非破壊ラウンドトリップバンドル（承認案 E3b）**：
    - PSD に非破壊の調整式や Kura 固定素材を独自バイナリで無理に押し込まず、Kura 同士で調整・マスク・固定素材を丸ごと運ぶ独自束（`.kurabundle` および ADR-260 (2) の固定素材 `.kurarecipe` バンドル）は将来の専用束設計として明確に役割分離する。
- **`psd-kura-enc/1` の凍結仕様（監査 M6）**：
  - **形式**：PSD v1（幅・高さ 30,000 px まで、8 ビット RGB/Gray は通常 Layer and Mask 情報、16 ビットは Adobe 仕様に従い Layer Info 空＋`Lr16` 追加レイヤー情報ブロックへ記述）。幅・高さ 30,000 px 超や 2 GiB 超ファイルは `Unsupported`/`Limit` で安全拒否（PSB 書き出しは将来拡張）。
  - **チャンネル圧縮とトリム**：各画素・画像レイヤーは非ゼロアルファの外接矩形へ自動トリムして出力サイズを最小化し、各チャンネル（R・G・B・A・マスク `-2`）を **PackBits RLE (1)**（RLE が Raw より大きくなる行は Raw フォールバックまたは最適符号化、100% 決定的）で書き出す。
  - **メタデータ・属性の完全出力**：
    - 全 20 合成モード（PSD 4 バイトキー：`norm`・`dark`・`mul `・`idiv`・`lbrn`・`lite`・`scrn`・`div `・`lddg`・`over`・`sLit`・`hLit`・`diff`・`smud`・`fsub`・`fdiv`・`hue `・`sat `・`colr`・`lum `）および通過グループ `pass`。
    - 不透明度（`round(opacity * 255)`）、可視フラグ（`flags` bit 1）、保護ロックフラグ（`lspf`）、クリッピング（`clipping = 1`）。
    - レイヤーマスク（チャンネル `-2`、非ゼロ外接矩形トリム、`default_color = 0`、反転マスク時は `default_color = 255` 等で最小サイズ化）。
    - 日本語・Unicode レイヤー名：`luni` 追加ブロック（UTF-16BE、4 バイト境界パディング）＋Pascal フォールバック名。
    - グループ構造：PSD 仕様どおり **逆順** で `</Layer group>`（`lsct` type 3、不可視マーカー）を先頭、グループ末尾にフォルダ開始（`lsct` type 1［展開］・分離は指定モード／通過は `pass`）を配置。
    - Image Resources：作業色空間（または出力）ICC プロファイル **`1039`**、解像度 DPI **`1005`**、`hasRealMergedData = 1` を示す **`1057`**、EXIF **`1058`**。
  - **末尾の合成済み画像（Image Data）と往復精度**：Kura 自身が描いた最終合成出力を書き込む（Pixelmator Pro・Quick Look・Finder サムネイルと完全一致）。アルファを含む画像は PSD 慣例どおり **`layer_count` を負数**にし、Image Data の RGB を白マット合成＋第 4 チャンネルにアルファを格納する。`psd-kura-dec/1` で読み戻す往復では、**個別レイヤー画素・マスク・レイヤー階層および読み戻したレイヤー文書を Kura で再合成した出力が 1 ビット完全一致**し、末尾の白マット付き合成済み画像（Image Data）は **不透明画素（$a = M$）と完全透明（`[0, 0, 0, 0]`）で 1 ビット一致、半透明画素（$0 < a < M$）は白マット量子化誤差内（白背景合成 RGB で $\le 1\text{ LSB}$）** とする（白下塗り合成 $c = \operatorname{round\_div}(s \cdot a, M) + (M - a)$ は原理的に半透明で量子化損失が生じるため）。
  - **決定性（R2）**：タイムスタンプや環境依存バイトを一切書かず、同一文書・同一入力からは常に 1 バイトまで同一の PSD を出力する。
- **書き出し入口・IPC**：
  - エディタ上部の `［保存 ▾］` メニューに **`［レイヤー付きで書き出す（PSD）…］`** を追加（`edit_export_psd(session, path)` 非同期 IPC ＋ `edit_cancel_export_psd(session)` 中止対応、ネイティブ保存ダイアログ）。
  - ライブラリの `［書き出す…］` シートでも、対象アイテムの現行版がレイヤー文書を持つ場合（または文書なしのレイヤー付き PSD／1 コマ多層 Aseprite の場合）に形式「PSD（レイヤー付き）」を選べるようにする（ライブラリ書き出しジョブによる進捗・一時停止・中止対応。非レイヤーアイテムは従来どおり）。

### 22.6 画面設計とショートカット（段 5・段 6）

画面の正本は `docs/design.md` §3.1・§4・§6 および承認モック `docs/design/mockups/ImageLayers.html`（案 L4 正式採用）。

- **段 5（画面前半：左ツールレール `移動 (V)`・バウンディングボックス・画素レイヤー描画・画像レイヤー追加）**：
  - 左端ツールレール先頭に **`移動 (V)`** を追加して 10 枠構成（実高 `390px`、`minHeight: 600pt` に上下 43px 以上の余裕）とする。
  - 移動ツール時は選択レイヤーの外接矩形バウンディングボックス（`1px --accent`＋8 ハンドル＋寸法吹き出し）を描画し、ドラッグで移動（`⇧` 軸吸着・矢印 1px／`⇧` 矢印 10px）・ハンドルドラッグで軸平行拡大縮小（既定で比率ロック・`⇧` 自由・`⌥` 中心基準）・下部カプセルで `X / Y / W / H`・比率ロック・補間（自動／滑らか／最近傍）を操作する。
  - 画素レイヤーへのペン／消しゴム／塗りつぶし描画ルーティング、および「ライブラリから画像レイヤーを追加」ピッカーを接続する。
- **段 6（画面後半：右パネル `［レイヤー｜操作］`・レイヤー操作全般・PSD 書き出し・ショートカット）**：
  - 右パネル（幅 340px）上端に **`［レイヤー｜操作］`** の切替を置き、承認モック `docs/design/mockups/ImageLayers.html` で正式採用した **案 L4（右パネル左隣の幅 300px フローティング・ガラス編集パネル）** で 15〜20 レイヤー一覧とトーンカーブ／レベル補正／マスク編集を同時表示する。
  - レイヤー一覧（上＝前面、下＝背面）に階層インデント・折りたたみシェブロン・クリッピング矢印 `↳`・`32×24px` レイヤーサムネイル・`24×18px` マスクサムネイル（M21 共有）・ダブルクリック／`↩` インラインリネーム・目アイコン表示切替・上部ヘッダの合成モード 20 種（分類区切り線付き）＋不透明度スライダー・下部追加バー（画素／調整／画像／グループ）・階層跨ぎ D&D 並べ替え・右クリックメニュー（複製・グループ化／解除・クリッピング・マスク追加／削除・下のレイヤーと結合・画像を統合・ロック・削除）を備える。
  - エディタ上部の `［保存 ▾］` に `［レイヤー付きで書き出す（PSD）…］` を追加し、PSD 未対応要素バナー＋「合成済み 1 枚画像として開き直す」、レシピ保存シートでの複数 `Primary`/固定素材案内を揃える。
  - **`appMenu.ts` のネイティブメニューアクセラレータ切替と `editorKeys.ts` の `⌥⌘` 対応**：エディタ表示中はライブラリ向けの `⌘G`/`⇧⌘G`（ユニット）・`⇧⌘N`（新規フォルダ）をレイヤー操作（`⌘G` グループ化・`⇧⌘G` グループ解除・`⇧⌘N` 新規画素レイヤー・`⌘J` 複製・`⌥⌘G`［`e.code === 'KeyG'`］クリッピング切替）へ動的に切り替え、`↑`/`↓`・`⌥⌘↑`/`⌥⌘↓` を `レイヤー` タブ表示中はレイヤー一覧の上下順（上＝前面）へ連動させる。

### 22.7 性能・メモリ・ファズと受け入れテスト（段 7）

- **24MP ベンチマーク（`bench_edit::layers` 拡張）**：
  - 既存の M20 多レイヤーベンチ（`photo-layers10-top` 等）に加え、**非通常合成モード**（乗算・オーバーレイ・ソフトライト・カラー・輝度）・**クリッピングチェーン**・**分離グループ**・**通過グループ** を含む 24MP 10/20 レイヤー構成で最上段 1 操作が NFR-11（3 スレッド静穏回 p95 ≤ 25 ms）・NFR-16（1/3/16 スレッド決定性）を満たすことを実測検証する。
  - 24MP 多レイヤーの **PSD 読み込み** および **`psd-kura-enc/1` 書き出し** の `mem_smoke`（NFR-17 予算 4 GiB 内・狭予算 `Limit` 安全拒否）と処理時間を実測する。
- **構造化ファズ**：
  - `m22_args`（`layer.blend` v2 全 20 モード × 3 `composite` × 全形式 × `NodeMeta` × `SetMultiParams`）と **`psd_layers`**（破損・極端寸法・ZIP 予測・`Lr16`・深い `lsct` 入れ子・不正 `luni` を含む PSD レイヤー読み込み）を `fuzz/` へ追加し、リリース長時間ファズで異常・panic 0 件を確認する。
- **実アプリ確認**：
  - `psd-kura-enc/1` で書き出した多レイヤー PSD（画素・画像・調整焼き込み・グループ・クリッピング・マスク・日本語名・複数合成モード・Display P3 ICC）を **Pixelmator Pro / Photoshop** で利用者に開いてもらい、レイヤー構造と見た目の保持を確認して完了とする。

### 22.8 段ごとの進め方と受け入れテスト対応（E72〜E75）

| 段 | 内容 | 主な受け入れテスト・確認 |
|---|---|---|
| 段 1 | `layer.blend` v2（全 20 モード・`over`/`atop`/`mix`・`Op::migrate(1)`・v1 ゴールデン互換＋v2 ゴールデン）・スキーマ `4 → 5` 非描画 `NodeMeta`・`Edit::{SetNodeMeta, SetMultiParams}` | **E72**・E18・E31・E32・E34・既存 v1 ゴールデン 6 行不変 |
| 段 2 | レイヤー文書構造・`ChainTarget` チェーン編集・画素レイヤー描画ルーティング・軸平行拡大縮小・通過グループ一括移動・結合／平坦化一時固定ブロブ GC・レイヤーサムネイル `kura://` | **E73**・E18・E31・E32・E33・E4・`unreferenced == 0` |
| 段 3 | `DecodeOptions::layer`・`shapes_batch`/`decode_batch` 1 パス・`EstimateSpec` `file_len` 重複排除・複数 `Primary` スロット・`PsdCodec`（ZIP 2/3・`Lr16`・マスク・`luni`・`lsct`・クリッピング・未対応通知）＆ 1 コマ `AsepriteCodec` 展開 | **E74**・E29・保存／バージョンの復元／GC・異常 PSD 耐性 |
| 段 4 | レイヤー付き PSD 書き出し `psd-kura-enc/1`（8/16 ビット `Lr16`・RLE・全 20 モード＋`pass`・グループ・クリッピング・マスク・`luni`・ICC・合成画像）・調整焼き込み（案 E1）・書き出し IPC | **E75**・`psd-kura-dec/1` 往復一致・R2 決定性・24MP `mem_smoke` |
| 段 5 | 画面前半：左ツールレール 10 枠 `移動 (V)`・バウンディングボックス移動／軸平行拡大縮小・下部カプセル・画素レイヤー描画ルーティング・画像レイヤー追加 | フロントテスト・`styles.test.ts`・キーボード競合検証 |
| 段 6 | 画面後半：右パネル `［レイヤー｜操作］`（承認モックレイアウト）・レイヤー一覧／操作／D&D／結合／平坦化・PSD 書き出しメニュー・`appMenu.ts`／`editorKeys.ts` ショートカット | フロントテスト・`appMenu.test.ts`・`editorKeys.test.ts` |
| 段 7 | 24MP 非通常モード／クリッピング／グループ実測（NFR-11・16・17）・24MP PSD 書き出し `mem_smoke`・構造化ファズ `m22_args`＆`psd_layers`・実アプリ（Pixelmator Pro 等）確認・締め | NFR-11・NFR-16・NFR-17・ファズ 0 件・実アプリ確認 |

### 22.9 段ごとの実装記録

- **段 1（2026-12-21）**：
  - `layer.blend` v2（`crates/kura-engine/src/ops/layer/blend.rs`）：全 20 合成モード（整数 15 種 `Numeric::Exact`・`softLight` と HSL 4 種 `Numeric::Float`、16 ビット整数中間演算 `u64` 非オーバーフロー、`ClipColor` 2 段 `0.0/0.0 = NaN` 防止ガード、`SetSat` 固定タイブレーク $R < G < B$）および `composite: "over" | "atop" | "mix"` を実装。`Op::migrate(1)` により既存の `goldens/layer.blend/v1.jsonl`（6 行）を無変更で 1 ビット完全一致維持しつつ v1 での v2 専用引数（`composite`・非 `"normal"` `mode`）を `IssueCode::UnknownVersion` で拒否し、`goldens/layer.blend/v2.jsonl`（25 行）を新設した。`imaging/blend.rs`（`aseprite-kura-dec/1`）は分離温存。
  - `composite == "mix"` では `mode == "normal"`・`offset == (0, 0)` 外を `IssueCode::BadParams` で拒否し、`top == Tile::Zero` 非素通し短絡、端タイル実矩形一致限定の `ShareTile`、不透明同士の曖昧 `Dim::AtMost` 拒否（`BadInput`）を実装して `infer`・`apply`・`delta` の健全性を担保。
  - 文書スキーマ `4 → 5`・非描画 `NodeMeta`（`doc.rs`・`session/`・`render/incremental.rs`・`kura-core/src/edit/editor/view.rs`・`src-tauri/src/commands/edit.rs`）：`Node.meta: Option<NodeMeta>`（`name` 128 文字／512 バイト／制御文字禁止・`locked`・`role: LayerRole`）と空正規化・`Edit::SetNodeMeta`・`Edit::SetMultiParams`（原子的複数ノード×複数キー更新・順序非依存 `Merge`・`Preview`）を実装。`SNode.key` から `meta` を除外し、`SetNodeMeta` で `Plan::shares_node == true`・`Engine::delta == Area::Empty`・`render_cached` ミス 0 回・E34 既存 `doc_parts` ダイジェスト不変を保証した。`goldens-replay/replay.jsonl` へスキーマ 5 見本（13 行目）を追記。
  - フロントエンド同期：`src/ipc/bindings.ts` 再生成、`src/i18n/ja.ts` へ全 20 合成モード＋`composite` 日本語ラベルを追加、`backboneUnits.ts` で `composite !== "over"` をマスク付き調整と誤認しないよう保護。
  - 受け入れテスト：`crates/kura-engine/tests/m22_stage1.rs`（E72-1〜E72-6）、`tests/session.rs` E33 参照モデル拡張、`tests/region.rs`・`testing/{region,m20_args}.rs` の v2 対応、`opsCatalog.test.ts`・`backboneUnits.test.ts` を追加して全通過を確認。
- **段 2（2026-12-21）**：
  - レイヤー文書構造・`ChainTarget` チェーンモデル（`crates/kura-engine/src/doc.rs` `Graph::sort_dfs`、`crates/kura-core/src/edit/editor/layers/{mod,tree,ops}.rs`）：4 種レイヤー（画素・画像［`InputRole::Fixed`＋広色域自動昇格］・調整［既存単独線形操作の 1 操作昇格含む］・分離／通過グループ）およびクリッピング座標不変条件（疎なキャンバス `B0`＋`L0_place(..., offset, "over")`＋キャンバス座標 `atop` 子チェーン・最後の子解除／削除時の自動解体）を `LayerTree`（`ImageViewInfo.layers`）として統一解析し、`ChainTarget::{Root, Group, Clip}` の全 19 種の 1 回の Undo `Step`（追加・削除・複製 0 B 共有・階層跨ぎ移動［循環・深さ 65 拒否］・グループ化／解除・クリッピング・`SetNodeMeta` 0 タイル再描画・可視・合成モード［通過⇔分離 1 操作変換］・マスク追加／削除・軸平行拡大縮小／通過グループ一括移動）を実装。
  - 画素レイヤー描画ルーティング（`Step::Paint { target_layer: Some(id) }`）：累積 `offset` 逆写像・ロック／非画素拒否・`image.resize` 後の下流 `paint.actions` 挿入（監査 M1）・既存 `target_layer: None` メインチェーン互換を維持。`selection.rs` の下流恒等検証をグループ／クリップ階層へ拡張し、グループ・クリップ内マスクへの `PaintNodeMask`・`LoadFromNode`・`mask_view` 透過対応（オフセット付き分離グループ内は安全拒否）とロック保護を整備。
  - 結合（`MergeDown`・`MergeLayers`）・平坦化（`FlattenLayers`）と一時固定ブロブ厳密 GC（`layers/merge.rs`・`autosave.rs` `request_immediate`）：作業色空間 ICC 付与＋正規化メタデータで `png-kura-enc/1` 可逆 PNG 化・`png-rs-dec/2` 再読み込みにより 8/16bit・Display P3・E4 で 1 ビット完全一致を保証。結合直後の即時下書き反映、Redo ブランチの切り捨て時の即時プール／DB 解放、Undo→Redo／SaveAs 後編集時の決定的再登録、`Editor::shutdown` での `autosave.close()` 後解放により全経路で `unreferenced == 0` を厳守。
  - レイヤーサムネイル配信（`layers/thumb.rs`・`tile::serve_layer`・`serve::Route::EditLayer`・`protocol.rs`・`commands/edit.rs` `edit_layer_thumb`・`src/ipc/{bindings,edit,media}.ts`）：長辺 96 px 目標の最も粗いレベル（`SeamLastGuard` 保護）、最大 64 件・32 MiB 予算 LRU、`relieve()` 優先解放、lock-free 生 RGBA8 配信（透明 `Tile::Zero` は 404、不透明黒 `Rgb*`/`Gray*` の `Tile::Zero` は `[0, 0, 0, 255]` 200）。
  - 受け入れテスト：`crates/kura-engine/tests/m22_stage2.rs`（E73・E18・E31・E32・E4）、`crates/kura-core/src/edit/editor/layer_tests.rs`（14 本・全経路 `assert_consistent`）、`serve.rs`・`protocol.rs`・`commands/edit.rs`・`src/ipc/media.test.ts` を追加して全通過を確認。
- **段 3（2026-12-21）**：
  - `DecodeOptions::layer`・1 パス一括口・`file_len` 重複排除（`doc.rs`・`codec/mod.rs`・`render/{mod,incremental,preview,estimate}.rs`）：`DecodeOptions::layer: Option<LayerDecode>`（`LayerDecode { index, channel: LayerChannel::{Color, Mask} }`）を追加しつつ、`DecodeOptions::default()` の正規 JSON `{}`・`options_digest`・既存平坦デコードの 1 ビット後方互換を維持。`Decoder`／`CodecSet` へ `supports_layer_decode`・`shapes_batch`・`decode_batch`（およびファイルパス版・指定デコーダ版）を追加し、個別 `shape`/`decode` との 1 ビット一致を保証。`EstimateSpec` へ物理ファイル単位の `file_groups`（`input_file_group`）を追加して同一ファイルの `file_len` 重複計上を排除（監査 C6）。
  - 複数 `InputRole::Primary` スロット対応（`doc.rs` `retain_used_inputs`・`session/edit.rs`・`recipe/{mod,bind}.rs`・`kura-core/src/edit/{save.rs,save/read.rs,save/revert.rs,versions.rs}`・`editor/{mod.rs,source.rs,layers/tree.rs,layers/ops.rs,histogram.rs}`）：未使用の削除済みレイヤー `Primary` スロットを最低 1 件保護しつつ剪定する `retain_used_inputs`、先頭 `Primary` 参照への移行、同一ファイル 1 パス一括読込（`source::read_batch`・`read_multi_inputs` の `Any`／`Recorded` 両経路＋E29 個別 `value_digest` 検証）、`versions::check_invariants` の複数 `primary` 行整合、`Recipe::from_doc` の複数 `Primary`/`layer` 指定拒否と全層削除後の既定 `InputId(0)` 正規化を実装。
  - `PsdCodec`（`codec/psd.rs`・`codec/psd_layers.rs`）と 1 コマ `AsepriteCodec`（`codec/aseprite.rs`）：PSD/PSB 64 ビット・Raw(0)/PackBits(1)/ZIP(2)/ZIP+予測(3)（8bit バイト差分・16bit BE `u16` サンプル差分）・`Lr16`/`Layr` 16 ビット・外接矩形 `offset`（空矩形は `Tile::Zero`）・透明 `-1`・ユーザーマスク `-2`（キャンバス絶対座標・`default_color`・無効／反転・疎な `Tile::Zero`）・`luni`/Pascal 名称の `NodeMeta` サニタイズ・`lspf` ロック・`lsct`/`lsdk` 非再帰スタック木復元（上限 64 段）・全 20 合成モード＋`pass`・未対応要素構造警告を実装。Aseprite は 1 コマ静止画のみ層・グループ（`flags & 2`・`mul_un8`・19 モード・セル座標・z-index・`Indexed8` 透明整合）を 1 パス展開し、2 コマ以上は従来 `Frames` を維持。
  - エディタ初回展開・0 入力メインチェーン起点・平坦比較・IPC 同期（`render/mod.rs` `Plan::spine_space_chain`・`doc.rs` `backbone_chain_refs`・`editor/layers/import.rs`・`editor/{mod.rs,image_tools.rs,selection.rs,layers/ops.rs,source.rs}`・`src-tauri/src/commands/edit.rs`・`src/ipc/{bindings,edit}.ts`・`src/features/editor/backboneUnits.ts`）：未編集 PSD / 1 コマ Aseprite を §22.3 標準形 DAG（`image.blank` 基底・`ClippedBase` `B0`＋`L0_place`＋`atop`・`Primary(Mask) -> mask.refine(0,0,false)`・空画素レイヤー→`Pixel` `image.blank`・作業色空間自動選定）へ初回 `dirty = false` で展開し、`unfold_initial_layers`・`source::read_batch`・`AsepriteCodec::shape_work_bytes` すべてで `MemoryBudget` 確保を実施。0 入力 `image.blank` 起点のメインチェーン連鎖（`Plan::spine_space_chain`・`doc::backbone_chain_refs`・`backboneUnits.ts`）と展開文書用オンデマンド平坦比較（`ImageCompare::Original`・`primary_pool` 共有キャッシュ・`spine_space_chain` 写像）を整備し、`State.primary_pool` でレイヤー 0 削除後の Undo 即時復活を支える。`OpenRequest.flatten_layers` / `edit_open(..., flattenLayers?)` による合成済み 1 枚画像開き直しと `EditOpenedDto.{layersUnfolded, layerImportWarnings}` を接続。
  - 受け入れテスト：`crates/kura-engine/tests/m22_stage3.rs`（E74-1〜E74-8：PSD 8/16bit ZIP 2/3・PSB・`Lr16`・36B `-2`/`-3` マスク＆`-3` なし 38B 全 4 パラメータ・`lsct`／`luni` エッジケース・グループ・クリップ・未対応警告・1 パス一致・`file_len` 重複排除・1 コマ Aseprite 一致・`Indexed8` 背景／`z_index`／非圧縮セル境界保護・異常 PSD ChaCha8 256+ ケース耐性・1 ビット後方互換）、`crates/kura-core/src/edit/editor/layer_io_tests.rs`（8 本：全ライフサイクル＋レイヤー 0 削除／Undo／下書き／保存／平坦化／別名／GC／バージョンの復元／`assert_consistent`、警告＆平坦開き直し、1 コマ vs 2 コマ Aseprite、E29 複数 `Primary` `Platform` アンカー作成・0 回再構築・破損フォールバック・改変拒否、`Recipe::from_doc`、展開 PSD／1 コマ Aseprite のメインチェーン操作・描画・マスク編集・選択適用・プリセット・`compare_view(Original)` 回帰、`PrimaryMask` 番兵衝突防止＆削除後 `ApplySelectionAdjust` 代表 1 件返却／1 操作 `UnifiedUndo`、`compare_view(Original)` 予算 `settle` 失敗時のロールバック）、`src/features/editor/backboneUnits.test.ts` を追加して全通過を確認。
- **段 4（2026-12-21）**：
  - 純 Rust レイヤー付き PSD エンコーダ `psd-kura-enc/1`（`crates/kura-engine/src/codec/psd_write.rs`・`codec/mod.rs`・`codec/psd.rs`）：PSD v1（`1..=30,000` px・レコード上限 `32,767`・ファイル上限 2 GiB、`CodecSet::encoders` には登録せず通常保存 `⌘S` と分離）を実装。8 ビットは通常 `Layer Info`、16 ビットは Adobe 仕様どおり外側 `Layer Info` 長 `0`＋Global Additional Layer Info `Lr16` へ書き出し、アルファ付き合成画像では `layer_count < 0`＋`Mtrn`（8bit）／`Mt16`（16bit）を併記して `psd-kura-dec/1` の 100% 透過認識を保証。`Tile::Zero` の O(1) 外接矩形トリム（不透明 `Rgb*`/`Gray*` の黒保持）、最適貪欲 PackBits RLE（30,000 px 16bit でも行バイト数 $\le 60,469 \le u16::MAX$ 保証）、全 20 合成モード＋通過 `pass`、不透明度、`lspf` 保護、`clipping = 1`、ユーザーマスク `-2`（`default_color` 0/255 自動選択・一様 2 バイト空矩形・無効／反転フラグ）、`luni` UTF-16BE（4 バイト境界揃え）＋Pascal 名、逆順 `lsct` グループ（上限 64 段）、Resources `1005`（DPI 既定 72）・`1039`（ICC）・`1057`（`hasRealMergedData = 1`）・`1058`（EXIF）、末尾の行単位ストリーミング白マット合成済み画像、および 1 層ずつ圧縮して非圧縮 `Raster` を即解放する増分 `PsdEncoder` API を実装し R2 決定性（1 バイト一致）を満たした。
  - `kura-core` 書き出しパイプライン・IPC・ライブラリ書き出し（`crates/kura-core/src/edit/{export_psd.rs,save.rs,editor/mod.rs,editor/layers/{mod,tree,import}.rs}`・`export/{mod,job,dragout}.rs`・`src-tauri/src/{commands/{edit,export}.rs,lib.rs}`・`src/ipc/{bindings,edit,export}.ts`）：
    - 承認案 E1 の調整レイヤー／単独操作焼き込み、親メインチェーンおよびグループ／クリッピング配下（明示スタック走査）の幾何変換・`mask.erase`・`mask.fill(Replace)`・`color.convert`・入出力アルファ付き単独操作のバリア統合（非表示または非表示グループ配下の非視覚単独操作はスキップ）、`image.blank` 起点展開文書の先頭 `Primary` メタデータ＆作業色空間 `standard_icc` 補完、`.kuralib`（壊れたシンボリックリンク先含む）外パス検証、一時ファイル `.part`＋`sync_all`＋原子的リネーム（失敗・中止時は `TempFileGuard` で即削除）を実装。
    - `MemoryBudget` 確保：ライブラリ書き出しは 0 ノード入力デコード専用見積もりと書き出し本体見積もりの最大値から単一リースを 0 バイト保持状態で 1 回協調確保（二重計上なし・並行 Bulk 待機対応）、エディタ書き出し（`Class::Interactive`）は `CacheLease::shrink_to_used` で追い出し可能キャッシュ＋空上限分を事前返却して終了後に `settle` 復帰する仕組みを実装。
    - エディタ IPC `edit_export_psd(session, path)`・`edit_cancel_export_psd(session) → bool`（`EditPsdExportedDto.layerCount` はグループ区切りを含む PSD レイヤーレコード数）と、ライブラリ書き出し（`ExportHandler`・`dragout` の `FormatTarget::To("psd")`、文書なし［未編集／バージョン 0 戻し］PSD・1 コマ Aseprite 展開、および DB ロック解放後・Aseprite 128B ヘッダ軽量確認・予算管理下で検査する省略可能引数 `export_formats(entries?)`）を接続し、既存 `export_formats()` 呼び出しと完全互換を維持した。
  - 受け入れテスト・24MP `mem_smoke` 実測（`crates/kura-engine/tests/m22_stage4.rs`・`crates/kura-core/src/edit/export_psd_tests.rs`・`crates/kura-devtools/src/mem_smoke.rs`）：
    - E75 エンジン 3 本（8bit 全 20 モード・グループ・クリッピング・マスク・トリム・Unicode・メタデータ往復 1 ビット一致、16bit `Lr16`/`Mt16` RGBA/RGB/Grayscale 往復 1 ビット一致、R2 決定性・上限・中止・`CodecSet` 分離）、`kura-core` 結合 9 本（エディタ E1 調整焼き込み＋Display P3＋固定素材＋グループ＋クリッピング＋マスク往復・`edit_cancel_export_psd`・`.kuralib`/リンク拒否・展開 PSD／1 コマ Aseprite 往復・幾何バリア統合・ライブラリ `export_formats(entries?)`＋`ExportHandler` 一括 PSD 書き出し・並行 Bulk 協調待機・狭予算キャッシュ解放・グループ内単独バリア・バージョン 0 戻し 1 コマ Aseprite ＆ 2 コマ 128B 判定・`MergeDown`＋Undo/Redo＋移動分離グループ＋非表示＋同時 `Busy` 復帰）、`mem_smoke` 常時スモークおよび 24MP リリース実測を通過。
    - **24MP 11 層（背景 1＋疎画素 5［非通常モード含む］＋マスク付き調整 5）PSD 書き出し `mem_smoke`**（Apple M4 Max・リリース・`MallocSpaceEfficient=1`・3 スレッド）：4 GiB 予算で **通しピーク 471.6 MiB**（基準 2.3 MiB・出力 PSD 455.7 MiB・5.69 秒、予算比 11.5%）、128 MiB 狭予算で `EngineError::Limit` 即時安全拒否（ピーク 139.2 MiB・0.00 秒・一時ファイル残存 0 件）を確認。
- **段 5（2026-12-21）**：
  - **左端縦ガラスツールレール 10 枠化と `移動 (V)`**（`src/components/icons/MoveIcon.tsx`・`src/features/editor/image/{toolStore.ts,ImageToolRail.tsx,imageKeys.ts}`・`src/features/editor/Editor.module.css`・`src/i18n/ja.ts`）：`EditorTool` 先頭へ `'move'` を追加して 10 枠＋区切り線 2 本（実高 `390px`）とし、`V` キー切替・複数フレーム画像での無効化と自動復帰・変形／ブラシ／選択ドラッグ中の `Space` 一時手のひら抑止・`transformAspectLock`（既定 ON）および `transformInterpolation`（既定 `'auto'`）の永続化を実装した。
  - **選択レイヤー状態管理と画素レイヤー描画ルーティング**（`src/features/editor/editorStore.ts`・`src/features/editor/image/{layerTransform.ts,imageStore.ts,stroke.ts,canvasController.ts,drawScene.ts}`）：`EditorView.layers` と `selectedLayerId`（`created` 優先選択→既存維持→最前面フォールバック、close/reopen リセット、段 6 向け公開 `selectLayer`）を実装。非レイヤー文書は `targetLayer` 省略および従来 `erase`/`replace` 仮描画を 100% 維持しつつ、レイヤー文書では画素レイヤー以外・ロック（自身／祖先）・非表示（自身／祖先）・下流幾何操作・`ChainTarget::Group` 祖先 `IsolatedGroup` リサイズ済みを Rust `paint_on_layer` と 1:1 の規則で検証して拒否通知（`ChainTarget::Clip` クリップ子の基底 `IsolatedGroup` オフセット／リサイズ非誤適用を厳守）し、有効な画素レイヤーでは仮描画をレイヤー矩形∩キャンバスへクリップかつ消しゴム仮描画に背景を貫通させない `eraseGuide`（`source-over` 半透明白ガイド）を用いて `Step::Paint { actions, targetLayer }` を送信する。
  - **キャンバス変形オーバーレイと下部カプセル**（`src/features/editor/image/{TransformOverlay.tsx,EditorCanvas.tsx,ToolSettings.tsx}`）：`shownTool === 'move'` 時（一時手のひら・比較ホールド・複数フレーム・切り抜き・WB スポイト・マスクブラシ編集中は非表示）に `1px solid var(--accent)` 枠＋8 ハンドル＋座標／寸法吹き出しを描画。非ドラッグ時は `.transformLayer` を `pointer-events: none` として枠外パン／ホバー／座標表示を透過し、枠内ホバー時も `setEditorPointer` を更新する。移動ドラッグの整数スナップ・`⇧` 軸吸着・単一スロット最新合流 `SetLayerTransform(preview)`・`pointerup` 1 操作確定（応答到着までは `pendingTransformRect` でスナップバック防止、連続入力や通過グループ連続送信でも二重 `delta` や巻き戻りを起こさない）・`(0,0)` 非コミット・`Escape`/`pointercancel`/アンマウント時の `cancelPreview` 保護、8 ハンドル拡大縮小（比率ロック既定 ON・`⇧` 一時反転・`⌥` 中心基準・`1..=30000` クランプ）、`PassThroughGroup` の合併矩形移動専用（非表示時は配下移動可能子孫の合併矩形へフォールバック・8 ハンドル非表示・`delta` 送信）、キャンバス側矢印 `1px`／`⇧ 10px` 微調整（`merge`＋ツール切替時 `seal`・右パネルフォーカス非発火）、下部カプセル `X / Y / W / H`（`1280pt` 窓でも選択範囲 2 段共存で収まる省スペース数値欄・比率ロック連動）・補間 `Segmented`（`resizeNode` 付き時は即 1 操作更新）を既存 CSS トークンのみで実装した。
  - **ライブラリからの画像レイヤー追加ピッカー**（`src/features/editor/image/AddImageLayerSheet.tsx`・`src/features/editor/{EditorSheets.tsx,editorStore.ts}`・`src/ipc/items.ts`）：公開 `openAddImageLayerPicker(options?)` を `EditorSheet` 排他（閉じる／背後キー遮断・`Escape` 閉鎖）へ統合し、SQL フィルタ `type:image`（入力あり時は OR 優先順位崩れを防ぐ `type:image (...)`）で画像のみを 1 回 `getItems`（初期 120 件＋残件「さらに読み込む」ページネーション・同期連打ガード＋ID 重複排除）で取得・検索表示。生 `invoke('items_query_ids')` のプレーン `{ code, message }` reject も `queryIds` で `IpcError` へ統一変換し、`AddImageLayerSheet` でも安全にメッセージ抽出する。`aria-activedescendant`・単一タブストップ・フォーカス追従／`scrollIntoView`・ダブルクリック／`Enter`／`［追加］` で `Step::AddImageLayer` を二重送信防止付きで実行し新規レイヤーを自動選択する。
  - **受け入れ検証**（`src/features/editor/image/{ImageMoveAndLayersStage5.test.tsx,ImageSelection.test.tsx,toolStore.test.ts}`・`src/ipc/items.test.ts`・`src/styles/styles.test.ts`）：新規 20 テスト（`type:image` フィルタ＋ページネーション＋同期連打ガード、生 `{ code, message }` reject の日本語表示と復帰、`eraseGuide` 仮描画＋レイヤー矩形クリップ、`pendingTransformRect` 連続入力／通過グループ二重 `delta` 防止／スナップバック防止、`Space` ドラッグ中ガード、枠内ホバー座標、非表示通過グループフォールバックを含む）と `items.test.ts` `queryIds` `IpcError` 変換テストおよびフロント全テスト・`typecheck`・`lint`・`format:check`・トークン一致・エンジン規約チェックを通過した。
- **段 6（2026-12-21）**：
  - **右パネル `［レイヤー｜操作］` 切替と案 L4 フローティング・ガラス編集パネル**（`src/features/editor/{Editor.tsx,editorKinds.ts,OpsPanel.tsx,backboneUnits.ts}`・`src/features/editor/image/{ImageParts.tsx,ImageFloatingEditor.tsx,ImageMaskPane.tsx,imageStore.ts,imageKind.ts,widgets/ImageOpBody.tsx}`・`src/features/editor/Editor.module.css`）：1 枚画像エディタの右パネル上部へ共有出力ヒストグラム＋WAI-ARIA `［レイヤー｜操作］` 2 タブ（レイヤー数／操作数バッジ付き、PSD／Aseprite 展開またはレイヤー文書で自動的に `layers` タブ起動、複数フレーム時は非表示）を実装。`backboneUnits.ts` でマスクなし 2 入力調整レイヤー（`layer.blend(prev, op_node(prev))`・任意合成モード）も集約認識して `［操作］` タブでの直接編集と `SaveRecipeSheet` 既定チェック ON に対応した。調整レイヤー選択／再クリック／新規追加またはマスク選択時は承認モック `ImageLayers.html` 案 L4 の幅 `300px`（`--w-inspector`）フローティング・ガラス編集パネル（`[data-editor-floating]`）を右パネル左隣へドッキング表示し、M19 専用 6 部品＋汎用 `ParamField` と `ImageMaskPane`（`unit`／`layer` 共用、自身・親グループロック時の `<fieldset disabled inert>`＋「ロック中」バッジ分離保護、マスク削除／`⌘Z` 時の `nodeStillHasMask` によるブラシ編集・オーバーレイ即時解除）を WAI-ARIA `［調整｜マスク］` タブで切替可能とした。`×`／`Escape`／`⌘I`／`ops` タブ／対象レイヤー削除で自動閉鎖し、開中はキャンバス上部バナー枠（`.stageBannerStack`）へ `data-floating-open="true"` を付与して衝突を防止。
  - **レイヤー一覧パネル・サムネイル配信・合成バー・階層跨ぎ D&D**（`src/features/editor/image/{layerTree.ts,LayerThumbnail.tsx,ImageLayersPanel.tsx}`・`src/components/icons/{EyeIcon,EyeOffIcon,LockIcon,UnlockIcon,ClipArrowIcon,SlidersIcon}.tsx`）：上部合成バー（全 20 合成モード 6 グループ＋グループ選択時のみ `通過`・クリップ／マスク／ロック／`…`・単一スロット `preview` 合流＆チケット楽観保持＆レイヤー切替時安全キャンセル／`seal` 対応不透明度スライダー＋`0–100%` 数値欄）、中央単一スクロールの上＝前面／下＝背面ツリー（最大 4 並列キュー・64 件 LRU・rev 検証・404 非汚染市松模様・同一ノード `Superseded` 時の前フレーム保持・Display P3 対応の `LayerThumbnail`、`24×18px` `MaskThumbnail`、グループ折りたたみ、`↳` クリップ表示、IME ガード＋無変更 no-op 付きインラインリネーム、`⌘`/`⇧` 複数選択、Rust 規則 1:1 の操作可否ガード［非調整 `standalone`・親グループロック Unclip 拒否含む］と循環／深さ 64 ブロック・`ClippedBase` 上半分 `Clip(base) at=0`・最上位クリップ子限定フォールバック付きポインタ縦ドラッグ `MoveLayer`、全操作コンテキストメニュー）、下部固定 4 列 `.layerAddBar`（`［+ 画素］［+ 調整 ▾］`［縦 roving `tabIndex`＋矢印キー・選択範囲あり時マスク添付既定 ON］`［+ 画像…］［+ グループ］`）＋`<FormatOutputRow />` を既存 CSS トークンのみで実装した。
  - **PSD 書き出し UI・未対応要素バナー・レシピ保存案内**（`src/features/editor/{editorStore.ts,editorSave.ts,EditorSheets.tsx,image/EditorCanvas.tsx}`・`src/features/export/ExportSheet.tsx`・`src/features/recipes/SaveRecipeSheet.tsx`・`src/ipc/dialogs.ts`・`src/i18n/ja.ts`）：エディタ `［保存 ▾］` へ `［レイヤー付きで書き出す（PSD）…］`（30,000 px 超無効・実行中バナー＋`［中止］` `cancelExportEditPsd`・完了時 Finder 表示通知）を追加し、`imageKind.ts` から `editorSave.ts` への依存を持たない薄い `psdExportState` 境界を維持。ライブラリ `ExportSheet` で `exportFormats(entries)` を呼び、PSD 対応時のみ「PSD（レイヤー付き）にする」を表示し、対象外アイテムで記憶 `'psd'` が残っていれば `{ type: 'original' }` へ自動フォールバック。PSD 未対応要素バナー（詳細展開・閉じる・ワンクリック `［合成済み 1 枚画像として開き直す］`［クリーン時即 `flattenLayers: true`、未保存時は確認シート `reopenFlattened` で世代ガード付き下書き破棄後再オープン］）と `SaveRecipeSheet` のレイヤー展開／固定素材レイヤー案内および固定素材既定チェックオフを実装した。
  - **ネイティブメニュー動的切替とキーボードショートカット**（`src/app/appMenu.ts`・`src/features/editor/{editorKeys.ts,image/imageKeys.ts}`）：1 枚画像エディタ開完了後（`phase === 'open'`）のみ `newFolderAttached` 実装着管理でファイルメニューから `新しいフォルダ (⇧⌘N)` を `remove`／閉じ時に `insert(..., 1)` で出し入れしつつ項目メニューを「レイヤー」メニュー（`⇧⌘N`・`⌘J`・`⌘G`・`⇧⌘G`・`⌥⌘G`）へ切り替えてアクセラレータ重複ゼロを保証。`editorKeys.ts` の `⌥⌘` 透過と `imageKeys.ts` の `e.code` ベース 5 ショートカット（macOS `⌥⌘G` 化け文字対応・複数フレーム時非漏洩）、`[data-editor-floating]` を含むパネルフォーカス判定（`⌫`・矢印キーのキャンバス誤爆防止）、レイヤータブ表示中の表示順 `↑`/`↓`・`⌥⌘↑`/`⌥⌘↓`・`⌫`、および `Escape` 連鎖への案 L4 フローティング編集パネル組み込みを実装した。
  - **受け入れ検証**（`src/features/editor/image/ImageLayersPanel.test.tsx` 20 本、`src/features/editor/backboneUnits.test.ts` +1 本、`src/app/appMenu.test.ts` +2 本、`src/features/editor/editorKeys.test.ts` +2 本、`src/features/export/ExportSheet.test.tsx` +2 本、`src/features/editor/image/ImageMaskPanel.test.tsx` tabpanel 整合）：全フロント 180 テストファイル（3,678 テスト）・`typecheck`・`lint`・`format:check`・トークン一致・Rust／エンジン規約チェックを通過した。
- **段 7（2026-12-21）**：
  - **24MP 多レイヤー実測（`crates/kura-devtools/src/bench_edit/layers.rs`、NFR-11・NFR-16）**：既存の M20 4 ケース＋保存 3 件を維持したまま、M22 新機能 6 ケース（`photo-layers10-blend-int-top`［非通常整数 10 層＋全面 `overlay`］・`photo-layers10-blend-hsl-top`［非通常浮動小数／HSL 10 層＋全面 `color`］・`photo-layers10-clip-top`［§22.3 `ClippedBase` 疎 `B0`＋`L0_place`＋`atop` 子 `softLight`］・`photo-layers10-group-iso`［分離グループ＋マスク面積 36%＋`hardLight` 内子 `luminosity`］・`photo-layers10-group-pass-move`［通過グループ `composite = "mix"`＋マスク面積 49% の `Edit::SetMultiParams` 一括移動］・`photo-layers20-m22-top`［20 層全混載最上段 `softLight` `offset` 移動］）を追加（`offset` はレベル 2 でも編集操作ごとに変化する 4 px 刻み、単体テストで初期値＋全スイープ編集操作の出力画像ダイジェスト全件一意［空振り 0 件］・`misses >= 1`・下層ピン保持を常時検証）。Apple M4 Max・リリース・`MallocSpaceEfficient=1`・3 スレッド静穏回 3 回（ロードアベレージ `3.83〜6.31`、Busy 0 件）で M22 全 6 件が **p95 1.05〜11.21 ms**（M20 既存判定 3 件も `2.14〜2.79 ms` で退行 0 件）と NFR-11（25 ms）を余裕で達成し、NFR-16（11 ケース × 3 回＝**33 / 33**、1・3・16 スレッド）も全一致した。
  - **24MP 多レイヤー PSD 書き出し＆展開読込 `mem_smoke`（`crates/kura-devtools/src/mem_smoke.rs`・`kura-core/src/edit/editor/layers/{import,mod}.rs`、NFR-17）**：`unfold_initial_layers` を公開し、24MP 11 層 PSD 書き出し（`psd_export_24mp_multilayer_stays_within_budget`：4 GiB 予算通し **471.6 MiB**・出力 455.7 MiB・5.89 秒、狭予算 128 MiB `Limit` 安全拒否）に加え、24MP 11 層 PSD 展開読込＋1 パス `shapes_path_batch`/`decode_path_batch`＋`EstimateSpec` `file_groups` 重複排除＋全層描画（`psd_read_24mp_multilayer_stays_within_budget`＋常時スモーク `psd_read_small_smoke`）を追加・実測した。通し **765.1 MiB** ≪ 見積 **1,925.4 MiB**（読込 `1,719.4 MiB` vs 非重複排除 `7,280.9 MiB`）・1.28 秒、狭予算 128 MiB で `EngineError::Limit` 即時安全拒否（ピーク 0.4 MiB）を確認。
  - **構造化ファズ `m22_args`＆`psd_layers`・スキーマ 5 種拡充・長時間実行**（`crates/kura-engine/src/testing/{m22_args,psd_layers_fuzz}.rs`・`testing.rs`・`tests/fuzz_smoke.rs`・`fuzz/{Cargo.toml,README.md,fuzz_targets/{m22_args,psd_layers}.rs}`）：`layer.blend` v2 全 20 モード × 3 `composite` × 全 9 形式 × `260×260` 複数タイル角 × `AtMost` 曖昧拒否、`Op::migrate(1)`、スキーマ 5 `NodeMeta`（構造化 JSON 検証）、`Edit::SetMultiParams`、および PSD v1 / PSB v2・圧縮 0/1/2/3・16bit `Lr16`・20/28/36/38B マスク `-2`/`-3`・66 段 `lsct` 拒否・不正 `luni`・1 パス一致・`psd-kura-enc/1` R2 決定性＆空グループ／2 段ネスト／グループ内クリッピング含む往復（明示スタック走査）を検証する 2 ターゲットを新設し、`document`/`doc_parts`/`recipe` へスキーマ 5 種を追加、`fuzz/` nightly コンパイルも確認した。リリース長時間ファズ 5 対象（`m22_args` 60 秒 1,539,932 回・`psd_layers` 60 秒 1,551,653 回・`document` 30 秒 2,428,093 回・`doc_parts` 30 秒 7,268,106 回・`recipe` 30 秒 2,686,285 回、計 **15,474,069 回**）で crash・oom・timeout・panic 0 件を確認。
  - **実アプリ確認用サンプル PSD 出力と締めドキュメント**：`generate_m22_verify_sample` により全要素入りの 1200×800 Display P3 PSD（`notes.local/m22-verify-sample/kura-m22-layers-sample.psd`、15 レイヤーレコード・警告 0 件、git 管理外・`generate_m22_verify_sample` で再生成可）と参照 PNG を出力し、`psd-kura-dec/1` 読み戻し再合成の全画素 1 ビット完全一致および ICC `1039`/DPI `144` 保持を確認したうえで、2026-12-21 に利用者が Pixelmator で表示内容・PSD の内容（レイヤー構造）とも問題ないことを実機確認した。`docs/{architecture,editing,requirements,decisions,roadmap}.md`（ADR-265）および `README.md` を同期した。
