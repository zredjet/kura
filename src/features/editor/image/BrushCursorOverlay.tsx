import { useEffect, useReducer } from 'react';

import { softBrushRadii } from '../../../lib/paint';
import styles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import { canUseEraser, editorController, targetPixelFormat, useImageStore } from './imageStore';
import { isM23SoftBrushTool, useToolStore } from './toolStore';
import { toScreen } from './viewMath';

/** 画面上でこの直径（CSS px）未満のブラシ輪郭はクロスヘアへフォールバックする（docs/design.md §3.1）。 */
export const BRUSH_CURSOR_MIN_PX = 6;

export interface BrushCursorProps {
  /** キャンバス面左上基準のポインタ位置（CSS px。面外は null）。 */
  pointer: { x: number; y: number } | null;
  /** パン（中ボタン・Space・手のひらドラッグ）中か。 */
  panning: boolean;
}

/**
 * 実寸ブラシ輪郭カーソルオーバーレイ（M23 段 5。docs/design.md §3.1）。
 *
 * - `pointer-events: none` の軽量 SVG に `size × zoom` の円／四角の 2 重輪郭
 *   （`--selection-stroke-dark` ＋ `--selection-stroke-light`）と、`hardness < 100` 時の
 *   内側核 `R_in × zoom` の破線を描く（エンジン `softBrushRadii` 共有）。
 * - 画面上 `6px` 未満はクロスヘアへフォールバックし、比較ホールド（`\`）・Space パン・ポインタ離脱時は非表示。
 */
export function BrushCursorOverlay({ pointer, panning }: BrushCursorProps) {
  const openId = useEditorStore((s) => s.openId);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const zoomStore = useImageStore((s) => s.zoom);
  const temporary = useImageStore((s) => s.temporary);
  const compare = useImageStore((s) => s.compare);
  const crop = useImageStore((s) => s.crop);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const drawing = useImageStore((s) => s.drawing);

  const tool = useToolStore((s) => s.tool);
  const shape = useToolStore((s) => s.shape);
  const size = useToolStore((s) => s.size);
  const selectBrushShape = useToolStore((s) => s.selectBrushShape);
  const selectBrushSize = useToolStore((s) => s.selectBrushSize);
  const eraserMode = useToolStore((s) => s.eraserMode);
  const softShape = useToolStore((s) => s.softShape);
  const softSize = useToolStore((s) => s.softSize);
  const softHardness = useToolStore((s) => s.softHardness);
  const softStabilizer = useToolStore((s) => s.softStabilizer);

  const [, redraw] = useReducer((n: number) => n + 1, 0);

  const hiddenByState =
    !pointer ||
    panning ||
    compare !== null ||
    crop !== null ||
    wbPick !== null ||
    temporary === 'hand' ||
    temporary === 'eyedropper';

  useEffect(
    () => (!hiddenByState ? editorController()?.subscribe(redraw) : undefined),
    [openId, hiddenByState],
  );

  if (hiddenByState) return null;

  const indexed = targetPixelFormat(view, selectedLayerId) === 'indexed8';
  const effectiveEraserMode = indexed ? 'pixel' : eraserMode;

  let brushShape: 'circle' | 'square';
  let brushSize: number;
  let hardness = 100;
  let isSoft = false;

  if (maskPaintMode !== null || tool === 'selectBrush') {
    brushShape = selectBrushShape;
    brushSize = selectBrushSize;
  } else if (tool === 'pen') {
    brushShape = shape;
    brushSize = size;
  } else if (tool === 'eraser') {
    if (!canUseEraser(view, selectedLayerId)) return null;
    if (effectiveEraserMode === 'pixel') {
      brushShape = shape;
      brushSize = size;
    } else {
      brushShape = softShape;
      brushSize = softSize;
      hardness = softHardness;
      isSoft = true;
    }
  } else if (isM23SoftBrushTool(tool, effectiveEraserMode)) {
    brushShape = softShape;
    brushSize = softSize;
    hardness = softHardness;
    isSoft = true;
  } else {
    return null;
  }

  const controller = editorController();
  const zoom = controller?.zoom ?? zoomStore;
  const diameter = brushSize * zoom;
  const px = pointer.x;
  const py = pointer.y;

  // Pulled String 手ぶれ補正のひもガイド（ドラッグ中のみ）
  let stringAnchor: { x: number; y: number } | null = null;
  if (drawing && isSoft && softStabilizer > 0 && controller?.softAnchor) {
    const [ax, ay] = controller.softAnchor;
    const scr = toScreen(controller.transform, { x: ax / 256, y: ay / 256, w: 0, h: 0 });
    stringAnchor = { x: scr.x, y: scr.y };
  }

  if (diameter < BRUSH_CURSOR_MIN_PX) {
    const arm = 7;
    return (
      <svg className={styles.brushCursorOverlay} data-brush-cursor="crosshair" aria-hidden="true">
        {stringAnchor && (
          <line
            x1={stringAnchor.x}
            y1={stringAnchor.y}
            x2={px}
            y2={py}
            stroke="var(--accent)"
            strokeWidth={1.4}
            strokeDasharray="3 3"
          />
        )}
        <g strokeLinecap="round">
          <line
            x1={px - arm}
            y1={py}
            x2={px + arm}
            y2={py}
            stroke="var(--selection-stroke-dark)"
            strokeWidth={3}
          />
          <line
            x1={px}
            y1={py - arm}
            x2={px}
            y2={py + arm}
            stroke="var(--selection-stroke-dark)"
            strokeWidth={3}
          />
          <line
            x1={px - arm}
            y1={py}
            x2={px + arm}
            y2={py}
            stroke="var(--selection-stroke-light)"
            strokeWidth={1.4}
          />
          <line
            x1={px}
            y1={py - arm}
            x2={px}
            y2={py + arm}
            stroke="var(--selection-stroke-light)"
            strokeWidth={1.4}
          />
        </g>
      </svg>
    );
  }

  const radii = isSoft
    ? softBrushRadii({ shape: brushShape, size: brushSize, hardness, spacing: 25 })
    : null;
  const rOut = radii ? (radii.rOut / 256) * zoom : diameter / 2;
  const rIn = isSoft && hardness < 100 && hardness > 0 && radii ? (radii.rIn / 256) * zoom : 0;
  const showInner = rIn >= 2;

  const renderShape = (r: number, dashed: boolean) => {
    const dash = dashed ? '3.5 3.5' : undefined;
    const darkW = dashed ? 2.2 : 2.6;
    const lightW = dashed ? 1.1 : 1.3;
    if (brushShape === 'square') {
      return (
        <g data-brush-core={dashed ? 'true' : undefined}>
          <rect
            x={px - r}
            y={py - r}
            width={r * 2}
            height={r * 2}
            fill="none"
            stroke="var(--selection-stroke-dark)"
            strokeWidth={darkW}
            strokeDasharray={dash}
          />
          <rect
            x={px - r}
            y={py - r}
            width={r * 2}
            height={r * 2}
            fill="none"
            stroke="var(--selection-stroke-light)"
            strokeWidth={lightW}
            strokeDasharray={dash}
          />
        </g>
      );
    }
    return (
      <g data-brush-core={dashed ? 'true' : undefined}>
        <circle
          cx={px}
          cy={py}
          r={r}
          fill="none"
          stroke="var(--selection-stroke-dark)"
          strokeWidth={darkW}
          strokeDasharray={dash}
        />
        <circle
          cx={px}
          cy={py}
          r={r}
          fill="none"
          stroke="var(--selection-stroke-light)"
          strokeWidth={lightW}
          strokeDasharray={dash}
        />
      </g>
    );
  };

  return (
    <svg
      className={styles.brushCursorOverlay}
      data-brush-cursor="ring"
      data-brush-shape={brushShape}
      data-brush-diameter={diameter.toFixed(1)}
      aria-hidden="true"
    >
      {stringAnchor && (
        <line
          x1={stringAnchor.x}
          y1={stringAnchor.y}
          x2={px}
          y2={py}
          stroke="var(--accent)"
          strokeWidth={1.4}
          strokeDasharray="3 3"
        />
      )}
      {renderShape(rOut, false)}
      {showInner && renderShape(rIn, true)}
    </svg>
  );
}
