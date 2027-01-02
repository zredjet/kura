/** 時刻入力欄（`TimeField`）専用の最小文言（起動チャンクから `editor/audio.ts` 全体を分離するため独立）。 */
export const editorAudioTimeField = {
  samples: (n: string) => `${n} サンプル`,
  timeField: (label: string) => `${label}（分:秒.ミリ秒）`,
  badTime: '「1:02.345」の形で入れてください',
} as const;
