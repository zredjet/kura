import { type PointerEvent as ReactPointerEvent, useEffect, useRef, useState } from 'react';

import { editor } from '../../../i18n/ja/editor';
import { formatCount } from '../../../lib/format';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import {
  canvasToQuad,
  clampQuadTransition,
  decomposeCanvasQuad,
  dragFreeTransformHandle,
  FREE_ALL_HANDLES,
  type FreeHandleId,
  MIN_PIXEL_SPAN,
  pointInQuad,
  type Quad,
  quadCenter,
  quadHandleCanvasPos,
  quadToCanvas,
  rotateCanvasQuad,
  solveUnitSquareHomography,
  translateCanvasQuad,
  type Vec2,
  verticalSkewTanOf,
  warpGridLineSvgPath,
} from './freeTransformMath';
import {
  beginFreeTransformDrag,
  cancelFreeTransformDrag,
  clearActiveSnapLines,
  editorController,
  endFreeTransformDrag,
  isSnapBypassed,
  resolveActiveSnapContext,
  selectGuide,
  setActiveSnapLines,
  setEditorPointer,
  updateFreeTransformCorners,
  updateFreeTransformPivot,
  updateWarpPoint,
  useImageStore,
} from './imageStore';
import {
  collectSnapLinesForPoint,
  collectSnapLinesForRect,
  snapPoint,
  snapRect,
  snapUniformScaleHandle,
} from './snap';
import { type Rect, screenToImage } from './viewMath';

const OPP_FREE_HANDLE: Record<FreeHandleId, FreeHandleId> = {
  tl: 'br',
  tr: 'bl',
  br: 'tl',
  bl: 'tr',
  t: 'b',
  b: 't',
  l: 'r',
  r: 'l',
};

const t = editor;

type DragKind =
  | { kind: 'handle'; handle: FreeHandleId }
  | { kind: 'move' }
  | { kind: 'rotate'; startAngleRad: number; startQuadAngleDeg: number }
  | { kind: 'pivot' }
  | { kind: 'warpPoint'; index: number };

interface ActiveDrag {
  pointerId: number;
  drag: DragKind;
  startCanvasQuad: Quad;
  startPivotCanvas: Vec2;
  startPointerCanvas: Vec2;
  startWarpPoint: Vec2;
  startSkewYDeg: number;
}

function formatSigned(n: number): string {
  const r = Math.round(n);
  return r < 0 ? `−${formatCount(Math.abs(r))}` : formatCount(r);
}

function quadAabb(cq: Quad): Rect {
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (const [x, y] of cq) {
    if (x < minX) minX = x;
    if (x > maxX) maxX = x;
    if (y < minY) minY = y;
    if (y > maxY) maxY = y;
  }
  return { x: minX, y: minY, w: Math.max(0, maxX - minX), h: Math.max(0, maxY - minY) };
}

function formatDeg(deg: number): string {
  const rounded = Math.round(deg * 10) / 10;
  const fixed = Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1);
  return rounded < 0 ? `−${fixed.slice(1)}` : fixed;
}

/**
 * 自由変形（⌘T）・ワープ（制御格子）のキャンバスオーバーレイ（M24 段 5）。
 *
 * - 自由変形：4 隅・4 辺の 8 ハンドル＋ドラッグ可能な回転中心ピボット＋枠内移動＋枠外ドラッグ回転。
 *   `⌘`＋隅で 1 隅単独遠近（凸性維持クランプ）、`⇧⌘`＋辺で辺シアー、`⇧` で縦横比ロック／15° 吸着、`⌥` でピボット基準。
 *   回転は実キャンバスピクセル座標（`refW × refH`）で計算し、非正方形画像でもシアー歪みを一切出さない。
 * - ワープ：区分双 3 次 Catmull-Rom 曲線メッシュ（SVG）＋`(cols+1)×(rows+1)` 制御点交点ハンドル。
 * - ドラッグ中の `Escape` は `cancelFreeTransformDrag()` により `dragSnapshot` が null になるため、
 *   以降の `pointermove`/`pointerup` を安全に無視し 1 ドラッグだけロールバックしてセッションを継続する。
 */
export function FreeTransformOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const ft = useImageStore((s) => s.freeTransform);
  const temporary = useImageStore((s) => s.temporary);
  const compare = useImageStore((s) => s.compare);
  const layerRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<ActiveDrag | null>(null);
  const panRef = useRef<{ pointerId: number; x: number; y: number } | null>(null);
  const blurCleanupRef = useRef<(() => void) | null>(null);
  const [, setSceneTick] = useState(0);
  const [hoverZone, setHoverZone] = useState<'move' | 'rotate'>('rotate');

  const active = ft !== null;
  const hasDragSnapshot = ft?.dragSnapshot != null;

  const detachBlur = () => {
    blurCleanupRef.current?.();
    blurCleanupRef.current = null;
  };

  const attachBlur = () => {
    if (blurCleanupRef.current) return;
    const onWindowBlur = () => {
      detachBlur();
      dragRef.current = null;
      panRef.current = null;
      clearActiveSnapLines();
      cancelFreeTransformDrag();
    };
    window.addEventListener('blur', onWindowBlur);
    blurCleanupRef.current = () => {
      window.removeEventListener('blur', onWindowBlur);
    };
  };

  // ズーム・パンに合わせて 60fps で再描画する
  useEffect(() => {
    if (!active) return;
    return editorController()?.subscribe(() => setSceneTick((n) => n + 1));
  }, [openId, active]);

  // 進行中ドラッグ中に外部から中断／アンマウントされたら参照と blur 監視を掃除する
  useEffect(() => {
    if (!active || !hasDragSnapshot) {
      if (dragRef.current !== null) {
        dragRef.current = null;
        clearActiveSnapLines();
      }
      if (!active) panRef.current = null;
      if (panRef.current === null) {
        blurCleanupRef.current?.();
        blurCleanupRef.current = null;
      }
    }
  }, [active, hasDragSnapshot]);

  useEffect(() => {
    return () => {
      if (dragRef.current !== null) {
        dragRef.current = null;
        clearActiveSnapLines();
      }
      panRef.current = null;
      blurCleanupRef.current?.();
      blurCleanupRef.current = null;
    };
  }, []);

  if (!ft || temporary === 'hand' || compare !== null) return null;

  const ctrl = editorController();
  const toScreen = (cx: number, cy: number): [number, number] => {
    if (!ctrl) return [cx, cy];
    const tf = ctrl.transform;
    return [tf.ox + cx * tf.zoom, tf.oy + cy * tf.zoom];
  };

  const toCanvas = (e: ReactPointerEvent<HTMLElement>): Vec2 => {
    const el = layerRef.current;
    if (!el || !ctrl) return [0, 0];
    const r = el.getBoundingClientRect();
    const p = screenToImage(ctrl.transform, e.clientX - r.left, e.clientY - r.top);
    return [p.x, p.y];
  };

  const cq = quadToCanvas(ft.corners, ft.boxRect);
  const screenCorners = cq.map(([cx, cy]) => toScreen(cx, cy)) as [
    [number, number],
    [number, number],
    [number, number],
    [number, number],
  ];
  const pivotScreen = toScreen(ft.pivotCanvas[0], ft.pivotCanvas[1]);

  const startDrag = (e: ReactPointerEvent<HTMLElement>, drag: DragKind) => {
    e.preventDefault();
    e.stopPropagation();
    const ptr = toCanvas(e);
    const curFt = useImageStore.getState().freeTransform;
    if (!curFt) return;
    const curCq = quadToCanvas(curFt.corners, curFt.boxRect);
    let resolved: DragKind = drag;
    if (drag.kind === 'rotate') {
      const startAngleRad = Math.atan2(
        ptr[1] - curFt.pivotCanvas[1],
        ptr[0] - curFt.pivotCanvas[0],
      );
      const startQuadAngleDeg = decomposeCanvasQuad(curCq).angleDeg;
      resolved = { kind: 'rotate', startAngleRad, startQuadAngleDeg };
    }
    const startWarpPoint: Vec2 =
      drag.kind === 'warpPoint' ? (curFt.warpPoints[drag.index] ?? [0, 0]) : [0, 0];

    beginFreeTransformDrag();
    attachBlur();
    dragRef.current = {
      pointerId: e.pointerId,
      drag: resolved,
      startCanvasQuad: curCq,
      startPivotCanvas: curFt.pivotCanvas,
      startPointerCanvas: ptr,
      startWarpPoint,
      startSkewYDeg: curFt.skewYDeg,
    };
    try {
      layerRef.current?.setPointerCapture(e.pointerId);
    } catch {
      // jsdom 等で未実装でも動作継続
    }
  };

  const onLayerPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button === 1) {
      e.preventDefault();
      e.stopPropagation();
      panRef.current = { pointerId: e.pointerId, x: e.clientX, y: e.clientY };
      attachBlur();
      try {
        e.currentTarget.setPointerCapture(e.pointerId);
      } catch {
        // jsdom 許容
      }
      return;
    }
    if (e.button !== 0) return;
    selectGuide(null);
    // macOS WebKit：右パネル／L4 編集パネル残留フォーカスを舞台へ戻し矢印微調整を有効化
    layerRef.current?.closest<HTMLElement>('[data-editor-stage]')?.focus({ preventScroll: true });

    const target = e.target as HTMLElement | null;
    const handleAttr = target?.closest<HTMLElement>('[data-ft-handle]')?.dataset.ftHandle as
      FreeHandleId | undefined;
    if (ft.mode === 'free' && handleAttr) {
      startDrag(e, { kind: 'handle', handle: handleAttr });
      return;
    }
    if (ft.mode === 'free' && target?.closest('[data-ft-pivot]')) {
      startDrag(e, { kind: 'pivot' });
      return;
    }
    const warpAttr = target?.closest<HTMLElement>('[data-warp-point]')?.dataset.warpPoint;
    if (ft.mode === 'warp' && warpAttr !== undefined) {
      const idx = Number.parseInt(warpAttr, 10);
      if (Number.isInteger(idx) && idx >= 0 && idx < ft.warpPoints.length) {
        startDrag(e, { kind: 'warpPoint', index: idx });
      }
      return;
    }
    if (ft.mode === 'free') {
      const ptr = toCanvas(e);
      if (pointInQuad(ptr, cq)) {
        startDrag(e, { kind: 'move' });
      } else {
        startDrag(e, { kind: 'rotate', startAngleRad: 0, startQuadAngleDeg: 0 });
      }
    }
  };

  const onLayerPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (panRef.current?.pointerId === e.pointerId) {
      const dx = e.clientX - panRef.current.x;
      const dy = e.clientY - panRef.current.y;
      panRef.current = { pointerId: e.pointerId, x: e.clientX, y: e.clientY };
      ctrl?.panBy(dx, dy);
      return;
    }

    const ptr = toCanvas(e);
    const active = dragRef.current;
    if (!active || active.pointerId !== e.pointerId) {
      if (ft.mode === 'free') {
        setHoverZone(pointInQuad(ptr, cq) ? 'move' : 'rotate');
      }
      setEditorPointer([Math.floor(ptr[0]), Math.floor(ptr[1])]);
      return;
    }

    const curFt = useImageStore.getState().freeTransform;
    // Escape ロールバック済み（dragSnapshot === null）なら後続移動を無視
    if (!curFt || curFt.dragSnapshot === null) {
      dragRef.current = null;
      return;
    }

    // ⌘ は遠近変形／シアー専用、⌃ は自由変形ハンドルのスナップ一時解除専用として衝突を解消する
    const meta = e.metaKey;
    const shift = e.shiftKey;
    const alt = e.altKey;
    const excludeLayerId =
      curFt.target.kind === 'layer' && curFt.target.paintTarget.type === 'layer'
        ? curFt.target.paintTarget.node
        : null;

    if (active.drag.kind === 'warpPoint') {
      clearActiveSnapLines();
      const u = (ptr[0] - curFt.refRect.x) / Math.max(1e-9, curFt.refRect.w);
      const v = (ptr[1] - curFt.refRect.y) / Math.max(1e-9, curFt.refRect.h);
      const badge = t.transform.badgeMove(formatSigned(ptr[0]), formatSigned(ptr[1]));
      updateWarpPoint(active.drag.index, [u, v], badge);
      return;
    }

    if (active.drag.kind === 'pivot') {
      let px = ptr[0];
      let py = ptr[1];
      if (shift) {
        clearActiveSnapLines();
        // ⇧ で重心・4 隅・4 辺中点へ吸着
        const candidates: Vec2[] = [
          quadCenter(active.startCanvasQuad),
          ...FREE_ALL_HANDLES.map((h) => quadHandleCanvasPos(active.startCanvasQuad, h)),
        ];
        const snapDist = ctrl ? 12 / Math.max(0.1, ctrl.transform.zoom) : 12;
        for (const c of candidates) {
          if (Math.hypot(px - c[0], py - c[1]) <= snapDist) {
            px = c[0];
            py = c[1];
            break;
          }
        }
      } else {
        const snapCtx = resolveActiveSnapContext({
          bypass: isSnapBypassed(e),
          zoom: ctrl?.transform.zoom ?? 1,
          excludeLayerId,
        });
        if (snapCtx) {
          const res = snapPoint({
            x: px,
            y: py,
            candidates: snapCtx.candidates,
            thresholdImagePx: snapCtx.thresholdImagePx,
          });
          px = res.x;
          py = res.y;
          setActiveSnapLines(res.lines);
        } else {
          clearActiveSnapLines();
        }
      }
      updateFreeTransformPivot([px, py], t.transform.badgeMove(formatSigned(px), formatSigned(py)));
      return;
    }

    if (active.drag.kind === 'move') {
      let dx = ptr[0] - active.startPointerCanvas[0];
      let dy = ptr[1] - active.startPointerCanvas[1];
      let axes = { x: true, y: true };
      if (shift) {
        if (Math.abs(dx) >= Math.abs(dy)) {
          dy = 0;
          axes = { x: true, y: false };
        } else {
          dx = 0;
          axes = { x: false, y: true };
        }
      }
      const rawCq = translateCanvasQuad(active.startCanvasQuad, dx, dy);
      const snapCtx = resolveActiveSnapContext({
        bypass: isSnapBypassed(e),
        zoom: ctrl?.transform.zoom ?? 1,
        excludeLayerId,
      });
      let snappedX = false;
      let snappedY = false;
      if (snapCtx) {
        const res = snapRect({
          rect: quadAabb(rawCq),
          candidates: snapCtx.candidates,
          thresholdImagePx: snapCtx.thresholdImagePx,
          axes,
        });
        dx += res.dx;
        dy += res.dy;
        snappedX = res.snappedX;
        snappedY = res.snappedY;
      } else {
        clearActiveSnapLines();
      }
      const nextCq = translateCanvasQuad(active.startCanvasQuad, dx, dy);
      const candQuad = canvasToQuad(nextCq, curFt.boxRect);
      const clamped = clampQuadTransition(
        canvasToQuad(active.startCanvasQuad, curFt.boxRect),
        candQuad,
        curFt.boxRect,
        curFt.refRect,
        true,
      );
      const actualCq = quadToCanvas(clamped, curFt.boxRect);
      if (snapCtx) {
        setActiveSnapLines(
          collectSnapLinesForRect(quadAabb(actualCq), snapCtx.candidates, {
            x: snappedX,
            y: snappedY,
          }),
        );
      }
      const adx = actualCq[0][0] - active.startCanvasQuad[0][0];
      const ady = actualCq[0][1] - active.startCanvasQuad[0][1];
      const dec = decomposeCanvasQuad(actualCq);
      updateFreeTransformCorners(clamped, {
        pivotCanvas: [active.startPivotCanvas[0] + adx, active.startPivotCanvas[1] + ady],
        liveBadge: t.transform.badgeMove(formatSigned(dec.x), formatSigned(dec.y)),
      });
      return;
    }

    if (active.drag.kind === 'rotate') {
      clearActiveSnapLines();
      const curAngle = Math.atan2(
        ptr[1] - active.startPivotCanvas[1],
        ptr[0] - active.startPivotCanvas[0],
      );
      let deltaRad = curAngle - active.drag.startAngleRad;
      if (shift) {
        const totalDeg = active.drag.startQuadAngleDeg + (deltaRad * 180) / Math.PI;
        const snappedDeg = Math.round(totalDeg / 15) * 15;
        deltaRad = ((snappedDeg - active.drag.startQuadAngleDeg) * Math.PI) / 180;
      }
      const nextCq = rotateCanvasQuad(active.startCanvasQuad, active.startPivotCanvas, deltaRad);
      const candQuad = canvasToQuad(nextCq, curFt.boxRect);
      const clampedQuad = clampQuadTransition(
        canvasToQuad(active.startCanvasQuad, curFt.boxRect),
        candQuad,
        curFt.boxRect,
        curFt.refRect,
        true,
      );
      const dec = decomposeCanvasQuad(quadToCanvas(clampedQuad, curFt.boxRect));
      updateFreeTransformCorners(clampedQuad, {
        pivotCanvas: active.startPivotCanvas,
        liveBadge: t.transform.badgeAngle(formatDeg(dec.angleDeg)),
      });
      return;
    }

    if (active.drag.kind === 'handle') {
      const h = active.drag.handle;
      let effectivePtr: Vec2 = ptr;
      const startDec = decomposeCanvasQuad(active.startCanvasQuad);
      const axisAligned =
        Math.abs(startDec.angleDeg) < 0.01 &&
        Math.abs(startDec.skewXDeg) < 0.01 &&
        Math.abs(active.startSkewYDeg) < 0.01;
      const snapCtx =
        !meta && axisAligned
          ? resolveActiveSnapContext({
              bypass: e.ctrlKey,
              zoom: ctrl?.transform.zoom ?? 1,
              excludeLayerId,
            })
          : null;
      const isHorizontal = h === 'l' || h === 'r';
      const isVertical = h === 't' || h === 'b';
      let snappedAxes: { x: boolean; y: boolean } = { x: false, y: false };
      if (snapCtx) {
        const startHandle = quadHandleCanvasPos(active.startCanvasQuad, h);
        if (shift && !isHorizontal && !isVertical) {
          const rawCq = dragFreeTransformHandle({
            handle: h,
            startCanvasQuad: active.startCanvasQuad,
            pivotCanvas: active.startPivotCanvas,
            pointerCanvas: ptr,
            startPointerCanvas: active.startPointerCanvas,
            shift: true,
            alt,
            meta: false,
          });
          const rawHandle = quadHandleCanvasPos(rawCq, h);
          const anchor = alt
            ? active.startPivotCanvas
            : quadHandleCanvasPos(active.startCanvasQuad, OPP_FREE_HANDLE[h]);
          const minScale = Math.max(
            MIN_PIXEL_SPAN / Math.max(1e-6, startDec.w),
            MIN_PIXEL_SPAN / Math.max(1e-6, startDec.h),
          );
          const uniformSnap = snapUniformScaleHandle({
            anchor,
            startHandle,
            rawHandle,
            minScale,
            candidates: snapCtx.candidates,
            thresholdImagePx: snapCtx.thresholdImagePx,
          });
          if (uniformSnap.scale !== null) {
            effectivePtr = [
              active.startPointerCanvas[0] + (uniformSnap.handlePos[0] - startHandle[0]),
              active.startPointerCanvas[1] + (uniformSnap.handlePos[1] - startHandle[1]),
            ];
            snappedAxes = { x: true, y: true };
          }
        } else {
          const candX = startHandle[0] + (ptr[0] - active.startPointerCanvas[0]);
          const candY = startHandle[1] + (ptr[1] - active.startPointerCanvas[1]);
          const axes = isHorizontal
            ? { x: true, y: false }
            : isVertical
              ? { x: false, y: true }
              : { x: true, y: true };
          const res = snapPoint({
            x: candX,
            y: candY,
            candidates: snapCtx.candidates,
            thresholdImagePx: snapCtx.thresholdImagePx,
            axes,
            spanRect: quadAabb(active.startCanvasQuad),
          });
          effectivePtr = [ptr[0] + res.dx, ptr[1] + res.dy];
          snappedAxes = { x: res.snappedX, y: res.snappedY };
        }
      } else {
        clearActiveSnapLines();
      }
      const nextCq = dragFreeTransformHandle({
        handle: h,
        startCanvasQuad: active.startCanvasQuad,
        pivotCanvas: active.startPivotCanvas,
        pointerCanvas: effectivePtr,
        startPointerCanvas: active.startPointerCanvas,
        shift,
        alt,
        meta,
      });
      const candQuad = canvasToQuad(nextCq, curFt.boxRect);
      const clampedQuad = clampQuadTransition(
        canvasToQuad(active.startCanvasQuad, curFt.boxRect),
        candQuad,
        curFt.boxRect,
        curFt.refRect,
        true,
      );
      const clampedCq = quadToCanvas(clampedQuad, curFt.boxRect);
      if (snapCtx) {
        if (snappedAxes.x || snappedAxes.y) {
          const finalHandle = quadHandleCanvasPos(clampedCq, h);
          setActiveSnapLines(
            collectSnapLinesForPoint(
              finalHandle[0],
              finalHandle[1],
              snapCtx.candidates,
              snappedAxes,
              quadAabb(clampedCq),
            ),
          );
        } else {
          clearActiveSnapLines();
        }
      }
      const dec = decomposeCanvasQuad(clampedCq);
      let badge: string;
      let nextSkewYDeg: number = active.startSkewYDeg;
      if (meta && (h === 'tl' || h === 'tr' || h === 'br' || h === 'bl')) {
        badge = t.transform.badgePerspective;
      } else if (meta && shift && (h === 't' || h === 'r' || h === 'b' || h === 'l')) {
        if (h === 't' || h === 'b') {
          badge = t.transform.badgeSkew('X', formatDeg(dec.skewXDeg));
        } else {
          const deltaTanY =
            verticalSkewTanOf(clampedCq) - verticalSkewTanOf(active.startCanvasQuad);
          const startTanY = Math.tan(
            (Math.max(-75, Math.min(75, active.startSkewYDeg)) * Math.PI) / 180,
          );
          const rawY = (Math.atan(startTanY + deltaTanY) * 180) / Math.PI;
          const clampedY = Math.max(-75, Math.min(75, rawY));
          nextSkewYDeg = Object.is(clampedY, -0) ? 0 : clampedY;
          badge = t.transform.badgeSkew('Y', formatDeg(nextSkewYDeg));
        }
      } else {
        badge = t.transform.badgeScale(
          formatCount(Math.round(dec.w)),
          formatCount(Math.round(dec.h)),
        );
      }
      updateFreeTransformCorners(clampedQuad, {
        pivotCanvas: alt ? active.startPivotCanvas : quadCenter(clampedCq),
        liveBadge: badge,
        skewYDeg: nextSkewYDeg,
      });
    }
  };

  const finishDrag = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (panRef.current?.pointerId === e.pointerId) {
      panRef.current = null;
      if (dragRef.current === null) detachBlur();
      return;
    }
    const active = dragRef.current;
    if (!active || active.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (panRef.current === null) detachBlur();
    clearActiveSnapLines();
    endFreeTransformDrag();
  };

  const cancelDrag = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (panRef.current?.pointerId === e.pointerId) {
      panRef.current = null;
      if (dragRef.current === null) detachBlur();
      return;
    }
    const active = dragRef.current;
    if (!active || active.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (panRef.current === null) detachBlur();
    clearActiveSnapLines();
    cancelFreeTransformDrag();
  };

  const onPivotDoubleClick = () => {
    const curFt = useImageStore.getState().freeTransform;
    if (!curFt || curFt.mode !== 'free') return;
    updateFreeTransformPivot(quadCenter(quadToCanvas(curFt.corners, curFt.boxRect)), null);
  };

  // 自由変形の 3×3 内部ガイド線（ホモグラフィで遠近歪みに追従）
  const freeGuideLines: { x1: number; y1: number; x2: number; y2: number }[] = [];
  if (ft.mode === 'free') {
    const H = solveUnitSquareHomography(cq);
    const mapUv = (u: number, v: number): [number, number] => {
      if (H) {
        const [a, b, c, d, e, f, g, h] = H as [
          number,
          number,
          number,
          number,
          number,
          number,
          number,
          number,
          number,
        ];
        const w = g * u + h * v + 1;
        if (Math.abs(w) > 1e-6) {
          return toScreen((a * u + b * v + c) / w, (d * u + e * v + f) / w);
        }
      }
      const tx = cq[0][0] * (1 - u) + cq[1][0] * u;
      const ty = cq[0][1] * (1 - u) + cq[1][1] * u;
      const bx = cq[3][0] * (1 - u) + cq[2][0] * u;
      const by = cq[3][1] * (1 - u) + cq[2][1] * u;
      return toScreen(tx * (1 - v) + bx * v, ty * (1 - v) + by * v);
    };
    for (const frac of [1 / 3, 2 / 3]) {
      const [hx1, hy1] = mapUv(0, frac);
      const [hx2, hy2] = mapUv(1, frac);
      freeGuideLines.push({ x1: hx1, y1: hy1, x2: hx2, y2: hy2 });
      const [vx1, vy1] = mapUv(frac, 0);
      const [vx2, vy2] = mapUv(frac, 1);
      freeGuideLines.push({ x1: vx1, y1: vy1, x2: vx2, y2: vy2 });
    }
  }

  // ワープの Catmull-Rom 曲線メッシュパス
  const warpPaths: { d: string; outer: boolean }[] = [];
  if (ft.mode === 'warp') {
    for (let r = 0; r <= ft.warpRows; r++) {
      warpPaths.push({
        d: warpGridLineSvgPath(
          ft.warpPoints,
          ft.warpCols,
          ft.warpRows,
          ft.refRect,
          toScreen,
          'row',
          r,
        ),
        outer: r === 0 || r === ft.warpRows,
      });
    }
    for (let c = 0; c <= ft.warpCols; c++) {
      warpPaths.push({
        d: warpGridLineSvgPath(
          ft.warpPoints,
          ft.warpCols,
          ft.warpRows,
          ft.refRect,
          toScreen,
          'col',
          c,
        ),
        outer: c === 0 || c === ft.warpCols,
      });
    }
  }

  const idleTargetBadge =
    ft.target.kind === 'selectionPixels'
      ? t.transform.badgeTargetSelectionPixels
      : ft.target.kind === 'selectionMask'
        ? t.transform.badgeTargetSelectionMask
        : ft.target.kind === 'nodeMask'
          ? t.transform.badgeTargetNodeMask
          : null;
  const badgeText = ft.liveBadge ?? idleTargetBadge;

  // バッジ位置：四隅またはワープ格子の上端中央
  let badgeX: number;
  let badgeY: number;
  if (ft.mode === 'free') {
    badgeX = (screenCorners[0][0] + screenCorners[1][0]) * 0.5;
    badgeY = Math.min(
      screenCorners[0][1],
      screenCorners[1][1],
      screenCorners[2][1],
      screenCorners[3][1],
    );
  } else {
    let minX = Infinity;
    let maxX = -Infinity;
    let minY = Infinity;
    for (const [u, v] of ft.warpPoints) {
      const [sx, sy] = toScreen(ft.refRect.x + u * ft.refRect.w, ft.refRect.y + v * ft.refRect.h);
      if (sx < minX) minX = sx;
      if (sx > maxX) maxX = sx;
      if (sy < minY) minY = sy;
    }
    badgeX = Number.isFinite(minX) ? (minX + maxX) * 0.5 : 0;
    badgeY = Number.isFinite(minY) ? minY : 0;
  }

  return (
    <div
      ref={layerRef}
      className={styles.ftLayer}
      role="group"
      aria-label={ft.mode === 'free' ? t.transform.overlayFree : t.transform.overlayWarp}
      data-free-transform-overlay={ft.mode}
      data-zone={ft.mode === 'free' ? hoverZone : 'warp'}
      onPointerDown={onLayerPointerDown}
      onPointerMove={onLayerPointerMove}
      onPointerUp={finishDrag}
      onPointerCancel={cancelDrag}
      onPointerLeave={() => {
        if (dragRef.current === null && panRef.current === null) setEditorPointer(null);
      }}
      onContextMenu={(e) => e.preventDefault()}
    >
      <svg className={styles.ftSvg} aria-hidden="true">
        {ft.mode === 'free' ? (
          <>
            {freeGuideLines.map((ln, idx) => (
              <line
                key={idx}
                className={styles.ftGuideLine}
                x1={ln.x1}
                y1={ln.y1}
                x2={ln.x2}
                y2={ln.y2}
              />
            ))}
            <polygon
              className={styles.ftQuadOutline}
              points={screenCorners.map(([x, y]) => `${x.toFixed(2)},${y.toFixed(2)}`).join(' ')}
            />
          </>
        ) : (
          warpPaths.map((wp, idx) => (
            <path
              key={idx}
              className={wp.outer ? styles.ftWarpOuter : styles.ftWarpInner}
              d={wp.d}
            />
          ))
        )}
      </svg>

      {ft.mode === 'free' && (
        <>
          {FREE_ALL_HANDLES.map((h) => {
            const [cx, cy] = quadHandleCanvasPos(cq, h);
            const [sx, sy] = toScreen(cx, cy);
            const isCorner = h === 'tl' || h === 'tr' || h === 'br' || h === 'bl';
            return (
              <span
                key={h}
                className={isCorner ? styles.ftCornerHandle : styles.ftEdgeHandle}
                data-ft-handle={h}
                title={t.transform.handleLabels[h]}
                style={{ left: sx, top: sy }}
              />
            );
          })}
          <span
            className={styles.ftPivot}
            data-ft-pivot="true"
            title={t.transform.pivotHandle}
            style={{ left: pivotScreen[0], top: pivotScreen[1] }}
            onDoubleClick={onPivotDoubleClick}
          />
        </>
      )}

      {ft.mode === 'warp' &&
        ft.warpPoints.map(([u, v], idx) => {
          const nc = ft.warpCols + 1;
          const col = idx % nc;
          const row = Math.floor(idx / nc);
          const isCorner = (col === 0 || col === ft.warpCols) && (row === 0 || row === ft.warpRows);
          const [sx, sy] = toScreen(
            ft.refRect.x + u * ft.refRect.w,
            ft.refRect.y + v * ft.refRect.h,
          );
          return (
            <span
              key={idx}
              className={isCorner ? styles.ftWarpCornerPt : styles.ftWarpPt}
              data-warp-point={idx}
              title={t.transform.warpPointLabel(String(col + 1), String(row + 1))}
              style={{ left: sx, top: sy }}
            />
          );
        })}

      {badgeText && (
        <span
          className={styles.ftLiveBadge}
          aria-live="off"
          style={{ left: badgeX, top: Math.max(36, badgeY - 14) }}
        >
          {badgeText}
        </span>
      )}
    </div>
  );
}
