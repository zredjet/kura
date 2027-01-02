/**
 * レシピの軽量メタ情報ヘルパ（`EDIT_OPS` / `opsCatalog` に依存しない純粋関数）。
 * サイドバー等の初期チャンク側から安全に参照できる。
 */

import { editorCore } from '../../i18n/ja/editor/core';
import type { ItemKind } from '../../ipc/kinds';

/** レシピが扱う種類（音声の操作があれば音声、ほかは画像）。 */
export type RecipeMedia = Extract<ItemKind, 'image'> | Extract<ItemKind, 'audio'>;

const AUDIO_FORMATS = new Set(['wav', 'flac', 'ogg', 'mp3', 'aac', 'm4a', 'aiff']);

/** 操作の列（と任意の事前解析ステップ・出力形式）から、画像のレシピか音声のレシピか。 */
export function recipeMedia(
  ops: readonly string[],
  meta?: {
    preSteps?: readonly { type: string }[];
    format?: string | null;
  },
): RecipeMedia {
  if (ops.some((op) => op.startsWith('audio.'))) return 'audio';
  if (meta?.preSteps?.some((p) => p.type === 'audioTrimSilence')) return 'audio';
  if (meta?.format && AUDIO_FORMATS.has(meta.format)) return 'audio';
  return 'image';
}

/** 音声レシピへ追加する既定の無音自動トリム事前解析ステップ（-60 dBFS / 最小 100 ms / 余白 10 ms）。 */
export const DEFAULT_AUDIO_TRIM_PRE_STEP = {
  type: 'audioTrimSilence' as const,
  thresholdDb: -60,
  minSilenceMs: 100,
  padMs: 10,
};

/** 形式の ID の表示名（PNG など）。 */
export function formatLabel(format: string): string {
  return (editorCore.formats as Record<string, string>)[format] ?? format.toUpperCase();
}

/** 出力の形式を決めていれば、その形式の ID（「元と同じ」なら null）。 */
export function outputFormat(
  outputs: readonly { format?: { type: string; format?: string } }[],
): string | null {
  const f = outputs[0]?.format;
  return f?.type === 'to' && f.format ? f.format : null;
}
