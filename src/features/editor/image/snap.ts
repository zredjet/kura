/**
 * 定規目盛り計算・スナップ候補収集・矩形／点／リサイズ吸着の純粋計算（M27-1）。
 *
 * - DOM / Zustand に一切依存しないため、`node` Vitest プロジェクトで高速・決定的に検証できる。
 * - レイヤー矩形収集（`collectLayerSnapRects`）は `layerTransform.ts` の座標規約と 1:1 一致し、
 *   自レイヤー（グループ時は全子孫）・非表示レイヤー・調整／通過グループ・未確定寸法・
 *   下流変形あり／変形済み祖先グループ内レイヤーを厳格に除外する。
 */

import type { EditLayerSummaryDto, EditLayerTreeDto } from '../../../ipc/edit';
import {
  ancestorIsolatedGroupInfo,
  dragTransformResize,
  isEffectivelyVisible,
  layerBodyDims,
  layerBodyOffset,
  type TransformHandle,
} from './layerTransform';
import type { Rect } from './viewMath';

/** ガイド線・スナップ線の軸（`x`＝垂直線、`y`＝水平線）。 */
export type SnapAxis = 'x' | 'y';

/** スナップ候補の発生元。 */
export type SnapSource = 'edge' | 'center' | 'grid' | 'guide' | 'layer';

/** 他レイヤーのスナップ対象矩形基準（`body`: 本体 / `visual`: 効果余白込み）。 */
export type SnapLayerBox = 'body' | 'visual';

/** 定規の表示単位。 */
export type RulerUnit = 'px' | 'percent';

/** セッションローカルのユーザーガイド線（等倍画像座標）。 */
export interface EditorGuide {
  id: string;
  axis: SnapAxis;
  /** 等倍画像座標（px）。`axis === 'x'` は垂直ガイドの X、`axis === 'y'` は水平ガイドの Y。 */
  pos: number;
}

/** スナップ対象の ON/OFF 設定。 */
export interface SnapTargets {
  edges: boolean;
  center: boolean;
  grid: boolean;
  guides: boolean;
  layers: boolean;
}

/** スナップ用グリッド定義（等倍画像座標）。 */
export interface SnapGrid {
  stepX: number;
  stepY: number;
  offsetX?: number;
  offsetY?: number;
}

/** 1 軸上のスナップ候補。 */
export interface SnapCandidate {
  axis: SnapAxis;
  pos: number;
  source: SnapSource;
  spanFrom: number;
  spanTo: number;
}

/** `collectSnapCandidates` の出力（O(1) 解析グリッドスナップ仕様を含む）。 */
export interface SnapCandidateSet {
  x: SnapCandidate[];
  y: SnapCandidate[];
  grid: {
    stepX: number;
    stepY: number;
    offsetX: number;
    offsetY: number;
    fullWidth: number;
    fullHeight: number;
  } | null;
}

/** キャンバス上へ描画するライブスナップ補助線（等倍画像座標）。 */
export interface SnapGuideLine {
  axis: SnapAxis;
  pos: number;
  from: number;
  to: number;
  source: SnapSource;
}

/** 軸ごとの有効フラグ。 */
export interface SnapAxes {
  x?: boolean;
  y?: boolean;
}

export interface SnapRectResult {
  dx: number;
  dy: number;
  lines: SnapGuideLine[];
}

export interface SnapPointResult {
  x: number;
  y: number;
  dx: number;
  dy: number;
  snappedX: boolean;
  snappedY: boolean;
  lines: SnapGuideLine[];
}

export interface RulerTick {
  imgPos: number;
  screenPos: number;
  kind: 'major' | 'mid' | 'minor';
  label: string | null;
}

const SOURCE_PRIORITY: Readonly<Record<SnapSource, number>> = {
  guide: 0,
  center: 1,
  edge: 2,
  layer: 3,
  grid: 4,
};

const TIE_EPS = 1e-6;
const ALIGN_EPS = 1e-4;

/** 自身が属する祖先 `isolatedGroup` 鎖に `hasDownstreamTransform` を持つ親があるか。 */
function hasTransformedGroupAncestor(
  layers: EditLayerTreeDto,
  layer: EditLayerSummaryDto,
  byId: ReadonlyMap<number, EditLayerSummaryDto>,
): boolean {
  let curChain = layer.chain;
  let curParent = layer.parent;
  let hops = 0;
  while (curParent !== null && hops <= layers.layers.length) {
    hops++;
    const pl = byId.get(curParent);
    if (!pl) break;
    if (pl.kind === 'isolatedGroup' && curChain.type === 'group' && curChain.node === curParent) {
      if (
        pl.hasDownstreamTransform ||
        pl.resizeNode !== null ||
        pl.transformNode !== null ||
        pl.warpNode !== null ||
        pl.liquifyNode !== null
      ) {
        return true;
      }
    }
    curChain = pl.chain;
    curParent = pl.parent;
  }
  return false;
}

/** 除外対象レイヤー ID（自身、およびグループドラッグ時は配下の全子孫）を集める。 */
function collectExcludedLayerIds(
  layers: EditLayerTreeDto,
  excludeLayerId: number | null | undefined,
  byId: ReadonlyMap<number, EditLayerSummaryDto>,
): Set<number> {
  const excluded = new Set<number>();
  if (excludeLayerId == null) return excluded;
  excluded.add(excludeLayerId);
  const root = byId.get(excludeLayerId);
  if (!root || (root.kind !== 'passThroughGroup' && root.kind !== 'isolatedGroup')) {
    return excluded;
  }

  const groupKids = new Map<number, EditLayerSummaryDto[]>();
  const clipKids = new Map<number, EditLayerSummaryDto[]>();
  for (const l of layers.layers) {
    if (l.chain.type === 'group') {
      const list = groupKids.get(l.chain.node);
      if (list) list.push(l);
      else groupKids.set(l.chain.node, [l]);
    } else if (l.chain.type === 'clip') {
      const list = clipKids.get(l.chain.node);
      if (list) list.push(l);
      else clipKids.set(l.chain.node, [l]);
    }
  }

  const stack: EditLayerSummaryDto[] = [...(groupKids.get(excludeLayerId) ?? [])];
  for (const l of layers.layers) {
    if (l.parent === excludeLayerId && l.chain.type !== 'clip' && !excluded.has(l.id)) {
      stack.push(l);
    }
  }

  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (excluded.has(cur.id)) continue;
    excluded.add(cur.id);
    const gk = groupKids.get(cur.id);
    if (gk) stack.push(...gk);
    const ck = clipKids.get(cur.id);
    if (ck) stack.push(...ck);
    for (const l of layers.layers) {
      if (l.parent === cur.id && !excluded.has(l.id)) stack.push(l);
    }
  }

  return excluded;
}

/**
 * スナップ候補となる他レイヤーのキャンバス座標矩形を収集する。
 *
 * 厳格に除外する対象：
 * 1. `excludeLayerId` 自身（グループの場合は配下子孫もすべて除外）
 * 2. 非表示レイヤー（自身またはいずれかの祖先が `!visible`）
 * 3. `adjustment`・`passThroughGroup`・`standalone`（実体の画像矩形を持たない）
 * 4. `width == null || height == null` または `<= 0`・非有限の未確定レイヤー
 * 5. `hasDownstreamTransform` / 変形ノードを持つレイヤー、および変形済み祖先 `isolatedGroup` 内のレイヤー
 */
export function collectLayerSnapRects(
  layers: EditLayerTreeDto | null | undefined,
  excludeLayerId: number | null | undefined = null,
  mode: SnapLayerBox = 'body',
): Rect[] {
  if (!layers || layers.layers.length === 0) return [];
  const byId = new Map(layers.layers.map((l) => [l.id, l]));
  const excluded = collectExcludedLayerIds(layers, excludeLayerId, byId);
  const out: Rect[] = [];

  for (const layer of layers.layers) {
    if (excluded.has(layer.id)) continue;
    if (layer.standalone) continue;
    if (layer.kind === 'adjustment' || layer.kind === 'passThroughGroup') continue;
    if (!isEffectivelyVisible(layers, layer)) continue;
    if (
      layer.width == null ||
      layer.height == null ||
      !Number.isFinite(layer.width) ||
      !Number.isFinite(layer.height) ||
      layer.width <= 0 ||
      layer.height <= 0 ||
      !Number.isFinite(layer.offset.x) ||
      !Number.isFinite(layer.offset.y)
    ) {
      continue;
    }
    if (
      layer.hasDownstreamTransform ||
      layer.transformNode !== null ||
      layer.warpNode !== null ||
      layer.liquifyNode !== null
    ) {
      continue;
    }
    const anc = ancestorIsolatedGroupInfo(layers, layer);
    if (anc.hasResizedAncestor || hasTransformedGroupAncestor(layers, layer, byId)) {
      continue;
    }

    if (mode === 'visual') {
      if (layer.clippedBase && layer.effectsPad) {
        const [padL, padT, padR, padB] = layer.effectsPad;
        out.push({
          x: layer.offset.x - padL + anc.offsetX,
          y: layer.offset.y - padT + anc.offsetY,
          w: layer.width + padL + padR,
          h: layer.height + padT + padB,
        });
      } else {
        out.push({
          x: layer.offset.x + anc.offsetX,
          y: layer.offset.y + anc.offsetY,
          w: layer.width,
          h: layer.height,
        });
      }
      continue;
    }

    const dims = layerBodyDims(layer);
    if (!dims) continue;
    const bodyOff = layerBodyOffset(layer);
    out.push({
      x: bodyOff.x + anc.offsetX,
      y: bodyOff.y + anc.offsetY,
      w: dims.w,
      h: dims.h,
    });
  }

  return out;
}

export interface CollectSnapCandidatesInput {
  fullWidth: number;
  fullHeight: number;
  guides?: readonly EditorGuide[];
  guidesVisible?: boolean;
  grid?: SnapGrid | null;
  layers?: EditLayerTreeDto | null;
  excludeLayerId?: number | null;
  snapTargets: SnapTargets;
  snapLayerBox?: SnapLayerBox;
}

/** キャンバス端・中心・ガイド・グリッド・他レイヤーからスナップ候補集合を組み立てる。 */
export function collectSnapCandidates(input: CollectSnapCandidatesInput): SnapCandidateSet {
  const {
    fullWidth,
    fullHeight,
    guides = [],
    guidesVisible = true,
    grid = null,
    layers = null,
    excludeLayerId = null,
    snapTargets,
    snapLayerBox = 'body',
  } = input;

  const x: SnapCandidate[] = [];
  const y: SnapCandidate[] = [];
  const hasCanvas =
    Number.isFinite(fullWidth) && Number.isFinite(fullHeight) && fullWidth > 0 && fullHeight > 0;

  if (hasCanvas && snapTargets.edges) {
    x.push(
      { axis: 'x', pos: 0, source: 'edge', spanFrom: 0, spanTo: fullHeight },
      { axis: 'x', pos: fullWidth, source: 'edge', spanFrom: 0, spanTo: fullHeight },
    );
    y.push(
      { axis: 'y', pos: 0, source: 'edge', spanFrom: 0, spanTo: fullWidth },
      { axis: 'y', pos: fullHeight, source: 'edge', spanFrom: 0, spanTo: fullWidth },
    );
  }

  if (hasCanvas && snapTargets.center) {
    x.push({ axis: 'x', pos: fullWidth / 2, source: 'center', spanFrom: 0, spanTo: fullHeight });
    y.push({ axis: 'y', pos: fullHeight / 2, source: 'center', spanFrom: 0, spanTo: fullWidth });
  }

  if (snapTargets.guides && guidesVisible) {
    for (const g of guides) {
      if (!Number.isFinite(g.pos)) continue;
      if (g.axis === 'x') {
        x.push({
          axis: 'x',
          pos: g.pos,
          source: 'guide',
          spanFrom: 0,
          spanTo: hasCanvas ? fullHeight : 0,
        });
      } else {
        y.push({
          axis: 'y',
          pos: g.pos,
          source: 'guide',
          spanFrom: 0,
          spanTo: hasCanvas ? fullWidth : 0,
        });
      }
    }
  }

  if (snapTargets.layers && layers) {
    const rects = collectLayerSnapRects(layers, excludeLayerId, snapLayerBox);
    for (const r of rects) {
      const yFrom = r.y;
      const yTo = r.y + r.h;
      const xFrom = r.x;
      const xTo = r.x + r.w;
      x.push(
        { axis: 'x', pos: r.x, source: 'layer', spanFrom: yFrom, spanTo: yTo },
        { axis: 'x', pos: r.x + r.w / 2, source: 'layer', spanFrom: yFrom, spanTo: yTo },
        { axis: 'x', pos: r.x + r.w, source: 'layer', spanFrom: yFrom, spanTo: yTo },
      );
      y.push(
        { axis: 'y', pos: r.y, source: 'layer', spanFrom: xFrom, spanTo: xTo },
        { axis: 'y', pos: r.y + r.h / 2, source: 'layer', spanFrom: xFrom, spanTo: xTo },
        { axis: 'y', pos: r.y + r.h, source: 'layer', spanFrom: xFrom, spanTo: xTo },
      );
    }
  }

  const normalizedGrid =
    snapTargets.grid &&
    grid !== null &&
    Number.isFinite(grid.stepX) &&
    grid.stepX > 0 &&
    Number.isFinite(grid.stepY) &&
    grid.stepY > 0
      ? {
          stepX: grid.stepX,
          stepY: grid.stepY,
          offsetX: Number.isFinite(grid.offsetX) ? (grid.offsetX ?? 0) : 0,
          offsetY: Number.isFinite(grid.offsetY) ? (grid.offsetY ?? 0) : 0,
          fullWidth: hasCanvas ? fullWidth : 0,
          fullHeight: hasCanvas ? fullHeight : 0,
        }
      : null;

  return { x, y, grid: normalizedGrid };
}

interface AxisBest {
  delta: number;
  absDelta: number;
  priority: number;
  pos: number;
}

function isBetterSnap(
  absDelta: number,
  priority: number,
  pos: number,
  best: AxisBest | null,
): boolean {
  if (!best) return true;
  if (absDelta < best.absDelta - TIE_EPS) return true;
  if (absDelta > best.absDelta + TIE_EPS) return false;
  if (priority !== best.priority) return priority < best.priority;
  return pos < best.pos;
}

function nearestGridPos(value: number, step: number, offset: number): number {
  return offset + Math.round((value - offset) / step) * step;
}

function findBestAxisDelta(
  anchors: readonly number[],
  axis: SnapAxis,
  candidates: SnapCandidateSet,
  thresholdImagePx: number,
): number | null {
  if (!Number.isFinite(thresholdImagePx) || thresholdImagePx < 0) return null;
  const list = axis === 'x' ? candidates.x : candidates.y;
  let best: AxisBest | null = null;

  for (const anchor of anchors) {
    for (const cand of list) {
      const delta = cand.pos - anchor;
      const absDelta = Math.abs(delta);
      if (absDelta > thresholdImagePx + TIE_EPS) continue;
      const prio = SOURCE_PRIORITY[cand.source];
      if (isBetterSnap(absDelta, prio, cand.pos, best)) {
        best = { delta, absDelta, priority: prio, pos: cand.pos };
      }
    }
    if (candidates.grid) {
      const step = axis === 'x' ? candidates.grid.stepX : candidates.grid.stepY;
      const offset = axis === 'x' ? candidates.grid.offsetX : candidates.grid.offsetY;
      const gPos = nearestGridPos(anchor, step, offset);
      const delta = gPos - anchor;
      const absDelta = Math.abs(delta);
      if (absDelta <= thresholdImagePx + TIE_EPS) {
        const prio = SOURCE_PRIORITY.grid;
        if (isBetterSnap(absDelta, prio, gPos, best)) {
          best = { delta, absDelta, priority: prio, pos: gPos };
        }
      }
    }
  }

  return best ? best.delta : null;
}

function collectAlignedAxisLines(
  snappedAnchors: readonly number[],
  axis: SnapAxis,
  candidates: SnapCandidateSet,
  objSpanFrom: number,
  objSpanTo: number,
): SnapGuideLine[] {
  const list = axis === 'x' ? candidates.x : candidates.y;
  const byPos = new Map<string, SnapGuideLine>();

  const record = (pos: number, source: SnapSource, spanFrom: number, spanTo: number) => {
    const key = String(Math.round(pos * 1000));
    const from = Math.min(spanFrom, objSpanFrom);
    const to = Math.max(spanTo, objSpanTo);
    const prev = byPos.get(key);
    if (!prev) {
      byPos.set(key, { axis, pos, from, to, source });
      return;
    }
    const nextSource =
      SOURCE_PRIORITY[source] < SOURCE_PRIORITY[prev.source] ? source : prev.source;
    byPos.set(key, {
      axis,
      pos: prev.pos,
      from: Math.min(prev.from, from),
      to: Math.max(prev.to, to),
      source: nextSource,
    });
  };

  for (const anchor of snappedAnchors) {
    for (const cand of list) {
      if (Math.abs(cand.pos - anchor) <= ALIGN_EPS) {
        record(cand.pos, cand.source, cand.spanFrom, cand.spanTo);
      }
    }
    if (candidates.grid) {
      const step = axis === 'x' ? candidates.grid.stepX : candidates.grid.stepY;
      const offset = axis === 'x' ? candidates.grid.offsetX : candidates.grid.offsetY;
      const gPos = nearestGridPos(anchor, step, offset);
      if (Math.abs(gPos - anchor) <= ALIGN_EPS) {
        const spanTo = axis === 'x' ? candidates.grid.fullHeight : candidates.grid.fullWidth;
        record(gPos, 'grid', 0, spanTo);
      }
    }
  }

  return [...byPos.values()];
}

/**
 * 矩形（左端・中央 X・右端 / 上端・中央 Y・下端）を X/Y 独立にスナップする。
 */
export function snapRect(input: {
  rect: Rect;
  candidates: SnapCandidateSet;
  thresholdImagePx: number;
  axes?: SnapAxes;
}): SnapRectResult {
  const { rect, candidates, thresholdImagePx, axes } = input;
  const useX = axes?.x ?? true;
  const useY = axes?.y ?? true;

  const xAnchors = [rect.x, rect.x + rect.w / 2, rect.x + rect.w];
  const yAnchors = [rect.y, rect.y + rect.h / 2, rect.y + rect.h];

  const rawDx = useX ? findBestAxisDelta(xAnchors, 'x', candidates, thresholdImagePx) : null;
  const rawDy = useY ? findBestAxisDelta(yAnchors, 'y', candidates, thresholdImagePx) : null;
  const dx = rawDx ?? 0;
  const dy = rawDy ?? 0;

  const lines: SnapGuideLine[] = [];
  const nextX = rect.x + dx;
  const nextY = rect.y + dy;

  if (rawDx !== null) {
    lines.push(
      ...collectAlignedAxisLines(
        [nextX, nextX + rect.w / 2, nextX + rect.w],
        'x',
        candidates,
        nextY,
        nextY + rect.h,
      ),
    );
  }
  if (rawDy !== null) {
    lines.push(
      ...collectAlignedAxisLines(
        [nextY, nextY + rect.h / 2, nextY + rect.h],
        'y',
        candidates,
        nextX,
        nextX + rect.w,
      ),
    );
  }

  return { dx, dy, lines };
}

/**
 * 単一点 `(x, y)` を X/Y 独立にスナップする（ガイド作成／移動・図形端点・リサイズ辺用）。
 */
export function snapPoint(input: {
  x: number;
  y: number;
  candidates: SnapCandidateSet;
  thresholdImagePx: number;
  axes?: SnapAxes;
  spanRect?: Rect;
}): SnapPointResult {
  const { x, y, candidates, thresholdImagePx, axes, spanRect } = input;
  const useX = axes?.x ?? true;
  const useY = axes?.y ?? true;

  const rawDx = useX ? findBestAxisDelta([x], 'x', candidates, thresholdImagePx) : null;
  const rawDy = useY ? findBestAxisDelta([y], 'y', candidates, thresholdImagePx) : null;
  const dx = rawDx ?? 0;
  const dy = rawDy ?? 0;
  const snappedX = x + dx;
  const snappedY = y + dy;

  const spanXFrom = spanRect ? Math.min(spanRect.x, snappedX) : snappedX;
  const spanXTo = spanRect ? Math.max(spanRect.x + spanRect.w, snappedX) : snappedX;
  const spanYFrom = spanRect ? Math.min(spanRect.y, snappedY) : snappedY;
  const spanYTo = spanRect ? Math.max(spanRect.y + spanRect.h, snappedY) : snappedY;

  const lines: SnapGuideLine[] = [];
  if (rawDx !== null) {
    lines.push(...collectAlignedAxisLines([snappedX], 'x', candidates, spanYFrom, spanYTo));
  }
  if (rawDy !== null) {
    lines.push(...collectAlignedAxisLines([snappedY], 'y', candidates, spanXFrom, spanXTo));
  }

  return {
    x: snappedX,
    y: snappedY,
    dx,
    dy,
    snappedX: rawDx !== null,
    snappedY: rawDy !== null,
    lines,
  };
}

/**
 * 8 方向ハンドルによる軸平行リサイズをドラッグ中の辺に合わせてスナップする（`TransformOverlay` / `ShapeOverlay` 共用）。
 * 縦横比固定時は吸着距離の短い軸を優先して比率を壊さずに辺を一致させる。
 */
export function snapResizeRect(input: {
  startRect: Rect;
  handle: TransformHandle;
  dx: number;
  dy: number;
  lockAspect: boolean;
  fromCenter: boolean;
  candidates: SnapCandidateSet;
  thresholdImagePx: number;
}): { rect: Rect; lines: SnapGuideLine[] } {
  const { startRect, handle, dx, dy, lockAspect, fromCenter, candidates, thresholdImagePx } = input;
  const rawRect = dragTransformResize(startRect, handle, dx, dy, lockAspect, fromCenter);
  const hasW = handle.includes('w');
  const hasE = handle.includes('e');
  const hasN = handle.includes('n');
  const hasS = handle.includes('s');

  const edgeX = hasW ? rawRect.x : rawRect.x + rawRect.w;
  const edgeY = hasN ? rawRect.y : rawRect.y + rawRect.h;

  const pt = snapPoint({
    x: edgeX,
    y: edgeY,
    candidates,
    thresholdImagePx,
    axes: { x: hasW || hasE, y: hasN || hasS },
    spanRect: rawRect,
  });

  if (!pt.snappedX && !pt.snappedY) {
    return { rect: rawRect, lines: [] };
  }

  const sx = Math.round(startRect.x);
  const sy = Math.round(startRect.y);
  const sw = Math.max(1, Math.round(startRect.w));
  const sh = Math.max(1, Math.round(startRect.h));

  if (!lockAspect) {
    const finalDx = pt.snappedX ? (hasW ? pt.x - sx : pt.x - (sx + sw)) : dx;
    const finalDy = pt.snappedY ? (hasN ? pt.y - sy : pt.y - (sy + sh)) : dy;
    const rect = dragTransformResize(startRect, handle, finalDx, finalDy, false, fromCenter);
    const lines: SnapGuideLine[] = [];
    if (pt.snappedX) {
      const snappedEdgeX = hasW ? rect.x : rect.x + rect.w;
      lines.push(
        ...collectAlignedAxisLines([snappedEdgeX], 'x', candidates, rect.y, rect.y + rect.h),
      );
    }
    if (pt.snappedY) {
      const snappedEdgeY = hasN ? rect.y : rect.y + rect.h;
      lines.push(
        ...collectAlignedAxisLines([snappedEdgeY], 'y', candidates, rect.x, rect.x + rect.w),
      );
    }
    return { rect, lines };
  }

  const useX = pt.snappedX && pt.snappedY ? Math.abs(pt.dx) <= Math.abs(pt.dy) : pt.snappedX;
  if (useX) {
    const finalDx = hasW ? pt.x - sx : pt.x - (sx + sw);
    const k = fromCenter
      ? hasW
        ? (sw - 2 * finalDx) / sw
        : (sw + 2 * finalDx) / sw
      : hasW
        ? (sw - finalDx) / sw
        : (sw + finalDx) / sw;
    const matchedDy =
      hasN || hasS
        ? fromCenter
          ? ((hasN ? 1 - k : k - 1) * sh) / 2
          : (hasN ? 1 - k : k - 1) * sh
        : 0;
    const rect = dragTransformResize(startRect, handle, finalDx, matchedDy, true, fromCenter);
    const snappedEdgeX = hasW ? rect.x : rect.x + rect.w;
    const lines = collectAlignedAxisLines([snappedEdgeX], 'x', candidates, rect.y, rect.y + rect.h);
    return { rect, lines };
  }

  const finalDy = hasN ? pt.y - sy : pt.y - (sy + sh);
  const k = fromCenter
    ? hasN
      ? (sh - 2 * finalDy) / sh
      : (sh + 2 * finalDy) / sh
    : hasN
      ? (sh - finalDy) / sh
      : (sh + finalDy) / sh;
  const matchedDx =
    hasW || hasE
      ? fromCenter
        ? ((hasW ? 1 - k : k - 1) * sw) / 2
        : (hasW ? 1 - k : k - 1) * sw
      : 0;
  const rect = dragTransformResize(startRect, handle, matchedDx, finalDy, true, fromCenter);
  const snappedEdgeY = hasN ? rect.y : rect.y + rect.h;
  const lines = collectAlignedAxisLines([snappedEdgeY], 'y', candidates, rect.x, rect.x + rect.w);
  return { rect, lines };
}

const PX_MAJOR_STEPS = [1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 5000, 10000];
const PCT_MAJOR_STEPS = [1, 2, 5, 10, 25, 50, 100, 200, 500];
const MIN_MAJOR_SCREEN_PX = 64;
const MIN_MINOR_SCREEN_PX = 6;
const MAX_RULER_TICKS = 2000;

function pickSubdivisions(majorStep: number, majorScreenPx: number): number {
  const candidates = majorStep === 1 ? [1] : majorStep === 2 ? [2, 1] : [10, 5, 2, 1];
  for (const sub of candidates) {
    if (majorStep % sub !== 0 && majorStep >= 10) continue;
    if (majorScreenPx / sub >= MIN_MINOR_SCREEN_PX) return sub;
  }
  return 1;
}

/**
 * 現在のビューポート変換（`offset`, `zoom`）と単位（`px` / `percent`）に応じた定規の目盛り列を算出する。
 */
export function computeRulerTicks(input: {
  offset: number;
  zoom: number;
  startScreen: number;
  endScreen: number;
  unit: RulerUnit;
  imageDim: number;
}): RulerTick[] {
  const { offset, zoom, startScreen, endScreen, unit, imageDim } = input;
  if (!Number.isFinite(offset) || !Number.isFinite(zoom) || zoom <= 0 || endScreen <= startScreen) {
    return [];
  }

  if (unit === 'percent') {
    if (!Number.isFinite(imageDim) || imageDim <= 0) return [];
    const pxPerPct = (imageDim / 100) * zoom;
    if (pxPerPct <= 0) return [];
    const majorPct =
      PCT_MAJOR_STEPS.find((s) => s * pxPerPct >= MIN_MAJOR_SCREEN_PX) ??
      PCT_MAJOR_STEPS[PCT_MAJOR_STEPS.length - 1]!;
    const sub = pickSubdivisions(majorPct, majorPct * pxPerPct);
    const minorPct = majorPct / sub;
    const minPct = ((startScreen - offset) / zoom / imageDim) * 100;
    const maxPct = ((endScreen - offset) / zoom / imageDim) * 100;
    const kStart = Math.floor(minPct / minorPct);
    const kEnd = Math.ceil(maxPct / minorPct);
    if (kEnd - kStart > MAX_RULER_TICKS) return [];

    const out: RulerTick[] = [];
    for (let k = kStart; k <= kEnd; k++) {
      const pct = k * minorPct;
      const imgPos = (pct / 100) * imageDim;
      const screenPos = offset + imgPos * zoom;
      if (screenPos < startScreen - 1 || screenPos > endScreen + 1) continue;
      const mod = ((k % sub) + sub) % sub;
      const isMajor = mod === 0;
      const isMid = !isMajor && sub % 2 === 0 && mod === sub / 2;
      out.push({
        imgPos,
        screenPos,
        kind: isMajor ? 'major' : isMid ? 'mid' : 'minor',
        label: isMajor ? `${Math.round(pct)}%` : null,
      });
    }
    return out;
  }

  const majorStep =
    PX_MAJOR_STEPS.find((s) => s * zoom >= MIN_MAJOR_SCREEN_PX) ??
    PX_MAJOR_STEPS[PX_MAJOR_STEPS.length - 1]!;
  const sub = pickSubdivisions(majorStep, majorStep * zoom);
  const minorStep = majorStep / sub;
  const minImg = (startScreen - offset) / zoom;
  const maxImg = (endScreen - offset) / zoom;
  const kStart = Math.floor(minImg / minorStep);
  const kEnd = Math.ceil(maxImg / minorStep);
  if (kEnd - kStart > MAX_RULER_TICKS) return [];

  const out: RulerTick[] = [];
  for (let k = kStart; k <= kEnd; k++) {
    const imgPos = k * minorStep;
    const screenPos = offset + imgPos * zoom;
    if (screenPos < startScreen - 1 || screenPos > endScreen + 1) continue;
    const mod = ((k % sub) + sub) % sub;
    const isMajor = mod === 0;
    const isMid = !isMajor && sub % 2 === 0 && mod === sub / 2;
    out.push({
      imgPos,
      screenPos,
      kind: isMajor ? 'major' : isMid ? 'mid' : 'minor',
      label: isMajor ? String(Math.round(imgPos)) : null,
    });
  }
  return out;
}

/** ガイド座標の読みやすい表示文字列（`px` または `%`）。 */
export function formatGuideCoord(pos: number, unit: RulerUnit, imageDim: number): string {
  if (unit === 'percent' && Number.isFinite(imageDim) && imageDim > 0) {
    const pct = Math.round((pos / imageDim) * 1000) / 10;
    const fixed = Number.isInteger(pct) ? String(pct) : pct.toFixed(1);
    return `${pct < 0 ? `−${fixed.slice(1)}` : fixed}%`;
  }
  const rounded = Math.round(pos * 10) / 10;
  const fixed = Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1);
  return `${rounded < 0 ? `−${fixed.slice(1)}` : fixed} px`;
}
