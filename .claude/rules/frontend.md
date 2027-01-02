---
paths:
  - "src/**/*.{ts,tsx,css}"
---

# フロントエンドのルール

- 色・余白・角丸・文字サイズは `src/styles/tokens.css` の CSS 変数だけを使う。色コードの直書き禁止。
- コンポーネントは `src/components/`（汎用部品）と `src/features/<機能>/`（画面）に分ける。
- IPC は `src/ipc/generated/*.ts`（`tauri-specta`＋`src-tauri/src/ipc_split/` が自動生成、手動編集禁止）を `src/ipc/` のラッパー経由で呼ぶ。`src/ipc/`・`src/dev/` 以外からの直接 import は R4 で禁止。
- アイテムの種類（`items.kind`）の型・並び・述語は `src/ipc/kinds.ts` だけから使う（bindings の定数 `ITEM_KINDS` を読む。`'image' | 'video' | 'audio'` のような型や種類の並びを画面ごとに書かない。並びは 画像・動画・音楽・フォント・3D）。検索のフィールド名・種類の語・記号の表も `src/ipc/queryConstants.ts`（`QUERY_FIELD_NAMES`・`QUERY_SYMBOLS`）と `src/ipc/kinds.ts`（`QUERY_KIND_WORDS`）経由で読み、手動でコピーしない（M11・ADR-299）。
- 画像・動画・音声とその派生（サムネイル・ジャケット・波形・試聴の PCM・アニメのストリップ）の URL は `src/ipc/media.ts` の関数だけで組み立てる（`kura://localhost/...`。`kura://` の文字列をほかに書かない）。
  - `thumbUrl(hash, size, rev)`：`/thumb/{hash}/{s|l}`。`rev`（`thumbRev`）が 0 より大きいときだけ `?r={rev}` を付ける（作り直したサムネイルを WebKit のメモリのキャッシュから出さないため。`rev` は省けない）。呼ぶのは `src/components/MediaImage` だけ（市松模様・ドット絵の最近傍・フォントの mask をそこで適用する）。サムネイルを出す場所はすべて `MediaImage` を通す。
  - サムネイルがあるかは `hasThumb(thumbState)`（`ready` か、作り直すまで今の画像を出す `stale`）。`thumbState === 'ready'` で判定しない。
  - `artUrl(hash)`・`fileUrl(hash)`・`playUrl(hash)`：ジャケット・元のファイル・再生用（Range 対応）。
  - `peaksUrl(hash)`：`/peaks/{hash}`（波形のレベル `kura-peaks`。immutable）。`fetch` して `src/lib/asset/peaks.ts` の `parsePeaks` で読む。
  - `waveUrl(hash)`：`/wave/{hash}/1`（ジャケットのない音声のタイルの小さな波形。棒のアルファの PNG を `mask-image` に使う。immutable。形を変えたら番号を上げる）。呼ぶのは `src/features/library/TileWave.tsx` だけ。
  - `pcmUrl(hash, start, end)`：`/pcm/{hash}/{start}-{end}`（試聴の PCM。フレームの半開区間で、0 以上の整数・`start < end`。キャッシュしない）。`fetch` して `src/lib/asset/wav.ts` の `readPcmWav` で読む（`decodeAudioData` は使わない。コンテキストのレートに変換されてループ点がサンプルで合わなくなる）。
  - `animUrl(hash, rev)`：`/anim/{hash}/1`（アニメのストリップの PNG。immutable。ストリップの並べ方を変えたら番号を上げる）。`rev` は `item_anim_get` の `AnimDto.rev`（格子のストリップは格子ごとに変わる）で、0 より大きいときだけ `?r={rev}`。
  - `editTileUrl(session, rev, level, frame, tx, ty, format)`：`/edit/{session}/{rev}/{レベル}/{frame}/{tx}/{ty}`（エディタの表示のタイル。
    1 辺 256。`format` が `png` なら `.png`、`rgba` なら RGBA8 の行。immutable。M12）。rev は「そのタイルが最後に変わった rev」で、
    レベルは Rust が決めた `view.level`。session・rev・レベル・番号の形が合わなければ RangeError。
  - `media.test.ts` が、`kura://` の組み立て・`thumbUrl` の呼び出し・`thumbState` の `'ready'` だけの判定がほかのファイルにないことを監視する（コメントは除く。自己点検の `src/dev/selftest.ts` は壊れた URL を意図的に組み立てるので外す）。
- ループの試聴は `src/lib/assetAudio.ts` の `Audition` を通す。`AudioBufferSourceNode` の `loopStart`・`loopEnd` を使わない（秒に変換するとサンプルがずれる。本体だけのバッファを `loop` で回す）。コンテキストは `ContextPool` から元のレートで取る。
  - 画面からは `src/features/asset/auditionStore.ts`（始める・止める・L のキー。プレーヤーを一時停止する）を通し、コンテキストの持ち主は `src/features/asset/audioRuntime.ts`（試聴と効果音で分け合い、ライブラリの画面を離れるときに閉じる）。試聴は `Audition.startProbed`（/pcm の先頭の 1 フレームの応答で、PCM と同じ読み取りの長さ・ループ点を知る）で始める。`item_asset_get` の `facts.audio.frames` は解析のときの長さで、試聴のループの長さ超えの表示と波形の区間に使う（デコーダが変わるとサンプルがずれるので、鳴らす区間の計画には使わない）。
- 一覧・グリッド・キューは必ず仮想スクロール。1 万件を DOM に並べない。
- 検索結果は ID 配列（`Int32Array` など）で保持し、詳細は見えている範囲だけ取得してキャッシュする。
- ドメインデータを `localStorage` に置かない（サイドバーの開閉など見た目の設定だけ可）。
- インタラクティブ要素は `<button>` / `<a>` / `<input>`。`div` に `onClick` を付けない。アイコンだけのボタンには `aria-label`。
- アニメーション（画面の移り変わり）は 120〜200ms の ease-out。`prefers-reduced-motion` のときは切る。
- 素材のアニメ・スプライトのコマ送りは上の規則の外で、ファイルのコマの長さ（0ms は 100ms）で描く（canvas の `drawImage`。経過時間から `src/lib/asset/timeline.ts` の `frameAt` でコマを決め、タイマーの刻みに頼らない）。ただし `prefers-reduced-motion` のときは自動で再生しない（先頭のコマと再生ボタンを出し、押したときだけ回す）。
- UI 文言はドメイン別辞書（`src/i18n/ja/{app,library,kinds}.ts`・`src/i18n/ja/workflows/*.ts`・`src/i18n/ja/editor/*.ts`）から最小単位で直接 import する（モノリシックバレル `src/i18n/ja.ts` を再導入しない。ADR-304）。
- テストは Vitest + Testing Library。ロジック（キュー操作、検索トークン化）はフックや純粋関数に切り出してテストする。DOM・ブラウザ API に依存する TS テストは `*.dom.test.ts`（またはコンポーネントは `*.test.tsx`）とし、`.test.ts` に `// @vitest-environment jsdom` を書かない（ADR-298）。
