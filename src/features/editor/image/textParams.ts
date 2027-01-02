/**
 * 文字レイヤー（`text.render` v1）引数の正規化・直列化・比較・フォント照合の純粋関数（M25 段 5）。
 *
 * Rust `crates/kura-engine/src/ops/text/render.rs` および `ops/vector.rs` の
 * `#[serde(rename_all = "camelCase", deny_unknown_fields)]` 契約と 1:1 で一致する。
 */

import { editor } from '../../../i18n/ja/editor';
import type { JsonValue } from '../../../ipc/edit';
import type { LibraryFontDto, SystemFontDto } from '../../../ipc/fonts';

export type TextWritingMode = 'horizontal' | 'vertical';
export type TextLayoutMode = 'point' | 'box';
export type TextAlign = 'start' | 'center' | 'end';
export type VectorStrokeJoin = 'miter' | 'round' | 'bevel';

export interface VectorGradientStop {
  /** 正規化位置（`0.0..=1.0`）。 */
  offset: number;
  /** ストレート RGBA8 色。 */
  color: [number, number, number, number];
}

export type VectorFillParams =
  | { kind: 'none' }
  | { kind: 'solid'; color: [number, number, number, number] }
  | {
      kind: 'linearGradient';
      start: [number, number];
      end: [number, number];
      stops: VectorGradientStop[];
    }
  | {
      kind: 'radialGradient';
      center: [number, number];
      edge: [number, number];
      stops: VectorGradientStop[];
    };

export interface TextStrokeParams {
  color: [number, number, number, number];
  width: number;
  join: VectorStrokeJoin;
}

export interface FontVariationParam {
  tag: string;
  value: number;
}

export interface TextRenderParams {
  text: string;
  faceIndex: number;
  fallbackFaceIndices: number[];
  fontSize: number;
  writingMode: TextWritingMode;
  layout: TextLayoutMode;
  boxExtent: number | null;
  align: TextAlign;
  lineHeight: number;
  letterSpacing: number;
  underline: boolean;
  strikethrough: boolean;
  variations: FontVariationParam[];
  fill: VectorFillParams;
  stroke: TextStrokeParams | null;
}

export const TEXT_FONT_SIZE_MIN = 1;
export const TEXT_FONT_SIZE_MAX = 2000;
export const TEXT_BOX_EXTENT_MIN = 1;
export const TEXT_BOX_EXTENT_MAX = 32_768;
export const DEFAULT_TEXT_BOX_EXTENT = 320;
export const TEXT_LINE_HEIGHT_MIN = 0.5;
export const TEXT_LINE_HEIGHT_MAX = 4.0;
export const TEXT_LETTER_SPACING_MIN = -500;
export const TEXT_LETTER_SPACING_MAX = 500;
export const TEXT_STROKE_WIDTH_MIN = 0;
export const TEXT_STROKE_WIDTH_MAX = 200;
export const TEXT_FACE_INDEX_MAX = 65_535;
export const TEXT_MAX_FALLBACKS = 7;
export const TEXT_MAX_VARIATIONS = 16;

export const TEXT_ALIGNS: readonly TextAlign[] = ['start', 'center', 'end'];
export const TEXT_WRITING_MODES: readonly TextWritingMode[] = ['horizontal', 'vertical'];
export const TEXT_LAYOUT_MODES: readonly TextLayoutMode[] = ['point', 'box'];
export const VECTOR_STROKE_JOINS: readonly VectorStrokeJoin[] = ['round', 'miter', 'bevel'];
export const VECTOR_FILL_KINDS = ['solid', 'linearGradient', 'radialGradient', 'none'] as const;
export type VectorFillKind = (typeof VECTOR_FILL_KINDS)[number];

/** 標準 OpenType 可変フォント軸プリセット（可変フォント `variable === true` 時に操作可能）。 */
export interface CommonVariationAxis {
  tag: string;
  min: number;
  max: number;
  defaultValue: number;
  step: number;
}

export const COMMON_VARIATION_AXES: readonly CommonVariationAxis[] = [
  { tag: 'wght', min: 100, max: 900, defaultValue: 400, step: 10 },
  { tag: 'wdth', min: 50, max: 200, defaultValue: 100, step: 5 },
  { tag: 'opsz', min: 6, max: 144, defaultValue: 14, step: 1 },
  { tag: 'slnt', min: -15, max: 15, defaultValue: 0, step: 1 },
];

export const DEFAULT_TEXT_PARAMS: TextRenderParams = {
  text: '',
  faceIndex: 0,
  fallbackFaceIndices: [],
  fontSize: 48,
  writingMode: 'horizontal',
  layout: 'point',
  boxExtent: null,
  align: 'start',
  lineHeight: 1.3,
  letterSpacing: 0,
  underline: false,
  strikethrough: false,
  variations: [],
  fill: { kind: 'solid', color: [255, 255, 255, 255] },
  stroke: null,
};

function clampNum(v: number, lo: number, hi: number, fallback: number): number {
  if (!Number.isFinite(v)) return fallback;
  return Math.min(hi, Math.max(lo, v));
}

function clampInt(v: number, lo: number, hi: number, fallback: number): number {
  if (!Number.isFinite(v)) return fallback;
  return Math.min(hi, Math.max(lo, Math.round(v)));
}

function normalizeRgba(
  raw: unknown,
  fallback: readonly [number, number, number, number],
): [number, number, number, number] {
  if (!Array.isArray(raw) || raw.length !== 4) {
    return [fallback[0], fallback[1], fallback[2], fallback[3]];
  }
  return [
    clampInt(Number(raw[0]), 0, 255, fallback[0]),
    clampInt(Number(raw[1]), 0, 255, fallback[1]),
    clampInt(Number(raw[2]), 0, 255, fallback[2]),
    clampInt(Number(raw[3]), 0, 255, fallback[3]),
  ];
}

function normalizePoint2(raw: unknown, fallback: [number, number]): [number, number] {
  if (!Array.isArray(raw) || raw.length !== 2) return [fallback[0], fallback[1]];
  return [
    clampNum(Number(raw[0]), -100, 100, fallback[0]),
    clampNum(Number(raw[1]), -100, 100, fallback[1]),
  ];
}

export function defaultVectorGradientStops(
  baseColor: readonly [number, number, number, number] = [255, 255, 255, 255],
): VectorGradientStop[] {
  return [
    { offset: 0, color: [baseColor[0], baseColor[1], baseColor[2], baseColor[3]] },
    { offset: 1, color: [255, 122, 69, 255] },
  ];
}

function normalizeStops(raw: unknown): VectorGradientStop[] {
  if (!Array.isArray(raw)) return defaultVectorGradientStops();
  const out: VectorGradientStop[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const rec = item as { offset?: unknown; color?: unknown };
    const offset = clampNum(Number(rec.offset), 0, 1, NaN);
    if (!Number.isFinite(offset)) continue;
    const color = normalizeRgba(rec.color, [255, 255, 255, 255]);
    out.push({ offset, color });
    if (out.length >= 32) break;
  }
  if (out.length < 2) return defaultVectorGradientStops();
  return out.sort((a, b) => a.offset - b.offset);
}

export function normalizeVectorFill(raw: unknown): VectorFillParams {
  if (!raw || typeof raw !== 'object') {
    return { kind: 'solid', color: [255, 255, 255, 255] };
  }
  const rec = raw as Record<string, unknown>;
  if (rec.kind === 'none') return { kind: 'none' };
  if (rec.kind === 'solid') {
    return { kind: 'solid', color: normalizeRgba(rec.color, [255, 255, 255, 255]) };
  }
  if (rec.kind === 'linearGradient') {
    return {
      kind: 'linearGradient',
      start: normalizePoint2(rec.start, [0, 0]),
      end: normalizePoint2(rec.end, [1, 1]),
      stops: normalizeStops(rec.stops),
    };
  }
  if (rec.kind === 'radialGradient') {
    return {
      kind: 'radialGradient',
      center: normalizePoint2(rec.center, [0.5, 0.5]),
      edge: normalizePoint2(rec.edge, [1, 0.5]),
      stops: normalizeStops(rec.stops),
    };
  }
  return { kind: 'solid', color: [255, 255, 255, 255] };
}

export function isValidVariationTag(tag: string): boolean {
  return /^[\x20-\x7e]{4}$/.test(tag);
}

export function normalizeVariations(raw: unknown): FontVariationParam[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  const out: FontVariationParam[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object') continue;
    const rec = item as { tag?: unknown; value?: unknown };
    if (typeof rec.tag !== 'string' || !isValidVariationTag(rec.tag) || seen.has(rec.tag)) continue;
    const value = Number(rec.value);
    if (!Number.isFinite(value)) continue;
    seen.add(rec.tag);
    out.push({ tag: rec.tag, value });
    if (out.length >= TEXT_MAX_VARIATIONS) break;
  }
  return out;
}

export function normalizeTextStroke(raw: unknown): TextStrokeParams | null {
  if (!raw || typeof raw !== 'object') return null;
  const rec = raw as { color?: unknown; width?: unknown; join?: unknown };
  const width = clampNum(Number(rec.width), TEXT_STROKE_WIDTH_MIN, TEXT_STROKE_WIDTH_MAX, 0);
  if (width <= 0) return null;
  const join: VectorStrokeJoin =
    rec.join === 'miter' || rec.join === 'bevel' || rec.join === 'round' ? rec.join : 'round';
  return {
    color: normalizeRgba(rec.color, [0, 0, 0, 255]),
    width,
    join,
  };
}

/** `doc.nodes[textNode].params` から正規化済みの `TextRenderParams` を読む。 */
export function parseTextRenderParams(raw: unknown): TextRenderParams {
  if (!raw || typeof raw !== 'object') return cloneTextRenderParams(DEFAULT_TEXT_PARAMS);
  const r = raw as Record<string, unknown>;
  const writingMode: TextWritingMode = r.writingMode === 'vertical' ? 'vertical' : 'horizontal';
  const layout: TextLayoutMode = r.layout === 'box' ? 'box' : 'point';
  const align: TextAlign =
    r.align === 'center' || r.align === 'end' || r.align === 'start' ? r.align : 'start';
  const boxExtent =
    layout === 'box'
      ? clampNum(
          Number(r.boxExtent),
          TEXT_BOX_EXTENT_MIN,
          TEXT_BOX_EXTENT_MAX,
          DEFAULT_TEXT_BOX_EXTENT,
        )
      : null;
  const fallbackFaceIndices = Array.isArray(r.fallbackFaceIndices)
    ? r.fallbackFaceIndices
        .slice(0, TEXT_MAX_FALLBACKS)
        .map((n) => clampInt(Number(n), 0, TEXT_FACE_INDEX_MAX, 0))
    : [];
  return {
    text: typeof r.text === 'string' ? r.text : '',
    faceIndex: clampInt(Number(r.faceIndex ?? 0), 0, TEXT_FACE_INDEX_MAX, 0),
    fallbackFaceIndices,
    fontSize: clampNum(
      Number(r.fontSize ?? DEFAULT_TEXT_PARAMS.fontSize),
      TEXT_FONT_SIZE_MIN,
      TEXT_FONT_SIZE_MAX,
      DEFAULT_TEXT_PARAMS.fontSize,
    ),
    writingMode,
    layout,
    boxExtent,
    align,
    lineHeight: clampNum(
      Number(r.lineHeight ?? DEFAULT_TEXT_PARAMS.lineHeight),
      TEXT_LINE_HEIGHT_MIN,
      TEXT_LINE_HEIGHT_MAX,
      DEFAULT_TEXT_PARAMS.lineHeight,
    ),
    letterSpacing: clampNum(
      Number(r.letterSpacing ?? 0),
      TEXT_LETTER_SPACING_MIN,
      TEXT_LETTER_SPACING_MAX,
      0,
    ),
    underline: Boolean(r.underline),
    strikethrough: Boolean(r.strikethrough),
    variations: normalizeVariations(r.variations),
    fill: normalizeVectorFill(r.fill),
    stroke: normalizeTextStroke(r.stroke),
  };
}

export function cloneVectorFill(fill: VectorFillParams): VectorFillParams {
  if (fill.kind === 'none') return { kind: 'none' };
  if (fill.kind === 'solid') return { kind: 'solid', color: [...fill.color] };
  if (fill.kind === 'linearGradient') {
    return {
      kind: 'linearGradient',
      start: [...fill.start],
      end: [...fill.end],
      stops: fill.stops.map((s) => ({ offset: s.offset, color: [...s.color] })),
    };
  }
  return {
    kind: 'radialGradient',
    center: [...fill.center],
    edge: [...fill.edge],
    stops: fill.stops.map((s) => ({ offset: s.offset, color: [...s.color] })),
  };
}

export function serializeVectorFill(fill: VectorFillParams): JsonValue {
  const norm = normalizeVectorFill(fill);
  if (norm.kind === 'none') return { kind: 'none' };
  if (norm.kind === 'solid') return { kind: 'solid', color: [...norm.color] };
  if (norm.kind === 'linearGradient') {
    return {
      kind: 'linearGradient',
      start: [...norm.start],
      end: [...norm.end],
      stops: norm.stops.map((s) => ({ offset: s.offset, color: [...s.color] })),
    };
  }
  return {
    kind: 'radialGradient',
    center: [...norm.center],
    edge: [...norm.edge],
    stops: norm.stops.map((s) => ({ offset: s.offset, color: [...s.color] })),
  };
}

export function cloneTextRenderParams(p: TextRenderParams): TextRenderParams {
  return {
    ...p,
    fallbackFaceIndices: [...p.fallbackFaceIndices],
    variations: p.variations.map((v) => ({ tag: v.tag, value: v.value })),
    fill: cloneVectorFill(p.fill),
    stroke: p.stroke ? { ...p.stroke, color: [...p.stroke.color] } : null,
  };
}

/** Rust `TextRenderParams`（`deny_unknown_fields`）へ厳密一致する JSON 値へ直列化する。 */
export function serializeTextRenderParams(p: TextRenderParams): Record<string, JsonValue> {
  const norm = parseTextRenderParams(p);
  const fillJson = serializeVectorFill(norm.fill);
  const out: Record<string, JsonValue> = {
    text: norm.text,
    faceIndex: norm.faceIndex,
    fallbackFaceIndices: norm.fallbackFaceIndices,
    fontSize: norm.fontSize,
    writingMode: norm.writingMode,
    layout: norm.layout,
    align: norm.align,
    lineHeight: norm.lineHeight,
    letterSpacing: norm.letterSpacing,
    underline: norm.underline,
    strikethrough: norm.strikethrough,
    variations: norm.variations.map((v) => ({ tag: v.tag, value: v.value })),
    fill: fillJson,
  };
  if (norm.layout === 'box' && norm.boxExtent !== null) {
    out.boxExtent = norm.boxExtent;
  }
  if (norm.stroke) {
    out.stroke = {
      color: [...norm.stroke.color],
      width: norm.stroke.width,
      join: norm.stroke.join,
    };
  }
  return out;
}

/** 2 つの `TextRenderParams` が正規化後に完全一致するか（未変更確定時の 0 操作の判定）。 */
export function sameTextRenderParams(a: TextRenderParams, b: TextRenderParams): boolean {
  return (
    JSON.stringify(serializeTextRenderParams(a)) === JSON.stringify(serializeTextRenderParams(b))
  );
}

/** 塗りの代表単色（カラーピッカー初期値・インライン入力色プレビュー用）。 */
export function primaryFillColor(fill: VectorFillParams): [number, number, number, number] {
  if (fill.kind === 'solid') return [...fill.color];
  if (fill.kind === 'linearGradient' || fill.kind === 'radialGradient') {
    const first = fill.stops[0];
    if (first) return [...first.color];
  }
  return [255, 255, 255, 255];
}

/** ライブラリ内フォントの表示名。 */
export function libraryFontDisplayName(font: LibraryFontDto): string {
  const family = font.family?.trim();
  if (family) return family;
  const full = font.fullName?.trim();
  if (full) return full;
  return font.title;
}

/** ライブラリ内フォントのウェイト／スタイル補助表記。 */
export function libraryFontSubtitle(font: LibraryFontDto): string {
  const ext = font.ext.toUpperCase();
  if (font.faces > 1) return `${ext} · ${editor.text.fontFacesCount(font.faces)}`;
  if (font.style?.trim()) return `${ext} · ${font.style.trim()}`;
  return ext;
}

/** OS システムフォントがすでにライブラリへ取り込み済みか判定する（パス履歴または PostScript 名／ファミリー＋スタイル一致）。 */
export function findMatchingLibraryFont(
  sys: SystemFontDto,
  libraryFonts: readonly LibraryFontDto[],
  importedPathToItemId?: ReadonlyMap<string, number>,
): LibraryFontDto | null {
  const byPathId = importedPathToItemId?.get(sys.path);
  if (byPathId !== undefined) {
    const found = libraryFonts.find((f) => f.itemId === byPathId);
    if (found) return found;
  }
  const ps = sys.postscriptName.trim().toLowerCase();
  if (ps) {
    const byPs = libraryFonts.find((f) => f.postscriptName?.trim().toLowerCase() === ps);
    if (byPs) return byPs;
  }
  const fam = sys.family.trim().toLowerCase();
  const sty = sys.style.trim().toLowerCase();
  if (fam) {
    const byName = libraryFonts.find(
      (f) =>
        f.family?.trim().toLowerCase() === fam &&
        (f.style?.trim().toLowerCase() === sty || (f.faces > 1 && sys.format === 'ttc')),
    );
    if (byName) return byName;
  }
  return null;
}

/** 文字レイヤーの先頭行プレビュー名（カスタム名未設定時のレイヤー行ラベル用）。 */
export function textLayerExcerpt(rawParams: unknown): string | null {
  if (!rawParams || typeof rawParams !== 'object') return null;
  const text = (rawParams as { text?: unknown }).text;
  if (typeof text !== 'string') return null;
  const firstLine = text
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.length > 0);
  if (!firstLine) return null;
  return firstLine.length > 24 ? `${firstLine.slice(0, 24)}…` : firstLine;
}
