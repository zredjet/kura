import { useEffect, useRef } from 'react';

import { maskViewEdit } from '../../../ipc/edit';
import { editMaskTileUrl } from '../../../ipc/media';
import { useEditorStore } from '../editorStore';
import { useImageStore } from './imageStore';
import { maskTileSize } from './selectionDraw';

/** サムネイル取得の目標長辺（px）。24MP でも粗いレベル 1〜2 タイルで収まる。 */
const THUMB_MAX_SIDE = 192;
/** 共有 LRU キャッシュの上限エントリ数。 */
const MAX_THUMB_CACHE = 64;
/**
 * 同時実行ジョブ数の上限（M1：`maskViewEdit` → 全タイル `fetch` 完了までを 1 ジョブとし、
 * Rust 側の公開マスク LRU 上限 16 枠を 17 行超の同時ロードで自己追い出し 404 させない）。
 */
export const MAX_THUMB_CONCURRENCY = 4;

/** 取得・合成済みのグレースケールマスクサムネイル。 */
interface MaskThumbEntry {
  width: number;
  height: number;
  /** `width * height` バイトの `Gray8`。全ゼロ（空マスク）は `null`。 */
  pixels: Uint8Array | null;
}

const thumbCache = new Map<string, MaskThumbEntry>();
const inFlight = new Map<string, Promise<MaskThumbEntry | null>>();
let cachedOpenId: number | null = null;
let queueEpoch = 0;
let activeJobs = 0;
const waitingJobs: (() => void)[] = [];

/** 共有マスクサムネイルキャッシュと待機キューを空にする（セッション切替・テスト用）。 */
export function clearMaskThumbCache(): void {
  queueEpoch++;
  thumbCache.clear();
  inFlight.clear();
  cachedOpenId = null;
  const queued = waitingJobs.splice(0, waitingJobs.length);
  for (const wake of queued) wake();
}

function putThumbCache(key: string, entry: MaskThumbEntry): void {
  if (thumbCache.has(key)) thumbCache.delete(key);
  thumbCache.set(key, entry);
  while (thumbCache.size > MAX_THUMB_CACHE) {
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
    if (activeJobs < MAX_THUMB_CONCURRENCY) {
      start();
    } else {
      waitingJobs.push(start);
    }
  });
}

async function fetchMaskThumb(
  session: string,
  expectedRev: number,
  nodeId: number,
  fullW: number,
  fullH: number,
): Promise<{ rev: number; entry: MaskThumbEntry } | null> {
  const scale = Math.min(1, THUMB_MAX_SIDE / Math.max(1, fullW, fullH));
  const res = await maskViewEdit(session, nodeId, {
    rect: { x: 0, y: 0, w: fullW, h: fullH },
    scale,
    frame: 0,
    interacting: false,
    focus: null,
  });
  if (res.type !== 'shown') return null;
  const view = res.view;
  // M1：応答のバージョンが要求時のバージョンと異なる場合（superseded／バージョン進行中）は旧 rev キーへ混入させない
  if (view.rev !== expectedRev) return null;
  const w = Math.max(1, view.width);
  const h = Math.max(1, view.height);
  if (view.empty || view.tiles.length === 0 || view.tile <= 0) {
    return { rev: view.rev, entry: { width: w, height: h, pixels: null } };
  }
  const pixels = new Uint8Array(w * h);
  let failed = false;
  const fetched = await Promise.all(
    view.tiles.map(async ([tx, ty]) => {
      const sz = maskTileSize(w, h, tx, ty, view.tile);
      if (sz.w <= 0 || sz.h <= 0) return null;
      try {
        const resp = await fetch(editMaskTileUrl(session, view.key, view.level, tx, ty));
        if (!resp.ok) {
          failed = true;
          return null;
        }
        const buf = new Uint8Array(await resp.arrayBuffer());
        if (buf.length < sz.w * sz.h) {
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
  // M1：1 枚でも 404・長さ不足・通信例外が出た場合は真っ黒キャッシュ汚染を防ぐためキャッシュせず null を返す
  if (failed) return null;
  for (const item of fetched) {
    if (!item) continue;
    const x0 = item.tx * view.tile;
    const y0 = item.ty * view.tile;
    for (let row = 0; row < item.th; row++) {
      const srcOff = row * item.tw;
      const dstOff = (y0 + row) * w + x0;
      pixels.set(item.buf.subarray(srcOff, srcOff + item.tw), dstOff);
    }
  }
  return { rev: view.rev, entry: { width: w, height: h, pixels } };
}

function loadMaskThumb(
  session: string,
  rev: number,
  nodeId: number,
  fullW: number,
  fullH: number,
): Promise<MaskThumbEntry | null> {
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
  const task = runWithConcurrencyLimit(myEpoch, () =>
    fetchMaskThumb(session, rev, nodeId, fullW, fullH),
  )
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

/** 取得済みグレースケールマスクを白（適用）＝`v`・黒（保護）＝`0` でキャンバスへアスペクトフィット描画する。 */
function paintMaskThumb(canvas: HTMLCanvasElement, entry: MaskThumbEntry): void {
  if (typeof document === 'undefined' || typeof ImageData === 'undefined') return;
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  const cw = canvas.width;
  const ch = canvas.height;
  ctx.clearRect(0, 0, cw, ch);
  const w = Math.max(1, entry.width);
  const h = Math.max(1, entry.height);
  const tmp = document.createElement('canvas');
  tmp.width = w;
  tmp.height = h;
  const tctx = tmp.getContext('2d');
  if (!tctx) return;
  const rgba = new Uint8ClampedArray(w * h * 4);
  const px = entry.pixels;
  for (let i = 0; i < w * h; i++) {
    const v = px ? (px[i] ?? 0) : 0;
    const p = i * 4;
    rgba[p] = v;
    rgba[p + 1] = v;
    rgba[p + 2] = v;
    rgba[p + 3] = 255;
  }
  tctx.putImageData(new ImageData(rgba, w, h), 0, 0);
  const scale = Math.min(cw / w, ch / h);
  const dw = Math.max(1, Math.round(w * scale));
  const dh = Math.max(1, Math.round(h * scale));
  const dx = Math.floor((cw - dw) / 2);
  const dy = Math.floor((ch - dh) / 2);
  ctx.imageSmoothingEnabled = true;
  ctx.drawImage(tmp, dx, dy, dw, dh);
}

/**
 * マスク付き操作のグレースケールサムネイル（白＝適用・黒＝保護。M21 段 6 案 3A）：
 * - `row`（24×18px）と `large`（96×64px）で同一 `(session, rev, nodeId)` の粗いレベルのタイル取得を共有する。
 * - 最大 `MAX_THUMB_CONCURRENCY = 4` 並列に抑え、Rust 側 16 枠 LRU の自己追い出し 404 を防ぐ。
 */
export function MaskThumbnail({
  nodeId,
  variant,
  className,
}: {
  nodeId: number;
  variant: 'row' | 'large';
  className?: string;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const session = useEditorStore((s) => s.session);
  const openId = useEditorStore((s) => s.openId);
  const rev = useEditorStore((s) => s.status?.rev ?? 0);
  const sourceW = useEditorStore((s) => s.source?.width ?? 0);
  const sourceH = useEditorStore((s) => s.source?.height ?? 0);
  const viewW = useImageStore((s) => s.view?.fullWidth ?? 0);
  const viewH = useImageStore((s) => s.view?.fullHeight ?? 0);
  const fullW = viewW > 0 ? viewW : sourceW;
  const fullH = viewH > 0 ? viewH : sourceH;

  useEffect(() => {
    if (!session || fullW <= 0 || fullH <= 0) return;
    if (cachedOpenId !== null && cachedOpenId !== openId) {
      clearMaskThumbCache();
    }
    cachedOpenId = openId;
    let alive = true;
    void loadMaskThumb(session, rev, nodeId, fullW, fullH).then((entry) => {
      if (!alive || !entry || !canvasRef.current) return;
      paintMaskThumb(canvasRef.current, entry);
    });
    return () => {
      alive = false;
    };
  }, [openId, session, rev, nodeId, fullW, fullH]);

  const width = variant === 'large' ? 192 : 48;
  const height = variant === 'large' ? 128 : 36;

  return (
    <canvas
      ref={canvasRef}
      width={width}
      height={height}
      className={className}
      aria-hidden="true"
    />
  );
}
