import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useReducer,
  useRef,
  useState,
} from 'react';

import { editor } from '../../../i18n/ja/editor';
import { isImeKey } from '../../../lib/ime';
import { useEditorStore } from '../editorStore';
import {
  clearActiveSnapLines,
  editorController,
  isSnapBypassed,
  moveGuide,
  registerGuideDrag,
  removeGuide,
  resolveActiveSnapContext,
  selectGuide,
  setActiveSnapLines,
  useImageStore,
} from './imageStore';
import styles from './Overlays.module.css';
import { RULER_SIZE } from './RulersOverlay';
import {
  type EditorGuide,
  formatGuideCoord,
  isGridDisplayable,
  MAX_GRID_LINES_PER_AXIS,
  snapPoint,
} from './snap';
import { useToolStore } from './toolStore';
import { screenToImage, toScreen } from './viewMath';

const t = editor;

/** ガイドのクリック選択と移動ドラッグを区別する最小移動距離（CSS px）。 */
const GUIDE_DRAG_THRESHOLD_PX = 3;

interface GuideDragState {
  id: string;
  axis: 'x' | 'y';
  initialPos: number;
  currentPos: number;
  screenX: number;
  screenY: number;
  overRuler: boolean;
}

/**
 * ガイド線・キャンバスグリッド・ライブスナップ補助線オーバーレイ（M27-1）。
 *
 * - `.guidesLayer`（グリッド＋ガイド当たり判定）は `z-index: 1` に置き、`.transformLayer`（`z-index: 2`）の
 *   リサイズハンドルと枠が重なった際に常にハンドル側が優先してヒットする。
 * - `activeSnapLines` は独立した `pointer-events: none` の `.snapLinesLayer`（`z-index: 4`）へ描き、
 *   変形ハンドルの上でも吸着線を視認できる。
 * - ガイドドラッグ中の `Escape` ロールバック・`Delete`/`Backspace` 削除は `registerGuideDrag` 経由で
 *   `imageKeys.preDown()` に一元化する。
 */
export function GuidesOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const phase = useEditorStore((s) => s.phase);
  const guides = useImageStore((s) => s.guides);
  const selectedGuideId = useImageStore((s) => s.selectedGuideId);
  const activeSnapLines = useImageStore((s) => s.activeSnapLines);
  const view = useImageStore((s) => s.view);
  const compare = useImageStore((s) => s.compare);
  const crop = useImageStore((s) => s.crop);
  const freeTransform = useImageStore((s) => s.freeTransform);
  const perspective = useImageStore((s) => s.perspective);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const textEdit = useImageStore((s) => s.textEdit);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);
  const transformDraft = useImageStore((s) => s.transformDraft);
  const temporary = useImageStore((s) => s.temporary);
  const guidesVisible = useToolStore((s) => s.guidesVisible);
  const rulersVisible = useToolStore((s) => s.rulersVisible);
  const rulerUnit = useToolStore((s) => s.rulerUnit);
  const gridVisible = useToolStore((s) => s.gridVisible);
  const gridSize = useToolStore((s) => s.gridSize);
  const tool = useToolStore((s) => s.tool);

  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const layerRef = useRef<HTMLDivElement>(null);
  const dragCancelRef = useRef<(() => void) | null>(null);
  const panCleanupRef = useRef<(() => void) | null>(null);
  const [drag, setDrag] = useState<GuideDragState | null>(null);

  const shownTool = temporary ?? tool;
  const suppressed = compare !== null;
  const hasGuides = guidesVisible && !suppressed && guides.length > 0;
  const hasGrid = gridVisible && !suppressed;
  const hasSnapLines = !suppressed && activeSnapLines.length > 0;
  const anyVisible = hasGuides || hasGrid || hasSnapLines;

  const canInteractGuides =
    hasGuides &&
    shownTool === 'move' &&
    crop === null &&
    freeTransform === null &&
    perspective === null &&
    wbPick === null &&
    maskPaintMode === null &&
    textEdit === null &&
    !mlBusy &&
    transformDraft === null;

  useEffect(
    () => (anyVisible ? editorController()?.subscribe(redraw) : undefined),
    [openId, phase, anyVisible],
  );

  // ドラッグ中に操作不能状態へ遷移したら必ず開始位置へロールバックし、選択も解除する（他オーバーレイのスナップ線は消さない）
  useEffect(() => {
    if (!canInteractGuides) {
      dragCancelRef.current?.();
      if (useImageStore.getState().selectedGuideId !== null) {
        selectGuide(null);
      }
    }
  }, [canInteractGuides]);

  useEffect(
    () => () => {
      dragCancelRef.current?.();
      panCleanupRef.current?.();
      panCleanupRef.current = null;
    },
    [],
  );

  if (!anyVisible) return null;
  const controller = editorController();
  if (!controller) return null;

  const tr = controller.transform;
  const fullWidth = view?.fullWidth ?? controller.imageModel?.w ?? 0;
  const fullHeight = view?.fullHeight ?? controller.imageModel?.h ?? 0;
  const stageW = controller.stageSize.w;
  const stageH = controller.stageSize.h;

  const gridLines: { x1: number; y1: number; x2: number; y2: number }[] = [];
  if (
    hasGrid &&
    fullWidth > 0 &&
    fullHeight > 0 &&
    isGridDisplayable(gridSize, tr.zoom, stageW, stageH)
  ) {
    const imgBox = toScreen(tr, { x: 0, y: 0, w: fullWidth, h: fullHeight });
    const visX0 = stageW > 0 ? Math.max(0, Math.floor((0 - tr.ox) / tr.zoom)) : 0;
    const visX1 =
      stageW > 0 ? Math.min(fullWidth, Math.ceil((stageW - tr.ox) / tr.zoom)) : fullWidth;
    const visY0 = stageH > 0 ? Math.max(0, Math.floor((0 - tr.oy) / tr.zoom)) : 0;
    const visY1 =
      stageH > 0 ? Math.min(fullHeight, Math.ceil((stageH - tr.oy) / tr.zoom)) : fullHeight;
    const xCount = Math.floor((visX1 - visX0) / gridSize);
    const yCount = Math.floor((visY1 - visY0) / gridSize);
    if (xCount <= MAX_GRID_LINES_PER_AXIS) {
      const startX = Math.max(gridSize, Math.ceil(visX0 / gridSize) * gridSize);
      for (let gx = startX; gx < visX1; gx += gridSize) {
        const sx = tr.ox + gx * tr.zoom;
        gridLines.push({ x1: sx, y1: imgBox.y, x2: sx, y2: imgBox.y + imgBox.h });
      }
    }
    if (yCount <= MAX_GRID_LINES_PER_AXIS) {
      const startY = Math.max(gridSize, Math.ceil(visY0 / gridSize) * gridSize);
      for (let gy = startY; gy < visY1; gy += gridSize) {
        const sy = tr.oy + gy * tr.zoom;
        gridLines.push({ x1: imgBox.x, y1: sy, x2: imgBox.x + imgBox.w, y2: sy });
      }
    }
  }

  const startMiddlePan = (e: ReactPointerEvent<HTMLButtonElement>) => {
    panCleanupRef.current?.();
    const pointerId = e.pointerId;
    let lastX = e.clientX;
    let lastY = e.clientY;
    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      const ctrl = editorController();
      if (ctrl) ctrl.panBy(ev.clientX - lastX, ev.clientY - lastY);
      lastX = ev.clientX;
      lastY = ev.clientY;
    };
    const stop = (ev: Event) => {
      if ('pointerId' in ev && (ev as PointerEvent).pointerId !== pointerId) return;
      cleanupPan();
    };
    const cleanupPan = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', stop);
      window.removeEventListener('pointercancel', stop);
      window.removeEventListener('blur', stop);
      panCleanupRef.current = null;
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', stop);
    window.addEventListener('pointercancel', stop);
    window.addEventListener('blur', stop);
    panCleanupRef.current = cleanupPan;
  };

  const startGuideDrag = (e: ReactPointerEvent<HTMLButtonElement>, guide: EditorGuide) => {
    // 中ボタンはガイド上でもキャンバスパンを妨げない
    if (e.button === 1) {
      e.preventDefault();
      e.stopPropagation();
      startMiddlePan(e);
      return;
    }
    if (e.button !== 0 || !canInteractGuides) return;
    const hostEl = layerRef.current;
    if (!hostEl) return;
    e.preventDefault();
    e.stopPropagation();
    e.currentTarget.focus({ preventScroll: true });
    selectGuide(guide.id);
    dragCancelRef.current?.();

    const pointerId = e.pointerId;
    const initialPos = guide.pos;
    const startClientX = e.clientX;
    const startClientY = e.clientY;
    const hostRect = hostEl.getBoundingClientRect();
    const startImg = screenToImage(tr, e.clientX - hostRect.left, e.clientY - hostRect.top);
    const grabOffsetImg = initialPos - (guide.axis === 'x' ? startImg.x : startImg.y);
    const removeThreshold = rulersVisible ? RULER_SIZE : 4;
    let moved = false;

    const compute = (ev: {
      clientX: number;
      clientY: number;
      ctrlKey: boolean;
      metaKey: boolean;
    }): GuideDragState => {
      const ctrl = editorController();
      const tNow = ctrl?.transform ?? tr;
      const rect = hostEl.getBoundingClientRect();
      const sx = ev.clientX - rect.left;
      const sy = ev.clientY - rect.top;
      const overRuler = guide.axis === 'y' ? sy < removeThreshold : sx < removeThreshold;
      const imgPt = screenToImage(tNow, sx, sy);
      const rawPos = (guide.axis === 'x' ? imgPt.x : imgPt.y) + grabOffsetImg;

      if (overRuler) {
        clearActiveSnapLines();
        return {
          id: guide.id,
          axis: guide.axis,
          initialPos,
          currentPos: Math.round(rawPos),
          screenX: sx,
          screenY: sy,
          overRuler: true,
        };
      }

      const snapCtx = resolveActiveSnapContext({
        bypass: isSnapBypassed(ev),
        zoom: tNow.zoom,
        excludeGuideId: guide.id,
      });
      if (snapCtx) {
        const res = snapPoint({
          x: guide.axis === 'x' ? rawPos : imgPt.x,
          y: guide.axis === 'y' ? rawPos : imgPt.y,
          candidates: snapCtx.candidates,
          thresholdImagePx: snapCtx.thresholdImagePx,
          axes: guide.axis === 'x' ? { x: true, y: false } : { x: false, y: true },
        });
        const snapped = guide.axis === 'x' ? res.snappedX : res.snappedY;
        const nextPos = snapped ? (guide.axis === 'x' ? res.x : res.y) : Math.round(rawPos);
        setActiveSnapLines(res.lines);
        return {
          id: guide.id,
          axis: guide.axis,
          initialPos,
          currentPos: nextPos,
          screenX: sx,
          screenY: sy,
          overRuler: false,
        };
      }

      clearActiveSnapLines();
      return {
        id: guide.id,
        axis: guide.axis,
        initialPos,
        currentPos: Math.round(rawPos),
        screenX: sx,
        screenY: sy,
        overRuler: false,
      };
    };

    let unregisterKeyHook: (() => void) | null = null;

    const cleanup = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onCancel);
      window.removeEventListener('blur', onCancel);
      unregisterKeyHook?.();
      unregisterKeyHook = null;
      dragCancelRef.current = null;
    };

    const cancelDrag = () => {
      cleanup();
      setDrag(null);
      clearActiveSnapLines();
      if (moved) {
        moveGuide(guide.id, initialPos);
      }
    };

    const removeDrag = () => {
      cleanup();
      setDrag(null);
      clearActiveSnapLines();
      removeGuide(guide.id);
    };

    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (!moved) {
        if (
          Math.hypot(ev.clientX - startClientX, ev.clientY - startClientY) < GUIDE_DRAG_THRESHOLD_PX
        ) {
          return;
        }
        moved = true;
      }
      const next = compute(ev);
      setDrag(next);
      if (!next.overRuler) {
        moveGuide(guide.id, next.currentPos);
      }
    };

    const onUp = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (!moved) {
        // 3px 未満のクリックは選択・フォーカスのみ行い、移動も削除も行わない
        cleanup();
        setDrag(null);
        clearActiveSnapLines();
        return;
      }
      const next = compute(ev);
      cleanup();
      setDrag(null);
      clearActiveSnapLines();
      if (next.overRuler) {
        removeGuide(guide.id);
      } else {
        moveGuide(guide.id, next.currentPos);
      }
    };

    const onCancel = (ev: Event) => {
      if ('pointerId' in ev && (ev as PointerEvent).pointerId !== pointerId) return;
      cancelDrag();
    };

    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onCancel);
    window.addEventListener('blur', onCancel);
    unregisterKeyHook = registerGuideDrag({ cancel: cancelDrag, remove: removeDrag });
    dragCancelRef.current = cancelDrag;
  };

  const onGuideKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>, guide: EditorGuide) => {
    if (!canInteractGuides || isImeKey(e)) return;
    if (e.key === 'Delete' || e.key === 'Backspace') {
      e.preventDefault();
      e.stopPropagation();
      removeGuide(guide.id);
      return;
    }
    const step = e.shiftKey ? 10 : 1;
    if (guide.axis === 'x' && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
      e.preventDefault();
      e.stopPropagation();
      moveGuide(guide.id, guide.pos + (e.key === 'ArrowLeft' ? -step : step));
    } else if (guide.axis === 'y' && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
      e.preventDefault();
      e.stopPropagation();
      moveGuide(guide.id, guide.pos + (e.key === 'ArrowUp' ? -step : step));
    }
  };

  const dragBadgeText = drag
    ? drag.overRuler
      ? t.guides.dragToRemove
      : drag.axis === 'x'
        ? t.guides.dragReadoutX(formatGuideCoord(drag.currentPos, rulerUnit, fullWidth))
        : t.guides.dragReadoutY(formatGuideCoord(drag.currentPos, rulerUnit, fullHeight))
    : null;

  return (
    <>
      <div ref={layerRef} className={styles.guidesLayer} data-guides-overlay="true">
        {gridLines.length > 0 && (
          <svg className={styles.guidesSvg} aria-hidden="true">
            {gridLines.map((ln, idx) => (
              <line
                key={`g-${idx}`}
                className={styles.gridLine}
                data-grid-line="true"
                x1={ln.x1}
                y1={ln.y1}
                x2={ln.x2}
                y2={ln.y2}
              />
            ))}
          </svg>
        )}

        {hasGuides &&
          guides.map((g) => {
            const isDragging = drag?.id === g.id;
            const isRemoving = isDragging && drag.overRuler;
            const isSelected = selectedGuideId === g.id;
            const posPx = g.axis === 'x' ? tr.ox + g.pos * tr.zoom : tr.oy + g.pos * tr.zoom;
            const coordText = formatGuideCoord(
              g.pos,
              rulerUnit,
              g.axis === 'x' ? fullWidth : fullHeight,
            );
            const ariaLabel =
              g.axis === 'x'
                ? t.guides.verticalGuideLabel(coordText)
                : t.guides.horizontalGuideLabel(coordText);
            return (
              <button
                key={g.id}
                type="button"
                className={g.axis === 'x' ? styles.guideHitX : styles.guideHitY}
                data-guide-id={g.id}
                data-guide-axis={g.axis}
                data-interactive={canInteractGuides ? 'true' : undefined}
                data-selected={isSelected ? 'true' : undefined}
                data-dragging={isDragging ? 'true' : undefined}
                data-removing={isRemoving ? 'true' : undefined}
                data-key-owner="true"
                tabIndex={canInteractGuides ? 0 : -1}
                aria-label={ariaLabel}
                style={g.axis === 'x' ? { left: posPx } : { top: posPx }}
                onFocus={() => {
                  if (canInteractGuides) selectGuide(g.id);
                }}
                onPointerDown={(e) => startGuideDrag(e, g)}
                onKeyDown={(e) => onGuideKeyDown(e, g)}
              >
                <span
                  className={g.axis === 'x' ? styles.guideLineX : styles.guideLineY}
                  aria-hidden="true"
                />
              </button>
            );
          })}
      </div>

      {hasSnapLines && (
        <svg className={styles.snapLinesLayer} data-snap-lines-overlay="true" aria-hidden="true">
          {activeSnapLines.map((ln, idx) => {
            const dashed = ln.source === 'grid' || ln.source === 'guide';
            if (ln.axis === 'x') {
              const sx = tr.ox + ln.pos * tr.zoom;
              const y1 = tr.oy + ln.from * tr.zoom;
              const y2 = tr.oy + ln.to * tr.zoom;
              return (
                <line
                  key={`s-${idx}`}
                  className={dashed ? styles.snapLineDashed : styles.snapLine}
                  data-snap-line={ln.source}
                  data-snap-axis="x"
                  x1={sx}
                  y1={y1}
                  x2={sx}
                  y2={y2}
                />
              );
            }
            const sy = tr.oy + ln.pos * tr.zoom;
            const x1 = tr.ox + ln.from * tr.zoom;
            const x2 = tr.ox + ln.to * tr.zoom;
            return (
              <line
                key={`s-${idx}`}
                className={dashed ? styles.snapLineDashed : styles.snapLine}
                data-snap-line={ln.source}
                data-snap-axis="y"
                x1={x1}
                y1={sy}
                x2={x2}
                y2={sy}
              />
            );
          })}
        </svg>
      )}

      {drag && dragBadgeText && (
        <span
          className={styles.guideLiveBadge}
          data-guide-move-badge="true"
          data-removing={drag.overRuler ? 'true' : undefined}
          style={{
            left: Math.max(RULER_SIZE + 8, drag.screenX + 12),
            top: Math.max(RULER_SIZE + 8, drag.screenY + 12),
          }}
        >
          {dragBadgeText}
        </span>
      )}
    </>
  );
}
