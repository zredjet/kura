/**
 * 定規目盛り計算・スナップ候補収集・矩形／点／リサイズ吸着の純粋計算（M27-1）。
 *
 * - DOM / Zustand に一切依存しないため、`node` Vitest プロジェクトで高速・決定的に検証できる。
 * - レイヤー矩形収集（`collectLayerSnapRects`）は `layerTransform.ts` の座標規約と 1:1 一致し、
 *   自レイヤー（グループ時は全子孫）・非表示レイヤー・調整／通過グループ・未確定寸法・
 *   下流変形あり／変形済み祖先グループ内レイヤーを厳格に除外する。
 */

import type { EditLayerSummaryDto, EditLayerTreeDto } from '../../../ipc/edit';
import { parseBackboneUnits } from '../backboneUnits';
import type { EditorDoc } from '../editorStore';
import { changesGeometry } from '../opsCatalog';
import {
  dragTransformResize,
  LAYER_DIM_MAX,
  LAYER_DIM_MIN,
  layerBodyDims,
  layerBodyOffset,
  type TransformHandle,
} from './layerTransform';
import { computeCreateBox } from './shapeParams';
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
  snappedX: boolean;
  snappedY: boolean;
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

/** キャンバスグリッドを描画・スナップ有効とみなす最小画面ピッチ（CSS px）。 */
export const GRID_MIN_SCREEN_STEP_PX = 4;
/** 1 軸あたりの最大描画グリッド本数（`GuidesOverlay` と `resolveActiveSnapContext` で共有）。 */
export const MAX_GRID_LINES_PER_AXIS = 400;

/**
 * 現在のズーム倍率・ステージ寸法でキャンバスグリッドが可視描画されるかを判定する。
 * `GuidesOverlay` の描画条件と `resolveActiveSnapContext` のグリッドスナップ有効条件を 100% 共有し、
 * 非表示グリッドへの見えない吸着（ファントムスナップ）を防ぐ。
 */
export function isGridDisplayable(
  gridSize: number,
  zoom: number,
  stageW: number,
  stageH: number,
): boolean {
  if (!Number.isFinite(gridSize) || gridSize <= 0 || !Number.isFinite(zoom) || zoom <= 0) {
    return false;
  }
  const screenStep = gridSize * zoom;
  if (screenStep < GRID_MIN_SCREEN_STEP_PX) return false;
  if (stageW > 0 && Math.ceil(stageW / screenStep) > MAX_GRID_LINES_PER_AXIS) return false;
  if (stageH > 0 && Math.ceil(stageH / screenStep) > MAX_GRID_LINES_PER_AXIS) return false;
  return true;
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

interface TreeIndex {
  byId: Map<number, EditLayerSummaryDto>;
  childrenByParent: Map<number, EditLayerSummaryDto[]>;
  groupKids: Map<number, EditLayerSummaryDto[]>;
  clipKids: Map<number, EditLayerSummaryDto[]>;
}

function buildTreeIndex(layers: EditLayerTreeDto): TreeIndex {
  const byId = new Map<number, EditLayerSummaryDto>();
  const childrenByParent = new Map<number, EditLayerSummaryDto[]>();
  const groupKids = new Map<number, EditLayerSummaryDto[]>();
  const clipKids = new Map<number, EditLayerSummaryDto[]>();
  for (const l of layers.layers) {
    byId.set(l.id, l);
    if (l.parent !== null) {
      const list = childrenByParent.get(l.parent);
      if (list) list.push(l);
      else childrenByParent.set(l.parent, [l]);
    }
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
  return { byId, childrenByParent, groupKids, clipKids };
}

/** 除外対象レイヤー ID（自身、およびグループドラッグ時は配下の全子孫）を O(N) で集める。 */
function collectExcludedLayerIds(
  excludeLayerId: number | null | undefined,
  index: TreeIndex,
): Set<number> {
  const excluded = new Set<number>();
  if (excludeLayerId == null) return excluded;
  excluded.add(excludeLayerId);
  const root = index.byId.get(excludeLayerId);
  if (!root || (root.kind !== 'passThroughGroup' && root.kind !== 'isolatedGroup')) {
    return excluded;
  }

  const stack: EditLayerSummaryDto[] = [...(index.groupKids.get(excludeLayerId) ?? [])];
  for (const child of index.childrenByParent.get(excludeLayerId) ?? []) {
    if (child.chain.type !== 'clip' && !excluded.has(child.id)) {
      stack.push(child);
    }
  }

  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (excluded.has(cur.id)) continue;
    excluded.add(cur.id);
    const gk = index.groupKids.get(cur.id);
    if (gk) stack.push(...gk);
    const ck = index.clipKids.get(cur.id);
    if (ck) stack.push(...ck);
    const pk = index.childrenByParent.get(cur.id);
    if (pk) {
      for (const child of pk) {
        if (!excluded.has(child.id)) stack.push(child);
      }
    }
  }

  return excluded;
}

interface DownstreamGeometryIndex {
  maxGeomRootChainIndex: number;
  maxGeomUnitIndex: number;
  unitIndexByNodeId: Map<number, number>;
}

function buildDownstreamGeometryIndex(
  layers: EditLayerTreeDto,
  doc: EditorDoc | null | undefined,
): DownstreamGeometryIndex | null {
  if (!doc) return null;
  let maxGeomRootChainIndex = -1;
  for (const other of layers.layers) {
    if (other.chain.type !== 'root') continue;
    const node = doc.nodes[other.id];
    const enabled = node ? node.enabled : other.visible;
    if (!enabled) continue;
    const op = node?.op ?? other.opName;
    if (op && changesGeometry(op) && other.indexInChain > maxGeomRootChainIndex) {
      maxGeomRootChainIndex = other.indexInChain;
    }
  }
  let maxGeomUnitIndex = -1;
  const unitIndexByNodeId = new Map<number, number>();
  if (doc.order.length > 0) {
    const units = parseBackboneUnits(doc);
    for (const u of units) {
      unitIndexByNodeId.set(u.repId, u.index);
      unitIndexByNodeId.set(u.primaryId, u.index);
      for (const nid of u.memberIds) {
        unitIndexByNodeId.set(nid, u.index);
      }
      if (u.kind === 'selectionTransform') continue;
      const rep = doc.nodes[u.repId];
      if (!rep || rep.enabled === false) continue;
      const primary = doc.nodes[u.primaryId];
      if (changesGeometry(rep.op) || (primary && changesGeometry(primary.op))) {
        if (u.index > maxGeomUnitIndex) {
          maxGeomUnitIndex = u.index;
        }
      }
    }
  }
  return { maxGeomRootChainIndex, maxGeomUnitIndex, unitIndexByNodeId };
}

/**
 * スナップ候補となる他レイヤーのキャンバス座標矩形を O(N) で収集する。
 *
 * 厳格に除外する対象：
 * 1. `excludeLayerId` 自身（グループの場合は配下子孫もすべて除外）
 * 2. 非表示レイヤー（自身またはいずれかの祖先が `!visible`）
 * 3. `adjustment`・`passThroughGroup`・`standalone`（実体の画像矩形を持たない）
 * 4. `width == null || height == null` または `<= 0`・非有限の未確定レイヤー
 * 5. `hasDownstreamTransform` / `resizeNode` / 変形ノードを持つレイヤー、変形済み祖先 `isolatedGroup` 内のレイヤー、
 *    および文書レベルの下流幾何操作（`image.crop` 等）の上流にあるレイヤー
 */
export function collectLayerSnapRects(
  layers: EditLayerTreeDto | null | undefined,
  excludeLayerId: number | null | undefined = null,
  mode: SnapLayerBox = 'body',
  doc: EditorDoc | null | undefined = null,
): Rect[] {
  if (!layers || layers.layers.length === 0) return [];
  const index = buildTreeIndex(layers);
  const excluded = collectExcludedLayerIds(excludeLayerId, index);
  const geomIndex = buildDownstreamGeometryIndex(layers, doc);
  const maxHops = layers.layers.length;

  const visMemo = new Map<number, boolean>();
  const isVisible = (layer: EditLayerSummaryDto): boolean => {
    const cached = visMemo.get(layer.id);
    if (cached !== undefined) return cached;
    const trail: EditLayerSummaryDto[] = [];
    let cur: EditLayerSummaryDto | undefined = layer;
    let res = true;
    let hops = 0;
    while (cur && hops <= maxHops) {
      hops++;
      const hit = visMemo.get(cur.id);
      if (hit !== undefined) {
        res = hit;
        break;
      }
      trail.push(cur);
      if (!cur.visible) {
        res = false;
        break;
      }
      cur = cur.parent !== null ? index.byId.get(cur.parent) : undefined;
    }
    for (const item of trail) visMemo.set(item.id, res);
    return res;
  };

  interface AncestorGroupInfo {
    offsetX: number;
    offsetY: number;
    invalid: boolean;
  }
  const ancMemo = new Map<number, AncestorGroupInfo>();
  const resolveAncestorGroup = (layer: EditLayerSummaryDto): AncestorGroupInfo => {
    const cached = ancMemo.get(layer.id);
    if (cached !== undefined) return cached;
    const chain: EditLayerSummaryDto[] = [];
    let cur: EditLayerSummaryDto | undefined = layer;
    let base: AncestorGroupInfo = { offsetX: 0, offsetY: 0, invalid: false };
    let hops = 0;
    while (cur && hops <= maxHops) {
      hops++;
      const hit = ancMemo.get(cur.id);
      if (hit !== undefined) {
        base = hit;
        break;
      }
      chain.push(cur);
      if (cur.parent === null) break;
      const parent = index.byId.get(cur.parent);
      if (!parent) break;
      cur = parent;
    }
    let accX = base.offsetX;
    let accY = base.offsetY;
    let accInvalid = base.invalid;
    for (let i = chain.length - 1; i >= 0; i--) {
      const node = chain[i]!;
      const pl = node.parent !== null ? index.byId.get(node.parent) : undefined;
      if (
        pl &&
        pl.kind === 'isolatedGroup' &&
        node.chain.type === 'group' &&
        node.chain.node === pl.id
      ) {
        if (
          pl.hasDownstreamTransform ||
          pl.resizeNode !== null ||
          pl.transformNode !== null ||
          pl.warpNode !== null ||
          pl.liquifyNode !== null
        ) {
          accInvalid = true;
        }
        const bodyOff = layerBodyOffset(pl);
        accX += bodyOff.x;
        accY += bodyOff.y;
      }
      ancMemo.set(node.id, { offsetX: accX, offsetY: accY, invalid: accInvalid });
    }
    return ancMemo.get(layer.id) ?? { offsetX: 0, offsetY: 0, invalid: false };
  };

  const rootMemo = new Map<number, EditLayerSummaryDto>();
  const resolveRootAncestor = (layer: EditLayerSummaryDto): EditLayerSummaryDto => {
    const cached = rootMemo.get(layer.id);
    if (cached !== undefined) return cached;
    const trail: EditLayerSummaryDto[] = [];
    let cur = layer;
    let root = layer;
    let hops = 0;
    while (hops <= maxHops) {
      hops++;
      const hit = rootMemo.get(cur.id);
      if (hit !== undefined) {
        root = hit;
        break;
      }
      trail.push(cur);
      if (cur.parent === null) {
        root = cur;
        break;
      }
      const parent = index.byId.get(cur.parent);
      if (!parent) {
        root = cur;
        break;
      }
      cur = parent;
    }
    for (const item of trail) rootMemo.set(item.id, root);
    return root;
  };

  const out: Rect[] = [];

  for (const layer of layers.layers) {
    if (excluded.has(layer.id)) continue;
    if (layer.standalone) continue;
    if (layer.kind === 'adjustment' || layer.kind === 'passThroughGroup') continue;
    if (!isVisible(layer)) continue;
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
      layer.resizeNode !== null ||
      layer.transformNode !== null ||
      layer.warpNode !== null ||
      layer.liquifyNode !== null
    ) {
      continue;
    }
    const anc = resolveAncestorGroup(layer);
    if (anc.invalid) continue;

    if (geomIndex) {
      const root = resolveRootAncestor(layer);
      if (root.chain.type === 'root' && root.indexInChain < geomIndex.maxGeomRootChainIndex) {
        continue;
      }
      if (doc && doc.nodes[root.id]) {
        const uIdx = geomIndex.unitIndexByNodeId.get(root.id);
        if (uIdx !== undefined && uIdx < geomIndex.maxGeomUnitIndex) {
          continue;
        }
      }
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
  doc?: EditorDoc | null;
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
    doc = null,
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
    const rects = collectLayerSnapRects(layers, excludeLayerId, snapLayerBox, doc);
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
 * 指定矩形（左・中・右 / 上・中・下）と厳密一致するスナップ補助線を再生成する。
 * 整数丸め後の最終確定矩形へ渡すことで、描画線と確定座標のズレをゼロにする。
 */
export function collectSnapLinesForRect(
  rect: Rect,
  candidates: SnapCandidateSet,
  axes?: SnapAxes,
): SnapGuideLine[] {
  const useX = axes?.x ?? true;
  const useY = axes?.y ?? true;
  const lines: SnapGuideLine[] = [];
  if (useX) {
    lines.push(
      ...collectAlignedAxisLines(
        [rect.x, rect.x + rect.w / 2, rect.x + rect.w],
        'x',
        candidates,
        rect.y,
        rect.y + rect.h,
      ),
    );
  }
  if (useY) {
    lines.push(
      ...collectAlignedAxisLines(
        [rect.y, rect.y + rect.h / 2, rect.y + rect.h],
        'y',
        candidates,
        rect.x,
        rect.x + rect.w,
      ),
    );
  }
  return lines;
}

/**
 * 指定点 `(x, y)` と厳密一致するスナップ補助線を再生成する（丸め・クランプ後の検証用）。
 */
export function collectSnapLinesForPoint(
  x: number,
  y: number,
  candidates: SnapCandidateSet,
  axes?: SnapAxes,
  spanRect?: Rect,
): SnapGuideLine[] {
  const useX = axes?.x ?? true;
  const useY = axes?.y ?? true;
  const spanXFrom = spanRect ? Math.min(spanRect.x, x) : x;
  const spanXTo = spanRect ? Math.max(spanRect.x + spanRect.w, x) : x;
  const spanYFrom = spanRect ? Math.min(spanRect.y, y) : y;
  const spanYTo = spanRect ? Math.max(spanRect.y + spanRect.h, y) : y;
  const lines: SnapGuideLine[] = [];
  if (useX) {
    lines.push(...collectAlignedAxisLines([x], 'x', candidates, spanYFrom, spanYTo));
  }
  if (useY) {
    lines.push(...collectAlignedAxisLines([y], 'y', candidates, spanXFrom, spanXTo));
  }
  return lines;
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

  const nextRect: Rect = { ...rect, x: rect.x + dx, y: rect.y + dy };
  const lines = collectSnapLinesForRect(nextRect, candidates, {
    x: rawDx !== null,
    y: rawDy !== null,
  });

  return { dx, dy, snappedX: rawDx !== null, snappedY: rawDy !== null, lines };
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

  const lines = collectSnapLinesForPoint(
    snappedX,
    snappedY,
    candidates,
    { x: rawDx !== null, y: rawDy !== null },
    spanRect,
  );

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

interface EligibleTarget {
  pos: number;
  source: SnapSource;
  priority: number;
}

function collectEligibleAxisTargets(
  val: number,
  axis: SnapAxis,
  candidates: SnapCandidateSet,
  thresholdImagePx: number,
): EligibleTarget[] {
  if (!Number.isFinite(thresholdImagePx) || thresholdImagePx < 0) return [];
  const out: EligibleTarget[] = [];
  const list = axis === 'x' ? candidates.x : candidates.y;
  for (const cand of list) {
    if (Math.abs(cand.pos - val) <= thresholdImagePx + TIE_EPS) {
      out.push({ pos: cand.pos, source: cand.source, priority: SOURCE_PRIORITY[cand.source] });
    }
  }
  if (candidates.grid) {
    const step = axis === 'x' ? candidates.grid.stepX : candidates.grid.stepY;
    const offset = axis === 'x' ? candidates.grid.offsetX : candidates.grid.offsetY;
    const kMin = Math.ceil((val - thresholdImagePx - offset - TIE_EPS) / step);
    const kMax = Math.floor((val + thresholdImagePx - offset + TIE_EPS) / step);
    if (kMax - kMin <= 64) {
      for (let k = kMin; k <= kMax; k++) {
        out.push({ pos: offset + k * step, source: 'grid', priority: SOURCE_PRIORITY.grid });
      }
    } else {
      const gPos = nearestGridPos(val, step, offset);
      if (Math.abs(gPos - val) <= thresholdImagePx + TIE_EPS) {
        out.push({ pos: gPos, source: 'grid', priority: SOURCE_PRIORITY.grid });
      }
    }
  }
  return out;
}

/**
 * 8 方向ハンドルによる軸平行リサイズをドラッグ中の辺に合わせてスナップする（`TransformOverlay` / `ShapeOverlay` 共用）。
 * - 縦横比固定（`lockAspect`）時は X/Y 双方の候補から等倍スケール `k` を生成し、
 *   `k <= 0`・最小／最大寸法（`w >= 1 && h >= 1` を同時に満たす比率維持下限）違反・
 *   結果ハンドル変位が `thresholdImagePx`（画面上 `snapThresholdPx`）を超える候補をすべて却下する。
 * - 返却する `lines` は常に整数丸め後の最終確定矩形 `rect` の実ドラッグ辺と厳密一致する線のみを含む。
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
  if (!Number.isFinite(thresholdImagePx) || thresholdImagePx < 0) {
    return { rect: rawRect, lines: [] };
  }
  const hasW = handle.includes('w');
  const hasE = handle.includes('e');
  const hasN = handle.includes('n');
  const hasS = handle.includes('s');
  const activeX = hasW || hasE;
  const activeY = hasN || hasS;

  const rawEdgeX = hasW ? rawRect.x : rawRect.x + rawRect.w;
  const rawEdgeY = hasN ? rawRect.y : rawRect.y + rawRect.h;

  const sx = Math.round(startRect.x);
  const sy = Math.round(startRect.y);
  const sw = Math.max(LAYER_DIM_MIN, Math.round(startRect.w));
  const sh = Math.max(LAYER_DIM_MIN, Math.round(startRect.h));

  const xTargets = activeX
    ? collectEligibleAxisTargets(rawEdgeX, 'x', candidates, thresholdImagePx)
    : [];
  const yTargets = activeY
    ? collectEligibleAxisTargets(rawEdgeY, 'y', candidates, thresholdImagePx)
    : [];

  if (xTargets.length === 0 && yTargets.length === 0) {
    return { rect: rawRect, lines: [] };
  }

  if (!lockAspect) {
    let bestDx = dx;
    let bestXMetric: AxisBest | null = null;
    for (const target of xTargets) {
      const candDx = hasW ? target.pos - sx : target.pos - (sx + sw);
      const testRect = dragTransformResize(startRect, handle, candDx, dy, false, fromCenter);
      const actualEdgeX = hasW ? testRect.x : testRect.x + testRect.w;
      if (Math.abs(actualEdgeX - target.pos) > ALIGN_EPS) continue;
      const disp = Math.abs(actualEdgeX - rawEdgeX);
      if (disp > thresholdImagePx + ALIGN_EPS) continue;
      if (isBetterSnap(disp, target.priority, target.pos, bestXMetric)) {
        bestXMetric = { delta: candDx, absDelta: disp, priority: target.priority, pos: target.pos };
        bestDx = candDx;
      }
    }

    let bestDy = dy;
    let bestYMetric: AxisBest | null = null;
    for (const target of yTargets) {
      const candDy = hasN ? target.pos - sy : target.pos - (sy + sh);
      const testRect = dragTransformResize(startRect, handle, dx, candDy, false, fromCenter);
      const actualEdgeY = hasN ? testRect.y : testRect.y + testRect.h;
      if (Math.abs(actualEdgeY - target.pos) > ALIGN_EPS) continue;
      const disp = Math.abs(actualEdgeY - rawEdgeY);
      if (disp > thresholdImagePx + ALIGN_EPS) continue;
      if (isBetterSnap(disp, target.priority, target.pos, bestYMetric)) {
        bestYMetric = { delta: candDy, absDelta: disp, priority: target.priority, pos: target.pos };
        bestDy = candDy;
      }
    }

    if (!bestXMetric && !bestYMetric) {
      return { rect: rawRect, lines: [] };
    }
    const rect = dragTransformResize(startRect, handle, bestDx, bestDy, false, fromCenter);
    const lines: SnapGuideLine[] = [];
    if (bestXMetric) {
      const snappedEdgeX = hasW ? rect.x : rect.x + rect.w;
      lines.push(
        ...collectAlignedAxisLines([snappedEdgeX], 'x', candidates, rect.y, rect.y + rect.h),
      );
    }
    if (bestYMetric) {
      const snappedEdgeY = hasN ? rect.y : rect.y + rect.h;
      lines.push(
        ...collectAlignedAxisLines([snappedEdgeY], 'y', candidates, rect.x, rect.x + rect.w),
      );
    }
    return { rect, lines };
  }

  // 縦横比固定（lockAspect = true）：X/Y の全候補から等倍スケール k を生成し、最小寸法・変位上限を共同検証する
  const kMin = Math.max(LAYER_DIM_MIN / sw, LAYER_DIM_MIN / sh);
  const kMax = Math.min(LAYER_DIM_MAX / sw, LAYER_DIM_MAX / sh);
  const ax = hasW ? sx + sw : sx;
  const ay = hasN ? sy + sh : sy;
  const cx = sx + sw / 2;
  const cy = sy + sh / 2;
  const scaleFactor = fromCenter ? 0.5 : 1;

  let winner: { rect: Rect; metric: AxisBest } | null = null;

  const evaluateUniformScale = (k: number, axis: SnapAxis, targetPos: number, priority: number) => {
    if (!Number.isFinite(k) || k <= 0 || k < kMin - 1e-9 || k > kMax + 1e-9) return;
    const matchedDx = hasW ? sw * (1 - k) * scaleFactor : hasE ? sw * (k - 1) * scaleFactor : 0;
    const matchedDy = hasN ? sh * (1 - k) * scaleFactor : hasS ? sh * (k - 1) * scaleFactor : 0;
    const candRect = dragTransformResize(startRect, handle, matchedDx, matchedDy, true, fromCenter);
    if (candRect.w < LAYER_DIM_MIN || candRect.h < LAYER_DIM_MIN) return;
    const resEdgeX = hasW ? candRect.x : candRect.x + candRect.w;
    const resEdgeY = hasN ? candRect.y : candRect.y + candRect.h;
    const actualTargetEdge = axis === 'x' ? resEdgeX : resEdgeY;
    if (Math.abs(actualTargetEdge - targetPos) > ALIGN_EPS) return;
    const dispX = activeX ? Math.abs(resEdgeX - rawEdgeX) : 0;
    const dispY = activeY ? Math.abs(resEdgeY - rawEdgeY) : 0;
    const handleDisp = Math.hypot(dispX, dispY);
    if (handleDisp > thresholdImagePx + ALIGN_EPS) return;
    if (isBetterSnap(handleDisp, priority, targetPos, winner?.metric ?? null)) {
      winner = {
        rect: candRect,
        metric: { delta: k, absDelta: handleDisp, priority, pos: targetPos },
      };
    }
  };

  for (const target of xTargets) {
    const k = fromCenter
      ? hasW
        ? (cx - target.pos) / (sw / 2)
        : (target.pos - cx) / (sw / 2)
      : hasW
        ? (ax - target.pos) / sw
        : (target.pos - ax) / sw;
    evaluateUniformScale(k, 'x', target.pos, target.priority);
  }
  for (const target of yTargets) {
    const k = fromCenter
      ? hasN
        ? (cy - target.pos) / (sh / 2)
        : (target.pos - cy) / (sh / 2)
      : hasN
        ? (ay - target.pos) / sh
        : (target.pos - ay) / sh;
    evaluateUniformScale(k, 'y', target.pos, target.priority);
  }

  if (!winner) {
    return { rect: rawRect, lines: [] };
  }

  const finalRect: Rect = (winner as { rect: Rect }).rect;
  const lines: SnapGuideLine[] = [];
  if (activeX) {
    const snappedEdgeX = hasW ? finalRect.x : finalRect.x + finalRect.w;
    lines.push(
      ...collectAlignedAxisLines(
        [snappedEdgeX],
        'x',
        candidates,
        finalRect.y,
        finalRect.y + finalRect.h,
      ),
    );
  }
  if (activeY) {
    const snappedEdgeY = hasN ? finalRect.y : finalRect.y + finalRect.h;
    lines.push(
      ...collectAlignedAxisLines(
        [snappedEdgeY],
        'y',
        candidates,
        finalRect.x,
        finalRect.x + finalRect.w,
      ),
    );
  }
  return { rect: finalRect, lines };
}

/**
 * 図形ボックス新規ドラッグ作成（`EditorCanvas`）のスナップ計算。
 * `shift`（正方形固定）および `alt`（中心展開）適用後の最終整数ボックス `computeCreateBox` と
 * 描画スナップ補助線を 0px 誤差で一致させる。
 */
export function snapCreateBox(input: {
  startX: number;
  startY: number;
  rawX: number;
  rawY: number;
  shift: boolean;
  alt: boolean;
  candidates: SnapCandidateSet;
  thresholdImagePx: number;
}): { curX: number; curY: number; box: Rect; lines: SnapGuideLine[] } {
  const { startX, startY, rawX, rawY, shift, alt, candidates, thresholdImagePx } = input;
  const rawBox = computeCreateBox(startX, startY, rawX, rawY, shift, alt);
  if (!Number.isFinite(thresholdImagePx) || thresholdImagePx < 0) {
    return { curX: rawX, curY: rawY, box: rawBox, lines: [] };
  }

  if (!shift) {
    const pt = snapPoint({
      x: rawX,
      y: rawY,
      candidates,
      thresholdImagePx,
      spanRect: rawBox,
    });
    const finalBox = computeCreateBox(startX, startY, pt.x, pt.y, false, alt);
    const draggedEdgeX = pt.x < startX ? finalBox.x : finalBox.x + finalBox.w;
    const draggedEdgeY = pt.y < startY ? finalBox.y : finalBox.y + finalBox.h;
    const lines: SnapGuideLine[] = [];
    if (pt.snappedX) {
      lines.push(
        ...collectAlignedAxisLines(
          [draggedEdgeX],
          'x',
          candidates,
          finalBox.y,
          finalBox.y + finalBox.h,
        ),
      );
    }
    if (pt.snappedY) {
      lines.push(
        ...collectAlignedAxisLines(
          [draggedEdgeY],
          'y',
          candidates,
          finalBox.x,
          finalBox.x + finalBox.w,
        ),
      );
    }
    return { curX: pt.x, curY: pt.y, box: finalBox, lines };
  }

  const signX = rawX < startX ? -1 : 1;
  const signY = rawY < startY ? -1 : 1;
  const rawSide = Math.max(Math.abs(rawX - startX), Math.abs(rawY - startY));
  const rawEdgeX = startX + signX * rawSide;
  const rawEdgeY = startY + signY * rawSide;

  const xTargets = collectEligibleAxisTargets(rawEdgeX, 'x', candidates, thresholdImagePx);
  const yTargets = collectEligibleAxisTargets(rawEdgeY, 'y', candidates, thresholdImagePx);

  let winner: { curX: number; curY: number; box: Rect; metric: AxisBest } | null = null;

  const evaluateSide = (side: number, axis: SnapAxis, targetPos: number, priority: number) => {
    if (!Number.isFinite(side) || side <= 0) return;
    const candX = startX + signX * side;
    const candY = startY + signY * side;
    const disp = Math.hypot(candX - rawEdgeX, candY - rawEdgeY);
    if (disp > thresholdImagePx + ALIGN_EPS) return;
    const candBox = computeCreateBox(startX, startY, candX, candY, true, alt);
    const draggedEdgeX = signX < 0 ? candBox.x : candBox.x + candBox.w;
    const draggedEdgeY = signY < 0 ? candBox.y : candBox.y + candBox.h;
    const actualTarget = axis === 'x' ? draggedEdgeX : draggedEdgeY;
    if (Math.abs(actualTarget - targetPos) > ALIGN_EPS) return;
    if (isBetterSnap(disp, priority, targetPos, winner?.metric ?? null)) {
      winner = {
        curX: candX,
        curY: candY,
        box: candBox,
        metric: { delta: side, absDelta: disp, priority, pos: targetPos },
      };
    }
  };

  for (const t of xTargets) {
    evaluateSide(signX * (t.pos - startX), 'x', t.pos, t.priority);
  }
  for (const t of yTargets) {
    evaluateSide(signY * (t.pos - startY), 'y', t.pos, t.priority);
  }

  if (!winner) {
    return { curX: rawX, curY: rawY, box: rawBox, lines: [] };
  }

  const win = winner as { curX: number; curY: number; box: Rect };
  const draggedEdgeX = signX < 0 ? win.box.x : win.box.x + win.box.w;
  const draggedEdgeY = signY < 0 ? win.box.y : win.box.y + win.box.h;
  const lines = [
    ...collectAlignedAxisLines([draggedEdgeX], 'x', candidates, win.box.y, win.box.y + win.box.h),
    ...collectAlignedAxisLines([draggedEdgeY], 'y', candidates, win.box.x, win.box.x + win.box.w),
  ];
  return { curX: win.curX, curY: win.curY, box: win.box, lines };
}

/**
 * 自由変形（`FreeTransformOverlay`）の軸平行・縦横比固定（`Shift`）隅ハンドルドラッグ用スナップ計算。
 * `anchor` 基準の等倍スケール `k >= minScale` のみ許可し、最終ハンドル位置の画面変位が閾値内の最良候補を返す。
 */
export function snapUniformScaleHandle(input: {
  anchor: readonly [number, number];
  startHandle: readonly [number, number];
  rawHandle: readonly [number, number];
  minScale: number;
  candidates: SnapCandidateSet;
  thresholdImagePx: number;
}): { handlePos: [number, number]; scale: number | null } {
  const { anchor, startHandle, rawHandle, minScale, candidates, thresholdImagePx } = input;
  const su0 = startHandle[0] - anchor[0];
  const sv0 = startHandle[1] - anchor[1];
  if (!Number.isFinite(thresholdImagePx) || thresholdImagePx < 0) {
    return { handlePos: [rawHandle[0], rawHandle[1]], scale: null };
  }

  const xTargets =
    Math.abs(su0) > 1e-6
      ? collectEligibleAxisTargets(rawHandle[0], 'x', candidates, thresholdImagePx)
      : [];
  const yTargets =
    Math.abs(sv0) > 1e-6
      ? collectEligibleAxisTargets(rawHandle[1], 'y', candidates, thresholdImagePx)
      : [];

  let winner: { pos: [number, number]; scale: number; metric: AxisBest } | null = null;

  const evaluateK = (k: number, targetPos: number, priority: number) => {
    if (!Number.isFinite(k) || k <= 0 || k < minScale - 1e-9) return;
    const hx = anchor[0] + su0 * k;
    const hy = anchor[1] + sv0 * k;
    const disp = Math.hypot(hx - rawHandle[0], hy - rawHandle[1]);
    if (disp > thresholdImagePx + ALIGN_EPS) return;
    if (isBetterSnap(disp, priority, targetPos, winner?.metric ?? null)) {
      winner = {
        pos: [hx, hy],
        scale: k,
        metric: { delta: k, absDelta: disp, priority, pos: targetPos },
      };
    }
  };

  for (const t of xTargets) {
    evaluateK((t.pos - anchor[0]) / su0, t.pos, t.priority);
  }
  for (const t of yTargets) {
    evaluateK((t.pos - anchor[1]) / sv0, t.pos, t.priority);
  }

  if (!winner) {
    return { handlePos: [rawHandle[0], rawHandle[1]], scale: null };
  }
  const win = winner as { pos: [number, number]; scale: number };
  return { handlePos: win.pos, scale: win.scale };
}

const PX_MAJOR_STEPS = [1, 2, 5, 10, 20, 25, 50, 100, 200, 250, 500, 1000, 2000, 5000, 10000];
const PCT_MAJOR_STEPS = [0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1, 2, 5, 10, 25, 50, 100, 200, 500];
const MIN_MAJOR_SCREEN_PX = 64;
const MIN_MINOR_SCREEN_PX = 6;
const MAX_RULER_TICKS = 2000;

function pickSubdivisions(majorStep: number, majorScreenPx: number): number {
  const scaled = majorStep < 1 ? Math.round(majorStep * 100) : majorStep;
  const candidates = scaled === 1 ? [1] : scaled === 2 ? [2, 1] : [10, 5, 2, 1];
  for (const sub of candidates) {
    if (scaled % sub !== 0 && scaled >= 10) continue;
    if (majorScreenPx / sub >= MIN_MINOR_SCREEN_PX) return sub;
  }
  return 1;
}

function formatPctTickLabel(pct: number, majorPct: number): string {
  const clean = Math.abs(pct) < 1e-9 ? 0 : pct;
  const decimals = majorPct < 0.1 ? 2 : majorPct < 1 ? 1 : 0;
  const text =
    decimals === 0 ? String(Math.round(clean)) : clean.toFixed(decimals).replace(/\.?0+$/, '');
  return `${text}%`;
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
        label: isMajor ? formatPctTickLabel(pct, majorPct) : null,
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
