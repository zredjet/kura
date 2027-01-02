import { type PointerEvent, useEffect, useReducer, useRef } from 'react';

import { editor } from '../../../i18n/ja/editor';
import { formatCount } from '../../../lib/format';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import {
  cancelLayerShapePreview,
  cancelShapeHandleDrag,
  clearActiveSnapLines,
  commitLayerShape,
  editorController,
  isMultiFrameImage,
  isSnapBypassed,
  previewLayerShape,
  resolveActiveSnapContext,
  selectGuide,
  setActiveSnapLines,
  setEditorPointer,
  setShapeHandleDraft,
  useImageStore,
} from './imageStore';
import {
  dragTransformResize,
  findLayer,
  hasVectorCanvasTransform,
  isEffectivelyLocked,
  TRANSFORM_HANDLES,
  type TransformHandle,
} from './layerTransform';
import {
  cloneShapeRenderParams,
  computeCreateBox,
  isBoxShapeKind,
  isLineShapeKind,
  parseShapeRenderParams,
  sameShapeRenderParams,
  SHAPE_COORD_MAX,
  SHAPE_STAR_RATIO_MAX,
  SHAPE_STAR_RATIO_MIN,
  shapeCanvasAnchor,
  type ShapeRenderParams,
  shapeToolToKind,
  snapAngle45,
  starInnerHandleLocal,
} from './shapeParams';
import {
  collectSnapLinesForPoint,
  collectSnapLinesForRect,
  snapPoint,
  snapRect,
  snapResizeRect,
} from './snap';
import { isShapeTool, useToolStore } from './toolStore';
import { RULER_SIZE } from './RulersOverlay';
import { type Rect, screenToImage, toScreen } from './viewMath';

const t = editor;

/** 上部ツールバー（.top: y = 12..48px）＋上側バッジ高さを避けるしきい値（px）。 */
const BADGE_TOP_CLEARANCE = 72;
/** 下側反転時でも上部バー（48px）の下に収める最小 top（px）。 */
const BADGE_BELOW_MIN_TOP = 56;
/** バッジ左右はみ出し防止の水平余白（px）。 */
const BADGE_EDGE_MARGIN = 48;
/** 図形とバッジの縦オフセット（px）。 */
const BADGE_GAP = 12;

/**
 * 図形作成プレビューの寸法バッジ位置を計算する。
 * 上側配置が `.top` ツールバー（`< 72px`）へ掛かる場合は図形の下側（`below: true`）へ反転し、
 * 水平方向はステージ幅の左右余白内に収めてクリッピングを防ぐ。
 */
export function computePreviewBadgePosition(
  anchorX: number,
  topY: number,
  bottomY: number,
  stageWidth: number,
  stageHeight: number,
  rulersVisible = false,
): { left: number; top: number; below: boolean } {
  const rulerOffset = rulersVisible ? RULER_SIZE : 0;
  const topClearance = BADGE_TOP_CLEARANCE + rulerOffset;
  const belowMinTop = BADGE_BELOW_MIN_TOP + rulerOffset;
  const margin = stageWidth > 0 ? Math.min(BADGE_EDGE_MARGIN, stageWidth / 2) : BADGE_EDGE_MARGIN;
  const clampedLeft =
    stageWidth > 0
      ? Math.min(stageWidth - margin, Math.max(margin, anchorX))
      : Math.max(margin, anchorX);
  const aboveTop = topY - BADGE_GAP;
  if (aboveTop < topClearance) {
    const rawBelow = Math.max(belowMinTop, bottomY + BADGE_GAP);
    const clampedBelow =
      stageHeight > 0 ? Math.min(Math.max(belowMinTop, stageHeight - 32), rawBelow) : rawBelow;
    return { left: Math.round(clampedLeft), top: Math.round(clampedBelow), below: true };
  }
  const clampedAbove =
    stageHeight > 0 ? Math.min(Math.max(topClearance, stageHeight - 8), aboveTop) : aboveTop;
  return { left: Math.round(clampedLeft), top: Math.round(clampedAbove), below: false };
}

type ShapeHandleKind = 'move' | TransformHandle | 'radius' | 'innerRatio' | 'p1' | 'p2';

interface ShapeGrab {
  pointerId: number;
  layerId: number;
  kind: ShapeHandleKind;
  startParams: ShapeRenderParams;
  startAnchor: { x: number; y: number };
  startBox: Rect;
  startX: number;
  startY: number;
  lastParams: ShapeRenderParams;
  lastAnchorDelta: { x: number; y: number };
}

function clampCoord(v: number): number {
  const r = Math.min(SHAPE_COORD_MAX, Math.max(-SHAPE_COORD_MAX, Math.round(v * 100) / 100));
  return r === 0 ? 0 : r;
}

function polygonPointsAttr(
  cx: number,
  cy: number,
  rx: number,
  ry: number,
  sides: number,
  rotationDeg: number,
): string {
  const pts: string[] = [];
  for (let i = 0; i < sides; i++) {
    const rad = ((-90 + rotationDeg + (360 * i) / sides) * Math.PI) / 180;
    pts.push(`${cx + rx * Math.cos(rad)},${cy + ry * Math.sin(rad)}`);
  }
  return pts.join(' ');
}

function starPointsAttr(
  cx: number,
  cy: number,
  rx: number,
  ry: number,
  points: number,
  innerRatio: number,
  rotationDeg: number,
): string {
  const total = points * 2;
  const pts: string[] = [];
  for (let i = 0; i < total; i++) {
    const rad = ((-90 + rotationDeg + (180 * i) / points) * Math.PI) / 180;
    const scale = i % 2 === 0 ? 1 : innerRatio;
    pts.push(`${cx + rx * scale * Math.cos(rad)},${cy + ry * scale * Math.sin(rad)}`);
  }
  return pts.join(' ');
}

/**
 * 図形 7 種ツール（`U` / `⇧U`）のキャンバス上ドラッグ作成プレビュー＆選択中図形ハンドルオーバーレイ（M25 段 6）。
 *
 * - `shapeCreateDraft !== null` の間はドラッグ中の 7 種図形シルエットと寸法 HUD を重ねる。
 * - 既存の非ロックかつ `!hasDownstreamTransform` な図形レイヤー（`kind !== 'path'`）選択中は、
 *   `effectsPad` を除いた本体座標へ 8 方向リサイズハンドル・角丸半径ハンドル（`roundedRect`）・
 *   内径比ハンドル（`star`）・始終点ハンドル（`line`/`arrow`）を重ね、`updateShapeLayer(preview → step)` で
 *   0px ドリフト 1 Undo 編集する。`Escape` / `pointercancel` / `blur` / アンマウント時は即座にロールバックする。
 */
export function ShapeOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const doc = useEditorStore((s) => s.doc);
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const shapeCreateDraft = useImageStore((s) => s.shapeCreateDraft);
  const shapeHandleDraft = useImageStore((s) => s.shapeHandleDraft);
  const temporary = useImageStore((s) => s.temporary);
  const compare = useImageStore((s) => s.compare);
  const crop = useImageStore((s) => s.crop);
  const freeTransform = useImageStore((s) => s.freeTransform);
  const perspective = useImageStore((s) => s.perspective);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const textEdit = useImageStore((s) => s.textEdit);
  const tool = useToolStore((s) => s.tool);
  const rulersVisible = useToolStore((s) => s.rulersVisible);
  const shapeCornerRadius = useToolStore((s) => s.shapeCornerRadius);
  const shapePolygonSides = useToolStore((s) => s.shapePolygonSides);
  const shapeStarPoints = useToolStore((s) => s.shapeStarPoints);
  const shapeStarInnerRatio = useToolStore((s) => s.shapeStarInnerRatio);
  const shapeRotationDeg = useToolStore((s) => s.shapeRotationDeg);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const grabRef = useRef<ShapeGrab | null>(null);
  const blurCleanupRef = useRef<(() => void) | null>(null);
  const layerRef = useRef<HTMLDivElement>(null);

  const multiFrame = isMultiFrameImage(view, source);
  const visible =
    isShapeTool(tool) &&
    temporary === null &&
    !multiFrame &&
    compare === null &&
    crop === null &&
    freeTransform === null &&
    perspective === null &&
    wbPick === null &&
    maskPaintMode === null &&
    textEdit === null;

  useEffect(() => (visible ? editorController()?.subscribe(redraw) : undefined), [openId, visible]);

  const detachBlur = () => {
    blurCleanupRef.current?.();
    blurCleanupRef.current = null;
  };

  useEffect(() => {
    if (shapeHandleDraft === null && grabRef.current !== null) {
      grabRef.current = null;
      detachBlur();
      clearActiveSnapLines();
    }
  }, [shapeHandleDraft]);

  useEffect(() => {
    if (!visible && grabRef.current !== null) {
      grabRef.current = null;
      detachBlur();
      cancelShapeHandleDrag();
      clearActiveSnapLines();
    }
  }, [visible]);

  useEffect(
    () => () => {
      if (grabRef.current !== null) {
        grabRef.current = null;
        detachBlur();
        cancelShapeHandleDrag();
        clearActiveSnapLines();
      }
    },
    [],
  );

  if (!visible) return null;
  const controller = editorController();
  if (!controller) return null;
  const tr = controller.transform;

  // 1. ドラッグ新規作成プレビュー
  if (shapeCreateDraft !== null) {
    const { w: stageW, h: stageH } = controller.stageSize;
    const kind = shapeToolToKind(shapeCreateDraft.tool);
    if (kind === 'line' || kind === 'arrow') {
      const end = shapeCreateDraft.shift
        ? snapAngle45(
            shapeCreateDraft.startX,
            shapeCreateDraft.startY,
            shapeCreateDraft.curX,
            shapeCreateDraft.curY,
          )
        : { x: shapeCreateDraft.curX, y: shapeCreateDraft.curY };
      const p1 = toScreen(tr, {
        x: shapeCreateDraft.startX,
        y: shapeCreateDraft.startY,
        w: 0,
        h: 0,
      });
      const p2 = toScreen(tr, { x: end.x, y: end.y, w: 0, h: 0 });
      const len = Math.round(
        Math.hypot(end.x - shapeCreateDraft.startX, end.y - shapeCreateDraft.startY),
      );
      const badge = computePreviewBadgePosition(
        (p1.x + p2.x) / 2,
        Math.min(p1.y, p2.y),
        Math.max(p1.y, p2.y),
        stageW,
        stageH,
        rulersVisible,
      );
      return (
        <div
          ref={layerRef}
          className={styles.vectorOverlay}
          data-shape-create-preview="true"
          aria-hidden="true"
        >
          <svg className={styles.vectorSvg}>
            <line
              x1={p1.x}
              y1={p1.y}
              x2={p2.x}
              y2={p2.y}
              stroke="var(--accent)"
              strokeWidth={1.5}
              strokeDasharray="4 3"
            />
          </svg>
          <span
            className={
              badge.below ? `${styles.ftLiveBadge} ${styles.ftLiveBadgeBelow}` : styles.ftLiveBadge
            }
            data-shape-create-badge={badge.below ? 'below' : 'above'}
            style={{ left: badge.left, top: badge.top }}
          >
            {formatCount(len)} px
          </span>
        </div>
      );
    }

    const boxImg = computeCreateBox(
      shapeCreateDraft.startX,
      shapeCreateDraft.startY,
      shapeCreateDraft.curX,
      shapeCreateDraft.curY,
      shapeCreateDraft.shift,
      shapeCreateDraft.alt,
    );
    const box = toScreen(tr, boxImg);
    const rx = Math.min(shapeCornerRadius * tr.zoom, box.w / 2, box.h / 2);
    const badge = computePreviewBadgePosition(
      box.x + box.w / 2,
      box.y,
      box.y + box.h,
      stageW,
      stageH,
      rulersVisible,
    );
    return (
      <div
        ref={layerRef}
        className={styles.vectorOverlay}
        data-shape-create-preview="true"
        aria-hidden="true"
      >
        <svg className={styles.vectorSvg}>
          {kind === 'rect' && (
            <rect
              x={box.x}
              y={box.y}
              width={box.w}
              height={box.h}
              fill="none"
              stroke="var(--accent)"
              strokeWidth={1.5}
              strokeDasharray="4 3"
            />
          )}
          {kind === 'roundedRect' && (
            <rect
              x={box.x}
              y={box.y}
              width={box.w}
              height={box.h}
              rx={rx}
              ry={rx}
              fill="none"
              stroke="var(--accent)"
              strokeWidth={1.5}
              strokeDasharray="4 3"
            />
          )}
          {kind === 'ellipse' && (
            <ellipse
              cx={box.x + box.w / 2}
              cy={box.y + box.h / 2}
              rx={box.w / 2}
              ry={box.h / 2}
              fill="none"
              stroke="var(--accent)"
              strokeWidth={1.5}
              strokeDasharray="4 3"
            />
          )}
          {kind === 'polygon' && (
            <polygon
              points={polygonPointsAttr(
                box.x + box.w / 2,
                box.y + box.h / 2,
                box.w / 2,
                box.h / 2,
                shapePolygonSides,
                shapeRotationDeg,
              )}
              fill="none"
              stroke="var(--accent)"
              strokeWidth={1.5}
              strokeDasharray="4 3"
            />
          )}
          {kind === 'star' && (
            <polygon
              points={starPointsAttr(
                box.x + box.w / 2,
                box.y + box.h / 2,
                box.w / 2,
                box.h / 2,
                shapeStarPoints,
                shapeStarInnerRatio,
                shapeRotationDeg,
              )}
              fill="none"
              stroke="var(--accent)"
              strokeWidth={1.5}
              strokeDasharray="4 3"
            />
          )}
        </svg>
        <span
          className={
            badge.below ? `${styles.ftLiveBadge} ${styles.ftLiveBadgeBelow}` : styles.ftLiveBadge
          }
          data-shape-create-badge={badge.below ? 'below' : 'above'}
          style={{ left: badge.left, top: badge.top }}
        >
          {formatCount(boxImg.w)} × {formatCount(boxImg.h)}
        </span>
      </div>
    );
  }

  // 2. 選択中の既存図形レイヤーのハンドル編集
  const layers = view?.layers;
  const layer = findLayer(layers, selectedLayerId);
  if (!layer || layer.kind !== 'shape' || layer.shapeNode == null) return null;
  if (hasVectorCanvasTransform(layers, layer)) return null;
  if (layers && isEffectivelyLocked(layers, layer)) return null;

  const activeDraft =
    shapeHandleDraft && shapeHandleDraft.layerId === layer.id ? shapeHandleDraft : null;
  const params = activeDraft
    ? activeDraft.params
    : parseShapeRenderParams(doc.nodes[layer.shapeNode]?.params);
  if (params.shape.kind === 'path') return null;

  const baseAnchor = shapeCanvasAnchor(layers, layer);
  // プレビュー応答で view.layers 側の layer.offset が更新済みでも二重加算にならないよう、ドラッグ中は startAnchor 基準にする（C1）
  const anchor = activeDraft
    ? {
        x: activeDraft.startAnchor.x + activeDraft.anchorDelta.x,
        y: activeDraft.startAnchor.y + activeDraft.anchorDelta.y,
      }
    : baseAnchor;

  const localScreen = (e: { clientX: number; clientY: number }) => {
    const r = layerRef.current?.getBoundingClientRect();
    return { x: e.clientX - (r?.left ?? 0), y: e.clientY - (r?.top ?? 0) };
  };

  const localImage = (e: { clientX: number; clientY: number }) => {
    const s = localScreen(e);
    return screenToImage(tr, s.x, s.y);
  };

  const startHandleDrag = (e: PointerEvent<Element>, kind: ShapeHandleKind) => {
    if (e.button !== 0) return;
    selectGuide(null);
    e.preventDefault();
    e.stopPropagation();
    layerRef.current?.closest<HTMLElement>('[data-editor-stage]')?.focus({ preventScroll: true });
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // jsdom 等では無視
    }
    const p = localImage(e);
    const startParams = cloneShapeRenderParams(params);
    const startBox: Rect = isBoxShapeKind(startParams.shape)
      ? {
          x: baseAnchor.x,
          y: baseAnchor.y,
          w: startParams.shape.width,
          h: startParams.shape.height,
        }
      : { x: baseAnchor.x, y: baseAnchor.y, w: 1, h: 1 };
    grabRef.current = {
      pointerId: e.pointerId,
      layerId: layer.id,
      kind,
      startParams,
      startAnchor: { ...baseAnchor },
      startBox,
      startX: p.x,
      startY: p.y,
      lastParams: startParams,
      lastAnchorDelta: { x: 0, y: 0 },
    };
    setShapeHandleDraft({
      layerId: layer.id,
      startAnchor: { ...baseAnchor },
      params: startParams,
      anchorDelta: { x: 0, y: 0 },
    });
    detachBlur();
    const onBlur = () => {
      if (grabRef.current !== null) {
        grabRef.current = null;
        detachBlur();
        cancelShapeHandleDrag();
        clearActiveSnapLines();
      }
    };
    window.addEventListener('blur', onBlur);
    blurCleanupRef.current = () => window.removeEventListener('blur', onBlur);
  };

  const onPointerMove = (e: PointerEvent<Element>) => {
    const g = grabRef.current;
    if (!g || g.pointerId !== e.pointerId) return;
    if (useImageStore.getState().shapeHandleDraft === null) {
      grabRef.current = null;
      detachBlur();
      return;
    }
    const s = localScreen(e);
    const pt = controller.imagePoint(s.x, s.y);
    setEditorPointer(pt && controller.contains(pt) ? pt : null);

    const p = localImage(e);
    const dx = p.x - g.startX;
    const dy = p.y - g.startY;
    const nextParams = cloneShapeRenderParams(g.startParams);
    let nextDelta = { x: 0, y: 0 };
    const snapCtx = resolveActiveSnapContext({
      bypass: isSnapBypassed(e),
      zoom: tr.zoom,
      excludeLayerId: g.layerId,
    });

    if (g.kind === 'move') {
      const rawDx = Math.round(dx);
      const rawDy = Math.round(dy);
      if (snapCtx) {
        let baseMoveRect: Rect;
        if (isBoxShapeKind(g.startParams.shape)) {
          baseMoveRect = {
            x: g.startBox.x + rawDx,
            y: g.startBox.y + rawDy,
            w: g.startBox.w,
            h: g.startBox.h,
          };
        } else if (isLineShapeKind(g.startParams.shape)) {
          const x1 = g.startAnchor.x + g.startParams.shape.x1 + rawDx;
          const y1 = g.startAnchor.y + g.startParams.shape.y1 + rawDy;
          const x2 = g.startAnchor.x + g.startParams.shape.x2 + rawDx;
          const y2 = g.startAnchor.y + g.startParams.shape.y2 + rawDy;
          baseMoveRect = {
            x: Math.min(x1, x2),
            y: Math.min(y1, y2),
            w: Math.abs(x2 - x1),
            h: Math.abs(y2 - y1),
          };
        } else {
          baseMoveRect = { x: g.startAnchor.x + rawDx, y: g.startAnchor.y + rawDy, w: 0, h: 0 };
        }
        const res = snapRect({
          rect: baseMoveRect,
          candidates: snapCtx.candidates,
          thresholdImagePx: snapCtx.thresholdImagePx,
        });
        nextDelta = { x: Math.round(rawDx + res.dx), y: Math.round(rawDy + res.dy) };
        const finalRect: Rect = {
          ...baseMoveRect,
          x: baseMoveRect.x + (nextDelta.x - rawDx),
          y: baseMoveRect.y + (nextDelta.y - rawDy),
        };
        setActiveSnapLines(
          collectSnapLinesForRect(finalRect, snapCtx.candidates, {
            x: res.snappedX,
            y: res.snappedY,
          }),
        );
      } else {
        nextDelta = { x: rawDx, y: rawDy };
        clearActiveSnapLines();
      }
    } else if (g.kind === 'radius' && nextParams.shape.kind === 'roundedRect') {
      clearActiveSnapLines();
      const localX = p.x - g.startAnchor.x;
      const maxR = Math.floor(Math.min(nextParams.shape.width, nextParams.shape.height) / 2);
      nextParams.shape.radius = Math.min(maxR, Math.max(0, Math.round(localX)));
    } else if (g.kind === 'innerRatio' && nextParams.shape.kind === 'star') {
      clearActiveSnapLines();
      const cx = nextParams.shape.width * 0.5;
      const cy = nextParams.shape.height * 0.5;
      const nx = cx > 0 ? (p.x - g.startAnchor.x - cx) / cx : 0;
      const ny = cy > 0 ? (p.y - g.startAnchor.y - cy) / cy : 0;
      const rawRatio = Math.hypot(nx, ny);
      nextParams.shape.innerRatio =
        Math.round(Math.min(SHAPE_STAR_RATIO_MAX, Math.max(SHAPE_STAR_RATIO_MIN, rawRatio)) * 100) /
        100;
    } else if ((g.kind === 'p1' || g.kind === 'p2') && isLineShapeKind(nextParams.shape)) {
      let targetCanvasX = p.x;
      let targetCanvasY = p.y;
      let snappedX = false;
      let snappedY = false;
      if (!e.shiftKey && snapCtx) {
        const res = snapPoint({
          x: p.x,
          y: p.y,
          candidates: snapCtx.candidates,
          thresholdImagePx: snapCtx.thresholdImagePx,
        });
        targetCanvasX = res.x;
        targetCanvasY = res.y;
        snappedX = res.snappedX;
        snappedY = res.snappedY;
      } else {
        clearActiveSnapLines();
      }
      const targetLocalX = targetCanvasX - g.startAnchor.x;
      const targetLocalY = targetCanvasY - g.startAnchor.y;
      if (g.kind === 'p1') {
        const snapped = e.shiftKey
          ? snapAngle45(nextParams.shape.x2, nextParams.shape.y2, targetLocalX, targetLocalY)
          : { x: targetLocalX, y: targetLocalY };
        nextParams.shape.x1 = clampCoord(snapped.x);
        nextParams.shape.y1 = clampCoord(snapped.y);
        if (!e.shiftKey && snapCtx) {
          setActiveSnapLines(
            collectSnapLinesForPoint(
              g.startAnchor.x + nextParams.shape.x1,
              g.startAnchor.y + nextParams.shape.y1,
              snapCtx.candidates,
              { x: snappedX, y: snappedY },
            ),
          );
        }
      } else {
        const snapped = e.shiftKey
          ? snapAngle45(nextParams.shape.x1, nextParams.shape.y1, targetLocalX, targetLocalY)
          : { x: targetLocalX, y: targetLocalY };
        nextParams.shape.x2 = clampCoord(snapped.x);
        nextParams.shape.y2 = clampCoord(snapped.y);
        if (!e.shiftKey && snapCtx) {
          setActiveSnapLines(
            collectSnapLinesForPoint(
              g.startAnchor.x + nextParams.shape.x2,
              g.startAnchor.y + nextParams.shape.y2,
              snapCtx.candidates,
              { x: snappedX, y: snappedY },
            ),
          );
        }
      }
    } else if (isBoxShapeKind(nextParams.shape)) {
      const handle = g.kind as TransformHandle;
      let nextRect: Rect;
      if (snapCtx) {
        const res = snapResizeRect({
          startRect: g.startBox,
          handle,
          dx,
          dy,
          lockAspect: e.shiftKey,
          fromCenter: e.altKey,
          candidates: snapCtx.candidates,
          thresholdImagePx: snapCtx.thresholdImagePx,
        });
        nextRect = res.rect;
        setActiveSnapLines(res.lines);
      } else {
        nextRect = dragTransformResize(g.startBox, handle, dx, dy, e.shiftKey, e.altKey);
        clearActiveSnapLines();
      }
      nextDelta = {
        x: Math.round(nextRect.x - g.startBox.x),
        y: Math.round(nextRect.y - g.startBox.y),
      };
      nextParams.shape.width = nextRect.w;
      nextParams.shape.height = nextRect.h;
      if (nextParams.shape.kind === 'roundedRect') {
        const maxR = Math.floor(Math.min(nextRect.w, nextRect.h) / 2);
        if (nextParams.shape.radius > maxR) nextParams.shape.radius = maxR;
      }
    }

    g.lastParams = nextParams;
    g.lastAnchorDelta = nextDelta;
    setShapeHandleDraft({
      layerId: g.layerId,
      startAnchor: g.startAnchor,
      params: nextParams,
      anchorDelta: nextDelta,
    });
    previewLayerShape(g.layerId, nextParams, nextDelta);
  };

  const finishHandleDrag = (e: PointerEvent<Element>, cancelled: boolean) => {
    const g = grabRef.current;
    if (!g || g.pointerId !== e.pointerId) return;
    grabRef.current = null;
    detachBlur();
    clearActiveSnapLines();
    if (useImageStore.getState().shapeHandleDraft === null) return;
    if (cancelled) {
      cancelShapeHandleDrag();
      return;
    }
    const deltaZero = g.lastAnchorDelta.x === 0 && g.lastAnchorDelta.y === 0;
    const unchanged = deltaZero && sameShapeRenderParams(g.startParams, g.lastParams);
    setShapeHandleDraft(null);
    if (unchanged) {
      cancelLayerShapePreview();
      return;
    }
    commitLayerShape(g.layerId, g.lastParams, g.lastAnchorDelta, 'step');
  };

  if (isLineShapeKind(params.shape)) {
    const p1 = toScreen(tr, {
      x: anchor.x + params.shape.x1,
      y: anchor.y + params.shape.y1,
      w: 0,
      h: 0,
    });
    const p2 = toScreen(tr, {
      x: anchor.x + params.shape.x2,
      y: anchor.y + params.shape.y2,
      w: 0,
      h: 0,
    });
    return (
      <div
        ref={layerRef}
        className={styles.vectorOverlay}
        data-shape-overlay="true"
        data-shape-kind={params.shape.kind}
      >
        <svg className={styles.vectorSvg}>
          <line
            x1={p1.x}
            y1={p1.y}
            x2={p2.x}
            y2={p2.y}
            stroke="transparent"
            strokeWidth={14}
            className={styles.vectorHitLine}
            data-shape-handle="move"
            onPointerDown={(e) => startHandleDrag(e, 'move')}
            onPointerMove={onPointerMove}
            onPointerUp={(e) => finishHandleDrag(e, false)}
            onPointerCancel={(e) => finishHandleDrag(e, true)}
          />
          <line x1={p1.x} y1={p1.y} x2={p2.x} y2={p2.y} stroke="var(--accent)" strokeWidth={1.25} />
        </svg>
        <button
          type="button"
          className={styles.vectorHandle}
          data-shape-handle="p1"
          data-round="true"
          aria-label={t.vectorShape.handleLineStartLabel}
          style={{ left: p1.x, top: p1.y }}
          onPointerDown={(e) => startHandleDrag(e, 'p1')}
          onPointerMove={onPointerMove}
          onPointerUp={(e) => finishHandleDrag(e, false)}
          onPointerCancel={(e) => finishHandleDrag(e, true)}
        />
        <button
          type="button"
          className={styles.vectorHandle}
          data-shape-handle="p2"
          data-round="true"
          aria-label={t.vectorShape.handleLineEndLabel}
          style={{ left: p2.x, top: p2.y }}
          onPointerDown={(e) => startHandleDrag(e, 'p2')}
          onPointerMove={onPointerMove}
          onPointerUp={(e) => finishHandleDrag(e, false)}
          onPointerCancel={(e) => finishHandleDrag(e, true)}
        />
      </div>
    );
  }

  if (!isBoxShapeKind(params.shape)) return null;

  const box = toScreen(tr, {
    x: anchor.x,
    y: anchor.y,
    w: params.shape.width,
    h: params.shape.height,
  });

  const handlePositions: Record<TransformHandle, { x: number; y: number }> = {
    nw: { x: box.x, y: box.y },
    n: { x: box.x + box.w / 2, y: box.y },
    ne: { x: box.x + box.w, y: box.y },
    e: { x: box.x + box.w, y: box.y + box.h / 2 },
    se: { x: box.x + box.w, y: box.y + box.h },
    s: { x: box.x + box.w / 2, y: box.y + box.h },
    sw: { x: box.x, y: box.y + box.h },
    w: { x: box.x, y: box.y + box.h / 2 },
  };

  const radiusHandlePos =
    params.shape.kind === 'roundedRect'
      ? {
          x: box.x + Math.min(params.shape.radius * tr.zoom, box.w / 2),
          y: box.y + Math.min(14, box.h / 2),
        }
      : null;

  const starInnerPos =
    params.shape.kind === 'star'
      ? (() => {
          const local = starInnerHandleLocal(params.shape);
          return toScreen(tr, { x: anchor.x + local.x, y: anchor.y + local.y, w: 0, h: 0 });
        })()
      : null;

  return (
    <div
      ref={layerRef}
      className={styles.vectorOverlay}
      data-shape-overlay="true"
      data-shape-kind={params.shape.kind}
    >
      <svg className={styles.vectorSvg}>
        <rect
          x={box.x}
          y={box.y}
          width={box.w}
          height={box.h}
          fill="none"
          stroke="var(--accent)"
          strokeWidth={1.25}
        />
      </svg>
      <div
        role="group"
        className={styles.vectorMoveArea}
        data-shape-handle="move"
        aria-label={t.vectorShape.handleMoveLabel}
        style={{ left: box.x, top: box.y, width: box.w, height: box.h }}
        onPointerDown={(e) => startHandleDrag(e, 'move')}
        onPointerMove={onPointerMove}
        onPointerUp={(e) => finishHandleDrag(e, false)}
        onPointerCancel={(e) => finishHandleDrag(e, true)}
      />
      {TRANSFORM_HANDLES.map((h) => (
        <button
          key={h}
          type="button"
          className={styles.vectorHandle}
          data-shape-handle={h}
          aria-label={t.vectorShape.handleResizeLabel(h)}
          style={{ left: handlePositions[h].x, top: handlePositions[h].y }}
          onPointerDown={(e) => startHandleDrag(e, h)}
          onPointerMove={onPointerMove}
          onPointerUp={(e) => finishHandleDrag(e, false)}
          onPointerCancel={(e) => finishHandleDrag(e, true)}
        />
      ))}
      {radiusHandlePos && (
        <button
          type="button"
          className={styles.vectorHandle}
          data-shape-handle="radius"
          data-round="true"
          aria-label={t.vectorShape.handleRadiusLabel}
          title={`${t.vectorShape.cornerRadius} ${Math.round(params.shape.kind === 'roundedRect' ? params.shape.radius : 0)}px`}
          style={{ left: radiusHandlePos.x, top: radiusHandlePos.y }}
          onPointerDown={(e) => startHandleDrag(e, 'radius')}
          onPointerMove={onPointerMove}
          onPointerUp={(e) => finishHandleDrag(e, false)}
          onPointerCancel={(e) => finishHandleDrag(e, true)}
        />
      )}
      {starInnerPos && (
        <button
          type="button"
          className={styles.vectorHandle}
          data-shape-handle="innerRatio"
          data-round="true"
          aria-label={t.vectorShape.handleInnerRatioLabel}
          title={`${t.vectorShape.innerRatio} ${Math.round((params.shape.kind === 'star' ? params.shape.innerRatio : 0.45) * 100)}%`}
          style={{ left: starInnerPos.x, top: starInnerPos.y }}
          onPointerDown={(e) => startHandleDrag(e, 'innerRatio')}
          onPointerMove={onPointerMove}
          onPointerUp={(e) => finishHandleDrag(e, false)}
          onPointerCancel={(e) => finishHandleDrag(e, true)}
        />
      )}
    </div>
  );
}
