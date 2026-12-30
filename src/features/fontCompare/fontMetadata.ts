/**
 * フォント比較ビューの純粋ヘルパー（M29-1）。
 * `items.codec_info` の安全なパース、`.ttc` / `.otc` コレクション判定、
 * 可変フォント軸情報の抽出、CSS `font-feature-settings` / `font-variation-settings` 合成を担う。
 */

import { isUnitEntry, unitIdOf } from '../../ipc/items';
import { getCached, getCachedUnit } from '../../stores/itemCache';

export interface FontFeatures {
  liga: boolean;
  tnum: boolean;
  palt: boolean;
}

export interface FontWghtRange {
  min: number;
  max: number;
}

export interface ParsedFontMetadata {
  format: string | null;
  family: string | null;
  style: string | null;
  fullName: string | null;
  postscriptName: string | null;
  glyphs: number | null;
  faces: number | null;
  variable: boolean;
  wghtRange: FontWghtRange | null;
  isCollection: boolean;
}

const COLLECTION_FORMATS = new Set(['ttc', 'otc']);

function nonEmptyString(value: unknown): string | null {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null;
}

function positiveInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value > 0
    ? Math.floor(value)
    : null;
}

function parseWghtRange(fontObj: Record<string, unknown>): FontWghtRange | null {
  const axes = fontObj.axes;
  if (!Array.isArray(axes)) {
    return null;
  }
  for (const axis of axes) {
    if (!axis || typeof axis !== 'object') continue;
    const rec = axis as Record<string, unknown>;
    if (rec.tag !== 'wght') continue;
    const min = typeof rec.min === 'number' && Number.isFinite(rec.min) ? rec.min : null;
    const max = typeof rec.max === 'number' && Number.isFinite(rec.max) ? rec.max : null;
    if (min !== null && max !== null && min <= max) {
      return { min, max };
    }
  }
  return null;
}

/** `.ttc` / `.otc` 拡張子・形式、または複数 face を持つフォントコレクションか。 */
export function isFontCollection(
  ext: string,
  format: string | null,
  faces: number | null,
): boolean {
  const extKey = ext.trim().toLowerCase().replace(/^\./, '');
  const fmtKey = format ? format.trim().toLowerCase() : '';
  return (
    COLLECTION_FORMATS.has(extKey) ||
    COLLECTION_FORMATS.has(fmtKey) ||
    (faces !== null && faces > 1)
  );
}

/** `ItemDetailDto.codecInfo`（JSON）と拡張子からフォントのメタデータを安全に取り出す。 */
export function parseFontMetadata(codecInfo: string | null, ext: string): ParsedFontMetadata {
  let codec: string | null = null;
  let fontObj: Record<string, unknown> | null = null;
  if (codecInfo) {
    try {
      const parsed: unknown = JSON.parse(codecInfo);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        const root = parsed as Record<string, unknown>;
        codec = nonEmptyString(root.codec)?.toLowerCase() ?? null;
        if (root.font && typeof root.font === 'object' && !Array.isArray(root.font)) {
          fontObj = root.font as Record<string, unknown>;
        }
      }
    } catch {
      // 壊れた JSON でも拡張子ベースの判定・表示は継続する
    }
  }

  const extKey = ext.trim().toLowerCase().replace(/^\./, '');
  const format = codec ?? (extKey || null);
  const family = fontObj ? nonEmptyString(fontObj.family) : null;
  const style = fontObj ? nonEmptyString(fontObj.style) : null;
  const fullName = fontObj ? nonEmptyString(fontObj.fullName) : null;
  const postscriptName = fontObj ? nonEmptyString(fontObj.postscriptName) : null;
  const glyphs = fontObj ? positiveInt(fontObj.glyphs) : null;
  const faces = fontObj ? positiveInt(fontObj.faces) : null;
  const wghtRange = fontObj ? parseWghtRange(fontObj) : null;
  const variable = Boolean(fontObj?.variable) || wghtRange !== null;

  return {
    format,
    family,
    style,
    fullName,
    postscriptName,
    glyphs,
    faces,
    variable,
    wghtRange,
    isCollection: isFontCollection(ext, format, faces),
  };
}

/** 表示用の形式バッジ文字列（`OTF`・`TTF`・`WOFF2`・`TTC` 等）。 */
export function fontFormatBadge(meta: ParsedFontMetadata, ext: string): string {
  const key = (meta.format ?? ext.replace(/^\./, '')).trim();
  return key ? key.toUpperCase() : 'FONT';
}

/** OpenType 機能のトグル状態を CSS `font-feature-settings` 値に合成する。 */
export function composeFontFeatureSettings(features: FontFeatures): string {
  return `"liga" ${features.liga ? 1 : 0}, "tnum" ${features.tnum ? 1 : 0}, "palt" ${features.palt ? 1 : 0}`;
}

/** 太さスライダー値を CSS `font-variation-settings` 値に合成する。 */
export function composeFontVariationSettings(weight: number): string {
  const clamped = Math.min(900, Math.max(100, Math.round(weight)));
  return `"wght" ${clamped}`;
}

/** 選択エントリ内のキャッシュ済みフォント状態（同期 UI 判定用）。 */
export function inspectFontSelection(entries: readonly number[]): {
  cachedFontIds: number[];
  fontUnitCount: number;
  canCompareSelection: boolean;
} {
  const cachedFontIds: number[] = [];
  const seen = new Set<number>();
  let fontUnitCount = 0;

  for (const entry of entries) {
    if (isUnitEntry(entry)) {
      const unit = getCachedUnit(unitIdOf(entry));
      if (unit && unit.kinds.includes('font')) {
        fontUnitCount += 1;
      }
      continue;
    }
    if (seen.has(entry)) continue;
    const item = getCached(entry);
    if (item && item.kind === 'font') {
      seen.add(entry);
      cachedFontIds.push(entry);
    }
  }

  const canCompareSelection =
    cachedFontIds.length >= 2 ||
    (fontUnitCount > 0 && entries.length >= 2 && cachedFontIds.length + fontUnitCount >= 2);

  return { cachedFontIds, fontUnitCount, canCompareSelection };
}
