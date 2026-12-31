> [← docs/editing.md（編集エンジン仕様・目次）](../editing.md)

## 19. 画像の調整と効果（M19 の計画）

M19（画像の調整と効果）で作るものの仕様（2026-12-18 の計画。ADR-249・ADR-251）。画面は docs/design.md §3.1（段 7 で書く）。段ごとに実装し、段の中で決めること（§19.9）と実測をこの節に書き足す。M19 は今の線形の操作のチェーンのまま作る（分岐・マスクは M20・M21）。計画と各段は「実装 → /verify → 別のセッションのレビュー → 修正 → コミット」で進める（ADR-251 (9)）。計画の最初のバージョン（1e7ab15）は別のセッションのレビューで 35 の指摘を受け、このバージョンで直した（ADR-251 (10)）。

- **ねらい**：写真の基本の補正（露出・トーン・レベル・カーブ・色）と、よく使う効果（ぼかし・シャープ・ビネット・ノイズ）と、傾きの補正を、決定性とバージョンの規約（§8）の上で作り、エディタと一括加工で同じ値にする。式は Photoshop・Pixelmator・Lightroom の慣例に近い形を選ぶが、それらの値の再現は目標にしない。
- **対象外（M19）**：局所のトーン（場所ごとに変わるハイライト・シャドウ）／選択範囲・マスクに限った調整（M21）／色の変換・作業の色空間（M20）／LUT ファイル（.cube）の読み込み／RAW の現像・HDR（ADR-249 (5)）／フレームの列の任意の角度の回転と自動の操作／トリムしたフレームの列（今の持ち上げはキャンバスいっぱいのフレームの列だけ。§7.1）。
- **後の候補**：局所のトーン（ガイデッドフィルタなど）、輝度だけに適用するトーン（今は R・G・B に同じ曲線）、白黒の 6 色の重み（Photoshop の白黒の調整）、ノイズの除去・明瞭度・かすみの除去、.cube の LUT、トリムしたフレームの列への持ち上げ、フレームごとに変わるノイズ。

### 19.1 共通の規約

- **操作の分け方**：調整ごとに 1 つの操作（ADR-251 (2)）。ID は調整が `adjust.*`、効果が `filter.*`、回転は `image.rotate`。どれも v1。
- **画素の形式**（`value::PixelFormat` の 9 つ。§5.2 の一覧は段 1 で 9 つに修正した）：Gray8・GrayA8・Rgb8・Rgba8・Gray16・GrayA16・Rgb16・Rgba16・Indexed8。
  - **グレーを RGB に広げる**（ADR-251 (6)）：Gray8 → Rgb8、GrayA8 → Rgba8、Gray16 → Rgb16、GrayA16 → Rgba16（値は R = G = B。大きさは 3 倍か 2 倍）。
  - **アルファを足す**：`imaging::pixels::with_alpha`（Gray8 → GrayA8、Rgb8 → Rgba8、Gray16 → GrayA16、Rgb16 → Rgba16）。
- **グレーの入力をどうするか**（推論で引数から決まる。段 1 から）：
  - グレーのまま：露出・トーン・反転・ポスタリゼーション・しきい値・自然な彩度（グレーでは何も変わらない）・色相彩度明度の調整のモード（グレーの軸を保つ行列なので灰色のまま）・チャンネルミキサーのモノクロ・ぼかし・アンシャープマスク・ビネット・モノクロのノイズ・自動の操作（グレーの R・G・B のヒストグラムは同じなので中立になる）、R・G・B が既定のままのレベルとカーブ。グレーのまま計算するときは、灰色 (v, v, v) を入れて R の値（表の操作は R の表、行列の操作は 1 行目）を書く。色を混ぜる行列は f64 では各行の和がちょうど 1 にならないので、RGB に広げてから適用した値とは四捨五入の境で G・B が 1 違いうる（性質テストは、色相彩度明度で明度も動かしたときの G・B だけ差 1 まで許し、ほかはちょうど同じことを見る。段 2）。
  - RGB に広げる：既定でない引数のホワイトバランス・カラーバランス・色のモードのチャンネルミキサー・色相彩度明度の色付けのモード・色のノイズ、R・G・B のどれかが既定でないレベルとカーブ。
- **恒等の近道**：引数が既定（恒等）なら、形式も含めて入力をそのまま返す（推論も入力の形のまま）。適用するときに表がすべてのチャンネルで恒等になった（丸めで恒等になった場合を含む）ときは、推論した形式が入力と同じならタイルを共有して入力を返し、違えば値を変えずに推論の形式へ広げて返す（推論は引数で決め、表の内容では決めない。形が推論と食い違うと `Internal` になるため）。
- **Indexed8**：位置によらない画素ごとの操作（調整のすべて。自動の操作を含む）はパレットの色に適用し、Indexed8 のまま（番号は変えない。同じ色が 2 つできてもまとめない）。位置か近傍に依る効果（ぼかし・アンシャープマスク・ビネット・ノイズ）は Rgba8 になる。回転（`image.rotate`）は補間も透明余白も生じない 90° 倍数（`size: None` の 0°・±180°・±90° `expand`、および 90° 倍数の `crop`）は Indexed8 のまま保ち、それ以外の 90° 倍数（`keep`・`size` 指定の `expand`）と任意角は Rgba8 になる（推論で分かる。§5.2・§19.5）。
- **フレームの列**：調整・効果は各フレームに適用する（`Lift::PerFrame`。持ち上げられるのはキャンバスいっぱいのフレームの列だけで、各フレームの画像の座標がキャンバスの座標と同じ。ノイズは各フレームで同じ位置に同じ値になる）。自動の操作は `Lift::None` で 1 枚の画像だけ（解析を申告する操作は持ち上げられない。§11.2。フレームの列は推論で拒否し、［自動］の API も出さない）。回転も 1 枚の画像だけ（v1）。
- **アルファ**：調整は色のチャンネルだけを変え、アルファは変えない（α = 0 の画素の色にも適用する。パレットに適用したときと同じ値にするため）。ぼかし・回転は線形光の乗算済みで混ぜる（α = 0 の色は 0 になる。リサイズと同じ）。アンシャープマスクは符号化された値をアルファで重みを付けてぼかす（§19.4）。
- **計算する空間**（ADR-251 (1)）：v は符号化された値（0〜1。v = c/M、M は 255 か 65535）、L は線形光（sRGB の伝達関数。Display P3 も同じ曲線）。線形光で計算するのは露出・ホワイトバランス・ぼかし・ビネット・回転。ほかは符号化された値で計算する。
- **線形光への行き来**（凍結する）：線形光で計算する操作は、`imaging::resample` と同じ部品を使う。行きは 8・16 ビットの `dec` の表（f32）、戻りは `encode`（`decode((v + 0.5)/M)` のしきい値の表で、いちばん近い符号化の値を選ぶ）。線形光の表の操作（露出・ホワイトバランス）は、表の各項目を `encode(f32(f(f64(dec[c]))))` で作る。段 1 で、resample の中のこの部品を値を変えずに `imaging` の共通の場所へ切り出す。
- **表の操作**（チャンネルごとに独立で、位置によらない操作：露出・ホワイトバランス・トーン・レベル・カーブ）：チャンネルごとの表（8 ビットは 256 個、16 ビットは 65,536 個）を作り、適用するときは整数で引く。符号化された値の表の操作（トーン・レベル・カーブ）の各項目は、f64 で `⌊clamp(f(c/M), 0, 1)·M + 0.5⌋`。項目は独立に求まるので `par_blocks` で分けて作ってよい。超越関数は `crate::math`（`Numeric::Float`。ゴールデンはターゲットごと）。
- **画素ごとに色を混ぜる操作**（色相彩度明度・自然な彩度・カラーバランス・チャンネルミキサー）：画素ごとに f64 の四則と `crate::math` だけで計算し、四捨五入して戻す（式を凍結する。ADR-249 (8)）。ホワイトバランスは ADR-249 (8) では混ぜる操作に数えていたが、チャンネルごとに独立なので表の操作に分け直した（ADR-251 (10)）。
- **整数だけの操作**（反転・ポスタリゼーション・しきい値・ノイズ）：`Numeric::Exact`。
- **輝度 Y と灰色の係数**：Rec. 709 の係数 0.2126・0.7152・0.0722 にそろえる（f64 の Y、色相彩度明度の行列、チャンネルミキサーのモノクロの既定）。整数の Y（しきい値）は §5.2 のグレーへの変換の式。Display P3 の画像でも同じ係数を使う（M20 で作業の色空間を入れるまで）。
- **範囲**（`reach`）：表の操作・画素ごとの操作・ビネット・ノイズは `Same`。ぼかし・アンシャープマスクは近傍の型（§19.4）、回転は回転の型（§19.5）。
- **プレビューのレベル**（`Op::preview`）：表の操作・画素ごとの操作・ビネットは `Scaled`（引数はそのまま）。ぼかし・アンシャープマスクは半径を 2^k で割る（下限 0.1 を下回ってよい。引数の範囲を見るのは読み込み（`parse`）だけで、レベルの引数は通らないので、操作の `infer` では範囲を見直さない）。ノイズは量を 2^k で割る（等倍のノイズを box で縮めた値の標準偏差に合わせる。そのため `amount` は小数）。回転は §19.5。§12.7 の表に段ごとに足す。
- **メタデータ**：調整・効果はすべて保つ。回転は §19.5。
- **引数の種類**：新しい種類は `Levels`（チャンネル 1 つのレベル）・`Curve`（点の列）・`MixerRow`（`{r, g, b, constant}`）。カラーバランスは平らな 9 つの小数の引数にする（画面で 3 つの範囲に分けて出す）。表示の条件（`Visible`）は列挙の引数だけをキーにできるので、色相彩度明度・チャンネルミキサーのモードは列挙にする。段 4 では画面に出さない内部固定引数のフラグ `ParamSpec.hidden` を足した（`image.rotate` の `size`）。単位に `Ev` を足す。新しい種類は E53（`param_origin`）にも載せる（段 1 で `Levels`・`Curve`、段 2 で `MixerRow` を `free`、段 4 で `Size` を `source` として載せた）。フロントの `controlFor` は段 1・2 では数の欄で組み、専用の部品は段 7。
- **§5.2 を改める箇所**（その段で直す）：形式の一覧（段 1 で直した）／「色を計算する操作は RGB(A) の 8/16 ビットだけを受ける」（M19 の調整はグレーを受け、Indexed8 をパレットのまま扱う。段 1 で直した）／「f32 と線形光はフィルタの行のバンドの中だけ」（露出・ホワイトバランスの表は段 1 で直した。ぼかし・ビネットは段 3 で直した。任意角の回転のタイル内有効入力窓と `Indexed8` の扱い・`Tables::encode` 共有は段 4 で直した）。
- **テスト**（§17 に E58 から段ごとに足す）：ゴールデン（追記）・適合（`examples`・引数のファズ）・性質。性質は、恒等の引数で入力と同じ／単調な引数（レベルの ob ≤ ow、y が減らない点の列のカーブ、トーン・露出）で表が単調／パレットに適用した値と Rgba8 に広げてから適用した値の一致／カーブが点を通り、はみ出さない／ぼかしで一様な画像が変わらない／範囲の描画と全体の描画の一致（`reach_is_sound`）／回転の §19.5 の等しさ／自動補正の式。解析を申告する自動の操作は、E26 の対の表（`reads`・`FAKES`）・`register_analyses`・`goldens-analysis` にも足す。E32（`preview_approximates`）は、ノイズを画素の差でなく標準偏差で比べる（レベルの値はレベルの座標で別の乱数を引くため）。

### 19.2 調整の操作（段 1・2）

記号：`clamp` は [0, 1] に切る。t_X は引数 X / 100（−1〜1）。定数（a・k_*）は段 1・2 でゴールデンと一緒に凍結した（§19.10）。

| 操作 | 引数（既定） | 式 |
|---|---|---|
| `adjust.exposure`（段 1） | `ev` −5〜5、0.01 刻み（0） | `L′ = L·2^ev`、`v′ = enc(min(L′, 1))` |
| `adjust.tone`（段 1） | `brightness`・`contrast`・`highlights`・`shadows`・`whites`・`blacks` 各 −100〜100（0） | 下の 4 つをこの順に重ねた 1 本の曲線 T を、R・G・B に同じく適用する |
| `adjust.levels`（段 1） | `master`・`red`・`green`・`blue` 各 `{inBlack, inWhite, gamma, outBlack, outWhite}`（0・1・1・0・1。値は 0〜1、gamma は 0.1〜10） | `x = clamp((v − ib)/(iw − ib))`、`v′ = ob + (ow − ob)·x^(1/γ)`。チャンネルを先に、全体を後に適用する。`iw − ib ≥ 0.5/255`（f64 では隣り合う 8 ビットの値 b/255・(b+1)/255 の差が 1/255 を下回ることがあるので、半分の幅で比べる）。`ob > ow`（反転）は許す |
| `adjust.curves`（段 1） | `master`・`red`・`green`・`blue` 各 点の列 `[[x, y], …]`（2〜16 点。x は狭義の増加。どれも 0〜1）（`[[0, 0], [1, 1]]`） | 単調な 3 次のエルミート（Fritsch–Carlson。下）。最初の点より左・最後の点より右は端の y。チャンネルを先に、全体を後に |
| `adjust.invert`（段 1） | なし | `c′ = M − c` |
| `adjust.posterize`（段 1） | `levels` n 2〜255（4） | `q = ⌊(2c(n − 1) + M) / 2M⌋`、`c′ = ⌊(2qM + (n − 1)) / 2(n − 1)⌋` |
| `adjust.threshold`（段 1） | `level` 1〜255（128） | 整数の輝度 Y（8 ビットの尺度。16 ビットはしきい値を 257 倍して比べる）が `level` 以上なら M、未満なら 0 を R・G・B に（グレーはその 1 つに） |
| `adjust.white_balance`（段 2） | `temperature`・`tint` 各 −100〜100（0） | 線形光で、利得 `g_R = 2^(k_t·t_T)`・`g_G = 2^(−k_g·t_U)`・`g_B = 2^(−k_t·t_T)` を `n = 0.2126g_R + 0.7152g_G + 0.0722g_B` で割って掛け、1 で切る（灰色の輝度を保つ。k_t = 1・k_g = 0.25 で凍結。±100 で R/B を 4 倍まで動かす。1 目盛りの細かさを優先し、補正なしの白熱灯（標準光源 A で線形光の R/B が約 7.9 倍）のような極端なかぶりは 1 つでは修正しきらず必要なら重ねる）。色温度は元の光源が分からない画像でも使える相対の値（ケルビンにしない） |
| `adjust.hsl`（段 2） | `mode` adjust・colorize（adjust）。adjust：`hue` −180〜180 度・`saturation`・`lightness` 各 −100〜100（0）。colorize：`colorHue` 0〜360 度（0）・`colorSaturation` 0〜100（25）・`lightness` | adjust：Filter Effects の `feColorMatrix` の `hueRotate`・`saturate` と同じ形の行列を、輝度の係数 w = (w_r, w_g, w_b) = (0.2126, 0.7152, 0.0722) で作る（下の「色相と彩度の行列」）。積 `Sat·H` を f64 で 1 つの行列にして掛け、[0, 1] に切る。続けて明度を `t_L > 0` で `v + (1 − v)·t_L`、`t_L < 0` で `v·(1 + t_L)`。最後に四捨五入。colorize：輝度 Y に上の明度を適用して明度とし、`colorHue`・`colorSaturation / 100` を色相・彩度として CSS Color 4 の HSL → RGB で作る |
| `adjust.vibrance`（段 2） | `vibrance`・`saturation` 各 −100〜100（0） | `s = max − min`、`F = (1 + t_S)·(1 + t_V·(1 − s))`、`v′ = Y + F′·(v − Y)`。F > 1 のときは、どのチャンネルも [0, 1] を出ない最大の倍率 F_max で `F′ = min(F, F_max)`（色相を保つ。v_c = Y のチャンネルは F_max の制約に入れない。Y は R・G・B の凸結合なので F_max ≥ 1）。F ≤ 1 は F′ = F |
| `adjust.color_balance`（段 2） | `shadowsCyanRed`・`shadowsMagentaGreen`・`shadowsYellowBlue`、中間（`midtones…`）・ハイライト（`highlights…`）の同じ 3 つ。各 −100〜100（0）、`preserveLuminosity`（真） | 重み `w_s = (1 − Y)²`・`w_m = 2Y(1 − Y)`・`w_h = Y²`（和が 1）で `Δ = k_b·Σ_r w_r·(t_cr, t_mg, t_yb)_r` を (R, G, B) に足す。輝度を保つなら、`Y − Y′` を 3 つに同じく足してから切る（k_b = 0.3 で凍結） |
| `adjust.channel_mixer`（段 2） | `mode` color・monochrome（color）。color：出力の `red`・`green`・`blue` 各 `{r, g, b, constant}`（%。r・g・b は −200〜200、constant は −100〜100。既定は単位の行列）。monochrome：`gray`（21.26・71.52・7.22・0） | `v′_o = Σ_c m_oc·v_c + k_o` を切る。モノクロなら `gray` の行の値を R・G・B に（RGB の入力は形式を変えない。グレーの入力はグレーのまま） |

- **色相と彩度の行列**（`adjust.hsl`。凍結する）：L は 3 行とも w の行列、I は単位の行列、h は色相の角度。
  - `H = L + cos h·(I − L) + sin h·S`。S の 1 行目 `[−w_r, −w_g, 1 − w_b]`、2 行目 `[(w_r² + w_b(1 − w_r))/w_g, w_r − w_b, −(w_r(1 − w_b) + w_b²)/w_g]`、3 行目 `[−(1 − w_r), w_g, w_b]`。S は各行の和が 0（灰色を保つ）で、wᵀS = 0（輝度を保つ）。w = (0.213, 0.715, 0.072) なら Filter Effects の値（2 行目 0.143・0.140・−0.283 は丸めた値）になる。
  - `Sat(s) = L + s·(I − L)`、s = 1 + t_S。
- **トーンの曲線 T**（段 1。各段のあとで [0, 1] に切る）：
  1. 白・黒（端点）：`x0 = 0.25·max(0, −t_K)`、`y0 = 0.25·max(0, t_K)`、`x1 = 1 − 0.25·max(0, t_W)`、`y1 = 1 − 0.25·max(0, −t_W)` として `y0 + (y1 − y0)·clamp((v − x0)/(x1 − x0))`（t_K は黒、t_W は白。x1 − x0 ≥ 0.5）。
  2. シャドウ・ハイライト：`v + a·t_S·v(1 − v)² + a·t_H·v²(1 − v)`（a 0.75）。2 つのピークの傾きの絶対値の和は [0, 1] で 1 以下なので、a < 1 なら傾きは 1 − a 以上で単調。
  3. 明るさ：`v^(2^(−t_B))`。
  4. コントラスト：`p = 2^(t_C)`、v < 0.5 で `0.5·(2v)^p`、ほかは `1 − 0.5·(2(1 − v))^p`（0.5 を中心の S 文字）。
  M19 のハイライト・シャドウは画像全体の曲線で、場所ごとには変わらない（ADR-251 (3)）。
- **カーブの補間**（Fritsch–Carlson。凍結する）：割線 `d_k = (y_{k+1} − y_k)/(x_{k+1} − x_k)`。接線は内側 `m_k = (d_{k−1} + d_k)/2`、端 `m_0 = d_0`・`m_n = d_{n−1}`。`d_{k−1}·d_k ≤ 0` なら `m_k = 0`。そのあと区間を k の小さい順に処理し、`d_k = 0` なら `m_k = m_{k+1} = 0`、そうでなければ `α = m_k/d_k`・`β = m_{k+1}/d_k` で `α² + β² > 9` なら `τ = 3/√(α² + β²)` を `m_k`・`m_{k+1}` に掛ける（縮めた `m_{k+1}` を次の区間の α に使う）。区間ごとに 3 次のエルミートで求める。各区間の値は両端の y の間に収まる（はみ出さない。ADR-251 (4)）。浮動小数の誤差ではみ出さないよう、求めた値をその区間の両端の y の小さい方〜大きい方に切る（`math::max`・`min`。式の上では何も変えない。区間は x の小さい順に探す。段 1。§19.10）。

### 19.3 ヒストグラムと自動補正（段 5）

- **解析 `image.histogram` v1**（整数だけ。§11.3 に足した）：1 枚の画像の R・G・B・輝度 Y の 256 のビンの数（`u64`）と、数えた画素の数 N（`count`）。16 ビットは元の 16 ビット値で `a == 0` を除外し、残りの各チャンネルを §5.2 の深さの変換（`down16(v) = ⌊(2v + 257)/514⌋`）で 8 ビットのビンへ落とし、輝度 Y は `luma(down16(r), down16(g), down16(b))` で数える（凍結）。グレーは R = G = B = Y、Indexed8 はタイルごとに 256 個の番号の頻度を数えてからパレット（`a != 0`）で畳む（未使用パレットを含めず、Rgba8 に展開して数えた値と完全一致）。アルファ 0 の画素は数えない（ほかは重みをつけずに 1 つ）。フレームの列は受けない（v1）。数える関数（`count_raster`・`count_partial`）は表示のヒストグラム（下）と共有する。ライブラリ取り込みの解析計画（`plan.rs`）には入れない。
- **自動補正の式**（純粋な関数。自動の操作のバージョンに凍結する。端の値はどれも恒等に落とす）：
  - 自動レベル（`clip` 0〜10%、0.01 刻み（0.1）。整数の比べのため `clip_bp = ⌊clip·100 + 0.5⌋`（万分率））：N = 0 なら恒等。下のビン `b_lo` は、そのビンまでの累計 `cum` が `cum·10000 > clip_bp·N`（`u128` 乗算・飽和加算）になる最小のビン、上のビン `b_hi` は、そのビンから上の累計で同じ条件になる最大のビン。`ib = b_lo/255`、`iw = b_hi/255`、γ 1、出力 0・1。`b_hi ≤ b_lo`（1 色だけの画像など）や未発見ならそのチャンネルは恒等（`b_hi > b_lo` なら `iw − ib ≥ 0.5/255` を満たす）。`perChannel`（偽）が偽なら輝度 Y から `master` だけ、真なら R・G・B から各チャンネル（`master` は恒等）。
  - 自動ホワイトバランス（`amount` 0〜100（100））：チャンネルごとに、中ほどのビン（8〜247）だけの線形光の平均 `m_c = Σ dec8[b]·n_b / Σ n_b`（`dec8 = &imaging::linear::tables(false).dec`）。どれかの Σ n_b が 0 か m_c が 0 なら恒等。`crate::math::log2` と `white_balance::K_T`（1.0）・`K_G`（0.25）で `t_T = log2(m_B/m_R)/(2k_t)`、クランプ前の `t_T` を使って `t_U = (log2(m_G/m_R) − k_t·t_T)/k_g`（ホワイトバランスの式を逆に解いたもの。一意）を求め、`(t * (amount / 100.0) * 100.0).clamp(-100.0, 100.0)`（非有限は `0.0`）を適用する（凍結）。
- **2 つの使い方**（ADR-251 (5)・ADR-256。両方作った）：
  - A：レベル・ホワイトバランスの引数パネルの［自動］（1 枚の画像のときだけ表示）。`edit_step` / `RequestQueue` に統合した `Step::AutoAdjust { node }` として実行し、`DocDelta.base` 連鎖や切り抜き解除・保存待機と競合させない。対象ノードの入力 0 の等倍指紋でまず解析キャッシュを引き、ミス時のみ入力直読み・値キャッシュ・部分計画（プール外 `admit_preview` ＋ `render_area(&prefix_plan, ..., Area::All)` で下流の `cache.last` や `focus` ピンを壊さない）から `image.histogram` を解いてキャッシュへ登録し、上の関数（自動レベルは既定の `clip = 0.1`・`perChannel = false` で `master` を設定し `red`・`green`・`blue` を既定恒等へ戻す；自動 WB は `amount = 100.0`）で求めた引数を `Edit::SetParams` の 1 操作（取り消し 1 操作）として確定する。文書には数が残る。
  - B：操作 `adjust.auto_levels`（`clip`・`perChannel`）と `adjust.auto_white_balance`（`amount`）。`Lift::None`・1 枚の画像だけ。グレー入力は出力もグレーのまま維持する（`auto_white_balance` はグレー入力や `amount == 0` で `needs` 空・`Reach::Same`、`amount == 0` のみ `Numeric::Exact`・他は `Float`）。`image.histogram` を申告し（§11.2）、一括加工ではアイテムごとに決まる。
- **B のプレビューのレベル（案 1 を採用・実装。ADR-256）**：
  - **案 1（`Preview::ScaledFullAnalysis`）**を採用した（§12.7）。線形のチェーンの継ぎ目は「最後の有効な `FullOnly`」と「最後の有効かつ解析を申告する `ScaledFullAnalysis` の直前」の後ろのほうに 1 つだけ置き（自動操作が 2 つ並べば最後の自動操作の直前が継ぎ目になり、手前の自動操作は等倍で実行）、継ぎ目直後の自動操作は `PlannedNode::need_ports` に等倍の継ぎ目ポートを結んで解析を等倍で解き（キャッシュキーは等倍計画・［自動］と完全共有、`focus_pins` でも解析をピン固定）、`Op::apply` だけをレベル k の値へ適用する。解析キャッシュと `SEAM_NODE` が両方該当する高速パス（`!verify_hits`）では未キャッシュの等倍上流ノードを実行せず、`estimate.rs` でも過大計上しない。`image_regional` は変えず全体描画のままとし、座標依存の解析（将来の操作）には `LevelFallback::Analysis` を温存する。自動の操作の引数変更は NFR-11（25 ms）内で動作し、自動の操作より上流の編集操作は等倍の再描画と解析を伴うため NFR-11 対象外として実測を記録する（§19.10）。
- **表示のヒストグラム（`edit_histogram`・ADR-256）**：操作を止めたあと（アイドル時）、出力の `frame` 全体を粗いレベル（長辺 ≥ 512 px の最も粗いレベル `coarse_level_for_long_edge`。Indexed8・フレームの列・`Dim::AtMost` 等はレベル 0）で描いた値（段 7 の傾き提案とも共有可能な内部口 `render_coarse_whole`）から、`count_partial`（`count_raster` を共有）で数えて IPC `edit_histogram(session, frame)` で送る（`{ rev, frame, r, g, b, y, count }?`）。レベルの値なので解析キャッシュには登録せず、出力指紋＋フレームごとに最大 8 件をセッション内でキャッシュする。`render_area(..., Area::whole_frame(frame))` を使い、`SEAM_NODE` の `cache.last` は保存・復元して表示中のレベルとのピンポンを防ぎ、進行中の表示（`edit_step`・`edit_view`）を止めず新しい要求が来たら即中断して null を返す（フロントは古い `rev` や null を破棄する）。フレームの列は表示しているフレーム 1 枚を数える。ヒストグラムの本格的な描画 UI と傾き提案の Vision 連携は段 7 のモック承認へ送る。

### 19.4 効果（段 3）

- **近傍の届く範囲**：`Reach::Neighborhood { rx, ry }`（出力の画素は入力の同じ位置の ±rx・±ry の矩形に依る。順方向に写像するのも同じ幅で広げる。画像の外は端の画素を延ばすので、縁のタイルも矩形を画像の中に切るだけ）。`reach_is_sound` の性質テストに加える。
- **描き方と作業領域**：固定小数の作業は 1 画素 16 バイト（u32 × 4）になるので、画像全体を作業の形にしない。実支持半径 `r ≤ 64` は 1 タイルごと、`r > 64` は最大 2 タイル列（512 px 幅）の縦帯に分け、縦方向を 3 段の流しリングバッファで描く（σ 250・Rgba の等倍でも 1 処理あたり約 11.2 MiB（11,702,272 B）、画像高さに依らない。§19.10）。`work_bytes` を段 3 で申告し（回転は段 4。`work_bytes_are_declared_where_values_are_multiplied`）、`mem_smoke` に 24MP・σ 250（Rgb8・Rgba8）を足した。
- **`filter.gaussian_blur` v1**（`radius` = σ。0〜250 px、0.1 刻み（2）。0 なら入力をそのまま）：
  - 線形光の乗算済みを固定小数の整数（2^24 倍。u32）にし、和は u64 の整数で取る（足す順によらず同じ値になるので、範囲の描画で窓・タイルの分け方によらない）。最後に色をアルファで割り、`encode` で戻す（リサイズの 4 と同じ）。
  - σ ≥ 2：ボックスぼかしを横に 3 回・縦に 3 回（Filter Effects の `feGaussianBlur` の近似。`d = ⌊σ·3√(2π)/4 + 0.5⌋`。d が奇数なら中心の幅 d を 3 回、偶数なら左に半画素寄せた幅 d・右に寄せた幅 d・中心の幅 d + 1）。各回は「窓の和 / 幅」を整数で四捨五入。計算コストは σ によらない。
  - σ < 2：本物のガウスのカーネル（半径 ⌈3σ⌉。重みは f64 の `math::exp` で求め、和が 2^16 になる整数にして端数を中心に寄せる）を横・縦に 1 回ずつ。
  - 画像の外は端の画素を延ばす。届く範囲は σ ≥ 2 で `⌈3d/2⌉`、σ < 2 で `⌈3σ⌉`（どちらも保守的）。
  - アルファのない形式はアルファを 1 として同じ経路。グレーはグレーのまま。
- **`filter.unsharp_mask` v1**（`amount` 0〜500%（100）、`radius` 0.1〜250 px（1）、`threshold` 0〜255（0））：符号化された値 v と α から、上と同じぼかしの経路（線形光への変換を除く）で `B = blur(v·α)`・`Bα = blur(α)` を作り、ぼかした値 `b = B/Bα`（Bα = 0 なら b = v）。チャンネルごとに `diff = v − b`、`|diff|`（8 ビットの尺度。16 ビットはしきい値を 257 倍して比べる）がしきい値未満なら変えず、ほかは `v′ = clamp(v + amount·diff)`。アルファは変えない。
- **`filter.vignette` v1**（`amount` −100〜100（−50。負で暗く、正で明るく）、`midpoint` 0〜100（50）、`roundness` −100〜100（0）、`feather` 0〜100（50））：
  - 中心からの正規化した座標 `u = (x + 0.5 − W/2)/(W/2)`、`w = (y + 0.5 − H/2)/(H/2)`（W・H は画像。持ち上げのフレームも同じ）。丸さ r > 0 は円に寄せて `u·lerp(1, W/m, r)`・`w·lerp(1, H/m, r)`（m = min(W, H)）、r < 0 は角を残して指数 `p = 2 + 6|r|`（r ≥ 0 は p = 2）。`d = (|u|^p + |w|^p)^(1/p)`。
  - `e = smoothstep(m0 − f0/2, m0 + f0/2, d)`（`m0 = lerp(0.4, 1.4, midpoint)`、`f0 = lerp(0.05, 1.5, feather)`）。
  - 線形光で、暗く（a < 0）は `L·(1 + a·e)`、明るく（a > 0）は `L + (1 − L)·a·e`。戻りは `encode`。
  - `|u|^p`・`|w|^p` は列・行ごとの表にし、画素ごとの超越関数は `(·)^(1/p)` だけ（p = 2 は `sqrt`）。
- **`filter.noise` v1**（`amount` 0〜100、小数（10）、`monochrome`（真））：
  - 乱数：ストリーム = 画素の行 y、1 画素に k 語（モノクロ 4、色 12）で `word = x·k`（色はチャンネル c の 4 語を `x·12 + c·4` から）。`rng_at` の規約どおり。生成器は画素ごとに作らず、行の区間の先頭で 1 回作って順に読む（値は同じ）。
  - 値：4 つの u32 の和から平均を引いた `D = Σu − (2^33 − 2)`（Irwin–Hall。正規に近い。標準偏差は 2^32/√3）。量を整数 `A = ⌊amount·2^16/100 + 0.5⌋` にし、`n = (D·A·K·M + 2^79) >> 80`（i128 の算術シフト。`K = ⌊(√3/4)·2^32 + 0.5⌋ = 1_859_775_393`（`0x6ed9_eba1`））を足して [0, M] に切る。標準偏差は符号化の値の尺度で `0.25·amount/100`。整数だけ（`Numeric::Exact`）。
  - モノクロは 1 つの値を R・G・B に、色のノイズはチャンネルごとに別の値。

### 19.5 任意の角度の回転（段 4）

- **`image.rotate` v1**（`angle` −180〜180 度、0.01 刻み（0）、`canvas` crop・keep・expand（crop）、`filter` nearest・bilinear・lanczos3（bilinear）、`size`（null か `{w, h}`。null）。`size` は `.source().advanced().hidden()`（`ParamKind::Size`、E53 の `origin` は `source`、`ParamSpec.hidden = true` で画面・詳細・要約に出さない。ただし `OpsPanel` は非表示引数への検証指摘を消さずノードの `role="alert"` に出す））。
- **向きと写像方法**：正の角度は画面で時計回り（y が下向きの座標）。回転の中心は画像の中心 `(W/2, H/2)`（画素の境の座標）。出力の画素の中心 `(ox + 0.5, oy + 0.5)` を逆に回して入力の座標 `(sx, sy)` を求め、`filter` のカーネルで線形光の乗算済みを畳む。`bilinear`・`lanczos3` は `imaging::resample` と数式として同じ K の 2 次元の積 `K(dx)·K(dy)`（重みは f64 で求めて正規化し `f32` にする）。`nearest` は逆に写像した点を含む画素 1 つ（`⌊sx⌋`・`⌊sy⌋`。積のカーネルではない）。`sin`・`cos` は `crate::math`。
  - **`lanczos3` の凍結式**（軸ごと 6 タップ `base - 2 ..= base + 3`）：`u = coord - 0.5`、`base = floor(u)`、`f = u - base`（IEEE 754 丸めで `u ∈ [-2^-53, 0)` のとき `f == 1.0` となる特異点は `base += 1; f = 0.0` に正規化する。`bilinear` も同じ正規化を行う）。`f > 0.5` の桁落ちと非対称性を根絶するため、`f > 0.5` のときは `g = 1 - f ∈ [0, 0.5]` で 6 タップを求めて配列を逆順反転（`reverse()`）する。`g ≤ 1e-15` は `0/0 = NaN` を防ぎ中心 1 点重み `[0, 0, 1, 0, 0, 0]`（反転時は index 3）を返す。それ以外は `sin(πg)`・`sin(πg/3)`・`cos(πg/3)` の 3 回だけを求め、加法定理で `m ∈ {-2..=3}` の `d = m - g` に対する `sin(πd)·sin(πd/3) / d²` を計算し全 6 タップの和で正規化する（`resample` の重みとはビット一致しない）。畳み込みは横→縦の順に `f32` で足し（`keep`/`expand` の画像外は `[0, 0, 0, 0]` として全 6 タップの重み和のまま畳む）、戻りは `imaging::linear::Tables::encode`。
- `canvas`（画像の外の取り方・大きさの丸めは段 4 で凍結。`abs_cos_sin(θ)` は `|θ|` を `[0°, 90°]` に折り返してから `cos`/`sin` を求め、`±θ`・`180° − θ` の対称性を保証する）：
  - `crop`（既定。傾きの補正）：回した画像の中に入る、元と同じ縦横比の最大の矩形。倍率 `s = min(W/(W|cos θ| + H|sin θ|), H/(W|sin θ| + H|cos θ|))`、大きさ `max(1, ⌊sW⌋) × max(1, ⌊sH⌋)`（`floor`）。外はほぼ読まないため、カーネルが端から出る部分は端の画素を延ばし（clamp-to-edge）、アルファのない形式はそのまま。
  - `keep`：大きさは元のまま `W × H`。画像の外は透明として畳む。
  - `expand`：回した画像の外接矩形 `max(1, ⌈W|cos θ| + H|sin θ|⌉) × max(1, ⌈W|sin θ| + H|cos θ|⌉)`（`ceil`）。画像の外は透明として畳む。
  - `keep`・`expand` はアルファを足す（`with_alpha`。ただし 90° 倍数で `size == None` かつ `rotate90` と等価になる 0°・±180°・±90° `expand` は入力形式を維持する）。`Indexed8` は補間も透明余白も生じない 90° 倍数（`size == None` の 0°・±180°・±90° `expand` および 90° 倍数の `crop`）では `Indexed8` のまま保ち、それ以外の 90° 倍数（`±90° keep` や `size: Some(...)` の `keep`/`expand`）と任意角はすべて `Rgba8` にする。
  - `size` があれば、canvas の規則で決めた矩形の中心に揃えて、その大きさで切るか広げる（外の取り方は canvas の規則のまま）。`w == 0 || h == 0` は `OutOfRange`、`> max_dim` は `TooLarge`。
  - `Dim::AtMost` 入力：`crop` の出力高さは `(W, H)` に対して非単調のため、`size == None` の `crop`（±90°・任意角とも）は保守的に `Dim::AtMost(w.max()) × Dim::AtMost(h.max())` を推論し、`apply` 側で `clamp(1, W)`・`clamp(1, H)` に収める。また `apply`/`apply_region` 冒頭で必ず `cx.limits.check` を呼んで極端アスペクト比の `expand` によるメモリ上限超えを事前に拒否する。
- **90° の倍数**（0°・±90°・±180°）：補間せず、画素を整数で動かすだけ（`Numeric::Exact`）。大きさは三角関数を使わず整数で決める：`±90° expand` は縦横を入れ替え、`±180°` はそのまま、`±90° crop` は `s = min(W/H, H/W)` を整数の比で求め、`W ≥ H` なら `H × max(1, ⌊H²/W⌋)`、`W < H` なら `max(1, ⌊W²/H⌋) × W` とし、`keep` はそのまま。`0°`（`size: None`）は入力をそのまま返す（タイル共有、`effect = Empty`、`SpaceMap::Identity`）。`size == None` で `expand` の `±90°` と全 `canvas` の `±180°` は `image.rotate90` と画素・形式（`Indexed8`・`Rgb8` 等を維持）・メタデータの写像（`SpaceMap::Affine`）とも完全に一致する。それ以外の 90° 倍数（`±90° crop/keep` や `size: Some(...)` 指定時）は `geom::anchor_offset(outer, inner, 1)`（偶数端数中央、奇数端数は左・上寄り）で中心揃えし（90° 倍数 `crop` は `Indexed8` 含む入力形式を維持、それ以外の `keep`/`expand` は `with_alpha(smooth_format(fmt))`）、メタデータは `SpaceMap::Reset` で警告して落とす。
- **メタデータ**：`0°`（`size == None`）は `SpaceMap::Identity`、`size == None` で `rotate90` と同じになる場合（`±180°` 全 `canvas`・`±90° expand`）は `SpaceMap::Affine`（推論で入力が `Dim::AtMost` のときは `SpaceMap::Unknown`）で写像する。ほかは格子・ピボット・スライスを警告して落とす（`SpaceMap::Reset`）。
- **届く範囲**：`Reach::Rotate { angle, radius, clamp_edge, in_size, out_size }`（`maps_positions() == true`）。逆写像は出力矩形の 4 隅を逆回転して `±(radius + 1)` 広げ、`clamp_edge == true`（`crop`）では完全に外へ出たタイルでも `[0..=W-1] × [0..=H-1]` にクランプした 1 px 端範囲を残す。順写像は、`clamp_edge == true` で入力変更矩形が入力の 4 辺に接するとき出力全体を返し、接しないときは入力座標系で `±(radius + 1)` 広げてから 4 隅を順回転し、出力側にも丸め余裕 `±1`（`floor(min − 1) .. ceil(max + 1)`）を加えて出力矩形で切る。90° 倍数でも `crop` かつ `size` が回転後サイズを超える場合は端クランプ対応のため `Reach::Rotate` を使う。
- **作業領域（`work_bytes`）**：恒等および 90° 倍数は `Work::ZERO`（`0`）。任意角では出力タイル 1 枚（256×256）の最大逆回転窓（最大 `⌈256√2⌉ + 2(R + 1) + 2`、入力寸法で上限）に対して、`nearest` は `raw` のみ、`bilinear`・`lanczos3` は `raw + lin`（線形光 `f32` バッファ）を `per_task` として申告する。実装も必ずクランプ後の有効入力矩形のみを `try_reserve_exact` で確保し（小入力＋大 `size` での爆発防止）、交差が空の透明タイルは `read_rect`・確保自体を省く。
- **プレビューのレベル**：`Scaled`。角度はそのまま、`lanczos3` はレベル 1 以上で `bilinear` に替える。`0°`・`±180°`（全 `canvas`）と `±90° keep`/`expand` は `size: None` を維持し、`±90° crop` と任意角（`Exact` 入力）では等倍出力の `⌈n/2^k⌉` を `size` に入れる。`Dim::AtMost` 入力でも `lanczos3 -> bilinear` と既存 `size` の縮小を行う。
- **傾きの提案**（任意。ADR-251 (7)・ADR-250）：段 4 のエンジン＋最小欄には入れず、粗いレベルの全体描画の API が入る段 5（表示のヒストグラム）および専用の回転 UI モックと合わせる段 7 以降で検討・実装する（`docs/research/m26-ml-survey.md` の実測では `VNDetectHorizonRequest` が風景 47.4% で未検出・建物 56% で 45°/90° 誤検出するため、単独ボタンは誤提案しやすく角度ガイド付きの回転 UI と合わせて設計する。ADR-255）。

### 19.6 Display P3 の表示（段 6。2026-12-20 実装、ADR-257）

- **前提**：ImageIO は Display P3 の写真を P3 の値のまま読み、ICC を値に付けて運ぶ（§5.2）。サムネイルは CoreGraphics で sRGB に変換して作る（`kura-mac` の `Common.swift`）ため sRGB 色域内は正しく外はクリップされる（サムネイルは現行のまま）。シアター（`<img>` で元を表示）とクイックルックは OS・WebKit が ICC を解釈する。
- **ICC 分類（`kura-engine` `imaging::icc`）**：
  - `IccKind { Srgb, DisplayP3, GraySrgb, Other }` と `classify` / `is_srgb` / `is_display_p3` / `has_srgb_transfer` / `description` を実装した。
  - 原色・TRC タグを優先判定する：`A2B0`〜`A2B2`・`B2A0`〜`B2A2`・`D2B0`・`B2D0` の CLUT / 多段変換タグ付きは必ず `Other`。`s15Fixed16Number` は符号付き `i32` で読む（Apple `Display P3.icc` の `rXYZ.z = -0.001053` が負値）。`RGB `＋`XYZ ` PCS＋`wtpt`（タグが存在する場合は D50/D65、ε = 0.01。破損・不一致は `Other`、タグ自体が欠落している簡易プロファイルは許容）＋D50 順応原色 `rXYZ`/`gXYZ`/`bXYZ`（ε = 0.005）＋`rTRC`/`gTRC`/`bTRC`（`para` funcType 3・4 は `crate::math::pow`、`curv` n ≥ 2 は折れ線補間、固定 11 サンプル点で `srgb_to_linear` との差 ≤ 0.003）で `DisplayP3` / `Srgb` を判定する。
  - `GRAY`＋`XYZ ` PCS＋`wtpt`（存在すれば D50/D65）＋`kTRC`（sRGB 曲線一致）は `GraySrgb`（macOS 標準の `Generic Gray Gamma 2.2 Profile.icc` で誤警告しないため。ガンマ 1.8 等は `Other`）。測色タグが一切ない最小合成プロファイルのみ `desc` / `mluc` 全レコード横断（`"Linear"`/`"PQ"`/`"HLG"`/`"scRGB"`/`"1.8"`/`"DCI"` 除外）でフォールバックする。`mluc` はデコード前に言語優先順位（`jaJP` → `ja*` → `enUS` → `en*` → 先頭）で枝刈りし、`desc`・`mluc` とも読み取りバイト上限（1,024 B）を設けて巨大入力でのメモリ増幅を防ぐ。ChaCha8 の 2,000 ケース破損変異テストに加え、`tests/fuzz_smoke.rs` と `fuzz/`（`icc` ターゲット）に組み込んだ。
- **表示色空間とタイル配信（`kura-core`・`src-tauri`）**：
  - `ImageViewInfo` / `EditImageViewDto` に `colorSpace: "srgb" | "display-p3"` と `unmanagedColorProfile: { name: string | null } | null` を追加した（`unmanagedColorProfile` は無名・破損 `Other` ICC でも `name: null` で警告が消えない構造。`warnings` には混ぜないため可逆保存の確認シートを無闇に出さない）。
  - `view::display_color_space(fmt, icc)` を `view.rs` と `tile.rs` で共有する：グレースケール形式（`Gray*`）は ICC が Display P3 でも `Srgb` とする。
  - 既定の RGBA8 タイルは `new ImageData(bytes, w, h, { colorSpace })` → `createImageBitmap(data)`（実機 WKWebView `P9` Probe C1 で P3 値保持を確認済み）。`.png` タイルは `display_color_space == DisplayP3` のときのみ元 ICC を `iCCP` として埋め込み、sRGB 時は無印とする（Probe G で RGBA8・PNG 両経路の P3 保持を確認済み）。
- **フロントエンド表示とライフサイクル（`src/features/editor/`）**：
  - **初回ロック回避と再マウント**：`drawScene.ts` は `scene.clip === null || scene.colorSpace === null`（`phase === 'opening'` 等）のあいだ `canvas.getContext('2d')` を呼ばず早期 return する。`EditorCanvas.tsx` は `<canvas key={`${openId}:${colorSpace}`} />`（同色空間の再オープン時の残像も防止）と `useLayoutEffect([openId, phase, colorSpace])` を使い、再マウント時に `pan`・`strokeCancel()` を安全解除する。`CanvasController.attach()` は既に表示中のタイルがあるマウント／再接続時の 1 フレーム空白を防ぐため同期描画を行う（なお色空間切替時は `applyView` が旧色空間タイルを `tiles.clear()` で破棄するため、新色空間タイルの到着後に描画される）。
  - **旧色空間 `ImageBitmap` 混入防止**：`CanvasController` に `colorSpaceEpoch` を持ち、色空間切替時は `++colorSpaceEpoch`・`tiles.clear()`・`fallback = null` を `markAll` より前に実行する。進行中だった旧世代（旧色空間・旧セッション）の読み込み完了／失敗時は新世代の `loadingRev` を壊さないよう `cancelLoad` せず即 `bitmap.close()` して破棄したうえで `pump()` を呼び、`MAX_LOADS` 空き枠回収後のデッドロックを防ぐ。
  - **ブラシの仮描画・色見本・ピッカー・警告欄**：`drawScene.ts` の `ChunkSurfaces` は色空間変化時に `<canvas>` を作り直して `display-p3` の `ImageData` を貼る。`color.ts` / `ColorPicker.tsx` は Display P3 時に `color(display-p3 r g b)` / `color(display-p3 r g b / a)`（小数 5 桁）と `linear-gradient(in display-p3 to right, ...)` を使い、`ToolSettings.tsx` と `ParamFields.tsx`（`ColorParam`）の双方へ `colorSpace` を渡す。ヘッダの `ImageMeta` に `Display P3` を添え、非対応 ICC の案内は `ImageOps` から `OpsPanel` の警告欄（`extraWarnings`）へ表示する。
- **線形光 7 操作の `ColorSpaceAssumed` 警告統一**：
  - `image.resize`（平滑・サイズ変化時）・`adjust.exposure`・`adjust.white_balance`・`adjust.auto_white_balance`（非恒等・非グレー）・`filter.gaussian_blur`（`radius > 0`）・`filter.vignette`（`amount != 0`）・`image.rotate`（任意角かつ `filter != Nearest`）の全 7 操作で `ops::util::warn_assumed_linear` を共有し、`!icc::has_srgb_transfer(icc)` のときのみ `apply` / `apply_region` 両経路で 1 回警告する（Display P3・`GraySrgb` は警告しない。新規 6 操作はノードレベル `param: None`、`resize` は既存互換で `.param("filter")` を維持）。
  - `selection::frames` の異種 ICC 混在時は ICC を落として sRGB 扱いとするため、Display P3 でも原色が変わる。ここは引き続き `!icc::is_srgb(icc)` を維持する。
- **検証**：macOS 26 実機 WKWebView の `selftest` `P9`（`docs/architecture.md` §4.2）で Probe A〜H（双方向 sRGB↔P3・RGBA8/PNG タイル・ブラシの仮描画・CSS グラデーション・実エディタ `/edit/...` E2E 経路＋Gray8 切替）の全自動合格を確認した。実写真によるシアター・クイックルックとの最終目視確認は利用者が `pnpm tauri dev` で行う。

### 19.7 画面（段 7。2026-12-20 実装、ADR-258）

- 承認モック（`docs/design/mockups/ImageAdjust.html`）と design.md §3.1・§6 に沿って実装した。
- **右パネル案 A（インライン・アコーディオン型、画像・音声共通）**：上部固定（画像エディタはスリム出力ヒストグラム［既定展開・1 行折りたたみ・`kura.editor.histogramOpen` 保持・折りたたみ中は `edit_histogram` を呼ばない］＋見出し「操作」・［すべて畳む］＋分類 2 列ポップオーバー［操作を追加］・画像通常時のみ［プリセット］）、中央単一スクロール（排他 1 件展開、重複 `<h3>` 廃止、既定値変化時の 1 操作［リセット］、4px ポインタドラッグ 1 手並べ替え、フォーカス移動は `selectedBy === 'key'` のみ）、下部固定（出力の形式）。
- **6 種の専用調整・回転部品**：`adjust.curves`（Fritsch–Carlson 単調 3 次補間、ノード入力背景ヒストグラム、2〜16 点、0–255 整数欄、他点 `f64` 非再量子化）・`adjust.levels`（`u = 0.5^gamma`、出力反転可、ノード入力背景ヒストグラム、［自動］、他欄 `f64` 非再量子化）・`adjust.color_balance`（3 階調タブ＋色付きスライダー＋輝度を保つ）・`adjust.channel_mixer`（モノクロ切替＋出力タブ＋合計 % 表示）・`adjust.white_balance`（［グレー点スポイト］＋［自動］＋`0.1` 刻みスライダー）・`image.rotate`（Apple Vision `VNDetectHorizonRequest` による［水平を提案］＋`0.1°` 角度＋ドラッグ中 3×3 水平確認グリッド）。すべてのドラッグを `cancelParamDrag()` に統合した。
- **非破壊のホールド比較**：通常表示・`RequestQueue`・メインタイル表から完全に独立した IPC `edit_compare_view(session, viewport, target: Original | NodeInput(node))` と専用配信 `/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}[.png]` で描画する。`Plan::space_chain` から導出した `ImageCompareMapping`（`EditCompareMappingDto { scaleX, scaleY, offsetX, offsetY }`）により、`crop`/`pad`/`canvas`/`fit_canvas`/非等方含む `resize` でも被写体が 1 px もずれず、解除時は `compareTiles.clear()` のみで 0 ms で通常表示へ戻る。キーは `\` / `¥`（`IntlYen`）・`⇧\` / `⇧¥`（JIS の `]`/`}` 誤爆を厳密除外）。
- **ホワイトバランス［グレー点スポイト］**：`Step::WhiteBalancePick { node, frame, x, y, in_node_space }` を追加し、出力座標を `Plan::space_chain` でノード入力へ逆写像（下流が逆写像不能 `mappableFromOutput == false` のときは自動でノード入力比較表示へ切替し `in_node_space = true`）して等倍 1 画素の線形 RGB から `white_balance::solve_gray_point` で色温度・色かぶりを 1 操作で設定する。
- **水平線提案**：`kura-mac`（`horizon.rs`・`Horizon.swift` の `MacHorizonDetector`）に Apple Vision `VNDetectHorizonRequest` による水平線検出 FFI を実装し、セッションの `edit_detect_horizon(session, node, frame)` から `render_coarse_whole_min_short(CoarseTarget::NodeInput)` の粗い画像を中立灰合成 RGBX8 にしてロック解放後に渡し、時計回り角度（度、`0.1°` 刻み）を返す（決定的な文書計算には一切使わず、UI の提案値のみ）。
- **プリセット**：`doc::compose_at(base, recipe, at, ComposeOutput::KeepBase)`＋既存 `Edit::Replace` を `Step::ApplyPreset { recipe_id, at }` として 1 操作（Undo 1 操作）で適用する。`RecipeSummaryDto.ops` から画像 `each` レシピのみを抽出し、レシピ見本モードでは非表示とする。
- **形式拡張表示**：`EditImageViewDto.nodes: Vec<EditImageNodeInfoDto { id, in_format, out_format, mappable_from_output }>` を `Plan::space_chain` から返し、スタック上の最初の拡張 1 ノード（`image.convert` 除く）へ `RGB へ`／`RGBA へ` バッジと理由注記を、「操作を追加」へ挿入位置に基づく事前バッジを表示する。

### 19.8 一括加工（段 8。2026-12-20 完了、ADR-259）

- 調整 12・効果 4（シード付き `filter.noise` を含む）・任意角回転 1・自動補正 2 の全 19 操作はレシピに載り、一括で適用できる（上書き・別名・編集済みアイテムのヘッドへの連結・一括 Undo とも通し確認済み）。
- **E4 バイト一致・アイテム別解析・決定性**：`batch_tests::b18_m19_image_recipes_match_editor_e4` で 7 種入力（`Rgb8` 暗暖・明寒、`Rgba8`、`Gray8`、`Indexed8`、Display P3 ICC 付き、`Rgb16`）すべてについて、実エディタ保存（`editor::open` → `Edit::Replace` → `editor::save`）と一括保存の出力ファイル BLAKE3 ハッシュがバイト単位で完全一致すること、自動補正がアイテムごとに独立に解析されること、シード付き `filter.noise` がスレッド数（1 vs 4）によらずバイト一致することを確認した。さらに `kura-devtools bench batch --adjust`（640×480 JPEG 100 件・M19 10 操作レシピ・`MacDurability`）でも E4 対象 10 件の食い違い 0 件を確認した。
- **事前チェック見積もり（ADR-195）**：`batch_tests::c6_m19_precheck_work_bytes_format_widening_and_skips` で、`filter.gaussian_blur(σ=250)`・`filter.unsharp_mask(r=250)`・`image.rotate(15°, expand/crop, lanczos3)` の `Op::work_bytes` が `precheck(...).memory_peak` に確実に反映されること（同一出力サイズの `rotate(expand, nearest)` より大きいことを含む）、狭いメモリ予算での成功／`TooLarge` 予測が実一括実行結果と完全一致すること、`Gray8 → Rgb8` の 3 倍ディスク見積もり・`rotate(keep)`＋JPEG の `Loss::Alpha`・`auto_*` の音声／`Frames` に対する `NotApplicable` スキップ予測が実結果と一致することを確認した。

### 19.9 性能の目標と、段の中で決めること

段 8 の実測と利用者の承認（2026-12-20。ADR-259）により、以下のとおり目標を確定し `docs/requirements.md` の **NFR-27** および `crates/kura-engine/src/testing/bench.rs` の `TARGETS` に反映した（全実測表は `docs/architecture.md` §13「M19 の実測」）。

| 項目 | 確定した目標と結果（24MP 6000×4000・3 スレッド静穏回） |
|---|---|
| 調整・効果・回転の引数のドラッグ（24MP のレベル 2） | **NFR-11（エンジンの中 p95 ≤ 25 ms）**：16 ビット `levels`（65,536 × 3 LUT 毎回再構築）p95 4.94〜5.47 ms、ぼかし σ = 50 p95 9.10〜10.87 ms・σ = 250（8 ビット 9.59〜9.83 ms・16 ビット 17.65〜17.73 ms）、任意角回転 `crop` 8.61〜8.75 ms・`expand` 11.86〜12.07 ms、自動補正引数変更 2.00〜2.09 ms。すべて達成（ビネット `roundness < 0` のみ §19.10 段 3 のとおり記録して受け入れ） |
| 調整を重ねたチェーン（24MP のレベル 2） | **NFR-11（8 ビット判定・16 ビット記録）**：典型 6 操作チェーン（露出 → トーン → カーブ → 色相彩度明度 → 自然な彩度 → ビネット `roundness = 0`）の先頭 `exposure` 変更は 8 ビット p95 18.80〜21.31 ms で達成、16 ビットは p95 31.70〜32.23 ms（4 スレッド 25.37〜26.57 ms・16 スレッド 12.34〜12.81 ms。ADR-254 のとおり記録して受け入れ） |
| 自動の操作より前の編集操作 | **NFR-11 対象外（範囲外の記録）**：案 1（`Preview::ScaledFullAnalysis`）により上流変更は等倍ヒストグラムを再計算するため対象外（`OUT_OF_SCOPE_AUTO_UPSTREAM`、3 スレッド p50 89.61〜95.97 ms・p95 92.32〜102.03 ms） |
| 保存（24MP 等倍、JPEG q90） | **NFR-27（空グラフ基準との壁時計差の中央値）**：ガウスぼかし σ = 50 **≤ 200 ms**（実測 90.2〜93.0 ms・純描画増分 +133 ms）、ガウスぼかし σ = 250 **≤ 250 ms**（実測 133.4〜137.1 ms・純描画増分 +182 ms）、任意角回転 12.5° `crop` Lanczos3 **≤ 350 ms**（実測 211.7〜216.7 ms・純描画増分 +288 ms）。すべて達成（典型 6 チェーン +287.8〜+290.4 ms・回転 `expand` PNG fast +646.4〜+648.2 ms は参考記録） |

段の中で決めること（すべて確定済み）：

- 定数（k_t・k_g・a・k_b、トーンの白・黒の幅 0.25、ビネットの m0・f0・p の範囲、ノイズの σ の尺度と K の値）→ 段 1・2・3 で凍結した（トーンの a = 0.75・幅 0.25 は段 1、ホワイトバランスの k_t = 1・k_g = 0.25 とカラーバランスの k_b = 0.3 は段 2、ビネットの m0 = 0.4〜1.4・f0 = 0.05〜1.5・p = 2 + 6|r| とノイズの標準偏差 0.25·amount/100・K = 1_859_775_393 は段 3 で凍結した。§19.10・ADR-252〜254）
- 16 ビットの表を作る時間 → 段 1 で全項目 `f(v)` 並列生成を実装し、段 8 の `bench edit`（`photo-adjust-lut-16bit`：`red`・`blue` 非恒等で 65,536 × 3 表を毎回再構築）で 3 スレッド p95 4.94〜5.47 ms と NFR-11 に十分な余裕があることを確認して確定した（ADR-252・ADR-259）
- ぼかしの描き方（窓・バンド）と固定小数の桁（2^24）、本物のガウスに替える σ の境（2）→ 段 3 で適応縦帯 3 段リングバッファ・固定小数 2^24・境 σ = 2.0 で凍結した（§19.10・ADR-254）
- 回転の大きさの丸め・90° の倍数の中心の揃え方・`Reach::Rotate` の形・`size` を画面に出さないフラグ → 段 4 で凍結した（`crop` = `floor`・`expand` = `ceil`・`abs_cos_sin` 対称化・`anchor_offset(outer, inner, 1)`・`Reach::Rotate`・`ParamSpec.hidden`。§19.5・§19.10・ADR-255）
- 自動の操作のプレビューの形（案 1 か案 2）→ 段 5 で案 1（`Preview::ScaledFullAnalysis`・単一継ぎ目・`need_ports`）に決めて実装した（§12.7・§19.3・§19.10・ADR-256）
- P3 の PNG のタイルの扱い → 段 6 で、既定の RGBA8 タイルは `ImageData('display-p3') → createImageBitmap` を採用し、`.png` タイルも `display_color_space == DisplayP3` のとき元 ICC を `iCCP` に埋め込む形に決めて実装した（§19.6・§19.10・ADR-257）
- 元と比べるキー、プリセットの足し方（末尾への連結の広げ方か新しい編集操作か）と保存の場所 → 段 7 で、比較キーは `\` / `¥`（`IntlYen`）・`⇧\` / `⇧¥`（JIS の `]`/`}` 除外、ホールド比較のみ）、プリセットは既存の画像 `each` レシピ（`edit_recipes`）を `doc::compose_at`＋`Edit::Replace` による `Step::ApplyPreset` で選択直後へ 1 手差し込む形に決めて実装した（§4.3・§19.7・§19.10・ADR-258）。

危うい箇所：

- 色を変える操作をグレーに適用すると RGB に広がり、大きさが 3 倍（GrayA は 2 倍）になる → 段 7 で `EditImageViewDto.nodes`（`Plan::space_chain` 由来）を配信し、スタック上の最初に形式拡張を起こす 1 ノード（`image.convert` 除く）の `RGB へ`／`RGBA へ` バッジと理由注記、および「操作を追加」ポップオーバーでの事前バッジを実装して解消した（§19.7・§19.10・ADR-258）。
- トーン・レベル・カーブを R・G・B に同じく適用するので、強い曲線では彩度の高い色の色相がずれる（Photoshop と同じ）。輝度だけに適用する形は後の候補。
- 画像全体の曲線のハイライト・シャドウは、局所の形（Lightroom）より不自然になる場面がある → 後の候補。
- WKWebView の P3 の canvas が期待どおりに動かない → 段 6 で実機 WKWebView（macOS 26）の `selftest` `P9` で検証し、`getContext('2d', { colorSpace: 'display-p3' })`・`ImageData('display-p3') → createImageBitmap`・`iCCP` 付き PNG タイル・ブラシの仮描画・CSS `linear-gradient(in display-p3 to right, ...)` のすべてが sRGB クランプなしで動作することを確認した（ただし `createImageBitmap(p3Canvas)` のみ sRGB にクランプされるため使わない。§19.10・`docs/architecture.md` §4.2・ADR-257）。
- 自動の操作のプレビューの改め方（§12.7）がレベルの計画の規約（等倍の部分の共有・継ぎ目）に触れる → 段 5 で案 1 と案 2 を比較・敵対的レビューに出したうえで、単一継ぎ目＋`need_ports` による案 1（`Preview::ScaledFullAnalysis`）として実装し、全トポロジ・キャッシュ追い出し・見積もり・`verify_hits` をテストで確認した（§12.7・§19.10・ADR-256）。
- 大きな半径のぼかしは等倍で窓が大きく、作業領域と時間がかさむ → 段 3 で適応縦帯 3 段リングバッファにより作業領域を σ = 250・Rgba でも約 11.2 MiB／処理に抑え、`mem_smoke`（24MP・σ=250）とレベル 2・等倍保存の時間を確認した（§19.10・ADR-254）。

### 19.10 段の記録

**段 1（土台と表の操作）**（2026-12-18。ADR-252）：

- **部品**：`imaging::linear`（線形光の行き来。`srgb_to_linear`・8／16 ビットの `dec` と `enc` の表・`encode`）をリサイズから値を変えずに切り出した（リサイズのゴールデン・単体テストはそのまま通る）。`imaging::lut`：R・G・B の表（`Luts::build`。4,096 項目ずつ `par_blocks` で作る。3 つのチャンネルが同じ関数なら 1 つを共有）、表の項目の作り方 2 つ（`quantize`：`⌊clamp(y)·M + 0.5⌋`、`linear_entry`：`encode(f32(f(f64(dec[c]))))`）、適用方法（`apply`：表、`apply_with`：画素ごとの関数。段 2 の色を混ぜる操作も使う）。グレーは (v, v, v) を入れて R を書くか、広げた形式に R・G・B を書く。Indexed8 はパレットの色に適用し、範囲の描画では入力のタイルを継いでからパレットを替える。
- **操作の共通**（`ops::adjust`。`Adjust` の型）：恒等の引数は入力をそのまま返し（中止は確認する。E24 が見つけた）、`effect` は空、`numeric_for` は `Exact`（その例のゴールデンは `*` で、すべてのターゲットで照合する）。恒等でない引数は、表を超越関数で作る露出・トーン・レベル・カーブが `Float`（ゴールデンはターゲットごと）、整数だけの反転・ポスタリゼーション・しきい値はいつも `Exact`。8 ビットの画素に書く値は 255 以下を確認する（超えたら `Internal`。表は作るときにも確認する。段 2 の色を混ぜる操作も同じ経路を使う）。引数のない項目は既定値（`#[serde(default)]`。`audio.compress` と同じ。未知の項目は拒否する）。範囲は `Same`、`apply_region` は同じ適用方法でタイルを選ぶだけ、プレビューのレベルは `Scaled`（引数はそのまま）。`work_bytes` は申告しない（表は 16 ビットでも 3 × 128 KiB で値の数倍にならない）。
- **凍結した値**：トーンのピークの高さ a = 0.75（`tone::SH_GAIN`）と白・黒の幅 0.25（`ENDPOINT_RANGE`）は計画の案のまま凍結した（2026-12-18 に利用者がエディタで実際の写真に適用し、±50・±100 で見比べて、案のままでよいと確認した）。トーンの各段は引数が 0 ならスキップする（式の上でも恒等。冪で値がずれないように）。レベルは γ = 1 と x = 0 で冪をスキップし、既定のチャンネルは恒等として適用しない。カーブの区間の値は両端の y の間に切る（浮動小数の誤差ではみ出さないため。式の上では収まる）。区間は x の小さい順に探す（点は 16 まで）。
- **引数の種類**：`ParamKind::Levels`（`{inBlack, inWhite, gamma, outBlack, outWhite}`。範囲は読み込みで見る：`ops::adjust::levels::out_of_range`）・`ParamKind::Curve`（`[[x, y], …]`。`curves::out_of_range`。型の確認は配列）・`Unit::Ev`。E53 の表には `free` として載せた（§19.1）。フロントの欄は、レベルが 5 つの小数の欄（ない項目は既定値で埋めて送る。`LevelsParam`）、カーブは点の数だけ（点を動かす欄は段 7）。「操作を追加」の分類に「画像の調整」を足した（画像の変換の次）。
- **実測**（M4 Max・release。`tests/bench_preview.rs` の `bench_adjust_param_change`。24MP の写真に 露出 → トーン → レベル（R も変える）→ カーブ → ポスタリゼーション のチェーン、1 つの引数を変えて描き直す。エンジンの中、p50／p95 ms、3 スレッド。load average 9.8〜19.6 の中で測った）：

| 深さ・段 | 先頭（露出）を変える＝チェーンの 5 つを描き直す | 最後（ポスタリゼーション）だけ |
|---|---|---|
| 8 ビット・段 2 | 3.50／3.58 | 0.75／0.81 |
| 16 ビット・段 2（表を作る時間を含む） | 8.91／9.61 | 1.07／1.13 |
| 8 ビット・段 1 | 13.43／13.54 | 2.72／2.91 |
| 16 ビット・段 1 | 22.72／24.54 | 3.75／4.03 |
| 8 ビット・レベル 0（等倍。参考） | 53.0（最大 57.8。10 回） | 10.6 |
| 16 ビット・レベル 0（等倍。参考） | 75.7（最大 77.3。10 回） | 14.4 |

  24MP のレベル 2 は、16 ビットの 5 つのチェーンでも NFR-11 のエンジンの中（p95 25 ms）に収まる。16 ビットの表（65,536 項目）を作る時間は、1 つの操作で 1〜2 ms ほど（レベルで R も変えると 3 つの表）。4・16 スレッドの値はベンチの出力に出る。

**段 2（色の調整）**（2026-12-18・定数確定 2026-12-19。ADR-253）：

- **部品**：`ops::adjust::mix`（画素ごとに色を混ぜる関数を `lut::apply_with` で適用する。入力は画素ごとに `v = c/M` を割って求め（`c/M` を表で引く形も試したが、16 ビットでは表が大きくてかえって遅かった）、出力は `⌊clamp(y)·M + 0.5⌋`（`lut::quantize`））、輝度 `luma_f`（`0.2126·r + 0.7152·g + 0.0722·b` を左から足す）、明度 `lighten`。グレーのまま描くときは (v, v, v) を入れて R を書く（段 1 と同じ経路）。
- **式の凍結の細目**：
  - ホワイトバランス：倍率 `f_c = g_c / n` を先に求め、表の項目は `encode(f32(min(dec[c]·f_c, 1)))`（チャンネルごとに別の表）。0 の引数は冪をスキップして利得 1。
  - 色相彩度明度：色相は度を `h·π/180` にして `math::cos`・`sin`。`H_ij = L_ij + cos h·(I_ij − L_ij) + sin h·S_ij`、`Sat_ij = L_ij + s·(I_ij − L_ij)`、積 `M = Sat·H` の (i, j) は k = 0, 1, 2 の順に左から足す。画素は各行を左から足して [0, 1] に切り、明度を適用する。色相 0・彩度 0 の行列は単位の行列（色相・彩度がどちらも 0 なら掛けない）。色付けは `clamp(Y)` に明度を適用して明度とし（f64 の Y が丸めで 1 を超えないよう切る）、HSL → RGB の `(n + h/30) mod 12` は 12 以上なら 12 を 1 度引く（h は 0〜360 なので 0〜20。引き算は丸めない）。
  - 自然な彩度：`s = max − min`（`math::max`・`min`）、F_max は最大と最小のチャンネルだけで `min((1 − Y)/(max − Y), Y/(Y − min))`（Y より大きい・小さいときだけ。浮動小数の引き算・割り算は単調なので、すべてのチャンネルの上限の最小とビット単位で同じ。単体テストで 10 万組を照合した）。
  - カラーバランス：`Δ_c = k_b·(w_s·t_s,c + w_m·t_m,c + w_h·t_h,c)`（この順）。輝度を保つときは `Y′` を足したあと・切る前の値で求め、`Y − Y′` を 3 つに足す。
  - チャンネルミキサー：係数は行の値 / 100、`m_r·v_r + m_g·v_g + m_b·v_b + k` を左から。モノクロは `gray` の行を 3 つに使う（R・G・B は同じ値）。
- **恒等と形式**：恒等の引数は色相彩度明度の調整のモードで 3 つが 0（色付けは彩度 0 でも輝度の灰色になるので恒等にしない）、ミキサーの色のモードの単位の行（隠れたグレーの行は見ない）、カラーバランスの 9 つが 0（輝度を保つかによらない）、ホワイトバランス・自然な彩度の 2 つが 0。恒等でない引数はどれも `Float`（ゴールデンはターゲットごと）。グレーの入力は、ホワイトバランス・カラーバランス・色付け・ミキサーの色のモードで RGB に広げ、ほかはグレーのまま（§19.1）。
- **定数**：ホワイトバランスの k_t = 1・k_g = 0.25、カラーバランスの k_b = 0.3（`white_balance::K_T`・`K_G`・`color_balance::K_B`）は計画の案のまま凍結した（2026-12-19、利用者の決定）。±100 で動く R/B は 2^(±2k_t) 倍：k_t = 0.5 で 2 倍、1 で 4 倍、1.5 で 8 倍。補正なしの白熱灯（標準光源 A）の線形光の R/B は約 7.9 倍なので k_t = 1 の 1 つでは修正しきらないが、1 目盛りの細かさを優先し、極端なかぶりは必要なら重ねる前提で k_t = 1 に確定した。
- **引数の種類**：`ParamKind::MixerRow`（`{r, g, b, constant}`。4 つとも欠かせない。範囲は読み込みで見る：`channel_mixer::out_of_range`）。E53 の表には `free`。行そのものを欠いた引数は行ごとの既定。色相彩度明度・チャンネルミキサーのモードは列挙で、モードの引数を表示の条件で出し分ける。フロントの欄は、ミキサーの行を 4 つの % の欄（レベルの欄と同じ部品 `NumberGroupParam`。ない項目は既定値で埋めて行全体を送る）。
- **プレビューのレベルの近さ**（E32 の `preview_approximates`。レベル 1・2 の最大の差）：ホワイトバランス 7〜9・色相彩度明度 35〜36・色付け 15〜17・自然な彩度 52〜62・カラーバランス 9・チャンネルミキサー 7〜8（PSNR 41.0〜55.9 dB）。自然な彩度は F_max で色ごとに倍率が変わる部分で差が大きい。
- **実測**（M4 Max・release。`tests/bench_preview.rs` の `bench_color_param_change`。24MP の写真に 露出 → トーン → カーブ → ホワイトバランス → 色相彩度明度 → 自然な彩度 → カラーバランス → チャンネルミキサー の 8 つのチェーン、1 つの引数を変えて描き直す。エンジンの中、p50／p95 ms、3 スレッド。計測の開始の 1 分の load average 3.7）：

| 深さ・段 | 先頭（露出）を変える＝8 つを描き直す | 色相彩度明度から後ろの 4 つ | 最後（チャンネルミキサー）だけ |
|---|---|---|---|
| 8 ビット・段 2 | 17.75／18.32 | 14.17／14.76 | 1.97／2.07 |
| 16 ビット・段 2 | 21.71／22.14 | 14.48／15.24 | 2.18／2.24 |
| 8 ビット・段 1（参考） | 68.18／71.28 | 55.28／56.13 | 7.62／7.80 |
| 16 ビット・段 1（参考） | 75.39／76.51 | 57.48／57.94 | 8.61／8.84 |

  24MP のレベル 2 は、16 ビットの 8 つのチェーンでも NFR-11 のエンジンの中（p95 25 ms）に収まる。余裕は約 3 ms なので、段 3 でビネットを足した典型のチェーン（§19.9）を再計測する。段 2 で 1 つの操作が足す時間（p50 の差。8 ビット）は、自然な彩度が約 6 ms でいちばん長く、色相彩度明度が約 3 ms、カラーバランスが約 3 ms、チャンネルミキサーが約 2 ms、表の操作は 1 ms 前後。段 1（拡大して見るとき）は 1 つのチェーンに色を混ぜる操作を重ねると 25 ms を大きく超える。

**段 3（効果）**（2026-12-19。ADR-254）：

- **部品と描き方**：
  - `Reach::Neighborhood { rx, ry }`（`render::region`）：サイズに依らず（`Dim::AtMost` でも動作）矩形を上下 ±ry・左右 ±rx だけ対称に拡大し、u32 あふれ時は `Rects::whole()` へ保守的にフォールバックする。
  - `ops::filter::blur_core`（`filter.gaussian_blur` と `filter.unsharp_mask` で共有）：乗算済み固定小数 `2^24`（`u32`）・和 `u64`（乗算逆数による厳密一致除算）。端の画素の延長は入力の段で行い、ボックスぼかしの 3 回は延長した値へそのまま適用する（偶数の `d` の左右半画素寄せが端でも打ち消し、`σ = 2` の境で本物のガウスと連続し、窓・バンドの分け方に依らない）。実支持半径 `r ≤ 64` は 1 タイルごと、`r > 64` は要求タイルのみで構成した最大 2 タイル列（512 px 幅）の縦帯に分け（`Raster::from_ready_tiles`）、縦方向は 3 段の流しリングバッファ（最大 σ=250・Rgba でも 1 処理あたり 11,702,272 B = 約 11.2 MiB、画像高さに依らない）で処理する。冒頭で `pick` 格子・`base` の寸法・形式と中止を検証し、`work_bytes` を両操作で申告し、大型確保は `try_reserve_exact` で失敗時に `Limit` を返す。
  - `imaging::linear::Tables::encode`：8 ビットは 4,096 バケット（8 KiB）、16 ビットは 1,024 分割の区分線形推定表（4 KiB）＋ `enc` 照合で、全 `f32` 値（しきい値 ±1 ULP・特殊値・100 万点）について `encode(l, &t.enc)` とビット単位で一致する高速化を入れた。
  - `filter.vignette`：列・行ごとの `|u|^p`・`|w|^p` 表を事前計算し、滑らか補間は仕様式どおり真の除算 `(d - e0) / (e1 - e0)` を使い、`s ≤ s_lo`（`e = 0` で入力コピー）・`s ≥ s_hi`（`e = 1`）の安全余裕 `1e-12` による短絡で素朴式とビット単位で一致する（`feather = 17`・`33` 等の非 2 冪を含む）。
  - `filter.noise`：`K = 1_859_775_393`（`0x6ed9_eba1`）、`rng_at(seed, y, x·k)` を行区間の先頭で 1 回作って順に読む。極小 `amount > 0`（プレビューの粗いレベル等で量子化振幅 `A == 0` になる場合やサブノーマル値が `preview_params` で 0 に落ちるのを `scale_positive` で防ぐ場合を含む）でも推論どおり形式を広げて返す。
  - 警告：`ColorSpaceAssumed` は段 1・2（露出・ホワイトバランス）とそろえて段 3 では出さず、段 6（§19.6）で一括して見直す。
  - UI：「操作を追加」の分類に「画像の効果」（`filter`）を「画像の調整」の直後に追加（`opsCatalog.ts`・`ja.ts`・`bindings.ts`）。
- **凍結した定数**（2026-12-19、利用者の決定）：ビネットの `m0 = 0.4〜1.4`・`f0 = 0.05〜1.5`・`p = 2 + 6|r|`、ノイズの標準偏差 `0.25·amount/100`・`K = 1_859_775_393`（`0x6ed9_eba1`）、ぼかしの固定小数 `2^24`・本物のガウスとの境 `σ = 2.0` はすべて計画（§19.4）の案のまま凍結した。
- **プレビューのレベルの近さ**（E32 の `preview_approximates`・`preview_noise_matches_stddev`。段 1・2）：
  - ガウスぼかし（r=8・r=3）：最大の差 3〜6、PSNR 46.7〜54.1 dB。
  - アンシャープマスク（amount 120・r=4）：最大の差 26、PSNR 44.5〜46.4 dB。
  - ビネット（amount −60 r=0・amount +50 r=−60）：最大の差 1、PSNR 56.5〜57.5 dB。
  - ノイズ（amount 32、mono / color）：標準偏差の相対誤差 0.39〜0.65%（段 1：10.19 vs 10.14 / 10.17 vs 10.13、段 2：5.10 vs 5.08 / 5.10 vs 5.06）。
- **メモリの煙の実測**（M4 Max・release。`kura-devtools` の `mem_smoke`、3 スレッド、`bound = est × 1.25 + 4 MiB`）：
  - `jpeg-blur-unsharp-png`（1536×1024・σ=100 ぼかし → r=100 アンシャープ → PNG fast。常時ケース）：読む 9.2 MiB（見積もり 18.0）・通し実測 **23.7 MiB**（見積もりピーク 48.2 MiB：描く 23.7・書く 20.0・持ち越し 13.5＋14.7・基準 2.4 MiB）。
  - `jpeg-24mp-blur250-jpeg`（24MP Rgb8・σ=250 → JPEG）：読む 138.5 MiB（見積もり 274.7）・通し実測 **209.5 MiB**（見積もりピーク 643.1 MiB：描く 162.4・書く 412.0・持ち越し 206.0＋25.1・基準 2.4 MiB）。
  - `jpeg-24mp-rgba-blur250-png`（24MP Rgba8・σ=250 → PNG fast）：読む 138.4 MiB（見積もり 274.7）・通し実測 **276.7 MiB**（見積もりピーク 589.3 MiB：描く 285.3・書く 258.3・持ち越し 206.0＋125.0・基準 2.4 MiB）。
- **実測：効果単体（24MP・レベル 2、3 スレッド、p50／p95 ms）**（M4 Max・release。`tests/bench_preview.rs` の `bench_filter_effects`。`Est16`＋ビネット真の除算適用後、load average 5.36）：

| 効果 | 8 ビット・段 2（3 スレッド） | 16 ビット・段 2（3 スレッド） | 備考 |
|---|---|---|---|
| ガウスぼかし σ=2 | 5.56／6.10 | 13.08／13.55 | NFR-11（25 ms）内 |
| ガウスぼかし σ=50 | 8.45／8.88 | 16.35／16.89 | NFR-11 内 |
| ガウスぼかし σ=250（段 2 で 62.5） | 8.77／9.26 | 16.56／17.27 | `rgba8` も 10.84／11.49 ms（すべて NFR-11 内） |
| アンシャープマスク r=1 | 3.71／4.27 | 3.61／3.75 | NFR-11 内 |
| アンシャープマスク r=20 | 6.59／6.96 | 6.36／6.70 | NFR-11 内 |
| アンシャープマスク r=250 | 8.83／9.04 | 7.51／8.32 | NFR-11 内 |
| ビネット（`roundness = 0`） | 5.51／5.76 | 13.03／13.59 | NFR-11 内（4 thr：4.16／4.94・9.70／11.83 ms） |
| ビネット（`roundness = -50`, `feather = 50`） | 17.81／21.20 | 29.86／36.72 | `pow(s, 1/p)` 経路。8 bit は NFR-11 内、16 bit は 3・4 thr（24.09／29.73）で 25 ms 超（16 thr は 10.05／10.48 ms）。式を変えず受け入れ（下） |
| ビネット（`roundness = -50`, `feather = 100`） | 22.14／22.43 | 39.05／47.81 | 全面フェザー＋負の丸さ（最悪ケース）。8 bit は NFR-11 内、16 bit は 4 thr 29.34／29.74・16 thr 11.43／13.93 ms。式を変えず受け入れ（下） |
| ノイズ（モノクロ） | 5.80／6.38 | 5.82／6.35 | NFR-11 内 |
| ノイズ（カラー） | 14.02／15.12 | 15.91／19.02 | NFR-11 内 |

- **実測：§19.9 典型のチェーン（24MP・レベル 2、3／4／16 スレッド、p50／p95 ms）**（M4 Max・release。`tests/bench_preview.rs` の `bench_typical_chain_m19`。`Est16` 適用後・load average 7.17。ビネットの滑らか補間を真の除算 `/ span` に統一する前の計測だが、上の単体表で影響が誤差範囲内と確認済み）：

| 深さ・チェーン・編集操作 | 3 スレッド | 4 スレッド | 16 スレッド |
|---|---|---|---|
| 8 ビット・典型 6 チェーン（`r=0`）・先頭（露出） | 16.87／17.58 | 13.35／13.73 | 5.25／8.81 |
| 8 ビット・典型 6 チェーン（`r=0`）・末尾（ビネット） | 5.10／5.19 | 3.80／4.49 | 1.58／1.64 |
| 8 ビット・典型 6 チェーン（`r=-50`）・先頭（露出） | 28.38／34.13 | 22.49／26.86 | 8.93／10.36 |
| 8 ビット・参考 9 チェーン（`r=0`）・先頭（露出） | 25.69／27.59 | 17.28／18.12 | 7.10／7.97 |
| 16 ビット・典型 6 チェーン（`r=0`）・先頭（露出） | 27.56／28.63 | 20.33／22.63 | 8.93／9.84 |
| 16 ビット・典型 6 チェーン（`r=0`）・末尾（ビネット） | 13.20／15.10 | 9.81／11.64 | 4.00／4.30 |
| 16 ビット・典型 6 チェーン（`r=-50`）・先頭（露出） | 46.02／51.40 | 34.21／39.85 | 14.86／15.98 |
| 16 ビット・参考 9 チェーン（`r=0`）・先頭（露出） | 34.95／35.73 | 27.40／29.29 | 12.34／12.90 |

  **NFR-11 の判定と受け入れ**（2026-12-19、利用者の決定。ADR-254・requirements.md の NFR-11 の注）：8 ビットの全効果単体（大半径ぼかし `σ=250` 8.77／9.26 ms・`rgba8` 10.84／11.49 ms・最悪ケースのビネット `r=-50 ft=100` 22.14／22.43 ms を含む）と典型 6 チェーン（`r=0`、先頭変更 16.87／17.58 ms）、および 16 ビットの大半径ぼかし `σ=250`（16.56／17.27 ms）・アンシャープ・ビネット `r=0`・ノイズ単体はすべて 3 スレッドで NFR-11（25 ms）内を達成した。一方、25 ms を超える 2 条件（① ビネット `roundness < 0` の超楕円 `math::pow(s, 1/p)` 経路［16 ビット単体 3 スレッド p95 36.72〜47.81 ms、`r=-50` を含む典型 6 チェーンの先頭変更 8 ビット 34.13 ms・16 ビット 51.40 ms］、② 16 ビット典型 6 操作チェーン（`r=0`）の先頭変更 3 スレッド p95 28.63 ms［4 スレッドでは 22.63 ms、末尾ビネット変更は 3 スレッドでも 15.10 ms］）は、決定的な式や精度を変えず、実測と理由を記録して受け入れる。

- **実測：24MP 等倍保存の描画時間（§19.9。レベル 0、p50／最大 ms、5 回）**（M4 Max・release。`tests/bench_preview.rs` の `bench_filter_save_24mp`。`Est16` 適用後・load average 7.04。ビネット行は真の除算 `/ span` 統一前の計測だが単体表で影響が誤差範囲内と確認済み）：

| 24MP 等倍・操作 | 3 スレッド | 4 スレッド | 16 スレッド |
|---|---|---|---|
| 8 ビット ガウスぼかし σ=50 | 165.4／167.0 | 137.5／138.3 | 76.8／80.7 |
| 8 ビット ガウスぼかし σ=250 | 209.9／213.1 | 171.1／171.6 | 91.1／96.1 |
| `rgba8` ガウスぼかし σ=250 | 266.2／269.6 | 212.8／214.9 | 106.8／115.7 |
| 16 ビット ガウスぼかし σ=250 | 367.8／374.3 | 295.9／298.0 | 147.7／150.5 |
| 8 ビット アンシャープマスク r=50 | 146.1／147.5 | 125.2／130.4 | 64.8／67.0 |
| 8 ビット アンシャープマスク r=250 | 198.8／201.3 | 164.9／168.7 | 83.3／95.3 |
| 8 ビット ビネット（`r=0`） | 115.3／116.5 | 107.2／111.2 | 53.2／56.7 |
| 8 ビット ビネット（`r=-50`） | 308.6／310.0 | 241.1／302.8 | 98.6／106.1 |
| 8 ビット ノイズ（モノクロ） | 124.4／125.5 | 108.5／111.9 | 57.2／58.7 |
| 8 ビット ノイズ（カラー） | 256.2／257.0 | 212.2／214.9 | 95.0／109.4 |

**段 4（任意の角度の回転）**（2026-12-19。ADR-255）：

- **部品と実装**：
  - `ParamSpec.hidden: bool`（`op.rs`、`spec(…).hidden()`）：画面・詳細・要約に出さない内部固定引数のフラグ。`conformance.rs` で `hidden` 引数が `visible` を持たず他引数の条件先にもされないことを検査し、`param_origin.rs`（E53）に `ParamKind::Size => Origin::Source`、`ParamSchema::check_ranges` に `Size` の `COORD_LIMIT` 検査を追加した。
  - `Reach::Rotate { angle, radius, clamp_edge, in_size, out_size }`（`render::region`、`maps_positions() == true`）：逆写像は 4 隅逆回転＋`±(R + 1)` 拡張（`clamp_edge == true` は完全外タイルでも 1 px 端範囲を保持）、順写像は `clamp_edge == true` かつ入力 4 辺接触時に出力全体フォールバック、非接触時は入力座標系で `±(R + 1)` 拡張後に順回転＋出力側丸め余裕 `±1` でクリップ。
  - `image.rotate` v1（`ops/image/rotate.rs`）：90° 倍数は整数配置（`0°` `size: None` はタイル共有恒等、`±180°` 全 `canvas` と `±90° expand`［`size: None`］は `image.rotate90` と完全等価、その他 90° 倍数は `geom::anchor_offset(outer, inner, 1)` で中心揃え）。任意角は `lanczos3` 折り返し加法定理（`f >= 1.0` 正規化、`f > 0.5` の `g = 1 - f` 反転、`g ≤ 1e-15` の 1 点収束）と線形光乗算済み畳み込み（横→縦 `f32`、`Tables::encode`）。形式特化のデコード／エンコードと、タイル単位・画素単位の内部高速パスおよび完全透明外周スキップ（ビット完全一致を単体テスト・ゴールデンで確認）を入れた。
  - `Dim::AtMost` 入力の `crop` 非単調性には保守推論 `Dim::AtMost(w.max()) × Dim::AtMost(h.max())`（`apply` で `clamp(1, W/H)`）、極端アスペクト比 `expand` には `apply`/`apply_region` 冒頭の `cx.limits.check`、小入力＋大 `size` にはクランプ後有効矩形のみの `try_reserve_exact` 確保で防御。
  - 警告：`ColorSpaceAssumed` は段 1〜3 とそろえて段 4 では出さず段 6 で一括見直し。
  - UI（最小欄）：`src/ipc/bindings.ts` 更新、`opsCatalog.ts` の `isParamVisible` で `spec.hidden` を除外、`OpsPanel.tsx` で表示引数に含まれない `i.param` の検証エラーをノードの `role="alert"` に表示（非表示引数エラーの無音消失を防止）、`src/i18n/ja.ts` で `image.rotate90` を「90° 回転」、`image.rotate` を「傾き・回転」とした。傾きの提案（Vision）は段 5／段 7 以降へ送った。
- **プレビューのレベルの近さ**（E32：`tests/preview.rs` の `preview_approximates`・`preview_rotate_approximates`。`Photo 640×424`、段 1・2）：
  - `crop/bilinear`（12.5°、`491×325`）：最大の差 27〜30、PSNR 40.2〜41.3 dB。
  - `crop/lanczos3`（12.5°、`491×325`、段 1 以上は `bilinear`）：最大の差 31〜32、PSNR 39.9〜40.3 dB（等倍高さ `325 ≡ 1 (mod 4)` の `ceil` 端数とフィルタ切替の合算）。
  - `keep`（−18.5°、`640×424`、乗算済み RGB＋α）：`bilinear` 差 23〜25・PSNR 45.4〜47.3 dB、`lanczos3` 差 28〜29・PSNR 44.7〜45.0 dB。
  - `expand`（15.0°、`728×576`、乗算済み RGB＋α）：`bilinear` 差 25〜27・PSNR 47.0〜48.6 dB、`lanczos3` 差 25〜31・PSNR 46.2〜46.4 dB。
- **メモリの煙の実測**（M4 Max・release。`kura-devtools` の `mem_smoke`、3 スレッド、`bound = est × 1.25 + 4 MiB`）：
  - `jpeg-rotate-lanczos3-png`（1536×1024・17.5° `expand` `lanczos3` → PNG fast。常時ケース）：読む 9.1 MiB（見積もり 18.0）・通し実測 **14.1 MiB**（見積もりピーク 51.5 MiB：描く 21.8・書く 30.5・持ち越し 13.5＋7.6・基準 2.4 MiB）。
  - `jpeg-24mp-rotate-crop-jpeg`（24MP Rgb8・15.0° `crop` `lanczos3` → JPEG）：読む 138.4 MiB（見積もり 274.7）・通し実測 **143.1 MiB**（見積もりピーク 469.4 MiB：描く 113.7・書く 255.8・持ち越し 206.0＋7.6・基準 2.4 MiB）。
  - `jpeg-24mp-rotate-expand-png`（24MP Rgb8・15.0° `expand` `lanczos3` → PNG fast）：読む 138.4 MiB（見積もり 274.7）・通し実測 **183.5 MiB**（見積もりピーク 571.1 MiB：描く 217.4・書く 357.5・持ち越し 206.0＋7.6・基準 2.4 MiB）。
- **実測：24MP 回転プレビュー（レベル 2・レベル 1、p50／p95 ms）**（M4 Max・release。`tests/bench_preview.rs` の `bench_rotate_preview_24mp`。12.5° ↔ 12.7° ドラッグ、load average 6.91）：

| 深さ・段・回転 | 3 スレッド | 4 スレッド | 16 スレッド | 備考 |
|---|---|---|---|---|
| 8 ビット・段 2・`crop` `lanczos3`（→`bilinear`） | 6.18／8.32 | 4.30／5.40 | 2.18／2.48 | NFR-11（25 ms）内 |
| 8 ビット・段 2・`crop` `bilinear` | 6.53／9.24 | 4.32／5.41 | 2.09／2.44 | NFR-11 内 |
| 8 ビット・段 2・`crop` `nearest` | 1.24／1.61 | 0.92／1.09 | 0.50／0.59 | NFR-11 内 |
| 8 ビット・段 2・`keep` `lanczos3`（→`bilinear`） | 9.06／9.40 | 7.23／7.72 | 2.66／2.79 | NFR-11 内 |
| 8 ビット・段 2・`expand` `lanczos3`（→`bilinear`） | 10.41／10.85 | 8.23／8.77 | 2.91／3.06 | NFR-11 内 |
| 16 ビット・段 2・`crop` `lanczos3`（→`bilinear`） | 11.45／15.75 | 8.91／10.80 | 3.84／4.16 | NFR-11 内 |
| 16 ビット・段 2・`crop` `bilinear` | 12.92／18.65 | 8.85／10.79 | 3.89／4.27 | NFR-11 内 |
| 16 ビット・段 2・`crop` `nearest` | 1.26／1.74 | 1.08／1.26 | 0.67／0.77 | NFR-11 内 |
| 16 ビット・段 2・`keep` `lanczos3`（→`bilinear`） | 17.78／18.64 | 13.99／14.48 | 5.33／5.71 | NFR-11 内 |
| 16 ビット・段 2・`expand` `lanczos3`（→`bilinear`） | 20.26／23.85 | 15.73／17.14 | 5.99／6.59 | NFR-11 内 |
| 8 ビット・段 1・`crop` / `keep` / `expand`（参考・10 回 p50） | 22.74 / 35.47 / 40.67 | — | — | `nearest`: 4.44 ms |
| 16 ビット・段 1・`crop` / `keep` / `expand`（参考・10 回 p50） | 44.97 / 70.56 / 80.66 | — | — | `nearest`: 5.16 ms |

  8 ビット・16 ビットとも全キャンバス（`crop`・`keep`・`expand`）・全フィルタで 3 スレッド NFR-11（25 ms）内を達成した。

- **実測：24MP 等倍保存の回転時間（§19.9。レベル 0、12.5°、p50／最大 ms、5 回）**（M4 Max・release。`tests/bench_preview.rs` の `bench_rotate_save_24mp`、load average 7.03）：

| 24MP 等倍・回転 | 3 スレッド | 4 スレッド | 16 スレッド |
|---|---|---|---|
| 8 ビット `crop` `lanczos3` | 307.5／308.5 | 239.5／254.5 | 95.4／97.2 |
| 8 ビット `keep` `lanczos3` | 498.2／499.2 | 383.7／385.6 | 181.5／210.6 |
| 8 ビット `expand` `lanczos3` | 590.4／596.3 | 448.4／458.6 | 200.5／208.4 |
| `rgba8` `expand` `lanczos3` | 593.7／598.4 | 479.4／494.0 | 200.2／201.7 |
| 16 ビット `crop` `lanczos3` | 438.5／439.9 | 364.1／393.8 | 142.2／143.1 |
| 16 ビット `expand` `lanczos3` | 848.9／857.8 | 660.0／668.3 | 306.6／307.5 |
| 8 ビット `crop` `bilinear` | 106.0／108.6 | 85.7／89.5 | 44.3／46.3 |
| 8 ビット `crop` `nearest` | 35.8／36.8 | 32.1／32.5 | 24.8／25.2 |

**段 5（ヒストグラムと自動補正）**（2026-12-19。ADR-256）：

- **部品と実装**：
  - `math::log2`（`crates/kura-engine/src/math.rs`）：`libm::log2` の決定的ラッパーを追加し、`frozen_bits` に `log2(3.0)`（`0x3ff9_5c01_a39f_bd68`）を凍結した。
  - `image.histogram` v1（`analysis/image/histogram.rs`、`Numeric::Exact`、`ACCEPTS = &[ValueKind::Image]`、`NoParams`、`estimate.bytes = 24_576`）：全 9 形式（グレーは R = G = B = Y、16 ビットは元の 16 ビット `a == 0` 除外＋`down16(v)` と `luma(down16(r), down16(g), down16(b))` で凍結、`Indexed8` はタイルごとの番号頻度 `[u32; 256]` をパレットの `a != 0` で畳んで未使用パレット除外・`Rgba8` 展開と完全一致）をタイル並列 `par_blocks` の `count_raster` で集計。表示用ヒストグラム向けに `PartialValue` の型バリアを保ちつつ 1 フレームの全タイル有効を確認して数える `count_partial` を公開した（解析キャッシュには登録しない）。ライブラリ取り込みの解析計画（`plan.rs`）には入れない。
  - 自動補正の純粋関数と操作（`ops/adjust/auto_levels.rs`・`ops/adjust/auto_white_balance.rs`）：
    - `auto_levels_params(&HistogramOutput, clip, per_channel) -> LevelsParams`（`u128` 万分率乗算＋飽和加算、`count == 0`・未発見・`b_hi <= b_lo` は恒等、`hist.count` を実参照）。
    - `auto_white_balance_params(&HistogramOutput, amount) -> WhiteBalanceParams`（ビン `8..=247` の `dec8` 線形平均、`white_balance::K_T`/`K_G` 共有、クランプ前の `t_T` から `t_U` を算出、凍結式 `(t * (amount / 100.0) * 100.0).clamp(-100.0, 100.0)`、非有限は `0.0`）。
    - `adjust.auto_levels` v1・`adjust.auto_white_balance` v1 は専用 `Signature`（`Lift::None`、`accepts: &[ValueKind::Image]`、`MetaAccess::Map`）とし、グレー入力は出力形式もグレーのまま維持する。`Op::reach` は `Reach::Global`（`auto_white_balance` は `amount == 0.0` またはグレー入力で `Reach::Same`・`Area::Empty`・`needs` 空、`numeric_for` は `amount == 0.0` のみ `Exact`・他は `Float`）。E26 対の表・`FAKES`・`EMPTY_PLAN`・`DIRECT_NG`・`current_ops_declare_the_current_analyses` をすべて配線した。
  - **プレビューのレベル（案 1 `Preview::ScaledFullAnalysis`）**：`render/{preview,mod,cache,area,delta,estimate}.rs` に単一継ぎ目 `seam_at`＋`PlannedNode::need_ports` を実装した。`run_node` は解決済み解析を `Op::apply` が受け取るレベル k の入力 `&ins[need.input]` に紐づけて `cx.preload` 登録しつつ `need_ports` がすべてレベル 0 であることを検査する（`Solved::same_value` 維持・キャッシュヒット時は等倍値不要）。`release_schedule` は `need_ports` も走査し、`region_needs`・`render_cached_inner`（`needed_for_outputs`）・`estimate.rs`（`render_stage`）は `SEAM_NODE`＋解析キャッシュヒット（`!verify_hits`）の高速パスで未キャッシュの等倍上流ノードを実行も過大計上もしない。`analysis_fingerprint`・`verify_hit`・`focus_pins`/`pin_before` はすべて等倍 `need_ports` の指紋で統一し、`delta.rs::same_frame` に `p.need_ports == n.need_ports` を追加した。`image_regional` は変えず、`LevelFallback::Analysis` は座標依存解析のために温存した。
  - **エディタ統合（`kura-core`・`src-tauri`・フロント）**：
    - ［自動］（A）は `Step::AutoAdjust { node }` として `edit_step` / `RequestQueue` に統合（`Editor::run` で rayon プール外から `admit_preview` を確保し、`outside_the_pools` を厳守）。入力 0 は解析キャッシュ → 入力直読み/`peek_value` → 部分計画の `render_area(&prefix_plan, ..., Area::All)` で取得（下流の `cache.last` や `focus` ピンを破壊しない）し、`Edit::SetParams` の 1 操作（Undo 1 操作）として確定する（`adjust.levels` は `master` のみ設定し `red`・`green`・`blue` を既定恒等へ戻す）。
    - 表示用ヒストグラムは IPC `edit_histogram(session, frame)`（`EditHistogramDto { rev, frame, r, g, b, y, count }`）を追加。`coarse_level_for_long_edge(full, 512)` で長辺 ≥ 512 px の最も粗いレベルを選び、段 7 の傾き提案とも共有できる内部基盤 `render_coarse_whole`（`CoarseTarget::{Output, NodeInput}`）が `render_area(..., Area::whole_frame(frame))` で描画しつつ `SEAM_NODE` の `cache.last` を `take_last`/`restore_last` で保護する。`Latest` は supersede せず自身のキャンセルを監視して中断時は `null` を返し、`State::histograms` に最大 8 件キャッシュする。フロントは `imageStore.ts` でアイドル時に取得し古い `rev`/`frame` を破棄、`ImageParts.tsx` で 1 枚の画像の `adjust.levels`・`adjust.white_balance` に［自動］ボタンを追加した（本格ヒストグラム UI と Vision 傾き提案は段 7 のモック承認へ送る）。
- **プレビューのレベルの近さ**（E32：`tests/preview.rs` の `preview_approximates`。`Photo 640×424`、段 1・2）：
  - `adjust.auto_levels`（`clip: 1.0, perChannel: false`）：最大の差 23 / 21、PSNR 50.0 / 48.0 dB（上限 32）。
  - `adjust.auto_levels`（`clip: 1.0, perChannel: true`）：最大の差 16 / 18、PSNR 53.2 / 52.7 dB（上限 32）。
  - `adjust.auto_white_balance`（`amount: 100.0`）：最大の差 13 / 11、PSNR 54.6 / 54.3 dB（上限 16）。
- **実測：24MP ヒストグラム解析・表示用ヒストグラム・レベル 2 自動補正（案 1）**（M4 Max・release。`tests/bench_preview.rs` の `bench_auto_adjust_preview_24mp`、load average 5.53 5.13 5.39、p50／p95 ms、上流変更のみ 10 回の p50／最大 ms）：

| 項目（24MP `Photo` 6000×4000） | 3 スレッド | 4 スレッド | 16 スレッド | 備考 |
|---|---|---|---|---|
| 8 ビット `image.histogram`（等倍） | 10.24／10.36 | 7.90／8.31 | 2.84／3.07 | 30 回 |
| 16 ビット `image.histogram`（等倍） | 13.21／13.40 | 10.02／10.28 | 3.74／4.15 | 30 回 |
| 表示用ヒストグラム `count_raster`（段 3: 750×500） | 0.20／0.26 | 0.20／0.20 | 0.16／0.21 | 30 回 |
| 8 ビット 段 2 `auto_levels` 引数変更（チェーン `exposure → auto → tone`） | 1.84／1.97 | 1.27／1.36 | 0.79／1.02 | NFR-11（25 ms）内 |
| 8 ビット 段 2 `auto_white_balance` 引数変更（チェーン `exposure → auto → tone`） | 1.82／1.93 | 1.44／1.55 | 0.77／0.95 | NFR-11 内 |
| 16 ビット 段 2 `auto_levels` 引数変更（チェーン `exposure → auto → tone`） | 3.10／3.50 | 2.33／2.48 | 1.41／1.61 | NFR-11 内 |
| 16 ビット 段 2 `auto_white_balance` 引数変更（チェーン `exposure → auto → tone`） | 5.17／5.36 | 3.70／3.79 | 2.37／3.25 | NFR-11 内 |
| 8 ビット 段 2 上流 `exposure` 変更 → `auto_levels`（記録） | 86.38／89.11 | 65.73／70.29 | 22.86／23.70 | 10 回（p50／最大）。NFR-11 対象外 |

  案 1 により、自動補正の引数ドラッグは 8 ビット・16 ビットとも 3 スレッドで p95 1.9〜5.4 ms と NFR-11（25 ms）を十分な余裕で達成した。一方、上流操作を変更すると等倍再描画＋等倍ヒストグラム＋`SEAM_NODE` 再縮小が走るため 3 スレッド 86.4 ms となり、§19.9 の計画どおり NFR-11 対象外として記録する。

**段 6（Display P3 の表示）**（2026-12-20。ADR-257）：

- **WKWebView 実機検証（`selftest` `P9`。macOS 26・`tauri://localhost`・CSP 有効）**：
  - `kura-devtools selftest-library` に自己完結生成の Display P3 v4 ICC 付き PNG（`[255, 0, 0, 255]`、`itemId = 4`）と `cICP` のみ PNG を追加し、`src/dev/selftest.ts` に `P9`（Probe A〜H）を実装して実機計測した（`pass: true`・`failed: []`・`unexpected: []`・`stayed: true`）：
    - Probe A（2D context / ImageData）：`ctxSpace = "display-p3"`, `imgDataSpace = "display-p3"`。
    - Probe B（双方向偽陽性排除）：P3 canvas 上で sRGB 赤 `rgb(255,0,0)` → `[234, 51, 35, 255]`、P3 赤 `color(display-p3 1 0 0)` → `[255, 0, 0, 255]`。
    - Probe C1（RGBA8 タイル経路 `createImageBitmap(ImageData('display-p3'))`）：`[255, 0, 0, 255]`（sRGB クランプなし。本番採用）。なお Probe C2b（`createImageBitmap(p3Canvas)`）は `[234, 51, 35, 255]` へクランプされることも確認し、この経路は使わない。
    - Probe C3（ブラシの仮描画 `putImageData` → `source-over`）：不透明 `[255, 0, 0, 255]`、半透明 `[128, 0, 0, 255]`。
    - Probe D1〜D3（`kura://` の `iCCP` / `cICP` P3 PNG）：`<img>`・`createImageBitmap(blob)` ともすべて `[255, 0, 0, 255]`。
    - Probe E（同一 canvas の初回ロック）：初回 `getContext('2d')` 後の `getContext('2d', { colorSpace: 'display-p3' })` は `"srgb"` にロックされる。
    - Probe F（CSS Color 4）：`color(display-p3 1 0 0 / 0.5)`・`linear-gradient(in display-p3 to right, ...)`・`to right in display-p3` すべて対応、`computedBg = "color(display-p3 1 0 0)"`。
    - Probe G（実エディタ E2E `/edit/{session}/{rev}/0/0/0/0`＋`.png`＋`image.convert(gray8)`）：`editOpen` → `colorSpace = "display-p3"`, `unmanaged = null`、本番 `loadTile` の RGBA8 タイル `[255, 0, 0, 255]`・PNG タイル `[255, 0, 0, 255]`、`gray8` 変換後 `graySpace = "srgb"`。
- **実装の要点**：
  - `crates/kura-engine/src/imaging/icc.rs`：`IccKind { Srgb, DisplayP3, GraySrgb, Other }`、符号付き `i32` `s15Fixed16Number`、`A2B0`〜`A2B2`・`B2A0`〜`B2A2`・`D2B0`・`B2D0` の CLUT 除外、`para` type 3/4（`crate::math::pow` のみ）・`curv`（O(1) 折れ線補間）、`mluc` 言語優先順位（`jaJP → ja* → enUS → en*`、デコード前枝刈り＋1,024 B 上限）、ChaCha8 2,000 件破損テスト、`fuzz_smoke.rs`＋`fuzz/fuzz_targets/icc.rs`。
  - 線形光 7 操作（`resize`・`exposure`・`white_balance`・`auto_white_balance`・`gaussian_blur`・`vignette`・`rotate`）を `ops::util::warn_assumed_linear` に統一し、`apply`・`apply_region`・`Lift::PerFrame`・`plan_level` すべてで `!has_srgb_transfer` のみ 1 回警告（`selection::frames` は引き続き `!is_srgb` を維持）。
  - `crates/kura-core/src/edit/editor/{view,mod,tile}.rs`・`src-tauri/src/commands/edit.rs`：`display_color_space(fmt, icc)` を `view` と `tile` で共有、`EditColorSpaceDto`・`EditUnmanagedColorProfileDto` を `bindings.ts` へ書き出し。
  - フロント（`tiles.ts`・`drawScene.ts`・`canvasController.ts`・`EditorCanvas.tsx`・`imageStore.ts`・`color.ts`・`ColorPicker.tsx`・`ToolSettings.tsx`・`ParamFields.tsx`・`OpsPanel.tsx`・`ImageParts.tsx`・`ja.ts`・`tileCheck.ts`）：初回ロック回避・`<canvas key={`${openId}:${colorSpace}`}>` 再マウント＆ドラッグ解除・既存タイル再接続時の `attach()` 同期描画・`colorSpaceEpoch` による旧色空間 bitmap 破棄＋`pump()` 再開・`ChunkSurfaces` 再生成・`in display-p3` グラデーション・保存を止めない非対応 ICC 警告欄（プリミティブ購読）を実装し単体テストを追加した。

**段 7（画面・比較・プリセット・水平提案）**（2026-12-20。ADR-258）：

- **Rust バックエンド（`kura-engine`・`kura-mac`・`kura-core`・`src-tauri`）**：
  - `kura-engine::doc::compose_at(base, recipe, at, ComposeOutput)` と `Plan::space_chain`（`Vec<SpaceLink>`）・`white_balance::solve_gray_point`（等倍 1 画素の線形 RGB から `temperature`/`tint` 逆算）・`rotate::inverse_point` を追加した。
  - `kura-mac`（`src/horizon.rs`・`swift/Sources/KuraMac/Horizon.swift`、`MacHorizonDetector`）に Apple Vision `VNDetectHorizonRequest` による水平線検出 FFI を実装し、macOS 26 実機テスト（傾斜画像で角度検出＋非水平画像で `None`）を通過した。
  - `kura-core::edit::editor`（`image_tools.rs`・`histogram.rs`・`view.rs`・`tile.rs`・`mod.rs`）に独立キャッシュ付き比較表示 `compare_view`（`/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}[.png]`、`ImageCompareMapping`）、`histogram` の `CoarseTarget::{Output, NodeInput}` 対応、`detect_horizon`、`Step::WhiteBalancePick`（`white_balance_pick_step`）、`Step::ApplyPreset`（`apply_preset_step`：`doc::compose_at`＋`Edit::Replace`）、`EditImageViewDto.nodes`（`build_node_infos`）、`RecipeSummaryDto.ops` を追加し、`src-tauri` IPC と `src/ipc/bindings.ts` へ配線した。
- **フロントエンド（`src/features/editor/**`・`src/features/recipes/SaveRecipeSheet.tsx`・`src/lib/keys.ts`・`src/styles/tokens.css`）**：
  - `OpsPanel.tsx` / `Editor.module.css` を画像・音声共通の**案 A（インライン・アコーディオン型）**へ刷新（上部固定・中央単一スクロール・下部固定、重複 `<h3>` 廃止、1 操作［リセット］、4px ポインタドラッグ 1 手並べ替え、`selectedBy === 'key'` 限定フォーカス移動）。
  - `src/features/editor/image/widgets/` に `HistogramBox`（`kura.editor.histogramOpen` 保持、折りたたみ時 IPC 抑止）と 6 種の専用部品（`CurvesEditor`＋`curvesMath.ts`・`LevelsEditor`・`ColorBalanceEditor`・`ChannelMixerEditor`・`WhiteBalanceEditor`・`RotateEditor`）を実装し、`paramSend.ts` の `cancelParamDrag()` へ全ドラッグを統合、M6（他点・他欄 `f64` 非再量子化）・M3（出力／ノード入力ヒストグラム独立管理・supersede 自動再試行）を徹底した。
  - `CanvasController`・`imageStore.ts`・`imageKeys.ts`・`ImageParts.tsx`・`EditorCanvas.tsx`・`ToolSettings.tsx` に非破壊ホールド比較（独立 `compareTiles`・軸ごと `scaleX`/`scaleY`・解除時 0 ms 復元・JIS `]`/`}` 厳密除外・`data-key-owner` キー保護）・WB スポイト（逆写像不能時の自動ノード入力切替）・回転 3×3 水平確認グリッド・形式拡張バッジ（`formatWiden.ts`）・分類 2 列 `AddOpPopover`・`PresetPopover`（レシピ見本モード非表示）・`SaveRecipeSheet` `presetDefaults` を実装した。
  - `docs/design/mockups/ImageAdjust.html` を案 A アコーディオン・ホールド比較一本化へ同期し、全フロントエンド単体テスト・lint・typecheck・format 検証を通過した。

**段 8（一括と締め）**（2026-12-20。ADR-259）：

- **一括加工通し E4 と事前チェック C6（`crates/kura-core/src/edit/batch_tests.rs`・`crates/kura-devtools/src/bench_app/batch.rs`）**：
  - `b18_m19_image_recipes_match_editor_e4`（B18）：M19 全 19 操作を含むレシピを `Rgb8`（暗暖・明寒）・`Rgba8`・`Gray8`・`Indexed8`・Display P3 ICC 付き・`Rgb16` の 7 アイテムへ一括適用（上書き・別名・編集済みアイテムのヘッドへの連結・一括 Undo）し、実エディタ保存との BLAKE3 バイト完全一致（E4）、Display P3 ICC 保持、アイテム別自動補正解析、シード付き `filter.noise` のスレッド数非依存決定性（1 vs 4 スレッド）を検証した。
  - `c6_m19_precheck_work_bytes_format_widening_and_skips`（C6）：`gaussian_blur(σ=250)`・`unsharp_mask(r=250)`・`image.rotate(15°, expand/crop, lanczos3)` の `Op::work_bytes` が `precheck(...).memory_peak` に反映されること（`rotate(expand, lanczos3) > rotate(expand, nearest)` および `rotate(crop, lanczos3) > exposure`）、狭い予算での成功／`TooLarge` 予測と実実行結果の完全一致、`Gray8 → Rgb8` 3 倍ディスク見積もり・`rotate(keep)`＋JPEG の `Loss::Alpha`・`auto_*` の音声／`Frames` `NotApplicable` スキップ予測一致を検証した。
  - `kura-devtools bench batch --adjust` を追加し、640×480 JPEG 100 件への M19 10 操作レシピ適用（3/4/16 スレッド 上書き 1,733 / 1,340 / 532 ms、別名 1,747 / 1,342 / 544 ms、後のジョブ 15 ms）と実エディタ保存 10 件の E4 完全一致を確認した。
- **ファズ網羅（`crates/kura-engine/src/testing/m19_args.rs`・`fuzz/fuzz_targets/m19_args.rs`・`crates/kura-engine/tests/fuzz_smoke.rs`）**：
  - M19 全 19 操作の構造化引数＋JSON 耐性ファズ `m19_args` を新設し（JCS 整数同値正規化を含む凍結範囲検証、2 回実行決定性、`apply == apply_region`、`plan_level(1)` 検証）、既存の `document`・`doc_parts`・`recipe` の種へ M19 調整・効果・回転・自動補正のチェーンを追加した。
  - リリースビルド長時間スモーク（`fuzz_smoke::long -- --ignored`）で `document`（2,536,366 回）・`doc_parts`（4,396,866 回）・`recipe`（3,093,308 回）・`icc`（64,567,670 回）・`m19_args`（515,699 回）の計 7,510 万回超を回し、crash・oom・timeout 0 件を確認した。
- **ベンチマークと NFR-27 確定（`crates/kura-devtools/src/bench_edit/adjust.rs`・`crates/kura-engine/src/testing/bench.rs`・`crates/kura-devtools/src/mem_smoke.rs`）**：
  - `bench_edit::adjust` に §19.9 の全プレビュー（初期値非交差スイープ、16 ビット `levels` `widen() == true` 65,536 × 3 LUT 毎回再構築、`photo-auto-levels-upstream` の `OUT_OF_SCOPE_AUTO_UPSTREAM` 記録）と NFR-27 保存増分（巡回実行・純描画／符号化時間と符号付き差 `delta_signed_p50_ms` の内訳付き）および NFR-16 決定性照合を組み込み、`mem_smoke` に 24MP `jpeg-24mp-m19-chain-auto-jpeg`（通し実測 208.2 MiB・見積 686.6 MiB）を追加した。
  - M4 Max リリースビルドの静穏回（3 スレッド・`load < 8.0`）実測に基づき、利用者の承認を経て **NFR-27** を `blur σ=50` ≤ 200 ms・`blur σ=250` ≤ 250 ms・`rotate 12.5° crop Lanczos3` ≤ 350 ms として `docs/requirements.md` と `TARGETS` に凍結した（詳細は `docs/architecture.md` §13「M19 の実測」）。
