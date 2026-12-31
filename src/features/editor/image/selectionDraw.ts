/**
 * 選択範囲のオーバーレイ描画とマスクタイル管理（M21 段 5。docs/editing.md §21.5・§21.6、docs/design.md §4）。
 *
 * - メインのタイル `<canvas>` とは独立した専用オーバーレイ `<canvas>`（`pointer-events: none`）へ描く。
 *   動く点線アニメーションでメインタイルの再描画を起こさない。
 * - CSS カスタムプロパティ（`--selection-stroke-light`・`--selection-stroke-dark`・`--mask-overlay`・
 *   `--mask-overlay-scrim`）は隠し probe 要素の `getComputedStyle` で解決し、直書き色を持たない。
 * - `kura://` の生 `Gray8` 非空タイルを表示範囲＋周囲 1 タイル環にカリングし、最大同時 `MAX_MASK_TILE_LOADS = 6`
 *   で取得する。輪郭線分はタイル単位にキャッシュし、到着タイルと上下左右 4 隣接だけを増分再計算する。
 */

import type { EditMaskViewDto, EditSelectionDto } from '../../../ipc/edit';
import { editMaskTileUrl, editSelectionTileUrl } from '../../../ipc/media';
import { draftShapeRect, type MaskOverlayTone, type SelectionDraft } from './imageStore';
import {
  type Rect,
  scaleRect,
  type Size,
  smoothingFor,
  type TileRange,
  tileRange,
  toScreen,
  type Transform,
  visibleImageRect,
} from './viewMath';

/** 多角形選択で始点をクリックして閉じる判定半径（CSS px）。 */
export const POLYGON_CLOSE_RADIUS_PX = 8;

/** 選択マスクタイルの同時取得上限（メインタイル `MAX_LOADS = 6` と揃える）。 */
export const MAX_MASK_TILE_LOADS = 6;

/** `(tx, ty)` を 32bit SMI 整数キーへ変換するストライド（最大画像幅 16384px / 256 = 64 に対し十分な余裕）。 */
const TILE_KEY_STRIDE = 65536;

function tileKeyOf(tx: number, ty: number): number {
  return ty * TILE_KEY_STRIDE + tx;
}

/** 解決済みのオーバーレイ描画色（すべて CSS トークンから取得。未解決時は空文字／null）。 */
export interface SelectionOverlayColors {
  light: string;
  dark: string;
  overlay: string;
  scrim: string;
  overlayRgba: [number, number, number, number] | null;
  scrimRgba: [number, number, number, number] | null;
}

/** オーバーレイ描画・タイルカリング用の表示領域情報（CSS px 単位）。 */
export interface SelectionViewport {
  transform: Transform;
  stageCss: Size;
  imageSize: Size;
}

/** `EditSelectionDto` と `EditMaskViewDto` に共通するマスクタイル格子形状。 */
export type MaskTileGrid = Pick<
  EditSelectionDto,
  'width' | 'height' | 'level' | 'tile' | 'tiles' | 'empty'
>;

/** ラン結合済み輪郭線分 `[x0, y0, x1, y1]`（レベルの画素座標）。 */
export type ContourSegment = readonly [number, number, number, number];

/** CSS の `rgb(...)` / `rgba(...)` / `#rrggbb` を `[r, g, b, a(0..1)]` に分解する（未解決・不正値は null）。 */
export function parseCssRgba(css: string): [number, number, number, number] | null {
  const s = css.trim();
  if (!s) return null;
  const m = s.match(
    /^rgba?\(\s*([0-9.]+)\s*[,\s]\s*([0-9.]+)\s*[,\s]\s*([0-9.]+)(?:\s*[,/]\s*([0-9.]+%?))?\s*\)$/i,
  );
  if (m) {
    const r = Math.min(255, Math.max(0, Math.round(Number(m[1]))));
    const g = Math.min(255, Math.max(0, Math.round(Number(m[2]))));
    const b = Math.min(255, Math.max(0, Math.round(Number(m[3]))));
    let a = 1;
    if (m[4] !== undefined) {
      a = m[4].endsWith('%') ? Number(m[4].slice(0, -1)) / 100 : Number(m[4]);
    }
    return [r, g, b, Number.isFinite(a) ? Math.min(1, Math.max(0, a)) : 1];
  }
  const hex = s.match(/^#([0-9a-f]{6})$/i);
  if (hex?.[1]) {
    const n = parseInt(hex[1], 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255, 1];
  }
  return null;
}

/**
 * 選択範囲用の 4 トークンを隠し probe 要素の `getComputedStyle` で解決する
 * （WebKit で `var(...)` / `color-mix(...)` が未解決のまま Canvas 2D へ渡るのを防ぐ）。
 */
export function resolveSelectionColors(el: Element): SelectionOverlayColors {
  const doc = el.ownerDocument;
  const host = el.parentElement ?? doc?.body ?? null;
  let probe: HTMLSpanElement | null = null;
  if (doc && host) {
    probe = doc.createElement('span');
    probe.style.display = 'none';
    host.appendChild(probe);
  }
  const read = (name: string): string => {
    if (probe) {
      probe.style.color = '';
      probe.style.color = `var(${name})`;
      if (probe.style.color) {
        const resolved = getComputedStyle(probe).color.trim();
        if (resolved && !resolved.includes('var(') && !resolved.includes('color-mix(')) {
          return resolved;
        }
      }
    }
    const raw = getComputedStyle(el).getPropertyValue(name).trim();
    if (raw && !raw.includes('var(') && !raw.includes('color-mix(')) return raw;
    return '';
  };
  try {
    const light = read('--selection-stroke-light');
    const dark = read('--selection-stroke-dark');
    const overlay = read('--mask-overlay');
    const scrim = read('--mask-overlay-scrim');
    return {
      light,
      dark,
      overlay,
      scrim,
      overlayRgba: parseCssRgba(overlay),
      scrimRgba: parseCssRgba(scrim),
    };
  } finally {
    probe?.remove();
  }
}

/** タイルの大きさ（レベルの画素。右端・下端は小さい）。 */
export function maskTileSize(
  width: number,
  height: number,
  tx: number,
  ty: number,
  tile: number,
): Size {
  return {
    w: Math.max(0, Math.min(tile, width - tx * tile)),
    h: Math.max(0, Math.min(tile, height - ty * tile)),
  };
}

/**
 * ビューポートに見える選択マスクタイルの範囲を返す（`padTiles` だけ周囲に広げて先読み環にする）。
 */
export function visibleMaskTileRange(
  selection: Pick<EditSelectionDto, 'width' | 'height' | 'level' | 'tile'>,
  viewport: SelectionViewport,
  padTiles = 0,
): TileRange | null {
  if (
    selection.width <= 0 ||
    selection.height <= 0 ||
    selection.tile <= 0 ||
    viewport.stageCss.w <= 0 ||
    viewport.stageCss.h <= 0 ||
    viewport.imageSize.w <= 0 ||
    viewport.imageSize.h <= 0
  ) {
    return null;
  }
  const vis = visibleImageRect(viewport.transform, viewport.stageCss, viewport.imageSize);
  if (!vis) return null;
  const base = tileRange(
    vis,
    selection.level,
    { x: 0, y: 0, w: selection.width, h: selection.height },
    selection.tile,
  );
  if (!base) return null;
  if (padTiles <= 0) return base;
  const cols = Math.ceil(selection.width / selection.tile);
  const rows = Math.ceil(selection.height / selection.tile);
  return {
    tx0: Math.max(0, base.tx0 - padTiles),
    ty0: Math.max(0, base.ty0 - padTiles),
    tx1: Math.min(cols, base.tx1 + padTiles),
    ty1: Math.min(rows, base.ty1 + padTiles),
  };
}

/**
 * 単一タイル `(tx, ty)` の `v >= 128` 4 近傍境界線分を抽出し、連続する水平・垂直辺を結合する。
 * 同一タイル内は `Uint8Array` の直接添字参照のみで走査し、タイル境界だけ事前取得した 4 隣接バッファを見る。
 */
export function extractTileContours(
  width: number,
  height: number,
  tileSize: number,
  tx: number,
  ty: number,
  buf: Uint8Array,
  topBuf: Uint8Array | undefined,
  botBuf: Uint8Array | undefined,
  leftBuf: Uint8Array | undefined,
  rightBuf: Uint8Array | undefined,
): ContourSegment[] {
  const x0 = tx * tileSize;
  const y0 = ty * tileSize;
  const tw = Math.min(tileSize, width - x0);
  const th = Math.min(tileSize, height - y0);
  if (tw <= 0 || th <= 0) return [];

  const rightTw = x0 + tw < width ? Math.min(tileSize, width - (x0 + tw)) : 0;
  const topLastRow = (tileSize - 1) * tw;
  const out: ContourSegment[] = [];

  // 水平辺（上端・下端）：行ごとに連続区間を結合
  for (let j = 0; j < th; j++) {
    const ly = y0 + j;
    const rowOff = j * tw;
    const prevRowOff = (j - 1) * tw;
    const nextRowOff = (j + 1) * tw;
    const hasTopInTile = j > 0;
    const hasBotInTile = j + 1 < th;
    let topStart = -1;
    let botStart = -1;

    for (let i = 0; i < tw; i++) {
      const on = (buf[rowOff + i] ?? 0) >= 128;
      let topEdge = false;
      let botEdge = false;
      if (on) {
        const topInside = hasTopInTile
          ? (buf[prevRowOff + i] ?? 0) >= 128
          : topBuf !== undefined && (topBuf[topLastRow + i] ?? 0) >= 128;
        const botInside = hasBotInTile
          ? (buf[nextRowOff + i] ?? 0) >= 128
          : botBuf !== undefined && (botBuf[i] ?? 0) >= 128;
        topEdge = !topInside;
        botEdge = !botInside;
      }
      const lx = x0 + i;
      if (topEdge) {
        if (topStart < 0) topStart = lx;
      } else if (topStart >= 0) {
        out.push([topStart, ly, lx, ly]);
        topStart = -1;
      }
      if (botEdge) {
        if (botStart < 0) botStart = lx;
      } else if (botStart >= 0) {
        out.push([botStart, ly + 1, lx, ly + 1]);
        botStart = -1;
      }
    }
    if (topStart >= 0) out.push([topStart, ly, x0 + tw, ly]);
    if (botStart >= 0) out.push([botStart, ly + 1, x0 + tw, ly + 1]);
  }

  // 垂直辺（左端・右端）：列ごとに連続区間を結合
  for (let i = 0; i < tw; i++) {
    const lx = x0 + i;
    const hasLeftInTile = i > 0;
    const hasRightInTile = i + 1 < tw;
    let leftStart = -1;
    let rightStart = -1;

    for (let j = 0; j < th; j++) {
      const rowOff = j * tw;
      const on = (buf[rowOff + i] ?? 0) >= 128;
      let leftEdge = false;
      let rightEdge = false;
      if (on) {
        const leftInside = hasLeftInTile
          ? (buf[rowOff + i - 1] ?? 0) >= 128
          : leftBuf !== undefined && (leftBuf[j * tileSize + (tileSize - 1)] ?? 0) >= 128;
        const rightInside = hasRightInTile
          ? (buf[rowOff + i + 1] ?? 0) >= 128
          : rightBuf !== undefined && (rightBuf[j * rightTw] ?? 0) >= 128;
        leftEdge = !leftInside;
        rightEdge = !rightInside;
      }
      const ly = y0 + j;
      if (leftEdge) {
        if (leftStart < 0) leftStart = ly;
      } else if (leftStart >= 0) {
        out.push([lx, leftStart, lx, ly]);
        leftStart = -1;
      }
      if (rightEdge) {
        if (rightStart < 0) rightStart = ly;
      } else if (rightStart >= 0) {
        out.push([lx + 1, rightStart, lx + 1, ly]);
        rightStart = -1;
      }
    }
    if (leftStart >= 0) out.push([lx, leftStart, lx, y0 + th]);
    if (rightStart >= 0) out.push([lx + 1, rightStart, lx + 1, y0 + th]);
  }

  return out;
}

/**
 * 読み込んだ `Gray8` マスクタイル群から、`v >= 128` の 4 近傍境界線分を抽出し、
 * 同一行・同一列の連続辺を結合して返す（空タイル `Tile::Zero` や画像外境界も正確に検出する）。
 */
export function extractMaskContours(
  width: number,
  height: number,
  tileSize: number,
  tileCoords: readonly (readonly [number, number])[],
  tiles: ReadonlyMap<string, Uint8Array>,
): ContourSegment[] {
  if (width <= 0 || height <= 0 || tileSize <= 0 || tileCoords.length === 0) return [];
  const out: ContourSegment[] = [];
  for (const [tx, ty] of tileCoords) {
    const buf = tiles.get(`${tx},${ty}`);
    if (!buf) continue;
    const topBuf = ty > 0 ? tiles.get(`${tx},${ty - 1}`) : undefined;
    const botBuf = tiles.get(`${tx},${ty + 1}`);
    const leftBuf = tx > 0 ? tiles.get(`${tx - 1},${ty}`) : undefined;
    const rightBuf = tiles.get(`${tx + 1},${ty}`);
    const segs = extractTileContours(
      width,
      height,
      tileSize,
      tx,
      ty,
      buf,
      topBuf,
      botBuf,
      leftBuf,
      rightBuf,
    );
    for (const seg of segs) out.push(seg);
  }
  return out;
}

/** 生 `Gray8` タイルから保護領域側（`255 - v`）のオーバーレイ表示キャンバスを作る。 */
function buildOverlayTileCanvas(
  buf: Uint8Array,
  tw: number,
  th: number,
  rgba: readonly [number, number, number, number],
): HTMLCanvasElement | null {
  if (typeof document === 'undefined' || tw <= 0 || th <= 0) return null;
  const c = document.createElement('canvas');
  c.width = tw;
  c.height = th;
  const ctx = c.getContext('2d');
  if (!ctx) return null;
  const data = new Uint8ClampedArray(tw * th * 4);
  const [r, g, b, a] = rgba;
  for (let i = 0; i < tw * th; i++) {
    const inv = 255 - (buf[i] ?? 0);
    if (inv === 0) continue;
    const p = i * 4;
    data[p] = r;
    data[p + 1] = g;
    data[p + 2] = b;
    data[p + 3] = Math.round(inv * a);
  }
  ctx.putImageData(new ImageData(data, tw, th), 0, 0);
  return c;
}

export type FetchMaskBytes = (url: string, signal: AbortSignal) => Promise<Uint8Array | null>;

async function defaultFetchMaskBytes(url: string, signal: AbortSignal): Promise<Uint8Array | null> {
  const res = await fetch(url, { signal });
  if (!res.ok) return null;
  return new Uint8Array(await res.arrayBuffer());
}

interface PendingMaskTile {
  tx: number;
  ty: number;
  key: number;
  url: string;
  expectedBytes: number;
}

/**
 * 選択マスクタイルの取得・キャッシュ・タイル単位の増分輪郭線分キャッシュ。
 *
 * - `viewport` 指定時は表示範囲＋周囲 1 タイル環にカリングし、`MAX_MASK_TILE_LOADS = 6` の同時上限で取得する。
 * - `nonEmptyKeys` をスコープ単位でキャッシュし、毎フレームの `Set` 生成を排除する。
 * - 輪郭線分はタイル単位でキャッシュし、タイル到着時は当該タイルと上下左右 4 隣接だけを再計算する。
 */
export class SelectionTileCache {
  private scopeKey = '';
  private abort: AbortController | null = null;
  private readonly rawTiles = new Map<number, Uint8Array>();
  private readonly overlayTiles = new Map<number, HTMLCanvasElement>();
  private overlayColorKey = '';
  private readonly tileContours = new Map<number, ContourSegment[]>();
  private nonEmptyKeys = new Set<number>();
  private nonEmptyList: readonly (readonly [number, number])[] = [];
  private readonly inflight = new Set<number>();
  private pendingQueue: PendingMaskTile[] = [];
  private brushScratch: HTMLCanvasElement | null = null;
  private _contourRecomputes = 0;

  constructor(private readonly fetchBytes: FetchMaskBytes = defaultFetchMaskBytes) {}

  /** これまでに単一タイルの輪郭計算を実行した累計回数（増分更新の検証用）。 */
  get contourRecomputes(): number {
    return this._contourRecomputes;
  }

  /** スコープの非空タイル集合を確実に初期化して返す（`sync` 前でもテスト互換に動く）。 */
  private ensureNonEmpty(grid: Pick<MaskTileGrid, 'tiles'>): Set<number> {
    if (this.nonEmptyList !== grid.tiles) {
      const next = new Set<number>();
      for (const [tx, ty] of grid.tiles) next.add(tileKeyOf(tx, ty));
      this.nonEmptyKeys = next;
      this.nonEmptyList = grid.tiles;
    }
    return this.nonEmptyKeys;
  }

  /** 指定タイルが非空（`Tile::Zero` でない）か（O(1)・キャッシュ済み `Set` 参照）。 */
  isNonEmptyTile(grid: Pick<MaskTileGrid, 'tiles'>, tx: number, ty: number): boolean {
    return this.ensureNonEmpty(grid).has(tileKeyOf(tx, ty));
  }

  /** 到着・更新されたタイル自身と上下左右 4 隣接タイルの輪郭キャッシュだけを無効化する。 */
  private invalidateAround(tx: number, ty: number): void {
    this.tileContours.delete(tileKeyOf(tx, ty));
    if (ty > 0) this.tileContours.delete(tileKeyOf(tx, ty - 1));
    this.tileContours.delete(tileKeyOf(tx, ty + 1));
    if (tx > 0) this.tileContours.delete(tileKeyOf(tx - 1, ty));
    this.tileContours.delete(tileKeyOf(tx + 1, ty));
  }

  /**
   * 選択の世代・レベル・ビューポートに合わせてキャッシュを同期し、
   * 表示範囲＋周囲 1 タイル環の未取得非空タイルを最大同時 6 本で取得する。
   */
  sync(
    session: string | null,
    selection: EditSelectionDto | null,
    onLoaded: () => void,
    viewport?: SelectionViewport | null,
  ): void {
    const nextScope =
      session && selection?.active && !selection.empty && selection.gen >= 1
        ? `sel:${session}:${selection.gen}:${selection.level}`
        : '';
    this.syncGrid(
      nextScope,
      nextScope && session && selection ? selection : null,
      (tx, ty) =>
        session && selection
          ? editSelectionTileUrl(session, selection.gen, selection.level, tx, ty)
          : null,
      onLoaded,
      viewport,
    );
  }

  /**
   * 確定済みマスク付き操作（`edit_mask_view`）のタイルをビューポートカリング＋最大同時 6 本で同期する（M21 段 6）。
   */
  syncMaskView(
    session: string | null,
    maskView: EditMaskViewDto | null,
    onLoaded: () => void,
    viewport?: SelectionViewport | null,
  ): void {
    const nextScope =
      session && maskView && !maskView.empty
        ? `mask:${session}:${maskView.key}:${maskView.level}`
        : '';
    this.syncGrid(
      nextScope,
      nextScope && session && maskView ? maskView : null,
      (tx, ty) =>
        session && maskView ? editMaskTileUrl(session, maskView.key, maskView.level, tx, ty) : null,
      onLoaded,
      viewport,
    );
  }

  private syncGrid(
    nextScope: string,
    grid: MaskTileGrid | null,
    buildUrl: (tx: number, ty: number) => string | null,
    onLoaded: () => void,
    viewport?: SelectionViewport | null,
  ): void {
    if (nextScope !== this.scopeKey) {
      this.clear();
      this.scopeKey = nextScope;
    }
    if (!nextScope || !grid) return;
    if (!this.abort) this.abort = new AbortController();
    const signal = this.abort.signal;
    const scope = nextScope;

    this.ensureNonEmpty(grid);

    const range = viewport ? visibleMaskTileRange(grid, viewport, 1) : null;
    if (viewport && !range) {
      this.pendingQueue = [];
      return;
    }

    const queue: PendingMaskTile[] = [];
    for (const [tx, ty] of grid.tiles) {
      if (range && (tx < range.tx0 || tx >= range.tx1 || ty < range.ty0 || ty >= range.ty1)) {
        continue;
      }
      const key = tileKeyOf(tx, ty);
      if (this.rawTiles.has(key) || this.inflight.has(key)) continue;
      const sz = maskTileSize(grid.width, grid.height, tx, ty, grid.tile);
      if (sz.w <= 0 || sz.h <= 0) continue;
      let url: string | null;
      try {
        url = buildUrl(tx, ty);
      } catch {
        continue;
      }
      if (!url) continue;
      queue.push({ tx, ty, key, url, expectedBytes: sz.w * sz.h });
    }
    // パン・ズーム時に新しい表示範囲を最優先できるよう、未送信キューを最新範囲で置き換える
    this.pendingQueue = queue;
    this.pump(scope, signal, onLoaded);
  }

  private pump(scope: string, signal: AbortSignal, onLoaded: () => void): void {
    while (this.inflight.size < MAX_MASK_TILE_LOADS && this.pendingQueue.length > 0) {
      const next = this.pendingQueue.shift();
      if (!next) break;
      if (this.rawTiles.has(next.key) || this.inflight.has(next.key)) continue;
      this.inflight.add(next.key);
      void this.fetchBytes(next.url, signal).then(
        (bytes) => {
          this.inflight.delete(next.key);
          if (this.scopeKey !== scope || signal.aborted) return;
          if (bytes && bytes.byteLength === next.expectedBytes) {
            this.rawTiles.set(next.key, bytes);
            this.invalidateAround(next.tx, next.ty);
            onLoaded();
          }
          this.pump(scope, signal, onLoaded);
        },
        () => {
          this.inflight.delete(next.key);
          if (this.scopeKey !== scope || signal.aborted) return;
          this.pump(scope, signal, onLoaded);
        },
      );
    }
  }

  /** 単一タイル `(tx, ty)` の輪郭線分を返す（未計算なら 1 回だけ計算してキャッシュ）。 */
  tileContoursFor(
    selection: EditSelectionDto,
    tx: number,
    ty: number,
  ): readonly ContourSegment[] | null {
    const key = tileKeyOf(tx, ty);
    const cached = this.tileContours.get(key);
    if (cached) return cached;
    const buf = this.rawTiles.get(key);
    if (!buf) return null;
    const topBuf = ty > 0 ? this.rawTiles.get(tileKeyOf(tx, ty - 1)) : undefined;
    const botBuf = this.rawTiles.get(tileKeyOf(tx, ty + 1));
    const leftBuf = tx > 0 ? this.rawTiles.get(tileKeyOf(tx - 1, ty)) : undefined;
    const rightBuf = this.rawTiles.get(tileKeyOf(tx + 1, ty));
    const segs = extractTileContours(
      selection.width,
      selection.height,
      selection.tile,
      tx,
      ty,
      buf,
      topBuf,
      botBuf,
      leftBuf,
      rightBuf,
    );
    this._contourRecomputes++;
    this.tileContours.set(key, segs);
    return segs;
  }

  /** 読み込み済み全タイル（または範囲内）の輪郭線分を返す。 */
  contours(selection: EditSelectionDto, range?: TileRange | null): ContourSegment[] {
    const out: ContourSegment[] = [];
    for (const [tx, ty] of selection.tiles) {
      if (range && (tx < range.tx0 || tx >= range.tx1 || ty < range.ty0 || ty >= range.ty1)) {
        continue;
      }
      const segs = this.tileContoursFor(selection, tx, ty);
      if (!segs) continue;
      for (const seg of segs) out.push(seg);
    }
    return out;
  }

  /** オーバーレイ表示用のオフスクリーンタイルキャンバスを返す（色トークンが変われば再構築）。 */
  overlayTile(
    grid: Pick<MaskTileGrid, 'width' | 'height' | 'tile'>,
    tx: number,
    ty: number,
    rgba: readonly [number, number, number, number],
  ): HTMLCanvasElement | null {
    const colorKey = rgba.join(',');
    if (colorKey !== this.overlayColorKey) {
      this.overlayTiles.clear();
      this.overlayColorKey = colorKey;
    }
    const key = tileKeyOf(tx, ty);
    const cached = this.overlayTiles.get(key);
    if (cached) return cached;
    const buf = this.rawTiles.get(key);
    if (!buf) return null;
    const sz = maskTileSize(grid.width, grid.height, tx, ty, grid.tile);
    const built = buildOverlayTileCanvas(buf, sz.w, sz.h, rgba);
    if (built) this.overlayTiles.set(key, built);
    return built;
  }

  /** タイルを直接注入する（テスト用）。 */
  setRawTile(tx: number, ty: number, bytes: Uint8Array): void {
    const key = tileKeyOf(tx, ty);
    this.rawTiles.set(key, bytes);
    this.overlayTiles.delete(key);
    this.invalidateAround(tx, ty);
  }

  /** 選択ブラシ仮プレビュー用のインスタンス管理スクラッチキャンバスを返す（`clear()` で確実に解放）。 */
  brushScratchCanvas(
    width: number,
    height: number,
  ): { canvas: HTMLCanvasElement; ctx: CanvasRenderingContext2D } | null {
    if (typeof document === 'undefined' || width <= 0 || height <= 0) return null;
    if (!this.brushScratch) this.brushScratch = document.createElement('canvas');
    if (this.brushScratch.width !== width) this.brushScratch.width = width;
    if (this.brushScratch.height !== height) this.brushScratch.height = height;
    const ctx = this.brushScratch.getContext('2d');
    if (!ctx) return null;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, width, height);
    return { canvas: this.brushScratch, ctx };
  }

  clear(): void {
    this.abort?.abort();
    this.abort = null;
    this.scopeKey = '';
    this.rawTiles.clear();
    this.overlayTiles.clear();
    this.tileContours.clear();
    this.nonEmptyKeys = new Set<number>();
    this.nonEmptyList = [];
    this.inflight.clear();
    this.pendingQueue = [];
    if (this.brushScratch) {
      this.brushScratch.width = 0;
      this.brushScratch.height = 0;
      this.brushScratch = null;
    }
  }
}

/** 白黒 2 重破線を描画する（`dashOffset === 0` で静止）。 */
function strokeDoubleAnts(
  ctx: CanvasRenderingContext2D,
  colors: SelectionOverlayColors,
  dpr: number,
  dashOffset: number,
  drawPath: () => void,
): void {
  const lw = Math.max(1, Math.round(dpr));
  const dash = 4 * dpr;
  ctx.save();
  ctx.lineWidth = lw;
  ctx.lineCap = 'butt';
  ctx.lineJoin = 'miter';
  if (colors.dark) {
    ctx.setLineDash([]);
    ctx.strokeStyle = colors.dark;
    ctx.beginPath();
    drawPath();
    ctx.stroke();
  }
  if (colors.light) {
    ctx.setLineDash([dash, dash]);
    ctx.lineDashOffset = -dashOffset * dpr;
    ctx.strokeStyle = colors.light;
    ctx.beginPath();
    drawPath();
    ctx.stroke();
  }
  ctx.restore();
}

export interface DrawSelectionOverlayArgs {
  ctx: CanvasRenderingContext2D;
  width: number;
  height: number;
  dpr: number;
  transform: Transform;
  imageSize: Size;
  selection: EditSelectionDto | null;
  draft: SelectionDraft | null;
  maskOverlay: boolean;
  /** オーバーレイ表示の色調（既定 `'red'`：`--mask-overlay`、`'scrim'`：`--mask-overlay-scrim`）。 */
  maskOverlayTone?: MaskOverlayTone;
  cache: SelectionTileCache;
  /** 確定済みマスク付き操作のキャンバスオーバーレイ表示（M21 段 6。指定時は選択範囲より優先してオーバーレイを描く）。 */
  nodeMaskView?: EditMaskViewDto | null;
  nodeMaskCache?: SelectionTileCache | null;
  colors: SelectionOverlayColors;
  /** 動く点線の位相（CSS px。`prefers-reduced-motion` では 0）。 */
  dashOffset: number;
}

/**
 * 専用オーバーレイ `<canvas>` へ、保護側のオーバーレイ表示・確定済み選択の動く点線・作成中の仮選択を描画する。
 */
export function drawSelectionOverlay(args: DrawSelectionOverlayArgs): void {
  const {
    ctx,
    width,
    height,
    dpr,
    transform,
    imageSize,
    selection,
    draft,
    maskOverlay,
    maskOverlayTone = 'red',
    cache,
    nodeMaskView = null,
    nodeMaskCache = null,
    colors,
    dashOffset,
  } = args;

  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, width, height);

  if (imageSize.w <= 0 || imageSize.h <= 0) return;

  const imgScreen = scaleRect(
    toScreen(transform, { x: 0, y: 0, w: imageSize.w, h: imageSize.h }),
    dpr,
  );
  const stageCss: Size = { w: width / dpr, h: height / dpr };
  const activeSel = selection?.active && !selection.empty ? selection : null;
  const visRange = activeSel
    ? visibleMaskTileRange(activeSel, { transform, stageCss, imageSize }, 0)
    : null;

  const overlayCss = maskOverlayTone === 'scrim' ? colors.scrim : colors.overlay;
  const overlayRgba = maskOverlayTone === 'scrim' ? colors.scrimRgba : colors.overlayRgba;

  // 1. オーバーレイ表示（確定済み操作の［キャンバスにオーバーレイを表示］／［ブラシで修正］、または選択範囲の Q オーバーレイ表示）
  const drawGridOverlay = (grid: MaskTileGrid | null, gridCache: SelectionTileCache) => {
    ctx.save();
    ctx.beginPath();
    ctx.rect(imgScreen.x, imgScreen.y, imgScreen.w, imgScreen.h);
    ctx.clip();

    if (!grid || grid.empty) {
      ctx.fillStyle = overlayCss;
      ctx.fillRect(imgScreen.x, imgScreen.y, imgScreen.w, imgScreen.h);
    } else {
      const range = visibleMaskTileRange(grid, { transform, stageCss, imageSize }, 0);
      if (range) {
        const step = 2 ** grid.level;
        const smooth = smoothingFor(transform.zoom, dpr, grid.level);
        for (let ty = range.ty0; ty < range.ty1; ty++) {
          for (let tx = range.tx0; tx < range.tx1; tx++) {
            const sz = maskTileSize(grid.width, grid.height, tx, ty, grid.tile);
            const ix = tx * grid.tile * step;
            const iy = ty * grid.tile * step;
            const iw = Math.min(imageSize.w - ix, sz.w * step);
            const ih = Math.min(imageSize.h - iy, sz.h * step);
            if (iw <= 0 || ih <= 0) continue;
            const r = scaleRect(toScreen(transform, { x: ix, y: iy, w: iw, h: ih }), dpr);
            if (r.x + r.w < 0 || r.y + r.h < 0 || r.x > width || r.y > height) continue;

            if (!gridCache.isNonEmptyTile(grid, tx, ty)) {
              ctx.fillStyle = overlayCss;
              ctx.fillRect(r.x, r.y, r.w, r.h);
            } else if (overlayRgba) {
              const tileCanvas = gridCache.overlayTile(grid, tx, ty, overlayRgba);
              if (tileCanvas) {
                ctx.imageSmoothingEnabled = smooth;
                ctx.drawImage(tileCanvas, r.x, r.y, r.w, r.h);
              }
            }
          }
        }
      }
    }
    ctx.restore();
  };

  if (nodeMaskView && nodeMaskCache && overlayCss) {
    drawGridOverlay(nodeMaskView, nodeMaskCache);
  } else if (maskOverlay && overlayCss) {
    drawGridOverlay(activeSel, cache);
  }

  // 2. 確定済み選択範囲の白黒 2 重破線（表示範囲内タイルだけを描画。確定マスクオーバーレイ表示中は背後の点線を抑止する）
  if (activeSel && visRange && !nodeMaskView) {
    const step = 2 ** activeSel.level;
    const toDevX = (lx: number) => {
      const ix = Math.min(imageSize.w, lx * step);
      return Math.round((transform.ox + ix * transform.zoom) * dpr) + 0.5;
    };
    const toDevY = (ly: number) => {
      const iy = Math.min(imageSize.h, ly * step);
      return Math.round((transform.oy + iy * transform.zoom) * dpr) + 0.5;
    };

    let hasAny = false;
    for (let ty = visRange.ty0; ty < visRange.ty1; ty++) {
      for (let tx = visRange.tx0; tx < visRange.tx1; tx++) {
        if (!cache.isNonEmptyTile(activeSel, tx, ty)) continue;
        const segs = cache.tileContoursFor(activeSel, tx, ty);
        if (segs && segs.length > 0) {
          hasAny = true;
          break;
        }
      }
      if (hasAny) break;
    }

    if (hasAny) {
      strokeDoubleAnts(ctx, colors, dpr, dashOffset, () => {
        for (let ty = visRange.ty0; ty < visRange.ty1; ty++) {
          for (let tx = visRange.tx0; tx < visRange.tx1; tx++) {
            if (!cache.isNonEmptyTile(activeSel, tx, ty)) continue;
            const segs = cache.tileContoursFor(activeSel, tx, ty);
            if (!segs) continue;
            for (const [x0, y0, x1, y1] of segs) {
              ctx.moveTo(toDevX(x0), toDevY(y0));
              ctx.lineTo(toDevX(x1), toDevY(y1));
            }
          }
        }
      });
    }
  }

  // 3. 作成中の仮選択範囲（ドラッグ即時プレビュー）
  if (draft) {
    drawDraftPreview(
      ctx,
      width,
      height,
      draft,
      transform,
      dpr,
      imageSize,
      cache,
      colors,
      overlayCss,
      overlayRgba,
      dashOffset,
    );
  }
}

/** 角筆 1 セグメントのミンコフスキー和（最大 6 頂点の凸多角形）を塗りつぶす。 */
function fillSweptSquare(
  ctx: CanvasRenderingContext2D,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
  half: number,
): void {
  const dx = x1 - x0;
  const dy = y1 - y0;
  ctx.beginPath();
  if (dx >= 0 && dy >= 0) {
    ctx.moveTo(x0 - half, y0 - half);
    ctx.lineTo(x0 + half, y0 - half);
    ctx.lineTo(x1 + half, y1 - half);
    ctx.lineTo(x1 + half, y1 + half);
    ctx.lineTo(x1 - half, y1 + half);
    ctx.lineTo(x0 - half, y0 + half);
  } else if (dx >= 0 && dy < 0) {
    ctx.moveTo(x0 - half, y0 + half);
    ctx.lineTo(x0 - half, y0 - half);
    ctx.lineTo(x1 - half, y1 - half);
    ctx.lineTo(x1 + half, y1 - half);
    ctx.lineTo(x1 + half, y1 + half);
    ctx.lineTo(x0 + half, y0 + half);
  } else if (dx < 0 && dy >= 0) {
    ctx.moveTo(x0 + half, y0 - half);
    ctx.lineTo(x0 + half, y0 + half);
    ctx.lineTo(x1 + half, y1 + half);
    ctx.lineTo(x1 - half, y1 + half);
    ctx.lineTo(x1 - half, y1 - half);
    ctx.lineTo(x0 - half, y0 - half);
  } else {
    ctx.moveTo(x0 + half, y0 + half);
    ctx.lineTo(x0 - half, y0 + half);
    ctx.lineTo(x1 - half, y1 + half);
    ctx.lineTo(x1 - half, y1 - half);
    ctx.lineTo(x1 + half, y1 - half);
    ctx.lineTo(x0 + half, y0 - half);
  }
  ctx.closePath();
  ctx.fill();
}

/** 選択ブラシのドラッグ仮プレビューを O(頂点数) で描き、単一転写で重複濃化を防ぐ（M3）。 */
function drawBrushDraftGeometry(
  target: CanvasRenderingContext2D,
  draft: Extract<SelectionDraft, { kind: 'brush' }>,
  sx: (ix: number) => number,
  sy: (iy: number) => number,
  brushDiameterDev: number,
  fillStyle: string,
): void {
  const pts = draft.points;
  if (pts.length === 0) return;

  if (draft.brush.shape === 'circle') {
    if (pts.length === 1) {
      const p0 = pts[0]!;
      target.fillStyle = fillStyle;
      target.beginPath();
      target.arc(sx(p0[0] + 0.5), sy(p0[1] + 0.5), brushDiameterDev / 2, 0, Math.PI * 2);
      target.fill();
      return;
    }
    target.strokeStyle = fillStyle;
    target.lineWidth = brushDiameterDev;
    target.lineCap = 'round';
    target.lineJoin = 'round';
    target.beginPath();
    for (let i = 0; i < pts.length; i++) {
      const p = pts[i]!;
      const x = sx(p[0] + 0.5);
      const y = sy(p[1] + 0.5);
      if (i === 0) target.moveTo(x, y);
      else target.lineTo(x, y);
    }
    target.stroke();
    return;
  }

  // 角筆：各点の正方形＋線分ごとのスイープ凸 6 角形（O(頂点数)）
  const half = brushDiameterDev / 2;
  target.fillStyle = fillStyle;
  if (pts.length === 1) {
    const p0 = pts[0]!;
    target.fillRect(
      sx(p0[0] + 0.5) - half,
      sy(p0[1] + 0.5) - half,
      brushDiameterDev,
      brushDiameterDev,
    );
    return;
  }
  for (let i = 1; i < pts.length; i++) {
    const a = pts[i - 1]!;
    const b = pts[i]!;
    fillSweptSquare(target, sx(a[0] + 0.5), sy(a[1] + 0.5), sx(b[0] + 0.5), sy(b[1] + 0.5), half);
  }
}

function drawDraftPreview(
  ctx: CanvasRenderingContext2D,
  width: number,
  height: number,
  draft: SelectionDraft,
  transform: Transform,
  dpr: number,
  imageSize: Size,
  cache: SelectionTileCache,
  colors: SelectionOverlayColors,
  overlayCss: string,
  overlayRgba: readonly [number, number, number, number] | null,
  dashOffset: number,
): void {
  const sx = (ix: number) => (transform.ox + ix * transform.zoom) * dpr;
  const sy = (iy: number) => (transform.oy + iy * transform.zoom) * dpr;

  if (draft.kind === 'rect') {
    const r: Rect = draftShapeRect(draft);
    const x0 = Math.round(sx(Math.round(r.x))) + 0.5;
    const y0 = Math.round(sy(Math.round(r.y))) + 0.5;
    const x1 = Math.round(sx(Math.round(r.x + r.w))) + 0.5;
    const y1 = Math.round(sy(Math.round(r.y + r.h))) + 0.5;
    if (x1 > x0 && y1 > y0) {
      strokeDoubleAnts(ctx, colors, dpr, dashOffset, () => {
        ctx.rect(x0, y0, x1 - x0, y1 - y0);
      });
    }
    return;
  }

  if (draft.kind === 'ellipse') {
    const r: Rect = draftShapeRect(draft);
    const cx = sx(r.x + r.w / 2);
    const cy = sy(r.y + r.h / 2);
    const rx = (r.w / 2) * transform.zoom * dpr;
    const ry = (r.h / 2) * transform.zoom * dpr;
    if (rx > 0.5 && ry > 0.5) {
      strokeDoubleAnts(ctx, colors, dpr, dashOffset, () => {
        ctx.ellipse(cx, cy, rx, ry, 0, 0, Math.PI * 2);
      });
    }
    return;
  }

  if (draft.kind === 'lasso') {
    if (draft.points.length < 2) return;
    strokeDoubleAnts(ctx, colors, dpr, dashOffset, () => {
      draft.points.forEach(([x, y], idx) => {
        if (idx === 0) ctx.moveTo(sx(x), sy(y));
        else ctx.lineTo(sx(x), sy(y));
      });
      ctx.closePath();
    });
    return;
  }

  if (draft.kind === 'polygon') {
    if (draft.points.length === 0) return;
    strokeDoubleAnts(ctx, colors, dpr, dashOffset, () => {
      draft.points.forEach(([x, y], idx) => {
        if (idx === 0) ctx.moveTo(sx(x), sy(y));
        else ctx.lineTo(sx(x), sy(y));
      });
      if (draft.cursor) {
        ctx.lineTo(sx(draft.cursor[0]), sy(draft.cursor[1]));
      }
    });
    // 頂点ドット（始点に近づいたら大きく強調して閉じられることを伝える）
    const first = draft.points[0];
    const snapClose =
      first !== undefined &&
      draft.points.length >= 3 &&
      draft.cursor !== null &&
      Math.hypot(
        (draft.cursor[0] - first[0]) * transform.zoom,
        (draft.cursor[1] - first[1]) * transform.zoom,
      ) <= POLYGON_CLOSE_RADIUS_PX;
    ctx.save();
    for (let i = 0; i < draft.points.length; i++) {
      const pt = draft.points[i];
      if (!pt) continue;
      const radius = (i === 0 && snapClose ? 5 : 3) * dpr;
      ctx.beginPath();
      ctx.arc(sx(pt[0]), sy(pt[1]), radius, 0, Math.PI * 2);
      ctx.fillStyle = colors.light || colors.dark;
      ctx.fill();
      ctx.lineWidth = Math.max(1, dpr);
      ctx.strokeStyle = colors.dark;
      ctx.stroke();
    }
    ctx.restore();
    return;
  }

  if (draft.kind === 'brush') {
    if (draft.points.length === 0) return;
    // 減算角筆のセグメント継ぎ目で半透明色が重複濃化しないよう、スクラッチへは不透明 RGB で塗り転写時に 1 回だけ α を掛ける
    const opaqueCss =
      draft.mode === 'subtract'
        ? overlayRgba
          ? `rgb(${overlayRgba[0]}, ${overlayRgba[1]}, ${overlayRgba[2]})`
          : overlayCss
        : colors.light;
    if (!opaqueCss) return;
    const alpha = draft.mode === 'subtract' ? (overlayRgba ? overlayRgba[3] : 0.85) : 0.35;
    const brushDiameterDev = Math.max(1, draft.brush.size * transform.zoom * dpr);
    const imgRect = scaleRect(
      toScreen(transform, { x: 0, y: 0, w: imageSize.w, h: imageSize.h }),
      dpr,
    );
    ctx.save();
    ctx.beginPath();
    ctx.rect(imgRect.x, imgRect.y, imgRect.w, imgRect.h);
    ctx.clip();

    // オフスクリーンへ不透明 1 パスで描いてから 1 回だけ転写し、重なりによるアルファ濃化を防ぐ
    const scratch = cache.brushScratchCanvas(width, height);
    if (scratch) {
      drawBrushDraftGeometry(scratch.ctx, draft, sx, sy, brushDiameterDev, opaqueCss);
      ctx.globalAlpha = alpha;
      ctx.drawImage(scratch.canvas, 0, 0);
    } else {
      ctx.globalAlpha = alpha;
      drawBrushDraftGeometry(ctx, draft, sx, sy, brushDiameterDev, opaqueCss);
    }
    ctx.restore();
  }
}
