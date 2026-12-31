import { useEffect, useRef } from 'react';

import { type EditColorSpaceDto, layerThumbEdit } from '../../../ipc/edit';
import { editLayerTileUrl } from '../../../ipc/media';
import { useEditorStore } from '../editorStore';
import { maskTileSize } from './selectionDraw';

/** 共有 LRU キャッシュの上限エントリ数（Rust 側 `PUBLISHED_LAYER_THUMB_LRU = 64` と整合）。 */
const MAX_LAYER_THUMB_CACHE = 64;
/** 同時実行ジョブ数の上限（M21 `MaskThumbnail` と同じく 4 並列に抑え、公開 LRU の自己追い出しを防ぐ）。 */
export const MAX_LAYER_THUMB_CONCURRENCY = 4;

/** 取得・合成済みの RGBA8 レイヤーサムネイル。 */
interface LayerThumbEntry {
  width: number;
  height: number;
  colorSpace: EditColorSpaceDto;
  /** `width * height * 4` バイトの RGBA8。完全透明（空レイヤー）は `null`。 */
  pixels: Uint8ClampedArray | null;
}

const thumbCache = new Map<string, LayerThumbEntry>();
const inFlight = new Map<string, Promise<LayerThumbEntry | null>>();
let cachedOpenId: number | null = null;
let queueEpoch = 0;
let activeJobs = 0;
const waitingJobs: (() => void)[] = [];

/** 共有レイヤーサムネイルキャッシュと待機キューを空にする（セッション切替・テスト用）。 */
export function clearLayerThumbCache(): void {
  queueEpoch++;
  thumbCache.clear();
  inFlight.clear();
  cachedOpenId = null;
  const queued = waitingJobs.splice(0, waitingJobs.length);
  for (const wake of queued) wake();
}

function putThumbCache(key: string, entry: LayerThumbEntry): void {
  if (thumbCache.has(key)) thumbCache.delete(key);
  thumbCache.set(key, entry);
  while (thumbCache.size > MAX_LAYER_THUMB_CACHE) {
    const oldest = thumbCache.keys().next().value;
    if (oldest === undefined) break;
    thumbCache.delete(oldest);
  }
}

function runWithConcurrencyLimit<T>(
  myEpoch: number,
  task: () => Promise<T | null>,
): Promise<T | null> {
  return new Promise<T | null>((resolve) => {
    const start = () => {
      if (queueEpoch !== myEpoch) {
        resolve(null);
        return;
      }
      activeJobs++;
      void task()
        .then(
          (val) => resolve(val),
          () => resolve(null),
        )
        .finally(() => {
          activeJobs--;
          const next = waitingJobs.shift();
          if (next) next();
        });
    };
    if (activeJobs < MAX_LAYER_THUMB_CONCURRENCY) {
      start();
    } else {
      waitingJobs.push(start);
    }
  });
}

async function fetchLayerThumb(
  session: string,
  expectedRev: number,
  nodeId: number,
): Promise<{ rev: number; entry: LayerThumbEntry } | null> {
  const res = await layerThumbEdit(session, nodeId);
  if (res.type !== 'shown') return null;
  const thumb = res.thumb;
  // 応答のバージョンが要求時のバージョンと異なる場合（バージョン進行中・古い応答）は旧 rev キーへ混入させない
  if (thumb.rev !== expectedRev) return null;
  const w = Math.max(1, thumb.width);
  const h = Math.max(1, thumb.height);
  if (thumb.empty || thumb.tiles.length === 0 || thumb.tile <= 0) {
    return {
      rev: thumb.rev,
      entry: { width: w, height: h, colorSpace: thumb.colorSpace, pixels: null },
    };
  }
  const pixels = new Uint8ClampedArray(w * h * 4);
  let failed = false;
  const fetched = await Promise.all(
    thumb.tiles.map(async ([tx, ty]) => {
      const sz = maskTileSize(w, h, tx, ty, thumb.tile);
      if (sz.w <= 0 || sz.h <= 0) return null;
      try {
        const resp = await fetch(editLayerTileUrl(session, thumb.key, thumb.level, tx, ty));
        if (!resp.ok) {
          failed = true;
          return null;
        }
        const buf = new Uint8Array(await resp.arrayBuffer());
        if (buf.length < sz.w * sz.h * 4) {
          failed = true;
          return null;
        }
        return { tx, ty, tw: sz.w, th: sz.h, buf };
      } catch {
        failed = true;
        return null;
      }
    }),
  );
  // 1 枚でも 404・長さ不足・通信例外が出た場合は部分欠損キャッシュ汚染を防ぐためキャッシュせず null を返す
  if (failed) return null;
  for (const item of fetched) {
    if (!item) continue;
    const x0 = item.tx * thumb.tile;
    const y0 = item.ty * thumb.tile;
    const rowBytes = item.tw * 4;
    for (let row = 0; row < item.th; row++) {
      const srcOff = row * rowBytes;
      const dstOff = ((y0 + row) * w + x0) * 4;
      pixels.set(item.buf.subarray(srcOff, srcOff + rowBytes), dstOff);
    }
  }
  return {
    rev: thumb.rev,
    entry: { width: w, height: h, colorSpace: thumb.colorSpace, pixels },
  };
}

function loadLayerThumb(
  session: string,
  rev: number,
  nodeId: number,
): Promise<LayerThumbEntry | null> {
  const key = `${session}:${rev}:${nodeId}`;
  const cached = thumbCache.get(key);
  if (cached) {
    thumbCache.delete(key);
    thumbCache.set(key, cached);
    return Promise.resolve(cached);
  }
  const running = inFlight.get(key);
  if (running) return running;

  const myEpoch = queueEpoch;
  const task = runWithConcurrencyLimit(myEpoch, () => fetchLayerThumb(session, rev, nodeId))
    .then((got) => {
      if (!got || queueEpoch !== myEpoch) return null;
      const verifiedKey = `${session}:${got.rev}:${nodeId}`;
      putThumbCache(verifiedKey, got.entry);
      return got.entry;
    })
    .catch(() => null)
    .finally(() => {
      if (inFlight.get(key) === task) inFlight.delete(key);
    });
  inFlight.set(key, task);
  return task;
}

function get2dContext(
  canvas: HTMLCanvasElement,
  colorSpace?: EditColorSpaceDto,
): CanvasRenderingContext2D | null {
  try {
    return canvas.getContext('2d', colorSpace ? { colorSpace } : undefined);
  } catch {
    return canvas.getContext('2d');
  }
}

/** RGBA8 サムネイルをアスペクトフィット描画する（空レイヤーは clearRect のみで CSS 市松模様を見せる）。 */
function paintLayerThumb(canvas: HTMLCanvasElement, entry: LayerThumbEntry | null): void {
  if (typeof document === 'undefined') return;
  const ctx = get2dContext(canvas, entry?.colorSpace);
  if (!ctx) return;
  const cw = canvas.width;
  const ch = canvas.height;
  ctx.clearRect(0, 0, cw, ch);
  if (!entry || !entry.pixels || typeof ImageData === 'undefined') return;
  const w = Math.max(1, entry.width);
  const h = Math.max(1, entry.height);
  const tmp = document.createElement('canvas');
  tmp.width = w;
  tmp.height = h;
  const tctx = get2dContext(tmp, entry.colorSpace);
  if (!tctx) return;
  let imgData: ImageData;
  try {
    imgData = new ImageData(new Uint8ClampedArray(entry.pixels), w, h, {
      colorSpace: entry.colorSpace,
    });
  } catch {
    imgData = new ImageData(new Uint8ClampedArray(entry.pixels), w, h);
  }
  tctx.putImageData(imgData, 0, 0);
  const scale = Math.min(cw / w, ch / h);
  const dw = Math.max(1, Math.round(w * scale));
  const dh = Math.max(1, Math.round(h * scale));
  const dx = Math.floor((cw - dw) / 2);
  const dy = Math.floor((ch - dh) / 2);
  ctx.imageSmoothingEnabled = true;
  ctx.drawImage(tmp, dx, dy, dw, dh);
}

/**
 * レイヤー一覧行の `32×24px`（Retina 2x：`64×48`）RGBA8 サムネイル（M22 段 6）。
 * - `edit_layer_thumb`＋`kura://` `/edit/{session}/layer/...` を最大 4 並列＋LRU 64 枠で取得する。
 * - 空の透明画素レイヤーや 404 時は `clearRect` で背面の CSS 市松模様をそのまま表示する。
 */
export function LayerThumbnail({ nodeId, className }: { nodeId: number; className?: string }) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const prevTargetRef = useRef<{ openId: number; nodeId: number } | null>(null);
  const session = useEditorStore((s) => s.session);
  const openId = useEditorStore((s) => s.openId);
  const rev = useEditorStore((s) => s.status?.rev ?? 0);

  useEffect(() => {
    if (!session) return;
    if (cachedOpenId !== null && cachedOpenId !== openId) {
      clearLayerThumbCache();
    }
    cachedOpenId = openId;
    // セッション切替・別ノードへの再利用時のみ即クリア（同一ノードのバージョン進行中 Superseded では前フレームを保持。m1）
    const prev = prevTargetRef.current;
    if (prev && (prev.openId !== openId || prev.nodeId !== nodeId) && canvasRef.current) {
      paintLayerThumb(canvasRef.current, null);
    }
    prevTargetRef.current = { openId, nodeId };
    let alive = true;
    void loadLayerThumb(session, rev, nodeId).then((entry) => {
      if (!alive || !canvasRef.current) return;
      if (entry === null) return;
      paintLayerThumb(canvasRef.current, entry);
    });
    return () => {
      alive = false;
    };
  }, [openId, session, rev, nodeId]);

  return <canvas ref={canvasRef} width={64} height={48} className={className} aria-hidden="true" />;
}
