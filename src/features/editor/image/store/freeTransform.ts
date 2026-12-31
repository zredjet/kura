/**
 * 自由変形（⌘T）・ワープ（制御格子）セッション操作。
 */

import type { EditWarpFilterDto } from '../../../../ipc/edit';
import { notify } from '../../../../stores/noticeStore';
import { useEditorStore } from '../../editorStore';
import { paramsOf } from '../../opsCatalog';
import {
  canvasToQuad,
  clampQuadTransition,
  decomposeCanvasQuad,
  isIdentityQuad,
  projectBoxCornersToRef,
  type Quad,
  quadCenter,
  quadToCanvas,
  resampleWarpGrid,
  rotateCanvasQuad,
  sameQuad,
  scaleCanvasQuadInBasis,
  shearCanvasQuadX,
  shearCanvasQuadY,
  TRANSFORM_COORD_MAX,
  TRANSFORM_COORD_MIN,
  translateCanvasQuad,
  uniformWarpGrid,
  UNIT_QUAD,
  type Vec2,
  verticalSkewTanOf,
  warpGridFromQuad,
  warpPresetGrid,
  type WarpPresetId,
} from '../freeTransformMath';
import {
  ancestorIsolatedGroupInfo,
  findLayer,
  isEffectivelyLocked,
  layerBodyDims,
  layerBodyOffset,
  resolvePaintTarget,
} from '../layerTransform';
import { useToolStore, type WarpGridSize } from '../toolStore';
import type { Rect } from '../viewMath';

import {
  buildFreeTransformPayload,
  buildLayerFreeTransformSession,
  dispatchFreeTransformPreview,
  isFreeTransformUnchanged,
  parseTransformParams,
  parseWarpParams,
  prepareFreeTransformStart,
  removeDeferredFreeTransformPreviews,
  trailingNodeMaskOpNode,
} from './freeTransformHelpers';
import { live, nextNodeMaskSeq } from './runtime';
import { requestNodeMaskOverlay, runSelectionOp } from './selection';
import {
  type FreeTransformMode,
  type FreeTransformSession,
  hasDownstreamGeometryForMaskNode,
  type ImageEditorState,
  isMultiFrameImage,
  nodeStillHasMask,
  t,
  useImageStore,
} from './state';

/** 自由変形（`mode = 'free'`）またはワープ（`mode = 'warp'`）を現在の選択レイヤー／背景／メインチェーンで開始する。 */
export function startFreeTransform(mode: FreeTransformMode = 'free'): boolean {
  if (useImageStore.getState().mlBusy !== null) return false;
  const cur = useImageStore.getState().freeTransform;
  if (cur && cur.target.kind === 'layer') {
    if (cur.mode === mode) return true;
    return switchFreeTransformMode(mode);
  }
  if (cur) {
    cancelFreeTransform();
  }
  const prep = prepareFreeTransformStart();
  if (!prep) return false;
  const session = buildLayerFreeTransformSession(mode, prep.returnTool);
  if (!session) return false;
  prep.img.freeTransformPreviewGen++;
  prep.img.pendingFreeTransformPreview = null;
  prep.img.freeTransformPreviewInFlight = false;
  prep.img.freeTransformPreviewFlyingSeq = null;
  prep.img.freeTransformHasPreviewed = false;
  prep.img.freeTransformQueuedDirect = false;
  useToolStore.getState().setTool(mode === 'free' ? 'freeTransform' : 'warp');
  useImageStore.setState({ freeTransform: session });
  return true;
}

/** `⌘T` ショートカット／メニュー「自由変形」：選択範囲があれば選択画素変形、なければレイヤー／背景／メインチェーンの自由変形を開く。 */
export function startFreeTransformFromShortcut(): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (es.phase !== 'open') return false;
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  if (s.freeTransform) {
    return s.freeTransform.mode === 'free' ? true : switchFreeTransformMode('free');
  }
  if (s.maskPaintMode) {
    return startNodeMaskTransform(s.maskPaintMode.node, 'free');
  }
  if (s.selection?.active && !s.selection.empty) {
    return startSelectionPixelsTransform();
  }
  return startFreeTransform('free');
}

/** 選択範囲の内容を自由変形する（選択アクションバー `［変形］`・`Step::TransformSelectedPixels`）。 */
export function startSelectionPixelsTransform(): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const view = s.view;
  if (!view || es.phase !== 'open') return false;
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  if (!s.selection?.active || s.selection.empty) {
    notify(t.transform.noSelectionBlocked);
    return false;
  }
  const decision = resolvePaintTarget(view.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    const reasonMap: Record<typeof decision.reason, string> = {
      notPixel: t.layers.paintBlocked.notPixel,
      locked: t.transform.lockedBlocked,
      hidden: t.transform.hiddenBlocked,
      downstreamGeometry: t.transform.downstreamGeometryBlocked,
      resizedGroupAncestor: t.transform.resizedGroupAncestorBlocked,
      backgroundPaintDisabled: t.layers.paintBlocked.backgroundPaintDisabled,
    };
    const selLayer = findLayer(view.layers, s.selectedLayerId);
    if (selLayer?.kind === 'passThroughGroup') {
      notify(t.transform.passThroughBlocked);
    } else if (selLayer?.kind === 'adjustment') {
      notify(t.transform.adjustmentBlocked);
    } else {
      notify(reasonMap[decision.reason]);
    }
    return false;
  }

  let refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
  if (decision.target.type === 'layer' && view.layers) {
    const layer = findLayer(view.layers, decision.target.node);
    const bodyDims = layer ? layerBodyDims(layer) : null;
    if (!layer || !bodyDims) {
      notify(t.transform.noBoundsBlocked);
      return false;
    }
    const anc = ancestorIsolatedGroupInfo(view.layers, layer);
    const bodyOff = layerBodyOffset(layer);
    refRect = {
      x: anc.offsetX + bodyOff.x,
      y: anc.offsetY + bodyOff.y,
      w: bodyDims.w,
      h: bodyDims.h,
    };
  }

  const sb = s.selection.bounds;
  const boxRect: Rect =
    sb && sb.w >= 1 && sb.h >= 1 ? { x: sb.x, y: sb.y, w: sb.w, h: sb.h } : refRect;

  if (s.freeTransform) cancelFreeTransform();
  const prep = prepareFreeTransformStart();
  if (!prep) return false;
  const tools = useToolStore.getState();
  const filter = tools.warpFilter;
  const grid = tools.warpGridSize;
  const cq = quadToCanvas(UNIT_QUAD, boxRect);
  const session: FreeTransformSession = {
    mode: 'free',
    target: { kind: 'selectionPixels', paintTarget: decision.target },
    refRect,
    boxRect,
    corners: UNIT_QUAD,
    pivotCanvas: quadCenter(cq),
    initialCorners: UNIT_QUAD,
    initialWarp: null,
    warpCols: grid,
    warpRows: grid,
    warpPoints: uniformWarpGrid(grid, grid),
    warpPreset: 'none',
    filter,
    initialFilter: filter,
    skewYDeg: 0,
    returnTool: prep.returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };
  prep.img.freeTransformPreviewGen++;
  prep.img.pendingFreeTransformPreview = null;
  prep.img.freeTransformPreviewInFlight = false;
  prep.img.freeTransformPreviewFlyingSeq = null;
  prep.img.freeTransformHasPreviewed = false;
  prep.img.freeTransformQueuedDirect = false;
  useToolStore.getState().setTool('freeTransform');
  useImageStore.setState({ freeTransform: session });
  return true;
}

/** 選択範囲の輪郭（マスク）を自由変形／ワープする（`［整える ▾］→［選択範囲を変形］`・`SelectionOp::{Transform, Warp}`）。 */
export function startSelectionMaskTransform(mode: FreeTransformMode = 'free'): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const view = s.view;
  if (!view || es.phase !== 'open') return false;
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  if (s.maskPaintMode) {
    return startNodeMaskTransform(s.maskPaintMode.node, mode);
  }
  if (!s.selection?.active || s.selection.empty) {
    notify(t.transform.noSelectionBlocked);
    return false;
  }
  if (s.freeTransform) cancelFreeTransform();
  const prep = prepareFreeTransformStart();
  if (!prep) return false;
  const tools = useToolStore.getState();
  const filter = tools.warpFilter;
  const grid = tools.warpGridSize;
  const refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
  const sb = s.selection.bounds;
  const initialBoxRect: Rect =
    sb && sb.w >= 1 && sb.h >= 1 ? { x: sb.x, y: sb.y, w: sb.w, h: sb.h } : refRect;
  const boxRect: Rect = mode === 'free' ? initialBoxRect : refRect;
  const cq = quadToCanvas(UNIT_QUAD, boxRect);
  const session: FreeTransformSession = {
    mode,
    target: { kind: 'selectionMask', initialBoxRect },
    refRect,
    boxRect,
    corners: UNIT_QUAD,
    pivotCanvas: quadCenter(cq),
    initialCorners: UNIT_QUAD,
    initialWarp: null,
    warpCols: grid,
    warpRows: grid,
    warpPoints: uniformWarpGrid(grid, grid),
    warpPreset: 'none',
    filter,
    initialFilter: filter,
    skewYDeg: 0,
    returnTool: prep.returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };
  prep.img.freeTransformPreviewGen++;
  prep.img.pendingFreeTransformPreview = null;
  prep.img.freeTransformPreviewInFlight = false;
  prep.img.freeTransformPreviewFlyingSeq = null;
  prep.img.freeTransformHasPreviewed = false;
  prep.img.freeTransformQueuedDirect = false;
  useToolStore.getState().setTool(mode === 'free' ? 'freeTransform' : 'warp');
  useImageStore.setState({ freeTransform: session });
  return true;
}

/** 確定済みノードマスク／レイヤーマスクを自由変形／ワープする（`Step::{TransformNodeMask, WarpNodeMask}`）。 */
export function startNodeMaskTransform(nodeId: number, mode: FreeTransformMode = 'free'): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const view = s.view;
  if (!view || es.phase !== 'open') return false;
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  if (!nodeStillHasMask(view.layers, es.doc, nodeId)) {
    notify(t.transform.noMaskBlocked);
    return false;
  }
  if (hasDownstreamGeometryForMaskNode(view.layers, es.doc, nodeId)) {
    notify(t.transform.downstreamGeometryBlocked);
    return false;
  }
  const layer = findLayer(view.layers, nodeId);
  if (layer && view.layers && isEffectivelyLocked(view.layers, layer)) {
    notify(t.transform.lockedBlocked);
    return false;
  }
  const hadNodeOverlay =
    s.freeTransform?.target.kind === 'nodeMask' && s.freeTransform.target.node === nodeId
      ? s.freeTransform.target.hadNodeOverlay
      : s.maskPaintMode?.node === nodeId
        ? s.maskPaintMode.hadNodeOverlay
        : s.nodeMaskOverlay?.node === nodeId;
  if (s.freeTransform) cancelFreeTransform();
  const prep = prepareFreeTransformStart();
  if (!prep) return false;

  const tools = useToolStore.getState();
  const refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
  const existingT =
    mode === 'free' ? trailingNodeMaskOpNode(es.doc, nodeId, 'image.transform') : null;
  const existingW = mode === 'warp' ? trailingNodeMaskOpNode(es.doc, nodeId, 'image.warp') : null;
  let corners: Quad = UNIT_QUAD;
  let warpCols: number = tools.warpGridSize;
  let warpRows: number = tools.warpGridSize;
  let warpPoints = uniformWarpGrid(warpCols, warpRows);
  let filter: EditWarpFilterDto = tools.warpFilter;
  let initialWarp: FreeTransformSession['initialWarp'] = null;

  if (existingT !== null) {
    const mn = es.doc.nodes[existingT];
    const parsed = mn ? parseTransformParams(paramsOf(mn), 'keep') : null;
    if (parsed) {
      corners = parsed.corners;
      filter = parsed.filter;
    }
  } else if (existingW !== null) {
    const mn = es.doc.nodes[existingW];
    const parsed = mn ? parseWarpParams(paramsOf(mn)) : null;
    if (parsed) {
      warpCols = parsed.cols;
      warpRows = parsed.rows;
      warpPoints = parsed.points;
      filter = parsed.filter;
      initialWarp = {
        cols: parsed.cols,
        rows: parsed.rows,
        points: parsed.points.map(([x, y]) => [x, y]),
      };
    }
  }

  const cq = quadToCanvas(corners, refRect);
  const session: FreeTransformSession = {
    mode,
    target: {
      kind: 'nodeMask',
      node: nodeId,
      hadNodeOverlay,
      existingTransformNode: existingT,
      existingWarpNode: existingW,
    },
    refRect,
    boxRect: refRect,
    corners,
    pivotCanvas: quadCenter(cq),
    initialCorners: corners,
    initialWarp,
    warpCols,
    warpRows,
    warpPoints,
    warpPreset: 'none',
    filter,
    initialFilter: filter,
    skewYDeg: 0,
    returnTool: prep.returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };
  prep.img.freeTransformPreviewGen++;
  prep.img.pendingFreeTransformPreview = null;
  prep.img.freeTransformPreviewInFlight = false;
  prep.img.freeTransformPreviewFlyingSeq = null;
  prep.img.freeTransformHasPreviewed = false;
  prep.img.freeTransformQueuedDirect = false;
  useToolStore.getState().setTool(mode === 'free' ? 'freeTransform' : 'warp');
  useImageStore.setState({
    freeTransform: session,
    nodeMaskOverlay:
      useImageStore.getState().nodeMaskOverlay?.node === nodeId
        ? useImageStore.getState().nodeMaskOverlay
        : { node: nodeId, view: null, forViewRev: null, forViewLevel: null },
  });
  void requestNodeMaskOverlay(nodeId);
  return true;
}

/** 下部カプセルの `［自由変形｜ワープ］` タブを切り替える。 */
export function switchFreeTransformMode(nextMode: FreeTransformMode): boolean {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return startFreeTransform(nextMode);
  if (ft.mode === nextMode) return true;
  if (ft.target.kind === 'selectionPixels' && nextMode === 'warp') {
    notify(t.transform.warpDisabledSelectionPixels);
    return false;
  }
  const img = live();
  // 既存ノード再編集セッションから別種別へ切り替える場合は座標整合のため一度プレビューを掃除して再初期化
  if (
    (ft.target.kind === 'layer' &&
      (ft.target.existingTransformNode !== null || ft.target.existingWarpNode !== null)) ||
    (ft.target.kind === 'nodeMask' &&
      (ft.target.existingTransformNode !== null || ft.target.existingWarpNode !== null))
  ) {
    const returnTool = ft.returnTool;
    const targetKind = ft.target.kind;
    const maskNode = ft.target.kind === 'nodeMask' ? ft.target.node : null;
    const hadOverlay = ft.target.kind === 'nodeMask' ? ft.target.hadNodeOverlay : false;
    cancelFreeTransform();
    if (targetKind === 'nodeMask' && maskNode !== null) {
      const ok = startNodeMaskTransform(maskNode, nextMode);
      const cur = useImageStore.getState().freeTransform;
      if (ok && cur && cur.target.kind === 'nodeMask') {
        useImageStore.setState({
          freeTransform: {
            ...cur,
            returnTool,
            target: { ...cur.target, hadNodeOverlay: hadOverlay },
          },
        });
      }
      return ok;
    }
    const ok = startFreeTransform(nextMode);
    const cur = useImageStore.getState().freeTransform;
    if (ok && cur) {
      useImageStore.setState({ freeTransform: { ...cur, returnTool } });
    }
    return ok;
  }

  // 新規セッション同士のスムーズ切替（free → warp は現在の四隅を格子へ引き継ぎ可能）
  let nextSession: FreeTransformSession;
  if (nextMode === 'warp') {
    const projected = projectBoxCornersToRef(ft.corners, ft.boxRect, ft.refRect);
    const carryPoints =
      projected && !isIdentityQuad(projected)
        ? warpGridFromQuad(projected, ft.warpCols, ft.warpRows)
        : ft.warpPoints;
    nextSession = {
      ...ft,
      mode: 'warp',
      boxRect: ft.refRect,
      warpPoints: carryPoints,
      warpPreset: 'none',
      dragSnapshot: null,
      liveBadge: null,
    };
  } else {
    const boxRect = ft.target.kind === 'selectionMask' ? ft.target.initialBoxRect : ft.refRect;
    nextSession = {
      ...ft,
      mode: 'free',
      boxRect,
      pivotCanvas: quadCenter(quadToCanvas(ft.corners, boxRect)),
      dragSnapshot: null,
      liveBadge: null,
    };
  }
  if (img) {
    img.freeTransformPreviewGen++;
    img.pendingFreeTransformPreview = null;
    img.freeTransformPreviewInFlight = false;
    img.freeTransformPreviewFlyingSeq = null;
    removeDeferredFreeTransformPreviews(img);
  }
  useToolStore.getState().setTool(nextMode === 'free' ? 'freeTransform' : 'warp');
  useImageStore.setState({ freeTransform: nextSession });
  dispatchFreeTransformPreview(nextSession);
  return true;
}

/** ハンドル／制御点ドラッグ開始時のロールバック用スナップショットを保存する。 */
export function beginFreeTransformDrag(): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return;
  useImageStore.setState({
    freeTransform: {
      ...ft,
      dragSnapshot: {
        corners: [
          [ft.corners[0][0], ft.corners[0][1]],
          [ft.corners[1][0], ft.corners[1][1]],
          [ft.corners[2][0], ft.corners[2][1]],
          [ft.corners[3][0], ft.corners[3][1]],
        ],
        pivotCanvas: [ft.pivotCanvas[0], ft.pivotCanvas[1]],
        warpPoints: ft.warpPoints.map(([x, y]) => [x, y]),
        warpPreset: ft.warpPreset,
        skewYDeg: ft.skewYDeg,
      },
    },
  });
}

/** ハンドル／制御点ドラッグ終了（確定モード自体は維持し、ライブバッジのみ消す）。 */
export function endFreeTransformDrag(): void {
  const ft = useImageStore.getState().freeTransform;
  if (useImageStore.getState().activeSnapLines.length > 0) {
    useImageStore.setState({ activeSnapLines: [] });
  }
  if (!ft) return;
  if (ft.dragSnapshot === null && ft.liveBadge === null) return;
  useImageStore.setState({
    freeTransform: { ...ft, dragSnapshot: null, liveBadge: null },
  });
}

/** ドラッグ中の `Escape`：進行中の 1 ドラッグだけ巻き戻し、変形セッション自体は継続する。 */
export function cancelFreeTransformDrag(): boolean {
  const ft = useImageStore.getState().freeTransform;
  if (!ft?.dragSnapshot) return false;
  const snap = ft.dragSnapshot;
  const restored: FreeTransformSession = {
    ...ft,
    corners: snap.corners,
    pivotCanvas: snap.pivotCanvas,
    warpPoints: snap.warpPoints,
    warpPreset: snap.warpPreset,
    skewYDeg: snap.skewYDeg,
    dragSnapshot: null,
    liveBadge: null,
  };
  useImageStore.setState({ freeTransform: restored, activeSnapLines: [] });
  dispatchFreeTransformPreview(restored);
  return true;
}

/** 自由変形の四隅（および任意でピボット・バッジ）を更新しライブ仮更新を送る。 */
export function updateFreeTransformCorners(
  candidateCorners: Quad,
  options?: {
    pivotCanvas?: Vec2;
    liveBadge?: string | null;
    skewYDeg?: number;
    preserveOrientation?: boolean;
  },
): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'free') return;
  const clamped = clampQuadTransition(
    ft.corners,
    candidateCorners,
    ft.boxRect,
    ft.refRect,
    options?.preserveOrientation ?? true,
  );
  const next: FreeTransformSession = {
    ...ft,
    corners: clamped,
    pivotCanvas: options?.pivotCanvas ?? ft.pivotCanvas,
    liveBadge: options?.liveBadge !== undefined ? options.liveBadge : ft.liveBadge,
    skewYDeg: options?.skewYDeg !== undefined ? options.skewYDeg : ft.skewYDeg,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** 回転中心ピボット（キャンバスピクセル座標）を更新する。 */
export function updateFreeTransformPivot(pivotCanvas: Vec2, liveBadge?: string | null): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'free') return;
  if (!Number.isFinite(pivotCanvas[0]) || !Number.isFinite(pivotCanvas[1])) return;
  useImageStore.setState({
    freeTransform: {
      ...ft,
      pivotCanvas,
      liveBadge: liveBadge !== undefined ? liveBadge : ft.liveBadge,
    },
  });
}

/** 下部カプセル `回転°`・`［詳細 ▾］`（`X / Y / W / H / 傾け X / 傾け Y`）の数値入力を反映する。 */
export function updateFreeTransformField(patch: {
  x?: number;
  y?: number;
  w?: number;
  h?: number;
  angleDeg?: number;
  skewXDeg?: number;
  skewYDeg?: number;
}): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'free') return;
  const prevSkewY = ft.skewYDeg;
  let cq = quadToCanvas(ft.corners, ft.boxRect);
  let pivot = ft.pivotCanvas;
  let skewY = prevSkewY;
  let beforeSkewYCq: Quad | null = null;
  let targetSkewY: number | null = null;
  const cur = decomposeCanvasQuad(cq);

  if (patch.x !== undefined && Number.isFinite(patch.x)) {
    const dx = patch.x - cur.x;
    cq = translateCanvasQuad(cq, dx, 0);
    pivot = [pivot[0] + dx, pivot[1]];
  }
  if (patch.y !== undefined && Number.isFinite(patch.y)) {
    const dy = patch.y - cur.y;
    cq = translateCanvasQuad(cq, 0, dy);
    pivot = [pivot[0], pivot[1] + dy];
  }
  if (
    (patch.w !== undefined && Number.isFinite(patch.w)) ||
    (patch.h !== undefined && Number.isFinite(patch.h))
  ) {
    const targetW = patch.w !== undefined ? Math.max(1, patch.w) : cur.w;
    const targetH = patch.h !== undefined ? Math.max(1, patch.h) : cur.h;
    const sx = targetW / Math.max(1e-6, cur.w);
    const sy = targetH / Math.max(1e-6, cur.h);
    cq = scaleCanvasQuadInBasis(cq, quadCenter(cq), sx, sy);
  }
  if (patch.angleDeg !== undefined && Number.isFinite(patch.angleDeg)) {
    const deltaRad = ((patch.angleDeg - cur.angleDeg) * Math.PI) / 180;
    cq = rotateCanvasQuad(cq, pivot, deltaRad);
  }
  if (patch.skewXDeg !== undefined && Number.isFinite(patch.skewXDeg)) {
    const clampedSkewX = Math.max(-75, Math.min(75, patch.skewXDeg));
    const curSkewX = decomposeCanvasQuad(cq).skewXDeg;
    cq = shearCanvasQuadX(cq, curSkewX, clampedSkewX);
  }
  if (patch.skewYDeg !== undefined && Number.isFinite(patch.skewYDeg)) {
    const clampedSkewY = Math.max(-75, Math.min(75, patch.skewYDeg));
    beforeSkewYCq = cq;
    targetSkewY = clampedSkewY;
    cq = shearCanvasQuadY(cq, prevSkewY, clampedSkewY);
  }

  const nextQuad = canvasToQuad(cq, ft.boxRect);
  const clampedQuad = clampQuadTransition(ft.corners, nextQuad, ft.boxRect, ft.refRect, true);
  if (beforeSkewYCq !== null && targetSkewY !== null) {
    if (sameQuad(clampedQuad, nextQuad)) {
      skewY = targetSkewY;
    } else {
      const clampedCq = quadToCanvas(clampedQuad, ft.boxRect);
      const actualDeltaTanY = verticalSkewTanOf(clampedCq) - verticalSkewTanOf(beforeSkewYCq);
      const prevTanY = Math.tan((Math.max(-75, Math.min(75, prevSkewY)) * Math.PI) / 180);
      const rawY = (Math.atan(prevTanY + actualDeltaTanY) * 180) / Math.PI;
      const clampedY = Math.max(-75, Math.min(75, rawY));
      skewY = Object.is(clampedY, -0) ? 0 : clampedY;
    }
  }
  updateFreeTransformCorners(clampedQuad, { pivotCanvas: pivot, skewYDeg: skewY });
}

/** ワープ制御点 1 点を移動しライブ仮更新を送る。 */
export function updateWarpPoint(index: number, nextNormPt: Vec2, liveBadge?: string | null): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'warp') return;
  if (index < 0 || index >= ft.warpPoints.length) return;
  const cx = Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, nextNormPt[0]));
  const cy = Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, nextNormPt[1]));
  if (!Number.isFinite(cx) || !Number.isFinite(cy)) return;
  const nextPts = ft.warpPoints.map((p, i): [number, number] =>
    i === index ? [cx, cy] : [p[0], p[1]],
  );
  const next: FreeTransformSession = {
    ...ft,
    warpPoints: nextPts,
    warpPreset: 'none',
    liveBadge: liveBadge !== undefined ? liveBadge : ft.liveBadge,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** ワープの形プリセット（`なし`/`アーチ`/`マーカー`/`膨らみ`/`魚眼`/`波`）を適用する。 */
export function setFreeTransformWarpPreset(preset: WarpPresetId): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'warp') return;
  const nextPts = warpPresetGrid(preset, ft.warpCols, ft.warpRows, 0.5);
  const next: FreeTransformSession = {
    ...ft,
    warpPreset: preset,
    warpPoints: nextPts,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** ワープの格子分割数（`2×2` / `3×3` / `4×4`）を変更する。 */
export function setFreeTransformWarpGridSize(size: WarpGridSize): void {
  useToolStore.getState().setWarpGridSize(size);
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'warp') return;
  if (ft.warpCols === size && ft.warpRows === size) return;
  const nextPts =
    ft.warpPreset !== 'none'
      ? warpPresetGrid(ft.warpPreset, size, size, 0.5)
      : resampleWarpGrid(ft.warpCols, ft.warpRows, ft.warpPoints, size, size);
  const next: FreeTransformSession = {
    ...ft,
    warpCols: size,
    warpRows: size,
    warpPoints: nextPts,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** 自由変形／ワープの補間フィルタを変更する（設定記憶＋ライブ仮更新）。 */
export function setFreeTransformFilter(filter: EditWarpFilterDto): void {
  useToolStore.getState().setWarpFilter(filter);
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.filter === filter) return;
  const next: FreeTransformSession = { ...ft, filter };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** 自由変形／ワープの現在の変形を恒等へリセットする。 */
export function resetFreeTransform(): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return;
  if (ft.mode === 'free') {
    const cq = quadToCanvas(UNIT_QUAD, ft.boxRect);
    const next: FreeTransformSession = {
      ...ft,
      corners: UNIT_QUAD,
      pivotCanvas: quadCenter(cq),
      skewYDeg: 0,
      dragSnapshot: null,
      liveBadge: null,
    };
    useImageStore.setState({ freeTransform: next });
    dispatchFreeTransformPreview(next);
    return;
  }
  const next: FreeTransformSession = {
    ...ft,
    warpPoints: uniformWarpGrid(ft.warpCols, ft.warpRows),
    warpPreset: 'none',
    dragSnapshot: null,
    liveBadge: null,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** 矢印キーで自由変形四隅またはワープ全制御点を 1px（⇧ で 10px）移動する。 */
export function nudgeFreeTransform(key: string, shift: boolean): boolean {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return false;
  const step = shift ? 10 : 1;
  let dx = 0;
  let dy = 0;
  if (key === 'ArrowLeft') dx = -step;
  else if (key === 'ArrowRight') dx = step;
  else if (key === 'ArrowUp') dy = -step;
  else if (key === 'ArrowDown') dy = step;
  else return false;

  if (ft.mode === 'free') {
    const cq = translateCanvasQuad(quadToCanvas(ft.corners, ft.boxRect), dx, dy);
    const nextQuad = canvasToQuad(cq, ft.boxRect);
    const clamped = clampQuadTransition(ft.corners, nextQuad, ft.boxRect, ft.refRect, true);
    if (sameQuad(clamped, ft.corners)) return true;
    const actualCanvas = quadToCanvas(clamped, ft.boxRect);
    const prevCanvas = quadToCanvas(ft.corners, ft.boxRect);
    const adx = actualCanvas[0][0] - prevCanvas[0][0];
    const ady = actualCanvas[0][1] - prevCanvas[0][1];
    updateFreeTransformCorners(clamped, {
      pivotCanvas: [ft.pivotCanvas[0] + adx, ft.pivotCanvas[1] + ady],
    });
    return true;
  }

  const du = dx / Math.max(1e-9, ft.refRect.w);
  const dv = dy / Math.max(1e-9, ft.refRect.h);
  const nextPts = ft.warpPoints.map(([x, y]): [number, number] => [
    Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, x + du)),
    Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, y + dv)),
  ]);
  const next: FreeTransformSession = {
    ...ft,
    warpPoints: nextPts,
    warpPreset: 'none',
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
  return true;
}

/** 自由変形／ワープを 1 回の Undo で確定する（`［適用］`・`↵`）。未変更なら 0 操作で静かに閉じる。 */
export function confirmFreeTransform(): boolean {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return false;
  if (isFreeTransformUnchanged(ft)) {
    cancelFreeTransform();
    return true;
  }
  const img = live();
  const payload = buildFreeTransformPayload(ft, 'step');
  if (!payload) {
    cancelFreeTransform();
    return false;
  }

  // セッション終了（オーバーレイ復元・ツール復帰・プレビュー世代更新）
  const patch: Partial<ImageEditorState> = { freeTransform: null, activeSnapLines: [] };
  if (
    ft.target.kind === 'nodeMask' &&
    !ft.target.hadNodeOverlay &&
    useImageStore.getState().nodeMaskOverlay?.node === ft.target.node
  ) {
    nextNodeMaskSeq();
    patch.nodeMaskOverlay = null;
  }
  useImageStore.setState(patch);
  const tools = useToolStore.getState();
  if (tools.tool === 'freeTransform' || tools.tool === 'warp') {
    tools.setTool(ft.returnTool);
  }
  if (!img) return false;

  const prevGen = img.freeTransformPreviewGen;
  img.freeTransformPreviewGen++;
  img.pendingFreeTransformPreview = null;
  img.freeTransformPreviewInFlight = false;
  img.freeTransformPreviewFlyingSeq = null;
  img.freeTransformHasPreviewed = false;
  img.freeTransformQueuedDirect = false;
  removeDeferredFreeTransformPreviews(img, prevGen);

  if (payload.kind === 'selection') {
    void runSelectionOp(payload.op);
    img.ctx.syncPending();
    return true;
  }
  img.ctx.send([{ step: payload.step }]);
  img.ctx.syncPending();
  return true;
}

/** 自由変形／ワープを中止し、送信済み仮更新があれば `cancelPreview` で 0 汚染破棄する（`［やめる］`・`esc`・ツール切替・レイヤー切替・`beforeSteps`）。 */
export function cancelFreeTransform(): boolean {
  const ft = useImageStore.getState().freeTransform;
  const img = live();
  const hadRuntime = img
    ? img.freeTransformHasPreviewed ||
      img.freeTransformQueuedDirect ||
      img.pendingFreeTransformPreview !== null
    : false;
  if (!ft && !hadRuntime) return false;

  const patch: Partial<ImageEditorState> = { freeTransform: null, activeSnapLines: [] };
  if (
    ft &&
    ft.target.kind === 'nodeMask' &&
    !ft.target.hadNodeOverlay &&
    useImageStore.getState().nodeMaskOverlay?.node === ft.target.node
  ) {
    nextNodeMaskSeq();
    patch.nodeMaskOverlay = null;
  }
  if (ft) useImageStore.setState(patch);

  if (ft) {
    const tools = useToolStore.getState();
    if (tools.tool === 'freeTransform' || tools.tool === 'warp') {
      tools.setTool(ft.returnTool);
    }
  }

  if (img) {
    const prevGen = img.freeTransformPreviewGen;
    img.freeTransformPreviewGen++;
    img.pendingFreeTransformPreview = null;
    img.freeTransformPreviewInFlight = false;
    img.freeTransformPreviewFlyingSeq = null;
    removeDeferredFreeTransformPreviews(img, prevGen);
    const shouldCancelDoc = img.freeTransformQueuedDirect;
    const shouldCancelSel = ft?.target.kind === 'selectionMask' && img.freeTransformHasPreviewed;
    img.freeTransformHasPreviewed = false;
    img.freeTransformQueuedDirect = false;
    if (shouldCancelSel) {
      void runSelectionOp({ type: 'cancelPreview' });
    } else if (shouldCancelDoc) {
      img.ctx.send([{ step: { type: 'cancelPreview' } }]);
    }
    img.ctx.syncPending();
  }
  return true;
}
