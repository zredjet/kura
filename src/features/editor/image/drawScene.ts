/**
 * エディタのキャンバスに描く（`CanvasController` の `Scene` を 2D の canvas に描く。テストでは差し替える）。
 *
 * - タイルは画像の矩形の中だけに `drawImage`。拡大は最近傍（`imageSmoothingEnabled = false`）、縮小は補間。
 * - 仮のストロークの区画は、広げるときは最近傍、縮めるときは補間で描く。重ねるは色を source-over（柔らかいブラシは整数 15 合成
 *   モード：Canvas2D W3C 対応 11 種はネイティブ合成、残り 4 種は共有 `compositeOverInt8` で合成）、置き換えはオーバーレイで
 *   destination-out してから色、消しゴムはオーバーレイで destination-out（レイヤー文書の `eraseGuide` は非破壊の半透明白ガイド）。
 * - グラデーションのライブ仮描画は `src/lib/paint.ts` の `applyGradientRgba8`（64×64 ブルーノイズ共有）でオフスクリーン
 *   生成し、整数 15 合成モード＆作業色空間（sRGB / Display P3）で合成する。
 * - 市松模様は canvas の下の要素の位置・大きさを決め、模様を面に固定する（`background-position`）。
 */

import type { EditColorSpaceDto } from '../../../ipc/edit';
import { applyGradientRgba8, compositeOverInt8, type SoftBlendMode } from '../../../lib/paint';
import type { DrawGradientOverlay, DrawScene, Scene } from './canvasController';
import { CHUNK, type GradientOverlay, type OverlayChunk } from './stroke';
import { makeImageData } from './tiles';
import type { Rect } from './viewMath';

interface ChunkSurfaces {
  version: number;
  colorSpace: EditColorSpaceDto;
  color: HTMLCanvasElement;
  mask: HTMLCanvasElement;
}

interface GradientSurface {
  key: string;
  colorSpace: EditColorSpaceDto;
  canvas: HTMLCanvasElement;
}

const chunkSurfaces = new WeakMap<OverlayChunk, ChunkSurfaces>();
const gradientSurfaces = new WeakMap<GradientOverlay, GradientSurface>();
const MAX_GRADIENT_PREVIEW_DIM = 512;

let blendScratch: { canvas: HTMLCanvasElement; colorSpace: EditColorSpaceDto } | null = null;

function getContext2d(
  canvas: HTMLCanvasElement,
  colorSpace: EditColorSpaceDto,
): CanvasRenderingContext2D | null {
  return colorSpace === 'display-p3'
    ? canvas.getContext('2d', { colorSpace: 'display-p3' })
    : canvas.getContext('2d');
}

function blankCanvas(w = CHUNK, h = CHUNK): HTMLCanvasElement {
  const c = document.createElement('canvas');
  c.width = w;
  c.height = h;
  return c;
}

function upload(
  target: HTMLCanvasElement,
  data: Uint8ClampedArray,
  w: number,
  h: number,
  colorSpace: EditColorSpaceDto,
): void {
  const ctx = getContext2d(target, colorSpace);
  if (!ctx) return;
  ctx.putImageData(makeImageData(new Uint8ClampedArray(data), w, h, colorSpace), 0, 0);
}

/** 区画の canvas（色空間が変わったら canvas 自体を作り直し、内容が変わっていれば貼り直す）。 */
function surfacesOf(chunk: OverlayChunk, colorSpace: EditColorSpaceDto): ChunkSurfaces {
  let s = chunkSurfaces.get(chunk);
  if (!s || s.colorSpace !== colorSpace) {
    s = { version: -1, colorSpace, color: blankCanvas(), mask: blankCanvas() };
    chunkSurfaces.set(chunk, s);
  }
  if (s.version !== chunk.version) {
    upload(s.color, chunk.color, CHUNK, CHUNK, colorSpace);
    upload(s.mask, chunk.mask, CHUNK, CHUNK, colorSpace);
    s.version = chunk.version;
  }
  return s;
}

/** グラデーション仮描画用のオフスクリーン canvas を生成・キャッシュする（64×64 ブルーノイズ共有）。 */
function gradientSurfaceOf(
  entry: DrawGradientOverlay,
  colorSpace: EditColorSpaceDto,
): HTMLCanvasElement {
  const { overlay, vis } = entry;
  const maxDim = Math.max(vis.w, vis.h, 1);
  const scale = maxDim > MAX_GRADIENT_PREVIEW_DIM ? MAX_GRADIENT_PREVIEW_DIM / maxDim : 1;
  const pw = Math.max(1, Math.round(vis.w * scale));
  const ph = Math.max(1, Math.round(vis.h * scale));
  const key = `${overlay.version}|${vis.x},${vis.y},${vis.w},${vis.h}|${pw}x${ph}|${colorSpace}`;

  let cached = gradientSurfaces.get(overlay);
  if (cached && cached.key === key && cached.colorSpace === colorSpace) {
    return cached.canvas;
  }
  const canvas = cached && cached.colorSpace === colorSpace ? cached.canvas : blankCanvas(pw, ph);
  if (canvas.width !== pw) canvas.width = pw;
  if (canvas.height !== ph) canvas.height = ph;

  const buf = new Uint8ClampedArray(pw * ph * 4);
  const spec = overlay.spec;
  const nonZero = spec.start[0] !== spec.end[0] || spec.start[1] !== spec.end[1];
  if (nonZero) {
    if (pw === vis.w && ph === vis.h) {
      applyGradientRgba8(buf, pw, ph, {
        kind: spec.kind,
        start: spec.start,
        end: spec.end,
        stops: spec.stops,
        opacity: spec.opacity,
        blend: 'normal',
        dither: spec.dither,
        offset: [vis.x, vis.y],
      });
    } else {
      const sx = pw / Math.max(1, vis.w);
      const sy = ph / Math.max(1, vis.h);
      const pStart: [number, number] = [
        Math.round((spec.start[0] - vis.x * 256) * sx),
        Math.round((spec.start[1] - vis.y * 256) * sy),
      ];
      const pEnd: [number, number] = [
        Math.round((spec.end[0] - vis.x * 256) * sx),
        Math.round((spec.end[1] - vis.y * 256) * sy),
      ];
      applyGradientRgba8(buf, pw, ph, {
        kind: spec.kind,
        start: pStart,
        end: pEnd,
        stops: spec.stops,
        opacity: spec.opacity,
        blend: 'normal',
        dither: spec.dither,
        offset: [0, 0],
      });
    }
  }
  upload(canvas, buf, pw, ph, colorSpace);
  cached = { key, colorSpace, canvas };
  gradientSurfaces.set(overlay, cached);
  return canvas;
}

/**
 * `SoftBlendMode`（整数 15 種）を Canvas2D の `globalCompositeOperation` へ写像する。
 * Canvas2D に厳密対応がない 4 種（`linearBurn`/`linearDodge`/`subtract`/`divide`）は null を返し、
 * 共有整数関数 `compositeOverInt8` で厳密合成する。
 */
export function canvasBlendOp(mode: SoftBlendMode): GlobalCompositeOperation | null {
  switch (mode) {
    case 'normal':
      return 'source-over';
    case 'darken':
      return 'darken';
    case 'multiply':
      return 'multiply';
    case 'colorBurn':
      return 'color-burn';
    case 'lighten':
      return 'lighten';
    case 'screen':
      return 'screen';
    case 'colorDodge':
      return 'color-dodge';
    case 'overlay':
      return 'overlay';
    case 'hardLight':
      return 'hard-light';
    case 'difference':
      return 'difference';
    case 'exclusion':
      return 'exclusion';
    case 'linearBurn':
    case 'linearDodge':
    case 'subtract':
    case 'divide':
      return null;
  }
}

/** 共有 `compositeOverInt8` を用いて Canvas2D 非対応 4 種（linearBurn/linearDodge/subtract/divide）を合成する。 */
function compositeCustomBlend(
  ctx: CanvasRenderingContext2D,
  canvas: HTMLCanvasElement,
  srcCanvas: HTMLCanvasElement,
  dx: number,
  dy: number,
  dw: number,
  dh: number,
  smoothing: boolean,
  blend: SoftBlendMode,
  colorSpace: EditColorSpaceDto,
  clip: Rect,
): void {
  const x0 = Math.max(0, Math.floor(Math.max(dx, clip.x)));
  const y0 = Math.max(0, Math.floor(Math.max(dy, clip.y)));
  const x1 = Math.min(canvas.width, Math.ceil(Math.min(dx + dw, clip.x + clip.w)));
  const y1 = Math.min(canvas.height, Math.ceil(Math.min(dy + dh, clip.y + clip.h)));
  const rw = x1 - x0;
  const rh = y1 - y0;
  if (rw <= 0 || rh <= 0) return;

  try {
    if (typeof ctx.getImageData !== 'function' || typeof ctx.putImageData !== 'function') {
      ctx.globalCompositeOperation = blend === 'linearDodge' ? 'lighter' : 'source-over';
      ctx.drawImage(srcCanvas, dx, dy, dw, dh);
      return;
    }
    if (!blendScratch || blendScratch.colorSpace !== colorSpace) {
      blendScratch = { canvas: blankCanvas(rw, rh), colorSpace };
    }
    const sc = blendScratch.canvas;
    if (sc.width !== rw) sc.width = rw;
    if (sc.height !== rh) sc.height = rh;
    const sctx = getContext2d(sc, colorSpace);
    if (!sctx) {
      ctx.globalCompositeOperation = blend === 'linearDodge' ? 'lighter' : 'source-over';
      ctx.drawImage(srcCanvas, dx, dy, dw, dh);
      return;
    }
    sctx.setTransform(1, 0, 0, 1, 0, 0);
    sctx.clearRect(0, 0, rw, rh);
    sctx.imageSmoothingEnabled = smoothing;
    sctx.drawImage(srcCanvas, dx - x0, dy - y0, dw, dh);

    const dstImg =
      colorSpace === 'display-p3'
        ? ctx.getImageData(x0, y0, rw, rh, { colorSpace: 'display-p3' })
        : ctx.getImageData(x0, y0, rw, rh);
    const srcImg =
      colorSpace === 'display-p3'
        ? sctx.getImageData(0, 0, rw, rh, { colorSpace: 'display-p3' })
        : sctx.getImageData(0, 0, rw, rh);
    const dd = dstImg.data;
    const sd = srcImg.data;
    for (let i = 0; i < sd.length; i += 4) {
      const sa = sd[i + 3] ?? 0;
      if (sa === 0) continue;
      const out = compositeOverInt8(
        blend,
        [dd[i] ?? 0, dd[i + 1] ?? 0, dd[i + 2] ?? 0, dd[i + 3] ?? 0],
        [sd[i] ?? 0, sd[i + 1] ?? 0, sd[i + 2] ?? 0],
        sa,
      );
      dd[i] = out[0];
      dd[i + 1] = out[1];
      dd[i + 2] = out[2];
      dd[i + 3] = out[3];
    }
    ctx.putImageData(dstImg, x0, y0);
  } catch {
    ctx.globalCompositeOperation = blend === 'linearDodge' ? 'lighter' : 'source-over';
    ctx.drawImage(srcCanvas, dx, dy, dw, dh);
  }
}

function drawBlendedSurface(
  ctx: CanvasRenderingContext2D,
  canvas: HTMLCanvasElement,
  srcCanvas: HTMLCanvasElement,
  dx: number,
  dy: number,
  dw: number,
  dh: number,
  smoothing: boolean,
  blend: SoftBlendMode,
  colorSpace: EditColorSpaceDto,
  clip: Rect,
): void {
  const gco = canvasBlendOp(blend);
  if (gco !== null) {
    ctx.globalCompositeOperation = gco;
    ctx.drawImage(srcCanvas, dx, dy, dw, dh);
  } else {
    compositeCustomBlend(
      ctx,
      canvas,
      srcCanvas,
      dx,
      dy,
      dw,
      dh,
      smoothing,
      blend,
      colorSpace,
      clip,
    );
  }
}

/** 市松模様の要素を、画像の見えている矩形に合わせる。 */
function placeChecker(el: HTMLElement, scene: Scene): void {
  const r = scene.checker;
  if (!r) {
    el.hidden = true;
    return;
  }
  el.hidden = false;
  el.style.left = `${r.x}px`;
  el.style.top = `${r.y}px`;
  el.style.width = `${r.w}px`;
  el.style.height = `${r.h}px`;
  el.style.backgroundPosition = `${-r.x}px ${-r.y}px`;
}

export const drawScene: DrawScene = ({ canvas, checker }, scene) => {
  if (checker) placeChecker(checker, scene);
  // view が届く前（phase === 'opening' など）に getContext('2d') を呼ぶと初回 canvas が sRGB に固定されるため早期終了する
  const clip = scene.clip;
  const colorSpace = scene.colorSpace;
  if (!clip || !colorSpace) return;
  const ctx = getContext2d(canvas, colorSpace);
  if (!ctx) return;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.globalCompositeOperation = 'source-over';
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  ctx.save();
  ctx.beginPath();
  ctx.rect(clip.x, clip.y, clip.w, clip.h);
  ctx.clip();
  for (const tile of scene.tiles) {
    ctx.imageSmoothingEnabled = tile.smoothing;
    if (tile.smoothing) ctx.imageSmoothingQuality = 'high';
    if (tile.clip) {
      ctx.save();
      ctx.beginPath();
      ctx.rect(tile.clip.x, tile.clip.y, tile.clip.w, tile.clip.h);
      ctx.clip();
    }
    ctx.drawImage(tile.image as unknown as CanvasImageSource, tile.dx, tile.dy, tile.dw, tile.dh);
    if (tile.clip) ctx.restore();
  }
  for (const overlay of scene.overlays) {
    ctx.imageSmoothingEnabled = overlay.smoothing;
    if (overlay.kind === 'gradient') {
      const surface = gradientSurfaceOf(overlay, colorSpace);
      drawBlendedSurface(
        ctx,
        canvas,
        surface,
        overlay.dx,
        overlay.dy,
        overlay.dw,
        overlay.dh,
        overlay.smoothing,
        overlay.overlay.spec.blend,
        colorSpace,
        clip,
      );
      continue;
    }
    const blend = overlay.softBlend ?? 'normal';
    for (const c of overlay.chunks) {
      const s = surfacesOf(c.chunk, colorSpace);
      if (overlay.mode === 'replace' || overlay.mode === 'erase') {
        ctx.globalCompositeOperation = 'destination-out';
        ctx.drawImage(s.mask, c.dx, c.dy, c.dw, c.dh);
      }
      if (overlay.mode !== 'erase') {
        drawBlendedSurface(
          ctx,
          canvas,
          s.color,
          c.dx,
          c.dy,
          c.dw,
          c.dh,
          overlay.smoothing,
          overlay.mode === 'eraseGuide' ? 'normal' : blend,
          colorSpace,
          clip,
        );
      }
    }
  }
  ctx.globalCompositeOperation = 'source-over';
  ctx.restore();
};
