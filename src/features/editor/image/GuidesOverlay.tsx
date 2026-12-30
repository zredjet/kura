import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useReducer,
  useRef,
  useState,
} from 'react';

import { ja } from '../../../i18n/ja';
import { isImeKey } from '../../../lib/ime';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import {
  clearActiveSnapLines,
  editorController,
  isSnapBypassed,
  moveGuide,
  removeGuide,
  resolveActiveSnapContext,
  setActiveSnapLines,
  useImageStore,
} from './imageStore';
import { RULER_SIZE } from './RulersOverlay';
import { type EditorGuide, formatGuideCoord, snapPoint } from './snap';
import { useToolStore } from './toolStore';
import { screenToImage, toScreen } from './viewMath';

const t = ja.editor;

const MAX_GRID_LINES_PER_AXIS = 400;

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
 * - グリッド（`gridVisible`）とライブスナップ補助線（`activeSnapLines`）は常に `pointer-events: none`。
 * - ユーザーガイド線は `guidesVisible` かつ `guides.length > 0` のとき描画し、移動ツール中かつ他モード非競合時のみ
 *   ポインタ／キーボード操作（ドラッグ移動・定規へ戻して削除・`Delete`/`Backspace` 削除・矢印微調整）を受け付ける。
 */
export function GuidesOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const guides = useImageStore((s) => s.guides);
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
  const dragCleanupRef = useRef<(() => void) | null>(null);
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
    [openId, anyVisible],
  );

  useEffect(() => {
    if (!canInteractGuides && dragCleanupRef.current) {
      dragCleanupRef.current();
      dragCleanupRef.current = null;
      setDrag(null);
      clearActiveSnapLines();
    }
  }, [canInteractGuides]);

  useEffect(
    () => () => {
      dragCleanupRef.current?.();
      dragCleanupRef.current = null;
      clearActiveSnapLines();
    },
    [],
  );

  if (!anyVisible) return null;
  const controller = editorController();
  if (!controller) return null;

  const tr = controller.transform;
  const fullWidth = view?.fullWidth ?? controller.imageModel?.w ?? 0;
  const fullHeight = view?.fullHeight ?? controller.imageModel?.h ?? 0;

  const gridLines: { x1: number; y1: number; x2: number; y2: number }[] = [];
  if (hasGrid && fullWidth > 0 && fullHeight > 0 && gridSize > 0 && gridSize * tr.zoom >= 4) {
    const imgBox = toScreen(tr, { x: 0, y: 0, w: fullWidth, h: fullHeight });
    const stageW = controller.stageSize.w;
    const stageH = controller.stageSize.h;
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

  const startGuideDrag = (e: ReactPointerEvent<HTMLButtonElement>, guide: EditorGuide) => {
    if (e.button !== 0 || !canInteractGuides) return;
    const hostEl = layerRef.current;
    if (!hostEl) return;
    e.preventDefault();
    e.stopPropagation();
    dragCleanupRef.current?.();
    const pointerId = e.pointerId;
    const initialPos = guide.pos;
    const removeThreshold = rulersVisible ? RULER_SIZE : 4;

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
      const rawPos = guide.axis === 'x' ? imgPt.x : imgPt.y;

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
          x: imgPt.x,
          y: imgPt.y,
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

    let latest = compute(e);
    setDrag(latest);

    const cleanup = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onCancel);
      window.removeEventListener('blur', onCancel);
      window.removeEventListener('keydown', onKeyDown, true);
      dragCleanupRef.current = null;
    };

    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      latest = compute(ev);
      setDrag(latest);
      if (!latest.overRuler) {
        moveGuide(guide.id, latest.currentPos);
      }
    };

    const onUp = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      latest = compute(ev);
      cleanup();
      setDrag(null);
      clearActiveSnapLines();
      if (latest.overRuler) {
        removeGuide(guide.id);
      } else {
        moveGuide(guide.id, latest.currentPos);
      }
    };

    const onCancel = (ev: Event) => {
      if ('pointerId' in ev && (ev as PointerEvent).pointerId !== pointerId) return;
      cleanup();
      setDrag(null);
      clearActiveSnapLines();
      moveGuide(guide.id, initialPos);
    };

    const onKeyDown = (ev: KeyboardEvent) => {
      if (isImeKey(ev)) return;
      if (ev.key === 'Delete' || ev.key === 'Backspace') {
        ev.preventDefault();
        ev.stopPropagation();
        cleanup();
        setDrag(null);
        clearActiveSnapLines();
        removeGuide(guide.id);
      } else if (ev.key === 'Escape') {
        ev.preventDefault();
        ev.stopPropagation();
        cleanup();
        setDrag(null);
        clearActiveSnapLines();
        moveGuide(guide.id, initialPos);
      }
    };

    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onCancel);
    window.addEventListener('blur', onCancel);
    window.addEventListener('keydown', onKeyDown, true);
    dragCleanupRef.current = cleanup;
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
    <div ref={layerRef} className={styles.guidesLayer} data-guides-overlay="true">
      {(gridLines.length > 0 || hasSnapLines) && (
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
          {hasSnapLines &&
            activeSnapLines.map((ln, idx) => {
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

      {hasGuides &&
        guides.map((g) => {
          const isDragging = drag?.id === g.id;
          const isRemoving = isDragging && drag.overRuler;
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
              data-dragging={isDragging ? 'true' : undefined}
              data-removing={isRemoving ? 'true' : undefined}
              data-key-owner="true"
              tabIndex={canInteractGuides ? 0 : -1}
              aria-label={ariaLabel}
              style={g.axis === 'x' ? { left: posPx } : { top: posPx }}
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
    </div>
  );
}
