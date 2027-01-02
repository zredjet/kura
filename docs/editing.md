# 編集（操作エンジン）

画像・音声の編集の正本です。実装は `crates/kura-engine`（M10）と、それを使う `kura-core`・`kura-mac`・`src-tauri`（M11 以降）。
エディタ（M12・M13）、一括加工（M14）、素材の表示の解析（M11）、持ち出しの変換（M15）、音声の EQ・ダイナミクス・スペクトル（M17・M18。§18）は、すべてこのエンジンの上に作ります。
実装と食い違ったら、勝手に仕様を変えずに、この文書の更新案を出します（CLAUDE.md）。

## 目次

本ファイル（`docs/editing.md`）に操作エンジンのコア仕様（§1〜§17）を保持し、マイルストーン別の機能仕様（§18〜§26）は `docs/editing/` 配下のトピック別ファイルへ分割しています。既存の `docs/editing.md §18〜§26` 参照とアンカーを保つため、本ファイル末尾の `## 18.`〜`## 26.` 見出しにも各ファイルへの案内（フォワーディング）を残しています。

### コア仕様（本ファイル：§1〜§17）

| 節 | 見出し | 主な内容 |
|---|---|---|
| §1 | 目的と範囲 | 対象範囲・3 つの規約（決定性・バージョンの契約・局所性） |
| §2 | 用語 | 文書・ノード・操作・解析・値・形・ダイジェスト・アンカー・レシピ・セッション |
| §3 | 全体の構成 | `kura-engine` のモジュール構成と責務 |
| §4 | 文書 | 形・元に対する累積・レシピと末尾への連結・正規符号化とハッシュ・選択（§4.1〜§4.5） |
| §5 | 値と形 | 値・画素・音声・形の推論（§5.1〜§5.4） |
| §6 | メタデータの写像方法 | EXIF・ICC・DPI などの継承規則 |
| §7 | 操作 | `Op` trait・引数記述・登録・基本操作一覧（§7.1〜§7.4） |
| §8 | 決定性とバージョン | 保証の段・規則・自前数値計算・バージョンの方針・ゴールデン・ダイジェスト（§8.1〜§8.6） |
| §9 | コーデックと形式 | 固定コーデック・形式表・能力・アンカー・画像／音声／3D／外部ツール（§9.1〜§9.11） |
| §10 | 描画のツール | `ActionList`・ハードブラシ・塗りつぶし |
| §11 | 解析 | `Analysis` trait・操作申告・画像解析・音声解析（§11.1〜§11.5） |
| §12 | 実行・プレビュー・セッション | 実行口・指紋・キャッシュ・差分・範囲描画・プレビューレベル・メモリ予算・セッション・配信（§12.1〜§12.13） |
| §13 | エラー・中止・上限・安全 | エラー型・中止・上限・ファズと安全性 |
| §14 | 保存とバージョン | M12 以降の保存の意味・受け入れテスト・M14 一括加工（§14.1〜§14.2） |
| §15 | 拡張のシナリオ | 将来の操作・形式・メディア追加の設計余地 |
| §16 | 性能の目標 | NFR-11〜17 と M10・M12・M14 の実測（§16.1〜§16.6） |
| §17 | 受け入れテスト | E1〜E94 の受け入れテスト一覧（`kura-engine` ほか） |

### 機能別仕様（分割ファイル：§18〜§26）

| 節 | 見出し | マイルストーン | 詳細仕様 |
|---|---|---|---|
| §18 | 状態を運ぶ操作・EQ・ダイナミクス・スペクトル | M17・M18 | [docs/editing/audio-dsp.md](editing/audio-dsp.md) |
| §19 | 画像の調整と効果 | M19 | [docs/editing/image-adjust.md](editing/image-adjust.md) |
| §20 | 分岐の文書と固定の素材 | M20 | [docs/editing/graph-fixed-inputs.md](editing/graph-fixed-inputs.md) |
| §21 | 選択範囲とマスク | M21 | [docs/editing/selection-masks.md](editing/selection-masks.md) |
| §22 | レイヤー | M22 | [docs/editing/layers.md](editing/layers.md) |
| §23 | ブラシと修正 | M23 | [docs/editing/paint-retouch.md](editing/paint-retouch.md) |
| §24 | 変形 | M24 | [docs/editing/transform-liquify.md](editing/transform-liquify.md) |
| §25 | 文字と図形 | M25 | [docs/editing/text-shapes.md](editing/text-shapes.md) |
| §26 | 機械学習による選択と非破壊切り抜き | M26 | [docs/editing/ml-selection.md](editing/ml-selection.md) |

## 1. 目的と範囲

- 対象は画像と音声。動画の編集は対象外（ADR-133）。ただし動画を「内容を展開しない値」として後から足せる形にしておく（§15）。
- 今後の操作・形式・機能の追加に耐える土台にする。そのために、次の 3 つを最初から保証する。
  1. **決定性**：同じ文書と同じ元からは、いつでも同じ結果ができる（§8）。
  2. **バージョンの契約**：操作を修正しても、保存済みの文書の結果は変わらない（§8.4）。
  3. **局所性**：操作を 1 つ足すのに触るファイルは 1〜2 個（§7.3）。
- エディタとの通信で送るのは文書（操作の列）だけ。画素・波形の実体は IPC で送らず、Rust が描いて `kura://` で配る（CLAUDE.md の「メディアを IPC で送らない」）。

## 2. 用語

| 用語 | 意味 |
|---|---|
| 文書（Graph） | 元に適用する操作のノードの並び。JSON で保存する |
| ノード（Node） | 操作 1 つ。操作の名前・バージョン・引数・入力・シードを持つ |
| 操作（Op） | `image.crop` のような処理の種類。バージョンを持つ |
| 解析（Analysis） | `image.alpha` のような、値から事実を求める処理。バージョンを持ち、結果は正規の形。操作が申告して使うこともある（§11） |
| 元 | アイテムを最初に取り込んだときのファイル。編集しても変えない |
| 今 | アイテムの今のファイル（`items.hash`）。編集していなければ元と同じ |
| バージョン | 保存した 1 回分。元に対する文書と、その出力のハッシュなどを持つ |
| 値（Value） | 操作の入出力。画像・フレームの列・音声・クリップの列（レイヤーは値にせず文書で表す。§5.1） |
| 形（Shape） | 値の型と大きさ。描かずに推論できる |
| ダイジェスト | 値をエンコードする前の内容の BLAKE3（§8.6）。`render_hash` とも呼ぶ |
| 固定のコーデック | Kura のバイナリに入っていて、バージョンを固定した読み書き（§9） |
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
  paint/     描画の規則（ブラシ・塗りつぶし・点の列）と動作の列（ActionList。§10）
  analysis/  解析（透過・ラウドネス・波形など。§11）
  codec/     読み書きの trait・固定のコーデック・形式の表・能力・Platform のインターフェース・アンカー・作り直しの記録
  render/    実行（§12）
    mod          compile・render（キャッシュなしの正）・最後の利用側・進捗
    cache        指紋・NodeCache・render_cached
    incremental  compile_snapshot・差分の適用
    estimate     メモリの見積もりと予算の確保（estimate・admit・admit_cached・CacheLease）
    region       範囲（Area・Reach・Tiles・PartialValue）
    delta        変わった範囲（delta・refine・Changed）
    area         範囲の描画（render_area・spoit）
    preview      プレビューのレベル（choose_level・downscale・plan_level）
    view         エディタの表示の経路（render_view・ViewRequest・View・ViewRender。§12.8）
  session/   エディタの履歴（純粋な構造。EditSession・Snapshot・AppendLog）
  budget     メモリの予算（MemoryBudget・Lease・Class）
  monitor    中止・進捗・予約（Latest・Ticket）
  testing/   テスト・ファズ・ベンチの補助（bench・region・snapshot・preview・platform）
  determinism, math, digest, error, limits
     ↑
kura-core      保存・バージョン・GC・解析・一括加工のジョブ、DB（M11 以降）、ffmpeg の段（codec_ext::ffmpeg。段 9）、
               エンジンの実行コンテキスト（edit::EngineRuntime：2 つのプールと予算。段 10）
kura-mac       ImageIO・AudioToolbox によるコーデック（Platform の段。段 9）、物理メモリ（physical_memory。段 10）
kura-devtools  bench edit（§16）・見積もりの煙のテスト（mem_smoke。段 10）
src-tauri      コマンドと kura:// の /edit・/peaks（feature "specta" で TS の型を出す）
```

- エンジンは 1 つのクレートにまとめる。操作の旧バージョンを凍結するとき（§8.4）、その操作が使う計算の部品も一緒に凍結できるようにするため（ADR-134）。
- specta は kura-engine の feature の中だけで使う（ADR-28 を kura-engine について置き換え。ADR-134）。

## 4. 文書

### 4.1 形

```rust
pub struct Graph {
    pub schema: u32,               // 文書の型（項目）のバージョン。今は 4（§8.4）
    pub rules: u32,                // 作ったときの全体の規則（§6 の写像方法・丸めなど）のバージョン。今は 1（§8.4）
    pub inputs: Vec<InputSlot>,
    pub nodes: Vec<Node>,          // 位相順。入力は前のノードだけを指せる（循環しない）
    pub outputs: Vec<OutputSpec>,
    pub next_id: u32,              // ノード ID の払い出し。消しても使い回さない
    pub working_color_space: Option<WorkingColorSpace>, // 作業の色空間（スキーマ 4 から。None は無変換。§20.6）
}
pub struct InputSlot { pub id: InputId, pub role: InputRole, pub decode: DecodeOptions }
pub enum InputRole {
    Primary,                       // 編集・一括の対象。アイテムの元に結び付く
    Fixed { hash: Hash32 },        // 透かし・パレットの元など、内容を固定した素材
    Selection,                     // 一括の選択全体（N → 1 の結合。値は §4.5）
}
pub struct Node {
    pub id: NodeId,
    pub op: String,                // "image.crop"
    pub v: u16,                    // 作ったときの操作のバージョン。勝手に上げない
    pub params: RawParams,         // 保存は JSON。読み込むときにそのバージョンの型へ
    pub inputs: Vec<PortRef>,
    pub seed: u64,                 // 乱数を使う操作のシード。作るときに決め、移行しても変えない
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

- 線形の操作の列は、どのノードも 1 つ前を入力にする特別な場合。エディタは出力からさかのぼった 1 本のチェーンを操作のスタックとして見せ、入力が複数の操作のときだけ別の入力を選ぶ欄を出す。
- 出力が複数になる操作（スプライトの分割、マーカーでの分割）は、`Frames` や `Clips` の値を 1 つ返す。何個のファイルにするかは `OutputSpec.expand` が決める。API の数が入力によらず決まるので、同じレシピを 100 件に適用しても形が崩れない。
- `DecodeOptions`（SVG のラスタ化の倍率、aseprite を合成で読むかレイヤーで読むか）は出力に効くので、文書に入れる。
- `Quantize`（段 6。`QUANTIZE_VERSION` = 1）は、音声の出力を書き出す前に整数の格子へ丸める規約：`{ v, bits（8・16・24）, dither（none・tpdf）, seed }`。s = 2^(bits−1)、x = サンプル · s（f64）、TPDF なら x に u1 + u2 − 1 を足し（u は `rng_at(seed', チャンネル, 2·フレーム)` から順に取った 2 つの u32 の (u + 0.5)/2³²、seed' = `determinism::seed(seed, 元のハッシュ, "audio.dither")`）、round_ties_even を [−s, s−1] で止めて q / s にする。WAV・AIFF・FLAC の書き出しの丸めと同じ格子なので、書き出すと q がそのまま書かれる。乱数のストリームは絶対位置なので区間の切り方によらない（E18）。未対応のバージョン・範囲の外のビット数・音声でない出力は計画を作るときに拒否する。文書の型の項目なのでスキーマを 3 に上げた（2 → 3 は形を変えない移行）。
- 新しいノードのシード（段 10。ADR-154）：エディタでノードを足すとき（`EditSession` の `Edit::AddNode`）、シードを指定しなければ、払い出したノード ID の値（`next_id`）にする。シードは文書に書くので、そのあとは ID によらない。§8.2(3) の「シードがノード ID に依存しない」は、描くときに ID を読まないという意味で、足すときにシードの初期値を ID から決めることとは別。レシピの末尾への連結（§4.3）で ID をずらしても、シードはそのまま。

### 4.2 元に対する累積

- バージョン n の文書は、常に「元」に対する操作の全部を持つ。前のバージョンの出力を入力にするチェーンにはしない（ADR-135）。
  - 非可逆形式（JPEG・Vorbis・MP3）で何回保存しても、劣化は元からの 1 回分。
  - バージョン k を作り直すのに、ほかのバージョンのファイルが要らない。
  - エディタは最新の文書をそのまま開ける。前の操作を修正する・外すといった非破壊の編集ができる。
- 「元に戻す」「途中のバージョンに戻す」も新しいバージョンとして足す。履歴は追記だけ。

### 4.3 レシピと末尾への連結

- レシピは、名前を付けて保存した文書と結び付けの組（`recipe::Recipe { name, description, kind, graph, bindings, ml_inputs, pre_steps }`。M14 段 1・M32a）。種類は `each`（1 件ずつ。入力は Primary 1 つ＋任意の記号 `MlInputSlot`）と `merge`（N → 1。入力は Selection 1 つ。段 1 は形の確認だけで、結び付けは持てない。段 6 のスプライトシートはレシピの表を通さず、引数から文書を作る（§4.5）。保存した merge のレシピを適用する API はまだない）。文書の引数は見本の値で、結び付けがなくてもそのまま描ける。記号 ML 入力スロット（`ml_inputs`、`InputRole::Fixed { hash: ml_slot_digest(slot) }`）は許容する一方、未宣言の一般の固定素材（`Fixed` LUT・フォントなど）を使うレシピは、素材をまとめる形を決めるまで作らない（読み込みでも拒否する）。作る API は `Recipe::new`（登録表の要らない確認）と `Recipe::from_doc`（エディタの文書から。外す行を除いて入力 0 に付け替え、出力から未到達になった孤立ノード［0 入力 `image.blank` や外した合流ノードのプライベートブランチ］と未使用の非主入力を自動剪定し［M21 段 3］、ID を 1, 2, … と付け直し、形式は選んだときだけ入れる）。適用する前は毎回 `Engine::check_recipe`（登録表での確認。DB から読んだものも）。
- 共有のファイル `.kurarecipe` は `{ kura: "recipe", schema, name, description, kind, requires: [{op, v}], graph, bindings, mlInputs?, preSteps? }` の正規の JSON（`RECIPE_SCHEMA` = 2、4 MiB まで、名前 1〜256 バイト・説明 4,096 バイトまで（どちらも制御文字なし。説明は改行とタブだけ可）、結び付け 64 個まで。**M32a・ADR-287**：`mlInputs`・`preSteps` がともに空のレシピは互換のため `"schema": 1` で両キーを省いて書き出し、非空のときのみ `"schema": 2` を出す。`1 → 2` ステップで旧 `schema: 1` ファイルはそのまま読み込め、`schema: 1` へ `mlInputs`／`preSteps` を混入したファイルは `BadGraph` で拒否する。記号 `MlInputSlot` は `InputRole::Fixed { hash: ml_slot_digest(slot) }` として `doc::SCHEMA = 6` 非変更で保持し、未宣言の一般 `Fixed` LUT/フォント素材は引き続き拒否する。`PreAnalysisStep::AudioTrimSilence` は音声レシピ専用・`ml_inputs` 併用不可で、`-90.0..=-10.0 dBFS`・有限値・`min_silence_ms`・`pad_ms` を厳格検証する）。`requires` は文書のすべてのノード（外したノードも）の（操作, 書いたままのバージョン）を並べて重なりを除いたもので、読むときに求め直して照合する（取り込みの画面が中を見ずに「この Kura で動くか」を出せる）。読み込み（`Engine::load_recipe`）は、生の長さ → JSON（BOM は外す）→ `kura` → `schema`（新しすぎる・移行）→ 封筒の型と名前・説明 → 文書（`doc::load` と同じ）と封筒の全体の正規の形の長さ・深さ → 登録表と形（指摘を集める）→ `requires` の順に確認し、新しすぎる schema・未対応の操作・新しすぎるバージョンを「壊れている」より先に拒否する。旧バージョン・退役した操作は読めてフラグ（`OpStatus`。§8.4）を返す。入れ子の深さと大きさは読み書きで同じ数え方（封筒の全体で `digest::MAX_DEPTH` 段・4 MiB）なので、書けたレシピは必ず読め、読めたレシピは必ず書ける（E48）。新しい `IssueCode` は足さない（区別は既存のコードと文言）。
- **ML バッチ実体化・事前解析・優先調停（M32a・ADR-287。ADR-272 D4 を上書き）**：ML 推論は外部実体化段階として分離し、`NFR-16` の 1 ビット決定性は実体化後の具体的な `Fixed` グラフと保存に対して適用する。バッチ実行時は `EngineServices::ml_arbiter` の 2 レーン優先度キュー（`Interactive` > `Bulk`、実行中ワーカーは横取りせず待機スレッドは中止フラグで即離脱）で調停するため、エディタの ML 操作中にバッチが `Busy` で誤失敗しない。`ml_inputs` 付きレシピは `edit_ml_assets` キャッシュ（`(input_digest, generator, params_json)`＋実ファイル BLAKE3・`Gray8`・寸法検証）を優先再利用し、未キャッシュ時のみ統一順序「キャッシュ照合 → `MlArbiter` → 単一原子的 `MemoryBudget`」で `--kura-ml-worker` を呼び出して永続登録したうえ、`RowPinGuard` / `GroupPins` と `edit_job_blobs(job_id, row_ord, blob_id)`（`0023_recipe_ml_inputs.sql`）の行スコープピンで行コミット完了まで保護する。`PreAnalysisStep::AudioTrimSilence` は `auto_trim::scan_silence_bulk`（`Class::Bulk`・`Source::Lazy { resident }`・有界窓）で 32 MiB 超の長尺音声も全量 PCM 展開なしで走査し、`AllSilent` は当該行のみスキップ、`NoChange` は素通し、トリム時は具体的な `Dim::Exact` の `audio.trim { start, end }` を `Engine::instantiate_with_inputs` で一時レシピ先頭へ前置する（`SettingKey::Loop` の `Moved` 保護も維持）。複数入力の末尾への連結（`doc::compose_with_inputs` / `compose_at_with_inputs`）は `base` の最大 `InputId + 1` 以降へ衝突なく実体化スロットを割り当て、事前チェックは `head_doc` の既存 `Fixed` 実形状を読んでコンパイル後出力形状から `Recipe::precheck_shapes` で記号 ML スロットを同寸法の `Gray8` に展開する（64MP 超は対象外）。エディタからレシピ化する際は `edit_ml_assets` 由来の `Fixed` マスクを自動で `MlInputSlot` へ抽出し、`ml_remove_background` の `image.blank + layer.blend`（有効・不透明度 1.0 限定）は任意の画像寸法で劣化しない `mask.refine(invert:true) → mask.erase` へ書き換える。バッチジョブ入力 `BatchInput` は `v: 1 | 2` 二重デシリアライズを維持し、拡張なしレシピは `v: 1` で投入する。
- 末尾への連結（`doc::compose(base, recipe)`・任意位置差し込み `doc::compose_at(base, recipe, at, output_policy)`）：`compose` はレシピの入力を base の出力 0 に結び、`compose_at`（M19 段 7・ADR-258、M21 段 3 でメインチェーン単位へ一般化）はメインチェーン単位列の指定境界 `at`（`0..=backbone.len()`）の直前・直後へレシピ（DAG レシピ含む）を差し込む（直後の `BackboneUnit` の全 `entry_ports` をレシピ末尾の出力へ一括張り替えし決定的 DFS 順へ整列する。レシピのノード ID は base の `next_id` だけずらし、シードはそのまま。`ComposeOutput::KeepBase` でエディタのプリセット適用時に base の出力形式を保ち、`ComposeOutput::FollowRecipe` で従来の `compose` と一致する）。`compose` の出力は、レシピの形式が `Keep` なら base の出力 0 の形式・設定・量子化を継ぎ（「元と同じ」はヘッドの形式。エディタでヘッドを開いて同じ操作を足したときと同じ文書になる）、`To` ならレシピの形式・設定・量子化にする（エディタの「形式を変える編集操作」と同じ）。`Keep` に量子化は付けない（量子化はその形式のビット数に丸める規約なので形式と組で扱う）。展開はレシピのもの（`One`）。出力の ID は base のもの（レシピの出力の ID によらない。エディタで足した文書と同じにする）。base・レシピとも出力はちょうど 1 つで `One`。入力と読み方は base のもの（レシピの入力の読み方は既定だけ）。規則のバージョンの違う文書はつながず、継いだ文書は `MAX_DOC_BYTES` 以下。結果は元に対する累積のままで、編集の結果（量子化の前の値）にレシピを適用したものと同じ値になる。結合的（`compose(compose(a, r1), r2) == compose(a, compose(r1, r2))`。E3・E49）。
- 結び付け（`bindings`）：ノードの引数（区間なら片方）を、素材の設定（格子・ピボット・試聴のループ・コマの時間）か秒（ノードの入力のレートでフレームに変換する。`round_half_even(ms·rate/1000)`、終わりからも）で上書きする。結び付けられる引数は記述の `binds` で決まる（§7.2）。実装のない古いバージョンのノードと外したノードには置けない。`Engine::instantiate(base, recipe, 入力の形, Facts)`（およびメインチェーン任意境界への `Engine::instantiate_at`。M21 段 3）が末尾への連結と結び付けを行い、具体的な値だけの文書と、読んだ値の記録（`BoundValue`。kura-core がバージョンの記録に残す）を返す。結び付けたノードごとにシフト後 `NodeId` で位置を引き、そのノードの入力 0 へ到達する上流サブグラフ（`prefix_for`）を compile してノードの入力の形を求め（大きさ・レート・長さはアイテムの元ではなくこの推論から取る）、値を書いてからそのノードまでを compile して確認する。ピボットの小数は切り捨て（`f64::floor`）。素材の設定はヘッドの座標なので、前にレシピの中で座標・時刻を変える操作があれば拒否する（`Moved`。格子・ピボットは `SpaceMap`、ループは `TimeMap` が恒等か。相対の指定の `image.pad`・`image.fit_canvas` も座標を変えるので、素材の設定を使うノードの後ろに置く。`meta.anchor_pivot` は座標を変えないので前でもよい。§7.4）。値のないアイテムには適用しない（`Missing`）。ほかのエラーは `NoLength`（終わりからの秒で長さが決まらない）・`NotAudio`・`OutOfRange`（修正した値が範囲・操作の検証を通らない）・`Invalid`（前の部分が推論できない）・`Kind`・`Recipe`。純粋で、バージョンの作り直しは文書だけで行い、結び付けを解き直さない（E50）。
- kura-core はレシピを `edit_recipes` に持つ（M14 段 3。文書は内容アドレスの部品、結び付けは `recipe::bindings_json` の正規の JSON、並びは `pos`。名前は重なってよく、消すときはすぐ消す。docs/data-model.md §4「一括加工（M14）」、ADR-192）。一括で足したバージョンは `item_versions.job_id` を空にし、一括の対象の行（`batch_items.version_id`）で引く。
- 上書きか別名かは文書に入れず、実行するときに選ぶ。
- 見本で編集（M14 段 7・M27 段 3。ADR-199・ADR-200・ADR-278）：kura-core の `editor::open_recipe`（IPC `edit_open_recipe`）は、見本のアイテムの元（バージョン 0 の空の文書）にレシピを末尾に連結した文書でエディタを開き、レシピの結び付けをエディタの文書のノード（レシピの ID ＋ 空の文書の `next_id`）に付け替えて返す。バインディングがある場合は見本アイテムのデコード済み形と `Facts` に対して `Engine::instantiate` で選択的に解決し（見本依存の `Missing` / `Moved` / `OutOfRange` / `NoLength` / `NotAudio` はエラーにせず解決可能な結び付けのみ適用し、適用できない項目は元の見本リテラル既定値へフォールバックする）、差し替えた `(original, instantiated)` 対をセッション状態に保持する。下書きは置かず（`Autosave::off`）・開かず、保存（上書き・別名・バージョンに戻す）は `Invalid` で拒否する。内容は `recipe_replace`（`head_graph_for_recipe`＋`Recipe::from_doc`）でレシピへ戻し、保存後も結び付けが残っており利用者が手動変更していない引数は元の見本リテラルへ復元するため、外さなかった編集操作はすべてレシピの編集操作になり、無編集で往復すると同じレシピになる（手動編集または結び付け解除した引数は新しい値を保持する）。N → 1 のレシピ・今の Kura で適用できないレシピは開かない。

### 4.4 正規の符号化とハッシュ

- 文書・ノードのハッシュは、自前の正規化 JSON（キーを並べる、数値は最短の表記、空白なし。RFC 8785 に準じる）の BLAKE3 で取る。非有限の小数（NaN・±∞）は正規の JSON にできないので、エラー（`Internal`）にする（段 8 で、通知なしに `null` にしていたのを修正した。解析の結果は `Real` か理由付きの列挙で持つ。§11.1）。`serde_json::Value` の並びには頼らない（依存の feature で変わりうる）。
- 文書を DB に置くとき（M12）は、ノードを内容アドレスで分けて持つ。ブラシの点の多い文書をバージョンごとに丸ごと持つと、容量が保存回数に比例して増えるため。
- **文書の部品**（M12 の段 2。`doc_parts`。形は凍結：E34）：文書を 3 種類の部品に分け、同じ内容の部品は 1 つだけ持つ（DB の
  `edit_objects`・`edit_edges`。docs/data-model.md §3）。本文は正規の JSON、ダイジェストは「ドメイン付きの BLAKE3 に長さ付きの本文」
  （`Hasher::new(<ドメイン>).bytes_with_len(本文)`）で、本文だけから求め直して照合できる（`Node::digest` の `kura-node-v1` は使わない）。

  | 部品 | 本文 | ドメイン | 子 |
  |---|---|---|---|
  | chunk | 配列 1 つ（1〜64 要素。元の配列の `[64k, 64k+64)`） | `kura-doc-chunk-v1` | なし |
  | node | ノードのオブジェクト。切った引数の値は `[]`、最上位に `"$chunks": {<引数名>: {"count": N, "parts": ["<hex>", …]}}`（切った引数があるときだけ） | `kura-doc-node-v1` | 切れ目（引数名の UTF-8 のバイト順 → 切れ目の順） |
  | doc | 文書のオブジェクト。`"nodes"` をノードの部品のダイジェストの 16 進の配列にしたもの | `kura-doc-root-v1` | ノード（文書の順） |

  - 切る規則：ノードの `params` の最上位の値のうち、要素が `PART_CHUNK`（64。凍結）を超える配列を、位置 0 から 64 個ずつ切る。登録表に
    依らない（`Engine` なしで分けられる）。64 個以下の配列は切らない。切れ目の境界は追記だけの配列（`session::log::CHUNK`。§12.12）と
    同じなので、ブラシを足したバージョンどうしで前の切れ目を共有する（200 本 → 210 本で新しく書く部品は最後の切れ目・ノード・ルートだけ。5 万本・約
    15 MB の文書に 10 本足して保存すると、新しく書くのは約 0.1 MB）。部品は文書の中の同じ値より浅く、`MAX_DEPTH` を超えない。
  - つなぐ（`doc_parts::join`）ときは、ルートから子をたどり、各部品について「ある・種類が合う・本文からのダイジェストが合う・本文が正規の
    JSON」を確認し、`$chunks` の `count` と切れ目の数・長さ（最後だけ 1〜64、ほかは 64）・シェルが `[]`・切っていない長い配列がないことを
    照合する（同じ文書は必ず同じルートになり、ルートが同じなら文書も同じ。DB では文書をルートの行の ID で比べられる）。壊れていれば `Invalid`
    （`BadGraph`）。読む本文の合計が `MAX_DOC_BYTES` の 2 倍を超える組（同じ切れ目を何度も参照して膨らませるもの）と、つないだ文書が
    上限を超えるものは `Limit`。つないだバイト列は文書の読み込み（`Engine::load`）に通して使う。外の本文を読むので、壊れた入力の
    テスト（ChaCha8）とファズの対象 `doc_parts` を持つ。

### 4.5 選択（N → 1。M14 段 6。`selection`。ADR-197）

- 入力の役割 `Selection` の値は、一括で選んだ N 件の今の内容を選んだ順に 1 つのフレームの列にしたもの（`selection::frames`。推論は
  `selection::shape`）。1 枚の画像はフレーム 1 つ（表示時間 `STILL_MS` = 100 ms）、フレームの列（アニメ）はすべてのフレームを順に
  （元の位置と表示時間のまま）。音声・空は拒否する。
- キャンバスは入力のキャンバスの幅・高さの最大。入力ごとのキャンバスを 9 点の揃え（`geom::Anchor`。既定は中央）の位置に置く
  （⌊余り·係数/2⌋。割り切れない余りは左・上へ。`image.fit_canvas` と同じ）。形の推論は、大きさが分かっていてすべて同じでどれも
  いっぱいなら Full、違えば Trimmed、上限しか分からなければ Unknown。
- 形式は、すべて同じで Indexed8 でなければそのまま、ほかは 16 ビットの入力があれば Rgba16、なければ Rgba8（パレットは入力ごとに
  違いうるので推論でも描画でも同じ規則にする。値は変えずに広げるだけ。`selection::common_format`）。シートの `fill` がその形式で
  表せない（グレーに灰色でない色、アルファのない形式に不透明でない色）ときも Rgba8・Rgba16 に広げる（ADR-198）。
- メタデータは ICC だけを運ぶ：すべての入力の ICC が同じ（バイト列が一致）ならそれを持ち、違う・一部にしかないなら持たず、sRGB で
  ない ICC があれば警告（`ColorSpaceAssumed`。色の変換はしない。§5.2 の v1 の規則。段 6 の検証のあとの利用者の決定。ADR-198）。
  入力の格子・ピボットは捨てる。繰り返しは無限（0）。`selection::frames` は値と警告（`Selected`）を返す。
- 引数の確認（`SheetParams::validate`）：間隔は 0〜4,096、1 行の数は 1〜4,096（`sprite.pack_grid` と同じ）。実際に 1 行に並ぶ数は
  min(1 行の数, フレームの数)（`columns_in_row`）。
- 乱数の元（`InputValue::source`）は、選んだ順の内容のハッシュの列のダイジェスト（`selection::source`。ドメイン
  `kura-selection-v1`、数と並びが効く）。
- スプライトシートの文書（`selection::sheet_graph(SheetParams, フレームの数)`）：入力 0 を `Selection`、`sprite.pack_grid`（1 行のセルの数は
  指定（1〜4,096）か ⌈√フレームの数⌉。`columns_for`）、出力は PNG。シートの引数 `SheetParams { columns?, gapX, gapY, fill?, anchor }`。
- 作ったアイテムの元は、できたファイル（バージョンの文書に N 件の入力を持たない。利用者の決定 1）。来歴は `item_sources`（docs/data-model.md）。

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

- 将来の `Video`・`Model` は、内容を展開しない参照の値として足す（§15）。`Clips` は、その値を使う操作を作る段で足す。
- レイヤーは値にしない（ADR-249 (2)。前の計画にあった `Layered` は作らない）。レイヤーは文書のメインチェーン（線形の操作のチェーン）とブランチ（レイヤーの内容のチェーン）を合成のノード `layer.blend` でつないで表し、psd・aseprite のレイヤーは読んだらメインチェーンとブランチの文書に展開する（M20・M22。docs/roadmap.md）。
- `Frames` は、すべてのフレームを共通のキャンバス（`canvas: Size`）の中の `offset` の位置に置く。形式・パレットはそろえる。フレームごとに大きさ・位置が違ってよい（トリムしたスプライト）。メタデータ（格子・ピボット・スライス）はキャンバスの座標。どのフレームもキャンバスいっぱいのときだけ「いっぱい」（`full`）で、フレームごとの持ち上げ（§7.1）はいっぱいのフレームの列にだけ適用する。
- `Audio` のチャンネル数は 1〜65,535。

### 5.2 画素

- アルファは常にストレートで持つ。乗算済み（premultiplied）にするのは、色を混ぜる計算のバンドの中だけ。ドット絵では α=0 の画素の色も保つ必要があるため。
- 形式：`Indexed8 + Palette（256 色まで、RGBA8）`、`Gray8`、`GrayA8`、`Rgb8`、`Rgba8`、`Gray16`、`GrayA16`、`Rgb16`、`Rgba16`（9 つ。`value::PixelFormat`。M19 段 1 で一覧を実装に合わせた）。チャンネル数は元のまま持つ（JPEG を RGBA にすると 33% 増えるため）。
- f32 と線形光は、フィルタ（平滑なリサイズ・任意角の回転・M24 の自由変形／遠近の補正／ワープ／ゆがみ［マスク補間 `outside: "mask"` を除く］）の行のバンド／出力タイルの有効入力窓の中、線形光の表の操作（M19 の露出・ホワイトバランス。表の各項目を線形光で求める。§19.1）の表を作るとき、および M19 段 3 のぼかし（縦帯の流しリングで 2^24 固定小数へ変換する）・ビネット（タイルごと）だけで使う。画像全体を f32 にしない。行き来は `imaging::linear`（8・16 ビットの `dec` の表と `encode`。M19 段 1 でリサイズから値を変えずに切り出し、段 3 で全 `f32` で `encode` とビット一致する高速化表 `Tables::encode` を足した。段 4 の任意角の回転と M24 の変形 4 操作も `Tables::encode` を使う）。
- 実体は 256×256 の CoW タイル（`Arc<Vec<u8>>`。`value::TILE`）で持つ。Indexed8 の番号はパレットの色の数より小さいこと（作るときに確認する）。
  - ペン・塗りつぶしでは、触れたタイルだけを複製する。取り消しの履歴とキャッシュがタイルを共有するので、メモリが増えにくい。
  - 操作の部品の API はタイル単位だけ（`Raster::update_tiles`、段 10 の `from_tiles_picked`・`derive_picked`：選んだタイルだけを `par_blocks` で作り、ほかは前の値のタイルを共有するか無効なタイルにする）。以前の「タイルと行のバンド（64 行）の 2 つの API」のバンドの API は作っていない（使う操作がない。`determinism::BAND_ROWS` は並列の分け方の定数として残っている）。行のバンドを使うのは、平滑なフィルタの f32 の作業（下）と、ダイジェストのバンド（§8.6）の中だけ。
  - プレビューは範囲（タイル）と縮小のレベルで描ける（§12.5・§12.7）。
- 範囲の描画の規約（段 10）：等倍で範囲を描いた値の有効なタイル（valid）の中は、全体を描いた値と同じ。次の 3 つで守る。
  1. 各タイルを `apply` と同じ閉包で作る。浮動小数の足す順は出力の画素ごとに決まる（タイル・バンドの分け方によらない）。
  2. 乱数は絶対位置（`rng_at`。§8.2(3)）。
  3. 入力は、操作が申告した依存（`Op::reach` の逆写像）の中だけを読む。依存の外のタイルは無効なタイル（仮の内容と「読んだ」フラグを持つ。読むと記録され、`read_rect` は `Internal`）にしておくので、外を読めば失敗する形になる（実行器は捨てて全体で描き直す。§12.5）。申告の正しさは性質テスト（`reach_is_sound`：依存の外を壊しても範囲の中が変わらない）で監視する。
- タイルの 1 辺は 2 つの定数で持つ：`value::TILE`（値の実体と並列の分け方）と `render::region::VIEW_TILE`（配信と変わった範囲の報告の単位）。値はどちらも 256 だが意味が別なので、別の定数にする（片方を変えても、もう片方に効かない）。
- 範囲の座標系：画素はキャンバスの座標で持つ（1 枚の画像はその画像の座標、フレームの列は共通のキャンバスの座標。トリムしたフレームの画素 (x, y) はキャンバスの (offset.x + x, offset.y + y)）。範囲はフレームの番号（画像は 0）ごとの矩形の集合（64 個を超えたら外接矩形に畳む）。音声は全チャンネルに共通のフレームの区間。変わったタイルの報告（§12.6）だけは、フレームの画像の座標のタイル。
- 画素を動かすだけの操作（切り抜き・キャンバス・反転・90° 回転・最近傍の整数倍・トリム・分割・結合・描画）は、画素の形式によらないコードで書き、ビット単位で正確に動かす。Indexed8 はパレットのまま扱う。
- 色を計算する操作（平滑なリサイズ・フェード・色の置き換え）は、RGB(A) の 8/16 ビットだけを受ける。Indexed8 を渡すと、推論の段階で「RGBA8 になる」と分かるので、エディタはパレットが失われることを先に通知できる。
  - 例外（M19 段 1）：位置によらない画素ごとの調整（`adjust.*`）はグレーを受け（引数によってグレーのまま描くか RGB に広げる。推論で分かる）、Indexed8 はパレットの色に適用してパレットのまま扱う（番号は変えない）。近傍・位置に依る M19 の効果（ぼかし・ビネット・ノイズ）は Indexed8 を Rgba8 にする。回転（`image.rotate`）は補間も透明余白も生じない 90° 倍数（`size: None` の 0°・±180°・±90° `expand`、および 90° 倍数の `crop`）ではパレットのまま保ち、それ以外の 90° 倍数（`keep`・`size` 指定の `expand`）と任意角は Rgba8 にする。§19.1・§19.5。
- ICC は値に付けて運ぶ。M20 段 6（§20.6・ADR-249 (5)・ADR-260）で色の管理（`imaging::color`）を導入し、文書スキーマ 4 の `working_color_space: Option<WorkingColorSpace>`（`Srgb`｜`DisplayP3`）が指定された文書では、入力境界で有効な Matrix+TRC（sRGB・Display P3・Adobe RGB・ProPhoto・その他一般の RGB Matrix+TRC）および `GRAY`+`kTRC` プロファイルを作業色空間へ決定的に変換し、明示的な変換操作 `color.convert` v1 も提供する。`working_color_space == None` の文書（既存スキーマ 3 文書すべて）は従来どおり無変換で 1 ビットも結果を変えない。CLUT・CMYK・破損・特異行列など変換不能なプロファイルは画素・ICC を変えずに通し、`ColorSpaceAssumed` 警告を 1 回出す。線形光の計算は作業色空間共通の sRGB 伝達関数で行う（sRGB・Display P3 とも同一の sRGB TRC のため、変換後の 4 標準空間では `ColorSpaceAssumed` 警告は出ない）。EXIF の向きは、デコードのときに画素へ反映してフラグを消す。
- 段 5 で凍結した式（詳しくはソースの冒頭）：
  - 形式の変換（`imaging::pixels`・`imaging::convert::convert_pixel`）：深さは 257 倍と `⌊(2v + 257)/514⌋`、グレーは Rec. 709 の整数の式 `⌊(2126R + 7152G + 722B + 5000)/10000⌋`（符号化された値のまま）、アルファを外すときは下地に `⌊(c·a + m·(M−a) + ⌊M/2⌋)/M⌋`。
  - 減色とディザ（`imaging::quantize`・`imaging::dither`）：メディアンカット、組織的（8×8 の Bayer。オフセットは `⌊(2B + 1 − 64)·S / 128⌋` の床で、位置はキャンバスの座標なのでトリムしたフレームでも同じ位置に同じしきい値）・誤差拡散（Floyd–Steinberg の 16 倍の整数）。アルファ 0 の画素は変更せず誤差も運ばない。色の数が上限以下ならディザしない。色の表はフレームごとに作って併合し（作業領域は 1 フレームぶん＋色の表）、その大きさを推論で `max_value_bytes` と照合する。並べ替え・分割・割り当ての途中でも中止を確認する。
  - リサイズ（`imaging::resample`）：最近傍は `⌊(2x+1)·in/(2·out)⌋` の整数。box・bilinear・Lanczos3 は線形光の乗算済みの f32 で、重みは f64 で求めて正規化し、横→縦の順に、元の行の小さい順に足す（タイル・バンドの分け方によらない）。大きさの変わらない軸は混ぜない（重みは恒等。ただし片方の軸だけ変わるときは線形光を通るので α = 0 の色は 0 になる）。両方とも変わらないときは混ぜずにそのまま通す（Indexed8 は Rgba8 に広げるだけ）。ICC が sRGB 伝達関数（sRGB・Display P3・グレースケール sRGB。`imaging::icc::has_srgb_transfer`）に見えない画像を平滑なフィルタで混ぜたときは `ColorSpaceAssumed` の警告を出す（M19 段 6 で全 7 線形光操作と統一。§19.6）。

### 5.3 音声

- 値は f32 の**チャンク**の表で持つ（M13 段 1。`value::Audio`）：チャンネルごとに正規の区切り [k·C, min((k+1)·C, frames))（C = `AUDIO_CHUNK` = 65,536 フレーム。1 チャンネル 1 チャンクが 256 KiB）のチャンクを並べ、`Arc` で共有する。チャンクは内容（`Data`）・遅延のソースの参照（`Source`。読むときにソースの LRU から読む。§9.11）・無効（`Hole`。範囲の描画で描かなかったもの。内容を持たず、読むとエラーで読んだフラグが立つ）のどれか。区切りが正規なので、同じ長さの値は同じ形の表を持ち、等しさ・共有の比べ・継ぎはぎを番号だけで行える。内容は読む API（`read`・`chunk_data`・`for_each_chunk`・`read_planes`）で読み、長い音声は `AudioBuilder` か `from_source` で組む（`Audio::new` は短い音声・テスト用の互換の API。全体を連続にする `to_planes` は本番のコードで使わない：`tests/rules.rs`）。並列の処理は（チャンネル, チャンク）の組（`audio::render_all`・`render_chunks` が `par_blocks` で描いて表に入れる）。チャンクは並列の分け方でもあるが、結果に効く区切りには使わない（§8.2）。`determinism::AUDIO_BLOCK`（4,096 フレーム）は段 6 の並列のブロックで、M13 段 1 からは音声で使っていない（定数は残した）。位置は絶対フレーム（`u64`）で表す。
- int16 / int24 → f32 → 元のビット数の往復は、ちょうど元に戻る（24 ビットは f32 で正確に表せる）。変更していない経路の出力はビット一致させる。
- 操作は「絶対フレーム位置の関数」か「状態を順に運ぶフィルタ」のどちらかにし、区間ごとに描けるようにする。チャンクの切り方を変えても結果は同じ（E18）。
  - 段 6 から、音声を出す操作は「カーネル」（`audio::AudioKernel`：`rate`・`channels`・`frames`・`render(ch, start, out)`）を `Op::audio_kernel` で返す。前計算（ラウドネスの計測・フィルタの表）はカーネルを作るときに 1 度だけ行い、`render` は出力の区間を描く関数にする（同じ位置にはいつも同じ値。M17 段 1 から、値に効かないキャッシュ（続きのストリーミング）は持ってよく、並列の処理の間で共有しないかロックで守る。§18.1）。M17 段 1 で、同じ計算を分け合うチャンネルの組を一度に描く API（`lane_width`・`render_lane`。既定は各チャンネル 1 組）を足し、描画側（`render_all`・`render_chunks`）は（組, チャンク）ごとに描く（M/S・ステレオのリンクで同じ計算を 2 回しない）。`apply` は同じカーネルを `audio::render_all` で描くだけ（段 6 の当時は `AUDIO_BLOCK` ずつ `par_blocks`。M13 段 1 からは（チャンネル, チャンク）ごと）。段 6 の E18 は、登録されたすべての音声の操作の例で、カーネルをチャンク 1・7・4,096・全体で描いた値（全体の長さ）が `apply` と同じか、レート・チャンネル数・長さが同じかを照合した（M13 段 1 で広げた。下の段落と §17）。音声を出すのにカーネルを返さない操作は失敗にする。
  - M13 段 1 でカーネルの API を改めた：`render` は `Result`（入力は `Audio::read` で読み、無効なチャンクを読めば `Internal` とフラグ、ソースの読みのエラーは `Io`）、`passthrough`（出力が入力 0 をずらしてコピーしたもの（trim は `Some(start)`、恒等は `Some(0)`）。実行器はずれがチャンクの倍数で長さの合うチャンクを入力の実体で共有する）、`meta`（メタデータを書く操作（set_loop）が書くもの）。カーネルが入力 0 のどこを読むかは `Op::audio_reach`（既定は `reach`。normalize は `reach` が全体で `audio_reach` が同じ位置）で申告する。何も変えない引数（0 dB のゲイン・長さ 0 のフェード・同じレート・1 チャンネルのモノラル）のカーネルは `Identity`（`apply` と同じ実体）。E18 は、値・メタデータ・警告・エラーが `apply` と同じこと、`passthrough` がずらしたコピーと同じこと、入力を遅延の値・`audio_reach` の外を無効にした部分の値にしても同じことを照合する。
  - 表示の計測の K 特性の IIR は解析の側で順に流す（`analysis::loudness` の窓のカーネル `LoudnessScan`。窓の切れ目で状態を運ぶ）。M17 段 1 から、状態を運ぶ操作（EQ・コンプ）は、操作が申告した状態の表（内部用の解析）から区間を描くカーネルにする（`audio::state`。§18.1）。カーネルは区間の先頭より前の表の格子の状態から入力を消費して進め、格子をまたぐたびに表の次の状態に読み替えるので、値は「表と入力」だけで決まり、区間の切り方によらない。
- 2 パスが要る操作（正規化）は、段 6 では `apply`（カーネルを作るとき）の中で計測する。段 8 で、必要な解析を申告し、実行器が先に解く API（§11.2）を足し、正規化は内部用の解析 `audio.loudness_gating` を申告して使う形に移した。表示の `audio.loudness` と同じ関数なので、表示する値と正規化で使う値が一致する（E26）。M13 段 1 から、範囲の描画で計測の入力が部分の値（trim の出力を範囲で描いたもの）なら、入力のポートを窓ごとに描いてストリームの解析で解く（ストリーミング求解。§12.5）。
- 元のビット深度・サンプルレートは `AudioMeta.source` に残し、書き出しの既定値に使う。整数の PCM と f32 の変換は WAV・AIFF・FLAC で同じ式（`codec::pcm`：読みは v / 2^(幅−1)、書きは round_ties_even を範囲で止める。NaN は 0、ディザはしない）。左詰めの 32 ビットで出す FLAC・ALAC のデコーダの値も 32 ビットの式で読むと元の幅の式と同じ値になる。書き出しのビット数は、設定（`float` > `bits`）→ 元の形式 → 16 の順で決める（`codec::pcm::target`）。元の形式から決めるとき、浮動小数を書ける形式（WAV・AIFF）は元が浮動小数なら浮動小数（`float: false` を指定すれば 16 ビット）、書けない形式（FLAC）は整数の最大の幅（24）。元の幅が書けない形式では、それ以下の最大の幅にする（32 ビットの整数の元を FLAC に書くと 24）。指定した幅が書けなければ `Unsupported`。

### 5.4 形の推論

```rust
pub enum Dim { Exact(u64), AtMost(u64) }  // 内容で決まる操作（透明・無音のトリム）は AtMost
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

## 6. メタデータの写像方法

各操作は「座標をどう写像するか」（`SpaceMap`）と「時刻をどう写像するか」（`TimeMap`）を申告するだけでよい。座標や時刻を持つメタデータは、エンジンがまとめて写像する。操作を書く人がメタデータを扱い忘れることがなく、新しいメタデータを足しても操作を修正しなくてよい。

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
| スプライトの格子・ピボット・スライス | `SpaceMap` で写像する。範囲からはみ出したものは警告を出して落とす。格子は、写像したあとでセルが整数にならなければ落とす |
| ループ区間・マーカー（音声） | `TimeMap` で写像し、出力の長さで詰める。一部がはみ出たら切り詰めて警告、空になったら落として警告 |
| ICC・DPI | そのまま運ぶ。保存できない形式なら落とす |
| EXIF の向き | デコードのときに画素へ反映し、フラグは持たない |
| そのほかの EXIF・PNG のテキスト・音声のタグ | そのまま運ぶ。書き出しの設定で残すかを決める |
| アニメのタイミング・aseprite のタグ | フレームを並べ替える・選ぶ操作が写像する |
| ライブラリの情報（タグ・評価など） | 値には入れない。読むのは明示の操作か、結び付けられた引数（M14）だけ。読んだ値はバージョンの記録に残す |

- 座標の計算はすべてあふれを確認し、あふれたものは「範囲の外」として落とす（落ちない）。引数の座標は ±2^31 まで（`geom::COORD_LIMIT`。読み込みで確認する）。
- 書き出し先で失うものは、エンコーダの `MetaCaps` と照合して、保存する前に一覧で出す（例：「jpg ではアルファが失われます」「mp3 ではループ点を保存できません」）。`MetaCaps` は、可逆か（`lossless`：ほかの項目の範囲の中の値ならそのまま戻るか）・透明（`alpha`：`None`・`Binary`（GIF のように 0 か 255）・`Full`）・パレット・色の数の上限（`max_colors`：GIF は 256。超えると減色）・16 ビット・ICC・EXIF・DPI・テキスト・アニメ・ループ点・マーカー・タグを持つ。形式の表の `caps` は形式として保存できるもの、エンコーダの `caps(format, options)` はそのエンコーダがその設定で実際に書けるもの（例：固定の WebP のエンコーダはアニメを書けない）で、事前の警告はエンコーダのほうを見る。
- ループ点のコンテナ：WAV は `smpl`（と `cue `）、AIFF は `MARK` と `INST` の sustainLoop、Ogg・FLAC は `LOOPSTART`・`LOOPLENGTH` の Vorbis コメント（終わり = LOOPSTART + LOOPLENGTH。含まない）。どの形式も、ループ点は `start < end ≤ 長さ` のときだけ書く（範囲の外・長さ 0・逆向きは書かない。正規の生成側は作らないが、`AudioMeta` を直接組む呼び出し側のため）。MP3・m4a・AAC のループ点は読まない（`MetaCaps` も持たない）。FLAC はマーカーを持てない（`MetaCaps.markers` が偽なので、保存の前の一覧（上）に「マーカーを保存できません」と出る。エンコーダは通知なしに書かない）。

## 7. 操作

### 7.1 trait

```rust
pub trait Op: Send + Sync + 'static {
    const ID: &'static str;            // "image.crop"
    const VERSION: u16;
    type Params: OpParams;

    /// 入力の数と種類、出力、Frames などへの持ち上げ方（Lift）、乱数を使うか。
    fn signature() -> Signature;
    /// 形の推論とメタデータの写像方法。描かない。
    fn infer(p: &Self::Params, inputs: &[Shape], cx: &InferCx) -> Result<Inferred, Issues>;
    /// 実際に計算する。中止の確認・乱数・警告は cx を通す。
    fn apply(p: &Self::Params, inputs: &[&Value], cx: &mut ApplyCx<'_>) -> Result<Applied, EngineError>;
    /// 実装を消した古いバージョン `from` の引数を、結果を変えずにこのバージョンへ移す（§8.4）。
    fn migrate(from: u16, raw: serde_json::Value) -> Result<serde_json::Value, String>;
    /// 適合テスト（E9）とゴールデンの例。
    fn examples() -> Vec<Example<Self::Params>>;
    /// この引数で描くときの数値の性質（既定は signature().numeric）。最近傍のリサイズは Exact を返す
    fn numeric_for(p: &Self::Params) -> Numeric;
    /// 追記だけの引数（描画）の差分の適用：前の引数の出力に、追記分だけを適用する（全体を再適用したものとビット単位で同じ）
    fn apply_appended(prev: &Self::Params, prev_out: &Value, p: &Self::Params, cx: &mut ApplyCx<'_>) -> Option<Result<Applied, EngineError>>;
    /// 音声を出す操作のカーネル（§5.3）：前計算を 1 度だけして、出力の区間を描く純粋な関数にしたもの。apply も同じカーネルで描く
    fn audio_kernel(p: &Self::Params, inputs: &[&Value], cx: &mut ApplyCx<'_>) -> Option<Result<Box<dyn AudioKernel>, EngineError>>;
    /// 申告しうる解析（ID, バージョン）の一覧と、この引数・入力で実際に申告するもの（§11.2）。apply は cx.analysis で受け取る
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
    /// プレビューのレベル（§12.7）。既定は FullOnly（等倍で描く。チェーンの継ぎ目になる）・同じ引数
    fn preview(p: &Self::Params) -> Preview;
    fn preview_params(p: &Self::Params, level: u8, inputs: &[Shape], full: &[Shape]) -> Self::Params;
}
```

- `Lift::PerFrame` と申告した画像の操作は、アニメやスプライトの集まりにもそのまま使える。透明のトリムのように「全フレームの外接の合併で切るか、フレームごとか」で意味が変わる操作は、`Lift::None` にして引数で扱う。
- `apply` が受け取る値にはメタデータも付いているが、出力のメタデータはエンジンが入力 0 のものを写像して付け直す（§6）。メタデータを書く権限（`MetaAccess::Write`）を申告できるのは、メタデータを設定・消す操作（`meta.set_grid`・`meta.set_pivot`・`audio.set_loop`）と、値の種類を変えて格子を書く・消す操作（`sprite.split_grid`・`sprite.pack_grid`）だけ。Write の操作が座標を持つメタデータを写像するときは、`ApplyCx::rules`（文書の全体の規則のバージョン）を `mapping::map_image_meta_for` に渡して、文書の規則の写像方法を使う（規則のバージョンを上げても、古い文書を古い写像方法で描けるように）。フレームに持ち上げる操作は書く権限を持てない（登録で拒否する）。
- 持ち上げのとき、各フレームはフレームの列のメタデータを持った 1 枚の画像として渡す（単体の画像と同じ見え方）。持ち上げられるのは、キャンバスいっぱいのフレームの列だけ（推論で `Trimmed` なら計画の段階で、`Unknown` なら実行のときに確認して拒否する）。出力の大きさが決まらない（`AtMost`）入力でも、出力の大きさが入力で決まる操作なら持ち上げられ、写像方法は実行で決まる。入力の大きさが決まっているのに出力が `AtMost` になる操作（内容で大きさが決まる）は、フレームごとに大きさが変わりうるので持ち上げない。
- `Applied` の `space`・`time` は実際の写像方法。推論が `Unknown` なら必ず返し、そうでなければ返さないか推論と同じものを返す。実行器が確認し、食い違えば内部エラーにする（E9）。
- **段 10 で足したメソッド**（ADR-154）は、どれも既定のままで正しい（遅いだけ）。既定では、実行器は引数を全体で読み・推論し・再適用し、範囲の描画を使わずに全体を描き、変わった範囲を全体とみなし、プレビューでは等倍で描く（そこが継ぎ目になる）。等倍の値に効くのは `apply`（と `apply_appended`・`apply_region`・`audio_kernel`。どれも `apply` と同じ値を返す規約）だけ。
- `apply_appended`（段 5 からある API）および入力・キャッシュ状態を受け取る拡張口 `apply_appended_with_inputs`（M24 段 3 で追加。既定は `apply_appended` へ委譲し既存操作は無変更）を実行器（`render_cached` と、`render_area`・`render_view` の全体で描くノード）が使う条件：持ち上げない・先に解く解析がない・メタデータを写像する操作（`MetaAccess::Map`）で `time` が `Identity` かつ `space` が `Identity` または `Reset`（M24 段 3 で `SpaceMap::Reset` を解禁。`run_appended` は常に元の入力 0 から `with_mapped_meta` を計算するため `Reset` は冪等で `apply` と値・メタデータ・警告すべて一致する）・前回の描画と実装（ID・バージョン）・規則・派生したシード・レベル・入力の指紋が同じでキーが違う・前回の出力（由来 `Exact`）がキャッシュにある（§12.4）。`prev_out` には前回の描画の出力（メタデータを写像したあとの値）、`apply_appended_with_inputs` にはさらに元の入力列 `inputs` と前回の不透明キャッシュ状態 `prev_state: Option<&dyn OpState>`（`Applied::state` に載せた疎変位場等、`NodeCache` の容量へ厳密計上）を渡す。警告は追加分だけを出す（前の部分は実行器が前回の警告を前に足すため、空→非空の初回遷移や出力形式変更時は `None` を返して `apply` へフォールバックさせ、入力由来の一度きり警告 `ColorSpaceAssumed` を `apply` 側で 1 回だけ発行する）。追記でなければ None（全体を再適用する）。
- `parse_appended`：読んだ引数 `prev` の追記だけの配列 `field` に、正規の形の要素 `items` を足した引数を、追加分だけ読んで作る。結果（読めない要素の指摘も）は、足したあとの JSON を全体で読んだものと同じ（文言は `op::unreadable_params` でそろえる）。`infer_appended`：同じ入力の形での `prev` の推論から、`p` の推論を追加分だけで求める。結果（指摘も）は `infer` と同じ。どちらも既定は None で、段 10 では `paint.actions` が実装する（全例のすべての切れ目で、全体と同じことを `parse_appended_equals_parse`・`infer_appended_equals_infer` が照合する）。5 万本のブラシの文書でも、追記 1 回の推論が O(全点) にならない。
- `REGION`・`apply_region`（範囲の描画。§12.5）：`REGION` が真で、`reach` が `Global` でない引数では、`apply_region` が必ず Some を返す（`region_declarations_match_the_implementation` が監視する）。偽か `Global` なら、実行器は全体を描く（入力も全体で）。`apply_region` は `tiles`（フレームごとの値のタイル）だけを `apply` と同じ値で描き、ほかのタイルは `base`（前の出力。大きさ・形式・パレットが同じ）のタイルを共有するか、無効なタイルにする。入力は逆写像で求めた範囲を覆うタイルだけが有効で、その外を読むとエラーになる。メタデータ・写像方法・警告は `apply` と同じ（範囲によらない）。持ち上げる操作は 1 フレームずつ呼ばれる。段 10 で実装した操作：`image.crop`・`flip`・`rotate90`・`canvas`・`resize`（最近傍・平滑・同じ大きさ）・`convert`（Indexed8 以外）・`meta.set_grid`・`meta.set_pivot`・`palette.replace`（どれも `apply` の閉包を関数に切り出して使い回す。値は同じ）。
- `reach`：出力が入力 0 のどこに依るか（`render::region::Reach`。§12.5）。保守的であること（大きめでよく、小さすぎてはいけない）。2 つ目からの入力には、いつも全体で依るとみなす。`param_change`：入力が同じとき、引数を `old` から `new` に変えて出力が変わりうる範囲。`effect`：出力が入力 0 と違いうる範囲（外す・入れるときに使う。出力と入力 0 の形が同じときだけ）。範囲はどれもキャンバスの座標（§5.2）で、持ち上げる操作は 1 フレームの画像の座標で返し、実行器が全フレームに広げる。段 10 の申告：`reach` は範囲の描画を持つ 9 つの操作と `paint.actions`（塗りつぶしがなければ `Same`）・`audio.gain`・`fade`・`mono`（`SameTime`）・`trim`（`Segments`）・`resample`（`Rate`）・`audio.set_loop`。`param_change`・`effect` は、`image.canvas`（`fill` だけを変えたら入力の外の部分）・`paint.actions`（`param_change` は共通の先頭と末尾を除いた違う動作の範囲の和、`effect` はすべての動作の範囲の和。ストローク 1 本の範囲は、点の列を 32 個までに区切り（1 区切り 8 点以上。境の点は両方の区切りに入れる）、区切りごとの外接矩形（`paint::stroke::stroke_bounds`。ブラシの広がりを足してキャンバスで切る）の和：経路は隣り合う 2 点の外接矩形の中を通るので、和は押した画素をすべて覆い、1 つの外接矩形より締まる（`stroke_area_covers_long_strokes`）。塗りつぶしはそのフレーム全体（`param_change` では、違う動作のあるフレームなら、後ろの同じ塗りつぶしもそのフレーム全体））・`audio.fade`（区間）・`meta.*`・`audio.set_loop`（画素・サンプルが変わらない。`Empty`）と、`image.convert` の `effect`（同じ形式なら入力のまま）。`image.trim_alpha`・`sprite.split_grid`・`sprite.pack_grid`・`audio.normalize` は既定（`Global`）のまま。
- `preview`・`preview_params`（プレビューのレベル。§12.7）：`Preview::Scaled`（引数をレベルに縮めて描ける）・`Preview::Skip`（画素を描かず、メタデータをレベルの座標で書く）・`Preview::FullOnly`（既定。等倍でしか描けない）。`preview_params` はレベル `level`（1〜3）の引数を返す。`inputs` はレベルの入力の形、`full` は等倍の計画での同じノードの入力の形（縦横比を保つ自動の軸をレベルの形だけから求めると、丸めのずれが広がるため）。矩形を入力の中に収める必要のある操作はレベルの入力に収め（clamp）、大きさを決める操作は等倍の出力の ⌈n/2^level⌉ を目指す。実行器は結果をレベルの形で推論し直し、通らなければ Scaled は計画をレベル 0 に落とし、Skip はそのノードを外す。操作ごとの扱いは §12.7 の表。
- `work_bytes` と `Work { shared, per_task }`（メモリの予算。§12.10）：描く間に、入力と出力の値のほかに使う作業領域の見積もり。`shared` は描く間に 1 つだけ持つ量（色の表・重みの表・途中の平面）、`per_task` は並列の処理（`par_blocks` の 1 ブロック・1 タイル）ごとの分で、同時に動く処理の数（プールのスレッドの数。呼び出し側が知っている）を `Work::total(tasks)` に渡して足す。`inputs` は `infer` と同じ形（持ち上げる操作はフレームの画像の形。フレームは順に適用するので 1 フレームぶん）。値を変えない。既定は 0（タイル・ブロック 1 つぶんの一時の領域は数えない）。値の数倍を持つ操作だけが上書きする：Indexed8 への `image.convert`（色の表）・平滑な `image.resize`（重みの表と列の作業。`imaging::resample::smooth_work`）・`render_all` で描く音声の 6 つ（`audio.gain`・`trim`・`fade`・`mono`・`normalize`・`resample`。出力 1 チャンネルぶん）・`paint.actions`（動作は順に適用するので、動作ごとの量の最大を `shared` で申告する。フレームの列はキャンバスの大きさで求める。差分の適用も全体の申告に収まる）。0 でない操作の一覧は `ops::tests::work_bytes_are_declared_where_values_are_multiplied` が監視する。
  - `paint.actions` の動作ごとの量（`PaintAction::work_bytes`）：塗りつぶしは `paint::fill::fill_work`。画素の集合 2 枚ぶん（同じ色の画素の集合と、それを集める間のタイルごとの語。連結なら、集めたあとは塗った画素の集合。1 枚は行を 64 ビットの語にそろえた `paint::mask::mask_bytes`）で、連結ならさらに区間の待ち行列の上限ちょうど（`paint::fill::queue_cap`：画素 2 つに 1 要素 ＋ 行の数の 2 倍 ＋ 65,536。1 要素 12 バイト）。待ち行列は描く前に上限ちょうどを `try_reserve_exact` で確保して伸ばさない（倍々に伸ばすと上限の 2 倍近くまで確保しうる。申告と、上限を超えたときの `Limit` が同じ式から決まる）。1px の市松を 8 連結で塗ると区間が 1 画素ずつになって待ち行列が画素の数に比例するので、上限で数える（ふつうの形では確保だけで触れるページは少なく、見積もりは大きめに出る）。ストロークは画素の集合 1 枚 ＋ ブラシの形の画素の列 ＋ 点のコピー（どれも 1 点 16 バイト）。実測は §9.9。確認：`ops::paint::actions` の `work_covers_the_fill_and_stroke_buffers`・`paint::fill` の `work_counts_the_masks_and_the_whole_queue`、kura-devtools の `mem_smoke` の `png-fill-png`。
- 引数の指紋とノードのキー（`op.rs`。段 10）：
  - `ParamSchema::append_field()`：追記だけの配列の引数（`ParamKind::Strokes`・`ParamKind::MaskStrokes`［M21］・M24 の `ParamKind::LiquifyStrokes`）の名前。ちょうど 1 つのときだけ返し、ない・2 つ以上なら None（差分の API を使わない）。`Registry::append_field(op, v)` は、`resolve` が使う実装（そのバージョンか、すぐ上の実装のあるバージョン）の記述から引く。
  - `params_digest(schema, 正規の引数)`：追記だけの配列があれば、その配列を要素ごとの連鎖（`append_chain`：blake3("kura-param-append-v1" ‖ 前 ‖ 要素の正規の JSON)）にし、残りの項目の正規の JSON と要素の数と合わせる。なければ正規の JSON そのまま（どちらもドメイン "kura-params-v1"）。追記分だけ求め直せる（`params_digest_with_chain`）。既定値を書いたかどうかのような書き方の違いは別の指紋になる（キャッシュが外れるだけで、エラーにはならない）。
  - `node_key(op, 文書に書いたバージョン, 引数の指紋, seed, enabled)`（"kura-node-key-v1"）。ノード ID と入力は含めない（ID は末尾への連結でずれ、入力は実行器の指紋が足す）。移行するノードは、移す前（文書に書いたまま）の引数で数える。セッション（`Registry::doc_node_key`）と実行器（`compile`）が同じ式・同じ実装の記述で求める（`session_keys_equal_compile_keys`）。
  - どれもメモリの中だけで使い、保存しない。バージョンをまたいで保つ規約もない。

### 7.2 引数の記述

- `OpParams::schema()` が、引数ごとの名前（serde のフィールド名と一致）・種類（整数・小数・真偽・列挙・矩形・点・大きさ・比・長さ（`Length`）・余白（`Margin`）・キャンバスの長さ（`CanvasLength`）・格子（`Grid`）・色・時刻・色の対応表（`PaletteEntries`）・アイテム・ブラシの点の列（`Strokes`）・フレームの区間（`FrameRange`）・EQ のバンドの列（`EqBands`。M17）・圧縮の比（`CompressionRatio`：数か `"inf"`。M18）・レベル（`Levels`：`{inBlack, inWhite, gamma, outBlack, outWhite}`。M19）・カーブの点の列（`Curve`：`[[x, y], …]`。M19）・チャンネルミキサーの行（`MixerRow`：`{r, g, b, constant}`（%）。4 つとも欠かせない。M19））・範囲・刻み・単位（px・%・度・dB・dBTP・LUFS・ms・サンプル・Hz・倍・EV）・既定値・表示の条件を返す。
- 表示の条件（`ParamSpec.visible`・`ParamSpec.hidden`。M12 の段 4、M19 段 4）：`Visible { key, values }` は「同じ操作の列挙の引数 `key` の値が `values` のどれかのときだけ、この引数を出す」（`spec(…).when(key, values)`）。1 段だけ（条件の引数は条件を持たない）で、値の検証・既定値には効かない（出さない引数も文書に書いたまま読み、既定値を持つ）。`hidden: bool`（既定 `false`、`spec(…).hidden()`。M19 段 4）はプレビューレベルなどで内部的に使う引数を汎用画面・詳細アコーディオン・スタック要約に出さないフラグで、`visible` を持たず他引数の条件先にもされない。値の検証・既定値・文書保存には効かず、画面（`OpsPanel`）は非表示引数への検証エラーも消さずノードの警告として出す。今の条件は `image.convert` の `colors`・`dither`（`format` が `indexed8` のとき）と `matte`（アルファを外す `gray8`・`rgb8`・`gray16`・`rgb16` のとき）、`audio.compress` の `lookaheadMs`（`style` が `clean`・`opto` のとき）、`adjust.hsl` の `hue`・`saturation`（`mode` が `adjust` のとき）と `colorHue`・`colorSaturation`（`colorize` のとき）、`adjust.channel_mixer` の `red`・`green`・`blue`（`mode` が `color` のとき）と `gray`（`monochrome` のとき）、非表示は `image.rotate` の `size`。条件の引数が同じ記述の列挙で非表示でないこと・非表示引数が条件を持たないことを `tests/conformance.rs` の `visibility_conditions_name_enum_params` が確認する。記述は feature `specta` で TS に出し、bindings の定数 `EDIT_OPS`（今のバージョンのカタログ）でフロントが読む。
- 元によるか（`ParamSpec.origin`。M14 段 1）：`free`（元によらない）・`ratio`（比で書ける。`Length`・`Margin`・`CanvasLength`）・`source`（元の座標・長さで書いた値。矩形・大きさ（`Size`。M19 段 4）・点・区間・サンプルの数・描いたもの・パレットの番号・格子。ただし `meta.anchor_pivot` の `offset` は 9 点の基準からのずれなので `free`）。結び付けられる出どころは `binds`（`grid`・`pivot`・`loop`・`frameMs`・`time`。出どころと引数の種類の組は、格子 → `Grid`、ピボット → `Point`、ループ → `FrameRange`、コマの時間 → 単位 ms の `Int`、秒 → 単位 samples の `Int` か `FrameRange` の片方）。レシピを作る画面がフラグと選び肢を出すためのもので、結果に効かないので直しても操作のバージョンは上げない。付け忘れは `tests/param_origin.rs` が監視する（E53）。
- 範囲の外かどうかは schema から自動で調べる。`check` には意味の検証（矩形が入力の中にあるか）だけを書く。
- エディタの汎用の引数パネルは schema から組む。切り抜きの枠・波形のハンドル・ペンなど専用の UI が要るものだけ、操作の ID ごとに部品を差し替える。文言は `src/i18n/ja.ts` に置き、schema の名前をキーにする。

### 7.3 登録

```rust
// crates/kura-engine/src/ops/mod.rs — 操作を足すときは、ここに 1 行足すだけ
register_ops! {
    current: [ image::Crop, image::Flip, audio::Gain, … ],
    legacy:  [ /* 結果を変えた旧バージョン。新しく作れないが、作り直しには使う（§8.4） */ ],
    retired: [ /* なくした操作の最後のバージョン。カタログに出さず新しく作れないが、作り直しには使う */ ],
}
```

- マクロが作るもの：`(id, v)` から実装を引く表（legacy・retired を含む）、今のバージョンの引数のタグ付き和（specta で TS の判別共用体になる）、UI 用のカタログ（current だけ）。
- 新しい操作は `ops/<分類>/<名前>.rs` を 1 つ作り（テストと `examples()` を含む）、表に 1 行足す。適合テスト（E9 ほか）は自動で該当する。ゴールデンは行を足す。

### 7.4 操作の一覧（M10 で作るもの。M14 段 1 で相対の指定の操作を足した）

| 分類 | 操作 |
|---|---|
| 画像の幾何 | `image.blank`（0 入力の空白画像生成。M20 段 1。§20.1）・`image.crop`・`image.canvas`・`image.pad`・`image.fit_canvas`・`image.trim_alpha`・`image.flip`・`image.rotate90`・`image.rotate`（任意の角度の回転。M19 段 4。§19.5）・`image.resize`（最近傍・box・bilinear・Lanczos3）・`image.transform`（自由変形：ホモグラフィ。M24 段 1。§24.1）・`image.perspective`（遠近の補正。M24 段 1。§24.2）・`image.warp`（制御格子ワープ。M24 段 2。§24.3）・`image.liquify`（ゆがみ：追記だけのストロークログと差分適用。M24 段 3。§24.4） |
| 画像の変換 | `image.convert`（画素の形式・減色・ディザ）・`color.convert`（標準 4 色空間への明示的 ICC 変換。M20 段 6。§20.6）・`palette.replace` |
| 画像の調整 | `adjust.exposure`・`adjust.tone`・`adjust.levels`・`adjust.curves`・`adjust.invert`・`adjust.posterize`・`adjust.threshold`（M19 段 1）・`adjust.white_balance`・`adjust.hsl`・`adjust.vibrance`・`adjust.color_balance`・`adjust.channel_mixer`（M19 段 2）・`adjust.auto_levels`・`adjust.auto_white_balance`（M19 段 5。§19）・`adjust.local_tone`・`adjust.dehaze`（M33a。§27） |
| 画像の効果 | `filter.gaussian_blur`・`filter.unsharp_mask`・`filter.vignette`・`filter.noise`（M19 段 3。§19） |
| レイヤー合成・効果 | `layer.blend`（v1 通常モード・任意マスクは M20 段 1［§20.1］。v2 全 20 合成モード・`composite: over / atop / mix` は M22 段 1［§22.1］）・`layer.effects`（境界線・ドロップシャドウ・外側光彩・内側光彩。M25 段 3 の計画［§25.4］） |
| 文字と図形 | `text.render`（固定素材フォントからの直接組版・描画。M25 段 1 の計画［§25.2］）・`shape.render`（図形 7 種・3 次ベジェパス・塗り・線。M25 段 2 の計画［§25.3］） |
| マスク | `mask.shape`・`mask.paint`・`mask.combine`・`mask.refine`・`mask.wand`・`mask.color_range`・`mask.fill`・`mask.erase`（M21 段 1〜2。§21） |
| スプライト | `sprite.split_grid`・`sprite.pack_grid` |
| 描画 | `paint.actions`（v1 ペン・消しゴム・塗りつぶしは §10。v2 柔らかいブラシ・柔らかい消しゴム・グラデーション・下の画素を読む修正 6 種は M23 の計画［§23］） |
| メタデータ | `meta.set_grid`・`meta.set_pivot`・`meta.anchor_pivot`・`audio.set_loop` |
| 音声 | `audio.trim`・`audio.fade`・`audio.gain`・`audio.normalize`・`audio.resample`・`audio.mono`・`audio.eq`（M17 段 2。§18.5） |

- 段 5 で、画像の幾何・変換・スプライト（`layers.flatten` を除く）・描画・`meta.set_grid`・`meta.set_pivot` を入れた。各操作の規約はソースの冒頭（`crates/kura-engine/src/ops/<分類>/<名前>.rs`）に書く。
  - `image.canvas`：`rect` は新しいキャンバスを入力の座標で表す。`fill` が null（透明）なら、アルファのない形式はアルファ付きになる（広げる部分がなくても。形は引数と入力の形式だけで決まる）。Indexed8 はパレットの透明な色・同じ色を使い、なければ後ろに足す（256 色でいっぱいなら `Unsupported`）。`sprite.pack_grid` の `fill` も同じ。
  - `image.trim_alpha`：`threshold` 以下のアルファを透明とみなす。全部が透明なら左上の 1×1（ADR-147）。フレームの列は `union`（合併でキャンバスごと切る）か `perFrame`（キャンバスを保ち、各フレームを切って位置を持たせる）。`union` で合併と重ならないフレーム（全部が透明とみなす画素）は、そのフレームの左上の 1 画素を新しいキャンバスの左上に置く（パレットを変えない）。内容で大きさが決まるので持ち上げない。
  - `image.resize`：幅・高さは画素・比・自動（縦横比を保つ）。大きさが決まらない入力の自動の軸は、もう一方の軸から求めた上限（`max_dim` で切る）を推論にする。
  - `image.convert`：フレームの列は 1 つのパレットにそろえるので、持ち上げずに全フレームを扱う。
  - `sprite.split_grid`：格子は引数で渡す（推論で数が分かるように。エディタはメタデータの格子を初期値にする）。`skipEmpty` で透明なセルを除く。メタデータは最初のセルの座標に写像し、格子は消す。`sprite.pack_grid`：キャンバスをセルにして並べ、格子を書く。分割してから同じ格子で結合すると元に戻る（E14）。
- `layers.flatten` は作らない（ADR-249 (2)）。レイヤーを読むデコーダ（M22。§22.4）は、読んだレイヤーを文書のメインチェーンとブランチに展開するので、平坦化はその文書を描くことになる（既定の `DecodeOptions` では今の aseprite・PSD のデコーダと同じく合成済みの画像を出す）。M19 以降に足す操作（調整・効果・合成・マスクなど）は docs/roadmap.md の M19〜M26 の段で、この表に足す。M19 の調整・効果・回転の仕様は §19、M20 の `image.blank`・`layer.blend`・`color.convert` の仕様は §20、M21 の `mask.*` 操作群の仕様は §21、M22 の `layer.blend` v2・レイヤー文書構造・PSD/aseprite レイヤー読み・`psd-kura-enc/1` の仕様は §22、M23 の `paint.actions` v2（柔らかいブラシ・柔らかい消しゴム・グラデーション・下の画素を読む修正 6 種・ストリーミング描画・背景／画像レイヤー非破壊描画）の仕様は §23、M24 の変形 4 操作（自由変形・遠近の補正・ワープ・ゆがみ・選択範囲変形・`SpaceMap::Reset` 通知）の計画は §24、M25 の文字・図形・レイヤー効果（`Value::Font`・`text.render`・`shape.render`・`layer.effects`）の計画は §25。
- 段 6 で、`audio.trim`・`audio.fade`・`audio.mono`・`audio.set_loop`・`audio.normalize`・`audio.resample` を入れ、`audio.gain` をカーネルに書き直した（値は同じ。ゴールデンは変わらない）。規約はソースの冒頭に書く。
  - `audio.trim`：`[start, end)`（フレーム。end が null なら終わりまで）。サンプルはそのままコピーする（整数だけ）。ループ点・マーカーは `TimeMap::Segments`。空・長さを超える区間は拒否する。
  - `audio.fade`：`fadeIn`・`fadeOut`（フレーム）と `curve`（`linear`・`equalPower` = sin(πt/2)）。フレーム i の倍率は、イン c(i/a)・アウト c((N−1−i)/b) の積。長さ 0 は何も変えない（E17）。長さを超えるものは拒否する。
  - `audio.gain`：`(f64(x) · 10^(dB/20)) as f32`。0 dB は何も変えない。
  - `audio.mono`：チャンネルの順に f64 で足してチャンネルの数で割る。1 チャンネルはそのまま。
  - `audio.set_loop`：`loop`（`{start, end}`、end は含まない、0 ≤ start < end ≤ 長さ）か null（消す）。メタデータを書く操作。
  - `audio.normalize`：`target`（−69〜0 LUFS、既定 −23。ゲートは厳密な「>」なので −70 ちょうどには届かない）と `peakLimit`（−30〜0 dBTP、任意）。利得は、利得をかけたあとの積分ラウドネスがちょうど目標になる値で、`audio.gain` と同じ式で適用する（同じ dB のゲインとビット単位で同じ）。利得をかけると絶対ゲートをまたぐブロックが入れ替わるので、1 回の計測の差（目標 − 積分ラウドネス）では届かないことがある（静かな区間がゲートを越える入力で 1.6〜3.3 LU ずれた）。そこで計測したブロックのパワーを大きい順に並べ、上から m 個が絶対ゲートを通る利得の区間ごとに、相対ゲートは利得によらないので積分ラウドネスが「利得 + 定数」の直線になることを使い、区間の中に入る解を厳密に求める（`Measured::gain_to`。O(n log n)。|利得| が最小の解）。ブロックが 1 つでもあれば、−70 LKFS より静かな入力も含めて −69〜0 のどの目標にも届く（ChaCha8 で作った多区間の入力と、反復では届かなかった 81 段の階段の形で確認する）。トゥルーピークが上限を超えるなら上限にちょうど届くまで下げて `GainLimited` の警告、計測できない（ブロックのパワーがすべて 0（無音）・4 区間（⌊(fs + 5)/10⌋ サンプルの 4 倍。約 400 ms）に満たない・3,363 Hz 以下・NaN や ∞ のサンプル）ときは何も変えずに `LoudnessUnmeasurable` の警告。
  - `audio.resample`：`rate`（1,000〜768,000 Hz）。多相 FIR（§8.3）。出力の長さは round_half_even(frames · to / from) で、ループ点・マーカーは `TimeMap::Rate`。同じレートなら何もしない。係数の表が `min(max_value_bytes, 256 MiB)` を超える組み合わせと、出力が 0 フレームになる入力は拒否する。
- M14 段 1 で、相対の指定の操作を入れた（規約はソースの冒頭）。どれも画素を動かすだけ・整数だけで、ある入力の形について、計算した矩形の `image.canvas`・計算した点の `meta.set_pivot` と値・メタデータ・警告が同じになる（E51。実装も canvas・set_pivot の部品を使う）。引数が入力の形だけで推論のときに決まるので、文書の引数がそのまま意図（「上下左右に 2px」「64×64 の中央」「下中央」）になり、一括でアイテムごとに大きさが違っても同じ意味で該当する。既存の操作のバージョンは上げていない。
  - `image.pad`：上下左右の余白（`{"px": n}`、負で削る。±2^31・`{"scale": 比}`、その軸の入力の長さに対する比を偶数への丸め。分子 0〜2^16・分母 1〜2^16）。出力は幅 `w + left + right`・高さ `h + top + bottom`（1 以上・`max_dim` 以下）で、新しいキャンバスは入力の座標の `(−left, −top)` から。`fill` の意味は canvas と同じ。持ち上げはキャンバスいっぱいのフレームの列だけ。大きさの決まらない入力は、上限の長さで求めた大きさを上限（`max_dim` で切る）にして推論し、実際の大きさで 0 以下・上限を超えるなら実行で拒否する。ドット絵の倍率にそろえる指定は持たない。
  - `image.fit_canvas`：出力の大きさ（各軸 `px`・`scale`（1 より小さくしない）・`keep`・`multipleOf`（切り上げ。n は 1〜2^16）・`pow2`・`longest`（入力の長い辺））と 9 点の基準（`anchor`）。内容の位置は ⌊(外 − 中)·a/2⌋（a は左・上 0、中央 1、右・下 2。割り切れない中央は内容が左・上へ 0.5px 寄り、広げる余りの 1px は右・下に付き、狭める余りの 1px は左・上から削る）。画像より小さくなる大きさは `allowCrop` がなければ拒否する（大きさが決まっていれば推論で、決まらなければ実行で。一括で通知なしに切らない）。`keep`・`multipleOf`・`pow2`・`longest` は縮まない。大きさの決まらない入力は、`px` の軸は決まった長さ、ほかは上限の長さで求めた上限（どれも長さについて単調）を推論にする。
  - `meta.anchor_pivot`：ピボットを 9 点の基準（⌊w·a/2⌋・⌊h·a/2⌋。フレームの列はキャンバス。トリムしたフレームも受ける）と整数のずれ（`offset`）で決める。画像の外なら引数 `offset` のエラーで、通知なしに詰めない（大きさの決まらない入力は実行で確認する）。
  - 3 つとも、範囲の描画（`REGION`）とプレビューのレベル（pad・fit_canvas は `Scaled`、anchor_pivot は `Skip`）を canvas・set_pivot と同じ考え方で持つ。pad のレベルの引数は、等倍の矩形を canvas と同じくレベルに縮めてレベルの入力との差を各辺の px にしたもの、fit_canvas のレベルの引数は等倍の出力の ⌈n/2^k⌉ の px（`allowCrop` を入れる）。エディタの「操作を追加」には M14 段 7 から出す（余白は「px｜%」と数（px は負で削る）、キャンバスの長さは「元のまま｜px｜%｜倍数に切り上げ｜2 の冪に切り上げ｜長い辺に合わせる」と数、9 点は 3×3 のボタン。`opsCatalog.ts` の `controlFor`）。

## 8. 決定性とバージョン

### 8.1 保証の段

| 段 | 保証すること | 条件 |
|---|---|---|
| R1（値） | 同じ文書・同じ元なら、エンコード前の値のダイジェストが永久に一致する | aarch64-apple-darwin で、固定のコーデックだけを通る |
| R2（ファイル） | 出力ファイルのバイト列も一致する | R1 に加えて固定のエンコーダ |
| 整数だけの操作 | すべてのターゲット（Linux を含む）で一致する | CI の ubuntu で確認する（ADR-142・ADR-209） |
| 浮動小数の操作 | ゴールデンをターゲットごとに持つ | — |
| 環境依存 | 一致を保証しない（同じ macOS でも HE-AAC は実行ごとに値が揺れた）。コーデックの識別子と環境のバージョン（`DecodeStamp.env`・`EncodedStamp.env`）を記録し、読んだ元にアンカーを作り（§9.4）、画面に「環境に依存」と出す | ImageIO・AudioToolbox・ffmpeg を通るとき |

- バージョンの作り直しの照合（§8.6）は値のダイジェスト（R1）で行う。可逆形式（PNG・WAV・FLAC・GIF）は、内容が同じならバイト列の違いで作り直しを失敗にしない。
- バイト列（R2）はコーデックのゴールデン（§8.5）で監視する。依存の更新などで固定のエンコーダのバイト列が変わったら、エンコーダの規約のバージョンを上げる（同じバージョンのまま通知なしに変えない）。デコーダが読む値（R1）は変えない（§8.4）。

### 8.2 規則（`crates/kura-engine/clippy.toml` で機械的に強制する）

1. 超越関数（`powf`・`exp`・`ln`・`log10`・`sin`・`cos` など）は `kura_engine::math` だけを使う。内容は `libm` クレート（バージョンを `=` で固定）。OS の libm はバージョンや OS で結果が変わるため。`sqrt`・`mul_add`・`round_ties_even`・飽和する `as` の変換は IEEE で一意なので使ってよい。
2. 並列は `determinism::par_blocks`（ブロックの添字の順に集める）だけを使う。rayon のほかの API（`into_par_iter`・`par_iter`・`par_chunks`・`join`・`scope`・`spawn`・`for_each`、`sum`・`reduce`・`fold`・`try_*`・`min_by`・`max_by`・`find_any`・`par_bridge`、`current_num_threads` など）と `std::thread::spawn`・`scope` は使わない（`par_blocks` の中の 1 か所だけ許す）。
   - 並列の分け方（`TILE`・`BAND_ROWS`・`AUDIO_BLOCK`（段 6。M13 段 1 からは音声で使っていない）・音声のチャンク `value::AUDIO_CHUNK`（65,536 フレーム。M13 段 1。どの規約の形式（ダイジェスト・kura-peaks・配信の URL）にも出さない））は速さとメモリのためだけの値で、変えても結果が変わらないように書く。
   - 浮動小数の総和は `determinism::sum_blocks` で取る：先頭から `SUM_BLOCK`（4,096 要素。**凍結**）ずつの区間の部分和を区間の順に足す。区間の切り方は結果に効くので、並列の分け方とは別の定数にしてある。変えるなら使う操作のバージョンを上げる。`sum_ordered` は、ほかの決まった区切りで取った部分和を順に足すときに使う。
   - 浮動小数の `max`・`min` は `math::max`・`min`（IEEE 754-2019 の maximumNumber・minimumNumber。NaN は捨て、-0 < +0）を使う。std の `f64::max`・`min` は ±0 のどちらを返すかが決まっていない。
   - 等しい要素の扱いが std のバージョンで変わりうる `sort_unstable*`・`select_nth_unstable*`・`binary_search*` は使わない（安定な `sort`・`sort_by`、`contains` などを使う）。
   - エンジンはスレッドプールを作らない（段 10）。`par_blocks` は呼ばれたスレッドのプールで回り、プールは呼び出し側が作って、その `install` の中で描く（kura-core の `EngineRuntime`。§12.11）。`tests/rules.rs`（`engine_src_creates_no_pools`）が、src（テストのモジュールを除く）に `ThreadPoolBuilder`・`.install(`・`::install`（UFCS の `rayon::ThreadPool::install(&pool, ..)`・`<ThreadPool>::install`・関数として取り出す `ThreadPool::install`）・`build_global` がないことを走査で確認する（テストはプールを作るので、clippy.toml では禁じない。走査の確認は `pool_scan_sees_code_and_skips_tests`）。
   - 段 10 で clippy.toml に足した禁止：rayon の `ThreadPool` の API（`join`・`scope`・`scope_fifo`・`in_place_scope*`・`spawn`・`spawn_fifo`・`spawn_broadcast`・`broadcast`・`current_num_threads`）、`rayon::scope_fifo`・`in_place_scope*`・`spawn_fifo`・`broadcast`・`spawn_broadcast`・`join_context`・`max_num_threads`、`par_sort*`（unstable を含む）・`par_chunks_exact*`・`par_rchunks*`・`par_windows`・`par_split*`・`par_chunk_by*`・`par_extend`、`std::thread::Builder::spawn`・`spawn_scoped`。
   - 段 10 の検証で足した禁止（`into_par_iter`・`par_iter` を通さずに並列のイテレータを作る API。`collect`・`map` などの終端は禁じていないので、作る API で止める）：`rayon::iter` の `split`・`repeat`・`repeat_n`・`repeatn`・`once`・`empty`・`walk_tree`・`walk_tree_prefix`・`walk_tree_postfix`、`ParallelDrainRange::par_drain`・`ParallelDrainFull::par_drain`、`rayon::str::ParallelString` の `par_chars`・`par_char_indices`・`par_bytes`・`par_encode_utf16`・`par_split`・`par_split_inclusive`・`par_split_terminator`・`par_lines`・`par_split_whitespace`・`par_split_ascii_whitespace`・`par_matches`・`par_match_indices`、`ParallelSlice::par_split_inclusive`・`par_array_windows`、`ParallelSliceMut::par_split_inclusive_mut`（26 個）。
   - 決定性の規約は値（ダイジェスト）だけ。複数のブロックがエラーを返したとき、`par_blocks` がどれを返すかはスケジュールで決まる（中止と上限が同時に起きたときに `Canceled` か `Limit` か、などは保証しない）。描けた値はスレッドの数によらない。
3. 乱数は ChaCha8 だけ。シードは `determinism::seed(node.seed, 元のハッシュ, 用途)`（kura-core の `splitmix64`・`fnv1a64` と同じ値）で作り、キーは `key_from_seed`（splitmix64 で 32 バイトに広げる。rand_core の `seed_from_u64`・`from_rng` は禁止）。乱数のストリームは**絶対位置**で決める（`rng_at`：画像は行、音声はチャンネルをストリームにして、列の中の位置へシークする）。タイル・ブロック・フレームの番号をストリームに使わない。アニメのフレームはどれも同じ乱数になる（ディザのちらつきを防ぐ）。シードがノード ID・画面の操作の順・一括の並びに依存しないので、エディタと一括で同じになる（E4・E5）。
4. 出力に効く場所で `HashMap`・`HashSet`・`RandomState`・`DefaultHasher` を使わない（`BTreeMap` か並べた `Vec`）。
5. 描画の中で時刻・環境変数・引数（`env::var*`・`vars*`・`args*`）を読まない。`#![forbid(unsafe_code)]`。メモリの予算（§12.10）の一括の待ちは、中止を 2 ms ごとに見回るのに `Condvar::wait_timeout` を使う。待つのは描く前（プールの外）で、時刻を読まず、値にも効かないので、この規則に反しない。ベンチの時計は呼び出し側が渡す（`testing::bench::measure`）。
6. 結果に効く依存は Cargo.toml で `=` でバージョンを固定する（libm・blake3・rand_chacha、コーデックの png（M16 段 6 から書き出しだけ）・zune-jpeg・jpeg-encoder・gif・image-webp・resvg（miniz_oxide は段 6 で dev 依存へ）、nanomp3。段 6〜M16 段 9 は symphonia の部品のクレート（と、修正したコピー。§9.7・§9.8）も固定していたが、FLAC・Vorbis・ALAC・AAC の読み取りを M16 段 1〜4 で自作にし、段 10 で外した（ADR-216・ADR-227））。段 7 の Ogg Vorbis の表はワークスペースの `vorbis-tables`（生成物を SHA-256 で凍結）。上げるのは、ゴールデンが通るときだけ。SIMD の経路がターゲットで値を変えうる依存は、SIMD の feature を外す（zune-jpeg の neon・x86、jpeg-encoder の simd、nanomp3 の wide）。ほかの依存（dev 依存を含む）がついでに有効にしていないかを `scripts/check-engine-features.sh` が確認し、CI でも回す。serde_json は固定しない（正規の JSON は自前で書き、読み込みは `float_roundtrip` で正しく丸めるので、結果はバージョンによらない）。

### 8.3 数値計算は自前で書く

ラウドネス（ITU-R BS.1770-4 とトゥルーピーク）・サンプルレート変換（窓付き sinc の多相フィルタ）・リサイズの重み・ディザ・減色は、`math` を通して自分で書く（ADR-138）。第三者のクレート（ebur128・rubato・fast_image_resize など）は OS の libm を呼ぶことがあるので、dev 依存の照合相手とベンチの比較にだけ使う。

段 6 で凍結した式（詳しくはソースの冒頭。ADR-148）：

- **ラウドネス**（`analysis::loudness`）：K 特性は 2 次の直接形 I を 2 段、状態は f64。係数は libebur128 の式（`math::tan` で事前に歪めた双一次変換）で、2 段目の分子に `d(48 kHz) / d(fs)` を掛けて、どのレートでも BS.1770 の 48 kHz の表と同じ周波数特性にする（libebur128 は掛けないので 192 kHz で 0.03 dB ほど違う）。ゲーティングは S = ⌊(fs + 5)/10⌋ サンプルずつの二乗和の区間から 400 ms のブロックを `((q0 + q1) + q2) + q3` の順に作り、−70 LKFS と −10 LU のゲートをエネルギーで厳密な「>」で比べる。チャンネルの重みはチャンネルの数で決める（L・R・C は 1、4・5・6 チャンネルのサラウンド（Ls・Rs）と 8 チャンネルの側方は 1.41、8 チャンネルの後方は 1、LFE は計測しない）。サンプルに NaN・∞ があれば、どの値も NaN（計測できない）。トゥルーピークは Annex 2 の 48 タップ（12 タップ × 4 相）で、どのレートでも 4 倍にして、サンプルピークとの大きいほう。EBU Tech 3341 の試験信号 1〜6（と 44.1 kHz）で ±0.1 LU、トゥルーピークの 15〜19 で +0.2／−0.4 dB に入ることを確認する（E19）。
- **サンプルレート変換**（`audio::resample`）：g = gcd(from, to)、L = to/g・M = from/g の多相 FIR。タップは K = 256 · from / min(from, to)（偶数に切り上げ）、遮断 0.963 × 低いほうのナイキスト、Kaiser 窓 β = 14.8（I0 は級数）。係数は相ごとに和で割って直流をちょうど通す。積和は f64 で k の順、最後に 1 回だけ f32 に丸める。位置は u128 で正確に。入力の範囲の外は 0。阻止域は −142 dB 以下、−0.1 dB の点は 0.942 × ナイキスト。係数の表はダイジェストで凍結している（`table_is_frozen`）。

### 8.4 版の方針

規約の単位は `(操作 ID, バージョン)`。同じバージョン・同じ引数・同じ入力なら、永久に同じ出力を返す。

| 変えたいもの | やること | 古い文書を作り直すと |
|---|---|---|
| 速くする（結果は同じ） | そのまま変える。ゴールデンと、遅い参照実装との差分テストが通ること | 同じ |
| 結果を変える（不具合の修正・改良） | 操作のバージョンを上げ、旧バージョンの実装を `legacy` に残す。旧バージョンは新しく作れないが作り直しには使う。エディタは「古いバージョンの操作です。更新すると結果が変わります」と出し、利用者が選んだときだけ書き換える | 旧バージョンの実装で同じ |
| 引数の形だけ変える | バージョンを上げて `migrate` を書く。旧バージョンのゴールデン（例の引数・入力も凍結してある）を移行して描くと旧バージョンの値になるなら、旧バージョンの実装は消してよい（ゴールデンのテストが自動で確認する） | 同じ |
| 全体の規則（メタデータの写像方法・丸め・量子化など、どの操作にも効く規約） | `doc::RULES` を上げ、古い規則の実装も残す。描画（`render`）は文書の `rules` で写像方法を選ぶ。新しい文書は今の規則で作る。操作のゴールデンには今の規則の行を足し、古い規則の行も照合し続ける | 古い規則で同じ |
| 文書の型の項目 | 文書の `schema` を上げ、`SCHEMA_STEPS` に移行を 1 つ足す（形だけを移す。`rules` は変えない）。文書の型は知らない項目を受け付けないので、項目を足したら必ず上げる | 同じ |
| 固定のエンコーダのバイト列（依存の更新を含む） | エンコーダの規約のバージョンを上げる（`png-kura-enc/1` → `/2`）。旧バージョンは残さなくてよい（照合は値で行う。§8.1）。外した旧バージョンの識別子は `codec::RETIRED_ENCODERS` に足す（記録がそのライターのバージョンは、GC が値だけで照合して手放し、バージョンに戻すは今のライターで書き直す。§14。ADR-224） | 値は同じ |
| Platform・External のデコーダの変換の規約 | 変換の規約を変えたら識別子のバージョンを上げる（`imageio-dec/1` → `/2`、ffmpeg は引数のゴールデンが検証する）。旧バージョンは残さない（作り直しはアンカーから読む。§9.4） | アンカーで同じ |
| 固定のデコーダが読む値 | 変えない。どうしても変えるなら、デコーダの規約のバージョンを上げ、旧バージョンを `CodecSet::add_legacy_decoder` で残す。作り直しは記録した識別子のデコーダで読む（`decode_with`） | 旧バージョンのデコーダで同じ |
| 固定のデコーダを外す（依存をなくす） | 旧バージョンのリーダーに `Decoder::retiring` のフラグを付け、kura-core の移し替えのジョブ（`edit::retire`。§9.4）で、そのリーダーで読んだバージョンの入力にアンカーを作ってから外す。外した識別子は `codec::RETIRED_DECODERS` に足す（同じ識別子のデコーダはもう足せない。デコーダのゴールデンのそのファイルは照合しない。M16 段 10 の symphonia の Vorbis・AAC。ADR-227） | アンカーで同じ（アンカーがなければ `DecoderGone`） |
| 操作をなくす | なくさない。最後のバージョンを `retired` に移す（カタログに出さず新しく作れないが、作り直しには使う） | 作り直せる |
| 解析の結果を変える | 解析のバージョンを上げる。操作が申告する解析は旧バージョンを `legacy` に残し、申告する操作のバージョンも上げる（申告は操作のバージョンごとに固定する。今のバージョンの操作は解析の今のバージョンを申告していなければならず、`Engine::new` が確認する）。表示だけの解析は旧バージョンの実装を消して `dropped` に載せてよい（§11.1） | 操作が使う解析は旧バージョンで同じ |

- エンジンのバージョン（semver）は記録するだけで、作り直しに使う実装の選択には使わない。選ぶのは `schema`・`rules`・`(op, v)`・コーデックの識別子（`"png-rs-dec/1"` のように読み書きを分け、規約のバージョンを含む）だけ。
- 文書のスキーマの移行は、表（`doc::SCHEMA_STEPS`）の関数で 1 段ずつ行う（スキーマ n → n+1。上げたら 1 つ足し、消さない）。スキーマ 1 → 2 は `rules: 1` を足す。
- 引数は、バージョンの解決（`Registry::resolve`）の前に正規の JSON に往復させる。`migrate` には正規の形の引数が渡り、戻り値も正規の形に変換する（メモリ上の `5.0` と読み直した `5` で、移行の結果が分かれない）。
- 実装のない古いバージョンは、すぐ上の実装のあるバージョン（旧バージョン・退役したバージョンのこともある）の `migrate` で移し、そのバージョンの実装で描く。v1（消した）→ v2（旧バージョン）→ v3（今）のように、旧バージョンを経由するチェーンも表せる。「新しすぎるバージョン」は、実装のあるバージョン（旧バージョン・退役したバージョンを含む）の最大より上のバージョン。
- 未知の操作・新しすぎるバージョン・移せないバージョン・新しすぎるスキーマ・未知の規則のバージョン・未知の項目は、読み込み（`Engine::load`）でエラーにする（E8）。
- 旧バージョンを見分ける API（M14 段 1）：`Registry::status(op, v)` が `Current`・`Migrated { current }`（実装のない古いバージョンを今のバージョンへ移す。結果は同じ）・`Legacy { uses, current }`（結果を変えた旧バージョンの実装、またはそこへ移す古いバージョンで描く）・`Retired { uses }`（なくした操作）を返す。使う実装は `resolve` と同じで、未対応の操作・新しすぎるバージョンはエラー（移せないバージョンは引数を見ないと分からないので `resolve` が拒否する）。レシピの読み込み・事前チェックがこれでフラグを出す。旧バージョンを含むレシピは、保存した文書と同じく旧バージョンの実装で適用し続ける（更新は利用者が見本で開いて選んだときだけ。E48・E52）。同じ ID の旧バージョンは今のバージョンより小さい（登録で確認する。これで「今のバージョンより上なら新しすぎる」が成り立つ）。
- 実装を消した古いバージョンのノードを触ったとき（M18 段 4。初めての例は `audio.eq` v1 → v2）：状態が `Migrated` のノードに引数の編集操作（`SetParams`・`SetParam`・`AppendItems`）を確定するときは、ノードのバージョンを今のバージョンにし、移した正規の引数に編集操作を適用する（結果は同じ）。古いバージョンを指した `AddNode` も今のバージョンで足す。旧バージョン（`Legacy`）・退役したバージョン・引数でない編集操作（オン・オフなど）はバージョンを変えない（旧バージョンは結果が変わるので、利用者が選んだときだけ）。古い Kura で開いたときに、新しい引数を持つ古いバージョンのノードを「新しすぎるバージョン」と言えるように。画面は、操作のカタログ（`OpDescriptor.migrated`。`Migrated` のバージョンの並び）を見て、そのバージョンのノードの欄を今のバージョンの記述で出す（「古いバージョンで作られています」とは出さない。レシピの行の要約も同じ。結び付けは今のバージョンだけ）。

### 8.5 ゴールデン

- `crates/kura-engine/goldens/<操作>/v<バージョン>.jsonl` に、1 行に 1 つ、正規の JSON で `{"digest","inputs","name","params","rules","target"}` を並べる（`rules` は描いたときの全体の規則のバージョン。1 のときは書かない）。ファイル名は `v<バージョン>.jsonl` ちょうど（`v01` などの別名は失敗）。例の引数と入力の作り方（`testgen`。市松模様、乱数の画素、スプライトシート、乱数の音声など）も凍結するので、実装を消して移行したバージョン（E7）や旧バージョン（E6）も、今の登録表で解決して描き、凍結した値と照合する。バイナリのフィクスチャは原則として置かない（例外は下の「フィクスチャ」）。
- `target` は、整数だけの操作（`Numeric::Exact`）は `*`（すべてのターゲットで同じ値）、浮動小数を使う操作は `aarch64-macos` など。数値の性質は例の引数ごとに `numeric_for` で決まる（`image.resize` の最近傍の例は `*`、平滑なフィルタの例はターゲットごと）。浮動小数の操作の行は主なターゲット（aarch64-macos）にだけ必須で、ほかのターゲットでは、あれば照合する。数値の申告と行のターゲットが食い違えば失敗にする（申告を変えて照合を逃れられないように）。
- **ゴールデンは追記だけ**。既存の値を書き換えたら、その変更は通さない（マイグレーションと同じ扱い。CLAUDE.md の「やってはいけないこと」）。`scripts/check-goldens-append-only.sh` が基準のコミットからの差分で消えた・変わった行を見つけ、CI でも回す。
- 足りない行は `KURA_BLESS=1 cargo test -p kura-engine-tests --test golden` で追記できる（既存の行は変えない。すべての操作を照合し終えてから、どこにも食い違いがないときだけ追記する）。例を消す・変える、同じ例・ターゲット・規則の行が 2 つある、今の登録表で描けないバージョンのファイルがある、のどれも失敗にする（例は変えずに、新しい名前の例を足す）。
- 追記だけの検査（`scripts/check-goldens-append-only.sh`）は、改名（`git mv`）も古いパスの削除として見て、ファイルを消した・改名したら失敗にする。
- bless は今の出力をそのまま凍結するだけなので、凍結する前に、画素やサンプルを直接確認するテストで正しさを確認しておく。
- **作り直しの見本集**（§8.6 の 1）：`goldens-replay/replay.jsonl` に、複数のノードの文書（保存した JSON）・入力の作り方・値のダイジェストを凍結し、`Engine::load` で読み直して描いて照合する（`tests/replay.rs`）。凍結した `doc` が正本で、凍結したときのスキーマのまま読む（スキーマ 1 の見本はスキーマの移行を通る）。見本の定義（`examples()`）は、凍結した文書を今のスキーマへ移したものと一致すること、まだ凍結していない見本を足すことだけに使う。スキーマを上げたら、今のスキーマの見本を新しい名前で足す。`goldens-replay/` には `replay.jsonl` のほかのファイルを置けない。
- **コーデックのゴールデン**（`tests/codec_golden.rs`）：`goldens-codecs/<コーデックの ID（/ は @）>.jsonl`。ID は読み取り（`-dec`）と書き出し（`-enc`）で別にする（片方のバージョンの更新で、もう片方の照合が外れないように）。
  - エンコーダ（R2）`png-kura-enc@1.jsonl`（M16 段 7 から。前の `png-rs-enc@1.jsonl` は今ないエンコーダのファイルなので照合しない）：書いたバイト列のダイジェスト（`file`）と、それを読み直したデコーダの ID（`decoder`）・値のダイジェスト（`value`）。読み直しは、記録したデコーダ（旧バージョンを含む）で照合する。バイト列が変わったら、エンコーダの規約のバージョンを上げる。今ないエンコーダのファイルは照合しない（バージョンを上げた旧バージョン）。依存のクレート（gif の weezl・jpeg-encoder など）を上げてバイト列が変わったときも、ここで気づく。読み直しのデコーダが値の再現を保証しない行は `value` を持たず、書いたバイト列と、読み直した形（長さ・レート・チャンネル）だけを照合する。段 7・8 の `ogg-vorbis-kura-enc@1.jsonl` の 35 行は、そのころ再現できなかった symphonia の Vorbis（`/2`）で読み直す行で、段 9 からは後のバージョン（`/3`）で形だけを照合し（`SUPERSEDED`）、`/3` で読み直した値は新しい名前の行（`<名前>-dec3`）が凍結する（ファイルは 70 行）。再現できるデコーダなのに `value` がない行、再現できないデコーダなのに `value` がある行は失敗にする。自作の Ogg Vorbis のバイト列は浮動小数の計算で決まるが、照合で aarch64 と x86_64 の一致を確認したので、ほかのターゲットでも同じ行を照合する。CI は照合用の C なしで回るので、`ogg-vorbis-kura-enc@1.jsonl` は kura の範囲で選ばれる 16 のテンプレート（8 つのレートの族 × stereo・uncoupled。X は 96・192 kHz）と 9 レートそれぞれの stereo・uncoupled・1〜8 チャンネル・q −1 と 10・26 kHz 以上の衝撃（`bursts`。aoTuV の M3）・大きくなっていくトーン（`swell`。M9）を短い長さでカバーし（段 8 までに 35 行。44.1 kHz・品質 0 の衝撃の 2 行は aoTuV の M2 にも届く。段 9 で `-dec3` の 35 行が加わった）、`ogg_templates_are_covered` が網羅の抜けを失敗にする（心理モデルの係数・M2・M3・M9 の定数を 1 つ変えると、2〜8 行が落ちることを確認した。M2 の前の判定（`postnoise_detection` の閾値）の変更には、照合のテストを含めてまだどのテストも気づかない）。
  - デコーダ（R1 のうちデコーダだけの経路）`png-rs-dec@1.jsonl`：下の層で組んだファイル（`testfiles::FileGen`：1/2/4 ビット・tRNS・インターレース・64 ビットの浮動小数・拡張形式・他のツールのメタデータ・大きさの分からない data など）を読んだ値のダイジェスト。凍結した行は、その ID のデコーダ（今のバージョンか旧バージョン）で読んで照合し、その ID のデコーダがなければ失敗にする。
  - どちらも追記だけの検査の対象。再現を保証しないデコーダ（`reproducible()` が偽。SVG と Platform・External）は、デコーダのゴールデンに入れない（入れようとすると失敗にする）。それらは他のデコーダの読み取りとの照合（`tests/fixtures.rs`）で確認し、編集するときはアンカーを作る（§9.4）。
- **解析のゴールデン**（`goldens-analysis/<ID>/v<バージョン>.jsonl`。§11.5）：例ごとに正規の結果（2 KiB 以下のとき）とダイジェスト。追記だけの検査の対象。
- **共有のテストベクタ**（`crates/kura-engine/tests/vectors/`）：Rust と TS で同じ規則を実装するもの（描画のブラシ・ピクセルパーフェクト・点の列の詰め方・重ねる式）の入出力を、エンジンが JSON で凍結する（`tests/paint_vectors.rs`。足りなければ `KURA_BLESS=1`）。フロントは `src/lib/paint.test.ts` が同じファイルを読んで照合する。フィクスチャと同じく、消す・変えるのを認めない（追記だけの検査が見る）。
- 入力の作り方（`testgen::InputGen`）は凍結する（例の値が変わるため）。足すだけ。段 7・8 で、`bursts`・`swell`（Ogg Vorbis のゴールデン）、`upscale`・`crop`・`spriteSheet`・`swatches`（`count` 色を `clear` 未満の番号だけアルファ 0 で）・`pixels`（画素を 1 つずつ）・`nonFinite`（指定の位置のサンプルを NaN・±∞ に）を足した。NaN を含む入力の値のダイジェストは、§8.6 のとおり NaN のビット列をそろえるので安定する。
- **フィクスチャ**：自前のエンコーダでは作れない形（非可逆の WebP、libjpeg のプログレッシブ、他のツールの PSD など）は、他のツールで作った小さなファイルを `crates/kura-engine/fixtures/` に置く（作り方・ツールのバージョンは fixtures/README.md）。`tests/fixtures.rs` が他の実装の読み取り（sips・dwebp・djpeg・ImageMagick の PNG）と照合し、`FileGen::Fixture` でデコーダのゴールデンにも入れる。フィクスチャは消す・変えるのを認めない（追記だけの検査が見る）。

### 8.6 ダイジェストと作り直しの確認

- 値のダイジェスト（`Value::digest`。凍結する）：BLAKE3 に、ドメイン（長さ u64 ＋文字列）に続けて次を書く。数はすべて固定の幅のリトルエンディアン、可変長のものは長さ（u64）を前に付ける。
  - 画像 `kura-img-v1`：幅 u32 ‖ 高さ u32 ‖ 形式の番号 u8 ‖ パレット（あれば 1 ‖ 色の数 u32 ‖ RGBA の並び、なければ 0）‖ 行を上から詰めた画素 ‖ 正規の JSON のメタデータ（長さ付き）‖ ICC（あれば 1 ‖ 長さ付きのバイト列、なければ 0）‖ 拡張。
  - 拡張は、あるものだけを番号の順に（番号 u8 ‖ 長さ付きのバイト列）書く。ないときは何も書かないので、拡張を足す前の値のダイジェストは変わらない。番号 1 は EXIF。メタデータの JSON の項目を足すときも、空なら書かない（`#[serde(skip_serializing_if)]`）ようにして、前の値のダイジェストを変えない（例：アニメのタグ `tags`）。
  - フレームの列 `kura-frames-v1`：フレームの数 u32 ‖ 繰り返し u32 ‖ キャンバスの幅・高さ u32 ‖ 各フレーム（表示時間 u32 ‖ 位置 x・y i64 ‖ 画像と同じ画素の部分）‖ メタデータ ‖ ICC ‖ 拡張。
  - 音声 `kura-pcm-v1`：レート u32 ‖ チャンネル数 u32 ‖ フレーム数 u64 ‖ 各チャンネルの f32 のビット列（NaN は 0x7fc00000 にそろえる。-0.0 と +0.0 はそろえず、別の値として扱う）‖ 正規の JSON のメタデータ（長さ付き）。
  - 画素の並び・ダイジェストはタイルの分け方によらない。式は `value::tests::digest_formula_is_frozen` で凍結している。
  - M13 段 1：音声のダイジェストは式を変えず、チャンネルの順に各チャンクを番号の順にたどって足す（チャンクの区切りはチャンク 16,384 の倍数なので、確認を呼ぶ位置・数も同じ）。遅延の値のチャンクはソースから読む。流して作る部品 `audio::stream::PcmDigest`（チャンネルの順に区間を受け、順でなければ `Internal`）を `Value::digest` が通る。
  - M13 段 2：時間の順に 1 回で流れるもの（ストリーミングデコード・計画の出力のストリーム・段 3 の保存）からは、blake3 の hazmat で取る（`audio::digest::PcmTreeDigest`。ADR-174）。各サンプルのバイト列の位置（前置き 35 バイト ＋ 4(cF + i)）を決め、1 KiB に揃わない先頭と尻はチャンクの断片に、間は揃った 2 の冪の部分木（1 MiB まで。窓の中で `par_blocks`）の連鎖値にして表に入れ、隣の兄弟とすぐまとめる。終わりにメタデータを足して標準のツリーを `left_subtree_len` でルートから下って組む（明示の積み上げ）。区間をどの順に受けても同じ値で、式（バイト列）は変えない（`PcmDigest` との性質テスト）。持つ量は処理ごとの 256 KiB と表・断片。小さい音声（4CF ≤ 1 MiB）はサンプルを持って `PcmDigest` に通す。hazmat の assert は `catch_unwind` で `Internal` にし、hazmat は `audio/digest.rs` の外で使わない（`tests/rules.rs`）。`Engine::digest_audio_output` は出力を 1 回流してこれで取る。
  - M13 段 3：保存の値のダイジェスト（R1）も流しながら取る：`CodecSet::encode_stream` が生産者を `audio::stream::DigestingProducer` で包み、流れたサンプルを一度だけ（同じ区間を何度流しても初めての部分だけ）`PcmTreeDigest` に足す。全体を 1 度も流さずに書き終えたエンコーダは `Internal`。書いたファイルのダイジェスト（R2。`kura-file-v1`）は `codec::FileDigest`（長さを先に決めて、内容を何回に分けて足しても同じ。`encode_one` もこれを通す）で、保存のジョブが .part を 1 回読んで台帳の生の BLAKE3 と一緒に取る（FLAC は最後にヘッダを修正するので、書きながらは取れない）。
  - 段 10 で足し方を速くした（値は同じ）：行を `DIGEST_BAND_BYTES`（4 MiB）までのバンドに詰めてからまとめて足す（バンドの行の数は max(1, 4 MiB ÷ 行のバイト数)。幅が 1 タイルに収まる画像はタイルをそのまま足す。バンドの領域を取れなければ行ごとに足す）。足すバイト列は同じなので値は変わらない（`banded_digest_equals_row_by_row`：ChaCha8 で選んだ大きさ・形式・バンドの行の数で、以前の足し方と同じ）。M4 Max で、4096² の RGBA8 が 55 → 31 ms、24MP の RGB8 が 61 → 36 ms。
  - プレビューの経路では取らない：`render_cached` は `RenderOptions.digests` が真のとき（保存・一括・照合）だけ取り、取ったものは出力の指紋ごとに保持して取り直さない（§12.3）。縮小のレベルの計画でダイジェストを要求すると `Unsupported`、範囲の描画の値（無効なタイルのある値）は `Value::digest` が `Internal` で拒否する（§12.5・§12.7）。
- バージョンごとに、値のダイジェスト・元のデコードのダイジェスト・使ったコーデックの識別子を記録する。
- 作り直しは 3 重に確認する。
  1. テスト：操作ごとのゴールデン（`goldens/`）、作り直しの見本集（`goldens-replay/`）、コーデックのゴールデン（`goldens-codecs/`）を、手元の /verify（macOS）と CI の ubuntu で流す（ADR-209。CI は push ごとにこの 3 つと解析・3D のゴールデンだけを回す）。
  2. 保存のあと：置き換えたファイルを消す直前に、そのバージョンを文書から作り直して照合する。一致しなければ、そのバージョンのファイルを残す（ADR-135）。
  3. `kura-devtools edit audit --library <path>`：実際のライブラリのすべてのバージョンを作り直して照合する。

## 9. コーデックと形式

### 9.1 trait と段

```rust
pub enum Tier { Pinned, Platform, External }
pub trait Decoder: Send + Sync {
    fn id(&self) -> &'static str;   // "png-rs-dec/2"（規約のバージョンを含む。エンコーダは "png-kura-enc/1"）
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

- `CodecSet` が形式ごとに `Pinned → Platform → External` の順に試し、扱えないと応答した（`shape` か `decode` が `Unsupported`）ものは次の段へ回し、実際に読んだものを記録する（`MediaBackend` の `ChainBackend` と同じ考え方。例：固定の WAV のデコーダが扱わない IMA ADPCM は macOS に回す）。書き出しの設定は、正規の JSON に変換してからエンコーダの記述（`options()`）で厳しく確認する（未知のキー・型の違い・範囲の外はエラー。通知なしに既定に落とさない）。確認した設定は `EncodedStamp.options` に残す。読むときは、ヘッダの形を上限で確認してから内容を読み、内容の形がヘッダと合うかも確認する。読み取りの記録（`DecodeStamp`：コーデック・段・再現できるか・値のダイジェスト）と書き出しの記録（`EncodedStamp`：コーデック・段・形式・バイト数・ファイルのダイジェスト）をバージョンの記録に使う。第三者のコーデックの呼び出しは `codec::contain` で panic を受け止める。
- 読む値を変えたデコーダの旧バージョンは `CodecSet::add_legacy_decoder` で残す。ふつうの読み取りでは選ばず、作り直しで記録の識別子（`DecodeStamp.codec`）から `decoder_by_id`・`decode_with` で選ぶ。
- 読む場所だけを変える API（M11 の決定 23）：`CodecSet::replace_decoder` は今のバージョンのデコーダを、識別子・段・再現の規約・環境が同じものに並びを変えずに差し替える（旧バージョン・違う規約のものは拒否する。読み取りの記録は前と同じ）。固定の段の SVG を別のプロセスで読む kura-core の `codec_ext::svg_worker` が使う（§9.5）。`CodecSet::shape_path_monitored` は形を読む API に監視を渡す（`Decoder::shape_file_monitored`。中止は `Canceled`）。形を読むのに時間のかかりうるデコーダ（別のプロセスで読む SVG・ffmpeg の段）を、ジョブ（サムネイルの見積もり・解析の見出し）の中止で止める。
- 組み立て：`CodecSet::pinned()`（固定のコーデックと旧バージョン）か `CodecSet::pinned_with(&PinnedOptions { svg_fonts })`（`svg_fonts` は `codec::fonts::SvgFonts`：フォントのファイルの内容をバイト列か mmap した領域のまま共有で受けるコンテナ `FontSource` の列から、名前の順に fontdb の集まりを作る。`SvgFonts::lazy` は文字を含む SVG を初めて読むときに作る。アプリは `kura_mac::pinned_options()` で、`/System/Library/Fonts` と `Supplemental` の ttf・otf・ttc を読み取り専用のボリュームなら mmap して渡す（M11 の決定 12。プロセスで 1 つの集まりを解析・サムネイル・アニメ・エディタで共通に使う。コピーする経路は 370 ファイル・787 書体で物理フットプリント +2.6 MiB、全部をヒープに読むと +781 MiB）。渡さなければ文字を含む SVG は `Unsupported`）に、kura-mac・ffmpeg の段を `add_decoder`・`add_encoder` で足す。識別子はデコーダ（旧バージョンを含む）・エンコーダのそれぞれで重ならないこと（重なれば `Err`。記録の識別子から 1 つに決まらなくなるため）。`all_decoders_for(format)` は旧バージョンを含めて、その形式を読めるデコーダを返す（ファズ・照合のため）。
- WAV のメタデータ（cue・labl・INFO）は、数をマーカーの上限で、大きさを `max_meta_bytes` で抑える。1 項目ごとに文字の長さに 32 バイトを足して予算から引く（空の名前でも数だけで予算を使い切れるように）。cue を先に読んでいれば、cue にない ID の labl は予算を使わずに捨てる。
- ストリーミングで読む（M13 段 2。ADR-174）：`Decoder::decode_stream(src: &mut (dyn ReadSeek + Send), …, shape, out: &mut DecodeOut, mon)`・`decode_stream_file`・`streams`・`stream_work_bytes`（流す間の作業領域。窓とダイジェストの使用量は呼び出し側が足す）・`shape_work_bytes`（形を読むのにファイル全体を読むデコーダ（MP3・AudioToolbox）は長さ。呼び出し側は形を読む前に確保する）・`held_bytes(_file)`（M13 段 2 の検証後の修正：ファイルのヘッダだけを見て安く数える、リーダーが音声でない部分で持つ量 `Held { open, decode }`。symphonia のリーダーは開くときに埋め込みの画像・タグ・ボックス（m4a の moov と ilst の covr、Ogg の先頭のパケットの METADATA_BLOCK_PICTURE）を読んで持ち続け、4 MiB を超える内容は伸ばし直しながら読むので、その部分を数える（FLAC は M16 段 1 の自作のリーダーが VORBIS_COMMENT のタグだけを持ち、PICTURE などは読み飛ばす。15 MiB の画像 3 つの FLAC の解析のピークは 46.5 MiB から 1.8 MiB になった）。Vorbis は setup から codebook の表を見積もる。受け付ける範囲は変えない）。見積もりと形を読む前の確保は、実際に読む段で数える：`CodecSet::shape_path_staged` は段の順に形を読み、段ごとに形を読む前にその段の作業領域（`PickedStage::shape_bytes`＝`shape_work_bytes`＋`held.open`）を呼び出し側に渡し（呼び出し側が確保し直す。`after` で次の段から）、`CodecSet::stage_stream_work_bytes` はその段の `stream_work_bytes`＋保持の量（段の最大の `decode_stream_work_bytes`・`shape_work_bytes` は、ファイル全体を読む後ろの段の長さが入るので見積もりに使わない）。デコーダはサンプルを `codec::stream::DecodeOut`（`AudioBuilder` と同じ API：`begin`・`window`・`push_frames`・`push_interleaved`・`frames`・`end`）に渡す。`CodecSet::decode_stream`・`decode_stream_path`・`decode_stream_with(_path)` は、`decode` と同じ経路（段の順の試し直し・ヘッダと内容の照合・`DecodeStamp`）で、サンプルをチャンクに揃えた窓（16 チャンク）にまとめて呼び出し側の `DecodeSink`（`begin` → 先頭から順の `feed` → `end`。`begin` は試すデコーダごと。`end` のあとに `Err` なら受けたものはすべて無効）へ流し、値のダイジェストを `PcmTreeDigest` で同時に取る。長さが上限しか分からないデコーダ（MP3・AAC）は見込みの長さ（`DecodeInfo::expect`）で取り、外れたら同じデコーダでダイジェストだけをもう 1 度読む。音声のデコーダの `decode` は同じ実装を組み立て側の形（`stream::collect`）で通すので、値は同じ（ゴールデンが検証する）。既定の `decode_stream` は `decode` して値を流す（流さないデコーダの互換）。WAV・AIFF は data を順に読み、symphonia（FLAC・ALAC・Vorbis・AAC）はファイルから中止を見ながら読み（リーダーは `Mutex` で包む。FLAC の MD5 は最後に照合する。AAC の切り取りはストリームの中で、長さは終わりに分かる。m4a の編集リストは、moov をコピーせずにボックスのヘッダをたどって要るボックス（mvhd・hdlr・mdhd・edts/elst）の先頭だけを読む `mp4_edit_reader`。moov の大きさによらず `mp4_edit` と同じ）、MP3・AudioToolbox はファイルをメモリに持ったままサンプルを流し、ffmpeg は標準出力の受け手を呼び出し側のスレッドで回す（kura-core の `tools::run_binary_pull`。ストリームの窓・解析をエンジンの一括のプールの中で回すため。呼び出し側は標準出力が閉じるまで子を待たないので、監視が `try_wait` で子の終わりを知って、`run_binary` と同じく子孫を片付ける）。
- ストリーミングで書く（M13 段 3。ADR-175）：`Encoder::encode_stream(src: &mut dyn AudioProducer, format, opts, out: &mut dyn WriteSeek, mon) -> Result<u64>`（既定は `Unsupported`）・`streams`・`stream_passes`（生産者を全体で流す回数。Ogg Vorbis は 2）・`stream_work_bytes`（ストリーミングで書く間の作業領域。生産者の窓とダイジェストは呼び出し側が足す）。書き先は `WriteSeek`（Write ＋ Seek）、シークできない書き先は `NoSeek` で包む（シークを呼べばエラー）。`CodecSet::encode_stream`・`encode_stream_with`（記録の識別子のライター）は `encode_bytes` と同じ確認（設定の正規の JSON・`options` の記述・panic の受け止め）で書き、`StreamEncoded`（書き出しの記録からファイルのダイジェストを除いたもの ＋ 値のダイジェスト。`stamp(file_digest)` で `EncodedStamp`）を返す。`encode_streams(format, shape)`・`encode_stream_work_bytes`。ストリーミングで書くエンコーダの `encode` は、値の生産者 `audio::stream::ValueProducer` で同じ経路を通す（バイト列は 1 つの実装で決まる。Ogg Vorbis だけは一度に渡す形が /1 の正で、流す形を照合する。§9.7）。WAV・AIFF は長さ・メタデータがストリームの形（`StreamInfo`）で分かるのでヘッダを先に書き、窓を量子化して書く（`pcm::PackSink`。シークしない）。FLAC はヘッダを仮の STREAMINFO で書き、窓ごとに `par_blocks` でブロック（4,096。チャンクの約数）のフレームを作って書き、最後に STREAMINFO（最小・最大のフレームの大きさ・MD5）へ戻って修正する（`encode` はメモリの書き先に書いてコピーする）。E43 が `encode_bytes(render の値)` とバイト列・記録・値のダイジェスト・警告で照合する。
- 段 2 で入れたもの：PNG（`png` クレート `=0.18.1`。1/2/4 ビットは 8 ビットへ、tRNS はアルファへ、ICC・pHYs・テキストを運ぶ。圧縮したテキストは読まない）と WAV（自作。PCM 8/16/24/32・浮動小数 32/64・拡張形式、smpl・cue・adtl・INFO）。
- 段 4 で入れたもの：§9.5。段 6 で入れたもの：§9.6。段 7 で入れたもの：§9.7。段 9 で入れたもの：§9.8。
- `Platform` は kura-mac が実装して注入する（`MediaBackend` と同じ形）。Swift とのあいだは C の型と不透明なハンドルだけでやり取りし、画素や PCM は Rust が確保したバッファのポインタと長さで受け渡す（ADR-37 の改訂。段 9。§9.8）。
- `External` は ffmpeg（同梱しない・任意。kura-core が実装して注入する）。入力はファイルのパス（`file:`）で渡し、読んだ PCM は標準出力で流す。MP3 の書き出しは PCM を標準入力で渡し、一時ファイルに書く。引数（分離器・デコーダの強制、ホワイトリスト、`-fflags +bitexact` など）は §9.8。

### 9.2 形式の表

`FormatDesc { id, exts, mime, item_kind, decodes_to, caps }` で、拡張子 → items.kind → 値の型 → 保存できるメタデータを 1 か所で決める。M11 で取り込みの判定（`import::kind`）もこの表を見る。

| 形式 | items.kind | 読む | 書く |
|---|---|---|---|
| PNG（APNG・16 ビット・PNG-8） | image | png（`png-rs-dec/2`。旧バージョン `/1`） | png（`png-kura-enc/1`。APNG・eXIf を含む。M16 段 7 から自作。前の `png-rs-enc/1` は退いた） |
| JPEG | image | zune-jpeg（`jpeg-zune-dec/1`。CMYK・YCCK は次の段の ImageIO へ） | jpeg-encoder（`jpeg-rs-enc/1`） |
| GIF | image | gif（`gif-rs-dec/1`。M16 段 8 から自作のリーダー） | gif（`gif-kura-enc/1`。減色と LZW は自作。前の `gif-rs-enc/1` は退いた） |
| WebP | image | image-webp（`webp-rs-dec/1`。非可逆・可逆・アニメ） | image-webp（`webp-rs-enc/1`。可逆の 1 枚だけ） |
| aseprite | image | 自作（`aseprite-kura-dec/1`。既定は合成した各フレーム。1 コマのレイヤー展開読みは M22 段 3 の計画［§22.4］）。`.ase` は Adobe の色見本と拡張子が重なるので、取り込みで先頭のバイト（0xA5E0）を見て、Aseprite でなければ取り込まない（`import::kind`。M11） | — |
| PSD・PSB | image | 自作（`psd-kura-dec/1`。既定は合成済みの画像。レイヤー展開読みと ZIP 圧縮 2・3 は M22 段 3 の計画［§22.4］） | —（レイヤー付き PSD 書き出し `psd-kura-enc/1` は M22 段 4 の計画［§22.5］） |
| SVG | image | resvg・usvg（`svg-resvg-dec/1`。再現は保証しない → アンカー。外部の参照は読まない。`<image>` と、フォントを渡していないときの文字は次の段へ） | — |
| HEIC・HEIF・AVIF（静止画・シーケンス）・TIFF・BMP | image | ImageIO（`imageio-dec/1`。Platform。アンカー。§9.8） | — |
| RAW | image | —（段 9 では扱わない。形式の表・取り込みの判定にもない。扱う段で決める） | — |
| WAV | audio | 自作（`wav-kura-dec/1`。RIFF・smpl・cue・LIST） | 自作（`wav-kura-enc/1`） |
| AIFF・AIFF-C | audio | 自作（`aiff-kura-dec/1`。MARK・INST・NAME など） | 自作（`aiff-kura-enc/1`。整数は AIFF、浮動小数は AIFF-C の fl32） |
| FLAC | audio | 自作（`flac-symphonia-dec/1`。M16 段 1 で symphonia から自作の `flac_read` に替えた。値は同じなので識別子はそのまま。ADR-216。MD5 を照合する） | 自作（`flac-kura-enc/1`。ADR-148） |
| MP3 | audio | nanomp3（`mp3-nanomp3-dec/1`。minimp3 とビット一致、libm を使わない。LAME の gapless）。layer 1・2 は ffmpeg（`mp3-ffmpeg-dec/1`） | 自作のエンコーダができるまでは ffmpeg（`mp3-ffmpeg-enc/1`。External。CBR 192 kbps 既定・VBR も。ID3 なし。§9.8）。なければ形式を変えて保存する |
| ALAC（m4a） | audio | 自作（`m4a-alac-symphonia-dec/1`。整数だけ。M16 段 3 で MP4 のリーダー（`codec/mp4_read.rs`）と ALAC（`codec/alac_read.rs`）を自作に替えた。値は前の symphonia と同じなので識別子はそのまま。§9.6。ADR-219） | — |
| AAC-LC（m4a・ADTS） | audio | 自作（`m4a-aac-kura-dec/1`・`aac-adts-kura-dec/1`。M16 段 4。channel_configuration 1〜7（モノラル〜7.1）を読む。PNS の雑音は ChaCha8。§9.6。ADR-220・ADR-221）。前の symphonia（`m4a-aac-symphonia-dec/2`・`aac-adts-symphonia-dec/2`。超越関数を libm に差し替えたコピー。§9.8）は旧バージョンのリーダーに残し、段 5 でアンカーに移してから段 10 で外した（`RETIRED_DECODERS`。ADR-227）。PCE で決める配置・CCE・HE-AAC は AudioToolbox・ffmpeg へ（Platform・External なのでアンカー） | AudioToolbox（`aac-audiotoolbox-enc/1`。Platform。m4a だけ（ADTS は書かない）。LC・1〜6 チャンネル・既定 256 kbps。§9.8） |
| Ogg Vorbis | audio | 自作（`ogg-vorbis-kura-dec/1`。M16 段 2 で libvorbis 1.3.7 の読み取りを移したもの。照合用の C とビット一致。§9.6。ADR-217）。前の symphonia（`ogg-vorbis-symphonia-dec/3`。3 チャンネル以上の residue 0/1 を修正し、超越関数を libm に差し替えたコピー。§9.7・§9.8）は旧バージョンのリーダーに残し、段 5 でアンカーに移してから段 10 で外した（`RETIRED_DECODERS`。ADR-227） | 自作（`ogg-vorbis-kura-enc/1`。aoTuV b6.03 の移植と Ogg の多重化。1〜8 チャンネル・8〜192 kHz。§9.7。ADR-149） |
| HE-AAC・Opus | audio | AudioToolbox（`audiotoolbox-dec/1`。Platform。アンカー。メモリから ExtAudioFile で読む。§9.8）。AudioToolbox が拒否するもの（多チャンネルの Opus など）と Ogg の FLAC・Speex、圧縮の WAV・AIFF、MP3 の layer 1・2 は ffmpeg（`opus-ffmpeg-dec/1` など。External。アンカー） | — |
| ttf・otf・ttc・woff・woff2 | font | 情報とサムネイルは kura-mac の CoreText（`kura_probe` の種類 3 と、文字の形だけのアルファの PNG の見本。M11）。M25 段 1 の計画で `ttf`・`otf`・`ttc`・`woff`（WOFF 1.0）を純 Rust デコーダ `font-kura-dec/1`（`reproducible = true`、`Value::Font`、`woff2` は v1 対象外 `Unsupported`）として値へ読む（§25.1） | — |
| glb | model | —（値にしない。情報と描画は自前の `model`：JSON のチャンクだけから数える `read_info`（`glb-kura-read/1`）と、焼き込み・ソフトウェアの描画で Rgba8 の画像にする `load_scene`・`render`（`model-kura-render/1`）。M11 の決定 9。§9.10） | — |
| 動画 | video | —（編集しない） | — |

- C のライブラリは同梱しない。C か ffmpeg がないと書けない形式は、エンコーダを Rust で自作する（Ogg Vorbis を最優先。MP3・不可逆 WebP・Opus は必要になった段で。ADR-137）。
- 音声のタグは、各コーデックが自前で読み書きする（WAV の INFO、AIFF の NAME・AUTH・`(c) `・ANNO、FLAC・Ogg の Vorbis コメント、m4a の iTunes のタグは読みだけ）。Vorbis コメントは、既知の名前（title など）を先に、`vorbis:<KEY>` をあとに書き、読み取りが同じ名前にまとめるもの（大文字小文字だけの違い・DESCRIPTION と COMMENT・小文字ちょうどの `cprt` と COPYRIGHT）が重なれば先の 1 つだけを書く（読み取りと書き出しは `codec/common.rs` の 1 つの表 `KNOWN_TAGS`・`comment_name` で決める。読み取りは同じ名前の 2 つめ以降を捨てるので、書いて・読んで・書き直すと同じコメントになるように。FLAC はバイト列も同じ、Ogg はシリアル番号と CRC を除いて同じ）。外のファイルの同じキーの複数の値は、最初の値だけを運ぶ。読み取りが作らない形（`vorbis:foo` だけ・`vorbis:TITLE` のような別名だけ・`vorbis:DESCRIPTION` だけ・`vorbis:cprt` だけ）は、値は保たれるが、書き直すと名前か並びが変わる。`vorbis:CPRT` と `vorbis:cprt` は読み取りが別の名前にするので両方書く。読み取りがタグでなく章・画像として扱う名前（CHAPTER…・METADATA_BLOCK_PICTURE・COVERART。前の symphonia と同じ）を `vorbis:<KEY>` で書くと、読み直したときに値はタグに残らない。lofty は段 6 では入れない（ID3v2・MP4 のタグを書く段で選び直す。ADR-148）。MP3 の ID3 は段 6 では読まない。EXIF・ICC は運ぶ。PNG の tIME・MP4 の作成日時など、時刻は書かない（R2 のため）。
- Platform・External の段（AudioToolbox・ffmpeg）が読んだ m4a・ogg・opus の値のタグとループ点は、固定の段の自作のリーダーでコンテナから読む（`platform::audio` の `container_meta`。M16 段 10 から。それまでは symphonia のリーダー。ADR-227）：Ogg は最初の BOS の組の Vorbis・Opus・FLAC の最初の論理ストリームのコメント（Vorbis・Opus は 2 つ目のパケット、FLAC は先頭のパケットの VORBIS_COMMENT のブロック。先頭のパケットだけを読む。`ogg_read::tags`）、m4a は音声のトラックがあれば内容を問わず 7 つのキーのタグ（トラックのボックス・表は読まない。`mp4_read::tags`）。読めなければタグなし（エラーにしない）。Ogg のコメントは、タグにするものを `max_meta_bytes / 32` 個まで読む。前の symphonia と違うのは、壊れた・途中で切れたファイルで先頭のタグを読めるとき（前は終わりまで確認して開けなければタグなし）と、Ogg の多重化（前は最後に読んだコメント：後の論理ストリームのもの、Ogg の FLAC で PICTURE がコメントのあとにあれば空）だけ。正しいファイル 47 本（フィクスチャと ffmpeg・afconvert で作ったもの）では多重化の 1 本を除いて同じタグ、壊したファイル 13,200 本で違ったのは、前が開けずにタグなしだったもの（と多重化のもの）だけだった（Platform・External の値は再現を保証しない。§9.4）。

- EXIF の向き（Orientation）：JPEG・PNG（eXIf）・WebP は、読むときに向きを画素に適用し、運ぶ EXIF の向きを 1 にする（同じ向きを 2 回適用しない）。形（`shape`）も向きを適用した大きさを返す。PSD は画素が表示のとおりなので向きは適用せず、EXIF の向きだけ 1 にする。

### 9.3 能力

`CodecSet::capabilities() -> Vec<FormatCaps>`（段 9。環境は組み立てた `CodecSet` そのもの）が、形式の表の順にすべての形式について、リーダー・ライター（段の順で、先頭が既定）と、形式のメタデータの能力（可逆か・アルファ・ICC・アニメ・ループ点）、ライターごとの書ける値の種類・保存できるメタデータ・選べる設定・再現できるか（R2）・環境（`env`）を返す。macOS の能力は kura-mac が問い合わせ（`kura_codec_caps`：UTI・FourCC・レートの範囲・OS の build・ImageIO のバージョン）、ffmpeg は `-decoders`・`-encoders`・`-demuxers`・`-muxers`・`-h encoder=libmp3lame` と LAME のバージョンを調べて、足せる段だけを足す。エディタの「保存の形式」と一括加工の事前チェックはここを見る。`kura-devtools edit caps` が今の環境の表を JSON で出す。

### 9.4 アンカー

- 再現を保証しないデコーダ（`reproducible()` が偽：Platform・External と、固定の段でも OS の libm を使う SVG）で読んだ元（HEIC・AVIF・HE-AAC・Opus・SVG・ffmpeg で読んだ音声など）は、初めて保存するときに、読み取った結果を可逆形式で残す（ADR-135。M12 の利用者の決定 7 で「初めて編集するとき」から改めた：保存のジョブが描いたのと同じ読み取りから作る）。OS・ffmpeg の更新で読み取り結果が変わっても、途中のバージョンを作り直せるようにするため。Ogg Vorbis と 1・2 チャンネルの AAC-LC は段 9 で値を再現できるようにしたので、アンカーは要らない（ADR-153）。3 チャンネル以上の AAC と HE-AAC は後の段で読むので、アンカーを作る。
- コンテナ（段 9。`codec::anchor`、`anchor-kura-enc/1`・`anchor-kura-dec/1`）：画像は PNG・APNG（ICC は iCCP）、音声は f32 の WAV（3 チャンネル以上は拡張形式）。標準のチャンクだけでは値のダイジェストまで往復しない（`source`・タグ・ピボット・格子・表示時間など）ので、私用のチャンク（PNG は IDAT の前に `kuRa`（ヘッダ）と `kuEx`（EXIF の生のバイト列）、WAV は data のあとに `kura`）に、元の読み取りの記録（`DecodeStamp`）とメタデータの正確な値を書く。ヘッダは「BLAKE3（ドメイン `kura-anchor-header-v1`、長さ付きの JSON）32 バイト ‖ 正規の JSON（`{v, anchor, body, decoded, source?, format?, options, content}`）」。FLAC は使わない（非可逆の音声をデコードした値は 24 ビットの格子に乗らず、1 を超えるサンプル・−0 もある）。キャンバスいっぱいでないフレームの列は拒否する（浮動小数の画素の形式は値にない。足すときはヘッダの `v` を上げてコンテナを増やす）。
- 規約：アンカーを読み直した値のダイジェストは、元の読み取りの記録（`DecodeStamp.value_digest`）と同じ。作るときに読み直して照合し（`write_verified`・`verify`）、読むたびにも照合する。内容は固定のデコーダ（`png-rs-dec/2`・`wav-kura-dec/1`。`BODY_DECODERS`）だけで読み、それらは旧バージョンとして永久に残す。バイト列（R2）は保証しない（PNG の圧縮は fast）。未対応のバージョン・未知の中のデコーダは `Unsupported`、壊れた・別の記録のものは `Mismatch::AnchorBroken`、上限は `Limit`。中止は、書くとき画像は 64 行ごと（APNG はフレームごと）・音声は 16,384 フレームごと、読むときは中のデコーダの間隔（PNG は 256 行ごと）。
- 作り直し（`codec::recorded::read_recorded`。E29）：アンカーがあればアンカーだけを読む（元は読まない）。照合は記録の値のダイジェストの一致だけで、環境（`env`）が違っても同じ値なら使える。アンカーがなければ、記録の識別子のデコーダで読み直す。食い違いは失敗ではなく `Recorded::Mismatched`（`SourceChanged`（今の値と記録を添える）・`DecoderGone`・`AnchorBroken`）で返し、呼び出し側（M12）がアンカーを使う・利用者に通知する。乱数のシード（`InputValue.source`）は、アンカーから読むときも元のファイルのハッシュのまま（ディザの出力を変えないため）。
- 大きさの目安：24MP の画像で約 28 MB（書き 0.21 秒・読み 0.29 秒）、3 分の 44.1 kHz ステレオで約 64 MB。4 GiB を超える音声は RIFF に収まらないので作れない（保存を失敗にする。M12）。
- 置き場所とキー（M12 の段 2）：アンカーのファイルは `files/<hash>.<png|wav>`（実ファイルの台帳 `blobs` に載せ、整合性チェックの対象にする。台帳に同じ内容が別の拡張子であればその拡張子）。行は `edit_anchors` に「元のファイルの内容 × 読み方の設定のダイジェスト（`DecodeOptions` の正規の JSON の、ドメイン `kura-decode-options-v1` の BLAKE3）」ごとに 1 つ（`edit::anchors`）。バージョンの入力（`item_version_inputs`）が `anchor_id` で指し、記録（`RecordedInput.anchor`）にアンカーのファイルの内容を書く。
- 作る時：最初の保存のジョブが、描くのと同じ読み取りから作る（§14 の「保存のジョブ」の段 3。`staging/edit-<job>-anchor.<png|wav>.part` に書いて `sync_all`、読み直して照合してから、出力と一緒に予告 → 配置 → 1 トランザクションで台帳と行に載せる）。メモリの予算は、描く段のピークと「読む持ち越し ＋ 入力の値 ＋ 書いて読み直す分（`anchor::work_bytes`。読み直した値）」＝ 値の約 2 倍の大きいほうを確保する（`EngineRuntime::admit_bulk_with`。アンカーは読んだ直後・描く前に書くので、描く段とは重ならない）。どのデコーダが読むかは読むまで分からないので、元の形式に再現を保証しないデコーダがあれば、この部分を見込む。
- 1 つの文書に、同じ元 × 読み方の設定の入力が複数あるとき（同じ固定の素材を 2 か所で使う、主入力と固定の素材が同じ元など）：アンカーは最初の入力の読み取りから 1 つだけ作り、残りの入力も最初の入力の値・読み取りの記録・アンカーを使って描く。デコーダが 2 回の読み取りで違う値を返しても、どの入力の記録もアンカーの値と一致させるため（一致しないと、バージョンに戻すときは元の読み直しに頼ることになり、OS のデコーダを呼ばない GC の照合には通らない）。
- 以後はアンカーから読む：同じ元 × 読み方の設定の保存・作り直しは、元を読まずにアンカーだけを読み（`read_recorded`。記録はアンカーの元の読み取りの記録）、OS のデコーダを呼ばない。
- ストリーミングで書く保存（M13 段 3）：再現しない読みの音声は、作業用の PCM（`staging/pcm`。封をした f32 の WAV で、同じ値を `anchor::write` で書いたものとバイト単位で同じ。§9.11）を `reflink_or_copy` で `staging/edit-<job>-anchor.wav.part` にコピーし、`sync_all` → `anchor::verify_stream`（ソースから流して値のダイジェストを照合する。値を丸ごと持たない）→ ハッシュの順でアンカーに昇格する（値を書き直さない）。アンカーから読むときも `verify_stream` で照合してから `anchor::open_source` の遅延の値で読む。
- アンカーが使えない（形・内容を読めない、ファイルがない、壊れている、別の値）とき：保存（上書き・別名）もバージョンに戻す作り直しも、元をアンカーの記録の識別子のデコーダ（`decoded.codec`）で読み直し、値のダイジェストがアンカーの記録（`decoded.value_digest`）と同じなら、その値で続けて通知をバージョンの記録の警告に残す（入力の記録は同じ値のアンカーを指したまま。結果の `anchor` は null。アンカーのファイルは修正せず、整合性チェックが数える）。値が違う・記録のデコーダがこの環境になければ `Mismatch`（何も変えない）。読み直すデコーダが Platform の段なら、見出しを読む前から `decoding` のフラグを付ける（§14 の表の 1・2）。保存の描いている間にゴミ箱を空にしてアンカーの行が片付けられたら、予告のトランザクションで `Conflict`（何も置かない。もう一度保存すれば元を読み直して作り直す）。
- 退役するリーダーの移し替え（M16 段 5。ADR-222）：後のバージョンで外す旧バージョンのリーダー（`Decoder::retiring` が真の旧バージョン。`CodecSet::retiring_ids`。段 5 では symphonia の `ogg-vorbis-symphonia-dec/3`・`m4a-aac-symphonia-dec/2`・`aac-adts-symphonia-dec/2`。値を再現できるリーダーなので、読んだバージョンにアンカーはない。段 10 で外したので、今の固定のセットに退役するリーダーはなく、ジョブは投入されない）で読んだバージョンの入力のうち、アンカーのないものに、kura-core のジョブ（`JobKind::Retire`・`edit::retire`）がそのリーダーで 1 度だけアンカーを作る。外したあとも、そのバージョンを作り直せる（バージョンに戻す・一括の［元に戻す…］・GC の照合）ようにするため。元を記録の識別子のデコーダで作業用の PCM へストリーミングで読み、値のダイジェストと封の読み取りの記録（全体）がバージョンの記録と同じときだけ、上の「ストリーミングで書く保存」と同じく staging にコピーして `verify_stream` で照合してアンカーに昇格し、保存と同じ手順（予告 → 配置 → 1 トランザクション）で台帳とアンカーの行に載せ、同じアイテムの同じ記録の入力（戻したバージョンのコピーを含む）にまとめて `anchor_id` と記録の `anchor` を付ける。違う・元がない・記録を読めないものは触らずに数える。アンカーの行のキーは、読み方の設定と記録の識別子の別のドメインのダイジェスト（`anchors::retired_key`）にするので、元 × 読み方で探す保存・エディタ・一括には見つからない：新しい読みは今のリーダーで読み（利用者の決定。新しいバージョンの記録は今の識別子になり、解析の事実と値がそろう）、移したアンカーはバージョンの入力が指すときの作り直しだけに使う。同じ元に、今のリーダーが再現しない読み（Platform・External）で作るふつうのアンカーとも並べて置ける。ライブラリを開いたとき、退役の識別子の一覧が移し終えたフラグ（settings の `edit.retired`）と違えば投入し（バージョンの入力がなければフラグだけ置く）、終われば移せないもの・1 件の失敗が残ってもフラグを置く（開くたびに読み直さない。修正したあとは kura-devtools の `retired --again` がフラグを消す。ジョブが失敗した（空き・DB）・中止したら置かず、次に開いたときにまた投入する）。移したアンカーは f32 の WAV（ステレオ 44.1 kHz で 1 分あたり約 21 MB）で、編集した旧バージョンの音声の元ごとに 1 つ残る。一時停止・中止・譲る（GC と同じ相手と GC）は 1 件ごと。段 10 で旧バージョンのリーダーを外す前に、kura-devtools の `retired --library <path>` で残りが 0 であることを確認した（docs/data-model.md §4「退役するリーダーの移し替え」。2026-11-23、利用者のライブラリのコピーで 0。ADR-227）。外したあとの `retired` は、外した識別子（`RETIRED_DECODERS`）で読んだアンカーのないバージョンの入力も数える（作り直せないバージョン：`DecoderGone`）。

### 9.5 段 4 の画像のコーデックの規約

詳しい規約は各コーデックのソースの冒頭（`crates/kura-engine/src/codec/*.rs`）に書き、ここは要点だけ。どれも、形（`shape`）と内容（`decode`）が必ず一致するように、形式やフレームの数を決める判断は画素を展開しない読み取りで先に行う。書いたフレームの列を読み直すと、フレームが 1 つでもフレームの列に戻る（APNG は acTL、GIF は NETSCAPE の拡張がフラグになる）。

- **PNG**（`png-rs-dec/2`）：acTL と fcTL があれば、フレームが 1 つでもフレームの列（acTL のフレームの数と fcTL の数が違えば壊れたファイル）。キャンバスに fcTL の blend（SOURCE・OVER。OVER は `imaging::composite::over` の整数の式）で重ね、dispose（NONE・BACKGROUND・PREVIOUS）を適用したキャンバスいっぱいのフレームの列にする。インターレースのフレームは、フレームの大きさで Adam7 を展開する。パレットの APNG は、番号のまま重ねられるとき（半透明の色を OVER で重ねない・消すときに透明な色がある）だけ Indexed8。そのとき消した画素は消す色の番号（パレットの RGB でアルファ 0）になり、広げた色の RGB は仕様の「透明な黒」と違うが見えない（Rgba8 の経路と見える画素は同じ）。色・深さ・パレット・tRNS はリーダー（M16 段 6 から自作の `codec::png_read`。前は png クレート 0.18.1）が読んだものを使い（奇数長の tRNS・PLTE より前の tRNS などは png クレートと同じ持ち方）、チャンクの並びは前から順に読む（acTL・fcTL・eXIf のほかは内容を読まずにスキップする）。eXIf は IDAT より前のものだけで、その大きさはテキスト・ICC と合わせて `max_meta_bytes` に数える。インターレースでない 1 枚の画像は行ごとに読む（作業領域は 1 行と 1 タイル行）。`png-rs-dec/1`（APNG は既定の画像だけ、eXIf を読まない）は旧バージョンとして残す。
  - **リーダー**（M16 段 6。`codec/png_read.rs`・`codec/zlib.rs`。ADR-223）：`png-rs-dec/1`・`/2` の識別子のまま png クレートから替えたので、png クレートが読めた PNG は同じ値（画素・メタデータ）で読む（利用者の決定）。そのため png クレートの緩い判定も再現する：CRC は読んだチャンクだけ照合し、必須チャンクのエラーは壊れたファイル、補助チャンクのエラーはそのチャンクを捨てる。IDAT の CRC は、その先のデータを展開に本当に使ったときだけ照合する（静止画の最後の IDAT の CRC は見ない。展開は先読みするので、エラーを保持しておき使ったビットで決める。fdAT の番号のエラーも同じく、使ったときか次のフレームへ進むときに）。IDAT の zlib の Adler-32・ストリームのあとのデータ・後ろのチャンク・IEND は、要る行が揃えば読まない。展開の受け付けは fdeflate と同じ（`zlib::Flavor::Fdeflate`：文字と長さの表は完全な符号だけ、固定のブロックの 286・287 は end-of-block）。長さの範囲・tRNS（グレーは 16 ビット未満なら [1]、RGB は [1, 3, 5]）・PLTE（3 の倍数でなくてよい）・iCCP（名前 1〜80 バイト、展開は上限まで、どのエラーも ICC なし）・テキスト（キーワード 1〜79 バイト、Latin-1、壊れたものは捨てる）・pHYs・acTL・fcTL・fdAT の番号と、上限の数え方（チャンクの作業領域の倍々の伸び・テキストの長さ・ICC の展開・既定の画像の 1 行）は png クレートと同じ。png クレートが、読み込み単位（8 KiB）の境目・幅 4 以下のインターレースの数え違い・APNG のフレームごとの 1 行の上限の積み上げ・cICP と bKGD の値で拒否していたものは読む（前の値がないので識別子の規約に反しない。利用者の決定）。APNG のフレームの間の tRNS・PLTE は使わない（前のリーダーはフレームの途中から画素の幅がずれた壊れた画像を描いていた。利用者の決定）。照合は、前のリーダー（試験だけの `codec::png_old`）と、正しい PNG・APNG 1,500 本・壊したもの 4,000 本・`/System/Library` の PNG 14,199 本・ImageMagick・ffmpeg・pngquant・oxipng で作った 825 本で、前に読めたものはすべて同じ形と値。
  - **書き出し**（`png-kura-enc/1`。M16 段 7。`codec/png_write.rs`・`codec/zlib/deflate.rs`。ADR-224）：前の png クレート 0.18.1 の書き出し（`png-rs-enc/1`。退いたライター。§8.4・§14）と同じメタデータの意味とチャンクの並び：IHDR・pHYs（dpi を 1 メートルあたりに四捨五入）・iCCP（名前 `_`。圧縮は balanced）・eXIf・acTL・PLTE と tRNS（アルファの末尾の 255 は省き、残りがなければ書かない）・tEXt（キーと値が ASCII のもの。キーの順）・iTXt（ほか。圧縮しない。キーの順）・fcTL と IDAT・fdAT・IEND。テキストのキーは Latin-1 で 1〜79 バイト（ほかは何も書かずに拒否する）。キャンバスいっぱいのフレームの列は APNG（既定の画像が最初のフレーム、dispose NONE・blend SOURCE、表示時間は 65,535 ms まで ms のまま、それより長いと 10 ms・1 秒の単位に四捨五入。繰り返しは PNG の整数の上限 2³¹ − 1 に詰める（前のライターはそのまま書き、読めないファイルになっていた））。画像のデータは 1 MiB ずつの IDAT・fdAT（前は 1 つの IDAT）。行のバンド（256 KiB）ずつ読んでフィルタを適用し、圧縮できた分から書くので、作業領域は値の大きさによらない（§9.9）。フィルタは行ごとに None・Sub・Up・Avg・Paeth のうち、適用したバイトを符号つきとみた絶対値の和が最小のもの（同じなら先のもの）、Indexed8 は None。圧縮の 3 段（設定 `compression`。既定 balanced）は自作の凍結した式（式を変えるときは `/N` を上げる）：
    - `fast`：一致を探さない。前のバイトと同じバイトが 4 つ以上続くところだけを距離 1 の一致にし、ほかは文字（ブロックごとの動的ハフマン。文字と長さの符号は 12 ビットまで）。
    - `balanced`：zlib の遅延の一致と同じ意味の手順（3 バイトのハッシュのチェーンを 64 まで・good 4・lazy 16・nice 64・4,096 より遠い長さ 3 の一致は使わない）。
    - `high`：最適に近い解き方（128 KiB のブロックごとに、チェーンを 24 までたどって位置ごとの一致の候補（長さごとに最も近い距離。32 以上の一致の中は探さない）を集め、費用（ビット）の模型で終わりから最小の選びを決める。費用は最初は文字の頻度の符号の長さと固定の長さ・距離の符号、2 回目からは選んだ記号の頻度の符号の長さで、3 回解く）。
    - ブロックは記号 16,384 個か元の 1 MiB（high は 128 KiB）で閉じ、動的・固定・stored のうち最も短いもの。動的の符号は長さを 15 ビット（符号長の符号は 7 ビット）に抑えた最小冗長の符号で、使う記号が 2 つ未満の表は使わない記号を足して 2 つにする（どのリーダーも受け付ける完全な符号）。入力を渡す切れ目にも、32 ビットの位置が回るところにもよらず同じバイト列。
    - 結果（コーパス。png クレートの 3 段（fast は fdeflate、balanced・high は miniz_oxide の水準 6・9、フィルタは適応）と比べた大きさ・速さ。ADR-224 (5)）：fast は大きさ 84〜92%・速さ 0.76〜1.06 倍、balanced は大きさ 99.7〜102%（目標は 105% まで）・速さ 1.14〜1.74 倍、high は大きさ 92〜98.8%・速さ 0.56〜1.45 倍。どれも書いたものを読み直して同じ値、png クレートのリーダーでも同じ値。
  - アンカーのコンテナ（§9.4）の PNG も同じライターの fast で書く（私用のチャンク `kuRa`・`kuEx` は画像の前。アンカーはバイト列を保証しないので識別子は変えない）。
- **JPEG**：zune-jpeg を SIMD なしで使い、どのターゲットでも同じ整数の経路。JFIF の解像度は自前で読む（zune-jpeg は読まない。マーカーを前から順に読む）。プログレッシブは係数を全部持つので、値の 3 倍が上限を超えれば拒否する。書き出しの設定は `quality`・`chroma`・`progressive`。透明な画素のある画像・16 ビットは書かない（先に背景の合成・8 ビットへの変換）。
- **GIF**：ブラウザと同じ合成（透明の番号は描かない、Background は透明、Previous は戻す、背景色は使わない）。フレームが 2 つ以上か NETSCAPE の拡張があればフレームの列（繰り返しは、拡張がなければ 1 回、0 なら無限、n なら n + 1 回）。局所パレットがなく大域パレットがあれば Indexed8（消す色が要れば透明な色をパレットの後ろに足す。256 色で足せなければ Rgba8）。書き出しは `alphaThreshold`（既定 128）で 2 値の透明にし、色が収まらなければ自作のメディアンカット（`imaging::quantize`。整数だけ）で減色、フレームの列は 1 つの大域パレット。1 回だけ再生するフレームの列は NETSCAPE の拡張を書かないので、1 フレームで 1 回の列は読み直すと 1 枚の画像になってしまう。そこで書かずに `Unsupported` にする（先に 1 枚の画像にする）。
  - **リーダーとライター**（M16 段 8。`codec/gif_read.rs`・`gif_write.rs`・`lzw.rs`。ADR-225）：`gif-rs-dec/1` の識別子のまま gif クレート 0.14.2（LZW は weezl 0.1.12）から替えた。前が読めた GIF は同じ値で読む（利用者の決定）ため、ブロックの層の受け付けも同じ：未知の拡張のラベル・未知のブロックはエラー、GCE は最後のサブブロックがちょうど 4 バイト（dispose の 4〜7 は Any、GCE のない画像は Keep）、NETSCAPE2.0（2 つ目のサブブロックがちょうど [1, 下位, 上位]）と ICC（`ICCRGBG1012`。後のものが前を置き換える。名前だけなら空の ICC）は最初の画像より前のものだけ、LZW の最小の符号の長さは 1〜11（9 以上ではリテラルの番号を下位 8 ビットに切る）、画像のデータの最初のサブブロックの長さが 0 なら次のバイトから長さとして読み直す、画面の外にはみ出すフレームはそのまま。前と違うのは、前が読めなかったものと、前が誤った値で読んでいたものだけ：途中で切れた GIF（終わりのブロックがない・フレームのデータが途中で終わる・記述子の途中で終わる）はブラウザのように読む（記述子と最小の符号の長さまで読めたフレームは、届いた画素（途中で切れたサブブロックの届いた部分も）まで描き、残りは前のキャンバスのまま。最初のフレームが切れていれば、届かなかった画素は透明に見えるので消す色を持つ形式にする。データのサブブロックが終わりまであるのに画素が足りないフレームは、前と同じくエラー。利用者の決定）、LZW は素直に読む（画素が満ちたら次の符号を読まない。前は読み込みの 8 KiB の切れ目とサブブロックの境目によって、最後の画素のあとの符号を確認してエラーにすることがあり、インターレースで行が符号の切れ目で終わると正しいファイルを拒否したり、まれにずれた値で読んだりしていた。その稀な値は正しい値に変わる。利用者の決定）、幅か高さが 0 のフレームは何も描かない。上限は、フレームの画素（幅 × 高さ）が `max_pixels`、最後に残った ICC が `max_meta_bytes`、フレームの数が `max_frames`（前の LZW のバイト数・XMP の数え方はまねない）。画素は 1 行ずつ展開してキャンバスに描き、フレーム全体のストアは持たない（作業領域はキャンバスと Previous のコピーの 2 フレーム分）。書き出し（`gif-kura-enc/1`。前の `gif-rs-enc/1` は退いたライター）は、コンテナの書き方を前と同じ意味（GIF89a、大域パレットを 2 の冪に詰め、色がなくても 2 色の黒、NETSCAPE は 1 回でなければ、フレームごとに GCE、LZW の最小の符号の長さは最大の番号から、255 バイトのサブブロック）にし、LZW を自作にした（表が満ちたらすぐ clear。利用者の決定。giflib・前の weezl と同じ）。試験のファイルの生成側（`testfiles` の `FileGen::Gif`）も同じライターで、前の gif クレートの書き方と同じ意味の GIF を作る。照合は、前の読み書き（試験だけの `codec::gif_old`）と、乱数の GIF 1,500 本・壊したもの 4,000 本（試験）と 10 万本（手動で実行する `gif_soak`）・ImageMagick と ffmpeg で作ったもの・`/System/Library` の GIF で、前に読めたものはすべて同じ形と値。
- **WebP**：image-webp の合成（四則演算だけ）を、背景を透明にして使う。ICC と EXIF の合計を `max_meta_bytes` で抑える。書き出しは可逆の 1 枚だけ（不可逆・アニメは自作のエンコーダを作る段で。エンコーダの `caps` もアニメを書けないと応答する）。
- **aseprite**：自作。層を下から合成（見えない層・参照層は描かない、ヘッダのフラグでグループを別に合成、層の不透明度のフラグ、z-index）。ブレンドは `imaging::blend`（Aseprite の `blend_funcs.cpp` の式）で、asefile と 300 個のランダムな画像で一致を確認している（`tests/aseprite_ref.rs`）。パレットの画像は、すべて通常・不透明度 255 で、パレットの色がどれも不透明（背景の層がないときの透明の番号を除く）なら番号のまま Indexed8、ほかは Rgba8。グレーは RGBA で合成して Rgba8。スライス（キャンバスの座標）・タグ（`ImageMeta.tags`）・ICC を運ぶ。セルとタイルセットの zlib は、M16 段 6 から自作の展開（`zlib::inflate_exact`。前の miniz_oxide と同じ受け付け：ヘッダと Adler-32 を照合し、1 つだけの符号の不完全な表を許し、ストリームのあとは読まない。`zlib::Flavor::Miniz`）でちょうどの大きさに展開する。タイルの反転と外部のタイルセットは段 4 では読まない（`Unsupported`）。グループの入れ子は 64 段まで。セルはキャンバスの範囲に切って描き、タイルマップはキャンバスに重なるタイルだけを描く（どちらも 64 行ごとに中止を確認する）。1 フレームを描くあいだに展開するセル・タイルセットは合計 `max_value_bytes` まで（タイルの爆弾を拒否する）。フレームをまたいで使い回す展開済みのものは、タイルセットと、後のフレームのリンクが指すセル（それを描く最後のフレームまで）だけを、合計で値の大きさ（と `max_value_bytes`）まで持ち、超える部分は持たずに使うたびに展開し直す（値は同じ。§9.9）。セルは、描く前にフレームごとの「層 → その層の最初のセル」の表を 1 度だけ作って引く（描く順の z・リンク・最後に使うフレームのどれも。ない層のセルや層の多いファイルでも、セルの数 × 層の数の計算コストにしない）。表を作る・引く計算コスト 4,096 ごとに中止を確認する。
- **PSD・PSB**：自作。合成済みの画像だけ（層があって合成済みの画像が本物でないものは `Unsupported`）。ビットマップ・グレー・インデックス・RGB の 8/16 ビット、圧縮なし・RLE。合成済みの画像の ZIP はツールによってストリームの分け方が違い、確認する相手もないので `Unsupported`（次の段へ）。PSB は長さの欄が広がる箇所（層とマスクの情報の長さは 8 バイト、RLE の行の長さは 4 バイト）を読み分け、どの長さもファイルの残りの長さと照合してから使う。透明は、層の数が負か Mtrn などがあるときだけ。Photoshop の白の下塗りは、下塗りでしか成り立たない条件がすべての画素で成り立つときだけ戻す（ImageMagick などは下塗りしない）。CMYK・Lab・32 ビットは次の段へ。拡張子は psd・psb。
- **SVG**：resvg。結果は OS の libm に依存しうるので `reproducible()` は偽（アンカーを作る）。`<image>`（外部のファイル・data: のラスター画像・入れ子の SVG。pattern・mask などの中も）を含むものは `Unsupported`（resvg の raster-images は zune-jpeg の SIMD を有効にするので入れない）。文字は `PinnedOptions.svg_fonts` で渡したフォントだけで描き、渡していなければ `Unsupported`。usvg に渡す前に、ファイルの大きさ（16 MiB）・DTD の実体の展開（64 MiB）・要素の数（2²¹）・`<use>` の展開・marker の頂点ごとの複製（頂点の数 × marker の中の要素の数）を見積もって拒否する。DTD は引用符・コメント・PI を区別してバイト列のまま読み、パラメタ実体・外部の実体・マークアップや参照を含む実体は拒否する。入れ子の marker も拒否する。roxmltree・usvg・resvg は入れ子の深さだけ再帰し、スタックを使い切ると受け止められずに落ちるので、XML を読む前に生のバイト列で入れ子の深さを数えて 64 段で拒否し（2 MiB のスタックのデバッグのビルドで、重い形が 96 段まで動くことを測った）、参照（`<use>`・`url(#…)`・祖先から受け継ぐ fill・stroke・marker・CSS の規則）を展開した高さも 64 段で拒否する。循環参照（pattern の内容が受け継いだ fill で自分を描き直す、など。ファズで見つけた）も拒否する。CSS の規則は、要素名・`.class`・`#id` の単純なセレクタだけ該当する要素を決め、それより複雑なセレクタはどの要素にも該当しうるとみなす。見積もりは再帰せずにたどり、計算コスト（要素ごとの参照と辺の数の合計）は 2²⁴ まで。usvg はすべてのセレクタをすべての要素に照合し、子孫・`~` の結合子では祖先・兄弟をさかのぼって後戻りし（試す並びは、文書の深さ・兄弟の数から結合子の数だけ順に選ぶ組み合わせの数）、該当した規則と style 属性の宣言を宣言の数の 2 乗の計算コストで書き込むので、CSS のセレクタの数 × 要素の数と、これらの計算コストの合計（該当する要素の数は要素名・クラス・id ごとに数え、複雑なセレクタはすべての要素とする）をそれぞれ 2²⁷ までにする。セレクタの部分の数は 32 まで（simplecss は結合子の数だけ再帰する）。受け継ぐ参照は、受け継がないと分かっているもの（clip-path・mask・filter）のほかはすべて受け継ぐとみなす（`*fill` のような古い書き方の名前も usvg は fill として読む）。usvg は単位が objectBoundingBox の pattern・clipPath・mask と filter を、参照する要素ごとに内容ごと複製する（入れ子で指数に増える）ので、受け継いだ fill・stroke も使う図形ごとに数え、複製で作る要素の数を 2¹⁷ までにする。usvg は弧・円・楕円・角丸を半径に応じた数の曲線に変換する（半径 10³⁰ の弧 1 つで 6 秒を超えた）ので、図形の属性・style・CSS の宣言の数の絶対値は 10⁹ まで（色・id・参照・名前の中の数字は数として読まない）。
  **文字のレイアウトの上限**（M11 の検証 S1。`codec/svg_text.rs`）：usvg は文字のチャンク（位置を付けた文字から次の位置の前まで）ごとに文字数の 2 乗の計算コストをかけ（文字ごとにチャンクの先頭から位置を数え直す）、チャンクの span ごとにチャンクを丸ごと形にし直し、書体にない文字は集まりのすべての書体を調べる。ツリーを作る `usvg::Tree::from_str` は中止を見ない（M4 Max で 'a' の 1 つのチャンクが 8 万字で 15 秒、120 KB の SVG 1 件でサムネイルと解析のジョブが各 58 秒、ライブラリを閉じるのも待たされた）ので、usvg に入る前に拒否する。計算コストは M4 Max の release の時間（ns）を目安にした単位で数え、上限は 1 件 1 億（100 ms ほど）。XML のツリーから `<text>` ごとに：要素 8,192 ＋ 文字ごと（文字の組で、ラテン文字・ギリシャ文字・キリル文字・結合文字・句読点 2,560、記号・CJK・絵文字 20,480、そのほか（アラビア文字・インドの文字・向きを変える制御文字・まれな文字）40,960）＋ チャンクごとに 文字数 ×（3 × 文字数 ＋ バイト数 ÷ 2）＋ span の数 × 文字数 × チャンクのいちばん重い文字の組の係数（256・512・32,768）。チャンクは `<text>` の始まりと、x・y のリストの最初が素直な数の text・tspan の最初の文字（その節が空白だけなら分けない）で分け、textPath の前後・リストの 2 つめ以降では分けない（どれもチャンクを usvg より長く数える側）。textPath の中の文字は、参照する図形の区間の数（弧を含む path は数の数 × 16、円・楕円・矩形は 256）× 2,048 を足し、チャンクの 2 乗の走査をもう 1 回足す。これを `<use>` の展開・参照ごとの複製・marker の頂点ごとの複製と同じに掛けて合計する。フォントを選ぶ・代わりを探す計算コストは書体の数で決まるので、usvg の既定の選び方を呼ぶたびに残りの計算コストから引き（選ぶ 1 回 8,192 ＋ 書体名の数 × 書体の数 × 2、代わりを探す 1 回 書体の数 × 160 ＋ いちばん重いチャンクを形にし直すコスト。同じ文字・同じ使ったフォントの並びの結果は 1 つのツリーの中で保持して調べ直さない）、尽きたら選ばずにツリーを作り終え、`Limit` にする。係数は文字の種類ごとに測った最悪（文字ごと：ラテン文字 2.2 µs、「龘」18 µs、アラビア文字 32 µs、「﷽」35 µs。span × 文字：ラテン文字 205〜234 ns、和文・絵文字 352〜446 ns、アラビア文字 8.5 µs、左書きとアラビア文字を 1 文字ずつ交互にした向きの並び 29.5 µs。どの書体にもない文字を探す 1 回 118 µs（787 書体））。修正したあと、上限の近くで受け付けた形はどれも 1 件 92 ms 以下だった（ラテン文字の 1 つのチャンクは約 4,900 文字、和文の 1 つのチャンクは約 3,300 文字、100 文字ずつの text は合わせて約 2.5〜3 万字、1 文字ずつの span のチャンクは約 600 文字、和文の 10 文字のラベルは約 450 個、アラビア文字の 10 文字のラベルは約 130 個まで）。これを超える文字の多い SVG は `Limit` になり、サムネイルは failed、解析は `too_large` の failed になる。この範囲で受け入れる（M11 の検証のあとのユーザーの決定 20。上限を広げると、1 件の最悪の時間もその分伸びる）。textPath は文字ごとに path の区間をたどり、弧長を変形の拡大に応じた精度で求める（拡大の幾何平均が f32 であふれると精度が 0 になり、区間ごとに 2²⁰ 回分ける。10²¹ の拡大で曲線 4 つ・100 文字が 5 分を超えた）ので、textPath に至る変形の拡大の上限（transform・patternTransform・svg と symbol と pattern の viewBox の積を、`<use>` などの参照の先のいちばん大きいものに掛けたもの。viewBox を適用する表示の領域の大きさは、10⁹ と、文書の svg・use・pattern・symbol の幅・高さの単位つきの大きさ（in・cm・mm・pt・pc は 96 dpi の係数）のいちばん大きいもの。100% を超える割合（入れ子で掛け合わさる）・em・ex の幅・高さがあれば無限大。viewBox を持たない pattern は href の先から受け継ぐので、文書の pattern の viewBox の拡大のいちばん大きいもの。内容の単位が objectBoundingBox の pattern・clipPath・mask は無限大（mask の内容は、マスクする要素の外接矩形の大きさで並べ、外接矩形は中の変形で大きくできる）。読めない変形と CSS の transform は無限大。変形のリストは usvg（svgtypes）と同じ文法で読む：数は path と同じく符号・2 つ目の小数点・指数でも区切り（svgo などが出す `translate(10-5)`・`matrix(.5 0 0 .5-10-20)`・`translate(.5.5)`）、関数のあとはコンマ 1 つまで、svgtypes が読めない書き方（コンマで始まる・続く、指数や単位の残り、ほかの記号）は読めない変形。M11 の 2 回目の確認 S6：R1 の修正で、空白で分けて f64 にならない数を読めないとしたため、参照先の path にこの書き方の transform を持つふつうの textPath を拒否していた）を 10¹² で拒否し（10¹² では区間 1 万・1,000 文字で 9 ms）、marker の中の textPath は `Unsupported`。さらに、弧長の逆引き（kurbo の `inv_arclen`）は、精度 ÷ 区間の長さ が f64 の刻みに近づくと区間が縮まず、2⁻⁶³ を下回ると分ける回数の計算が折り返して、どちらも終わらない（検証のあとの確認 R1：参照先の path 自身の transform `scale(1e9) scale(1e9)`、許される祖先の拡大 10¹² と座標 10⁹、objectBoundingBox の mask、`1e9%` の入れ子の svg で、数百バイトの 1 文字の SVG が止まった）ので、精度の比の上限 12 × 拡大の上限 × 参照先の座標の上限（usvg の精度は 0.5 ÷ max(拡大, 1)、区間の長さは制御点の折れ線 ≤ 6 × 座標の上限）を 10¹⁴ で拒否する。参照先の座標の上限は、usvg と同じく参照先の図形自身の transform と transform-origin（平行移動を含む。祖先の変形は使わない）で写像したもの（1 より小さい拡大はそのまま使う。ただし usvg は合成の行列が f32 で「無効」（行の長さ √(a²+c²)・√(b²+d²) が 1.2 × 10⁻⁷ 以下か、値があふれる）な変形を変形なしに置き換えるので、拡大の上限の積が 1 未満で合成の行の長さが 10⁻⁶ 以下になりうる変形は、変形なしも含むよう拡大を 1 とみなす。S6 を修正するときに見つけた穴：`scale(1e-8)` の参照先と祖先の拡大 10¹¹・座標 10⁹ が見積もりを通り、弧長の逆引きで止まった）：path は絶対の命令の数の最大と相対の命令の数の和の和の 4 倍（弧・S の反射）、T が続けば (2 × 続く数 + 1) 倍（制御点が反射で遠くなる）、rect・circle・ellipse・line は長さの単位つきの和、polyline・polygon は数の最大の 2 倍、em・ex の長さは無限大。M4 Max の release で、比が 7×10¹⁶（尖った曲線）〜10¹⁸（なめらかな曲線）を超えると止まり、それより下では 1 曲線 0.5 ms 以下、比 10¹⁵ までなら区間 1,000・文字 3,000 でも時間は比によらなかった（文字のチャンクの 2 乗の計算コストで決まる）。上限 10¹⁴ は止まり始める比の 1/700 で、ふつうの textPath（Inkscape の mm と viewBox・Illustrator の matrix・地図の座標 10⁶ のラベル）は 10⁵〜10¹¹ ほど。textPath の参照先の区間の数は id ごとに 1 度だけ数える（多くの文字の節・多くの textPath が長い path を参照しても、見積もりの計算コストが積にならない）。ファズの対象 `decode_svg_text`（`testing::fuzz_svg_text`。文字の少ない小さなフォント 2 つを渡して、文字のレイアウト・代わりのフォント・見積もりの経路を通す。`decode_svg` はフォントを渡さないので通らない）。stable の変異（release、60 秒）で `svg_text` 約 2,826 万回・`svg` 約 1,239 万回回し、何も見つかっていない。
  描く前に、resvg の描き方に合わせてツリー（mask・clipPath・フィルタの feImage・文字の輪郭・pattern の内容も）をたどり、資源を見積もる（`check_render`。超えたら `Unsupported`）：(1) ルートからの道筋ごとに同時に生きる一時の画像の合計（層は 1 枚がキャンバスの 25 倍まで広がり入れ子の層は同時に生きる、mask と clip は層ごとに画像とマスク、フィルタはプリミティブの結果をすべて持つ、pattern のタイルは外側のタイルを持ったまま内容を描く）を絶対の予算 `max_value_bytes` まで、(2) 描く計算コスト（画素の数。図形の外接矩形と描く面の小さい方・層の合成・プリミティブごとの式：feMorphology は層の画素 × 半径の矩形、feTurbulence はオクターブの数、feConvolveMatrix は行列の大きさ、ぼかしは半径に比例。図形は、たどるたび（pattern・clipPath・mask の内容は参照ごと）に、点 × 20 ＋ 辺が覆う行 × 4（区間ごとの制御点の外接矩形の幅 ＋ 高さ × 次数 × 変形の拡大と、次数 × 描く面の高さ の小さい方。path ごとに 1 度だけ数える）、線は塗りの 4 倍と区間ごとの継ぎ目 8 点・線の太さの行、破線は 1 本 4 点と 2 つの端の行（長さの上限 × 破線の数 ÷ 周期。tiny-skia は 1 本の path に 100 万本まで））を 2³² とキャンバスの 64 倍の大きい方まで（resvg の描画は途中で止められないので、計算コストで時間を抑える）、(3) 変形のあとの座標が ±10⁸ 画素を超える図形を拒否する。文字の輪郭を 2 度目から描き直す分（pattern・clipPath・mask の中の文字を参照ごとに）は、文字のレイアウトの残りの計算コストから引き、尽きたら `Limit`（1 度描くコストは文字ごとの計算コストに入っている）。いずれも検証とファズで見つけた形（pattern のタイルの 209 GB の確保・半径 10³⁷ の楕円の遅い入力など）。点の重み（検証のあとの確認 R3）：M10 からは点を 1 単位で数えていたので、文字を userSpaceOnUse の pattern に入れて 2,000 回参照すると 12 秒、15,000 個の大きな曲線（9 万点）の pattern を 4 万回参照すると 13 分かかるものを受け付けていた。重みは M4 Max の release の時間（1 単位 ≈ 1 ns）に合わせた：小さな文字の輪郭は 1 点 21 ns（和文 32 ns）、タイルいっぱいの曲線は 1 行 2.8〜3.4 ns、細かい破線は 1 本 32 ns、太さ 8 の線は塗りの 5 倍。修正したあと、上限の近くで受け付けた形は、文字の pattern（'a' 4,000 文字 × 6 参照）82 ms・（'a' 400 文字 × 150 参照）97 ms・（「龘」1,000 文字 × 5 参照）92 ms、文字のない大きな曲線の pattern（1,200 参照）3.4 秒、細かい破線 70 本 0.97 秒で、文字は 1 件 100 ms ほど（決定 20）、文字のない形は 2³²（画素の層の合成で 8 秒ほど）の範囲に収まった。残る穴：多くの長い辺が交わる形は、tiny-skia が行ごとに辺を並べ替える計算コストが交わりの数で増えるので、行の数で数えるだけでは足りない（2048² に 30 万本の長い線で 3.2 秒、見積もりの約 5 倍）。
  **別のプロセスで読む**（M11 の決定 23。ADR-164。kura-core の `codec_ext::svg_worker`）：2 回目の確認で、見積もりをすり抜けて数十秒〜数時間止まる形が続けて見つかった（S1：回転を含む変形の下の太い線の外接矩形をツリーを作る段で求める、1.4 KB で 7 分。S2：stop の多いグラデーションの塗り、4,000 枚で外挿 3.6 時間。S3：同じ offset の stop の 2 乗、99 万個で 183 秒。S4：細かい破線の丸い端、37 本で 310 秒。S5：回転した pattern の塗り、102 秒。S7：オクターブの多い feTurbulence、18 秒）。ツリーを作る段（usvg）も描く段（resvg）も中止を見ないので、アプリ（サムネイル・解析・アニメのストリップ。M12 のエディタも）は、このデコーダを同じ識別子・段・再現の規約のまま `SvgWorkerDecoder` に差し替え（`install`。アプリと kura-devtools の `EngineFactory::codecs`）、形も値も呼ぶたびにアプリ自身を `--kura-svg-worker` 付きで起動した子に要求する。子は Tauri を始めずに、同じ固定の段のデコーダ（`kura_mac::pinned_options()` のシステムのフォント）で読んで応答を書いて終わる。値・識別子・バージョン・`DecodeStamp` はプロセスの中と同じ（手元の 1,439 件と確認のケースで、値のダイジェスト・記録・エラーの言葉がすべて一致）。やり取りは子の標準入力・標準出力の決まった形（バージョン付き・ビルドのフラグ付き・長さ付き・上限付き。親は応答を信用せず、見出しを `Limits` で確認し、内容の長さが見出しから決まる長さと等しいことを確認してから、届いた範囲だけタイルに組む。子は要求を長さどおりに読んだら応答し、標準入力の EOF を待たない）。時間の上限は形 2 秒・値 10 秒で、超えたら子をグループごと SIGKILL して `Limit`（「SVG を読むのに時間がかかりすぎます」。サムネイルは ImageIO へ回さずに種類の画像、解析は `too_large`）、監視の中止でも止めて `Canceled`、子が落ちた・壊れた応答は `Decode`。**実行ファイルとビルド**（M11 の 3 回目の確認 W2）：ワーカーの実行ファイルは起動のたびに求める（アプリと kura-devtools は kura-mac の `current_executable`。`proc_pidpath` で、動いているアプリを移す・改名しても今の場所を返す）。要求と応答の先頭に、やり取りのバージョンとは別に親と子のビルド識別子（`build_stamp`：SVG のデコーダの識別子・kura-core と kura-engine のバージョン・ビルドの種類（debug・release）・CPU・フォントの有無と総称の書体。フォントの数は、数えるのにシステムのフォントを開いて読む必要があるので入れない）を入れ、子は違えば要求の後ろを読まずに専用のエラーを返し、親は応答のマジックナンバー・バージョン・ビルド識別子で照合する。起動できない・実行ファイルが分からない・別のビルド（ワーカーでないものの応答を含む）は、アイテムのせいではない一時的なエラー（`EngineError::CodecMissing`。`tool` が「SVG を読むワーカー（理由）」。`is_unavailable`。子の応答からは作れない）にし、サムネイル・解析のジョブはそのアイテムを失敗にせず（`pending`・`stale` のまま）、その回のほかの結果を書いてジョブを失敗にして止める（次にジョブが投入されたときにやり直す）。同じビルドの別のコピーに置き換えたもの（バージョンも設定も同じ）は見分けない。**起動のロック**（W1）：子の起動はプロセスで 1 つのロック（`tools::spawn`）の中で行う（macOS の std はパイプを作ってから FD_CLOEXEC を付けるまでに隙間があり、そこで同時に起動した兄弟の子がパイプの端を受け継ぐと、ふつうの SVG の子が EOF を待ち続けて時間切れになった。120 秒・16 スレッド・遅い子 6 本の stress で 6.8 万回に 2 回、修正したあとは 120 秒を 2 回で 11.2 万回に 0 回。ロックの影響で、この stress で読めた回数は 2 分で 5.4〜5.8 万回に減ったが、SVG だけのサムネイルのジョブは 130 件/秒で変わらない）。親が落ちた・終わったときも、子は要求に書いた時間の上限に 2 秒を足したら自分で終わる（止まる SVG を読み続ける子を残さない）。子の数は同時の呼び出しの数まで。子のメモリは予算の外なので、入力の大きさ（16 MiB。親が先に拒否する）と上の見積もりを前段として残し、予算の見積もり（`work_bytes`）はプロセスの中のデコーダのものを使う（親が受け取る値の 1 倍）。**確保の上限**（ADR-164 (4)）：子の確保の総量に、エンジンの見積もりから段ごとに決めた上限を付ける。子の確保器（kura-mac の `ReturningAllocator`。テストのワーカー `kura-svg-worker` は `System` を包んだもの）が目印（kura-core の `svg_worker::AllocMeter`）を持って `serve` に渡し、ワーカーだけが数え始める（アプリの本体では確保ごとにフラグを 1 度読むだけ）。数えるのは数え始めてからの確保の総量（解放した部分を引き、16 バイトに切り上げる。取り直しはコピーするあいだ新旧の両方）で、上限を超える確保は拒否する（ヌルを返す）。上限は、要求を読んだら 64 MiB ＋ 入力 × 32（前段の見積もり）、ツリーを作る前に 64 MiB ＋ 実体を展開した文字数 × 32 ＋ use・marker を展開した要素の数 × 2 KiB、値を読むときは描く前にキャンバス × 3（tiny-skia の画像・乗算を戻した行・値のタイル）＋ 描く前の見積もりの一時の画像（層・mask・clip・フィルタ・pattern のタイルの同時に持ついちばん大きい合計）＋ 128 MiB ＋ 入力 × 64 を、それぞれそのときの量に足したもの。ツリーを作る前と描く前の見積もりは、デコーダの見積もりの API（`svg::PlanHook`。`Plan::Tree`・`Plan::Render`。値には効かない）で受け取る。拒否された子は Rust の確保の失敗で abort するか（親は標準エラーの「memory allocation of … failed」で見分ける）、`try_reserve` などのエラーを返し（子は拒否した確保があれば `Decode` に変換する）、親はどちらも `Decode`（「SVG を読むのにメモリを使いすぎます」。`is_memory_limit`）にする（サムネイルはほかの `Decode` と同じく ImageIO へ回し、ImageIO の経路は SVG のサムネイルを作れないので種類の画像になる。解析は読めないものとして失敗）。確保器が数えていないワーカー（各 main で目印を渡し忘れたなど）は、上限なしでは読まずに内部エラーを返す。係数は、受け付ける正しい重い形の実測（`kura-devtools bench svg-worker --memory`：プロセスの中で同じデコーダ・同じ目印で数える）に余裕を見た値：ツリーは 1 要素 0.5〜1.1 KB（marker の複製・塗りの rect・objectBoundingBox のグラデーションをコピーする use）、前段は文字 1 バイトあたり最大 16（小さな rect が 15 MB）、線の外接矩形を求める一時の外形で 1 本の太い線が 1 バイトあたり 15、描く段の一時は丸い継ぎ目の太い線 1 本（80 万区間）で入力 1 バイトあたり 76・丸い端の点線は 1 個 1.5 KB。上限に対する割合は、手元の 1,439 件が前段 4%・ツリー 3%・描く段 26%、16000² の値が描く段 95%（キャンバス 3 枚の 3,072 MB。上限は一時の画像 35 MB と下駄を足した 3,242 MB）、地図風の線 30 万区間が 10〜18%、要素の多いツリー（小さな rect・path 15 MB、34〜68 万要素）が前段 41〜43%・ツリー 25〜30%、use の展開（100 図形のアイコン × 3,600。145 KB でツリー 250〜370 MB）が 31〜45%、丸い端の点線 10 万個の 1 本が描く段 90%、丸い継ぎ目の太い線 1 本が 70%。これを超える形（丸い端の点線は、キャンバスが小さければ 1 本 9 万個ほどまで）は、プロセスの中では読めてもワーカーでは `Decode` になる。実測（M4 Max・release）：子の起動は 1 回 約 5 ms（アプリと同じ枠組みを読み込むため。フォントなしの `kura-svg-worker` は 2 ms）、ふつうの SVG 1 件は形と値で 2 回起動して p50 11.7 ms・p95 19.9 ms・最大 78 ms（プロセスの中は p50 0.23 ms・最大 63 ms）、サムネイルのジョブ（SVG だけの 1,084 件）は 127 件/秒（プロセスの中は 745 件/秒。見積もりの形を 1 件ずつの読み取りが多い）。上限を決めた実測：受け付ける重い形の形は 16 MiB の地図風で 0.24 秒、文字の上限の近くで 0.05 秒、値は地図風の線 30 万区間で 4.5 秒（コアの数の 16 件を同時に描くと 6.8 秒）、16000×16000（値 1 GiB）を描いて送るまで 2.7 秒。通しの確認（`kura-devtools import`）で、S1〜S5・S7 の 12 件のうち 11 件がサムネイル・解析とも時間で失敗になり（S4 の 1 本は 8.8 秒で描けた）、ジョブは先へ進み（サムネイル 43 件 42 秒・解析 81 秒）、ジョブの途中でライブラリを閉じるのは 14〜83 ms だった（プロセスの中では S の形 1 件で数分〜数時間待たされた）。確保の上限で、確認の形のうち見積もりを通って確保が膨らむものは時間より先に止まる（子の最大の常駐。前は時間で止めるまで）：S1 の 40 区間が 0.2 秒・58 MB（前は 2.5 GB）、S1 の 2 区間が 0.14 秒・39 MB、S2 の 4,000 枚が 0.08 秒・458 MB（前は 4.9 GB）、S4 の破線（1 本 100 万本）が 0.04 秒・48 MB（前は 1 本が 8.8 秒・1.27 GB で描け、37 本は時間で止めた）。ほかの S2・S3・S5・S7 は時間の上限で止まる（子は 210 MB 以下）。残ること：子のメモリは予算の外で、同時に読む子の数だけ重なる（1 つの子は上の上限まで。見積もりを通る最大の入力・キャンバスでは数 GB になりうる）。

### 9.6 段 6 の音声のコーデックの規約

詳しい規約は各コーデックのソースの冒頭（`crates/kura-engine/src/codec/{aiff,flac,mp3,lossy,symph,pcm}.rs`）に書き、ここは要点だけ。どれも形（`shape`）と内容（`decode`）が必ず一致するように、長さはデコードせずに決める。形がちょうどの長さ（`Exact`）の形式は、デコードした長さが違えば壊れたファイル、上限（`AtMost`。MP3・AAC）の形式は、上限を超えれば壊れたファイルで、短いものは短く読む。

- **AIFF・AIFF-C**（自作）：AIFF の整数と、AIFF-C の `NONE`・`twos`・`in24`・`in32`・`raw `・`fl32`・`fl64`・`sowt`（16 ビットと、バイトの順によらない 8 ビット）。ほかの圧縮は `Unsupported`（次の段へ）。チャンクの数は 65,536 まで（WAV も同じ。小さなチャンクを並べたファイルの走査で止まらないように）、次のチャンクが今の位置なら seek しない（`BufReader` のバッファを捨てない）。フレーム数は SSND の長さで決め、COMM の numSampleFrames は使わない（CoreAudio・ffmpeg・libsndfile と同じ。ADR-148）。80 ビットのサンプルレートは整数だけで最も近い整数（偶数への丸め）に読む。INST の sustainLoop をループ点にし、その 2 つのマーカーはマーカーの一覧から除く。NAME・AUTH・`(c) `・ANNO をタグに。メタデータの数と大きさは WAV と同じ予算。書き出しは整数を AIFF、浮動小数（32 ビット）を AIFF-C の fl32 に。タグは読み取りと同じ形（4,096 バイトまで文字の境目で切り詰め、NUL まで、前後の空白なし）にして書く（書いて読み直したものが同じになるように。FLAC も 4,096 バイトに切り詰める）。
- **FLAC**：読みは自作（`codec/flac_read.rs`。RFC 9639。M16 段 1 で symphonia 0.6.1 から替えた。値は仕様で 1 つに決まるので識別子 `flac-symphonia-dec/1` のまま。ADR-216）。STREAMINFO の MD5（自作の `codec/md5.rs`）を照合する。長さは STREAMINFO の総フレーム数（0 ならフレームの長さの和）で、違えば壊れたファイル（MD5 も照合するので、途中で切れた FLAC は読まない）。受け付ける範囲は symphonia に合わせた（先頭が `fLaC` でない・LPC のずらしが負なら `Unsupported`、STREAMINFO とフレームのヘッダの照合、Vorbis コメントからタグにする規則。細部は `flac_read.rs` の冒頭）。違うのは次の形だけ：(1) あとにフレームが続く壊れたフレーム・フレームのあいだの余分なデータは壊れたファイルにする（symphonia はそのフレームを通知なしに捨て、総フレーム数も MD5 もない FLAC では短い音声として読んでいた。最後のフレームが途中で切れた形は symphonia と同じく捨てて読む）。(2) 総フレーム数があれば最後のフレームのあとの余分なデータ（ID3v1 など）は読み飛ばす（symphonia は拒否していた）。(3) 32 ビットのステレオの差のチャンネル（33 ビット）を正しく読む（symphonia が正しく読めた差 0 の定数などの形は同じ値）。照合のテスト（`flac_read.rs` の `same_values_as_symphonia_*` ほか）が、フィクスチャ・自作の書き出しの出力・仕様のブランチを乱数で通した正しい FLAC 3,000 本（CRC-16 の前の余分なバイトを含む）・それらを壊したもので、symphonia が読めたものは同じ値（ストリーミングで読む経路も同じサンプル）であることを、デバッグと release（symphonia が i32 のあふれで折り返す値）の両方で確認する。速さは 5 分のステレオ 16 ビットで symphonia 0.173 秒・自作 0.189 秒（MD5 込み。M4 Max）。書きは自作（`flac-kura-enc/1`。ADR-148）：8・16・24 ビット、1〜8 チャンネル、4,096 フレームの固定ブロック、サブフレームは定数・生・固定の予測子 0〜4 から最小のもの（wasted bits を含む）、残差は分割ライス（次数 0〜8）、ステレオは 4 通りの組から最小、STREAMINFO の MD5、タグかループ点があれば VORBIS_COMMENT（vendor "kura"）にタグと LOOPSTART・LOOPLENGTH。どれも整数だけで決まるので、すべてのターゲットで同じバイト列。フレームは並列に作って番号の順に並べる。LPC は使わない（フィクスチャの掃引で元の 44%。flac 1.5.0 の `-0` は 49%、`-8` は 33%。LPC を足すならエンコーダのバージョンを上げる）。空の音声は `Unsupported`（総フレーム数 0 は「不明」の意味で読み直せない。flac も空の入力は書かない）。出力は `flac -t`・metaflac・ffprobe で読め、サンプルが元と一致することを確認した。
- **Ogg Vorbis**：読みは自作（`ogg-vorbis-kura-dec/1`。M16 段 2。ADR-217）。Ogg のリーダーは `codec/ogg_read.rs`（RFC 3533。パケット・グラニュール・フラグは libogg と同じ。CRC の合わないページ・番号の飛び・続きのフラグの食い違い・途中で切れたパケットは `Decode`、連結は `Unsupported` で次の段へ、Theora などとの多重化は最初の Vorbis だけ）。Vorbis は `codec/vorbis/dec/`：libvorbis 1.3.7（aoTuV b6.03 に同梱。書き出しの照合用の C と同じソース）の bitwise.c の読み・info.c・codebook.c・sharedbook.c の decode・floor0.c・lsp.c・floor1.c・res0.c・mapping0.c の inverse・mdct.c の `mdct_backward`・block.c と synthesis.c の合成を、書き出しと同じ規則（§9.7 の 12 か条）で移した。正しさの基準は照合用の C（`crates/vorbis-tables/oracle/tools/oracle_dec.c`。libogg と libvorbis で `decoder_example` と同じストリームに読む）と、出した PCM がビット単位で一致すること（`KURA_VORBIS_ORACLE` のときの `codec::vorbis::dec::tests::bit_exact_against_the_c_decoder`。Vorbis のフィクスチャと、自作の書き出しの 8 レート × 1・2・3・6・8 チャンネル × 品質 −1・0・5・10 × 4 種の音の 160 本）。始まりと終わりの切り取りは `vorbis_synthesis_blockin` のグラニュールの扱いのまま（libvorbis の切り取りは出す前のブロックの範囲だけ）。長さは値を作らずに `blockin` の位置の計算を回して数える（数えるときは codebook の復号の表・floor と residue の look を作らない）。音声のパケットが読めない（音声のフラグでない・mode が正しくない）ものは `Decode`（C の `decoder_example` はスキップする）、長さ 0 のパケットは C と同じくスキップする。チャンネルは Vorbis の `i` を kura の `ORDER[n − 1][i]` 番目に（前の symphonia と同じ）、9 チャンネル以上は `Unsupported`。タグは段 1 の FLAC と同じ規則。codebook の表（setup の長さ・量子化の値と、使う項目ぶんの復号の表。libvorbis と同じく使わない項目の表は作らない）の量を setup を読みながら足し（ADR-218）、`min(max_value_bytes, 256 MiB)` を超えれば確保の前に `Unsupported`（ordered の codebook は数十ビットで 2^24 − 1 項目を宣言でき、C は長さの表をそのまま確保する）。リーダーが持つ量の見積もり（`codec::held::ogg`）も同じ式で、setup の表は形を読む間も、復号の表はストリーミングで読む間だけに数える。切り取る前の長さの和（デコードする量）も上限で確認する。前の symphonia（`/3`）とは、フィクスチャで長さ・タグが同じ、値の差が 1e-4 未満。libvorbis と同じく、値のない codebook を floor 0 が使う setup などは拒否する（上限の試験の細工のフィクスチャ `ogg-vorbis-granule-trim.ogg` も拒否する）。
- **ALAC（m4a）**：読みは自作（M16 段 3。ADR-219）。MP4 のリーダーは `codec/mp4_read.rs`、ALAC のビット列は `codec/alac_read.rs`、デコーダの API は `codec/alac.rs`。識別子 `m4a-alac-symphonia-dec/1` を変えないので、symphonia 0.6.1（`IsoMp4Reader`・`AlacDecoder`）が読めた正しいファイルでは同じトラック・パケット・長さ・cookie・文字列のタグ・元の形式を出す：ボックスは symphonia の読み方（残り 8 バイト未満と親を越える子は通知なしに捨てる）、最上段は ftyp と moov を読んだあとの最初の mdat・moof で止まり（ftyp・moov がなければ `Unsupported`）、トラックは moov の trak の順にコーデックが NULL でない音声の最初のもの（ALAC でなければ `Unsupported` で AAC のデコーダへ）、ALAC は音声の見本の直下の `alac` の子（`wave` の中は見ない）、レートとチャンネルは cookie の値、トラックの終わりは stts の数、長さは stts の delta（編集リスト・iTunSMPB は適用しない）、断片（moof）も読み（trak と trex は添字で対応、base は tfhd の base_data_offset か moof の先頭、tfdt は見ない）、タグは最後のバージョン（moov/udta の最後の meta の ilst、なければ最上段の meta）の 7 つのキー（`©nam`・`©ART`・`©alb`・`©cmt`・`©day`・`©gen`・`cprt`）の UTF-8（型 1・4）と UTF-16（型 2・5。BOM で向き）。ALAC のビット列も symphonia の振る舞い（チャンネルの並び：7 は L R C LFE Cs Ls Rs、8 は L R C LFE Lc Rc Ls Rs、order 31 も 1 次の積分のあとに予測を回す、mode 15 でも order 0 なら何もしない、係数は i32、END がなくても・CPE が入りきらなくてもエラーにしない、frame_length は 65,536 まで）で、symphonia が折り返さない算術（予測の差・係数の適応・ステレオの戻し）もアプリ（release）の symphonia と同じく折り返す。前と違うのは（ADR-219 (3)）：stts と stsz のサンプルの数の食い違い・大きさ 0 のサンプル（trun の既定の大きさ 0 を含む）・ファイルの外のサンプル・サンプルのある moof のあとに mdat がないまま終わる形・選んだトラックの必須のボックス（mvhd・tkhd・mdia・mdhd・hdlr・minf・stbl とその表）がない形は `Decode`、非圧縮の大きさに 1 MiB を足した大きさを超えるパケット（作業領域の見積もりの外。正しいエンコーダは書かない）は `Limit`、chunk・trun の位置が前のサンプルの終わりより前（symphonia は前の終わりから続けて読んだ）・1 つの moof に同じトラックの traf が 2 つ以上（symphonia は最後のものだけ）・trex の track_id が trak と違う（symphonia はほかのトラックを混ぜた）形は `Unsupported`（次の段が正しく読む）。逆に、ほかのトラック（チャプター・カバー）の表のエラー・使わないタグの項目のエラー・ftyp の主ブランドの非 ASCII・mvhd のバージョン・大きさ 0 の最上段の mdat・stz2 では止めない（symphonia は開けなかった）。照合は dev 依存に残した symphonia と、afconvert・ffmpeg のフィクスチャ 9 つ（16・20・24・32 ビット、1・2・6・8 チャンネル、断片、日本語のタグ）・乱数で作った正しい m4a 300 本・壊したもの 1,500 本・構造のある乱数のパケット 4,000 本で行う（`codec::alac::tests`・`codec::alac_read::tests`）。速さは 5 分のステレオ 16 ビットで symphonia 0.35 秒・自作 0.30 秒。MP4 の中の AAC も M16 段 4 からこのリーダーで読む（下の AAC-LC。トラックは `Want::Aac` で選び、esds の objectTypeIndication 0x40・0x66・0x67 と最後の DecoderSpecificInfo を AudioSpecificConfig に、iTunSMPB の自由形式のタグ（`----`）も読む）
- **AAC-LC（m4a・ADTS）**：読みは自作（`m4a-aac-kura-dec/1`・`aac-adts-kura-dec/1`。M16 段 4。ADR-220・ADR-221）。`codec/aac/`：ADTS のリーダー（`adts.rs`。前の symphonia と同じく、ヘッダごとに同期の語まで 1 バイトずつ探し、終わりまでに見つからなければストリームの終わり（末尾の ID3v1・APEv2・0 の詰め物を読まずに終わる）。ファイルの先頭の ID3v2 は大きさでスキップする。最初のヘッダが見つからない・最後のフレームが切れたものは `Decode`、途中で形式・配置が変われば `Decode`（symphonia は最初の形のまま読んだ）、1 つのフレームに raw_data_block が 2 つ以上なら `Unsupported`）、m4a は段 3 の MP4 のリーダー（esds に AudioSpecificConfig がなければ `Unsupported`）。AudioSpecificConfig は object type 2（LC）・1,024 フレーム・channel_configuration 1〜7 だけを読み、HE-AAC の明示のフラグ・960 フレーム・dependsOnCoreCoder・PCE で決める配置（0）は `Unsupported`（次の段へ）。raw_data_block の要素（SCE・CPE・LFE。DSE と PCE は読み飛ばし、FIL の SBR の拡張は `Unsupported`、CCE・gain control も `Unsupported`）を配置の要素の並び（ISO の表 1.19）と照合し（合わない並び（2 チャンネルに SCE が 2 つ・要素が足りないなど）は、ほかの並べ方で読める次の段へ `Unsupported`）、kura の並び（WAV のチャンネルのフラグの順）に置く。長さ 0 の section は構文どおり受け付け（前の symphonia と同じく 1 つの窓の組に 64 まで）、壊れた入力で範囲を外れた intensity の位置・雑音のエネルギーは ffmpeg と同じ範囲（−155〜100・−100〜155）に収める（倍率を有限に）。7 は SCE（FC）・CPE（Lc・Rc → FLC・FRC）・CPE（L・R → FL・FR）・CPE（Ls・Rs → BL・BR）・LFE で、AudioToolbox の読みと同じ（ffmpeg 9.0.2 は最初の CPE を FL・FR、2 つ目を SL・SR に置く）。逆量子化・PNS・M/S・intensity・TNS・窓（サイン・KBD）・逆 MDCT（DCT-IV を M/2 点の複素 FFT で）は ISO のとおりで、三角関数・ベッセル関数・x^(4/3)・2^(x/4) の表は作るときに `crate::math` で求める（平方根は std）。PNS の雑音は ChaCha8（ADR-220 (3)。決まったシードでストリームの先頭から。バンドごとに乱数のバイト b を 2b − 255 にし、2 乗の和（整数でちょうど）でバンドのエネルギーに合わせる。CPE で M/S のフラグのあるバンドが両方とも雑音なら同じ並び）。形・切り取り・長さは前の symphonia のリーダーと同じ（priming は iTunSMPB か elst の最初の空でない編集で切り、ADTS は切らない。形は上限 `AtMost`。帯域の中の SBR のフラグは、形を決めるときに先頭の 16 パケットで探し、読むときは見つけた箇所で拒否する）。m4a のサンプルはチャンネルあたり 8 KiB まで（超えれば `Limit`。AAC のフレームは 1 チャンネル 768 バイトまで）。照合（ADR-221）：ffmpeg 9.0.2・afconvert のフィクスチャ（モノラル・3〜7.1 チャンネルを足した）とコーパス 115 本（3 種の音 × 8〜96 kHz × 24〜256 kbps、モノラル・ADTS・VBR）で、PNS のないものはチャンネルごとに 118 dB 以上（ほとんど 135 dB。f32 の丸めの差）・長さはちょうど同じ。PNS のあるものは、試験だけの ffmpeg と同じ雑音にすれば ffmpeg の読み取り（16 ビットの参照の丸め、f32 とは 135.8 dB）と一致し、ChaCha8 の雑音は 1 kHz ごとのバンドのエネルギーが 0.53 dB 以内。前の symphonia（`/2`）とは、symphonia と同じ雑音で 132.7 dB。速さは 5 分のステレオで symphonia 0.118 秒・自作 0.100 秒。
- **MP3**（nanomp3 `=0.2.0`、`alloc` だけ）：minimp3 とビット一致の純 Rust で、libm を使わないので値を再現できる（`reproducible()` は真）。layer 3 の MPEG-1・2・2.5 だけで、最初のフレームが layer 1・2（.mp3 の拡張子の MP2 など）なら `Unsupported`（nanomp3 は layer 1・2 の feature を入れないと、サンプルを出さずにエラーにもしない）。長さは開くときに決め、形はその上限（`AtMost`）：見つかったフレーム（`nanomp3::frames`）のサンプルの数の和（内容から出うる長さ）と、Xing・Info（LAME・Lavc）のタグの値（エンコーダの遅延と詰め物を切った長さ。nanomp3 はこのとき走査しない）の小さいほう。タグのフレームの数が 0（途中で止まった ffmpeg の出力の形）なら長さは分からないものとして全部読み、タグがなければ nanomp3 の全体の走査の値。最後の完全なフレームの終わりまでを読むので、途中で切れたファイルは短く読む（nanomp3 は切れた最後のフレームや末尾のゴミを「形式が変わった」エラーにする）。free format（ビットレート 0）は、`nanomp3::frames` が最後の 2 フレームを見つけられないので切らず、上限にその部分を足す。途中でチャンネルの数・レートが変わるものは読まない。ID3 のタグは読まない。
- **symphonia**（部品のクレートを `=0.6.1`、既定の feature なし。M16 段 2・4 からは Vorbis・AAC の旧バージョンのリーダーだけで、段 10 で外した（ADR-227）。この項と下の細目は外す前の記述）：Probe を通さず、形式の表でリーダーとデコーダを選ぶ。ファイルは `max_value_bytes` まで読み込んでから渡し、リーダーは `read` のたびに、パケットごとにも中止を確認する。壊れたパケットはスキップせずエラーにする。
  - **Vorbis・AAC**：段 6 では、デコーダの中で std の超越関数が表を作るので値を再現できず、`reproducible()` を偽にしてアンカーを作る扱いだった。段 9 で超越関数を libm に差し替えたコピーにして、再現できるようにした（識別子を上げた。§9.8・ADR-153）。以下は段 6 のときの記述：編集するときはアンカーを作る（§9.4）。FLAC・ALAC は整数だけで再現できる。m4a は内容で再現の可否が違うので ALAC 用と AAC 用のデコーダを分け、扱わない内容は `Unsupported` で次へ回す。
  - 長さ：ALAC・Vorbis はパケットの長さ（遅延・詰め物を除いた数）の和を `Exact` にする（Vorbis は最後のグラニュールで切る）。デコードした長さが形と違えば（長いときも）壊れたファイル。AAC は priming を自前で切る：iTunSMPB（Apple）があればその priming と長さ、なければ MP4 の elst（ffmpeg）の最初の空でない編集、どちらもなければ切らない（ADTS は常に切らない）。切るときは、切る前の長さ（パケットの長さの和）まで読んでから切る（編集リストが内容の後ろを大きく切るファイルも読む）。形は上限（`AtMost`。切り取りの長さは、内容から出うる長さで抑える）。
  - デコードする量：パケットの長さを数えるとき、切り取る前の長さ（`dur` と前後の切り取り。デコーダが実際に作る量）の和も `max_audio_frames`・`max_value_bytes` で確認する（Ogg のページのグラニュールで長さを 0 近くまで詰めると、形は小さいまま大量のパケットのデコードを通せてしまう。検証で見つけた。2,000 パケット・4 KB のファイルで確認する）。
  - HE-AAC：AudioSpecificConfig の明示のフラグ（オブジェクトの種類 5・29、GASpecificConfig のあとの同期の拡張 0x2B7・種類 5・sbrPresentFlag = 1）があれば `Unsupported`（symphonia は半分のレートで読んでしまう。次の段の AudioToolbox・ffmpeg へ）。ffmpeg は SBR がないことを同期の拡張（sbrPresentFlag = 0）で明示するので、フラグまで読む。帯域の中だけの暗黙の SBR（HE-AAC の ADTS、ASC にフラグのない m4a）は、段 9 から symphonia-codec-aac のコピーが fill 要素の SBR の拡張（EXT_SBR_DATA・EXT_SBR_DATA_CRC）を見つけたかを通知し（`sbr_seen()`）、形を決めるときは先頭の 16 パケットをデコードして、読むときは読み終わりにもう一度聞いて、見つかれば `Unsupported` で後の段（AudioToolbox・ffmpeg）へ回す（LC の値は変わらない）。16 パケットより後で初めて SBR が出るものは、形は固定の段（LC）が返し、読みは後の段になる。
  - Vorbis：デコーダを作る前に、setup ヘッダの codebook ごとに symphonia が確保する大きさ（VQ の表、項目ごとの配列、探索表）を見積もり、合計が `min(max_value_bytes, 256 MiB)` を超えれば `Unsupported`。探索表は B = clamp(最長, 4, 8) ビットずつ読むブロックのツリーで、symphonia は完全なツリーでなければ表を作る前に拒否するので、深さ d = kB のブロックの数はちょうど 2^d − Σ_{長さ ≤ d} 数 · 2^(d − 長さ)（`Vec` の伸びを見込んで 1 要素 16 バイト）。検証で、長さ 17 の符号語 131,072 個の codebook（約 20 バイト）1 つで 143 MB、8 つ（約 300 バイトの Ogg）で 1 GB を確保させられると分かったので、表まで数えるようにした（そのファイルは今は確保の前に拒否し、ピークのメモリは 2.5 MB。乱数の形 9,000 個・codebook 1〜255 個の形 1,500 個で、見積もりが symphonia の実際の確保を下回らないことを確認した）。floor0 の表・residue の作業領域・DSP の固定の確保（symphonia の上限で、最大でおよそ 14 MiB）は予算の外。Ogg の中の Opus は `Unsupported`（次の段へ）。
  - タグ：Vorbis コメント（FLAC・Ogg）と MP4 の iTunes のタグから title・artist・album・comment・date・genre・copyright、FLAC・Ogg のほかのキーは `vorbis:<KEY>` のまま運ぶ（FLAC に書き戻せる）。ALAC の元のビット数は magic cookie から読む。
- 他のツールで作ったフィクスチャ（sox・flac・lame・afconvert・ffmpeg・libvorbis）で照合した（`tests/fixtures.rs`、作り方は fixtures/README.md）：FLAC・ALAC・AIFF は元とちょうど同じ値、MP3・AAC・Vorbis は他のデコーダ（ffmpeg・afconvert・lewton）と長さがちょうど同じで、信号と誤差の比が 3.4×10⁸ 以上（参照の 16 ビットの丸めの大きさ。ffmpeg が書いた PNS のある AAC は雑音の並びの範囲だけ下がるので 3×10⁴ 以上。多チャンネルの AAC は 24 ビットの参照とチャンネルごとに 10¹⁰ 以上）。MP3 の free format は ffmpeg が読めないので LAME のデコーダと照合する。

### 9.7 段 7 の Ogg Vorbis の書き出しの規約

詳しい規約は `crates/kura-engine/src/codec/vorbis/mod.rs`（全体の地図・移植の規則・ブロックをまたぐ状態の表）、各ファイルの冒頭（どの C の関数・行を移したか）、`codec/ogg.rs`（ページ）に書き、ここは要点だけ（ADR-149）。

- **作り方**：aoTuV b6.03（libvorbis 1.3.7 が土台。crates.io の `aotuv_lancer_vorbis_sys` 0.1.6 に入っている C）のエンコーダの流れと表を Rust に移した（`ogg-vorbis-kura-enc/1`、`Tier::Pinned`）。aoTuV の独自の機能（M1〜M9・12 帯域の envelope・aoTuV の ATH と hypot）はすべて移し、**前増幅（`pre_amplitude`。音量を変える）だけを除く**。ビットレートの管理（bitrate.c の管理のブランチ）と SSE のブランチは移さない（品質の VBR だけ）。表（テンプレート 18 個・codebook 598 冊・窓・ATH・マスク・aoTuV の M3・M7・M9 の表など）は `crates/vorbis-tables`（BSD-3-Clause。C のヘッダから `gen/` のツールで作ってコミットし、入力の C と生成物を SHA-256 で凍結）に置く。
- **正しさの基準**：前増幅だけを切った aoTuV の C を、FMA なし（`-ffp-contract=off`）・符号付き整数のあふれを 2 の補数で折り返す（`-fwrapv`）・SSE なし・超越関数を `libm =0.2.16` に差し替え・入力を一度に渡す形で組んだ「照合用のエンコーダ」（`crates/vorbis-tables/oracle/`。組み方は README。C のコピーはコミットせず、crates.io のソースに差分を適用して組む）と、識別・setup・すべての音声パケット・グラニュールがビット単位で一致する（コメントは vendor とタグが違うので除く）。照合のテストは `KURA_VORBIS_ORACLE=<組んだ場所>` のときだけ回る（`codec::vorbis` の回るテスト 136 件のうち 53 件。ffmpeg で長さを確認する 1 件は `KURA_FFMPEG` も要る）。音声パケットを照合する範囲は、9 レート × 1・2・3・6・8 チャンネル × q −1・0・3・5・10、4・5・7 チャンネルとテンプレートの境のレートで 8 件、端の長さ、数秒の入力、NaN が途中に出る入力、aoTuV の衝撃の入力、極端な振幅（1e9〜`f32::MAX`）24 件、区間とスレッドの組、モジュールごとの中間値と導出の表。setup とヘッダは q −1〜10 のすべてで照合する（q 1・2・4・6〜9 の音声パケットは作業の記録で 312 本を照合した）。aarch64 の kura と x86_64 の kura（Rosetta）のどちらでも一致する。C の符号付き整数のあふれ（サンプルの絶対値がおよそ 1e9 を超えると residue の量子化で起きる）は未定義動作で、`-fwrapv` なしの `-O2` は `-O0` と違う出力を出すので、照合の基準は `-fwrapv` で定める（移植は wrapping の演算で移植する）。float → int の範囲の外の変換は C では未定義のままで、aarch64 の飽和（Rust の `as` と同じ）に頼っている。
- **移植の規則**（mod.rs の 12 か条）：C の型（float → f32・double → f64・int → i32・long → i64）、暗黙の型変換、演算の順をそのまま移植する。FMA（`mul_add`・`fma`）を使わない（モジュールのテスト `no_fused_multiply_add` が `vorbis/` のすべてのファイルと `ogg.rs` を読み、コメントとリテラルを除いたコードで呼び出しを探す）。超越関数は `math` だけで、使うのは初期化（表・窓・Bark）だけ。todB はビットの式、`rint` は `round_ties_even`、C の `max`・`min` マクロは比較の形のまま、aoTuV の部分的な選択ソート（`ssort`）はそのまま移植する。C が範囲の外を読む箇所（`noiseoff[j][17]`、M7 の短い窓の `spectral[n]`）は、結果に効かないか設定のテンプレートでは届かないことを確認して、読まない形にした。
- **範囲と設定**：1〜8 チャンネル、8,000〜192,000 Hz、2³⁰ − 2¹⁶ フレームまで（C の `int` の作業長があふれない範囲。48 kHz で約 6 時間）。`can_encode` はこの 3 つ（長さは形の最大）を見て、範囲の外は次の段へ回す。2 チャンネルは stereo のテンプレート（coupling・residue 2）、ほかは uncoupled（residue 1。5.1 の専用のテンプレートは使わない）。設定は `quality`（整数 −1〜10、既定 5。libvorbis の品質は `q / 10`）。元の品質から推定した値を渡すのは kura-core（M12 以降）。
- **入力**：WAV の並びの planes を Vorbis I §4.3.9 の並び（symphonia の `map_vorbis_channel` と同じ表）に変換して渡す。NaN は 0、±∞ は ±1 にする（NaN のビットの形がターゲットで違い、todB がビットを値にするため）。1 を超える有限の値はそのまま。全体を一度に渡す（`vorbis_analysis_buffer(N)`・`wrote(N)`・`wrote(0)`）ので、1,024 フレームずつ渡す libvorbis の使い方とは、最初の外挿と envelope の先読みの差で最初の数ブロックの窓の長短が変わり、そのあとのブロックの位置がずれることがある（同じ入力なら常に同じバイト列）。
- **コメント**：vendor は `kura`。項目は LOOPSTART・LOOPLENGTH（`start < end ≤ 長さ` のときだけ）、`ENCODER=ogg-vorbis-kura-enc/1`、タグ（`common::vorbis_comments_for`。名前の重なりを除く。§9.2）の順。元の `ENCODER`（`vorbis:ENCODER`）は運ばない（RPG ツクール MV/MZ は LOOPLENGTH の次の項目の長さの下位バイトまで数字として読みうるので、決まった ENCODER を番兵にする）。コメントのパケットが 16 MiB 以上なら `Unsupported`（段 7 のときのリーダー、symphonia の Ogg のリーダーが読めたパケットの大きさ。書くバイト列の規約なので変えない）。
- **Ogg のページ**（`codec/ogg.rs`。凍結。変えるとエンコーダのバージョンを上げる）：1 ページ目は識別ヘッダだけ（BOS・グラニュール 0）、コメントと setup は 2 ページ目から（setup で閉じる）、最初の音声パケットだけのページ（グラニュール 0）、「長いブロックで次が短い」パケットの直後では閉じない、本体が 4,096 バイト以上になったパケットで閉じる、最後の音声パケットだけの最後のページ（直前のパケットが「長・次は短」ならその 2 つ）に EOS、各ページのグラニュールはそこで終わる最後のパケットの窓の中心（最後のページは総フレーム数）。音声が 1 ページだけのストリームは lewton・ffmpeg が末尾を切らず（最初の音声パケットだけのページはそのため）、「長・次は短」の直後で閉じたページは lewton が数え誤る（そのため閉じない）。最後の音声パケットだけの最後のページは、検証で外しても長さが変わらなかったが、規則を単純に保つために凍結した。lewton の `OggStreamReader` は、最後が「長・次は短」のあとの短いブロックで終わる形で末尾を切りきれないことがある（192 kHz・8 チャンネル・q10 の正弦 1,000 フレームを 1,152 と読む。lewton の数え方の不具合で、ページの切り方では避けられない。symphonia・ffmpeg・libvorbis は正しい）。シリアル番号は `BLAKE3("kura-ogg-serial-v1" ‖ 値のダイジェスト ‖ 設定の正規の JSON)` の先頭 4 バイト（乱数・時刻を使わない）。空の音声も書く（libvorbis と同じく短いブロックの 1 パケット）。
- **並列と速さ**：ブロックの計画（envelope。直列）→ 区間（2²¹ サンプルぶんのブロック）ごとに、aoTuV の窓の状態（直列）→ 窓・MDCT・FFT（`par_blocks`）→ ampmax・M5 の lowcomp・M3 の lastmdct（直列）→ 心理モデル・floor・residue・パケット（`par_blocks`。M3 の tempmdct を前から引き継ぐ続いた衝撃のブロックは 1 つの処理の中で順に）。結果はスレッド数・区間の大きさによらない（照合とテストで確認する）。中止は、PCM の確保の前、入力のコピーの 2¹⁷ フレームごと、前の外挿（処理ごとと 2¹⁷ サンプルごと）、envelope の探索の 2,048 歩ごと、計画 32 個ごと、ブロックの解析のブロックごと、シリアル番号のダイジェストの前後と 16,384 サンプルごと、Ogg の多重化の 512 パケットごとに確認する（48 kHz・ステレオで、最初から要求した中止は 1 ms 未満で戻り、確認の間隔の最大は PCM の確保で 30 分なら約 35 ms、3 時間なら約 0.2 秒）。3 分の 44.1 kHz ステレオの q5 で 0.27〜0.30 秒、1 スレッドで 1.45〜1.56 秒（`vorbis_bench_three_minutes_stereo`、16 コア。測るたびの揺れ）。26 kHz 以上で衝撃の多い入力（クリックの列など）は、続いた衝撃のブロックが 1 つの処理になるので段 3 がほぼ直列になる（10 分のステレオで約 9 秒。負荷のある機械で測った）。メモリは、書き出しのあいだ入力全体の f32 のコピー（C の `vorbis_analysis_buffer`。値と同じ大きさ）を持ち、ピークは値の約 2.1〜2.8 倍（44.1 kHz ステレオ 3 分で値 64 MB に対して 168 MB）。段 10 のメモリの予算（§12.10）で、エンコーダごとの倍率として扱う（§9.9）。
- **ストリーミングで書く**（M13 段 3。`codec/vorbis/stream.rs`。ADR-175）：生産者を後ろ向きに 1 回（窓を後ろから流し、Vorbis の並びにして修正したサンプルを窓の中も後ろから `block::PreLpc` に足す。前の外挿の自己相関で、ずれごとに一度に渡す形の `preextrapolate_aut` と同じ順に f64 で足すのでビット単位で同じ。同じ回で生産者のダイジェストが全体を覆い、シリアル番号を作る）、前向きに 1 回流す（`vorbis_analysis_buffer` → 書く → `vorbis_analysis_wrote_streaming`（前の外挿を呼ばない）。先頭の 16 サンプルがそろったら全体の自己相関で `preextrapolate_apply`、計画を追加できるだけ追加し、`segment_blocks` 個ごとに `BlockAnalyzer`（`analyze_blocks` の区間をまたぐ状態を出したもの。一度に渡す形も回す）でパケットにして `StreamMux`（`page_plan` の規則を最大 3 パケットの先読みで適用する）へ。読み終えた pcm（`pcm_origin` より前）と envelope のフラグを落とす。終わりに `wrote(0)`：末尾の外挿は一度に渡す形と同じく入力の先頭からの位置（`pcm_base + eofflag`）で数える）。一度に渡す形のバイト列と同じことを、レート・チャンネル・品質・長さ・窓の切り方・区間の大きさを変えて照合（`stream_tests::streamed_equals_one_shot`）、照合の C ともビット一致する（`oracle_streamed_matches_c`。10 分の一致は `#[ignore]`）。作業領域は 32 MiB ＋ 窓 2 つ ＋ 8 MiB で長さによらない（60 分の 48 kHz ステレオ q5 の保存は release で約 24 秒）。
- **品質と互換**（数字は ADR-149）：同じ q で、素の aoTuV b6.03（vorbis_rs）とビットレート・NMR が中央値でほぼ同じ（違いは入力の渡し方と前増幅の範囲だけ）。kura の出力 1,200 本（1・2・3・6・8 チャンネル × 8・22.05・44.1・48・96・192 kHz × q −1・3・5・10 × 長さ 0〜数秒）を symphonia・lewton・ffmpeg・libvorbis（sox）で読み、長さはすべて元とちょうど同じ。検証では、端の長さ 405 本（1〜8 チャンネル・8〜192 kHz）と約 33 万本の掃引も、symphonia と lewton の `OggStreamReader` で長さが元どおりだった（上の lewton の例外を除く）。チャンネルの並びは 1〜8 チャンネルで symphonia・ffmpeg（WAV の並びで出す）と lewton・sox（Vorbis の並びで出す）が期待どおり。品質の記録のツールは `kura-devtools vorbis-quality`（合成の音と手元の音で、ビットレート・帯域・NMR・LSD・長さを測る。ViSQOL・Zimtohrli は作業の環境だけで使い、リポジトリには入れない）。
- **symphonia の Vorbis の修正**：symphonia-codec-vorbis 0.6.1 は residue 0/1 を 2 チャンネル以上で読むとき、チャンネルの分類を次のチャンネルの範囲まで書いてしまい、1 チャンネルあたりの partition の数が分類の codebook の次元の倍数でない uncoupled の 3〜8 チャンネル（aoTuV b6.03 の q5、Xiph 1.3.7 の q3 など。品質（テンプレート）で起きたり起きなかったりする）を誤って読む。1 行を修正したコピーを `third_party/symphonia-codec-vorbis/`（MPL-2.0 のまま公開。`KURA.md` に変更・理由・確認したこと）に置き、ワークスペース（と `fuzz/`）の `[patch.crates-io]` で使う。読む値が変わったので識別子を `ogg-vorbis-symphonia-dec/2` にした（公開前で、再現を保証しないデコーダの作り直しはアンカーから読むので、旧バージョンの `/1` は残さない）。上流で直ったバージョンが出たらコピーをやめる。 段 9 で、さらに超越関数を libm に差し替えて値を再現できるようにし、識別子を `ogg-vorbis-symphonia-dec/3` に上げた（§9.8）。M16 段 10 でコピーごと外した（上流への報告の案文は、コミット 5bddc59 の `third_party/symphonia-codec-vorbis/KURA.md`。ADR-227）。
- **dev 依存**：lewton `=0.10.2`（読み直しの照合だけ。E28（`tests/ogg_vorbis.rs`）と `codec::vorbis::encoder` の照合のテスト。aoTuV で作った 3・5 チャンネルのフィクスチャは、lewton の出力を保存した参照と照合する（`tests/fixtures.rs`））。
- **Godot**：Godot 4 は libvorbis で読む。LOOPSTART・LOOPLENGTH は読まず、ループは取り込みの設定の `loop`・`loop_offset`（秒）で決め、ファイルの終わりからループする。つなぎ目なしにループさせるには、ループの終わりで切ったファイルに `loop_offset` を `(LOOPSTART + 0.5) / rate` 秒にする（Godot は秒をサンプルに切り捨てで直すため。Godot の再生を再現したシミュレーションで確認した）。M15 の持ち出しで使う。ユーザーが Godot 4.7.2 で確認した結果：44.1 kHz ステレオの BGM（q0・q5・q10）と 48 kHz モノラルの効果音（0.3 秒・300 フレーム）は取り込め、再生でき、`loop_offset` を (LOOPSTART + 0.5) / rate 秒にしたループもつなぎ目に問題がなかった。長さ 0 の音声だけは、エラーを出さずに取り込めなかった（kura は libvorbis と同じく長さ 0 も書く。Godot 向けの持ち出しでどう扱うかは M15 で決める）。

### 9.8 段 9 の macOS と外部ツールの規約

詳しい規約は `crates/kura-engine/src/codec/{platform,caps,anchor,recorded}.rs`、`crates/kura-mac/src/codec/`・`swift/Sources/KuraMac/Codec/`・`swift/Sources/KuraMacC/include/kura_mac_ffi.h`、`crates/kura-core/src/codec_ext/ffmpeg/` の冒頭に書き、ここは要点だけ（ADR-153）。

- **段の組み立て**：固定の段 → Platform（kura-mac が `add_decoder`・`add_encoder` で足す。AAC のライターは能力（AAC-LC のエンコーダと選べるビットレートの表）があるときだけ）→ External（kura-core の ffmpeg の段。見つからなければ足さない）。既定でないライターは `CodecSet::encode_bytes_with(識別子, …)`（能力の表の `WriteCap.codec` をそのまま渡す。`encode_bytes` と同じ確認を通り、その識別子がその形を書けなければ次へ回さず `Unsupported`）で選ぶ。アプリのコーデックセットは `kura_mac::full_codec_set(opts, 一時ファイルの保存場所)`。固定の段でないのに `reproducible()` が真のコーデックは足せない（`Internal`）。
- **trait に足したもの**：`Decoder::env`・`Encoder::env`（`CodecEnv { tool, version, components }`：OS のバージョンと build・ImageIO・AudioToolbox、ffmpeg と libav* のバージョン・LAME のバージョン・使ったデコーダ・指紋など）、`Encoder::reproducible`（既定は固定の段だけ）、`Decoder::shape_file`・`decode_file`（ファイルのパスで読む API。既定は開いてリーダーに渡す。ffmpeg が上書きする）、`Decoder::shape_monitored`・`shape_file_monitored`（中止を見ながら形を返す。`CodecSet` が値を読む前に呼ぶ。既定は `shape`・`shape_file`。形を決めるのに 1 回デコードして数える ffmpeg が上書きし、コピー・ffprobe・枠の待ち・数えるデコードのどこでも中止が効く）、`Encoder::writes_format`。`DecodeStamp`・`EncodedStamp` に `env` を、`EncodedStamp` に `reproducible`（R2。真なら書かない）を足した（ないとき・真のときは書かないので、段 8 までの記録とゴールデンは変わらない）。`DecodeStamp`・`EncodedStamp` は保存のために読み直せる（未知の項目は拒否する。`EncodedStamp` は `reproducible` がなければ真、`env` がなければ空として読む。固定の段の JSON は段 8 と同じ）。third_party の 4 つのコピーは `KURA_PATCHED` を持ち、kura-engine が参照するので、`[patch.crates-io]` が外れて上流のクレートが組まれると組み立てが失敗する。
- **Platform のインターフェース（kura-engine の `codec::platform`。OS を知らない）**：画像（`ImageBackend`：開く → 形（大きさ・画素の形式・アルファがストレートかプレマルチプライドか・向き・フレーム数・ICC・HDR か）→ バンドごとに Rust の領域へ書く）、音声（開く → 形（レート・チャンネル・長さ）→ チャンクごとに planar f32 へ書く）、AAC の書き出しの backend。adapter が `Decoder`・`Encoder` を実装し、上限で確保の前に拒否する・バンドとチャンクの合間で中止・アルファのストレートへの戻し（8 ビットは ⌊(2·c·255 + a)/(2a)⌋。vImage と 8 ビットの全 65,536 組で一致）・EXIF の向き（kura の `orient`）・形と内容の照合を Rust の整数の式で行う。状態の番号は 0〜6（OK・Unsupported・Failed・Canceled・Invalid・Mismatch・Limit。Swift と同じ値）。Linux でもダミーの backend でこの adapter を試す。
- **FFI**（ADR-37 の改訂）：C の型と不透明なハンドルだけで、2 段の呼び出し（Swift が開いて形を返す → Rust が上限を確認して `try_reserve_exact` で確保 → Swift がそこへ書く）。Swift は Rust の領域を呼び出しのあいだだけ使い、保持しない（例外：音声の読み取りの入力のバイト列は、Swift がハンドルの寿命のあいだ読み、Rust は close まで落とさない）。エラーは状態の番号と、Rust が渡す 512 バイトの文言のバッファ。中止は Rust がバンドの合間で `Monitor` を見て、Swift の中のループには C のコールバックを渡す。ABI のバージョン（1）と構造体の大きさを起動時に照合する。`kura_mac_ffi.h` が全 18 関数のプロトタイプまで含めて正本で、Swift の `@_cdecl` の型は `FfiCheck.swift` がコンパイル時に、Rust の `extern "C"` の宣言・構造体・番号は `abi.rs` のテストがヘッダの文字列と照合する。Platform のコーデックの unsafe は kura-mac の `bridge.rs` だけ（kura-engine は `forbid` のまま。kura-mac のサムネイル・Finder・撮影の FFI は段 9 より前からのもの）。Swift の側は `!`・`try!`・`as!`・あふれる演算・確認しない変換を使わない。Swift の trap・Apple のライブラリの中のクラッシュは受け止められず、アプリごと落ちる（同じプロセスで動かすのはユーザーの決定。サムネイルと同じ）。ImageIO・VideoToolbox の中で展開が戻らないこともある（壊れた HEIC。Apple 側の不具合で sips も止まる）ので、展開は専用のスレッドで行い、時間切れ（20 秒 ＋ 0.25 秒 × ⌈画素 / 10⁶⌉。上限の 2²⁸ 画素で 87.25 秒）を過ぎたら、スレッドとハンドルを見捨てて `Decode` を返す。待つあいだも 20 ms ごとに中止を確認し、要求されたら見捨てて `Canceled`。見捨てたハンドルは閉じない（戻ればスレッドの中で閉じる）。戻っていないスレッドが 4 本に達したら、Platform の画像の段を `Unsupported` にする（呼ぶ前に確認するだけなので、同時に呼ぶと超えることがある）。サムネイルの経路（`kura_image_thumbnails`）は今も止まりうる（取り込みの段で扱う）。
- **ImageIO**（`imageio-dec/1`）：HEIC・HEIF・AVIF（`public.heics`・`public.avis` のシーケンスはフレームの列、ほかは主画像 1 枚）、TIFF・BMP、固定の段が拒否した CMYK の JPEG・ZIP の PSD。全体を 1 回だけ展開し（HEIC はバンドごとに切り抜いて読むと値が変わる）、展開できたかは取り出したデータが NULL でないことで確認する（ImageIO は切れた・壊れた入力でも成功を返し、16 ビットの PSD は展開できないまま成功を返す）。色空間はそのまま、ImageIO の色空間の ICC を運ぶ（CMYK・Lab だけ sRGB に変換して sRGB の ICC）。浮動小数・HDR は `Unsupported`。EXIF は運ばない（ImageIO に生の EXIF を返す API がない。HEIF の Exif 項目を読むのは後の段）。形（`shape`）は開くだけで展開しない（`CGImageSourceCreateImageAtIndex` の `CGImage` の属性。画素の形式のアルファは `alphaInfo` から）ので、kura-core の解析はこれを HEIC・HEIF の見出しとして使い、アルファを持つものだけを読む（M11 の決定 15。12MP の HEIC で 1 件 0.6 ms ほど。入力は全体を読むが、うち 0.15 ms）。静止画の PNG を ImageIO で読んだ値は png クレートと画素でビット一致する（リポジトリのテストで 81 例：生成した 9 形式 × 4 つの大きさの 36 例と ICC・向きの 1 例、コーパスの 44 例（1/2/4 ビット・グレーと RGB と 16 ビットの tRNS・tRNS なしのパレット・インターレース・gAMA・cHRM・sRGB・sBIT・壊れた ICC・P3 の ICC）。有効な ICC は同じバイト列）。パレットの BMP・TIFF の 5 例は、パレットから作った値と照合する。16 ビットのプレマルチプライドは、vImage の戻しが kura の式と 1 違う組が、すべての (c, a)（0 ≤ c ≤ a ≤ 65535・a ≥ 1、約 21.5 億）のうち 7,357（約 29 万に 1。a ≥ 28,549 にだけ出る）あるので、戻しは Rust の式で行う（8 ビットは全組で同じ）。メモリは値の約 3 倍を見込む。
- **AudioToolbox の読み取り**（`audiotoolbox-dec/1`）：メモリから `AudioFileOpenWithCallbacks` と `ExtAudioFile` で f32 に。m4a・aac は `aac `・`aach`・`aacp`、ogg・opus は `opus`、wav・aiff は PCM と ima4・ulaw・alaw・MS ADPCM・IMA（DVI）ADPCM。priming を切った長さ。3 チャンネル以上は配置が kura の並び（WAV の既定のマスク）と同じときだけ読む。AudioToolbox の Ogg Vorbis は先頭を 128 フレーム余分に切るので使わない。HE-AAC は同じ Mac でも実行ごとに値が揺れる（最大 4.8×10⁻⁷）ので、アンカーが前提。docs の以前の「AVFoundation」は、AVAssetReader が HE-AAC の長さを揺らしたので AudioToolbox にした。
- **AAC の書き出し**（`aac-audiotoolbox-enc/1`）：`ExtAudioFile` で m4a をメモリに。LC だけ、1〜6 チャンネル（7・8 は AAC の配置と kura の並びが合わないので書かない）、8〜48 kHz、既定 256 kbps（CBR・ABR・VBR を選べる）。`ClientChannelLayout` を必ず指定する（しないと 5.1 の後ろの右が LFE に入って消える）。iTunSMPB（priming 2,112）を書き、1・2 チャンネルは段 6 の読み取り（固定の段）でちょうどの長さとずれ 0 に戻る（3〜6 チャンネルは固定の段が読まないので、AudioToolbox の読み取りでちょうどの長さに戻ることを確認する）。Apple が書く時刻は 0 に書き換える。同じプロセスなら同じバイト列だが、保証しない（R2 は偽）。
- **ストリーミングで書く**（M13 段 3）：AAC は窓を 4,096 フレームずつ（値を書くときと同じ区切り。窓の切り方によらない）直して backend に渡し、出力は今どおり backend のメモリ（`aac_max_output` まで。Swift は open で上限まで確保する。kura-mac の API は変えない）。AudioToolbox は呼び出しの経路によって最後のパケットのバイト列が変わることがある（同じ経路なら同じ。R2 は保証しない）。MP3（ffmpeg）は `run_binary` の `feed`（呼び出し側のスレッド）の中で生産者を流し、修正してインターリーブした f32 を標準入力へ書く。出力は今どおり一時ファイルからコピーする。生産者のエラーは ffmpeg の失敗に見せずに返す。
- **ffmpeg の段**（kura-core。External。アンカー）：読み取りは前の段が拒否した音声だけ（`opus-ffmpeg-dec/1`・`ogg-ffmpeg-dec/1`（Opus・FLAC・Speex）・`wav-ffmpeg-dec/1`・`aiff-ffmpeg-dec/1`（圧縮の WAV・AIFF）・`m4a-ffmpeg-dec/1`・`aac-ffmpeg-dec/1`・`mp3-ffmpeg-dec/1`（layer 1・2））。入力は `file:<絶対パス>` で渡し（mp4 の moov が後ろにあるものを読むため）、分離器とデコーダを強制して `-format_whitelist`・`-codec_whitelist` で同じ名前だけを許し、`-protocol_whitelist` は、読み取りは入力 `file`・出力 `pipe`、MP3 の書き出しは入力 `pipe`（標準入力の f32le）・出力 `file`（一時ファイル）。読み取りの出力は `pcm_f32le` の WAV を標準出力へ。標準エラーの `[error]` 以上の行は失敗にする（ffmpeg は壊れた Ogg でも終了コード 0 で短く出す）。ffprobe で形を確認してから 1 回デコードして数え、形は `Exact`。Opus は libopus を優先する。MP3 の書き出し（`mp3-ffmpeg-enc/1`）は一時ファイルに書く（パイプでは Xing・LAME のフレームが書かれず gapless の長さが失われる）。FFmpeg 9.1 の `mp3enc.c` は MPEG-2・MPEG-2.5（32 kHz 未満、1 フレーム 576 サンプル）で複数パケットにまたがる `AV_PKT_DATA_SKIP_SAMPLES` の 2 パケット目以降を落とし、`enc_delay` を本来の `576` でなく `47`（529 サンプル不足）と書く不具合がある（上流 `c31a781412` で導入、`master` の `b0b86104e1` で修正済み、`release/9.1` 未反映）ため、一時ファイルからコピーする際に先頭フレーム（MPEG-2/2.5 Layer III・CRC なし・`flags == 0x0F`・`Lavf`・`delay == 47`・`padding >= 529`・`tag_frames × 576 − 47 − padding == 入力長 + 529`）が一致するときだけ `enc_delay` を `+529` 補い、LAME Info Tag 仕様・FFmpeg `mp3dec.c` 準拠で先頭フレーム内の `tag_crc` 直前までの CRC-16/ANSI-LE を再計算して修正する（正常な ffmpeg の出力には触れない）。既定は CBR 192 kbps（そのバージョンで選べなければ 192 以下の最大：MPEG-2 は 160、MPEG-2.5 は 64）、VBR は品質 0〜9（既定 2）、ID3 は書かない（ユーザーの決定）、1・2 チャンネル。`-ar`・`-ch_layout` を明示し（ないと通知なしに変換される）、サンプルは NaN → 0・±∞ → ±1・±1 に切り詰めてから渡す（LAME は NaN で abort する）。検出（コーデックセットを作るときに 1 回。実行ファイルの大きさ・更新日時が変わったら次の読み書きの前に検出し直す）は ffmpeg・ffprobe それぞれの最初の問い合わせ（`-version`）を 30 秒、残りの問い合わせを 5 秒で打ち切る（macOS が新しく入れた・上げた実行ファイルの初回の起動を検査する待ちを最初の問い合わせで吸収する。利用者の決定。ADR-242）。応答しなければ ffmpeg の段を足さない。検出し直しで応答しなければ、段は残したままその読み書きを `CodecMissing` にし、次の読み書きでまた検出し直す。起動は環境変数を消し（`PATH=/usr/bin:/bin`・`LC_ALL=C` だけ）、新しいプロセスグループで（`tools::run_binary`）、監視が中止・無出力・時間切れ・出力の上限でグループに TERM、2 秒後に KILL（1 回だけ。回収したあとに pgid が使い回されても、ほかのプロセスに送らないように。`kill` を起動できなかったときだけ、次の刻みで送り直す）する。標準出力の読み取り側が受け手に渡すのを待っている間と受け手が区切りを処理している間は無出力に数えない（受け手の遅さはツールの無出力ではない）。子が終わったあとも中止・時間切れを見続け、グループの外に出た子孫がパイプを持って残るときは、止めたあとならすぐ（その理由のエラー）、止めていなければ子が終わってから 2 秒で KILL、さらに 2 秒で（`Stopped::Lingering`）、パイプを読むスレッドを見捨てて戻る。パイプに触るのは見捨てられるスレッドだけ。一時ファイル（入力のコピー・MP3 の出力）は作業フォルダに、プロセスで 1 つの通し番号の名前で、ないことを確認して作る（`create_new`。同じ作業フォルダの組が 2 つあっても、ほかのプロセスの残りがあっても、切り詰めたり消したりしない）。引数は `crates/kura-core/goldens-ffmpeg-args/`（追記だけ）に凍結し、引数を変えたらバージョンを上げる（External のバイト列と値は凍結しない）。実物のテストは ffmpeg があるときだけ回る（`KURA_FFMPEG_DIR`・`KURA_FFMPEG_REQUIRED=1`。CI の macOS の job は Homebrew の ffmpeg を入れて必ず回し、Linux の job は回さない）。ffmpeg は同じ名前のコメントを `;` でつなぎ、MP2・ADPCM の長さは ffmpeg が出したままになる（固定の段と扱いが違う）。
- **symphonia の Vorbis・AAC を再現できるように**（ユーザーの決定。ADR-153）：symphonia-core（IMDCT・FFT の表）・symphonia-codec-aac（窓・TNS・逆量子化とスケールファクターの表・pulse）・symphonia-codec-vorbis（窓・floor 0・`float32_unpack`）のコピーを `third_party/` に置いて std の超越関数を `libm =0.2.16` に差し替え（f32 の関数は f64 にして libm の f64 の関数で求めて f32 に丸める）、symphonia-codec-vorbis と symphonia-format-ogg の `lookup1_values` を libvorbis と同じく整数で求めるようにした。識別子は `ogg-vorbis-symphonia-dec/3`・`m4a-aac-symphonia-dec/2`・`aac-adts-symphonia-dec/2`（公開前なので旧バージョンは残さない）、`reproducible()` は真、デコーダのゴールデンに値を凍結した。aarch64 と x86_64 でビット単位で同じ値（壊れた入力で NaN が出るときも、NaN を 1 つのビット列にそろえる）。AAC の pulse と Vorbis の floor 0 の差し替えは、値のゴールデンで照合していない（そのフィクスチャがない。ソースの走査だけが守る）。自作の Ogg Vorbis のコーデックのゴールデンの読み直しの行（`/2` で値を持たない 35 行）は書き換えず、`/3` で形だけを照合し、`/3` で読み直した値は新しい名前の行（`<名前>-dec3`）で凍結した。floor 0 の Vorbis は実ファイルで照合していない。M16 で Vorbis・AAC の読み取りを自作に替え、段 10 でこのコピーと `/3`・`/2` を外した（`RETIRED_DECODERS`。ADR-227）。
- **テスト**：kura-mac（手元の /verify と、手動で起動する全部の CI の macOS）で ImageIO と png のビット一致、AAC を段 6 の読み取りで読み直してちょうどの長さ・ずれ 0、3〜6 チャンネルの並び（段の順に任せても、形も読みも AudioToolbox が応答する）、壊れた入力・上限が展開の前に効く・中止・8 スレッドの同時の呼び出し・ABI の照合。kura-engine でダミーの backend の adapter、能力の表、E29（`tests/e29.rs`）とアンカー（`tests/anchor.rs`。実際の SVG・Vorbis・AAC の値とランダムな 200 値の往復、凍結したバージョン 1 のアンカー、崩したアンカー、上限）、アンカーのコーデックのゴールデン（`anchor-kura-dec@1.jsonl`）。kura-core で ffmpeg の引数のゴールデンと、ffmpeg があるときの実物のテスト。ファズの対象 `decode_anchor`。
- **アンカーのゴールデン**：`anchor-kura-dec@1.jsonl` はその場のライターで書いて読むので、値の作り方を守るだけ。決まったバイト列から読めることは、凍結したアンカー `fixtures/anchor-v1-*`（17 本：9 つの画素の形式・パレット・ICC と EXIF のある・ない・シート・16 ビットと 8 ビットのフレームの列・ステレオとモノラルと 6 チャンネルの WAV）が守る。kura-mac のフィクスチャ（`crates/kura-mac/fixtures/`）も追記だけの検査の対象。
- **後の段に回したもの**：HEIF の EXIF、RAW、HDR、ゲインマップ・プレマルチプライドの HEIF のアルファ（ImageIO が通知なしに捨てる）、アンカーの保存への結線（M12）、RF64（4 GiB を超える WAV）、ffmpeg のタグの表をエンジンの表と共有すること、Opus の書き出し。

### 9.9 段 10 のコーデックの作業領域

メモリの予算（§12.10）の見積もりのため、`Decoder::work_bytes(format, shape)` と `Encoder::work_bytes(format, shape, opts)` を足した。読む・書く間に、値のほかに使う作業領域（バイト）を形から返す。値は変えない。書き出し先に渡すバイト列は含めない（`CodecSet::encode_bytes` の `Vec` は、見積もりが値の 1 倍まで別に数える）。既定は値の 1 倍（展開した行・平面や、行を詰めたコピーを 1 つ持つとみなす。分からないものは多めに見積もる側に倒す）。`CodecSet::decode_work_bytes` は、読む途中で次の段へ回りうるので、その形式を読むデコーダの最大を返す（`encode_work_bytes` は選ぶエンコーダのもの）。ファイル全体をメモリに読んで持つデコーダのために、`Decoder::file_work_bytes(format, shape, len)`（呼び出し側がファイルの長さ `len` を知っているときの見積もり。既定は長さを見ない `work_bytes`）と `CodecSet::decode_file_work_bytes`（その最大）も足した。見積もり（§12.10）は、`EstimateSpec` に読む入力のファイルの長さ（`lens`。`EstimateSpec::input_len(入力, 長さ)` で決める）があればこちらを使う。

| 読み書き | 見積もり（値のほか） | 段 10 の実測（M4 Max・release。`/usr/bin/time -l` の peak memory footprint から入力・出力の値を引いた量） |
|---|---|---|
| 既定 | 値の 1 倍 | PNG の読み（値 3 MiB）：読む段の量（値を含む）が 7.2 MiB で、見積もり 6.0 MiB を値によらない分（約 1.2 MiB）だけ上回る |
| JPEG の読み | 値の 3 倍（プログレッシブは全成分の係数を持ったまま行に書く。ベースラインは形からは見分けられないので同じ） | 24MP：ベースライン 70 MiB（1.0 倍）・プログレッシブ 208 MiB（3.0 倍）。ベースラインは約 2 倍の見積もり過大 |
| ImageIO の読み | 値の 2 倍（全体を 1 回で展開し、行を値にコピーする。§9.8 の「値の約 3 倍（値を含む）」） | — |
| PNG の書き | 1 フレームのバンドと 3 行 ＋ 圧縮器（窓・表・記号。high は 1 ブロックの候補）＋ チャンクに書くのを待つ圧縮したバイト（`png_write::work_bytes`。M16 段 7 から。値の大きさによらず、幅に比例する量と定まった範囲だけ。ICC を圧縮したコピーなどのメタデータは形からわからないので数えない（前も同じ）） | 4096² の乱数の Rgba8：`fast` 2.6 MB・`balanced` 2.5 MB・`high` 4.6 MB（見積もりは 6.6・6.9・21 MB。前の png クレートは `balanced` 131 MiB（値の 2.0 倍）・`fast` 219 MiB（3.4 倍）） |
| JPEG の書き | 画素あたり「行のコピー（Gray8 は 1・Rgb8 は 3・ほかは 4）＋ 2 × 成分」バイト。プログレッシブは ＋ 3 × 成分 | 24MP の写真らしい合成・q90：ベースライン 77 MiB（1.1 倍。見積もり 3 倍）・プログレッシブ 282 MiB（4.1 倍。見積もり 6 倍） |
| Ogg Vorbis の書き | 値の 1.8 倍 ＋ 8 MiB（入力全体の f32 のコピーと区間ごとの作業。8 MiB は短い音声で比例の部分を超えた量から置いた） | 3 分の 44.1 kHz ステレオ・q5：92 MiB（1.5 倍） |
| アンカーの書き・読み直し | 値の 1 倍（読み直した値。画像・フレームの列はバンドごと、音声はチャンクごとにストリーミングで書く）。画像・フレームの列は `fast` の PNG の書きの作業領域（上の行。M16 段 7 から）と比べて大きいほう | — |
| aseprite の読み | ファイル全体（`file_work_bytes` は長さ。長さを渡さない `work_bytes` は値の大きさとみなす）＋ 持っておく展開したセル・タイルセット（値の大きさまで）＋ RGBA のキャンバス 5 枚（合成のキャンバス・展開中のセル 1 つ・タイルマップとタイルセット・別に合成するグループの入れ子 2 段）。展開したセルは、後のフレームのリンクが指すものだけを、それを描く最後のフレームまで持つ（リンクのないセルは 1 度しか描かない）。合計は値の大きさ（と `max_value_bytes`）まで持ち、超過分は持たずに使うたびに展開し直す（値は同じ） | 3 スレッド。読む段（値を含む）の数え上げの確保のピーク／footprint と、長さを渡した見積もり（値 ＋ 作業領域）、MiB：512²・16 層・1 フレーム 16.7／18.5（21.7）、同・4 フレーム・リンクあり 23.8／26.1（27.7）、1024²・32 層・1 フレーム 125.9／129.7（145.9）、256²・20 層・50 フレーム 243.3／243.6（256.6） |

- 操作の作業領域（`Op::work_bytes`。§7.1）の実測（同じ計測方法）：2048² の乱数を 256 色・誤差拡散に減色 381 MiB（見積もり 512 MiB）、Lanczos3 4096² → 2048²（16 スレッド）20 MiB（見積もり 17 MiB）、`audio.gain`（3 分ステレオ）32 MiB（見積もり 30 MiB）。Lanczos3 と gain で見積もりが実測を 2〜3 MiB 下回るのは、プールのスレッドの立ち上げなど、操作によらないものと見ている（推測）。
  - 塗りつぶし（`paint.actions`。§7.1）は、1px の市松を中央から 8 連結で塗る最悪の形で測った（3 スレッド。入力は予算の外 `Source::Held`。描く段の数え上げの確保のピーク／peak memory footprint から描かない子を引いた量と、見積もりのピーク、MiB）：4096² の Gray8 100.8／76.9（116.8）、4096² の Rgba8 100.8／125.1（164.8）、8192² の Gray8 400.9／315.5（464.9）。ふつうの形（4096² の Gray8 を 4 連結で塗る 64px の市松）は footprint 6.2 MiB で、見積もり（116.8 MiB）が大きく出る（待ち行列の上限を確保しても、触れるページが少ない）。
- 予算の見積もりは、段をまたいで残る分（持ち越し）を足して、§12.10 の表の通しで実測の 1.09〜1.43 倍になった（形からは見分けられないベースラインの JPEG の行は 1.97 倍）。
- ストリーミングで書く作業領域（M13 段 3。`Encoder::stream_work_bytes`。生産者の窓とダイジェストは見積もりの側で足す）：WAV・AIFF は作業列（16,384 フレーム × チャンネル × 4）＋ 64 KiB、FLAC は窓 1 つの量子化したサンプルと書いたフレーム（窓 × チャンネル × 12）＋ MD5 の作業列 ＋ 1 MiB、Ogg Vorbis は 32 MiB ＋ 窓 2 つ ＋ 8 MiB、AAC は 2 × `aac_max_output` ＋ 渡す作業列 ＋ 1 MiB（`finish` のあと backend の出力と Rust のコピーが同時にある。kura-mac の Swift は出力の配列を open で上限まで確保するので、倍々に伸ばす間の旧新の領域は残らない。M13 段 3 の検証後の修正。出力をメモリに持たない形は段 7）、MP3 は渡す作業列 ＋ コピーの作業列 ＋ 1 MiB。どれも長さによらない（AAC を除く）。
- 残したこと：JPEG のプログレッシブの読みの上限の照合（§9.5：値の 3 倍で拒否する）は、実測のピークが値を含めて 4 倍だった。拒否する入力が変わるので段 10 では変えていない（バージョンの扱いを含めて判断が要る）。
- 残したこと（aseprite）：値より大きいタイルセットと持ちきれないリンクのセルは、使うたびに展開し直すので時間がかかりうる（値は同じ。段 10 の確認で、値の 17 倍の 4 MiB のタイルセットを 3 層・60 フレームで使う作った形が 1 回 11 ms → 1.7 s。再展開も 1 フレームの展開の上限 `max_value_bytes` に数える）。描く層を毎フレームたどる計算コスト（層 × フレームの数）も残る（中止は効く）。長さを渡さないと、ファイルは値の大きさとみなす（縮まない画素の層が多いファイルでは足りない）。キャンバスより大きいセル・タイルセット、3 段より深い別に合成するグループの入れ子、ファイルの構造（セルの数に比例する）は見積もりの外。形を読む `shape()` もファイル全体を読むが、予算の確保の前なので予算の外。ファイル全体を読むほかのデコーダ（FLAC・MP3・AAC・ImageIO）は、まだ長さを使っていない（値からの倍率だけ）。

### 9.10 M11 の 3D モデル（glb）

3D の素材は値にしない（形式の表で `decodes_to` は空）。情報とサムネイルのために、自前のリーダーと描画を `kura_engine::model` に置く（M11 の決定 9：SceneKit などの OS の描画に頼らない。OS 非依存・決定性の規則・ファズの仕組みに載せる）。

- **リーダー**（`glb-kura-read/1`）：glb（glTF 2.0 のバイナリ）だけ。JSON のチャンクと、最初の BIN のチャンク。外部のファイル・data: の URI の buffer と画像・疎な accessor・点と線のプリミティブは読まずにスキップする（`Scene::warnings`）。JSON は serde_json に渡す前に、生のバイト列で入れ子の深さ（64 段）・オブジェクトの数（`max_json_objects`。serde で作る構造体の数を抑える）・値の数（`max_json_values`。配列の要素とオブジェクトのメンバー。serde で作る並びの長さを抑える）を数えて拒否する。serde が組み立てる確保が JSON の大きさに比べて膨らまないように、拡張の名前の並びは 64 個まで（名前は先頭の 128 バイト）、文字列（バージョン・accessor の type・alphaMode は先頭の 16 バイト、generator は 256 バイト）は先頭だけ、uri・mimeType は文字列があったというフラグだけ、属性はリーダーが引くキー（POSITION・NORMAL・COLOR_0・TEXCOORD_n）だけ、材質とプリミティブの extensions はリーダーが見る名前（unlit・Draco・meshopt）があるかだけ、accessor の min・max は先頭の 16 個だけを持つ（受け付ける型・同じキーは後ろが優先される・比べる結果は前の型と同じ。M11 の検証 S3：配列の要素と文字列に上限がなく、32 MiB の JSON の `extensionsUsed` に 1 文字の名前を並べると 650 MiB、空の名前で 632 MiB（数える確保器で 393〜686 MiB）を、予算を確保する前に確保していた）。組み立てる確保の見積もり `ModelInfo::json_heap`（オブジェクトの数 × 3 × いちばん大きい構造体 ＋ 1 KiB、値の数 × 24 バイト、JSON の長さの和。情報としては書き出さない）を `estimate_load_bytes` に足す。ノードのツリーは再帰せずにたどり、投入するときにフラグを付けて同じノードを 2 度追加しない（輪・共有の子・範囲の外の番号を断つ）。accessor は成分の型・正規化（KHR_mesh_quantization）・間隔・範囲を確認してから、`try_reserve_exact` で確保して読む。
- **情報**（`read_info`。インスペクタの素材の欄）：JSON のチャンクだけから数える。頂点・三角形（既定のシーンのノードの実体ごと）・範囲（POSITION の min・max の 8 つの角をノードの変換で変換した和）・メッシュ・材質・テクスチャ・画像・アニメ・スキン・ノードの数・作ったツール・使う／必須の拡張・描けない理由（`unsupported`：必須の Draco・meshopt・basisu など未知の拡張の名前と `skin`）。描くのに支障のない必須の拡張は KHR_mesh_quantization・KHR_texture_transform・KHR_materials_unlit・EXT_texture_webp・KHR_lights_punctual・KHR_materials_variants と `KHR_materials_` で始まる見た目の拡張（基本色で描く）。
- **焼き込み**（`load_scene`）：ノードの変換（matrix か T·R·S。四元数は正規化）を頂点に掛け、法線は余因子の行列で変換する（裏返す変換は行列式で向きを戻す）。三角形・三角形ストリップ（奇数番めの向きを戻す）・三角形ファン。範囲の外の索引を含む三角形は捨てる。材質は基本色（線形）・基本色のテクスチャ（埋め込みの PNG・JPEG・WebP を固定の段のデコーダで読み、16 ビットは丸めて 8 ビットに。長辺が `max_texture_dim` を超えるあいだ、アルファで重みを付けた 2×2 の平均で縮める）・サンプラー（最近傍・繰り返し・端で止める・鏡）・KHR_texture_transform・頂点の色・alphaMode（OPAQUE・MASK・BLEND）・両面・unlit・放射。
- **描画**（`render`、`model-kura-render/1`）：正射影のカメラ（3/4 の眺め：右へ 30 度・上へ 20 度。正面の眺めもある）で、描く三角形の範囲を長辺 `size`（余白は長辺の 1/32）に収める（もう一辺は縦横の比）。走査は左上の規則、深さは手前（大きい値）を残す z バッファ。陰影は Lambert（環境 0.35 ＋ 向きのある光 0.65。光は左上の手前から）で、裏から見える面は見る側へ向ける。片面の材質の裏の面は描かない。BLEND は不透明と MASK のあとに、奥から手前へ（重心の深さ、同じなら番号の順）重ね、深さは書かない。超標本化（1 辺 1〜4）のサンプルを乗算済みで平均し、ストレートに戻して sRGB の 8 ビットにする（sRGB と線形の表は `math::pow` で作る）。背景は透明。値は Rgba8 の画像。出力の 16 行のバンドごとに `par_blocks` で並べ、バンドの中は三角形の番号の順に描くので、どのサンプルもバンドの分け方・スレッドの数によらない。描く計算コスト（三角形の囲む矩形のサンプルの数の和）は、描く前にサンプルの数の `max_overdraw`（64）倍で拒否する。
- **サムネイル**（`thumbnail`）：情報で描けるかを確認し、焼き込み、3/4 の眺めで描く（長辺 512 以下は 3×3、それより大きければ 2×2 の超標本化）。描けないものは `Unsupported`（表示の側は種類のアイコン）。
- **上限**（`ModelLimits`、既定）：ファイル 512 MiB・JSON 32 MiB・JSON のオブジェクト 2¹⁷・JSON の値 2²¹（ノード 2¹⁶ に 1 つずつ行列と名前と子を付けても収まる）・ノード 2¹⁶・プリミティブの実体 2¹⁶（同じメッシュを指すノードが多いと積になるので、情報を数えるときも超えたら拒否する）・頂点と三角形 2²²（実体ごとに数える）・テクスチャ 32 枚・テクスチャ 1 枚の画素 2²⁴・持つテクスチャの長辺 1,024・出力の長辺 4,096・計算コスト 64 倍。見積もりは `ModelInfo::estimate_load_bytes`（焼き込み。glb のバイト列は含めない）と `Scene::estimate_render`（`shared` とバンドごとの `per_task`）。
- **決定性**：超越関数は `crate::math`（3/4 の眺めの向き・テクスチャの回転・sRGB の表）、浮動小数の min・max は `math`、並列は `par_blocks` だけ。aarch64 と x86_64（Rosetta）で同じダイジェストになることを確認した。
- **テスト**：`tests/model.rs`（最小の glb の情報と三角形の画素・ノードの変換・輪と範囲の外の番号・テクスチャの最近傍・MASK と BLEND・片面の裏・見本の決定性・描けないフラグ・上限・中止・見積もり、ChaCha8 の 1 万件の壊れた入力：でたらめ・バイトの変異・JSON の数の変異）、ゴールデン `goldens-model/model-kura-render@1.jsonl`（見本 `model::sample_glbs` × 2 つの眺めの、描いた値のダイジェストと情報。追記だけ）、ファズの対象 `model_glb`（`testing::fuzz_model`。情報と焼き込みの食い違い、描いた画像の形も見る）。cargo-fuzz（release ＋デバッグの検査 ＋ ASan）で 15 分・約 285 万回、stable の変異で 90 秒・約 906 万回回し、何も見つかっていない。
- **JSON の確保**（M11 の検証 S3。数える確保器、release）：上限の値の数を超える形（32 MiB の JSON に名前・数・属性・extensions を並べたもの）は serde に渡す前に 5〜20 ms で拒否する。読めるもののうち確保のピークがいちばん大きかったのは、空の材質 13 万個（JSON 0.4 MiB）の 25〜35 MiB と、ノード 6 万（行列・名前・子つき。JSON 4.7 MiB）の 34〜40 MiB で、どれも見積もり `json_heap` 以下（`tests/model_json_heap.rs`。数える確保器のテストのバイナリで、形ごとに山 ≤ 見積もり、ピーク ≤ 64 MiB）。修正したあと stable の変異の `model_glb`（シードに名前・属性・extensions・extras の glb を足した）を release で 60 秒・約 806 万回回し、何も見つかっていない。読む時間も値の数に比例させる（属性の `TEXCOORD_n` は n → accessor の `BTreeMap`。M11 の確認 R2：S3 の修正で `Vec` にして受けるたびに線形に探したので、違う n を並べると 2 乗になり、値の上限の内側の約 140 万個（JSON 28 MiB）で 1 回 249 秒、サムネイルのジョブは plan と描画で 2 回読むので約 8 分止まっていた。今は 162 ms、32 万個で 35 ms。違う n を 6 MiB 並べた確保のピークは 6.0 MiB で見積もりの内側。`gltf::tests::many_distinct_texcoords_read_in_linear_time`・`tests/model_json_heap.rs`）。
- **実測**（M4 Max・release）：Khronos の Duck（2,399 頂点・4,212 三角形・テクスチャ 1 枚）は焼き込み 1.7 ms・512×3 の描画 8 ms・1600×2 の描画 25 ms。合成の格子（100 万頂点・200 万三角形・法線つき）は焼き込み 25 ms・描画 50 ms（512×3）／53 ms（1600×2）、焼き込みと 1600×2 の描画のピークは 223 MiB（glb の 46 MiB を含む。場面は 54 MiB）。

### 9.11 音声のソース（M13 段 1）

音声の値の内容を、読むときにチャンクごとに作る・読むもの（`audio::source`）。値のチャンク `Chunk::Source` がソースを参照する（遅延の値。開くときに全体を読まない）。

- `AudioSource`（`rate`・`channels`・`frames`・`read_chunk(index)`（全チャンネル。同じ番号にはいつも同じ値）・`resident_bytes`（LRU の上限）・`stats`）。内容は不変（ライブラリの `files/<hash>`・一度だけ書く作業用のファイル・アンカー）なので、値の不変・等しさ・ダイジェストと両立する。読んだチャンクのコピーはソースの中の `ChunkLru`（上限はバイト、使った順の番号で追い出す）に置く。同じ番号を同時に読もうとしたら、先に読み始めたものを待って使う（二度読まない）。
- 読み方（M13 段 7。`audio::source::ReadMode`。値に効かない）：編集操作・表示・PCM の読みは LRU に入れる（`Keep`。既定）。ストリーミングで読む読み（エディタのバックグラウンド処理の波形のレベル・計測の窓。kura-core が `read_through` で包む）は、LRU にあれば使い（使った順は変えない）、なければ読むが LRU（主の段）に入れず、上限の内の**ストリーミング用の領域**に置く（`Through`。読み通し）。全体を流しても見えている区間のチャンクを追い出さない（60 分で、バックグラウンド処理のあとの最初の全体に効く編集操作が区間を読み直していた。F15）。ストリーミング用の領域（`stream_tier_bytes`：min(上限 / 4, (`STREAM_CHUNKS` ＋ 2) × チャンネル × 256 KiB) を、区間 48 チャンク（`KEPT_VIEW_CHUNKS`）が上限に収まるなら主領域に収まる大きさで上限で制限したもの。チャンク 1 つも置けなければ持たない。ソースは `ChunkLru::for_source`、`ChunkLru::new` は持たない）は、窓の中の同じチャンクの読み（`render_chunks` はチャンネルを外側に（チャンネル, チャンク）を並列に描くので、チャンネルごと・隣のチャンクのカーネルが同じソースのチャンクを読む）を 1 回にまとめる（読むだけで入れないと、ステレオで 2 倍読む）。主の段は上限 − ストリーミング用の領域（64 MiB のステレオで 55 MiB。区間 48 チャンクは 24 MiB）。ストリーミング用の領域のチャンクを編集操作が読めば、読まずに主の段へ移す。上限に音声の全体が収まるソース（下の `lru_bytes` で全体の値に上限に達した短い音声）は段を分けない（`for_source`）：読み方によらずどのチャンクも主領域に入り、何も追い出さないので、全体に効く編集操作も貸した入力の保存も 2 回目からはソースを読まない（ストリーミング用の領域を取ると、全チャンクを順に読む編集操作が主の段を流して編集操作ごとに読み直していた。段 7 の検証後の修正）。予算で数える上限（`resident_bytes`）は変わらない（ストリーミング用の領域はその内）。読み方は読むスレッドのフラグ（`thread_local`）で、`determinism::par_blocks` が各ブロックへ引き継ぎ（入れ子も）、kura-core のプールの入口（`EngineRuntime` の `preview`・`bulk`）は `Keep` から始める（ワーカーが待つ間にほかの呼び出し側の処理を取得しても、前の処理の読み通しを持ち込まない）。統計の `streamed` は読み通しで読み、LRU の主領域に入れなかった数（`reads` の内。全体が収まるソースは読み方によらず主領域に入れるので 0）。ストリーミング保存（`output_stream`）・編集操作の中のストリーミング求解は `Keep` のまま（保存のあとの最初の編集操作も区間を読み直しうる。段 7 の申し送り）。
- 直接シークして読むもの：WAV・AIFF・アンカーの中の f32 WAV（`wav::open_source`・`aiff::open_source`・`anchor::open_source`、まとめて `CodecSet::open_audio_source`）。サンプルの変換は `decode` と同じ関数（`codec::pcm::PcmLayout::decode_frames`）を通るので、値は `decode` と同じ（E36）。エンジンはファイルを開かず、呼び出し側（kura-core）が開き方の閉包（`Opener`）を渡す。読めない形式は `None`、壊れたファイルはエラー。アンカーは開くときにヘッダを確認し、値のダイジェストはストリーミング保存で照合する（開くときに全体を読まない）。
- それ以外（FLAC・ALAC・Vorbis・MP3・AAC・Platform・External）は、段 2 のストリームのデコーダで作業用の f32 WAV に一度書き出して、それを直接読む（FLAC は STREAMINFO の MD5 を全体で照合するので途中から読めない。ほかは正確なシークを保証できない）。置き場所・寿命・ディスクの空きは kura-core が決める。
- 作業用の f32 WAV（M13 段 2）：`wav::F32WavWriter`（`DecodeSink`）がアンカーの中と同じ並び（2 チャンネル以下は形式 3、3 チャンネル以上は拡張形式で既定のマスク）で書き（`begin` で先頭から書き直し、`end` で data と RIFF の大きさを修正する。形の上限で 4 GiB を超えるものは書く前に `Limit`）、`anchor::seal_wav` が data のあとに `kura` チャンク（`anchor::write` と同じヘッダ）を足して封をする。封をしたファイルは、同じ値を `anchor::write` で書いたものとバイト単位で同じで（E42）、`anchor::open_source` で開けば遅延の値と記録した `DecodeStamp` が一度に得られる。照合するのは `anchor::verify_stream`（遅延の値を窓ごとに流して `PcmTreeDigest` で取る。値を丸ごと持たない）。ストアは kura-core の `edit::work_pcm::WorkPcmStore`（`staging/pcm/<元のハッシュ>-<キー 16 桁>.wav`。`.part` に書いて封をしてから改名。DB に記録しない。参照の数で寿命を決め、一時停止した保存のものだけ 30 分残す。残すものの合計は min(8 GiB, 空き / 4)。書く前に空き（形の上限のサンプル ＋ 16 MiB ＋ 1 GiB）を確認して `CoreError::NoSpace`。ライブラリを閉じるときに全部消し、開くときの staging の掃除でも消える）。利用側（保存・エディタ・作り直し）は段 3・4。
- 遅延の入力の指紋：開くときに全体のダイジェストを取らない。記録した値のダイジェスト（アンカーのヘッダ・DB の記録）か、派生の指紋（`Fingerprint::derive("audio-source", 元の指紋, デコーダの識別子 ‖ 読み方)`）、作業用のファイルは書いたときに取った値のダイジェスト。規約：遅延の値の `Value::digest()` は、同じ元を `decode` した値の `value_digest` と同じ。
- メタデータ（ループ点・マーカー・元の形式）は開くときにヘッダから読む。予算：ソースの LRU の上限は `Value::chunks` の擬似のチャンク（ソース 1 つにつき 1 回）で数え、エディタが遅延の入力を `register_external` すると予算に入る（§12.10）。上限の勧めは max(64 MiB, max(並列の数 × 4, 64) チャンク × チャンネル × 256 KiB)（エディタと試聴の `/pcm` は、これを音声の全体の値と予約枠の 1/4 で上限で制限する。下の「エディタの元の開き方」）。
- **エディタの元の開き方**（M13 段 4。kura-core の `edit::editor::audio::source`。ADR-176）：エディタは画像と音声を開く。音声の元は次の順で読む。
  1. **アンカーがある**：アンカーの f32 WAV を遅延のソースで開く。見出しの記録（`OpenedSource::recorded`）の codec と値のダイジェストが DB のアンカーの記録と同じときだけ使い、入力の指紋はその記録の値のダイジェスト、元の読み取りのデコーダ（`/edit/{s}/input/pcm` の kura チャンク・`SourceInfo.audio.decoder`）は記録の codec（アンカーのリーダーの名前ではない）。違う・開けなければ今の経路（記録のデコーダで丸ごと読み直して照合する）に落ち、値が丸ごと読む上限を超えれば `TooLarge`（「この形式の長い音声は、まだエディタで開けません（約 N 分まで）」。長い Platform・External の音声でアンカーが使えないときだけの既知の限界）。遅延のアンカーの値を記録と照合するのは開くときではなく保存のとき（保存の照合の回。§14）。
  2. **WAV・AIFF**：形を読む前に、その形式の最初の段が固定の段の WAV・AIFF のデコーダか（`opens_as_source`。`CodecSet::open_audio_source` と同じ判定）を確認し、そうなら遅延のソースで開く（ほかの形式の形はこの経路では読まない）。読むのはその段の見出しだけ（`CodecSet::shape_path_first`。確保しない。監視は `editor.cancel`、試聴の `/pcm` は `closing`）で、その段が `Unsupported` を返す変種（A-law・GSM・MP3 入りの WAV、圧縮の AIFF）は後ろの段へ回さず 3 の経路に任せる（Platform はファイル全体を読み、ffmpeg は全体をデコードして数えるので、この経路で読むと予算の外で中止も効かない。段 7 の検証後の修正）。DB の事実の行（`media_facts` の decoder・value_digest。state が ok）のデコーダが開いたデコーダと同じで、文書の入力の読み方が既定なら、その値のダイジェストで記録（`DecodeStamp`。固定の段・再現する）を作る。そうでなければ記録はなく、指紋は派生（`Fingerprint::derive("audio-source", 元の内容, デコーダと読み方)`）。
  3. **それ以外**（FLAC・Ogg・MP3・AAC・Platform・External、遅延のソースで開けない WAV・AIFF の変種）：段ごとに、その段で形の読み取りに必要な量を対話の枠で待たずに確保し直してから形を読み（`read_shape_staged`。形を読むのにファイル全体・埋め込みの画像を読む段があるので、予算の外で形を読まない）、値が境 min(64 MiB, 丸ごと読む上限)（`work_threshold`。丸ごと読む上限は min(予約枠/2, 512 MiB)。実機の予算では 64 MiB で、小さな予算で丸ごと読む上限と 64 MiB の間の長さを拒否しないよう上限で制限する）以下なら丸ごと読み、超えれば作業用の f32 WAV（`WorkPcmStore::ensure`）にストリーミングで書いてから `anchor::open_source` で遅延の値にする。
     - 作る間の見積もりは、形を読めた段の `stage_stream_work_bytes` ＋ 窓 1 つ ＋ `PcmTreeDigest::work_bytes` ＋ ライターの 1 MiB（形の読み取りに必要な量と比べて大きいほう）で、対話の枠で待たずに確保する（全体を超えれば `TooLarge`、空いていなければ `Busy`）。流すのはプレビューのプールの中。その段がストリーミングを `Unsupported` で拒否すれば、次の段で形を読み直して確保し直す（段 2 の解析のジョブと同じ）。全段が拒否すれば最後に拒否した段の「元を読めません」。
     - ストリーミングのツールがなければ `ToolMissing`、中止（閉じる・ほかを開く・ライブラリを閉じる）は `Canceled`（IPC の code は `Conflict`。書きかけの .part は消える）。開く途中に閉じるときはセッションがまだ分からないので、フロントが `edit_cancel_open`（`editor::cancel_open`。アイテムで指す。§12.12 の「閉じる」）で止める。ストアそのもののエラー（作る前の空きの確認・ストリーミングの途中の書き込みの ENOSPC は `CoreError::NoSpace`、ほかの書き込みのエラーは `CoreError::Io`）は「元を読めません」にしない。
     - 記録は封の記録（ストリームのダイジェスト）で、丸ごと読んだときと同じ値・記録・指紋（`samplesId` も同じ）。作業用のファイルの参照は入力の情報が持ち、閉じると落ちて、ほかに利用側（試聴の `/pcm`・保存）がなければ消える。60 分の 48 kHz ステレオの FLAC で約 3 秒（作業用のファイル 1.3 GB。段 4 の手動での計測）。
     - 形を予算の外で読み直さない（M13 段 7。段 4C まで残していたこと）：境以下の短い音声（アンカーなし）は、段ごとに確保して読んだ形を丸ごと読む今の経路（`editor::source::read`。`SourceCx::shape`）に渡し、もう 1 回は読まない（形の読みは、境の判定の段ごとの確保と、丸ごと読む段の確保の中の形の確認だけ）。今の経路が自分で形を読むとき（記録のデコーダで読み直す・アンカーのない画像）も、その段で形の読み取りに必要な量（`shape_work_bytes` ＋ 先頭で数えた保持の量。`CodecSet::shape_path_staged` と同じ見積もり）を対話の枠で待たずに確保してから読む（空いていなければ形を読む前に `Busy`。画像のデコーダは形の読み取りに必要な量が 0 なので確保しない）。アンカーがあって遅延で使えない音声の丸ごと読む上限の確認（`TooLarge`）は、試す読み方の形（アンカーの見出し・記録のデコーダで確保して読んだ形）で行い、元の形を先に確保なしで読まない（段 4C までは `shape_path_monitored` で読んでいた）。アンカーの見出し（自前の f32 WAV の見出しだけ）は確保しない。値・読み取りの記録は変わらない（`work_tests` の `short_audio_reads_the_shape_only_inside_the_budget`・`anchored_audio_reads_the_shape_only_inside_the_budget`）。
  - ソースの LRU の上限（`lru_bytes`）：max(64 MiB, max(プレビューのスレッドの数 × 4, 64) チャンク × チャンネル × 256 KiB) を、音声の全体の値（frames × ch × 4。チャンクに切り上げない。LRU は読んだチャンクの内容の大きさで数え、最後の半端なチャンクは短い。全体の値に上限に達したソースは段を分けないので、全チャンクが入る）と予約枠（`default_reserved`）の 1/4 で上限で制限する（スレッドの数 × チャンネル × 1 チャンクは下回らない。入力は `register_external` で LRU の上限を数えるので、短い音声・小さな予算で入力だけで予算が埋まらないように。実機の予算では 60 分でも 64〜256 MiB）。64 チャンクは主領域の区間 48 チャンクとストリーミング用の領域のストリームの窓 16 チャンクで、効くのは 5 チャンネルから（4 チャンネルまでの予算・`mem_smoke` の前提は変わらない。5 チャンネルは 64 → 80 MiB。段 7 のストリーミング用の領域で 64 MiB の主の段が 48 MiB になり、前は収まっていた区間 60 MiB が収まらなくなっていた）。予約枠の 1/4 で上限に達して 64 チャンクに届かなくても、区間が上限に収まるなら主領域に収める（ストリーミング用の領域を削る）。遅延の入力は読む段の予算（`admit_read`）を通さない（丸ごと読む・作業用のファイルを作るときは確保する）。
  - 開くときに M11 の試聴のストア（`EngineServices::pcm_cache`）を空にする（丸ごと読んだ値とその予算を返し、元を 2 回持たない）。ストアが持つ作業用のファイルは、エディタと同じキー（元の内容・形式・文書の入力の読み方）のものだけ開き終えるまで保持して使い回し、違う元のものはその場で手放す（開く間にディスクを二重に使わない）。
  - 開いたファイルの handle をソースに預けること（段 1 の案）はしていない：`OpenedSource` がソースを返さず、`File::try_clone` の複製は読む位置を共有して並列の読みが壊れるため。ソースはチャンクを読むたびにファイルを開く（`path_opener`）ので、開いている間に GC でアンカーが消されると読めなくなりうる（段 7 で、`OpenedSource` にソースを足すかを判断する）。
  - 試聴の `/pcm`（M11）も同じ経路で読む（`asset::pcm`）：WAV・AIFF はソース（予算はソースの LRU の上限）、ほかは段ごとに形を読み、境以下は丸ごと、超えればエディタと同じキーの作業用のファイル（エディタが開いていれば同じファイルを使い回す）。応答は丸ごと読んだものとバイト列まで同じ。ディスクの空きが足りず作業用のファイルを作れなければ、丸ごと読む見積もりが丸ごと読む上限に収まり今すぐ確保できるときだけ丸ごと読みに落とし、落とせなければ 507（docs/architecture.md §4）。作り途中は、ライブラリを閉じる・切り替えるときに止まる（M13 段 7。ライブラリの開いている間だけ有効な中止のフラグ `EngineServices::closing` を監視に渡す。書きかけの .part を消し、保持せずに 409。応答を捨てただけでは止めない。docs/architecture.md §4）。
- テスト：`tests/audio_chunks.rs`（作り方・長さ・NaN でダイジェストと等しさが変わらない、WAV・AIFF・アンカーのソースの値が `decode` と同じ、LRU が上限を超えない、読み通しで計画の出力を全体に流しても主領域の内容と順が同じ・どのチャンクも 1 回だけ読む・サンプルは編集操作の読みで流したものとビット単位で同じ：`read_through_streams_leave_the_kept_chunks_alone`）、`audio/source.rs` の `read_through_leaves_the_kept_chunks_alone`・`read_through_without_a_stream_tier_reads_every_time`・`stream_tier_is_a_quarter_up_to_a_window`・`a_source_that_fits_the_lru_keeps_every_chunk`、kura-core の `short_wav_reads_the_source_only_once`・`s24_lent_wav_of_many_chunks_is_not_read_again`・`view_chunks_fit_the_source_lru`、`determinism.rs` の `par_blocks_carry_the_read_mode`、ファズの対象 `audio_source`。合成のソース `testing::SyntheticSource`（チャンクをシードと位置から作る）で 60 分・3 時間の 1 操作を確認する（E41）。

## 10. 描画のツール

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
- **ピクセルパーフェクト**：最後に残した点 p・いまの点 c・次の点 n が L 文字（p と n が斜めに隣り合い、c がどちらとも縦か横で並ぶ）なら c を除く。最初と最後の点は除かない。
- **ブラシの形**：大きさ s の s×s のブロックを、左上が点から `⌊(s−1)/2⌋` だけ左上になるように置く。四角は全部、円はブロックの中の (i, j) のうち `(2i+1−s)² + (2j+1−s)² ≤ s² − s` のもの（3 は十字、4・5 は四隅を欠く）。
- **ストローク**：経路の各点にブラシの形を押した画素の和集合を求め、各画素に 1 回だけ色を置く。重なっても濃くならず、ストロークの中の順番に左右されない。
- **ペン**：置き換えは色をそのまま置く。重ねるは `imaging::composite::over` の整数の式（`div255` 相当の四捨五入）で 1 回だけ重ねる（アルファのない形式は、アルファ付きにして重ねてから戻す）。
- **消しゴム**：アルファを 0 にする（色はそのまま）。Indexed8 はパレットの透明な色（アルファ 0 の最初の色）の番号にし、なければ `Unsupported`。アルファのない形式では使えない。
- **塗りつぶし**：起点の色と各チャンネルの差がすべて許容差以下（16 ビットは 257 倍）の画素のうち、起点から 4 連結か 8 連結でたどれるもの（`contiguous` が偽なら画像全体の同じ色）。連結成分として定義するので、たどる順番に左右されない（E22）。Indexed8 は番号で比べ、許容差は 0。起点が画像の外なら何もしない。起点の座標は ±2^31 まで（読み込みで拒否する）で、トリムしたフレームの位置を引いてあふれる場合も「外」として扱う。実装は行を 64 ビットの語にそろえたビットの表で、同じ色の続き（区間）ごとに広げる（4096² の全面で 7 ms）。区間の待ち行列は、まだ塗れる画素がある範囲だけを投入し、「画素 2 つに 1 要素 ＋ 行の数の 2 倍 ＋ 65,536」（`paint::fill::queue_cap`）までにする（市松模様の 8 連結を中央から塗るとピークは画素の約 0.3。4×4 の周期の模様をすべて試した最悪。超えたら落ちずに `Limit`）。段 10 から、待ち行列は描く前に上限ちょうどを確保する（伸ばさない。作業領域の申告と同じ式。§7.1）。
- **色の引数**：Indexed8 は番号（置き換えだけ）、ほかは RGBA8。グレーの形式は灰色だけ、置き換えでアルファのない形式は不透明な色だけ。形式が分かる推論の段階で確認する（パレットの番号の範囲は実行で確認する）。
- **フレーム**：`frame` はフレームの番号（画像は 0）。座標はキャンバスの座標で、トリムしたフレームではフレームの外は描かない。
- **差分の適用**：引数が追記だけなので、前の出力に新しい動作だけを適用できる（`Op::apply_appended`）。全体を再適用した結果とビット単位で一致する（E21。`paint.actions` の例のすべての切れ目で確認する）。段 10 から実行器（`render_cached` と、`render_area`・`render_view` の全体で描くノード）が使う（条件は §12.4）。
- **動作の列**（`paint::list::ActionList`。段 10）：動作を 1 つずつ `Arc` で持ち、64 個ずつの切れ目も `Arc` で持つ（最後の切れ目のほかは 64 個ちょうど）。追記したバージョンは前のバージョンの切れ目を共有するので、追記は O(追加分 ＋ 切れ目の数) で、前の動作（点の列）をコピーしない。前のバージョンへの追記かどうか（`appended_since`）は、共有している切れ目・動作を `Arc` の同一性でスキップし、共有していないところだけ内容を比べる（追記で作ったバージョンどうしなら O(切れ目の数 ＋ 64)。別々に作った列は全部を比べ、結果は同じ）。JSON の書き方・読み方・エラーの文言は `Vec<PaintAction>` と同じ（文書の形は変わらない）。追記の読み込み（`parse_appended`）・推論（`infer_appended`）・変わった範囲（`param_change`）もこれで追加分だけになる（§15 の「点の多いペン」）。
- **スポイト**：操作ではない。描画結果の 1 画素を返す問い合わせ（`paint::sample(value, frame, x, y) -> Option<Sample { rgba, index, raw }>`。16 ビットは四捨五入で 8 ビット）で、履歴に入らない。縮小したプレビューからは取得しない（E23）。
- **描いている最中**：フロントが同じ規則で仮の画素を重ね描きし、確定したら Rust の描画結果に置き換える。両者を照合するテストベクタ（`crates/kura-engine/tests/vectors/paint/*.json`）を Rust と TS で共有する。
- **前の操作との関係**：描画より前の操作（切り抜きの位置など）をあとから変えても、描画の座標は描画のノードの入力の座標のまま動かない。エディタは「後ろの描画の位置はそのままです」と通知する。
- **点の列の詰め方**：最初の点の x・y と、2 つ目からの差 dx・dy を zigzag の LEB128 にして base64url（`=` なし）にする。読むときは詰め直して同じ文字列になるものだけを受け付ける（書き方を 1 つにする）。
- **上限**：`paint.actions` のノード 1 つあたりの計算コストは `MAX_PAINT_WORK`（2³⁰）まで（推論で拒否する。超えた時点で数えるのをやめる）。計算コストは、ストロークが「経路の点の数の上限 × ブラシの画素の数 ＋ 画素の集合の大きさ（外接矩形と画像の重なり ÷ 64）＋ タイルの数」、塗りつぶしが「画像の画素の数」。1 本のストロークの中でも、ブラシを押した画素 65,536 個ごとに中止を確認する。上限はノードごとなので、文書全体の計算コストはノードの数の上限（`max_nodes`）との積で抑えられる。文書の大きさは `doc::MAX_DOC_BYTES`（16 MiB）まで、入れ子の深さは `digest::MAX_DEPTH`（100 段。serde_json の読み込みの 128 段より浅い）まで。読むときは生のバイト列と保存の形（正規の JSON。移行と既定値を入れたあと）の両方で、保存するときは保存の形で確認する。保存の形の大きさと深さは、書き出さずに数える（serde_json の直列化器に正規の数と文字の書き方を付けて、書いたバイト数を数える。並べ替えもコピーも作らない）ので、読み込みと保存で同じ判定になり、読めた文書は必ず保存でき、保存できた文書は必ず読める。ストローク 1,000 本（各 50 点）の文書が約 0.3 MB なので、5 万本ほどまで入る（ADR-147）。
- **M23 のバージョンの更新（`paint.actions` v1 → v2。§23）**：M23 では上記の `Stroke`（ドット絵ハードブラシ・ピクセルパーフェクト・`Indexed8` パレット対応）と `Fill` の規則および既存の `goldens/paint.actions/v1.jsonl`（8 行）を 1 ビットも変えずに `Op::migrate(1)` で引き継ぎつつ、`SoftStroke`（柔らかいブラシ・柔らかい消しゴム）・`Gradient`（線形・円形・角度＋ディザ）・`Retouch`（指先・コピースタンプ・修復・覆い焼き／焼き込み・スポンジ・ぼかし／シャープ）を追加する。詳細な凍結数式・共有テストベクタ・ストリーミング規則は §23 を正本とする。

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
    type Params: OpParams;             // 既定値つきの引数（未知の項目・範囲の外は拒否する）
    type Output: AnalysisOutput;       // 結果の正規の形（正規の JSON か、決めたバイナリ）
    fn run(p: &Self::Params, v: &Value, cx: &AnalyzeCx<'_>) -> Result<Self::Output, EngineError>;
    fn examples() -> Vec<AnalysisExample<Self::Params>>;   // 適合テストとゴールデンのシード
    fn numeric_for(p: &Self::Params) -> Numeric;
    fn estimate(p: &Self::Params, input: &Shape) -> Estimate;  // 結果の大きさと計算コストの見積もり（上限で拒否する）
}
```

- 登録は `register_analyses!`（`current`・`legacy`・`dropped`）。画像は `analysis/image/mod.rs`、音声は `analysis/audio/mod.rs` の一覧に 1 行足す。解析を 1 つ足すのに触るのは、`analysis/<種類>/<名前>.rs`、一覧（`<種類>/mod.rs`）の `mod` と `current` の行、E26 の表（下）の 1 行、ゴールデン `goldens-analysis/<ID>/v1.jsonl`（`KURA_BLESS=1` で作る）だけ。
- `AnalyzeCx`：中止（`check`）・上限（`reserve`）・並列（`par_blocks`）。乱数は渡さない。決定性の規則（§8.2）は操作と同じ。
- **結果の正規の形**：正規の JSON（§4.4）。非有限の数は持たない（JSON に書けず、「無音」と「計測できない」が同じ形になるため）。浮動小数の値は `Real`（有限なら数、NaN・±∞ は `"nan"`・`"inf"`・`"-inf"`）か、理由付きの列挙 `Reasoned<T, R>`（`{"kind":"value","v":…}` か `{"kind":"<理由>"}`）で持つ。波形のレベルだけは決めたバイナリ（`kura-peaks`）。
- **ダイジェスト**：`kura-analysis-v1` = BLAKE3（ID（長さ付き）‖ バージョン u32 ‖ 正規の引数（長さ付き）‖ 形の種類 u8（JSON 0・バイナリ 1）‖ 結果（長さ付き））。ゴールデンは結果だけの `kura-analysis-out-v1` で照合する。
- **バージョンの契約**：操作が申告する解析（下の 11.2）は操作と同じく凍結し、結果を変えるならバージョンを上げて旧バージョンを `legacy` に残す（申告されているバージョンを `dropped` にするとエンジンを作れない。`Engine::new` の `check_needs`）。表示だけの解析（どの操作も申告しない解析。今は申告されるのが `image.opaque_bounds`・`audio.loudness_gating` だけなので、ほかの 8 つ）は、バージョンを上げたら旧バージョンの実装を消して `dropped` に載せてよい（凍結したゴールデンのファイルは残し、照合しない）。操作が新しく申告するようになったら、そのバージョンから凍結する。実装も `dropped` もないバージョンのゴールデンは失敗。
- **フレームの列**：フレームの外（覆われない部分）の扱いは解析ごとに決め、各ソースの冒頭と下の表に書く（alpha は透明として数え、colors は数えず、pixel_scale はフレームの中だけで比べ、opaque_bounds は外を透明とみなすが、アルファのない形式では union をキャンバス全体にする（frames は各フレームの矩形のまま））。
- **結果のキー**（M11 で決めた。ADR-158）：元のファイルの内容（台帳 `blobs` の行。値のダイジェストではない）× ID × バージョン × 正規の引数。kura-core の表 `analysis_results` は `UNIQUE(blob_id, analysis)` で、バージョンと正規の引数は列に持ち、計画の要求と照合する（docs/data-model.md §3・§4）。元の内容で引くので、同じ内容の結果（計画の要求の ID・バージョン・正規の引数と、読み取りの記録 `kura.read`）がそろっていれば読まずに使える。M12 で内容が変わると別の台帳の行になり、自然に解き直しになる。
  - 読んだときの記録（デコーダの識別子・再現の規約・値のダイジェスト・環境）は、事実の行（`media_facts`）に残す。
  - 再現を保証しないデコーダ（Platform・External・resvg）の結果も「その環境で読んだ事実」として持ち、OS の更新では解き直さない。解き直すのは、形式ごとの段の順のデコーダの識別子が変わったとき（settings の `analysis.decoders`。現在のセットにないデコーダで読んだもの・並びが変わった形式で失敗していたもの・読まずに形式から書いたもの。解析のジョブが組を作ったときに比べる。固定の段のデコーダだけの指紋 `analysis.pinned` は起動のスレッドが `CodecSet::pinned()` から作って比べ、変わっていれば解析のジョブを投入する（M16 段 5。固定の段のリーダーを替えた更新のあと、取り込みも保存もしなくても読み直すため））と、計画の指紋（`analysis.plan`：計画・投影・ドット絵の規則・読み取りの記録のバージョンと、種類ごとの ID・バージョン・既定の引数、形式ごとの扱い（JPEG は形式から、HEIC・HEIF は見出しで決める。決定 15））が変わったときだけ。デコーダの識別子が変わって戻したものは、同じ内容の結果がそろっていても使い回さずに読み直す（結果を使い回すのは、それを読んだデコーダ（事実の `decoder`）が現在のセットでその形式を読むもののどれかのときだけ）。投影（事実の列の作り方）だけが変わったときは、読み直さずに結果の表から作り直す（作り直しのフラグ `analysis.reproject` があるときだけ）。

```rust
impl Engine {
    pub fn analyze<A: Analysis>(&self, v: &Value, p: &A::Params, mon: &dyn Monitor) -> Result<A::Output, EngineError>;
    pub fn analyze_dyn(&self, req: &AnalysisRequest, v: &Value, mon: &dyn Monitor) -> Result<Analyzed, EngineError>;   // ID・バージョン・引数の JSON から
    pub fn analyze_many(&self, v: &Value, reqs: &[AnalysisRequest], mon: &dyn Monitor) -> Vec<Result<Analyzed, EngineError>>;
    pub fn analysis_catalog(&self) -> Vec<AnalysisDescriptor>;   // 内部用を除く
}
```

値だけを受ける（ファイルを読むのは kura-core。読んだときの `DecodeStamp` を一緒に記録する）。型付きの `analyze` も `analyze_dyn` と同じ経路（引数の正規化と範囲 → 受け付ける種類 → 値の上限 → 見積もり）で確認し、正規の形から読み直した引数で解くので、同じ要求なら同じ結果・同じエラーになる。`Estimate` の `bytes` は解く前に上限と照合する（`cost` は本番では使わず、ファズで重い解析をスキップする目安と E24 の中止の回数の下限に使う）。

### 11.2 操作が解析を申告する API

- 操作は `Op::NEEDS`（申告しうる (ID, バージョン) の一覧）と `Op::needs(p, 入力の形) -> Vec<Need>`（どの入力にどの解析を、どの引数で）を申告する。実行器は `compile` で申告を確認し（`NEEDS` にある・登録済み・入力の種類を受け付ける・引数が正規・見積もりが上限内）、描くときに各ノードの `apply` の前に解いて、`ApplyCx::analysis::<A>(入力, 値, 引数)` で `Arc<A::Output>` を渡す。申告していない解析を使うと `Internal`。描く前に解いていない解析をその場で解いたときも `Internal`（申告と使い方の食い違い）。外したノードは解かない。`Lift::PerFrame` の操作は申告できない（登録で拒否する）。申告は操作のバージョンごとに固定し、今のバージョンの操作は解析の今のバージョンを申告していなければならない（`Engine::new` の `check_current_needs`。旧バージョン・退役したバージョンの操作は除く。試験用の `with_registries` は確認しない）。申告される解析のバージョンを上げるときは、申告する操作のバージョンも上げて、新しいバージョンで今のバージョンの解析を申告する（§8.4）。
- 段 8 で、`audio.normalize` v1 は内部用の `audio.loudness_gating` を、`image.trim_alpha` v1 は `image.opaque_bounds` を申告して使う形に移した（値は同じで、操作のバージョン・ゴールデンは変えていない）。表示する値（`audio.loudness`・`image.opaque_bounds`）と操作が使う値は、同じ関数を通るので必ず一致する（E26）。
- 実行器は解いた結果を `Solver` で受け渡す（既定の `Solve` はその場で解く。テストは記録・ダミーの値の差し替えに使う。E26）。段 10 のノードのキャッシュはこの API を使わず、`Engine::render_cached` の中で（入力の指紋, ID, バージョン, 正規の引数）のキー（§12.2）で値と同じ表から引き、該当すれば解かない（Solver の trait は変えていない。`render_with_solver` はキャッシュを使わない）。正規化の目標だけを変えると、2 回目からは計測を解き直さない（`analyses_are_reused_when_only_params_change`）。操作が使うのはメモリ上で解いた結果だけで、DB に置いた結果は使わない。

### 11.3 画像の解析（どれも整数だけ。タイルごとに数えて和・和集合でまとめるので、スレッド・タイルの分け方によらない）

| 解析 | 引数 | 結果 | 利用側 |
|---|---|---|---|
| `image.alpha` | なし | `kind`（none / binary / partial）、透明・半透明・不透明の画素数、フレームの列で覆われない画素数 `uncovered`（kind に効く） | 市松模様の表示、保存の前の警告（`AlphaOutput::loss_in(MetaCaps.alpha)`：二値になる・消える）、検索 |
| `image.opaque_bounds` | `threshold`（0〜254、既定 0。トリムと同じ） | `canvas`・`union`（全部透明なら null。アルファのない形式のフレームの列はキャンバス全体：トリムが何もしないことに合わせる）・`frames`（フレームごとの矩形） | トリム（申告して使う）、余白の表示 |
| `image.colors` | なし | 色の数（257 で打ち切り）、256 色以下なら色の並び、`visible`（α = 0 をひとつにまとめた数）、`paletteLossless`、Indexed8 のパレットの `len`・`used` | PNG-8・GIF の候補、検索 |
| `image.pixel_scale` | なし | 軸ごとの `k`（倍率）・`phase`（位相）・`lines`、`lossless` | ドット絵の表示（最近傍）、「1/k に戻す」 |
| `image.sprite_grid`（推定） | なし | 背景（透明か四隅の色）、`best`（`sprite.split_grid` にそのまま渡せる `GridParam`、列・行・内容のあるセルの数・当てはまり方）、候補 3 つまで | 分割の候補 |
| `image.histogram` | なし | R・G・B・輝度 Y の 256 のビンの数（`u64`）と数えた画素の数 `count` | 自動補正（`adjust.auto_levels`・`adjust.auto_white_balance` が申告して使う）、［自動］、表示のヒストグラム（数える関数を共有） |
| `image.dehaze_atmos`（内部用） | なし | 大気光 `airlight: [f64; 3]`（各チャンネル `[0.05, 1.0]` クランプ。全面透明は `[1.0, 1.0, 1.0]`） | かすみの除去（`adjust.dehaze` v1 が申告して使う。E26） |

- **dehaze_atmos**（M33a。§27・ADR-292）：1 枚の画像だけを受ける内部解析（`INTERNAL = true`、`Numeric::Float`）。タイル幅 `TILE = 256` に整合する 8×8 ブロックごとに非透明画素（16 ビットは元の深さ `a != 0`）の最小チャンネル `dark` と平均 RGB（8 ビットは `up8` で 16 ビット尺度へ揃え、グレーは `R = G = B`、Indexed8 はパレット色）を 64 タイルバッチで並列走査し、一意全順序 `(dark DESC, luma DESC, by ASC, bx ASC)` で上位 `0.1%`（`max(1, ⌈valid_blocks / 1000⌉)`）を選んで厳密 `u64` 整数和から `[0.05, 1.0]` の大気光を求める。作業メモリは 16384² で `global_heap` 約 84 KiB・64 タイルバッチ集計＋並列一時ヒープ（16 スレッド）込みで約 1.7 MiB（2 MiB 未満）。

- **histogram**（M19 段 5。§19.3）：1 枚の画像だけ（フレームの列は受けない）。アルファ 0 の画素は数えない（16 ビットは元の深さの `a == 0` で除き、色は §5.2 の `⌊(2v + 257)/514⌋` で 8 ビットのビンに落とす。輝度 Y は `luma(down16(r), down16(g), down16(b))`）。グレーは R = G = B = Y。Indexed8 はタイルごとに 256 個の番号の頻度を数えてからパレット（`a != 0`）で畳む（未使用パレットを含めず、Rgba8 に広げて数えた結果と一致）。ライブラリ取り込みの解析計画（`plan.rs`）には入れず、編集時の申告・［自動］・表示のヒストグラムだけで使う。

- **alpha**：16 ビットは元の深さで数える。Indexed8 は使われている番号のパレットの α だけを見る。全部不透明な RGBA は none（形式でなく内容で決める）。
- **colors**：`image.convert` が Indexed8 にするときと同じ 8 ビットの色で数える（速いリーダー `imaging::convert::for_each_rgba8_key` を使い、convert の `convert_pixel` と同じ色になることを単体・E26・素朴な参照で照合する）。256 色以下なら、色は詰めた値の小さい順で、convert が作るパレットと同じ。フレームに覆われない部分は数えない（alpha は数えるので、同じ値で「透明あり・透明な色なし」になりうる）。タイルごとに固定の大きさの表で数え、最後に並べ直す。
- **pixel_scale**（ユーザーの決定）：全行・全列の色の変わり目の位置（合併）の差の最大公約数を倍率 `k`、変わり目の位置の余りを位相 `phase` とする（端の欠けたブロックは数えない）。位相をずらして切り抜いた画像でも倍率が出る。同じ色の連続の長さの最大公約数（以前の定義）は、切り抜きで 1 に落ち、レンガ積みの模様を倍率と取り違える。厳密な定義だけで、JPEG・平滑な拡大・あとから書き足した 1 点では 1 に落ちる（許容差つきの推定は、それを使う機能を作る段で別の解析にする）。最近傍で k 倍すると `k`・`phase` がちょうど k 倍になり、`lines`・`lossless` は変わらない。変わり目が 1 本以下の軸は null。フレームの列は各フレームの中だけで比べ、キャンバスの座標で合併する（フレームの縁と覆われない部分の境は変わり目に数えないので、同じ見え方の 1 枚の画像と結果が違いうる。例：キャンバスの (1, 1) に置いた 4×4 の赤のフレームは null、同じ見え方の画像は k 4・位相 1）。
- **sprite_grid**：透明（なければ四隅と同じ背景色）を空とし、軸ごとに周期で畳んで「詰めた格子・周期の格子」を作り、整数の順位（内容のあるセルの多さ、セルの数、余白の整い方、空の割合、当てはまり方、位置、幅、周期）で 1 つ選ぶ。内容のあるセルが 2 つ以上の格子だけ。周期の上限 4,096・候補 3 つはバージョンに凍結する定数。推定（合成のシートで確認した。ラベル入り・はみ出しなどの実物では外れうる。内容がセルの縁に届かないシートでは、セルの大きさが画素から決まらない）。背景色のシートでは `split_grid` の `skipEmpty`（透明しか見ない）が背景だけのセルを残す。フレームの列は受けない（1 枚の画像だけ）。
- **ドット絵かどうか**の判定は解析に入れない。M11 で kura-core の `analysis::facts::pixel_art_v1`（純粋な関数。バージョン `PIXEL_RULE` = 1）が、倍率（pixel_scale）・見える色の数（colors の `visible`）・半透明の画素の数（alpha の `partial`）と大きさから決める：svg・jpeg はいいえ、aseprite ははい。ほかは「拡大：可逆で、両方の軸が 2≤k≤64、元の大きさ（各辺 / k）が 4px 以上」か「等倍：見える色が 64 色以下・半透明の画素なし・長辺 512 以下」ならはい、どちらでもなければいいえ、材料が足りなければ決めない（NULL）。JPEG と、見出しでアルファがないと分かった HEIC・HEIF は読まずに形式から「いいえ」（アルファのある HEIC・HEIF は読んでほかの画像と同じ規則で決める。決定 15）。規則・定数を変えたら `PIXEL_RULE` を上げる（読み直さずに結果の表から事実を作り直す）。表示の実効値は「利用者の設定 ?? 自動の判定 ?? 偽」、検索は「利用者の設定 ?? 自動の判定」で、どちらもないものは検索の肯定・否定のどちらにも入れない（docs/data-model.md §4、docs/search-query.md §4）。
- フォント・3D の情報（書体名・字数、頂点数・大きさ）は kura-engine の解析（値を受ける）ではない。フォントは kura-mac の CoreText（`kura_probe` の種類 3）、3D は kura-engine の `model::read_info`（glb の JSON のチャンクだけ。§9.10）で読む。
- 速さ（16384²、release・16 コア、負荷のある中の目安）：alpha 15〜41 ms、opaque_bounds 約 33 ms、colors 5〜82 ms（最悪は画素ごとに色が違う形）、pixel_scale 53〜168 ms、sprite_grid 139〜218 ms。値の大きさに比例する確保はしない。

### 11.4 音声の解析

| 解析 | 引数 | 結果 | 利用側 |
|---|---|---|---|
| `audio.loudness` | なし | `integrated`・`range`（LRA）・`samplePeak`・`truePeak`・`momentaryMax`・`shortTermMax`。どれも `Level`（計測できた値か、計測できない理由） | 表示・検索、正規化の値と一致（E26） |
| `audio.loudness_gating`（内部用） | なし | 積分・ピーク・ブロックのパワーの列・計測できるか | 正規化（申告して使う） |
| `audio.peaks` | `finest`・`coarsest`（256・1,024・4,096・16,384・65,536 から。既定は 5 レベルとも） | 1 ビンあたりのフレーム数ごとの min/max（i16）のレベル（バイナリ `kura-peaks`） | 波形の表示（M11 の kura:// /peaks） |
| `audio.silence` | `thresholdDb`（−120〜0、既定 −60） | 音のある範囲 `content`（全部無音なら null）・前後の無音の長さ・クリップの列の数・1 を超えるサンプルの数・NaN と ∞ のサンプルの数 | 自動トリム、警告 |
| `audio.loop` | なし | ループ点（書き出しと同じ判定）・マーカー（位置の順、1,024 個・名前 256 バイトまで）・落とした数 | ループの表示と試聴 |

- **loudness_gating**：見積もりは、計測できないレート（3,363 Hz 以下。`loudness::measurable_rate`、K 特性を作れる境と同じ関数）ではブロック 0 個として数える（段 6 で描けた低いレートの長い音声の正規化を、計画で拒否しないため。描くと入力のまま `LoudnessUnmeasurable`）。
- **loudness**：段 6 の `loudness::analyze`（BS.1770。正規化と同じ関数）に、LRA・最大のモーメンタリ・最大の短期を足した。理由は優先の順に nonFinite（NaN・∞ を含む）・lowRate・tooShort・silent（計測するチャンネルのブロックのパワーがすべて 0）・belowGate。積分と最大のモーメンタリは 4 区間（400 ms）、LRA と最大の短期は 30 区間（3 秒）より短いと tooShort（区間は ⌊(fs + 5)/10⌋ サンプル）。400 ms より短い効果音は、規格どおり積分ラウドネスを出さず、ピークだけを出す（ユーザーの決定。正規化 v1 が何もしない条件と一致する）。最大のモーメンタリ・短期はゲートなしの最大。
- **LRA**（EBU Tech 3342 v4。ユーザーの決定で規格どおり 0.1 秒ごと）：短期ラウドネスを 30 区間（3 秒）の窓で 1 区間（0.1 秒）ずつずらして取り、−70 LUFS の絶対ゲートと「平均 −20 LU」の相対ゲート（どちらも「≥」。積分ラウドネスのゲートは BS.1770 の「>」のまま）を通した値の、10 と 95 パーセンタイル（順位は補間なしの ⌊((n − 1)·p + 50)/100⌋）の差。EBU の試験 1〜4（10・5・20・15 LU）は 48 kHz・44.1 kHz でちょうどの値。libebur128・ebur128 クレート・ffmpeg の `loudnorm`（libebur128 の移植）は短期を 1 秒ごとに取るので（規格の「2.9 秒以上の重なり」を満たさない）、音楽では 0.1〜0.4 LU 違う。ffmpeg の `ebur128` フィルタは 10 Hz で取り、kura と同じ値になる（1 秒ごとにした内部の関数は、dev 依存の ebur128 クレート（=0.1.10。libebur128 の移植）と 1e-6 LU で一致する）。EBU の試験 5・6 は実際の番組の音声なので、テストにない。
- 段 8 で `loudness::analyze` を値を変えずに速くした（K 特性・トゥルーピーク・サンプルピーク・有限の確認を 1 つの `par_blocks` で。段 6 の実装をテストの参照に残し、ビット一致を確認する）。5 分の 44.1 kHz ステレオで 0.109 → 0.061 秒（16 スレッド）。IIR を時間で割る並列化はしない（値が変わる）。
- M13 段 1：ラウドネスの走査は窓を順に受けるカーネル `LoudnessScan`（チャンネルごとの K 特性の状態・区間のパワー・直前の 11 サンプル・ピーク・有限か）にした。`analyze`・`analyze_detailed` は値をストリームの窓（16 チャンク）で渡し、`audio.loudness_gating` はストリームの解析（`Analysis::stream`）として範囲の描画のストリーミング求解に使う。どの切り方でも段 6・8 とビット単位で同じ（`scan_by_windows_equals_the_reference`）。release・16 スレッドで 5 分の 48 kHz ステレオ 0.096 秒、60 分 1.9 秒（`bench_analyze_against_reference`）。`Measured::gain_to` は、厳密な解の候補を全部集めてから選び（解があれば `integrated_at` を呼ばない）、なければ近似の候補を今の順で評価する形にした（値は同じ。解があるとき O(n log n)。解のない場合（目標がゲートの跳びに落ちたとき）は近似の数 × O(n) のまま）。
- **peaks**：16 ビットで書き出すときと同じ格子（`pcm::quantize(x, 16)`）で i16 の min/max を取る。サンプルから作るのは最も細かいレベルだけで、上のレベルは下のレベル 4 つから作る（整数なので並列・ターゲットで変わらない）。NaN は 0 として含め、ビンの数は ⌈N / B⌉。`kura-peaks` バージョン 1：ヘッダ 32 バイト＋レベルの表（1 レベル 24 バイト）、データはビンが外側・チャンネルが内側の [min, max] の i16（リトルエンディアン）、レベルの間は 8 バイト境界まで 0 で詰める。5 分の 44.1 kHz ステレオで、5 レベル 550,872 バイト・4,096 以上の 3 レベル 34,024 バイト。リーダー（`from_canonical`）はファズにかける（`decode_peaks`）。
- **peaks の部分更新**（M13 段 1）：処理はチャンクの番号ごと（全チャンネル）。どのレベルのビンもチャンクの中で閉じるので、変わった区間に掛かるチャンク R（長さが変われば新旧の最後のチャンクから先も）だけをサンプルから作り直し、ほかは前のレベルからコピーする（`peaks::patch`、ストリームに載せる `peaks::Patcher`。セッションは `Engine::stream_audio` に R の区間を渡して、表示の外の変わった区間も修正できる）。整数だけなので結果は `compute` と同じ（E40）。
- **peaks の分割の部分更新**（M13 段 4。エディタの波形のレベル。§12.12）：`peaks::PeaksPatch` は `Patcher` と同じ規則（R のチャンクだけをサンプルから作り、ほかは前のレベルからコピーする）で、前のレベルを `Arc` でコピーせずに持ち（`PeaksPatch::new`。前のレベルなしは `fresh` で、R は全部）、R のチャンクを何回にも分けて受ける：表示の値のチャンクは `feed_chunk(番号, チャンネルの列)`、ストリームの窓は `partial()`（`AudioSink`。`begin` で形を確認し、`finish` は何もしない）で渡し、混ぜてよい。`missing`・`missing_spans` がまだ受けていない R、`fresh_bytes` が作った部分のバイト数（予算に数える）、`target` が R。R を受け切ったら `assemble` でレベルを組み（受け切っていなければ `Internal`）、結果は新しい値を `compute` したものと同じ（E46）。`Patcher` と既存の関数・値・ゴールデンは変えていない。
- **silence**：どれかのチャンネルで |x| が閾値を超える最初と最後のフレーム（NaN は無音、±∞ は音あり）。クリップは 16 ビットの格子の同じ端に 3 サンプル以上続く列（Audacity の既定と同じ）。閾値の dB を倍率に変換するのが浮動小数なので、数値の性質は Float。将来の無音のトリムは同じ解析を同じ閾値で申告する（E26：解析の範囲でトリムすると、余白が 0 になる）。
- **loop**：`writable_loop`（`start < end ≤ 長さ`。書き出しと同じ判定）を通したループ点。表示するループ点と保存されるループ点が一致する。
- 速さ（5 分の 44.1 kHz ステレオ、release・16 コア）：波形のレベル 1.8 ms・ラウドネス 45 ms・無音 18 ms、4 つで 66 ms（1 スレッドで 0.47 秒）。WAV の読み取りを含めて 0.19 秒、FLAC で 0.42 秒（§16 の「5 分の曲の解析 2 秒」）。
- **ストリーミングで解く**（M13 段 2。ADR-174）：表示の 4 つ（peaks・loudness・silence・loop）と `loudness_gating` は `Analysis::stream` を持ち、長さの決まった形（`Exact`）と長さが上限しか分からない形（`AtMost`。実際の長さとメタデータは `AudioStream::finish` に渡す `StreamEnd`）の両方でストリーミングで解ける。結果は `run` とビット単位で同じなので解析のバージョンは上げない（E35）。peaks はチャンクに揃ったところまでを最も細かいレベルに足して半端な残りだけを持ち、上のレベルは `compute` と同じ式で組む。上限の形は最も細かいレベル（256）から作り、終わりの長さの引数に `Peaks::coarsen`（細かいレベルを落とすだけ。`compute` と同じ）で合わせる。silence は状態（`ChannelState::scan`）を `run` と共有し、loop は終わりのメタデータと長さから読み（`read_parts`）、ラウドネスの上限の形は `LoudnessScan::open` で受けて `finish_at` に長さを渡す。`Engine::analyze_stream`（`analysis::stream::AnalysisFan`。`DecodeSink`）は 1 つのストリームを複数の解析へ同時に渡し、`analyze_many` と同じ形の結果を返す（要求ごとの確認は `prepare` と同じ順で形に対して。1 つのストリームのエラーはその要求だけ、中止は全体を止める）。解析のジョブは音声をストリーミングで解くので（kura-core の `solve_stream`）、1 件のメモリは長さによらない（`mem_smoke` の `audio_60min_analyze_stays_within_n`。release・M4 Max・3 スレッドで、60 分の 48 kHz ステレオの 16 ビットの WAV が通し 12.7 MiB（見積もり 19.0 MiB。値なら 1,318 MiB）・3.5 秒）。長さの上限は `Limits`（48 kHz で 3 時間）だけになった。5 分の 44.1 kHz ステレオは `bench analyze`（アプリのコーデックセット・12 スレッド）で 1 件 p50 134 ms・最大 366 ms（WAV・FLAC）、ジョブ全体のピーク 24.8 MB（NFR-15 の 2 秒の中。再計測は段 7）。

### 11.5 テスト

- 適合（`tests/analysis_conformance.rs`）：登録されたすべての解析の例で、スレッド 1・3・16 で同じ結果（E1）、中止で `Canceled`（E24）、上限（E25）、正規の形の往復、引数の検証、受け付けない種類。
- ゴールデン：`goldens-analysis/<ID>/v<バージョン>.jsonl`（1 行に `{"digest","input","name","output"?,"params","target"}`。`output` は JSON で 2 KiB 以下のときだけ書く。`target` は `numeric_for`）。追記だけ（`scripts/check-goldens-append-only.sh` が見る）。足りない行は `KURA_BLESS=1 cargo test -p kura-engine-tests --test analysis_golden`。
- E26（`tests/analysis_ops.rs`）：(a) 登録されたすべての操作の例で、申告した解析を実行器が渡した値と `Engine::analyze_dyn` で別に求めた値が一致し、ダミーの値を渡すと出力が変わる（申告した解析を実際に使っている）。ダミーの値は欄ごと（`FAKES`。JSON は欄を書き換え、バイナリは型付きの値を `Perturb::Typed` で変える）で、操作が読むと申告した欄（対の表の `reads`）はどれかの例で出力を変え、読まない欄はどの例でも変えない。ダミーの値が読めない・元と同じなら、テストのエラーとして止める。`NEEDS` の各 (ID, バージョン) は、どれかの例の計画に載らなければならず、`NEEDS` のある操作で計画が空になる例は、理由つきの許可の一覧 `EMPTY_PLAN` に載せる（今は `image.trim_alpha` の `rgb-is-untouched`：アルファのない形式は解かない。一覧にない空の計画も、空でない計画の古い行も失敗）。音声の操作はカーネル（`audio_kernel`）の経路も同じダミーの値で照合する（`kernel_registry`）。`src/ops/**` が申告で受け取るべき計算（解析の `run`・`analysis::loudness`・`imaging::bounds` の範囲・`Engine` と `analyze`・`analyze_many`）を直接呼ばないこと、`analysis` を別名にする `use` がないことを、ソースの走査で確認する（関数の名前は呼び出し・`use`・パスのときだけ拒否し、変数・欄の名前は拒否しない。型の名前はどこでも拒否する。テストのモジュールは属性を挟んでも名前が何でも除く。部品として使うものは理由つきの許可の一覧 `DIRECT_OK`）。(b) 意味の対の表（`tests/analysis/pairs_{image,audio}.rs`）：トリム ↔ opaque_bounds、正規化 ↔ loudness・loudness_gating、convert ↔ colors（パレットが同じ）、convert ↔ alpha（形式の能力）、最近傍の resize ↔ pixel_scale、split_grid ↔ sprite_grid（推定した格子で分けると内容を落とさない）、trim ↔ silence、set_loop ↔ loop。(c) 網羅の検査：登録されたすべての解析は、対の表か「対のない解析」の表（今は `audio.peaks`）に載る（どちらにもなければ失敗）。対の表の行は (操作, バージョン, 解析, バージョン, reads, 検査) で、操作の今のバージョンと申告のある旧バージョンをすべて照合し、解析は登録表で引く（型の名前で引かない）。
- 境目のテスト：ゲートの「ちょうど」（LRA の相対ゲートの「≥」、積分の絶対ゲートと相対ゲートの「>」と `gain_to` の区間の端）、LRA の相対ゲートの平均が絶対ゲートを通ったブロックだけで取られること、colors の 256 色ちょうど・257 色ちょうど（1 タイル・タイルをまたぐ）、`kura-analysis-v1` の式の凍結（`analysis::tests::digest_formula_is_frozen`）、型付きと ID からの API の一致と低いレートの正規化（`tests/analysis_core.rs`）。境目の例（pixel_scale の lossless 偽・片方の軸だけ null、colors の visible < count、NaN・∞ を含む音声、逆向き・範囲の外のループ点など）もゴールデンに凍結した。
- ファズ：`testing::fuzz_decode` は読めた値に、見積もりの計算コストが 2²⁴ 以下のすべての解析を適用し、結果が見積もり以下であることを確認する。

## 12. 実行・プレビュー・セッション

段 10 で、ノードのキャッシュ・差分の計画・範囲・変わった範囲・プレビューのレベル・エディタの表示の経路・メモリの予算・予約の部品・セッションを入れた（ADR-154）。詳しい規約は各ソースの冒頭（`crates/kura-engine/src/render/*.rs`・`session/*.rs`・`budget.rs`・`monitor.rs`、`crates/kura-core/src/edit/runtime.rs`）に書き、ここは要点だけ。

### 12.1 API の一覧

```rust
impl Engine {   // 段 8 までにあるもの
    pub fn load(&self, raw: &[u8]) -> Result<Graph, EngineError>;               // 読み込みとスキーマの移行
    pub fn compile(&self, g: &Graph, input_shapes: &BTreeMap<InputId, Shape>) -> Result<Plan, Issues>; // バージョンの解決・引数の移行と検証・形の推論・解析の申告・資源の見積もり
    pub fn render(&self, plan: &Plan, inputs: &BTreeMap<InputId, InputValue>, mon: &dyn Monitor) -> Result<Rendered, EngineError>;
    pub fn render_with_solver(&self, plan: &Plan, inputs: &BTreeMap<InputId, InputValue>, mon: &dyn Monitor, solver: &dyn Solver) -> Result<Rendered, EngineError>;   // 申告した解析を解く API（§11.2）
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
    pub fn stream_audio(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, output: OutputId, spans: Option<&Spans>, sink: &mut dyn AudioSink, mon: &dyn Monitor) -> Result<StreamStats, EngineError>;   // §12.5（ストリーム）
    pub fn digest_audio_output(&self, plan: &Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &mut NodeCache, output: OutputId, mon: &dyn Monitor) -> Result<Digest, EngineError>;   // §8.6
}
impl Engine {   // M13 段 3 で足したもの（保存をストリーミングで書く）
    pub fn output_stream<'a>(&'a self, plan: &'a Plan, inputs: &BTreeMap<InputId, FingerprintedInput>, cache: &'a mut NodeCache, output: OutputId, mon: &dyn Monitor) -> Result<OutputStream<'a>, EngineError>;
    // OutputStream: AudioProducer（info・produce(spans, sink)・digest）・warnings()・stats()。ストリーミング求解の結果を呼び出しをまたいで持つ
}
impl Plan {     // M13 段 4 で足したもの（音声のエディタ。§12.8・§12.12）
    pub fn time_chain(&self, output: OutputId) -> Option<Vec<TimeLink>>;   // 出力のポートから入力 0 を逆にたどった時間の写像の連鎖（入力 → 出力の順。出力が入力そのものなら空）
    // TimeLink { node, op, enabled, time: TimeMap（外したノードは Identity）, input: Shape, output: Shape }。出力がない・入力のないノードに着いたら None
}
// M13 段 4：TimeMap::pos_end（区間の終わり（含まない位置）を写像する。Segments の終わりちょうども写像する。前は private の end）・back・back_end
// （写像した先の位置・区間の終わりを写像する前へ戻す。Segments は写像した先の区間から戻し、Rate { from, to } は round_half_even(pos × from / to)。
// 区間の外・Unknown・Reset・あふれは None）。CacheLease::set_extra(bytes)・extra()（キャッシュの外で保持量。§12.10）。
// analysis::audio::peaks::PeaksPatch（波形のレベルの分割の部分更新。§11.4）。EditSession::merge_preview_as_params(node)（今の仮の値のまとめのキーを
// Params(node) にする。§12.12）。
// CacheLease::open(budget, cache, want)・settle(cache)。書き出しは今は CodecSet::encode_bytes（§9.1。EncodedStamp を返す）。
// M13 段 1：EstimateSpec::area(output, area)・EstimateSpec::stream(output)（§12.10）、PartialValue の音声の API（audio_valid（ChunkSet）・audio_read・audio_chunk・shares_audio_chunk・
// resident_bytes。§12.8）、audio::stream の AudioSink・StreamInfo・PcmDigest・STREAM_CHUNKS、解析のストリームの API AudioStream（Analysis::stream）。
```

- `render`・`render_with_solver` は値も型も段 8 のままで、キャッシュなしの正（保存・一括・作り直しの照合）として残す。エディタの経路は、表示が `render_view`（§12.8。中で `delta`・`render_area`・`refine` を使う）、等倍の全体の値（照合のダイジェストなど）が `render_cached`、スポイトが `spoit`。どの経路も値は `render` と同じ（E1・E4。表示の値は表示する範囲のタイルで）。
- `render` は使い終えた中間の値を、最後の利用側（出力が使う値は落とさない）のあとで落とす。進捗（`Monitor::progress`）は、始めに (0, 合計) を出し、ノードごとに推論の計算コスト（`Inferred::cost`）の累積を出す。
- `Plan` は `Clone` で、ノードを `Arc` のまま共有する（バージョンの違う計画・レベルの計画）。公開の API は `output_shapes`・`node_shape`・`node_needs`・`cost`・`node_key`・`level`・`released_after`・`node_ids`・`shares_node`・`node_inferred`。計画は作ったエンジンに縛られる（§12.3）。

### 12.2 指紋

- 入力の指紋は値のダイジェスト（§8.6）。読むときに必ず取っている `DecodeStamp.value_digest` を使い回す（`FingerprintedInput::decoded`。取り直さない）。テスト・合成の値は `Value::digest`（`FingerprintedInput::new`）。`InputValue` は変えていない。
- 有効なノードの指紋：blake3("kura-fp-node-v1" ‖ ノードのキー（`op::node_key`。§7.1）‖ 規則 u32 ‖ 派生したシード u64 ‖ レベル u8 ‖ 入力の数 u32 ‖ 入力の指紋（`PortRef` の順））。派生したシードは操作に渡すシード（`determinism::seed(ノードの種, 主の入力の元, 操作 ID)`。`render` と同じ式なので元のハッシュも入る）。レベルはノードのレベル（§12.7。継ぎ目までのノードは 0）。ノード ID は入れない（レシピの末尾への連結でずれる）。
- 外したノードの指紋は、入力 0 の指紋そのまま。
- 量子化した出力の指紋：blake3("kura-fp-out-v1" ‖ 出力のノードの指紋 ‖ 量子化のバージョン u32 ‖ ビット u32 ‖ ディザ u8 ‖ シード u64 ‖ 元のハッシュ)（ディザの乱数が元を直接使うので元を足す）。
- 申告した解析のキー：blake3("kura-fp-analysis-v1" ‖ 入力の指紋 ‖ 解析の ID（長さ付き）‖ バージョン u32 ‖ 正規の引数（長さ付き））。
- 派生の指紋：blake3("kura-fp-derived-v1" ‖ 用途（長さ付き）‖ 親の指紋 ‖ 引数（長さ付き））。プレビューのレベルの継ぎ目の縮小は `derive("level", 継ぎ目の指紋, [レベル u8, 規則 u32])`（§12.7）。
- 指紋はメモリの中だけで使い、保存しない。バージョンをまたいで保つ規約もない（シードは `Node.seed` に別に持つ）。`Engine::fingerprints` が、ノードと出力の指紋を描かずに返す。
- 確認（`tests/cache.rs` の `fingerprint_components`）：シード・元・入力の値・有効か・引数・実装のバージョン・入力の順・規則・レベル・キーのどれでも変わり、ノード ID の付け替え・末尾への連結・JSON の空白とキーの順では変わらない。セッションのキーと `compile` のキーが同じ（`session_keys_equal_compile_keys`）。

### 12.3 ノードのキャッシュ

- `render::cache::NodeCache`（エディタのセッションごとに 1 つ。上限はバイト。0 なら何も保持しない）を `render_cached` に渡す。結果は `CachedRender { outputs（値・指紋・ダイジェスト）, warnings, stats, changed }`。値と警告は `render` と同じ。
- 保持するのは、等倍で全体を描いた値（由来 `Origin::Exact`）と、その警告（操作の警告とコピーの警告を分けて）だけ。エラー・中止・部分の値は入れない（中止までに描き終えた前段の完全な値は残る）。無効なタイルのある値も入れない。ヒット・差分の適用・解析・スポイトに使うのは `Exact` だけで、該当したら警告を同じ順で再生する。
  - 由来は `Exact`・`Patched`（前の値に変わった範囲だけを描き直して継ぎはぎしたもの）・`Partial`（範囲だけを描いたもの）・`Scaled`（レベルの計画を範囲で描いたもの）。`Exact` のほかは配信にだけ使い、キャッシュに入れない。
  - レベルの計画のノードの値は、指紋のレベルで等倍と分かれるので `Exact` として入る（等倍の指紋に該当することはない）。
- 申告した解析も、同じ表に（入力の指紋, ID, バージョン, 正規の引数）のキーで入れ、該当すれば解かない（§11.2）。大きさは解析の `estimate().bytes` で数える。量子化した出力も指紋で引く。範囲の描画でストリーミングで解いた解析（ストリーミング求解。§12.5）も同じキーで入れる（`contains_analysis` で引ける）。
- 音声（M13 段 1）：部分の音声の値（無効なチャンクのある値）は入れない。全体を描いた音声は `Exact` で入れ、チャンクの番地ごとに数える。遅延のソースは `Value::chunks` の擬似のチャンク（ソース 1 つにつき LRU の上限）で 1 度だけ数える。中間のノードの窓は編集操作ごとに描き直す（窓は小さく、ソースの LRU に該当するので安い。指紋ごとに有効なチャンクを足していく部分の値のキャッシュは入れない）。
- 出力のダイジェストは `RenderOptions.digests` のときだけ取り、出力の指紋ごとに保持する（出力の項目があるときだけ。入力をそのまま返す出力は毎回取る）。
- 追い出しは使った順の番号（tick。時刻を使わない）の古い順で、表は `BTreeMap`。共有を除いた大きさが上限を超える値は入れない（`stats.refused`）。入れたものがいちばん新しいので、古い固定していないものから追い出す。
- 数え方：共有したタイル・チャンネルは、実体の番地（`Arc`。`Value::chunks`）ごとに 1 度だけ数える。番地は、表がその実体を持っている間だけ数え、項目を消すのと同じ処理の中で数を減らす（解放した番地の使い回しで数を誤らない）。同じ値を 100 回入れても 1 つぶん、ブラシは触れたタイルのぶんだけ増える。入力は自動では数えない：呼び出し側が `register_external` で数えに入れる（コピーを持ち、追い出さない。それと共有する項目は数え直さない）。外すときは、1 つずつなら `unregister_external(&値)`（同じ実体（番地の列）の外の値のうち最後に登録したものを外してコピーを手放し、数えなくなったバイト数を返す。ほかの外の値・項目と共有する部分は残る。登録していなければ None）、すべてなら `clear_externals`。外した値のコピーは手放し、その部分は数えない（外した値は項目にならない。ほかの外の値・項目と共有する部分は残り、項目の部分はほかの項目と同じく追い出せる。追い出しは外の値を見ない）。
- 固定：描く前は「該当する予定のもの」と focus（`RenderOptions.focus`。編集中のノード）の入力・出力を、描いたあと（エラー・中止のときも）は focus の入力・出力だけを固定する。固定したものは追い出さないので、引数を動かしても前段を描き直さない。
- エンジンへの縛り：`Engine` ごとに通し番号を払い出し、キャッシュと計画を作ったエンジンに縛る。別のエンジンのキャッシュ・計画は `Internal`（登録表・上限の違う値を混ぜない）。`clear` は縛りも解く。`render` は計画を縛らない。
- `verify_hits`（テストとファズ）：該当しても描き直してダイジェストと警告を照合し、違えば `Internal`（指紋の抜けを見つける。`verify_hits_detects_a_wrong_entry`）。
- 前回の出力：ノードごとの前回の描画（`LastRun`：実装・型付きの引数・キー・入力の指紋・規則・派生したシード・レベル・出力の指紋・警告。差分の適用に使う。`render_cached` と、`render_area` のヒットしたノード・全体で描いたノードで更新する。範囲だけを描いたノードは更新しない）と、前回の `render_cached` の計画・入力の（指紋, 元）・出力の値（変わった範囲に使う。容量に数えず、上限 0 でも持つ）を持つ。
- ヒットしたノードより前にある外れたノードは、値が要らなくても描き直す（警告を再生するため。強い上限で上流が先に追い出されると無駄が出る。改善の余地）。
- 実測（M4 Max・release。`tests/cache.rs` の `bench_cache`。4096² の RGBA8 に反転 20 個のチェーン）：キャッシュなし（ダイジェスト込み）65〜70 ms、冷えたキャッシュ 35〜41 ms（ダイジェストあり 67〜69 ms）、温まったキャッシュ 0.009 ms、10 番目を変えて 11 個を描き直す 24.8 ms、指紋だけ 0.004 ms。

### 12.4 差分の計画と差分の適用

- `Engine::compile_snapshot(snap, input_shapes, prev)`：セッションのスナップショット（§12.12）から計画を作る（描かない）。`prev` は前に作った計画で、同じエンジンのレベル 0 のものだけを使う。ノードごとに次の順で試す。
  1. キー・入力・入力の形が前と同じ：前の計画のノードを `Arc` のまま共有する（形が前と同じになったところで、後ろの推論は打ち切られる）。
  2. キーが同じで入力の形だけが違う：読んだ引数を使い回し、推論だけし直す。
  3. 追記（前の計画の元のスナップショットとの違いが `NodeChange::Appended`）：足した要素だけを `Op::parse_appended` で読む。外していない・持ち上げていない・入力の形が前と同じなら、推論も `Op::infer_appended` で追加分だけ（使えなければ全体で推論する）。
  4. ほか：`compile` と同じ経路（resolve・parse・infer）。
- どの経路でも、計画（各ノードの形・写像方法・計算コスト・申告・キー、出力の形、最後の利用側、指摘）は `compile(&snap.to_graph(), …)` と同じ（`compile_snapshot_equals_compile`）。
- 追記の見分けは、前の計画が持つ元のスナップショット（`compile_snapshot` で作った計画だけが持つ）との `Snapshot::diff`（`Arc` の同一性）で行う。`compile` で作った計画を渡すと、共有と推論のやり直しは効くが、追記の速い経路は効かない。移行したノード（実装のバージョンが文書のバージョンと違う）は全体で読む。セッションのキーは、この登録表の `append_field` と食い違わないときだけ使い、食い違えば求め直す。
- 差分の適用（`render_cached` の外れの経路。`render_area`・`render_view` の全体で描くノードも同じ経路。§12.5）：次のすべてが成り立つとき、前回の出力に `Op::apply_appended_with_inputs`（既定は `Op::apply_appended` へ委譲）を適用し、`Exact` としてキャッシュに入れる（E21 で、全体を再適用したものとビット単位で同じ）。
  - 持ち上げない・先に解く解析がない・メタデータの写像が `MetaAccess::Map` で `time` が `Identity` かつ `space` が `Identity` または `Reset`（M24 段 3。`Reset` でも `run_appended` が元の入力 0 から `with_mapped_meta` を組み立て修正するため完全一致する）。
  - 前回の描画（`LastRun`）と、実装（ID・バージョン）・規則・派生したシード・レベル・入力の指紋が同じで、キーが違う。
  - 前回の出力（`Exact`）がキャッシュにある（引いても使った順は変えない。使えなかったときに追い出しの順を変えないため）。不透明キャッシュ状態（`Applied::state: Option<Arc<dyn OpState>>`）が紐づいていれば併せて渡す（容量不足で `OpState` が落ちていれば `None` となり操作側が `None` を返して全体再計算へ安全退避する）。
- 警告は [前回の操作の警告 ＋ 追加分の操作の警告 ＋ 写像の警告] で組み直す（全体を再適用したときの順と同じ。`appended_warnings_follow_the_full_order`）。`verify_hits` なら全体で描き直して照合する。描いた数は `CacheStats::appended`。
- 描画のノードの引数を変える編集操作・置き換えでは、引数を全体で読み直す（`compile` と同じ時間）。
- 呼び出し側（M12）は、バージョンごとに計画を残すのがよい：5 万本のブラシの文書の取り消しで、最新の計画だけを渡すと描画のノードを全体で読み直して 235／258 ms（p50／p95）、取り消した先のバージョンの計画を渡すと 0.07／0.13 ms（`tests/bench_append.rs`）。
- 実測（M4 Max・release・3 スレッド。`tests/bench_append.rs`）：4096² にストローク 1 本（500 点）を足す差分の計画は 0.02〜0.04 ms、セッションの編集操作は 0.01〜0.03 ms で、前のストロークの本数（0・999・5 万本）によらない。5 万本の文書を最初に開いたときは、計画 255〜270 ms・描画 980 ms。

### 12.5 範囲と範囲の描画

- 範囲の型（`render::region`）：`Area`（`Empty`・`All`・`Pixels`（フレームの番号ごとの矩形の集合 `Rects`。64 個を超えたら外接矩形に畳む。外接矩形の幅・高さは u32 で上限に達するので、畳んだ矩形が元の矩形をすべて覆わなければ（遠く離れた矩形の並び）フレーム全体にする）・`Samples`（音声のフレームの区間 `Spans`。64 個を超えたら 1 つに畳む））。どれも保守的（大きめでよく、小さすぎてはいけない）。座標系は §5.2。タイルの集合は `Tiles`（1 辺を持つ格子）と、フレームごとの `FrameTiles`。トリムしたフレームの列はフレーム単位の全体で扱う（段 10）。
- `Reach`（`Op::reach`・`Op::reach_for` の申告。出力が各入力ポートのどこに依るか）：`Empty`（この入力ポートに一切依らない。M20 段 2）・`Global`（既定）・`Same`（同じ位置の画素）・`Neighborhood`（近傍畳み込み。M19 段 3）・`Affine`（平行移動・反転・90° の回転。逆写像は m⁻¹。入力の外に写る出力の画素はどこにも依らない）・`Resample`（最近傍の番号、平滑な重みの範囲）・`Rotate`（任意角回転。M19 段 4）・`Transform`（ホモグラフィ。M24 段 1）・`Warp`（制御格子ワープ。M24 段 2）・`SameTime`・`Segments`（トリムの区間のずらし）・`Rate`（多相 FIR の窓）・`Prefix`・`Aligned`・`Window`（状態を運ぶ音声操作。M17〜M18）。`backward`（出力の範囲 → 描くのに要る入力の範囲）と `forward`（入力の変わった範囲 → 出力の変わりうる範囲）を持つ。2 つ目以降の入力ポートも `Op::reach_for` で個別に申告できる（既定は `port == 0` が `Op::reach`、`port >= 1` は `Reach::Global`。M20 段 2・§20.2）。
- `Engine::render_area(plan, inputs, cache, &AreaRequest { output, area }, base, mon) -> AreaRender { output, value: PartialValue, warnings, stats }`（エディタの表示の部品。表示の経路 §12.8 とスポイトが使う）：
  1. 呼び出し側の範囲を、出力のキャンバス（画像・フレームの列は [0, 幅) × [0, 高さ) とフレームの数。大きさの決まっていない軸は上限で切る。音声は長さ。フレーム全体と `All` はそのまま）に切ってから使う（遠い座標の足し算があふれず、畳みで範囲が欠けない。`render_view` の表示する範囲・スポイトの位置も同じ経路を通る）。後ろから、各ノードの要る範囲を集める。画像の範囲の描画を持つノード（有効で、`REGION` が真、申告した解析がなく、全入力ポートの `reach_for` が `Global` でない。0 入力の `image.blank` を含む）は、要る範囲を値のタイルに広げて各入力ポート `k` へ `reach_for(..., k).backward_in` で写像する（M20 段 2）。持たないノードは入力を全体で要る。外したノードは入力 0 へそのまま渡す。キャッシュに `Exact` の値があるノードで止める。
  2. 前から描く。ヒットは値と警告を再生する。範囲を持つノードは、要るタイルだけを `apply_region` で描く（ほかは無効なタイル）。持たないノード（と、継ぎはぎをせず、すべてのタイルが要り、入力がどれも全体の値の範囲を持つノード）は全体を描く：入力がどれも等倍で全体を描いた値なら、`render_cached` の外れの経路と同じ（継ぎ目の縮小の差分（§12.7）・差分の適用（§12.4）・申告した解析のキャッシュ・由来 `Exact` でキャッシュに入れる。cache.rs の `draw_miss`）で描き、ヒットしたノードと合わせて描画を前回（`LastRun`）として保持する（次の差分の適用の前の出力になる）。そうでなければ（入力が範囲の描画で作った値）`apply` で素で描き、入れない。
  3. 継ぎはぎ：`Base { value: 前のバージョンの出力, changed: 変わりうる範囲（§12.6） }` を渡すと、出力のノードは「変わりうる範囲」と「前の値の無効なタイル」だけを描き、ほかは前の値のタイルを共有する（由来 `Patched`）。外したノードを通り抜けた先の、範囲を持つノードにだけ適用する。前の値の形が違うときと、共有できるタイルが 0 のとき（形式・パレットが違いうる）は使わない。それでも継ぎはぎの描画が、前の値の大きさ・形式・パレットが今と違うことで拒否したら（範囲の描画の部品の内部エラー。変わりうる範囲が小さすぎたフラグ）、前の値なしで 1 回描き直す（遅いだけで正しい。数は `AreaStats::rebased`。前の値なしでも同じエラーなら、そのとき返す）。
- 範囲の描画が無効なタイル（申告した依存の外）を読んだら、その描画を捨てて、全体で描き直す（遅いだけで正しい。数は `AreaStats::fallbacks`）。テストは `fallbacks` と `rebased` が 0 であることを、ファズは `fallbacks` が 0 であることを確認する。
- 量子化した出力（音声）は、`render`・`render_cached` と同じく量子化を適用する：量子化した全体が量子化の指紋（§12.2）でキャッシュにあるか、出力のノードを等倍で全体を描けて（由来 `Exact`）要求した区間がすべてのチャンクを覆うときは、`render_cached` と同じ部品 `quantized_output`（なければ量子化して `Exact` で入れる）。そうでなければ、要求した区間のチャンクのうち継ぎはぎで前の値から共有していないものだけに量子化を適用する（全体を量子化してから切らない。入力をそのまま出す出力・外したノードだけのチェーン・キャッシュにヒットした出力のノードも同じ。M13 段 1 の検証後の修正）。`exact()` で取り出す値は `render` の出力と同じ（`tests/region.rs` の `quantized_outputs_match_render`、`tests/audio_region.rs` の `quantized_outputs_keep_only_the_requested_chunks`）。
- 範囲の値（`PartialValue`）はダイジェストを取れず、キャッシュに入らず、保存・一括・解析・スポイトに使わない（全体の値が要るときは `exact()` で、由来が `Exact` のものだけを取り出す）。範囲の描画は、全体の描画が失敗する入力でも通ることがある（範囲の外の内容で決まるエラー）ので、表示にだけ使う。警告は描いたノードとヒットしたノードの範囲だけ（`render` の警告の部分列で、順も同じ）。全体の警告は `render`・`render_cached` が正。
- スポイト（`Engine::spoit`。E23）：等倍の計画の出力の 1 画素を、1×1 の範囲を描いて取得する（前の値は使わない）。画像の外・音声は None。レベルの計画からは取得しない（`Unsupported`）。
- 範囲が効かないチェーン：範囲は、範囲の描画を持つ局所の操作だけのチェーンで効く（大きなシートの一部を等倍で描く、など）。範囲の描画を持たない操作は出力を全体で描き、入力も全体で要るので、それより前のノードも全体を描く。
  - 全体に依る操作（`reach` が `Global`。範囲の描画でも、変わった範囲の推論でも全体）：`image.trim_alpha`（出力の大きさが内容で決まる。後ろからの絞り込みもしない）・`sprite.split_grid`・`sprite.pack_grid`（範囲は後の段）・Indexed8 への `image.convert`（全フレームの色の表に依る）・塗りつぶしを含む `paint.actions`。`audio.normalize` は `reach` が全体（変わった範囲の推論は全体）で、`audio_reach` は同じ位置（計測は申告した解析として先に解くので、範囲の描画を持つ）。
  - `paint.actions` は、塗りつぶしがなくても範囲の描画を持たない（変わった範囲はブラシの区切りの外接矩形の和で絞れるが（§7.1）、描くのは全体。追記は差分の適用が速い経路で、`render_area`・`render_view` でも効く）。後ろに範囲を持つノードが続けば、それは変わったタイルだけを描く（§12.8）。
- **音声の範囲の描画**（M13 段 1。`render/audio.rs`）：
  - 音声の範囲を持つノード：有効で、持ち上げず、出力と入力 0 が音声で、`audio_reach` が `Global` でないもの（`REGION` は見ない）。申告した解析は、キャッシュにあるか、入力が完全な値か、入力をストリーミングで解ける（`Analysis::stream`）ならよい（ほかは全体で描く）。
  - 後ろから：要る区間を出力のチャンクに揃え（[⌊a/C⌋·C, ⌈b/C⌉·C) ∩ [0, n)）、`audio_reach` の `backward_in` で入力 0 へ写像する。後ろからの走査は見積もり（§12.10）と同じ部品（`region_needs`）。
  - 前から：揃えた区間に掛かるチャンクだけをカーネルで描く（`audio::render_chunks`。`passthrough` のずれがチャンクの倍数なら入力の実体（内容・ソースの参照）を共有。数は `AreaStats` の `drawn_chunks`・`shared_chunks`）。ほかは前の値のチャンクか無効。メタデータはカーネルの `meta()`（なければ入力 0 のもの）を付け、写像方法は全体と同じ `apply_node` が再適用する（区間によらず同じメタデータと警告）。すべてのチャンクが要り、入力がどれも完全で前の値がなければ、全体の描画と同じ外れの経路（`draw_miss`）で描いて `Exact` で入れる。描いたあと入力の無効なチャンクを読んでいれば、全体で描き直す（`fallbacks`）。
  - ストリーミング求解：申告した解析の入力が部分の値でキャッシュにもなければ、入力のポートを窓（`STREAM_CHUNKS` = 16 チャンク）ごとに範囲の描画で描いてストリームの解析に渡して解き（`AreaStats::presolved`）、結果をこの描画の中の表とキャッシュに入れる（キャッシュの上限が 0 でも、この描画の中は足りる）。入れ子は計画の長さまで。
  - 継ぎはぎ：出力のノードで、`keep = 前の値の有効なチャンク ∩ 要るチャンク − 変わりうるチャンク`、`draw = 要るチャンク − keep`。画像と違い、要求した区間の外の前の値のチャンクは持ち越さない（窓を動かすたびに表示の値が伸びないように）。`draw` は集合のまま出力のノードのカーネルへ渡す（区間 `Spans` に変換すると 64 個を超えたときに外接の区間へ畳まれ、`keep` のチャンクまで描き直してしまう。上流へ伝える要る範囲は区間で、畳まれても大きくなるだけ）。量子化した出力は、今回描いたチャンクだけに量子化を適用し、前の表示の量子化済みのチャンクには再適用しない（TPDF のディザは冪等でない）。再適用しないチャンクと `AreaStats::reused_chunks` は、描いたあとの値で前の値と全チャンネルで実体を共有したもの（`same_chunk`）で決める（共有すると決めたチャンクを描き直していれば、それにも量子化を適用する。M13 段 1 の検証後の修正）。長さだけが違う前の値も受け、両方にあって長さが同じチャンクだけを共有する（§12.6）。
  - 音声の出力の値は、要求した区間のチャンクだけを持つ（キャッシュにヒットした・全体で描いた出力も切る。量子化のない、入力をそのまま出す出力は共有した実体なので切らない。量子化した値は共有した実体でないので、どの出力も要求した区間のチャンクだけを量子化して切る）。
  - ストリーム（`Engine::stream_audio`）：出力の要求した区間（なければ全体）をチャンクに揃え、`STREAM_CHUNKS` チャンクずつの窓を先頭から順・重ならずに範囲の描画（前の値なし）で描いて `AudioSink`（`begin` → `feed` → `finish`）に渡し、窓を手放す。量子化した出力は窓ごとに量子化する（乱数は絶対位置なので全体と同じ）。メタデータは最初の窓のもの。持つ量は窓 1 つ（ステレオで 8 MiB）× 生きているノード ＋ ソースの LRU で、長さによらない。段 2 のストリームの解析・段 3 の保存がこの API に乗る。
  - 確認：`tests/audio_region.rs`（E37・E38）、`tests/audio_stream.rs`（E39・E40）、`tests/long_audio.rs`（E41）。
  - M13 段 2：`Engine::analyze_stream(reqs, input) -> AnalysisFan`（ストリームの解析のファンアウト。`DecodeSink` なので `CodecSet::decode_stream*` に直に渡せる。`finish(mon)` で要求の順の結果）。`audio::stream::StreamEnd`（ストリームの終わりの長さとメタデータ）。確認：`tests/audio_stream.rs`（E35）、`tests/decode_stream.rs`（E42）。
- 要る範囲をノードごとに値のタイルの格子へ広げるので、チェーンが長いと描くタイルが増える（24MP の局所のチェーンで 1 タイルを要求して、全ノードで 47 枚）。内部のノードの前のバージョンの部分の値（`Partial`）は使い回さず、キャッシュの `Exact` から描き直す（出力のタイルは、表示の経路（§12.8）が前回の表示から共有する）。
- 実測（M4 Max・release。`tests/bench_region.rs`。キャッシュは空）：24MP の局所のチェーン（crop → flip → rotate90 → bilinear 3/4 → convert。出力 4425×2925）で、1 タイル 4.3 ms・1920×1080 の範囲 54.8 ms・全体（ダイジェスト込み）240 ms（3 スレッド。16 スレッドで 3.9・15.0・77 ms）。

### 12.6 変わった範囲

- 2 段で求める（E31）。
  1. 描く前の推論（`Engine::delta(前の計画, 前の入力, 今の計画, 今の入力) -> Delta { nodes, outputs }`）：前後の計画を NodeId で対応させ、ノードごとに変わりうる範囲を保守的に求める（前後を全体で描いた差は、必ずこの範囲に入る）。新しいノード、操作の ID・バージョン、入力のつなぎ、シード、持ち上げ、推論した形・入力の形が違えば全体。規則・レベル・エンジン・元（主の入力のハッシュ。すべてのシードに入る）が違えば全体。入力の値は指紋で比べる。外す・入れるは `effect` と入力 0 の差の和、引数の違いは `param_change`、上流の違いは各入力ポート `k` を `reach_for(..., k).forward_in` で順方向に写像した和集合（引数と上流の両方が変われば和。M20 段 2）。持ち上げる操作の範囲は全フレームに広げる。
     - 上流の全体（`All`）を入力の矩形に開いてから写像する（位置を写像する申告で、広げたキャンバスの縁などを外す）のは、その入力ポートが Indexed8 以外の形のときだけ（ただし `Reach::Empty` はそのポートに一切依らない申告のため空）。前後で形が同じ（`node_delta` が確認する）Indexed8 以外の値は画素（サンプル）とメタデータでしか違えないが、Indexed8 はパレットだけが違いうる（パレットは形に現れない）ので、上流の全体を全体のまま運ぶ（上流でパレットだけが変わると、canvas の縁の番号・出力のパレットも変わる）。メタデータの違いは画素の範囲に入れない（`meta_changed` で別に報告する）。
  2. 描いたあとの絞り込み（`delta::refine`）：手元に持っている前の出力の値と今の値のタイルを `Arc::ptr_eq` で比べ、共有したままのタイル（前の値で有効で、同じ実体）を外す（番地を保持して比べない。前の値がなければ推論のまま）。無効にしたタイルも実体を残す（`Raster::invalidate`）ので、前の値で無効だったタイルは、同じ実体でも共有とみなさない（前回は配信していない）。形・形式・パレット・フレームの位置が違えば全体。
- 音声（M13 段 1）：`refine` はチャンク単位。推論の区間（`All` は全区間に開く。今の長さで切る）に掛かるチャンクのうち、前でも今でも有効で長さが同じ・全チャンネル同じ実体のものを外し、残りのチャンクと推論の区間の重なりを報告する（どちらかで無効なチャンクは推論のまま。表示の外の推論も段 4 の波形のレベルの部分更新に使う）。ループ点だけの編集操作は `param_change`・`effect` が空なので、サンプルの報告は空で `meta_changed` が真、継ぎはぎで全チャンクを前の表示と共有する。
- 長さだけが変わる編集操作（M13 段 1。トリムの終わりなど）：同じ操作・同じつなぎで、形の違いが音声の長さだけ（レート・チャンネルが同じ）なら、全体にせずに (a) 自分の尻 [min(旧長さ, 新長さ), max(…))（新しい長さの外にはみ出してよい。縮めたとき、下流の resample が読む位置を含めるため）∪ (b) `Op::audio_length_change(旧引数, 新引数, 旧入力の形, 新入力の形)`（None は全体。gain・mono・set_loop・resample は引数が同じなら空、fade は新旧のフェードアウトの窓の和と引数の変化、trim は始まりが同じなら新旧の終わりの間、normalize は全体）∪ (c) 上流の範囲を順方向に写像したもの。外したままのノードは入力をそのまま通し、外す・入れるは全体。出力の形も長さだけの違いを受ける。`refine` は今の長さで切って報告する（長さそのものは値の形で分かる）。
- `render_cached` は前回の計画・入力の指紋・出力の値をキャッシュに持ち、結果に `Changed { level, per_output, meta_changed }` を付ける。`OutputChange` は `All`・`Tiles`（フレームごとの変わったタイル。1 辺 `VIEW_TILE`、フレームの画像の座標）・`Samples`（音声の区間）。`meta_changed` は、メタデータ（格子・ピボット・スライス・ループ点など）か、フレームの表示時間・繰り返しが変わったら真。前回がなければ全体。
- 表示の経路（`render_view`。§12.8）は、前回の表示（`View`）を呼び出し側が持ち、同じ推論と絞り込みで変わったタイルを返す。
- フロントは、変わったタイルだけを `kura://` で取り直す（§12.13）。
- 実測（M4 Max・release。`tests/bench_region.rs`）：4096² の描画（ストローク 20 本）にストローク 1 本を足すと、変わったタイルは 256 のうち 1〜4。推論と絞り込みは p95 0.013 ms。

### 12.7 プレビューのレベル

- レベル k（0〜3。`MAX_LEVEL`）の値は、等倍の大きさを各軸 ⌈n/2^k⌉ にした近似（24MP のレベル 2 は 1500×1000、レベル 3 は 750×500）。縮め方は `resize_smooth` の box（線形光・乗算済み）で、等倍からレベルごとに直接作る（`downscale`）。
- ドット絵は常に等倍で描き、拡大は CSS の `image-rendering: pixelated` に任せる。
- レベルの選び方（`choose_level(等倍の出力の形, 要る装置の画素, LevelHint)`。純粋な関数）：ドット絵の指定（`LevelHint.pixel_art`。M11 の判定か利用者の指定を呼び出し側が渡す。エンジンは内容を見て判定しない）・Indexed8・フレームの列・音声・大きさの決まっていない形は 0。ほかは、各軸が要る画素（CSS px × DPR × 拡大率）を下回らない最も粗いレベル。ドラッグ中は粗いレベル、止まったら細かいレベルかレベル 0 の範囲、といった方針は呼び出し側（M12）が持つ。
- レベルの計画（`Engine::plan_level(等倍の計画, k) -> LevelPlan { plan, seam, seams, fallback }`）：複数入力（`Primary`＋`Fixed`）・0 入力（`image.blank`）・分岐・合流・ダイヤモンド構造を含む任意の画像 DAG を 2 パスで計画する（M20 段 3。§20.3）。出力から到達可能なノードのみを対象とし、パス 1 で有効な `FullOnly` ノード・解析を申告する `ScaledFullAnalysis` の解析入力ポート（`need_ports`）・中間 `Indexed8`／非画像出力ノードとその全祖先を `full_set`（レベル 0）に入れる。パス 2 で `full_set` 内のノードは等倍のまま共有し（キャッシュの指紋も値も等倍の計画と同じ）、`full_set`（および文書の入力）からレベル k 領域へ渡る境界出力ポートごとに共有の縮小ノード（`kura.preview.downscale`。登録表に入れず、`SEAM_NODE = u32::MAX` から降順でユーザーノード予約上限 `MAX_USER_NODE_ID = u32::MAX - 0x10000` 超過の予約帯に割り当て）を高々 1 つだけ挿入し、後ろを、引数をレベルに縮めて（`Op::preview_params`）レベルの形で推論し直したノードで描く（全継ぎ目は `LevelPlan::seams`、単一継ぎ目互換補助は `LevelPlan::seam`、計画からは `Plan::seam_node_ids()` で取得できる）。`ScaledFullAnalysis` がレベル k 領域で解析を申告するとき、解析は元の等倍ポート（`PlannedNode::need_ports`）に対して計画・解決し（キャッシュキーは等倍計画・［自動］と完全共有）、操作の適用（`Op::apply`）はレベル k の値で行う。解析キャッシュと継ぎ目縮小が両方該当している高速パス（`!verify_hits`）では未キャッシュの等倍上流ノードは実行せず、`estimate.rs` でも過大計上しない。シードは元の source のまま。大きさが内容で決まる継ぎ目（trim の出力）も、上限の大きさで推論してレベルにする（縮めた矩形は ⌈n/2^k⌉ に収まる）。Skip の操作の推論がレベルで通らなければ、そのノードを外す。レベル 0 を要求したら等倍の計画のコピーを返す。レベルの計画からは作らない（`Unsupported`）。
- 操作ごとの扱い（`Op::preview`。ほかは既定の `FullOnly`）：

| 操作 | 扱い | レベルの引数 |
|---|---|---|
| `image.crop` | Scaled | 始まりは床・終わりは天井で縮め、レベルの入力に収める |
| `image.flip`・`image.rotate90`・`palette.replace` | Scaled | そのまま |
| `image.canvas` | Scaled | 床・天井で縮める（入力の外に出てよいので収めない） |
| `image.resize` | Scaled | 等倍の出力の ⌈n/2^k⌉ を画素で指す |
| `image.convert` | Indexed8 へは FullOnly、ほかは Scaled | そのまま |
| `meta.set_grid` | Skip | 2^k で割り切れてレベルの入力に収まれば縮め、そうでなければ消す |
| `meta.set_pivot` | Skip | 偶数への丸めで縮め、レベルの入力に収める |
| `adjust.*`（M19 段 1 の 7 つ・段 2 の 5 つ） | Scaled | そのまま（位置によらない画素ごとの操作。§19.1） |
| `filter.gaussian_blur`・`filter.unsharp_mask`（M19 段 3） | Scaled | `radius` を `2^k` で割る（下限 0.1 を下回ってよい）。ほかはそのまま |
| `filter.vignette`（M19 段 3） | Scaled | そのまま（正規化座標） |
| `filter.noise`（M19 段 3） | Scaled | `amount` を `2^k` で割る（標準偏差を等倍の box 縮小とそろえる）。`monochrome` はそのまま |
| `image.rotate`（M19 段 4） | Scaled | 角度はそのまま、`lanczos3` は `bilinear` に替える。`0°`・`±180°`（全 `canvas`）と `±90°` `keep`/`expand` は `size: None` を保ち、±90° `crop` と任意角では等倍出力の `⌈n/2^k⌉` を `size` に入れる（既指定 `size` は `⌈n/2^k⌉` に縮める）。§19.5 |
| `adjust.auto_levels`・`adjust.auto_white_balance`（M19 段 5・M20 段 3） | ScaledFullAnalysis | そのまま（パス 1 で解析入力ポートとその祖先を `full_set`［等倍］に保ち、`image.histogram` は等倍ポートで解いてレベル k の値へ適用する。ダイヤモンド構造でも境界出力ポートごとに共有 `Downscale` は高々 1 個。§19.3・§20.3） |
| `adjust.local_tone`（M33a） | Scaled | `radius` を `2^k` で割る（`filter::scale_positive`。整数ボックス半径は `r ≥ 1` へ下止め、小半径では縮小近似）。ほかはそのまま。§27 |
| `adjust.dehaze`（M33a） | ScaledFullAnalysis | 等倍ポートで大気光 `image.dehaze_atmos` を解析し、レベル k の値へ `radius` を `2^k` で割って適用する（`filter::scale_positive`。整数半径 `(r_gf, r_dcp)` は `(2, 1)` 以上へ下止め、小半径では縮小近似）。`amount` はそのまま。§27 |
| `image.blank`（M20 段 1） | Scaled | `width`・`height` を `⌈n/2^k⌉` に縮める。`format`・`color` はそのまま |
| `layer.blend`（M20 段 1） | Scaled | `offset` を偶数への丸めで `1/2^k` に縮める。`mode`・`opacity` はそのまま |
| `color.convert`（M20 段 6） | Scaled | そのまま（位置によらない画素ごとの色空間変換。§20.6） |
| `image.transform`・`image.perspective`（M24 段 1）・`image.warp`（M24 段 2） | Scaled | 正規化座標・スライダーはそのまま、`lanczos3` は `bilinear` に替える。`image.transform`／`image.warp` は等倍 `expand` 枠から `layer.blend::scale_point` と一貫丸めした隠し `previewBounds` を注入し、`image.warp` は隠し `previewLevel` で全体分割数をレベル用（32）へ切り替える。`image.perspective` は等倍出力の `⌈n/2^k⌉` を隠し `size` に入れる。§24.1〜§24.3 |
| `image.liquify`（M24 段 3） | Scaled | `strokes` の `Arc` は一切書き換えずに共有したまま、隠し `scaleLevel = level` と `filter = bilinear` のみを $O(1)$ で設定する（ダブ評価時に座標・半径を $2^{-k}$ 縮小）。§24.4 |
| `text.render`（M25 段 1 計画）・`shape.render`（M25 段 2 計画） | Scaled | `Shape::Font` ポートは `plan_level` パス 2 で `Downscale` を挟まず無縮小素通しとし、隠し `scaleLevel = level`（`0..=3`）を設定して等倍外接矩形の `⌈n/2^k⌉` へ直接ベクタラスタライズする。§25.1〜§25.3 |
| `layer.effects`（M25 段 3 計画） | Scaled | `width`/`blur`/`spread`/`choke`/`offsetX`/`offsetY` を $2^{-k}$ 縮小（非ゼロ幅・ぼかしは最小 `1` 維持）し、等倍パディング丸め整合のため入力寸法非依存の隠し `previewPad: Option<[u32; 4]>` を注入する。§25.4 |

- レベル 0 に落ちる 4 つの理由（`LevelFallback`。M20 段 3 で `NotLinear` を撤廃。落ちたら等倍の計画のコピーと理由を返す）：`NotImage`（出力・境界・後ろの値が量子化なしの 1 枚の画像 1 つでない。複数出力・量子化・フレームの列・音声・フォント［ただし `text.render` への `Shape::Font` 入力ポートはパス 2 で無縮小素通ししレベル 0 へ落とさない］）・`Indexed`（最終出力またはレベル k 領域の値が Indexed8。パレットの番号の意味を等倍と同じに保つ。一方、`full_set` 境界にある `Indexed8` スタンプブランチ［`palette.replace` 等を含む］が非 `Indexed8` の `layer.blend` 等へ合流する場合は境界の `Downscale` で `Rgba8` に展開しレベル 0 に落とさない）・`Analysis`（レベル k 領域のノードが解析を申告した：`Scaled` が解析を申告した場合や、`ScaledFullAnalysis` が非等倍ポートの解析を申告した場合）・`Infer`（レベルの形で推論が通らない Scaled / ScaledFullAnalysis の操作、または継ぎ目数上限超過）。今の登録表の操作では、`Analysis`・`Infer` と「Skip の推論が通らなければ外す」経路には届かない（`adjust.auto_*` は `ScaledFullAnalysis` でパス 1 により解析入力ポートが等倍に保たれ、crop・canvas・resize・blank・blend は引数をレベルに縮めて推論が通り、`palette.replace` は中間ブランチなら `full_set`・最終出力なら `Indexed` に入り、set_grid・set_pivot のレベルの引数はいつも推論を通る）。M11 以降で操作を足したときのために、試験用の操作で確認する（`tests/preview.rs` の `fallback_reasons_of_level_nodes`）。
- 指紋：ノードの指紋のレベルは、そのノードのレベル（継ぎ目までは 0）。継ぎ目の縮小の値は派生の指紋（§12.2）で、ほかの項目と同じくキャッシュに入る（数え、使った順で追い出す。`register_external` は使わない：外の値にすると、継ぎ目が変わるたびに呼び出し側が古い縮小を外す（`unregister_external`）計算コストが要り、外し忘れると数えたまま残る。計画の中のノードなら、`render_cached`・`render_area`・`estimate`・`admit_cached`・`delta` をそのまま使える）。後ろのノードのキーは等倍の文書のキーのまま（レベルの引数は、キー・レベル・入力の指紋から決まる）。
- 継ぎ目の縮小が外れたときは、等倍の値の変わったタイル（実体の同一性）から縮め直すレベルのタイルを `Reach::Resample` で求め、そのタイルだけを縮め直す（全体を縮め直したものとビット単位で同じ。数は `CacheStats::rescaled`）。後ろの引数だけを変えたときは縮め直さない。
- メタデータ：継ぎ目の縮小は格子・ピボット・スライスを倍率でレベルの座標に写像する（割り切れない格子は消す）。Skip の操作（`meta.*`）は画素を描かずに、メタデータをレベルの座標で書く。レベルの警告は保証しない（等倍の計画・描画の警告が正。継ぎ目の縮小は警告を出さない）。
- 近似の規約：レベルの値は、保存・一括・スポイト・解析・ダイジェストに使わない。同じ文書・入力・レベルなら、スレッドの数によらず同じ値。バージョンをまたいで保つ規約はしない（ゴールデンに入れず、縮め方を変えても操作のバージョンは上げない）。
- レベルの値を拒否する場所：`render`・`render_with_solver`（レベルの計画は `Unsupported`）、ダイジェストを要求する `render_cached`（`Unsupported`）、`spoit`（`Unsupported`）、段 1 からのノードが解析を申告していて対応する `need_ports` がレベル 0 でないとき `Internal`（計画の段階で `ScaledFullAnalysis` 以外は `Analysis` に落ちるので、ふつうは来ない）。`render_area` で描いたレベルの値は由来 `Scaled`。`render_cached` のレベルの出力は `Value` のまま返るので、保存の経路に渡さないのは呼び出し側の規約（保存・一括は `render` を通す）。
- 近似の程度（`testgen` の Photo 640×424、レベル 1・2。等倍で描いて縮めたものとの差。設計の「最大の差 2」は、色を混ぜない操作でしか成り立たなかった）：

| 操作 | 最大の差 | PSNR |
|---|---|---|
| flip・rotate90・揃えた crop と canvas・Rgba8 と Rgb8 への変換・box | 0〜1 | — |
| Gray8 への変換 | 5〜6（輝度を符号化された値のまま取るため） | 54 dB |
| bilinear・Lanczos | 11〜19（重みが広く、縮める順で鋭い境の値が変わるため） | 42.5〜48.7 dB |

  E32 のテスト（`preview_approximates`）の上限は、最大の差 2・8・16・32（`image.rotate` の `crop/bilinear` は 36、`adjust.auto_levels` は 32［実測 16〜23・PSNR 48.0〜53.2 dB］、`adjust.auto_white_balance` は 16［実測 11〜13・PSNR 54.3〜54.6 dB］）と PSNR 40 dB 以上。`image.rotate` の全キャンバス（透明な外を含む `keep`/`expand` とレベル 1 以上で `bilinear` に替わる `lanczos3`）は `preview_rotate_approximates` で乗算済み RGB＋α を検査する（`crop/lanczos3` は差 40・PSNR 39 dB 以上、ほかは差 32〜36・PSNR 40〜45 dB 以上。§19.10）。
- 実測（M4 Max・release。`tests/bench_preview.rs`。3／4／16 スレッドの p50）：24MP をレベル 2 に縮める継ぎ目は 62.0／47.0／16.7 ms（レベル 1 は 93.4／70.6／22.9、レベル 3 は 56.0／54.5／29.5 ms）で、継ぎ目が変わったときだけかかる。24MP に描いてからレベル 2 で描くチェーンにストローク 1 本（500 点・8px）を足すと、9.6／9.5／9.3 ms（compile 込み。毎回、変わったタイルだけを縮め直した）。

### 12.8 エディタの表示の経路

- `Engine::render_view(plan, inputs, cache, &ViewRequest { output, area, focus }, prev: Option<&View>, mon) -> ViewRender { view, changed, meta_changed, inferred, warnings, stats, area }`（`render/view.rs`）：エディタが 1 操作ごとに呼ぶ表示の経路。
  - `area` は表示する範囲（キャンバスの座標。全体は `Area::All`。`ViewRequest::whole`）、`focus` は編集中のノード（その入力と出力を固定する。`RenderOptions.focus` と同じ）。
  - `View` は今回の表示（出力・計画・入力の（指紋, 元）・表示の値。`Plan` とタイルの `Arc` を共有して持つ）で、次の `render_view` の `prev` に渡す。入力の値は持たない（推論は入力を指紋と元で比べるので、`render_cached` の前回と同じく（指紋, 元）だけを持つ。入力を差し替えて手放せば、古い値は前回の表示に残らない。`tests/view.rs` の `view_keeps_only_the_input_stamps`）。キャッシュの外で持ち、容量に数えない（`render_cached` の前回の出力と同じ扱い。タイルの多くはキャッシュの項目と実体を共有する）。表示の値から `&Value` は取れない（保存の経路に渡さないため。由来 `Exact` のときだけ `exact()` で取れる）ので、ふつうの 1 操作の表示（由来 `Patched`・`Partial`・`Scaled`）は `register_external` で数えることもできない（§12.10 の数えないもの）。`ViewRender` は、`changed`（`OutputChange`。前回がなければ `All`）・`meta_changed`（前回がなければ真）・`inferred`（推論した変わりうる範囲）・警告・`stats`（この描画の `CacheStats`）・`area`（`AreaStats`）を返す。
  - 描けなければ（エラー・中止）前回の表示はそのまま使える（キャッシュには描き終えたノードの値が残る）。別のエンジンの計画・キャッシュは `Internal`。
- 流れ：
  1. 推論：前回の表示の計画・入力から今の計画・入力への `Engine::delta`（§12.6）の、表示する出力の範囲。
  2. 描画：`render_area`（§12.5）を、範囲 = 表示する範囲、`Base { value: 前回の表示の値, changed: 推論 }` で呼ぶ。出力のノードは、表示する範囲のタイルのうち推論に掛かるものと前回の値で無効なものだけを描き、ほかは前回の値のタイルを共有する（継ぎはぎ。由来 `Patched`）。前回の値で有効なタイルのうち推論に掛からないものは、表示する範囲の外でも持ち越し、推論に掛かるものは無効にする。
     - 範囲を「変わった範囲」にしないのは、継ぎはぎが「要る範囲のうち、前の値で有効かつ推論の外のタイル」を共有する作りで、要る範囲を変わった範囲にすると共有するタイルが 0 になり、継ぎはぎされないため（`tests/delta.rs` と同じ使い方）。
  3. 報告：`refine(前回の表示の値, 今回の値, 推論 ∪ 前回は無効で今回は有効なタイル)`（§12.6）で、変わったタイル（`VIEW_TILE`）の一覧を作る。`meta_changed` はメタデータ・フレームの表示時間・繰り返しを比べる。
- 値の規約：表示する範囲のタイルは、`render` の同じタイルとビット単位で同じ（範囲の描画と継ぎはぎの規約。推論は保守的）。表示の値の由来は `Patched`・`Partial`・`Scaled`（レベルの計画）で、配信にだけ使う（継ぎはぎをせずに全体を描いたときだけ `Exact`）。保存・一括・解析・スポイト・ダイジェストは `render`・`render_cached`・`spoit` で。警告は `render_area` と同じ（描いたノードとヒットしたノードの警告。全体の警告は `render_cached` が正）。
- 変わったタイルの一覧：表示する範囲の中で内容の変わったタイルを必ず含み、推論の範囲と「前回は無効で今回描いたタイル」（表示する範囲を広げた・動かした範囲）の中にある。描き直したタイルは新しい実体なので、内容が同じでも報告する（多めに出ることがある。内容で比べ直すことはしない）。前回の表示の値で無効だったタイルは、今回同じ実体（入力のタイルの通り抜け・キャッシュのヒット）で有効になっても報告する（無効にしたタイルも実体を残すので、実体だけでは共有とみなせない。§12.6 の絞り込み）。推論に掛かって無効にした、表示する範囲の外のタイルも報告に入る。形・形式・パレット・フレームの位置が違えば `All`。
- 配信の API（M12 が kura:// でタイル・メタデータを出すのに使う）：`View::value()` の `PartialValue` から、読むだけの API で取る。`format`（画素の形式）・`palette`（Indexed8 のパレット。`tile`・`read_rect` が返すパレットの番号を色にする）・`image_meta`（格子・ピボット・スライス・タグなど。キャンバスの座標）・`audio_meta`（ループ点・マーカーなど）・`frame_duration_ms(frame)`・`loop_count`、画素は `tile`・`read_rect`、有効なタイルは `valid`・`covers`。どれも保存の経路に渡せる `&Value` は返さない。音声（M13 段 1）は `audio_valid`（有効なチャンクの番号の集合 `ChunkSet`。区間にすると 64 個を超えて畳まれ、無効なチャンクまで有効と報告するので集合で返す。区間は `render::audio::chunk_spans`）・`audio_read(ch, start, out)`（描いていない区間は `Internal`）・`audio_chunk(ch, k)`（コピーせずに配信）・`shares_audio_chunk`（テスト用）・`resident_bytes`（保持量。段 4 でエディタが `CacheLease::extra` に数える。§12.10）で取る。音声の表示の範囲は段 4 の `audio::view_area`（下の「音声のエディタの表示」：短い音声は全体、長い音声は `spans` だけで、`visible` は描く範囲に入れない）で、表示の値は要求した範囲のチャンクだけを持つ（持ち越さない。§12.5）。要求した区間の外の PCM は `/edit/{s}/{rev}/pcm` では配らず（404）、フロントが `spans` に入れて再要求する。セッションが区間の外を `render_area`（前の値なし）で描くのはゼロ交差（`edit_snap`）だけ。`changed` は `Samples(区間)` で、波形のレベルの部分更新に使う（§11.4。表示の外はストリーミングで描く）。確認：`tests/view.rs` の `view_values_expose_what_delivery_needs`（継ぎはぎ・範囲だけの表示でも `render` の値と同じものが取れる）。
- **音声のエディタの表示**（M13 段 4。kura-core の `edit::editor::audio`。IPC は docs/architecture.md §3、セッションは §12.12）：ビューポートと表示の結果は種類の和にした（`Viewport::{Image, Audio}`・`ViewInfo::{Image, Audio}`。IPC の `EditViewportDto`・`EditViewDto` は `type` で分ける。種類の合わない要求は拒否せず、音声のエディタへの画像の要求は同じ操作中・編集中のノードの既定の音声の要求、画像のエディタへの音声の要求は全体の要求に読み替える）。音声のビューポートは `{ visible, spans, interacting, focus, work }`（区間は出力のフレーム）。
  - **表示の範囲**（`audio::view_area`）：出力の値（frames × ch × 4）が `WHOLE_VIEW_BYTES`（32 MiB。48 kHz ステレオで約 87 秒）以下なら `Area::All`（全体を描くと中間のノードも `Exact` でキャッシュに入り、PCM・波形のレベル・計測がすべて編集操作の中で済む）。それより長ければ、`spans`（`MAX_VIEW_SPANS` = 4 つまで。先のものほど優先）を要求した順にチャンクに揃えて足し、`MAX_VIEW_CHUNKS`（48。ステレオで 24 MiB）で切る（重なりは 1 度だけ数え、長さで切る）。空なら `Area::Empty`（メタデータと変わった区間は空の範囲でも得られる）。`visible` は描く範囲に入れない（60 分を引いて見ているときに全体を描かないため。フロントは PCM で描く拡大と試聴の先読みの区間を `spans` に入れる）。レベルは 0。
  - **描く**：見積もりは `EstimateSpec::new(0).all_inputs(…, Source::Held).area(output, 範囲)`、確保は `admit_preview`。`render_view` のあと `AreaStats::fallbacks` が 0 でなければ警告をログに出す（音声で全体に落ちるのは申告の誤り。E37 が監視する）。
  - **表示の情報**（`AudioViewInfo`）：`rate`・`channels`・`frames`・`loop`・`markers`（今の出力。ループ・マーカーは範囲の描画でも全体のメタデータ）、`samplesId`（`Engine::fingerprints` の出力のポートの指紋の先頭 8 バイトの 16 進。量子化を含み、同じサンプルなら同じで、取り消しで戻る。PCM の kura チャンクのデコーダと計測の結果のキーに使う）、`changed`（`All` か出力のフレームの区間の列。`OutputChange::Samples` をそのまま区間にし、画像のタイルの報告は念のため `All`。空なら変わっていない。表示の外の推論も入る）・`metaChanged`、`valid`（公開した表示の値の有効なチャンクを、畳まずに続いた区間にまとめたもの。`chunk_spans` は 64 区間を超えると外接に畳むので使わない。`/edit/{s}/{rev}/pcm` で取れる箇所）、`sourceMap`・`nodes`（下）、`peaks`・`loudness`・`work`・`workStalled`（§12.12）、警告・描いたノードの数・時間。編集操作を適用していない長い音声は出力が遅延の入力そのもの（チャンクはどれもソースの参照で有効）なので、`valid` は全体になる（PCM はソースから読める）。
  - **元への写像とノードのフラグ**（`audio::timeline`・`audio::handles`。純粋な関数）：`Plan::time_chain` の連鎖を順（`forward`・`forward_end`）・逆（`backward`・`backward_end`）に写像する。区間の終わりは `_end`。`Rate` の往復は丸めの分（from/(2·to) + 1/2 フレーム）までずれうる。`sourceMap` は出力のフレームを元（入力 0）へ写像する区分の列（`{ outStart, outEnd, inStart, inRate, outRate }`。意味は `in = inStart + round_half_even((out − outStart) × inRate / outRate)`。入力の [0, n) の 1 区分から始め、`Segments` で切って平行移動し、`Rate` で端を写像して比を掛ける。`Unknown`・`Reset` があれば null で、フロントは聞き比べを出さない。ふつうは 1 区分）。`nodes` は連鎖のノード（入力 → 出力の順）ごとの `{ id, op, enabled, inRate, inFrames, marks }`（入力 0 のレートと長さは、引数の欄で時間とサンプルを変換するのに使う）。`marks` は今の文書（仮の値を含む）の引数を、そのノードより下流の写像で出力のフレームにしたもの：
    - `audio.trim` は `{ start, end }`（end が null なら入力の長さ）。自分の写像は適用しない（切り詰めのツールはこのノードを仮に外して入力を出している間に枠を出すため）。
    - `audio.fade` は `{ inStart, inEnd, outStart, outEnd }`。三角（ハンドル）の位置の `inEnd`・`outStart` は、`fadeIn` を入力の長さで切って `forward_end`、`inFrames − fadeOut` を `forward` で写像する（長さ 0・写像できなければ null）。`inStart`・`outEnd` は曲線を引く見かけの始まり・終わりで、フェードの区間（フェードインは入力の `[0, fadeIn)`、フェードアウトは `[inFrames − fadeOut, inFrames)`）の出力に写る部分の写像（`Segments` の区分のずらしと `Rate` の比を重ねた 1 本の直線）を延ばして、入力の 0・入力の終わりを写像した出力のフレーム（`timeline::forward_line`。有理数のまま重ね、最後に 1 回 round half even。符号つきで、下流で先頭を切られていれば負、終わりを切られていれば出力の長さより後）。下流がなければ 0・入力の長さ。対になる三角が null のとき、区間の出力に写る部分が 2 つ以上の区分にかかる（継ぎ目）とき、写像が分からない（`Unknown`・`Reset`・あふれ）ときは null で、フロントは曲線を描かず三角だけを出す。編集操作（`Step::Handle`）の写像方法は三角の位置だけを使い、見かけの位置は表示だけ。
    - `audio.set_loop` は `{ start, end }`（ループがなければフラグなし）。
    - 下流に写像できない写像があればフラグは null（フロントは枠を出さず、引数パネルで直すよう通知する）。ほかの操作は null。
- 前回の表示を使わない場合：前回が別の出力なら使わない（前回がないのと同じ。`changed` は `All`）。推論がエラーになる計画（申告が引数を読めないなど）は、推論を `All` にする。レベル・エンジン・元が前回と違えば、`delta` が `All` を返して共有するタイルがなくなり、表示する範囲を描き直す（形が違えば報告も `All`）。
- 範囲の描画を持たないノード（描画・塗りつぶし・`trim_alpha`・Indexed8 への `convert` など）は、`render_cached` の外れの経路と同じに描く（キャッシュのヒット・差分の適用・申告した解析のキャッシュ・由来 `Exact` で入れる。§12.5）。ブラシを足すと、描画のノードは前の出力に追加分だけを描き（差分の適用）、後ろの範囲を持つノード（最近傍・canvas・convert など）は変わったタイルだけを描く。等倍の全体の値は作らない。
- レベルの計画：計画は等倍のほか、プレビューのレベルの計画（`plan_level`。§12.7）でもよい。継ぎ目の縮小は範囲の描画を持つ（`Reach::Resample`）ので、局所の変更では要るタイルだけを縮める（その値はキャッシュに入れず、`CacheStats::rescaled` も増えない）。全体が要るときは、`render_cached` と同じ外れの経路（等倍の値の変わったタイルだけを縮め直す。§12.7）を通る。レベルを替えると全体を描き、報告は `All`。
- 1 操作の流れ（「エンジンの中」。§16）：
  1. 編集操作を適用する（`EditSession::preview`・`commit`。§12.12）→ 前の計画を渡して `compile_snapshot`（§12.4）→ 写真は `choose_level` と `plan_level`（§12.7）。
  2. 確保（`admit_cached`。表示する計画（レベルの計画）で。待たない。§12.10）。確保だけはプールの外（プレビューの輪のスレッド）で行い、1 と 3 はプレビューのプールの中で行う（§12.11）。
  3. `render_view`。
  4. `settle` で確保を戻す。
- フロント（M12）は、表示する範囲（ビューポート。キャンバスの座標）を `ViewRequest.area` で渡し、`changed` のタイルだけを `kura://` で取り直す（§12.13）。前回の表示（`View`）は Rust の側で持つ（値を IPC で送らない）。
- `render_cached`（等倍の全体）は、照合のダイジェスト（NFR-16）の経路として残る。ベンチ（`testing::bench::path::EditorPath`）は、NFR-11・12 を表示の経路（`show`・`render_preview`。表示する範囲は出力の全体）で計測し、NFR-16 は同じエディタの経路で等倍の全体を描いたダイジェスト（`digests`）で照合する（§16.1）。
- テスト（`tests/view.rs`。E21・E31）：ランダムな文書・編集操作の列（1 操作、構造の編集操作、2〜3 操作をまとめたもの、入力の値だけの変更。§17 の E31）で表示する範囲もときどき動かし、キャッシュの上限 0・1 MiB・1 GiB で、有効なタイルが `render` と同じ・報告が前後の差を含む・全体での描き直しと前の値なしの描き直しが 0 回・警告が全体の描画の部分列（`view_equals_render_on_random_edit_sequences`。段 10 の検証で報告の抜けを見つけたシードでも回す：`view_equals_render_on_found_seeds`）。Indexed8 の上流でパレットだけが変わり、後ろに canvas（広げる）・反転・最近傍が続いても、描けて値が `render` と同じで報告が全体（`view_handles_palette_changes_upstream`）。ブラシのあとに最近傍・canvas・convert が続くチェーンと上流に塗りつぶしのあるチェーンで、ブラシは差分の適用で描かれ、後ろの範囲を持つノードは継ぎはぎになり、1・3・16 スレッドで報告も同じ。編集操作を 2 つ適用してから描く（間の表示をスキップする）手順も照合する（`view_redraws_only_changed_tiles_after_strokes`）。レベル 1・2 の計画で値がレベルの計画の全体の描画と同じで、レベルを替えると `All`（`view_at_levels_equals_the_level_render`）。表示する範囲を動かすと、新しく見えたタイルだけを描いて報告する（`view_follows_a_moving_viewport`）。
- 実測（§16.2）：ブラシのあとに最近傍 ×4 が続く文書（1024² → 4096²）の 8px のストローク 1 本は、`render_cached` で等倍の全体を描くと p95 18〜19 ms、表示の経路で 1.9〜2.2 ms。描く最近傍のタイルはストローク 1 本あたり平均 19 枚・最大 35 枚（paint の変わる範囲を 1 つの外接矩形にしていたときは 25・60 枚。§7.1）。
- 残したこと：報告するタイルは、描き直したタイルを内容によらず数えるので多め。`render_area` は内部のノードの `Partial` の値を使い回さない（§12.5）。

### 12.9 予約

- `monitor::Latest`：要求ごとに世代の番号（1 から増える）を払い出し（`issue(親)` → `Ticket`）、`supersede(g)` で g より古い世代の描画を止める（床。下がらない）。`Ticket` は `Monitor` で、世代が床より古くなるか、親（ジョブ・エディタを閉じるときの中止）が中止を要求すれば止まり、進捗は親へ流す。時刻を使わない。
- 止められた描画は `Canceled` になり、キャッシュは汚れない（E24）。古い描画を止めるか、描き終えるのを待って最新を描くか（合流）の方針は、呼び出し側（M12 のエディタ）が持つ。

### 12.10 メモリの予算

- 1 つの予算（`budget::MemoryBudget`。バイトの重みのセマフォ）を、エディタ（対話。`Class::Interactive`）と一括（保存・一括加工のジョブ。`Class::Bulk`）で分け合う。macOS では大きな確保も失敗しない（1000 GiB の `try_reserve` が通る）ので、確保の失敗では予算を守れない。描く前の見積もりで確保し、確保した分（`Lease`）は落とすと返す（ロックが毒されていても返す）。
- 予算の既定は min(物理メモリ/4, 4 GiB)（`default_total`）。物理メモリは呼び出し側（kura-mac の `physical_memory`）が渡し、分からなければ 2 GiB。
- 振る舞い（ユーザーの決定：予約枠＋一括だけ待つ）：
  - 予算の全体を超える要求は、計画の段階（見積もり）で `Limit`。操作は 1 つも動かない（E25）。
  - 収まる要求なら、一括は描く前に確保を待つ（中止できる）。待つ順は来た順で、先に待っている一括（下の待機したものを除く）を追い越さない（来た順と待機は段 10 で決めた細部）。
  - エディタは待たない：今すぐ確保できなければ、キャッシュの固定していないものを古い順に追い出してもう一度、それでも足りなければ `Limit`。待っている一括を追い越してよい。
  - エディタを開いている間は min(1 GiB, 予算/2)（`default_reserved`）を予約し（`set_reserved`）、一括は「予算 − max(予約枠, 対話の使用量)」までを使う。それを超える一括の要求は `Limit` にせず、収まるまで待つ（予約枠かエディタのキャッシュの確保のほうで超えるなら、エディタを閉じるまで）。予約枠は呼び出し側が決める。
  - 待機：「予算 − max(予約枠, 持ち続ける対話)」を超える一括の要求（今の予約枠とエディタのキャッシュの確保のもとでは通りえないもの）は、待ちの列に残したまま先頭の判定から外し、後ろの収まる一括（エディタを開いたままの保存など）を塞がない（待つ確保 `acquire` も、待たない `try_acquire`・`try_grow_to` の「追い越さない」の判定も、待機していない待ちだけを見る）。持ち続ける対話は操作の合間も持つ対話の確保で、`CacheLease` が `settle`（開くときも）のたびに確保の全体を `Lease::set_standing` で申告する（入力と固定した値でキャッシュの上限を超えると、予約枠を超えうる）。描く間だけの増加量（`admit_cached` のピーク）とプレビューの確保は入れない（すぐ返るので、それで待機させると大きな一括が追い越され続ける。描く間に来た「予算 − 対話の使用量」を超える一括は、待機せずに来た順で待ち、`settle` のあとに判定し直す）。予約枠か持ち続ける対話が下がる（エディタを閉じる）と待機でなくなり、来た順の位置のまま先頭の判定に戻る（後から来た一括は、今すぐ収まってもそれを追い越さない）。待機している間も中止できる。
  - `Usage`（全体・対話・一括・予約枠・持ち続ける対話 `standing`・待っている数（待機したものを含む）・待機している数 `parked`）は、ジョブの表示（予算を待っている理由。待機はエディタを閉じるまで通らない）に使う。
- 数えるもの：デコードした元の値（一括は見積もりに入れ、エディタは `NodeCache::register_external` で数えて `CacheLease` が覆う）、キャッシュ（`CacheLease` が上限と今の大きさの大きいほうを覆う）、描く間の値と作業領域、書き出しの作業領域と書いたバイト列。
- 数えないもの：タイル・ブロック 1 つぶんの一時の領域、スレッドのスタック、計画・文書・セッションの履歴（履歴は `HistoryLimits` で別に抑える。予算には数えないが、NFR-17 の判定の実測には文書・履歴も入る：基準は実行コンテキストを作るだけの子で、文書を開いたエディタの子との差を測る）。前回の表示（`View`。§12.8）と `render_cached` の前回の出力は、キャッシュの外で持ち、数えない（どちらも入力は（指紋, 元）だけで、入力の値は保たない。出力・表示の値のタイルの多くはキャッシュの項目と実体を共有する。表示の値からは由来 `Exact` のときのほか `&Value` を取れないので、`register_external` にも渡せない。音声のエディタは公開した表示を `CacheLease::extra` で数える。下の「音声のエディタの保持量」）。配信のために全体の値（`render_cached` の出力・`exact()` で取り出せる値）をキャッシュから追い出したあとも持つなら、M12 が `register_external` で数え、入れ替えるときに `unregister_external` で外す。
- NFR-07 とは別に数える（ユーザーの決定）：NFR-07 はライブラリの表示の使用量。編集の値とキャッシュは NFR-17 の予算で数え、エディタを閉じたら捨てる。
- M11 の利用側（kura-core。M11 の決定 2・8）：エディタのほかに、解析・サムネイル・試聴の PCM・アニメのストリップが、ライブラリごとの同じ予算とプール（§12.11）を使う。
  - 解析のジョブとエンジンの経路のサムネイルは一括（`Class::Bulk`）。どちらもジョブのスレッド（プールの外）で形を読んで見積もり、確保を待ってから一括のプールの中で読む・描く。ジョブが動いている間のメモリは NFR-07 の外として別に記録する（NFR-07 は表示の使用量）。
  - M13 段 2：音声の解析はストリーミングで解き、見積もり（kura-core の `analysis::job::estimate_stream`）は 実際に読む段のデコーダのストリームの作業領域（`CodecSet::stage_stream_work_bytes`：その段の `stream_work_bytes` ＋ リーダーが音声でない部分で持つ量 `held_bytes`）＋ 窓の作業列（min(長さ, 16 チャンク) × チャンネル × 4）× 2 ＋ 要求ごとの結果の見積もり ＋ `PcmTreeDigest::work_bytes`（一括のプールの処理の数ぶん）。長さによらない（伸びるのは波形のレベルの結果と、埋め込みの画像などファイルの内容で決まる保持の量だけ）。形は段の順に読み（`CodecSet::shape_path_staged`）、段ごとにその段で形の読み取りに必要な量（ファイル全体を読む段（MP3・AudioToolbox）は長さ、symphonia の段は保持の量）を確保し直してから読む。ストリーミングで読む段が `Unsupported` を返せば、次の段で形を読み直し、その段の見積もりで確保し直して解き直す（M13 段 2 の検証後の修正：段の最大で数えると、アプリのコーデックセットでは WAV・AIFF に後ろの段の AudioToolbox のファイルの長さが入り、Limits の中の長い WAV・AIFF が `too_large` になっていた）。`too_large` は `Limits` を超えるときと、見積もりが 1 件の上限を超えるとき（多チャンネルの窓・埋め込みの巨大な画像など）だけ。作業用の PCM を作る段（段 3）は、計画なしの見積もり（デコーダのストリーム ＋ 窓 ＋ ダイジェスト ＋ ライターの 1 MiB）で確保する。
  - サムネイル（`media::engine_thumbs`）：同時の確保は 256 MiB まで（`INFLIGHT_CAP`）。見積もりの和がこれに収まるように分割にし、分割ごとに確保する。1 件で超えるものは 1 件だけの分割にする（予算の全体を超えれば確保で `Limit`）。値が 1 GiB（`VALUE_CAP`）を超えるもの・`Limit`・読めないものは、画像なら ImageIO の経路へ回し、3D は種類の画像にする。
  - 解析（`analysis::job`）：1 件の見積もりが min(予算/2, 1 GiB)（`ITEM_CAP`）を超えるものは、確保せずに失敗（`too_large`）にする。画像の見積もりは値の 2 倍 ＋ デコーダの作業領域。音声は値を持たずにストリーミングで解き、見積もりは上の M13 段 2 のストリームの見積もり（長さによらない。docs/requirements.md の「解析の長さの範囲」）。
  - 試聴の PCM（`/pcm`）とアニメのストリップ（`item_anim_get`）は対話（`Class::Interactive`）で、待たない（`try_acquire`）。利用者がその場で待つ短い表示の用意なのでジョブにしない（直接読めない形式の長い音声の作業用のファイル（§9.11。60 分で約 3 秒）も、エディタの元の読みと同じくジョブにしない。architecture.md §4・ADR-178。ジョブの中止の代わりに、試聴の作り途中はライブラリを閉じる・切り替えるときの中止のフラグ（`EngineServices::closing`。M13 段 7）で止まり、作る間の確保も返る）。空いていなければ PCM は 503、ストリップは `Busy`。予算の全体を超えるストリップは `TooLarge`。読む・組むのはプレビューのプール。PCM は読んだ値を 1 件だけ保持し、その間は確保を持つ（60 秒使わなければ捨てる）。
- 確保器（M11。ADR-163）：アプリと kura-devtools は、1 MiB 以上の確保を `mmap` で取り `munmap` ですぐ OS へ返す `kura_mac::ReturningAllocator` を `#[global_allocator]` にした（libmalloc の large cache が解析・サムネイルのあとも空の領域を 445 MB 抱え、NFR-07 に戻らなかったため。`MallocLargeCache` は文書にない設定なので使わない）。下の段 10 の実測と見積もりの式（持ち越し）は libmalloc のときのもので、式は変えていない。
- 見積もり（`Engine::estimate`）：描かない純粋な関数。ヘッダから読んだ形で compile した計画で、読む前に呼べる。条件（`EstimateSpec`）は、入力の来し方（`Source::Held`（予算の外で数えている値。エディタの入力）・`Memory`・`Decode { codecs, format }`・`Decoder { decoder, format }`）、読む入力のファイルの長さ（`lens`。`EstimateSpec::input_len`。分かるものだけ）、書き出し（`Sink::Encode`・`Encoder`）、並列の数（`Work::total` に渡す）、ダイジェストを取るか。段ごとの量は、その段で生きている値と作業領域の最大。
  - 読む：読み終えた入力 ＋ 読んでいる入力の値 ＋ max(デコーダの作業領域（§9.9。ファイルの長さがあれば `Decoder::file_work_bytes`：ファイル全体を読んで持つ aseprite は長さを足す。なければ `Decoder::work_bytes`）, 読み取りの記録のダイジェストのバンド)。
  - 描く：入力 ＋ 生きている途中の値（最後の利用側のあとで落ちる）＋ 今のノードの出力 ＋ 作業領域（`Op::work_bytes` の `Work::total(並列の数)`。持ち上げたノードはフレームの形で求める）＋ 申告した解析の結果（`estimate().bytes`）。量子化した値とダイジェストのバンド（min(値, 4 MiB)）もここで数える。
  - 書く：入力 ＋ 出力 ＋ エンコーダの作業領域 ＋ 書いたバイト列（値の 1 倍までとみなす）。
  - 外したノードと、入力をそのまま返す出力は、元と同じ実体として数え直さない。キャッシュにヒットするノードと量子化した出力は 0（描かない）。ほかは共有を見ずに新しい値として数える（多めに見積もる側）。
- 範囲の描画の見積もり（M13 段 1。`EstimateSpec::area(output, area)`）：範囲の描画と同じ後ろからの走査（`region_needs`）を値なしで行い、要らないノードは 0、範囲を持つ音声のノードは描くチャンクの長さの和 × チャンネル × 4、全体で描く音声のノードと画像は全体（保守的なまま）で数える。量子化した出力は、量子化した全体がキャッシュにヒットしなければ、要求した区間のチャンクの長さの和 × チャンネル × 4 を新しい値として数える（出力がどこから来ても：入力をそのまま出す出力・外したノードだけのチェーン・キャッシュにヒットした出力のノードも。§12.5）。申告した解析がキャッシュになく入力が部分の値になるノード（入力の値が完全になるかは範囲の描画と同じ判定：すべてのチャンクが要り入力がどれも完全な範囲を持つノードは全体で描くので完全）は、入力のポートを窓（`STREAM_CHUNKS`）ごとに描く間の、どの窓でも超えない最大（下のストリームの見積もりと同じ数え方）＋ 解析の結果を、カーネルで描く間の量との大きいほうに数える（ストリーミング求解はカーネルで描く前に終わる）。`CacheProbe` でヒットと解析のキャッシュ（`contains_analysis`）を引く。遅延のソースの入力は `Source::Held`（ソースの LRU の上限は `register_external` でキャッシュが数える）。ストリーム（`stream_audio`）の前の確保は `EstimateSpec::stream(output)` を使う：窓 0 の区間だけの見積もりは窓ごとの最大ではない（縮めるリサンプルでは、左端が 0 で切れる窓 0 より、チャンクの境をまたぐ間の窓のほうが上流の範囲を持つノードごとに 1 チャンク × チャンネル多く掛かる。48 kHz → 44.1 kHz のステレオで 512 KiB）。そこで、窓が 3 つまでなら全部の窓、4 つ以上なら窓 0 と最後の窓をそのまま、間の窓（長さが同じで、チャンクへの揃い方だけが違う）は窓 1 を、出力のノードのほかの要る区間をチャンクに揃えたうえで両側へ 1 チャンク広げて数え（揃い方の違いはノードごとに 1 チャンクまでで、広げた区間は上流へも長い区間として伝わる）、その最大をとる（M13 段 1 の検証後の修正。`tests/budget.rs` の `stream_estimate_covers_every_window`）。`render_all_work` は「出力の 1 チャンネル分」から並列の処理（チャンク 1 つ）ごとのカーネルの作業列に下げた。音声の表示の値は要求した区間だけ（10 秒のステレオで約 4.5 MiB）に限られ、描く間は見積もりで覆う。
- ストリーミングで書く見積もり（M13 段 3）：`EstimateSpec::stream(output)` で流す出力を書き出す（`outputs`）なら、書く段を「窓の出力（描く段の残り）＋ エンコーダの `stream_work_bytes` ＋ 値のダイジェスト（`PcmTreeDigest::work_bytes`）」で数え、書いたバイト列（ファイルへ出す）は数えない。`MemoryEstimate::stream_passes` はエンコーダの `stream_passes`（進捗の重み。ストリーミングで書かなければ 0）。遅延の入力は `Source::Lazy { resident }`（値は数えず、ソースの LRU の上限を読む・描く・書く段のどれにも足す。読む段の作業領域は 0）。作業用の PCM を作る段は計画なしの見積もり（kura-core の `work_pcm::ensure_estimate`：実際に読む段の `stage_stream_work_bytes` ＋ 窓 ＋ ダイジェスト ＋ ライター 1 MiB）で一括の予算を確保する。60 分の 48 kHz ステレオの trim → fade → normalize → gain の見積もり（3 スレッド・LRU 64 MiB）は WAV 108・FLAC 133・ogg 164 MiB（16 スレッドで 123・148・179 MiB）で、長さによらない（3 時間は normalize の計測の結果の範囲だけ増える。E25・E44）。mem_smoke `audio-60min-save` の実測は WAV 168・FLAC 170〜221・ogg 234 MiB（負荷で揺れる）で、見積もり × 1.25 ＋ 4 MiB を上回った：音声のチャンク（1 チャンネル 256 KiB）は確保器が返す大きさ（1 MiB）より小さく、libmalloc がスレッドごとに抱える。判定は暫定で N ＝ LRU ＋ 192 MiB・見積もり × 1.25 ＋ 4 MiB ＋ 96 MiB にした。段 7 で、アプリと同じ libmalloc の設定（下の「1 MiB 未満の確保を返させる設定」。ADR-183）で測るようにして、WAV 25.4・FLAC 25.5・ogg 34.5 MiB に下がったので、判定を N ＝ LRU ＋ 128 MiB・見積もり × 1.25 ＋ 4 MiB に戻した。
- ピーク ＝ max(読む, 描く ＋ 読む持ち越し, 書く ＋ 読む持ち越し ＋ 描く持ち越し)。読む持ち越しは読む段の作業領域（値を除く）の和、描く持ち越しは描く段の最大から描き終えて残る値を引いた量（書くときだけ数える）。macOS のアロケータ（large cache）は、返した大きな領域を手元に置き、ほかの大きさ・ほかのスレッドの確保には使い回さない（段の中では使い回す）ため。下の表で、段の最大だけで見積もると 1〜3・6 行目で実測が見積もりを 27〜54% 上回り、この式では実測の 1.09〜1.43 倍になった（形からは見分けられないベースラインの JPEG の 4 行目は 1.97 倍）。
- 照合：
  - 一括（`Engine::admit`）：見積もりのピークが予算の全体を超えれば、何も確保せずに `Limit`。収まれば `acquire` で待つ（中止で `Canceled`。使用量は変えない）。返した `Admission` を描き終えるまで持つ。
  - エディタ（`Engine::admit_cached` と `CacheLease`）：開くとき `CacheLease::open(予算, キャッシュ, 望む上限)` でキャッシュの使用量を対話で確保する（空いていなければ、空き容量まで上限を下げる）。描くたびに、キャッシュのヒットを引いて見積もり、確保を「キャッシュの使用量 ＋ ピーク」まで待たずに伸ばす。伸ばせなければ、固定していないものを追い出して上限を下げ、見積もり直してもう一度（通ったら、確保を「下げた上限の減少量 ＋ ピーク」に合わせる）。追い出せるものがなくなっても足りなければ `Limit`（追い出した値は戻らないが、キャッシュの上限と確保は呼ぶ前のままに戻す。Limit のあとに `settle` を呼ばなくても、上限が下がったまま残らない。追い出したあとの見積もりが予算の全体を超えたときも同じ。最初の見積もりが予算の全体を超えるときは、何も変えずに `Limit`）。描いたあとは `settle` で伸ばした部分を返し、予算が空いていれば上限を望む量に戻して、戻した確保を持ち続ける対話として申告する（上の待機の条件）。
- 流れ：エディタは `register_external`（入力。替えるときは `unregister_external` で外す）→ `CacheLease::open` →（編集操作ごとに）`admit_cached`（表示する計画で）→ `render_view`（§12.8）か `render_cached` → `settle`。一括は、ヘッダから compile → `admit`（プールの外。読むファイルの長さが分かれば `input_len` で渡す）→ 一括のプールで読み・描き・書き → 確保を落とす。kura-core の `EngineRuntime::admit_bulk`・`open_cache`・`admit_preview` が同じストリームで、並列の数はそれぞれのプールのスレッドの数。
- 判定の式（NFR-17。§16）：子プロセスの peak memory footprint − 基準（実行コンテキストを作るだけの子。保存のケースはアプリのコーデックセットも作る子。文書・セッションの履歴は実測の側に入る）≤ 予算。macOS の CI の煙のテスト（kura-devtools の `mem_smoke`）は、実測 ≤ 見積もり × 1.25 ＋ 4 MiB（アロケータの断片・スレッドのスタック・タイル 1 枚ぶんの一時の領域の余裕）を確認する。`mem_smoke` の基準は同じ子で、ファイルに触れる前（プール・エンジン・コーデックセットを作ったところ）まで回したもの（形を読むのにファイル全体を読む aseprite の部分も読む段に入れる）。見積もりには読むファイルの長さを渡す。ケースは、プログレッシブの JPEG → 回転・Lanczos → PNG（`fast`）、PNG → Indexed8 → PNG、WAV → 音量 → Ogg Vorbis、層の多いアニメの aseprite（256²・8 層・4 フレーム・リンクあり）→ 反転 → APNG、1px の市松の 2048² の Gray8 の PNG → 8 連結の塗りつぶし → PNG。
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
- 1 MiB 未満の確保を返させる設定（M13 段 7。利用者の決定。ADR-183）：音声のチャンク（1 チャンネル 256 KiB）は確保器（`kura_mac::ReturningAllocator`）が OS へすぐ返す大きさ（1 MiB）より小さく、窓ごとに確保しては捨てると libmalloc が抱え、フットプリントが見積もり（生きている確保を数える）を上回る。アプリは libmalloc の設定 `MallocSpaceEfficient=1`（解放した領域をすぐ OS へ返す。`man malloc` にない設定）で動く：Info.plist の `LSEnvironment` で渡し、kura-devtools は付けて自分を再起動し（比べるときは値を `0` にして起動する）、`mem_smoke` の子にも付ける。`pnpm tauri dev` には効かない（`LSEnvironment` は LaunchServices の起動だけ）。値・予算には効かない。先に試した `malloc_zone_pressure_relief` は macOS 26 で 0 バイトしか返さなかったので入れていない。実測は §12.12 の段 7 の実測と docs/architecture.md の確保器の項。
- 開く読み（M12 の段 4 で決めた）：エディタを開くときの元の読みも、読む段の見積もりを対話（`Class::Interactive`。待たない）で確保する（全体を超えれば `TooLarge`、空いていなければ `Busy`。読み終えたら手放し、入力は `register_external` で数える。§12.12）。形の読みも予算の外で行わない（M13 段 4B・段 7）：元の形はその段で形の読み取りに必要な量を対話の枠で待たずに確保してから読み、段ごとに確保して読んだ形は丸ごと読む経路に渡して読み直さない（§9.11。アンカーの見出しは確保しない）。
- **音声のエディタの保持量**（M13 段 4。ADR-176）：音声は、公開した今と直前の表示の値（`PartialValue::resident_bytes`。共有しているチャンクを 2 回数えるので保守的）と、公開した波形のレベル 2 つ・組んでいる途中のレベル（`PeaksPatch::fresh_bytes`）を、エディタの確保の `CacheLease::extra` に入れる（公開・組み直しのたびに `set_extra` → `settle`）。確保は描いていない間も「キャッシュの使用量 ＋ extra」になり（足りなければキャッシュの上限を下げる）、`admit_cached` も extra を足して伸ばし（extra を越えては伸ばさない）、持ち続ける対話の申告（待機の条件）にも入る（E47）。画像は数えない（表示のタイルの多くはキャッシュの項目と実体を共有するので、数えるとキャッシュの上限を無駄に下げる。上の「数えないもの」）。
  - 遅延の入力は `register_external` でソースの LRU の上限を 1 回数え、読む段の予算（`admit_read`）は通さない。丸ごと読むとき・作業用のファイルを作るときは、その見積もりを対話で待たずに確保する（§9.11）。
  - 流す・吸着の描画（波形のレベルの作り直しの窓・長い音声の計測の窓・表示の外のゼロ交差の区間）の前の確保は、どれもその区間だけの見積もり（`EstimateSpec::area(output, 区間)`）で `admit_preview` し、空いていなければあとにする（吸着は `Busy`。全体を超えれば `TooLarge`）。長い音声の計測のファンアウトの持つ量（`LoudnessScan` の区間の列。60 分ステレオで 1 MB 未満）は数えていない。
  - 60 分の 48 kHz ステレオの WAV を見えている 10 秒（8 チャンク）の区間で開いて編集操作を適用すると、extra は約 8.4 MB（公開した今と直前の区間の表示の値）、キャッシュはソースの LRU 64 MiB を含めて約 67 MB、確保（持ち続ける対話の申告）は画像と同じくキャッシュの上限（予約枠と同じ 1 GiB。実際に持っている量ではなく上限の申告）＋ extra で約 1,082 MB（段 4 の手動での計測。release・予算 2 GiB）。
- 残したこと：エディタを開くときに読んだ作業領域の持ち越しは、読み終えたあとは予算の外（OS へ返す側は、M11 で 1 MiB 以上の確保をすぐ返す確保器をアプリに入れた（上の「確保器」）。持ち越しの式は変えていない）。JPEG のベースラインは、形だけでは見分けられないので約 2 倍に見積もる。前回の表示（`View`）と `render_cached` の前回の出力は数えていない（上の数えないもの）。aseprite の見積もりの外にあるもの（長さを渡さないとき・大きいセル・深いグループ・`shape()` の読み）と、まだ長さを使っていないデコーダは §9.9。

### 12.11 プール

- エンジンはスレッドプールを作らない（§8.2）。kura-core の `edit::EngineRuntime` が、エンジン 1 つ・プレビューと一括の 2 つのプール・予算を持ち、開いているライブラリに 1 つ置く（M11 の `edit::EngineServices`。解析・サムネイル・試聴の PCM・アニメのストリップ・M12 のエディタが同じ予算とプールを使う。最初に使うときに作り、ライブラリを開いている間は作り直さない。キャッシュは作ったエンジンに縛られるため。外部ツールの場所を変えたときに作り直すのはコーデックセットだけ。docs/architecture.md §15）。`Engine` には `preview(|e| …)`・`bulk(|e| …)` の閉包の中からだけ触れる（プールの `install` の中で描くので、グローバルのプールに漏れない）。閉包はプールの中から入れない（debug のビルドで止める）。
- 大きさの既定（`pool_sizes`）：プレビュー max(1, ⌊コア/4⌋)・一括 max(1, コア − プレビュー)。16 コアで 4・12、8 コアで 2・6、4 コアで 1・3（1 コアだけは 1・1）。設定（`RuntimeConfig`）で変えられる。スレッドの名前は `kura-edit-preview-N`・`kura-edit-bulk-N`。
- 分ける理由：一括を流している間も、プレビューのワーカーが空く（段 10 の調査：分けると p95 27.6 ms、相乗りすると 59 ms）。
- 予算の確保（待つことがある）は、閉包に入る前（プールの外。ジョブのスレッド・プレビューの輪のスレッド）で行う。ワーカーの中で待つと、ほかの描画のワーカーを塞ぐ（試作で 2.3〜3 倍遅い）。
- 値はプール・スレッドの数によらない（E1・NFR-16。kura-core の `two_pools_render_the_same_value_at_once`）。QoS（スレッドの優先度）は段 10 では試していない。

### 12.12 セッション

- `session::EditSession` は純粋な構造（OS・時刻・スレッドを使わず、描画・計画・キャッシュも持たない）。状態を変える関数は `&Engine` を受け取り、登録表（操作のバージョンと追記だけの引数）と上限だけを読む。エディタの中の ⌘Z・⇧⌘Z はこれで実現する（ADR-141）。
- 履歴は文書のスナップショット（`Snapshot`：`Arc<Head>` と `Arc<[Arc<SNode>]>`。コピーするのは `Arc` 2 つ）の列で、逆操作は持たない。ノードは編集操作のあいだで `Arc` のまま共有する。追記だけの配列の引数は `AppendLog`（64 個ずつの切れ目を `Arc` で持ち、連鎖のダイジェストは `op::append_chain`。§7.1）。`Snapshot` は Send＋Sync で、コピーして描くスレッドへ渡す。ノードのキーは `Registry::doc_node_key` と同じ値。
- 編集操作（`Edit`。15 種。M20 段 5 でメインチェーン互換化＋DAG 構造の編集操作 5 種、段 6 で `SetWorkingColorSpace` を追加）：
  - メインチェーンの構造の編集操作：`AddNode`（メインチェーン［出力 0 から入力 0 をたどる主チェーン］の `at` 番目に足す。ID は `next_id` から払い出し、シードは指定がなければ ID の値（§4.1）。2 つ目からの入力は文書の入力か、循環しない既存ノード）・`RemoveNode`（メインチェーン上の未外部参照ノードを消して前後をつなぎ直す）・`MoveNode`（メインチェーン上で `to` 番目へ動かし、ブランチ付き合流ノードはブランチごと DFS 順を保って移動する）。
  - DAG 構造の編集操作（M20 段 5。§20.5）：`InsertSubgraph`（1 つ以上の新規ノード列 `SubgraphNode` と任意のつなぎ先 `SubgraphSplice::{Output, NodeInput, ReplaceConsumers}` を 1 操作で挿入し DFS トポロジ順へ整列。`Committed.created` にルート／合流ノード ID）・`RemoveSubgraph`（指定ノードを削除し、必要なら下流を `replacement` へつなぎ直した上で他から参照されなくなったプライベート上流枝ノードのみを一括回収）・`RewireNode`（既存ノードの入力ポート列 `inputs` を差し替えて DFS トポロジ順へ再整列）・`AddInput`（非 `Primary` 入力スロット追加、`reuse_existing` 対応、`Committed.created_input` に追加 ID）・`RemoveUnusedInputs`（未参照の非 `Primary` 入力スロットを掃除、`Primary` は保護）。
  - ノード・出力・文書全体：`SetEnabled`（0 入力操作の無効化は `BadInput`）・`SetParams`（引数をまとめて）・`SetParam`（項目 1 つ）・`AppendItems`（追記だけの配列に要素を足す）・`SetOutput`（形式・量子化・展開。つなぐ先は変えない）・`SetWorkingColorSpace`（作業の色空間 `Option<WorkingColorSpace>` を替える。M20 段 6）・`Replace`（文書を丸ごと。今のスキーマの文書）。
- 構造の編集操作の検証（M20 段 5 改訂）：メインチェーン 3 操作は出力 0 から入力 0 をたどって文書の入力に着くメインチェーン上で受け付け、0 入力根の文書・メインチェーン外ノード・他枝や他出力から参照されているノードの削除・循環を生む移動は `Invalid`（`BadGraph`）。DAG 構造の編集操作も存在しないポート・自己参照・閉路（反復 3 色 DFS で検出）・空部分グラフ・`Primary` 追加・参照中ノードの `replacement` なし削除は `BadGraph`、0 入力ノードの無効化は `BadInput`、ノード数上限や `MAX_USER_NODE_ID`／`u16::MAX` 超過は `TooLarge`。操作後の `Snapshot.nodes` は決定的な DFS トポロジ順に整列する。
- 検証は変えたところだけで行う：形（`check_structure` と同じ規則）→ 値の深さ・大きさ → 文書の大きさ（`MAX_DOC_BYTES`。差分で求める）→ 読み直せること（E8。移行するノードだけ `resolve` に通す）。エラーの順は、文書をコピーして全体を確認する参照の実装と同じ。拒否した編集操作は、仮の値も含めて状態を変えない。
- まとめ方に時刻を使わない：
  - `CommitMode::Step`（1 操作）・`CommitMode::Merge`（同じ引数を続けて変える編集操作を 1 操作にまとめる。キーは `SetParam` が（ノード, 名前）、`SetParams` が（ノード）。まとめられない編集操作は Step と同じ）・`seal`（まとめを閉じる）。
  - 仮の値（`preview`）は履歴に入らない（前の仮の値は捨てる）。`commit_preview`（番号を引き継ぐ）・`cancel_preview`。
  - ドラッグは preview を繰り返して離したときに Step、キーボードの矢印・数値の入力は Merge、blur・Enter で seal。
  - Merge で 1 つ前の編集操作と同じ内容に戻ったら、その編集操作を消してまとめを閉じる。土台になった編集操作にはまとめない。何も変えない編集操作は投入しない（`noop`。16.0 と 16 は同じ）。
- `Rev`：新しい内容の状態ごとに振る番号。単調に増え、内容の違う状態に同じ番号を振らない。undo・redo は戻った先の編集操作の番号を返す（同じ編集操作には同じ番号）。`snapshot(rev)` は、履歴の編集操作・今の仮の値・直前に捨てた仮の値 4 つまでを引ける（描いている途中の要求のため）。
- 上限（`HistoryLimits`）：1,000 操作と、共有を除いた文書の 64 MiB の早いほうで、古い編集操作から捨てる（カーソルは土台より前にならない）。バイトは「土台の文書の長さ ＋ 各編集操作が 1 つ前の編集操作と共有していない部分」で、正規の JSON の長さで数える見積もり（決定的にするため、アロケータの値を使わない）。実メモリは、ブラシの追記で見積もりのほぼ 1 倍、引数の変更で約 10 倍、開いた文書は JSON の約 8 倍（serde_json の値。5 万本で 114 MB）。上限に実メモリの倍率を掛けるかは後で決める。
- 保存のフラグ：`mark_saved`・`is_dirty`（開いた文書は保存したものとみなす）。M12 の段 4 で `mark_saved_at(rev)`（保存のジョブは投入時のヘッドを描き、その間も編集を続けるので、ジョブが終わったときに投入時の番号にフラグを付ける。番号は内容ごとに振るので、履歴から捨てた編集操作の番号でもよい）・`clear_saved`（下書きから開いたとき：開いた文書はまだ保存していない）・`saved_rev` を足した。
- 編集操作（`Edit`）と `CommitMode` は serde で JSON にできる（M12 の段 4・M20 段 5〜6 拡張。エディタとの通信）：`type` で種類を分け（`addNode`・`removeNode`・`moveNode`・`insertSubgraph`・`removeSubgraph`・`rewireNode`・`addInput`・`removeUnusedInputs`・`setEnabled`・`setParams`・`setParam`・`appendItems`・`setOutput`・`setWorkingColorSpace`・`replace` の 15 種）、項目は camelCase、`AddNode.seed`・`SubgraphNode.seed` は 10 進の文字列（数でも読む。JS の数は 2^53 を超える整数を表せない）、未知の項目は拒否する。feature `specta` で TS の型になる（引数の JSON は名前の付いた `JsonValue`。specta の `serde_json::Value` の型は入れ子を展開して書き出せない）。
- 下書きの形式は作らない（M12）。ヘッドの文書と土台のバージョンから作り直す API（`open`・`open_json`。`open_json` は `Engine::load` を通して古いスキーマを移す）だけを持つ。作り直すと同じ文書・同じキーになる。
- **下書き**（M12 の段 2。kura-core の `edit::drafts`、表は docs/data-model.md §4「保存とバージョン（M12）」）：エディタのヘッドの文書（内容アドレスの部品。§4.4）と、その土台（開いたときの今 `items.hash` とヘッドのバージョン。保存の `Base`）だけを、アイテムごとに 1 つ持つ（`edit_drafts`）。アプリが落ちても、開き直すと同じ文書（同じルート）に戻せる（S17）。
  - 開く（`drafts::open`）と `fresh` を返す：土台が今とヘッドのバージョンに等しく、ゴミ箱になく、土台を待っている保存のジョブ（`after_job`）が動いていない（待ち・実行中・一時停止でない）。偽なら、置いたあとに別の保存でアイテムが変わったので、その土台で保存すると `Conflict`（どうするかは利用者が選ぶ。UI は段 5）。
  - エディタが保存を投入したあとも編集を続けて置く下書きは、`after_job` にそのジョブを書く（土台はそのジョブの土台）。保存のジョブのトランザクション 2 が、保存した文書と同じ下書き（待っていないか、このジョブを待っていたもの）を消し、このジョブを待っていた下書きは土台を新しいヘッドに付け替える（`settle_after_save`。別名で保存は元のアイテムの下書きに同じ規則、土台は元のアイテムのヘッドのまま）。ジョブがもうコミットしていれば、置くときに付け替える。ほかの下書き（別の保存の前に置いたもの）は残り、開くと `fresh` が偽。
  - 捨てる（`drafts::discard`）・アイテムを消す（CASCADE）と行が消える。下書きを置き換える・捨てると前の文書の部品が孤立しうるので、GC の部品のフラグ（settings の `gc.parts`）を置き、段 3 の GC が片付ける（ゴミ箱を空にする処理は、消したアイテムのものをその場で片付ける。§14「GC のジョブ」）。
  - エディタ（段 4）は、ヘッドが変わるたび（確定・取り消し・やり直し）に、下書きのスレッド（`kura-edit-draft`。エディタごとに 1 つ）へヘッドの文書のスナップショットと土台を要求する。要求は最新の 1 つだけを持ち、前に置いてから 3 秒（`autosave::INTERVAL`）たってから置く（`to_graph`・部品に分けて DB に書くのはこのスレッドで、1 操作の往復に載せない）。保存していないヘッドか保存のジョブが動いているときは置き（ジョブが動いていれば `after_job`）、保存したヘッドに戻ったら捨てる。保存を投入するときにもヘッドを `after_job` 付きで要求する（保存した文書と同じなら保存のジョブが消す）。閉じるときは待っている要求を置いてから止める（`autosave::tests::requests_are_thinned_and_the_last_one_is_written_on_close`：間隔の中の要求は最新の 1 つだけを持ち、閉じるとそれを置く）。下書きから開いた文書は保存していないもの（`is_dirty` が真）。
- **エディタのセッション**（M12 の段 4。kura-core の `edit::editor`。IPC は docs/architecture.md §3、配信は §12.13）：開いているライブラリに 1 つ（`EngineServices` が持つ。M12 の決定）。`EditSession`・ノードのキャッシュ（`register_external` で入力を数え、`CacheLease` で確保）・バージョンごとの計画（rev → 計画の小さな LRU。8 つ。取り消しで描画のノードを読み直さない。§12.4）・前回の表示（`View`）・入力を持つ。
  - 開く（`editor::open`）：同じアイテムの保存のジョブが終わっていなければ（`save::pending_save`。待ち・実行中・一時停止で、別名で保存・バージョンに戻すも元のアイテムで数える）、下書きから開くでも開かずに `SavePending`（セッションを作らないので編集操作は届かず、下書きは変わらない。終わったあとは下書きが新しいヘッドに付け替わっているか消えていて、次の保存は `Conflict` にならない。ADR-189。`a_pending_save_refuses_opening_and_keeps_the_draft`・`resuming_the_pending_save_lets_the_next_save_succeed`・`canceling_the_pending_save_opens_from_the_draft`）。アイテムのヘッドの文書（下書きから開くなら下書きの文書と土台）と、元（アンカーがあればアンカー。使えなければ元を記録のデコーダで読み直して照合する。保存のジョブと同じ順）を読む。読む段の見積もり（`Engine::estimate` の読む段。デコーダの作業領域・ファイルの長さを含む）を対話で待たずに確保し、全体を超えれば `TooLarge`、空いていなければ `Busy`（§12.10 の「開く読み」の決定）。読み終えたら手放し、入力を `register_external` → 予約枠 `set_reserved(default_reserved)` → `CacheLease::open`。前のエディタは閉じる。画像と音声だけ（M13 段 4。ほかの種類は `Invalid`「… は編集できません（画像と音声だけ）」、アイテムの種類と読んだ内容（音声か）が合わなければ `Invalid`。ゴミ箱のものは `Conflict`）。音声の元の読み方（遅延のソース・丸ごと・作業用のファイル）と予算は §9.11（遅延の入力は読む段の予算を通さない）。開いた結果（`Opened`）は元の形の要約（`SourceInfo`。音声は `audio: { rate, channels, frames, bits, float, loop, decoder, lazy }`。`bits`・`float` は元のファイルのサンプルの形式、`decoder` は値を読んだデコーダの識別子、`lazy` は遅延のソースで開いたか）と、元のファイルの形式 `original_format`（バージョン 0 の拡張子の形式。出力の形式の `Keep` が書く形式で、元と違う形式で保存したアイテムでは今の拡張子と違う。画面の「元と同じ（…）」と元の形式に書けるかの判定はこれで行う。`SourceInfo.format` は画素の形式でファイルの形式ではない）を持つ。
  - 編集操作（`editor::step`）：編集操作をまとめて適用し、描くのは最後に 1 回。仮の値・確定の編集操作は、ヘッドに適用した文書で計画を作れることを確認してから仮の値にし（`EditSession::preview_if`。確定の編集操作はそのあと `commit_preview`）、作れなければ拒否して状態を変えない（前の仮の値・その計画・表示もそのまま。それより前の編集操作は残る。`rejected_steps_keep_the_previous_provisional`）。描画の編集操作（`Paint`）は、末尾が有効な `paint.actions` ならそこへ追記、ほかなら末尾に足す 1 操作（最初の 1 本も 1 操作。M12 の決定）。レベルは Rust が `choose_level` で決め（要る装置の画素は等倍の大きさ × 1 画素あたりの装置の画素、操作中は 1 段階粗く。ドット絵は DB の実効値）、確保（`admit_preview`）はプールの外、`render_view` はプレビューのプール。新しい表示の要求（編集操作・`edit_view`）が来たら `Latest::supersede` で前の描画を止め（適用した編集操作は残る）、止めた描画は `superseded` で返す（取って代わった要求が表示を返す）。描けなければ（予算・文書のエラー）表示だけを失敗にして、編集操作は適用されたまま返す（取り消せる）。予算が足りないとき、キャッシュのヒットを引いた見積もりが全体を超えれば `TooLarge`、ほかは `Busy`。
  - スポイト（`editor::sample`）：今の rev の等倍の計画で `spoit`（レベルの値からは取得しない。E23）。表示の要求ではないので、描いている途中の表示を止めない（`Latest` の世代を払い出さずにロックを待つ。止めると、止めた要求の代わりの表示がどこからも返らない。止まるのはエディタを閉じたときだけ。`sampling_does_not_supersede_a_render`）。
  - 保存（`editor::save`）：確定したヘッドを `to_graph` して保存のジョブへ（`start_save`）。出力の形式を変えるなら、先に `SetOutput` の編集操作を確定する（取り消せる）。バージョンに戻す以外は、投入前に、ヘッドの文書を compile した出力の形をこの環境で書けるかを今のコーデックセット（`EngineServices::codecs`。保存のジョブ・`edit_formats` と同じ組。開いたときの組ではない）で確認し、書けなければ投入せずに `FormatUnavailable`（`edit::save::save_format`。代わりの形式は、音声は Ogg Vorbis、Ogg Vorbis に書けない形（9 チャンネル以上・8〜192 kHz の外）なら WAV、画像は PNG。src-tauri の message に入る）。画像の保存も確認する（M13 段 3）。音声の上書き・バージョンに戻すは、前（土台のバージョンの文書）と後（確定したヘッド。バージョンに戻すは戻す先のバージョンの文書）を今の入力の形で compile した長さ（フレームとレート。描かない）を応答に添える（`SaveStarted::lengths`。素材の設定が新しい長さに合うかをフロントが比べる。`duration_ms` は丸めるのでレート変換・1 ms 未満の切り詰めで同じになり、解析の `kura.read` は解析のあとにしか新しくならない。`audio_saves_report_the_lengths_before_and_after`）。保存の間も編集を続けられ、同じアイテムの保存が待っている間は次の保存を拒否する（`Busy`。土台がずれて `Conflict` になるため）。待っているかは、エディタが投入した保存に加えて DB の保存のジョブ（同じアイテムの待ち・実行中・一時停止の `edit`）で見る（`save::pending_save`。エディタを閉じて開き直しても効く。形式を変える編集操作を確定する前に見て、`start_save` も部品を置くのと同じトランザクションで再確認する。`a_pending_save_blocks_the_next_save_even_after_reopening`）。ジョブが終わったことは次の要求（`edit_view` を含む）でジョブの行を見て知り、上書きは結果のバージョン・内容で土台を更新して `mark_saved_at(投入時の rev)`、別名で保存はフラグだけ（土台は元のアイテムのヘッドのまま）、バージョンに戻したら開き直す（`needsReopen`。編集操作・保存は `Conflict`）。保存が予算を待って待機していれば、エディタのキャッシュを空にして確保を戻す（入力は数え直す。予約枠は外さない。M12 の決定）。
  - 閉じる（`editor::close`・`EngineServices::close_editor`。エディタを閉じる・ライブラリを閉じる・切り替える・終了のどれでも同じ。`LibrarySession::close` が DB を閉じる前に呼ぶ）：中止 → 保存に貸していた入力を引き上げる（`withdraw_input`。M13 段 4。§14）→ キャッシュを空に → 確保を落とす → 予約枠を 0 → 公開した表示・波形のレベル・入力を外す（NFR-17・ADR-154）。音声の状態（波形のレベル・計測・作業用のファイルの参照）も一緒に落ち、作業用のファイルはほかに利用側（試聴・保存）がなければ消える。予約枠は持ち主（立てたエディタのセッション。`EngineServices` が持つ）だけが外す（閉じ終わる前に別のアイテムを開いても、古いエディタの閉じ終わりが新しいエディタの予約枠を消さない。`closing_while_another_item_opens_keeps_the_new_reservation`）。
    - 開く途中（`open` が返る前）に閉じる（F15・docs の検証後の修正。利用者の決定）：セッションは `open` が返るまでフロントに届かないので、`editor::cancel_open(engine, item_id)`（IPC は `edit_cancel_open`）でアイテムを指す。ストアのエディタがそのアイテムを開いている途中（`finish_open` が状態を置く前。状態のロックは最初の表示を描く間も保持するので、ロックではなく開き終えたフラグで見分ける）なら、ストアから外して上と同じ経路で閉じる（ほかを開くときの `take_editor(None)` → `shutdown` と同じ）。止められた `open` は `Canceled`（IPC の code は `Conflict`）で返り、作業用のファイルの書きかけ・予約枠・確保を残さない。開き終えたエディタ・別のアイテムには何もしない（閉じる操作が遅れて届いても、次に開いたものを壊さない）。止めと開き終えるのが競えば、開き終えた直後のエディタを閉じることがある（フロントはもう閉じているので害はない）。フロント（`editorStore` の `closeEditor`）は「開いています…」の間に閉じると送り、ほかを開くときは送らない（次の `open` が前を止める）。止めた `open` の `Conflict` は出さず、止めが間に合わずに開き終えたら届いたセッションを `edit_close` で閉じる。止めの応答が来る前に次の `edit_open` を送らない（遅れた止めが、同じアイテムを開き直した新しい開く途中を止めないように）。`work_tests` の `work_file_creation_stops_on_cancel`・`cancel_open_leaves_opened_editors_and_other_items_alone`、フロントの `editorCore.test.ts`。`editor::tests` の `open_reserves_the_budget_and_close_returns_it` が、開くと対話の使用量と予約枠が 0 より大きく、閉じると 0 に戻ることを確認する。
- **音声のエディタのセッション**（M13 段 4。kura-core の `edit::editor::audio`。ADR-176。表示は §12.8、配信は §12.13、IPC は docs/architecture.md §3）：
  - **ハンドルの編集操作**（`Step::Handle { handle, node, mode }`。`Paint` の音声版。`audio::handles::handle_edit`）：`handle` は `Trim { start, end }`・`FadeIn { end }`・`FadeOut { start }`・`Loop { range }`（range が null なら消す）で、どれも表示している出力のフレーム。`mode` は `Preview`（ドラッグの途中）か `Commit(Step | Merge)`。対象のノードより下流の時間の写像を逆にたどり、ノードの座標の引数にする。
    - 対象：`node` があれば、その操作がハンドルの操作（`audio.trim`・`audio.fade`・`audio.set_loop`）と同じであること（違えば `Invalid`「このノードは {op} ではありません」。出力につながっていないノードも拒否する）。なければ末尾に足す（`AddNode`。下流の写像がないので値はそのまま引数。fade は `{ fadeIn: 0, fadeOut: 0, curve: "linear" }` に重ねる。trim の終わりが出力の長さを超えたら入力の終わりに詰める）。
    - 連鎖：切り詰めは「今の文書（仮の値を含む）で対象を外した計画」の連鎖（`editor::handle_chain`。外していれば今の計画。ハンドルの座標は対象を外した表示のもの。後ろに `end: null` の trim があると対象の有無で下流の写像が変わるため）、ほかは今の計画の連鎖。写像できなければ `Invalid`「後ろの操作で時間の対応が決まらないため、ハンドルでは変更できません」。
    - 引数：区間の始め（trim の start・ループの start・フェードアウトの始め）は `back`、区間の終わり（trim の end・ループの end・フェードインの終わり）は `back_end` で戻す（`fadeOut = inFrames − back(start)`）。区間の終わりが、入力の終わりを下流で写像した位置（出力の終わり）以上なら入力の終わり（trim は `end: null`。下げるレートの往復は入力の長さを超えたり手前に戻ったりするため）。動かさなかった側（ヘッドの引数を下流で写像した値、つまりフラグと同じ値）はヘッドの引数のまま（往復の丸めでずらさない）。フェードインの終わり 0 は `fadeIn: 0`、フェードアウトの始めが出力の終わり以上なら `fadeOut: 0`（写像しない。下流に trim があると、出力の先頭・終わりちょうどは写像した先の区間の外になり戻せないため）。trim の始めが終わり以上・枠が入力の外、ループの始めが終わり以上は `Invalid`。
    - 適用方法：有効なノードは `SetParams`（ヘッドの引数に重ねる）。外したノードは引数と有効を 1 操作で替える `Replace`（エンジンの `Edit` に複数の編集操作を 1 操作にまとめる API がないため。まとめのキーを `EditSession::merge_preview_as_params` で `Params(node)` にするので、続く数の欄の merge の編集操作も 1 操作にまとまり、⌘Z 1 回で外す前に戻る）。preview → commitPreview は 1 操作。拒否した編集操作は状態を変えない（ほかの編集操作と同じ）。
    - 切り詰めのツールの順は画像の切り抜きと同じ：開くとき `preview setEnabled false`（対象の入力を出す）、確定は `[cancelPreview, handle{Trim, node, step}]`（`handle` だけでも同じに写像する）。
  - **波形のレベル**（`audio::peaks`）：エディタが持ち、組み終えたものだけを公開して配る。
    - レベルの引数は `PeaksParams::default()`（256〜65,536 の 5 レベル）。公開のたびにセッションの中で増やす**レベルの世代**の番号を付け（今と直前の 2 世代を配る）、`/edit/{s}/{世代}/peaks/{bin}/{tile}`（immutable。§12.13）で配る。同じ番号で違う内容を二度と公開しない（取り消しで同じサンプルに戻っても新しい世代）。表示の情報の `peaks` は `{ rev（その世代。なければ null）, rate, channels, frames, bins（その世代にあるレベル）, tileBins（1,024）, changed, pending }` で、`rev` は文書の rev と比べない。
    - 土台（開くとき）：ヘッドが元（バージョン 0）・入力の記録の値のダイジェストが事実の行と同じ・レベルのファイルのレベルの並びと形が入力と同じなら、ライブラリの `peaks/ab/<hash>.peaks` を最初の世代で公開し、空の文書（`Graph::new_single()`）の計画 → 今の計画の `Engine::delta` の出力の範囲を変わりうる区間にする（編集操作を適用していなければ空で、開いた瞬間に概観が出る。量子化のある出力は差分が全体になって作り直しになる）。下書きから開いて変わりうる区間が空でなければ、土台は編集操作の前の波形の仮のレベル（`pending`）で、修正し終えたら新しい世代で公開する。ライブラリの解析は約 22 秒（256 × 4,096 フレーム）を超えると細かいレベルを書かない（`analysis::plan::peaks_params(frames)`）ので、そのときは粗いレベルを仮の世代で出すだけ（`bins` は持っているレベルだけ）で部分更新の元にはせず、全体を作る。土台がなければ全体を作る。
    - 編集操作のあと：表示の変わった区間を変わりうる区間に足す（レート・チャンネルが変われば全体。長さの変化は `PeaksPatch` が末尾を足す）。組みかけのレベルの rev が今と違えば捨てる。操作を足す編集操作（`AddNode`）は、エンジンの推論が足したノードの効果を全体とするので、長い音声では足すたびに全体を作り直す（引数だけを変える編集操作は区間。段 7 の実測で重ければ推論を細かくする）。
    - 修正する（操作中でないときだけ）：`PeaksPatch` を作り、R のうち、その表示で描いた範囲に掛かる有効なチャンクを表示の値からコピーせずに渡す（範囲の外の「有効な」チャンクは渡さない：編集操作を適用していない長い音声は全チャンクが遅延の入力の参照で有効なので、渡すと元の全体をソースから読み回すため）。残りが `PEAKS_SYNC_FRAMES`（2^21 フレーム）以下なら編集操作の中で流して修正する（全体を表示している短い音声は表示の値だけで済む）。超える部分はバックグラウンド処理にする。修正し終えたら新しい世代で公開し、それまでは前のレベルを出す（`pending`）。組み立ての中止（新しい要求・閉じる）は組みかけを残し、ほかのエラーは捨てて次に最初から作る。`changed` は前に報告した世代からの変わり（前に公開したレベルと形・レベルの並びが同じなら R、違えば `all`）で、報告したら空にする。
  - **バックグラウンド処理**：`edit_view { work: true }`（操作中でない）の 1 回の区切り（`WORK_SLICE` 40 ms）は、締め切りを 1 つ決め、波形のレベルを先に、残った時間で長い音声の計測を進める（波形は画面の主で、どちらも出力の全体を流すので、順に済ませたほうがどちらも早く済む）。波形のレベルは、見えている区間（`visible`）に重なる窓（`STREAM_CHUNKS` ずつ）から流す。窓ごとに区間だけの見積もりで確保し（空いていなければあとにする）、時間が来たら返して次の区切りで続ける。別のスレッドは使わない。表示の情報の `work` は「レベルを修正している途中か、今の出力を計測している途中」で、フロントは操作が止まってから `work: true` で再要求する。
    - 区切りはチャンクごと（段 7。`audio::slice`）：窓の途中でも、締め切りまでの残りと 1 チャンクを流す時間の見積もり（`Pace`：窓ごとのかかった時間 ÷ チャンクの数の、半分ずつの移動平均。窓の前の確保・プールに入る計算コストを含むので、チャンクの少ない窓ほど大きめに出る。波形のレベルと計測で別に持つ）から流すチャンクの数を決める（見積もりがなければ 1 チャンクで測る）。締め切りまで十分なら窓を丸ごと、近づいたら窓の前から収まる数だけを 1 回で流し、過ぎたら止める。続き（窓の残り）は次の区切りで流す。見積もりどおりなら区切りは締め切り ＋ 1 チャンクまでで終わる（(n − 1) × 1 チャンク ≤ 残り）。窓の描画は（チャンネル, チャンク）の並列なので描いている窓を途中で止めず、窓を小さくもしない（流す量を保つ）。負荷の急変で見積もりが外れた部分は越えうる。バックグラウンド処理の区切りでは、波形のレベルの残りが編集操作の中で直せる量（`PEAKS_SYNC_FRAMES`）以下でも区切りを守る。結果は切り方によらず同じ。
    - 進まないとき（段 7 の検証後の修正）：1 回の `work: true` の要求で、エラー（ソースの読み・組み立て・計測）か予算の拒否（「空いていなければあとにする」）のために 1 チャンクも進まなければ、表示の情報の `workStalled` を立てる（表示は `shown` のまま。中止・締め切りでは立てない。バックグラウンド処理が残っていないときも立てない）。波形のレベルの読みのエラー・予算の拒否は組みかけを残し、次の区切りで続きから試す（進捗は戻らないので、読めない間は毎回 0 チャンクになり、読めるようになれば続きから進む）。組み立てと表示の値を渡すところのエラーは組みかけを捨てて次に最初から作り、その区切りの進捗は 0 と数える。warn は失敗が続く間は最初の 1 回だけ（流せたら数え直す）。フロントは `workStalled` の応答で連鎖をやめ、150 ms 待って再要求し、続けば 1 秒から倍々に 8 秒まで待つ（進めば連鎖と待ちを元に戻す。docs/design.md §3.1「音声エディタ」。ソースが読めない間に IPC の往復の速さで要求し続けないため）。`peaks_tests` の `background_peaks_report_a_stall_while_the_source_cannot_be_read`・`background_peaks_report_a_stall_while_the_budget_refuses`・`finished_work_is_not_reported_as_stalled`、`measure_tests` の `long_measure_reports_a_refused_budget`、`slice.rs` の `stalled_means_blocked_without_moving`、`waveController.test.ts` の「バックグラウンド処理が進まない応答」。
    - バックグラウンド処理のストリーミングの読み取りはソースの LRU に入れない（§9.11 の読み通し）。
  - **ラウドネス**（`edit_measure`。`audio::measure`）：今の rev の出力（量子化のあと）の `audio.loudness` v1 を、`samplesId` ごとに 8 件（`RESULTS`）保持する（同じサンプルなら再計測しない）。`Latest` の世代を払い出さない（表示を止めない。止まるのは閉じたときだけ）。表示の情報の `loudness` にも、保持している状態（`idle`・`measuring { samplesId, progress }`・`ready { samplesId, loudness }`・`failed { samplesId, message }`）を毎回載せる。値は M11 の素材の事実と同じ形（`loudness`・`loudnessReason`・`loudnessRange`・`truePeak`・`samplePeak`）。
    - 短い音声：出力と、全体を描くときに作るどのノードの値も `WHOLE_VIEW_BYTES` 以下（`Engine::estimate` の全体の見積もり。キャッシュのヒットは引かない）なら、`render_cached`（キャッシュを引いて全体）の値に適用してすぐ `ready` を返す。範囲の描画・継ぎはぎの表示の値は解析に使わない。長い元 → gain → trim のように上流に長い値ができる文書は、出力が短くても長い音声と同じ扱い。
    - 長い音声：計測を予約して `measuring { progress: 0 }` を返す（同じ出力を計測している途中ならその進み。予約は 1 つで、ほかの出力の途中の計測は捨てる）。バックグラウンド処理で、今の出力を窓（`MEASURE_WINDOW_CHUNKS` = 4 チャンクまで。締め切りが近ければ窓の途中まで。値に効かない）ごとに先頭から `stream_audio` で流し、ストリームの解析のファンアウト（`Engine::analyze_stream`）に渡して解く。途中の計測は流し終えたフレームで持ち（段 7。前は窓の番号）、中止された窓はファンアウトに渡さず、次の区切りで流し直す。結果は全体の値に適用した解析とビット単位で同じ（E35・E39）。エラーは `failed` として保持する。
    - 操作中は進めない。途中の計測を捨てるのは、操作中でない確定の表示（仮の値がない）で今の出力の `samplesId` が計測している出力と違うときと、`edit_measure` がほかの出力を予約したときだけ（ドラッグ中・仮の値の表示では残し、`cancelPreview` で同じ出力に戻れば続きから計測する）。確定の編集操作でサンプルが替わってから取り消しで戻っても、再計測は `edit_measure` から。
  - **ゼロ交差**（`edit_snap(frame, radius)`。`audio::snap`）：`Latest` の世代を払い出さない（スポイトと同じ）。半径は `SNAP_MAX_RADIUS`（4,096 フレーム）で切る。読む区間は [f − r − 1, f + r + 1) ∩ [0, n)。公開した表示（今の rev で区間を覆うもの）から読み、覆っていなければロックの中で区間だけを描いて読む（`render_area`）。チャンネルの和 m について、g は「m[g] == 0、または m[g − 1] と m[g] の符号が逆」の位置（前が 0 の位置は交差に数えない）で、|g − f| ≤ r のうち最も近いもの（同じなら小さい g）。左端の f − r − 1 は前のサンプルと比べるためだけに読む。なければ `found: false` で f を返す（`nearest_zero_crossing`。和は表示用の f32 で、kura-core なので決定性の規則の外）。
  - **書ける形式**（`edit_formats`。`editor::formats`）：確定したヘッドの計画の最初の出力の形（全体を compile しない：今の計画かバージョンごとの計画がヘッドのものならそれを読み、なければ今の計画からの差分で作る。編集操作と同じ状態のロックの中なので、全体を compile するとストローク 5 万本で約 290 ms 編集操作を待たせていた。今は読み p50 0.07 ms で、読み続けている間の編集操作も読まない間と同じ p50 8.5 ms。M13 段 7 の 2 回目の検証後の修正。`formats_with_many_strokes`）と、今のコーデックセット（`EngineServices::codecs`。保存のジョブ・`editor::save` の確認と同じ組）で、形式の表のアイテムの種類（出力の形が音声なら音声、ほかは画像）の行すべて（`decodes_to` のあるもの。書けない行も返し、選択肢はフロントの形式の表が決める）を返す。行は `{ format, ext（代表の拡張子）, available, missingTool, lossless, loopPoints, markers, highBitDepth }`（保存できるものは形式の表の `MetaCaps`）。`missingTool` は外部のツールに頼る形式（今は MP3 の ffmpeg）でライターが組にないときのツールの名前で、ライターはあるが形（レート・チャンネル数・大きさ）が合わない・書けるときは null。`current` は今の出力の形式（`save_format` が解く形式。`Keep` は元の形式）、`fallback` は今の出力の形式に書けないときの代わり（`save_format` の `Unavailable { fallback }`。音声は Ogg Vorbis、それに書けない形なら WAV、画像は PNG。書ければ null）。保存が `FormatUnavailable` で拒否された直後に読めば、拒否した形式とその代わりになる（保存の確認と同じ関数なので食い違わない）。
  - **保存に貸す**：開き終えたときに遅延の入力を保存に貸し、閉じると引き上げる（§14）。
  - **ストリーミング求解の間**（M17 段 3。`audio::solve`。§18.3）：表示の前に、出力に届くノードの申告した解析のうちキャッシュにないもの（`Engine::missing_solves`）のストリーミング求解の推定（`Analysis::solve_ns_per_frame` × 入力のフレームの和）が `SYNC_SOLVE_NS`（25 ms）を超えるか出力が 32 MiB を超えるなら、ロックの中で解かず、ヘッドの計画の要る結果のキーの列で見分ける処理（`PresolveJob`）にして `work: true` の区切り（`WORK_SLICE`。操作中でも進める）で進める。その間は、最後に公開した rev の計画（保持用の計画 `Held`：公開のたびに、その計画の申告した解析の結果をキャッシュの外の解析として保持し、前のものはふつうの項目に戻す）で要求された区間を描いて同じ古い rev で公開し、表示の情報の `solving`（進み 0〜1）を立て `work` を真にする。解き終えた区切りでは今の計画で描いて新しい rev を公開する（前の表示からの `changed` で交差フェード）。解いている間は波形のレベル・計測を進めず、`edit_measure` は短い音声でも予約だけ、`edit_snap` は表示の rev と保持用の計画で読み、ハンドルの編集操作は表示した計画と写像の列が違えば拒否する（「変更を反映しています。終わってから動かしてください」）。前に公開した表示がない・保持用の計画の結果がそろっていない・ストリーミングで解けない解析があるときは、今までどおりロックの中で解く。保存の待機でキャッシュを空にしたら保持する結果を入れ直す（保持する結果は空にしたあとに残る量に数え、待機の間に編集操作ごとに空にし直さない）。処理を作るとき、キャッシュにある上流の結果も処理の中の表に持ち、同じキーを流している途中なら新しい処理に引き継ぐ。解き終えた区切りでは、処理が解いた結果がキャッシュから消えていれば入れ直してから描く。1 回の step は今の処理の残りとストリームの窓 1 つ（16 チャンク）までで、その区間を見積もって確保する。中止・予算の拒否のほかのエラー（ソースの読みなど）のあとは、受け手が窓の途中まで進んでいることがあるのでその処理を最初から流し直し、1 つの処理で 3 回になったら処理を捨ててロックの中で解く経路で描いてエラーを通知する（同じキーの列の間は戻らない）。
  - **試聴の計画**（M17 段 6。`audio::audition`。§18.7）：表示の要求の `audition` があれば、試聴の計画（ノードを外したヘッドの文書のコピー）のストリーミング求解を表示より先に進め、表示のあとに試聴の値を描いて id で引けるストア（今と直前）に公開する。保持用の計画は表示の 1 つだけ（試聴は解き終えるまで表示の音）。途中の計測は役（出力・元・外して聞く音）ごとに 1 つ。
  - **スペクトル**（M17 段 4。`audio::spec`・`audio::spec_average`。式は §18.4 の `kura-spec/1`）：
    - 表示の要求（`edit_view`・`edit_step`）の `spec`（2 つまで。前と後）が、ポート（ノードの入力 0・出力。ノードがなければ文書の出力）・チャンネル・出力のフレームの区間（先のものほど先に作る）を指す。区間は表示の計画（ストリーミング求解の間は保持用の計画）の時間の写像（`Plan::time_chain` の、ポートより下流の連鎖）でポートのフレームに写像し、応答の表示の情報の `spec` に、ポートごとのキー（ポートの指紋の先頭 16 バイトの 16 進）・レート・長さ・式の N・hop・帯域の数・写像の区分（出力 → ポート）・ストアにあるチャンクの区間（`ready`）・`pending` を返す。写像できない（`Unknown`・`Reset`）・連鎖にないノード・選べないチャンネルは応答に出さない。
    - 作る量：1 つのポートの 1 回の要求は、ストアの半分をポートの数で分けた量に入るタイルの数（`max_chunks`。48 kHz で 133（タイル 40 ＋ 64 × 491 バイト）、8 kHz で 22。応答の `maxChunks`）まで要求の順で切る（作ったタイルが同じ要求のほかのタイルに追い出されない）。表示の公開のあと、バックグラウンドの要求（`work`）は区切りの締め切りの残りで（ストリーミング求解 → スペクトル → 区間の平均 → 波形のレベル → 計測の順）、ほかの要求（編集操作・表示）は 2 チャンク（`INLINE_CHUNKS`）まで。1 回のまとまりは 8 チャンクと、一時の作業領域（流したサンプルと帯域の値の行）が 8 MiB（`WORK_BYTES`。予約枠には数えない）に入る数の小さいほう。操作中は、前の要求からキーが変わったポート（後と、ドラッグしているノードより下流の前）を作らない（画面は前 ＋ 曲線で描く）。`ready`・`pending` は最後にストアと照合して決め、`pending` なら `work` を真にする。ポートに届く申告した解析が手元にない（ストリーミング求解の前）ときは作らない（文書の出力も `missing_solves` で確認して拒否する。ロックの中で入力の全体をストリーミングで求解しない）。
    - サンプル：文書の出力は、公開した表示の値が区間を覆っていればそこから、なければ出力を区間で流す（`stream_audio`）。ノードのポートは `Engine::stream_node_port` で流す。どちらも窓の前後 2N を足し、区間だけの見積もり（`area`・`port_area`）で待たずに確保し、読みはソースの LRU に入れない。
    - ストア（`Published` の中の `SpecStore`。16 MiB の LRU。量は列に 1 項目 160 バイトを足して数える。`CacheLease::extra` に数える。スペクトログラムと分け合う。ストアの範囲だけ、保持量の上限は M13 の 70 MiB（A18）から 86 MiB になる：M17 段 9 の `mem_smoke` の `audio-editor-60min-eq` で、60 分の通しのあとにイコライザ・アナライザ・スペクトログラムの全体を出して 70.9 MiB（EQ なしの同じ通しは 66.6 MiB。利用者の決定。ADR-241）。試聴だけの重ね（§18.7）を使っている間の部分はこの上限に含めない）を配信（`/edit/{s}/spec/{key}/{ch}/{レベル}/{番号}`。アナライザはレベル 0 で、タイルはチャンク 1 つ）が状態のロックを待たずに読む。キーは (ポートのキー, チャンネルの符号, レベル, チャンク) で内容は変わらない（immutable）。追い出したタイルは 404 で、フロントは表示を再要求する。
    - スペクトログラム（M17 段 8。`audio::spectro`。§18.4 の「段 8 で作ったもの」）：表示の要求の `spectro` が、見えている区間を時間の縮小のレベルのタイルで作るよう要求する。レベルは Rust が見えている区間と面の幅から選び、応答の表示の情報の `spectro` にレベル・1 列のフレームの数・ストアにそろったタイルの区間・進捗（`wanted`・`built`）を返す。1 つのポートは 1 回だけ流して要るチャンネルをすべて作り、バックグラウンド処理の区切りは波形のレベル・計測が残っていれば半分ずつ分け合う。
    - 圧縮量のレベル（M18 段 5。`audio::dynamics`。§18.8 の「段 5 で作ったもの」）：表示の要求の `dynamics`（ノード・面の幅・作り始め位置）が、ノード（出力の時間の写像の連鎖にあるもの）の表示だけの系列と入力・出力の水準を、波形のレベルと同じビン（256〜65,536）の列にしたタイルで作るよう要求する。レベルは Rust が見えている区間と面の幅から選び、応答の表示の情報の `dynamics` にキー・系列の並び・コピー・選んだレベル・ストアのタイルの区間（選んだレベルとビン 256）・`pending`・全体の量（尺）を返す。作る順は作り始め位置のビン 256 のタイル（メーター）→ 見えている区間 → 曲の全体のいちばん粗いレベル。編集操作・表示の要求では 1 チャンクまで、残りはバックグラウンド処理の区切りで。操作中はキーの変わったノードを作らない。ストリーミング求解の間（保持用の計画にノードがない）は null。
    - 部分の作り直し：文書の出力は、タイルを作ったキー（新しいものから 4 つ。M17 段 8）ごとに、そこからの変わった区間（表示の `changed`。レート・チャンネルが変われば全体、長さが変われば前と今の長さの間も）を貯め、新しいキーでは、貯めた区間 ±(4N − hop) に掛からないチャンクのタイルを、新しい元から順にコピーする（操作中でもコピーしたものは出す）。コピーするときと `ready` を出すときに、今のキーの形をストアに再保持する（配信が引ける）。ノードのポートは作り直す。
    - 区間の平均（`edit_spec_average`）（求めるときは要約だけを保持し、タイルは置かない：見えている部分のタイルを追い出さない）：中心が区間に入るフレームの P を、3 段で決まった順に f64 で足し（チャンクの中はフレームの順、まとまり（16 チャンク。チャンクの番号で揃える）の中はチャンクの順、全体はまとまりの順。どれも 0 から）、フレームの数で割る（パワーの領域）。最大は帯域ごと。dB（f32。−120 で止める）で返す。ノードのポートは、出力の区間を時間の写像でポートに写像した区間の外包で求める。すっぽり入るまとまりはまとまりの要約（2 MiB の LRU）、すっぽり入るチャンクはチャンクの要約（帯域ごとの和・最大・フレームの数。タイルを作るときにも保持する。4 MiB の LRU）を使い（どちらも `extra` に数える）、端のチャンクだけフレームを求める。値は要約を保持しているかによらない。求めるチャンクの数がタイルの速さの見積もりで 25 ms（`SYNC_BUDGET`）に収まればその場で（ストリーミング求解の間と、ポートに届く申告した解析が手元にないときは収まっても予約）、収まらなければ予約して（向きごとに 1 つ・2 つまで）`measuring` を返し、バックグラウンド処理の区切りでタイルのあとに進める（操作中は進めない）。キーが今のポートと違う予約は捨て、解析が手元にないと拒否された予約は待つ。結果は 8 件の LRU（保持した失敗は、再要求されたら求め直す）。その場で求めたあとは予約枠を数え直す。式の表（レートごと）も `extra` に数える。表示の情報の `specAverage` に、最後に要求した区間（向きごとに 1 つ）の状態（`idle`・`measuring { progress }`・`ready`・`failed`。値は載せない）を毎回載せる。
  - 手動での計測（`audio/long_tests.rs`。`#[ignore]`。2026-10-31、release・M4 Max・予算 2 GiB・負荷の高い中）：48 kHz ステレオ・16 ビット・60 分（WAV 659 MB・FLAC 592 MB）を見えている 10 秒（8 チャンク）の区間で開き、`work: false` で編集操作を適用する。開くのは WAV（遅延のソース）2.7 ms・FLAC（作業用のファイル）3.1 秒、gain・fade・ループ点の編集操作の往復は 0.8〜1.7 ms、操作を足したあとの波形のレベルの作り直しは区切り 21 回・計算 0.9 秒、ラウドネスは予約から `ready` まで区切り 116 回・計算 5.3 秒（WAV と FLAC で同じ値）、1 回の区切りは最大 47 ms。この手動での計測のときのフロントは操作が止まって 150 ms ごとに再要求したので、実際の待ちは 60 分で波形のレベルが約 4 秒・ラウドネスが約 20 秒だった（段 7 で応答のたびに要求するようにした。docs/design.md §3.1「音声エディタ」。再計測は段 7 の実測）。
  - 実測（F15。2026-11-01、release・M4 Max。条件は 2 つ：`kura-devtools bench edit --audio-minutes 60 --only 11` と `mem_smoke` の `audio-editor-60min` は予算 4 GiB（物理メモリからの既定。予約枠 1 GiB）・プレビューのプール 3・アプリのコーデックセット、A18 は予算 2 GiB・プレビューのプール 1（ダミーのファクトリのコア 2）・固定の段のコーデック。区間は 3 つとも上限の 48 チャンクの最悪の形）：開くのは 13.5 ms（遅延のソース）。1 操作の往復（bench。編集操作 → 表示の区間の値）の p50／p95 は、フェードインの終わり 1.5／1.8 ms・trim の終わり 0.23／0.30 ms・ループ点 0.22／0.29 ms・gain（全体に効く）5.4／5.7 ms（ロードの高い回は約 2 倍で、最悪は gain の p95 15.7 ms）。バックグラウンド処理のあとの最初の gain は 16〜21 ms（A18 の 1 スレッドの数。bench はこの編集操作を慣らしに含めていて記録していない。バックグラウンド処理が全体を流してソースの LRU から区間のチャンクを追い出すため。段 7）。バックグラウンド処理を続けて要求した計算は、波形のレベルが 0.6〜1.2 秒・ラウドネスまで 2.4〜5.2 秒（区切り 59〜118 回。1 回の区切りは 43〜57 ms で、40 ms を窓 1 つぶん越える）。保持量（extra）は編集操作のあと 48.1 MiB・最大 66.8 MiB。プロセスのピーク（`mem_smoke`。footprint − 基準）は 237〜317 MiB で、エディタの見積もり（キャッシュ 64.0 ＋ 確保のピーク 51.0 ＋ extra 66.7 ＝ 181.7 MiB）は生きている確保のピーク（174.8 MiB）を上回る。ピークとの差は解放した 256 KiB のチャンクを libmalloc が抱える分（確保器が OS へすぐ返すのは 1 MiB 以上。`MallocSpaceEfficient=1` では山 96.9 MiB）で、段 3 の保存と同じ原因。`audio-editor-60min` の判定は暫定で、N ＝ 保存の N ＋ 70 MiB（326 MiB）・見積もり × 1.25 ＋ 4 MiB ＋ 96 MiB（`CHUNK_SLACK`。保存と同じ。見積もりはキャッシュの最大（入力のソースの LRU の上限を含む）＋ 確保の見積もりのピークの最大 ＋ extra の最大）の両方以下で、extra ≤ 70 MiB にし（実測はどの回も通り、余裕は最小 9 MiB）、段 7 で締めた（次の項）。
  - 段 7 の実測（2026-11-06、release・M4 Max・ほかの担当が動いていてロードアベレージ 10〜17。条件は F15 と同じ。全部を修正したあとの値と画面の往復は docs/architecture.md §13 の「M13 の実測」）：バックグラウンド処理の読みをソースの LRU に入れない（§9.11 の読み通し）ので、バックグラウンド処理のあとの最初の gain の編集操作は区間を読み直さない（A18：ソースの読み 0 チャンク・往復 7.6 ms。前は 16〜21 ms）。生きている確保のピークは 174.8 → 143.8 MiB（gain の編集操作で、いっぱいの LRU のまま区間を読み直さない値）。区切りをチャンクごとに締め切るので、1 回の区切り（bench の 1 回の要求。表示の描画とレベルの組み立てを含む）の最大は 41.1〜45.6 ms（前は 43〜57 ms）。バックグラウンド処理の計算は波形のレベルが 0.69〜0.86 秒（17〜21 回）・ラウドネスまで 2.47〜3.00 秒（61〜73 回）で、前と同じ程度（F15 の 1 回目 0.62・2.39 秒。A18 の波形のレベルの作り直しは 26〜27 回・1.05〜1.09 秒で、ソースはどのチャンクも 1 回だけ読む）。1 操作の往復の p50／p95 は、フェードインの終わり 1.6／1.9〜2.1 ms・trim の終わり 0.25〜0.27／0.30〜0.38 ms・ループ点 0.24／0.27〜0.29 ms・gain 5.6〜5.8／6.0〜6.1 ms（2 回）。省メモリの設定（§12.10。ADR-183）の比べ（2026-11-06、ロード 4〜5）：`mem_smoke` の `audio-editor-60min` の通しは設定なし 187〜257 MiB（3 回。見積もり 181.8 × 1.25 ＋ 4 MiB ＝ 231 MiB を超える回がある）、ありで 96.9〜97.0 MiB（ピーク 143.8 MiB より下。読み通しのピークには触っていないページが入る）。60 分の gain の編集操作は 5.4 → 6.2〜6.4 ms（p50）、波形のレベルは 648 → 730 ms、ラウドネスまで 2.42〜2.49 → 2.68〜2.74 秒、1 回の区切りの最大は 41.1 → 41.3〜41.6 ms。判定は N ＝ 保存の N ＋ 70 MiB（262 MiB）・見積もり × 1.25 ＋ 4 MiB に戻した。
- 実測（M4 Max・release。`tests/bench_session.rs`）：ストローク 1 本（500 点）の追記の編集操作は p95 8.0〜12.5 µs（ブラシ 999〜5 万本の文書）、引数の変更の編集操作は p50 1.9 µs、undo・redo は約 1 ns、開くのは 3.1 ms（999 本）〜166 ms（5 万本）。5 万本の文書の `to_graph` は 24 ms、正規の JSON は 140 ms（保存・下書きの経路。to_graph を通さずに直接書けば縮められる）。

**音声エディタの受け入れ**（M13 段 4。`crates/kura-core/src/edit/editor/audio/` の `*_tests.rs` と各モジュールの `tests`。src-tauri は `protocol.rs` の `edit_audio_routes_are_served_from_the_open_editor`（200・no-store・immutable・404・416・503・4 つのヘッダ・ほかの WebView は 403・閉じたら 404）、`commands/edit.rs` の `steps_are_read_from_the_front_json`（`handle`）・`results_serialize_for_the_front`（音声の表示・`originalFormat`）・`formats_serialize_for_the_front`、kura-core の `serve.rs` の `cache_control_by_route`・`parses_edit_audio_routes`）：

| ID | 内容 | テスト |
|---|---|---|
| A1 | WAV・AIFF・アンカーは遅延のソースで開く（入力は内容を持たない）。アンカーは見出しの記録が DB と同じときだけ遅延で、違えば丸ごと読み直す。どちらでも元の読み取りのデコーダは記録のもの。FLAC は境以下なら丸ごと読み、超えれば作業用のファイル。アンカーが遅延で使えない長い音声は `TooLarge`（作業用のファイル・予約枠・エディタを残さない）。`SourceInfo.audio` が正しい。開くと試聴のストアが空になる。画像・音声のほかは拒否する | `session_tests` の `wav_opens_lazily_and_flac_whole`・`anchored_audio_opens_lazily_with_the_recorded_decoder`・`long_whole_reads_open_from_a_work_file`・`anchored_long_audio_that_cannot_be_used_lazily_is_too_large`・`other_kinds_are_refused`、`source.rs` の `limits_follow_the_budget`・`opens_as_source_follows_the_first_stage` |
| A2 | 閉じると予約枠・対話・保持量が 0（NFR-17）。公開した表示・入力も外れる | `closing_releases_everything` |
| A3 | 短い音声は表示の範囲が全体（表示の値は由来 `Exact`）。長い音声は要求した区間だけをチャンクに揃えて、48 チャンクまで | `short_audio_is_whole_and_long_audio_is_spans`、`mod.rs` の `view_area_is_whole_for_short_and_spans_for_long_audio`・`chunk_runs_merge_neighbours_without_folding` |
| A4 | 編集操作の `changed`（§12.6 の refine：推論の範囲から、前の表示とチャンクの実体を共有するものを外し、長さの変わったチャンクは新しい長さで切って報告する。長さそのものは `frames` で分かる）：fade の長さは区間、既存の set_loop の引数だけの編集操作は空で `metaChanged`。trim の終わり（始まりは同じ。足す編集操作・引数の編集操作）は長さの変わったチャンクだけで、チャンクの境で縮めれば空、境でなければ最後のチャンク（新しい長さまで）。足す編集操作はその前の状態によっては実体を共有せず、残った全区間の `Spans`（多めの報告。set_loop を足す編集操作、編集操作を適用していない遅延の入力の上・gain の直後に trim を足す編集操作） | `changed_spans_follow_the_edit` |
| A5 | 予算：長い音声の 1 操作は区間の範囲だけを描き、保持量（`extra`）は公開した区間の表示の値だけ。入力は遅延のまま | `long_audio_steps_hold_only_the_spans` |
| A6 | `samplesId` は同じサンプルで同じ（取り消しで戻る）。量子化を変えると変わる | `samples_id_follows_the_samples` |
| A7 | `/edit/{s}/{rev}/pcm`：公開した rev の有効な区間は `render` の同じ区間とサンプルが同じ（kura チャンクのデコーダは `kura-edit/1:{samplesId}`）。直前の rev は取れ、その前の rev・表示の値に覆われない区間は 404、範囲の外は 416。同じ rev のまま区間を替えて描き直しても、直前の表示が覆う区間は取れる。元の PCM（`/edit/{s}/input/pcm`）は元の値・元のデコーダ | `serve_tests` の `edit_pcm_matches_the_render`・`edit_pcm_outside_the_drawn_spans_is_not_found`・`edit_pcm_of_the_same_rev_reads_the_previous_spans_too` |
| A8 | 波形のレベル：短い音声は編集操作の中で直し、公開したレベルは出力を `compute` したものと同じ。長い音声はバックグラウンド処理で分割に進めても同じで、修正している間は前のレベルを配る | `peaks_tests` の `peaks_follow_each_step`・`long_peaks_are_rebuilt_in_the_background`・`background_peaks_stop_mid_window_and_resume`（段 7：区切りに渡したチャンクの数だけ流し、窓の途中で止まって続きから流しても `compute` と同じ）、`peaks.rs` の `windows_near_the_visible_span_come_first`・`canceled_assembly_keeps_the_run`・`dirty_accumulates`、`slice.rs` の `fit_ends_within_one_chunk_after_the_deadline`・`pace_is_a_moving_average_per_chunk`・`limits_stop_at_the_deadline_or_the_count` |
| A9 | 土台：編集操作を適用していない元はライブラリの解析のレベルを開いた瞬間に出し、全体に効く編集操作で作り直す。長い音声のライブラリのレベルは粗いレベルだけなので仮の世代（`pending`）で出し、バックグラウンド処理で全体を作って新しい世代で出す。下書きから開くと土台は編集操作の前の波形の仮のレベル。同じ世代のタイルは二度と変わらない | `library_peaks_are_the_base`・`long_draft_shows_the_library_peaks_until_rebuilt`・`draft_base_is_provisional_and_generations_never_change` |
| A10 | `/edit/{s}/{peaks.rev}/peaks/{bin}/{tile}` の並びが共有のベクタ（`crates/kura-core/tests/vectors/edit/peaks_tile.json`）と同じ。古い世代・ないレベル・範囲の外は 404 | `peaks_tiles_are_served_by_rev`、`peaks.rs` の `tiles_match_the_shared_vector`・`tiles_split_the_level_by_1024_bins` |
| A11 | `sourceMap`・`nodes[].marks`：trim → resample → fade → set_loop の文書で、元への写像と各ノードのフラグが出力のフレームと合う。fade → trim・resample のフェードの見かけの始まり・終わりが、描いたサンプルのゲインと合う（継ぎ目・写像できないときは null） | `handles_tests` の `source_map_and_marks_follow_the_chain`・`fade_marks_extend_to_the_apparent_start_and_end`、`timeline.rs` の `trim_then_resample_maps_to_the_source`・`segments_can_split_into_several_pieces`・`forward_line_extends_the_mapping_of_the_visible_part`・`forward_line_refuses_seams_and_unknown_maps`、`handles.rs` の `fade_marks_without_downstream`・`fade_marks_refuse_seams_and_unknown_maps` |
| A12 | `Step::Handle`：ノードがなければ末尾に足し、あれば `SetParams`。下流に resample があっても、写像した引数でその位置に効く。preview → commitPreview で 1 操作、外したノードは確定で有効に戻る（1 操作）。merge の編集操作は有効なノードでも外したノードでも ⌘Z 1 回で戻る。写像できない・操作の違う編集操作は拒否し、状態を変えない。切り詰めのツールの流れ（後ろに `end: null` の trim があっても前の trim を広げられる）、下げるレートでの端、下流の trim の終わりまでのフェードインとフェードを消す編集操作 | `handles_map_back_through_the_chain`・`handle_drags_are_one_step_and_refusals_keep_the_state`・`the_trim_tool_flow`・`the_trim_tool_widens_an_earlier_trim`・`handle_ends_survive_downsampling`・`merged_handle_steps_undo_at_once`・`fade_in_can_reach_the_end_of_a_downstream_trim`・`fades_can_be_cleared_through_a_downstream_trim` |
| A13 | `edit_snap`：公開した表示の値（短い音声の `Exact`・長い音声の区間の継ぎはぎ）から読んでも、表示の外を描いて読んでも、全体の描画のゼロ交差と同じ。半径の内だけを返し、半径は 4,096 で切る。表示を止めない（`Latest` の世代を払い出さずにロックを待ち、描いている途中の編集操作の表示は公開される） | `query_tests` の `snap_finds_the_nearest_zero_crossing`・`snap_and_measure_do_not_supersede_a_render`、`snap.rs` の `nearest_crossings`・`crossings_stay_within_the_radius` |
| A14 | `edit_measure`：短い音声はその場で計測して `ready`（`audio.loudness` を全体の描画に適用したものと同じ）。出力の指紋ごとに保持し、表示の情報にも載る。「短い」は全体を描く見積もり（上流を含む）で決める。描いている途中の表示を止めない（`Latest` の世代を払い出さない） | `measure_matches_the_analysis_of_the_render`・`measure_judges_the_whole_render_not_the_output`・`query_tests` の `snap_and_measure_do_not_supersede_a_render`、`measure.rs` の `results_are_kept_by_samples_id` |
| A15 | 直接読めない形式（FLAC）の長い音声を作業用のファイルで開き、閉じると消える。予算が空いていなければ `Busy`、中止（作業用のファイルの API・ライブラリを閉じる・開く途中の中止の API `cancel_open`）で止まり書きかけ・予約枠・確保を残さない。`cancel_open` は開き終えたエディタ・別のアイテムには効かない。形は予算の中で読む。ストリーミングを拒否する段は次の段へ回し、全段が拒否すれば何も残さない。ツールがなければ `ToolMissing`、作る前の空き・書き込みのエラーはストアのエラー。試聴の `/pcm` とエディタが同じファイルを使い回し、ほかのアイテムを開くと試聴のファイルを先に手放す。`/pcm` の空き不足は丸ごと読みに落とし、落とせなければ 507 | `work_tests` の `long_flac_opens_from_a_work_file_and_closing_removes_it`・`work_file_is_refused_when_the_budget_is_busy`・`work_file_creation_stops_on_cancel`・`cancel_open_leaves_opened_editors_and_other_items_alone`・`opening_reads_the_shape_only_inside_the_budget`・`wav_variant_opening_reads_the_shape_only_inside_the_budget`・`wav_variant_opening_stops_on_cancel`・`a_stage_refusing_the_stream_falls_through_to_the_next_stage`・`every_stage_refusing_the_stream_fails_without_leftovers`・`a_missing_tool_is_reported_as_tool_missing`・`work_file_errors_keep_their_kind`・`pcm_reads_long_flac_from_the_work_file_shared_with_the_editor`・`opening_another_item_releases_the_auditioned_work_file_first`・`pcm_reads_the_shape_only_inside_the_budget`・`pcm_wav_variant_reads_the_shape_only_inside_the_budget`・`pcm_wav_variant_stops_when_the_library_closes`・`pcm_without_disk_space_is_507_when_it_cannot_read_whole`・`pcm_without_disk_space_falls_back_to_the_whole_read`、`source.rs` の `write_errors_are_kept_apart_from_read_errors` |
| A16 | 長い音声の計測がバックグラウンド処理で進み、結果が全体の解析とビット単位で同じ（結果の LRU に入る）。操作中は進めない。確定の表示でサンプルが替わったら捨て、仮の表示では残す（`cancelPreview` で戻れば続きから）。窓の途中の中止はその窓を流し直す | `measure_tests` の `long_measure_runs_in_the_background_and_equals_the_whole_analysis`・`long_measure_waits_while_interacting_and_drops_stale_runs`・`long_measure_survives_a_canceled_preview`・`long_measure_redoes_a_window_canceled_midway`・`long_measure_stops_mid_window_and_resumes_bit_exact`（段 7：窓の途中で止まり、渡した数だけ進み、計測し終えた値が全体の解析とビット単位で同じ）・`background_work_keeps_the_visible_chunks_in_the_source_lru`（段 7：バックグラウンド処理のあとの編集操作が区間をソースから読み直さない） |
| A17 | `edit_formats`：ffmpeg のない組で mp3 は `available: false`・`missingTool: "ffmpeg"`・`fallback: "ogg"`（保存は `FormatUnavailable`）。ダミーの ffmpeg の組へ入れ替えると開いたままでも mp3 が書けて代わりは null。ライターはあるが形（96 kHz・3 チャンネル以上など）が合わなければ `missingTool: null`。9 チャンネルの代わりは wav、画像の代わりは png。`current` は保存が解く形式（`Keep` は元の形式。元と違う形式で保存したあとも） | `query_tests` の `formats_follow_the_current_codecs`・`keep_resolves_to_the_original_format_after_saving_as_another`、`formats.rs` の `mp3_without_ffmpeg_is_unavailable_and_falls_back_to_ogg`・`current_is_the_format_the_save_resolves`・`missing_tool_tells_a_missing_writer_from_a_shape_it_cannot_write`・`fallback_follows_the_save_check` |
| A19 | 長い音声で状態の表を解き直す編集操作は、ロックの中で解かずに前の rev の表示（値は前の計画の描画と同じ・要求した区間・`solving`・`work`）を返し、先読みの区間も前の計画で描く。区切り（チャンクの数）で進めて解き終えると新しい rev の表示（全体の描画と同じ。`changed` あり） | `solve_tests` の `heavy_steps_draw_the_held_plan_until_solved` |
| A20 | 処理は要る結果のキーの列で見分ける：下流の gain の編集操作では進捗が残り、EQ の引数を変えると最初から。操作中でも `work: true` なら進む | `solve_tests` の `the_job_follows_the_needed_tables` |
| A21 | 解いている間は、ゼロ交差（表示の rev の計画で読む）・計測（予約だけ）・バックグラウンド処理がロックの中で表を解かない。取り消しで前の計画に戻ると、表がキャッシュに残っていれば今の計画ですぐ描く | `solve_tests` の `queries_do_not_solve_while_solving` |
| A22 | 境は推定で決める：短い音声の 1 段は編集操作の中で解き、48 段（推定が 25 ms 超）はバックグラウンド処理になり、計測はその場で計測しない | `solve_tests` の `the_boundary_decides_by_the_estimate` |
| A23 | 表示が古い間、写像の列が表示した計画と違うハンドルの編集操作（EQ の上流の trim のツールで対象を外した直後）は拒否し、解き終えれば通る。写像が同じ編集操作は通る | `solve_tests` の `handles_wait_while_the_time_map_differs` |
| A24 | 正規化の手前の編集操作も同じ経路に乗る | `solve_tests` の `normalize_rides_the_same_path` |
| A25 | 閉じると処理・保持した表・予約枠がすべて戻る | `solve_tests` の `closing_drops_the_job_and_the_held_tables` |
| A26 | ソースが途中から読めないなどエラーが続く処理は、捨ててロックの中で解く経路で描き、表示の失敗として通知する（「変更を反映しています」のままにしない） | `solve_tests` の `persistent_errors_fall_back_and_report` |
| A27 | 処理が解いた上流の結果がキャッシュから消えても（待機の `clear`）、解き終えた区切りでロックの中で解き直さない | `solve_tests` の `solved_tables_survive_a_cleared_cache` |
| A28 | スペクトル（M17 段 4）：表示の要求の `spec` で、文書の出力の要求した区間のチャンクのタイルを作って公開し、配信が返す（編集操作・表示の要求では 2 チャンクまで、残りは `pending` でバックグラウンド処理が作る）。値は全体の描画に `kura-spec/1` を適用したものと同じ。作っていないチャンク・ほかのチャンネルは 404 | `spec_tests` の `output_tiles_match_the_whole_render` |
| A29 | 操作中は、前の要求からキーが変わったポート（編集操作ごとに変わる後）を作らない。キーが変わらなければ作る。選べないチャンネル（モノラルの M）は応答に出さない | `spec_tests` の `interacting_does_not_build_changed_ports` |
| A30 | 部分の作り直し：出力の後ろだけを変える編集操作では、変わった区間 ±(4N − hop) に掛からないチャンクのタイルを前のキーからコピーし（操作中でも出す。値は新しい文書を全体で描いたものと同じ）、掛かるチャンクはコピーせずに作り直す。全体を変える編集操作ではコピーしない | `spec_tests` の `unchanged_chunks_are_copied_to_the_new_key` |
| A31 | 区間の平均：求めるチャンクが少なければその場で返し、値は全体の描画から求めたもの（チャンク・まとまり・全体の 3 段の順に足したもの）と同じ。すっぽり入るチャンクは要約（とタイル）を保持し、選び直すと端だけ。空の区間はフレーム 0。選べないチャンネルは拒否する | `spec_tests` の `averages_match_the_whole_render`、`spec_average.rs` の `tests` |
| A32 | 長い区間の平均は予約して `measuring`、バックグラウンド処理の区切りで進めて表示の `specAverage` が `ready` になり、再要求すると値が返る（全体の描画から求めたものと同じ）。要約があれば端だけなのでその場で。出力が変わると予約を捨てる（`idle`） | `spec_tests` の `long_averages_run_in_the_background` |
| A33 | ノードの入力・出力（前と後）のタイル：区間は出力のフレームで要求し、下流の時間の写像（trim）でポートのフレームに写像する（応答に写像の区分）。値はそのノードまでの文書を全体で描いたものと同じ。操作中は前（入力）だけを作る。連鎖にないノードは応答に出さない | `spec_tests` の `node_ports_follow_the_time_map` |
| A35 | 短い音声（全体を描く）は公開した表示の値から読んで作り、値は全体の描画にかけたものと同じ | `spec_tests` の `short_audio_reads_the_shown_value` |
| A36 | 1 つのポートの 1 回の要求はストアに収まる数（`max_chunks`）まで要求の順で切り、作ったタイルが追い出されない。`pending` はストアと照合する | `spec_tests` の `requests_are_capped_to_the_store` |
| A37 | 下流に resample があるノードのポートは、出力のフレームをレートの比でポートのフレームに写像する（値はそのノードまでの文書の全体の描画と同じ） | `spec_tests` の `node_ports_follow_a_resample` |
| A34 | ノードの入力の区間の平均：出力の区間をポートに写像して求め、値はそのノードまでの文書の全体の描画から求めたものと同じ | `spec_tests` の `node_port_averages_follow_the_time_map` |
| A18 | 60 分（48 kHz ステレオ・16 ビットの WAV を一時のディレクトリに書く）を 10 分の位置から 48 チャンクの区間で開き、gain・fade・trim の終わり・ループ点を足す編集操作と引数の編集操作の 8 操作：どの編集操作も全体に落ちず（`fallbacks`・全体を描いたノードが 0）、描いたチャンクはノード × 48 まで・公開した表示は区間の中だけ。ソースの読みは開いて 8 操作で 48 チャンクまで（レベルがそろったあとの fade は `PEAKS_SYNC_FRAMES` まで、gain は 0：バックグラウンド処理の読みはソースの LRU に入れないので区間が残る。段 7）。保持量（`extra`）はバックグラウンド処理で波形のレベルを組み直す間も 70 MiB 以下。閉じると予約枠・確保・保持量・作業用のファイルが 0 | `long_tests.rs` の `a18_sixty_minutes_one_step_draws_only_the_spans`（`#[ignore]`。測るための API `Editor::audio_counts`） |
| A40 | 圧縮量のレベル（M18 段 5）：コンプのノードのレベルを、メーターのビン 256 のタイル（作り始め位置とその次）→ 見えている区間のレベル → 曲の全体のいちばん粗いレベルの順に作り（編集操作・表示の要求では 1 チャンクまで、残りはバックグラウンド処理の区切りで）、配るタイルは全体を流した系列・入力・出力をビンごとに素朴に縮めたものと同じ。全体の最も低い値・最も高い値（尺）も同じ。作っていないレベル・欠けたタイル・未知のキーは 404 | `dynamics_tests` の `dynamics_tiles_match_the_whole_stream` |
| A41 | 拡大した区間は細かいレベルで作る（見えている区間 2 チャンクを 1,000 画素で：ビン 256）。系列を出さないノード・ないノードは状態を出さない | `dynamics_tests` の `zoomed_views_use_fine_bins` |
| A42 | 操作中は、前の要求からキーが変わったノードを作らない（画面は前のキーの画像のまま）。指を離して確定すれば新しいキーで作る | `dynamics_tests` の `interacting_keeps_the_old_key` |
| A43 | 選ぶノードを替えて戻っても、曲の全体を流し直さず尺も同じ（チャンクの要約をキーごとに持つ）。いちばん粗いレベルがストアから追い出されても全体の値は作り直さない。見えている区間のタイルが追い出されたら作り直して同じものを配り、操作中でもキーが前の要求と同じなら作る | `dynamics_tests` の `switching_nodes_keeps_the_whole_extent` |

保存に貸す入力の受け入れ S24 は §14.1、エンジンの API の E45〜E47 は §17。

### 12.13 配信（M11・M12）

- M11 で入れたもの（ライブラリのファイル。どれも内容のハッシュから決まる。architecture.md §4）：波形のレベル `/peaks/{hash}`（解析のジョブが置いた `kura-peaks`。immutable）、試聴の PCM `/pcm/{hash}/{start}-{end}`（元の内容をエンジンのコーデックセットで読み、フレームの半開区間を WAV にする。kura チャンクに同じ読み取りのループ点・長さ・デコーダの識別子。キャッシュしない）、アニメのストリップ `/anim/{hash}/1`（`item_anim_get` が作った PNG。末尾はストリップの並べ方のバージョン。immutable で、格子のストリップは `?r=`）。
- M12（段 4）：`kura://localhost/edit/{session}/{rev}/…` の画像のタイル（下の「URL の形」）。音声の PCM（出力・元）と波形のレベルのタイルは M13 段 4（下の「音声のルート」）。`{rev}` は内容から決まる番号ではない（同じ内容に別の番号が付くこともある）が、セッションの中で番号を使い回さないので、同じ（セッション, rev）の内容は変わらない（応答を保持してよい）。undo・redo は戻った先の編集操作の番号を返すので、前に取ったタイルがそのまま使える。
- 編集操作のあとは、変わったタイル（`render_view` の `changed`。§12.6・§12.8）だけを取り直す。
- **URL の形**（M12 の段 4。kura-core の `edit::editor::tile`、docs/architecture.md §4）：画像のタイルは `/edit/{session}/{rev}/{レベル}/{frame}/{tx}/{ty}`（M13 段 4 で `pcm`・`input/pcm`・`peaks` を足した。下の「音声のルート」）。レベルとタイルの位置だけを URL に入れ、表示する範囲（ビューポート）とレベルの求めは IPC（`edit_step`・`edit_view`）で渡す（レベルは Rust が決めて結果の `view.level` で返す）。タイルは 1 辺 256（`VIEW_TILE`）、フレームの画像の座標（右端・下端は小さい）。フロントは変わったタイルを、いつも結果の今の rev・レベルで取る（変わっていないタイルは手元に持っているものを使う）。
  - `session` は再起動をまたいで重ならない値（時刻・プロセス番号・通し番号のダイジェストの 16 桁 ＋ 通し番号。小文字の 16 進）。(session, rev, レベル, フレーム, タイル) の内容は変わらないので `Cache-Control: public, max-age=31536000, immutable`。
  - 応答するのは、rev とレベルが、エディタが表示した今か直前の表示（`published`）と同じで、そのタイルが有効なときだけ（ほかは 404。閉じたセッション・未知のセッションも 404、エンジンがなければ 503）。配信は表示をコピーして読み、描いている途中のロックを待たない。
  - 内容はどの画素の形式でも RGBA8（ストレート。16 ビットは四捨五入、パレットは色に。`editor::tests` の `tiles_convert_every_pixel_format`（パレット・16 ビット・グレーとアルファ、右端・下端のタイル、RGBA8 と PNG）・`tiles_follow_the_viewed_frame`（フレームの列：見ているフレームだけを描く））。拡張子なし（か `.rgba`）は行を詰めた非圧縮（`w × h × 4`。`application/octet-stream`）、`.png` は PNG（速い圧縮。`image/png`。エディタのプレビューのプールで書く）。どちらにするかは段 5 で WebKit で測って決める。
  - ハンドラー（main の WebView だけ・Origin・GET/HEAD と 4 つのヘッダ）は他の経路と同じ（`serve::access`）。
- **音声のルート**（M13 段 4。kura-core の `edit::editor::audio::serve`・`audio::peaks`、src-tauri の `protocol.rs`。docs/architecture.md §4）：
  - `/edit/{session}/{rev}/pcm/{a}-{b}`：エディタが公開した今か直前の表示のうち、rev が同じで区間 [a, b) を有効なチャンクで覆うもの（今 → 直前の順。同じ rev のまま区間を替えて描き直しても、直前の表示が覆う区間は配る）の出力の PCM。M11 の WAV（`asset::pcm::write_wav`。並びとサンプルの形式の決め方は `/pcm` と同じ）で、kura チャンクは `{ start: a, total: 今の出力の長さ, loop: 出力のループ（始まり < 終わり ≤ 長さのものだけ）, decoder: "kura-edit/1:" + samplesId }`。`Cache-Control: no-store`。フロントは結果の `valid` に入った区間だけを取り、デコーダの欄で今の `samplesId` のサンプルか確認する。
  - `/edit/{session}/input/pcm/{a}-{b}`：元（文書の入力）の PCM（聞き比べの「元」）。遅延の値ならソースの LRU を通って読む。kura チャンクは `{ start: a, total: 元の長さ, loop: 元のループ, decoder: 元の読み取りのデコーダ }`。no-store。
  - `/edit/{session}/{世代}/peaks/{bin}/{tile}`：公開した今か直前の波形のレベル（世代は表示の情報の `peaks.rev`。文書の rev ではない）の、レベル `bin`（`PEAK_BINS` のどれか。1 ビンのフレーム数）のタイル `tile`（1,024 ビンずつ）。`application/octet-stream`。(セッション, 世代, レベル, タイル) の内容は変わらないので immutable。
  - 拒否する条件：PCM は、エディタがない・セッションが違う・音声でない・rev が公開した今か直前でない・区間が有効なチャンクに覆われないと 404、`start < end ≤ 長さ` でない・浮動小数で 64 MiB を超えると 416、エンジンがない・予算（コピーに必要な量と書き込みに必要な量を対話で待たずに確保する。`/pcm` と同じ）が空いていないと 503（`asset::pcm::PcmError`）。作業用のファイルを作らないので 507 にはならない。波形のレベルは、その世代のレベルが公開されていない・`bin` のレベルがない・`tile` が範囲の外は 404、エンジンがなければ 503（`TileError`）。綴りは `parse_edit` が読む：セッションの次が `input` なら `pcm` と区間、そうでなければ rev（10 進）を読み、次が `pcm`・`peaks`・レベル（10 進なので綴りは重ならない）で分ける。区間は `/pcm` と同じく `start < end` の 10 進（等しい・逆・あふれ・片側だけは 404）。
  - どれも `published` のロックを短く持ってコピーするだけで、描いている途中のロックを待たない（`Editor::published_audio_covering`・`published_peaks`・`published_input`）。
  - 波形のレベルのタイルの並び（リトルエンディアン。TS と共有のベクタ `crates/kura-core/tests/vectors/edit/peaks_tile.json` が正。TS のリーダーは `src/features/editor/audio/peakTiles.ts`）。60 分の 48 kHz の最も細かいレベル（256）は 660 枚（1 枚約 8 KiB）、引いて見ているときは最も粗いレベルの 3 枚ほどを取る：

```text
0   [4] "kpt1"            magic と並びのバージョン
4   u16 チャンネル数 C
6   u16 0（予約）
8   u32 bin（1 ビンのフレーム数）
12  u32 tile（タイルの番号。ビン tile × 1024 から）
16  u32 count（このタイルのビンの数。1〜1024。最後のタイルだけ短い）
20  u32 0（予約）
24  u64 frames（その段の音声のフレーム数）
32  count × C × [min i16, max i16]   ビンの順 → チャンネルの順（kura-peaks のレベルのデータと同じ並び）
```

- CORS はアプリの origin だけ、受け付けるのは main の WebView だけにする。このハンドラー（ラベル・Origin・メソッドの判定と、ACAO・`CSP: sandbox`・`nosniff`）と CSP の `connect-src`・`font-src` は M11 で入れた（判定は kura-core の純粋な関数 `serve::access`。architecture.md §4.1・ADR-155）。`/edit/…` も同じハンドラーを通る。
- ライブラリのファイル（元の内容）の試聴の PCM は M11 の `/pcm/{hash}/{start}-{end}`、編集中のもの（文書を適用した値）は `/edit/{session}/{rev}/…` で配る（architecture.md §4）。

## 13. エラー・中止・上限・安全

```rust
pub enum EngineError {
    Invalid(Issues),                 // 検証（ノード・引数・理由。未知の操作・新しすぎるバージョンもここ）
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
- 描くときのエラーには、どのノードで起きたかを付ける：`Invalid` は指摘の `node` に、`Unsupported`・`Limit`・`Decode`・`Encode` は `EngineError::AtNode { node, source }` で包む（`code()` は内容の種類、`root()` で内容、`node()` でノード）。中止と内部エラーは包まない。上限を超える大きさの指摘は、どの操作でも `IssueCode::TooLarge`（原因の引数を `param` に）。配列の引数（描画の動作など）のエラーは、推論でも実行でも、文言の先頭に何番目か（「動作 i：」）を付ける。
- 中止：`par_blocks` がブロックの合間で `canceled()` を見るので、ほとんどの操作は自動で中止に対応する。操作は最初に `cx.check()` を呼ぶ（何もしない近道でも）。適合テストは、操作の中の 1〜4 回目の確認で中止できることを確認する（E24）。段 10 から、キャッシュの経路・範囲の描画・継ぎはぎ・継ぎ目の縮小の途中の中止も `Canceled` で、中止したノードの値はキャッシュに残らない（描き終えた前段の完全な値は残ってよい）。予約（§12.9）で新しい要求に取って代わられた描画も `Canceled`。
- メモリの予算（§12.10。段 10）：足りないときは `Limit`（`code()` は `TooLarge`）。全体を超える見込みの計画は、描く前に「メモリの予算を超える見込みです（見積もり … バイト。予算は … バイト）」で拒否する。エディタでキャッシュを追い出しても足りなければ「メモリの予算が足りません（見積もり … バイト。キャッシュを追い出しても、固定した値と入力で … バイトを使っています。予算は … バイト）」。どちらも操作は 1 つも動かない（E25）。一括が予算を待っている間の中止は `Canceled`（2 ms ごとに見る）で、使用量と待ちの列は変えない。
- 描くときの入力の値は、計画を作ったときの形と上限に照合してから使う（ヘッダの形と実際のデコードの結果が食い違う場合に、上限を超えた値を描かない）。
- 進捗：ジョブ（kura-core）が `Monitor` を実装し、既存の `JobContext::progress` につなぐ。
- 上限の既定：1 辺 32,768px、画素数 2²⁸、ノード数・点の数・音声の長さも上限を持つ。設定で変えられる。
- **安全**（ダウンロードしたファイルも読むので）：
  - ヘッダから大きさを読み、`u64` の `checked_mul` で見積もり、上限（`Limits`）で判断してから `try_reserve_exact` で確保する。メモリの予算（§12.10）は、デコーダの中ではなく読む前に、呼び出し側が形とデコーダの作業領域の倍率（§9.9）を含む見積もりで確保する（デコーダには `Limits` だけを渡す。macOS では大きな確保も失敗しないので、確保の失敗では予算を守れない）。
  - zlib の展開は期待する大きさ（aseprite の cel なら幅 × 高さ × 画素の大きさちょうど）の上限付きの領域にだけ行う。超えたり余ったりしたら壊れたファイルとして扱う。第三者のデコーダの上限（png の `Limits` など）も `Limits` から設定する。
  - 第三者のデコーダの境界では `catch_unwind` してエラーに変える（自分のコードでは panic を禁じたまま）。
  - SVG の外部の参照（file・http）は拒否する（NFR-10）。DTD の実体の展開（入れ子を含む）と `<use>` の展開は、usvg に渡す前に見積もって上限で拒否する。SVG のファイルは 16 MiB まで。文字のレイアウトの計算コスト（チャンクの文字数の 2 乗・span ごとの形にし直し・フォントを選ぶ計算コスト・textPath の区間と拡大と弧長の精度）も usvg に渡す前に見積もり、1 件 100 ms ほどで拒否する（§9.5。M11 の検証 S1・検証のあとの確認 R1）。
  - SVG は、アプリでは別のプロセス（アプリ自身を `--kura-svg-worker` 付きで起動した子）で読み、形 2 秒・値 10 秒で子を止める（M11 の決定 23。§9.5）。子を起動・停止する API は kura-core の `tools::run_binary_kill`（環境変数を消す・新しいプロセスグループ・監視の中止と時間切れでグループごと SIGKILL・標準出力の上限。起動は `tools::spawn` のロックの中）。エンジンはプロセスを知らない（差し替えの API `CodecSet::replace_decoder` だけを持つ）。
  - 段 4 の各デコーダの上限：PNG のフレームの数は fcTL を数える段階で、eXIf はテキスト・ICC と合わせて `max_meta_bytes` で、GIF は 1 フレームの作業領域（`max_pixels`）とフレームの数を LZW を展開しない走査で、WebP の ICC と EXIF の合計は `max_meta_bytes` で、aseprite はファイル全体を `max_value_bytes` で、セル・タイルセットの展開をそれぞれの大きさちょうどで、1 フレームを描く作業領域を `max_value_bytes` の予算で、持っておく展開したセル・タイルセットを値の大きさ（と `max_value_bytes`）まで（段 10。§9.9）で、グループの入れ子を 64 段で、PSD は層とマスクの情報・RLE の行の長さ・圧縮なしの画素をファイルの残りの長さと照合して抑える。
  - 大きな画像：16384² の RGBA（値 1 GiB）を PNG に書いて読み直すテスト（`tests/large.rs`、release で 3.8 秒）のピークのメモリは 3.3 GB（元の値と読んだ値の 2 GiB を含む）。M16 段 7 で PNG の書き出しを自作（`png-kura-enc/1`）にし、行のバンドずつストリーミングで書くようにしたので、値と同じ大きさのコピーを作らなくなった（同じテストで 2.2 秒・ピーク 2.2 GB）。
  - 段 6 の音声のデコーダの上限：symphonia・nanomp3 に渡すファイルは `max_value_bytes` まで読み込む。長さはデコードせずに数え（パケットの長さの和・MP3 のフレームの走査）、形を上限（`max_audio_frames`・`max_value_bytes`・`max_channels`・`max_sample_rate`）で確認してから確保する。デコードの途中でも形の上限を超えたら止める。Vorbis は codebook の表の大きさを渡す前に見積もって拒否する。AIFF の COMM は 279 バイトまで、MARK・INST・テキストは WAV と同じ予算（マーカーの上限・`max_meta_bytes`）。symphonia の panic は `codec::contain` が受け止める。
  - 段 9 の外部のツールと OS の機能（詳しくは §9.8）：ffmpeg は入力をファイルのパスで渡し、分離器・デコーダ・プロトコルをホワイトリストで固定し、環境変数を消して新しいプロセスグループで動かし、監視が中止・無出力・時間切れ・出力の上限でグループごと止める。出力（WAV）は上限で確認してから確保する。ImageIO の展開は専用のスレッドで行い、時間切れで見捨てる（壊れた HEIC で戻らないことがある）。Swift の側は大きさをすべて確認し、Rust が確保した領域にだけ書く。
  - パーサー（PNG・JPEG・GIF・WebP・aseprite・PSD・SVG・WAV・AIFF・FLAC・MP3・Ogg・m4a・AAC・アンカー・文書の読み込み・文書の部品）はファズにかける。
    - `fuzz/`（workspace の外。`cargo +nightly fuzz run <対象>`。対象は `kura_test_support::testing::fuzz_decode`・`fuzz_encode`・`fuzz_peaks`・`fuzz_document`・`fuzz_doc_parts`・`fuzz_model`・`fuzz_svg_text`・`fuzz_audio_source`・`fuzz_recipe`・`fuzz_inflate`（M16 段 6。zlib・deflate の展開を 3 つの受け付けで）・`fuzz_deflate`（M16 段 7。3 つの段で圧縮して元に戻ること・入力を渡す切れ目で変わらないこと）・`fuzz_png_write`（M16 段 7。入力から作った画像・APNG を書いて読み直すと同じ値）・`fuzz_lzw`（M16 段 8。GIF の LZW の展開と往復）・`eq_args`（M17 段 9。イコライザの引数）・`dyn_args`（M18 段 6。ダイナミクスの引数）・`icc`（M19 段 6。ICC プロファイルの解析）・`m19_args`（M19 段 8。画像の調整・効果・任意角度回転・自動補正の引数）を呼ぶだけ）は、カバレッジを見ながら長く回す。nightly と cargo-fuzz が要る。
    - `tests/fuzz_smoke.rs` は同じ API を stable で回す変異のファズ。シード（各形式の小さなファイル・フィクスチャ・文書）をバイトの書き換え・挿入・削除・つなぎ合わせで崩す。ふだんの `cargo test` で対象ごとに 150 回（`quick`）、`KURA_FUZZ_SECS=<秒> cargo test --release -p kura-engine-tests --test suite fuzz_smoke::long -- --ignored` で長く回す（`KURA_FUZZ_ONLY=svg,wav` で対象を選べる）。見つけた入力は `target/fuzz-smoke/` に残し、`replay` で流し直す。
    - 文書のファズは、上限を絞ったエンジンで読み込み、小さな入力（画像・パレットの画像・フレームの列・音声、格子・ピボット・スライス付きのシート、ループ点・マーカー付きの音声）で計画を作って描くところまで流す（段 5 から。新しい操作の実行の経路とメタデータの写像方法にも届く）。追記だけの引数（`actions` の列）を持つノードは、途中で切って差分の適用（`Op::apply_appended`）が全体を再適用したものと同じかも照合する（E21）。段 10 から実行器も差分を使うので、実行器の経路（セッションで追記して `compile_snapshot` と `render_cached` の差分の適用で描く）も、文書のファズのセッションの経路の照合（`testing::snapshot`）と `tests/e4.rs` の `appended_in_executor_equals_full` で照合する。
    - デコーダのファズは、上限を絞って（`testing::fuzz_limits`）その形式のすべてのデコーダ（旧バージョンを含む）で形と内容を読み、自分のコードの panic（panic の場所が `crates/kura-engine/src/` のもの。`testing::catch_own_panic` が panic のフックで見分ける）・形と内容の食い違い・`Internal` を見つけたものとして扱う。壊れたファイルとしてのエラーと第三者のクレートの panic（`codec::contain` がエラーに変える）は正しい振る舞い。
    - 段 4 の長い実行（release で対象ごとに 40〜60 秒、合わせて約 2 億回）で、SVG の DTD の走査が多バイト文字の途中で文字列を切る panic を見つけて修正した（`multibyte_text_around_the_dtd`）。修正したあとの実行では何も見つかっていない。SVG と文書は、変異の多くが最初の検査（UTF-8・JSON）で拒否されるので回数ほど深くは試せていない。深い箇所はカバレッジを見る `fuzz/` に任せる。
    - 段 5 で、nightly の cargo-fuzz（libFuzzer。release ＋デバッグの検査 ＋ AddressSanitizer、`-fork` で並べて落ちても続ける）を 9 つの対象で回した。各 30 分を 2 回、修正したあとに SVG・文書・aseprite を 10〜20 分ずつ、合わせて約 2.7 億回。見つけたのは SVG と自前の新しい検査だけで、どれも修正した：循環参照と深い入れ子によるスタックのあふれ（受け止められずにプロセスごと落ちる）、resvg の pattern のタイルの上限のない確保（209 GB）、巨大な半径の楕円の遅い描画、数の検査の無限ループ。最後の実行（SVG 約 1,360 万回・文書 約 200 万回）では何も見つかっていない。見つけた入力は `replay` で流し直せる形で残す（`fuzz/README.md`）。
    - カバレッジ（育ったシードで数えた行の割合。同じファイルのエンコーダと、テストの例を作る関数は除く）：PNG 92%・JPEG 84%・GIF 90%・WebP 84%・WAV 92%・aseprite 95%・PSD 94%・SVG 83%。文書は、操作 78〜99%・メタデータの写像方法 80%・実行器 72%・描画 70〜93%。届いていないのは主に、中止・あふれ・確保の失敗のブランチと、識別子を返す関数。カバレッジで、aseprite のパレットの番号のまま描く経路・メタデータの写像方法・差分の適用に届いていないと分かったので、シード・入力・照合し合わせを足した。
    - 段 6 で音声の 6 つの対象（`decode_aiff`・`decode_flac`・`decode_mp3`・`decode_ogg`・`decode_m4a`・`decode_aac`）を足した。シードは自作の AIFF・FLAC の書き出しと、他のツールで作ったフィクスチャ（MP3・Ogg Vorbis・Opus・ALAC・AAC・HE-AAC）。stable の変異で対象ごとに 60 秒（合わせて約 980 万回）、cargo-fuzz で対象ごとに 15 分（合わせて約 2,360 万回）回し、何も見つかっていない。検証のあとの修正（MP3・AIFF・Ogg・m4a）のあとにも、WAV を含む 7 対象を stable の変異で 40 秒ずつ（合わせて約 1,170 万回）回し、何も見つかっていない。ファズで届かない形（巨大な codebook を名乗る Vorbis・グラニュールで詰めた Ogg・切れた MP3 など）は、検証で組んだ入力を単体のテストとフィクスチャに残した。カバレッジ（読み取りの関数の行。同じファイルのエンコーダ・テストを除く）：AIFF 90%・FLAC 90%・MP3 89%・Ogg・m4a・ADTS の読み取り（`lossy.rs`）93%・symphonia の共通の部品（`symph.rs`）81%。届いていないのは主に、中止・途中でチャンネルの数が変わるブランチと、ファズでは組めない形（巨大な codebook を名乗る Vorbis。単体のテストで確認する）。
    - 段 7 で自前のエンコーダの対象 `encode_ogg`（`testing::fuzz_encode`）を足した。先頭の 19 バイト（`FUZZ_ENCODE_HEADER`）で品質（−1〜10）・レート・チャンネル（1〜9）・長さ（0〜16,384 フレーム）・ループ点（なし・範囲の中・u64 の端に近い始まり／終わり）・タグ（0〜4 個。別名・大文字小文字違い・書けない名前、空・`=`・NUL・4,096 バイト前後・70,000 バイトの値）を決め、残りを f32 のビット列（NaN・∞・巨大な値を含む）としてサンプルにする。書けない形（レート・チャンネルの範囲の外）は拒否すること、書けると応答した形は拒否しないこと、すべての ogg のデコーダ（旧バージョンを含む）で読み直した長さ・レート・チャンネルが元と同じこと、コメントのループ点が範囲の中だけ正しい値で書かれ、名前が重ならず、読み直して書き直すと同じコメントになることを確認する。検証で cargo-fuzz の `encode_ogg` を 31 分（約 6.9 万回）、`decode_ogg`（kura の出力 672 本をシードに足して）を 7 分（約 220 万回）、stable の変異の `encode_ogg` を 300 秒（約 7.8 万回）回し、何も見つかっていない。メタデータを足したあとも、stable で 90 秒（約 2.8 万回）と cargo-fuzz で 5 分（約 1.1 万回）回して何も見つかっていない（エンコーダは 1 回が重いので回数は少ない）。カバレッジ（行）：psy 94%・envelope 92%・floor1 88%・res0 86%・block 82%・ogg 79%。届かないのはエラーのブランチと、設定のテンプレートでは届かないブランチ（M7 の短い窓の範囲の外・5.1 の coupling など）。
    - 段 8 で、`fuzz_decode` が読めた値に登録されたすべての解析（見積もりの計算コストが 2²⁴ 以下のもの）を適用し、結果が見積もり以下であることを確認するようにした。波形のレベルのバイナリのリーダーの対象 `decode_peaks`（`testing::fuzz_peaks`）を足した。release の stable の変異で各 20 秒（peaks 約 6,000 万回、wav・aiff・flac は解析込みで約 4〜23 万回）回し、何も見つかっていない。
    - 段 9 でアンカーの対象 `decode_anchor`（`tests/fuzz_smoke.rs` では `anchor`。シードは EXIF 付きの画像・フレームの列・メタデータ付きの音声のアンカー）を足した。確認の回で、release の stable の変異で各 60 秒（anchor 約 1,224 万回・ogg 約 470 万回・m4a 約 29 万回・aac 約 14 万回）、cargo-fuzz（`-fork=4`）で各 10 分（decode_anchor 約 1,321 万回・decode_m4a 約 49 万回・decode_aac 約 20 万回）回し、何も見つかっていない（m4a・aac は、SBR の判定と多チャンネルの拒否方法を変えたあとの読み取りの経路）。
    - 段 10 で、文書のファズ（`fuzz_document`）に、描けた計画ごとの照合を足した：キャッシュの経路（冷えた・温まった＋ヒットを描き直す照合・16 KiB の上限で 2 回）とキャッシュなしの経路で、描けたか・ダイジェスト・警告（順も）が同じ。範囲の描画と全体の描画、変わった範囲の推論の保守性（`testing::region`）。プレビューのレベル（`testing::preview`：レベル 1〜3 の計画が作れるかレベル 0 に落ちる、等倍で描けるならレベルでも描け、キャッシュの経路と範囲の描画で同じ値、継ぎ目までが等倍と同じ指紋）。セッションの経路（`testing::snapshot`：`compile_snapshot` の計画が `compile` と同じ、追記を前後に分けた差分の計画と描画が全体と同じ）。ファズの対象は足していない（下書きの形式を作らないため）。範囲の班の確認の回で、文書を release で 180 秒回し、見つかったのは照合の側のエラー（出力の ID を 0 と決め打ちしていた）だけだった（修正した）。M10 の完了の前に、cargo-fuzz（`-fork`）で全対象を各 10 分、stable の変異で各 60 秒回した（ユーザーの決定）。どれも何も見つかっていない（crash・oom・timeout が 0）。
      - cargo-fuzz（release ＋デバッグの検査 ＋ ASan、`-fork=4`、3 対象ずつ並べて 10 分。シードは `export_seeds`）：decode_anchor 約 764 万回・decode_peaks 約 2,827 万回・decode_flac 約 70 万回・decode_ogg 約 62 万回・decode_png 約 49 万回・decode_aiff 約 28 万回・decode_m4a 約 26 万回・decode_wav 約 24 万回・decode_aac 約 19 万回・decode_webp 約 18 万回・decode_mp3 約 14 万回・decode_psd 約 12 万回・decode_svg 約 6 万回・decode_jpeg 約 4.5 万回・decode_gif 約 2.3 万回・decode_aseprite 約 2.2 万回（確認の修正のあと `-fork=8` で 10 分回し直して約 1.7 万回）・encode_ogg 約 1.6 万回。デコードの対象は読めた値に登録されたすべての解析を適用する（段 8）ので、画像の重い形式は 1 回が重い。
      - 文書（`document`）は、段 10 の照合を足したシード（約 3,400 個）を ASan の下で最初に流すだけで約 30 分かかり、10 分の枠ではほとんど変異に進まなかった（release では同じシードが全部で約 67 秒、重いシードで 1 個 0.5 秒。段 10 の照合を外しても時間は変わらない）。そこでシードを 8 個に 1 個（420 個）にして 15 分回し、最初のストリーミングが 162 秒、そのあと約 81 万回で何も見つかっていない。重いシード 3 個が slow-unit（ASan の下で 10 秒を超える。timeout の 30 秒には届かない）として残った。
      - stable の変異（release、各 60 秒）：png 約 142 万回・jpeg 約 152 万回・gif 約 1,207 万回・webp 約 221 万回・aseprite 約 1,046 万回（修正のあと約 1,100 万回）・psd 約 390 万回・svg 約 1,165 万回・wav 約 21 万回・aiff 約 18 万回・flac 約 70 万回・mp3 約 16 万回・ogg 約 502 万回・encode_ogg 約 2 万回・m4a 約 28 万回・aac 約 13 万回・document 約 1,068 万回（修正のあと約 1,130 万回）・peaks 約 1 億 7,398 万回・anchor 約 1,237 万回。
    - M12 の段 2 で、文書の部品の対象 `doc_parts`（`testing::fuzz_doc_parts`。§4.4）を足した。`{` で始まる入力は文書の JSON として読み、分けてつなぎ直すと正規の JSON に戻ることを、ほかは部品の組（種類 1 バイト ‖ 長さ ‖ 本文。ルートは最後）としてつなぎ、つないだ文書を分け直すと同じルートになることを見る。シードは文書の JSON と、切れ目 3 つに分かれる長い描画の文書の部品の組。確認の回で、stable の変異（デバッグ、40 秒）約 40 万回で何も見つからなかった。
    - M16 段 11 で、M16 で触った 14 対象（decode_flac・decode_ogg・decode_m4a・decode_aac・decode_png・decode_gif・decode_aseprite・decode_psd・decode_anchor・audio_source・inflate・deflate・png_write・lzw）を stable の変異で各 60 秒（約 6,132 万回）、cargo-fuzz（`-fork=4`、4 対象ずつ並べて）で各 30 分（約 6,617 万回）回し、何も見つかっていない（crash・oom・timeout が 0。ロードアベレージが高く回数の少なかった decode_gif・decode_aseprite・decode_anchor は回し直した：decode_gif 約 6.6 万回・decode_aseprite 約 2.5 万回・decode_anchor 約 1,465 万回で、何も見つかっていない。対象ごとの回数は docs/architecture.md §13 の M16 の実測。ADR-228）。
    - M17 段 9 で、イコライザ（`audio.eq` v1）の引数の対象 `eq_args`（`testing::eq_args`。`tests/fuzz_smoke.rs` でも `eq_args`）を足した。見出しでレート（8〜768 kHz）・チャンネル（1〜3）・短い音声（ときどき状態の表の格子をまたぐ長さ）・NaN と ±∞ を決め、本文（バンドの列か JSON）を生のまま 1 ノードの文書に差し込んで `Engine::load` から通す。拒否するか、拒否しなければ曲線と値が有限で、カーネルを区切りを変えて描いてもビット一致（E18）、描く間の確保のピークが見積もりの内であることを確認する（ファズのバイナリは確保を数える。stable では `tests/eq_heap.rs` が大域のプールと 1 スレッドのプールで数える）。シードは 111 個（拒否する 43・段なし 8・最小位相 47・直線位相 13）。乱数の `random_eq_bands` を凍結した上限まで広げ（24 本・48 段の前後・10 Hz／30 kHz・Q の端・slope と channel の全種・enabled）、引数全体の `random_eq_params`（直線位相・`gainDb` の端）を足した（random_docs・E4 はゴールデンを持たず同じ実行の中で比べるだけなので、乱数の列が変わってもゴールデンは変わらない）。document・recipe・state_table のシードに最小位相（M/S を含む 8 段）と直線位相のイコライザを足し、`audio_props` にイコライザの性質テスト（48 例。有限・区間の切り方によらない）を足した。
      - cargo-fuzz（nightly・ASan・`RAYON_NUM_THREADS=3`、4 対象を並べて）：eq_args 10 分を 2 回（約 2.8 万回・レビューの修正のあと約 1.7 万回）・document 10 分（書き出したシード 143 個から約 69 万回。育ったシード 4,515 個からの回はシードの再生だけで 27 分かかり、slow-unit 2 件（lanczos3 の縮小。11〜13 秒）が残った）・recipe 10 分（約 206 万回）・state_table 10 分（約 242 万回）。何も見つかっていない（crash・oom・timeout が 0）。
      - カバレッジ（`cargo fuzz coverage`、eq_args の育ったシード 1,408 個。例を除く行）：`eq.rs` 86.2%・`eq_linear.rs` 86.1%・`eq_state.rs` 70.6%・`audio/state.rs` 63.5%。届かないのは主に例・推論（reach）・時間の見積もり。育ったシード 1,389 個を stable の 1 スレッド（見積もりが最も締まる）で流し直して 0 件。
      - 見直しで直したもの：見積もりを入力を数えない形にした（ピークは入力を作ったあとから測る）。あふれの上界にシェルフの肩のこぶ（20·log10(2Q)）と M/S の 6 dB を足した。本文をハーネスで読み直さず生のまま渡す（エンジンは引数を `canonical_params` で往復させてから読むので、`"slope":12.0` は 12 として受け付ける）。
    - M18 段 6 で、ダイナミクス（`audio.compress` v1・`audio.limit` v1・`audio.eq` v2 の入れ子の `dynamic`）の引数の対象 `dyn_args`（`testing::dyn_args`。`tests/fuzz_smoke.rs` でも `dyn_args`）を足した。見出しの 12 バイトは `eq_args` と同じ（レート 8〜768 kHz・チャンネル 1〜3・短い音声・NaN と ±∞）で、13 バイト目で操作を選ぶ。本文の記録から、スタイル（clean・opto・punch と未知の名前）・検出（peak・rms と未知の名前）・比（数と `"inf"`）・サイドチェーンのフィルター（`dynamic` を持つバンドは拒否する）・M/S・リンク・未知の項目・null・省略を作り、数の引数はそれぞれ凍結した範囲（§18.8）の両端・すぐ外（next_down・next_up）・±1 の外・0・−0・NaN・±∞・文字列・最小の非正規数・範囲の中を取る。拒否するか、拒否しなければ値が有限（上界はコンプ max(0, gainDb) ＋ 12.1 dB・リミッター max(0, inputGainDb) ＋ 6 dB・イコライザは `eq_args` の上界に動くバンドの持ち上げを足したもの）で有限でない入力の位置は元の値のまま、状態の表を使わない引数（コンプの mix 0・比 1・range 0、段のないイコライザ）は倍率（§18.8 の mix·G + (1 − mix)。実装の `plain_factor` を使わずに求める）を掛けた値とビット一致、新しいエンジンで描き直してもビット一致（警告・圧縮量の系列も）、カーネルを区切りを変えて描いてもビット一致（E18。圧縮量の系列も、申告の本数・有限・コンプは −rangeDb〜0）、描く間の確保のピークが見積もりの内、凍結した引数（§18.6・§18.8 から引数の記述と別に書いたもの）の外の値・型の違い・未知の項目・未知の綴り（スタイル・検出・位相・バンドの型とチャンネル）・凍結した契約に入れない項目（リミッターの `mix` など）・バンドの列の外（本数・段の数・傾き・シェルフの Q・直線位相の動くバンド・動けない種類やサイドチェーンの `dynamic`）を受け付けないことを確認する（`testing::dyn_args::out_of_frozen_range`。見分けることを `dyn_args_frozen_range_sees_each_kind` が確認する）。シードは 449 個（拒否する 278・何もしない 16・コンプ 64・リミッター 39・動くバンドのないイコライザ 15・動くバンドのあるイコライザ 29・直線位相 8）。document・recipe・state_table のシードに、イコライザ（動くバンド・M/S・range 0 の `dynamic`）→ コンプ（opto・rms・サイドチェーン・M/S）→ リミッターのチェーンと punch（比 ∞）の文書とレシピ、状態の表 `audio.compress_state`・`audio.limit_state`・`audio.eq_dynamic_state` を足した。
      - `audio_props` にダイナミクスの性質テストを足した（各 36 例。ChaCha8 のシードから引数と信号を作る。乱数の引数は `testing::dyn_args` の `random_compress_params`・`random_limit_params` で、凍結した範囲の中で端を厚く取る）：ランダムな引数で有限・決定的・区間の切り方によらない（`check_dyn` を通す）。コンプの圧縮量の系列は有限で −rangeDb〜0、ニーの下端より 6 dB 下（サイドチェーンのフィルターの持ち上げを引いて）の入力では圧縮量がちょうど 0 で値もビット一致（M/S のステレオも、L・R の指数の差が 29 以内なら f64 の和・差がちょうどなので一致する。差の大きい組は保証しないが、テストの信号の比は 2^20 ほどまで）。リミッターの出力のトゥルーピーク（`loudness::measure`）が天井を超えない（E56 の固定の格子に対して、レート・引数・天井 −6〜＋30 dB の信号をランダムに。超えたときは素朴な参照 `testing::limiter::reference` でまとめて下げたブロックがあったかを見て、なければエラー：まとめて下げたブロックの境をまたぐ窓は §18.8 で保証しない）。動くバンドの range 0 は静的なイコライザとビット一致（`Band::is_dynamic` が偽になり、`resolve` が `dynamic` を落とす）。
      - 調べたこと：幅が 0 でなく刻みの半分（0.025 dB）より小さい動き（段 0 から動かない）も、0 dB でないバンドは静的なバンドとビット一致する（段 0 の係数が静的なバンドの設計そのもの）。0 dB のバンドは一致しない：静的な 0 dB のベル・シェルフは段を作らない（`Band::is_inert`）が、動くバンドは動いていないときも 0 dB で設計した段を流し、その係数は極と零点を別の式（ベルは閉じた形と平方根、シェルフは 48 点の最小二乗）で求めるので数 ulp 違って恒等にならない。release の 3,000 例で、0 dB の動くバンドを含む 452 例のうち 39 例で f32 の値が変わった（丸めの境を越えたサンプルが 1 ulp。後ろのバンドが深く削った小さな出力では相対で大きく見えるが、差の絶対値は f64 の丸めの桁で、振幅 1 の雑音に対して約 −270 dB）。性質テスト `eq_dynamic_band_that_never_moves` は、0 dB の動くバンドがあるときだけ、サンプルごとに差をサンプルの大きさの 2^−22（2 ulp）か入力・出力のピークの 2^−30（約 −180 dB）の大きいほうまで許す（release で 8,000 例を確認した）。値の意味（聞こえ）は変わらないので、操作は変えない（0 dB の動くバンドを段 0 でスキップすると `audio.eq` v2 の値が変わり、バージョンを上げることになる）。
      - cargo-fuzz（nightly・ASan・`RAYON_NUM_THREADS=3`・`-fork=2`、2 対象ずつ並べて各 10 分。シードは `export_seeds`。ロードアベレージ 25〜38 の中）：dyn_args 約 2.5 万回（シード 449 個から。1 回が重いので回数は少ない）・document 約 182 万回（シード 175 個）・recipe 約 217 万回（シード 11 個）・state_table 約 289 万回（シード 30 個）。見直しの修正（判定の書き直し・倍率と 2 回めの系列の照合・リミッターの区切りの床）のあと、dyn_args を育ったシード（約 1,800 個）からもう 10 分（`-fork=3`）回して約 4.3 万回。何も見つかっていない（crash・oom・timeout が 0）。dyn_args の最初の回に slow-unit が 4 件残った：どれもリミッターで 4,600 フレームほどを区切り 1 フレームで描き直す入力（区間ごとに覆うブロックを修正し直すので ASan の下で 10 秒を超える。エラーではない）で、ハーネスは 2,048 フレームを超えるリミッターの区切りを 257 以上にした（2 回めの回では出ていない）。性質テストは release で各 3,000〜8,000 例を回して通っている。
      - 見直しで直したもの：動かない動きの性質テストが直線位相（動くバンドを拒否する）を混ぜて片方だけ拒否していた（最小位相で照合する）。リミッターの性質テストが §18.8 の規約（まとめて下げたブロックの境は保証しない）より強かった（参照で例外を見分ける）。凍結した範囲の判定が数の項目しか見ず、未知の項目・型の違い・未知の綴り・リミッターの `mix` を見逃していた（引数の記述と別に書いた判定に広げ、見分けるテストを足した）。状態の表を使わない引数の値を照合していなかった・分け方に実装の `plain_factor` を使っていた（§18.8 の式で分けて値を照合する）。系列の決定性を照合していなかった・2 回めの出力の形を確認せずに比べていた。`==` の比べ（−0 と +0 を区別しない）をビットの比べに。重いシード 2 個を軽くした（コンプの 768 kHz の先読みの区切りを 256・1,000 に、長いリミッターをモノラルに）。
    - 通常の `cargo test` にも、ChaCha8 でランダムな文書と壊れたファイルを作るテスト（形式ごとの `broken_files_are_errors` など）を入れる。

## 14. 保存とバージョン（M12 以降。意味だけを決める。表は data-model.md に各段で書く）

- 実ファイルとして持つのは、アイテムごとに「元」と「今」の 2 つ。バージョンの記録（文書・値のダイジェスト・出力のハッシュ・形式・コーデックの識別子・日時）はすべて残す（ADR-135）。
- 安全網：
  1. 置き換えたファイルは 7 日残してから消す（バックアップの保持と同じ長さ）。消してよいのは、置き換えから 7 日たち、かつ置き換えより前に作ったバックアップが残っていないとき（バックアップは「新しい 7 個」を残す規則で日数ではないので、DB をバックアップから戻してもそのファイルがあるように。M12 の利用者の決定 2）。段 3 の GC が `replaced_at <= 今 − 7 日` かつ `replaced_at <` 残っているいちばん古いバックアップの作成時刻（名前の UTC。秒の単位なので、同じ秒の置き換えは残す側）で選ぶ（バックアップがなければ 7 日だけ。下の「GC のジョブ」）。
  2. 消す直前に、そのバージョンを文書から作り直して照合する。一致しなければ、そのファイルを残す（`kept`。バージョンの一覧にフラグ、整合性の確認に件数。問題には数えない）。
  3. Platform・External でしか読めない元には、初めて保存するときにアンカーを作る（§9.4）。保存のジョブが、描いたのと同じ読み取りから作る（エディタを開く速さと対話の予算を守る。保存しない編集では作らない。M12 の利用者の決定 7）。
- **バージョンに戻す**（元に戻す＝バージョン 0、途中のバージョン k。段 2 の C）も新しいバージョンを足す操作（バージョンの記録は消さない）。バージョン n+1 を `kind = 'revert'`・`revert_to = k` で足し、文書はバージョン k の文書（バージョン 0 と、バージョン 0 に戻したバージョンは空の文書で NULL）、入力はバージョン k のコピー、値のダイジェストはバージョン k と同じ。アイテムはバージョン k の列（幅・高さ・長さ・拡張子・大きさ。バージョン 0 ならバージョン 0 の列と記録の mime・codec_info）に戻し、title・original_name・素材の設定は変えない。前のヘッドは上書きと同じく削除待ち（出力が戻した内容かバージョン 0 と同じなら released）、バージョン k の状態は変えない。戻した結果が今と同じ内容ならバージョンだけ足す（unchanged）。戻す先は 0 以上・ヘッドのバージョンより前（ほかは `Invalid`。まだ保存していないアイテムには戻すバージョンがない）。
  - **使い直す**：バージョン k の内容が台帳にあり（バージョン k がまだ持っているか、ほかのバージョン・アイテムが同じ内容を持っている）ファイルがあれば、台帳のゲートを持って 1 つのトランザクションで戻す（描かない・置かない）。バージョン 0 はいつも hold なので、元に戻すのはいつもこちら。
  - **作り直す**：なければ、バージョン k の入力の記録（`RecordedInput`）で元を読み（`read_recorded`。アンカーがあればアンカー）、バージョン k の文書を描いて値のダイジェストを記録と照合し、記録のエンコーダ（`encode_bytes_with`。記録の codec・format・options）で書く。出力は作り直したファイル H′（記録のエンコーダならふつうはバージョン k と同じバイト列）で、予告 → 配置 → コミットは保存と同じ段 6〜9。
  - **作り直しの照合の規則**（M12 の段 2 で推奨で採った決定）：値のダイジェストが記録と違えば保存しない（`Mismatch`。何も変えない）。アンカーが使えない（壊れている・ない・別の値）とき、元を記録の識別子のデコーダで読めれば元で読み直し（値が記録と違えば `Mismatch`）、通知をバージョンの記録の警告に残す（保存の上書き・別名も同じ。§9.4）。記録のデコーダもなければ `Mismatch`。記録のエンコーダがこの環境になければ、現在のセットの同じ形式のエンコーダで書き、新しい書き出しの記録を残す（値は照合済み）。バイト列がバージョン k と違えば通知だけ残す。
  - 戻した結果が別のアイテムの今と同じ内容なら `Conflict`（上書きと同じ。`items.hash` は一意なので、別名で保存した B を元に戻すと A の今と同じになる場合も `Conflict`）。
- 上書きは「アイテム ID を保ったまま内容を差し替える」操作。タグ・フォルダ・ユニット・プレイリスト・再生の記録・表示名・元のファイル名・素材の設定（格子・ピボット・ループ点）は変わらない（形式が変わる上書きでも title・original_name は変えない。名前は書き出しで直す。素材の設定が内容に合わなくなった通知は段 5 の UI。M12 の段 2 の決定 10・11）。手順は下の「保存のジョブ」（staging に書く → ハッシュ → 予告 → `files/` に配置 → 1 トランザクションで `items.hash` を比較して置き換え、バージョンを足す → 古いファイルは削除待ち）。
- `items.hash` を書き換えるのは保存の処理だけ。内容に依る列を書く UPDATE は、すべてハッシュを条件にする（古いハッシュで作ったサムネイルを書き込まないため）。M11 で解析（`analysis_state` と結果・事実の書き込み。`WHERE id = ? AND hash = ? AND analysis_state = 'pending'`）とサムネイル（`thumb_state`・`thumb_rev` と読んだメディア情報。`WHERE id = ? AND hash = ?`）に入れた。結果・事実は内容ごと（台帳の行 `blob_id`）に持つので、保存で内容が変わると別の行になる（docs/data-model.md §2）。M12 でプロキシ（`proxy_state` の判定と作った結果。`WHERE id = ? AND hash = ?`）にも入れた。
- 取り込みで、あるアイテムの今・元・過去のバージョンと同じ内容なら、そのアイテムの重複として扱う。
- 上書きの結果が別のアイテム（ゴミ箱のものを含む）の今と同じ内容になったら保存しない（`Conflict`）。別のアイテムの元・過去のバージョンと同じ内容になったときは、上書きは通し（台帳の行を共有する）、別名で保存は新しいアイテムを作らずに同じ内容のアイテムを示す（M12 の利用者の決定 3）。別名で保存の結果がどれかのアイテム（元のアイテム自身を含む）の今と同じ内容のときも、Conflict にせずそのアイテムを示す（`existing`。段 2 の決定 12）。上書きの出力が今と同じ内容なら、バージョンだけ足してファイルは変えない（前のヘッドは released）。
- 別名で保存は、新しいアイテムを作る。新しいアイテムの元は、元のアイテムの元を引き継ぎ、バージョン 1 に文書を置く（非破壊のままで、非可逆形式でも劣化は元から 1 回分。M12 の利用者の決定 1）。タグ・フォルダ・評価・メモと出どころ（`source_site`・`source_url`・`captured_at`）とクレジット（`item_credits`。M15 段 1、ADR-203 (2)。N → 1 で作ったシートにはコピーせず、クレジットの一覧は来歴の元からたどる）をコピーし、ユニット・プレイリスト・再生の記録・素材の設定（`asset_settings`）はコピーしない。`original_path` は空、`original_name` は「語幹．出力の拡張子」（決定 4、段 2 の決定 9）。来歴（どのアイテムのどのバージョンから作ったか。`item_derivations` に土台のバージョンと今の内容）を残す。元のアイテムにはバージョンの行を足さない。
- 書き出しで形式を変えるとき（M15 段 3。ADR-205）は、保存の準備の段（元を読み、ヘッドの文書の出力の形式だけを変えた文書を描き、staging に書く）だけを使い、コミットしない（バージョンを足さず、アイテムの今を変えない。アンカーも作らない：`GraphExtra::transient`）。描いたものを書き出し先へ置いて staging を捨て、出力の内容を `item_outputs` に記録する。
- 編集を始めたときの土台（今の内容とヘッドのバージョン）が保存のときに違えば `Conflict`（別の保存で今が変わった・今が同じでもバージョンが足された）。編集の途中でゴミ箱に入れられたアイテムの保存も `Conflict`。
- 編集したアイテムでゴミ箱を空にすると、猶予中のファイル・元・アンカーもすぐ消す（ゴミ箱そのものが猶予の役をする。照合しない。M12 の利用者の決定 6）。手順は GC と同じ部品（台帳のゲート → 'delete' の予告をコミット → 行を消して台帳を解放し、消えたアイテムの文書の部品を片付けてコミット → ファイルを消す → 予告を消す。`Library::empty_trash`。表は docs/data-model.md §4「保存とバージョン（M12）」）。別名で保存したアイテムが元・アンカーを共有していれば、そのアイテムが残る限り残る（台帳の行は参照されている間は解放しない）。

**保存のジョブ**（M12 の段 2。`kura-core` の `edit::save`。`JobKind::Edit`、同時に 1 本、誰にも譲らない。表と SQL は docs/data-model.md §4「保存とバージョン（M12）」）：

- キューに追加する API（`start_save`）は、文書を内容アドレスの部品（§4.4）に分けて先に DB に置き、ジョブの入力にはルートのダイジェストだけを書く（バージョンに戻すは文書を持たず、戻す先を投入前に確認する）（`{"v":1,"itemId","base":{"hash","version"},"action":{"type":"overwrite","doc"}}`、別名は `{"type":"saveAs","doc","title","stem"}`、元に戻すは `{"type":"revert","to"}`）。保存できる文書は、入力が元 1 つ（Primary）・出力が 1 つのファイル（`Expand::One`）のものだけ（ほかは `Invalid`）。出力の形式は文書の `FormatChoice`（`Keep` は元の形式。書けなければ `Unsupported`）。保存でアイテムの種類は変えない。

  | 段 | すること | 強制終了したら |
  |---|---|---|
  | 0 確認 | このジョブがヘッドにしたバージョン（`item_versions.job_id`）があれば、前回コミットしたので Done。前回 OS のデコーダで元を読んでいる途中で落ちていれば（途中経過の `decoding` が真）、失敗（`ToolFailed`）にしてフラグを消す（やり直せば読み直す）。文書を読み（`Engine::load`）、土台を確認する | — |
  | 1 予算 | 元（バージョン 0。バージョンの行がなければ今）の形をヘッダから読む（アンカーがあればアンカーの形）。元の形式に Platform の段のデコーダがあり、まだアンカーがなければ（アンカーが使えずに元を記録のデコーダで読み直すときは、そのデコーダが Platform の段なら）、見出しを読む前から途中経過 `{"v":1,"decoding":true}` をコミットし、2 で読み終えるまで保つ（落ちずに失敗・中止・一時停止したら偽に戻す。ADR-158 (9) と同じ規則。SVG のワーカー・ffmpeg は別のプロセスなので付けない）。計画を作り、一括の予算を確保する（アンカーを作りうるなら、ピークと「読む持ち越し ＋ 入力の値 ＋ アンカーの再読み取り」の大きいほう。超えれば `TooLarge`） | staging の掃除とジョブの再開で初めから（`decoding` が真なら 0 で失敗） |
  | 2 読む | アンカーがあればアンカーから（記録はアンカーの元の読み取りの記録）、なければ元を読む。アンカーが使えなければ、元をアンカーの記録の識別子のデコーダで読み直して値を照合する（§9.4。同じなら警告を残して続け、違えば `Mismatch`）。元の形式に Platform の段のデコーダがあれば、見出しを読む前から（1）付けたフラグを、読み終えたら偽に戻す | 同上（`decoding` が真なら 0 で失敗） |
  | 3 アンカー | 再現を保証しないデコーダで読み、まだアンカーがなければ、`staging/edit-<job>-anchor.<png\|wav>.part` に書いて `sync_all`、読み直して照合し（`anchor::verify`）、ハッシュを取る | 同上 |
  | 4 描く | `Engine::render`（保存は必ず `render`。値のダイジェストをバージョンに残す） | 同上 |
  | 5 書く | エンコードし、生の BLAKE3 を H とし（`EncodedStamp.file_digest` はドメイン付きなので使わない）、`staging/edit-<job>-out.<ext>.part` に書いて `sync_all`。予算と値を手放す。ここまでは一時停止・中止で止まる（staging を消す） | 同上 |
  | 6 予告 | 台帳のゲート（取り込みのロックの書き込みの側）を取る。トランザクション 1 で土台を再確認し、読んだアンカー（前からあったもの）の行がまだ同じ台帳の行を指して残っていることを再確認し（描いている間にゴミ箱を空にして片付けられていれば `Conflict`。「もう一度保存してください」）、H の持ち主（今 → 元 → 過去のバージョン）で `Conflict`・`existing` を決め、拡張子を決め（台帳に同じ内容の行があればその拡張子、形式が今と同じなら今の拡張子、ほかは形式の代表）、台帳にない出力とアンカーを予告する。`Conflict`・`existing` なら何も置かずに staging を消して終わる | 開くときの予告の照合が予告の行を消し、ジョブは初めから |
  | 7 配置 | `files/` へ同じボリュームの中で改名する（同じ内容がもうあれば staging を消す。台帳に行があるのにファイルがなければ置いて修正する） | 照合が台帳にないファイル（と派生のファイル）を消して予告の行を消し、ジョブは初めから |
  | 8 コミット | トランザクション 2 で土台と「別のアイテムの今と同じでない」を再確認し、最初の保存ならバージョン 0、アンカー、アイテムの置き換え（別名は新しいアイテム、バージョンに戻すはバージョン k の列）、前のヘッド、新しいヘッド、入力の記録を書き、下書きを片付け（§12.12）、自分の予告を消し、途中経過に結果を書く | 0 がこのジョブのバージョンを見つけて Done（バージョンは 1 つだけ。保存のあとのジョブも投入する） |
  | 9 後始末 | ゲートを放し、staging の残りを消し、サムネイル・解析（画像・音声）・プロキシ（動画・音声）のジョブを投入する | — |

  音声はストリーミングで書く（M13 段 3。ADR-175。`edit/save/stream.rs`）：出力の形式のライターがストリーミングで書けるなら、段 1〜5 を値に組まずに行う。段 1・2：エディタが同じ元・同じ読み方の入力を貸していれば（`EngineServices::lend_input`。照合していなければ照合の回で値を記録と照合する）それを使い、アンカーがあれば `anchor::verify_stream` で照合してから遅延の値で読む（使えなければ元を記録のデコーダで読み直して照合する。表の 2 と同じ分かれ方）。元から読むときは、WAV・AIFF でソースとして開ければソース（照合の回でダイジェストを取って記録を作る）、ほかは作業用の PCM（`WorkPcmStore::ensure`。段ごとに形を読み直して見積もりを確保し直し、形を読めた段でストリーミングで読む。中止は `CoreError::Canceled`）。計画は遅延の値の形で compile し、ストリーミングで書く見積もり（§12.10）で確保する。段 3：再現しない読みは作業用のファイルをコピーして照合アンカーに昇格する（§9.4）。段 4・5：一括のプールで `output_stream` を `encode_stream` に流して `staging/edit-<job>-out.<ext>.part` に書き `sync_all`、.part を 1 回読んで生の BLAKE3（H）と `kura-file-v1` を取る。進捗はパスの重み（入力 1・書く回 × 1・昇格 0.5・R2 の読み直し 0.25）。一時停止で止めるときは作業用の PCM を残すフラグを立て（30 分）、再開は段 0 から初めに戻る（残っている作業用の PCM を使い回す。書く位置の途中経過は持たない）。強制終了は今どおり（開くときの staging の掃除が `staging/pcm` も消し、ジョブは初めから）。バージョンに戻す作り直しと GC の照合も同じ読み（`rules.platform` が偽なら OS のデコーダの作業用のファイルを作らずに照合しない）で `.part`（バージョンに戻すは `staging/edit-<job>-out.<ext>.part`、GC の照合は `staging/gc-<job>-verify-<バージョンの id>.part`。照合したら消す）にストリーミングで書き、値は書き終えてから照合する（違えば消して Mismatch）。書けない形式（MP3 で ffmpeg がない）は、エディタの保存（バージョンに戻す以外）が投入前に、ヘッドの文書を compile した出力の形と、今のコーデックセット（`EngineServices::codecs`。保存のジョブ・`edit_formats` と同じ組）で確認して `FormatUnavailable` を返す（`edit::save::save_format`・`writable_formats`）。画像の保存も確認する。代わりの形式は、音声は Ogg Vorbis（既定）、Ogg Vorbis に書けない形（9 チャンネル以上・8〜192 kHz の外）なら WAV、画像は PNG（`AppError` の message に入る）。投入したあとに消えたらジョブが `Unsupported`（「保存する形式を選び直してください」）。
  エディタの入力を貸す（M13 段 4。ADR-176。kura-core の `edit::editor::audio::source::lent_input`）：音声のエディタは開き終えたとき（状態のロックの中で、中止を確認したあと）に遅延の入力を `EngineServices::lend_input` で貸し、閉じるとき（状態を取ったあと）に `withdraw_input` で引き上げる（閉じるのと開き終えるのが競っても貸し残さない。開く途中で描画が失敗したときも、閉じる経路が引き上げる）。保存が借りているコピー（作業用のファイルの参照を含む）は、エディタが閉じても保存の間は使える。貸すのは遅延で開いた入力のうち、読み取りの記録が分かるものだけ：
  - 作業用のファイルから開いたもの：参照ごと貸す（照合済み。封の記録はストリームのダイジェスト）。保存が借りている間は消えない。
  - アンカーから遅延で開いたもの：アンカーの記録で、照合していないフラグ（`verified: false`）。保存の照合の回で値を記録と照合する。
  - WAV・AIFF の直接読みで、事実の行の記録（内容のハッシュの名前のファイルを同じデコーダ・既定の読み方で読んだもの）があるもの：照合済み。
  - 貸さないもの：記録の分からない WAV・AIFF（保存は自分で遅延で開くので軽い）と、丸ごと読んだ入力（短い FLAC など・アンカーが遅延で使えずに読み直したもの。値の内容はエディタの予算で数えていて、保存は借りた入力のソースの LRU しか数えないので、エディタを閉じたあとも保存が持つと予算の外になる。短いので読み直しても軽い）。60 分の音声は遅延（WAV・AIFF・アンカー）か作業用のファイルなので、長い音声の保存は元を読み直さない。
  - 保存は借りた入力のソースの LRU を、保存の式（max(min(64 MiB, 全体), 一括のスレッド × チャンネル × 256 KiB)）と、貸した値のソースの上限（値が参照するソースごとに LRU の上限を 1 回、ソースの全体の内容で上限。`save::stream::source_resident`）の大きいほうで数える（照合の回の確保も同じ値。エディタが先に閉じても予算の外で持たない）。
  - 貸し出しがアンカーなし（作業用のファイル）でも、保存のときに同じ記録のアンカーがあればそれを使い、昇格をやり直さない（再現しないリーダーで読んだ長い音声を開いたまま 2 回保存しても、昇格は 1 回目だけ）。

  バージョンに戻すときは、0 のあと、バージョン k の内容が台帳にあってファイルがあればゲートを持って 1 つのトランザクションで戻し（使い直す）、なければ 1〜5 をバージョン k の文書と入力の記録で行い（作り直す。アンカーを作らない。値のダイジェストを照合する）、6〜9 は同じ。

  トランザクション 2 で `Conflict` になったら（ゲートの間にゴミ箱に入れられたなど）、ゲートを持ったまま、このジョブの予告のうち台帳に同じ拡張子で載っていない内容のファイルを消し、予告を消してから失敗にする。結果（`jobs.result_json`）は `{"outcome":"saved"|"unchanged","itemId","version","versionId","hash","ext","reused","anchor":"created"|"used"|null,"warnings"}`（`anchor` は作った・アンカーから読んだ・元から読んだ。アンカーが使えずに元を読み直したときも null）（バージョンに戻すは `"revert":{"to","reused","rebuilt"}` も）か、別名で同じ内容のアイテムがあれば `{"outcome":"existing","itemId","role":"current"|"original"|"past","version","trashed"}`。
- **バージョンのファイルの状態**（`item_versions.file_state`）：`hold` は今か元（消さない）。`waiting` はヘッドでなくなったバージョンで、段 3 の GC が 7 日と「置き換えより前のバックアップが残っていない」の条件で消す。`kept` は GC の照合が合わず残すもの（もう GC の候補にならない。バージョンに戻すときは使い直せる）。`released` はもうファイルを持たない行（`file_blob_id` は NULL）。ヘッドでなくなるバージョンの出力が新しいヘッドかバージョン 0 と同じなら、その行がファイルを持つので、すぐ `released`。最初の保存では前の今は元そのもので、バージョン 0 が `hold` で持つ（削除待ちにならない）。

**GC のジョブ**（M12 の段 3。`kura-core` の `edit::gc`。`JobKind::Gc`、同時に 1 本。表と SQL は docs/data-model.md §4「保存とバージョン（M12）」、投入する時と譲る相手は docs/architecture.md §5）：

- **候補**：`waiting` のバージョンのうち、上の安全網 1 の条件を満たすもの（`gc::cutoff`。今の時刻とバックアップの一覧は差し替えられる：`GcClock`）を、置き換えの古い順に（部分索引 `idx_item_versions_waiting`）。
- **共有しているもの**：ほかの `hold` のバージョン・アイテムの今・アンカーと台帳の行を共有している候補（バージョンに戻すで使い直したバージョン、上書き（同じアイテムでも別のアイテムでも）が同じ内容を出したバージョンなど）も、`released` にする前に照合する（下の「照合」）。一致すれば `released` にし（台帳の行はほかが持つので、ファイルは消えない）、合わなければ `kept`（台帳の行を参照し続けるので、共有相手が消えてもファイルは残る）、照合できなければ `waiting` のまま次回へ。共有を照合せずに `released` にすると、共有相手（ゴミ箱のアイテムなど）が消えたときに、一度も照合していないバージョンのファイルが消えるため（安全網 2。ADR-170 (2)）。共有しているかは、照合が一致したあとに台帳のゲートの中で見る（下の「消す手順」）。
- **照合**（安全網 2。`save::verify_version`）：バージョンの文書と入力の記録から作り直す（保存のバージョンに戻すと同じ読み：アンカー → 元。予算は一括の予算）。音声は `staging/gc-<job>-verify-<バージョンの id>.part` にストリーミングで書いてから照合し、照合したら消す（M13 段 3。開くときの staging の掃除でも消える）。どの候補も照合する。記録のエンコーダで書いたバイト列の生の BLAKE3 が出力と同じなら消し（共有していれば `released` にするだけ）、値かバイト列が記録と違えば `kept`。記録のエンコーダが退いたもの（`codec::RETIRED_ENCODERS`。書くバイト列の規約を新しい識別子に譲って外したもの。M16 段 7 の `png-rs-enc/1`）なら、現在のセットの同じ形式のエンコーダで書き、作り直した値が記録と同じなら消す（バイト列は比べない。利用者の決定。ADR-224。そのあとバージョンに戻すと、同じ値の新しいバイト列で書き直す）。この環境にないだけのエンコーダ（Platform・External）は退いたものではない。今は照合できないもの（記録のデコーダ・エンコーダがこの環境にない・大きすぎる・読めない）は `waiting` のまま次回へ。OS のデコーダ（Platform の段）でしか読めないとき（アンカーが使えない）も次回へ（GC はライブラリを開くたびに動くので、同じプロセスで OS のデコーダを呼ばない。落ちる読みを繰り返さない）。SVG はコーデックセットのワーカー（別のプロセス）で読む。
- **消す手順**：台帳のゲート（`Library::ingest_exclusive`）を取り、トランザクション 1 で候補がまだ `waiting` で同じ台帳の行を指していることを再確認し（前から共有しているか、作り直している間にバージョンに戻す・上書きで同じ内容が使われて共有になっていれば、`released` にするだけ。S12）、'delete' を予告してコミット → トランザクション 2 でバージョンを `released`（`file_blob_id` は NULL）にして台帳の行を解放（どこからも参照されない行だけ消える）してコミット → 実ファイルと派生のファイル（サムネイル・ジャケット・プロキシ・波形・アニメのストリップ）を消す → 予告を消す。バージョンの記録（文書・値のダイジェスト・出力のハッシュ・書き出しの記録）は残る。途中で落ちても、開くときの予告の照合が台帳にないファイルを消す（S13）。
- **アンカー**：どのバージョンの入力からも参照されないアンカーの行とファイルも、同じ手順で片付ける（ふつうはない。ゴミ箱を空にする処理が片付ける）。
- **文書の部品**：ルート（バージョン・下書き・レシピ（M14 段 3。`edit_recipes.doc_id`）の文書と、終わっていない保存のジョブ・7 日以内に失敗・中止した保存のジョブ（やり直せるように）の入力の文書）から辿れない部品を消す。レシピを消す・内容を差し替える、下書きを置き換える・捨てる、上書き・別名の保存のジョブがバージョンを足さずに終わる（待ち・一時停止のまま中止された場合も：`JobHandler::canceled_while_idle` が中止と同じトランザクションで置く）と、部品が孤立しうるのでフラグ（settings の `gc.parts`）を置き、フラグがあれば削除待ちのバージョンがなくても GC を投入する。GC は部品を片付けたトランザクションでフラグを消すが、終わっていない保存のジョブか 7 日以内に失敗・中止した保存のジョブがあれば残す（どちらもルートとして残した部品が、あとで孤立しうる。7 日を過ぎてルートから外れると、残したフラグで GC が投入されて片付ける）。
- **止め方**：候補ごとに一時停止・中止・譲るを見る。カーソル（置き換えの時刻とバージョンの行の ID）と数を候補ごとのトランザクションで途中経過に書き、再開はカーソルの次から（照合できなかった候補は、そのジョブではもう見ない）。結果は `{"v":1,"phase","cursor","released","shared","kept","deferred","anchors","parts","files"}`。
- **バージョン 0** は最初の保存のときに足す（10 万件のライブラリに行を足さない。バージョンの行のないアイテムは「バージョン 0 は暗に今、ヘッドのバージョンは 0」）。バージョン 0 にはアイテムのメディア情報（幅・高さ・長さと、記録の mime・codec_info）と元を読んだ記録をコピーし、元に戻すときにここから items を戻す。
- **電源断**：改名の前に `sync_all` するので、DB の最後のコミットを失っても残りうるのは「DB にないファイル」だけ（予告の照合か整合性チェックが数える）。置いたファイルの内容は改名の前に書き終えている（台帳に載せたファイルが書きかけになることはない）。

### 14.1 保存の受け入れテスト（M12。`kura-core` のテストとして実装する）

テストの場所：段 2 の保存・バージョンに戻す・下書きは `crates/kura-core/src/edit/save_tests.rs`（S1〜S9・S14・S15・S17）、段 3 の GC と
ゴミ箱を空にする処理は `crates/kura-core/src/edit/gc_tests.rs`（S10〜S13・S16。本当の保存のあとに本物の GC のジョブを動かし、時計と
バックアップの一覧はテストが決める）。S14 の取り込み・
ダウンロードの重複の判定は `import/job.rs` の `duplicate_of_original_or_released_version_is_owned`・`download/register.rs` の
`download_duplicate_of_original_or_released_version_is_owned` も、S16 の DB の側は `items.rs` の
`emptying_the_trash_releases_versions_and_anchors_of_edited_items`。段 2 のテストでバージョンのファイルを消していた補助（`simulate_gc`）は、
段 3 で本物の GC（`gc_version`：8 日進めた時計で GC のジョブを動かす）に置き換えた。GC のほかの確認：7 日とバックアップの条件の境界
（`gc_waits_seven_days_and_for_backups_made_before_the_replacement`）、共有しているバージョンも照合してから released
（`gc_verifies_shared_versions_before_releasing_them`）、共有相手をゴミ箱から消しても照合していないバージョンのファイルは消えない（照合が
一致すれば作り直せ、合わなければ kept で残って使い直せる。`shared_versions_survive_their_partner_unless_verified`）、OS のデコーダを
呼ばず次回へ回して期限を過ぎた削除待ちに数える（`gc_never_calls_the_os_decoder`）、参照されないアンカーの片付けと、その途中の
強制終了（`gc_sweeps_unreferenced_anchors`）、部品の片付け（`gc_sweeps_orphaned_parts_and_keeps_roots_of_unfinished_or_recent_saves`・
`a_save_that_ends_without_a_version_marks_its_parts_for_gc`・`the_parts_mark_outlives_failed_saves_until_their_roots_expire`・
`canceling_an_idle_save_marks_its_parts`、`gc.rs` の `sweep_parts_keeps_reachable_parts_and_removes_orphans`・
`the_parts_mark_makes_gc_due_until_swept`）、一時停止・再開・中止（`gc_pauses_resumes_from_its_cursor_and_cancels`）、開いたあと・
バックアップの 1 時間ごとの確認のあとに候補があるときだけ投入する（`library/session.rs` の `gc_is_queued_on_open_only_when_due`・
`gc_is_queued_after_the_hourly_backup_check`、`library/backup.rs` の `scheduler_calls_on_check_after_each_check`）。ほかに、バージョンに戻す先の確認
（`revert_targets_are_checked_before_queueing`）、作り直しが記録と合わなければ何も変えない（`revert_rebuild_that_does_not_match_the_record_is_refused`）、
戻す先が別のアイテムの今と同じなら Conflict（`revert_to_contents_another_item_holds_is_a_conflict`）、アンカーが壊れていれば元で読み直す
（`revert_falls_back_to_the_original_when_the_anchor_is_broken`）、保存の上書き・別名でもアンカーが壊れている・ないなら元で読み直す
（`saving_with_a_broken_or_missing_anchor_reads_the_original_again`）、描いている間にアンカーが片付けられた保存は Conflict
（`anchor_swept_while_saving_is_a_conflict`）、作り直しで記録のエンコーダがなければ現在のセットで書く
（`revert_rebuild_without_the_recorded_encoder_uses_the_current_one`）、置いたあと・コミットの前にゴミ箱に入れられたら置いたファイルと予告が
片付く（`trashed_between_placement_and_commit_cleans_up_placed_files`）、書いたところで中止・一時停止すると何も残らず、一時停止は続けると
保存する（`cancel_or_pause_after_writing_leaves_nothing`。上書きと作り直し）、作り直しを 4 段で強制終了しても戻せる
（`revert_rebuild_crash_at_each_stage_recovers`）。本当に落とす試験は `kura-devtools edit crash-loop`（architecture.md §13）。
どの S のテストも終わりに、整合性（DB にないファイル・ファイルのない台帳の行・参照されない台帳の行）が 0、予告が空、staging が空、
バージョンの不変条件（`edit::versions::check_invariants`）が空、保存・GC のジョブが動いていないことを確認する（`assert_consistent`）。

| ID | 条件 | 期待 | テスト |
|---|---|---|---|
| S1 | 上書き | アイテム ID・タグ・フォルダ・ユニット・プレイリスト・再生の記録は同じ。hash が変わり、サムネイル・解析は作り直しを待つ。バージョン 0（元）とバージョン 1 ができる | `s1_overwrite_keeps_identity_and_adds_versions_0_and_1` |
| S2 | 2 回上書き | バージョン 1 のファイルは削除待ち、元は保持 | `s2_second_overwrite_waits_version_1_and_holds_original` |
| S3 | 元に戻す | 今が元とバイト単位で同じ。戻したバージョンが足され、前の今は削除待ち（今がバージョン 1 以降のとき。最初の保存の前の今は元そのもので、バージョン 0 が保持する） | `s3_revert_to_original_restores_bytes`（アイテムの列・codec_info がバージョン 0 のものに戻り、所属・表示名は変わらない） |
| S4 | 途中のバージョンに戻す | 猶予中ならそのファイルを使い直す。消えたあとは文書から作り直し、値のダイジェストが記録と一致する | `s4_revert_reuses_waiting_file`（ファイルを足さず、もう一度戻すと unchanged）・`s4_revert_rebuilds_after_gc`（記録のエンコーダで同じバイト列） |
| S5 | 別名で保存 | 新しいアイテムと来歴ができ、元のアイテムは変わらない。新しいアイテムの元は元のアイテムの元で、タグ・フォルダ・評価・メモ・出どころ・クレジット（M15 段 1）をコピーし、素材の設定はコピーしない。結果が元のアイテムの元・今と同じなら、そのアイテムを示す | `s5_save_as_inherits_original_and_copies_metadata`・`s5_save_as_matching_original_points_to_it`・`save_as_matching_its_own_current_is_existing` |
| S6 | 開いたあとに別の保存で今が変わった | Conflict で何も変わらない | `s6_conflict_when_head_changed`・`s6_conflict_when_version_added_with_same_hash`・`saving_a_trashed_item_is_a_conflict` |
| S7 | 出力が別のアイテム（ゴミ箱のものを含む）の今と同じ | Conflict。files/ に孤立したファイルがない（別のアイテムの元と同じなら通して台帳の行を共有する） | `s7_conflict_with_other_current_including_trash`・`s7_overwrite_matching_other_original_shares_ledger_row` |
| S8 | PNG → WebP の上書き | ext・mime・台帳の拡張子が新しくなる。古い今は削除待ち（今がバージョン 1 以降のとき）。表示名・元のファイル名・素材の設定は変えない | `s8_png_to_webp_changes_ext_mime_and_ledger` |
| S9 | 描いたあと・予告のあと・置いたあと・コミットのあとで強制終了 | 開き直すと食い違い 0、バージョンは 1 つだけ、ジョブは done | `s9_crash_at_each_stage_recovers`（上書き・別名 × 4 段）・`s9_crash_while_making_an_anchor_recovers`（ダミーの HEIC の最初の保存で、出力とアンカーを予告して置く × 上書き・別名 × 4 段）・`a_save_that_crashed_while_decoding_fails_once`・`a_save_that_crashed_while_reading_the_header_fails_once`（見出しを読む前にフラグをコミットしている） |
| S10 | 7 日を過ぎたバージョンの GC | 照合が一致すれば台帳の行・ファイル・派生のファイルが消え、バージョンの記録は残る | `s10_gc_after_seven_days_removes_the_file_and_keeps_the_record`（7 日に満たなければ残す。消したあともバージョンに戻せば作り直せる） |
| S11 | GC の照合が合わない（ダミーのデコーダの組） | 残す（kept）。ファイルは残る | `s11_gc_keeps_a_version_whose_rebuild_does_not_match`（同じ識別子で別の値を読むデコーダ。記録のエンコーダがないバージョンは照合できないので waiting のまま次回へ。kept のファイルはバージョンに戻すときに使い直せる） |
| S12 | GC が作り直している間に、同じ内容が使われる（バージョンに戻すで使い直す・上書き（同じアイテムでも別のアイテムでも）が同じ内容を出す） | ファイルは消されない（台帳のゲートの中で再確認し、共有になったので released にするだけ）。同じ内容を取り込むと過去のバージョンの重複になり（S14）台帳の行を参照しないので、照合したとおり消す（孤立したファイル・ファイルのない行は残らない） | `s12_contents_used_while_gc_rebuilds_are_not_removed`（照合のあと・ゲートの前で止める割り込みで 3 とおり） |
| S13 | GC が台帳の行を解放したあと、ファイルを消す前に強制終了 | 開き直すと孤立したファイルが 0 | `s13_crash_after_releasing_the_ledger_row_leaves_no_orphan`（予告のあと・解放の前に落ちたときは、予告だけ消えてバージョンとファイルは削除待ちのまま） |
| S14 | 取り込んだファイルが元・消えた過去のバージョンと同じ | そのアイテムの重複になり、孤立したファイルがない | `s14_importing_saved_contents_is_a_duplicate`（本当の保存のあと） |
| S15 | HEIC の最初の保存 | アンカーが台帳に載り、OS のデコーダを外しても途中のバージョンを作り直せる | `s15_heic_first_save_makes_anchor_and_reads_it_afterwards`（前半：アンカーの行・台帳の行・ファイル・入力の `anchor_id`、2 回目はアンカーから読む）・`s15_rebuilds_from_the_anchor_without_the_os_decoder`（後半：デコーダを組から外し、バージョン 1 を GC してからバージョン 1 に戻すとアンカーから作り直せて照合が合う） |
| S16 | 編集したアイテムでゴミ箱を空にする | 元・猶予中のファイル・アンカーが消え、参照されない台帳の行が 0。別名で保存したアイテムが元・アンカーを共有していれば残る | `s16_emptying_the_trash_of_edited_items`（ダミーの HEIC で元・アンカー・猶予中のバージョン・今・下書きの文書の部品。別名の B が残れば元とアンカーは残る。台帳の行を解放したあと・ファイルを消す前に落ちても、開き直すと孤立したファイルは 0）・`emptying_the_trash_releases_versions_and_anchors_of_edited_items`（DB の側） |
| S17 | 下書きのある状態で強制終了 | 同じ文書から戻せる。土台が変わっていれば Conflict | `s17_draft_survives_crash_and_conflicts_when_base_changed`（開き直すと同じルートで fresh、保存で消える、間に別の上書きがあれば fresh が偽で保存は Conflict、保存を投入したあとの下書きは土台が付け替わる） |
| S18 | 音声の上書きをストリーミングで書く（M13 段 3。WAV の元はソース、FLAC の元は作業用の PCM から。出力は WAV・AIFF・FLAC・ogg・ダミーの AAC の m4a・ダミーの ffmpeg の mp3） | 今の経路（`render` → `encode_bytes`）とバイト列・書き出しの記録・値のダイジェスト・警告が同じ。作業用の PCM は残らない | `save_stream_tests::s18_streamed_audio_save_equals_the_whole_path`・`s18_streamed_eq_save_equals_the_whole_path`（イコライザ。M17 段 9）・`s18_streamed_dynamics_save_equals_the_whole_path`（ダイナミクス。M18 段 6） |
| S19 | Platform で読む音声（ダミーの Platform のデコーダ）の最初の保存 | 作業用のファイルをコピーしてアンカーに昇格する（`anchor::write` と同じバイト列）。OS のデコーダを外してもアンカーから作り直せる | `s19_platform_audio_first_save_promotes_the_work_file` |
| S20 | 窓が 2 つ以上ある音声（8 kHz で 1.1M・2.3M フレーム）の保存を、書いている途中（書く回の窓の合間。ogg は後ろ向きの回と前向きの回）・作業用の PCM を作る途中（ダミーの Platform のデコーダの中）・R2 の読み直しの途中・書き終えた位置で一時停止 → 再開・中止 | ジョブは Paused／Canceled（Failed ではない）で、止めた位置より先へ進まず、staging に .part は残らない。一時停止は作業用のファイルを残し（作る途中なら書きかけは残さない）、再開すると初めから書いて作り直さない（デコーダが読んだ数が 1 のまま）。中止は staging も作業用のファイルも残らない（一時停止のまま中止しても消す） | `s20_long_audio_pause_restarts_and_reuses_the_work_file`・`paused_then_canceled_save_removes_the_work_file`・`paused_save_keeps_the_work_file_shared_with_the_editor` |
| S21 | エディタの入力を貸して保存 | 元を読み直さない（デコーダが読んだ数が増えない）。結果は貸さないときと同じ。照合していない貸しものの値が記録と違えば使わない | `s21_lent_input_is_not_read_again`・`unverified_lent_input_that_does_not_match_is_not_used` |
| S22 | mp3 の元を元の形式のままで保存、ffmpeg なし | `save_format` が `Unavailable{fallback: "ogg"}`（エディタの保存は `FormatUnavailable` で投入しない。format に ogg を渡せば投入できる。バージョンに戻すは確認しない。確認するのは今のコーデックセット）。投入したあとにライターが消えたら、ジョブが `Unsupported`（何も変えない。ogg を選び直せば保存できる） | `s22_mp3_without_ffmpeg_needs_another_format`・`s22_editor_save_refuses_mp3_without_ffmpeg`・`editor_save_checks_the_current_codecs` |
| S23 | ストリーミングで書いた音声のバージョンに戻す・GC の照合 | 流して作り直した値が記録と同じなら一致・released、バージョンに戻すと同じバイト列。値のダイジェストの記録と違えば kept | `s23_streamed_rebuild_verifies_audio_versions` |
| S24 | 音声のエディタが貸した入力で保存（M13 段 4。事実の行のある WAV の直接読み・直接読めない形式の作業用のファイル・再現しないリーダーの作業用のファイル。S21 をエディタの経路で） | 元を読み直さない（ソースから読んだチャンク・デコードが増えず、照合の回もない。保存は貸した入力を通る）。結果は貸さないとき（引き上げてから保存）とバイト単位で同じ。再現しないリーダーは 1 回目に作業用のファイルをアンカーに昇格し（`created`。内容は作業用のファイルとバイト単位で同じ）、開いたまま 2 回目は昇格しない（`used`）。保存が借りたあとにエディタを閉じても、作業用のファイルは保存の間は残り、保存は書き終える。閉じると貸し出しが消え、作業用のファイルは利用側がなくなれば消える。アンカーから遅延で開いた入力は照合していないフラグで貸し、記録の分からない WAV・丸ごと読んだ入力は貸さない。保存は貸したソースの LRU をその上限で数える | `edit/editor/audio/lend_tests.rs` の `s24_lent_wav_is_not_read_again`・`s24_lent_wav_of_many_chunks_is_not_read_again`・`s24_lent_work_file_is_not_decoded_again`・`s24_lent_unreproducible_work_file_is_promoted_once`・`s24_closing_the_editor_mid_save_keeps_the_lent_work_file`・`only_lazy_inputs_with_a_known_reading_are_lent`・`lent_source_lru_is_counted_at_its_cap` |
| S25 | 固定の素材（`InputRole::Fixed`）を含む文書の上書き・別名保存・GC 後のバージョンの復元・4 段強制終了復帰（M20 段 7） | 複数入力の合成出力がエンジン直描きとバイト一致し、`item_version_inputs` に `role = 'fixed'`・非 NULL `blob_id` が記録される。元の固定素材アイテムをゴミ箱から空にしてもブロブは残り、バージョン 1 の GC 後にバージョン 1 へ戻すと固定素材から再構築できる。別名保存の `Tx1::Existing` で `edit_job_blobs` が解放され直後の強制終了でも冪等復帰する。4 段強制終了（`AfterRender`・`AfterAnnounce`・`AfterPlace`・`AfterCommit`）後も食い違い 0・孤立ブロブ 0 で復帰する | `edit/fixed_tests.rs` の `s25_fixed_input_overwrite_save_as_and_revert_after_gc`・`s25_crash_at_each_stage_with_fixed_inputs_and_anchor_recovers`・`kura-devtools edit crash-loop --fixed` |
| S26 | 固定素材ブロブの 3 系統参照保護（バージョン `item_version_inputs.blob_id`・下書き `edit_draft_blobs`・保存ジョブ `edit_job_blobs`）と全参照消滅経路での厳密解放（M20 段 7） | 元の固定素材アイテムをゴミ箱から空にしても、バージョン・下書き・待機中／7 日以内（または最古バックアップ以前）失敗ジョブのいずれかが参照していればブロブが保護され（`gc::SHARED` も 6 系統で保護）、最後の参照が消える全経路（ゴミ箱空にし・下書き更新での外し・下書き破棄・保存／別名保存／バージョンの復元の `edit_job_blobs`／`settle_after_save` 掃除・`Tx1::Existing`・期限経過失敗ジョブの GC `sweep_job_blobs`）でブロブと実ファイルが漏れなく解放され `integrity` `unreferenced == 0`。期限後 GC 済みの失敗保存ジョブの再試行（`EditHandler::check_retry`）も、生存ブロブなら `edit_job_blobs` を再登録し、消失済みなら `NotFound` で安全拒否する | `edit/fixed_tests.rs` の `s26_fixed_asset_protection_and_exact_gc_across_all_drop_paths`・`s26_save_as_and_settle_after_save_release_fixed_blobs_and_existing_crash_idempotent`・`s26_gc_job_blobs_respects_oldest_backup_cutoff_and_check_retry_restores_protection` |
| S27 | `Fixed` 入力のアンカー作成・OS デコーダなし再構築・退役画像デコーダ移行（`edit::retire`）・不変条件・保存段 6 TOCTOU（M20 段 7）・同じ元 × 読み方の設定の入力が複数ある文書 | 再現しない Platform デコーダ（偽 HEIC）の `Fixed` 入力にもアンカーが作られ、元アイテム削除＋OS デコーダ除去＋GC 後でもアンカーからバージョンの復元できる。`edit::retire` が `role = 'fixed'` の画像入力を `blob_id` 解決で PNG アンカーへ移せる。`versions::check_invariants` が `fixed` の `blob_id` NULL やハッシュ不一致を検出し、保存描画中に `Fixed` ブロブまたは `Fixed` アンカーが消えれば段 6 で `Conflict` となり孤立ファイル 0。読むたびに値の変わるデコーダで同じ元の入力が複数ある文書を保存しても、どの入力の記録も 1 つのアンカーの値と一致し、デコーダなしで GC の照合とバージョンの復元が通る | `edit/fixed_tests.rs` の `s27_fixed_anchors_retire_invariants_and_toctou`・`s27_inputs_with_the_same_source_share_one_read_and_anchor` |
| S28 | 固定素材ブロブ単独残存時の同ハッシュ・別拡張子再取り込み整合と、`Recipe` の `Fixed` 拒否維持（M20 段 7） | 元アイテム完全削除後に `Fixed` 参照で台帳に `.jpg` として残る内容へ同ハッシュ `.jpeg` を `start_import` で再取り込みすると、台帳の `.jpg` を保って新規アイテム作成され余分な `.jpeg` が残らない。`Recipe::new`・`Recipe::from_doc`・`Engine::load_recipe` はすべて `InputRole::Fixed` を拒否し続ける | `edit/fixed_tests.rs` の `s28_reimport_same_hash_different_ext_and_recipe_rejects_fixed` |
| S29 | エディタの固定素材プール（`editor::add_fixed_input` / `add_fixed_item` / `prune_fixed_pool`）の一貫動作（M20 段 7） | 広色域 Display P3 固定素材追加で既定作業色空間が 1 Undo 単位で `Srgb → DisplayP3` へ自動昇格し（再追加 noop では昇格せず、明示 `Srgb` 保存後の再オープンでは自動昇格を抑制）、`layer.blend`・`render`・`histogram`・`compare_view`・Undo/Redo（履歴全体保護により `prune_fixed_pool` が Undo/Redo 先の固定素材を捨てず履歴外で解放）・予算超過 `TooLarge`／一時不足 `Busy` 判定・音声セッション拒否・自動下書き保存・閉鎖時の予算 0 回収・下書き再開・上書き保存・バージョンの復元まで一貫して通り、全終了時に `unreferenced == 0` | `edit/fixed_tests.rs` の `s29_editor_fixed_pool_end_to_end`・`s29_editor_fixed_pool_undo_prune_color_space_budget_and_audio_guards`・`edit/editor/mod.rs` の `register_fixed_external_distinguishes_too_large_and_busy_and_rolls_back` |

### 14.2 一括加工（M14 段 4〜6。`kura-core/src/edit/batch.rs` と `batch/`。表は docs/data-model.md §4「一括加工（M14）」、ADR-190・192〜197）

1 本の一括のジョブ（`JobKind::Batch`。同時に 1 本。保存のジョブに譲り、解析・GC は一括に譲る）で、選んだアイテムに 1 つのレシピを
1 件ずつ適用する。キューに追加する API（`edit::batch::start_batch`）は、レシピの文書のルートと結び付けを入力にコピーし（レシピをあとで消す・修正しても、
動いている一括はコピーで続く。GC の部品の片付けは、終わっていない・7 日以内に失敗・中止した一括のコピーをルートに数える）、同じ
トランザクションで対象の行（`batch_items`。選んだ順。ないアイテムは入れない）を pending で入れる。読んだレシピは、投入する
トランザクションの中で変わっていない（名前・種類・文書のルート・結び付けが同じ）ことを照合し、変わっていれば Conflict（消えていれば
NotFound）で投入しない（コピーが古い結び付けと新しい文書の組にならない）。エディタで開いているアイテムは投入時点でスキップする（Open。
エディタのストアのロックを持ったまま読んで行を入れ、エディタは置いたあとに待っている保存・一括を再確認するので、開く途中と重なって
も「開いているのに pending」にならない）。一括で待っている（pending の行のある）アイテムは、一括が済むまでエディタで開かず
（`SavePending`）、保存も投入しない（Busy）。ただし N → 1 は元を読むだけなので数えない（下の「N → 1」）。

| 段 | すること |
|---|---|
| 0 | 前回 OS のデコーダで読んでいる途中で落ちた行（`decoding = 1`）は failed（Crashed）にする（同じファイルで落ち続けない）。pending の行を順に取る |
| 1 スキップする | ゴミ箱・画像と音声でない・エディタで開いている・前の保存が終わっていない・上書きで保存していない下書きがある（含める指定がなければ。ADR-190 (8)）は skipped と理由 |
| 2 末尾に連結する | ヘッドの文書（バージョンがなければ空の文書）にレシピをつなぎ、素材の設定（格子・ピボット・試聴のループ・コマの時間）と秒で結び付ける（§4.3。一括のプールで）。結び付けがあるときだけ、保存が読むのと同じ入力の形を読む：アンカーがあればアンカーの見出し（読めなければ元から）、なければ元を段の順に（保存と同じ段。段ごとにその段で形の読み取りに必要な量を予算から確保し、OS の段なら読む間だけ行のフラグを置く）。終わりからの秒で、見出しの長さが上限しか分からない形式（MP3・AAC）は、形を読めた段でストリーミングで数えた長さで結び付ける（エディタがデコードした値の長さと同じ。その 1 件は元を 2 回読む）。値がない・前の編集操作が座標を変える・音声でない・範囲の外・前の部分を推論できないなど、このアイテムに適用できない編集操作は skipped（NotApplicable）。レシピの側のエラー（大きすぎる・ノードの ID を使い切る）は CoreError の code で failed。土台は処理するときのヘッド |
| 3 準備 | k 本のワーカー（一括のプールのスレッドの数）が並べて、保存の段 1〜5（§14）を行う。文書は DB に置かず、部品はトランザクション 2 でバージョンと一緒に置く。書きかけの名前は `edit-<ジョブ>-<順>-…`。ライターのない形式（SVG・aseprite・ffmpeg のない MP3・HEIC など。`CoreError::Unwritable`）は、上書きなら skipped（FormatUnavailable）、別名なら代わりの形式（画像は PNG、音声は Ogg Vorbis か WAV）で書く（ADR-190 (6)）。元をどの段も読めない・壊れているときは代わりの形式に替えず failed（code は Unsupported・Invalid など）。描けない（レシピの編集操作がアイテムの種類・形に合わない。`CoreError::Unfit`）なら skipped（NotApplicable）。準備の途中で土台が変わった（ゴミ箱に入れられたのを含む）なら、ヘッドを読み直して 1 回だけやり直す（ゴミ箱なら Trashed）。ワーカーの 1 件の panic は、その行を failed（Internal）にして先へ進む |
| 4 コミット | ジョブのスレッドで直列に、まとまりごと：書き終えたものが 32 件か 1 秒たまったら、区切りの同期を 1 回取ってから、1 件ずつ保存の段階 6〜8 を行う。トランザクション 2 の中で行を saved・unchanged にし、バージョン（一括のバージョンは `job_id` が空）・別名で作ったアイテム・土台・時刻を書く。同じ内容のアイテムがあれば existing（別名は作らず、上書きは出力が別のアイテムの今と同じならバージョンを足さない。土台の競合とは数えずやり直さない。エディタの上書きは Conflict のまま）。土台の競合は 1 回だけヘッドを読み直してやり直し、だめなら skipped（Conflict）。ほかのエラーは failed。まとまりごとに後のジョブ（サムネイル・解析・プロキシ）を投入する |
| 5 終わり | GC の候補があれば投入する。結果は状態ごとの件数 `{"v":1,"counts":{…}}` |

- **耐久**（ADR-190 (2)・ADR-193）：1 件ずつのファイルは安い同期（macOS は fsync。`Durability::sync_file`）で置き、まとまりのコミットの
  前に区切りの同期（macOS は F_FULLFSYNC。`Durability::barrier`）を 1 回取る。区切りのあとにコミットするので、DB が永続になって
  いない内容を指すことはない。DB は `synchronous = NORMAL` なので、電源断で最後のコミットを失うことはあり、その行は pending に
  戻ってやり直す（バージョンと行は同じトランザクションなので二重にならない）。残りうるのは「DB にないファイル」だけ（保存と同じ）。
- **止め方**：一時停止・譲るは、新しく配らず、書き終えたものをコミットしてから止まる（準備の途中のものは落とし、行は pending の
  まま。譲るときは 1 件の実行コンテキストの止める指示を一時停止と同じにして止める。再開は pending の行から）。止める指示はループの回ごとに
  読み直し、中止は一時停止・譲るに、一時停止は譲るより優先される（譲ると決めたあとの中止・一時停止も落とさない。ジョブの管理も、譲って
  戻るときに受けた指示を読む。architecture.md §4「譲る」）。中止は見たときにすぐ残りの pending の行を canceled にし（まとまりの
  コミットの途中なら残りをコミットしない）、書き終えたものは落とす。済んだ行は残す。待ちのまま中止しても同じで、一時停止・譲るで
  残した作業用の PCM も捨てる（保存のジョブの M13 段 3 の直しと同じ）。中止を書いたあとに落ちて開き直すと、行に canceled が
  あれば残りを適用せずに中止で終える。強制終了は、開く順の staging の掃除と予告の照合のあと、pending の行から続ける。
- **読む前のフラグ**：OS のデコーダを通りうる読みは、形を読む間と値を読む間に行の `decoding` を立て、間の予算の確保を待つ間は
  外す（k 本が予算を待つ間に別の 1 本が落ちても、待っていただけの行を Crashed にしない。保存のジョブも同じ）。
- **予算と空き**：書き出したバイト列は書いて手放すまで予算を返さない（見積もりが数えている）。作業用の PCM の空きの確認は、
  書いている途中のほかの作業用の PCM の部分を足して見る（k 本が並べて書いても空きを超えない）。
- **バージョンの記録**：一括で足したバージョンの記録（`VersionRecord::batch`）に、一括のジョブ・レシピ（名前と文書のルート）・結び付けで読んだ値
  （`recipe::bound_json`）を残す（バージョンの文書は具体的な値だけ。ADR-190 (3)）。
- **受け入れテスト**（`kura-core/src/edit/batch_tests.rs`）：B1 上書きが 1 件ずつの保存と同じバイト列（バージョンの job_id は空・行がバージョンを指す・
  記録に出どころ・区切りの同期は件数より少ない）、B2 別名（「{名前} のコピー」・表示名と語幹が同じ・元は変えない）、B3 n 件
  コミットしたあとの強制終了（予告のあと・置いたあと・コミットのあと）から開き直すと、どのアイテムも一括のバージョンはちょうど 1 つ
  （別名ならどの元にもコピーはちょうど 1 つ）、B4 動いている一括の一時停止（書き終えたものはコミット・残りは pending でバージョンはない・
  再開すると残りだけ）と待ちのままの一時停止、B5 動いている一括の中止（中止の前にコミットした行は残り、残りは canceled でバージョンは
  ない）・待ちのままの中止・中止を書いたあとに落ちても中止のまま、B6 スキップする規則（ゴミ箱・前の保存・下書き（含めれば適用する）・
  上書きで書けない形式（ダミーの HEIC・SVG。別名なら PNG）・元を読めない（MP3 の内容が Layer II）なら failed・画像のレシピを音声に
  適用すると NotApplicable）、B7 準備してからコミットするまでにヘッドが変われば 1 回だけ読み直してやり直し（変わり続ければ
  skipped（Conflict））・準備の途中でゴミ箱に入れられたら Trashed、B8 編集済みの文書の末尾に連結する、B9 素材の設定から結び付ける（ないアイテムは
  skipped・結び付けた値が出力に効く・MP3 の終わりからの秒はデコードした長さで）、B10 区切りの同期はまとまりのコミットの前に取り、
  1 回の区切りでコミットするのは 32 件まで、B11 OS のデコーダで読む間は行のフラグが立ち、読む途中で落ちた行は 1 回だけ failed
  （Crashed）、B12 一括で待っているアイテムはエディタで開かず（SavePending）保存も投入しない（Busy）、B13 保存のジョブに譲って
  残りから続ける（どの行もちょうど 1 回）・譲ると同時の中止は中止が優先される、B14 動いている一括のレシピの文書は GC が残す、B15 音声を
  ストリーミングで書く。ほかに、上書きの出力が別のアイテムの今と同じなら existing、ワーカーの 1 件の panic はその行だけ failed（Internal）、
  投入するトランザクションの中でレシピの変わり目を見つける。本当に落とす試験は `kura-devtools edit crash-loop --batch N [--save-as]`
  （architecture.md §13）。SVG を別のプロセスのワーカーで読むアプリのコーデックセットは、保存・解析と同じ組を使う（ワーカーの試験は
  `kura-core/tests/svg_worker.rs`）。
- **やり直す**（M14 段 5。ADR-195）：キューに追加する API はレシピの出どころに、レシピの表のほか一括のジョブ（`RecipeSource::Job`）も取る。
  その一括を投入時のコピー（文書のルート・名前・結び付け）で適用するので、レシピをあとで直した・消しても同じ結果になる（結果の
  シートの［やり直す］）。投入するトランザクションの中でコピーの文書のルートがまだあることを照合する（終わった一括のコピーは GC のルートで
  ないので、レシピを消したあとは片付けられうる。なければ NotFound）。元に戻した一括のコピーはない（Invalid）。
- **事前チェック**（M14 段 5。`edit::batch::precheck`。ADR-195・196）：適用するシートが投入前に出す見込み。描かない。ライブラリに
  ないアイテムは確認せずに別に返す（一括も行を入れない。どれもなければ Invalid）。アイテムごとに、一括の 1 件と同じ順に確認する：
  段 1 のスキップする規則（同じ関数）→ 結び付けがなければ、ヘッドの文書にレシピを末尾に連結し、形を読む前に出力の形式と種類を照合する（保存の
  段 0：「元と同じ」は元の形式。種類を変える形式は NotApplicable、未知の形式は上書きなら FormatUnavailable）→ 保存が読むのと
  同じ入力の形（アンカーの見出しか、元を段の順に。読む前のフラグは置かない）→ 結び付けがあれば、ここで末尾に連結して結び付ける → compile
  （描けない編集操作は NotApplicable）とライター（なければ上書きは FormatUnavailable、別名は代わりの形式の群）→ メモリの見積もり（保存と
  同じ式：ストリーミングで書く音声はソースの LRU と、再現しない読みでアンカーがなければ昇格の照合の量、ほかはアンカーかデコーダのリーダーで、
  再現しない形式でアンカーがなければアンカーを作成に必要な量も。予算の全体を超えれば failed（TooLarge）の見込み）。見出しの読み取りに必要な量は対話の
  枠で待たずに確保し、今は空いていなければ「確認しきれなかった」（Busy。適用する件数に含める）、予算の全体を超えるなら failed
  （TooLarge）。終わりからの秒で長さが見出しで決まらない音声（MP3・AAC）は、見出しの上限の長さで結び付けて形式・ライター・
  失うもの・見積もりを確認し、「確認しきれなかった」（NoLength。結び付けた値と長さは適用するときにストリーミングで数えて決まる）にも入れる。
  1 件の panic はその 1 件の failed（Internal）の見込みにする。ジョブにはせず（利用者がその場で待つ確認）、一括のプールのスレッドの
  数だけ並べ、進みを 1 件ごとに呼び出し側へ返し、中止のフラグで止める（Canceled）。結果は群にまとめてアイテムは ID の列だけ：適用する見込み・
  スキップする／失敗する見込み（状態・code・言葉ごと。一括の行と同じ言葉）・確認しきれなかったもの・出力の形式ごと（代わりの形式か・
  元の形 → 出力の形の例 3 件・今の大きさや長さから変わる件数）・失うもの・編集済みの文書の末尾に連結するもの・ディスクの目安・メモリの見積もりの
  最大・結び付けで読む値の例 3 件・レシピの旧バージョンのフラグ・ライブラリにないアイテム。
  - 失うもの（ライターの `MetaCaps` と出力の形・アイテムの事実で。描かないので「ありうる」もの）：非可逆（`lossless` が偽）、
    透明（透明を持てる画素の形式とパレット（Indexed8）を `alpha` が None の形式に。透明な画素・色があればライターが拒否し、その
    アイテムは失敗する：JPEG）、半透明（透明を持てる画素の形式を `alpha` が Binary の形式に。GIF。パレットは言わない）、16 ビット
    （`high_bit_depth` が偽）、色の数（`max_colors` があり、パレットでない出力）、ループ点（ファイルのループ点（解析の事実
    `media_facts.has_loop`。解析していなければ言わない）のある音声を `loop_points` がダミーの形式に）、素材の設定（上書きで今の大きさ・
    長さから変わり、格子・ピボット・試聴のループの設定がある。長さが上限しか分からない音声は元の見出しの長さと比べる。設定は
    変えない。別名は設定をコピーしないので出さない）。
  - ディスクの目安：新しいファイルは、元のファイルの大きさを値の大きさ（画素数 × 画素のバイト数・長さ × チャンネル）の比で伸ばした
    もの（形式による圧縮の違いは見ない。形を読めなかったものは元の大きさ）。上書きは、バージョン 1 以上の今のファイルが置き換わって
    7 日残してから片付ける部分も出す（元はいつも残すので数えない）。
- **結果**（M14 段 5。`edit::batch::result`・`rows`）：結果のシートが出す、向き（上書き・別名・元に戻す）・レシピの名前（コピー）・
  状態・件数・状態と理由ごとの群（適用した → 変わらない → 同じ内容 → スキップした → 失敗 → 中止 → 待ちの順。アイテムは ID の列）・
  別名で作ったアイテム・この一括処理を元に戻した一括・元に戻せる件数（終わった一括の、バージョンを足して、まだ戻していない行。元に戻す一括
  そのもの・終わっていない一括・戻す一括が終わっていないときは 0）と、表示範囲だけの 1 件ずつの行（状態・理由で絞る）。
- **元に戻す**（M14 段 5。`edit::batch::undo`。ADR-190 (7)・ADR-195）：一括 `of` を戻す一括のジョブ（同じ `batch` の種類で、
  入力の向きは `undo`。レシピを持たない）。行は、元の一括でバージョンを足した行（saved・unchanged）の順で、上書きならそのアイテム、
  別名なら作ったアイテム（消えたものは除く）。前に戻した一括で saved・unchanged になったものは入れない。投入するのは元の一括が終わって
  から（待ち・動いている・一時停止は Busy）、同じ一括を戻す一括が終わっていなければ Busy、戻す一括そのものは戻さない（Invalid）、
  戻すものがなければ Invalid。1 件ずつ：
  - スキップする規則は段 1 と同じで、保存していない下書きのあるアイテムはいつもスキップする（下書きの土台を通知なしに古くしない）。ヘッドのバージョンが
    一括のバージョンでなければ（そのあと保存した・バージョンに戻した・別の一括を適用した）skipped（Changed）。
  - 上書き：一括処理の前のバージョン（元の行の `base_version`）へ戻す（「バージョンに戻す」と同じ `Saver::revert_reuse`。バージョン kind = revert）。前のバージョンの
    ファイルが台帳にあれば、ワーカーが止める指示を見てから台帳のゲートを持ってそのまま 1 つのトランザクションでコミットする（ファイルを
    書かないので区切りの同期は要らない）。なければバージョンの文書と入力の記録から作り直し（`prepare_rebuild`）、まとまりでコミットする。
    戻した結果が今と同じ内容なら unchanged。
  - 別名：作ったアイテムをゴミ箱へ入れる（ヘッドが変わっていないことを同じトランザクションで照合し、行を saved にする。ゴミ箱から
    戻せる）。
  - 止め方・中止・強制終了は一括と同じ（行とバージョン・ゴミ箱が同じトランザクションなので、どの行もちょうど 1 回）。作り直しを一時停止・
    譲るで止めたときは、戻す先のバージョンの入力の記録の読み方で作業用の PCM のキーを返し、待ち・一時停止のまま中止したら捨てる。
  - やり直し（`job_retry`）も投入するときと同じ規則で拒否する（`JobHandler::check_retry`）：元に戻す一括は、元の一括が終わっていて、同じ
    一括を戻すほかの一括がすべて終わっているときだけ。ふつうの一括は、それを戻す一括がすべて終わっているときだけ。違えば Busy で、
    状態は戻さない。
- **N → 1**（M14 段 6。`edit::batch::merge`。ADR-197）：選んだアイテムから 1 枚のスプライトシート（新しいアイテム）を作る一括の
  ジョブ（同じ `batch` の種類で、入力の向きは `merge { name, sheet }`。レシピを持たない）。行は選んだアイテム（並べる順。画面が選んだ順・
  名前順・一覧の並びを選んで渡す）。ワーカーに配らず、1 本の単位として：
  1. スキップする（skipped）：ゴミ箱・画像でない（Kind。言葉は「{種類} はスプライトシートにできません」）・前の保存が終わっていない。元を
     読むだけなので、エディタで開いている・下書きのあるアイテムはスキップしない（今の内容で作る）。前回 OS のデコーダで読む途中で落ちた
     行は failed（Crashed）。シートの引数が範囲の外なら投入前に Invalid。
  2. 今の内容の形を段の順に読み（一括の枠で段ごとに予算、OS の段なら行のフラグ）、選択の形とシートの文書で計画し、メモリ（計画の
     見積もり ＋ 読んだ値の和 ＋ 読む作業の最大（ファイル全体を読むデコーダはファイルの長さも））を一括の枠で確保する。読めない元は
     failed、シートにならない（Unfit。code Invalid）・予算の全体を超える（TooLarge）なら、読めたどの行も同じ理由で failed（1 つの
     トランザクションで。一部だけ残して作り直さない）。
  3. 今の内容を読み（OS の段なら行のフラグ）、選択の値にしてシートを描き、PNG に書いて staging に置く（fsync と区切りの同期）。読んだ
     値は予算を返す前に落とす。書きかけは、置けなかったどの経路でも消す。
  4. 予告 → 置く → トランザクション 2：新しいアイテム（名前は名前の型の `{名前}` に最初の元の表示名。既定は「{名前} のシート」。
     ファイル名の語幹も同じ。バージョンの行は持たない）・来歴 `item_sources`（選んだ順に元・ヘッドのバージョン・読んだ内容・フレームの数）・素材の設定の
     格子（セル＝選択のキャンバス、間隔、コマの数＝フレームの数。利用者の決定 4）・並べた行（saved と out_item_id）を 1 つの
     トランザクションで書く（落ちたら pending の行から作り直す。どの行もちょうど 1 回）。同じ内容のアイテムがあれば作らずに existing
     （行はそのアイテムを指す）。タグ・フォルダはコピーしない。後のジョブ（サムネイル・解析）を投入する。
  - 止め方：一時停止・譲るは読む・確保を待つ・描く・書く途中でも止め（譲る指示は監視のスレッドが 50 ms ごとに読み、1 件の実行コンテキストの
    止める指示に一時停止として見せる。行は pending のまま。再開で読み直す）、描き終えて staging に置いたあとは譲らずにコミットまで
    進める（中止・一時停止だけ止める）。中止は残りの行を canceled にして作らない（中止を書いたあとは予告のトランザクションが作らない
    ことを照合する）。
  - 終わりの言葉と結果（`made`・`existing`・`warnings`）は行から読む（コミットのあとに落ちて開き直しても「作りました」）。
  - N → 1 の pending の行は、並べる元のエディタで開く・保存するのを止めない（`pending_batch` が数えない。元を読むだけで、読むのは
    処理するときの今。来歴に読んだバージョンと内容が残る。段 6 の検証のあとの利用者の決定。ADR-198）。
  - 事前チェック（`precheck_merge`）：元ごとに同じスキップする規則と形の読み（対話の枠。空いていなければ Busy で並べる側）、形を読めた
    ものでシートを計画し（シートの大きさ・セル・フレームの数・実際に 1 行に並ぶ数 `sheet`、メモリ、ディスクの目安＝元の大きさの和を
    値の比で伸ばしたもの）、シートにならない・予算を超えるなら一括と同じ理由で失敗の見込み。ICC は読まないと分からないので見込みに
    出さない（警告はジョブの結果に残る）。
  - 元に戻す：作ったシートが未編集（バージョンの行がない）ならゴミ箱へ（別名と同じトランザクション）、保存したなら Changed。
- **段 5 の受け入れテスト**（`batch_tests.rs`）：C1 事前チェックの見込みは同じ要求で適用した行と同じ（状態・code・言葉。適用する・
  ゴミ箱・下書き・上書きで書けない SVG・別名なら PNG の代わり・画像のレシピを音声に・元を読めない MP3（Layer II）・音声のレシピを
  画像に・種類を変える形式は元を読む前に NotApplicable。ライブラリにない ID は別に返す）、C2 出力の形（24×20 → 96×80）・失うもの
  （JPEG の非可逆と透明・上書きの素材の設定）・編集済み・ディスクの目安（元の大きさ × 16、置き換わる今のファイル）・メモリ、透明の
  ある画像とパレットの透明は JPEG に書けずに失敗する、C3 結び付けの値のないアイテムは一括と同じ言葉でスキップする見込み・読む値の例・MP3 の
  終わりからの秒は NoLength で適用する側（出力が「元と同じ」の MP3 でライターがなければ、上書きは FormatUnavailable、別名は Ogg
  Vorbis。どちらも行と同じ）、C4 始める前・途中の中止（途中で止まる）・空の名前の型・元に戻した一括のコピーは Invalid、C5 やり直すは
  レシピを消したあともコピーで適用する、U1 上書きを戻す（一括処理の前のバージョン 0・バージョン 1 へ。Changed・Draft・戻し終えたものは次に入らない・戻す
  一括は戻せない）、U2 別名を戻す（未編集のコピーはゴミ箱へ、保存したものは Changed、元は変えない）、U3 終わる前は Busy、U4 戻す先の
  ファイルが GC で消えていれば作り直す（同じバイト列）、U5 動いている戻す一括の一時停止・再開と中止（どの行もちょうど 1 回）、U6 作り
  直しの一時停止は作業用の PCM を残し、中止で捨てる、U7 作り直しの経路の強制終了（予告のあと・置いたあと・コミットのあと）から開き
  直すと残りから続く、U8 戻す一括が終わっていなければ新しく戻す・やり直すは Busy（拒否したら状態を戻さない）、R1 結果の群の並びと
  行の絞り込み。precheck.rs の単体試験：値の比・ライターの保存できるものと失うもの。src-tauri の `commands::batch`：先に届いた中止を
  保持する。
- **段 6 の受け入れテスト**（`batch_tests.rs` の M1〜M4、`selection.rs` の単体試験）：M1 選んだ順にシートを作る（大きさの違う画像は
  中央、アニメは全フレーム、音声・ゴミ箱はスキップする。PNG・バージョンの行なし・名前・来歴・格子の設定。内容はエンジンで直に描いたものと同じ
  バイト列。事前チェックの見込みは行と同じで、シートの大きさも同じ）、M2 作る途中の強制終了（予告のあと・置いたあと・コミットの
  あと）から開き直してもシートはちょうど 1 枚、M3 元に戻すとシートをゴミ箱へ（保存したシートは Changed）、M4 同じ選択は existing・
  待ちのままの一時停止と再開・中止・空の名前と、どれもないときの拒否（結果は existing）、M5 アルファのない画像に透明の fill（形式を
  広げる）と ICC（同じなら運ぶ・違えば警告）、M6 待っている N → 1 は元の保存・開くを止めない、M7 保存のジョブに譲って読み直し 1 枚
  だけ作る、M8 引数の確認・N → 1 の Kind の言葉・事前チェックの 1 行の数。`selection.rs`：形式の規則（fill で広げる）、9 点の
  揃えと推論、アニメの全フレーム、パレットの広げ方と音声の拒否、乱数の元と 1 行の数、シートの文書の描画、ICC、引数の確認。

## 15. 拡張のシナリオ

| シナリオ | 足すもの |
|---|---|
| 新しい操作「パレットの色の置き換え」 | `ops/palette/replace.rs` と登録の 1 行、ゴールデンの行。`SpaceMap::Identity`・`Lift::None`（入力に Frames も受け付ける。全フレームが 1 つのパレットを共有するので、トリムしたフレームの列にもそのまま適用できる）なので、格子・スライス・アニメはエンジンがそのまま写像する |
| 新しい値の型「動画」でトリムだけ | `Value::Video(VideoRef { source, segments })`（展開しない参照）、`ops/video/trim.rs`（区間を書き換えるだけ）、kura-core の ffmpeg のエンコーダ。網羅的な `match` が扱いの要る場所を教える。結果は環境依存の段 |
| 引数の意味を変える（resize の "smooth" を bilinear から Lanczos へ） | 旧バージョンで表せるなら `migrate` を書いて旧バージョンを消す。表せない修正なら旧バージョンを `legacy` に残す |
| 一括で「各アイテムの幅の 50%」「上下左右に 2px」「64×64 の中央」「下中央のピボット」 | 入力の形だけで決まる相対の指定は操作の引数で表す（`Length::Scale`・`image.pad`・`image.fit_canvas`・`meta.anchor_pivot`。M14 段 1）。バージョンの文書の引数がそのまま意図になる。ライブラリの側にしかない値（素材の設定）とアイテムのレートで変わる値（秒）だけをレシピの結び付け（§4.3）にする |
| アイテムの値の新しい出どころ（タグ・評価・解析の値など） | `recipe::Source` に種類を足し（`RECIPE_SCHEMA` を上げて移行を 1 つ足す。古い Kura は「新しすぎる」で拒否する）、`BindKind` と `Facts` に欄を足す。バージョンの文書は具体的な値だけで、読んだ値は `BoundValue` に残る |
| 素材の設定を、座標を変える操作の後ろで使う | `Moved` で拒否している箇所を、`SpaceMap`・`Plan::time_chain` で設定の値を写像する形にする（`Source` に写像するかのフラグを足す。`RECIPE_SCHEMA` を上げる） |
| 透かし・パレットの元など固定の素材を使うレシピ | `.kurarecipe` をバンドル（フォルダか zip。素材のファイルと文書）にする形を `RECIPE_SCHEMA` 2 で決め、取り込みで素材をライブラリに入れてハッシュを結ぶ（M22 では他アプリ互換のレイヤー付き PSD 書き出し `psd-kura-enc/1` に専念し、Kura 同士の非破壊束 `.kurabundle` と固定素材レシピバンドルは将来の専用束設計として役割分離する。§20.7・§22.5・ADR-260・ADR-264） |
| 読み方（SVG の倍率など）を決めるレシピ | `DecodeOptions` に項目を足す段で、レシピの読み方を末尾への連結でどう扱うか（未編集のアイテムだけに効かせる、など）を決める。今はレシピの読み方は既定だけ |
| 点の多いペン | 段 10 で実現した。型付きの引数は動作の列 `ActionList`（§10）、セッションの JSON は `AppendLog`（§12.12）で、どちらも 64 個ずつの切れ目を `Arc` で共有する。追記 1 回の読み込み・推論（`parse_appended`・`infer_appended`）・引数の指紋（追記の連鎖）・変わった範囲・描画（差分の適用）は O(追加分 ＋ 切れ目の数) で、前のストロークの本数によらない（5 万本の文書でも、4096² に 1px のストローク 1 本（500 点）で p95 0.29 ms 以下。§16）。画面に返すときは件数とダイジェストだけ |

## 16. 性能の目標（requirements.md の NFR-11〜17。M10 の段 10 で測った）

| 項目 | 目標 |
|---|---|
| 引数を変えてからプレビューが更新されるまで（24MP は縮小のレベル 2、2048² までのドット絵は等倍。減色のプレビューと、文書にレート変換があるプレビューは対象外） | p95 50ms（エンジンの中 25ms） |
| ストローク 1 本（500 点まで、32px まで、4096² まで）の確定 | 8ms |
| 塗りつぶし（全面、4096²） | 30ms |
| 保存：24MP の JPEG → 線形光で 50% → JPEG | 0.5 秒 |
| 一括：ドット絵の PNG 1,000 件（トリム・4 倍）。M14 段 8 からは一括のジョブの通しで判定（§16.6） | 5 秒 |
| 5 分の曲の解析（波形・ラウドネス・トゥルーピーク） | 2 秒 |
| メモリ | 予算（既定は min(物理メモリ/4, 4 GiB)。分からなければ 2 GiB）を超えない。超える入力は落ちずにエラー |

段 10 で書き足した目標の範囲（ユーザーの決定。requirements.md にも書き足した）。範囲の外のケースは、測って「範囲外」として記録し、判定しない（§16.2・§16.3）。`kura-devtools bench edit` は、ブラシの太さが 32px（`testing::bench::STROKE_SIZE_LIMIT`）を超えるものと減色のプレビュー、文書にレート変換があるプレビューを、判定の条件で測っても達成・未達にせず判定「範囲外」（JSON の `verdict` は `out_of_scope`）の記録にし、注を付ける（`testing::bench` の `OUT_OF_SCOPE_STROKE`・`OUT_OF_SCOPE_REDUCE`・`OUT_OF_SCOPE_RESAMPLE`）：

- ブラシは 32px まで（64px のストローク 1 本は操作そのものが約 23 ms かかる。§16.3）。
- 減色（Indexed8 への `image.convert`）のプレビューは対象外。描けるまで古い結果を出したまま、描けたら差し替える（2048² の 16 色のスプライトなら p95 22.6〜22.8 ms で目標の中だが、色の多い最悪の形（1024² の乱数を 256 色に）は段 5 の実測で 316〜496 ms）。
- 文書にレート変換（`audio.resample`）があるプレビューは対象外（M13 段 7。ADR-187）。描く計算そのものの時間で、3 スレッドで 5 分の全体 p50 約 930 ms、音声のエディタの区間（48 チャンク。48 → 44.1 kHz）で 1 操作 p50 230・p95 335 ms。描けるまで古い結果を出したまま、描けたら差し替える。

判定の条件として、24MP の写真は縮小のレベル 2（1500×1000）で判定する（レベル 1 は記録だけ。3 スレッドで Lanczos3・チェーンの p95 64〜72 ms）。

段 5 の実測（`cargo test --release -p kura-engine-tests --test suite bench_image:: -- --ignored --nocapture`、Apple M 系の Mac。操作そのもので、文書の計画と出力のダイジェストを含まない）：

| 項目 | 実測 |
|---|---|
| ストローク 1 本の確定（差分の適用。1,024² に 999 本描いたあとの 50 点。1 px・円 8 px） | 0.1 ms・0.3 ms |
| ストローク 1,000 本の再適用（1,024²、各 50 点。1 px・円 8 px） | 34 ms・79 ms |
| 塗りつぶし（全面、4096²。連結・全体） | 8.5 ms・7.1 ms |
| 塗りつぶし（2048² の市松模様・8 連結。区間が 1 画素ずつの最悪に近い形） | 26 ms |
| Lanczos3 4096² → 1024²／bilinear 4096² → 4500² | 47 ms／52 ms |
| 最近傍 512² → 2048²（Indexed8）／トリム 4096²／90° 回転 4096² | 0.9 ms／1.5 ms／3.8 ms |
| 1024² の乱数の画素を 256 色に（なし・組織的・誤差拡散） | 353 ms・316 ms・496 ms（全画素の色が違う最悪の形。色の表の並べ替えと、色ごとの最近傍の探索が大半） |
| 文書の大きさ（ストローク 1,000 本・各 50 点） | 約 0.3 MB |

段 7 の実測（`cargo test --release -p kura-engine --lib vorbis_bench -- --ignored --nocapture`、16 コア）：Ogg Vorbis の書き出しは、3 分の 44.1 kHz ステレオで q5 が 0.27〜0.30 秒・q0 が 0.26〜0.30 秒・q10 が 0.30〜0.33 秒（1 スレッドで 1.45〜1.56・1.46〜1.57・1.61〜1.71 秒。2 回の測定の幅）。直列で残るのは、ブロックの計画（envelope。q5 で約 0.08 秒）がほとんど。

段 8 の実測（release・16 コア、負荷のある中の目安。§11.3・§11.4）：5 分の 44.1 kHz ステレオの解析（波形のレベル・ラウドネス・無音・ループ）は 66 ms（1 スレッドで 0.47 秒）、WAV の読み取りを含めて 0.19 秒、FLAC で 0.42 秒（「5 分の曲の解析 2 秒」を満たす）。60 分の 48 kHz ステレオのラウドネスは 0.69 秒。画像の解析は 16384² で 15〜218 ms（最も重いのは sprite_grid）。正規化の描画全体（計測を先に解く＋利得、5 分 48 kHz ステレオ）は 0.21 秒、トリムの描画（8192²）は 47 ms。

### 16.1 段 10 の計測方法

- 判定の機械と条件（ユーザーの決定）：Apple M4 Max（高性能 12・高効率 4、128 GB）、release、プレビューのプールと一括のプールを 3 スレッドにして判定する。4・16 スレッドでも回して記録する（判定はしない。アプリの 16 コアの既定のプールは 4・12。§12.11）。
- 「エンジンの中」（NFR-11・12）：編集（文書か `Edit`）を受けてから、プレビューの値と変わったタイルの一覧ができるまで。セッションの編集操作・差分の計画（写真はレベルの計画）・予算の確保（`admit_cached`・`settle`。1 µs ほど）・表示の経路（`render_view`。§12.8。表示する範囲は出力の全体、ダイジェストなし）を含め、ダイジェスト・エンコード・IPC・WebKit を含めない。p95 50 ms の全体（WebKit の表示まで）は M12 で測る。
- 回数と統計：NFR-11・12 は慣らし 10 回のあと 30 回（p50・p95）、NFR-13 は慣らし 2 回のあと 10 回・NFR-15 は慣らし 1 回のあと 5 回（中央値・最大）、NFR-14 は慣らし 1 回のあと通し 3 回（最大で判定）。百分位は最近順位法（昇順の ⌈p·n/100⌉ 番目）で、20 回より少なければ p95 を出さず最大で判定する（`testing::bench`）。
- 毎回、引数を違う値にする（スライダーの i 段目。キャッシュに適用しない）。測る前に、前の文書でキャッシュを温める（測らない）。
- 音声のケース（`testing::bench::cases::audio_sweeps`。5 分の 44.1 kHz ステレオ）：利得・フェードインの長さ・正規化の目標に、M13 段 7 でレート変換（`audio-resample`）を足した。変換の引数（`rate`）は 1 つの値しか取らないので、利得 → `audio.resample`（44.1 → 48 kHz。`resample_target`）の文書で手前の利得を 0.1 dB ずつ動かし、変換を毎回全体で描き直す（変換の速さの後戻りに気づくため。M13 段 1 の検証で `output_window` の窓の確認が遅くなっていた）。NFR-11 の対象外で、判定の条件でも範囲外として記録する（ADR-187。音声のエディタの `audio-editor-*-gain-resample` も同じ）。段 10 の表（§16.2）の値はこのケースを含まない。
- ロードアベレージ（`sysctl -n vm.loadavg`）を回の前後とケースごとに記録する。ほかの作業でロードアベレージが 12 を超える中では p95 が大きく跳ねた（ストローク 5 万本の文書で 8〜15 ms。負荷が下がってから再計測すると下の表の値に戻った）ので、判定に使う値は負荷の低いとき（ロードアベレージ 4〜6）に測る。
- 入力は ChaCha8 と整数だけで作る（`InputGen::Photo`・`InputGen::PixelSprite`、`testing::bench` の `walk_stroke`・`program_audio`・`sprite_batch`。どれもダイジェストを凍結）。実写真は `--photo` で渡す（リポジトリに置かない・ダウンロードしない。段 10 では合成の写真だけで測った）。
- NFR-16：判定の条件の最後の文書・結果を、別のエンジン・キャッシュなしの一括の経路（1・3・16 スレッド）で作り直し、値のダイジェストと、固定のコーデックで書いたバイト列を照合する。エディタの側のダイジェストは、表示の経路で測ったのと同じエディタの経路（セッション・キャッシュ）で等倍の全体を描いたもの（`render_cached`。`EditorPath::digests`）。表示の値が `render` と同じことは `tests/view.rs` が確認する（§12.8）。
- NFR-17：自分を子プロセスとして `/usr/bin/time -l` で起動し、peak memory footprint から基準を引いた量を予算と比べる（§12.10 の判定の式）。小さい予算では落ちずに `Limit` になること。
- ツール：`kura-devtools bench edit`（表・`--json`・`--markdown`。architecture.md §13 の表の形。判定は達成 `pass`・未達 `fail`・範囲外 `out_of_scope`・記録 `record`・見送り `skip`）と、`tests/bench_*.rs`（`#[ignore]`。部品ごとの実測）。

### 16.2 段 10 の実測

M4 Max・release・3 スレッド。`kura-devtools bench edit --runs 3`（コミット d1ce160。ロードアベレージは各回の始めで 4.8〜6.4、ケースごとの記録で 3.6〜10.4）の 3 回の幅。NFR-11・12 は表示の経路（§12.8）で測った「エンジンの中」（§16.1）。写真（合成の 6000×4000）はレベル 2 の計画で判定し、レベル 1 は記録。時間は ms。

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
| 11 | 音声 5 分：`normalize` の目標（解析はキャッシュにヒットする） | 37.5〜38.8 | 38.4〜40.1 | 未達 |
| 11 | 写真 24MP・レベル 2：`crop` の位置（1 画素ずつ） | 0.11〜0.19 | 0.16〜0.23 | 達成 |
| 11 | 写真 24MP・レベル 2：Lanczos3 の縮小（40〜60%） | 16.2〜16.4 | 18.6〜19.2 | 達成 |
| 11 | 写真 24MP・レベル 2：チェーン（`crop` → Lanczos3 50% → Gray8）の `crop` | 16.5〜16.8 | 16.8〜17.2 | 達成 |
| 11 | 同・レベル 1：`crop`・Lanczos3・チェーン | 0.35〜0.72・59.3〜59.8・65.2〜65.7 | 0.49〜0.79・64.0〜64.8・67.8〜72.2 | 記録 |
| 12 | ストローク 1 本（500 点）の確定、4096²、前のストローク 0・999・5 万本：1px | 0.17〜0.21 | 0.20〜0.29 | 達成 |
| 12 | 同：8px | 0.43〜0.48 | 0.48〜0.59 | 達成 |
| 12 | 同：32px | 5.47〜5.78 | 5.74〜6.17 | 達成 |
| 12 | 同：64px | 22.3〜23.4 | 23.3〜24.6 | 範囲外 |
| 12 | ブラシのあとに最近傍 ×4（1024² → 4096²・前のストローク 999 本）：8px | 1.31〜1.37 | 1.86〜2.17 | 達成 |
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
| 17 | ブラシの文書のエディタ（4096²・ストローク 999 本 ＋ 8px を 20 本、キャッシュの確保つき） | 実測 163.5〜163.8 MiB・見積もり 206.8 MiB（予算 4 GiB） | 予算以内 | 達成 |
| 17 | 小さい予算での保存（128 MiB）・エディタを開く（64 MiB） | 落ちずに `Limit` | 超える入力は落ちずにエラー | 達成 |

スレッドの数の記録（`--threads 4,16 --only 11,12,13,14,15`。p50／p95、ms。保存・解析は中央値、一括は通し。1 回、ロードアベレージ 4.1〜5.2（ケースごとの記録で 3.9〜5.4））：

| 項目 | 3 | 4 | 16 |
|---|---|---|---|
| ドット絵 2048²：`convert` | 9.97／14.4 | 7.42／7.63 | 2.61／2.89 |
| ドット絵 2048²：最近傍の拡大 | 12.6／13.8 | 9.53／10.1 | 3.20／3.56 |
| ドット絵 2048²：減色 | 21.6／22.7 | 21.6／22.2 | 21.6／22.2 |
| 音声 5 分：`normalize` の目標 | 38.3／39.7 | 37.5／37.9 | 35.8／36.3 |
| 写真 24MP・レベル 2：Lanczos3・チェーン | 16.3／18.8・16.8／17.1 | 11.9／12.2・15.9／16.4 | 11.9／12.1・9.00／9.15 |
| 写真 24MP・レベル 1：Lanczos3・チェーン | 59.6／64.5・65.8／68.3 | 54.8／56.5・50.4／51.4 | 17.8／20.2・18.5／20.8 |
| ブラシ（前のストローク 5 万本）：8px・32px・64px | 0.50／0.56・5.84／6.14・23.6／24.2 | 0.46／0.54・5.80／6.03・23.5／24.0 | 0.47／0.55・5.84／6.01・23.4／24.1 |
| ブラシのあとに最近傍 ×4（1024²）：8px・32px | 1.33／1.96・6.79／7.61 | 1.04／1.46・6.56／7.25 | 0.89／1.11・6.31／6.88 |
| 同（2048²）：8px・32px | 1.52／2.14・7.08／7.78 | 1.23／1.55・6.70／7.45 | 0.95／1.11・6.38／6.65 |
| 全面の塗りつぶし：連結・画像全体の同じ色 | 28.3／35.6・26.6／33.3 | 20.1／21.1・19.7／20.0 | 7.21／7.49・6.73／6.92 |
| 保存（Lanczos3） | 420 | 358 | 227 |
| 一括 1,000 件 | 503 | 365 | 119 |
| 解析（WAV） | 199 | 171 | 136 |

- ブラシ・正規化・減色は、スレッドの数でほぼ変わらない。
- 段 10 の途中（コミット c8286e7。`render_cached` で等倍の全体を描いていたとき）との比較（p95）：ブラシのあとに最近傍 ×4 の 1024²・8px は 18.1〜19.3 → 1.86〜2.17 ms、32px は 23.0〜23.6 → 7.62〜8.04 ms、2048²（参考）は 60〜72 → 2.1〜7.9 ms。24MP の写真のチェーンは、等倍で描いた仮の値 266〜268 ms → レベル 2 で 16.8〜17.2 ms。

### 16.3 未達・範囲外と理由（段 10）

値を変えずに速くできるもの（ダイジェストを外す・差分の計画・差分の適用・縮小のレベル・キャッシュ・表示の経路・paint の変わる範囲の区切り）は段 10 で入れて計測し、それでも外れるものを未達として理由つきで記録する（ユーザーの決定）。目標の範囲は §16 の先頭の 3 つ（ブラシは 32px まで・減色のプレビューは対象外・レート変換があるプレビューは対象外）だけで、その外のケース（64px のブラシ・減色・レート変換）は「範囲外」として記録し、判定しない。

- **音声の正規化の引数の変更**（NFR-11。p95 38.4〜40.1 ms。M13 段 1 で `gain_to` を値を変えずに O(n log n) にした（解があるとき）。再計測は M13 段 7）：ラウドネスの計測はキャッシュにヒットする（解き直さない）が、利得を求める `analysis::loudness::Measured::gain_to` が、候補の区間ごとに積分ラウドネスを全ブロックで数え直す（O(ブロック²)。5 分で 2,997 ブロック、32〜38 ms。使い捨てのテストで測って確認した）。操作そのものの時間で、スレッドの数でもほぼ縮まない（16 スレッドで p95 36.3 ms）。値を変えずに速くする編集操作は、段 10 では入れていない。
- **32px のブラシのあとに最近傍 ×4 が続く文書**（NFR-12。1024² → 4096²。p95 7.62〜8.04 ms で、3 回のうち 1 回（負荷のいちばん低い回）が 8 ms を 0.04 ms 超えた。境目）：表示の経路（§12.8）で、ブラシは差分の適用、後ろの最近傍 ×4 は変わったタイル（ストローク 1 本あたり平均 19 枚）だけを描く。32px のブラシそのものが 5.5〜5.9 ms、最近傍のタイルが 1〜2 ms。実行器の側で値を変えずに減らせるものは入れ終えた。さらに縮めるには、操作の実装（ブラシの描画か最近傍の範囲の描画）を速くする必要がある。4・16 スレッドでは p95 7.25・6.88 ms（1 回）。
- **全面の塗りつぶし**（NFR-12。3 スレッドで p95 32.7〜33.7 ms。4 スレッドで 21.1・20.0 ms、16 スレッドで 7.5・6.9 ms（1 回））：4096² の全画素を書く操作そのものの時間と見ている（スレッドの数で縮む）。3 スレッドでの目標 30 ms に届かない。
- **64px のブラシ**（NFR-12。範囲外。p95 23.3〜24.6 ms）：差分の計画と実行器はどちらも 0.1 ms 未満で、残りはブラシを描く操作そのもの（前のストロークの本数・スレッドの数によらない）。目標の範囲（ブラシは 32px まで）の外。
- **減色のプレビュー**（NFR-11。範囲外）：目標の範囲の外（§16 の先頭）。2048² の 16 色のスプライトでは p95 22.6〜22.8 ms（記録）。
- 段 10 で解消したもの：8px のブラシのあとに最近傍 ×4 が続く文書は、`render_cached` で等倍の全体を描いていたときは p95 18.1〜19.3 ms で未達だったが、表示の経路で 1.86〜2.17 ms になった。24MP の写真の引数の変更は、等倍で描くと p95 238〜268 ms（Lanczos3・チェーン。段 10 の途中の値）だったが、レベル 2 の計画を表示の経路で描いて p95 0.16〜19.2 ms になった。

### 16.4 段 10 の部品の実測

- キャッシュ・差分の計画・範囲・変わった範囲・プレビューのレベル・セッション・メモリの見積もりの実測は、§12 の各項に書いた（§12.3〜§12.7・§12.10・§12.12）。
- 値のダイジェストは、バンドに詰めて 4096² の RGBA8 が 31 ms、24MP の RGB8 が 36 ms（§8.6。保存・一括の時間に入る）。

### 16.5 M12 のアプリの経路（エンジンの外）の実測

M12 の段 6（2026-10-24）。段 10 の `bench edit` はエンジンの中だけを測る。M12 で足したアプリの経路を、アプリと同じ部品（`LibrarySession`・`EngineServices`・アプリのコーデックセット・取り込みと保存のジョブ）で測るツールを足した：`kura-devtools bench editor`（`edit::editor` の 1 操作と kura:// の `/edit` のタイルの書き出し `tile::serve`、NFR-17 の予約枠・使用量）と `kura-devtools bench save`（保存のジョブの全体）。使い方・表・機械と負荷は architecture.md §13 の「M12 の実測」。どちらも新しいライブラリを作業用の場所に作り、bench edit と同じ生成器の入力を取り込みのジョブで入れ、同じ文書（`Edit::Replace` で 1 操作で入れる。ノードの ID も同じ）・同じ手動で測る。画面（IPC・WebKit）は含めない。判定の条件は §16.1 と同じ（M4 Max・プールを 3 スレッド・慣らし 10 回のあと 30 回）。

- **1 操作（`edit::editor::step`）**：編集操作を受けてから、表示の値と変わったタイルの一覧ができるまで（§16.1 の「エンジンの中」と同じ区切りを、アプリの API で測る）。段 10 の値とほぼ同じで、エディタのセッションが足す分（編集操作の受け付け・下書きの依頼・文書の差分・表示の情報・配信用の表示の差し替え）は 0.03〜0.05 ms。NFR-11 の判定のケース（ドット絵 2048² の 6 操作、24MP の写真のレベル 2 の 3 つ）は p95 最大 18.7 ms で達成。NFR-12 のブラシ（1・8・32px、前のストローク 0・999・5 万本）は p95 最大 6.41 ms で達成。未達は段 10 と同じ 2 つ：32px のブラシのあとに最近傍 ×4（1024²）が p95 7.78〜8.01 ms（3 回のうち 1 回が 0.01 ms 超え）、全面の塗りつぶし 4096² が p95 29.7〜39.9 ms（4 スレッドで 21〜22 ms、16 スレッドで 8〜12 ms）。
- **タイルの書き出し**：RGBA8 は 1 枚 0.02〜0.07 ms（256 KiB）、PNG は 0.1〜0.6 ms（ドット絵 3.5〜42 KB、写真 70〜100 KB）。フロントと同じ 6 本同時で、変わったタイルの全部（4096² の 256 枚）を RGBA8 で 1.2〜2.0 ms、PNG で 6.4〜8.5 ms。1 操作 ＋ RGBA8 のタイル（NFR-11 の 50 ms のうち Rust の中の時間）は p95 最大 18.9 ms で、残り約 31 ms が IPC・WebKit の枠。
- **PNG のタイルは次の編集操作を遅くする**：PNG はプレビューのプールで書くので（`tile::serve`）、1 操作ごとに PNG を書き出すと、次の編集操作が 20〜35% 遅くなる（最近傍 p50 12.7 → 17〜18 ms、写真の Lanczos3 16 → 20 ms、32px のブラシ 5.8 → 7.1〜7.9 ms で p95 は 3 回のうち 2 回 8 ms を超える、塗りつぶし 29 → 34〜38 ms）。RGBA8 だけなら段 10 と同じ値（タイルを書き出さない形とも同じ）。タイルの形式（段 5 で WebKit で測って決める。今は RGBA8）を PNG にするなら、PNG をプレビューのプールの外（小さな別のプール）で書く必要がある。RGBA8 のままなら、4096² の全面が変わる編集操作で 64 MiB を送るので、IPC・WebKit の側の時間を画面で確認する（見える範囲だけを描く形（等倍で 1600×1000）では 28 枚・7 MiB）。
- **確保器（ADR-163。M11）の影響**：1 MiB 以上の確保を毎回 `mmap` で取り直してページを 0 で埋め直すので、値が 1 つの大きな確保の操作（5 分のステレオの音声 約 100 MiB、減色）は段 10 の値より約 5 ms 遅い（bench edit を確保器ありと、外した一時のビルドで 2 組ずつ：利得 p50 8.4〜8.7 → 13.9〜14.0、正規化 36〜38 → 42 ms、減色 20 → 25.5〜26.2 ms）。画像はタイル（256 KiB）ごとの確保なので変わらない。M12 のエディタは画像だけなので M12 の判定は変わらないが、M13 の音声エディタの前に、確保器に解放した大きな領域を少しだけ（上限つき・時間で返す）使い回す API を足すか、エンジンが出力の領域を使い回すかを決める。
- **保存のジョブの全体**（`start_save` → ジョブ → 読む → 描く → 書く（`sync_all`）→ 予告 → 置く → コミット → Done の通知）：24MP の JPEG → 線形光で Lanczos3 50% → JPEG q90 の上書きが、中央値 454〜470 ms で NFR-13（0.5 秒）を達成（余裕 30〜46 ms）。同じ写真・同じ実行コンテキストの段 10 の経路（読み・描き・書き。414〜423 ms）より 33〜49 ms 長く、スレッドの数によらない。分かっている内訳は、待ち行列 0.6〜1.1 ms、投入する呼び出し 0.35〜0.75 ms、出力の `sync_all`（macOS では `F_FULLFSYNC`。3.5 MB で約 7.5 ms）。DB は WAL・`synchronous = NORMAL` でコミットは同期しない。残り（約 25〜40 ms）は段ごとに分けていない（余裕を広げるなら、ジョブの段ごとの時間をログに出して分ける）。参考：途中のバージョンに戻す（作り直し）451〜462 ms、別名で保存 458〜467 ms、元に戻す（使い直し）2.2〜5.6 ms、2 回目の上書き（bilinear）333〜339 ms、2048² のドット絵の PNG の上書き 95〜103 ms。
- **NFR-17**：エディタを閉じると、予算の使用量（予約枠・対話・保持量・一括）がすべて開く前に戻る（19 ケース × 3 回 × 3 つのスレッドの数）。開いている間は予約枠 1 GiB と、同じ量のキャッシュの確保。24MP の JPEG を開いてレベル 2 → 等倍で編集操作を適用すると、予算で数えた最大が 1032 MiB（レベル 2）・1111 MiB（等倍まで）、実際のフットプリント（基準の子との差）が 1166〜1187 MiB で、予算 4 GiB の内。
- **画面を使わないと測れないもの**：NFR-11 の 50 ms の全体（IPC の往復と DTO、kura:// のタイルの取得、`ImageData`・`createImageBitmap`・キャンバスへの描画）と、エディタを開いたときの NFR-07（ライブラリの表示の使用量。WebContent が持つタイルの画像を含む）。音声の NFR-11 は M13（エディタが画像だけのため）。

### 16.6 M14 の一括加工のジョブの通しの実測（M14 段 8）

2026-11-21。ADR-190 (2)・ADR-201。§16.2 の NFR-14 はエンジンの中（メモリの中で読み書き）の通しで、M14 で一括のジョブを足したので、アプリと同じ部品で一括のジョブの通しを測るツールを足した：`kura-devtools bench batch`（architecture.md §13）。結果の表は architecture.md §13 の「M14 の実測」。

- **測る範囲**（利用者の決定）：`start_batch` で投入してから一括のジョブの終わりの通知（Done）まで。ファイルの読み書き（アプリのコーデックセット）・1 件ずつの fsync と区切りの F_FULLFSYNC（`MacDurability`）・行とバージョンのコミット・後のジョブを投入する部分を含め、後のジョブ（サムネイル・解析）は含めない（別に記録）。入力はドット絵の PNG 1,000 件（`sprite_batch`。§16.2 と同じ画像）をアプリの取り込みのジョブで入れたもの、レシピは「トリム・4 倍」（`bulk_doc`）。判定は上書きを 3 スレッドで、別のレシピの別名で慣らしたあと 3 回の最大。
- **実測**：上書き 2,701〜2,780 ms で NFR-14（5 秒）を達成。別名 2,857〜2,898 ms、16 スレッドで 1.2〜1.4 秒。後のジョブは、一括の終わりからジョブが最初に空になるまでを測る（1.4 秒ほど。確認の眠りは含めない）。エンジンの中の通し（0.5 秒ほど）との差は、ファイルの読み書き・同期・コミット。
- **E4 のアプリの経路**（利用者の決定）：一括を適用したアイテムのうち等間隔の 20 件（RGBA とパレットの PNG を半分ずつ）の元を新しいライブラリに入れ、エディタ（`editor::open` → 同じ文書 → `editor::save` の上書き）で保存したヘッドのファイルのバイト列が、一括の結果と同じ（違い 0 件）。M14 の完了条件の「エディタで同じ操作をした結果とバイト単位で一致」は、これと E4・E50（エンジン）・B1（一括の出力がエンジンで直に描いたものと同じバイト列）で満たす。
- **NFR-17**（利用者の決定）：`mem_smoke` の `batch_1000_stays_within_the_budget`。予算を小さくした 1,000 件の上書き・別名（128 MiB）と N → 1（4 GiB）は、待ってすべて適用し、通しのメモリが予算 × 1.25 ＋ 4 MiB 以下（12〜13 MiB・548 MiB）で、予算で数えた一括の使用量は予算を超えない（予算の仕組みの不変条件。加えて、一括が予算を通って確保したことと、128 MiB で予算が足りずに待ったことを確認する）。入らない予算（1 MiB・64 MiB）では落ちずに TooLarge で失敗する（1 MiB でも入る小さな画像は適用する）。

## 17. 受け入れテスト（`kura-engine` のテストとして実装する）

| ID | 内容 |
|---|---|
| E1 | 同じ文書と入力で 2 回描くとダイジェストが一致する。スレッド数を 1・3・16 にしても一致する。ノードのキャッシュの有無（なし・冷えた・温まった・上限 0・小さい上限）でも、2 つのプール（4 と 12 スレッド）で別々のキャッシュを持って同時に描いても一致する（段 10。`tests/cache.rs` の `every_example_is_the_same_with_and_without_the_cache`・`two_pools_render_the_same`、kura-core の `two_pools_render_the_same_value_at_once`） |
| E2 | 固定のコーデックだけの文書は、何度作り直しても値のダイジェスト（R1）が一致する。PNG と WAV は出力のバイト列（R2）も一致する |
| E3 | バージョン 2 は「元＋バージョン 1 とバージョン 2 の操作」から作られ、バージョン 1 の出力を経由しない。非可逆形式で 2 回保存しても、値は元から 1 回エンコードしたものと同じ（末尾への連結の出力の形式の継ぎ方は E49） |
| E4 | 同じ文書を同じ元に適用すると、エディタの経路（`EditSession`・差分の計画・ノードのキャッシュ・差分の適用。3 スレッド・キャッシュの上限 0〜1 GiB）と一括の経路（保存の JSON を別のエンジンで読み、キャッシュなしの `render`。1・16 スレッド）で、計画（指摘を含む）・出力の値・固定のコーデックで書いたバイト列（PNG・WAV）・警告が同じ。ランダムな編集の列（引数・追記・外す・置き換え・仮の値・まとめ方・取り消し・やり直し・中止・量子化を挟む）のどの時点でも（段 10 で書き換えた。`tests/e4.rs` の `random_edit_sequences_match_the_bulk_path`。計画は作れるが描けない編集操作（パレットにない番号のペン・置き換え）は、操作を足すと乱数の列で起きなくなることがあるので、それを必ず含む決まった列でも照合する（M14 段 1）。差分の計画が `compile` と同じことは `compile_snapshot_equals_compile`、キーが同じことは `session_keys_equal_compile_keys`、登録表の追記だけの配列の扱いが違うエンジンで `compile_snapshot` するとキーを求め直してそのエンジンの `compile` と同じになることは `session_keys_follow_the_registry_of_the_engine`） |
| E5 | 一括の対象の並びや件数を変えても、各アイテムの出力は変わらない |
| E6 | 結果を変えた操作の旧バージョンのノードは旧バージョンの実装で描かれ、旧バージョンのゴールデンと一致する |
| E7 | 引数の形だけを変えた移行のあとも、旧バージョンのゴールデンと一致する。文書のスキーマの移行も同じ |
| E8 | 未知の操作・新しすぎる操作のバージョン・新しすぎるスキーマの文書は、読み込みでエラーになる。落ちない |
| E9 | すべての操作の例で、形の推論が実際の出力と合う（`Exact` は一致、`AtMost` はそれ以下）。`SpaceMap`・`TimeMap` も apply の結果と一致する |
| E10 | 切り抜いてから同じ量だけキャンバスを広げると、元の範囲の外を透明にしたものになる |
| E11 | 透明な余白のトリムは 2 回しても同じ。外接矩形を含む範囲で切り抜いてからトリムしても同じ |
| E12 | 最近傍で k 倍してから 1/k にすると元に戻る。Indexed8 はパレットを保つ |
| E13 | 90° 回転を 4 回、反転を 2 回で元に戻る |
| E14 | スプライトを分割してから同じ格子で結合すると元に戻る（間隔や空きを塗る `fill` を、元の形式で塗れる色にしたとき。透明の `fill` はアルファのない形式をアルファ付きにし、透明な色のないパレットには透明な色を足す） |
| E15 | 格子・ピボット・スライス・ループ点・マーカーが §6 の表のとおりに写る。範囲の外に出たものは警告付きで落ちる |
| E16 | 音声のトリムを 2 回するのは、合成した 1 回のトリムと同じ |
| E17 | ゲイン 0dB と長さ 0 のフェードは何も変えない。int16・int24 → f32 → 元のビット数の往復はビット一致 |
| E18 | 区間ごとに描いても（チャンク 1・7・4,096・全体）値が同じ。画像は、範囲（タイル）ごとに描いても、全体を描いたものの同じタイルと同じ。操作が申告した依存（`Reach`）の外の入力を変えても、範囲の中は変わらない。i64 の端に近い・負の大きな座標の要求も、出力のキャンバスに切ってあふれずに描け、遠い矩形を混ぜて畳んでも要求したタイルを描く。量子化した出力も `render` と同じ（段 10。`tests/region.rs` の `reach_is_sound`・`region_equals_full_crop`・`render_area_matches_full`・`far_requests_are_clipped_to_the_canvas`・`quantized_outputs_match_render`、`render::region` の `rects_merge_cover_and_fold`）。M13 段 1：音声はカーネルをチャンク 1・7・4,096・C−1・C・C+1・全体で描いた値が `apply` と同じで、入力を遅延の値（`MemorySource`）と、`audio_reach` の逆写像の外を無効にした部分の値にしても同じ。カーネルのメタデータ・警告・エラーが `apply` と同じで、`passthrough` がずらしたコピーと同じ（`tests/audio_props.rs` の `e18_chunked_rendering_matches`・`e18_lazy_inputs_render_the_same`・`e18_partial_inputs_render_the_same`・`kernel_meta_warnings_and_errors_match_apply`・`passthrough_is_a_shifted_copy`）。M17 段 1：組を一度に描く API（`render_lane`）も同じ区切りで照合する。テスト群は試験用のエンジン（`testing::stateful::engine`。今の登録表 ＋ 状態を運ぶ試験の操作 `test.iir1`）で回し、状態の表から描くカーネル（格子 C・3·4,096・2C・1、先読み、リンク）も同じテスト群に掛かる。表の格子をまたぐ区間・順不同の区間・ダミーの表でもカーネルの値が「表と入力」だけで決まること、先頭から順に流した参照とビット一致することは `audio::state` の単体テスト（`regions_in_any_order_match_the_reference`・`the_kernel_is_a_function_of_the_table`・`nan_states_are_canonical`・`non_finite_inputs_are_fed_as_zero_and_passed_through`） |
| E19 | ラウドネスの計測が EBU Tech 3341 の試験信号で ±0.1 LU。正規化したあとの積分ラウドネスが目標の ±0.1 LU。LRA が EBU Tech 3342 の試験 1〜4 で 10・5・20・15 LU（段 8）。`Measured::gain_to` の速い経路（M13 段 1）が以前の O(n²) の求め方とビット一致（`loudness.rs` の `gain_to_matches_the_quadratic_reference`） |
| E20 | WAV の smpl・cue、AIFF の MARK・INST、Ogg の LOOPSTART・LOOPLENGTH を読んで書いても保たれる（FLAC の LOOPSTART・LOOPLENGTH も往復を確認する。Ogg の書き出しは段 7 で足した。他のツールで書いた Ogg のループ点も読む）。範囲の外・長さ 0・逆向きのループ点はどの形式も書かない。名前の重なるタグは 1 つだけ書き、書いて・読んで・書き直すと同じコメント（FLAC はバイト列も同じ、Ogg はシリアル番号と CRC を除いて同じ） |
| E21 | 同じ点の列からは同じ画素ができる。差分で適用しても全体を再適用しても同じ。ピクセルパーフェクトの規則どおり。TS と共有するベクタと一致する。実行器の経路（セッションで追記し、キャッシュにある前の出力に差分を適用する `render_cached`）でも同じ。表示の経路（`render_view`。§12.8）でも、ブラシの追記は描画のノードを差分の適用で描き、表示の値が `render` と同じ（段 10。`tests/e4.rs` の `appended_in_executor_equals_full`、`tests/view.rs` の `view_redraws_only_changed_tiles_after_strokes`） |
| E22 | 塗りつぶしは 4 連結・8 連結・許容差の定義どおりで、たどる順に左右されない |
| E23 | スポイトが返す色とインデックスが、描画結果の画素と一致する。スポイトは等倍の 1×1 の範囲を描いて取得し、縮小したレベルからは取得しない（段 10。`tests/region.rs` の `spoit_via_region`、`tests/preview.rs` の `level_values_are_not_for_saving`） |
| E24 | 中止すると `Canceled` になり、途中までの値もファイルも出ない。キャッシュの経路・範囲の描画・継ぎはぎ・予算の待ち・新しい要求（予約）による中止でも同じで、中止したノードの値はキャッシュに残らない（描き終えた前段の完全な値は残ってよい）（段 10。`tests/cache.rs` の `cancel_keeps_the_cache_consistent`、`tests/region.rs` の `cancel_in_region_and_patch`、`tests/budget.rs` の `cancel_while_waiting_for_the_budget`、`monitor::tests::superseded_renders_are_canceled`） |
| E25 | 上限を超える出力は推論の段階で `Limit` になり、描かない。壊れたファイル・展開爆弾で落ちない。メモリの予算を超える計画は、見積もりの段階で `Limit` になり、操作が 1 つも動かない。見積もりは、描いた値で数えた生きている値以上（段 10。`tests/budget.rs` の `over_budget_plans_fail_before_rendering`・`estimate_bounds_every_example`・`estimate_bounds_chains`）。作業領域の申告は、データで量の変わる確保（塗りつぶしの集合と待ち行列・ストローク、aseprite のファイルと持っておくセル）を覆い、読むファイルの長さが見積もりに届く（`ops::paint::actions` の `work_covers_the_fill_and_stroke_buffers`・`paint::fill` の `work_counts_the_masks_and_the_whole_queue`・`codec::aseprite` の `work_covers_the_file_and_the_retained_cels`・`tests/budget.rs` の `file_lengths_reach_the_decoder_estimate`）。エディタが追い出しても足りずに `Limit` のときは、キャッシュの上限と確保を元に戻す（`interactive_fails_when_pinned_values_fill_the_budget`・`interactive_limit_after_eviction_restores_the_capacity_and_lease`）。今の予約枠とエディタのキャッシュの確保のもとで通りえない一括は待機して、後ろの収まる一括を塞がない（`budget::tests::requests_over_the_reservation_park_and_do_not_block`・`standing_interactive_over_the_reservation_parks`・`tests/budget.rs` の `an_editor_lease_over_the_reservation_does_not_block_a_save`）。範囲の描画の見積もり（`EstimateSpec::area`。M13 段 1）が描いた範囲の値（常駐のバイト）以上で、ストリーミング求解がなければ全体の見積もり以下（`tests/budget.rs` の `area_estimate_bounds_audio_regions`）。ストリームの見積もり（`EstimateSpec::stream`）は、どの窓の範囲の見積もりも下回らない（`stream_estimate_covers_every_window`）。M17 段 1：見積もりのテスト群は試験用のエンジンで回す（状態の表のストリーミング求解・カーネルの作業領域）。ストリーミング求解で解いた結果（状態の表）は描画の終わりまで数え（`tests/stateful.rs` の `estimates_hold_the_tables`）、入れ子のストリーミング求解の見積もりは（上流のノード, 長さ）ごとに 1 度だけ求め（16 段のチェーンでも終わる。`deep_chains_render_and_estimate`）、表は（解析するノード, 申告の番号）ごとに 1 度だけ数えて、段の数にほぼ比例して増える（`nested_estimates_grow_linearly`） |
| E26 | 解析と操作が一致する。申告した解析を実行器が渡した値と別に求めた値が同じで、操作はその値を使う（登録されたすべての操作の例）。意味の対：不透明な範囲とトリムで切り取る範囲、ラウドネスの値と正規化で使う値、色数とパレットへの変換、倍率と最近傍のリサイズ、格子と分割、無音とトリム、ループ点とループの設定、透過と形式の能力。登録されたすべての解析が対の表か「対のない解析」の表に載る（§11.5）。M17 段 1：テスト群は試験用のエンジンで回し、状態の表（バイナリの結果）を申告する試験の操作の行（対の表・`FAKES` の `Perturb::Typed`（状態の語・有限でないサンプルのフラグ）・`kernel_registry`・何も変えない引数の `EMPTY_PLAN`）を足した |
| E27 | aseprite の合成が、照合相手の実装と一致する。段 4 の asefile との照合（300 個のランダムな画像。`tests/aseprite_ref.rs`）で満たす（段 8 でユーザーが決めた。Aseprite 本体で書き出したフィクスチャとは照合しない。ADR-152） |
| E28 | 自作の Ogg Vorbis の出力が、独立したデコーダ 2 つ以上（kura の読み取り（段 7 では symphonia、M16 段 2 から自作）・lewton）で読め、長さ・位置・ループのコメントが保たれる。ページが §9.7 の規則に従い（「長・次は短」が途中と最後の前に来る実際の出力でも）、品質の段・スレッド数・チャンネルとレートの範囲が規約どおり。NaN・±∞ を含む入力が 0・±1 に置き換えた入力と同じバイト列（シリアル番号と CRC を除く）、3〜8 チャンネルの並びを lewton と仕様の表で確認する（`tests/ogg_vorbis.rs` と `codec::vorbis::encoder` のテスト） |
| E29 | Platform・External のコーデックを通ったバージョンは、デコードのダイジェストとコーデックの識別子（と環境のバージョン）が記録され、変わったら検出される（失敗ではなく食い違いとして返す）。アンカーがあればアンカーから作り直し、出力が記録と同じになる。壊れたアンカーは見分ける（`tests/e29.rs`。ダミーの Platform のデコーダで Linux でも回る） |
| E30 | §16 の性能を、`tests/bench_edit.rs`（`#[ignore]`）と `kura-devtools bench edit` で計測し、§16 と architecture.md §13 に判定つきで記録する。NFR-11・12 の時間は表示の経路（`EditorPath::show`・`render_preview` → `Engine::render_view`。写真はレベル 2 の計画で、レベル 1 も記録）で計測し、NFR-16 は同じエディタの経路で等倍の全体を描いたダイジェスト（`render_cached`。`EditorPath::digests`）を一括の経路のものと照合する。テストが断言するのは正しさだけ（エディタの経路と一括の経路のダイジェストが同じ、予算を超える計画は描く前に `Limit`、見積もりが実際以上）で、時間は表に出すだけ（段 10 で書き換えた。`e30_preview`・`e30_stroke`・`e30_save_bulk_analysis`・`e30_memory`、kura-devtools の `quick_writes_a_record_for_every_nfr`。目標の範囲の外（32px を超えるブラシ・減色のプレビュー）を達成・未達にしないことは `out_of_scope_records_are_not_judged`） |
| E31 | 変わった範囲の推論は保守的：ランダムな文書へのランダムな編集の前後を全体で描いた差が、推論した範囲（`Engine::delta`）に入る。`render_cached` が報告する変わったタイル（`Arc` の同一性で絞ったもの）は、内容の変わったタイルを含み、推論の範囲の中にある（段 10。`tests/delta.rs` の `inferred_delta_contains_actual`・`changed_tiles_by_identity`。局所の編集が全体に落ちないことは `local_edits_do_not_fall_to_all`、継ぎはぎが毎回まっさらに描いたものと同じことは `incremental_equals_fresh`）。ランダムな編集操作（`testing::region` の `random_edit`・`random_step`。種類は `EDIT_KINDS`・`STEP_KINDS`）は、ノード 1 つの引数・描画への追記・途中の動作の差し替え・有効の切り替え・フェードの長さ・ループ点・メタデータ・canvas の fill だけ・シードだけと、線形の列の構造の編集操作（置き換え・消す・動かす・足す）、2〜3 操作をまとめて途中のバージョンをスキップするもの（`multi`）、入力の値だけの変更（`random_step_or_input`）。決まった場合：Indexed8 の上流でパレットだけが変わると後ろは全体（`palette_changes_upstream_stay_all`）、元・エンジン・レベルの違いで全体（`delta_falls_to_all_for_other_sources_engines_or_levels`）、持ち上げた canvas の fill だけの変更が全フレームに広がる（`lifted_param_change_spans_all_frames`）、前の値で無効だったタイルを同じ実体でも報告する（`refine_reports_tiles_that_were_holes`）、継ぎはぎが前の値のパレットの違いで拒否したら前の値なしで描き直す（`render_area_redraws_without_a_base_of_another_palette`）。段 10 の検証で抜けを見つけたシードでも回す（`inferred_delta_contains_actual_on_found_seeds`）。表示の経路（`render_view`。§12.8）の報告も、表示する範囲の中で内容の変わったタイルを含み、推論と「前回は無効で今回描いたタイル」の中にあり、表示する範囲のタイルは `render` と同じ（`tests/view.rs` の `view_equals_render_on_random_edit_sequences`・`view_equals_render_on_found_seeds`・`view_redraws_only_changed_tiles_after_strokes`・`view_at_levels_equals_the_level_render`・`view_follows_a_moving_viewport`・`view_handles_palette_changes_upstream`）。表示の値から配信に要るもの（形式・パレット・メタデータ・フレームの表示時間と繰り返し）が取れる（`view_values_expose_what_delivery_needs`） |
| E32 | プレビューのレベル：レベル 0（とレベル 0 に落ちた計画）は `render` とビット単位で同じ。レベル 1〜3 はスレッドの数によらず同じで、縮めた引数がレベルの形で推論を通る（通らなければレベル 0 に落ちる）。継ぎ目までのノードは、等倍の計画と同じ指紋・同じ値。レベルの値は保存・解析・スポイト・ダイジェストに使えない（段 10。`tests/preview.rs` の `level0_equals_render`・`preview_deterministic`・`scaled_params_infer`・`prefix_before_switch_is_exact`・`level_values_are_not_for_saving`・`fallback_reasons`・`choose_level_rules`。今の登録表の操作では届かないレベル 0 に落ちる理由（`Infer`・`Analysis`）と Skip の操作を外す経路は、試験用の操作で `fallback_reasons_of_level_nodes`。近似の程度は `preview_approximates`。M19 段 1 で画像の調整（露出・トーン・レベル・カーブ・反転）を、段 2 で色の調整（ホワイトバランス・色相彩度明度の調整と色付け・自然な彩度・カラーバランス・チャンネルミキサー）を、段 3 で効果（ガウスぼかし・アンシャープマスク・ビネット）を、段 4 で回転（`image.rotate`）を、段 5 で自動補正（`adjust.auto_levels`・`adjust.auto_white_balance` の `Preview::ScaledFullAnalysis`・`need_ports` と `scaled_full_analysis_topologies_cache_and_estimate`）を足した。値の飛ぶポスタリゼーション・しきい値は入れず、ノイズは画素差でなく標準偏差を `preview_noise_matches_stddev` で比べる） |
| E33 | `EditSession`：素朴な参照の実装（文書を丸ごとコピーする）と、ランダムな編集の列のどの編集操作のあとでも、同じ文書（正規の JSON）・Rev・取り消しの可否・履歴の長さ・エラーの種類・キーになる。同じ列を 2 回適用すると同じ Rev・キー・文書。まとめ方・仮の値・上限・構造の編集操作・検証（E8・E25）が規約どおりで、ヘッドの文書から作り直すと同じ文書・同じキーになり、`to_graph` を compile・render すると素直に組んだ文書と同じ値（段 10。`tests/session.rs` の `matches_the_naive_model_on_random_sequences`・`same_sequence_gives_same_revs_keys_and_documents`・`reopening_from_the_head_gives_the_same_document_and_keys`・`to_graph_compiles_and_renders_like_the_plain_document` ほか） |
| E34 | 文書の部品（`doc_parts`。§4.4。M12 の段 2）の形は凍結：決めた文書のルートと空の切れ目のダイジェストの 16 進が変わらない（`doc_parts::tests::parts_format_is_frozen`。変えるなら新しいドメイン（`-v2`）で別の形にする）。`PART_CHUNK` が追記だけの配列の切れ目（`session::log::CHUNK`）と同じ。分けてつなぐと文書の正規の JSON に戻り、分け直しても同じ組になる（ChaCha8 のランダムな文書でも）。追記したバージョンどうしで前の切れ目を共有する（200 本 → 210 本で新しい部品は最後の切れ目・ノード・ルートだけ。`appending_shares_all_but_the_last_chunk`）。壊れた部品（足りない・本文がダイジェストと合わない・種類の違い・`count` の違い・切れ目の数と並びの違い・シェルが `[]` でない・余分な項目・切っていない長い配列・正規でない本文、ChaCha8 のランダムな壊し方）は `Invalid`（`BadGraph`）で落ちない、同じ切れ目を参照して膨らませる組は `Limit`（`broken_parts_are_refused`・`random_documents_round_trip_and_random_damage_is_refused`・`amplification_is_limited`）。ファズの対象 `doc_parts`（`testing::fuzz_doc_parts`。つないだ文書を分け直すと同じルートになることも見る） |
| E35 | ストリームの解析（M13 段 2）：表示の 4 つと `loudness_gating` のすべての例（チャンクの境をまたぐ・NaN・空・低いレート）で、長さの決まった形と上限の形（`AtMost(frames + k)`）について、窓を 1・7・4,096・C・全体・ChaCha8 の乱数で切って流した結果の正規の形が `run` と同じ。どの音声の解析も両方の形でストリームを返す。`Peaks::coarsen` が `compute` と同じ。解析のファンアウトに値を流した結果・ストリーミングデコードを通した結果が `analyze_many` と同じ。どのストリームも、終わりの長さが受けた長さ・形と違う・上限を超えて受ける・重なる／飛んだ窓・チャンネルの数の違いは `Internal`。前の段のデコーダが途中まで流してから次の段へ回ると、ファンアウトは作り直して後の段の値だけで解き、中止すると全部の要求が `Canceled`（`tests/audio_stream.rs` の `e35_streamed_analyses_equal_run`・`audio_analyses_all_stream`・`fan_over_values_equals_analyze_many`・`e35_stream_lengths_are_checked_for_every_analysis`、`tests/decode_stream.rs` の `fan_over_decoders_equals_analyze_many`・`fan_begins_again_when_a_decoder_falls_through`・`canceling_stops_the_fan`、`peaks.rs` の `coarsen_equals_compute`）。M17 段 1：状態の表（試験の操作の `test.iir1_state`）も同じテスト群に掛かる（`audio_analyses`） |
| E36 | 音声のチャンクの値（M13 段 1）：作り方（互換の `new`・`AudioBuilder`・`from_chunks`・ソース）と長さ（0・1・C−1・C・C+1・2C+37）と NaN で、`kura-pcm-v1` のダイジェストと等しさが変わらない（式の凍結のテストはそのまま）。WAV・AIFF（すべての符号化・1〜8 チャンネル・フィクスチャ）とアンカーのソースをランダムな順のチャンクで読んだ値が `decode` と同じで、アンカーのソースの値のダイジェストが記録の `value_digest` と同じ。LRU が上限を超えない。本番のコードで `to_planes` を使わない（`tests/audio_chunks.rs`、`tests/rules.rs` の `engine_src_does_not_flatten_audio`、ファズの対象 `audio_source`） |
| E37 | 音声の範囲の描画：ランダムな音声の文書・ランダムな区間（1 フレーム・チャンクの境 ±1・終わり・2 つの区間）で、`render_area` の有効なチャンクが `render` と同じ（入力は常駐と遅延の両方。`fallbacks`・`rebased` は 0、警告は `render` の部分列。量子化した出力も同じ）。`audio_reach` の外の入力を壊しても・無効にしても区間の中は同じ。音声を出す操作は例で `audio_reach` が `Global` でない。trim → normalize でストリーミング求解が起き、結果が `render` と同じで、計測はキャッシュに入る（`tests/audio_region.rs` の `audio_region_equals_full_on_random_documents`・`audio_reach_is_sound`・`audio_region_declarations_match`・`quantized_audio_regions_match_render`・`normalize_region_presolves_its_measurement`・`partial_values_deliver_only_drawn_chunks`）。M17 段 1：試験用のエンジンで、状態を運ぶ試験の操作を混ぜたランダムな文書でも同じ（`stateful_region_equals_full_on_random_documents`）。`audio_reach_is_sound`・`audio_region_declarations_match` も試験の操作の `Aligned`・`Prefix` を確認する |
| E38 | 音声の継ぎはぎと変わった区間（E31 の音声版）：ランダムな編集操作の列（引数・フェードの長さ・ループ点・ゲイン・トリムの終わり・正規化の目標・有効の切り替え・構造の編集操作・入力だけの変更）で、表示の窓をときどき動かし、キャッシュの上限 0・1 MiB・1 GiB で、`render_view` の有効なチャンクが `render` と同じ。報告は変わったチャンクを含み、推論と「今は有効」の中にある。前後を全体で描いた差は推論に入る。継ぎはぎはまっさらに描いたものと同じチャンクを持つ。ループ点だけの編集操作はサンプルの報告が空で `meta_changed` が真、チャンクを共有する。トリムの終わりは末尾だけを報告する。表示の値は要求した区間のチャンクしか持たない（`tests/audio_region.rs` の `audio_view_equals_render_on_random_edit_sequences`・`audio_inferred_delta_contains_actual`・`loop_only_change_reports_no_samples`・`trim_end_change_reports_the_tail`・`audio_view_keeps_only_requested_chunks`）。M17 段 1：試験の操作を混ぜた文書と編集操作の列（表に入れない引数だけの編集操作 `iir_out`・表を解き直す編集操作・上流の編集操作）でも同じ（`stateful_view_equals_render_on_random_edit_sequences`）。表に入れない引数だけの編集操作は表を解き直さず、表示の外だけを変える上流の編集操作は表を流し直さない（`tests/stateful.rs` の `output_only_changes_reuse_the_table`・`changes_outside_the_view_do_not_solve`） |
| E39 | 音声のストリーム：`Engine::stream_audio` の窓を連結したものが `render` の出力と同じ（量子化を含む。窓は先頭から順・重ならず・チャンクに揃い、要求した区間に掛かるチャンクだけを流す）。`digest_audio_output` が `Value::digest` と同じ。`LoudnessScan` に窓（1・7・4,096・C・ランダムな切れ目）で渡した結果が段 6 の参照とビット一致。ストリームの解析の結果が `run` と同じ（`tests/audio_stream.rs` の `streamed_windows_concatenate_to_render`・`streamed_digest_equals_value_digest`・`presolved_measurement_equals_run`、`loudness.rs` の `scan_by_windows_equals_the_reference`、`audio::stream` の `pcm_digest_equals_value_digest`）。M17 段 1：試験の操作を混ぜたランダムな文書でも窓の連結が `render` と同じ（`stateful_windows_concatenate_to_render`）。入れ子のチェーン（試験の操作 3 つ）の全体の描画・範囲の描画・ストリームのダイジェスト・保存が先頭から順に流した参照とビット一致し、表は描画ごとに 1 回ずつ解く（`tests/stateful.rs` の `nested_chain_matches_the_reference`） |
| E40 | 波形のレベルの部分更新：ランダムな値・変わった区間（保守的な大きめも）・長さの変化・`finest`／`coarsest` の組で、`peaks::patch` と `Patcher`（ストリーム経由。推論した区間だけを流す。トリムの終わりの編集操作を含む）が `compute` と同じ（`peaks.rs` の `patch_equals_compute`、`tests/audio_stream.rs` の `patcher_equals_compute`） |
| E41 | 長い音声：48 kHz ステレオの合成のソース（LRU 64 MiB）で、trim → fade → normalize → gain → set_loop の文書に 1 操作（ゲインの引数）を適用し、見えている 10 秒 ＋ 試聴の 6 秒を `render_view`。(1) `estimate(spec.area)` のピーク ≤ N（LRU ＋ 64 MiB）、(2) `drawn_chunks` が区間のチャンクの数 × ノードの数を超えない、(3) ソースが作ったチャンクの数（最初のストリーミング求解を除く）が区間の範囲だけ、(4) 出力の常駐のバイトが区間のサイズ以下。通常は 6 分、60 分と 3 時間は `#[ignore]`（`--release -- --ignored`）。実際のピークは kura-devtools の `mem_smoke` の `audio_60min_step_stays_within_n`（`#[ignore]`）で測る（`tests/long_audio.rs`）。M17 段 1：状態を運ぶ試験の操作の入った文書（編集操作はその下流の gain）でも同じ（`stateful_step_on_six_minutes_stays_small`、60 分は `#[ignore]`） |
| E42 | ストリーミングデコード（M13 段 2）：すべての音声のフィクスチャと作り方の WAV・AIFF で、`decode_stream(_path)` の読み取りの記録（`value_digest` を含む）が `decode(_path)` と同じ。窓を連結すると値と同じで、窓は揃って順。ファイルから読む形がリーダーから読む形と同じ。`Unsupported` で次の段へ回ると `begin` が呼び直される。見込みの長さが外れると 2 度目で正しいダイジェスト。FLAC の MD5 違いは `Decode`。`PcmTreeDigest` がランダムな長さ（0〜3C、1 MiB の境の前後）・チャンネル（1〜8）・区間の順・NaN で `PcmDigest` と同じ、重なりは `Internal`。封をした作業用の f32 WAV が `anchor::write` と同じバイト列で、`open_source` で読むと同じ値・同じ記録。`verify_stream` が壊れたものを `AnchorBroken` にする。moov が 64 MiB を超える m4a でも、ストリーミングで読んだ記録・ファイルから読む形が `decode` と同じ。段ごとに形を読む API（`shape_path_staged`）が段の順を守り、ストリーミングで読む見積もり（`stage_stream_work_bytes`・`PickedStage::shape_bytes`）が埋め込みの画像・タグ・Vorbis の表で持つ確保のピークを下回らない（`tests/decode_stream.rs`、`tests/stream_held.rs`、`audio/digest.rs`・`codec/held.rs` の単体テスト、`tests/anchor.rs` の `sealed_work_file_equals_anchor_write`） |
| E43 | ストリームの書き出し（M13 段 3）：ランダムな音声の文書（量子化・normalize のストリーミング求解を含む）と決まった長さ（0・1・31・33・ブロック・チャンク・窓の境の前後）× WAV（8/16/24/32・float）・AIFF・FLAC（8/16/24）・ogg（既定・−1・10）で、`CodecSet::encode_stream(Engine::output_stream)` のバイト列・`StreamEncoded`（`stamp(file_digest)`）が `encode_bytes(render の値)` と同じ。値のダイジェストが `render` のダイジェストと同じ。警告が同じ。値の生産者を 1 チャンクずつに縛っても同じ（メタデータつき）。全体を 1 度も流さないエンコーダは `Internal`。Ogg Vorbis の流す形は、レート 8〜96 kHz・1〜8 チャンネル・品質・長さ（0〜blocksizes[1] の前後・数秒）・窓 7〜4,109 フレーム・区間 3 ブロックで一度に渡す形と同じバイト列、照合の C ともビット一致。ダミーの AAC の backend で m4a が同じ（窓の切り方によらず backend に渡る区切りが同じ）。生産者を窓ごとに後ろから流しても `render` と同じで、ストリーミング求解は 1 回（`tests/encode_stream.rs`、`codec/vorbis/stream_tests.rs` の `streamed_equals_one_shot`・`oracle_streamed_matches_c`・`streamed_long_equals_one_shot`（`#[ignore]`）、`platform/aac.rs` の `streamed_m4a_equals_encode`、`tests/audio_stream.rs` の `output_stream_reproduces_render_in_any_order`）。M17 段 1：試験の操作を混ぜたランダムな文書と決まった長さのチェーン（格子 C と 3·4,096・先読み・リンク）でも同じバイト列（`stateful_streamed_encode_equals_encode_bytes`） |
| E44 | 長い音声の保存（M13 段 3）：48 kHz ステレオの合成のソース（LRU 64 MiB）の trim → fade → normalize → gain を WAV・FLAC・ogg q5 にストリーミングで書く（書き先は数えるだけ）。見積もりのピーク ≤ LRU ＋ 128 MiB、ソースが作ったチャンク ≤ (パスの数 ＋ ストリーミング求解) × 全体、受け手に渡る窓は 16 チャンクまで（出力を組まない）。通常は 2 分（ogg は 30 秒）、60 分・3 時間は `#[ignore]`（`tests/long_audio.rs` の `two_minute_save_streams`・`sixty_minute_save_streams`・`three_hour_save_streams`）。ストリーミングで書く見積もりが窓 ＋ エンコーダの申告 ＋ resident 以上で、書いたバイト列を持たない（`tests/budget.rs` の `stream_estimate_bounds_streamed_saves`。E25 の行）。M17 段 1：ソースの読みの上限は「(パスの数 ＋ ストリーミング求解の数) × 全体」で、ストリーミング求解の数は入れ子で増える。状態を運ぶ試験の操作 → normalize（ストリーミング求解が入れ子で 2 回）の文書でも同じ（`stateful_two_minute_save_streams`、60 分は `#[ignore]`） |
| E45 | 時間の写像（M13 段 4）：ランダムな線形の音声の文書（trim・resample・外したノード・ほかの操作）で、`Plan::time_chain` がノードの数・順と合い、各ノードの入力の形が前の出力、出力の形が推論の形、外したノードは `Identity`、trim は `Segments`・レートを変える resample は `Rate`。`Segments` は範囲の中で `back(pos(x)) == x`（区間の終わりは `back_end(pos_end(x))`）。`Rate { from, to }` の往復は \|back(pos(x)) − x\| ≤ from/(2·to) + 1/2（整数で diff·2·to ≤ from + to。上げるレートでは厳密）。`Unknown`・`Reset` は None。`pos_end` が `map_audio_meta` のループの終わりの写像と同じ（`tests/time_chain.rs` の `chain_follows_the_plan`・`back_inverts_segments`・`rate_back_is_within_half_a_step`・`pos_end_matches_the_loop_mapping`） |
| E46 | 波形のレベルの分割の部分更新（M13 段 4）：ランダムな値・変わった区間・長さの変化・レベルの組・渡し方（`feed_chunk` と `partial` の混ぜ方、窓の切り方）で、`PeaksPatch::assemble` が新しい値を `compute` したものと同じ。`fresh` も同じ。R を受け切る前の `assemble` は `Internal`、チャンクに揃わない窓・形の違うストリームはエラー。計画の出力を `Engine::stream_audio` で区間ごとに何回にも分けて流しても（表示の値のチャンクと混ぜても）同じ（`tests/peaks_patch.rs` の `incremental_patch_equals_compute`・`partial_patcher_over_many_streams`） |
| E47 | `CacheLease::set_extra`（M13 段 4）：extra は描いていない間の確保（`settle`）と持ち続ける対話の申告に入り、描く間の確保（`admit_cached`）にも足される。予算が足りなければキャッシュの上限を下げて場所を空け、extra を越えて伸ばさない。0 に戻せば上限も戻る（`tests/budget.rs` の `cache_lease_counts_the_extra`） |
| E48 | レシピのファイル（M14 段 1）：書いて読むと同じ（`Recipe` が等しく、書き直したバイト列も同じ）。正規でない JSON（整えたもの・キーの順の違い・BOM つき・並べていない結び付け・重なった `requires`・省いた項目・引数の整数を 16.0・-0.0 と書いたもの）も読め、書くと正規の形（読んだ文書は正規の形に往復させて持つので、読んだ `Recipe` は書いて読み直したものと等しい）。`requires` は文書から求めたものと同じで、違うファイルは拒否する。§4.3 の各段のエラー（Kura のレシピでない・新しすぎる schema（壊れているより先）・未知の種類と項目・未対応の操作（`requires` の食い違いより先）・新しすぎるバージョン・移せないバージョン・引数の型と範囲・固定の素材と Selection の入力・入力 2 つ・出力 2 つ・PerElement・Keep＋量子化・読み方の知らない項目・文書のスキーマと規則のバージョン・ノードの数・結び付けのエラー（ないノード・外したノード・ない引数・種類の違い・片方のエラー・重なり・全体と片方・65 個・長すぎる秒・N → 1 の結び付け）・名前と説明の長さと制御文字・大きすぎる・深すぎる・膨らむ数）が、それぞれ決めたエラー（コード）になる。ChaCha8 の壊し方（バイトの反転・切り詰め・断片の差し込み・型の入れ替え・入れ子 1〜150 段・上限の前後の長さ・数の書き換え、1,000 回）で落ちず、`Internal` にならず、読めたものは書いて読み直すと同じ。書けたレシピは必ず読め、読めたレシピは必ず書ける（深さの境と、正規の形でちょうど 4 MiB の境で、書く側と読む側が同じところで拒否する）。旧バージョン・移すバージョン・退役したバージョンの操作を含むレシピは読めてフラグ（`OpStatus`）が付き、旧バージョンの実装で適用される（`tests/recipe.rs`、旧バージョンのフラグは `tests/versions.rs` の `recipes_with_old_versions_load_with_notes`） |
| E49 | 末尾への連結の出力（M14 段 1）：レシピが Keep ならヘッドの形式・設定・量子化、To ならレシピのもの。Keep＋量子化・出力 2 つ・PerElement は拒否し、大きすぎれば `Limit`（`doc.rs` の単体テスト）。ランダムな base・レシピ（画像と音声、出力の形式・量子化つき、200 組）で、構造・ID・シード・`next_id`・出力が規則どおり（出力の ID はヘッドのもの。ヘッド・レシピの出力の ID は 0〜2）、継いだ文書の値が「量子化を外した base の値に、出力を継いだレシピを適用した値」と同じ、結合則（`compose(compose(a, r1), r2) == compose(a, compose(r1, r2))`）、空のレシピは base と同じ（`tests/recipe.rs` の `compose_follows_the_rules_on_random_documents`） |
| E50 | 結び付け（M14 段 1）：`instantiate` は同じ入力から同じ文書・同じ記録（2 回・並びを変えた一括・別のエンジンでも）。結び付けのないレシピは `compose` と同じ。設定の値が §4.3 のとおりに書かれる（格子は count を除いてそのまま、ピボットは切り捨て）。秒の修正が `round_half_even(ms·rate/1000)`（レート 8k・22.05k・44.1k・48k・96k、ms 0・1・5・10・15・30・999・1,500（22.05k・44.1k の 5・10・15・30 は丁度半分で、偶数へ下にも上にも丸まる）、終わりから）で、前に `audio.resample` があれば変えたあとのレートを使う。値がないと `Missing`、前に座標・時刻を変える操作があると `Moved`（外したノードは恒等、ヘッドの文書の操作は数えない）、長さが決まらないと `NoLength`、音声でないと `NotAudio`、範囲・検証を通らないと `OutOfRange`、前の部分が推論できないと `Invalid`。結び付けた文書を正規の JSON にして別のエンジンで読み直して描いた値・PNG と WAV のバイト列・警告が、エディタの経路（`EditSession` でヘッドを開き、レシピのノードを結び付けた値で足し、レシピの出力が To ならその形式を出力に置いて `render_cached`。Keep ならヘッドの出力に触らない）と同じで、出力の ID・形式・量子化・展開も同じ（E4 の延長。出力の形式・量子化つきのランダムなヘッドの文書と、格子・ピボット・ループ・秒・コマの時間を結ぶ決まったレシピ 8 つ。うち 2 つは結び付けたノードの後ろに `image.pad`・`image.fit_canvas`・`meta.anchor_pivot` を置き、計算した矩形・点の `image.canvas`・`meta.set_pivot` を並べた文書と同じ値になる。pad・fit_canvas を前に置くと `Moved`）。作り直しの見本集に、継いで結び付けた文書（画像は `image.pad` を含む）を凍結した（`tests/recipe.rs`・`tests/replay.rs`） |
| E51 | 相対の指定の操作（M14 段 1）：`image.pad`・`image.fit_canvas` は、入力の形から計算した矩形の `image.canvas` と値・メタデータ・警告・推論した形がビット単位で同じ（例のすべてと、ChaCha8 のランダムな大きさ・形式（Indexed8 を含む）・フレームの列・格子とピボットとスライスのあるシート・余白（負・比）・長さの 6 種・9 点・`fill`・`allowCrop` の 500 組。矩形の作れないものは推論で拒否する）。`meta.anchor_pivot` は計算した点の `meta.set_pivot` と同じ（トリムしたフレームを含む 300 組。画像の外は推論で拒否する）。余白 m（0 以上）と −m を続けると、元を全体の矩形の canvas に通したものと同じ（アルファのある形式は元とビット単位で同じ）。9 点の位置が床の規則どおり（差が奇数・偶数・負）。`allowCrop` がなければ縮む大きさは推論で拒否し（大きさの決まらない入力は実行で）、`keep`・`multipleOf`・`pow2`・`longest` はいつも通る。格子・ピボット・スライスが平行移動で写り、はみ出たものは警告付きで落ちる。0 以下・上限を超える大きさ、範囲の外の値、使えない比・倍数は、どの引数かを付けて拒否する（pad で両辺が同じだけ削りすぎ・足しすぎたら前の辺の引数）。大きさの決まらない入力（trim の後ろ）の pad は、等倍で描けるならプレビューのレベル 1〜3 でも描ける（レベルの余白は ⌈n/2^k⌉。`tests/preview.rs` の `pad_after_trim_draws_at_every_level`）（`tests/relative_ops.rs`、各操作の単体テスト、`geom.rs` の単体テスト） |
| E52 | 旧バージョンを見分ける API（M14 段 1）：試験用の登録表（今のバージョン・旧バージョン・実装を消して移すバージョン・旧バージョンへ移す古いバージョン・退役したバージョン）で、`Registry::status` が Current・Migrated・Legacy・Retired・未対応の操作・新しすぎるバージョンを返し、`resolve` の選ぶ実装のバージョンと `uses` が同じ。旧バージョンが今のバージョン以上なら登録で拒否する。本物の登録表で、旧バージョンは今のバージョンより小さい（`tests/versions.rs`・`op::tests`・`ops::tests`） |
| E53 | 引数の記述のフラグ（M14 段 1）：登録表のすべてのバージョンの記述で、矩形・大きさ（`Size`。M19 段 4）・区間・ブラシ・パレット・格子・単位が samples の整数・点は `source`（`meta.anchor_pivot` の `offset` だけは理由つきで `free`）、長さ・余白・キャンバスの長さは `ratio`、レベル・カーブ・チャンネルミキサーの行（M19）は `free`、ほかは `ratio` にしない。`binds` の種類と引数の種類の組が §7.2 の組に合い、結び付けを置く引数は表に 1 行ずつ（`tests/param_origin.rs`） |
| E54 | 表示だけの系列（M18 段 1）：試験のダイナミクスの操作 `test.dyn` のノードの圧縮量の系列を `Engine::stream_node_series` で流すと、全体と区間（チャンクの途中から・境の 2 フレーム・離れた 2 つ・最後の半端なチャンク）のどれでも、ノードの入力に素朴な参照（全体を先頭から順に流す）を適用した系列とビット一致する（窓は `stream_windows` のもの・窓の中で表を解き直さない・ノードの出力をキャッシュに入れない。リンク・先読み・C を割り切らない格子と、M/S・サイドチェーン・実物の格子の 2 つの引数で）。上流に状態を運ぶノード（`test.iir1`）があっても、流す前に解いた表を窓の中で解き直さない（表を解いた数が流す前後で同じ。キャッシュの上限が小さく、全体の窓の値で窓を描く途中に表が追い出されても）。表がキャッシュになければ流さずに `Unsupported`（`missing_port_solves` の出力の処理に表が 1 つ。`PresolveJob` で解いたあとは流せる）。系列を出さないノード（カーネルのない操作・系列のないカーネル・何も変えない引数・外したノード）は `Unsupported`。系列の見積もり（`EstimateSpec::series_area`）は出力のポートの見積もりより小さくなく、ノードの出力がキャッシュにあってもノードを描画に必要な量を数え（`tests/series_stream.rs`）、1・2 スレッドと大域のプールで流す間の確保のピークが見積もり ＋ 256 KiB の内（独立・リンク・格子 2C と先読み・M/S とサイドチェーン・3 チャンネル × 3 つの窓。`tests/series_heap.rs`）。カーネルの `render_series` は全例で、1 度に描いても 7 フレームずつ逆順に描いても（長い例は格子とチャンクの境の前後）参照と同じで、同じカーネルで続く区間を音と系列で交互に描いても同じ（`testing::dynamics` の単体テスト）。M18 段 5 で広げた：`audio.eq` v2 の動くバンドの系列（適用している利得の差）が素朴な参照（`testing::eq::reference_series`）とビット一致し（L/R・M/S・3 チャンネル）、並びの申告（`Op::series_layout`：バンドの番号・信号・掛かるか）がカーネルの系列の数と同じ。動くバンドのない v2 は `Unsupported`。入力・出力を添えた流し（`stream_node_series_with`・`SeriesExtras`）の系列・出力は、別々に描いたもの・ノードの値とビット一致し、確保のピークが見積もり（`series_area` ＋ 添える平面）＋ 256 KiB の内（`tests/series_heap.rs`） |
| E55 | コンプの静的な曲線（M18 段 2）：`audio.compress` に 1 kHz の正弦（48 kHz。−80 dB から 50 ms で dB に直線に立ち上げて 150 ms 保つ）を通し、最後の 10 ms の圧縮量の系列の平均が、クリーン・オプトは引数の曲線（Giannoulis ら 2012 の滑らかなニー・range）と、パンチは帰還の式（y = 曲線(x − y) を 2 分探索で解いたもの）と ±0.1 dB（attack 0.005 ms・release 2,500 ms。ピークの検出はピークのレベル、実効値の検出は実効値のレベル（ピーク − 3.01 dB）で照合する。スタイル 3・検出 2・しきい値 −40・−20・−6 dB・比 1.5・4・20・∞・ニー 0・12 dB・range 60・9 dB・水準 −50〜−1 dBFS の 8 つの 2,304 例。最大の差は 0.034 dB）（`ops::audio::compress` の単体テスト） |
| E56 | リミッターのトゥルーピーク（M18 段 3）：`audio.limit` の出力を `analysis::loudness::measure` で計測したトゥルーピークが上限を超えない（0 件）。コーパスは ChaCha8 の雑音・ナイキスト付近の正弦（0.45・0.49・0.4987 fs）・矩形（周期 7・16・33）・インパルス・全振幅の ±1 の交互・無音からの立ち上がり・EBU Tech 3341 の 15〜19 を +6・+12 dB（±1 で切る）・fixtures の音声 4 つ（掃引 16・24 ビット・モノラル・Vorbis 3 チャンネル）。引数は上限 −30・−1・0、入力の利得 0・12・24、先読み 0・0.1・5・20 ms、release 1・100・1,000 ms、リンク 0・50・100 のすべての組（324）で、合成の信号はレート 44.1・48・96 kHz とチャンネル 1〜3 を組の番号で回す。下げすぎない：定常の 1 kHz の正弦は後半のトゥルーピークが上限の −0.1 dB 以内。計測（`e56_statistics`）は修正した回数の分布・まとめて下げたブロックの数・上限との差の最大を出す（`tests/limiter.rs`） |
| E57 | ダイナミック EQ の値の規約（M18 段 4。`tests/eq_dynamic.rs`）：(1) 静的な曲線：先頭の 0.2 秒でなめらかに立ち上げた定常の正弦（attack 0.1 ms・release 2.5 秒。周波数はサンプルの格子とずらす：ベル 1 kHz を 1,003 Hz、ローシェルフ 2 kHz を棚の中の 251 Hz、ハイシェルフ 1 kHz を 8,111 Hz で）の後半の出力の利得が、検出の水準（振幅 × 検出のフィルタの応答）を式どおりに書いた曲線（ニー 6 dB）に通した量で設計した段の応答と ±0.1 dB ＋ Δ/2（型 3 × 中心とその外（ベル 1 kHz を 2,003 Hz・ローシェルフ 2 kHz を 4,003 Hz・ハイシェルフ 1 kHz を 503 Hz。検出のフィルタが削る箇所）× 幅 −12・+9 × 比 1・4・100 × 水準 3（曲線の上・ニーの中・ニーの下端の近く）× レート 44.1・48・96 kHz の 324 組。最大の差 0.0123 dB）。M/S のバンドは M だけ（L = R）・S だけ（L = −R）の入力で同じ式どおりに動き、反対の信号だけの入力では入力とビット一致。自分の信号が小さく（−40 dB）反対の信号が大きい（−6 dB）入力では、動きを外した引数の出力とビット一致（検出は自分の信号だけ）。(2) しきい値より下（ニーの下端に届かない −60〜−30 dBFS の音）では、動きを外した引数の出力とビット一致。(3) 時定数：0 dBFS の正弦（しきい値 −60・比 100）の始まりから、格子ごとの利得が幅の 63% に届く格子が attack の −1〜+2 格子、−80 dBFS に下げてから 37% に戻る格子が release の −1〜+2 格子（48・96 kHz、attack 2〜20 ms・release 100〜500 ms・幅 −12・+9）。急に始まる正弦は検出のフィルタの過渡が定常の振幅を超え、遅い release がそれを保つ。周期がサンプルの整数倍の正弦（48 kHz の 8 kHz）は、サンプルのピークが真のピークより最大 1.25 dB 低い。どちらも試験の作りで避けた |
| E58 | 調整の表の操作（M19 段 1。§19.2・§19.10）：7 つの操作（露出・トーン・レベル・カーブ・反転・ポスタリゼーション・しきい値）のゴールデン（`goldens/adjust.*/v1.jsonl`。浮動小数の 4 つはターゲットごと、整数だけの 3 つと恒等の引数は `*`）と適合（例・引数のファズ・`reach_is_sound`・レベルの推論）。性質：恒等の引数は入力そのもの（タイルを共有）／露出・トーン・レベル（ob ≤ ow）・y の減らないカーブの表は単調（トーンは ChaCha8 の 200 組と ±100、レベルは ChaCha8 の 120 組（γ の両端 0.1・10 と、入力の黒と白の差が許す最小の 0.5/255 ちょうどの組を含む）を 8・16 ビットの表のすべての項目で。チャンネルを先に全体を後に適用することは、順で値が変わる組を手計算で求めた値と比べる）／カーブは点を通り、区間の値は両端の y の間（ChaCha8 の 400 列）／ポスタリゼーションはちょうど n 種類の値で 0 と M が動かない／しきい値は整数の輝度で分かれる（16 ビットはしきい値の 257 倍）／Indexed8 に適用した値（番号はそのまま）は Rgba8 に広げてから適用した値と同じ色（複数のタイルの Indexed8 の例 `adjust.posterize` の `indexed-across-tiles` で、範囲の描画の継いでからパレットを替える経路も通る）／グレーの入力の出力の形式は引数ごとに決めた形式（R・G・B のどれかを変えるレベル・カーブだけ RGB に広げる）で、グレーのまま描いた値も (v, v, v, a) と読んで、RGB に広げてから適用した値と全チャンネルで同じ（Gray8・GrayA8・Gray16・GrayA16 × 12 の引数）／レベルの範囲（入力の黒と白の差 0.5/255 は隣り合う 8 ビットの値 255 組で通り、同じ値・逆は拒否する）。線形光の部品の切り出しでリサイズのゴールデンは変わらない（`ops::adjust` の単体テスト・`imaging::lut`・`tests/golden.rs`） |
| E59 | 色の調整（M19 段 2。§19.2・§19.10）：5 つの操作（ホワイトバランス・色相彩度明度・自然な彩度・カラーバランス・チャンネルミキサー）のゴールデン（`goldens/adjust.*/v1.jsonl`。恒等でない引数はターゲットごと、恒等の引数（色相彩度明度の調整の 0・ミキサーの色のモードの単位の行（隠れたグレーの行は見ない）・カラーバランスの 9 つが 0（輝度を保つかによらない）・ホワイトバランスと自然な彩度のどちらも 2 つが 0）は `*`）と適合（例・引数のファズ・`reach_is_sound`・レベルの推論・E32）。性質：ホワイトバランスの倍率は灰色の輝度を保ち（Σ w_c·f_c = 1）、色温度 ±100 で R/B が 2^(±2k_t) 倍、表は `encode(f32(min(dec[c]·f, 1)))` で単調／色相の回転の S は行の和 0・wᵀS = 0、回転と彩度の行列は灰色と輝度を保ち、180° を 2 回で元に戻り、H(50)·H(70) = H(120)、w を Filter Effects の係数にした S は仕様の 9 つの値（丸めの 1.5e-3 まで）、彩度 −100 は輝度の灰色、色相 +120° は赤を緑の側へ回す／CSS Color 4 の HSL → RGB の値（原色・色相 360 = 0・hsl(30 100% 25%)）／自然な彩度は ChaCha8 の 2,000 組で [0, 1] を出ず、輝度からの向きと輝度を保ち、彩度の低い色ほど強く効く。最大・最小のチャンネルだけで求めた F_max はすべてのチャンネルの上限の最小とビット単位で同じ（10 万組）／カラーバランスの重みは範囲に効き、輝度を保つと切る前の輝度が入力と同じ／ミキサーの単位の行は値を変えず、行の入れ替えでチャンネルが入れ替わり、行の範囲の外・欠けた項目・未知の項目を拒否する／パレットに適用した値は Rgba8 に広げてから適用した値と同じ色／グレーの入力の形式は引数ごと（ホワイトバランス・カラーバランス・色付け・ミキサーの色のモードは RGB に広げ、色相彩度明度の調整・自然な彩度・ミキサーのモノクロはグレーのまま）で、色相彩度明度の調整の行列（f64 では行の和がちょうど 1 にならない）だけは、明度も動かすと、RGB に広げてから適用した値の G・B が四捨五入の境で 1 まで違ってよい（R とアルファ、明度 0 の引数はちょうど同じ）／5 つの操作をエンジンで描いた画素が、式を別のツールで計算した 9 組の値と同じ（チャンネルの対応を見る）（`ops::adjust` の単体テスト） |
| E60 | 効果（M19 段 3。§19.4・§19.10）：4 つの操作（ガウスぼかし・アンシャープマスク・ビネット・ノイズ）のゴールデン（`goldens/filter.*/v1.jsonl`。ノイズの全例と恒等の引数は `*`、ぼかし・アンシャープ・ビネットの非恒等例はターゲットごと）と適合（例・引数のファズ・`reach_is_sound`・レベルの推論・小数 `Unit::Px` の縮小確認・`work_bytes_are_declared_where_values_are_multiplied`・E32）。性質：`Reach::Neighborhood` の対称拡大・あふれフォールバックおよび上流局所編集（`paint.actions` → ぼかし／アンシャープ）での `Engine::delta`・`render_view` の継ぎはぎ一致（E31 結合）／ぼかしの乗算逆数除算と符号化表の一致、重み和 2^16、`pick`・`base`・中止の事前検証、一様な不透明画像の不変（σ < 2・σ ≥ 2 とも）、偶数 `d` の端での鏡対称、透明画素の色滲みなし、大半径の縦帯部分描画（単一・縦穴あき・L 文字・複数列）と全体描画のビット一致／アンシャープマスクの一様不変・アルファ不変・高しきい値不変・`radius = 0.1` の `Engine::plan_level(3)`（< 0.1）での安全な計画と描画／ビネットの短絡パス（`s_lo`・`s_hi`・`e == 0` コピー）と素朴式の全組合せビット一致（`feather = 17`・`33` 等の非 2 冪を含む）／ノイズの行先頭からの順次読みと画素ごと `rng_at` のビット一致（タイル境またぎ含む）、標準偏差 `0.25·amount/100·M` との一致、極小 `amount > 0`（サブノーマル含む `preview_params` の非恒等維持）でも推論どおり形式を広げること、プレビューレベル 1・2 での標準偏差一致（`preview_noise_matches_stddev`）／`Tables::encode` 高速化表が全しきい値 ±1 ULP・特殊値・100 万点で `encode` とビット一致／`mem_smoke` の大半径ぼかし（常時ケースおよび 24MP・σ=250 の Rgb8・Rgba8 ケース）が見積もり × 1.25 ＋ 4 MiB 以内（`ops::filter`・`imaging::linear`・`render::region` の単体テスト、`tests/{region,delta,preview,golden}.rs`、`kura-devtools` の `mem_smoke`） |
| E61 | 任意の角度の回転（M19 段 4。§19.5・§19.10）：`image.rotate` v1 のゴールデン（`goldens/image.rotate/v1.jsonl` 11 行。90° 倍数 5 例は `*`、任意角 6 例［鈍角 `-125°` 含む］はターゲットごと）と適合（例・引数のファズ・`reach_is_sound`・`region_equals_full_crop`・`work_bytes_are_declared_where_values_are_multiplied`・`ParamSpec.hidden` と `ParamKind::Size => Origin::Source` の適合・レベルの推論・E32）。性質：`lanczos3` 加法定理＋`f > 0.5` 折り返しの重みが素朴 `sinc(d)·sinc(d/3)` と一致し、`u ∈ [-2^-53, 0)`・`g ≤ 1e-15` で `NaN` を起こさず左右ビット対称／出力大きさの `±θ`・`180° − θ` 対称性（`atan2(3, 4)` 度・`3×1` 含む）・`1×1`・ゼロ入力防御・90° 倍数の整数式／`0°`（`size: None`）がタイル共有恒等／`size: None` の `±90° expand` と全 `canvas` の `±180°` が `image.rotate90` と画素・形式・メタデータ（`SpaceMap::Affine`）ともビット一致／高速内部パスと境界安全パスの全形式（`Gray8`・`GrayA16` の `ch == 2` パス含む）・全モードビット一致、一様画像の不変、透明領域の色滲みなし／極端アスペクト比 `expand` の `Limits` 事前拒否・`Dim::AtMost` 入力の `crop` 非単調性に対する保守推論・小入力＋大 `size` での安全確保／`Reach::Rotate` の逆写像・順写像（全 6×6 タップ被覆、`crop` 端接触時の保守出力全体フォールバック）と上流 `paint.actions` からの `Engine::delta`・`render_view` 継ぎはぎ一致（E31 結合）／`preview_params` の 0°・±180°・±90° keep/expand での `size: None` 保持と `AtMost` 対応、E32 プレビュー近似精度（`preview_approximates`・`preview_rotate_approximates`）／`mem_smoke` の回転ケース（常時＋24MP `crop`/`expand` `lanczos3`）が見積もり × 1.25 ＋ 4 MiB 以内／フロントエンドで `size` が非表示で `size` の検証指摘がノードの `role="alert"` として表示されること（`ops::image::rotate`・`render::region` の単体テスト、`tests/{conformance,param_origin,region,delta,preview,random_docs,e4,golden}.rs`、`kura-devtools` の `mem_smoke`、`opsCatalog.test.ts`・`OpsPanel.test.tsx`） |
| E62 | ヒストグラムと自動補正（M19 段 5。§11.3・§12.7・§19.3・§19.10）：`image.histogram` v1 の解析ゴールデン（`goldens-analysis/image.histogram/v1.jsonl` 6 行すべて `*`）と `adjust.auto_levels` v1（`goldens/adjust.auto_levels/v1.jsonl` 5 行、ターゲットごと）・`adjust.auto_white_balance` v1（`goldens/adjust.auto_white_balance/v1.jsonl` 6 行、`amount == 0` は `*`、他はターゲットごと）のゴールデン・適合（`analysis_conformance`・`analysis_ops` の E26 対の表／`FAKES`／`EMPTY_PLAN`／`DIRECT_NG`・`current_ops_declare_the_current_analyses`・`math::log2` 凍結ビット）。性質：`image.histogram` が全 9 形式で 16 ビット元 `a == 0` 除外＋`luma(down16(..))`・グレー R=G=B=Y・Indexed8 パレット畳み（未使用パレット除外で Rgba8 展開と一致）・`count_partial` の未完タイル拒否を満たす／自動レベルの `u128` 計算・`count == 0`／`b_hi <= b_lo` 恒等・`perChannel` と `master`・`adjust.levels` とのビット一致／自動 WB のクランプ前 `t_T` による `t_U` 算出・線形平均均衡・`adjust.white_balance` とのビット一致・グレー入力のグレー維持と `amount == 0` 恒等・Indexed8 パレット一致／案 1 `Preview::ScaledFullAnalysis` の全トポロジ（先頭自動・無効ノード挟み・連続自動・`paint`→自動・グレー→自動 WB・タイトキャッシュ追い出し後の高速パスと `SEAM_NODE` ヒット＋解析ミス・`estimate` 高速パス非過大計上・`verify_hits: true`・`LevelFallback::Analysis` 温存・E32 近似精度）／エディタ `Step::AutoAdjust`（プール外 `admit_preview`・`render_area`・`adjust.levels` の RGB リセット・1 操作確定と 1 回の Undo・`edit_step` 経由）と `edit_histogram`（長辺 ≥ 512 px 最も粗いレベル・`SEAM_NODE` `cache.last` 保護・キャンセル中断と古い `rev` 破棄）／フロント［自動］ボタンの 1 枚画像限定表示・送信・`histogramEdit` ストア動作（`analysis::image::histogram`・`ops::adjust::{auto_levels,auto_white_balance}` の単体テスト、`tests/{analysis_conformance,analysis_golden,analysis_ops,golden,preview}.rs`、`kura-core` `edit::editor::tests`、`ImageParts.test.tsx`・`editorStore.test.ts`） |
| E63 | 疎なゼロタイル・`image.blank` v1・任意入力ポート・`layer.blend` v1（M20 段 1。§20.1・§20.10）：`image.blank` v1（`goldens/image.blank/v1.jsonl` 5 行すべて `*`）・`layer.blend` v1（`goldens/layer.blend/v1.jsonl` 6 行すべて `*`）のゴールデン・適合（0〜N 入力へ一般化した `conformance`・`region`・`preview`・`cache`・`budget`・`e4`・`analysis_ops`・`fuzz_smoke`、`optional_ports_are_only_trailing`）。性質：24MP の透明 `image.blank` が全タイル `Tile::Zero` で `NodeCache` 計上 0 B・CoW 実体化と `compact_tile`/`update_tiles` 再圧縮・Straight Alpha `α = 0, RGB != 0` の `Tile::Data` 保持・`holes` 境界での `is_zero_tile` 記録と `shares_tile`/`delta::refine` 非誤認・`RasterBuilder` と `from_rows` のダイジェスト一致／`image.blank` の `Indexed8`・0 サイズ・上限・無効色・`enabled = false`（`compile`・`EditSession`）拒否と `Plan::space_chain`/`time_chain` の 0 入力境界安全／`PortSpec.optional` の末尾連続登録検証と `layer.blend` の入力数・`Gray8`/`Gray16` マスク形式検査／`layer.blend` の出力形式昇格表（不透明 `base` 維持）・独立 `u128` 参照式との全形式・オフセット・マスクでのビット完全一致・不透明黒 `Tile::Zero`（`Rgb8`/`Indexed8`）の非短絡・任意オフセット（最大 4 タイル重なり）と `opacity == 0`・ゼロマスクでの `base` タイル `Arc` ゼロコピー共有短絡・メタデータ引き継ぎ／`top`・`mask` ブランチを持つ `layer.blend(enabled = false)` の `render`・`render_cached`・`render_area`（未使用枝 3 ノードスキップ）・`estimate` パススルー／`NodeCache` 0 バイト不変条件（`capacity == 0` 非保存・`set_capacity(0)` 全追い出し・`MAX_ENTRIES` 上限・`unregister_external` の `Arc::ptr_eq` 優先識別）／フロント `addableOps` の単一必須入力ガード（`value::raster`・`render::cache` 単体テスト、`tests/m20_stage1.rs`、`opsCatalog.test.ts`・`Editor.test.tsx`） |
| E64 | 入力ごとの `Reach`・`render_area`・`delta` の多入力対応（M20 段 2。§20.2・§20.10）：`Reach::Empty`・`Op::reach_for`（`layer.blend` の `port 0 → Same`、`port 1 → opacity == 0` で `Empty`・確定サイズで `Affine(translate(ox, oy))`［確定 `mask` 時は `out_size = min(base, mask)`］・`AtMost` で `Global`、`port 2 → opacity == 0` で `Empty`・確定サイズで `Affine(translate(0, 0))`・`AtMost` で `Same`）・`layer.blend` の `effect` / `param_change`（`active_area` による配置矩形交差絞り・`offset` 移動時の旧矩形 ∪ 新矩形）。性質：全入力ポート `0..inputs.len()` の `reach_is_sound`（ポート別依存外破壊＋全ポート同時穴あき `apply_region` 非読み出し）、`top`/`mask` 非交差領域および `opacity == 0` での上流ぼかし 0 タイル化・部分タイル交差での上流部分描画、ダイヤモンド共有・多段レイヤー・一部 `Global`/`AtMost` ブランチでの `render_area` / `render_view` 完全一致（`fallbacks == 0`・`rebased == 0`）、`top`/`mask`/`base` 局所編集・`opacity`/`offset`/`enabled`/形式変化/`Indexed8` パレット変更/複合操作の `Engine::delta` 健全性と締まり具合（遠方タイル再利用）、ランダム分岐 DAG（`testing::region::random_dag`・`random_dag_edit`）での E18/E31 検証（`render::region` 単体テスト、`tests/region.rs`、`tests/delta.rs`、`tests/m20_stage2.rs`） |
| E65 | `plan_level` の分岐 DAG 対応（M20 段 3。§12.7・§20.3・§20.10）：`LevelFallback::NotLinear` 撤廃、ユーザーノード予約上限 `MAX_USER_NODE_ID = u32::MAX - 0x10000` による合成継ぎ目非衝突保護（`doc::load`・`check_structure`・`push_linear`・`compose_at`・`Edit::AddNode` で予約帯拒否、上限ちょうど `MAX_USER_NODE_ID - 1` は無衝突通過）、2 パス `full_set` と境界ポートごとの共有 `Downscale`（`LevelPlan::seams`・`Plan::seam_node_ids`）、ブランチ別 `Indexed8` 処理、`SeamLastGuard` 複数継ぎ目保護（`NodeCache::seam_last_ids` ∪ `plan.seam_node_ids()`）と `compile_port_plan` 到達可能入力射影（`Plan::input_ids`・`plan_inputs`）。性質：多段メインチェーン＋`image.blank` 疎枝＋複数入力＋`offset` `layer.blend`＋任意 `mask`＋`gaussian_blur`＋`image.rotate` のレベル 1〜3 決定性（1/3/16 スレッド）・近似誤差・レベル 0＝`render` 一致・保存／スポイト／ダイジェスト拒否、0 入力 `image.blank` 単独文書の継ぎ目 0 個計画、ダイヤモンド `blend(base, auto_levels(base), mask)`（`Input(0)`・`exposure` とも）で共有 `Downscale` 高々 1 個・引数ドラッグ時再解析 0／再縮小 0、複数継ぎ目文書で上のブランチ追記時にメインチェーン継ぎ目がキャッシュヒット・上のブランチのみ差分再縮小（`verify_hits: true`）、2000×1500 `Rgb8` メインチェーン＋`Indexed8` スタンプブランチ（直接および `palette.replace` 経由）のレベル 2 維持と最終出力 `Indexed8` の `LevelFallback::Indexed` 維持、ランダム DAG 60 件（180 描画）での `check_levels`・1/16 スレッド一致、`kura-core` での 2 継ぎ目 `histogram`／`compare_view`（`unpin_after` 含む）保護および複数入力 `compile_port_plan` 動作（`tests/m20_stage3.rs`、`tests/preview.rs`、`kura-core` `edit::editor::tests`） |
| E66 | キャッシュ戦略・DFS トポロジ順の見積もり・予約枠見直し（M20 段 4。§20.4・§20.10）：`NodeCache` の合流先非編集側入力ピン保持（`focus` から出力へ至る経路上にある有効な多入力合流ノードのうち、`focus` 順方向到達集合 `affected` に含まれない入力ポートを最短ホップ順・ポート番号順で優先ピン。レベル 0 はキャッシュ上限の 50%、レベル 1〜3 は上限の 75% の安全弁を `pin_before`・`unpin_after` 双方で適用）、`compile`・`compile_snapshot`・`plan_level` での決定的反復後行 DFS トポロジ順正規化（`dfs_order`）、疎な全ゼロ `image.blank` の `Op::output_bytes == 0` 見積もり。性質：10・20 レイヤー DAG の最上段 `focus` 連続編集で下層再計算 0 回（レベル 2 `render_cached`・レベル 0 `render_view`）、レベル 0 小容量キャッシュで直近メインチェーン優先ピンと 50% 安全弁による `admit_cached` 非破綻、ダイヤモンド `blend(exp, auto_levels(exp), mask)` での `affected` 判定正確性（`focus=exp` で `auto_levels` を誤ピンせず `mask` のみピン）、幅優先 24MP 10・20 レイヤーの `estimate.peak` が DFS 順と完全一致かつ $O(1)$ 不変・5,000 ノード線形チェーンの非再帰安全性、24MP 10/20 レイヤー `mem_smoke` と `default_reserved`（1 GiB 維持）の実測検証（`tests/m20_stage4.rs`、`tests/budget.rs`、`kura-devtools` `mem_smoke`） |
| E67 | `EditSession` の DAG ブランチ操作（M20 段 5。§12.12・§20.5・§20.10）：既存線形 3 操作（`AddNode`・`RemoveNode`・`MoveNode`）のメインチェーン互換維持（ブランチを持つ `layer.blend` のブランチごと DFS 移動・ダイヤモンド分岐点の削除／循環移動拒否）と最小 DAG 構造の編集操作 5 種（`InsertSubgraph`［`SubgraphPort`・`SubgraphNode`・`SubgraphSplice::{Output, NodeInput, ReplaceConsumers}`］・`RemoveSubgraph`・`RewireNode`・`AddInput`［`reuse_existing`・`Committed.created_input`・`Snapshot::find_input`］・`RemoveUnusedInputs`）。性質：レイヤーブランチ追加・ブランチ上 `AppendItems`/`SetParam`・メインチェーン 3 操作・マスク任意ポート着脱・レイヤー順入れ替え・M21 マスク付き調整ダイヤモンドの 1 操作挿入／1 回の Undo・`RemoveSubgraph` による共有メインチェーン／共有ブランチ／無関係ノード保護とプライベート上流枝一括回収・`AddInput`/`RemoveUnusedInputs`（`Primary` 絶対保護）と Undo/Redo 復元・不正手（閉路・ブランチノードメインチェーン操作・0 入力根・型不一致 `preview_if`・`MAX_USER_NODE_ID`/`max_nodes` 超過）での無汚染拒否・ブランチ上巨大 `paint.actions` の `Snapshot::shares_node`（`Arc<SNode>`）および `Plan::shares_node`（`Arc<PlannedNode>`）共有維持、全 15 操作のランダム編集列での E33 素朴参照モデル完全一致と E4 エディタ／一括経路（計画・ダイジェスト・警告・PNG バイト列）完全一致（`tests/m20_stage5.rs`、`tests/session.rs`、`tests/e4.rs`） |
| E68 | 色の管理（M20 段 6。§5.2・§20.6・§20.10）：文書スキーマ `3 → 4` 移行（`working_color_space: None` 無変換・E34 `doc_parts` 凍結ハッシュ不変）、`imaging::color` の Matrix+TRC（`curv` `n=0/1/2..=65536`・`para` 0..=4・厳密 D50 白点正規化・二重色順応なし・`crate::math::pow` のみ）による 4 標準色空間（sRGB・Display P3・Adobe RGB・ProPhoto）および macOS 実機 ColorSync プロファイル間の白点・無彩色グレー軸保存・色域外 `[0, 1]` クランプ・アルファ保持・1/16 スレッド決定性、異色空間の複数入力（Adobe RGB＋sRGB＋ProPhoto）の `WorkingColorSpace::DisplayP3` 境界変換＋`layer.blend`＋線形光調整での警告なし＆全経路（`render`・`render_cached`・`render_area`・`spoit`・`plan_level`）一致、CLUT・CMYK・破損・特異行列・非 D50 和・不正 TRC の無変換フォールバック＋`ColorSpaceAssumed` 警告 1 回、`Gray*`・`Indexed8`・`Frames` 対応、`working_color_space` 切替時の `NodeCache` 非誤ヒット・`Engine::delta == Area::All`・`Edit::SetWorkingColorSpace` Undo/Redo、`color.convert` v1（ゴールデン・範囲描画・縮小レベル）と `kura-core` 新規オープン既定色空間選定、`fuzz_icc` 破損耐性（`tests/m20_stage6.rs`、`imaging::color::tests`、`kura-core` `display_p3_view_info_and_png_tile_icc`、`goldens/color.convert/v1.jsonl`） |
| E69 | マスクノード前半 4 種と `Reach::Empty` 最適化（M21 段 1。§21.1・§21.2・§21.9）：`Fingerprint::of_shape`（`kura-fp-shape-v1`）と `is_shape_only_empty_port`（`node.enabled` かつ `!node.lifted` かつ `Dim::Exact` かつ `port > 0` または `MetaAccess::Write` かつ `reach_for(port) == Reach::Empty`）、`draw_miss` の `holes_read` キャッシュ汚染防止、`plan_level` の `Dim::Exact` `full_set` 閉包除外＋パス 2 `SeamBuilder` 共有 0 入力 `image.blank` ダミーキャリアと孤立ノード剪定、`FixedRect`・`FixedPointList`（zigzag LEB128＋base64url 正規形・上限文字数前検査）・`ChunkedList<T>`・`ParamKind::{FixedRect, FixedPath, MaskStrokes}`（E53）・`Raster::share_tile`、`mask.shape` v1（`empty`/`rect`/`ellipse`/`path`、`1/512 px` 256 ビット整数楕円 AA、`i128` `div_round_half_even` パス交点、非 AA 画素中心点包含、`path` の `Op::work_bytes` と `try_reserve_exact`・`u32` 添字化）・`mask.paint` v1（`Gray8`/`Gray16` 専用、`MetaAccess::Map`、`paint::stroke`・`AppendItems`・`apply_appended` E21 共有、並列減算ゼロタイル非実体化）・`mask.combine` v1（`add`/`subtract`/`intersect`・8+16→`Gray16`・`Tile::Zero`/`Share`/`ShareTile` 短絡）・`mask.refine` v1（正 8 角形 4 パス単一窓クランプ VHGW［全半径 $r=1..=100$・穴なし］→ `blur_core` `BlurSpace::Encoded`［併用 `apply_region` ハロー重複排除＋`blur_support` 部分矩形計算］→ `invert`）。ゴールデン 4 種（計 15 行）・素朴参照一致・4 タイル幅ハロー穴回帰・偽 `Reach::Empty` 非汚染回帰・24MP `mem_smoke`（`tests/m21_stage1.rs`、`ops/mask/*`・`paint/points.rs` 単体テスト、`kura-devtools` `mem_smoke`、`opsCatalog.test.ts`） |
| E70 | マスクノード後半 4 種と `Downscale` ゼロタイル短絡（M21 段 2。§21.3・§21.9）：`mask.wand` v1（`paint::fill::fill_mask`・`fill_work` 共有、全 9 形式、`Indexed8` `tolerance == 0` 強制・非ゼロ `BadParams` 拒否、`contiguous: true` は `Preview::FullOnly`・`false` は `Preview::Scaled`［等倍画像内のみクランプ・画像外座標維持］、画像外 `Tile::Zero`・ヒープ 0 B）、`imaging::resample::smooth` ゼロタイル短絡（フィルタサポート窓全 `Tile::Zero` タイルのみ O(1) で `Tile::Zero` 化、`Indexed8` 非ゼロパレット 0 非誤短絡、`Box`/`Bilinear`/`Lanczos3`・タイル境界ハローで短絡なし実装と 1 ビット完全一致）、`mask.color_range` v1（全引数 `Origin::Free`・`color` 3 要素 RGB8・透明除外・16bit `× 257`・整数ユークリッド距離＋線形フェザー単調性・範囲描画）、`mask.fill` v1（`over` の `layer.blend` v1 完全一致、`replace` 乗算済み重み補間［透明下地黒フリンジゼロ］、恒等時形式維持・形式昇格規則・マスク外 `base` タイル O(1) 共有・不透明黒 `Tile::Zero` 非誤短絡・形式変化時 `delta == Area::All`）、`mask.erase` v1（不透明形式の自動アルファ昇格・恒等時形式維持・新規完全消去 `[0,0,0,0]` ゼロタイル再圧縮・既存透明 RGB 保持）。ゴールデン 4 種（計 16 行、すべて `*`）、マスク付き調整ダイヤモンド（`mask.wand`/`mask.color_range` → `mask.refine` → `layer.blend`・`mask.fill`・`mask.erase`）の E18/E31/E32（1/3/16 スレッド決定性）/E4 結合・`random_dag` 拡張（`tests/m21_stage2.rs`、`imaging::resample::tests`、`tests/{region,preview}.rs`、`opsCatalog.test.ts`） |
| E71 | メインチェーン単位 `BackboneUnit`・レシピ・一括の DAG マスク対応（M21 段 3。§4.3・§21.4・§21.9）：`doc.rs` 共通の `BackboneUnit`（合流代表 `layer.blend`・`mask.fill`・`mask.erase` のプライベートブランチと全 `entry_ports` 抽出、非単位の共有ブランチ・古いメインチェーン境界跨ぎ・複数出力・孤立参照を `BadGraph` で無汚染拒否）による `Edit::{AddNode, RemoveNode, MoveNode}`・`doc::compose_at`（メインチェーン境界 `0..=backbone.len()` への DAG レシピ途中挿入・DFS 整列、`doc::compose` は非メインチェーンルートの末尾への連結と E49 結合則を維持）・`doc::backbone_prefix` の一般化、`Recipe::from_doc` の未到達孤立ノード（0 入力 `image.blank`・外された合流ブランチ）および未使用非主入力の自動剪定（到達可能な 0 入力欠落は `BadGraph`、剪定先結び付けは `BadParams`）、`recipe/bind.rs`（`Engine::instantiate`・`Engine::instantiate_at`・上流到達抽出 `prefix_for`）のシフト後 `NodeId` 結び付け解決、`kura-core` `Step::ApplyPreset` のマスク文書途中挿入対応。E33 素朴参照モデル拡張（`m21_backbone_unit_random_sequences_match_model`）・E4 `BackboneUnit` ランダム編集列一致・B19（異サイズ・5 形式でのマスク調整／`mask.fill`／`mask.erase` 一括とエディタ保存の E4 バイト一致・`.kurarecipe` 往復・1 vs 4 スレッド決定性）・C7（`precheck` 形式拡張 2 倍／3 倍・JPEG `Loss::Alpha`・`mask.wand`/`mask.refine`/`mask.shape(path)` `work_bytes` 狭予算 `TooLarge`・`Audio`/`Frames` `NotApplicable` 一致）（`tests/m21_stage3.rs`、`tests/{session,e4,m20_stage5}.rs`、`doc::tests`、`kura-core` `edit::{batch_tests,editor::tests}`） |
| E72 | `layer.blend` v2（全 20 モード・`over`/`atop`/`mix`）とスキーマ 5 非描画 `NodeMeta`（M22 段 1。§22.1・§22.2・§22.8）：`layer.blend` v2 ゴールデン（`goldens/layer.blend/v2.jsonl`、整数 15 種は `*`・`softLight` と HSL 4 種はターゲットごと）・`Op::migrate(1)` による `goldens/layer.blend/v1.jsonl`（6 行）1 ビット完全一致＆v1 での v2 専用引数拒否（`UnknownVersion`）・`imaging/blend.rs`（`aseprite-kura-dec/1`）非干渉。性質：全 20 モード × 8/16 ビット × 全画素形式での W3C/PDF 1.7 独立参照式との一致、`0/0`・半透明・グレー・オフセット・マスク・`ClipColor` 上下端（`NaN`/`±Inf` 0 件）境界、`composite = "atop"`（$\alpha_o = \alpha_b$・$\alpha_b = 0$ の `[0,0,0,0]` と `base` ゼロタイル短絡）、`composite = "mix"`（`mode == "normal"` かつ `offset == (0,0)` 限定、`active_area = base ∩ mask`、`top` ゼロタイル非素通し短絡、$t_p = 1$ の `Tile::Zero` 維持と端タイル実矩形一致限定 `ShareTile`、$0 < t_p < 1$ の $\alpha$ 減衰、不透明維持は両方不透明かつ確定 `w_top >= w_base && h_top >= h_base` のみで他はアルファ昇格）、全モードでの E18/E31/E32（1/3/16 スレッド一致）。スキーマ `4 → 5` 移行・`Node.meta: Option<NodeMeta>` の空正規化と E34 既存 `doc_parts` ダイジェスト不変、長さ上限・制御文字拒否（`BadGraph`）、`Edit::SetNodeMeta` の `Engine::delta == Area::Empty`（再描画 0 タイル・キャッシュヒット 100%）・Undo/Redo、`Edit::SetMultiParams` の原子性・プレビュー／マージ／1 回の Undo・エラー時無汚染（`tests/m22_stage1.rs`、`ops/layer/blend.rs`・`session/` 単体テスト） |
| E73 | レイヤー文書構造・`ChainTarget` チェーン編集・描画ルーティング・結合／平坦化・レイヤーサムネイル（M22 段 2。§22.3・§22.8）：画素・画像（`InputRole::Fixed`）・調整・分離グループ・通過グループ・クリッピング（基底をキャンバス寸法の疎 `image.blank` 上へ `offset` 配置してキャンバス座標で `composite = "atop"` 合成する座標不変条件）の構築・認識・表示 ON/OFF・不透明度・モード切替・マスク着脱・グループ化／解除。性質：`ChainTarget` による親メインチェーン／グループ内子チェーン／クリッピングチェーンでの追加・削除・複製・並べ替え・階層跨ぎ移動の 1 回の Undo と E33 素朴参照一致、画素レイヤー選択時の `paint.actions` 逆写像追記および `image.resize` 拡大縮小後の下流キャンバス座標 `paint.actions` 追記、軸平行拡大縮小（`image.resize`＋`offset` 1 操作更新）と通過グループ移動の一括 `offset` 平行移動、下のレイヤーと結合／選択結合／画像を統合の決定的可逆 PNG（`png-kura-enc/1`・作業色空間・8/16 ビット保持）`InputRole::Fixed` 置換とセッション内 1 回の Undo・破棄／Undo 後一時ブロブ解放による `unreferenced == 0` 厳守・保存時 `item_version_inputs` 保護、レイヤーサムネイル `kura://`（32 MiB 予算・lock-free・`relieve` 優先解放）、E18/E31/E32/E4 結合（`tests/m22_stage2.rs`、`kura-core` `edit::editor::layer_tests`） |
| E74 | PSD・Aseprite のレイヤー展開読み込みと複数 `Primary` スロット・1 パス一括口（M22 段 3。§22.4・§22.8）：`DecodeOptions::layer`（既定 `{}` 時の正規 JSON・`options_digest`・既存平坦デコード 1 ビット不変）、`Decoder::{shapes_batch, decode_batch}` 1 パス一括読みと個別 `decode` の 1 ビット完全一致、`EstimateSpec` 同一ファイル `file_len` 重複排除（100 レイヤー PSD で 1 回分計上）、複数 `InputRole::Primary` スロット対応（`save::check_doc`・`revert`・`versions::check_invariants`・削除レイヤースロット剪定・`RemoveUnusedInputs`・`Recipe::from_doc`）。`PsdCodec` の Raw(0)/RLE(1)/ZIP(2)/ZIP+予測(3)・8/16 ビット `Lr16`・外接矩形 `offset`・ユーザーマスク `-2`・`luni` UTF-16BE 日本語名・`lsct`/`lsdk` 分離／通過グループ・クリッピング・ICC `1039`・未対応要素検出通知と「合成済み 1 枚画像として開き直す」・初回展開 `dirty = false`、1 コマ Aseprite のレイヤー／グループ展開と 2 コマ以上 `Frames` 維持、E29 作り直し照合・GC・保存・バージョンの復元・異常 PSD ファズ耐性（`tests/m22_stage3.rs`、`codec/{psd,psd_layers,aseprite}.rs` 単体テスト、`kura-core` `edit::editor::layer_io_tests`） |
| E75 | レイヤー付き PSD 書き出し `psd-kura-enc/1` と往復・焼き込み・IPC（M22 段 4。§22.5・§22.8）：`psd-kura-enc/1` の 8 ビット直接／16 ビット `Lr16`・非ゼロ外接矩形トリム＋PackBits RLE・全 20 合成モード＋通過 `pass`・不透明度・表示フラグ・クリッピング・ユーザーマスク `-2`・`luni` UTF-16BE 日本語名・逆順 `lsct` グループ・作業色空間 ICC `1039`・DPI `1005`・`1057`（`hasRealMergedData = 1`）・EXIF `1058`・末尾合成済み平坦化画像（アルファあり時白マット＋`layer_count < 0`）。性質：出力 PSD を `psd-kura-dec/1` で読み戻したときのレイヤー階層・名前・モード・不透明度・可視・クリッピング・マスク・個別レイヤー画素および読み戻したレイヤー文書を Kura で再合成した出力の 1 ビット完全一致往復、末尾の白マット付き合成済み画像（Image Data）の不透明画素（$a = M$）・完全透明（`[0, 0, 0, 0]`）での 1 ビット一致および半透明画素（$0 < a < M$）での白マット量子化誤差内（白背景合成 RGB で $\le 1\text{ LSB}$）、調整レイヤー／フィルタ効果の適用後画素レイヤー焼き込み（ADR-249 (7) 案 E1：再合成出力と完全一致）、`psd-kura-enc/1` 決定性（時刻・非決定バイトなし、R2 一致）、24MP 多レイヤー PSD 書き出し `mem_smoke`、エディタ IPC（非同期書き出し＋`edit_cancel_export_psd` 中止対応）およびライブラリ書き出しジョブ（進捗・一時停止・中止対応）（`tests/m22_stage4.rs`、`codec/psd_write.rs` 単体テスト、`kura-core` `edit::export_psd_tests`） |
| E76 | `paint.actions` v2 基盤・柔らかいブラシ／柔らかい消しゴム・共有テストベクタ（M23 段 1。§23.1・§23.2・§23.8）：`Op::migrate(1)` による `goldens/paint.actions/v1.jsonl`（8 行）1 ビット完全互換と v1 での v2 専用型／フィールド拒否（`UnknownVersion`）、`Op::numeric_for(p)` の純整数動作 `Numeric::Exact`（`*`）判定と `goldens/paint.actions/v2.jsonl` 新設。性質：`SoftBrush`（円／四角・太さ `1..=512`・硬さ `0..=100`・間隔 `1..=500`）の純整数ダブ配置（`u128::isqrt`・`div_round_half_even`）・最小 `step = 64`・純整数 3 次 smoothstep・疎 `u16` 累積マスク `acc` による流量ビルドアップ＋不透明度 1 回合成、`layer.blend` v2 共有の整数 15 合成モード＋柔らかい消しゴム（透明化画素 `[0,0,0,0]` 正規化＆`compact_tile` ゼロタイル再圧縮、不透明形式・`Indexed8` 拒否）、ダブ単価下限 `max((size+2)^2, 64)` と 4,096 ダブごと `mon.canceled()` の CPU DoS 防止、Rust ⇔ TS `src/lib/paint.ts` 共有テストベクタ（`fixed-points-{valid,invalid}`・`soft-dabs`・`soft-strokes`）の 1 ビット完全一致、E18/E21/E25/E31/E32（`tests/m23_stage1.rs`、`tests/paint_vectors.rs`、`src/lib/paint.test.ts`） |
| E77 | グラデーションのツール（線形・円形・角度＋64×64 ブルーノイズ RPDF ディザ）（M23 段 2。§23.3・§23.8）：`math::atan2`・`math::atan2_approx` 追加、`PaintAction::Gradient` の線形・円形・角度の位置算出、`upper_bound` 多点ストップ（2〜32 点・3 点以上同位置ストップ含む）および端クランプ・16 ビット乗算済み補間・$a_{16} = 0 \implies [0,0,0,0]$ 正規化、凍結 64×64 Void-and-Cluster ブルーノイズ 1 回引き無偏 RPDF ディザ（RGB 輝度相関・アルファ非ディザ・純黒／純白／全 8 ビットフラット色斑点 0%・中間値 50.0% 無偏・マッハバンド抑制）、整数 15 合成モード・`par_blocks` タイル並列、`Op::numeric_for(p)` の `Angular` のみ `Numeric::Float`・線形／円形 `Numeric::Exact`（`*`）判定、E18/E21（`apply == apply_appended`）/E25/E31/E32・1/3/16 スレッド決定性・全 9 画素形式（`Indexed8` 拒否）・`v2.jsonl` 追記（`tests/m23_stage2.rs`、`paint/gradient.rs` 単体テスト） |
| E78 | 下の画素を読む修正 6 種と `EditSession::preview_continue_if`（M23 段 3。§23.4・§23.5・§23.8）：指先（状態なし位置間ピックアップ・`prev_dab` 引き継ぎ・0 ダブチャンク引き継ぎ）・コピースタンプ（逐次 `flow` ビルドアップ・ソース外無描画）・修復（動的深さ V-cycle `f64` 四則のみ・1ch 直列再利用 `work_bytes = bbox_area * 64`・外接面積上限 `1024²` 超 `TooLarge` 事前拒否・スポット 8 方位非重複透明除外探索＋Laplace フォールバック・透明隣接 Neumann 境界＋孤立島 $g$ 直接コピー・アルファ保持・非ストリーミング）・覆い焼き／焼き込み（3 帯域純整数）・スポンジ（`i64` ゼロ方向切り捨て・`Gray*` 拒否）・ぼかし／シャープ（書込前スナップショット 5×5 分離ガウス）の 6 種独立検証。`carry_rem`/`skip_first`/`prev_dab` 厳密 `check()` とチャンク分割 ⇔ 単一ストロークの E21 1 ビット完全一致、`Reach::Global` / `param_change` 末尾非局所保守拡大、`EditSession::preview_continue_if`（`created`/`created_input` 引き継ぎ・`merge = None` 固定・`same_content` 仮値消去・エラー無汚染）と E33 ランダム編集列参照モデル一致・E4/E31/E32・`v2.jsonl` 追記（`tests/m23_stage3.rs`、`tests/session.rs`） |
| E79 | コア／IPC ストリーミング描画・背景 `root_paint_node`＆`LayerKind::Image` 非破壊描画・PSD 連携（M23 段 4。§23.5・§23.6・§23.8）：`Step::PaintStream` 連続チャンク追記 → `Esc`/割り込み `cancel_preview()` 0 汚染取消 → `pointerup` `commit_preview(CommitMode::Step)` 1 回の Undo（0 ms 確定）。`ParsedTree.root_paint_node`（`is_exclusive` 不課・`root_input` 真の根維持・初回 `Root.items[0].entry_ports` 全体繋ぎ替え・上層調整レイヤー／通過グループあり時の複数参照耐性）および平坦文書 vs レイヤー文書背景の描画経路分離、`LayerKind::Image` の `paint_node` 非破壊追記と描画後再リサイズ（下流新規 `image.resize` 挿入）、`shift_paint_actions` の絶対座標のみ逆写像・相対ベクトル `delta` 非シフト厳守、`export_psd` での背景 1 枚書き出し＋`psd-kura-dec/1` 往復一致、`unreferenced == 0`、`MemoryBudget` 狭予算 `Limit` 安全拒否（`kura-core` `edit::editor::paint_retouch_tests`） |
| E80 | NFR-12 拡張実測・24MP `mem_smoke`・構造化ファズ `m23_args`（M23 段 7。§23.7・§23.8）：`kura-devtools bench edit`（`bench_edit/editor.rs`）での M23 追加 6 ケース（`soft-stroke-4096-32px` ≤ 15ms・`soft-stroke-24mp-64px` ≤ 25ms・`gradient-4096` ≤ 25ms・`retouch-chunk-4096-32px` ≤ 25ms・`retouch-chunk-24mp-64px` ≤ 25ms・`heal-spot-24mp-64px` ≤ 40ms、3 スレッド静穏回 p95）全達成と NFR-16（1/3/16 スレッド＋一括一致）、24MP 柔らかいブラシおよび修復ブラシの `mem_smoke`（4 GiB 予算内・見積もり × 1.25 ＋ 4 MiB 以内・狭予算 128 MiB `Limit` 安全拒否）、新設構造化ファズ `m23_args` および v2 種拡充後の `document`/`doc_parts`/`recipe` での長時間リリースファズ異常 0 件・`fuzz/` nightly コンパイル確認（`crates/kura-devtools/src/{bench_edit/editor.rs,mem_smoke.rs}`、`crates/kura-engine/src/testing/m23_args.rs`、`fuzz/fuzz_targets/m23_args.rs`） |
| E81 | 自由変形 `image.transform` v1 と遠近の補正 `image.perspective` v1（M24 段 1。§24.1・§24.2・§24.8）：共有ホモグラフィ・線形光畳み込みカーネル（`imaging/warp.rs`、既存 `image.rotate` ゴールデン 1 ビット不変）、`image.transform`（正規化 4 隅・凸性／3 点共線／自己交差事前拒否・重心符号正規化 $w_c > 0$ 後の消失線裏側 $w \le 10^{-6} \cdot w_c$［未正規化同値形 $w \cdot w_c \le 10^{-6} \cdot w_c^2$］安全除外・`expand`/`keep`・`outside: transparent / clamp / mask`［`mask` は `Gray8`/`Gray16` 限定・線形カバレッジ補間、`clamp` の消失線裏側は `[0,..,0]` 凍結］・`previewBounds: Option<IRect>` レベル 2 整合・`Reach::Transform` `fallbacks == 0`・`SpaceMap::Reset`＋`MetadataDropped`）、`image.perspective`（`sliders` 垂直／水平／縦横比＋最大内接矩形自動 `crop`・`quad` 4 点正面化・`Reach::Transform`・`Preview::Scaled`・`SpaceMap::Reset`）。全 9 形式・1/3/16 スレッド決定性・E9/E15/E18/E25/E31/E32・ゴールデン新設（`tests/m24_stage1.rs`） |
| E82 | 制御格子ワープ `image.warp` v1（M24 段 2。§24.3・§24.8）：区分双 3 次 Catmull-Rom 格子（`1×1..=8×8`）の閉形式双 3 次 Bézier 16 制御点変換による厳密凸包（1/8 オーバーシュート完全包含）、全体分割数基準（等倍 64・レベル `k` 32）の細分化三角メッシュ＋タイルバケット逆写像＋決定的 z-order（自己交差耐性）＋1〜2 回 Newton 精密化（段階棄却保持・三角形局所 $(s,t) \pm \text{margin}$ クランプ）／重心座標フォールバック、線形光 `bilinear`/`lanczos3`＋`outside: mask`、`Reach::Warp`（`backward` Newton マージン＋フィルタ半径拡張・`forward` 先行フィルタ半径拡張＋Bézier 凸包 `±1px`、`fallbacks == 0`）、`Preview::Scaled`（`previewBounds: Option<IRect>`＋`previewLevel <= 3`）・`SpaceMap::Reset`・`work_bytes`・全 9 形式・E9/E15/E18/E25/E31/E32・ゴールデン新設（`tests/m24_stage2.rs`） |
| E83 | `OpState`／`apply_appended_with_inputs`／`appended_base` `SpaceMap::Reset` 拡張とゆがみ `image.liquify` v1（M24 段 3。§24.4・§24.8）：`NodeCache` の `OpState`（`SparseDispField` CoW 256×256 タイル）容量厳密計上・`Value + OpState > cap` フォールバック・`select_focus_pins` 合算・`verify_hits` 照合・`Engine::render` 非保持、`Lift::PerFrame` 統一（`frame` フィールドなし）、5 ツール 6 モード（押し出し・膨張・収縮・渦左右・復元）・`hardness 0..=100`・ダブスナップショット半径 $R_{\text{snap}} = \lceil 1.25 R \rceil + 2$・`preview_params` の `strokes` $O(1)$ `Arc` 共有＋隠し `scaleLevel`、空→非空遷移／形式不一致時 `apply_appended_with_inputs` の `None` フォールバックによる形式昇格・初回警告一本化、元画像 1 回線形光リサンプル（累積ボケ 0・復元一致）、チャンク分割 ⇔ 単一ストローク E21 1 ビット完全一致・`SpaceMap::Reset` 越し `apply_appended` 発動・E31/E32/E33・ゴールデン新設（`tests/m24_stage3.rs`） |
| E84 | コア／IPC 統合・レイヤー木変形・選択範囲変形＆選択画素切抜 1 単位ダイヤモンド・レシピ E4・PSD 連携・`SpaceMap::Reset` 2 層通知（M24 段 4。§24.5・§24.8）：`layers/tree.rs` 末尾変形チェーン剥離（分離グループ全体変形・再編集 0 ドリフト `base_offset`・背景プリアンブル・下流描画整合）、`SelectionExpr::{Transform, Warp}`・`SelectionOp::{Transform, Warp}` マスク変形および外殻 `out = layer.blend(prev, F, normal, 1.0, (0,0), mix, role = SelectionTransform)` 包摂の選択画素切抜 1 単位ダイヤモンド DAG（`doc.rs::backbone_unit_refs` 特例ゼロ・オフセットレイヤー `image.canvas(fill=[0,0,0,255])` `Gray8` 維持整合・`layers/tree.rs`／`backboneUnits.ts` 非誤分類・外殻 `mix` 不変条件保護・1 操作 `UnifiedUndo`）、`Step::{SetLayerFreeTransform, SetLayerWarp, ApplyPerspective, LiquifyStream, TransformNodeMask, WarpNodeMask, TransformSelectedPixels}` と DTO／`bindings.ts` 同期、変形 4 操作＋選択画素変形を含む文書の `Recipe::from_doc` → `.kurarecipe` 往復 → 異サイズ一括加工 E4 1 バイト一致、PSD 書き出し往復（ブランチ変形・分離グループ焼き込み・親メインチェーン `SelectionTransform` バリア焼き込み）、DB `asset_settings` 向け `SpaceMap::Reset` 2 層検出（`Plan::has_space_reset`・`ImageView.space_reset`・`SaveStarted.space_reset`・`editorSave.ts` `checkAssetFit`・`batch/precheck` `Loss::Settings`）（`kura-core` `edit::editor::transform_tests`、`kura-app` `commands::edit::tests`、`src/features/editor/{backboneUnits.test.ts,editorSave.test.tsx}`） |
| E85 | M24 24MP 実測（NFR-11・16・17）・変形レシピ異サイズ一括 E4 検証・構造化ファズ `m24_args`（M24 段 7。§24.7・§24.8・§24.9・ADR-269）：`kura-devtools bench edit --only 11,16 --group transform`（`bench_edit/transform.rs` 全 9 ケース：24MP レベル 2 自由変形単一＆10 層最上段 `SetMultiParams`・遠近の補正 `sliders`/`quad`・ワープ `3×3`/`8×8`・ゆがみ 64px 16 点 `push`/`twirlCw`/`reconstruct` 1 チャンク、3 スレッド静穏回 3 回 p95 **0.94〜19.53 ms**・27/27 全達成・NFR-16 1/3/16T＋一括 27/27 全一致、常時単体テスト `transform_bench_cases_are_unique_and_hit_fast_paths`・`quick_m24_transform_bench_runs`）、異サイズ変形レシピ一括加工 E4（`bench_app/batch.rs --transform` 5 異サイズ PNG 計 20 件で上書き 1,962 ms・別名 1,547 ms・実エディタ 1 バイト照合 20/20 一致、常時単体テスト `quick_transform_run_applies_m24_recipe_and_matches_the_editor`）、24MP `mem_smoke`（`photo_24mp_m24_transform_stays_within_budget`：通し保存 147.4 MiB ≪ 見積 634.5 MiB・レイヤー文書エディタのレベル 2＋100% 等倍ズーム 307.9 MiB ≪ 見積最大 486.9 MiB・終了後使用／予約枠 0/0 B・狭予算 128 MiB で通し／エディタとも `EngineError::Limit` 安全拒否、常時 CI `jpeg-transform-warp-liquify-png` 5.8 / 見積 20.9 MiB・`m24_transform_small_smoke`）、新設構造化ファズ `m24_args`（60 秒 69,386 回）＋`document`/`doc_parts`/`recipe`（各 30 秒、計 **7,092,234 回**）長時間リリースファズ異常 0 件・`fuzz/` nightly コンパイル確認（`crates/kura-devtools/src/{bench_edit/transform.rs,bench_app/batch.rs,mem_smoke.rs}`、`crates/kura-engine/src/testing/m24_args.rs`、`crates/kura-engine/tests/fuzz_smoke.rs`、`fuzz/fuzz_targets/m24_args.rs`） |
| E86 | `Value::Font` / `Shape::Font` / `font-kura-dec/1` と文字組版・描画 `text.render` v1（M25 段 1。§25.1・§25.2・§25.8・§25.9）：`Value::Font(Arc<FontData>)`・`Shape::Font { bytes, faces }`・`Limits::max_font_bytes = 128 MiB`・`Value::chunks` 予算計上・`font-kura-dec/1`（`reproducible = true`、`ttf`/`otf`/`ttc`＋自作 `codec::zlib` WOFF1 決定的 SFNT 展開［`numTables 1..=256`・重複タグ拒否・`totalSfntSize` 事前検査・タグ昇順 4B ゼロパディング・`skrifa` 全 face 検証・`catch_unwind` 保護］、`woff2` および `sbix` 等のビットマップ専用絵文字フォントは非対応拒否）・`render/preview.rs` 3 箇所＆`imaging/color.rs` `Identity` 素通し・決定的合成テストフォント `InputGen::Font`（`testing/font_gen.rs`）。`text.render` v1（`MetaAccess::Write`、`skrifa`+`harfrust`+`tiny-skia`+`unicode-bidi`+`unicode-vo` 直接駆動、タイト保守的 `Dim::AtMost(bound_w, bound_h)` 推論と実行時 `Limit` による E9 数学的保証、論理順ボックス折り返し［最小 1 クラスタ消費による無限ループ防止・禁則処理］→行別 UAX #9 BiDi 並び替え、横書き／縦書き `vrt2`/`vert`、アンカー基準 `(origin_x, origin_y)` `text_layout_metrics`、揃え・行間・字間・下線／打消し線・可変フォント軸 `fvar`/`gvar`・単色／グラデ塗り・縁取り［半透明塗り時 `Clear`＋`Plus` 内部非汚染・`Miter` 正確外接矩形］・複数 `Font` ポートのクラスター単位フォールバック・空文字／0 グリフ時 `1×1` 透明 `Tile::Zero`・OS フォント DB 0 参照・`conformance.rs` 全キー＆E53 `Origin` 適合・1/3/16T 決定性・`Preview::Scaled`・E9/E15/E25/E32・`goldens/text.render/v1.jsonl` 9 行＆`goldens-codecs/font-kura-dec@1.jsonl` 3 行新設）（`tests/m25_stage1.rs`） |
| E87 | 図形 7 種・3 次ベジェパス `shape.render` v1（M25 段 2。§25.3・§25.8・§25.9）：`MetaAccess::Write`、矩形・角丸矩形・楕円・多角形・星・線・矢印（0 長さ `NaN` 防御・鏃後退クランプ）＋自由 3 次ベジェパス（`ParamKind::ShapeSpec`・E53 `Origin::Free` 適合・サブパス上限 `4,096`＆ノード上限 `16,384`＆座標範囲検証）、塗り（なし／単色／線形・円形グラデ 2〜32 点）、線（なし／単色／太さ・配置［中央／内側（塗り後マスククリップ）／外側（一時 `Pixmap` へ `2w` 描画→本体 `Clear` 抜き→乗算済み `Plus` 合成で半透明塗り透過ゼロ＆不透明曲線境界シーム 0）］・先端・角・マイター・破線［要素数 ≤ 16・非負・総和 `>= 1e-3`・繰り返し上限 `65,536`・奇数長複製・負オフセット周期正規化］）、純粋変換 `shape_to_vector_path`（全 7 図形→等価ベクターパス変換と 1 ビット完全一致）・`shape_bounds`、空図形 `1×1` 透明 `Tile::Zero`、256×256 固定タイル `par_blocks` 並列ラスタライズ、`Preview::Scaled`・1/3/16T 決定性・`work_bytes`・E9/E15/E25/E32・`goldens/shape.render/v1.jsonl` 10 行新設（`tests/m25_stage2.rs`） |
| E88 | レイヤー効果 `layer.effects` v1（M25 段 3。§25.4・§25.8・§25.9）：境界線（外側［本体内部非汚染・シーム 0% $c_{\text{out}} = \lfloor(c_{\text{outer}} \cdot c_{\text{inner}} + 128)/256\rfloor$, $c_{\text{inner}} = \operatorname{clamp}(384 - d_{\text{in,Q8}}, 0, 256)$］／中央［対称半幅 $W_{\text{half,Q8}} = W \cdot 128$］／内側［対称外側打ち切り $c_{\text{in}} = \lfloor(c_{\text{band}} \cdot c_{\text{inside,outer}} + 128)/256\rfloor$, $c_{\text{inside,outer}} = \operatorname{clamp}(384 - d_{\text{out,Q8}}, 0, 256)$］、`1..=100 px`）・ドロップシャドウ・外側光彩・内側光彩（反転マスク画像外定数 `65535` パディングによる不透明矩形 4 辺差し込み）の単一ノード凍結合成順、2 層分離の有界窓 2 パス Meijster 真円 EDT（主輪郭パス：外側シード `a > 0 && max_3 >= 32768`・内側シード `a < 32768 || (a < 65535 && min_3 < 32768)`・Gustavson `edtaa3` 3×3 サブピクセル境界オフセット純整数 `Q8`、孤立半透明コアパス：`0 < a < 32768 && a == max_3` 存在時のみ実行・内側シード `a == 0`・0.5px 画素中心補正 `max(0, dist - 128)`、`max(c_pri, c_iso)` 統合［膨張系は `.max(a_here)`］）＋専用純整数 1ch `u16` 分離ぼかしカーネル（`blur == 1` 凍結 7 タップ整数重み、`blur >= 2` 純整数 3 パス `BoxRing`＋定数境界 `EdgePad::{Zero, Full}`、浮動小数・超越関数ゼロ）、厳密 E18 ハロー和（`Outside`/`Inside` は `max(W, 2) + 3`・`Center` は `ceil(W / 2) + 3`・`s > 0` は `r_blur + s + 3`・`s == 0` は EDT 非実行で `r_blur`）・`apply == apply_region` 同一タイルカーネル、`Gray*`＋有彩色効果時の `Rgba*` 昇格・16bit 色展開 `c * 257`、純整数 `Numeric::Exact`（全環境 `*` 1 ビット一致）・`REGION = true`（`fallbacks == 0`）・`Tile::Zero` 短絡（透過形式限定）・`Preview::Scaled`（隠し `previewPad: Option<[u32; 4]>`）・`SpaceMap::Affine`（`Dim::AtMost` 入力時は `infer: Unknown`→`apply: Applied.space` 確定）・`work_bytes`・全 9 形式・2px ソフトエッジ／20px 勾配／`1×1` 最大引数／`Value::Frames` `Lift::PerFrame` 回帰・1/3/16T 決定性・E9/E15/E18/E25/E31/E32・`goldens/layer.effects/v1.jsonl` 11 行（`"target": "*"`）新設（`tests/m25_stage3.rs`） |
| E89 | コア／macOS／IPC 統合・スキーマ `5 → 6`・実寸解決・`effects_pad` 0 ドリフト同期・`ClippedBase` 効果・OS フォント 1 ファイル取り込み・PSD E1・レシピ E4（M25 段 4。§25.5・§25.8・§25.9）：`SCHEMA = 6` `LayerRole::{Text, Shape}`（既存スキーマ 5 1 ビット不変）、`resolve_port_image_dims_and_fmt` による冷キャッシュ／縮小レベル `Dim::AtMost`（`text.render` ブランチおよび下流変形・効果）の決定的実寸解決（`Dim::AtMost::max()` 非漏洩・移動枠・自由変形 `⌘T`・ワープ・`layer_thumb` 連携）、`layers/tree.rs` ブランチカノニカル順認識（無効化 `layer.effects` 排他吸収および `ClippedBase` 外側 `layer.blend` 直前＋`offset = (-left, -top)` 認識含む）・`LayerSummary::{text_node, shape_node, effects_node, effects_enabled, effects_pad, text_origin, shape_origin, has_downstream_transform}`・`SetMultiParams`（および `compensate_effects_edit` による操作タブ `SetEnabled`/`RemoveNode`/`SetParam`/`SetParams`/`SetMultiParams` 補償）による 0 ドリフト 1 操作原子同期・下流変形チェーンあり時の非破壊再編集整合、`kura-mac` CoreText 列挙 `fonts_list_system`（WOFF2・`sbix` 等ビットマップ絵文字・128 MiB 超過の非対応判定込み）・1 ファイル重複排除同期取り込み `fonts_import_system`（絶対パス／ライブラリ外／マジック／コピー側 `FontCodec` 実復号 TOCTOU 対策・既存再利用＆ゴミ箱復元）・ライブラリフォント一覧 `fonts_list_library`、`export_psd` E1 焼き込み往復 1 ビット一致（文字・変形図形・`ClippedBase`＋効果・分離グループ＋効果）、`shape.render`＋`layer.effects` レシピ `.kurarecipe` 往復→異サイズ一括 E4 1 バイト一致（固定素材フォント文字レイヤーの `RECIPE_SCHEMA 1` 案内拒否）、下書き保存／再開／破棄 `unreferenced == 0`、DTO & `bindings.ts`・`src/ipc/fonts.ts`・`layerTree.ts`・`layerTransform.ts` 同期（`kura-core` `edit::editor::text_shapes_tests` 9 本、`kura-engine` `doc::tests`、`kura-mac` `fonts::{tests,support_tests}`、`kura-app` `commands::edit::tests`） |
| E90 | M25 24MP 実測（NFR-11・16・17）・OS フォント非依存決定性・図形＆効果異サイズ一括 E4・構造化ファズ `m25_args`＆`font_decode`（M25 段 7。§25.7・§25.8・§25.9・ADR-271）：`kura-devtools bench edit --only 11,16 --group text_shapes`（`bench_edit/text_shapes.rs` 全 7 ケース：24MP レベル 2 横書き 40 文字ボックス・縦書き `vrt2`/`vert`・10 層最上段文字［主＋補助フォント、`misses = 2`］・大判角丸グラデ＋`outside` ストローク・16 頂点 3 次ベジェ複合パス `evenOdd`＋破線・4 種同時 `layer.effects` `effects_pad` 同期［`misses = 2`］・文字＋効果連結ブランチ［`misses = 3`］、3 スレッド静穏回 3 回 p95 **0.62〜5.53 ms**・21/21 全達成・NFR-16 1/3/16T＋一括 21/21 全一致、常時単体テスト `text_shapes_bench_cases_are_unique_and_hit_fast_paths`・`quick_m25_text_shapes_bench_runs`）、OS フォント非依存 1 ビット決定性テスト（`tests/m25_stage7.rs::e90_os_font_independent_1bit_determinism` 独立エンジン・1/3/16T・TTF⇔WOFF1・JSON 往復・`shape_to_vector_path` ＋ `kura-core` `text_shapes_tests::e90_os_font_independent_determinism_across_libraries` 独立ライブラリ間 1 バイト一致）、異サイズ図形＆効果レシピ一括 E4（`bench_app/batch.rs --text-shapes` 5 異サイズ PNG 計 20 件で上書き `249 ms`・別名 `252 ms`・実エディタ 1 バイト照合 20/20 一致、常時単体テスト `quick_text_shapes_run_applies_m25_recipe_and_matches_the_editor`）、24MP＆常時 CI `mem_smoke`（`photo_24mp_m25_text_shapes_stays_within_budget`：通し保存 `139.3 MiB` ≪ 見積 `531.8 MiB`・レイヤーエディタのレベル 2＋100% 等倍ズーム `139.3 MiB` ≪ 見積最大 `272.8 MiB`・終了後使用／予約枠 `0 / 0 B`・狭予算 `128 MiB` で通し／エディタとも `EngineError::Limit` 安全拒否、常時 CI `jpeg-text-shape-effects-png` `3.4 / 見積 13.0 MiB`・`m25_text_shapes_small_smoke`）、新設構造化ファズ `m25_args`（60 秒・91,324 回）＆`font_decode`（60 秒・2,420,660 回）＋`document`/`doc_parts`/`recipe`（各 30 秒、計 **13,746,956 回**）長時間リリースファズ異常 0 件・`fuzz/` nightly コンパイル確認（`crates/kura-devtools/src/{bench_edit/text_shapes.rs,bench_app/batch.rs,mem_smoke.rs}`、`crates/kura-engine/src/testing/{m25_args,font_decode_fuzz}.rs`、`crates/kura-engine/tests/{m25_stage7,fuzz_smoke}.rs`、`crates/kura-core/src/edit/editor/text_shapes_tests.rs`、`fuzz/fuzz_targets/{m25_args,font_decode}.rs`） |
| E91 | ML 固定素材台帳 `0019_ml_assets`・別プロセスワーカー `--kura-ml-worker`・`kura-mac` Apple Vision FFI（M26 段 2。§26.1・§26.2・§26.3・ADR-272）：`0019_ml_assets.sql`（Plain DDL、`edit_ml_assets`＋子表 `edit_ml_asset_keys`＋`idx_edit_ml_assets_blob`・`idx_edit_ml_asset_keys_key`、`ledger::REFERRERS` 7 表目登録、`release_sees_every_table_that_references_the_ledger`・`bench migrate` 10 万件 **0.18〜0.20 ms**＆`EXPLAIN` 索引検索検証）、`edit::ml_assets`（CAS `blobs` 登録・同一 `(input_digest, generator, params_json)` キャッシュ即時再利用＆`edit_ml_asset_keys` 多対一追記・異入力同一マスク PNG の非衝突格納・同一 `blob_id` 異 `generator` 決定的解決・O(1) 鮮度照合・2 相 `'delete'` `sweep_unreferenced`＆`GcHandler` 統合による永続未参照 `edit_ml_assets` 行 `0` 件化）、`Library` RAII `BlobPin`（Pin-before-commit・`Drop` 解放・ロック順 `ingest_* → BlobPin ロック → Db::write()`）、`ml_worker`（同時実行 1 本上限・`staging/ml-<pid>-<seq>/` `0700` 一時ファイル受け渡し＋子起動前 `input` バッファ解放・`create_new(true)`［POSIX `O_CREAT\|O_EXCL`］＋`symlink_metadata` 非シンボリックリンク検証・`build_stamp` 照合・`tools::run_binary_kill` 30 秒上限＋`SIGKILL` 中止＋`SELF_GRACE 2s`・`AllocMeter` `max(input_bytes + w*h, w*h*3) + 64 MiB`・純整数凍結人物マスク双線形リサイズ・`CodecSet::pinned().encode_bytes`［`png-kura-enc/1`］決定的 `Gray8` PNG 化・全終了経路一時ファイル掃除）、OS 非依存テストバイナリ `kura-ml-worker` による Linux/macOS 共通プロセス隔離テスト（正常・未検出・中止 `SIGKILL`・時間切れ・クラッシュ・破損応答・ビルド識別子の不一致・`AllocMeter` 超過）、および `#[cfg(target_os = "macos")]` `kura-mac` `MlMask.swift`（`vision.foreground/1`＋`v.isFinite` 防御・`vision.person/1` 人物不在微弱ノイズ閾値 `maxVal >= 128`）実機検証＋実アプリ `kura-app --kura-ml-worker` 起動テスト（`kura-core` `edit::ml_assets::tests`・`edit::gc_tests::e91_*`・`ml_worker::tests`・`tests/ml_worker.rs`、`kura-mac` `abi::tests`・`bridge::tests`・`ml::tests`、`kura-app` `tests/ml_worker.rs`） |
| E92 | ML 選択範囲・非破壊「背景を削除」・上流変更検知＆`［マスクを作り直す］`・GC・PSD・レシピ拒否（M26 段 3。§26.3・§26.4・§26.5・ADR-272）：`SelectionExpr::FixedMask { hash }` の 4 結合モード（新規／足す／引く／重なり）・`［整える ▾］`・`［ブラシで修正］`・`［選択範囲を変形］`・`LoadFromNode` 往復および `SelectionState` `BlobPin` 保持、背景（平坦写真および背景プリアンブル付きレイヤー文書・既存メインチェーン操作あり文書）に対する 1 操作非破壊「背景を削除」（実寸・`*16 -> rgba16` 他 `rgba8` の透明 `image.blank`＋最下層 `LayerKind::Image`「背景」＋ML マスク、`Input(0)` 非破壊・`editor/mod.rs`／`tile.rs` での `working_color_space == DisplayP3` ライブ表示フォールバック・`VersionRecord.output_meta_resolved` による M22〜M25 既存 PSD 版後方互換を保った `save.rs`／`save::verify_version`／`Revert` 出力 `ImageMeta`［Display P3 ICC・EXIF・DPI・格子等］決定的補完・1 回の Undo 復帰）、配置済み画像／画素／分離グループレイヤーに対する `content_tail` 推論＋**`L.body_offset()`** 基準 **`L.prev` 実寸 `(bw, bh)`** 埋込・既存マスク 1 操作置換・調整／通過グループ／文字／図形／祖先ロック（`is_effectively_locked`）／`SelectionTransform`／アニメ拒否、セッションロック外でのワーカー実行と待機中の `rev`／`selection_gen`／対象 `layer_id`・ロック・`input_key` 不一致やセッション閉鎖時の未登録即破棄、`MemoryBudget` `Class::Interactive` 完了まで保持＆狭予算 `TooLarge`/`Busy` 拒否、O(1) `ml_mask_stale` 判定（多文書キャッシュヒット非偽陽性・再オープン後も維持・複数 `Fixed` `mask.combine` や `image.transform` 入り複合マスクチェーンは単一 ML 根外）と明示 `［マスクを作り直す］` による下流 `mask.refine`/`mask.paint` 保持のルート `Fixed` 1 操作で差し替え、`Editor::close`（セッションロック外 `BlobPin` 解放）／`empty_trash`（`ledger::release` 前削除）／`JobKind::Gc`（`gc.rs::SHARED` 7 表目整合・`BlobPin` スキップ残存時 `gc.ml_assets` 非消去）での `missing == orphan == unreferenced == 0` ＆ 永続未参照 `edit_ml_assets` 行 `0` 件厳密回収、PSD `-2` ユーザーマスク往復、`RECIPE_SCHEMA 1` 固定素材拒否、DTO & `bindings.ts` 同期（`kura-core` `edit::editor::ml_tests`、`kura-app` `commands::edit::tests`） |
| E93 | M26 画面結合・狭窓 `960×600`・WAI-ARIA・非同期中止＆競合（M26 段 4。§26.6・`docs/design.md` §3.1・承認モック `ImageMlSubject.html`）：左レール 12 枠 `462px` 枠 5 `色・ブラシ・被写体選択` 組 4 項目目 `被写体・人物選択`、専用下部カプセルの 1 クリック `［被写体を選択］`・`［人物を選択］`＆図形／パス選択の `アンチエイリアス`＋`［被写体 ▾］`（`shapeHint` 省略、`1280×800` `MaskOverlayToggle` 併用時 `≤ 540px`）、レイヤーパネル既存 `.blendActionGroup` 4 ボタン＋ヒストグラム維持の上で不透明度スライダー直下 `［背景を削除］` クイック行（＋右クリック／`⋯`／ネイティブメニュー）、推論中進捗ピル＋`［中止］(Esc)` による即座の `edit_cancel_ml` 呼び出しと `mlBusy` 中の競合操作抑止＆文書無汚染、疎結合 `LayerEditorBody` 配下 L4 `マスク` タブの生成元チップ・`stale` 注記・`［マスクを作り直す］` 1 操作実行＆Undo 復帰、L4 非重畳の未検出トースト、`960×600` 狭窓非衝突（`src/features/editor/image/ImageMlSubjectStage4.test.tsx`） |
| E94 | M26 24MP 実測（NFR-11・16・17）・別環境 1 ビット決定性・クラッシュ／中止耐性・構造化ファズ `ml_wire`（M26 段 5。§26.7・§26.8・ADR-273）：`kura-devtools bench edit --only 11,16 --group ml`（`bench_edit/ml.rs` 全 6 ケース：背景削除マスク整え・ML マスクブラシ修正・被写体レイヤー移動・差し替え背景トーン調整・被写体カーブ調整・10 層最上段 ML レイヤー編集、Apple M4 Max 3 スレッド静穏回 3 回 loadavg `3.57〜4.08` で p95 **1.26〜7.40 ms** ≪ 25 ms・18/18 全達成・NFR-16 1/3/16T＋一括 18/18 全一致、常時単体テスト `ml_bench_cases_are_unique_and_hit_fast_paths`・`quick_m26_ml_bench_runs`）、24MP Apple Vision `--kura-ml-worker` 実機計測（`vision.foreground/1` 初回 `825.4 ms`・2〜3 回目 `270.8〜294.9 ms`、`vision.person/1` `205.2 / 150.3 ms`、親増分ピーク `183.5 MiB`［Vision 非ロード］vs 子単体ピーク `707.7 MiB`［終了時 100% OS 返却］、`staging` 残留 0 件・終了後予算 0 B）、別環境／OS 非依存 1 ビット完全一致テスト（`kura-core` `ml_tests::e94_cross_env_os_independent_1bit_determinism_without_vision`：`PanicIfCalledMlProvider` 呼出 0 回・文書 JSON 環境語 0 件・別ライブラリ複製＋8 日後 GC `save::verify_version` `Released`＋強制フル再構築 `Revert` PNG＆PSD 1 バイト一致＋独立 1/3/16T エンジン一致）、`kura-ml-worker` 異常系耐久＆親強制終了復旧テスト（`kura-core` `tests/ml_worker.rs::e94_worker_fault_endurance_and_parent_crash_recovery`：6 異常系 × 3 周＝18 連続サブプロセス異常［`SIGKILL` 中止＋並行 `Busy`・タイムアウト・クラッシュ・破損応答・別ビルド識別子・`AllocMeter` 超過］直後の正常 1 バイト一致＋`library::integrity::clean_staging`＆`sweep_unreferenced` 残留 0 件・`missing == orphan == unreferenced == 0`）、24MP＆常時 CI `mem_smoke`（`photo_24mp_m26_ml_subject_stays_within_budget`：24MP 通し保存 `307.8 MiB` ≪ 見積 `899.2 MiB`・レイヤーエディタのレベル 2＋100% 等倍ズーム `334.3 MiB` ≪ 見積最大 `413.0 MiB`・終了後 `0 / 0 B`・狭予算 `128 MiB` `Limit` 安全拒否、常時 CI `jpeg-ml-subject-mask-png` `1.7 / 見積 7.6 MiB`・`m26_ml_subject_small_smoke`）、構造化ファズ `ml_wire`（`crates/kura-core/src/ml_worker/fuzz.rs`＋`fuzz/fuzz_targets/ml_wire.rs`、`kura-engine` 完全非接触、`cargo +nightly fuzz run ml_wire` 65 秒［実経過 66 秒］・**105,649 回**［`exec/s: 1,600`・`cov: 5,452`・`ft: 12,591`］ASan＋デバッグ検査異常 0 件・常時スモーク `e94_ml_wire_fuzz_smoke`＆`fuzz/` nightly コンパイル確認） |

## 18. 状態を運ぶ操作・EQ・ダイナミクス・スペクトル（M17・M18 の計画）

> **詳細仕様**：[docs/editing/audio-dsp.md](editing/audio-dsp.md)

M17（スペクトルと EQ）と M18（ダイナミクス）の音声 DSP 仕様および実測記録（ADR-231・ADR-232）。
状態を運ぶ IIR フィルタ・コンプレッサー等を、操作が申告する内部解析「状態の表」（`STATE_GRID`）で先頭からストリーミングで求解することにより、決定性と区間独立性（E18）の両立を定義する。
STFT スペクトル／スペクトログラム、`audio.eq` v1（最小位相・直線位相）、試聴だけの重ね（Audition）、ダイナミクス操作群、および性能目標を収録する。

- 収録する節（§18.1〜§18.9）：§18.1 正と状態の表（M17 段 1）／§18.2 届く範囲の型（M17 段 1）／§18.3 聴きながら動かしたときと、長い音声の描けない間（M17 段 2・3）／§18.4 スペクトル（STFT。M17 段 4）／§18.5 `audio.eq` v1（M17 段 2）／§18.6 直線位相（M17 段 7）／§18.7 試聴だけの重ね（M17 段 6）／§18.8 ダイナミクス（M18）／§18.9 性能の目標と、段の中で決めること

## 19. 画像の調整と効果（M19 の計画）

> **詳細仕様**：[docs/editing/image-adjust.md](editing/image-adjust.md)

M19「画像の調整と効果」の技術仕様および各段の実装記録（ADR-249・ADR-251・ADR-257〜259）。
写真の基本補正（露出・トーン・レベル・カーブ・色温度・色相彩度・白黒など）、効果（ぼかし・シャープ・ビネット・ノイズ）、任意角度回転、ヒストグラムと自動補正を定義する。
Display P3 表示、画像エディタ画面、一括加工との一致、および 24MP ベンチマークと NFR-11・NFR-27 実測を収録する。

- 収録する節（§19.1〜§19.10）：§19.1 共通の規約／§19.2 調整の操作（段 1・2）／§19.3 ヒストグラムと自動補正（段 5）／§19.4 効果（段 3）／§19.5 任意の角度の回転（段 4）／§19.6 Display P3 の表示（段 6。2026-12-20 実装、ADR-257）／§19.7 画面（段 7。2026-12-20 実装、ADR-258）／§19.8 一括加工（段 8。2026-12-20 完了、ADR-259）／§19.9 性能の目標と、段の中で決めること／§19.10 段の記録

## 20. 分岐の文書と固定の素材（M20 の計画）

> **詳細仕様**：[docs/editing/graph-fixed-inputs.md](editing/graph-fixed-inputs.md)

M20「分岐の文書と固定の素材（UI なし）」の基盤仕様および実装記録（ADR-249・ADR-260）。
疎なゼロタイル・`image.blank`・任意入力ポート・`layer.blend` v1 による DAG 文書構造と、入力ごとの `Reach`・プレビュー縮小レベル（`plan_level`）・キャッシュ戦略・`EditSession` のブランチ操作を定義する。
ICC 行列＋TRC 変換と作業色空間、固定素材（`InputRole::Fixed`）の永続化・GC・保存・再構築、および受け入れテスト・NFR 実測を収録する。

- 収録する節（§20.1〜§20.10）：§20.1 疎なゼロタイル・`image.blank`・任意入力ポート・`layer.blend` v1（段 1）／§20.2 入力ごとの `Reach`・範囲の描画・変わった範囲の多入力対応（段 2）／§20.3 プレビューのレベル（`plan_level`）の分岐 DAG 対応（段 3）／§20.4 キャッシュ戦略・DFS トポロジ順の見積もり・エディタの予約枠（段 4）／§20.5 セッションの編集操作（`EditSession` の DAG ブランチ操作。段 5）／§20.6 色の管理：ICC 行列＋TRC 変換と作業の色空間（段 6）／§20.7 固定の素材（`InputRole::Fixed`）の永続化・GC・保存・エディタ API（段 7）／§20.8 受け入れテスト・計測・NFR（段 8）／§20.9 性能の目標（確定値）と、段の中で決めたこと／§20.10 段の記録

## 21. 選択範囲とマスク（M21 の計画）

> **詳細仕様**：[docs/editing/selection-masks.md](editing/selection-masks.md)

M21「選択範囲とマスク」の技術仕様および実装記録（ADR-249・ADR-262）。
値としてのマスク（`Gray8` / `Gray16`）と `Reach::Empty` 最適化、マスク生成・組み合わせ・整え・色系マスク・塗り／消しを行う `mask.*` 操作群を定義する。
`BackboneUnit` 単位のメインチェーン編集・マスク付きレシピの一括加工（E4）、画面状態の選択範囲 `SelectionState`・`kura://` マスク配信・動く点線 UI、および性能・ファズ結果を収録する。

- 収録する節（§21.1〜§21.9）：§21.1 マスクの値・深さ・`Reach::Empty` の指紋と `plan_level` 最適化（段 1）／§21.2 マスクノード前半：図形・パス・ブラシ・組み合わせ・整え（段 1）／§21.3 マスクノード後半：色系マスクと塗り／消し（段 2）／§21.4 セッションのメインチェーン単位（`BackboneUnit`）・レシピ・一括の DAG マスク対応（段 3）／§21.5 画面状態の選択範囲 `SelectionState`・`kura://` 配信・適用コマンド（段 4）／§21.6 画面（ツールレール・選択ツール・動く点線・右パネル。段 5〜段 6）／§21.7 受け入れテスト・性能目標・ファズ（段 7）／§21.8 段の中で測って・確認して決めること／§21.9 各段で作ったもの（実装に応じて追記）

## 22. レイヤー（M22 の計画）

> **詳細仕様**：[docs/editing/layers.md](editing/layers.md)

M22「レイヤー」の技術仕様および実装記録（ADR-249・ADR-264）。
レイヤーを値にせず DAG のメインチェーンとブランチで表す設計のもと、`layer.blend` v2（全 20 合成モード・`over`/`atop`/`mix`）、文書スキーマ 5・`NodeMeta`・複合の編集操作 `SetMultiParams` を定義する。
`LayerTree`・`ChainTarget` チェーン編集・グループ・クリッピング・結合／平坦化、PSD・Aseprite 展開読み込み、レイヤー付き PSD 書き出し（`psd-kura-enc/1`）、UI・ショートカット・E72〜E75 実測を収録する。

- 収録する節（§22.1〜§22.9）：§22.1 `layer.blend` v2（全 20 合成モード・`over`/`atop`/`mix`・段 1）／§22.2 文書スキーマ 5 と非描画メタデータ `NodeMeta`・複合の編集操作 `SetMultiParams`（段 1）／§22.3 文書グラフ上のレイヤー構造・`ChainTarget` チェーン編集・描画・結合／平坦化（段 2）／§22.4 PSD・Aseprite のレイヤー読み込みと 1 パス一括口・複数 `Primary` スロット（段 3）／§22.5 レイヤー付き PSD 書き出し `psd-kura-enc/1`（ADR-249 (7) 承認案 E1＋E3b・段 4）／§22.6 画面設計とショートカット（段 5・段 6）／§22.7 性能・メモリ・ファズと受け入れテスト（段 7）／§22.8 段ごとの進め方と受け入れテスト対応（E72〜E75）／§22.9 段ごとの実装記録

## 23. ブラシと修正（M23 の計画）

> **詳細仕様**：[docs/editing/paint-retouch.md](editing/paint-retouch.md)

M23「ブラシと修正」の技術仕様および実装記録（ADR-249・ADR-266）。
既存のドット絵向け `paint.actions` v1 を 1 ビット不変に保った `paint.actions` v2 拡張（`Op::migrate(1)`・`Op::numeric_for(p)`）として、純整数規則の柔らかいブラシ・柔らかい消しゴムと 64×64 ブルーノイズ RPDF ディザ付きグラデーションを定義する。
下の画素を読む修正ツール 6 種（指先・コピースタンプ・動的深さ V-cycle `f64` Poisson 修復・覆い焼き／焼き込み・スポンジ・ぼかし／シャープ）、`preview_continue_if` ストリーミング描画、レイヤー・選択範囲連携、および E76〜E80・NFR-12 実測を収録する。

- 収録する節（§23.1〜§23.9）：§23.1 全体方針・`paint.actions` v2・`Op::migrate(1)`・`Op::numeric_for(p)`／§23.2 ストロークの純整数規則（柔らかいブラシ・柔らかい消しゴム、段 1）／§23.3 グラデーションのツール（線形・円形・角度＋64×64 ブルーノイズ RPDF、段 2）／§23.4 下の画素を読む修正ツール 6 種と動的深さ V-cycle `f64` Poisson（段 3）／§23.5 `EditSession::preview_continue_if` ストリーミング・`Reach`・`param_change`（段 3〜段 4）／§23.6 M22 レイヤー・M21 選択範囲との連携と境界（ADR-266 D5、段 4）／§23.7 画面設計・NFR-12 目標・24MP 実測・構造化ファズ（段 5〜段 7）／§23.8 段ごとの進め方と受け入れテスト対応（E76〜E80）／§23.9 段ごとの実装記録

## 24. 変形（M24）

> **詳細仕様**：[docs/editing/transform-liquify.md](editing/transform-liquify.md)

M24「変形」の技術仕様および実装記録（ADR-249・ADR-268・ADR-269）。
共有ホモグラフィ・線形光畳み込みカーネル（`imaging/warp.rs`）の上に、`image.transform` v1（自由変形）・`image.perspective` v1（遠近の補正）・`image.warp` v1（区分双 3 次制御格子ワープ）・`image.liquify` v1（`OpState` 疎変位場によるゆがみ）の 4 操作を定義する。
選択範囲の変形・選択画素切り出しダイヤモンド DAG、レイヤー木統合、`SpaceMap::Reset` 2 層通知、レシピ E4・PSD 連携、および 24MP 実測（NFR-11・16・17）・ファズ結果を収録する。

- 収録する節（§24.1〜§24.9）：§24.1 共有ホモグラフィ・線形光核（`imaging/warp.rs`）と自由変形 `image.transform` v1（段 1）／§24.2 遠近の補正 `image.perspective` v1（段 1）／§24.3 制御格子ワープ `image.warp` v1（段 2）／§24.4 `OpState` / `apply_appended_with_inputs` / `appended_base` 拡張とゆがみ `image.liquify` v1（段 3）／§24.5 選択範囲の変形・レイヤー木統合・`SpaceMap::Reset` 2 層通知・レシピ E4・PSD 連携（段 4）／§24.6 画面と操作（段 5〜段 6、正本は `docs/design.md` §3.1・§4・§6）／§24.7 性能目標（NFR-11・16・17）・E4・ファズ（段 7 完了。ADR-269・`docs/architecture.md` §13）／§24.8 段割り計画と進捗／§24.9 段ごとの実装記録

## 25. 文字と図形（M25 の計画）

> **詳細仕様**：[docs/editing/text-shapes.md](editing/text-shapes.md)

M25「文字と図形」の技術仕様および実装記録（ADR-249・ADR-270・ADR-271）。
フォント固定素材（`Value::Font` / `Shape::Font` / `font-kura-dec/1`）と `skrifa`・`harfrust`・`tiny-skia` 直接駆動による OS 非依存の非破壊文字組版 `text.render` v1、および図形 7 種＋3 次ベジェパス `shape.render` v1 を定義する。
単一ノード純整数レイヤー効果 `layer.effects` v1（境界線・ドロップシャドウ・外側／内側光彩）、スキーマ 6・実寸解決・`effects_pad` 0 ドリフト同期・`ClippedBase`・OS フォント取り込み・PSD・レシピ・実測を収録する。

- 収録する節（§25.1〜§25.9）：§25.1 `Value::Font` / `Shape::Font` / `FontCodec` (`font-kura-dec/1`) と基盤統合（段 1）／§25.2 文字組版・描画 `text.render` v1（段 1）／§25.3 図形 7 種・3 次ベジェパス `shape.render` v1（段 2）／§25.4 レイヤー効果 `layer.effects` v1（段 3）／§25.5 レイヤー木統合・実寸解決・0 ドリフト `effects_pad`・`ClippedBase`・OS フォント取り込み・PSD・レシピ（段 4）／§25.6 画面と操作（段 5〜段 6、正本は `docs/design.md` §3.1・§4・§6）／§25.7 性能目標（NFR-11・16・17）・OS フォント非依存決定性・E4・ファズ（段 7・ADR-271）／§25.8 段割り計画と進捗／§25.9 各段の実装記録

## 26. 機械学習による選択と非破壊切り抜き（M26 の計画）

> **詳細仕様**：[docs/editing/ml-selection.md](editing/ml-selection.md)

M26「機械学習による選択と非破壊切り抜き」の技術仕様および実装記録（ADR-249 (3)・ADR-250・ADR-272・ADR-273）。
`kura-engine` 完全非接触のまま、別プロセスワーカー `--kura-ml-worker`（macOS Apple Vision `vision.foreground/1`・`vision.person/1`）で決定的な `Gray8` PNG 固定素材を生成する境界設計を定義する。
固定素材台帳 `edit_ml_assets`・`edit_ml_asset_keys`・ピン保護・GC、M21 マスクチェーン統合・非破壊「背景を削除」・上流変更 `stale` 検知＆作り直し、レシピ拒否、画面・IPC、および 24MP 実測・耐久・ファズ結果を収録する。

- 収録する節（§26.1〜§26.8）：§26.1 境界原則と生成器一覧（D1：案 M-A）／§26.2 別プロセスワーカー `--kura-ml-worker`（D2：案 W-A）／§26.3 固定素材台帳 `edit_ml_assets`・`edit_ml_asset_keys`・ピン保護・GC（D3：案 L-A）／§26.4 M21 マスクチェーン統合・非破壊「背景を削除」・上流変更時の作り直し／§26.5 レシピの扱い（D4：案 B-A）／§26.6 画面設計と IPC（D5：案 U-A）／§26.7 性能・メモリ・決定性の目標と実測（2026-12-26・段 5 完了・ADR-273）／§26.8 段割り計画と進捗

## 27. 局所トーンとかすみの除去（M33a・ADR-292）

M33a では、OS 非依存・1 ビット決定的な厳密整数有界ストリーミング・ガイドフィルタカーネル（`ops/filter/guided_core.rs`）の上に、局所トーン補正 `adjust.local_tone` v1 と DCP＋ガイドフィルタかすみ除去 `adjust.dehaze` v1（内部大気光解析 `image.dehaze_atmos` v1）を追加する。

- **共有ガイドフィルタ＆2 次元最小値核（`ops/filter/guided_core.rs`）**：符号化輝度 `Y`・入力 `p` を固定小数 `u32`（`FP_SHIFT = 18`, `FP_ONE = 2^18`、最大半径 `r = 64` の `S_II + H_II < 2^51 ≪ u64::MAX` をコンパイル時アサートで保証）へ変換し、有効画素の 2 値重み `w = (a > 0) as u32` で正規化した第 1 パス（`N = Σw`, `S_I = Σ(w·I)`, `S_p = Σ(w·p)`, `S_II = Σ(w·I²)`, `S_Ip = Σ(w·I·p)`、`eps_term = eps_fp2·N²`、`N == 0` 窓は `w2 = 0` で第 2 パスから除外）および第 2 パス（`N2 = Σw2`, `S_a = Σ(w2·a)`, `S_b = Σ(w2·b)`）の水平・縦スライディング窓和をすべて丸めなしの厳密整数加減算で実行する。`a == 0` 透明画素の隠れ RGB は統計へ一切入らず、暗チャンネル最小値（半径 `r_dcp`、水平単調デック＋縦 2 スタック最小値キューによる償却 `O(1)` 流し処理）では `a == 0` へ中立元 `FP_ONE` を供給する。`blur_core::build_strips`（`STRIP_TILE_COLS = 2`）による縦帯流し処理で画像全体の作業平面を持たず、外側行ループ 16 行ごと・タイル行境界・ストリップ完了直前で `mon.canceled()` を確認し（単一タイル行 `ty_n == 1` 対応）、作業領域は `w1`/`w2` リング・`p_row` を含め `Op::work_bytes` へ 1 バイト単位で厳密計上する。
- **`adjust.local_tone` v1（局所トーン）**：引数 `clarity`（−100〜100）・`shadows`（−100〜100）・`highlights`（−100〜100）・`radius`（2〜64 px、既定 16）。`Lift::PerFrame`・`REGION = true`・`Reach::Neighborhood { rx: 2r, ry: 2r }`・`Preview::Scaled`（`radius` を `scale_positive` で縮小し、整数ボックス半径を `r = clamp(⌊radius + 0.5⌋, 1, 64)` へ下止め丸めするため小半径では縮小近似になる）。自己ガイドフィルタ（`ε = 0.02`）で `Y = base + detail` に分離し、ベース層へ端点固定・厳密単調曲線（`LOCAL_SH_GAIN = 0.90`）、ディテール層へ `(1 + clarity/100)` を適用して色相・彩度保存再構成（`y_new ≤ 0` 厳密黒アンカー付き）を行う。恒等時は入力タイル共有・`Numeric::Exact`・`Indexed8` 保持・`param_change` 恒等間 `Area::Empty`、非恒等時は `smooth_format`・`a == 0` 画素は元バイト不変・元アルファ保持。
- **`image.dehaze_atmos` v1 ＋ `adjust.dehaze` v1（かすみの除去）**：`adjust.dehaze` の引数 `amount`（−100〜100、既定 0）・`radius`（4〜64 px、既定 16）。`NEEDS = &[("image.dehaze_atmos", 1)]`・`Lift::None`（アニメーション `Frames` 文書では追加メニューおよびプリセット一覧から除外）・`Reach::Global`（恒等時は `Reach::Same`・申告なし・`param_change` 恒等間 `Area::Empty`）・`Preview::ScaledFullAnalysis`（等倍で大気光を解析し、`radius` を `scale_positive` で縮小し、整数半径を `r_gf = clamp(⌊radius + 0.5⌋, 2, 64)`, `r_dcp = clamp(⌊r_gf / 4⌋, 1, 7)` へ下止め丸めするため小半径では縮小近似になる）。`amount > 0` で暗チャンネル事前分布＋相互ガイドフィルタ（`ε = 1e-3`, `ω_max = 0.95`, `t_min = 0.1`、グレー／RGB 共通の `/ t` 除算式）による大気散乱復元、`amount < 0` で暗チャンネル重み付きガイドベール（`VEIL_MAX = 0.75`）による大気かすみ追加を行う。総空間支持半径は厳密 `2·r_gf + r_dcp`、恒等時は入力タイル共有・`Numeric::Exact`、非恒等時は `smooth_format`・`a == 0` 画素は元バイト不変・元アルファ保持。

---

## 28. 3D LUT（`.cube`）文書添付・適用・ホワイトリスト書き出し（M33b・ADR-293）

M33b では、Adobe Cube LUT 1.0（`.cube`）をライブラリ素材 `items`（`codec::formats::FORMATS`）へ登録せず、文書に紐づく一時固定資源としてのみ読み込む 3D LUT 適用操作 `adjust.lut_3d` v1 と、明示的な 13 操作ホワイトリストによる `.cube` 書き出しを提供する。

- **`Value::Lut(Arc<Lut3d>)` と `CubeCodec`（`cube-kura-dec/1`）**：`size ∈ 2..=65`・`domain_min`/`domain_max`（有限かつ `max > min`）・任意 `title`（バイト長を `byte_len()`・上限検査へ計上）・Adobe 順（R 最速／G 中間／B 最遅）`entries`・元バイト列 `raw_bytes`（先頭 UTF-8 BOM・インライン `#` コメントを含め原本のまま保持し、Undo/Redo・下書き再開時の BLAKE3 を完全再現）を保持。`Value::digest` はドメインタグ `"kura-lut-v1"`（`-0.0 → +0.0` 正規化）。`Limits::max_lut_bytes` は 16 MiB。`shape_monitored`・`shape_work_bytes`・`format_cube_monitored`（LF 改行・小数 6 桁・Adobe 順）を備える。
- **`adjust.lut_3d` v1**：必須入力 2 つ（port 0 `Image` / `Frames`・port 1 `Lut`、`Lift::None`・`MetaAccess::Write`）、引数 `intensity`（0〜100%、既定 100%）・`colorSpace`（`working` / `srgb` / `displayP3`、既定 `working`）。`f64` 厳密 6 四面体補間（色空間往復時は符号保持・`1.0` 超非クリップの拡張 sRGB OETF/EOTF を適用）、入力 `meta.icc` の既知プロファイル（Display P3 / sRGB）を `working_color_space` より優先し、全 `LutColorSpace` で未管理 ICC に `ColorSpaceAssumed` を警告する。`intensity == 0.0` でビット完全素通し（タイル共有・`Numeric::Exact`・`Gray*`／`Indexed8` 保持）、非恒等時は `Indexed8` パレットのみ更新・`Gray* → Rgb*` 拡張（`GRAY` ICC を RGB 作業色空間 ICC へ置換）・元アルファ保持。`REGION = true`・`Reach::Same`・`reach_for`（port 1 は `intensity == 0.0` で `Reach::Empty`、それ以外は `Reach::Same`）・`Preview::Scaled`（`Shape::Lut` は無縮小素通し）。
- **明示 13 操作ホワイトリスト `.cube` 書き出し（`kura_engine::lut_export`）**：先に無効ノード・未到達ブランチを刈ってから、到達可能ノードを `adjust.exposure`・`adjust.tone`・`adjust.levels`・`adjust.curves`・`adjust.invert`・`adjust.posterize`・`adjust.threshold`・`adjust.white_balance`・`adjust.hsl`・`adjust.vibrance`・`adjust.color_balance`・`adjust.channel_mixer`・`adjust.lut_3d` の 13 操作と照合する。不連続操作（`adjust.threshold`・`adjust.posterize`）は格子点上での厳密一致であり、格子間は LUT 補間による近似となる。有効な非許可ノードがあれば `blocking_ops` を返して拒否。合成 `Rgb16` 恒等格子（`size × size²`、`size ∈ {17, 33, 65}`、`working_color_space == None` では主入力 ICC を継承）を `engine.render` で評価し、描画前に書き出し先・壊れたシンボリックリンク・ライブラリ内を検証したうえで、正規化済み親ディレクトリへ束縛した `.kura-lut-*.tmp`（`create_new(true)` 衝突再試行・`O_NOFOLLOW`・`0o644 & ~umask`・`sync_all` → 再照合 → `rename` → 親 `sync_all`）で原子的に書き出す。


---

## 29. EQ マッチ・スペクトログラム帯域編集（`audio.band_edit` v1・M34a・ADR-294）

M34a では、音声エディタに 0 新エンジン操作の **EQ マッチ** と、スペクトログラム上の 2D 時間×周波数範囲選択・帯域消しゴムを支える **`audio.band_edit` v1** を追加する。

- **`audio.band_edit` v1（`ops/audio/band_edit.rs`）**：1 必須 `Audio` 入力 → `Audio` 出力（`NEEDS = &[]`・`Lift::None`・`MetaAccess::Map`・`TimeMap::Identity`）。引数は `fftSize ∈ {2048, 4096}`（既定 `2048`）と `regions: Vec<BandRegion>`（`ParamKind::BandRegions`、`Origin::Source`、最大 64 領域；65 個以上は `IssueCode::BadParams`）。各領域は `startFrame < endFrame`・`0.0 <= lowHz < highHz <= 30_000.0`・`gainDb ∈ [-120.0, 24.0]`（`<= -119.999 dB` は厳密 0.0 消去）・`featherMs ∈ [0.0, 200.0]`・`featherOct ∈ [0.0, 2.0]`・`channel ∈ {all, left, right, mid, side}`。`resolve()` はクリップ外領域（`startFrame >= frames`）を事前除外し部分重なり領域のみ `[0, frames)` へ交差してから端点延長し、`effective_reach` と `BandEdit::kernel` で完全同一の解決済み領域を共有する。周期 Hann 窓・`hop = N/4`（Hann² COLA 定数 `1.5`）の決定的チャンク分割差分 STFT/iSTFT により、各フレーム `j` で有効領域がかかる場合のみ `(g(j, k) − 1) X_k` を逆変換し、必ずフレーム番号昇順に重み加算する（組ごとの値非影響 4 スロットリングキャッシュ `j.rem_euclid(4)` を持ち、`work_bytes` へ `delta` バッファと管理領域を含める）。ステレオ M/S 領域がある場合は `lane_width = 2` で合成 2×2 ゲイン行列の ∞-ノルムを `MAX_COMBINED_GAIN = 1024.0` に統一制限して変換する。非恒等時は `Reach::Window { before: 3*hop, after: 3*hop, align: hop, frames }`、恒等時は `Identity` カーネル・`Reach::SameTime`・`Numeric::Exact`。スペクトログラム面では `B` を全画面共通の A/B 比較に保ったまま **`E`** で帯域選択（消しゴム）を切り替え、`Marks::BandEdit` 経由で下流 `audio.trim`／`audio.resample` を通した順射影オーバーレイを表示する。
- **EQ マッチ（0 新エンジン操作、`kura-core/src/edit/editor/audio/eq_match.rs`）**：確定済み（非 provisional）の計画上で、既存の `audio.eq` ノードへ適用する場合はそのノードの入力ポート（`SpecSide::Input`）を解析して二重掛けを防ぎ、新規追加時は `addEqNode` と同一の挿入位置（最初の `audio.normalize` の直前、なければグラフ最終出力）を解析する（出力・内部ポートとも無条件に上流解析解決済みを確認し、ロックを解放したまま有界窓ストリーミング解析）。リファレンス音声はライブラリ内音声アイテムまたは検証済み外部音声ファイル（絶対パス・非シンボリックリンク・通常ファイル・Unix は `O_NOFOLLOW | O_NONBLOCK` で開いた `File` ハンドルをパス非再解決のまま `CodecSet::shape_reader_staged` / `decode_stream_with` へ渡す）を有界部分窓 `StreamingSpecSink` で `kura-spec/1` 帯域パワー平均へ変換する。要求ごとの上書き中止・`edit_eq_match_cancel`・1 スロット帯域パワーキャッシュ・`headRev` 陳腐化検知を備え、共通帯域 `20 Hz .. min(nyq_target, nyq_ref) * 0.95`（かつ `<= min(0.49 * target_rate, 30_000 Hz)`）に −70 dB フロア保護・エネルギー重み付き平均オフセット除去・1/3 オクターブ余弦平滑化・マスク帯域の弱いゼロ引き戻し正則化（重み `0.05`）・強さ乗算・`±maxGainDb` クランプを行い、`audio.eq` v2 のバンド列（`4..=16` バンド）へフィットして `Step::ApplyEqMatch`（無効 `audio.eq` は同時有効化する 1 Undo 単位）で適用する。

---

## 30. シームレスループクロスフェード・スマートループ点探索（`audio.loop_crossfade` v1・M34b・ADR-295）

M34b では、音声エディタのループツール（`R`）に、両側クリックなしクロスフェード操作 **`audio.loop_crossfade` v1** と、確定済み出力に対するロック外・有界窓の相互相関＋ゼロ交差ループ点探索（`snap.rs`）を追加する。

- **`audio.loop_crossfade` v1（`ops/audio/loop_crossfade.rs`）**：1 必須 `Audio` 入力 → `Audio` 出力（`NEEDS = &[]`・`Lift::None`・`MetaAccess::Write`・`TimeMap::Identity`・`SpaceMap::Identity`）。引数は `loop: Option<FrameRange>`（JSON `"loop"`、`ParamKind::FrameRange`・`Origin::Source`・`BindKind::Loop | BindKind::Time`）・`fadeMs: f64`（`0.0..=10_000.0`、既定 `50.0`）・`curve: "equalPower" | "linear"`（既定 `"equalPower"`）。サンプル換算は `((fade_ms * rate / 1000.0) + 0.5) as u64`、有効長は `fade = req.min(start).min((end - start) / 2)`（短縮時は `apply()` と `audio_kernel()` の双方で同一の `IssueCode::OutOfRange` 警告を発出）。`loop == None` は `audio.set_loop` と同様に `WithMeta`（`passthrough() == Some(0)`・`Reach::SameTime`・`Numeric::Exact`・`Work::ZERO`）で `meta.loop_range = None` へ消去し、`fade == 0`（`fadeMs == 0.0`・`start == 0`・`end - start < 2` を含む）もサンプルを一切変えずループメタデータのみ書き込む。`fade > 0` では `[end - fade, end)` のみへ `donor = input[start - fade + i]`（フェードイン）と `tail = input[t]`（フェードアウト）を `u = (i + 0.5) / fade`（`crate::math::{sin, cos}` のみ、有限結果を `±f32::MAX` へクランプ）で合成し、イントロ遷移 `start - 1 -> start` と区間外全サンプルをビット完全維持したまま `end - 1 -> start` も無段差で接続する。`Reach` は厳密有界の 2 区間 `Reach::Segments`（`Reach::Global` 不使用）とし、`render/estimate.rs` の `stream_windows_bound_for` が `Reach::Aligned` の有界逆像およびノード別副区間＋ペアワイズ交差区間の窓ピークを検証することで、60 分ステレオ保存でも `SAVE_N = 192 MiB` 内に収める。`AudioMeta.loop_range` への書込みにより WAV `smpl`・Ogg Vorbis `LOOPSTART`/`LOOPLENGTH`・FLAC `LOOPSTART`/`LOOPLENGTH`・AIFF `INST`/`MARK` へ自動反映される。
- **スマートループ点探索（`kura-core/src/edit/editor/audio/snap.rs`）**：`Editor::find_seamless_loop_points` は確定済み（非 provisional・`rev == head_rev`・`missing_solves`／`missing_port_solves` 解消済み）のグラフ上で、実効ループライターが下流に時間変化操作を持たない有効な `audio.loop_crossfade` であればその入力ポート（`PortSide::Input`）を `WindowPairSink` で評価する。`SourceData::Ready`／`Render` ともロック解放後に `preview_threads()` 見積もりと `MemoryBudget`（`Class::Interactive`、ワークバッファ込み）を確保し、`start`・`end` 周辺のみを有界読込する（`Latest` 世代を消費せず中止確認あり）。半径は既定 `min(rate / 4, (end - start) / 4)`・上限 `24_000` フレーム（48 kHz で 0.5 秒）。モノラル平均（非有限サンプル無害化）のゼロ交差を有界ヒープで収集し（`[lo, hi]` 厳密制限・元 `start`/`end` および `frames` 終端を常時保持、最大 64 候補・8 未満時は均等補完）、クリップ端での縮小相関窓（16 サンプル以上、極短クリップは 1 以上）・外側コンテキスト不在時の継ぎ目連続性・元 `(start, end)` ベースライン保持により最適対を選び、計算後の `head_rev` 不変を確認して `FoundLoopPoints` を返す。
- **ハンドル・UI 統合**：`handles.rs` は `Handle::Loop` で `audio.set_loop` と `audio.loop_crossfade` の双方を対象とし、`TimeMap::map_audio_meta` と同じ切り詰め規則で `Marks::Loop` を写像して下流 `audio.trim` に切られた未編集端を保持する。`targetLoopNode` は下流に有効なループライターがない有効ノードのみを選択し、`reusableLoopCrossfadeNode` は恒等な `audio.trim`・`audio.resample` を透過する。`LoopFields`（`AudioCapsule.tsx`）と `audioTools.ts` は `pendingSteps`・`view.solving`・`loopSnapBusy`・`lutBusy` で操作を抑止し、探索前後の意図世代（選択・ループ・ドラッグ・対象ノード・`headRev`）を再検証、ステップ受理後のみ成功通知（二重クリック抑止・未変更時 no-op 通知）を出し、高相関（`>= 0.85`）時に直線曲線を既定選択、再利用ノードの `fadeMs`/`curve` 同期、文字列下書き `fadeMsText`（空欄許容・blur 復元・無効時ボタン無効）、短イントロ／短ループ長（`(end - start) / 2 < fadeFrames`）警告ヒントを提供する。
