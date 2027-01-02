/** 書き出し・ドラッグアウト・保存ジョブの文言。 */

/** 書き出しの名前と形式（書き出しのシートと持ち出しの設定で共有。M15 段 6）。 */
export const exportOptions = {
  name: '名前',
  template: 'テンプレート',
  templatePlaceholder: '空なら元のファイル名',
  tokens: '使える語：{名前} {元の名前} {番号} {ユニット} {幅} {高さ}',
  style: '書き方',
  styles: {
    keep: 'そのまま',
    snake: 'snake_case',
    kebab: 'kebab-case',
    pascal: 'PascalCase',
    camel: 'camelCase',
  },
  ascii: 'ASCII の文字だけにする',
  image: '画像の形式',
  audio: '音声の形式',
  original: 'そのまま',
  playable: '変えない（エンジンが読めない形式は変える）',
  to: (format: string) =>
    format.toLowerCase() === 'psd' ? 'PSD（レイヤー付き）にする' : `${format.toUpperCase()} にする`,
  manifest: 'kura-export.json を添える',
  preview: '名前のプレビュー',
  previewMore: (n: string) => `ほか ${n} 件`,
  previewEmpty: '見本を作れませんでした',
  convertTo: (format: string) => `${format.toUpperCase()} に変える`,
} as const;

/** 書き出しのシート（⌘⇧E。M15 段 6）。 */
export const exportSheet = {
  title: '書き出す',
  count: (n: string) => `${n} 項目`,
  dest: '書き出し先',
  choose: '選ぶ…',
  noDest: 'まだ選んでいません',
  projectHint: (name: string) =>
    `プロジェクト「${name}」の中です。持ち出しの設定を入れました（終わったら再照合します）`,
  start: '書き出す',
} as const;

/** 連番 PNG 書き出しダイアログ（M29-2）。 */
export const pngSequence = {
  title: '連番 PNG 書き出し',
  pickTitle: '連番 PNG の書き出し先フォルダを選ぶ',
  loading: '素材の情報を読み込んでいます…',
  loadFailed: (reason: string) => `素材の情報を読み込めませんでした：${reason}`,
  modeAnimated: (frames: string) => `アニメーション（${frames} コマ）`,
  modeAnimatedUnknown: 'アニメーション',
  modeGrid: (w: string, h: string, cells: string) =>
    `スプライトシート格子（${w} × ${h} · ${cells} セル）`,
  animTagsUnavailable:
    'プレビュー画像の上限などによりタグ一覧を取得できなかったため、全フレーム書き出しになります',
  dest: '書き出し先',
  choose: '選ぶ…',
  noDest: 'まだ選んでいません',
  createSubfolder: 'サブフォルダを作成',
  prefix: 'ファイル名の接頭辞',
  prefixPlaceholder: '例：hero',
  digits: '連番の桁数',
  digitsValue: (n: number) => `${n} 桁`,
  scope: '書き出す範囲',
  scopeAllFrames: 'すべてのフレーム',
  scopeAllTags: 'すべてのタグ',
  scopeTag: (name: string) => `タグ：${name}`,
  tagOrder: 'タグの再生方向',
  tagOrderExpand: 'タグ再生順を展開',
  tagOrderSource: '元フレーム順',
  skipEmptyCells: '完全透明セルを除外',
  writeJsonSidecar: 'JSON メタデータも同時書き出し',
  collision: '同名ファイルがあるとき',
  collisionAbort: '既存ファイルがあれば中止',
  collisionOverwrite: '上書き',
  preview: '出力ファイルのプレビュー',
  previewRange: (first: string, last: string, count: string) =>
    `${first} 〜 ${last}（${count} ファイル）`,
  previewSingle: (only: string) => `${only}（1 ファイル）`,
  previewRangeMax: (first: string, last: string, maxCount: string) =>
    `${first} 〜 ${last}（最大 ${maxCount} 枚・完全透明セルは書き出し時に除外）`,
  previewSingleMax: (only: string) => `${only}（最大 1 枚・完全透明セルは書き出し時に除外）`,
  previewUnknownCount: (first: string) => `${first} 〜（枚数は書き出し時に確定）`,
  previewSidecar: (file: string) => `＋ ${file}`,
  previewSubfolder: (dir: string) => `${dir}/`,
  previewEmpty: '書き出せるフレームがありません',
  previewCapExceeded: (count: string, max: string) =>
    `フレーム数（${count}）が上限（${max}）を超えています`,
  exporting: '書き出し中…',
  start: '書き出す',
  done: (count: string) => `${count} 枚の連番 PNG を書き出しました`,
  doneWithSkipped: (count: string, skipped: string) =>
    `${count} 枚の連番 PNG を書き出しました（空セル ${skipped} 件を除外）`,
} as const;

/** 持ち出しの設定のシート（M15 段 6）。 */
export const presetSheet = {
  title: (name: string) => `「${name}」の持ち出しの設定`,
  hint: 'ドラッグアウトと、このプロジェクトの中への書き出しで使う名前と形式です',
  save: '保存',
  saved: '持ち出しの設定を保存しました',
} as const;

export const dragOut = {
  hint: (target: string) => `ウインドウの外へ出すと持ち出し · ${target}`,
  hintPlain: 'ウインドウの外へ出すと持ち出し（名前と形式はそのまま）',
  failed: (msg: string) => `ドラッグで持ち出せませんでした：${msg}`,
  skipped: (n: string) => `ゴミ箱の中・見つからない ${n} 項目は持ち出しません`,
  missed: (n: string) => `${n} 項目を渡せませんでした（作れなかった・間に合わなかった）`,
  incomplete: (n: string) => `渡したフォルダの中の ${n} ファイルを作れませんでした`,
  missedAndIncomplete: (n: string, files: string) =>
    `${n} 項目を渡せず、渡したフォルダの中の ${files} ファイルを作れませんでした`,
} as const;

export const exporting = {
  nothing: '書き出す項目を選んでください',
  pickTitle: '書き出し先のフォルダを選ぶ',
  label: '書き出しの進捗',
  queued: '書き出しの順番を待っています',
  running: '書き出し中',
  done: (n: string) => `${n} 項目を書き出しました`,
  failed: '書き出しに失敗しました',
  canceled: '書き出しを中止しました',
  canceledDetail: (n: string) => `${n} 項目は書き出し済みです`,
  reveal: 'Finder で表示',
} as const;

export const savingJob = {
  label: '保存の進捗',
  unnamed: 'アイテム',
  queued: (name: string) => `「${name}」の保存の順番を待っています`,
  running: (name: string) => `「${name}」を保存しています`,
  paused: (name: string) => `「${name}」の保存を一時停止しています`,
  revertQueued: (name: string) => `「${name}」を戻す順番を待っています`,
  revertRunning: (name: string) => `「${name}」を戻しています`,
  revertPaused: (name: string) => `「${name}」を戻すのを一時停止しています`,
  resumeNote: '再開すると初めから書き直します',
} as const;
