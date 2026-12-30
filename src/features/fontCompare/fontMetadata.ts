/**
 * フォント比較ビューの純粋ヘルパー（M29-1）。
 * 実機 Rust/Swift プローブ（`FontInfo`）の `items.codec_info` JSON 解析、
 * `.ttc` / `.otc` コレクション判定、CSS `font-feature-settings` / `font-variation-settings` 合成、
 * および非ブロッキング・短絡打ち切り型のフォント選択判定を担う。
 */

import { getItems, isUnitEntry, queryIds, unitIdOf } from '../../ipc/items';
import { getCached, getCachedUnit } from '../../stores/itemCache';

export interface FontFeatures {
  liga: boolean;
  tnum: boolean;
  palt: boolean;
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
  isCollection: boolean;
}

const COLLECTION_FORMATS = new Set(['ttc', 'otc']);
const PROBE_CHUNK = 200;

function nonEmptyString(value: unknown): string | null {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : null;
}

function positiveInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value > 0
    ? Math.floor(value)
    : null;
}

function normalizeExt(ext: string): string {
  return ext.trim().toLowerCase().replace(/^\./, '');
}

/**
 * `.ttc` / `.otc` 拡張子・形式、または静的フォントで複数 face を持つコレクションか。
 * macOS CoreText は単体の可変フォント（`.ttf` / `.otf`）でも名前付きインスタンスごとに
 * 複数の `CTFontDescriptor` を返すため、`variable === true` のときは `faces > 1` で誤判定しない。
 */
export function isFontCollection(
  ext: string,
  format: string | null,
  faces: number | null,
  variable = false,
): boolean {
  const extKey = normalizeExt(ext);
  const fmtKey = format ? format.trim().toLowerCase() : '';
  if (COLLECTION_FORMATS.has(extKey) || COLLECTION_FORMATS.has(fmtKey)) {
    return true;
  }
  if (variable) {
    return false;
  }
  return faces !== null && faces > 1;
}

/**
 * `ItemDetailDto.codecInfo`（JSON）と拡張子からフォントのメタデータを安全に取り出す。
 * 実機 `Fonts.swift` / `FontInfo` の出力フィールド（`codec`, `family`, `style`, `fullName`,
 * `postscriptName`, `glyphs`, `faces`, `variable`）のみを読む。
 */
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

  const extKey = normalizeExt(ext);
  const format = codec ?? (extKey || null);
  const family = fontObj ? nonEmptyString(fontObj.family) : null;
  const style = fontObj ? nonEmptyString(fontObj.style) : null;
  const fullName = fontObj ? nonEmptyString(fontObj.fullName) : null;
  const postscriptName = fontObj ? nonEmptyString(fontObj.postscriptName) : null;
  const glyphs = fontObj ? positiveInt(fontObj.glyphs) : null;
  const faces = fontObj ? positiveInt(fontObj.faces) : null;
  const variable = Boolean(fontObj?.variable);

  return {
    format,
    family,
    style,
    fullName,
    postscriptName,
    glyphs,
    faces,
    variable,
    isCollection: isFontCollection(ext, format, faces, variable),
  };
}

/**
 * 表示用の形式バッジ文字列（`OTF`・`TTF`・`WOFF2`・`TTC`・`OTC` 等）。
 * `.otc` はマジックバイトが `.ttc` と同じ `ttcf` のため、`codec` より拡張子を優先して `OTC` を出す。
 */
export function fontFormatBadge(meta: ParsedFontMetadata, ext: string): string {
  const extKey = normalizeExt(ext);
  if (COLLECTION_FORMATS.has(extKey)) {
    return extKey.toUpperCase();
  }
  const key = (meta.format ?? extKey).trim();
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

/** 選択エントリ内のキャッシュ済みフォント状態（同期 UI 判定用・3 入口共通）。 */
export function inspectFontSelection(entries: readonly number[]): {
  cachedFontIds: number[];
  fontUnitCount: number;
  hasMultiFontUnit: boolean;
  canCompareSelection: boolean;
} {
  const cachedFontIds: number[] = [];
  const seen = new Set<number>();
  let fontUnitCount = 0;
  let hasMultiFontUnit = false;

  for (const entry of entries) {
    if (isUnitEntry(entry)) {
      const unit = getCachedUnit(unitIdOf(entry));
      if (unit && unit.kinds.includes('font')) {
        fontUnitCount += 1;
        if (unit.kinds.length === 1 && unit.kinds[0] === 'font' && unit.count >= 2) {
          hasMultiFontUnit = true;
        }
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
    hasMultiFontUnit ||
    (fontUnitCount > 0 && entries.length >= 2 && cachedFontIds.length + fontUnitCount >= 2);

  return { cachedFontIds, fontUnitCount, hasMultiFontUnit, canCompareSelection };
}

/**
 * 選択エントリ内にフォントが 2 件以上含まれるかを非ブロッキングに判定する。
 * キャッシュで即決できれば IPC を呼ばず、未キャッシュ項目は 200 件ずつ照会して
 * **2 件見つかった瞬間に即打ち切り（short-circuit）** する。
 */
export async function probeHasTwoFonts(
  entries: readonly number[],
  signal: { cancelled: boolean },
): Promise<boolean> {
  const sync = inspectFontSelection(entries);
  if (sync.canCompareSelection) {
    return true;
  }

  const foundFontIds = new Set<number>(sync.cachedFontIds);
  const directUncached: number[] = [];
  const unitEntries: number[] = [];

  for (const entry of entries) {
    if (isUnitEntry(entry)) {
      unitEntries.push(entry);
    } else if (getCached(entry) === undefined) {
      directUncached.push(entry);
    }
  }

  const checkIds = async (ids: readonly number[]): Promise<boolean> => {
    for (let i = 0; i < ids.length; i += PROBE_CHUNK) {
      if (signal.cancelled) return false;
      const chunk = ids.slice(i, i + PROBE_CHUNK);
      const rows = await getItems(chunk);
      if (signal.cancelled) return false;
      for (const row of rows) {
        if (row.kind === 'font') {
          foundFontIds.add(row.id);
          if (foundFontIds.size >= 2) {
            return true;
          }
        }
      }
    }
    return false;
  };

  if (directUncached.length > 0 && (await checkIds(directUncached))) {
    return true;
  }

  for (const entry of unitEntries) {
    if (signal.cancelled) return false;
    const unitId = unitIdOf(entry);
    const cachedUnit = getCachedUnit(unitId);
    if (cachedUnit && !cachedUnit.kinds.includes('font')) {
      continue;
    }
    const members = Array.from((await queryIds({ kind: 'unit', id: unitId })).ids);
    if (signal.cancelled) return false;
    const uncachedMembers: number[] = [];
    for (const id of members) {
      const cached = getCached(id);
      if (cached) {
        if (cached.kind === 'font') {
          foundFontIds.add(id);
          if (foundFontIds.size >= 2) {
            return true;
          }
        }
      } else {
        uncachedMembers.push(id);
      }
    }
    if (uncachedMembers.length > 0 && (await checkIds(uncachedMembers))) {
      return true;
    }
  }

  return foundFontIds.size >= 2;
}
