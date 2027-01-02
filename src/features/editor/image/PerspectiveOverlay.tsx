import { type PointerEvent as ReactPointerEvent, useEffect, useRef, useState } from 'react';

import { editor } from '../../../i18n/ja/editor';
import { formatCount } from '../../../lib/format';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import {
  clampPerspectiveQuadTransition,
  pointInQuad,
  type Quad,
  quadToCanvas,
  solveUnitSquareHomography,
  type Vec2,
} from './freeTransformMath';
import {
  beginPerspectiveDrag,
  cancelPerspectiveDrag,
  editorController,
  endPerspectiveDrag,
  selectPerspectivePin,
  setEditorPointer,
  updatePerspectiveQuad,
  useImageStore,
} from './imageStore';
import { screenToImage } from './viewMath';

const t = editor;

type PerspDragKind = { kind: 'pin'; index: 0 | 1 | 2 | 3 } | { kind: 'move' };

interface ActivePerspDrag {
  pointerId: number;
  drag: PerspDragKind;
  startQuad: Quad;
  startPointerCanvas: Vec2;
  refW: number;
  refH: number;
}

const PIN_INDICES = [0, 1, 2, 3] as const;

function formatSigned(n: number): string {
  const r = Math.round(n);
  return r < 0 ? `−${formatCount(Math.abs(r))}` : formatCount(r);
}

/**
 * 遠近の補正（⇧C、`image.perspective` v1）のキャンバスオーバーレイ（M24 段 6）。
 *
 * - `sliders` 方式：表示中の画像矩形へ 3×3 水平・垂直基準ガイド線（`--guide-line`・非対話）を重ねる。
 * - `quad` 方式：未変形の入力画像上に 4 点ピン（`TL/TR/BR/BL`）と射影 3×3 格子を描き、
 *   ピン単独ドラッグ・枠内全体移動・`⇧` 軸吸着・`[-1.0, 2.0]` 厳密凸クランプ・ドラッグ中
 *   `Escape` / `pointercancel` / `window blur` 1 段ロールバックを提供する。
 */
export function PerspectiveOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const persp = useImageStore((s) => s.perspective);
  const view = useImageStore((s) => s.view);
  const temporary = useImageStore((s) => s.temporary);
  const compare = useImageStore((s) => s.compare);

  const layerRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<ActivePerspDrag | null>(null);
  const panRef = useRef<{ pointerId: number; x: number; y: number } | null>(null);
  const blurCleanupRef = useRef<(() => void) | null>(null);
  const [, setSceneTick] = useState(0);
  const [hoverMove, setHoverMove] = useState(false);

  const active = persp !== null;
  const hasDragSnapshot = persp?.dragSnapshot != null;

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
      cancelPerspectiveDrag();
    };
    window.addEventListener('blur', onWindowBlur);
    blurCleanupRef.current = () => {
      window.removeEventListener('blur', onWindowBlur);
    };
  };

  useEffect(() => {
    if (!active) return;
    return editorController()?.subscribe(() => setSceneTick((n) => n + 1));
  }, [openId, active]);

  useEffect(() => {
    if (!active || !hasDragSnapshot) {
      dragRef.current = null;
      if (!active) panRef.current = null;
      if (panRef.current === null) {
        blurCleanupRef.current?.();
        blurCleanupRef.current = null;
      }
    }
  }, [active, hasDragSnapshot]);

  useEffect(() => {
    return () => {
      dragRef.current = null;
      panRef.current = null;
      blurCleanupRef.current?.();
      blurCleanupRef.current = null;
    };
  }, []);

  if (!persp || !view || temporary === 'hand' || compare !== null) return null;

  const ctrl = editorController();
  const toScreen = (cx: number, cy: number): [number, number] => {
    if (!ctrl) return [cx, cy];
    const tf = ctrl.transform;
    return [tf.ox + cx * tf.zoom, tf.oy + cy * tf.zoom];
  };

  const w = Math.max(1, view.fullWidth);
  const h = Math.max(1, view.fullHeight);

  if (persp.mode === 'sliders') {
    const [x0, y0] = toScreen(0, 0);
    const [x1, y1] = toScreen(w, h);
    const rw = Math.max(0, x1 - x0);
    const rh = Math.max(0, y1 - y0);
    const lines: { x1: number; y1: number; x2: number; y2: number }[] = [];
    for (const frac of [1 / 3, 2 / 3]) {
      lines.push({ x1: x0, y1: y0 + rh * frac, x2: x1, y2: y0 + rh * frac });
      lines.push({ x1: x0 + rw * frac, y1: y0, x2: x0 + rw * frac, y2: y1 });
    }
    return (
      <svg className={styles.perspGuideSvg} data-persp-overlay="sliders" aria-hidden="true">
        <rect
          x={x0}
          y={y0}
          width={rw}
          height={rh}
          fill="none"
          stroke="var(--guide-line)"
          strokeWidth={1}
        />
        {lines.map((l, i) => (
          <line
            key={i}
            x1={l.x1}
            y1={l.y1}
            x2={l.x2}
            y2={l.y2}
            stroke="var(--guide-line)"
            strokeWidth={1}
          />
        ))}
      </svg>
    );
  }

  // `quad` 方式：未変形入力画像の寸法が確定（quadBounds !== null）するまで描画・対話を抑止する（C1）
  if (persp.quadBounds === null) return null;
  const quadW = Math.max(1, persp.quadBounds.w);
  const quadH = Math.max(1, persp.quadBounds.h);
  const refRect = { x: 0, y: 0, w: quadW, h: quadH };
  const cq = quadToCanvas(persp.quad, refRect);
  const screenPins = cq.map(([cx, cy]) => toScreen(cx, cy)) as [
    [number, number],
    [number, number],
    [number, number],
    [number, number],
  ];

  const toCanvas = (e: ReactPointerEvent<HTMLElement>): Vec2 => {
    const el = layerRef.current;
    if (!el || !ctrl) return [0, 0];
    const r = el.getBoundingClientRect();
    const p = screenToImage(ctrl.transform, e.clientX - r.left, e.clientY - r.top);
    return [p.x, p.y];
  };

  const startDrag = (e: ReactPointerEvent<HTMLElement>, drag: PerspDragKind) => {
    e.preventDefault();
    e.stopPropagation();
    const cur = useImageStore.getState().perspective;
    if (!cur || cur.mode !== 'quad') return;
    const ptr = toCanvas(e);
    beginPerspectiveDrag();
    attachBlur();
    if (drag.kind === 'pin') {
      selectPerspectivePin(drag.index);
    }
    dragRef.current = {
      pointerId: e.pointerId,
      drag,
      startQuad: [
        [cur.quad[0][0], cur.quad[0][1]],
        [cur.quad[1][0], cur.quad[1][1]],
        [cur.quad[2][0], cur.quad[2][1]],
        [cur.quad[3][0], cur.quad[3][1]],
      ],
      startPointerCanvas: ptr,
      refW: quadW,
      refH: quadH,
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
    // macOS WebKit：右パネル残留フォーカスを舞台へ戻し矢印微調整を有効化
    layerRef.current?.closest<HTMLElement>('[data-editor-stage]')?.focus({ preventScroll: true });

    const target = e.target as HTMLElement | null;
    const pinAttr = target?.closest<HTMLElement>('[data-persp-pin]')?.dataset.perspPin;
    if (pinAttr !== undefined) {
      const idx = Number.parseInt(pinAttr, 10);
      if (idx === 0 || idx === 1 || idx === 2 || idx === 3) {
        startDrag(e, { kind: 'pin', index: idx });
      }
      return;
    }
    const ptr = toCanvas(e);
    if (pointInQuad(ptr, cq)) {
      startDrag(e, { kind: 'move' });
    } else {
      selectPerspectivePin(null);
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
    const activeDrag = dragRef.current;
    if (!activeDrag || activeDrag.pointerId !== e.pointerId) {
      setHoverMove(pointInQuad(ptr, cq));
      setEditorPointer([Math.floor(ptr[0]), Math.floor(ptr[1])]);
      return;
    }

    const cur = useImageStore.getState().perspective;
    if (!cur || cur.dragSnapshot === null) {
      dragRef.current = null;
      return;
    }

    let dxPx = ptr[0] - activeDrag.startPointerCanvas[0];
    let dyPx = ptr[1] - activeDrag.startPointerCanvas[1];
    if (e.shiftKey) {
      if (Math.abs(dxPx) >= Math.abs(dyPx)) dyPx = 0;
      else dxPx = 0;
    }
    const du = dxPx / activeDrag.refW;
    const dv = dyPx / activeDrag.refH;
    const sq = activeDrag.startQuad;

    if (activeDrag.drag.kind === 'pin') {
      const i = activeDrag.drag.index;
      const cand: [Vec2, Vec2, Vec2, Vec2] = [sq[0], sq[1], sq[2], sq[3]];
      cand[i] = [sq[i][0] + du, sq[i][1] + dv];
      const applied = clampPerspectiveQuadTransition(cur.quad, cand);
      const nextPxX = Math.round(applied[i][0] * activeDrag.refW);
      const nextPxY = Math.round(applied[i][1] * activeDrag.refH);
      updatePerspectiveQuad(applied, {
        selectedPin: i,
        liveBadge: `${t.transform.perspPinLabel(String(i + 1))} ${formatSigned(nextPxX)}, ${formatSigned(nextPxY)}`,
      });
      return;
    }

    const cand: [Vec2, Vec2, Vec2, Vec2] = [
      [sq[0][0] + du, sq[0][1] + dv],
      [sq[1][0] + du, sq[1][1] + dv],
      [sq[2][0] + du, sq[2][1] + dv],
      [sq[3][0] + du, sq[3][1] + dv],
    ];
    const applied = clampPerspectiveQuadTransition(cur.quad, cand);
    const appliedDxPx = (applied[0][0] - sq[0][0]) * activeDrag.refW;
    const appliedDyPx = (applied[0][1] - sq[0][1]) * activeDrag.refH;
    updatePerspectiveQuad(applied, {
      liveBadge: `ΔX ${formatSigned(appliedDxPx)}  ΔY ${formatSigned(appliedDyPx)}`,
    });
  };

  const finishDrag = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (panRef.current?.pointerId === e.pointerId) {
      panRef.current = null;
      if (dragRef.current === null) detachBlur();
      return;
    }
    const activeDrag = dragRef.current;
    if (!activeDrag || activeDrag.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (panRef.current === null) detachBlur();
    endPerspectiveDrag();
  };

  const cancelDrag = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (panRef.current?.pointerId === e.pointerId) {
      panRef.current = null;
      if (dragRef.current === null) detachBlur();
      return;
    }
    const activeDrag = dragRef.current;
    if (!activeDrag || activeDrag.pointerId !== e.pointerId) return;
    dragRef.current = null;
    if (panRef.current === null) detachBlur();
    cancelPerspectiveDrag();
  };

  // 射影 3×3 ガイド線
  const H = solveUnitSquareHomography(cq);
  const mapUv = (u: number, v: number): [number, number] => {
    if (H) {
      const [a, b, c, d, e, f, g, hh] = H as [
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
      const ww = g * u + hh * v + 1;
      if (Math.abs(ww) > 1e-6) {
        return toScreen((a * u + b * v + c) / ww, (d * u + e * v + f) / ww);
      }
    }
    const tx = cq[0][0] * (1 - u) + cq[1][0] * u;
    const ty = cq[0][1] * (1 - u) + cq[1][1] * u;
    const bx = cq[3][0] * (1 - u) + cq[2][0] * u;
    const by = cq[3][1] * (1 - u) + cq[2][1] * u;
    return toScreen(tx * (1 - v) + bx * v, ty * (1 - v) + by * v);
  };
  const projLines: { x1: number; y1: number; x2: number; y2: number }[] = [];
  for (const frac of [1 / 3, 2 / 3]) {
    const [hx1, hy1] = mapUv(0, frac);
    const [hx2, hy2] = mapUv(1, frac);
    projLines.push({ x1: hx1, y1: hy1, x2: hx2, y2: hy2 });
    const [vx1, vy1] = mapUv(frac, 0);
    const [vx2, vy2] = mapUv(frac, 1);
    projLines.push({ x1: vx1, y1: vy1, x2: vx2, y2: vy2 });
  }

  const badgeX = (screenPins[0][0] + screenPins[1][0]) / 2;
  const badgeY = Math.min(screenPins[0][1], screenPins[1][1], screenPins[2][1], screenPins[3][1]);

  return (
    <div
      ref={layerRef}
      className={styles.ftLayer}
      role="group"
      aria-label={t.transform.perspOverlayQuad}
      data-persp-overlay="quad"
      style={{ cursor: hoverMove ? 'move' : 'default' }}
      onPointerDown={onLayerPointerDown}
      onPointerMove={onLayerPointerMove}
      onPointerUp={finishDrag}
      onPointerCancel={cancelDrag}
      onLostPointerCapture={cancelDrag}
      onPointerLeave={() => setEditorPointer(null)}
      onContextMenu={(e) => e.preventDefault()}
    >
      <svg className={styles.ftSvg} aria-hidden="true">
        {projLines.map((l, i) => (
          <line
            key={i}
            x1={l.x1}
            y1={l.y1}
            x2={l.x2}
            y2={l.y2}
            stroke="var(--guide-line)"
            strokeWidth={1}
          />
        ))}
        <polygon
          points={screenPins.map(([x, y]) => `${x.toFixed(1)},${y.toFixed(1)}`).join(' ')}
          fill="none"
          stroke="var(--selection-stroke-dark)"
          strokeWidth={2.6}
        />
        <polygon
          points={screenPins.map(([x, y]) => `${x.toFixed(1)},${y.toFixed(1)}`).join(' ')}
          fill="none"
          stroke="var(--accent)"
          strokeWidth={1.6}
        />
      </svg>

      {PIN_INDICES.map((i) => {
        const [sx, sy] = screenPins[i];
        const selected = persp.selectedPin === i;
        const pinLabel = t.transform.perspPinLabel(String(i + 1));
        return (
          <span
            key={i}
            className={`${styles.perspPin} ${selected ? styles.perspPinSelected : ''}`}
            data-persp-pin={String(i)}
            data-selected={selected ? 'true' : undefined}
            title={pinLabel}
            style={{ left: sx, top: sy }}
          />
        );
      })}

      {persp.liveBadge && (
        <div
          className={styles.ftLiveBadge}
          style={{ left: badgeX, top: Math.max(12, badgeY - 12) }}
        >
          {persp.liveBadge}
        </div>
      )}
    </div>
  );
}
