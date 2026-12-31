/**
 * 自由変形・ワープのパラメータ解析・ペイロード生成・プレビュー送信・開始セッション構築ヘルパー。
 */

import type {
  EditOutsideFillDto,
  EditSelectionOpDto,
  EditSourceDto,
  EditStepDto,
  EditTransformCanvasDto,
  EditWarpFilterDto,
} from '../../../../ipc/edit';
import { notify } from '../../../../stores/noticeStore';
import { parseBackboneUnits } from '../../backboneUnits';
import { type EditorDoc, useEditorStore } from '../../editorStore';
import { paramsOf } from '../../opsCatalog';
import { readRect } from '../crop';
import {
  isIdentityWarp,
  projectBoxCornersToRef,
  type Quad,
  quadCenter,
  quadToCanvas,
  sameQuad,
  transformOutputBoundsExact,
  uniformWarpGrid,
  UNIT_QUAD,
  type Vec2,
  warpOutputBoundsExact,
} from '../freeTransformMath';
import {
  ancestorIsolatedGroupInfo,
  findLayer,
  hasDownstreamGeometryForBackground,
  hasDownstreamGeometryForLayer,
  isEffectivelyLocked,
  isLayerDocument,
  layerBodyDims,
  layerBodyOffset,
} from '../layerTransform';
import { type EditorTool, useToolStore } from '../toolStore';
import type { Rect } from '../viewMath';

import { cancelLayerBlend } from './layers';
import { imageLifecycle } from './lifecycle';
import { type ImageRuntime, isRetouchGateActive, opened } from './runtime';
import { runSelectionOp } from './selection';
import {
  defaultBrushFor,
  type EditorView,
  type FreeTransformMode,
  type FreeTransformSession,
  isMultiFrameImage,
  t,
  targetPixelFormat,
  useImageStore,
} from './state';

// ===== 自由変形（⌘T）・ワープ（制御格子）確定セッション（M24 段 5） =====

function parseQuadParam(raw: unknown): Quad | null {
  if (!Array.isArray(raw) || raw.length !== 4) return null;
  const pts: [number, number][] = [];
  for (const item of raw) {
    if (!Array.isArray(item) || item.length !== 2) return null;
    const x = item[0];
    const y = item[1];
    if (
      typeof x !== 'number' ||
      typeof y !== 'number' ||
      !Number.isFinite(x) ||
      !Number.isFinite(y)
    ) {
      return null;
    }
    pts.push([x, y]);
  }
  return [pts[0]!, pts[1]!, pts[2]!, pts[3]!];
}

export function parseWarpParams(raw: Record<string, unknown>): {
  cols: number;
  rows: number;
  points: [number, number][];
  canvas: EditTransformCanvasDto;
  outside: EditOutsideFillDto;
  filter: EditWarpFilterDto;
} | null {
  const cols = typeof raw.cols === 'number' && Number.isInteger(raw.cols) ? raw.cols : 3;
  const rows = typeof raw.rows === 'number' && Number.isInteger(raw.rows) ? raw.rows : 3;
  if (cols < 1 || cols > 8 || rows < 1 || rows > 8) return null;
  if (!Array.isArray(raw.points) || raw.points.length !== (cols + 1) * (rows + 1)) return null;
  const points: [number, number][] = [];
  for (const item of raw.points) {
    if (!Array.isArray(item) || item.length !== 2) return null;
    const x = item[0];
    const y = item[1];
    if (
      typeof x !== 'number' ||
      typeof y !== 'number' ||
      !Number.isFinite(x) ||
      !Number.isFinite(y)
    ) {
      return null;
    }
    points.push([x, y]);
  }
  const canvas: EditTransformCanvasDto = raw.canvas === 'expand' ? 'expand' : 'keep';
  const outside: EditOutsideFillDto =
    raw.outside === 'clamp' ? 'clamp' : raw.outside === 'mask' ? 'mask' : 'transparent';
  const filter: EditWarpFilterDto =
    raw.filter === 'nearest' ? 'nearest' : raw.filter === 'bilinear' ? 'bilinear' : 'lanczos3';
  return { cols, rows, points, canvas, outside, filter };
}

export function parseTransformParams(
  raw: Record<string, unknown>,
  defaultCanvas: EditTransformCanvasDto,
): {
  corners: Quad;
  canvas: EditTransformCanvasDto;
  outside: EditOutsideFillDto;
  filter: EditWarpFilterDto;
} | null {
  const corners = parseQuadParam(raw.corners);
  if (!corners) return null;
  const canvas: EditTransformCanvasDto =
    raw.canvas === 'expand' ? 'expand' : raw.canvas === 'keep' ? 'keep' : defaultCanvas;
  const outside: EditOutsideFillDto =
    raw.outside === 'clamp' ? 'clamp' : raw.outside === 'mask' ? 'mask' : 'transparent';
  const filter: EditWarpFilterDto =
    raw.filter === 'nearest' ? 'nearest' : raw.filter === 'bilinear' ? 'bilinear' : 'lanczos3';
  return { corners, canvas, outside, filter };
}

/** 既存 `image.transform` / `image.warp` ノード入力 0 の等倍寸法を復元する（Rust 申告値優先・テスト用フォールバック付き）。 */
function resolveTransformInputDims(
  nodeId: number,
  doc: EditorDoc,
  view: EditorView | null,
  source: EditSourceDto | null,
  layerHint: {
    transformBaseWidth?: number | null;
    transformBaseHeight?: number | null;
    width?: number | null;
    height?: number | null;
    clippedBase?: boolean;
    effectsPad?: [number, number, number, number] | null;
  } | null,
): { w: number; h: number } | null {
  if (
    layerHint?.transformBaseWidth != null &&
    layerHint.transformBaseHeight != null &&
    layerHint.transformBaseWidth > 0 &&
    layerHint.transformBaseHeight > 0
  ) {
    return { w: layerHint.transformBaseWidth, h: layerHint.transformBaseHeight };
  }
  const nodeInfo = view?.nodes.find((n) => n.id === nodeId);
  if (
    nodeInfo?.inWidth != null &&
    nodeInfo.inHeight != null &&
    nodeInfo.inWidth > 0 &&
    nodeInfo.inHeight > 0
  ) {
    return { w: nodeInfo.inWidth, h: nodeInfo.inHeight };
  }
  // テスト用モック等でのグラフフォールバック
  const node = doc.nodes[nodeId];
  const in0 = node?.inputs?.[0];
  if (in0) {
    if (in0.from === 'input' && in0.id === 0 && source?.kind === 'image') {
      return { w: source.width, h: source.height };
    }
    if (in0.from === 'node') {
      const up = doc.nodes[in0.id];
      if (up) {
        const upParams = paramsOf(up);
        if (
          (up.op === 'image.blank' || up.op === 'image.resize') &&
          typeof upParams.width === 'number' &&
          typeof upParams.height === 'number'
        ) {
          return { w: upParams.width, h: upParams.height };
        }
        if (up.op === 'image.crop') {
          const r = readRect(upParams.rect);
          if (r) return { w: r.w, h: r.h };
        }
      }
    }
  }
  if (layerHint) {
    const bodyDims = layerBodyDims({
      clippedBase: layerHint.clippedBase ?? false,
      effectsPad: layerHint.effectsPad ?? null,
      width: layerHint.width ?? null,
      height: layerHint.height ?? null,
    });
    if (bodyDims) return bodyDims;
  }
  if (view) return { w: view.fullWidth, h: view.fullHeight };
  return null;
}

/** 平坦メインチェーン（非レイヤー文書）末尾の単一消費・有効な `image.transform` または `image.warp` ID を探す。 */
function trailingBackboneOpNode(
  doc: EditorDoc,
  op: 'image.transform' | 'image.warp',
): number | null {
  const units = parseBackboneUnits(doc);
  const last = units[units.length - 1];
  if (!last) return null;
  const node = doc.nodes[last.repId];
  if (!node || node.op !== op || !node.enabled) return null;
  let consumers = 0;
  for (const id of doc.order) {
    const n = doc.nodes[id];
    if (!n?.inputs) continue;
    for (const inp of n.inputs) {
      if (inp.from === 'node' && inp.id === last.repId) consumers++;
    }
  }
  if (consumers > 0) return null;
  return last.repId;
}

/** 確定ノードマスクブランチの末尾が単一消費・有効な `image.transform` / `image.warp` なら ID を返す。 */
export function trailingNodeMaskOpNode(
  doc: EditorDoc,
  ownerId: number,
  op: 'image.transform' | 'image.warp',
): number | null {
  const owner = doc.nodes[ownerId];
  if (!owner?.inputs) return null;
  const maskPort =
    owner.op === 'layer.blend'
      ? owner.inputs[2]
      : owner.op === 'mask.fill' || owner.op === 'mask.erase'
        ? owner.inputs[1]
        : undefined;
  if (!maskPort || maskPort.from !== 'node') return null;
  const mn = doc.nodes[maskPort.id];
  if (!mn || mn.op !== op || !mn.enabled) return null;
  let consumers = 0;
  for (const id of doc.order) {
    const n = doc.nodes[id];
    if (!n?.inputs) continue;
    for (const inp of n.inputs) {
      if (inp.from === 'node' && inp.id === maskPort.id) consumers++;
    }
  }
  return consumers === 1 ? maskPort.id : null;
}

function sameWarpPoints(a: readonly Vec2[], b: readonly Vec2[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (Math.abs(a[i]![0] - b[i]![0]) > 1e-12 || Math.abs(a[i]![1] - b[i]![1]) > 1e-12) {
      return false;
    }
  }
  return true;
}

/** 現在の自由変形／ワープセッションから送信すべきステップ／選択操作を組み立てる。 */
export function buildFreeTransformPayload(
  ft: FreeTransformSession,
  commitMode: 'preview' | 'step',
): { kind: 'doc'; step: EditStepDto } | { kind: 'selection'; op: EditSelectionOpDto } | null {
  const cornersDto: [[number, number], [number, number], [number, number], [number, number]] = [
    [ft.corners[0][0], ft.corners[0][1]],
    [ft.corners[1][0], ft.corners[1][1]],
    [ft.corners[2][0], ft.corners[2][1]],
    [ft.corners[3][0], ft.corners[3][1]],
  ];
  const pointsDto: [number, number][] = ft.warpPoints.map(([x, y]) => [x, y]);

  if (ft.target.kind === 'layer') {
    if (ft.mode === 'free') {
      return {
        kind: 'doc',
        step: {
          type: 'setLayerFreeTransform',
          target: ft.target.paintTarget,
          corners: cornersDto,
          canvas: ft.target.canvas,
          outside: ft.target.outside,
          filter: ft.filter,
          commitMode,
        },
      };
    }
    return {
      kind: 'doc',
      step: {
        type: 'setLayerWarp',
        target: ft.target.paintTarget,
        cols: ft.warpCols,
        rows: ft.warpRows,
        points: pointsDto,
        canvas: ft.target.canvas,
        outside: ft.target.outside,
        filter: ft.filter,
        commitMode,
      },
    };
  }
  if (ft.target.kind === 'selectionPixels') {
    const projected = projectBoxCornersToRef(ft.corners, ft.boxRect, ft.refRect);
    if (!projected) return null;
    return {
      kind: 'doc',
      step: {
        type: 'transformSelectedPixels',
        target: ft.target.paintTarget,
        corners: [
          [projected[0][0], projected[0][1]],
          [projected[1][0], projected[1][1]],
          [projected[2][0], projected[2][1]],
          [projected[3][0], projected[3][1]],
        ],
        filter: ft.filter,
        commitMode,
      },
    };
  }
  if (ft.target.kind === 'selectionMask') {
    if (ft.mode === 'free') {
      const projected = projectBoxCornersToRef(ft.corners, ft.boxRect, ft.refRect);
      if (!projected) return null;
      return {
        kind: 'selection',
        op: {
          type: 'transform',
          corners: [
            [projected[0][0], projected[0][1]],
            [projected[1][0], projected[1][1]],
            [projected[2][0], projected[2][1]],
            [projected[3][0], projected[3][1]],
          ],
          filter: ft.filter,
          preview: commitMode === 'preview',
        },
      };
    }
    return {
      kind: 'selection',
      op: {
        type: 'warp',
        cols: ft.warpCols,
        rows: ft.warpRows,
        points: pointsDto,
        filter: ft.filter,
        preview: commitMode === 'preview',
      },
    };
  }
  // nodeMask
  if (ft.mode === 'free') {
    return {
      kind: 'doc',
      step: {
        type: 'transformNodeMask',
        node: ft.target.node,
        corners: cornersDto,
        filter: ft.filter,
        commitMode,
      },
    };
  }
  return {
    kind: 'doc',
    step: {
      type: 'warpNodeMask',
      node: ft.target.node,
      cols: ft.warpCols,
      rows: ft.warpRows,
      points: pointsDto,
      filter: ft.filter,
      commitMode,
    },
  };
}

/** 自由変形／ワープの現在値が開始時の状態と未変更か（未変更確定時は Undo を汚さない）。 */
export function isFreeTransformUnchanged(ft: FreeTransformSession): boolean {
  if (ft.filter !== ft.initialFilter) return false;
  if (ft.mode === 'free') {
    return sameQuad(ft.corners, ft.initialCorners);
  }
  if (ft.initialWarp) {
    return (
      ft.warpCols === ft.initialWarp.cols &&
      ft.warpRows === ft.initialWarp.rows &&
      sameWarpPoints(ft.warpPoints, ft.initialWarp.points)
    );
  }
  return isIdentityWarp(ft.warpCols, ft.warpRows, ft.warpPoints);
}

/** 単一スロットの未送信自由変形／ワープ仮更新があれば 1 件だけ送る。 */
export function flushFreeTransformPreview(img: ImageRuntime): void {
  if (img.freeTransformPreviewInFlight) return;
  const slot = img.pendingFreeTransformPreview;
  if (!slot || slot.gen !== img.freeTransformPreviewGen) {
    img.pendingFreeTransformPreview = null;
    return;
  }
  img.pendingFreeTransformPreview = null;
  const wasDeferred = isRetouchGateActive(img);
  const ok = img.ctx.send([
    {
      step: slot.step,
      tag: { kind: 'freeTransformPreview', gen: slot.gen },
    },
  ]);
  if (ok) {
    img.freeTransformHasPreviewed = true;
    img.freeTransformPreviewInFlight = true;
    if (!wasDeferred) {
      img.freeTransformQueuedDirect = true;
    }
  }
}

/** 保留 FIFO に未送出のまま残っている自由変形／ワープ仮更新バッチを除去する。 */
export function removeDeferredFreeTransformPreviews(img: ImageRuntime, gen?: number): void {
  if (img.deferredBatches.length === 0) return;
  img.deferredBatches = img.deferredBatches.filter(
    (b) =>
      !b.steps.some(
        (s) => s.tag?.kind === 'freeTransformPreview' && (gen === undefined || s.tag.gen === gen),
      ),
  );
}

/** 自由変形／ワープのライブ仮更新を単一スロット合流で送る（開始時と同一なら `cancelPreview` のみ）。 */
export function dispatchFreeTransformPreview(ft: FreeTransformSession): void {
  const img = opened();
  if (!img) return;
  if (ft.target.kind === 'selectionMask') {
    if (isFreeTransformUnchanged(ft)) {
      if (img.freeTransformHasPreviewed) {
        img.freeTransformHasPreviewed = false;
        void runSelectionOp({ type: 'cancelPreview' });
      }
      return;
    }
    const payload = buildFreeTransformPayload(ft, 'preview');
    if (payload?.kind === 'selection') {
      img.freeTransformHasPreviewed = true;
      void runSelectionOp(payload.op);
    }
    return;
  }

  // 文書ベース（layer / selectionPixels / nodeMask）
  if (isFreeTransformUnchanged(ft)) {
    const prevGen = img.freeTransformPreviewGen;
    img.freeTransformPreviewGen++;
    img.pendingFreeTransformPreview = null;
    img.freeTransformPreviewInFlight = false;
    img.freeTransformPreviewFlyingSeq = null;
    removeDeferredFreeTransformPreviews(img, prevGen);
    const shouldCancel = img.freeTransformQueuedDirect;
    img.freeTransformHasPreviewed = false;
    img.freeTransformQueuedDirect = false;
    if (shouldCancel) {
      img.ctx.send([{ step: { type: 'cancelPreview' } }]);
    }
    img.ctx.syncPending();
    return;
  }
  const payload = buildFreeTransformPayload(ft, 'preview');
  if (!payload || payload.kind !== 'doc') return;
  img.pendingFreeTransformPreview = { step: payload.step, gen: img.freeTransformPreviewGen };
  flushFreeTransformPreview(img);
}

/** 自由変形／ワープ起動前の共通クリーンアップと戻り先ツールの決定。 */
export function prepareFreeTransformStart(): {
  img: ImageRuntime;
  returnTool: EditorTool;
} | null {
  const img = opened();
  const es = useEditorStore.getState();
  if (!img || es.phase !== 'open') return null;
  const s = useImageStore.getState();
  if (s.crop) imageLifecycle().cancelCrop();
  if (s.perspective) imageLifecycle().cancelPerspective();
  if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
  if (s.whiteBalancePick) imageLifecycle().cancelWhiteBalancePick();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (s.compare) imageLifecycle().stopCompare();
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
  imageLifecycle().cancelLayerTransformDrag();
  imageLifecycle().sealLayerTransform();
  cancelLayerBlend();
  imageLifecycle().sealLayerBlend();
  if (useImageStore.getState().sourcePickMode) {
    useImageStore.setState({ sourcePickMode: false });
  }
  const tools = useToolStore.getState();
  const prevFt = useImageStore.getState().freeTransform;
  const fallback = defaultBrushFor(
    useImageStore.getState().pixelArt,
    targetPixelFormat(useImageStore.getState().view, useImageStore.getState().selectedLayerId),
  );
  const returnTool: EditorTool = prevFt
    ? prevFt.returnTool
    : tools.tool === 'freeTransform' ||
        tools.tool === 'warp' ||
        tools.tool === 'crop' ||
        tools.tool === 'perspective'
      ? fallback
      : tools.tool;
  return { img, returnTool };
}

/** レイヤー／背景／平坦メインチェーンを対象とする自由変形セッションを構築する（拒否時は案内を出して null）。 */
export function buildLayerFreeTransformSession(
  mode: FreeTransformMode,
  returnTool: EditorTool,
): FreeTransformSession | null {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const view = s.view;
  if (!view) {
    notify(t.transform.noBoundsBlocked);
    return null;
  }
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.framesUnavailable);
    return null;
  }
  const tools = useToolStore.getState();
  const defaultFilter = tools.warpFilter;
  const defaultGrid = tools.warpGridSize;

  // 1) 非レイヤー文書（平坦メインチェーン末尾）
  if (!isLayerDocument(view.layers)) {
    const existingT = mode === 'free' ? trailingBackboneOpNode(es.doc, 'image.transform') : null;
    const existingW = mode === 'warp' ? trailingBackboneOpNode(es.doc, 'image.warp') : null;
    let refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
    let corners: Quad = UNIT_QUAD;
    let warpCols: number = defaultGrid;
    let warpRows: number = defaultGrid;
    let warpPoints = uniformWarpGrid(warpCols, warpRows);
    let canvas: EditTransformCanvasDto = 'keep';
    let outside: EditOutsideFillDto = 'transparent';
    let filter: EditWarpFilterDto = defaultFilter;
    let initialWarp: FreeTransformSession['initialWarp'] = null;

    if (existingT !== null) {
      const node = es.doc.nodes[existingT];
      const parsed = node ? parseTransformParams(paramsOf(node), 'keep') : null;
      const inDims = resolveTransformInputDims(existingT, es.doc, view, es.source, null);
      if (parsed && inDims) {
        corners = parsed.corners;
        canvas = parsed.canvas;
        outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
        filter = parsed.filter;
        const { x0, y0 } = transformOutputBoundsExact(corners, inDims.w, inDims.h, canvas);
        refRect = { x: -x0, y: -y0, w: inDims.w, h: inDims.h };
      }
    } else if (existingW !== null) {
      const node = es.doc.nodes[existingW];
      const parsed = node ? parseWarpParams(paramsOf(node)) : null;
      const inDims = resolveTransformInputDims(existingW, es.doc, view, es.source, null);
      if (parsed && inDims) {
        warpCols = parsed.cols;
        warpRows = parsed.rows;
        warpPoints = parsed.points;
        canvas = parsed.canvas;
        outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
        filter = parsed.filter;
        initialWarp = {
          cols: parsed.cols,
          rows: parsed.rows,
          points: parsed.points.map(([x, y]) => [x, y]),
        };
        const { x0, y0 } = warpOutputBoundsExact(
          warpCols,
          warpRows,
          warpPoints,
          inDims.w,
          inDims.h,
          canvas,
        );
        refRect = { x: -x0, y: -y0, w: inDims.w, h: inDims.h };
      }
    }

    const cq = quadToCanvas(corners, refRect);
    return {
      mode,
      target: {
        kind: 'layer',
        paintTarget: { type: 'backboneTail' },
        canvas,
        outside,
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
      returnTool,
      dragSnapshot: null,
      liveBadge: null,
    };
  }

  const layers = view.layers!;

  // 2) レイヤー文書・背景選択中
  if (s.selectedLayerId === null) {
    if (hasDownstreamGeometryForBackground(layers, es.doc)) {
      notify(t.transform.downstreamGeometryBlocked);
      return null;
    }
    const existingT = mode === 'free' ? layers.rootTransformNode : null;
    const existingW = mode === 'warp' ? layers.rootWarpNode : null;
    const refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
    let corners: Quad = UNIT_QUAD;
    let warpCols: number = defaultGrid;
    let warpRows: number = defaultGrid;
    let warpPoints = uniformWarpGrid(warpCols, warpRows);
    let outside: EditOutsideFillDto = 'transparent';
    let filter: EditWarpFilterDto = defaultFilter;
    let initialWarp: FreeTransformSession['initialWarp'] = null;

    if (existingT !== null) {
      const node = es.doc.nodes[existingT];
      const parsed = node ? parseTransformParams(paramsOf(node), 'keep') : null;
      if (parsed) {
        corners = parsed.corners;
        outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
        filter = parsed.filter;
      }
    } else if (existingW !== null) {
      const node = es.doc.nodes[existingW];
      const parsed = node ? parseWarpParams(paramsOf(node)) : null;
      if (parsed) {
        warpCols = parsed.cols;
        warpRows = parsed.rows;
        warpPoints = parsed.points;
        outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
        filter = parsed.filter;
        initialWarp = {
          cols: parsed.cols,
          rows: parsed.rows,
          points: parsed.points.map(([x, y]) => [x, y]),
        };
      }
    }

    const cq = quadToCanvas(corners, refRect);
    return {
      mode,
      target: {
        kind: 'layer',
        paintTarget: { type: 'background' },
        canvas: 'keep',
        outside,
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
      returnTool,
      dragSnapshot: null,
      liveBadge: null,
    };
  }

  // 3) レイヤー文書・通常レイヤー選択中
  const layer = findLayer(layers, s.selectedLayerId);
  if (!layer) {
    notify(t.transform.noBoundsBlocked);
    return null;
  }
  if (isEffectivelyLocked(layers, layer)) {
    notify(t.transform.lockedBlocked);
    return null;
  }
  if (layer.kind === 'passThroughGroup') {
    notify(t.transform.passThroughBlocked);
    return null;
  }
  if (layer.kind === 'adjustment') {
    notify(t.transform.adjustmentBlocked);
    return null;
  }
  if (hasDownstreamGeometryForLayer(layers, es.doc, layer)) {
    notify(t.transform.downstreamGeometryBlocked);
    return null;
  }
  const anc = ancestorIsolatedGroupInfo(layers, layer);
  if (anc.hasResizedAncestor) {
    notify(t.transform.resizedGroupAncestorBlocked);
    return null;
  }

  const existingT = mode === 'free' ? layer.transformNode : null;
  const existingW = mode === 'warp' ? layer.warpNode : null;
  let refRect: Rect;
  let corners: Quad = UNIT_QUAD;
  let warpCols: number = defaultGrid;
  let warpRows: number = defaultGrid;
  let warpPoints = uniformWarpGrid(warpCols, warpRows);
  let canvas: EditTransformCanvasDto = 'expand';
  let outside: EditOutsideFillDto = 'transparent';
  let filter: EditWarpFilterDto = defaultFilter;
  let initialWarp: FreeTransformSession['initialWarp'] = null;

  const bodyOff = layerBodyOffset(layer);
  if (existingT !== null) {
    const node = es.doc.nodes[existingT];
    const parsed = node ? parseTransformParams(paramsOf(node), 'expand') : null;
    const inDims = resolveTransformInputDims(existingT, es.doc, view, es.source, layer);
    if (!inDims) {
      notify(t.transform.noBoundsBlocked);
      return null;
    }
    if (parsed) {
      corners = parsed.corners;
      canvas = parsed.canvas;
      outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
      filter = parsed.filter;
    }
    const { x0: prevX0, y0: prevY0 } = transformOutputBoundsExact(
      corners,
      inDims.w,
      inDims.h,
      canvas,
    );
    refRect = {
      x: anc.offsetX + bodyOff.x - prevX0,
      y: anc.offsetY + bodyOff.y - prevY0,
      w: inDims.w,
      h: inDims.h,
    };
  } else if (existingW !== null) {
    const node = es.doc.nodes[existingW];
    const parsed = node ? parseWarpParams(paramsOf(node)) : null;
    const inDims = resolveTransformInputDims(existingW, es.doc, view, es.source, layer);
    if (!inDims) {
      notify(t.transform.noBoundsBlocked);
      return null;
    }
    if (parsed) {
      warpCols = parsed.cols;
      warpRows = parsed.rows;
      warpPoints = parsed.points;
      canvas = parsed.canvas;
      outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
      filter = parsed.filter;
      initialWarp = {
        cols: parsed.cols,
        rows: parsed.rows,
        points: parsed.points.map(([x, y]) => [x, y]),
      };
    }
    const { x0: prevX0, y0: prevY0 } = warpOutputBoundsExact(
      warpCols,
      warpRows,
      warpPoints,
      inDims.w,
      inDims.h,
      canvas,
    );
    refRect = {
      x: anc.offsetX + bodyOff.x - prevX0,
      y: anc.offsetY + bodyOff.y - prevY0,
      w: inDims.w,
      h: inDims.h,
    };
  } else {
    const bodyDims = layerBodyDims(layer);
    if (!bodyDims) {
      notify(t.transform.noBoundsBlocked);
      return null;
    }
    refRect = {
      x: anc.offsetX + bodyOff.x,
      y: anc.offsetY + bodyOff.y,
      w: bodyDims.w,
      h: bodyDims.h,
    };
  }

  const cq = quadToCanvas(corners, refRect);
  return {
    mode,
    target: {
      kind: 'layer',
      paintTarget: { type: 'layer', node: layer.id },
      canvas,
      outside,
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
    returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };
}
