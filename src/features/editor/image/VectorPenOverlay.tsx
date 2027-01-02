import { type PointerEvent, useEffect, useReducer, useRef } from 'react';

import { editor } from '../../../i18n/ja/editor';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import {
  cancelLayerShapePreview,
  cancelPenHandleDrag,
  commitLayerShape,
  editorController,
  isMultiFrameImage,
  previewLayerShape,
  setEditorPointer,
  setPenHandleDraft,
  setPenSelection,
  useImageStore,
} from './imageStore';
import { findLayer, hasVectorCanvasTransform, isEffectivelyLocked } from './layerTransform';
import {
  cloneShapeRenderParams,
  parseShapeRenderParams,
  sameShapeRenderParams,
  SHAPE_COORD_MAX,
  shapeCanvasAnchor,
  type ShapeRenderParams,
  snapAngle45,
  vectorPathToSvgD,
} from './shapeParams';
import { useToolStore } from './toolStore';
import { screenToImage, toScreen } from './viewMath';

const t = editor;

type PenPart = 'anchor' | 'handleIn' | 'handleOut';

interface PenGrab {
  pointerId: number;
  layerId: number;
  subpathIndex: number;
  nodeIndex: number;
  part: PenPart;
  startParams: ShapeRenderParams;
  anchorOrigin: { x: number; y: number };
  startImgX: number;
  startImgY: number;
  lastParams: ShapeRenderParams;
}

function clampCoord(v: number): number {
  const r = Math.min(SHAPE_COORD_MAX, Math.max(-SHAPE_COORD_MAX, Math.round(v * 100) / 100));
  return r === 0 ? 0 : r;
}

/**
 * ベクターペン（`P`）の 3 次ベジェパス作成プレビュー＆既存 `path` レイヤーのアンカー／接線ハンドル編集オーバーレイ（M25 段 6）。
 *
 * - `penCreateDraft !== null` の間は描画中サブパスの曲線・アンカー・接線ハンドルおよび閉路ターゲットを表示する。
 * - 既存の非ロック・`!hasDownstreamTransform` な `path` 図形レイヤー選択時は、全サブパスの曲線・アンカー・
 *   左右接線ハンドルを表示し、ドラッグ中は `updateShapeLayer(preview)` → 離して 1 操作 `step`、
 *   通常は反対側接線と滑らか連動・**`⌥` ドラッグで片側独立折れ角（cusp）**、`Escape` / `pointercancel` / `blur` でロールバックする。
 */
export function VectorPenOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const doc = useEditorStore((s) => s.doc);
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const penCreateDraft = useImageStore((s) => s.penCreateDraft);
  const penHandleDraft = useImageStore((s) => s.penHandleDraft);
  const penSelection = useImageStore((s) => s.penSelection);
  const temporary = useImageStore((s) => s.temporary);
  const compare = useImageStore((s) => s.compare);
  const crop = useImageStore((s) => s.crop);
  const freeTransform = useImageStore((s) => s.freeTransform);
  const perspective = useImageStore((s) => s.perspective);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const textEdit = useImageStore((s) => s.textEdit);
  const tool = useToolStore((s) => s.tool);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const grabRef = useRef<PenGrab | null>(null);
  const blurCleanupRef = useRef<(() => void) | null>(null);
  const layerRef = useRef<HTMLDivElement>(null);

  const multiFrame = isMultiFrameImage(view, source);
  const visible =
    tool === 'vectorPen' &&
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
    if (penHandleDraft === null) {
      grabRef.current = null;
      detachBlur();
    }
  }, [penHandleDraft]);

  useEffect(() => {
    if (!visible && grabRef.current !== null) {
      grabRef.current = null;
      detachBlur();
      cancelPenHandleDrag();
    }
  }, [visible]);

  useEffect(
    () => () => {
      if (grabRef.current !== null) {
        grabRef.current = null;
        detachBlur();
        cancelPenHandleDrag();
      }
    },
    [],
  );

  if (!visible) return null;
  const controller = editorController();
  if (!controller) return null;
  const tr = controller.transform;

  // 1. 新規パス／新規サブパス作成ドラフト表示
  if (penCreateDraft !== null && penCreateDraft.params.shape.kind === 'path') {
    const anchor = penCreateDraft.anchor;
    const subpaths = penCreateDraft.params.shape.path.subpaths;
    const toScreenPt = (lx: number, ly: number) =>
      toScreen(tr, { x: anchor.x + lx, y: anchor.y + ly, w: 0, h: 0 });
    const d = vectorPathToSvgD(subpaths, toScreenPt);
    const activeSp = subpaths[penCreateDraft.activeSubpath];
    const canClose = Boolean(activeSp && !activeSp.closed && activeSp.nodes.length >= 2);

    return (
      <div className={styles.vectorOverlay} data-pen-create-overlay="true">
        <svg className={styles.vectorSvg}>
          {d && <path d={d} fill="none" stroke="var(--accent)" strokeWidth={1.5} />}
          {subpaths.map((sp, si) =>
            sp.nodes.map((n, ni) => {
              const a = toScreenPt(n.anchor[0], n.anchor[1]);
              const hIn = n.handleIn
                ? toScreenPt(n.anchor[0] + n.handleIn[0], n.anchor[1] + n.handleIn[1])
                : null;
              const hOut = n.handleOut
                ? toScreenPt(n.anchor[0] + n.handleOut[0], n.anchor[1] + n.handleOut[1])
                : null;
              return (
                <g key={`${si}:${ni}`}>
                  {hIn && (
                    <line
                      x1={a.x}
                      y1={a.y}
                      x2={hIn.x}
                      y2={hIn.y}
                      stroke="var(--guide-line)"
                      strokeWidth={1}
                    />
                  )}
                  {hOut && (
                    <line
                      x1={a.x}
                      y1={a.y}
                      x2={hOut.x}
                      y2={hOut.y}
                      stroke="var(--guide-line)"
                      strokeWidth={1}
                    />
                  )}
                  {hIn && (
                    <circle
                      cx={hIn.x}
                      cy={hIn.y}
                      r={3.5}
                      fill="var(--text-on-media)"
                      stroke="var(--accent)"
                      strokeWidth={1.25}
                    />
                  )}
                  {hOut && (
                    <circle
                      cx={hOut.x}
                      cy={hOut.y}
                      r={3.5}
                      fill="var(--text-on-media)"
                      stroke="var(--accent)"
                      strokeWidth={1.25}
                    />
                  )}
                </g>
              );
            }),
          )}
        </svg>
        {subpaths.map((sp, si) =>
          sp.nodes.map((n, ni) => {
            const a = toScreenPt(n.anchor[0], n.anchor[1]);
            const isSelected =
              si === penCreateDraft.activeSubpath && ni === penCreateDraft.selectedNode;
            const isCloseTarget = canClose && si === penCreateDraft.activeSubpath && ni === 0;
            return (
              <span
                key={`anchor:${si}:${ni}`}
                className={styles.penDraftAnchor}
                data-selected={isSelected ? 'true' : undefined}
                data-close-target={isCloseTarget ? 'true' : undefined}
                style={{ left: a.x, top: a.y }}
                aria-hidden="true"
              />
            );
          }),
        )}
      </div>
    );
  }

  // 2. 選択中の既存 path 図形レイヤーのアンカー／接線ハンドル編集
  const layers = view?.layers;
  const layer = findLayer(layers, selectedLayerId);
  if (!layer || layer.kind !== 'shape' || layer.shapeNode == null) return null;
  if (hasVectorCanvasTransform(layers, layer)) return null;
  if (layers && isEffectivelyLocked(layers, layer)) return null;

  const activeDraft = penHandleDraft && penHandleDraft.layerId === layer.id ? penHandleDraft : null;
  const params = activeDraft
    ? activeDraft.params
    : parseShapeRenderParams(doc.nodes[layer.shapeNode]?.params);
  if (params.shape.kind !== 'path') return null;

  const anchor = shapeCanvasAnchor(layers, layer);
  const subpaths = params.shape.path.subpaths;
  const toScreenPt = (lx: number, ly: number) =>
    toScreen(tr, { x: anchor.x + lx, y: anchor.y + ly, w: 0, h: 0 });
  const d = vectorPathToSvgD(subpaths, toScreenPt);

  const localScreen = (e: { clientX: number; clientY: number }) => {
    const r = layerRef.current?.getBoundingClientRect();
    return { x: e.clientX - (r?.left ?? 0), y: e.clientY - (r?.top ?? 0) };
  };

  const localImage = (e: { clientX: number; clientY: number }) => {
    const s = localScreen(e);
    return screenToImage(tr, s.x, s.y);
  };

  const startPenDrag = (
    e: PointerEvent<HTMLButtonElement>,
    subpathIndex: number,
    nodeIndex: number,
    part: PenPart,
  ) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    layerRef.current?.closest<HTMLElement>('[data-editor-stage]')?.focus({ preventScroll: true });
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // jsdom 等では無視
    }
    setPenSelection({ layerId: layer.id, subpathIndex, nodeIndex });
    const p = localImage(e);
    const startParams = cloneShapeRenderParams(params);
    grabRef.current = {
      pointerId: e.pointerId,
      layerId: layer.id,
      subpathIndex,
      nodeIndex,
      part,
      startParams,
      anchorOrigin: { ...anchor },
      startImgX: p.x,
      startImgY: p.y,
      lastParams: startParams,
    };
    setPenHandleDraft({
      layerId: layer.id,
      initialParams: startParams,
      params: startParams,
      subpathIndex,
      nodeIndex,
      part,
    });
    detachBlur();
    const onBlur = () => {
      if (grabRef.current !== null) {
        grabRef.current = null;
        detachBlur();
        cancelPenHandleDrag();
      }
    };
    window.addEventListener('blur', onBlur);
    blurCleanupRef.current = () => window.removeEventListener('blur', onBlur);
  };

  const onPointerMove = (e: PointerEvent<HTMLButtonElement>) => {
    const g = grabRef.current;
    if (!g || g.pointerId !== e.pointerId) return;
    if (useImageStore.getState().penHandleDraft === null) {
      grabRef.current = null;
      detachBlur();
      return;
    }
    const s = localScreen(e);
    const pt = controller.imagePoint(s.x, s.y);
    setEditorPointer(pt && controller.contains(pt) ? pt : null);

    const p = localImage(e);
    const nextParams = cloneShapeRenderParams(g.startParams);
    if (nextParams.shape.kind !== 'path') return;
    const sp = nextParams.shape.path.subpaths[g.subpathIndex];
    const node = sp?.nodes[g.nodeIndex];
    if (!node) return;

    if (g.part === 'anchor') {
      const dx = p.x - g.startImgX;
      const dy = p.y - g.startImgY;
      node.anchor = [clampCoord(node.anchor[0] + dx), clampCoord(node.anchor[1] + dy)];
    } else {
      const rawLocalX = p.x - g.anchorOrigin.x;
      const rawLocalY = p.y - g.anchorOrigin.y;
      const target = e.shiftKey
        ? snapAngle45(node.anchor[0], node.anchor[1], rawLocalX, rawLocalY)
        : { x: rawLocalX, y: rawLocalY };
      const relX = clampCoord(target.x - node.anchor[0]);
      const relY = clampCoord(target.y - node.anchor[1]);
      if (g.part === 'handleIn') {
        node.handleIn = [relX, relY];
        // 通常は反対側接線の角度を対称連動（長さ保持）。⌥ ドラッグ時は片側独立折れ角（cusp）
        if (!e.altKey && node.handleOut) {
          const oppLen = Math.hypot(node.handleOut[0], node.handleOut[1]);
          const curLen = Math.hypot(relX, relY);
          if (oppLen > 1e-4 && curLen > 1e-4) {
            node.handleOut = [
              clampCoord((-relX / curLen) * oppLen),
              clampCoord((-relY / curLen) * oppLen),
            ];
          }
        }
      } else {
        node.handleOut = [relX, relY];
        if (!e.altKey && node.handleIn) {
          const oppLen = Math.hypot(node.handleIn[0], node.handleIn[1]);
          const curLen = Math.hypot(relX, relY);
          if (oppLen > 1e-4 && curLen > 1e-4) {
            node.handleIn = [
              clampCoord((-relX / curLen) * oppLen),
              clampCoord((-relY / curLen) * oppLen),
            ];
          }
        }
      }
    }

    g.lastParams = nextParams;
    setPenHandleDraft({
      layerId: g.layerId,
      initialParams: g.startParams,
      params: nextParams,
      subpathIndex: g.subpathIndex,
      nodeIndex: g.nodeIndex,
      part: g.part,
    });
    previewLayerShape(g.layerId, nextParams, null);
  };

  const finishPenDrag = (e: PointerEvent<HTMLButtonElement>, cancelled: boolean) => {
    const g = grabRef.current;
    if (!g || g.pointerId !== e.pointerId) return;
    grabRef.current = null;
    detachBlur();
    if (useImageStore.getState().penHandleDraft === null) return;
    if (cancelled) {
      cancelPenHandleDrag();
      return;
    }
    const unchanged = sameShapeRenderParams(g.startParams, g.lastParams);
    setPenHandleDraft(null);
    if (unchanged) {
      cancelLayerShapePreview();
      return;
    }
    commitLayerShape(g.layerId, g.lastParams, null, 'step');
  };

  return (
    <div ref={layerRef} className={styles.vectorOverlay} data-pen-overlay="true">
      <svg className={styles.vectorSvg}>
        {d && <path d={d} fill="none" stroke="var(--accent)" strokeWidth={1.25} />}
        {subpaths.map((sp, si) =>
          sp.nodes.map((n, ni) => {
            const a = toScreenPt(n.anchor[0], n.anchor[1]);
            const hIn = n.handleIn
              ? toScreenPt(n.anchor[0] + n.handleIn[0], n.anchor[1] + n.handleIn[1])
              : null;
            const hOut = n.handleOut
              ? toScreenPt(n.anchor[0] + n.handleOut[0], n.anchor[1] + n.handleOut[1])
              : null;
            return (
              <g key={`lines:${si}:${ni}`}>
                {hIn && (
                  <line
                    x1={a.x}
                    y1={a.y}
                    x2={hIn.x}
                    y2={hIn.y}
                    stroke="var(--guide-line)"
                    strokeWidth={1}
                  />
                )}
                {hOut && (
                  <line
                    x1={a.x}
                    y1={a.y}
                    x2={hOut.x}
                    y2={hOut.y}
                    stroke="var(--guide-line)"
                    strokeWidth={1}
                  />
                )}
              </g>
            );
          }),
        )}
      </svg>
      {subpaths.map((sp, si) =>
        sp.nodes.map((n, ni) => {
          const a = toScreenPt(n.anchor[0], n.anchor[1]);
          const hIn = n.handleIn
            ? toScreenPt(n.anchor[0] + n.handleIn[0], n.anchor[1] + n.handleIn[1])
            : null;
          const hOut = n.handleOut
            ? toScreenPt(n.anchor[0] + n.handleOut[0], n.anchor[1] + n.handleOut[1])
            : null;
          const isSelected =
            penSelection?.layerId === layer.id &&
            penSelection.subpathIndex === si &&
            penSelection.nodeIndex === ni;
          return (
            <div key={`nodes:${si}:${ni}`} className={styles.penNodeGroup}>
              {hIn && (
                <button
                  type="button"
                  className={styles.vectorHandle}
                  data-pen-part="handleIn"
                  data-kind="tangent"
                  data-subpath={si}
                  data-node={ni}
                  aria-label={t.vectorShape.penHandleInLabel(ni + 1)}
                  style={{ left: hIn.x, top: hIn.y }}
                  onPointerDown={(e) => startPenDrag(e, si, ni, 'handleIn')}
                  onPointerMove={onPointerMove}
                  onPointerUp={(e) => finishPenDrag(e, false)}
                  onPointerCancel={(e) => finishPenDrag(e, true)}
                />
              )}
              {hOut && (
                <button
                  type="button"
                  className={styles.vectorHandle}
                  data-pen-part="handleOut"
                  data-kind="tangent"
                  data-subpath={si}
                  data-node={ni}
                  aria-label={t.vectorShape.penHandleOutLabel(ni + 1)}
                  style={{ left: hOut.x, top: hOut.y }}
                  onPointerDown={(e) => startPenDrag(e, si, ni, 'handleOut')}
                  onPointerMove={onPointerMove}
                  onPointerUp={(e) => finishPenDrag(e, false)}
                  onPointerCancel={(e) => finishPenDrag(e, true)}
                />
              )}
              <button
                type="button"
                className={styles.vectorHandle}
                data-pen-part="anchor"
                data-selected={isSelected ? 'true' : undefined}
                data-subpath={si}
                data-node={ni}
                aria-label={t.vectorShape.penAnchorLabel(ni + 1)}
                style={{ left: a.x, top: a.y }}
                onPointerDown={(e) => startPenDrag(e, si, ni, 'anchor')}
                onPointerMove={onPointerMove}
                onPointerUp={(e) => finishPenDrag(e, false)}
                onPointerCancel={(e) => finishPenDrag(e, true)}
              />
            </div>
          );
        }),
      )}
    </div>
  );
}
