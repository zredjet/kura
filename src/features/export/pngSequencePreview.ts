/**
 * 連番 PNG 書き出しのファイル名サニタイズ・プレビュー計算（純粋関数）。
 * Rust 側（`crates/kura-core/src/export/png_sequence.rs`）と同一規則でファイル名を見積もる。
 */

import type { AnimTagDto } from '../../ipc/asset';
import type { SequenceScopeDto, TagFrameOrderDto } from '../../ipc/export';
import { cellsOnAxis, type Grid } from '../../lib/asset/timeline';

/** Rust 側 `MAX_SEQUENCE_FRAMES` と同一の上限。 */
export const MAX_SEQUENCE_FRAMES = 2_000;

/** 1 セグメント（接頭辞・タグ名）の最大 UTF-8 バイト長。 */
export const MAX_SEGMENT_BYTES = 100;

const FORBIDDEN_PUNCT = new Set(['/', '\\', ':', '*', '?', '"', '<', '>', '|']);
const encoder = new TextEncoder();

function replaceForbiddenChars(text: string): string {
  let out = '';
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    if (FORBIDDEN_PUNCT.has(ch) || code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      out += '_';
    } else {
      out += ch;
    }
  }
  return out;
}

function truncateUtf8Bytes(text: string, maxBytes: number): string {
  if (encoder.encode(text).length <= maxBytes) {
    return text;
  }
  let out = '';
  let used = 0;
  for (const ch of text) {
    const len = encoder.encode(ch).length;
    if (used + len > maxBytes) break;
    out += ch;
    used += len;
  }
  return out;
}

function trimEdgeDotsAndSpaces(text: string): string {
  return text.replace(/^[\s.]+|[\s.]+$/g, '');
}

/**
 * 単一セグメント（接頭辞・タグ名・サブフォルダ名）をサニタイズする。
 * Rust `sanitize_segment` と同一の正規化・置換・トリム・バイト上限を適用する。
 */
export function sanitizeSegment(
  raw: string,
  fallback: string,
  maxBytes = MAX_SEGMENT_BYTES,
): string {
  const normalized = raw.normalize('NFC');
  const mapped = replaceForbiddenChars(normalized);
  const trimmedOuter = trimEdgeDotsAndSpaces(mapped);
  const collapsed = trimmedOuter.replace(/\.{2,}/g, '_');
  const trimmed = trimEdgeDotsAndSpaces(collapsed);
  const capped = truncateUtf8Bytes(trimmed, maxBytes).replace(/[\s.]+$/g, '');
  if (capped === '' || capped === '.' || capped === '..' || /^[_.]+$/.test(capped)) {
    return fallback;
  }
  return capped;
}

/** 複数タグ名をサニタイズし、大文字小文字無視で重複を `_2`, `_3`, … で一意化する。 */
export function deduplicateTagSegments(
  names: readonly string[],
  maxBytes = MAX_SEGMENT_BYTES,
): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of names) {
    const base = sanitizeSegment(raw, 'tag', maxBytes);
    const key = base.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(base);
      continue;
    }
    let n = 2;
    for (;;) {
      const suffix = `_${n}`;
      const room = Math.max(0, maxBytes - suffix.length);
      const head = truncateUtf8Bytes(base, room).replace(/[\s.]+$/g, '') || 'tag';
      const candidate = `${head}${suffix}`;
      const candKey = candidate.toLowerCase();
      if (!seen.has(candKey)) {
        seen.add(candKey);
        out.push(candidate);
        break;
      }
      n += 1;
    }
  }
  return out;
}

/**
 * アイテムのタイトルや元ファイル名から既定の接頭辞を作る。
 * インポート時に拡張子は既に剥がされているため、末尾が `.${ext}`（大小不問）のときだけ除去し、
 * `hero.walk` のようなドット入りタイトルはそのまま保持する。
 */
export function defaultPrefixOf(title: string, ext?: string | null): string {
  const trimmed = title.trim();
  const cleanExt = ext ? ext.replace(/^\.+/, '').trim() : '';
  let stem = trimmed;
  if (cleanExt !== '') {
    const suffix = `.${cleanExt.toLowerCase()}`;
    if (trimmed.length > suffix.length && trimmed.toLowerCase().endsWith(suffix)) {
      stem = trimmed.slice(0, trimmed.length - suffix.length);
    }
  }
  return sanitizeSegment(stem, 'frame');
}

const VALID_TAG_DIRECTIONS = new Set(['forward', 'reverse', 'pingPong', 'pingPongReverse']);

export interface CodecAnimFallback {
  frameCount: number | null;
  durations: number[];
  tags: AnimTagDto[];
}

/**
 * `getAnim` がプレビュー帯上限（TooLarge）等で失敗した際のフォールバックとして、
 * `detail.codecInfo` JSON にタグやフレーム数が含まれていれば安全に読み取る。
 */
export function parseCodecAnimInfo(codecInfo: string | null | undefined): CodecAnimFallback | null {
  if (!codecInfo) return null;
  try {
    const parsed: unknown = JSON.parse(codecInfo);
    if (!parsed || typeof parsed !== 'object') return null;
    const obj = parsed as Record<string, unknown>;
    const src =
      obj.anim && typeof obj.anim === 'object' ? (obj.anim as Record<string, unknown>) : obj;

    const rawFrameCount = src.frameCount ?? src.frame_count;
    const frameCount =
      typeof rawFrameCount === 'number' && Number.isFinite(rawFrameCount) && rawFrameCount > 0
        ? Math.trunc(rawFrameCount)
        : null;

    const durations = Array.isArray(src.durations)
      ? src.durations.filter((d): d is number => typeof d === 'number' && Number.isFinite(d))
      : [];

    const tags: AnimTagDto[] = [];
    if (Array.isArray(src.tags)) {
      for (const entry of src.tags) {
        if (!entry || typeof entry !== 'object') continue;
        const t = entry as Record<string, unknown>;
        if (
          typeof t.name === 'string' &&
          typeof t.from === 'number' &&
          Number.isFinite(t.from) &&
          typeof t.to === 'number' &&
          Number.isFinite(t.to) &&
          typeof t.direction === 'string' &&
          VALID_TAG_DIRECTIONS.has(t.direction)
        ) {
          tags.push({
            name: t.name,
            from: Math.max(0, Math.trunc(t.from)),
            to: Math.max(0, Math.trunc(t.to)),
            direction: t.direction as AnimTagDto['direction'],
            repeat:
              typeof t.repeat === 'number' && Number.isFinite(t.repeat)
                ? Math.max(0, Math.trunc(t.repeat))
                : 0,
          });
        }
      }
    }

    if (frameCount === null && tags.length === 0 && durations.length === 0) {
      return null;
    }
    return { frameCount, durations, tags };
  } catch {
    return null;
  }
}

/** タグの書き出しフレーム数（方向展開あり／元フレーム順）。 */
export function tagExportFrameCount(
  frameCount: number,
  tag: AnimTagDto,
  order: TagFrameOrderDto,
): number {
  if (frameCount <= 0) return 0;
  const last = frameCount - 1;
  const lo = Math.max(0, Math.min(tag.from, tag.to, last));
  const hi = Math.max(0, Math.min(last, Math.max(tag.from, tag.to)));
  const span = hi - lo + 1;
  if (order === 'sourceOrder') return span;
  if (tag.direction === 'pingPong' || tag.direction === 'pingPongReverse') {
    return span <= 2 ? span : span * 2 - 2;
  }
  return span;
}

/** 格子の予定セル数（上限未クランプの生値）。 */
export function gridTotalCells(
  width: number | null,
  height: number | null,
  grid: (Grid & { count: number | null }) | null,
): number {
  if (!grid || !width || !height || width <= 0 || height <= 0) return 0;
  const cols = cellsOnAxis(width, grid.offsetX, grid.cellW, grid.gapX);
  const rows = cellsOnAxis(height, grid.offsetY, grid.cellH, grid.gapY);
  const total = cols * rows;
  return grid.count !== null ? Math.min(total, grid.count) : total;
}

function padIndex(n: number, digits: number): string {
  const d = Math.max(1, Math.min(6, Math.trunc(digits)));
  return String(n).padStart(d, '0');
}

export interface PngSequencePreviewInput {
  mode: 'animated' | 'grid';
  prefix: string;
  digits: number;
  createSubfolder: boolean;
  writeJsonSidecar: boolean;
  frameCount: number;
  tags: readonly AnimTagDto[];
  scope: SequenceScopeDto;
  tagOrder: TagFrameOrderDto;
}

export interface PngSequencePreview {
  prefix: string;
  subfolder: string | null;
  frameCount: number;
  firstFile: string | null;
  lastFile: string | null;
  sidecarFile: string | null;
  exceedsCap: boolean;
}

/** 現在のダイアログ設定から出力ファイルのプレビューを計算する。 */
export function previewPngSequence(input: PngSequencePreviewInput): PngSequencePreview {
  const prefix = sanitizeSegment(input.prefix, 'frame');
  const subfolder = input.createSubfolder ? prefix : null;
  const sidecarFile = input.writeJsonSidecar ? `${prefix}.json` : null;

  if (input.mode === 'grid' || input.scope.type === 'allFrames') {
    const count = Math.max(0, Math.trunc(input.frameCount));
    if (count === 0) {
      return {
        prefix,
        subfolder,
        frameCount: 0,
        firstFile: null,
        lastFile: null,
        sidecarFile,
        exceedsCap: false,
      };
    }
    return {
      prefix,
      subfolder,
      frameCount: count,
      firstFile: `${prefix}_${padIndex(1, input.digits)}.png`,
      lastFile: `${prefix}_${padIndex(count, input.digits)}.png`,
      sidecarFile,
      exceedsCap: count > MAX_SEQUENCE_FRAMES,
    };
  }

  if (input.scope.type === 'tag') {
    const tagName = input.scope.name;
    const tag = input.tags.find((x) => x.name === tagName);
    if (!tag) {
      return {
        prefix,
        subfolder,
        frameCount: 0,
        firstFile: null,
        lastFile: null,
        sidecarFile,
        exceedsCap: false,
      };
    }
    const count = tagExportFrameCount(input.frameCount, tag, input.tagOrder);
    const seg = sanitizeSegment(tag.name, 'tag');
    return {
      prefix,
      subfolder,
      frameCount: count,
      firstFile: count > 0 ? `${prefix}_${seg}_${padIndex(1, input.digits)}.png` : null,
      lastFile: count > 0 ? `${prefix}_${seg}_${padIndex(count, input.digits)}.png` : null,
      sidecarFile,
      exceedsCap: count > MAX_SEQUENCE_FRAMES,
    };
  }

  // allTags
  if (input.tags.length === 0) {
    return {
      prefix,
      subfolder,
      frameCount: 0,
      firstFile: null,
      lastFile: null,
      sidecarFile,
      exceedsCap: false,
    };
  }
  const segs = deduplicateTagSegments(input.tags.map((x) => x.name));
  let total = 0;
  let firstFile: string | null = null;
  let lastFile: string | null = null;
  for (let i = 0; i < input.tags.length; i += 1) {
    const tag = input.tags[i];
    const seg = segs[i];
    if (!tag || !seg) continue;
    const n = tagExportFrameCount(input.frameCount, tag, input.tagOrder);
    if (n <= 0) continue;
    total += n;
    if (firstFile === null) {
      firstFile = `${prefix}_${seg}_${padIndex(1, input.digits)}.png`;
    }
    lastFile = `${prefix}_${seg}_${padIndex(n, input.digits)}.png`;
  }
  return {
    prefix,
    subfolder,
    frameCount: total,
    firstFile,
    lastFile,
    sidecarFile,
    exceedsCap: total > MAX_SEQUENCE_FRAMES,
  };
}
