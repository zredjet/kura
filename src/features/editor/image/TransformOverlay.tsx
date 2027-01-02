import { type PointerEvent, useEffect, useReducer, useRef } from 'react';

import { editor } from '../../../i18n/ja/editor';
import type { EditStepDto } from '../../../ipc/edit';
import { formatCount } from '../../../lib/format';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import {
  beginLayerTransformDrag,
  cancelLayerTransformDrag,
  clearActiveSnapLines,
  commitLayerTransformDrag,
  editorController,
  isMultiFrameImage,
  isSnapBypassed,
  previewLayerTransformDrag,
  resolveActiveSnapContext,
  selectGuide,
  setActiveSnapLines,
  setEditorPointer,
  startInlineTextEditForLayer,
  useImageStore,
} from './imageStore';
import {
  bodyLocalToBlendOffset,
  dragTransformMove,
  dragTransformResize,
  resolveLayerTransformTarget,
  TRANSFORM_HANDLES,
  type TransformHandle,
} from './layerTransform';
import { collectSnapLinesForRect, snapRect, snapResizeRect } from './snap';
import { useToolStore } from './toolStore';
import { type Rect, screenToImage, toScreen } from './viewMath';

const t = editor;

/** 移動ドラッグ開始前の微小ブレ（クリック時の誤吸着・不要 Undo 生成）を抑える最小移動距離（CSS px）。 */
const MOVE_DRAG_THRESHOLD_PX = 3;

type GrabKind = 'move' | TransformHandle;

interface Grab {
  pointerId: number;
  layerId: number;
  mode: 'full' | 'moveOnly';
  kind: GrabKind;
  startRect: Rect;
  ancestorOffset: { x: number; y: number };
  clippedBase: boolean;
  effectsPad: [number, number, number, number] | null;
  startX: number;
  startY: number;
  startClientX: number;
  startClientY: number;
  moved: boolean;
  lastRect: Rect;
  lastDelta: { x: number; y: number };
}

/** 負数を含めて整数座標をフォーマットする。 */
function formatSigned(n: number): string {
  const r = Math.round(n);
  return r < 0 ? `−${formatCount(Math.abs(r))}` : formatCount(r);
}

/**
 * 移動ツール（V）のバウンディングボックス・8 ハンドル・吹き出しオーバーレイ（M22 段 5。docs/design.md §3.1）。
 *
 * - `shownTool === 'move'`（一時手のひら・比較ホールド・複数フレーム・切り抜き・WB スポイト・マスクブラシ編集中は非表示）のとき、
 *   選択中レイヤーのキャンバス外接矩形へ `1px solid var(--accent)` 枠と 8 ハンドルを描く。
 * - 非ドラッグ時は枠外を透過（`pointer-events: none`）して枠外ホバー・パン・座標表示を邪魔せず、
 *   枠内ドラッグで移動・8 ハンドルドラッグで軸平行拡大縮小を行う（`docs/design.md` L174）。
 * - `PassThroughGroup` は 8 リサイズハンドルを出さず移動のみ許可する（`delta` 送信）。
 * - ドラッグ中は `previewLayerTransformDrag` の単一スロット最新合流で仮表示し、`pointerup` で 1 Undo 単位確定
 *   （応答到着までは `pendingTransformRect` でスナップバック防止、移動量 0 なら `cancelPreview`）、
 *   `Escape` / `pointercancel` / アンマウント時は `cancelPreview` のみ送る。
 */
export function TransformOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const doc = useEditorStore((s) => s.doc);
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const transformDraft = useImageStore((s) => s.transformDraft);
  const pendingTransformRect = useImageStore((s) => s.pendingTransformRect);
  const temporary = useImageStore((s) => s.temporary);
  const compare = useImageStore((s) => s.compare);
  const crop = useImageStore((s) => s.crop);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const tool = useToolStore((s) => s.tool);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const grabRef = useRef<Grab | null>(null);
  const panRef = useRef<{ pointerId: number; x: number; y: number } | null>(null);
  const blurCleanupRef = useRef<(() => void) | null>(null);
  const layerRef = useRef<HTMLDivElement>(null);

  const detachBlur = () => {
    blurCleanupRef.current?.();
    blurCleanupRef.current = null;
  };

  const multiFrame = isMultiFrameImage(view, source);
  const shownTool = temporary ?? tool;
  const visible =
    shownTool === 'move' &&
    !multiFrame &&
    compare === null &&
    crop === null &&
    wbPick === null &&
    maskPaintMode === null;

  useEffect(() => (visible ? editorController()?.subscribe(redraw) : undefined), [openId, visible]);

  // Escape・ツール切替等でストア側の transformDraft が消されたら、後続 pointerup での誤確定を防ぐため grab も即破棄
  useEffect(() => {
    if (transformDraft === null && grabRef.current !== null) {
      grabRef.current = null;
      detachBlur();
      clearActiveSnapLines();
    }
  }, [transformDraft]);

  // アンマウント・非表示遷移時に進行中のドラッグが残っていれば安全に cancelPreview
  useEffect(() => {
    if (!visible && grabRef.current !== null) {
      grabRef.current = null;
      detachBlur();
      cancelLayerTransformDrag();
      clearActiveSnapLines();
    }
  }, [visible]);

  useEffect(
    () => () => {
      if (grabRef.current !== null) {
        grabRef.current = null;
        cancelLayerTransformDrag();
        clearActiveSnapLines();
      }
      panRef.current = null;
      detachBlur();
    },
    [],
  );

  if (!visible) return null;
  const controller = editorController();
  if (!controller) return null;

  const target = resolveLayerTransformTarget(view?.layers, doc, selectedLayerId);
  const baseRect =
    target.layer && pendingTransformRect && pendingTransformRect.layerId === target.layer.id
      ? pendingTransformRect.rect
      : target.rect;
  const activeRect =
    transformDraft && target.layer && transformDraft.layerId === target.layer.id
      ? transformDraft.rect
      : baseRect;
  if (!activeRect) return null;

  const interactive = target.mode === 'full' || target.mode === 'moveOnly';
  if (!interactive && !target.showLockedOutline) return null;

  const box = toScreen(controller.transform, activeRect);

  const localScreen = (e: { clientX: number; clientY: number }) => {
    const r = layerRef.current?.getBoundingClientRect();
    return { x: e.clientX - (r?.left ?? 0), y: e.clientY - (r?.top ?? 0) };
  };

  const localImage = (e: { clientX: number; clientY: number }) => {
    const s = localScreen(e);
    return screenToImage(controller.transform, s.x, s.y);
  };

  const updatePointerCoords = (e: { clientX: number; clientY: number }) => {
    const s = localScreen(e);
    const pt = controller.imagePoint(s.x, s.y);
    setEditorPointer(pt && controller.contains(pt) ? pt : null);
  };

  const buildStep = (
    g: Grab,
    nextRect: Rect,
    delta: { x: number; y: number },
    commitMode: 'preview' | 'step',
  ): EditStepDto => {
    if (g.mode === 'moveOnly') {
      return {
        type: 'setLayerTransform',
        layer: g.layerId,
        delta,
        commitMode,
      };
    }
    const localOffset = bodyLocalToBlendOffset(g, {
      x: nextRect.x - g.ancestorOffset.x,
      y: nextRect.y - g.ancestorOffset.y,
    });
    if (g.kind === 'move') {
      return {
        type: 'setLayerTransform',
        layer: g.layerId,
        offset: localOffset,
        commitMode,
      };
    }
    const interp = target.layer?.interpolation ?? useToolStore.getState().transformInterpolation;
    return {
      type: 'setLayerTransform',
      layer: g.layerId,
      offset: localOffset,
      resize: {
        width: nextRect.w,
        height: nextRect.h,
        interpolation: interp,
      },
      commitMode,
    };
  };

  const onPointerDown = (e: PointerEvent<HTMLDivElement>) => {
    if (e.button === 1) {
      e.preventDefault();
      e.currentTarget.setPointerCapture(e.pointerId);
      panRef.current = { pointerId: e.pointerId, x: e.clientX, y: e.clientY };
      return;
    }
    if (e.button !== 0 || !interactive || !target.layer || !baseRect) return;
    selectGuide(null);
    // macOS WebKit：右パネル残留フォーカスを舞台へ戻す
    layerRef.current?.closest<HTMLElement>('[data-editor-stage]')?.focus({ preventScroll: true });
    const el = e.target instanceof HTMLElement ? e.target : null;
    const rawHandle = el?.dataset.handle as GrabKind | undefined;
    const kind: GrabKind =
      rawHandle && rawHandle !== 'move' && target.mode === 'full' ? rawHandle : 'move';
    const p = localImage(e);
    e.preventDefault();
    e.currentTarget.setPointerCapture(e.pointerId);
    const startRect = { ...baseRect };
    grabRef.current = {
      pointerId: e.pointerId,
      layerId: target.layer.id,
      mode: target.mode,
      kind,
      startRect,
      ancestorOffset: { ...target.ancestorOffset },
      clippedBase: target.layer.clippedBase,
      effectsPad: target.layer.effectsPad ? [...target.layer.effectsPad] : null,
      startX: p.x,
      startY: p.y,
      startClientX: e.clientX,
      startClientY: e.clientY,
      moved: false,
      lastRect: startRect,
      lastDelta: { x: 0, y: 0 },
    };
    beginLayerTransformDrag(target.layer.id, kind === 'move' ? 'move' : 'resize', startRect);
    detachBlur();
    const onBlur = () => {
      panRef.current = null;
      if (grabRef.current !== null) {
        grabRef.current = null;
        detachBlur();
        cancelLayerTransformDrag();
        clearActiveSnapLines();
      }
    };
    window.addEventListener('blur', onBlur);
    blurCleanupRef.current = () => window.removeEventListener('blur', onBlur);
  };

  const onPointerMove = (e: PointerEvent<HTMLDivElement>) => {
    const pan = panRef.current;
    if (pan && pan.pointerId === e.pointerId) {
      controller.panBy(e.clientX - pan.x, e.clientY - pan.y);
      pan.x = e.clientX;
      pan.y = e.clientY;
      return;
    }
    updatePointerCoords(e);
    const g = grabRef.current;
    if (!g || g.pointerId !== e.pointerId) return;
    if (useImageStore.getState().transformDraft === null) {
      grabRef.current = null;
      detachBlur();
      return;
    }
    if (!g.moved) {
      if (
        Math.hypot(e.clientX - g.startClientX, e.clientY - g.startClientY) < MOVE_DRAG_THRESHOLD_PX
      ) {
        return;
      }
      g.moved = true;
    }
    const p = localImage(e);
    const dx = p.x - g.startX;
    const dy = p.y - g.startY;
    const snapCtx = resolveActiveSnapContext({
      bypass: isSnapBypassed(e),
      zoom: controller.transform.zoom,
      excludeLayerId: g.layerId,
    });
    let nextRect: Rect;
    let nextDelta: { x: number; y: number };
    if (g.kind === 'move') {
      const moved = dragTransformMove(g.startRect, dx, dy, e.shiftKey);
      if (snapCtx) {
        const axes = e.shiftKey
          ? Math.abs(Math.round(dx)) >= Math.abs(Math.round(dy))
            ? { x: true, y: false }
            : { x: false, y: true }
          : { x: true, y: true };
        const res = snapRect({
          rect: moved.rect,
          candidates: snapCtx.candidates,
          thresholdImagePx: snapCtx.thresholdImagePx,
          axes,
        });
        const sx = Math.round(moved.rect.x + res.dx);
        const sy = Math.round(moved.rect.y + res.dy);
        nextRect = { ...moved.rect, x: sx, y: sy };
        nextDelta = { x: sx - g.startRect.x, y: sy - g.startRect.y };
        setActiveSnapLines(
          collectSnapLinesForRect(nextRect, snapCtx.candidates, {
            x: res.snappedX,
            y: res.snappedY,
          }),
        );
      } else {
        nextRect = moved.rect;
        nextDelta = moved.delta;
        clearActiveSnapLines();
      }
    } else {
      const aspectLock = useToolStore.getState().transformAspectLock;
      const effectiveLock = aspectLock !== e.shiftKey;
      if (snapCtx) {
        const res = snapResizeRect({
          startRect: g.startRect,
          handle: g.kind,
          dx,
          dy,
          lockAspect: effectiveLock,
          fromCenter: e.altKey,
          candidates: snapCtx.candidates,
          thresholdImagePx: snapCtx.thresholdImagePx,
        });
        nextRect = res.rect;
        setActiveSnapLines(res.lines);
      } else {
        nextRect = dragTransformResize(g.startRect, g.kind, dx, dy, effectiveLock, e.altKey);
        clearActiveSnapLines();
      }
      nextDelta = { x: nextRect.x - g.startRect.x, y: nextRect.y - g.startRect.y };
    }
    if (
      nextRect.x === g.lastRect.x &&
      nextRect.y === g.lastRect.y &&
      nextRect.w === g.lastRect.w &&
      nextRect.h === g.lastRect.h
    ) {
      return;
    }
    g.lastRect = nextRect;
    g.lastDelta = nextDelta;
    const step = buildStep(g, nextRect, nextDelta, 'preview');
    previewLayerTransformDrag(
      { layerId: g.layerId, kind: g.kind === 'move' ? 'move' : 'resize', rect: nextRect },
      step,
    );
  };

  const finish = (e: PointerEvent<HTMLDivElement>, canceled: boolean) => {
    if (panRef.current?.pointerId === e.pointerId) {
      panRef.current = null;
      return;
    }
    const g = grabRef.current;
    if (!g || g.pointerId !== e.pointerId) return;
    grabRef.current = null;
    detachBlur();
    clearActiveSnapLines();
    if (useImageStore.getState().transformDraft === null) return;
    if (canceled) {
      cancelLayerTransformDrag();
      return;
    }
    const changed =
      g.moved &&
      (g.lastRect.x !== g.startRect.x ||
        g.lastRect.y !== g.startRect.y ||
        g.lastRect.w !== g.startRect.w ||
        g.lastRect.h !== g.startRect.h);
    if (!changed) {
      commitLayerTransformDrag(null);
      return;
    }
    commitLayerTransformDrag(buildStep(g, g.lastRect, g.lastDelta, 'step'), g.lastRect);
  };

  const dragging = transformDraft !== null;
  const pillText =
    dragging && transformDraft.kind === 'move'
      ? t.layers.transformPos(formatSigned(activeRect.x), formatSigned(activeRect.y))
      : t.layers.transformSize(formatCount(activeRect.w), formatCount(activeRect.h));

  return (
    <div
      ref={layerRef}
      className={styles.transformLayer}
      role="group"
      aria-label={interactive ? t.layers.transformFrame : t.layers.transformLockedFrame}
      data-interactive={interactive || undefined}
      data-dragging={dragging || undefined}
    >
      <div
        className={styles.transformBox}
        data-handle="move"
        data-locked={!interactive || undefined}
        style={{ left: box.x, top: box.y, width: box.w, height: box.h }}
        onPointerDown={interactive ? onPointerDown : undefined}
        onPointerMove={interactive ? onPointerMove : undefined}
        onPointerUp={interactive ? (e) => finish(e, false) : undefined}
        onPointerCancel={interactive ? (e) => finish(e, true) : undefined}
        onLostPointerCapture={interactive ? (e) => finish(e, true) : undefined}
        onPointerLeave={() => {
          if (grabRef.current === null && panRef.current === null) setEditorPointer(null);
        }}
        onDoubleClick={(e) => {
          if (target.layer?.kind === 'text') {
            e.stopPropagation();
            grabRef.current = null;
            clearActiveSnapLines();
            cancelLayerTransformDrag();
            startInlineTextEditForLayer(target.layer.id);
          }
        }}
        onContextMenu={(e) => e.preventDefault()}
      >
        {target.mode === 'full' &&
          TRANSFORM_HANDLES.map((h) => (
            <span key={h} className={styles.transformHandle} data-handle={h} data-pos={h} />
          ))}
        <span className={styles.transformPill} aria-live="off">
          {pillText}
        </span>
      </div>
    </div>
  );
}
