# 編集（操作エンジン）

画像・音声の編集の正本です。実装は `crates/kura-engine`（M10）と、それを使う `kura-core`・`kura-mac`・`src-tauri`（M11 以降）。
エディタ（M12・M13）、一括加工（M14）、素材の表示の解析（M11）、持ち出しの変換（M15）、音声の EQ・ダイナミクス・スペクトル（M17・M18。§18）は、すべてこのエンジンの上に作ります。
実装と食い違ったら、勝手に仕様を変えずに、この文書の更新案を出します（CLAUDE.md）。

## 1. 目的と範囲

- 対象は画像と音声。動画の編集は対象外（ADR-133）。ただし動画を「中身を展開しない値」として後から足せる形にしておく（§15）。
- 今後の操作・形式・機能の追加に耐える土台にする。そのために、次の 3 つを最初から約束する。
  1. **決定性**：同じ文書と同じ元からは、いつでも同じ結果ができる（§8）。
  2. **版の契約**：操作を直しても、保存済みの文書の結果は変わらない（§8.4）。
  3. **局所性**：操作を 1 つ足すのに触るファイルは 1〜2 個（§7.3）。
- エディタとの通信で送るのは文書（操作の列）だけ。画素・波形の実体は IPC で送らず、Rust が描いて `kura://` で配る（CLAUDE.md の「メディアを IPC で送らない」）。

## 2. 用語

| 用語 | 意味 |
|---|---|
| 文書（Graph） | 元に当てる操作のノードの並び。JSON で保存する |
| ノード（Node） | 操作 1 つ。操作の名前・版・引数・入力・種を持つ |
| 操作（Op） | `image.crop` のような処理の種類。版を持つ |
| 解析（Analysis） | `image.alpha` のような、値から事実を求める処理。版を持ち、結果は正規の形。操作が申告して使うこともある（§11） |
| 元 | アイテムを最初に取り込んだときのファイル。編集しても変えない |
| 今 | アイテムの今のファイル（`items.hash`）。編集していなければ元と同じ |
| 版 | 保存した 1 回分。元に対する文書と、その出力のハッシュなどを持つ |
| 値（Value） | 操作の入出力。画像・フレームの列・音声・クリップの列（レイヤーは値にせず文書で表す。§5.1） |
| 形（Shape） | 値の型と大きさ。描かずに推論できる |
| ダイジェスト | 値をエンコードする前の中身の BLAKE3（§8.6）。`render_hash` とも呼ぶ |
| 固定のコーデック | Kura のバイナリに入っていて、版を固定した読み書き（§9） |
| アンカー | macOS・ffmpeg でしか読めない元を、読み取った結果のまま可逆形式で残したもの（§9.4） |
| レシピ | 名前を付けて保存した文書。一括加工で使う（M14） |
| セッション | エディタで 1 つのアイテムを開いているあいだの状態と、取り消しの履歴 |

## 3. 全体の構成

```text
kura-engine（OS・DB・Tauri を知らない。Linux でもテストが通る）
  doc/       文書の型・読み込み・正規の符号化・スキーマの移行
  value/     画素（CoW のタイル）・音声（チャンネルごとの Arc<Vec<f32>>）・メタデータ
  shape      形と推論
  op, ops/   操作の trait・登録・各操作（image/ sprite/ paint/ palette/ audio/ meta/）
  paint/     描画の規則（筆・塗りつぶし・点の列）と動作の列（ActionList。§10）
  analysis/  解析（透過・ラウドネス・波形など。§11）
  codec/     読み書きの trait・固定のコーデック・形式の表・能力・Platform の受け口・アンカー・作り直しの記録
  render/    実行（§12）
    mod          compile・render（キャッシュなしの正）・最後の使い手・進捗
    cache        指紋・NodeCache・render_cached
    incremental  compile_snapshot・差分の適用
    estimate     メモリの見積もりと予算の確保（estimate・admit・admit_cached・CacheLease）
    region       範囲（Area・Reach・Tiles・PartialValue）
    delta        変わった範囲（delta・refine・Changed）
    area         範囲の描画（render_area・spoit）
    preview      プレビューの段（choose_level・downscale・plan_level）
    view         エディタの表示の経路（render_view・ViewRequest・View・ViewRender。§12.8）
  session/   エディタの履歴（純粋な構造。EditSession・Snapshot・AppendLog）
  budget     メモリの予算（MemoryBudget・Lease・Class）
  monitor    中止・進捗・予約（Latest・Ticket）
  testing/   テスト・ファズ・ベンチの補助（bench・region・snapshot・preview・platform）
  determinism, math, digest, error, limits
     ↑
kura-core      保存・版・GC・解析・一括加工のジョブ、DB（M11 以降）、ffmpeg の段（codec_ext::ffmpeg。段 9）、
               エンジンの実行の場（edit::EngineRuntime：2 つのプールと予算。段 10）
kura-mac       ImageIO・AudioToolbox によるコーデック（Platform の段。段 9）、物理メモリ（physical_memory。段 10）
kura-devtools  bench edit（§16）・見積もりの煙のテスト（mem_smoke。段 10）
src-tauri      コマンドと kura:// の /edit・/peaks（feature "specta" で TS の型を出す）
```

- エンジンは 1 つのクレートにまとめる。操作の旧版を凍結するとき（§8.4）、その操作が使う計算の部品も一緒に凍結できるようにするため（ADR-134）。
- specta は kura-engine の feature の中だけで使う（ADR-28 を kura-engine について置き換え。ADR-134）。

## 4. 文書

### 4.1 形

```rust
pub struct Graph {
    pub schema: u32,               // 文書の型（項目）の版。今は 4（§8.4）
    pub rules: u32,                // 作ったときの全体の規則（§6 の写し方・丸めなど）の版。今は 1（§8.4）
    pub inputs: Vec<InputSlot>,
    pub nodes: Vec<Node>,          // 位相順。入力は前のノードだけを指せる（循環しない）
    pub outputs: Vec<OutputSpec>,
    pub next_id: u32,              // ノード ID の払い出し。消しても使い回さない
    pub working_color_space: Option<WorkingColorSpace>, // 作業の色空間（スキーマ 4 から。None は無変換。§20.6）
}
pub struct InputSlot { pub id: InputId, pub role: InputRole, pub decode: DecodeOptions }
pub enum InputRole {
    Primary,                       // 編集・一括の対象。アイテムの元に結び付く
    Fixed { hash: Hash32 },        // 透かし・パレットの元など、中身を固定した素材
    Selection,                     // 一括の選択全体（N → 1 の結合。値は §4.5）
}
pub struct Node {
    pub id: NodeId,
    pub op: String,                // "image.crop"
    pub v: u16,                    // 作ったときの操作の版。勝手に上げない
    pub params: RawParams,         // 保存は JSON。読み込むときにその版の型へ
    pub inputs: Vec<PortRef>,
    pub seed: u64,                 // 乱数を使う操作の種。作るときに決め、移行しても変えない
    pub enabled: bool,             // 一時的に外して見比べる（入出力の型が同じ操作だけ）
}
pub struct OutputSpec {
    pub id: OutputId,
    pub from: PortRef,
    pub format: FormatChoice,      // Keep（元と同じ形式）か To { format, options }
    pub quantize: Option<Quantize>,// 音声の整数への丸めとディザ（v・bits・dither・seed）。スキーマ 3 から
    pub expand: Expand,            // One か PerElement { name }（例 "{stem}_{index:03}"）
}
```

- 線形の操作の列は、どのノードも 1 つ前を入力にする特別な場合。エディタは出力からさかのぼった 1 本の鎖を操作のスタックとして見せ、入力が複数の操作のときだけ別の入力を選ぶ欄を出す。
- 出力が複数になる操作（スプライトの分割、マーカーでの分割）は、`Frames` や `Clips` の値を 1 つ返す。何個のファイルにするかは `OutputSpec.expand` が決める。口の数が入力によらず決まるので、同じレシピを 100 件に当てても形が崩れない。
- `DecodeOptions`（SVG のラスタ化の倍率、aseprite を合成で読むかレイヤーで読むか）は出力に効くので、文書に入れる。
- `Quantize`（段 6。`QUANTIZE_VERSION` = 1）は、音声の出力を書き出す前に整数の格子へ丸める約束：`{ v, bits（8・16・24）, dither（none・tpdf）, seed }`。s = 2^(bits−1)、x = 標本 · s（f64）、TPDF なら x に u1 + u2 − 1 を足し（u は `rng_at(seed', チャンネル, 2·フレーム)` から順に取った 2 つの u32 の (u + 0.5)/2³²、seed' = `determinism::seed(seed, 元のハッシュ, "audio.dither")`）、round_ties_even を [−s, s−1] で止めて q / s にする。WAV・AIFF・FLAC の書き出しの丸めと同じ格子なので、書き出すと q がそのまま書かれる。乱数の流れは絶対位置なので区間の切り方によらない（E18）。知らない版・範囲の外のビット数・音声でない出力は計画を作るときに断る。文書の型の項目なのでスキーマを 3 に上げた（2 → 3 は形を変えない移行）。
- 新しいノードの種（段 10。ADR-154）：エディタでノードを足すとき（`EditSession` の `Edit::AddNode`）、種を指定しなければ、払い出したノード ID の値（`next_id`）にする。種は文書に書くので、そのあとは ID によらない。§8.2(3) の「種がノード ID に依存しない」は、描くときに ID を読まないという意味で、足すときに種の初期値を ID から決めることとは別。レシピの継ぎ足し（§4.3）で ID をずらしても、種はそのまま。

### 4.2 元に対する累積

- 版 n の文書は、常に「元」に対する操作の全部を持つ。前の版の出力を入力にする鎖にはしない（ADR-135）。
  - 非可逆形式（JPEG・Vorbis・MP3）で何回保存しても、劣化は元からの 1 回分。
  - 版 k を作り直すのに、ほかの版のファイルが要らない。
  - エディタは最新の文書をそのまま開ける。前の操作を直す・外すといった非破壊の編集ができる。
- 「元に戻す」「途中の版に戻す」も新しい版として足す。履歴は追記だけ。

### 4.3 レシピと継ぎ足し

- レシピは、名前を付けて保存した文書と結び付けの組（`recipe::Recipe { name, description, kind, graph, bindings }`。M14 段 1）。種類は `each`（1 件ずつ。入力は Primary 1 つ）と `merge`（N → 1。入力は Selection 1 つ。段 1 は形の確かめだけで、結び付けは持てない。段 6 のスプライトシートはレシピの表を通さず、引数から文書を作る（§4.5）。保存した merge のレシピを当てる口はまだない）。文書の引数は見本の値で、結び付けがなくてもそのまま描ける。固定の素材（`Fixed`）を使うレシピは、素材を束ねる形を決めるまで作らない（読み込みでも断る）。作る口は `Recipe::new`（登録表の要らない確かめ）と `Recipe::from_doc`（エディタの文書から。外す行を除いて入力 0 に付け替え、出力から未到達になった孤立ノード［0 入力 `image.blank` や外した合流ノードのプライベート枝］と未使用の非主入力を自動剪定し［M21 段 3］、ID を 1, 2, … と付け直し、形式は選んだときだけ入れる）。当てる前は毎回 `Engine::check_recipe`（登録表での確かめ。DB から読んだものも）。
- 共有のファイル `.kurarecipe` は `{ kura: "recipe", schema, name, description, kind, requires: [{op, v}], graph, bindings }` の正規の JSON（`RECIPE_SCHEMA` = 1、4 MiB まで、名前 1〜256 バイト・説明 4,096 バイトまで（どちらも制御文字なし。説明は改行とタブだけ可）、結び付け 64 個まで）。`requires` は文書のすべてのノード（外したノードも）の（操作, 書いたままの版）を並べて重なりを除いたもので、読むときに求め直して照らす（取り込みの画面が中を見ずに「この Kura で動くか」を出せる）。読み込み（`Engine::load_recipe`）は、生の長さ → JSON（BOM は外す）→ `kura` → `schema`（新しすぎる・移行）→ 封筒の型と名前・説明 → 文書（`doc::load` と同じ）と封筒の全体の正規の形の長さ・深さ → 登録表と形（指摘を集める）→ `requires` の順に確かめ、新しすぎる schema・知らない操作・新しすぎる版を「壊れている」より先に断る。旧版・退役した操作は読めて印（`OpStatus`。§8.4）を返す。入れ子の深さと大きさは読み書きで同じ数え方（封筒の全体で `digest::MAX_DEPTH` 段・4 MiB）なので、書けたレシピは必ず読め、読めたレシピは必ず書ける（E48）。新しい `IssueCode` は足さない（区別は既存のコードと文言）。
- 継ぎ足し（`doc::compose(base, recipe)`・任意位置差し込み `doc::compose_at(base, recipe, at, output_policy)`）：`compose` はレシピの入力を base の出力 0 に結び、`compose_at`（M19 段 7・ADR-258、M21 段 3 で背骨単位へ一般化）は背骨単位列の指定境界 `at`（`0..=backbone.len()`）の直前・直後へレシピ（DAG レシピ含む）を差し込む（直後の `BackboneUnit` の全 `entry_ports` をレシピ末尾の出力へ一括張り替えし決定的 DFS 順へ整列する。レシピのノード ID は base の `next_id` だけずらし、種はそのまま。`ComposeOutput::KeepBase` でエディタのプリセット適用時に base の出力形式を保ち、`ComposeOutput::FollowRecipe` で従来の `compose` と一致する）。`compose` の出力は、レシピの形式が `Keep` なら base の出力 0 の形式・設定・量子化を継ぎ（「元と同じ」は頭の形式。エディタで頭を開いて同じ操作を足したときと同じ文書になる）、`To` ならレシピの形式・設定・量子化にする（エディタの「形式を変える手」と同じ）。`Keep` に量子化は付けない（量子化はその形式のビット数に丸める約束なので形式と組で扱う）。展開はレシピのもの（`One`）。出力の ID は base のもの（レシピの出力の ID によらない。エディタで足した文書と同じにする）。base・レシピとも出力はちょうど 1 つで `One`。入力と読み方は base のもの（レシピの入力の読み方は既定だけ）。規則の版の違う文書はつながず、継いだ文書は `MAX_DOC_BYTES` 以下。結果は元に対する累積のままで、編集の結果（量子化の前の値）にレシピを当てたものと同じ値になる。結合的（`compose(compose(a, r1), r2) == compose(a, compose(r1, r2))`。E3・E49）。
- 結び付け（`bindings`）：ノードの引数（区間なら片方）を、素材の設定（格子・ピボット・試聴のループ・コマの時間）か秒（ノードの入力のレートでフレームに直す。`round_half_even(ms·rate/1000)`、終わりからも）で上書きする。結び付けられる引数は記述の `binds` で決まる（§7.2）。実装のない古い版のノードと外したノードには置けない。`Engine::instantiate(base, recipe, 入力の形, Facts)`（および背骨任意境界への `Engine::instantiate_at`。M21 段 3）が継ぎ足しと結び付けを行い、具体的な値だけの文書と、読んだ値の記録（`BoundValue`。kura-core が版の記録に残す）を返す。結び付けたノードごとにシフト後 `NodeId` で位置を引き、そのノードの入力 0 へ到達する上流サブグラフ（`prefix_for`）を compile してノードの入力の形を求め（大きさ・レート・長さはアイテムの元ではなくこの推論から取る）、値を書いてからそのノードまでを compile して確かめる。ピボットの小数は切り捨て（`f64::floor`）。素材の設定は頭の座標なので、前にレシピの中で座標・時刻を変える操作があれば断る（`Moved`。格子・ピボットは `SpaceMap`、ループは `TimeMap` が恒等か。相対の指定の `image.pad`・`image.fit_canvas` も座標を変えるので、素材の設定を使うノードの後ろに置く。`meta.anchor_pivot` は座標を変えないので前でもよい。§7.4）。値のないアイテムには当てない（`Missing`）。ほかの誤りは `NoLength`（終わりからの秒で長さが決まらない）・`NotAudio`・`OutOfRange`（直した値が範囲・操作の検証を通らない）・`Invalid`（前の部分が推論できない）・`Kind`・`Recipe`。純粋で、版の作り直しは文書だけで行い、結び付けを解き直さない（E50）。
- kura-core はレシピを `edit_recipes` に持つ（M14 段 3。文書は内容アドレスの部品、結び付けは `recipe::bindings_json` の正規の JSON、並びは `pos`。名前は重なってよく、消すときはすぐ消す。docs/data-model.md §4「一括加工（M14）」、ADR-192）。一括で足した版は `item_versions.job_id` を空にし、一括の対象の行（`batch_items.version_id`）で引く。
- 上書きか別名かは文書に入れず、実行するときに選ぶ。
- 見本で編集（M14 段 7。ADR-199）：kura-core の `editor::open_recipe`（IPC `edit_open_recipe`）は、見本のアイテムの元（版 0 の空の文書）にレシピを継ぎ足した文書でエディタを開き、レシピの結び付けをエディタの文書のノード（レシピの ID ＋ 空の文書の `next_id`）に付け替えて返す。下書きは置かず（`Autosave::off`）・開かず、保存（上書き・別名・版に戻す）は `Invalid` で断る。中身は `recipe_replace`（`Recipe::from_doc`）でレシピへ戻すので、外さなかった手はすべてレシピの手になり、往復すると同じレシピになる。N → 1 のレシピ・今の Kura で当てられないレシピは開かない。

### 4.4 正規の符号化とハッシュ

- 文書・ノードのハッシュは、自前の正規化 JSON（キーを並べる、数値は最短の表記、空白なし。RFC 8785 に準じる）の BLAKE3 で取る。非有限の小数（NaN・±∞）は正規の JSON にできないので、エラー（`Internal`）にする（段 8 で、黙って `null` にしていたのを直した。解析の結果は `Real` か理由付きの列挙で持つ。§11.1）。`serde_json::Value` の並びには頼らない（依存の feature で変わりうる）。
- 文書を DB に置くとき（M12）は、ノードを内容アドレスで分けて持つ。筆の点の多い文書を版ごとに丸ごと持つと、容量が保存回数に比例して増えるため。
- **文書の部品**（M12 の段 2。`doc_parts`。形は凍結：E34）：文書を 3 種類の部品に分け、同じ中身の部品は 1 つだけ持つ（DB の
  `edit_objects`・`edit_edges`。docs/data-model.md §3）。本文は正規の JSON、ダイジェストは「ドメイン付きの BLAKE3 に長さ付きの本文」
  （`Hasher::new(<ドメイン>).bytes_with_len(本文)`）で、本文だけから求め直して照らせる（`Node::digest` の `kura-node-v1` は使わない）。

  | 部品 | 本文 | ドメイン | 子 |
  |---|---|---|---|
  | chunk | 配列 1 つ（1〜64 要素。元の配列の `[64k, 64k+64)`） | `kura-doc-chunk-v1` | なし |
  | node | ノードのオブジェクト。切った引数の値は `[]`、最上位に `"$chunks": {<引数名>: {"count": N, "parts": ["<hex>", …]}}`（切った引数があるときだけ） | `kura-doc-node-v1` | 切れ目（引数名の UTF-8 のバイト順 → 切れ目の順） |
  | doc | 文書のオブジェクト。`"nodes"` をノードの部品のダイジェストの 16 進の配列にしたもの | `kura-doc-root-v1` | ノード（文書の順） |

  - 切る規則：ノードの `params` の最上位の値のうち、要素が `PART_CHUNK`（64。凍結）を超える配列を、位置 0 から 64 個ずつ切る。登録表に
    依らない（`Engine` なしで分けられる）。64 個以下の配列は切らない。切れ目の境界は追記だけの配列（`session::log::CHUNK`。§12.12）と
    同じなので、筆を足した版どうしで前の切れ目を共有する（200 本 → 210 本で新しく書く部品は最後の切れ目・ノード・根だけ。5 万本・約
    15 MB の文書に 10 本足して保存すると、新しく書くのは約 0.1 MB）。部品は文書の中の同じ値より浅く、`MAX_DEPTH` を超えない。
  - つなぐ（`doc_parts::join`）ときは、根から子をたどり、各部品について「ある・種類が合う・本文からのダイジェストが合う・本文が正規の
    JSON」を確かめ、`$chunks` の `count` と切れ目の数・長さ（最後だけ 1〜64、ほかは 64）・殻が `[]`・切っていない長い配列がないことを
    照らす（同じ文書は必ず同じ根になり、根が同じなら文書も同じ。DB では文書を根の行の ID で比べられる）。壊れていれば `Invalid`
    （`BadGraph`）。読む本文の合計が `MAX_DOC_BYTES` の 2 倍を超える組（同じ切れ目を何度も参照して膨らませるもの）と、つないだ文書が
    上限を超えるものは `Limit`。つないだバイト列は文書の読み込み（`Engine::load`）に通して使う。外の本文を読むので、壊れた入力の
    テスト（ChaCha8）とファズの対象 `doc_parts` を持つ。

### 4.5 選択（N → 1。M14 段 6。`selection`。ADR-197）

- 入力の役割 `Selection` の値は、一括で選んだ N 件の今の中身を選んだ順に 1 つのフレームの列にしたもの（`selection::frames`。推論は
  `selection::shape`）。1 枚の画像はフレーム 1 つ（表示時間 `STILL_MS` = 100 ms）、フレームの列（アニメ）はすべてのフレームを順に
  （元の位置と表示時間のまま）。音声・空は断る。
- キャンバスは入力のキャンバスの幅・高さの最大。入力ごとのキャンバスを 9 点の揃え（`geom::Anchor`。既定は中央）の位置に置く
  （⌊余り·係数/2⌋。割り切れない余りは左・上へ。`image.fit_canvas` と同じ）。形の推論は、大きさが分かっていてすべて同じでどれも
  いっぱいなら Full、違えば Trimmed、上限しか分からなければ Unknown。
- 形式は、すべて同じで Indexed8 でなければそのまま、ほかは 16 ビットの入力があれば Rgba16、なければ Rgba8（パレットは入力ごとに
  違いうるので推論でも描画でも同じ決まりにする。値は変えずに広げるだけ。`selection::common_format`）。シートの `fill` がその形式で
  表せない（グレーに灰色でない色、アルファのない形式に不透明でない色）ときも Rgba8・Rgba16 に広げる（ADR-198）。
- メタデータは ICC だけを運ぶ：すべての入力の ICC が同じ（バイト列が一致）ならそれを持ち、違う・一部にしかないなら持たず、sRGB で
  ない ICC があれば警告（`ColorSpaceAssumed`。色の変換はしない。§5.2 の v1 の決まり。段 6 の検証のあとの利用者の決定。ADR-198）。
  入力の格子・ピボットは捨てる。繰り返しは無限（0）。`selection::frames` は値と警告（`Selected`）を返す。
- 引数の確かめ（`SheetParams::validate`）：間隔は 0〜4,096、1 行の数は 1〜4,096（`sprite.pack_grid` と同じ）。実際に 1 行に並ぶ数は
  min(1 行の数, フレームの数)（`columns_in_row`）。
- 乱数の元（`InputValue::source`）は、選んだ順の中身のハッシュの列のダイジェスト（`selection::source`。ドメイン
  `kura-selection-v1`、数と並びが効く）。
- スプライトシートの文書（`selection::sheet_graph(SheetParams, フレームの数)`）：入力 0 を `Selection`、`sprite.pack_grid`（1 行のセルの数は
  指定（1〜4,096）か ⌈√フレームの数⌉。`columns_for`）、出力は PNG。シートの引数 `SheetParams { columns?, gapX, gapY, fill?, anchor }`。
- 作ったアイテムの元は、できたファイル（版の文書に N 件の入力を持たない。利用者の決定 1）。来歴は `item_sources`（docs/data-model.md）。

## 5. 値と形

### 5.1 値

```rust
pub enum Value {
    Image(Arc<Image>),     // 1 枚の画像
    Frames(Arc<Frames>),   // アニメーション・スプライトの集まり（共通のキャンバスの中に置く。フレームごとに大きさ・位置が違ってよい）
    Audio(Arc<Audio>),
    Clips(Arc<Clips>),     // 分割した音声
    // Font(Arc<FontData>) — M25 段 1 で追加する固定素材フォント値（§25.1。ADR-270）
}
```

- 将来の `Video`・`Model` は、中身を展開しない参照の値として足す（§15）。`Clips` は、その値を使う操作を作る段で足す。
- レイヤーは値にしない（ADR-249 (2)。前の計画にあった `Layered` は作らない）。レイヤーは文書の背骨（線形の操作の鎖）と枝（レイヤーの中身の鎖）を合成のノード `layer.blend` でつないで表し、psd・aseprite のレイヤーは読んだら背骨と枝の文書に展開する（M20・M22。docs/roadmap.md）。
- `Frames` は、すべてのフレームを共通のキャンバス（`canvas: Size`）の中の `offset` の位置に置く。形式・パレットはそろえる。フレームごとに大きさ・位置が違ってよい（トリムしたスプライト）。メタデータ（格子・ピボット・スライス）はキャンバスの座標。どのフレームもキャンバスいっぱいのときだけ「いっぱい」（`full`）で、フレームごとの持ち上げ（§7.1）はいっぱいのフレームの列にだけ当てる。
- `Audio` のチャンネル数は 1〜65,535。

### 5.2 画素

- アルファは常にストレートで持つ。乗算済み（premultiplied）にするのは、色を混ぜる計算の帯の中だけ。ドット絵では α=0 の画素の色も保つ必要があるため。
- 形式：`Indexed8 + Palette（256 色まで、RGBA8）`、`Gray8`、`GrayA8`、`Rgb8`、`Rgba8`、`Gray16`、`GrayA16`、`Rgb16`、`Rgba16`（9 つ。`value::PixelFormat`。M19 段 1 で一覧を実装に合わせた）。チャンネル数は元のまま持つ（JPEG を RGBA にすると 33% 増えるため）。
- f32 と線形光は、フィルタ（平滑なリサイズ・任意角の回転・M24 の自由変形／遠近の補正／ワープ／ゆがみ［マスク補間 `outside: "mask"` を除く］）の行の帯／出力タイルの有効入力窓の中、線形光の表の操作（M19 の露出・ホワイトバランス。表の各項目を線形光で求める。§19.1）の表を作るとき、および M19 段 3 のぼかし（縦帯の流しリングで 2^24 固定小数へ写す）・ビネット（タイルごと）だけで使う。画像全体を f32 にしない。行き来は `imaging::linear`（8・16 ビットの `dec` の表と `encode`。M19 段 1 でリサイズから値を変えずに切り出し、段 3 で全 `f32` で `encode` とビット一致する高速化表 `Tables::encode` を足した。段 4 の任意角の回転と M24 の変形 4 操作も `Tables::encode` を使う）。
- 実体は 256×256 の CoW タイル（`Arc<Vec<u8>>`。`value::TILE`）で持つ。Indexed8 の番号はパレットの色の数より小さいこと（作るときに確かめる）。
  - ペン・塗りつぶしでは、触れたタイルだけを複製する。取り消しの履歴とキャッシュがタイルを共有するので、メモリが増えにくい。
  - 操作の部品の口はタイル単位だけ（`Raster::update_tiles`、段 10 の `from_tiles_picked`・`derive_picked`：選んだタイルだけを `par_blocks` で作り、ほかは前の値のタイルを共有するか無効なタイルにする）。以前の「タイルと行の帯（64 行）の 2 つの口」の帯の口は作っていない（使う操作がない。`determinism::BAND_ROWS` は並列の分け方の定数として残っている）。行の帯を使うのは、平滑なフィルタの f32 の作業（下）と、ダイジェストの帯（§8.6）の中だけ。
  - プレビューは範囲（タイル）と縮小の段で描ける（§12.5・§12.7）。
- 範囲の描画の約束（段 10）：等倍で範囲を描いた値の有効なタイル（valid）の中は、全体を描いた値と同じ。次の 3 つで守る。
  1. 各タイルを `apply` と同じ閉包で作る。浮動小数の足す順は出力の画素ごとに決まる（タイル・帯の分け方によらない）。
  2. 乱数は絶対位置（`rng_at`。§8.2(3)）。
  3. 入力は、操作が申告した依存（`Op::reach` の逆写し）の中だけを読む。依存の外のタイルは無効なタイル（仮の中身と「読んだ」印を持つ。読むと記録され、`read_rect` は `Internal`）にしておくので、外を読めば失敗する形になる（実行器は捨てて全体で描き直す。§12.5）。申告の正しさは性質テスト（`reach_is_sound`：依存の外を壊しても範囲の中が変わらない）で見張る。
- タイルの 1 辺は 2 つの定数で持つ：`value::TILE`（値の実体と並列の分け方）と `render::region::VIEW_TILE`（配信と変わった範囲の報告の単位）。値はどちらも 256 だが意味が別なので、別の定数にする（片方を変えても、もう片方に効かない）。
- 範囲の座標系：画素はキャンバスの座標で持つ（1 枚の画像はその画像の座標、フレームの列は共通のキャンバスの座標。トリムしたフレームの画素 (x, y) はキャンバスの (offset.x + x, offset.y + y)）。範囲はフレームの番号（画像は 0）ごとの矩形の集合（64 個を超えたら外接矩形に畳む）。音声は全チャンネルに共通のフレームの区間。変わったタイルの報告（§12.6）だけは、フレームの画像の座標のタイル。
- 画素を動かすだけの操作（切り抜き・キャンバス・反転・90° 回転・最近傍の整数倍・トリム・分割・結合・描画）は、画素の形式によらないコードで書き、ビット単位で正確に動かす。Indexed8 はパレットのまま扱う。
- 色を計算する操作（平滑なリサイズ・フェード・色の置き換え）は、RGB(A) の 8/16 ビットだけを受ける。Indexed8 を渡すと、推論の段階で「RGBA8 になる」と分かるので、エディタはパレットが失われることを先に知らせられる。
  - 例外（M19 段 1）：位置によらない画素ごとの調整（`adjust.*`）はグレーを受け（引数によってグレーのまま描くか RGB に広げる。推論で分かる）、Indexed8 はパレットの色に当ててパレットのまま扱う（番号は変えない）。近傍・位置に依る M19 の効果（ぼかし・ビネット・ノイズ）は Indexed8 を Rgba8 にする。回転（`image.rotate`）は補間も透明余白も生じない 90° 倍数（`size: None` の 0°・±180°・±90° `expand`、および 90° 倍数の `crop`）ではパレットのまま保ち、それ以外の 90° 倍数（`keep`・`size` 指定の `expand`）と任意角は Rgba8 にする。§19.1・§19.5。
- ICC は値に付けて運ぶ。M20 段 6（§20.6・ADR-249 (5)・ADR-260）で色の管理（`imaging::color`）を導入し、文書スキーマ 4 の `working_color_space: Option<WorkingColorSpace>`（`Srgb`｜`DisplayP3`）が指定された文書では、入力境界で有効な Matrix+TRC（sRGB・Display P3・Adobe RGB・ProPhoto・その他一般の RGB Matrix+TRC）および `GRAY`+`kTRC` プロファイルを作業色空間へ決定的に変換し、明示的な変換操作 `color.convert` v1 も提供する。`working_color_space == None` の文書（既存スキーマ 3 文書すべて）は従来どおり無変換で 1 ビットも結果を変えない。CLUT・CMYK・破損・特異行列など変換不能なプロファイルは画素・ICC を変えずに通し、`ColorSpaceAssumed` 警告を 1 回出す。線形光の計算は作業色空間共通の sRGB 伝達関数で行う（sRGB・Display P3 とも同一の sRGB TRC のため、変換後の 4 標準空間では `ColorSpaceAssumed` 警告は出ない）。EXIF の向きは、デコードのときに画素へ反映して印を消す。
- 段 5 で凍結した式（詳しくはソースの冒頭）：
  - 形式の変換（`imaging::pixels`・`imaging::convert::convert_pixel`）：深さは 257 倍と `⌊(2v + 257)/514⌋`、グレーは Rec. 709 の整数の式 `⌊(2126R + 7152G + 722B + 5000)/10000⌋`（符号化された値のまま）、アルファを外すときは下地に `⌊(c·a + m·(M−a) + ⌊M/2⌋)/M⌋`。
  - 減色とディザ（`imaging::quantize`・`imaging::dither`）：メディアンカット、組織的（8×8 の Bayer。オフセットは `⌊(2B + 1 − 64)·S / 128⌋` の床で、位置はキャンバスの座標なのでトリムしたフレームでも同じ位置に同じしきい値）・誤差拡散（Floyd–Steinberg の 16 倍の整数）。アルファ 0 の画素は手を加えず誤差も運ばない。色の数が上限以下ならディザしない。色の表はフレームごとに作って併合し（作業領域は 1 フレームぶん＋色の表）、その大きさを推論で `max_value_bytes` と照らす。並べ替え・分割・割り当ての途中でも中止を確かめる。
  - リサイズ（`imaging::resample`）：最近傍は `⌊(2x+1)·in/(2·out)⌋` の整数。box・bilinear・Lanczos3 は線形光の乗算済みの f32 で、重みは f64 で求めて正規化し、横→縦の順に、元の行の小さい順に足す（タイル・帯の分け方によらない）。大きさの変わらない軸は混ぜない（重みは恒等。ただし片方の軸だけ変わるときは線形光を通るので α = 0 の色は 0 になる）。両方とも変わらないときは混ぜずにそのまま通す（Indexed8 は Rgba8 に広げるだけ）。ICC が sRGB 伝達関数（sRGB・Display P3・グレースケール sRGB。`imaging::icc::has_srgb_transfer`）に見えない画像を平滑なフィルタで混ぜたときは `ColorSpaceAssumed` の警告を出す（M19 段 6 で全 7 線形光操作と統一。§19.6）。

### 5.3 音声

- 値は f32 の**チャンク**の表で持つ（M13 段 1。`value::Audio`）：チャンネルごとに正規の区切り [k·C, min((k+1)·C, frames))（C = `AUDIO_CHUNK` = 65,536 フレーム。1 チャンネル 1 チャンクが 256 KiB）のチャンクを並べ、`Arc` で共有する。チャンクは中身（`Data`）・遅延の源の参照（`Source`。読むときに源の LRU から読む。§9.11）・無効（`Hole`。範囲の描画で描かなかったもの。中身を持たず、読むと誤りで読んだ印が立つ）のどれか。区切りが正規なので、同じ長さの値は同じ形の表を持ち、等しさ・共有の比べ・継ぎはぎを番号だけで行える。中身は読む口（`read`・`chunk_data`・`for_each_chunk`・`read_planes`）で読み、長い音声は `AudioBuilder` か `from_source` で組む（`Audio::new` は短い音声・テスト用の互換の口。全体を連続にする `to_planes` は本番のコードで使わない：`tests/rules.rs`）。並列の仕事は（チャンネル, チャンク）の組（`audio::render_all`・`render_chunks` が `par_blocks` で描いて表に入れる）。チャンクは並列の分け方でもあるが、結果に効く区切りには使わない（§8.2）。`determinism::AUDIO_BLOCK`（4,096 フレーム）は段 6 の並列のブロックで、M13 段 1 からは音声で使っていない（定数は残した）。位置は絶対フレーム（`u64`）で表す。
- int16 / int24 → f32 → 元のビット数の往復は、ちょうど元に戻る（24 ビットは f32 で正確に表せる）。手を加えていない経路の出力はビット一致させる。
- 操作は「絶対フレーム位置の関数」か「状態を順に運ぶフィルタ」のどちらかにし、区間ごとに描けるようにする。チャンクの切り方を変えても結果は同じ（E18）。
  - 段 6 から、音声を出す操作は「核」（`audio::AudioKernel`：`rate`・`channels`・`frames`・`render(ch, start, out)`）を `Op::audio_kernel` で返す。前計算（ラウドネスの計測・フィルタの表）は核を作るときに 1 度だけ行い、`render` は出力の区間を描く関数にする（同じ位置にはいつも同じ値。M17 段 1 から、値に効かない覚え（続きの流し）は持ってよく、並列の仕事の間で共有しないか錠で守る。§18.1）。M17 段 1 で、同じ計算を分け合うチャンネルの組を一度に描く口（`lane_width`・`render_lane`。既定は各チャンネル 1 組）を足し、描き手（`render_all`・`render_chunks`）は（組, チャンク）ごとに描く（M/S・ステレオのリンクで同じ計算を 2 回しない）。`apply` は同じ核を `audio::render_all` で描くだけ（段 6 の当時は `AUDIO_BLOCK` ずつ `par_blocks`。M13 段 1 からは（チャンネル, チャンク）ごと）。段 6 の E18 は、登録されたすべての音声の操作の例で、核をチャンク 1・7・4,096・全体で描いた値（全体の長さ）が `apply` と同じか、レート・チャンネル数・長さが同じかを照らした（M13 段 1 で広げた。下の段落と §17）。音声を出すのに核を返さない操作は失敗にする。
  - M13 段 1 で核の口を改めた：`render` は `Result`（入力は `Audio::read` で読み、無効なチャンクを読めば `Internal` と印、源の読みの誤りは `Io`）、`passthrough`（出力が入力 0 をずらして写したもの（trim は `Some(start)`、恒等は `Some(0)`）。実行器はずれがチャンクの倍数で長さの合うチャンクを入力の実体で共有する）、`meta`（メタデータを書く操作（set_loop）が書くもの）。核が入力 0 のどこを読むかは `Op::audio_reach`（既定は `reach`。normalize は `reach` が全体で `audio_reach` が同じ位置）で申告する。何も変えない引数（0 dB のゲイン・長さ 0 のフェード・同じレート・1 チャンネルのモノラル）の核は `Identity`（`apply` と同じ実体）。E18 は、値・メタデータ・警告・誤りが `apply` と同じこと、`passthrough` がずらした写しと同じこと、入力を遅延の値・`audio_reach` の外を無効にした部分の値にしても同じことを照らす。
  - 表示の計測の K 特性の IIR は解析の側で順に流す（`analysis::loudness` の窓の核 `LoudnessScan`。窓の切れ目で状態を運ぶ）。M17 段 1 から、状態を運ぶ操作（EQ・コンプ）は、操作が申告した状態の表（内部用の解析）から区間を描く核にする（`audio::state`。§18.1）。核は区間の頭より前の表の格子の状態から入力を食べて進め、格子をまたぐたびに表の次の状態に読み替えるので、値は「表と入力」だけで決まり、区間の切り方によらない。
- 2 パスが要る操作（正規化）は、段 6 では `apply`（核を作るとき）の中で計測する。段 8 で、必要な解析を申告し、実行器が先に解く口（§11.2）を足し、正規化は内部用の解析 `audio.loudness_gating` を申告して使う形に移した。表示の `audio.loudness` と同じ関数なので、表示する値と正規化で使う値が一致する（E26）。M13 段 1 から、範囲の描画で計測の入力が部分の値（trim の出力を範囲で描いたもの）なら、入力のポートを窓ごとに描いて流れの解析で解く（流し解き。§12.5）。
- 元のビット深度・サンプルレートは `AudioMeta.source` に残し、書き出しの既定値に使う。整数の PCM と f32 の変換は WAV・AIFF・FLAC で同じ式（`codec::pcm`：読みは v / 2^(幅−1)、書きは round_ties_even を範囲で止める。NaN は 0、ディザはしない）。左詰めの 32 ビットで出す FLAC・ALAC のデコーダの値も 32 ビットの式で読むと元の幅の式と同じ値になる。書き出しのビット数は、設定（`float` > `bits`）→ 元の形式 → 16 の順で決める（`codec::pcm::target`）。元の形式から決めるとき、浮動小数を書ける形式（WAV・AIFF）は元が浮動小数なら浮動小数（`float: false` を指定すれば 16 ビット）、書けない形式（FLAC）は整数の最大の幅（24）。元の幅が書けない形式では、それ以下の最大の幅にする（32 ビットの整数の元を FLAC に書くと 24）。指定した幅が書けなければ `Unsupported`。

### 5.4 形の推論

```rust
pub enum Dim { Exact(u64), AtMost(u64) }  // 中身で決まる操作（透明・無音のトリム）は AtMost
pub enum Shape {
    Image  { w: Dim, h: Dim, fmt: PixelFormat },
    Frames { count: Dim, w: Dim, h: Dim, fmt: PixelFormat, full: Fullness },  // w・h はキャンバス。Fullness は Full / Trimmed / Unknown
    Audio  { rate: u32, channels: u16, frames: Dim },
    // Font { bytes: u64, faces: u32 } — M25 段 1 で追加（§25.1）。Clips はその値を作る段で足す（レイヤーは値にしない。§5.1）
}
```

- 入力の形は、デコーダがヘッダだけ読んで出す。
- 形が分かると、描く前に、資源の上限（§13）・メモリの見積もり・保存で失うもの（アルファ・ループ点）を出せる。
- 大きさの引数は整数の比で持つ（`Ratio { num, den }`、`geom::Length::{Px(u32), Scale(Ratio), Auto}`。JSON は `{"px": n}`・`{"scale": {"num", "den"}}`・`"auto"`。Auto はもう一方の軸の倍率で縦横比を保つ）。浮動小数を使わないので丸めが一意になり、「幅の 50%」（`Scale(1/2)`）も推論の段階で入力の形から決まる。

## 6. メタデータの写し方

各操作は「座標をどう写すか」（`SpaceMap`）と「時刻をどう写すか」（`TimeMap`）を申告するだけでよい。座標や時刻を持つメタデータは、エンジンがまとめて写す。操作を書く人がメタデータを扱い忘れることがなく、新しいメタデータを足しても操作を直さなくてよい。

```rust
pub enum SpaceMap {
    Identity,
    Affine { m: IntAffine, out: Size },            // 90° 回転・反転・整数倍・平行移動（整数で正確）。out は出力の大きさ
    Scale  { sx: Ratio, sy: Ratio, out: Size },    // 任意の倍率（丸めは偶数への丸め）
    Unknown,   // 推論の段階では分からない（透明のトリム）。apply が実際の写像を返す
    Reset,     // 座標を持つメタデータを捨てる（警告を出す）
}
pub enum TimeMap {
    Identity,
    Segments { segs: Vec<Seg> },   // トリム・結合：区間ごとの平行移動と切り取り
    Rate { from: u32, to: u32 },   // リサンプル：pos' = round_half_even(pos × to / from)（整数で計算）
    Unknown, Reset,
}
```

| メタデータ | 規則 |
|---|---|
| スプライトの格子・ピボット・スライス | `SpaceMap` で写す。範囲からはみ出したものは警告を出して落とす。格子は、写したあとでセルが整数にならなければ落とす |
| ループ区間・マーカー（音声） | `TimeMap` で写し、出力の長さで詰める。一部がはみ出たら切り詰めて警告、空になったら落として警告 |
| ICC・DPI | そのまま運ぶ。保存できない形式なら落とす |
| EXIF の向き | デコードのときに画素へ反映し、印は持たない |
| そのほかの EXIF・PNG のテキスト・音声のタグ | そのまま運ぶ。書き出しの設定で残すかを決める |
| アニメのタイミング・aseprite のタグ | フレームを並べ替える・選ぶ操作が写す |
| ライブラリの情報（タグ・評価など） | 値には入れない。読むのは明示の操作か、結び付けられた引数（M14）だけ。読んだ値は版の記録に残す |

- 座標の計算はすべてあふれを確かめ、あふれたものは「範囲の外」として落とす（落ちない）。引数の座標は ±2^31 まで（`geom::COORD_LIMIT`。読み込みで確かめる）。
- 書き出し先で失うものは、エンコーダの `MetaCaps` と照らして、保存する前に一覧で出す（例：「jpg ではアルファが失われます」「mp3 ではループ点を保存できません」）。`MetaCaps` は、可逆か（`lossless`：ほかの項目の範囲の中の値ならそのまま戻るか）・透明（`alpha`：`None`・`Binary`（GIF のように 0 か 255）・`Full`）・パレット・色の数の上限（`max_colors`：GIF は 256。超えると減色）・16 ビット・ICC・EXIF・DPI・テキスト・アニメ・ループ点・マーカー・タグを持つ。形式の表の `caps` は形式として保存できるもの、エンコーダの `caps(format, options)` はそのエンコーダがその設定で実際に書けるもの（例：固定の WebP のエンコーダはアニメを書けない）で、事前の警告はエンコーダのほうを見る。
- ループ点の入れ物：WAV は `smpl`（と `cue `）、AIFF は `MARK` と `INST` の sustainLoop、Ogg・FLAC は `LOOPSTART`・`LOOPLENGTH` の Vorbis コメント（終わり = LOOPSTART + LOOPLENGTH。含まない）。どの形式も、ループ点は `start < end ≤ 長さ` のときだけ書く（範囲の外・長さ 0・逆向きは書かない。正規の作り手は作らないが、`AudioMeta` を直接組む呼び手のため）。MP3・m4a・AAC のループ点は読まない（`MetaCaps` も持たない）。FLAC はマーカーを持てない（`MetaCaps.markers` が偽なので、保存の前の一覧（上）に「マーカーを保存できません」と出る。エンコーダは黙って書かない）。

## 7. 操作

### 7.1 trait

```rust
pub trait Op: Send + Sync + 'static {
    const ID: &'static str;            // "image.crop"
    const VERSION: u16;
    type Params: OpParams;

    /// 入力の数と種類、出力、Frames などへの持ち上げ方（Lift）、乱数を使うか。
    fn signature() -> Signature;
    /// 形の推論とメタデータの写し方。描かない。
    fn infer(p: &Self::Params, inputs: &[Shape], cx: &InferCx) -> Result<Inferred, Issues>;
    /// 実際に計算する。中止の確認・乱数・警告は cx を通す。
    fn apply(p: &Self::Params, inputs: &[&Value], cx: &mut ApplyCx<'_>) -> Result<Applied, EngineError>;
    /// 実装を消した古い版 `from` の引数を、結果を変えずにこの版へ移す（§8.4）。
    fn migrate(from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String>;
    /// 適合テスト（E9）とゴールデンの例。
    fn examples() -> Vec<Example<Self::Params>>;
    /// この引数で描くときの数値の性質（既定は signature().numeric）。最近傍のリサイズは Exact を返す
    fn numeric_for(p: &Self::Params) -> Numeric;
    /// 追記だけの引数（描画）の差分の適用：前の引数の出力に、追記した分だけを当てる（全体を当て直したものとビット単位で同じ）
    fn apply_appended(prev: &Self::Params, prev_out: &Value, p: &Self::Params, cx: &mut ApplyCx<'_>) -> Option<Result<Applied, EngineError>>;
    /// 音声を出す操作の核（§5.3）：前計算を 1 度だけして、出力の区間を描く純粋な関数にしたもの。apply も同じ核で描く
    fn audio_kernel(p: &Self::Params, inputs: &[&Value], cx: &mut ApplyCx<'_>) -> Option<Result<Box<dyn AudioKernel>, EngineError>>;
    /// 申告しうる解析（ID, 版）の一覧と、この引数・入力で実際に申告するもの（§11.2）。apply は cx.analysis で受け取る
    const NEEDS: &'static [(&'static str, u16)] = &[];
    fn needs(p: &Self::Params, inputs: &[Shape]) -> Result<Vec<Need>, Issues>;

    // 段 10 で足したもの。どれも既定のままで正しい（遅いだけ）
    /// 描く間の作業領域（入力と出力の値のほか。§12.10）。既定は Work::ZERO
    fn work_bytes(p: &Self::Params, inputs: &[Shape], out: &Shape) -> Work;
    /// 追記だけの引数の読み込みと推論（§12.4）。既定は None（全体で読む・推論する）
    fn parse_appended(prev: &Self::Params, field: &str, items: &[&serde_json::Value]) -> Option<Result<Self::Params, Issues>>;
    fn infer_appended(prev: &Self::Params, prev_inferred: &Inferred, p: &Self::Params, inputs: &[Shape], cx: &InferCx) -> Option<Result<Inferred, Issues>>;
    /// 範囲と変わった範囲（§12.5・§12.6）。既定は false・Global・All・All・None（全体を描く・全体が変わったとみなす）
    const REGION: bool = false;
    fn reach(p: &Self::Params, inputs: &[Shape]) -> Reach;
    fn param_change(old: &Self::Params, new: &Self::Params, inputs: &[Shape]) -> Area;
    fn effect(p: &Self::Params, inputs: &[Shape]) -> Area;
    fn apply_region(p: &Self::Params, inputs: &[&Value], tiles: &FrameTiles, base: Option<&Value>, cx: &mut ApplyCx<'_>) -> Option<Result<Applied, EngineError>>;
    /// プレビューの段（§12.7）。既定は FullOnly（等倍で描く。鎖の継ぎ目になる）・同じ引数
    fn preview(p: &Self::Params) -> Preview;
    fn preview_params(p: &Self::Params, level: u8, inputs: &[Shape], full: &[Shape]) -> Self::Params;
}
```

- `Lift::PerFrame` と申告した画像の操作は、アニメやスプライトの集まりにもそのまま使える。透明のトリムのように「全フレームの外接の合併で切るか、フレームごとか」で意味が変わる操作は、`Lift::None` にして引数で扱う。
- `apply` が受け取る値にはメタデータも付いているが、出力のメタデータはエンジンが入力 0 のものを写して付け直す（§6）。メタデータを書く権限（`MetaAccess::Write`）を申告できるのは、メタデータを設定・消す操作（`meta.set_grid`・`meta.set_pivot`・`audio.set_loop`）と、値の種類を変えて格子を書く・消す操作（`sprite.split_grid`・`sprite.pack_grid`）だけ。Write の操作が座標を持つメタデータを写すときは、`ApplyCx::rules`（文書の全体の規則の版）を `mapping::map_image_meta_for` に渡して、文書の規則の写し方を使う（規則の版を上げても、古い文書を古い写し方で描けるように）。フレームに持ち上げる操作は書く権限を持てない（登録で断る）。
- 持ち上げのとき、各フレームはフレームの列のメタデータを持った 1 枚の画像として渡す（単体の画像と同じ見え方）。持ち上げられるのは、キャンバスいっぱいのフレームの列だけ（推論で `Trimmed` なら計画の段階で、`Unknown` なら実行のときに確かめて断る）。出力の大きさが決まらない（`AtMost`）入力でも、出力の大きさが入力で決まる操作なら持ち上げられ、写し方は実行で決まる。入力の大きさが決まっているのに出力が `AtMost` になる操作（中身で大きさが決まる）は、フレームごとに大きさが変わりうるので持ち上げない。
- `Applied` の `space`・`time` は実際の写し方。推論が `Unknown` なら必ず返し、そうでなければ返さないか推論と同じものを返す。実行器が確かめ、食い違えば内部の誤りにする（E9）。
- **段 10 で足したメソッド**（ADR-154）は、どれも既定のままで正しい（遅いだけ）。既定では、実行器は引数を全体で読み・推論し・当て直し、範囲の描画を使わずに全体を描き、変わった範囲を全体とみなし、プレビューでは等倍で描く（そこが継ぎ目になる）。等倍の値に効くのは `apply`（と `apply_appended`・`apply_region`・`audio_kernel`。どれも `apply` と同じ値を返す約束）だけ。
- `apply_appended`（段 5 からある口）および入力・キャッシュ状態を受け取る拡張口 `apply_appended_with_inputs`（M24 段 3 で追加。既定は `apply_appended` へ委譲し既存操作は無変更）を実行器（`render_cached` と、`render_area`・`render_view` の全体で描くノード）が使う条件：持ち上げない・先に解く解析がない・メタデータを写す操作（`MetaAccess::Map`）で `time` が `Identity` かつ `space` が `Identity` または `Reset`（M24 段 3 で `SpaceMap::Reset` を解禁。`run_appended` は常に元の入力 0 から `with_mapped_meta` を計算するため `Reset` は冪等で `apply` と値・メタデータ・警告すべて一致する）・前回の描画と実装（ID・版）・規則・派生した種・段・入力の指紋が同じで鍵が違う・前回の出力（由来 `Exact`）がキャッシュにある（§12.4）。`prev_out` には前回の描画の出力（メタデータを写したあとの値）、`apply_appended_with_inputs` にはさらに元の入力列 `inputs` と前回の不透明キャッシュ状態 `prev_state: Option<&dyn OpState>`（`Applied::state` に載せた疎変位場等、`NodeCache` の容量へ厳密計上）を渡す。警告は足した分だけを出す（前の分は実行器が前回の警告を前に足すため、空→非空の初回遷移や出力形式変更時は `None` を返して `apply` へフォールバックさせ、入力由来の一度きり警告 `ColorSpaceAssumed` を `apply` 側で 1 回だけ発行する）。追記でなければ None（全体を当て直す）。
- `parse_appended`：読んだ引数 `prev` の追記だけの配列 `field` に、正規の形の要素 `items` を足した引数を、足した分だけ読んで作る。結果（読めない要素の指摘も）は、足したあとの JSON を全体で読んだものと同じ（文言は `op::unreadable_params` でそろえる）。`infer_appended`：同じ入力の形での `prev` の推論から、`p` の推論を足した分だけで求める。結果（指摘も）は `infer` と同じ。どちらも既定は None で、段 10 では `paint.actions` が実装する（全例のすべての切れ目で、全体と同じことを `parse_appended_equals_parse`・`infer_appended_equals_infer` が照らす）。5 万本の筆の文書でも、追記 1 回の推論が O(全点) にならない。
- `REGION`・`apply_region`（範囲の描画。§12.5）：`REGION` が真で、`reach` が `Global` でない引数では、`apply_region` が必ず Some を返す（`region_declarations_match_the_implementation` が見張る）。偽か `Global` なら、実行器は全体を描く（入力も全体で）。`apply_region` は `tiles`（フレームごとの値のタイル）だけを `apply` と同じ値で描き、ほかのタイルは `base`（前の出力。大きさ・形式・パレットが同じ）のタイルを共有するか、無効なタイルにする。入力は逆写しで求めた範囲を覆うタイルだけが有効で、その外を読むと誤りになる。メタデータ・写し方・警告は `apply` と同じ（範囲によらない）。持ち上げる操作は 1 フレームずつ呼ばれる。段 10 で実装した操作：`image.crop`・`flip`・`rotate90`・`canvas`・`resize`（最近傍・平滑・同じ大きさ）・`convert`（Indexed8 以外）・`meta.set_grid`・`meta.set_pivot`・`palette.replace`（どれも `apply` の閉包を関数に切り出して使い回す。値は同じ）。
- `reach`：出力が入力 0 のどこに依るか（`render::region::Reach`。§12.5）。保守的であること（大きめでよく、小さすぎてはいけない）。2 つ目からの入力には、いつも全体で依るとみなす。`param_change`：入力が同じとき、引数を `old` から `new` に変えて出力が変わりうる範囲。`effect`：出力が入力 0 と違いうる範囲（外す・入れるときに使う。出力と入力 0 の形が同じときだけ）。範囲はどれもキャンバスの座標（§5.2）で、持ち上げる操作は 1 フレームの画像の座標で返し、実行器が全フレームに広げる。段 10 の申告：`reach` は範囲の描画を持つ 9 つの操作と `paint.actions`（塗りつぶしがなければ `Same`）・`audio.gain`・`fade`・`mono`（`SameTime`）・`trim`（`Segments`）・`resample`（`Rate`）・`audio.set_loop`。`param_change`・`effect` は、`image.canvas`（`fill` だけを変えたら入力の外の部分）・`paint.actions`（`param_change` は共通の先頭と末尾を除いた違う動作の範囲の和、`effect` はすべての動作の範囲の和。ストローク 1 本の範囲は、点の列を 32 個までに区切り（1 区切り 8 点以上。境の点は両方の区切りに入れる）、区切りごとの外接矩形（`paint::stroke::stroke_bounds`。筆の広がりを足してキャンバスで切る）の和：道は隣り合う 2 点の外接矩形の中を通るので、和は押した画素をすべて覆い、1 つの外接矩形より締まる（`stroke_area_covers_long_strokes`）。塗りつぶしはそのフレーム全体（`param_change` では、違う動作のあるフレームなら、後ろの同じ塗りつぶしもそのフレーム全体））・`audio.fade`（区間）・`meta.*`・`audio.set_loop`（画素・標本が変わらない。`Empty`）と、`image.convert` の `effect`（同じ形式なら入力のまま）。`image.trim_alpha`・`sprite.split_grid`・`sprite.pack_grid`・`audio.normalize` は既定（`Global`）のまま。
- `preview`・`preview_params`（プレビューの段。§12.7）：`Preview::Scaled`（引数を段に縮めて描ける）・`Preview::Skip`（画素を描かず、メタデータを段の座標で書く）・`Preview::FullOnly`（既定。等倍でしか描けない）。`preview_params` は段 `level`（1〜3）の引数を返す。`inputs` は段の入力の形、`full` は等倍の計画での同じノードの入力の形（縦横比を保つ自動の軸を段の形だけから求めると、丸めのずれが広がるため）。矩形を入力の中に収める必要のある操作は段の入力に収め（clamp）、大きさを決める操作は等倍の出力の ⌈n/2^level⌉ を目指す。実行器は結果を段の形で推論し直し、通らなければ Scaled は計画を段 0 に落とし、Skip はそのノードを外す。操作ごとの扱いは §12.7 の表。
- `work_bytes` と `Work { shared, per_task }`（メモリの予算。§12.10）：描く間に、入力と出力の値のほかに使う作業領域の見積もり。`shared` は描く間に 1 つだけ持つ分（色の表・重みの表・途中の平面）、`per_task` は並列の仕事（`par_blocks` の 1 ブロック・1 タイル）ごとの分で、同時に動く仕事の数（プールのスレッドの数。呼び手が知っている）を `Work::total(tasks)` に渡して足す。`inputs` は `infer` と同じ形（持ち上げる操作はフレームの画像の形。フレームは順に当てるので 1 フレームぶん）。値を変えない。既定は 0（タイル・ブロック 1 つぶんの一時の領域は数えない）。値の数倍を持つ操作だけが上書きする：Indexed8 への `image.convert`（色の表）・平滑な `image.resize`（重みの表と列の作業。`imaging::resample::smooth_work`）・`render_all` で描く音声の 6 つ（`audio.gain`・`trim`・`fade`・`mono`・`normalize`・`resample`。出力 1 チャンネルぶん）・`paint.actions`（動作は順に当てるので、動作ごとの量の最大を `shared` で申告する。フレームの列はキャンバスの大きさで求める。差分の適用も全体の申告に収まる）。0 でない操作の一覧は `ops::tests::work_bytes_are_declared_where_values_are_multiplied` が見張る。
  - `paint.actions` の動作ごとの量（`PaintAction::work_bytes`）：塗りつぶしは `paint::fill::fill_work`。画素の集合 2 枚ぶん（同じ色の画素の集合と、それを集める間のタイルごとの語。連結なら、集めたあとは塗った画素の集合。1 枚は行を 64 ビットの語にそろえた `paint::mask::mask_bytes`）で、連結ならさらに区間の待ち行列の上限ちょうど（`paint::fill::queue_cap`：画素 2 つに 1 要素 ＋ 行の数の 2 倍 ＋ 65,536。1 要素 12 バイト）。待ち行列は描く前に上限ちょうどを `try_reserve_exact` で確保して伸ばさない（倍々に伸ばすと上限の 2 倍近くまで確保しうる。申告と、上限を超えたときの `Limit` が同じ式から決まる）。1px の市松を 8 連結で塗ると区間が 1 画素ずつになって待ち行列が画素の数に比例するので、上限で数える（ふつうの形では確保だけで触れる頁は少なく、見積もりは大きめに出る）。ストロークは画素の集合 1 枚 ＋ 筆の形の画素の列 ＋ 点の写し（どれも 1 点 16 バイト）。実測は §9.9。確かめ：`ops::paint::actions` の `work_covers_the_fill_and_stroke_buffers`・`paint::fill` の `work_counts_the_masks_and_the_whole_queue`、kura-devtools の `mem_smoke` の `png-fill-png`。
- 引数の指紋とノードの鍵（`op.rs`。段 10）：
  - `ParamSchema::append_field()`：追記だけの配列の引数（`ParamKind::Strokes`・`ParamKind::MaskStrokes`［M21］・M24 の `ParamKind::LiquifyStrokes`）の名前。ちょうど 1 つのときだけ返し、ない・2 つ以上なら None（差分の口を使わない）。`Registry::append_field(op, v)` は、`resolve` が使う実装（その版か、すぐ上の実装のある版）の記述から引く。
  - `params_digest(schema, 正規の引数)`：追記だけの配列があれば、その配列を要素ごとの連鎖（`append_chain`：blake3("kura-param-append-v1" ‖ 前 ‖ 要素の正規の JSON)）にし、残りの項目の正規の JSON と要素の数と合わせる。なければ正規の JSON そのまま（どちらもドメイン "kura-params-v1"）。追記した分だけ求め直せる（`params_digest_with_chain`）。既定値を書いたかどうかのような書き方の違いは別の指紋になる（キャッシュが外れるだけで、誤りにはならない）。
  - `node_key(op, 文書に書いた版, 引数の指紋, seed, enabled)`（"kura-node-key-v1"）。ノード ID と入力は含めない（ID は継ぎ足しでずれ、入力は実行器の指紋が足す）。移行するノードは、移す前（文書に書いたまま）の引数で数える。セッション（`Registry::doc_node_key`）と実行器（`compile`）が同じ式・同じ実装の記述で求める（`session_keys_equal_compile_keys`）。
  - どれもメモリの中だけで使い、保存しない。版をまたいで保つ約束もない。

### 7.2 引数の記述

- `OpParams::schema()` が、引数ごとの名前（serde のフィールド名と一致）・種類（整数・小数・真偽・列挙・矩形・点・大きさ・比・長さ（`Length`）・余白（`Margin`）・キャンバスの長さ（`CanvasLength`）・格子（`Grid`）・色・時刻・色の対応表（`PaletteEntries`）・アイテム・筆の点の列（`Strokes`）・フレームの区間（`FrameRange`）・EQ のバンドの列（`EqBands`。M17）・圧縮の比（`CompressionRatio`：数か `"inf"`。M18）・レベル（`Levels`：`{inBlack, inWhite, gamma, outBlack, outWhite}`。M19）・カーブの点の列（`Curve`：`[[x, y], …]`。M19）・チャンネルミキサーの行（`MixerRow`：`{r, g, b, constant}`（%）。4 つとも欠かせない。M19））・範囲・刻み・単位（px・%・度・dB・dBTP・LUFS・ms・サンプル・Hz・倍・EV）・既定値・表示の条件を返す。
- 表示の条件（`ParamSpec.visible`・`ParamSpec.hidden`。M12 の段 4、M19 段 4）：`Visible { key, values }` は「同じ操作の列挙の引数 `key` の値が `values` のどれかのときだけ、この引数を出す」（`spec(…).when(key, values)`）。1 段だけ（条件の引数は条件を持たない）で、値の検証・既定値には効かない（出さない引数も文書に書いたまま読み、既定値を持つ）。`hidden: bool`（既定 `false`、`spec(…).hidden()`。M19 段 4）はプレビュー段などで内部的に使う引数を汎用画面・詳細アコーディオン・スタック要約に出さない印で、`visible` を持たず他引数の条件先にもされない。値の検証・既定値・文書保存には効かず、画面（`OpsPanel`）は非表示引数への検証エラーも消さずノードの警告として出す。今の条件は `image.convert` の `colors`・`dither`（`format` が `indexed8` のとき）と `matte`（アルファを外す `gray8`・`rgb8`・`gray16`・`rgb16` のとき）、`audio.compress` の `lookaheadMs`（`style` が `clean`・`opto` のとき）、`adjust.hsl` の `hue`・`saturation`（`mode` が `adjust` のとき）と `colorHue`・`colorSaturation`（`colorize` のとき）、`adjust.channel_mixer` の `red`・`green`・`blue`（`mode` が `color` のとき）と `gray`（`monochrome` のとき）、非表示は `image.rotate` の `size`。条件の引数が同じ記述の列挙で非表示でないこと・非表示引数が条件を持たないことを `tests/conformance.rs` の `visibility_conditions_name_enum_params` が確かめる。記述は feature `specta` で TS に出し、bindings の定数 `EDIT_OPS`（今の版のカタログ）でフロントが読む。
- 元によるか（`ParamSpec.origin`。M14 段 1）：`free`（元によらない）・`ratio`（比で書ける。`Length`・`Margin`・`CanvasLength`）・`source`（元の座標・長さで書いた値。矩形・大きさ（`Size`。M19 段 4）・点・区間・標本の数・描いたもの・パレットの番号・格子。ただし `meta.anchor_pivot` の `offset` は 9 点の基準からのずれなので `free`）。結び付けられる出どころは `binds`（`grid`・`pivot`・`loop`・`frameMs`・`time`。出どころと引数の種類の組は、格子 → `Grid`、ピボット → `Point`、ループ → `FrameRange`、コマの時間 → 単位 ms の `Int`、秒 → 単位 samples の `Int` か `FrameRange` の片方）。レシピを作る画面が印と選び肢を出すためのもので、結果に効かないので直しても操作の版は上げない。付け忘れは `tests/param_origin.rs` が見張る（E53）。
- 範囲の外かどうかは schema から自動で調べる。`check` には意味の検証（矩形が入力の中にあるか）だけを書く。
- エディタの汎用の引数パネルは schema から組む。切り抜きの枠・波形のハンドル・ペンなど専用の UI が要るものだけ、操作の ID ごとに部品を差し替える。文言は `src/i18n/ja.ts` に置き、schema の名前をキーにする。

### 7.3 登録

```rust
// crates/kura-engine/src/ops/mod.rs — 操作を足すときは、ここに 1 行足すだけ
register_ops! {
    current: [ image::Crop, image::Flip, audio::Gain, … ],
    legacy:  [ /* 結果を変えた旧版。新しく作れないが、作り直しには使う（§8.4） */ ],
    retired: [ /* なくした操作の最後の版。カタログに出さず新しく作れないが、作り直しには使う */ ],
}
```

- マクロが作るもの：`(id, v)` から実装を引く表（legacy・retired を含む）、今の版の引数のタグ付き和（specta で TS の判別共用体になる）、UI 用のカタログ（current だけ）。
- 新しい操作は `ops/<分類>/<名前>.rs` を 1 つ作り（テストと `examples()` を含む）、表に 1 行足す。適合テスト（E9 ほか）は自動で当たる。ゴールデンは行を足す。

### 7.4 操作の一覧（M10 で作るもの。M14 段 1 で相対の指定の操作を足した）

| 分類 | 操作 |
|---|---|
| 画像の幾何 | `image.blank`（0 入力の空白画像生成。M20 段 1。§20.1）・`image.crop`・`image.canvas`・`image.pad`・`image.fit_canvas`・`image.trim_alpha`・`image.flip`・`image.rotate90`・`image.rotate`（任意の角度の回転。M19 段 4。§19.5）・`image.resize`（最近傍・box・bilinear・Lanczos3）・`image.transform`（自由変形：ホモグラフィ。M24 段 1。§24.1）・`image.perspective`（遠近の補正。M24 段 1。§24.2）・`image.warp`（制御格子ワープ。M24 段 2。§24.3）・`image.liquify`（ゆがみ：追記だけの筆跡ログと差分適用。M24 段 3。§24.4） |
| 画像の変換 | `image.convert`（画素の形式・減色・ディザ）・`color.convert`（標準 4 色空間への明示的 ICC 変換。M20 段 6。§20.6）・`palette.replace` |
| 画像の調整 | `adjust.exposure`・`adjust.tone`・`adjust.levels`・`adjust.curves`・`adjust.invert`・`adjust.posterize`・`adjust.threshold`（M19 段 1）・`adjust.white_balance`・`adjust.hsl`・`adjust.vibrance`・`adjust.color_balance`・`adjust.channel_mixer`（M19 段 2）・`adjust.auto_levels`・`adjust.auto_white_balance`（M19 段 5。§19） |
| 画像の効果 | `filter.gaussian_blur`・`filter.unsharp_mask`・`filter.vignette`・`filter.noise`（M19 段 3。§19） |
| レイヤー合成・効果 | `layer.blend`（v1 通常モード・任意マスクは M20 段 1［§20.1］。v2 全 20 合成モード・`composite: over / atop / mix` は M22 段 1［§22.1］）・`layer.effects`（境界線・ドロップシャドウ・外側光彩・内側光彩。M25 段 3 の計画［§25.4］） |
| 文字と図形 | `text.render`（固定素材フォントからの直接組版・描画。M25 段 1 の計画［§25.2］）・`shape.render`（図形 7 種・3 次ベジェパス・塗り・線。M25 段 2 の計画［§25.3］） |
| マスク | `mask.shape`・`mask.paint`・`mask.combine`・`mask.refine`・`mask.wand`・`mask.color_range`・`mask.fill`・`mask.erase`（M21 段 1〜2。§21） |
| スプライト | `sprite.split_grid`・`sprite.pack_grid` |
| 描画 | `paint.actions`（v1 ペン・消しゴム・塗りつぶしは §10。v2 柔らかい筆・柔らかい消しゴム・グラデーション・下の画素を読む修正 6 種は M23 の計画［§23］） |
| メタデータ | `meta.set_grid`・`meta.set_pivot`・`meta.anchor_pivot`・`audio.set_loop` |
| 音声 | `audio.trim`・`audio.fade`・`audio.gain`・`audio.normalize`・`audio.resample`・`audio.mono`・`audio.eq`（M17 段 2。§18.5） |

- 段 5 で、画像の幾何・変換・スプライト（`layers.flatten` を除く）・描画・`meta.set_grid`・`meta.set_pivot` を入れた。各操作の約束はソースの冒頭（`crates/kura-engine/src/ops/<分類>/<名前>.rs`）に書く。
  - `image.canvas`：`rect` は新しいキャンバスを入力の座標で表す。`fill` が null（透明）なら、アルファのない形式はアルファ付きになる（広げる部分がなくても。形は引数と入力の形式だけで決まる）。Indexed8 はパレットの透明な色・同じ色を使い、なければ後ろに足す（256 色でいっぱいなら `Unsupported`）。`sprite.pack_grid` の `fill` も同じ。
  - `image.trim_alpha`：`threshold` 以下のアルファを透明とみなす。全部が透明なら左上の 1×1（ADR-147）。フレームの列は `union`（合併でキャンバスごと切る）か `perFrame`（キャンバスを保ち、各フレームを切って位置を持たせる）。`union` で合併と重ならないフレーム（全部が透明とみなす画素）は、そのフレームの左上の 1 画素を新しいキャンバスの左上に置く（パレットを変えない）。中身で大きさが決まるので持ち上げない。
  - `image.resize`：幅・高さは画素・比・自動（縦横比を保つ）。大きさが決まらない入力の自動の軸は、もう一方の軸から求めた上限（`max_dim` で切る）を推論にする。
  - `image.convert`：フレームの列は 1 つのパレットにそろえるので、持ち上げずに全フレームを扱う。
  - `sprite.split_grid`：格子は引数で渡す（推論で数が分かるように。エディタはメタデータの格子を初期値にする）。`skipEmpty` で透明なセルを除く。メタデータは最初のセルの座標に写し、格子は消す。`sprite.pack_grid`：キャンバスをセルにして並べ、格子を書く。分割してから同じ格子で結合すると元に戻る（E14）。
- `layers.flatten` は作らない（ADR-249 (2)）。レイヤーを読むデコーダ（M22。§22.4）は、読んだレイヤーを文書の背骨と枝に展開するので、平坦化はその文書を描くことになる（既定の `DecodeOptions` では今の aseprite・PSD のデコーダと同じく合成済みの画像を出す）。M19 以降に足す操作（調整・効果・合成・マスクなど）は docs/roadmap.md の M19〜M26 の段で、この表に足す。M19 の調整・効果・回転の仕様は §19、M20 の `image.blank`・`layer.blend`・`color.convert` の仕様は §20、M21 の `mask.*` 操作群の仕様は §21、M22 の `layer.blend` v2・レイヤー文書構造・PSD/aseprite レイヤー読み・`psd-kura-enc/1` の仕様は §22、M23 の `paint.actions` v2（柔らかい筆・柔らかい消しゴム・グラデーション・下の画素を読む修正 6 種・ストリーミング描画・背景／画像レイヤー非破壊描画）の仕様は §23、M24 の変形 4 操作（自由変形・遠近の補正・ワープ・ゆがみ・選択範囲変形・`SpaceMap::Reset` 通知）の計画は §24、M25 の文字・図形・レイヤー効果（`Value::Font`・`text.render`・`shape.render`・`layer.effects`）の計画は §25。
- 段 6 で、`audio.trim`・`audio.fade`・`audio.mono`・`audio.set_loop`・`audio.normalize`・`audio.resample` を入れ、`audio.gain` を核に書き直した（値は同じ。ゴールデンは変わらない）。約束はソースの冒頭に書く。
  - `audio.trim`：`[start, end)`（フレーム。end が null なら終わりまで）。標本はそのまま写す（整数だけ）。ループ点・マーカーは `TimeMap::Segments`。空・長さを超える区間は断る。
  - `audio.fade`：`fadeIn`・`fadeOut`（フレーム）と `curve`（`linear`・`equalPower` = sin(πt/2)）。フレーム i の倍率は、イン c(i/a)・アウト c((N−1−i)/b) の積。長さ 0 は何も変えない（E17）。長さを超えるものは断る。
  - `audio.gain`：`(f64(x) · 10^(dB/20)) as f32`。0 dB は何も変えない。
  - `audio.mono`：チャンネルの順に f64 で足してチャンネルの数で割る。1 チャンネルはそのまま。
  - `audio.set_loop`：`loop`（`{start, end}`、end は含まない、0 ≤ start < end ≤ 長さ）か null（消す）。メタデータを書く操作。
  - `audio.normalize`：`target`（−69〜0 LUFS、既定 −23。ゲートは厳密な「>」なので −70 ちょうどには届かない）と `peakLimit`（−30〜0 dBTP、任意）。利得は、利得をかけたあとの積分ラウドネスがちょうど目標になる値で、`audio.gain` と同じ式で当てる（同じ dB のゲインとビット単位で同じ）。利得をかけると絶対ゲートをまたぐブロックが入れ替わるので、1 回の計測の差（目標 − 積分ラウドネス）では届かないことがある（静かな区間がゲートを越える入力で 1.6〜3.3 LU ずれた）。そこで計測したブロックのパワーを大きい順に並べ、上から m 個が絶対ゲートを通る利得の区間ごとに、相対ゲートは利得によらないので積分ラウドネスが「利得 + 定数」の直線になることを使い、区間の中に入る解を厳密に求める（`Measured::gain_to`。O(n log n)。|利得| が最小の解）。ブロックが 1 つでもあれば、−70 LKFS より静かな入力も含めて −69〜0 のどの目標にも届く（ChaCha8 で作った多区間の入力と、反復では届かなかった 81 段の階段の形で確かめる）。トゥルーピークが上限を超えるなら上限にちょうど届くまで下げて `GainLimited` の警告、計れない（ブロックのパワーがすべて 0（無音）・4 区間（⌊(fs + 5)/10⌋ 標本の 4 倍。約 400 ms）に満たない・3,363 Hz 以下・NaN や ∞ の標本）ときは何も変えずに `LoudnessUnmeasurable` の警告。
  - `audio.resample`：`rate`（1,000〜768,000 Hz）。多相 FIR（§8.3）。出力の長さは round_half_even(frames · to / from) で、ループ点・マーカーは `TimeMap::Rate`。同じレートなら何もしない。係数の表が `min(max_value_bytes, 256 MiB)` を超える組み合わせと、出力が 0 フレームになる入力は断る。
- M14 段 1 で、相対の指定の操作を入れた（約束はソースの冒頭）。どれも画素を動かすだけ・整数だけで、ある入力の形について、計算した矩形の `image.canvas`・計算した点の `meta.set_pivot` と値・メタデータ・警告が同じになる（E51。実装も canvas・set_pivot の部品を使う）。引数が入力の形だけで推論のときに決まるので、文書の引数がそのまま意図（「上下左右に 2px」「64×64 の中央」「下中央」）になり、一括でアイテムごとに大きさが違っても同じ意味で当たる。既存の操作の版は上げていない。
  - `image.pad`：上下左右の余白（`{"px": n}`、負で削る。±2^31・`{"scale": 比}`、その軸の入力の長さに対する比を偶数への丸め。分子 0〜2^16・分母 1〜2^16）。出力は幅 `w + left + right`・高さ `h + top + bottom`（1 以上・`max_dim` 以下）で、新しいキャンバスは入力の座標の `(−left, −top)` から。`fill` の意味は canvas と同じ。持ち上げはキャンバスいっぱいのフレームの列だけ。大きさの決まらない入力は、上限の長さで求めた大きさを上限（`max_dim` で切る）にして推論し、実際の大きさで 0 以下・上限を超えるなら実行で断る。ドット絵の倍率にそろえる指定は持たない。
  - `image.fit_canvas`：出力の大きさ（各軸 `px`・`scale`（1 より小さくしない）・`keep`・`multipleOf`（切り上げ。n は 1〜2^16）・`pow2`・`longest`（入力の長い辺））と 9 点の基準（`anchor`）。中身の位置は ⌊(外 − 中)·a/2⌋（a は左・上 0、中央 1、右・下 2。割り切れない中央は中身が左・上へ 0.5px 寄り、広げる余りの 1px は右・下に付き、狭める余りの 1px は左・上から削る）。画像より小さくなる大きさは `allowCrop` がなければ断る（大きさが決まっていれば推論で、決まらなければ実行で。一括で黙って切らない）。`keep`・`multipleOf`・`pow2`・`longest` は縮まない。大きさの決まらない入力は、`px` の軸は決まった長さ、ほかは上限の長さで求めた上限（どれも長さについて単調）を推論にする。
  - `meta.anchor_pivot`：ピボットを 9 点の基準（⌊w·a/2⌋・⌊h·a/2⌋。フレームの列はキャンバス。トリムしたフレームも受ける）と整数のずれ（`offset`）で決める。画像の外なら引数 `offset` の誤りで、黙って詰めない（大きさの決まらない入力は実行で確かめる）。
  - 3 つとも、範囲の描画（`REGION`）とプレビューの段（pad・fit_canvas は `Scaled`、anchor_pivot は `Skip`）を canvas・set_pivot と同じ考え方で持つ。pad の段の引数は、等倍の矩形を canvas と同じく段に縮めて段の入力との差を各辺の px にしたもの、fit_canvas の段の引数は等倍の出力の ⌈n/2^k⌉ の px（`allowCrop` を入れる）。エディタの「操作を追加」には M14 段 7 から出す（余白は「px｜%」と数（px は負で削る）、キャンバスの長さは「元のまま｜px｜%｜倍数に切り上げ｜2 の冪に切り上げ｜長い辺に合わせる」と数、9 点は 3×3 のボタン。`opsCatalog.ts` の `controlFor`）。

## 8. 決定性と版

### 8.1 保証の段

| 段 | 保証すること | 条件 |
|---|---|---|
| R1（値） | 同じ文書・同じ元なら、エンコード前の値のダイジェストが永久に一致する | aarch64-apple-darwin で、固定のコーデックだけを通る |
| R2（ファイル） | 出力ファイルのバイト列も一致する | R1 に加えて固定のエンコーダ |
| 整数だけの操作 | すべてのターゲット（Linux を含む）で一致する | CI の ubuntu で確かめる（ADR-142・ADR-209） |
| 浮動小数の操作 | ゴールデンをターゲットごとに持つ | — |
| 環境依存 | 一致を約束しない（同じ macOS でも HE-AAC は実行ごとに値が揺れた）。コーデックの識別子と環境の版（`DecodeStamp.env`・`EncodedStamp.env`）を記録し、読んだ元にアンカーを作り（§9.4）、画面に「環境に依存」と出す | ImageIO・AudioToolbox・ffmpeg を通るとき |

- 版の作り直しの照合（§8.6）は値のダイジェスト（R1）で行う。可逆形式（PNG・WAV・FLAC・GIF）は、中身が同じならバイト列の違いで作り直しを失敗にしない。
- バイト列（R2）はコーデックのゴールデン（§8.5）で見張る。依存の更新などで固定のエンコーダのバイト列が変わったら、エンコーダの約束の版を上げる（同じ版のまま黙って変えない）。デコーダが読む値（R1）は変えない（§8.4）。

### 8.2 規則（`crates/kura-engine/clippy.toml` で機械的に強制する）

1. 超越関数（`powf`・`exp`・`ln`・`log10`・`sin`・`cos` など）は `kura_engine::math` だけを使う。中身は `libm` クレート（版を `=` で固定）。OS の libm は版や OS で結果が変わるため。`sqrt`・`mul_add`・`round_ties_even`・飽和する `as` の変換は IEEE で一意なので使ってよい。
2. 並列は `determinism::par_blocks`（ブロックの添字の順に集める）だけを使う。rayon のほかの口（`into_par_iter`・`par_iter`・`par_chunks`・`join`・`scope`・`spawn`・`for_each`、`sum`・`reduce`・`fold`・`try_*`・`min_by`・`max_by`・`find_any`・`par_bridge`、`current_num_threads` など）と `std::thread::spawn`・`scope` は使わない（`par_blocks` の中の 1 か所だけ許す）。
   - 並列の分け方（`TILE`・`BAND_ROWS`・`AUDIO_BLOCK`（段 6。M13 段 1 からは音声で使っていない）・音声のチャンク `value::AUDIO_CHUNK`（65,536 フレーム。M13 段 1。どの約束の形式（ダイジェスト・kura-peaks・配信の URL）にも出さない））は速さとメモリのためだけの値で、変えても結果が変わらないように書く。
   - 浮動小数の総和は `determinism::sum_blocks` で取る：先頭から `SUM_BLOCK`（4,096 要素。**凍結**）ずつの区間の部分和を区間の順に足す。区間の切り方は結果に効くので、並列の分け方とは別の定数にしてある。変えるなら使う操作の版を上げる。`sum_ordered` は、ほかの決まった区切りで取った部分和を順に足すときに使う。
   - 浮動小数の `max`・`min` は `math::max`・`min`（IEEE 754-2019 の maximumNumber・minimumNumber。NaN は捨て、-0 < +0）を使う。std の `f64::max`・`min` は ±0 のどちらを返すかが決まっていない。
   - 等しい要素の扱いが std の版で変わりうる `sort_unstable*`・`select_nth_unstable*`・`binary_search*` は使わない（安定な `sort`・`sort_by`、`contains` などを使う）。
   - エンジンはスレッドプールを作らない（段 10）。`par_blocks` は呼ばれたスレッドのプールで回り、プールは呼び手が作って、その `install` の中で描く（kura-core の `EngineRuntime`。§12.11）。`tests/rules.rs`（`engine_src_creates_no_pools`）が、src（テストのモジュールを除く）に `ThreadPoolBuilder`・`.install(`・`::install`（UFCS の `rayon::ThreadPool::install(&pool, ..)`・`<ThreadPool>::install`・関数として取り出す `ThreadPool::install`）・`build_global` がないことを走査で確かめる（テストはプールを作るので、clippy.toml では禁じない。走査の確かめは `pool_scan_sees_code_and_skips_tests`）。
   - 段 10 で clippy.toml に足した禁止：rayon の `ThreadPool` の口（`join`・`scope`・`scope_fifo`・`in_place_scope*`・`spawn`・`spawn_fifo`・`spawn_broadcast`・`broadcast`・`current_num_threads`）、`rayon::scope_fifo`・`in_place_scope*`・`spawn_fifo`・`broadcast`・`spawn_broadcast`・`join_context`・`max_num_threads`、`par_sort*`（unstable を含む）・`par_chunks_exact*`・`par_rchunks*`・`par_windows`・`par_split*`・`par_chunk_by*`・`par_extend`、`std::thread::Builder::spawn`・`spawn_scoped`。
   - 段 10 の検証で足した禁止（`into_par_iter`・`par_iter` を通さずに並列のイテレータを作る口。`collect`・`map` などの終端は禁じていないので、作る口で止める）：`rayon::iter` の `split`・`repeat`・`repeat_n`・`repeatn`・`once`・`empty`・`walk_tree`・`walk_tree_prefix`・`walk_tree_postfix`、`ParallelDrainRange::par_drain`・`ParallelDrainFull::par_drain`、`rayon::str::ParallelString` の `par_chars`・`par_char_indices`・`par_bytes`・`par_encode_utf16`・`par_split`・`par_split_inclusive`・`par_split_terminator`・`par_lines`・`par_split_whitespace`・`par_split_ascii_whitespace`・`par_matches`・`par_match_indices`、`ParallelSlice::par_split_inclusive`・`par_array_windows`、`ParallelSliceMut::par_split_inclusive_mut`（26 個）。
   - 決定性の約束は値（ダイジェスト）だけ。複数のブロックが誤りを返したとき、`par_blocks` がどれを返すかはスケジュールで決まる（中止と上限が同時に起きたときに `Canceled` か `Limit` か、などは約束しない）。描けた値はスレッドの数によらない。
3. 乱数は ChaCha8 だけ。種は `determinism::seed(node.seed, 元のハッシュ, 用途)`（kura-core の `splitmix64`・`fnv1a64` と同じ値）で作り、鍵は `key_from_seed`（splitmix64 で 32 バイトに広げる。rand_core の `seed_from_u64`・`from_rng` は禁止）。乱数の流れは**絶対位置**で決める（`rng_at`：画像は行、音声はチャンネルを流れにして、列の中の位置へシークする）。タイル・ブロック・フレームの番号を流れに使わない。アニメのフレームはどれも同じ乱数になる（ディザのちらつきを防ぐ）。種がノード ID・画面の操作の順・一括の並びに依存しないので、エディタと一括で同じになる（E4・E5）。
4. 出力に効く場所で `HashMap`・`HashSet`・`RandomState`・`DefaultHasher` を使わない（`BTreeMap` か並べた `Vec`）。
5. 描画の中で時刻・環境変数・引数（`env::var*`・`vars*`・`args*`）を読まない。`#![forbid(unsafe_code)]`。メモリの予算（§12.10）の一括の待ちは、中止を 2 ms ごとに見回るのに `Condvar::wait_timeout` を使う。待つのは描く前（プールの外）で、時刻を読まず、値にも効かないので、この規則に反しない。ベンチの時計は呼び手が渡す（`testing::bench::measure`）。
6. 結果に効く依存は Cargo.toml で `=` で版を固定する（libm・blake3・rand_chacha、コーデックの png（M16 段 6 から書き出しだけ）・zune-jpeg・jpeg-encoder・gif・image-webp・resvg（miniz_oxide は段 6 で dev 依存へ）、nanomp3。段 6〜M16 段 9 は symphonia の部品のクレート（と、直した写し。§9.7・§9.8）も固定していたが、FLAC・Vorbis・ALAC・AAC の読み取りを M16 段 1〜4 で自作にし、段 10 で外した（ADR-216・ADR-227））。段 7 の Ogg Vorbis の表はワークスペースの `vorbis-tables`（生成物を SHA-256 で凍結）。上げるのは、ゴールデンが通るときだけ。SIMD の経路がターゲットで値を変えうる依存は、SIMD の feature を外す（zune-jpeg の neon・x86、jpeg-encoder の simd、nanomp3 の wide）。ほかの依存（dev 依存を含む）がついでに有効にしていないかを `scripts/check-engine-features.sh` が確かめ、CI でも回す。serde_json は固定しない（正規の JSON は自前で書き、読み込みは `float_roundtrip` で正しく丸めるので、結果は版によらない）。

### 8.3 数値計算は自前で書く

ラウドネス（ITU-R BS.1770-4 とトゥルーピーク）・サンプルレート変換（窓付き sinc の多相フィルタ）・リサイズの重み・ディザ・減色は、`math` を通して自分で書く（ADR-138）。第三者のクレート（ebur128・rubato・fast_image_resize など）は OS の libm を呼ぶことがあるので、dev 依存の照合相手とベンチの比較にだけ使う。

段 6 で凍結した式（詳しくはソースの冒頭。ADR-148）：

- **ラウドネス**（`analysis::loudness`）：K 特性は 2 次の直接形 I を 2 段、状態は f64。係数は libebur128 の式（`math::tan` で事前に歪めた双一次変換）で、2 段目の分子に `d(48 kHz) / d(fs)` を掛けて、どのレートでも BS.1770 の 48 kHz の表と同じ周波数特性にする（libebur128 は掛けないので 192 kHz で 0.03 dB ほど違う）。ゲーティングは S = ⌊(fs + 5)/10⌋ 標本ずつの二乗和の区間から 400 ms のブロックを `((q0 + q1) + q2) + q3` の順に作り、−70 LKFS と −10 LU のゲートをエネルギーで厳密な「>」で比べる。チャンネルの重みはチャンネルの数で決める（L・R・C は 1、4・5・6 チャンネルのサラウンド（Ls・Rs）と 8 チャンネルの側方は 1.41、8 チャンネルの後方は 1、LFE は計らない）。標本に NaN・∞ があれば、どの値も NaN（計れない）。トゥルーピークは Annex 2 の 48 タップ（12 タップ × 4 相）で、どのレートでも 4 倍にして、サンプルピークとの大きいほう。EBU Tech 3341 の試験信号 1〜6（と 44.1 kHz）で ±0.1 LU、トゥルーピークの 15〜19 で +0.2／−0.4 dB に入ることを確かめる（E19）。
- **サンプルレート変換**（`audio::resample`）：g = gcd(from, to)、L = to/g・M = from/g の多相 FIR。タップは K = 256 · from / min(from, to)（偶数に切り上げ）、遮断 0.963 × 低いほうのナイキスト、Kaiser 窓 β = 14.8（I0 は級数）。係数は相ごとに和で割って直流をちょうど通す。積和は f64 で k の順、最後に 1 回だけ f32 に丸める。位置は u128 で正確に。入力の範囲の外は 0。阻止域は −142 dB 以下、−0.1 dB の点は 0.942 × ナイキスト。係数の表はダイジェストで凍結している（`table_is_frozen`）。

### 8.4 版の方針

約束の単位は `(操作 ID, 版)`。同じ版・同じ引数・同じ入力なら、永久に同じ出力を返す。

| 変えたいもの | やること | 古い文書を作り直すと |
|---|---|---|
| 速くする（結果は同じ） | そのまま変える。ゴールデンと、遅い参照実装との差分テストが通ること | 同じ |
| 結果を変える（不具合の修正・改良） | 操作の版を上げ、旧版の実装を `legacy` に残す。旧版は新しく作れないが作り直しには使う。エディタは「古い版の操作です。更新すると結果が変わります」と出し、利用者が選んだときだけ書き換える | 旧版の実装で同じ |
| 引数の形だけ変える | 版を上げて `migrate` を書く。旧版のゴールデン（例の引数・入力も凍結してある）を移行して描くと旧版の値になるなら、旧版の実装は消してよい（ゴールデンのテストが自動で確かめる） | 同じ |
| 全体の規則（メタデータの写し方・丸め・量子化など、どの操作にも効く約束） | `doc::RULES` を上げ、古い規則の実装も残す。描画（`render`）は文書の `rules` で写し方を選ぶ。新しい文書は今の規則で作る。操作のゴールデンには今の規則の行を足し、古い規則の行も照らし続ける | 古い規則で同じ |
| 文書の型の項目 | 文書の `schema` を上げ、`SCHEMA_STEPS` に移行を 1 つ足す（形だけを移す。`rules` は変えない）。文書の型は知らない項目を受け付けないので、項目を足したら必ず上げる | 同じ |
| 固定のエンコーダのバイト列（依存の更新を含む） | エンコーダの約束の版を上げる（`png-kura-enc/1` → `/2`）。旧版は残さなくてよい（照合は値で行う。§8.1）。外した旧版の識別子は `codec::RETIRED_ENCODERS` に足す（記録がその書き手の版は、GC が値だけで照らして手放し、版に戻すは今の書き手で書き直す。§14。ADR-224） | 値は同じ |
| Platform・External のデコーダの変換の約束 | 変換の約束を変えたら識別子の版を上げる（`imageio-dec/1` → `/2`、ffmpeg は引数のゴールデンが見張る）。旧版は残さない（作り直しはアンカーから読む。§9.4） | アンカーで同じ |
| 固定のデコーダが読む値 | 変えない。どうしても変えるなら、デコーダの約束の版を上げ、旧版を `CodecSet::add_legacy_decoder` で残す。作り直しは記録した識別子のデコーダで読む（`decode_with`） | 旧版のデコーダで同じ |
| 固定のデコーダを外す（依存をなくす） | 旧版の読み手に `Decoder::retiring` の印を付け、kura-core の移し替えのジョブ（`edit::retire`。§9.4）で、その読み手で読んだ版の入力にアンカーを作ってから外す。外した識別子は `codec::RETIRED_DECODERS` に足す（同じ識別子のデコーダはもう足せない。デコーダのゴールデンのそのファイルは照らさない。M16 段 10 の symphonia の Vorbis・AAC。ADR-227） | アンカーで同じ（アンカーがなければ `DecoderGone`） |
| 操作をなくす | なくさない。最後の版を `retired` に移す（カタログに出さず新しく作れないが、作り直しには使う） | 作り直せる |
| 解析の結果を変える | 解析の版を上げる。操作が申告する解析は旧版を `legacy` に残し、申告する操作の版も上げる（申告は操作の版ごとに固定する。今の版の操作は解析の今の版を申告していなければならず、`Engine::new` が確かめる）。表示だけの解析は旧版の実装を消して `dropped` に載せてよい（§11.1） | 操作が使う解析は旧版で同じ |

- エンジンの版（semver）は記録するだけで、作り直しに使う実装の選択には使わない。選ぶのは `schema`・`rules`・`(op, v)`・コーデックの識別子（`"png-rs-dec/1"` のように読み書きを分け、約束の版を含む）だけ。
- 文書のスキーマの移行は、表（`doc::SCHEMA_STEPS`）の関数で 1 段ずつ行う（スキーマ n → n+1。上げたら 1 つ足し、消さない）。スキーマ 1 → 2 は `rules: 1` を足す。
- 引数は、版の解決（`Registry::resolve`）の前に正規の JSON に往復させる。`migrate` には正規の形の引数が渡り、戻り値も正規の形に直す（メモリ上の `5.0` と読み直した `5` で、移行の結果が分かれない）。
- 実装のない古い版は、すぐ上の実装のある版（旧版・退役した版のこともある）の `migrate` で移し、その版の実装で描く。v1（消した）→ v2（旧版）→ v3（今）のように、旧版を経由する鎖も表せる。「新しすぎる版」は、実装のある版（旧版・退役した版を含む）の最大より上の版。
- 未知の操作・新しすぎる版・移せない版・新しすぎるスキーマ・知らない規則の版・知らない項目は、読み込み（`Engine::load`）でエラーにする（E8）。
- 旧版を見分ける口（M14 段 1）：`Registry::status(op, v)` が `Current`・`Migrated { current }`（実装のない古い版を今の版へ移す。結果は同じ）・`Legacy { uses, current }`（結果を変えた旧版の実装、またはそこへ移す古い版で描く）・`Retired { uses }`（なくした操作）を返す。使う実装は `resolve` と同じで、知らない操作・新しすぎる版は誤り（移せない版は引数を見ないと分からないので `resolve` が断る）。レシピの読み込み・事前チェックがこれで印を出す。旧版を含むレシピは、保存した文書と同じく旧版の実装で当て続ける（更新は利用者が見本で開いて選んだときだけ。E48・E52）。同じ ID の旧版の版は今の版より小さい（登録で確かめる。これで「今の版より上なら新しすぎる」が成り立つ）。
- 実装を消した古い版のノードを触ったとき（M18 段 4。初めての例は `audio.eq` v1 → v2）：状態が `Migrated` のノードに引数の手（`SetParams`・`SetParam`・`AppendItems`）を確定するときは、ノードの版を今の版にし、移した正規の引数に手を当てる（結果は同じ）。古い版を指した `AddNode` も今の版で足す。旧版（`Legacy`）・退役した版・引数でない手（オン・オフなど）は版を変えない（旧版は結果が変わるので、利用者が選んだときだけ）。古い Kura で開いたときに、新しい引数を持つ古い版のノードを「新しすぎる版」と言えるように。画面は、操作のカタログ（`OpDescriptor.migrated`。`Migrated` の版の並び）を見て、その版のノードの欄を今の版の記述で出す（「古い版で作られています」とは出さない。レシピの行の要約も同じ。結び付けは今の版だけ）。

### 8.5 ゴールデン

- `crates/kura-engine/goldens/<操作>/v<版>.jsonl` に、1 行に 1 つ、正規の JSON で `{"digest","inputs","name","params","rules","target"}` を並べる（`rules` は描いたときの全体の規則の版。1 のときは書かない）。ファイル名は `v<版>.jsonl` ちょうど（`v01` などの別名は失敗）。例の引数と入力の作り方（`testgen`。市松模様、乱数の画素、スプライトシート、乱数の音声など）も凍結するので、実装を消して移行した版（E7）や旧版（E6）も、今の登録表で解決して描き、凍結した値と照らす。バイナリのフィクスチャは原則として置かない（例外は下の「フィクスチャ」）。
- `target` は、整数だけの操作（`Numeric::Exact`）は `*`（すべてのターゲットで同じ値）、浮動小数を使う操作は `aarch64-macos` など。数値の性質は例の引数ごとに `numeric_for` で決まる（`image.resize` の最近傍の例は `*`、平滑なフィルタの例はターゲットごと）。浮動小数の操作の行は主なターゲット（aarch64-macos）にだけ必須で、ほかのターゲットでは、あれば照らす。数値の申告と行のターゲットが食い違えば失敗にする（申告を変えて照合を逃れられないように）。
- **ゴールデンは追記だけ**。既存の値を書き換えたら、その変更は通さない（マイグレーションと同じ扱い。CLAUDE.md の「やってはいけないこと」）。`scripts/check-goldens-append-only.sh` が基準のコミットからの差分で消えた・変わった行を見つけ、CI でも回す。
- 足りない行は `KURA_BLESS=1 cargo test -p kura-engine --test golden` で追記できる（既存の行は変えない。すべての操作を照らし終えてから、どこにも食い違いがないときだけ追記する）。例を消す・変える、同じ例・ターゲット・規則の行が 2 つある、今の登録表で描けない版のファイルがある、のどれも失敗にする（例は変えずに、新しい名前の例を足す）。
- 追記だけの検査（`scripts/check-goldens-append-only.sh`）は、改名（`git mv`）も旧いパスの削除として見て、ファイルを消した・改名したら失敗にする。
- bless は今の出力をそのまま凍結するだけなので、凍結する前に、画素や標本を直接確かめるテストで正しさを確かめておく。
- **作り直しの見本集**（§8.6 の 1）：`goldens-replay/replay.jsonl` に、複数のノードの文書（保存した JSON）・入力の作り方・値のダイジェストを凍結し、`Engine::load` で読み直して描いて照らす（`tests/replay.rs`）。凍結した `doc` が正本で、凍結したときのスキーマのまま読む（スキーマ 1 の見本はスキーマの移行を通る）。見本の定義（`examples()`）は、凍結した文書を今のスキーマへ移したものと一致すること、まだ凍結していない見本を足すことだけに使う。スキーマを上げたら、今のスキーマの見本を新しい名前で足す。`goldens-replay/` には `replay.jsonl` のほかのファイルを置けない。
- **コーデックのゴールデン**（`tests/codec_golden.rs`）：`goldens-codecs/<コーデックの ID（/ は @）>.jsonl`。ID は読み取り（`-dec`）と書き出し（`-enc`）で別にする（片方の版上げで、もう片方の照合が外れないように）。
  - エンコーダ（R2）`png-kura-enc@1.jsonl`（M16 段 7 から。前の `png-rs-enc@1.jsonl` は今ないエンコーダのファイルなので照らさない）：書いたバイト列のダイジェスト（`file`）と、それを読み直したデコーダの ID（`decoder`）・値のダイジェスト（`value`）。読み直しは、記録したデコーダ（旧版を含む）で照らす。バイト列が変わったら、エンコーダの約束の版を上げる。今ないエンコーダのファイルは照らさない（版を上げた旧版）。依存のクレート（gif の weezl・jpeg-encoder など）を上げてバイト列が変わったときも、ここで気づく。読み直しのデコーダが値の再現を約束しない行は `value` を持たず、書いたバイト列と、読み直した形（長さ・レート・チャンネル）だけを照らす。段 7・8 の `ogg-vorbis-kura-enc@1.jsonl` の 35 行は、そのころ再現できなかった symphonia の Vorbis（`/2`）で読み直す行で、段 9 からは後の版（`/3`）で形だけを照らし（`SUPERSEDED`）、`/3` で読み直した値は新しい名前の行（`<名前>-dec3`）が凍結する（ファイルは 70 行）。再現できるデコーダなのに `value` がない行、再現できないデコーダなのに `value` がある行は失敗にする。自作の Ogg Vorbis のバイト列は浮動小数の計算で決まるが、照合で aarch64 と x86_64 の一致を確かめたので、ほかのターゲットでも同じ行を照らす。CI は照合用の C なしで回るので、`ogg-vorbis-kura-enc@1.jsonl` は kura の範囲で選ばれる 16 のテンプレート（8 つのレートの族 × stereo・uncoupled。X は 96・192 kHz）と 9 レートそれぞれの stereo・uncoupled・1〜8 チャンネル・q −1 と 10・26 kHz 以上の衝撃（`bursts`。aoTuV の M3）・大きくなっていくトーン（`swell`。M9）を短い長さで覆い（段 8 までに 35 行。44.1 kHz・品質 0 の衝撃の 2 行は aoTuV の M2 にも届く。段 9 で `-dec3` の 35 行が加わった）、`ogg_templates_are_covered` が覆いの抜けを失敗にする（心理モデルの係数・M2・M3・M9 の定数を 1 つ変えると、2〜8 行が落ちることを確かめた。M2 の前の判定（`postnoise_detection` の閾値）の変更には、照合のテストを含めてまだどのテストも気づかない）。
  - デコーダ（R1 のうちデコーダだけの経路）`png-rs-dec@1.jsonl`：下の層で組んだファイル（`testfiles::FileGen`：1/2/4 ビット・tRNS・インターレース・64 ビットの浮動小数・拡張形式・他のツールのメタデータ・大きさの分からない data など）を読んだ値のダイジェスト。凍結した行は、その ID のデコーダ（今の版か旧版）で読んで照らし、その ID のデコーダがなければ失敗にする。
  - どちらも追記だけの検査の対象。再現を約束しないデコーダ（`reproducible()` が偽。SVG と Platform・External）は、デコーダのゴールデンに入れない（入れようとすると失敗にする）。それらは他のデコーダの読み取りとの照合（`tests/fixtures.rs`）で確かめ、編集するときはアンカーを作る（§9.4）。
- **解析のゴールデン**（`goldens-analysis/<ID>/v<版>.jsonl`。§11.5）：例ごとに正規の結果（2 KiB 以下のとき）とダイジェスト。追記だけの検査の対象。
- **共有のテストベクタ**（`crates/kura-engine/tests/vectors/`）：Rust と TS で同じ規則を実装するもの（描画の筆・ピクセルパーフェクト・点の列の詰め方・重ねる式）の入出力を、エンジンが JSON で凍結する（`tests/paint_vectors.rs`。足りなければ `KURA_BLESS=1`）。フロントは `src/lib/paint.test.ts` が同じファイルを読んで照らす。フィクスチャと同じく、消す・変えるのを認めない（追記だけの検査が見る）。
- 入力の作り方（`testgen::InputGen`）は凍結する（例の値が変わるため）。足すだけ。段 7・8 で、`bursts`・`swell`（Ogg Vorbis のゴールデン）、`upscale`・`crop`・`spriteSheet`・`swatches`（`count` 色を `clear` 未満の番号だけアルファ 0 で）・`pixels`（画素を 1 つずつ）・`nonFinite`（指定の位置の標本を NaN・±∞ に）を足した。NaN を含む入力の値のダイジェストは、§8.6 のとおり NaN のビット列をそろえるので安定する。
- **フィクスチャ**：自前のエンコーダでは作れない形（非可逆の WebP、libjpeg のプログレッシブ、他のツールの PSD など）は、他のツールで作った小さなファイルを `crates/kura-engine/fixtures/` に置く（作り方・道具の版は fixtures/README.md）。`tests/fixtures.rs` が他の実装の読み取り（sips・dwebp・djpeg・ImageMagick の PNG）と照らし、`FileGen::Fixture` でデコーダのゴールデンにも入れる。フィクスチャは消す・変えるのを認めない（追記だけの検査が見る）。

### 8.6 ダイジェストと作り直しの確認

- 値のダイジェスト（`Value::digest`。凍結する）：BLAKE3 に、ドメイン（長さ u64 ＋文字列）に続けて次を書く。数はすべて固定の幅のリトルエンディアン、可変長のものは長さ（u64）を前に付ける。
  - 画像 `kura-img-v1`：幅 u32 ‖ 高さ u32 ‖ 形式の番号 u8 ‖ パレット（あれば 1 ‖ 色の数 u32 ‖ RGBA の並び、なければ 0）‖ 行を上から詰めた画素 ‖ 正規の JSON のメタデータ（長さ付き）‖ ICC（あれば 1 ‖ 長さ付きのバイト列、なければ 0）‖ 拡張。
  - 拡張は、あるものだけを番号の順に（番号 u8 ‖ 長さ付きのバイト列）書く。ないときは何も書かないので、拡張を足す前の値のダイジェストは変わらない。番号 1 は EXIF。メタデータの JSON の項目を足すときも、空なら書かない（`#[serde(skip_serializing_if)]`）ようにして、前の値のダイジェストを変えない（例：アニメのタグ `tags`）。
  - フレームの列 `kura-frames-v1`：フレームの数 u32 ‖ 繰り返し u32 ‖ キャンバスの幅・高さ u32 ‖ 各フレーム（表示時間 u32 ‖ 位置 x・y i64 ‖ 画像と同じ画素の部分）‖ メタデータ ‖ ICC ‖ 拡張。
  - 音声 `kura-pcm-v1`：レート u32 ‖ チャンネル数 u32 ‖ フレーム数 u64 ‖ 各チャンネルの f32 のビット列（NaN は 0x7fc00000 にそろえる。-0.0 と +0.0 はそろえず、別の値として扱う）‖ 正規の JSON のメタデータ（長さ付き）。
  - 画素の並び・ダイジェストはタイルの分け方によらない。式は `value::tests::digest_formula_is_frozen` で凍結している。
  - M13 段 1：音声のダイジェストは式を変えず、チャンネルの順に各チャンクを番号の順にたどって足す（チャンクの区切りは塊 16,384 の倍数なので、確かめを呼ぶ位置・数も同じ）。遅延の値のチャンクは源から読む。流して作る部品 `audio::stream::PcmDigest`（チャンネルの順に区間を受け、順でなければ `Internal`）を `Value::digest` が通る。
  - M13 段 2：時間の順に 1 回で流れるもの（流れのデコード・計画の出力の流れ・段 3 の保存）からは、blake3 の hazmat で取る（`audio::digest::PcmTreeDigest`。ADR-174）。各標本のバイト列の位置（前置き 35 バイト ＋ 4(cF + i)）を決め、1 KiB に揃わない頭と尻は塊の断片に、間は揃った 2 の冪の部分木（1 MiB まで。窓の中で `par_blocks`）の連鎖値にして表に入れ、隣の兄弟とすぐまとめる。終わりにメタデータを足して標準の木を `left_subtree_len` で根から下って組む（明示の積み上げ）。区間をどの順に受けても同じ値で、式（バイト列）は変えない（`PcmDigest` との性質テスト）。持つ量は仕事ごとの 256 KiB と表・断片。小さい音声（4CF ≤ 1 MiB）は標本を持って `PcmDigest` に通す。hazmat の assert は `catch_unwind` で `Internal` にし、hazmat は `audio/digest.rs` の外で使わない（`tests/rules.rs`）。`Engine::digest_audio_output` は出力を 1 回流してこれで取る。
  - M13 段 3：保存の値のダイジェスト（R1）も流しながら取る：`CodecSet::encode_stream` が生産者を `audio::stream::DigestingProducer` で包み、流れた標本を一度だけ（同じ区間を何度流しても初めての部分だけ）`PcmTreeDigest` に足す。全体を 1 度も流さずに書き終えたエンコーダは `Internal`。書いたファイルのダイジェスト（R2。`kura-file-v1`）は `codec::FileDigest`（長さを先に決めて、中身を何回に分けて足しても同じ。`encode_one` もこれを通す）で、保存のジョブが .part を 1 回読んで台帳の生の BLAKE3 と一緒に取る（FLAC は最後にヘッダを直すので、書きながらは取れない）。
  - 段 10 で足し方を速くした（値は同じ）：行を `DIGEST_BAND_BYTES`（4 MiB）までの帯に詰めてからまとめて足す（帯の行の数は max(1, 4 MiB ÷ 行のバイト数)。幅が 1 タイルに収まる画像はタイルをそのまま足す。帯の領域を取れなければ行ごとに足す）。足すバイト列は同じなので値は変わらない（`banded_digest_equals_row_by_row`：ChaCha8 で選んだ大きさ・形式・帯の行の数で、旧い足し方と同じ）。M4 Max で、4096² の RGBA8 が 55 → 31 ms、24MP の RGB8 が 61 → 36 ms。
  - プレビューの道では取らない：`render_cached` は `RenderOptions.digests` が真のとき（保存・一括・照合）だけ取り、取ったものは出力の指紋ごとに覚えて取り直さない（§12.3）。縮小の段の計画でダイジェストを頼むと `Unsupported`、範囲の描画の値（無効なタイルのある値）は `Value::digest` が `Internal` で断る（§12.5・§12.7）。
- 版ごとに、値のダイジェスト・元のデコードのダイジェスト・使ったコーデックの識別子を記録する。
- 作り直しは 3 重に確かめる。
  1. テスト：操作ごとのゴールデン（`goldens/`）、作り直しの見本集（`goldens-replay/`）、コーデックのゴールデン（`goldens-codecs/`）を、手元の /verify（macOS）と CI の ubuntu で流す（ADR-209。CI は push ごとにこの 3 つと解析・3D のゴールデンだけを回す）。
  2. 保存のあと：置き換えたファイルを消す直前に、その版を文書から作り直して照合する。一致しなければ、その版のファイルを残す（ADR-135）。
  3. `kura-devtools edit audit --library <path>`：実際のライブラリのすべての版を作り直して照合する。

## 9. コーデックと形式

### 9.1 trait と段

```rust
pub enum Tier { Pinned, Platform, External }
pub trait Decoder: Send + Sync {
    fn id(&self) -> &'static str;   // "png-rs-dec/2"（約束の版を含む。エンコーダは "png-kura-enc/1"）
    fn tier(&self) -> Tier;
    fn reproducible(&self) -> bool { self.tier() == Tier::Pinned }   // どの環境でも同じ値を読むか（偽ならアンカー。§9.4）
    fn can_decode(&self, format: &str) -> bool;
    fn shape(&self, src: &mut dyn ReadSeek, format: &str, o: &DecodeOptions, limits: &Limits) -> Result<Shape, EngineError>;  // ヘッダだけ
    fn decode(&self, src: &mut dyn ReadSeek, format: &str, o: &DecodeOptions, limits: &Limits, mon: &dyn Monitor) -> Result<Value, EngineError>;
}
pub trait Encoder: Send + Sync {
    fn id(&self) -> &'static str;
    fn tier(&self) -> Tier;
    fn can_encode(&self, format: &str, s: &Shape) -> bool;
    fn options(&self, format: &str) -> ParamSchema;
    fn caps(&self, format: &str, o: &serde_json::Value) -> MetaCaps;   // この設定で実際に保存できるもの（§6）
    fn encode(&self, v: &Value, format: &str, o: &serde_json::Value, out: &mut dyn Write, mon: &dyn Monitor) -> Result<u64, EngineError>;
}
```

- `CodecSet` が形式ごとに `Pinned → Platform → External` の順に試し、扱えないと答えた（`shape` か `decode` が `Unsupported`）ものは次の段へ回し、実際に読んだものを記録する（`MediaBackend` の `ChainBackend` と同じ考え方。例：固定の WAV のデコーダが扱わない IMA ADPCM は macOS に回す）。書き出しの設定は、正規の JSON に直してからエンコーダの記述（`options()`）で厳しく確かめる（知らないキー・型の違い・範囲の外はエラー。黙って既定に落とさない）。確かめた設定は `EncodedStamp.options` に残す。読むときは、ヘッダの形を上限で確かめてから中身を読み、中身の形がヘッダと合うかも確かめる。読み取りの記録（`DecodeStamp`：コーデック・段・再現できるか・値のダイジェスト）と書き出しの記録（`EncodedStamp`：コーデック・段・形式・バイト数・ファイルのダイジェスト）を版の記録に使う。第三者のコーデックの呼び出しは `codec::contain` で panic を受け止める。
- 読む値を変えたデコーダの旧版は `CodecSet::add_legacy_decoder` で残す。ふつうの読み取りでは選ばず、作り直しで記録の識別子（`DecodeStamp.codec`）から `decoder_by_id`・`decode_with` で選ぶ。
- 読む場所だけを変える口（M11 の決定 23）：`CodecSet::replace_decoder` は今の版のデコーダを、識別子・段・再現の約束・環境が同じものに並びを変えずに差し替える（旧版・違う約束のものは断る。読み取りの記録は前と同じ）。固定の段の SVG を別のプロセスで読む kura-core の `codec_ext::svg_worker` が使う（§9.5）。`CodecSet::shape_path_monitored` は形を読む口に見張りを渡す（`Decoder::shape_file_monitored`。中止は `Canceled`）。形を読むのに時間のかかりうるデコーダ（別のプロセスで読む SVG・ffmpeg の段）を、ジョブ（サムネイルの見積もり・解析の見出し）の中止で止める。
- 組み立て：`CodecSet::pinned()`（固定のコーデックと旧版）か `CodecSet::pinned_with(&PinnedOptions { svg_fonts })`（`svg_fonts` は `codec::fonts::SvgFonts`：フォントのファイルの中身をバイト列か mmap した領域のまま共有で受ける入れ物 `FontSource` の列から、名前の順に fontdb の集まりを作る。`SvgFonts::lazy` は文字を含む SVG を初めて読むときに作る。アプリは `kura_mac::pinned_options()` で、`/System/Library/Fonts` と `Supplemental` の ttf・otf・ttc を読み取り専用のボリュームなら mmap して渡す（M11 の決定 12。プロセスで 1 つの集まりを解析・サムネイル・アニメ・エディタで共通に使う。写す道は 370 ファイル・787 書体で物理フットプリント +2.6 MiB、全部をヒープに読むと +781 MiB）。渡さなければ文字を含む SVG は `Unsupported`）に、kura-mac・ffmpeg の段を `add_decoder`・`add_encoder` で足す。識別子はデコーダ（旧版を含む）・エンコーダのそれぞれで重ならないこと（重なれば `Err`。記録の識別子から 1 つに決まらなくなるため）。`all_decoders_for(format)` は旧版を含めて、その形式を読めるデコーダを返す（ファズ・照合のため）。
- WAV のメタデータ（cue・labl・INFO）は、数をマーカーの上限で、大きさを `max_meta_bytes` で抑える。1 項目ごとに文字の長さに 32 バイトを足して予算から引く（空の名前でも数だけで予算を使い切れるように）。cue を先に読んでいれば、cue にない ID の labl は予算を使わずに捨てる。
- 流して読む（M13 段 2。ADR-174）：`Decoder::decode_stream(src: &mut (dyn ReadSeek + Send), …, shape, out: &mut DecodeOut, mon)`・`decode_stream_file`・`streams`・`stream_work_bytes`（流す間の作業領域。窓とダイジェストの分は呼び手が足す）・`shape_work_bytes`（形を読むのにファイル全体を読むデコーダ（MP3・AudioToolbox）は長さ。呼び手は形を読む前に確保する）・`held_bytes(_file)`（M13 段 2 の検証の直し：ファイルの頭だけを見て安く数える、読み手が音声でない部分で持つ量 `Held { open, decode }`。symphonia の読み手は開くときに埋め込みの画像・タグ・箱（m4a の moov と ilst の covr、Ogg の頭のパケットの METADATA_BLOCK_PICTURE）を読んで持ち続け、4 MiB を超える中身は伸ばし直しながら読むので、その分を数える（FLAC は M16 段 1 の自作の読み手が VORBIS_COMMENT のタグだけを持ち、PICTURE などは読み飛ばす。15 MiB の画像 3 つの FLAC の解析の山は 46.5 MiB から 1.8 MiB になった）。Vorbis は setup から codebook の表を見積もる。受け付ける範囲は変えない）。見積もりと形を読む前の確保は、実際に読む段で数える：`CodecSet::shape_path_staged` は段の順に形を読み、段ごとに形を読む前にその段の作業領域（`PickedStage::shape_bytes`＝`shape_work_bytes`＋`held.open`）を呼び手に渡し（呼び手が確保し直す。`after` で次の段から）、`CodecSet::stage_stream_work_bytes` はその段の `stream_work_bytes`＋保持の量（段の最大の `decode_stream_work_bytes`・`shape_work_bytes` は、ファイル全体を読む後ろの段の長さが入るので見積もりに使わない）。デコーダは標本を `codec::stream::DecodeOut`（`AudioBuilder` と同じ口：`begin`・`window`・`push_frames`・`push_interleaved`・`frames`・`end`）に渡す。`CodecSet::decode_stream`・`decode_stream_path`・`decode_stream_with(_path)` は、`decode` と同じ道（段の順の試し直し・ヘッダと中身の照合・`DecodeStamp`）で、標本をチャンクに揃えた窓（16 チャンク）にまとめて呼び手の `DecodeSink`（`begin` → 頭から順の `feed` → `end`。`begin` は試すデコーダごと。`end` のあとに `Err` なら受けたものはすべて無効）へ流し、値のダイジェストを `PcmTreeDigest` で同時に取る。長さが上限しか分からないデコーダ（MP3・AAC）は見込みの長さ（`DecodeInfo::expect`）で取り、外れたら同じデコーダでダイジェストだけをもう 1 度読む。音声のデコーダの `decode` は同じ実装を組み手の形（`stream::collect`）で通すので、値は同じ（ゴールデンが見張る）。既定の `decode_stream` は `decode` して値を流す（流さないデコーダの互換）。WAV・AIFF は data を順に読み、symphonia（FLAC・ALAC・Vorbis・AAC）はファイルから中止を見ながら読み（読み口は `Mutex` で包む。FLAC の MD5 は最後に照らす。AAC の切り取りは流れの中で、長さは終わりに分かる。m4a の編集リストは、moov を写さずに箱の頭をたどって要る箱（mvhd・hdlr・mdhd・edts/elst）の頭だけを読む `mp4_edit_reader`。moov の大きさによらず `mp4_edit` と同じ）、MP3・AudioToolbox はファイルをメモリに持ったまま標本を流し、ffmpeg は標準出力の受け手を呼び手のスレッドで回す（kura-core の `tools::run_binary_pull`。流れの窓・解析をエンジンの一括のプールの中で回すため。呼び手は標準出力が閉じるまで子を待たないので、見張りが `try_wait` で子の終わりを知って、`run_binary` と同じく子孫を片付ける）。
- 流して書く（M13 段 3。ADR-175）：`Encoder::encode_stream(src: &mut dyn AudioProducer, format, opts, out: &mut dyn WriteSeek, mon) -> Result<u64>`（既定は `Unsupported`）・`streams`・`stream_passes`（生産者を全体で流す回数。Ogg Vorbis は 2）・`stream_work_bytes`（流して書く間の作業領域。生産者の窓とダイジェストは呼び手が足す）。書き先は `WriteSeek`（Write ＋ Seek）、シークできない書き先は `NoSeek` で包む（シークを呼べば誤り）。`CodecSet::encode_stream`・`encode_stream_with`（記録の識別子の書き手）は `encode_bytes` と同じ確かめ（設定の正規の JSON・`options` の記述・panic の受け止め）で書き、`StreamEncoded`（書き出しの記録からファイルのダイジェストを除いたもの ＋ 値のダイジェスト。`stamp(file_digest)` で `EncodedStamp`）を返す。`encode_streams(format, shape)`・`encode_stream_work_bytes`。流して書くエンコーダの `encode` は、値の生産者 `audio::stream::ValueProducer` で同じ道を通す（バイト列は 1 つの実装で決まる。Ogg Vorbis だけは一度に渡す形が /1 の正で、流す形を照らす。§9.7）。WAV・AIFF は長さ・メタデータが流れの形（`StreamInfo`）で分かるのでヘッダを先に書き、窓を量子化して書く（`pcm::PackSink`。シークしない）。FLAC はヘッダを仮の STREAMINFO で書き、窓ごとに `par_blocks` でブロック（4,096。チャンクの約数）のフレームを作って書き、最後に STREAMINFO（最小・最大のフレームの大きさ・MD5）へ戻って直す（`encode` はメモリの書き先に書いて写す）。E43 が `encode_bytes(render の値)` とバイト列・記録・値のダイジェスト・警告で照らす。
- 段 2 で入れたもの：PNG（`png` クレート `=0.18.1`。1/2/4 ビットは 8 ビットへ、tRNS はアルファへ、ICC・pHYs・テキストを運ぶ。圧縮したテキストは読まない）と WAV（自作。PCM 8/16/24/32・浮動小数 32/64・拡張形式、smpl・cue・adtl・INFO）。
- 段 4 で入れたもの：§9.5。段 6 で入れたもの：§9.6。段 7 で入れたもの：§9.7。段 9 で入れたもの：§9.8。
- `Platform` は kura-mac が実装して注入する（`MediaBackend` と同じ形）。Swift とのあいだは C の型と不透明なハンドルだけでやり取りし、画素や PCM は Rust が確保したバッファのポインタと長さで受け渡す（ADR-37 の改訂。段 9。§9.8）。
- `External` は ffmpeg（同梱しない・任意。kura-core が実装して注入する）。入力はファイルのパス（`file:`）で渡し、読んだ PCM は標準出力で流す。MP3 の書き出しは PCM を標準入力で渡し、一時ファイルに書く。引数（分離器・デコーダの強制、ホワイトリスト、`-fflags +bitexact` など）は §9.8。

### 9.2 形式の表

`FormatDesc { id, exts, mime, item_kind, decodes_to, caps }` で、拡張子 → items.kind → 値の型 → 保存できるメタデータを 1 か所で決める。M11 で取り込みの判定（`import::kind`）もこの表を見る。

| 形式 | items.kind | 読む | 書く |
|---|---|---|---|
| PNG（APNG・16 ビット・PNG-8） | image | png（`png-rs-dec/2`。旧版 `/1`） | png（`png-kura-enc/1`。APNG・eXIf を含む。M16 段 7 から自作。前の `png-rs-enc/1` は退いた） |
| JPEG | image | zune-jpeg（`jpeg-zune-dec/1`。CMYK・YCCK は次の段の ImageIO へ） | jpeg-encoder（`jpeg-rs-enc/1`） |
| GIF | image | gif（`gif-rs-dec/1`。M16 段 8 から自作の読み口） | gif（`gif-kura-enc/1`。減色と LZW は自作。前の `gif-rs-enc/1` は退いた） |
| WebP | image | image-webp（`webp-rs-dec/1`。非可逆・可逆・アニメ） | image-webp（`webp-rs-enc/1`。可逆の 1 枚だけ） |
| aseprite | image | 自作（`aseprite-kura-dec/1`。既定は合成した各フレーム。1 コマのレイヤー展開読みは M22 段 3 の計画［§22.4］）。`.ase` は Adobe の色見本と拡張子が重なるので、取り込みで先頭のバイト（0xA5E0）を見て、Aseprite でなければ取り込まない（`import::kind`。M11） | — |
| PSD・PSB | image | 自作（`psd-kura-dec/1`。既定は合成済みの画像。レイヤー展開読みと ZIP 圧縮 2・3 は M22 段 3 の計画［§22.4］） | —（レイヤー付き PSD 書き出し `psd-kura-enc/1` は M22 段 4 の計画［§22.5］） |
| SVG | image | resvg・usvg（`svg-resvg-dec/1`。再現は約束しない → アンカー。外部の参照は読まない。`<image>` と、フォントを渡していないときの文字は次の段へ） | — |
| HEIC・HEIF・AVIF（静止画・シーケンス）・TIFF・BMP | image | ImageIO（`imageio-dec/1`。Platform。アンカー。§9.8） | — |
| RAW | image | —（段 9 では扱わない。形式の表・取り込みの判定にもない。扱う段で決める） | — |
| WAV | audio | 自作（`wav-kura-dec/1`。RIFF・smpl・cue・LIST） | 自作（`wav-kura-enc/1`） |
| AIFF・AIFF-C | audio | 自作（`aiff-kura-dec/1`。MARK・INST・NAME など） | 自作（`aiff-kura-enc/1`。整数は AIFF、浮動小数は AIFF-C の fl32） |
| FLAC | audio | 自作（`flac-symphonia-dec/1`。M16 段 1 で symphonia から自作の `flac_read` に替えた。値は同じなので識別子はそのまま。ADR-216。MD5 を照らす） | 自作（`flac-kura-enc/1`。ADR-148） |
| MP3 | audio | nanomp3（`mp3-nanomp3-dec/1`。minimp3 とビット一致、libm を使わない。LAME の gapless）。layer 1・2 は ffmpeg（`mp3-ffmpeg-dec/1`） | 自作のエンコーダができるまでは ffmpeg（`mp3-ffmpeg-enc/1`。External。CBR 192 kbps 既定・VBR も。ID3 なし。§9.8）。なければ形式を変えて保存する |
| ALAC（m4a） | audio | 自作（`m4a-alac-symphonia-dec/1`。整数だけ。M16 段 3 で MP4 の読み口（`codec/mp4_read.rs`）と ALAC（`codec/alac_read.rs`）を自作に替えた。値は前の symphonia と同じなので識別子はそのまま。§9.6。ADR-219） | — |
| AAC-LC（m4a・ADTS） | audio | 自作（`m4a-aac-kura-dec/1`・`aac-adts-kura-dec/1`。M16 段 4。channel_configuration 1〜7（モノラル〜7.1）を読む。PNS の雑音は ChaCha8。§9.6。ADR-220・ADR-221）。前の symphonia（`m4a-aac-symphonia-dec/2`・`aac-adts-symphonia-dec/2`。超越関数を libm に差し替えた写し。§9.8）は旧版の読み手に残し、段 5 でアンカーに移してから段 10 で外した（`RETIRED_DECODERS`。ADR-227）。PCE で決める配置・CCE・HE-AAC は AudioToolbox・ffmpeg へ（Platform・External なのでアンカー） | AudioToolbox（`aac-audiotoolbox-enc/1`。Platform。m4a だけ（ADTS は書かない）。LC・1〜6 チャンネル・既定 256 kbps。§9.8） |
| Ogg Vorbis | audio | 自作（`ogg-vorbis-kura-dec/1`。M16 段 2 で libvorbis 1.3.7 の読み取りを移したもの。照合用の C とビット一致。§9.6。ADR-217）。前の symphonia（`ogg-vorbis-symphonia-dec/3`。3 チャンネル以上の residue 0/1 を直し、超越関数を libm に差し替えた写し。§9.7・§9.8）は旧版の読み手に残し、段 5 でアンカーに移してから段 10 で外した（`RETIRED_DECODERS`。ADR-227） | 自作（`ogg-vorbis-kura-enc/1`。aoTuV b6.03 の移植と Ogg の多重化。1〜8 チャンネル・8〜192 kHz。§9.7。ADR-149） |
| HE-AAC・Opus | audio | AudioToolbox（`audiotoolbox-dec/1`。Platform。アンカー。メモリから ExtAudioFile で読む。§9.8）。AudioToolbox が断るもの（多チャンネルの Opus など）と Ogg の FLAC・Speex、圧縮の WAV・AIFF、MP3 の layer 1・2 は ffmpeg（`opus-ffmpeg-dec/1` など。External。アンカー） | — |
| ttf・otf・ttc・woff・woff2 | font | 情報とサムネイルは kura-mac の CoreText（`kura_probe` の種類 3 と、字の形だけのアルファの PNG の見本。M11）。M25 段 1 の計画で `ttf`・`otf`・`ttc`・`woff`（WOFF 1.0）を純 Rust デコーダ `font-kura-dec/1`（`reproducible = true`、`Value::Font`、`woff2` は v1 対象外 `Unsupported`）として値へ読む（§25.1） | — |
| glb | model | —（値にしない。情報と描画は自前の `model`：JSON の塊だけから数える `read_info`（`glb-kura-read/1`）と、焼き込み・ソフトウェアの描画で Rgba8 の画像にする `load_scene`・`render`（`model-kura-render/1`）。M11 の決定 9。§9.10） | — |
| 動画 | video | —（編集しない） | — |

- C のライブラリは同梱しない。C か ffmpeg がないと書けない形式は、エンコーダを Rust で自作する（Ogg Vorbis を最優先。MP3・不可逆 WebP・Opus は必要になった段で。ADR-137）。
- 音声のタグは、各コーデックが自前で読み書きする（WAV の INFO、AIFF の NAME・AUTH・`(c) `・ANNO、FLAC・Ogg の Vorbis コメント、m4a の iTunes のタグは読みだけ）。Vorbis コメントは、既知の名前（title など）を先に、`vorbis:<KEY>` をあとに書き、読み取りが同じ名前にまとめるもの（大文字小文字だけの違い・DESCRIPTION と COMMENT・小文字ちょうどの `cprt` と COPYRIGHT）が重なれば先の 1 つだけを書く（読み取りと書き出しは `codec/common.rs` の 1 つの表 `KNOWN_TAGS`・`comment_name` で決める。読み取りは同じ名前の 2 つめ以降を捨てるので、書いて・読んで・書き直すと同じコメントになるように。FLAC はバイト列も同じ、Ogg はシリアル番号と CRC を除いて同じ）。外のファイルの同じキーの複数の値は、最初の値だけを運ぶ。読み取りが作らない形（`vorbis:foo` だけ・`vorbis:TITLE` のような別名だけ・`vorbis:DESCRIPTION` だけ・`vorbis:cprt` だけ）は、値は保たれるが、書き直すと名前か並びが変わる。`vorbis:CPRT` と `vorbis:cprt` は読み取りが別の名前にするので両方書く。読み取りがタグでなく章・画像として扱う名前（CHAPTER…・METADATA_BLOCK_PICTURE・COVERART。前の symphonia と同じ）を `vorbis:<KEY>` で書くと、読み直したときに値はタグに残らない。lofty は段 6 では入れない（ID3v2・MP4 のタグを書く段で選び直す。ADR-148）。MP3 の ID3 は段 6 では読まない。EXIF・ICC は運ぶ。PNG の tIME・MP4 の作成日時など、時刻は書かない（R2 のため）。
- Platform・External の段（AudioToolbox・ffmpeg）が読んだ m4a・ogg・opus の値のタグとループ点は、固定の段の自作の読み口で入れ物から読む（`platform::audio` の `container_meta`。M16 段 10 から。それまでは symphonia の読み口。ADR-227）：Ogg は最初の BOS の組の Vorbis・Opus・FLAC の最初の論理ストリームのコメント（Vorbis・Opus は 2 つ目のパケット、FLAC は頭のパケットの VORBIS_COMMENT の箱。頭のパケットだけを読む。`ogg_read::tags`）、m4a は音声のトラックがあれば中身を問わず 7 つのキーのタグ（トラックの箱・表は読まない。`mp4_read::tags`）。読めなければタグなし（誤りにしない）。Ogg のコメントは、タグにするものを `max_meta_bytes / 32` 個まで読む。前の symphonia と違うのは、壊れた・途中で切れたファイルで頭のタグを読めるとき（前は終わりまで確かめて開けなければタグなし）と、Ogg の多重化（前は最後に読んだコメント：後の論理ストリームのもの、Ogg の FLAC で PICTURE がコメントのあとにあれば空）だけ。正しいファイル 47 本（フィクスチャと ffmpeg・afconvert で作ったもの）では多重化の 1 本を除いて同じタグ、壊したファイル 13,200 本で違ったのは、前が開けずにタグなしだったもの（と多重化のもの）だけだった（Platform・External の値は再現を約束しない。§9.4）。

- EXIF の向き（Orientation）：JPEG・PNG（eXIf）・WebP は、読むときに向きを画素に当て、運ぶ EXIF の向きを 1 にする（同じ向きを 2 回当てない）。形（`shape`）も向きを当てた大きさを返す。PSD は画素が表示のとおりなので向きは当てず、EXIF の向きだけ 1 にする。

### 9.3 能力

`CodecSet::capabilities() -> Vec<FormatCaps>`（段 9。環境は組み立てた `CodecSet` そのもの）が、形式の表の順にすべての形式について、読み手・書き手（段の順で、先頭が既定）と、形式のメタデータの能力（可逆か・アルファ・ICC・アニメ・ループ点）、書き手ごとの書ける値の種類・保存できるメタデータ・選べる設定・再現できるか（R2）・環境（`env`）を返す。macOS の能力は kura-mac が問い合わせ（`kura_codec_caps`：UTI・FourCC・レートの範囲・OS の build・ImageIO の版）、ffmpeg は `-decoders`・`-encoders`・`-demuxers`・`-muxers`・`-h encoder=libmp3lame` と LAME の版を調べて、足せる段だけを足す。エディタの「保存の形式」と一括加工の事前チェックはここを見る。`kura-devtools edit caps` が今の環境の表を JSON で出す。

### 9.4 アンカー

- 再現を約束しないデコーダ（`reproducible()` が偽：Platform・External と、固定の段でも OS の libm を使う SVG）で読んだ元（HEIC・AVIF・HE-AAC・Opus・SVG・ffmpeg で読んだ音声など）は、初めて保存するときに、読み取った結果を可逆形式で残す（ADR-135。M12 の利用者の決定 7 で「初めて編集するとき」から改めた：保存のジョブが描いたのと同じ読み取りから作る）。OS・ffmpeg の更新で読み取り結果が変わっても、途中の版を作り直せるようにするため。Ogg Vorbis と 1・2 チャンネルの AAC-LC は段 9 で値を再現できるようにしたので、アンカーは要らない（ADR-153）。3 チャンネル以上の AAC と HE-AAC は後の段で読むので、アンカーを作る。
- 入れ物（段 9。`codec::anchor`、`anchor-kura-enc/1`・`anchor-kura-dec/1`）：画像は PNG・APNG（ICC は iCCP）、音声は f32 の WAV（3 チャンネル以上は拡張形式）。標準のチャンクだけでは値のダイジェストまで往復しない（`source`・タグ・ピボット・格子・表示時間など）ので、私用のチャンク（PNG は IDAT の前に `kuRa`（ヘッダ）と `kuEx`（EXIF の生のバイト列）、WAV は data のあとに `kura`）に、元の読み取りの記録（`DecodeStamp`）とメタデータの正確な値を書く。ヘッダは「BLAKE3（ドメイン `kura-anchor-header-v1`、長さ付きの JSON）32 バイト ‖ 正規の JSON（`{v, anchor, body, decoded, source?, format?, options, content}`）」。FLAC は使わない（非可逆の音声をデコードした値は 24 ビットの格子に乗らず、1 を超える標本・−0 もある）。キャンバスいっぱいでないフレームの列は断る（浮動小数の画素の形式は値にない。足すときはヘッダの `v` を上げて入れ物を増やす）。
- 約束：アンカーを読み直した値のダイジェストは、元の読み取りの記録（`DecodeStamp.value_digest`）と同じ。作るときに読み直して照らし（`write_verified`・`verify`）、読むたびにも照らす。中身は固定のデコーダ（`png-rs-dec/2`・`wav-kura-dec/1`。`BODY_DECODERS`）だけで読み、それらは旧版として永久に残す。バイト列（R2）は約束しない（PNG の圧縮は fast）。知らない版・知らない中のデコーダは `Unsupported`、壊れた・別の記録のものは `Mismatch::AnchorBroken`、上限は `Limit`。中止は、書くとき画像は 64 行ごと（APNG はフレームごと）・音声は 16,384 フレームごと、読むときは中のデコーダの間隔（PNG は 256 行ごと）。
- 作り直し（`codec::recorded::read_recorded`。E29）：アンカーがあればアンカーだけを読む（元は読まない）。照合は記録の値のダイジェストの一致だけで、環境（`env`）が違っても同じ値なら使える。アンカーがなければ、記録の識別子のデコーダで読み直す。食い違いは失敗ではなく `Recorded::Mismatched`（`SourceChanged`（今の値と記録を添える）・`DecoderGone`・`AnchorBroken`）で返し、呼び手（M12）がアンカーを使う・利用者に知らせる。乱数の種（`InputValue.source`）は、アンカーから読むときも元のファイルのハッシュのまま（ディザの出力を変えないため）。
- 大きさの目安：24MP の画像で約 28 MB（書き 0.21 秒・読み 0.29 秒）、3 分の 44.1 kHz ステレオで約 64 MB。4 GiB を超える音声は RIFF に収まらないので作れない（保存を失敗にする。M12）。
- 置き場所と鍵（M12 の段 2）：アンカーのファイルは `files/<hash>.<png|wav>`（実ファイルの台帳 `blobs` に載せ、整合性チェックの対象にする。台帳に同じ中身が別の拡張子であればその拡張子）。行は `edit_anchors` に「元のファイルの中身 × 読み方の設定のダイジェスト（`DecodeOptions` の正規の JSON の、ドメイン `kura-decode-options-v1` の BLAKE3）」ごとに 1 つ（`edit::anchors`）。版の入力（`item_version_inputs`）が `anchor_id` で指し、記録（`RecordedInput.anchor`）にアンカーのファイルの中身を書く。
- 作る時：最初の保存のジョブが、描くのと同じ読み取りから作る（§14 の「保存のジョブ」の段 3。`staging/edit-<job>-anchor.<png|wav>.part` に書いて `sync_all`、読み直して照らしてから、出力と一緒に予告 → 配置 → 1 トランザクションで台帳と行に載せる）。メモリの予算は、描く段のピークと「読む持ち越し ＋ 入力の値 ＋ 書いて読み直す分（`anchor::work_bytes`。読み直した値）」＝ 値の約 2 倍の大きいほうを確保する（`EngineRuntime::admit_bulk_with`。アンカーは読んだ直後・描く前に書くので、描く段とは重ならない）。どのデコーダが読むかは読むまで分からないので、元の形式に再現を約束しないデコーダがあれば、この分を見込む。
- 以後はアンカーから読む：同じ元 × 読み方の設定の保存・作り直しは、元を読まずにアンカーだけを読み（`read_recorded`。記録はアンカーの元の読み取りの記録）、OS のデコーダを呼ばない。
- 流して書く保存（M13 段 3）：再現しない読みの音声は、作業用の PCM（`staging/pcm`。封をした f32 の WAV で、同じ値を `anchor::write` で書いたものとバイト単位で同じ。§9.11）を `reflink_or_copy` で `staging/edit-<job>-anchor.wav.part` に写し、`sync_all` → `anchor::verify_stream`（源から流して値のダイジェストを照らす。値を丸ごと持たない）→ ハッシュの順でアンカーに昇格する（値を書き直さない）。アンカーから読むときも `verify_stream` で照らしてから `anchor::open_source` の遅延の値で読む。
- アンカーが使えない（形・中身を読めない、ファイルがない、壊れている、別の値）とき：保存（上書き・別名）も版に戻す作り直しも、元をアンカーの記録の識別子のデコーダ（`decoded.codec`）で読み直し、値のダイジェストがアンカーの記録（`decoded.value_digest`）と同じなら、その値で続けて知らせを版の記録の警告に残す（入力の記録は同じ値のアンカーを指したまま。結果の `anchor` は null。アンカーのファイルは直さず、整合性チェックが数える）。値が違う・記録のデコーダがこの環境になければ `Mismatch`（何も変えない）。読み直すデコーダが Platform の段なら、見出しを読む前から `decoding` の印を付ける（§14 の表の 1・2）。保存の描いている間にゴミ箱を空にしてアンカーの行が片付けられたら、予告のトランザクションで `Conflict`（何も置かない。もう一度保存すれば元を読み直して作り直す）。
- 退役する読み手の移し替え（M16 段 5。ADR-222）：後の版で外す旧版の読み手（`Decoder::retiring` が真の旧版。`CodecSet::retiring_ids`。段 5 では symphonia の `ogg-vorbis-symphonia-dec/3`・`m4a-aac-symphonia-dec/2`・`aac-adts-symphonia-dec/2`。値を再現できる読み手なので、読んだ版にアンカーはない。段 10 で外したので、今の固定の組に退役する読み手はなく、ジョブは積まれない）で読んだ版の入力のうち、アンカーのないものに、kura-core のジョブ（`JobKind::Retire`・`edit::retire`）がその読み手で 1 度だけアンカーを作る。外したあとも、その版を作り直せる（版に戻す・一括の［元に戻す…］・GC の照合）ようにするため。元を記録の識別子のデコーダで作業用の PCM へ流して読み、値のダイジェストと封の読み取りの記録（全体）が版の記録と同じときだけ、上の「流して書く保存」と同じく staging に写して `verify_stream` で照らしてアンカーに昇格し、保存と同じ手順（予告 → 配置 → 1 トランザクション）で台帳とアンカーの行に載せ、同じアイテムの同じ記録の入力（戻した版の写しを含む）にまとめて `anchor_id` と記録の `anchor` を付ける。違う・元がない・記録を読めないものは触らずに数える。アンカーの行の鍵は、読み方の設定と記録の識別子の別のドメインのダイジェスト（`anchors::retired_key`）にするので、元 × 読み方で探す保存・エディタ・一括には見つからない：新しい読みは今の読み手で読み（利用者の決定。新しい版の記録は今の識別子になり、解析の事実と値がそろう）、移したアンカーは版の入力が指すときの作り直しだけに使う。同じ元に、今の読み手が再現しない読み（Platform・External）で作るふつうのアンカーとも並べて置ける。ライブラリを開いたとき、退役の識別子の一覧が移し終えた印（settings の `edit.retired`）と違えば積み（版の入力がなければ印だけ置く）、終われば移せないもの・1 件の失敗が残っても印を置く（開くたびに読み直さない。直したあとは kura-devtools の `retired --again` が印を消す。ジョブが失敗した（空き・DB）・中止したら置かず、次に開いたときにまた積む）。移したアンカーは f32 の WAV（ステレオ 44.1 kHz で 1 分あたり約 21 MB）で、編集した旧版の音声の元ごとに 1 つ残る。一時停止・中止・譲る（GC と同じ相手と GC）は 1 件ごと。段 10 で旧版の読み手を外す前に、kura-devtools の `retired --library <path>` で残りが 0 であることを確かめた（docs/data-model.md §4「退役する読み手の移し替え」。2026-11-23、利用者のライブラリの写しで 0。ADR-227）。外したあとの `retired` は、外した識別子（`RETIRED_DECODERS`）で読んだアンカーのない版の入力も数える（作り直せない版：`DecoderGone`）。

### 9.5 段 4 の画像のコーデックの約束

詳しい約束は各コーデックのソースの冒頭（`crates/kura-engine/src/codec/*.rs`）に書き、ここは要点だけ。どれも、形（`shape`）と中身（`decode`）が必ず一致するように、形式やフレームの数を決める判断は画素を展開しない読み取りで先に行う。書いたフレームの列を読み直すと、フレームが 1 つでもフレームの列に戻る（APNG は acTL、GIF は NETSCAPE の拡張が印になる）。

- **PNG**（`png-rs-dec/2`）：acTL と fcTL があれば、フレームが 1 つでもフレームの列（acTL のフレームの数と fcTL の数が違えば壊れたファイル）。キャンバスに fcTL の blend（SOURCE・OVER。OVER は `imaging::composite::over` の整数の式）で重ね、dispose（NONE・BACKGROUND・PREVIOUS）を当てたキャンバスいっぱいのフレームの列にする。インターレースのフレームは、フレームの大きさで Adam7 を展開する。パレットの APNG は、番号のまま重ねられるとき（半透明の色を OVER で重ねない・消すときに透明な色がある）だけ Indexed8。そのとき消した画素は消す色の番号（パレットの RGB でアルファ 0）になり、広げた色の RGB は仕様の「透明な黒」と違うが見えない（Rgba8 の経路と見える画素は同じ）。色・深さ・パレット・tRNS は読み口（M16 段 6 から自作の `codec::png_read`。前は png クレート 0.18.1）が読んだものを使い（奇数長の tRNS・PLTE より前の tRNS などは png クレートと同じ持ち方）、チャンクの並びは前から順に読む（acTL・fcTL・eXIf のほかは中身を読まずに飛ばす）。eXIf は IDAT より前のものだけで、その大きさはテキスト・ICC と合わせて `max_meta_bytes` に数える。インターレースでない 1 枚の画像は行ごとに読む（作業領域は 1 行と 1 タイル行）。`png-rs-dec/1`（APNG は既定の画像だけ、eXIf を読まない）は旧版として残す。
  - **読み口**（M16 段 6。`codec/png_read.rs`・`codec/zlib.rs`。ADR-223）：`png-rs-dec/1`・`/2` の識別子のまま png クレートから替えたので、png クレートが読めた PNG は同じ値（画素・メタデータ）で読む（利用者の決定）。そのため png クレートの甘さもまねる：CRC は読んだチャンクだけ照らし、必須チャンクの誤りは壊れたファイル、補助チャンクの誤りはそのチャンクを捨てる。IDAT の CRC は、その先のデータを展開に本当に使ったときだけ照らす（静止画の最後の IDAT の CRC は見ない。展開は先読みするので、誤りを覚えておき使ったビットで決める。fdAT の番号の誤りも同じく、使ったときか次のフレームへ進むときに）。IDAT の zlib の Adler-32・流れのあとのデータ・後ろのチャンク・IEND は、要る行が揃えば読まない。展開の受け付けは fdeflate と同じ（`zlib::Flavor::Fdeflate`：文字と長さの表は完全な符号だけ、固定のブロックの 286・287 は end-of-block）。長さの範囲・tRNS（グレーは 16 ビット未満なら [1]、RGB は [1, 3, 5]）・PLTE（3 の倍数でなくてよい）・iCCP（名前 1〜80 バイト、展開は上限まで、どの誤りも ICC なし）・テキスト（キーワード 1〜79 バイト、Latin-1、壊れたものは捨てる）・pHYs・acTL・fcTL・fdAT の番号と、上限の数え方（チャンクの作業領域の倍々の伸び・テキストの長さ・ICC の展開・既定の画像の 1 行）は png クレートと同じ。png クレートが、読み込み単位（8 KiB）の境目・幅 4 以下のインターレースの数え違い・APNG のフレームごとの 1 行の上限の積み上げ・cICP と bKGD の値で断っていたものは読む（前の値がないので識別子の約束に反しない。利用者の決定）。APNG のフレームの間の tRNS・PLTE は使わない（前の読み手はフレームの途中から画素の幅がずれた壊れた絵を描いていた。利用者の決定）。照合は、前の読み手（試験だけの `codec::png_old`）と、正しい PNG・APNG 1,500 本・壊したもの 4,000 本・`/System/Library` の PNG 14,199 本・ImageMagick・ffmpeg・pngquant・oxipng で作った 825 本で、前に読めたものはすべて同じ形と値。
  - **書き出し**（`png-kura-enc/1`。M16 段 7。`codec/png_write.rs`・`codec/zlib/deflate.rs`。ADR-224）：前の png クレート 0.18.1 の書き出し（`png-rs-enc/1`。退いた書き手。§8.4・§14）と同じメタデータの意味とチャンクの並び：IHDR・pHYs（dpi を 1 メートルあたりに四捨五入）・iCCP（名前 `_`。圧縮は balanced）・eXIf・acTL・PLTE と tRNS（アルファの末尾の 255 は省き、残りがなければ書かない）・tEXt（キーと値が ASCII のもの。キーの順）・iTXt（ほか。圧縮しない。キーの順）・fcTL と IDAT・fdAT・IEND。テキストのキーは Latin-1 で 1〜79 バイト（ほかは何も書かずに断る）。キャンバスいっぱいのフレームの列は APNG（既定の画像が最初のフレーム、dispose NONE・blend SOURCE、表示時間は 65,535 ms まで ms のまま、それより長いと 10 ms・1 秒の単位に四捨五入。繰り返しは PNG の整数の上限 2³¹ − 1 に詰める（前の書き手はそのまま書き、読めないファイルになっていた））。画像のデータは 1 MiB ずつの IDAT・fdAT（前は 1 つの IDAT）。行の帯（256 KiB）ずつ読んでフィルタを当て、圧縮できた分から書くので、作業領域は値の大きさによらない（§9.9）。フィルタは行ごとに None・Sub・Up・Avg・Paeth のうち、当てたバイトを符号つきとみた絶対値の和が最小のもの（同じなら先のもの）、Indexed8 は None。圧縮の 3 段（設定 `compression`。既定 balanced）は自作の凍結した式（式を変えるときは `/N` を上げる）：
    - `fast`：一致を探さない。前のバイトと同じバイトが 4 つ以上続くところだけを距離 1 の一致にし、ほかは文字（ブロックごとの動的ハフマン。文字と長さの符号は 12 ビットまで）。
    - `balanced`：zlib の遅延の一致と同じ意味の手順（3 バイトのハッシュの鎖を 64 まで・good 4・lazy 16・nice 64・4,096 より遠い長さ 3 の一致は使わない）。
    - `high`：最適に近い解き方（128 KiB のブロックごとに、鎖を 24 までたどって位置ごとの一致の候補（長さごとに最も近い距離。32 以上の一致の中は探さない）を集め、費用（ビット）の模型で終わりから最小の選びを決める。費用は最初は文字の頻度の符号の長さと固定の長さ・距離の符号、2 回目からは選んだ記号の頻度の符号の長さで、3 回解く）。
    - ブロックは記号 16,384 個か元の 1 MiB（high は 128 KiB）で閉じ、動的・固定・stored のうち最も短いもの。動的の符号は長さを 15 ビット（符号長の符号は 7 ビット）に抑えた最小冗長の符号で、使う記号が 2 つ未満の表は使わない記号を足して 2 つにする（どの読み手も受け付ける完全な符号）。入力を渡す切れ目にも、32 ビットの位置が回るところにもよらず同じバイト列。
    - 結果（コーパス。png クレートの 3 段（fast は fdeflate、balanced・high は miniz_oxide の水準 6・9、フィルタは適応）と比べた大きさ・速さ。ADR-224 (5)）：fast は大きさ 84〜92%・速さ 0.76〜1.06 倍、balanced は大きさ 99.7〜102%（目標は 105% まで）・速さ 1.14〜1.74 倍、high は大きさ 92〜98.8%・速さ 0.56〜1.45 倍。どれも書いたものを読み直して同じ値、png クレートの読み手でも同じ値。
  - アンカーの入れ物（§9.4）の PNG も同じ書き手の fast で書く（私用のチャンク `kuRa`・`kuEx` は画像の前。アンカーはバイト列を約束しないので識別子は変えない）。
- **JPEG**：zune-jpeg を SIMD なしで使い、どのターゲットでも同じ整数の経路。JFIF の解像度は自前で読む（zune-jpeg は読まない。マーカーを前から順に読む）。プログレッシブは係数を全部持つので、値の 3 倍が上限を超えれば断る。書き出しの設定は `quality`・`chroma`・`progressive`。透明な画素のある画像・16 ビットは書かない（先に背景の合成・8 ビットへの変換）。
- **GIF**：ブラウザと同じ合成（透明の番号は描かない、Background は透明、Previous は戻す、背景色は使わない）。フレームが 2 つ以上か NETSCAPE の拡張があればフレームの列（繰り返しは、拡張がなければ 1 回、0 なら無限、n なら n + 1 回）。局所パレットがなく大域パレットがあれば Indexed8（消す色が要れば透明な色をパレットの後ろに足す。256 色で足せなければ Rgba8）。書き出しは `alphaThreshold`（既定 128）で 2 値の透明にし、色が収まらなければ自作のメディアンカット（`imaging::quantize`。整数だけ）で減色、フレームの列は 1 つの大域パレット。1 回だけ再生するフレームの列は NETSCAPE の拡張を書かないので、1 フレームで 1 回の列は読み直すと 1 枚の画像になってしまう。そこで書かずに `Unsupported` にする（先に 1 枚の画像にする）。
  - **読み口と書き手**（M16 段 8。`codec/gif_read.rs`・`gif_write.rs`・`lzw.rs`。ADR-225）：`gif-rs-dec/1` の識別子のまま gif クレート 0.14.2（LZW は weezl 0.1.12）から替えた。前が読めた GIF は同じ値で読む（利用者の決定）ため、ブロックの層の受け付けも同じ：知らない拡張のラベル・知らないブロックは誤り、GCE は最後のサブブロックがちょうど 4 バイト（dispose の 4〜7 は Any、GCE のない画像は Keep）、NETSCAPE2.0（2 つ目のサブブロックがちょうど [1, 下位, 上位]）と ICC（`ICCRGBG1012`。後のものが前を置き換える。名前だけなら空の ICC）は最初の画像より前のものだけ、LZW の最小の符号の長さは 1〜11（9 以上ではリテラルの番号を下位 8 ビットに切る）、画像のデータの最初のサブブロックの長さが 0 なら次のバイトから長さとして読み直す、画面の外にはみ出すフレームはそのまま。前と違うのは、前が読めなかったものと、前が誤った値で読んでいたものだけ：途中で切れた GIF（終わりのブロックがない・フレームのデータが途中で終わる・記述子の途中で終わる）はブラウザのように読む（記述子と最小の符号の長さまで読めたフレームは、届いた画素（途中で切れたサブブロックの届いた分も）まで描き、残りは前のキャンバスのまま。最初のフレームが切れていれば、届かなかった画素は透明に見えるので消す色を持つ形式にする。データのサブブロックが終わりまであるのに画素が足りないフレームは、前と同じく誤り。利用者の決定）、LZW は素直に読む（画素が満ちたら次の符号を読まない。前は読み込みの 8 KiB の切れ目とサブブロックの境目によって、最後の画素のあとの符号を確かめて誤りにすることがあり、インターレースで行が符号の切れ目で終わると正しいファイルを断ったり、まれにずれた値で読んだりしていた。その稀な値は正しい値に変わる。利用者の決定）、幅か高さが 0 のフレームは何も描かない。上限は、フレームの画素（幅 × 高さ）が `max_pixels`、最後に残った ICC が `max_meta_bytes`、フレームの数が `max_frames`（前の LZW のバイト数・XMP の数え方はまねない）。画素は 1 行ずつ展開してキャンバスに描き、フレーム全体の置き場は持たない（作業領域はキャンバスと Previous の写しの 2 フレーム分）。書き出し（`gif-kura-enc/1`。前の `gif-rs-enc/1` は退いた書き手）は、入れ物の書き方を前と同じ意味（GIF89a、大域パレットを 2 の冪に詰め、色がなくても 2 色の黒、NETSCAPE は 1 回でなければ、フレームごとに GCE、LZW の最小の符号の長さは最大の番号から、255 バイトのサブブロック）にし、LZW を自作にした（表が満ちたらすぐ clear。利用者の決定。giflib・前の weezl と同じ）。試験のファイルの作り手（`testfiles` の `FileGen::Gif`）も同じ書き手で、前の gif クレートの書き方と同じ意味の GIF を作る。照合は、前の読み書き（試験だけの `codec::gif_old`）と、乱数の GIF 1,500 本・壊したもの 4,000 本（試験）と 10 万本（手で回す `gif_soak`）・ImageMagick と ffmpeg で作ったもの・`/System/Library` の GIF で、前に読めたものはすべて同じ形と値。
- **WebP**：image-webp の合成（四則演算だけ）を、背景を透明にして使う。ICC と EXIF の合計を `max_meta_bytes` で抑える。書き出しは可逆の 1 枚だけ（不可逆・アニメは自作のエンコーダを作る段で。エンコーダの `caps` もアニメを書けないと答える）。
- **aseprite**：自作。層を下から合成（見えない層・参照層は描かない、ヘッダの印でグループを別に合成、層の不透明度の印、z-index）。ブレンドは `imaging::blend`（Aseprite の `blend_funcs.cpp` の式）で、asefile と 300 個のランダムな絵で一致を確かめている（`tests/aseprite_ref.rs`）。パレットの絵は、すべて通常・不透明度 255 で、パレットの色がどれも不透明（背景の層がないときの透明の番号を除く）なら番号のまま Indexed8、ほかは Rgba8。グレーは RGBA で合成して Rgba8。スライス（キャンバスの座標）・タグ（`ImageMeta.tags`）・ICC を運ぶ。セルとタイルセットの zlib は、M16 段 6 から自作の展開（`zlib::inflate_exact`。前の miniz_oxide と同じ受け付け：頭と Adler-32 を照らし、1 つだけの符号の不完全な表を許し、流れのあとは読まない。`zlib::Flavor::Miniz`）でちょうどの大きさに展開する。タイルの反転と外部のタイルセットは段 4 では読まない（`Unsupported`）。グループの入れ子は 64 段まで。セルはキャンバスの範囲に切って描き、タイルマップはキャンバスに重なるタイルだけを描く（どちらも 64 行ごとに中止を確かめる）。1 フレームを描くあいだに展開するセル・タイルセットは合計 `max_value_bytes` まで（タイルの爆弾を断る）。フレームをまたいで使い回す展開済みのものは、タイルセットと、後のフレームのリンクが指すセル（それを描く最後のフレームまで）だけを、合計で値の大きさ（と `max_value_bytes`）まで持ち、超える分は持たずに使うたびに展開し直す（値は同じ。§9.9）。セルは、描く前にフレームごとの「層 → その層の最初のセル」の表を 1 度だけ作って引く（描く順の z・リンク・最後に使うフレームのどれも。ない層のセルや層の多いファイルでも、セルの数 × 層の数の手間にしない）。表を作る・引く手間 4,096 ごとに中止を確かめる。
- **PSD・PSB**：自作。合成済みの画像だけ（層があって合成済みの画像が本物でないものは `Unsupported`）。ビットマップ・グレー・インデックス・RGB の 8/16 ビット、圧縮なし・RLE。合成済みの画像の ZIP はツールによって流れの分け方が違い、確かめる相手もないので `Unsupported`（次の段へ）。PSB は長さの欄が広がる所（層とマスクの情報の長さは 8 バイト、RLE の行の長さは 4 バイト）を読み分け、どの長さもファイルの残りの長さと照らしてから使う。透明は、層の数が負か Mtrn などがあるときだけ。Photoshop の白の下塗りは、下塗りでしか成り立たない条件がすべての画素で成り立つときだけ戻す（ImageMagick などは下塗りしない）。CMYK・Lab・32 ビットは次の段へ。拡張子は psd・psb。
- **SVG**：resvg。結果は OS の libm に依存しうるので `reproducible()` は偽（アンカーを作る）。`<image>`（外部のファイル・data: のラスター画像・入れ子の SVG。pattern・mask などの中も）を含むものは `Unsupported`（resvg の raster-images は zune-jpeg の SIMD を有効にするので入れない）。文字は `PinnedOptions.svg_fonts` で渡したフォントだけで描き、渡していなければ `Unsupported`。usvg に渡す前に、ファイルの大きさ（16 MiB）・DTD の実体の展開（64 MiB）・要素の数（2²¹）・`<use>` の展開・marker の頂点ごとの複製（頂点の数 × marker の中の要素の数）を見積もって断る。DTD は引用符・注釈・PI を区別してバイト列のまま読み、パラメタ実体・外部の実体・マークアップや参照を含む実体は断る。入れ子の marker も断る。roxmltree・usvg・resvg は入れ子の深さだけ再帰し、スタックを使い切ると受け止められずに落ちるので、XML を読む前に生のバイト列で入れ子の深さを数えて 64 段で断り（2 MiB のスタックのデバッグのビルドで、重い形が 96 段まで動くことを測った）、参照（`<use>`・`url(#…)`・祖先から受け継ぐ fill・stroke・marker・CSS の規則）を展開した高さも 64 段で断る。参照の輪（pattern の中身が受け継いだ fill で自分を描き直す、など。ファズで見つけた）も断る。CSS の規則は、要素名・`.class`・`#id` の単純なセレクタだけ当たる要素を決め、それより複雑なセレクタはどの要素にも当たりうるとみなす。見積もりは再帰せずにたどり、手間（要素ごとの参照と辺の数の合計）は 2²⁴ まで。usvg はすべてのセレクタをすべての要素に照らし、子孫・`~` の結合子では祖先・兄弟をさかのぼって後戻りし（試す並びは、文書の深さ・兄弟の数から結合子の数だけ順に選ぶ組み合わせの数）、当たった規則と style 属性の宣言を宣言の数の 2 乗の手間で書き込むので、CSS のセレクタの数 × 要素の数と、これらの手間の合計（当たる要素の数は要素名・クラス・id ごとに数え、複雑なセレクタはすべての要素とする）をそれぞれ 2²⁷ までにする。セレクタの部分の数は 32 まで（simplecss は結合子の数だけ再帰する）。受け継ぐ参照は、受け継がないと分かっているもの（clip-path・mask・filter）のほかはすべて受け継ぐとみなす（`*fill` のような古い書き方の名前も usvg は fill として読む）。usvg は単位が objectBoundingBox の pattern・clipPath・mask と filter を、参照する要素ごとに中身ごと複製する（入れ子で指数に増える）ので、受け継いだ fill・stroke も使う図形ごとに数え、複製で作る要素の数を 2¹⁷ までにする。usvg は弧・円・楕円・角丸を半径に応じた数の曲線に直す（半径 10³⁰ の弧 1 つで 6 秒を超えた）ので、図形の属性・style・CSS の宣言の数の絶対値は 10⁹ まで（色・id・参照・名前の中の数字は数として読まない）。
  **文字のレイアウトの上限**（M11 の検証 S1。`codec/svg_text.rs`）：usvg は文字の塊（位置を付けた字から次の位置の前まで）ごとに字の数の 2 乗の手間をかけ（字ごとに塊の先頭から位置を数え直す）、塊の span ごとに塊を丸ごと形にし直し、書体にない字は集まりのすべての書体を調べる。木を作る `usvg::Tree::from_str` は中止を見ない（M4 Max で 'a' の 1 つの塊が 8 万字で 15 秒、120 KB の SVG 1 件でサムネイルと解析のジョブが各 58 秒、ライブラリを閉じるのも待たされた）ので、usvg に入る前に断る。手間は M4 Max の release の時間（ns）を目安にした単位で数え、上限は 1 件 1 億（100 ms ほど）。XML の木から `<text>` ごとに：要素 8,192 ＋ 字ごと（字の組で、ラテン文字・ギリシャ文字・キリル文字・結合文字・句読点 2,560、記号・CJK・絵文字 20,480、そのほか（アラビア文字・インドの文字・向きを変える制御文字・まれな文字）40,960）＋ 塊ごとに 字の数 ×（3 × 字の数 ＋ バイト数 ÷ 2）＋ span の数 × 字の数 × 塊のいちばん重い字の組の係数（256・512・32,768）。塊は `<text>` の始まりと、x・y のリストの最初が素直な数の text・tspan の最初の字（その節が空白だけなら分けない）で分け、textPath の前後・リストの 2 つめ以降では分けない（どれも塊を usvg より長く数える側）。textPath の中の字は、参照する図形の区間の数（弧を含む path は数の数 × 16、円・楕円・矩形は 256）× 2,048 を足し、塊の 2 乗の走査をもう 1 回足す。これを `<use>` の展開・参照ごとの複製・marker の頂点ごとの複製と同じに掛けて合計する。フォントを選ぶ・代わりを探す手間は書体の数で決まるので、usvg の既定の選び方を呼ぶたびに残りの手間から引き（選ぶ 1 回 8,192 ＋ 書体名の数 × 書体の数 × 2、代わりを探す 1 回 書体の数 × 160 ＋ いちばん重い塊を形にし直す分。同じ字・同じ使ったフォントの並びの答えは 1 つの木の中で覚えて調べ直さない）、尽きたら選ばずに木を作り終え、`Limit` にする。係数は字の種類ごとに測った最悪（字ごと：ラテン文字 2.2 µs、「龘」18 µs、アラビア文字 32 µs、「﷽」35 µs。span × 字：ラテン文字 205〜234 ns、和文・絵文字 352〜446 ns、アラビア文字 8.5 µs、左書きとアラビア文字を 1 字ずつ交互にした向きの並び 29.5 µs。どの書体にもない字を探す 1 回 118 µs（787 書体））。直したあと、上限の近くで受け付けた形はどれも 1 件 92 ms 以下だった（ラテン文字の 1 つの塊は約 4,900 字、和文の 1 つの塊は約 3,300 字、100 字ずつの text は合わせて約 2.5〜3 万字、1 字ずつの span の塊は約 600 字、和文の 10 字のラベルは約 450 個、アラビア文字の 10 字のラベルは約 130 個まで）。これを超える文字の多い SVG は `Limit` になり、サムネイルは failed、解析は `too_large` の failed になる。この範囲で受け入れる（M11 の検証のあとのユーザーの決定 20。上限を広げると、1 件の最悪の時間もその分伸びる）。textPath は字ごとに path の区間をたどり、弧長を変形の拡大に応じた精度で求める（拡大の幾何平均が f32 であふれると精度が 0 になり、区間ごとに 2²⁰ 回分ける。10²¹ の拡大で曲線 4 つ・100 字が 5 分を超えた）ので、textPath に至る変形の拡大の上限（transform・patternTransform・svg と symbol と pattern の viewBox の積を、`<use>` などの参照の先のいちばん大きいものに掛けたもの。viewBox を当てる表示の領域の大きさは、10⁹ と、文書の svg・use・pattern・symbol の幅・高さの単位つきの大きさ（in・cm・mm・pt・pc は 96 dpi の係数）のいちばん大きいもの。100% を超える割合（入れ子で掛け合わさる）・em・ex の幅・高さがあれば無限大。viewBox を持たない pattern は href の先から受け継ぐので、文書の pattern の viewBox の拡大のいちばん大きいもの。中身の単位が objectBoundingBox の pattern・clipPath・mask は無限大（mask の中身は、マスクする要素の外接矩形の大きさで並べ、外接矩形は中の変形で大きくできる）。読めない変形と CSS の transform は無限大。変形のリストは usvg（svgtypes）と同じ文法で読む：数は path と同じく符号・2 つ目の小数点・指数でも区切り（svgo などが出す `translate(10-5)`・`matrix(.5 0 0 .5-10-20)`・`translate(.5.5)`）、関数のあとはコンマ 1 つまで、svgtypes が読めない書き方（コンマで始まる・続く、指数や単位の残り、ほかの記号）は読めない変形。M11 の 2 回目の確認 S6：R1 の直しで、空白で分けて f64 にならない数を読めないとしたため、参照先の path にこの書き方の transform を持つふつうの textPath を断っていた）を 10¹² で断り（10¹² では区間 1 万・1,000 字で 9 ms）、marker の中の textPath は `Unsupported`。さらに、弧長の逆引き（kurbo の `inv_arclen`）は、精度 ÷ 区間の長さ が f64 の刻みに近づくと区間が縮まず、2⁻⁶³ を下回ると分ける回数の計算が折り返して、どちらも終わらない（検証のあとの確認 R1：参照先の path 自身の transform `scale(1e9) scale(1e9)`、許される祖先の拡大 10¹² と座標 10⁹、objectBoundingBox の mask、`1e9%` の入れ子の svg で、数百バイトの 1 字の SVG が止まった）ので、精度の比の上限 12 × 拡大の上限 × 参照先の座標の上限（usvg の精度は 0.5 ÷ max(拡大, 1)、区間の長さは制御点の折れ線 ≤ 6 × 座標の上限）を 10¹⁴ で断る。参照先の座標の上限は、usvg と同じく参照先の図形自身の transform と transform-origin（平行移動を含む。祖先の変形は使わない）で写したもの（1 より小さい拡大はそのまま使う。ただし usvg は合成の行列が f32 で「無効」（行の長さ √(a²+c²)・√(b²+d²) が 1.2 × 10⁻⁷ 以下か、値があふれる）な変形を変形なしに置き換えるので、拡大の上限の積が 1 未満で合成の行の長さが 10⁻⁶ 以下になりうる変形は、変形なしも含むよう拡大を 1 とみなす。S6 を直すときに見つけた穴：`scale(1e-8)` の参照先と祖先の拡大 10¹¹・座標 10⁹ が見積もりを通り、弧長の逆引きで止まった）：path は絶対の命令の数の最大と相対の命令の数の和の和の 4 倍（弧・S の反射）、T が続けば (2 × 続く数 + 1) 倍（制御点が反射で遠くなる）、rect・circle・ellipse・line は長さの単位つきの和、polyline・polygon は数の最大の 2 倍、em・ex の長さは無限大。M4 Max の release で、比が 7×10¹⁶（尖った曲線）〜10¹⁸（なめらかな曲線）を超えると止まり、それより下では 1 曲線 0.5 ms 以下、比 10¹⁵ までなら区間 1,000・字 3,000 でも時間は比によらなかった（字の塊の 2 乗の手間で決まる）。上限 10¹⁴ は止まり始める比の 1/700 で、ふつうの textPath（Inkscape の mm と viewBox・Illustrator の matrix・地図の座標 10⁶ のラベル）は 10⁵〜10¹¹ ほど。textPath の参照先の区間の数は id ごとに 1 度だけ数える（多くの文字の節・多くの textPath が長い path を参照しても、見積もりの手間が積にならない）。ファズの対象 `decode_svg_text`（`testing::fuzz_svg_text`。字の少ない小さなフォント 2 つを渡して、文字のレイアウト・代わりのフォント・見積もりの道を通す。`decode_svg` はフォントを渡さないので通らない）。stable の変異（release、60 秒）で `svg_text` 約 2,826 万回・`svg` 約 1,239 万回回し、何も見つかっていない。
  描く前に、resvg の描き方に合わせて木（mask・clipPath・フィルタの feImage・文字の輪郭・pattern の中身も）をたどり、資源を見積もる（`check_render`。超えたら `Unsupported`）：(1) 根からの道筋ごとに同時に生きる一時の画像の合計（層は 1 枚がキャンバスの 25 倍まで広がり入れ子の層は同時に生きる、mask と clip は層ごとに画像とマスク、フィルタはプリミティブの結果をすべて持つ、pattern のタイルは外側のタイルを持ったまま中身を描く）を絶対の予算 `max_value_bytes` まで、(2) 描く手間（画素の数。図形の外接矩形と描く面の小さい方・層の合成・プリミティブごとの式：feMorphology は層の画素 × 半径の矩形、feTurbulence はオクターブの数、feConvolveMatrix は行列の大きさ、ぼかしは半径の分。図形は、たどるたび（pattern・clipPath・mask の中身は参照ごと）に、点 × 20 ＋ 辺が覆う行 × 4（区間ごとの制御点の外接矩形の幅 ＋ 高さ × 次数 × 変形の拡大と、次数 × 描く面の高さ の小さい方。path ごとに 1 度だけ数える）、線は塗りの 4 倍と区間ごとの継ぎ目 8 点・線の太さの行、破線は 1 本 4 点と 2 つの端の行（長さの上限 × 破線の数 ÷ 周期。tiny-skia は 1 本の path に 100 万本まで））を 2³² とキャンバスの 64 倍の大きい方まで（resvg の描画は途中で止められないので、手間で時間を抑える）、(3) 変形のあとの座標が ±10⁸ 画素を超える図形を断る。文字の輪郭を 2 度目から描き直す分（pattern・clipPath・mask の中の文字を参照ごとに）は、文字のレイアウトの残りの手間から引き、尽きたら `Limit`（1 度描く分は字ごとの手間に入っている）。いずれも検証とファズで見つけた形（pattern のタイルの 209 GB の確保・半径 10³⁷ の楕円の遅い入力など）。点の重み（検証のあとの確認 R3）：M10 からは点を 1 単位で数えていたので、文字を userSpaceOnUse の pattern に入れて 2,000 回参照すると 12 秒、15,000 個の大きな曲線（9 万点）の pattern を 4 万回参照すると 13 分かかるものを受け付けていた。重みは M4 Max の release の時間（1 単位 ≈ 1 ns）に合わせた：小さな字の輪郭は 1 点 21 ns（和文 32 ns）、タイルいっぱいの曲線は 1 行 2.8〜3.4 ns、細かい破線は 1 本 32 ns、太さ 8 の線は塗りの 5 倍。直したあと、上限の近くで受け付けた形は、文字の pattern（'a' 4,000 字 × 6 参照）82 ms・（'a' 400 字 × 150 参照）97 ms・（「龘」1,000 字 × 5 参照）92 ms、文字のない大きな曲線の pattern（1,200 参照）3.4 秒、細かい破線 70 本 0.97 秒で、文字は 1 件 100 ms ほど（決定 20）、文字のない形は 2³²（画素の層の合成で 8 秒ほど）の範囲に収まった。残る穴：多くの長い辺が交わる形は、tiny-skia が行ごとに辺を並べ替える手間が交わりの数で増えるので、行の数で数えるだけでは足りない（2048² に 30 万本の長い線で 3.2 秒、見積もりの約 5 倍）。
  **別のプロセスで読む**（M11 の決定 23。ADR-164。kura-core の `codec_ext::svg_worker`）：2 回目の確認で、見積もりをすり抜けて数十秒〜数時間止まる形が続けて見つかった（S1：回転を含む変形の下の太い線の外接矩形を木を作る段で求める、1.4 KB で 7 分。S2：stop の多いグラデーションの塗り、4,000 枚で外挿 3.6 時間。S3：同じ offset の stop の 2 乗、99 万個で 183 秒。S4：細かい破線の丸い端、37 本で 310 秒。S5：回転した pattern の塗り、102 秒。S7：オクターブの多い feTurbulence、18 秒）。木を作る段（usvg）も描く段（resvg）も中止を見ないので、アプリ（サムネイル・解析・アニメの帯。M12 のエディタも）は、このデコーダを同じ識別子・段・再現の約束のまま `SvgWorkerDecoder` に差し替え（`install`。アプリと kura-devtools の `EngineFactory::codecs`）、形も値も呼ぶたびにアプリ自身を `--kura-svg-worker` 付きで起動した子に頼む。子は Tauri を始めずに、同じ固定の段のデコーダ（`kura_mac::pinned_options()` のシステムのフォント）で読んで返事を書いて終わる。値・識別子・版・`DecodeStamp` はプロセスの中と同じ（手元の 1,439 件と確認のケースで、値のダイジェスト・記録・エラーの言葉がすべて一致）。やり取りは子の標準入力・標準出力の決まった形（版付き・ビルドの印付き・長さ付き・上限付き。親は返事を信用せず、見出しを `Limits` で確かめ、中身の長さが見出しから決まる長さと等しいことを確かめてから、届いた分だけタイルに組む。子は頼みを長さどおりに読んだら答え、標準入力の EOF を待たない）。時間の上限は形 2 秒・値 10 秒で、超えたら子をグループごと SIGKILL して `Limit`（「SVG を読むのに時間がかかりすぎます」。サムネイルは ImageIO へ回さずに種類の絵、解析は `too_large`）、見張りの中止でも止めて `Canceled`、子が落ちた・壊れた返事は `Decode`。**実行ファイルとビルド**（M11 の 3 回目の確認 W2）：働き手の実行ファイルは起動のたびに求める（アプリと kura-devtools は kura-mac の `current_executable`。`proc_pidpath` で、動いているアプリを移す・改名しても今の場所を返す）。頼みと返事の先頭に、やり取りの版とは別に親と子のビルドの印（`build_stamp`：SVG のデコーダの識別子・kura-core と kura-engine の版・ビルドの種類（debug・release）・CPU・フォントの有無と総称の書体。フォントの数は、数えるのにシステムのフォントを開いて読む必要があるので入れない）を入れ、子は違えば頼みの後ろを読まずに専用のエラーを返し、親は返事の印・版・ビルドの印で照らす。起動できない・実行ファイルが分からない・別のビルド（働き手でないものの返事を含む）は、アイテムのせいではない一時的な誤り（`EngineError::CodecMissing`。`tool` が「SVG を読む働き手（理由）」。`is_unavailable`。子の返事からは作れない）にし、サムネイル・解析のジョブはそのアイテムを失敗にせず（`pending`・`stale` のまま）、その回のほかの結果を書いてジョブを失敗にして止める（次にジョブが積まれたときにやり直す）。同じビルドの別の写しに置き換えたもの（版も設定も同じ）は見分けない。**起動の鍵**（W1）：子の起動はプロセスで 1 つの鍵（`tools::spawn`）の中で行う（macOS の std はパイプを作ってから FD_CLOEXEC を付けるまでに隙間があり、そこで同時に起動した兄弟の子がパイプの端を受け継ぐと、ふつうの SVG の子が EOF を待ち続けて時間切れになった。120 秒・16 スレッド・遅い子 6 本の stress で 6.8 万回に 2 回、直したあとは 120 秒を 2 回で 11.2 万回に 0 回。鍵の分、この stress で読めた回数は 2 分で 5.4〜5.8 万回に減ったが、SVG だけのサムネイルのジョブは 130 件/秒で変わらない）。親が落ちた・終わったときも、子は頼みに書いた時間の上限に 2 秒を足したら自分で終わる（止まる SVG を読み続ける子を残さない）。子の数は同時の呼び出しの数まで。子のメモリは予算の外なので、入力の大きさ（16 MiB。親が先に断る）と上の見積もりを前段として残し、予算の見積もり（`work_bytes`）はプロセスの中のデコーダのものを使う（親が受け取る値の 1 倍）。**確保の上限**（ADR-164 (4)）：子の確保の総量に、エンジンの見積もりから段ごとに決めた上限を付ける。子の確保器（kura-mac の `ReturningAllocator`。テストの働き手 `kura-svg-worker` は `System` を包んだもの）が目印（kura-core の `svg_worker::AllocMeter`）を持って `serve` に渡し、働き手だけが数え始める（アプリの本体では確保ごとに旗を 1 度読むだけ）。数えるのは数え始めてからの確保の総量（解放した分を引き、16 バイトに切り上げる。取り直しは写すあいだ新旧の両方）で、上限を超える確保は断る（ヌルを返す）。上限は、頼みを読んだら 64 MiB ＋ 入力 × 32（前段の見積もり）、木を作る前に 64 MiB ＋ 実体を展開した文字の数 × 32 ＋ use・marker を展開した要素の数 × 2 KiB、値を読むときは描く前にキャンバス × 3（tiny-skia の画像・乗算を戻した行・値のタイル）＋ 描く前の見積もりの一時の画像（層・mask・clip・フィルタ・pattern のタイルの同時に持ついちばん大きい合計）＋ 128 MiB ＋ 入力 × 64 を、それぞれそのときの量に足したもの。木を作る前と描く前の見積もりは、デコーダの見積もりの口（`svg::PlanHook`。`Plan::Tree`・`Plan::Render`。値には効かない）で受け取る。断られた子は Rust の確保の失敗で abort するか（親は標準エラーの「memory allocation of … failed」で見分ける）、`try_reserve` などのエラーを返し（子は断った確保があれば `Decode` に直す）、親はどちらも `Decode`（「SVG を読むのにメモリを使いすぎます」。`is_memory_limit`）にする（サムネイルはほかの `Decode` と同じく ImageIO へ回し、ImageIO の道は SVG のサムネイルを作れないので種類の絵になる。解析は読めないものとして失敗）。確保器が数えていない働き手（各 main で目印を渡し忘れたなど）は、上限なしでは読まずに内部の誤りを返す。係数は、受け付ける正しい重い形の実測（`kura-devtools bench svg-worker --memory`：プロセスの中で同じデコーダ・同じ目印で数える）に余裕を見た値：木は 1 要素 0.5〜1.1 KB（marker の複製・塗りの rect・objectBoundingBox のグラデーションを写す use）、前段は文字 1 バイトあたり最大 16（小さな rect が 15 MB）、線の外接矩形を求める一時の外形で 1 本の太い線が 1 バイトあたり 15、描く段の一時は丸い継ぎ目の太い線 1 本（80 万区間）で入力 1 バイトあたり 76・丸い端の点線は 1 個 1.5 KB。上限に対する割合は、手元の 1,439 件が前段 4%・木 3%・描く段 26%、16000² の値が描く段 95%（キャンバス 3 枚の 3,072 MB。上限は一時の画像 35 MB と下駄を足した 3,242 MB）、地図風の線 30 万区間が 10〜18%、要素の多い木（小さな rect・path 15 MB、34〜68 万要素）が前段 41〜43%・木 25〜30%、use の展開（100 図形のアイコン × 3,600。145 KB で木 250〜370 MB）が 31〜45%、丸い端の点線 10 万個の 1 本が描く段 90%、丸い継ぎ目の太い線 1 本が 70%。これを超える形（丸い端の点線は、キャンバスが小さければ 1 本 9 万個ほどまで）は、プロセスの中では読めても働き手では `Decode` になる。実測（M4 Max・release）：子の起動は 1 回 約 5 ms（アプリと同じ枠組みを読み込むため。フォントなしの `kura-svg-worker` は 2 ms）、ふつうの SVG 1 件は形と値で 2 回起動して p50 11.7 ms・p95 19.9 ms・最大 78 ms（プロセスの中は p50 0.23 ms・最大 63 ms）、サムネイルのジョブ（SVG だけの 1,084 件）は 127 件/秒（プロセスの中は 745 件/秒。見積もりの形を 1 件ずつ読む分が多い）。上限を決めた実測：受け付ける重い形の形は 16 MiB の地図風で 0.24 秒、文字の上限の近くで 0.05 秒、値は地図風の線 30 万区間で 4.5 秒（コアの数の 16 件を同時に描くと 6.8 秒）、16000×16000（値 1 GiB）を描いて送るまで 2.7 秒。通しの確かめ（`kura-devtools import`）で、S1〜S5・S7 の 12 件のうち 11 件がサムネイル・解析とも時間で失敗になり（S4 の 1 本は 8.8 秒で描けた）、ジョブは先へ進み（サムネイル 43 件 42 秒・解析 81 秒）、ジョブの途中でライブラリを閉じるのは 14〜83 ms だった（プロセスの中では S の形 1 件で数分〜数時間待たされた）。確保の上限で、確認の形のうち見積もりを通って確保が膨らむものは時間より先に止まる（子の最大の常駐。前は時間で止めるまで）：S1 の 40 区間が 0.2 秒・58 MB（前は 2.5 GB）、S1 の 2 区間が 0.14 秒・39 MB、S2 の 4,000 枚が 0.08 秒・458 MB（前は 4.9 GB）、S4 の破線（1 本 100 万本）が 0.04 秒・48 MB（前は 1 本が 8.8 秒・1.27 GB で描け、37 本は時間で止めた）。ほかの S2・S3・S5・S7 は時間の上限で止まる（子は 210 MB 以下）。残ること：子のメモリは予算の外で、同時に読む子の数だけ重なる（1 つの子は上の上限まで。見積もりを通る最大の入力・キャンバスでは数 GB になりうる）。

### 9.6 段 6 の音声のコーデックの約束

詳しい約束は各コーデックのソースの冒頭（`crates/kura-engine/src/codec/{aiff,flac,mp3,lossy,symph,pcm}.rs`）に書き、ここは要点だけ。どれも形（`shape`）と中身（`decode`）が必ず一致するように、長さはデコードせずに決める。形がちょうどの長さ（`Exact`）の形式は、デコードした長さが違えば壊れたファイル、上限（`AtMost`。MP3・AAC）の形式は、上限を超えれば壊れたファイルで、短いものは短く読む。

- **AIFF・AIFF-C**（自作）：AIFF の整数と、AIFF-C の `NONE`・`twos`・`in24`・`in32`・`raw `・`fl32`・`fl64`・`sowt`（16 ビットと、バイトの順によらない 8 ビット）。ほかの圧縮は `Unsupported`（次の段へ）。チャンクの数は 65,536 まで（WAV も同じ。小さなチャンクを並べたファイルの走査で止まらないように）、次のチャンクが今の位置なら seek しない（`BufReader` のバッファを捨てない）。フレーム数は SSND の長さで決め、COMM の numSampleFrames は使わない（CoreAudio・ffmpeg・libsndfile と同じ。ADR-148）。80 ビットのサンプルレートは整数だけで最も近い整数（偶数への丸め）に読む。INST の sustainLoop をループ点にし、その 2 つのマーカーはマーカーの一覧から除く。NAME・AUTH・`(c) `・ANNO をタグに。メタデータの数と大きさは WAV と同じ予算。書き出しは整数を AIFF、浮動小数（32 ビット）を AIFF-C の fl32 に。タグは読み取りと同じ形（4,096 バイトまで文字の境目で切り詰め、NUL まで、前後の空白なし）にして書く（書いて読み直したものが同じになるように。FLAC も 4,096 バイトに切り詰める）。
- **FLAC**：読みは自作（`codec/flac_read.rs`。RFC 9639。M16 段 1 で symphonia 0.6.1 から替えた。値は仕様で 1 つに決まるので識別子 `flac-symphonia-dec/1` のまま。ADR-216）。STREAMINFO の MD5（自作の `codec/md5.rs`）を照らす。長さは STREAMINFO の総フレーム数（0 ならフレームの長さの和）で、違えば壊れたファイル（MD5 も照らすので、途中で切れた FLAC は読まない）。受け付ける範囲は symphonia に合わせた（頭が `fLaC` でない・LPC のずらしが負なら `Unsupported`、STREAMINFO とフレームの頭の照合、Vorbis コメントからタグにする規則。細部は `flac_read.rs` の冒頭）。違うのは次の形だけ：(1) あとにフレームが続く壊れたフレーム・フレームのあいだの余分なデータは壊れたファイルにする（symphonia はそのフレームを黙って捨て、総フレーム数も MD5 もない FLAC では短い音声として読んでいた。最後のフレームが途中で切れた形は symphonia と同じく捨てて読む）。(2) 総フレーム数があれば最後のフレームのあとの余分なデータ（ID3v1 など）は読み飛ばす（symphonia は断っていた）。(3) 32 ビットのステレオの差のチャンネル（33 ビット）を正しく読む（symphonia が正しく読めた差 0 の定数などの形は同じ値）。照合のテスト（`flac_read.rs` の `same_values_as_symphonia_*` ほか）が、フィクスチャ・自作の書き出しの出力・仕様の枝を乱数で通した正しい FLAC 3,000 本（CRC-16 の前の余分なバイトを含む）・それらを壊したもので、symphonia が読めたものは同じ値（流して読む道も同じ標本）であることを、デバッグと release（symphonia が i32 のあふれで折り返す値）の両方で確かめる。速さは 5 分のステレオ 16 ビットで symphonia 0.173 秒・自作 0.189 秒（MD5 込み。M4 Max）。書きは自作（`flac-kura-enc/1`。ADR-148）：8・16・24 ビット、1〜8 チャンネル、4,096 フレームの固定ブロック、サブフレームは定数・生・固定の予測子 0〜4 から最小のもの（wasted bits を含む）、残差は分割ライス（次数 0〜8）、ステレオは 4 通りの組から最小、STREAMINFO の MD5、タグかループ点があれば VORBIS_COMMENT（vendor "kura"）にタグと LOOPSTART・LOOPLENGTH。どれも整数だけで決まるので、すべてのターゲットで同じバイト列。フレームは並列に作って番号の順に並べる。LPC は使わない（フィクスチャの掃引で元の 44%。flac 1.5.0 の `-0` は 49%、`-8` は 33%。LPC を足すならエンコーダの版を上げる）。空の音声は `Unsupported`（総フレーム数 0 は「不明」の意味で読み直せない。flac も空の入力は書かない）。出力は `flac -t`・metaflac・ffprobe で読め、標本が元と一致することを確かめた。
- **Ogg Vorbis**：読みは自作（`ogg-vorbis-kura-dec/1`。M16 段 2。ADR-217）。Ogg の読み口は `codec/ogg_read.rs`（RFC 3533。パケット・グラニュール・旗は libogg と同じ。CRC の合わないページ・番号の飛び・続きの旗の食い違い・途中で切れたパケットは `Decode`、連結は `Unsupported` で次の段へ、Theora などとの多重化は最初の Vorbis だけ）。Vorbis は `codec/vorbis/dec/`：libvorbis 1.3.7（aoTuV b6.03 に同梱。書き出しの照合用の C と同じ源）の bitwise.c の読み・info.c・codebook.c・sharedbook.c の decode・floor0.c・lsp.c・floor1.c・res0.c・mapping0.c の inverse・mdct.c の `mdct_backward`・block.c と synthesis.c の合成を、書き出しと同じ規則（§9.7 の 12 か条）で移した。正しさの基準は照合用の C（`crates/vorbis-tables/oracle/tools/oracle_dec.c`。libogg と libvorbis で `decoder_example` と同じ流れに読む）と、出した PCM がビット単位で一致すること（`KURA_VORBIS_ORACLE` のときの `codec::vorbis::dec::tests::bit_exact_against_the_c_decoder`。Vorbis のフィクスチャと、自作の書き出しの 8 レート × 1・2・3・6・8 チャンネル × 品質 −1・0・5・10 × 4 種の音の 160 本）。始まりと終わりの切り取りは `vorbis_synthesis_blockin` のグラニュールの扱いのまま（libvorbis の切り取りは出す前のブロックの分だけ）。長さは値を作らずに `blockin` の位置の計算を回して数える（数えるときは codebook の復号の表・floor と residue の look を作らない）。音声のパケットが読めない（音声の印でない・mode が正しくない）ものは `Decode`（C の `decoder_example` は飛ばす）、長さ 0 のパケットは C と同じく飛ばす。チャンネルは Vorbis の `i` を kura の `ORDER[n − 1][i]` 番目に（前の symphonia と同じ）、9 チャンネル以上は `Unsupported`。タグは段 1 の FLAC と同じ規則。codebook の表（setup の長さ・量子化の値と、使う項目ぶんの復号の表。libvorbis と同じく使わない項目の表は作らない）の量を setup を読みながら足し（ADR-218）、`min(max_value_bytes, 256 MiB)` を超えれば確保の前に `Unsupported`（ordered の codebook は数十ビットで 2^24 − 1 項目を宣言でき、C は長さの表をそのまま確保する）。読み手が持つ量の見積もり（`codec::held::ogg`）も同じ式で、setup の表は形を読む間も、復号の表は流して読む間だけに数える。切り取る前の長さの和（デコードする量）も上限で確かめる。前の symphonia（`/3`）とは、フィクスチャで長さ・タグが同じ、値の差が 1e-4 未満。libvorbis と同じく、値のない codebook を floor 0 が使う setup などは断る（上限の試験の細工のフィクスチャ `ogg-vorbis-granule-trim.ogg` も断る）。
- **ALAC（m4a）**：読みは自作（M16 段 3。ADR-219）。MP4 の読み口は `codec/mp4_read.rs`、ALAC のビット列は `codec/alac_read.rs`、デコーダの口は `codec/alac.rs`。識別子 `m4a-alac-symphonia-dec/1` を変えないので、symphonia 0.6.1（`IsoMp4Reader`・`AlacDecoder`）が読めた正しいファイルでは同じトラック・パケット・長さ・cookie・文字列のタグ・元の形式を出す：箱は symphonia の読み方（残り 8 バイト未満と親を越える子は黙って捨てる）、最上段は ftyp と moov を読んだあとの最初の mdat・moof で止まり（ftyp・moov がなければ `Unsupported`）、トラックは moov の trak の順にコーデックが NULL でない音声の最初のもの（ALAC でなければ `Unsupported` で AAC のデコーダへ）、ALAC は音声の見本の直下の `alac` の子（`wave` の中は見ない）、レートとチャンネルは cookie の値、トラックの終わりは stts の数、長さは stts の delta（編集リスト・iTunSMPB は当てない）、断片（moof）も読み（trak と trex は添字で対応、base は tfhd の base_data_offset か moof の頭、tfdt は見ない）、タグは最後の版（moov/udta の最後の meta の ilst、なければ最上段の meta）の 7 つのキー（`©nam`・`©ART`・`©alb`・`©cmt`・`©day`・`©gen`・`cprt`）の UTF-8（型 1・4）と UTF-16（型 2・5。BOM で向き）。ALAC のビット列も symphonia の振る舞い（チャンネルの並び：7 は L R C LFE Cs Ls Rs、8 は L R C LFE Lc Rc Ls Rs、order 31 も 1 次の積分のあとに予測を回す、mode 15 でも order 0 なら何もしない、係数は i32、END がなくても・CPE が入りきらなくても誤りにしない、frame_length は 65,536 まで）で、symphonia が折り返さない算術（予測の差・係数の適応・ステレオの戻し）もアプリ（release）の symphonia と同じく折り返す。前と違うのは（ADR-219 (3)）：stts と stsz のサンプルの数の食い違い・大きさ 0 のサンプル（trun の既定の大きさ 0 を含む）・ファイルの外のサンプル・サンプルのある moof のあとに mdat がないまま終わる形・選んだトラックの必須の箱（mvhd・tkhd・mdia・mdhd・hdlr・minf・stbl とその表）がない形は `Decode`、非圧縮の大きさに 1 MiB を足した大きさを超えるパケット（作業領域の見積もりの外。正しいエンコーダは書かない）は `Limit`、chunk・trun の位置が前のサンプルの終わりより前（symphonia は前の終わりから続けて読んだ）・1 つの moof に同じトラックの traf が 2 つ以上（symphonia は最後のものだけ）・trex の track_id が trak と違う（symphonia はほかのトラックを混ぜた）形は `Unsupported`（次の段が正しく読む）。逆に、ほかのトラック（チャプター・カバー）の表の誤り・使わないタグの項目の誤り・ftyp の主ブランドの非 ASCII・mvhd の版・大きさ 0 の最上段の mdat・stz2 では止めない（symphonia は開けなかった）。照合は dev 依存に残した symphonia と、afconvert・ffmpeg のフィクスチャ 9 つ（16・20・24・32 ビット、1・2・6・8 チャンネル、断片、日本語のタグ）・乱数で作った正しい m4a 300 本・壊したもの 1,500 本・構造のある乱数のパケット 4,000 本で行う（`codec::alac::tests`・`codec::alac_read::tests`）。速さは 5 分のステレオ 16 ビットで symphonia 0.35 秒・自作 0.30 秒。MP4 の中の AAC も M16 段 4 からこの読み口で読む（下の AAC-LC。トラックは `Want::Aac` で選び、esds の objectTypeIndication 0x40・0x66・0x67 と最後の DecoderSpecificInfo を AudioSpecificConfig に、iTunSMPB の自由形式のタグ（`----`）も読む）
- **AAC-LC（m4a・ADTS）**：読みは自作（`m4a-aac-kura-dec/1`・`aac-adts-kura-dec/1`。M16 段 4。ADR-220・ADR-221）。`codec/aac/`：ADTS の読み口（`adts.rs`。前の symphonia と同じく、頭ごとに同期の語まで 1 バイトずつ探し、終わりまでに見つからなければ流れの終わり（末尾の ID3v1・APEv2・0 の詰め物を読まずに終わる）。ファイルの頭の ID3v2 は大きさで飛ばす。最初の頭が見つからない・最後のフレームが切れたものは `Decode`、途中で形式・配置が変われば `Decode`（symphonia は最初の形のまま読んだ）、1 つのフレームに raw_data_block が 2 つ以上なら `Unsupported`）、m4a は段 3 の MP4 の読み口（esds に AudioSpecificConfig がなければ `Unsupported`）。AudioSpecificConfig は object type 2（LC）・1,024 フレーム・channel_configuration 1〜7 だけを読み、HE-AAC の明示の印・960 フレーム・dependsOnCoreCoder・PCE で決める配置（0）は `Unsupported`（次の段へ）。raw_data_block の要素（SCE・CPE・LFE。DSE と PCE は読み飛ばし、FIL の SBR の拡張は `Unsupported`、CCE・gain control も `Unsupported`）を配置の要素の並び（ISO の表 1.19）と照らし（合わない並び（2 チャンネルに SCE が 2 つ・要素が足りないなど）は、ほかの並べ方で読める次の段へ `Unsupported`）、kura の並び（WAV のチャンネルの印の順）に置く。長さ 0 の section は構文どおり受け付け（前の symphonia と同じく 1 つの窓の組に 64 まで）、壊れた入力で範囲を外れた intensity の位置・雑音のエネルギーは ffmpeg と同じ範囲（−155〜100・−100〜155）に収める（倍率を有限に）。7 は SCE（FC）・CPE（Lc・Rc → FLC・FRC）・CPE（L・R → FL・FR）・CPE（Ls・Rs → BL・BR）・LFE で、AudioToolbox の読みと同じ（ffmpeg 9.0.2 は最初の CPE を FL・FR、2 つ目を SL・SR に置く）。逆量子化・PNS・M/S・intensity・TNS・窓（サイン・KBD）・逆 MDCT（DCT-IV を M/2 点の複素 FFT で）は ISO のとおりで、三角関数・ベッセル関数・x^(4/3)・2^(x/4) の表は作るときに `crate::math` で求める（平方根は std）。PNS の雑音は ChaCha8（ADR-220 (3)。決まった種で流れの頭から。帯ごとに乱数のバイト b を 2b − 255 にし、2 乗の和（整数でちょうど）で帯のエネルギーに合わせる。CPE で M/S の印のある帯が両方とも雑音なら同じ並び）。形・切り取り・長さは前の symphonia の読み手と同じ（priming は iTunSMPB か elst の最初の空でない編集で切り、ADTS は切らない。形は上限 `AtMost`。帯域の中の SBR の印は、形を決めるときに先頭の 16 パケットで探し、読むときは見つけた所で断る）。m4a のサンプルはチャンネルあたり 8 KiB まで（超えれば `Limit`。AAC のフレームは 1 チャンネル 768 バイトまで）。照合（ADR-221）：ffmpeg 9.0.2・afconvert のフィクスチャ（モノラル・3〜7.1 チャンネルを足した）とコーパス 115 本（3 種の音 × 8〜96 kHz × 24〜256 kbps、モノラル・ADTS・VBR）で、PNS のないものはチャンネルごとに 118 dB 以上（ほとんど 135 dB。f32 の丸めの差）・長さはちょうど同じ。PNS のあるものは、試験だけの ffmpeg と同じ雑音にすれば ffmpeg の読み取り（16 ビットの参照の丸め、f32 とは 135.8 dB）と一致し、ChaCha8 の雑音は 1 kHz ごとの帯のエネルギーが 0.53 dB 以内。前の symphonia（`/2`）とは、symphonia と同じ雑音で 132.7 dB。速さは 5 分のステレオで symphonia 0.118 秒・自作 0.100 秒。
- **MP3**（nanomp3 `=0.2.0`、`alloc` だけ）：minimp3 とビット一致の純 Rust で、libm を使わないので値を再現できる（`reproducible()` は真）。layer 3 の MPEG-1・2・2.5 だけで、最初のフレームが layer 1・2（.mp3 の拡張子の MP2 など）なら `Unsupported`（nanomp3 は layer 1・2 の feature を入れないと、標本を出さずにエラーにもしない）。長さは開くときに決め、形はその上限（`AtMost`）：見つかったフレーム（`nanomp3::frames`）の標本の数の和（中身から出うる長さ）と、Xing・Info（LAME・Lavc）のタグの値（エンコーダの遅延と詰め物を切った長さ。nanomp3 はこのとき走査しない）の小さいほう。タグのフレームの数が 0（途中で止まった ffmpeg の出力の形）なら長さは分からないものとして全部読み、タグがなければ nanomp3 の全体の走査の値。最後の完全なフレームの終わりまでを読むので、途中で切れたファイルは短く読む（nanomp3 は切れた最後のフレームや末尾のゴミを「形式が変わった」エラーにする）。free format（ビットレート 0）は、`nanomp3::frames` が最後の 2 フレームを見つけられないので切らず、上限にその分を足す。途中でチャンネルの数・レートが変わるものは読まない。ID3 のタグは読まない。
- **symphonia**（部品のクレートを `=0.6.1`、既定の feature なし。M16 段 2・4 からは Vorbis・AAC の旧版の読み手だけで、段 10 で外した（ADR-227）。この項と下の細目は外す前の記述）：Probe を通さず、形式の表で読み口とデコーダを選ぶ。ファイルは `max_value_bytes` まで読み込んでから渡し、読み口は `read` のたびに、パケットごとにも中止を確かめる。壊れたパケットは飛ばさずエラーにする。
  - **Vorbis・AAC**：段 6 では、デコーダの中で std の超越関数が表を作るので値を再現できず、`reproducible()` を偽にしてアンカーを作る扱いだった。段 9 で超越関数を libm に差し替えた写しにして、再現できるようにした（識別子を上げた。§9.8・ADR-153）。以下は段 6 のときの記述：編集するときはアンカーを作る（§9.4）。FLAC・ALAC は整数だけで再現できる。m4a は中身で再現の可否が違うので ALAC 用と AAC 用のデコーダを分け、扱わない中身は `Unsupported` で次へ回す。
  - 長さ：ALAC・Vorbis はパケットの長さ（遅延・詰め物を除いた数）の和を `Exact` にする（Vorbis は最後のグラニュールで切る）。デコードした長さが形と違えば（長いときも）壊れたファイル。AAC は priming を自前で切る：iTunSMPB（Apple）があればその priming と長さ、なければ MP4 の elst（ffmpeg）の最初の空でない編集、どちらもなければ切らない（ADTS は常に切らない）。切るときは、切る前の長さ（パケットの長さの和）まで読んでから切る（編集リストが中身の後ろを大きく切るファイルも読む）。形は上限（`AtMost`。切り取りの長さは、中身から出うる長さで抑える）。
  - デコードする量：パケットの長さを数えるとき、切り取る前の長さ（`dur` と前後の切り取り。デコーダが実際に作る量）の和も `max_audio_frames`・`max_value_bytes` で確かめる（Ogg のページのグラニュールで長さを 0 近くまで詰めると、形は小さいまま大量のパケットのデコードを通せてしまう。検証で見つけた。2,000 パケット・4 KB のファイルで確かめる）。
  - HE-AAC：AudioSpecificConfig の明示の印（オブジェクトの種類 5・29、GASpecificConfig のあとの同期の拡張 0x2B7・種類 5・sbrPresentFlag = 1）があれば `Unsupported`（symphonia は半分のレートで読んでしまう。次の段の AudioToolbox・ffmpeg へ）。ffmpeg は SBR がないことを同期の拡張（sbrPresentFlag = 0）で明示するので、旗まで読む。帯域の中だけの暗黙の SBR（HE-AAC の ADTS、ASC に印のない m4a）は、段 9 から symphonia-codec-aac の写しが fill 要素の SBR の拡張（EXT_SBR_DATA・EXT_SBR_DATA_CRC）を見つけたかを知らせ（`sbr_seen()`）、形を決めるときは先頭の 16 パケットをデコードして、読むときは読み終わりにもう一度聞いて、見つかれば `Unsupported` で後の段（AudioToolbox・ffmpeg）へ回す（LC の値は変わらない）。16 パケットより後で初めて SBR が出るものは、形は固定の段（LC）が答え、読みは後の段になる。
  - Vorbis：デコーダを作る前に、setup ヘッダの codebook ごとに symphonia が確保する大きさ（VQ の表、項目ごとの配列、探索表）を見積もり、合計が `min(max_value_bytes, 256 MiB)` を超えれば `Unsupported`。探索表は B = clamp(最長, 4, 8) ビットずつ読むブロックの木で、symphonia は完全な木でなければ表を作る前に断るので、深さ d = kB のブロックの数はちょうど 2^d − Σ_{長さ ≤ d} 数 · 2^(d − 長さ)（`Vec` の伸びを見込んで 1 要素 16 バイト）。検証で、長さ 17 の符号語 131,072 個の codebook（約 20 バイト）1 つで 143 MB、8 つ（約 300 バイトの Ogg）で 1 GB を確保させられると分かったので、表まで数えるようにした（そのファイルは今は確保の前に断り、ピークのメモリは 2.5 MB。乱数の形 9,000 個・codebook 1〜255 個の形 1,500 個で、見積もりが symphonia の実際の確保を下回らないことを確かめた）。floor0 の表・residue の作業領域・DSP の固定の確保（symphonia の上限で、最大でおよそ 14 MiB）は予算の外。Ogg の中の Opus は `Unsupported`（次の段へ）。
  - タグ：Vorbis コメント（FLAC・Ogg）と MP4 の iTunes のタグから title・artist・album・comment・date・genre・copyright、FLAC・Ogg のほかのキーは `vorbis:<KEY>` のまま運ぶ（FLAC に書き戻せる）。ALAC の元のビット数は magic cookie から読む。
- 他のツールで作ったフィクスチャ（sox・flac・lame・afconvert・ffmpeg・libvorbis）で照らした（`tests/fixtures.rs`、作り方は fixtures/README.md）：FLAC・ALAC・AIFF は元とちょうど同じ値、MP3・AAC・Vorbis は他のデコーダ（ffmpeg・afconvert・lewton）と長さがちょうど同じで、信号と誤差の比が 3.4×10⁸ 以上（参照の 16 ビットの丸めの大きさ。ffmpeg が書いた PNS のある AAC は雑音の並びの分だけ下がるので 3×10⁴ 以上。多チャンネルの AAC は 24 ビットの参照とチャンネルごとに 10¹⁰ 以上）。MP3 の free format は ffmpeg が読めないので LAME のデコーダと照らす。

### 9.7 段 7 の Ogg Vorbis の書き出しの約束

詳しい約束は `crates/kura-engine/src/codec/vorbis/mod.rs`（全体の地図・移植の規則・ブロックをまたぐ状態の表）、各ファイルの冒頭（どの C の関数・行を移したか）、`codec/ogg.rs`（ページ）に書き、ここは要点だけ（ADR-149）。

- **作り方**：aoTuV b6.03（libvorbis 1.3.7 が土台。crates.io の `aotuv_lancer_vorbis_sys` 0.1.6 に入っている C）のエンコーダの流れと表を Rust に移した（`ogg-vorbis-kura-enc/1`、`Tier::Pinned`）。aoTuV の独自の機能（M1〜M9・12 帯域の envelope・aoTuV の ATH と hypot）はすべて移し、**前増幅（`pre_amplitude`。音量を変える）だけを除く**。ビットレートの管理（bitrate.c の管理の枝）と SSE の枝は移さない（品質の VBR だけ）。表（テンプレート 18 個・codebook 598 冊・窓・ATH・マスク・aoTuV の M3・M7・M9 の表など）は `crates/vorbis-tables`（BSD-3-Clause。C のヘッダから `gen/` の道具で作ってコミットし、入力の C と生成物を SHA-256 で凍結）に置く。
- **正しさの基準**：前増幅だけを切った aoTuV の C を、FMA なし（`-ffp-contract=off`）・符号付き整数のあふれを 2 の補数で折り返す（`-fwrapv`）・SSE なし・超越関数を `libm =0.2.16` に差し替え・入力を一度に渡す形で組んだ「照合用のエンコーダ」（`crates/vorbis-tables/oracle/`。組み方は README。C の写しはコミットせず、crates.io の源に差分を当てて組む）と、識別・setup・すべての音声パケット・グラニュールがビット単位で一致する（コメントは vendor とタグが違うので除く）。照合のテストは `KURA_VORBIS_ORACLE=<組んだ場所>` のときだけ回る（`codec::vorbis` の回るテスト 136 件のうち 53 件。ffmpeg で長さを確かめる 1 件は `KURA_FFMPEG` も要る）。音声パケットを照らす範囲は、9 レート × 1・2・3・6・8 チャンネル × q −1・0・3・5・10、4・5・7 チャンネルとテンプレートの境のレートで 8 件、端の長さ、数秒の入力、NaN が途中に出る入力、aoTuV の衝撃の入力、極端な振幅（1e9〜`f32::MAX`）24 件、区間とスレッドの組、モジュールごとの中間値と導出の表。setup とヘッダは q −1〜10 のすべてで照らす（q 1・2・4・6〜9 の音声パケットは作業の記録で 312 本を照らした）。aarch64 の kura と x86_64 の kura（Rosetta）のどちらでも一致する。C の符号付き整数のあふれ（標本の絶対値がおよそ 1e9 を超えると residue の量子化で起きる）は未定義動作で、`-fwrapv` なしの `-O2` は `-O0` と違う出力を出すので、照合の基準は `-fwrapv` で定める（移植は wrapping の演算で写す）。float → int の範囲の外の変換は C では未定義のままで、aarch64 の飽和（Rust の `as` と同じ）に頼っている。
- **移植の規則**（mod.rs の 12 か条）：C の型（float → f32・double → f64・int → i32・long → i64）、暗黙の型変換、演算の順をそのまま写す。FMA（`mul_add`・`fma`）を使わない（モジュールのテスト `no_fused_multiply_add` が `vorbis/` のすべてのファイルと `ogg.rs` を読み、注釈とリテラルを除いたコードで呼び出しを探す）。超越関数は `math` だけで、使うのは初期化（表・窓・Bark）だけ。todB はビットの式、`rint` は `round_ties_even`、C の `max`・`min` マクロは比較の形のまま、aoTuV の部分的な選択ソート（`ssort`）はそのまま写す。C が範囲の外を読む所（`noiseoff[j][17]`、M7 の短い窓の `spectral[n]`）は、結果に効かないか設定のテンプレートでは届かないことを確かめて、読まない形にした。
- **範囲と設定**：1〜8 チャンネル、8,000〜192,000 Hz、2³⁰ − 2¹⁶ フレームまで（C の `int` の作業長があふれない範囲。48 kHz で約 6 時間）。`can_encode` はこの 3 つ（長さは形の最大）を見て、範囲の外は次の段へ回す。2 チャンネルは stereo のテンプレート（coupling・residue 2）、ほかは uncoupled（residue 1。5.1 の専用のテンプレートは使わない）。設定は `quality`（整数 −1〜10、既定 5。libvorbis の品質は `q / 10`）。元の品質から推定した値を渡すのは kura-core（M12 以降）。
- **入力**：WAV の並びの planes を Vorbis I §4.3.9 の並び（symphonia の `map_vorbis_channel` と同じ表）に直して渡す。NaN は 0、±∞ は ±1 にする（NaN のビットの形がターゲットで違い、todB がビットを値にするため）。1 を超える有限の値はそのまま。全体を一度に渡す（`vorbis_analysis_buffer(N)`・`wrote(N)`・`wrote(0)`）ので、1,024 フレームずつ渡す libvorbis の使い方とは、最初の外挿と envelope の先読みの差で最初の数ブロックの窓の長短が変わり、そのあとのブロックの位置がずれることがある（同じ入力なら常に同じバイト列）。
- **コメント**：vendor は `kura`。項目は LOOPSTART・LOOPLENGTH（`start < end ≤ 長さ` のときだけ）、`ENCODER=ogg-vorbis-kura-enc/1`、タグ（`common::vorbis_comments_for`。名前の重なりを除く。§9.2）の順。元の `ENCODER`（`vorbis:ENCODER`）は運ばない（RPG ツクール MV/MZ は LOOPLENGTH の次の項目の長さの下位バイトまで数字として読みうるので、決まった ENCODER を番兵にする）。コメントのパケットが 16 MiB 以上なら `Unsupported`（段 7 のときの読み手、symphonia の Ogg の読み口が読めたパケットの大きさ。書くバイト列の約束なので変えない）。
- **Ogg のページ**（`codec/ogg.rs`。凍結。変えるとエンコーダの版を上げる）：1 ページ目は識別ヘッダだけ（BOS・グラニュール 0）、コメントと setup は 2 ページ目から（setup で閉じる）、最初の音声パケットだけのページ（グラニュール 0）、「長いブロックで次が短い」パケットの直後では閉じない、本体が 4,096 バイト以上になったパケットで閉じる、最後の音声パケットだけの最後のページ（直前のパケットが「長・次は短」ならその 2 つ）に EOS、各ページのグラニュールはそこで終わる最後のパケットの窓の中心（最後のページは総フレーム数）。音声が 1 ページだけのストリームは lewton・ffmpeg が末尾を切らず（最初の音声パケットだけのページはそのため）、「長・次は短」の直後で閉じたページは lewton が数え誤る（そのため閉じない）。最後の音声パケットだけの最後のページは、検証で外しても長さが変わらなかったが、規則を単純に保つために凍結した。lewton の `OggStreamReader` は、最後が「長・次は短」のあとの短いブロックで終わる形で末尾を切りきれないことがある（192 kHz・8 チャンネル・q10 の正弦 1,000 フレームを 1,152 と読む。lewton の数え方の不具合で、ページの切り方では避けられない。symphonia・ffmpeg・libvorbis は正しい）。シリアル番号は `BLAKE3("kura-ogg-serial-v1" ‖ 値のダイジェスト ‖ 設定の正規の JSON)` の先頭 4 バイト（乱数・時刻を使わない）。空の音声も書く（libvorbis と同じく短いブロックの 1 パケット）。
- **並列と速さ**：ブロックの計画（envelope。直列）→ 区間（2²¹ 標本ぶんのブロック）ごとに、aoTuV の窓の状態（直列）→ 窓・MDCT・FFT（`par_blocks`）→ ampmax・M5 の lowcomp・M3 の lastmdct（直列）→ 心理モデル・floor・residue・パケット（`par_blocks`。M3 の tempmdct を前から引き継ぐ続いた衝撃のブロックは 1 つの仕事の中で順に）。結果はスレッド数・区間の大きさによらない（照合とテストで確かめる）。中止は、PCM の確保の前、入力の写しの 2¹⁷ フレームごと、前の外挿（仕事ごとと 2¹⁷ 標本ごと）、envelope の探索の 2,048 歩ごと、計画 32 個ごと、ブロックの解析のブロックごと、シリアル番号のダイジェストの前後と 16,384 標本ごと、Ogg の多重化の 512 パケットごとに確かめる（48 kHz・ステレオで、最初から頼んだ中止は 1 ms 未満で戻り、確かめの間隔の最大は PCM の確保で 30 分なら約 35 ms、3 時間なら約 0.2 秒）。3 分の 44.1 kHz ステレオの q5 で 0.27〜0.30 秒、1 スレッドで 1.45〜1.56 秒（`vorbis_bench_three_minutes_stereo`、16 コア。測るたびの揺れ）。26 kHz 以上で衝撃の多い入力（クリックの列など）は、続いた衝撃のブロックが 1 つの仕事になるので段 3 がほぼ直列になる（10 分のステレオで約 9 秒。負荷のある機械で測った）。メモリは、書き出しのあいだ入力全体の f32 の写し（C の `vorbis_analysis_buffer`。値と同じ大きさ）を持ち、ピークは値の約 2.1〜2.8 倍（44.1 kHz ステレオ 3 分で値 64 MB に対して 168 MB）。段 10 のメモリの予算（§12.10）で、エンコーダごとの倍率として扱う（§9.9）。
- **流して書く**（M13 段 3。`codec/vorbis/stream.rs`。ADR-175）：生産者を後ろ向きに 1 回（窓を後ろから流し、Vorbis の並びにして直した標本を窓の中も後ろから `block::PreLpc` に足す。前の外挿の自己相関で、ずれごとに一度に渡す形の `preextrapolate_aut` と同じ順に f64 で足すのでビット単位で同じ。同じ回で生産者のダイジェストが全体を覆い、シリアル番号を作る）、前向きに 1 回流す（`vorbis_analysis_buffer` → 書く → `vorbis_analysis_wrote_streaming`（前の外挿を呼ばない）。頭の 16 標本がそろったら全体の自己相関で `preextrapolate_apply`、計画を積めるだけ積み、`segment_blocks` 個ごとに `BlockAnalyzer`（`analyze_blocks` の区間をまたぐ状態を出したもの。一度に渡す形も回す）でパケットにして `StreamMux`（`page_plan` の決まりを最大 3 パケットの先読みで当てる）へ。読み終えた pcm（`pcm_origin` より前）と envelope の印を落とす。終わりに `wrote(0)`：末尾の外挿は一度に渡す形と同じく入力の頭からの位置（`pcm_base + eofflag`）で数える）。一度に渡す形のバイト列と同じことを、レート・チャンネル・品質・長さ・窓の切り方・区間の大きさを変えて照らし（`stream_tests::streamed_equals_one_shot`）、照合の C ともビット一致する（`oracle_streamed_matches_c`。10 分の一致は `#[ignore]`）。作業領域は 32 MiB ＋ 窓 2 つ ＋ 8 MiB で長さによらない（60 分の 48 kHz ステレオ q5 の保存は release で約 24 秒）。
- **品質と互換**（数字は ADR-149）：同じ q で、素の aoTuV b6.03（vorbis_rs）とビットレート・NMR が中央値でほぼ同じ（違いは入力の渡し方と前増幅の分だけ）。kura の出力 1,200 本（1・2・3・6・8 チャンネル × 8・22.05・44.1・48・96・192 kHz × q −1・3・5・10 × 長さ 0〜数秒）を symphonia・lewton・ffmpeg・libvorbis（sox）で読み、長さはすべて元とちょうど同じ。検証では、端の長さ 405 本（1〜8 チャンネル・8〜192 kHz）と約 33 万本の掃引も、symphonia と lewton の `OggStreamReader` で長さが元どおりだった（上の lewton の例外を除く）。チャンネルの並びは 1〜8 チャンネルで symphonia・ffmpeg（WAV の並びで出す）と lewton・sox（Vorbis の並びで出す）が期待どおり。品質の記録の道具は `kura-devtools vorbis-quality`（合成の音と手元の音で、ビットレート・帯域・NMR・LSD・長さを測る。ViSQOL・Zimtohrli は作業の環境だけで使い、リポジトリには入れない）。
- **symphonia の Vorbis の修正**：symphonia-codec-vorbis 0.6.1 は residue 0/1 を 2 チャンネル以上で読むとき、チャンネルの分類を次のチャンネルの範囲まで書いてしまい、1 チャンネルあたりの partition の数が分類の codebook の次元の倍数でない uncoupled の 3〜8 チャンネル（aoTuV b6.03 の q5、Xiph 1.3.7 の q3 など。品質（テンプレート）で起きたり起きなかったりする）を誤って読む。1 行を直した写しを `third_party/symphonia-codec-vorbis/`（MPL-2.0 のまま公開。`KURA.md` に変更・理由・確かめたこと）に置き、ワークスペース（と `fuzz/`）の `[patch.crates-io]` で使う。読む値が変わったので識別子を `ogg-vorbis-symphonia-dec/2` にした（公開前で、再現を約束しないデコーダの作り直しはアンカーから読むので、旧版の `/1` は残さない）。上流で直った版が出たら写しをやめる。 段 9 で、さらに超越関数を libm に差し替えて値を再現できるようにし、識別子を `ogg-vorbis-symphonia-dec/3` に上げた（§9.8）。M16 段 10 で写しごと外した（上流への報告の案文は、コミット 5bddc59 の `third_party/symphonia-codec-vorbis/KURA.md`。ADR-227）。
- **dev 依存**：lewton `=0.10.2`（読み直しの照合だけ。E28（`tests/ogg_vorbis.rs`）と `codec::vorbis::encoder` の照合のテスト。aoTuV で作った 3・5 チャンネルのフィクスチャは、lewton の出力を保存した参照と照らす（`tests/fixtures.rs`））。
- **Godot**：Godot 4 は libvorbis で読む。LOOPSTART・LOOPLENGTH は読まず、ループは取り込みの設定の `loop`・`loop_offset`（秒）で決め、ファイルの終わりからループする。つなぎ目なしにループさせるには、ループの終わりで切ったファイルに `loop_offset` を `(LOOPSTART + 0.5) / rate` 秒にする（Godot は秒を標本に切り捨てで直すため。Godot の再生を写したシミュレーションで確かめた）。M15 の持ち出しで使う。ユーザーが Godot 4.7.2 で確かめた結果：44.1 kHz ステレオの BGM（q0・q5・q10）と 48 kHz モノラルの効果音（0.3 秒・300 フレーム）は取り込め、再生でき、`loop_offset` を (LOOPSTART + 0.5) / rate 秒にしたループもつなぎ目に問題がなかった。長さ 0 の音声だけは、エラーを出さずに取り込めなかった（kura は libvorbis と同じく長さ 0 も書く。Godot 向けの持ち出しでどう扱うかは M15 で決める）。

### 9.8 段 9 の macOS と外部ツールの約束

詳しい約束は `crates/kura-engine/src/codec/{platform,caps,anchor,recorded}.rs`、`crates/kura-mac/src/codec/`・`swift/Sources/KuraMac/Codec/`・`swift/Sources/KuraMacC/include/kura_mac_ffi.h`、`crates/kura-core/src/codec_ext/ffmpeg/` の冒頭に書き、ここは要点だけ（ADR-153）。

- **段の組み立て**：固定の段 → Platform（kura-mac が `add_decoder`・`add_encoder` で足す。AAC の書き手は能力（AAC-LC のエンコーダと選べるビットレートの表）があるときだけ）→ External（kura-core の ffmpeg の段。見つからなければ足さない）。既定でない書き手は `CodecSet::encode_bytes_with(識別子, …)`（能力の表の `WriteCap.codec` をそのまま渡す。`encode_bytes` と同じ確認を通り、その識別子がその形を書けなければ次へ回さず `Unsupported`）で選ぶ。アプリの組は `kura_mac::full_codec_set(opts, 一時ファイルの置き場)`。固定の段でないのに `reproducible()` が真のコーデックは足せない（`Internal`）。
- **trait に足したもの**：`Decoder::env`・`Encoder::env`（`CodecEnv { tool, version, components }`：OS の版と build・ImageIO・AudioToolbox、ffmpeg と libav* の版・LAME の版・使ったデコーダ・指紋など）、`Encoder::reproducible`（既定は固定の段だけ）、`Decoder::shape_file`・`decode_file`（ファイルのパスで読む口。既定は開いて読み口に渡す。ffmpeg が上書きする）、`Decoder::shape_monitored`・`shape_file_monitored`（中止を見ながら形を返す。`CodecSet` が値を読む前に呼ぶ。既定は `shape`・`shape_file`。形を決めるのに 1 回デコードして数える ffmpeg が上書きし、写し・ffprobe・枠の待ち・数えるデコードのどこでも中止が効く）、`Encoder::writes_format`。`DecodeStamp`・`EncodedStamp` に `env` を、`EncodedStamp` に `reproducible`（R2。真なら書かない）を足した（ないとき・真のときは書かないので、段 8 までの記録とゴールデンは変わらない）。`DecodeStamp`・`EncodedStamp` は保存のために読み直せる（知らない項目は断る。`EncodedStamp` は `reproducible` がなければ真、`env` がなければ空として読む。固定の段の JSON は段 8 と同じ）。third_party の 4 つの写しは `KURA_PATCHED` を持ち、kura-engine が参照するので、`[patch.crates-io]` が外れて上流のクレートが組まれると組み立てが失敗する。
- **Platform の受け口（kura-engine の `codec::platform`。OS を知らない）**：画像（`ImageBackend`：開く → 形（大きさ・画素の形式・アルファがストレートかプレマルチプライドか・向き・フレーム数・ICC・HDR か）→ 帯ごとに Rust の領域へ書く）、音声（開く → 形（レート・チャンネル・長さ）→ チャンクごとに planar f32 へ書く）、AAC の書き出しの backend。adapter が `Decoder`・`Encoder` を実装し、上限で確保の前に断る・帯とチャンクの合間で中止・アルファのストレートへの戻し（8 ビットは ⌊(2·c·255 + a)/(2a)⌋。vImage と 8 ビットの全 65,536 組で一致）・EXIF の向き（kura の `orient`）・形と中身の照合を Rust の整数の式で行う。状態の番号は 0〜6（OK・Unsupported・Failed・Canceled・Invalid・Mismatch・Limit。Swift と同じ値）。Linux でも偽の backend でこの adapter を試す。
- **FFI**（ADR-37 の改訂）：C の型と不透明なハンドルだけで、2 段の呼び出し（Swift が開いて形を返す → Rust が上限を確かめて `try_reserve_exact` で確保 → Swift がそこへ書く）。Swift は Rust の領域を呼び出しのあいだだけ使い、保持しない（例外：音声の読み取りの入力のバイト列は、Swift がハンドルの寿命のあいだ読み、Rust は close まで落とさない）。エラーは状態の番号と、Rust が渡す 512 バイトの文言のバッファ。中止は Rust が帯の合間で `Monitor` を見て、Swift の中のループには C のコールバックを渡す。ABI の版（1）と構造体の大きさを起動時に照らす。`kura_mac_ffi.h` が全 18 関数のプロトタイプまで含めて正本で、Swift の `@_cdecl` の型は `FfiCheck.swift` がコンパイル時に、Rust の `extern "C"` の宣言・構造体・番号は `abi.rs` のテストがヘッダの文字列と照らす。Platform のコーデックの unsafe は kura-mac の `bridge.rs` だけ（kura-engine は `forbid` のまま。kura-mac のサムネイル・Finder・撮影の FFI は段 9 より前からのもの）。Swift の側は `!`・`try!`・`as!`・あふれる演算・確かめない変換を使わない。Swift の trap・Apple のライブラリの中のクラッシュは受け止められず、アプリごと落ちる（同じプロセスで動かすのはユーザーの決定。サムネイルと同じ）。ImageIO・VideoToolbox の中で展開が戻らないこともある（壊れた HEIC。Apple 側の不具合で sips も止まる）ので、展開は専用のスレッドで行い、時間切れ（20 秒 ＋ 0.25 秒 × ⌈画素 / 10⁶⌉。上限の 2²⁸ 画素で 87.25 秒）を過ぎたら、スレッドとハンドルを見捨てて `Decode` を返す。待つあいだも 20 ms ごとに中止を確かめ、頼まれたら見捨てて `Canceled`。見捨てたハンドルは閉じない（戻ればスレッドの中で閉じる）。戻っていないスレッドが 4 本に達したら、Platform の画像の段を `Unsupported` にする（呼ぶ前に確かめるだけなので、同時に呼ぶと超えることがある）。サムネイルの経路（`kura_image_thumbnails`）は今も止まりうる（取り込みの段で扱う）。
- **ImageIO**（`imageio-dec/1`）：HEIC・HEIF・AVIF（`public.heics`・`public.avis` のシーケンスはフレームの列、ほかは主画像 1 枚）、TIFF・BMP、固定の段が断った CMYK の JPEG・ZIP の PSD。全体を 1 回だけ展開し（HEIC は帯ごとに切り抜いて読むと値が変わる）、展開できたかは取り出したデータが NULL でないことで確かめる（ImageIO は切れた・壊れた入力でも成功を返し、16 ビットの PSD は展開できないまま成功を返す）。色空間はそのまま、ImageIO の色空間の ICC を運ぶ（CMYK・Lab だけ sRGB に変換して sRGB の ICC）。浮動小数・HDR は `Unsupported`。EXIF は運ばない（ImageIO に生の EXIF を返す口がない。HEIF の Exif 項目を読むのは後の段）。形（`shape`）は開くだけで展開しない（`CGImageSourceCreateImageAtIndex` の `CGImage` の属性。画素の形式のアルファは `alphaInfo` から）ので、kura-core の解析はこれを HEIC・HEIF の見出しとして使い、アルファを持つものだけを読む（M11 の決定 15。12MP の HEIC で 1 件 0.6 ms ほど。入力は全体を読むが、うち 0.15 ms）。静止画の PNG を ImageIO で読んだ値は png クレートと画素でビット一致する（リポジトリのテストで 81 例：生成した 9 形式 × 4 つの大きさの 36 例と ICC・向きの 1 例、コーパスの 44 例（1/2/4 ビット・グレーと RGB と 16 ビットの tRNS・tRNS なしのパレット・インターレース・gAMA・cHRM・sRGB・sBIT・壊れた ICC・P3 の ICC）。有効な ICC は同じバイト列）。パレットの BMP・TIFF の 5 例は、パレットから作った値と照らす。16 ビットのプレマルチプライドは、vImage の戻しが kura の式と 1 違う組が、すべての (c, a)（0 ≤ c ≤ a ≤ 65535・a ≥ 1、約 21.5 億）のうち 7,357（約 29 万に 1。a ≥ 28,549 にだけ出る）あるので、戻しは Rust の式で行う（8 ビットは全組で同じ）。メモリは値の約 3 倍を見込む。
- **AudioToolbox の読み取り**（`audiotoolbox-dec/1`）：メモリから `AudioFileOpenWithCallbacks` と `ExtAudioFile` で f32 に。m4a・aac は `aac `・`aach`・`aacp`、ogg・opus は `opus`、wav・aiff は PCM と ima4・ulaw・alaw・MS ADPCM・IMA（DVI）ADPCM。priming を切った長さ。3 チャンネル以上は配置が kura の並び（WAV の既定のマスク）と同じときだけ読む。AudioToolbox の Ogg Vorbis は先頭を 128 フレーム余分に切るので使わない。HE-AAC は同じ Mac でも実行ごとに値が揺れる（最大 4.8×10⁻⁷）ので、アンカーが前提。docs の以前の「AVFoundation」は、AVAssetReader が HE-AAC の長さを揺らしたので AudioToolbox にした。
- **AAC の書き出し**（`aac-audiotoolbox-enc/1`）：`ExtAudioFile` で m4a をメモリに。LC だけ、1〜6 チャンネル（7・8 は AAC の配置と kura の並びが合わないので書かない）、8〜48 kHz、既定 256 kbps（CBR・ABR・VBR を選べる）。`ClientChannelLayout` を必ず指定する（しないと 5.1 の後ろの右が LFE に入って消える）。iTunSMPB（priming 2,112）を書き、1・2 チャンネルは段 6 の読み取り（固定の段）でちょうどの長さとずれ 0 に戻る（3〜6 チャンネルは固定の段が読まないので、AudioToolbox の読み取りでちょうどの長さに戻ることを確かめる）。Apple が書く時刻は 0 に書き換える。同じプロセスなら同じバイト列だが、約束しない（R2 は偽）。
- **流して書く**（M13 段 3）：AAC は窓を 4,096 フレームずつ（値を書くときと同じ区切り。窓の切り方によらない）直して backend に渡し、出力は今どおり backend のメモリ（`aac_max_output` まで。Swift は open で上限まで確保する。kura-mac の口は変えない）。AudioToolbox は呼び出しの道によって最後のパケットのバイト列が変わることがある（同じ道なら同じ。R2 は約束しない）。MP3（ffmpeg）は `run_binary` の `feed`（呼び手のスレッド）の中で生産者を流し、直してインターリーブした f32 を標準入力へ書く。出力は今どおり一時ファイルから写す。生産者の誤りは ffmpeg の失敗に見せずに返す。
- **ffmpeg の段**（kura-core。External。アンカー）：読み取りは前の段が断った音声だけ（`opus-ffmpeg-dec/1`・`ogg-ffmpeg-dec/1`（Opus・FLAC・Speex）・`wav-ffmpeg-dec/1`・`aiff-ffmpeg-dec/1`（圧縮の WAV・AIFF）・`m4a-ffmpeg-dec/1`・`aac-ffmpeg-dec/1`・`mp3-ffmpeg-dec/1`（layer 1・2））。入力は `file:<絶対パス>` で渡し（mp4 の moov が後ろにあるものを読むため）、分離器とデコーダを強制して `-format_whitelist`・`-codec_whitelist` で同じ名前だけを許し、`-protocol_whitelist` は、読み取りは入力 `file`・出力 `pipe`、MP3 の書き出しは入力 `pipe`（標準入力の f32le）・出力 `file`（一時ファイル）。読み取りの出力は `pcm_f32le` の WAV を標準出力へ。標準エラーの `[error]` 以上の行は失敗にする（ffmpeg は壊れた Ogg でも終了コード 0 で短く出す）。ffprobe で形を確かめてから 1 回デコードして数え、形は `Exact`。Opus は libopus を優先する。MP3 の書き出し（`mp3-ffmpeg-enc/1`）は一時ファイルに書く（パイプでは Xing・LAME のフレームが書かれず gapless の長さが失われる）。FFmpeg 9.1 の `mp3enc.c` は MPEG-2・MPEG-2.5（32 kHz 未満、1 フレーム 576 標本）で複数パケットにまたがる `AV_PKT_DATA_SKIP_SAMPLES` の 2 パケット目以降を落とし、`enc_delay` を本来の `576` でなく `47`（529 標本不足）と書く不具合がある（上流 `c31a781412` で導入、`master` の `b0b86104e1` で修正済み、`release/9.1` 未反映）ため、一時ファイルから写す際に先頭フレーム（MPEG-2/2.5 Layer III・CRC なし・`flags == 0x0F`・`Lavf`・`delay == 47`・`padding >= 529`・`tag_frames × 576 − 47 − padding == 入力長 + 529`）が一致するときだけ `enc_delay` を `+529` 補い、LAME Info Tag 仕様・FFmpeg `mp3dec.c` 準拠で先頭フレーム内の `tag_crc` 直前までの CRC-16/ANSI-LE を再計算して直す（正常な ffmpeg の出力には触れない）。既定は CBR 192 kbps（その版で選べなければ 192 以下の最大：MPEG-2 は 160、MPEG-2.5 は 64）、VBR は品質 0〜9（既定 2）、ID3 は書かない（ユーザーの決定）、1・2 チャンネル。`-ar`・`-ch_layout` を明示し（ないと黙って変換される）、標本は NaN → 0・±∞ → ±1・±1 に切り詰めてから渡す（LAME は NaN で abort する）。検出（コーデックの組を作るときに 1 回。実行ファイルの大きさ・更新日時が変わったら次の読み書きの前に検出し直す）は ffmpeg・ffprobe それぞれの最初の問い合わせ（`-version`）を 30 秒、残りの問い合わせを 5 秒で打ち切る（macOS が新しく入れた・上げた実行ファイルの初回の起動を検査する待ちを最初の問い合わせで吸収する。利用者の決定。ADR-242）。答えなければ ffmpeg の段を足さない。検出し直しで答えなければ、段は残したままその読み書きを `CodecMissing` にし、次の読み書きでまた検出し直す。起動は環境変数を消し（`PATH=/usr/bin:/bin`・`LC_ALL=C` だけ）、新しいプロセスグループで（`tools::run_binary`）、見張りが中止・無出力・時間切れ・出力の上限でグループに TERM、2 秒後に KILL（1 回だけ。回収したあとに pgid が使い回されても、ほかのプロセスに送らないように。`kill` を起動できなかったときだけ、次の刻みで送り直す）する。標準出力の読み手が受け手に渡すのを待っている間と受け手が区切りを処理している間は無出力に数えない（受け手の遅さは道具の無出力ではない）。子が終わったあとも中止・時間切れを見続け、グループの外に出た子孫がパイプを持って残るときは、止めたあとならすぐ（その理由のエラー）、止めていなければ子が終わってから 2 秒で KILL、さらに 2 秒で（`Stopped::Lingering`）、パイプを読むスレッドを見捨てて戻る。パイプに触るのは見捨てられるスレッドだけ。一時ファイル（入力の写し・MP3 の出力）は作業フォルダに、プロセスで 1 つの通し番号の名前で、ないことを確かめて作る（`create_new`。同じ作業フォルダの組が 2 つあっても、ほかのプロセスの残りがあっても、切り詰めたり消したりしない）。引数は `crates/kura-core/goldens-ffmpeg-args/`（追記だけ）に凍結し、引数を変えたら版を上げる（External のバイト列と値は凍結しない）。実物のテストは ffmpeg があるときだけ回る（`KURA_FFMPEG_DIR`・`KURA_FFMPEG_REQUIRED=1`。CI の macOS の job は Homebrew の ffmpeg を入れて必ず回し、Linux の job は回さない）。ffmpeg は同じ名前のコメントを `;` でつなぎ、MP2・ADPCM の長さは ffmpeg が出したままになる（固定の段と扱いが違う）。
- **symphonia の Vorbis・AAC を再現できるように**（ユーザーの決定。ADR-153）：symphonia-core（IMDCT・FFT の表）・symphonia-codec-aac（窓・TNS・逆量子化とスケールファクターの表・pulse）・symphonia-codec-vorbis（窓・floor 0・`float32_unpack`）の写しを `third_party/` に置いて std の超越関数を `libm =0.2.16` に差し替え（f32 の関数は f64 にして libm の f64 の関数で求めて f32 に丸める）、symphonia-codec-vorbis と symphonia-format-ogg の `lookup1_values` を libvorbis と同じく整数で求めるようにした。識別子は `ogg-vorbis-symphonia-dec/3`・`m4a-aac-symphonia-dec/2`・`aac-adts-symphonia-dec/2`（公開前なので旧版は残さない）、`reproducible()` は真、デコーダのゴールデンに値を凍結した。aarch64 と x86_64 でビット単位で同じ値（壊れた入力で NaN が出るときも、NaN を 1 つのビット列にそろえる）。AAC の pulse と Vorbis の floor 0 の差し替えは、値のゴールデンで照らしていない（そのフィクスチャがない。ソースの走査だけが守る）。自作の Ogg Vorbis のコーデックのゴールデンの読み直しの行（`/2` で値を持たない 35 行）は書き換えず、`/3` で形だけを照らし、`/3` で読み直した値は新しい名前の行（`<名前>-dec3`）で凍結した。floor 0 の Vorbis は実ファイルで照らしていない。M16 で Vorbis・AAC の読み取りを自作に替え、段 10 でこの写しと `/3`・`/2` を外した（`RETIRED_DECODERS`。ADR-227）。
- **テスト**：kura-mac（手元の /verify と、手で起こす全部の CI の macOS）で ImageIO と png のビット一致、AAC を段 6 の読み取りで読み直してちょうどの長さ・ずれ 0、3〜6 チャンネルの並び（段の順に任せても、形も読みも AudioToolbox が答える）、壊れた入力・上限が展開の前に効く・中止・8 スレッドの同時の呼び出し・ABI の照合。kura-engine で偽の backend の adapter、能力の表、E29（`tests/e29.rs`）とアンカー（`tests/anchor.rs`。実際の SVG・Vorbis・AAC の値とランダムな 200 値の往復、凍結した版 1 のアンカー、崩したアンカー、上限）、アンカーのコーデックのゴールデン（`anchor-kura-dec@1.jsonl`）。kura-core で ffmpeg の引数のゴールデンと、ffmpeg があるときの実物のテスト。ファズの対象 `decode_anchor`。
- **アンカーのゴールデン**：`anchor-kura-dec@1.jsonl` はその場の書き手で書いて読むので、値の作り方を守るだけ。決まったバイト列から読めることは、凍結したアンカー `fixtures/anchor-v1-*`（17 本：9 つの画素の形式・パレット・ICC と EXIF のある・ない・シート・16 ビットと 8 ビットのフレームの列・ステレオとモノラルと 6 チャンネルの WAV）が守る。kura-mac のフィクスチャ（`crates/kura-mac/fixtures/`）も追記だけの検査の対象。
- **後の段に回したもの**：HEIF の EXIF、RAW、HDR、ゲインマップ・プレマルチプライドの HEIF のアルファ（ImageIO が黙って捨てる）、アンカーの保存への結線（M12）、RF64（4 GiB を超える WAV）、ffmpeg のタグの表をエンジンの表と共有すること、Opus の書き出し。

### 9.9 段 10 のコーデックの作業領域

メモリの予算（§12.10）の見積もりのため、`Decoder::work_bytes(format, shape)` と `Encoder::work_bytes(format, shape, opts)` を足した。読む・書く間に、値のほかに使う作業領域（バイト）を形から返す。値は変えない。書き出し先に渡すバイト列は含めない（`CodecSet::encode_bytes` の `Vec` は、見積もりが値の 1 倍まで別に数える）。既定は値の 1 倍（展開した行・平面や、行を詰めた写しを 1 つ持つとみなす。分からないものは多めに見積もる側に倒す）。`CodecSet::decode_work_bytes` は、読む途中で次の段へ回りうるので、その形式を読むデコーダの最大を返す（`encode_work_bytes` は選ぶエンコーダのもの）。ファイル全体をメモリに読んで持つデコーダのために、`Decoder::file_work_bytes(format, shape, len)`（呼び手がファイルの長さ `len` を知っているときの見積もり。既定は長さを見ない `work_bytes`）と `CodecSet::decode_file_work_bytes`（その最大）も足した。見積もり（§12.10）は、`EstimateSpec` に読む入力のファイルの長さ（`lens`。`EstimateSpec::input_len(入力, 長さ)` で決める）があればこちらを使う。

| 読み書き | 見積もり（値のほか） | 段 10 の実測（M4 Max・release。`/usr/bin/time -l` の peak memory footprint から入力・出力の値を引いた量） |
|---|---|---|
| 既定 | 値の 1 倍 | PNG の読み（値 3 MiB）：読む段の量（値を含む）が 7.2 MiB で、見積もり 6.0 MiB を値によらない分（約 1.2 MiB）だけ上回る |
| JPEG の読み | 値の 3 倍（プログレッシブは全成分の係数を持ったまま行に書く。ベースラインは形からは見分けられないので同じ） | 24MP：ベースライン 70 MiB（1.0 倍）・プログレッシブ 208 MiB（3.0 倍）。ベースラインは約 2 倍の見積もり過大 |
| ImageIO の読み | 値の 2 倍（全体を 1 回で展開し、行を値に写す。§9.8 の「値の約 3 倍（値を含む）」） | — |
| PNG の書き | 1 フレームの帯と 3 行 ＋ 圧縮器（窓・表・記号。high は 1 ブロックの候補）＋ チャンクに書くのを待つ圧縮したバイト（`png_write::work_bytes`。M16 段 7 から。値の大きさによらず、幅に比例する分と定まった分だけ。ICC を圧縮した写しなどのメタデータは形からわからないので数えない（前も同じ）） | 4096² の乱数の Rgba8：`fast` 2.6 MB・`balanced` 2.5 MB・`high` 4.6 MB（見積もりは 6.6・6.9・21 MB。前の png クレートは `balanced` 131 MiB（値の 2.0 倍）・`fast` 219 MiB（3.4 倍）） |
| JPEG の書き | 画素あたり「行の写し（Gray8 は 1・Rgb8 は 3・ほかは 4）＋ 2 × 成分」バイト。プログレッシブは ＋ 3 × 成分 | 24MP の写真らしい合成・q90：ベースライン 77 MiB（1.1 倍。見積もり 3 倍）・プログレッシブ 282 MiB（4.1 倍。見積もり 6 倍） |
| Ogg Vorbis の書き | 値の 1.8 倍 ＋ 8 MiB（入力全体の f32 の写しと区間ごとの作業。8 MiB は短い音声で比例の分を超えた量から置いた） | 3 分の 44.1 kHz ステレオ・q5：92 MiB（1.5 倍） |
| アンカーの書き・読み直し | 値の 1 倍（読み直した値。画像・フレームの列は帯ごと、音声は塊ごとに流して書く）。画像・フレームの列は `fast` の PNG の書きの作業領域（上の行。M16 段 7 から）と比べて大きいほう | — |
| aseprite の読み | ファイル全体（`file_work_bytes` は長さ。長さを渡さない `work_bytes` は値の大きさとみなす）＋ 持っておく展開したセル・タイルセット（値の大きさまで）＋ RGBA のキャンバス 5 枚（合成のキャンバス・展開中のセル 1 つ・タイルマップとタイルセット・別に合成するグループの入れ子 2 段）。展開したセルは、後のフレームのリンクが指すものだけを、それを描く最後のフレームまで持つ（リンクのないセルは 1 度しか描かない）。合計は値の大きさ（と `max_value_bytes`）まで持ち、超えた分は持たずに使うたびに展開し直す（値は同じ） | 3 スレッド。読む段（値を含む）の数え上げの確保のピーク／footprint と、長さを渡した見積もり（値 ＋ 作業領域）、MiB：512²・16 層・1 フレーム 16.7／18.5（21.7）、同・4 フレーム・リンクあり 23.8／26.1（27.7）、1024²・32 層・1 フレーム 125.9／129.7（145.9）、256²・20 層・50 フレーム 243.3／243.6（256.6） |

- 操作の作業領域（`Op::work_bytes`。§7.1）の実測（同じ測り方）：2048² の乱数を 256 色・誤差拡散に減色 381 MiB（見積もり 512 MiB）、Lanczos3 4096² → 2048²（16 スレッド）20 MiB（見積もり 17 MiB）、`audio.gain`（3 分ステレオ）32 MiB（見積もり 30 MiB）。Lanczos3 と gain で見積もりが実測を 2〜3 MiB 下回るのは、プールのスレッドの立ち上げなど、操作によらない分と見ている（推測）。
  - 塗りつぶし（`paint.actions`。§7.1）は、1px の市松を中央から 8 連結で塗る最悪の形で測った（3 スレッド。入力は予算の外 `Source::Held`。描く段の数え上げの確保のピーク／peak memory footprint から描かない子を引いた量と、見積もりのピーク、MiB）：4096² の Gray8 100.8／76.9（116.8）、4096² の Rgba8 100.8／125.1（164.8）、8192² の Gray8 400.9／315.5（464.9）。ふつうの形（4096² の Gray8 を 4 連結で塗る 64px の市松）は footprint 6.2 MiB で、見積もり（116.8 MiB）が大きく出る（待ち行列の上限を確保しても、触れる頁が少ない）。
- 予算の見積もりは、段をまたいで残る分（持ち越し）を足して、§12.10 の表の通しで実測の 1.09〜1.43 倍になった（形からは見分けられないベースラインの JPEG の行は 1.97 倍）。
- 流して書く作業領域（M13 段 3。`Encoder::stream_work_bytes`。生産者の窓とダイジェストは見積もりの側で足す）：WAV・AIFF は作業列（16,384 フレーム × チャンネル × 4）＋ 64 KiB、FLAC は窓 1 つの量子化した標本と書いたフレーム（窓 × チャンネル × 12）＋ MD5 の作業列 ＋ 1 MiB、Ogg Vorbis は 32 MiB ＋ 窓 2 つ ＋ 8 MiB、AAC は 2 × `aac_max_output` ＋ 渡す作業列 ＋ 1 MiB（`finish` のあと backend の出力と Rust の写しが同時にある。kura-mac の Swift は出力の配列を open で上限まで確保するので、倍々に伸ばす間の旧新の領域は残らない。M13 段 3 の検証の直し。出力をメモリに持たない形は段 7）、MP3 は渡す作業列 ＋ 写しの作業列 ＋ 1 MiB。どれも長さによらない（AAC を除く）。
- 残したこと：JPEG のプログレッシブの読みの上限の照らし（§9.5：値の 3 倍で断る）は、実測のピークが値を含めて 4 倍だった。断る入力が変わるので段 10 では変えていない（版の扱いを含めて判断が要る）。
- 残したこと（aseprite）：値より大きいタイルセットと持ちきれないリンクのセルは、使うたびに展開し直すので時間がかかりうる（値は同じ。段 10 の確認で、値の 17 倍の 4 MiB のタイルセットを 3 層・60 フレームで使う作った形が 1 回 11 ms → 1.7 s。展開し直す分も 1 フレームの展開の上限 `max_value_bytes` に数える）。描く層を毎フレームたどる手間（層 × フレームの数）も残る（中止は効く）。長さを渡さないと、ファイルは値の大きさとみなす（縮まない画素の層が多いファイルでは足りない）。キャンバスより大きいセル・タイルセット、3 段より深い別に合成するグループの入れ子、ファイルの構造（セルの数に比例する）は見積もりの外。形を読む `shape()` もファイル全体を読むが、予算の確保の前なので予算の外。ファイル全体を読むほかのデコーダ（FLAC・MP3・AAC・ImageIO）は、まだ長さを使っていない（値からの倍率だけ）。

### 9.10 M11 の 3D モデル（glb）

3D の素材は値にしない（形式の表で `decodes_to` は空）。情報とサムネイルのために、自前の読み手と描画を `kura_engine::model` に置く（M11 の決定 9：SceneKit などの OS の描画に頼らない。OS 非依存・決定性の規則・ファズの仕組みに載せる）。

- **読み手**（`glb-kura-read/1`）：glb（glTF 2.0 のバイナリ）だけ。JSON の塊と、最初の BIN の塊。外部のファイル・data: の URI の buffer と画像・疎な accessor・点と線のプリミティブは読まずに飛ばす（`Scene::warnings`）。JSON は serde_json に渡す前に、生のバイト列で入れ子の深さ（64 段）・オブジェクトの数（`max_json_objects`。serde で作る構造体の数を抑える）・値の数（`max_json_values`。配列の要素とオブジェクトのメンバー。serde で作る並びの長さを抑える）を数えて断る。serde が組み立てる確保が JSON の大きさに比べて膨らまないように、拡張の名前の並びは 64 個まで（名前は頭の 128 バイト）、文字列（版・accessor の type・alphaMode は頭の 16 バイト、generator は 256 バイト）は頭だけ、uri・mimeType は文字列があったという印だけ、属性は読み手が引くキー（POSITION・NORMAL・COLOR_0・TEXCOORD_n）だけ、材質とプリミティブの extensions は読み手が見る名前（unlit・Draco・meshopt）があるかだけ、accessor の min・max は頭の 16 個だけを持つ（受け付ける型・同じキーは後ろが勝つ・比べる結果は前の型と同じ。M11 の検証 S3：配列の要素と文字列に上限がなく、32 MiB の JSON の `extensionsUsed` に 1 字の名前を並べると 650 MiB、空の名前で 632 MiB（数える確保器で 393〜686 MiB）を、予算を確保する前に確保していた）。組み立てる確保の見積もり `ModelInfo::json_heap`（オブジェクトの数 × 3 × いちばん大きい構造体 ＋ 1 KiB、値の数 × 24 バイト、JSON の長さの和。情報としては書き出さない）を `estimate_load_bytes` に足す。ノードの木は再帰せずにたどり、積むときに印を付けて同じノードを 2 度積まない（輪・共有の子・範囲の外の番号を断つ）。accessor は成分の型・正規化（KHR_mesh_quantization）・間隔・範囲を確かめてから、`try_reserve_exact` で確保して読む。
- **情報**（`read_info`。インスペクタの素材の欄）：JSON の塊だけから数える。頂点・三角形（既定のシーンのノードの実体ごと）・範囲（POSITION の min・max の 8 つの角をノードの変換で写した和）・メッシュ・材質・テクスチャ・画像・アニメ・スキン・ノードの数・作った道具・使う／必須の拡張・描けない理由（`unsupported`：必須の Draco・meshopt・basisu など知らない拡張の名前と `skin`）。描くのに支障のない必須の拡張は KHR_mesh_quantization・KHR_texture_transform・KHR_materials_unlit・EXT_texture_webp・KHR_lights_punctual・KHR_materials_variants と `KHR_materials_` で始まる見た目の拡張（基本色で描く）。
- **焼き込み**（`load_scene`）：ノードの変換（matrix か T·R·S。四元数は正規化）を頂点に掛け、法線は余因子の行列で写す（裏返す変換は行列式で向きを戻す）。三角形・帯（奇数番めの向きを戻す）・扇。範囲の外の索引を含む三角形は捨てる。材質は基本色（線形）・基本色のテクスチャ（埋め込みの PNG・JPEG・WebP を固定の段のデコーダで読み、16 ビットは丸めて 8 ビットに。長辺が `max_texture_dim` を超えるあいだ、アルファで重みを付けた 2×2 の平均で縮める）・サンプラー（最近傍・繰り返し・端で止める・鏡）・KHR_texture_transform・頂点の色・alphaMode（OPAQUE・MASK・BLEND）・両面・unlit・放射。
- **描画**（`render`、`model-kura-render/1`）：正射影のカメラ（3/4 の眺め：右へ 30 度・上へ 20 度。正面の眺めもある）で、描く三角形の範囲を長辺 `size`（余白は長辺の 1/32）に収める（もう一辺は縦横の比）。走査は左上の規則、深さは手前（大きい値）を残す z バッファ。陰影は Lambert（環境 0.35 ＋ 向きのある光 0.65。光は左上の手前から）で、裏から見える面は見る側へ向ける。片面の材質の裏の面は描かない。BLEND は不透明と MASK のあとに、奥から手前へ（重心の深さ、同じなら番号の順）重ね、深さは書かない。超標本化（1 辺 1〜4）の標本を乗算済みで平均し、ストレートに戻して sRGB の 8 ビットにする（sRGB と線形の表は `math::pow` で作る）。背景は透明。値は Rgba8 の画像。出力の 16 行の帯ごとに `par_blocks` で並べ、帯の中は三角形の番号の順に描くので、どの標本も帯の分け方・スレッドの数によらない。描く手間（三角形の囲む矩形の標本の数の和）は、描く前に標本の数の `max_overdraw`（64）倍で断る。
- **サムネイル**（`thumbnail`）：情報で描けるかを確かめ、焼き込み、3/4 の眺めで描く（長辺 512 以下は 3×3、それより大きければ 2×2 の超標本化）。描けないものは `Unsupported`（表示の側は種類のアイコン）。
- **上限**（`ModelLimits`、既定）：ファイル 512 MiB・JSON 32 MiB・JSON のオブジェクト 2¹⁷・JSON の値 2²¹（ノード 2¹⁶ に 1 つずつ行列と名前と子を付けても収まる）・ノード 2¹⁶・プリミティブの実体 2¹⁶（同じメッシュを指すノードが多いと積になるので、情報を数えるときも超えたら断る）・頂点と三角形 2²²（実体ごとに数える）・テクスチャ 32 枚・テクスチャ 1 枚の画素 2²⁴・持つテクスチャの長辺 1,024・出力の長辺 4,096・手間 64 倍。見積もりは `ModelInfo::estimate_load_bytes`（焼き込み。glb のバイト列は含めない）と `Scene::estimate_render`（`shared` と帯ごとの `per_task`）。
- **決定性**：超越関数は `crate::math`（3/4 の眺めの向き・テクスチャの回転・sRGB の表）、浮動小数の min・max は `math`、並列は `par_blocks` だけ。aarch64 と x86_64（Rosetta）で同じダイジェストになることを確かめた。
- **テスト**：`tests/model.rs`（最小の glb の情報と三角形の画素・ノードの変換・輪と範囲の外の番号・テクスチャの最近傍・MASK と BLEND・片面の裏・見本の決定性・描けない印・上限・中止・見積もり、ChaCha8 の 1 万件の壊れた入力：でたらめ・バイトの変異・JSON の数の変異）、ゴールデン `goldens-model/model-kura-render@1.jsonl`（見本 `model::sample_glbs` × 2 つの眺めの、描いた値のダイジェストと情報。追記だけ）、ファズの対象 `model_glb`（`testing::fuzz_model`。情報と焼き込みの食い違い、描いた画像の形も見る）。cargo-fuzz（release ＋デバッグの検査 ＋ ASan）で 15 分・約 285 万回、stable の変異で 90 秒・約 906 万回回し、何も見つかっていない。
- **JSON の確保**（M11 の検証 S3。数える確保器、release）：上限の値の数を超える形（32 MiB の JSON に名前・数・属性・extensions を並べたもの）は serde に渡す前に 5〜20 ms で断る。読めるもののうち確保の山がいちばん大きかったのは、空の材質 13 万個（JSON 0.4 MiB）の 25〜35 MiB と、ノード 6 万（行列・名前・子つき。JSON 4.7 MiB）の 34〜40 MiB で、どれも見積もり `json_heap` 以下（`tests/model_json_heap.rs`。数える確保器のテストのバイナリで、形ごとに山 ≤ 見積もり、山 ≤ 64 MiB）。直したあと stable の変異の `model_glb`（種に名前・属性・extensions・extras の glb を足した）を release で 60 秒・約 806 万回回し、何も見つかっていない。読む時間も値の数に比例させる（属性の `TEXCOORD_n` は n → accessor の `BTreeMap`。M11 の確かめ R2：S3 の直しで `Vec` にして受けるたびに線形に探したので、違う n を並べると 2 乗になり、値の上限の内側の約 140 万個（JSON 28 MiB）で 1 回 249 秒、サムネイルのジョブは plan と描画で 2 回読むので約 8 分止まっていた。今は 162 ms、32 万個で 35 ms。違う n を 6 MiB 並べた確保の山は 6.0 MiB で見積もりの内側。`gltf::tests::many_distinct_texcoords_read_in_linear_time`・`tests/model_json_heap.rs`）。
- **実測**（M4 Max・release）：Khronos の Duck（2,399 頂点・4,212 三角形・テクスチャ 1 枚）は焼き込み 1.7 ms・512×3 の描画 8 ms・1600×2 の描画 25 ms。合成の格子（100 万頂点・200 万三角形・法線つき）は焼き込み 25 ms・描画 50 ms（512×3）／53 ms（1600×2）、焼き込みと 1600×2 の描画のピークは 223 MiB（glb の 46 MiB を含む。場面は 54 MiB）。

### 9.11 音声の源（M13 段 1）

音声の値の中身を、読むときにチャンクごとに作る・読むもの（`audio::source`）。値のチャンク `Chunk::Source` が源を参照する（遅延の値。開くときに全体を読まない）。

- `AudioSource`（`rate`・`channels`・`frames`・`read_chunk(index)`（全チャンネル。同じ番号にはいつも同じ値）・`resident_bytes`（LRU の上限）・`stats`）。中身は不変（ライブラリの `files/<hash>`・一度だけ書く作業用のファイル・アンカー）なので、値の不変・等しさ・ダイジェストと両立する。読んだチャンクの写しは源の中の `ChunkLru`（上限はバイト、使った順の番号で追い出す）に置く。同じ番号を同時に読もうとしたら、先に読み始めたものを待って使う（二度読まない）。
- 読み方（M13 段 7。`audio::source::ReadMode`。値に効かない）：手・表示・PCM の読みは LRU に入れる（`Keep`。既定）。流して読む読み（エディタの裏の仕事の波形の段・計りの窓。kura-core が `read_through` で包む）は、LRU にあれば使い（使った順は変えない）、なければ読むが LRU（主の段）に入れず、上限の内の**流しの段**に置く（`Through`。読み通し）。全体を流しても見えている区間のチャンクを追い出さない（60 分で、裏の仕事のあとの最初の全体に効く手が区間を読み直していた。F15）。流しの段（`stream_tier_bytes`：min(上限 / 4, (`STREAM_CHUNKS` ＋ 2) × チャンネル × 256 KiB) を、区間 48 チャンク（`KEPT_VIEW_CHUNKS`）が上限に収まるなら主の段に収まる大きさで頭打ちにしたもの。チャンク 1 つも置けなければ持たない。源は `ChunkLru::for_source`、`ChunkLru::new` は持たない）は、窓の中の同じチャンクの読み（`render_chunks` はチャンネルを外側に（チャンネル, チャンク）を並列に描くので、チャンネルごと・隣のチャンクの核が同じ源のチャンクを読む）を 1 回にまとめる（読むだけで入れないと、ステレオで 2 倍読む）。主の段は上限 − 流しの段（64 MiB のステレオで 55 MiB。区間 48 チャンクは 24 MiB）。流しの段のチャンクを手が読めば、読まずに主の段へ移す。上限に音声の全体が収まる源（下の `lru_bytes` で全体の値に頭打ちになった短い音声）は段を分けない（`for_source`）：読み方によらずどのチャンクも主の段に入り、何も追い出さないので、全体に効く手も貸した入力の保存も 2 回目からは源を読まない（流しの段を取ると、全チャンクを順に読む手が主の段を流して毎手読み直していた。段 7 の検証の直し）。予算で数える上限（`resident_bytes`）は変わらない（流しの段はその内）。読み方は読むスレッドの印（`thread_local`）で、`determinism::par_blocks` が各ブロックへ引き継ぎ（入れ子も）、kura-core のプールの入口（`EngineRuntime` の `preview`・`bulk`）は `Keep` から始める（ワーカーが待つ間にほかの呼び手の仕事を拾っても、前の仕事の読み通しを持ち込まない）。統計の `streamed` は読み通しで読み、LRU の主の段に入れなかった数（`reads` の内。全体が収まる源は読み方によらず主の段に入れるので 0）。保存の流れ（`output_stream`）・手の中の流し解きは `Keep` のまま（保存のあとの最初の手も区間を読み直しうる。段 7 の申し送り）。
- 直接シークして読むもの：WAV・AIFF・アンカーの中の f32 WAV（`wav::open_source`・`aiff::open_source`・`anchor::open_source`、まとめて `CodecSet::open_audio_source`）。標本の変換は `decode` と同じ関数（`codec::pcm::PcmLayout::decode_frames`）を通るので、値は `decode` と同じ（E36）。エンジンはファイルを開かず、呼び手（kura-core）が開き方の閉包（`Opener`）を渡す。読めない形式は `None`、壊れたファイルは誤り。アンカーは開くときにヘッダを確かめ、値のダイジェストは保存の流れで照らす（開くときに全体を読まない）。
- それ以外（FLAC・ALAC・Vorbis・MP3・AAC・Platform・External）は、段 2 の流れのデコーダで作業用の f32 WAV に一度吐いて、それを直接読む（FLAC は STREAMINFO の MD5 を全体で照らすので途中から読めない。ほかは正確なシークを約束できない）。置き場所・寿命・ディスクの空きは kura-core が決める。
- 作業用の f32 WAV（M13 段 2）：`wav::F32WavWriter`（`DecodeSink`）がアンカーの中と同じ並び（2 チャンネル以下は形式 3、3 チャンネル以上は拡張形式で既定のマスク）で書き（`begin` で頭から書き直し、`end` で data と RIFF の大きさを直す。形の上限で 4 GiB を超えるものは書く前に `Limit`）、`anchor::seal_wav` が data のあとに `kura` チャンク（`anchor::write` と同じヘッダ）を足して封をする。封をしたファイルは、同じ値を `anchor::write` で書いたものとバイト単位で同じで（E42）、`anchor::open_source` で開けば遅延の値と記録した `DecodeStamp` が一度に得られる。照らすのは `anchor::verify_stream`（遅延の値を窓ごとに流して `PcmTreeDigest` で取る。値を丸ごと持たない）。置き場は kura-core の `edit::work_pcm::WorkPcmStore`（`staging/pcm/<元のハッシュ>-<鍵 16 桁>.wav`。`.part` に書いて封をしてから改名。DB に記録しない。参照の数で寿命を決め、一時停止した保存のものだけ 30 分残す。残すものの合計は min(8 GiB, 空き / 4)。書く前に空き（形の上限の標本 ＋ 16 MiB ＋ 1 GiB）を確かめて `CoreError::NoSpace`。ライブラリを閉じるときに全部消し、開くときの staging の掃除でも消える）。使い手（保存・エディタ・作り直し）は段 3・4。
- 遅延の入力の指紋：開くときに全体のダイジェストを取らない。記録した値のダイジェスト（アンカーのヘッダ・DB の記録）か、派生の指紋（`Fingerprint::derive("audio-source", 元の指紋, デコーダの識別子 ‖ 読み方)`）、作業用のファイルは書いたときに取った値のダイジェスト。約束：遅延の値の `Value::digest()` は、同じ元を `decode` した値の `value_digest` と同じ。
- メタデータ（ループ点・マーカー・元の形式）は開くときにヘッダから読む。予算：源の LRU の上限は `Value::chunks` の擬似のチャンク（源 1 つにつき 1 回）で数え、エディタが遅延の入力を `register_external` すると予算に入る（§12.10）。上限の勧めは max(64 MiB, max(並列の数 × 4, 64) チャンク × チャンネル × 256 KiB)（エディタと試聴の `/pcm` は、これを音声の全体の値と取り置きの 1/4 で頭打ちにする。下の「エディタの元の開き方」）。
- **エディタの元の開き方**（M13 段 4。kura-core の `edit::editor::audio::source`。ADR-176）：エディタは画像と音声を開く。音声の元は次の順で読む。
  1. **アンカーがある**：アンカーの f32 WAV を遅延の源で開く。見出しの記録（`OpenedSource::recorded`）の codec と値のダイジェストが DB のアンカーの記録と同じときだけ使い、入力の指紋はその記録の値のダイジェスト、元の読み取りのデコーダ（`/edit/{s}/input/pcm` の kura チャンク・`SourceInfo.audio.decoder`）は記録の codec（アンカーの読み手の名前ではない）。違う・開けなければ今の道（記録のデコーダで丸ごと読み直して照らす）に落ち、値が丸ごと読む上限を超えれば `TooLarge`（「この形式の長い音声は、まだエディタで開けません（約 N 分まで）」。長い Platform・External の音声でアンカーが使えないときだけの既知の限界）。遅延のアンカーの値を記録と照らすのは開くときではなく保存のとき（保存の照らしの回。§14）。
  2. **WAV・AIFF**：形を読む前に、その形式の最初の段が固定の段の WAV・AIFF のデコーダか（`opens_as_source`。`CodecSet::open_audio_source` と同じ判定）を確かめ、そうなら遅延の源で開く（ほかの形式の形はこの道では読まない）。読むのはその段の見出しだけ（`CodecSet::shape_path_first`。確保しない。見張りは `editor.cancel`、試聴の `/pcm` は `closing`）で、その段が `Unsupported` を返す変種（A-law・GSM・MP3 入りの WAV、圧縮の AIFF）は後ろの段へ回さず 3 の道に任せる（Platform はファイル全体を読み、ffmpeg は全体をデコードして数えるので、この道で読むと予算の外で中止も効かない。段 7 の検証の直し）。DB の事実の行（`media_facts` の decoder・value_digest。state が ok）のデコーダが開いたデコーダと同じで、文書の入力の読み方が既定なら、その値のダイジェストで記録（`DecodeStamp`。固定の段・再現する）を作る。そうでなければ記録はなく、指紋は派生（`Fingerprint::derive("audio-source", 元の中身, デコーダと読み方)`）。
  3. **それ以外**（FLAC・Ogg・MP3・AAC・Platform・External、遅延の源で開けない WAV・AIFF の変種）：段ごとに、その段で形を読む分を対話の枠で待たずに確保し直してから形を読み（`read_shape_staged`。形を読むのにファイル全体・埋め込みの画像を読む段があるので、予算の外で形を読まない）、値が境 min(64 MiB, 丸ごと読む上限)（`work_threshold`。丸ごと読む上限は min(取り置き/2, 512 MiB)。実機の予算では 64 MiB で、小さな予算で丸ごと読む上限と 64 MiB の間の長さを断らないよう頭打ちにする）以下なら丸ごと読み、超えれば作業用の f32 WAV（`WorkPcmStore::ensure`）に流して書いてから `anchor::open_source` で遅延の値にする。
     - 作る間の見積もりは、形を読めた段の `stage_stream_work_bytes` ＋ 窓 1 つ ＋ `PcmTreeDigest::work_bytes` ＋ 書き手の 1 MiB（形を読む分と比べて大きいほう）で、対話の枠で待たずに確保する（全体を超えれば `TooLarge`、空いていなければ `Busy`）。流すのはプレビューのプールの中。その段が流しを `Unsupported` で断れば、次の段で形を読み直して確保し直す（段 2 の解析のジョブと同じ）。全段が断れば最後に断った段の「元を読めません」。
     - 流しの道具がなければ `ToolMissing`、中止（閉じる・ほかを開く・ライブラリを閉じる）は `Canceled`（IPC の code は `Conflict`。書きかけの .part は消える）。開く途中に閉じるときはセッションがまだ分からないので、フロントが `edit_cancel_open`（`editor::cancel_open`。アイテムで指す。§12.12 の「閉じる」）で止める。置き場そのものの誤り（作る前の空きの確かめ・流しの途中の書き込みの ENOSPC は `CoreError::NoSpace`、ほかの書き込みの誤りは `CoreError::Io`）は「元を読めません」にしない。
     - 記録は封の記録（流れのダイジェスト）で、丸ごと読んだときと同じ値・記録・指紋（`samplesId` も同じ）。作業用のファイルの参照は入力の情報が持ち、閉じると落ちて、ほかに使い手（試聴の `/pcm`・保存）がなければ消える。60 分の 48 kHz ステレオの FLAC で約 3 秒（作業用のファイル 1.3 GB。段 4 の手測り）。
     - 形を予算の外で読み直さない（M13 段 7。段 4C まで残していたこと）：境以下の短い音声（アンカーなし）は、段ごとに確保して読んだ形を丸ごと読む今の道（`editor::source::read`。`SourceCx::shape`）に渡し、もう 1 回は読まない（形の読みは、境の判定の段ごとの確保と、丸ごと読む段の確保の中の形の確かめだけ）。今の道が自分で形を読むとき（記録のデコーダで読み直す・アンカーのない画像）も、その段で形を読む分（`shape_work_bytes` ＋ 頭で数えた保持の量。`CodecSet::shape_path_staged` と同じ見積もり）を対話の枠で待たずに確保してから読む（空いていなければ形を読む前に `Busy`。画像のデコーダは形を読む分が 0 なので確保しない）。アンカーがあって遅延で使えない音声の丸ごと読む上限の確かめ（`TooLarge`）は、試す読み方の形（アンカーの見出し・記録のデコーダで確保して読んだ形）で行い、元の形を先に確保なしで読まない（段 4C までは `shape_path_monitored` で読んでいた）。アンカーの見出し（自前の f32 WAV の見出しだけ）は確保しない。値・読み取りの記録は変わらない（`work_tests` の `short_audio_reads_the_shape_only_inside_the_budget`・`anchored_audio_reads_the_shape_only_inside_the_budget`）。
  - 源の LRU の上限（`lru_bytes`）：max(64 MiB, max(プレビューのスレッドの数 × 4, 64) チャンク × チャンネル × 256 KiB) を、音声の全体の値（frames × ch × 4。チャンクに切り上げない。LRU は読んだチャンクの中身の大きさで数え、最後の半端なチャンクは短い。全体の値に頭打ちになった源は段を分けないので、全チャンクが入る）と取り置き（`default_reserved`）の 1/4 で頭打ちにする（スレッドの数 × チャンネル × 1 チャンクは下回らない。入力は `register_external` で LRU の上限を数えるので、短い音声・小さな予算で入力だけで予算が埋まらないように。実機の予算では 60 分でも 64〜256 MiB）。64 チャンクは主の段の区間 48 チャンクと流しの段の流れの窓 16 チャンクで、効くのは 5 チャンネルから（4 チャンネルまでの予算・`mem_smoke` の前提は変わらない。5 チャンネルは 64 → 80 MiB。段 7 の流しの段で 64 MiB の主の段が 48 MiB になり、前は収まっていた区間 60 MiB が収まらなくなっていた）。取り置きの 1/4 で頭打ちになって 64 チャンクに届かなくても、区間が上限に収まるなら主の段に収める（流しの段を削る）。遅延の入力は読む段の予算（`admit_read`）を通さない（丸ごと読む・作業用のファイルを作るときは確保する）。
  - 開くときに M11 の試聴の置き場（`EngineServices::pcm_cache`）を空にする（丸ごと読んだ値とその予算を返し、元を 2 回持たない）。置き場が持つ作業用のファイルは、エディタと同じ鍵（元の中身・形式・文書の入力の読み方）のものだけ開き終えるまで握って使い回し、違う元のものはその場で手放す（開く間にディスクを二重に使わない）。
  - 開いたファイルの handle を源に預けること（段 1 の案）はしていない：`OpenedSource` が源を返さず、`File::try_clone` の複製は読む位置を共有して並列の読みが壊れるため。源はチャンクを読むたびにファイルを開く（`path_opener`）ので、開いている間に GC でアンカーが消されると読めなくなりうる（段 7 で、`OpenedSource` に源を足すかを判断する）。
  - 試聴の `/pcm`（M11）も同じ道で読む（`asset::pcm`）：WAV・AIFF は源（予算は源の LRU の上限）、ほかは段ごとに形を読み、境以下は丸ごと、超えればエディタと同じ鍵の作業用のファイル（エディタが開いていれば同じファイルを使い回す）。応答は丸ごと読んだものとバイト列まで同じ。ディスクの空きが足りず作業用のファイルを作れなければ、丸ごと読む見積もりが丸ごと読む上限に収まり今すぐ確保できるときだけ丸ごと読みに落とし、落とせなければ 507（docs/architecture.md §4）。作り途中は、ライブラリを閉じる・切り替えるときに止まる（M13 段 7。ライブラリの開いている間だけ有効な中止の印 `EngineServices::closing` を見張りに渡す。書きかけの .part を消し、覚えずに 409。応えを捨てただけでは止めない。docs/architecture.md §4）。
- テスト：`tests/audio_chunks.rs`（作り方・長さ・NaN でダイジェストと等しさが変わらない、WAV・AIFF・アンカーの源の値が `decode` と同じ、LRU が上限を超えない、読み通しで計画の出力を全体に流しても主の段の中身と順が同じ・どのチャンクも 1 回だけ読む・標本は手の読みで流したものとビット単位で同じ：`read_through_streams_leave_the_kept_chunks_alone`）、`audio/source.rs` の `read_through_leaves_the_kept_chunks_alone`・`read_through_without_a_stream_tier_reads_every_time`・`stream_tier_is_a_quarter_up_to_a_window`・`a_source_that_fits_the_lru_keeps_every_chunk`、kura-core の `short_wav_reads_the_source_only_once`・`s24_lent_wav_of_many_chunks_is_not_read_again`・`view_chunks_fit_the_source_lru`、`determinism.rs` の `par_blocks_carry_the_read_mode`、ファズの対象 `audio_source`。合成の源 `testing::SyntheticSource`（チャンクを種と位置から作る）で 60 分・3 時間の 1 手を確かめる（E41）。

## 10. 描画の道具

```rust
pub struct PaintParams { pub actions: ActionList }  // 追記だけ。JSON では PaintAction の配列（段 9 までは Vec<PaintAction>）
pub enum PaintAction {
    Stroke { tool: Pen | Eraser, color: Option<PaintColor /* {"rgba":[..]} | {"index":n} */>, blend: Replace | Over,
             brush: Brush { shape: Square | Circle, size: 1..=255 }, pixel_perfect: bool, frame: u32,
             points: PointList /* 画素の整数座標。詰めた文字列で保存する */ },
    Fill   { at: IPoint, color: PaintColor, tolerance: u8, connectivity: Four | Eight, contiguous: bool, frame: u32 },
}
```

規則は `crates/kura-engine/src/paint/`（`stroke.rs`・`fill.rs`・`points.rs`）に凍結し、フロントの `src/lib/paint.ts` が同じ規則を実装する。

- **線**：点と点のあいだをブレゼンハム（両端を含む。向きは点の順）でつなぎ、区間の継ぎ目と続けて同じ点は 1 つにする。
- **ピクセルパーフェクト**：最後に残した点 p・いまの点 c・次の点 n が L 字（p と n が斜めに隣り合い、c がどちらとも縦か横で並ぶ）なら c を除く。最初と最後の点は除かない。
- **筆の形**：大きさ s の s×s のブロックを、左上が点から `⌊(s−1)/2⌋` だけ左上になるように置く。四角は全部、円はブロックの中の (i, j) のうち `(2i+1−s)² + (2j+1−s)² ≤ s² − s` のもの（3 は十字、4・5 は四隅を欠く）。
- **ストローク**：道の各点に筆の形を押した画素の和集合を求め、各画素に 1 回だけ色を置く。重なっても濃くならず、ストロークの中の順番に左右されない。
- **ペン**：置き換えは色をそのまま置く。重ねるは `imaging::composite::over` の整数の式（`div255` 相当の四捨五入）で 1 回だけ重ねる（アルファのない形式は、アルファ付きにして重ねてから戻す）。
- **消しゴム**：アルファを 0 にする（色はそのまま）。Indexed8 はパレットの透明な色（アルファ 0 の最初の色）の番号にし、なければ `Unsupported`。アルファのない形式では使えない。
- **塗りつぶし**：起点の色と各チャンネルの差がすべて許容差以下（16 ビットは 257 倍）の画素のうち、起点から 4 連結か 8 連結でたどれるもの（`contiguous` が偽なら画像全体の同じ色）。連結成分として定義するので、たどる順番に左右されない（E22）。Indexed8 は番号で比べ、許容差は 0。起点が画像の外なら何もしない。起点の座標は ±2^31 まで（読み込みで断る）で、トリムしたフレームの位置を引いてあふれる場合も「外」として扱う。実装は行を 64 ビットの語にそろえたビットの表で、同じ色の続き（区間）ごとに広げる（4096² の全面で 7 ms）。区間の待ち行列は、まだ塗れる画素がある範囲だけを積み、「画素 2 つに 1 要素 ＋ 行の数の 2 倍 ＋ 65,536」（`paint::fill::queue_cap`）までにする（市松模様の 8 連結を中央から塗ると山は画素の約 0.3。4×4 の周期の模様をすべて試した最悪。超えたら落ちずに `Limit`）。段 10 から、待ち行列は描く前に上限ちょうどを確保する（伸ばさない。作業領域の申告と同じ式。§7.1）。
- **色の引数**：Indexed8 は番号（置き換えだけ）、ほかは RGBA8。グレーの形式は灰色だけ、置き換えでアルファのない形式は不透明な色だけ。形式が分かる推論の段階で確かめる（パレットの番号の範囲は実行で確かめる）。
- **フレーム**：`frame` はフレームの番号（画像は 0）。座標はキャンバスの座標で、トリムしたフレームではフレームの外は描かない。
- **差分の適用**：引数が追記だけなので、前の出力に新しい動作だけを当てられる（`Op::apply_appended`）。全体を当て直した結果とビット単位で一致する（E21。`paint.actions` の例のすべての切れ目で確かめる）。段 10 から実行器（`render_cached` と、`render_area`・`render_view` の全体で描くノード）が使う（条件は §12.4）。
- **動作の列**（`paint::list::ActionList`。段 10）：動作を 1 つずつ `Arc` で持ち、64 個ずつの切れ目も `Arc` で持つ（最後の切れ目のほかは 64 個ちょうど）。追記した版は前の版の切れ目を共有するので、追記は O(足した分 ＋ 切れ目の数) で、前の動作（点の列）を写さない。前の版への追記かどうか（`appended_since`）は、共有している切れ目・動作を `Arc` の同一性で飛ばし、共有していないところだけ中身を比べる（追記で作った版どうしなら O(切れ目の数 ＋ 64)。別々に作った列は全部を比べ、答えは同じ）。JSON の書き方・読み方・誤りの文言は `Vec<PaintAction>` と同じ（文書の形は変わらない）。追記の読み込み（`parse_appended`）・推論（`infer_appended`）・変わった範囲（`param_change`）もこれで足した分だけになる（§15 の「点の多いペン」）。
- **スポイト**：操作ではない。描画結果の 1 画素を返す問い合わせ（`paint::sample(value, frame, x, y) -> Option<Sample { rgba, index, raw }>`。16 ビットは四捨五入で 8 ビット）で、履歴に入らない。縮小したプレビューからは拾わない（E23）。
- **描いている最中**：フロントが同じ規則で仮の画素を重ね描きし、確定したら Rust の描画結果に置き換える。両者を照らすテストベクタ（`crates/kura-engine/tests/vectors/paint/*.json`）を Rust と TS で共有する。
- **前の操作との関係**：描画より前の操作（切り抜きの位置など）をあとから変えても、描画の座標は描画のノードの入力の座標のまま動かない。エディタは「後ろの描画の位置はそのままです」と知らせる。
- **点の列の詰め方**：最初の点の x・y と、2 つ目からの差 dx・dy を zigzag の LEB128 にして base64url（`=` なし）にする。読むときは詰め直して同じ文字列になるものだけを受け付ける（書き方を 1 つにする）。
- **上限**：`paint.actions` のノード 1 つあたりの手間は `MAX_PAINT_WORK`（2³⁰）まで（推論で断る。超えた時点で数えるのをやめる）。手間は、ストロークが「道の点の数の上限 × 筆の画素の数 ＋ 画素の集合の大きさ（外接矩形と画像の重なり ÷ 64）＋ タイルの数」、塗りつぶしが「画像の画素の数」。1 本のストロークの中でも、筆を押した画素 65,536 個ごとに中止を確かめる。上限はノードごとなので、文書全体の手間はノードの数の上限（`max_nodes`）との積で抑えられる。文書の大きさは `doc::MAX_DOC_BYTES`（16 MiB）まで、入れ子の深さは `digest::MAX_DEPTH`（100 段。serde_json の読み込みの 128 段より浅い）まで。読むときは生のバイト列と保存の形（正規の JSON。移行と既定値を入れたあと）の両方で、保存するときは保存の形で確かめる。保存の形の大きさと深さは、書き出さずに数える（serde_json の直列化器に正規の数と文字の書き方を付けて、書いたバイト数を数える。並べ替えも写しも作らない）ので、読み込みと保存で同じ判定になり、読めた文書は必ず保存でき、保存できた文書は必ず読める。筆 1,000 本（各 50 点）の文書が約 0.3 MB なので、5 万本ほどまで入る（ADR-147）。
- **M23 の版上げ（`paint.actions` v1 → v2。§23）**：M23 では上記の `Stroke`（ドット絵ハード筆・ピクセルパーフェクト・`Indexed8` パレット対応）と `Fill` の規則および既存の `goldens/paint.actions/v1.jsonl`（8 行）を 1 ビットも変えずに `Op::migrate(1)` で引き継ぎつつ、`SoftStroke`（柔らかい筆・柔らかい消しゴム）・`Gradient`（線形・円形・角度＋ディザ）・`Retouch`（指先・コピースタンプ・修復・覆い焼き／焼き込み・スポンジ・ぼかし／シャープ）を追加する。詳細な凍結数式・共有テストベクタ・ストリーミング規則は §23 を正本とする。

## 11. 解析

段 8 で入れた（ADR-152）。詳しい定義は各解析のソースの冒頭（`crates/kura-engine/src/analysis/{image,audio}/*.rs`）に書き、ここは要点だけ。

### 11.1 trait と登録

```rust
pub trait Analysis: Send + Sync + 'static {
    const ID: &'static str;            // "image.alpha"（<種類>.<名前>。英小文字・数字・_）
    const VERSION: u16;                // 結果が変わる変更で上げる（1 から）
    const ACCEPTS: &'static [ValueKind];
    const NUMERIC: Numeric;            // 整数だけ（Exact。全ターゲットで同じ）か浮動小数（Float）か
    const INTERNAL: bool = false;      // 内部用（カタログ・DB に出さず、操作の申告だけに使う）
    type Params: OpParams;             // 既定値つきの引数（知らない項目・範囲の外は拒む）
    type Output: AnalysisOutput;       // 結果の正規の形（正規の JSON か、決めたバイナリ）
    fn run(p: &Self::Params, v: &Value, cx: &AnalyzeCx<'_>) -> Result<Self::Output, EngineError>;
    fn examples() -> Vec<AnalysisExample<Self::Params>>;   // 適合テストとゴールデンの種
    fn numeric_for(p: &Self::Params) -> Numeric;
    fn estimate(p: &Self::Params, input: &Shape) -> Estimate;  // 結果の大きさと手間の見積もり（上限で断る）
}
```

- 登録は `register_analyses!`（`current`・`legacy`・`dropped`）。画像は `analysis/image/mod.rs`、音声は `analysis/audio/mod.rs` の一覧に 1 行足す。解析を 1 つ足すのに触るのは、`analysis/<種類>/<名前>.rs`、一覧（`<種類>/mod.rs`）の `mod` と `current` の行、E26 の表（下）の 1 行、ゴールデン `goldens-analysis/<ID>/v1.jsonl`（`KURA_BLESS=1` で作る）だけ。
- `AnalyzeCx`：中止（`check`）・上限（`reserve`）・並列（`par_blocks`）。乱数は渡さない。決定性の規則（§8.2）は操作と同じ。
- **結果の正規の形**：正規の JSON（§4.4）。非有限の数は持たない（JSON に書けず、「無音」と「計れない」が同じ形になるため）。浮動小数の値は `Real`（有限なら数、NaN・±∞ は `"nan"`・`"inf"`・`"-inf"`）か、理由付きの列挙 `Reasoned<T, R>`（`{"kind":"value","v":…}` か `{"kind":"<理由>"}`）で持つ。波形の段だけは決めたバイナリ（`kura-peaks`）。
- **ダイジェスト**：`kura-analysis-v1` = BLAKE3（ID（長さ付き）‖ 版 u32 ‖ 正規の引数（長さ付き）‖ 形の種類 u8（JSON 0・バイナリ 1）‖ 結果（長さ付き））。ゴールデンは結果だけの `kura-analysis-out-v1` で照らす。
- **版の契約**：操作が申告する解析（下の 11.2）は操作と同じく凍結し、結果を変えるなら版を上げて旧版を `legacy` に残す（申告されている版を `dropped` にするとエンジンを作れない。`Engine::new` の `check_needs`）。表示だけの解析（どの操作も申告しない解析。今は申告されるのが `image.opaque_bounds`・`audio.loudness_gating` だけなので、ほかの 8 つ）は、版を上げたら旧版の実装を消して `dropped` に載せてよい（凍結したゴールデンのファイルは残し、照らさない）。操作が新しく申告するようになったら、その版から凍結する。実装も `dropped` もない版のゴールデンは失敗。
- **フレームの列**：フレームの外（覆われない部分）の扱いは解析ごとに決め、各ソースの冒頭と下の表に書く（alpha は透明として数え、colors は数えず、pixel_scale はフレームの中だけで比べ、opaque_bounds は外を透明とみなすが、アルファのない形式では union をキャンバス全体にする（frames は各フレームの矩形のまま））。
- **結果のキー**（M11 で決めた。ADR-158）：元のファイルの中身（台帳 `blobs` の行。値のダイジェストではない）× ID × 版 × 正規の引数。kura-core の表 `analysis_results` は `UNIQUE(blob_id, analysis)` で、版と正規の引数は列に持ち、計画の要求と照らす（docs/data-model.md §3・§4）。元の中身で引くので、同じ中身の結果（計画の要求の ID・版・正規の引数と、読み取りの記録 `kura.read`）がそろっていれば読まずに使える。M12 で中身が変わると別の台帳の行になり、自然に解き直しになる。
  - 読んだときの記録（デコーダの識別子・再現の約束・値のダイジェスト・環境）は、事実の行（`media_facts`）に残す。
  - 再現を約束しないデコーダ（Platform・External・resvg）の結果も「その環境で読んだ事実」として持ち、OS の更新では解き直さない。解き直すのは、形式ごとの段の順のデコーダの識別子が変わったとき（settings の `analysis.decoders`。今の組にないデコーダで読んだもの・並びが変わった形式で失敗していたもの・読まずに形式から書いたもの。解析のジョブが組を作ったときに比べる。固定の段のデコーダだけの指紋 `analysis.pinned` は起動のスレッドが `CodecSet::pinned()` から作って比べ、変わっていれば解析のジョブを積む（M16 段 5。固定の段の読み手を替えた更新のあと、取り込みも保存もしなくても読み直すため））と、計画の指紋（`analysis.plan`：計画・投影・ドット絵の規則・読み取りの記録の版と、種類ごとの ID・版・既定の引数、形式ごとの扱い（JPEG は形式から、HEIC・HEIF は見出しで決める。決定 15））が変わったときだけ。デコーダの識別子が変わって戻したものは、同じ中身の結果がそろっていても使い回さずに読み直す（結果を使い回すのは、それを読んだデコーダ（事実の `decoder`）が今の組でその形式を読むもののどれかのときだけ）。投影（事実の列の作り方）だけが変わったときは、読み直さずに結果の表から作り直す（作り直しの印 `analysis.reproject` があるときだけ）。

```rust
impl Engine {
    pub fn analyze<A: Analysis>(&self, v: &Value, p: &A::Params, mon: &dyn Monitor) -> Result<A::Output, EngineError>;
    pub fn analyze_dyn(&self, req: &AnalysisRequest, v: &Value, mon: &dyn Monitor) -> Result<Analyzed, EngineError>;   // ID・版・引数の JSON から
    pub fn analyze_many(&self, v: &Value, reqs: &[AnalysisRequest], mon: &dyn Monitor) -> Vec<Result<Analyzed, EngineError>>;
    pub fn analysis_catalog(&self) -> Vec<AnalysisDescriptor>;   // 内部用を除く
}
```

値だけを受ける（ファイルを読むのは kura-core。読んだときの `DecodeStamp` を一緒に記録する）。型付きの `analyze` も `analyze_dyn` と同じ道（引数の正規化と範囲 → 受け付ける種類 → 値の上限 → 見積もり）で確かめ、正規の形から読み直した引数で解くので、同じ要求なら同じ結果・同じエラーになる。`Estimate` の `bytes` は解く前に上限と照らす（`cost` は本番では使わず、ファズで重い解析を飛ばす目安と E24 の中止の回数の下限に使う）。

### 11.2 操作が解析を申告する口

- 操作は `Op::NEEDS`（申告しうる (ID, 版) の一覧）と `Op::needs(p, 入力の形) -> Vec<Need>`（どの入力にどの解析を、どの引数で）を申告する。実行器は `compile` で申告を確かめ（`NEEDS` にある・登録済み・入力の種類を受け付ける・引数が正規・見積もりが上限内）、描くときに各ノードの `apply` の前に解いて、`ApplyCx::analysis::<A>(入力, 値, 引数)` で `Arc<A::Output>` を渡す。申告していない解析を使うと `Internal`。描く前に解いていない解析をその場で解いたときも `Internal`（申告と使い方の食い違い）。外したノードは解かない。`Lift::PerFrame` の操作は申告できない（登録で断る）。申告は操作の版ごとに固定し、今の版の操作は解析の今の版を申告していなければならない（`Engine::new` の `check_current_needs`。旧版・退役した版の操作は除く。試験用の `with_registries` は確かめない）。申告される解析の版を上げるときは、申告する操作の版も上げて、新しい版で今の版の解析を申告する（§8.4）。
- 段 8 で、`audio.normalize` v1 は内部用の `audio.loudness_gating` を、`image.trim_alpha` v1 は `image.opaque_bounds` を申告して使う形に移した（値は同じで、操作の版・ゴールデンは変えていない）。表示する値（`audio.loudness`・`image.opaque_bounds`）と操作が使う値は、同じ関数を通るので必ず一致する（E26）。
- 実行器は解いた結果を `Solver` で受け渡す（既定の `Solve` はその場で解く。テストは記録・偽の値の差し替えに使う。E26）。段 10 のノードのキャッシュはこの口を使わず、`Engine::render_cached` の中で（入力の指紋, ID, 版, 正規の引数）の鍵（§12.2）で値と同じ表から引き、当たれば解かない（Solver の trait は変えていない。`render_with_solver` はキャッシュを使わない）。正規化の目標だけを変えると、2 回目からは計測を解き直さない（`analyses_are_reused_when_only_params_change`）。操作が使うのはメモリ上で解いた結果だけで、DB に置いた結果は使わない。

### 11.3 画像の解析（どれも整数だけ。タイルごとに数えて和・和集合でまとめるので、スレッド・タイルの分け方によらない）

| 解析 | 引数 | 結果 | 使い手 |
|---|---|---|---|
| `image.alpha` | なし | `kind`（none / binary / partial）、透明・半透明・不透明の画素数、フレームの列で覆われない画素数 `uncovered`（kind に効く） | 市松模様の表示、保存の前の警告（`AlphaOutput::loss_in(MetaCaps.alpha)`：二値になる・消える）、検索 |
| `image.opaque_bounds` | `threshold`（0〜254、既定 0。トリムと同じ） | `canvas`・`union`（全部透明なら null。アルファのない形式のフレームの列はキャンバス全体：トリムが何もしないことに合わせる）・`frames`（フレームごとの矩形） | トリム（申告して使う）、余白の表示 |
| `image.colors` | なし | 色の数（257 で打ち切り）、256 色以下なら色の並び、`visible`（α = 0 をひとつにまとめた数）、`paletteLossless`、Indexed8 のパレットの `len`・`used` | PNG-8・GIF の候補、検索 |
| `image.pixel_scale` | なし | 軸ごとの `k`（倍率）・`phase`（位相）・`lines`、`lossless` | ドット絵の表示（最近傍）、「1/k に戻す」 |
| `image.sprite_grid`（推定） | なし | 背景（透明か四隅の色）、`best`（`sprite.split_grid` にそのまま渡せる `GridParam`、列・行・中身のあるセルの数・当てはまり方）、候補 3 つまで | 分割の候補 |
| `image.histogram` | なし | R・G・B・輝度 Y の 256 の箱の数（`u64`）と数えた画素の数 `count` | 自動補正（`adjust.auto_levels`・`adjust.auto_white_balance` が申告して使う）、［自動］、表示のヒストグラム（数える関数を共有） |

- **histogram**（M19 段 5。§19.3）：1 枚の画像だけ（フレームの列は受けない）。アルファ 0 の画素は数えない（16 ビットは元の深さの `a == 0` で除き、色は §5.2 の `⌊(2v + 257)/514⌋` で 8 ビットの箱に落とす。輝度 Y は `luma(down16(r), down16(g), down16(b))`）。グレーは R = G = B = Y。Indexed8 はタイルごとに 256 個の番号の頻度を数えてからパレット（`a != 0`）で畳む（未使用パレットを含めず、Rgba8 に広げて数えた結果と一致）。ライブラリ取り込みの解析計画（`plan.rs`）には入れず、編集時の申告・［自動］・表示のヒストグラムだけで使う。

- **alpha**：16 ビットは元の深さで数える。Indexed8 は使われている番号のパレットの α だけを見る。全部不透明な RGBA は none（形式でなく中身で決める）。
- **colors**：`image.convert` が Indexed8 にするときと同じ 8 ビットの色で数える（速い読み手 `imaging::convert::for_each_rgba8_key` を使い、convert の `convert_pixel` と同じ色になることを単体・E26・素朴な参照で照らす）。256 色以下なら、色は詰めた値の小さい順で、convert が作るパレットと同じ。フレームに覆われない部分は数えない（alpha は数えるので、同じ値で「透明あり・透明な色なし」になりうる）。タイルごとに固定の大きさの表で数え、最後に並べ直す。
- **pixel_scale**（ユーザーの決定）：全行・全列の色の変わり目の位置（合併）の差の最大公約数を倍率 `k`、変わり目の位置の余りを位相 `phase` とする（端の欠けたブロックは数えない）。位相をずらして切り抜いた絵でも倍率が出る。同じ色の連続の長さの最大公約数（以前の定義）は、切り抜きで 1 に落ち、レンガ積みの模様を倍率と取り違える。厳密な定義だけで、JPEG・平滑な拡大・あとから書き足した 1 点では 1 に落ちる（許容差つきの推定は、それを使う機能を作る段で別の解析にする）。最近傍で k 倍すると `k`・`phase` がちょうど k 倍になり、`lines`・`lossless` は変わらない。変わり目が 1 本以下の軸は null。フレームの列は各フレームの中だけで比べ、キャンバスの座標で合併する（フレームの縁と覆われない部分の境は変わり目に数えないので、同じ見え方の 1 枚の画像と結果が違いうる。例：キャンバスの (1, 1) に置いた 4×4 の赤のフレームは null、同じ見え方の画像は k 4・位相 1）。
- **sprite_grid**：透明（なければ四隅と同じ背景色）を空とし、軸ごとに周期で畳んで「詰めた格子・周期の格子」を作り、整数の順位（中身のあるセルの多さ、セルの数、余白の整い方、空の割合、当てはまり方、位置、幅、周期）で 1 つ選ぶ。中身のあるセルが 2 つ以上の格子だけ。周期の上限 4,096・候補 3 つは版に凍結する定数。推定（合成のシートで確かめた。ラベル入り・はみ出しなどの実物では外れうる。中身がセルの縁に届かないシートでは、セルの大きさが画素から決まらない）。背景色のシートでは `split_grid` の `skipEmpty`（透明しか見ない）が背景だけのセルを残す。フレームの列は受けない（1 枚の画像だけ）。
- **ドット絵かどうか**の判定は解析に入れない。M11 で kura-core の `analysis::facts::pixel_art_v1`（純粋な関数。版 `PIXEL_RULE` = 1）が、倍率（pixel_scale）・見える色の数（colors の `visible`）・半透明の画素の数（alpha の `partial`）と大きさから決める：svg・jpeg はいいえ、aseprite ははい。ほかは「拡大：可逆で、両方の軸が 2≤k≤64、元の大きさ（各辺 / k）が 4px 以上」か「等倍：見える色が 64 色以下・半透明の画素なし・長辺 512 以下」ならはい、どちらでもなければいいえ、材料が足りなければ決めない（NULL）。JPEG と、見出しでアルファがないと分かった HEIC・HEIF は読まずに形式から「いいえ」（アルファのある HEIC・HEIF は読んでほかの画像と同じ規則で決める。決定 15）。規則・定数を変えたら `PIXEL_RULE` を上げる（読み直さずに結果の表から事実を作り直す）。表示の実効値は「利用者の設定 ?? 自動の判定 ?? 偽」、検索は「利用者の設定 ?? 自動の判定」で、どちらもないものは検索の肯定・否定のどちらにも入れない（docs/data-model.md §4、docs/search-query.md §4）。
- フォント・3D の情報（書体名・字数、頂点数・大きさ）は kura-engine の解析（値を受ける）ではない。フォントは kura-mac の CoreText（`kura_probe` の種類 3）、3D は kura-engine の `model::read_info`（glb の JSON の塊だけ。§9.10）で読む。
- 速さ（16384²、release・16 コア、負荷のある中の目安）：alpha 15〜41 ms、opaque_bounds 約 33 ms、colors 5〜82 ms（最悪は画素ごとに色が違う形）、pixel_scale 53〜168 ms、sprite_grid 139〜218 ms。値の大きさに比例する確保はしない。

### 11.4 音声の解析

| 解析 | 引数 | 結果 | 使い手 |
|---|---|---|---|
| `audio.loudness` | なし | `integrated`・`range`（LRA）・`samplePeak`・`truePeak`・`momentaryMax`・`shortTermMax`。どれも `Level`（計れた値か、計れない理由） | 表示・検索、正規化の値と一致（E26） |
| `audio.loudness_gating`（内部用） | なし | 積分・ピーク・ブロックのパワーの列・計れるか | 正規化（申告して使う） |
| `audio.peaks` | `finest`・`coarsest`（256・1,024・4,096・16,384・65,536 から。既定は 5 段とも） | 1 ビンあたりのフレーム数ごとの min/max（i16）の段（バイナリ `kura-peaks`） | 波形の表示（M11 の kura:// /peaks） |
| `audio.silence` | `thresholdDb`（−120〜0、既定 −60） | 音のある範囲 `content`（全部無音なら null）・前後の無音の長さ・クリップの列の数・1 を超える標本の数・NaN と ∞ の標本の数 | 自動トリム、警告 |
| `audio.loop` | なし | ループ点（書き出しと同じ判定）・マーカー（位置の順、1,024 個・名前 256 バイトまで）・落とした数 | ループの表示と試聴 |

- **loudness_gating**：見積もりは、計れないレート（3,363 Hz 以下。`loudness::measurable_rate`、K 特性を作れる境と同じ関数）ではブロック 0 個として数える（段 6 で描けた低いレートの長い音声の正規化を、計画で断らないため。描くと入力のまま `LoudnessUnmeasurable`）。
- **loudness**：段 6 の `loudness::analyze`（BS.1770。正規化と同じ関数）に、LRA・最大のモーメンタリ・最大の短期を足した。理由は優先の順に nonFinite（NaN・∞ を含む）・lowRate・tooShort・silent（計るチャンネルのブロックのパワーがすべて 0）・belowGate。積分と最大のモーメンタリは 4 区間（400 ms）、LRA と最大の短期は 30 区間（3 秒）より短いと tooShort（区間は ⌊(fs + 5)/10⌋ 標本）。400 ms より短い効果音は、規格どおり積分ラウドネスを出さず、ピークだけを出す（ユーザーの決定。正規化 v1 が何もしない条件と一致する）。最大のモーメンタリ・短期はゲートなしの最大。
- **LRA**（EBU Tech 3342 v4。ユーザーの決定で規格どおり 0.1 秒ごと）：短期ラウドネスを 30 区間（3 秒）の窓で 1 区間（0.1 秒）ずつずらして取り、−70 LUFS の絶対ゲートと「平均 −20 LU」の相対ゲート（どちらも「≥」。積分ラウドネスのゲートは BS.1770 の「>」のまま）を通した値の、10 と 95 パーセンタイル（順位は補間なしの ⌊((n − 1)·p + 50)/100⌋）の差。EBU の試験 1〜4（10・5・20・15 LU）は 48 kHz・44.1 kHz でちょうどの値。libebur128・ebur128 クレート・ffmpeg の `loudnorm`（libebur128 の移植）は短期を 1 秒ごとに取るので（規格の「2.9 秒以上の重なり」を満たさない）、音楽では 0.1〜0.4 LU 違う。ffmpeg の `ebur128` フィルタは 10 Hz で取り、kura と同じ値になる（1 秒ごとにした内部の関数は、dev 依存の ebur128 クレート（=0.1.10。libebur128 の移植）と 1e-6 LU で一致する）。EBU の試験 5・6 は実際の番組の音声なので、テストにない。
- 段 8 で `loudness::analyze` を値を変えずに速くした（K 特性・トゥルーピーク・サンプルピーク・有限の確かめを 1 つの `par_blocks` で。段 6 の実装をテストの参照に残し、ビット一致を確かめる）。5 分の 44.1 kHz ステレオで 0.109 → 0.061 秒（16 スレッド）。IIR を時間で割る並列化はしない（値が変わる）。
- M13 段 1：ラウドネスの走査は窓を順に受ける核 `LoudnessScan`（チャンネルごとの K 特性の状態・区間のパワー・直前の 11 標本・ピーク・有限か）にした。`analyze`・`analyze_detailed` は値を流れの窓（16 チャンク）で渡し、`audio.loudness_gating` は流れの解析（`Analysis::stream`）として範囲の描画の流し解きに使う。どの切り方でも段 6・8 とビット単位で同じ（`scan_by_windows_equals_the_reference`）。release・16 スレッドで 5 分の 48 kHz ステレオ 0.096 秒、60 分 1.9 秒（`bench_analyze_against_reference`）。`Measured::gain_to` は、厳密な解の候補を全部集めてから選び（解があれば `integrated_at` を呼ばない）、なければ近似の候補を今の順で評価する形にした（値は同じ。解があるとき O(n log n)。解のない場合（目標がゲートの跳びに落ちたとき）は近似の数 × O(n) のまま）。
- **peaks**：16 ビットで書き出すときと同じ格子（`pcm::quantize(x, 16)`）で i16 の min/max を取る。標本から作るのは最も細かい段だけで、上の段は下の段 4 つから作る（整数なので並列・ターゲットで変わらない）。NaN は 0 として含め、ビンの数は ⌈N / B⌉。`kura-peaks` 版 1：ヘッダ 32 バイト＋段の表（1 段 24 バイト）、データはビンが外側・チャンネルが内側の [min, max] の i16（リトルエンディアン）、段の間は 8 バイト境界まで 0 で詰める。5 分の 44.1 kHz ステレオで、5 段 550,872 バイト・4,096 以上の 3 段 34,024 バイト。読み手（`from_canonical`）はファズにかける（`decode_peaks`）。
- **peaks の部分更新**（M13 段 1）：仕事はチャンクの番号ごと（全チャンネル）。どの段のビンもチャンクの中で閉じるので、変わった区間に掛かるチャンク R（長さが変われば新旧の最後のチャンクから先も）だけを標本から作り直し、ほかは前の段から写す（`peaks::patch`、流れに載せる `peaks::Patcher`。セッションは `Engine::stream_audio` に R の区間を渡して、表示の外の変わった区間も直せる）。整数だけなので結果は `compute` と同じ（E40）。
- **peaks の小分けの部分更新**（M13 段 4。エディタの波形の段。§12.12）：`peaks::PeaksPatch` は `Patcher` と同じ規則（R のチャンクだけを標本から作り、ほかは前の段から写す）で、前の段を `Arc` で写さずに持ち（`PeaksPatch::new`。前の段なしは `fresh` で、R は全部）、R のチャンクを何回にも分けて受ける：表示の値のチャンクは `feed_chunk(番号, チャンネルの列)`、流れの窓は `partial()`（`AudioSink`。`begin` で形を確かめ、`finish` は何もしない）で渡し、混ぜてよい。`missing`・`missing_spans` がまだ受けていない R、`fresh_bytes` が作った分のバイト数（予算に数える）、`target` が R。R を受け切ったら `assemble` で段を組み（受け切っていなければ `Internal`）、結果は新しい値を `compute` したものと同じ（E46）。`Patcher` と既存の関数・値・ゴールデンは変えていない。
- **silence**：どれかのチャンネルで |x| が閾値を超える最初と最後のフレーム（NaN は無音、±∞ は音あり）。クリップは 16 ビットの格子の同じ端に 3 標本以上続く列（Audacity の既定と同じ）。閾値の dB を倍率に直すのが浮動小数なので、数値の性質は Float。将来の無音のトリムは同じ解析を同じ閾値で申告する（E26：解析の範囲でトリムすると、余白が 0 になる）。
- **loop**：`writable_loop`（`start < end ≤ 長さ`。書き出しと同じ判定）を通したループ点。表示するループ点と保存されるループ点が一致する。
- 速さ（5 分の 44.1 kHz ステレオ、release・16 コア）：波形の段 1.8 ms・ラウドネス 45 ms・無音 18 ms、4 つで 66 ms（1 スレッドで 0.47 秒）。WAV の読み取りを含めて 0.19 秒、FLAC で 0.42 秒（§16 の「5 分の曲の解析 2 秒」）。
- **流して解く**（M13 段 2。ADR-174）：表示の 4 つ（peaks・loudness・silence・loop）と `loudness_gating` は `Analysis::stream` を持ち、長さの決まった形（`Exact`）と長さが上限しか分からない形（`AtMost`。実際の長さとメタデータは `AudioStream::finish` に渡す `StreamEnd`）の両方で流して解ける。結果は `run` とビット単位で同じなので解析の版は上げない（E35）。peaks はチャンクに揃ったところまでを最も細かい段に足して半端な残りだけを持ち、上の段は `compute` と同じ式で組む。上限の形は最も細かい段（256）から作り、終わりの長さの引数に `Peaks::coarsen`（細かい段を落とすだけ。`compute` と同じ）で合わせる。silence は状態（`ChannelState::scan`）を `run` と共有し、loop は終わりのメタデータと長さから読み（`read_parts`）、ラウドネスの上限の形は `LoudnessScan::open` で受けて `finish_at` に長さを渡す。`Engine::analyze_stream`（`analysis::stream::AnalysisFan`。`DecodeSink`）は 1 つの流れを複数の解析へ同時に渡し、`analyze_many` と同じ形の結果を返す（要求ごとの確かめは `prepare` と同じ順で形に対して。1 つの流れの誤りはその要求だけ、中止は全体を止める）。解析のジョブは音声を流して解くので（kura-core の `solve_stream`）、1 件のメモリは長さによらない（`mem_smoke` の `audio_60min_analyze_stays_within_n`。release・M4 Max・3 スレッドで、60 分の 48 kHz ステレオの 16 ビットの WAV が通し 12.7 MiB（見積もり 19.0 MiB。値なら 1,318 MiB）・3.5 秒）。長さの上限は `Limits`（48 kHz で 3 時間）だけになった。5 分の 44.1 kHz ステレオは `bench analyze`（アプリの組・12 スレッド）で 1 件 p50 134 ms・最大 366 ms（WAV・FLAC）、ジョブ全体のピーク 24.8 MB（NFR-15 の 2 秒の中。測り直しは段 7）。

### 11.5 テスト

- 適合（`tests/analysis_conformance.rs`）：登録されたすべての解析の例で、スレッド 1・3・16 で同じ結果（E1）、中止で `Canceled`（E24）、上限（E25）、正規の形の往復、引数の検証、受け付けない種類。
- ゴールデン：`goldens-analysis/<ID>/v<版>.jsonl`（1 行に `{"digest","input","name","output"?,"params","target"}`。`output` は JSON で 2 KiB 以下のときだけ書く。`target` は `numeric_for`）。追記だけ（`scripts/check-goldens-append-only.sh` が見る）。足りない行は `KURA_BLESS=1 cargo test -p kura-engine --test analysis_golden`。
- E26（`tests/analysis_ops.rs`）：(a) 登録されたすべての操作の例で、申告した解析を実行器が渡した値と `Engine::analyze_dyn` で別に求めた値が一致し、偽の値を渡すと出力が変わる（申告した解析を実際に使っている）。偽の値は欄ごと（`FAKES`。JSON は欄を書き換え、バイナリは型付きの値を `Perturb::Typed` で変える）で、操作が読むと申告した欄（対の表の `reads`）はどれかの例で出力を変え、読まない欄はどの例でも変えない。偽の値が読めない・元と同じなら、テストの誤りとして止める。`NEEDS` の各 (ID, 版) は、どれかの例の計画に載らなければならず、`NEEDS` のある操作で計画が空になる例は、理由つきの許可の一覧 `EMPTY_PLAN` に載せる（今は `image.trim_alpha` の `rgb-is-untouched`：アルファのない形式は解かない。一覧にない空の計画も、空でない計画の古い行も失敗）。音声の操作は核（`audio_kernel`）の経路も同じ偽の値で照らす（`kernel_registry`）。`src/ops/**` が申告で受け取るべき計算（解析の `run`・`analysis::loudness`・`imaging::bounds` の範囲・`Engine` と `analyze`・`analyze_many`）を直接呼ばないこと、`analysis` を別名にする `use` がないことを、ソースの走査で確かめる（関数の名前は呼び出し・`use`・パスのときだけ断り、変数・欄の名前は断らない。型の名前はどこでも断る。テストのモジュールは属性を挟んでも名前が何でも除く。部品として使うものは理由つきの許可の一覧 `DIRECT_OK`）。(b) 意味の対の表（`tests/analysis/pairs_{image,audio}.rs`）：トリム ↔ opaque_bounds、正規化 ↔ loudness・loudness_gating、convert ↔ colors（パレットが同じ）、convert ↔ alpha（形式の能力）、最近傍の resize ↔ pixel_scale、split_grid ↔ sprite_grid（推定した格子で分けると中身を落とさない）、trim ↔ silence、set_loop ↔ loop。(c) 覆いの検査：登録されたすべての解析は、対の表か「対のない解析」の表（今は `audio.peaks`）に載る（どちらにもなければ失敗）。対の表の行は (操作, 版, 解析, 版, reads, 検査) で、操作の今の版と申告のある旧版をすべて照らし、解析は登録表で引く（型の名前で引かない）。
- 境目のテスト：ゲートの「ちょうど」（LRA の相対ゲートの「≥」、積分の絶対ゲートと相対ゲートの「>」と `gain_to` の区間の端）、LRA の相対ゲートの平均が絶対ゲートを通ったブロックだけで取られること、colors の 256 色ちょうど・257 色ちょうど（1 タイル・タイルをまたぐ）、`kura-analysis-v1` の式の凍結（`analysis::tests::digest_formula_is_frozen`）、型付きと ID からの口の一致と低いレートの正規化（`tests/analysis_core.rs`）。境目の例（pixel_scale の lossless 偽・片方の軸だけ null、colors の visible < count、NaN・∞ を含む音声、逆向き・範囲の外のループ点など）もゴールデンに凍結した。
- ファズ：`testing::fuzz_decode` は読めた値に、見積もりの手間が 2²⁴ 以下のすべての解析を当て、結果が見積もり以下であることを確かめる。

## 12. 実行・プレビュー・セッション

段 10 で、ノードのキャッシュ・差分の計画・範囲・変わった範囲・プレビューの段・エディタの表示の経路・メモリの予算・予約の部品・セッションを入れた（ADR-154）。詳しい約束は各ソースの冒頭（`crates/kura-engine/src/render/*.rs`・`session/*.rs`・`budget.rs`・`monitor.rs`、`crates/kura-core/src/edit/runtime.rs`）に書き、ここは要点だけ。

### 12.1 口の一覧

```rust
impl Engine {   // 段 8 までにあるもの
    pub fn load(&self, raw: &[u8]) -> Result<Graph, EngineError>;               // 読み込みとスキーマの移行
    pub fn compile(&self, g: &Graph, input_shapes: &BTreeMap<InputId, Shape>) -> Result<Plan, Issues>; // 版の解決・引数の移行と検証・形の推論・解析の申告・資源の見積もり
    pub fn render(&self, plan: &Plan, inputs: &BTreeMap<InputId, InputValue>, mon: &dyn Monitor) -> Result<Rendered, EngineError>;
    pub fn render_with_solver(&self, plan: &Plan, inputs: &BTreeMap<InputId, InputValue>, mon: &dyn Monitor, solver: &dyn Solver) -> Result<Rendered, EngineError>;   // 申告した解析を解く口（§11.2）
    pub fn analyze<A: Analysis>(&self, v: &Value, p: &A::Params, mon: &dyn Monitor) -> Result<A::Output, EngineError>;   // §11.1（analyze_dyn・analyze_many も）
}
impl Engine {   // 段 10 で足したもの
    pub fn fingerprints(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>) -> Result<Fingerprints, EngineError>;   // §12.2
    pub fn render_cached(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, opts: &RenderOptions, mon: &dyn Monitor) -> Result<CachedRender, EngineError>;   // §12.3
    pub fn compile_snapshot(&self, snap: &Snapshot, input_shapes: &BTreeMap<InputId, Shape>, prev: Option<&Plan>) -> Result<Plan, Issues>;   // §12.4
    pub fn render_area(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, req: &AreaRequest, base: Option<&Base<'_>>, mon: &dyn Monitor) -> Result<AreaRender, EngineError>;   // §12.5
    pub fn render_view(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, req: &ViewRequest, prev: Option<&View>, mon: &dyn Monitor) -> Result<ViewRender, EngineError>;   // §12.8（エディタの表示の経路）
    pub fn spoit(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, at: &SpoitAt, mon: &dyn Monitor) -> Result<Option<Sample>, EngineError>;   // §12.5（E23）
    pub fn delta(&self, prev: &Plan, prev_inputs: &BTreeMap<InputId, FingerprintedInput>, next: &Plan, next_inputs: &BTreeMap<InputId, FingerprintedInput>) -> Result<Delta, EngineError>;   // §12.6
    pub fn plan_level(&self, plan: &Plan, level: u8) -> Result<LevelPlan, EngineError>;   // §12.7（choose_level は関数）
    pub fn estimate(&self, plan: &Plan, spec: &EstimateSpec<'_>, cache: Option<CacheProbe<'_>>) -> Result<MemoryEstimate, EngineError>;   // §12.10
    pub fn admit(&self, plan: &Plan, spec: &EstimateSpec<'_>, budget: &Arc<MemoryBudget>, class: Class, mon: &dyn Monitor) -> Result<Admission, EngineError>;
    pub fn admit_cached(&self, plan: &Plan, spec: &EstimateSpec<'_>, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, held: &mut CacheLease) -> Result<MemoryEstimate, EngineError>;
}
impl Engine {   // M13 段 1 で足したもの（音声を区間ごとに描く）
    pub fn stream_audio(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, output: OutputId, spans: Option<&Spans>, sink: &mut dyn AudioSink, mon: &dyn Monitor) -> Result<StreamStats, EngineError>;   // §12.5（流れ）
    pub fn digest_audio_output(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, output: OutputId, mon: &dyn Monitor) -> Result<Digest, EngineError>;   // §8.6
}
impl Engine {   // M13 段 3 で足したもの（保存を流して書く）
    pub fn output_stream<'a>(&'a self, plan: &'a Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &'a mut NodeCache, output: OutputId, mon: &dyn Monitor) -> Result<OutputStream<'a>, EngineError>;
    // OutputStream: AudioProducer（info・produce(spans, sink)・digest）・warnings()・stats()。流し解きの結果を呼び出しをまたいで持つ
}
impl Plan {     // M13 段 4 で足したもの（音声のエディタ。§12.8・§12.12）
    pub fn time_chain(&self, output: OutputId) -> Option<Vec<TimeLink>>;   // 出力のポートから入力 0 を逆にたどった時間の写しの連鎖（入力 → 出力の順。出力が入力そのものなら空）
    // TimeLink { node, op, enabled, time: TimeMap（外したノードは Identity）, input: Shape, output: Shape }。出力がない・入力のないノードに着いたら None
}
// M13 段 4：TimeMap::pos_end（区間の終わり（含まない位置）を写す。Segments の終わりちょうども写す。前は private の end）・back・back_end
// （写した先の位置・区間の終わりを写す前へ戻す。Segments は写した先の区間から戻し、Rate { from, to } は round_half_even(pos × from / to)。
// 区間の外・Unknown・Reset・あふれは None）。CacheLease::set_extra(bytes)・extra()（キャッシュの外で持ち続ける分。§12.10）。
// analysis::audio::peaks::PeaksPatch（波形の段の小分けの部分更新。§11.4）。EditSession::merge_preview_as_params(node)（今の仮の値のまとめの鍵を
// Params(node) にする。§12.12）。
// CacheLease::open(budget, cache, want)・settle(cache)。書き出しは今は CodecSet::encode_bytes（§9.1。EncodedStamp を返す）。
// M13 段 1：EstimateSpec::area(output, area)・EstimateSpec::stream(output)（§12.10）、PartialValue の音声の口（audio_valid（ChunkSet）・audio_read・audio_chunk・shares_audio_chunk・
// resident_bytes。§12.8）、audio::stream の AudioSink・StreamInfo・PcmDigest・STREAM_CHUNKS、解析の流れの口 AudioStream（Analysis::stream）。
```

- `render`・`render_with_solver` は値も型も段 8 のままで、キャッシュなしの正（保存・一括・作り直しの照合）として残す。エディタの道は、表示が `render_view`（§12.8。中で `delta`・`render_area`・`refine` を使う）、等倍の全体の値（照合のダイジェストなど）が `render_cached`、スポイトが `spoit`。どの道も値は `render` と同じ（E1・E4。表示の値は表示する範囲のタイルで）。
- `render` は使い終えた中間の値を、最後の使い手（出力が使う値は落とさない）のあとで落とす。進捗（`Monitor::progress`）は、始めに (0, 合計) を出し、ノードごとに推論の手間（`Inferred::cost`）の累積を出す。
- `Plan` は `Clone` で、ノードを `Arc` のまま共有する（版の違う計画・段の計画）。公開の口は `output_shapes`・`node_shape`・`node_needs`・`cost`・`node_key`・`level`・`released_after`・`node_ids`・`shares_node`・`node_inferred`。計画は作ったエンジンに縛られる（§12.3）。

### 12.2 指紋

- 入力の指紋は値のダイジェスト（§8.6）。読むときに必ず取っている `DecodeStamp.value_digest` を使い回す（`FingerprintedInput::decoded`。取り直さない）。テスト・合成の値は `Value::digest`（`FingerprintedInput::new`）。`InputValue` は変えていない。
- 有効なノードの指紋：blake3("kura-fp-node-v1" ‖ ノードの鍵（`op::node_key`。§7.1）‖ 規則 u32 ‖ 派生した種 u64 ‖ 段 u8 ‖ 入力の数 u32 ‖ 入力の指紋（`PortRef` の順））。派生した種は操作に渡す種（`determinism::seed(ノードの種, 主の入力の元, 操作 ID)`。`render` と同じ式なので元のハッシュも入る）。段はノードの段（§12.7。継ぎ目までのノードは 0）。ノード ID は入れない（レシピの継ぎ足しでずれる）。
- 外したノードの指紋は、入力 0 の指紋そのまま。
- 量子化した出力の指紋：blake3("kura-fp-out-v1" ‖ 出力のノードの指紋 ‖ 量子化の版 u32 ‖ ビット u32 ‖ ディザ u8 ‖ 種 u64 ‖ 元のハッシュ)（ディザの乱数が元を直接使うので元を足す）。
- 申告した解析の鍵：blake3("kura-fp-analysis-v1" ‖ 入力の指紋 ‖ 解析の ID（長さ付き）‖ 版 u32 ‖ 正規の引数（長さ付き））。
- 派生の指紋：blake3("kura-fp-derived-v1" ‖ 用途（長さ付き）‖ 親の指紋 ‖ 引数（長さ付き））。プレビューの段の継ぎ目の縮小は `derive("level", 継ぎ目の指紋, [段 u8, 規則 u32])`（§12.7）。
- 指紋はメモリの中だけで使い、保存しない。版をまたいで保つ約束もない（種は `Node.seed` に別に持つ）。`Engine::fingerprints` が、ノードと出力の指紋を描かずに返す。
- 確かめ（`tests/cache.rs` の `fingerprint_components`）：種・元・入力の値・有効か・引数・実装の版・入力の順・規則・段・鍵のどれでも変わり、ノード ID の付け替え・継ぎ足し・JSON の空白とキーの順では変わらない。セッションの鍵と `compile` の鍵が同じ（`session_keys_equal_compile_keys`）。

### 12.3 ノードのキャッシュ

- `render::cache::NodeCache`（エディタのセッションごとに 1 つ。上限はバイト。0 なら何も覚えない）を `render_cached` に渡す。結果は `CachedRender { outputs（値・指紋・ダイジェスト）, warnings, stats, changed }`。値と警告は `render` と同じ。
- 覚えるのは、等倍で全体を描いた値（由来 `Origin::Exact`）と、その警告（操作の警告と写しの警告を分けて）だけ。エラー・中止・部分の値は入れない（中止までに描き終えた前段の完全な値は残る）。無効なタイルのある値も入れない。当たり・差分の適用・解析・スポイトに使うのは `Exact` だけで、当たったら警告を同じ順で再生する。
  - 由来は `Exact`・`Patched`（前の値に変わった範囲だけを描き直して継ぎはぎしたもの）・`Partial`（範囲だけを描いたもの）・`Scaled`（段の計画を範囲で描いたもの）。`Exact` のほかは配信にだけ使い、キャッシュに入れない。
  - 段の計画のノードの値は、指紋の段で等倍と分かれるので `Exact` として入る（等倍の指紋に当たることはない）。
- 申告した解析も、同じ表に（入力の指紋, ID, 版, 正規の引数）の鍵で入れ、当たれば解かない（§11.2）。大きさは解析の `estimate().bytes` で数える。量子化した出力も指紋で引く。範囲の描画で流して解いた解析（流し解き。§12.5）も同じ鍵で入れる（`contains_analysis` で引ける）。
- 音声（M13 段 1）：部分の音声の値（無効なチャンクのある値）は入れない。全体を描いた音声は `Exact` で入れ、チャンクの番地ごとに数える。遅延の源は `Value::chunks` の擬似のチャンク（源 1 つにつき LRU の上限）で 1 度だけ数える。中間のノードの窓は手ごとに描き直す（窓は小さく、源の LRU に当たるので安い。指紋ごとに有効なチャンクを足していく部分の値のキャッシュは入れない）。
- 出力のダイジェストは `RenderOptions.digests` のときだけ取り、出力の指紋ごとに覚える（出力の項目があるときだけ。入力をそのまま返す出力は毎回取る）。
- 追い出しは使った順の番号（tick。時刻を使わない）の古い順で、表は `BTreeMap`。共有を除いた大きさが上限を超える値は入れない（`stats.refused`）。入れたものがいちばん新しいので、古い固定していないものから追い出す。
- 数え方：共有したタイル・チャンネルは、実体の番地（`Arc`。`Value::chunks`）ごとに 1 度だけ数える。番地は、表がその実体を持っている間だけ数え、項目を消すのと同じ手で数を減らす（解放した番地の使い回しで数を誤らない）。同じ値を 100 回入れても 1 つぶん、筆は触れたタイルのぶんだけ増える。入力は自動では数えない：呼び手が `register_external` で数えに入れる（写しを持ち、追い出さない。それと共有する項目は数え直さない）。外すときは、1 つずつなら `unregister_external(&値)`（同じ実体（番地の列）の外の値のうち最後に登録したものを外して写しを手放し、数えなくなったバイト数を返す。ほかの外の値・項目と共有する分は残る。登録していなければ None）、すべてなら `clear_externals`。外した値の写しは手放し、その分は数えない（外した値は項目にならない。ほかの外の値・項目と共有する分は残り、項目の分はほかの項目と同じく追い出せる。追い出しは外の値を見ない）。
- 固定：描く前は「当たる予定のもの」と focus（`RenderOptions.focus`。編集中のノード）の入力・出力を、描いたあと（エラー・中止のときも）は focus の入力・出力だけを固定する。固定したものは追い出さないので、引数を動かしても前段を描き直さない。
- エンジンへの縛り：`Engine` ごとに通し番号を払い出し、キャッシュと計画を作ったエンジンに縛る。別のエンジンのキャッシュ・計画は `Internal`（登録表・上限の違う値を混ぜない）。`clear` は縛りも解く。`render` は計画を縛らない。
- `verify_hits`（テストとファズ）：当たっても描き直してダイジェストと警告を照らし、違えば `Internal`（指紋の抜けを見つける。`verify_hits_detects_a_wrong_entry`）。
- 前回の出力：ノードごとの前回の描画（`LastRun`：実装・型付きの引数・鍵・入力の指紋・規則・派生した種・段・出力の指紋・警告。差分の適用に使う。`render_cached` と、`render_area` の当たったノード・全体で描いたノードで更新する。範囲だけを描いたノードは更新しない）と、前回の `render_cached` の計画・入力の（指紋, 元）・出力の値（変わった範囲に使う。容量に数えず、上限 0 でも持つ）を持つ。
- 当たったノードより前にある外れたノードは、値が要らなくても描き直す（警告を再生するため。強い上限で上流が先に追い出されると無駄が出る。改善の余地）。
- 実測（M4 Max・release。`tests/cache.rs` の `bench_cache`。4096² の RGBA8 に反転 20 個の鎖）：キャッシュなし（ダイジェスト込み）65〜70 ms、冷えたキャッシュ 35〜41 ms（ダイジェストあり 67〜69 ms）、温まったキャッシュ 0.009 ms、10 番目を変えて 11 個を描き直す 24.8 ms、指紋だけ 0.004 ms。

### 12.4 差分の計画と差分の適用

- `Engine::compile_snapshot(snap, input_shapes, prev)`：セッションのスナップショット（§12.12）から計画を作る（描かない）。`prev` は前に作った計画で、同じエンジンの段 0 のものだけを使う。ノードごとに次の順で試す。
  1. 鍵・入力・入力の形が前と同じ：前の計画のノードを `Arc` のまま共有する（形が前と同じになったところで、後ろの推論は打ち切られる）。
  2. 鍵が同じで入力の形だけが違う：読んだ引数を使い回し、推論だけし直す。
  3. 追記（前の計画の元のスナップショットとの違いが `NodeChange::Appended`）：足した要素だけを `Op::parse_appended` で読む。外していない・持ち上げていない・入力の形が前と同じなら、推論も `Op::infer_appended` で足した分だけ（使えなければ全体で推論する）。
  4. ほか：`compile` と同じ道（resolve・parse・infer）。
- どの道でも、計画（各ノードの形・写し方・手間・申告・鍵、出力の形、最後の使い手、指摘）は `compile(&snap.to_graph(), …)` と同じ（`compile_snapshot_equals_compile`）。
- 追記の見分けは、前の計画が持つ元のスナップショット（`compile_snapshot` で作った計画だけが持つ）との `Snapshot::diff`（`Arc` の同一性）で行う。`compile` で作った計画を渡すと、共有と推論のやり直しは効くが、追記の速い道は効かない。移行したノード（実装の版が文書の版と違う）は全体で読む。セッションの鍵は、この登録表の `append_field` と食い違わないときだけ使い、食い違えば求め直す。
- 差分の適用（`render_cached` の外れの道。`render_area`・`render_view` の全体で描くノードも同じ道。§12.5）：次のすべてが成り立つとき、前回の出力に `Op::apply_appended_with_inputs`（既定は `Op::apply_appended` へ委譲）を当て、`Exact` としてキャッシュに入れる（E21 で、全体を当て直したものとビット単位で同じ）。
  - 持ち上げない・先に解く解析がない・メタデータの写しが `MetaAccess::Map` で `time` が `Identity` かつ `space` が `Identity` または `Reset`（M24 段 3。`Reset` でも `run_appended` が元の入力 0 から `with_mapped_meta` を組み立て直すため完全一致する）。
  - 前回の描画（`LastRun`）と、実装（ID・版）・規則・派生した種・段・入力の指紋が同じで、鍵が違う。
  - 前回の出力（`Exact`）がキャッシュにある（引いても使った順は変えない。使えなかったときに追い出しの順を変えないため）。不透明キャッシュ状態（`Applied::state: Option<Arc<dyn OpState>>`）が紐づいていれば併せて渡す（容量不足で `OpState` が落ちていれば `None` となり操作側が `None` を返して全体再計算へ安全退避する）。
- 警告は [前回の操作の警告 ＋ 足した分の操作の警告 ＋ 写しの警告] で組み直す（全体を当て直したときの順と同じ。`appended_warnings_follow_the_full_order`）。`verify_hits` なら全体で描き直して照らす。描いた数は `CacheStats::appended`。
- 描画のノードの引数を変える手・置き換えでは、引数を全体で読み直す（`compile` と同じ時間）。
- 呼び手（M12）は、版ごとに計画を残すのがよい：5 万本の筆の文書の取り消しで、最新の計画だけを渡すと描画のノードを全体で読み直して 235／258 ms（p50／p95）、取り消した先の版の計画を渡すと 0.07／0.13 ms（`tests/bench_append.rs`）。
- 実測（M4 Max・release・3 スレッド。`tests/bench_append.rs`）：4096² に筆 1 本（500 点）を足す差分の計画は 0.02〜0.04 ms、セッションの手は 0.01〜0.03 ms で、前の筆の本数（0・999・5 万本）によらない。5 万本の文書を最初に開いたときは、計画 255〜270 ms・描画 980 ms。

### 12.5 範囲と範囲の描画

- 範囲の型（`render::region`）：`Area`（`Empty`・`All`・`Pixels`（フレームの番号ごとの矩形の集合 `Rects`。64 個を超えたら外接矩形に畳む。外接矩形の幅・高さは u32 で頭打ちになるので、畳んだ矩形が元の矩形をすべて覆わなければ（遠く離れた矩形の並び）フレーム全体にする）・`Samples`（音声のフレームの区間 `Spans`。64 個を超えたら 1 つに畳む））。どれも保守的（大きめでよく、小さすぎてはいけない）。座標系は §5.2。タイルの集合は `Tiles`（1 辺を持つ格子）と、フレームごとの `FrameTiles`。トリムしたフレームの列はフレーム単位の全体で扱う（段 10）。
- `Reach`（`Op::reach`・`Op::reach_for` の申告。出力が各入力ポートのどこに依るか）：`Empty`（この入力ポートに一切依らない。M20 段 2）・`Global`（既定）・`Same`（同じ位置の画素）・`Neighborhood`（近傍畳み込み。M19 段 3）・`Affine`（平行移動・反転・90° の回転。逆写しは m⁻¹。入力の外に写る出力の画素はどこにも依らない）・`Resample`（最近傍の番号、平滑な重みの範囲）・`Rotate`（任意角回転。M19 段 4）・`Transform`（ホモグラフィ。M24 段 1）・`Warp`（制御格子ワープ。M24 段 2）・`SameTime`・`Segments`（トリムの区間のずらし）・`Rate`（多相 FIR の窓）・`Prefix`・`Aligned`・`Window`（状態を運ぶ音声操作。M17〜M18）。`backward`（出力の範囲 → 描くのに要る入力の範囲）と `forward`（入力の変わった範囲 → 出力の変わりうる範囲）を持つ。2 つ目以降の入力ポートも `Op::reach_for` で個別に申告できる（既定は `port == 0` が `Op::reach`、`port >= 1` は `Reach::Global`。M20 段 2・§20.2）。
- `Engine::render_area(plan, inputs, cache, &AreaRequest { output, area }, base, mon) -> AreaRender { output, value: PartialValue, warnings, stats }`（エディタの表示の部品。表示の経路 §12.8 とスポイトが使う）：
  1. 呼び手の範囲を、出力のキャンバス（画像・フレームの列は [0, 幅) × [0, 高さ) とフレームの数。大きさの決まっていない軸は上限で切る。音声は長さ。フレーム全体と `All` はそのまま）に切ってから使う（遠い座標の足し算があふれず、畳みで覆いが欠けない。`render_view` の表示する範囲・スポイトの位置も同じ道を通る）。後ろから、各ノードの要る範囲を集める。画像の範囲の描画を持つノード（有効で、`REGION` が真、申告した解析がなく、全入力ポートの `reach_for` が `Global` でない。0 入力の `image.blank` を含む）は、要る範囲を値のタイルに広げて各入力ポート `k` へ `reach_for(..., k).backward_in` で写す（M20 段 2）。持たないノードは入力を全体で要る。外したノードは入力 0 へそのまま渡す。キャッシュに `Exact` の値があるノードで止める。
  2. 前から描く。当たりは値と警告を再生する。範囲を持つノードは、要るタイルだけを `apply_region` で描く（ほかは無効なタイル）。持たないノード（と、継ぎはぎをせず、すべてのタイルが要り、入力がどれも全体の値の範囲を持つノード）は全体を描く：入力がどれも等倍で全体を描いた値なら、`render_cached` の外れの道と同じ（継ぎ目の縮小の差分（§12.7）・差分の適用（§12.4）・申告した解析のキャッシュ・由来 `Exact` でキャッシュに入れる。cache.rs の `draw_miss`）で描き、当たったノードと合わせて描画を前回（`LastRun`）として覚える（次の差分の適用の前の出力になる）。そうでなければ（入力が範囲の描画で作った値）`apply` で素で描き、入れない。
  3. 継ぎはぎ：`Base { value: 前の版の出力, changed: 変わりうる範囲（§12.6） }` を渡すと、出力のノードは「変わりうる範囲」と「前の値の無効なタイル」だけを描き、ほかは前の値のタイルを共有する（由来 `Patched`）。外したノードを通り抜けた先の、範囲を持つノードにだけ当てる。前の値の形が違うときと、共有できるタイルが 0 のとき（形式・パレットが違いうる）は使わない。それでも継ぎはぎの描画が、前の値の大きさ・形式・パレットが今と違うことで断ったら（範囲の描画の部品の内部の誤り。変わりうる範囲が小さすぎた印）、前の値なしで 1 回描き直す（遅いだけで正しい。数は `AreaStats::rebased`。前の値なしでも同じ誤りなら、そのとき返す）。
- 範囲の描画が無効なタイル（申告した依存の外）を読んだら、その描画を捨てて、全体で描き直す（遅いだけで正しい。数は `AreaStats::fallbacks`）。テストは `fallbacks` と `rebased` が 0 であることを、ファズは `fallbacks` が 0 であることを確かめる。
- 量子化した出力（音声）は、`render`・`render_cached` と同じく量子化を当てる：量子化した全体が量子化の指紋（§12.2）でキャッシュにあるか、出力のノードを等倍で全体を描けて（由来 `Exact`）頼んだ区間がすべてのチャンクを覆うときは、`render_cached` と同じ部品 `quantized_output`（なければ量子化して `Exact` で入れる）。そうでなければ、頼んだ区間のチャンクのうち継ぎはぎで前の値から共有していないものだけに量子化を当てる（全体を量子化してから切らない。入力をそのまま出す出力・外したノードだけの鎖・キャッシュに当たった出力のノードも同じ。M13 段 1 の検証の直し）。`exact()` で取り出す値は `render` の出力と同じ（`tests/region.rs` の `quantized_outputs_match_render`、`tests/audio_region.rs` の `quantized_outputs_keep_only_the_requested_chunks`）。
- 範囲の値（`PartialValue`）はダイジェストを取れず、キャッシュに入らず、保存・一括・解析・スポイトに使わない（全体の値が要るときは `exact()` で、由来が `Exact` のものだけを取り出す）。範囲の描画は、全体の描画が失敗する入力でも通ることがある（範囲の外の中身で決まる誤り）ので、表示にだけ使う。警告は描いたノードと当たったノードの分だけ（`render` の警告の部分列で、順も同じ）。全体の警告は `render`・`render_cached` が正。
- スポイト（`Engine::spoit`。E23）：等倍の計画の出力の 1 画素を、1×1 の範囲を描いて拾う（前の値は使わない）。画像の外・音声は None。段の計画からは拾わない（`Unsupported`）。
- 範囲が効かない鎖：範囲は、範囲の描画を持つ局所の操作だけの鎖で効く（大きなシートの一部を等倍で描く、など）。範囲の描画を持たない操作は出力を全体で描き、入力も全体で要るので、それより前のノードも全体を描く。
  - 全体に依る操作（`reach` が `Global`。範囲の描画でも、変わった範囲の推論でも全体）：`image.trim_alpha`（出力の大きさが中身で決まる。後ろからの絞り込みもしない）・`sprite.split_grid`・`sprite.pack_grid`（範囲は後の段）・Indexed8 への `image.convert`（全フレームの色の表に依る）・塗りつぶしを含む `paint.actions`。`audio.normalize` は `reach` が全体（変わった範囲の推論は全体）で、`audio_reach` は同じ位置（計測は申告した解析として先に解くので、範囲の描画を持つ）。
  - `paint.actions` は、塗りつぶしがなくても範囲の描画を持たない（変わった範囲は筆の区切りの外接矩形の和で絞れるが（§7.1）、描くのは全体。追記は差分の適用が速い道で、`render_area`・`render_view` でも効く）。後ろに範囲を持つノードが続けば、それは変わったタイルだけを描く（§12.8）。
- **音声の範囲の描画**（M13 段 1。`render/audio.rs`）：
  - 音声の範囲を持つノード：有効で、持ち上げず、出力と入力 0 が音声で、`audio_reach` が `Global` でないもの（`REGION` は見ない）。申告した解析は、キャッシュにあるか、入力が完全な値か、入力を流して解ける（`Analysis::stream`）ならよい（ほかは全体で描く）。
  - 後ろから：要る区間を出力のチャンクに揃え（[⌊a/C⌋·C, ⌈b/C⌉·C) ∩ [0, n)）、`audio_reach` の `backward_in` で入力 0 へ写す。後ろからの走査は見積もり（§12.10）と同じ部品（`region_needs`）。
  - 前から：揃えた区間に掛かるチャンクだけを核で描く（`audio::render_chunks`。`passthrough` のずれがチャンクの倍数なら入力の実体（中身・源の参照）を共有。数は `AreaStats` の `drawn_chunks`・`shared_chunks`）。ほかは前の値のチャンクか無効。メタデータは核の `meta()`（なければ入力 0 のもの）を付け、写し方は全体と同じ `apply_node` が当て直す（区間によらず同じメタデータと警告）。すべてのチャンクが要り、入力がどれも完全で前の値がなければ、全体の描画と同じ外れの道（`draw_miss`）で描いて `Exact` で入れる。描いたあと入力の無効なチャンクを読んでいれば、全体で描き直す（`fallbacks`）。
  - 流し解き：申告した解析の入力が部分の値でキャッシュにもなければ、入力のポートを窓（`STREAM_CHUNKS` = 16 チャンク）ごとに範囲の描画で描いて流れの解析に渡して解き（`AreaStats::presolved`）、結果をこの描画の中の表とキャッシュに入れる（キャッシュの上限が 0 でも、この描画の中は足りる）。入れ子は計画の長さまで。
  - 継ぎはぎ：出力のノードで、`keep = 前の値の有効なチャンク ∩ 要るチャンク − 変わりうるチャンク`、`draw = 要るチャンク − keep`。画像と違い、頼んだ区間の外の前の値のチャンクは持ち越さない（窓を動かすたびに表示の値が伸びないように）。`draw` は集合のまま出力のノードの核へ渡す（区間 `Spans` に直すと 64 個を超えたときに外接の区間へ畳まれ、`keep` のチャンクまで描き直してしまう。上流へ伝える要る範囲は区間で、畳まれても大きくなるだけ）。量子化した出力は、今回描いたチャンクだけに量子化を当て、前の表示の量子化済みのチャンクには当て直さない（TPDF のディザは冪等でない）。当て直さないチャンクと `AreaStats::reused_chunks` は、描いたあとの値で前の値と全チャンネルで実体を共有したもの（`same_chunk`）で決める（共有すると決めたチャンクを描き直していれば、それにも量子化を当てる。M13 段 1 の検証の直し）。長さだけが違う前の値も受け、両方にあって長さが同じチャンクだけを共有する（§12.6）。
  - 音声の出力の値は、頼んだ区間のチャンクだけを持つ（キャッシュに当たった・全体で描いた出力も切る。量子化のない、入力をそのまま出す出力は共有した実体なので切らない。量子化した値は共有した実体でないので、どの出力も頼んだ区間のチャンクだけを量子化して切る）。
  - 流れ（`Engine::stream_audio`）：出力の頼んだ区間（なければ全体）をチャンクに揃え、`STREAM_CHUNKS` チャンクずつの窓を頭から順・重ならずに範囲の描画（前の値なし）で描いて `AudioSink`（`begin` → `feed` → `finish`）に渡し、窓を手放す。量子化した出力は窓ごとに量子化する（乱数は絶対位置なので全体と同じ）。メタデータは最初の窓のもの。持つ量は窓 1 つ（ステレオで 8 MiB）× 生きているノード ＋ 源の LRU で、長さによらない。段 2 の流れの解析・段 3 の保存がこの口に乗る。
  - 確かめ：`tests/audio_region.rs`（E37・E38）、`tests/audio_stream.rs`（E39・E40）、`tests/long_audio.rs`（E41）。
  - M13 段 2：`Engine::analyze_stream(reqs, input) -> AnalysisFan`（流れの解析の扇。`DecodeSink` なので `CodecSet::decode_stream*` に直に渡せる。`finish(mon)` で要求の順の結果）。`audio::stream::StreamEnd`（流れの終わりの長さとメタデータ）。確かめ：`tests/audio_stream.rs`（E35）、`tests/decode_stream.rs`（E42）。
- 要る範囲をノードごとに値のタイルの格子へ広げるので、鎖が長いと描くタイルが増える（24MP の局所の鎖で 1 タイルを頼んで、全ノードで 47 枚）。内部のノードの前の版の部分の値（`Partial`）は使い回さず、キャッシュの `Exact` から描き直す（出力のタイルは、表示の経路（§12.8）が前回の表示から共有する）。
- 実測（M4 Max・release。`tests/bench_region.rs`。キャッシュは空）：24MP の局所の鎖（crop → flip → rotate90 → bilinear 3/4 → convert。出力 4425×2925）で、1 タイル 4.3 ms・1920×1080 の範囲 54.8 ms・全体（ダイジェスト込み）240 ms（3 スレッド。16 スレッドで 3.9・15.0・77 ms）。

### 12.6 変わった範囲

- 2 段で求める（E31）。
  1. 描く前の推論（`Engine::delta(前の計画, 前の入力, 今の計画, 今の入力) -> Delta { nodes, outputs }`）：前後の計画を NodeId で対応させ、ノードごとに変わりうる範囲を保守的に求める（前後を全体で描いた差は、必ずこの範囲に入る）。新しいノード、操作の ID・版、入力のつなぎ、種、持ち上げ、推論した形・入力の形が違えば全体。規則・段・エンジン・元（主の入力のハッシュ。すべての種に入る）が違えば全体。入力の値は指紋で比べる。外す・入れるは `effect` と入力 0 の差の和、引数の違いは `param_change`、上流の違いは各入力ポート `k` を `reach_for(..., k).forward_in` で前へ写した和集合（引数と上流の両方が変われば和。M20 段 2）。持ち上げる操作の範囲は全フレームに広げる。
     - 上流の全体（`All`）を入力の矩形に開いてから写す（位置を写す申告で、広げたキャンバスの縁などを外す）のは、その入力ポートが Indexed8 以外の形のときだけ（ただし `Reach::Empty` はそのポートに一切依らない申告のため空）。前後で形が同じ（`node_delta` が確かめる）Indexed8 以外の値は画素（標本）とメタデータでしか違えないが、Indexed8 はパレットだけが違いうる（パレットは形に現れない）ので、上流の全体を全体のまま運ぶ（上流でパレットだけが変わると、canvas の縁の番号・出力のパレットも変わる）。メタデータの違いは画素の範囲に入れない（`meta_changed` で別に報告する）。
  2. 描いたあとの絞り込み（`delta::refine`）：手元に持っている前の出力の値と今の値のタイルを `Arc::ptr_eq` で比べ、共有したままのタイル（前の値で有効で、同じ実体）を外す（番地を覚えて比べない。前の値がなければ推論のまま）。無効にしたタイルも実体を残す（`Raster::invalidate`）ので、前の値で無効だったタイルは、同じ実体でも共有とみなさない（前回は配信していない）。形・形式・パレット・フレームの位置が違えば全体。
- 音声（M13 段 1）：`refine` はチャンク単位。推論の区間（`All` は全区間に開く。今の長さで切る）に掛かるチャンクのうち、前でも今でも有効で長さが同じ・全チャンネル同じ実体のものを外し、残りのチャンクと推論の区間の重なりを報告する（どちらかで無効なチャンクは推論のまま。表示の外の推論も段 4 の波形の段の部分更新に使う）。ループ点だけの手は `param_change`・`effect` が空なので、標本の報告は空で `meta_changed` が真、継ぎはぎで全チャンクを前の表示と共有する。
- 長さだけが変わる手（M13 段 1。トリムの終わりなど）：同じ操作・同じつなぎで、形の違いが音声の長さだけ（レート・チャンネルが同じ）なら、全体にせずに (a) 自分の尻 [min(旧長さ, 新長さ), max(…))（新しい長さの外にはみ出してよい。縮めたとき、下流の resample が読む位置を含めるため）∪ (b) `Op::audio_length_change(旧引数, 新引数, 旧入力の形, 新入力の形)`（None は全体。gain・mono・set_loop・resample は引数が同じなら空、fade は新旧のフェードアウトの窓の和と引数の変化、trim は始まりが同じなら新旧の終わりの間、normalize は全体）∪ (c) 上流の範囲を前へ写したもの。外したままのノードは入力をそのまま通し、外す・入れるは全体。出力の形も長さだけの違いを受ける。`refine` は今の長さで切って報告する（長さそのものは値の形で分かる）。
- `render_cached` は前回の計画・入力の指紋・出力の値をキャッシュに持ち、結果に `Changed { level, per_output, meta_changed }` を付ける。`OutputChange` は `All`・`Tiles`（フレームごとの変わったタイル。1 辺 `VIEW_TILE`、フレームの画像の座標）・`Samples`（音声の区間）。`meta_changed` は、メタデータ（格子・ピボット・スライス・ループ点など）か、フレームの表示時間・繰り返しが変わったら真。前回がなければ全体。
- 表示の経路（`render_view`。§12.8）は、前回の表示（`View`）を呼び手が持ち、同じ推論と絞り込みで変わったタイルを返す。
- フロントは、変わったタイルだけを `kura://` で取り直す（§12.13）。
- 実測（M4 Max・release。`tests/bench_region.rs`）：4096² の描画（筆 20 本）に筆 1 本を足すと、変わったタイルは 256 のうち 1〜4。推論と絞り込みは p95 0.013 ms。

### 12.7 プレビューの段

- 段 k（0〜3。`MAX_LEVEL`）の値は、等倍の大きさを各軸 ⌈n/2^k⌉ にした近似（24MP の段 2 は 1500×1000、段 3 は 750×500）。縮め方は `resize_smooth` の box（線形光・乗算済み）で、等倍から段ごとに直接作る（`downscale`）。
- ドット絵は常に等倍で描き、拡大は CSS の `image-rendering: pixelated` に任せる。
- 段の選び方（`choose_level(等倍の出力の形, 要る装置の画素, LevelHint)`。純粋な関数）：ドット絵の指定（`LevelHint.pixel_art`。M11 の判定か利用者の指定を呼び手が渡す。エンジンは中身を見て判定しない）・Indexed8・フレームの列・音声・大きさの決まっていない形は 0。ほかは、各軸が要る画素（CSS px × DPR × 拡大率）を下回らない最も粗い段。ドラッグ中は粗い段、止まったら細かい段か段 0 の範囲、といった方針は呼び手（M12）が持つ。
- 段の計画（`Engine::plan_level(等倍の計画, k) -> LevelPlan { plan, seam, seams, fallback }`）：複数入力（`Primary`＋`Fixed`）・0 入力（`image.blank`）・分岐・合流・ダイヤモンド構造を含む任意の画像 DAG を 2 パスで計画する（M20 段 3。§20.3）。出力から到達可能なノードのみを対象とし、パス 1 で有効な `FullOnly` ノード・解析を申告する `ScaledFullAnalysis` の解析入力ポート（`need_ports`）・中間 `Indexed8`／非画像出力ノードとその全祖先を `full_set`（段 0）に入れる。パス 2 で `full_set` 内のノードは等倍のまま共有し（キャッシュの指紋も値も等倍の計画と同じ）、`full_set`（および文書の入力）から段 k 領域へ渡る境界出力ポートごとに共有の縮小ノード（`kura.preview.downscale`。登録表に入れず、`SEAM_NODE = u32::MAX` から降順でユーザーノード予約上限 `MAX_USER_NODE_ID = u32::MAX - 0x10000` 超過の予約帯に割り当て）を高々 1 つだけ挿入し、後ろを、引数を段に縮めて（`Op::preview_params`）段の形で推論し直したノードで描く（全継ぎ目は `LevelPlan::seams`、単一継ぎ目互換補助は `LevelPlan::seam`、計画からは `Plan::seam_node_ids()` で取得できる）。`ScaledFullAnalysis` が段 k 領域で解析を申告するとき、解析は元の等倍ポート（`PlannedNode::need_ports`）に対して計画・解決し（キャッシュ鍵は等倍計画・［自動］と完全共有）、操作の適用（`Op::apply`）は段 k の値で行う。解析キャッシュと継ぎ目縮小が両方当たっている高速パス（`!verify_hits`）では未キャッシュの等倍上流ノードは実行せず、`estimate.rs` でも過大計上しない。種は元の source のまま。大きさが中身で決まる継ぎ目（trim の出力）も、上限の大きさで推論して段にする（縮めた矩形は ⌈n/2^k⌉ に収まる）。Skip の操作の推論が段で通らなければ、そのノードを外す。段 0 を頼んだら等倍の計画の写しを返す。段の計画からは作らない（`Unsupported`）。
- 操作ごとの扱い（`Op::preview`。ほかは既定の `FullOnly`）：

| 操作 | 扱い | 段の引数 |
|---|---|---|
| `image.crop` | Scaled | 始まりは床・終わりは天井で縮め、段の入力に収める |
| `image.flip`・`image.rotate90`・`palette.replace` | Scaled | そのまま |
| `image.canvas` | Scaled | 床・天井で縮める（入力の外に出てよいので収めない） |
| `image.resize` | Scaled | 等倍の出力の ⌈n/2^k⌉ を画素で指す |
| `image.convert` | Indexed8 へは FullOnly、ほかは Scaled | そのまま |
| `meta.set_grid` | Skip | 2^k で割り切れて段の入力に収まれば縮め、そうでなければ消す |
| `meta.set_pivot` | Skip | 偶数への丸めで縮め、段の入力に収める |
| `adjust.*`（M19 段 1 の 7 つ・段 2 の 5 つ） | Scaled | そのまま（位置によらない画素ごとの操作。§19.1） |
| `filter.gaussian_blur`・`filter.unsharp_mask`（M19 段 3） | Scaled | `radius` を `2^k` で割る（下限 0.1 を下回ってよい）。ほかはそのまま |
| `filter.vignette`（M19 段 3） | Scaled | そのまま（正規化座標） |
| `filter.noise`（M19 段 3） | Scaled | `amount` を `2^k` で割る（標準偏差を等倍の box 縮小とそろえる）。`monochrome` はそのまま |
| `image.rotate`（M19 段 4） | Scaled | 角度はそのまま、`lanczos3` は `bilinear` に替える。`0°`・`±180°`（全 `canvas`）と `±90°` `keep`/`expand` は `size: None` を保ち、±90° `crop` と任意角では等倍出力の `⌈n/2^k⌉` を `size` に入れる（既指定 `size` は `⌈n/2^k⌉` に縮める）。§19.5 |
| `adjust.auto_levels`・`adjust.auto_white_balance`（M19 段 5・M20 段 3） | ScaledFullAnalysis | そのまま（パス 1 で解析入力ポートとその祖先を `full_set`［等倍］に保ち、`image.histogram` は等倍ポートで解いて段 k の値へ当てる。ダイヤモンド構造でも境界出力ポートごとに共有 `Downscale` は高々 1 個。§19.3・§20.3） |
| `image.blank`（M20 段 1） | Scaled | `width`・`height` を `⌈n/2^k⌉` に縮める。`format`・`color` はそのまま |
| `layer.blend`（M20 段 1） | Scaled | `offset` を偶数への丸めで `1/2^k` に縮める。`mode`・`opacity` はそのまま |
| `color.convert`（M20 段 6） | Scaled | そのまま（位置によらない画素ごとの色空間変換。§20.6） |
| `image.transform`・`image.perspective`（M24 段 1）・`image.warp`（M24 段 2） | Scaled | 正規化座標・スライダーはそのまま、`lanczos3` は `bilinear` に替える。`image.transform`／`image.warp` は等倍 `expand` 枠から `layer.blend::scale_point` と一貫丸めした隠し `previewBounds` を注入し、`image.warp` は隠し `previewLevel` で全体分割数を段用（32）へ切り替える。`image.perspective` は等倍出力の `⌈n/2^k⌉` を隠し `size` に入れる。§24.1〜§24.3 |
| `image.liquify`（M24 段 3） | Scaled | `strokes` の `Arc` は一切書き換えずに共有したまま、隠し `scaleLevel = level` と `filter = bilinear` のみを $O(1)$ で設定する（ダブ評価時に座標・半径を $2^{-k}$ 縮小）。§24.4 |
| `text.render`（M25 段 1 計画）・`shape.render`（M25 段 2 計画） | Scaled | `Shape::Font` ポートは `plan_level` パス 2 で `Downscale` を挟まず無縮小素通しとし、隠し `scaleLevel = level`（`0..=3`）を設定して等倍外接矩形の `⌈n/2^k⌉` へ直接ベクタラスタライズする。§25.1〜§25.3 |
| `layer.effects`（M25 段 3 計画） | Scaled | `width`/`blur`/`spread`/`choke`/`offsetX`/`offsetY` を $2^{-k}$ 縮小（非ゼロ幅・ぼかしは最小 `1` 維持）し、等倍パディング丸め整合のため入力寸法非依存の隠し `previewPad: Option<[u32; 4]>` を注入する。§25.4 |

- 段 0 に落ちる 4 つの理由（`LevelFallback`。M20 段 3 で `NotLinear` を撤廃。落ちたら等倍の計画の写しと理由を返す）：`NotImage`（出力・境界・後ろの値が量子化なしの 1 枚の画像 1 つでない。複数出力・量子化・フレームの列・音声・フォント［ただし `text.render` への `Shape::Font` 入力ポートはパス 2 で無縮小素通しし段 0 へ落とさない］）・`Indexed`（最終出力または段 k 領域の値が Indexed8。パレットの番号の意味を等倍と同じに保つ。一方、`full_set` 境界にある `Indexed8` スタンプ枝［`palette.replace` 等を含む］が非 `Indexed8` の `layer.blend` 等へ合流する場合は境界の `Downscale` で `Rgba8` に展開し段 0 に落とさない）・`Analysis`（段 k 領域のノードが解析を申告した：`Scaled` が解析を申告した場合や、`ScaledFullAnalysis` が非等倍ポートの解析を申告した場合）・`Infer`（段の形で推論が通らない Scaled / ScaledFullAnalysis の操作、または継ぎ目数上限超過）。今の登録表の操作では、`Analysis`・`Infer` と「Skip の推論が通らなければ外す」道には届かない（`adjust.auto_*` は `ScaledFullAnalysis` でパス 1 により解析入力ポートが等倍に保たれ、crop・canvas・resize・blank・blend は引数を段に縮めて推論が通り、`palette.replace` は中間枝なら `full_set`・最終出力なら `Indexed` に入り、set_grid・set_pivot の段の引数はいつも推論を通る）。M11 以降で操作を足したときのために、試験用の操作で確かめる（`tests/preview.rs` の `fallback_reasons_of_level_nodes`）。
- 指紋：ノードの指紋の段は、そのノードの段（継ぎ目までは 0）。継ぎ目の縮小の値は派生の指紋（§12.2）で、ほかの項目と同じくキャッシュに入る（数え、使った順で追い出す。`register_external` は使わない：外の値にすると、継ぎ目が変わるたびに呼び手が古い縮小を外す（`unregister_external`）手間が要り、外し忘れると数えたまま残る。計画の中のノードなら、`render_cached`・`render_area`・`estimate`・`admit_cached`・`delta` をそのまま使える）。後ろのノードの鍵は等倍の文書の鍵のまま（段の引数は、鍵・段・入力の指紋から決まる）。
- 継ぎ目の縮小が外れたときは、等倍の値の変わったタイル（実体の同一性）から縮め直す段のタイルを `Reach::Resample` で求め、そのタイルだけを縮め直す（全体を縮め直したものとビット単位で同じ。数は `CacheStats::rescaled`）。後ろの引数だけを変えたときは縮め直さない。
- メタデータ：継ぎ目の縮小は格子・ピボット・スライスを倍率で段の座標に写す（割り切れない格子は消す）。Skip の操作（`meta.*`）は画素を描かずに、メタデータを段の座標で書く。段の警告は約束しない（等倍の計画・描画の警告が正。継ぎ目の縮小は警告を出さない）。
- 近似の約束：段の値は、保存・一括・スポイト・解析・ダイジェストに使わない。同じ文書・入力・段なら、スレッドの数によらず同じ値。版をまたいで保つ約束はしない（ゴールデンに入れず、縮め方を変えても操作の版は上げない）。
- 段の値を断る場所：`render`・`render_with_solver`（段の計画は `Unsupported`）、ダイジェストを頼む `render_cached`（`Unsupported`）、`spoit`（`Unsupported`）、段 1 からのノードが解析を申告していて対応する `need_ports` が段 0 でないとき `Internal`（計画の段階で `ScaledFullAnalysis` 以外は `Analysis` に落ちるので、ふつうは来ない）。`render_area` で描いた段の値は由来 `Scaled`。`render_cached` の段の出力は `Value` のまま返るので、保存の道に渡さないのは呼び手の約束（保存・一括は `render` を通す）。
- 近似の程度（`testgen` の Photo 640×424、段 1・2。等倍で描いて縮めたものとの差。設計の「最大の差 2」は、色を混ぜない操作でしか成り立たなかった）：

| 操作 | 最大の差 | PSNR |
|---|---|---|
| flip・rotate90・揃えた crop と canvas・Rgba8 と Rgb8 への変換・box | 0〜1 | — |
| Gray8 への変換 | 5〜6（輝度を符号化された値のまま取るため） | 54 dB |
| bilinear・Lanczos | 11〜19（重みが広く、縮める順で鋭い境の値が変わるため） | 42.5〜48.7 dB |

  E32 のテスト（`preview_approximates`）の上限は、最大の差 2・8・16・32（`image.rotate` の `crop/bilinear` は 36、`adjust.auto_levels` は 32［実測 16〜23・PSNR 48.0〜53.2 dB］、`adjust.auto_white_balance` は 16［実測 11〜13・PSNR 54.3〜54.6 dB］）と PSNR 40 dB 以上。`image.rotate` の全キャンバス（透明な外を含む `keep`/`expand` と段 1 以上で `bilinear` に替わる `lanczos3`）は `preview_rotate_approximates` で乗算済み RGB＋α を検査する（`crop/lanczos3` は差 40・PSNR 39 dB 以上、ほかは差 32〜36・PSNR 40〜45 dB 以上。§19.10）。
- 実測（M4 Max・release。`tests/bench_preview.rs`。3／4／16 スレッドの p50）：24MP を段 2 に縮める継ぎ目は 62.0／47.0／16.7 ms（段 1 は 93.4／70.6／22.9、段 3 は 56.0／54.5／29.5 ms）で、継ぎ目が変わったときだけかかる。24MP に描いてから段 2 で描く鎖に筆 1 本（500 点・8px）を足すと、9.6／9.5／9.3 ms（compile 込み。毎回、変わったタイルだけを縮め直した）。

### 12.8 エディタの表示の経路

- `Engine::render_view(plan, inputs, cache, &ViewRequest { output, area, focus }, prev: Option<&View>, mon) -> ViewRender { view, changed, meta_changed, inferred, warnings, stats, area }`（`render/view.rs`）：エディタが 1 手ごとに呼ぶ表示の道。
  - `area` は表示する範囲（キャンバスの座標。全体は `Area::All`。`ViewRequest::whole`）、`focus` は編集中のノード（その入力と出力を固定する。`RenderOptions.focus` と同じ）。
  - `View` は今回の表示（出力・計画・入力の（指紋, 元）・表示の値。`Plan` とタイルの `Arc` を共有して持つ）で、次の `render_view` の `prev` に渡す。入力の値は持たない（推論は入力を指紋と元で比べるので、`render_cached` の前回と同じく（指紋, 元）だけを持つ。入力を差し替えて手放せば、古い値は前回の表示に残らない。`tests/view.rs` の `view_keeps_only_the_input_stamps`）。キャッシュの外で持ち、容量に数えない（`render_cached` の前回の出力と同じ扱い。タイルの多くはキャッシュの項目と実体を共有する）。表示の値から `&Value` は取れない（保存の道に渡さないため。由来 `Exact` のときだけ `exact()` で取れる）ので、ふつうの 1 手の表示（由来 `Patched`・`Partial`・`Scaled`）は `register_external` で数えることもできない（§12.10 の数えないもの）。`ViewRender` は、`changed`（`OutputChange`。前回がなければ `All`）・`meta_changed`（前回がなければ真）・`inferred`（推論した変わりうる範囲）・警告・`stats`（この描画の `CacheStats`）・`area`（`AreaStats`）を返す。
  - 描けなければ（誤り・中止）前回の表示はそのまま使える（キャッシュには描き終えたノードの値が残る）。別のエンジンの計画・キャッシュは `Internal`。
- 流れ：
  1. 推論：前回の表示の計画・入力から今の計画・入力への `Engine::delta`（§12.6）の、表示する出力の範囲。
  2. 描画：`render_area`（§12.5）を、範囲 = 表示する範囲、`Base { value: 前回の表示の値, changed: 推論 }` で呼ぶ。出力のノードは、表示する範囲のタイルのうち推論に掛かるものと前回の値で無効なものだけを描き、ほかは前回の値のタイルを共有する（継ぎはぎ。由来 `Patched`）。前回の値で有効なタイルのうち推論に掛からないものは、表示する範囲の外でも持ち越し、推論に掛かるものは無効にする。
     - 範囲を「変わった範囲」にしないのは、継ぎはぎが「要る範囲のうち、前の値で有効かつ推論の外のタイル」を共有する作りで、要る範囲を変わった範囲にすると共有するタイルが 0 になり、継ぎはぎされないため（`tests/delta.rs` と同じ使い方）。
  3. 報告：`refine(前回の表示の値, 今回の値, 推論 ∪ 前回は無効で今回は有効なタイル)`（§12.6）で、変わったタイル（`VIEW_TILE`）の一覧を作る。`meta_changed` はメタデータ・フレームの表示時間・繰り返しを比べる。
- 値の約束：表示する範囲のタイルは、`render` の同じタイルとビット単位で同じ（範囲の描画と継ぎはぎの約束。推論は保守的）。表示の値の由来は `Patched`・`Partial`・`Scaled`（段の計画）で、配信にだけ使う（継ぎはぎをせずに全体を描いたときだけ `Exact`）。保存・一括・解析・スポイト・ダイジェストは `render`・`render_cached`・`spoit` で。警告は `render_area` と同じ（描いたノードと当たったノードの分。全体の警告は `render_cached` が正）。
- 変わったタイルの一覧：表示する範囲の中で中身の変わったタイルを必ず含み、推論の範囲と「前回は無効で今回描いたタイル」（表示する範囲を広げた・動かした分）の中にある。描き直したタイルは新しい実体なので、中身が同じでも報告する（多めに出ることがある。中身で比べ直すことはしない）。前回の表示の値で無効だったタイルは、今回同じ実体（入力のタイルの通り抜け・キャッシュの当たり）で有効になっても報告する（無効にしたタイルも実体を残すので、実体だけでは共有とみなせない。§12.6 の絞り込み）。推論に掛かって無効にした、表示する範囲の外のタイルも報告に入る。形・形式・パレット・フレームの位置が違えば `All`。
- 配信の口（M12 が kura:// でタイル・メタデータを出すのに使う）：`View::value()` の `PartialValue` から、読むだけの口で取る。`format`（画素の形式）・`palette`（Indexed8 のパレット。`tile`・`read_rect` が返すパレットの番号を色にする）・`image_meta`（格子・ピボット・スライス・タグなど。キャンバスの座標）・`audio_meta`（ループ点・マーカーなど）・`frame_duration_ms(frame)`・`loop_count`、画素は `tile`・`read_rect`、有効なタイルは `valid`・`covers`。どれも保存の道に渡せる `&Value` は返さない。音声（M13 段 1）は `audio_valid`（有効なチャンクの番号の集合 `ChunkSet`。区間にすると 64 個を超えて畳まれ、無効なチャンクまで有効と報告するので集合で返す。区間は `render::audio::chunk_spans`）・`audio_read(ch, start, out)`（描いていない区間は `Internal`）・`audio_chunk(ch, k)`（写さずに配信）・`shares_audio_chunk`（テスト用）・`resident_bytes`（持ち続ける分。段 4 でエディタが `CacheLease::extra` に数える。§12.10）で取る。音声の表示の範囲は段 4 の `audio::view_area`（下の「音声のエディタの表示」：短い音声は全体、長い音声は `spans` だけで、`visible` は描く範囲に入れない）で、表示の値は頼んだ範囲のチャンクだけを持つ（持ち越さない。§12.5）。頼んだ区間の外の PCM は `/edit/{s}/{rev}/pcm` では配らず（404）、フロントが `spans` に入れて頼み直す。セッションが区間の外を `render_area`（前の値なし）で描くのはゼロ交差（`edit_snap`）だけ。`changed` は `Samples(区間)` で、波形の段の部分更新に使う（§11.4。表示の外は流れで描く）。確かめ：`tests/view.rs` の `view_values_expose_what_delivery_needs`（継ぎはぎ・範囲だけの表示でも `render` の値と同じものが取れる）。
- **音声のエディタの表示**（M13 段 4。kura-core の `edit::editor::audio`。IPC は docs/architecture.md §3、セッションは §12.12）：ビューポートと表示の結果は種類の和にした（`Viewport::{Image, Audio}`・`ViewInfo::{Image, Audio}`。IPC の `EditViewportDto`・`EditViewDto` は `type` で分ける。種類の合わない要求は断らず、音声のエディタへの画像の要求は同じ操作中・編集中のノードの既定の音声の要求、画像のエディタへの音声の要求は全体の要求に読み替える）。音声のビューポートは `{ visible, spans, interacting, focus, work }`（区間は出力のフレーム）。
  - **表示の範囲**（`audio::view_area`）：出力の値（frames × ch × 4）が `WHOLE_VIEW_BYTES`（32 MiB。48 kHz ステレオで約 87 秒）以下なら `Area::All`（全体を描くと中間のノードも `Exact` でキャッシュに入り、PCM・波形の段・計りがすべて手の中で済む）。それより長ければ、`spans`（`MAX_VIEW_SPANS` = 4 つまで。先のものほど優先）を頼んだ順にチャンクに揃えて足し、`MAX_VIEW_CHUNKS`（48。ステレオで 24 MiB）で切る（重なりは 1 度だけ数え、長さで切る）。空なら `Area::Empty`（メタデータと変わった区間は空の範囲でも得られる）。`visible` は描く範囲に入れない（60 分を引いて見ているときに全体を描かないため。フロントは PCM で描く拡大と試聴の先読みの区間を `spans` に入れる）。段は 0。
  - **描く**：見積もりは `EstimateSpec::new(0).all_inputs(…, Source::Held).area(output, 範囲)`、確保は `admit_preview`。`render_view` のあと `AreaStats::fallbacks` が 0 でなければ警告をログに出す（音声で全体に落ちるのは申告の誤り。E37 が見張る）。
  - **表示の情報**（`AudioViewInfo`）：`rate`・`channels`・`frames`・`loop`・`markers`（今の出力。ループ・マーカーは範囲の描画でも全体のメタデータ）、`samplesId`（`Engine::fingerprints` の出力のポートの指紋の先頭 8 バイトの 16 進。量子化を含み、同じ標本なら同じで、取り消しで戻る。PCM の kura チャンクのデコーダと計りの結果の鍵に使う）、`changed`（`All` か出力のフレームの区間の列。`OutputChange::Samples` をそのまま区間にし、画像のタイルの報告は念のため `All`。空なら変わっていない。表示の外の推論も入る）・`metaChanged`、`valid`（公開した表示の値の有効なチャンクを、畳まずに続いた区間にまとめたもの。`chunk_spans` は 64 区間を超えると外接に畳むので使わない。`/edit/{s}/{rev}/pcm` で取れる所）、`sourceMap`・`nodes`（下）、`peaks`・`loudness`・`work`・`workStalled`（§12.12）、警告・描いたノードの数・時間。手を当てていない長い音声は出力が遅延の入力そのもの（チャンクはどれも源の参照で有効）なので、`valid` は全体になる（PCM は源から読める）。
  - **元への写しとノードの印**（`audio::timeline`・`audio::handles`。純粋な関数）：`Plan::time_chain` の連鎖を順（`forward`・`forward_end`）・逆（`backward`・`backward_end`）に写す。区間の終わりは `_end`。`Rate` の往復は丸めの分（from/(2·to) + 1/2 フレーム）までずれうる。`sourceMap` は出力のフレームを元（入力 0）へ写す区分の列（`{ outStart, outEnd, inStart, inRate, outRate }`。意味は `in = inStart + round_half_even((out − outStart) × inRate / outRate)`。入力の [0, n) の 1 区分から始め、`Segments` で切って平行移動し、`Rate` で端を写して比を掛ける。`Unknown`・`Reset` があれば null で、フロントは聞き比べを出さない。ふつうは 1 区分）。`nodes` は連鎖のノード（入力 → 出力の順）ごとの `{ id, op, enabled, inRate, inFrames, marks }`（入力 0 のレートと長さは、引数の欄で時間と標本を変換するのに使う）。`marks` は今の文書（仮の値を含む）の引数を、そのノードより下流の写しで出力のフレームにしたもの：
    - `audio.trim` は `{ start, end }`（end が null なら入力の長さ）。自分の写しは当てない（切り詰めの道具はこのノードを仮に外して入力を出している間に枠を出すため）。
    - `audio.fade` は `{ inStart, inEnd, outStart, outEnd }`。三角（ハンドル）の位置の `inEnd`・`outStart` は、`fadeIn` を入力の長さで切って `forward_end`、`inFrames − fadeOut` を `forward` で写す（長さ 0・写せなければ null）。`inStart`・`outEnd` は曲線を引く見かけの始まり・終わりで、フェードの区間（フェードインは入力の `[0, fadeIn)`、フェードアウトは `[inFrames − fadeOut, inFrames)`）の出力に写る部分の写し（`Segments` の区分のずらしと `Rate` の比を重ねた 1 本の直線）を延ばして、入力の 0・入力の終わりを写した出力のフレーム（`timeline::forward_line`。有理数のまま重ね、最後に 1 回 round half even。符号つきで、下流で頭を切られていれば負、終わりを切られていれば出力の長さより後）。下流がなければ 0・入力の長さ。対になる三角が null のとき、区間の出力に写る部分が 2 つ以上の区分にかかる（継ぎ目）とき、写しが分からない（`Unknown`・`Reset`・あふれ）ときは null で、フロントは曲線を描かず三角だけを出す。手（`Step::Handle`）の写し方は三角の位置だけを使い、見かけの位置は表示だけ。
    - `audio.set_loop` は `{ start, end }`（ループがなければ印なし）。
    - 下流に写せない写しがあれば印は null（フロントは枠を出さず、引数パネルで直すよう知らせる）。ほかの操作は null。
- 前回の表示を使わない場合：前回が別の出力なら使わない（前回がないのと同じ。`changed` は `All`）。推論が誤りになる計画（申告が引数を読めないなど）は、推論を `All` にする。段・エンジン・元が前回と違えば、`delta` が `All` を返して共有するタイルがなくなり、表示する範囲を描き直す（形が違えば報告も `All`）。
- 範囲の描画を持たないノード（描画・塗りつぶし・`trim_alpha`・Indexed8 への `convert` など）は、`render_cached` の外れの道と同じに描く（キャッシュの当たり・差分の適用・申告した解析のキャッシュ・由来 `Exact` で入れる。§12.5）。筆を足すと、描画のノードは前の出力に足した分だけを描き（差分の適用）、後ろの範囲を持つノード（最近傍・canvas・convert など）は変わったタイルだけを描く。等倍の全体の値は作らない。
- 段の計画：計画は等倍のほか、プレビューの段の計画（`plan_level`。§12.7）でもよい。継ぎ目の縮小は範囲の描画を持つ（`Reach::Resample`）ので、局所の変更では要るタイルだけを縮める（その値はキャッシュに入れず、`CacheStats::rescaled` も増えない）。全体が要るときは、`render_cached` と同じ外れの道（等倍の値の変わったタイルだけを縮め直す。§12.7）を通る。段を替えると全体を描き、報告は `All`。
- 1 手の流れ（「エンジンの中」。§16）：
  1. 手を当てる（`EditSession::preview`・`commit`。§12.12）→ 前の計画を渡して `compile_snapshot`（§12.4）→ 写真は `choose_level` と `plan_level`（§12.7）。
  2. 確保（`admit_cached`。表示する計画（段の計画）で。待たない。§12.10）。確保だけはプールの外（プレビューの輪のスレッド）で行い、1 と 3 はプレビューのプールの中で行う（§12.11）。
  3. `render_view`。
  4. `settle` で確保を戻す。
- フロント（M12）は、表示する範囲（ビューポート。キャンバスの座標）を `ViewRequest.area` で渡し、`changed` のタイルだけを `kura://` で取り直す（§12.13）。前回の表示（`View`）は Rust の側で持つ（値を IPC で送らない）。
- `render_cached`（等倍の全体）は、照合のダイジェスト（NFR-16）の道として残る。ベンチ（`testing::bench::path::EditorPath`）は、NFR-11・12 を表示の経路（`show`・`render_preview`。表示する範囲は出力の全体）で測り、NFR-16 は同じエディタの経路で等倍の全体を描いたダイジェスト（`digests`）で照らす（§16.1）。
- テスト（`tests/view.rs`。E21・E31）：ランダムな文書・手の列（1 手、構造の手、2〜3 手をまとめたもの、入力の値だけの変更。§17 の E31）で表示する範囲もときどき動かし、キャッシュの上限 0・1 MiB・1 GiB で、有効なタイルが `render` と同じ・報告が前後の差を含む・全体での描き直しと前の値なしの描き直しが 0 回・警告が全体の描画の部分列（`view_equals_render_on_random_edit_sequences`。段 10 の検証で報告の抜けを見つけた種でも回す：`view_equals_render_on_found_seeds`）。Indexed8 の上流でパレットだけが変わり、後ろに canvas（広げる）・反転・最近傍が続いても、描けて値が `render` と同じで報告が全体（`view_handles_palette_changes_upstream`）。筆のあとに最近傍・canvas・convert が続く鎖と上流に塗りつぶしのある鎖で、筆は差分の適用で描かれ、後ろの範囲を持つノードは継ぎはぎになり、1・3・16 スレッドで報告も同じ。手を 2 つ当ててから描く（間の表示を飛ばす）手順も照らす（`view_redraws_only_changed_tiles_after_strokes`）。段 1・2 の計画で値が段の計画の全体の描画と同じで、段を替えると `All`（`view_at_levels_equals_the_level_render`）。表示する範囲を動かすと、新しく見えたタイルだけを描いて報告する（`view_follows_a_moving_viewport`）。
- 実測（§16.2）：筆のあとに最近傍 ×4 が続く文書（1024² → 4096²）の 8px の筆 1 本は、`render_cached` で等倍の全体を描くと p95 18〜19 ms、表示の経路で 1.9〜2.2 ms。描く最近傍のタイルは筆 1 本あたり平均 19 枚・最大 35 枚（paint の変わる範囲を 1 つの外接矩形にしていたときは 25・60 枚。§7.1）。
- 残したこと：報告するタイルは、描き直したタイルを中身によらず数えるので多め。`render_area` は内部のノードの `Partial` の値を使い回さない（§12.5）。

### 12.9 予約

- `monitor::Latest`：要求ごとに世代の番号（1 から増える）を払い出し（`issue(親)` → `Ticket`）、`supersede(g)` で g より古い世代の描画を止める（床。下がらない）。`Ticket` は `Monitor` で、世代が床より古くなるか、親（ジョブ・エディタを閉じるときの中止）が中止を頼めば止まり、進捗は親へ流す。時刻を使わない。
- 止められた描画は `Canceled` になり、キャッシュは汚れない（E24）。古い描画を止めるか、描き終えるのを待って最新を描くか（合流）の方針は、呼び手（M12 のエディタ）が持つ。

### 12.10 メモリの予算

- 1 つの予算（`budget::MemoryBudget`。バイトの重みのセマフォ）を、エディタ（対話。`Class::Interactive`）と一括（保存・一括加工のジョブ。`Class::Bulk`）で分け合う。macOS では大きな確保も失敗しない（1000 GiB の `try_reserve` が通る）ので、確保の失敗では予算を守れない。描く前の見積もりで確保し、確保した分（`Lease`）は落とすと返す（鍵が毒されていても返す）。
- 予算の既定は min(物理メモリ/4, 4 GiB)（`default_total`）。物理メモリは呼び手（kura-mac の `physical_memory`）が渡し、分からなければ 2 GiB。
- 振る舞い（ユーザーの決定：取り置き＋一括だけ待つ）：
  - 予算の全体を超える要求は、計画の段階（見積もり）で `Limit`。操作は 1 つも動かない（E25）。
  - 収まる要求なら、一括は描く前に確保を待つ（中止できる）。待つ順は来た順で、先に待っている一括（下の駐車したものを除く）を追い越さない（来た順と駐車は段 10 で決めた細部）。
  - エディタは待たない：今すぐ確保できなければ、キャッシュの固定していないものを古い順に追い出してもう一度、それでも足りなければ `Limit`。待っている一括を追い越してよい。
  - エディタを開いている間は min(1 GiB, 予算/2)（`default_reserved`）を取り置き（`set_reserved`）、一括は「予算 − max(取り置き, 対話の使用量)」までを使う。それを超える一括の要求は `Limit` にせず、収まるまで待つ（取り置きかエディタのキャッシュの確保のほうで超えるなら、エディタを閉じるまで）。取り置きは呼び手が決める。
  - 駐車：「予算 − max(取り置き, 持ち続ける対話)」を超える一括の要求（今の取り置きとエディタのキャッシュの確保のもとでは通りえないもの）は、待ちの列に残したまま先頭の判定から外し、後ろの収まる一括（エディタを開いたままの保存など）を塞がない（待つ確保 `acquire` も、待たない `try_acquire`・`try_grow_to` の「追い越さない」の判定も、駐車していない待ちだけを見る）。持ち続ける対話は手の合間も持つ対話の確保で、`CacheLease` が `settle`（開くときも）のたびに確保の全体を `Lease::set_standing` で申告する（入力と固定した値でキャッシュの上限を超えると、取り置きを超えうる）。描く間だけ伸ばす分（`admit_cached` のピーク）とプレビューの確保は入れない（すぐ返るので、それで駐車させると大きな一括が追い越され続ける。描く間に来た「予算 − 対話の使用量」を超える一括は、駐車せずに来た順で待ち、`settle` のあとに判定し直す）。取り置きか持ち続ける対話が下がる（エディタを閉じる）と駐車でなくなり、来た順の位置のまま先頭の判定に戻る（後から来た一括は、今すぐ収まってもそれを追い越さない）。駐車している間も中止できる。
  - `Usage`（全体・対話・一括・取り置き・持ち続ける対話 `standing`・待っている数（駐車したものを含む）・駐車している数 `parked`）は、ジョブの表示（予算を待っている理由。駐車はエディタを閉じるまで通らない）に使う。
- 数えるもの：デコードした元の値（一括は見積もりに入れ、エディタは `NodeCache::register_external` で数えて `CacheLease` が覆う）、キャッシュ（`CacheLease` が上限と今の大きさの大きいほうを覆う）、描く間の値と作業領域、書き出しの作業領域と書いたバイト列。
- 数えないもの：タイル・ブロック 1 つぶんの一時の領域、スレッドのスタック、計画・文書・セッションの履歴（履歴は `HistoryLimits` で別に抑える。予算には数えないが、NFR-17 の判定の実測には文書・履歴も入る：基準は実行の場を作るだけの子で、文書を開いたエディタの子との差を測る）。前回の表示（`View`。§12.8）と `render_cached` の前回の出力は、キャッシュの外で持ち、数えない（どちらも入力は（指紋, 元）だけで、入力の値は保たない。出力・表示の値のタイルの多くはキャッシュの項目と実体を共有する。表示の値からは由来 `Exact` のときのほか `&Value` を取れないので、`register_external` にも渡せない。音声のエディタは公開した表示を `CacheLease::extra` で数える。下の「音声のエディタの持ち続ける分」）。配信のために全体の値（`render_cached` の出力・`exact()` で取り出せる値）をキャッシュから追い出したあとも持つなら、M12 が `register_external` で数え、入れ替えるときに `unregister_external` で外す。
- NFR-07 とは別に数える（ユーザーの決定）：NFR-07 はライブラリの表示の分。編集の値とキャッシュは NFR-17 の予算で数え、エディタを閉じたら捨てる。
- M11 の使い手（kura-core。M11 の決定 2・8）：エディタのほかに、解析・サムネイル・試聴の PCM・アニメの帯が、ライブラリごとの同じ予算とプール（§12.11）を使う。
  - 解析のジョブとエンジンの道のサムネイルは一括（`Class::Bulk`）。どちらもジョブのスレッド（プールの外）で形を読んで見積もり、確保を待ってから一括のプールの中で読む・描く。ジョブが動いている間のメモリは NFR-07 の外として別に記録する（NFR-07 は表示の分）。
  - M13 段 2：音声の解析は流して解き、見積もり（kura-core の `analysis::job::estimate_stream`）は 実際に読む段のデコーダの流れの作業領域（`CodecSet::stage_stream_work_bytes`：その段の `stream_work_bytes` ＋ 読み手が音声でない部分で持つ量 `held_bytes`）＋ 窓の作業列（min(長さ, 16 チャンク) × チャンネル × 4）× 2 ＋ 要求ごとの結果の見積もり ＋ `PcmTreeDigest::work_bytes`（一括のプールの仕事の数ぶん）。長さによらない（伸びるのは波形の段の結果と、埋め込みの画像などファイルの中身で決まる保持の量だけ）。形は段の順に読み（`CodecSet::shape_path_staged`）、段ごとにその段で形を読む分（ファイル全体を読む段（MP3・AudioToolbox）は長さ、symphonia の段は保持の量）を確保し直してから読む。流して読む段が `Unsupported` を返せば、次の段で形を読み直し、その段の見積もりで確保し直して解き直す（M13 段 2 の検証の直し：段の最大で数えると、アプリの組では WAV・AIFF に後ろの段の AudioToolbox のファイルの長さが入り、Limits の中の長い WAV・AIFF が `too_large` になっていた）。`too_large` は `Limits` を超えるときと、見積もりが 1 件の上限を超えるとき（多チャンネルの窓・埋め込みの巨大な画像など）だけ。作業用の PCM を作る段（段 3）は、計画なしの見積もり（デコーダの流れ ＋ 窓 ＋ ダイジェスト ＋ 書き手の 1 MiB）で確保する。
  - サムネイル（`media::engine_thumbs`）：同時の確保は 256 MiB まで（`INFLIGHT_CAP`）。見積もりの和がこれに収まるように小分けにし、小分けごとに確保する。1 件で超えるものは 1 件だけの小分けにする（予算の全体を超えれば確保で `Limit`）。値が 1 GiB（`VALUE_CAP`）を超えるもの・`Limit`・読めないものは、画像なら ImageIO の道へ回し、3D は種類の絵にする。
  - 解析（`analysis::job`）：1 件の見積もりが min(予算/2, 1 GiB)（`ITEM_CAP`）を超えるものは、確保せずに失敗（`too_large`）にする。画像の見積もりは値の 2 倍 ＋ デコーダの作業領域。音声は値を持たずに流して解き、見積もりは上の M13 段 2 の流れの見積もり（長さによらない。docs/requirements.md の「解析の長さの範囲」）。
  - 試聴の PCM（`/pcm`）とアニメの帯（`item_anim_get`）は対話（`Class::Interactive`）で、待たない（`try_acquire`）。利用者がその場で待つ短い表示の用意なのでジョブにしない（直接読めない形式の長い音声の作業用のファイル（§9.11。60 分で約 3 秒）も、エディタの元の読みと同じくジョブにしない。architecture.md §4・ADR-178。ジョブの中止の代わりに、試聴の作り途中はライブラリを閉じる・切り替えるときの中止の印（`EngineServices::closing`。M13 段 7）で止まり、作る間の確保も返る）。空いていなければ PCM は 503、帯は `Busy`。予算の全体を超える帯は `TooLarge`。読む・組むのはプレビューのプール。PCM は読んだ値を 1 件だけ覚え、その間は確保を持つ（60 秒使わなければ捨てる）。
- 確保器（M11。ADR-163）：アプリと kura-devtools は、1 MiB 以上の確保を `mmap` で取り `munmap` ですぐ OS へ返す `kura_mac::ReturningAllocator` を `#[global_allocator]` にした（libmalloc の large cache が解析・サムネイルのあとも空の領域を 445 MB 抱え、NFR-07 に戻らなかったため。`MallocLargeCache` は文書にない設定なので使わない）。下の段 10 の実測と見積もりの式（持ち越し）は libmalloc のときのもので、式は変えていない。
- 見積もり（`Engine::estimate`）：描かない純粋な関数。ヘッダから読んだ形で compile した計画で、読む前に呼べる。条件（`EstimateSpec`）は、入力の来し方（`Source::Held`（予算の外で数えている値。エディタの入力）・`Memory`・`Decode { codecs, format }`・`Decoder { decoder, format }`）、読む入力のファイルの長さ（`lens`。`EstimateSpec::input_len`。分かるものだけ）、書き出し（`Sink::Encode`・`Encoder`）、並列の数（`Work::total` に渡す）、ダイジェストを取るか。段ごとの量は、その段で生きている値と作業領域の最大。
  - 読む：読み終えた入力 ＋ 読んでいる入力の値 ＋ max(デコーダの作業領域（§9.9。ファイルの長さがあれば `Decoder::file_work_bytes`：ファイル全体を読んで持つ aseprite は長さを足す。なければ `Decoder::work_bytes`）, 読み取りの記録のダイジェストの帯)。
  - 描く：入力 ＋ 生きている途中の値（最後の使い手のあとで落ちる）＋ 今のノードの出力 ＋ 作業領域（`Op::work_bytes` の `Work::total(並列の数)`。持ち上げたノードはフレームの形で求める）＋ 申告した解析の結果（`estimate().bytes`）。量子化した値とダイジェストの帯（min(値, 4 MiB)）もここで数える。
  - 書く：入力 ＋ 出力 ＋ エンコーダの作業領域 ＋ 書いたバイト列（値の 1 倍までとみなす）。
  - 外したノードと、入力をそのまま返す出力は、元と同じ実体として数え直さない。キャッシュに当たるノードと量子化した出力は 0（描かない）。ほかは共有を見ずに新しい値として数える（多めに見積もる側）。
- 範囲の描画の見積もり（M13 段 1。`EstimateSpec::area(output, area)`）：範囲の描画と同じ後ろからの走査（`region_needs`）を値なしで行い、要らないノードは 0、範囲を持つ音声のノードは描くチャンクの長さの和 × チャンネル × 4、全体で描く音声のノードと画像は全体（保守的なまま）で数える。量子化した出力は、量子化した全体がキャッシュに当たらなければ、頼んだ区間のチャンクの長さの和 × チャンネル × 4 を新しい値として数える（出力がどこから来ても：入力をそのまま出す出力・外したノードだけの鎖・キャッシュに当たった出力のノードも。§12.5）。申告した解析がキャッシュになく入力が部分の値になるノード（入力の値が完全になるかは範囲の描画と同じ判定：すべてのチャンクが要り入力がどれも完全な範囲を持つノードは全体で描くので完全）は、入力のポートを窓（`STREAM_CHUNKS`）ごとに描く間の、どの窓でも超えない最大（下の流れの見積もりと同じ数え方）＋ 解析の結果を、核で描く間の量との大きいほうに数える（流し解きは核で描く前に終わる）。`CacheProbe` で当たりと解析のキャッシュ（`contains_analysis`）を引く。遅延の源の入力は `Source::Held`（源の LRU の上限は `register_external` でキャッシュが数える）。流れ（`stream_audio`）の前の確保は `EstimateSpec::stream(output)` を使う：窓 0 の区間だけの見積もりは窓ごとの最大ではない（縮めるリサンプルでは、左端が 0 で切れる窓 0 より、チャンクの境をまたぐ間の窓のほうが上流の範囲を持つノードごとに 1 チャンク × チャンネル多く掛かる。48 kHz → 44.1 kHz のステレオで 512 KiB）。そこで、窓が 3 つまでなら全部の窓、4 つ以上なら窓 0 と最後の窓をそのまま、間の窓（長さが同じで、チャンクへの揃い方だけが違う）は窓 1 を、出力のノードのほかの要る区間をチャンクに揃えたうえで両側へ 1 チャンク広げて数え（揃い方の違いはノードごとに 1 チャンクまでで、広げた区間は上流へも長い区間として伝わる）、その最大をとる（M13 段 1 の検証の直し。`tests/budget.rs` の `stream_estimate_covers_every_window`）。`render_all_work` は「出力の 1 チャンネル分」から並列の仕事（チャンク 1 つ）ごとの核の作業列に下げた。音声の表示の値は頼んだ区間の分（10 秒のステレオで約 4.5 MiB）に限られ、描く間は見積もりで覆う。
- 流して書く見積もり（M13 段 3）：`EstimateSpec::stream(output)` で流す出力を書き出す（`outputs`）なら、書く段を「窓の出力（描く段の残り）＋ エンコーダの `stream_work_bytes` ＋ 値のダイジェスト（`PcmTreeDigest::work_bytes`）」で数え、書いたバイト列（ファイルへ出す）は数えない。`MemoryEstimate::stream_passes` はエンコーダの `stream_passes`（進捗の重み。流して書かなければ 0）。遅延の入力は `Source::Lazy { resident }`（値は数えず、源の LRU の上限を読む・描く・書く段のどれにも足す。読む段の作業領域は 0）。作業用の PCM を作る段は計画なしの見積もり（kura-core の `work_pcm::ensure_estimate`：実際に読む段の `stage_stream_work_bytes` ＋ 窓 ＋ ダイジェスト ＋ 書き手 1 MiB）で一括の予算を確保する。60 分の 48 kHz ステレオの trim → fade → normalize → gain の見積もり（3 スレッド・LRU 64 MiB）は WAV 108・FLAC 133・ogg 164 MiB（16 スレッドで 123・148・179 MiB）で、長さによらない（3 時間は normalize の計測の結果の分だけ増える。E25・E44）。mem_smoke `audio-60min-save` の実測は WAV 168・FLAC 170〜221・ogg 234 MiB（負荷で揺れる）で、見積もり × 1.25 ＋ 4 MiB を上回った：音声のチャンク（1 チャンネル 256 KiB）は確保器が返す大きさ（1 MiB）より小さく、libmalloc がスレッドごとに抱える。判定は暫定で N ＝ LRU ＋ 192 MiB・見積もり × 1.25 ＋ 4 MiB ＋ 96 MiB にした。段 7 で、アプリと同じ libmalloc の設定（下の「1 MiB 未満の確保を返させる設定」。ADR-183）で測るようにして、WAV 25.4・FLAC 25.5・ogg 34.5 MiB に下がったので、判定を N ＝ LRU ＋ 128 MiB・見積もり × 1.25 ＋ 4 MiB に戻した。
- ピーク ＝ max(読む, 描く ＋ 読む持ち越し, 書く ＋ 読む持ち越し ＋ 描く持ち越し)。読む持ち越しは読む段の作業領域（値を除く）の和、描く持ち越しは描く段の最大から描き終えて残る値を引いた分（書くときだけ数える）。macOS のアロケータ（large cache）は、返した大きな領域を手元に置き、ほかの大きさ・ほかのスレッドの確保には使い回さない（段の中では使い回す）ため。下の表で、段の最大だけで見積もると 1〜3・6 行目で実測が見積もりを 27〜54% 上回り、この式では実測の 1.09〜1.43 倍になった（形からは見分けられないベースラインの JPEG の 4 行目は 1.97 倍）。
- 照らし：
  - 一括（`Engine::admit`）：見積もりのピークが予算の全体を超えれば、何も確保せずに `Limit`。収まれば `acquire` で待つ（中止で `Canceled`。使用量は変えない）。返した `Admission` を描き終えるまで持つ。
  - エディタ（`Engine::admit_cached` と `CacheLease`）：開くとき `CacheLease::open(予算, キャッシュ, 望む上限)` でキャッシュの分を対話で確保する（空いていなければ、空いている分まで上限を下げる）。描くたびに、キャッシュの当たりを引いて見積もり、確保を「キャッシュの分 ＋ ピーク」まで待たずに伸ばす。伸ばせなければ、固定していないものを追い出して上限を下げ、見積もり直してもう一度（通ったら、確保を「下げた上限の分 ＋ ピーク」に合わせる）。追い出せるものがなくなっても足りなければ `Limit`（追い出した値は戻らないが、キャッシュの上限と確保は呼ぶ前のままに戻す。Limit のあとに `settle` を呼ばなくても、上限が下がったまま残らない。追い出したあとの見積もりが予算の全体を超えたときも同じ。最初の見積もりが予算の全体を超えるときは、何も変えずに `Limit`）。描いたあとは `settle` で伸ばした分を返し、予算が空いていれば上限を望む量に戻して、戻した確保を持ち続ける対話として申告する（上の駐車の条件）。
- 流れ：エディタは `register_external`（入力。替えるときは `unregister_external` で外す）→ `CacheLease::open` →（手ごとに）`admit_cached`（表示する計画で）→ `render_view`（§12.8）か `render_cached` → `settle`。一括は、ヘッダから compile → `admit`（プールの外。読むファイルの長さが分かれば `input_len` で渡す）→ 一括のプールで読み・描き・書き → 確保を落とす。kura-core の `EngineRuntime::admit_bulk`・`open_cache`・`admit_preview` が同じ流れで、並列の数はそれぞれのプールのスレッドの数。
- 判定の式（NFR-17。§16）：子プロセスの peak memory footprint − 基準（実行の場を作るだけの子。保存のケースはアプリのコーデックの組も作る子。文書・セッションの履歴は実測の側に入る）≤ 予算。macOS の CI の煙のテスト（kura-devtools の `mem_smoke`）は、実測 ≤ 見積もり × 1.25 ＋ 4 MiB（アロケータの断片・スレッドのスタック・タイル 1 枚ぶんの一時の領域の余裕）を確かめる。`mem_smoke` の基準は同じ子で、ファイルに触れる前（プール・エンジン・コーデックの組を作ったところ）まで回したもの（形を読むのにファイル全体を読む aseprite の分も読む段に入れる）。見積もりには読むファイルの長さを渡す。ケースは、プログレッシブの JPEG → 回転・Lanczos → PNG（`fast`）、PNG → Indexed8 → PNG、WAV → 音量 → Ogg Vorbis、層の多いアニメの aseprite（256²・8 層・4 フレーム・リンクあり）→ 反転 → APNG、1px の市松の 2048² の Gray8 の PNG → 8 連結の塗りつぶし → PNG。
- 段 10 の実測（M4 Max・release。peak memory footprint から基準を引いた量、MiB）：

| 通し（3 スレッド） | 実測 | 段の最大だけ | 今の式 |
|---|---|---|---|
| 24MP のプログレッシブ JPEG → 回転 → Lanczos 2000 → PNG（`fast`） | 406.3 | 274.7 | 449.8 |
| 同じ・16 スレッド | 423.8 | 274.7 | 463.0 |
| 同じ・読まずに合成の値から（16 スレッド） | 217.3 | 171.7 | 257.0 |
| 24MP のベースライン JPEG → Lanczos 3000 → JPEG | 185.1 | 274.7 | 364.5 |
| 1024² の PNG → Indexed8 → PNG | 103.4 | 132.0 | 139.0 |
| WAV 4 秒 → 音量 → Ogg Vorbis | 12.6 | 9.2 | 17.2 |
| WAV 60 秒 → 音量 → Ogg Vorbis | 94.4 | 117.1 | 135.2 |

  1 行目の通しを `MallocLargeCache=0` で起こすと 252 MiB で、段の最大の見積もりに収まった。
- 1 MiB 未満の確保を返させる設定（M13 段 7。利用者の決定。ADR-183）：音声のチャンク（1 チャンネル 256 KiB）は確保器（`kura_mac::ReturningAllocator`）が OS へすぐ返す大きさ（1 MiB）より小さく、窓ごとに確保しては捨てると libmalloc が抱え、フットプリントが見積もり（生きている確保を数える）を上回る。アプリは libmalloc の設定 `MallocSpaceEfficient=1`（解放した領域をすぐ OS へ返す。`man malloc` にない設定）で動く：Info.plist の `LSEnvironment` で渡し、kura-devtools は付けて自分を起こし直し（比べるときは値を `0` にして起動する）、`mem_smoke` の子にも付ける。`pnpm tauri dev` には効かない（`LSEnvironment` は LaunchServices の起動だけ）。値・予算には効かない。先に試した `malloc_zone_pressure_relief` は macOS 26 で 0 バイトしか返さなかったので入れていない。実測は §12.12 の段 7 の実測と docs/architecture.md の確保器の項。
- 開く読み（M12 の段 4 で決めた）：エディタを開くときの元の読みも、読む段の見積もりを対話（`Class::Interactive`。待たない）で確保する（全体を超えれば `TooLarge`、空いていなければ `Busy`。読み終えたら手放し、入力は `register_external` で数える。§12.12）。形の読みも予算の外で行わない（M13 段 4B・段 7）：元の形はその段で形を読む分を対話の枠で待たずに確保してから読み、段ごとに確保して読んだ形は丸ごと読む道に渡して読み直さない（§9.11。アンカーの見出しは確保しない）。
- **音声のエディタの持ち続ける分**（M13 段 4。ADR-176）：音声は、公開した今と直前の表示の値（`PartialValue::resident_bytes`。共有しているチャンクを 2 回数えるので保守的）と、公開した波形の段 2 つ・組んでいる途中の段（`PeaksPatch::fresh_bytes`）を、エディタの確保の `CacheLease::extra` に入れる（公開・組み直しのたびに `set_extra` → `settle`）。確保は描いていない間も「キャッシュの分 ＋ extra」になり（足りなければキャッシュの上限を下げる）、`admit_cached` も extra を足して伸ばし（extra を越えては伸ばさない）、持ち続ける対話の申告（駐車の条件）にも入る（E47）。画像は数えない（表示のタイルの多くはキャッシュの項目と実体を共有するので、数えるとキャッシュの上限を無駄に下げる。上の「数えないもの」）。
  - 遅延の入力は `register_external` で源の LRU の上限を 1 回数え、読む段の予算（`admit_read`）は通さない。丸ごと読むとき・作業用のファイルを作るときは、その見積もりを対話で待たずに確保する（§9.11）。
  - 流す・吸着の描画（波形の段の作り直しの窓・長い音声の計りの窓・表示の外のゼロ交差の区間）の前の確保は、どれもその区間だけの見積もり（`EstimateSpec::area(output, 区間)`）で `admit_preview` し、空いていなければあとにする（吸着は `Busy`。全体を超えれば `TooLarge`）。長い音声の計りの扇の持つ量（`LoudnessScan` の区間の列。60 分ステレオで 1 MB 未満）は数えていない。
  - 60 分の 48 kHz ステレオの WAV を見えている 10 秒（8 チャンク）の区間で開いて手を当てると、extra は約 8.4 MB（公開した今と直前の区間の表示の値）、キャッシュは源の LRU 64 MiB を含めて約 67 MB、確保（持ち続ける対話の申告）は画像と同じくキャッシュの上限（取り置きと同じ 1 GiB。実際に持っている量ではなく上限の申告）＋ extra で約 1,082 MB（段 4 の手測り。release・予算 2 GiB）。
- 残したこと：エディタを開くときに読んだ作業領域の持ち越しは、読み終えたあとは予算の外（OS へ返す側は、M11 で 1 MiB 以上の確保をすぐ返す確保器をアプリに入れた（上の「確保器」）。持ち越しの式は変えていない）。JPEG のベースラインは、形だけでは見分けられないので約 2 倍に見積もる。前回の表示（`View`）と `render_cached` の前回の出力は数えていない（上の数えないもの）。aseprite の見積もりの外にあるもの（長さを渡さないとき・大きいセル・深いグループ・`shape()` の読み）と、まだ長さを使っていないデコーダは §9.9。

### 12.11 プール

- エンジンはスレッドプールを作らない（§8.2）。kura-core の `edit::EngineRuntime` が、エンジン 1 つ・プレビューと一括の 2 つのプール・予算を持ち、開いているライブラリに 1 つ置く（M11 の `edit::EngineServices`。解析・サムネイル・試聴の PCM・アニメの帯・M12 のエディタが同じ予算とプールを使う。最初に使うときに作り、ライブラリを開いている間は作り直さない。キャッシュは作ったエンジンに縛られるため。外部ツールの場所を変えたときに作り直すのはコーデックの組だけ。docs/architecture.md §15）。`Engine` には `preview(|e| …)`・`bulk(|e| …)` の閉包の中からだけ触れる（プールの `install` の中で描くので、グローバルのプールに漏れない）。閉包はプールの中から入れない（debug のビルドで止める）。
- 大きさの既定（`pool_sizes`）：プレビュー max(1, ⌊コア/4⌋)・一括 max(1, コア − プレビュー)。16 コアで 4・12、8 コアで 2・6、4 コアで 1・3（1 コアだけは 1・1）。設定（`RuntimeConfig`）で変えられる。スレッドの名前は `kura-edit-preview-N`・`kura-edit-bulk-N`。
- 分ける理由：一括を流している間も、プレビューのワーカーが空く（段 10 の調査：分けると p95 27.6 ms、相乗りすると 59 ms）。
- 予算の確保（待つことがある）は、閉包に入る前（プールの外。ジョブのスレッド・プレビューの輪のスレッド）で行う。ワーカーの中で待つと、ほかの描画のワーカーを塞ぐ（試作で 2.3〜3 倍遅い）。
- 値はプール・スレッドの数によらない（E1・NFR-16。kura-core の `two_pools_render_the_same_value_at_once`）。QoS（スレッドの優先度）は段 10 では試していない。

### 12.12 セッション

- `session::EditSession` は純粋な構造（OS・時刻・スレッドを使わず、描画・計画・キャッシュも持たない）。状態を変える関数は `&Engine` を受け取り、登録表（操作の版と追記だけの引数）と上限だけを読む。エディタの中の ⌘Z・⇧⌘Z はこれで実現する（ADR-141）。
- 履歴は文書のスナップショット（`Snapshot`：`Arc<Head>` と `Arc<[Arc<SNode>]>`。写すのは `Arc` 2 つ）の列で、逆操作は持たない。ノードは手のあいだで `Arc` のまま共有する。追記だけの配列の引数は `AppendLog`（64 個ずつの切れ目を `Arc` で持ち、連鎖のダイジェストは `op::append_chain`。§7.1）。`Snapshot` は Send＋Sync で、写して描くスレッドへ渡す。ノードの鍵は `Registry::doc_node_key` と同じ値。
- 手（`Edit`。15 種。M20 段 5 で背骨互換化＋DAG 構造手 5 種、段 6 で `SetWorkingColorSpace` を追加）：
  - 背骨の構造手：`AddNode`（背骨［出力 0 から入力 0 をたどる主鎖］の `at` 番目に足す。ID は `next_id` から払い出し、種は指定がなければ ID の値（§4.1）。2 つ目からの入力は文書の入力か、循環しない既存ノード）・`RemoveNode`（背骨上の未外部参照ノードを消して前後をつなぎ直す）・`MoveNode`（背骨上で `to` 番目へ動かし、枝付き合流ノードは枝ごと DFS 順を保って移動する）。
  - DAG 構造手（M20 段 5。§20.5）：`InsertSubgraph`（1 つ以上の新規ノード列 `SubgraphNode` と任意のつなぎ先 `SubgraphSplice::{Output, NodeInput, ReplaceConsumers}` を 1 手で挿入し DFS トポロジ順へ整列。`Committed.created` にルート／合流ノード ID）・`RemoveSubgraph`（指定ノードを削除し、必要なら下流を `replacement` へつなぎ直した上で他から参照されなくなったプライベート上流枝ノードのみを一括回収）・`RewireNode`（既存ノードの入力ポート列 `inputs` を差し替えて DFS トポロジ順へ再整列）・`AddInput`（非 `Primary` 入力スロット追加、`reuse_existing` 対応、`Committed.created_input` に追加 ID）・`RemoveUnusedInputs`（未参照の非 `Primary` 入力スロットを掃除、`Primary` は保護）。
  - ノード・出力・文書全体：`SetEnabled`（0 入力操作の無効化は `BadInput`）・`SetParams`（引数をまとめて）・`SetParam`（項目 1 つ）・`AppendItems`（追記だけの配列に要素を足す）・`SetOutput`（形式・量子化・展開。つなぐ先は変えない）・`SetWorkingColorSpace`（作業の色空間 `Option<WorkingColorSpace>` を替える。M20 段 6）・`Replace`（文書を丸ごと。今のスキーマの文書）。
- 構造の手の検証（M20 段 5 改訂）：背骨 3 手は出力 0 から入力 0 をたどって文書の入力に着く背骨上で受け付け、0 入力根の文書・背骨外ノード・他枝や他出力から参照されているノードの削除・循環を生む移動は `Invalid`（`BadGraph`）。DAG 構造手も存在しないポート・自己参照・閉路（反復 3 色 DFS で検出）・空部分グラフ・`Primary` 追加・参照中ノードの `replacement` なし削除は `BadGraph`、0 入力ノードの無効化は `BadInput`、ノード数上限や `MAX_USER_NODE_ID`／`u16::MAX` 超過は `TooLarge`。操作後の `Snapshot.nodes` は決定的な DFS トポロジ順に整列する。
- 検証は変えたところだけで行う：形（`check_structure` と同じ規則）→ 値の深さ・大きさ → 文書の大きさ（`MAX_DOC_BYTES`。差分で求める）→ 読み直せること（E8。移行するノードだけ `resolve` に通す）。誤りの順は、文書を写して全体を確かめる参照の実装と同じ。断った手は、仮の値も含めて状態を変えない。
- まとめ方に時刻を使わない：
  - `CommitMode::Step`（1 手）・`CommitMode::Merge`（同じ引数を続けて変える手を 1 手にまとめる。鍵は `SetParam` が（ノード, 名前）、`SetParams` が（ノード）。まとめられない手は Step と同じ）・`seal`（まとめを閉じる）。
  - 仮の値（`preview`）は履歴に入らない（前の仮の値は捨てる）。`commit_preview`（番号を引き継ぐ）・`cancel_preview`。
  - ドラッグは preview を繰り返して離したときに Step、キーボードの矢印・数値の入力は Merge、blur・Enter で seal。
  - Merge で 1 つ前の手と同じ中身に戻ったら、その手を消してまとめを閉じる。土台になった手にはまとめない。何も変えない手は積まない（`noop`。16.0 と 16 は同じ）。
- `Rev`：新しい中身の状態ごとに振る番号。単調に増え、中身の違う状態に同じ番号を振らない。undo・redo は戻った先の手の番号を返す（同じ手には同じ番号）。`snapshot(rev)` は、履歴の手・今の仮の値・直前に捨てた仮の値 4 つまでを引ける（描いている途中の要求のため）。
- 上限（`HistoryLimits`）：1,000 手と、共有を除いた文書の 64 MiB の早いほうで、古い手から捨てる（カーソルは土台より前にならない）。バイトは「土台の文書の長さ ＋ 各手が 1 つ前の手と共有していない分」で、正規の JSON の長さで数える見積もり（決定的にするため、アロケータの値を使わない）。実メモリは、筆の追記で見積もりのほぼ 1 倍、引数の変更で約 10 倍、開いた文書は JSON の約 8 倍（serde_json の値。5 万本で 114 MB）。上限に実メモリの倍率を掛けるかは後で決める。
- 保存の印：`mark_saved`・`is_dirty`（開いた文書は保存したものとみなす）。M12 の段 4 で `mark_saved_at(rev)`（保存のジョブは積んだときの頭を描き、その間も編集を続けるので、ジョブが終わったときに積んだときの番号に印を付ける。番号は中身ごとに振るので、履歴から捨てた手の番号でもよい）・`clear_saved`（下書きから開いたとき：開いた文書はまだ保存していない）・`saved_rev` を足した。
- 手（`Edit`）と `CommitMode` は serde で JSON にできる（M12 の段 4・M20 段 5〜6 拡張。エディタとの通信）：`type` で種類を分け（`addNode`・`removeNode`・`moveNode`・`insertSubgraph`・`removeSubgraph`・`rewireNode`・`addInput`・`removeUnusedInputs`・`setEnabled`・`setParams`・`setParam`・`appendItems`・`setOutput`・`setWorkingColorSpace`・`replace` の 15 種）、項目は camelCase、`AddNode.seed`・`SubgraphNode.seed` は 10 進の文字列（数でも読む。JS の数は 2^53 を超える整数を表せない）、知らない項目は断る。feature `specta` で TS の型になる（引数の JSON は名前の付いた `JsonValue`。specta の `serde_json::Value` の型は入れ子を展開して書き出せない）。
- 下書きの形式は作らない（M12）。頭の文書と土台の版から作り直す口（`open`・`open_json`。`open_json` は `Engine::load` を通して古いスキーマを移す）だけを持つ。作り直すと同じ文書・同じ鍵になる。
- **下書き**（M12 の段 2。kura-core の `edit::drafts`、表は docs/data-model.md §4「保存と版（M12）」）：エディタの頭の文書（内容アドレスの部品。§4.4）と、その土台（開いたときの今 `items.hash` と頭の版。保存の `Base`）だけを、アイテムごとに 1 つ持つ（`edit_drafts`）。アプリが落ちても、開き直すと同じ文書（同じ根）に戻せる（S17）。
  - 開く（`drafts::open`）と `fresh` を返す：土台が今と頭の版に等しく、ゴミ箱になく、土台を待っている保存のジョブ（`after_job`）が動いていない（待ち・実行中・一時停止でない）。偽なら、置いたあとに別の保存でアイテムが変わったので、その土台で保存すると `Conflict`（どうするかは利用者が選ぶ。UI は段 5）。
  - エディタが保存を積んだあとも編集を続けて置く下書きは、`after_job` にそのジョブを書く（土台はそのジョブの土台）。保存のジョブのトランザクション 2 が、保存した文書と同じ下書き（待っていないか、このジョブを待っていたもの）を消し、このジョブを待っていた下書きは土台を新しい頭に付け替える（`settle_after_save`。別名で保存は元のアイテムの下書きに同じ規則、土台は元のアイテムの頭のまま）。ジョブがもうコミットしていれば、置くときに付け替える。ほかの下書き（別の保存の前に置いたもの）は残り、開くと `fresh` が偽。
  - 捨てる（`drafts::discard`）・アイテムを消す（CASCADE）と行が消える。下書きを置き換える・捨てると前の文書の部品が孤立しうるので、GC の部品の印（settings の `gc.parts`）を置き、段 3 の GC が片付ける（ゴミ箱を空にする処理は、消したアイテムの分をその場で片付ける。§14「GC のジョブ」）。
  - エディタ（段 4）は、頭が変わるたび（確定・取り消し・やり直し）に、下書きのスレッド（`kura-edit-draft`。エディタごとに 1 つ）へ頭の文書のスナップショットと土台を頼む。頼みは最新の 1 つだけを持ち、前に置いてから 3 秒（`autosave::INTERVAL`）たってから置く（`to_graph`・部品に分けて DB に書くのはこのスレッドで、1 手の往復に載せない）。保存していない頭か保存のジョブが動いているときは置き（ジョブが動いていれば `after_job`）、保存した頭に戻ったら捨てる。保存を積むときにも頭を `after_job` 付きで頼む（保存した文書と同じなら保存のジョブが消す）。閉じるときは待っている頼みを置いてから止める（`autosave::tests::requests_are_thinned_and_the_last_one_is_written_on_close`：間隔の中の頼みは最新の 1 つだけを持ち、閉じるとそれを置く）。下書きから開いた文書は保存していないもの（`is_dirty` が真）。
- **エディタのセッション**（M12 の段 4。kura-core の `edit::editor`。IPC は docs/architecture.md §3、配信は §12.13）：開いているライブラリに 1 つ（`EngineServices` が持つ。M12 の決定）。`EditSession`・ノードのキャッシュ（`register_external` で入力を数え、`CacheLease` で確保）・版ごとの計画（rev → 計画の小さな LRU。8 つ。取り消しで描画のノードを読み直さない。§12.4）・前回の表示（`View`）・入力を持つ。
  - 開く（`editor::open`）：同じアイテムの保存のジョブが終わっていなければ（`save::pending_save`。待ち・実行中・一時停止で、別名で保存・版に戻すも元のアイテムで数える）、下書きから開くでも開かずに `SavePending`（セッションを作らないので手は届かず、下書きは変わらない。終わったあとは下書きが新しい頭に付け替わっているか消えていて、次の保存は `Conflict` にならない。ADR-189。`a_pending_save_refuses_opening_and_keeps_the_draft`・`resuming_the_pending_save_lets_the_next_save_succeed`・`canceling_the_pending_save_opens_from_the_draft`）。アイテムの頭の文書（下書きから開くなら下書きの文書と土台）と、元（アンカーがあればアンカー。使えなければ元を記録のデコーダで読み直して照らす。保存のジョブと同じ順）を読む。読む段の見積もり（`Engine::estimate` の読む段。デコーダの作業領域・ファイルの長さを含む）を対話で待たずに確保し、全体を超えれば `TooLarge`、空いていなければ `Busy`（§12.10 の「開く読み」の決定）。読み終えたら手放し、入力を `register_external` → 取り置き `set_reserved(default_reserved)` → `CacheLease::open`。前のエディタは閉じる。画像と音声だけ（M13 段 4。ほかの種類は `Invalid`「… は編集できません（画像と音声だけ）」、アイテムの種類と読んだ中身（音声か）が合わなければ `Invalid`。ゴミ箱のものは `Conflict`）。音声の元の読み方（遅延の源・丸ごと・作業用のファイル）と予算は §9.11（遅延の入力は読む段の予算を通さない）。開いた結果（`Opened`）は元の形の要約（`SourceInfo`。音声は `audio: { rate, channels, frames, bits, float, loop, decoder, lazy }`。`bits`・`float` は元のファイルの標本の形式、`decoder` は値を読んだデコーダの識別子、`lazy` は遅延の源で開いたか）と、元のファイルの形式 `original_format`（版 0 の拡張子の形式。出力の形式の `Keep` が書く形式で、元と違う形式で保存したアイテムでは今の拡張子と違う。画面の「元と同じ（…）」と元の形式に書けるかの判定はこれで行う。`SourceInfo.format` は画素の形式でファイルの形式ではない）を持つ。
  - 手（`editor::step`）：手をまとめて当て、描くのは最後に 1 回。仮の値・確定の手は、頭に当てた文書で計画を作れることを確かめてから仮の値にし（`EditSession::preview_if`。確定の手はそのあと `commit_preview`）、作れなければ断って状態を変えない（前の仮の値・その計画・表示もそのまま。それより前の手は残る。`rejected_steps_keep_the_previous_provisional`）。描画の手（`Paint`）は、末尾が有効な `paint.actions` ならそこへ追記、ほかなら末尾に足す 1 手（最初の 1 本も 1 手。M12 の決定）。段は Rust が `choose_level` で決め（要る装置の画素は等倍の大きさ × 1 画素あたりの装置の画素、操作中は 1 段粗く。ドット絵は DB の実効値）、確保（`admit_preview`）はプールの外、`render_view` はプレビューのプール。新しい表示の要求（手・`edit_view`）が来たら `Latest::supersede` で前の描画を止め（当てた手は残る）、止めた描画は `superseded` で返す（取って代わった要求が表示を返す）。描けなければ（予算・文書の誤り）表示だけを失敗にして、手は当たったまま返す（取り消せる）。予算が足りないとき、キャッシュの当たりを引いた見積もりが全体を超えれば `TooLarge`、ほかは `Busy`。
  - スポイト（`editor::sample`）：今の rev の等倍の計画で `spoit`（段の値からは拾わない。E23）。表示の要求ではないので、描いている途中の表示を止めない（`Latest` の世代を払い出さずに錠を待つ。止めると、止めた要求の代わりの表示がどこからも返らない。止まるのはエディタを閉じたときだけ。`sampling_does_not_supersede_a_render`）。
  - 保存（`editor::save`）：確定した頭を `to_graph` して保存のジョブへ（`start_save`）。出力の形式を変えるなら、先に `SetOutput` の手を確定する（取り消せる）。版に戻す以外は、積む前に、頭の文書を compile した出力の形をこの環境で書けるかを今のコーデックの組（`EngineServices::codecs`。保存のジョブ・`edit_formats` と同じ組。開いたときの組ではない）で確かめ、書けなければ積まずに `FormatUnavailable`（`edit::save::save_format`。代わりの形式は、音声は Ogg Vorbis、Ogg Vorbis に書けない形（9 チャンネル以上・8〜192 kHz の外）なら WAV、画像は PNG。src-tauri の message に入る）。画像の保存も確かめる（M13 段 3）。音声の上書き・版に戻すは、前（土台の版の文書）と後（確定した頭。版に戻すは戻す先の版の文書）を今の入力の形で compile した長さ（フレームとレート。描かない）を応えに添える（`SaveStarted::lengths`。素材の設定が新しい長さに合うかをフロントが比べる。`duration_ms` は丸めるのでレート変換・1 ms 未満の切り詰めで同じになり、解析の `kura.read` は解析のあとにしか新しくならない。`audio_saves_report_the_lengths_before_and_after`）。保存の間も編集を続けられ、同じアイテムの保存が待っている間は次の保存を断る（`Busy`。土台がずれて `Conflict` になるため）。待っているかは、エディタが積んだ保存に加えて DB の保存のジョブ（同じアイテムの待ち・実行中・一時停止の `edit`）で見る（`save::pending_save`。エディタを閉じて開き直しても効く。形式を変える手を確定する前に見て、`start_save` も部品を置くのと同じトランザクションで確かめ直す。`a_pending_save_blocks_the_next_save_even_after_reopening`）。ジョブが終わったことは次の要求（`edit_view` を含む）でジョブの行を見て知り、上書きは結果の版・中身で土台を更新して `mark_saved_at(積んだときの rev)`、別名で保存は印だけ（土台は元のアイテムの頭のまま）、版に戻したら開き直す（`needsReopen`。手・保存は `Conflict`）。保存が予算を待って駐車していれば、エディタのキャッシュを空にして確保を戻す（入力は数え直す。取り置きは外さない。M12 の決定）。
  - 閉じる（`editor::close`・`EngineServices::close_editor`。エディタを閉じる・ライブラリを閉じる・切り替える・終了のどれでも同じ。`LibrarySession::close` が DB を閉じる前に呼ぶ）：中止 → 保存に貸していた入力を引き上げる（`withdraw_input`。M13 段 4。§14）→ キャッシュを空に → 確保を落とす → 取り置きを 0 → 公開した表示・波形の段・入力を外す（NFR-17・ADR-154）。音声の状態（波形の段・計り・作業用のファイルの参照）も一緒に落ち、作業用のファイルはほかに使い手（試聴・保存）がなければ消える。取り置きは持ち主（立てたエディタのセッション。`EngineServices` が持つ）だけが外す（閉じ終わる前に別のアイテムを開いても、古いエディタの閉じ終わりが新しいエディタの取り置きを消さない。`closing_while_another_item_opens_keeps_the_new_reservation`）。
    - 開く途中（`open` が返る前）に閉じる（F15・docs の検証の直し。利用者の決定）：セッションは `open` が返るまでフロントに届かないので、`editor::cancel_open(engine, item_id)`（IPC は `edit_cancel_open`）でアイテムを指す。置き場のエディタがそのアイテムを開いている途中（`finish_open` が状態を置く前。状態の錠は最初の表示を描く間も握るので、錠ではなく開き終えた印で見分ける）なら、置き場から外して上と同じ道で閉じる（ほかを開くときの `take_editor(None)` → `shutdown` と同じ）。止められた `open` は `Canceled`（IPC の code は `Conflict`）で返り、作業用のファイルの書きかけ・取り置き・確保を残さない。開き終えたエディタ・別のアイテムには何もしない（閉じる操作が遅れて届いても、次に開いたものを壊さない）。止めと開き終えるのが競えば、開き終えた直後のエディタを閉じることがある（フロントはもう閉じているので害はない）。フロント（`editorStore` の `closeEditor`）は「開いています…」の間に閉じると送り、ほかを開くときは送らない（次の `open` が前を止める）。止めた `open` の `Conflict` は出さず、止めが間に合わずに開き終えたら届いたセッションを `edit_close` で閉じる。止めの応えが来る前に次の `edit_open` を送らない（遅れた止めが、同じアイテムを開き直した新しい開く途中を止めないように）。`work_tests` の `work_file_creation_stops_on_cancel`・`cancel_open_leaves_opened_editors_and_other_items_alone`、フロントの `editorCore.test.ts`。`editor::tests` の `open_reserves_the_budget_and_close_returns_it` が、開くと対話の使用量と取り置きが 0 より大きく、閉じると 0 に戻ることを確かめる。
- **音声のエディタのセッション**（M13 段 4。kura-core の `edit::editor::audio`。ADR-176。表示は §12.8、配信は §12.13、IPC は docs/architecture.md §3）：
  - **ハンドルの手**（`Step::Handle { handle, node, mode }`。`Paint` の音声版。`audio::handles::handle_edit`）：`handle` は `Trim { start, end }`・`FadeIn { end }`・`FadeOut { start }`・`Loop { range }`（range が null なら消す）で、どれも表示している出力のフレーム。`mode` は `Preview`（ドラッグの途中）か `Commit(Step | Merge)`。対象のノードより下流の時間の写しを逆にたどり、ノードの座標の引数にする。
    - 対象：`node` があれば、その操作がハンドルの操作（`audio.trim`・`audio.fade`・`audio.set_loop`）と同じであること（違えば `Invalid`「このノードは {op} ではありません」。出力につながっていないノードも断る）。なければ末尾に足す（`AddNode`。下流の写しがないので値はそのまま引数。fade は `{ fadeIn: 0, fadeOut: 0, curve: "linear" }` に重ねる。trim の終わりが出力の長さを超えたら入力の終わりに詰める）。
    - 連鎖：切り詰めは「今の文書（仮の値を含む）で対象を外した計画」の連鎖（`editor::handle_chain`。外していれば今の計画。ハンドルの座標は対象を外した表示のもの。後ろに `end: null` の trim があると対象の有無で下流の写しが変わるため）、ほかは今の計画の連鎖。写せなければ `Invalid`「後ろの操作で時間が写せないので、ハンドルでは直せません」。
    - 引数：区間の始め（trim の start・ループの start・フェードアウトの始め）は `back`、区間の終わり（trim の end・ループの end・フェードインの終わり）は `back_end` で戻す（`fadeOut = inFrames − back(start)`）。区間の終わりが、入力の終わりを下流で写した位置（出力の終わり）以上なら入力の終わり（trim は `end: null`。下げるレートの往復は入力の長さを超えたり手前に戻ったりするため）。動かさなかった側（頭の引数を下流で写した値、つまり印と同じ値）は頭の引数のまま（往復の丸めでずらさない）。フェードインの終わり 0 は `fadeIn: 0`、フェードアウトの始めが出力の終わり以上なら `fadeOut: 0`（写さない。下流に trim があると、出力の頭・終わりちょうどは写した先の区間の外になり戻せないため）。trim の始めが終わり以上・枠が入力の外、ループの始めが終わり以上は `Invalid`。
    - 当て方：有効なノードは `SetParams`（頭の引数に重ねる）。外したノードは引数と有効を 1 手で替える `Replace`（エンジンの `Edit` に複数の手を 1 手にまとめる口がないため。まとめの鍵を `EditSession::merge_preview_as_params` で `Params(node)` にするので、続く数の欄の merge の手も 1 手にまとまり、⌘Z 1 回で外す前に戻る）。preview → commitPreview は 1 手。断った手は状態を変えない（ほかの手と同じ）。
    - 切り詰めの道具の順は画像の切り抜きと同じ：開くとき `preview setEnabled false`（対象の入力を出す）、確定は `[cancelPreview, handle{Trim, node, step}]`（`handle` だけでも同じに写す）。
  - **波形の段**（`audio::peaks`）：エディタが持ち、組み終えたものだけを公開して配る。
    - 段の引数は `PeaksParams::default()`（256〜65,536 の 5 段）。公開のたびにセッションの中で増やす**段の世代**の番号を付け（今と直前の 2 世代を配る）、`/edit/{s}/{世代}/peaks/{bin}/{tile}`（immutable。§12.13）で配る。同じ番号で違う中身を二度と公開しない（取り消しで同じ標本に戻っても新しい世代）。表示の情報の `peaks` は `{ rev（その世代。なければ null）, rate, channels, frames, bins（その段が持つ段）, tileBins（1,024）, changed, pending }` で、`rev` は文書の rev と比べない。
    - 土台（開くとき）：頭が元（版 0）・入力の記録の値のダイジェストが事実の行と同じ・段のファイルの段の並びと形が入力と同じなら、ライブラリの `peaks/ab/<hash>.peaks` を最初の世代で公開し、空の文書（`Graph::new_single()`）の計画 → 今の計画の `Engine::delta` の出力の範囲を変わりうる区間にする（手を当てていなければ空で、開いた瞬間に概観が出る。量子化のある出力は差分が全体になって作り直しになる）。下書きから開いて変わりうる区間が空でなければ、土台は手の前の波形の仮の段（`pending`）で、直し終えたら新しい世代で公開する。ライブラリの解析は約 22 秒（256 × 4,096 フレーム）を超えると細かい段を書かない（`analysis::plan::peaks_params(frames)`）ので、そのときは粗い段を仮の世代で出すだけ（`bins` は持っている段だけ）で部分更新の元にはせず、全体を作る。土台がなければ全体を作る。
    - 手のあと：表示の変わった区間を変わりうる区間に足す（レート・チャンネルが変われば全体。長さの変化は `PeaksPatch` が尾を足す）。組みかけの段の rev が今と違えば捨てる。操作を足す手（`AddNode`）は、エンジンの推論が足したノードの効果を全体とするので、長い音声では足すたびに全体を作り直す（引数だけを変える手は区間。段 7 の実測で重ければ推論を細かくする）。
    - 直す（操作中でないときだけ）：`PeaksPatch` を作り、R のうち、その表示で描いた範囲に掛かる有効なチャンクを表示の値から写さずに渡す（範囲の外の「有効な」チャンクは渡さない：手を当てていない長い音声は全チャンクが遅延の入力の参照で有効なので、渡すと元の全体を源から読み回すため）。残りが `PEAKS_SYNC_FRAMES`（2^21 フレーム）以下なら手の中で流して直す（全体を表示している短い音声は表示の値だけで済む）。超える分は裏の仕事にする。直し終えたら新しい世代で公開し、それまでは前の段を出す（`pending`）。組み立ての中止（新しい要求・閉じる）は組みかけを残し、ほかの誤りは捨てて次に最初から作る。`changed` は前に報告した世代からの変わり（前に公開した段と形・段の並びが同じなら R、違えば `all`）で、報告したら空にする。
  - **裏の仕事**：`edit_view { work: true }`（操作中でない）の 1 回の区切り（`WORK_SLICE` 40 ms）は、締め切りを 1 つ決め、波形の段を先に、残った時間で長い音声の計りを進める（波形は画面の主で、どちらも出力の全体を流すので、順に済ませたほうがどちらも早く済む）。波形の段は、見えている区間（`visible`）に重なる窓（`STREAM_CHUNKS` ずつ）から流す。窓ごとに区間だけの見積もりで確保し（空いていなければあとにする）、時間が来たら返して次の区切りで続ける。別のスレッドは使わない。表示の情報の `work` は「段を直している途中か、今の出力を計っている途中」で、フロントは手が止まってから `work: true` で頼み直す。
    - 区切りはチャンクごと（段 7。`audio::slice`）：窓の途中でも、締め切りまでの残りと 1 チャンクを流す時間の見積もり（`Pace`：窓ごとのかかった時間 ÷ チャンクの数の、半分ずつの移動平均。窓の前の確保・プールに入る手間を含むので、チャンクの少ない窓ほど大きめに出る。波形の段と計りで別に持つ）から流すチャンクの数を決める（見積もりがなければ 1 チャンクで測る）。締め切りまで十分なら窓を丸ごと、近づいたら窓の前から収まる数だけを 1 回で流し、過ぎたら止める。続き（窓の残り）は次の区切りで流す。見積もりどおりなら区切りは締め切り ＋ 1 チャンクまでで終わる（(n − 1) × 1 チャンク ≤ 残り）。窓の描画は（チャンネル, チャンク）の並列なので描いている窓を途中で止めず、窓を小さくもしない（流す量を保つ）。負荷の急変で見積もりが外れた分は越えうる。裏の仕事の区切りでは、波形の段の残りが手の中で直せる量（`PEAKS_SYNC_FRAMES`）以下でも区切りを守る。結果は切り方によらず同じ。
    - 進まないとき（段 7 の検証の直し）：1 回の `work: true` の頼みで、誤り（源の読み・組み立て・計り）か予算の断り（「空いていなければあとにする」）のために 1 チャンクも進まなければ、表示の情報の `workStalled` を立てる（表示は `shown` のまま。中止・締め切りでは立てない。裏の仕事が残っていないときも立てない）。波形の段の読みの誤り・予算の断りは組みかけを残し、次の区切りで続きから試す（進みは戻らないので、読めない間は毎回 0 チャンクになり、読めるようになれば続きから進む）。組み立てと表示の値を渡すところの誤りは組みかけを捨てて次に最初から作り、その区切りの進みは 0 と数える。warn は失敗が続く間は最初の 1 回だけ（流せたら数え直す）。フロントは `workStalled` の応えで連鎖をやめ、150 ms 待って頼み直し、続けば 1 秒から倍々に 8 秒まで待つ（進めば連鎖と待ちを元に戻す。docs/design.md §3.1「音声エディタ」。源が読めない間に IPC の往復の速さで頼み続けないため）。`peaks_tests` の `background_peaks_report_a_stall_while_the_source_cannot_be_read`・`background_peaks_report_a_stall_while_the_budget_refuses`・`finished_work_is_not_reported_as_stalled`、`measure_tests` の `long_measure_reports_a_refused_budget`、`slice.rs` の `stalled_means_blocked_without_moving`、`waveController.test.ts` の「裏の仕事が進まない応え」。
    - 裏の仕事の流しの読みは源の LRU に入れない（§9.11 の読み通し）。
  - **ラウドネス**（`edit_measure`。`audio::measure`）：今の rev の出力（量子化のあと）の `audio.loudness` v1 を、`samplesId` ごとに 8 件（`RESULTS`）覚える（同じ標本なら計り直さない）。`Latest` の世代を払い出さない（表示を止めない。止まるのは閉じたときだけ）。表示の情報の `loudness` にも、覚えている状態（`idle`・`measuring { samplesId, progress }`・`ready { samplesId, loudness }`・`failed { samplesId, message }`）を毎回載せる。値は M11 の素材の事実と同じ形（`loudness`・`loudnessReason`・`loudnessRange`・`truePeak`・`samplePeak`）。
    - 短い音声：出力と、全体を描くときに作るどのノードの値も `WHOLE_VIEW_BYTES` 以下（`Engine::estimate` の全体の見積もり。キャッシュの当たりは引かない）なら、`render_cached`（キャッシュを引いて全体）の値に当ててすぐ `ready` を返す。範囲の描画・継ぎはぎの表示の値は解析に使わない。長い元 → gain → trim のように上流に長い値ができる文書は、出力が短くても長い音声と同じ扱い。
    - 長い音声：計りを予約して `measuring { progress: 0 }` を返す（同じ出力を計っている途中ならその進み。予約は 1 つで、ほかの出力の計りかけは捨てる）。裏の仕事で、今の出力を窓（`MEASURE_WINDOW_CHUNKS` = 4 チャンクまで。締め切りが近ければ窓の途中まで。値に効かない）ごとに頭から `stream_audio` で流し、流れの解析の扇（`Engine::analyze_stream`）に渡して解く。計りかけは流し終えたフレームで持ち（段 7。前は窓の番号）、中止された窓は扇に渡さず、次の区切りで流し直す。結果は全体の値に当てた解析とビット単位で同じ（E35・E39）。誤りは `failed` として覚える。
    - 操作中は進めない。計りかけを捨てるのは、操作中でない確定の表示（仮の値がない）で今の出力の `samplesId` が計っている出力と違うときと、`edit_measure` がほかの出力を予約したときだけ（ドラッグ中・仮の値の表示では残し、`cancelPreview` で同じ出力に戻れば続きから計る）。確定の手で標本が替わってから取り消しで戻っても、計り直しは `edit_measure` から。
  - **ゼロ交差**（`edit_snap(frame, radius)`。`audio::snap`）：`Latest` の世代を払い出さない（スポイトと同じ）。半径は `SNAP_MAX_RADIUS`（4,096 フレーム）で切る。読む区間は [f − r − 1, f + r + 1) ∩ [0, n)。公開した表示（今の rev で区間を覆うもの）から読み、覆っていなければ錠の中で区間だけを描いて読む（`render_area`）。チャンネルの和 m について、g は「m[g] == 0、または m[g − 1] と m[g] の符号が逆」の位置（前が 0 の位置は交差に数えない）で、|g − f| ≤ r のうち最も近いもの（同じなら小さい g）。左端の f − r − 1 は前の標本と比べるためだけに読む。なければ `found: false` で f を返す（`nearest_zero_crossing`。和は表示用の f32 で、kura-core なので決定性の規則の外）。
  - **書ける形式**（`edit_formats`。`editor::formats`）：確定した頭の計画の最初の出力の形（全体を compile しない：今の計画か版ごとの計画が頭のものならそれを読み、なければ今の計画からの差分で作る。手と同じ状態の錠の中なので、全体を compile すると筆 5 万本で約 290 ms 手を待たせていた。今は読み p50 0.07 ms で、読み続けている間の手も読まない間と同じ p50 8.5 ms。M13 段 7 の 2 回目の検証の直し。`formats_with_many_strokes`）と、今のコーデックの組（`EngineServices::codecs`。保存のジョブ・`editor::save` の確かめと同じ組）で、形式の表のアイテムの種類（出力の形が音声なら音声、ほかは画像）の行すべて（`decodes_to` のあるもの。書けない行も返し、選択肢はフロントの形式の表が決める）を返す。行は `{ format, ext（代表の拡張子）, available, missingTool, lossless, loopPoints, markers, highBitDepth }`（保存できるものは形式の表の `MetaCaps`）。`missingTool` は外部の道具に頼る形式（今は MP3 の ffmpeg）で書き手が組にないときの道具の名前で、書き手はあるが形（レート・チャンネル数・大きさ）が合わない・書けるときは null。`current` は今の出力の形式（`save_format` が解く形式。`Keep` は元の形式）、`fallback` は今の出力の形式に書けないときの代わり（`save_format` の `Unavailable { fallback }`。音声は Ogg Vorbis、それに書けない形なら WAV、画像は PNG。書ければ null）。保存が `FormatUnavailable` で断られた直後に読めば、断った形式とその代わりになる（保存の確かめと同じ関数なので食い違わない）。
  - **保存に貸す**：開き終えたときに遅延の入力を保存に貸し、閉じると引き上げる（§14）。
  - **流し解きの間**（M17 段 3。`audio::solve`。§18.3）：表示の前に、出力に届くノードの申告した解析のうちキャッシュにないもの（`Engine::missing_solves`）の流し解きの推定（`Analysis::solve_ns_per_frame` × 入力のフレームの和）が `SYNC_SOLVE_NS`（25 ms）を超えるか出力が 32 MiB を超えるなら、錠の中で解かず、頭の計画の要る結果の鍵の列で見分ける仕事（`PresolveJob`）にして `work: true` の区切り（`WORK_SLICE`。操作中でも進める）で進める。その間は、最後に公開した rev の計画（握る計画 `Held`：公開のたびに、その計画の申告した解析の結果をキャッシュの外の解析として握り、前のものはふつうの項目に戻す）で頼まれた区間を描いて同じ古い rev で公開し、表示の情報の `solving`（進み 0〜1）を立て `work` を真にする。解き終えた区切りでは今の計画で描いて新しい rev を公開する（前の表示からの `changed` で交差フェード）。解いている間は波形の段・計りを進めず、`edit_measure` は短い音声でも予約だけ、`edit_snap` は表示の rev と握る計画で読み、ハンドルの手は表示した計画と写しの列が違えば断る（「変更を反映しています。終わってから動かしてください」）。前に公開した表示がない・握る計画の結果がそろっていない・流して解けない解析があるときは、今までどおり錠の中で解く。保存の駐車でキャッシュを空にしたら握る結果を入れ直す（握る結果は空にしたあとに残る分に数え、駐車の間に手ごとに空にし直さない）。仕事を作るとき、キャッシュにある上流の結果も仕事の中の表に持ち、同じ鍵を流している途中なら新しい仕事に引き継ぐ。解き終えた区切りでは、仕事が解いた結果がキャッシュから消えていれば入れ直してから描く。1 回の step は今の仕事の残りと流れの窓 1 つ（16 チャンク）までで、その区間を見積もって確保する。中止・予算の断りのほかの誤り（源の読みなど）のあとは、受け手が窓の途中まで進んでいることがあるのでその仕事を最初から流し直し、1 つの仕事で 3 回になったら仕事を捨てて錠の中で解く道で描いて誤りを知らせる（同じ鍵の列の間は戻らない）。
  - **試聴の計画**（M17 段 6。`audio::audition`。§18.7）：表示の頼みの `audition` があれば、試聴の計画（ノードを外した頭の文書の写し）の流し解きを表示より先に進め、表示のあとに試聴の値を描いて id で引ける置き場（今と直前）に公開する。握る計画は表示の 1 つだけ（試聴は解き終えるまで表示の音）。計りかけは役（出力・元・外して聞く音）ごとに 1 つ。
  - **スペクトル**（M17 段 4。`audio::spec`・`audio::spec_average`。式は §18.4 の `kura-spec/1`）：
    - 表示の頼み（`edit_view`・`edit_step`）の `spec`（2 つまで。前と後）が、ポート（ノードの入力 0・出力。ノードがなければ文書の出力）・チャンネル・出力のフレームの区間（先のものほど先に作る）を指す。区間は表示の計画（流し解きの間は握る計画）の時間の写し（`Plan::time_chain` の、ポートより下流の連鎖）でポートのフレームに写し、応えの表示の情報の `spec` に、ポートごとの鍵（ポートの指紋の頭 16 バイトの 16 進）・レート・長さ・式の N・hop・帯の数・写しの区分（出力 → ポート）・置き場にあるチャンクの区間（`ready`）・`pending` を返す。写せない（`Unknown`・`Reset`）・連鎖にないノード・選べないチャンネルは応えに出さない。
    - 作る量：1 つのポートの 1 回の頼みは、置き場の半分をポートの数で分けた量に入るタイルの数（`max_chunks`。48 kHz で 133（タイル 40 ＋ 64 × 491 バイト）、8 kHz で 22。応えの `maxChunks`）まで頼みの順で切る（作ったタイルが同じ頼みのほかのタイルに追い出されない）。表示の公開のあと、裏の仕事の頼み（`work`）は区切りの締め切りの残りで（流し解き → スペクトル → 区間の平均 → 波形の段 → 計りの順）、ほかの頼み（手・表示）は 2 チャンク（`INLINE_CHUNKS`）まで。1 回のまとまりは 8 チャンクと、一時の作業領域（流した標本と帯の値の行）が 8 MiB（`WORK_BYTES`。取り置きには数えない）に入る数の小さいほう。操作中は、前の頼みから鍵が変わったポート（後と、ドラッグしているノードより下流の前）を作らない（画面は前 ＋ 曲線で描く）。`ready`・`pending` は最後に置き場と照らして決め、`pending` なら `work` を真にする。ポートに届く申告した解析が手元にない（流し解きの前）ときは作らない（文書の出力も `missing_solves` で確かめて断る。錠の中で入力の全体を流し解かない）。
    - 標本：文書の出力は、公開した表示の値が区間を覆っていればそこから、なければ出力を区間で流す（`stream_audio`）。ノードのポートは `Engine::stream_node_port` で流す。どちらも窓の前後 2N を足し、区間だけの見積もり（`area`・`port_area`）で待たずに確保し、読みは源の LRU に入れない。
    - 置き場（`Published` の中の `SpecStore`。16 MiB の LRU。量は列に 1 項目 160 バイトを足して数える。`CacheLease::extra` に数える。スペクトログラムと分け合う。置き場の分だけ、持ち続ける分の上限は M13 の 70 MiB（A18）から 86 MiB になる：M17 段 9 の `mem_smoke` の `audio-editor-60min-eq` で、60 分の通しのあとにイコライザ・アナライザ・スペクトログラムの全体を出して 70.9 MiB（EQ なしの同じ通しは 66.6 MiB。利用者の決定。ADR-241）。試聴だけの重ね（§18.7）を使っている間の分はこの上限に含めない）を配信（`/edit/{s}/spec/{key}/{ch}/{段}/{番号}`。アナライザは段 0 で、タイルはチャンク 1 つ）が状態の錠を待たずに読む。鍵は (ポートの鍵, チャンネルの符号, 段, チャンク) で中身は変わらない（immutable）。追い出したタイルは 404 で、フロントは表示を頼み直す。
    - スペクトログラム（M17 段 8。`audio::spectro`。§18.4 の「段 8 で作ったもの」）：表示の頼みの `spectro` が、見えている区間を時間の縮小の段のタイルで作るよう頼む。段は Rust が見えている区間と面の幅から選び、応えの表示の情報の `spectro` に段・1 列のフレームの数・置き場にそろったタイルの区間・進み（`wanted`・`built`）を返す。1 つのポートは 1 回だけ流して要るチャンネルをすべて作り、裏の仕事の区切りは波形の段・計りが残っていれば半分ずつ分け合う。
    - 圧縮量の段（M18 段 5。`audio::dynamics`。§18.8 の「段 5 で作ったもの」）：表示の頼みの `dynamics`（ノード・面の幅・作り始める所）が、ノード（出力の時間の写しの連鎖にあるもの）の表示だけの系列と入力・出力の水準を、波形の段と同じビン（256〜65,536）の列にしたタイルで作るよう頼む。段は Rust が見えている区間と面の幅から選び、応えの表示の情報の `dynamics` に鍵・系列の並び・写し・選んだ段・置き場のタイルの区間（選んだ段とビン 256）・`pending`・全体の量（尺）を返す。作る順は作り始める所のビン 256 のタイル（メーター）→ 見えている区間 → 曲の全体のいちばん粗い段。手・表示の頼みでは 1 チャンクまで、残りは裏の仕事の区切りで。操作中は鍵の変わったノードを作らない。流し解きの間（握る計画にノードがない）は null。
    - 部分の作り直し：文書の出力は、タイルを作った鍵（新しいものから 4 つ。M17 段 8）ごとに、そこからの変わった区間（表示の `changed`。レート・チャンネルが変われば全体、長さが変われば前と今の長さの間も）を貯め、新しい鍵では、貯めた区間 ±(4N − hop) に掛からないチャンクのタイルを、新しい元から順に写す（操作中でも写したものは出す）。写すときと `ready` を出すときに、今の鍵の形を置き場に覚え直す（配信が引ける）。ノードのポートは作り直す。
    - 区間の平均（`edit_spec_average`）（求めるときは要約だけを覚え、タイルは置かない：見えている所のタイルを追い出さない）：中心が区間に入るフレームの P を、3 段で決まった順に f64 で足し（チャンクの中はフレームの順、まとまり（16 チャンク。チャンクの番号で揃える）の中はチャンクの順、全体はまとまりの順。どれも 0 から）、フレームの数で割る（パワーの領域）。最大は帯ごと。dB（f32。−120 で止める）で返す。ノードのポートは、出力の区間を時間の写しでポートに写した区間の包みで求める。すっぽり入るまとまりはまとまりの要約（2 MiB の LRU）、すっぽり入るチャンクはチャンクの要約（帯ごとの和・最大・フレームの数。タイルを作るときにも覚える。4 MiB の LRU）を使い（どちらも `extra` に数える）、端のチャンクだけフレームを求める。値は要約を覚えているかによらない。求めるチャンクの数がタイルの速さの見積もりで 25 ms（`SYNC_BUDGET`）に収まればその場で（流し解きの間と、ポートに届く申告した解析が手元にないときは収まっても予約）、収まらなければ予約して（向きごとに 1 つ・2 つまで）`measuring` を返し、裏の仕事の区切りでタイルのあとに進める（操作中は進めない）。鍵が今のポートと違う予約は捨て、解析が手元にないと断られた予約は待つ。結果は 8 件の LRU（覚えた失敗は、頼み直されたら求め直す）。その場で求めたあとは取り置きを数え直す。式の表（レートごと）も `extra` に数える。表示の情報の `specAverage` に、最後に頼んだ区間（向きごとに 1 つ）の状態（`idle`・`measuring { progress }`・`ready`・`failed`。値は載せない）を毎回載せる。
  - 手測り（`audio/long_tests.rs`。`#[ignore]`。2026-10-31、release・M4 Max・予算 2 GiB・負荷の高い中）：48 kHz ステレオ・16 ビット・60 分（WAV 659 MB・FLAC 592 MB）を見えている 10 秒（8 チャンク）の区間で開き、`work: false` で手を当てる。開くのは WAV（遅延の源）2.7 ms・FLAC（作業用のファイル）3.1 秒、gain・fade・ループ点の手の往復は 0.8〜1.7 ms、操作を足したあとの波形の段の作り直しは区切り 21 回・計算 0.9 秒、ラウドネスは予約から `ready` まで区切り 116 回・計算 5.3 秒（WAV と FLAC で同じ値）、1 回の区切りは最大 47 ms。この手測りのときのフロントは手が止まって 150 ms ごとに頼み直したので、実際の待ちは 60 分で波形の段が約 4 秒・ラウドネスが約 20 秒だった（段 7 で応えのたびに頼むようにした。docs/design.md §3.1「音声エディタ」。測り直しは段 7 の実測）。
  - 実測（F15。2026-11-01、release・M4 Max。条件は 2 つ：`kura-devtools bench edit --audio-minutes 60 --only 11` と `mem_smoke` の `audio-editor-60min` は予算 4 GiB（物理メモリからの既定。取り置き 1 GiB）・プレビューのプール 3・アプリのコーデックの組、A18 は予算 2 GiB・プレビューのプール 1（偽のファクトリのコア 2）・固定の段のコーデック。区間は 3 つとも上限の 48 チャンクの最悪の形）：開くのは 13.5 ms（遅延の源）。1 手の往復（bench。手 → 表示の区間の値）の p50／p95 は、フェードインの終わり 1.5／1.8 ms・trim の終わり 0.23／0.30 ms・ループ点 0.22／0.29 ms・gain（全体に効く）5.4／5.7 ms（ロードの高い回は約 2 倍で、最悪は gain の p95 15.7 ms）。裏の仕事のあとの最初の gain は 16〜21 ms（A18 の 1 スレッドの数。bench はこの手を慣らしに含めていて記録していない。裏の仕事が全体を流して源の LRU から区間のチャンクを追い出すため。段 7）。裏の仕事を続けて頼んだ計算は、波形の段が 0.6〜1.2 秒・ラウドネスまで 2.4〜5.2 秒（区切り 59〜118 回。1 回の区切りは 43〜57 ms で、40 ms を窓 1 つぶん越える）。持ち続ける分（extra）は手のあと 48.1 MiB・最大 66.8 MiB。プロセスの山（`mem_smoke`。footprint − 基準）は 237〜317 MiB で、エディタの見積もり（キャッシュ 64.0 ＋ 確保のピーク 51.0 ＋ extra 66.7 ＝ 181.7 MiB）は生きている確保の山（174.8 MiB）を上回る。山との差は解放した 256 KiB のチャンクを libmalloc が抱える分（確保器が OS へすぐ返すのは 1 MiB 以上。`MallocSpaceEfficient=1` では山 96.9 MiB）で、段 3 の保存と同じ原因。`audio-editor-60min` の判定は暫定で、N ＝ 保存の N ＋ 70 MiB（326 MiB）・見積もり × 1.25 ＋ 4 MiB ＋ 96 MiB（`CHUNK_SLACK`。保存と同じ。見積もりはキャッシュの最大（入力の源の LRU の上限を含む）＋ 確保の見積もりのピークの最大 ＋ extra の最大）の両方以下で、extra ≤ 70 MiB にし（実測はどの回も通り、余裕は最小 9 MiB）、段 7 で締めた（次の項）。
  - 段 7 の実測（2026-11-06、release・M4 Max・ほかの担当が動いていてロードアベレージ 10〜17。条件は F15 と同じ。全部を直したあとの値と画面の往復は docs/architecture.md §13 の「M13 の実測」）：裏の仕事の読みを源の LRU に入れない（§9.11 の読み通し）ので、裏の仕事のあとの最初の gain の手は区間を読み直さない（A18：源の読み 0 チャンク・往復 7.6 ms。前は 16〜21 ms）。生きている確保の山は 174.8 → 143.8 MiB（gain の手で、いっぱいの LRU のまま区間を読み直さない分）。区切りをチャンクごとに締め切るので、1 回の区切り（bench の 1 回の頼み。表示を描く分と段の組み立てを含む）の最大は 41.1〜45.6 ms（前は 43〜57 ms）。裏の仕事の計算は波形の段が 0.69〜0.86 秒（17〜21 回）・ラウドネスまで 2.47〜3.00 秒（61〜73 回）で、前と同じ程度（F15 の 1 回目 0.62・2.39 秒。A18 の波形の段の作り直しは 26〜27 回・1.05〜1.09 秒で、源はどのチャンクも 1 回だけ読む）。1 手の往復の p50／p95 は、フェードインの終わり 1.6／1.9〜2.1 ms・trim の終わり 0.25〜0.27／0.30〜0.38 ms・ループ点 0.24／0.27〜0.29 ms・gain 5.6〜5.8／6.0〜6.1 ms（2 回）。省メモリの設定（§12.10。ADR-183）の比べ（2026-11-06、ロード 4〜5）：`mem_smoke` の `audio-editor-60min` の通しは設定なし 187〜257 MiB（3 回。見積もり 181.8 × 1.25 ＋ 4 MiB ＝ 231 MiB を超える回がある）、ありで 96.9〜97.0 MiB（山 143.8 MiB より下。読み通しの山には触っていないページが入る）。60 分の gain の手は 5.4 → 6.2〜6.4 ms（p50）、波形の段は 648 → 730 ms、ラウドネスまで 2.42〜2.49 → 2.68〜2.74 秒、1 回の区切りの最大は 41.1 → 41.3〜41.6 ms。判定は N ＝ 保存の N ＋ 70 MiB（262 MiB）・見積もり × 1.25 ＋ 4 MiB に戻した。
- 実測（M4 Max・release。`tests/bench_session.rs`）：筆 1 本（500 点）の追記の手は p95 8.0〜12.5 µs（筆 999〜5 万本の文書）、引数の変更の手は p50 1.9 µs、undo・redo は約 1 ns、開くのは 3.1 ms（999 本）〜166 ms（5 万本）。5 万本の文書の `to_graph` は 24 ms、正規の JSON は 140 ms（保存・下書きの道。to_graph を通さずに直接書けば縮められる）。

**音声エディタの受け入れ**（M13 段 4。`crates/kura-core/src/edit/editor/audio/` の `*_tests.rs` と各モジュールの `tests`。src-tauri は `protocol.rs` の `edit_audio_routes_are_served_from_the_open_editor`（200・no-store・immutable・404・416・503・4 つのヘッダ・ほかの WebView は 403・閉じたら 404）、`commands/edit.rs` の `steps_are_read_from_the_front_json`（`handle`）・`results_serialize_for_the_front`（音声の表示・`originalFormat`）・`formats_serialize_for_the_front`、kura-core の `serve.rs` の `cache_control_by_route`・`parses_edit_audio_routes`）：

| ID | 内容 | テスト |
|---|---|---|
| A1 | WAV・AIFF・アンカーは遅延の源で開く（入力は中身を持たない）。アンカーは見出しの記録が DB と同じときだけ遅延で、違えば丸ごと読み直す。どちらでも元の読み取りのデコーダは記録のもの。FLAC は境以下なら丸ごと読み、超えれば作業用のファイル。アンカーが遅延で使えない長い音声は `TooLarge`（作業用のファイル・取り置き・エディタを残さない）。`SourceInfo.audio` が正しい。開くと試聴の置き場が空になる。画像・音声のほかは断る | `session_tests` の `wav_opens_lazily_and_flac_whole`・`anchored_audio_opens_lazily_with_the_recorded_decoder`・`long_whole_reads_open_from_a_work_file`・`anchored_long_audio_that_cannot_be_used_lazily_is_too_large`・`other_kinds_are_refused`、`source.rs` の `limits_follow_the_budget`・`opens_as_source_follows_the_first_stage` |
| A2 | 閉じると取り置き・対話・持ち続ける分が 0（NFR-17）。公開した表示・入力も外れる | `closing_releases_everything` |
| A3 | 短い音声は表示の範囲が全体（表示の値は由来 `Exact`）。長い音声は頼んだ区間だけをチャンクに揃えて、48 チャンクまで | `short_audio_is_whole_and_long_audio_is_spans`、`mod.rs` の `view_area_is_whole_for_short_and_spans_for_long_audio`・`chunk_runs_merge_neighbours_without_folding` |
| A4 | 手の `changed`（§12.6 の refine：推論の範囲から、前の表示とチャンクの実体を共有するものを外し、長さの変わったチャンクは新しい長さで切って報告する。長さそのものは `frames` で分かる）：fade の長さは区間、既存の set_loop の引数だけの手は空で `metaChanged`。trim の終わり（始まりは同じ。足す手・引数の手）は長さの変わったチャンクだけで、チャンクの境で縮めれば空、境でなければ最後のチャンク（新しい長さまで）。足す手は手の前の状態によっては実体を共有せず、残った全区間の `Spans`（多めの報告。set_loop を足す手、手を当てていない遅延の入力の上・gain の直後に trim を足す手） | `changed_spans_follow_the_edit` |
| A5 | 予算：長い音声の 1 手は区間の分だけを描き、持ち続ける分（`extra`）は公開した区間の表示の値だけ。入力は遅延のまま | `long_audio_steps_hold_only_the_spans` |
| A6 | `samplesId` は同じ標本で同じ（取り消しで戻る）。量子化を変えると変わる | `samples_id_follows_the_samples` |
| A7 | `/edit/{s}/{rev}/pcm`：公開した rev の有効な区間は `render` の同じ区間と標本が同じ（kura チャンクのデコーダは `kura-edit/1:{samplesId}`）。直前の rev は取れ、その前の rev・表示の値に覆われない区間は 404、範囲の外は 416。同じ rev のまま区間を替えて描き直しても、直前の表示が覆う区間は取れる。元の PCM（`/edit/{s}/input/pcm`）は元の値・元のデコーダ | `serve_tests` の `edit_pcm_matches_the_render`・`edit_pcm_outside_the_drawn_spans_is_not_found`・`edit_pcm_of_the_same_rev_reads_the_previous_spans_too` |
| A8 | 波形の段：短い音声は手の中で直し、公開した段は出力を `compute` したものと同じ。長い音声は裏の仕事で小分けに進めても同じで、直している間は前の段を配る | `peaks_tests` の `peaks_follow_each_step`・`long_peaks_are_rebuilt_in_the_background`・`background_peaks_stop_mid_window_and_resume`（段 7：区切りに渡したチャンクの数だけ流し、窓の途中で止まって続きから流しても `compute` と同じ）、`peaks.rs` の `windows_near_the_visible_span_come_first`・`canceled_assembly_keeps_the_run`・`dirty_accumulates`、`slice.rs` の `fit_ends_within_one_chunk_after_the_deadline`・`pace_is_a_moving_average_per_chunk`・`limits_stop_at_the_deadline_or_the_count` |
| A9 | 土台：手を当てていない元はライブラリの解析の段を開いた瞬間に出し、全体に効く手で作り直す。長い音声のライブラリの段は粗い段だけなので仮の世代（`pending`）で出し、裏の仕事で全体を作って新しい世代で出す。下書きから開くと土台は手の前の波形の仮の段。同じ世代のタイルは二度と変わらない | `library_peaks_are_the_base`・`long_draft_shows_the_library_peaks_until_rebuilt`・`draft_base_is_provisional_and_generations_never_change` |
| A10 | `/edit/{s}/{peaks.rev}/peaks/{bin}/{tile}` の並びが共有のベクタ（`crates/kura-core/tests/vectors/edit/peaks_tile.json`）と同じ。古い世代・ない段・範囲の外は 404 | `peaks_tiles_are_served_by_rev`、`peaks.rs` の `tiles_match_the_shared_vector`・`tiles_split_the_level_by_1024_bins` |
| A11 | `sourceMap`・`nodes[].marks`：trim → resample → fade → set_loop の文書で、元への写しと各ノードの印が出力のフレームと合う。fade → trim・resample のフェードの見かけの始まり・終わりが、描いた標本のゲインと合う（継ぎ目・写せない写しは null） | `handles_tests` の `source_map_and_marks_follow_the_chain`・`fade_marks_extend_to_the_apparent_start_and_end`、`timeline.rs` の `trim_then_resample_maps_to_the_source`・`segments_can_split_into_several_pieces`・`forward_line_extends_the_mapping_of_the_visible_part`・`forward_line_refuses_seams_and_unknown_maps`、`handles.rs` の `fade_marks_without_downstream`・`fade_marks_refuse_seams_and_unknown_maps` |
| A12 | `Step::Handle`：ノードがなければ末尾に足し、あれば `SetParams`。下流に resample があっても、写した引数でその位置に効く。preview → commitPreview で 1 手、外したノードは確定で有効に戻る（1 手）。merge の手は有効なノードでも外したノードでも ⌘Z 1 回で戻る。写せない・操作の違う手は断り、状態を変えない。切り詰めの道具の流れ（後ろに `end: null` の trim があっても前の trim を広げられる）、下げるレートでの端、下流の trim の終わりまでのフェードインとフェードを消す手 | `handles_map_back_through_the_chain`・`handle_drags_are_one_step_and_refusals_keep_the_state`・`the_trim_tool_flow`・`the_trim_tool_widens_an_earlier_trim`・`handle_ends_survive_downsampling`・`merged_handle_steps_undo_at_once`・`fade_in_can_reach_the_end_of_a_downstream_trim`・`fades_can_be_cleared_through_a_downstream_trim` |
| A13 | `edit_snap`：公開した表示の値（短い音声の `Exact`・長い音声の区間の継ぎはぎ）から読んでも、表示の外を描いて読んでも、全体の描画のゼロ交差と同じ。半径の内だけを返し、半径は 4,096 で切る。表示を止めない（`Latest` の世代を払い出さずに錠を待ち、描いている途中の手の表示は公開される） | `query_tests` の `snap_finds_the_nearest_zero_crossing`・`snap_and_measure_do_not_supersede_a_render`、`snap.rs` の `nearest_crossings`・`crossings_stay_within_the_radius` |
| A14 | `edit_measure`：短い音声はその場で計って `ready`（`audio.loudness` を全体の描画に当てたものと同じ）。出力の指紋ごとに覚え、表示の情報にも載る。「短い」は全体を描く見積もり（上流を含む）で決める。描いている途中の表示を止めない（`Latest` の世代を払い出さない） | `measure_matches_the_analysis_of_the_render`・`measure_judges_the_whole_render_not_the_output`・`query_tests` の `snap_and_measure_do_not_supersede_a_render`、`measure.rs` の `results_are_kept_by_samples_id` |
| A15 | 直接読めない形式（FLAC）の長い音声を作業用のファイルで開き、閉じると消える。予算が空いていなければ `Busy`、中止（作業用のファイルの口・ライブラリを閉じる・開く途中の中止の口 `cancel_open`）で止まり書きかけ・取り置き・確保を残さない。`cancel_open` は開き終えたエディタ・別のアイテムには効かない。形は予算の中で読む。流しを断る段は次の段へ回し、全段が断れば何も残さない。道具がなければ `ToolMissing`、作る前の空き・書き込みの誤りは置き場の誤り。試聴の `/pcm` とエディタが同じファイルを使い回し、ほかのアイテムを開くと試聴のファイルを先に手放す。`/pcm` の空き不足は丸ごと読みに落とし、落とせなければ 507 | `work_tests` の `long_flac_opens_from_a_work_file_and_closing_removes_it`・`work_file_is_refused_when_the_budget_is_busy`・`work_file_creation_stops_on_cancel`・`cancel_open_leaves_opened_editors_and_other_items_alone`・`opening_reads_the_shape_only_inside_the_budget`・`wav_variant_opening_reads_the_shape_only_inside_the_budget`・`wav_variant_opening_stops_on_cancel`・`a_stage_refusing_the_stream_falls_through_to_the_next_stage`・`every_stage_refusing_the_stream_fails_without_leftovers`・`a_missing_tool_is_reported_as_tool_missing`・`work_file_errors_keep_their_kind`・`pcm_reads_long_flac_from_the_work_file_shared_with_the_editor`・`opening_another_item_releases_the_auditioned_work_file_first`・`pcm_reads_the_shape_only_inside_the_budget`・`pcm_wav_variant_reads_the_shape_only_inside_the_budget`・`pcm_wav_variant_stops_when_the_library_closes`・`pcm_without_disk_space_is_507_when_it_cannot_read_whole`・`pcm_without_disk_space_falls_back_to_the_whole_read`、`source.rs` の `write_errors_are_kept_apart_from_read_errors` |
| A16 | 長い音声の計りが裏の仕事で進み、結果が全体の解析とビット単位で同じ（結果の LRU に入る）。操作中は進めない。確定の表示で標本が替わったら捨て、仮の表示では残す（`cancelPreview` で戻れば続きから）。窓の途中の中止はその窓を流し直す | `measure_tests` の `long_measure_runs_in_the_background_and_equals_the_whole_analysis`・`long_measure_waits_while_interacting_and_drops_stale_runs`・`long_measure_survives_a_canceled_preview`・`long_measure_redoes_a_window_canceled_midway`・`long_measure_stops_mid_window_and_resumes_bit_exact`（段 7：窓の途中で止まり、渡した数だけ進み、計り終えた値が全体の解析とビット単位で同じ）・`background_work_keeps_the_visible_chunks_in_the_source_lru`（段 7：裏の仕事のあとの手が区間を源から読み直さない） |
| A17 | `edit_formats`：ffmpeg のない組で mp3 は `available: false`・`missingTool: "ffmpeg"`・`fallback: "ogg"`（保存は `FormatUnavailable`）。偽の ffmpeg の組へ入れ替えると開いたままでも mp3 が書けて代わりは null。書き手はあるが形（96 kHz・3 チャンネル以上など）が合わなければ `missingTool: null`。9 チャンネルの代わりは wav、画像の代わりは png。`current` は保存が解く形式（`Keep` は元の形式。元と違う形式で保存したあとも） | `query_tests` の `formats_follow_the_current_codecs`・`keep_resolves_to_the_original_format_after_saving_as_another`、`formats.rs` の `mp3_without_ffmpeg_is_unavailable_and_falls_back_to_ogg`・`current_is_the_format_the_save_resolves`・`missing_tool_tells_a_missing_writer_from_a_shape_it_cannot_write`・`fallback_follows_the_save_check` |
| A19 | 長い音声で状態の表を解き直す手は、錠の中で解かずに前の rev の表示（値は前の計画の描画と同じ・頼んだ区間・`solving`・`work`）を返し、先読みの区間も前の計画で描く。区切り（チャンクの数）で進めて解き終えると新しい rev の表示（全体の描画と同じ。`changed` あり） | `solve_tests` の `heavy_steps_draw_the_held_plan_until_solved` |
| A20 | 仕事は要る結果の鍵の列で見分ける：下流の gain の手では進みが残り、EQ の引数を変えると最初から。操作中でも `work: true` なら進む | `solve_tests` の `the_job_follows_the_needed_tables` |
| A21 | 解いている間は、ゼロ交差（表示の rev の計画で読む）・計り（予約だけ）・裏の仕事が錠の中で表を解かない。取り消しで前の計画に戻ると、表がキャッシュに残っていれば今の計画ですぐ描く | `solve_tests` の `queries_do_not_solve_while_solving` |
| A22 | 境は推定で決める：短い音声の 1 段は手の中で解き、48 段（推定が 25 ms 超）は裏の仕事になり、計りはその場で計らない | `solve_tests` の `the_boundary_decides_by_the_estimate` |
| A23 | 表示が古い間、写しの列が表示した計画と違うハンドルの手（EQ の上流の trim の道具で対象を外した直後）は断り、解き終えれば通る。写しが同じ手は通る | `solve_tests` の `handles_wait_while_the_time_map_differs` |
| A24 | 正規化の手前の手も同じ道に乗る | `solve_tests` の `normalize_rides_the_same_path` |
| A25 | 閉じると仕事・握った表・取り置きがすべて戻る | `solve_tests` の `closing_drops_the_job_and_the_held_tables` |
| A26 | 源が途中から読めないなど誤りが続く仕事は、捨てて錠の中で解く道で描き、表示の失敗として知らせる（「変更を反映しています」のままにしない） | `solve_tests` の `persistent_errors_fall_back_and_report` |
| A27 | 仕事が解いた上流の結果がキャッシュから消えても（駐車の `clear`）、解き終えた区切りで錠の中で解き直さない | `solve_tests` の `solved_tables_survive_a_cleared_cache` |
| A28 | スペクトル（M17 段 4）：表示の頼みの `spec` で、文書の出力の頼んだ区間のチャンクのタイルを作って公開し、配信が返す（手・表示の頼みでは 2 チャンクまで、残りは `pending` で裏の仕事が作る）。値は全体の描画に `kura-spec/1` を当てたものと同じ。作っていないチャンク・ほかのチャンネルは 404 | `spec_tests` の `output_tiles_match_the_whole_render` |
| A29 | 操作中は、前の頼みから鍵が変わったポート（手ごとに変わる後）を作らない。鍵が変わらなければ作る。選べないチャンネル（モノラルの M）は応えに出さない | `spec_tests` の `interacting_does_not_build_changed_ports` |
| A30 | 部分の作り直し：出力の後ろだけを変える手では、変わった区間 ±(4N − hop) に掛からないチャンクのタイルを前の鍵から写し（操作中でも出す。値は新しい文書を全体で描いたものと同じ）、掛かるチャンクは写さずに作り直す。全体を変える手では写さない | `spec_tests` の `unchanged_chunks_are_copied_to_the_new_key` |
| A31 | 区間の平均：求めるチャンクが少なければその場で返し、値は全体の描画から求めたもの（チャンク・まとまり・全体の 3 段の順に足したもの）と同じ。すっぽり入るチャンクは要約（とタイル）を覚え、選び直すと端だけ。空の区間はフレーム 0。選べないチャンネルは断る | `spec_tests` の `averages_match_the_whole_render`、`spec_average.rs` の `tests` |
| A32 | 長い区間の平均は予約して `measuring`、裏の仕事の区切りで進めて表示の `specAverage` が `ready` になり、頼み直すと値が返る（全体の描画から求めたものと同じ）。要約があれば端だけなのでその場で。出力が変わると予約を捨てる（`idle`） | `spec_tests` の `long_averages_run_in_the_background` |
| A33 | ノードの入力・出力（前と後）のタイル：区間は出力のフレームで頼み、下流の時間の写し（trim）でポートのフレームに写す（応えに写しの区分）。値はそのノードまでの文書を全体で描いたものと同じ。操作中は前（入力）だけを作る。連鎖にないノードは応えに出さない | `spec_tests` の `node_ports_follow_the_time_map` |
| A35 | 短い音声（全体を描く）は公開した表示の値から読んで作り、値は全体の描画にかけたものと同じ | `spec_tests` の `short_audio_reads_the_shown_value` |
| A36 | 1 つのポートの 1 回の頼みは置き場に収まる数（`max_chunks`）まで頼みの順で切り、作ったタイルが追い出されない。`pending` は置き場と照らす | `spec_tests` の `requests_are_capped_to_the_store` |
| A37 | 下流に resample があるノードのポートは、出力のフレームをレートの比でポートのフレームに写す（値はそのノードまでの文書の全体の描画と同じ） | `spec_tests` の `node_ports_follow_a_resample` |
| A34 | ノードの入力の区間の平均：出力の区間をポートに写して求め、値はそのノードまでの文書の全体の描画から求めたものと同じ | `spec_tests` の `node_port_averages_follow_the_time_map` |
| A18 | 60 分（48 kHz ステレオ・16 ビットの WAV を一時のディレクトリに書く）を 10 分の位置から 48 チャンクの区間で開き、gain・fade・trim の終わり・ループ点を足す手と引数の手の 8 手：どの手も全体に落ちず（`fallbacks`・全体を描いたノードが 0）、描いたチャンクはノード × 48 まで・公開した表示は区間の中だけ。源の読みは開いて 8 手で 48 チャンクまで（段がそろったあとの fade は `PEAKS_SYNC_FRAMES` まで、gain は 0：裏の仕事の読みは源の LRU に入れないので区間が残る。段 7）。持ち続ける分（`extra`）は裏の仕事で波形の段を組み直す間も 70 MiB 以下。閉じると取り置き・確保・持ち続ける分・作業用のファイルが 0 | `long_tests.rs` の `a18_sixty_minutes_one_step_draws_only_the_spans`（`#[ignore]`。測るための口 `Editor::audio_counts`） |
| A40 | 圧縮量の段（M18 段 5）：コンプのノードの段を、メーターのビン 256 のタイル（作り始める所とその次）→ 見えている区間の段 → 曲の全体のいちばん粗い段の順に作り（手・表示の頼みでは 1 チャンクまで、残りは裏の仕事の区切りで）、配るタイルは全体を流した系列・入力・出力をビンごとに素朴に縮めたものと同じ。全体の最も低い値・最も高い値（尺）も同じ。作っていない段・欠けたタイル・知らない鍵は 404 | `dynamics_tests` の `dynamics_tiles_match_the_whole_stream` |
| A41 | 拡大した区間は細かい段で作る（見えている区間 2 チャンクを 1,000 画素で：ビン 256）。系列を出さないノード・ないノードは状態を出さない | `dynamics_tests` の `zoomed_views_use_fine_bins` |
| A42 | 操作中は、前の頼みから鍵が変わったノードを作らない（画面は前の鍵の絵のまま）。手を離して確定すれば新しい鍵で作る | `dynamics_tests` の `interacting_keeps_the_old_key` |
| A43 | 選ぶノードを替えて戻っても、曲の全体を流し直さず尺も同じ（チャンクの要約を鍵ごとに持つ）。いちばん粗い段が置き場から追い出されても全体の分は作り直さない。見えている区間のタイルが追い出されたら作り直して同じものを配り、操作中でも鍵が前の頼みと同じなら作る | `dynamics_tests` の `switching_nodes_keeps_the_whole_extent` |

保存に貸す入力の受け入れ S24 は §14.1、エンジンの口の E45〜E47 は §17。

### 12.13 配信（M11・M12）

- M11 で入れたもの（ライブラリのファイル。どれも中身のハッシュから決まる。architecture.md §4）：波形の段 `/peaks/{hash}`（解析のジョブが置いた `kura-peaks`。immutable）、試聴の PCM `/pcm/{hash}/{start}-{end}`（元の中身をエンジンのコーデックの組で読み、フレームの半開区間を WAV にする。kura チャンクに同じ読み取りのループ点・長さ・デコーダの識別子。キャッシュしない）、アニメの帯 `/anim/{hash}/1`（`item_anim_get` が作った PNG。末尾は帯の並べ方の版。immutable で、格子の帯は `?r=`）。
- M12（段 4）：`kura://localhost/edit/{session}/{rev}/…` の画像のタイル（下の「URL の形」）。音声の PCM（出力・元）と波形の段のタイルは M13 段 4（下の「音声のルート」）。`{rev}` は中身から決まる番号ではない（同じ中身に別の番号が付くこともある）が、セッションの中で番号を使い回さないので、同じ（セッション, rev）の中身は変わらない（応答を覚えてよい）。undo・redo は戻った先の手の番号を返すので、前に取ったタイルがそのまま使える。
- 手のあとは、変わったタイル（`render_view` の `changed`。§12.6・§12.8）だけを取り直す。
- **URL の形**（M12 の段 4。kura-core の `edit::editor::tile`、docs/architecture.md §4）：画像のタイルは `/edit/{session}/{rev}/{段}/{frame}/{tx}/{ty}`（M13 段 4 で `pcm`・`input/pcm`・`peaks` を足した。下の「音声のルート」）。段とタイルの位置だけを URL に入れ、表示する範囲（ビューポート）と段の求めは IPC（`edit_step`・`edit_view`）で渡す（段は Rust が決めて結果の `view.level` で返す）。タイルは 1 辺 256（`VIEW_TILE`）、フレームの画像の座標（右端・下端は小さい）。フロントは変わったタイルを、いつも結果の今の rev・段で取る（変わっていないタイルは手元に持っているものを使う）。
  - `session` は再起動をまたいで重ならない値（時刻・プロセス番号・通し番号のダイジェストの 16 桁 ＋ 通し番号。小文字の 16 進）。(session, rev, 段, フレーム, タイル) の中身は変わらないので `Cache-Control: public, max-age=31536000, immutable`。
  - 応えるのは、rev と段が、エディタが表示した今か直前の表示（`published`）と同じで、そのタイルが有効なときだけ（ほかは 404。閉じたセッション・知らないセッションも 404、エンジンがなければ 503）。配信は表示を写して読み、描いている途中の錠を待たない。
  - 中身はどの画素の形式でも RGBA8（ストレート。16 ビットは四捨五入、パレットは色に。`editor::tests` の `tiles_convert_every_pixel_format`（パレット・16 ビット・グレーとアルファ、右端・下端のタイル、RGBA8 と PNG）・`tiles_follow_the_viewed_frame`（フレームの列：見ているフレームだけを描く））。拡張子なし（か `.rgba`）は行を詰めた非圧縮（`w × h × 4`。`application/octet-stream`）、`.png` は PNG（速い圧縮。`image/png`。エディタのプレビューのプールで書く）。どちらにするかは段 5 で WebKit で測って決める。
  - 受け口（main の WebView だけ・Origin・GET/HEAD と 4 つのヘッダ）は他の経路と同じ（`serve::access`）。
- **音声のルート**（M13 段 4。kura-core の `edit::editor::audio::serve`・`audio::peaks`、src-tauri の `protocol.rs`。docs/architecture.md §4）：
  - `/edit/{session}/{rev}/pcm/{a}-{b}`：エディタが公開した今か直前の表示のうち、rev が同じで区間 [a, b) を有効なチャンクで覆うもの（今 → 直前の順。同じ rev のまま区間を替えて描き直しても、直前の表示が覆う区間は配る）の出力の PCM。M11 の WAV（`asset::pcm::write_wav`。並びと標本の形式の決め方は `/pcm` と同じ）で、kura チャンクは `{ start: a, total: 今の出力の長さ, loop: 出力のループ（始まり < 終わり ≤ 長さのものだけ）, decoder: "kura-edit/1:" + samplesId }`。`Cache-Control: no-store`。フロントは結果の `valid` に入った区間だけを取り、デコーダの欄で今の `samplesId` の標本か確かめる。
  - `/edit/{session}/input/pcm/{a}-{b}`：元（文書の入力）の PCM（聞き比べの「元」）。遅延の値なら源の LRU を通って読む。kura チャンクは `{ start: a, total: 元の長さ, loop: 元のループ, decoder: 元の読み取りのデコーダ }`。no-store。
  - `/edit/{session}/{世代}/peaks/{bin}/{tile}`：公開した今か直前の波形の段（世代は表示の情報の `peaks.rev`。文書の rev ではない）の、段 `bin`（`PEAK_BINS` のどれか。1 ビンのフレーム数）のタイル `tile`（1,024 ビンずつ）。`application/octet-stream`。(セッション, 世代, 段, タイル) の中身は変わらないので immutable。
  - 断る条件：PCM は、エディタがない・セッションが違う・音声でない・rev が公開した今か直前でない・区間が有効なチャンクに覆われないと 404、`start < end ≤ 長さ` でない・浮動小数で 64 MiB を超えると 416、エンジンがない・予算（写す分と書く分を対話で待たずに確保する。`/pcm` と同じ）が空いていないと 503（`asset::pcm::PcmError`）。作業用のファイルを作らないので 507 にはならない。波形の段は、その世代の段が公開されていない・`bin` の段がない・`tile` が範囲の外は 404、エンジンがなければ 503（`TileError`）。綴りは `parse_edit` が読む：セッションの次が `input` なら `pcm` と区間、そうでなければ rev（10 進）を読み、次が `pcm`・`peaks`・段（10 進なので綴りは重ならない）で分ける。区間は `/pcm` と同じく `start < end` の 10 進（等しい・逆・あふれ・片側だけは 404）。
  - どれも `published` の錠を短く持って写すだけで、描いている途中の錠を待たない（`Editor::published_audio_covering`・`published_peaks`・`published_input`）。
  - 波形の段のタイルの並び（リトルエンディアン。TS と共有のベクタ `crates/kura-core/tests/vectors/edit/peaks_tile.json` が正。TS の読み手は `src/features/editor/audio/peakTiles.ts`）。60 分の 48 kHz の最も細かい段（256）は 660 枚（1 枚約 8 KiB）、引いて見ているときは最も粗い段の 3 枚ほどを取る：

```text
0   [4] "kpt1"            magic と並びの版
4   u16 チャンネル数 C
6   u16 0（予約）
8   u32 bin（1 ビンのフレーム数）
12  u32 tile（タイルの番号。ビン tile × 1024 から）
16  u32 count（このタイルのビンの数。1〜1024。最後のタイルだけ短い）
20  u32 0（予約）
24  u64 frames（その段の音声のフレーム数）
32  count × C × [min i16, max i16]   ビンの順 → チャンネルの順（kura-peaks の段のデータと同じ並び）
```

- CORS はアプリの origin だけ、受け付けるのは main の WebView だけにする。この受け口（ラベル・Origin・メソッドの判定と、ACAO・`CSP: sandbox`・`nosniff`）と CSP の `connect-src`・`font-src` は M11 で入れた（判定は kura-core の純粋な関数 `serve::access`。architecture.md §4.1・ADR-155）。`/edit/…` も同じ受け口を通る。
- ライブラリのファイル（元の中身）の試聴の PCM は M11 の `/pcm/{hash}/{start}-{end}`、編集中のもの（文書を当てた値）は `/edit/{session}/{rev}/…` で配る（architecture.md §4）。

## 13. エラー・中止・上限・安全

```rust
pub enum EngineError {
    Invalid(Issues),                 // 検証（ノード・引数・理由。未知の操作・新しすぎる版もここ）
    Unsupported(String),             // 扱えない形式など
    Limit(String),                   // 上限（推論の段階でも、描くときの入力の照合でも出す）
    Canceled,
    Decode { codec: String, message: String },   // どの入力かは、読む側（kura-core のジョブ）が付ける
    Encode { codec: String, message: String },
    CodecMissing { tool: String },   // kura-core の ToolMissing へ
    Mismatch(Mismatch),              // 作り直しで記録と食い違った（SourceChanged・DecoderGone・AnchorBroken。段 9。§9.4）
    Io(std::io::Error),
    Internal(String),                // 不変条件が破れた・操作の推論と実際が違う（panic しない）
    AtNode { node: NodeId, source: Box<EngineError> },  // 描くときにノードで起きた Unsupported・Limit・読み書きのエラー（段 5）
}
pub trait Monitor: Sync { fn canceled(&self) -> bool; fn progress(&self, done: u64, total: u64) {} }
pub struct Limits { max_dim, max_pixels, max_frames, max_value_bytes, max_audio_frames, max_channels, max_nodes,
                    max_sample_rate /* 768kHz */, max_markers /* 1 万 */, max_meta_bytes /* 16MiB：ICC・テキスト・名前の合計 */ }
```

- 警告（メタデータを落とした、16 ビットを 8 ビットにした、sRGB とみなして混ぜた）は `Rendered.warnings` に入れ、保存の確認に出す。
- 描くときのエラーには、どのノードで起きたかを付ける：`Invalid` は指摘の `node` に、`Unsupported`・`Limit`・`Decode`・`Encode` は `EngineError::AtNode { node, source }` で包む（`code()` は中身の種類、`root()` で中身、`node()` でノード）。中止と内部の誤りは包まない。上限を超える大きさの指摘は、どの操作でも `IssueCode::TooLarge`（原因の引数を `param` に）。配列の引数（描画の動作など）の誤りは、推論でも実行でも、文言の頭に何番目か（「動作 i：」）を付ける。
- 中止：`par_blocks` がブロックの合間で `canceled()` を見るので、ほとんどの操作は自動で中止に対応する。操作は最初に `cx.check()` を呼ぶ（何もしない近道でも）。適合テストは、操作の中の 1〜4 回目の確認で中止できることを確かめる（E24）。段 10 から、キャッシュの道・範囲の描画・継ぎはぎ・継ぎ目の縮小の途中の中止も `Canceled` で、中止したノードの値はキャッシュに残らない（描き終えた前段の完全な値は残ってよい）。予約（§12.9）で新しい要求に取って代わられた描画も `Canceled`。
- メモリの予算（§12.10。段 10）：足りないときは `Limit`（`code()` は `TooLarge`）。全体を超える見込みの計画は、描く前に「メモリの予算を超える見込みです（見積もり … バイト。予算は … バイト）」で断る。エディタでキャッシュを追い出しても足りなければ「メモリの予算が足りません（見積もり … バイト。キャッシュを追い出しても、固定した値と入力で … バイトを使っています。予算は … バイト）」。どちらも操作は 1 つも動かない（E25）。一括が予算を待っている間の中止は `Canceled`（2 ms ごとに見る）で、使用量と待ちの列は変えない。
- 描くときの入力の値は、計画を作ったときの形と上限に照らしてから使う（ヘッダの形と実際のデコードの結果が食い違う場合に、上限を超えた値を描かない）。
- 進捗：ジョブ（kura-core）が `Monitor` を実装し、既存の `JobContext::progress` につなぐ。
- 上限の既定：1 辺 32,768px、画素数 2²⁸、ノード数・点の数・音声の長さも上限を持つ。設定で変えられる。
- **安全**（ダウンロードしたファイルも読むので）：
  - ヘッダから大きさを読み、`u64` の `checked_mul` で見積もり、上限（`Limits`）で判断してから `try_reserve_exact` で確保する。メモリの予算（§12.10）は、デコーダの中ではなく読む前に、呼び手が形とデコーダの作業領域の倍率（§9.9）を含む見積もりで確保する（デコーダには `Limits` だけを渡す。macOS では大きな確保も失敗しないので、確保の失敗では予算を守れない）。
  - zlib の展開は期待する大きさ（aseprite の cel なら幅 × 高さ × 画素の大きさちょうど）の上限付きの領域にだけ行う。超えたり余ったりしたら壊れたファイルとして扱う。第三者のデコーダの上限（png の `Limits` など）も `Limits` から設定する。
  - 第三者のデコーダの境界では `catch_unwind` してエラーに変える（自分のコードでは panic を禁じたまま）。
  - SVG の外部の参照（file・http）は拒否する（NFR-10）。DTD の実体の展開（入れ子を含む）と `<use>` の展開は、usvg に渡す前に見積もって上限で断る。SVG のファイルは 16 MiB まで。文字のレイアウトの手間（塊の字の数の 2 乗・span ごとの形にし直し・フォントを選ぶ手間・textPath の区間と拡大と弧長の精度）も usvg に渡す前に見積もり、1 件 100 ms ほどで断る（§9.5。M11 の検証 S1・検証のあとの確認 R1）。
  - SVG は、アプリでは別のプロセス（アプリ自身を `--kura-svg-worker` 付きで起動した子）で読み、形 2 秒・値 10 秒で子を止める（M11 の決定 23。§9.5）。子を起動・停止する口は kura-core の `tools::run_binary_kill`（環境変数を消す・新しいプロセスグループ・見張りの中止と時間切れでグループごと SIGKILL・標準出力の上限。起動は `tools::spawn` の鍵の中）。エンジンはプロセスを知らない（差し替えの口 `CodecSet::replace_decoder` だけを持つ）。
  - 段 4 の各デコーダの上限：PNG のフレームの数は fcTL を数える段階で、eXIf はテキスト・ICC と合わせて `max_meta_bytes` で、GIF は 1 フレームの作業領域（`max_pixels`）とフレームの数を LZW を展開しない走査で、WebP の ICC と EXIF の合計は `max_meta_bytes` で、aseprite はファイル全体を `max_value_bytes` で、セル・タイルセットの展開をそれぞれの大きさちょうどで、1 フレームを描く作業領域を `max_value_bytes` の予算で、持っておく展開したセル・タイルセットを値の大きさ（と `max_value_bytes`）まで（段 10。§9.9）で、グループの入れ子を 64 段で、PSD は層とマスクの情報・RLE の行の長さ・圧縮なしの画素をファイルの残りの長さと照らして抑える。
  - 大きな画像：16384² の RGBA（値 1 GiB）を PNG に書いて読み直すテスト（`tests/large.rs`、release で 3.8 秒）のピークのメモリは 3.3 GB（元の値と読んだ値の 2 GiB を含む）。M16 段 7 で PNG の書き出しを自作（`png-kura-enc/1`）にし、行の帯ずつ流して書くようにしたので、値と同じ大きさの写しを作らなくなった（同じテストで 2.2 秒・ピーク 2.2 GB）。
  - 段 6 の音声のデコーダの上限：symphonia・nanomp3 に渡すファイルは `max_value_bytes` まで読み込む。長さはデコードせずに数え（パケットの長さの和・MP3 のフレームの走査）、形を上限（`max_audio_frames`・`max_value_bytes`・`max_channels`・`max_sample_rate`）で確かめてから確保する。デコードの途中でも形の上限を超えたら止める。Vorbis は codebook の表の大きさを渡す前に見積もって断る。AIFF の COMM は 279 バイトまで、MARK・INST・テキストは WAV と同じ予算（マーカーの上限・`max_meta_bytes`）。symphonia の panic は `codec::contain` が受け止める。
  - 段 9 の外部のツールと OS の機能（詳しくは §9.8）：ffmpeg は入力をファイルのパスで渡し、分離器・デコーダ・プロトコルをホワイトリストで固定し、環境変数を消して新しいプロセスグループで動かし、見張りが中止・無出力・時間切れ・出力の上限でグループごと止める。出力（WAV）は上限で確かめてから確保する。ImageIO の展開は専用のスレッドで行い、時間切れで見捨てる（壊れた HEIC で戻らないことがある）。Swift の側は大きさをすべて確かめ、Rust が確保した領域にだけ書く。
  - パーサー（PNG・JPEG・GIF・WebP・aseprite・PSD・SVG・WAV・AIFF・FLAC・MP3・Ogg・m4a・AAC・アンカー・文書の読み込み・文書の部品）はファズにかける。
    - `fuzz/`（workspace の外。`cargo +nightly fuzz run <対象>`。対象は `kura_engine::testing::fuzz_decode`・`fuzz_encode`・`fuzz_peaks`・`fuzz_document`・`fuzz_doc_parts`・`fuzz_model`・`fuzz_svg_text`・`fuzz_audio_source`・`fuzz_recipe`・`fuzz_inflate`（M16 段 6。zlib・deflate の展開を 3 つの受け付けで）・`fuzz_deflate`（M16 段 7。3 つの段で圧縮して元に戻ること・入力を渡す切れ目で変わらないこと）・`fuzz_png_write`（M16 段 7。入力から作った画像・APNG を書いて読み直すと同じ値）・`fuzz_lzw`（M16 段 8。GIF の LZW の展開と往復）・`eq_args`（M17 段 9。イコライザの引数）・`dyn_args`（M18 段 6。ダイナミクスの引数）・`icc`（M19 段 6。ICC プロファイルの解析）・`m19_args`（M19 段 8。画像の調整・効果・任意角度回転・自動補正の引数）を呼ぶだけ）は、カバレッジを見ながら長く回す。nightly と cargo-fuzz が要る。
    - `tests/fuzz_smoke.rs` は同じ口を stable で回す変異のファズ。種（各形式の小さなファイル・フィクスチャ・文書）をバイトの書き換え・挿入・削除・つなぎ合わせで崩す。ふだんの `cargo test` で対象ごとに 150 回（`quick`）、`KURA_FUZZ_SECS=<秒> cargo test --release -p kura-engine --test suite fuzz_smoke::long -- --ignored` で長く回す（`KURA_FUZZ_ONLY=svg,wav` で対象を選べる）。見つけた入力は `target/fuzz-smoke/` に残し、`replay` で流し直す。
    - 文書のファズは、上限を絞ったエンジンで読み込み、小さな入力（画像・パレットの画像・フレームの列・音声、格子・ピボット・スライス付きのシート、ループ点・マーカー付きの音声）で計画を作って描くところまで流す（段 5 から。新しい操作の実行の経路とメタデータの写し方にも届く）。追記だけの引数（`actions` の列）を持つノードは、途中で切って差分の適用（`Op::apply_appended`）が全体を当て直したものと同じかも照らす（E21）。段 10 から実行器も差分を使うので、実行器の経路（セッションで追記して `compile_snapshot` と `render_cached` の差分の適用で描く）も、文書のファズのセッションの道の照合（`testing::snapshot`）と `tests/e4.rs` の `appended_in_executor_equals_full` で照らす。
    - デコーダのファズは、上限を絞って（`testing::fuzz_limits`）その形式のすべてのデコーダ（旧版を含む）で形と中身を読み、自分のコードの panic（panic の場所が `crates/kura-engine/src/` のもの。`testing::catch_own_panic` が panic のフックで見分ける）・形と中身の食い違い・`Internal` を見つけたものとして扱う。壊れたファイルとしてのエラーと第三者のクレートの panic（`codec::contain` がエラーに変える）は正しい振る舞い。
    - 段 4 の長い実行（release で対象ごとに 40〜60 秒、合わせて約 2 億回）で、SVG の DTD の走査が多バイト文字の途中で文字列を切る panic を見つけて直した（`multibyte_text_around_the_dtd`）。直したあとの実行では何も見つかっていない。SVG と文書は、変異の多くが最初の検査（UTF-8・JSON）で断られるので回数ほど深くは試せていない。深い所はカバレッジを見る `fuzz/` に任せる。
    - 段 5 で、nightly の cargo-fuzz（libFuzzer。release ＋デバッグの検査 ＋ AddressSanitizer、`-fork` で並べて落ちても続ける）を 9 つの対象で回した。各 30 分を 2 回、直したあとに SVG・文書・aseprite を 10〜20 分ずつ、合わせて約 2.7 億回。見つけたのは SVG と自前の新しい検査だけで、どれも直した：参照の輪と深い入れ子によるスタックのあふれ（受け止められずにプロセスごと落ちる）、resvg の pattern のタイルの上限のない確保（209 GB）、巨大な半径の楕円の遅い描画、数の検査の無限ループ。最後の実行（SVG 約 1,360 万回・文書 約 200 万回）では何も見つかっていない。見つけた入力は `replay` で流し直せる形で残す（`fuzz/README.md`）。
    - カバレッジ（育った種で数えた行の割合。同じファイルのエンコーダと、テストの例を作る関数は除く）：PNG 92%・JPEG 84%・GIF 90%・WebP 84%・WAV 92%・aseprite 95%・PSD 94%・SVG 83%。文書は、操作 78〜99%・メタデータの写し方 80%・実行器 72%・描画 70〜93%。届いていないのは主に、中止・あふれ・確保の失敗の枝と、識別子を返す関数。カバレッジで、aseprite のパレットの番号のまま描く経路・メタデータの写し方・差分の適用に届いていないと分かったので、種・入力・照らし合わせを足した。
    - 段 6 で音声の 6 つの対象（`decode_aiff`・`decode_flac`・`decode_mp3`・`decode_ogg`・`decode_m4a`・`decode_aac`）を足した。種は自作の AIFF・FLAC の書き出しと、他のツールで作ったフィクスチャ（MP3・Ogg Vorbis・Opus・ALAC・AAC・HE-AAC）。stable の変異で対象ごとに 60 秒（合わせて約 980 万回）、cargo-fuzz で対象ごとに 15 分（合わせて約 2,360 万回）回し、何も見つかっていない。検証のあとの修正（MP3・AIFF・Ogg・m4a）のあとにも、WAV を含む 7 対象を stable の変異で 40 秒ずつ（合わせて約 1,170 万回）回し、何も見つかっていない。ファズで届かない形（巨大な codebook を名乗る Vorbis・グラニュールで詰めた Ogg・切れた MP3 など）は、検証で組んだ入力を単体のテストとフィクスチャに残した。カバレッジ（読み取りの関数の行。同じファイルのエンコーダ・テストを除く）：AIFF 90%・FLAC 90%・MP3 89%・Ogg・m4a・ADTS の読み取り（`lossy.rs`）93%・symphonia の共通の部品（`symph.rs`）81%。届いていないのは主に、中止・途中でチャンネルの数が変わる枝と、ファズでは組めない形（巨大な codebook を名乗る Vorbis。単体のテストで確かめる）。
    - 段 7 で自前のエンコーダの対象 `encode_ogg`（`testing::fuzz_encode`）を足した。先頭の 19 バイト（`FUZZ_ENCODE_HEADER`）で品質（−1〜10）・レート・チャンネル（1〜9）・長さ（0〜16,384 フレーム）・ループ点（なし・範囲の中・u64 の端に近い始まり／終わり）・タグ（0〜4 個。別名・大文字小文字違い・書けない名前、空・`=`・NUL・4,096 バイト前後・70,000 バイトの値）を決め、残りを f32 のビット列（NaN・∞・巨大な値を含む）として標本にする。書けない形（レート・チャンネルの範囲の外）は断ること、書けると答えた形は断らないこと、すべての ogg のデコーダ（旧版を含む）で読み直した長さ・レート・チャンネルが元と同じこと、コメントのループ点が範囲の中だけ正しい値で書かれ、名前が重ならず、読み直して書き直すと同じコメントになることを確かめる。検証で cargo-fuzz の `encode_ogg` を 31 分（約 6.9 万回）、`decode_ogg`（kura の出力 672 本を種に足して）を 7 分（約 220 万回）、stable の変異の `encode_ogg` を 300 秒（約 7.8 万回）回し、何も見つかっていない。メタデータを足したあとも、stable で 90 秒（約 2.8 万回）と cargo-fuzz で 5 分（約 1.1 万回）回して何も見つかっていない（エンコーダは 1 回が重いので回数は少ない）。カバレッジ（行）：psy 94%・envelope 92%・floor1 88%・res0 86%・block 82%・ogg 79%。届かないのはエラーの枝と、設定のテンプレートでは届かない枝（M7 の短い窓の範囲の外・5.1 の coupling など）。
    - 段 8 で、`fuzz_decode` が読めた値に登録されたすべての解析（見積もりの手間が 2²⁴ 以下のもの）を当て、結果が見積もり以下であることを確かめるようにした。波形の段のバイナリの読み手の対象 `decode_peaks`（`testing::fuzz_peaks`）を足した。release の stable の変異で各 20 秒（peaks 約 6,000 万回、wav・aiff・flac は解析込みで約 4〜23 万回）回し、何も見つかっていない。
    - 段 9 でアンカーの対象 `decode_anchor`（`tests/fuzz_smoke.rs` では `anchor`。種は EXIF 付きの画像・フレームの列・メタデータ付きの音声のアンカー）を足した。確認の回で、release の stable の変異で各 60 秒（anchor 約 1,224 万回・ogg 約 470 万回・m4a 約 29 万回・aac 約 14 万回）、cargo-fuzz（`-fork=4`）で各 10 分（decode_anchor 約 1,321 万回・decode_m4a 約 49 万回・decode_aac 約 20 万回）回し、何も見つかっていない（m4a・aac は、SBR の判定と多チャンネルの断り方を変えたあとの読み取りの経路）。
    - 段 10 で、文書のファズ（`fuzz_document`）に、描けた計画ごとの照合を足した：キャッシュの道（冷えた・温まった＋当たりを描き直す照合・16 KiB の上限で 2 回）とキャッシュなしの道で、描けたか・ダイジェスト・警告（順も）が同じ。範囲の描画と全体の描画、変わった範囲の推論の保守性（`testing::region`）。プレビューの段（`testing::preview`：段 1〜3 の計画が作れるか段 0 に落ちる、等倍で描けるなら段でも描け、キャッシュの道と範囲の描画で同じ値、継ぎ目までが等倍と同じ指紋）。セッションの道（`testing::snapshot`：`compile_snapshot` の計画が `compile` と同じ、追記を前後に分けた差分の計画と描画が全体と同じ）。ファズの対象は足していない（下書きの形式を作らないため）。範囲の班の確認の回で、文書を release で 180 秒回し、見つかったのは照合の側の誤り（出力の ID を 0 と決め打ちしていた）だけだった（直した）。M10 の完了の前に、cargo-fuzz（`-fork`）で全対象を各 10 分、stable の変異で各 60 秒回した（ユーザーの決定）。どれも何も見つかっていない（crash・oom・timeout が 0）。
      - cargo-fuzz（release ＋デバッグの検査 ＋ ASan、`-fork=4`、3 対象ずつ並べて 10 分。種は `export_seeds`）：decode_anchor 約 764 万回・decode_peaks 約 2,827 万回・decode_flac 約 70 万回・decode_ogg 約 62 万回・decode_png 約 49 万回・decode_aiff 約 28 万回・decode_m4a 約 26 万回・decode_wav 約 24 万回・decode_aac 約 19 万回・decode_webp 約 18 万回・decode_mp3 約 14 万回・decode_psd 約 12 万回・decode_svg 約 6 万回・decode_jpeg 約 4.5 万回・decode_gif 約 2.3 万回・decode_aseprite 約 2.2 万回（確認の直しのあと `-fork=8` で 10 分回し直して約 1.7 万回）・encode_ogg 約 1.6 万回。デコードの対象は読めた値に登録されたすべての解析を当てる（段 8）ので、画像の重い形式は 1 回が重い。
      - 文書（`document`）は、段 10 の照合を足した種（約 3,400 個）を ASan の下で最初に流すだけで約 30 分かかり、10 分の枠ではほとんど変異に進まなかった（release では同じ種が全部で約 67 秒、重い種で 1 個 0.5 秒。段 10 の照合を外しても時間は変わらない）。そこで種を 8 個に 1 個（420 個）にして 15 分回し、最初の流しが 162 秒、そのあと約 81 万回で何も見つかっていない。重い種 3 個が slow-unit（ASan の下で 10 秒を超える。timeout の 30 秒には届かない）として残った。
      - stable の変異（release、各 60 秒）：png 約 142 万回・jpeg 約 152 万回・gif 約 1,207 万回・webp 約 221 万回・aseprite 約 1,046 万回（直しのあと約 1,100 万回）・psd 約 390 万回・svg 約 1,165 万回・wav 約 21 万回・aiff 約 18 万回・flac 約 70 万回・mp3 約 16 万回・ogg 約 502 万回・encode_ogg 約 2 万回・m4a 約 28 万回・aac 約 13 万回・document 約 1,068 万回（直しのあと約 1,130 万回）・peaks 約 1 億 7,398 万回・anchor 約 1,237 万回。
    - M12 の段 2 で、文書の部品の対象 `doc_parts`（`testing::fuzz_doc_parts`。§4.4）を足した。`{` で始まる入力は文書の JSON として読み、分けてつなぎ直すと正規の JSON に戻ることを、ほかは部品の組（種類 1 バイト ‖ 長さ ‖ 本文。根は最後）としてつなぎ、つないだ文書を分け直すと同じ根になることを見る。種は文書の JSON と、切れ目 3 つに分かれる長い描画の文書の部品の組。確認の回で、stable の変異（デバッグ、40 秒）約 40 万回で何も見つからなかった。
    - M16 段 11 で、M16 で触った 14 対象（decode_flac・decode_ogg・decode_m4a・decode_aac・decode_png・decode_gif・decode_aseprite・decode_psd・decode_anchor・audio_source・inflate・deflate・png_write・lzw）を stable の変異で各 60 秒（約 6,132 万回）、cargo-fuzz（`-fork=4`、4 対象ずつ並べて）で各 30 分（約 6,617 万回）回し、何も見つかっていない（crash・oom・timeout が 0。ロードアベレージが高く回数の少なかった decode_gif・decode_aseprite・decode_anchor は回し直した：decode_gif 約 6.6 万回・decode_aseprite 約 2.5 万回・decode_anchor 約 1,465 万回で、何も見つかっていない。対象ごとの回数は docs/architecture.md §13 の M16 の実測。ADR-228）。
    - M17 段 9 で、イコライザ（`audio.eq` v1）の引数の対象 `eq_args`（`testing::eq_args`。`tests/fuzz_smoke.rs` でも `eq_args`）を足した。見出しでレート（8〜768 kHz）・チャンネル（1〜3）・短い音声（ときどき状態の表の格子をまたぐ長さ）・NaN と ±∞ を決め、本文（バンドの列か JSON）を生のまま 1 ノードの文書に差し込んで `Engine::load` から通す。断るか、断らなければ曲線と値が有限で、核を区切りを変えて描いてもビット一致（E18）、描く間の確保の山が見積もりの内であることを確かめる（ファズのバイナリは確保を数える。stable では `tests/eq_heap.rs` が大域のプールと 1 スレッドのプールで数える）。種は 111 個（断る 43・段なし 8・最小位相 47・直線位相 13）。乱数の `random_eq_bands` を凍結した上限まで広げ（24 本・48 段の前後・10 Hz／30 kHz・Q の端・slope と channel の全種・enabled）、引数全体の `random_eq_params`（直線位相・`gainDb` の端）を足した（random_docs・E4 はゴールデンを持たず同じ実行の中で比べるだけなので、乱数の列が変わってもゴールデンは変わらない）。document・recipe・state_table の種に最小位相（M/S を含む 8 段）と直線位相のイコライザを足し、`audio_props` にイコライザの性質テスト（48 例。有限・区間の切り方によらない）を足した。
      - cargo-fuzz（nightly・ASan・`RAYON_NUM_THREADS=3`、4 対象を並べて）：eq_args 10 分を 2 回（約 2.8 万回・見直しの直しのあと約 1.7 万回）・document 10 分（書き出した種 143 個から約 69 万回。育った種 4,515 個からの回は種の再生だけで 27 分かかり、slow-unit 2 件（lanczos3 の縮小。11〜13 秒）が残った）・recipe 10 分（約 206 万回）・state_table 10 分（約 242 万回）。何も見つかっていない（crash・oom・timeout が 0）。
      - カバレッジ（`cargo fuzz coverage`、eq_args の育った種 1,408 個。例を除く行）：`eq.rs` 86.2%・`eq_linear.rs` 86.1%・`eq_state.rs` 70.6%・`audio/state.rs` 63.5%。届かないのは主に例・推論（reach）・時間の見積もり。育った種 1,389 個を stable の 1 スレッド（見積もりが最も締まる）で流し直して 0 件。
      - 見直しで直したもの：見積もりを入力を数えない形にした（山は入力を作ったあとから測る）。あふれの上界にシェルフの肩のこぶ（20·log10(2Q)）と M/S の 6 dB を足した。本文をハーネスで読み直さず生のまま渡す（エンジンは引数を `canonical_params` で往復させてから読むので、`"slope":12.0` は 12 として受け付ける）。
    - M18 段 6 で、ダイナミクス（`audio.compress` v1・`audio.limit` v1・`audio.eq` v2 の入れ子の `dynamic`）の引数の対象 `dyn_args`（`testing::dyn_args`。`tests/fuzz_smoke.rs` でも `dyn_args`）を足した。見出しの 12 バイトは `eq_args` と同じ（レート 8〜768 kHz・チャンネル 1〜3・短い音声・NaN と ±∞）で、13 バイト目で操作を選ぶ。本文の記録から、スタイル（clean・opto・punch と知らない名前）・検出（peak・rms と知らない名前）・比（数と `"inf"`）・サイドチェーンのフィルター（`dynamic` を持つバンドは断る）・M/S・リンク・知らない項目・null・省略を作り、数の引数はそれぞれ凍結した範囲（§18.8）の両端・すぐ外（next_down・next_up）・±1 の外・0・−0・NaN・±∞・文字列・最小の非正規数・範囲の中を取る。断るか、断らなければ値が有限（上界はコンプ max(0, gainDb) ＋ 12.1 dB・リミッター max(0, inputGainDb) ＋ 6 dB・イコライザは `eq_args` の上界に動くバンドの持ち上げを足したもの）で有限でない入力の位置は元の値のまま、状態の表を使わない引数（コンプの mix 0・比 1・range 0、段のないイコライザ）は倍率（§18.8 の mix·G + (1 − mix)。実装の `plain_factor` を使わずに求める）を掛けた値とビット一致、新しいエンジンで描き直してもビット一致（警告・圧縮量の系列も）、核を区切りを変えて描いてもビット一致（E18。圧縮量の系列も、申告の本数・有限・コンプは −rangeDb〜0）、描く間の確保の山が見積もりの内、凍結した引数（§18.6・§18.8 から引数の記述と別に書いたもの）の外の値・型の違い・知らない項目・知らない綴り（スタイル・検出・位相・バンドの型とチャンネル）・凍結した契約に入れない項目（リミッターの `mix` など）・バンドの列の外（本数・段の数・傾き・シェルフの Q・直線位相の動くバンド・動けない種類やサイドチェーンの `dynamic`）を受け付けないことを確かめる（`testing::dyn_args::out_of_frozen_range`。見分けることを `dyn_args_frozen_range_sees_each_kind` が確かめる）。種は 449 個（断る 278・何もしない 16・コンプ 64・リミッター 39・動くバンドのないイコライザ 15・動くバンドのあるイコライザ 29・直線位相 8）。document・recipe・state_table の種に、イコライザ（動くバンド・M/S・range 0 の `dynamic`）→ コンプ（opto・rms・サイドチェーン・M/S）→ リミッターの鎖と punch（比 ∞）の文書とレシピ、状態の表 `audio.compress_state`・`audio.limit_state`・`audio.eq_dynamic_state` を足した。
      - `audio_props` にダイナミクスの性質テストを足した（各 36 例。ChaCha8 の種から引数と信号を作る。乱数の引数は `testing::dyn_args` の `random_compress_params`・`random_limit_params` で、凍結した範囲の中で端を厚く取る）：ランダムな引数で有限・決定的・区間の切り方によらない（`check_dyn` を通す）。コンプの圧縮量の系列は有限で −rangeDb〜0、ニーの下端より 6 dB 下（サイドチェーンのフィルターの持ち上げを引いて）の入力では圧縮量がちょうど 0 で値もビット一致（M/S のステレオも、L・R の指数の差が 29 以内なら f64 の和・差がちょうどなので一致する。差の大きい組は約束しないが、テストの信号の比は 2^20 ほどまで）。リミッターの出力のトゥルーピーク（`loudness::measure`）が天井を超えない（E56 の固定の格子に対して、レート・引数・天井 −6〜＋30 dB の信号をランダムに。超えたときは素朴な参照 `testing::limiter::reference` でまとめて下げたブロックがあったかを見て、なければ誤り：まとめて下げたブロックの境をまたぐ窓は §18.8 で約束しない）。動くバンドの range 0 は静的なイコライザとビット一致（`Band::is_dynamic` が偽になり、`resolve` が `dynamic` を落とす）。
      - 調べたこと：幅が 0 でなく刻みの半分（0.025 dB）より小さい動き（段 0 から動かない）も、0 dB でないバンドは静的なバンドとビット一致する（段 0 の係数が静的なバンドの設計そのもの）。0 dB のバンドは一致しない：静的な 0 dB のベル・シェルフは段を作らない（`Band::is_inert`）が、動くバンドは動いていないときも 0 dB で設計した段を流し、その係数は極と零点を別の式（ベルは閉じた形と平方根、シェルフは 48 点の最小二乗）で求めるので数 ulp 違って恒等にならない。release の 3,000 例で、0 dB の動くバンドを含む 452 例のうち 39 例で f32 の値が変わった（丸めの境を越えた標本が 1 ulp。後ろのバンドが深く削った小さな出力では相対で大きく見えるが、差の絶対値は f64 の丸めの桁で、振幅 1 の雑音に対して約 −270 dB）。性質テスト `eq_dynamic_band_that_never_moves` は、0 dB の動くバンドがあるときだけ、標本ごとに差を標本の大きさの 2^−22（2 ulp）か入力・出力のピークの 2^−30（約 −180 dB）の大きいほうまで許す（release で 8,000 例を確かめた）。値の意味（聞こえ）は変わらないので、操作は変えない（0 dB の動くバンドを段 0 で飛ばすと `audio.eq` v2 の値が変わり、版を上げることになる）。
      - cargo-fuzz（nightly・ASan・`RAYON_NUM_THREADS=3`・`-fork=2`、2 対象ずつ並べて各 10 分。種は `export_seeds`。ロードアベレージ 25〜38 の中）：dyn_args 約 2.5 万回（種 449 個から。1 回が重いので回数は少ない）・document 約 182 万回（種 175 個）・recipe 約 217 万回（種 11 個）・state_table 約 289 万回（種 30 個）。見直しの直し（判定の書き直し・倍率と 2 回めの系列の照合・リミッターの区切りの床）のあと、dyn_args を育った種（約 1,800 個）からもう 10 分（`-fork=3`）回して約 4.3 万回。何も見つかっていない（crash・oom・timeout が 0）。dyn_args の最初の回に slow-unit が 4 件残った：どれもリミッターで 4,600 フレームほどを区切り 1 フレームで描き直す入力（区間ごとに覆うブロックを直し直すので ASan の下で 10 秒を超える。誤りではない）で、ハーネスは 2,048 フレームを超えるリミッターの区切りを 257 以上にした（2 回めの回では出ていない）。性質テストは release で各 3,000〜8,000 例を回して通っている。
      - 見直しで直したもの：動かない動きの性質テストが直線位相（動くバンドを断る）を混ぜて片方だけ断っていた（最小位相で照らす）。リミッターの性質テストが §18.8 の約束（まとめて下げたブロックの境は約束しない）より強かった（参照で例外を見分ける）。凍結した範囲の判定が数の項目しか見ず、知らない項目・型の違い・知らない綴り・リミッターの `mix` を見逃していた（引数の記述と別に書いた判定に広げ、見分けるテストを足した）。状態の表を使わない引数の値を照らしていなかった・分け方に実装の `plain_factor` を使っていた（§18.8 の式で分けて値を照らす）。系列の決定性を照らしていなかった・2 回めの出力の形を確かめずに比べていた。`==` の比べ（−0 と +0 を区別しない）をビットの比べに。重い種 2 個を軽くした（コンプの 768 kHz の先読みの区切りを 256・1,000 に、長いリミッターをモノラルに）。
    - 通常の `cargo test` にも、ChaCha8 でランダムな文書と壊れたファイルを作るテスト（形式ごとの `broken_files_are_errors` など）を入れる。

## 14. 保存と版（M12 以降。意味だけを決める。表は data-model.md に各段で書く）

- 実ファイルとして持つのは、アイテムごとに「元」と「今」の 2 つ。版の記録（文書・値のダイジェスト・出力のハッシュ・形式・コーデックの識別子・日時）はすべて残す（ADR-135）。
- 安全網：
  1. 置き換えたファイルは 7 日残してから消す（バックアップの保持と同じ長さ）。消してよいのは、置き換えから 7 日たち、かつ置き換えより前に作ったバックアップが残っていないとき（バックアップは「新しい 7 個」を残す決まりで日数ではないので、DB をバックアップから戻してもそのファイルがあるように。M12 の利用者の決定 2）。段 3 の GC が `replaced_at <= 今 − 7 日` かつ `replaced_at <` 残っているいちばん古いバックアップの作成時刻（名前の UTC。秒の単位なので、同じ秒の置き換えは残す側）で選ぶ（バックアップがなければ 7 日だけ。下の「GC のジョブ」）。
  2. 消す直前に、その版を文書から作り直して照合する。一致しなければ、そのファイルを残す（`kept`。版の一覧に印、整合性の確かめに件数。問題には数えない）。
  3. Platform・External でしか読めない元には、初めて保存するときにアンカーを作る（§9.4）。保存のジョブが、描いたのと同じ読み取りから作る（エディタを開く速さと対話の予算を守る。保存しない編集では作らない。M12 の利用者の決定 7）。
- **版に戻す**（元に戻す＝版 0、途中の版 k。段 2 の C）も新しい版を足す操作（版の記録は消さない）。版 n+1 を `kind = 'revert'`・`revert_to = k` で足し、文書は版 k の文書（版 0 と、版 0 に戻した版は空の文書で NULL）、入力は版 k の写し、値のダイジェストは版 k と同じ。アイテムは版 k の列（幅・高さ・長さ・拡張子・大きさ。版 0 なら版 0 の列と記録の mime・codec_info）に戻し、title・original_name・素材の設定は変えない。前の頭は上書きと同じく消し待ち（出力が戻した中身か版 0 と同じなら released）、版 k の状態は変えない。戻した結果が今と同じ中身なら版だけ足す（unchanged）。戻す先は 0 以上・頭の版より前（ほかは `Invalid`。まだ保存していないアイテムには戻す版がない）。
  - **使い直す**：版 k の中身が台帳にあり（版 k がまだ持っているか、ほかの版・アイテムが同じ中身を持っている）ファイルがあれば、台帳の門を持って 1 つのトランザクションで戻す（描かない・置かない）。版 0 はいつも hold なので、元に戻すのはいつもこちら。
  - **作り直す**：なければ、版 k の入力の記録（`RecordedInput`）で元を読み（`read_recorded`。アンカーがあればアンカー）、版 k の文書を描いて値のダイジェストを記録と照らし、記録のエンコーダ（`encode_bytes_with`。記録の codec・format・options）で書く。出力は作り直したファイル H′（記録のエンコーダならふつうは版 k と同じバイト列）で、予告 → 配置 → コミットは保存と同じ段 6〜9。
  - **作り直しの照合の決まり**（M12 の段 2 で推奨で採った決定）：値のダイジェストが記録と違えば保存しない（`Mismatch`。何も変えない）。アンカーが使えない（壊れている・ない・別の値）とき、元を記録の識別子のデコーダで読めれば元で読み直し（値が記録と違えば `Mismatch`）、知らせを版の記録の警告に残す（保存の上書き・別名も同じ。§9.4）。記録のデコーダもなければ `Mismatch`。記録のエンコーダがこの環境になければ、今の組の同じ形式のエンコーダで書き、新しい書き出しの記録を残す（値は照らし済み）。バイト列が版 k と違えば知らせだけ残す。
  - 戻した結果が別のアイテムの今と同じ中身なら `Conflict`（上書きと同じ。`items.hash` は一意なので、別名で保存した B を元に戻すと A の今と同じになる場合も `Conflict`）。
- 上書きは「アイテム ID を保ったまま中身を差し替える」操作。タグ・フォルダ・ユニット・プレイリスト・再生の記録・表示名・元のファイル名・素材の設定（格子・ピボット・ループ点）は変わらない（形式が変わる上書きでも title・original_name は変えない。名前は書き出しで直す。素材の設定が中身に合わなくなった知らせは段 5 の UI。M12 の段 2 の決定 10・11）。手順は下の「保存のジョブ」（staging に書く → ハッシュ → 予告 → `files/` に配置 → 1 トランザクションで `items.hash` を比較して置き換え、版を足す → 古いファイルは消し待ち）。
- `items.hash` を書き換えるのは保存の処理だけ。中身に依る列を書く UPDATE は、すべてハッシュを条件にする（古いハッシュで作ったサムネイルを書き込まないため）。M11 で解析（`analysis_state` と結果・事実の書き込み。`WHERE id = ? AND hash = ? AND analysis_state = 'pending'`）とサムネイル（`thumb_state`・`thumb_rev` と読んだメディア情報。`WHERE id = ? AND hash = ?`）に入れた。結果・事実は中身ごと（台帳の行 `blob_id`）に持つので、保存で中身が変わると別の行になる（docs/data-model.md §2）。M12 でプロキシ（`proxy_state` の判定と作った結果。`WHERE id = ? AND hash = ?`）にも入れた。
- 取り込みで、あるアイテムの今・元・過去の版と同じ中身なら、そのアイテムの重複として扱う。
- 上書きの結果が別のアイテム（ゴミ箱のものを含む）の今と同じ中身になったら保存しない（`Conflict`）。別のアイテムの元・過去の版と同じ中身になったときは、上書きは通し（台帳の行を共有する）、別名で保存は新しいアイテムを作らずに同じ中身のアイテムを示す（M12 の利用者の決定 3）。別名で保存の結果がどれかのアイテム（元のアイテム自身を含む）の今と同じ中身のときも、Conflict にせずそのアイテムを示す（`existing`。段 2 の決定 12）。上書きの出力が今と同じ中身なら、版だけ足してファイルは変えない（前の頭は released）。
- 別名で保存は、新しいアイテムを作る。新しいアイテムの元は、元のアイテムの元を引き継ぎ、版 1 に文書を置く（非破壊のままで、非可逆形式でも劣化は元から 1 回分。M12 の利用者の決定 1）。タグ・フォルダ・評価・メモと出どころ（`source_site`・`source_url`・`captured_at`）とクレジット（`item_credits`。M15 段 1、ADR-203 (2)。N → 1 で作ったシートには写さず、クレジットの一覧は来歴の元からたどる）を写し、ユニット・プレイリスト・再生の記録・素材の設定（`asset_settings`）は写さない。`original_path` は空、`original_name` は「語幹．出力の拡張子」（決定 4、段 2 の決定 9）。来歴（どのアイテムのどの版から作ったか。`item_derivations` に土台の版と今の中身）を残す。元のアイテムには版の行を足さない。
- 書き出しで形式を変えるとき（M15 段 3。ADR-205）は、保存の準備の段（元を読み、頭の文書の出力の形式だけを変えた文書を描き、staging に書く）だけを使い、コミットしない（版を足さず、アイテムの今を変えない。アンカーも作らない：`GraphExtra::transient`）。描いたものを書き出し先へ置いて staging を捨て、出力の中身を `item_outputs` に記録する。
- 編集を始めたときの土台（今の中身と頭の版）が保存のときに違えば `Conflict`（別の保存で今が変わった・今が同じでも版が足された）。編集の途中でゴミ箱に入れられたアイテムの保存も `Conflict`。
- 編集したアイテムでゴミ箱を空にすると、猶予中のファイル・元・アンカーもすぐ消す（ゴミ箱そのものが猶予の役をする。照合しない。M12 の利用者の決定 6）。手順は GC と同じ部品（台帳の門 → 'delete' の予告をコミット → 行を消して台帳を解放し、消えたアイテムの文書の部品を片付けてコミット → ファイルを消す → 予告を消す。`Library::empty_trash`。表は docs/data-model.md §4「保存と版（M12）」）。別名で保存したアイテムが元・アンカーを共有していれば、そのアイテムが残る限り残る（台帳の行は参照されている間は解放しない）。

**保存のジョブ**（M12 の段 2。`kura-core` の `edit::save`。`JobKind::Edit`、同時に 1 本、誰にも譲らない。表と SQL は docs/data-model.md §4「保存と版（M12）」）：

- 積む口（`start_save`）は、文書を内容アドレスの部品（§4.4）に分けて先に DB に置き、ジョブの入力には根のダイジェストだけを書く（版に戻すは文書を持たず、戻す先を積む前に確かめる）（`{"v":1,"itemId","base":{"hash","version"},"action":{"type":"overwrite","doc"}}`、別名は `{"type":"saveAs","doc","title","stem"}`、元に戻すは `{"type":"revert","to"}`）。保存できる文書は、入力が元 1 つ（Primary）・出力が 1 つのファイル（`Expand::One`）のものだけ（ほかは `Invalid`）。出力の形式は文書の `FormatChoice`（`Keep` は元の形式。書けなければ `Unsupported`）。保存でアイテムの種類は変えない。

  | 段 | すること | 強制終了したら |
  |---|---|---|
  | 0 確かめ | このジョブが頭にした版（`item_versions.job_id`）があれば、前回コミットしたので Done。前回 OS のデコーダで元を読んでいる途中で落ちていれば（途中経過の `decoding` が真）、失敗（`ToolFailed`）にして印を消す（やり直せば読み直す）。文書を読み（`Engine::load`）、土台を確かめる | — |
  | 1 予算 | 元（版 0。版の行がなければ今）の形をヘッダから読む（アンカーがあればアンカーの形）。元の形式に Platform の段のデコーダがあり、まだアンカーがなければ（アンカーが使えずに元を記録のデコーダで読み直すときは、そのデコーダが Platform の段なら）、見出しを読む前から途中経過 `{"v":1,"decoding":true}` をコミットし、2 で読み終えるまで保つ（落ちずに失敗・中止・一時停止したら偽に戻す。ADR-158 (9) と同じ決まり。SVG の働き手・ffmpeg は別のプロセスなので付けない）。計画を作り、一括の予算を確保する（アンカーを作りうるなら、ピークと「読む持ち越し ＋ 入力の値 ＋ アンカーを読み直す分」の大きいほう。超えれば `TooLarge`） | staging の掃除とジョブの再開で初めから（`decoding` が真なら 0 で失敗） |
  | 2 読む | アンカーがあればアンカーから（記録はアンカーの元の読み取りの記録）、なければ元を読む。アンカーが使えなければ、元をアンカーの記録の識別子のデコーダで読み直して値を照らす（§9.4。同じなら警告を残して続け、違えば `Mismatch`）。元の形式に Platform の段のデコーダがあれば、見出しを読む前から（1）付けた印を、読み終えたら偽に戻す | 同上（`decoding` が真なら 0 で失敗） |
  | 3 アンカー | 再現を約束しないデコーダで読み、まだアンカーがなければ、`staging/edit-<job>-anchor.<png\|wav>.part` に書いて `sync_all`、読み直して照らし（`anchor::verify`）、ハッシュを取る | 同上 |
  | 4 描く | `Engine::render`（保存は必ず `render`。値のダイジェストを版に残す） | 同上 |
  | 5 書く | エンコードし、生の BLAKE3 を H とし（`EncodedStamp.file_digest` はドメイン付きなので使わない）、`staging/edit-<job>-out.<ext>.part` に書いて `sync_all`。予算と値を手放す。ここまでは一時停止・中止で止まる（staging を消す） | 同上 |
  | 6 予告 | 台帳の門（取り込みの鍵の書きの側）を取る。トランザクション 1 で土台を確かめ直し、読んだアンカー（前からあったもの）の行がまだ同じ台帳の行を指して残っていることを確かめ直し（描いている間にゴミ箱を空にして片付けられていれば `Conflict`。「もう一度保存してください」）、H の持ち主（今 → 元 → 過去の版）で `Conflict`・`existing` を決め、拡張子を決め（台帳に同じ中身の行があればその拡張子、形式が今と同じなら今の拡張子、ほかは形式の代表）、台帳にない出力とアンカーを予告する。`Conflict`・`existing` なら何も置かずに staging を消して終わる | 開くときの予告の照合が予告の行を消し、ジョブは初めから |
  | 7 配置 | `files/` へ同じボリュームの中で改名する（同じ中身がもうあれば staging を消す。台帳に行があるのにファイルがなければ置いて直す） | 照合が台帳にないファイル（と派生のファイル）を消して予告の行を消し、ジョブは初めから |
  | 8 コミット | トランザクション 2 で土台と「別のアイテムの今と同じでない」を確かめ直し、最初の保存なら版 0、アンカー、アイテムの置き換え（別名は新しいアイテム、版に戻すは版 k の列）、前の頭、新しい頭、入力の記録を書き、下書きを片付け（§12.12）、自分の予告を消し、途中経過に結果を書く | 0 がこのジョブの版を見つけて Done（版は 1 つだけ。保存のあとのジョブも積む） |
  | 9 後始末 | 門を放し、staging の残りを消し、サムネイル・解析（画像・音声）・プロキシ（動画・音声）のジョブを積む | — |

  音声は流して書く（M13 段 3。ADR-175。`edit/save/stream.rs`）：出力の形式の書き手が流して書けるなら、段 1〜5 を値に組まずに行う。段 1・2：エディタが同じ元・同じ読み方の入力を貸していれば（`EngineServices::lend_input`。照らしていなければ照らしの回で値を記録と照らす）それを使い、アンカーがあれば `anchor::verify_stream` で照らしてから遅延の値で読む（使えなければ元を記録のデコーダで読み直して照らす。表の 2 と同じ分かれ方）。元から読むときは、WAV・AIFF で源として開ければ源（照らしの回でダイジェストを取って記録を作る）、ほかは作業用の PCM（`WorkPcmStore::ensure`。段ごとに形を読み直して見積もりを確保し直し、形を読めた段で流して読む。中止は `CoreError::Canceled`）。計画は遅延の値の形で compile し、流して書く見積もり（§12.10）で確保する。段 3：再現しない読みは作業用のファイルを写して照らしアンカーに昇格する（§9.4）。段 4・5：一括のプールで `output_stream` を `encode_stream` に流して `staging/edit-<job>-out.<ext>.part` に書き `sync_all`、.part を 1 回読んで生の BLAKE3（H）と `kura-file-v1` を取る。進捗はパスの重み（入力 1・書く回 × 1・昇格 0.5・R2 の読み直し 0.25）。一時停止で止めるときは作業用の PCM を残す印を立て（30 分）、再開は段 0 から初めに戻る（残っている作業用の PCM を使い回す。書く位置の途中経過は持たない）。強制終了は今どおり（開くときの staging の掃除が `staging/pcm` も消し、ジョブは初めから）。版に戻す作り直しと GC の照合も同じ読み（`rules.platform` が偽なら OS のデコーダの作業用のファイルを作らずに照らさない）で `.part`（版に戻すは `staging/edit-<job>-out.<ext>.part`、GC の照合は `staging/gc-<job>-verify-<版の id>.part`。照らしたら消す）に流して書き、値は書き終えてから照らす（違えば消して Mismatch）。書けない形式（MP3 で ffmpeg がない）は、エディタの保存（版に戻す以外）が積む前に、頭の文書を compile した出力の形と、今のコーデックの組（`EngineServices::codecs`。保存のジョブ・`edit_formats` と同じ組）で確かめて `FormatUnavailable` を返す（`edit::save::save_format`・`writable_formats`）。画像の保存も確かめる。代わりの形式は、音声は Ogg Vorbis（既定）、Ogg Vorbis に書けない形（9 チャンネル以上・8〜192 kHz の外）なら WAV、画像は PNG（`AppError` の message に入る）。積んだあとに消えたらジョブが `Unsupported`（「保存する形式を選び直してください」）。
  エディタの入力を貸す（M13 段 4。ADR-176。kura-core の `edit::editor::audio::source::lent_input`）：音声のエディタは開き終えたとき（状態の錠の中で、中止を確かめたあと）に遅延の入力を `EngineServices::lend_input` で貸し、閉じるとき（状態を取ったあと）に `withdraw_input` で引き上げる（閉じるのと開き終えるのが競っても貸し残さない。開く途中で描画が失敗したときも、閉じる道が引き上げる）。保存が借りている写し（作業用のファイルの参照を含む）は、エディタが閉じても保存の間は使える。貸すのは遅延で開いた入力のうち、読み取りの記録が分かるものだけ：
  - 作業用のファイルから開いたもの：参照ごと貸す（照らし済み。封の記録は流れのダイジェスト）。保存が借りている間は消えない。
  - アンカーから遅延で開いたもの：アンカーの記録で、照らしていない印（`verified: false`）。保存の照らしの回で値を記録と照らす。
  - WAV・AIFF の直接読みで、事実の行の記録（中身のハッシュの名前のファイルを同じデコーダ・既定の読み方で読んだもの）があるもの：照らし済み。
  - 貸さないもの：記録の分からない WAV・AIFF（保存は自分で遅延で開くので軽い）と、丸ごと読んだ入力（短い FLAC など・アンカーが遅延で使えずに読み直したもの。値の中身はエディタの予算で数えていて、保存は借りた入力の源の LRU しか数えないので、エディタを閉じたあとも保存が持つと予算の外になる。短いので読み直しても軽い）。60 分の音声は遅延（WAV・AIFF・アンカー）か作業用のファイルなので、長い音声の保存は元を読み直さない。
  - 保存は借りた入力の源の LRU を、保存の式（max(min(64 MiB, 全体), 一括のスレッド × チャンネル × 256 KiB)）と、貸した値の源の上限（値が参照する源ごとに LRU の上限を 1 回、源の全体の中身で頭打ち。`save::stream::source_resident`）の大きいほうで数える（照らしの回の確保も同じ値。エディタが先に閉じても予算の外で持たない）。
  - 貸し出しがアンカーなし（作業用のファイル）でも、保存のときに同じ記録のアンカーがあればそれを使い、昇格をやり直さない（再現しない読み手で読んだ長い音声を開いたまま 2 回保存しても、昇格は 1 回目だけ）。

  版に戻すときは、0 のあと、版 k の中身が台帳にあってファイルがあれば門を持って 1 つのトランザクションで戻し（使い直す）、なければ 1〜5 を版 k の文書と入力の記録で行い（作り直す。アンカーを作らない。値のダイジェストを照らす）、6〜9 は同じ。

  トランザクション 2 で `Conflict` になったら（門の間にゴミ箱に入れられたなど）、門を持ったまま、このジョブの予告のうち台帳に同じ拡張子で載っていない中身のファイルを消し、予告を消してから失敗にする。結果（`jobs.result_json`）は `{"outcome":"saved"|"unchanged","itemId","version","versionId","hash","ext","reused","anchor":"created"|"used"|null,"warnings"}`（`anchor` は作った・アンカーから読んだ・元から読んだ。アンカーが使えずに元を読み直したときも null）（版に戻すは `"revert":{"to","reused","rebuilt"}` も）か、別名で同じ中身のアイテムがあれば `{"outcome":"existing","itemId","role":"current"|"original"|"past","version","trashed"}`。
- **版のファイルの状態**（`item_versions.file_state`）：`hold` は今か元（消さない）。`waiting` は頭でなくなった版で、段 3 の GC が 7 日と「置き換えより前のバックアップが残っていない」の条件で消す。`kept` は GC の照合が合わず残すもの（もう GC の候補にならない。版に戻すときは使い直せる）。`released` はもうファイルを持たない行（`file_blob_id` は NULL）。頭でなくなる版の出力が新しい頭か版 0 と同じなら、その行がファイルを持つので、すぐ `released`。最初の保存では前の今は元そのもので、版 0 が `hold` で持つ（消し待ちにならない）。

**GC のジョブ**（M12 の段 3。`kura-core` の `edit::gc`。`JobKind::Gc`、同時に 1 本。表と SQL は docs/data-model.md §4「保存と版（M12）」、積む時と譲る相手は docs/architecture.md §5）：

- **候補**：`waiting` の版のうち、上の安全網 1 の条件を満たすもの（`gc::cutoff`。今の時刻とバックアップの一覧は差し替えられる：`GcClock`）を、置き換えの古い順に（部分索引 `idx_item_versions_waiting`）。
- **共有しているもの**：ほかの `hold` の版・アイテムの今・アンカーと台帳の行を共有している候補（版に戻すで使い直した版、上書き（同じアイテムでも別のアイテムでも）が同じ中身を出した版など）も、`released` にする前に照合する（下の「照合」）。一致すれば `released` にし（台帳の行はほかが持つので、ファイルは消えない）、合わなければ `kept`（台帳の行を参照し続けるので、共有相手が消えてもファイルは残る）、照らせなければ `waiting` のまま次回へ。共有を照合せずに `released` にすると、共有相手（ゴミ箱のアイテムなど）が消えたときに、一度も照合していない版のファイルが消えるため（安全網 2。ADR-170 (2)）。共有しているかは、照合が一致したあとに台帳の門の中で見る（下の「消す手順」）。
- **照合**（安全網 2。`save::verify_version`）：版の文書と入力の記録から作り直す（保存の版に戻すと同じ読み：アンカー → 元。予算は一括の予算）。音声は `staging/gc-<job>-verify-<版の id>.part` に流して書いてから照らし、照らしたら消す（M13 段 3。開くときの staging の掃除でも消える）。どの候補も照らす。記録のエンコーダで書いたバイト列の生の BLAKE3 が出力と同じなら消し（共有していれば `released` にするだけ）、値かバイト列が記録と違えば `kept`。記録のエンコーダが退いたもの（`codec::RETIRED_ENCODERS`。書くバイト列の約束を新しい識別子に譲って外したもの。M16 段 7 の `png-rs-enc/1`）なら、今の組の同じ形式のエンコーダで書き、作り直した値が記録と同じなら消す（バイト列は比べない。利用者の決定。ADR-224。そのあと版に戻すと、同じ値の新しいバイト列で書き直す）。この環境にないだけのエンコーダ（Platform・External）は退いたものではない。今は照らせないもの（記録のデコーダ・エンコーダがこの環境にない・大きすぎる・読めない）は `waiting` のまま次回へ。OS のデコーダ（Platform の段）でしか読めないとき（アンカーが使えない）も次回へ（GC はライブラリを開くたびに動くので、同じプロセスで OS のデコーダを呼ばない。落ちる読みを繰り返さない）。SVG はコーデックの組の働き手（別のプロセス）で読む。
- **消す手順**：台帳の門（`Library::ingest_exclusive`）を取り、トランザクション 1 で候補がまだ `waiting` で同じ台帳の行を指していることを確かめ直し（前から共有しているか、作り直している間に版に戻す・上書きで同じ中身が使われて共有になっていれば、`released` にするだけ。S12）、'delete' を予告してコミット → トランザクション 2 で版を `released`（`file_blob_id` は NULL）にして台帳の行を解放（どこからも参照されない行だけ消える）してコミット → 実ファイルと派生のファイル（サムネイル・ジャケット・プロキシ・波形・アニメの帯）を消す → 予告を消す。版の記録（文書・値のダイジェスト・出力のハッシュ・書き出しの記録）は残る。途中で落ちても、開くときの予告の照合が台帳にないファイルを消す（S13）。
- **アンカー**：どの版の入力からも参照されないアンカーの行とファイルも、同じ手順で片付ける（ふつうはない。ゴミ箱を空にする処理が片付ける）。
- **文書の部品**：根（版・下書き・レシピ（M14 段 3。`edit_recipes.doc_id`）の文書と、終わっていない保存のジョブ・7 日以内に失敗・中止した保存のジョブ（やり直せるように）の入力の文書）から辿れない部品を消す。レシピを消す・中身を差し替える、下書きを置き換える・捨てる、上書き・別名の保存のジョブが版を足さずに終わる（待ち・一時停止のまま中止された場合も：`JobHandler::canceled_while_idle` が中止と同じトランザクションで置く）と、部品が孤立しうるので印（settings の `gc.parts`）を置き、印があれば消し待ちの版がなくても GC を積む。GC は部品を片付けたトランザクションで印を消すが、終わっていない保存のジョブか 7 日以内に失敗・中止した保存のジョブがあれば残す（どちらも根として残した部品が、あとで孤立しうる。7 日を過ぎて根から外れると、残した印で GC が積まれて片付ける）。
- **止め方**：候補ごとに一時停止・中止・譲るを見る。カーソル（置き換えの時刻と版の行の ID）と数を候補ごとのトランザクションで途中経過に書き、再開はカーソルの次から（照らせなかった候補は、そのジョブではもう見ない）。結果は `{"v":1,"phase","cursor","released","shared","kept","deferred","anchors","parts","files"}`。
- **版 0** は最初の保存のときに足す（10 万件のライブラリに行を足さない。版の行のないアイテムは「版 0 は暗に今、頭の版は 0」）。版 0 にはアイテムのメディア情報（幅・高さ・長さと、記録の mime・codec_info）と元を読んだ記録を写し、元に戻すときにここから items を戻す。
- **電源断**：改名の前に `sync_all` するので、DB の最後のコミットを失っても残りうるのは「DB にないファイル」だけ（予告の照合か整合性チェックが数える）。置いたファイルの中身は改名の前に書き終えている（台帳に載せたファイルが書きかけになることはない）。

### 14.1 保存の受け入れテスト（M12。`kura-core` のテストとして実装する）

テストの場所：段 2 の保存・版に戻す・下書きは `crates/kura-core/src/edit/save_tests.rs`（S1〜S9・S14・S15・S17）、段 3 の GC と
ゴミ箱を空にする処理は `crates/kura-core/src/edit/gc_tests.rs`（S10〜S13・S16。本当の保存のあとに本物の GC のジョブを動かし、時計と
バックアップの一覧はテストが決める）。S14 の取り込み・
ダウンロードの重複の判定は `import/job.rs` の `duplicate_of_original_or_released_version_is_owned`・`download/register.rs` の
`download_duplicate_of_original_or_released_version_is_owned` も、S16 の DB の側は `items.rs` の
`emptying_the_trash_releases_versions_and_anchors_of_edited_items`。段 2 のテストで版のファイルを消していた補助（`simulate_gc`）は、
段 3 で本物の GC（`gc_version`：8 日進めた時計で GC のジョブを動かす）に置き換えた。GC のほかの確かめ：7 日とバックアップの条件の境界
（`gc_waits_seven_days_and_for_backups_made_before_the_replacement`）、共有している版も照合してから released
（`gc_verifies_shared_versions_before_releasing_them`）、共有相手をゴミ箱から消しても照合していない版のファイルは消えない（照合が
一致すれば作り直せ、合わなければ kept で残って使い直せる。`shared_versions_survive_their_partner_unless_verified`）、OS のデコーダを
呼ばず次回へ回して期限を過ぎた消し待ちに数える（`gc_never_calls_the_os_decoder`）、参照されないアンカーの片付けと、その途中の
強制終了（`gc_sweeps_unreferenced_anchors`）、部品の片付け（`gc_sweeps_orphaned_parts_and_keeps_roots_of_unfinished_or_recent_saves`・
`a_save_that_ends_without_a_version_marks_its_parts_for_gc`・`the_parts_mark_outlives_failed_saves_until_their_roots_expire`・
`canceling_an_idle_save_marks_its_parts`、`gc.rs` の `sweep_parts_keeps_reachable_parts_and_removes_orphans`・
`the_parts_mark_makes_gc_due_until_swept`）、一時停止・再開・中止（`gc_pauses_resumes_from_its_cursor_and_cancels`）、開いたあと・
バックアップの 1 時間ごとの確かめのあとに候補があるときだけ積む（`library/session.rs` の `gc_is_queued_on_open_only_when_due`・
`gc_is_queued_after_the_hourly_backup_check`、`library/backup.rs` の `scheduler_calls_on_check_after_each_check`）。ほかに、版に戻す先の確かめ
（`revert_targets_are_checked_before_queueing`）、作り直しが記録と合わなければ何も変えない（`revert_rebuild_that_does_not_match_the_record_is_refused`）、
戻す先が別のアイテムの今と同じなら Conflict（`revert_to_contents_another_item_holds_is_a_conflict`）、アンカーが壊れていれば元で読み直す
（`revert_falls_back_to_the_original_when_the_anchor_is_broken`）、保存の上書き・別名でもアンカーが壊れている・ないなら元で読み直す
（`saving_with_a_broken_or_missing_anchor_reads_the_original_again`）、描いている間にアンカーが片付けられた保存は Conflict
（`anchor_swept_while_saving_is_a_conflict`）、作り直しで記録のエンコーダがなければ今の組で書く
（`revert_rebuild_without_the_recorded_encoder_uses_the_current_one`）、置いたあと・コミットの前にゴミ箱に入れられたら置いたファイルと予告が
片付く（`trashed_between_placement_and_commit_cleans_up_placed_files`）、書いたところで中止・一時停止すると何も残らず、一時停止は続けると
保存する（`cancel_or_pause_after_writing_leaves_nothing`。上書きと作り直し）、作り直しを 4 段で強制終了しても戻せる
（`revert_rebuild_crash_at_each_stage_recovers`）。本当に落とす試験は `kura-devtools edit crash-loop`（architecture.md §13）。
どの S のテストも終わりに、整合性（DB にないファイル・ファイルのない台帳の行・参照されない台帳の行）が 0、予告が空、staging が空、
版の不変条件（`edit::versions::check_invariants`）が空、保存・GC のジョブが動いていないことを確かめる（`assert_consistent`）。

| ID | 条件 | 期待 | テスト |
|---|---|---|---|
| S1 | 上書き | アイテム ID・タグ・フォルダ・ユニット・プレイリスト・再生の記録は同じ。hash が変わり、サムネイル・解析は作り直しを待つ。版 0（元）と版 1 ができる | `s1_overwrite_keeps_identity_and_adds_versions_0_and_1` |
| S2 | 2 回上書き | 版 1 のファイルは消し待ち、元は保持 | `s2_second_overwrite_waits_version_1_and_holds_original` |
| S3 | 元に戻す | 今が元とバイト単位で同じ。戻した版が足され、前の今は消し待ち（今が版 1 以降のとき。最初の保存の前の今は元そのもので、版 0 が保持する） | `s3_revert_to_original_restores_bytes`（アイテムの列・codec_info が版 0 のものに戻り、所属・表示名は変わらない） |
| S4 | 途中の版に戻す | 猶予中ならそのファイルを使い直す。消えたあとは文書から作り直し、値のダイジェストが記録と一致する | `s4_revert_reuses_waiting_file`（ファイルを足さず、もう一度戻すと unchanged）・`s4_revert_rebuilds_after_gc`（記録のエンコーダで同じバイト列） |
| S5 | 別名で保存 | 新しいアイテムと来歴ができ、元のアイテムは変わらない。新しいアイテムの元は元のアイテムの元で、タグ・フォルダ・評価・メモ・出どころ・クレジット（M15 段 1）を写し、素材の設定は写さない。結果が元のアイテムの元・今と同じなら、そのアイテムを示す | `s5_save_as_inherits_original_and_copies_metadata`・`s5_save_as_matching_original_points_to_it`・`save_as_matching_its_own_current_is_existing` |
| S6 | 開いたあとに別の保存で今が変わった | Conflict で何も変わらない | `s6_conflict_when_head_changed`・`s6_conflict_when_version_added_with_same_hash`・`saving_a_trashed_item_is_a_conflict` |
| S7 | 出力が別のアイテム（ゴミ箱のものを含む）の今と同じ | Conflict。files/ に孤立したファイルがない（別のアイテムの元と同じなら通して台帳の行を共有する） | `s7_conflict_with_other_current_including_trash`・`s7_overwrite_matching_other_original_shares_ledger_row` |
| S8 | PNG → WebP の上書き | ext・mime・台帳の拡張子が新しくなる。古い今は消し待ち（今が版 1 以降のとき）。表示名・元のファイル名・素材の設定は変えない | `s8_png_to_webp_changes_ext_mime_and_ledger` |
| S9 | 描いたあと・予告のあと・置いたあと・コミットのあとで強制終了 | 開き直すと食い違い 0、版は 1 つだけ、ジョブは done | `s9_crash_at_each_stage_recovers`（上書き・別名 × 4 段）・`s9_crash_while_making_an_anchor_recovers`（偽の HEIC の最初の保存で、出力とアンカーを予告して置く × 上書き・別名 × 4 段）・`a_save_that_crashed_while_decoding_fails_once`・`a_save_that_crashed_while_reading_the_header_fails_once`（見出しを読む前に印をコミットしている） |
| S10 | 7 日を過ぎた版の GC | 照合が一致すれば台帳の行・ファイル・派生のファイルが消え、版の記録は残る | `s10_gc_after_seven_days_removes_the_file_and_keeps_the_record`（7 日に満たなければ残す。消したあとも版に戻せば作り直せる） |
| S11 | GC の照合が合わない（偽のデコーダの組） | 残す（kept）。ファイルは残る | `s11_gc_keeps_a_version_whose_rebuild_does_not_match`（同じ識別子で別の値を読むデコーダ。記録のエンコーダがない版は照らせないので waiting のまま次回へ。kept のファイルは版に戻すときに使い直せる） |
| S12 | GC が作り直している間に、同じ中身が使われる（版に戻すで使い直す・上書き（同じアイテムでも別のアイテムでも）が同じ中身を出す） | ファイルは消されない（台帳の門の中で確かめ直し、共有になったので released にするだけ）。同じ中身を取り込むと過去の版の重複になり（S14）台帳の行を参照しないので、照合したとおり消す（孤立したファイル・ファイルのない行は残らない） | `s12_contents_used_while_gc_rebuilds_are_not_removed`（照合のあと・門の前で止める割り込みで 3 とおり） |
| S13 | GC が台帳の行を解放したあと、ファイルを消す前に強制終了 | 開き直すと孤立したファイルが 0 | `s13_crash_after_releasing_the_ledger_row_leaves_no_orphan`（予告のあと・解放の前に落ちたときは、予告だけ消えて版とファイルは消し待ちのまま） |
| S14 | 取り込んだファイルが元・消えた過去の版と同じ | そのアイテムの重複になり、孤立したファイルがない | `s14_importing_saved_contents_is_a_duplicate`（本当の保存のあと） |
| S15 | HEIC の最初の保存 | アンカーが台帳に載り、OS のデコーダを外しても途中の版を作り直せる | `s15_heic_first_save_makes_anchor_and_reads_it_afterwards`（前半：アンカーの行・台帳の行・ファイル・入力の `anchor_id`、2 回目はアンカーから読む）・`s15_rebuilds_from_the_anchor_without_the_os_decoder`（後半：デコーダを組から外し、版 1 を GC してから版 1 に戻すとアンカーから作り直せて照合が合う） |
| S16 | 編集したアイテムでゴミ箱を空にする | 元・猶予中のファイル・アンカーが消え、参照されない台帳の行が 0。別名で保存したアイテムが元・アンカーを共有していれば残る | `s16_emptying_the_trash_of_edited_items`（偽の HEIC で元・アンカー・猶予中の版・今・下書きの文書の部品。別名の B が残れば元とアンカーは残る。台帳の行を解放したあと・ファイルを消す前に落ちても、開き直すと孤立したファイルは 0）・`emptying_the_trash_releases_versions_and_anchors_of_edited_items`（DB の側） |
| S17 | 下書きのある状態で強制終了 | 同じ文書から戻せる。土台が変わっていれば Conflict | `s17_draft_survives_crash_and_conflicts_when_base_changed`（開き直すと同じ根で fresh、保存で消える、間に別の上書きがあれば fresh が偽で保存は Conflict、保存を積んだあとの下書きは土台が付け替わる） |
| S18 | 音声の上書きを流して書く（M13 段 3。WAV の元は源、FLAC の元は作業用の PCM から。出力は WAV・AIFF・FLAC・ogg・偽の AAC の m4a・偽の ffmpeg の mp3） | 今の道（`render` → `encode_bytes`）とバイト列・書き出しの記録・値のダイジェスト・警告が同じ。作業用の PCM は残らない | `save_stream_tests::s18_streamed_audio_save_equals_the_whole_path`・`s18_streamed_eq_save_equals_the_whole_path`（イコライザ。M17 段 9）・`s18_streamed_dynamics_save_equals_the_whole_path`（ダイナミクス。M18 段 6） |
| S19 | Platform で読む音声（偽の Platform のデコーダ）の最初の保存 | 作業用のファイルを写してアンカーに昇格する（`anchor::write` と同じバイト列）。OS のデコーダを外してもアンカーから作り直せる | `s19_platform_audio_first_save_promotes_the_work_file` |
| S20 | 窓が 2 つ以上ある音声（8 kHz で 1.1M・2.3M フレーム）の保存を、書いている途中（書く回の窓の合間。ogg は後ろ向きの回と前向きの回）・作業用の PCM を作る途中（偽の Platform のデコーダの中）・R2 の読み直しの途中・書き終えた所で一時停止 → 再開・中止 | ジョブは Paused／Canceled（Failed ではない）で、止めた所より先へ進まず、staging に .part は残らない。一時停止は作業用のファイルを残し（作る途中なら書きかけは残さない）、再開すると初めから書いて作り直さない（デコーダが読んだ数が 1 のまま）。中止は staging も作業用のファイルも残らない（一時停止のまま中止しても消す） | `s20_long_audio_pause_restarts_and_reuses_the_work_file`・`paused_then_canceled_save_removes_the_work_file`・`paused_save_keeps_the_work_file_shared_with_the_editor` |
| S21 | エディタの入力を貸して保存 | 元を読み直さない（デコーダが読んだ数が増えない）。結果は貸さないときと同じ。照らしていない貸しものの値が記録と違えば使わない | `s21_lent_input_is_not_read_again`・`unverified_lent_input_that_does_not_match_is_not_used` |
| S22 | mp3 の元を元の形式のままで保存、ffmpeg なし | `save_format` が `Unavailable{fallback: "ogg"}`（エディタの保存は `FormatUnavailable` で積まない。format に ogg を渡せば積める。版に戻すは確かめない。確かめるのは今のコーデックの組）。積んだあとに書き手が消えたら、ジョブが `Unsupported`（何も変えない。ogg を選び直せば保存できる） | `s22_mp3_without_ffmpeg_needs_another_format`・`s22_editor_save_refuses_mp3_without_ffmpeg`・`editor_save_checks_the_current_codecs` |
| S23 | 流して書いた音声の版に戻す・GC の照合 | 流して作り直した値が記録と同じなら一致・released、版に戻すと同じバイト列。値のダイジェストの記録と違えば kept | `s23_streamed_rebuild_verifies_audio_versions` |
| S24 | 音声のエディタが貸した入力で保存（M13 段 4。事実の行のある WAV の直接読み・直接読めない形式の作業用のファイル・再現しない読み手の作業用のファイル。S21 をエディタの道で） | 元を読み直さない（源から読んだチャンク・デコードが増えず、照らしの回もない。保存は貸した入力を通る）。結果は貸さないとき（引き上げてから保存）とバイト単位で同じ。再現しない読み手は 1 回目に作業用のファイルをアンカーに昇格し（`created`。中身は作業用のファイルとバイト単位で同じ）、開いたまま 2 回目は昇格しない（`used`）。保存が借りたあとにエディタを閉じても、作業用のファイルは保存の間は残り、保存は書き終える。閉じると貸し出しが消え、作業用のファイルは使い手がなくなれば消える。アンカーから遅延で開いた入力は照らしていない印で貸し、記録の分からない WAV・丸ごと読んだ入力は貸さない。保存は貸した源の LRU をその上限で数える | `edit/editor/audio/lend_tests.rs` の `s24_lent_wav_is_not_read_again`・`s24_lent_wav_of_many_chunks_is_not_read_again`・`s24_lent_work_file_is_not_decoded_again`・`s24_lent_unreproducible_work_file_is_promoted_once`・`s24_closing_the_editor_mid_save_keeps_the_lent_work_file`・`only_lazy_inputs_with_a_known_reading_are_lent`・`lent_source_lru_is_counted_at_its_cap` |
| S25 | 固定の素材（`InputRole::Fixed`）を含む文書の上書き・別名保存・GC 後の版戻し・4 段強制終了復帰（M20 段 7） | 複数入力の合成出力がエンジン直描きとバイト一致し、`item_version_inputs` に `role = 'fixed'`・非 NULL `blob_id` が記録される。元の固定素材アイテムをゴミ箱から空にしてもブロブは残り、版 1 の GC 後に版 1 へ戻すと固定素材から再構築できる。別名保存の `Tx1::Existing` で `edit_job_blobs` が解放され直後の強制終了でも冪等復帰する。4 段強制終了（`AfterRender`・`AfterAnnounce`・`AfterPlace`・`AfterCommit`）後も食い違い 0・孤立ブロブ 0 で復帰する | `edit/fixed_tests.rs` の `s25_fixed_input_overwrite_save_as_and_revert_after_gc`・`s25_crash_at_each_stage_with_fixed_inputs_and_anchor_recovers`・`kura-devtools edit crash-loop --fixed` |
| S26 | 固定素材ブロブの 3 系統参照保護（版 `item_version_inputs.blob_id`・下書き `edit_draft_blobs`・保存ジョブ `edit_job_blobs`）と全参照消滅経路での厳密解放（M20 段 7） | 元の固定素材アイテムをゴミ箱から空にしても、版・下書き・待機中／7 日以内（または最古バックアップ以前）失敗ジョブのいずれかが参照していればブロブが保護され（`gc::SHARED` も 6 系統で保護）、最後の参照が消える全経路（ゴミ箱空にし・下書き更新での外し・下書き破棄・保存／別名保存／版戻しの `edit_job_blobs`／`settle_after_save` 掃除・`Tx1::Existing`・期限経過失敗ジョブの GC `sweep_job_blobs`）でブロブと実ファイルが漏れなく解放され `integrity` `unreferenced == 0`。期限後 GC 済みの失敗保存ジョブの再試行（`EditHandler::check_retry`）も、生存ブロブなら `edit_job_blobs` を再登録し、消失済みなら `NotFound` で安全拒否する | `edit/fixed_tests.rs` の `s26_fixed_asset_protection_and_exact_gc_across_all_drop_paths`・`s26_save_as_and_settle_after_save_release_fixed_blobs_and_existing_crash_idempotent`・`s26_gc_job_blobs_respects_oldest_backup_cutoff_and_check_retry_restores_protection` |
| S27 | `Fixed` 入力のアンカー作成・OS デコーダなし再構築・退役画像デコーダ移行（`edit::retire`）・不変条件・保存段 6 TOCTOU（M20 段 7） | 再現しない Platform デコーダ（偽 HEIC）の `Fixed` 入力にもアンカーが作られ、元アイテム削除＋OS デコーダ除去＋GC 後でもアンカーから版戻しできる。`edit::retire` が `role = 'fixed'` の画像入力を `blob_id` 解決で PNG アンカーへ移せる。`versions::check_invariants` が `fixed` の `blob_id` NULL やハッシュ不一致を検出し、保存描画中に `Fixed` ブロブまたは `Fixed` アンカーが消えれば段 6 で `Conflict` となり孤立ファイル 0 | `edit/fixed_tests.rs` の `s27_fixed_anchors_retire_invariants_and_toctou` |
| S28 | 固定素材ブロブ単独残存時の同ハッシュ・別拡張子再取り込み整合と、`Recipe` の `Fixed` 拒否維持（M20 段 7） | 元アイテム完全削除後に `Fixed` 参照で台帳に `.jpg` として残る中身へ同ハッシュ `.jpeg` を `start_import` で再取り込みすると、台帳の `.jpg` を保って新規アイテム作成され余分な `.jpeg` が残らない。`Recipe::new`・`Recipe::from_doc`・`Engine::load_recipe` はすべて `InputRole::Fixed` を拒否し続ける | `edit/fixed_tests.rs` の `s28_reimport_same_hash_different_ext_and_recipe_rejects_fixed` |
| S29 | エディタの固定素材プール（`editor::add_fixed_input` / `add_fixed_item` / `prune_fixed_pool`）の一貫動作（M20 段 7） | 広色域 Display P3 固定素材追加で既定作業色空間が 1 Undo 手で `Srgb → DisplayP3` へ自動昇格し（再追加 noop では昇格せず、明示 `Srgb` 保存後の再オープンでは自動昇格を抑制）、`layer.blend`・`render`・`histogram`・`compare_view`・Undo/Redo（履歴全体保護により `prune_fixed_pool` が Undo/Redo 先の固定素材を捨てず履歴外で解放）・予算超過 `TooLarge`／一時不足 `Busy` 判定・音声セッション拒否・自動下書き保存・閉鎖時の予算 0 回収・下書き再開・上書き保存・版戻しまで一貫して通り、全終了時に `unreferenced == 0` | `edit/fixed_tests.rs` の `s29_editor_fixed_pool_end_to_end`・`s29_editor_fixed_pool_undo_prune_color_space_budget_and_audio_guards`・`edit/editor/mod.rs` の `register_fixed_external_distinguishes_too_large_and_busy_and_rolls_back` |

### 14.2 一括加工（M14 段 4〜6。`kura-core/src/edit/batch.rs` と `batch/`。表は docs/data-model.md §4「一括加工（M14）」、ADR-190・192〜197）

1 本の一括のジョブ（`JobKind::Batch`。同時に 1 本。保存のジョブに譲り、解析・GC は一括に譲る）で、選んだアイテムに 1 つのレシピを
1 件ずつ当てる。積む口（`edit::batch::start_batch`）は、レシピの文書の根と結び付けを入力に写し（レシピをあとで消す・直しても、
動いている一括は写しで続く。GC の部品の片付けは、終わっていない・7 日以内に失敗・中止した一括の写しを根に数える）、同じ
トランザクションで対象の行（`batch_items`。選んだ順。ないアイテムは入れない）を pending で入れる。読んだレシピは、積む
トランザクションの中で変わっていない（名前・種類・文書の根・結び付けが同じ）ことを照らし、変わっていれば Conflict（消えていれば
NotFound）で積まない（写しが古い結び付けと新しい文書の組にならない）。エディタで開いているアイテムは積んだ時点で飛ばす（Open。
エディタの置き場の錠を持ったまま読んで行を入れ、エディタは置いたあとに待っている保存・一括を確かめ直すので、開く途中と重なって
も「開いているのに pending」にならない）。一括で待っている（pending の行のある）アイテムは、一括が済むまでエディタで開かず
（`SavePending`）、保存も積まない（Busy）。ただし N → 1 は元を読むだけなので数えない（下の「N → 1」）。

| 段 | すること |
|---|---|
| 0 | 前回 OS のデコーダで読んでいる途中で落ちた行（`decoding = 1`）は failed（Crashed）にする（同じファイルで落ち続けない）。pending の行を順に取る |
| 1 飛ばす | ゴミ箱・画像と音声でない・エディタで開いている・前の保存が終わっていない・上書きで保存していない下書きがある（含める指定がなければ。ADR-190 (8)）は skipped と理由 |
| 2 継ぎ足す | 頭の文書（版がなければ空の文書）にレシピをつなぎ、素材の設定（格子・ピボット・試聴のループ・コマの時間）と秒で結び付ける（§4.3。一括のプールで）。結び付けがあるときだけ、保存が読むのと同じ入力の形を読む：アンカーがあればアンカーの見出し（読めなければ元から）、なければ元を段の順に（保存と同じ段。段ごとにその段で形を読む分を予算から確保し、OS の段なら読む間だけ行の印を置く）。終わりからの秒で、見出しの長さが上限しか分からない形式（MP3・AAC）は、形を読めた段で流して数えた長さで結び付ける（エディタがデコードした値の長さと同じ。その 1 件は元を 2 回読む）。値がない・前の手が座標を変える・音声でない・範囲の外・前の部分を推論できないなど、このアイテムに当てられない手は skipped（NotApplicable）。レシピの側の誤り（大きすぎる・ノードの ID を使い切る）は CoreError の code で failed。土台は処理するときの頭 |
| 3 準備 | k 本の働き手（一括のプールのスレッドの数）が並べて、保存の段 1〜5（§14）を行う。文書は DB に置かず、部品はトランザクション 2 で版と一緒に置く。書きかけの名前は `edit-<ジョブ>-<順>-…`。書き手のない形式（SVG・aseprite・ffmpeg のない MP3・HEIC など。`CoreError::Unwritable`）は、上書きなら skipped（FormatUnavailable）、別名なら代わりの形式（画像は PNG、音声は Ogg Vorbis か WAV）で書く（ADR-190 (6)）。元をどの段も読めない・壊れているときは代わりの形式に替えず failed（code は Unsupported・Invalid など）。描けない（レシピの手がアイテムの種類・形に合わない。`CoreError::Unfit`）なら skipped（NotApplicable）。準備の途中で土台が変わった（ゴミ箱に入れられたのを含む）なら、頭を読み直して 1 回だけやり直す（ゴミ箱なら Trashed）。働き手の 1 件の panic は、その行を failed（Internal）にして先へ進む |
| 4 コミット | ジョブのスレッドで直列に、まとまりごと：書き終えたものが 32 件か 1 秒たまったら、区切りの同期を 1 回取ってから、1 件ずつ保存の段 6〜8 を行う。トランザクション 2 の中で行を saved・unchanged にし、版（一括の版は `job_id` が空）・別名で作ったアイテム・土台・時刻を書く。同じ中身のアイテムがあれば existing（別名は作らず、上書きは出力が別のアイテムの今と同じなら版を足さない。土台の競合とは数えずやり直さない。エディタの上書きは Conflict のまま）。土台の競合は 1 回だけ頭を読み直してやり直し、だめなら skipped（Conflict）。ほかの誤りは failed。まとまりごとに後のジョブ（サムネイル・解析・プロキシ）を積む |
| 5 終わり | GC の候補があれば積む。結果は状態ごとの件数 `{"v":1,"counts":{…}}` |

- **耐久**（ADR-190 (2)・ADR-193）：1 件ずつのファイルは安い同期（macOS は fsync。`Durability::sync_file`）で置き、まとまりのコミットの
  前に区切りの同期（macOS は F_FULLFSYNC。`Durability::barrier`）を 1 回取る。区切りのあとにコミットするので、DB が永続になって
  いない中身を指すことはない。DB は `synchronous = NORMAL` なので、電源断で最後のコミットを失うことはあり、その行は pending に
  戻ってやり直す（版と行は同じトランザクションなので二重にならない）。残りうるのは「DB にないファイル」だけ（保存と同じ）。
- **止め方**：一時停止・譲るは、新しく配らず、書き終えた分をコミットしてから止まる（準備の途中のものは落とし、行は pending の
  まま。譲るときは 1 件の場の止める指示を一時停止と同じにして止める。再開は pending の行から）。止める指示はループの回ごとに
  読み直し、中止は一時停止・譲るに、一時停止は譲るに勝つ（譲ると決めたあとの中止・一時停止も落とさない。ジョブの管理も、譲って
  戻るときに受けた指示を読む。architecture.md §4「譲る」）。中止は見たときにすぐ残りの pending の行を canceled にし（まとまりの
  コミットの途中なら残りをコミットしない）、書き終えた分は落とす。済んだ行は残す。待ちのまま中止しても同じで、一時停止・譲るで
  残した作業用の PCM も捨てる（保存のジョブの M13 段 3 の直しと同じ）。中止を書いたあとに落ちて開き直すと、行に canceled が
  あれば残りを当てずに中止で終える。強制終了は、開く順の staging の掃除と予告の照合のあと、pending の行から続ける。
- **読む前の印**：OS のデコーダを通りうる読みは、形を読む間と値を読む間に行の `decoding` を立て、間の予算の確保を待つ間は
  外す（k 本が予算を待つ間に別の 1 本が落ちても、待っていただけの行を Crashed にしない。保存のジョブも同じ）。
- **予算と空き**：書き出したバイト列は書いて手放すまで予算を返さない（見積もりが数えている）。作業用の PCM の空きの確かめは、
  書いている途中のほかの作業用の PCM の分を足して見る（k 本が並べて書いても空きを超えない）。
- **版の記録**：一括で足した版の記録（`VersionRecord::batch`）に、一括のジョブ・レシピ（名前と文書の根）・結び付けで読んだ値
  （`recipe::bound_json`）を残す（版の文書は具体的な値だけ。ADR-190 (3)）。
- **受け入れテスト**（`kura-core/src/edit/batch_tests.rs`）：B1 上書きが 1 件ずつの保存と同じバイト列（版の job_id は空・行が版を指す・
  記録に出どころ・区切りの同期は件数より少ない）、B2 別名（「{名前} のコピー」・表示名と語幹が同じ・元は変えない）、B3 n 件
  コミットしたあとの強制終了（予告のあと・置いたあと・コミットのあと）から開き直すと、どのアイテムも一括の版はちょうど 1 つ
  （別名ならどの元にもコピーはちょうど 1 つ）、B4 動いている一括の一時停止（書き終えた分はコミット・残りは pending で版はない・
  再開すると残りだけ）と待ちのままの一時停止、B5 動いている一括の中止（中止の前にコミットした行は残り、残りは canceled で版は
  ない）・待ちのままの中止・中止を書いたあとに落ちても中止のまま、B6 飛ばす決まり（ゴミ箱・前の保存・下書き（含めれば当てる）・
  上書きで書けない形式（偽の HEIC・SVG。別名なら PNG）・元を読めない（MP3 の中身が Layer II）なら failed・画像のレシピを音声に
  当てると NotApplicable）、B7 準備してからコミットするまでに頭が変われば 1 回だけ読み直してやり直し（変わり続ければ
  skipped（Conflict））・準備の途中でゴミ箱に入れられたら Trashed、B8 編集済みに継ぎ足す、B9 素材の設定から結び付ける（ないアイテムは
  skipped・結び付けた値が出力に効く・MP3 の終わりからの秒はデコードした長さで）、B10 区切りの同期はまとまりのコミットの前に取り、
  1 回の区切りでコミットするのは 32 件まで、B11 OS のデコーダで読む間は行の印が立ち、読む途中で落ちた行は 1 回だけ failed
  （Crashed）、B12 一括で待っているアイテムはエディタで開かず（SavePending）保存も積まない（Busy）、B13 保存のジョブに譲って
  残りから続ける（どの行もちょうど 1 回）・譲ると同時の中止は中止が勝つ、B14 動いている一括のレシピの文書は GC が残す、B15 音声を
  流して書く。ほかに、上書きの出力が別のアイテムの今と同じなら existing、働き手の 1 件の panic はその行だけ failed（Internal）、
  積むトランザクションの中でレシピの変わり目を見つける。本当に落とす試験は `kura-devtools edit crash-loop --batch N [--save-as]`
  （architecture.md §13）。SVG を別のプロセスの働き手で読むアプリの組は、保存・解析と同じ組を使う（働き手の試験は
  `kura-core/tests/svg_worker.rs`）。
- **やり直す**（M14 段 5。ADR-195）：積む口はレシピの出どころに、レシピの表のほか一括のジョブ（`RecipeSource::Job`）も取る。
  その一括を積んだときの写し（文書の根・名前・結び付け）で当てるので、レシピをあとで直した・消しても同じ結果になる（結果の
  シートの［やり直す］）。積むトランザクションの中で写しの文書の根がまだあることを照らす（終わった一括の写しは GC の根で
  ないので、レシピを消したあとは片付けられうる。なければ NotFound）。元に戻した一括の写しはない（Invalid）。
- **事前チェック**（M14 段 5。`edit::batch::precheck`。ADR-195・196）：当てるシートが積む前に出す見込み。描かない。ライブラリに
  ないアイテムは確かめずに別に返す（一括も行を入れない。どれもなければ Invalid）。アイテムごとに、一括の 1 件と同じ順に確かめる：
  段 1 の飛ばす決まり（同じ関数）→ 結び付けがなければ、頭の文書にレシピを継ぎ足し、形を読む前に出力の形式と種類を照らす（保存の
  段 0：「元と同じ」は元の形式。種類を変える形式は NotApplicable、知らない形式は上書きなら FormatUnavailable）→ 保存が読むのと
  同じ入力の形（アンカーの見出しか、元を段の順に。読む前の印は置かない）→ 結び付けがあれば、ここで継ぎ足して結び付ける → compile
  （描けない手は NotApplicable）と書き手（なければ上書きは FormatUnavailable、別名は代わりの形式の群）→ メモリの見積もり（保存と
  同じ式：流して書く音声は源の LRU と、再現しない読みでアンカーがなければ昇格の照らしの分、ほかはアンカーかデコーダの読み手で、
  再現しない形式でアンカーがなければアンカーを作る分も。予算の全体を超えれば failed（TooLarge）の見込み）。見出しを読む分は対話の
  枠で待たずに確保し、今は空いていなければ「確かめきれなかった」（Busy。当てる側に数える）、予算の全体を超えるなら failed
  （TooLarge）。終わりからの秒で長さが見出しで決まらない音声（MP3・AAC）は、見出しの上限の長さで結び付けて形式・書き手・
  失うもの・見積もりを確かめ、「確かめきれなかった」（NoLength。結び付けた値と長さは当てるときに流して数えて決まる）にも入れる。
  1 件の panic はその 1 件の failed（Internal）の見込みにする。ジョブにはせず（利用者がその場で待つ確かめ）、一括のプールのスレッドの
  数だけ並べ、進みを 1 件ごとに呼び手へ返し、中止の印で止める（Canceled）。結果は群にまとめてアイテムは ID の列だけ：当てる見込み・
  飛ばす／失敗する見込み（状態・code・言葉ごと。一括の行と同じ言葉）・確かめきれなかったもの・出力の形式ごと（代わりの形式か・
  元の形 → 出力の形の例 3 件・今の大きさや長さから変わる件数）・失うもの・編集済みに継ぎ足すもの・ディスクの目安・メモリの見積もりの
  最大・結び付けで読む値の例 3 件・レシピの旧版の印・ライブラリにないアイテム。
  - 失うもの（書き手の `MetaCaps` と出力の形・アイテムの事実で。描かないので「ありうる」もの）：非可逆（`lossless` が偽）、
    透明（透明を持てる画素の形式とパレット（Indexed8）を `alpha` が None の形式に。透明な画素・色があれば書き手が断り、その
    アイテムは失敗する：JPEG）、半透明（透明を持てる画素の形式を `alpha` が Binary の形式に。GIF。パレットは言わない）、16 ビット
    （`high_bit_depth` が偽）、色の数（`max_colors` があり、パレットでない出力）、ループ点（ファイルのループ点（解析の事実
    `media_facts.has_loop`。解析していなければ言わない）のある音声を `loop_points` が偽の形式に）、素材の設定（上書きで今の大きさ・
    長さから変わり、格子・ピボット・試聴のループの設定がある。長さが上限しか分からない音声は元の見出しの長さと比べる。設定は
    変えない。別名は設定を写さないので出さない）。
  - ディスクの目安：新しいファイルは、元のファイルの大きさを値の大きさ（画素数 × 画素のバイト数・長さ × チャンネル）の比で伸ばした
    もの（形式による圧縮の違いは見ない。形を読めなかったものは元の大きさ）。上書きは、版 1 以上の今のファイルが置き換わって
    7 日残してから片付ける分も出す（元はいつも残すので数えない）。
- **結果**（M14 段 5。`edit::batch::result`・`rows`）：結果のシートが出す、向き（上書き・別名・元に戻す）・レシピの名前（写し）・
  状態・件数・状態と理由ごとの群（当てた → 変わらない → 同じ中身 → 飛ばした → 失敗 → 中止 → 待ちの順。アイテムは ID の列）・
  別名で作ったアイテム・この一括を元に戻した一括・元に戻せる件数（終わった一括の、版を足して、まだ戻していない行。元に戻す一括
  そのもの・終わっていない一括・戻す一括が終わっていないときは 0）と、見えている分だけの 1 件ずつの行（状態・理由で絞る）。
- **元に戻す**（M14 段 5。`edit::batch::undo`。ADR-190 (7)・ADR-195）：一括 `of` を戻す一括のジョブ（同じ `batch` の種類で、
  入力の向きは `undo`。レシピを持たない）。行は、元の一括で版を足した行（saved・unchanged）の順で、上書きならそのアイテム、
  別名なら作ったアイテム（消えたものは除く）。前に戻した一括で saved・unchanged になったものは入れない。積むのは元の一括が終わって
  から（待ち・動いている・一時停止は Busy）、同じ一括を戻す一括が終わっていなければ Busy、戻す一括そのものは戻さない（Invalid）、
  戻すものがなければ Invalid。1 件ずつ：
  - 飛ばす決まりは段 1 と同じで、保存していない下書きのあるアイテムはいつも飛ばす（下書きの土台を黙って古くしない）。頭の版が
    一括の版でなければ（そのあと保存した・版に戻した・別の一括を当てた）skipped（Changed）。
  - 上書き：一括の前の版（元の行の `base_version`）へ戻す（「版に戻す」と同じ `Saver::revert_reuse`。版 kind = revert）。前の版の
    ファイルが台帳にあれば、働き手が止める指示を見てから台帳の門を持ってそのまま 1 つのトランザクションでコミットする（ファイルを
    書かないので区切りの同期は要らない）。なければ版の文書と入力の記録から作り直し（`prepare_rebuild`）、まとまりでコミットする。
    戻した結果が今と同じ中身なら unchanged。
  - 別名：作ったアイテムをゴミ箱へ入れる（頭が変わっていないことを同じトランザクションで照らし、行を saved にする。ゴミ箱から
    戻せる）。
  - 止め方・中止・強制終了は一括と同じ（行と版・ゴミ箱が同じトランザクションなので、どの行もちょうど 1 回）。作り直しを一時停止・
    譲るで止めたときは、戻す先の版の入力の記録の読み方で作業用の PCM の鍵を返し、待ち・一時停止のまま中止したら捨てる。
  - やり直し（`job_retry`）も積むときと同じ決まりで断る（`JobHandler::check_retry`）：元に戻す一括は、元の一括が終わっていて、同じ
    一括を戻すほかの一括がすべて終わっているときだけ。ふつうの一括は、それを戻す一括がすべて終わっているときだけ。違えば Busy で、
    状態は戻さない。
- **N → 1**（M14 段 6。`edit::batch::merge`。ADR-197）：選んだアイテムから 1 枚のスプライトシート（新しいアイテム）を作る一括の
  ジョブ（同じ `batch` の種類で、入力の向きは `merge { name, sheet }`。レシピを持たない）。行は選んだアイテム（並べる順。画面が選んだ順・
  名前順・一覧の並びを選んで渡す）。働き手に配らず、1 本の単位として：
  1. 飛ばす（skipped）：ゴミ箱・画像でない（Kind。言葉は「{種類} はスプライトシートにできません」）・前の保存が終わっていない。元を
     読むだけなので、エディタで開いている・下書きのあるアイテムは飛ばさない（今の中身で作る）。前回 OS のデコーダで読む途中で落ちた
     行は failed（Crashed）。シートの引数が範囲の外なら積む前に Invalid。
  2. 今の中身の形を段の順に読み（一括の枠で段ごとに予算、OS の段なら行の印）、選択の形とシートの文書で計画し、メモリ（計画の
     見積もり ＋ 読んだ値の和 ＋ 読む作業の最大（ファイル全体を読むデコーダはファイルの長さも））を一括の枠で確保する。読めない元は
     failed、シートにならない（Unfit。code Invalid）・予算の全体を超える（TooLarge）なら、読めたどの行も同じ理由で failed（1 つの
     トランザクションで。一部だけ残して作り直さない）。
  3. 今の中身を読み（OS の段なら行の印）、選択の値にしてシートを描き、PNG に書いて staging に置く（fsync と区切りの同期）。読んだ
     値は予算を返す前に落とす。書きかけは、置けなかったどの道でも消す。
  4. 予告 → 置く → トランザクション 2：新しいアイテム（名前は名前の型の `{名前}` に最初の元の表示名。既定は「{名前} のシート」。
     ファイル名の語幹も同じ。版の行は持たない）・来歴 `item_sources`（選んだ順に元・頭の版・読んだ中身・フレームの数）・素材の設定の
     格子（セル＝選択のキャンバス、間隔、コマの数＝フレームの数。利用者の決定 4）・並べた行（saved と out_item_id）を 1 つの
     トランザクションで書く（落ちたら pending の行から作り直す。どの行もちょうど 1 回）。同じ中身のアイテムがあれば作らずに existing
     （行はそのアイテムを指す）。タグ・フォルダは写さない。後のジョブ（サムネイル・解析）を積む。
  - 止め方：一時停止・譲るは読む・確保を待つ・描く・書く途中でも止め（譲る指示は見張りのスレッドが 50 ms ごとに読み、1 件の場の
    止める指示に一時停止として見せる。行は pending のまま。再開で読み直す）、描き終えて staging に置いたあとは譲らずにコミットまで
    進める（中止・一時停止だけ止める）。中止は残りの行を canceled にして作らない（中止を書いたあとは予告のトランザクションが作らない
    ことを照らす）。
  - 終わりの言葉と結果（`made`・`existing`・`warnings`）は行から読む（コミットのあとに落ちて開き直しても「作りました」）。
  - N → 1 の pending の行は、並べる元のエディタで開く・保存するのを止めない（`pending_batch` が数えない。元を読むだけで、読むのは
    処理するときの今。来歴に読んだ版と中身が残る。段 6 の検証のあとの利用者の決定。ADR-198）。
  - 事前チェック（`precheck_merge`）：元ごとに同じ飛ばす決まりと形の読み（対話の枠。空いていなければ Busy で並べる側）、形を読めた
    ものでシートを計画し（シートの大きさ・セル・フレームの数・実際に 1 行に並ぶ数 `sheet`、メモリ、ディスクの目安＝元の大きさの和を
    値の比で伸ばしたもの）、シートにならない・予算を超えるなら一括と同じ理由で失敗の見込み。ICC は読まないと分からないので見込みに
    出さない（警告はジョブの結果に残る）。
  - 元に戻す：作ったシートが未編集（版の行がない）ならゴミ箱へ（別名と同じトランザクション）、保存したなら Changed。
- **段 5 の受け入れテスト**（`batch_tests.rs`）：C1 事前チェックの見込みは同じ頼みで当てた行と同じ（状態・code・言葉。当てる・
  ゴミ箱・下書き・上書きで書けない SVG・別名なら PNG の代わり・画像のレシピを音声に・元を読めない MP3（Layer II）・音声のレシピを
  画像に・種類を変える形式は元を読む前に NotApplicable。ライブラリにない ID は別に返す）、C2 出力の形（24×20 → 96×80）・失うもの
  （JPEG の非可逆と透明・上書きの素材の設定）・編集済み・ディスクの目安（元の大きさ × 16、置き換わる今のファイル）・メモリ、透明の
  ある絵とパレットの透明は JPEG に書けずに失敗する、C3 結び付けの値のないアイテムは一括と同じ言葉で飛ばす見込み・読む値の例・MP3 の
  終わりからの秒は NoLength で当てる側（出力が「元と同じ」の MP3 で書き手がなければ、上書きは FormatUnavailable、別名は Ogg
  Vorbis。どちらも行と同じ）、C4 始める前・途中の中止（途中で止まる）・空の名前の型・元に戻した一括の写しは Invalid、C5 やり直すは
  レシピを消したあとも写しで当てる、U1 上書きを戻す（一括の前の版 0・版 1 へ。Changed・Draft・戻し終えたものは次に入らない・戻す
  一括は戻せない）、U2 別名を戻す（未編集のコピーはゴミ箱へ、保存したものは Changed、元は変えない）、U3 終わる前は Busy、U4 戻す先の
  ファイルが GC で消えていれば作り直す（同じバイト列）、U5 動いている戻す一括の一時停止・再開と中止（どの行もちょうど 1 回）、U6 作り
  直しの一時停止は作業用の PCM を残し、中止で捨てる、U7 作り直しの道の強制終了（予告のあと・置いたあと・コミットのあと）から開き
  直すと残りから続く、U8 戻す一括が終わっていなければ新しく戻す・やり直すは Busy（断ったら状態を戻さない）、R1 結果の群の並びと
  行の絞り込み。precheck.rs の単体試験：値の比・書き手の保存できるものと失うもの。src-tauri の `commands::batch`：先に届いた中止を
  覚える。
- **段 6 の受け入れテスト**（`batch_tests.rs` の M1〜M4、`selection.rs` の単体試験）：M1 選んだ順にシートを作る（大きさの違う絵は
  中央、アニメは全フレーム、音声・ゴミ箱は飛ばす。PNG・版の行なし・名前・来歴・格子の設定。中身はエンジンで直に描いたものと同じ
  バイト列。事前チェックの見込みは行と同じで、シートの大きさも同じ）、M2 作る途中の強制終了（予告のあと・置いたあと・コミットの
  あと）から開き直してもシートはちょうど 1 枚、M3 元に戻すとシートをゴミ箱へ（保存したシートは Changed）、M4 同じ選択は existing・
  待ちのままの一時停止と再開・中止・空の名前と、どれもないときの断り（結果は existing）、M5 アルファのない絵に透明の fill（形式を
  広げる）と ICC（同じなら運ぶ・違えば警告）、M6 待っている N → 1 は元の保存・開くを止めない、M7 保存のジョブに譲って読み直し 1 枚
  だけ作る、M8 引数の確かめ・N → 1 の Kind の言葉・事前チェックの 1 行の数。`selection.rs`：形式の決まり（fill で広げる）、9 点の
  揃えと推論、アニメの全フレーム、パレットの広げ方と音声の断り、乱数の元と 1 行の数、シートの文書の描画、ICC、引数の確かめ。

## 15. 拡張のシナリオ

| シナリオ | 足すもの |
|---|---|
| 新しい操作「パレットの色の置き換え」 | `ops/palette/replace.rs` と登録の 1 行、ゴールデンの行。`SpaceMap::Identity`・`Lift::None`（入力に Frames も受け付ける。全フレームが 1 つのパレットを共有するので、トリムしたフレームの列にもそのまま当てられる）なので、格子・スライス・アニメはエンジンがそのまま写す |
| 新しい値の型「動画」でトリムだけ | `Value::Video(VideoRef { source, segments })`（展開しない参照）、`ops/video/trim.rs`（区間を書き換えるだけ）、kura-core の ffmpeg のエンコーダ。網羅的な `match` が扱いの要る場所を教える。結果は環境依存の段 |
| 引数の意味を変える（resize の "smooth" を bilinear から Lanczos へ） | 旧版で表せるなら `migrate` を書いて旧版を消す。表せない修正なら旧版を `legacy` に残す |
| 一括で「各アイテムの幅の 50%」「上下左右に 2px」「64×64 の中央」「下中央のピボット」 | 入力の形だけで決まる相対の指定は操作の引数で表す（`Length::Scale`・`image.pad`・`image.fit_canvas`・`meta.anchor_pivot`。M14 段 1）。版の文書の引数がそのまま意図になる。ライブラリの側にしかない値（素材の設定）とアイテムのレートで変わる値（秒）だけをレシピの結び付け（§4.3）にする |
| アイテムの値の新しい出どころ（タグ・評価・解析の値など） | `recipe::Source` に種類を足し（`RECIPE_SCHEMA` を上げて移行を 1 つ足す。古い Kura は「新しすぎる」で断る）、`BindKind` と `Facts` に欄を足す。版の文書は具体的な値だけで、読んだ値は `BoundValue` に残る |
| 素材の設定を、座標を変える操作の後ろで使う | `Moved` で断っている所を、`SpaceMap`・`Plan::time_chain` で設定の値を写す形にする（`Source` に写すかの印を足す。`RECIPE_SCHEMA` を上げる） |
| 透かし・パレットの元など固定の素材を使うレシピ | `.kurarecipe` を束（フォルダか zip。素材のファイルと文書）にする形を `RECIPE_SCHEMA` 2 で決め、取り込みで素材をライブラリに入れてハッシュを結ぶ（M22 では他アプリ互換のレイヤー付き PSD 書き出し `psd-kura-enc/1` に専念し、Kura 同士の非破壊束 `.kurabundle` と固定素材レシピ束は将来の専用束設計として役割分離する。§20.7・§22.5・ADR-260・ADR-264） |
| 読み方（SVG の倍率など）を決めるレシピ | `DecodeOptions` に項目を足す段で、レシピの読み方を継ぎ足しでどう扱うか（未編集のアイテムだけに効かせる、など）を決める。今はレシピの読み方は既定だけ |
| 点の多いペン | 段 10 で実現した。型付きの引数は動作の列 `ActionList`（§10）、セッションの JSON は `AppendLog`（§12.12）で、どちらも 64 個ずつの切れ目を `Arc` で共有する。追記 1 回の読み込み・推論（`parse_appended`・`infer_appended`）・引数の指紋（追記の連鎖）・変わった範囲・描画（差分の適用）は O(足した分 ＋ 切れ目の数) で、前の筆の本数によらない（5 万本の文書でも、4096² に 1px の筆 1 本（500 点）で p95 0.29 ms 以下。§16）。画面に返すときは件数とダイジェストだけ |

## 16. 性能の目標（requirements.md の NFR-11〜17。M10 の段 10 で測った）

| 項目 | 目標 |
|---|---|
| 引数を変えてからプレビューが更新されるまで（24MP は縮小の段 2、2048² までのドット絵は等倍。減色のプレビューと、文書にレート変換があるプレビューは対象外） | p95 50ms（エンジンの中 25ms） |
| 筆 1 本（500 点まで、32px まで、4096² まで）の確定 | 8ms |
| 塗りつぶし（全面、4096²） | 30ms |
| 保存：24MP の JPEG → 線形光で 50% → JPEG | 0.5 秒 |
| 一括：ドット絵の PNG 1,000 件（トリム・4 倍）。M14 段 8 からは一括のジョブの通しで判定（§16.6） | 5 秒 |
| 5 分の曲の解析（波形・ラウドネス・トゥルーピーク） | 2 秒 |
| メモリ | 予算（既定は min(物理メモリ/4, 4 GiB)。分からなければ 2 GiB）を超えない。超える入力は落ちずにエラー |

段 10 で書き足した目標の範囲（ユーザーの決定。requirements.md にも書き足した）。範囲の外のケースは、測って「範囲外」として記録し、判定しない（§16.2・§16.3）。`kura-devtools bench edit` は、筆の太さが 32px（`testing::bench::STROKE_SIZE_LIMIT`）を超えるものと減色のプレビュー、文書にレート変換があるプレビューを、判定の条件で測っても達成・未達にせず判定「範囲外」（JSON の `verdict` は `out_of_scope`）の記録にし、注を付ける（`testing::bench` の `OUT_OF_SCOPE_STROKE`・`OUT_OF_SCOPE_REDUCE`・`OUT_OF_SCOPE_RESAMPLE`）：

- 筆は 32px まで（64px の筆 1 本は操作そのものが約 23 ms かかる。§16.3）。
- 減色（Indexed8 への `image.convert`）のプレビューは対象外。描けるまで古い結果を出したまま、描けたら差し替える（2048² の 16 色のスプライトなら p95 22.6〜22.8 ms で目標の中だが、色の多い最悪の形（1024² の乱数を 256 色に）は段 5 の実測で 316〜496 ms）。
- 文書にレート変換（`audio.resample`）があるプレビューは対象外（M13 段 7。ADR-187）。描く計算そのものの時間で、3 スレッドで 5 分の全体 p50 約 930 ms、音声のエディタの区間（48 チャンク。48 → 44.1 kHz）で 1 手 p50 230・p95 335 ms。描けるまで古い結果を出したまま、描けたら差し替える。

判定の条件として、24MP の写真は縮小の段 2（1500×1000）で判定する（段 1 は記録だけ。3 スレッドで Lanczos3・鎖の p95 64〜72 ms）。

段 5 の実測（`cargo test --release -p kura-engine --test suite bench_image:: -- --ignored --nocapture`、Apple M 系の Mac。操作そのもので、文書の計画と出力のダイジェストを含まない）：

| 項目 | 実測 |
|---|---|
| 筆 1 本の確定（差分の適用。1,024² に 999 本描いたあとの 50 点。1 px・円 8 px） | 0.1 ms・0.3 ms |
| 筆 1,000 本の当て直し（1,024²、各 50 点。1 px・円 8 px） | 34 ms・79 ms |
| 塗りつぶし（全面、4096²。連結・全体） | 8.5 ms・7.1 ms |
| 塗りつぶし（2048² の市松模様・8 連結。区間が 1 画素ずつの最悪に近い形） | 26 ms |
| Lanczos3 4096² → 1024²／bilinear 4096² → 4500² | 47 ms／52 ms |
| 最近傍 512² → 2048²（Indexed8）／トリム 4096²／90° 回転 4096² | 0.9 ms／1.5 ms／3.8 ms |
| 1024² の乱数の画素を 256 色に（なし・組織的・誤差拡散） | 353 ms・316 ms・496 ms（全画素の色が違う最悪の形。色の表の並べ替えと、色ごとの最近傍の探索が大半） |
| 文書の大きさ（筆 1,000 本・各 50 点） | 約 0.3 MB |

段 7 の実測（`cargo test --release -p kura-engine --lib vorbis_bench -- --ignored --nocapture`、16 コア）：Ogg Vorbis の書き出しは、3 分の 44.1 kHz ステレオで q5 が 0.27〜0.30 秒・q0 が 0.26〜0.30 秒・q10 が 0.30〜0.33 秒（1 スレッドで 1.45〜1.56・1.46〜1.57・1.61〜1.71 秒。2 回の測定の幅）。直列で残るのは、ブロックの計画（envelope。q5 で約 0.08 秒）がほとんど。

段 8 の実測（release・16 コア、負荷のある中の目安。§11.3・§11.4）：5 分の 44.1 kHz ステレオの解析（波形の段・ラウドネス・無音・ループ）は 66 ms（1 スレッドで 0.47 秒）、WAV の読み取りを含めて 0.19 秒、FLAC で 0.42 秒（「5 分の曲の解析 2 秒」を満たす）。60 分の 48 kHz ステレオのラウドネスは 0.69 秒。画像の解析は 16384² で 15〜218 ms（最も重いのは sprite_grid）。正規化の描画全体（計測を先に解く＋利得、5 分 48 kHz ステレオ）は 0.21 秒、トリムの描画（8192²）は 47 ms。

### 16.1 段 10 の測り方

- 判定の機械と条件（ユーザーの決定）：Apple M4 Max（高性能 12・高効率 4、128 GB）、release、プレビューのプールと一括のプールを 3 スレッドにして判定する。4・16 スレッドでも回して記録する（判定はしない。アプリの 16 コアの既定のプールは 4・12。§12.11）。
- 「エンジンの中」（NFR-11・12）：編集（文書か `Edit`）を受けてから、プレビューの値と変わったタイルの一覧ができるまで。セッションの手・差分の計画（写真は段の計画）・予算の確保（`admit_cached`・`settle`。1 µs ほど）・表示の経路（`render_view`。§12.8。表示する範囲は出力の全体、ダイジェストなし）を含め、ダイジェスト・エンコード・IPC・WebKit を含めない。p95 50 ms の全体（WebKit の表示まで）は M12 で測る。
- 回数と統計：NFR-11・12 は慣らし 10 回のあと 30 回（p50・p95）、NFR-13 は慣らし 2 回のあと 10 回・NFR-15 は慣らし 1 回のあと 5 回（中央値・最大）、NFR-14 は慣らし 1 回のあと通し 3 回（最大で判定）。百分位は最近順位法（昇順の ⌈p·n/100⌉ 番目）で、20 回より少なければ p95 を出さず最大で判定する（`testing::bench`）。
- 毎回、引数を違う値にする（スライダーの i 段目。キャッシュに当てない）。測る前に、前の文書でキャッシュを温める（測らない）。
- 音声のケース（`testing::bench::cases::audio_sweeps`。5 分の 44.1 kHz ステレオ）：利得・フェードインの長さ・正規化の目標に、M13 段 7 でレート変換（`audio-resample`）を足した。変換の引数（`rate`）は 1 つの値しか取らないので、利得 → `audio.resample`（44.1 → 48 kHz。`resample_target`）の文書で手前の利得を 0.1 dB ずつ動かし、変換を毎回全体で描き直す（変換の速さの後戻りに気づくため。M13 段 1 の検証で `output_window` の窓の確かめが遅くなっていた）。NFR-11 の対象外で、判定の条件でも範囲外として記録する（ADR-187。音声のエディタの `audio-editor-*-gain-resample` も同じ）。段 10 の表（§16.2）の値はこのケースを含まない。
- ロードアベレージ（`sysctl -n vm.loadavg`）を回の前後とケースごとに記録する。ほかの作業でロードアベレージが 12 を超える中では p95 が大きく跳ねた（筆 5 万本の文書で 8〜15 ms。負荷が下がってから測り直すと下の表の値に戻った）ので、判定に使う値は負荷の低いとき（ロードアベレージ 4〜6）に測る。
- 入力は ChaCha8 と整数だけで作る（`InputGen::Photo`・`InputGen::PixelSprite`、`testing::bench` の `walk_stroke`・`program_audio`・`sprite_batch`。どれもダイジェストを凍結）。実写真は `--photo` で渡す（リポジトリに置かない・ダウンロードしない。段 10 では合成の写真だけで測った）。
- NFR-16：判定の条件の最後の文書・結果を、別のエンジン・キャッシュなしの一括の経路（1・3・16 スレッド）で作り直し、値のダイジェストと、固定のコーデックで書いたバイト列を照らす。エディタの側のダイジェストは、表示の経路で測ったのと同じエディタの経路（セッション・キャッシュ）で等倍の全体を描いたもの（`render_cached`。`EditorPath::digests`）。表示の値が `render` と同じことは `tests/view.rs` が確かめる（§12.8）。
- NFR-17：自分を子プロセスとして `/usr/bin/time -l` で起こし、peak memory footprint から基準を引いた量を予算と比べる（§12.10 の判定の式）。小さい予算では落ちずに `Limit` になること。
- 道具：`kura-devtools bench edit`（表・`--json`・`--markdown`。architecture.md §13 の表の形。判定は達成 `pass`・未達 `fail`・範囲外 `out_of_scope`・記録 `record`・見送り `skip`）と、`tests/bench_*.rs`（`#[ignore]`。部品ごとの実測）。

### 16.2 段 10 の実測

M4 Max・release・3 スレッド。`kura-devtools bench edit --runs 3`（コミット d1ce160。ロードアベレージは各回の始めで 4.8〜6.4、ケースごとの記録で 3.6〜10.4）の 3 回の幅。NFR-11・12 は表示の経路（§12.8）で測った「エンジンの中」（§16.1）。写真（合成の 6000×4000）は段 2 の計画で判定し、段 1 は記録。時間は ms。

| NFR | 項目 | p50 | p95 | 判定 |
|---|---|---|---|---|
| 11 | ドット絵 2048²：`palette.replace`（Indexed8） | 0.03 | 0.04 | 達成 |
| 11 | ドット絵 2048²：`convert`（Rgba8 → Rgb8 の下地の色） | 9.54〜10.2 | 13.6〜14.6 | 達成 |
| 11 | ドット絵 2048²：`canvas`（幅と高さを 1 ずつ） | 3.33〜3.34 | 3.60〜3.76 | 達成 |
| 11 | ドット絵 2048²：最近傍の拡大（2 倍前後の幅） | 12.6〜13.4 | 13.9〜14.1 | 達成 |
| 11 | ドット絵 2048²：`trim_alpha`（しきい値） | 1.37〜1.45 | 1.96〜2.05 | 達成 |
| 11 | ドット絵 2048²：`split_grid`（セルの大きさ） | 1.65〜1.82 | 2.03〜2.70 | 達成 |
| 11 | ドット絵 2048²：減色（Rgba8 → Indexed8、色の数を変える） | 21.5〜22.0 | 22.6〜22.8 | 範囲外 |
| 11 | 音声 5 分：`gain`（0.1 dB ずつ） | 8.75〜9.51 | 10.3〜12.2 | 達成 |
| 11 | 音声 5 分：`fade`（フェードインの長さ） | 12.4〜12.9 | 12.7〜14.7 | 達成 |
| 11 | 音声 5 分：`normalize` の目標（解析はキャッシュに当たる） | 37.5〜38.8 | 38.4〜40.1 | 未達 |
| 11 | 写真 24MP・段 2：`crop` の位置（1 画素ずつ） | 0.11〜0.19 | 0.16〜0.23 | 達成 |
| 11 | 写真 24MP・段 2：Lanczos3 の縮小（40〜60%） | 16.2〜16.4 | 18.6〜19.2 | 達成 |
| 11 | 写真 24MP・段 2：鎖（`crop` → Lanczos3 50% → Gray8）の `crop` | 16.5〜16.8 | 16.8〜17.2 | 達成 |
| 11 | 同・段 1：`crop`・Lanczos3・鎖 | 0.35〜0.72・59.3〜59.8・65.2〜65.7 | 0.49〜0.79・64.0〜64.8・67.8〜72.2 | 記録 |
| 12 | 筆 1 本（500 点）の確定、4096²、前の筆 0・999・5 万本：1px | 0.17〜0.21 | 0.20〜0.29 | 達成 |
| 12 | 同：8px | 0.43〜0.48 | 0.48〜0.59 | 達成 |
| 12 | 同：32px | 5.47〜5.78 | 5.74〜6.17 | 達成 |
| 12 | 同：64px | 22.3〜23.4 | 23.3〜24.6 | 範囲外 |
| 12 | 筆のあとに最近傍 ×4（1024² → 4096²・前の筆 999 本）：8px | 1.31〜1.37 | 1.86〜2.17 | 達成 |
| 12 | 同：32px | 6.51〜6.61 | 7.62〜8.04 | 未達（3 回のうち 1 回。境目） |
| 12 | 同（2048² → 8192²。参考）：8px・32px | 1.48〜1.51・6.79〜6.94 | 2.13〜2.15・7.73〜7.88 | 記録 |
| 12 | 全面の塗りつぶし 4096²（4 連結・つながった全面） | 27.3〜28.0 | 33.2〜33.7 | 未達 |
| 12 | 全面の塗りつぶし 4096²（画像全体の同じ色） | 26.4〜26.5 | 32.7〜33.1 | 未達 |

| NFR | 項目 | 結果 | 目標 | 判定 |
|---|---|---|---|---|
| 13 | 保存：24MP の合成の写真の JPEG → Lanczos3 50% → JPEG q90（ファイルの読み書き・元のハッシュ・予算の確保・出力のダイジェストを含む） | 中央値 414〜420・最大 418〜426 ms | 0.5 秒 | 達成 |
| 13 | 同・bilinear（参考） | 中央値 289〜294・最大 291〜314 ms | 0.5 秒 | 記録 |
| 14 | 一括：ドット絵の PNG 1,000 件（トリム → 最近傍 ×4、メモリの中で読み書き） | 通し 468〜510 ms（各回の最大） | 5 秒 | 達成 |
| 15 | 5 分の 44.1 kHz ステレオの読み取り ＋ 波形・ラウドネス（トゥルーピーク）：WAV・FLAC | 中央値 195〜198・336〜346 ms（最大 197〜198・337〜348 ms） | 2 秒 | 達成 |
| 16 | 23 のケース（NFR-11〜15 の文書・結果）を、別のエンジン・キャッシュなしの一括の経路（1・3・16 スレッド）で作り直す | 値のダイジェストと PNG・JPEG・WAV のバイト列・解析の正規の形が一致 | 一致 | 達成 |
| 17 | 保存の通し（24MP → Lanczos3 50% → JPEG q90、予算の確保つき） | 実測 187〜188 MiB・見積もり 364.5 MiB（予算 4 GiB） | 予算以内 | 達成 |
| 17 | 筆の文書のエディタ（4096²・筆 999 本 ＋ 8px を 20 本、キャッシュの確保つき） | 実測 163.5〜163.8 MiB・見積もり 206.8 MiB（予算 4 GiB） | 予算以内 | 達成 |
| 17 | 小さい予算での保存（128 MiB）・エディタを開く（64 MiB） | 落ちずに `Limit` | 超える入力は落ちずにエラー | 達成 |

スレッドの数の記録（`--threads 4,16 --only 11,12,13,14,15`。p50／p95、ms。保存・解析は中央値、一括は通し。1 回、ロードアベレージ 4.1〜5.2（ケースごとの記録で 3.9〜5.4））：

| 項目 | 3 | 4 | 16 |
|---|---|---|---|
| ドット絵 2048²：`convert` | 9.97／14.4 | 7.42／7.63 | 2.61／2.89 |
| ドット絵 2048²：最近傍の拡大 | 12.6／13.8 | 9.53／10.1 | 3.20／3.56 |
| ドット絵 2048²：減色 | 21.6／22.7 | 21.6／22.2 | 21.6／22.2 |
| 音声 5 分：`normalize` の目標 | 38.3／39.7 | 37.5／37.9 | 35.8／36.3 |
| 写真 24MP・段 2：Lanczos3・鎖 | 16.3／18.8・16.8／17.1 | 11.9／12.2・15.9／16.4 | 11.9／12.1・9.00／9.15 |
| 写真 24MP・段 1：Lanczos3・鎖 | 59.6／64.5・65.8／68.3 | 54.8／56.5・50.4／51.4 | 17.8／20.2・18.5／20.8 |
| 筆（前の筆 5 万本）：8px・32px・64px | 0.50／0.56・5.84／6.14・23.6／24.2 | 0.46／0.54・5.80／6.03・23.5／24.0 | 0.47／0.55・5.84／6.01・23.4／24.1 |
| 筆のあとに最近傍 ×4（1024²）：8px・32px | 1.33／1.96・6.79／7.61 | 1.04／1.46・6.56／7.25 | 0.89／1.11・6.31／6.88 |
| 同（2048²）：8px・32px | 1.52／2.14・7.08／7.78 | 1.23／1.55・6.70／7.45 | 0.95／1.11・6.38／6.65 |
| 全面の塗りつぶし：連結・画像全体の同じ色 | 28.3／35.6・26.6／33.3 | 20.1／21.1・19.7／20.0 | 7.21／7.49・6.73／6.92 |
| 保存（Lanczos3） | 420 | 358 | 227 |
| 一括 1,000 件 | 503 | 365 | 119 |
| 解析（WAV） | 199 | 171 | 136 |

- 筆・正規化・減色は、スレッドの数でほぼ変わらない。
- 段 10 の途中（コミット c8286e7。`render_cached` で等倍の全体を描いていたとき）との比較（p95）：筆のあとに最近傍 ×4 の 1024²・8px は 18.1〜19.3 → 1.86〜2.17 ms、32px は 23.0〜23.6 → 7.62〜8.04 ms、2048²（参考）は 60〜72 → 2.1〜7.9 ms。24MP の写真の鎖は、等倍で描いた仮の値 266〜268 ms → 段 2 で 16.8〜17.2 ms。

### 16.3 未達・範囲外と理由（段 10）

値を変えずに速くできるもの（ダイジェストを外す・差分の計画・差分の適用・縮小の段・キャッシュ・表示の経路・paint の変わる範囲の区切り）は段 10 で入れて測り、それでも外れるものを未達として理由つきで記録する（ユーザーの決定）。目標の範囲は §16 の頭の 3 つ（筆は 32px まで・減色のプレビューは対象外・レート変換があるプレビューは対象外）だけで、その外のケース（64px の筆・減色・レート変換）は「範囲外」として記録し、判定しない。

- **音声の正規化の引数の変更**（NFR-11。p95 38.4〜40.1 ms。M13 段 1 で `gain_to` を値を変えずに O(n log n) にした（解があるとき）。測り直しは M13 段 7）：ラウドネスの計測はキャッシュに当たる（解き直さない）が、利得を求める `analysis::loudness::Measured::gain_to` が、候補の区間ごとに積分ラウドネスを全ブロックで数え直す（O(ブロック²)。5 分で 2,997 ブロック、32〜38 ms。使い捨てのテストで測って確かめた）。操作そのものの時間で、スレッドの数でもほぼ縮まない（16 スレッドで p95 36.3 ms）。値を変えずに速くする手は、段 10 では入れていない。
- **32px の筆のあとに最近傍 ×4 が続く文書**（NFR-12。1024² → 4096²。p95 7.62〜8.04 ms で、3 回のうち 1 回（負荷のいちばん低い回）が 8 ms を 0.04 ms 超えた。境目）：表示の経路（§12.8）で、筆は差分の適用、後ろの最近傍 ×4 は変わったタイル（筆 1 本あたり平均 19 枚）だけを描く。32px の筆そのものが 5.5〜5.9 ms、最近傍のタイルが 1〜2 ms。実行器の側で値を変えずに減らせるものは入れ終えた。さらに縮めるには、操作の実装（筆の描画か最近傍の範囲の描画）を速くする必要がある。4・16 スレッドでは p95 7.25・6.88 ms（1 回）。
- **全面の塗りつぶし**（NFR-12。3 スレッドで p95 32.7〜33.7 ms。4 スレッドで 21.1・20.0 ms、16 スレッドで 7.5・6.9 ms（1 回））：4096² の全画素を書く操作そのものの時間と見ている（スレッドの数で縮む）。3 スレッドでの目標 30 ms に届かない。
- **64px の筆**（NFR-12。範囲外。p95 23.3〜24.6 ms）：差分の計画と実行器はどちらも 0.1 ms 未満で、残りは筆を描く操作そのもの（前の筆の本数・スレッドの数によらない）。目標の範囲（筆は 32px まで）の外。
- **減色のプレビュー**（NFR-11。範囲外）：目標の範囲の外（§16 の頭）。2048² の 16 色のスプライトでは p95 22.6〜22.8 ms（記録）。
- 段 10 で解消したもの：8px の筆のあとに最近傍 ×4 が続く文書は、`render_cached` で等倍の全体を描いていたときは p95 18.1〜19.3 ms で未達だったが、表示の経路で 1.86〜2.17 ms になった。24MP の写真の引数の変更は、等倍で描くと p95 238〜268 ms（Lanczos3・鎖。段 10 の途中の値）だったが、段 2 の計画を表示の経路で描いて p95 0.16〜19.2 ms になった。

### 16.4 段 10 の部品の実測

- キャッシュ・差分の計画・範囲・変わった範囲・プレビューの段・セッション・メモリの見積もりの実測は、§12 の各項に書いた（§12.3〜§12.7・§12.10・§12.12）。
- 値のダイジェストは、帯に詰めて 4096² の RGBA8 が 31 ms、24MP の RGB8 が 36 ms（§8.6。保存・一括の時間に入る）。

### 16.5 M12 のアプリの道（エンジンの外）の実測

M12 の段 6（2026-10-24）。段 10 の `bench edit` はエンジンの中だけを測る。M12 で足したアプリの道を、アプリと同じ部品（`LibrarySession`・`EngineServices`・アプリのコーデックの組・取り込みと保存のジョブ）で測る道具を足した：`kura-devtools bench editor`（`edit::editor` の 1 手と kura:// の `/edit` のタイルの書き出し `tile::serve`、NFR-17 の取り置き・使用量）と `kura-devtools bench save`（保存のジョブの全体）。使い方・表・機械と負荷は architecture.md §13 の「M12 の実測」。どちらも新しいライブラリを作業用の場所に作り、bench edit と同じ生成器の入力を取り込みのジョブで入れ、同じ文書（`Edit::Replace` で 1 手で入れる。ノードの ID も同じ）・同じ手で測る。画面（IPC・WebKit）は含めない。判定の条件は §16.1 と同じ（M4 Max・プールを 3 スレッド・慣らし 10 回のあと 30 回）。

- **1 手（`edit::editor::step`）**：手を受けてから、表示の値と変わったタイルの一覧ができるまで（§16.1 の「エンジンの中」と同じ区切りを、アプリの口で測る）。段 10 の値とほぼ同じで、エディタのセッションが足す分（手の受け付け・下書きの依頼・文書の差分・表示の情報・配信用の表示の差し替え）は 0.03〜0.05 ms。NFR-11 の判定のケース（ドット絵 2048² の 6 操作、24MP の写真の段 2 の 3 つ）は p95 最大 18.7 ms で達成。NFR-12 の筆（1・8・32px、前の筆 0・999・5 万本）は p95 最大 6.41 ms で達成。未達は段 10 と同じ 2 つ：32px の筆のあとに最近傍 ×4（1024²）が p95 7.78〜8.01 ms（3 回のうち 1 回が 0.01 ms 超え）、全面の塗りつぶし 4096² が p95 29.7〜39.9 ms（4 スレッドで 21〜22 ms、16 スレッドで 8〜12 ms）。
- **タイルの書き出し**：RGBA8 は 1 枚 0.02〜0.07 ms（256 KiB）、PNG は 0.1〜0.6 ms（ドット絵 3.5〜42 KB、写真 70〜100 KB）。フロントと同じ 6 本同時で、変わったタイルの全部（4096² の 256 枚）を RGBA8 で 1.2〜2.0 ms、PNG で 6.4〜8.5 ms。1 手 ＋ RGBA8 のタイル（NFR-11 の 50 ms のうち Rust の中の分）は p95 最大 18.9 ms で、残り約 31 ms が IPC・WebKit の枠。
- **PNG のタイルは次の手を遅くする**：PNG はプレビューのプールで書くので（`tile::serve`）、1 手ごとに PNG を書き出すと、次の手が 20〜35% 遅くなる（最近傍 p50 12.7 → 17〜18 ms、写真の Lanczos3 16 → 20 ms、32px の筆 5.8 → 7.1〜7.9 ms で p95 は 3 回のうち 2 回 8 ms を超える、塗りつぶし 29 → 34〜38 ms）。RGBA8 だけなら段 10 と同じ値（タイルを書き出さない形とも同じ）。タイルの形式（段 5 で WebKit で測って決める。今は RGBA8）を PNG にするなら、PNG をプレビューのプールの外（小さな別のプール）で書く必要がある。RGBA8 のままなら、4096² の全面が変わる手で 64 MiB を送るので、IPC・WebKit の側の時間を画面で確かめる（見える範囲だけを描く形（等倍で 1600×1000）では 28 枚・7 MiB）。
- **確保器（ADR-163。M11）の影響**：1 MiB 以上の確保を毎回 `mmap` で取り直してページを 0 で埋め直すので、値が 1 つの大きな確保の操作（5 分のステレオの音声 約 100 MiB、減色）は段 10 の値より約 5 ms 遅い（bench edit を確保器ありと、外した一時のビルドで 2 組ずつ：利得 p50 8.4〜8.7 → 13.9〜14.0、正規化 36〜38 → 42 ms、減色 20 → 25.5〜26.2 ms）。画像はタイル（256 KiB）ごとの確保なので変わらない。M12 のエディタは画像だけなので M12 の判定は変わらないが、M13 の音声エディタの前に、確保器に解放した大きな領域を少しだけ（上限つき・時間で返す）使い回す口を足すか、エンジンが出力の領域を使い回すかを決める。
- **保存のジョブの全体**（`start_save` → ジョブ → 読む → 描く → 書く（`sync_all`）→ 予告 → 置く → コミット → Done の知らせ）：24MP の JPEG → 線形光で Lanczos3 50% → JPEG q90 の上書きが、中央値 454〜470 ms で NFR-13（0.5 秒）を達成（余裕 30〜46 ms）。同じ写真・同じ実行の場の段 10 の道（読み・描き・書き。414〜423 ms）より 33〜49 ms 長く、スレッドの数によらない。分かっている内訳は、待ち行列 0.6〜1.1 ms、積む呼び出し 0.35〜0.75 ms、出力の `sync_all`（macOS では `F_FULLFSYNC`。3.5 MB で約 7.5 ms）。DB は WAL・`synchronous = NORMAL` でコミットは同期しない。残り（約 25〜40 ms）は段ごとに分けていない（余裕を広げるなら、ジョブの段ごとの時間をログに出して分ける）。参考：途中の版に戻す（作り直し）451〜462 ms、別名で保存 458〜467 ms、元に戻す（使い直し）2.2〜5.6 ms、2 回目の上書き（bilinear）333〜339 ms、2048² のドット絵の PNG の上書き 95〜103 ms。
- **NFR-17**：エディタを閉じると、予算の使用量（取り置き・対話・持ち続ける分・一括）がすべて開く前に戻る（19 ケース × 3 回 × 3 つのスレッドの数）。開いている間は取り置き 1 GiB と、同じ量のキャッシュの確保。24MP の JPEG を開いて段 2 → 等倍で手を当てると、予算で数えた最大が 1032 MiB（段 2）・1111 MiB（等倍まで）、実際のフットプリント（基準の子との差）が 1166〜1187 MiB で、予算 4 GiB の内。
- **画面を使わないと測れないもの**：NFR-11 の 50 ms の全体（IPC の往復と DTO、kura:// のタイルの取得、`ImageData`・`createImageBitmap`・キャンバスへの描画）と、エディタを開いたときの NFR-07（ライブラリの表示の分。WebContent が持つタイルの絵を含む）。音声の NFR-11 は M13（エディタが画像だけのため）。

### 16.6 M14 の一括加工のジョブの通しの実測（M14 段 8）

2026-11-21。ADR-190 (2)・ADR-201。§16.2 の NFR-14 はエンジンの中（メモリの中で読み書き）の通しで、M14 で一括のジョブを足したので、アプリと同じ部品で一括のジョブの通しを測る道具を足した：`kura-devtools bench batch`（architecture.md §13）。結果の表は architecture.md §13 の「M14 の実測」。

- **測る範囲**（利用者の決定）：`start_batch` で積んでから一括のジョブの終わりの知らせ（Done）まで。ファイルの読み書き（アプリのコーデックの組）・1 件ずつの fsync と区切りの F_FULLFSYNC（`MacDurability`）・行と版のコミット・後のジョブを積む分を含め、後のジョブ（サムネイル・解析）は含めない（別に記録）。入力はドット絵の PNG 1,000 件（`sprite_batch`。§16.2 と同じ絵）をアプリの取り込みのジョブで入れたもの、レシピは「トリム・4 倍」（`bulk_doc`）。判定は上書きを 3 スレッドで、別のレシピの別名で慣らしたあと 3 回の最大。
- **実測**：上書き 2,701〜2,780 ms で NFR-14（5 秒）を達成。別名 2,857〜2,898 ms、16 スレッドで 1.2〜1.4 秒。後のジョブは、一括の終わりからジョブが最初に空になるまでを測る（1.4 秒ほど。確かめの眠りは含めない）。エンジンの中の通し（0.5 秒ほど）との差は、ファイルの読み書き・同期・コミット。
- **E4 のアプリの道**（利用者の決定）：一括を当てたアイテムのうち等間隔の 20 件（RGBA とパレットの PNG を半分ずつ）の元を新しいライブラリに入れ、エディタ（`editor::open` → 同じ文書 → `editor::save` の上書き）で保存した頭のファイルのバイト列が、一括の結果と同じ（違い 0 件）。M14 の完了条件の「エディタで同じ操作をした結果とバイト単位で一致」は、これと E4・E50（エンジン）・B1（一括の出力がエンジンで直に描いたものと同じバイト列）で満たす。
- **NFR-17**（利用者の決定）：`mem_smoke` の `batch_1000_stays_within_the_budget`。予算を小さくした 1,000 件の上書き・別名（128 MiB）と N → 1（4 GiB）は、待って全部当て、通しのメモリが予算 × 1.25 ＋ 4 MiB 以下（12〜13 MiB・548 MiB）で、予算で数えた一括の使用量は予算を超えない（予算の仕組みの不変条件。加えて、一括が予算を通って確保したことと、128 MiB で予算が足りずに待ったことを確かめる）。入らない予算（1 MiB・64 MiB）では落ちずに TooLarge で失敗する（1 MiB でも入る小さな絵は当てる）。

## 17. 受け入れテスト（`kura-engine` のテストとして実装する）

| ID | 内容 |
|---|---|
| E1 | 同じ文書と入力で 2 回描くとダイジェストが一致する。スレッド数を 1・3・16 にしても一致する。ノードのキャッシュの有無（なし・冷えた・温まった・上限 0・小さい上限）でも、2 つのプール（4 と 12 スレッド）で別々のキャッシュを持って同時に描いても一致する（段 10。`tests/cache.rs` の `every_example_is_the_same_with_and_without_the_cache`・`two_pools_render_the_same`、kura-core の `two_pools_render_the_same_value_at_once`） |
| E2 | 固定のコーデックだけの文書は、何度作り直しても値のダイジェスト（R1）が一致する。PNG と WAV は出力のバイト列（R2）も一致する |
| E3 | 版 2 は「元＋版 1 と版 2 の操作」から作られ、版 1 の出力を経由しない。非可逆形式で 2 回保存しても、値は元から 1 回エンコードしたものと同じ（継ぎ足しの出力の形式の継ぎ方は E49） |
| E4 | 同じ文書を同じ元に当てると、エディタの経路（`EditSession`・差分の計画・ノードのキャッシュ・差分の適用。3 スレッド・キャッシュの上限 0〜1 GiB）と一括の経路（保存の JSON を別のエンジンで読み、キャッシュなしの `render`。1・16 スレッド）で、計画（指摘を含む）・出力の値・固定のコーデックで書いたバイト列（PNG・WAV）・警告が同じ。ランダムな編集の列（引数・追記・外す・置き換え・仮の値・まとめ方・取り消し・やり直し・中止・量子化を挟む）のどの時点でも（段 10 で書き換えた。`tests/e4.rs` の `random_edit_sequences_match_the_bulk_path`。計画は作れるが描けない手（パレットにない番号のペン・置き換え）は、操作を足すと乱数の列で起きなくなることがあるので、それを必ず含む決まった列でも照らす（M14 段 1）。差分の計画が `compile` と同じことは `compile_snapshot_equals_compile`、鍵が同じことは `session_keys_equal_compile_keys`、登録表の追記だけの配列の扱いが違うエンジンで `compile_snapshot` すると鍵を求め直してそのエンジンの `compile` と同じになることは `session_keys_follow_the_registry_of_the_engine`） |
| E5 | 一括の対象の並びや件数を変えても、各アイテムの出力は変わらない |
| E6 | 結果を変えた操作の旧版のノードは旧版の実装で描かれ、旧版のゴールデンと一致する |
| E7 | 引数の形だけを変えた移行のあとも、旧版のゴールデンと一致する。文書のスキーマの移行も同じ |
| E8 | 未知の操作・新しすぎる操作の版・新しすぎるスキーマの文書は、読み込みでエラーになる。落ちない |
| E9 | すべての操作の例で、形の推論が実際の出力と合う（`Exact` は一致、`AtMost` はそれ以下）。`SpaceMap`・`TimeMap` も apply の結果と一致する |
| E10 | 切り抜いてから同じ量だけキャンバスを広げると、元の範囲の外を透明にしたものになる |
| E11 | 透明な余白のトリムは 2 回しても同じ。外接矩形を含む範囲で切り抜いてからトリムしても同じ |
| E12 | 最近傍で k 倍してから 1/k にすると元に戻る。Indexed8 はパレットを保つ |
| E13 | 90° 回転を 4 回、反転を 2 回で元に戻る |
| E14 | スプライトを分割してから同じ格子で結合すると元に戻る（間隔や空きを塗る `fill` を、元の形式で塗れる色にしたとき。透明の `fill` はアルファのない形式をアルファ付きにし、透明な色のないパレットには透明な色を足す） |
| E15 | 格子・ピボット・スライス・ループ点・マーカーが §6 の表のとおりに写る。範囲の外に出たものは警告付きで落ちる |
| E16 | 音声のトリムを 2 回するのは、合成した 1 回のトリムと同じ |
| E17 | ゲイン 0dB と長さ 0 のフェードは何も変えない。int16・int24 → f32 → 元のビット数の往復はビット一致 |
| E18 | 区間ごとに描いても（チャンク 1・7・4,096・全体）値が同じ。画像は、範囲（タイル）ごとに描いても、全体を描いたものの同じタイルと同じ。操作が申告した依存（`Reach`）の外の入力を変えても、範囲の中は変わらない。i64 の端に近い・負の大きな座標の要求も、出力のキャンバスに切ってあふれずに描け、遠い矩形を混ぜて畳んでも頼んだタイルを描く。量子化した出力も `render` と同じ（段 10。`tests/region.rs` の `reach_is_sound`・`region_equals_full_crop`・`render_area_matches_full`・`far_requests_are_clipped_to_the_canvas`・`quantized_outputs_match_render`、`render::region` の `rects_merge_cover_and_fold`）。M13 段 1：音声は核をチャンク 1・7・4,096・C−1・C・C+1・全体で描いた値が `apply` と同じで、入力を遅延の値（`MemorySource`）と、`audio_reach` の逆写しの外を無効にした部分の値にしても同じ。核のメタデータ・警告・誤りが `apply` と同じで、`passthrough` がずらした写しと同じ（`tests/audio_props.rs` の `e18_chunked_rendering_matches`・`e18_lazy_inputs_render_the_same`・`e18_partial_inputs_render_the_same`・`kernel_meta_warnings_and_errors_match_apply`・`passthrough_is_a_shifted_copy`）。M17 段 1：組を一度に描く口（`render_lane`）も同じ区切りで照らす。網は試験用のエンジン（`testing::stateful::engine`。今の登録表 ＋ 状態を運ぶ試験の操作 `test.iir1`）で回し、状態の表から描く核（格子 C・3·4,096・2C・1、先読み、リンク）も同じ網に掛かる。表の格子をまたぐ区間・順不同の区間・偽の表でも核の値が「表と入力」だけで決まること、先頭から順に流した参照とビット一致することは `audio::state` の単体テスト（`regions_in_any_order_match_the_reference`・`the_kernel_is_a_function_of_the_table`・`nan_states_are_canonical`・`non_finite_inputs_are_fed_as_zero_and_passed_through`） |
| E19 | ラウドネスの計測が EBU Tech 3341 の試験信号で ±0.1 LU。正規化したあとの積分ラウドネスが目標の ±0.1 LU。LRA が EBU Tech 3342 の試験 1〜4 で 10・5・20・15 LU（段 8）。`Measured::gain_to` の速い道（M13 段 1）が旧い O(n²) の求め方とビット一致（`loudness.rs` の `gain_to_matches_the_quadratic_reference`） |
| E20 | WAV の smpl・cue、AIFF の MARK・INST、Ogg の LOOPSTART・LOOPLENGTH を読んで書いても保たれる（FLAC の LOOPSTART・LOOPLENGTH も往復を確かめる。Ogg の書き出しは段 7 で足した。他のツールで書いた Ogg のループ点も読む）。範囲の外・長さ 0・逆向きのループ点はどの形式も書かない。名前の重なるタグは 1 つだけ書き、書いて・読んで・書き直すと同じコメント（FLAC はバイト列も同じ、Ogg はシリアル番号と CRC を除いて同じ） |
| E21 | 同じ点の列からは同じ画素ができる。差分で当てても全体を当て直しても同じ。ピクセルパーフェクトの規則どおり。TS と共有するベクタと一致する。実行器の経路（セッションで追記し、キャッシュにある前の出力に差分を当てる `render_cached`）でも同じ。表示の経路（`render_view`。§12.8）でも、筆の追記は描画のノードを差分の適用で描き、表示の値が `render` と同じ（段 10。`tests/e4.rs` の `appended_in_executor_equals_full`、`tests/view.rs` の `view_redraws_only_changed_tiles_after_strokes`） |
| E22 | 塗りつぶしは 4 連結・8 連結・許容差の定義どおりで、たどる順に左右されない |
| E23 | スポイトが返す色とインデックスが、描画結果の画素と一致する。スポイトは等倍の 1×1 の範囲を描いて拾い、縮小した段からは拾わない（段 10。`tests/region.rs` の `spoit_via_region`、`tests/preview.rs` の `level_values_are_not_for_saving`） |
| E24 | 中止すると `Canceled` になり、途中までの値もファイルも出ない。キャッシュの道・範囲の描画・継ぎはぎ・予算の待ち・新しい要求（予約）による中止でも同じで、中止したノードの値はキャッシュに残らない（描き終えた前段の完全な値は残ってよい）（段 10。`tests/cache.rs` の `cancel_keeps_the_cache_consistent`、`tests/region.rs` の `cancel_in_region_and_patch`、`tests/budget.rs` の `cancel_while_waiting_for_the_budget`、`monitor::tests::superseded_renders_are_canceled`） |
| E25 | 上限を超える出力は推論の段階で `Limit` になり、描かない。壊れたファイル・展開爆弾で落ちない。メモリの予算を超える計画は、見積もりの段階で `Limit` になり、操作が 1 つも動かない。見積もりは、描いた値で数えた生きている値以上（段 10。`tests/budget.rs` の `over_budget_plans_fail_before_rendering`・`estimate_bounds_every_example`・`estimate_bounds_chains`）。作業領域の申告は、データで量の変わる確保（塗りつぶしの集合と待ち行列・ストローク、aseprite のファイルと持っておくセル）を覆い、読むファイルの長さが見積もりに届く（`ops::paint::actions` の `work_covers_the_fill_and_stroke_buffers`・`paint::fill` の `work_counts_the_masks_and_the_whole_queue`・`codec::aseprite` の `work_covers_the_file_and_the_retained_cels`・`tests/budget.rs` の `file_lengths_reach_the_decoder_estimate`）。エディタが追い出しても足りずに `Limit` のときは、キャッシュの上限と確保を元に戻す（`interactive_fails_when_pinned_values_fill_the_budget`・`interactive_limit_after_eviction_restores_the_capacity_and_lease`）。今の取り置きとエディタのキャッシュの確保のもとで通りえない一括は駐車して、後ろの収まる一括を塞がない（`budget::tests::requests_over_the_reservation_park_and_do_not_block`・`standing_interactive_over_the_reservation_parks`・`tests/budget.rs` の `an_editor_lease_over_the_reservation_does_not_block_a_save`）。範囲の描画の見積もり（`EstimateSpec::area`。M13 段 1）が描いた範囲の値（常駐のバイト）以上で、流し解きがなければ全体の見積もり以下（`tests/budget.rs` の `area_estimate_bounds_audio_regions`）。流れの見積もり（`EstimateSpec::stream`）は、どの窓の範囲の見積もりも下回らない（`stream_estimate_covers_every_window`）。M17 段 1：見積もりの網は試験用のエンジンで回す（状態の表の流し解き・核の作業領域）。流し解きで解いた結果（状態の表）は描画の終わりまで数え（`tests/stateful.rs` の `estimates_hold_the_tables`）、入れ子の流し解きの見積もりは（上流のノード, 長さ）ごとに 1 度だけ求め（16 段の鎖でも終わる。`deep_chains_render_and_estimate`）、表は（解析するノード, 申告の番号）ごとに 1 度だけ数えて、段の数にほぼ比例して増える（`nested_estimates_grow_linearly`） |
| E26 | 解析と操作が一致する。申告した解析を実行器が渡した値と別に求めた値が同じで、操作はその値を使う（登録されたすべての操作の例）。意味の対：不透明な範囲とトリムで切り取る範囲、ラウドネスの値と正規化で使う値、色数とパレットへの変換、倍率と最近傍のリサイズ、格子と分割、無音とトリム、ループ点とループの設定、透過と形式の能力。登録されたすべての解析が対の表か「対のない解析」の表に載る（§11.5）。M17 段 1：網は試験用のエンジンで回し、状態の表（バイナリの結果）を申告する試験の操作の行（対の表・`FAKES` の `Perturb::Typed`（状態の語・有限でない標本の旗）・`kernel_registry`・何も変えない引数の `EMPTY_PLAN`）を足した |
| E27 | aseprite の合成が、照合相手の実装と一致する。段 4 の asefile との照合（300 個のランダムな絵。`tests/aseprite_ref.rs`）で満たす（段 8 でユーザーが決めた。Aseprite 本体で書き出したフィクスチャとは照らさない。ADR-152） |
| E28 | 自作の Ogg Vorbis の出力が、独立したデコーダ 2 つ以上（kura の読み取り（段 7 では symphonia、M16 段 2 から自作）・lewton）で読め、長さ・位置・ループのコメントが保たれる。ページが §9.7 の規則に従い（「長・次は短」が途中と最後の前に来る実際の出力でも）、品質の段・スレッド数・チャンネルとレートの範囲が約束どおり。NaN・±∞ を含む入力が 0・±1 に置き換えた入力と同じバイト列（シリアル番号と CRC を除く）、3〜8 チャンネルの並びを lewton と仕様の表で確かめる（`tests/ogg_vorbis.rs` と `codec::vorbis::encoder` のテスト） |
| E29 | Platform・External のコーデックを通った版は、デコードのダイジェストとコーデックの識別子（と環境の版）が記録され、変わったら検出される（失敗ではなく食い違いとして返す）。アンカーがあればアンカーから作り直し、出力が記録と同じになる。壊れたアンカーは見分ける（`tests/e29.rs`。偽の Platform のデコーダで Linux でも回る） |
| E30 | §16 の性能を、`tests/bench_edit.rs`（`#[ignore]`）と `kura-devtools bench edit` で測り、§16 と architecture.md §13 に判定つきで記録する。NFR-11・12 の時間は表示の経路（`EditorPath::show`・`render_preview` → `Engine::render_view`。写真は段 2 の計画で、段 1 も記録）で測り、NFR-16 は同じエディタの経路で等倍の全体を描いたダイジェスト（`render_cached`。`EditorPath::digests`）を一括の経路のものと照らす。テストが断言するのは正しさだけ（エディタの経路と一括の経路のダイジェストが同じ、予算を超える計画は描く前に `Limit`、見積もりが実際以上）で、時間は表に出すだけ（段 10 で書き換えた。`e30_preview`・`e30_stroke`・`e30_save_bulk_analysis`・`e30_memory`、kura-devtools の `quick_writes_a_record_for_every_nfr`。目標の範囲の外（32px を超える筆・減色のプレビュー）を達成・未達にしないことは `out_of_scope_records_are_not_judged`） |
| E31 | 変わった範囲の推論は保守的：ランダムな文書へのランダムな編集の前後を全体で描いた差が、推論した範囲（`Engine::delta`）に入る。`render_cached` が報告する変わったタイル（`Arc` の同一性で絞ったもの）は、中身の変わったタイルを含み、推論の範囲の中にある（段 10。`tests/delta.rs` の `inferred_delta_contains_actual`・`changed_tiles_by_identity`。局所の編集が全体に落ちないことは `local_edits_do_not_fall_to_all`、継ぎはぎが毎回まっさらに描いたものと同じことは `incremental_equals_fresh`）。ランダムな手（`testing::region` の `random_edit`・`random_step`。種類は `EDIT_KINDS`・`STEP_KINDS`）は、ノード 1 つの引数・描画への追記・途中の動作の差し替え・有効の切り替え・フェードの長さ・ループ点・メタデータ・canvas の fill だけ・種だけと、線形の列の構造の手（置き換え・消す・動かす・足す）、2〜3 手をまとめて途中の版を飛ばすもの（`multi`）、入力の値だけの変更（`random_step_or_input`）。決まった場合：Indexed8 の上流でパレットだけが変わると後ろは全体（`palette_changes_upstream_stay_all`）、元・エンジン・段の違いで全体（`delta_falls_to_all_for_other_sources_engines_or_levels`）、持ち上げた canvas の fill だけの変更が全フレームに広がる（`lifted_param_change_spans_all_frames`）、前の値で無効だったタイルを同じ実体でも報告する（`refine_reports_tiles_that_were_holes`）、継ぎはぎが前の値のパレットの違いで断ったら前の値なしで描き直す（`render_area_redraws_without_a_base_of_another_palette`）。段 10 の検証で抜けを見つけた種でも回す（`inferred_delta_contains_actual_on_found_seeds`）。表示の経路（`render_view`。§12.8）の報告も、表示する範囲の中で中身の変わったタイルを含み、推論と「前回は無効で今回描いたタイル」の中にあり、表示する範囲のタイルは `render` と同じ（`tests/view.rs` の `view_equals_render_on_random_edit_sequences`・`view_equals_render_on_found_seeds`・`view_redraws_only_changed_tiles_after_strokes`・`view_at_levels_equals_the_level_render`・`view_follows_a_moving_viewport`・`view_handles_palette_changes_upstream`）。表示の値から配信に要るもの（形式・パレット・メタデータ・フレームの表示時間と繰り返し）が取れる（`view_values_expose_what_delivery_needs`） |
| E32 | プレビューの段：段 0（と段 0 に落ちた計画）は `render` とビット単位で同じ。段 1〜3 はスレッドの数によらず同じで、縮めた引数が段の形で推論を通る（通らなければ段 0 に落ちる）。継ぎ目までのノードは、等倍の計画と同じ指紋・同じ値。段の値は保存・解析・スポイト・ダイジェストに使えない（段 10。`tests/preview.rs` の `level0_equals_render`・`preview_deterministic`・`scaled_params_infer`・`prefix_before_switch_is_exact`・`level_values_are_not_for_saving`・`fallback_reasons`・`choose_level_rules`。今の登録表の操作では届かない段 0 に落ちる理由（`Infer`・`Analysis`）と Skip の操作を外す道は、試験用の操作で `fallback_reasons_of_level_nodes`。近似の程度は `preview_approximates`。M19 段 1 で画像の調整（露出・トーン・レベル・カーブ・反転）を、段 2 で色の調整（ホワイトバランス・色相彩度明度の調整と色付け・自然な彩度・カラーバランス・チャンネルミキサー）を、段 3 で効果（ガウスぼかし・アンシャープマスク・ビネット）を、段 4 で回転（`image.rotate`）を、段 5 で自動補正（`adjust.auto_levels`・`adjust.auto_white_balance` の `Preview::ScaledFullAnalysis`・`need_ports` と `scaled_full_analysis_topologies_cache_and_estimate`）を足した。値の飛ぶポスタリゼーション・しきい値は入れず、ノイズは画素差でなく標準偏差を `preview_noise_matches_stddev` で比べる） |
| E33 | `EditSession`：素朴な参照の実装（文書を丸ごと写す）と、ランダムな編集の列のどの手のあとでも、同じ文書（正規の JSON）・Rev・取り消しの可否・履歴の長さ・誤りの種類・鍵になる。同じ列を 2 回当てると同じ Rev・鍵・文書。まとめ方・仮の値・上限・構造の手・検証（E8・E25）が約束どおりで、頭の文書から作り直すと同じ文書・同じ鍵になり、`to_graph` を compile・render すると素直に組んだ文書と同じ値（段 10。`tests/session.rs` の `matches_the_naive_model_on_random_sequences`・`same_sequence_gives_same_revs_keys_and_documents`・`reopening_from_the_head_gives_the_same_document_and_keys`・`to_graph_compiles_and_renders_like_the_plain_document` ほか） |
| E34 | 文書の部品（`doc_parts`。§4.4。M12 の段 2）の形は凍結：決めた文書の根と空の切れ目のダイジェストの 16 進が変わらない（`doc_parts::tests::parts_format_is_frozen`。変えるなら新しいドメイン（`-v2`）で別の形にする）。`PART_CHUNK` が追記だけの配列の切れ目（`session::log::CHUNK`）と同じ。分けてつなぐと文書の正規の JSON に戻り、分け直しても同じ組になる（ChaCha8 のランダムな文書でも）。追記した版どうしで前の切れ目を共有する（200 本 → 210 本で新しい部品は最後の切れ目・ノード・根だけ。`appending_shares_all_but_the_last_chunk`）。壊れた部品（足りない・本文がダイジェストと合わない・種類の違い・`count` の違い・切れ目の数と並びの違い・殻が `[]` でない・余分な項目・切っていない長い配列・正規でない本文、ChaCha8 のランダムな壊し方）は `Invalid`（`BadGraph`）で落ちない、同じ切れ目を参照して膨らませる組は `Limit`（`broken_parts_are_refused`・`random_documents_round_trip_and_random_damage_is_refused`・`amplification_is_limited`）。ファズの対象 `doc_parts`（`testing::fuzz_doc_parts`。つないだ文書を分け直すと同じ根になることも見る） |
| E35 | 流れの解析（M13 段 2）：表示の 4 つと `loudness_gating` のすべての例（チャンクの境をまたぐ・NaN・空・低いレート）で、長さの決まった形と上限の形（`AtMost(frames + k)`）について、窓を 1・7・4,096・C・全体・ChaCha8 の乱数で切って流した結果の正規の形が `run` と同じ。どの音声の解析も両方の形で流れを返す。`Peaks::coarsen` が `compute` と同じ。解析の扇に値を流した結果・流れのデコードを通した結果が `analyze_many` と同じ。どの流れも、終わりの長さが受けた長さ・形と違う・上限を超えて受ける・重なる／飛んだ窓・チャンネルの数の違いは `Internal`。前の段のデコーダが途中まで流してから次の段へ回ると、扇は作り直して後の段の値だけで解き、中止すると全部の要求が `Canceled`（`tests/audio_stream.rs` の `e35_streamed_analyses_equal_run`・`audio_analyses_all_stream`・`fan_over_values_equals_analyze_many`・`e35_stream_lengths_are_checked_for_every_analysis`、`tests/decode_stream.rs` の `fan_over_decoders_equals_analyze_many`・`fan_begins_again_when_a_decoder_falls_through`・`canceling_stops_the_fan`、`peaks.rs` の `coarsen_equals_compute`）。M17 段 1：状態の表（試験の操作の `test.iir1_state`）も同じ網に掛かる（`audio_analyses`） |
| E36 | 音声のチャンクの値（M13 段 1）：作り方（互換の `new`・`AudioBuilder`・`from_chunks`・源）と長さ（0・1・C−1・C・C+1・2C+37）と NaN で、`kura-pcm-v1` のダイジェストと等しさが変わらない（式の凍結のテストはそのまま）。WAV・AIFF（すべての符号化・1〜8 チャンネル・フィクスチャ）とアンカーの源をランダムな順のチャンクで読んだ値が `decode` と同じで、アンカーの源の値のダイジェストが記録の `value_digest` と同じ。LRU が上限を超えない。本番のコードで `to_planes` を使わない（`tests/audio_chunks.rs`、`tests/rules.rs` の `engine_src_does_not_flatten_audio`、ファズの対象 `audio_source`） |
| E37 | 音声の範囲の描画：ランダムな音声の文書・ランダムな区間（1 フレーム・チャンクの境 ±1・終わり・2 つの区間）で、`render_area` の有効なチャンクが `render` と同じ（入力は常駐と遅延の両方。`fallbacks`・`rebased` は 0、警告は `render` の部分列。量子化した出力も同じ）。`audio_reach` の外の入力を壊しても・無効にしても区間の中は同じ。音声を出す操作は例で `audio_reach` が `Global` でない。trim → normalize で流し解きが起き、結果が `render` と同じで、計測はキャッシュに入る（`tests/audio_region.rs` の `audio_region_equals_full_on_random_documents`・`audio_reach_is_sound`・`audio_region_declarations_match`・`quantized_audio_regions_match_render`・`normalize_region_presolves_its_measurement`・`partial_values_deliver_only_drawn_chunks`）。M17 段 1：試験用のエンジンで、状態を運ぶ試験の操作を混ぜたランダムな文書でも同じ（`stateful_region_equals_full_on_random_documents`）。`audio_reach_is_sound`・`audio_region_declarations_match` も試験の操作の `Aligned`・`Prefix` を確かめる |
| E38 | 音声の継ぎはぎと変わった区間（E31 の音声版）：ランダムな手の列（引数・フェードの長さ・ループ点・ゲイン・トリムの終わり・正規化の目標・有効の切り替え・構造の手・入力だけの変更）で、表示の窓をときどき動かし、キャッシュの上限 0・1 MiB・1 GiB で、`render_view` の有効なチャンクが `render` と同じ。報告は変わったチャンクを含み、推論と「今は有効」の中にある。前後を全体で描いた差は推論に入る。継ぎはぎはまっさらに描いたものと同じチャンクを持つ。ループ点だけの手は標本の報告が空で `meta_changed` が真、チャンクを共有する。トリムの終わりは尾だけを報告する。表示の値は頼んだ区間のチャンクしか持たない（`tests/audio_region.rs` の `audio_view_equals_render_on_random_edit_sequences`・`audio_inferred_delta_contains_actual`・`loop_only_change_reports_no_samples`・`trim_end_change_reports_the_tail`・`audio_view_keeps_only_requested_chunks`）。M17 段 1：試験の操作を混ぜた文書と手の列（表に入れない引数だけの手 `iir_out`・表を解き直す手・上流の手）でも同じ（`stateful_view_equals_render_on_random_edit_sequences`）。表に入れない引数だけの手は表を解き直さず、表示の外だけを変える上流の手は表を流し直さない（`tests/stateful.rs` の `output_only_changes_reuse_the_table`・`changes_outside_the_view_do_not_solve`） |
| E39 | 音声の流れ：`Engine::stream_audio` の窓を連結したものが `render` の出力と同じ（量子化を含む。窓は頭から順・重ならず・チャンクに揃い、頼んだ区間に掛かるチャンクだけを流す）。`digest_audio_output` が `Value::digest` と同じ。`LoudnessScan` に窓（1・7・4,096・C・ランダムな切れ目）で渡した結果が段 6 の参照とビット一致。流れの解析の結果が `run` と同じ（`tests/audio_stream.rs` の `streamed_windows_concatenate_to_render`・`streamed_digest_equals_value_digest`・`presolved_measurement_equals_run`、`loudness.rs` の `scan_by_windows_equals_the_reference`、`audio::stream` の `pcm_digest_equals_value_digest`）。M17 段 1：試験の操作を混ぜたランダムな文書でも窓の連結が `render` と同じ（`stateful_windows_concatenate_to_render`）。入れ子の鎖（試験の操作 3 つ）の全体の描画・範囲の描画・流れのダイジェスト・保存が先頭から順に流した参照とビット一致し、表は描画ごとに 1 回ずつ解く（`tests/stateful.rs` の `nested_chain_matches_the_reference`） |
| E40 | 波形の段の部分更新：ランダムな値・変わった区間（保守的な大きめも）・長さの変化・`finest`／`coarsest` の組で、`peaks::patch` と `Patcher`（流れ経由。推論した区間だけを流す。トリムの終わりの手を含む）が `compute` と同じ（`peaks.rs` の `patch_equals_compute`、`tests/audio_stream.rs` の `patcher_equals_compute`） |
| E41 | 長い音声：48 kHz ステレオの合成の源（LRU 64 MiB）で、trim → fade → normalize → gain → set_loop の文書に 1 手（ゲインの引数）を当て、見えている 10 秒 ＋ 試聴の 6 秒を `render_view`。(1) `estimate(spec.area)` のピーク ≤ N（LRU ＋ 64 MiB）、(2) `drawn_chunks` が区間のチャンクの数 × ノードの数を超えない、(3) 源が作ったチャンクの数（最初の流し解きを除く）が区間の分だけ、(4) 出力の常駐のバイトが区間の分以下。通常は 6 分、60 分と 3 時間は `#[ignore]`（`--release -- --ignored`）。実際のピークは kura-devtools の `mem_smoke` の `audio_60min_step_stays_within_n`（`#[ignore]`）で測る（`tests/long_audio.rs`）。M17 段 1：状態を運ぶ試験の操作の入った文書（手はその下流の gain）でも同じ（`stateful_step_on_six_minutes_stays_small`、60 分は `#[ignore]`） |
| E42 | 流れのデコード（M13 段 2）：すべての音声のフィクスチャと作り方の WAV・AIFF で、`decode_stream(_path)` の読み取りの記録（`value_digest` を含む）が `decode(_path)` と同じ。窓を連結すると値と同じで、窓は揃って順。ファイルから読む形が読み口から読む形と同じ。`Unsupported` で次の段へ回ると `begin` が呼び直される。見込みの長さが外れると 2 度目で正しいダイジェスト。FLAC の MD5 違いは `Decode`。`PcmTreeDigest` がランダムな長さ（0〜3C、1 MiB の境の前後）・チャンネル（1〜8）・区間の順・NaN で `PcmDigest` と同じ、重なりは `Internal`。封をした作業用の f32 WAV が `anchor::write` と同じバイト列で、`open_source` で読むと同じ値・同じ記録。`verify_stream` が壊れたものを `AnchorBroken` にする。moov が 64 MiB を超える m4a でも、流して読んだ記録・ファイルから読む形が `decode` と同じ。段ごとに形を読む口（`shape_path_staged`）が段の順を守り、流して読む見積もり（`stage_stream_work_bytes`・`PickedStage::shape_bytes`）が埋め込みの画像・タグ・Vorbis の表で持つ確保の山を下回らない（`tests/decode_stream.rs`、`tests/stream_held.rs`、`audio/digest.rs`・`codec/held.rs` の単体テスト、`tests/anchor.rs` の `sealed_work_file_equals_anchor_write`） |
| E43 | 流れの書き出し（M13 段 3）：ランダムな音声の文書（量子化・normalize の流し解きを含む）と決まった長さ（0・1・31・33・ブロック・チャンク・窓の境の前後）× WAV（8/16/24/32・float）・AIFF・FLAC（8/16/24）・ogg（既定・−1・10）で、`CodecSet::encode_stream(Engine::output_stream)` のバイト列・`StreamEncoded`（`stamp(file_digest)`）が `encode_bytes(render の値)` と同じ。値のダイジェストが `render` のダイジェストと同じ。警告が同じ。値の生産者を 1 チャンクずつに縛っても同じ（メタデータつき）。全体を 1 度も流さないエンコーダは `Internal`。Ogg Vorbis の流す形は、レート 8〜96 kHz・1〜8 チャンネル・品質・長さ（0〜blocksizes[1] の前後・数秒）・窓 7〜4,109 フレーム・区間 3 ブロックで一度に渡す形と同じバイト列、照合の C ともビット一致。偽の AAC の backend で m4a が同じ（窓の切り方によらず backend に渡る区切りが同じ）。生産者を窓ごとに後ろから流しても `render` と同じで、流し解きは 1 回（`tests/encode_stream.rs`、`codec/vorbis/stream_tests.rs` の `streamed_equals_one_shot`・`oracle_streamed_matches_c`・`streamed_long_equals_one_shot`（`#[ignore]`）、`platform/aac.rs` の `streamed_m4a_equals_encode`、`tests/audio_stream.rs` の `output_stream_reproduces_render_in_any_order`）。M17 段 1：試験の操作を混ぜたランダムな文書と決まった長さの鎖（格子 C と 3·4,096・先読み・リンク）でも同じバイト列（`stateful_streamed_encode_equals_encode_bytes`） |
| E44 | 長い音声の保存（M13 段 3）：48 kHz ステレオの合成の源（LRU 64 MiB）の trim → fade → normalize → gain を WAV・FLAC・ogg q5 に流して書く（書き先は数えるだけ）。見積もりのピーク ≤ LRU ＋ 128 MiB、源が作ったチャンク ≤ (パスの数 ＋ 流し解き) × 全体、受け手に渡る窓は 16 チャンクまで（出力を組まない）。通常は 2 分（ogg は 30 秒）、60 分・3 時間は `#[ignore]`（`tests/long_audio.rs` の `two_minute_save_streams`・`sixty_minute_save_streams`・`three_hour_save_streams`）。流して書く見積もりが窓 ＋ エンコーダの申告 ＋ resident 以上で、書いたバイト列を持たない（`tests/budget.rs` の `stream_estimate_bounds_streamed_saves`。E25 の行）。M17 段 1：源の読みの上限は「(パスの数 ＋ 流し解きの数) × 全体」で、流し解きの数は入れ子で増える。状態を運ぶ試験の操作 → normalize（流し解きが入れ子で 2 回）の文書でも同じ（`stateful_two_minute_save_streams`、60 分は `#[ignore]`） |
| E45 | 時間の写し（M13 段 4）：ランダムな線形の音声の文書（trim・resample・外したノード・ほかの操作）で、`Plan::time_chain` がノードの数・順と合い、各ノードの入力の形が前の出力、出力の形が推論の形、外したノードは `Identity`、trim は `Segments`・レートを変える resample は `Rate`。`Segments` は範囲の中で `back(pos(x)) == x`（区間の終わりは `back_end(pos_end(x))`）。`Rate { from, to }` の往復は \|back(pos(x)) − x\| ≤ from/(2·to) + 1/2（整数で diff·2·to ≤ from + to。上げるレートでは厳密）。`Unknown`・`Reset` は None。`pos_end` が `map_audio_meta` のループの終わりの写しと同じ（`tests/time_chain.rs` の `chain_follows_the_plan`・`back_inverts_segments`・`rate_back_is_within_half_a_step`・`pos_end_matches_the_loop_mapping`） |
| E46 | 波形の段の小分けの部分更新（M13 段 4）：ランダムな値・変わった区間・長さの変化・段の組・渡し方（`feed_chunk` と `partial` の混ぜ方、窓の切り方）で、`PeaksPatch::assemble` が新しい値を `compute` したものと同じ。`fresh` も同じ。R を受け切る前の `assemble` は `Internal`、チャンクに揃わない窓・形の違う流れは誤り。計画の出力を `Engine::stream_audio` で区間ごとに何回にも分けて流しても（表示の値のチャンクと混ぜても）同じ（`tests/peaks_patch.rs` の `incremental_patch_equals_compute`・`partial_patcher_over_many_streams`） |
| E47 | `CacheLease::set_extra`（M13 段 4）：extra は描いていない間の確保（`settle`）と持ち続ける対話の申告に入り、描く間の確保（`admit_cached`）にも足される。予算が足りなければキャッシュの上限を下げて場所を空け、extra を越えて伸ばさない。0 に戻せば上限も戻る（`tests/budget.rs` の `cache_lease_counts_the_extra`） |
| E48 | レシピのファイル（M14 段 1）：書いて読むと同じ（`Recipe` が等しく、書き直したバイト列も同じ）。正規でない JSON（整えたもの・キーの順の違い・BOM つき・並べていない結び付け・重なった `requires`・省いた項目・引数の整数を 16.0・-0.0 と書いたもの）も読め、書くと正規の形（読んだ文書は正規の形に往復させて持つので、読んだ `Recipe` は書いて読み直したものと等しい）。`requires` は文書から求めたものと同じで、違うファイルは断る。§4.3 の各段の誤り（Kura のレシピでない・新しすぎる schema（壊れているより先）・知らない種類と項目・知らない操作（`requires` の食い違いより先）・新しすぎる版・移せない版・引数の型と範囲・固定の素材と Selection の入力・入力 2 つ・出力 2 つ・PerElement・Keep＋量子化・読み方の知らない項目・文書のスキーマと規則の版・ノードの数・結び付けの誤り（ないノード・外したノード・ない引数・種類の違い・片方の誤り・重なり・全体と片方・65 個・長すぎる秒・N → 1 の結び付け）・名前と説明の長さと制御文字・大きすぎる・深すぎる・膨らむ数）が、それぞれ決めた誤り（コード）になる。ChaCha8 の壊し方（バイトの反転・切り詰め・断片の差し込み・型の入れ替え・入れ子 1〜150 段・上限の前後の長さ・数の書き換え、1,000 回）で落ちず、`Internal` にならず、読めたものは書いて読み直すと同じ。書けたレシピは必ず読め、読めたレシピは必ず書ける（深さの境と、正規の形でちょうど 4 MiB の境で、書く側と読む側が同じところで断る）。旧版・移す版・退役した版の操作を含むレシピは読めて印（`OpStatus`）が付き、旧版の実装で当たる（`tests/recipe.rs`、旧版の印は `tests/versions.rs` の `recipes_with_old_versions_load_with_notes`） |
| E49 | 継ぎ足しの出力（M14 段 1）：レシピが Keep なら頭の形式・設定・量子化、To ならレシピのもの。Keep＋量子化・出力 2 つ・PerElement は断り、大きすぎれば `Limit`（`doc.rs` の単体テスト）。ランダムな base・レシピ（画像と音声、出力の形式・量子化つき、200 組）で、構造・ID・種・`next_id`・出力が規則どおり（出力の ID は頭のもの。頭・レシピの出力の ID は 0〜2）、継いだ文書の値が「量子化を外した base の値に、出力を継いだレシピを当てた値」と同じ、結合則（`compose(compose(a, r1), r2) == compose(a, compose(r1, r2))`）、空のレシピは base と同じ（`tests/recipe.rs` の `compose_follows_the_rules_on_random_documents`） |
| E50 | 結び付け（M14 段 1）：`instantiate` は同じ入力から同じ文書・同じ記録（2 回・並びを変えた一括・別のエンジンでも）。結び付けのないレシピは `compose` と同じ。設定の値が §4.3 のとおりに書かれる（格子は count を除いてそのまま、ピボットは切り捨て）。秒の直しが `round_half_even(ms·rate/1000)`（レート 8k・22.05k・44.1k・48k・96k、ms 0・1・5・10・15・30・999・1,500（22.05k・44.1k の 5・10・15・30 は丁度半分で、偶数へ下にも上にも丸まる）、終わりから）で、前に `audio.resample` があれば変えたあとのレートを使う。値がないと `Missing`、前に座標・時刻を変える操作があると `Moved`（外したノードは恒等、頭の文書の操作は数えない）、長さが決まらないと `NoLength`、音声でないと `NotAudio`、範囲・検証を通らないと `OutOfRange`、前の部分が推論できないと `Invalid`。結び付けた文書を正規の JSON にして別のエンジンで読み直して描いた値・PNG と WAV のバイト列・警告が、エディタの経路（`EditSession` で頭を開き、レシピのノードを結び付けた値で足し、レシピの出力が To ならその形式を出力に置いて `render_cached`。Keep なら頭の出力に触らない）と同じで、出力の ID・形式・量子化・展開も同じ（E4 の延長。出力の形式・量子化つきのランダムな頭の文書と、格子・ピボット・ループ・秒・コマの時間を結ぶ決まったレシピ 8 つ。うち 2 つは結び付けたノードの後ろに `image.pad`・`image.fit_canvas`・`meta.anchor_pivot` を置き、計算した矩形・点の `image.canvas`・`meta.set_pivot` を並べた文書と同じ値になる。pad・fit_canvas を前に置くと `Moved`）。作り直しの見本集に、継いで結び付けた文書（画像は `image.pad` を含む）を凍結した（`tests/recipe.rs`・`tests/replay.rs`） |
| E51 | 相対の指定の操作（M14 段 1）：`image.pad`・`image.fit_canvas` は、入力の形から計算した矩形の `image.canvas` と値・メタデータ・警告・推論した形がビット単位で同じ（例のすべてと、ChaCha8 のランダムな大きさ・形式（Indexed8 を含む）・フレームの列・格子とピボットとスライスのあるシート・余白（負・比）・長さの 6 種・9 点・`fill`・`allowCrop` の 500 組。矩形の作れないものは推論で断る）。`meta.anchor_pivot` は計算した点の `meta.set_pivot` と同じ（トリムしたフレームを含む 300 組。画像の外は推論で断る）。余白 m（0 以上）と −m を続けると、元を全体の矩形の canvas に通したものと同じ（アルファのある形式は元とビット単位で同じ）。9 点の位置が床の規則どおり（差が奇数・偶数・負）。`allowCrop` がなければ縮む大きさは推論で断り（大きさの決まらない入力は実行で）、`keep`・`multipleOf`・`pow2`・`longest` はいつも通る。格子・ピボット・スライスが平行移動で写り、はみ出たものは警告付きで落ちる。0 以下・上限を超える大きさ、範囲の外の値、使えない比・倍数は、どの引数かを付けて断る（pad で両辺が同じだけ削りすぎ・足しすぎたら前の辺の引数）。大きさの決まらない入力（trim の後ろ）の pad は、等倍で描けるならプレビューの段 1〜3 でも描ける（段の余白は ⌈n/2^k⌉。`tests/preview.rs` の `pad_after_trim_draws_at_every_level`）（`tests/relative_ops.rs`、各操作の単体テスト、`geom.rs` の単体テスト） |
| E52 | 旧版を見分ける口（M14 段 1）：試験用の登録表（今の版・旧版・実装を消して移す版・旧版へ移す古い版・退役した版）で、`Registry::status` が Current・Migrated・Legacy・Retired・知らない操作・新しすぎる版を返し、`resolve` の選ぶ実装の版と `uses` が同じ。旧版の版が今の版以上なら登録で断る。本物の登録表で、旧版の版は今の版より小さい（`tests/versions.rs`・`op::tests`・`ops::tests`） |
| E53 | 引数の記述の印（M14 段 1）：登録表のすべての版の記述で、矩形・大きさ（`Size`。M19 段 4）・区間・筆・パレット・格子・単位が samples の整数・点は `source`（`meta.anchor_pivot` の `offset` だけは理由つきで `free`）、長さ・余白・キャンバスの長さは `ratio`、レベル・カーブ・チャンネルミキサーの行（M19）は `free`、ほかは `ratio` にしない。`binds` の種類と引数の種類の組が §7.2 の組に合い、結び付けを置く引数は表に 1 行ずつ（`tests/param_origin.rs`） |
| E54 | 表示だけの系列（M18 段 1）：試験のダイナミクスの操作 `test.dyn` のノードの圧縮量の系列を `Engine::stream_node_series` で流すと、全体と区間（チャンクの途中から・境の 2 フレーム・離れた 2 つ・最後の半端なチャンク）のどれでも、ノードの入力に素朴な参照（全体を先頭から順に流す）を当てた系列とビット一致する（窓は `stream_windows` のもの・窓の中で表を解き直さない・ノードの出力をキャッシュに入れない。リンク・先読み・C を割り切らない格子と、M/S・サイドチェーン・実物の格子の 2 つの引数で）。上流に状態を運ぶノード（`test.iir1`）があっても、流す前に解いた表を窓の中で解き直さない（表を解いた数が流す前後で同じ。キャッシュの上限が小さく、全体の窓の値で窓を描く途中に表が追い出されても）。表がキャッシュになければ流さずに `Unsupported`（`missing_port_solves` の出力の仕事に表が 1 つ。`PresolveJob` で解いたあとは流せる）。系列を出さないノード（核のない操作・系列のない核・何も変えない引数・外したノード）は `Unsupported`。系列の見積もり（`EstimateSpec::series_area`）は出力のポートの見積もりより小さくなく、ノードの出力がキャッシュにあってもノードを描く分を数え（`tests/series_stream.rs`）、1・2 スレッドと大域のプールで流す間の確保の山が見積もり ＋ 256 KiB の内（独立・リンク・格子 2C と先読み・M/S とサイドチェーン・3 チャンネル × 3 つの窓。`tests/series_heap.rs`）。核の `render_series` は全例で、1 度に描いても 7 フレームずつ逆順に描いても（長い例は格子とチャンクの境の前後）参照と同じで、同じ核で続く区間を音と系列で交互に描いても同じ（`testing::dynamics` の単体テスト）。M18 段 5 で広げた：`audio.eq` v2 の動くバンドの系列（当てている利得の差）が素朴な参照（`testing::eq::reference_series`）とビット一致し（L/R・M/S・3 チャンネル）、並びの申告（`Op::series_layout`：バンドの番号・信号・掛かるか）が核の系列の数と同じ。動くバンドのない v2 は `Unsupported`。入力・出力を添えた流し（`stream_node_series_with`・`SeriesExtras`）の系列・出力は、別々に描いたもの・ノードの値とビット一致し、確保の山が見積もり（`series_area` ＋ 添える平面）＋ 256 KiB の内（`tests/series_heap.rs`） |
| E55 | コンプの静的な曲線（M18 段 2）：`audio.compress` に 1 kHz の正弦（48 kHz。−80 dB から 50 ms で dB に直線に立ち上げて 150 ms 保つ）を通し、最後の 10 ms の圧縮量の系列の平均が、クリーン・オプトは引数の曲線（Giannoulis ら 2012 の滑らかなニー・range）と、パンチは帰還の式（y = 曲線(x − y) を 2 分探索で解いたもの）と ±0.1 dB（attack 0.005 ms・release 2,500 ms。ピークの検出はピークのレベル、実効値の検出は実効値のレベル（ピーク − 3.01 dB）で照らす。スタイル 3・検出 2・しきい値 −40・−20・−6 dB・比 1.5・4・20・∞・ニー 0・12 dB・range 60・9 dB・水準 −50〜−1 dBFS の 8 つの 2,304 例。最大の差は 0.034 dB）（`ops::audio::compress` の単体テスト） |
| E56 | リミッターのトゥルーピーク（M18 段 3）：`audio.limit` の出力を `analysis::loudness::measure` で計ったトゥルーピークが上限を超えない（0 件）。コーパスは ChaCha8 の雑音・ナイキスト付近の正弦（0.45・0.49・0.4987 fs）・矩形（周期 7・16・33）・インパルス・全振幅の ±1 の交互・無音からの立ち上がり・EBU Tech 3341 の 15〜19 を +6・+12 dB（±1 で切る）・fixtures の音声 4 つ（掃引 16・24 ビット・モノラル・Vorbis 3 チャンネル）。引数は上限 −30・−1・0、入力の利得 0・12・24、先読み 0・0.1・5・20 ms、release 1・100・1,000 ms、リンク 0・50・100 のすべての組（324）で、合成の信号はレート 44.1・48・96 kHz とチャンネル 1〜3 を組の番号で回す。下げすぎない：定常の 1 kHz の正弦は後半のトゥルーピークが上限の −0.1 dB 以内。測り（`e56_statistics`）は直した回数の分布・まとめて下げたブロックの数・上限との差の最大を出す（`tests/limiter.rs`） |
| E57 | ダイナミック EQ の値の約束（M18 段 4。`tests/eq_dynamic.rs`）：(1) 静的な曲線：頭の 0.2 秒でなめらかに立ち上げた定常の正弦（attack 0.1 ms・release 2.5 秒。周波数は標本の格子とずらす：ベル 1 kHz を 1,003 Hz、ローシェルフ 2 kHz を棚の中の 251 Hz、ハイシェルフ 1 kHz を 8,111 Hz で）の後半の出力の利得が、検出の水準（振幅 × 検出のフィルタの応答）を式どおりに書いた曲線（ニー 6 dB）に通した量で設計した段の応答と ±0.1 dB ＋ Δ/2（型 3 × 中心とその外（ベル 1 kHz を 2,003 Hz・ローシェルフ 2 kHz を 4,003 Hz・ハイシェルフ 1 kHz を 503 Hz。検出のフィルタが削る所）× 幅 −12・+9 × 比 1・4・100 × 水準 3（曲線の上・ニーの中・ニーの下端の近く）× レート 44.1・48・96 kHz の 324 組。最大の差 0.0123 dB）。M/S のバンドは M だけ（L = R）・S だけ（L = −R）の入力で同じ式どおりに動き、反対の信号だけの入力では入力とビット一致。自分の信号が小さく（−40 dB）反対の信号が大きい（−6 dB）入力では、動きを外した引数の出力とビット一致（検出は自分の信号だけ）。(2) しきい値より下（ニーの下端に届かない −60〜−30 dBFS の音）では、動きを外した引数の出力とビット一致。(3) 時定数：0 dBFS の正弦（しきい値 −60・比 100）の始まりから、格子ごとの利得が幅の 63% に届く格子が attack の −1〜+2 格子、−80 dBFS に下げてから 37% に戻る格子が release の −1〜+2 格子（48・96 kHz、attack 2〜20 ms・release 100〜500 ms・幅 −12・+9）。急に始まる正弦は検出のフィルタの過渡が定常の振幅を超え、遅い release がそれを保つ。周期が標本の整数倍の正弦（48 kHz の 8 kHz）は、標本のピークが真のピークより最大 1.25 dB 低い。どちらも試験の作りで避けた |
| E58 | 調整の表の操作（M19 段 1。§19.2・§19.10）：7 つの操作（露出・トーン・レベル・カーブ・反転・ポスタリゼーション・しきい値）のゴールデン（`goldens/adjust.*/v1.jsonl`。浮動小数の 4 つはターゲットごと、整数だけの 3 つと恒等の引数は `*`）と適合（例・引数のファズ・`reach_is_sound`・段の推論）。性質：恒等の引数は入力そのもの（タイルを共有）／露出・トーン・レベル（ob ≤ ow）・y の減らないカーブの表は単調（トーンは ChaCha8 の 200 組と ±100、レベルは ChaCha8 の 120 組（γ の両端 0.1・10 と、入力の黒と白の差が許す最小の 0.5/255 ちょうどの組を含む）を 8・16 ビットの表のすべての項目で。チャンネルを先に全体を後に当てることは、順で値が変わる組を手で求めた値と比べる）／カーブは点を通り、区間の値は両端の y の間（ChaCha8 の 400 列）／ポスタリゼーションはちょうど n 種類の値で 0 と M が動かない／しきい値は整数の輝度で分かれる（16 ビットはしきい値の 257 倍）／Indexed8 に当てた値（番号はそのまま）は Rgba8 に広げてから当てた値と同じ色（複数のタイルの Indexed8 の例 `adjust.posterize` の `indexed-across-tiles` で、範囲の描画の継いでからパレットを替える道も通る）／グレーの入力の出力の形式は引数ごとに決めた形式（R・G・B のどれかを変えるレベル・カーブだけ RGB に広げる）で、グレーのまま描いた値も (v, v, v, a) と読んで、RGB に広げてから当てた値と全チャンネルで同じ（Gray8・GrayA8・Gray16・GrayA16 × 12 の引数）／レベルの範囲（入力の黒と白の差 0.5/255 は隣り合う 8 ビットの値 255 組で通り、同じ値・逆は断る）。線形光の部品の切り出しでリサイズのゴールデンは変わらない（`ops::adjust` の単体テスト・`imaging::lut`・`tests/golden.rs`） |
| E59 | 色の調整（M19 段 2。§19.2・§19.10）：5 つの操作（ホワイトバランス・色相彩度明度・自然な彩度・カラーバランス・チャンネルミキサー）のゴールデン（`goldens/adjust.*/v1.jsonl`。恒等でない引数はターゲットごと、恒等の引数（色相彩度明度の調整の 0・ミキサーの色のモードの単位の行（隠れたグレーの行は見ない）・カラーバランスの 9 つが 0（輝度を保つかによらない）・ホワイトバランスと自然な彩度のどちらも 2 つが 0）は `*`）と適合（例・引数のファズ・`reach_is_sound`・段の推論・E32）。性質：ホワイトバランスの倍率は灰色の輝度を保ち（Σ w_c·f_c = 1）、色温度 ±100 で R/B が 2^(±2k_t) 倍、表は `encode(f32(min(dec[c]·f, 1)))` で単調／色相の回転の S は行の和 0・wᵀS = 0、回転と彩度の行列は灰色と輝度を保ち、180° を 2 回で元に戻り、H(50)·H(70) = H(120)、w を Filter Effects の係数にした S は仕様の 9 つの値（丸めの 1.5e-3 まで）、彩度 −100 は輝度の灰色、色相 +120° は赤を緑の側へ回す／CSS Color 4 の HSL → RGB の値（原色・色相 360 = 0・hsl(30 100% 25%)）／自然な彩度は ChaCha8 の 2,000 組で [0, 1] を出ず、輝度からの向きと輝度を保ち、彩度の低い色ほど強く効く。最大・最小のチャンネルだけで求めた F_max はすべてのチャンネルの上限の最小とビット単位で同じ（10 万組）／カラーバランスの重みは範囲に効き、輝度を保つと切る前の輝度が入力と同じ／ミキサーの単位の行は値を変えず、行の入れ替えでチャンネルが入れ替わり、行の範囲の外・欠けた項目・知らない項目を断る／パレットに当てた値は Rgba8 に広げてから当てた値と同じ色／グレーの入力の形式は引数ごと（ホワイトバランス・カラーバランス・色付け・ミキサーの色のモードは RGB に広げ、色相彩度明度の調整・自然な彩度・ミキサーのモノクロはグレーのまま）で、色相彩度明度の調整の行列（f64 では行の和がちょうど 1 にならない）だけは、明度も動かすと、RGB に広げてから当てた値の G・B が四捨五入の境で 1 まで違ってよい（R とアルファ、明度 0 の引数はちょうど同じ）／5 つの操作をエンジンで描いた画素が、式を別の道具で計算した 9 組の値と同じ（チャンネルの対応を見る）（`ops::adjust` の単体テスト） |
| E60 | 効果（M19 段 3。§19.4・§19.10）：4 つの操作（ガウスぼかし・アンシャープマスク・ビネット・ノイズ）のゴールデン（`goldens/filter.*/v1.jsonl`。ノイズの全例と恒等の引数は `*`、ぼかし・アンシャープ・ビネットの非恒等例はターゲットごと）と適合（例・引数のファズ・`reach_is_sound`・段の推論・小数 `Unit::Px` の縮小確認・`work_bytes_are_declared_where_values_are_multiplied`・E32）。性質：`Reach::Neighborhood` の対称拡大・あふれフォールバックおよび上流局所編集（`paint.actions` → ぼかし／アンシャープ）での `Engine::delta`・`render_view` の継ぎはぎ一致（E31 結合）／ぼかしの乗算逆数除算と符号化表の一致、重み和 2^16、`pick`・`base`・中止の事前検証、一様な不透明画像の不変（σ < 2・σ ≥ 2 とも）、偶数 `d` の端での鏡対称、透明画素の色滲みなし、大半径の縦帯部分描画（単一・縦穴あき・L 字・複数列）と全体描画のビット一致／アンシャープマスクの一様不変・アルファ不変・高しきい値不変・`radius = 0.1` の `Engine::plan_level(3)`（< 0.1）での安全な計画と描画／ビネットの短絡パス（`s_lo`・`s_hi`・`e == 0` コピー）と素朴式の全組合せビット一致（`feather = 17`・`33` 等の非 2 冪を含む）／ノイズの行先頭からの順次読みと画素ごと `rng_at` のビット一致（タイル境またぎ含む）、標準偏差 `0.25·amount/100·M` との一致、極小 `amount > 0`（サブノーマル含む `preview_params` の非恒等維持）でも推論どおり形式を広げること、プレビュー段 1・2 での標準偏差一致（`preview_noise_matches_stddev`）／`Tables::encode` 高速化表が全しきい値 ±1 ULP・特殊値・100 万点で `encode` とビット一致／`mem_smoke` の大半径ぼかし（常時ケースおよび 24MP・σ=250 の Rgb8・Rgba8 ケース）が見積もり × 1.25 ＋ 4 MiB 以内（`ops::filter`・`imaging::linear`・`render::region` の単体テスト、`tests/{region,delta,preview,golden}.rs`、`kura-devtools` の `mem_smoke`） |
| E61 | 任意の角度の回転（M19 段 4。§19.5・§19.10）：`image.rotate` v1 のゴールデン（`goldens/image.rotate/v1.jsonl` 11 行。90° 倍数 5 例は `*`、任意角 6 例［鈍角 `-125°` 含む］はターゲットごと）と適合（例・引数のファズ・`reach_is_sound`・`region_equals_full_crop`・`work_bytes_are_declared_where_values_are_multiplied`・`ParamSpec.hidden` と `ParamKind::Size => Origin::Source` の適合・段の推論・E32）。性質：`lanczos3` 加法定理＋`f > 0.5` 折り返しの重みが素朴 `sinc(d)·sinc(d/3)` と一致し、`u ∈ [-2^-53, 0)`・`g ≤ 1e-15` で `NaN` を起こさず左右ビット対称／出力大きさの `±θ`・`180° − θ` 対称性（`atan2(3, 4)` 度・`3×1` 含む）・`1×1`・ゼロ入力防御・90° 倍数の整数式／`0°`（`size: None`）がタイル共有恒等／`size: None` の `±90° expand` と全 `canvas` の `±180°` が `image.rotate90` と画素・形式・メタデータ（`SpaceMap::Affine`）ともビット一致／高速内部パスと境界安全パスの全形式（`Gray8`・`GrayA16` の `ch == 2` パス含む）・全モードビット一致、一様画像の不変、透明領域の色滲みなし／極端アスペクト比 `expand` の `Limits` 事前拒否・`Dim::AtMost` 入力の `crop` 非単調性に対する保守推論・小入力＋大 `size` での安全確保／`Reach::Rotate` の逆写し・前写し（全 6×6 タップ被覆、`crop` 端接触時の保守出力全体フォールバック）と上流 `paint.actions` からの `Engine::delta`・`render_view` 継ぎはぎ一致（E31 結合）／`preview_params` の 0°・±180°・±90° keep/expand での `size: None` 保持と `AtMost` 対応、E32 プレビュー近似精度（`preview_approximates`・`preview_rotate_approximates`）／`mem_smoke` の回転ケース（常時＋24MP `crop`/`expand` `lanczos3`）が見積もり × 1.25 ＋ 4 MiB 以内／フロントエンドで `size` が非表示で `size` の検証指摘がノードの `role="alert"` として表示されること（`ops::image::rotate`・`render::region` の単体テスト、`tests/{conformance,param_origin,region,delta,preview,random_docs,e4,golden}.rs`、`kura-devtools` の `mem_smoke`、`opsCatalog.test.ts`・`OpsPanel.test.tsx`） |
| E62 | ヒストグラムと自動補正（M19 段 5。§11.3・§12.7・§19.3・§19.10）：`image.histogram` v1 の解析ゴールデン（`goldens-analysis/image.histogram/v1.jsonl` 6 行すべて `*`）と `adjust.auto_levels` v1（`goldens/adjust.auto_levels/v1.jsonl` 5 行、ターゲットごと）・`adjust.auto_white_balance` v1（`goldens/adjust.auto_white_balance/v1.jsonl` 6 行、`amount == 0` は `*`、他はターゲットごと）のゴールデン・適合（`analysis_conformance`・`analysis_ops` の E26 対の表／`FAKES`／`EMPTY_PLAN`／`DIRECT_NG`・`current_ops_declare_the_current_analyses`・`math::log2` 凍結ビット）。性質：`image.histogram` が全 9 形式で 16 ビット元 `a == 0` 除外＋`luma(down16(..))`・グレー R=G=B=Y・Indexed8 パレット畳み（未使用パレット除外で Rgba8 展開と一致）・`count_partial` の未完タイル拒否を満たす／自動レベルの `u128` 計算・`count == 0`／`b_hi <= b_lo` 恒等・`perChannel` と `master`・`adjust.levels` とのビット一致／自動 WB のクランプ前 `t_T` による `t_U` 算出・線形平均均衡・`adjust.white_balance` とのビット一致・グレー入力のグレー維持と `amount == 0` 恒等・Indexed8 パレット一致／案 1 `Preview::ScaledFullAnalysis` の全トポロジ（先頭自動・無効ノード挟み・連続自動・`paint`→自動・グレー→自動 WB・タイトキャッシュ追い出し後の高速パスと `SEAM_NODE` ヒット＋解析ミス・`estimate` 高速パス非過大計上・`verify_hits: true`・`LevelFallback::Analysis` 温存・E32 近似精度）／エディタ `Step::AutoAdjust`（プール外 `admit_preview`・`render_area`・`adjust.levels` の RGB リセット・1 手確定と 1 手 Undo・`edit_step` 経由）と `edit_histogram`（長辺 ≥ 512 px 最粗段・`SEAM_NODE` `cache.last` 保護・キャンセル中断と古い `rev` 破棄）／フロント［自動］ボタンの 1 枚画像限定表示・送信・`histogramEdit` ストア動作（`analysis::image::histogram`・`ops::adjust::{auto_levels,auto_white_balance}` の単体テスト、`tests/{analysis_conformance,analysis_golden,analysis_ops,golden,preview}.rs`、`kura-core` `edit::editor::tests`、`ImageParts.test.tsx`・`editorStore.test.ts`） |
| E63 | 疎なゼロタイル・`image.blank` v1・任意入力ポート・`layer.blend` v1（M20 段 1。§20.1・§20.10）：`image.blank` v1（`goldens/image.blank/v1.jsonl` 5 行すべて `*`）・`layer.blend` v1（`goldens/layer.blend/v1.jsonl` 6 行すべて `*`）のゴールデン・適合（0〜N 入力へ一般化した `conformance`・`region`・`preview`・`cache`・`budget`・`e4`・`analysis_ops`・`fuzz_smoke`、`optional_ports_are_only_trailing`）。性質：24MP の透明 `image.blank` が全タイル `Tile::Zero` で `NodeCache` 計上 0 B・CoW 実体化と `compact_tile`/`update_tiles` 再圧縮・Straight Alpha `α = 0, RGB != 0` の `Tile::Data` 保持・`holes` 境界での `is_zero_tile` 記録と `shares_tile`/`delta::refine` 非誤認・`RasterBuilder` と `from_rows` のダイジェスト一致／`image.blank` の `Indexed8`・0 サイズ・上限・無効色・`enabled = false`（`compile`・`EditSession`）拒否と `Plan::space_chain`/`time_chain` の 0 入力境界安全／`PortSpec.optional` の末尾連続登録検証と `layer.blend` の入力数・`Gray8`/`Gray16` マスク形式検査／`layer.blend` の出力形式昇格表（不透明 `base` 維持）・独立 `u128` 参照式との全形式・オフセット・マスクでのビット完全一致・不透明黒 `Tile::Zero`（`Rgb8`/`Indexed8`）の非短絡・任意オフセット（最大 4 タイル重なり）と `opacity == 0`・ゼロマスクでの `base` タイル `Arc` ゼロコピー共有短絡・メタデータ引き継ぎ／`top`・`mask` 枝を持つ `layer.blend(enabled = false)` の `render`・`render_cached`・`render_area`（未使用枝 3 ノードスキップ）・`estimate` パススルー／`NodeCache` 0 バイト不変条件（`capacity == 0` 非保存・`set_capacity(0)` 全追い出し・`MAX_ENTRIES` 上限・`unregister_external` の `Arc::ptr_eq` 優先識別）／フロント `addableOps` の単一必須入力ガード（`value::raster`・`render::cache` 単体テスト、`tests/m20_stage1.rs`、`opsCatalog.test.ts`・`Editor.test.tsx`） |
| E64 | 入力ごとの `Reach`・`render_area`・`delta` の多入力対応（M20 段 2。§20.2・§20.10）：`Reach::Empty`・`Op::reach_for`（`layer.blend` の `port 0 → Same`、`port 1 → opacity == 0` で `Empty`・確定サイズで `Affine(translate(ox, oy))`［確定 `mask` 時は `out_size = min(base, mask)`］・`AtMost` で `Global`、`port 2 → opacity == 0` で `Empty`・確定サイズで `Affine(translate(0, 0))`・`AtMost` で `Same`）・`layer.blend` の `effect` / `param_change`（`active_area` による配置矩形交差絞り・`offset` 移動時の旧矩形 ∪ 新矩形）。性質：全入力ポート `0..inputs.len()` の `reach_is_sound`（ポート別依存外破壊＋全ポート同時穴あき `apply_region` 非読み出し）、`top`/`mask` 非交差領域および `opacity == 0` での上流ぼかし 0 タイル化・部分タイル交差での上流部分描画、ダイヤモンド共有・多段レイヤー・一部 `Global`/`AtMost` 枝での `render_area` / `render_view` 完全一致（`fallbacks == 0`・`rebased == 0`）、`top`/`mask`/`base` 局所編集・`opacity`/`offset`/`enabled`/形式変化/`Indexed8` パレット変更/複合手の `Engine::delta` 健全性と締まり具合（遠方タイル再利用）、ランダム枝分かれ DAG（`testing::region::random_dag`・`random_dag_edit`）での E18/E31 検証（`render::region` 単体テスト、`tests/region.rs`、`tests/delta.rs`、`tests/m20_stage2.rs`） |
| E65 | `plan_level` の枝分かれ DAG 対応（M20 段 3。§12.7・§20.3・§20.10）：`LevelFallback::NotLinear` 撤廃、ユーザーノード予約上限 `MAX_USER_NODE_ID = u32::MAX - 0x10000` による合成継ぎ目非衝突保護（`doc::load`・`check_structure`・`push_linear`・`compose_at`・`Edit::AddNode` で予約帯拒否、上限ちょうど `MAX_USER_NODE_ID - 1` は無衝突通過）、2 パス `full_set` と境界ポートごとの共有 `Downscale`（`LevelPlan::seams`・`Plan::seam_node_ids`）、枝別 `Indexed8` 処理、`SeamLastGuard` 複数継ぎ目保護（`NodeCache::seam_last_ids` ∪ `plan.seam_node_ids()`）と `compile_port_plan` 到達可能入力射影（`Plan::input_ids`・`plan_inputs`）。性質：多段背骨＋`image.blank` 疎枝＋複数入力＋`offset` `layer.blend`＋任意 `mask`＋`gaussian_blur`＋`image.rotate` の段 1〜3 決定性（1/3/16 スレッド）・近似誤差・段 0＝`render` 一致・保存／スポイト／ダイジェスト拒否、0 入力 `image.blank` 単独文書の継ぎ目 0 個計画、ダイヤモンド `blend(base, auto_levels(base), mask)`（`Input(0)`・`exposure` とも）で共有 `Downscale` 高々 1 個・引数ドラッグ時再解析 0／再縮小 0、複数継ぎ目文書で上の枝追記時に背骨継ぎ目がキャッシュ当たり・上の枝のみ差分再縮小（`verify_hits: true`）、2000×1500 `Rgb8` 背骨＋`Indexed8` スタンプ枝（直接および `palette.replace` 経由）の段 2 維持と最終出力 `Indexed8` の `LevelFallback::Indexed` 維持、ランダム DAG 60 件（180 描画）での `check_levels`・1/16 スレッド一致、`kura-core` での 2 継ぎ目 `histogram`／`compare_view`（`unpin_after` 含む）保護および複数入力 `compile_port_plan` 動作（`tests/m20_stage3.rs`、`tests/preview.rs`、`kura-core` `edit::editor::tests`） |
| E66 | キャッシュ戦略・DFS トポロジ順の見積もり・取り置き見直し（M20 段 4。§20.4・§20.10）：`NodeCache` の合流先非編集側入力ピン保持（`focus` から出力へ至る経路上にある有効な多入力合流ノードのうち、`focus` 順方向到達集合 `affected` に含まれない入力ポートを最短ホップ順・ポート番号順で優先ピン。段 0 はキャッシュ上限の 50%、段 1〜3 は上限の 75% の安全弁を `pin_before`・`unpin_after` 双方で適用）、`compile`・`compile_snapshot`・`plan_level` での決定的反復後行 DFS トポロジ順正規化（`dfs_order`）、疎な全ゼロ `image.blank` の `Op::output_bytes == 0` 見積もり。性質：10・20 レイヤー DAG の最上段 `focus` 連続編集で下層再計算 0 回（段 2 `render_cached`・段 0 `render_view`）、段 0 小容量キャッシュで直近背骨優先ピンと 50% 安全弁による `admit_cached` 非破綻、ダイヤモンド `blend(exp, auto_levels(exp), mask)` での `affected` 判定正確性（`focus=exp` で `auto_levels` を誤ピンせず `mask` のみピン）、幅優先 24MP 10・20 レイヤーの `estimate.peak` が DFS 順と完全一致かつ $O(1)$ 不変・5,000 ノード線形鎖の非再帰安全性、24MP 10/20 レイヤー `mem_smoke` と `default_reserved`（1 GiB 維持）の実測検証（`tests/m20_stage4.rs`、`tests/budget.rs`、`kura-devtools` `mem_smoke`） |
| E67 | `EditSession` の DAG 枝操作（M20 段 5。§12.12・§20.5・§20.10）：既存線形 3 手（`AddNode`・`RemoveNode`・`MoveNode`）の背骨互換維持（枝を持つ `layer.blend` の枝ごと DFS 移動・ダイヤモンド分岐点の削除／循環移動拒否）と最小 DAG 構造手 5 種（`InsertSubgraph`［`SubgraphPort`・`SubgraphNode`・`SubgraphSplice::{Output, NodeInput, ReplaceConsumers}`］・`RemoveSubgraph`・`RewireNode`・`AddInput`［`reuse_existing`・`Committed.created_input`・`Snapshot::find_input`］・`RemoveUnusedInputs`）。性質：レイヤー枝追加・枝上 `AppendItems`/`SetParam`・背骨 3 手・マスク任意ポート着脱・レイヤー順入れ替え・M21 マスク付き調整ダイヤモンドの 1 手挿入／1 手 Undo・`RemoveSubgraph` による共有背骨／共有枝／無関係ノード保護とプライベート上流枝一括回収・`AddInput`/`RemoveUnusedInputs`（`Primary` 絶対保護）と Undo/Redo 復元・不正手（閉路・枝ノード背骨操作・0 入力根・型不一致 `preview_if`・`MAX_USER_NODE_ID`/`max_nodes` 超過）での無汚染拒否・枝上巨大 `paint.actions` の `Snapshot::shares_node`（`Arc<SNode>`）および `Plan::shares_node`（`Arc<PlannedNode>`）共有維持、全 15 手ランダム編集列での E33 素朴参照モデル完全一致と E4 エディタ／一括経路（計画・ダイジェスト・警告・PNG バイト列）完全一致（`tests/m20_stage5.rs`、`tests/session.rs`、`tests/e4.rs`） |
| E68 | 色の管理（M20 段 6。§5.2・§20.6・§20.10）：文書スキーマ `3 → 4` 移行（`working_color_space: None` 無変換・E34 `doc_parts` 凍結ハッシュ不変）、`imaging::color` の Matrix+TRC（`curv` `n=0/1/2..=65536`・`para` 0..=4・厳密 D50 白点正規化・二重色順応なし・`crate::math::pow` のみ）による 4 標準色空間（sRGB・Display P3・Adobe RGB・ProPhoto）および macOS 実機 ColorSync プロファイル間の白点・無彩色グレー軸保存・色域外 `[0, 1]` クランプ・アルファ保持・1/16 スレッド決定性、異色空間の複数入力（Adobe RGB＋sRGB＋ProPhoto）の `WorkingColorSpace::DisplayP3` 境界変換＋`layer.blend`＋線形光調整での警告なし＆全経路（`render`・`render_cached`・`render_area`・`spoit`・`plan_level`）一致、CLUT・CMYK・破損・特異行列・非 D50 和・不正 TRC の無変換フォールバック＋`ColorSpaceAssumed` 警告 1 回、`Gray*`・`Indexed8`・`Frames` 対応、`working_color_space` 切替時の `NodeCache` 非誤ヒット・`Engine::delta == Area::All`・`Edit::SetWorkingColorSpace` Undo/Redo、`color.convert` v1（ゴールデン・範囲描画・縮小段）と `kura-core` 新規オープン既定色空間選定、`fuzz_icc` 破損耐性（`tests/m20_stage6.rs`、`imaging::color::tests`、`kura-core` `display_p3_view_info_and_png_tile_icc`、`goldens/color.convert/v1.jsonl`） |
| E69 | マスクノード前半 4 種と `Reach::Empty` 最適化（M21 段 1。§21.1・§21.2・§21.9）：`Fingerprint::of_shape`（`kura-fp-shape-v1`）と `is_shape_only_empty_port`（`node.enabled` かつ `!node.lifted` かつ `Dim::Exact` かつ `port > 0` または `MetaAccess::Write` かつ `reach_for(port) == Reach::Empty`）、`draw_miss` の `holes_read` キャッシュ汚染防止、`plan_level` の `Dim::Exact` `full_set` 閉包除外＋パス 2 `SeamBuilder` 共有 0 入力 `image.blank` ダミーキャリアと孤立ノード剪定、`FixedRect`・`FixedPointList`（zigzag LEB128＋base64url 正規形・上限文字数前検査）・`ChunkedList<T>`・`ParamKind::{FixedRect, FixedPath, MaskStrokes}`（E53）・`Raster::share_tile`、`mask.shape` v1（`empty`/`rect`/`ellipse`/`path`、`1/512 px` 256 ビット整数楕円 AA、`i128` `div_round_half_even` パス交点、非 AA 画素中心点包含、`path` の `Op::work_bytes` と `try_reserve_exact`・`u32` 添字化）・`mask.paint` v1（`Gray8`/`Gray16` 専用、`MetaAccess::Map`、`paint::stroke`・`AppendItems`・`apply_appended` E21 共有、並列減算ゼロタイル非実体化）・`mask.combine` v1（`add`/`subtract`/`intersect`・8+16→`Gray16`・`Tile::Zero`/`Share`/`ShareTile` 短絡）・`mask.refine` v1（正 8 角形 4 パス単一窓クランプ VHGW［全半径 $r=1..=100$・穴なし］→ `blur_core` `BlurSpace::Encoded`［併用 `apply_region` ハロー重複排除＋`blur_support` 部分矩形計算］→ `invert`）。ゴールデン 4 種（計 15 行）・素朴参照一致・4 タイル幅ハロー穴回帰・偽 `Reach::Empty` 非汚染回帰・24MP `mem_smoke`（`tests/m21_stage1.rs`、`ops/mask/*`・`paint/points.rs` 単体テスト、`kura-devtools` `mem_smoke`、`opsCatalog.test.ts`） |
| E70 | マスクノード後半 4 種と `Downscale` ゼロタイル短絡（M21 段 2。§21.3・§21.9）：`mask.wand` v1（`paint::fill::fill_mask`・`fill_work` 共有、全 9 形式、`Indexed8` `tolerance == 0` 強制・非ゼロ `BadParams` 拒否、`contiguous: true` は `Preview::FullOnly`・`false` は `Preview::Scaled`［等倍画像内のみクランプ・画像外座標維持］、画像外 `Tile::Zero`・ヒープ 0 B）、`imaging::resample::smooth` ゼロタイル短絡（フィルタサポート窓全 `Tile::Zero` タイルのみ O(1) で `Tile::Zero` 化、`Indexed8` 非ゼロパレット 0 非誤短絡、`Box`/`Bilinear`/`Lanczos3`・タイル境界ハローで短絡なし実装と 1 ビット完全一致）、`mask.color_range` v1（全引数 `Origin::Free`・`color` 3 要素 RGB8・透明除外・16bit `× 257`・整数ユークリッド距離＋線形フェザー単調性・範囲描画）、`mask.fill` v1（`over` の `layer.blend` v1 完全一致、`replace` 乗算済み重み補間［透明下地黒フリンジゼロ］、恒等時形式維持・形式昇格規則・マスク外 `base` タイル O(1) 共有・不透明黒 `Tile::Zero` 非誤短絡・形式変化時 `delta == Area::All`）、`mask.erase` v1（不透明形式の自動アルファ昇格・恒等時形式維持・新規完全消去 `[0,0,0,0]` ゼロタイル再圧縮・既存透明 RGB 保持）。ゴールデン 4 種（計 16 行、すべて `*`）、マスク付き調整ダイヤモンド（`mask.wand`/`mask.color_range` → `mask.refine` → `layer.blend`・`mask.fill`・`mask.erase`）の E18/E31/E32（1/3/16 スレッド決定性）/E4 結合・`random_dag` 拡張（`tests/m21_stage2.rs`、`imaging::resample::tests`、`tests/{region,preview}.rs`、`opsCatalog.test.ts`） |
| E71 | 背骨単位 `BackboneUnit`・レシピ・一括の DAG マスク対応（M21 段 3。§4.3・§21.4・§21.9）：`doc.rs` 共通の `BackboneUnit`（合流代表 `layer.blend`・`mask.fill`・`mask.erase` のプライベート枝と全 `entry_ports` 抽出、非単位の共有枝・古い背骨境界跨ぎ・複数出力・孤立参照を `BadGraph` で無汚染拒否）による `Edit::{AddNode, RemoveNode, MoveNode}`・`doc::compose_at`（背骨境界 `0..=backbone.len()` への DAG レシピ途中挿入・DFS 整列、`doc::compose` は非背骨根の末尾継ぎ足しと E49 結合則を維持）・`doc::backbone_prefix` の一般化、`Recipe::from_doc` の未到達孤立ノード（0 入力 `image.blank`・外された合流枝）および未使用非主入力の自動剪定（到達可能な 0 入力欠落は `BadGraph`、剪定先結び付けは `BadParams`）、`recipe/bind.rs`（`Engine::instantiate`・`Engine::instantiate_at`・上流到達抽出 `prefix_for`）のシフト後 `NodeId` 結び付け解決、`kura-core` `Step::ApplyPreset` のマスク文書途中挿入対応。E33 素朴参照モデル拡張（`m21_backbone_unit_random_sequences_match_model`）・E4 `BackboneUnit` ランダム編集列一致・B19（異サイズ・5 形式でのマスク調整／`mask.fill`／`mask.erase` 一括とエディタ保存の E4 バイト一致・`.kurarecipe` 往復・1 vs 4 スレッド決定性）・C7（`precheck` 形式拡張 2 倍／3 倍・JPEG `Loss::Alpha`・`mask.wand`/`mask.refine`/`mask.shape(path)` `work_bytes` 狭予算 `TooLarge`・`Audio`/`Frames` `NotApplicable` 一致）（`tests/m21_stage3.rs`、`tests/{session,e4,m20_stage5}.rs`、`doc::tests`、`kura-core` `edit::{batch_tests,editor::tests}`） |
| E72 | `layer.blend` v2（全 20 モード・`over`/`atop`/`mix`）とスキーマ 5 非描画 `NodeMeta`（M22 段 1。§22.1・§22.2・§22.8）：`layer.blend` v2 ゴールデン（`goldens/layer.blend/v2.jsonl`、整数 15 種は `*`・`softLight` と HSL 4 種はターゲットごと）・`Op::migrate(1)` による `goldens/layer.blend/v1.jsonl`（6 行）1 ビット完全一致＆v1 での v2 専用引数拒否（`UnknownVersion`）・`imaging/blend.rs`（`aseprite-kura-dec/1`）非干渉。性質：全 20 モード × 8/16 ビット × 全画素形式での W3C/PDF 1.7 独立参照式との一致、`0/0`・半透明・グレー・オフセット・マスク・`ClipColor` 上下端（`NaN`/`±Inf` 0 件）境界、`composite = "atop"`（$\alpha_o = \alpha_b$・$\alpha_b = 0$ の `[0,0,0,0]` と `base` ゼロタイル短絡）、`composite = "mix"`（`mode == "normal"` かつ `offset == (0,0)` 限定、`active_area = base ∩ mask`、`top` ゼロタイル非素通し短絡、$t_p = 1$ の `Tile::Zero` 維持と端タイル実矩形一致限定 `ShareTile`、$0 < t_p < 1$ の $\alpha$ 減衰、不透明維持は両方不透明かつ確定 `w_top >= w_base && h_top >= h_base` のみで他はアルファ昇格）、全モードでの E18/E31/E32（1/3/16 スレッド一致）。スキーマ `4 → 5` 移行・`Node.meta: Option<NodeMeta>` の空正規化と E34 既存 `doc_parts` ダイジェスト不変、長さ上限・制御文字拒否（`BadGraph`）、`Edit::SetNodeMeta` の `Engine::delta == Area::Empty`（再描画 0 タイル・キャッシュ当たり 100%）・Undo/Redo、`Edit::SetMultiParams` の原子性・プレビュー／マージ／1 手 Undo・エラー時無汚染（`tests/m22_stage1.rs`、`ops/layer/blend.rs`・`session/` 単体テスト） |
| E73 | レイヤー文書構造・`ChainTarget` 鎖編集・描画ルーティング・結合／平坦化・レイヤーサムネイル（M22 段 2。§22.3・§22.8）：画素・画像（`InputRole::Fixed`）・調整・分離グループ・通過グループ・クリッピング（基底をキャンバス寸法の疎 `image.blank` 上へ `offset` 配置してキャンバス座標で `composite = "atop"` 合成する座標不変条件）の構築・認識・表示 ON/OFF・不透明度・モード切替・マスク着脱・グループ化／解除。性質：`ChainTarget` による親背骨／グループ内子鎖／クリッピング鎖での追加・削除・複製・並べ替え・階層跨ぎ移動の 1 手 Undo と E33 素朴参照一致、画素レイヤー選択時の `paint.actions` 逆写像追記および `image.resize` 拡大縮小後の下流キャンバス座標 `paint.actions` 追記、軸平行拡大縮小（`image.resize`＋`offset` 1 手更新）と通過グループ移動の一括 `offset` 平行移動、下のレイヤーと結合／選択結合／画像を統合の決定的可逆 PNG（`png-kura-enc/1`・作業色空間・8/16 ビット保持）`InputRole::Fixed` 置換とセッション内 1 手 Undo・破棄／Undo 後一時ブロブ解放による `unreferenced == 0` 厳守・保存時 `item_version_inputs` 保護、レイヤーサムネイル `kura://`（32 MiB 予算・lock-free・`relieve` 優先解放）、E18/E31/E32/E4 結合（`tests/m22_stage2.rs`、`kura-core` `edit::editor::layer_tests`） |
| E74 | PSD・Aseprite のレイヤー展開読み込みと複数 `Primary` スロット・1 パス一括口（M22 段 3。§22.4・§22.8）：`DecodeOptions::layer`（既定 `{}` 時の正規 JSON・`options_digest`・既存平坦デコード 1 ビット不変）、`Decoder::{shapes_batch, decode_batch}` 1 パス一括読みと個別 `decode` の 1 ビット完全一致、`EstimateSpec` 同一ファイル `file_len` 重複排除（100 レイヤー PSD で 1 回分計上）、複数 `InputRole::Primary` スロット対応（`save::check_doc`・`revert`・`versions::check_invariants`・削除レイヤースロット剪定・`RemoveUnusedInputs`・`Recipe::from_doc`）。`PsdCodec` の Raw(0)/RLE(1)/ZIP(2)/ZIP+予測(3)・8/16 ビット `Lr16`・外接矩形 `offset`・ユーザーマスク `-2`・`luni` UTF-16BE 日本語名・`lsct`/`lsdk` 分離／通過グループ・クリッピング・ICC `1039`・未対応要素検出通知と「合成済み 1 枚画像として開き直す」・初回展開 `dirty = false`、1 コマ Aseprite のレイヤー／グループ展開と 2 コマ以上 `Frames` 維持、E29 作り直し照合・GC・保存・版戻し・異常 PSD ファズ耐性（`tests/m22_stage3.rs`、`codec/{psd,psd_layers,aseprite}.rs` 単体テスト、`kura-core` `edit::editor::layer_io_tests`） |
| E75 | レイヤー付き PSD 書き出し `psd-kura-enc/1` と往復・焼き込み・IPC（M22 段 4。§22.5・§22.8）：`psd-kura-enc/1` の 8 ビット直接／16 ビット `Lr16`・非ゼロ外接矩形トリム＋PackBits RLE・全 20 合成モード＋通過 `pass`・不透明度・表示フラグ・クリッピング・ユーザーマスク `-2`・`luni` UTF-16BE 日本語名・逆順 `lsct` グループ・作業色空間 ICC `1039`・DPI `1005`・`1057`（`hasRealMergedData = 1`）・EXIF `1058`・末尾合成済み平坦化画像（アルファあり時白マット＋`layer_count < 0`）。性質：出力 PSD を `psd-kura-dec/1` で読み戻したときのレイヤー階層・名前・モード・不透明度・可視・クリッピング・マスク・個別レイヤー画素および読み戻したレイヤー文書を Kura で再合成した出力の 1 ビット完全一致往復、末尾の白マット付き合成済み画像（Image Data）の不透明画素（$a = M$）・完全透明（`[0, 0, 0, 0]`）での 1 ビット一致および半透明画素（$0 < a < M$）での白マット量子化誤差内（白背景合成 RGB で $\le 1\text{ LSB}$）、調整レイヤー／フィルタ効果の適用後画素レイヤー焼き込み（ADR-249 (7) 案 E1：再合成出力と完全一致）、`psd-kura-enc/1` 決定性（時刻・非決定バイトなし、R2 一致）、24MP 多レイヤー PSD 書き出し `mem_smoke`、エディタ IPC（非同期書き出し＋`edit_cancel_export_psd` 中止対応）およびライブラリ書き出しジョブ（進捗・一時停止・中止対応）（`tests/m22_stage4.rs`、`codec/psd_write.rs` 単体テスト、`kura-core` `edit::export_psd_tests`） |
| E76 | `paint.actions` v2 基盤・柔らかい筆／柔らかい消しゴム・共有テストベクタ（M23 段 1。§23.1・§23.2・§23.8）：`Op::migrate(1)` による `goldens/paint.actions/v1.jsonl`（8 行）1 ビット完全互換と v1 での v2 専用型／フィールド拒否（`UnknownVersion`）、`Op::numeric_for(p)` の純整数動作 `Numeric::Exact`（`*`）判定と `goldens/paint.actions/v2.jsonl` 新設。性質：`SoftBrush`（円／四角・太さ `1..=512`・硬さ `0..=100`・間隔 `1..=500`）の純整数ダブ配置（`u128::isqrt`・`div_round_half_even`）・最小 `step = 64`・純整数 3 次 smoothstep・疎 `u16` 累積マスク `acc` による流量ビルドアップ＋不透明度 1 回合成、`layer.blend` v2 共有の整数 15 合成モード＋柔らかい消しゴム（透明化画素 `[0,0,0,0]` 正規化＆`compact_tile` ゼロタイル再圧縮、不透明形式・`Indexed8` 拒否）、ダブ単価下限 `max((size+2)^2, 64)` と 4,096 ダブごと `mon.canceled()` の CPU DoS 防止、Rust ⇔ TS `src/lib/paint.ts` 共有テストベクタ（`fixed-points-{valid,invalid}`・`soft-dabs`・`soft-strokes`）の 1 ビット完全一致、E18/E21/E25/E31/E32（`tests/m23_stage1.rs`、`tests/paint_vectors.rs`、`src/lib/paint.test.ts`） |
| E77 | グラデーションの道具（線形・円形・角度＋64×64 ブルーノイズ RPDF ディザ）（M23 段 2。§23.3・§23.8）：`math::atan2`・`math::atan2_approx` 追加、`PaintAction::Gradient` の線形・円形・角度の位置算出、`upper_bound` 多点ストップ（2〜32 点・3 点以上同位置ストップ含む）および端クランプ・16 ビット乗算済み補間・$a_{16} = 0 \implies [0,0,0,0]$ 正規化、凍結 64×64 Void-and-Cluster ブルーノイズ 1 回引き無偏 RPDF ディザ（RGB 輝度相関・アルファ非ディザ・純黒／純白／全 8 ビットフラット色斑点 0%・中間値 50.0% 無偏・マッハバンド抑制）、整数 15 合成モード・`par_blocks` タイル並列、`Op::numeric_for(p)` の `Angular` のみ `Numeric::Float`・線形／円形 `Numeric::Exact`（`*`）判定、E18/E21（`apply == apply_appended`）/E25/E31/E32・1/3/16 スレッド決定性・全 9 画素形式（`Indexed8` 拒否）・`v2.jsonl` 追記（`tests/m23_stage2.rs`、`paint/gradient.rs` 単体テスト） |
| E78 | 下の画素を読む修正 6 種と `EditSession::preview_continue_if`（M23 段 3。§23.4・§23.5・§23.8）：指先（状態なし位置間ピックアップ・`prev_dab` 引き継ぎ・0 ダブチャンク引き継ぎ）・コピースタンプ（逐次 `flow` ビルドアップ・ソース外無描画）・修復（動的深さ V-cycle `f64` 四則のみ・1ch 直列再利用 `work_bytes = bbox_area * 64`・外接面積上限 `1024²` 超 `TooLarge` 事前拒否・スポット 8 方位非重複透明除外探索＋Laplace フォールバック・透明隣接 Neumann 境界＋孤立島 $g$ 直接コピー・アルファ保持・非ストリーミング）・覆い焼き／焼き込み（3 帯域純整数）・スポンジ（`i64` ゼロ方向切り捨て・`Gray*` 拒否）・ぼかし／シャープ（書込前スナップショット 5×5 分離ガウス）の 6 種独立検証。`carry_rem`/`skip_first`/`prev_dab` 厳密 `check()` とチャンク分割 ⇔ 単一ストロークの E21 1 ビット完全一致、`Reach::Global` / `param_change` 末尾非局所保守拡大、`EditSession::preview_continue_if`（`created`/`created_input` 引き継ぎ・`merge = None` 固定・`same_content` 仮値消去・エラー無汚染）と E33 ランダム編集列参照モデル一致・E4/E31/E32・`v2.jsonl` 追記（`tests/m23_stage3.rs`、`tests/session.rs`） |
| E79 | コア／IPC ストリーミング描画・背景 `root_paint_node`＆`LayerKind::Image` 非破壊描画・PSD 連携（M23 段 4。§23.5・§23.6・§23.8）：`Step::PaintStream` 連続チャンク追記 → `Esc`/割り込み `cancel_preview()` 0 汚染取消 → `pointerup` `commit_preview(CommitMode::Step)` 1 手 Undo（0 ms 確定）。`ParsedTree.root_paint_node`（`is_exclusive` 不課・`root_input` 真の根維持・初回 `Root.items[0].entry_ports` 全体繋ぎ替え・上層調整レイヤー／通過グループあり時の複数参照耐性）および平坦文書 vs レイヤー文書背景の描画経路分離、`LayerKind::Image` の `paint_node` 非破壊追記と描画後再リサイズ（下流新規 `image.resize` 挿入）、`shift_paint_actions` の絶対座標のみ逆写像・相対ベクトル `delta` 非シフト厳守、`export_psd` での背景 1 枚書き出し＋`psd-kura-dec/1` 往復一致、`unreferenced == 0`、`MemoryBudget` 狭予算 `Limit` 安全拒否（`kura-core` `edit::editor::paint_retouch_tests`） |
| E80 | NFR-12 拡張実測・24MP `mem_smoke`・構造化ファズ `m23_args`（M23 段 7。§23.7・§23.8）：`kura-devtools bench edit`（`bench_edit/editor.rs`）での M23 追加 6 ケース（`soft-stroke-4096-32px` ≤ 15ms・`soft-stroke-24mp-64px` ≤ 25ms・`gradient-4096` ≤ 25ms・`retouch-chunk-4096-32px` ≤ 25ms・`retouch-chunk-24mp-64px` ≤ 25ms・`heal-spot-24mp-64px` ≤ 40ms、3 スレッド静穏回 p95）全達成と NFR-16（1/3/16 スレッド＋一括一致）、24MP 柔らかい筆および修復ブラシの `mem_smoke`（4 GiB 予算内・見積もり × 1.25 ＋ 4 MiB 以内・狭予算 128 MiB `Limit` 安全拒否）、新設構造化ファズ `m23_args` および v2 種拡充後の `document`/`doc_parts`/`recipe` での長時間リリースファズ異常 0 件・`fuzz/` nightly コンパイル確認（`crates/kura-devtools/src/{bench_edit/editor.rs,mem_smoke.rs}`、`crates/kura-engine/src/testing/m23_args.rs`、`fuzz/fuzz_targets/m23_args.rs`） |
| E81 | 自由変形 `image.transform` v1 と遠近の補正 `image.perspective` v1（M24 段 1。§24.1・§24.2・§24.8）：共有ホモグラフィ・線形光畳み込み核（`imaging/warp.rs`、既存 `image.rotate` ゴールデン 1 ビット不変）、`image.transform`（正規化 4 隅・凸性／3 点共線／自己交差事前拒否・重心符号正規化 $w_c > 0$ 後の消失線裏側 $w \le 10^{-6} \cdot w_c$［未正規化同値形 $w \cdot w_c \le 10^{-6} \cdot w_c^2$］安全除外・`expand`/`keep`・`outside: transparent / clamp / mask`［`mask` は `Gray8`/`Gray16` 限定・線形カバレッジ補間、`clamp` の消失線裏側は `[0,..,0]` 凍結］・`previewBounds: Option<IRect>` 段 2 整合・`Reach::Transform` `fallbacks == 0`・`SpaceMap::Reset`＋`MetadataDropped`）、`image.perspective`（`sliders` 垂直／水平／縦横比＋最大内接矩形自動 `crop`・`quad` 4 点正面化・`Reach::Transform`・`Preview::Scaled`・`SpaceMap::Reset`）。全 9 形式・1/3/16 スレッド決定性・E9/E15/E18/E25/E31/E32・ゴールデン新設（`tests/m24_stage1.rs`） |
| E82 | 制御格子ワープ `image.warp` v1（M24 段 2。§24.3・§24.8）：区分双 3 次 Catmull-Rom 格子（`1×1..=8×8`）の閉形式双 3 次 Bézier 16 制御点変換による厳密凸包（1/8 オーバーシュート完全包含）、全体分割数基準（等倍 64・段 `k` 32）の細分化三角メッシュ＋タイルバケット逆写像＋決定的 z-order（自己交差耐性）＋1〜2 回 Newton 精密化（段階棄却保持・三角形局所 $(s,t) \pm \text{margin}$ クランプ）／重心座標フォールバック、線形光 `bilinear`/`lanczos3`＋`outside: mask`、`Reach::Warp`（`backward` Newton マージン＋フィルタ半径拡張・`forward` 先行フィルタ半径拡張＋Bézier 凸包 `±1px`、`fallbacks == 0`）、`Preview::Scaled`（`previewBounds: Option<IRect>`＋`previewLevel <= 3`）・`SpaceMap::Reset`・`work_bytes`・全 9 形式・E9/E15/E18/E25/E31/E32・ゴールデン新設（`tests/m24_stage2.rs`） |
| E83 | `OpState`／`apply_appended_with_inputs`／`appended_base` `SpaceMap::Reset` 拡張とゆがみ `image.liquify` v1（M24 段 3。§24.4・§24.8）：`NodeCache` の `OpState`（`SparseDispField` CoW 256×256 タイル）容量厳密計上・`Value + OpState > cap` フォールバック・`select_focus_pins` 合算・`verify_hits` 照合・`Engine::render` 非保持、`Lift::PerFrame` 統一（`frame` フィールドなし）、5 道具 6 モード（押し出し・膨張・収縮・渦左右・復元）・`hardness 0..=100`・ダブスナップショット半径 $R_{\text{snap}} = \lceil 1.25 R \rceil + 2$・`preview_params` の `strokes` $O(1)$ `Arc` 共有＋隠し `scaleLevel`、空→非空遷移／形式不一致時 `apply_appended_with_inputs` の `None` フォールバックによる形式昇格・初回警告一本化、元画像 1 回線形光リサンプル（累積ボケ 0・復元一致）、チャンク分割 ⇔ 単一ストローク E21 1 ビット完全一致・`SpaceMap::Reset` 越し `apply_appended` 発動・E31/E32/E33・ゴールデン新設（`tests/m24_stage3.rs`） |
| E84 | コア／IPC 統合・レイヤー木変形・選択範囲変形＆選択画素切抜 1 単位ダイヤモンド・レシピ E4・PSD 連携・`SpaceMap::Reset` 2 層通知（M24 段 4。§24.5・§24.8）：`layers/tree.rs` 末尾変形チェーン剥離（分離グループ全体変形・再編集 0 ドリフト `base_offset`・背景プリアンブル・下流描画整合）、`SelectionExpr::{Transform, Warp}`・`SelectionOp::{Transform, Warp}` マスク変形および外殻 `out = layer.blend(prev, F, normal, 1.0, (0,0), mix, role = SelectionTransform)` 包摂の選択画素切抜 1 単位ダイヤモンド DAG（`doc.rs::backbone_unit_refs` 特例ゼロ・オフセットレイヤー `image.canvas(fill=[0,0,0,255])` `Gray8` 維持整合・`layers/tree.rs`／`backboneUnits.ts` 非誤分類・外殻 `mix` 不変条件保護・1 手 `UnifiedUndo`）、`Step::{SetLayerFreeTransform, SetLayerWarp, ApplyPerspective, LiquifyStream, TransformNodeMask, WarpNodeMask, TransformSelectedPixels}` と DTO／`bindings.ts` 同期、変形 4 操作＋選択画素変形を含む文書の `Recipe::from_doc` → `.kurarecipe` 往復 → 異サイズ一括加工 E4 1 バイト一致、PSD 書き出し往復（枝変形・分離グループ焼き込み・親背骨 `SelectionTransform` バリア焼き込み）、DB `asset_settings` 向け `SpaceMap::Reset` 2 層検出（`Plan::has_space_reset`・`ImageView.space_reset`・`SaveStarted.space_reset`・`editorSave.ts` `checkAssetFit`・`batch/precheck` `Loss::Settings`）（`kura-core` `edit::editor::transform_tests`、`kura-app` `commands::edit::tests`、`src/features/editor/{backboneUnits.test.ts,editorSave.test.tsx}`） |
| E85 | M24 24MP 実測（NFR-11・16・17）・変形レシピ異サイズ一括 E4 検証・構造化ファズ `m24_args`（M24 段 7。§24.7・§24.8・§24.9・ADR-269）：`kura-devtools bench edit --only 11,16 --group transform`（`bench_edit/transform.rs` 全 9 ケース：24MP 段 2 自由変形単一＆10 層最上段 `SetMultiParams`・遠近の補正 `sliders`/`quad`・ワープ `3×3`/`8×8`・ゆがみ 64px 16 点 `push`/`twirlCw`/`reconstruct` 1 チャンク、3 スレッド静穏回 3 回 p95 **0.94〜19.53 ms**・27/27 全達成・NFR-16 1/3/16T＋一括 27/27 全一致、常時単体テスト `transform_bench_cases_are_unique_and_hit_fast_paths`・`quick_m24_transform_bench_runs`）、異サイズ変形レシピ一括加工 E4（`bench_app/batch.rs --transform` 5 異サイズ PNG 計 20 件で上書き 1,962 ms・別名 1,547 ms・実エディタ 1 バイト照合 20/20 一致、常時単体テスト `quick_transform_run_applies_m24_recipe_and_matches_the_editor`）、24MP `mem_smoke`（`photo_24mp_m24_transform_stays_within_budget`：通し保存 147.4 MiB ≪ 見積 634.5 MiB・レイヤー文書エディタ段 2＋100% 等倍ズーム 307.9 MiB ≪ 見積最大 486.9 MiB・終了後使用／取り置き 0/0 B・狭予算 128 MiB で通し／エディタとも `EngineError::Limit` 安全拒否、常時 CI `jpeg-transform-warp-liquify-png` 5.8 / 見積 20.9 MiB・`m24_transform_small_smoke`）、新設構造化ファズ `m24_args`（60 秒 69,386 回）＋`document`/`doc_parts`/`recipe`（各 30 秒、計 **7,092,234 回**）長時間リリースファズ異常 0 件・`fuzz/` nightly コンパイル確認（`crates/kura-devtools/src/{bench_edit/transform.rs,bench_app/batch.rs,mem_smoke.rs}`、`crates/kura-engine/src/testing/m24_args.rs`、`crates/kura-engine/tests/fuzz_smoke.rs`、`fuzz/fuzz_targets/m24_args.rs`） |
| E86 | `Value::Font` / `Shape::Font` / `font-kura-dec/1` と文字組版・描画 `text.render` v1（M25 段 1。§25.1・§25.2・§25.8・§25.9）：`Value::Font(Arc<FontData>)`・`Shape::Font { bytes, faces }`・`Limits::max_font_bytes = 128 MiB`・`Value::chunks` 予算計上・`font-kura-dec/1`（`reproducible = true`、`ttf`/`otf`/`ttc`＋自作 `codec::zlib` WOFF1 決定的 SFNT 展開［`numTables 1..=256`・重複タグ拒否・`totalSfntSize` 事前検査・タグ昇順 4B ゼロパディング・`skrifa` 全 face 検証・`catch_unwind` 保護］、`woff2` および `sbix` 等のビットマップ専用絵文字フォントは非対応拒否）・`render/preview.rs` 3 箇所＆`imaging/color.rs` `Identity` 素通し・決定的合成テストフォント `InputGen::Font`（`testing/font_gen.rs`）。`text.render` v1（`MetaAccess::Write`、`skrifa`+`harfrust`+`tiny-skia`+`unicode-bidi`+`unicode-vo` 直接駆動、タイト保守的 `Dim::AtMost(bound_w, bound_h)` 推論と実行時 `Limit` による E9 数学的保証、論理順ボックス折り返し［最小 1 クラスタ消費による無限ループ防止・禁則処理］→行別 UAX #9 BiDi 並び替え、横書き／縦書き `vrt2`/`vert`、アンカー基準 `(origin_x, origin_y)` `text_layout_metrics`、揃え・行間・字間・下線／打消し線・可変フォント軸 `fvar`/`gvar`・単色／グラデ塗り・縁取り［半透明塗り時 `Clear`＋`Plus` 内部非汚染・`Miter` 正確外接矩形］・複数 `Font` ポートのクラスター単位フォールバック・空文字／0 グリフ時 `1×1` 透明 `Tile::Zero`・OS フォント DB 0 参照・`conformance.rs` 全キー＆E53 `Origin` 適合・1/3/16T 決定性・`Preview::Scaled`・E9/E15/E25/E32・`goldens/text.render/v1.jsonl` 9 行＆`goldens-codecs/font-kura-dec@1.jsonl` 3 行新設）（`tests/m25_stage1.rs`） |
| E87 | 図形 7 種・3 次ベジェパス `shape.render` v1（M25 段 2。§25.3・§25.8・§25.9）：`MetaAccess::Write`、矩形・角丸矩形・楕円・多角形・星・線・矢印（0 長さ `NaN` 防御・鏃後退クランプ）＋自由 3 次ベジェパス（`ParamKind::ShapeSpec`・E53 `Origin::Free` 適合・サブパス上限 `4,096`＆ノード上限 `16,384`＆座標範囲検証）、塗り（なし／単色／線形・円形グラデ 2〜32 点）、線（なし／単色／太さ・配置［中央／内側（塗り後マスククリップ）／外側（一時 `Pixmap` へ `2w` 描画→本体 `Clear` 抜き→乗算済み `Plus` 合成で半透明塗り透過ゼロ＆不透明曲線境界シーム 0）］・先端・角・マイター・破線［要素数 ≤ 16・非負・総和 `>= 1e-3`・繰り返し上限 `65,536`・奇数長複製・負オフセット周期正規化］）、純粋変換 `shape_to_vector_path`（全 7 図形→等価ベクターパス変換と 1 ビット完全一致）・`shape_bounds`、空図形 `1×1` 透明 `Tile::Zero`、256×256 固定タイル `par_blocks` 並列ラスタライズ、`Preview::Scaled`・1/3/16T 決定性・`work_bytes`・E9/E15/E25/E32・`goldens/shape.render/v1.jsonl` 10 行新設（`tests/m25_stage2.rs`） |
| E88 | レイヤー効果 `layer.effects` v1（M25 段 3。§25.4・§25.8・§25.9）：境界線（外側［本体内部非汚染・シーム 0% $c_{\text{out}} = \lfloor(c_{\text{outer}} \cdot c_{\text{inner}} + 128)/256\rfloor$, $c_{\text{inner}} = \operatorname{clamp}(384 - d_{\text{in,Q8}}, 0, 256)$］／中央［対称半幅 $W_{\text{half,Q8}} = W \cdot 128$］／内側［対称外側打ち切り $c_{\text{in}} = \lfloor(c_{\text{band}} \cdot c_{\text{inside,outer}} + 128)/256\rfloor$, $c_{\text{inside,outer}} = \operatorname{clamp}(384 - d_{\text{out,Q8}}, 0, 256)$］、`1..=100 px`）・ドロップシャドウ・外側光彩・内側光彩（反転マスク画像外定数 `65535` パディングによる不透明矩形 4 辺差し込み）の単一ノード凍結合成順、2 層分離の有界窓 2 パス Meijster 真円 EDT（主輪郭パス：外側シード `a > 0 && max_3 >= 32768`・内側シード `a < 32768 || (a < 65535 && min_3 < 32768)`・Gustavson `edtaa3` 3×3 サブピクセル境界オフセット純整数 `Q8`、孤立半透明コアパス：`0 < a < 32768 && a == max_3` 存在時のみ実行・内側シード `a == 0`・0.5px 画素中心補正 `max(0, dist - 128)`、`max(c_pri, c_iso)` 統合［膨張系は `.max(a_here)`］）＋専用純整数 1ch `u16` 分離ぼかし核（`blur == 1` 凍結 7 タップ整数重み、`blur >= 2` 純整数 3 パス `BoxRing`＋定数境界 `EdgePad::{Zero, Full}`、浮動小数・超越関数ゼロ）、厳密 E18 ハロー和（`Outside`/`Inside` は `max(W, 2) + 3`・`Center` は `ceil(W / 2) + 3`・`s > 0` は `r_blur + s + 3`・`s == 0` は EDT 非実行で `r_blur`）・`apply == apply_region` 同一タイル核、`Gray*`＋有彩色効果時の `Rgba*` 昇格・16bit 色展開 `c * 257`、純整数 `Numeric::Exact`（全環境 `*` 1 ビット一致）・`REGION = true`（`fallbacks == 0`）・`Tile::Zero` 短絡（透過形式限定）・`Preview::Scaled`（隠し `previewPad: Option<[u32; 4]>`）・`SpaceMap::Affine`（`Dim::AtMost` 入力時は `infer: Unknown`→`apply: Applied.space` 確定）・`work_bytes`・全 9 形式・2px ソフトエッジ／20px 勾配／`1×1` 最大引数／`Value::Frames` `Lift::PerFrame` 回帰・1/3/16T 決定性・E9/E15/E18/E25/E31/E32・`goldens/layer.effects/v1.jsonl` 11 行（`"target": "*"`）新設（`tests/m25_stage3.rs`） |
| E89 | コア／macOS／IPC 統合・スキーマ `5 → 6`・実寸解決・`effects_pad` 0 ドリフト同期・`ClippedBase` 効果・OS フォント 1 ファイル取り込み・PSD E1・レシピ E4（M25 段 4。§25.5・§25.8・§25.9）：`SCHEMA = 6` `LayerRole::{Text, Shape}`（既存スキーマ 5 1 ビット不変）、`resolve_port_image_dims_and_fmt` による冷キャッシュ／縮小段 `Dim::AtMost`（`text.render` 枝および下流変形・効果）の決定的実寸解決（`Dim::AtMost::max()` 非漏洩・移動枠・自由変形 `⌘T`・ワープ・`layer_thumb` 連携）、`layers/tree.rs` 枝カノニカル順認識（無効化 `layer.effects` 排他吸収および `ClippedBase` 外側 `layer.blend` 直前＋`offset = (-left, -top)` 認識含む）・`LayerSummary::{text_node, shape_node, effects_node, effects_enabled, effects_pad, text_origin, shape_origin, has_downstream_transform}`・`SetMultiParams`（および `compensate_effects_edit` による操作タブ `SetEnabled`/`RemoveNode`/`SetParam`/`SetParams`/`SetMultiParams` 補償）による 0 ドリフト 1 手原子同期・下流変形チェーンあり時の非破壊再編集整合、`kura-mac` CoreText 列挙 `fonts_list_system`（WOFF2・`sbix` 等ビットマップ絵文字・128 MiB 超過の非対応判定込み）・1 ファイル重複排除同期取り込み `fonts_import_system`（絶対パス／ライブラリ外／マジック／コピー側 `FontCodec` 実復号 TOCTOU 対策・既存再利用＆ゴミ箱復元）・ライブラリフォント一覧 `fonts_list_library`、`export_psd` E1 焼き込み往復 1 ビット一致（文字・変形図形・`ClippedBase`＋効果・分離グループ＋効果）、`shape.render`＋`layer.effects` レシピ `.kurarecipe` 往復→異サイズ一括 E4 1 バイト一致（固定素材フォント文字レイヤーの `RECIPE_SCHEMA 1` 案内拒否）、下書き保存／再開／破棄 `unreferenced == 0`、DTO & `bindings.ts`・`src/ipc/fonts.ts`・`layerTree.ts`・`layerTransform.ts` 同期（`kura-core` `edit::editor::text_shapes_tests` 9 本、`kura-engine` `doc::tests`、`kura-mac` `fonts::{tests,support_tests}`、`kura-app` `commands::edit::tests`） |
| E90 | M25 24MP 実測（NFR-11・16・17）・OS フォント非依存決定性・図形＆効果異サイズ一括 E4・構造化ファズ `m25_args`＆`font_decode`（M25 段 7。§25.7・§25.8・§25.9・ADR-271）：`kura-devtools bench edit --only 11,16 --group text_shapes`（`bench_edit/text_shapes.rs` 全 7 ケース：24MP 段 2 横書き 40 字ボックス・縦書き `vrt2`/`vert`・10 層最上段文字［主＋補助フォント、`misses = 2`］・大判角丸グラデ＋`outside` ストローク・16 頂点 3 次ベジェ複合パス `evenOdd`＋破線・4 種同時 `layer.effects` `effects_pad` 同期［`misses = 2`］・文字＋効果連結枝［`misses = 3`］、3 スレッド静穏回 3 回 p95 **0.62〜5.53 ms**・21/21 全達成・NFR-16 1/3/16T＋一括 21/21 全一致、常時単体テスト `text_shapes_bench_cases_are_unique_and_hit_fast_paths`・`quick_m25_text_shapes_bench_runs`）、OS フォント非依存 1 ビット決定性テスト（`tests/m25_stage7.rs::e90_os_font_independent_1bit_determinism` 独立エンジン・1/3/16T・TTF⇔WOFF1・JSON 往復・`shape_to_vector_path` ＋ `kura-core` `text_shapes_tests::e90_os_font_independent_determinism_across_libraries` 独立ライブラリ間 1 バイト一致）、異サイズ図形＆効果レシピ一括 E4（`bench_app/batch.rs --text-shapes` 5 異サイズ PNG 計 20 件で上書き `249 ms`・別名 `252 ms`・実エディタ 1 バイト照合 20/20 一致、常時単体テスト `quick_text_shapes_run_applies_m25_recipe_and_matches_the_editor`）、24MP＆常時 CI `mem_smoke`（`photo_24mp_m25_text_shapes_stays_within_budget`：通し保存 `139.3 MiB` ≪ 見積 `531.8 MiB`・レイヤーエディタ段 2＋100% 等倍ズーム `139.3 MiB` ≪ 見積最大 `272.8 MiB`・終了後使用／取り置き `0 / 0 B`・狭予算 `128 MiB` で通し／エディタとも `EngineError::Limit` 安全拒否、常時 CI `jpeg-text-shape-effects-png` `3.4 / 見積 13.0 MiB`・`m25_text_shapes_small_smoke`）、新設構造化ファズ `m25_args`（60 秒・91,324 回）＆`font_decode`（60 秒・2,420,660 回）＋`document`/`doc_parts`/`recipe`（各 30 秒、計 **13,746,956 回**）長時間リリースファズ異常 0 件・`fuzz/` nightly コンパイル確認（`crates/kura-devtools/src/{bench_edit/text_shapes.rs,bench_app/batch.rs,mem_smoke.rs}`、`crates/kura-engine/src/testing/{m25_args,font_decode_fuzz}.rs`、`crates/kura-engine/tests/{m25_stage7,fuzz_smoke}.rs`、`crates/kura-core/src/edit/editor/text_shapes_tests.rs`、`fuzz/fuzz_targets/{m25_args,font_decode}.rs`） |
| E91 | ML 固定素材台帳 `0019_ml_assets`・別プロセス働き手 `--kura-ml-worker`・`kura-mac` Apple Vision FFI（M26 段 2。§26.1・§26.2・§26.3・ADR-272）：`0019_ml_assets.sql`（Plain DDL、`edit_ml_assets`＋子表 `edit_ml_asset_keys`＋`idx_edit_ml_assets_blob`・`idx_edit_ml_asset_keys_key`、`ledger::REFERRERS` 7 表目登録、`release_sees_every_table_that_references_the_ledger`・`bench migrate` 10 万件 **0.18〜0.20 ms**＆`EXPLAIN` 索引検索検証）、`edit::ml_assets`（CAS `blobs` 登録・同一 `(input_digest, generator, params_json)` キャッシュ即時再利用＆`edit_ml_asset_keys` 多対一追記・異入力同一マスク PNG の非衝突格納・同一 `blob_id` 異 `generator` 決定的解決・O(1) 鮮度照合・2 相 `'delete'` `sweep_unreferenced`＆`GcHandler` 統合による永続未参照 `edit_ml_assets` 行 `0` 件化）、`Library` RAII `BlobPin`（Pin-before-commit・`Drop` 解放・ロック順 `ingest_* → BlobPin 錠 → Db::write()`）、`ml_worker`（同時実行 1 本上限・`staging/ml-<pid>-<seq>/` `0700` 一時ファイル受け渡し＋子起動前 `input` バッファ解放・`create_new(true)`［POSIX `O_CREAT\|O_EXCL`］＋`symlink_metadata` 非シンボリックリンク検証・`build_stamp` 照合・`tools::run_binary_kill` 30 秒上限＋`SIGKILL` 中止＋`SELF_GRACE 2s`・`AllocMeter` `max(input_bytes + w*h, w*h*3) + 64 MiB`・純整数凍結人物マスク双線形リサイズ・`CodecSet::pinned().encode_bytes`［`png-kura-enc/1`］決定的 `Gray8` PNG 化・全終了経路一時ファイル掃除）、OS 非依存テストバイナリ `kura-ml-worker` による Linux/macOS 共通プロセス隔離テスト（正常・未検出・中止 `SIGKILL`・時間切れ・クラッシュ・破損応答・ビルド印不一致・`AllocMeter` 超過）、および `#[cfg(target_os = "macos")]` `kura-mac` `MlMask.swift`（`vision.foreground/1`＋`v.isFinite` 防御・`vision.person/1` 人物不在微弱ノイズ閾値 `maxVal >= 128`）実機検証＋実アプリ `kura-app --kura-ml-worker` 起動テスト（`kura-core` `edit::ml_assets::tests`・`edit::gc_tests::e91_*`・`ml_worker::tests`・`tests/ml_worker.rs`、`kura-mac` `abi::tests`・`bridge::tests`・`ml::tests`、`kura-app` `tests/ml_worker.rs`） |
| E92 | ML 選択範囲・非破壊「背景を削除」・上流変更検知＆`［マスクを作り直す］`・GC・PSD・レシピ拒否（M26 段 3。§26.3・§26.4・§26.5・ADR-272）：`SelectionExpr::FixedMask { hash }` の 4 結合モード（新規／足す／引く／重なり）・`［整える ▾］`・`［筆で直す］`・`［選択範囲を変形］`・`LoadFromNode` 往復および `SelectionState` `BlobPin` 保持、背景（平坦写真および背景プリアンブル付きレイヤー文書・既存背骨操作あり文書）に対する 1 手非破壊「背景を削除」（実寸・`*16 -> rgba16` 他 `rgba8` の透明 `image.blank`＋最下層 `LayerKind::Image`「背景」＋ML マスク、`Input(0)` 非破壊・`editor/mod.rs`／`tile.rs` での `working_color_space == DisplayP3` ライブ表示フォールバック・`VersionRecord.output_meta_resolved` による M22〜M25 既存 PSD 版後方互換を保った `save.rs`／`save::verify_version`／`Revert` 出力 `ImageMeta`［Display P3 ICC・EXIF・DPI・格子等］決定的補完・1 手 Undo 復帰）、配置済み画像／画素／分離グループレイヤーに対する `content_tail` 推論＋**`L.body_offset()`** 基準 **`L.prev` 実寸 `(bw, bh)`** 埋込・既存マスク 1 手置換・調整／通過グループ／文字／図形／祖先ロック（`is_effectively_locked`）／`SelectionTransform`／アニメ拒否、セッション錠外でのワーカー実行と待機中の `rev`／`selection_gen`／対象 `layer_id`・ロック・`input_key` 不一致やセッション閉鎖時の未登録即破棄、`MemoryBudget` `Class::Interactive` 完了まで保持＆狭予算 `TooLarge`/`Busy` 拒否、O(1) `ml_mask_stale` 判定（多文書キャッシュヒット非偽陽性・再オープン後も維持・複数 `Fixed` `mask.combine` や `image.transform` 入り複合マスク鎖は単一 ML 根外）と明示 `［マスクを作り直す］` による下流 `mask.refine`/`mask.paint` 保持の根 `Fixed` 1 手差し替え、`Editor::close`（セッション錠外 `BlobPin` 解放）／`empty_trash`（`ledger::release` 前削除）／`JobKind::Gc`（`gc.rs::SHARED` 7 表目整合・`BlobPin` スキップ残存時 `gc.ml_assets` 非消去）での `missing == orphan == unreferenced == 0` ＆ 永続未参照 `edit_ml_assets` 行 `0` 件厳密回収、PSD `-2` ユーザーマスク往復、`RECIPE_SCHEMA 1` 固定素材拒否、DTO & `bindings.ts` 同期（`kura-core` `edit::editor::ml_tests`、`kura-app` `commands::edit::tests`） |
| E93 | M26 画面結合・狭窓 `960×600`・WAI-ARIA・非同期中止＆競合（M26 段 4。§26.6・`docs/design.md` §3.1・承認モック `ImageMlSubject.html`）：左レール 12 枠 `462px` 枠 5 `色・筆・被写体選択` 組 4 項目目 `被写体・人物選択`、専用下部カプセルの 1 クリック `［被写体を選択］`・`［人物を選択］`＆図形／パス選択の `アンチエイリアス`＋`［被写体 ▾］`（`shapeHint` 省略、`1280×800` `MaskOverlayToggle` 併用時 `≤ 540px`）、レイヤーパネル既存 `.blendActionGroup` 4 ボタン＋ヒストグラム維持の上で不透明度スライダー直下 `［背景を削除］` クイック行（＋右クリック／`⋯`／ネイティブメニュー）、推論中進捗ピル＋`［中止］(Esc)` による即座の `edit_cancel_ml` 呼び出しと `mlBusy` 中の競合操作抑止＆文書無汚染、疎結合 `LayerEditorBody` 配下 L4 `マスク` タブの生成元チップ・`stale` 注記・`［マスクを作り直す］` 1 手実行＆Undo 復帰、L4 非重畳の未検出トースト、`960×600` 狭窓非衝突（`src/features/editor/image/ImageMlSubjectStage4.test.tsx`） |
| E94 | M26 24MP 実測（NFR-11・16・17）・別環境 1 ビット決定性・クラッシュ／中止耐性・構造化ファズ `ml_wire`（M26 段 5。§26.7・§26.8・ADR-273）：`kura-devtools bench edit --only 11,16 --group ml`（`bench_edit/ml.rs` 全 6 ケース：背景削除マスク整え・ML マスク筆修正・被写体レイヤー移動・差し替え背景トーン調整・被写体カーブ調整・10 層最上段 ML レイヤー編集、Apple M4 Max 3 スレッド静穏回 3 回 loadavg `3.57〜4.08` で p95 **1.26〜7.40 ms** ≪ 25 ms・18/18 全達成・NFR-16 1/3/16T＋一括 18/18 全一致、常時単体テスト `ml_bench_cases_are_unique_and_hit_fast_paths`・`quick_m26_ml_bench_runs`）、24MP Apple Vision `--kura-ml-worker` 実機計測（`vision.foreground/1` 初回 `825.4 ms`・2〜3 回目 `270.8〜294.9 ms`、`vision.person/1` `205.2 / 150.3 ms`、親増分ピーク `183.5 MiB`［Vision 非ロード］vs 子単体ピーク `707.7 MiB`［終了時 100% OS 返却］、`staging` 残留 0 件・終了後予算 0 B）、別環境／OS 非依存 1 ビット完全一致テスト（`kura-core` `ml_tests::e94_cross_env_os_independent_1bit_determinism_without_vision`：`PanicIfCalledMlProvider` 呼出 0 回・文書 JSON 環境語 0 件・別ライブラリ複製＋8 日後 GC `save::verify_version` `Released`＋強制フル再構築 `Revert` PNG＆PSD 1 バイト一致＋独立 1/3/16T エンジン一致）、`kura-ml-worker` 異常系耐久＆親強制終了復旧テスト（`kura-core` `tests/ml_worker.rs::e94_worker_fault_endurance_and_parent_crash_recovery`：6 異常系 × 3 周＝18 連続サブプロセス異常［`SIGKILL` 中止＋並行 `Busy`・タイムアウト・クラッシュ・破損応答・別ビルド印・`AllocMeter` 超過］直後の正常 1 バイト一致＋`library::integrity::clean_staging`＆`sweep_unreferenced` 残留 0 件・`missing == orphan == unreferenced == 0`）、24MP＆常時 CI `mem_smoke`（`photo_24mp_m26_ml_subject_stays_within_budget`：24MP 通し保存 `307.8 MiB` ≪ 見積 `899.2 MiB`・レイヤーエディタ段 2＋100% 等倍ズーム `334.3 MiB` ≪ 見積最大 `413.0 MiB`・終了後 `0 / 0 B`・狭予算 `128 MiB` `Limit` 安全拒否、常時 CI `jpeg-ml-subject-mask-png` `1.7 / 見積 7.6 MiB`・`m26_ml_subject_small_smoke`）、構造化ファズ `ml_wire`（`crates/kura-core/src/ml_worker/fuzz.rs`＋`fuzz/fuzz_targets/ml_wire.rs`、`kura-engine` 完全非接触、`cargo +nightly fuzz run ml_wire` 65 秒［実経過 66 秒］・**105,649 回**［`exec/s: 1,600`・`cov: 5,452`・`ft: 12,591`］ASan＋デバッグ検査異常 0 件・常時スモーク `e94_ml_wire_fuzz_smoke`＆`fuzz/` nightly コンパイル確認） |

## 18. 状態を運ぶ操作・EQ・ダイナミクス・スペクトル（M17・M18 の計画）

M17（スペクトルと EQ）と M18（ダイナミクス）で作るものの仕様（2026-11-24 の計画。ADR-231・ADR-232）。画面は docs/design.md §3.1「音声エディタのスペクトルとダイナミクス」。段ごとに実装し、段の中で決めること（§18.9）と実測をこの節に書き足す。今ある規則（§5.3 の「状態を運ぶフィルタは核にせず、解析の側で順に流す」、engine.md の音声の核の項など）は、改める段（M17 段 1）までは今のものが正で、改め方をここに書く。この文書では短く EQ・コンプ・GR とも書くが、画面の言葉はイコライザ・コンプレッサー・リミッター・圧縮量（design.md §5）。

- **ねらい**：FabFilter Pro-Q 4・Pro-C 3 にある実用的な機能の大半を、この節の約束（決定性・版・区間ごとに描く）の上で作る。スペクトルの上で効率よく直せることを中心に置き、表現は豊かにしてよい。見た目は写さず（design.md のトークンと部品で組む）、FabFilter の音（スタイルの調律・Character）の再現も目標にしない。あとから描くので先読み・直線位相の遅れは補うだけで済み、圧縮量や区間の平均を曲の全体で見せられ、一括加工のレシピにもそのまま載る。
- **対象外（M17・M18）**：AU・VST のプラグインのホスト（決定性と版の契約を守れない）／FabFilter の見た目・音の調律の再現／ネイティブ（CoreAudio）の実時間の再生の道（§18.3。触って足りなければ別に検討）／複数トラック・衝突の表示・外のサイドチェーン（ほかのアイテムを横の入力にする）／Web Audio のフィルタ・コンプのノードでのプレビュー（聞いた音と保存する音が別物になる）。
- **後の候補**：長い音声のドラッグ中の近似の道（§18.3。段 5 で触ってから）、状態の表の差分の流し解き（§18.3）、スペクトログラムの上の編集（時間×周波数の範囲を選んで減らす・直す）、EQ マッチ・共振の候補の提示（§18.4）、スペクトルダイナミクス、Character（倍音）、外のサイドチェーン。

### 18.1 正と状態の表（M17 段 1）

IIR の EQ・コンプは過去の全標本に依るので、「どの区間も単独で描けて、切り方を変えても同じ値」（§5.3・E18）の今の核には、そのままでは載らない。

- **正は先頭から順に流した値**（状態は f64、標本ごと）。保存・一括・解析・ダイジェストはこれだけを使う。
- **状態の表は、操作が申告する内部用の解析にする**（normalize が `audio.loudness_gating` を申告するのと同じ形。§11.2）。表は格子 G ごとの状態（フィルタの状態・先読みの列・係数を替える位置・有限でない標本があったか。先読みの列は M18 段 1 から表に持たず、入力を読み直す（§18.8 の段 1））の正規の形のバイナリで、見積もりを持ち、流して解く（`Analysis::stream`）。核は表を受け取り、区間の頭より前の最も近い境目から流す。流すのを止めて再開しても値は同じなので、区間の切り方によらずビット一致する（E18）。
  - **G は表の正規の形の一部として凍結する定数**（`STATE_GRID`。`AUDIO_CHUNK` とは別の名前で、値は同じ 65,536 でもよい。§8.2(2) の「速さのためだけの値」ではない）。変えるなら解析と操作の版を上げて旧版を legacy に残す。
  - 表は `kura-peaks` に続く 2 つ目の決めたバイナリなので、読み手（`from_canonical`）・ファズの対象・状態の NaN のビット列の揃え方を作る。
  - 解析の引数は**状態に効く引数だけ**にする（出力の利得・mix などを入れると、それを動かすだけで長い音声の表を流し直す）。
- 申告した解析なので、**操作と組で凍結**する（結果を変えるなら両方の版を上げる。§8.4）。E26 の対の表・`FAKES`・`kernel_registry` に載せる。申告する解析がなくなる例（何も変えない引数・直線位相）は E26 の `EMPTY_PLAN` に載せる。
- **保存・一括も表を先に流して解く**：流して書く保存は窓ごとに範囲の描画（前の値なし）で描くので（`stream_audio`）、窓をまたいで状態を運べない。表の流し解き 1 回のあと、今の書き出し（Ogg Vorbis は後ろ向きと前向きの 2 回）を行う。
- **入れ子の鎖**：EQ → コンプ → リミッターのように状態を運ぶノードが続くと、流し解きが入れ子になり、k 段で O(k²) 回流す。
  - 段 1 で「鎖を前向きの 1 回の流しでまとめて解く口」（各ノードが流しながら状態を運び、表を控え、出力を次のノードへ渡す。値は同じ）を測り、入れるかを決める。M18 の鎖の速さ（§18.9）はこれで決まる。
  - → 段 1 の実測（今の実行器で、同じ形の流し解きを持つ `audio.normalize` を k 個重ねた代わり。trim → normalize × k → gain、48 kHz ステレオの合成の源）：流し解きは入れ子でも k 回で、源を読む回数は k に比例し（解いた結果がキャッシュとこの描画の表で使い回される）、時間はほぼ k に比例した（60 分で 1 段あたり 3〜4 秒。表示 16 秒の最初の描画は k = 1〜4 で 2.7・8.6・11.2・15.1 秒、全体の流しは 4.6・9.1・12.9・19.2 秒。5 分は 0.33〜1.46 秒と 0.66〜1.43 秒）。O(k²) になるのは上流のノードの核の描き直しだけで、（組, チャンク）で並ぶ。これから推すと M18 の EQ → コンプ → リミッターは 60 分で 10〜15 秒。**まとめて解く口は M17 では入れず、M18 段 1 でコンプの実測と合わせて決め直す**（決定 D4。ADR-233）。→ **M18 段 1 で決め直して、入れないことにした**（ADR-243）：eq（8 段）→ クリーンなコンプ → リミッターの代わりの鎖（形 ③）は 5 分 0.95 秒・60 分 11.6〜11.9 秒で、各ノードの表をその入力の値に直に解いた時間の和（まとめて解いたときの下限）は 5 分 0.73 秒。縮むのは最大 23% で、時間の大半は表の計算そのもの（§18.8 の段 1 の実測）。
  - 裏の仕事は、入力の 1 回（表と前の STFT）と出力の 1 回（波形の段・計り・後の STFT）に束ねる。1 回にするには「解析を解きながら出力も出す」新しい道が要る。
- **凍結する細かい規則**：
  - 有限でない標本（NaN・∞）は 0 としてフィルタに入れ、その位置はそのまま出す。表に「有限でない標本があったか」を持たせ、核を作るとき（`audio_kernel`）に警告する（核は警告を返さないので、描いた区間によらない形にする。E18）。FFT は 1 つの NaN でブロック全体（と隣の重なり）を壊すので、直線位相・STFT（表示）・リミッターの直す段の計りも、有限でない標本は 0 として FFT・補間に入れる。直線位相の出力は、その位置の元の値をそのまま出す。
  - 何も変えない設定（0 dB のバンド・オフのバンド・空の列）は飛ばし、残らなければ核を `Identity` にする（§5.3 の約束）。
  - サブノーマル：アプリは Apple Silicon だけなので、効くのは Linux のテストの時間だけ。段 1 で x86_64 の Linux（手元か手で起こす CI）でテストの時間を測り、遅ければ「小さい状態を 0 にする」規則を v1 に入れる。→ 段 1 の実測：Apple Silicon では差がない（サブノーマルのままの 1 次の再帰 3.5 ns・正規の値 4.2 ns / 標本）。x86_64 は CI を手で起こして測った（2026-11-24、run 45331841835。決定 D5）：エンジンの結合テストの段は main（11/23、run 45213598538）より Linux で +30 秒（重いもの 7:39 → 8:09）・+20 秒（残り 3:32 → 3:52）で、足したテストの分程度（macOS の段は −2:07〜+0:04 と揺れの方が大きい）。段 1 の試験の入力は雑音が中心で、サブノーマルが続く形（信号のあとの長い無音を、遅い極（低い周波数・高い Q）の段に通すと、f64 の状態がサブノーマルの範囲で止まり続ける）をほとんど含まないので、この結果では決めない。段 2 で EQ の例（無音を含む入力・20 Hz 付近の高い Q）を x86_64 で測り、遅ければ「格子をまたぐときに |状態| < 2⁻¹⁰⁰⁰ を 0 にする」（格子ごとなので安い）を EQ v1 の式に入れて凍結する。→ 段 2 で測って、入れないと決めた（§18.5 の「サブノーマル」）。
- **チャンネルをまとめて描く口**：M/S のバンドやステレオのリンクでは、出力の各チャンネルが両方の入力に依る。核はチャンネルを 1 つずつ描くので、そのままでは同じ計算を 2 回する。全チャンネルを一度に描く口を核に足すか、2 倍の手間を受け入れるかを段 1 で決める。リンク・M/S では表の流しも 1 スレッドになる。→ **段 1 で入れた**（決定 D3）：`AudioKernel::lane_width`（組 k はチャンネル [k·w, (k+1)·w)。既定 1）と `render_lane`（組を一度に描く。既定は `render` をチャンネルごとに）。描き手（`render_all`・`render_chunks`）は（組, チャンク）ごとに描く。E18 は `render_lane` も照らす。
- **核の続きの流し**：核はチャンネルごとに「直前に描いた終わりの位置と状態」を覚え、続きの頼みは続きから流す（値は同じ。`Send + Sync` なので錠か仕事ごとの複製にし、作業領域として `work_bytes` に数える）。これがないと、E18 の 1・7 フレームずつの描画で毎回 G から流し直し、受け入れテストが現実的な時間で回らない。核が内に覚えを持つので、§5.3・engine.md の「`render` は出力の区間を描く純粋な関数」の文言を、段 1 で「値に効かない覚え（続きの流し）は持ってよい。並列の仕事の間で共有しないか、錠で守る」に改める。→ **段 1 で入れた**：覚えは組ごと（`Mutex`。入力を読む間・計算の間は錠を持たず、取り出して成功したときだけ書き戻す。錠が壊れていたら覚えなし）で、**同じ格子の区間の中だけ**で使う。区間 [a, b) は格子 ⌊a/G⌋·G の表の状態から流し、格子をまたぐたびに表の次の状態に読み替える（続けて流さない）。こうすると核の値は「表と入力」だけの関数になり、偽の表（E26）でも描き方・スケジュールによらない（正しい表なら、続けて流した値と同じ）。§5.3・engine.md の文言は改めた。
- 見積もり（段 1 の前の推測）：2 次の段は、多くの段を交互に回して 1 段・1 標本あたり約 1 ns（1 段だけなら再帰の依存で 2〜3 ns）。8 段の EQ の表は 5 分のステレオで約 0.1 秒、60 分で約 1.4 秒。最悪の 24 バンド × 96 dB/oct は 192 段で、60 分では 1 チャンネル 30 秒を超えるので、段の数に上限を置く。コンプは対数の検出で標本ごとに `math` の log10・pow を呼ぶので、IIR より重い（1 回 10〜20 ns）。
- **段 1 の実測で直した見積もり**（試作：2 次の段を f64 で 1 チャンネル順に流す。M4 Max・release・負荷のある中の目安。ns / 標本 / 段）：

  | 段の数 | 1 | 2 | 4 | 8 | 16 | 24 | 48 | 96 | 192 |
  |---|---|---|---|---|---|---|---|---|---|
  | DF-I（標本が外・段が内） | 8.4 | 4.2 | 2.3 | 1.7 | 2.0 | 2.4 | 3.3 | 4.0 | 5.3 |
  | TPT の SVF（同） | 10.8 | 6.0 | 3.2 | 2.7 | 5.7 | 3.8 | 5.1 | 6.7 | 7.6 |
  | TPT の SVF（段が外・256 標本のブロック） | 6.1 | 5.8 | 5.7 | 5.6 | 5.6 | 5.6 | 5.6 | 5.9 | 6.4 |

  - 推測の 1 ns より 1.7〜5 倍重い。8 段の EQ の表は 5 分のステレオで約 0.2 秒、60 分で約 2.4 秒（チャンネルを並べて）。192 段は 60 分で 1 チャンネル約 175 秒になるので、段の数の上限は必須（値は段 2 で引数の型と一緒に決める。目安：48 段で 60 分約 27 秒）。
  - 手ごとに正で描く境（エンジンの中 25 ms）は、8 段で約 12 秒のステレオ（推測の 20 秒より短い。段 2 で実物で測って決める）。→ 段 2 で実物で測って決めた（§18.5 の「手ごとに正で描く境」。8 段で約 18.6 秒）。
  - デバッグのビルドは 15〜45 ns / 標本 / 段（テストの音声は短く保つ）。1 次の IIR は 3.4 ns / 標本。形（DF-I か SVF か）は段 2 で決めるが、速さは DF-I が有利。コンプ（M18）の推測は変えない。

**段 1 で作ったもの・決めたこと**（2026-11-24。ADR-233）：

- **決定**：D1 `STATE_GRID` = 65,536（`audio::state::STATE_GRID`。表の正規の形に凍結）。D2 表の正規の形は `kura-state` 版 1（ヘッダ 56 バイト：印 `KURASTAT`・版 u32・旗 u32（1 = 有限でない標本があった）・格子 u64・長さ u64・先読み u64・組の数 u32・状態の語の数 u32・格子の数 u64、続けて格子 k・組 l の状態の f64 LE（格子が外）。NaN は 0x7FF8_0000_0000_0000 に揃え、揃っていない NaN・知らない旗・格子の数と長さの食い違いを読み手が断る。ファズの対象 `state_table`）。D3 組を一度に描く口を入れた。D4 鎖をまとめて解く口は M18 段 1 で決め直す（→ 入れない。ADR-243）。D5 サブノーマルは x86_64 の CI で測る。
- **部品**（`audio::state`）：`Stateful`（組＝状態を分け合うチャンネルの並び・状態の語の数・先読み・`run(組, 状態, 絶対位置, 入力, 出力)`。出力 i は入力 i + after を食べたときに出る）、`StateTable`（格子 k の状態 S_kG ＝入力 [0, kG + after) を食べたあとの状態。k = 0..⌈n/G⌉）、`TableBuilder`（頭から順に流して表を作る。`Analysis::run`（値を 16 チャンクの窓で渡す）と `Analysis::stream`（長さの決まった形・上限の形）が同じ実装。組は `par_blocks` で並べ、終わりに先読みの分を 0 で流し切る）、`table_stream`・`table_estimate`・`stateful_work`、`StatefulKernel`（上の「核の続きの流し」）。状態を運ぶ操作は、表の解析（内部用。引数は状態に効くものだけ）を `NEEDS`・`needs` で申告し、`reach` は `Prefix`、`audio_reach` は `Aligned { grid: G, before: 0, after }`。警告 `NonFiniteSamples`。
- **試験の操作**（登録しない。`testing::stateful`）：1 次の IIR `test.iir1` v1（先読みの列を状態に持つ形・リンク・格子を引数で選べる・表に入れない wet と gain）と表の解析 `test.iir1_state` v1、試験用のエンジン（今の登録表 ＋ この 2 つ）、素朴な参照（全体を 1 標本ずつ流す）、表を解いた回数の数え（`solves`）。受け入れテストの網（E18・E25・E26・E35・E37〜E39・E41・E43・E44）は試験用のエンジンで回し、段 2 で `audio.eq` を登録すると同じ網に掛かる。
- **実行器の直し**：入れ子の流し解きの見積もり（`region_cost`）が流し解きごとに窓 3 つずつ潜って k 段で 3^k 回になっていたのを、（上流のノード, 長さ）の覚えで 1 度ずつにした。範囲の描画で描くノードが解いた結果（表）は描画の終わりまで持つ（`Presolved`）ので、見積もりでそのノードのあとも数え、描く間も入れ子で解いた上流の結果を数える。数えるのは（解析するノード, 申告の番号）の鍵ごとに 1 度だけで、流し解きの窓の中の見積もりは、計画の順で前の描くノードが先に解いてある表を解き直さず、数え直さない（入れ子ごとに数え直すと深さで倍々、窓の中で数え直すと 2 乗になる。見直しで見つけた。`tests/stateful.rs` の `nested_estimates_grow_linearly`（12 段で 1 段ごとの増えが一定）・`estimates_hold_the_tables`）。流す出力（`output_stream`）は解いた結果を呼び出しをまたいで持つので、窓の見積もりでは表を窓の頭から数える。`render_area` の描き直し（前の値なし・全体で）・範囲の描画の外れの道（`draw_miss`）・入力が範囲で描いた全体の値の道でも、解いた解析をこの描画の表に入れて引く（キャッシュの上限 0 の入れ子の鎖で、上流の表を 1 回の描画の中で 2 回解いていた）。描くチャンクのない範囲のノード（メタデータを写す操作で、形が入力 0 と同じ）は、申告した解析がこの描画の表にもキャッシュにもなければ、解かず核も作らない（表示の外だけを変える上流の手で、長い入力を流し直さない。そのときこのノードの警告は表示の経路に出ない。解析が手元にあれば核を作って警告を出す）。
- **実行器の時間**（試験の操作。1 次の IIR なので表の流しは実物の EQ より軽く、入れ子の道の重さを見る。trim → test.iir1 × k → 48 kHz ステレオの合成の源、M4 Max・release）：表示 16 秒の最初の描画は 5 分で 0.11・0.22・0.39・0.52 秒、60 分で 1.19・2.79・4.42・6.55 秒（k = 1〜4）、全体の流し（保存と同じ）は 5 分で 0.16・0.33・0.45・0.66 秒、60 分で 1.93・3.73・5.64・7.90 秒。源を読む回数は流し解きの数と同じだけ増える（`tests/stateful.rs` の `stateful_chain_timings`。`#[ignore]`）。
- **M18 への申し送り**：先読みの列を表の状態に持つと、リミッター（20 ms・96 kHz で 1,920 標本）では 60 分で 1 チャンネル約 40 MB になる。先読みの列は入力 [g, g + after) を読み直せば作り直せる（`Aligned` の逆写しの内）ので、M18 段 1 で「表に持たず読み直す」形を検討する。→ M18 段 1 で読み直す形にした（`Stateful::history`。§18.8 の段 1）。60 分・先読み 20 ms の表は 48 kHz で 0.17 MB、96 kHz で 0.34 MB（列を持つ形では 40.7 MB・162.4 MB。§18.8 の段 1 の試験の操作の状態 4 語で）。

### 18.2 届く範囲の型（M17 段 1）

`render/region.rs` の `Reach` に 3 つの型を足す。どれも保守的で、0 と長さで切る。

| 型 | 逆（核が読む区間） | 前（変わった範囲の写し） | 使う所 |
|---|---|---|---|
| `Prefix { after }` | [0, b + after) | [a − after, n) | 状態を運ぶ操作の `reach`（after は先読み。リミッターは先読み ＋ K ＋ V。§18.8） |
| `Aligned { grid, before, lead, after }` | [⌊(a − before)/grid⌋·grid − lead, b + after) | [a − after, n)（保守的） | 状態の表を使う核の `audio_reach`（grid = G。EQ・コンプは before = 0・lead = 0、リミッターは before = K ＋ V・lead = 先読み。lead は格子の境より前に読み直す過去の長さ（`Stateful::history` − after）。M18 段 3） |
| `Window { before, after, align }` | [⌊a/align⌋·align − before, ⌈b/align⌉·align + after) | [⌊(a − after)/align⌋·align, ⌈(b + before)/align⌉·align) | 出力のブロックを絶対位置 0 に揃える重なり保存の形（直線位相。align は FFT のブロック B） |

- 時間の写しは Identity（遅れはずらして補うので、時刻は変わらない）。
- 実行器も `audio_reach_is_sound` も頼みをチャンク（C）に揃えてから写すので、align・grid が C を割り切る値だけでは式の穴が見えない。段 1 の性質テストに、C を割り切らない・C より大きい値（3·4,096、2C）を足す。→ 段 1 で入れた（`render/region.rs`。どれも `frames` を持って [0, frames) で切り、grid・align の 0 は 1 とみなす。出力の位置ごとの素朴な依存の区間と比べる性質テスト `stateful_reaches_cover_the_dependencies`（grid・align に 1・3·4,096・C・2C）と、表の式の決まった値 `stateful_reaches_follow_the_table`）。試験の操作は格子を引数で選べるので、E18・E37 も C を割り切らない・C より大きい格子の核を照らす。
- B（直線位相の FFT のブロック）・K（リミッターの直す段のブロック）・V（その重なり）・G（状態の表の格子）は、それぞれ操作の版に凍結する別の値で、`AUDIO_CHUNK` の倍数であることに頼らない（§8.2(2)）。

### 18.3 聴きながら動かしたときと、長い音声の描けない間（M17 段 2・3）

再生の道は今のまま（Rust が描いた PCM を Web Audio で鳴らし、手のあと 60 ms 先から 10 ms の交差フェードで替える。替えは 150 ms に 1 回まで。ADR-177）。

- **点・曲線・スペクトルの見た目は常にすぐ**：点は手元で動き、曲線は描かずに求める口（`edit_eq_curve`。係数とデジタルの周波数応答を返す。描画を待たない）で追う。後のスペクトルはドラッグ中「前のスペクトル＋曲線」で描く（§18.4）。
- **音は M17 では正だけで作る**：
  - 手間（段の数 × フレームの数）が小さい音声は、手ごとに正で描き、NFR-11（エンジンの中 25 ms）を目指す。表の流しはチャンネルの数までしか並ばないので、境は段 2 で実物で測って決めた：推定（ns）= フレーム × (12 + 段 × (1.5 + 段 ÷ 16)) が 25 ms 以下（48 kHz で 1 段 38 秒・8 段 18.6 秒・24 段 6.2 秒・48 段 2.3 秒。§18.5）。今の 32 MiB の境（ADR-176 (2)）とは別に、手間で決める（どちらも満たすときだけ手ごとに正で描く）。
  - 手間が大きい音声は NFR-11 の対象外にする（レート変換の ADR-187、正規化の手前を動かしたときと同じ扱い）。**状態を運ぶノードより上流の手**（切り詰め・フェード・音量など）も、表を入力の全体に流し直すので同じく対象外になる。requirements.md の NFR-11 の注と ADR-176 (2) を段 3 で改訂する。
- **描けない間の表示と試聴**：今のフロントは、公開された表示の有効な区間に入っているチャンクしか取らない（`playback.ts` の `covered(view.valid, …)`）。表示の頼みは描きかけを止める（`Latest`）ので、長い音声で点を動かし続けると、新しい表示が出ないまま先読み（3 秒）が尽きて無音になる。そこで：
  - セッションは**最後に公開した rev の計画（文書と状態の表）を握り続け**、新しい手の流し解きが終わるまで、表示と試聴の先読みの頼みはその計画で描いて公開する（rev は古いまま。再生は途切れない）。
  - 流し解きは最新の手だけを裏で進め（新しい手が来たら止めて最新へ）、終わったら新しい rev を公開し、今の交差フェードで替える。
  - 正規化の手前を動かすときの今の振る舞いも段 3 で確かめ、同じ穴があれば同じ道に載せる。
  - 要る仕組み（どれも今の公開の口にない）：
    - **申告した解析を区切りで進め、キャッシュに入れるエンジンの口**（`Engine::presolve_step` のようなもの）。ノードの入力のポートを流して止めて続きから再開でき、解けた結果は実行器と同じ鍵（`analysis_fingerprint`。§12.2）でノードのキャッシュに入れる。結果は `run` とビット一致（E35 と同じ照らし方）。今の流し解きは描画の中の非公開の手続き（`render/audio.rs` の `presolve`）でしか起きない。
    - **裏の仕事の区切り**：セッションの描画は錠で順に行う（ADR-176・§12.12）ので、流し解きを錠の中で 1 回で行うと、その間は古い計画の表示・試聴も描けない。長い音声の計り（§12.12 の A16）と同じく、`work` の区切り（40 ms）で少しずつ進める。
    - **応えの約束**：表示の rev と頭の rev が違う応えを返してよく、フロントはそれを当てる（`edit_step`・`edit_view` の結果、`applyView`、保存していない変更の判定は頭の rev で見る）。波形の段と計りは表示の `samplesId` で引く。
    - 握り続ける古い計画の表とノードの値は、エディタの取り置きの `CacheLease` の extra に数える。
  - **段 3 で作ったもの**（2026-11-24。ADR-235。G1〜G4 は利用者が段 3 の計画で承認（すべて推奨））：
    - **エンジン**（`render/presolve.rs`）：`Engine::missing_solves`（出力に届くノードの申告した解析のうちキャッシュにないもの（上流から順）と、要るすべての鍵と大きさ）・`PresolveJob`（借用を持たない。`step(chunks)` は今の仕事の入力のポートを食べ終えた位置からチャンクの区間で流し、窓を描く側だけが中止を見て受け手には中止しない監視を渡す（受け手の状態は窓の境でしか止まらず、続きから流せる）。解けた結果はキャッシュと仕事の中の表に入れ、後ろの仕事の窓は前の結果で描く（入れ子に解かない）。入力に直結した申告も流して解く）。描画の中の流し解き（`presolve`）は同じ実装（`solve_port`・`finish_solving`）を全体 1 回で通る。結果は区切り方・中止によらず描画の中の流し解きとビット一致（`tests/presolve.rs`）。キャッシュの外の解析（`register_external_analysis`・`unregister_…`・`demote_…`：呼び手が握る結果。数えるが追い出さない。`clear` で外れる）、ポートの区間の見積もり（`EstimateSpec::port_area`）、流し解きの推定（`Analysis::solve_ns_per_frame`：既定 12、`audio.eq_state` は段 2 の式、`audio.loudness_gating` は実測の 12.2〜13.6 から 12.5）。
    - **セッション**（`editor::audio::solve`）：§12.12 の「流し解きの間」。仕事を rev でなく要る結果の鍵の列で見分けるので、表に効かない下流の手（gain・出力の形式）では続き、表に効く手では最新の手だけを最初から解く。
    - **応えとフロント**：表示の情報の `solving`（0〜1）。フロントは `solving` のある表示を頭より古いものとして当て（ドラッグの手元の値・切り詰めの枠・ループの試聴の追いかけ・計りの頼みをその表示から決めない）、波形・PCM・再生は当てる。新しい rev が来たら今の交差フェード。`solving` の間は、ドラッグ中でも手が止まって 150 ms で `work: true` を頼み、再生の先読みの頼みにも `work` を載せる（G2）。左下の札に「変更を反映しています… n%」（波形の札より先。G4）。
    - **ドラッグ中に描く区間（G3）**：今のまま（見えている区間 ＋ 再生の先読み、長い音声は 48 チャンクまで）を、流し解きの間は握る計画で描く。近似の道は入れない。
    - **正規化の手前**：調べたとおり同じ穴があった（上流の手ごとに錠の中でゲートの計りを入力の全体に流し直し、次の頼みが描きかけを止める）。申告した解析なら何でも同じ道に乗る作りにした（A24）。
    - **見直し**（新しいエージェント。重要 2・軽微 4、すべて直した）：保存の駐車で握る結果を数えず手ごとに空にし直していた、誤りが続くと「変更を反映しています」のまま知らせなかった、`feed` の誤り（上限など）で受け手が途中まで進んだまま続きを流していた、区切りの見積もりが仕事の境をまたいだ・窓 4 つ分だった、上流の結果を仕事の中に持っていなかった、下流の申告を足す手で上流の作りかけを捨てていた（§12.12 の「流し解きの間」・A26・A27）。
    - **手測り**（`long_tests.rs` の `sixty_minutes_eq_solves_in_the_background`。60 分・48 kHz ステレオの WAV、8 段の EQ、プール 2 スレッド・予算 2 GiB・release・M4 Max）：EQ を足す手は古い rev の表示を 1.6 ms で返し、区切り 116 回（1 回の最大 42.0 ms）・4.75 秒で解き終えた。ドラッグ中に引数を変える手は 0.4 ms で返し、113 回（最大 47.9 ms）・4.64 秒。錠の中で解いていたとき（段 1 の見積もりで約 2.4 秒の間、表示も試聴も止まる）より解き終えるまでは長いが、その間も表示と試聴が続く。
- **長い音声の近似の道は、触ってから決める**：段 2 で短い音声の反応を測り、段 5 で長い音声を触る。足りなければ「助走の近似の道」を後の段か次のマイルストーンで入れる。それでも足りなければ、ネイティブ（CoreAudio）の実時間の道を別のマイルストーンとして検討する（今は入れない）。→ 段 5 で触って決めた：**入れない**（リリース版で 60 分・8 バンドを触り、点のドラッグは引っかからず、離したあとの流し解きは 7〜8 秒。ドラッグの間と流し解きの間は「前 ＋ 曲線」のまま。docs/design.md の「段 5 で作ったもの」・ADR-237 (11)。段 9 の実測は NFR-20）。下の一覧は、入れることになったときのために残す。近似の道を入れるときに作るもの（今の実行器にはない。M13 段 1 並みの大きさ）：
  - 計画の印（音声の近似の段）と指紋。今のプレビューの段（§12.7）は画像のためのもので、音声は段 0 に落ちる。
  - 解析を申告しない近似の核の口。助走はチャンク k ごとに kC − W から流す（頼んだ区間によらず値が決まる）。W は時定数から決めて上限を置く（推測：20 Hz・Q 18 のベルは −100 dB まで 3〜4 秒、release 2.5 秒のコンプは数十秒）。コンプの初めの状態（最初の検出値から始める等）も決める。
  - 由来 `Approx`（キャッシュに入れない）。下流に解析を申告するノード（normalize など）があるときの落ち方。
  - 同じ rev のまま近似から正に替わったことをフロントに知らせる世代（`samplesId` を変えるか表示の世代を足す）と、そのときの交差フェード。
  - 近似の値から波形の段・計り・スペクトルを作るか（作るなら印を付けて公開し、正で作り直す）。エディタの受け入れの約束 A6〜A8 の文言を改める。
- **後の候補：状態の表の差分の流し解き**：上流の手で変わった位置の前の境までの表は使い回し、後ろだけ解き直す（`Prefix` の前の写しで後ろだけが変わるので成り立つ。末尾のフェードアウトの手などが速くなる）。

### 18.4 スペクトル（STFT。M17 段 4）

Rust の STFT を 1 つの源にする。

- **置き方**：式（窓・帯・量子化）は kura-engine の純粋な関数と式の識別子（`kura-spec/1`）で持ち、タイルはセッションの部品で作る（波形の段の `PeaksPatch` と同じ置き方）。`Analysis` には登録しない（値 → 結果の形に合わず、E1・E24〜26・E35 やゴールデンが掛かるため。ライブラリに残す要が出たら、そのとき解析にする）。表示だけなので版をまたいだ値の約束はしないが、エンジンの規則（`math`・`par_blocks`）には従う。
- **窓**：大きさは 2 の冪（44.1・48 kHz で 4,096、88.2・96 kHz で 8,192、のようにレートから丸める）、Hann、hop は 1/4。フレームは**中心の位置**で定義する（中心 = k·hop、頭の外は 0）。
- **低域**：4,096 点は 48 kHz で 1 ビン 11.7 Hz で、20〜100 Hz に約 7 本しかない。200 Hz より下は 16,384 点の窓にする多重解像度にし（2 つの窓は中心で揃える）、直流を除いてから窓をかける。
- **帯**：対数（1/48 オクターブ、20 Hz〜ナイキスト。48 kHz で約 491 帯）。帯の値は**帯に入るビンの平均のパワー（密度）**、ビンのない帯は隣のビンから補う。傾きの補正（例：4.5 dB/oct）は密度に対してかける。量子化は dB（例：0.5 dB 刻みの u8）。
- **チャンネル**：L・R・M・S・和（和は**チャンネルのパワーの和**）。
- **区間の平均**：dB ではなくパワーの領域で取る。長い区間（⌘A で 60 分など）の平均は裏の仕事（波形の段・計りと同じ `work` の区切り。進みと中止つき）で作り、計っている間は前の平均を薄く出す。
- **量と作り方**：60 分では 1 つの選び方で約 83 MB になるので、全体は作らない。区間のタイルを頼まれたら作り、LRU で持つ（エディタの取り置きの予算で数える）。窓はチャンクをまたぐので、部分の作り直しでは変わった区間の前後に（窓 − hop）を足す。
- **配信**：`kura://localhost/edit/{session}/…/spec/…`（architecture.md の表に段 4 で足す）。`/peaks` と同じく、ポートの指紋か表示の世代で引いて immutable にする。どのノードの入力・出力かを指せる（Pro-Q の「前・後」は、そのノードの入力と出力）。内部のポートを窓ごとに流す口は `stream_port`（`pub(super)`）があるので、公開の口にする。
- **値の出どころ**：正の値だけから作る（近似の道を入れたら、近似の値の STFT は作らないか、印を付けて正で作り直す）。
- **1 つの源から出すもの**：再生中のアナライザ、止まっているときのカーソルの位置・選んだ区間の平均と最大、前と後、スペクトログラム。後の候補の EQ マッチ・共振の候補も同じ源を使う（EQ マッチは文書に引数を書くだけにし、STFT を申告しない）。
- **ドラッグ中の後のスペクトル**：「前のスペクトル＋曲線」で即座に描き、描けた後のスペクトルが届いたら替える（EQ は線形で時間で変わらないので良い近似になる。表示のチャンネルとバンドのチャンネルが合うときだけ。コンプには使わない）。
- **アナライザの同期**：再生中は Web Audio の時刻 → 出力のフレーム → 時間の写し（`Plan::time_chain`・`TimeMap::back`。下流に trim・resample があれば EQ のノードのフレームとずれる）→ STFT のフレーム。止まっていれば選んだ区間の平均（なければカーソルの位置）。
- 自作の FFT（実数、基数 2 と 4、f64、`math` だけ）を足す。Vorbis・AAC の FFT はコーデックの値と一致させるためのものなので共有しない。
- **段 4 で作ったもの**（2026-11-24。ADR-236。S1〜S5 は利用者が段 4 の計画で承認（すべて推奨））：
  - **FFT**（`audio/fft.rs`）：実数 FFT（`RealFft`。長さは 4〜2^24 の 2 の冪、f64、回転の表は 1 度だけ作る、基数 4（基数 2 を 2 段まとめたもの）と最後の基数 2、`math` だけ）。定義どおりの DFT と 4,096 点まで 1e−12 × Σ|x| で照らし、65,536 点までエネルギー（Parseval）と正弦の位置、2 回でビット一致を確かめる。
  - **式 `kura-spec/1`**（`audio/spec.rs`。表示だけ。式を変えたら番号を上げる）：
    - 窓 N = 2^round(log2(レート × 4,096 / 48,000))（256〜16,384。整数で丸める）、周期 Hann、hop = N/4、フレーム j の中心 = j·hop（長さの外は 0。有限でない標本は 0）。窓ごとに直流（窓の中の長さの内の標本の平均）を引いてから窓をかける。
    - 上端が 200 Hz 以下の帯は 4N 点の窓で、長い窓は 4 の倍数のフレーム（中心 = 4k·hop）でだけとり、間のフレームはパワーを直線で補う（値は区切り方によらない）。
    - 値はパワー密度で窓の長さによらない：P_k = 2|X_k|² / Σw² × 3/N（N は短い窓。振幅 1 の正弦が短い窓のビンの中心で 0 dB、白色雑音は 200 Hz の境で段にならない（0.5 dB の内））。帯は 20 Hz × 2^(k/48) からナイキストまで（最後の帯はナイキストで切る。48 kHz で 491 帯）。帯の値は中心がその帯に入るビンの P の平均、ビンのない帯は帯の中心を挟む 2 つのビンの P を周波数で直線に補う。傾きの補正・dB の範囲・落ちる速さは画面の側（段 5）。
    - チャンネル：番号・M = (L+R)/2・S = (L−R)/2（ステレオだけ。複素スペクトルの和と差から）・和（各チャンネルのパワーの和）。
    - 量子化：u8 で dB = q/2 − 120（−120〜+7.5 dB、偶数への丸め、範囲の外は端で止める。P ≤ 0・NaN は 0）。
    - フレームは `par_blocks` で並べる（フレームの値はほかのフレームによらない）。チャンク（65,536 フレーム）ごとに、中心がそのチャンクに入るフレーム（チャンク ÷ hop 個）の u8 と、帯ごとの P の和（フレームの順）・最大（区間の平均の要約）を返す（`SpecParams::chunks`）。要る標本の区間は `needed_span`・`frames_span`（4 の倍数のフレームの中心の前後 2N）。
  - **内部のポートを流す口**（`render/port.rs`）：`Engine::stream_node_port`（ノードの入力 0・出力を区間で流す。`stream_port` を包み、確かめ・窓の描き方は `stream_audio` と同じ。量子化はかけない）・`Engine::port_fingerprint`・`Engine::missing_port_solves`。ポートに届く申告した解析がキャッシュにないときは流さずに `Unsupported`（錠の中で全体を解かない）。`Plan::node_port`（ノードの入力 0・出力のポート。見積もりの `port_area` に渡す）。見直し（新しいエージェント。gain → trim → fade → 外した gain → eq → resample → normalize → gain の鎖の各ポートを 7 つの区間で流して 336 回ビット一致）で、内部のポートの `port_area` の見積もりが窓の写しの間も持つポートの値を数え漏らしていた（EQ が鎖の頭のとき約 2 倍の不足）のと、`port_fingerprint` だけが別のエンジンの計画を断らなかったのを直し、区間ごとに新しいキャッシュで流して範囲の描画を通り窓の中で解析を解かないことを確かめるテストを足した。残る保守的な所：解析の届く範囲の走査（`missing_from`）は外したノードの入力 1 以降・キャッシュに当たるノードの上流もたどる（余計な仕事が増えるだけ。流して解けない申告がその位置にあると断り続けるが、今の登録表では起きない）。
  - **セッションと配信**：§12.12 の「スペクトル」。表示の頼みの `spec`（2 つまで）でタイルを作って公開の置き場（16 MiB の LRU）に置き、`/edit/{s}/spec/{key}/{ch}/{chunk}`（immutable。並びは共有のベクタ `kst1`）で配る。区間の平均は `edit_spec_average`。
  - **見直し**（新しいエージェント。重要 2・軽微 7・テストの抜け 6、すべて直した）：1 回の頼みのチャンクの数に上限がなく置き場からあふれると作り直しが終わらなかった（`max_chunks`。`pending` を置き場と照らす。平均の道はタイルを置かない）、文書の出力は申告した解析が手元にないとき錠の中で流し解いていた（`missing_solves` で断る）、一時の失敗を覚え続けた、その場の平均のあとに取り置きを数え直していなかった・確保の失敗で `settle` しなかった、作業領域の上限がなかった（`WORK_BYTES`）、連鎖の頭の入力を決め打ちしていた（`Plan::node_port`）、エンジンの区間の引き算のあふれ、操作中に上流を動かすと前も手ごとに作っていた（鍵が変わったポートは作らない）、配信の経路のテスト・表示の値から読む道・resample の写し・写したタイルの値・チャンクの番号の頭の 0。
  - **画面**（M17 段 5。正本は docs/design.md の「音声エディタのスペクトルとダイナミクス」の「段 5 で作ったもの」）：表示の頼みの `spec` は波形の面の制御（`WaveController.setSpec`）が手・再生・裏の仕事のすべての頼みに載せる（波形のときは載せない）。区間は再生中は再生の先読みの区間（チャンク揃え）、止まっていればカーソルと選択の始めのチャンク。並びは [後, 前]（Rust は頼みごとに作るチャンクを頼みの順に分け合うので、主に出す後を先に）。タイルの 404（置き場から追い出された）は表示を頼み直し、次の結果の `ready` で取り直す（止まっていても）。ほかの失敗は間を空けて取り直す。アナライザは鳴っている位置を応えの `spec[].map` でポートのフレームに写してタイルの列を出し、止まっていれば `edit_spec_average` を頼む（頼みとポートの鍵を覚え、表示の `specAverage` の状態と今の鍵を照らして頼み直す。点のドラッグの間は頼まず、離したら 1 回。前の鍵の頼みの応えは新しい組に入れない）。区間の平均を計っている間だけ（選択を外した・再生を始めた・頼みが失敗したらやめる）、波形の面の裏の仕事の理由（`setExtraWork('specAverage')`）にして `work: true` を頼み続ける。
  - **フロント**：`media.ts` の `editSpecUrl`、`features/editor/audio/specTiles.ts`（`kst1` の読み手と LRU）、`ipc/edit.ts` の `specAverageEdit`。画面は段 5。
  - **手測り**（release・M4 Max）：エンジンだけ（`audio::spec` の `chunk_timings`。3 スレッド・48 kHz ステレオの和）で 1 チャンク約 2.3 ms・8 チャンク約 18 ms。セッション（`long_tests.rs` の `sixty_minutes_spectrum`。60 分・48 kHz ステレオの WAV ＋ gain、和、プール 2 スレッド・予算 2 GiB）で、2 チャンクを添えた表示の手の応え 12.8〜13.2 ms、48 チャンクを裏の仕事で区切り 7 回・0.30 秒（1 回の最大 45 ms）、全体（⌘A）の平均を区切り約 370 回・16.0〜16.2 秒（1 チャンク約 6 ms。出力を流す分を含む）、そのあとの選び直し（両端を少し動かす）は区切り 2 回・83 ms（まとまりの要約を足す前は 16 秒）。
- **段 8 で作ったもの**（2026-12-03。ADR-240。P1〜P9 は利用者が段 8 の計画で承認（すべて推奨）。画面は docs/design.md の「スペクトログラム」の「段 8 で作ったもの」）：
  - **時間の縮小の段**（`kura-spec/1` に足したもの。式の番号は変えない：段 0 の値は段 4 と同じ）：段 l の 1 列は f_l = min(4^l, 1 チャンクのフレームの数) フレーム（48 kHz は 1・4・16・64、96 kHz は 1・4・16・32、192 kHz は 1・4・16。`levels_for`・`level_frames_for`）。列 i はチャンクのフレーム [i·f_l, (i+1)·f_l) の P（帯ごと）の**パワーの平均**を量子化したもの（f64 でフレームの順に足し、列のフレームの数で割る。ポートの最後のチャンクの尾の列は残りのフレームだけ）。列はチャンクの中で閉じるので値は区切り方によらず、いちばん粗い列は区間の平均の要約（和 ÷ フレームの数）を量子化したものと同じ。`SpecParams::chunks` が段 0 の u8 と一緒に返す（`SpecChunk.levels`）。
  - **置き場と配信**：置き場（`SpecStore`。16 MiB）はアナライザと分け合い（面はどちらか一方しか出ない）、鍵に段を足した (ポートの鍵, チャンネルの符号, 段, チャンク) で列を持つ。作る・覚える単位はどの段もチャンク。配信は `/edit/{s}/spec/{key}/{ch}/{段}/{番号}`（段 4 の `/{chunk}` を改めた。アナライザは段 0）で、段 l のタイル t はチャンク [t·f_l, (t+1)·f_l) の列を束ねた `kst1`（「1 列のフレーム数」に f_l。列の数は束ねたチャンクの列の和）。1 つでも欠けていれば 404。並びは共有のベクタ `tests/vectors/edit/spec_tile_levels.json`（段 4 の `spec_tile.json` は変えない）を Rust と TS で照らす。
  - **頼みと応え**（`audio::spectro`）：表示の頼みの `spectro`（`SpectroRequest`：ノード・前／後・チャンネルの選び方（分ける｜1 つ）・面の幅（CSS px）・作り始める所（再生位置か、止まっていればカーソル。出力のフレーム））。Rust は見えている区間（`visible`。なければ全体）を下流の写しでポートのフレームに写し（標本 x は中心が近いフレームの列、つまり x + hop/2 のチャンクに入る。フロントのタイルの割り方と同じ）、「1 画素に 1 列以上」の最も粗い段を選ぶ（`pick_level`：f_l·hop × 幅 ≤ 区間の標本）。頼む量（段 l 以上の列 × チャンネル）が置き場の半分（`SPECTRO_BYTES`。残りは前の鍵の列とアナライザのため）を超えれば 1 段ずつ粗くし、いちばん粗い段でも超えれば作り始める所から遠いタイルを切る。応えの表示の情報の `spectro`（`SpectroInfo`）：ポートのチャンネルの数・作るチャンネル（選べないチャンネルを頼めば空で、何も作らない。黙って別のチャンネルにしない）・鍵・レート・長さ・N・hop・帯の数・写しの区分・段・1 列のフレームの数（`perColumn`）・置き場にそろっているタイルの区間（`ready`）・`pending`・頼んだチャンクの数と、そのうちそろっている数（`wanted`・`built`。画面の n%）。
  - **作る順と量**：段 l のタイルを作り始める所に近い順に並べ、欠けたチャンクを続いたまとまり（`group_chunks` まで）ごとに作る。1 つのまとまりはポートを 1 回だけ流して要るチャンネルをすべて式に通し、段 l 以上の列を置き場に入れる（ズームアウトがすぐ描ける）。裏の仕事の頼みは区切りの締め切りで、波形の段・計りが残っていれば区切りを半分ずつ分け合う（`Limit::split`）。ほかの頼みは `INLINE_CHUNKS`（2 チャンク）まで。速さの見積もり（`Pace`）はアナライザと分ける（通すチャンネルの数が違う）。操作中は、前の頼みから鍵が変わったポートを作らない（画面は前の鍵の絵のまま）、区切りも分けない（波形の段・計りは操作中に進めない）。部分の作り直しは、アナライザと同じ鍵の移り（`Lineage`）で、変わった区間に掛からないチャンクの列を、タイルを作った鍵（新しいものから 4 つ。拡大して編集し、全体に戻したときに、頼んだチャンクの外の列を前の元から写すため）から写す。
  - **見直しで直した段 4 のもの**：操作中に作らない判定（`same_key`）がチャンネルを見ていなかった（同じポートの L と R で食い違う）のをポートごとに 1 回の判定にした。`wanted_chunks` の O(n²) を直した。`Lineage` の写しを置き場の全段に当てた。
  - **見直し**（コードだけを渡した新しいエージェント。重要 3・軽微 7・テストの抜け、すべて直した）：写しだけで作らない手が続くと、置き場がポートの形を覚える数（16）を超えて前の鍵の形が追い出され、`ready` のタイルが 404 になり続けた（写すときと `ready` を出すときに今の鍵の形を覚え直す。前の鍵の形は長さが違うことがあるので写さない）。鍵の移りが元を 1 つしか覚えず、拡大して編集したあと全体に戻すと全体を作り直した（元を 4 つまで覚える。値は全体の描画と同じ）。再生中に作り始める所が進むたびに表示の頼みが出続けた（チャンクの頭に丸める）。見えている窓の右端の半列のタイルをフロントだけが数え、前の鍵の絵が消えなかった（Rust の割り方を中心で揃えた）。外したノードを見ていると札が「出力」になった（出力に戻す）。チャンネルの選び方を替えた直後の古い応えを当てた（選び方と照らす）。下限を替えても埋めに使うほかの段と前の鍵の絵を塗り直さず、面を開くたびに同じ色で塗り直した。置き場の項目ごとの固定の量を数えていなかった（1 項目 160 バイトを足す）。操作中も区切りを半分に分けた。色を読めないときの代わりの色がトークンの値を写していた（黒から白への等分にした）。
  - **フロント**：`spectroLut.ts`（トークン `--spectro-0〜4` を 1×1 の canvas で RGBA に直し、下限 −60・−90・−120 dB から 0 dB へ 256 段の色の表を直線に補う。0 dB を超えたら最も明るい色）・`spectrogramController.ts`（React の外。今の段の `ready` のタイルだけを取り、色の表で塗って ImageBitmap の LRU に持つ。ポートの写しの区分ごとに `drawImage` で伸ばす。1 列は f_l·hop 標本の幅で、端はどの段もフレームの中心 ± hop/2 に揃える。今の段がない所は同じ鍵のほかの段、編集で鍵が替わったら前の鍵の絵をその写しで埋める。404 は表示を頼み直す。下限を替えたら手元で塗り直す）・`spectrogramModel.ts`（チャンネルの選び方・見るポート・段の名前・周波数の目盛り）。波形の面（`WaveController`）はスペクトログラムのとき、段の数をチャンネルの選び方で決め、PCM と見えている区間の波形の段を取らず（全体図の段だけ）、波形の線の代わりに周波数の目盛り・段の名前・選択の両端の線を描く。下に敷いた canvas は波形の面の描く時刻（`onRender`）に同じフレームで描く。
  - **手測り**（release・M4 Max。`long_tests.rs` の `sixty_minutes_spectrogram`。60 分・48 kHz ステレオの WAV、幅 1,200 px・プール 2 スレッド・予算 2 GiB）：全体は段 3（1 列 64 フレーム。タイル 42 枚・2,637 チャンク）で、最初の頼みの手の応えは 13.8〜14.3 ms（2 チャンクを添える）。裏の仕事で全体を作るのに、分けて（L・R）区切り 377〜383 回・16.8〜17.2 秒（最初のタイルまで 0.40〜0.42 秒）、和は 16.0〜16.4 秒（分ける／和 1.04〜1.08。ポートを 1 回だけ流すので、チャンネルを足す手間は小さい）。gain の手（14.3〜14.6 ms）のあとは、波形の段・計りと区切りを分け合って、波形の段 1.9〜2.1 秒・計り 11.0〜11.8 秒・スペクトログラム 23.4〜24.1 秒。1 回の区切りの最大は 46〜60 ms（4 回のうち 1 回目だけ、1 度 96.5 ms。再現しなかった）。頭のフェードを 1 チャンクから 2 チャンクにすると、作り直すのは 3 チャンク（ほかは前の鍵から写す）・0.02 秒。拡大（90 チャンク・1,500 px。窓の右端の半列のチャンクを足して 91）は段 0 で区切り 13〜15 回・0.58〜0.61 秒、半分のパン（操作中の手の応え 13.4〜13.8 ms）のあと 7 回・0.28〜0.29 秒。extra の最大 34.2 MiB（70 MiB の内）。見直しの直しのあとの 4 回目も同じ程度。

### 18.5 `audio.eq` v1（M17 段 2）

1 つの操作にバンドの列（最大 24。段の数の上限も置く）。新しい引数の型 `EqBands`。

| 型 | 周波数 | 利得 | Q | 傾き |
|---|---|---|---|---|
| ベル | ○ | ○ | ○ | — |
| ローシェルフ・ハイシェルフ | ○ | ○ | ○（肩の形） | — |
| ローカット・ハイカット | ○ | — | — | ○（6〜96 dB/oct） |
| ノッチ | ○ | — | ○ | — |
| バンドパス | ○ | — | ○ | — |
| チルト | ○（中心） | ○ | — | — |

- どのバンドもチャンネル（すべて｜L｜R｜M｜S。「すべて」はチャンネルの数によらずどのチャンネルにも当てる）とオン／オフを持つ。全体に位相（`phase`：最小｜直線。§18.6）と出力の利得を持つ。
- 型を足すときは、操作の版を上げて旧版からは何もしない `migrate` にする（版の解決・「新しすぎる版」の判定・レシピの `requires` は（操作, 版）で見るため。版を上げずに値を足すと、古い Kura が誤って断る・誤って通す）。
- **推論での扱い**（一括で形の違う素材に当たるため、凍結する）：
  - 周波数がナイキスト以上：ローカット・バンドパスは断る（帯の外を削るので、全部を削る指定になり意図が分からない）。ハイカット・ノッチは外して警告（外しても意図と同じ）。ベル・シェルフ・チルトは周波数を 0.49 × レートに止めて警告。
  - モノラル：S のバンドは外して警告し、L・R・M はそのチャンネルに当てる。
  - 3 チャンネル以上：L・R は 1・2 チャンネル目、M・S のバンドは外して警告。
- **式**：ベル・LP・HP・バンドパスは Vicanek "Matched Second Order Digital Filters"（2016）のアナログに合わせた 2 次。シェルフ・チルトはこの論文の範囲外なので、ナイキストの利得を指定する設計（Orfanidis）などを段 2 で選ぶ。カットは Butterworth の 2 次の段を重ねて 6〜96 dB/oct（奇数次は 1 次を足す）。式は `math` だけで書く。極端な Q・ナイキストに近い周波数・根の中が負になる設定の扱いも凍結の範囲に入れる。
- **形**：M18 のダイナミック EQ（係数を時間で替える）を見込んで、DF-I か TPT の SVF から段 2 で選ぶ。状態の持ち方・縦続の順（列の順）も凍結し、バンドの間は f64 のまま運んで最後に 1 回だけ f32 にする。ここが合っていれば、M18 で v2 を足したときに v1 の実装を消せる（動きのないバンドで v1 とビット単位で同じになるとき）。
- **照らす相手**：実装の正しさは「係数から求めたデジタルの応答」と正弦の掃引で ±0.05 dB。アナログの原型との差は別の上限（例：0.9 × ナイキストまで ±0.5 dB）で書く。
- `edit_eq_curve`：曲線の式は Rust だけに置き、TypeScript は返った点を描くだけ（architecture.md の IPC の一覧に段 2 で足す）。
- **段 2 で決めて作ったもの**（2026-11-24。ADR-234。`ops/audio/eq.rs`・`audio/biquad.rs`・`analysis/audio/eq_state.rs`）：
  - **引数（凍結）**：`bands`（`ParamKind::EqBands`。24 個まで。各バンドは `type`（`bell`・`lowShelf`・`highShelf`・`lowCut`・`highCut`・`notch`・`bandPass`・`tilt`）・`freq`（10〜30,000 Hz）・`gainDb`（−30〜+30。ベル・シェルフ・チルト）・`q`（0.1〜40。シェルフは 0.1〜4。既定 0.7071）・`slope`（6・12・18・24・36・48・72・96 dB/oct。既定 12）・`channel`（`all`・`left`・`right`・`mid`・`side`）・`enabled`）・`phase`（`minimum`・`linear`。直線位相は段 7 で通した（§18.6 の「段 7 で作ったもの」）。段 6 までの Kura は `linear` を推論で断るので、直線位相の文書を古い Kura で開くと「まだ使えません」の指摘になる）・`gainDb`（出力の利得 −30〜+30）。2 次の段の数（カットは傾き ÷ 12 段、6 dB/oct の奇数倍は 1 次の段を 1 段）は 48 まで（段 1 の実測で 60 分のステレオの表に約 27 秒）。範囲は読み込み（`check_ranges`）で断る。
  - **推論の扱い（凍結）**：上の箇条のとおり。加えて、ナイキスト未満でも 0.49 × レートを超える周波数は止めて警告する。オフのバンドと 0 dB のベル・シェルフ・チルトは段を作らない。段が残らなければ状態の表を申告せず、出力の利得だけの核（0 dB なら `Identity`）。警告は `BandDropped`（外した）・`FrequencyClamped`（止めた）・`NonFiniteSamples`。
  - **式（凍結。`audio::biquad`）**：極はインパルス不変。ベル・ローパス・ハイパス・バンドパスは Vicanek（2016）の 4.1〜4.4 の条件（ベルの極は Q·√G）。ノッチは同じ極とちょうど中心の零点（直流の利得 1）。シェルフはアナログの原型（RBJ と同じ 2 次、A = 10^{dB/40}、肩の Q）の極をインパルス不変で写し、分子は直流を合わせたうえで、決まった 48 点の対数の格子（10 Hz〜0.95 × ナイキスト）の相対誤差の最小二乗（根が負になる設定は直流・ナイキスト・中心の 3 点で合わせ、それでも作れなければ E = (b0 − b2)² を 0 で止める＝零点が単位円の上に来て、直流とナイキストは保つ）。原型の極の周波数（ハイシェルフの持ち上げ・ローシェルフの下げは ω0·√A・ω0/√A で ω0 より上）が 0.9π を超えたら 0.9π に止め、極の Q を (0.9π / 原型の極)² 倍にする（止めないとインパルス不変の写しで折り返し、止めるだけだと鋭い共振が残って帯の中で 10〜18 dB 持ち上がる）。チルトは 1 次（中心 0 dB・低域 −T/2・高域 +T/2。直流とナイキストで合わせる）。カットは Butterworth の 2 次（Q_k = 1/(2cos θ_k)、θ_k = (2k − 1 + N mod 2)π/(2N)。奇数次は kπ/N）を Vicanek のローパス・ハイパスで重ね、奇数次は最後に 1 次の段（極 e^{−ω0}、直流とナイキストで合わせる）。
  - **数値の形（凍結。見直しで直した）**：極が 1 に近い（低い周波数・高いレート）と、式 25 の分母を A0φ0 + A1φ1 + A2φ2 で足すと A1φ1 と A2φ2 が打ち消し合い、4.3 の R1 − R2·φ1 も桁落ちする（直す前は 48 kHz・11 Hz・Q 36 のバンドパスの中心が +3.2 dB、768 kHz・10 Hz・Q 40 で +45 dB）。そこで、1 + a1 + a2・1 − a1 + a2・|A(e^{iω})|² を極の対の積の形（1 − r は expm1、複素の対は (1−r)² + 4r·sin²(…)）で求め、バンドパスとベルの B は 4.3・4.4 の条件を閉じた形に解いたもの（バンドパス：B2 = (X − 4r)(X + 4r)/4・B1 = D·((1−a1+a2) + X·φ0)、ベル：B1 = G²A1 + (1 − G²)A0(φ0/φ1)²、式 29 の (b0 − b2)² を大きな項の打ち消しなしで。X = (1+a1+a2)/φ1、D・X − 4r は S = sin²(ω0/2) − sin²(θ/2) を打ち消しなしで求めたものから。実の対（q > 1）は θ を虚数とみて sin²(θ/2) = −sinh²(…) で同じ式）を使う（式はソースの冒頭と各関数）。バンドパスで B1 < 0（中心の極値を作れない）なら B1 = 0 として中心の利得だけを合わせる（今の式では高い精度の格子で起きないが、守りとして残す）。シェルフの最小二乗は、未知数を φ1・φ1² の係数にして 2 列の QR（修正 Gram–Schmidt）で解く（φ1・φ2 のままの正規方程式は、レートが高く周波数が低いと 2 列がほぼ平行になり、384 kHz・10 Hz・−1 dB のシェルフが帯の全体で −11 dB になっていた）。曲線の振幅は H(e^{iω}) を複素数で求め、−300 dB で止める（ノッチの中心で −∞ にしない）。
  - **照らしの上限（テストで確かめる）**：ナイキストよりずっと下（中心 ≤ 0.025 × レート、0.05 × レートまで、44.1〜768 kHz・10 Hz から、原型が −60 dB より深い所は見ない）では、アナログの原型との差がベル・ローパス・ハイパス・バンドパス・ノッチ・カット 0.05 dB 以内、シェルフ 0.1 dB 以内、チルト 0.2 dB 以内（+30 dB の 1 次）。合わせた点：ベル・バンドパスの中心は 1e-4・1e-5 dB 以内で極値、ローパス・ハイパスの中心は Q の 1e-6 以内、直流は 1e-5 dB 以内（丸めた係数の 1 + a1 + a2 と極の対の積の形の差。768 kHz・10 Hz で相対 5e-8）、カットの切れ目は −3.01 dB（奇数次はナイキストよりずっと下で）。シェルフ（44.1〜96 kHz・0.9 × ナイキストまで）は、中心が 0.1 × レート以下なら 1.1 dB 以内、それより上では原型より 3.6 dB を超えて持ち上げない（細かく探した最大 +3.50 dB。届かない分は ±30 dB・Q 2〜4 のナイキストの近くで最大 −10.8 dB）。
  - **形（凍結）**：DF-I（段ごとに x1・x2・y1・y2 の f64、`y = b0·x + b1·x1 + b2·x2 − a1·y1 − a2·y2` の順）。標本が外・段が内で、縦続はバンドの列の順（カットは Butterworth の段の順）。M/S のバンドは L/R と M/S の領域が替わる所でだけ変換（M = (L+R)·0.5、S = (L−R)·0.5、戻しは L = M+S、R = M−S）、「すべて」は L/R の領域で各チャンネルに。M/S のバンドがあれば 2 チャンネルを 1 組で流す。出力の利得は最後に f64 で掛けて 1 回だけ f32 にする。状態は `audio.eq_state` v1（内部用。引数は段を作るバンドの列だけで、出力の利得・位相・オフや 0 dB のバンドは入れない）の表で、格子は `STATE_GRID`。
  - **照らし**：例のすべてで、1 標本ずつ順に流す素朴な参照とビット一致（`ops::audio::eq` の `examples_match_the_reference`、E26 の対の表）。正弦の掃引で係数から求めたデジタルの応答と ±0.05 dB（各型・端の周波数）。式 25 の振幅が複素数で求めた応答と合い、極は単位円の中・零点は最小位相（44.1〜768 kHz）、アナログの原型との差は上の上限のとおり（`audio::biquad` のテスト）。推論の扱いのチャンネルの行き先は `resolve` を直に確かめる。
  - **曲線**：`ops::audio::eq::curve`（推論を通したバンドごとの段の振幅の和と、合成＝全バンドの和 ＋ 出力の利得。チャンネルは分けない。直線位相の合成は実際の FIR の応答で、`fir` を添える。§18.6）と IPC `edit_eq_curve`（kura-core の `editor::audio::eq_curve`。20 Hz〜ナイキストの対数の格子、2〜2,048 点）。
  - **サブノーマル（F5。利用者が実測を見て決めた）**：「格子をまたぐとき |状態| < 2⁻¹⁰⁰⁰ を 0 にする」規則は v1 に入れない。`tests/stateful.rs` の `eq_subnormal_timings`（`EqMachine` を直に、48 kHz モノラル 600 秒、「信号 2 秒のあと無音」「ずっと信号」「ずっと無音」）で、速く減る EQ（30 Hz の 48 dB/oct のローカット・100 Hz と 1 kHz のベル・10 kHz の 24 dB/oct のハイカット）は信号が止まって約 7 秒（格子 5）から最後まで状態がサブノーマルに残り続けた（零入力のリミットサイクル。0 にならない）。遅い極を頭に置いた EQ（20 Hz・Q 18 のベル）は約 400 秒（格子 295）から。標本あたりの時間は、Apple Silicon（M4 Max）で差なし（11.3 ns と 11.3 ns）、x86_64（CI の AMD EPYC 9V74、run 45358560332 の `measure`）でサブノーマルの格子 58.3 ns・ほか 36.0 ns（速く減る EQ）、73.2 ns・48.2 ns（遅い極）と約 1.5〜1.6 倍。出力の f32 はどちらでも 0 で、アプリは Apple Silicon だけ、テストの例は短いので、x86_64 の Linux の CI の時間にもほぼ効かない。M18 の包絡線で同じ形が出たら、そこで測り直す。CI は手で起こすときに `-f measure=<#[ignore] のテストの名前>` で x86_64 の release の測りを回せる。
  - **手ごとに正で描く境（F6。利用者が実測を見て決めた。使う仕組みは段 3）**：48 kHz ステレオの音声に `audio.eq` をかけ、バンドの利得を 1 手変えたときの全体の表示（短い音声のエディタの道。手ごとに状態の表を入力の全体に流し直す）の時間を測った（`tests/stateful.rs` の `eq_step_timings`。M4 Max・release・プール 3 スレッド＝NFR-11 の判定の条件、中央値 5 回、ms）：

    | 長さ | 1 段 | 8 段 | 24 段 | 48 段 | 8 段・M/S |
    |---|---|---|---|---|---|
    | 5 秒 | 3.1 | 6.3 | 18.7 | 47.0 | 10.1 |
    | 10 秒 | 6.1 | 12.2 | 37.3 | 93.0 | 19.9 |
    | 20 秒 | 12.3 | 24.3 | 73.4 | 191.1 | 38.4 |
    | 40 秒 | 24.6 | 48.2 | 147.1 | 371.3 | 77.7 |

    フレームあたり 1 段 12.8・8 段 25.1・24 段 76.7・48 段 193 ns（段が多いほど 1 段あたりも重い。段 1 の DF-I の実測と同じ傾き）。境は「推定（ns）= フレーム × (12 + 段 × (1.5 + 段 ÷ 16)) が 25 ms 以下」（段は状態を運ぶノードの 2 次の段の数。M/S の組（幅 2）は段を 2 倍に数え、鎖ではノードごとの推定を足す）。48 kHz で 1 段 38 秒・8 段 18.6 秒・24 段 6.2 秒・48 段 2.3 秒・M/S の 8 段 10 秒で、どれも実測で 19〜24 ms。今の 32 MiB の境とどちらも満たすときだけ手ごとに正で描く。代案の「フレーム × (段 + 4) ≤ 2²²」（8 段 7.3 秒）は短すぎるので採らなかった。
- **v2（M18 段 4。ADR-246）**：ベル・シェルフのバンドに入れ子の `dynamic`（ダイナミック EQ。式・値・状態の表は §18.8 の「段 4 で作ったもの」）。引数の型は `ParamKind::EqBands { dynamic }`。偽の所（コンプのサイドチェーン・`audio.eq_state` v1・`test.dyn`）では `dynamic` を範囲の外にし、凍結した v1 の契約に新しい項目を通さない。偽の所は `"dynamic": null` も断り、真の所は `null` を動きなしとして読む。動きのないバンドの正規の形と値は v1 と同じなので、v1 の実装は消して `migrate(1)` は引数を変えない（v1 の 20 例は v2 でダイジェストが同じ。`goldens/audio.eq/v1.jsonl` を移して描いても一致する）。ただし `dynamic` の項目（`null` も）を持つ v1 のバンドは移さない（v1 は知らない項目として断っていた。`UnknownVersion`）。有効な動き（オン・ベル／シェルフ・幅 ≠ 0）のあるバンドは 0 dB でも段を作る。直線位相との組は `BadParams` で断る。

### 18.6 直線位相（M17 段 7）

`audio.eq` の `phase` が直線のとき。

- 目標の振幅から FIR を作る（周波数の標本化＋窓）。長さ L は最も低い周波数と帯域（Q・傾き）から決め、上限を置く。20 Hz・Q 10 のノッチは 48 kHz で数万タップになり、上限で切ると低域の形が目標からずれるので、曲線は目標ではなく実際の FIR の応答を返す。
- L は奇数（I 型）にし、遅れ D = (L − 1)/2 を整数でずらして消す。入力の外は 0、長さは変えない。
- FFT の畳み込みは**重なり保存**で、出力のブロック（長さ B）を絶対位置 0 に結び、FFT と B を版に凍結する。出力のブロック [jB, (j+1)B) の値は、丸めまで含めると入力の窓 [jB − D, (j+1)B + D) の全体に依るので、`reach`・`audio_reach` は `Window { before: D, after: D, align: B }`（§18.2）。状態がないので表は要らない（E26 の `EMPTY_PLAN` に載せる）。FFT の作業列は `work_bytes` に申告する。
- 性能（推測）：6 万タップ級で 1 標本・1 チャンネルあたり数十 ns、5 分のステレオで 1 パス 1 秒以上。NFR-11 の対象外にし（動かしている間は古い音。§18.3 の描けない間の道に載る）、前のリンギングは表示で知らせる。
- M18 のダイナミック EQ との組み合わせは断る。
- **段 7 で決めて作ったもの**（2026-11-27。ADR-239。計画の決めごと P1〜P9 は利用者が承認（すべて推奨。P3 の β・C は測った値を見て承認）。`audio/fft.rs` の逆変換・`audio/fir.rs`・`ops/audio/eq_linear.rs`）：
  - **版（P1）**：`audio.eq` v1 のまま直線位相を通す。v1 の直線位相は推論で必ず断っていたので、描けた出力も保存も 1 つもなく、変わる出力がない（§8.4 を破らない）。v2 は M18 のダイナミック EQ に取ってある。推論（`resolve`）は位相によらず同じで、推論を通したバンドに帯域を持たせた（ベル・ノッチ・バンドパス・シェルフは f/Q、カットは f/(傾き/12 × 0.7)、チルトは 2f。止めた周波数で）。
  - **長さの梯子（P2。凍結）**：L = 2^k + 1（k = 8〜16）、FFT の長さ N = 2^(k+1)、出力のブロック B = 2^k、遅れ D = 2^(k−1)。B はチャンク（2^16）を割り切るので、ブロックがチャンクをまたがない。k は最も狭い帯域 bw から L ≥ C·rate/bw を満たす最小のもの（C = 16）で、2^16 + 1 を超えるなら 16 に止めて「上限に届いた」（`capped`）とする。上限は 48 kHz で D 最大 0.68 秒（前のリンギングの最大）。
  - **設計（P3。凍結）**：目標の振幅（零位相。各バンドの段の振幅 √|H|² を列の順に掛けたもの × 出力の利得）を N × 4 の格子のビン 0〜len/2 で標本化し（cos ω・sin ω・cos 2ω・sin 2ω は回転の表と同じ値を渡す `Section::power_cs`。`power` はそれを呼ぶ形にしてビットを保った）、偶の実の列の逆変換（`RealFft::inverse`。共役の形で順変換を使い回す。順変換の値は変えない）で零位相のインパルス h0 を作り、|m| ≤ D に Kaiser の窓（β = 4。I0 は resample のものを共有）を掛けて切る。h[m] と h[−m] は正の側の値だけを使うのでビットまで同じ。重なり保存の H は h を円周の 0 を中心に長さ N に置いた順変換の実部。測り（`audio/fir.rs` の `measure`）：β 4・C 16 で、上限に届かないバンドの目標との差は −30 dB より上で 0.07 dB 以内、上限に届く 100 Hz・Q 10 のノッチで 0.072 dB、30 Hz・48 dB/oct のローカットで 0.116 dB。1 kHz・Q 4 のノッチの深さは −27 dB。設計は最長 15 ms（release・k = 16）。
  - **チャンネル（P4）**：M/S のバンドがあるステレオは、領域を替える T = [[½,½],[½,−½]] と T⁻¹ = [[1,1],[1,−1]] を含めて、バンドの列の順にビンごとの 2×2 の実の行列を左から掛けて 4 本の FIR（出力 c = Σ_i h_ci ∗ 入力 i。組の幅 2）を作る（M のバンドは [[(a+1)/2, (a−1)/2], [(a−1)/2, (a+1)/2]]、S のバンドは [[(1+a)/2, (1−a)/2], [(1−a)/2, (1+a)/2]]。成分がすべて 0 の FIR は設計しない）。ほかはチャンネルごとに、当てるバンドの並びが同じなら同じ FIR を分け合い、どのバンドも当たらないチャンネルは FIR を作らず出力の利得だけを掛ける（最小位相と同じ値。0 dB なら入力のビットのまま）。遅れはどれも同じ D。
  - **核（凍結）**：重なり保存。出力のブロック j（[jB, (j+1)B)。絶対位置 0 に結ぶ）は入力の窓 [jB − D, (j+1)B + D)（長さ N。0 より前と長さの外は 0）を順変換して H を掛け（幅 2 は Y_c = Σ_i H_ci·X_i）、逆変換した [D, D + B) を f32 にする。ブロックの値は j だけで決まるので、区間の切り方によらず同じ値（E18）。組ごとに最後に描いたブロックを覚え（値に効かない。錠は計算の間は持たない）、組を一度に描く口はブロックごとに組の全チャンネルへ写す。**設計の覚え**：設計は引数・レート・チャンネルだけで決まる純粋な関数なので、新しいものから 4 つ・合わせて 16 MiB までをプロセスで覚える（`eq_linear::designed`。値に効かない。予算の外）。範囲の描画の値はキャッシュに残らず、表示・先読み・スペクトル・試聴・握る計画の頼みのたびに核を作り直すため（設計は release で k = 12・14・16 の FIR 1 本が 0.7・2.6・11〜13 ms、M/S の 4 本が 1.4・6.7・30〜34 ms）。`reach`・`audio_reach` は `Window { before: D, after: D, align: B }`。状態の表は申告しない（E26 の `EMPTY_PLAN` に直線位相の例 9 つ）。`work_bytes` は仕事ごとに入力の窓（f32 と f64）・スペクトル・逆変換・FFT の作業列・ブロックの出力、共有に H・FFT の表・覚え・設計の一時の領域。
  - **有限でない標本（P5。凍結）**：窓の中で 0 として通し、その位置の出力は元の値（周りに広げない）。直線位相では `NonFiniteSamples` を警告しない（状態の表がなく、範囲の描画で入力の全体を知れないため。核と `apply` の警告をそろえる）。
  - **曲線（P6）**：`curve` の合成は、全バンドの目標（チャンネルは分けない）に出力の利得を掛けた FIR の実際の応答（h を設計の格子の長さ 4N に置いた順変換を周波数で直線に補う。2N では上限に届いたノッチの裾で 0.03 dB を超えた）。バンドごとの曲線は目標のまま。`edit_eq_curve` の応えに `fir { taps, delayFrames, capped }`（最小位相・段がないときは null）。インパルスの応答の DTFT と ±0.02 dB（−30 dB より上）。
  - **重い核の門（P7）**：漸進描画は入れない。`Op::kernel_ns_per_frame`（核の描く重さ）と `Op::kernel_setup_ns`（核を作る固定の時間。前計算を覚えていれば 0）を足し（どちらも既定 0）、直線位相はチャンネル × 8 ns × (1 + 0.4 × max(0, k − 12)) と、設計の覚えになければ 100 ns × 2^k × (1 + FIR の本数) を申告する（`tests/stateful.rs` の `eq_linear_step_timings` と `eq_linear_design_timings`：48 kHz ステレオ 20 秒の 1 手から設計の時間を引くと、チャンネルあたり 7.1〜7.7 ns（k ≤ 12。「すべて」も M/S の組も）・12.6〜13.8 ns（k = 14）・17.8〜23 ns（k = 16）。M4 Max・release・3 スレッド）。`Engine::kernel_render_ns` は範囲の描画と同じ後ろからの走査（キャッシュに当たるノードで止める。短い音声で全体を描いたあとの下流の手は EQ がキャッシュに当たるので重くない）で、表示の範囲を描く推定（固定の時間 ＋ フレームの分）を出す。エディタは推定が 25 ms を超え、握る計画（§18.3）が使えるとき、**操作中の手の頼みだけ**握る計画で描く（古い rev・`solving`。フロントは変えない）。裏の仕事の頼み（ドラッグ中でも止まって 150 ms）と手が止まった頼みは今の計画を錠の中で描く。60 分の手測り（`long_tests.rs` の `sixty_minutes_linear_eq`。48 kHz ステレオ・48 チャンクの区間・65,537 タップ・release・2 スレッド）：ドラッグ中の手 0.2 ms（設計の覚えに当たる。覚えの前は 11 ms）、止まった描画 211〜214 ms。
  - **照らし**：直線位相の例のすべてで、出力が設計した FIR の時間領域の素直な畳み込みと合う（位置 0・D・B±1・C±1・終わりと散らした点）。M のバンドは中央（L = R）だけに、S のバンドは横（L = −R）だけに当たる。正弦の定常の振幅が目標と ±0.1 dB（上限に届かない各型）。段がない引数は位相によらず同じ値。設計は 2 回でビット一致。E18・E26・E37（`Window`）・ランダムな鎖（3 回に 1 回は直線位相。乱数の列は変えず、帯域を広げて FIR を短く）。ゴールデンは 9 行を追記（L だけのバンド・M/S の組と有限でない標本を含む）。`mem_smoke` の `wav-eq-linear-wav`（M/S・65,537 タップ）で通しの実測 50.4 MiB（見積もり 63.8 MiB）。
  - **見直し**（コードだけを渡した新しいエージェント）：不具合はなし。M/S の組で組を一度に描く口がチャンネルごとにブロックを描き直していた（FFT が 2 倍）・有限でない標本の元の値を伸びる列に溜めていた・設計が核を作るたびに走り、見込みにも入っていなかった・どのバンドも当たらないチャンネルにも利得だけの FIR を畳み込んでいた（0 dB でも入力のビットのまま出ない）・曲線の頼みがドラッグの間に積もった・一言がレートの分からない間に前の値を出した、を直した（どれも凍結の前で、ゴールデンの既存の行は変わらない）。試聴の計画（一時的に外して聞く）は重い核の門を通らない（外していない直線位相の EQ の上流を操作中に動かすと錠の中で描く。まれなので残す）。
  - **画面（P9）**：右パネルの位相の欄（最小｜直線）と、直線位相のときの前のリンギング・上限の一言（docs/design.md「音声エディタのスペクトルとダイナミクス」の右パネル）。足すイコライザ（ダブルクリック・山から）は最小位相のまま。

### 18.7 試聴だけの重ね（M17 段 6）

文書に入れず、取り消しの外で、**音だけに効く**「重ね」をセッションに持つ（表示・波形・アナライザは文書の値のまま）。画面（ソロ・一時的に外して聞く・音量を合わせて聞く）は design.md。

- **識別子**：表示の `samplesId`（文書の出力の指紋。今のまま）と、鳴らす音の識別子 `auditionId`（試聴の計画の出力の指紋。重ねがなければ `samplesId` と同じ）を分ける。`auditionId` が `samplesId` と違う間、再生は試聴の PCM（`/edit/{s}/audition/{auditionId}/pcm/{a}-{b}`、デコーダ `kura-edit/1:{auditionId}`）を、波形の拡大とは別の表に取る（フロントの `PcmFeed`）。`samplesId` はラウドネスの結果を覚える鍵で、計りかけを捨てる判定にも使うので、重ねで変えると計りが「計っています…」に戻ってしまう。
- **計画**：セッションは表示の計画とは別に試聴の計画を持つ（ドラッグの仮の値と同時に使える）。長い音声では §18.3 の描けない間の道に載る。表示の計画と試聴の計画の両方に流し解きが要るときは、試聴の計画を先に進める（聞こえる音を先に替える）。
- **音量を合わせる**：比べる音（元と編集後、外した音と外さない音）のラウドネスを計り、大きいほうを下げる（上げない。0 dBFS を超えないため）。長い音声で計り直している間は前の利得のまま。
- **段 6 で作ったもの**（2026-11-25。ADR-238。計画の決めごと P1〜P10 は利用者が承認（すべて推奨）。docs/design.md「試聴だけの重ね」の「段 6 で作ったもの」）：
  - **一時的に外して聞く**（`audio/audition.rs`）：表示の頼みの `audition { bypass, spans }` で、頭の文書（仮の値を含む）の写しのそのノードを外した計画（`compile_without`。切り詰めの道具の写しと分け合う）を (rev, ノード) で作る。外したノードの指紋は入力 0 の指紋なので、外したノードの引数を変えても `auditionId` は変わらない。表示を描いたあと、短い音声は全体・長い音声は `spans`（再生の先読み）を、試聴用の前回の表示（表示の `st.view` とは別）を土台に描き、id で引ける置き場（今と直前）に公開する。応えの `audition { node, phase: ready|solving|unavailable, valid, loudness }`。文書にないノード・外すと出力の形（レート・チャンネル数・長さ）が変わるノード・外すと計画を作れない文書は `unavailable`、もう外してあるノードは表示と同じ音。頼みに試聴がなくなったら試聴の状態と公開した値を片付ける（配信は 404）。
  - **試聴の流し解き**：試聴の計画に重い流し解きが要るとき（表示と同じ境：推定 25 ms か長い音声）は、試聴の `SolveRun` を別に持ち、裏の仕事の区切りの締め切りを表示より先に渡す（`advance_run(plan, run)` を表示と分け合う）。**試聴の握る計画は持たない**（握る古い計画は表示の 1 つだけ）：解き終えるまでは `auditionId` を `samplesId` にして外していない音を鳴らし（`phase: solving`）、外したまま上流を直すと解き終えるまで外していない音が一時的に聞こえる。解いた結果と試聴の計画が要る解析はキャッシュに外の解析として握る（表示の描画に追い出されない。表示の握る計画と重なるものは外さない。保存の駐車のあとも入れ直す）。
  - **キャッシュと予算**：確保（`CacheLease`）は 1 つのまま。試聴の公開した値（今と直前）と試聴の流し解きの見積もりを `extra` に数える。試聴の描画の確保が断られたら、試聴は用意している途中にして、裏の仕事の頼みなら `workStalled` を立てる。
  - **取って代わられたとき**：表示を公開したあと試聴の描画が中止されたら、表示は返す（捨てると、その表示の `changed` をフロントが知らないままになる）。試聴は用意している途中（`solving`）にして、次の頼みで描き直す。外すのをやめた・もう外してある・外せないときは、試聴の公開した値・握った解析・外して聞く音の計りかけを片付ける。
  - **ソロ**は試聴の計画を使わない（フロントの Web Audio のバンドパス。鳴っている音にその場で当てる。イコライザを帯域通過に置き替える計画は、長い音声で状態の表を解き直して数秒かかり、下流の正規化が帯を持ち上げるので、押している間だけ鳴らすのに合わない）。帯の形はエンジンの式とナイキスト近くで少し違うが、試聴なので許す。
  - **計り**（`measure.rs`）：計りかけを役（出力・元・外して聞く音。`MeasureTarget`）ごとに 1 つ持ち、`retarget` は出力の計りかけだけを捨てる（外して聞く音は、外して聞く音が替わった確定の表示で捨てる）。裏の仕事は出力 → 外して聞く音 → 元の順に進める。元は全部のノードを外した計画の出力（入力の全体。編集しても id は変わらない）。`edit_measure(session, target?)`。応えの `inputLoudness`・`audition.loudness`。

### 18.8 ダイナミクス（M18）

- **包絡線の部品**：ピーク・RMS の検出、attack・release・hold、入力に応じた release、ステレオのリンク（0〜100%）、M/S、サイドチェーンのフィルタ（EQ のバンドの部品を使う）。状態の表（§18.1）に載せる。
- **`audio.compress` v1**：threshold・ratio（1:1〜100:1 と ∞）・knee（0〜72 dB）・range・attack（0.005〜250 ms）・release（10〜2,500 ms。入力に応じた release はオプトだけで、「自動」は v1 に入れない。ADR-244）・hold・lookahead（0〜20 ms。出力は遅れない）・サイドチェーンのフィルタ・リンク・M/S・mix（並列）・出力の利得・スタイル・検出（ピーク｜実効値）。→ 段 2 で作った（下の「段 2 で作ったもの」）。
- **スタイル**（Giannoulis・Massberg・Reiss（2012）の検出器の型を自分の式で凍結する）：

  | スタイル | 検出 | 先読み |
  |---|---|---|
  | クリーン | 前向き。対数の領域の滑らかな attack・release | 使える |
  | パンチ | 帰還型（出力から検出）。静的な曲線は帰還の式（定常で y = 曲線(x − y)。実効の比 (2R − 1)/R、∞ は 2:1。ADR-244） | 使えない（表示の条件 `visible` で欄を出さず、値を持っていても使わない、と凍結） |
  | オプト | 前向き。入力に応じて伸びる release | 使える |

  スタイルを足すときも、操作の版を上げて旧版からは何もしない `migrate` にする。凍結の前に M18 段 1 の実測で決める選び肢：利得の計算を絶対位置の決まった格子で間引く（例：16 標本ごとに計算して補間）、log・pow をしきい値・ニーの外では省く。→ 段 1 で決めた：間引かず毎標本、ニーの下と圧縮量 0 で省き、dB と利得は近似の log2・exp2 にする（下の「段 1 で作ったもの」）。静的な曲線の照らし方：ピークの検出はしきい値をピークのレベルと、RMS の検出は RMS のレベルと比べる（正弦の RMS はピークより 3.01 dB 低い）。→ 段 2 で E55 にした（クリーン・オプトは引数の曲線、パンチは帰還の式と照らす）。
- **`audio.limit` v1**：トゥルーピークを見るリミッター。今のトゥルーピークの補間（12 タップ × 4 相）は、利得が補間の中で変わると負の係数のせいで上限を超えうるので、検出だけでは約束できない。凍結する式に「確かめて直す」段を入れる：
  - 絶対位置に結んだブロック（長さ K。凍結）ごとに、前後の重なり（V。回数の上限 × 補間の幅を含む。凍結）を付けて、同じ関数で出力を計り、超えた所の補間の範囲の利得を下げて繰り返す。回数に上限を置き、届かなければそのブロックをまとめて下げる。書くのはブロックの中だけ（区間の切り方によらない。E18）。
  - 直す段は主の利得の計算の状態に戻さない（凍結）。届く範囲は 1 つずつの申告で `reach = Prefix { after: 先読み + K + V }`、`audio_reach = Aligned { grid: G, before: K + V, after: 先読み + K + V }`（§18.2。K・V は直線位相の B とは別の値）。
  - 約束の範囲は操作の出力の f32 の値（ディザ・非可逆の書き出し・下流の操作は含まない。f32 に丸める分の余裕を取り、終わりの後ろの流し切りの標本も数える）。
  - → 段 3 で作った（下の「段 3 で作ったもの」。ADR-245）。
- **ダイナミック EQ**：`audio.eq` v2 で、バンドごとに threshold・range（±）・attack・release・ratio を足す。補間は係数ではなく引数（dB）の領域で行い、絶対位置に結んだ格子ごとに係数を作り直す（2 次の係数を線形に補間すると、途中の形が意図した形にならない）。v1 の文書は動きのないバンドへ `migrate` する（§18.5 の形が合えば v1 の実装を消せる。合わなければ legacy に残す）。直線位相との組み合わせは断る。→ 段 4 で作った（下の「段 4 で作ったもの」。形が合ったので v1 の実装は消した。ADR-246）。
- **圧縮量の値の出どころ**：操作の内部の値を外へ出す口が `Op` にない（出力 ÷ 入力は lookahead・makeup・mix が入るので圧縮量にならない）。表示だけの系列を出す口を足す。→ 段 1 でエンジンの口まで作った（下の「段 1 で作ったもの」。曲の全体に縮めた段・kura:// の配信・セッションは段 5）。

**段 1 で作ったもの・決めたこと**（2026-12-05。ADR-243）：

- **決定**（P1〜P4 は利用者が段 1 の計画で、形・境・目標は実測のあとに承認。すべて推奨）：
  - P1 **先読みの列は表に持たず、入力を読み直す**：処理が読み直す過去の長さ（`Stateful::history`）を申告し、表の作り手と核が入力を過去つきで渡す。history ≤ after を約束にする（処理を作るときに確かめ、破れば内部の誤り）。核は格子の頭 kG + after から history 戻った kG 以降しか読まないので、届く範囲は `reach = Prefix { after }`・`audio_reach = Aligned { before: 0, after }` のまま。`kura-state` 版 1 の形は変えない。リミッター（段 3）が先読みより長い過去を要るなら、そのとき届く範囲を考え直す。
  - P2 **系列の口はエンジンまで**（核・状態を運ぶ処理・`Engine` の口。曲の全体に縮めた段・kura:// の配信・セッションは段 5）。
  - P3 **利得の計算の形**：毎標本で、間引かない。水準の dB は 20·log10(2)·log2(e)、利得は 2^(−y·log2(10)/20) を、自前の近似 `math::log2_approx`・`exp2_approx`（IEEE の四則だけ・`mul_add` なし。log2 は x = m·2^e・m ∈ [√½, √2) の s = (m − 1)/(m + 1) の 7 次までの級数で絶対誤差 5e-8 以下、exp2 は最も近い整数とのずれの e^z の 7 次のテイラーで相対誤差 1e-8 以下。正確な式と 1e-4 dB より近い）で求める。水準がニーの下端（T − W/2）の倍率以下なら dB を求めずに x_L = 0、y = 0 なら g = 1。release の 1 歩の y が 1e-4 dB（`SNAP_DB`）より小さく x_L = 0 なら y = 0（無音の尾が速くなり、サブノーマルも出ない。出力が変わるのは利得で 1.2e-5 以内）。式の凍結は段 2（`audio.compress` v1）。
  - P4 **鎖をまとめて解く口は入れない**（§18.1 の D4 の決め直し）。
  - §18.9 の目標の案：コンプ 1 つは 5 分 1 秒・60 分 8 秒、鎖は 5 分 2 秒・60 分 20 秒（段 3 のリミッターの「確かめて直す」段で重くなる分の余裕。NFR にするのは段 6）。
- **読み直す過去**（`audio::state`）：`Stateful::history`（既定 0）・`series`（組ごとの系列の数。既定 0）。`run` の入力は窓 `Feed`（組のチャンネルの平面で、どれも [pos − history, pos + m)。0 より前と有限でない標本は 0。`eaten(c)` が食べる m 個、`with_past(c)` が過去つき）、出力は `Outs`（音と系列。表を作るときはどちらも書かない）。`TableBuilder` は窓をまたいで最後の history フレームを組ごとに持ち（作業領域。表には入れない）、終わりの流し切りは 0 を過去として続ける。`StatefulKernel` は [from − history, to) を読み直す（覚えの続きも同じ）。`stateful_work` は過去の分を数える。`test.iir1` は遅らせた入力を過去から読む形に直した（登録していないので版は上げない。値は同じで、状態は 2 語）。`audio.eq`（history 0）は値が変わらない（ゴールデン・E26 の対の表）。
- **包絡線の部品**（`audio::dynamics`。f64 の標本ごと、状態は呼び手が持つ）：時定数の係数 α = exp(−1/(t·レート))（`coeff`。作るときに 1 度だけ `math::exp`。t ≤ 0 は 0）、検出 `Detector`（ピーク |s|・RMS √ms、ms ← α·ms + (1 − α)·s²）、`link`（線形の検出値で e_c ← (1 − λ)·e_c + λ·max e）、`to_ms`・`from_ms`（`audio.eq` と同じ式）、サイドチェーン `SideFilter`（`audio.eq` のバンドを `resolve` で段にし、検出の経路だけに DF-I。`step` を `audio::biquad::df1` へ移して EQ と共有。演算の順は同じ）、静的な曲線 `Curve`（Giannoulis ら 2012 の滑らかなニー・比 ∞・range。`reduction_of` が上の省き）、平滑 `Smoother`（対数の領域の滑らかな分岐：x_L > y なら attack で hold を数え直し、hold が尽きてから release。入力に応じた release（オプトの原案）は 2 つの α を y / depth で直線に補う。標本ごとの exp なし）、`level_db`・`reduction_gain`（上の近似）。式は原案で、凍結は段 2。
- **表示だけの系列の口**：`AudioKernel::series_width`（組ごとの系列の数。既定 0）・`render_series(組, 位置, 平面)`（既定は `Unsupported`）、`audio::render_series_span`（（組, チャンク）を `par_blocks` で）。`StatefulKernel` は表の格子から流して系列だけを書く（出力の音は作らない）。値は「表と入力」だけの関数で、区間の切り方によらない。`Engine::stream_node_series(plan, inputs, cache, node, spans, sink, mon)`（`render/series.rs`）は、`stream_node_port` と同じ確かめのあと、窓（`stream_windows`）ごとにノードの入力 0 を `audio_reach` の逆写しの区間だけ範囲の描画で描き（上流のノードは今どおりキャッシュを使う）、ノードの核を作って `render_series` で描いて `AudioSink` へ渡す。流れのチャンネルは系列（組 k の i 本目が k·s + i）で、系列の数は出力のチャンネルの数まで（超えれば内部の誤り。→ 段 5 で、申告した並び `Op::series_layout` の長さとの一致に替えた）、レート・長さはノードの出力と同じ。ノードに届く申告した解析（ノード自身の表を含む。`missing_from` をノードの出力で）がキャッシュになければ流さずに `Unsupported`（先に `missing_port_solves(node, Output)` の仕事を `PresolveJob` で解く）。要る結果はこの流れの表に入れて窓の中で解き直さない。ノードの出力は作らず、キャッシュにも入れない（系列は保存・一括・ダイジェストに使わない。§12.5 と同じ）。核が依存の外を読んだ窓は入力の全体で描き直す。見積もりは `EstimateSpec::series_area`（ノードを描く分を、出力がキャッシュにあっても数え、系列の平面 2 つ（チャンクごとに描いたものとつないだもの）を足す。系列を描く間はノードの入力の窓の値も持っているので、ノードを描く間の量に平面 1 つを足したものも見る。見直しで、入力の分を落としていた過小を見つけて直した）。`Stateful::run` の状態の進み方は、出力に何を頼んだか（なし・音・系列）によらない（表の作り手は何も書かせずに流し、核は音と系列で続きの覚えを分け合う）。E54。
- **試験の操作**（登録しない。`testing::dynamics`）：`test.dyn` v1 と表 `test.dyn_state` v1。部品を組んだ処理で、出力 i（入力 i + L を食べたとき）= mix·(makeup·x(i)·g) + (1 − mix)·x(i)（x(i) は読み直した過去から。M/S は M・S に掛けて L・R に戻す）、系列は −y（dB）。帰還型は 1 標本前の g を検出の信号に掛ける。表の解析の引数は状態に効くものだけ（makeup・mix は入れない）。何も変えない引数（比 1・makeup 0 dB・mix 1）は `Identity`・申告なし（E26 の `EMPTY_PLAN`）。`testing::stateful::registries()` に足して受け入れテストの網（E18・E25・E26（対の表・`FAKES`・`kernel_registry`）・E35・E37〜E39・E41・E43・E44）に掛け、ランダムな音声の文書（`testing/region.rs`。乱数の列は変えない）にも混ぜた。全例が素朴な参照（全体を 1 標本ずつ順に流す。部品を使わずに書いた）と出力・系列でビット一致する。
- **実測**（M4 Max・release・48 kHz ステレオ。入力は振幅を揺らした雑音で、ほぼ全体を圧縮する重い形。`tests/dynamics.rs`。形を比べた版はコミット fc68d59）：
  - 標本あたり（ns / チャンネルの標本。表を作る流し。幅はサイドチェーンなし・2 段 × 先読み 0・5 ms。独立は 2 組を並べた壁時計）：

    | 形 | ピーク 独立 | ピーク リンク | ピーク M/S | RMS 独立 | RMS リンク | RMS M/S | 表から描く |
    |---|---|---|---|---|---|---|---|
    | ① 毎標本 `math` の log10・pow | 21–32 | 34–37 | 39–41 | 16–17 | 31–33 | 31–33 | 6–11 |
    | ② ① ＋ ニーの下と圧縮量 0 で省く | 18–21 | 32–35 | 32–35 | 15–17 | 29–31 | 28–30 | 6–9 |
    | ③ ② ＋ 近似の log2・exp2（選んだ形） | 10.6–13.1 | 15–18.6 | 17.5–20.7 | 7–8 | 10.6–12.7 | 9.8–11.9 | 2.8–6.3 |
    | ④ 16 標本ごとに計算して補間 | 5.4–6.7 | 9.2–11.7 | 6.2–7.3 | 5.6–7.2 | 7.1–8.3 | 6.5–7.5 | 1.6–4.7 |

    信号 2 秒のあとの無音（release の尾）では、境 1e-4 dB で ③ が 6.5 → 5.3 ns（① 13.7 → 9.1）。
  - コンプ 1 つ（trim → `test.dyn`：ピーク・attack 5 ms・release 100 ms・−18 dB・4:1・ニー 6 dB。表の流し解きの仕事 1 つ・源を 1 回読む。秒）：

    | 形 | 5 分 独立 | 5 分 リンク | 60 分 独立 | 60 分 リンク |
    |---|---|---|---|---|
    | ① | 0.63 | 1.34 | 7.6 | 12.5 |
    | ② | 0.59 | 1.03 | 7.1 | 13.2 |
    | ③ | 0.32 | 0.50 | 3.9 | 5.9 |
    | ④ | 0.15 | 0.29 | 1.7 | 3.4 |

    表示 16 秒の最初の描画（冷えたキャッシュ）は流し解きとほぼ同じ時間で、解いたあとの表示は 5〜23 ms、全体の流し（保存と同じ）は 5 分 0.1〜0.25 秒・60 分 0.9〜5.4 秒。
  - 鎖（trim → `audio.eq` 8 段 → `test.dyn` クリーン（RMS・リンク・3:1）→ `test.dyn` リミッターの代わり（ピーク・先読み 72・attack 0.1 ms・比 ∞）→ gain。流し解きの仕事 3・源を 3 回読む）：形 ② は 5 分 1.61 秒・60 分 19.4 秒、形 ③ は 5 分 0.95 秒・60 分 11.6〜11.9 秒。各表をその入力の値に直に解いた和（まとめて解いたときの下限）は ② 1.31 秒（eq 0.17・コンプ 0.92・リミッター 0.22）、③ 0.73 秒（0.17・0.35・0.22）。
  - 選んだ形だけに整理したあと（状態は検出の信号ごとに 4 語）の測り直し：コンプ 1 つは 5 分 0.40〜0.47 秒（独立〜リンク）、鎖は 5 分 0.90 秒（下限 0.70 秒）、release の尾 6.8 ns / 標本、表は 60 分・先読み 20 ms で 48 kHz 0.17 MB・96 kHz 0.34 MB。
  - 決め手：①・② は 5 分のリンクで 1 秒を超える。④ は利得が 16〜32 標本（48 kHz で 0.3〜0.7 ms）遅れて動くので、速い attack（0.005 ms から）が効かず、リミッターに使えない。③ は毎標本のまま目標に収まる。まとめて解く口で縮むのは下限まで 23%。

**段 2 で作ったもの・決めたこと**（2026-12-06。ADR-244。P1〜P4 は利用者が段 2 の計画で、P5〜P7 は軌跡と測りを見て、P8 は見直しのあとに承認（すべて推奨））：

- **決定**：
  - P1 **比 ∞ は文字列 `"inf"`**：`ratio` は 1〜100 の数か `"inf"`。引数の型 `ParamKind::CompressionRatio { min, max, step }` を足した（範囲の確かめは数なら min〜max、文字列は `"inf"` だけ）。画面は数の欄とスライダー（「:1」）と［比を ∞ にする（リミッター）］のスイッチ。
  - P2 **release の「自動」は v1 に入れない**：入力に応じた release はオプトだけ（足すときは版を上げて何もしない `migrate`）。
  - P3 **検出（ピーク｜実効値）を引数に出す**。実効値の窓は 10 ms に凍結（欄は増やさない）。
  - P4 **出力の利得は圧縮した側だけ**：出力 = mix·(G·g·x) + (1 − mix)·x（M/S は M・S に g を掛けて L・R に戻した値が g·x）。
  - P5 **オプトの定数は release × 0.1・12 dB**（`OPTO_FAST`・`OPTO_DEPTH_DB`）：圧縮量が 12 dB 以上の所は release の 1/10 の時定数、0 に近づくほど release の時定数へ（2 つの α の間を y / 12 で直線に補う）。山の列（1 kHz の正弦、ピーク −3 dBFS の 0.2 秒・1.5 秒と −15 dBFS の 0.2 秒、谷 −40 dBFS。実効値・−24 dB・4:1・attack 10 ms・release 500 ms）で、13.5 dB から半分まで 65 ms・3 dB まで 159 ms・1 dB まで 399 ms（クリーン 367・773・1,323 ms。4.5 dB からは 1 dB まで 301 ms）。候補 0.2・12 dB（105・268・615 ms）・0.05・12 dB・0.1・6 dB（57・110・265 ms）・0.1・24 dB・0.2・6 dB と比べた（`tests/dynamics.rs` の `dynamics_opto_traces`）。戻りは深さだけで決まり、圧縮の長さによらない（光学素子の記憶は持たない）。
  - P6 **パンチの静的な曲線は帰還の性質のまま**：検出の信号に 1 標本前の利得を掛ける素直な帰還で、定常は y = 曲線(x − y)（ハードニーで実効の比 (2R − 1)/R。4:1 は 1.75:1、∞ は 2:1）。帰還の中の傾きを R − 1 に写して引数どおりにする案は、∞ が作れず（パンチだけ比の上限が要る）、速い attack で行き過ぎと戻りの揺れが出るので退けた。段 5 の伝達の曲線は、パンチでは実効の曲線を描く。
  - P8 **M/S の組にはリンクを当てない**：M と S はいつも別々に圧縮する（リンクの値は M/S のあいだ効かない。ステレオでない音声で M/S を無視したときはリンクが効く）。部品 `Machine` と試験の操作 `test.dyn`（参照も）を同じに直した。段 1 の式はリンクを M・S の間に当てていたので、既定のリンク 100% では M と S に同じ利得が掛かり、M/S を入れても L・R のリンクと同じ出力になっていた（見直しで見つけた）。
  - P7 **目標の案はスタイルで分ける**：パンチは 5 分 1 秒・60 分 12 秒（クリーン・オプトは 5 分 1 秒・60 分 8 秒のまま。NFR にするのは段 6）。帰還は標本ごとに log2 → 曲線 → exp2 が直列につながり、並べて速くできない。表を解く手間の見積もり（エディタが手ごとに同期に解くかの判定に使う）も、スタイルの係数（クリーン 1.15・パンチ 2.9・オプト 1.4）を掛けて実測を下回らないようにした。
- **`audio.compress` v1**（`ops/audio/compress.rs`）：引数（既定）は style（clean｜punch｜opto。clean）・detection（peak｜rms。peak）・thresholdDb（−60〜0。−18）・ratio（1〜100 か `"inf"`。4）・kneeDb（0〜72。6）・rangeDb（0〜60。60）・attackMs（0.005〜250。10）・releaseMs（10〜2,500。100）・holdMs（0〜500。0。詳細）・lookaheadMs（0〜20。0。クリーン・オプトだけ出す）・link（0〜100 %。100。詳細）・midSide（偽。詳細）・sidechain（`audio.eq` のバンドの列。空。詳細。欄は段 5 まで数だけ）・mix（0〜100 %。100）・gainDb（−24〜24。0）。式は部品 `audio::dynamics` をそのまま使い（`Design`・`Machine`。`test.dyn` と同じ組み立てを動かした）、doc を「凍結」に書き換えた。先読み・hold は ⌊ms·rate/1,000⌋ フレーム（`frames_of_ms`。ms·rate を先に求める）、リンク λ = link/100、パンチの先読みは 0。何も変えない引数（mix 0、比 1 か range 0 で出力の利得 0 dB）は `Identity`、比 1 か range 0 で利得だけ残るなら倍率 mix·G + (1 − mix) の `GainKernel`（どちらも表を申告しない。E26 の `EMPTY_PLAN`）。推論はレート・チャンネルを確かめ、手間は 32 + 2·（サイドチェーンの段）/ 標本。サイドチェーンのバンドはチャンネルの指定を見ずに 1 チャンネルで `resolve` し（ナイキストの扱いは `audio.eq` と同じ。警告・誤りは引数 `sidechain` に付ける）、M/S を 2 チャンネル以外に指定したら無視して警告 `MidSideIgnored`（`IssueCode` に足した）。有限でない入力は 0 として検出し、その位置は元の値（`NonFiniteSamples`）。系列は圧縮量 −y（dB）を検出の信号ごと。
- **状態の表 `audio.compress_state` v1**（`analysis/audio/compress_state.rs`。内部用・凍結。E35 の一覧にも足した）：引数は状態に効くものだけ（mix・出力の利得を除き、パンチの先読みは 0、サイドチェーンは段を作らないバンド（オフ・0 dB）を除いてチャンネルの指定を「すべて」にそろえる。効かない違いで表を分けない）。格子 `STATE_GRID`、`run` と `stream` は同じ実装（`TableBuilder::solve`・`table_stream`）。解く手間の見積もりは 12 + C·k·(8 + 組が 2 以上なら 2 + 1.5·S) ns / フレーム（k はスタイルの係数。段 2 の実測を下回らず 1.3 倍を超えないことをテストで確かめる）。→ M18 段 6 で、手の中の手（表を解いて出力の全体を描く）の時間に合わせて k を 1.15・2.9・1.4 から 2.0・5.1・2.45（クリーン・パンチ・オプト）にした（段 2 の流し解きの約 1.45 倍。段 6 の「決定」）。
- **網・テスト**：登録表・`render` の申告の確かめ・E26（対の表・`FAKES`・`kernel_registry`・`EMPTY_PLAN` の 2 行）・E18 の届く範囲の一覧・状態を運ぶ操作の数え（`audio_region`・`audio_stream`・`encode_stream`）・作業領域の一覧に足し、ランダムな音声の文書（`testing/region.rs`。乱数の列を変えずに b1 mod 4 = 2 の引きから作る）にも混ぜた（M/S・サイドチェーンも引きから）。全例（11）が素朴な参照（`test.dyn` の参照に引数を写した `DynParams::of_compress`。部品を使わない）と出力・系列でビット一致し、7 フレームずつ逆順に描いても同じ（格子とチャンクの境の前後）。ゴールデン `goldens/audio.compress/v1.jsonl`（11 行）・`goldens-analysis/audio.compress_state/v1.jsonl`（9 行。表を申告しない 2 例を除く）。E54 にオプト・実効値・リンク・先読み・サイドチェーンのコンプの例と、系列を出さないコンプ（何も変えない・利得だけ）を足した。E55（静的な曲線）を足した（3 スタイル × 検出 2 × しきい値 3 × 比 4（∞ を含む）× ニー 2 × range 2 × 水準 8 の 2,304 例で最大の差 0.034 dB）。
- **実測**（M4 Max・release・48 kHz ステレオ・ほぼ全体を圧縮する入力。trim → `audio.compress`（ピーク・attack 5 ms・release 100 ms・−18 dB・4:1・ニー 6 dB）。`tests/dynamics.rs` の `compress_single_timings`。秒）：

  | スタイル | 5 分 独立 | 5 分 リンク | 60 分 独立 | 60 分 リンク |
  |---|---|---|---|---|
  | クリーン | 0.43 | 0.49 | 3.9 | 6.0 |
  | パンチ | 0.77 | 0.98 | 9.2 | 11.8 |
  | オプト | 0.44 | 0.56 | 4.9 | 6.7 |

  流し解きは仕事 1・源を 1 回読む。冷えたキャッシュの表示 16 秒は流し解きとほぼ同じ、解いたあとの表示は 7〜13 ms、全体の流し（保存と同じ）は 5 分 0.13〜0.19 秒・60 分 1.4〜2.6 秒。クリーンは段 1 の `test.dyn`（5 分 0.40〜0.47 秒）と同じ。
- **画面**（汎用の欄と文言だけ。専用の画面は段 5）：操作「コンプレッサー」（分類は「音量・チャンネル・レート」）、引数の名前・列挙の値（クリーン・パンチ・オプト／ピーク・実効値）、警告の文言。比の欄 `compressionRatio`（数の欄とスライダーに「:1」、∞ のあいだは「∞:1」、スイッチを切ると最後の数に戻す（欄を作り直したあとは既定の 4:1）。要約は「4:1」「∞:1」）。イコライザのバンドの列の欄の差し込み（`eqBands`）は `audio.eq` だけに使う（コンプのサイドチェーンは数だけ）。

**段 3 で作ったもの・決めたこと**（2026-12-06。ADR-245。P1〜P3 は利用者が段 3 の計画で、P4・P5 は E56 の数えと時間の測りを見て承認（すべて推奨））：

- **決定**：
  - P1 **主の利得は専用の形**：トゥルーピークで検出し、先読みの区間の最大を保ち、先読みの長さの箱で平均し、release で戻す。ピークの位置では必ず要る量まで下がる（下の式）。出力より前の入力を読むので、状態を運ぶ処理の約束「history ≤ after」を外し、届く範囲 `Aligned` に格子の境より前に読む長さ `lead` を足した（§18.2）。
  - P2 **入力の利得を持たせる**（`inputGainDb` 0〜24 dB。出力だけに効き、表のしきい値は上限 − 入力の利得。しきい値が同じなら（上限と入力の利得を同じだけ動かしたときなど）表を解き直さない）。
  - P3 **E56 のコーパスは合成 ＋ フィクスチャ**（§17）。
  - P4 **確かめて直す段の値**：K = 1,024・N = 8・V = 11·(N + 1) = 99、確かめる値 c_t = db_to_gain(上限)·(1 − 2^−20)、直すときの狙い c_t·(1 − 2^−13)（約 −0.001 dB）、主の段のしきい値 T = 上限 − 入力の利得 − 0.005 dB（`MAIN_MARGIN_DB`）。
    - 狙いを c_t より下にするのは、ちょうど c_t を狙うと f32 に丸めた値の半分ほどがまた c_t を超え、次の回で追い続けるため（例の 10 のうち 8 で回数の上限 8 に届き、6 でまとめて下げた。1 − 10⁻⁴ ならどれも 1 回で収まった）。
    - 主の段に余裕を置くのは、定常の周期の信号（矩形・クリップした正弦）でいちばん高い窓が主の段でちょうどしきい値に並び、直す段の段差（約 0.001 dB）が補間で隣の窓を ~3·10⁻⁵ 押し上げて、超えが 1 回ごとに 11 標本ずつ前へ歩くため。E56 の全組で、余裕なしはまとめて下げたブロック 129、0.002 dB で 0（直す回数は最大 2）、0.005 dB で 0（最大 1。2,592 組のうち 2,470 組は直す必要なし）。
  - P5 **リミッター 1 つの目標の案は 5 分 1.5 秒・60 分 16 秒**（§18.9。NFR は段 6）。
- **補間の窓の関数**（`analysis::loudness::interpolated_peak`）：窓 1 つ（x[m − 11..=m]）の 4 相 × 12 タップの補間の絶対値の最大。ラウドネスのトゥルーピークと同じ式・同じ足す順で、ラウドネスの値は変わらない（ゴールデン・E19）。ラウドネスとリミッターが共有する。
- **主の段**（`audio::limiter::LimitMachine`。`Stateful`。式は凍結。f64 の標本ごと）：
  - L_b = max(先読みのフレーム, 1)、θ = db_to_gain(T)、G_in = db_to_gain(入力の利得)。
  - 窓 m の水準 p(m) = max(補間の値, |x[m]|)（0 より前と有限でない標本は 0）。リンク λ = link/100 で p_c ← (1 − λ)·p_c + λ·max p（組は λ > 0 かつ 2 チャンネル以上なら全チャンネル）。
  - 要る圧縮量 x_L(m) = 0（p ≤ θ）、そうでなければ min(level_db(p) − T, 1,000)。量子化 q(m) = ⌈x_L·2^24⌉（整数）。
  - 保つ H(k) = max_{m ∈ [k, k + L_b + 11)} q(m)（出力 k を含むどの窓も覆う）。箱 B(n) = (Σ_{k ∈ [n − L_b + 1, n]} H(k)) / L_b / 2^24（整数の和はちょうどなので、B(n) は出力 n を含むどの窓の x_L 以上。単体テストで確かめる）。
  - release：v = α·y + (1 − α)·B。y = B（B ≥ v）、0（B = 0 かつ v < `SNAP_DB`）、v（ほか）。
  - 出力 z(n) = f32(x(n)·G_in·reduction_gain(y(n)))、系列は −y（検出の信号ごと）。
  - after = L_b + 10、history = 2·L_b + 20（lead = L_b + 10）。状態は検出の信号ごとに y の 1 語。保つ・箱は `run` の頭で読み直した過去から作り直す（窓の |x| の最大 × Σ|c| の最大が θ 以下なら補間を計らない。値は同じ）。
- **確かめて直す段**（`LimitKernel`。`AudioKernel`。中に `StatefulKernel`）：
  - 区間を描くとき、覆うブロック（絶対位置 0 に揃えた K ずつ）の前後に V を足した範囲の z を中の核で描く。o = f32(z·s)（s ← 1）の窓の値 v(m)（終わりの後ろの流し切りの窓 m ∈ [n, n + 11) を含む。有限でない z は 0 として計る）が c_t を超えた窓の 12 標本に狙い / v(m) を求め、各標本は最小を s に掛ける。これを N 回まで繰り返す（超えがなければやめる。1 回で効くのは半径 11 の内なので、有効な範囲は回ごとに 11 ずつ縮み、ブロックの中の値は全体を順に直した値と同じ）。
  - N 回のあともブロックに触れる窓（m ∈ [jK, (j + 1)K + 11)）が超えていれば、ブロックの全体に狙い / max v を掛ける（まとめて下げる）。内の窓は約束できるが、境をまたぐ窓は理論の約束がないので、E56 で数える（コーパスで 0 回）。
  - 書くのはブロックの中だけ。直す段は主の段の状態に戻さない。有限でない入力の位置は元の値を出す。系列は主の −y だけ。直前に描いたブロックの値を覚える（値に効かない）。
  - 届く範囲：`reach = Prefix { after: after + K + V }`、`audio_reach = Aligned { grid: G, before: K + V, lead: L_b + 10, after: after + K + V }`。
- **`audio.limit` v1**（`ops/audio/limit.rs`）：引数（既定）は ceilingDb（−30〜0 dBTP。−1）・inputGainDb（0〜24 dB。0）・lookaheadMs（0〜20 ms。5。出力は遅れない）・releaseMs（1〜1,000 ms。100）・link（0〜100%。100。詳細）。mix・M/S・サイドチェーン・attack・hold・スタイルは入れない（約束を崩すか、足すなら版を上げる）。何も変えない引数はない（`Identity` なし）。警告は `NonFiniteSamples`。単位に dBTP（`Unit::DbTp`）を足した。
- **状態の表 `audio.limit_state` v1**（`analysis/audio/limit_state.rs`。内部用・凍結）：引数はしきい値（上限 − 入力の利得）・先読み・release・リンク。解く手間の見積もりは 12 + W·(31 + 0.2·先読みの ms) ns / フレーム（W は組の幅）。
- **状態を運ぶ処理の約束**（`audio::state`）：history > after を許す（核は格子の頭 kG から kG − lead を読む）。表の作り手が入力を食べる区切り `BLOCK` を 4,096 から 16,384 にした（値に効かない。リミッターの `run` は呼ぶたびに先読みの 2 倍ほどの窓を数え直すので、先読み 20 ms・48 kHz の 5 分で 4,096 ずつだと手間が約 1.2 倍（1.38 秒と 1.14 秒）だった）。
- **網・テスト**：素朴な参照 `testing::limiter`（主の段は全体を 1 標本ずつ流し、保つ・箱を出力ごとに数え直す。直す段は全体を順に直してからブロックごとにまとめて下げる）と、例のすべて・凍結しないブロックと回数（777・37・300・5,000、回数 0〜8）でビット一致（1 度に描いても、7 フレームずつ逆順・格子・K・チャンクの境の前後でも同じ）。E26（対の表・`FAKES`・`kernel_registry`）・E35・E37（`Aligned` の before・lead）・E54（リミッターの系列）・状態を運ぶ操作の数え（`audio_region`・`audio_stream`・`encode_stream`）・ランダムな音声の文書（b1 mod 8 = 3）・ゴールデン（操作 10 行・表 10 行）・E56。
- **実測**（M4 Max・release・48 kHz ステレオ。合成の源に入力の利得 +6 dB で、ほぼ全体が上限を超える重い入力。`tests/dynamics.rs`。秒）：

  | 経路 | 5 分 流し解き | 5 分 全体の流し | 60 分 流し解き | 60 分 全体の流し |
  |---|---|---|---|---|
  | リミッター 独立（先読み 5 ms） | 0.51 | 0.28 | 6.1 | 3.4 |
  | リミッター リンク（先読み 5 ms） | 1.04 | 0.32 | 12.6 | 3.8 |
  | リミッター リンク（先読み 20 ms） | 1.14 | 0.34 | 14.4 | 5.3 |
  | 鎖（eq 8 段 → コンプ クリーン → リミッター → gain） | 1.06 | 0.30 | 12.9 | 3.5 |

  流し解きは表を頭から順に流す（組ごとに並べる）ので、リンクは独立の約 2 倍（標本あたりの手間は同じ約 35 ns。補間の 48 の積和と近似の log2）。全体の流し（保存と同じ）は格子ごとに並べて描くので速い。解いたあとの表示 16 秒は 14〜23 ms。E56 の全組（3,888 回の描画）は release で 4 秒。

**段 4 で作ったもの・決めたこと**（2026-12-06。ADR-246。D1〜D4 は利用者が段 4 の計画で、D5〜D7 は測りを見て承認（すべて推奨））：

- **決定**：
  - D1 **検出は EQ の入力を帯の形で絞ったピーク**：EQ の入力（バンドの列の前）を、ベルはバンドパス（同じ周波数・Q）、ローシェルフはローパス・ハイシェルフはハイパス（同じ周波数・Q 1/√2）に DF-I で通す。チャンネルごとに独立、M/S のバンドは入力の M・S で検出する（EQ の出力から検出すると動きが検出に戻る帰還になる）。
  - D2 **動かせるのはベル・シェルフだけ。バンドに入れ子の `dynamic`**（書かなければ動きなし）：thresholdDb −60〜0（−24）・rangeDb −30〜+30（−6。負は超えたら下げ、正は超えたら上げる）・attackMs 0.1〜250（10）・releaseMs 10〜2,500（150）・ratio 1〜100（4。∞ なし）。ニー 6 dB（`DYN_KNEE_DB`）・ピーク・hold 0 は固定、動いたあとの利得は ±30 dB に止める。
  - D3 **v1 の実装を消し、`migrate(1)` は引数を変えない**（`dynamic` を持つ v1 のバンドは断る）。v1 のノードは描くときに v2 へ移し、引数の手を確定するときは黙って v2 に上げる（§8.4）。
  - D4 **画面は右パネルの選んだバンドの欄に［ダイナミック］のスイッチと 5 つの数の欄**（range の輪・動いている利得の表示は段 5）。
  - D5 **包絡線は格子ごとに間引く**（下の式）。毎標本の包絡線（コンプと同じ）は、曲線（近似の log2 と割り算）と平滑が重く、60 分の鎖が目標の 20 秒を超えた（下の実測）。利得が変わるのは格子の頭だけなので、効くのは格子の頭の y だけ。
  - D6 **格子 G = 32 フレーム（`DYN_GRID`）・刻み Δ = 0.05 dB（`DYN_STEP_DB`）**。
  - D7 **目標の案**：動く EQ 1 つ（8 バンド・4 つ動く）は独立 5 分 1 秒・60 分 8 秒、M/S 5 分 1.5 秒・60 分 16 秒。鎖は 5 分 2 秒・60 分 20 秒のまま（§18.9。NFR は段 6）。
- **式**（`ops/audio/eq_dynamic.rs` の `DynEqMachine`。`Stateful`。凍結。f64 の標本ごと）：
  - 検出：上の帯のフィルタの出力 s の絶対値の、格子 [n − G, n) の中の最大 p（`math::max`）。
  - 動く量：格子の頭 n（絶対位置が G の倍数）で x_L = `Curve`（しきい値・比・ニー 6・上限 |range|）の `reduction_of`(p)、y を `Smoother`（attack・release を G で割った時定数・hold 0。α = exp(−G/(t·レート))。格子 1 つで 1 歩）で 1 歩進め、p を 0 に戻す。部品は `audio::dynamics`（コンプと同じ。式は凍結済み）。G = 1 なら毎標本の包絡線と同じ。
  - 係数（引数の領域）：同じ格子の頭で段 k = ⌊y/Δ + 0.5⌋（⌊|range|/Δ + 0.5⌋ まで）を決め、格子 [n, n + G) を利得 g_k = clamp(g0 + sign(range)·min(k·Δ, |range|), ±30) の係数で描く。係数は `resolve` と同じ式（`design`）で、段 k ごとに初めて使うときに作って覚える（`OnceLock`。値は引数だけで決まる純粋な関数なので、誰が先に作っても同じ）。k = 0 は動いていないときの段そのもの。
  - 順：1 標本ごとに、(1) 格子の頭なら平滑を 1 歩・k を決め直す、(2) 検出のフィルタを 1 歩・p を更新、(3) バンドの列を `EqMachine` と同じ順・同じ式で通す（動かないバンドは同じ係数、動くバンドは段 k の係数）、(4) 出力の利得を掛けて f32。動くバンドのない組は `EqMachine` を通る（v1 とビット一致）。
  - 状態：組ごとに、段の状態（4 語）をバンドの列の順に並べ、そのあとに動くスロットごとに検出のフィルタ（4 語）・平滑（2 語）・段 k（1 語）・p（1 語）。`STATE_GRID`（65,536）は G の倍数。先読み・過去は 0（`reach`・`audio_reach` は v1 の状態を運ぶ道と同じ）。
- **`audio.eq` v2**（`ops/audio/eq.rs`）：道は `Plain`・`Stateful`（動きなし。`audio.eq_state` v1）・`Dynamic`（動きあり。`audio.eq_dynamic_state` v1）・`Linear`。`NEEDS` は両方の表の (ID, 1)。作業領域は状態を運ぶ道の量に係数の覚え（動くバンドごとに段の数 × 48 バイト）を足す。推論の手間は 1 標本あたり 段 × 2 ＋ 動くバンド × 4。有限でない入力は v1 と同じ（0 として食べ、その位置は元の値。`NonFiniteSamples`）。
- **状態の表 `audio.eq_dynamic_state` v1**（`analysis/audio/eq_dynamic_state.rs`。内部用・凍結）：引数は段を作るバンドの列（動きを含む。幅 0 の動きと段を作らないバンドは外す）。動くバンドがなければ操作は `audio.eq_state` v1 を申告し（動きを外した引数。値もキャッシュも v1 と同じ）、`audio.eq_state` を版上げしない（申告する解析の版を上げると「今の版の操作は今の版を申告する」に触れるので別の ID にした）。解き直しの手間の見積もりは 12 + S·(1.5 + S/16) + 動くバンド × 幅 × 3 ns / フレーム（S は段 × 幅）。→ M18 段 6 で、手の時間に合わせて 動くバンド × 幅² × 7.5 にした（独立の手は流し解きの約 2.05 倍、M/S の流し解きは独立の 2.6 倍。段 6 の「決定」）。
- **網・テスト**：素朴な参照 `testing::eq::reference`（全体を 1 標本ずつ流し、格子ごとに係数をその場で設計する。覚えを使わない）と、例のすべて（動くバンドの 9 例：下げるベル・シェルフ・M/S・L だけ・モノラルで S を外す・±30 dB に止める・幅 0・チャンクをまたぐ・有限でない入力）でビット一致。E26（対の表の 2 行・`FAKES`・`kernel_registry`）・E35・空の計画の表（11 行を v2 に）・状態を運ぶ操作の数え・ランダムな音声の文書と fuzz の引数（乱数の列を変えずに動くバンドを混ぜた）・`tests/versions.rs`（`status("audio.eq", 1) = Migrated { current: 2 }`、v1 の文書を読んで描くと v2 と同じ）・mem_smoke `wav-eq-dynamic-flac`・E57。ゴールデンは `goldens/audio.eq/v2.jsonl`（29 行。v1 の 20 例はダイジェストが同じ）・`goldens-analysis/audio.eq_dynamic_state/v1.jsonl`（8 行）・`audio.eq_state/v1.jsonl` に幅 0 の例の 1 行を追記。
- **実測**（M4 Max・release・48 kHz ステレオ・揺らした雑音。8 バンドのうち 4 つ動く（ローシェルフ・ベル 2・ハイシェルフ）。`tests/dynamics.rs`）：
  - 10 秒の流し解き（ns / チャンネルの標本。G 32・Δ 0.05）：動かない 8 バンド 6.1（M/S 29.0）、毎標本の包絡線 23.5（46.2）、間引いた包絡線 13.0（33.7）。検出のフィルタだけなら 9.2。間引いた形の G 4・8・16・64 は 20.3・17.2・14.8・11.8 ns。Δ 0.02 と 0.05 は手間・差がほぼ同じ。係数の設計はシェルフ 2.2 µs・ベル 0.1 µs / 段で、冷えた覚えと温まった覚えの差は 1 ns 未満。
  - 理想（G 1・Δ 0.001 の毎標本）との差（独立、差のパワー ÷ 理想のパワー・差の最大）：毎標本 G 32 で −46.1 dB・−16.5 dBFS（差の最大は格子の遅れで決まる。速い attack 0.5 ms のハイシェルフ）、間引いた G 32 で −30.4 dB・−16.5 dBFS（主に速い attack の立ち上がりの形）。
  - 5 分・60 分（秒。流し解き / 全体の流し）：

    | 経路 | 5 分 | 60 分 |
    |---|---|---|
    | 動かない 8 バンド | 0.19 / 0.07 | 2.26 / 0.83 |
    | 4 つ動く・独立 | 0.38 / 0.10 | 4.62 / 1.34 |
    | 4 つ動く・M/S | 1.00 / 0.14 | 12.03 / 1.71 |
    | 鎖（動く eq → `audio.compress` クリーン → `audio.limit` → gain） | 1.39 / 0.34 | 17.17 / 4.14 |
    | 同じ鎖・毎標本の包絡線 | 1.90 / 0.42 | 22.25 / 5.41 |

    解いたあとの表示 16 秒は 5〜21 ms。M/S の組は動かない段でも独立の約 5 倍重い（段 4 の前から）。
- **画面**（D4。`EqBandsField.tsx`・`eqModel.ts`）：ベル・シェルフを選んだときだけ［ダイナミック］のスイッチ（入れると既定の 5 つの値、切ると `dynamic` を外す）と、しきい値・動く幅・アタック・リリース・比の欄（範囲に収めて確定）。型をベル・シェルフ以外へ替えたら `dynamic` を外す（欄と面の右クリックの両方。書き出しも動かせない型の `dynamic` を書かない）。直線位相では動きのないバンドのスイッチを押せなくし、注を出す（動いているバンドは切れる）。動くバンドがあれば「前 ＋ 曲線」の近似を描かない（`approxCompatible`）。行の要約に「ダイナミック」。往復で `dynamic` を落とさない。上限と既定は `EQ_LIMITS.dynamic`（Rust の定数から）。足す手の版は 2。

**段 5 で作ったもの・決めたこと**（2026-12-06。ADR-247。Q1〜Q4 は利用者が段 5 の計画で承認（すべて推奨））：

- **決定**：
  - Q1 **メーター・曲線の点の値は Rust が段にして配る**：圧縮量と同じ 1 回の流しで、ノードの入力・出力のチャンネルの最大の |標本| と系列を、列ごとの段にする。画面は再生位置（止まっていればカーソル）の列を読む（WebAudio で計らない：鳴っている音と文書の値の位置を写しで合わせられる）。
  - Q2 **重ねる段**：系列がすべてチャンネルで、ノードの出力のチャンネルの数が段の数と同じで、どの段にもそのチャンネルの系列があれば段ごとにそのチャンネルの圧縮量。M/S・数が違うときは、どの段にも系列の最も深い量を重ね、札に添える（「圧縮量（M/S の深いほう）」「圧縮量（チャンネルの深いほう）」）。
  - Q3 **ダイナミック EQ**：range の輪は点から「利得 ＋ range」まで縦に伸びる角の丸い輪郭（選んだバンドは常に、ほかはポインタを載せたときだけ）。いま動いている利得は輪の中の小さな塗りの点。合成の曲線は動かない形のまま。
  - Q4 **リミッター**もコンプと同じ形の伝達の曲線とメーター。曲線の点（上限に届く入力）を左右で入力の利得、上下で上限。
- **系列の並びの申告**（`Op::series_layout`）：系列 i が表すもの（`SeriesSlot { band（ダイナミック EQ のバンドの番号。ダイナミクスは None）, signal（Channel(i)・Mid・Side）, active（その信号に掛かるか。掛からない枠の値はいつも 0） }`）。数は核の `series_width` × 組の数で、見積もりは核を作らずにこれで数え、`stream_node_series` は核の系列の数と同じことを確かめる（違えば内部の誤り。系列の数は出力のチャンネルの数までという制限はやめた）。コンプ・リミッター・`test.dyn` は今までと同じ数（組の幅）を申告する（`channel_slots`）。
- **`audio.eq` v2 の系列**（`ops/audio/eq_dynamic.rs`）：動くバンドごと・組の幅ごとに、当てている利得の差 gain_of(k) − g0（dB。符号つき。±30 に止めて刻み 0.05 dB の段の値）。番号はバンド × 幅 ＋ 信号。動くバンドのない v2 は系列なし（`Unsupported`）。状態・値は変わらないので版は上げない（系列は保存・一括・ダイジェストに使わない）。
- **音と系列を 1 回で描く**：`StatefulKernel` は行き先 `Dest`（音・系列・両方）で 1 回の流しで両方を描く（`render_lane_with_series`・`render_span_with_series`。既定は 2 回）。`Engine::stream_node_series_with` は系列の後ろにノードの入力（窓の値）と出力（同じ流しで描いたもの）のチャンネルを添える（`SeriesExtras`。入力を添えるのはレート・長さが出力と同じノードだけ）。見積もりは `series_area` に添える平面を足す。
- **圧縮量の段**（kura-core `edit/editor/audio/dynamics.rs`）：
  - 列（`DynColumns`）：系列ごとの［最も低い値, 最も高い値］と入力・出力の dBFS（どれも 0.01 dB の i16。無音は −32,768）。幅は 2 × 系列の数 ＋ 2。段 0 はビン 256 で、上の段は下の段の 4 列ずつ（低いほうの最小・高いほうの最大・水準の最大）。
  - 流し：続いた欠けのチャンク（4 つまで）ごとに `stream_node_series_with`（入力・出力を添える）で 1 回だけ流す。予算は `series_area` ＋ 添える平面。ノードに届く申告した解析がまだなければ作らずに `pending`（出力の前解きが解く）。
  - 置き場：チャンクごと・段ごとの列を 8 MiB の LRU（スペクトルの 16 MiB とは分ける。列の形が違い、重ねは別の面と同時に出る）。タイル（1,024 列。`kdy1`）は束ねるチャンクがすべてあるときだけ配る。鍵はノードの出力のポートの指紋の頭 16 バイトで、中身は変わらない（immutable）。尺を決めるチャンクの要約は置き場の外に鍵ごと（4 つまで。使った順）に持つ（追い出されても・ノードを選び替えて戻っても・取り消しで前の鍵に戻っても尺は変わらず、曲の全体を流し直さない。曲の全体の分は要約があれば足り、置き場にいちばん粗い段がなくても作り直さない）。メーターは置き場の 1/4、見えている区間は 1/2 までに収め（収まらなければ段を粗くする・遠いタイルを切る・メーターを減らす）、頼む分がいつも置き場に収まるので、追い出しと作り直しを繰り返さない。置き場にあるかを見るときに使った印を付ける。
  - 作る順：作り始める所（再生位置か、止まっていればカーソル。フロントはノードの側のビン 256 のタイル 1 枚（262,144 フレーム）をまたいだときだけ替える）のビン 256 のタイルとその次 → 見えている区間を「1 画素に 1 列以上」の最も粗い段で、作り始める所に近いタイルから → 曲の全体をいちばん粗い段で（4 チャンクの組ごとに作り始める所に近い順、組の中は前から。前の側も続いたチャンクを 1 回で流す）。手・表示の頼みでは 1 チャンクまで（`INLINE_CHUNKS`）、裏の仕事は区切りの締め切りまで（1 回の流しは 4 チャンクまで）。操作中は前の頼みから鍵が変わったノードを作らない。鍵が変われば作り直す（部分の作り直しはしない）。
  - 配信 `/edit/{session}/dyn/{key}/{bin}/{tile}`（architecture.md §4）。共有のベクタ `tests/vectors/edit/dyn_tile.json` を Rust と TS（`dynTiles.ts`）で読む。A40〜A43。
  - 前（`dynFeed.ts`）：同じノードで鍵が替わったら（引数・上流の手）、前の鍵の状態を前の層に残し、新しい鍵の列がない所（操作中は作らない・作っている間）は前の鍵の手元のタイルで埋める（重ね・メーター・曲線の点・今の利得。並びは読んだ鍵のもの）。尺は、新しい鍵の全体の量が届く（`complete`）までは前の尺から深くなるだけ。
- **画面**（design.md §3.1「ダイナミクス」の「段 5 で作ったもの」）：波形に圧縮量を重ねる（`drawWave`・`WaveScene.gr`）、右パネルの伝達の曲線とメーター（`DynamicsHeader.tsx`。曲線の式は `dynCurve.ts`：静的な曲線はエンジンの `Curve` と同じ Giannoulis の式、パンチは定常の y = 曲線(x − y) を二分法で、出力は x + 20·log10(mix·G·10^(−y/20) + (1 − mix))）、サイドチェーンの［スペクトルで直す］（面の編集先を `{ node, param: "sidechain" }` に）、ダイナミック EQ の輪と今の利得（`bandMotion`）。
- **実測**（release・プール 2 スレッド・予算 2 GiB。48 kHz ステレオの WAV にクリーンなコンプ（−24 dB・4:1）を足し、流し解きのあとに曲の全体を見る幅 1,200 px の表示で頼む。`long_tests::long_compressor_dynamics`）：5 分は流し解き 0.60 秒、作り始める所（10% の位置）のビン 256 のタイル（メーター）が 86.5 ms（2 回目の頼み）、曲の全体の段が 1.49 秒（区切り 36 回・1 回の最大 43.5 ms）。60 分は流し解き 6.62 秒、メーターのタイル 40.2 ms（1 回目）、全体の段 19.7 秒（区切り 468 回・1 回の最大 66.6 ms）。メーターは手を止めてすぐ出て、重ねの粗い段は流し解きのあとの裏の仕事で埋まる（手の頼みは 1 チャンクまでで、手の応えを重くしない。裏の仕事は区切りの締め切りまで流し、60 分では 1 回の区切りで平均約 5.6 チャンク）。60 分の全体の段（約 20 秒）は流し解きの約 3 倍で、段 6 の NFR の前に見直す候補（リミッターは音と系列を 2 回で描くので、コンプより重い見込み。測っていない）。

**段 6 で作ったもの・決めたこと**（2026-12-06。ADR-248。Q1〜Q4 は利用者が段 6 の計画で承認（すべて推奨）。(a)〜(d) は実測のあとの利用者の決定）：

- **決定**：
  - Q1 **手と保存**：長い音声の手は NFR-23（§18.9 の案。下の (b) で鎖とパンチを直した）、短い音声（手の中で解く境の内）の手は NFR-11 に含める。保存は NFR-24（60 分の FLAC に「イコライザ → コンプ → 正規化 → リミッター」を足して増える時間）。
  - Q2 **圧縮量の段**：release を行番号つきで測って安く直せる所を直し（下の「圧縮量の段を速くした」）、NFR-25（手を止めてからメーターまで 100 ms、流し解きのあと曲の全体まで 5 分 2 秒・60 分 20 秒、区切り 50 ms）で判定する。
  - Q3 **一括 1,000 件**：10 秒・48 kHz ステレオの WAV 1,000 件に「コンプ（クリーン −24 dB・4:1）→ リミッター（−1 dBTP）」を上書きでかける（`bench batch --audio`）。メモリは NFR-17 の一括の判定、20 件をエディタの保存とバイト列で照らす（E4）、時間は記録だけ。値は B17 で先頭から順に流した参照とビット一致。
  - Q4 **画面**：NFR-26（60 分を再生しながら、重ねを含む波形・伝達の曲線・メーターの 1 回の描画が p95 で 16.7 ms の内。曲線のドラッグで曲線と点が次の描画の内）。自己点検に `edit-dynamics` を足す。
  - (a) **手の中で解く境の推定を手の時間に合わせた**：段 1〜4 のダイナミクスの推定の係数は裏の流し解きだけの時間に合わせてあったので、境（25 ms）の近くの手は推定の約 1.5 倍かかり、NFR-11 の 25 ms を越えた（14 秒のクリーンなコンプの手 p95 29〜31 ms、12 秒の動く EQ 31.6 ms）。手の中では表を解いたあと出力の全体を描く（イコライザは M17 段 2 で手の時間に合わせてあった）。コンプのスタイルの係数を約 1.75 倍（2.0・5.1・2.45）、動く段の係数を 動くバンド × 幅² × 7.5 にした。境は 48 kHz ステレオで、クリーンなコンプ（リンク）約 15 秒 → 約 10 秒、動く EQ（4 つ動く）独立 約 13 秒 → 約 9 秒・M/S 約 7 秒 → 約 3 秒（リミッターは約 7 秒のまま）。境を越えた手は NFR-23 の裏の仕事になる。
  - (b) **鎖とパンチの目標を実測に合わせた**：鎖（8 段のイコライザ → コンプ → リミッター → 音量）は 5 分 3 秒・60 分 30 秒、パンチは 5 分 1.2 秒・60 分 14 秒（案は鎖 5 分 2 秒・60 分 20 秒、パンチ 5 分 1 秒・60 分 12 秒。段 1〜4 の手測りは裏の仕事の区切りを分け合わない形で、`bench edit` の通しでは区切りの間の手と表示の描き直しが足される）。
  - (c) **NFR-24 は 40 秒**（実測の中央値 34〜39 秒。イコライザとコンプは正規化の前なので流し解き 1 回ずつと描く 2 回、リミッターは流し解き 1 回と描く 1 回が足される）。
  - (d) **時間の判定はロードアベレージ 8 未満の回で**：8 以上の回は「記録（負荷）」として載せ、判定に数えない（`bench edit` の `QUIET_LOAD`。ほかのセッションの処理が重なると、裏の仕事の区切りと流し解きが延びる）。
- **圧縮量の段を速くした**（kura-core `edit/editor/audio/dynamics.rs`）：release を行番号つきで測ると、段の中では列の縮め（系列の最小・最大と入力・出力のピーク。NaN を除く 1 つずつの回り）が約 15% で、8 本の並びの縮め（`min_max`・`abs_peak`。`as_chunks::<8>`）にして約 2% になった。値は同じ（NaN・±∞・±0・空の列を混ぜてビットで照らす）。残り（約 88%）はコンプの核（`Machine::run`）で、値を変えずには縮まない。ビンごとの切り口の並びは窓の中で使い回す。60 分の曲の全体の段は、段 5 の手測り 19.7 秒（2 スレッド）から `bench edit` の 3 スレッドで 9.5〜10.0 秒になった（波形の作り直しと区切りを分け合う形。分け合わない形は 5.2〜5.3 秒。段 5 の鍵ごとの要約と合わせて。architecture.md §13 の M18 の実測）。
- **裏の仕事の区切りを 50 ms に収めた**（`edit/editor/audio/slice.rs`・`solve.rs`・`mod.rs`）：`bench edit` の 1 回目で、60 分のリミッター・パンチ・鎖・M/S の区切りが p95 48〜60 ms・最大 73〜93 ms になった。1 チャンクの重さが信号の大きさと鎖の段で揺れ、見積もり（半分ずつの移動平均）が遅れて追い、握る計画の表示を流し解きのあとに描いていたので。次のように直した：
  - 見積もり `Pace` は重くなったらすぐ合わせ、軽くなったら半分ずつ下げる。仕事（解析 1 つ）の頭で測り直す。
  - 流し解きは残りの時間の半分に収まる数ずつ刻む（`Limit::grant_halves`。実際の重さが見積もりの 3 倍までなら、越える量は残りの半分まで）。測り始めは測ったチャンクの数の和の 2 倍まで（1・2・6・18…。`Pace::ramp`）。
  - 裏の仕事の頼みでは、握る計画の表示を先に描き（区間が替わると描き直しが重い）、残りの時間で流し解きを進める。表示が区切りを使い切っても、流し解きは頼みごとに少なくとも 1 チャンク進める（止まらない）。取って代わられたら流し解きを進めずに返し、表示を公開したあとの中断ではその表示を返す。
  - 直したあとの `bench edit`（3 スレッド）で、途中の区切りは p95 45 ms 以下・最大 49 ms 以下になった。60 分の鎖の 3 回のうち 1 回だけ 53.3 ms（1,817 回のうち 1 回。1 チャンクの重さが見積もりの 2〜3 倍に跳ねたとき）で、未達として記録した（締め切りを早めると鎖の 60 分が 30 秒を越えるおそれがある。利用者の決定）。解き終えて新しい rev を描く最後の区切りは、新しい計画で見えている区間を描く分が重く、リミッター・鎖で 190〜260 ms（記録。NFR-20 と同じ扱い）。
- **保存・一括の通し**：S18 に `s18_streamed_dynamics_save_equals_the_whole_path`（WAV（ステレオ）→ そのまま・FLAC・Ogg Vorbis × 3 文書（コンプ → リミッター、パンチの M/S、ダイナミック EQ）と FLAC（モノラル）→ WAV の 10 通り。全体の道とバイト列・記録・ダイジェスト・警告が同じ）、B17（`b17_dynamics_recipes_match_the_sequential_render`。上書きの「コンプ → リミッター」・別名の「動く EQ」で、先頭から順に流した参照とビット一致。画像は飛ばす）。
- **計測の道具**（kura-devtools）：`bench edit` に `bench_edit::dynamics`（NFR-11 の短い音声・NFR-23〜25。`--only 23,24,25`）と「記録（負荷）」の判定、`bench batch --audio`（1,000 件・E4 の 20 件）、`mem_smoke` に `wav-compress-flac`（パンチ・実効値・比 ∞・M/S・サイドチェーン 2 段・mix 80%）と `audio-editor-60min-dyn`（60 分の通しのあとにコンプを足して流し解き、圧縮量の段を幅 1,200 px で頼み切る。持ち続ける分の上限は 78 MiB ＝ M13 の 70 MiB ＋ 置き場 `DynStore` の 8 MiB。スペクトルの面を同時に出すときは ＋16 MiB）。
- **ファズと性質テスト**（§13）：引数の対象 `dyn_args`（コンプ・リミッター・`audio.eq` v2 の動き。範囲の外・上限の前後・NaN・±∞、レート 8〜768 kHz・1〜3 チャンネル）、document・recipe・state_table の種にダイナミクス、性質テスト 4 つ（`tests/audio_props.rs`。圧縮量は 0 以下で有限・ニーの下で値が変わらない、リミッターのトゥルーピークが上限を超えない（超えたらまとめて下げたブロックを参照で見分ける）、range 0 の動きは静的な EQ とビット一致、動かない動きの差の上限）。0 dB の動くバンドは動いていなくても 0 dB で設計した段を流すので、静的な 0 dB（段を作らない）と数 ulp 違うことがある（聞こえない差。変えると `audio.eq` v2 の値が変わるので変えない）。
- **画面**（design.md §3.1「ダイナミクス」の「段 6」）：自己点検 `edit-dynamics`（⌃⌥⇧M。コンプかリミッターを選んでいるとき）、`edit-wave` に重ねの有無（`gr`）、伝達の曲線とメーターの描く時刻のループは鳴らしている間だけ回し、止まっている間はカーソル・再生の状態・段の知らせで 1 回読む。右パネルの幅が足りないときはメーターを曲線の下へ送る（列の幅 30px で固定）。
- **実測**：architecture.md §13 の M18 の実測。

### 18.9 性能の目標と、段の中で決めること

性能の目標の案（各マイルストーンの段 1・2 で測ってから決め、新しい NFR（NFR-19 から）として requirements.md に足す）。M17 の分は段 9 で NFR-19〜22 にした（→ の後。実測は architecture.md §13 の M17 の実測。ADR-241）。M18 の分は段 6 で NFR-23〜26 にした（⇒ の後。実測は architecture.md §13 の M18 の実測。ADR-248）：

| 項目 | 目標の案 |
|---|---|
| EQ の点のドラッグ：点・曲線・「前＋曲線」の後のスペクトル | 次の描画（16.7 ms）の内 → NFR-19。曲線（512 点）の往復 p95 1〜5 ms、スペクトルの面の 1 回の描画 p95 1〜2 ms（画面。達成） |
| 同じく音（手間が小さい音声。境の目安は 8 段で約 20 秒のステレオ） | NFR-11（エンジンの中 25 ms・全体 50 ms）＋替えの 60 ms → NFR-11 に含めた。15 秒・8 段の利得の手はエンジンの中 p95 17.8〜18.7 ms（達成）、画面の往復は p95 13 ms |
| 同じく音（手間が大きい音声・状態を運ぶノードより上流の手。NFR-11 の対象外） | 手を止めてから、5 分・8 段で 0.5 秒、60 分で 3 秒（裏の仕事）。その間も再生は途切れない → NFR-20。60 分は段 3 の手測り（4.6〜4.8 秒）から 5 秒にした。段 9 の実測は 5 分 0.27〜0.30 秒・60 分 3.1〜3.2 秒、その間の手 p95 2.6 ms 以下、途中の区切り 44 ms 以下（達成）。解き終えて新しい rev を描く最後の区切り（最大 62〜86 ms）は判定の外で記録 |
| コンプ 1 つ（M18） | 手を止めてから、5 分で 1 秒、60 分は M18 段 1 の実測で決める（推測：表だけで約 5 秒）→ 段 1 の実測（形 ③。ほぼ全体を圧縮する入力で 5 分 0.32〜0.50 秒・60 分 3.9〜5.9 秒。独立〜リンク）から、5 分 1 秒・60 分 8 秒にした（NFR にするのは段 6）。段 2 の `audio.compress` の実測（同じ入力）はクリーン 5 分 0.43〜0.49 秒・60 分 3.9〜6.0 秒、オプト 0.44〜0.56 秒・4.9〜6.7 秒、パンチ 0.77〜0.98 秒・9.2〜11.8 秒で、パンチだけ 60 分 12 秒にした（帰還は標本ごとの計算が直列につながる。ADR-244）⇒ NFR-23。パンチは実測に合わせて 5 分 1.2 秒・60 分 14 秒にした。`bench edit`（3 スレッド）でクリーン 5 分 0.55〜0.59 秒・60 分 6.3〜6.5 秒、オプト 0.59〜0.64 秒・7.0〜7.5 秒、パンチ 1.01〜1.07 秒・11.9〜12.3 秒（達成）。短い音声（境の内。推定を手の時間に合わせてクリーンで約 10 秒まで）の手は NFR-11 に含めた（10 秒のしきい値の手 p95 18.1〜18.3 ms。達成） |
| リミッター 1 つ（M18 段 3） | 手を止めてから、5 分で 1.5 秒・60 分で 16 秒（段 3 の実測：ほぼ全体が上限を超える入力で 5 分 0.51〜1.14 秒・60 分 6.1〜14.4 秒。独立〜リンク・先読み 20 ms。ADR-245。NFR にするのは段 6）⇒ NFR-23。`bench edit` で 5 分 1.08〜1.19 秒・60 分 12.4〜12.6 秒（達成）。短い音声（約 7 秒まで）の手は NFR-11（7 秒の上限の手 p95 17.6〜18.8 ms。達成） |
| ダイナミック EQ 1 つ（M18 段 4。8 バンドのうち 4 つ動く） | 手を止めてから、独立は 5 分で 1 秒・60 分で 8 秒、M/S は 5 分で 1.5 秒・60 分で 16 秒（段 4 の実測：格子ごとに間引いた包絡線で 5 分 0.38・1.00 秒、60 分 4.6・12.0 秒。ADR-246。NFR にするのは段 6）⇒ NFR-23。`bench edit` で独立 5 分 0.49〜0.52 秒・60 分 5.5〜5.8 秒、M/S 1.18〜1.22 秒・13.4〜14.2 秒（達成）。短い音声（独立 約 9 秒・M/S 約 3 秒まで）の手は NFR-11（しきい値の手 p95 独立 9 秒 19.8〜20.0 ms・M/S 3 秒 13.6〜14.0 ms。達成） |
| EQ → コンプ → リミッターの鎖（M18） | M18 段 1 の実測と、鎖をまとめて解く口（§18.1）で決める（推測：入れ子のままなら 60 分で 15〜30 秒）→ まとめて解く口は入れず、5 分 2 秒・60 分 20 秒にした（段 3 のリミッターの「確かめて直す」段で重くなる分の余裕。NFR にするのは段 6）。段 1 の実測（eq 8 段 → クリーンなコンプ → リミッターの代わり、形 ③）は 5 分 0.95 秒・60 分 11.6〜11.9 秒。段 3 の本物の鎖（eq 8 段 → `audio.compress` クリーン → `audio.limit` リンク → gain）は 5 分 1.06 秒・60 分 12.9 秒で案に収まる。段 4 の動く EQ（4 つ動く）を頭に置いた鎖は 5 分 1.39 秒・60 分 17.2 秒（毎標本の包絡線では 60 分 22.3 秒で超えたので、格子ごとに間引いた。ADR-246）⇒ NFR-23。`bench edit` の通し（区切りの間の手と表示の描き直しが足される）の実測に合わせて 5 分 3 秒・60 分 30 秒にした。実測は 5 分 2.29〜2.47 秒・60 分 26.1〜28.1 秒（達成）、その間の手 p95 16 ms 以下。途中の区切りは 60 分の鎖の 1 回だけ 53.3 ms で、未達として記録した（ほかは 49 ms 以下。ADR-248） |
| アナライザ | 60 fps。再生位置とのずれは 1 hop の内 → NFR-21（スペクトログラムも）。60 分でスペクトルの面の描画 p95 1〜2 ms・ずれ 最大 0.5 hop、スペクトログラムのパン・ズーム p95 3 ms（画面。達成） |
| 圧縮量の重ね・伝達の曲線・メーター（M18 段 5） | 段 6 の計画で決めた ⇒ NFR-25（手を止めてからメーターまで 100 ms、流し解きのあと曲の全体まで 5 分 2 秒・60 分 20 秒、区切り 50 ms。実測はメーター 42〜43 ms、曲の全体 5 分 0.66〜0.72 秒・60 分 9.5〜10.0 秒、区切りの最大 43.6 ms（達成））・NFR-26（60 分を再生しながら重ねを含む波形・曲線・メーターの 1 回の描画 p95 16.7 ms、ドラッグで曲線と点が次の描画の内。画面の実測は重ねつきの波形 p95 2〜3 ms・曲線とメーター p95 1 ms・ドラッグで曲線と点 p95 4〜5 ms・遅れ 0 回（達成）） |
| 保存・一括 | 表の流し解き 1 回分＋今の保存。数字は段 1 で測って決める → NFR-22。60 分の FLAC で、正規化の前に挟んだ 8 段の最小位相のイコライザで増える時間 7 秒（流し解き 1 回と、正規化の計り・書き出しで描く 2 回。案の 5 秒は描く 1 回の見込み）。実測は中央値 5.7〜6.4 秒（達成）。一括は B16 で、保存は S18 で、先頭から順に流した参照とビット一致 ⇒ M18 は NFR-24：60 分の FLAC で、8 段のイコライザ → コンプを正規化の前に、リミッターを後ろに足して増える時間 40 秒（中央値 33.8〜39.4 秒。達成）。一括は B17、保存は S18、1,000 件は `bench batch --audio`（時間は記録） |

段の中で決めること：

- `STATE_GRID` の値と状態の表の正規の形（段 1 で凍結）→ 65,536 と `kura-state` 版 1 に決めた（§18.1 の「段 1 で作ったもの」。ADR-233）
- チャンネルをまとめて描く口・鎖をまとめて解く口を入れるか（§18.1）→ まとめて描く口は入れた。まとめて解く口は M18 段 1 で決め直す（ADR-233）→ M18 段 1 で、入れないと決めた（§18.1・ADR-243）
- 手ごとに正で描く境（手間）と、ドラッグ中に描く区間（§18.3）→ 境は段 2 で実物で測って決めた（§18.5。推定時間で 25 ms。ADR-234 (6)）。ドラッグ中に描く区間は段 3
- シェルフ・チルトの式、フィルタの形（§18.5）→ 段 2 で決めた（シェルフはアナログの原型（RBJ と同じ 2 次）の極をインパルス不変で写し、分子を 48 点の格子の最小二乗で合わせる。チルトは 1 次。カットは Butterworth の 2 次の重ね。§18.5 の「段 2 で決めて作ったもの」。ADR-234）
- 直線位相の版・長さの梯子・窓・ブロックと、長い音声の重さの扱い（§18.6）→ 段 7 で決めた（v1 のまま。L = 2^k + 1・Kaiser β 4・C 16・B = 2^k。漸進描画は入れず、重い核の手は操作中だけ握る計画で描く。ADR-239）
- STFT の窓・帯・量子化・dB の範囲（§18.4）→ 段 4 で決めた（窓・帯・正規化・量子化は §18.4 の「段 4 で作ったもの」。ADR-236）。表示の dB の範囲・傾き・落ちる速さは段 5 の画面で
- ソロのキーと鳴らす帯、試聴用の計画のキャッシュと予算（§18.7、design.md）→ 段 6 で決めた（ソロはフロントの Web Audio のバンドパス・Q を押している間・鳴らす帯は design.md。試聴の計画は確保を分けずに extra に数え、試聴の握る計画は持たない。ADR-238）
- スペクトログラムの色の塗り方（design.md）→ 段 8 で決めた（Rust は u8 の強さを配り、フロントがトークン `--spectro-0〜4` から作る色の表で塗る。時間の縮小はパワーの平均。§18.4 の「段 8 で作ったもの」。ADR-240）
- コンプの利得の計算の間引き（§18.8）→ M18 段 1 で決めた：間引かず毎標本、ニーの下と圧縮量 0 で省き、近似の log2・exp2 にする。小さい圧縮量は 1e-4 dB で 0 にする（§18.8 の段 1。ADR-243）
- オプトの入力に応じた release の定数、パンチの静的な曲線（§18.8）→ M18 段 2 で決めた：release × 0.1・12 dB、パンチは帰還の式のまま（§18.8 の段 2。ADR-244）
- リミッターの確かめて直す段の K・N・V と余裕（§18.8）→ M18 段 3 で決めた：K 1,024・N 8・V 99・c_t = 上限·(1 − 2^−20)・狙い c_t·(1 − 2^−13)・主の段の余裕 0.005 dB（§18.8 の段 3。ADR-245）
- ダイナミック EQ の格子 G・刻み Δ・包絡線の場所（§18.8）→ M18 段 4 で決めた：G 32・Δ 0.05 dB、包絡線は格子ごとに間引く（検出のフィルタは毎標本、格子の中の最大で平滑を 1 歩。§18.8 の段 4。ADR-246）

危うい所：

- 状態の表を作る時間と鎖の入れ子が見積もりより大きい → 段 1 で最初に測る。段の数の上限を置く。鎖をまとめて解く口を検討する。→ 段 1 で測った：表は推測の 1.7〜5 倍重く、段の数の上限は必須（段 2）。入れ子の流し解きは段の数にほぼ比例（§18.1）。→ M18 段 1 で測った：コンプの表は近似の対数で 5 分 0.3〜0.5 秒、eq → コンプ → リミッターの代わりの鎖は 60 分で約 12 秒（入れ子のまま。まとめて解いても縮むのは 23% まで。§18.8 の段 1）。
- 長い音声で、動かしている間の音が古いままなのが使いにくい → 段 3 で途切れない道を作り、段 5 で触って近似の道を入れるかを決める。→ 段 3 で途切れない道を作った（§18.3・ADR-235）。段 5 で触って、近似の道は入れないと決めた（§18.3 の「長い音声の近似の道は、触ってから決める」・ADR-237 (11)）。
- 手ごとに正で描ける境が短い（約 20 秒）→ 効果音には足りるが、曲では NFR-11 の対象外が増える。段 2 で測って利用者と決める。→ 段 2 で測った：8 段で約 18.6 秒・24 段で約 6.2 秒（M4 Max・3 スレッド）。曲の長さでは対象外になるので、段 3 の途切れない道が要る。
- WebKit でアナライザとスペクトログラムを 60 fps で描けるか → スペクトログラムはタイル、canvas は線と点だけにする。→ 段 8：スペクトログラムは塗ったタイルを ImageBitmap で持ち、描くのは `drawImage` で伸ばすだけ（自己点検の `__kuraSpectrogramCheck()` で測る）。
- 引数の多い操作の凍結 → v1 で出す型・範囲を絞り、足すときは版を上げて `migrate` を書く。M18 を見込んで M17 でフィルタの形を決める。
- ADR-177 の改訂が 3 つ（上部の中央・音量を合わせて聞く・メーター）と ADR-176 (2) の改訂が重なる → M17 段 3・5 と M18 段 5 で design.md・requirements.md を改めるときにまとめて見直す。→ M17 段 9 で読み合わせた：M17 の分（上部の中央の表示の切り替え（段 8 でスペクトログラムを足した）・音量を合わせて聞く（段 6）・NFR-11 の注の ADR-176 (2) の改め）は design.md・requirements.md と食い違いがない（design.md のカプセルの上の段の並びに［音量を合わせて聞く］が抜けていたので足した）。残り（メーター）は M18 段 5。→ M18 段 6 で読み合わせた：メーターはコンプレッサー・リミッターを選んでいるときの右パネル（伝達の曲線の横）だけで、ラウドネスは数字だけのまま（design.md の「ラウドネス」に注を足した）。requirements.md の NFR-11 の注（ADR-176 (2) の改め）は、ダイナミクスの境（推定 25 ms）で読み替えるだけで食い違いはない。

## 19. 画像の調整と効果（M19 の計画）

M19（画像の調整と効果）で作るものの仕様（2026-12-18 の計画。ADR-249・ADR-251）。画面は docs/design.md §3.1（段 7 で書く）。段ごとに実装し、段の中で決めること（§19.9）と実測をこの節に書き足す。M19 は今の線形の操作の鎖のまま作る（枝分かれ・マスクは M20・M21）。計画と各段は「実装 → /verify → 別のセッションの見直し → 直し → コミット」で進める（ADR-251 (9)）。計画の最初の版（1e7ab15）は別のセッションの見直しで 35 の指摘を受け、この版で直した（ADR-251 (10)）。

- **ねらい**：写真の基本の補正（露出・トーン・レベル・カーブ・色）と、よく使う効果（ぼかし・シャープ・ビネット・ノイズ）と、傾きの補正を、決定性と版の約束（§8）の上で作り、エディタと一括加工で同じ値にする。式は Photoshop・Pixelmator・Lightroom の慣例に近い形を選ぶが、それらの値の再現は目標にしない。
- **対象外（M19）**：局所のトーン（場所ごとに変わるハイライト・シャドウ）／選択範囲・マスクに限った調整（M21）／色の変換・作業の色空間（M20）／LUT ファイル（.cube）の読み込み／RAW の現像・HDR（ADR-249 (5)）／フレームの列の任意の角度の回転と自動の操作／トリムしたフレームの列（今の持ち上げはキャンバスいっぱいのフレームの列だけ。§7.1）。
- **後の候補**：局所のトーン（ガイデッドフィルタなど）、輝度だけに当てるトーン（今は R・G・B に同じ曲線）、白黒の 6 色の重み（Photoshop の白黒の調整）、ノイズの除去・明瞭度・かすみの除去、.cube の LUT、トリムしたフレームの列への持ち上げ、フレームごとに変わるノイズ。

### 19.1 共通の約束

- **操作の分け方**：調整ごとに 1 つの操作（ADR-251 (2)）。ID は調整が `adjust.*`、効果が `filter.*`、回転は `image.rotate`。どれも v1。
- **画素の形式**（`value::PixelFormat` の 9 つ。§5.2 の一覧は段 1 で 9 つに直した）：Gray8・GrayA8・Rgb8・Rgba8・Gray16・GrayA16・Rgb16・Rgba16・Indexed8。
  - **グレーを RGB に広げる**（ADR-251 (6)）：Gray8 → Rgb8、GrayA8 → Rgba8、Gray16 → Rgb16、GrayA16 → Rgba16（値は R = G = B。大きさは 3 倍か 2 倍）。
  - **アルファを足す**：`imaging::pixels::with_alpha`（Gray8 → GrayA8、Rgb8 → Rgba8、Gray16 → GrayA16、Rgb16 → Rgba16）。
- **グレーの入力をどうするか**（推論で引数から決まる。段 1 から）：
  - グレーのまま：露出・トーン・反転・ポスタリゼーション・しきい値・自然な彩度（グレーでは何も変わらない）・色相彩度明度の調整のモード（グレーの軸を保つ行列なので灰色のまま）・チャンネルミキサーのモノクロ・ぼかし・アンシャープマスク・ビネット・モノクロのノイズ・自動の操作（グレーの R・G・B のヒストグラムは同じなので中立になる）、R・G・B が既定のままのレベルとカーブ。グレーのまま計算するときは、灰色 (v, v, v) を入れて R の値（表の操作は R の表、行列の操作は 1 行目）を書く。色を混ぜる行列は f64 では各行の和がちょうど 1 にならないので、RGB に広げてから当てた値とは四捨五入の境で G・B が 1 違いうる（性質テストは、色相彩度明度で明度も動かしたときの G・B だけ差 1 まで許し、ほかはちょうど同じことを見る。段 2）。
  - RGB に広げる：既定でない引数のホワイトバランス・カラーバランス・色のモードのチャンネルミキサー・色相彩度明度の色付けのモード・色のノイズ、R・G・B のどれかが既定でないレベルとカーブ。
- **恒等の近道**：引数が既定（恒等）なら、形式も含めて入力をそのまま返す（推論も入力の形のまま）。当てるときに表がすべてのチャンネルで恒等になった（丸めで恒等になった場合を含む）ときは、推論した形式が入力と同じならタイルを共有して入力を返し、違えば値を変えずに推論の形式へ広げて返す（推論は引数で決め、表の中身では決めない。形が推論と食い違うと `Internal` になるため）。
- **Indexed8**：位置によらない画素ごとの操作（調整のすべて。自動の操作を含む）はパレットの色に当て、Indexed8 のまま（番号は変えない。同じ色が 2 つできてもまとめない）。位置か近傍に依る効果（ぼかし・アンシャープマスク・ビネット・ノイズ）は Rgba8 になる。回転（`image.rotate`）は補間も透明余白も生じない 90° 倍数（`size: None` の 0°・±180°・±90° `expand`、および 90° 倍数の `crop`）は Indexed8 のまま保ち、それ以外の 90° 倍数（`keep`・`size` 指定の `expand`）と任意角は Rgba8 になる（推論で分かる。§5.2・§19.5）。
- **フレームの列**：調整・効果は各フレームに当てる（`Lift::PerFrame`。持ち上げられるのはキャンバスいっぱいのフレームの列だけで、各フレームの画像の座標がキャンバスの座標と同じ。ノイズは各フレームで同じ位置に同じ値になる）。自動の操作は `Lift::None` で 1 枚の画像だけ（解析を申告する操作は持ち上げられない。§11.2。フレームの列は推論で断り、［自動］の口も出さない）。回転も 1 枚の画像だけ（v1）。
- **アルファ**：調整は色のチャンネルだけを変え、アルファは変えない（α = 0 の画素の色にも当てる。パレットに当てたときと同じ値にするため）。ぼかし・回転は線形光の乗算済みで混ぜる（α = 0 の色は 0 になる。リサイズと同じ）。アンシャープマスクは符号化された値をアルファで重みを付けてぼかす（§19.4）。
- **計算する空間**（ADR-251 (1)）：v は符号化された値（0〜1。v = c/M、M は 255 か 65535）、L は線形光（sRGB の伝達関数。Display P3 も同じ曲線）。線形光で計算するのは露出・ホワイトバランス・ぼかし・ビネット・回転。ほかは符号化された値で計算する。
- **線形光への行き来**（凍結する）：線形光で計算する操作は、`imaging::resample` と同じ部品を使う。行きは 8・16 ビットの `dec` の表（f32）、戻りは `encode`（`decode((v + 0.5)/M)` のしきい値の表で、いちばん近い符号化の値を選ぶ）。線形光の表の操作（露出・ホワイトバランス）は、表の各項目を `encode(f32(f(f64(dec[c]))))` で作る。段 1 で、resample の中のこの部品を値を変えずに `imaging` の共通の場所へ切り出す。
- **表の操作**（チャンネルごとに独立で、位置によらない操作：露出・ホワイトバランス・トーン・レベル・カーブ）：チャンネルごとの表（8 ビットは 256 個、16 ビットは 65,536 個）を作り、当てるときは整数で引く。符号化された値の表の操作（トーン・レベル・カーブ）の各項目は、f64 で `⌊clamp(f(c/M), 0, 1)·M + 0.5⌋`。項目は独立に求まるので `par_blocks` で分けて作ってよい。超越関数は `crate::math`（`Numeric::Float`。ゴールデンはターゲットごと）。
- **画素ごとに色を混ぜる操作**（色相彩度明度・自然な彩度・カラーバランス・チャンネルミキサー）：画素ごとに f64 の四則と `crate::math` だけで計算し、四捨五入して戻す（式を凍結する。ADR-249 (8)）。ホワイトバランスは ADR-249 (8) では混ぜる操作に数えていたが、チャンネルごとに独立なので表の操作に分け直した（ADR-251 (10)）。
- **整数だけの操作**（反転・ポスタリゼーション・しきい値・ノイズ）：`Numeric::Exact`。
- **輝度 Y と灰色の係数**：Rec. 709 の係数 0.2126・0.7152・0.0722 にそろえる（f64 の Y、色相彩度明度の行列、チャンネルミキサーのモノクロの既定）。整数の Y（しきい値）は §5.2 のグレーへの変換の式。Display P3 の画像でも同じ係数を使う（M20 で作業の色空間を入れるまで）。
- **範囲**（`reach`）：表の操作・画素ごとの操作・ビネット・ノイズは `Same`。ぼかし・アンシャープマスクは近傍の型（§19.4）、回転は回転の型（§19.5）。
- **プレビューの段**（`Op::preview`）：表の操作・画素ごとの操作・ビネットは `Scaled`（引数はそのまま）。ぼかし・アンシャープマスクは半径を 2^k で割る（下限 0.1 を下回ってよい。引数の範囲を見るのは読み込み（`parse`）だけで、段の引数は通らないので、操作の `infer` では範囲を見直さない）。ノイズは量を 2^k で割る（等倍のノイズを box で縮めた値の標準偏差に合わせる。そのため `amount` は小数）。回転は §19.5。§12.7 の表に段ごとに足す。
- **メタデータ**：調整・効果はすべて保つ。回転は §19.5。
- **引数の種類**：新しい種類は `Levels`（チャンネル 1 つのレベル）・`Curve`（点の列）・`MixerRow`（`{r, g, b, constant}`）。カラーバランスは平らな 9 つの小数の引数にする（画面で 3 つの範囲に分けて出す）。表示の条件（`Visible`）は列挙の引数だけを鍵にできるので、色相彩度明度・チャンネルミキサーのモードは列挙にする。段 4 では画面に出さない内部固定引数の印 `ParamSpec.hidden` を足した（`image.rotate` の `size`）。単位に `Ev` を足す。新しい種類は E53（`param_origin`）にも載せる（段 1 で `Levels`・`Curve`、段 2 で `MixerRow` を `free`、段 4 で `Size` を `source` として載せた）。フロントの `controlFor` は段 1・2 では数の欄で組み、専用の部品は段 7。
- **§5.2 を改める所**（その段で直す）：形式の一覧（段 1 で直した）／「色を計算する操作は RGB(A) の 8/16 ビットだけを受ける」（M19 の調整はグレーを受け、Indexed8 をパレットのまま扱う。段 1 で直した）／「f32 と線形光はフィルタの行の帯の中だけ」（露出・ホワイトバランスの表は段 1 で直した。ぼかし・ビネットは段 3 で直した。任意角の回転のタイル内有効入力窓と `Indexed8` の扱い・`Tables::encode` 共有は段 4 で直した）。
- **テスト**（§17 に E58 から段ごとに足す）：ゴールデン（追記）・適合（`examples`・引数のファズ）・性質。性質は、恒等の引数で入力と同じ／単調な引数（レベルの ob ≤ ow、y が減らない点の列のカーブ、トーン・露出）で表が単調／パレットに当てた値と Rgba8 に広げてから当てた値の一致／カーブが点を通り、はみ出さない／ぼかしで一様な画像が変わらない／範囲の描画と全体の描画の一致（`reach_is_sound`）／回転の §19.5 の等しさ／自動補正の式。解析を申告する自動の操作は、E26 の対の表（`reads`・`FAKES`）・`register_analyses`・`goldens-analysis` にも足す。E32（`preview_approximates`）は、ノイズを画素の差でなく標準偏差で比べる（段の値は段の座標で別の乱数を引くため）。

### 19.2 調整の操作（段 1・2）

記号：`clamp` は [0, 1] に切る。t_X は引数 X / 100（−1〜1）。定数（a・k_*）は段 1・2 でゴールデンと一緒に凍結した（§19.10）。

| 操作 | 引数（既定） | 式 |
|---|---|---|
| `adjust.exposure`（段 1） | `ev` −5〜5、0.01 刻み（0） | `L′ = L·2^ev`、`v′ = enc(min(L′, 1))` |
| `adjust.tone`（段 1） | `brightness`・`contrast`・`highlights`・`shadows`・`whites`・`blacks` 各 −100〜100（0） | 下の 4 つをこの順に重ねた 1 本の曲線 T を、R・G・B に同じく当てる |
| `adjust.levels`（段 1） | `master`・`red`・`green`・`blue` 各 `{inBlack, inWhite, gamma, outBlack, outWhite}`（0・1・1・0・1。値は 0〜1、gamma は 0.1〜10） | `x = clamp((v − ib)/(iw − ib))`、`v′ = ob + (ow − ob)·x^(1/γ)`。チャンネルを先に、全体を後に当てる。`iw − ib ≥ 0.5/255`（f64 では隣り合う 8 ビットの値 b/255・(b+1)/255 の差が 1/255 を下回ることがあるので、半分の幅で比べる）。`ob > ow`（反転）は許す |
| `adjust.curves`（段 1） | `master`・`red`・`green`・`blue` 各 点の列 `[[x, y], …]`（2〜16 点。x は狭義の増加。どれも 0〜1）（`[[0, 0], [1, 1]]`） | 単調な 3 次のエルミート（Fritsch–Carlson。下）。最初の点より左・最後の点より右は端の y。チャンネルを先に、全体を後に |
| `adjust.invert`（段 1） | なし | `c′ = M − c` |
| `adjust.posterize`（段 1） | `levels` n 2〜255（4） | `q = ⌊(2c(n − 1) + M) / 2M⌋`、`c′ = ⌊(2qM + (n − 1)) / 2(n − 1)⌋` |
| `adjust.threshold`（段 1） | `level` 1〜255（128） | 整数の輝度 Y（8 ビットの尺度。16 ビットはしきい値を 257 倍して比べる）が `level` 以上なら M、未満なら 0 を R・G・B に（グレーはその 1 つに） |
| `adjust.white_balance`（段 2） | `temperature`・`tint` 各 −100〜100（0） | 線形光で、利得 `g_R = 2^(k_t·t_T)`・`g_G = 2^(−k_g·t_U)`・`g_B = 2^(−k_t·t_T)` を `n = 0.2126g_R + 0.7152g_G + 0.0722g_B` で割って掛け、1 で切る（灰色の輝度を保つ。k_t = 1・k_g = 0.25 で凍結。±100 で R/B を 4 倍まで動かす。1 目盛りの細かさを優先し、補正なしの白熱灯（標準光源 A で線形光の R/B が約 7.9 倍）のような極端なかぶりは 1 つでは直しきらず必要なら重ねる）。色温度は元の光源が分からない画像でも使える相対の値（ケルビンにしない） |
| `adjust.hsl`（段 2） | `mode` adjust・colorize（adjust）。adjust：`hue` −180〜180 度・`saturation`・`lightness` 各 −100〜100（0）。colorize：`colorHue` 0〜360 度（0）・`colorSaturation` 0〜100（25）・`lightness` | adjust：Filter Effects の `feColorMatrix` の `hueRotate`・`saturate` と同じ形の行列を、輝度の係数 w = (w_r, w_g, w_b) = (0.2126, 0.7152, 0.0722) で作る（下の「色相と彩度の行列」）。積 `Sat·H` を f64 で 1 つの行列にして掛け、[0, 1] に切る。続けて明度を `t_L > 0` で `v + (1 − v)·t_L`、`t_L < 0` で `v·(1 + t_L)`。最後に四捨五入。colorize：輝度 Y に上の明度を当てて明度とし、`colorHue`・`colorSaturation / 100` を色相・彩度として CSS Color 4 の HSL → RGB で作る |
| `adjust.vibrance`（段 2） | `vibrance`・`saturation` 各 −100〜100（0） | `s = max − min`、`F = (1 + t_S)·(1 + t_V·(1 − s))`、`v′ = Y + F′·(v − Y)`。F > 1 のときは、どのチャンネルも [0, 1] を出ない最大の倍率 F_max で `F′ = min(F, F_max)`（色相を保つ。v_c = Y のチャンネルは F_max の制約に入れない。Y は R・G・B の凸結合なので F_max ≥ 1）。F ≤ 1 は F′ = F |
| `adjust.color_balance`（段 2） | `shadowsCyanRed`・`shadowsMagentaGreen`・`shadowsYellowBlue`、中間（`midtones…`）・ハイライト（`highlights…`）の同じ 3 つ。各 −100〜100（0）、`preserveLuminosity`（真） | 重み `w_s = (1 − Y)²`・`w_m = 2Y(1 − Y)`・`w_h = Y²`（和が 1）で `Δ = k_b·Σ_r w_r·(t_cr, t_mg, t_yb)_r` を (R, G, B) に足す。輝度を保つなら、`Y − Y′` を 3 つに同じく足してから切る（k_b = 0.3 で凍結） |
| `adjust.channel_mixer`（段 2） | `mode` color・monochrome（color）。color：出力の `red`・`green`・`blue` 各 `{r, g, b, constant}`（%。r・g・b は −200〜200、constant は −100〜100。既定は単位の行列）。monochrome：`gray`（21.26・71.52・7.22・0） | `v′_o = Σ_c m_oc·v_c + k_o` を切る。モノクロなら `gray` の行の値を R・G・B に（RGB の入力は形式を変えない。グレーの入力はグレーのまま） |

- **色相と彩度の行列**（`adjust.hsl`。凍結する）：L は 3 行とも w の行列、I は単位の行列、h は色相の角度。
  - `H = L + cos h·(I − L) + sin h·S`。S の 1 行目 `[−w_r, −w_g, 1 − w_b]`、2 行目 `[(w_r² + w_b(1 − w_r))/w_g, w_r − w_b, −(w_r(1 − w_b) + w_b²)/w_g]`、3 行目 `[−(1 − w_r), w_g, w_b]`。S は各行の和が 0（灰色を保つ）で、wᵀS = 0（輝度を保つ）。w = (0.213, 0.715, 0.072) なら Filter Effects の値（2 行目 0.143・0.140・−0.283 は丸めた値）になる。
  - `Sat(s) = L + s·(I − L)`、s = 1 + t_S。
- **トーンの曲線 T**（段 1。各段のあとで [0, 1] に切る）：
  1. 白・黒（端点）：`x0 = 0.25·max(0, −t_K)`、`y0 = 0.25·max(0, t_K)`、`x1 = 1 − 0.25·max(0, t_W)`、`y1 = 1 − 0.25·max(0, −t_W)` として `y0 + (y1 − y0)·clamp((v − x0)/(x1 − x0))`（t_K は黒、t_W は白。x1 − x0 ≥ 0.5）。
  2. シャドウ・ハイライト：`v + a·t_S·v(1 − v)² + a·t_H·v²(1 − v)`（a 0.75）。2 つの山の傾きの絶対値の和は [0, 1] で 1 以下なので、a < 1 なら傾きは 1 − a 以上で単調。
  3. 明るさ：`v^(2^(−t_B))`。
  4. コントラスト：`p = 2^(t_C)`、v < 0.5 で `0.5·(2v)^p`、ほかは `1 − 0.5·(2(1 − v))^p`（0.5 を中心の S 字）。
  M19 のハイライト・シャドウは画像全体の曲線で、場所ごとには変わらない（ADR-251 (3)）。
- **カーブの補間**（Fritsch–Carlson。凍結する）：割線 `d_k = (y_{k+1} − y_k)/(x_{k+1} − x_k)`。接線は内側 `m_k = (d_{k−1} + d_k)/2`、端 `m_0 = d_0`・`m_n = d_{n−1}`。`d_{k−1}·d_k ≤ 0` なら `m_k = 0`。そのあと区間を k の小さい順に処理し、`d_k = 0` なら `m_k = m_{k+1} = 0`、そうでなければ `α = m_k/d_k`・`β = m_{k+1}/d_k` で `α² + β² > 9` なら `τ = 3/√(α² + β²)` を `m_k`・`m_{k+1}` に掛ける（縮めた `m_{k+1}` を次の区間の α に使う）。区間ごとに 3 次のエルミートで求める。各区間の値は両端の y の間に収まる（はみ出さない。ADR-251 (4)）。浮動小数の誤差ではみ出さないよう、求めた値をその区間の両端の y の小さい方〜大きい方に切る（`math::max`・`min`。式の上では何も変えない。区間は x の小さい順に探す。段 1。§19.10）。

### 19.3 ヒストグラムと自動補正（段 5）

- **解析 `image.histogram` v1**（整数だけ。§11.3 に足した）：1 枚の画像の R・G・B・輝度 Y の 256 の箱の数（`u64`）と、数えた画素の数 N（`count`）。16 ビットは元の 16 ビット値で `a == 0` を除外し、残りの各チャンネルを §5.2 の深さの変換（`down16(v) = ⌊(2v + 257)/514⌋`）で 8 ビットの箱へ落とし、輝度 Y は `luma(down16(r), down16(g), down16(b))` で数える（凍結）。グレーは R = G = B = Y、Indexed8 はタイルごとに 256 個の番号の頻度を数えてからパレット（`a != 0`）で畳む（未使用パレットを含めず、Rgba8 に展開して数えた値と完全一致）。アルファ 0 の画素は数えない（ほかは重みをつけずに 1 つ）。フレームの列は受けない（v1）。数える関数（`count_raster`・`count_partial`）は表示のヒストグラム（下）と共有する。ライブラリ取り込みの解析計画（`plan.rs`）には入れない。
- **自動補正の式**（純粋な関数。自動の操作の版に凍結する。端の値はどれも恒等に落とす）：
  - 自動レベル（`clip` 0〜10%、0.01 刻み（0.1）。整数の比べのため `clip_bp = ⌊clip·100 + 0.5⌋`（万分率））：N = 0 なら恒等。下の箱 `b_lo` は、その箱までの累計 `cum` が `cum·10000 > clip_bp·N`（`u128` 乗算・飽和加算）になる最小の箱、上の箱 `b_hi` は、その箱から上の累計で同じ条件になる最大の箱。`ib = b_lo/255`、`iw = b_hi/255`、γ 1、出力 0・1。`b_hi ≤ b_lo`（1 色だけの画像など）や未発見ならそのチャンネルは恒等（`b_hi > b_lo` なら `iw − ib ≥ 0.5/255` を満たす）。`perChannel`（偽）が偽なら輝度 Y から `master` だけ、真なら R・G・B から各チャンネル（`master` は恒等）。
  - 自動ホワイトバランス（`amount` 0〜100（100））：チャンネルごとに、中ほどの箱（8〜247）だけの線形光の平均 `m_c = Σ dec8[b]·n_b / Σ n_b`（`dec8 = &imaging::linear::tables(false).dec`）。どれかの Σ n_b が 0 か m_c が 0 なら恒等。`crate::math::log2` と `white_balance::K_T`（1.0）・`K_G`（0.25）で `t_T = log2(m_B/m_R)/(2k_t)`、クランプ前の `t_T` を使って `t_U = (log2(m_G/m_R) − k_t·t_T)/k_g`（ホワイトバランスの式を逆に解いたもの。一意）を求め、`(t * (amount / 100.0) * 100.0).clamp(-100.0, 100.0)`（非有限は `0.0`）を適用する（凍結）。
- **2 つの使い方**（ADR-251 (5)・ADR-256。両方作った）：
  - A：レベル・ホワイトバランスの引数パネルの［自動］（1 枚の画像のときだけ表示）。`edit_step` / `RequestQueue` に統合した `Step::AutoAdjust { node }` として実行し、`DocDelta.base` 連鎖や切り抜き解除・保存待機と競合させない。対象ノードの入力 0 の等倍指紋でまず解析キャッシュを引き、ミス時のみ入力直読み・値キャッシュ・部分計画（プール外 `admit_preview` ＋ `render_area(&prefix_plan, ..., Area::All)` で下流の `cache.last` や `focus` ピンを壊さない）から `image.histogram` を解いてキャッシュへ登録し、上の関数（自動レベルは既定の `clip = 0.1`・`perChannel = false` で `master` を設定し `red`・`green`・`blue` を既定恒等へ戻す；自動 WB は `amount = 100.0`）で求めた引数を `Edit::SetParams` の 1 手（取り消し 1 手）として確定する。文書には数が残る。
  - B：操作 `adjust.auto_levels`（`clip`・`perChannel`）と `adjust.auto_white_balance`（`amount`）。`Lift::None`・1 枚の画像だけ。グレー入力は出力もグレーのまま維持する（`auto_white_balance` はグレー入力や `amount == 0` で `needs` 空・`Reach::Same`、`amount == 0` のみ `Numeric::Exact`・他は `Float`）。`image.histogram` を申告し（§11.2）、一括加工ではアイテムごとに決まる。
- **B のプレビューの段（案 1 を採用・実装。ADR-256）**：
  - **案 1（`Preview::ScaledFullAnalysis`）**を採用した（§12.7）。線形の鎖の継ぎ目は「最後の有効な `FullOnly`」と「最後の有効かつ解析を申告する `ScaledFullAnalysis` の直前」の後ろのほうに 1 つだけ置き（自動操作が 2 つ並べば最後の自動操作の直前が継ぎ目になり、手前の自動操作は等倍で実行）、継ぎ目直後の自動操作は `PlannedNode::need_ports` に等倍の継ぎ目ポートを結んで解析を等倍で解き（キャッシュ鍵は等倍計画・［自動］と完全共有、`focus_pins` でも解析をピン固定）、`Op::apply` だけを段 k の値へ当てる。解析キャッシュと `SEAM_NODE` が両方当たる高速パス（`!verify_hits`）では未キャッシュの等倍上流ノードを実行せず、`estimate.rs` でも過大計上しない。`image_regional` は変えず全体描画のままとし、座標依存の解析（将来の操作）には `LevelFallback::Analysis` を温存する。自動の操作の引数変更は NFR-11（25 ms）内で動作し、自動の操作より上流の手は等倍の再描画と解析を伴うため NFR-11 対象外として実測を記録する（§19.10）。
- **表示のヒストグラム（`edit_histogram`・ADR-256）**：手を止めたあと（アイドル時）、出力の `frame` 全体を粗い段（長辺 ≥ 512 px の最粗段 `coarse_level_for_long_edge`。Indexed8・フレームの列・`Dim::AtMost` 等は段 0）で描いた値（段 7 の傾き提案とも共有可能な内部口 `render_coarse_whole`）から、`count_partial`（`count_raster` を共有）で数えて IPC `edit_histogram(session, frame)` で送る（`{ rev, frame, r, g, b, y, count }?`）。段の値なので解析キャッシュには登録せず、出力指紋＋フレームごとに最大 8 件をセッション内でキャッシュする。`render_area(..., Area::whole_frame(frame))` を使い、`SEAM_NODE` の `cache.last` は保存・復元して表示段とのピンポンを防ぎ、進行中の表示（`edit_step`・`edit_view`）を止めず新しい要求が来たら即中断して null を返す（フロントは古い `rev` や null を破棄する）。フレームの列は表示しているフレーム 1 枚を数える。ヒストグラムの本格的な描画 UI と傾き提案の Vision 連携は段 7 のモック承認へ送る。

### 19.4 効果（段 3）

- **近傍の届く範囲**：`Reach::Neighborhood { rx, ry }`（出力の画素は入力の同じ位置の ±rx・±ry の矩形に依る。前へ写すのも同じ幅で広げる。画像の外は端の画素を延ばすので、縁のタイルも矩形を画像の中に切るだけ）。`reach_is_sound` の性質テストに加える。
- **描き方と作業領域**：固定小数の作業は 1 画素 16 バイト（u32 × 4）になるので、画像全体を作業の形にしない。実支持半径 `r ≤ 64` は 1 タイルごと、`r > 64` は最大 2 タイル列（512 px 幅）の縦帯に分け、縦方向を 3 段の流しリングバッファで描く（σ 250・Rgba の等倍でも 1 仕事あたり約 11.2 MiB（11,702,272 B）、画像高さに依らない。§19.10）。`work_bytes` を段 3 で申告し（回転は段 4。`work_bytes_are_declared_where_values_are_multiplied`）、`mem_smoke` に 24MP・σ 250（Rgb8・Rgba8）を足した。
- **`filter.gaussian_blur` v1**（`radius` = σ。0〜250 px、0.1 刻み（2）。0 なら入力をそのまま）：
  - 線形光の乗算済みを固定小数の整数（2^24 倍。u32）にし、和は u64 の整数で取る（足す順によらず同じ値になるので、範囲の描画で窓・タイルの分け方によらない）。最後に色をアルファで割り、`encode` で戻す（リサイズの 4 と同じ）。
  - σ ≥ 2：箱のぼかしを横に 3 回・縦に 3 回（Filter Effects の `feGaussianBlur` の近似。`d = ⌊σ·3√(2π)/4 + 0.5⌋`。d が奇数なら中心の幅 d を 3 回、偶数なら左に半画素寄せた幅 d・右に寄せた幅 d・中心の幅 d + 1）。各回は「窓の和 / 幅」を整数で四捨五入。手間は σ によらない。
  - σ < 2：本物のガウスの核（半径 ⌈3σ⌉。重みは f64 の `math::exp` で求め、和が 2^16 になる整数にして端数を中心に寄せる）を横・縦に 1 回ずつ。
  - 画像の外は端の画素を延ばす。届く範囲は σ ≥ 2 で `⌈3d/2⌉`、σ < 2 で `⌈3σ⌉`（どちらも保守的）。
  - アルファのない形式はアルファを 1 として同じ道。グレーはグレーのまま。
- **`filter.unsharp_mask` v1**（`amount` 0〜500%（100）、`radius` 0.1〜250 px（1）、`threshold` 0〜255（0））：符号化された値 v と α から、上と同じぼかしの道（線形光への写しを除く）で `B = blur(v·α)`・`Bα = blur(α)` を作り、ぼかした値 `b = B/Bα`（Bα = 0 なら b = v）。チャンネルごとに `diff = v − b`、`|diff|`（8 ビットの尺度。16 ビットはしきい値を 257 倍して比べる）がしきい値未満なら変えず、ほかは `v′ = clamp(v + amount·diff)`。アルファは変えない。
- **`filter.vignette` v1**（`amount` −100〜100（−50。負で暗く、正で明るく）、`midpoint` 0〜100（50）、`roundness` −100〜100（0）、`feather` 0〜100（50））：
  - 中心からの正規化した座標 `u = (x + 0.5 − W/2)/(W/2)`、`w = (y + 0.5 − H/2)/(H/2)`（W・H は画像。持ち上げのフレームも同じ）。丸さ r > 0 は円に寄せて `u·lerp(1, W/m, r)`・`w·lerp(1, H/m, r)`（m = min(W, H)）、r < 0 は角を残して指数 `p = 2 + 6|r|`（r ≥ 0 は p = 2）。`d = (|u|^p + |w|^p)^(1/p)`。
  - `e = smoothstep(m0 − f0/2, m0 + f0/2, d)`（`m0 = lerp(0.4, 1.4, midpoint)`、`f0 = lerp(0.05, 1.5, feather)`）。
  - 線形光で、暗く（a < 0）は `L·(1 + a·e)`、明るく（a > 0）は `L + (1 − L)·a·e`。戻りは `encode`。
  - `|u|^p`・`|w|^p` は列・行ごとの表にし、画素ごとの超越関数は `(·)^(1/p)` だけ（p = 2 は `sqrt`）。
- **`filter.noise` v1**（`amount` 0〜100、小数（10）、`monochrome`（真））：
  - 乱数：流れ = 画素の行 y、1 画素に k 語（モノクロ 4、色 12）で `word = x·k`（色はチャンネル c の 4 語を `x·12 + c·4` から）。`rng_at` の約束どおり。生成器は画素ごとに作らず、行の区間の先頭で 1 回作って順に読む（値は同じ）。
  - 値：4 つの u32 の和から平均を引いた `D = Σu − (2^33 − 2)`（Irwin–Hall。正規に近い。標準偏差は 2^32/√3）。量を整数 `A = ⌊amount·2^16/100 + 0.5⌋` にし、`n = (D·A·K·M + 2^79) >> 80`（i128 の算術シフト。`K = ⌊(√3/4)·2^32 + 0.5⌋ = 1_859_775_393`（`0x6ed9_eba1`））を足して [0, M] に切る。標準偏差は符号化の値の尺度で `0.25·amount/100`。整数だけ（`Numeric::Exact`）。
  - モノクロは 1 つの値を R・G・B に、色のノイズはチャンネルごとに別の値。

### 19.5 任意の角度の回転（段 4）

- **`image.rotate` v1**（`angle` −180〜180 度、0.01 刻み（0）、`canvas` crop・keep・expand（crop）、`filter` nearest・bilinear・lanczos3（bilinear）、`size`（null か `{w, h}`。null）。`size` は `.source().advanced().hidden()`（`ParamKind::Size`、E53 の `origin` は `source`、`ParamSpec.hidden = true` で画面・詳細・要約に出さない。ただし `OpsPanel` は非表示引数への検証指摘を消さずノードの `role="alert"` に出す））。
- **向きと写し方**：正の角度は画面で時計回り（y が下向きの座標）。回転の中心は画像の中心 `(W/2, H/2)`（画素の境の座標）。出力の画素の中心 `(ox + 0.5, oy + 0.5)` を逆に回して入力の座標 `(sx, sy)` を求め、`filter` の核で線形光の乗算済みを畳む。`bilinear`・`lanczos3` は `imaging::resample` と数式として同じ K の 2 次元の積 `K(dx)·K(dy)`（重みは f64 で求めて正規化し `f32` にする）。`nearest` は逆に写した点を含む画素 1 つ（`⌊sx⌋`・`⌊sy⌋`。積の核ではない）。`sin`・`cos` は `crate::math`。
  - **`lanczos3` の凍結式**（軸ごと 6 タップ `base - 2 ..= base + 3`）：`u = coord - 0.5`、`base = floor(u)`、`f = u - base`（IEEE 754 丸めで `u ∈ [-2^-53, 0)` のとき `f == 1.0` となる特異点は `base += 1; f = 0.0` に正規化する。`bilinear` も同じ正規化を行う）。`f > 0.5` の桁落ちと非対称性を根絶するため、`f > 0.5` のときは `g = 1 - f ∈ [0, 0.5]` で 6 タップを求めて配列を逆順反転（`reverse()`）する。`g ≤ 1e-15` は `0/0 = NaN` を防ぎ中心 1 点重み `[0, 0, 1, 0, 0, 0]`（反転時は index 3）を返す。それ以外は `sin(πg)`・`sin(πg/3)`・`cos(πg/3)` の 3 回だけを求め、加法定理で `m ∈ {-2..=3}` の `d = m - g` に対する `sin(πd)·sin(πd/3) / d²` を計算し全 6 タップの和で正規化する（`resample` の重みとはビット一致しない）。畳み込みは横→縦の順に `f32` で足し（`keep`/`expand` の画像外は `[0, 0, 0, 0]` として全 6 タップの重み和のまま畳む）、戻りは `imaging::linear::Tables::encode`。
- `canvas`（画像の外の取り方・大きさの丸めは段 4 で凍結。`abs_cos_sin(θ)` は `|θ|` を `[0°, 90°]` に折り返してから `cos`/`sin` を求め、`±θ`・`180° − θ` の対称性を保証する）：
  - `crop`（既定。傾きの補正）：回した画像の中に入る、元と同じ縦横比の最大の矩形。倍率 `s = min(W/(W|cos θ| + H|sin θ|), H/(W|sin θ| + H|cos θ|))`、大きさ `max(1, ⌊sW⌋) × max(1, ⌊sH⌋)`（`floor`）。外はほぼ読まないため、核が端から出る分は端の画素を延ばし（clamp-to-edge）、アルファのない形式はそのまま。
  - `keep`：大きさは元のまま `W × H`。画像の外は透明として畳む。
  - `expand`：回した画像の外接矩形 `max(1, ⌈W|cos θ| + H|sin θ|⌉) × max(1, ⌈W|sin θ| + H|cos θ|⌉)`（`ceil`）。画像の外は透明として畳む。
  - `keep`・`expand` はアルファを足す（`with_alpha`。ただし 90° 倍数で `size == None` かつ `rotate90` と等価になる 0°・±180°・±90° `expand` は入力形式を維持する）。`Indexed8` は補間も透明余白も生じない 90° 倍数（`size == None` の 0°・±180°・±90° `expand` および 90° 倍数の `crop`）では `Indexed8` のまま保ち、それ以外の 90° 倍数（`±90° keep` や `size: Some(...)` の `keep`/`expand`）と任意角はすべて `Rgba8` にする。
  - `size` があれば、canvas の規則で決めた矩形の中心に揃えて、その大きさで切るか広げる（外の取り方は canvas の規則のまま）。`w == 0 || h == 0` は `OutOfRange`、`> max_dim` は `TooLarge`。
  - `Dim::AtMost` 入力：`crop` の出力高さは `(W, H)` に対して非単調のため、`size == None` の `crop`（±90°・任意角とも）は保守的に `Dim::AtMost(w.max()) × Dim::AtMost(h.max())` を推論し、`apply` 側で `clamp(1, W)`・`clamp(1, H)` に収める。また `apply`/`apply_region` 冒頭で必ず `cx.limits.check` を呼んで極端アスペクト比の `expand` によるメモリ上限超えを事前に断る。
- **90° の倍数**（0°・±90°・±180°）：補間せず、画素を整数で動かすだけ（`Numeric::Exact`）。大きさは三角関数を使わず整数で決める：`±90° expand` は縦横を入れ替え、`±180°` はそのまま、`±90° crop` は `s = min(W/H, H/W)` を整数の比で求め、`W ≥ H` なら `H × max(1, ⌊H²/W⌋)`、`W < H` なら `max(1, ⌊W²/H⌋) × W` とし、`keep` はそのまま。`0°`（`size: None`）は入力をそのまま返す（タイル共有、`effect = Empty`、`SpaceMap::Identity`）。`size == None` で `expand` の `±90°` と全 `canvas` の `±180°` は `image.rotate90` と画素・形式（`Indexed8`・`Rgb8` 等を維持）・メタデータの写し（`SpaceMap::Affine`）とも完全に一致する。それ以外の 90° 倍数（`±90° crop/keep` や `size: Some(...)` 指定時）は `geom::anchor_offset(outer, inner, 1)`（偶数端数中央、奇数端数は左・上寄り）で中心揃えし（90° 倍数 `crop` は `Indexed8` 含む入力形式を維持、それ以外の `keep`/`expand` は `with_alpha(smooth_format(fmt))`）、メタデータは `SpaceMap::Reset` で警告して落とす。
- **メタデータ**：`0°`（`size == None`）は `SpaceMap::Identity`、`size == None` で `rotate90` と同じになる場合（`±180°` 全 `canvas`・`±90° expand`）は `SpaceMap::Affine`（推論で入力が `Dim::AtMost` のときは `SpaceMap::Unknown`）で写す。ほかは格子・ピボット・スライスを警告して落とす（`SpaceMap::Reset`）。
- **届く範囲**：`Reach::Rotate { angle, radius, clamp_edge, in_size, out_size }`（`maps_positions() == true`）。逆写しは出力矩形の 4 隅を逆回転して `±(radius + 1)` 広げ、`clamp_edge == true`（`crop`）では完全に外へ出たタイルでも `[0..=W-1] × [0..=H-1]` にクランプした 1 px 端範囲を残す。前写しは、`clamp_edge == true` で入力変更矩形が入力の 4 辺に接するとき出力全体を返し、接しないときは入力座標系で `±(radius + 1)` 広げてから 4 隅を順回転し、出力側にも丸め余裕 `±1`（`floor(min − 1) .. ceil(max + 1)`）を加えて出力矩形で切る。90° 倍数でも `crop` かつ `size` が回転後サイズを超える場合は端クランプ対応のため `Reach::Rotate` を使う。
- **作業領域（`work_bytes`）**：恒等および 90° 倍数は `Work::ZERO`（`0`）。任意角では出力タイル 1 枚（256×256）の最大逆回転窓（最大 `⌈256√2⌉ + 2(R + 1) + 2`、入力寸法で頭打ち）に対して、`nearest` は `raw` のみ、`bilinear`・`lanczos3` は `raw + lin`（線形光 `f32` バッファ）を `per_task` として申告する。実装も必ずクランプ後の有効入力矩形のみを `try_reserve_exact` で確保し（小入力＋大 `size` での爆発防止）、交差が空の透明タイルは `read_rect`・確保自体を省く。
- **プレビューの段**：`Scaled`。角度はそのまま、`lanczos3` は段 1 以上で `bilinear` に替える。`0°`・`±180°`（全 `canvas`）と `±90° keep`/`expand` は `size: None` を維持し、`±90° crop` と任意角（`Exact` 入力）では等倍出力の `⌈n/2^k⌉` を `size` に入れる。`Dim::AtMost` 入力でも `lanczos3 -> bilinear` と既存 `size` の縮小を行う。
- **傾きの提案**（任意。ADR-251 (7)・ADR-250）：段 4 のエンジン＋最小欄には入れず、粗い段の全体描画の口が入る段 5（表示のヒストグラム）および専用の回転 UI モックと合わせる段 7 以降で検討・実装する（`docs/research/m26-ml-survey.md` の実測では `VNDetectHorizonRequest` が風景 47.4% で未検出・建物 56% で 45°/90° 誤検出するため、単独ボタンは誤提案しやすく角度ガイド付きの回転 UI と合わせて設計する。ADR-255）。

### 19.6 Display P3 の表示（段 6。2026-12-20 実装、ADR-257）

- **前提**：ImageIO は Display P3 の写真を P3 の値のまま読み、ICC を値に付けて運ぶ（§5.2）。サムネイルは CoreGraphics で sRGB に変換して作る（`kura-mac` の `Common.swift`）ため sRGB 色域内は正しく外はクリップされる（サムネイルは現行のまま）。シアター（`<img>` で元を表示）とクイックルックは OS・WebKit が ICC を解釈する。
- **ICC 分類（`kura-engine` `imaging::icc`）**：
  - `IccKind { Srgb, DisplayP3, GraySrgb, Other }` と `classify` / `is_srgb` / `is_display_p3` / `has_srgb_transfer` / `description` を実装した。
  - 原色・TRC タグを優先判定する：`A2B0`〜`A2B2`・`B2A0`〜`B2A2`・`D2B0`・`B2D0` の CLUT / 多段変換タグ付きは必ず `Other`。`s15Fixed16Number` は符号付き `i32` で読む（Apple `Display P3.icc` の `rXYZ.z = -0.001053` が負値）。`RGB `＋`XYZ ` PCS＋`wtpt`（タグが存在する場合は D50/D65、ε = 0.01。破損・不一致は `Other`、タグ自体が欠落している簡易プロファイルは許容）＋D50 順応原色 `rXYZ`/`gXYZ`/`bXYZ`（ε = 0.005）＋`rTRC`/`gTRC`/`bTRC`（`para` funcType 3・4 は `crate::math::pow`、`curv` n ≥ 2 は折れ線補間、固定 11 標本点で `srgb_to_linear` との差 ≤ 0.003）で `DisplayP3` / `Srgb` を判定する。
  - `GRAY`＋`XYZ ` PCS＋`wtpt`（存在すれば D50/D65）＋`kTRC`（sRGB 曲線一致）は `GraySrgb`（macOS 標準の `Generic Gray Gamma 2.2 Profile.icc` で誤警告しないため。ガンマ 1.8 等は `Other`）。測色タグが一切ない最小合成プロファイルのみ `desc` / `mluc` 全レコード横断（`"Linear"`/`"PQ"`/`"HLG"`/`"scRGB"`/`"1.8"`/`"DCI"` 除外）でフォールバックする。`mluc` はデコード前に言語優先順位（`jaJP` → `ja*` → `enUS` → `en*` → 先頭）で枝刈りし、`desc`・`mluc` とも読み取りバイト上限（1,024 B）を設けて巨大入力でのメモリ増幅を防ぐ。ChaCha8 の 2,000 ケース破損変異テストに加え、`tests/fuzz_smoke.rs` と `fuzz/`（`icc` ターゲット）に組み込んだ。
- **表示色空間とタイル配信（`kura-core`・`src-tauri`）**：
  - `ImageViewInfo` / `EditImageViewDto` に `colorSpace: "srgb" | "display-p3"` と `unmanagedColorProfile: { name: string | null } | null` を追加した（`unmanagedColorProfile` は無名・破損 `Other` ICC でも `name: null` で警告が消えない構造。`warnings` には混ぜないため可逆保存の確認シートを無闇に出さない）。
  - `view::display_color_space(fmt, icc)` を `view.rs` と `tile.rs` で共有する：グレースケール形式（`Gray*`）は ICC が Display P3 でも `Srgb` とする。
  - 既定の RGBA8 タイルは `new ImageData(bytes, w, h, { colorSpace })` → `createImageBitmap(data)`（実機 WKWebView `P9` Probe C1 で P3 値保持を確認済み）。`.png` タイルは `display_color_space == DisplayP3` のときのみ元 ICC を `iCCP` として埋め込み、sRGB 時は無印とする（Probe G で RGBA8・PNG 両経路の P3 保持を確認済み）。
- **フロントエンド表示とライフサイクル（`src/features/editor/`）**：
  - **初回ロック回避と再マウント**：`drawScene.ts` は `scene.clip === null || scene.colorSpace === null`（`phase === 'opening'` 等）のあいだ `canvas.getContext('2d')` を呼ばず早期 return する。`EditorCanvas.tsx` は `<canvas key={`${openId}:${colorSpace}`} />`（同色空間の再オープン時の残像も防止）と `useLayoutEffect([openId, phase, colorSpace])` を使い、再マウント時に `pan`・`strokeCancel()` を安全解除する。`CanvasController.attach()` は既に表示中のタイルがあるマウント／再接続時の 1 フレーム空白を防ぐため同期描画を行う（なお色空間切替時は `applyView` が旧色空間タイルを `tiles.clear()` で破棄するため、新色空間タイルの到着後に描画される）。
  - **旧色空間 `ImageBitmap` 混入防止**：`CanvasController` に `colorSpaceEpoch` を持ち、色空間切替時は `++colorSpaceEpoch`・`tiles.clear()`・`fallback = null` を `markAll` より前に実行する。進行中だった旧世代（旧色空間・旧セッション）の読み込み完了／失敗時は新世代の `loadingRev` を壊さないよう `cancelLoad` せず即 `bitmap.close()` して破棄したうえで `pump()` を呼び、`MAX_LOADS` 空き枠回収後のデッドロックを防ぐ。
  - **筆の仮描画・色見本・ピッカー・警告欄**：`drawScene.ts` の `ChunkSurfaces` は色空間変化時に `<canvas>` を作り直して `display-p3` の `ImageData` を貼る。`color.ts` / `ColorPicker.tsx` は Display P3 時に `color(display-p3 r g b)` / `color(display-p3 r g b / a)`（小数 5 桁）と `linear-gradient(in display-p3 to right, ...)` を使い、`ToolSettings.tsx` と `ParamFields.tsx`（`ColorParam`）の双方へ `colorSpace` を渡す。ヘッダの `ImageMeta` に `Display P3` を添え、非対応 ICC の案内は `ImageOps` から `OpsPanel` の警告欄（`extraWarnings`）へ表示する。
- **線形光 7 操作の `ColorSpaceAssumed` 警告統一**：
  - `image.resize`（平滑・サイズ変化時）・`adjust.exposure`・`adjust.white_balance`・`adjust.auto_white_balance`（非恒等・非グレー）・`filter.gaussian_blur`（`radius > 0`）・`filter.vignette`（`amount != 0`）・`image.rotate`（任意角かつ `filter != Nearest`）の全 7 操作で `ops::util::warn_assumed_linear` を共有し、`!icc::has_srgb_transfer(icc)` のときのみ `apply` / `apply_region` 両経路で 1 回警告する（Display P3・`GraySrgb` は警告しない。新規 6 操作はノードレベル `param: None`、`resize` は既存互換で `.param("filter")` を維持）。
  - `selection::frames` の異種 ICC 混在時は ICC を落として sRGB 扱いとするため、Display P3 でも原色が変わる。ここは引き続き `!icc::is_srgb(icc)` を維持する。
- **検証**：macOS 26 実機 WKWebView の `selftest` `P9`（`docs/architecture.md` §4.2）で Probe A〜H（双方向 sRGB↔P3・RGBA8/PNG タイル・筆の仮描画・CSS グラデーション・実エディタ `/edit/...` E2E 経路＋Gray8 切替）の全自動合格を確認した。実写真によるシアター・クイックルックとの最終目視確認は利用者が `pnpm tauri dev` で行う。

### 19.7 画面（段 7。2026-12-20 実装、ADR-258）

- 承認モック（`docs/design/mockups/ImageAdjust.html`）と design.md §3.1・§6 に沿って実装した。
- **右パネル案 A（インライン・アコーディオン型、画像・音声共通）**：上部固定（画像エディタはスリム出力ヒストグラム［既定展開・1 行折りたたみ・`kura.editor.histogramOpen` 保持・折りたたみ中は `edit_histogram` を呼ばない］＋見出し「操作」・［すべて畳む］＋分類 2 列ポップオーバー［操作を追加］・画像通常時のみ［プリセット］）、中央単一スクロール（排他 1 件展開、重複 `<h3>` 廃止、既定値変化時の 1 手［リセット］、4px ポインタドラッグ 1 手並べ替え、フォーカス移動は `selectedBy === 'key'` のみ）、下部固定（出力の形式）。
- **6 種の専用調整・回転部品**：`adjust.curves`（Fritsch–Carlson 単調 3 次補間、ノード入力背景ヒストグラム、2〜16 点、0–255 整数欄、他点 `f64` 非再量子化）・`adjust.levels`（`u = 0.5^gamma`、出力反転可、ノード入力背景ヒストグラム、［自動］、他欄 `f64` 非再量子化）・`adjust.color_balance`（3 帯タブ＋色付きスライダー＋輝度を保つ）・`adjust.channel_mixer`（モノクロ切替＋出力タブ＋合計 % 表示）・`adjust.white_balance`（［グレー点スポイト］＋［自動］＋`0.1` 刻みスライダー）・`image.rotate`（Apple Vision `VNDetectHorizonRequest` による［水平を提案］＋`0.1°` 角度＋ドラッグ中 3×3 水平確認グリッド）。すべてのドラッグを `cancelParamDrag()` に統合した。
- **非破壊のホールド比較**：通常表示・`RequestQueue`・メインタイル表から完全に独立した IPC `edit_compare_view(session, viewport, target: Original | NodeInput(node))` と専用配信 `/edit/{session}/compare/{key}/{level}/{frame}/{tx}/{ty}[.png]` で描画する。`Plan::space_chain` から導出した `ImageCompareMapping`（`EditCompareMappingDto { scaleX, scaleY, offsetX, offsetY }`）により、`crop`/`pad`/`canvas`/`fit_canvas`/非等方含む `resize` でも被写体が 1 px もずれず、解除時は `compareTiles.clear()` のみで 0 ms で通常表示へ戻る。キーは `\` / `¥`（`IntlYen`）・`⇧\` / `⇧¥`（JIS の `]`/`}` 誤爆を厳密除外）。
- **ホワイトバランス［グレー点スポイト］**：`Step::WhiteBalancePick { node, frame, x, y, in_node_space }` を追加し、出力座標を `Plan::space_chain` でノード入力へ逆写像（下流が逆写像不能 `mappableFromOutput == false` のときは自動でノード入力比較表示へ切替し `in_node_space = true`）して等倍 1 画素の線形 RGB から `white_balance::solve_gray_point` で色温度・色かぶりを 1 手で設定する。
- **水平線提案**：`kura-mac`（`horizon.rs`・`Horizon.swift` の `MacHorizonDetector`）に Apple Vision `VNDetectHorizonRequest` による水平線検出 FFI を実装し、セッションの `edit_detect_horizon(session, node, frame)` から `render_coarse_whole_min_short(CoarseTarget::NodeInput)` の粗い画像を中立灰合成 RGBX8 にして錠解放後に渡し、時計回り角度（度、`0.1°` 刻み）を返す（決定的な文書計算には一切使わず、UI の提案値のみ）。
- **プリセット**：`doc::compose_at(base, recipe, at, ComposeOutput::KeepBase)`＋既存 `Edit::Replace` を `Step::ApplyPreset { recipe_id, at }` として 1 手（Undo 1 手）で適用する。`RecipeSummaryDto.ops` から画像 `each` レシピのみを抽出し、レシピ見本モードでは非表示とする。
- **形式拡張表示**：`EditImageViewDto.nodes: Vec<EditImageNodeInfoDto { id, in_format, out_format, mappable_from_output }>` を `Plan::space_chain` から返し、スタック上の最初の拡張 1 ノード（`image.convert` 除く）へ `RGB へ`／`RGBA へ` バッジと理由注記を、「操作を追加」へ挿入位置に基づく事前バッジを表示する。

### 19.8 一括加工（段 8。2026-12-20 完了、ADR-259）

- 調整 12・効果 4（種つき `filter.noise` を含む）・任意角回転 1・自動補正 2 の全 19 操作はレシピに載り、一括で当てられる（上書き・別名・編集済みへの継ぎ足し・一括 Undo とも通し確認済み）。
- **E4 バイト一致・アイテム別解析・決定性**：`batch_tests::b18_m19_image_recipes_match_editor_e4` で 7 種入力（`Rgb8` 暗暖・明寒、`Rgba8`、`Gray8`、`Indexed8`、Display P3 ICC 付き、`Rgb16`）すべてについて、実エディタ保存（`editor::open` → `Edit::Replace` → `editor::save`）と一括保存の出力ファイル BLAKE3 ハッシュがバイト単位で完全一致すること、自動補正がアイテムごとに独立に解析されること、種つき `filter.noise` がスレッド数（1 vs 4）によらずバイト一致することを確認した。さらに `kura-devtools bench batch --adjust`（640×480 JPEG 100 件・M19 10 操作レシピ・`MacDurability`）でも E4 対象 10 件の食い違い 0 件を確認した。
- **事前チェック見積もり（ADR-195）**：`batch_tests::c6_m19_precheck_work_bytes_format_widening_and_skips` で、`filter.gaussian_blur(σ=250)`・`filter.unsharp_mask(r=250)`・`image.rotate(15°, expand/crop, lanczos3)` の `Op::work_bytes` が `precheck(...).memory_peak` に確実に反映されること（同一出力サイズの `rotate(expand, nearest)` より大きいことを含む）、狭いメモリ予算での成功／`TooLarge` 予測が実一括実行結果と完全一致すること、`Gray8 → Rgb8` の 3 倍ディスク見積もり・`rotate(keep)`＋JPEG の `Loss::Alpha`・`auto_*` の音声／`Frames` に対する `NotApplicable` スキップ予測が実結果と一致することを確認した。

### 19.9 性能の目標と、段の中で決めること

段 8 の実測と利用者の承認（2026-12-20。ADR-259）により、以下のとおり目標を確定し `docs/requirements.md` の **NFR-27** および `crates/kura-engine/src/testing/bench.rs` の `TARGETS` に反映した（全実測表は `docs/architecture.md` §13「M19 の実測」）。

| 項目 | 確定した目標と結果（24MP 6000×4000・3 スレッド静穏回） |
|---|---|
| 調整・効果・回転の引数のドラッグ（24MP の段 2） | **NFR-11（エンジンの中 p95 ≤ 25 ms）**：16 ビット `levels`（65,536 × 3 LUT 毎回再構築）p95 4.94〜5.47 ms、ぼかし σ = 50 p95 9.10〜10.87 ms・σ = 250（8 ビット 9.59〜9.83 ms・16 ビット 17.65〜17.73 ms）、任意角回転 `crop` 8.61〜8.75 ms・`expand` 11.86〜12.07 ms、自動補正引数変更 2.00〜2.09 ms。すべて達成（ビネット `roundness < 0` のみ §19.10 段 3 のとおり記録して受け入れ） |
| 調整を重ねた鎖（24MP の段 2） | **NFR-11（8 ビット判定・16 ビット記録）**：典型 6 操作鎖（露出 → トーン → カーブ → 色相彩度明度 → 自然な彩度 → ビネット `roundness = 0`）の先頭 `exposure` 変更は 8 ビット p95 18.80〜21.31 ms で達成、16 ビットは p95 31.70〜32.23 ms（4 スレッド 25.37〜26.57 ms・16 スレッド 12.34〜12.81 ms。ADR-254 のとおり記録して受け入れ） |
| 自動の操作より前の手 | **NFR-11 対象外（範囲外の記録）**：案 1（`Preview::ScaledFullAnalysis`）により上流変更は等倍ヒストグラムを再計算するため対象外（`OUT_OF_SCOPE_AUTO_UPSTREAM`、3 スレッド p50 89.61〜95.97 ms・p95 92.32〜102.03 ms） |
| 保存（24MP 等倍、JPEG q90） | **NFR-27（空グラフ基準との壁時計差の中央値）**：ガウスぼかし σ = 50 **≤ 200 ms**（実測 90.2〜93.0 ms・純描画増分 +133 ms）、ガウスぼかし σ = 250 **≤ 250 ms**（実測 133.4〜137.1 ms・純描画増分 +182 ms）、任意角回転 12.5° `crop` Lanczos3 **≤ 350 ms**（実測 211.7〜216.7 ms・純描画増分 +288 ms）。すべて達成（典型 6 鎖 +287.8〜+290.4 ms・回転 `expand` PNG fast +646.4〜+648.2 ms は参考記録） |

段の中で決めること（すべて確定済み）：

- 定数（k_t・k_g・a・k_b、トーンの白・黒の幅 0.25、ビネットの m0・f0・p の範囲、ノイズの σ の尺度と K の値）→ 段 1・2・3 で凍結した（トーンの a = 0.75・幅 0.25 は段 1、ホワイトバランスの k_t = 1・k_g = 0.25 とカラーバランスの k_b = 0.3 は段 2、ビネットの m0 = 0.4〜1.4・f0 = 0.05〜1.5・p = 2 + 6|r| とノイズの標準偏差 0.25·amount/100・K = 1_859_775_393 は段 3 で凍結した。§19.10・ADR-252〜254）
- 16 ビットの表を作る時間 → 段 1 で全項目 `f(v)` 並列生成を実装し、段 8 の `bench edit`（`photo-adjust-lut-16bit`：`red`・`blue` 非恒等で 65,536 × 3 表を毎回再構築）で 3 スレッド p95 4.94〜5.47 ms と NFR-11 に十分な余裕があることを確認して確定した（ADR-252・ADR-259）
- ぼかしの描き方（窓・帯）と固定小数の桁（2^24）、本物のガウスに替える σ の境（2）→ 段 3 で適応縦帯 3 段リングバッファ・固定小数 2^24・境 σ = 2.0 で凍結した（§19.10・ADR-254）
- 回転の大きさの丸め・90° の倍数の中心の揃え方・`Reach::Rotate` の形・`size` を画面に出さない印 → 段 4 で凍結した（`crop` = `floor`・`expand` = `ceil`・`abs_cos_sin` 対称化・`anchor_offset(outer, inner, 1)`・`Reach::Rotate`・`ParamSpec.hidden`。§19.5・§19.10・ADR-255）
- 自動の操作のプレビューの形（案 1 か案 2）→ 段 5 で案 1（`Preview::ScaledFullAnalysis`・単一継ぎ目・`need_ports`）に決めて実装した（§12.7・§19.3・§19.10・ADR-256）
- P3 の PNG のタイルの扱い → 段 6 で、既定の RGBA8 タイルは `ImageData('display-p3') → createImageBitmap` を採用し、`.png` タイルも `display_color_space == DisplayP3` のとき元 ICC を `iCCP` に埋め込む形に決めて実装した（§19.6・§19.10・ADR-257）
- 元と比べるキー、プリセットの足し方（継ぎ足しの広げ方か新しい手か）と保存の場所 → 段 7 で、比較キーは `\` / `¥`（`IntlYen`）・`⇧\` / `⇧¥`（JIS の `]`/`}` 除外、ホールド比較のみ）、プリセットは既存の画像 `each` レシピ（`edit_recipes`）を `doc::compose_at`＋`Edit::Replace` による `Step::ApplyPreset` で選択直後へ 1 手差し込む形に決めて実装した（§4.3・§19.7・§19.10・ADR-258）。

危うい所：

- 色を変える操作をグレーに当てると RGB に広がり、大きさが 3 倍（GrayA は 2 倍）になる → 段 7 で `EditImageViewDto.nodes`（`Plan::space_chain` 由来）を配信し、スタック上の最初に形式拡張を起こす 1 ノード（`image.convert` 除く）の `RGB へ`／`RGBA へ` バッジと理由注記、および「操作を追加」ポップオーバーでの事前バッジを実装して解消した（§19.7・§19.10・ADR-258）。
- トーン・レベル・カーブを R・G・B に同じく当てるので、強い曲線では彩度の高い色の色相がずれる（Photoshop と同じ）。輝度だけに当てる形は後の候補。
- 画像全体の曲線のハイライト・シャドウは、局所の形（Lightroom）より不自然になる場面がある → 後の候補。
- WKWebView の P3 の canvas が期待どおりに動かない → 段 6 で実機 WKWebView（macOS 26）の `selftest` `P9` で検証し、`getContext('2d', { colorSpace: 'display-p3' })`・`ImageData('display-p3') → createImageBitmap`・`iCCP` 付き PNG タイル・筆の仮描画・CSS `linear-gradient(in display-p3 to right, ...)` のすべてが sRGB クランプなしで動作することを確認した（ただし `createImageBitmap(p3Canvas)` のみ sRGB にクランプされるため使わない。§19.10・`docs/architecture.md` §4.2・ADR-257）。
- 自動の操作のプレビューの改め方（§12.7）が段の計画の約束（等倍の部分の共有・継ぎ目）に触れる → 段 5 で案 1 と案 2 を比較・敵対的見直しに出したうえで、単一継ぎ目＋`need_ports` による案 1（`Preview::ScaledFullAnalysis`）として実装し、全トポロジ・キャッシュ追い出し・見積もり・`verify_hits` をテストで確かめた（§12.7・§19.10・ADR-256）。
- 大きな半径のぼかしは等倍で窓が大きく、作業領域と時間がかさむ → 段 3 で適応縦帯 3 段リングバッファにより作業領域を σ = 250・Rgba でも約 11.2 MiB／仕事に抑え、`mem_smoke`（24MP・σ=250）と段 2・等倍保存の時間を確かめた（§19.10・ADR-254）。

### 19.10 段の記録

**段 1（土台と表の操作）**（2026-12-18。ADR-252）：

- **部品**：`imaging::linear`（線形光の行き来。`srgb_to_linear`・8／16 ビットの `dec` と `enc` の表・`encode`）をリサイズから値を変えずに切り出した（リサイズのゴールデン・単体テストはそのまま通る）。`imaging::lut`：R・G・B の表（`Luts::build`。4,096 項目ずつ `par_blocks` で作る。3 つのチャンネルが同じ関数なら 1 つを共有）、表の項目の作り方 2 つ（`quantize`：`⌊clamp(y)·M + 0.5⌋`、`linear_entry`：`encode(f32(f(f64(dec[c]))))`）、当て方（`apply`：表、`apply_with`：画素ごとの関数。段 2 の色を混ぜる操作も使う）。グレーは (v, v, v) を入れて R を書くか、広げた形式に R・G・B を書く。Indexed8 はパレットの色に当て、範囲の描画では入力のタイルを継いでからパレットを替える。
- **操作の共通**（`ops::adjust`。`Adjust` の型）：恒等の引数は入力をそのまま返し（中止は確かめる。E24 が見つけた）、`effect` は空、`numeric_for` は `Exact`（その例のゴールデンは `*` で、すべてのターゲットで照らす）。恒等でない引数は、表を超越関数で作る露出・トーン・レベル・カーブが `Float`（ゴールデンはターゲットごと）、整数だけの反転・ポスタリゼーション・しきい値はいつも `Exact`。8 ビットの画素に書く値は 255 以下を確かめる（超えたら `Internal`。表は作るときにも確かめる。段 2 の色を混ぜる操作も同じ道を使う）。引数のない項目は既定値（`#[serde(default)]`。`audio.compress` と同じ。知らない項目は断る）。範囲は `Same`、`apply_region` は同じ当て方でタイルを選ぶだけ、プレビューの段は `Scaled`（引数はそのまま）。`work_bytes` は申告しない（表は 16 ビットでも 3 × 128 KiB で値の数倍にならない）。
- **凍結した値**：トーンの山の高さ a = 0.75（`tone::SH_GAIN`）と白・黒の幅 0.25（`ENDPOINT_RANGE`）は計画の案のまま凍結した（2026-12-18 に利用者がエディタで実際の写真に当て、±50・±100 で見比べて、案のままでよいと確かめた）。トーンの各段は引数が 0 なら飛ばす（式の上でも恒等。冪で値がずれないように）。レベルは γ = 1 と x = 0 で冪を飛ばし、既定のチャンネルは恒等として当てない。カーブの区間の値は両端の y の間に切る（浮動小数の誤差ではみ出さないため。式の上では収まる）。区間は x の小さい順に探す（点は 16 まで）。
- **引数の種類**：`ParamKind::Levels`（`{inBlack, inWhite, gamma, outBlack, outWhite}`。範囲は読み込みで見る：`ops::adjust::levels::out_of_range`）・`ParamKind::Curve`（`[[x, y], …]`。`curves::out_of_range`。型の確かめは配列）・`Unit::Ev`。E53 の表には `free` として載せた（§19.1）。フロントの欄は、レベルが 5 つの小数の欄（ない項目は既定値で埋めて送る。`LevelsParam`）、カーブは点の数だけ（点を動かす欄は段 7）。「操作を追加」の分類に「画像の調整」を足した（画像の変換の次）。
- **実測**（M4 Max・release。`tests/bench_preview.rs` の `bench_adjust_param_change`。24MP の写真に 露出 → トーン → レベル（R も変える）→ カーブ → ポスタリゼーション の鎖、1 つの引数を変えて描き直す。エンジンの中、p50／p95 ms、3 スレッド。load average 9.8〜19.6 の中で測った）：

| 深さ・段 | 先頭（露出）を変える＝鎖の 5 つを描き直す | 最後（ポスタリゼーション）だけ |
|---|---|---|
| 8 ビット・段 2 | 3.50／3.58 | 0.75／0.81 |
| 16 ビット・段 2（表を作る時間を含む） | 8.91／9.61 | 1.07／1.13 |
| 8 ビット・段 1 | 13.43／13.54 | 2.72／2.91 |
| 16 ビット・段 1 | 22.72／24.54 | 3.75／4.03 |
| 8 ビット・段 0（等倍。参考） | 53.0（最大 57.8。10 回） | 10.6 |
| 16 ビット・段 0（等倍。参考） | 75.7（最大 77.3。10 回） | 14.4 |

  24MP の段 2 は、16 ビットの 5 つの鎖でも NFR-11 のエンジンの中（p95 25 ms）に収まる。16 ビットの表（65,536 項目）を作る時間は、1 つの操作で 1〜2 ms ほど（レベルで R も変えると 3 つの表）。4・16 スレッドの値はベンチの出力に出る。

**段 2（色の調整）**（2026-12-18・定数確定 2026-12-19。ADR-253）：

- **部品**：`ops::adjust::mix`（画素ごとに色を混ぜる関数を `lut::apply_with` で当てる。入力は画素ごとに `v = c/M` を割って求め（`c/M` を表で引く形も試したが、16 ビットでは表が大きくてかえって遅かった）、出力は `⌊clamp(y)·M + 0.5⌋`（`lut::quantize`））、輝度 `luma_f`（`0.2126·r + 0.7152·g + 0.0722·b` を左から足す）、明度 `lighten`。グレーのまま描くときは (v, v, v) を入れて R を書く（段 1 と同じ道）。
- **式の凍結の細目**：
  - ホワイトバランス：倍率 `f_c = g_c / n` を先に求め、表の項目は `encode(f32(min(dec[c]·f_c, 1)))`（チャンネルごとに別の表）。0 の引数は冪を飛ばして利得 1。
  - 色相彩度明度：色相は度を `h·π/180` にして `math::cos`・`sin`。`H_ij = L_ij + cos h·(I_ij − L_ij) + sin h·S_ij`、`Sat_ij = L_ij + s·(I_ij − L_ij)`、積 `M = Sat·H` の (i, j) は k = 0, 1, 2 の順に左から足す。画素は各行を左から足して [0, 1] に切り、明度を当てる。色相 0・彩度 0 の行列は単位の行列（色相・彩度がどちらも 0 なら掛けない）。色付けは `clamp(Y)` に明度を当てて明度とし（f64 の Y が丸めで 1 を超えないよう切る）、HSL → RGB の `(n + h/30) mod 12` は 12 以上なら 12 を 1 度引く（h は 0〜360 なので 0〜20。引き算は丸めない）。
  - 自然な彩度：`s = max − min`（`math::max`・`min`）、F_max は最大と最小のチャンネルだけで `min((1 − Y)/(max − Y), Y/(Y − min))`（Y より大きい・小さいときだけ。浮動小数の引き算・割り算は単調なので、すべてのチャンネルの上限の最小とビット単位で同じ。単体テストで 10 万組を照らした）。
  - カラーバランス：`Δ_c = k_b·(w_s·t_s,c + w_m·t_m,c + w_h·t_h,c)`（この順）。輝度を保つときは `Y′` を足したあと・切る前の値で求め、`Y − Y′` を 3 つに足す。
  - チャンネルミキサー：係数は行の値 / 100、`m_r·v_r + m_g·v_g + m_b·v_b + k` を左から。モノクロは `gray` の行を 3 つに使う（R・G・B は同じ値）。
- **恒等と形式**：恒等の引数は色相彩度明度の調整のモードで 3 つが 0（色付けは彩度 0 でも輝度の灰色になるので恒等にしない）、ミキサーの色のモードの単位の行（隠れたグレーの行は見ない）、カラーバランスの 9 つが 0（輝度を保つかによらない）、ホワイトバランス・自然な彩度の 2 つが 0。恒等でない引数はどれも `Float`（ゴールデンはターゲットごと）。グレーの入力は、ホワイトバランス・カラーバランス・色付け・ミキサーの色のモードで RGB に広げ、ほかはグレーのまま（§19.1）。
- **定数**：ホワイトバランスの k_t = 1・k_g = 0.25、カラーバランスの k_b = 0.3（`white_balance::K_T`・`K_G`・`color_balance::K_B`）は計画の案のまま凍結した（2026-12-19、利用者の決定）。±100 で動く R/B は 2^(±2k_t) 倍：k_t = 0.5 で 2 倍、1 で 4 倍、1.5 で 8 倍。補正なしの白熱灯（標準光源 A）の線形光の R/B は約 7.9 倍なので k_t = 1 の 1 つでは直しきらないが、1 目盛りの細かさを優先し、極端なかぶりは必要なら重ねる前提で k_t = 1 に確定した。
- **引数の種類**：`ParamKind::MixerRow`（`{r, g, b, constant}`。4 つとも欠かせない。範囲は読み込みで見る：`channel_mixer::out_of_range`）。E53 の表には `free`。行そのものを欠いた引数は行ごとの既定。色相彩度明度・チャンネルミキサーのモードは列挙で、モードの引数を表示の条件で出し分ける。フロントの欄は、ミキサーの行を 4 つの % の欄（レベルの欄と同じ部品 `NumberGroupParam`。ない項目は既定値で埋めて行全体を送る）。
- **プレビューの段の近さ**（E32 の `preview_approximates`。段 1・2 の最大の差）：ホワイトバランス 7〜9・色相彩度明度 35〜36・色付け 15〜17・自然な彩度 52〜62・カラーバランス 9・チャンネルミキサー 7〜8（PSNR 41.0〜55.9 dB）。自然な彩度は F_max で色ごとに倍率が変わる所で差が大きい。
- **実測**（M4 Max・release。`tests/bench_preview.rs` の `bench_color_param_change`。24MP の写真に 露出 → トーン → カーブ → ホワイトバランス → 色相彩度明度 → 自然な彩度 → カラーバランス → チャンネルミキサー の 8 つの鎖、1 つの引数を変えて描き直す。エンジンの中、p50／p95 ms、3 スレッド。測り始めの 1 分の load average 3.7）：

| 深さ・段 | 先頭（露出）を変える＝8 つを描き直す | 色相彩度明度から後ろの 4 つ | 最後（チャンネルミキサー）だけ |
|---|---|---|---|
| 8 ビット・段 2 | 17.75／18.32 | 14.17／14.76 | 1.97／2.07 |
| 16 ビット・段 2 | 21.71／22.14 | 14.48／15.24 | 2.18／2.24 |
| 8 ビット・段 1（参考） | 68.18／71.28 | 55.28／56.13 | 7.62／7.80 |
| 16 ビット・段 1（参考） | 75.39／76.51 | 57.48／57.94 | 8.61／8.84 |

  24MP の段 2 は、16 ビットの 8 つの鎖でも NFR-11 のエンジンの中（p95 25 ms）に収まる。余裕は約 3 ms なので、段 3 でビネットを足した典型の鎖（§19.9）を測り直す。段 2 で 1 つの操作が足す時間（p50 の差。8 ビット）は、自然な彩度が約 6 ms でいちばん長く、色相彩度明度が約 3 ms、カラーバランスが約 3 ms、チャンネルミキサーが約 2 ms、表の操作は 1 ms 前後。段 1（拡大して見るとき）は 1 つの鎖に色を混ぜる操作を重ねると 25 ms を大きく超える。

**段 3（効果）**（2026-12-19。ADR-254）：

- **部品と描き方**：
  - `Reach::Neighborhood { rx, ry }`（`render::region`）：サイズに依らず（`Dim::AtMost` でも動作）矩形を上下 ±ry・左右 ±rx だけ対称に拡大し、u32 あふれ時は `Rects::whole()` へ保守的にフォールバックする。
  - `ops::filter::blur_core`（`filter.gaussian_blur` と `filter.unsharp_mask` で共有）：乗算済み固定小数 `2^24`（`u32`）・和 `u64`（乗算逆数による厳密一致除算）。端の画素の延長は入力の段で行い、箱ぼかしの 3 回は延長した値へそのまま当てる（偶数の `d` の左右半画素寄せが端でも打ち消し、`σ = 2` の境で本物のガウスと連続し、窓・帯の分け方に依らない）。実支持半径 `r ≤ 64` は 1 タイルごと、`r > 64` は要求タイルのみで構成した最大 2 タイル列（512 px 幅）の縦帯に分け（`Raster::from_ready_tiles`）、縦方向は 3 段の流しリングバッファ（最大 σ=250・Rgba でも 1 仕事あたり 11,702,272 B = 約 11.2 MiB、画像高さに依らない）で処理する。冒頭で `pick` 格子・`base` の寸法・形式と中止を検証し、`work_bytes` を両操作で申告し、大型確保は `try_reserve_exact` で失敗時に `Limit` を返す。
  - `imaging::linear::Tables::encode`：8 ビットは 4,096 バケット（8 KiB）、16 ビットは 1,024 分割の区分線形推定表（4 KiB）＋ `enc` 照合で、全 `f32` 値（しきい値 ±1 ULP・特殊値・100 万点）について `encode(l, &t.enc)` とビット単位で一致する高速化を入れた。
  - `filter.vignette`：列・行ごとの `|u|^p`・`|w|^p` 表を事前計算し、滑らか補間は仕様式どおり真の除算 `(d - e0) / (e1 - e0)` を使い、`s ≤ s_lo`（`e = 0` で入力コピー）・`s ≥ s_hi`（`e = 1`）の安全余裕 `1e-12` による短絡で素朴式とビット単位で一致する（`feather = 17`・`33` 等の非 2 冪を含む）。
  - `filter.noise`：`K = 1_859_775_393`（`0x6ed9_eba1`）、`rng_at(seed, y, x·k)` を行区間の先頭で 1 回作って順に読む。極小 `amount > 0`（プレビュー高段等で量子化振幅 `A == 0` になる場合やサブノーマル値が `preview_params` で 0 に落ちるのを `scale_positive` で防ぐ場合を含む）でも推論どおり形式を広げて返す。
  - 警告：`ColorSpaceAssumed` は段 1・2（露出・ホワイトバランス）とそろえて段 3 では出さず、段 6（§19.6）で一括して見直す。
  - UI：「操作を追加」の分類に「画像の効果」（`filter`）を「画像の調整」の直後に追加（`opsCatalog.ts`・`ja.ts`・`bindings.ts`）。
- **凍結した定数**（2026-12-19、利用者の決定）：ビネットの `m0 = 0.4〜1.4`・`f0 = 0.05〜1.5`・`p = 2 + 6|r|`、ノイズの標準偏差 `0.25·amount/100`・`K = 1_859_775_393`（`0x6ed9_eba1`）、ぼかしの固定小数 `2^24`・本物のガウスとの境 `σ = 2.0` はすべて計画（§19.4）の案のまま凍結した。
- **プレビューの段の近さ**（E32 の `preview_approximates`・`preview_noise_matches_stddev`。段 1・2）：
  - ガウスぼかし（r=8・r=3）：最大の差 3〜6、PSNR 46.7〜54.1 dB。
  - アンシャープマスク（amount 120・r=4）：最大の差 26、PSNR 44.5〜46.4 dB。
  - ビネット（amount −60 r=0・amount +50 r=−60）：最大の差 1、PSNR 56.5〜57.5 dB。
  - ノイズ（amount 32、mono / color）：標準偏差の相対誤差 0.39〜0.65%（段 1：10.19 vs 10.14 / 10.17 vs 10.13、段 2：5.10 vs 5.08 / 5.10 vs 5.06）。
- **メモリの煙の実測**（M4 Max・release。`kura-devtools` の `mem_smoke`、3 スレッド、`bound = est × 1.25 + 4 MiB`）：
  - `jpeg-blur-unsharp-png`（1536×1024・σ=100 ぼかし → r=100 アンシャープ → PNG fast。常時ケース）：読む 9.2 MiB（見積もり 18.0）・通し実測 **23.7 MiB**（見積もりピーク 48.2 MiB：描く 23.7・書く 20.0・持ち越し 13.5＋14.7・基準 2.4 MiB）。
  - `jpeg-24mp-blur250-jpeg`（24MP Rgb8・σ=250 → JPEG）：読む 138.5 MiB（見積もり 274.7）・通し実測 **209.5 MiB**（見積もりピーク 643.1 MiB：描く 162.4・書く 412.0・持ち越し 206.0＋25.1・基準 2.4 MiB）。
  - `jpeg-24mp-rgba-blur250-png`（24MP Rgba8・σ=250 → PNG fast）：読む 138.4 MiB（見積もり 274.7）・通し実測 **276.7 MiB**（見積もりピーク 589.3 MiB：描く 285.3・書く 258.3・持ち越し 206.0＋125.0・基準 2.4 MiB）。
- **実測：効果単体（24MP・段 2、3 スレッド、p50／p95 ms）**（M4 Max・release。`tests/bench_preview.rs` の `bench_filter_effects`。`Est16`＋ビネット真の除算適用後、load average 5.36）：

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

- **実測：§19.9 典型の鎖（24MP・段 2、3／4／16 スレッド、p50／p95 ms）**（M4 Max・release。`tests/bench_preview.rs` の `bench_typical_chain_m19`。`Est16` 適用後・load average 7.17。ビネットの滑らか補間を真の除算 `/ span` に統一する前の計測だが、上の単体表で影響が誤差範囲内と確認済み）：

| 深さ・鎖・手 | 3 スレッド | 4 スレッド | 16 スレッド |
|---|---|---|---|
| 8 ビット・典型 6 鎖（`r=0`）・先頭（露出） | 16.87／17.58 | 13.35／13.73 | 5.25／8.81 |
| 8 ビット・典型 6 鎖（`r=0`）・末尾（ビネット） | 5.10／5.19 | 3.80／4.49 | 1.58／1.64 |
| 8 ビット・典型 6 鎖（`r=-50`）・先頭（露出） | 28.38／34.13 | 22.49／26.86 | 8.93／10.36 |
| 8 ビット・参考 9 鎖（`r=0`）・先頭（露出） | 25.69／27.59 | 17.28／18.12 | 7.10／7.97 |
| 16 ビット・典型 6 鎖（`r=0`）・先頭（露出） | 27.56／28.63 | 20.33／22.63 | 8.93／9.84 |
| 16 ビット・典型 6 鎖（`r=0`）・末尾（ビネット） | 13.20／15.10 | 9.81／11.64 | 4.00／4.30 |
| 16 ビット・典型 6 鎖（`r=-50`）・先頭（露出） | 46.02／51.40 | 34.21／39.85 | 14.86／15.98 |
| 16 ビット・参考 9 鎖（`r=0`）・先頭（露出） | 34.95／35.73 | 27.40／29.29 | 12.34／12.90 |

  **NFR-11 の判定と受け入れ**（2026-12-19、利用者の決定。ADR-254・requirements.md の NFR-11 の注）：8 ビットの全効果単体（大半径ぼかし `σ=250` 8.77／9.26 ms・`rgba8` 10.84／11.49 ms・最悪ケースのビネット `r=-50 ft=100` 22.14／22.43 ms を含む）と典型 6 鎖（`r=0`、先頭変更 16.87／17.58 ms）、および 16 ビットの大半径ぼかし `σ=250`（16.56／17.27 ms）・アンシャープ・ビネット `r=0`・ノイズ単体はすべて 3 スレッドで NFR-11（25 ms）内を達成した。一方、25 ms を超える 2 条件（① ビネット `roundness < 0` の超楕円 `math::pow(s, 1/p)` 経路［16 ビット単体 3 スレッド p95 36.72〜47.81 ms、`r=-50` を含む典型 6 鎖の先頭変更 8 ビット 34.13 ms・16 ビット 51.40 ms］、② 16 ビット典型 6 操作鎖（`r=0`）の先頭変更 3 スレッド p95 28.63 ms［4 スレッドでは 22.63 ms、末尾ビネット変更は 3 スレッドでも 15.10 ms］）は、決定的な式や精度を変えず、実測と理由を記録して受け入れる。

- **実測：24MP 等倍保存の描画時間（§19.9。段 0、p50／最大 ms、5 回）**（M4 Max・release。`tests/bench_preview.rs` の `bench_filter_save_24mp`。`Est16` 適用後・load average 7.04。ビネット行は真の除算 `/ span` 統一前の計測だが単体表で影響が誤差範囲内と確認済み）：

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
  - `ParamSpec.hidden: bool`（`op.rs`、`spec(…).hidden()`）：画面・詳細・要約に出さない内部固定引数の印。`conformance.rs` で `hidden` 引数が `visible` を持たず他引数の条件先にもされないことを検査し、`param_origin.rs`（E53）に `ParamKind::Size => Origin::Source`、`ParamSchema::check_ranges` に `Size` の `COORD_LIMIT` 検査を追加した。
  - `Reach::Rotate { angle, radius, clamp_edge, in_size, out_size }`（`render::region`、`maps_positions() == true`）：逆写しは 4 隅逆回転＋`±(R + 1)` 拡張（`clamp_edge == true` は完全外タイルでも 1 px 端範囲を保持）、前写しは `clamp_edge == true` かつ入力 4 辺接触時に出力全体フォールバック、非接触時は入力座標系で `±(R + 1)` 拡張後に順回転＋出力側丸め余裕 `±1` でクリップ。
  - `image.rotate` v1（`ops/image/rotate.rs`）：90° 倍数は整数配置（`0°` `size: None` はタイル共有恒等、`±180°` 全 `canvas` と `±90° expand`［`size: None`］は `image.rotate90` と完全等価、その他 90° 倍数は `geom::anchor_offset(outer, inner, 1)` で中心揃え）。任意角は `lanczos3` 折り返し加法定理（`f >= 1.0` 正規化、`f > 0.5` の `g = 1 - f` 反転、`g ≤ 1e-15` の 1 点収束）と線形光乗算済み畳み込み（横→縦 `f32`、`Tables::encode`）。形式特化のデコード／エンコードと、タイル単位・画素単位の内部高速パスおよび完全透明外周スキップ（ビット完全一致を単体テスト・ゴールデンで確認）を入れた。
  - `Dim::AtMost` 入力の `crop` 非単調性には保守推論 `Dim::AtMost(w.max()) × Dim::AtMost(h.max())`（`apply` で `clamp(1, W/H)`）、極端アスペクト比 `expand` には `apply`/`apply_region` 冒頭の `cx.limits.check`、小入力＋大 `size` にはクランプ後有効矩形のみの `try_reserve_exact` 確保で防御。
  - 警告：`ColorSpaceAssumed` は段 1〜3 とそろえて段 4 では出さず段 6 で一括見直し。
  - UI（最小欄）：`src/ipc/bindings.ts` 更新、`opsCatalog.ts` の `isParamVisible` で `spec.hidden` を除外、`OpsPanel.tsx` で表示引数に含まれない `i.param` の検証エラーをノードの `role="alert"` に表示（非表示引数エラーの無音消失を防止）、`src/i18n/ja.ts` で `image.rotate90` を「90° 回転」、`image.rotate` を「傾き・回転」とした。傾きの提案（Vision）は段 5／段 7 以降へ送った。
- **プレビューの段の近さ**（E32：`tests/preview.rs` の `preview_approximates`・`preview_rotate_approximates`。`Photo 640×424`、段 1・2）：
  - `crop/bilinear`（12.5°、`491×325`）：最大の差 27〜30、PSNR 40.2〜41.3 dB。
  - `crop/lanczos3`（12.5°、`491×325`、段 1 以上は `bilinear`）：最大の差 31〜32、PSNR 39.9〜40.3 dB（等倍高さ `325 ≡ 1 (mod 4)` の `ceil` 端数とフィルタ切替の合算）。
  - `keep`（−18.5°、`640×424`、乗算済み RGB＋α）：`bilinear` 差 23〜25・PSNR 45.4〜47.3 dB、`lanczos3` 差 28〜29・PSNR 44.7〜45.0 dB。
  - `expand`（15.0°、`728×576`、乗算済み RGB＋α）：`bilinear` 差 25〜27・PSNR 47.0〜48.6 dB、`lanczos3` 差 25〜31・PSNR 46.2〜46.4 dB。
- **メモリの煙の実測**（M4 Max・release。`kura-devtools` の `mem_smoke`、3 スレッド、`bound = est × 1.25 + 4 MiB`）：
  - `jpeg-rotate-lanczos3-png`（1536×1024・17.5° `expand` `lanczos3` → PNG fast。常時ケース）：読む 9.1 MiB（見積もり 18.0）・通し実測 **14.1 MiB**（見積もりピーク 51.5 MiB：描く 21.8・書く 30.5・持ち越し 13.5＋7.6・基準 2.4 MiB）。
  - `jpeg-24mp-rotate-crop-jpeg`（24MP Rgb8・15.0° `crop` `lanczos3` → JPEG）：読む 138.4 MiB（見積もり 274.7）・通し実測 **143.1 MiB**（見積もりピーク 469.4 MiB：描く 113.7・書く 255.8・持ち越し 206.0＋7.6・基準 2.4 MiB）。
  - `jpeg-24mp-rotate-expand-png`（24MP Rgb8・15.0° `expand` `lanczos3` → PNG fast）：読む 138.4 MiB（見積もり 274.7）・通し実測 **183.5 MiB**（見積もりピーク 571.1 MiB：描く 217.4・書く 357.5・持ち越し 206.0＋7.6・基準 2.4 MiB）。
- **実測：24MP 回転プレビュー（段 2・段 1、p50／p95 ms）**（M4 Max・release。`tests/bench_preview.rs` の `bench_rotate_preview_24mp`。12.5° ↔ 12.7° ドラッグ、load average 6.91）：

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

- **実測：24MP 等倍保存の回転時間（§19.9。段 0、12.5°、p50／最大 ms、5 回）**（M4 Max・release。`tests/bench_preview.rs` の `bench_rotate_save_24mp`、load average 7.03）：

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
    - `auto_white_balance_params(&HistogramOutput, amount) -> WhiteBalanceParams`（箱 `8..=247` の `dec8` 線形平均、`white_balance::K_T`/`K_G` 共有、クランプ前の `t_T` から `t_U` を算出、凍結式 `(t * (amount / 100.0) * 100.0).clamp(-100.0, 100.0)`、非有限は `0.0`）。
    - `adjust.auto_levels` v1・`adjust.auto_white_balance` v1 は専用 `Signature`（`Lift::None`、`accepts: &[ValueKind::Image]`、`MetaAccess::Map`）とし、グレー入力は出力形式もグレーのまま維持する。`Op::reach` は `Reach::Global`（`auto_white_balance` は `amount == 0.0` またはグレー入力で `Reach::Same`・`Area::Empty`・`needs` 空、`numeric_for` は `amount == 0.0` のみ `Exact`・他は `Float`）。E26 対の表・`FAKES`・`EMPTY_PLAN`・`DIRECT_NG`・`current_ops_declare_the_current_analyses` をすべて配線した。
  - **プレビューの段（案 1 `Preview::ScaledFullAnalysis`）**：`render/{preview,mod,cache,area,delta,estimate}.rs` に単一継ぎ目 `seam_at`＋`PlannedNode::need_ports` を実装した。`run_node` は解決済み解析を `Op::apply` が受け取る段 k の入力 `&ins[need.input]` に紐づけて `cx.preload` 登録しつつ `need_ports` がすべて段 0 であることを検査する（`Solved::same_value` 維持・キャッシュヒット時は等倍値不要）。`release_schedule` は `need_ports` も走査し、`region_needs`・`render_cached_inner`（`needed_for_outputs`）・`estimate.rs`（`render_stage`）は `SEAM_NODE`＋解析キャッシュヒット（`!verify_hits`）の高速パスで未キャッシュの等倍上流ノードを実行も過大計上もしない。`analysis_fingerprint`・`verify_hit`・`focus_pins`/`pin_before` はすべて等倍 `need_ports` の指紋で統一し、`delta.rs::same_frame` に `p.need_ports == n.need_ports` を追加した。`image_regional` は変えず、`LevelFallback::Analysis` は座標依存解析のために温存した。
  - **エディタ統合（`kura-core`・`src-tauri`・フロント）**：
    - ［自動］（A）は `Step::AutoAdjust { node }` として `edit_step` / `RequestQueue` に統合（`Editor::run` で rayon プール外から `admit_preview` を確保し、`outside_the_pools` を厳守）。入力 0 は解析キャッシュ → 入力直読み/`peek_value` → 部分計画の `render_area(&prefix_plan, ..., Area::All)` で取得（下流の `cache.last` や `focus` ピンを破壊しない）し、`Edit::SetParams` の 1 手（Undo 1 手）として確定する（`adjust.levels` は `master` のみ設定し `red`・`green`・`blue` を既定恒等へ戻す）。
    - 表示用ヒストグラムは IPC `edit_histogram(session, frame)`（`EditHistogramDto { rev, frame, r, g, b, y, count }`）を追加。`coarse_level_for_long_edge(full, 512)` で長辺 ≥ 512 px の最粗段を選び、段 7 の傾き提案とも共有できる内部基盤 `render_coarse_whole`（`CoarseTarget::{Output, NodeInput}`）が `render_area(..., Area::whole_frame(frame))` で描画しつつ `SEAM_NODE` の `cache.last` を `take_last`/`restore_last` で保護する。`Latest` は supersede せず自身のキャンセルを監視して中断時は `null` を返し、`State::histograms` に最大 8 件キャッシュする。フロントは `imageStore.ts` でアイドル時に取得し古い `rev`/`frame` を破棄、`ImageParts.tsx` で 1 枚の画像の `adjust.levels`・`adjust.white_balance` に［自動］ボタンを追加した（本格ヒストグラム UI と Vision 傾き提案は段 7 のモック承認へ送る）。
- **プレビューの段の近さ**（E32：`tests/preview.rs` の `preview_approximates`。`Photo 640×424`、段 1・2）：
  - `adjust.auto_levels`（`clip: 1.0, perChannel: false`）：最大の差 23 / 21、PSNR 50.0 / 48.0 dB（上限 32）。
  - `adjust.auto_levels`（`clip: 1.0, perChannel: true`）：最大の差 16 / 18、PSNR 53.2 / 52.7 dB（上限 32）。
  - `adjust.auto_white_balance`（`amount: 100.0`）：最大の差 13 / 11、PSNR 54.6 / 54.3 dB（上限 16）。
- **実測：24MP ヒストグラム解析・表示用ヒストグラム・段 2 自動補正（案 1）**（M4 Max・release。`tests/bench_preview.rs` の `bench_auto_adjust_preview_24mp`、load average 5.53 5.13 5.39、p50／p95 ms、上流変更のみ 10 回の p50／最大 ms）：

| 項目（24MP `Photo` 6000×4000） | 3 スレッド | 4 スレッド | 16 スレッド | 備考 |
|---|---|---|---|---|
| 8 ビット `image.histogram`（等倍） | 10.24／10.36 | 7.90／8.31 | 2.84／3.07 | 30 回 |
| 16 ビット `image.histogram`（等倍） | 13.21／13.40 | 10.02／10.28 | 3.74／4.15 | 30 回 |
| 表示用ヒストグラム `count_raster`（段 3: 750×500） | 0.20／0.26 | 0.20／0.20 | 0.16／0.21 | 30 回 |
| 8 ビット 段 2 `auto_levels` 引数変更（鎖 `exposure → auto → tone`） | 1.84／1.97 | 1.27／1.36 | 0.79／1.02 | NFR-11（25 ms）内 |
| 8 ビット 段 2 `auto_white_balance` 引数変更（鎖 `exposure → auto → tone`） | 1.82／1.93 | 1.44／1.55 | 0.77／0.95 | NFR-11 内 |
| 16 ビット 段 2 `auto_levels` 引数変更（鎖 `exposure → auto → tone`） | 3.10／3.50 | 2.33／2.48 | 1.41／1.61 | NFR-11 内 |
| 16 ビット 段 2 `auto_white_balance` 引数変更（鎖 `exposure → auto → tone`） | 5.17／5.36 | 3.70／3.79 | 2.37／3.25 | NFR-11 内 |
| 8 ビット 段 2 上流 `exposure` 変更 → `auto_levels`（記録） | 86.38／89.11 | 65.73／70.29 | 22.86／23.70 | 10 回（p50／最大）。NFR-11 対象外 |

  案 1 により、自動補正の引数ドラッグは 8 ビット・16 ビットとも 3 スレッドで p95 1.9〜5.4 ms と NFR-11（25 ms）を十分な余裕で達成した。一方、上流操作を変更すると等倍再描画＋等倍ヒストグラム＋`SEAM_NODE` 再縮小が走るため 3 スレッド 86.4 ms となり、§19.9 の計画どおり NFR-11 対象外として記録する。

**段 6（Display P3 の表示）**（2026-12-20。ADR-257）：

- **WKWebView 実機検証（`selftest` `P9`。macOS 26・`tauri://localhost`・CSP 有効）**：
  - `kura-devtools selftest-library` に自己完結生成の Display P3 v4 ICC 付き PNG（`[255, 0, 0, 255]`、`itemId = 4`）と `cICP` のみ PNG を追加し、`src/dev/selftest.ts` に `P9`（Probe A〜H）を実装して実機計測した（`pass: true`・`failed: []`・`unexpected: []`・`stayed: true`）：
    - Probe A（2D context / ImageData）：`ctxSpace = "display-p3"`, `imgDataSpace = "display-p3"`。
    - Probe B（双方向偽陽性排除）：P3 canvas 上で sRGB 赤 `rgb(255,0,0)` → `[234, 51, 35, 255]`、P3 赤 `color(display-p3 1 0 0)` → `[255, 0, 0, 255]`。
    - Probe C1（RGBA8 タイル経路 `createImageBitmap(ImageData('display-p3'))`）：`[255, 0, 0, 255]`（sRGB クランプなし。本番採用）。なお Probe C2b（`createImageBitmap(p3Canvas)`）は `[234, 51, 35, 255]` へクランプされることも確認し、この経路は使わない。
    - Probe C3（筆の仮描画 `putImageData` → `source-over`）：不透明 `[255, 0, 0, 255]`、半透明 `[128, 0, 0, 255]`。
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
  - `OpsPanel.tsx` / `Editor.module.css` を画像・音声共通の**案 A（インライン・アコーディオン型）**へ刷新（上部固定・中央単一スクロール・下部固定、重複 `<h3>` 廃止、1 手［リセット］、4px ポインタドラッグ 1 手並べ替え、`selectedBy === 'key'` 限定フォーカス移動）。
  - `src/features/editor/image/widgets/` に `HistogramBox`（`kura.editor.histogramOpen` 保持、折りたたみ時 IPC 抑止）と 6 種の専用部品（`CurvesEditor`＋`curvesMath.ts`・`LevelsEditor`・`ColorBalanceEditor`・`ChannelMixerEditor`・`WhiteBalanceEditor`・`RotateEditor`）を実装し、`paramSend.ts` の `cancelParamDrag()` へ全ドラッグを統合、M6（他点・他欄 `f64` 非再量子化）・M3（出力／ノード入力ヒストグラム独立管理・supersede 自動再試行）を徹底した。
  - `CanvasController`・`imageStore.ts`・`imageKeys.ts`・`ImageParts.tsx`・`EditorCanvas.tsx`・`ToolSettings.tsx` に非破壊ホールド比較（独立 `compareTiles`・軸ごと `scaleX`/`scaleY`・解除時 0 ms 復元・JIS `]`/`}` 厳密除外・`data-key-owner` キー保護）・WB スポイト（逆写像不能時の自動ノード入力切替）・回転 3×3 水平確認グリッド・形式拡張バッジ（`formatWiden.ts`）・分類 2 列 `AddOpPopover`・`PresetPopover`（レシピ見本モード非表示）・`SaveRecipeSheet` `presetDefaults` を実装した。
  - `docs/design/mockups/ImageAdjust.html` を案 A アコーディオン・ホールド比較一本化へ同期し、全フロントエンド単体テスト・lint・typecheck・format 検証を通過した。

**段 8（一括と締め）**（2026-12-20。ADR-259）：

- **一括加工通し E4 と事前チェック C6（`crates/kura-core/src/edit/batch_tests.rs`・`crates/kura-devtools/src/bench_app/batch.rs`）**：
  - `b18_m19_image_recipes_match_editor_e4`（B18）：M19 全 19 操作を含むレシピを `Rgb8`（暗暖・明寒）・`Rgba8`・`Gray8`・`Indexed8`・Display P3 ICC 付き・`Rgb16` の 7 アイテムへ一括適用（上書き・別名・編集済み継ぎ足し・一括 Undo）し、実エディタ保存との BLAKE3 バイト完全一致（E4）、Display P3 ICC 保持、アイテム別自動補正解析、種つき `filter.noise` のスレッド数非依存決定性（1 vs 4 スレッド）を検証した。
  - `c6_m19_precheck_work_bytes_format_widening_and_skips`（C6）：`gaussian_blur(σ=250)`・`unsharp_mask(r=250)`・`image.rotate(15°, expand/crop, lanczos3)` の `Op::work_bytes` が `precheck(...).memory_peak` に反映されること（`rotate(expand, lanczos3) > rotate(expand, nearest)` および `rotate(crop, lanczos3) > exposure`）、狭い予算での成功／`TooLarge` 予測と実実行結果の完全一致、`Gray8 → Rgb8` 3 倍ディスク見積もり・`rotate(keep)`＋JPEG の `Loss::Alpha`・`auto_*` の音声／`Frames` `NotApplicable` スキップ予測一致を検証した。
  - `kura-devtools bench batch --adjust` を追加し、640×480 JPEG 100 件への M19 10 操作レシピ適用（3/4/16 スレッド 上書き 1,733 / 1,340 / 532 ms、別名 1,747 / 1,342 / 544 ms、後のジョブ 15 ms）と実エディタ保存 10 件の E4 完全一致を確認した。
- **ファズ網羅（`crates/kura-engine/src/testing/m19_args.rs`・`fuzz/fuzz_targets/m19_args.rs`・`crates/kura-engine/tests/fuzz_smoke.rs`）**：
  - M19 全 19 操作の構造化引数＋JSON 耐性ファズ `m19_args` を新設し（JCS 整数同値正規化を含む凍結範囲検証、2 回実行決定性、`apply == apply_region`、`plan_level(1)` 検証）、既存の `document`・`doc_parts`・`recipe` の種へ M19 調整・効果・回転・自動補正の鎖を追加した。
  - リリースビルド長時間スモーク（`fuzz_smoke::long -- --ignored`）で `document`（2,536,366 回）・`doc_parts`（4,396,866 回）・`recipe`（3,093,308 回）・`icc`（64,567,670 回）・`m19_args`（515,699 回）の計 7,510 万回超を回し、crash・oom・timeout 0 件を確認した。
- **ベンチマークと NFR-27 確定（`crates/kura-devtools/src/bench_edit/adjust.rs`・`crates/kura-engine/src/testing/bench.rs`・`crates/kura-devtools/src/mem_smoke.rs`）**：
  - `bench_edit::adjust` に §19.9 の全プレビュー（初期値非交差スイープ、16 ビット `levels` `widen() == true` 65,536 × 3 LUT 毎回再構築、`photo-auto-levels-upstream` の `OUT_OF_SCOPE_AUTO_UPSTREAM` 記録）と NFR-27 保存増分（巡回実行・純描画／符号化時間と符号付き差 `delta_signed_p50_ms` の内訳付き）および NFR-16 決定性照合を組み込み、`mem_smoke` に 24MP `jpeg-24mp-m19-chain-auto-jpeg`（通し実測 208.2 MiB・見積 686.6 MiB）を追加した。
  - M4 Max リリースビルドの静穏回（3 スレッド・`load < 8.0`）実測に基づき、利用者の承認を経て **NFR-27** を `blur σ=50` ≤ 200 ms・`blur σ=250` ≤ 250 ms・`rotate 12.5° crop Lanczos3` ≤ 350 ms として `docs/requirements.md` と `TARGETS` に凍結した（詳細は `docs/architecture.md` §13「M19 の実測」）。

## 20. 枝分かれの文書と固定の素材（M20 の計画）

M20（枝分かれの文書と固定の素材・UI なし）で作るものの仕様（2026-12-20 の計画。ADR-249・ADR-260）。段ごとに実装し、段の中で決めること（§20.9）と実測をこの節（§20.10）に書き足す。今ある規則（§4.1 のスキーマ 3・§5.2 の「v1 では色の変換をしない」・§12.5 の 2 つ目からの入力の全体要求・§12.7 の `NotLinear`・§12.12 の線形構造の手・§14 の単一入力保存）は、それぞれを改める段までは今のものが正で、改め方をここに書く。計画と各段は M19 と同じく「受け入れテストを先に失敗する形で書く → 実装 → `/verify` → 独立した見直し → 直し → コミット」で進める。

- **ねらい**：マスク（M21）・レイヤー（M22）・文字と図形（M25）・機械学習の結果（M26）の土台として、背骨（今の線形の操作の鎖）に枝を `layer.blend` でつなぐ DAG 文書を、線形の鎖と同じように速く・少ないメモリで描けるようにし、固定の素材（`InputRole::Fixed`）の永続化・GC 保護・再構築と、行列＋TRC プロファイルの ICC 色管理を、決定性と版の契約（§8）の上で固める。
- **対象外（M20）**：UI（レイヤーパネル・選択ツール・色空間切替の画面は M21・M22 以降）／通常以外の合成モード（乗算・スクリーン等は M22）／固定の素材を束ねるレシピのファイル（`.kurarecipe` の束。§15 は M22 に回す）／PSD・aseprite のレイヤー展開読み込みと PSD 書き出し（M22）／CMYK・印刷・HDR・32 ビット浮動小数の画像・RAW の現像・CLUT（`A2B*`/`B2A*`）ICC プロファイルの変換（ADR-249 (5)）／フレームの列に対する `layer.blend` の持ち上げ（v1 は `Lift::None` で 1 枚の画像だけ）。
- **後の候補**：通常以外の合成モードとグループ・クリッピング（M22）、マスク生成・整形ノード群（M21）、`layer.blend` のフレームの列対応（アニメレイヤー）、固定素材のレシピ束（M22 の PSD 書き出しの束設計と統合）、出力色空間の明示選択 UI（M22）。

### 20.1 疎なゼロタイル・`image.blank`・任意入力ポート・`layer.blend` v1（段 1）

- **疎なゼロタイル（`value::raster`）**：
  - `Raster` の各タイルを、全バイトが `0` の `Tile::Zero` と、ヒープ上のバイト列を持つ `Tile::Data(Arc<Vec<u8>>)` で表す。
  - **Straight Alpha とダイジェストの不変**：§5.2 の「アルファは常にストレートで、α = 0 でも RGB を保持する」および `kura-img-v1` ダイジェスト（§8.6）を 1 ビットも変えないため、**全バイトが `0` のタイルだけ**を `Tile::Zero` にする（α = 0 でも RGB が非ゼロのタイルは `Tile::Data` のまま保つ）。
  - `Tile::Zero` の読み取りは、最大タイル容量（`256 × 256 × 8 = 512 KiB`）の静的ゼロ配列スライスからそのタイルの実バイト長を切り出して返し、ヒープ確保を **0 バイト**にする。`Raster::try_tile_mut` や `Raster::update_tiles` で書き換える瞬間にだけ `alloc_zeroed` で CoW 実体化する（`Raster::tile_mut` でも同様に CoW 実体化する）。
  - `Value::chunks`（`NodeCache` のメモリ数え上げ。§12.3）は `Tile::Zero` を出力せず 0 バイト計上とする。これにより、24MP RGBA8 の空レイヤーや一部だけ描いた画素レイヤーのメモリ消費は非ゼロタイルの数に比例する。
  - `Raster::shares_tile` と `delta::refine`（§12.6）は、`Tile::Zero` 同士を共有とみなす（ただしどちらかが `holes` で無効なタイルなら共有とみなさない従来の規則を厳守する）。`Raster::is_zero_tile(tx, ty)` を用意し、下流の `layer.blend` 等が O(1) で透明タイル短絡を行えるようにする。
  - `Raster::from_tile_fn`・`from_tiles_picked`・`update_tiles` 等のタイル生成口で、書き上がったタイルが全バイト `0` なら自動的に `Tile::Zero` として格納する（値・ダイジェストを変えず、既存の `image.canvas`・`image.pad`・`image.rotate`・`paint.actions` 等も疎タイルの恩恵を受ける）。
- **0 入力生成操作 `image.blank` v1**（`ops/image/blank.rs`）：
  - 空の画素レイヤー枝（M22）やテスト用の枝の起点となる 0 入力操作。`Signature { inputs: &[], lift: Lift::None, numeric: Numeric::Exact, meta: MetaAccess::Write }`。
  - 引数（既定値あり、`deny_unknown_fields`）：
    - `width`：`ParamKind::Int { min: 1, max: COORD_LIMIT, step: 1 }`、`Unit::Px`、既定 `256`、`Origin::Source`（推論で `Limits::max_dim`・`max_value_bytes` を検証）。
    - `height`：同左。
    - `format`：`ParamKind::Enum`（`"gray8" | "grayA8" | "rgb8" | "rgba8" | "gray16" | "grayA16" | "rgb16" | "rgba16"`、既定 `"rgba8"`。パレットを持たないため `Indexed8` は受けない）。
    - `color`：`ParamKind::Color { alpha: true }`、既定 `[0, 0, 0, 0]`（8 ビット RGBA）。既存の `imaging::pixels::color_bytes(format, color)` で検証・変換する（16 ビット形式は §5.2 の深さ変換 `× 257` で展開、グレー形式は `r == g == b` のみ、アルファなし形式は `a == 255` のみ。`rgba8`/`rgba16`/`grayA8`/`grayA16` の `[0, 0, 0, 0]` や `rgb*`/`gray*` の黒 `[0, 0, 0, 255]` など、形式の 1 画素表現が全バイト `0` になる場合は全タイルを `Tile::Zero` とし、24MP でもヒープ確保 ≒ 0 B で生成する）。
  - `REGION = true`（`apply_region` は要求タイルだけを生成または `Tile::Zero` を置く）、`Preview::Scaled`（`preview_params` で `width`・`height` を `⌈n / 2^k⌉` に縮める）、`work_bytes` は `Work::ZERO`。
  - **0 入力ノードの境界安全性**：入力 0 を持たない操作は `enabled = false` を `compile`（および `EditSession`）で断る（入出力の型が同じ操作だけ外せる §4.1 の規則どおり）。また `Plan::space_chain`・`Plan::time_chain`・`pass_through` 等が 0 入力ノードを安全に扱えること（入力 0 がなければ `None`／エラー、背骨走査で枝先の 0 入力ノードを踏まないこと）を単体テストで固定する。
- **任意入力ポート（`PortSpec::optional`）**：
  - `op::PortSpec` に `pub optional: bool`（既存操作はすべて `false`）を足し、末尾の連続する任意ポートを省略できるようにする（途中のポートだけ `optional: true` で後ろに必須ポートがある定義は登録表・適合テストで断る）。
  - `op::expect_inputs` は `必須数 <= inputs.len() <= sig.inputs.len()` を確かめ、渡されたポートごとに `accepts` を照らす。`specta` の型出力（`src/ipc/bindings.ts`）に `optional: boolean` を反映する。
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
    - `REGION = true`（`apply_region` 対応）、`Preview::Scaled`（`preview_params` で `offset` を `scale_point` で段 `level` へ縮める。`mode`・`opacity` はそのまま）。`enabled = false` は入力 0（`base`）をそのまま通す（レイヤー非表示と同等）。
- **多入力ノードの `!node.enabled` パススルー修正と 0〜N 入力への周辺一般化（段 1）**：
  - **実行器の `!node.enabled` パススルー**：`render/area.rs`（`region_needs`）と `render/cache.rs`（`needed_for_outputs`）は `!node.enabled` のとき `inputs[0]` だけを描画対象にして `inputs[1..]`（`top`・`mask` 枝）を飛ばす一方、現行の実行ループ（`area.rs:654-658, 702`・`cache.rs:1027-1029`・`render/mod.rs:314, 897`）は全 `node.inputs` を引いてしまい `Internal("入力の値がありません")` や誤った `ins_exact`／`release_schedule` を起こしうる。段 1 で **`!node.enabled` 時は `inputs[0]` のみを参照・`exact` 判定・`release_schedule` 登録**するよう統一する（0 入力操作の `enabled = false` は上で述べたとおり `compile` で断る）。
  - **現行 UI `addableOps` の単一必須入力ガードとテスト基盤の 0〜N 入力一般化**：`src/features/editor/opsCatalog.ts` の `addableOps()` は現状 `inputs[0]` のみを見ており 2 入力の `layer.blend` が現行の線形「操作を追加」メニューへ漏れ出るため、段 1 で **`inputs.filter(p => !p.optional).length === 1` の操作だけ**を `addableOps` に出すガード（および `EDIT_CATALOG` を全走査するテスト・`ja.ts` との整合）を入れる。また `crates/kura-engine/src/ops/mod.rs` および `crates/kura-engine/tests/{conformance,golden,random_docs,fuzz_smoke}.rs` 等の単一入力前提を 0〜N 入力（`image.blank` 0 入力・`layer.blend` 2〜3 入力）へ一般化する。

### 20.2 入力ごとの `Reach`・範囲の描画・変わった範囲の多入力対応（段 2）

- **入力ポートごとの `Reach` 申告（`op.rs`）**：
  - `Op` trait に `fn reach_for(p: &Self::Params, inputs: &[Shape], port: usize) -> Reach` を足す（既定実装は `port == 0` なら既存の `Self::reach(p, inputs)` を呼び、`port >= 1` は `Reach::Global`）。`DynOp` も同様に `reach_for` を公開する。既存操作の変更は不要。
  - `layer.blend` の `reach_for`：
    - `port == 0`（`base`）：`Reach::Same`（`opacity == 0` や範囲外でも保守的に `Same` で十分軽い）。
    - `port == 1`（`top`）：`opacity_u16(p.opacity) == 0` なら `Reach::Empty`（上流の不要計算を完全に省く）。それ以外で `base` と `top` の大きさが確定（`Exact`）のときは `Reach::Affine { m: IntAffine::translate(ox, oy), in_size: top_size, out_size }`（`out_size` は確定 `mask` があれば `min(base_size, mask_size)`、なければ `base_size`。`Reach::Affine.m` は入力→出力の順方向写像で、逆写しが出力 `[x0, x1) × [y0, y1)` を `top` 座標 `[x0 − ox, x1 − ox) × [y0 − oy, y1 − oy)` へ写し、`top` の範囲外はクリップされ空になりうる）。大きさが `Dim::AtMost` のときは保守的に `Reach::Global`。
    - `port == 2`（`mask`）：`opacity_u16(p.opacity) == 0` なら `Reach::Empty`。それ以外で `base` と `mask` の大きさが確定（`Exact`）のときは `Reach::Affine { m: IntAffine::translate(0, 0), in_size: mask_size, out_size: base_size }` でマスク外タイルの不要評価を省き、`Dim::AtMost` のときは `Reach::Same` とする。
- **範囲の描画（`render/area.rs`）**：
  - `region_needs` の後ろからの走査で、`image_regional` が真のノードは `node.inputs` の各ポート `k` ごとに `reach_for(..., k)` の `backward_in` で必要範囲を逆写しして上流へ加算する（従来の「入力 0 だけ逆写しし、2 つ目以降は一律 `Area::All`」を改める）。
  - `image_regional` は、`node.op.region()` が真・申告解析なし・音声でないことに加え、**全入力ポートの `reach_for` が `Reach::Global` でない**こと（または 0 入力の `image.blank` であること）を条件とする（1 つでも `Global` のポートがあれば全体描画へ落とす）。
  - `apply_region` の検証：`holes_read` 検査は全入力 `ins` に対してすでに走っている（`area.rs:709`）ため、どの入力ポートの依存外タイルを読んでも `PassError::Hole` で安全に全体描き直しへ落ち、テストは `fallbacks == 0` を確かめる。
- **変わった範囲（`render/delta.rs`）**：
  - `delta::forward` の「2 つ目からの入力が非空なら一律 `Area::All`」を改め、各入力ポート `k` の上流変化範囲 `ins[k]`（非空のもの）を `reach_for(..., k).forward_in` で出力座標系へ写した**和集合**を返す（`Indexed8` 入力のパレット変更は `pixels_only` に従い `All` を維持する）。
  - `layer.blend` の `param_change`・`effect`：`opacity` のみの変更や `enabled` 切替では、`top` の配置矩形（`mask` があればその交差）に絞った範囲を返す（`offset` 変更時は旧配置矩形 ∪ 新配置矩形）。
- **性質テスト拡張**：`tests/region.rs` の `reach_is_sound` を全入力ポート（`port = 0..inputs.len()`）で依存外を破壊して検証する形に広げ、E18・E31 のランダム文書生成（`testing::region`）に枝分かれ・`layer.blend`・`image.blank` を加える。

### 20.3 プレビューの段（`plan_level`）の枝分かれ DAG 対応（段 3）

- **`LevelFallback::NotLinear` の撤廃**：
  - `Engine::plan_level` の「主入力 1 つ・出力 1 つ・各ノードの入力が直前の 1 つ」の制限を外し、複数入力（`Primary`＋`Fixed`）・0 入力ノード（`image.blank`）・合流ノード（`layer.blend`）・ダイヤモンド構造（マスク付き調整 `blend(下, op(下), mask)`）を含む一般の DAG を段 1〜3 で計画できるようにする（出力は従来どおり量子化しない 1 枚の画像出力 1 つを前提とし、音声・量子化・複数出力は `NotImage` 等で段 0 に落とす）。
- **複数 `Downscale` 継ぎ目の非衝突設計**：
  - 枝ごとに継ぎ目が入りうるため、単一定数 `SEAM_NODE = NodeId(u32::MAX)` だけでは複数継ぎ目を表せない。また `u32::MAX - k` のような単純減算は、外部 JSON が `next_id == u32::MAX` 付近のノード ID を持つ文書と衝突するおそれがある。
  - **対策**：
    - 文書ノードの ID 空間と合成継ぎ目ノードの ID 空間を構造的に分離する（例：文書ノードの最大 ID 上限を `MAX_USER_NODE_ID = u32::MAX - 0x10000` と明示して `check_structure`・`doc::load` で予約領域を保護し、`Downscale` 継ぎ目ノードは予約帯または `Plan` 内の継ぎ目表 `(source: PortRef, level: u8) -> NodeId` で一意割り当てする。線形文書で継ぎ目が 1 つだけのときは従来の `SEAM_NODE`（先頭スロット）を使い、既存テストとの互換も保つ）。
    - `LevelPlan` に全継ぎ目の対応（`seams: Vec<(PortRef, NodeId)>`。単一継ぎ目互換の `seam` 補助も残す）を持たせ、`cache.rs` の `DOWNSCALE_ID` 差分再縮小判定は `node.op.id() == DOWNSCALE_ID`（既に ID ではなく操作 ID で判定済み）と各継ぎ目ノード自身の `LastRun` を使う。
    - `kura-core/src/edit/editor/histogram.rs` の `SeamLastGuard` および `image_tools.rs` は単一の `SEAM_NODE` ではなく、粗い段計画が生成する**すべての `DOWNSCALE_ID` 継ぎ目ノード**（`plan.seam_node_ids()`）の `cache.last` を退避・復元する形に一般化する。
- **ダイヤモンド × `ScaledFullAnalysis` の 2 パス規則**：
  - M21 のマスク付き自動補正（`base` が `adjust.auto_levels` と `layer.blend` の両方に分かれ、さらに `blend` の下で別の調整・合成が続く形）で 24MP `base` を二重縮小せず、かつ `ScaledFullAnalysis` の `need_ports` が常に等倍（段 0）を指すことを保証するため、次の 2 パスで計画を組む：
    1. **パス 1（`full_set` の決定）**：等倍の計画（位相順）で、以下をすべて等倍必須集合 `full_set`（ポート集合：入力＋ノード）に入れる：
       - 有効な `Preview::FullOnly` ノードと、そのすべての祖先ポート。
       - 有効かつ解析を申告する `Preview::ScaledFullAnalysis` ノードの解析入力ポート（`need_ports` が指す上流ポート）と、そのすべての祖先ポート。
       - 段 1 以上で推論できない・`Preview::Scaled` で解析を申告する等、フォールバック条件の事前検査対象。
       - （帰結：自動補正レイヤーの直下にある `base` 側の合成鎖は `full_set` に入り等倍で評価される。自動補正の引数ドラッグ時は解析キャッシュ＋共有継ぎ目ヒットで高速パスに入り、上流変更時は等倍再計算で NFR-11 対象外となる点は M19 段 5 と一貫する。）
    2. **パス 2（共有継ぎ目挿入と段 k 構築）**：`full_set` 内のノードは等倍のまま共有し、`full_set` のポート `P` が `full_set` 外（段 k で描くノード）から参照される**境界出力ポート `P` ごとに、`Downscale` 継ぎ目ノードを高々 1 つだけ生成・共有**する（同じ `base` を複数ノードが段 k で読むダイヤモンドでも縮小は 1 回だけ）。`full_set` 外のノードは、段 k 入力の形と等倍入力の形を渡して `preview_params`・再推論を行う（`ScaledFullAnalysis` の `need_ports` は元の等倍ポート `P` をそのまま指す）。
- **枝別 `Indexed8` の扱い**：
  - 従来は鎖のどこかに `Indexed8` があると計画全体が `LevelFallback::Indexed` で段 0 に落ちていた。枝分かれ文書では、ドット絵スタンプ等の `Indexed8` 固定素材枝が 24MP 写真の背骨全体を段 0 へ落とさないよう切り分ける。
  - **規則**：最終出力または段 k で `Indexed8` のまま扱う必要がある鎖は従来どおり `LevelFallback::Indexed` で段 0 に落とすが、`Indexed8` のポートが `full_set` の境界にある場合、その下流（例：`layer.blend` が `Rgba8`/`Rgb8` へ広げる）でパレット番号の意味を保たなくてよいなら、`Downscale`（`smooth_format(Indexed8) == Rgba8`）を通して段 k の `Rgba8` に縮めて合成に参加させる。パレット操作（`palette.replace` 等）や最終出力が `Indexed8` のままの経路は従来どおり段 0 に落とす。
- **部分計画（`compile_port_plan`）の入力射影整合**：
  - `histogram.rs` や `Step::AutoAdjust` が中間ポートまでの部分計画を組む際、到達可能なノードと**到達可能な `InputId` のみ**を部分計画の `inputs` に含める（または呼び手が `inputs` マップを部分計画の `plan.inputs` でフィルタして渡す）ことで、固定素材が複数ある文書でも `inputs.len() != plan.inputs.len()` エラーを起こさずに部分計画を描画できる。

### 20.4 キャッシュ戦略・DFS トポロジ順の見積もり・エディタの取り置き（段 4）

- **背骨合成結果のキャッシュピン保持（`render/cache.rs`）**：
  - 現状の `focus_pins` は `focus` ノード自身の入力・出力・解析しか固定しないため、上の枝のノードを編集中に、合流先の `layer.blend` の入力 0（下の背骨すべての合成結果）や固定マスクが LRU から追い出されうる。
  - **改定**：`focus` ノードが指定されているとき、`focus` から出力へ至る依存経路（下流）をたどり、経路上で合流する多入力ノード（`layer.blend` 等）について、**`focus` の子孫ではない側の入力ポート（＝下の背骨の合成結果・変更されないマスク・他枝の出力）の指紋も `focus_pins` に含める**。
  - **メモリ圧迫の安全弁（確定）**：段 1〜3 の縮小計画ではキャッシュ上限の 75%（24MP 段 2 は 1 枚約 6 MiB のため 10〜20 レイヤー分すべてが余裕で収まる）、段 0（等倍、24MP RGBA8 で 1 枚 96 MiB）ではキャッシュ上限の 50% を追加ピンの安全弁とし、`focus` に最も近い合流点（ポート番号昇順＝背骨優先）から固定して、超過する追加ピンは張らない（既存の `focus` 自身の入出力・解析ピンは常に最優先）。`unpin_after` でも描画後の実チャンク量に対して安全弁を再評価するため、疎なゼロタイルを含む層は実バイト数（数 MiB／0 B）で正確に計上される。
- **DFS トポロジ順と `estimate.peak` の抑制（`render/mod.rs`・`render/incremental.rs`・`render/preview.rs`・`render/estimate.rs`・`session`）**：
  - DAG のノード配列を幅優先（すべての枝の中間ラスタを先に作り、最後に `layer.blend` を並べる）にすると、`release_schedule` が全枝の中間値を合流まで解放できず、`estimate.peak` がレイヤー数 $L$ に比例して $O(L)$ 爆発する（24MP 10 レイヤーで 1 GiB 超）。
  - **標準順序（深さ優先・合流直前配置）**：`compile`・`compile_snapshot`・`plan_level` が `dfs_order`（明示的反復スタックの後行順 DFS）で計画ノード列を決定的に正規化し、さらに `EditSession` の DAG 構造手（§20.5）も DFS 順で文書を生成する（`Primary → spine_op → [branch_1_nodes] → blend_1 → [branch_2_nodes] → blend_2 → ...`）。合流ノード直前で枝を消費し `release_schedule` で即座に中間ラスタを落とすため、生きている中間値は常に「背骨の現在値 1 枚＋現在評価中の枝 1 本分」の $O(1)$ に収まる（疎なゼロタイルにより空／部分レイヤーは実メモリも極小）。
  - 見積もり（`estimate.rs`・`Op::output_bytes`）は、全バイト 0 の `image.blank` を 0 B として扱い、`CacheProbe` ヒット済みの背骨ノードと合わせて過大な `TooLarge` 誤拒否と実測超過の両方を防ぐ。
- **エディタの取り置き（`budget::default_reserved`）の見直し（確定：現行 `min(1 GiB, 予算 / 2)` を維持）**：
  - 段 4 の 24MP 実測（§20.10）により、24MP 10 レイヤー RGBA8 でキャッシュ 150.9〜158.3 MiB・20 レイヤー RGBA8 で 211.2〜218.5 MiB・24MP フルサイズ固定素材 3 枚追加（外部入力計 343.3 MiB）でも 425.6〜432.9 MiB（すべて 1,024 MiB 枠内・追い出し 0 件、8 GB Mac 予算 2 GiB でも `admit_cached` 通過）に収まることを確認したため、8 GB Mac の保存／一括予算を圧迫しないよう現行の `min(1 GiB, 予算 / 2)` を維持する。

### 20.5 セッションの手（`EditSession` の DAG 枝操作。段 5）

- **既存線形 3 手の背骨互換維持**：
  - 既存の `Edit::AddNode`・`RemoveNode`・`MoveNode` は、枝分かれのある文書でも**背骨（主入力 `Primary` から各ノードの入力 0 をたどって出力 0 へ至る主鎖）に対する操作**として一般化する（枝に属するノードを背骨として誤削除・誤接続しない。枝を持つ `layer.blend` の `MoveNode` は、その枝ごと合流直前の DFS 順を保って背骨上を移動する）。これにより既存の線形 UI・既存テスト（E33・E4）がそのまま動作する。
- **最小 DAG 構造手（`Edit` へ追加。1 操作＝1 Undo 手）**：
  - M21（マスク付き調整のダイヤモンドを 1 手で差し込む）・M22（レイヤー追加・共有背骨を消さないプライベート部分木削除・レイヤー順移動・マスク付け替え）・固定入力管理を `Edit::Replace` に頼らず差分計画（`compile_snapshot`）と安全検証の上で 1 Undo 手として実行できるよう、次の最小プリミティブを `Edit`（serde `camelCase`・`specta` 対応）に追加する：
    1. **`InsertSubgraph`**：新規ノード列（`nodes: Vec<SubgraphNode>`。入力は `SubgraphPort::{Input, Node, New}` で既存ポートおよび配列内相対添字を記述）と、任意のつなぎ先（`splice: Option<SubgraphSplice>`。`Output`・`NodeInput`［末尾添字なら任意ポート追加］・`ReplaceConsumers`［この手で足す新規ノード以外の全既存消費先を差し替え］の 3 種）を 1 手で挿入し、反復 3 色 DFS で循環を検証して DFS 順へ整列する。`Committed.created` につなぎ先（なければ末尾）のルート／合流ノード ID を返す。
    2. **`RemoveSubgraph`**：指定ノード（`node`）を削除し、必要なら下流参照を `replacement: Option<PortRef>` へつなぎ直したうえで（参照が残るのに `replacement: None` なら `BadGraph`）、対象ノードの厳密な祖先のうち**他から参照されなくなったプライベートな上流枝ノードだけ**を逆位相順 1 パスで回収する（共有背骨・共有枝・無関係ノードは絶対に消さない）。
    3. **`RewireNode`**：既存ノードの入力ポート列（`inputs: Vec<PortRef>`）を付け替える（例：M22 のマスク任意ポート着脱・差し替え、入力接続先変更）。存在しないポート・自己参照・閉路・0 入力無効化・DFS 位相順再整列を検証し、無変更時は noop とする。
    4. **`AddInput` / `RemoveUnusedInputs`**：文書に非 `Primary` 入力スロット（`role: InputRole`・`decode: DecodeOptions`、`InputRole::Primary` は `BadGraph` で拒否）を既存最大 ID ＋ 1 で追加する手（`reuse_existing: true` で同一 `(role, decode)` の既存スロットがあれば noop、`Committed.created_input` に新規追加 ID、`Snapshot::find_input` で検索可）と、どのノード・出力からも参照されていない非 `Primary` 入力スロットを掃除する手（`InputRole::Primary` は絶対に消さない、無変更時は noop）。
- **検証・差分計画・テスト**：
  - `session/edit.rs` は変更部分の検証＋位相順（DFS 順）・非循環・`MAX_DOC_BYTES`・予約ノード ID 帯の保護・E8 を確かめる。
  - `Engine::compile_snapshot` は変更されない枝・背骨の `PlannedNode` を `Arc` 共有する。
  - 受け入れテスト E33（素朴な参照モデルとの一致）と E4（エディタ経路 vs 一括経路の完全一致）に、枝追加・ダイヤモンド挿入・部分木削除・入力付け替え・固定入力追加を混ぜたランダム編集列を追加する。

### 20.6 色の管理：ICC 行列＋TRC 変換と作業の色空間（段 6）

§5.2 の「v1 では色の変換をしない」をこの段で改める（ADR-249 (5)・ADR-260）。

- **文書スキーマ 4 と完全後方互換**：
  - `doc::SCHEMA` を `3 → 4` に上げ、`Graph` に `pub working_color_space: Option<WorkingColorSpace>`（JSON は `workingColorSpace`、スキーマ 3 の `doc_parts` ダイジェスト［E34］を不変に保つため `#[serde(default, skip_serializing_if = "Option::is_none")]`）を追加する。
  - `SCHEMA_STEPS` の `3 → 4` 移行は `workingColorSpace: None` を入れるだけ（形のみ移行）。また `Engine::delta` は前後の計画で `working_color_space` が変わったら出力全体を再描画（`everything(next)`）とする。
  - **`working_color_space == None`（既存スキーマ 3 文書すべて）**：色変換を一切行わない（v1 と完全同一の出力。既存の全ゴールデン・E2・E6・E7・過去版の作り直しが 1 ビットも変わらない）。
- **作業の色空間（`WorkingColorSpace`）**：
  - 値：`Srgb`・`DisplayP3` の 2 種（`#[serde(rename_all = "camelCase")]`：`"srgb"`・`"displayP3"`）。
  - **既定の選び方**（エディタで色管理を有効にして開く／固定素材を足すときの規則）：文書の全入力が sRGB・GraySrgb・ICC なしなら `Srgb`、いずれかの入力が Display P3・Adobe RGB・ProPhoto（または sRGB 色域を超える有効な Matrix+TRC）なら **`DisplayP3`** を選ぶ（文書上で明示変更も可）。
  - **利点**：`Srgb`・`DisplayP3` はともに sRGB 伝達関数（TRC）を持つため、単一入力の Adobe RGB・ProPhoto 写真も入力境界で `DisplayP3` へ変換されることで、M19 の全線形光操作（`imaging::linear`）・全調整／効果・WKWebView `display-p3` 表示（ADR-257）がそのまま正確に機能し、4 空間では `ColorSpaceAssumed` 警告も出なくなる。
- **ICC 行列＋TRC パーサーと決定的変換（`imaging::icc` 拡張）**：
  - **解析対象**：ICC v2 / v4 の RGB Matrix+TRC プロファイル（ヘッダ色空間 `RGB `、PCS `XYZ `、CLUT タグ `A2B0..2`/`B2A0..2`/`D2B0`/`B2D0` なし、`rXYZ`/`gXYZ`/`bXYZ`＋`rTRC`/`gTRC`/`bTRC` を持つ有効プロファイル。sRGB・Display P3・Adobe RGB (1998)・ProPhoto RGB を含む一般の Matrix+TRC）および `GRAY`＋`kTRC` プロファイル。
  - **TRC の完全解析**（超越関数は `crate::math::pow` のみ、OS libm 禁止）：
    - `curv`：`n == 0`（線形 $y = x$）、`n == 1`（`u8Fixed8Number` の純粋ガンマ $y = x^{\gamma}$。Adobe RGB の `0x0233 = 563/256 ≈ 2.19921875`・ProPhoto RGB の `1.8` 等を正確に読む）、`n >= 2`（16 ビット表の区間線形補間）。
    - `para`：`funcType` 0〜4（負の底・0 除算・非有限値は破損として却下）。
  - **原色行列と色順応（凍結）**：
    - ICC PCS は D50 基準。`rXYZ`・`gXYZ`・`bXYZ` の符号付き `s15Fixed16Number` 列ベクトルで 3×3 行列 $M_{\text{src}}$ を組み、行列式が特異でないこと・白点の和が D50（`[0.9642, 1.0, 0.8249]`）と妥当範囲内であることを検証する。変換先の標準行列 $M_{\text{sRGB}}$・$M_{\text{P3}}$・$M_{\text{AdobeRGB}}$（Bradford D65→D50 順応済みの定数）および $M_{\text{ProPhoto}}$（D50 原生）と各逆行列を f64 定数で凍結する。
  - **変換式（Relative Colorimetric・D50 PCS・凍結）**：
    1. 入力の符号化値（8 ビット $v \in [0..255]$・16 ビット $v \in [0..65535]$）を、ソース TRC から f64 で構築した 1D 復号表（256 または 65,536 項目）で線形光 $(R_s, G_s, B_s)$ に写す。
    2. 合成行列 $M = M_{\text{dst}}^{-1} \cdot M_{\text{src}}$（f64）を掛け、$[0.0, 1.0]$ へクランプして作業空間の線形光 $(R_d, G_d, B_d)$ を得る。
    3. 変換先 TRC（作業空間 `Srgb`/`DisplayP3` なら既存の `imaging::linear::Tables::encode` とビット一致；`AdobeRGB`/`ProPhoto` はそれぞれの凍結符号化関数・表）で 8/16 ビット整数へ戻す。
    4. アルファは変換せずそのまま保つ。`Indexed8` はパレットの各色（最大 256 色）へ同じ変換を当てて `Indexed8` のまま保つ。`Gray*` は `kTRC` を線形光化して作業空間 TRC へ写す（`GraySrgb` → `Srgb`/`DisplayP3` は恒等近道）。
    5. ソースと変換先が同一プロファイル種別（例：`Srgb`→`Srgb`、`DisplayP3`→`DisplayP3`）なら恒等近道で画素を触らずタイル共有する。
    6. **変換不能プロファイル**：CLUT（`A2B*`/`B2A*`）・CMYK・破損・特異行列などの `Other` プロファイルは変換せず元の画素・ICC のまま通し、入力境界で `ColorSpaceAssumed` 警告（`node: None`）を 1 回出す（落ちない。ファズ `icc` ターゲットで破損入力耐性を検証）。なお、その下流に線形光で計算する調整／フィルタ操作がある場合は、元の非対応 ICC がそのまま届くため操作側でも sRGB TRC 仮定の `ColorSpaceAssumed` 警告（`node: Some(id)`）が別途出る。
- **入力境界での適用・保存時の出力 ICC・明示的変換操作 `color.convert` v1**：
  - **入力境界変換**：`plan.working_color_space == Some(ws)` の計画では、実行器（`render`・`render_cached`・`render_area`・`plan_level`）が画像入力（`Primary`・`Fixed`）をノードへ渡す前に `ws` へ変換し、`ImageMeta.icc` を更新する（段 6 確定規則：恒等近道［無印→`Srgb`・`Srgb`→`Srgb`・`DisplayP3`→`DisplayP3`・`Gray*` sRGB TRC→`Srgb`/`DisplayP3`］ではゼロコピーで元 `ImageMeta.icc` をそのまま保ち、別色空間から変換したときだけ凍結最小 ICC v4 プロファイル［`standard_icc(ws)`／グレーは `standard_gray_icc(ws)`］を付与する。これにより無印 PNG・ドット絵へ不要な `iCCP` を増やさず、Display P3 や Adobe RGB・ProPhoto 変換後には必ず正確な `iCCP`/`APP2`/`ICCP` が付く）。入力境界変換の結果は派生指紋 `working_input_fingerprint(raw, ws)` で `NodeCache` へ静かにキャッシュし、1 手ごとに再変換せず、未キャッシュかつ未使用の入力（縮小段キャッシュ当たり時等）は画素変換を省く。
  - **明示的変換操作 `color.convert` v1**（`ops/color/convert.rs`）：作業色空間（例：`DisplayP3`）で編集した結果を出力直前に別プロファイル（`target: "srgb" | "displayP3" | "adobeRgb" | "proPhoto"`）へ明示的に変換・ICC 付与したい用途のための操作（`accepts: &[Image, Frames]`、`Lift::None`、`Reach::Same`、`REGION = true`、`Preview::Scaled`、`MetaAccess::Write` で画像・フレーム列とも `meta.icc` を凍結標準 ICC へ更新）。`working_color_space` と同じ凍結変換核を共有する。M20 は UI なしのため線形追加メニュー（`addableOps`）からは隠し、文言・カタログ・バインディングのみ同期する。

### 20.7 固定の素材（`InputRole::Fixed`）の永続化・GC・保存・エディタ口（段 7）

- **マイグレーション `0018_fixed_inputs.sql`**（`Plain`、新列＋新表のみ。`docs/data-model.md` §3・§4 も同時に更新）：
  - 現状は `item_version_inputs` に `blobs` への外部キーがなく、固定素材の参照元アイテムがゴミ箱から空にされると `files/` の実ファイルが消えて過去版や下書きが作り直せなくなる。これを防ぐため、**3 系統の参照すべて**を `blobs(id)` の外部キー（`ON DELETE` なし）として持ち、**すべて `library::ledger::REFERRERS` に登録**する（テスト `release_sees_every_table_that_references_the_ledger` が見張る）：
    1. **版（`item_version_inputs`）**：`ALTER TABLE item_version_inputs ADD COLUMN blob_id INTEGER REFERENCES blobs(id)`＋索引 `idx_item_version_inputs_blob`（`role = 'fixed'` の行は必ず非 NULL の `blobs.id` を指す。既存行はすべて `primary` のため NULL のままでよく、10 万件でも一瞬で終わる）。
    2. **未保存の下書き（`edit_draft_blobs`）**：`(item_id INTEGER NOT NULL REFERENCES edit_drafts(item_id) ON DELETE CASCADE, blob_id INTEGER NOT NULL REFERENCES blobs(id), PRIMARY KEY (item_id, blob_id)) WITHOUT ROWID`＋索引 `idx_edit_draft_blobs_blob`。下書き保存時（`drafts::save`）に文書の全 `InputRole::Fixed` の `blob_id` を同期し、下書き破棄・保存完了・アイテム削除（CASCADE）で消す。
    3. **保存ジョブ（`edit_job_blobs`）**：`(job_id INTEGER NOT NULL, blob_id INTEGER NOT NULL REFERENCES blobs(id), PRIMARY KEY (job_id, blob_id)) WITHOUT ROWID`＋索引 `idx_edit_job_blobs_blob`。`start_save` がジョブと文書部品を積む同じトランザクションで固定素材の `blob_id` を登録し、ジョブ完了（コミット後は版の `item_version_inputs.blob_id` が引き継ぐ）または失敗・中止後の保持期間（7 日。`gc::GRACE_MS`、部品の根と同じ寿命）を過ぎたときに GC が行を消して `ledger::release` を通す。
- **ゴミ箱を空にする処理・GC での解放と孤立ゼロ**：
  - `items::plan_empty_trash` および `items::delete_trashed`（`crates/kura-core/src/items.rs`）の解放候補ハッシュ収集・`'delete'` 予告に、削除対象アイテムの `item_version_inputs.blob_id`（`fixed`）および `edit_draft_blobs.blob_id` を追加する。
  - これにより、固定素材を参照する最後のアイテムをゴミ箱から空にしたとき・最後の版が消えたとき・下書きを捨てたとき・失敗ジョブが 7 日を過ぎたときに、参照ゼロとなった固定素材ブロブが確実に解放・ファイル削除され、`integrity` チェックの `unreferenced == 0` を厳守する。
- **保存・版に戻す・GC 照合・アンカー・退役デコーダ（`kura-core/src/edit/`）**：
  - `save::check_doc` を「`Primary` がちょうど 1 つ（`input == 0`）、`Fixed` が 0 個以上、`Selection` なし、出力が `Expand::One` 1 つ」へ広げる。
  - **読み取りとアンカー**：保存・版に戻す・GC 照合とも、`Primary` とすべての `Fixed` 入力を同じ手順（アンカーがあればアンカー、なければ台帳 `blobs` から `source_hash` でファイル解決してデコード、再現しない Platform/External デコーダなら `Fixed` 入力にもアンカーを作成）で読み、全入力を `item_version_inputs` へ記録する。
  - **TOCTOU 対策（保存ステップ 6）**：台帳の門（`Library::ingest_exclusive`）を取ったトランザクション 1 で、読んだすべての `Fixed` 入力の `blobs.id`（および既存アンカー）がまだ存在することを再確認し、描いている間に消えていれば `Conflict` を返す。
  - **同ハッシュ・別拡張子の再取り込み整合**：元アイテムが削除されて固定素材ブロブだけが台帳に残っている状態で、同一ハッシュ・別拡張子のファイルが再取り込みされても、`ledger::register`・`import::store::find_owner` が台帳の拡張子規則と矛盾しないよう検証・テストする。
  - **`edit::retire`（退役デコーダ移行）** と **`versions::check_invariants`**：`item_version_inputs` の `role = 'fixed'` 行も対象に含める（`fixed` 行は `blob_id IS NOT NULL` かつ `blobs.hash == source_hash` であることを不変条件で検査）。
- **エディタの固定素材口とプール（`kura-core/src/edit/editor/`）**：
  - エディタの `State` に固定素材プール（`BTreeMap<Digest, LoadedFixed>`：デコード済みの `FingerprintedInput`・`Shape`・参照元 `blob_id`）を持つ。
  - Undo・Redo やノード削除で一時的に文書から外れた `Fixed` 入力を即座に再デコードし直さずに済むよう、セッション中はプールで保持して現在の `plan.inputs` へ射影してエンジンへ渡す（セッションを閉じるとき、または明示的な不要素材整理時に `unregister_external` で一括解放し、追加時は対話予算で読み取り見積もりを確保してから `register_external` で計上する）。
  - 台帳のハッシュ（またはアイテム ID）から固定素材を解決してエディタへ足す内部口（`editor::add_fixed_input` 等の `kura-core` API）を用意し、保存・下書き・版戻しまでを結合テストで貫通させる（UI・新規フロント画面は M21・M22）。
- **固定の素材を使うレシピの束（§15）の扱い**：
  - M20 では作らず **M22（レイヤー付き書き出しの束設計。ADR-249 (7)）に回す**（ADR-260）。`Recipe::new`・`Recipe::from_doc`・`Engine::load_recipe` は引き続き `InputRole::Fixed` を拒否し、回帰テストで守る。

### 20.8 受け入れテスト・計測・NFR（段 8）

- **受け入れテスト**（§17 に E63〜、§14.1 に S25〜 として段ごとに追加）：
  - **E63（段 1）**：疎なゼロタイル（全バイト 0 のみ `Tile::Zero`、Straight Alpha `α = 0` RGB 保持、既存ダイジェスト完全一致、`Value::chunks` 0 バイト計上）、`image.blank` v1（0 入力・24MP 全ゼロのヒープ ≒ 0・`enabled = false` 拒否）、任意 `PortSpec`、`layer.blend` v1 のゴールデン・適合・性質（不透明下地維持・`α_eff == 0` での `base` 保持と任意 `offset` のタイル共有短絡・マスク範囲外 0・`offset` 境界、`top` 枝を持つ `layer.blend(enabled = false)` の `render`／`render_area`／`render_cached` パススルー）。
  - **E64（段 2）**：多入力の `Op::reach_for`・`render_area`・`render_view`・`delta` が枝分かれ文書で全体描画とビット一致、`fallbacks == 0`・`rebased == 0`、全入力ポートの `reach_is_sound`。
  - **E65（段 3）**：枝分かれ DAG の `plan_level`（複数継ぎ目非衝突、ダイヤモンド × `ScaledFullAnalysis` 共有継ぎ目 1 個、枝別 `Indexed8`、E32 近似精度・段 0 一致・保存拒否、`SeamLastGuard` 複数継ぎ目保護）。
  - **E66（段 4）**：背骨キャッシュピンによる上の枝編集時の下層ヒット（再計算 0 回）、DFS トポロジ順での `estimate.peak` 非爆発（10 レイヤー 24MP が予算内）、`mem_smoke` 24MP 多レイヤー。
  - **E67（段 5）**：DAG `EditSession`（背骨互換 3 手＋枝挿入・プライベート部分木削除・接続変更・固定入力管理）の素朴参照モデル一致（E33 拡張）とエディタ／一括完全一致（E4 拡張）。
  - **E68（段 6）**：ICC Matrix+TRC（sRGB・Display P3・Adobe RGB・ProPhoto・`curv` `n=0/1/LUT`・`para` 0..4）の決定的変換・往復精度・作業色空間（`Srgb`/`DisplayP3`）・`color.convert` v1・スキーマ 3 完全互換・CLUT/破損の無変換警告とファズ `icc` 耐性。
  - **S25〜S29（段 7）**：固定素材を含む上書き・別名保存・版戻し（GC 後再構築）・元アイテムをゴミ箱から空にしても固定素材が消えないこと・最後の参照消滅（ゴミ箱空にし／下書き破棄／7 日後の失敗ジョブ掃除）で固定素材が解放され `unreferenced == 0` になること・`Fixed` 入力のアンカー作成と OS デコーダなし再構築・`Fixed` 入力の退役デコーダ移行（`retire`）・`crash-loop` 強制終了で食い違い 0 件・`Recipe` での `Fixed` 拒否維持。
- **ベンチマークと確定した目標（段 8 で実測し、利用者承認により NFR-11・NFR-17・NFR-28 を `docs/requirements.md` に確定。ADR-261）**：
  - 基準構成：**24MP（6000×4000）・10 レイヤー構成**（24MP JPEG 写真［`Rgb8` 下地、`layer.blend` の不透明下地維持］1＋`Rgba8` 疎な画素［非ゼロタイル充填率 5〜10%］／`InputRole::Fixed` PNG 素材［面積 ~6.25%］レイヤー 5＋ダイヤモンドのマスク付き調整を含む調整レイヤー 4）。純 `Rgba8` 背骨は `mem_smoke` の `jpeg-24mp-10layer-rgba-bfs-png` およびエディタ取り置き検証 `reserved-check` で別途確認。
  - 計測条件は NFR-11〜17・27 と同じ（Apple M4 Max・リリースビルド・`MallocSpaceEfficient=1`・プール 3 スレッド・`QUIET_LOAD < 8.0`、4・16 スレッド比較付き）。

### 20.9 性能の目標（確定値）と、段の中で決めたこと

| 項目 | 確定目標（`docs/requirements.md`・ADR-261） | 段 8 実測（3 スレッド静穏回 3 回の幅） |
|---|---|---|
| 24MP・10 レイヤー構成の最上段の枝の 1 手（段 2 プレビュー、`photo-layers10-top`） | **NFR-11**（p95 25 ms 以内） | p95 **2.24〜2.81 ms**（`misses = 2`、達成） |
| 24MP・10 レイヤー構成＋Display P3 作業色空間（Adobe RGB 主入力＋sRGB 固定素材 2＋枝の `color.convert`）の最上段 1 手（`photo-layers10-p3-top`） | **NFR-11**（p95 25 ms 以内） | p95 **2.20〜3.32 ms**（`misses = 2`、達成） |
| 24MP・20 レイヤー構成の最上段の枝の 1 手（段 2 プレビュー、`photo-layers20-top`） | **NFR-11**（p95 25 ms 以内） | p95 **2.43〜2.58 ms**（`misses = 2`、達成） |
| 24MP・10 レイヤー構成の中段編集（5 層目 `adjust.hsl`、`photo-layers10-mid`） | 参考記録 | p95 **10.72〜12.61 ms**（`misses = 4`） |
| 24MP・10 レイヤー構成の等倍保存（JPEG q90）増分（`photo-save-layers10`） | **NFR-28**（中央値 **500 ms** 以内） | 中央値 **311.3〜335.8 ms**（達成） |
| 24MP・10 レイヤー構成＋Display P3 作業色空間＋出力 `color.convert(srgb)` の等倍保存（JPEG q90）増分（`photo-save-layers10-p3`） | **NFR-28**（中央値 **900 ms** 以内） | 中央値 **579.1〜612.9 ms**（達成） |
| 24MP・20 レイヤー構成の等倍保存（JPEG q90）増分（`photo-save-layers20`） | **NFR-28**（中央値 **1,000 ms** 以内） | 中央値 **597.0〜648.5 ms**（達成） |
| 24MP・10/20 レイヤー・Display P3＋固定素材のメモリ（保存通し `mem_smoke`・エディタ取り置き） | **NFR-17**（予算 4 GiB 内、見積もり × 1.25 ＋ 4 MiB 以内、狭予算 `Limit`） | 通し **189.7〜285.8 MiB**・エディタ取り置き `min(1 GiB, 予算 / 2)` 維持・狭予算 128 MiB `Limit` 達成 |

段の中で決めたこと：

- 疎なゼロタイルの静的ゼロ領域の配置と自動圧縮コスト → 段 1 で確定（512 KiB `.bss` 静的ゼロ配列 `ZERO_TILE`、8 バイト単位 `is_all_zero` 自動圧縮）。
- 予約ノード ID 上限 `MAX_USER_NODE_ID` と複数継ぎ目 `LevelPlan` API → 段 3 で確定（`MAX_USER_NODE_ID = u32::MAX - 0x10000`、`LevelPlan.seams: Vec<(PortRef, NodeId)>`）。
- 段 0 での背骨キャッシュ追加ピンの上限割合とエディタの取り置き `default_reserved` → 段 4 で確定（段 0 は 50%・段 1〜3 は 75% 安全弁、`default_reserved = min(1 GiB, 予算 / 2)` 維持）。
- `WorkingColorSpace::Srgb` 時の出力 `ImageMeta.icc` 方針 → 段 6 で確定（無印入力→`Srgb` は恒等近道で無印のまま保持、他空間からの変換時と `color.convert` 明示変換時は凍結最小 ICC v4 プロファイル `standard_icc` / `standard_gray_icc` を付与）。
- 固定素材ブロブの 10 万件ライブラリでの `0018` マイグレーション時間と `EXPLAIN QUERY PLAN` → 段 7 で実測確定（`0018_fixed_inputs` 単体 **0.42〜0.43 ms**、v6→v18 合計 1,008〜1,030 ms、新規 3 索引を含む計 6 索引すべて `SEARCH ... USING INDEX`・意図外 `SCAN` 0 件）。
- 最終的な NFR-11・NFR-17・NFR-28 の数値 → 段 8 の実測後に利用者承認で確定（NFR-11 に 10 層・Display P3 10 層・20 層の最上段 1 手を追加、NFR-28 は 500 / 900 / 1,000 ms で凍結。ADR-261）。

危うい所：

- Straight Alpha の「α = 0 の RGB 保持」を破って α = 0 タイルを無条件に `Tile::Zero` 化すると既存ドット絵のダイジェストが壊れる → 全バイト `0` のタイルだけを `Tile::Zero` にする制約で防ぐ（段 1）。
- 外部 JSON の `NodeId` と合成継ぎ目ノード ID の衝突 → 予約帯または明示的上限で構造的に分離する（段 3）。
- ダイヤモンド構造＋`ScaledFullAnalysis` で `base` の二重縮小や段 0/段 k 混在が起きる → `full_set` 2 パス規則で境界出力ポートごとに共有継ぎ目を高々 1 つだけ置く（段 3）。
- 幅優先のノード順で中間ラスタが合流まで生き残り 24MP 10 レイヤーでメモリが爆発する → DFS トポロジ順を標準にして枝ごとに解放する（段 4）。
- 固定素材を参照する版・下書き・待機中保存ジョブのいずれかが `REFERRERS` から漏れると GC／ゴミ箱空にしで素材が消失し、逆に解放候補収集から漏れると孤立ブロブが残り続ける → 3 系統すべてを `REFERRERS` と `empty_trash`／GC 解放候補の両方に登録し、`integrity` 検査と `crash-loop` で検証する（段 7）。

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
  - `testing::region` に枝分かれ DAG 生成器 `random_dag` とトポロジ維持編集器 `random_dag_edit`（ダイヤモンド共有・任意マスク・`image.blank`・`layer.blend` 含む）を追加し、ファズ補助 `check_region_and_delta` も非線形文書で `random_dag_edit` を使うよう拡張した。
  - `tests/region.rs` の `reach_is_sound`・`region_equals_full_crop`・`region_declarations_match_the_implementation` を全入力ポートへ拡張し、`layer.blend` 境界ケース 5 件と `render_area_matches_full_on_branching_dags`・`tests/delta.rs` の `inferred_delta_contains_actual_on_branching_dags`・受け入れテスト `tests/m20_stage2.rs`（E64）を追加した。

**段 3（`plan_level` の枝分かれ DAG 対応）**（2026-12-20。ADR-260）：

- **非衝突合成 ID 予約帯（`doc.rs`・`session/edit.rs`）**：
  - `doc::MAX_USER_NODE_ID = u32::MAX - 0x10000`（`0xFFFE_FFFF`）を導入し、`Graph::check_structure`・`doc::load_value`・`Graph::push_linear`・`doc::compose_at`・`Edit::AddNode` ですべてのユーザーノードを `< MAX_USER_NODE_ID`（`next_id <= MAX_USER_NODE_ID`）に制約した。合成 `Downscale` 継ぎ目ノードは `SEAM_NODE`（`u32::MAX`）から降順（上限 `MAX_SEAMS = 0x10000`）で予約帯のみを使うため、外部 JSON とも絶対に衝突せず、単一継ぎ目の先頭スロットは従来どおり `SEAM_NODE` を保つ。`PortRef` に `PartialOrd, Ord` を導出した。
- **2 パス DAG `plan_level`・共有継ぎ目・枝別 `Indexed8`（`render/preview.rs`・`render/mod.rs`・`testing/preview.rs`）**：
  - `LevelFallback::NotLinear` を撤廃し（複数出力・量子化は `LevelFallback::NotImage(SEAM_NODE)`）、`LevelPlan` に `seams: Vec<(PortRef, NodeId)>`（単一継ぎ目互換補助 `seam` は維持）、`Plan` に `seam_node_ids()`・`input_ids()` を追加した。
  - 出力から到達可能なノードのみを対象に、パス 1 で `FullOnly`・`ScaledFullAnalysis` の `need_ports`・中間 `Indexed8`／非画像ノードを種として逆位相順 1 走査で `full_set` を上向き閉包し、パス 2 で `SeamBuilder` により境界ポートごとに共有 `Downscale` を高々 1 個だけ挿入する。無効ノードの `pass()` も変換済み `mapped_inputs` 全体を保持し、有効／無効切替時の `delta` 整合を保った。
  - 枝別 `Indexed8`：最終出力が `Indexed8` の経路は `LevelFallback::Indexed` で段 0 に落とし、中間枝の `Indexed8` ノード（`palette.replace` 等）は `full_set` に残して等倍評価したのち非 `Indexed8` 合流境界の `Downscale`（`smooth_format(Indexed8) == Rgba8`）で段 k へ展開することで、大きな `Rgb8` 背骨が段 0 へ落ちないようにした。
  - `testing::preview::check_levels` を複数継ぎ目の全等倍祖先検証へ拡張し、受け入れテスト `tests/m20_stage3.rs`（E65。ランダム枝分かれ DAG 60 件 × 3 段 = 180 描画で異常・フォールバック 0 件）を追加した。
- **エディタ複数継ぎ目保護と部分計画入力射影（`render/cache.rs`・`kura-core/src/edit/editor/{view,histogram,image_tools,tests}.rs`）**：
  - `NodeCache::seam_last_ids()` を追加し、`SeamLastGuard::new(cache, &plan.seam_node_ids())` が `cache.seam_last_ids()` と今回計画の継ぎ目の和集合を退避・復元するように一般化した（`compare_view` の `render_view` → `unpin_after` でもメインキャンバスの第 2 継ぎ目以降が消されないことを単体テストで検証）。
  - `compile_port_plan` が到達可能な入力スロット（主入力は種共有のため常に残す）へ絞り、共通ヘルパ `plan_inputs` で `histogram`・`auto_apply_node`・`compare_view`・`pick_white_balance` の入力マップを計画の `input_ids()` へ射影するよう整合させた。`fallback_name` から `NotLinear` を削除した。

**段 4（キャッシュ戦略・DFS トポロジ順の見積もり・取り置き見直し）**（2026-12-20。ADR-260）：

- **背骨合成結果のキャッシュピン保持（`render/cache.rs`・`render/view.rs`）**：
  - `merge_pin_candidates` と `NodeCache::select_focus_pins` を実装した。`focus` ノードから順方向 BFS で影響集合 `affected` と最短ホップ数 `dist` を求め、出力到達集合 `reaches_output` との交差にある有効な多入力合流ノードを `(dist, 位相順)` 昇順で走査し、各合流ノードの `affected` に含まれない入力ポート（ポート 0＝下の背骨合成結果を最優先、次いで不変マスク・他枝）を重複除去して収集する。
  - 安全弁は段 0 が `capacity / 2`（50%）、段 1〜3 が `capacity * 3 / 4`（75%）とし、既存の `focus` 自身の入出力・解析ピンは常に維持した上で超過する追加ピンを張らない。`unpin_after` で描画後の実チャンク量に対して安全弁を再評価するため、疎なゼロタイルを含む層は実メモリどおりに計上され、段 0 小容量キャッシュでの `admit_cached` 破綻も起きない。
- **決定的 DFS トポロジ順正規化と疎な出力見積もり（`render/{mod,incremental,preview,estimate}.rs`・`op.rs`・`ops/image/blank.rs`）**：
  - `render::dfs_order`（明示的反復スタックによる後行順 DFS。10,000 ノードの深い線形鎖でもスタックあふれせず、線形鎖・既 DFS 文書では元の順と完全一致、未到達ノードは末尾に元の順で保持）を `Engine::compile`・`Engine::compile_snapshot`・`Engine::plan_level` の 3 箇所すべてに適用した（`plan_level` では `Downscale` 継ぎ目が等倍ソース直後に配置され、次枝へ移る前に等倍中間値を解放する）。
  - `Op::output_bytes`（既定 `out.value_bytes()`）を追加し、`image.blank` が全バイト 0 塗り時に `0` を返すよう実装、`estimate.rs` の `render_stage` と `tests/budget.rs` へ反映した。幅優先 24MP 10 レイヤーの `estimate.peak` は正規化前の 1,056 MB（1,007 MiB）から 264 MB（252 MiB）へ削減され、20 レイヤーでも完全同値（$O(1)$）であることを `tests/m20_stage4.rs`（E66）で確認した。
- **24MP 多レイヤー実測と `budget::default_reserved` 結論（`crates/kura-devtools/src/mem_smoke.rs`、Apple M4 Max・release・3 スレッド）**：
  - 常時スモーク `jpeg-multilayer-bfs-png`（1024×768・幅優先 10 レイヤー）と重い 24MP ケース 3 本・エディタ取り置き検証を追加して実測した：
    - `jpeg-24mp-10layer-sparse-jpeg`（RGB8 背骨＋疎 5＋調整 4 → JPEG）：読む 138.5 MiB（見積 274.7）・通し **189.5 MiB**（見積 801.1、描く見積 **320.4 MiB**）
    - `jpeg-24mp-10layer-rgba-bfs-png`（RGBA8 背骨＋幅優先 10 層 → PNG）：読む 138.5 MiB（見積 274.7）・通し **237.6 MiB**（見積 670.3、描く見積 **366.2 MiB**）
    - `jpeg-24mp-20layer-sparse-jpeg`（幅優先 20 層 → JPEG）：読む 138.5 MiB（見積 274.7）・通し **195.7 MiB**（見積 801.1、描く見積 **320.4 MiB**。10 層比 +6.2 MiB、見積は完全同値）
  - エディタ取り置き（`default_reserved = min(1 GiB, 予算 / 2)`、8 GB Mac 2 GiB 予算・16 GB Mac 4 GiB 予算）：
    - 24MP 10 レイヤー RGBA8：外部入力 68.7 MiB、段 2 キャッシュ **150.9 MiB**（ピン 9.0 MiB、追い出し 0、最上段 1 手ドラッグ **1.78〜2.20 ms**・下層 0 再計算）、段 0 100% 部分表示キャッシュ **158.3 MiB**（ピン 6.5 MiB）、段 0 全体見積 **274.7 MiB**。
    - 24MP 20 レイヤー RGBA8：段 2 キャッシュ **211.2 MiB**（ピン 8.3 MiB、追い出し 0、最上段ドラッグ **1.87〜2.25 ms**・下層 0 再計算）、段 0 全体見積 **274.7 MiB**。
    - 24MP 10 レイヤー RGBA8＋フルサイズ 24MP RGBA8 固定素材 3 枚（外部入力計 343.3 MiB）：段 2 キャッシュ **425.6 MiB**（追い出し 0、最上段ドラッグ **1.74〜2.17 ms**）、段 0 部分キャッシュ **432.9 MiB**、段 0 全体も `admit_cached` 通過。
  - **結論**：疎なゼロタイル＋DFS 解放＋背骨ピンにより 1 GiB 枠に対して 57% 以上の余力を残して動作するため、`budget::default_reserved` は現行の `min(1 GiB, 予算 / 2)` を維持する。

**段 5（セッションの手：`EditSession` の DAG 枝操作）**（2026-12-20。ADR-260）：

- **既存線形 3 手の背骨互換一般化（`crates/kura-engine/src/session/edit.rs`）**：
  - `backbone_chain`（出力 0 から入力 0 をたどって文書の入力に着く主鎖を $O(N \log N)$ で抽出）と、反復 3 色 DFS による非再帰循環検査＋決定的 DFS トポロジ順整列 `topo_dfs_indices`／`reorder_snodes` を導入した。
  - `AddNode`・`RemoveNode`・`MoveNode` は枝分かれ文書でも背骨に対して互換動作し、枝付き `layer.blend` の `MoveNode` は枝ノード列ごと合流直前の DFS 順で移動する。0 入力根文書・背骨外ノード・他枝やダイヤモンド子孫から参照されるノードの削除・循環を生む移動はすべて `IssueCode::BadGraph` で無汚染拒否する。
- **最小 DAG 構造手 5 種とバインディング同期（`session/{mod,edit,snapshot}.rs`・`src/ipc/bindings.ts`）**：
  - `SubgraphPort::{Input, Node, New}`・`SubgraphNode`・`SubgraphSplice::{Output, NodeInput, ReplaceConsumers}` と、`Edit::{InsertSubgraph, RemoveSubgraph, RewireNode, AddInput, RemoveUnusedInputs}`（すべて serde `camelCase`・`deny_unknown_fields`・`specta::Type`）を追加した。
  - `Committed.created_input: Option<InputId>` と `Snapshot::find_input` を追加し、`export_bindings` で `src/ipc/bindings.ts` を同期した。
  - どの構造手も未変更ノードの `Arc<SNode>` を共有し、差分計画 `Engine::compile_snapshot` で `Arc<PlannedNode>` 共有および `NodeCache` ヒットが維持されることを確認した。
- **受け入れ・性質テスト（`tests/m20_stage5.rs`・`tests/session.rs`・`tests/e4.rs`）**：
  - E67（`tests/m20_stage5.rs` 5 本）：レイヤー枝追加・枝上 `AppendItems`/`SetParam`・背骨 3 手・マスク任意ポート着脱・レイヤー順入れ替え・M21 マスク付き調整ダイヤモンドの 1 手挿入／1 手 Undo・`RemoveSubgraph` 共有保護・`AddInput`/`RemoveUnusedInputs`（`Primary` 絶対保護）と Undo/Redo・不正操作および型不一致 `preview_if` 無汚染拒否・枝上巨大 `paint.actions` の `Arc<SNode>`/`Arc<PlannedNode>` 共有を検証した。
  - E33（`tests/session.rs`）：素朴参照モデルとランダム生成を全 14 手・枝分かれ DAG へ拡張し、16 シード × 180 手＝2,880 手で全手の `ok`・`invalid`・`noop`・`limit` 網羅と 100% 一致を確認した。
  - E4（`tests/e4.rs` `editor_path_matches_batch_path_on_branching_dag_edits`）：4 キャッシュ上限（0・4 KiB・64 KiB・1 GiB）× 45 手の枝分かれ DAG ランダム編集列で、エディタ経路（3 スレッド・差分計画・キャッシュ）と一括経路（別エンジン `load → compile → render`・1/8 スレッド）の計画・ダイジェスト・警告・PNG 書き出しバイト列が全手一致することを確認した。

**段 6（色の管理：ICC 行列＋TRC 変換と作業の色空間）**（2026-12-20。ADR-260）：

- **文書スキーマ `3 → 4` と `WorkingColorSpace`（`doc.rs`・`session/`・`doc_parts.rs`・`recipe/`）**：
  - `doc::SCHEMA = 4`、`SCHEMA_STEPS` に `schema_3_to_4`（形のみ移行、`workingColorSpace` 省略＝`None`）、`WorkingColorSpace::{Srgb, DisplayP3}`、`Graph.working_color_space: Option<WorkingColorSpace>`（`#[serde(default, skip_serializing_if = "Option::is_none")]`）を追加した。既存スキーマ 3 文書は `working_color_space == None` の無変換互換を保ち、E34 `doc_parts::tests::parts_format_is_frozen` の凍結ダイジェストが 1 ビットも変わらないことを確認した。
  - `Snapshot::working_color_space()`・`Head.working_color_space`（`SnapshotDiff::head_changed` 連動）・`Edit::SetWorkingColorSpace` を追加し、E33（`tests/session.rs`）を全 15 手へ拡張した。`doc::compose_at` は `base.working_color_space` を継承し、`Recipe::from_doc` はレシピ側に特定画像の作業色空間を持ち込まない（`None`）。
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

**段 7（固定の素材 `InputRole::Fixed` の永続化・GC・保存・版戻し・エディタ口）**（2026-12-20。ADR-260）：

- **マイグレーション `0018_fixed_inputs.sql` と 6 系統 `REFERRERS`（`kura-core/migrations/0018_fixed_inputs.sql`・`db/`・`library/ledger.rs`）**：
  - `item_version_inputs.blob_id`（`REFERENCES blobs(id)`＋`idx_item_version_inputs_blob`）、`edit_draft_blobs`（`item_id` CASCADE＋`blob_id`＋`idx_edit_draft_blobs_blob`）、`edit_job_blobs`（`job_id`＋`blob_id`＋`idx_edit_job_blobs_blob`）を Plain マイグレーションで追加し、3 表すべてを `library::ledger::REFERRERS` へ登録して `ledger::blob_of`・`ledger::blob_by_id` を追加した。
  - `db::migrate_tests`・`library::ledger`・`items`・`edit::drafts`・`edit::gc` の各 `EXPLAIN QUERY PLAN` テストで新規問い合わせがすべて索引検索（意図外 `SCAN` 0 件）であることを検証し、10 万件合成ライブラリ（`kura-devtools bench migrate --items 100000 --history --runs 3`、M4 Max・release）で `0018_fixed_inputs` **0.420〜0.429 ms**（v6→v18 合計 1,008〜1,030 ms、外部キー違反 0・FTS/quick_check ok）を実測した。
- **全参照消滅経路での厳密解放と複数入力保存・版戻し・GC・退役移行（`items.rs`・`edit/{versions,drafts,save,gc,retire}.rs`・`edit/save/{read,revert,retire}.rs`）**：
  - `items::plan_empty_trash`／`delete_trashed` に `item_version_inputs.blob_id` と `edit_draft_blobs.blob_id` の予告・回収・`ledger::release` を追加した。`drafts::put_draft` で `edit_draft_blobs` を同期し、`drafts::save_in`／`discard_in` は常に `ingest_exclusive()` の中で旧参照を確認して（TOCTOU 防止、旧参照なし時は 1 トランザクション高速経路）参照ゼロとなった固定素材を `'delete'` 予告→解放→ファイル削除する。さらに `commit_overwrite`・`commit_save_as`・`commit_revert`・`revert_reuse` でも `announce`（Tx1）で `edit_job_blobs`／`edit_draft_blobs` 候補を `'delete'` 予告し、Tx2 で `settle_after_save` が返す外れた下書きブロブと `edit_job_blobs` をまとめて `ledger::release` し、コミット後に実ファイル削除＋`'delete'` 予告消去を行うよう統一した。
  - `save::check_doc` を「`Primary` 1 個（`InputId(0)`）＋`Fixed` 0..N 個＋`Selection` なし＋`Expand::One` 1 出力」へ拡張し、`start_save` は `jobs.enqueue_then`（自ジョブ ID を除外する `pending_save_other`）で `edit_job_blobs` を同一トランザクション登録し、コミット／`Tx1::Existing`（`finish_existing`：解放と `committed` 途中経過の同一トランザクション記録による直後強制終了からの冪等復帰つき）で掃除・解放する。失敗・中止した保存ジョブの `edit_job_blobs` は最古バックアップを考慮した `cutoff`（`gc::due` と `gc::sweep_job_blobs` の両方で一致）により解放し、`EditHandler::check_retry` が再試行時に文書・全固定素材の存在を確かめて `edit_job_blobs` 保護を復活させる。`gc::SHARED` も 6 系統すべてを索引検索する。
  - `save::read::read_multi_inputs` に全入力の形読み→計画・予算確保→全入力の値読み＆アンカー化を統合し、保存・版戻し（`revert::rebuild`）・GC 照合（`verify_version`）のすべてで `Primary` と全 `Fixed` 入力（アンカー含む）を共通処理した。保存段 6 `announce`（`ingest_exclusive` 下）で全 `Fixed` 入力の `blob_id` および既存アンカーの存在を再確認（消失時は `Conflict`）する TOCTOU 防御を入れた。
  - `versions::check_invariants` に `role = 'fixed'` の `blob_id IS NOT NULL`・`blobs.hash == source_hash` 検査を追加し、`edit::retire`＋`save::retire` を `role = 'fixed'`（`ledger::blob_by_id` 解決）と退役画像デコーダ（`promote_recorded_image` → PNG アンカー）へ拡張した。
- **エディタの固定素材プールと入力射影（`kura-engine/src/session/`・`edit/editor/{mod,autosave,histogram,image_tools,formats}.rs`）**：
  - `Edit::AddInput` に任意の `promote_working_color_space` を追加して広色域固定素材追加による `Srgb → DisplayP3` 自動昇格を 1 Undo 手へ統合し（`reuse_existing` 再利用 noop 時は昇格なし、`bindings.ts`・E33 参照モデル同期）、`EditSession::referenced_inputs` で履歴全体（Undo・現在・Redo・仮の値）の入力スロットを列挙できるようにした。
  - `editor::State` に `fixed_pool: BTreeMap<(Digest, [u8; 32]), LoadedFixed>`・`explicit_color_space`（`finish_open` でも既存保存版・下書きの明示 `Srgb` を自動復元）・`shapes_for`・`sync_inputs_for_current`・`plan_inputs` を実装し、`open` 時の既存版・下書き `Fixed` 読み込みから、`editor::add_fixed_input`・`editor::add_fixed_item`（音声セッション拒否・対話予算確保・`register_fixed_external` による `TooLarge`/`Busy` 厳密判定とロールバック）・`editor::prune_fixed_pool`（`referenced_inputs` により履歴内素材を保持し履歴外のみ解放）・閉鎖時の外部入力解放まで一貫させた。`render`・`sample`・`histogram`・`compare_view`・`auto_adjust`・`white_balance`・`save` の全経路が現在の `plan.inputs` 射影を通る。
- **受け入れテスト S25〜S29 と実機 SIGKILL `crash-loop --fixed`（`edit/fixed_tests.rs`・`kura-devtools/src/crash_loop.rs`）**：
  - `kura-core/src/edit/fixed_tests.rs` に S25〜S29（9 テスト：上書き／別名／GC 後版戻し／4 段強制終了復帰・全参照消滅経路・`SaveAs`／`settle_after_save`／`Tx1::Existing` 冪等復帰・最古バックアップ考慮 `cutoff` ＆ `check_retry`・`Fixed` アンカー／OS デコーダなし再構築／`edit::retire`／TOCTOU・同ハッシュ別拡張子再取り込み＆`Recipe` 拒否維持・エディタ固定素材プール一連動作＆1 手昇格／履歴保護 `prune_fixed_pool`／予算・音声ガード）を実装し、全件 `assert_consistent`（`unreferenced == 0`）通過を確認した。
  - `kura-devtools edit crash-loop --fixed`（固定素材 `stamp.png` の元アイテムをゴミ箱から空にした状態で `layer.blend` 保存・下書き・版戻し・+8 日 GC を反復しつつ子プロセスを SIGKILL し、さらに `stale_job_blobs == 0` を検査）をリリースビルドで 20 回完走（`mismatches: 0`・`childExitedEarly: 0`・総版 146・版戻し 37・GC 解放 144・保存ジョブ 145・GC ジョブ 74）。

**段 8（計測・NFR 確定・ファズ・締め）**（2026-12-20。ADR-261）：

- **多レイヤーベンチマークハーネスと NFR-11・NFR-28 凍結（`kura-engine/src/testing/bench.rs`・`kura-devtools/src/bench_edit.rs`・`kura-devtools/src/bench_edit/{editor,batch,layers,report}.rs`・`tests/bench_edit.rs`）**：
  - `Editor::open_multi`・`batch::save_once_multi_timed`・`batch::save_fresh_multi` と新モジュール `bench_edit::layers`（`--only 28`）を実装した。24MP JPEG 写真（`Rgb8` 下地、`layer.blend` 不透明下地維持）＋`Rgba8` 疎レイヤー（非ゼロタイル充填率 5〜10% を単体テストで検証）＋`InputRole::Fixed` PNG 2 枚（面積 ~6.25%）＋ダイヤモンドのマスク付き調整を含む調整レイヤー構成で、初期値非交差・40 回一意・下層再計算 0 回（`misses <= 2`）・色管理時無警告を単体テストで常時検証する。
  - リリース実測（Apple M4 Max・`MallocSpaceEfficient=1`・3 スレッド静穏回 3 回の幅、`load = 4.24〜7.43 < 8.0`、4・16 スレッド比較付き）により、24MP 段 2 プレビューの 10 層最上段（p95 2.24〜2.81 ms）・Display P3 10 層最上段（2.20〜3.32 ms）・20 層最上段（2.43〜2.58 ms）の 3 件を NFR-11（25 ms）判定対象、中段編集（10.72〜12.61 ms）を参考記録とし、等倍保存増分（311.3〜335.8・579.1〜612.9・597.0〜648.5 ms）に安全余裕約 1.47〜1.54 倍を持たせた **NFR-28（500 / 900 / 1,000 ms）** を利用者承認で確定して `testing::bench::TARGETS`・`docs/requirements.md`・`docs/architecture.md §13` に凍結した。NFR-16 決定性照合（5 ケース × 3 回＝15/15、1/3/16 スレッド）も全件一致を確認した。
- **24MP 色管理＋固定素材 `mem_smoke` 最終確認（`kura-devtools/src/mem_smoke.rs`）**：
  - `photo_24mp_multilayer_color_fixed_stays_within_the_estimate`（24MP Adobe RGB 主入力＋sRGB `InputRole::Fixed` 2 枚＋`WorkingColorSpace::DisplayP3`＋10 層＋`color.convert(srgb)`：読む 132.4 MiB［見積 297.5］・通し 285.8 MiB［見積 904.1］・狭予算 128 MiB `Limit` 拒否）および `photo_24mp_multilayer_editor_reserved_check` への Display P3＋固定素材 2 枚追加（8 GB / 16 GB Mac でキャッシュ 226.7 MiB・ピン 88.1 MiB・追い出し 0・ドラッグ 2.17〜2.50 ms）を実測通過し、`default_reserved = min(1 GiB, 予算 / 2)` 維持を最終確認した。
- **構造化ファズ `m20_args`・多入力 `fuzz_document` 拡張・リリース長時間ファズ（`testing/m20_args.rs`・`testing/{mod,region,snapshot}.rs`・`tests/fuzz_smoke.rs`・`fuzz/`）**：
  - M20 全 3 操作（`image.blank`・`layer.blend`・`color.convert`）の構造化ファズ `m20_args`（凍結範囲外拒否・決定性・`render_cached`・`apply == apply_region`・`plan_level(1)/(2)`・0 入力 `enabled = false` 拒否）を新設し、`fuzz_document`・`check_region_and_delta_multi`・`check_snapshot` を 0〜N 入力（`InputRole::Fixed`・`workingColorSpace`）対応へ拡張、`document`・`doc_parts`・`recipe`・`icc` にスキーマ 4・枝分かれ・固定素材・ICC 各種の種を追加した。
  - リリース長時間ファズ 5 対象 × 30 秒（`m20_args` 54,297・`document` 2,388,373・`doc_parts` 5,549,704・`recipe` 2,698,966・`icc` 11,849,788＝計 22,541,128 回）で異常・panic 0 件を確認し、段 7 の軽微整理（`revert_reuse` での `Out::reused` 先行化）も反映した。

## 21. 選択範囲とマスク（M21 の計画）

M21（選択範囲とマスク）で作るものの仕様（2026-12-20 の計画。ADR-249・ADR-262。画面は `docs/design.md` §3.1・§4・§6、承認モックは `docs/design/mockups/ImageSelection.html`）。段ごとに実装し、段の中で決めること（§21.8）と実測をこの節（§21.9）に書き足す。今ある規則（§20.5 の単一ノード単位の背骨 3 手、`doc::compose_at` の線形途中挿入制限、`Recipe::from_doc` の単純付け替え、`NodeSummary` の入力ポート省略）は、それぞれを改める段までは今のものが正で、改め方をここに書く。計画と各段は M19・M20 と同じく「受け入れテストを先に失敗する形で書く → 実装 → `/verify` → 独立した見直し → 直し → コミット」で進める。

- **ねらい**：M20 で整備した枝分かれ DAG・疎なゼロタイル・背骨ピン保持の上に、値としてのマスク（`Gray8` / `Gray16`）を作る・組み合わせる・整える・当てる操作群（`mask.*`）と、画面の状態としての「選択範囲」（動く点線・覆い表示・7 種の選択道具・選択範囲への手）を載せ、各調整・効果操作にマスクを知らせずに（ADR-249 (2)）24MP で NFR-11（≤ 25 ms）と E4（マスク付きレシピの一括一致）を達成する。
- **対象外（M21）**：レイヤーパネル・通常以外の合成モード・クリッピング・PSD レイヤー書き出し（M22）／柔らかい筆（硬さ・間隔・流量・手ぶれ補正・下の画素を読む筆は M23。M21 の「筆で選ぶ」は既存ハード筆＋`mask.refine` の境界ぼかしで組む）／選択範囲の自由変形（M24）／被写体・人物選択（Vision）やクリック選択（SAM 2.1）などの機械学習選択（M26 段 2 以降）／フレームの列（アニメ）に対する選択範囲とマスク操作（全 `mask.*` は `Lift::None` で 1 枚の画像だけ）。
- **後の候補**：レイヤーマスクへの接続（M22）、柔らかい筆でのマスク加筆（M23）、選択範囲の自由変形（M24）、機械学習マスクを固定素材として読み込む口（M26）。

### 21.1 マスクの値・深さ・`Reach::Empty` の指紋と `plan_level` 最適化（段 1）

- **マスクの値と画素形式**：
  - 既存の `Value::Image`（`PixelFormat::Gray8` または `PixelFormat::Gray16`）をそのままマスクの値とし、新しい `Value` 種別は増やさない（ADR-249 (2)）。
  - 範囲外の `0` タイルはすべて `Tile::Zero`（M20 段 1）として保持し、24MP でも小さな選択範囲のヒープ消費と合成コストを非ゼロタイル数に比例させる。
  - 生成操作（`mask.shape`・`mask.wand`・`mask.color_range`）の出力形式は任意引数 `format: "gray8" | "gray16"`（既定 `"gray8"`・`advanced`）で明示凍結する。既定は省メモリな `Gray8`（24MP で最大 24 MiB、疎領域はさらに小）、高精度グラデーション境界が必要な場合は `Gray16` も直接生成できる。
  - `mask.paint`・`mask.combine`・`mask.refine`・`mask.fill`・`mask.erase` はすべて `Gray8`・`Gray16` 両対応とする。`mask.combine` は 2 入力の片方が `Gray16` なら `Gray16` へ昇格する（8→16 ビットは §5.2 の `× 257`）。
  - 全 8 操作とも `Lift::None`（1 枚の画像のみ対象）、生成・加工のうち 5 操作（`mask.shape`・`mask.wand`・`mask.color_range`・`mask.combine`・`mask.refine`）は `MetaAccess::Write`（メタデータなしの純マスク画像）、`mask.paint` は `apply_appended` 共有（`render/incremental.rs`・`.claude/rules/engine.md`）のため `MetaAccess::Map`（`SpaceMap::Identity`・`TimeMap::Identity`）、適用 2 操作（`mask.fill`・`mask.erase`）も `MetaAccess::Map`（`base` のメタデータと `SpaceMap::Identity`・`TimeMap::Identity` を引き継ぐ）。
- **`Reach::Empty` の指紋分離と `plan_level` 閉包（段 1）**：
  - `mask.shape` のような「入力ポート 0 の確定寸法（`Shape`）だけを参照し、画素値・メタデータに一切依らない（`reach_for(0) == Reach::Empty` かつポート 0 は `MetaAccess::Write`）」操作を背骨へ繋いだとき、上流の調整スライダーを動かすたびにマスクや `mask.refine` が再計算されないよう、実行器に次の 3 規則を導入する：
    1. **`Dim::Exact` 確定寸法でのみ `Reach::Empty`**：`mask.shape::reach_for(p, inputs, 0)` は、`inputs[0]` が `Dim::Exact` 確定寸法の画像のときのみ `Reach::Empty` を返し、`Dim::AtMost` を含むとき（`image.trim_alpha` 等の下流で実行時寸法が変わりうるとき）は `Reach::Global` を返す（`delta.rs`・`cache.rs`・`preview.rs`・`area.rs` の 4 箇所すべてで健全性を保つため）。
    2. **指紋の `Shape` 分離（`render/cache.rs`・`render/area.rs`）**：`Engine::fingerprints` で **`node.enabled == true` かつ `!node.lifted` かつ `n.op.reach_for(params, in_shapes, k) == Reach::Empty` かつ `in_shapes[k]` が `Dim::Exact` 確定形（かつ `k == 0` は `MetaAccess::Write`）** のときに限り、そのポートの画素指紋を混ぜず、`Shape`（幅・高さ・形式）のみから導出する専用の `Fingerprint::of_shape(shape)`（`Hasher::new("kura-fp-shape-v1")`）をノード指紋へ混ぜる（`!node.enabled` パススルー時は従来どおり `ins[0]` の画素指紋をそのまま通す）。同じ条件で `render/area.rs` も部分描画時に当該ポートを完全・正確扱いとする（実行後 `holes_read` 検査は維持）。これにより、`base` の寸法が変われば確実に再計算され、上流の画素だけが変わったときは `mask.shape`・`mask.refine`・`layer.blend(opacity = 0)` が 100% キャッシュヒットする（`verify_hits: true` で健全性を検証する）。
    3. **`plan_level` の `full_set` 閉包とパス 2 ダミーキャリア（`render/preview.rs`）**：パス 1 の `full_set` 上向き閉包では、上記と同じ `Dim::Exact` の形参照のみ `Reach::Empty` 辺を上流へ辿らない。これにより、新規筆マスク（`mask.shape(kind = "empty", ref = base) → mask.paint`）のように下流に `Preview::FullOnly` の `mask.paint` が付いても、`mask.shape` 自体は `full_set` に入るが `base`（背骨画像）は `full_set` へ引きずり込まれず段 2 プレビューを維持する。さらにパス 2 で、`n ∈ full_set` の当該 `Reach::Empty` ポート `k` が `src ∉ full_set`（縮小側ノード）を指すときは、`SeamBuilder` の予約 ID 帯に 0 入力の `image.blank(W_full, H_full, src_fmt, color)`（アルファ付きは `[0, 0, 0, 0]`・不透明形式は `[0, 0, 0, 255]`。いずれも全タイル `Tile::Zero`・ヒープ 0 B で、同一 `(W_full, H_full, src_fmt)` は共有する。`Indexed8` は常に `full_set` に入るため `src ∉ full_set` は必ず `image.blank` 対応 8 形式）を合成して `n.inputs[k]` を差し替え、縮小済み `base` が等倍 `mask.shape` へ渡って `check_node_shape` で落ちるのを防ぐ。また差し替えで出力 0 から未到達になった段ノード・継ぎ目はパス 2 末尾で剪定する。

### 21.2 マスクノード前半：図形・パス・筆・組み合わせ・整え（段 1）

1. **`mask.shape` v1**（`ops/mask/shape.rs`：空・矩形・楕円・パスから `Gray8` / `Gray16` マスクを生成）
   - **入力**：1 入力 `ref: Image`（寸法の基準のみ参照。`Dim::Exact` 確定寸法の画像は `Reach::Empty`、`Dim::AtMost` を含むときは `Reach::Global`、`REGION = true`、`Preview::Scaled`、`Numeric::Exact`）。
   - **引数**（`deny_unknown_fields`、既定値あり）：
     - `kind`：`ParamKind::Enum(&["empty", "rect", "ellipse", "path"])`、既定 `"rect"`（`Origin::Free`）。`"empty"` は全面 `0`（全タイル `Tile::Zero`、ヒープ 0 B、`Op::output_bytes == 0`。サイズ追従する新規筆マスクの起点）。
     - `rect`（`when("kind", ["rect", "ellipse"])`）：新 `ParamKind::FixedRect`（`Origin::Source`、`Unit::None`）。単位 **`1/256 px`** の固定小数点整数 `{ x: i64, y: i64, w: u64, h: u64 }`（`x, y ∈ [-2^31·256, 2^31·256]`、`w, h ∈ [0, 2^31·256]`、範囲外は読み込みで断る。既定 `{ x: 0, y: 0, w: 0, h: 0 }`。有効値域 $\pm 2^{39}$ は JS 安全整数 $\pm(2^{53}-1)$ 内に完全に収まるため、`specta` TS バインディングでも `number` でロスレスに往復する）。幅または高さが `0` のときは空マスク（全タイル `Tile::Zero`）。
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
       - **パス（`1/256 px` 整数座標・`i128` 交点）**：各閉サブパスの辺 $(p_i \to p_{i+1})$（末尾は始点へ閉じる）について水平辺（$y_i == y_{i+1}$）を飛ばし、端点を $y_0 < y_1$ に正規化（元の向きが下向きなら巻数 $+1$、上向きなら $-1$）する。半開区間 $[y_0, y_1)$ に走査線 $y_s$ を含む辺との交点 X 座標を、既存 `crate::geom::div_round_half_even` の **`i128`** 版で
         $x_{\text{int}} = x_0 + \operatorname{div\_round\_half\_even}\!\left(\text{i128}(x_1 - x_0) \cdot \text{i128}(y_s - y_0),\; \text{i128}(y_1 - y_0)\right)$
         として求める（最大 $2^{80}$ の積でもオーバーフローせず負数でも左右対称）。交点を X 昇順にソートして `evenodd`（奇偶切替）または `nonzero`（巻数 $\ne 0$）の内側水平区間 $[x_l, x_r)$ を得る。`antialias == true` では各サブ走査線の $[x_l, x_r)$ と画素列 $[256x, 256(x+1))$ の重なり長 $c_s \in [0, 256]$ を 8 本合計した $C = \sum_{s=0}^{7} c_s \in [0, 2048]$ から $\operatorname{round\_div}(C \cdot M,\; 2048)$ とする。`antialias == false` では中心走査線 $y_c$ の内側区間 $[x_l, x_r)$ に画素中心 $256x + 128$ が含まれるか（$x_l \le 256x + 128 < x_r$）で $M$ / $0$ を決める。
   - **プレビュー段（`Preview::Scaled`）**：`rect` の各成分・`path` の各頂点座標を `div_round_half_even(v, 2^level)` で縮小する（元の幅／高さが非ゼロで縮小後 0 になった場合も安全に空マスクとして推論通過する）。

2. **`mask.paint` v1**（`ops/mask/paint.rs`：筆でマスクに足し引きする）
   - **入力**：1 入力 `mask: Image`（推論で `Gray8`・`Gray16` のみ許可。`Reach::Same`、`REGION = false`［`paint.actions` と同じ CoW タイル更新＋`apply_appended`］、`Preview::FullOnly`、`Numeric::Exact`）。
   - **起点規則**：新規の「筆で選ぶ」マスクは常に **`mask.shape(kind = "empty", ref = base) → mask.paint`** の 2 ノードで構成する（背骨画像を `mask.paint` へ直接繋がないため、§21.1 の `Reach::Empty` 閉包により背骨が `full_set` に落ちない）。既存マスクへの加筆は既存マスク出力をそのまま `mask.paint` へ繋ぐ。
   - **引数**（`deny_unknown_fields`）：
     - `actions`：新 `ParamKind::MaskStrokes`（`ParamSchema::append_field()` が `ParamKind::Strokes | ParamKind::MaskStrokes` のどちらも追記配列として扱う、`Origin::Source`）。`ActionList` と同じ 64 要素チャンク共有構造で追記 O(足した分 ＋ チャンク数)・`AppendItems`・`parse_appended`・`infer_appended`・`apply_appended`・`param_change`・`effect`・`MAX_PAINT_WORK`・`work_bytes` をすべて共有する。
     - 各動作要素 `MaskPaintAction`：`{ mode: "add" | "subtract", value: u8 (既定 255), brush: Brush { shape: Square | Circle, size: 1..=255 }, points: PointList }`。
     - **凍結適用規則**：`paint::stroke`（ブレゼンハム線＋筆スタンプ和集合、1 ストローク内は重複加算せず 1 回だけ適用）をそのまま共有し、各対象画素に対し `add` は `min(M, dst + v)`、`subtract` は `dst.saturating_sub(v)`（`Gray16` は `v = value * 257`）を適用する。書き込み後に全バイト `0` となったタイルは自動で `Tile::Zero` へ再圧縮する。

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
     - `morph != 0` と `feather > 0.0` を両方指定した場合は、段間の中間 `Raster`（`morph` 出力）を介して `feather` を当て、`Reach::Neighborhood { rx, ry }` の厳密半径を $rx = ry = |\text{morph}| + \text{blur\_reach}(\text{feather})$ とする（`morph` のみなら $|\text{morph}|$、`feather` のみなら $\text{blur\_reach}(\text{feather})$、両方 0 なら `Reach::Same`）。`apply_region` で両方非ゼロのときは、`blur_core` が `PassError::Hole` を起こさず、かつ外周ハロータイルで `Reach` 外の入力穴を踏まないよう、中間 `morph` ラスタを「要求 `pick` を `blur_reach(feather)` 広げた支持矩形（`blur_support`）と重なる部分矩形のみ」で計算してから `blur_core` へ渡す。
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
       - **`contiguous == false`**：`Preview::Scaled` とする。`preview_params` で `scale_point(at, level)` を段の入力範囲 `[0, lw - 1] × [0, lh - 1]` へクランプするのは **等倍の `at` が `[0, full_w) × [0, full_h)` の内側にあるときのみ** とし、等倍で画像外だったときは画像外座標のまま保って空マスクを維持する。
     - **`Downscale` のゼロタイル短絡（段 2）**：`render::preview::downscale`（`imaging::resample` の `Filter::Box`）で入力が `Gray8`/`Gray16` のとき、出力タイルに対応する入力タイルすべてが `Tile::Zero` なら計算を飛ばして `Tile::Zero` を返す短絡を追加し、`mask.wand` 後の縮小コストを最小化する。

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

### 21.4 セッションの背骨単位（`BackboneUnit`）・レシピ・一括の DAG マスク対応（段 3）

- **背骨単位 `BackboneUnit` による `AddNode`・`RemoveNode`・`MoveNode`・`doc::compose_at` の一般化**：
  - M20 §20.5 では背骨上の単一ノードだけを線形 3 手の対象としていたが、M21 でマスク付き調整ダイヤモンド `layer.blend(prev, op(prev), mask_branch(prev))` や `mask.fill(prev, mask_branch(prev))`・`mask.erase(prev, mask_branch(prev))` を背骨上で自在に追加・削除・並べ替えできるよう、段 3 で **背骨単位（`BackboneUnit`）** の規則へ拡張する：
    - **単位の形**：背骨（出力 0 から各ノードの入力 0 をたどる主鎖）上の代表ノード `R`（直前の背骨ポートを `prev` とする）について、`R` が通常ノードなら `{R}` 単独、`R` が `layer.blend`・`mask.fill`・`mask.erase` かつ `R` の入力 `1..` から上流へたどる部分木のうち `prev` 以前（`prev` 自身を含む）と他単位から共有されるノードを除いた**プライベート枝ノード集合**がすべて `prev` のみを背骨入口として参照している場合、その `{R} ∪ プライベート枝` を 1 つの `BackboneUnit` として扱う。
    - **`AddNode` / `RemoveNode` / `MoveNode`**：
      - 単位境界への挿入（`AddNode`）・単位代表の削除（`RemoveNode`：プライベート枝も一括回収し、後続単位の `prev` 参照ポート群をまとめて直前背骨ポートへ張り替え）・単位の並べ替え（`MoveNode`：移動単位および元の後続単位・新位置の後続単位それぞれの `prev` 参照ポート群を一括張り替えして DFS 順へ整列）を 1 Undo 手で行う。
      - 単位に収まらない非標準の共有分岐点（例：複数レイヤーで共有されている中間ノード）に対する `RemoveNode`・`MoveNode` は、従来どおり `IssueCode::BadGraph` で無汚染拒否する（E67 の分岐点保護は非 `BackboneUnit` 共有枝での検証へ揃える）。
    - **`doc::compose_at` の途中挿入一般化**：`at < base.nodes.len()`（プリセット適用 `Step::ApplyPreset`）でも、`base` の背骨単位列の `at` 番目の境界へレシピを挿入し、後続単位の `prev` 参照ポート群をレシピ出力へ張り替えられるようにする。
- **レシピ保存（`Recipe::from_doc`）と結び付け（`recipe/bind.rs`）**：
  - `Recipe::from_doc` で `keep` に含まれないノードを外したあと、出力 0 から到達不可能な孤立ノードを自動的に剪定する（0 入力ノードであっても出力から未到達なら `BadGraph` にせず安全に除外する）。
  - `recipe/bind.rs` の結び付け走査で `base.nodes.len() + index` ではなくシフト後の `NodeId` 位置引きを使うことで、DFS 再整列後の DAG 文書でも結び付けが正しく解決するようにする。
  - `kura-core` 一括加工（`batch.rs`・`precheck.rs`・`recipes.rs`）で、マスク付き調整・`mask.fill`・`mask.erase`・異サイズ画像に対する `mask.color_range` レシピの一括適用がエディタ保存と完全ビット一致（E4）し、事前チェックの形式拡張・`Loss::Alpha`・メモリ見積もりが実結果と一致することを **B19・C7** で検証する。

### 21.5 画面状態の選択範囲 `SelectionState`・`kura://` 配信・適用コマンド（段 4）

- **セッション外の `SelectionState`（`kura-core/src/edit/editor/selection.rs`）**：
  - ADR-249 (8) に従い、選択範囲は `EditSession`（文書の履歴・`dirty`・下書き・保存対象）から完全に分離した画面状態 `SelectionState` として `editor::State` 内に持つ（比較表示 `compare_view` と同じ独立設計）。
  - 中身は、そのまま `mask.*` サブグラフへ 1:1 展開できる式木 **`SelectionExpr`**（`Shape`・`Wand`・`ColorRange`・`Paint`・`Combine { mode, a, b }`・`Refine { base, morph, feather, invert }`）と、選択専用の軽量履歴（最大 32 手）、および直近の評価結果（世代 `gen: u64`・評価した出力 `rev`・評価した段 `level`・等倍出力寸法 `(w, h)`・`Gray8` マスクの `PartialValue`・等倍外接矩形 `bounds: Option<IRect>`・非空タイル座標一覧 `tiles: Vec<[u32; 2]>`・全画素空か `empty: bool`）。
  - **座標系と出力寸法変化**：`SelectionExpr` は常に**現在の出力 0 の等倍座標系**で持つ。編集操作や Undo/Redo によって出力 0 の寸法が変わったとき（`crop`・`resize`・`rotate`・`pad` 等）は `SelectionState` を自動クリアし、フロントへ同期する。色系選択（`Wand`・`ColorRange`）の基準画素は現在の出力 0 の評価結果から読む。
- **マスクタイルの `kura://` 不変配信**：
  - `kura-core/src/serve.rs`・`src-tauri/src/protocol.rs`・`editor/selection.rs` に **`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`** を新設する（`Cache-Control: immutable`、`application/octet-stream`、1 タイル最大 `256 × 256 × 1 = 64 KiB` の生 `Gray8` バイト列）。
  - `Tile::Zero` の空タイルは `tiles` 一覧に含めないため、フロントは非空タイルだけを取得する。1 回のタイル取得からフロントは「動く点線（`v >= 128` の 4 近傍境界）」と「保護領域の半透明赤／暗幕オーバーレイ（`255 - v` の強度）」の両方を 0 追加通信で描画する。
- **選択範囲への手（すべて `Edit::InsertSubgraph` 1 手＝1 Undo 手）**：
  - **マスク付き調整・効果を当てる**：対象操作は「必須入力 1 つ（`Image` 受理）かつ `SpaceMap::Identity`・`TimeMap::Identity`・`Lift` 問わず 1 枚画像で寸法を変えない調整／効果操作」に限定する（`image.crop`/`resize`/`rotate` 等の幾何操作は選択範囲マスク調整の対象外）。`SelectionExpr` を展開したマスク鎖の末尾に常に恒等または設定済みの **`mask.refine` を 1 個配置**（後から 1 手 `SetParam` だけでぼかし・広げる／狭める・反転を整えられる構造）し、`op(base)` と `layer.blend(base, op, mask_refine)` を `InsertSubgraph` 1 手で挿入する。
  - **選択範囲を塗る**：`SelectionExpr` 展開（末尾 `mask.refine`）＋ `mask.fill(base, mask_refine)` を `InsertSubgraph` 1 手で挿入する。
  - **選択範囲を消す**：`SelectionExpr` 展開（末尾 `mask.refine`）＋ `mask.erase(base, mask_refine)` を `InsertSubgraph` 1 手で挿入する。
  - **選択範囲で切り抜く**：
    - `SelectionExpr` が「単一矩形（整数座標・`morph == 0`・`feather == 0`・`invert == false`）」なら、外接矩形 `bounds` で通常の **`image.crop(rect: bounds)`** 1 ノードだけを積む（元の不透明形式を維持する）。
    - 非矩形・ぼかしあり・反転ありのときは、`SelectionExpr` 展開（末尾の `mask.refine` で `invert` を反転）→ `mask.erase(base, mask_inv)` → `image.crop(rect: bounds)` を `InsertSubgraph` 1 手で挿入する（`bounds` が空のときは何もしない）。
  - **適用後の選択範囲と統合 `⌘Z`**：
    - 上記いずれかの適用操作が成功したら画面の選択範囲を自動解除する。
    - 選択操作と文書操作はフロント／エディタの**統合 `⌘Z` タイムライン**（`appMenu.ts` の「取り消す」／「やり直す」と完全連動）で管理し、① 選択を足し引きしている途中の `⌘Z` は直前の選択 1 歩を戻し、② 選択を操作へ適用した直後の `⌘Z` は **1 回で文書ノードの取り消しと同時に適用直前の選択範囲を復元** し、③ 選択範囲を残したまま右パネルで既存操作の引数を変えた直後の `⌘Z` はタイムライン末尾の文書編集を先に 1 手戻して選択範囲はそのまま維持する（選択解除直後の `⌘Z` も選択を再復元し、選択履歴が空になったら通常の文書 Undo へそのまま繋がる）。
- **`NodeSummary.inputs` とダイヤモンド内ノードの既存ツール透過**：
  - `NodeSummary`（`kura-core/src/edit/editor/view.rs`・`src-tauri/src/dto.rs`・`src/ipc/bindings.ts`）に `inputs: Vec<PortRef>` を追加し、フロントが背骨単位（マスク付き調整・マスク塗り・マスク消し）を構造的に認識できるようにする。
  - `image_tools.rs`（`build_node_infos`・`compute_compare_mapping`・`white_balance_pick_step`・`histogram`）と `Step::AutoAdjust` が、マスク付き調整ダイヤモンド内の `op_node`（`layer.blend` の入力 1 かつ `op_node.inputs[0] == blend.inputs[0]`）を背骨 `blend` と同一座標空間として透過的に扱うようにする。これによりマスク付きレベル補正の［自動］・マスク付きホワイトバランスの［グレー点スポイト］・［操作の前と比較］・形式拡張バッジがすべてそのまま動作する。

### 21.6 画面（道具レール・選択道具・動く点線・右パネル。段 5〜段 6）

画面レイアウト・操作・ショートカット・アクセシビリティの正本は `docs/design.md` §3.1・§4・§6 および承認モック `docs/design/mockups/ImageSelection.html` とする（ADR-262）。

- **段 5（キャンバス側）**：左端の縦ガラスツールレール（案 1C：幅 `44px`・角丸 `--radius-2xl`［22px］・余白 `--space-1`［4px］・9 枠・組ボタンの右下小三角と再クリック／長押し `320ms`／右クリック／キーボード展開）、選択道具 7 種（矩形・楕円・投げ縄・多角形・自動選択・色域・筆で選ぶ）と `⇧`/`⌥` 組み合わせ修飾、下部ガラスカプセル 2 段構成（案 2A：選択中のみアクション帯を上段に出す）、専用オーバーレイ `<canvas>` による白黒 2 重破線（縮小〜等倍はタイル境界パターン、高ズーム時は 1 CSS px ピクセル辺線分、`prefers-reduced-motion` で静止）と保護側半透明赤／暗幕の覆い表示（`Q`、筆系選択・マスク筆編集時は自動 ON）、統合 `⌘Z`・`Esc` 連鎖・`⌫` 5 段階優先順位。
- **段 6（右パネル側）**：案 A インライン・アコーディオンの背骨単位集約（案 3A：マスク付き調整を 1 行＋`24×18px` マスクサムネイルで表示し、展開内に `［調整｜マスク］` 2 タブを置き、`調整` タブ下端にも不透明度 1 行［`layer.blend.opacity`］を添え、`マスク` タブ側でも不透明度・`mask.refine` 3 欄・`［選択範囲に戻す］`・`［筆で直す］`・`［マスクを外す］` を操作できる）、`mask.fill` / `mask.erase` 行のインライン編集、`［＋ 操作を追加］` の選択範囲自動連携、レシピ保存シートでの背骨単位グループ選択。

### 21.7 受け入れテスト・性能目標・ファズ（段 7）

- **受け入れテスト**：
  - **E69（段 1）**：`mask.shape`・`mask.paint`・`mask.combine`・`mask.refine` のゴールデン・適合・`FixedPointList` 往復・新 `ParamKind` E53・8×8 スキャンライン素朴参照一致・正 8 角形 4 パス VHGW の全半径（$r = 1..=100$、穴なし・`Reach::Neighborhood` 厳密一致・タイル分割一致）・`Reach::Empty` 指紋分離キャッシュヒット 100% ＆ `plan_level` 背骨 `full_set` 非汚染・`mask.paint` `apply_appended` E21・疎ゼロタイル・`work_bytes` と `mem_smoke`。
  - **E70（段 2）**：`mask.wand`（E22 連結一致・`Indexed8` 許容差 0・`contiguous` の `FullOnly`/`Scaled` 分岐・`Downscale` ゼロタイル短絡）・`mask.color_range`（全引数 `Origin::Free`・16bit スケール・滑らかさ単調性）・`mask.fill`・`mask.erase`（全 9 形式・不透明自動昇格・`a_out == 0` ゼロタイル化）のゴールデン・適合・マスク付き調整ダイヤモンド E18/E31/E32/E4 結合。
  - **E71（段 3）**：`BackboneUnit` の `AddNode`/`RemoveNode`/`MoveNode`・`doc::compose_at` 途中挿入・非単位共有分岐点拒否・E33 参照モデル拡張・`Recipe::from_doc` 未到達剪定・`recipe/bind.rs` DAG 結び付け、および `kura-core` の **B19**（マスク付き調整・異サイズ `color_range`・`fill`/`erase` レシピの一括適用 E4 バイト一致）・**C7**（事前チェック形式拡張・`Loss::Alpha`・見積もり一致）。
- **性能・メモリ確認（段 7、`kura-devtools bench edit`・`mem_smoke`）**：
  - 24MP（6000×4000）・Apple M4 Max・リリース・`MallocSpaceEfficient=1`・3 スレッド静穏回（`load < 8.0`）で、① 選択の手（矩形・楕円・投げ縄・自動選択・色域・筆・整え）と ② マスク付き調整の引数ドラッグ 1 手・マスク整えドラッグ 1 手が **NFR-11（p95 ≤ 25 ms）** を満たすこと、NFR-16（1/3/16 スレッド一致）、NFR-17（24MP `mask.refine`・`mask.wand`・マスク付き調整の `mem_smoke`）を確認する。
- **ファズ（段 7）**：M21 全 8 操作の構造化ファズ **`m21_args`**（`FixedRect`・`FixedPath`・`FixedPointList`・`MaskStrokes`・範囲外拒否・決定性・`apply == apply_region`・`plan_level`）を新設し、`document`・`doc_parts`・`recipe` へマスク DAG の種を追加してリリース長時間ファズを実行する。

### 21.8 段の中で測って・確かめて決めること

- **`mask.wand(contiguous = true)` の 24MP 実測（段 2・段 7）**：段 7 で 24MP 実測を行い、1 ビット不変の高速化（`paint/fill.rs` の形式別 `Matcher`・タイル遅延一致 `LazyMatch`・48 KiB チャンク化 `SpanStack`、および `imaging/resample.rs` の非負重み `Gray8` 専用ゼロタイル行／列スキップ＋単調 `y_cursor`）により 3 スレッド静穏回で p50 3.31〜4.02・p95 **7.89〜9.82 ms**（最適化前 p95 30.86 ms から 3 倍超高速化）となった。操作中のみの段近似は不要とし、`Preview::FullOnly` の厳密等倍連結をそのまま維持する（ADR-263）。
- **NFR-11 判定ケースと保存増分の登録（段 7）**：24MP 選択の手 8 件・マスク付き調整ダイヤモンド 3 件の全 11 件を `kura-devtools bench edit`（`bench_edit::masks`、`--group masks`）の NFR-11 判定対象（`testing::bench::target(11, "preview")`）および NFR-16（12 ケース）へ登録し、マスク付き調整＋`mask.fill` の 24MP 等倍保存増分を参考記録として `docs/requirements.md`・`docs/architecture.md §13` へ記録した（ADR-263）。

### 21.9 各段で作ったもの（実装に応じて追記）

- **段 1（2026-12-20）**：
  - **`Reach::Empty` 最適化**（`render/cache.rs`・`render/preview.rs`・`render/area.rs`・`render/mod.rs`）：`Fingerprint::of_shape`（`kura-fp-shape-v1`）と共通判定 `is_shape_only_empty_port`（`node.enabled && !node.lifted && Dim::Exact && (port > 0 || MetaAccess::Write) && reach_for(port) == Reach::Empty`）を導入し、上流画素変化での `mask.shape`・`mask.refine`・`layer.blend(opacity = 0)` の 100% キャッシュヒットと部分描画 `Origin::Exact` キャッシュ登録を実現した（`draw_miss` で `cache.insert` 前に `!ins.iter().any(Value::holes_read)` を検証し、万一の穴タイル読み出しによるキャッシュ汚染も防ぐ）。`plan_level` ではパス 1 で同辺の `full_set` 上向き伝播を止め、パス 2 で `SeamBuilder::ensure_blank_carrier` により共有 0 入力 `image.blank` ダミーキャリア（`Tile::Zero`・ヒープ 0 B）へ差し替え、差し替えで孤立した段ノード・継ぎ目を剪定する仕組みを実装した。
  - **新規引数型とフロント同期**（`geom.rs`・`paint/{points,list,mod}.rs`・`op.rs`・`value/raster.rs`・`src/ipc/bindings.ts`・`src/features/editor/opsCatalog.ts`・`src/i18n/ja.ts`）：`FixedRect`・`FixedPointList`（zigzag LEB128 ＋ base64url 正規形、上限 1,024 サブパス・262,144 頂点・`±2^31·256`、`unbase64` 前の最大文字数ガード）・`ChunkedList<T>` 汎用化・`ParamKind::{FixedRect, FixedPath, MaskStrokes}`・`Raster::share_tile`（二次入力からの `TileChoice::ShareTile` O(1) ゼロコピー共有）を追加し、`opsCatalog.ts` で `mask.*` を現行線形 `addableOps` から除外して型・テストを同期した。
  - **マスク操作前半 4 種とゴールデン**（`ops/mask/{mod,shape,paint,combine,refine}.rs`、`goldens/mask.{shape,paint,combine,refine}/v1.jsonl`）：
    - `mask.shape` v1（`empty`/`rect`/`ellipse`/`path`、256 ビット乗除 `1/512 px` 楕円 AA、`i128` `div_round_half_even` パス交点、非 AA 画素中心点包含、`Dim::Exact` のみ `Reach::Empty`、`path` の `Op::work_bytes` 申告・`u32` 辺添字化・`try_reserve_exact`・空交差タイル先行確保回避）
    - `mask.paint` v1（`Gray8`/`Gray16` 専用、`MetaAccess::Map`、`paint::stroke`・`AppendItems`・`apply_appended` 共有、8 タイル超並列での `Tiles` 絞り込みによる減算ゼロタイル非実体化＋`Tile::Zero` 再圧縮）
    - `mask.combine` v1（`add`/`subtract`/`intersect`、8+16→`Gray16` 昇格、`Tile::Zero`・`Share`/`ShareTile` 短絡）
    - `mask.refine` v1（正 8 角形 4 パス単一入力窓クランプ VHGW `morph` → `blur_core` `BlurSpace::Encoded` `feather`［`apply_region` 併用時は外周ハロータイルで全面早期終了・包含重複排除のうえ `blur_support` 重なり部分矩形のみで計算し `Reach` 外穴読み 0］→ `invert`）
  - **受け入れ検証・24MP メモリ実測**（`tests/m21_stage1.rs`・`crates/kura-devtools/src/mem_smoke.rs`）：E69 全 12 テスト（楕円・パス・正 8 角形モルフォロジーの素朴参照一致、4 タイル幅ハロー穴・大 `feather` 重複排除回帰、`BlurSpace::Encoded` 線形検証、`Reach::Empty` 100% キャッシュヒット・偽 `Reach::Empty` 非汚染回帰・`plan_level` 背骨段 2 維持・`trim_alpha` `Dim::AtMost` 追従、`mask.shape(path)` `work_bytes` 狭予算拒否、`mask.paint` `apply_appended` E21、疎ゼロタイル）、E53 新 `ParamKind` 適合、新規ゴールデン 4 種すべて通過。24MP `mem_smoke`（`jpeg-24mp-mask-refine-jpeg`、Apple M4 Max・リリース・3 スレッド）は読む `137.9 MiB`（見積 274.7）・通し `153.3 MiB`（見積 709.5）で予算内を確認した。
- **段 2（2026-12-20）**：
  - **マスク操作後半 4 種とゴールデン**（`ops/mask/{wand,color_range,fill,erase}.rs`、`goldens/mask.{wand,color_range,fill,erase}/v1.jsonl`［計 16 行、すべて `*`］）：
    - `mask.wand` v1：`paint::fill::fill_mask`・`fill_work`（`Op::work_bytes` 申告）を共有し、全 9 形式・`Indexed8` `tolerance == 0` 強制（非ゼロは `IssueCode::BadParams`）・画像外起点 `Tile::Zero`・`contiguous` の `Preview::FullOnly`/`Scaled` 分岐（`preview_params` で等倍画像内のみクランプし画像外座標は段でも画像外を維持）を実装した。
    - `mask.color_range` v1：全引数 `Origin::Free`（`color` は既存 `ParamKind::Color { alpha: false }` 契約どおり 3 要素 RGB8 `[0, 128, 255]`）、透明画素除外・16bit `× 257`・整数ユークリッド距離＋線形フェザー・`Tile::Zero` 短絡を実装した。
    - `mask.fill` v1：`layer.blend` の `blend_normal`・`opacity_u16`・`copy_base_tile` を共有し、`"over"` の `layer.blend` 完全一致、`"replace"` の乗算済み重み補間（透明下地黒フリンジゼロ）、恒等時形式維持・形式昇格規則、マスク外／`Tile::Zero` マスクの `TileChoice::Share` ゼロコピー共有、不透明黒 `Tile::Zero` の非誤短絡、ポート別 `reach_for`/`effect`/`param_change`（形式変化時 `Area::All`）を実装した。
    - `mask.erase` v1：不透明形式の自動アルファ昇格・恒等時形式維持・新規完全消去 `[0, 0, 0, 0]` ゼロタイル再圧縮・既存透明 RGB 保持・ポート別 `reach_for`/`effect`/`param_change` を実装した。
  - **`Downscale` / `resize_smooth` のゼロタイル短絡**（`imaging/resample.rs`）：`smooth` を `Raster::from_tile_choices` 化し、縮小フィルタの実際のサポート窓 `[cx0, cx1) × [ry0, ry1)` に重なるすべての元タイルが `Tile::Zero` である出力タイルのみ O(1) で `Tile::Zero` とした（`Indexed8` 非ゼロパレット 0 は除外。全 9 形式 × `Box`/`Bilinear`/`Lanczos3` × タイル境界ハローで短絡なし実装と 1 ビット完全一致を単体テストで確認）。
  - **受け入れ検証・フロント同期**（`tests/m21_stage2.rs`・`tests/{region,preview}.rs`・`testing/region.rs`・`src/ipc/bindings.ts`・`src/i18n/ja.ts`・`src/features/editor/opsCatalog.test.ts`）：E70 全 6 テスト（全 9 形式・`Downscale` 短絡・マスク付き調整ダイヤモンド E18/E31/E32/E4 結合）および `random_dag` 組み込み・全ポート `reach_is_sound`・`bindings.ts`/`ja.ts` 同期を通過した。
- **段 3（2026-12-20）**：
  - **共通 `BackboneUnit`・`EditSession`・`doc::compose_at` の一般化**（`crates/kura-engine/src/doc.rs`・`session/edit.rs`）：決定的反復後行 DFS `topo_dfs_indices` と背骨単位ヘルパー（`backbone_chain_refs`・`backbone_unit_refs`・`check_exclusive_backbone_consumer`・公開 `doc::backbone_prefix`）を `doc.rs` に一元化し、合流操作 `layer.blend`・`mask.fill`・`mask.erase` のプライベート枝と全 `prev` 参照入口 `entry_ports` を 1 単位として扱うよう `Edit::{AddNode, RemoveNode, MoveNode}` と `doc::compose_at` を一般化した。入力の変わらない内部枝ノードは `Arc<SNode>` 共有を保ち、非単位の共有枝・古い背骨境界（`idx > 0` の先頭入力含む）跨ぎ・複数出力・孤立ノード参照は `IssueCode::BadGraph` で無汚染拒否する（`doc::compose` は 0 入力根を含む非背骨文書の末尾追記と E49 結合則を維持）。
  - **レシピ保存の未到達剪定と DAG 結び付け**（`crates/kura-engine/src/recipe/{mod,bind}.rs`・`crates/kura-core/src/edit/editor/image_tools.rs`）：`Recipe::from_doc` で外したノードの入力 0 バイパス後に出力から逆向き到達可能なノードだけを残し、孤立した 0 入力 `image.blank`・外された合流枝・未使用の非主入力（外した固定素材）を自動剪定するようにした（到達可能な 0 入力欠落は `BadGraph`、剪定ノード結び付けは `BadParams` で拒否）。`recipe/bind.rs` にシフト後 `NodeId` 位置引き・上流到達サブグラフ抽出 `prefix_for`（未使用非主入力の射影込み）・`Engine::instantiate_at` を実装し、`kura-core` の `Step::ApplyPreset`（`apply_preset_step`）も `doc::backbone_prefix`＋`Engine::instantiate_at` へ統合してマスク付き文書への途中プリセット挿入・結び付けに対応した。
  - **受け入れ検証（E71・E33・E4・B19・C7）**（`tests/m21_stage3.rs`・`tests/{session,e4,m20_stage5}.rs`・`kura-core/src/edit/{batch_tests,editor/tests}.rs`）：E71 全 5 テスト、E33 素朴参照モデルの `BackboneUnit` 同期＋`m21_backbone_unit_random_sequences_match_model`、E4 `editor_path_matches_batch_path_on_m21_backbone_unit_edits`、E67 の非 `BackboneUnit` 共有分岐点保護整合、B19（異サイズ・JPEG/PNG/Gray8/Rgb16/Display P3 の 5 アイテムに対するマスク調整・`mask.fill`・`mask.erase` 一括保存と実エディタ保存の E4 バイト一致・`create_from_editor` 剪定・`.kurarecipe` 往復・1 vs 4 スレッド決定性）、C7（`precheck` 形式拡張 2 倍／3 倍・JPEG `Loss::Alpha`・`mask.wand`/`mask.refine`/`mask.shape(path)` `work_bytes` 狭予算 `TooLarge`・`Audio`/`Frames` `NotApplicable` 一致）、および `m21_stage3_apply_preset_mid_insert_into_masked_document` を通過した。
- **段 4（2026-12-20）**：
  - **セッション外 `SelectionState` とマスク評価**（`crates/kura-core/src/edit/editor/selection.rs`・`crates/kura-engine/src/render/region.rs`）：`EditSession` の `rev`・`dirty`・下書き・保存を一切汚さない `SelectionState`（式木 `SelectionExpr`［`Shape`/`Wand`/`ColorRange`/`Paint`/`Combine`/`Refine`］・選択専用履歴最大 32 手・統合 `⌘Z`/`⇧⌘Z` タイムライン［`Selection`/`Doc`/`Apply`、`Committed` の `merged`/`noop`/初期値戻し消滅および選択時の `st.session.seal()` と `save`/`add_fixed_input` を含む全確定経路で厳密同期］・1 枚画像専用ガード［`Audio`/`Frames` を `EditorError::Invalid` で安全拒否］）を実装した。`View`・`preview: true` の仮評価だけを独立 `selection_latest` で supersede し、確定操作（`preview: false`・`Paint`・`CommitPreview`・`CancelPreview`・`SelectAll`・`Invert`・`Clear`・`Undo`・`Redo`・`LoadFromNode`）は古いプレビューを止めつつ `editor.cancel` で完走させて確定消失を防ぐ。`admit_preview`＋`SeamLastGuard`＋`settle` で評価し、図形系のみの選択はヒープ 0 B の `Raster::zeroed` ダミー参照を使って主文書を再計算せず評価し、色系（`Wand`/`ColorRange`）は現在出力 0 の画素から評価して画素変化時にライブ再評価・寸法変化時は自動クリアする（`Dim::AtMost` 文書では `State::resolved_sizes` LRU に段 0 実寸を記録し、未確定 `Superseded` 時の誤クリア保留と Undo 時選択復元を両立）。評価失敗時は古い公開マスクもクリアして食い違いを防ぎ、`PartialValue::is_zero_tile` による O(1) 空タイル除外で非空タイル座標一覧 `tiles` と外接矩形 `bounds` を生成する。
  - **選択適用・確定マスク編集・統合履歴の `Step` 群と IPC・`kura://` 配信**（`kura-engine/src/doc.rs`・`editor/{selection,tile,mod,view}.rs`・`serve.rs`・`src-tauri/src/{protocol.rs,commands/edit.rs,lib.rs}`・`src/ipc/{bindings.ts,edit.ts,media.ts}`）：
    - `Step::{ApplySelectionAdjust, ApplySelectionFill, ApplySelectionErase, ApplySelectionCrop}` をすべて `Edit::InsertSubgraph` 1 手（末尾 `mask.refine` 常設・`ApplySelectionAdjust` は 1 必須 `Image` 入力かつ `SpaceMap::Identity`・`TimeMap::Identity`・同寸法プローブ検証、途中挿入時は下流 `SpaceMap::Identity` および `doc::check_backbone_insert_exclusive` による `BackboneUnit` 排他消費検証、`ApplySelectionCrop` は単一整数非ぼかし非反転矩形なら `image.crop` 1 ノードで不透明形式維持・それ以外は段 0 厳密 `bounds` と反転 `mask.refine` → `mask.erase` → `image.crop`）として実装し、適用後の選択自動解除と統合 `UnifiedUndo`/`UnifiedRedo`（`head_rev` 検証つき、適用直後 1 回で文書 Undo＋選択復元、選択中文書変更は文書優先 Undo）を実装した。
    - 段 6 向け確定マスク API として `SelectionOp::LoadFromNode`（下流 `SpaceMap::Identity` 検証つき逆展開）・`edit_mask_view`（最大 16 件・32 MiB 上限 LRU、同一 `(node, level)` 置換）・`Step::PaintNodeMask`（`!enabled || !invert` 判定による `mask.paint` 追記／挿入）・`Step::RemoveNodeMask`（非孤立・`offset == (0, 0)`・単一入力 op 検証のうえ `Edit::RemoveSubgraph` で調整ノードを背骨昇格）を先行実装した。
    - 公開マスク（`selection_now`・`selection_before`・`masks`）は `exact()` 値を `st.cache.register_external`/`unregister_external`、`Origin::Scaled` 値を `st.lease.set_extra` で対話予算へ計上し、`Editor::relieve()` の早期リターン前に `masks` と `selection_before` を優先解放する。
    - `Route::EditSelection`（`/edit/{session}/selection/{gen}/{level}/{tx}/{ty}`、`gen >= 1`）と `Route::EditMask`（`/edit/{session}/mask/{key}/{level}/{tx}/{ty}`）を `serve.rs`・`protocol.rs`・`editor/tile.rs`（状態の錠を待たない lock-free、`Gray8` 生バイト列、`Gray16` は `down16`、`Tile::Zero`/古い世代 404、`immutable`、§4.1 4 ヘッダ・HEAD 対応）へ追加し、`src/ipc/media.ts` に `editSelectionTileUrl`（`gen >= 1`）・`editMaskTileUrl` を用意した。
  - **`NodeSummary.inputs` とダイヤモンド内 `op_node` ツール透過**（`editor/{view,image_tools}.rs`・`commands/edit.rs`・フロントモック同期）：`NodeSummary`・`EditNodeDto` へ `inputs: Vec<PortRef>` を追加して `doc_delta` 張り替え追従を保証し、`image_tools.rs`（`build_node_infos`・`compute_compare_mapping`・`map_output_to_node_input`・`histogram_target`・`AutoAdjust`・`WhiteBalancePick`）がマスク付き調整ダイヤモンド（`layer.blend(prev, op_node(prev), mask)`、`offset == (0, 0)`、`op_node` `SpaceMap::Identity`）の `op_node` を `blend` と同一座標空間として透過的に扱うようにした。
  - **受け入れ検証**（`editor/selection_tests.rs`・`editor/view.rs`・`serve.rs`・`protocol.rs`・`commands/edit.rs`・`src/ipc/media.test.ts`）：コア結合 14 テスト（選択操作・`Tile::Zero` 404・`Audio`/`Frames` 拒否・32 手履歴・統合 `⌘Z`/`⇧⌘Z` 全パターンおよび Redo 切り捨て／`Merge` 消滅／選択跨ぎ `seal`／`add_fixed_item`・形式変更コミット同期・公開マスク予算計上と 32 MiB 上限・`relieve` 優先解放・確定選択非 supersede・途中挿入 `BackboneUnit` 排他検証・`image.trim_alpha` `Dim::AtMost` 実寸復元と `Superseded` 保留・評価失敗時クリア・`RemoveNodeMask`/`PaintNodeMask` 境界・ダイヤモンド内ツール透過・段 6 向け確定マスク 4 口・E4 保存一致・lock-free タイル配信・縮小表示中の段 0 厳密 `bounds` 切り抜き）および HTTP プロトコル・DTO・フロント全 175 ファイル 3,446 テストを通過した。
- **段 5（2026-12-20）**：
  - **デザイントークン・アイコン・文言同期**（`src/styles/tokens.css`・`docs/design/tokens.css`・`src/components/icons/{SelectRect,SelectEllipse,Lasso,PolygonLasso,MagicWand,ColorRange,SelectBrush,CombineReplace,CombineAdd,CombineSubtract,CombineIntersect,MaskOverlay}Icon.tsx`・`src/i18n/ja.ts`）：新トークン 4 種（`--selection-stroke-light`・`--selection-stroke-dark`・`--mask-overlay`・`--mask-overlay-scrim`）を両 `tokens.css` へ完全同一で追加し（`styles.test.ts` 57 テスト通過）、専用 SVG アイコン 12 種と選択 UI 日本語文言を揃えた。
  - **案 1C 左端縦ガラスツールレールと上部比較バー整理**（`src/features/editor/{Editor.tsx,Editor.module.css,editorKinds.ts,OpsPanel.tsx}`・`src/features/editor/image/{ImageToolRail.tsx,ImageParts.tsx,imageKind.ts,EditorCanvas.tsx}`）：上部中央を比較カプセルのみにし（旧 `.tools`/`.tool` 削除）、`.canvasHost` を `isolation: isolate; z-index: 0` で封じ込め、左端に幅 44px・角丸 `--radius-2xl`・余白 `--space-1` の縦ガラスレール 9 枠（選択 3 組＋右下小三角・`data-key-owner="true"`・未選択時即切替／選択中再クリック・長押し 320ms［閉鎖・外離し時の `suppressClickGroup` 確実にクリア］・右クリック・キーボード `Space`/`↓`/`→` による `role="menu"` 組ポップオーバー展開・`Escape` フォーカス復帰・複数フレーム画像での無効化と理由表示）を配置した。`EditorCanvas` の `measureInsets` が `[data-editor-rail]` 幅を `left` 余白へ組み込み、`[data-editor-capsule]` の 2 段切替も `ResizeObserver` で追従する。macOS WebKit のフォーカス同期のため、キャンバス `pointerdown`・左ツールレール／下部カプセル非入力操作時は `syncStageFocus` で右パネル残留フォーカスを舞台 `[data-editor-stage]` へ戻し、右パネル行クリックは該当ボタンへ `focus({ preventScroll: true })` を行う。
  - **選択道具 7 種・直列化・適用手・統合 `⌘Z`・ショートカット**（`src/features/editor/{editorStore.ts,opsCatalog.ts}`・`src/features/editor/image/{toolStore.ts,imageStore.ts,imageKeys.ts}`・`src/app/appMenu.ts`）：
    - 矩形・楕円（整数スナップによる単一矩形 `image.crop` 1 ノード維持、`pointerdown` の `⇧`/`⌥`/`⇧⌥` 組み合わせ修飾とドラッグ後 `⇧` 1:1・`⌥` 中心展開の共存）・投げ縄・多角形（始点スナップ／`dblclick` 重複頂点抑止／`↵` 確定／`⌫` 1 頂点戻し／`Esc` 中止）・自動選択（`indexed8` 許容差 0 固定無効・短縮「隣接」トグル）・色域選択（クリック基準色取得＋`role="img"` チップ＋許容差／滑らかさライブ更新）・筆で選ぶ（`⌥`/`⇧` 一時切替、自動覆い ON と退出時自動戻し）を実装し、`startCrop` / `toggleWhiteBalancePick` 開始時も未確定の `selectionDraft` をクリアする。
    - `imageStore.ts` の単一 FIFO 直列化鎖 `serialTail`（アイドル時同期起動・ビジー時直列待機）へ `preview: true` も単一スロット最新合流（`pendingPreview`）で載せ、確定 `edit_selection_op`（`preview: false`・`cancelPreview` 等）や `stepEdit` が積まれた瞬間に未送信の待機プレビューを即破棄・世代更新し、送信済み in-flight プレビューの完了後に確定 IPC を送ることで Rust への到達順逆転を完全に防止した。適用手（`applySelectionAdjust`/`Fill`/`Erase`/`Crop`）はすべて `at: null` で末尾挿入し、実 Rust が返す `created: [blend_id]` から `layer.blend.inputs[1]` を辿って追加した調整本体（`selectCreatedOp`）を選択する。
    - `editorUndo`/`editorRedo` を `unifiedUndo`/`unifiedRedo` へ接続し、`appMenu.ts` の「取り消す」／「やり直す」有効判定も `selection.unifiedCanUndo`/`unifiedCanRedo` へ連動させた。`imageKeys.ts` で `M`/`⇧M`・`L`/`⇧L`（`isReplayed` 無視）・`W`/`⇧W`・`Q`・`⌘A`（複数フレーム時も背後の一覧選択へ落とさず通知）・`⌘D`（`!shiftKey`）・`⇧⌘I`・`[`/`]`（筆で選ぶの大きさ増減）・`⌥` 選択道具非横取りを実装し、`preDown` で `Escape` 優先順（比較解除 → 作成中パス中止 → WB）および多角形 `⌫`/`↵`（`isKeyControl` 優先順位③より前の優先順位②）を `docs/design.md` §6 と厳密一致させた。
  - **案 2A 下部 2 段ガラスカプセルと専用オーバーレイ `<canvas>`**（`src/features/editor/image/{ToolSettings.tsx,selectionDraw.ts,SelectionOverlay.tsx}`）：選択中のみ上段アクション帯（`［調整・効果 ▾］`［同サイズ 1 入力 `maskableAdjustOps()` のみ］・`［塗る］`・`［消す］`・`［切り抜く］`・`［整える ▾］`［`morph`/`feather`/`invert` 3 欄ライブプレビュー・確定・取消・既定戻し・アンマウント時仮破棄］・`［反転］`・`［解除］`）を表示し、下段に組み合わせ 4 択・道具別設定・`［覆い］(Q)` と半透明赤（`--mask-overlay`）⇔ 無彩色暗幕（`--mask-overlay-scrim`）色調切替を置いた。`SelectionOverlay` は単一 `useLayoutEffect([openId, session])` 内でキャッシュ生成・ストア／コントローラ購読・初回＋`ResizeObserver` のみの `sizeCanvas()`・タイル到着 1 rAF 合流を完結し、60fps ループ内のリフローや `draft` 変更時の `phase` リセットを排除した（筆仮描き単独・比較ホールド・切り抜き中・`prefers-reduced-motion: reduce` では点線 rAF を回さない）。`SelectionTileCache` は表示範囲＋周囲 1 タイル環カリング・同時 6 本上限（`MAX_MASK_TILE_LOADS = 6`）・整数キー `Uint8Array` 直接参照によるタイル単位増分輪郭キャッシュを備え、`drawSelectionOverlay` は `parseCssRgba` 直書きフォールバックなし・オフスクリーン 1 回転写の $O(\text{頂点数})$ 選択ブラシ仮プレビューを描画する。
  - **受け入れ検証**（`src/features/editor/image/ImageSelection.test.tsx`・`src/features/editor/{editorStore,editorKeys,Editor}.test.ts*`・`src/features/editor/image/toolStore.test.ts`・`src/features/editor/audio/audioKeys.test.ts`・`src/app/appMenu.test.ts`・`src/styles/styles.test.ts`）：新規 16 テスト（初回マウント rAF・24MP 384 タイルカリング＆同時 6 本＆増分輪郭・O(頂点数) 大ブラシ不透明スクラッチ仮描き＆解放・WebKit 右パネル残留フォーカス復帰・暗幕 scrim 切替・整える反転・`preview: true` 単一スロット合流＆`previewRunnerGen` 確定直列化＆`viewEdit` 非破棄・`created=[blendId]` `inputs[1]` 選択・`Escape` 比較優先・多角形 `⌫` vs `data-key-owner` 優先順を含む）とフロント全 176 ファイル 3,535 テスト・`prettier`・`eslint`・`tsc`・`cargo fmt`・`cargo clippy`・`check-goldens-append-only`・`check-engine-features` をすべて通過した。
- **段 6（2026-12-20）**：
  - **フロントエンド `BackboneUnit` 構造認識と背骨インデックス整合・Rust 背骨描画／下流幾何保護**（`crates/kura-engine/src/session/snapshot.rs`・`crates/kura-core/src/edit/editor/{mod,selection}.rs`・`src/features/editor/backboneUnits.ts`・`src/features/editor/editorStore.ts`・`src/features/editor/image/formatWiden.ts`・`src/features/editor/image/imageStore.ts`）：
    - Rust に `Snapshot::backbone_chain` を追加し、`editor::paint_edit`（`Step::Paint`）を背骨末尾 `chain.last()`／`at: chain.len()` へ統一してマスク付き調整後のペン・消しゴム・塗りつぶし描画（新規＆追記）を保証した。また `selection::ensure_downstream_identity` を共通化し、`extract_selection_from_node` に加えて `paint_node_mask`（`Step::PaintNodeMask`）でも下流非恒等変換を `EditorError::Invalid` で拒否するようにした。
    - フロントに Rust `doc.rs`／`selection.rs` と 1:1 一致する `parseBackboneUnits`・`findUnitForNode`・`backboneRepIds`・`insertionBackboneIndex`・`hasDownstreamGeometry`・`unclaimedNodeIds`・`unitDisplayName`・`unitSummary` を実装し、`editorStore.ts`（`selectAdjacent`・`removeNode`・`moveNode`・`moveNodeTo`・`addOp`［`selectCreatedOp = null` リセット込み］・`applyPreset`）・`imageStore.ts`（`focusNode`・`confirmCrop`・`startCrop` 下流幾何判定・`startCompare`）・`formatWiden.ts`（`findFirstWidenNode`・`insertFormatAt`）をすべて背骨単位基準へ統一した。
  - **案 3A 右パネル `OpsPanel`・マスクサムネイル・マスクタブ・`［筆で直す］` 連動**（`src/features/editor/OpsPanel.tsx`・`src/features/editor/AddOpPopover.tsx`・`src/features/editor/image/{MaskThumbnail.tsx,ImageMaskPane.tsx,ImageParts.tsx,EditorCanvas.tsx,ToolSettings.tsx,selectionDraw.ts,SelectionOverlay.tsx,imageKeys.ts}`・`src/features/editor/Editor.module.css`・`src/i18n/ja.ts`）：
    - マスク付き操作行を背骨 1 行＋非入れ子兄弟の `24×18px` マスクサムネイルボタン（クリックで展開＋`マスク` タブ直行）に集約し、有効スイッチ・削除・並べ替えは代表ノード ID へ送り、問題・形式拡張バッジは単位全体を集約した。`MaskThumbnail` は長辺 192px 目標の粗段 `edit_mask_view`＋`editMaskTileUrl` 取得を `(session, rev, nodeId)` 単位で重複排除・LRU 64 件・最大 `MAX_THUMB_CONCURRENCY = 4` 並列キューで制御し（Rust 16 枠 LRU の 17 行超自己追い出し防止）、404／バイト長不足／通信例外／`view.rev !== status.rev` 不一致時はキャッシュせず真っ黒・異版汚染を防ぐ。
    - 展開本体に WAI-ARIA Tabs（`role="tablist"`/`role="tab"`/`role="tabpanel"`・`data-key-owner="true"`・roving `tabIndex`・`←`/`→`/`Home`/`End` 移動）の `［調整｜マスク］` 2 タブを設けた。`調整` タブでは `maskedAdjust`・`mask.fill`・`mask.erase` のすべてで不透明度を `0..100%` `OpacityRow` に統一し、`マスク` タブでは `96×64px` サムネイル（`maskThumbLabel`）・`［キャンバスに覆いを表示］`・不透明度・`mask.refine` 3 欄（`境界のぼかし` `0..250 px`・`広げる／狭める` `-100..100 px`・`マスクを反転`、`preview`→`commitPreview`／`Escape` キャンセル・`ticket` 追跡による拒否時張り付き防止）・`［選択範囲に戻す］`・`［筆で直す］`・`［マスクを外す］`（`maskedAdjust` のみ）を実装した。下流に有効な幾何操作があるノードでは覆い・筆編集・選択復元を無効化して理由注記（`downstreamGeometryMaskHint`）を表示する。
    - 確定済みマスクのキャンバス覆い表示（`nodeMaskOverlay`、`forViewRev`/`forViewLevel` 記録による無駄再取得抑止、常にビューポートカリング維持）と `［筆で直す］` モード（自動で覆い ON、上部バナー＋`data-cursor="selectBrush"`＋`⌥`/`⇧` 一時切替、下部カプセル切替）を実装した。`createImageAdapter` の `useEditorStore.subscribe`（`dispose` で解除）で `⌘I` 情報パネル切替・選択外れ・ノード消滅・下流幾何付与時の自動解除を保証し、確定マスク覆い表示中は背後の選択点線描画と 60fps `rAF` を抑止する。筆編集中の `Q` は覆い色調切替（確定覆い単独時は解除）、`⌘A`/`⌘D`/`⇧⌘I`・`⌥` 一時スポイト・キャンバス側 `⌫`・ドラッグ中 `\`/`⇧\` 比較割り込みを抑止する。
    - 右パネル「操作を追加」ポップオーバー（`AddOpPopover`）は画像エディタで空でない選択範囲があるとき上部に「現在の選択範囲をマスクにして追加します」バナー（開くたび既定 ON）と対象調整・効果への `マスク付き` タグを出し、ON のまま選ぶと選択中背骨単位の直後（下流に有効な幾何操作がある場合は末尾 `at: null` へフォールバック）へ `applySelectionAdjust` を呼ぶ。
  - **レシピ保存シート・レシピ詳細画面の背骨単位対応**（`src/features/recipes/{SaveRecipeSheet.tsx,recipeModel.ts,RecipeView.tsx,Recipes.module.css}`）：`SaveRecipeSheet` を `BackboneUnit` 単位（＋未帰属ノードフォールバック）の 1 行チェック＋`マスク付き` バッジへ改め、1 回のトグルで単位内全メンバーノード ID を原子的に `keep` 出し入れし、既定レシピ名・プリセット保存の調整／効果既定チェックは背骨単位のみを対象にした。`recipeRows` に `outputs` 引き受けと `BackboneUnit` 集約を追加し、`RecipeView` でマスク付き調整を 1 行＋`マスク付き` バッジとして表示するようにした。
  - **受け入れ検証**（`crates/kura-core/src/edit/editor/selection_tests.rs`・`src/features/editor/backboneUnits.test.ts`・`src/features/editor/image/ImageMaskPanel.test.tsx`・`src/features/editor/editorStore.test.ts`・`src/styles/styles.test.ts`）：Rust 結合テスト（`m21_stage6_paint_node_mask_rejects_downstream_geometry_and_step_paint_appends_at_backbone_tail`：マスク付き文書での `Step::Paint` 新規＆追記・下流幾何 `Step::PaintNodeMask` 拒否＆無効化復帰）およびフロント新規 24 テスト（背骨単位集約・安全ガード・`formatWiden`・`recipeRows`・案 3A サムネイル直行・粗段 4 並列キュー＆404/別 `rev` 非キャッシュ・WAI-ARIA Tabs キーボード操作・`MaskParamSlider` チケット解除・下流幾何 3 操作無効化・`mask.erase` 不透明度統一・`［筆で直す］` 連動＆`Q`/`⌘A`/`⌥`/`⌫`/`\` 保護・`⌘I` パネル切替自動解除・`nodeMaskOverlay` 時点線 rAF 抑止・`AddOpPopover`・`SaveRecipeSheet`・`RecipeView`）を含め、フロント全 178 ファイル 3,571 テスト・Rust ワークスペーステスト・`prettier`・`eslint`・`tsc`・`cargo fmt`・`cargo clippy`・`check-goldens-append-only`・`check-engine-features` をすべて通過した。
- **段 7（2026-12-21）**：
  - **1 ビット不変高速化による `mask.wand(contiguous = true)` 24MP NFR-11 達成**（`crates/kura-engine/src/paint/fill.rs`・`crates/kura-engine/src/imaging/resample.rs`）：初回 24MP 実測（3 スレッド p95 30.86 ms）の律速だった ① 全 384 タイル一括走査＋145 MiB キュー先行確保を、形式別特化 `Matcher`・タイル遅延一致 `LazyMatch`・48 KiB チャンク化 `SpanStack`（上限は `queue_cap` 厳守）へ、② 縮小 `smooth` の汎用浮動小数ループを非負重み `Gray8 → Gray8` 専用ゼロタイル行／列スキップ＋単調 `y_cursor`（`smooth_gray8_nonneg_tile`）へ 1 ビット不変で最適化し、全 9 形式・3 フィルタ・全ゴールデンで完全一致を単体テストで確認したうえで 3 スレッド p95 **7.89〜9.82 ms**（3.1〜3.9 倍高速化）を達成した。
  - **24MP ベンチマーク・`mem_smoke`・一括 E4 照合**（`crates/kura-devtools/src/bench_edit.rs`・`bench_edit/masks.rs`・`mem_smoke.rs`・`bench_app/batch.rs`）：`bench edit --group masks` に選択の手 8 件＋マスク付き調整ダイヤモンド 3 件（NFR-11 全 11 件、3 スレッド静穏回 3 回 p95 **0.36〜11.92 ms** 全達成、NFR-16 12 ケース × 3 回＝36/36 全一致）と 24MP 保存参考記録（`photo-save-masked-diamond-fill` 中央値 124.4〜130.0 ms）を追加した。24MP `mem_smoke` 3 ケース（`mask-refine-jpeg` 通し 153.0 / 見積 709.5・`mask-wand-fill-jpeg` 184.3 / 784.8・`mask-erase-png` 225.1 / 487.2 MiB、各狭予算 128 MiB `Limit` 拒否確認）および `bench batch --mask`（異サイズ PNG 100 件・`MacDurability`、3 スレッド上書き 2,035 ms・別名 2,100 ms・実エディタ E4 照合 0/10 不一致）を通過した。
  - **構造化ファズ `m21_args` 新設と長時間ファズ・締め**（`crates/kura-engine/src/testing/m21_args.rs`・`testing.rs`・`tests/fuzz_smoke.rs`・`fuzz/{Cargo.toml,README.md,fuzz_targets/m21_args.rs}`・`docs/{requirements,architecture,editing,decisions,roadmap}.md`・`README.md`）：M21 全 8 操作を網羅する構造化ファズ `m21_args` と、`document`・`doc_parts`・`recipe` への M21 マスク DAG 種を追加し、リリース長時間ファズ（`m21_args` 60 秒 873,312 回＋3 対象各 30 秒、計 **11,424,049 回**）で crash・oom・timeout・panic 0 件および nightly コンパイルを確認して ADR-263 と締めドキュメントを記録した。

## 22. レイヤー（M22 の計画）

M22「レイヤー」（`docs/roadmap.md` M22・ADR-249 (2)(7)・ADR-264。2026-12-21 の計画）の技術仕様と段割り。画面の正本は `docs/design.md` §3.1・§4・§6（承認モック：`docs/design/mockups/ImageLayers.html`・案 L4 正式採用）。

- **方針と非対象**：
  - **レイヤーは値にせず、文書の背骨と枝の DAG で表す**（ADR-249 (2)。`Value::Layered` と `layers.flatten` は作らない）。M20 の疎なゼロタイル・複数 `Downscale` 継ぎ目・背骨キャッシュピン・作業色空間・固定素材、および M21 の `mask.*`・`BackboneUnit` の上にそのまま載せる。
  - **通常保存（`⌘S`）**は従来どおり平坦化した 1 枚画像をアイテムへ書き、レイヤー構造は文書（版）に保持する。他アプリへレイヤーのまま渡す用途には **レイヤー付き PSD 書き出し（`psd-kura-enc/1`）** を用意する（§22.5）。
  - **M22 の対象外**：任意の回転・自由変形・傾け・遠近（M24。M22 は平行移動と軸平行の拡大縮小のみ）／レイヤー効果（ドロップシャドウ・境界線・光彩等）／スマートオブジェクト・ベクタ文字／図形レイヤー（M25）／PSD の調整レイヤーレコード（`levl`/`curv` 等）相互変換および Kura 同士の完全可逆束 `.kurabundle`（将来の専用束形式へ役割分離。§22.5）／2 コマ以上のアニメ画像でのレイヤー編集（複数フレームは従来どおり `Frames` のまま）。

### 22.1 `layer.blend` v2（全 20 合成モード・`over`/`atop`/`mix`・段 1）

- **版上げと完全後方互換（`Op::migrate(1)`）**：
  - `layer.blend` の現在版を `1 → 2` へ上げ、旧版 v1 の実装は持たず `Op::migrate(1)` で移行する（`audio.eq` v1→v2 と同じ規則。`.claude/rules/engine.md`）。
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
    - **`composite == "mix"`（監査 C3）**：`top` 範囲外が `[0, 0, 0, 0]` となるため、不透明形式を維持するのは **`base`・`top` とも不透明かつ実行時に `w_top >= w_base && h_top >= h_base` が確定しているときのみ**（`Dim::Exact` 同士で `tw >= bw && th >= bh`）とする。いずれかがアルファ付き／`Indexed8`、または `w_top < w_base || h_top < h_base` が確定しているときはアルファ付き形式へ昇格する。不透明同士で `Dim::AtMost` を含み実行時まで `top` が `base` を覆うか確定しない組み合わせは、`Op::apply` の純粋性と推論形式一致を守るため `infer` で `IssueCode::BadInput` として拒否する（正規の通過グループは `top` と `base` が常に同寸のため、24MP `Rgb8` 背骨の性能劣化は起きず、通過グループ内で `mask.erase` 等が走った場合や小さい `top` の範囲外でもアルファを失わない）。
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

### 22.2 文書スキーマ 5 と非描画メタデータ `NodeMeta`・複合手 `SetMultiParams`（段 1）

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
    - `Edit::SetNodeMeta { node: NodeId, meta: Option<NodeMeta> }` は対象ノードの `SNode` だけを CoW 更新し、変更がなければ `noop`、`rev`・`dirty`・Undo/Redo・下書き・保存・PSD 書き出しに反映する一方で、`Engine::compile_snapshot` は `Arc<PlannedNode>` 共有を保ち、**`Engine::delta` は厳密に `Area::Empty`（再描画 0 タイル・キャッシュ当たり 100%）** を返す。
    - `Recipe::from_doc` は `Node.meta` をレシピ部品へ写しても値の一致（E4）に影響しない（既存の非レイヤーレシピは `meta: None` で完全互換）。
- **複数ノード一括引数更新 `Edit::SetMultiParams`（監査 M1・M5）**：
  - 軸平行の拡大縮小（枝の `image.resize`＋合流 `layer.blend.offset` の同時変更）や通過グループの移動（子孫の複数 `layer.blend.offset`・`mask.shape` 座標の一括平行移動）を 1 プレビュー／1 Undo 手で原子的に実行するため、`Edit::SetMultiParams { updates: Vec<NodeParamUpdate> }`（`CommitMode::{Preview, Step, Merge}` 対応、重複 `(NodeId, key)` やいずれかの検証失敗時は無汚染ロールバック、全件無変更なら `noop`）を `EditSession` に追加する。

### 22.3 文書グラフ上のレイヤー構造・`ChainTarget` 鎖編集・描画・結合／平坦化（段 2）

- **4 種のレイヤーとクリッピングの標準 DAG 形**：
  1. **画素レイヤー（空から描く）**：`image.blank(W, H, rgba8またはrgba16, [0,0,0,0]) → paint.actions → … → [任意 image.resize → 追加 paint.actions] → layer.blend(base, branch, mask?, mode, opacity, offset, "over")`（`meta.role = Some(Pixel)`）。未使用タイルは `Tile::Zero`（ヒープ 0 B）。
  2. **画像レイヤー（ライブラリのアイテム）**：`Input(id, InputRole::Fixed)`（または PSD/Aseprite 展開時の追加 `Primary` スロット）`→ [任意調整/image.resize] → layer.blend(base, branch, mask?, mode, opacity, offset, "over")`（`meta.role = Some(Image)`）。
  3. **調整レイヤー**：M21 と同じく `layer.blend(base, op_chain(base), mask?, mode, opacity, (0,0), "over")`（`meta.role = Some(Adjustment)`）。任意の合成モード・不透明度・マスク・クリッピングに対応（背骨上に 1 以上の調整・効果を持つ枝を結ぶ）。
  4. **グループ**：
     - **分離グループ（Isolated、`meta.role = Some(IsolatedGroup)`）**：グループ内下地 `image.blank(W, H, rgba8またはrgba16, [0,0,0,0])`（0 B）を起点に子レイヤー列を通常の背骨と同じ鎖で合成し、その出口を親の鎖へ `layer.blend(parent_base, group_out, group_mask?, mode, opacity, offset, "over")` で合流する。グループ内子レイヤーの合成モードはグループ内部に閉じる。
     - **通過グループ（Pass-Through、`meta.role = Some(PassThroughGroup)`）**：親の鎖 `P_in` をそのまま先頭子レイヤーの `base` として通し、末尾子レイヤーの出力 `P_end` と入口 `P_in` を出口ノード `layer.blend(P_in, P_end, group_mask?, "normal", opacity, (0,0), "mix")` で合流する（`opacity == 1.0` かつ `group_mask` なしのときは出力が `P_end` と O(1) タイル共有となり実行コスト 0）。グループ内の調整レイヤー・合成モードが下の親背景へ透過的に効きつつ、グループの不透明度・マスク・表示 ON/OFF・折りたたみ・一括移動が 1 単位で完結する。
  5. **クリッピングマスクの座標系不変条件（監査 C2）**：
     - クリッピング基底 `L0` になれるのは **画素レイヤー・画像レイヤー・分離グループ** に限定する（調整レイヤー・通過グループへのクリッピング設定は `Invalid` 拒否）。
     - 基底 `L0` に 1 つ以上のクリップ子 `L1..Lk` が付くとき、`L0` の枝出力を直接 `atop` の `base` に渡すと `L0.offset != (0, 0)` や `L0` がキャンバスより小さい場合に `L1..Lk` の座標系がずれる。これを構造的に防ぐため、クリップ子が付いた `L0` は次の標準形へ正規化する：
       1. キャンバス寸法の疎な透明下地 `B0 = image.blank(W_canvas, H_canvas, rgba8またはrgba16, [0,0,0,0])`（外周はすべて `Tile::Zero`・ヒープ 0 B）の上へ、`L0` の枝出力を `layer.blend(B0, L0_branch, None, "normal", 1.0, L0.offset, "over")` で配置する。
       2. クリップ子 `L1..Lk` をすべて **キャンバス座標系** の `layer.blend(prev, Li_branch, Li_mask?, Li.mode, Li.opacity, Li.offset, "atop")` で順に重ねる（クリップ子が調整レイヤーなら `Li_branch = op(prev)` として `prev` の透明外周を `atop` が自動保持）。
       3. クリップ鎖の最終出力を親の鎖へ `layer.blend(parent_base, clip_tail, L0.mask?, L0.mode, L0.opacity, (0, 0), "over")`（`meta.role = Some(ClippedBase)`）で合流する。
     - 最後のクリップ子が解除されたときは中間 `B0` を自動撤去して通常の単独レイヤー形へ戻す（1 手 Undo）。
- **鎖ターゲットモデル `ChainTarget` とレイヤー編集 `Step` 群（監査 M2）**：
  - M21 の `BackboneUnit`（出力 0 の親背骨のみ）を一般化し、親背骨（`ChainTarget::Root`）・分離／通過グループ内の子鎖（`ChainTarget::Group(blend_id)`）・クリッピング鎖（`ChainTarget::Clip(base_blend_id)`）のいずれも同一規則で認識・編集できる `LayerTree` / `ChainTarget` モデルを `kura-core::edit::editor::layers` に実装する。
  - 追加・削除・複製（`⌘J`）・並べ替え・階層跨ぎ D&D 移動（循環・深さ 64 段超は拒否）・グループ化（`⌘G`：複数または単一選択を分離／通過グループへ包む）・グループ解除（`⇧⌘G`）・クリッピング切替（`⌥⌘G`）・リネーム（`SetNodeMeta`）・ロック切替・可視切替・合成モード／不透明度変更・レイヤーマスク追加／削除をすべて **1 Undo 手** の `Step` として提供する。
- **画素レイヤーへの描画ルーティングと軸平行拡大縮小（監査 M1・M5）**：
  - **描画ルーティング**：ペン・消しゴム・塗りつぶし（`Step::Paint`）は、選択中のレイヤーが画素レイヤー（非ロック）であれば、その枝の末尾 `paint.actions` へ追記する（選択レイヤーが調整・画像・グループ・ロック中なら操作不可または案内を返す。非レイヤー文書は M21 と同じ背骨末尾）。
  - 画素レイヤーに `offset = (ox, oy)` があるときは、キャンバス座標 `(x, y)` を `(x - ox, y - oy)` へ逆写像して追記する。
  - **軸平行拡大縮小（`Step::SetLayerTransform`）**：画素・画像・分離グループ（または通過グループ内子孫の移動）の移動は `layer.blend.offset` を、拡大縮小は枝末尾の `image.resize`（幅・高さ・補間 `nearest`/`bilinear`/`lanczos3`）＋`layer.blend.offset` を `Edit::SetMultiParams` 1 手（ドラッグ中プレビュー → 離して 1 手 Undo）で更新する。
  - **拡大縮小後の追加筆描き（監査 M1）**：画素レイヤーを `image.resize` で拡大縮小した後にペン等で描き足す場合、既設 `image.resize` の上流に逆写像すると筆跡が引き伸ばされ小数座標で誤差が出るため、**`image.resize` の下流へキャンバス座標系（`offset` のみ逆写像）の新しい `paint.actions` を 1 ノード積んで追記**する。
  - **通過グループの移動（監査 M5）**：通過グループ自体の出口は `composite = "mix"` で `offset = (0, 0)` 固定のため、通過グループを `(dx, dy)` 移動したときは、配下のすべての画素／画像／分離グループレイヤーの `offset` および図形マスク座標（`mask.shape` `rect`/`path`）を `Edit::SetMultiParams` 1 手で一括平行移動する。
- **非破壊グループ化 vs 破壊的結合／平坦化の整理と一時固定ブロブ GC（監査 C4）**：
  - 非破壊にまとめたい用途は **グループ化（`⌘G`）** を使う。
  - **「下のレイヤーと結合」「選択レイヤーを結合」「画像を統合（平坦化）」** は、対象レイヤー部分木を現在の作業色空間・8/16 ビット深度で決定的に描画し、`png-kura-enc/1`（可逆 PNG、作業色空間 ICC 付き）へエンコードして `blobs` 台帳へセッション一時固定素材（`InputRole::Fixed`）として登録し、対象レイヤー群をその固定素材 1 枚を読む画像／画素レイヤーへ **1 Undo 手** で置換する：
    - セッション内は **`⌘Z` 1 回で元のレイヤー群へ完全復元**できる。
    - セッション中に作成された一時固定ブロブは `State.ephemeral_fixed_blobs` で追跡し、保存されずにセッションを閉じる・下書きを破棄する・Undo で結合前に戻して Redo 枝が切り捨てられた瞬間に、`blobs` 台帳で他から参照されていないことを検証のうえ即座に解放する（**`unreferenced == 0` を厳守**）。
    - 上書き／別名保存されたときは M20 段 7 の `item_version_inputs.blob_id` / `edit_draft_blobs` / `edit_job_blobs` が自動的に保護を引き継ぎ、将来その版が GC されれば旧固定素材も解放可能になる。
- **レイヤーサムネイル配信（`kura://`）**：
  - 右パネルの `32×24px` レイヤーサムネイル用に、既存の `edit_mask_view`（§21.5・32 MiB 予算・lock-free・`relieve` 優先解放）と同設計の **`edit_layer_thumb`＋`/edit/{session}/layer/{key}/{level}/{tx}/{ty}`**（長辺 96px 目標の最粗段、表示範囲＋LRU、RGBA8 タイル、透明は `Tile::Zero` 404）を追加する。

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
  - 読み取るレイヤー情報：8 ビットおよび 16 ビット（`Lr16` 追加レイヤー情報ブロック）、レイヤー外接矩形（`offset = (left, top)`、空矩形は `Tile::Zero`）、透明チャンネル `-1`、ユーザーマスク `-2`（背景色 `default_color` 0/255 とマスク矩形［PSD 仕様どおりキャンバス絶対座標。`position_relative` 連動フラグは連動状態として保持］・無効・反転を考慮してキャンバス座標へ配置）、Unicode レイヤー名 `luni`（UTF-16BE、なければ Pascal 文字列）、グループ区切り `lsct` / `lsdk`（`1`・`2`＝開始［通常は分離、`pass` モードは通過グループ］、`3`＝閉じ。PSD 逆順を正しく木構造へ復元、入れ子上限 64 段）、クリッピング（`clipping == 1` を§22.3 の座標不変条件で展開）、合成モード（PSD 4 バイト鍵 `norm`/`mul `/… → `layer.blend` v2 の全 20 モード）、不透明度（`opacity / 255.0`）、可視フラグ（`flags & 2`）、ICC `1039`、DPI `1005`、EXIF `1058`。
  - **未対応要素とフォールバック**：テキスト（`TySh`）・スマートオブジェクト（`SoLd`/`PlLd`）・ベクタシェイプ（`vmsk`/`vsms`）・レイヤースタイル（`lfx2`/`lrFX`）・調整レイヤーレコード等の未対応要素を検出したときは、画素キャッシュがあれば画素レイヤーとして展開しつつ構造警告一覧を返し、エディタ上部に控えめな案内バナーと **［合成済み 1 枚画像として開き直す］** ボタンを出す（既定 `DecodeOptions::default()` での 1 枚開きに切替可）。
  - **初回展開時の `dirty = false`**：未編集の PSD / 1 コマ Aseprite をレイヤー展開で開いた直後の文書は「開いた基準状態」として扱い、利用者が最初の編集を行うまで `dirty = false`（未保存マークなし・閉じる確認なし）とする。
- **`AsepriteCodec`（`aseprite-kura-dec/1`）の 1 コマレイヤー展開**：
  - **1 コマ静止画の Aseprite** をエディタで開くときのみ、各レイヤー（セル画像・セル座標 `offset`・不透明度・可視・レイヤー名・Aseprite 合成モード→対応する `layer.blend` v2 モード・グループ［ヘッダ `flags & 2` に応じて分離／通過グループ］）を背骨と枝の文書へ展開する。2 コマ以上のアニメーション Aseprite は従来どおり `Frames` モードを維持する。

### 22.5 レイヤー付き PSD 書き出し `psd-kura-enc/1`（ADR-249 (7) 承認案 E1＋E3b・段 4）

- **位置づけと役割分離（ADR-249 (7)・ADR-264）**：
  - **他アプリ連携（Pixelmator Pro・Photoshop・Affinity Photo 等）**：レイヤー付き PSD 書き出し **`psd-kura-enc/1`**（純 Rust 自作、`crates/kura-engine/src/codec/psd_write.rs`）を実装する。
  - **調整・フィルタ・M25 文字・図形・レイヤー効果の扱い（承認案 E1。§25.5）**：
    - 各レイヤー枝内に付いた調整・フィルタはそのレイヤー自身の画素へ適用済みで書き出し、背骨上に置かれた調整レイヤー（および単独フィルタノード）は **その位置での適用後出力を画素レイヤーとして焼き込んで書き出す**（下のレイヤーとマスク・合成モード・不透明度を維持したまま、外部アプリで開いたときに 100% Kura と同じ見た目になることを最優先する）。
  - **Kura 同士の非破壊ラウンドトリップ束（承認案 E3b）**：
    - PSD に非破壊の調整式や Kura 固定素材を独自バイナリで無理に押し込まず、Kura 同士で調整・マスク・固定素材を丸ごと運ぶ独自束（`.kurabundle` および ADR-260 (2) の固定素材 `.kurarecipe` 束）は将来の専用束設計として明確に役割分離する。
- **`psd-kura-enc/1` の凍結仕様（監査 M6）**：
  - **形式**：PSD v1（幅・高さ 30,000 px まで、8 ビット RGB/Gray は通常 Layer and Mask 情報、16 ビットは Adobe 仕様に従い Layer Info 空＋`Lr16` 追加レイヤー情報ブロックへ記述）。幅・高さ 30,000 px 超や 2 GiB 超ファイルは `Unsupported`/`Limit` で安全拒否（PSB 書き出しは将来拡張）。
  - **チャンネル圧縮とトリム**：各画素・画像レイヤーは非ゼロアルファの外接矩形へ自動トリムして出力サイズを最小化し、各チャンネル（R・G・B・A・マスク `-2`）を **PackBits RLE (1)**（RLE が Raw より大きくなる行は Raw フォールバックまたは最適符号化、100% 決定的）で書き出す。
  - **メタデータ・属性の完全出力**：
    - 全 20 合成モード（PSD 4 バイト鍵：`norm`・`dark`・`mul `・`idiv`・`lbrn`・`lite`・`scrn`・`div `・`lddg`・`over`・`sLit`・`hLit`・`diff`・`smud`・`fsub`・`fdiv`・`hue `・`sat `・`colr`・`lum `）および通過グループ `pass`。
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
  - 右パネル（幅 340px）上端に **`［レイヤー｜操作］`** の切替を置き、承認モック `docs/design/mockups/ImageLayers.html` で正式採用した **案 L4（右パネル左隣の幅 300px フローティング・ガラス編集面）** で 15〜20 レイヤー一覧とトーンカーブ／レベル補正／マスク編集を同時表示する。
  - レイヤー一覧（上＝前面、下＝背面）に階層インデント・折りたたみシェブロン・クリッピング矢印 `↳`・`32×24px` レイヤーサムネイル・`24×18px` マスクサムネイル（M21 共有）・ダブルクリック／`↩` インラインリネーム・目アイコン表示切替・上部ヘッダの合成モード 20 種（分類区切り線付き）＋不透明度スライダー・下部追加バー（画素／調整／画像／グループ）・階層跨ぎ D&D 並べ替え・右クリックメニュー（複製・グループ化／解除・クリッピング・マスク追加／削除・下のレイヤーと結合・画像を統合・ロック・削除）を備える。
  - エディタ上部の `［保存 ▾］` に `［レイヤー付きで書き出す（PSD）…］` を追加し、PSD 未対応要素バナー＋「合成済み 1 枚画像として開き直す」、レシピ保存シートでの複数 `Primary`/固定素材案内を揃える。
  - **`appMenu.ts` のネイティブメニューアクセラレータ切替と `editorKeys.ts` の `⌥⌘` 対応**：エディタ表示中はライブラリ向けの `⌘G`/`⇧⌘G`（ユニット）・`⇧⌘N`（新規フォルダ）をレイヤー操作（`⌘G` グループ化・`⇧⌘G` グループ解除・`⇧⌘N` 新規画素レイヤー・`⌘J` 複製・`⌥⌘G`［`e.code === 'KeyG'`］クリッピング切替）へ動的に切り替え、`↑`/`↓`・`⌥⌘↑`/`⌥⌘↓` を `レイヤー` タブ表示中はレイヤー一覧の上下順（上＝前面）へ連動させる。

### 22.7 性能・メモリ・ファズと受け入れテスト（段 7）

- **24MP ベンチマーク（`bench_edit::layers` 拡張）**：
  - 既存の M20 多レイヤーベンチ（`photo-layers10-top` 等）に加え、**非通常合成モード**（乗算・オーバーレイ・ソフトライト・カラー・輝度）・**クリッピング鎖**・**分離グループ**・**通過グループ** を含む 24MP 10/20 レイヤー構成で最上段 1 手が NFR-11（3 スレッド静穏回 p95 ≤ 25 ms）・NFR-16（1/3/16 スレッド決定性）を満たすことを実測検証する。
  - 24MP 多レイヤーの **PSD 読み込み** および **`psd-kura-enc/1` 書き出し** の `mem_smoke`（NFR-17 予算 4 GiB 内・狭予算 `Limit` 安全拒否）と処理時間を実測する。
- **構造化ファズ**：
  - `m22_args`（`layer.blend` v2 全 20 モード × 3 `composite` × 全形式 × `NodeMeta` × `SetMultiParams`）と **`psd_layers`**（破損・極端寸法・ZIP 予測・`Lr16`・深い `lsct` 入れ子・不正 `luni` を含む PSD レイヤー読み込み）を `fuzz/` へ追加し、リリース長時間ファズで異常・panic 0 件を確認する。
- **実アプリ確認**：
  - `psd-kura-enc/1` で書き出した多レイヤー PSD（画素・画像・調整焼き込み・グループ・クリッピング・マスク・日本語名・複数合成モード・Display P3 ICC）を **Pixelmator Pro / Photoshop** で利用者に開いてもらい、レイヤー構造と見た目の保持を確認して完了とする。

### 22.8 段ごとの進め方と受け入れテスト対応（E72〜E75）

| 段 | 内容 | 主な受け入れテスト・確認 |
|---|---|---|
| 段 1 | `layer.blend` v2（全 20 モード・`over`/`atop`/`mix`・`Op::migrate(1)`・v1 ゴールデン互換＋v2 ゴールデン）・スキーマ `4 → 5` 非描画 `NodeMeta`・`Edit::{SetNodeMeta, SetMultiParams}` | **E72**・E18・E31・E32・E34・既存 v1 ゴールデン 6 行不変 |
| 段 2 | レイヤー文書構造・`ChainTarget` 鎖編集・画素レイヤー描画ルーティング・軸平行拡大縮小・通過グループ一括移動・結合／平坦化一時固定ブロブ GC・レイヤーサムネイル `kura://` | **E73**・E18・E31・E32・E33・E4・`unreferenced == 0` |
| 段 3 | `DecodeOptions::layer`・`shapes_batch`/`decode_batch` 1 パス・`EstimateSpec` `file_len` 重複排除・複数 `Primary` スロット・`PsdCodec`（ZIP 2/3・`Lr16`・マスク・`luni`・`lsct`・クリッピング・未対応通知）＆ 1 コマ `AsepriteCodec` 展開 | **E74**・E29・保存／版戻し／GC・異常 PSD 耐性 |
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
  - レイヤー文書構造・`ChainTarget` 鎖モデル（`crates/kura-engine/src/doc.rs` `Graph::sort_dfs`、`crates/kura-core/src/edit/editor/layers/{mod,tree,ops}.rs`）：4 種レイヤー（画素・画像［`InputRole::Fixed`＋広色域自動昇格］・調整［既存単独線形操作の 1 手昇格含む］・分離／通過グループ）およびクリッピング座標不変条件（疎なキャンバス `B0`＋`L0_place(..., offset, "over")`＋キャンバス座標 `atop` 子鎖・最後の子解除／削除時の自動解体）を `LayerTree`（`ImageViewInfo.layers`）として統一解析し、`ChainTarget::{Root, Group, Clip}` の全 19 種の 1 手 Undo `Step`（追加・削除・複製 0 B 共有・階層跨ぎ移動［循環・深さ 65 拒否］・グループ化／解除・クリッピング・`SetNodeMeta` 0 タイル再描画・可視・合成モード［通過⇔分離 1 手変換］・マスク追加／削除・軸平行拡大縮小／通過グループ一括移動）を実装。
  - 画素レイヤー描画ルーティング（`Step::Paint { target_layer: Some(id) }`）：累積 `offset` 逆写像・ロック／非画素拒否・`image.resize` 後の下流 `paint.actions` 挿入（監査 M1）・既存 `target_layer: None` 背骨互換を維持。`selection.rs` の下流恒等検証をグループ／クリップ階層へ拡張し、グループ・クリップ内マスクへの `PaintNodeMask`・`LoadFromNode`・`mask_view` 透過対応（オフセット付き分離グループ内は安全拒否）とロック保護を整備。
  - 結合（`MergeDown`・`MergeLayers`）・平坦化（`FlattenLayers`）と一時固定ブロブ厳密 GC（`layers/merge.rs`・`autosave.rs` `request_immediate`）：作業色空間 ICC 付与＋正規化メタデータで `png-kura-enc/1` 可逆 PNG 化・`png-rs-dec/2` 再読み込みにより 8/16bit・Display P3・E4 で 1 ビット完全一致を保証。結合直後の即時下書き反映、Redo 枝切り捨て時の即時プール／DB 解放、Undo→Redo／SaveAs 後編集時の決定的再登録、`Editor::shutdown` での `autosave.close()` 後解放により全経路で `unreferenced == 0` を厳守。
  - レイヤーサムネイル配信（`layers/thumb.rs`・`tile::serve_layer`・`serve::Route::EditLayer`・`protocol.rs`・`commands/edit.rs` `edit_layer_thumb`・`src/ipc/{bindings,edit,media}.ts`）：長辺 96 px 目標最粗段（`SeamLastGuard` 保護）、最大 64 件・32 MiB 予算 LRU、`relieve()` 優先解放、lock-free 生 RGBA8 配信（透明 `Tile::Zero` は 404、不透明黒 `Rgb*`/`Gray*` の `Tile::Zero` は `[0, 0, 0, 255]` 200）。
  - 受け入れテスト：`crates/kura-engine/tests/m22_stage2.rs`（E73・E18・E31・E32・E4）、`crates/kura-core/src/edit/editor/layer_tests.rs`（14 本・全経路 `assert_consistent`）、`serve.rs`・`protocol.rs`・`commands/edit.rs`・`src/ipc/media.test.ts` を追加して全通過を確認。
- **段 3（2026-12-21）**：
  - `DecodeOptions::layer`・1 パス一括口・`file_len` 重複排除（`doc.rs`・`codec/mod.rs`・`render/{mod,incremental,preview,estimate}.rs`）：`DecodeOptions::layer: Option<LayerDecode>`（`LayerDecode { index, channel: LayerChannel::{Color, Mask} }`）を追加しつつ、`DecodeOptions::default()` の正規 JSON `{}`・`options_digest`・既存平坦デコードの 1 ビット後方互換を維持。`Decoder`／`CodecSet` へ `supports_layer_decode`・`shapes_batch`・`decode_batch`（およびファイルパス版・指定デコーダ版）を追加し、個別 `shape`/`decode` との 1 ビット一致を保証。`EstimateSpec` へ物理ファイル単位の `file_groups`（`input_file_group`）を追加して同一ファイルの `file_len` 重複計上を排除（監査 C6）。
  - 複数 `InputRole::Primary` スロット対応（`doc.rs` `retain_used_inputs`・`session/edit.rs`・`recipe/{mod,bind}.rs`・`kura-core/src/edit/{save.rs,save/read.rs,save/revert.rs,versions.rs}`・`editor/{mod.rs,source.rs,layers/tree.rs,layers/ops.rs,histogram.rs}`）：未使用の削除済みレイヤー `Primary` スロットを最低 1 件保護しつつ剪定する `retain_used_inputs`、先頭 `Primary` 参照への移行、同一ファイル 1 パス一括読込（`source::read_batch`・`read_multi_inputs` の `Any`／`Recorded` 両経路＋E29 個別 `value_digest` 検証）、`versions::check_invariants` の複数 `primary` 行整合、`Recipe::from_doc` の複数 `Primary`/`layer` 指定拒否と全層削除後の既定 `InputId(0)` 正規化を実装。
  - `PsdCodec`（`codec/psd.rs`・`codec/psd_layers.rs`）と 1 コマ `AsepriteCodec`（`codec/aseprite.rs`）：PSD/PSB 64 ビット・Raw(0)/PackBits(1)/ZIP(2)/ZIP+予測(3)（8bit バイト差分・16bit BE `u16` サンプル差分）・`Lr16`/`Layr` 16 ビット・外接矩形 `offset`（空矩形は `Tile::Zero`）・透明 `-1`・ユーザーマスク `-2`（キャンバス絶対座標・`default_color`・無効／反転・疎な `Tile::Zero`）・`luni`/Pascal 名称の `NodeMeta` サニタイズ・`lspf` ロック・`lsct`/`lsdk` 非再帰スタック木復元（上限 64 段）・全 20 合成モード＋`pass`・未対応要素構造警告を実装。Aseprite は 1 コマ静止画のみ層・グループ（`flags & 2`・`mul_un8`・19 モード・セル座標・z-index・`Indexed8` 透明整合）を 1 パス展開し、2 コマ以上は従来 `Frames` を維持。
  - エディタ初回展開・0 入力背骨起点・平坦比較・IPC 同期（`render/mod.rs` `Plan::spine_space_chain`・`doc.rs` `backbone_chain_refs`・`editor/layers/import.rs`・`editor/{mod.rs,image_tools.rs,selection.rs,layers/ops.rs,source.rs}`・`src-tauri/src/commands/edit.rs`・`src/ipc/{bindings,edit}.ts`・`src/features/editor/backboneUnits.ts`）：未編集 PSD / 1 コマ Aseprite を §22.3 標準形 DAG（`image.blank` 基底・`ClippedBase` `B0`＋`L0_place`＋`atop`・`Primary(Mask) -> mask.refine(0,0,false)`・空画素レイヤー→`Pixel` `image.blank`・作業色空間自動選定）へ初回 `dirty = false` で展開し、`unfold_initial_layers`・`source::read_batch`・`AsepriteCodec::shape_work_bytes` すべてで `MemoryBudget` 確保を実施。0 入力 `image.blank` 起点の背骨連鎖（`Plan::spine_space_chain`・`doc::backbone_chain_refs`・`backboneUnits.ts`）と展開文書用オンデマンド平坦比較（`ImageCompare::Original`・`primary_pool` 共有キャッシュ・`spine_space_chain` 写像）を整備し、`State.primary_pool` でレイヤー 0 削除後の Undo 即時復活を支える。`OpenRequest.flatten_layers` / `edit_open(..., flattenLayers?)` による合成済み 1 枚画像開き直しと `EditOpenedDto.{layersUnfolded, layerImportWarnings}` を接続。
  - 受け入れテスト：`crates/kura-engine/tests/m22_stage3.rs`（E74-1〜E74-8：PSD 8/16bit ZIP 2/3・PSB・`Lr16`・36B `-2`/`-3` マスク＆`-3` なし 38B 全 4 パラメータ・`lsct`／`luni` エッジケース・グループ・クリップ・未対応警告・1 パス一致・`file_len` 重複排除・1 コマ Aseprite 一致・`Indexed8` 背景／`z_index`／非圧縮セル境界保護・異常 PSD ChaCha8 256+ ケース耐性・1 ビット後方互換）、`crates/kura-core/src/edit/editor/layer_io_tests.rs`（8 本：全ライフサイクル＋レイヤー 0 削除／Undo／下書き／保存／平坦化／別名／GC／版戻し／`assert_consistent`、警告＆平坦開き直し、1 コマ vs 2 コマ Aseprite、E29 複数 `Primary` `Platform` アンカー作成・0 回再構築・破損フォールバック・改変拒否、`Recipe::from_doc`、展開 PSD／1 コマ Aseprite の背骨操作・描画・マスク編集・選択適用・プリセット・`compare_view(Original)` 回帰、`PrimaryMask` 番兵衝突防止＆削除後 `ApplySelectionAdjust` 代表 1 件返却／1 手 `UnifiedUndo`、`compare_view(Original)` 予算 `settle` 失敗時のロールバック）、`src/features/editor/backboneUnits.test.ts` を追加して全通過を確認。
- **段 4（2026-12-21）**：
  - 純 Rust レイヤー付き PSD エンコーダ `psd-kura-enc/1`（`crates/kura-engine/src/codec/psd_write.rs`・`codec/mod.rs`・`codec/psd.rs`）：PSD v1（`1..=30,000` px・レコード上限 `32,767`・ファイル上限 2 GiB、`CodecSet::encoders` には登録せず通常保存 `⌘S` と分離）を実装。8 ビットは通常 `Layer Info`、16 ビットは Adobe 仕様どおり外側 `Layer Info` 長 `0`＋Global Additional Layer Info `Lr16` へ書き出し、アルファ付き合成画像では `layer_count < 0`＋`Mtrn`（8bit）／`Mt16`（16bit）を併記して `psd-kura-dec/1` の 100% 透過認識を保証。`Tile::Zero` の O(1) 外接矩形トリム（不透明 `Rgb*`/`Gray*` の黒保持）、最適貪欲 PackBits RLE（30,000 px 16bit でも行バイト数 $\le 60,469 \le u16::MAX$ 保証）、全 20 合成モード＋通過 `pass`、不透明度、`lspf` 保護、`clipping = 1`、ユーザーマスク `-2`（`default_color` 0/255 自動選択・一様 2 バイト空矩形・無効／反転フラグ）、`luni` UTF-16BE（4 バイト境界揃え）＋Pascal 名、逆順 `lsct` グループ（上限 64 段）、Resources `1005`（DPI 既定 72）・`1039`（ICC）・`1057`（`hasRealMergedData = 1`）・`1058`（EXIF）、末尾の行単位ストリーミング白マット合成済み画像、および 1 層ずつ圧縮して非圧縮 `Raster` を即解放する増分 `PsdEncoder` API を実装し R2 決定性（1 バイト一致）を満たした。
  - `kura-core` 書き出しパイプライン・IPC・ライブラリ書き出し（`crates/kura-core/src/edit/{export_psd.rs,save.rs,editor/mod.rs,editor/layers/{mod,tree,import}.rs}`・`export/{mod,job,dragout}.rs`・`src-tauri/src/{commands/{edit,export}.rs,lib.rs}`・`src/ipc/{bindings,edit,export}.ts`）：
    - 承認案 E1 の調整レイヤー／単独操作焼き込み、親背骨およびグループ／クリッピング配下（明示スタック走査）の幾何変換・`mask.erase`・`mask.fill(Replace)`・`color.convert`・入出力アルファ付き単独操作のバリア統合（非表示または非表示グループ配下の非視覚単独操作はスキップ）、`image.blank` 起点展開文書の先頭 `Primary` メタデータ＆作業色空間 `standard_icc` 補完、`.kuralib`（壊れたシンボリックリンク先含む）外パス検証、一時ファイル `.part`＋`sync_all`＋原子的リネーム（失敗・中止時は `TempFileGuard` で即削除）を実装。
    - `MemoryBudget` 確保：ライブラリ書き出しは 0 ノード入力デコード専用見積もりと書き出し本体見積もりの最大値から単一リースを 0 バイト保持状態で 1 回協調確保（二重計上なし・並行 Bulk 待機対応）、エディタ書き出し（`Class::Interactive`）は `CacheLease::shrink_to_used` で追い出し可能キャッシュ＋空上限分を事前返却して終了後に `settle` 復帰する仕組みを実装。
    - エディタ IPC `edit_export_psd(session, path)`・`edit_cancel_export_psd(session) → bool`（`EditPsdExportedDto.layerCount` はグループ区切りを含む PSD レイヤーレコード数）と、ライブラリ書き出し（`ExportHandler`・`dragout` の `FormatTarget::To("psd")`、文書なし［未編集／版 0 戻し］PSD・1 コマ Aseprite 展開、および DB ロック解放後・Aseprite 128B ヘッダ軽量確認・予算管理下で検査する省略可能引数 `export_formats(entries?)`）を接続し、既存 `export_formats()` 呼び出しと完全互換を維持した。
  - 受け入れテスト・24MP `mem_smoke` 実測（`crates/kura-engine/tests/m22_stage4.rs`・`crates/kura-core/src/edit/export_psd_tests.rs`・`crates/kura-devtools/src/mem_smoke.rs`）：
    - E75 エンジン 3 本（8bit 全 20 モード・グループ・クリッピング・マスク・トリム・Unicode・メタデータ往復 1 ビット一致、16bit `Lr16`/`Mt16` RGBA/RGB/Grayscale 往復 1 ビット一致、R2 決定性・上限・中止・`CodecSet` 分離）、`kura-core` 結合 9 本（エディタ E1 調整焼き込み＋Display P3＋固定素材＋グループ＋クリッピング＋マスク往復・`edit_cancel_export_psd`・`.kuralib`/リンク拒否・展開 PSD／1 コマ Aseprite 往復・幾何バリア統合・ライブラリ `export_formats(entries?)`＋`ExportHandler` 一括 PSD 書き出し・並行 Bulk 協調待機・狭予算キャッシュ解放・グループ内単独バリア・版 0 戻し 1 コマ Aseprite ＆ 2 コマ 128B 判定・`MergeDown`＋Undo/Redo＋移動分離グループ＋非表示＋同時 `Busy` 復帰）、`mem_smoke` 常時スモークおよび 24MP リリース実測を通過。
    - **24MP 11 層（背景 1＋疎画素 5［非通常モード含む］＋マスク付き調整 5）PSD 書き出し `mem_smoke`**（Apple M4 Max・リリース・`MallocSpaceEfficient=1`・3 スレッド）：4 GiB 予算で **通しピーク 471.6 MiB**（基準 2.3 MiB・出力 PSD 455.7 MiB・5.69 秒、予算比 11.5%）、128 MiB 狭予算で `EngineError::Limit` 即時安全拒否（ピーク 139.2 MiB・0.00 秒・一時ファイル残存 0 件）を確認。
- **段 5（2026-12-21）**：
  - **左端縦ガラスツールレール 10 枠化と `移動 (V)`**（`src/components/icons/MoveIcon.tsx`・`src/features/editor/image/{toolStore.ts,ImageToolRail.tsx,imageKeys.ts}`・`src/features/editor/Editor.module.css`・`src/i18n/ja.ts`）：`EditorTool` 先頭へ `'move'` を追加して 10 枠＋区切り線 2 本（実高 `390px`）とし、`V` キー切替・複数フレーム画像での無効化と自動復帰・変形／筆／選択ドラッグ中の `Space` 一時手のひら抑止・`transformAspectLock`（既定 ON）および `transformInterpolation`（既定 `'auto'`）の永続化を実装した。
  - **選択レイヤー状態管理と画素レイヤー描画ルーティング**（`src/features/editor/editorStore.ts`・`src/features/editor/image/{layerTransform.ts,imageStore.ts,stroke.ts,canvasController.ts,drawScene.ts}`）：`EditorView.layers` と `selectedLayerId`（`created` 優先選択→既存維持→最前面フォールバック、close/reopen リセット、段 6 向け公開 `selectLayer`）を実装。非レイヤー文書は `targetLayer` 省略および従来 `erase`/`replace` 仮描画を 100% 維持しつつ、レイヤー文書では画素レイヤー以外・ロック（自身／祖先）・非表示（自身／祖先）・下流幾何操作・`ChainTarget::Group` 祖先 `IsolatedGroup` リサイズ済みを Rust `paint_on_layer` と 1:1 の規則で検証して拒否通知（`ChainTarget::Clip` クリップ子の基底 `IsolatedGroup` オフセット／リサイズ非誤適用を厳守）し、有効な画素レイヤーでは仮描画をレイヤー矩形∩キャンバスへクリップかつ消しゴム仮描画に背景を貫通させない `eraseGuide`（`source-over` 半透明白ガイド）を用いて `Step::Paint { actions, targetLayer }` を送信する。
  - **キャンバス変形オーバーレイと下部カプセル**（`src/features/editor/image/{TransformOverlay.tsx,EditorCanvas.tsx,ToolSettings.tsx}`）：`shownTool === 'move'` 時（一時手のひら・比較ホールド・複数フレーム・切り抜き・WB スポイト・マスク筆編集中は非表示）に `1px solid var(--accent)` 枠＋8 ハンドル＋座標／寸法吹き出しを描画。非ドラッグ時は `.transformLayer` を `pointer-events: none` として枠外パン／ホバー／座標表示を透過し、枠内ホバー時も `setEditorPointer` を更新する。移動ドラッグの整数スナップ・`⇧` 軸吸着・単一スロット最新合流 `SetLayerTransform(preview)`・`pointerup` 1 手確定（応答到着までは `pendingTransformRect` でスナップバック防止、連続入力や通過グループ連続送信でも二重 `delta` や巻き戻りを起こさない）・`(0,0)` 非コミット・`Escape`/`pointercancel`/アンマウント時の `cancelPreview` 保護、8 ハンドル拡大縮小（比率ロック既定 ON・`⇧` 一時反転・`⌥` 中心基準・`1..=30000` クランプ）、`PassThroughGroup` の合併矩形移動専用（非表示時は配下移動可能子孫の合併矩形へフォールバック・8 ハンドル非表示・`delta` 送信）、キャンバス側矢印 `1px`／`⇧ 10px` 微調整（`merge`＋ツール切替時 `seal`・右パネルフォーカス非発火）、下部カプセル `X / Y / W / H`（`1280pt` 窓でも選択範囲 2 段共存で収まる省スペース数値欄・比率ロック連動）・補間 `Segmented`（`resizeNode` 付き時は即 1 手更新）を既存 CSS トークンのみで実装した。
  - **ライブラリからの画像レイヤー追加ピッカー**（`src/features/editor/image/AddImageLayerSheet.tsx`・`src/features/editor/{EditorSheets.tsx,editorStore.ts}`・`src/ipc/items.ts`）：公開 `openAddImageLayerPicker(options?)` を `EditorSheet` 排他（閉じる／背後キー遮断・`Escape` 閉鎖）へ統合し、SQL フィルタ `type:image`（入力あり時は OR 優先順位崩れを防ぐ `type:image (...)`）で画像のみを 1 回 `getItems`（初期 120 件＋残件「さらに読み込む」ページネーション・同期連打ガード＋ID 重複排除）で取得・検索表示。生 `invoke('items_query_ids')` のプレーン `{ code, message }` reject も `queryIds` で `IpcError` へ統一変換し、`AddImageLayerSheet` でも安全にメッセージ抽出する。`aria-activedescendant`・単一タブストップ・フォーカス追従／`scrollIntoView`・ダブルクリック／`Enter`／`［追加］` で `Step::AddImageLayer` を二重送信防止付きで実行し新規レイヤーを自動選択する。
  - **受け入れ検証**（`src/features/editor/image/{ImageMoveAndLayersStage5.test.tsx,ImageSelection.test.tsx,toolStore.test.ts}`・`src/ipc/items.test.ts`・`src/styles/styles.test.ts`）：新規 20 テスト（`type:image` フィルタ＋ページネーション＋同期連打ガード、生 `{ code, message }` reject の日本語表示と復帰、`eraseGuide` 仮描画＋レイヤー矩形クリップ、`pendingTransformRect` 連続入力／通過グループ二重 `delta` 防止／スナップバック防止、`Space` ドラッグ中ガード、枠内ホバー座標、非表示通過グループフォールバックを含む）と `items.test.ts` `queryIds` `IpcError` 変換テストおよびフロント全テスト・`typecheck`・`lint`・`format:check`・トークン一致・エンジン規約チェックを通過した。
- **段 6（2026-12-21）**：
  - **右パネル `［レイヤー｜操作］` 切替と案 L4 フローティング・ガラス編集面**（`src/features/editor/{Editor.tsx,editorKinds.ts,OpsPanel.tsx,backboneUnits.ts}`・`src/features/editor/image/{ImageParts.tsx,ImageFloatingEditor.tsx,ImageMaskPane.tsx,imageStore.ts,imageKind.ts,widgets/ImageOpBody.tsx}`・`src/features/editor/Editor.module.css`）：1 枚画像エディタの右パネル上部へ共有出力ヒストグラム＋WAI-ARIA `［レイヤー｜操作］` 2 タブ（レイヤー数／操作数バッジ付き、PSD／Aseprite 展開またはレイヤー文書で自動的に `layers` タブ起動、複数フレーム時は非表示）を実装。`backboneUnits.ts` でマスクなし 2 入力調整レイヤー（`layer.blend(prev, op_node(prev))`・任意合成モード）も集約認識して `［操作］` タブでの直接編集と `SaveRecipeSheet` 既定チェック ON に対応した。調整レイヤー選択／再クリック／新規追加またはマスク選択時は承認モック `ImageLayers.html` 案 L4 の幅 `300px`（`--w-inspector`）フローティング・ガラス編集面（`[data-editor-floating]`）を右パネル左隣へドッキング表示し、M19 専用 6 部品＋汎用 `ParamField` と `ImageMaskPane`（`unit`／`layer` 共用、自身・親グループロック時の `<fieldset disabled inert>`＋「ロック中」バッジ分離保護、マスク削除／`⌘Z` 時の `nodeStillHasMask` による筆編集・覆い即時解除）を WAI-ARIA `［調整｜マスク］` タブで切替可能とした。`×`／`Escape`／`⌘I`／`ops` タブ／対象レイヤー削除で自動閉鎖し、開中はキャンバス上部バナー枠（`.stageBannerStack`）へ `data-floating-open="true"` を付与して衝突を防止。
  - **レイヤー一覧パネル・サムネイル配信・合成バー・階層跨ぎ D&D**（`src/features/editor/image/{layerTree.ts,LayerThumbnail.tsx,ImageLayersPanel.tsx}`・`src/components/icons/{EyeIcon,EyeOffIcon,LockIcon,UnlockIcon,ClipArrowIcon,SlidersIcon}.tsx`）：上部合成バー（全 20 合成モード 6 グループ＋グループ選択時のみ `通過`・クリップ／マスク／ロック／`…`・単一スロット `preview` 合流＆チケット楽観保持＆レイヤー切替時安全キャンセル／`seal` 対応不透明度スライダー＋`0–100%` 数値欄）、中央単一スクロールの上＝前面／下＝背面ツリー（最大 4 並列キュー・64 件 LRU・rev 検証・404 非汚染市松模様・同一ノード `Superseded` 時の前フレーム保持・Display P3 対応の `LayerThumbnail`、`24×18px` `MaskThumbnail`、グループ折りたたみ、`↳` クリップ表示、IME ガード＋無変更 no-op 付きインラインリネーム、`⌘`/`⇧` 複数選択、Rust 規則 1:1 の操作可否ガード［非調整 `standalone`・親グループロック Unclip 拒否含む］と循環／深さ 64 ブロック・`ClippedBase` 上半分 `Clip(base) at=0`・最上位クリップ子限定フォールバック付きポインタ縦ドラッグ `MoveLayer`、全操作コンテキストメニュー）、下部固定 4 列 `.layerAddBar`（`［+ 画素］［+ 調整 ▾］`［縦 roving `tabIndex`＋矢印キー・選択範囲あり時マスク添付既定 ON］`［+ 画像…］［+ グループ］`）＋`<FormatOutputRow />` を既存 CSS トークンのみで実装した。
  - **PSD 書き出し UI・未対応要素バナー・レシピ保存案内**（`src/features/editor/{editorStore.ts,editorSave.ts,EditorSheets.tsx,image/EditorCanvas.tsx}`・`src/features/export/ExportSheet.tsx`・`src/features/recipes/SaveRecipeSheet.tsx`・`src/ipc/dialogs.ts`・`src/i18n/ja.ts`）：エディタ `［保存 ▾］` へ `［レイヤー付きで書き出す（PSD）…］`（30,000 px 超無効・実行中バナー＋`［中止］` `cancelExportEditPsd`・完了時 Finder 表示通知）を追加し、`imageKind.ts` から `editorSave.ts` への依存を持たない薄い `psdExportState` 境界を維持。ライブラリ `ExportSheet` で `exportFormats(entries)` を呼び、PSD 対応時のみ「PSD（レイヤー付き）にする」を表示し、対象外アイテムで記憶 `'psd'` が残っていれば `{ type: 'original' }` へ自動フォールバック。PSD 未対応要素バナー（詳細展開・閉じる・ワンクリック `［合成済み 1 枚画像として開き直す］`［クリーン時即 `flattenLayers: true`、未保存時は確認シート `reopenFlattened` で世代ガード付き下書き破棄後再オープン］）と `SaveRecipeSheet` のレイヤー展開／固定素材レイヤー案内および固定素材既定チェックオフを実装した。
  - **ネイティブメニュー動的切替とキーボードショートカット**（`src/app/appMenu.ts`・`src/features/editor/{editorKeys.ts,image/imageKeys.ts}`）：1 枚画像エディタ開完了後（`phase === 'open'`）のみ `newFolderAttached` 実装着管理でファイルメニューから `新しいフォルダ (⇧⌘N)` を `remove`／閉じ時に `insert(..., 1)` で出し入れしつつ項目メニューを「レイヤー」メニュー（`⇧⌘N`・`⌘J`・`⌘G`・`⇧⌘G`・`⌥⌘G`）へ切り替えてアクセラレータ重複ゼロを保証。`editorKeys.ts` の `⌥⌘` 透過と `imageKeys.ts` の `e.code` ベース 5 ショートカット（macOS `⌥⌘G` 化け文字対応・複数フレーム時非漏洩）、`[data-editor-floating]` を含むパネルフォーカス判定（`⌫`・矢印キーのキャンバス誤爆防止）、レイヤータブ表示中の表示順 `↑`/`↓`・`⌥⌘↑`/`⌥⌘↓`・`⌫`、および `Escape` 連鎖への案 L4 フローティング編集面組み込みを実装した。
  - **受け入れ検証**（`src/features/editor/image/ImageLayersPanel.test.tsx` 20 本、`src/features/editor/backboneUnits.test.ts` +1 本、`src/app/appMenu.test.ts` +2 本、`src/features/editor/editorKeys.test.ts` +2 本、`src/features/export/ExportSheet.test.tsx` +2 本、`src/features/editor/image/ImageMaskPanel.test.tsx` tabpanel 整合）：全フロント 180 テストファイル（3,678 テスト）・`typecheck`・`lint`・`format:check`・トークン一致・Rust／エンジン規約チェックを通過した。
- **段 7（2026-12-21）**：
  - **24MP 多レイヤー実測（`crates/kura-devtools/src/bench_edit/layers.rs`、NFR-11・NFR-16）**：既存の M20 4 ケース＋保存 3 件を維持したまま、M22 新機能 6 ケース（`photo-layers10-blend-int-top`［非通常整数 10 層＋全面 `overlay`］・`photo-layers10-blend-hsl-top`［非通常浮動小数／HSL 10 層＋全面 `color`］・`photo-layers10-clip-top`［§22.3 `ClippedBase` 疎 `B0`＋`L0_place`＋`atop` 子 `softLight`］・`photo-layers10-group-iso`［分離グループ＋マスク面積 36%＋`hardLight` 内子 `luminosity`］・`photo-layers10-group-pass-move`［通過グループ `composite = "mix"`＋マスク面積 49% の `Edit::SetMultiParams` 一括移動］・`photo-layers20-m22-top`［20 層全混載最上段 `softLight` `offset` 移動］）を追加（`offset` は段 2 でも毎手変化する 4 px 刻み、単体テストで初期値＋全スイープ手の出力画像ダイジェスト全件一意［空振り 0 件］・`misses >= 1`・下層ピン保持を常時検証）。Apple M4 Max・リリース・`MallocSpaceEfficient=1`・3 スレッド静穏回 3 回（ロードアベレージ `3.83〜6.31`、Busy 0 件）で M22 全 6 件が **p95 1.05〜11.21 ms**（M20 既存判定 3 件も `2.14〜2.79 ms` で退行 0 件）と NFR-11（25 ms）を余裕で達成し、NFR-16（11 ケース × 3 回＝**33 / 33**、1・3・16 スレッド）も全一致した。
  - **24MP 多レイヤー PSD 書き出し＆展開読込 `mem_smoke`（`crates/kura-devtools/src/mem_smoke.rs`・`kura-core/src/edit/editor/layers/{import,mod}.rs`、NFR-17）**：`unfold_initial_layers` を公開し、24MP 11 層 PSD 書き出し（`psd_export_24mp_multilayer_stays_within_budget`：4 GiB 予算通し **471.6 MiB**・出力 455.7 MiB・5.89 秒、狭予算 128 MiB `Limit` 安全拒否）に加え、24MP 11 層 PSD 展開読込＋1 パス `shapes_path_batch`/`decode_path_batch`＋`EstimateSpec` `file_groups` 重複排除＋全層描画（`psd_read_24mp_multilayer_stays_within_budget`＋常時スモーク `psd_read_small_smoke`）を追加・実測した。通し **765.1 MiB** ≪ 見積 **1,925.4 MiB**（読込 `1,719.4 MiB` vs 非重複排除 `7,280.9 MiB`）・1.28 秒、狭予算 128 MiB で `EngineError::Limit` 即時安全拒否（ピーク 0.4 MiB）を確認。
  - **構造化ファズ `m22_args`＆`psd_layers`・スキーマ 5 種拡充・長時間実行**（`crates/kura-engine/src/testing/{m22_args,psd_layers_fuzz}.rs`・`testing.rs`・`tests/fuzz_smoke.rs`・`fuzz/{Cargo.toml,README.md,fuzz_targets/{m22_args,psd_layers}.rs}`）：`layer.blend` v2 全 20 モード × 3 `composite` × 全 9 形式 × `260×260` 複数タイル角 × `AtMost` 曖昧拒否、`Op::migrate(1)`、スキーマ 5 `NodeMeta`（構造化 JSON 検証）、`Edit::SetMultiParams`、および PSD v1 / PSB v2・圧縮 0/1/2/3・16bit `Lr16`・20/28/36/38B マスク `-2`/`-3`・66 段 `lsct` 拒否・不正 `luni`・1 パス一致・`psd-kura-enc/1` R2 決定性＆空グループ／2 段ネスト／グループ内クリッピング含む往復（明示スタック走査）を検証する 2 ターゲットを新設し、`document`/`doc_parts`/`recipe` へスキーマ 5 種を追加、`fuzz/` nightly コンパイルも確認した。リリース長時間ファズ 5 対象（`m22_args` 60 秒 1,539,932 回・`psd_layers` 60 秒 1,551,653 回・`document` 30 秒 2,428,093 回・`doc_parts` 30 秒 7,268,106 回・`recipe` 30 秒 2,686,285 回、計 **15,474,069 回**）で crash・oom・timeout・panic 0 件を確認。
  - **実アプリ確認用サンプル PSD 出力と締めドキュメント**：`generate_m22_verify_sample` により全要素入りの 1200×800 Display P3 PSD（`notes.local/m22-verify-sample/kura-m22-layers-sample.psd`、15 レイヤーレコード・警告 0 件、git 管理外・`generate_m22_verify_sample` で再生成可）と参照 PNG を出力し、`psd-kura-dec/1` 読み戻し再合成の全画素 1 ビット完全一致および ICC `1039`/DPI `144` 保持を確認したうえで、2026-12-21 に利用者が Pixelmator で表示内容・PSD の内容（レイヤー構造）とも問題ないことを実機確認した。`docs/{architecture,editing,requirements,decisions,roadmap}.md`（ADR-265）および `README.md` を同期した。

## 23. 筆と修正（M23 の計画）

M23「筆と修正」（`docs/roadmap.md` M23、ADR-249 (2)(6)(8)、2026-12-21 利用者承認・ADR-266）の技術仕様と段ごとの進め方。画面仕様の正本は `docs/design.md` §3.1・§4・§6、承認確認用モックは `docs/design/mockups/ImageBrushRetouch.html`、NFR-12 追加目標は `docs/requirements.md` §3。ペンタブレットの筆圧は対象外とする（ADR-249 (6)）。

### 23.1 全体方針・`paint.actions` v2・`Op::migrate(1)`・`Op::numeric_for(p)`

- **既存 v1 との完全互換**：ドット絵向けの既存 `PaintAction::Stroke`（ブレゼンハム整数座標・ピクセルパーフェクト・ハード筆・`Indexed8` パレット対応）と `PaintAction::Fill`（§10）は **1 ビットも変えずに温存** し、`crates/kura-engine/src/ops/paint/actions.rs` の `Actions::VERSION` を **`1 → 2`** へ上げる（単一必須入力 `image: Image | Frames` をそのまま維持。スキーマ番号は 5 のまま変更しない）。
- **`Op::migrate(1)` パターン（M22 `layer.blend` v1→v2 と同一設計）**：
  - v1 実装を `legacy` に二重保守せず、`Op::migrate(1)` で v1 文書を v2 の `PaintParams` へ移行する。
  - `v: 1` 文書では `actions` 配列内の全要素の `"type"` が `"stroke"` または `"fill"` のみであることを検証し、v2 専用型（`"softStroke"`・`"gradient"`・`"retouch"`）や v2 専用フィールドが混入していれば `Err`（`IssueCode::UnknownVersion`）で拒否する。
  - 既存の `goldens/paint.actions/v1.jsonl`（8 行）は無変更・1 ビット完全一致のまま通過させ、`goldens/paint.actions/v2.jsonl` を新設して柔らかい筆・柔らかい消しゴム・グラデーション・修正 6 種の全凍結例を収める。
- **`Op::numeric_for(p)` によるターゲット照合の厳密分離**：
  - `Signature::numeric` は `Numeric::Float` としつつ、`Op::numeric_for(p)`（`crates/kura-engine/src/op.rs`、`layer.blend` v2 と同一設計）は `p.actions` に **`Gradient { kind: Angular }` または `Retouch { kind: Heal }` が含まれる場合のみ `Numeric::Float`** を返し、それ以外の純整数動作のみ（`Stroke`・`Fill`・`SoftStroke`・線形／円形 `Gradient`・`Smudge`・`Clone`・`DodgeBurn`・`Sponge`・`BlurSharpen`）では **`Numeric::Exact`** を返す。
  - これにより v1 ゴールデン 8 行および v2 ゴールデンの大半がターゲット `*` として macOS arm64 / Ubuntu x86_64 CI の両方で 1 ビット厳密照合される。

### 23.2 筆跡の純整数規則（柔らかい筆・柔らかい消しゴム、段 1）

#### 座標系（`1/256 px` 固定小数点）と `FixedPointList` 共有

- 座標単位は **`1/256 px`** の整数とし、M21 で導入した既存の `crates/kura-engine/src/paint/points.rs` の **`FixedPointList`** をそのまま流用する。
- 許容範囲は `geom::FIXED_COORD_LIMIT`（$\pm 2^{31} \cdot 256 = \pm 549{,}755{,}813{,}888$）。$2^{39} < 2^{53} - 1 = \text{Number.MAX\_SAFE\_INTEGER}$ のため座標値および隣接点差分 `dx, dy`（$\pm 2^{40}$）は JavaScript `Number` で厳密表現できる。
- 詰め方は既存の zigzag LEB128 ＋ base64url（`=` なし）＋再詰め正規一致検証＋上限 `MAX_PATH_VERTICES = 262,144` 点。フロントエンド `src/lib/paint.ts` に `packFixedPoints` / `unpackFixedPoints` を追加し、共有テストベクタ `crates/kura-engine/tests/vectors/paint/fixed-points-{valid,invalid}.json` で Rust と TS の 1 ビット完全一致を検証する。

#### 手ぶれ補正（Stabilizer）の空間ベース「ひも引っ張り（Pulled String）」規則

- **文書決定性の原則**：ポインタイベント時刻や OS coalescing 間隔への依存を排するため、**手ぶれ補正はフロントのポインタ収集層で空間座標のみから実行し、確定した `1/256 px` 点列（`FixedPointList`）だけを文書へ保存する**。保存済み文書の描画は Rust 確定・TS 仮描画とも 100% 同じ `FixedPointList` のみを入力とする。
- **アルゴリズム（`stabilizer: 0..=100` px、$R_{\text{stab}} = \text{stabilizer} \cdot 256$）**：
  1. `stabilizer == 0`：入力座標をそのまま `1/256 px` へ丸めて出力する。
  2. `stabilizer > 0`：`pointerdown` の最初の点 $P_0$ をアンカー $A = P_0$ として **直ちに出力列の先頭へ記録する**。
     - 後続入力点 $Q$ に対し $dx = Q_x - A_x,\; dy = Q_y - A_y$、$\text{dist} = \operatorname{isqrt}(dx^2 + dy^2)$（`BigInt`）。
     - $\text{dist} \le R_{\text{stab}}$ の間はアンカーを動かさず点を追加しない。
     - $\text{dist} > R_{\text{stab}}$ のとき $\text{move} = \text{dist} - R_{\text{stab}}$ だけ $Q$ 方向へアンカーを引きずる：
       $$A'_x = A_x + \operatorname{trunc\_div}(dx \cdot \text{move},\; \text{dist}), \qquad A'_y = A_y + \operatorname{trunc\_div}(dy \cdot \text{move},\; \text{dist})$$
       $A'$ を新アンカーとして出力点列へ追加する。
     - **`pointerup` 時の端の扱い**：移動量が終始 $\le R_{\text{stab}}$ のまま離した場合（単クリック等）でも、先頭に記録済みの **`points = [P_0]`（1 点）が出力され始点に 1 ダブ確実に打たれる**。ドラッグ後に離したときも終端へ強制ジャンプさせず $A$ で止める。

#### ダブ配置の純整数規則（折れ線区間 `isqrt`・最小ステップ・余り引き継ぎ・DoS 防止）

```rust
pub struct SoftBrush {
    pub shape: BrushShape,   // Circle | Square
    pub size: u16,           // 1..=512 px（既定 24）
    pub hardness: u8,        // 0..=100 %（既定 80）
    pub spacing: u16,        // 1..=500 %（既定 15。size に対する割合）
}
```

1. **ダブ間隔 `step`（単位 `1/256 px`、`u64`）**：
   $$\text{step} = \max\!\left(64,\; \left\lfloor \frac{\text{size} \cdot 256 \cdot \text{spacing}}{100} \right\rfloor\right)$$
   最小 `64`（`= 0.25 px`）を下限とし、極小サイズ・極小間隔での無限ループや過密スタンプ DoS を構造的に防ぐ。
2. **折れ線上のダブ中心列 `(cx, cy)`（単位 `1/256 px`）**：
   - 単体動作（`SoftStroke` および初回チャンクの `Retouch`）は `skip_first = false, carry_rem = 0`。ストリーミング継続チャンク（`Retouch` のみ。§23.4 参照）は `skip_first = true, 0 <= carry_rem < step`。
   - `!skip_first` かつ `points` 非空なら `points[0]` に最初のダブを配置（`rem = 0`）。`skip_first` なら `points[0]` ではダブを打たず `rem = u128::from(carry_rem)` から開始する。
   - 連続区間 $A \to B$（`points[i] -> points[i+1]`）について：
     - $dx = i128::\text{from}(B_x) - i128::\text{from}(A_x),\; dy = i128::\text{from}(B_y) - i128::\text{from}(A_y)$、$\text{seg\_len}: u128 = ((dx^2 + dy^2) \text{ as } u128).\operatorname{isqrt}()$（床整数平方根。Rust `u128::isqrt()` と TS `BigInt` ニュートン法 `isqrt` で 1 ビット完全一致）。`seg_len == 0` なら次区間へ進む。
     - 次ダブまでの距離 $d = \text{step} - \text{rem}$（$1 \le d \le \text{step}$）。
     - `while d <= seg_len`：
       - **CPU DoS 防止キャンセル検査**：ダブ発火カウンタを数え、画像外の超長大線分であっても **4,096 ダブごとに `mon.canceled()`** を確認して `EngineError::Canceled` で即時停止する。
       - ダブ中心 $(c_x, c_y)$（`geom::div_round_half_even` と同一の最近偶数丸め）：
         $$c_x = A_x + \operatorname{div\_round\_half\_even}_{i128}(dx \cdot d,\; \text{seg\_len}), \qquad c_y = A_y + \operatorname{div\_round\_half\_even}_{i128}(dy \cdot d,\; \text{seg\_len})$$
       - ダブ $(c_x, c_y)$ を出力し $d \mathrel{+}= \text{step}$。
     - 区間終了後、$\text{rem} = \text{seg\_len} - (d - \text{step}) \in [0, \text{step})$ を次区間へ引き継ぐ。
   - **チャンク境界の不変性**：区間途中で分割して後半 `Retouch` チャンクへ `(prev_end, carry_rem = rem, skip_first = true)`（指先ではさらに直前ダブ中心 `prev_dab = Some(last_dab)`）を渡すと、生成されるダブ中心列は分割しない 1 本の折れ線と 1 ビット完全一致する。

#### 形（円・四角）と硬さ（`hardness: 0..=100`）の純整数フォールオフ式

- 既存のドット絵用ハード `Pen` と明確に区別し、**`hardness = 100%` でも幅 `1.0 px`（`256/256 px`）の滑らかなアンチエイリアス縁** を持つ単一の連続式に凍結する。
- 画素 $(px, py)$ の中心座標は $(256 \cdot px + 128,\; 256 \cdot py + 128)$（`mask.shape` と統一）。
- 半径 $R = \text{size} \cdot 128 \in [128, 65{,}536]$、外縁半径・内側 100% 核半径（単位 `1/256 px`）：
  $$R_{\text{out}} = R + 128 \le 65{,}664, \qquad R_{\text{in}} = \min\!\left(\left\lfloor \frac{R \cdot \text{hardness}}{100} \right\rfloor,\; R.\operatorname{saturating\_sub}(128)\right), \qquad \text{span} = R_{\text{out}} - R_{\text{in}} \ge 256$$
  - `hardness = 100` で $R_{\text{in}} = R - 128, R_{\text{out}} = R + 128, \text{span} = 256$（`hardness = 99 → 100` も連続）、`size = 1` で $R = 128, R_{\text{in}} = 0, R_{\text{out}} = 256, \text{span} = 256$、`hardness = 0` で $R_{\text{in}} = 0, \text{span} = R + 128$。
- 厳密外接画素範囲（負座標含む。Rust `div_euclid(256)`／TS `Math.floor(... / 256)` 一致）：
  $$px_{\min} = \lfloor (c_x - R_{\text{out}} - 128) / 256 \rfloor + 1, \qquad px_{\max} = \lfloor (c_x + R_{\text{out}} - 129) / 256 \rfloor$$
- 距離 `dist`（単位 `1/256 px`）：
  - `dx: u64 = (256 * px + 128).abs_diff(cx)`・`dy: u64 = (256 * py + 128).abs_diff(cy)`（`i64::abs_diff` で符号あふれゼロ、範囲内で `dx, dy <= R_out - 1 <= 65,663`）。
  - `Circle`：$\text{dist} = (dx^2 + dy^2).\operatorname{isqrt}()$（最大 $2 \cdot 65{,}663^2 = 8.623 \times 10^9 < 2^{34} \ll 2^{53}$ のため内ループで `u128` も TS `BigInt` も不要）。
  - `Square`：$\text{dist} = \max(dx, dy)$。
- カバレッジ $\text{cov}: u16$（$M = 65{,}535$）：
  - $\text{dist} \le R_{\text{in}} \implies \text{cov} = 65{,}535$、$\text{dist} \ge R_{\text{out}} \implies \text{cov} = 0$。
  - $R_{\text{in}} < \text{dist} < R_{\text{out}}$ では $t = \lfloor (R_{\text{out}} - \text{dist}) \cdot 65{,}535 / \text{span} \rfloor \in [0, 65{,}535]$ に対し純整数 3 次 smoothstep：
    $$\text{cov} = \left\lfloor \frac{t^2 \cdot (3M - 2t) + \lfloor M^2 / 2 \rfloor}{M^2} \right\rfloor \in [0, 65{,}535]$$
    分子最大値 $M^3 + M^2/2 = 2.8147 \times 10^{14} \ll 2^{53} - 1$ のため Rust `u64` でも JavaScript `Number` でも `BigInt` なしで 1 ビット完全一致する。

#### 流量（`flow`）・不透明度（`opacity`）・合成 15 モード・柔らかい消しゴム

- **単一ストローク専用（非チャンク分割）**：`SoftStroke` はストローク全体の不透明度上限 `opacity` を 1 回合成するためチャンク分割を行わず、フロントが共有整数規則（`src/lib/paint.ts`）で 60fps 仮描画し `pointerup` で単一 `SoftStroke` 動作として確定する（`carry_rem`・`skip_first`・`prev_dab` は `SoftStroke` に持たせない）。
- **引数（`PaintAction::SoftStroke`）**：`tool: SoftTool`（`Brush | Eraser`）、`color: Option<PaintColor>`（`Brush` 必須・`Eraser` は `None`）、`blend: SoftBlendMode`（`Eraser` は `Normal` のみ許可）、`brush: SoftBrush`、`flow: u8`（`1..=100`）、`opacity: u8`（`1..=100`）、`frame: u32`、`points: FixedPointList`（非空）。16 ビット換算は $F_{16} = \lfloor (\text{flow} \cdot 65{,}535 + 50) / 100 \rfloor$、$O_{16} = \lfloor (\text{opacity} \cdot 65{,}535 + 50) / 100 \rfloor$。
- **2 段構造（疎な `256×256` `u16` 累積マスク `acc` → キャンバス 1 回合成）**：
  1. ダブが触れたタイル（画像境界でクリップ）だけを遅延確保し、各ダブの非ゼロ画素ごとに Porter-Duff ビルドアップ式で累積する：
     $$a_{\text{dab}} = \left\lfloor \frac{\text{cov} \cdot F_{16} + 32{,}767}{65{,}535} \right\rfloor, \qquad \text{acc}' = \text{acc} + \left\lfloor \frac{(65{,}535 - \text{acc}) \cdot a_{\text{dab}} + 32{,}767}{65{,}535} \right\rfloor$$
  2. 触れたタイルを 1 回だけ CoW 取得し、$\text{acc} > 0$ の画素に実効アルファ $a_{\text{eff}, 16} = \lfloor (\text{acc} \cdot O_{16} + 32{,}767) / 65{,}535 \rfloor$（`color` の $ca < 255$ があればさらに $\lfloor (a_{\text{eff}, 16} \cdot (ca \cdot 257) + 32{,}767) / 65{,}535 \rfloor$）を適用する。8 ビット形式は $a_{\text{eff}, 8} = \lfloor (a_{\text{eff}, 16} + 128) / 257 \rfloor$、16 ビット形式は $a_{\text{eff}, 16}$ で 1 回だけ合成する。
- **合成モード（ADR-266 D1 案 B1）**：`layer.blend` v2 の **純整数 15 モード**（`normal`, `darken`, `multiply`, `colorBurn`, `linearBurn`, `lighten`, `screen`, `colorDodge`, `linearDodge`, `overlay`, `hardLight`, `difference`, `exclusion`, `subtract`, `divide`）の画素演算ヘルパを `crates/kura-engine/src/imaging/` へ切り出して共有する（すべて `Numeric::Exact`、TS `src/lib/paint.ts` と共有テストベクタで 1 ビット完全一致）。
- **柔らかい消しゴム（`SoftTool::Eraser`）**：アルファ付き形式（`Rgba8`/`Rgba16`/`GrayA8`/`GrayA16`）で $da' = da - \lfloor (da \cdot a_{\text{eff}} + \lfloor M/2 \rfloor) / M \rfloor$。$da' == 0$ の画素は `[0, 0, 0, 0]` へ正規化し、タイル末尾で `px.compact_tile(tx, ty)` により全ゼロタイルを `Tile::Zero` へ再圧縮する。アルファなし形式（`Rgb*`/`Gray*`）は推論で拒否する。
- **全 9 画素形式**：`Rgba*`/`GrayA*` は Straight Alpha 整数合成、`Rgb*`/`Gray*` は不透明下地（$da = M$）上で整数合成し不透明形式を維持（`Gray*` は $r = g = b$ 必須）、`Indexed8` は推論で拒否する。
- **手間（`work`）と作業領域（`work_bytes`）**：ダブ単価下限を $\max((\text{size} + 2)^2,\; 64)$ とし、$\text{dabs\_bound} \times \max((\text{size} + 2)^2, 64) + \text{bbox\_area} / 4 + \text{tiles}$ を `MAX_PAINT_WORK`（$2^{30}$）で推論時検査する。`work_bytes` は疎 `u16` 累積タイル上限 $\min(\lceil w_{\text{bbox}}/256 \rceil \cdot \lceil h_{\text{bbox}}/256 \rceil \cdot 131{,}072,\; w \cdot h \cdot 2)$ ＋点列バイトを厳密申告する（E25）。

### 23.3 グラデーションの道具（線形・円形・角度＋64×64 ブルーノイズ RPDF、段 2）

- **配置（ADR-266 D2 案 G1）**：`PaintAction::Gradient` として `paint.actions` v2 に統合する（塗りつぶし `Fill` と同じ描画層設計・`apply_appended`・M22 レイヤー／PSD 自動対応・将来 M25 の塗りつぶしレイヤーへ同レンダラを再利用可能）。
- **引数（`PaintAction::Gradient`）**：
  - `kind`: `Linear | Radial | Angular`
  - `start: IPoint`, `end: IPoint`（`1/256 px` 固定小数点、`fixed_coord_ok` 検証）
  - `stops: Vec<GradientStop>`（`2..=32` 個、`pos: u16` [`0..=65535`] 非減少順 `stops[i].pos <= stops[i+1].pos`、`color: [u8; 4]` RGBA8）
  - `opacity: u8`（`1..=100`）、`blend: SoftBlendMode`（整数 15 モード）、`dither: bool`（既定 `true`）、`frame: u32`
- **位置パラメータ $t \in [0, 65{,}535]$**（画素中心 $P = (256x+128,\, 256y+128)$、$V = \text{end} - \text{start} = (dx, dy)$、$D = P - \text{start} = (px, py)$）：
  - **線形（`Linear`）**：$\text{len}^2 = dx^2 + dy^2$（`u128`）。$\text{len}^2 = 0$ なら $t = 0$、それ以外は $t = \operatorname{clamp}(\operatorname{round\_div}_{i128}((px \cdot dx + py \cdot dy) \cdot 65{,}535,\; \text{len}^2),\; 0,\; 65{,}535)$。
  - **円形（`Radial`）**：$r = \operatorname{isqrt}(dx^2 + dy^2)$（`u128`）。$r = 0$ なら $t = 65{,}535$、それ以外は $d = \operatorname{isqrt}(px^2 + py^2)$、$t = \operatorname{clamp}(\operatorname{round\_div}_{u128}(d \cdot 65{,}535,\; r),\; 0,\; 65{,}535)$。
  - **角度（`Angular`）**：`crates/kura-engine/src/math.rs` へ `pub fn atan2(y: f64, x: f64) -> f64`（`libm::atan2`）に加え、純 IEEE-754 `f64` 四則（`+ - * /`・`abs` のみ、`mul_add`・`libm` 不使用）の凍結近似 `pub fn atan2_approx(y: f64, x: f64) -> f64` を追加する。八分円還元（$mn = \min(|x|, |y|),\, mx = \max(|x|, |y|)$、極端スケール $mx \notin [10^{-50}, 10^{50}]$ は $y/mx, x/mx$ で正規化）と `[5/4]` 斉次有理式
    $$r_0 = \frac{mn \cdot (A_0\,mx^4 + mn^2 (A_1\,mx^2 + A_2\,mn^2))}{mx \cdot (mx^4 + mn^2 (B_1\,mx^2 + B_2\,mn^2))}$$
    （凍結係数 $A_0 = 0.9999989409722454$、$A_1 = 0.6568035033003334$、$A_2 = 0.04064813111547758$、$B_1 = 0.9900823271836042$、$B_2 = 0.17117887063392503$、最大誤差 $< 3 \times 10^{-7}\text{ rad}$＝`u16` 1 LSB の 1/300 以下、軸上は厳密一致・45° は 2 のべき乗スケールで厳密一致［一般スケールでも数 ULP 以内］）を TS `src/lib/paint.ts` の `atan2Approx` と 1 ビット共有する。$dx = dy = 0$ または $px = py = 0$ なら $t = 0$。それ以外は基準角 $a_0 = \operatorname{atan2\_approx}(dy, dx)$、画素角 $a = \operatorname{atan2\_approx}(py, px)$、$\Delta = a - a_0$（$\Delta < 0.0$ なら $+2\pi$、丸め誤差で $\Delta \ge 2\pi$ なら $0.0$ へラップ）、凍結定数 $\text{RAD\_TO\_U16} = 65{,}535.0 / (2\pi)$ を用いて $t = \operatorname{clamp}(\operatorname{round\_ties\_even}(\Delta \cdot \text{RAD\_TO\_U16}),\; 0,\; 65{,}535)$ とする。
- **多点ストップ探索と 16 ビット乗算済み補間**：
  - $t \le \text{stops}[0].\text{pos}$ なら `stops[0].color`、$t \ge \text{stops.last()}.\text{pos}$ なら `stops.last().color` を採用する。
  - 中間域は `upper_bound`（$\text{stops}[i].\text{pos} > t$ となる最初の添字 $i$）を求め、区間 $[i-1, i]$（必ず分母 $> 0$ で 3 点以上同位置ストップでもゼロ除算不能かつ後ろ側ストップをハード採用）で 16 ビット乗算済み線形補間し、ストレート戻し時に **$a_{16} == 0 \implies [0, 0, 0, 0]$** へ正規化する。
- **ディザ（ADR-266 D3 案 D2：凍結 64×64 Void-and-Cluster ブルーノイズ 1 回引き無偏 RPDF）**：
  - `dither == true` かつ 8 ビット形式時、静的配置表 `BN[64][64]`（4 KiB・PRNG ではない・各要素 `0..=255`・TS へも共有可）から画素 $(x, y)$ ごとに 1 回だけ引き、RGB（または Gray）の全色チャンネルへ共通適用する（色ノイズゼロ、アルファチャンネルは非ディザ）：
    $$v_8 = \left\lfloor \frac{v_{16} + \text{BN}[y \mathbin{\&} 63][x \mathbin{\&} 63] + 1}{257} \right\rfloor$$
  - $v_{16} = 257 k$（純黒 `0`・純白 `65535`・全 8 ビットフラット色）は分子が $257k + 1 \dots 257k + 256$ のため **100% 厳密に $k$（斑点 0%）**、正中間 $v_{16} = 257k + 128$ は厳密 50.0% 無偏、クランプ不要・32px エコーなし・`Numeric::Exact`（`*`）維持。
  - その後 `opacity`・`blend` で `par_blocks` タイル並列にキャンバスへ合成する。`Indexed8` は推論拒否。

### 23.4 下の画素を読む修正の道具 6 種と動的深さ V-cycle `f64` Poisson（段 3）

共通構造（`PaintAction::Retouch`）：`kind: RetouchKind`、`brush: SoftBrush`、`points: FixedPointList`、`carry_rem: u32`（`#[serde(default)]`）、`skip_first: bool`（`#[serde(default)]`）、`prev_dab: Option<IPoint>`（`#[serde(default)]`、`1/256 px`・`Smudge` 継続チャンク専用）、`frame: u32`。

- **厳密な入力検証（`check()`）**：
  - `points` 非空、`carry_rem < step`。
  - `!skip_first` のとき：`carry_rem == 0` かつ `prev_dab.is_none()` を強制。
  - `skip_first` のとき：`Smudge` は `prev_dab.is_some()`（`fixed_coord_ok` 範囲内）、`Smudge` 以外（`Clone`/`DodgeBurn`/`Sponge`/`BlurSharpen`）は `prev_dab.is_none()`、`Heal` は非ストリーミングのため `skip_first == false` のみ許可。
  - `Indexed8` は全 6 種とも推論拒否、`Sponge` は `Gray*` も推論拒否。
- **6 種の凍結アルゴリズム**：
  1. **指先（`Smudge { strength: 1..=100 }`）**：状態なし位置間ピックアップ方式（Model S1）。`!skip_first` 時はダブ $0$ で基準中心 $c_0$ を記憶（無書込）、`skip_first` 時は `prev_dab = Some(c_prev)` を初期直前中心として引き継ぐ（1 チャンク内で 0 ダブ発火の微小移動時は同じ `prev_dab` をそのまま次チャンクへ引き継ぐ）。各ダブ $k \ge 1$ は差 $\Delta = c_k - c_{k-1}$ だけ戻した位置からダブ書込前スナップショット（最大 $(s+2)^2$）を純整数バイリニアサンプルし、乗算済み安全に $\text{cov} \cdot \text{strength}$ でブレンドする。`carry_rem`＋`skip_first`＋`prev_dab` によりチャンク境界でも単一ストロークと 1 ビット完全一致する（E21）。
  2. **コピースタンプ（`Clone { delta: IPoint, flow: 1..=100, blend: SoftBlendMode }`）**：`⌥+クリック` でソース点 $S$ を指定し相対ベクトル $\Delta$（`aligned == true` は初筆の $\Delta = S - D_0$ を後続筆へ維持、`false` は筆ごとに $\Delta = S - D_{\text{new}}$）を `delta` へ格納。各ダブは書込前スナップショットから $P + \Delta$ を純整数バイリニアサンプルし、ダブごとに `cov * flow` で逐次ビルドアップ合成する（ソースが画像外ならカバレッジ 0 で無描画）。チャンク継ぎ目の段差ゼロ・E21 1 ビット完全一致・`pointerup` 0 ms 確定。
  3. **修復（`Heal { mode: Spot | Source { delta: IPoint } }`、ADR-266 D4 案 H3）**：決定論・動的深さ V-cycle Multigrid Poisson Seamless Cloning（$\Delta u = \Delta g$ in $\Omega$, $u = f$ on $\partial\Omega$）。
     - **非ストリーミング単一確定**：ドラッグ中はフロントで半透明マスク軌跡を 60fps 仮描画し、`pointerup` で単一 `Heal` 動作として確定する。
     - **外接面積上限と `work_bytes`（`infer` で事前検査）**：筆跡外接矩形の面積 $(w_{\text{bbox}} \text{ as } u64) \times (h_{\text{bbox}} \text{ as } u64) \le \text{MAX\_HEAL\_BBOX\_AREA} = 1{,}048{,}576$（$1024^2$ 画素。`1500×20` px 電線等は通過させつつ `(0,0)→(6000,4000)` は即 `TooLarge` 拒否）。V-cycle 配列（`u`・`rhs`・`res`）は **1 チャンネルずつ直列再利用** し、`work_bytes` は **`bbox_area * 64`**（上限で最大 **64 MiB**）へ統一申告する。
     - **ガイダンス場 $g$**：`Source` は $g(p) = \text{canvas}(p + \Delta)$（画像外は端クランプ）。`Spot` は $\Omega$ 外接矩形と重ならない最小近傍シフト（8 方位：上下左右＋4 斜め、シフト幅は各軸 $\Omega$ 幅／高さ＋4 px、画像内に収まる候補のうち **透明画素 $a = 0$ を含む候補を除外** して境界帯幅 4 px の SSD 最小候補を決定論選択。全候補不可時は純 Laplace 調和補間 $\Delta u = 0$）。
     - **ソルバと透明隣接境界**：**IEEE-754 `f64` 純四則演算（`+ - * /`）のみ**（`libm` 超越関数・`mul_add` 不使用 → arm64/x86_64 1 ビット決定性、16 ビット画像でもバンディングゼロ）。最粗格子 $\max(w, h) \le 8$ まで降りる **動的深さ V-cycle（最大 7 段・総計算量 $O(N)$）** を 1 チャンネルずつ直列で 2 サイクル実行（各段 pre/post Red-Black Gauss-Seidel SOR 各 4 回、最粗格子 32 回）。
     - **アルファ扱い・Neumann 境界・孤立島フォールバック**：`Rgba*`/`GrayA*` では色チャンネルのみ Poisson を解きアルファは維持する（$a = 0$ は解決対象から除外）。切り抜きレイヤー端での黒フリンジ滲み込みを防ぐため、**透明隣接画素（$a = 0$）は Dirichlet $u = 0$ ではなく画像端と同じ Neumann 境界（$\partial u / \partial n = 0$：$\Delta u$・$\Delta g$ 両ステンシルから除外）** とする。さらに $\Omega \cap \{a > 0\}$ の連結成分に不透明な Dirichlet 境界が 1 つもない孤立島ケース（純 Neumann 特異系）は **$g$ の直接コピー（$g$ も透明なら無変更）** へフォールバックする。最後にブラシ硬さマスク $\text{cov}$ で $\Omega$ 境界を滑らかにブレンドする（大面積の物体消去は M26 ② LaMa と明確分離）。
  4. **覆い焼き・焼き込み（`DodgeBurn { kind: Dodge | Burn, range: Shadows | Midtones | Highlights, exposure: 1..=100 }`）**：純整数 16 ビット正規化 $v \in [0, M]$（$M = 65{,}535$）。輝度 $Y$ に対する帯域重み $w_{\text{shadows}} = (M - Y)^2 / M$、$w_{\text{midtones}} = 4 Y (M - Y) / M$、$w_{\text{highlights}} = Y^2 / M$、ダブ強度 $s = \lfloor \text{cov} \cdot \text{exposure}_{16} \cdot w / (4 M^2) \rfloor$。覆い焼き $v' = v + \lfloor (M - v) \cdot s / M \rfloor$、焼き込み $v' = v - \lfloor v \cdot s / M \rfloor$（アルファ保存・透明不変・E21 一致）。
  5. **スポンジ（`Sponge { mode: Saturate | Desaturate, flow: 1..=100 }`）**：RGB 形式専用（`Gray*` 推論拒否）。Rec.709 整数輝度 $Y = (2126 R + 7152 G + 722 B + 5000) / 10000$、ダブ強度 $s = \lfloor \text{cov} \cdot F_{16} / (4 M) \rfloor$。彩度下げ $c' = c + \operatorname{trunc\_div}_{i64}((Y - c) \cdot s,\; M)$、彩度上げ $c' = \operatorname{clamp}(c + \operatorname{trunc\_div}_{i64}((c - Y) \cdot s,\; M),\; 0,\; M)$（符号付き除算は **`i64` ゼロ方向切り捨て**、アルファ保存・E21 一致）。
  6. **ぼかし・シャープの筆（`BlurSharpen { kind: Blur | Sharpen, strength: 1..=100 }`）**：各ダブで書込前スナップショット $(w_{\text{dab}}+4) \times (h_{\text{dab}}+4)$（画像端クランプ）を切り出し、分離 5×5 純整数ガウス核 $[1, 4, 6, 4, 1]/16$ で局所ぼかし値 $b$ を算出（走査順非依存）。ぼかしは乗算済み安全に $\text{dst} \to b$ へ、シャープは $\operatorname{clamp}(\text{dst} + (\text{dst} - b),\, 0,\, M)$ へ $\text{cov} \cdot \text{strength}$ で補間（アルファ保存・E21 一致）。

### 23.5 `EditSession::preview_continue_if` ストリーミング・`Reach`・`param_change`（段 3〜段 4）

- **`EditSession::preview_continue_if` の厳密不変条件（`crates/kura-engine/src/session/mod.rs`）**：
  - 既存の `preview_if` は毎回 `self.head()` を土台にするため、ドラッグ中の連続 `AppendItems` 用に `preview_continue_if` を追加する。
  - `self.provisional` があれば `&p.snap`、なければ `self.head()` を土台に `edit::apply` を適用し、`check(&out.snap)` が通れば `self.provisional` を更新する。
  - **作成 ID 引き継ぎ**：`created = prev_created.or(out.created)` および **`created_input = prev_created_input.or(out.created_input)`** の両方を引き継ぐ。
  - **`merge` 禁止**：`provisional.merge` は常に **`None`** 固定（`commit_preview(CommitMode::Step)` 専用とし、別操作の `Merge` と誤合体しない）。
  - `out.snap.same_content(self.head())` なら仮値を消して `head_rev` を返し、エラー時は状態無変更。E33 参照モデルテストへランダム編集列検証を追加する。
- **ドラッグ 1 本の通信フロー（`Step::PaintStream` / `CommitPreview` / `CancelPreview`）と割り込み打切り**：
  - チャンク 1 は対象に有効末尾 `paint.actions` があれば `preview_continue_if(AppendItems)`、なければ `preview_continue_if(AddNode / InsertSubgraph)` で新規ノード `N` を仮挿入する。
  - チャンク 2..K（`rAF`・単一 in-flight・滞留点は 1 チャンクへ合流）は `preview_continue_if(AppendItems { node: N, ... })` を送り、`AppendLog` 共有・`NodeChange::Appended`・`Op::apply_appended`・24MP 段 2 の `SEAM_NODE::downscale_changed` により触れた数タイルのみ更新・配信する。
  - `pointerup` 時は残余点フラッシュ後に `commit_preview(CommitMode::Step)` で 1 Undo 手として 0 ms 確定する。
  - ドラッグ中に `Esc`・`pointercancel`・`Undo`/`Redo`・`SetParam`・ツール切替・`Close` が割り込んだ場合、フロントは **ストリーム世代番号（`streamGen`）を即座にインクリメントして後続チャンクを全破棄** し、`cancel_preview()` で `self.provisional` を 0 汚染破棄して `self.head()` へ戻してから割り込み操作を実行する。
- **`Reach`・`param_change`・`Preview`**：
  - `Op::reach`：`Fill | Smudge | Clone | Heal | BlurSharpen` を 1 つでも含めば **`Reach::Global`**、それ以外（`Stroke | SoftStroke | Gradient | DodgeBurn | Sponge` のみ）なら **`Reach::Same`**。
  - `Op::param_change`（E31 保守性）：変更された `SoftStroke` / `Retouch` は既存 `STROKE_PIECES = 32` 区間分割の `stroke_bounds`（各区間を `size/2 + 2` 拡張）の和集合、`Gradient` は `Area::whole_frame(frame)`。末尾未変更列（`tail`）に非局所動作（`Fill | Smudge | Clone | Heal | BlurSharpen`）が変更済みフレーム上に残る場合は `Area::whole_frame(frame)` へ保守拡大する。
  - `Op::preview`：引き続き `Preview::FullOnly`（24MP 段 2 は `apply_appended` → `SEAM_NODE::downscale_changed` の変更タイルのみ再縮小）。

### 23.6 M22 レイヤー・M21 選択範囲との連携と境界（ADR-266 D5、段 4）

- **背景（`Input(0)`）への非破壊描画・修正（`ParsedTree.root_paint_node` 吸収、`root_input` 厳密分離）**：
  - `layers/tree.rs`（`find_root_entry` / `ParsedTree`）で、真の根 `true_root`（`Input(0)` または背景 `image.blank`）の直後に接続された単一入力 `paint.actions`（`P.inputs == [true_root]`）を **有効・無効を問わず** `root_paint_node: Option<NodeId>`（および `root_paint_enabled: bool`）として背景へ吸収する。背景の上に調整レイヤーや通過グループがあると `P` は複数箇所から参照される（`consumers[P] >= 2`）ため **`is_exclusive`（`consumers == 1`）条件は課さない**。無効化時も `ChainTarget::Root.entry` は `Node(P)` に保ち偽 `Adjustment (standalone)` 行への分裂・`MergeDown` 破壊・上流重複挿入を防ぎ、無効中の背景描画（`paint_on_background`）は明示エラーで安全拒否する。
  - `layerTransform.ts` が `layers.rootInput.from === 'node'` でレイヤー文書判定を行っているため、**`ParsedTree.root_input` は真の根（`Input(0)` または `image.blank`）のまま維持**し、`ChainTarget::Root.entry` は `root_paint_node.map(Node).unwrap_or(root_input)`、`export_psd.rs` の視覚エントリ（`root_effective_entry()`）は `root_paint_enabled` 時のみ `Node(P)`・無効時は `root_input` を参照する（独立 `Adjustment (standalone)` 行として出さず、`MoveLayer`・先頭挿入位置 0 も `root_paint_node` 下流へ限定、`export_psd.rs` では背景画素 1 枚として書き出す）。
  - 初回 `root_paint_node` 挿入時（`root_paint_node` が `None` かつ `Root.items` が非空）は **`Root.items[0]` の `entry_ports` 全体** を `true_root` から `Node(P)` へ繋ぎ替える。
  - `Step::Paint` / `Step::PaintStream` では、非レイヤー平坦文書（背骨末尾 `st.output` へ追記・追加）とレイヤー文書の背景ターゲット（`root_paint_node` へ追記・または `true_root` 直後へ挿入＋`Root.items[0].entry_ports` 繋ぎ替え）を明確に区別する。
- **`LayerKind::Image` への非破壊描画・再リサイズ整合**：
  - `layers/tree.rs` の `LayerKind::Image` 構築に `paint_node` を載せ、`paint_on_layer` / `paint_stream_on_layer` で `LayerKind::Pixel`・`LayerKind::Image`・背景（root）を許可する。`LayerKind::Image` では `image.resize`（あればその下流）の枝末尾へ `paint.actions` v2 を非破壊接続・追記する（原本 `Fixed` / `Primary` 無変更、PSD 書き出し自動反映）。
  - `LayerKind::Image` 描画後に再度 `SetLayerTransform` で拡大縮小した場合は、`LayerKind::Pixel` と同じく `paint.actions` 下流へ新規 `image.resize` を積む。
- **`shift_paint_actions` の座標逆写像規則**：
  - レイヤー累積オフセット `(ox, oy)` に対して、`Stroke.points`・`Fill.at`（`-ox, -oy`）、`SoftStroke.points`・`Gradient.{start, end}`・`Retouch.points`・`Retouch.prev_dab`（`-ox * 256, -oy * 256`、`fixed_coord_ok` 検査つき）のみを逆写像し、**相対ベクトル `delta`（`Clone.delta`・`Heal::Source.delta`）は絶対にシフトしない**。
- **サンプル元と選択範囲クリップの境界（案 SB-1 + SC-2）**：
  - サンプル元は対象レイヤー単体とする（背景・`LayerKind::Image` 直接非破壊レタッチにより写真本体をそのまま修正でき、下層背骨へのダイヤモンド依存による並べ替え時の結果変質を避ける）。
  - `paint.actions` は 1 入力のまま純粋維持する（第 2 入力 `mask` ポート案 SC-1 には `Op::apply_appended` 署名・`Preview::FullOnly` の `plan_level` `full_set` 親背骨汚染・`layers/tree.rs` 単一入力鎖前提・`doc.rs`/`backboneUnits.ts` 拡張の 4 重構造衝突があるため不採用）。選択範囲内の塗り・消し・部分補正は既存の M21 選択アクション帯と M22 レイヤーマスクを用いる。

### 23.7 画面設計・NFR-12 目標・24MP 実測・構造化ファズ（段 5〜段 7）

- **画面設計（`docs/design.md` §3.1・§4・§6、`docs/design/mockups/ImageBrushRetouch.html`）**：
  - 左端縦ガラスツールレールを 12 枠・区切り 2 本・実高 `462px`（`minHeight: 600pt` 非衝突）へ拡張し、下部カプセルへ `［詳細 ▾］`・グラデーションストップ編集・`960×600` 狭幅非衝突規則、キャンバスへ実寸ブラシ円カーソル（＋内側硬さ破線）とソース十字 `+` プレビュー、ショートカットへ `[`/`]` 適応刻み・`⇧[`/`⇧]` 硬さ ±10%・`⌥+クリック` ソース指定を追加する。
- **NFR-12 実測（`crates/kura-devtools/src/bench_edit/editor.rs`、ADR-266 D7）**：
  - 既存のハード筆 8 ms・全面 Fill 30 ms を維持したまま、6 ケース（`soft-stroke-4096-32px` ≤ 15ms、`soft-stroke-24mp-64px` ≤ 25ms、`gradient-4096` ≤ 25ms、`retouch-chunk-4096-32px` ≤ 25ms、`retouch-chunk-24mp-64px` ≤ 25ms、`heal-spot-24mp-64px` ≤ 40ms；3 スレッド静穏回 p95・NFR-16 同時判定、修復直径 128px は参考記録）を追加・実測する。
- **24MP `mem_smoke` と構造化ファズ `m23_args`**：
  - `crates/kura-devtools/src/mem_smoke.rs` に 24MP 柔らかい筆・修復ブラシケース（4 GiB 予算内＆狭予算 128 MiB `Limit` 安全拒否）を追加し、構造化ファズ `m23_args`（全 M23 動作 × 極端座標 × チャンク分割 E21 × Poisson 透明／孤立島境界 × `preview_continue_if`）を新設するとともに `document`/`doc_parts`/`recipe` へ v2 種を追加して長時間リリースファズで異常 0 件を確認する。

### 23.8 段ごとの進め方と受け入れテスト対応（E76〜E80）

| 段 | 内容 | 主な受け入れテスト・確認 |
|---|---|---|
| 段 1 | `paint.actions` v2 基盤・`Op::migrate(1)`・`Op::numeric_for(p)`・柔らかい筆／柔らかい消しゴム（純整数ダブ配置・smoothstep・疎 `u16` 累積・整数 15 モード共有・4,096 ダブキャンセル）・TS `src/lib/paint.ts` `FixedPointList`＆仮描画・共有テストベクタ | **E76**・`v1.jsonl` 8 行不変・`v2.jsonl` 新設（`*`）・Rust⇔TS 共有ベクタ 1 ビット一致・E18/E21/E25/E31/E32 |
| 段 2 | グラデーション（線形・円形・角度・純 IEEE-754 四則 `math::atan2_approx`・`upper_bound` 多点ストップ 16bit 乗算済み補間・凍結 64×64 ブルーノイズ 1 回引き無偏 RPDF ディザ・タイル並列） | **E77**・純黒／純白／フラット色斑点 0%・E21/E25/E31/E32・1/3/16T 決定性・`v2.jsonl` 追記 |
| 段 3 | 修正の道具 6 種（指先・コピースタンプ・動的深さ V-cycle `f64` Poisson 修復［1ch 直列再利用 `work_bytes = bbox_area * 64`・面積上限 `1024²`・透明隣接 Neumann＆孤立島フォールバック］・覆い焼き／焼き込み・スポンジ・ぼかし／シャープ）＋ `EditSession::preview_continue_if` | **E78**・チャンク分割 E21 1 ビット一致・`Heal` 境界＆`TooLarge`・E33 ランダム編集列・E4/E31/E32・`v2.jsonl` 追記 |
| 段 4 | `kura-core` / IPC 統合（`Step::PaintStream`・背景 `root_paint_node` 吸収［`is_exclusive` 不課・`root_input` 維持・初回 `Root.items[0].entry_ports` 繋ぎ替え］＆`LayerKind::Image` 非破壊描画・`shift_paint_actions` `delta` 非シフト・`export_psd` 背景 1 枚書き出し・DTO & `bindings.ts` 同期） | **E79**・`Esc`/割り込み 0 汚染取消・1 手 Undo・PSD 往復・`unreferenced == 0`・狭予算 `Limit` |
| 段 5 | 画面前半：承認モック `ImageBrushRetouch.html` 準拠の左ツールレール 12 枠（`462px`）・実寸ブラシ円カーソル・Pulled String 手ぶれ補正・共有規則 TS 仮描画・グラデーションハンドル＆ストップ編集・`[`/`]` 適応刻み＆`⇧[`/`⇧]` 硬さ ±10% | フロント単体・結合テスト・共有ベクタ一致・JIS/US 非衝突・`typecheck`/`lint`/`format:check` |
| 段 6 | 画面後半：修正 6 種ストリーミング UI（単一 in-flight 合流・`streamGen` 割り込み打切り・`Esc` 中断・`pointerup` 1 手確定）・`⌥+クリック` ソース指定＆ソース十字追従・修復マスク仮描画・下部カプセル `［詳細 ▾］`（`1280pt`/`960pt` 非衝突）・背景ターゲット選択＆不透明背景消しゴム無効案内 | フロント結合テスト・ストリーミング合流／割り込み中断・`1280pt`/`960pt` 収まり・全フロント検証 |
| 段 7 | NFR-12 拡張 6 ケース実測（`bench_edit/editor.rs`）・NFR-16 照合・24MP `mem_smoke`・構造化ファズ `m23_args` 新設＆長時間ファズ・`docs/` & `README.md` 締め | **E80**・NFR-12 全達成・NFR-16 全一致・NFR-17 `mem_smoke`・ファズ 0 件・`/verify` 全通過 |

### 23.9 段ごとの実装記録

- **段 1（2026-12-21）**：
  - 純整数 15 合成モードの共有化（`crates/kura-engine/src/imaging/blend_w3c.rs`・`ops/layer/blend.rs`）：W3C Compositing 1 準拠の整数 15 モード（`SoftBlendMode`）・`round_div`・Straight Alpha `source-over` 合成（RGBA / Gray / GrayA の 8/16 ビット整数）を `imaging::blend_w3c` へ抽出し、`layer.blend` v2 と柔らかい筆の双方から同一関数を呼ぶ構成とした（`imaging/blend.rs`［Aseprite］は分離温存、`goldens/layer.blend/{v1,v2}.jsonl` は 1 ビット完全一致）。
  - 純整数柔らかい筆／柔らかい消しゴム（`crates/kura-engine/src/paint/soft_brush.rs`・`paint/mod.rs`）：`PaintAction::SoftStroke`・`SoftTool::{Brush, Eraser}`・`SoftBrush`（`size: 1..=512`, `hardness: 0..=100`, `spacing: 1..=500`）を実装。`FixedPointList`（`1/256 px`・`±2^31·256`・262,144 頂点上限）、`dab_step`（最小 `64`）、`u128::isqrt`＋`div_round_half_even` の純整数ダブ配置（`carry_rem`／`skip_first`・0 ダブ線分の `rem` 繰り越し・4,096 ダブごと `mon.canceled()` 検査）、純整数 3 次 smoothstep カバレッジ（`size=1`・`hardness=100` 1px AA 縁＆`99→100` 連続性・円形 `d2` 高速経路）、疎 `BTreeMap<(u32, u32), Vec<u16>>` 累積マスク `acc` による流量ビルドアップ＋不透明度 1 回合成、9 タイル以上の並列化、柔らかい消しゴムの透明化画素 `[0,0,0,0]` 正規化＆`Tile::Zero` 再圧縮、ダブ単価下限 `max((size+2)^2, 64)` の手間・`work_bytes` 見積もりを実装。
  - `paint.actions` v1 → v2 移行とコア追従（`crates/kura-engine/src/ops/paint/actions.rs`・`crates/kura-core/src/edit/editor/layers/ops.rs`・`src/ipc/bindings.ts`）：`Actions::VERSION = 2`・`Signature::numeric = Numeric::Float`・`Op::numeric_for(p)`（段 1 全動作 `Numeric::Exact`）・`Op::migrate(1)`（v1 の `"stroke"`/`"fill"` のみ移行、`"softStroke"`・未知キー・未知種別は `UnknownVersion` 拒否）・`action_area` の `SoftStroke` 32 分割矩形化を実装。既存の `goldens/paint.actions/v1.jsonl`（8 行）は無変更で 1 ビット互換を維持し、`goldens/paint.actions/v2.jsonl`（13 行、全行 `target: "*"`）を新設、`goldens-replay/replay.jsonl` へ `paint-actions-v2-soft-stroke` を追記。`kura-core` の `shift_paint_actions` へ `SoftStroke` 固定小数点逆写像（`(-ox * 256, -oy * 256)`）を追加し、`src/ipc/bindings.ts` を同期した。
  - TypeScript 共有規則と 1 ビット一致テストベクタ（`src/lib/paint.ts`・`src/lib/paint.test.ts`・`crates/kura-engine/tests/paint_vectors.rs`）：`packFixedPoints`/`unpackFixedPoints`・`PulledStringStabilizer`/`stabilizePulledString`・`softBrushStep`/`softBrushRadii`/`softStrokeDabs`/`dabCoverage`・`blendChannelInt8`/`compositeOverInt8`/`applySoftStrokeRgba8` を実装し、新規共有ベクタ 4 ファイル（`fixed-points-{valid,invalid}.json`・`soft-dabs.json`・`soft-strokes.json`）で Rust ⇔ TS 1 ビット完全一致を検証した。
  - 受け入れテスト：`crates/kura-engine/tests/m23_stage1.rs`（E76-1〜E76-6：v1 移行＆拒否＆セッション自動昇格、`numeric_for`・1px AA・`size=1`・`flow=1%` ビルドアップ・`opacity` 上限、`MAX_PAINT_WORK` DoS・4,096 ダブ途中キャンセル・`work_bytes` 超過ゼロ、全 15 合成モード vs `layer.blend` v2 1 ビット一致＆全 9 画素形式＆引数境界、柔らかい消しゴム正規化＆`Tile::Zero` 再圧縮、E18 1/3/16T・E21 `apply == apply_appended`・E31 `render_view`・E32 `plan_level(2)`）、`kura-core` `layer_tests::m23_stage1_soft_stroke_on_offset_pixel_layer_shifts_fixed_points`、`src/lib/paint.test.ts`（84 ケース）を追加して全通過を確認。
- **段 2（2026-12-21）**：
  - `math::atan2`・`math::atan2_approx` と凍結 64×64 ブルーノイズ表（`crates/kura-engine/src/math.rs`・`paint/blue_noise.rs`）：`libm::atan2` ラッパ＋`frozen_atan2_bits` に加え、Rust（arm64/x86_64）と TypeScript（V8/WebKit JSC）で 1 ビット完全一致しつつ 4096² 角度グラデーションを高速化する純 IEEE-754 `f64` 四則近似 `atan2_approx`（八分円還元＋`[5/4]` 斉次有理式・`mul_add`/`libm` 不使用・最大誤差 `< 3e-7 rad`・軸／45°／符号付きゼロ／極端スケール／Inf／NaN 検証）を追加。64×64 トーラス境界の標準 Void-and-Cluster 法（$\sigma = 1.9$）で事前生成した静的 4 KiB 表 `BLUE_NOISE_64` を凍結し、全 256 値の厳密 16 回一様ヒストグラム・低密度 256 点の非凝集（`min_d2 = 5`）・2 次元トーラス DFT 放射スペクトル（低周波 $r \le 8$: `0.0002`、高周波 $r \ge 20$: `1.3353`、比 `5,563×`）を単体テストで強制検証した。
  - `PaintAction::Gradient` と高速・1 ビット厳密実装（`crates/kura-engine/src/paint/gradient.rs`・`paint/mod.rs`・`ops/paint/actions.rs`）：`GradientKind::{Linear, Radial, Angular}`・`GradientStop`（2〜32 点非減少 `pos`、`[u8; 4]`）・`dither: bool`（既定 `true`）を実装。線形（`i128`／`u64` 1 ビット厳密乗算逆数除算 `FastDivU64`）、円形（`u128::isqrt`・外周定数タイル短絡 `constant_tile_t`・$r \le 2^{26}, |px|,|py| \le 2^{25}$ で数学的に 1 ビット厳密一致する純 `f64` NEON `fsqrt+floor+fdiv+frintn` 2 段分離経路＋`fast_isqrt_u64` フォールバック）、角度（純 IEEE-754 四則 `atan2_approx_finite`・`compute_angular_row_nonzero` 2 段分離 NEON 経路）の 3 種、端クランプ＋`upper_bound` 3 点同位置ハードステップ対応の 16 ビット乗算済み補間（$a_{16} = 0 \implies [0,0,0,0]$ 正規化）、512×512 以上の大画像向け 512 KiB 固定長失敗可能確保 LUT（`gradient_work_bytes` へ厳密計上）、RGB 輝度相関・アルファ非ディザの 64×64 RPDF ディザ、`imaging::blend_w3c` 整数 15 合成モード、`Raster::update_tiles` タイル並列＋ゼロアルファ定数タイルスキップ＋`apply_gradient` 直接呼出引数検証を実装。4096² RGBA8・3 スレッド・3 ストップディザ有りの `--release` 実測（ウォームアップ 2 回＋15 回×4 試行）は **線形 `p50 = 8.12–8.28 ms / p95 = 11.75–12.86 ms`、円形 `p50 = 9.46–9.63 ms / p95 = 10.33–14.05 ms`、角度 `p50 = 15.40–16.03 ms / p95 = 16.92–22.46 ms`**（3 種すべて NFR-12 目標 `≤ 25 ms` を達成）。
  - 版移行・`numeric_for`・コア追従・ゴールデン追記（`ops/paint/actions.rs`・`kura-core/src/edit/editor/layers/ops.rs`・`goldens/paint.actions/v2.jsonl`）：`Op::migrate(1)` での v1 `"gradient"` 拒否（`UnknownVersion`）、`Op::numeric_for(p)` での `Angular` のみ `Numeric::Float`・`Linear`/`Radial` `Numeric::Exact` 分離、`action_area` の `Area::whole_frame(frame)`、`kura-core` `shift_paint_actions` の `start`/`end` 固定小数点逆写像を追加。`goldens/paint.actions/v2.jsonl` へ 4 行追記（`Linear`/`Radial` 3 行は `target: "*"`、`Angular` 1 行は `target: "aarch64-macos"`、既存 13 行と `v1.jsonl` 8 行は完全無変更）。
  - TypeScript 共有規則と 1 ビット一致テストベクタ（`src/lib/paint.ts`・`src/lib/paint.test.ts`・`crates/kura-engine/tests/paint_vectors.rs`・`tests/vectors/paint/gradients.json`）：`BLUE_NOISE_64`（全 4,096 バイト一致）・`atan2Approx`（Rust `math::atan2_approx` と 1 ビット同一）・`gradientPosition`・`sampleGradientStop16`・`dither16To8`・`applyGradientRgba8` を実装し、新規共有ベクタ `gradients.json` で線形・円形・角度 3 種すべての Rust ⇔ TS 1 ビット完全一致を検証（99 ケース全通過）。
  - 受け入れテスト：`crates/kura-engine/tests/m23_stage2.rs`（E77-1〜E77-6：v1 拒否・`dither` 既定 `true`・`numeric_for` 分離、3 種位置＆縮退＆遠方 `u128`＆`-π/+π` 連続、2〜32 点・端クランプ・3 点同位置ハードステップ・透明黒フリンジ防止・`Tile::Zero` 維持、純黒／純白／フラット色 0% 斑点・正中間 50.0% 無偏・RGB 輝度相関・アルファ非ディザ・バンディング抑制、全 9 形式・全 15 合成モード vs `layer.blend` v2 1 ビット一致・トリム `Frames` キャンバス座標、E18 1/3/16T・E21 `apply == apply_appended`・E25 `MAX_PAINT_WORK`＆途中キャンセル・`Actions::work_bytes` 閾値 512² 前後検証・E31 `render_view`・E32 `plan_level(2)`）、`paint::gradient::tests`（`d2 < 2^52` 無補正 `fsqrt`＋`r <= 2^26` 厳密 `fdiv`・3 種 LUT 高速経路一致・`apply_gradient` 直接呼出不正引数拒否）、`kura-core` `layer_tests::m23_stage2_gradient_on_offset_pixel_layer_shifts_endpoints`、`src/lib/paint.test.ts` を追加して全通過を確認。
- **段 3（2026-12-21）**：
  - 下の画素を読む修正 6 種（`crates/kura-engine/src/paint/retouch.rs`・`paint/heal.rs`・`paint/mod.rs`）：`PaintAction::Retouch`（`kind: RetouchKind`・`brush: SoftBrush`・`points: FixedPointList`・`carry_rem`・`skip_first`・`prev_dab`・`frame`）および `check_retouch` 厳密検証（`!skip_first` 時の `carry_rem == 0 && prev_dab.is_none()`、`skip_first` 時の `Smudge` のみ `prev_dab.is_some()`・`Heal` 拒否、`Indexed8` 全拒否、`Sponge` の `Gray*` 拒否）を実装。
    - 純整数 5 種（`retouch.rs`）：指先（Model S1・書込前スナップショット純整数乗算済みバイリニア・`prev_dab`＋0 ダブチャンク引き継ぎ・`compact_tile`）、コピースタンプ（書込前スナップショット純整数乗算済みバイリニア・`cov * flow` 逐次ビルドアップ・画像外無描画・`SoftBlendMode` 15 種・`compact_tile`）、覆い焼き／焼き込み（純整数 16 ビット 3 帯域重み・アルファ保存・ゼロタイル短絡）、スポンジ（Rec.709 整数輝度・`i64` ゼロ方向切り捨て除算・アルファ保存）、ぼかし／シャープ（書込前 $(w+4)\times(h+4)$ スナップショット・分離 5×5 ガウス `[1,4,6,4,1]/16` 行リングバッファ・乗算済み安全・アルファ保存）。
    - 修復ブラシ（`heal.rs`）：動的深さ V-cycle（最粗格子 `max(w, h) <= 8`・最大 7 段・2 サイクル・前後 Red-Black Gauss-Seidel SOR $\omega = 1.1$ 各 4 回・最粗 32 回・非一様ノード間引きの閉形式物理 $-\Delta$ 重み［補助配列 0 バイト］・粗化時の近傍 Dirichlet 昇格＋固定順 `Vec<u32>` BFS による純 Neumann 粗成分剪定・点列ヒープ複製ゼロ・純 IEEE-754 `f64` 四則のみ・`libm`/`mul_add`/`HashMap` 不使用・1 チャンネル直列再利用・全確保 `try_reserve_exact`・`work_bytes = bbox_area * 64`・`MAX_HEAL_BBOX_AREA = 1_048_576`）。スポット 8 方位非重複不透明限定 4 px 帯域有理数 SSD 探索（帯域走査も 32 行ごとキャンセル検査）＋Laplace フォールバック、透明隣接 Neumann 境界（黒フリンジ 0）＋固定順 `Vec` BFS 孤立島直接 $g$ コピー（$g$ 透明／Laplace 時は無変更）フォールバックを実装。
  - `paint.actions` v2 統合・`EditSession::preview_continue_if`・コア追従（`ops/paint/actions.rs`・`session/mod.rs`・`kura-core/src/edit/editor/layers/ops.rs`・`goldens/paint.actions/v2.jsonl`）：`Op::migrate(1)` での v1 `"retouch"` 拒否（`UnknownVersion`）、`Op::numeric_for`（`Heal` のみ `Float`・他 5 種 `Exact`）、`Op::reach`（`Fill | Smudge | Clone | Heal | BlurSharpen` は `Global`・他は `Same`）、`Op::param_change`（追記タイト矩形 vs 末尾非局所動作残存時の `Area::whole_frame` 保守拡大）、`Target::check` の `MAX_HEAL_BBOX_AREA` `TooLarge` 事前検査を実装。`EditSession::preview_continue_if`／`preview_continue`（`created`/`created_input` 引き継ぎ・同一仮列内削除 ID 除外・`provisional.merge = None` 固定・`same_content(head)` 時の仮値消去＆`head_rev` 返却・エラー時無変更）と `kura-core` `shift_paint_actions`（`points`/`prev_dab` 逆写像・`Clone.delta`/`Heal::Source.delta` 非シフト）を追加。`goldens/paint.actions/v2.jsonl` へ 3 行追記（純整数 2 行 `target: "*"`、`Heal` 1 行 `target: "aarch64-macos"`、既存 17 行と `v1.jsonl` 8 行は 1 ビット無変更）。
  - 受け入れテスト・予備実測：`crates/kura-engine/tests/m23_stage3.rs`（E78-1〜E78-5：v1 拒否＆厳密検証＆`numeric_for`/`reach`、純整数 5 種効果＆乗算済み安全＆全形式＆トリム `Frames`、ストリーミング 5 種の 0 ダブ微小区間入り 4 分割チャンク E21 1 ビット一致、修復ブラシの Poisson 無縫合・33×33／257×257 四角ブラシ収束・64×64 奇数座標 Dirichlet／14px 狭ネック切り抜き回帰・画像外 0B＆トリム非ゼロ offset・スポット 8 方位透明除外＆Laplace・Neumann 切り抜き端・孤立島直接コピー＆無変更・16bit・`1500×20` 通過 vs 大面積 `TooLarge`・`work_bytes`・途中キャンセル、1/3/16T 決定性・E4 レシピ・E31 `param_change` 追記／末尾非局所拡大・E32 24MP 段 2 `downscale_changed`・`preview_continue_if` 結合）、`tests/session.rs`（E33 ランダム参照モデルへ `preview_continue` 統合＋不変条件単体テスト）、`kura-core` `layer_tests::m23_stage3_retouch_on_offset_pixel_layer_shifts_points_and_prev_dab_but_not_delta` を追加し全通過。`--release` 3 スレッド予備実測（`bench_retouch_nfr12`、ウォームアップ 2 回＋10 回）：`retouch-chunk-4096-32px` 5 種 `p95 = 0.21–0.38 ms`（目標 ≤ 25 ms）、`retouch-chunk-24mp-64px + 段 2` 5 種 `p95 = 9.63–10.53 ms`（目標 ≤ 25 ms）、`heal-24mp-64px + 段 2` `spot p95 = 12.86 ms` / `source p95 = 12.66 ms`（目標 ≤ 40 ms）をすべて達成。
- **段 4（2026-12-21）**：
  - 背景 `root_paint_node` 吸収・`root_input` 厳密分離・`LayerKind::Image` 非破壊描画（`crates/kura-core/src/edit/editor/layers/{mod,tree,ops}.rs`・`crates/kura-core/src/edit/export_psd.rs`）：`ParsedTree` へ `root_paint_node: Option<NodeId>` と `root_paint_enabled: bool`、`LayerTree` へ `root_paint_node` と `root_has_alpha: bool` を追加。真の根 `root_input`（`Input(0)` または展開済み PSD の 0 入力 `image.blank`）は厳密に維持しつつ、直後の単一入力 `paint.actions` を有効・無効を問わず `is_exclusive` 不課で背景へ吸収し（上層に調整レイヤー・通過グループがある `consumers >= 2` 構成も正常認識、無効化時も `ChainTarget::Root.entry` を `Node(P)` 維持して偽調整行分裂・`MergeDown` 破壊を防止しつつ背景描画は明示エラー拒否）、`export_psd.rs`（`estimate_rle_headroom`・`emit_parsed_tree`）は有効時のみ `Node(P)`・無効時は `root_input` を返す `ParsedTree::root_effective_entry()` を参照する構成とした。初回 `root_paint_node` 挿入時は `extract_unit` で `Root.items[0]` の `entry_ports` 全体のみを `Node(P)` へ繋ぎ替え（内容枝の `Input` 参照は非接触）、下流幾何操作を `ensure_downstream_identity` / `ensure_downstream_identity_including` で拒否する。`LayerKind::Image` にも `paint_node` を載せ、枝末尾（`image.resize` 下流）への非破壊描画と描画後再リサイズ（`paint.actions` 下流への新規 `image.resize` 挿入）を解放した。
  - ストリーミング描画 `Step::PaintStream`・`ActivePaintStream` 追跡・統合 `PaintTarget`・IPC / `bindings.ts` / `docs/architecture.md` 同期（`crates/kura-core/src/edit/editor/{mod,selection}.rs`・`src-tauri/src/commands/edit.rs`・`src/ipc/{bindings,edit}.ts`・`docs/architecture.md`）：`PaintTarget::{BackboneTail, Background, Layer(NodeId)}` と `Step::PaintStream` を導入し、平坦文書（背骨末尾）とレイヤー背景を明確分離した。`State.paint_stream: Option<ActivePaintStream>` により同一ターゲット・同一 `rev` の進行中ストリームのみ `current()`＋`preview_continue_checked` で継続し、無関係な未確定プレビューや別ターゲットの仮ストリームがある場合は `head()`＋`preview_checked` で新規開始して旧仮値の呑み込みを防止、さらに `Background` 初回ストリーム確定時の `StepOutcome.created` を補完。`unified_undo` / `unified_redo` 冒頭でも `st.paint_stream = None` と `cancel_preview()`＋`ensure_plan` を必ず実行して 0 汚染破棄を統一した。`paint_on_layer` では自身および全祖先の実効ロック・実効可視を検査し、`shift_paint_actions` は非ゼロ累積オフセット時のみ絶対座標（`points`・`prev_dab`・`start`/`end`）を逆写像して相対ベクトル `delta` は非シフト厳守。`src-tauri` に `EditPaintTargetDto`（`{}` 形 `deny_unknown_fields`）・`EditStepDto::PaintStream`・`EditLayerTreeDto.{rootPaintNode, rootHasAlpha}` を追加し、`EditStepDto::Paint` は旧 `targetLayer` と新 `target` の同時指定を `TryFrom` で `AppErrorCode::Invalid` 拒否、`bindings.ts`・`docs/architecture.md`・フロントテスト雛形を同期した。
  - 受け入れテスト（E79）：`crates/kura-core/src/edit/editor/paint_retouch_tests.rs`（9 テスト：`e79_1` 4 ターゲットのストリーム→`CancelPreview` 0 汚染→`CommitPreview(Step)` `drawn_nodes == 0` 確定・1 手 Undo/Redo・統合 Undo/Redo・E21 一致・`root_input` 分離・`root_has_alpha`・画像レイヤー描画後再リサイズ、`e79_2` 中間 `Superseded` チャンク越し `ChangedTiles` 和集合非欠落、`e79_3` ロック／非表示／祖先／種別／下流幾何／拡大縮小分離グループ／途中不正チャンク拒否、`e79_4` `MoveLayer(Root, 0)`・`AddPixelLayer(Root, Some(0))`・`DuplicateLayer` 0 B 共有・`export_psd` 背景 1 枚書き出し＆往復 1 ビット一致・展開済み PSD 背景描画・`MergeDown`・`FlattenLayers`・保存＆GC `unreferenced == 0`、`e79_5` 狭予算 16 MiB での巨大 `Heal` `Limit` 安全拒否＆復旧、`e79_6` 無効化 `root_paint_node` の偽調整行非分裂・`MergeDown`・背景描画拒否＆再有効化復帰・`export_psd` 整合、`e79_7` 履歴 0 件＆選択操作直後の `PaintStream` → `UnifiedUndo`/`UnifiedRedo` 0 汚染破棄、`e79_8` 未確定スライダー／別ターゲット残存時の `PaintStream` 非呑み込み＆`Background` 初回 `CommitPreview` `created` 一貫性、`e79_9` 平坦写真 `BackboneTail` 直後の初レイヤー追加での `root_paint_node` 自動吸収＆`Root.items[0]` が `ClippedBase`／マスク付き調整時の初回 `Background` 描画整合）および `kura-app` `commands::edit::tests::m23_stage4_paint_target_stream_and_layer_tree_dtos` を追加し全通過。
- **段 5（2026-12-21）**：画面前半（左ツールレール 12 枠・実寸ブラシ輪郭カーソル・柔らかい筆／消しゴム仮描画・グラデーション操作・下部カプセル＆ポップオーバー）を実装。
  - 左端縦ガラスツールレール 12 枠化（`ImageToolRail.tsx`・`Editor.module.css`・新設 11 SVG アイコン `src/components/icons/{SoftBrush,Gradient,SpotHeal,HealBrush,CloneStamp,Smudge,BlurDrop,Sharpen,Dodge,Burn,Sponge}Icon.tsx`）：幅 `44px`・実高 `462px`・区切り線 2 本・7 組ポップオーバー（修正ブラシは `質感`／`明暗・彩度` の 2 群区切り）、ドット絵／`Indexed8` は自動で `pen`・通常写真は `softBrush` 既定、`LayerSummary.format`・`LayerTree.root_format`（`kura-core`／`commands/edit.rs`／`bindings.ts` 拡張）を介したターゲット別画素形式判定（`Indexed8`・`Gray*`・不透明背景／不透明 `Image` レイヤーの無効化・日本語案内・自動退避、および `Gray*` 対象への有彩色事前拒否・`虹` プリセット無効化）、複数コマ無効化、WAI-ARIA とキーボード操作（`ArrowRight`/`ArrowDown`/`Space`/`Home`/`End`/`Escape`/`ArrowLeft`・無効項目スキップ）を実装。
  - ショートカット厳密 3 分岐（`imageKeys.ts`・`toolStore.ts`）：M23 全道具キー（`B`/`⇧B`・`E`［不透明対象時の不可通知統一］・`G`/`⇧G`・`J`/`⇧J`・`S`・`R`/`⇧R`・`O`/`⇧O`）、JIS/US 安全な `[`/`]` 適応サイズ刻み（`1..10: ±1, 10..30: ±2, 30..100: ±5, 100..250: ±10, 250..512: ±25`）・`⇧[`/`⇧]` 硬さ ±10%（ドット絵ペン・ドット消しゴム・筆で選ぶは ±1 / ±10、非ブラシ道具は背後プレイヤーへ漏らさず無反応）、`⌥` 一時スポイト対象整理、進行中ストローク／グラデーションの `Esc`・道具切替キャンセルを実装。
  - 実寸ブラシ輪郭カーソル＆柔らかい筆／グラデーションライブ仮描画（`BrushCursorOverlay.tsx`・`GradientOverlay.tsx`・`stroke.ts`・`canvasController.ts`・`drawScene.ts`・`imageStore.ts`・`layerTransform.ts`・`EditorCanvas.tsx`）：`pointer-events: none` 軽量 SVG の 2 重輪郭（ポインタ未進入時はクロスヘア維持）＋`softBrushRadii` 共有の内側核 `R_in` 破線＋`< 6px` クロスヘア＋Pulled String ひもガイド、`PulledStringStabilizer`（単クリック 1 ダブ保証＋`⇧+クリック` 直線引き時の `reset` 同期）＋疎な `256×256` `Uint16Array` 累積マスク仮描画＋レイヤー文書非破壊 `eraseGuide`＋整数 15 合成モード（Canvas2D 11 種＋`compositeOverInt8` 4 種）、グラデーションドラッグ（`⇧` 45° スナップ＋共有 `applyGradientRgba8` オフスクリーン仮描画＋`OverlayTracker` 無点滅引き渡し・`push` 失敗時 `dropPendingOverlay` 即時破棄）および `EditPaintTargetDto`（背景・画素・画像レイヤー）ルーティングを実装。
  - 下部カプセル＆ポップオーバー＆狭窓 `960×600` 退避（`ToolSettings.tsx`・`BrushDetailPopover.tsx`・`GradientStopPopover.tsx`・`Segmented.tsx`・`Editor.module.css`・`src/i18n/ja.ts`）：全 M23 道具の下部カプセル（柔らかい／ドット両消しゴムとも副設定を `［詳細 ▾］` へ収め `1280pt` 1 行収容）、`［詳細 ▾］` ダイアログ、`GradientStopPopover`（安定ストップ `id` による DOM 非破壊ドラッグ／入力・`window` リスナ確実解放・`2..=32` 点・削除下限 2・順序込み鏡像反転・3 プリセット・バブル相 `Escape` による内部 `NumberInput` 取消優先）、`ResizeObserver` 動的 `--capsule-dodge-bottom` と `@media (max-width: 1120px)` での `.capsule`／`.floatingEditor`／`.opening` 非衝突規則を実装（トークン外の色直書きゼロ）。
  - フロントテスト：`src/features/editor/image/stroke.test.ts`（M23 7 本追加：増分ダブ 1 ビット一致・Pulled String 単クリック 1 ダブ保証・`⇧+クリック` 直線継続ドラッグ・`dropPending`・`eraseGuide`・45° スナップ・v2 JSON＆`OverlayTracker`）および `src/features/editor/image/ImageBrushAndGradientStage5.test.tsx`（15 本：12 枠／7 組・形式別／レイヤー別無効化・自動既定・`[`/`]` 3 分岐・実寸ブラシカーソル・柔らかい筆＆グラデーション送信／キャンセル・`push` 失敗破棄・`Gray*` 有彩色事前拒否・`drawScene` 15 合成＆非二重シフト・下部カプセル＆`［詳細 ▾］`＆`GradientStopPopover` DOM 安定性・リスナ解放・ポップオーバー開中キー遮断・狭窓 `--capsule-dodge-bottom` 動的同期）を追加し、既存テストを M23 仕様へ同期。
- **段 6（2026-12-21）**：画面後半（修正 6 種ストリーミング UI・`⌥+クリック` ソース指定・修復赤マスク仮描画・下部カプセル＆`［詳細 ▾］` ソース状態・右パネル最下部「背景」ターゲット行・`OpsPanel` v2 要約）を実装。
  - 修正ストリーミング 5 種と E21 厳密チャンク引き継ぎ（`src/features/editor/image/retouchStream.ts`・`imageStore.ts`・`editorStore.ts`・`EditorCanvas.tsx`・`imageKeys.ts`）：`RetouchStreamBuilder` により `1/256 px` 入力点を `PulledStringStabilizer`（単クリック `[P_0]` 保証）へ通し、`softStrokeDabs`（エンジン `for_each_dab` 1 ビット同一）でチャンク境界の `carryRem`・`skipFirst`・（`smudge` 専用の）`prevDab` を厳密追跡（0 ダブ発火の微小区間でも直前 `prevDab` を上書きせず維持、非 `smudge` では `prevDab` フィールド自体を未出力）。単一 in-flight 合流により飛行中の複数 `pointermove` を 1 つの `EditStepDto::PaintStream` へ合流し、`QueuedStep.tag` へ明示的な識別タグ `ImageStepTag`（`{ kind: 'retouchStream', gen, phase: 'chunk' | 'finish' }`）を付与して `sent`／`settle`／`onRejected`／`onFailed` を `(req.seq, gen, phase)` で厳密照合する。先行チャンク飛行中の `pointerup` では `finishing` 待機状態へ移し、`finishingRetouch` および保留排出中は単一の到着順 FIFO 保留ゲート（`EditorAdapter.deferSteps` / `hasDeferredSteps` / `deferredPushCount`・`StepSendOptions.bypassGate`・`ctx.syncPending()`）で `finishingRetouch` 自身の確定／エラー掃除以外の全 `send`・`push` 要求を別バッチで保留する（`busy()` も `finishingRetouch` 完了まで `true`、`pointerup` 直後の `!finishSent` 中から `pendingSteps = true` を即時維持し `applyResult` 末尾で再計算、`selectCreated` は `onRejected`／`settle` より前に消費確定、保留中の `startCrop` は専用 `{ kind: 'cropPreview', gen }` タグで自身の応答・拒否のみ照合し送信前 `cancelCrop` は未送出バッチを直接除去）。先行チャンクの正常 `settle` 完了後に `[tail?, commitPreview(step)]` を単独送出し、確定後に保留 FIFO バッチ群と後続 2 筆目を到着順へ順次排出（`pointerup` 済みストロークの消失・無関係プレビュー混載を根絶）；先行拒否／末尾 `finish` 拒否／`onFailed` 時は `tail`・`commitPreview` を破棄し、既反映チャンクありまたは `finish` 失敗時は保留 FIFO の**先頭**へ `cancelPreview` を差し込んで後続バッチより先に Rust 側 `provisional` を 100% 掃除、`dispose()` 時は未送信 `overlay` タグ付き保留バッチも `dropPendingOverlay` で解放する。`EditorAdapterContext.send` はキュー投入成否 `boolean` を返し `false` 時の `inFlight` 永久ロックを防止、さらにアクティブドラッグ中／終了待機中の `retouchStream` を `adapter.busy()` に含めてドラッグ中 `⌘Z` による前確定手の誤 Undo を防ぎ（中断は `Escape`・`pointercancel`・ツール切替・レイヤー切替で 0 汚染取消）、`isDocStep` で `paintStream` を非文書手として `pendingSteps` 汚染を防止した。
  - 修復ブラシ赤マスク 60fps 仮描画と単一確定（`retouchStream.ts`・`canvasController.ts`・`imageStore.ts`・`EditorCanvas.tsx`）：`resolveHealMaskRgba`（`selectionDraw::resolveSelectionColors` 共用による `tokens.css` `--mask-overlay` の実行時解決、色ハードコード 0）・`HealStrokeBuilder`・`createHealMaskOverlay`（`pixelLayerPaintBounds` クリップ）によりドラッグ中 60fps 赤マスク仮描画を行い、`pointerup` で `OverlayTracker` 引き渡し＋非ストリーミング単一 `EditStepDto::Paint`（`skipFirst: false`・`carryRem: 0`・`prevDab` なし）を確定。`Escape`／`pointercancel`／ツール切替時は 0 汚染消去、`push === false`・`TooLarge` 拒否・IPC 失敗時は仮オーバーレイを即破棄する。
  - `⌥+クリック` ソース指定とソース十字 `+` ライブ追従（`imageStore.ts`・`imageKeys.ts`・`EditorCanvas.tsx`・`BrushCursorOverlay.tsx`・`ToolSettings.tsx`・`BrushDetailPopover.tsx`）：`cloneStamp`／`healBrush` で `Alt` 押下時は一時スポイトへ切り替えず `sourcePickMode`（案内バナー＋ソース指定十字）とし、`⌥+クリック` で `1/256 px` 座標を記録して未指定ドラッグ時はトースト案内で事前ブロック。`CloneStampGroup` のソース状態は `docs/design.md` L175 および承認モックどおり `［詳細 ▾］` ポップオーバー内のみへ集約して主バー幅を `≤ 360px` に収め、`HealGroup(healBrush)` の `.sourceBadge` は `flex: 0 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis;` で `1280×800`＋選択 `［覆い］(Q)` 同時表示でも溢れを防止した。`cloneAligned` ON（既定）時は初筆で `delta = S - D_0` をロックして 2 筆目以降も維持（初筆中断／失敗時は `delta` を復元）、OFF 時は毎筆再計算。`BrushCursorOverlay` に 2 重輪郭（`--selection-stroke-dark` / `--selection-stroke-light`＋`--accent` リング）のソース十字 `+` を描画し、ドラッグ中および `aligned` 確定後のホバー中に `delta` 連動でリアルタイム追従する。
  - 右パネル最下部「背景」ターゲット行・`OpsPanel` v2 要約・CSS トークン統一（`ImageLayersPanel.tsx`・`layerTree.ts`・`layerTransform.ts`・`opsCatalog.ts`・`OpsPanel.tsx`・`editorStore.ts`・`Editor.module.css`・`src/i18n/ja.ts`）：レイヤー文書時に最下部へ非ドラッグ・非削除のクリック可能な「背景」ターゲット行（`data-layer-background="true"`、不透明タグ `.layerBgTag` 余白トークン統一・形式メタ表示）を設け、`resolveSelectedLayerId` の `preserveBackground` で描画・ストリーミング応答後も背景選択を維持、`selectAdjacentLayer` の `↑`/`↓` 遷移列末尾へ背景行を含め（最背面 ⇔ 背景、背景＋`↓` でワープせず停止）、背景明示選択中のレイヤー追加は背景直上（`at: 0`）へ挿入する。`opsCatalog::valueSummary` に `strokes` 種別を追加し、`NO_RESET_OPS`・`resetNodeParams` へ `paint.actions` を加えて `softStroke`・`gradient`・`retouch` を含む `paint.actions` v2 ノードが `OpsPanel` で自然な日本語要約・件数表示（`undefined`・例外・破壊的リセットボタンなし）となることを保証した。
  - フロントテスト：`src/features/editor/image/stroke.test.ts` に段 6 単体テスト 3 本（`RetouchStreamBuilder` 0 ダブ微小区間越し E21 1 ビット一致・非 `smudge` `prevDab` 非出力・`resolveHealMaskRgba` 実行時解決＆`HealStrokeBuilder` 赤マスククリップ＆単一確定）を追加し、新規結合テスト `src/features/editor/image/ImageRetouchStreamingStage6.test.tsx`（21 本：ストリーミング 5 種の単一 in-flight 合流＆0 ダブ `prevDab` 維持＆確定、ドラッグ中 `⌘Z`/`⇧⌘Z` の `busy()` ブロック＆`Escape`/ツール切替/レイヤー切替/`pointercancel`/チャンク 2 拒否の `cancelPreview`、飛行中 `pointerup` `finishing` 待機＆先行拒否時 `tail`/`commitPreview` 非送出、末尾 `finish` 拒否／失敗・チャンク 2 `onFailed` の `cancelPreview` 掃除、`finishing` 中連続 2 筆目の非混載独立確定、`ctx.send === false` 非ロック、`finishingRetouch` 単一 FIFO 保留ゲートによる `startCrop`/不透明度プレビュー非割り込み＆`cropPreview` 専用タグ照合＆先行拒否非誤破棄＆送信前 `cancelCrop` 除去＆先行拒否時 `selectCreated` 非消去＆`pointerup`〜`finish` 間の `pendingSteps` 連続維持＆`commitLayerBlend` チケット下界保証＆2 筆目タップ・レイヤー可視切替の非消失順序確定＆`finish` 拒否時の `cancelPreview` 先頭単独送出、`⌥+クリック` ソース指定＆未指定ブロック＆`aligned` ON/OFF＆ソース十字 `+` 追従、`spotHeal`/`healBrush` 赤マスク仮描画＆`TooLarge`/失敗時破棄、右パネル「背景」行クリック＆`↑`/`↓` 往復遷移＆背景選択中 `at: 0` 挿入＆オフセット `(ox, oy)` レイヤー非シフト `delta`＆全レイヤー削除後 `backboneTail` 復帰＆`OpsPanel` v2 要約）を追加して全通過を確認。
- **段 7（2026-12-21）**：NFR-12 拡張実測・NFR-16 照合・24MP `mem_smoke`・構造化ファズ `m23_args`・締め（E80・ADR-267）。
  - NFR-12 目標登録・ベンチマークハーネス拡張・1 ビット不変高速化（`crates/kura-engine/src/{testing/bench.rs,value/raster.rs,determinism.rs,paint/gradient.rs}`・`crates/kura-devtools/src/bench_edit{.rs,/editor.rs}`・`crates/kura-devtools/tests/bench_edit.rs`）：`TARGETS`（44→50 件）へ M23 NFR-12 6 目標（`soft-stroke-4096-32px` 15ms・`soft-stroke-24mp-64px` 25ms・`gradient-4096` 25ms・`retouch-chunk-4096-32px` 25ms・`retouch-chunk-24mp-64px` 25ms・`heal-spot-24mp-64px` 40ms）を追加し、`bench_edit/editor.rs` に `paint_m23`（全 18 ケース：判定 17＋128px 参考 1、NFR-16 同時判定、`--group brush` 単独選択対応）と空振り禁止・`stats.appended == 1` 常時強制テスト 2 本を実装した。初回実測で検出した `gradient-4096-angular` 3T tail p95 超過（29.48 ms）に対し、共有タイルの旧画素 `memcpy` を省く `Raster::overwrite_tiles`・`determinism::par_blocks` の `with_max_len(count.div_ceil(32).max(1))` による 3T 負荷均等化・`Linear` 2 段分離（`t_row`＋`write_opaque_rgba8_row`）を 1 ビット完全不変で導入（全ゴールデン・共有ベクタ不変、`overwrite_tiles` 単体テスト追加）。`MallocSpaceEfficient=1`・Apple M4 Max・リリース・3 スレッド静穏回 3 回（ロードアベレージ 3.15〜5.26［4・16T 記録込み 3.09〜5.26］、Busy 0 件）で `soft-stroke-4096-32px` p95 4.27〜4.78 ms・`soft-stroke-24mp-64px` 11.19〜11.92 ms・`gradient-4096` 線形 14.22〜17.18 / 円形 8.68〜9.15 / 角度 17.16〜20.81 ms・`retouch-chunk-4096-32px` 5 種 0.35〜0.68 ms・`retouch-chunk-24mp-64px` 5 種 8.50〜13.79 ms・`heal-spot-24mp-64px` 2 種 9.80〜13.84 ms（参考 128px 16.74〜20.01 ms）の **51 / 51 全達成**、NFR-16 **54 / 54 全一致**を確認。
  - 24MP `mem_smoke`（NFR-17：`crates/kura-devtools/src/mem_smoke.rs`）：常時 CI スモーク 2 経路（`jpeg-soft-brush-gradient-png` 1.9 / 見積 6.0 MiB・`jpeg-heal-poisson-png` 1.3 / 見積 7.1 MiB）および `m23_brush_heal_editor_small_smoke` に加え、24MP `/usr/bin/time -l` 子プロセス実測 `photo_24mp_m23_brush_and_heal_stays_within_budget` を新設。柔らかい筆＋角度グラデ＋ぼかし通し 165.3 MiB（見積 430.4 MiB）・大型修復 ~938×938 通し 139.3 MiB（見積 472.0 MiB）・背景 `root_paint_node`＋画像レイヤー＋大型修復 ~898×898 の段 2 エディタ通し 139.3 MiB（見積最大 199.8 MiB・終了後使用／取り置き 0/0 B）のすべてが 4 GiB かつ見積上限以内、狭予算 128 MiB では通し・エディタとも `EngineError::Limit` で安全拒否され使用量 0 B へ戻ることを確認。
  - 構造化ファズ `m23_args` と長時間リリースファズ（`crates/kura-engine/src/{testing.rs,testing/m23_args.rs}`・`fuzz/{Cargo.toml,README.md,fuzz_targets/m23_args.rs}`・`crates/kura-engine/tests/fuzz_smoke.rs`）：5 系統（`SoftStroke`・`Gradient`・`Retouch`［0 ダブ区間込みチャンク分割 E21＋`Heal` 透明隣接 Neumann／狭ネック／孤立島／`MAX_HEAL_BBOX_AREA`］・`MigrateV1`・`PreviewContinueSession`）と独立検査 `out_of_frozen_range`（JSON 整数浮動小数表記 `8.0` 正規化対応・構造化 `serde_json::Value` 組立によるインジェクション偽陽性ゼロ）を実装し、`document`/`doc_parts`/`recipe` へ v2 種を追加。リリース長時間ファズ 4 対象（`m23_args` 60 秒 919,803 回・`document` 30 秒 2,187,617 回・`doc_parts` 30 秒 7,492,168 回・`recipe` 30 秒 2,608,839 回、計 **13,208,427 回**）で異常・panic 0 件、`cargo +nightly check --manifest-path fuzz/Cargo.toml` 通過を確認し、`docs/{roadmap,requirements,architecture,editing,decisions}.md`・`README.md` を締めた。

## 24. 変形（M24）

M24（変形、`docs/roadmap.md` M24）の仕様と実装記録（2026-12-22 計画・2026-12-25 完了。ADR-249・ADR-268・ADR-269）。画面は `docs/design.md` §3.1・§4・§6 および承認確認用モック `docs/design/mockups/ImageTransform.html`。NFR-11・16・17・E4 の目標と実測は `docs/requirements.md` §3 および `docs/architecture.md` §13。

- **ねらい**：自由変形（拡大縮小・回転・傾け・遠近）・遠近の補正・ワープ（制御格子）・ゆがみ（追記だけの筆跡ログと差分適用）を、すべて非破壊かつ決定論的な線形光の平滑なフィルタ（§5.2）として Kura のエンジン・レイヤー木・選択範囲・レシピ一括（E4）・PSD 書き出しへ統合する。24MP 写真でのハンドルドラッグ・ゆがみ 1 チャンクは `Preview::Scaled`（段 2）と疎変位場 `OpState` キャッシュにより 3 スレッド静穏回 p95 `≤ 25 ms`（NFR-11）を満たし、座標を写せない変形では `SpaceMap::Reset` と DB `asset_settings` の 2 層通知で素材設定（格子・ピボット・スライス）の消失を明確に知らせる。
- **操作の分け方（D1 推奨案）**：既存の `image.rotate`・`image.resize` は 1 ビットも変えず、`image.transform` v1（自由変形）・`image.perspective` v1（遠近の補正）・`image.warp` v1（制御格子ワープ）・`image.liquify` v1（ゆがみ）の 4 操作を新設する。ホモグラフィ計算と線形光畳み込みは共通モジュール `crates/kura-engine/src/imaging/warp.rs`（`image.rotate` からの共通化、既存ゴールデン 1 ビット不変）で共有する。
- **対象外（M24）**：3D 空間回転・メッシュの頂点ごとの Z 深度・自動背景補完（LaMa 等は M26）・ペンタブレット筆圧（ADR-249 (6)）・Core Image / Metal による文書出力生成（ADR-249 (8)）。

### 24.1 共有ホモグラフィ・線形光核（`imaging/warp.rs`）と自由変形 `image.transform` v1（段 1）

- **線形光畳み込みとマスク補間の共有（§5.2）**：
  - `image.rotate` の `lanczos3_weights`（`f > 0.5` 鏡像折り返し・加法定理・`g ≤ 1e-15` 収束）・`bilinear_weights`・`imaging::linear::Tables`（`dec` と `Tables::encode`）・有効入力窓のみの `try_reserve_exact` 展開を `imaging/warp.rs` へ抽出し、`image.rotate` と M24 の全 4 操作で共有する（`image.rotate` の出力は 1 ビット不変）。
  - 補間フィルタ `WarpFilter`：`nearest`（半径 0）・`bilinear`（半径 1）・`lanczos3`（半径 3、既定）。プレビュー段 `k ≥ 1` では `lanczos3` を自動で `bilinear` へ切り替える。
  - 外側領域の扱い `OutsideFill`：
    - `transparent`（既定）：出力形式を `with_alpha(smooth_format(fmt))` とし、入力外は `(0, 0, 0, 0)` として線形光乗算済み `f32` で畳む（`ColorSpaceAssumed` 警告は `warn_assumed_linear` に統一）。
    - `clamp`：出力形式を `smooth_format(fmt)` とし、入力外は端の画素を延長（clamp-to-edge）して線形光乗算済み `f32` で畳む。
    - `mask`：**`Gray8` / `Gray16` 入力限定**（他形式は `infer` で `IssueCode::BadInput` 拒否）。出力形式をそのまま `Gray8` / `Gray16` に保ち（`GrayA*` へ昇格しないため `layer.blend` マスクポート・`mask.combine`・`mask.refine` へ直結可能）、入力外は `0`、画素値 `0..=M` は sRGB 伝達関数を通さず直接線形カバレッジ `[0, 1]` として `nearest` / `bilinear` / `lanczos3` 補間する（ガンマ 2.2 による 50% 境界の膨張を防止し、`ColorSpaceAssumed` 警告は出さない）。
- **`image.transform` v1 の引数 `TransformParams`**（`#[serde(deny_unknown_fields, default)]`、`Lift::PerFrame`、`MetaAccess::Map`、`REGION = true`、`Preview::Scaled`）：
  - `corners: [[f64; 2]; 4]`（`TL, TR, BR, BL`、入力矩形 `[0, W] × [0, H]` に対する正規化座標。既定 `[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]`、`ParamKind::Quad`、`Origin::Free`）。
  - `canvas: TransformCanvas`（`expand`［既定］｜`keep`）。
  - `outside: OutsideFill`（`transparent`［既定］｜`clamp`｜`mask`）。
  - `filter: WarpFilter`（`nearest`｜`bilinear`｜`lanczos3`［既定］）。
  - `previewBounds: Option<IRect>`（既存の `ParamKind::Rect` `{ x: i64, y: i64, w: u32, h: u32 }` を再利用、`ParamSpec.hidden().source().advanced()`）：プレビュー段 `k ≥ 1` 用。`infer` / `check` で `w >= 1 && h >= 1`・`cx.limits.check_size(w, h)`・`x, y` が `[-4 * max_dim, 5 * max_dim]` 範囲内（かつ `x + w`, `y + h` 非オーバーフロー）であることを検証し、逸脱時は `IssueCode::OutOfRange` / `TooLarge` で拒否する。
- **検証と凍結数式（純 `f64` 四則のみ・OS `libm` 不使用）**：
  - **恒等**：`corners == [[0,0],[1,0],[1,1],[0,1]] && preview_bounds.is_none()` のときは入力を形式・タイルともそのまま返す（`SpaceMap::Identity`・`Numeric::Exact`・`Reach::Same`）。
  - **凸性・非退化検証（`infer`）**：全 8 値が有限かつ `[-4.0, 5.0]` 以内、4 辺すべてのユークリッド長が `≥ 1e-4`、4 頂点の連続 2 次元外積 $c_k = (P_{(k+1)\bmod 4} - P_k) \times (P_{(k+2)\bmod 4} - P_{(k+1)\bmod 4})$ が **すべて `> 1e-7` またはすべて `< -1e-7`**（鏡像反転を含む厳密凸四角形のみ受理。凹四角形・自己交差・3 点共線・極小面積は `IssueCode::OutOfRange` / `BadParams` で拒否）。
  - **出力矩形と段 2 ガタつき防止（C3）**：
    - 物理 4 隅 $Q_k = (c_{k,0} \cdot W,\; c_{k,1} \cdot H)$ に対し、`canvas: keep` は原点 $(x_0, y_0) = (0, 0)$・寸法 $(W, H)$。`canvas: expand` は $x_0 = \lfloor \min_k Q_{k,x} \rfloor,\; y_0 = \lfloor \min_k Q_{k,y} \rfloor,\; x_1 = \lceil \max_k Q_{k,x} \rceil,\; y_1 = \lceil \max_k Q_{k,y} \rceil$ として $(ow, oh) = (\max(1, x_1 - x_0),\; \max(1, y_1 - y_0))$（`Dim::AtMost` 入力時は上限サイズから保守推論し、`apply` 冒頭で `cx.limits.check` を必ず実行）。
    - `preview_params(p, level, _inputs, full)` では、`lanczos3 → bilinear` に切替え、等倍入力が `Exact(iw, ih)` なら等倍出力矩形 `(x0, y0, ow, oh)` から `previewBounds = Some({ x: scale_point(x0, level), y: scale_point(y0, level), w: scale_len(ow, level), h: scale_len(oh, level) })` を注入する（`layer.blend::preview_params` の `scale_point(offset, level)` と丸め規則を一致させ、段 2 と段 0 の 4 隅位置ズレを `≤ 0.5 段 px` に抑える）。
  - **閉形式ホモグラフィと消失線裏側安全除外**：
    - ローカル 4 隅 $q_k = Q_k - (x_0, y_0)$ に対し、単位正方形 $(0,0)\mapsto q_0,(1,0)\mapsto q_1,(1,1)\mapsto q_2,(0,1)\mapsto q_3$ を写す射影行列 $H$ を純 `f64` 四則の閉形式で算出：
      - $\Delta x_1 = q_{1,x} - q_{2,x},\; \Delta x_2 = q_{3,x} - q_{2,x},\; \Sigma x = q_{0,x} - q_{1,x} + q_{2,x} - q_{3,x}$
      - $\Delta y_1 = q_{1,y} - q_{2,y},\; \Delta y_2 = q_{3,y} - q_{2,y},\; \Sigma y = q_{0,y} - q_{1,y} + q_{2,y} - q_{3,y}$
      - $D = \Delta x_1 \Delta y_2 - \Delta x_2 \Delta y_1$（$|D| \le 10^{-12} \cdot \max(1, (W + H)^2)$ は特異拒否）
      - $g = (\Sigma x \Delta y_2 - \Sigma y \Delta x_2) / D,\; h = (\Delta x_1 \Sigma y - \Delta y_1 \Sigma x) / D$
      - $a = q_{1,x} - q_{0,x} + g q_{1,x},\; b = q_{3,x} - q_{0,x} + h q_{3,x},\; c = q_{0,x}$
      - $d = q_{1,y} - q_{0,y} + g q_{1,y},\; e = q_{3,y} - q_{0,y} + h q_{3,y},\; f = q_{0,y}$
    - 逆写像行列 $M = \operatorname{adj}(H)$（3×3 余因子行列、純 `f64` 四則のみ）を作り、変換後四角形の重心 $q_c = \frac{1}{4}\sum_k q_k$ での射影分母 $w_c = M_{20} q_{c,x} + M_{21} q_{c,y} + M_{22}$ が負なら $M \leftarrow -M,\; w_c \leftarrow -w_c$ と符号を正に統一する。
    - 出力画素中心 $(x + 0.5, y + 0.5)$ での $w = M_{20}(x + 0.5) + M_{21}(y + 0.5) + M_{22}$ が **$w \le 10^{-6} \cdot w_c$（重心符号正規化 $w_c > 0$ 後の消失線裏側・ゼロ近傍；未正規化同値形 $w \cdot w_c \le 10^{-6} \cdot w_c^2$）のときは必ず入力外扱い**として虚像・`NaN`・遠方座標暴走を完全に防ぐ（この領域の凍結出力画素値は `outside: transparent`・`outside: mask` だけでなく **`outside: clamp` でも一律 `[0, ..., 0]`**［アルファ付き形式は完全透明、不透明形式は黒］とし、射影無限遠での不定端延長を排除する）。$w > 10^{-6} \cdot w_c$ のときは $(u, v) = (u'/w,\; v'/w),\; (s_x, s_y) = (u W,\; v H)$ を補間する。
  - **`Reach::Transform`・`SpaceMap::Reset`・`work_bytes`**：
    - `Reach::Transform { inv, fwd, inv_w_center, fwd_w_center, radius, clamp_edge, in_size, out_size }`（`maps_positions() == true`）：
      - `backward`：出力矩形の 4 隅すべてで $w > 10^{-6} \cdot w_c$ なら 4 隅逆写像の最小外接矩形を `±(R + 1)` 拡張（`clamp_edge` は完全外でも 1 px 端を残す）、1 隅でも消失線側なら入力全体へ保守フォールバック。
      - `forward`：① `clamp_edge` が真かつ入力変更矩形 `r` が入力 4 辺（`x == 0`, `y == 0`, `x + w == in_w`, `y + h == in_h`）のいずれかに接する場合は端延長が全面へ波及しうるため **出力全体へ保守フォールバック** する。② それ以外は、まず入力変更矩形 `r` をフィルタ半径 **`±(R + 1)` 拡張** してから拡張 4 隅を `fwd`（$H$）で前写しし、1 隅でも順写像の消失線側（$w_{\text{fwd}} \le 10^{-6} \cdot w_{\text{fwd},c}$）へ到達したら **出力全体へ保守フォールバック**、全 4 隅が安全なら前写し 4 点の外接矩形へ画素中心丸め **`±1 px`** を加えて出力矩形へクリップする。`fallbacks == 0`。
    - 非恒等時は `SpaceMap::Reset`・`Numeric::Float`。`work_bytes` は 1 タイル有効入力 `lin` 窓分を `per_task` 申告（大窓は `try_reserve_exact`）。

### 24.2 遠近の補正 `image.perspective` v1（段 1）

- **引数 `PerspectiveParams`**（`#[serde(deny_unknown_fields, default)]`、`Lift::PerFrame`、`MetaAccess::Map`、`REGION = true`、`Preview::Scaled`）：
  - `mode: PerspectiveMode`（`sliders`［既定］｜`quad`）。
  - `vertical: f64`（`-100.0..=100.0`、既定 `0.0`、`when("mode", &["sliders"])`）。
  - `horizontal: f64`（`-100.0..=100.0`、既定 `0.0`、`when("mode", &["sliders"])`）。
  - `aspect: f64`（`-100.0..=100.0`、既定 `0.0`、`when("mode", &["sliders"])`）。
  - `quad: [[f64; 2]; 4]`（元画像上の歪んだ凸四角形の 4 隅正規化座標、`TL, TR, BR, BL`、既定 `[[0,0],[1,0],[1,1],[0,1]]`、`when("mode", &["quad"])`、`ParamKind::Quad`、`Origin::Free`）。
  - `canvas: RotateCanvas`（`crop`［既定］｜`keep`｜`expand`、`when("mode", &["sliders"])`）。
  - `filter: WarpFilter`（`nearest`｜`bilinear`｜`lanczos3`［既定］）。
  - `size: Option<Size>`（`ParamSpec.hidden().source().advanced()`、`Preview::Scaled` 用）。
- **決定写像式の凍結**：
  - **恒等**：`size.is_none()` かつ（`mode == Sliders && vertical == 0.0 && horizontal == 0.0 && aspect == 0.0`、または `mode == Quad && quad == 単位正方形`）なら入力をそのまま返す（`SpaceMap::Identity`・`Numeric::Exact`）。
  - **`sliders` モード**：
    - 傾斜係数 $k_v = 0.35 \cdot (\text{vertical} / 100),\; k_h = 0.35 \cdot (\text{horizontal} / 100)$（$|k_v| + |k_h| \le 0.70 < 1$ により 4 隅すべての分母 $1 + k_h \xi + k_v \eta \ge 0.30$ が保証され特異点 0%）、縦横比倍率 $s_a = \text{math::pow}(2.0,\; 0.5 \cdot \text{aspect} / 100)$。
    - 4 隅 $(\xi_k, \eta_k) \in \{(-1,-1),(1,-1),(1,1),(-1,1)\}$ を $(\xi'_k, \eta'_k) = (\frac{\xi_k s_a}{1 + k_h \xi_k + k_v \eta_k},\; \frac{\eta_k / s_a}{1 + k_h \xi_k + k_v \eta_k})$ へ写し、物理 4 隅 $Q_k = (\frac{\xi'_k + 1}{2} W,\; \frac{\eta'_k + 1}{2} H)$ を得る。
    - `canvas: crop`（端延長 `clamp`・形式 `smooth_format` 維持）：凸四角形 $Q_0 Q_1 Q_2 Q_3$ の各辺（時計回り法線内向き $a_i x + b_i y + c_i \ge 0$）に対し、中心 $(x_c, y_c) = (W/2, H/2)$ 発で元縦横比 $W:H$ を保つ最大内接スケール $s_{\max} = \min_{i=0..4} \frac{a_i x_c + b_i y_c + c_i}{|a_i|(W/2) + |b_i|(H/2)}$（純 `f64` 四則のみ）を求め、出力寸法 $(ow, oh) = (\max(1, \lfloor s_{\max} W \rfloor),\; \max(1, \lfloor s_{\max} H \rfloor))$、出力領域を $[x_c - ow/2,\; x_c + ow/2] \times [y_c - oh/2,\; y_c + oh/2]$ として共有ホモグラフィ核へ渡す（透明余白ゼロ）。
    - `canvas: keep`（外透明・`with_alpha`）：$[0, W) \times [0, H)$。`canvas: expand`（外透明・`with_alpha`）：$Q_k$ の外接矩形（`Limits` 検査）。
  - **`quad` モード（4 点正面化）**：
    - `quad` は `image.transform` と同一の厳密凸性・辺長検証を行う（各成分 `[0.0, 1.0]` に限定せず `[-1.0, 2.0]` まで許容してわずかなフレーム外ピンにも対応）。
    - 物理 4 隅 $P_k = (q_{k,0} W,\; q_{k,1} H)$ から出力寸法を対辺長平均 $ow = \max(1, \text{round\_ties\_even}((\|P_1 - P_0\| + \|P_2 - P_3\|) / 2))$、$oh = \max(1, \text{round\_ties\_even}((\|P_3 - P_0\| + \|P_2 - P_1\|) / 2))$ で決定（`Limits` 検査、隠し `size` 指定時はその寸法）。出力矩形 $[0, ow) \times [0, oh)$ の正規化点 $(u, v) = ((x + 0.5)/ow,\; (y + 0.5)/oh)$ を単位正方形 $\to P_0 P_1 P_2 P_3$ の閉形式ホモグラフィ $H$ でそのまま入力座標へ逆写像し、共有線形光畳み込み核で描く（`outside: clamp`、画面外指定ピンがあるときは `outside: transparent` 昇格）。
  - 非恒等時は `SpaceMap::Reset`・`Numeric::Float`、`preview_params` は `lanczos3 → bilinear` と等倍出力の `scale_len` を隠し `size` へ入れる。

### 24.3 制御格子ワープ `image.warp` v1（段 2）

- **引数 `WarpParams`**（`#[serde(deny_unknown_fields, default)]`、`Lift::PerFrame`、`MetaAccess::Map`、`REGION = true`、`Preview::Scaled`）：
  - `cols: u8`（`1..=8`、既定 `3`）、`rows: u8`（`1..=8`、既定 `3`）。
  - `points: Vec<[f64; 2]>`（長さ `(cols + 1) * (rows + 1)` 厳密一致、行優先 `(j, i)`、正規化 `[0, 1]²` 基準で各成分有限かつ `[-4.0, 5.0]`。既定は `cols=3, rows=3` の均一 16 点、`ParamKind::WarpGrid`、`Origin::Free`）。
  - `canvas: TransformCanvas`（`keep`［既定］｜`expand`）。
  - `outside: OutsideFill`（`transparent`［既定］｜`clamp`｜`mask`［`Gray8`/`Gray16` 限定］）。
  - `filter: WarpFilter`（`nearest`｜`bilinear`｜`lanczos3`［既定］）。
  - 隠し引数 `previewBounds: Option<IRect>`（既存の `ParamKind::Rect` を再利用、`image.transform` §24.1 と同一の `w, h >= 1`・`Limits`・座標範囲検証）および `previewLevel: u8`（`0..=3`、範囲外は `IssueCode::OutOfRange`、既定 `0`、どちらも `ParamSpec.hidden().source().advanced()`）。
- **恒等**：全制御点が厳密均一格子 `(i / cols, j / rows)`（許容差 `0.0` 完全一致）かつ `previewBounds.is_none() && previewLevel == 0` のときは入力をそのまま返す（`SpaceMap::Identity`・`Numeric::Exact`・`Reach::Same`）。
- **Catmull-Rom → 等価双 3 次 Bézier 厳密凸包と出力矩形（C4・純 `f64` 四則のみ）**：
  - 制御格子 $P_{j,i}$ の外側仮想制御点を線形反射外挿（例：$P_{-1,i} = 2 P_{0,i} - P_{1,i}$）で拡張し、各セル $(c_x, c_y)$ の 4×4 近傍制御点から横方向・縦方向の 1 次元 Catmull-Rom→3 次 Bézier 変換（$b_0 = p_0,\; b_1 = p_0 + (p_1 - p_{-1})/6,\; b_2 = p_1 - (p_2 - p_0)/6,\; b_3 = p_1$）を順に適用して **等価な双 3 次 Bézier 16 制御点 $B_{r,s}$ ($0 \le r, s \le 3$)** を閉形式で得る。
  - 双 3 次 Bézier 曲面は 16 制御点の凸包に数学的に厳密包含されるため、Catmull-Rom の 1/8 オーバーシュートを含めて **`canvas: expand` の出力外接矩形・`Reach::Warp`・タイルバケット境界のすべてで 1 画素の取りこぼしも生じない**（`fallbacks == 0` 保証）。
  - **出力矩形と段 $k$ 整合**：全セルの物理 Bézier 16 制御点 $B_{c_x,c_y,r,s}$ に対し、`canvas: keep` は原点 $(x_0, y_0) = (0, 0)$・寸法 $(W, H)$。`canvas: expand` は $x_0 = \lfloor \min B_x \rfloor,\; y_0 = \lfloor \min B_y \rfloor,\; x_1 = \lceil \max B_x \rceil,\; y_1 = \lceil \max B_y \rceil$ として $(ow, oh) = (\max(1, x_1 - x_0),\; \max(1, y_1 - y_0))$（`Dim::AtMost` 入力時は上限から保守推論し `cx.limits.check` を実行）。`preview_params` では `lanczos3 → bilinear`、`previewLevel = level` を設定し、等倍入力 `Exact(iw, ih)` かつ `canvas == Expand` のときは `previewBounds = Some(IRect { x: scale_point(x0, level), y: scale_point(y0, level), w: scale_len(ow, level), h: scale_len(oh, level) })` を注入する。
- **全体分割数基準の細分化三角メッシュ・タイルバケット逆写像と Newton 精密化（C4）**：
  - 総分割数基準を等倍（`previewLevel == 0`）で $N_{\text{tot}} = 64$、プレビュー段（`previewLevel >= 1`）で $N_{\text{tot}} = 32$ とし、セルあたり分割数を $S_x = \max(4, \lceil N_{\text{tot}} / \text{cols} \rceil),\; S_y = \max(4, \lceil N_{\text{tot}} / \text{rows} \rceil)$ に凍結する（最大 `8×8` 格子でもプレビュー総三角形数 `2,048`・等倍 `8,192` に厳密有界化）。
  - 各細分化クアッドを固定対角線（左上–右下）で 2 三角形へ分割し、厳密昇順 `(cell_y, cell_x, sub_y, sub_x, tri)` で出力 256×256 タイルごとのバケットへ登録する。
  - 出力画素中心 $(x + 0.5, y + 0.5)$ は自タイルバケットの三角形を昇順走査し、重心座標 $\lambda_0, \lambda_1, \lambda_2 \ge -10^{-9}$ を満たす三角形から所属セル $(c_x, c_y)$ の初期局所座標 $(s_0, t_0) \in [0, 1]^2$ を得る（自己交差による重なりは **昇順最後勝ちの決定的 z-order** で 1 三角形を一意選択）。
  - 続いて所属セルの双 3 次 Bézier 曲面 $F(s, t)$ に対して固定回数 $k_{\text{iter}}$（段 `k ≥ 1` は $1$ 回、等倍は $2$ 回）の 2×2 Newton 精密化 $J(s,t)\Delta = (x+0.5, y+0.5) - F(s,t)$ を適用する。1 回あたりステップ上限 $\delta_{\max} = \frac{1.5}{\min(S_x, S_y)}$、総変位マージン $\text{margin} = k_{\text{iter}} \cdot \delta_{\max}$ とし、各反復で $|\det J| \le 10^{-8} \cdot \max(1, (W+H)^2)$ または $\|\Delta\|_\infty > \delta_{\max}$ なら **その反復を棄却して直前の受理済み解で打ち切る**（2 回目棄却なら 1 回目受理済みの $(s_1, t_1)$、1 回目から棄却なら初期重心座標 $(s_0, t_0)$ を採用）。受理した解は毎回 **「初期三角形の $(s, t)$ 外接矩形 $\pm \text{margin}$」と $[0, 1]^2$ の共通部分へクランプ** し、$(u, v) = ((c_x + s)/\text{cols},\; (c_y + t)/\text{rows})$ から共有線形光畳み込み核で描く。
- **`Reach::Warp`・`SpaceMap::Reset`・`work_bytes`**：
  - `backward`：出力タイルバケット内の全三角形について、三角形のセル局所 $(s, t)$ 外接矩形を **Newton 最大変位マージン $\pm \text{margin} = \pm k_{\text{iter}} \cdot \frac{1.5}{\min(S_x, S_y)}$ だけ広げて $[0, 1]^2$ にクランプ** してから物理入力座標 $(u W, v H)$ へ写し、全三角形の和集合外接矩形をさらにフィルタ半径 **`±(R + 1)`** 拡張する（Newton 精密化で隣接領域へ最大移動しても必ず入力有効範囲内に収まり、ホールタイル踏み・`fallbacks > 0` を構造的に絶つ）。`clamp_edge` かつ範囲が空／入力外でも 1 px 端を残す。`fallbacks == 0`。
  - `forward`：`clamp_edge` が真かつ入力変更矩形 `r` が入力 4 辺のいずれかに接する場合は出力全体へ保守フォールバック。それ以外は **入力変更矩形 `r` を先にフィルタ半径 `±(R + 1)` 拡張** してから各セルの入力矩形 $[c_x W/\text{cols}, (c_x+1)W/\text{cols}] \times [c_y H/\text{rows}, (c_y+1)H/\text{rows}]$ と交差判定し、交差セルの Bézier 16 制御点出力外接矩形の和集合へ画素中心丸め **`±1 px`** を加えて出力矩形へクリップする（セル境界跨ぎの Lanczos3 参照漏れによる E31 違反を防止）。
  - 非恒等時は `SpaceMap::Reset`・`Numeric::Float`。`work_bytes` は共有細分化メッシュ＋タイルバケット（`shared`）とタイルごと有効入力 `lin` 窓（`per_task`）を申告する。
- **プリセット（画面側純粋生成）**：文書には標準の `cols`/`rows`/`points` のみを保存し、操作仕様へプリセット列挙を混ぜない（アーチ・旗・膨らみ・魚眼・波）。

### 24.4 `OpState` / `apply_appended_with_inputs` / `appended_base` 拡張とゆがみ `image.liquify` v1（段 3）

- **エンジン基盤の最小拡張（C1・既存操作と全ゴールデン 1 ビット不変）**：
  1. `op.rs`：`pub trait OpState: Any + Send + Sync { fn chunks(&self) -> Vec<(usize, u64)>; fn own_bytes(&self) -> u64 { 0 } }`、`Applied.state: Option<Arc<dyn OpState>>`（既定 `None`）、`Op::apply_appended_with_inputs(prev, prev_out, inputs, prev_state, p, cx)`（既定は `Self::apply_appended(prev, prev_out, p, cx)` へ委譲）、`ParamKind::LiquifyStrokes`（`Origin::Source`、`ParamSchema::append_field()`・`tests/param_origin.rs` E53 対応）。
  2. `render/incremental.rs`：`appended_base()` の空間写像条件を `matches!(node.inferred.space, SpaceMap::Identity | SpaceMap::Reset)` へ拡張（`MetaAccess::Map` かつ `TimeMap::Identity`）。`run_appended()` は `cache.exact_value_and_state(&last.output)` を引き `apply_appended_with_inputs` へ `ins` と `prev_state` を渡す。
  3. `render/cache.rs`：`Entry` に `state: Option<Arc<dyn OpState>>` を保持し、`Value` と `OpState` の `chunks()` を合算して `NodeCache::bytes` へ厳密計上する（CoW タイル `Arc` 共有で重複計上ゼロ）。`Value + OpState > capacity`（かつ `Value` 単独なら収まる）場合は **`OpState` を落として `Value` 単独のみを格納するフォールバック** を行い、`select_focus_pins` でも `Value + OpState` を合算する（`NodeCache::new(0)`・`set_capacity`・`MemoryBudget` 不変条件を完全厳守）。非キャッシュ `Engine::render` では `Applied.state` を即座に解放する。
- **`image.liquify` v1 の引数 `LiquifyParams`**（`#[serde(deny_unknown_fields, default)]`、`Lift::PerFrame`、`MetaAccess::Map`、`REGION = false`［追記差分 `apply_appended_with_inputs` が高速経路］、`Preview::Scaled`）：
  - `strokes: LiquifyStrokeList`（`ChunkedList<LiquifyStroke>`、`append_field = Some("strokes")`、`ParamKind::LiquifyStrokes`、`Origin::Source`）。`parse_appended` / `infer_appended` を完全実装。
  - `filter: WarpFilter`（`bilinear`｜`lanczos3`［既定］；`nearest` も受理、段 `k ≥ 1` は `bilinear`）。
  - `edge: LiquifyEdge`（`clamp`［既定］｜`transparent`）。
  - 隠し引数 `scaleLevel: u8`（`0..=3`、既定 `0`、`ParamSpec.hidden().source().advanced()`）：**`preview_params` は `strokes` の `Arc` を一切書き換えずにそのまま共有し、`scaleLevel = level` と `filter = Bilinear` のみを $O(1)$ で設定する**（C1：`appended_since` の $O(N)$ 劣化および小サイズブラシの `carry_rem >= scaled_step` 推論失敗による段 0 フォールバックを根絶）。
- **`LiquifyStroke`（5 道具 6 モード、`Lift::PerFrame` 統一のため `frame` フィールドは持たない）**：
  - `tool: LiquifyTool`（`push`［押し出し］｜`bloat`［膨張］｜`pinch`［収縮］｜`twirlCw`［渦・時計回り］｜`twirlCcw`［渦・反時計回り］｜`reconstruct`［復元］）。
  - `size: u16`（`1..=512` px）、`hardness: u8`（`0..=100` %）、`strength: u8`（`1..=100` %）、`spacing: u16`（`1..=500` %、既定 `15`）。
  - `points: FixedPointList`（M23 `1/256 px`・`±2^31·256`・262,144 頂点上限）、`carryRem: u64`、`skipFirst: bool`、`prevDab: Option<IPoint>`。
  - **厳密検証と形式昇格の一意凍結**：`!skipFirst` は `carryRem == 0 && prevDab.is_none()`、`skipFirst` は `carryRem < dab_step(size, spacing)`（等倍の `dab_step` 基準）かつ `push` のみ `prevDab.is_some()`（座標 `fixed_coord_ok`）・非 `push` は `prevDab.is_none()`。`infer` の出力形式は、`strokes.is_empty()` のときは入力形式そのまま維持（`SpaceMap::Identity`・`Numeric::Exact`）、`!strokes.is_empty()` のときは **`edge: clamp` → `smooth_format(fmt)`（`Indexed8 → Rgba8`）・`edge: transparent` → `with_alpha(smooth_format(fmt))`** に一意凍結する。
- **疎 CoW 変位場 `SparseDispField` とダブ凍結数式（累積ボケ 0%・復元対応・E21 1 ビット一致）**：
  - `SparseDispField { w, h, tiles_x, tiles_y, tiles: Vec<Option<Arc<Vec<[f32; 2]>>>> }`（256×256 タイル、`None`＝変位 `(0, 0)`・0 B、触ったタイルのみ 512 KiB を `try_reserve_exact` 確保）。
  - 段 `k = scaleLevel` でのダブ評価：M23 共有 `for_each_dab` の等倍ダブ列（`carryRem`/`skipFirst`・4,096 ダブごと `mon.canceled()`・総ダブ仕事量上限）から各ダブ中心 $\mathbf{c}$ と直前ダブ $\mathbf{c}_{\text{prev}}$ を $2^{-k}$ 倍、半径 $R = \max((\text{size} / 2) \cdot 2^{-k},\; 0.5)$ とし、硬さ $h = \text{hardness} / 100$・強さ $s = \text{strength} / 100$・距離比 $t = r / R \in [0, 1)$ で減衰重みを
    - $h = 1$ のとき $w(t) = s$（$t < 1$）
    - $h < 1$ のとき $u = \operatorname{clamp}\!\left(\frac{t - h}{1 - h},\, 0,\, 1\right),\quad w(t) = \bigl(1 - u^2(3 - 2u)\bigr)\cdot s$
    として求める（$t \ge 1$ は $0$）。
  - 局所逆変位 $\Delta(\mathbf{p})$（$\mathbf{d} = \mathbf{p} - \mathbf{c}$）：
    - `push`：移動量 $\mathbf{v} = \mathbf{c} - \mathbf{c}_{\text{prev}}$ を $\|\mathbf{v}\| \le 0.5 R$ でクランプし $\Delta = -0.5 \cdot w(t) \cdot \mathbf{v}$（0 移動は不変）。
    - `bloat`：$\Delta = -0.25 \cdot w(t) \cdot \mathbf{d}$。
    - `pinch`：$\Delta = +0.25 \cdot w(t) \cdot \mathbf{d}$。
    - `twirlCw` / `twirlCcw`：$\theta = \pm 0.35 \cdot w(t)$ に対し `crate::math::sin`/`cos` で $-\theta$ 回転した変位 $\Delta = (d_x \cos\theta + d_y \sin\theta - d_x,\; -d_x \sin\theta + d_y \cos\theta - d_y)$（`twirlCcw` は $-\theta$）。
    - `reconstruct`：変位場へ直接 $\mathbf{D}_{\text{new}}(\mathbf{p}) = (1 - 0.5 \cdot w(t)) \cdot \mathbf{D}_{\text{old}}(\mathbf{p})$（絶対値 $< 10^{-4}$ は 0 へ丸め、全 0 タイルは `None` へ再圧縮）。
  - **押し出し・膨張・収縮・渦の逆合成とスナップショット半径**：`pinch`（外向き $+0.25 w \mathbf{d}$）および `push`（後縁 $-0.5 w \mathbf{v}$）はダブ中心から最大 $1.25 R$ 外側を参照するため、書込前変位場スナップショット `snap` の切り出し半径を **$R_{\text{snap}} = \lceil 1.25 R \rceil + 2$**（キャンバス `[0, w) × [0, h)` へクリップ、キャンバス外は変位 `(0, 0)`）に凍結する。ダブ内各画素 $\mathbf{p}$ で $\mathbf{q} = \mathbf{p} + \Delta(\mathbf{p})$ を `snap` からバイリニア補間して $\mathbf{D}_{\text{new}}(\mathbf{p}) = \operatorname{sample}(\text{snap}, \mathbf{q}) + \Delta(\mathbf{p})$ と更新する（各成分は $\pm 2 \max(w, h)$ へクランプ）。
  - 最終画素生成：今回変位場が更新された `dirty_tiles` のみを、**元画像 `inputs[0]` から 1 回だけ線形光補間**（`imaging/warp.rs` 共有核、`edge: clamp | transparent`）して書き出し、未変更タイルは `inputs[0]`（`apply`）または `prev_out`（`apply_appended_with_inputs`）と `Arc` 0 コピー共有する。
  - **空→非空遷移・形式不一致・警告重複の一本化フォールバック（C1）**：`apply_appended_with_inputs` は **`prev.strokes.is_empty() || prev_state.is_none() || prev_out.format() != out_fmt`** のいずれかに該当するとき **`None` を返して `apply` へフォールバック** する。これにより初回の非空遷移（`from == 0`）での形式昇格（`Indexed8 → Rgba8` / `with_alpha`）・初期 `SparseDispField` 生成・`warn_assumed_linear` の 1 回発行がすべて `apply` に一本化され、後続追記（`from >= 1`）では `prev_out.format() == out_fmt` が保証され `apply_appended_with_inputs` は警告を追加発行しない（重複ゼロ）。
  - **`work_bytes`（C1）**：`strokes` の全外接矩形が覆うタイル数上限 × `512 KiB`＋タイル索引配列分（`shared`）＋最大ダブスナップショット $(2 R_{\text{snap}} + 1)^2 \times 8$ バイト（キャンバス寸法クランプ）と並列タイル線形光窓の大きい方（`per_task`）。
  - **`SpaceMap` / `param_change`**：`strokes.is_empty()` のみ `SpaceMap::Identity`・`Numeric::Exact`、非空は `SpaceMap::Reset`・`Numeric::Float`。`param_change` は `old.scale_level == new.scale_level && old.filter == new.filter && old.edge == new.edge && !old.strokes.is_empty()` かつ `new` が `old` への末尾追記のときのみ新規ストローク外接矩形（段 `k = scaleLevel` 縮小座標・半径 $\max((\text{size}/2)\cdot 2^{-k}, 0.5)$＋フィルタ半径拡張、キャンバスクリップ）の和を返し、それ以外（空→非空遷移や `scaleLevel`・`filter`・`edge` 変更を含む）は `Area::All` を返す。

### 24.5 選択範囲の変形・レイヤー木統合・`SpaceMap::Reset` 2 層通知・レシピ E4・PSD 連携（段 4）

- **選択範囲の変形（D4 案 S2・C2）**：
  1. **選択範囲マスク自体の自由変形・ワープ**：`SelectionExpr`（`kura-core/src/edit/editor/selection.rs`）に `Transform { base: Box<SelectionExpr>, params: TransformParams }` および `Warp { base: Box<SelectionExpr>, params: WarpParams }` を追加（常に `canvas: Keep, outside: Mask` で展開し、`Gray8` 維持・線形カバレッジ補間）。レイヤーマスク枝（`LayerSummary.mask_node`）への自由変形・ワープも同ノードを枝末尾へ追加／再編集する。
  2. **選択範囲内画素の自由変形（外殻 `mix` 包摂による真の 1 単位ダイヤモンド DAG・C2）**：選択範囲ありの状態で「選択部分を変形」を実行すると、対象ポート `prev` に対し、
     - `M = mask(prev)`（現在の選択式木展開。後述のレイヤー座標整合を適用）
     - `M_inv = mask.refine(M, invert = true)`
     - `E = mask.erase(prev, M)`（元領域のくり抜き）
     - `C = mask.erase(prev, M_inv)`（選択画素の抽出）
     - `T = image.transform(C, corners, canvas = keep, outside = transparent, filter)`（自由変形）
     - `F = layer.blend(E, T, normal, 1.0, (0, 0), over)`（くり抜き下地＋変形画素の再合成）
     - **`out = layer.blend(prev, F, normal, 1.0, (0, 0), composite = "mix")`**（`out.inputs[0] = prev`、`mask = None`、`opacity = 1.0`、`NodeMeta.role = Some(LayerRole::SelectionTransform)`［JSON `"selectionTransform"`］）
     を **1 手 Undo** で閉じる。外殻の `out` が `inputs[0] = prev` かつ `mask = None`・`opacity = 1.0` の `"mix"`（`F` タイルとの 0 コピー `ShareTile` 通過）であるため、① `M, M_inv, E, C, T, F` すべてが `out` の第 2 入力枝へ完全に閉じ、`doc.rs::backbone_unit_refs` に一切特例を入れず削除・移動・レシピ化がそのまま通る、② `layers/tree.rs` は `NodeMeta.role == Some(LayerRole::SelectionTransform)`（JSON `"selectionTransform"`）により `IsolatedGroup`（`saw_blend` 誤分類）および `PassThroughGroup`（`composite = "mix"`＋`LayerRole::PassThroughGroup`［JSON `"passThroughGroup"`］）と明確に区別して 1 単位として扱い、`backboneUnits.ts` でも 1 行「選択部分の変形」へ集約する、③ **レイヤー対象時の座標整合**：オフセット `(ox, oy)`・寸法 `(lw, lh)` を持つ画素／画像レイヤー枝へ適用するときは、既存変形チェーンの下流（出力寸法 `(lw, lh)`・キャンバスと等倍 1:1 の `prev`）へ挿入し、キャンバス座標系の選択マスク `M_canvas` へ `image.canvas(M_canvas, rect = { x: ox, y: oy, w: lw, h: lh }, fill = Some([0, 0, 0, 255]))`（入力座標 `(+ox, +oy)` 切り出しで出力を `(-ox, -oy)` 平行移動し、不透明黒 `fill` 指定により `GrayA8` 昇格を防いで `Gray8`・外 `0` を維持）を挟んで `M` をレイヤー局所座標へ揃えてから `E`/`C` へ接続する（背景・平坦文書時は 1:1 一致のため変換不要）。`Recipe::from_doc` → 異サイズ一括適用（E4）および `export_psd.rs` とも破綻なく整合する。
- **レイヤー木統合（C3・`crates/kura-core/src/edit/editor/layers/{tree,ops}.rs`）**：
  - `inspect_branch` は枝末尾の有効・排他な変形チェーン（`image.resize` / `image.transform` / `image.warp` / `image.liquify` の連続）を剥離して `group_exit`（分離グループ子鎖の出口）を決定し、`ParsedLayer` / `LayerSummary` に末尾の排他 `transform_node`・`warp_node`・`liquify_node` を保持する。
  - **再編集と結合順序**：枝末尾が同種の変形ノードなら `Edit::SetMultiParams`（`transform`/`warp` 引数と `layer.blend.offset` を同時更新）で非破壊再編集し、異なる変形種や `paint.actions` が末尾にある場合はその下流へ新規追加する。レイヤーの `canvas: expand` 自由変形時は基準オフセット `base_offset = current_offset - prev_expand_origin` から新オフセット `base_offset + next_expand_origin` を復元し、何度再編集しても 1px もドリフトさせない（`expand` 出力寸法は `Limits` 上限へ事前クランプ）。
  - **通過グループ・背景**：通過グループは移動のみ（変形時は分離グループ化を案内）。レイヤー文書の「背景」ターゲット選択中の自由変形・ワープ・ゆがみは、`root_input`（または `root_paint_node`）直後に `canvas: keep` で適用して上位レイヤー群の座標基準を維持する。なおレイヤー枝内の `SpaceMap::Reset` は背骨合流 `layer.blend`（`SpaceMap::Identity`）で遮断されるため、レイヤー単体の変形で文書全体の格子・ピボットは消さない。
- **`SpaceMap::Reset` の 2 層通知（D5 案 R-A）**：
  1. **エンジン `ImageMeta`**：親背骨上の非恒等な変形 4 操作は `SpaceMap::Reset` により `grid`/`pivot`/`slices` を落として `IssueCode::MetadataDropped` を自動発行。右パネル（`レイヤー`・`操作` 両タブ）の警告表示と、素材設定を持つ画像へ初回確定したときの控えめなトーストで知らせる。
  2. **DB `asset_settings`**：M12 決定 11 どおり版戻し可逆性のため DB 上の `asset_settings` は残しつつ、`Plan` の空間写像連鎖が `SpaceMap::Reset` を含むか（`space_reset: bool`）を `ImageView` / 保存・一括事前チェックへ流し、**出力寸法が変わらない変形（ワープ・ゆがみ・`keep` 変形等）でも `editorSave.ts`（`checkAssetFit`）の保存後通知と `batch/precheck.rs` の `Loss::Settings` 事前警告が必ず出る**ようにする。
- **レシピ E4・PSD 連携**：
  - 変形 4 操作を含む文書は `Recipe::from_doc` でそのままレシピ化でき、異サイズ画像への一括適用結果がエディタ保存結果と 1 バイト一致する（E4）。`image.transform`・`image.perspective`・`image.warp` は正規化座標／スライダーのため異サイズ画像でも比例再現され、`image.liquify` は `paint.actions` と同じくキャンバス外安全クリップで E4 一致を保つ。
  - `export_psd.rs` はレイヤー枝内の変形を部分木描画して画素レイヤー書き出し、親背骨上の `SpaceMap::Reset` 変形を既存バリア判定（`export_psd.rs:728-763`）で下地 `"背景"` へ焼き込む。

### 24.6 画面と操作（段 5〜段 6、正本は `docs/design.md` §3.1・§4・§6）

- 確認用インタラクティブモック：`docs/design/mockups/ImageTransform.html`（`1280×800`・`960×600` 切替、6 シナリオ切替、実動作する自由変形・ワープ・遠近補正・ゆがみキャンバス、自動レイアウト自己検証付き）。
- 左端縦ガラスツールレールは **12 枠・実高 `462px`** を完全維持し、枠 1 を **`移動・変形` 組**（`移動 (V)`・`自由変形 (⌘T)`・`ワープ`・`ゆがみ (Y)`）、枠 3 を **`切り抜き・遠近` 組**（`切り抜き (C)`・`遠近の補正 (⇧C)`）へ拡張する（`Indexed8`・複数フレーム時の項目単位無効化とフォールバック規則は `docs/design.md` §3.1）。

### 24.7 性能目標（NFR-11・16・17）・E4・ファズ（段 7 完了。ADR-269・`docs/architecture.md` §13）

- `bench_edit`（`--only 11,16 --group transform --threads 4,16 --runs 3`、`crates/kura-devtools/src/bench_edit/transform.rs`）で 24MP 段 2 の 4 系統計 9 ケース（自由変形単一＆10 層最上段 `SetMultiParams`・遠近の補正 `sliders`/`quad`・ワープ `3×3`/`8×8`・ゆがみ 64px 16 点 `push`/`twirlCw`/`reconstruct` 1 チャンク）を 3 スレッド静穏回 3 回（ロードアベレージ 3.84〜5.77［4・16T 記録込み 3.79〜5.77］、Busy 0 件）計測し、全 9 ケース × 3 回＝**27 / 27 で NFR-11（p95 0.94〜19.53 ms ≤ 25 ms）達成**、NFR-16（1/3/16 スレッド＋一括 PNG 1 バイト一致）も **27 / 27 全一致**を確認した。
- 変形レシピ異サイズ一括加工 E4（`kura-devtools bench batch --transform --items 20 --e4 20 --runs 1`、`crates/kura-devtools/src/bench_app/batch.rs`）は 5 種の異サイズ・異アスペクト比 PNG 計 20 件で上書き 1,962 ms（後のジョブ 169 ms）・別名 1,547 ms・実エディタ保存照合 **20 / 20 1 バイト完全一致（不一致 0 件）**を達成した。
- `mem_smoke`（`crates/kura-devtools/src/mem_smoke.rs`）で 24MP 自由変形・ワープ・ゆがみの通し保存（147.4 MiB ≪ 見積 634.5 MiB・終了後 0 B）およびレイヤー文書エディタ（段 2＋100% 等倍ズーム：307.9 MiB ≪ 見積最大 486.9 MiB・終了後使用／取り置き 0/0 B）、狭予算 128 MiB での通し／エディタ双方の `EngineError::Limit` 安全拒否、および常時 CI スモーク `jpeg-transform-warp-liquify-png`（5.8 MiB ≪ 見積 20.9 MiB）を確認した。
- 新設構造化ファズ `m24_args`（60 秒・69,386 回）および M24 種を拡充した `document`/`doc_parts`/`recipe`（各 30 秒）の計 **7,092,234 回**の長時間リリースファズで異常・panic 0 件、`fuzz/` の nightly コンパイル通過を確認した。

### 24.8 段割り計画と進捗

- **段 1（2026-12-22 完了）**：共有ホモグラフィ・線形光核（`imaging/warp.rs`）＋`image.transform` v1＋`image.perspective` v1、ゴールデン新設、受け入れテスト E81。
- **段 2（2026-12-22 完了）**：制御格子ワープ `image.warp` v1（双 3 次 Bézier 厳密凸包・全体分割数制御三角メッシュ逆写像）、ゴールデン新設、受け入れテスト E82。
- **段 3（2026-12-22 完了）**：`OpState`／`apply_appended_with_inputs`／`appended_base` `SpaceMap::Reset` 拡張＋ゆがみ `image.liquify` v1（5 道具 6 モード・疎 CoW 変位場・元画像 1 回補間・`Preview::Scaled` $O(1)$ `Arc` 共有）、ゴールデン新設、受け入れテスト E83。
- **段 4（2026-12-22 完了）**：`kura-core`／IPC 統合（レイヤー木末尾変形チェーン・選択範囲マスク変形＆選択画素切抜 1 単位ダイヤモンド・ゆがみストリーミング・レシピ E4・PSD 連携・`SpaceMap::Reset` 2 層通知）、受け入れテスト E84。
- **段 5（2026-12-22 完了）**：画面前半（左ツールレール 12 枠組化・自由変形 `⌘T`＆ワープキャンバスハンドル・選択範囲変形 UI・下部カプセル・ネイティブメニュー＆ショートカット）。
- **段 6（2026-12-22 完了）**：画面後半（遠近の補正 `⇧C` スライダー＋3×3 ガイド＆4 点ピン・ゆがみ `Y` 5 道具 6 モードストリーミング UI・`SpaceMap::Reset` 通知・狭窓 `960×600` 検証）。
- **段 7（2026-12-25 完了）**：24MP 実測（NFR-11・16・17）・変形レシピ異サイズ一括 E4 検証・構造化ファズ `m24_args`・締めドキュメント（E85・ADR-269）。

### 24.9 段ごとの実装記録

- **段 1（2026-12-22）**：
  - 共有ホモグラフィ・線形光畳み込み核（`crates/kura-engine/src/imaging/warp.rs`・`imaging/mod.rs`・`ops/image/rotate.rs`）：`image.rotate` の `lanczos3_weights`・`bilinear_weights`・`decode_to_linear`・`write_linear_pixel`・`bilinear_inner_{2,4}`・`lanczos3_inner_{2,4}`・`alloc_vec` を 1 ビット完全不変で抽出し（既存 `goldens/image.rotate/v1.jsonl` 無変更・完全一致）、マスク専用線形カバレッジ補間（`OutsideFill::Mask`：`Gray8`/`Gray16` 維持・sRGB TRC 非適用・`ColorSpaceAssumed` 警告ゼロ）と純 IEEE-754 `f64` 四則（`libm`/`mul_add` 不使用）の閉形式ホモグラフィ（`Homography::{from_forward_quad, from_rectify_quad}`・厳密凸検証 `validate_quad`・重心符号正規化 $w_c > 0$・消失線裏側 $w \le 10^{-6} \cdot w_c$ 一律 `[0, ..., 0]` 凍結）を実装。切り出し窓上限 `MAX_WINDOW_PIXELS = 512 × 512` 超過時（強い縮小・消失線跨ぎタイル）は 0 バイト確保の直接参照経路へ自動切替し（高速・安全・直接の 3 経路 1 ビット完全一致）、`homography_work_bytes` を厳密有界化した。
  - `Reach::Transform`・`ParamKind::Quad`・`image.transform` v1・`image.perspective` v1（`render/region.rs`・`op.rs`・`ops/image/{transform,perspective,mod}.rs`・`ops/mod.rs`）：`Reach::Transform`（`maps_positions() == true`、消失線裏側フォールバックおよび `clamp_edge` 端接触全面フォールバック＋先行フィルタ半径拡張）と `ParamKind::Quad`（`Origin::Free`・`check_ranges`・`validate`）を追加し、`image.transform` v1（`previewBounds: Option<IRect>` の `scale_point`＋`scale_len` 段 2 整合）と `image.perspective` v1（`sliders` 最大内接矩形自動 `crop`・`quad` 4 点正面化・隠し `size`）を登録。新規ゴールデン `goldens/image.transform/v1.jsonl`（10 行、恒等 1 行 `*`・他 9 行 `aarch64-macos`）と `goldens/image.perspective/v1.jsonl`（9 行、恒等 2 行 `*`・他 7 行 `aarch64-macos`）を生成した（既存ゴールデン改変 0 行）。
  - TS / IPC 最小同期（`src/ipc/bindings.ts`・`src/features/editor/opsCatalog.ts`・`opsCatalog.test.ts`・`src/features/editor/image/formatWiden.ts`・`src/i18n/ja.ts`）：`export_bindings` で `ParamKind::Quad` と 2 操作を同期し、`opsCatalog`（`controlFor` `'count'`・`valueSummary` 点数表示）・`INDEXED_WIDENING_OPS`・日本語文言を追加。
  - 受け入れテスト（E81）と 24MP 予備実測（`crates/kura-engine/tests/m24_stage1.rs`・`tests/{suite,param_origin,region,preview}.rs`）：E81-1〜E81-6（閉形式精度・鏡像反転・不正四角形／`previewBounds` 拒否・消失線裏側全モード `[0,..,0]`＆3 経路 1 ビット一致・`outside: mask` 50% 線形境界＆非 `Gray` `BadInput` 拒否・`sliders` 極端自動 `crop` 透明余白 0%＆`quad` 正面化往復・`SpaceMap::Reset`＋`MetadataDropped`・全 9 形式 1/3/16T 決定性＆`Frames`・`Reach::Transform` `fallbacks == 0`＆`Engine::delta`・`previewBounds` 段 1〜3 整合＆E32）全通過。24MP（6000×4000）段 2・3 スレッド `--release` 予備実測（ウォームアップ 3 回＋15 回、`bench_m24_stage1_24mp_level2_nfr11`）：`image.transform`（`expand`/`transparent`）**p50 = 10.76 ms / p95 = 11.21 ms**、`image.perspective`（`sliders`/`crop`）**p50 = 7.77 ms / p95 = 8.39 ms**、`image.perspective`（`quad`）**p50 = 8.17 ms / p95 = 8.98 ms**（全件 NFR-11 目標 `≤ 25 ms` を大幅達成）。
- **段 2（2026-12-22）**：
  - 制御格子ワープ `image.warp` v1・`ParamKind::WarpGrid`・`Reach::Warp`（`crates/kura-engine/src/ops/image/{warp,mod}.rs`・`ops/mod.rs`・`op.rs`・`imaging/warp.rs`・`render/region.rs`）：制御格子 `cols × rows`（`1..=8`、既定 `3×3`）の線形反射外挿＋横→縦 1D Catmull-Rom → 双 3 次 Bézier 16 制御点閉形式変換により厳密凸包（Catmull-Rom 1/8 オーバーシュート完全包含）を算出し、セルごとの Horner 単項式係数テーブルで純 IEEE-754 `f64` 四則評価（`libm`/`mul_add` 不使用）を実装。全体分割数基準（等倍 `64`・段 `k ≥ 1` は `32`、セル最小 `4`）の固定 TL–BR 対角線三角メッシュと CSR タイルバケット（上限 `MAX_BUCKET_ENTRIES = 2,097,152` 超過時は 0 バイト直接走査へ自動切替）、逆順スキャンライン区間クリップ＋1〜2 回 Newton 精密化（特異・過大ステップ時は直前受理解で打ち切り、`(tri_st_bbox ± margin) ∩ [0, 1]²` クランプ）、密窓展開（`tight_in_bounds`＋窓外タップ `convolve_direct` 委譲、通常／直接／昇順総当たりの 3 経路 1 ビット完全一致）を実装した。`Reach::Warp`（`Arc<WarpReachData>`・`maps_positions() == true`・`backward` Newton マージン＋`±(R+1)`・`forward` 先行フィルタ半径拡張＋交差セル Bézier 凸包 `±1px`・`clamp_edge` 辺接触全面フォールバック）・`Preview::Scaled`（`previewBounds: Option<IRect>`＋`previewLevel: 0..=3`）・`SpaceMap::Reset`・`work_bytes`・純粋プリセット生成 `warp_preset_grid`（5 種）を備え、新規ゴールデン `goldens/image.warp/v1.jsonl`（10 行、恒等 1 行 `*`・他 9 行 `aarch64-macos`）を生成した（既存ゴールデン改変 0 行）。
  - TS / IPC 最小同期（`src/ipc/bindings.ts`・`src/features/editor/opsCatalog.ts`・`opsCatalog.test.ts`・`src/features/editor/image/formatWiden.ts`・`src/i18n/ja.ts`）：`export_bindings` で `ParamKind::WarpGrid` と `image.warp` を同期し、`opsCatalog`（`controlFor` `'count'`・`valueSummary` 点数表示）・`INDEXED_WIDENING_OPS`・日本語文言を追加。
  - 受け入れテスト（E82）と 24MP 予備実測（`crates/kura-engine/tests/m24_stage2.rs`・`tests/{suite,param_origin,region,preview,random_docs}.rs`・`render/region.rs`）：E82-1〜E82-6（恒等・`1×1..=8×8` 非正方格子・制御点補間・バリデーション拒否・5 プリセット・Catmull-Rom 1/8 オーバーシュート Bézier 凸包＆`fallbacks == 0`・自己交差折り畳み z-order 1/3/16T 一致＆退化パッチ安全性・`outside: mask` 50% 線形カバレッジ＆非 `Gray` 7 形式 `BadInput` 拒否＆`mask.refine` 直結・`SpaceMap::Reset`＋`MetadataDropped`・全 9 形式 1/3/16T 決定性＆`Frames`・`work_bytes` 有界・複数タイル `Reach::Warp` `fallbacks == 0`＆`Engine::delta`・`Preview::Scaled` `previewBounds`/`previewLevel`＆E32）全通過。24MP（6000×4000）段 2・3 スレッド `--release` 予備実測（ウォームアップ 3 回＋15 回、`bench_m24_stage2_24mp_level2_nfr11`）：`3×3 Arch expand` **p50 = 17.04 ms / p95 = 17.93 ms**、`3×3 Wave keep` **p50 = 17.05 ms / p95 = 17.52 ms**、`8×8 Arch expand` **p50 = 16.80 ms / p95 = 17.56 ms**、`8×8 Wave keep` **p50 = 16.92 ms / p95 = 19.85 ms**（`3×3`・`8×8` とも NFR-11 目標 `≤ 25 ms` を大幅達成）。
- **段 3（2026-12-22）**：
  - エンジン基盤拡張（`crates/kura-engine/src/op.rs`・`render/{mod,cache,incremental,preview,area,audio}.rs`・`imaging/warp.rs`）：`OpState` trait（`chunks()`＋`own_bytes()`＋`downcast_ref`）・`Applied.state: Option<Arc<dyn OpState>>`・`Op::apply_appended_with_inputs`（既定は `Op::apply_appended` へ委譲）・`ParamKind::LiquifyStrokes`（`ParamSchema::append_field()`・`validate()`・`Origin::Source`）を追加。`NodeCache` の `Entry` に `state` を保持し、`Value` と `OpState` の `chunks()` を同一番地表で CoW 重複排除計上＋`own_bytes()` 合算、容量超過（固定分・外部値合算含む）時は **`OpState` のみ脱落させて `Value` 単独でキャッシュ格納するフォールバック** を実装した（`select_focus_pins` 合算、`Engine::render` では `Applied.state` を次ノード実行前に即解放）。`render/incremental.rs` の `appended_base()` を `SpaceMap::Identity | SpaceMap::Reset` へ拡張し、`run_appended()` が `cache.exact_value_and_state()` から `prev_state` と元入力 `ins` を渡す経路を整備（既存全操作・全ゴールデン 1 ビット不変）。
  - ゆがみ `image.liquify` v1（`crates/kura-engine/src/ops/image/{liquify,mod}.rs`・`ops/mod.rs`）：`Lift::PerFrame`・`MetaAccess::Map`・`REGION = false`・`Preview::Scaled`・5 道具 6 モード（`push`・`bloat`・`pinch`・`twirlCw`・`twirlCcw`・`reconstruct`）・`edge: clamp | transparent`・`filter: nearest | bilinear | lanczos3`・隠し `scaleLevel: 0..=3` を実装。`SparseDispField`（256×256 タイル `Option<Arc<Vec<[f32; 2]>>>`、512 KiB `try_reserve_exact`、`reconstruct` 全ゼロ `< 1e-4` タイル `None` 再圧縮）、スナップショット半径 $R_{\text{snap}} = \lceil 1.25 R \rceil + 2$、非接触画素（`disp == [0, 0]`）の無劣化複製／形式変換＋変位画素のみの元画像 1 回線形光補間（`imaging/warp.rs` 共有核、巨大窓は 0 バイト直接参照）、空→非空遷移／設定変更／`OpState` 脱落／形式不一致の `apply` フォールバック一本化、`preview_params` の `strokes` $O(1)$ `Arc` 共有、`parse_appended`／`infer_appended`／`param_change`／`work_bytes`（上限 `MAX_LIQUIFY_WORK`・4,096 ダブごとキャンセル）を備え、新規ゴールデン `goldens/image.liquify/v1.jsonl`（6 行、恒等 1 行 `*`・他 5 行 `aarch64-macos`）を生成した（既存ゴールデン改変 0 行）。
  - TS / IPC 最小同期（`src/ipc/bindings.ts`・`src/features/editor/opsCatalog.ts`・`opsCatalog.test.ts`・`src/features/editor/image/formatWiden.ts`・`src/i18n/ja.ts`）：`export_bindings` で `ParamKind::LiquifyStrokes` と `image.liquify` を同期し、`opsCatalog`（`controlFor` `'count'`・`valueSummary` 本数表示）・`INDEXED_WIDENING_OPS`・日本語文言を追加。
  - 受け入れテスト（E83）と 24MP 予備実測（`crates/kura-engine/tests/m24_stage3.rs`・`tests/{suite,param_origin,preview,random_docs}.rs`）：E83-1〜E83-6（`NodeCache` `OpState` 厳密計上・CoW 重複排除・`Value + OpState > cap`＆外部値床超過時の `OpState` 脱落フォールバック・`select_focus_pins`・`capacity = 0`・`Engine::render` 即解放、`SpaceMap::Reset`＋`MetadataDropped`＋Adobe RGB ICC 下での `0 → 1 → 2 → 3` 追記［`stats.appended == 1`・`verify_hits: true`・`ColorSpaceAssumed` 非重複・`Rgb8→Rgba8` 昇格］、全 6 モード・累積ボケゼロ・`reconstruct` 1 ビット復元＆`None` 再圧縮、0 ダブ微小チャンク・`push` `prevDab` 含むチャンク分割 ⇔ 単一ストローク E21 1 ビット一致、`parse_appended`/`infer_appended` 一致、厳密検証拒否・DoS `TooLarge`・キャンセル E24/E25、`Preview::Scaled` `Arc` 共有 $O(1)$・小ブラシ `size = 1..=7` の段 1〜3 非フォールバック・段 2 追記・`param_change` 局所化、全 9 形式 × 1/3/16T 決定性 E1・`Frames` 持ち上げ・E33 ランダム `EditSession`）全通過。24MP（6000×4000）段 2・3 スレッド `--release` 予備実測（`bench_m24_stage3_24mp_level2_nfr11`、64px `Push` 16 点／チャンク × 30 連続 `AppendItems`）：全 30 チャンク **`stats.appended == 1`**、**p50 = 0.20 ms / p95 = 0.25 ms / max = 0.26 ms**（NFR-11 目標 `≤ 25 ms` を大幅達成、`cache_bytes = 32,744,640 B ≒ 31.2 MiB`）。
- **段 4（2026-12-22）**：
  - `kura-engine` 最小拡張（`crates/kura-engine/src/doc.rs`・`render/mod.rs`）：`LayerRole::SelectionTransform`（`#[serde(rename_all = "camelCase")]` → `"selectionTransform"`）および親背骨空間写像連鎖上の有効な `SpaceMap::Reset` を判定する `Plan::has_space_reset(output)` を追加（既存ゴールデン改変 0 行）。
  - レイヤー木統合・末尾変形チェーン・ゆがみストリーミング（`crates/kura-core/src/edit/editor/layers/{mod,tree,ops,merge}.rs`・`edit/editor/mod.rs`・`edit/export_psd.rs`）：`detect_root_preamble` で真の根直後の背景プリアンブル（`paint.actions`・`image.transform(keep)`・`image.warp(keep)`・`image.liquify`・自己完結 `SelectionTransform`）を吸収しつつ追記／その場再編集対象を最末尾ノードに限定して時系列を厳守し、`inspect_branch` で末尾の排他変形チェーン（`image.resize`／`image.transform`／`image.warp`／`image.liquify`）を剥離して `LayerSummary::{transform_node, warp_node, liquify_node}`・`LayerTree::{root_transform_node, root_warp_node, root_liquify_node}` を公開した。`Step::{SetLayerFreeTransform, SetLayerWarp, ApplyPerspective, LiquifyStream}` を実装し、`expand` の `Limits` 事前クランプ（`[-4.0, 5.0]` 範囲外はエンジン `OutOfRange` 拒否へ素通し）・末尾同種ノード `SetMultiParams` 再編集での `base_offset = current_offset - prev_expand_origin` 0 ドリフト復元・背景 `canvas: keep` 強制・通過グループ案内拒否・自己＋祖先ロック一貫拒否（`is_effectively_locked`）・`StreamKind::{Paint, Liquify}` ストリーム隔離＆`filter`/`edge` 不一致時新規追加・オフセット逆写像 `shift_liquify_strokes`・恒等コミット時の仮表示残存掃除・`merge_down` ケース B での `SelectionTransform` 拒否・`export_psd` での `SelectionTransform` バリア焼き込み＆変形済み分離グループ焼き込みを統合した。
  - 選択範囲マスク変形＆選択画素切抜 1 単位ダイヤモンド（`crates/kura-core/src/edit/editor/selection.rs`）：`SelectionExpr::{Transform, Warp}`・`SelectionOp::{Transform, Warp}`・`Step::{TransformNodeMask, WarpNodeMask}`（`canvas: keep, outside: mask` で `Gray8` 維持・線形カバレッジ補間・`parse_mask_expr` の非 `Keep`/非 `Mask` 厳格拒否）および `Step::TransformSelectedPixels`（外殻 `layer.blend(prev, F, normal, 1.0, (0,0), mix, role = SelectionTransform)` 包摂の 1 単位ダイヤモンド DAG）を実装。オフセット／異寸レイヤーではキャンバス座標展開マスクへ `image.canvas(rect = {x: ox, y: oy, w: lw, h: lh}, fill = [0, 0, 0, 255])` を挟んで `Gray8`・外 `0` のまま局所座標整合させ、`layers/tree.rs` の `SelectionTransform` 専用認識（`saw_blend` 誤分類防止・外殻 `mix` 不変条件保護）・`Preview` 選択維持・`Commit` 1 手 `UnifiedUndo`＋選択復元を実現した。
  - `SpaceMap::Reset` 2 層通知・IPC／フロント最小同期（`crates/kura-core/src/edit/{editor/view.rs,editor/mod.rs,batch/precheck.rs}`・`src-tauri/src/commands/edit.rs`・`src/ipc/{bindings.ts,edit.ts}`・`src/features/editor/{backboneUnits.ts,editorSave.ts,editorStore.ts,image/layerTransform.ts,image/layerTree.ts}`・`src/i18n/ja.ts`）：`ImageViewInfo.space_reset`・`SaveStarted.space_reset`（上書き・版戻しとも `||` 評価、未読固定／マスクスロット補完付き、別名保存は偽）・`batch::precheck` の同寸法 `Loss::Settings` 検出を配線し、フロントの `editorSave.ts`（`checkAssetFit` で `assetSettingsCheckTransform` 通知）・`backboneUnits.ts`（`selectionTransform` 1 単位集約「選択部分の変形」・`hasDownstreamGeometry` 非誤判定）・`export_bindings` を同期した。
  - 受け入れテスト（E84：`crates/kura-core/src/edit/editor/transform_tests.rs` E84-1〜E84-8、`src-tauri/src/commands/edit.rs` DTO テスト、`src/features/editor/{backboneUnits.test.ts,editorSave.test.tsx}`）：レイヤー木末尾変形チェーン 0 ドリフト再編集・分離グループ全体変形・背景プリアンブル時系列厳守・`Limits` クランプ＆範囲外 `OutOfRange` 素通し・自己＋祖先ロック 5 箇所一貫拒否、ゆがみストリーミング取消／1 手 Undo／オフセット逆写像／`filter`・`edge` 不一致新規追加／狭予算 `Limit` 拒否、選択マスク＆レイヤーマスク変形 `Gray8` 維持＆`parse_mask_expr` 厳格拒否、選択画素切抜 1 単位ダイヤモンド（`doc.rs` 特例ゼロ `MoveNode`/`RemoveNode`・オフセットレイヤー整合・外殻 `mix`＆`MergeDown` ケース B 保護）、変形 4 操作＋選択画素変形レシピ `.kurarecipe` 往復→異サイズ一括 E4 1 バイト一致、`export_psd` 往復 1 ビット一致、`SpaceMap::Reset` 2 層通知（枝内遮断・親背骨通知・同寸法上書き＆異版間版戻し＆未読固定スロット補完＆`batch::precheck` `Loss::Settings`）の全項目を通過した。
- **段 5（2026-12-22）**：
  - 左ツールレール 12 枠 `462px` 組化・新アイコン・メニュー・ショートカット（`src/components/icons/{FreeTransform,Warp,Liquify,Perspective}Icon.tsx`・`src/features/editor/image/{ImageToolRail.tsx,toolStore.ts,imageKeys.ts}`・`src/app/appMenu.ts`・`src/i18n/ja.ts`）：承認モック `ImageTransform.html` どおり 12 枠・区切り 2 本・9 組を維持し、枠 1 を `移動・変形` 組（`移動 (V)`・`自由変形 (⌘T)`・`ワープ`［ショートカットなし・空括弧 `()` 完全排除］・`ゆがみ (Y)`）、枠 3 を `切り抜き・遠近` 組（`切り抜き (C)`・`遠近の補正 (⇧C)`）へ拡張した。複数フレーム時は枠 1 全項目無効・枠 3 は組ごと無効化せず `itemDisabledReason` で `遠近の補正` のみ個別無効＋`rememberedToolOf` を `'crop'` へフォールバックし、1 コマ `Indexed8` 画像では全変形道具を有効維持（自動 `Rgba8` 昇格）した。確定モード道具（`crop`・`freeTransform`・`warp`・`perspective`）は起動時 `parseSettings` で復元しない。`appMenu.ts` の 1 枚画像開中 `レイヤー` メニューへ `自由変形 (CmdOrCtrl+T)` を追加（アクセラレータ重複 0 件）、`imageKeys.ts` へ `⌘T`・`⇧C`・`Y`・`V`・確定中 `↵`／`esc`（ドラッグ中 1 段ロールバック→セッション中止の優先順位連鎖）／矢印 `1px`（`⇧10px`）を配線した。
  - 自由変形・ワープ純粋幾何＆ゼロドリフト再編集・状態機械（`src/features/editor/image/{freeTransformMath.ts,imageStore.ts,FreeTransformOverlay.tsx,EditorCanvas.tsx,ImageParts.tsx}`・`crates/kura-core/src/edit/editor/{layers/{mod,tree}.rs,view.rs,image_tools.rs}`・`src-tauri/src/commands/edit.rs`・`src/ipc/bindings.ts`）：`LayerSummary::{transform_base_width, transform_base_height}` および `ImageNodeInfo::{in_width, in_height}` の省略可能 DTO フィールドで既存 `transform_node` / `warp_node` 入力 0 の等倍寸法を厳密復元し、`V` 移動後の再編集でも `base_offset = layer.offset - prev_expand_origin` を 0px ドリフトで一致させた。全ハンドル・回転計算を実キャンバスピクセル座標（`refW × refH`）で行い 3:2 非正方形画像の回転歪みを 0 にし、直交基底＋正接差分シアー（`shearCanvasQuadX` / `shearCanvasQuadY`、`+45°→0°`・`15°→30°→0°` `< 1e-12` 厳密往復）・`⌘`＋隅ドラッグ（1 隅遠近・親バッファ射影四隅まで含む二分探索凸性維持クランプ）・`⇧⌘`＋辺ドラッグ（左右辺は `skewYDeg`・HUD `Y` バッジ・詳細ポップオーバーと完全同期）・`⇧`（縦横比ロック／15° 角度吸着）・`⌥`（ピボット基準）・ドラッグ可能ピボット（ダブルクリック中心リセット）・`pointercancel`/`window blur` 1 ドラッグロールバック＆舞台フォーカス復帰・比較表示中の比較ボタン無効化＆オーバーレイ非表示、および Catmull-Rom 区分双 3 次曲線 SVG メッシュ＋`(cols+1)×(rows+1)` 制御点ドラッグ（プリセット 5 種＋格子分割 `2×2`/`3×3`/`4×4` 再サンプリング）を実装。単一スロット in-flight 合流・世代タグ `freeTransformPreview`（旧世代 `sent()` 非汚染＆`pumpDeferredBatches` 移送直後の即時 `freeTransformQueuedDirect` 立て）・`selectionMask` 不変基準枠 `initialBoxRect`・`finishingRetouch` FIFO 保留ゲート未送出除去・`beforeSteps`／`selectTool`（左レール `freeTransform`⇔`warp` 切替時は変形保持）／`selectLayer`／`selectLayerWithModifiers`／`dispose` での 0 汚染 `cancelPreview`・通過グループ／ロック／調整レイヤーの明示案内拒否を統合した。
  - 選択範囲変形 UI・下部ガラスカプセル・トークン専用 CSS（`src/features/editor/image/{ToolSettings.tsx,TransformDetailPopover.tsx,ImageMaskPane.tsx}`・`src/features/editor/Editor.module.css`）：選択アクション帯に `［変形］`（`Step::TransformSelectedPixels`、確定モード中は上段帯を抑止し `ワープ` タブ無効化、`.actionRow .capBtn` パディング詰め＋`反転`/`解除` インライン `.capKbd` 整理で `1280×800` `nowrap` 内収容）、`［整える ▾］` ポップオーバー内に `［選択範囲を変形］`（`SelectionOp::{Transform, Warp}`）、マスクタブに `［マスクを変形］`（`Step::{TransformNodeMask, WarpNodeMask}`）を追加した。下部カプセルは承認モックどおり `［自由変形｜ワープ］`（`role="tablist"`/`role="tab"`/`aria-selected`・`data-key-owner="true"`・roving `tabIndex`・`Arrow`/`Home`/`End` キー契約）・`回転°`／`形` `<select>`・`［詳細 ▾］`（`X/Y/W/H`・`傾け X/Y`・`格子 2×2/3×3/4×4`・`補間`・`［リセット］`）・`［やめる］`・`［適用］`（`.capBtn`/`.capBtnPrimary` 高さ `26px` 統一、区切りなし、`≤ 540px`）を 1 行収容し、`--capsule-dodge-bottom` の `ResizeObserver` 依存配列へ同期した。
  - フロント結合テスト（`src/features/editor/image/ImageFreeTransformAndWarpStage5.test.tsx` 21 本および既存レール／メニューテスト 4 ファイル同期）：12 枠 9 組・ワープ空括弧ゼロ・複数フレーム／`Indexed8` 個別無効化＆フォールバック、3:2 非正方形回転ゼロ歪み・凸性維持クランプ・移動後 0px ドリフト再編集、8 ハンドル／ピボット／`⌘` 遠近／`⇧⌘` シアー（左右辺 `skewYDeg` 同期含む）／直交基底シアー `< 1e-12` 厳密往復（横長矩形での境界クランプ後 0° 厳密復帰含む）／ドラッグ中 `esc`・`pointercancel`・`window blur` 1 段ロールバック＆舞台フォーカス復帰／矢印／詳細ポップオーバー／`↵` 確定、ワープ制御点・プリセット・格子分割変更、選択画素／選択マスク（`free → warp → free` 不変 `initialBoxRect` 無ズレ往復含む）／ノードマスク変形、通過グループ／ロック拒否、左レール `selectTool('freeTransform' | 'warp')` 変形保持・`selectLayerWithModifiers` 無変化維持＆切替解除、カプセル簡素化・`tablist` WAI-ARIA キー契約・比較ホールド無効化＆オーバーレイ非表示、非同期単一 in-flight 合流・旧世代 `sent()` 非汚染・`pumpDeferredBatches` 移送直後〜`sent()` 前 `esc` の `cancelPreview` 保証・飛行中 `esc`・ツール切替・Undo・`finishingRetouch` ゲート待機中 `esc` での孤立 `provisional` ゼロを検証した。
- **段 6（2026-12-22）**：
  - 遠近の補正（`⇧C`、`image.perspective` v1・`Step::ApplyPerspective`）UI（`src/features/editor/image/{freeTransformMath.ts,imageStore.ts,PerspectiveOverlay.tsx,PerspectiveDetailPopover.tsx,SelectionOverlay.tsx,ToolSettings.tsx,EditorCanvas.tsx,ImageParts.tsx,imageKeys.ts}`・`src/features/editor/{Editor.module.css,ParamFields.tsx}`・`src/i18n/ja.ts`）：`sliders` 方式（垂直／水平／縦横比・余白の扱い `crop`/`keep`/`expand`・線形光補間 `lanczos3`/`bilinear`/`nearest` の単一スロット in-flight ライブ仮更新＋`--guide-line` 3×3 ガイド線）と `quad` 方式（新規追加は `cancelPreview`・既存有効ノード再編集は `quad = UNIT_QUAD` 恒等仮更新で未変形入力を表示し、`quadBounds` の非同期世代追跡により未変形応答到着前はピン描画・矢印微調整を抑止し失敗時は安全解除、到着後に正確な未変形寸法で `[-1.0, 2.0]` 厳密凸クランプ・`role="group"`／`<span>` 4 点ピン＆枠内移動・`⇧` 軸吸着・射影 3×3 格子・ライブ HUD バッジを有効化）を実装した。ドラッグ中の `esc` / `pointercancel` / `lostpointercapture` / `window blur` 1 ドラッグロールバック・右クリックメニュー抑止・舞台フォーカス復帰・矢印 `1px`／`⇧10px` 微調整・`↵` 1 手確定（未変更 0 手閉じ）・2 回目 `esc` 0 汚染取消・既存ノード再編集（`OpsPanel` の `［キャンバスで直す（⇧C）］` 含む、下流幾何・ロック・複数フレーム拒否）・左レール再クリック維持・確定中の選択アクション帯／覆いトグル／`SelectionOverlay` 非表示＆比較ボタン無効化・`role="tablist"`（`data-key-owner="true"`）WAI-ARIA キー契約・`11px` `.capHint` 収容（`≤ 490px`）・旧世代 `sent()` 非汚染＆`pumpDeferredBatches` 移送保護を統合した。
  - ゆがみ（`Y`、`image.liquify` v1・`Step::LiquifyStream`）ストリーミング UI（`src/components/icons/Liquify{Push,Bloat,Pinch,Reconstruct}Icon.tsx`・`src/features/editor/image/{liquifyStream.ts,toolStore.ts,imageStore.ts,LiquifyDetailPopover.tsx,BrushCursorOverlay.tsx,EditorCanvas.tsx,ToolSettings.tsx,imageKeys.ts}`）：UI 5 道具（押し出し・膨張・収縮・渦・復元）＋詳細の渦向き切替（`cw`/`ccw`）でエンジン 6 モードを網羅し、`LiquifyStreamBuilder` で Rust `LiquifyStroke::check` / `for_each_dab` との 1 ビット契約（初回 `skipFirst: false, carryRem: 0, prevDab` なし／継続 `0 <= carryRem < liquifyDabStep`・`push` のみ `prevDab: {x, y}` 付与・0 ダブ微小移動での `lastDab` 保持）を実装した。`RetouchStreamEntry` を `retouch | liquify` へ統合して単一 in-flight 合流・共有 FIFO 終了ゲート（`finishingRetouch`）・`esc`/`pointercancel`/`window blur` 0 汚染 `cancelPreview`・`[`/`]` 5 帯域適応刻み＆`⇧[`/`⇧]` 硬さ `±10%`・`BrushCursorOverlay` 円＋内側硬さ破線核（`< 6px` クロスヘア・`perspective`/`freeTransform` 中非表示・`.canvasHost[data-cursor='liquify']` フォールバック）・下部カプセル `LiquifyGroup`（`.iconSeg` 5 SVG＋`大きさ`［可視 `px` 省略・`aria-label`/`title` に `大きさ（px）` 配線で覆いトグル併用時 `≤ 540px`］＋`強さ`＋`LiquifyDetailPopover`［硬さ・間隔・渦の向き・端の扱い・補間・1 手 Undo `［すべてリセット］`（`ClippedBase` `atop` 遡及・背景 `SelectionTransform` 越しプリアンブル・平坦ロックノード保護対応）］）を整備した。
  - `SpaceMap::Reset` 2 層通知 UI・狭窓非衝突・結合テスト（`src/features/editor/image/{imageStore.ts,ImageLayersPanel.tsx,ImageParts.tsx,ToolSettings.tsx,ImagePerspectiveAndLiquifyStage6.test.tsx}` 17 本）：通常画像・非リセット編集では不要な `getAsset` IPC を一切呼ばず初回 `view.spaceReset === true` 観測時のみ遅延取得し、親背骨の確定手での `false → true` 初回遷移かつ素材設定／メタデータ消失時のみトーストを 1 回通知（プレビュー中・2 回目以降・既存下書き再オープン・`Commit → Undo → 新規仮プレビュー` 中の遅延解決では `prevCommittedSpaceReset` 厳密判定により非発火）、右パネル「レイヤー」タブ（`.spaceResetWarnBox` `role="status"`）と「操作」タブ（`extraWarnings`）の両方で英語・内部識別子を一切含まない自然な日本語警告を表示する。狭窓 `960×600` の `--capsule-dodge-bottom` 依存配列へ `perspectiveActive`/`perspectiveMode` を同期し、遠近の補正（T1〜T5）・ゆがみストリーミング＆対象判定（T6〜T9）・`SpaceMap::Reset` 2 層通知＆狭窓連動（T10〜T12）・監査回帰（T13〜T17：`quadBounds` 非同期確定＆失敗安全解除、`finishingRetouch` 中 `sliders → quad` 非デッドロック、`deferredInFlight` 中 `sliders → quad → Esc` 保留 `cancelPreview` 保護、`lostpointercapture` ロールバック＆`SelectionOverlay` 抑止＆WAI-ARIA、`ClippedBase`/背景 `SelectionTransform` 越し/ロック保護、遅延 `getAsset` 仮プレビュー非発火＆カプセル幅規約）の全 17 本を検証した。
- **段 7（2026-12-25）**：24MP 実測（NFR-11・16・17）・変形レシピ異サイズ一括 E4・構造化ファズ `m24_args`・締め（E85・ADR-269）。
  - 24MP 変形ベンチマークハーネス＆実測（`crates/kura-devtools/src/bench_edit{.rs,/transform.rs}`）：`--group transform` に 4 系統計 9 ケース（`photo-transform-free-expand`・`photo-transform-layers10-top`［厳密 10 層：背景 1＋下位 8＋最上段 1、`SetMultiParams` 1 手・`misses <= 2`］・`photo-perspective-sliders`・`photo-perspective-quad`・`photo-warp-3x3`・`photo-warp-8x8`・`photo-liquify-push-chunk`・`photo-liquify-twirl-chunk`・`photo-liquify-reconstruct-chunk`［毎手 `stats.appended == 1`］）を 79 周期非重複スイープで実装し、常時単体テスト `transform_bench_cases_are_unique_and_hit_fast_paths`・`quick_m24_transform_bench_runs` で出力ダイジェスト一意・高速経路発動を強制検証した。`MallocSpaceEfficient=1 ./target/release/kura-devtools bench edit --only 11,16 --group transform --threads 4,16 --runs 3`（Apple M4 Max・リリース・3 スレッド静穏回 3 回、ロードアベレージ 3.84〜5.77［4・16T 記録込み 3.79〜5.77］、Busy 0 件）で、自由変形単一 p50 13.54〜13.58 / p95 **14.00〜14.45 ms**（4T 11.13〜11.33・16T 4.60〜4.87 ms）、10 層最上段 p50 2.38〜2.47 / p95 **2.48〜2.56 ms**（4T 2.42〜2.46・16T 2.49〜2.51 ms）、遠近 `sliders` p50 9.57〜9.84 / p95 **10.24〜10.49 ms**（4T 7.93〜8.04・16T 3.49〜3.53 ms）、遠近 `quad` p50 9.03〜9.18 / p95 **9.41〜9.56 ms**（4T 7.61〜7.73・16T 3.38〜3.39 ms）、ワープ `3×3` p50 18.67〜19.04 / p95 **19.13〜19.53 ms**（4T 14.69〜14.79・16T 6.44〜6.78 ms）、ワープ `8×8` p50 18.76〜19.01 / p95 **19.24〜19.48 ms**（4T 14.63〜14.68・16T 6.60〜6.85 ms）、ゆがみ `push` p50 0.84〜0.87 / p95 **0.94〜0.98 ms**（4T 0.96〜0.98・16T 0.97〜1.02 ms）、ゆがみ `twirlCw` p50 0.95〜0.97 / p95 **1.07〜1.11 ms**（4T 1.07〜1.08・16T 1.09〜1.10 ms）、ゆがみ `reconstruct` p50 0.99〜1.00 / p95 **1.07〜1.26 ms**（4T 1.08〜1.11・16T 1.09〜1.11 ms）となり、NFR-11 **27 / 27 全達成**・NFR-16 **27 / 27 全一致**を確認した。
  - 異サイズ変形レシピ一括 E4 検証（`crates/kura-devtools/src/bench_app/batch.rs`）：`--transform` モード（`image.perspective` → `image.transform(expand)` → `image.warp(3×3)` → `image.liquify` → `SelectionTransform` 外殻 `mix` ダイヤモンド［`Origin::Free` `mask.color_range` 起点］のレシピを 5 種の異サイズ・異アスペクト比 PNG `640×480`・`480×640`・`512×320`・`720×405`・`360×480` へ適用）と常時単体テスト `quick_transform_run_applies_m24_recipe_and_matches_the_editor` を追加。リリース実測（`bench batch --transform --items 20 --e4 20 --runs 1`）で上書き `png×20` **1,962 ms**（後のジョブ 169 ms）・別名 `png×20` **1,547 ms**・実エディタ保存との 1 バイト照合 **20 / 20 完全一致（不一致 0 件）**を達成した。
  - 24MP＆常時 CI `mem_smoke`（NFR-17：`crates/kura-devtools/src/mem_smoke.rs`）：常時 CI `cases()` へ `jpeg-transform-warp-liquify-png`（512×384 4 操作通し：読む 1.3 / 見積 2.2 MiB・通し 5.8 / 見積 20.9 MiB・基準 3.7 MiB）および常時単体テスト `m24_transform_small_smoke` を追加し、24MP `/usr/bin/time -l` 子プロセス実測 `photo_24mp_m24_transform_stays_within_budget` を新設。通し保存（`transform(expand)`＋`warp(8×8)`＋`liquify` 多ストローク、予算 4 GiB）は通し **147.4 MiB**（基準 2.3・見積 634.5・上限 797.1 MiB・終了後 0 B・2.44 秒）、レイヤー文書エディタ（背景 `liquify` `OpState`＋画像レイヤー `transform`/`warp`＋`SelectionTransform`、段 2＋100% 等倍ズーム）は通し **307.9 MiB**（基準 2.3・見積最大 486.9・上限 612.7 MiB・終了後使用／取り置き 0/0 B・1.66 秒）、狭予算 128 MiB では通し（ピーク 0.3 MiB・終了後 0 B・0.01 秒）・エディタ（ピーク 143.0 MiB・終了後 0/0 B・0.72 秒）とも `EngineError::Limit` 安全拒否を確認した。
  - 構造化ファズ `m24_args` と長時間リリースファズ（`crates/kura-engine/src/{testing.rs,testing/m24_args.rs}`・`crates/kura-engine/tests/fuzz_smoke.rs`・`fuzz/{Cargo.toml,README.md,fuzz_targets/m24_args.rs}`）：変形 4 操作 × 全 9 形式 × `260×260` 複数タイル角境界 × 無効化ノード × 隠し引数（`previewBounds`/`previewLevel`/`scaleLevel`/`size`）、独立 `out_of_frozen_range`（浮動小数整数 `8.0` 正規化・`prevDab` 座標範囲・隠し引数・無効化ノード）、`render_area` `fallbacks == 0` ＆上流ホールタイル `adjust.exposure -> op` 鎖、`image.liquify` 0 ダブ微小チャンク分割 E21（`stats.appended == 1`）＆動的 `val_bytes + 1024` `OpState` 単独退避フォールバック（`!has_state`→`stats.appended == 0`）、`SelectionTransform` 外殻 `mix` ダイヤモンド（`260×260`・`[` 生 JSON・エラー伝播）、`SpaceMap::Reset` メタデータ破棄、1/4/8T 決定性、および `document`/`doc_parts`/`recipe` 向け M24 種を追加した。リリース長時間ファズ 4 対象（強化後 `m24_args` 60 秒 69,386 回・`document` 30 秒 847,041 回・`doc_parts` 30 秒 4,646,959 回・`recipe` 30 秒 1,528,848 回、計 **7,092,234 回**）で異常・panic 0 件、`cargo +nightly check --manifest-path fuzz/Cargo.toml` 通過を確認し、`docs/{roadmap,requirements,architecture,editing,decisions}.md`・`README.md` を締めた。

## 25. 文字と図形（M25 の計画）

M25「文字と図形」（`docs/roadmap.md` M25、ADR-249 (2)(4)(7)(8)、2026-12-25 利用者承認・ADR-270）の技術仕様と段割り計画。画面仕様の正本は `docs/design.md` §3.1・§4・§6、確認用インタラクティブモックは `docs/design/mockups/ImageTextShapes.html`、NFR-11・16・17・E4 目標は `docs/requirements.md` §3。

- **ねらい**：フォントをライブラリの種類 `font` のアイテムとして固定素材（`InputRole::Fixed { hash }`）で参照し、OS のフォント環境が変わっても 1 ビット同じ画素を再現する非破壊の文字レイヤー、図形 7 種＋3 次ベジェパスの図形レイヤー、および単一操作の純整数レイヤー効果（境界線・ドロップシャドウ・外側光彩・内側光彩）を Kura のエンジン・レイヤー木・PSD 書き出し・レシピ一括へ統合する。
- **組版・描画の直接駆動（D1 案 T-A）**：`resvg` 構成要素として既に `Cargo.lock` に同梱されている `skrifa = "=0.44.0"`・`harfrust = "=0.12.0"`・`tiny-skia = "=0.12.0"`・`unicode-bidi = "=0.3.18"`・`unicode-vo = "=0.1.0"` を直接駆動する（新規外部依存ゼロ）。`usvg` XML `<text>` 中間層は日英混在時の欧文全置換バグ・合字豆腐化・TTC 同ウェイト異体 face 選択曖昧性・自動折り返し欠如の問題があるため使わない。OS フォント DB へは一切アクセスしない。
- **対象外（M25）**：WOFF2 フォントの文字レイヤー入力（Brotli 展開を要するため v1 対象外、`Unsupported`＋UI 案内）／パス上テキスト（カーブに沿う文字配置）・リッチテキスト（1 レイヤー内の文字ごとの混在サイズ／色）・グラデーションメッシュ・Photoshop 独自 `TySh`/`lfx2` バイナリ書き出し（PSD は ADR-264 案 E1 どおり適用後画素レイヤーとして焼き込む）。

### 25.1 `Value::Font` / `Shape::Font` / `FontCodec` (`font-kura-dec/1`) と基盤統合（段 1）

- **新しい値と形（D2 案 F-A）**：
  - `ValueKind::Font`・`Shape::Font { bytes: u64, faces: u32 }`・`Value::Font(Arc<FontData>)`（`FontData { bytes: Arc<[u8]>, faces: u32, format: FontFormat }`、`FontFormat::{Ttf, Otf, Ttc}`。WOFF 1.0 はデコード時に単一 SFNT の `Ttf` または `Otf` へ展開して保持する）。
  - `Value::chunks(&self)`：`Value::Font(f)` は `(f.bytes.as_ptr() as usize, f.bytes.len() as u64)` を返し、`MemoryBudget`・`NodeCache`・`register_external` で `Arc` 共有による重複排除計上を行う。`Shape::value_bytes` は `*bytes` を返す。
  - `Limits::max_font_bytes: u64`（既定 `128 << 20`＝`128 MiB`、大型 CJK TTC に対応）。`Limits::check` は `bytes == 0 || faces == 0` を不正、`bytes > max_font_bytes` または `bytes > max_value_bytes` を超過拒否する。
  - 値のダイジェスト：ドメイン `"kura-font-v1"` ‖ `u32::to_le_bytes(faces)` ‖ `bytes` の BLAKE3。
- **純 Rust デコーダ `FontCodec`（`font-kura-dec/1`、`Tier::Pinned`、`reproducible = true`）**：
  - 対応形式：`ttf`（`0x00010000` / `true`）・`otf`（`OTTO`）・`ttc`（`ttcf`、v1/v2、`faceCount ∈ 1..=1024`、同一 SFNT オフセットは `BTreeSet` 重複排除）・**`woff`（WOFF 1.0、`wOFF`）**。各 SFNT のテーブル数は `1..=512` を上限とし超過・0 は `EngineError::Decode` で即拒否する。`woff2`（`wOF2`）は `EngineError::Unsupported` を返す（アンカー不要）。
  - **ビットマップ専用カラー絵文字フォントおよび 128 MiB 超過フォントの扱い**：macOS の `Apple Color Emoji.ttc`（約 183 MiB・`sbix` ビットマップ専用）のような `limits.max_font_bytes`（128 MiB）超過フォントは `EngineError::Limit`、およびベクタ輪郭（`glyf` / `CFF ` / `CFF2`）を一切持たないビットマップ専用フォント（`sbix` / `CBDT` / `EBDT` のみ）は `FontCodec` で `EngineError::Unsupported` とし、UI の「この Mac」フォントピッカーでも `supported: false`＋明確な日本語注記（「ビットマップ絵文字フォントまたは 128 MiB 超過のため非対応」）を付けて選択不可とする。
  - **WOFF 1.0 決定的 SFNT 展開規則**：
    1. 44 バイトヘッダ検証（先頭で `file_len <= limits.max_font_bytes` 検査、`signature == b"wOFF"`、`flavor ∈ {0x00010000, OTTO, true}`、**`numTables ∈ 1..=256`**［`0` または `> 256` は即 `Decode`］、**展開前に `totalSfntSize <= limits.max_font_bytes` を厳密検査**し超過は即 `EngineError::Limit`、`44 + 20 * numTables <= len`）。
    2. 全テーブルエントリ（各 20 バイト：`tag`, `offset`, `compLength`, `origLength`, `origChecksum`）について、**重複 `tag` 拒否**・`offset.checked_add(compLength) <= len`・`compLength <= origLength`・`origLength <= totalSfntSize`・オーバーフロー検査付き 4 バイト境界アライン合計 `12 + 16 * numTables + Σ align4(origLength) == totalSfntSize`（厳密一致、逸脱は `Decode`）を検証。
    3. 各テーブルは `compLength == origLength` ならそのままコピー、`compLength < origLength` なら自作 `codec::zlib`（上限 `origLength`）で展開して展開長 `== origLength` を検証し、出力バッファへ配置して末尾を `0x00` で 4 バイト境界パディングする。
    4. SFNT ヘッダ（12 バイト）と**4 バイト `tag` 厳密昇順**のテーブルレコード（16 バイト × `numTables`）を書き出し、単一の決定的 SFNT バイト列を生成する。
  - **全 face 検証と安全化**：`skrifa::FontRef::from_index(&bytes, i)`（`0..faces`）を `std::panic::catch_unwind` で保護して検証し、破損・パニックをすべて `EngineError::Decode` へ安全変換する。確保は `try_reserve_exact`、`Monitor::canceled` 検査込み。`work_bytes` は TTF/OTF/TTC が `bytes`、WOFF1 が `file_len + totalSfntSize`。
- **既存エンジン基盤 3 箇所の素通し統合と決定的テストフォント `InputGen::Font`**：
  1. `crates/kura-engine/src/render/preview.rs`：
     - `level_shape(&Shape::Font { bytes, faces }, _) => Shape::Font { bytes, faces }`（無縮小）。
     - `plan_level` パス 1 の `must_full_shape` に `Shape::Font { .. }` を追加。
     - `plan_level` パス 2 境界で `matches!(f_shape, Shape::Font { .. })` の入力ポートは `Downscale` 継ぎ目を挟まず元の `PortRef` と `Shape::Font` を無縮小素通しする（これにより `text.render` が `Preview::Scaled` のまま 24MP 段 2 で高速に動き、`Font` 入力から `full_set` へ引きずり込まれない）。
  2. `crates/kura-engine/src/imaging/color.rs`：作業色空間変換境界で `Value::Font` は `Identity` 素通し（`ColorSpaceAssumed` 警告を出さない）。
  3. `InputGen::Font`（`crates/kura-engine/src/testing/`）：外部ファイル・OS フォントに一切依存せず、有効な最小 TrueType SFNT（`head`/`hhea`/`maxp`/`OS/2`/`hmtx`/`cmap` format 4＋format 12/`name`/`post`/`loca`/`glyf`、決定的な幾何アウトラインを持つ ASCII・ひらがな・漢字・合字・縦書き `GSUB(vert)` グリフを内蔵）・2 face TTC・WOFF1 ラップ版を純 Rust で決定的に生成する。

### 25.2 文字組版・描画 `text.render` v1（段 1）

- **操作シグネチャ**：`text.render` v1、`Lift::None`、**`MetaAccess::Write`**（`image.blank` と同じく `SpaceMap::Identity`・`TimeMap::Identity`・出力 `meta: ImageMeta::default()`）、`REGION = false`、`Preview::Scaled`、`Numeric::Float`（`tiny-skia` の浮動小数ベジェ平坦化およびアーキテクチャ依存 SIMD［aarch64 NEON / x86_64 SSE］を用いるためターゲットごとゴールデンとし、同一環境かつ OS フォント非依存で 1 ビット決定）。
  - 入力ポート：`port 0` 必須 `font`（`&[ValueKind::Font]`）、`port 1..=7` 任意 `fallback1..fallback7`（`&[ValueKind::Font]`、最大合計 8 フォントのクラスター別フォールバック）。
- **タイト保守的推論形 `Dim::AtMost(bound_w) × Dim::AtMost(bound_h)` と E9 数学的保証**：
  - `Limits` 既定値（`max_dim = 32_768`, `max_pixels = 1 << 28`）で `Dim::AtMost(max_dim)²` を返すと `w.max() * h.max() > max_pixels` で 100% `TooLarge` 失敗かつ予算破綻するため、`infer` は `TextRenderParams` のみからタイトな保守的上界を算出する：
    - `text` が空文字列（`""`）のときは `Shape::Image { w: Dim::Exact(1), h: Dim::Exact(1), fmt: PixelFormat::Rgba8 }` を返す。
    - 非空時は `\r\n`/`\r` → `\n` 正規化後の総 Unicode スカラー数 $N \ge 1$、明示改行数から決まる段落数 $L_{\text{nl}} \ge 1$、最長段落のスカラー数 $N_{\max} \ge 1$、$S = \text{fontSize}$、$H = \text{lineHeight}$、$ls_{\text{abs}} = |\text{letterSpacing}|$、$\text{pad} = \lceil \text{stroke.width} \rceil + 2$ から等倍上界 $(B_{\text{inline}}, B_{\text{block}})$ を定義する：
      - `Point`：$B_{\text{inline}} = \lceil N_{\max} \cdot (3.0 \cdot S + ls_{\text{abs}}) + 4.0 \cdot S \rceil + 2 \cdot \text{pad}$、$B_{\text{block}} = \lceil (L_{\text{nl}} \cdot H + 4.0) \cdot S \rceil + 2 \cdot \text{pad}$。
      - `Box`（`boxExtent` $= E$）：1 行あたり保守最低収容文字数 $c_{\min} = \max(1,\; \lfloor E / (6.0 \cdot S + 2.0 \cdot ls_{\text{abs}}) \rfloor)$（`3em` 超広幅グリフ × 単語折り返し 50% 充填の安全係数）から最大行数 $L_{\text{box}} = L_{\text{nl}} + \lceil N / c_{\min} \rceil$ とし、$B_{\text{inline}} = \lceil \max(E, 4.0 \cdot S) + 4.0 \cdot S + ls_{\text{abs}} \rceil + 2 \cdot \text{pad}$、$B_{\text{block}} = \lceil (L_{\text{box}} \cdot H + 4.0) \cdot S \rceil + 2 \cdot \text{pad}$。
    - `Horizontal` は $(B_{w0}, B_{h0}) = (B_{\text{inline}}, B_{\text{block}})$、`Vertical` は $(B_{w0}, B_{h0}) = (B_{\text{block}}, B_{\text{inline}})$ とし、各軸を `[1, limits.max_dim]` へクランプした上で `scale_len(B_{w0}, scaleLevel)`・`scale_len(B_{h0}, scaleLevel)` を **`Dim::AtMost(bound_w) × Dim::AtMost(bound_h)`** として返す（`Limits::check` で `bound_w * bound_h <= max_pixels` を検査し超過は `IssueCode::TooLarge`）。通常 40 文字 `48px` で約 `6〜11 MiB` 見積もりに収まり、`level_shape(full_shape, k)` とも 1 画素のズレなく一致する。
    - **E9 数学的保証**：`apply` で等倍切り出し寸法 `(full_w, full_h)` または段出力寸法 `(actual_w, actual_h)` が `full_w > B_{w0} || full_h > B_{h0} || actual_w > bound_w || actual_h > bound_h`（異常な超広送り幅・超巨大グリフを持つ破損／ファズフォントのみ）となった場合は **`Err(EngineError::Limit)`** を返し、段 0 と段 $k$ の判定対称性と `inferred.admits(&actual)` を 100% 保証する。
- **引数 `TextRenderParams` と `conformance.rs` / E53 `Origin` 整合**（`#[serde(rename_all = "camelCase", deny_unknown_fields, default)]`、トップレベル 16 キー［可視 15＋隠し `scaleLevel` 1］すべてが `schema().params` と 1:1 一致し、`op.parse(&op.schema().defaults())` が成功する）：
  - `text: String`（`ParamKind::Text { max_bytes: 65_536 }`, `Origin::Free`, 既定 `""`：UTF-8 最大 65,536 B かつ最大 16,384 スカラー、`\r\n`/`\r` は内部で `\n` 正規化）
  - `faceIndex: u32`（`ParamKind::Int { min: 0, max: 65_535, step: 1 }`, `Origin::Free`, 既定 `0`、`faceIndex >= primary.faces` は `IssueCode::OutOfRange`）
  - `fallbackFaceIndices: Vec<u32>`（`ParamKind::IntList { min: 0, max: 65_535, max_len: 7 }`, `Origin::Free`, 既定 `[]`、長さは補助フォント数以下、各値は対応フォントの `faces` 未満）
  - `fontSize: f64`（`ParamKind::Float { min: 1.0, max: 2000.0, step: 1.0 }`, `Unit::Px`, `Origin::Free`, 既定 `48.0`）
  - `writingMode: WritingMode`（`ParamKind::Enum(&["horizontal", "vertical"])`, `Origin::Free`, 既定 `"horizontal"`）
  - `layout: TextLayoutMode`（`ParamKind::Enum(&["point", "box"])`, `Origin::Free`, 既定 `"point"`）
  - `boxExtent: Option<f64>`（`ParamKind::Float { min: 1.0, max: 32768.0, step: 1.0 }`［nullable 許容］, `Unit::Px`, `Origin::Free`, 既定 `null`：`layout == Box` 時必須、`layout == Point` 時は無視または `null`）
  - `align: TextAlign`（`ParamKind::Enum(&["start", "center", "end"])`, `Origin::Free`, 既定 `"start"`）
  - `lineHeight: f64`（`ParamKind::Float { min: 0.5, max: 4.0, step: 0.05 }`, `Unit::Times`, `Origin::Free`, 既定 `1.3`）
  - `letterSpacing: f64`（`ParamKind::Float { min: -500.0, max: 500.0, step: 0.5 }`, `Unit::Px`, `Origin::Free`, 既定 `0.0`）
  - `underline: bool`（`ParamKind::Bool`, `Origin::Free`, 既定 `false`）、`strikethrough: bool`（`ParamKind::Bool`, `Origin::Free`, 既定 `false`）
  - `variations: Vec<FontVariation>`（`ParamKind::FontVariations`, `Origin::Free`, 既定 `[]`：`{ tag: String [4 ASCII バイト], value: f64 }`、最大 16 軸、重複タグ・非有限値は拒否、フォントに存在しない軸は無視）
  - `fill: VectorFill`（`ParamKind::VectorFill`, `Origin::Free`, 既定 `{"kind":"solid","color":[255,255,255,255]}`：`shape.render` と共通：`None`｜`Solid { color: [u8; 4] }`｜`LinearGradient { start: [f64; 2], end: [f64; 2], stops: Vec<GradientStop> }`［2〜32 点、外接矩形 `[0, 1]²` 正規化］｜`RadialGradient { center: [f64; 2], edge: [f64; 2], stops: Vec<GradientStop> }`）
  - `stroke: Option<TextStroke>`（`ParamKind::TextStroke`, `Origin::Free`, 既定 `null`：`{ color: [u8; 4], width: f64 [0.0..=200.0], join: StrokeJoin [miter|round|bevel] }`、`width == 0.0` はなし扱い。文字本体を潰さないよう `2 × width` の外側縁取りを先に描き、その上から `fill` を重ねる）
  - 隠し引数 `scaleLevel: u8`（`ParamKind::Int { min: 0, max: 3, step: 1 }`, `Origin::Source`, 既定 `0`、`ParamSpec.hidden().source().advanced()`：`Preview::Scaled` 用）
- **組版・描画パイプラインの凍結規則**：
  1. `\r\n`/`\r` → `\n` 正規化後、`\n` で論理段落へ分割する。
  2. クラスター単位フォント解決：各コードポイント（異体字セレクタは `charmap.map_variant` 優先）に対し主フォント → `fallback1..7` の順で最初の非 0 GID を持つフォントを選び、連続する同一フォントランへまとめる（全フォント欠落時は主フォント GID 0）。
  3. 縦書き回転判定：`writingMode == Vertical` では `unicode-vo = "=0.1.0"`（UAX #50）に従い `U`/`Tu` は正立（`harfrust` `Direction::TopToBottom`＋`vert`/`vrt2` フィーチャ）、`R`/`Tr` は時計回り 90° 回転横組ランとして組む。
  4. **ボックス折り返し（`layout == Box`・UAX #9 論理順折り返し＆無限ループ防止）**：**BiDi 視覚並び替えより前に論理順で行分割**を行う（UAX #9 L2 準拠）。横書きは空白・ハイフン・CJK 文字境界＋基本禁則処理（行頭禁則 `、。，．・：；？！）」』】〕〉》）ーぁぃぅぇぉっゃゅょゎァィゥェォッャュョヮ`・行末禁則 `（「『【〔〈《`）で折り返し、単一欧文語が `boxExtent` を超える場合は文字単位フォールバック折り返しを行う。**各折り返し行は最低 1 クラスタを必ず消費し、行頭文字に対する追い出し（禁則後退）は行わない**（`boxExtent < fontSize` でも 0 進行無限ループ・振動が原理的に起きない）。縦書きは上→下で `boxExtent` 超過時に左列へ折り返す。
  5. **行別 BiDi 並び替え＋シェーピング**：横書きでは折り返し後の**各論理行ごと**に `unicode-bidi = "=0.3.18"`（`BidiInfo::new`＋`visual_runs`）で視覚順ランへ並び替え、`harfrust = "=0.12.0"` に可変フォント座標と `liga`/`kern`/`calt` を渡してグリフ列と送り幅・オフセットを得る（OS フォント DB 非参照）。
  6. **アンカー基準原点 `(origin_x, origin_y)` と空ガード（`text_layout_metrics`）**：
     - レイアウト座標系のアンカー原点 `(0, 0)` を次のように凍結する：横書きは $x = 0$ が揃え基準（`start`＝行左端／ボックス左端、`center`＝最長行中央／`boxExtent/2`、`end`＝行右端／`boxExtent`）、$y = 0$ が 1 行目の組版アセント上端（行 $i$ のベースライン $= \text{ascent}_0 + i \cdot S \cdot H$）。縦書きは $x = 0$ が 1 列目の右端（列 $i$ の中心 $= -\text{colWidth}/2 - i \cdot S \cdot H$）、$y = 0$ が縦軸揃え基準（`start`＝上端、`center`＝中央／`boxExtent/2`、`end`＝下端／`boxExtent`）。
     - 可視グリフ・下線・打消し線・縁取りが 0 個（空文字・空白のみ・塗り線ともなし等）のときは **必ず `1×1` 完全透明 `Tile::Zero`（`Rgba8`）** と `origin = (0, 0)` を返す（`0×0` 推論破綻防止）。非空時は全輪郭＋装飾＋縁取りのタイト外接矩形 `[min_x, max_x] × [min_y, max_y]` に `±1 px` 余白を加え、`origin_x = ⌊min_x⌋ - 1`・`origin_y = ⌊min_y⌋ - 1`・`w = ⌈max_x⌉ + 1 - origin_x`・`h = ⌈max_y⌉ + 1 - origin_y` を切り出し（E9 上界超過は `EngineError::Limit`）、`text_layout_metrics` がこの決定的な `(origin_x, origin_y, w, h)` を返す。
  7. ラスタライズ：`skrifa` ヒンティング OFF アウトライン → `tiny-skia::Pixmap`（`NonZero`、縁取り先描き→塗り上塗り）→ 決定的逆乗算（`a == 0 => [0,0,0,0]`）→ 256×256 `Raster`（全ゼロタイルは `Tile::Zero`）。`Preview::Scaled` は `scaleLevel = level` で等倍切り出し矩形の `scale_len` 寸法へ直接ラスタライズし、`work_bytes` へ `Pixmap` バッファ分を `shared` 申告する。

### 25.3 図形 7 種・3 次ベジェパス `shape.render` v1（段 2）

- **操作シグネチャ**：`shape.render` v1、0 入力、`Lift::None`、**`MetaAccess::Write`**（`SpaceMap::Identity`・`TimeMap::Identity`・出力 `meta: ImageMeta::default()`）、`REGION = false`、`Preview::Scaled`、`Numeric::Float`（`tiny-skia` の浮動小数平坦化＋プラットフォーム SIMD によるターゲットごとゴールデン）。出力は `Shape::Image { w: Dim::Exact(..), h: Dim::Exact(..), fmt: PixelFormat::Rgba8 }`（幾何境界が引数から一意確定するため `Dim::Exact`、`Limits::check` で事前検証）。
- **引数 `ShapeRenderParams` と `conformance.rs` / E53 `Origin` 整合**（`#[serde(rename_all = "camelCase", deny_unknown_fields, default)]`、トップレベル 4 キーすべてが `schema().params` と 1:1 一致、`op.parse(&op.schema().defaults())` 成功）：
  - `shape: ShapeKind`（`ParamKind::ShapeSpec`, `Origin::Free`［0 入力生成操作のため E53 適合・異サイズレシピ一括 E4 対応］, 既定 `{"kind":"rect","width":200.0,"height":120.0}`、`#[serde(rename_all = "camelCase", tag = "kind")]`）：
    1. `rect { width: f64, height: f64 }`（`1.0..=32768.0`）
    2. `roundedRect { width: f64, height: f64, radius: f64 }`（`radius` は `0.0..=min(width, height)/2` へクランプ、4 隅対称）
    3. `ellipse { width: f64, height: f64 }`
    4. `polygon { width: f64, height: f64, sides: u32 [3..=64], rotationDeg: f64 [-360.0..=360.0] }`
    5. `star { width: f64, height: f64, points: u32 [3..=64], innerRatio: f64 [0.05..=0.95], rotationDeg: f64 [-360.0..=360.0] }`
    6. `line { x1: f64, y1: f64, x2: f64, y2: f64 }`（各座標有限かつ `[-32768.0, 32768.0]`。**0 長さ防御**：`hypot(x2 - x1, y2 - y1) < 1e-6` の一致端点では `cap ∈ {round, square}` かつ `width > 0` なら決定的退化キャップ［直径 `width` 円／1 辺 `width` 軸平行正方形］を描き、`cap == butt` または `width == 0` は空図形 `1×1` `Tile::Zero` として 0 除算・`NaN` を防ぐ）
    7. `arrow { x1: f64, y1: f64, x2: f64, y2: f64, headLength: f64 [2.0..=500.0], headWidth: f64 [2.0..=500.0], startHead: bool, endHead: bool }`（軸線端を鏃根元へ後退させて太線時の先端突き抜けを防止。非退化時の鏃翼頂点も `[-32768.0, 32768.0]` 以内を検証し `shape_to_vector_path` 往復不変条件を保証。**0 長さ＆短軸防御**：`hypot < 1e-6` では鏃を描かず `line` の退化規則へ落とし、`startHead + endHead` の合計後退長が軸長を超えるときは比例クランプして軸の反転・`NaN` を防ぐ）
    8. `path { path: VectorPath }`（`VectorPath { subpaths: Vec<VectorSubpath>, fillRule: FillRule [nonZero|evenOdd] }`、`VectorSubpath { closed: bool, nodes: Vec<BezierNode> }`、`BezierNode { anchor: [f64; 2], handleIn: Option<[f64; 2]>, handleOut: Option<[f64; 2]> }`［アンカー基準相対オフセット］、サブパス上限 `4,096`・合計ノード上限 `16,384`、各成分有限かつ `[-32768.0, 32768.0]`）
  - `fill: VectorFill`（`ParamKind::VectorFill`, `Origin::Free`, 既定 `{"kind":"solid","color":[255,255,255,255]}`：`text.render` 共通：`None`｜`Solid`｜`LinearGradient`｜`RadialGradient`）
  - `stroke: Option<VectorStroke>`（`ParamKind::VectorStroke`, `Origin::Free`, 既定 `null`：`{ color: [u8; 4], width: f64 [0.0..=500.0], align: StrokeAlign [center|inside|outside], cap: StrokeCap [butt|round|square], join: StrokeJoin [miter|round|bevel], miterLimit: f64 [1.0..=100.0], dash: Vec<f64> [最大 16 要素、各要素有限かつ 0.0..=32768.0、非空時は総和 >= 1e-3・繰り返し回数 <= 65,536 必須・奇数長は [a,b,c]→[a,b,c,a,b,c] 複製], dashOffset: f64 [有限・-10000.0..=10000.0、周期法正規化] }`）
  - 隠し引数 `scaleLevel: u8`（`ParamKind::Int { min: 0, max: 3, step: 1 }`, `Origin::Source`, 既定 `0`、`ParamSpec.hidden().source().advanced()`）
- **内側・外側ストロークの凍結描画規則（半透明塗り透過ゼロ・境界シームゼロ）**：
  - `center`（開パス・閉パス共通）：塗り描画後に標準幅 `width` で `stroke_path`（`SourceOver`）。
  - `inside`（閉パス専用、開パスは `center` 扱い）：**先に `fill`（ありの場合）を出力 `Pixmap` へ描き**、続けて閉パス（`fillRule` 適用）から生成した `tiny-skia::Mask` でクリップして幅 `2 * width` の `stroke_path` を `SourceOver` で重ねる（外へ 0px はみ出し、塗りより手前に描画）。
  - `outside`（閉パス専用、開パスは `center` 扱い）：不透明・半透明いずれの塗りでも本体内部へのストローク透けと 1px 境界シームを同時に防ぐため、一時 `Pixmap` へ幅 `2 * width` で `stroke_path` を描いたあとパス本体（`fillRule` 適用）を **`BlendMode::Clear`** で厳密に抜き、出力 `Pixmap` 上の `fill`（ありの場合、未描画なら透明）と **`BlendMode::Plus`**（乗算済み加算：内側カバレッジ $c_{\text{in}}$ と `Clear` 後の外側カバレッジ $1 - c_{\text{in}}$ が厳密分割されるため、不透明塗りでは境界合計 $\alpha = 1.0$ でシーム 0、半透明塗りでは本体内部ストローク 0 で透け 0）で合成する。
  - **複合パスの重なり順**：閉サブパスと開サブパスが混在するパス（矢印や複合ベジェパス等）では、全配置（`center` / `inside` / `outside` / 線なし）で一貫して閉パスの塗り＋閉パス線を先に描画し、その上に開パス線・0 長さ退化キャップを `SourceOver` で描画する。
- **パス変換・タイト外接矩形・空図形ガード**：
  - 純粋決定関数 `shape_to_vector_path(&ShapeKind) -> VectorPath` を提供し、矩形・角丸矩形・楕円（$\kappa = \frac{4(\sqrt{2}-1)}{3}$ 4 弧）・多角形・星・線・矢印を等価な 3 次ベジェパスへ変換する（1 手 Undo）。
  - 塗り・線とも実効描画ゼロのときは `1×1` 完全透明 `Tile::Zero`（`Rgba8`）を返す。非空時は幾何本体＋ストロークはみ出しの外接矩形を切り出し、`shape_bounds(&params)` で原点 `(origin_x, origin_y)` と寸法 `(w, h)` を一意決定する。`Preview::Scaled` は `scaleLevel` で `scale_len` 寸法へ直接ラスタライズする。

### 25.4 レイヤー効果 `layer.effects` v1（段 3）

- **操作シグネチャ（D5 案 E-A）**：`layer.effects` v1、1 必須入力 `image: Image`、`Lift::PerFrame`、`MetaAccess::Map`、**`REGION = true`**（E18 タイル境界 1 ビット完全一致・`fallbacks == 0`）、**`Preview::Scaled`**、**`Numeric::Exact`**（全環境 `*` 1 ビット一致、**純整数＋厳密整数 `u64::isqrt` のみ、浮動小数・超越関数ゼロ**）。
  - **恒等**：全 4 効果が `None` または `enabled == false`（または実効不透明度 0）のときは入力を形式・タイル・メタデータともそのまま返す（`SpaceMap::Identity`・`Reach::Same`）。
  - **出力形式と 16 ビット色展開**：1 つ以上の効果が有効なときは `with_alpha(smooth_format(fmt))` とし、有効な効果色のいずれかが無彩色でない（`!(r == g && g == b)`）場合は `GrayA8 → Rgba8`・`GrayA16 → Rgba16` へ昇格する（`infer` で一意決定）。16 ビット出力時の 8 ビット効果色 `[r, g, b, a]` は `imaging::pixels` と統一の厳密展開 **`u16::from(c) * 257`**（`0 → 0`, `255 → 65535`）で扱う。
- **引数 `LayerEffectsParams` と `conformance.rs` / E53 `Origin` 整合**（`#[serde(rename_all = "camelCase", deny_unknown_fields, default)]`、トップレベル 5 キーすべてが `schema().params` と 1:1 一致、`op.parse(&op.schema().defaults())` は全 `null` 恒等で成功）：
  1. `stroke: Option<StrokeEffect>`（`ParamKind::LayerEffectSpec`, `Origin::Free`, 既定 `null`：`{ enabled: bool, position: StrokePosition [outside|center|inside], width: u16 [1..=100], color: [u8; 4], opacity: u8 [0..=100] }`）
  2. `dropShadow: Option<DropShadowEffect>`（`ParamKind::LayerEffectSpec`, `Origin::Free`, 既定 `null`：`{ enabled: bool, offsetX: i32 [-500..=500], offsetY: i32 [-500..=500], blur: u16 [0..=250], spread: u16 [0..=100], color: [u8; 4], opacity: u8 [0..=100] }`）
  3. `outerGlow: Option<OuterGlowEffect>`（`ParamKind::LayerEffectSpec`, `Origin::Free`, 既定 `null`：`{ enabled: bool, blur: u16 [0..=250], spread: u16 [0..=100], color: [u8; 4], opacity: u8 [0..=100] }`）
  4. `innerGlow: Option<InnerGlowEffect>`（`ParamKind::LayerEffectSpec`, `Origin::Free`, 既定 `null`：`{ enabled: bool, blur: u16 [0..=250], choke: u16 [0..=100], color: [u8; 4], opacity: u8 [0..=100] }`）
  5. 隠し引数 **`previewPad: Option<[u32; 4]>`**（`ParamKind::PreviewPad`, `Origin::Source`, 既定 `null`、`ParamSpec.hidden().source().advanced()`：`Preview::Scaled` 段 $k$ のパディング丸め整合用。上流が `text.render` 等の `Dim::AtMost` でも入力寸法に依らず `effects_pad(&full_params)` のみから決定的に注入可能）
- **専用純整数 1ch `u16` 分離ぼかし核（`EdgePad::{Zero, Full}`、浮動小数・超越関数ゼロ）**：
  - 既存 `ops/filter/blur_core.rs` は `clamp-to-edge` 固定かつ `BlurPlan::new` で `math::exp`/`f64::sqrt` を用いるため流用せず、`layer.effects` 専用の純整数 1ch `u16` アルファ平面分離ぼかし核（3 パス `BoxRing` アルゴリズムのみ共有、境界パディングは外側効果 `EdgePad::Zero`［定数 `0`］・内側光彩 `EdgePad::Full`［定数 `65535`］）を凍結する：
    - `blur == 0`：恒等、支持半径 $r_{\text{blur}}(0) = 0$。
    - `blur == 1`：凍結 7 タップ対称整数ガウス重み **`w[0..=3] = [26152, 15862, 3539, 291]`**（和 $26152 + 2(15862 + 3539 + 291) = 65536 = 2^{16}$、実行時 `math::exp` 0 回）、横 1 パス→縦 1 パス、`u64` 積和＋`(sum + 32768) >> 16` 丸め、支持半径 **$r_{\text{blur}}(1) = 3$**。
    - `blur >= 2`：純整数 W3C 箱幅 $d(\text{blur}) = \lfloor (\text{blur} \cdot 192507 + 51200) / 102400 \rfloor$（`u64` 整数乗除のみ）。各パスの窓幅を $w = l + r + 1$ とし、奇数 $d = 2h + 1$ は 3 パス `[(h,h),(h,h),(h,h)]`（窓幅 `[d, d, d]`・**$r_{\text{blur}} = 3h$**）、偶数 $d = 2h$ は `[(h,h-1),(h-1,h),(h,h)]`（窓幅 **`[d, d, d + 1]`**・**$r_{\text{blur}} = 3h - 1$**）。各 1D パスは `u32` 固定小数（`a_u16 << 8`）を `u64` 移動和で蓄積し、そのパスの窓幅 $w$ に対し `(sum + w / 2) / w` で除算して横 3 回→縦 3 回畳み込む（境界外は `EdgePad::Zero`＝`0` または `EdgePad::Full`＝`65535 << 8` を供給）。
- **パディング `effects_pad(p) -> [left, top, right, bottom]` と `SpaceMap`（`Dim::Exact` / `Dim::AtMost`）**：
  - $p_{\text{stroke}} = \text{width}$（`outside`）｜$\lceil \text{width}/2 \rceil$（`center`）｜$0$（`inside`）、$p_{\text{og}} = \text{spread}_{\text{og}} + r_{\text{blur}}(\text{blur}_{\text{og}})$、$r_{\text{ds}} = \text{spread}_{\text{ds}} + r_{\text{blur}}(\text{blur}_{\text{ds}})$ として、
    - $\text{left} = \max(p_{\text{stroke}},\; p_{\text{og}},\; \max(0, r_{\text{ds}} - \text{offsetX}))$
    - $\text{right} = \max(p_{\text{stroke}},\; p_{\text{og}},\; \max(0, r_{\text{ds}} + \text{offsetX}))$
    - $\text{top} = \max(p_{\text{stroke}},\; p_{\text{og}},\; \max(0, r_{\text{ds}} - \text{offsetY}))$
    - $\text{bottom} = \max(p_{\text{stroke}},\; p_{\text{og}},\; \max(0, r_{\text{ds}} + \text{offsetY}))$
  - `previewPad` 指定時は `effective_pad[i] = max(previewPad[i], effects_pad(p)[i])` を使用する。
  - **出力形と `SpaceMap`**：入力が `Dim::Exact(iw) × Dim::Exact(ih)` なら `infer` で `Dim::Exact(iw + l + r) × Dim::Exact(ih + t + b)` と `SpaceMap::Affine { m: IntAffine::translate(l, t), out }` を返す。入力が `Dim::AtMost(bw) × Dim::AtMost(bh)`（上流 `text.render` 等）なら `infer` で `Dim::AtMost(bw + l + r) × Dim::AtMost(bh + t + b)`（`Limits::check` 検査）と **`SpaceMap::Unknown`** を返し、実行時に `Applied.space = Some(SpaceMap::Affine { m: IntAffine::translate(l, t), out: Size { w: actual_iw + l + r, h: actual_ih + t + b } })` を確定する（`image.trim_alpha` の `settle` 契約と同一）。
- **有界窓 2 パス Meijster 真円 EDT＋Gustavson `edtaa3` 3×3 サブピクセル境界オフセット・2 層分離（主輪郭パス＋孤立半透明コアパス）・厳密 E18 ハロー和（純整数 `Q8` 凍結）**：
  - **2 層分離シード集合（ソフトエッジ遮蔽崩壊 0・勾配穴／二重輪郭／裾漏れ 0・斜め階段ジャギー 0・半透明内部非汚染）**：16 ビット正規化アルファ $a(x, y) \in [0, 65535]$（画像外は外側効果 `0`・内側光彩の反転平面 $m_{\text{inv}} = 65535 - a$ は `65535` パディング）に対し、EDT を **主輪郭パス**（50% 輪郭および隣接 1px AA 境界）と **孤立半透明コアパス**（50% 未満の薄塗り図形・ドット・低不透明度ブラシ芯）の 2 層へ分離し、最終的に **`max(c_pri, c_iso)`**（`spread`/`choke` 膨張系は `.max(a_here)` を併用して緩やかな勾配裾の収縮を防止）で統合する：
    - **主輪郭パス（`alpha` 窓内に $a \ge 32768$ が存在するとき実行）**：
      - 外向きシード $S_{\text{out}}^{\text{pri}}$：**`a > 0 && max_3 >= 32768`**（$a \ge 32768$ の全画素＋50% 輪郭直外の AA 画素。2px 以上離れた極低アルファ裾 $a = 1$ 等をシードから除外し、不透明本体の外向き効果・反転 `InnerGlow(choke > 0)` の遮蔽崩壊を防ぐ）。
      - 内向きシード $S_{\text{in}}^{\text{pri}}$：**`a < 32768 || (a < 65535 && min_3 < 32768)`**（50% 輪郭の外側すべて＋50% 交差 AA 境界画素。20px 等の緩やかな勾配でも符号付き距離が単調連続となり、`Outside` 空白穴・`Center`/`Inside` 二重輪郭を生まない。一様半透明 $32768 \le a < 65535$ 内部は $\min_3 \ge 32768$ のため非シードのまま内部非汚染を保つ）。
      - **Gustavson 3×3 サブピクセル境界オフセット（純整数 `Q8`）**：寄与重み $w_s = 256$（1.0）。3×3 近傍アルファの Sobel 勾配 $(g_x, g_y)$ と純整数 `u64::isqrt` 正規化による Gustavson 局所境界オフセット $\delta_{\text{out}}(x, y) = \text{edge\_df\_Q8}(g_x, g_y, a(x, y)) \in [-128, +128]$（単位 `1/256 px`、$a = 32768$ で $0$・$a < 32768$ で正・$a > 32768$ で負）を用い、$S_{\text{out}}^{\text{pri}}$ 画素は $a \ge 32768$ なら $d_{\text{out,Q8}} = 0$・$a < 32768$ なら $d_{\text{out,Q8}} = \max(0, \delta_{\text{out}}(x, y))$、非シード画素は最近接 $S_{\text{out}}^{\text{pri}}$ サイト $(x_s, y_s)$ に対し $d_{\text{out,Q8}} = \max(0, \text{isqrt}(D_{\text{out}}^2 \ll 16) + \delta_{\text{out}}(x_s, y_s))$ とする。内向きは $a < 32768$ なら $d_{\text{in,Q8}} = 0$、$S_{\text{in}}^{\text{pri}}$ 交差 AA 画素は $d_{\text{in,Q8}} = \max(0, -\delta_{\text{out}}(x, y))$、それ以外の内部画素は最近接 $S_{\text{in}}^{\text{pri}}$ サイト $(x_i, y_i)$ に対し $d_{\text{in,Q8}} = \max(0, \text{isqrt}(D_{\text{in}}^2 \ll 16) - \delta_{\text{out}}(x_i, y_i))$ とする。`Center` の符号付き距離絶対値は $a \ge 32768$ で $d_{\text{in,Q8}}$・$a < 32768$ で $d_{\text{out,Q8}}$ とする。
    - **孤立半透明コアパス（EDT 領域内に `0 < a < 32768 && a == max_3` が 1 画素以上存在するときのみ実行、通常の不透明／1px AA／ソフトエッジ／単調勾配では完全スキップで 0 コスト）**：
      - 外向きシード $S_{\text{out}}^{\text{iso}}$：**`0 < a < 32768 && a == max_3`**（50% 未満の局所極大／平坦核のみ。ソフトエッジや 20px 等の単調勾配の下り裾では常に $a < \max_3$ のためシード化されず、分離二重リングを生まない）。内向きシード $S_{\text{in}}^{\text{iso}}$：**`a == 0`**。
      - 寄与重み $w_s(a) = \min(256,\; \lfloor (a \cdot 256 + 16384) / 32768 \rfloor)$、非シード画素の距離は 0.5px 画素中心補正 $d_{\text{iso,Q8}} = \max(0,\; \text{isqrt}(D^2 \ll 16) - 128)$（シード上は `0`）とし、一様半透明図形（例：`alpha = 64`）の `width = 1` を含む全配置で不透明図形と一致する幾何幅と連続性を保つ。`apply_stroke_stage` では主輪郭パスの `MeijsterPass1` を破棄してから直列実行し、`work_bytes` 予算超過を防ぐ。
  - **2 パス Meijster EDT（最近接サイト記録）**：
    - パス 1（列方向）：上下走査で最寄りシードサイトまでの垂直距離 $G(x, y)$（上限 $R_{\text{edt}} + 3$ 飽和）と行座標 $Y_s(x, y)$ を $O(1)/\text{px}$ で算出（同距離タイは上端優先）。
    - パス 2（行方向）：整数放物線下側包絡線スタック走査で厳密ユークリッド距離の 2 乗 $D^2(x, y) = (x - x_s)^2 + G(x_s, y)^2$ と最近接サイト $(x_s, y_s)$ を $O(1)/\text{px}$ で算出（同距離タイは左端優先）。
  - **厳密 E18 ハロー和と同一タイル核**：出力タイル端から距離 $R_{\text{edt}}$ の最近接サイトの 3×3 Sobel／シード判定参照は最大 $+3\text{ px}$ 外側を読み、`Outside`・`Inside` 境界線はいずれも $W = 1$ 時も対称打ち切り係数（`384 - d_Q8`＝`1.5 px`、半径 2）を参照する。各効果の入力ハローを **`Outside`/`Inside` 境界線 `max(W, 2) + 3`**・**`Center` 境界線 `ceil(W / 2) + 3`**・**膨張あり（`s > 0`）`r_blur(b) + s + 3`**・**膨張なし（`s == 0`、EDT 非実行）`r_blur(b)`** と凍結し、**`apply` と `apply_region` が完全に同一のタイル単位有界窓カーネルを実行する**ことで E18 1 ビット一致・`fallbacks == 0` を数学的に保証する。
  - **ゼロタイル短絡**：要求入力窓が画像外、または透過形式（`Rgba*`/`GrayA*`・`palette[0][3] == 0` の `Indexed8`）で全 `Tile::Zero` なら出力タイルを $O(1)$ で `Tile::Zero` とする（`Rgb*`/`Gray*` の `Tile::Zero` は不透明黒のため短絡しない。内側光彩も本体アルファと乗算されるため透過窓の出力は厳密に `Tile::Zero`）。
- **4 効果の凍結合成順と境界線 3 配置の数式（下→上、純整数乗算済み `imaging::blend_w3c` 共有）**：
  1. **ドロップシャドウ**：`(offsetX, offsetY)` シフト済み入力アルファ → `spread > 0` 2 層分離真円 EDT 膨張（主輪郭 $\operatorname{clamp}(s \cdot 256 + 128 - d_{\text{out,Q8}}^{\text{pri}}, 0, 256)$ と孤立コア $\lfloor(\operatorname{clamp}(s \cdot 256 + 128 - d_{\text{out,Q8}}^{\text{iso}}, 0, 256) \cdot w_s + 128)/256\rfloor$ および元アルファ $a_{\text{here}}$ の最大値） → `blur > 0` 純整数 1ch ぼかし（`EdgePad::Zero`） → 着色。
  2. **外側光彩**：入力アルファ → `spread > 0` 2 層分離真円 EDT 膨張 → `blur > 0` 純整数 1ch ぼかし（`EdgePad::Zero`） → 着色してドロップシャドウ上へ `source-over`。
  3. **外側境界線**（`position == Outside`）：不透明本体 AA エッジの 4% 透過シーム防止と半透明本体内部への色漏れ防止を同時に満たすため、主輪郭・孤立コアの各パスで $c_{\text{outer}} = \lfloor(\operatorname{clamp}(W \cdot 256 + 128 - d_{\text{out,Q8}}, 0, 256) \cdot w_s + 128)/256\rfloor$・本体内部抜き係数 **$c_{\text{inner}} = \operatorname{clamp}(384 - d_{\text{in,Q8}}, 0, 256)$**（$d_{\text{in,Q8}} \le 128$［`0.5 px`］の全 AA 境界画素でフル `256`＝シーム 0%、$d_{\text{in,Q8}} \ge 384$［`1.5 px`］で厳密 `0`＝半透明内部漏れ 0%）の積 $c_{\text{out}} = \lfloor(c_{\text{outer}} \cdot c_{\text{inner}} + 128) / 256\rfloor$ を求め、両パスの最大値 $\max(c_{\text{out}}^{\text{pri}}, c_{\text{out}}^{\text{iso}})$ を着色して本体の下へ `source-over`。
  4. **レイヤー本体**：元画素を `(left, top)` 平行移動して `source-over`。
  5. **内側光彩**（本体アルファでクリップ）：反転アルファ $m_{\text{inv}} = 65535 - a$（**画像外定数 `65535` パディング**） → `choke > 0` 反転側 2 層分離真円 EDT 膨張（主輪郭＋孤立コア＋$m_{\text{inv}}$ の最大値） → `blur > 0` 純整数 1ch ぼかし（**`EdgePad::Full`**） → 本体アルファ $a$ × `opacity` を乗じて本体上へ `source-over`（本体外 $a = 0$ への漏れ 0%）。
  6. **内側／中央境界線**（最前面）：`Inside` は主輪郭・孤立コアの各パスで内側距離帯 $c_{\text{band}} = \operatorname{clamp}(W \cdot 256 + 128 - d_{\text{in,Q8}}, 0, 256)$ へ `Outside` と完全対称の外側打ち切り係数 **$c_{\text{inside,outer}} = \operatorname{clamp}(384 - d_{\text{out,Q8}}, 0, 256)$**（鮮鋭／1px AA 図形では全 $a > 0$ 画素で `256`＝シーム 0%、緩やかな勾配では $d_{\text{out,Q8}} \ge 384$［`1.5 px`］の外側フェザー裾漏れ 0%）を掛けた $c_{\text{in}} = \lfloor(c_{\text{band}} \cdot c_{\text{inside,outer}} + 128) / 256\rfloor$ の最大値 $\max(c_{\text{in}}^{\text{pri}}, c_{\text{in}}^{\text{iso}})$ へ本体アルファ $a$ を乗じて `source-over`；**`Center` は対称半幅 $W_{\text{half,Q8}} = W \times 128$**（`width = 1` で外 0.5px＋内 0.5px、`Outside` と明確分離）による $c_{\text{center}} = \lfloor(\operatorname{clamp}(W_{\text{half,Q8}} + 128 - |\text{sd}_{\text{Q8}}|, 0, 256) \cdot w_s + 128)/256\rfloor$ の両パス最大値を `source-over`。
- **`Reach`・`work_bytes`・`Preview::Scaled`**：
  - `Reach::Effects`（非対称パディング平行移動＋各有効効果の厳密ハロー和 `halo_left`/`halo_top`/`halo_right`/`halo_bottom`）：`backward`／`forward` とも 1 画素の漏れなし（`fallbacks == 0`、`reach_is_sound` 性質テスト常時検証）。
  - `work_bytes`：タイル当たり基本作業領域（16 ビットアキュムレータ・出力タイル・本体アルファ）と有効ステージ最大ピーク（有界窓 `u16` アルファ＋Meijster `g`/`ys`＋1ch `BoxRing`）の和を `per_task` 申告（全大型確保 `try_reserve_exact`）。
  - `Preview::Scaled`：幅・ぼかし・スプレッド・チョーク・オフセットを $2^{-k}$ 縮小（非ゼロ幅・ぼかしは最小 `1` 維持）し、等倍 `effects_pad(&p)` から `layer.blend::scale_point` と一貫丸めした隠し **`previewPad: Option<[u32; 4]>`** を注入する。

### 25.5 レイヤー木統合・実寸解決・0 ドリフト `effects_pad`・`ClippedBase`・OS フォント取り込み・PSD・レシピ（段 4）

- **文書スキーマ `5 → 6`（`crates/kura-engine/src/doc.rs`）**：
  - `LayerRole` に `Text`（JSON `"text"`）・`Shape`（JSON `"shape"`）を追加し、`SCHEMA` を `5 → 6` へ上げる（`SCHEMA_STEPS` に `5 → 6` 無変換移行を追加。既存スキーマ 5 文書は 1 ビット不変で読み込み、古い Kura がスキーマ 6 を誤読しない契約を守る）。
- **`Dim::AtMost`（`text.render` 枝）の実寸解決契約（`layers/tree.rs`・`layers/ops.rs`）**：
  - 既存の `port_exact_dims` は `w.max()/h.max()` を返し、`layers/ops.rs`（移動・拡大縮小・変形・ワープ）は `Dim::Exact` のみを受理するため、`text.render` の `Dim::AtMost` 出力ではバウンディングボックス・移動・自由変形 `⌘T`・ワープが破綻する。
  - これを防ぐため `resolve_port_image_dims_and_fmt(g, plan, shapes, inputs, limits, port) -> Option<(u64, u64, PixelFormat)>` を導入し、① `Dim::Exact` ポートは即返し、② `Dim::AtMost` ポートは軽量決定関数 `text_layout_metrics`・`shape_bounds` および下流 `layer.effects`（`±effects_pad`）・`image.transform`・`image.warp`・`image.resize`・寸法保存操作の決定的寸法伝播から実寸法 `(w, h, fmt)` を解決して `LayerSummary.{width, height}`・`layer_thumb`・`layers/ops.rs` へ一貫供給する（`Dim::AtMost::max()` 上界を UI バウンディングボックスへ絶対に出さない）。
- **レイヤー枝のカノニカル順・`inspect_branch`・`ClippedBase` への `layer.effects` 配置契約（`crates/kura-core/src/edit/editor/layers/{mod,tree,ops}.rs`）**：
  - 通常枝構成：`source (text.render | shape.render | image.blank | Fixed | IsolatedGroup) → [paint.actions] → [transform_chain: resize / transform / warp / liquify] → [layer.effects] → layer.blend`。
  - **`ClippedBase`（クリッピング基底）への `layer.effects` 配置契約**：クリッピング子（`atop` 鎖）が基底の影や光彩へクリップ漏れするのを防ぐため、`ClippedBase` の `layer.effects` は `B0 → L0_place(l0_offset) → atop_1 → ... → atop_k` の**直後かつ外側 `layer.blend`（`node`）の直前**に配置する。`B0`〜`atop_k` は既にキャンバス座標系にあるため、外側 `layer.blend`（`node`）は **`offset == (-left, -top)`**（`effects_node` 無効時は `(0, 0)`）を持ち、`l0_place.offset` は基底本体位置のまま保持する。`parse_graph` は `detect_clipped_base` 呼び出し前に `node.inputs[1]` 直前の排他 `layer.effects`（有効・無効を問わず）を剥離して `ClippedBase` の `effects_node` として認識し、効果更新・`SetEnabled`・削除時は外側 `node.offset` のみを `(-left, -top)` へ原子補償する。
  - 通常枝の `inspect_branch` も最末尾の排他 `layer.effects`（**有効・無効を問わず吸収**し、無効化時の `effects_node` 喪失と `SetEnabled` 補償漏れを防ぐ）を剥離し、続けて既存の `[transform_chain]` を剥離して、根元から `LayerKind::{Text, Shape, Pixel, Image, IsolatedGroup}` を判定する。
  - `LayerSummary` に省略可能フィールドを追加：`text_node: Option<NodeId>`・`shape_node: Option<NodeId>`・`effects_node: Option<NodeId>`・`effects_enabled: bool`（レイヤー行 `fx` バッジ用）・`effects_pad: Option<[u32; 4]>`（`[left, top, right, bottom]`、`effects_node` 有効時の実拡張量）・`text_origin: Option<[i64; 2]>`・`shape_origin: Option<[i64; 2]>`・`has_downstream_transform: bool`・`text_font_hashes: Option<Vec<String>>`（段 5 追加：`[主, 補助1..=7]` フォントの BLAKE3 ハッシュ列）。
- **0 ドリフト `SetMultiParams` 同期式・`SetEnabled` 補償・下流変形済み再編集**：
  - 通常枝では常に $\text{blend.offset} = (\text{anchor}_x + \text{origin}_x + \text{expand\_origin}_x - \text{effects\_pad.left},\; \text{anchor}_y + \text{origin}_y + \text{expand\_origin}_y - \text{effects\_pad.top})$ を維持し、`ClippedBase` では `outer_blend.offset = (-effects_pad.left, -effects_pad.top)` を維持する。
  - 効果更新時は `Edit::SetMultiParams` で `layer.effects` 引数と対象 `layer.blend.offset` を 1 手原子更新し、操作タブ等から `effects_node` の `enabled` 切替（`SetEnabled`）または削除が行われた場合も `Editor` が `effects_pad` 差分を検知して `layer.blend.offset` を原子補償する（1 手 Undo・本体位置 0 ドリフト）。
  - 移動ツール（`V`）・自由変形（`⌘T`）・ワープのキャンバスバウンディングボックスは `blend.offset + (effects_pad.left, effects_pad.top)` かつ `(width - left - right, height - top - bottom)`（`ClippedBase` は `l0_place.offset` と基底本体寸法）の **レイヤー本体矩形** に吸着し、影や光彩の広がりで選択枠が膨張・ズレるのを防ぐ。
  - **下流に変形チェーンがある文字／図形の再編集**：文字内容・書体・色・塗り・線等の非破壊再編集はそのまま許可し（下流変形を通した結果へ即反映）、外接寸法の変化により下流の正規化変形枠が追従する旨を案 L4 編集面へ控えめに注記する。キャンバス上の直接ボックス幅ドラッグ・図形ハンドル操作は下流幾何変換越しでは 1:1 座標逆写像が非線形になるため、案 L4 編集面から安全に編集する（または変形を外してから直接操作する）規則とする。
  - レイヤー効果の対象種別は **文字・図形・画素・画像・分離グループ（およびそれらの `ClippedBase`）** とする（調整レイヤー・通過グループは背骨全画素合成・出口直結のため効果対象外とし、案 L4 は既存の **`［調整｜マスク］`** のままとし、`［fx］` 押下時に対象外案内を表示する）。
- **OS フォントのオンデマンド 1 ファイル重複排除取り込み（D3 案 O-A）**：
  - `kura-mac` に CoreText（`CTFontManagerCopyAvailableFontURLs`＋`CTFontManagerCreateFontDescriptorsFromURL`）によるシステムフォント列挙（`family`・`style`・`postscriptName`・`path`・`faceIndex`・`format`・`supported`・`unsupportedReason`）IPC `fonts_list_system` と、ライブラリ内フォント一覧＆文字レイヤー対応可否 IPC `fonts_list_library` を追加する（WOFF2・`sbix`/`CBDT`/`EBDT` 等のビットマップ専用絵文字フォント・`128 MiB` 超過ファイル［`Apple Color Emoji.ttc` 等］は `supported: false` かつ理由付きで返す）。
  - オンデマンド取り込み IPC `fonts_import_system(path)` は、選択された 1 ファイルのみを既存の `ingest_guard`＋APFS `reflink_or_copy`＋BLAKE3 `find_owner` 重複排除パイプラインへ同期実行して `(item_id, hash)` を返し、文書の `InputRole::Fixed { hash }` スロットへ結ぶ（同一フォントの再選択で重複アイテムを作らず、セッション破棄・Undo 時は既存 `unreferenced == 0` 規則を守る）。
- **PSD 書き出し & レシピ一括 E4**：
  - `export_psd.rs`（`psd-kura-enc/1`）：ADR-264 承認案 E1 に従い、文字・図形・レイヤー効果（および下流変形）はすべて枝適用後の画素レイヤーとして非ゼロ外接矩形トリム書き出しし、外部アプリでの 100% 見た目一致を保証する。
  - レシピ一括 E4：`shape.render`（0 入力・全引数 `Origin::Free`）＋`layer.effects`（1 入力・全引数 `Origin::Free`）を含む文書は `RECIPE_SCHEMA 1` のまま `Recipe::from_doc` → `.kurarecipe` 往復 → 異サイズ一括適用（E4 1 バイト一致）に対応する。`InputRole::Fixed` フォントを参照する文字レイヤーを含む文書は、既存の `RECIPE_SCHEMA 1` 固定素材規則（ADR-260 (2)）に従いレシピ保存時に案内拒否とする。

### 25.6 画面と操作（段 5〜段 6、正本は `docs/design.md` §3.1・§4・§6）

- 確認用インタラクティブモック：`docs/design/mockups/ImageTextShapes.html`（`1280×800`・`960×600` 切替、4 シナリオ切替、実動作するインライン文字編集・フォントピッカー「ライブラリ｜この Mac」2 タブ・図形 7 種ハンドル・3 次ベジェパス編集・レイヤー効果 4 種リアルタイム描画＆`fx` バッジ＆本体吸着枠、選択範囲 2 段カプセル実寸再現、自動レイアウト自己検証 `runLayoutAudit` 付き）。
- 左端縦ガラスツールレールは **12 枠・実高 `462px`・区切り 2 本** を完全維持（案 R-A1：`手のひら (H)` を枠 1 `移動・変形・ナビ組` へ統合、枠 9 `修正・修復組` 3 群統合、枠 10 `文字 (T)` 単独枠、枠 11 `図形・パス組 (U / P)`、ドット絵用は `ドットペン (⇧B)` へ名称統一）。
- 案 L4 フローティング・ガラス編集面（幅 `300px`）を多タブ拡張し、文字=`［文字｜効果｜マスク］`・図形=`［図形｜効果｜マスク］`・調整=`［調整｜マスク］`（効果対象外、`［fx］` 押下時は案内表示）・画素／画像／分離グループ=`［効果｜マスク］` を一貫したガラス面で操作する。

### 25.7 性能目標（NFR-11・16・17）・OS フォント非依存決定性・E4・ファズ（段 7・ADR-271）

- `bench_edit`（`--only 11,16 --group text_shapes`）で 24MP 段 2 の文字レイヤー（日英混在 40 字横書きボックス・縦書き `vrt2`/`vert`・10 層最上段文字）・図形／3 次ベジェパス 16 頂点・レイヤー効果 4 種同時（`SetMultiParams` `effects_pad` 同期）・文字＋効果連結枝の全 7 ケースを 3 スレッド静穏回 3 回計測し、全件 NFR-11（p95 **0.62〜5.53 ms** ≪ 25 ms、21/21 達成）および NFR-16（1/3/16 スレッド＋一括 PNG 1 バイト一致、21/21 達成）を確認した（詳細は `docs/architecture.md` §13・ADR-271）。
- 同一文書と固定素材フォントから OS フォント DB 非参照で 1 ビット完全一致する決定性テスト（エンジン独立／1・3・16T／TTF⇔WOFF1／JSON 往復／`shape_to_vector_path` および `kura-core` 独立ライブラリ間）、`shape.render`＋`layer.effects` 異サイズレシピ一括 E4（20/20 1 バイト一致）、24MP＆常時 CI `mem_smoke`（4 GiB＆見積以内・終了後 0/0 B・狭予算 128 MiB `Limit` 安全拒否）、および新設構造化ファズ `m25_args`＆`font_decode`＋`document`/`doc_parts`/`recipe` 長時間リリースファズ（計 13,746,956 回、異常 0 件）・`fuzz/` nightly コンパイル通過を確認した。

### 25.8 段割り計画と進捗

- **段 1（済・2026-12-25）**：`Value::Font` / `Shape::Font` / `FontCodec`（`font-kura-dec/1`：TTF/OTF/TTC/WOFF1）・`Limits::max_font_bytes`・`render/preview.rs` 3 箇所＆`imaging/color.rs` 素通し・`InputGen::Font`＋文字組版・描画 `text.render` v1（`MetaAccess::Write`・タイト `Dim::AtMost` 推論・論理順折り返し→行別 BiDi・アンカー原点 `(origin_x, origin_y)` `text_layout_metrics`）、`goldens/text.render/v1.jsonl`（9 行）・`goldens-codecs/font-kura-dec@1.jsonl`（3 行）新設、受け入れテスト E86（`tests/m25_stage1.rs` 12 本＋`#[ignore]` 24MP 段 2 3T p95 `0.82 ms`）。
- **段 2（済・2026-12-25）**：図形 7 種・3 次ベジェパス `shape.render` v1（`MetaAccess::Write`・`ParamKind::{ShapeSpec, VectorStroke}`・塗り 4 種・線 3 配置［`outside` `Clear`＋`Plus`・`inside` マスククリップ・閉パス後開パス統一重なり順］・0 長さ＆短軸防御・`shape_to_vector_path`＆`shape_bounds`・256×256 固定タイル `par_blocks` 並列ラスタライズ）、`goldens/shape.render/v1.jsonl`（10 行）新設、受け入れテスト E87（`tests/m25_stage2.rs` 11 本＋`#[ignore]` 24MP 全面グラデ段 2 3T p95 `11.46 ms`）。
- **段 3（済・2026-12-25）**：レイヤー効果 `layer.effects` v1（4 効果凍結順・2 層分離有界窓 2 パス Meijster 真円 EDT［主輪郭パス Gustavson 3×3 サブピクセル AA＋孤立半透明コアパス］・専用純整数 1ch ぼかし核・厳密 E18 ハロー和 `Reach::Effects`・`Center` 対称半幅・`Outside` 内部非汚染＆シーム 0%・`Inside` 外側フェザー遮断・内側光彩 `65535` 外側定数パディング・隠し `previewPad`・`Numeric::Exact`・`REGION = true`・透過限定 `Tile::Zero` 短絡）、`goldens/layer.effects/v1.jsonl`（11 行 `"target": "*"`）新設、受け入れテスト E88（`tests/m25_stage3.rs` 11 本＋単体 3 本＋`#[ignore]` 24MP 段 2 4 効果同時 3T p95 `3.11 ms`）。
- **段 4（済・2026-12-25）**：`kura-core`／`kura-mac`／IPC 統合（スキーマ `5 → 6` `LayerRole::{Text, Shape}`・`resolve_port_image_dims_and_fmt` 冷キャッシュ実寸解決・`layers/tree.rs` 枝カノニカル順＆無効化 `layer.effects` 排他吸収＆`ClippedBase` 効果・`SetMultiParams`／`compensate_effects_edit` 0 ドリフト原子補償・`kura-mac` CoreText 列挙 `fonts_list_system`＆`fonts_import_system`＆`fonts_list_library`・`export_psd` E1 焼き込み往復・図形＆効果レシピ異サイズ一括 E4・DTO & `bindings.ts` 同期）、受け入れテスト E89（`text_shapes_tests` 9 本＋`kura-mac` `fonts` 5 本＋`kura-app` DTO 往復テスト）。
- **段 5（済・2026-12-25）**：画面前半（左ツールレール 12 枠 `462px` 案 R-A1［枠 1 `H` 統合・`ドットペン (⇧B)`・枠 9 3 群統合・枠 10 `文字 (T)`・枠 11 `図形・パス組 (U/⇧U/P)`］・キャンバス上インライン文字編集［ポイント／ボックス・IME 保護・単文字キー＆`⌫` 遮断・`Escape` ポップオーバー優先・ボックス幅ハンドル＆`hasDownstreamTransform` 抑止］・フォントピッカー 2 タブ「ライブラリ｜この Mac」［遅延 OS 取得キャッシュ・1 ファイル同期取込・TTC `faceIndex` チップ・非対応理由］・下部ガラスカプセル・疎結合案 L4 `ImageFloatingEditor`＋`LayerEditorBody`［`［文字｜効果｜マスク］`・調整は `［調整｜マスク］` 厳守］・フロント結合テスト 24 本）。
- **段 6（済・2026-12-25）**：画面後半（`Step::UpdateShapeLayer::anchor_delta` 1 手原子リサイズ・図形 7 種ドラッグ作成＆キャンバスハンドル編集［8 方向／角丸半径／星内径比／線・矢印始終点］・ベクターペン `P` 3 次ベジェパス作成＆アンカー／接線編集［滑らか連動／`⌥` 独立折れ角 cusp／8px 閉路／ダブルクリック重複除去／`⌫` アンカー優先削除］・下部カプセル＆`ShapeDetailPopover`/`PenDetailPopover`・疎結合案 L4 `図形`/`効果` タブ［4 効果個別切替・ライブ `preview → step`・`RemoveLayerEffects`］・右パネル `fx` バッジ＆`.addBar` `［fx］` ボタン・`effectsPad` 除外本体吸着枠［通常＆`ClippedBase`］・狭窓 `960×600` 非重畳、`ImageShapesAndEffectsStage6.test.tsx` 23 本）。
- **段 7（済・2026-12-25）**：24MP 実測（`bench_edit --only 11,16 --group text_shapes` 7 ケース × 3 回＝21/21 全達成 p95 `0.62〜5.53 ms`・NFR-16 21/21 全一致）・OS フォント非依存 1 ビット決定性テスト（`tests/m25_stage7.rs`＋`kura-core` 独立ライブラリ間）・図形＆効果異サイズ一括 E4（`bench batch --text-shapes` 20/20 1 バイト一致）・24MP＆常時 CI `mem_smoke`（24MP 通し `139.3 MiB`・エディタ `139.3 MiB`・終了後 `0/0 B`・狭予算 `128 MiB` `Limit`）・構造化ファズ `m25_args`（60 秒・91,324 回）＆`font_decode`（60 秒・2,420,660 回）＋`document`/`doc_parts`/`recipe`（各 30 秒、計 `13,746,956` 回 異常 0 件・nightly 通過）・締めドキュメント（E90・ADR-271）。

### 25.9 各段の実装記録

- **段 1（2026-12-25）**：
  - 既存 `Cargo.lock` 同梱の `harfrust = "=0.12.0"`・`skrifa = "=0.44.0"`（`std`）・`tiny-skia = "=0.12.0"`（`std`, `simd`）・`unicode-bidi = "=0.3.18"`・`unicode-vo = "=0.1.0"` を `crates/kura-engine/Cargo.toml` へ直接固定指定（`Cargo.lock` への新規クレート追加 0）。
  - `value/font.rs`（`FontData`・`FontFormat`）・`shape.rs`（`ValueKind::Font`・`Shape::Font`）・`limits.rs`（`Limits::max_font_bytes = 128 MiB`）・`codec/font.rs`（`FontCodec` `font-kura-dec/1`：`ttf`/`otf`/`ttc`/WOFF 1.0 決定的 SFNT 展開、`woff2`・`sbix` 等ビットマップ専用フォントは `Unsupported`）・`codec/formats.rs`・`render/preview.rs` 3 箇所＆`imaging/color.rs` 素通し・`testing/font_gen.rs`（`InputGen::Font` / `FileGen::Font` 決定的合成 TTF/可変 TTF/補助 TTF/2 face TTC/WOFF1/`sbix` 専用 TTF）を実装。
  - `ops/vector.rs`（`VectorFill`・`GradientStop`・`StrokeJoin`・決定的純整数逆乗算 `pixmap_to_raster`）と `ops/text/render.rs`（`text.render` v1・`text_infer_bounds`・`text_layout_metrics`・`TextRenderParams` 全 16 キー・新規 `ParamKind` 5 種）を実装。半透明塗り／塗りなし＋縁取りでは一時 `Pixmap` で本体を `BlendMode::Clear` 抜き後に `BlendMode::Plus` 合成して内部透けと AA シームをゼロにし、`StrokeJoin::Miter` は `path.stroke` 実外接矩形で極太幅でも偽 `Limit` を回避。
  - `goldens/text.render/v1.jsonl`（9 行）・`goldens-codecs/font-kura-dec@1.jsonl`（3 行：Standard TTF と WOFF 1.0 展開が 1 ビット同一ダイジェスト）を新設し、`src/ipc/bindings.ts`・`src/features/editor/opsCatalog.ts`・`src/i18n/ja.ts`・`opsCatalog.test.ts` を同期。
  - `tests/m25_stage1.rs`（E86 テスト 12 本：C1/m2 SFNT・TTC DoS 防御＆WOFF1 トレーラ上限、M1 縦書き 90° 回転 `y_offset` 方向、M2 負 `letterSpacing` `Point`/`Box` 折り返し、M3 BiDi 複スカラークラスタ非脱落・m1 非フォント `BadInput` 回帰含む）および `#[ignore]` 24MP 段 2 文字プレビュー（6000×4000 背景＋日英混在 40 字ボックス折り返し・グラデ塗り・縁取り、`--release`・3 スレッド）：**p50 `0.74 ms`・p95 `0.82 ms`・max `0.93 ms`**（NFR-11 目標 `≤ 25 ms` を大幅達成）。
- **段 2（2026-12-25）**：
  - `ops/shape/{mod,render}.rs` に `shape.render` v1（0 入力・`MetaAccess::Write`・`Preview::Scaled`・`Numeric::Float`・`Dim::Exact` 推論）と公開純粋関数 `shape_to_vector_path(&ShapeKind) -> VectorPath`・`shape_bounds(&ShapeRenderParams) -> Result<ShapeBounds, EngineError>`、および `op.rs` の新規 `ParamKind::{ShapeSpec, VectorStroke}` を実装。全 7 プリミティブ（`rect`/`roundedRect`/`ellipse`/`polygon`/`star`/`line`/`arrow`）と自由 3 次ベジェパス（サブパス上限 `4,096`・合計ノード上限 `16,384`）を単一の `VectorPath` パイプラインで描画し、`shape_to_vector_path` 変換前後で全 7 種 1 ビット完全一致を保証。超越関数は `crate::math::{sin, cos}` のみを使用。
  - 破線展開込みのストローク輪郭を `par_blocks` 前に 1 回構築（`catch_unwind` 保護、等倍・非破線・`Miter` では外接矩形計測時の輪郭を再利用して二重構築を回避）した上で `Raster::from_tile_fn` の 256×256 固定タイル単位で L2 キャッシュ常駐並列ラスタライズ（内部タイルの `outside` `Clear`/`Plus` ゼロ短絡、全配置で閉パス塗り／線の後に開パス線・退化キャップを統一重なり順で描画）を実装。`expand_stroked_bounds` は `Miter` 時も必ず `b ± pad`（`Square` キャップ有効時は `half_w * √2`）を合併して鋭角ベベル折り返し時の破線キャップ欠けを防ぎ、`work_bytes` は基底パス・破線展開・`PathStroker` `inner`/`outer` ピーク・構築済みストローク輪郭を `shared` へ、タイル作業バッファと `tiny-skia::Pixmap::fill_path` のタイル毎 `Path::clone` 分を `per_task` へ保守計上する。あわせて `ops/vector.rs` に 65,024 組全数 1 ビット同値の除算レス逆乗算 `UNPREMUL_RECIP`（および `VectorFill::None` の未知フィールド厳格拒否 `VectorFillWire`）を導入。
  - `goldens/shape.render/v1.jsonl`（10 行）を新設し、`src/ipc/bindings.ts`・`src/features/editor/opsCatalog.ts`・`opsCatalog.test.ts`・`src/i18n/ja.ts`・`tests/{param_origin,preview,random_docs}.rs` を同期。
  - `tests/m25_stage2.rs`（E87 テスト 11 本：7 図形＋開／閉ベジェパス＋`nonZero`/`evenOdd`、塗り 4 種＋空 `1×1` `Tile::Zero`、`center`/`inside`/`outside`［半透明内部透け 0・不透明楕円曲線境界シーム 0・複合矢印］、破線奇数長複製＆負オフセット＆過剰繰り返し拒否、0 長さ退化キャップ＆短軸矢印クランプ＆空サブパス DoS 拒否、`shape_to_vector_path` 全 7 種 1 ビット一致、`Preview::Scaled` 段 0〜3・1/3/16T 決定性・`work_bytes`・E15 中止、高破線 128 MiB `MemoryBudget` `admit` 拒否、鋭角 `Miter`＋破線キャップ非切り欠き、閉＋開複合パス全 3 配置 Z-order＆境界 `Arrow` 往復検証、4 タイル交点 `(256,256)` 跨ぎ `Outside`/`Inside`/グラデ連続性＆並列一致）および `#[ignore]` 24MP 段 2 全面グラデ角丸図形プレビュー（6000×4000 背景＋5900×3900 線形グラデ＋外側ストローク、`--release`・3 スレッド）：**p50 `11.23 ms`・p95 `11.46 ms`・max `11.76 ms`**（NFR-11 目標 `≤ 25 ms` を 2 倍超の余裕で達成）。
- **段 3（2026-12-25）**：
  - `ops/layer/effects.rs` に `layer.effects` v1（1 必須入力・`Lift::PerFrame`・`MetaAccess::Map`・`REGION = true`・`Preview::Scaled`・100% 純整数 `Numeric::Exact`［本番コード浮動小数・超越関数・`blur_core.rs` 呼び出し 0］）と公開純粋関数 `blur_radius`・`effects_pad`・`effective_pad`・`layer_effect_out_of_range`・`preview_pad_out_of_range`、および `op.rs` の新規 `ParamKind::{LayerEffectSpec, PreviewPad}`・`render/region.rs` の `Reach::Effects`（非対称パディング平行移動＋正負オフセット双対ハロー）を実装。
  - 専用純整数 1ch `u16` 分離ぼかし核（`blur == 1` 凍結 7 タップ `[26152, 15862, 3539, 291]`・`blur >= 2` 3 パス `BoxRing1Ch` ストリーミング＋`EdgePad::{Zero, Full}`）と 2 層分離の有界窓 2 パス Meijster 真円 EDT（行優先走査・厳密上端／左端 `div_euclid` タイブレーク）を実装：主輪郭パス（外側シード `a > 0 && max_3 >= 32768`・内側シード `a < 32768 || (a < 65535 && min_3 < 32768)`・純整数 8 方向対称 Gustavson `edtaa3` `edge_df_q8`［`u64`/`u128::isqrt` のみ］・`Inside` 対称外側打ち切り `c_inside_outer = clamp(384 - d_out_Q8, 0, 256)`）と孤立半透明コアパス（`0 < a < 32768 && a == max_3` 存在時のみ直列実行・内側シード `a == 0`・0.5px 画素中心補正 `max(0, dist - 128)`）を `max(c_pri, c_iso)`（膨張系は `.max(a_here)`）で統合し、`Raster::from_tile_choices` 上で `apply` と `apply_region` が同一タイル核を実行（透過形式限定 `Tile::Zero` 短絡・不透明形式内部短絡含む）。単体テスト 3 本（全探索 $O(N^2)$ EDT 完全一致・`edge_df_q8` 8 対称＆単調性・1ch 流しぼかし 2D 参照一致）を内蔵。
  - `goldens/layer.effects/v1.jsonl`（11 行、全行 **`"target": "*"`**）を新設し、`src/ipc/bindings.ts`・`src/features/editor/opsCatalog.ts`（`HIDDEN_IN_LINEAR_MENU` 追加＋要約）・`opsCatalog.test.ts`・`src/i18n/ja.ts`・`tests/{param_origin,preview,region,random_docs}.rs` を同期。
  - `tests/m25_stage3.rs`（E88 テスト 11 本：4 効果個別＆凍結合成順＆`Center w=1` 対称半幅、`Outside` 不透明 AA 曲線シーム 0%＆半透明 4 段階 `alpha=200/180/128/64` 内部漏れ 0%、Gustavson 斜め AA 滑らかさ＆孤立半透明連続性、不透明 `Rgb8` `Tile::Zero` 4 辺対称効果＆`Indexed8` `palette[0]` 透過／不透過判定＆全 9 形式・`Gray*` 有彩色昇格・16bit `c*257`・恒等維持、`text.render → layer.effects` `Dim::AtMost` 鎖 `SpaceMap` 確定＆範囲外拒否、`Preview::Scaled`＋`previewPad`、4 タイル交点跨ぎ＋正負大オフセット `fallbacks == 0` ＆ 1/3/16T 決定性、`work_bytes` 128 MiB 狭予算 `Limit` ＆ E15 中止、2px ソフトエッジ EDT 遮蔽非崩壊［`Outside`/`DropShadow`/`OuterGlow`/`InnerGlow`］、20px 線形勾配＋混在孤立ドット＆タイル境界 E18 単調連続・裾漏れ／分離リング 0、`1×1` 極小画像最大引数 E18＆複数コマ `Value::Frames` `Lift::PerFrame` `fallbacks == 0`）および `#[ignore]` 24MP 段 2 4 効果同時プレビュー（6000×4000 背景＋1600×640 角丸図形へ 4 効果同時適用＋`layer.blend`、`misses == 2` 毎手実実行、`--release`・3 スレッド）：**p50 `2.80 ms`・p95 `3.11 ms`・max `3.11 ms`**（NFR-11 目標 `≤ 25 ms` を 8 倍超の余裕で達成）。
- **段 4（2026-12-25）**：
  - `crates/kura-engine/src/doc.rs` で `SCHEMA = 6`・`LayerRole::{Text, Shape}`・`schema_5_to_6` を追加（既存スキーマ 5 文書は 1 ビット不変で移行、`doc::tests::schema_5_to_6_migration_and_text_shape_roles` 追加、`tests/{m22_stage1,recipe}.rs` 同期）。
  - `crates/kura-mac/{swift/Sources/KuraMac/Fonts.swift,src/fonts.rs}` に CoreText システムフォント列挙（`kura_list_system_fonts`／`list_system_fonts`、`CTFontManagerCopyAvailableFontURLs`＋`CTFontManagerCreateFontDescriptorsFromURL`、パス単位キャッシュで `FontCodec::shape_path` による対応可否分類、非 macOS 空配列スタブ）を追加。実機 macOS（debug）で 352 書体列挙・349 書体対応・`Apple Color Emoji.ttc` 等の非対応判定が約 199 ms で決定的に動作することを確認（`kura-mac` `fonts::tests`＋クロスプラットフォーム `fonts::support_tests` 計 5 本）。
  - `crates/kura-core/src/import/font.rs` に単一ファイル同期取り込み `import_font_file`（絶対パス・`canonicalize` 後のライブラリ外検査・通常ファイル・`1..=128 MiB`・4B マジック検査→`staging/` へ APFS `reflink_or_copy`＋BLAKE3 算出→**コピー側**を `FontCodec` 実復号して TOCTOU と偽装／ビットマップ専用を排除→`ingest_guard`＋`find_owner` 重複排除［既存再利用／ゴミ箱復元］＋失敗時配置ファイル巻き戻し＋サムネイルジョブ投入）と `list_library_fonts` を実装。
  - `crates/kura-core/src/edit/editor/layers/{mod,tree,ops,thumb}.rs`・`editor/{mod,selection}.rs`・`export_psd.rs` を統合：`ParsedLayer` の枝出口（`branch_tail`/`branch_consumer`）と効果上流本体出口（`content_tail`/`content_consumer`）および `body_offset()` を分離し、無効化 `layer.effects` を含む排他吸収・`ClippedBase` 外側 `layer.effects` 配置（`outer.offset = (-pad_l, -pad_t)`・昇格／解除 0 ドリフト）・`resolve_port_image_dims_and_fmt` による冷キャッシュ／縮小段 `Dim::AtMost` 実寸解決（`LayerSummary`・`layer_thumb`・移動／変形／ワープ共通、未知の非恒等幾何操作は安全に `None`）・新規 7 手（`AddTextLayer`/`UpdateTextLayer`/`AddShapeLayer`/`UpdateShapeLayer`/`ConvertShapeToPath`/`SetLayerEffects`/`RemoveLayerEffects`）・`compensate_effects_edit`（操作タブ `SetEnabled`/`RemoveNode`/`SetParam`/`SetParams`/`SetMultiParams` での 0 ドリフト原子補償、範囲外引数は `validate` 事前判定で `EngineError::Invalid` へ素通し）・`export_psd` E1 焼き込み（文字・図形・効果付き `ClippedBase`／分離グループ）を実装。
  - `src-tauri/src/commands/{fonts,edit}.rs` に `fonts_list_system`/`fonts_import_system`/`fonts_list_library` および `EditStepDto`/`EditLayerKindDto`/`EditLayerSummaryDto` 拡張を追加し、`src/ipc/bindings.ts`・`src/ipc/fonts.ts`・`src/i18n/ja.ts`・`src/features/editor/image/{layerTree,layerTransform}.ts` を同期。
  - 受け入れテスト E89（`crates/kura-core/src/edit/editor/text_shapes_tests.rs` 9 本：`e89_1` フォント取り込み＆重複排除＆セキュリティ＆一覧、`e89_2` 文字レイヤー冷キャッシュ `Dim::AtMost` 実寸＆サムネ＆0 ドリフト更新＆変形／ワープ＆保存再オープン、`e89_3` 図形レイヤー 0 ドリフト＆`ConvertShapeToPath` 1 ビット＆Undo、`e89_4` `layer.effects` 0 ドリフト＆操作タブ `SetEnabled`/`SetParam`/`RemoveNode`＆調整／通過拒否＆効果あり分離グループ通過／解除拒否、`e89_5` 効果あり移動・自由変形・描画・ゆがみのカノニカル順＆1 ビット一致、`e89_6` `ClippedBase`＋効果＆昇格／解除 0 ドリフト、`e89_7` PSD E1 往復 1 ビット一致、`e89_8` 図形＋効果レシピ `.kurarecipe` 往復→異サイズ一括 E4 1 バイト一致＆固定素材フォント文字拒否、`e89_9` 下書き保存／再開／破棄 `unreferenced == 0`）＋`kura-app` DTO 往復テストをすべて PASS。
- **段 5（2026-12-25）**：
  - `crates/kura-core/src/edit/editor/layers/{mod,tree}.rs` と `src-tauri/src/commands/edit.rs`・`src/ipc/bindings.ts` へ `LayerSummary::text_font_hashes`（`#[specta(optional)] textFontHashes`）を加法追加し、文字レイヤーの主・補助フォント BLAKE3 ハッシュからライブラリ内書体一覧へ正確に突き合わせて再編集・Undo 後もフォント表示と補助書体を保持する基盤を整備。
  - 左ツールレール 12 枠 `462px` 案 R-A1 を `toolStore.ts`・`ImageToolRail.tsx`・`imageKeys.ts`・`src/i18n/ja.ts`・新規 SVG アイコン 12 種（`src/components/icons/`）で実装：枠 1 `移動・変形・ナビ組`（`V`/`⌘T`/ワープ/`Y`/`H` 統合、複数コマ時は `H` のみ有効かつフォールバック）、`ドットペン (⇧B)` 名称統一、枠 9 `修正・修復組` 3 セクション区切り 2 本統合、枠 10 単独 `文字 (T)`、枠 11 `図形・パス組` 2 セクション区切り 1 本（図形 7 種 `U`/`⇧U` 巡回＆`P` 跨ぎ記憶＋`ベクターペン P`）、`isReplayed` メニュー再送の `T`/`P`/`U` 除外、`textFontItemId` 非永続化。
  - キャンバス上インライン文字編集（`TextInlineOverlay.tsx`・`EditorCanvas.tsx`・`TransformOverlay.tsx`・`imageStore.ts`・`textParams.ts`）を実装：`T` クリック＝ポイント文字・`≥ 4px` ドラッグ＝ボックス文字（横書き幅／縦書き高さ）、既存文字の 3 経路再編集（`T` ヒットテスト／`V` 枠ダブルクリック／レイヤー行ダブルクリック・`T` アイコン単クリック）、空新規 0 IPC 破棄、単一スロット `updateTextLayer(preview)` 合流（`pumpDeferredBatches` `gateId` 連携・`isDocStep` 仮プレビュー除外）と 1 手 `addTextLayer`/`updateTextLayer(step)`、IME 変換中（`isComposing`/`keyCode === 229`/`compositionstart..end`）保護、`textEdit` 中の単文字キー・`Space`・矢印・`⌫` 完全遮断と `⌘A` インライン全選択（`Tab` とボタン操作は維持）、`Escape` ポップオーバー／色ピッカー優先→編集終了→`.stage` フォーカス復帰、ボックス幅／高さドラッグハンドル（`hasDownstreamTransform` 時は抑止、ドラッグ離しは `preview` 維持で `commitTextEdit` 1 手確定＆`Escape` 全体巻き戻し）。
  - フォントピッカー 2 タブ「ライブラリ｜この Mac」（`FontPickerPopover.tsx`・`fontCatalog.ts`）と下部ガラスカプセル（`ToolSettings.tsx`・`TextDetailPopover.tsx`・`TextRangeSlider.tsx`）を実装：WAI-ARIA タブ移動＋IME 保護検索、「この Mac」タブ初回展開時のみ `fonts_list_system` を遅延取得キャッシュ、`取り込み済み` バッジ・非対応理由付き無効・対応 OS 書体の 1 ファイル同期取り込み（`fonts_import_system`、進行中二重クリック抑止・非同期 stale 応答ガード・`libraryStore.resetForLibrary` キャッシュ初期化）・TTC `faceIndex` チップ・可変フォント `fvar` 軸・補助フォント追加／削除（同一 `.ttc` 別 `faceIndex` 併用＆部分未解決スロット保持）・全スライダー共通 `TextRangeSlider`（枠外離し・`Escape` キャンセル・`seal` 完結）・`bottom`＋`maxHeight` 動的クランプ・比較ホールド無効化・図形／ベクターペン安全カプセル表示。
  - 将来の右ドッキング配置も見据え、案 L4 編集面を外側フローティングシェル（`ImageFloatingEditor.tsx`）と内側多タブ本体（`LayerEditorBody.tsx`＋`ImageTextPane.tsx`）へ疎結合分離し、文字=`［文字｜効果｜マスク］`・図形=`［図形｜効果｜マスク］`・調整=`［調整｜マスク］` 厳守（`効果` 非対応通知）・画素／画像／分離グループ=`［効果｜マスク］`、`hasDownstreamTransform` 注記、`inline` カラーピッカー展開、非インライン `<textarea>` IME 下書き保護、比較ホールド無効化、`ImageLayersPanel.tsx` の `text`/`shape` アイコン＆`fx` バッジ連動を実装（`src/styles/tokens.css` 1 バイト不変）。
  - フロント結合テスト `src/features/editor/image/ImageTextAndFontStage5.test.tsx`（24 本：R-A1 12 枠＆複数コマ無効化、ショートカット＆`isReplayed` 除外、`parseSettings`、ポイント／ボックス作成＆枠外確定＆空 0 IPC＆未選択書体保護、既存 3 経路再編集＆ロック拒否、IME＆キー完全遮断、`Escape` 優先順位、横／縦ボックスハンドル＆`hasDownstreamTransform` 抑止、フォントピッカー 2 タブ遅延取得＆同期取込＆二重クリック抑止＆stale 競合防止（再クリック閉じ含む）、`finishingRetouch` 保留 `textPreview` `gateId` FIFO 非デッドロック、`inline` 色ピッカー＆狭窓クランプ、`TextRangeSlider`（同ティック `change→pointerup` 含む）＆`isDocStep`、同一 `.ttc` 別 `faceIndex` 併用＆部分未解決スロット 1:1 対応＆主未解決時 `+ 追加` 無効化、同一レイヤー編集中の `preview` 非破棄＆新規 `selectLayer(null)` 確定、IPC 拒否後 `bodyDraft` 復元、比較ホールド L4 無効＆`⌘A` 全選択＆`textFaceIndex` 範囲クランプ）＋既存レール結合テスト 4 本の R-A1 同期をすべて PASS。
- **段 6（2026-12-25）**：
  - `crates/kura-core/src/edit/editor/{mod.rs,layers/ops.rs}`・`src-tauri/src/commands/edit.rs`・`src/ipc/bindings.ts`・`docs/architecture.md` へ `Step::UpdateShapeLayer` の任意 `anchor_delta: Option<IPoint>`（DTO `anchorDelta?`）を加法追加し、`nw`/`n`/`ne`/`w`/`sw` リサイズや図形本体移動を `shape.render` 引数＋`offset` 0px ドリフトの 1 手 Undo で原子適用できるようにした（`text_shapes_tests::e89_3` に `anchor_delta` 1 手原子＋Undo 復元検証を追加）。
  - 純粋引数往復・幾何モジュール `shapeParams.ts`（全 8 種往復・破線パーサ・`computeCreateBox`・`snapAngle45`・`starInnerHandleLocal`・`shapeCanvasAnchor`［`effectsPad` 除外＆`shapeOrigin` 補償］・`vectorPathToSvgD`）と `effectsParams.ts`（4 効果往復・`hasActiveLayerEffects`）、および `toolStore.ts` の図形／ペン既定値永続化・`imageStore.ts` の専用単一スロット `shapePreview`／`effectsPreview` 仮更新チャネル（`pumpDeferredBatches` `gateId` 伝搬・`isDocStep` `preview` 除外・`openFloatingEditor`/`setFloatingEditorTab` の同一レイヤー保護と他レイヤー切替時クリーンアップ・`cancelShapeHandleDrag`/`cancelPenHandleDrag` の独立ガード）を実装。
  - キャンバスオーバーレイ `ShapeOverlay.tsx`（7 種作成プレビュー＆HUD・既存図形の 8 方向リサイズ／本体移動／角丸半径／星内径比／線・矢印始終点 `⇧` 45°・`hasDownstreamTransform`/ロック/比較ホールド抑止・`Escape`/`pointercancel`/`blur`/アンマウント＆同一ティック `pointerup` 誤確定防止）・`VectorPenOverlay.tsx`（新規パス＆8px 閉路ターゲット・既存 `path` のアンカー／左右接線ハンドル［滑らか連動・`⌥` 独立折れ角 cusp・`⇧` 45°］）・`EditorCanvas.tsx`（7 種ドラッグ作成＆`<4px` 破棄 0 IPC・ベクターペン描画＆ダブルクリック重複終点自動除去＆`<2` 点 0 IPC 破棄）・`imageKeys.ts`（ベクターペン `⌫` アンカー優先削除でレイヤー誤削除防止・`Enter`/`⌘Enter` 確定・`Escape` 優先順・`Space`/比較ホールド遮断）を実装。
  - 下部ガラスカプセル（`ToolSettings.tsx` `VectorShapeGroup`/`VectorPenGroup`・`ShapeDetailPopover.tsx`・`PenDetailPopover.tsx`：`bottom` 基準 `maxHeight` 動的クランプ・入れ子 `Escape` 優先順位・`disabled` 自動閉鎖・`--editor-capsule-dodge-bottom` トースト非重畳同期）・疎結合案 L4 内側タブ本体 `ImageShapePane.tsx`（全 8 種・塗り 4 種 `inline` ColorPicker・線全設定・破線 no-op ガード・`ConvertShapeToPath`・`path` 塗り規則／開閉／ペン編集／サブパス追加・`hasDownstreamTransform` 注記）および `ImageEffectsPane.tsx`（境界線／ドロップシャドウ／外側光彩／内側光彩の個別 `<Switch>`・`TextRangeSlider` `preview → step`・`inline` ColorPicker・操作タブ無効ノード案内・`RemoveLayerEffects`）・`ImageLayersPanel.tsx`（`fx` バッジ有効／無効薄表示 `data-dimmed="true"`・`.addBar` 5 列目 `［fx］` ボタン対応／非対応判定・図形サムネイルクリックで `図形` タブ起動）を実装（`src/styles/tokens.css` 1 バイト不変・`.floatingEditor` 子孫結合 0・`eslint-disable` 0）。
  - フロント結合テスト `src/features/editor/image/ImageShapesAndEffectsStage6.test.tsx`（23 本：`shapeParams`/`effectsParams`/`toolStore` 往復＆純粋幾何、図形 7 種ドラッグ作成＋`⇧`/`⌥`/`<4px`/`Escape` 防護、既存図形 `nw` `anchorDelta` 1 手原子＆角丸／星内径／`Escape` 同一ティック防護、`hasDownstreamTransform`/ロック抑止＆L4 編集、`ConvertShapeToPath` 2 経路、ベクターペン新規作成［直線／対称／`⌥` cusp／8px 閉路／ダブルクリック重複除去／`<2` 点 0 IPC／`Escape`］、既存 `path` 接線［滑らか／`⌥` cusp／`Escape` 防護／サブパス追加］、`⌫` 優先順位＆2 点未満ガード＆右パネル削除、L4 `図形` タブ＆破線 no-op ガード、L4 `効果` タブ 4 効果＆`preview → step`＆`Escape`＆`RemoveLayerEffects`、`ImageLayersPanel` `fx` バッジ＆`.addBar` `［fx］`＆調整 `［調整｜マスク］` 厳守、`effectsPad` 除外本体スナップ［通常＆`ClippedBase` の `ShapeOverlay`/`VectorPenOverlay`/`TransformOverlay` 0px 一致］、狭窓 `960×600` `ShapeDetailPopover`/`PenDetailPopover` `maxHeight`＆入れ子 `Escape`＆`--capsule-dodge-bottom`/`--editor-capsule-dodge-bottom` 分離同期、非同期 `isDocStep`＆`finishingRetouch` FIFO `gateId`＆同一レイヤー保護、矢印 `p2` `⇧` 45°＆本体移動＆直線塗りスウォッチ無効化、さらに監査回帰 6 本［`preview` `layer.offset` 反映後の `anchorDelta` 非二重加算、移動済み `IsolatedGroup` 座標減算＆変形済み祖先グループ抑止、1 点孤立サブパス防止＆Undo 後範囲外 `penSelection` 掃除＆複数サブパス閉じる一致＆1 点目ダブルクリック 0 IPC、`selectLayerWithModifiers`/`openFloatingEditor` ペン下書き確定＆未選択時スライダー `Escape` 復元、詳細ポップオーバー外側クリック時破線フラッシュ＆`PenDetailPopover` マイター上限、新規サブパス描画中 L4 編集の `penCreateDraft` 単独更新＆移動済み `IsolatedGroup` 配下 `addTextLayer` 座標減算］）をすべて PASS。
- **段 7（2026-12-25・ADR-271）**：
  - `crates/kura-devtools/src/bench_edit/text_shapes.rs`（`--group text_shapes`）に 24MP 段 2 代表 7 ケース（横書き 40 字ボックス・縦書き `vrt2`/`vert`・10 層最上段文字［主＋補助フォント、`misses = 2`］・大判角丸グラデ＋`outside` ストローク・16 頂点 3 次ベジェ複合パス `evenOdd`＋破線・4 種レイヤー効果同時 `effects_pad` 同期［`misses = 2`］・文字＋効果連結枝［`misses = 3`］）と常時単体テスト 2 本（空振り 0・高速経路検証＋`--quick`）を実装。Apple M4 Max リリースビルド・`MallocSpaceEfficient=1`・ロードアベレージ `2.77〜4.29`（Busy 0 件）の静穏 3 回連続計測で、3 スレッド判定 **p95 `0.62〜5.53 ms`（21/21 全達成）**・**NFR-16 21/21 全一致**を達成した。
  - OS フォント非依存 1 ビット決定性テストをエンジン層（`crates/kura-engine/tests/m25_stage7.rs::e90_os_font_independent_1bit_determinism`：独立エンジン間・1/3/16T・TTF⇔WOFF 1.0 同一 SFNT・canonical JSON 往復・`shape_to_vector_path` 変換前後）とライブラリ層（`crates/kura-core/src/edit/editor/text_shapes_tests.rs::e90_os_font_independent_determinism_across_libraries`：2 つの独立ライブラリ間・TTF vs WOFF1 で保存 PNG 1 バイト一致）の両方で実証した。
  - `crates/kura-devtools/src/bench_app/batch.rs` に `--text-shapes`（`shape.render` 角丸＋3 次ベジェ複合パス＋4 種 `layer.effects` レシピ、5 異サイズ PNG 計 20 件）と常時単体テスト `quick_text_shapes_run_applies_m25_recipe_and_matches_the_editor` を追加。リリース実測で上書き `249 ms`（後続 135 ms）・別名 `252 ms`、実エディタ保存との 1 バイト照合 **20 / 20 完全一致**を確認した。
  - `crates/kura-devtools/src/mem_smoke.rs` に常時 CI ケース `jpeg-text-shape-effects-png`（読む 1.3 / 見積 2.2 MiB・通し 3.4 / 見積 13.0 MiB）・常時単体 `m25_text_shapes_small_smoke`・24MP `photo_24mp_m25_text_shapes_stays_within_budget` を追加。24MP リリース実測で通し保存 **139.3 MiB**（基準 2.4・見積 531.8・上限 668.7 MiB・終了後 `0 B`・0.53 秒）、レイヤーエディタ段 2＋100% 等倍ズーム **139.3 MiB**（基準 2.4・見積最大 272.8・上限 345.0 MiB・終了後使用／取り置き `0 / 0 B`・0.54 秒）、狭予算 `128 MiB` で通し／エディタとも `EngineError::Limit` 安全拒否（終了後 `0 / 0 B`）を確認した。
  - 構造化ファズ `crates/kura-engine/src/testing/m25_args.rs`（`fuzz/fuzz_targets/m25_args.rs`）および `crates/kura-engine/src/testing/font_decode_fuzz.rs`（`fuzz/fuzz_targets/font_decode.rs`）を新設し、`tests/fuzz_smoke.rs`（`m25_args`・`font_decode`・スキーマ 6 `document`/`doc_parts`/`recipe` 種＋検証テスト 4 本）へ統合、`fuzz/` の nightly コンパイルを確認した。長時間リリースファズで `m25_args`（60 秒・**91,324 回**）・`font_decode`（60 秒・**2,420,660 回**、上流 `read-fonts` `glyf` パニックを含め全件 `catch_unwind` で安全捕捉）・`document`（30 秒・**1,238,834 回**）・`doc_parts`（30 秒・**7,797,026 回**）・`recipe`（30 秒・**2,199,112 回**）の総計 **13,746,956 回** を実行し異常 0 件を確認した。

---

## 26. 機械学習による選択と非破壊切り抜き（M26 の計画）

M26 段 2 以降で作る機械学習機能（第 1 弾：被写体選択・人物選択・非破壊「背景を削除」、および将来の Core ML 機能へ拡張可能な固定素材基盤）の仕様（2026-12-25 策定・利用者承認 D1〜D5、ADR-249 (3)・ADR-250・ADR-272）。台帳の正本は `docs/data-model.md` §3・§4、働き手と IPC は `docs/architecture.md` §3・§7、画面の正本は `docs/design.md` §3.1、確認用モックは `docs/design/mockups/ImageMlSubject.html`。

### 26.1 境界原則と生成器一覧（D1：案 M-A）

- **`kura-engine` の完全非接触（ADR-249 (3)）**：`kura-engine` は OS・Apple Vision・Core ML を一切知らず、M26 で新規操作・スキーマ変更・ゴールデン変更を一切行わない。ML の計算は `kura-mac`（別プロセス働き手経由）で 1 回だけ実行し、結果を決定的な `Gray8` PNG 固定素材（`blobs`）として保存し、文書 JSON は既存の `InputRole::Fixed { hash }` のみで指す。文書 JSON に OS 版・ANE/GPU 装置名・推論時刻を一切含めないため、同一文書と固定素材からは別 Mac・OS 更新後・Linux CI のどこでも 1 ビット完全一致で描画・版戻しできる。
- **第 1 弾生成器（macOS 26 Apple Vision 標準 API・同梱モデル 0 MB・新規外部クレート 0）**：
  - `vision.foreground/1`：`VNGenerateForegroundInstanceMaskRequest` を `VNImageRequestHandler(cgImage:orientation:.up)` で実行し、`obs.allInstances` が非空なら `obs.generateScaledMaskForImage(forInstances: obs.allInstances, from: handler)` で入力等倍 `(w, h)` のマスクを取得する。`OneComponent32Float` 読出時は **`v.isFinite` 防御**（非有限値・`NaN` は `0`）と `0.0..=1.0` クランプのうえ `UInt8((clamped * 255.0).rounded())` で `Gray8` 化する（`OneComponent8` 出力もそのまま受容する）。
  - `vision.person/1`：`VNGeneratePersonSegmentationRequest`（`qualityLevel = .accurate`・`outputPixelFormat = kCVPixelFormatType_OneComponent8`）を実行し、出力 `CVPixelBuffer`（`mw × mh`、複数人物統合。`mw == 0 || mh == 0` は即エラー拒否。macOS 26 実機では人物不在画像でも外周に `1..4 / 255`［`< 2%`］の微弱な sigmoid 残留ノイズが出るため、Swift 側で最大画素値 `maxVal < 128`［信頼度 50% 未満］は未検出 `Empty` とみなし、検出時は全画素のソフト `0..255` アルファ値を無改変のまま保持する）を働き手内の Rust **純整数凍結双線形補間**（x86_64／arm64 1 ビット一致）で入力厳密等倍 `(w, h)` の `Gray8` へ拡大・縮小する：
    - 出力画素 $(x, y) \in [0, w) \times [0, h)$ に対し、符号付き 64 ビット整数分子 $n_x = (2x + 1) \cdot mw - w$（分母 $2w$）を $[0, 2w(mw - 1)]$ へクランプし、整数添字 $x_0 = \lfloor n_x / (2w) \rfloor$・$x_1 = \min(x_0 + 1, mw - 1)$・重み $f_x = n_x \bmod (2w) \in [0, 2w)$ とする（$y$ も $2h$ で同様に $y_0, y_1, f_y$）。4 近傍値 $p_{00}, p_{10}, p_{01}, p_{11} \in [0, 255]$ から $S = p_{00}(2w - f_x)(2h - f_y) + p_{10} f_x (2h - f_y) + p_{01}(2w - f_x) f_y + p_{11} f_x f_y$（`u128` 非オーバーフロー）を算出し、$\text{out} = \lfloor (S + 2wh) / (4wh) \rfloor \in [0, 255]$（四捨五入・half-up）とする。
  - **入力色空間と画素形式変換**：`Graph.working_color_space` が `DisplayP3` なら `CGColorSpace.displayP3`、`Srgb` なら `CGColorSpace.sRGB` を使用する。`working_color_space == None` のときは入力画像の `meta.icc` から既知プロファイル（Display P3 判定）を解決し、それ以外は `sRGB` へフォールバックする。16 ビット（`Rgb16`/`Rgba16`/`Gray16`/`GrayA16`）は `down16`、グレーは `r = g = b = y`、`Indexed8` はパレット展開してストレート `Rgba8` 化したのち、Swift／Vision 受け渡し用に `r' = round(r * a / 255)` 乗算済み `Rgba8`（`CGImageAlphaInfo.premultipliedLast`）へ変換する。
- **拡張予約（②〜④）**：将来の ② 内容に応じた修復（`coreml.lama/1`）・③ クリック選択（`coreml.sam2/1`）・④ 高品質切り抜き（`coreml.birefnet/1`）も、同一の働き手ワイヤ規約と `edit_ml_assets` 由来表へ `generator` 識別子と正規 `params_json` を追加するだけで統合できる。
- **対象範囲と未検出の扱い**：
  - 対象は 1 コマ静止画のみ（最大辺 `16,384 px`・最大画素数 `64,000,000`［64MP］）。複数フレーム（アニメ）・音声エディタ・ロック中対象（祖先グループロック `is_effectively_locked` を含む）・`SelectionTransform` は理由付きで無効化・拒否する。
  - 検出インスタンス 0 件、出力 `Gray8` マスクが全画素 `0`（`nonZeroPixels == 0`）、または `vision.person/1` で最大画素値が `128` 未満（`< 50%`：人物不在画像に対する Apple Vision `.accurate` の `< 2%` シグモイド底雑音を弾く閾値。`>= 128` 検出時は `0..255` 軟調アルファを無改変のまま保持する）のときは `Empty`（未検出）として扱い、`blobs` や文書・選択範囲を一切汚さず「被写体が見つかりませんでした」／「人物が見つかりませんでした」と案内する。

### 26.2 別プロセス働き手 `--kura-ml-worker`（D2：案 W-A）

Vision／Core ML のテンソル確保は Rust の `ReturningAllocator` の外で行われ、推論中の途中中断 API も持たない（ADR-250 (2)）。そのため、`--kura-svg-worker`（§9.5・ADR-164）と同型の別プロセス働き手 `crates/kura-core/src/ml_worker/` で推論を完全隔離する。

- **起動と同時実行上限**：`src-tauri/src/main.rs` は `kura_core::ml_worker::is_worker_invocation()`（引数 `--kura-ml-worker` のみ）を検知すると Tauri もログも起動せず `ml_worker::serve(&kura_mac::ml::VisionMlBackend, ALLOC.meter())` を実行して 1 リクエスト処理後に即終了する。プロセス終了時に macOS が Vision／ANE／Metal メモリを 100% 回収する。**同時実行する ML 働き手は常に最大 1 本**（実行中の重複要求は `Busy` で即拒否）。
- **24MP 受け渡し（一時ファイル方式）**：24MP `Rgba8`（96 MiB）を標準入力パイプへ流すと 2 倍のメモリ複写が生じるため、親は `library.layout().staging_dir()` 配下に呼び出しごとの専用ディレクトリ `ml-<pid>-<seq>/`（パーミッション `0700`）を作成し、そこへ乗算済み `Rgba8` 生バイト列 `input.raw` を書き出して親側の一時バッファ（実メモリ）を解放してから働き手を起動する。
  - 親→子（`stdin`・長さ付き JSON ヘッダ、上限 64 KiB）：`{ protocol: 1, stamp, generator, params, width, height, colorSpace, inputPath, outputPath, deadlineMs }`。
  - 子は `build_stamp`（`core` 版・`engine` 版・`profile`・`arch`・`protocol`）を照合し、`AllocMeter` 上限 **`max(input_bytes + w * h, w * h * 3) + 64 MiB`**（64MP でも `input_buf` 解放後の `Raster`＋PNG 符号化が枯渇しない式）と `exit_after(deadline + 2s)` 自発終了（終了コード `75`）を設定、`symlink_metadata` および開いた `File` fd 上の `metadata().file_type().is_file()` による非シンボリックリンク通常ファイル検証と `inputPath` の厳密バイト長（`w * h * 4`）を検証して推論を実行する。**Vision 完了直後に `input_buf` を明示 `drop()` してから** `Gray8` `Raster` 構築と `CodecSet::pinned().encode_bytes(&val, "png", &json!({}), &NoMonitor)`（`PngCodec` `png-kura-enc/1`）による決定的 PNG 符号化を行い、`outputPath`（親フォルダの `symlink_metadata` 通常ディレクトリ検証＋`OpenOptions::create_new(true).mode(0o600)`［POSIX `O_CREAT | O_EXCL`：既存ファイルおよび壊れリンクを含むシンボリックリンク非追従を `kura-core` 内の `#[cfg(target_os)]` ゼロで保証］）へ書き出す（親側も `output.png` 読込時に `symlink_metadata` と開いた `File` fd の `is_file()`・サイズ上限を再検証する）。
  - 子→親（`stdout`・長さ付き JSON 応答、上限 64 KiB）：`{ stamp, status: "ok" | "empty" | "error", width, height, nonZeroPixels, osVersion, computeDevice, elapsedMs, errorCode?, message? }`。
- **中止・時間上限・一時ファイル掃除・NFR-17 予算・エラー層対応**：
  - 親は `tools::run_binary_kill`（環境変数消去・新プロセスグループ・`tools::spawn` 錠・`mon.canceled()` ポーリング・既定上限 `deadline = 30s`［初回 ANE 準備と M1 相当 24MP を見込む］）で実行し、ユーザー中止（`edit_cancel_ml`）・時間切れ時にプロセスグループごと即 `SIGKILL` して確実に `wait()` 回収する。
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
  - **デッドロック防止ロック階層（凍結）**：`Editor::close` はセッション錠（`State` ロック）を解放した **外** で `BlobPin` を drop し、すべての DB／台帳経路で単方向順序 **`ingest_*`（`ingest_guard` / `ingest_exclusive`）→ `BlobPin` 錠 → `Db::write()`** を厳守する。
  - **3 経路回収**：`edit::ml_assets::sweep_unreferenced` は、`item_version_inputs`・`edit_draft_blobs`・`edit_job_blobs` のいずれからも参照されず、かつ `Library` にピンされていない `edit_ml_assets` 行を 2 相 `'delete'` 手順（`ingest_exclusive()` → `'delete'` 予告 → `edit_ml_assets` 削除［`edit_ml_asset_keys` は CASCADE 自動削除］→ `ledger::release` → 実ファイル削除 → 予告消去）で解放する。
    1. `Editor::close`／`discard_draft`／`prune_fixed_pool`：セッションから脱落した ML ハッシュを即回収。
    2. `Library::empty_trash`：同一 `ingest_exclusive` トランザクション内で **`ledger::release` より先に** 削除対象アイテムから外れた未参照・未ピン `edit_ml_assets` 行を削除してから `ledger::release` を実行。
    3. `JobKind::Gc`：`gc.rs::SHARED` に `edit_ml_assets` 7 表目を整合（または版 GC 前の ML 未参照 sweep 実施）し、ML 登録トランザクション内で立てる `settings` 印 `gc.ml_assets` により 10 万件走査なしで発動する。**`gc.ml_assets` 早消し防止**：`BlobPin` 保護中のためスキップした永続未参照行が 1 件でも残っている間は `gc.ml_assets` フラグを消さず維持し（`gc.parts` 同型）、アプリ `SIGKILL` 後の再起動 GC で確実に 0 件まで回収する。

### 26.4 M21 マスク鎖統合・非破壊「背景を削除」・上流変更時の作り直し

- **`SelectionExpr::FixedMask { hash: Digest }`**（`crates/kura-core/src/edit/editor/selection.rs`）：
  - `SelectionExpr::PrimaryMask` と同型で、`reads_image_pixels() == false`（露出等の変更で自動再計算しない）。
  - `expand_into` は `InputRole::Fixed { hash }` スロットを解決（既存スロット再利用または新規追加）して `mask.refine(0, 0, false)` を接続する（`mask.paint`／`mask.refine`／`mask.combine`／`image.transform`／`image.warp` へ直結）。
  - `parse_mask_expr` は `PortRef::Input { id }` が `InputRole::Fixed`（`Gray8`／`Gray16`）のとき `SelectionExpr::FixedMask { hash }` へ逆変換する。これにより、生成した選択範囲・レイヤーマスクのすべてで **4 結合モード（新規／足す `⇧`／引く `⌥`／重なり `⇧⌥`）**・**`［整える ▾］`**・**`［筆で直す］`**・**`［選択範囲を変形］`**・**`［選択範囲に戻す］`**・**PSD `-2` ユーザーマスク書き出し** がそのまま動作する。
- **被写体選択・人物選択（`edit_ml_select`）**：
  - 出力 0（現キャンバス合成結果、`full_w × full_h`）をセッション錠内で短時間取得（または等倍描画）したのち **セッション錠を解放して** `--kura-ml-worker` を実行する（推論中もキャンセルや UI 応答を妨げない）。完了時に `session` 生存・`rev`・**`selection_gen`**・出力寸法不変を照合し、いずれかが変化していた場合（`Superseded`）または中止された場合（`Canceled`）は **`output.png` を `blobs`/`edit_ml_assets` へ登録せず即破棄** する。一致時のみ Pin-before-commit で台帳登録し、`combine_selection` で選択範囲へ反映する。
- **非破壊「背景を削除」（`edit_ml_remove_background`）**：
  - **対象が背景（`root_input` が `Input(0)` の平坦文書またはレイヤー文書背景）のとき**：
    - **昇格対象範囲と `canvas_blank` 寸法・形式**：対象は `ParsedTree.root_chain_entry`（背景プリアンブルがあればその末尾、平坦文書で背骨上に `crop`/`resize`/`adjust` 等の単独操作がある場合は `Input(0)` 起点の `root_chain_entry` を昇格し、既存の上流・下流背骨操作を壊さず上層として維持する）。`canvas_blank = image.blank(w, h, fmt, [0, 0, 0, 0])` の `(w, h)` は `resolve_port_image_dims_and_fmt` で解決した `root_chain_entry` の等倍実寸、画素形式 `fmt` は対象が 16 ビット（`Rgb16`/`Rgba16`/`Gray16`/`GrayA16`）なら `rgba16`、それ以外（`Rgb8`/`Rgba8`/`Gray8`/`GrayA8`/`Indexed8`）なら `rgba8` とする。
    - 1 手（Undo 1 手）で `canvas_blank` を新しい `root_input` に立て、既存の背景鎖を最下層 `LayerKind::Image`（名前「背景」、`layer.blend(canvas_blank, old_root_chain_entry, mask_refine(Fixed(hash)))`）へ昇格し、上層があれば入口を繋ぎ替える。`Input(0)` は複製も変更もせず市松模様上への透過切り抜き・下層への新背景挿入・`［マスクを外す］` による元背景復帰・1 手 Undo が成立する。
    - **ライブ表示 Display P3 維持および通常保存 `save.rs`・版照合 `save::verify_version`／`Revert` での出力 `ImageMeta` 補完（後方互換フラグ付き）**：透明 `image.blank` が `inputs[0]` になると `layer.blend` の出力 `meta` は `ImageMeta::default()` となるため、以下 2 点を厳守する（`kura-engine` は非接触のまま維持）：
      1. **ライブ表示の Display P3 維持**：`editor/mod.rs`・`tile.rs` でも `layers/merge.rs`・`export_psd.rs` と同様に、`value.image_meta().icc == None` かつ RGB 系形式かつ `working_color_space == Some(DisplayP3)` のときは `standard_icc(DisplayP3)` へフォールバックし、「背景を削除」実行直後のライブキャンバス表示で Display P3 から sRGB への色落ちを起こさない。
      2. **保存・版照合・版戻しの後方互換補完（`VersionRecord.output_meta_resolved`）**：M22〜M25 の既存 PSD 展開版は既に `root_input = image.blank`＋`Primary` で `ImageMeta::default()` のまま符号化・保存されているため、無条件に `resolve_output_meta` を掛けると既存版が `save::verify_version` で `Verdict::Mismatch`（`kept`）になる。そこで `VersionRecord` に加法任意フラグ **`#[serde(default, skip_serializing_if = "is_false")] output_meta_resolved: bool`** を追加し、`save.rs` は `drop(render_inputs)` 前に `export_psd.rs::resolve_output_meta` と同一規則（`working_color_space`＋`Primary`［`Input(0)`］から Display P3 ICC・EXIF・DPI・格子等を決定的に継承）を適用して符号化しつつ `value_digest` にはエンジン生出力の `out.digest` をそのまま記録する。`save::verify_version` および `Revert` は `out.digest` 照合後に **`record.output_meta_resolved == true` の版にのみ** 同じ `resolve_output_meta` を掛けて再符号化する。
    - **レイヤー効果（ドロップシャドウ等）との順序関係**：現行 DAG では `layer.effects` は `layer.blend` の `inputs[1]`（ポート 2 のレイヤーマスクより上流）に位置するため、マスク付きレイヤー本体へ直接 `fx` を付けるとマスク前の矩形へ掛かりマスクでクリップされる。切り抜きシルエットに対してドロップシャドウや外側境界線を掛けたい場合は、対象レイヤーを **分離グループ（`⌘G`）で包んでグループへ `fx` を付与** する（M22/M25 既存仕様どおり）。
  - **対象が `LayerKind::{Image, Pixel, IsolatedGroup}` レイヤー `L` のとき**：
    - `L` の `content_tail`（`tw × th`）を原解像度で Vision へ渡し、得られた `Gray8` マスクを **`L.body_offset()`**（有効な `layer.effects` 付き通常レイヤーの `(-pad_l, -pad_t)` シフトを除いた本体左上位置）基準で、**`L.prev` の解決済み実寸 `(bw, bh)`**（ルート直下はキャンバス実寸、分離グループ子レイヤーは親グループ寸法）の `Gray8` PNG へ交差クリップ埋込する（`[0, bw) × [0, bh)` と完全非交差なら未検出／空扱い）。全画面 `(0, 0)` かつ `(tw, th) == (bw, bh)` のときは `params_json = "{}"` で選択と 100% キャッシュ共有し、それ以外は `{"canvas":[bw,bh],"offset":[ox,oy]}` とする。
    - `L` にマスクがなければ付与し、既存マスクがあれば 1 手で置換する（1 手 Undo で旧マスクへ 1 ビット復帰）。
  - **非同期競合検証と未登録破棄（`edit_ml_remove_background` / `edit_ml_regenerate_mask` 共通）**：`edit_ml_select` と同じくセッション錠外でのワーカー推論完了時に `session` 生存・`rev`・対象 `layer_id` 生存（背景時は背景構成不変）・ロック不変・`input_key` 不変を照合し、いずれかが変化していた場合（`Superseded`）または中止された場合（`Canceled`）は **`output.png` を `blobs`/`edit_ml_assets` へ登録せず即破棄** する。
  - **拒否対象**：`Adjustment`・`PassThroughGroup`・`Text`・`Shape`・`SelectionTransform`・ロック中レイヤー（祖先グループロック `is_effectively_locked` を含む）・複数フレームアニメ・音声セッションは理由付きで拒否する。
- **上流変更検知と明示 `［マスクを作り直す］`（`edit_ml_regenerate_mask`）**：
  - 上流の描画・変形・色調整・配置移動で `input_key` が変化しても、**自動再計算は一切行わず**既存の固定マスクで決定的に描画し続ける。
  - **単一 ML 根の境界**：対象レイヤーのマスク鎖が「単一の `InputRole::Fixed`（`edit_ml_assets` 登録済み）→ 0 個以上の `mask.paint` → 任意の末尾 `mask.refine`」の線形形であるときのみ `ml_mask_generator: Some(...)` および `ml_mask_stale` を報告し `edit_ml_regenerate_mask` の対象とする。複数の `Fixed` を混ぜた `mask.combine` 鎖や `image.transform`/`image.warp` を含む複合マスク鎖は単一 ML 根ではないため `ml_mask_generator = None`・`ml_mask_stale = false` とし、`edit_ml_regenerate_mask` は明確な理由付きで対象外拒否する。
  - 利用者が L4 `マスク` タブの `［マスクを作り直す］` を明示クリックしたときだけ、同じ `generator` で現入力を再推論し、下流の `mask.refine`（ぼかし・拡縮・反転）や `mask.paint`（筆修正）をすべて保ったまま根の `InputRole::Fixed` スロットのみを新ハッシュへ 1 手差し替える（1 手 Undo で旧マスクへ 1 ビット復帰）。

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

- **NFR-11・NFR-16（達成）**：`MallocSpaceEfficient=1 ./target/release/kura-devtools bench edit --only 11,16 --group ml --threads 4,16 --runs 3`（Apple M4 Max・3 スレッド判定・静穏回 3 回 loadavg `3.57〜4.08`・Busy 0 件）において、固定 ML `Gray8` マスク適用後の 24MP 段 2 編集全 6 ケース（背景削除マスク整え `7.36〜7.40 ms`・ML マスク筆修正 `3.46〜3.49 ms`・被写体レイヤー移動 `1.26〜1.29 ms`・差し替え背景トーン調整 `2.72〜2.92 ms`・被写体カーブ調整 `2.19〜2.38 ms`・10 層最上段 ML レイヤー編集 `4.24〜4.26 ms`）が **18 / 18 全達成（p95 ≤ 25 ms）**、NFR-16（エディタ 3T ⇔ 別エンジン・キャッシュなし一括 1/3/16T＋PNG 1 バイト一致）も **18 / 18 全一致**（詳細は `docs/architecture.md` §13「M26 の実測」）。
- **NFR-17・実機 Vision 隔離回収（達成）**：実機 macOS 26.7.0 / Apple Vision `--kura-ml-worker` の 24MP `6000×4000` 推論で、`vision.foreground/1` は初回 `825.4 ms`（子側 `329 ms`）・2〜3 回目 `270.8〜294.9 ms`（子側 `249〜273 ms`）、`vision.person/1`（人物不在 24MP 全画素推論）は `205.2 / 150.3 ms`。子プロセス単体ピーク **707.7 MiB** の Vision／ANE／Metal メモリは終了時に 100% OS へ返却され、親プロセス増分ピークは **183.5 MiB**（Vision 非ロード・`staging` 残留 0 件・終了後 `0 B`）に収まった。24MP 3 入力 `mem_smoke` も通し保存 **307.8 MiB**（見積 `899.2 MiB`・終了後 `0 B`）・レイヤーエディタ段 2＋100% 等倍ズーム **334.3 MiB**（見積最大 `413.0 MiB`・終了後 `0 / 0 B`）・狭予算 `128 MiB` `Limit` 安全拒否を達成。
- **別環境 1 ビット決定性・異常系耐久・台帳衛生・ファズ（達成）**：`ml_tests::e94_cross_env_os_independent_1bit_determinism_without_vision` で `PanicIfCalledMlProvider`（呼出 0 回）・文書 JSON 環境語 0 件・別ライブラリ複製＋8 日後 GC `save::verify_version` `Released`＋強制フル再構築 `Revert` PNG＆PSD 1 バイト一致＋独立 1/3/16T エンジン一致を実証し、`tests/ml_worker.rs::e94_worker_fault_endurance_and_parent_crash_recovery` で 6 異常系 × 3 周＝18 連続サブプロセス異常後の正常 1 バイト一致・親強制終了復旧（`clean_staging`＋`sweep_unreferenced` 残留 0 件・`missing == orphan == unreferenced == 0`）を確認した。構造化ファズ `ml_wire`（`cargo +nightly fuzz run ml_wire` 65 秒［実経過 66 秒］・ASan＋デバッグ検査）も **105,649 回**（`exec/s: 1,600`、`cov: 5,452`、`ft: 12,591`）で異常 0 件。

### 26.8 段割り計画と進捗

- **段 0（2026-12-25・完了）**：ADR-272・正本仕様ドキュメント更新・インタラクティブ確認モック `docs/design/mockups/ImageMlSubject.html` 作成＆`?audit=1` 全組み合わせ PASS（利用者承認済み）。
- **段 2（2026-12-25・実装済み）**：`0019_ml_assets` 台帳マイグレーション（`edit_ml_assets`＋`edit_ml_asset_keys`、合成 10 万件 `--history` `bench migrate --runs 3` **0.18〜0.20 ms**・FK 違反 0・`EXPLAIN` 全ホットパス索引検索、`ledger::REFERRERS` 7 表目・`gc.rs::SHARED` 7 表目）・`Library` RAII `BlobPin`・`edit::ml_assets`（並行 2 スレッド登録・多 `input_key` 新鮮保持・異入力同 PNG 非衝突・同 `blob_id` 異 `generator` 解決・2 相 `'delete'` 掃除＋`GcHandler` 統合）・`ml_worker`（`MlMaskProvider`／`ProcessMlMaskProvider`・同時実行 1 本 `Busy`・`staging/ml-*` `0700` 一時ファイル＋子起動前 `input` 解放・純整数凍結双線形リサイズ・`AllocMeter`・テストバイナリ `kura-ml-worker`）・`kura-mac` `MlMask.swift`（`KURA_FFI_ABI = 3`・23 関数照合・`VisionMlBackend` 実機 macOS 26 検証）・`src-tauri/src/main.rs`＆`kura-devtools/src/main.rs` `--kura-ml-worker` 分岐・`src-tauri/tests/ml_worker.rs` 実バイナリ検証（E91、`crates/kura-engine/` 完全非接触・`crates/kura-core/` `#[cfg(target_os)]` ゼロ）。
- **段 3（2026-12-26・実装済み）**：`kura-core`／IPC 統合（`SelectionExpr::FixedMask { hash }`・`editor::ml`［`ml_select`・`ml_remove_background`・`ml_regenerate_mask`・`cancel_ml`、セッション錠外推論・`MemoryBudget` `Class::Interactive` 完了まで保持・`Superseded`/`Canceled`/`Empty` 0 書込］・背景 1 手昇格＆ライブ Display P3 フォールバック＆`VersionRecord.output_meta_resolved` 出力メタ補完・`L.body_offset()`＋`L.prev` 実寸埋込・O(1) `ml_mask_stale` 検知＆根 `Fixed` 1 手差し替え・`Editor::close`/`empty_trash`/`save.rs`・`revert.rs` 全 `ledger::release` 経路/`JobKind::Gc` 厳密回収・PSD `-2` 往復・`RECIPE_SCHEMA 1` 固定素材拒否・4 Tauri コマンド＋DTO＆`bindings.ts` 同期、`edit::editor::ml_tests` E92 15 本＋`kura-app` DTO 往復テスト、`crates/kura-engine/` 非接触・`crates/kura-core/` `#[cfg(target_os)]` ゼロ）。
- **段 4（2026-12-26・実装済み）**：承認モック `ImageMlSubject.html` 準拠フロントエンド UI（`src/ipc/edit.ts` 4 IPC ラッパー・`RequestQueue.nextExternalSeq`＋`EditorAdapterContext::{setMlBusy, applyExternalResult}`・`imageStore` 非同期 ML 実行／`prepareForMlOperation`／`whenEditorSettled` 外側待機＋`enqueueSerial`／`cancelMlOperation`／遅延応答破棄・左レール 12 枠 `462px` 不変のまま枠 5 `色・筆・被写体選択` へ `selectSubject` 追加＆`⇧W` 4 巡回・専用下部カプセル＆図形／パス選択 `MlQuickPopover` `［被写体 ▾］`［WAI-ARIA・ネスト `Esc`・狭窓 `maxHeight` クランプ］・レイヤーパネル既存 `.blendActionGroup` 4 ボタン＆ヒストグラム維持の上で不透明度スライダー直下 `［背景を削除］` クイック行＋レイヤー／背景行右クリック＋`⋯`＋`appMenu.ts` ネイティブメニュー＋12 条件対象判定 1:1・進捗ピル＋`［中止］(Esc)`＋`mlBusy` 全競合抑止＋`Tab`/`Enter`/`Space` a11y 維持・疎結合 `LayerEditorBody` 配下 `ImageMaskPane` の由来チップ＆`stale` カード＆`［マスクを作り直す］`・狭窓 `960×600` `--floating-top-dodge` 非衝突、`src/features/editor/image/ImageMlSubjectStage4.test.tsx` E93 22 本、`crates/kura-engine/`・`tokens.css` 非接触・`.floatingEditor` 子孫セレクタ 0 件）。
- **段 5（2026-12-26・実装済み）**：24MP 実測（`bench_edit/ml.rs` 6 ケース静穏 3 回 18/18 p95 `1.26〜7.40 ms`・NFR-16 18/18 一致）・実機 Apple Vision 24MP 計測（`vision.foreground/1` cold `825.4 ms` / warm `270.8〜294.9 ms`、親増分ピーク `183.5 MiB` vs 子単体 `707.7 MiB` 100% OS 返却）・別環境 1 ビット決定性（`ml_tests` E94）・異常系耐久＆親強制終了復旧（`tests/ml_worker.rs` E94 18 連続異常）・24MP＆常時 CI `mem_smoke`（通し保存 `307.8 MiB`・レイヤーエディタ `334.3 MiB`・終了後 `0 / 0 B`・狭予算 `128 MiB` `Limit`）・構造化ファズ `ml_wire`（`kura-core::ml_worker::fuzz`＋`fuzz/fuzz_targets/ml_wire.rs`、`cargo +nightly fuzz run ml_wire` 65 秒［実経過 66 秒］ **105,649 回**［`exec/s: 1,600`・`cov: 5,452`・`ft: 12,591`］ASan 異常 0 件）・締めドキュメント一式（E94・ADR-273、`crates/kura-engine/` 完全非接触・`crates/kura-core/` `#[cfg(target_os)]` ゼロ）。
