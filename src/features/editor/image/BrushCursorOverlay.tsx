import { useEffect, useReducer } from 'react';

import { softBrushRadii } from '../../../lib/paint';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import {
  activeRetouchAnchor,
  canUseEraser,
  editorController,
  targetPixelFormat,
  useImageStore,
} from './imageStore';
import { isM23SoftBrushTool, useToolStore } from './toolStore';
import { screenToImage, toScreen } from './viewMath';

/** 画面上でこの直径（CSS px）未満のブラシ輪郭はクロスヘアへフォールバックする（docs/design.md §3.1）。 */
export const BRUSH_CURSOR_MIN_PX = 6;

export interface BrushCursorProps {
  /** キャンバス面左上基準のポインタ位置（CSS px。面外は null）。 */
  pointer: { x: number; y: number } | null;
  /** パン（中ボタン・Space・手のひらドラッグ）中か。 */
  panning: boolean;
}

/** 2 重輪郭クロスヘア（`--selection-stroke-dark` ＋ `--selection-stroke-light`）。 */
function DualCrosshair({
  cx,
  cy,
  arm,
  ring = false,
}: {
  cx: number;
  cy: number;
  arm: number;
  ring?: boolean;
}) {
  return (
    <g strokeLinecap="round">
      {ring && (
        <>
          <circle
            cx={cx}
            cy={cy}
            r={9}
            fill="none"
            stroke="var(--selection-stroke-dark)"
            strokeWidth={2.8}
          />
          <circle cx={cx} cy={cy} r={9} fill="none" stroke="var(--accent)" strokeWidth={1.4} />
        </>
      )}
      <line
        x1={cx - arm}
        y1={cy}
        x2={cx + arm}
        y2={cy}
        stroke="var(--selection-stroke-dark)"
        strokeWidth={3}
      />
      <line
        x1={cx}
        y1={cy - arm}
        x2={cx}
        y2={cy + arm}
        stroke="var(--selection-stroke-dark)"
        strokeWidth={3}
      />
      <line
        x1={cx - arm}
        y1={cy}
        x2={cx + arm}
        y2={cy}
        stroke="var(--selection-stroke-light)"
        strokeWidth={1.4}
      />
      <line
        x1={cx}
        y1={cy - arm}
        x2={cx}
        y2={cy + arm}
        stroke="var(--selection-stroke-light)"
        strokeWidth={1.4}
      />
    </g>
  );
}

/**
 * 実寸ブラシ輪郭・ソース十字 `+` ライブ追従オーバーレイ（M23 段 5・段 6。docs/design.md §3.1）。
 *
 * - `pointer-events: none` の軽量 SVG に `size × zoom` の円／四角の 2 重輪郭
 *   （`--selection-stroke-dark` ＋ `--selection-stroke-light`）と、`hardness < 100` 時の
 *   内側核 `R_in × zoom` の破線を描く（エンジン `softBrushRadii` 共有）。
 * - 画面上 `6px` 未満はクロスヘアへフォールバックし、比較ホールド（`\`）・Space パン・切り抜き時は非表示。
 * - コピースタンプ／修復ブラシ時は指定済みコピー元へ 2 重輪郭のソース十字 `+` を重ね、
 *   ドラッグ中（および `aligned` 確定後のホバー中）は `delta` 連動でリアルタイム追従させる。
 * - `⌥` 押下中のソース指定モード時はポインタ側をソース指定十字へ切り替える。
 */
export function BrushCursorOverlay({ pointer, panning }: BrushCursorProps) {
  const openId = useEditorStore((s) => s.openId);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const zoomStore = useImageStore((s) => s.zoom);
  const temporary = useImageStore((s) => s.temporary);
  const sourcePickMode = useImageStore((s) => s.sourcePickMode);
  const compare = useImageStore((s) => s.compare);
  const crop = useImageStore((s) => s.crop);
  const freeTransform = useImageStore((s) => s.freeTransform);
  const perspective = useImageStore((s) => s.perspective);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const drawing = useImageStore((s) => s.drawing);
  const retouchStreaming = useImageStore((s) => s.retouchStreaming);
  const liquifyStreaming = useImageStore((s) => s.liquifyStreaming);
  const cloneSource = useImageStore((s) => s.cloneSource);
  const healSource = useImageStore((s) => s.healSource);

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
  const cloneAligned = useToolStore((s) => s.cloneAligned);
  const liquifySize = useToolStore((s) => s.liquifySize);
  const liquifyHardness = useToolStore((s) => s.liquifyHardness);

  const [, redraw] = useReducer((n: number) => n + 1, 0);

  const hiddenByGlobalMode =
    panning ||
    compare !== null ||
    crop !== null ||
    freeTransform !== null ||
    perspective !== null ||
    wbPick !== null ||
    temporary === 'hand' ||
    temporary === 'eyedropper';

  const activeSource =
    maskPaintMode === null && !hiddenByGlobalMode
      ? tool === 'cloneStamp'
        ? cloneSource
        : tool === 'healBrush'
          ? healSource
          : null
      : null;

  const active = !hiddenByGlobalMode && (pointer !== null || activeSource !== null);

  const phase = useEditorStore((s) => s.phase);
  useEffect(
    () => (active ? editorController()?.subscribe(redraw) : undefined),
    [openId, phase, active],
  );

  if (!active) return null;

  const controller = editorController();
  const indexed = targetPixelFormat(view, selectedLayerId) === 'indexed8';
  const effectiveEraserMode = indexed ? 'pixel' : eraserMode;
  const isDrawingAny = drawing || retouchStreaming || liquifyStreaming;
  const currentAnchor = controller?.softAnchor ?? activeRetouchAnchor();

  // ソース十字 `+` 座標（画像 px → 画面 CSS px）
  let sourceMark: { x: number; y: number; imgX: number; imgY: number } | null = null;
  if (activeSource && controller) {
    let imgX = activeSource.point[0] / 256;
    let imgY = activeSource.point[1] / 256;
    const useDelta =
      activeSource.delta !== null &&
      (isDrawingAny || (tool === 'cloneStamp' && cloneAligned && pointer !== null));
    if (useDelta && activeSource.delta) {
      if (isDrawingAny && currentAnchor) {
        imgX = (currentAnchor[0] + activeSource.delta[0]) / 256;
        imgY = (currentAnchor[1] + activeSource.delta[1]) / 256;
      } else if (pointer) {
        const ptImg = screenToImage(controller.transform, pointer.x, pointer.y);
        imgX = ptImg.x + activeSource.delta[0] / 256;
        imgY = ptImg.y + activeSource.delta[1] / 256;
      }
    }
    const scr = toScreen(controller.transform, { x: imgX, y: imgY, w: 0, h: 0 });
    sourceMark = { x: scr.x, y: scr.y, imgX, imgY };
  }

  let brushShape: 'circle' | 'square' = 'circle';
  let brushSize = 0;
  let hardness = 100;
  let isSoft = false;
  let showPointerBrush = false;

  if (pointer !== null) {
    if (sourcePickMode && (tool === 'cloneStamp' || tool === 'healBrush')) {
      showPointerBrush = true;
    } else if (maskPaintMode !== null || tool === 'selectBrush') {
      brushShape = selectBrushShape;
      brushSize = selectBrushSize;
      showPointerBrush = true;
    } else if (tool === 'pen') {
      brushShape = shape;
      brushSize = size;
      showPointerBrush = true;
    } else if (tool === 'eraser') {
      if (canUseEraser(view, selectedLayerId)) {
        if (effectiveEraserMode === 'pixel') {
          brushShape = shape;
          brushSize = size;
        } else {
          brushShape = softShape;
          brushSize = softSize;
          hardness = softHardness;
          isSoft = true;
        }
        showPointerBrush = true;
      }
    } else if (tool === 'liquify') {
      brushShape = 'circle';
      brushSize = liquifySize;
      hardness = liquifyHardness;
      isSoft = true;
      showPointerBrush = true;
    } else if (isM23SoftBrushTool(tool, effectiveEraserMode)) {
      brushShape = softShape;
      brushSize = softSize;
      hardness = softHardness;
      isSoft = true;
      showPointerBrush = true;
    }
  }

  if (!showPointerBrush && !sourceMark) return null;

  const zoom = controller?.zoom ?? zoomStore;
  const diameter = brushSize * zoom;
  const px = pointer?.x ?? 0;
  const py = pointer?.y ?? 0;
  const isSourcePickCursor =
    showPointerBrush && sourcePickMode && (tool === 'cloneStamp' || tool === 'healBrush');

  // Pulled String 手ぶれ補正のひもガイド（ドラッグ中のみ）
  let stringAnchor: { x: number; y: number } | null = null;
  if (
    showPointerBrush &&
    !isSourcePickCursor &&
    tool !== 'liquify' &&
    isDrawingAny &&
    isSoft &&
    softStabilizer > 0 &&
    currentAnchor &&
    controller
  ) {
    const [ax, ay] = currentAnchor;
    const scr = toScreen(controller.transform, { x: ax / 256, y: ay / 256, w: 0, h: 0 });
    stringAnchor = { x: scr.x, y: scr.y };
  }

  const cursorKind = !showPointerBrush
    ? 'source-only'
    : isSourcePickCursor
      ? 'source-pick'
      : diameter < BRUSH_CURSOR_MIN_PX
        ? 'crosshair'
        : 'ring';

  const radii =
    showPointerBrush && !isSourcePickCursor && isSoft && diameter >= BRUSH_CURSOR_MIN_PX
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
      data-brush-cursor={cursorKind}
      data-brush-shape={cursorKind === 'ring' ? brushShape : undefined}
      data-brush-diameter={cursorKind === 'ring' ? diameter.toFixed(1) : undefined}
      aria-hidden="true"
    >
      {sourceMark && (
        <g
          data-source-crosshair="true"
          data-source-x={Math.round(sourceMark.imgX)}
          data-source-y={Math.round(sourceMark.imgY)}
        >
          <DualCrosshair cx={sourceMark.x} cy={sourceMark.y} arm={12} ring />
        </g>
      )}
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
      {cursorKind === 'source-pick' && <DualCrosshair cx={px} cy={py} arm={11} ring />}
      {cursorKind === 'crosshair' && <DualCrosshair cx={px} cy={py} arm={7} />}
      {cursorKind === 'ring' && (
        <>
          {renderShape(rOut, false)}
          {showInner && renderShape(rIn, true)}
        </>
      )}
    </svg>
  );
}
