/**
 * 図形 7 種・自由 3 次ベジェパス（`shape.render` v1）引数の正規化・直列化・幾何補助（M25 段 6）。
 *
 * Rust `crates/kura-engine/src/ops/shape/render.rs` の
 * `#[serde(rename_all = "camelCase", deny_unknown_fields)]` 契約および範囲境界と 1:1 一致する。
 */

import type { JsonValue } from '../../../ipc/bindings';
import type { EditLayerSummaryDto, EditLayerTreeDto, EditPointDto } from '../../../ipc/edit';
import { ancestorIsolatedGroupInfo, layerBodyOffset } from './layerTransform';
import {
  cloneVectorFill,
  normalizeVectorFill,
  serializeVectorFill,
  type VectorFillParams,
  type VectorStrokeJoin,
} from './textParams';
import type { ShapeTool } from './toolStore';
import type { Rect } from './viewMath';

export type VectorFillRule = 'nonZero' | 'evenOdd';
export type StrokeAlign = 'center' | 'inside' | 'outside';
export type StrokeCap = 'butt' | 'round' | 'square';

export interface BezierNodeParam {
  anchor: [number, number];
  handleIn: [number, number] | null;
  handleOut: [number, number] | null;
}

export interface VectorSubpathParam {
  closed: boolean;
  nodes: BezierNodeParam[];
}

export interface VectorPathParam {
  subpaths: VectorSubpathParam[];
  fillRule: VectorFillRule;
}

export type ShapeKindParam =
  | { kind: 'rect'; width: number; height: number }
  | { kind: 'roundedRect'; width: number; height: number; radius: number }
  | { kind: 'ellipse'; width: number; height: number }
  | { kind: 'polygon'; width: number; height: number; sides: number; rotationDeg: number }
  | {
      kind: 'star';
      width: number;
      height: number;
      points: number;
      innerRatio: number;
      rotationDeg: number;
    }
  | { kind: 'line'; x1: number; y1: number; x2: number; y2: number }
  | {
      kind: 'arrow';
      x1: number;
      y1: number;
      x2: number;
      y2: number;
      headLength: number;
      headWidth: number;
      startHead: boolean;
      endHead: boolean;
    }
  | { kind: 'path'; path: VectorPathParam };

export interface VectorStrokeParam {
  color: [number, number, number, number];
  width: number;
  align: StrokeAlign;
  cap: StrokeCap;
  join: VectorStrokeJoin;
  miterLimit: number;
  dash: number[];
  dashOffset: number;
}

export interface ShapeRenderParams {
  shape: ShapeKindParam;
  fill: VectorFillParams;
  stroke: VectorStrokeParam | null;
}

export const SHAPE_DIM_MIN = 1;
export const SHAPE_COORD_MAX = 32_768;
export const SHAPE_POLY_SIDES_MIN = 3;
export const SHAPE_POLY_SIDES_MAX = 64;
export const SHAPE_STAR_RATIO_MIN = 0.05;
export const SHAPE_STAR_RATIO_MAX = 0.95;
export const SHAPE_ROTATION_DEG_MAX = 360;
export const SHAPE_ARROW_HEAD_MIN = 2;
export const SHAPE_ARROW_HEAD_MAX = 500;
export const SHAPE_STROKE_WIDTH_MIN = 0;
export const SHAPE_STROKE_WIDTH_MAX = 500;
export const SHAPE_MITER_LIMIT_MIN = 1;
export const SHAPE_MITER_LIMIT_MAX = 100;
export const SHAPE_DASH_MAX_LEN = 16;
export const SHAPE_DASH_MIN_SUM = 1e-3;
export const SHAPE_DASH_OFFSET_MAX = 10_000;
export const SHAPE_MAX_VECTOR_SUBPATHS = 4_096;
export const SHAPE_MAX_VECTOR_NODES = 16_384;

export const VECTOR_FILL_RULES: readonly VectorFillRule[] = ['nonZero', 'evenOdd'];
export const STROKE_ALIGNS: readonly StrokeAlign[] = ['center', 'inside', 'outside'];
export const STROKE_CAPS: readonly StrokeCap[] = ['butt', 'round', 'square'];

export const DEFAULT_VECTOR_STROKE: VectorStrokeParam = {
  color: [0, 0, 0, 255],
  width: 2,
  align: 'center',
  cap: 'round',
  join: 'round',
  miterLimit: 4,
  dash: [],
  dashOffset: 0,
};

export const DEFAULT_SHAPE_PARAMS: ShapeRenderParams = {
  shape: { kind: 'rect', width: 200, height: 120 },
  fill: { kind: 'solid', color: [255, 255, 255, 255] },
  stroke: null,
};

function clampNum(v: number, lo: number, hi: number, fallback: number): number {
  if (!Number.isFinite(v)) return fallback;
  return Math.min(hi, Math.max(lo, v));
}

function clampInt(v: number, lo: number, hi: number, fallback: number): number {
  if (!Number.isFinite(v)) return fallback;
  return Math.min(hi, Math.max(lo, Math.round(v)));
}

function round2(v: number): number {
  return Math.round(v * 100) / 100;
}

function normalizeRgba(
  raw: unknown,
  fallback: readonly [number, number, number, number],
): [number, number, number, number] {
  if (!Array.isArray(raw) || raw.length !== 4) {
    return [fallback[0], fallback[1], fallback[2], fallback[3]];
  }
  return [
    clampInt(Number(raw[0]), 0, 255, fallback[0]),
    clampInt(Number(raw[1]), 0, 255, fallback[1]),
    clampInt(Number(raw[2]), 0, 255, fallback[2]),
    clampInt(Number(raw[3]), 0, 255, fallback[3]),
  ];
}

function normalizeCoordPair(raw: unknown): [number, number] | null {
  if (!Array.isArray(raw) || raw.length !== 2) return null;
  const x = Number(raw[0]);
  const y = Number(raw[1]);
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  return [
    clampNum(x, -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 0),
    clampNum(y, -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 0),
  ];
}

export function normalizeDashArray(raw: unknown): number[] {
  if (!Array.isArray(raw)) return [];
  const out: number[] = [];
  for (const item of raw) {
    const n = Number(item);
    if (!Number.isFinite(n)) continue;
    const clamped = clampNum(n, 0, SHAPE_COORD_MAX, 0);
    out.push(round2(clamped));
    if (out.length >= SHAPE_DASH_MAX_LEN) break;
  }
  const sum = out.reduce((acc, v) => acc + v, 0);
  if (sum < SHAPE_DASH_MIN_SUM) return [];
  return out;
}

export function parseDashInput(text: string): number[] {
  const parts = text
    .split(/[\s,、]+/)
    .map((s) => s.trim())
    .filter((s) => s.length > 0);
  if (parts.length === 0) return [];
  return normalizeDashArray(parts.map((s) => Number(s)));
}

export function formatDashInput(dash: readonly number[]): string {
  return dash.length > 0 ? dash.map((v) => String(round2(v))).join(', ') : '';
}

export function normalizeVectorPath(raw: unknown): VectorPathParam {
  if (!raw || typeof raw !== 'object') {
    return { subpaths: [], fillRule: 'nonZero' };
  }
  const rec = raw as { subpaths?: unknown; fillRule?: unknown };
  const fillRule: VectorFillRule = rec.fillRule === 'evenOdd' ? 'evenOdd' : 'nonZero';
  const subpaths: VectorSubpathParam[] = [];
  let totalNodes = 0;
  if (Array.isArray(rec.subpaths)) {
    for (const spRaw of rec.subpaths) {
      if (subpaths.length >= SHAPE_MAX_VECTOR_SUBPATHS) break;
      if (!spRaw || typeof spRaw !== 'object') continue;
      const sp = spRaw as { closed?: unknown; nodes?: unknown };
      const nodes: BezierNodeParam[] = [];
      if (Array.isArray(sp.nodes)) {
        for (const nRaw of sp.nodes) {
          if (totalNodes >= SHAPE_MAX_VECTOR_NODES) break;
          if (!nRaw || typeof nRaw !== 'object') continue;
          const nr = nRaw as { anchor?: unknown; handleIn?: unknown; handleOut?: unknown };
          const anchor = normalizeCoordPair(nr.anchor);
          if (!anchor) continue;
          nodes.push({
            anchor,
            handleIn: normalizeCoordPair(nr.handleIn),
            handleOut: normalizeCoordPair(nr.handleOut),
          });
          totalNodes++;
        }
      }
      subpaths.push({ closed: Boolean(sp.closed), nodes });
    }
  }
  return { subpaths, fillRule };
}

export function normalizeShapeKind(raw: unknown): ShapeKindParam {
  if (!raw || typeof raw !== 'object') return { kind: 'rect', width: 200, height: 120 };
  const r = raw as Record<string, unknown>;
  switch (r.kind) {
    case 'rect':
      return {
        kind: 'rect',
        width: clampNum(Number(r.width), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 200),
        height: clampNum(Number(r.height), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 120),
      };
    case 'roundedRect': {
      const width = clampNum(Number(r.width), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 200);
      const height = clampNum(Number(r.height), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 120);
      const radius = clampNum(Number(r.radius), 0, SHAPE_COORD_MAX, 16);
      return { kind: 'roundedRect', width, height, radius };
    }
    case 'ellipse':
      return {
        kind: 'ellipse',
        width: clampNum(Number(r.width), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 200),
        height: clampNum(Number(r.height), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 120),
      };
    case 'polygon':
      return {
        kind: 'polygon',
        width: clampNum(Number(r.width), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 200),
        height: clampNum(Number(r.height), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 200),
        sides: clampInt(Number(r.sides), SHAPE_POLY_SIDES_MIN, SHAPE_POLY_SIDES_MAX, 6),
        rotationDeg: clampNum(
          Number(r.rotationDeg ?? 0),
          -SHAPE_ROTATION_DEG_MAX,
          SHAPE_ROTATION_DEG_MAX,
          0,
        ),
      };
    case 'star':
      return {
        kind: 'star',
        width: clampNum(Number(r.width), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 200),
        height: clampNum(Number(r.height), SHAPE_DIM_MIN, SHAPE_COORD_MAX, 200),
        points: clampInt(Number(r.points), SHAPE_POLY_SIDES_MIN, SHAPE_POLY_SIDES_MAX, 5),
        innerRatio: clampNum(
          Number(r.innerRatio ?? 0.45),
          SHAPE_STAR_RATIO_MIN,
          SHAPE_STAR_RATIO_MAX,
          0.45,
        ),
        rotationDeg: clampNum(
          Number(r.rotationDeg ?? 0),
          -SHAPE_ROTATION_DEG_MAX,
          SHAPE_ROTATION_DEG_MAX,
          0,
        ),
      };
    case 'line':
      return {
        kind: 'line',
        x1: clampNum(Number(r.x1 ?? 0), -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 0),
        y1: clampNum(Number(r.y1 ?? 0), -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 0),
        x2: clampNum(Number(r.x2 ?? 160), -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 160),
        y2: clampNum(Number(r.y2 ?? 0), -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 0),
      };
    case 'arrow':
      return {
        kind: 'arrow',
        x1: clampNum(Number(r.x1 ?? 0), -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 0),
        y1: clampNum(Number(r.y1 ?? 0), -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 0),
        x2: clampNum(Number(r.x2 ?? 160), -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 160),
        y2: clampNum(Number(r.y2 ?? 0), -SHAPE_COORD_MAX, SHAPE_COORD_MAX, 0),
        headLength: clampNum(
          Number(r.headLength ?? 18),
          SHAPE_ARROW_HEAD_MIN,
          SHAPE_ARROW_HEAD_MAX,
          18,
        ),
        headWidth: clampNum(
          Number(r.headWidth ?? 14),
          SHAPE_ARROW_HEAD_MIN,
          SHAPE_ARROW_HEAD_MAX,
          14,
        ),
        startHead: Boolean(r.startHead),
        endHead: r.endHead === undefined ? true : Boolean(r.endHead),
      };
    case 'path':
      return { kind: 'path', path: normalizeVectorPath(r.path) };
    default:
      return { kind: 'rect', width: 200, height: 120 };
  }
}

export function normalizeVectorStroke(raw: unknown): VectorStrokeParam | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const width = clampNum(Number(r.width ?? 0), SHAPE_STROKE_WIDTH_MIN, SHAPE_STROKE_WIDTH_MAX, 0);
  if (width <= 0) return null;
  const align: StrokeAlign =
    r.align === 'inside' || r.align === 'outside' || r.align === 'center' ? r.align : 'center';
  const cap: StrokeCap =
    r.cap === 'round' || r.cap === 'square' || r.cap === 'butt' ? r.cap : 'butt';
  const join: VectorStrokeJoin =
    r.join === 'round' || r.join === 'bevel' || r.join === 'miter' ? r.join : 'miter';
  return {
    color: normalizeRgba(r.color, DEFAULT_VECTOR_STROKE.color),
    width,
    align,
    cap,
    join,
    miterLimit: clampNum(
      Number(r.miterLimit ?? 4),
      SHAPE_MITER_LIMIT_MIN,
      SHAPE_MITER_LIMIT_MAX,
      4,
    ),
    dash: normalizeDashArray(r.dash),
    dashOffset: clampNum(
      Number(r.dashOffset ?? 0),
      -SHAPE_DASH_OFFSET_MAX,
      SHAPE_DASH_OFFSET_MAX,
      0,
    ),
  };
}

/** `doc.nodes[shapeNode].params` から正規化済み `ShapeRenderParams` を読む。 */
export function parseShapeRenderParams(raw: unknown): ShapeRenderParams {
  if (!raw || typeof raw !== 'object') return cloneShapeRenderParams(DEFAULT_SHAPE_PARAMS);
  const r = raw as Record<string, unknown>;
  return {
    shape: normalizeShapeKind(r.shape),
    fill: normalizeVectorFill(r.fill),
    stroke: normalizeVectorStroke(r.stroke),
  };
}

export function cloneShapeKind(shape: ShapeKindParam): ShapeKindParam {
  if (shape.kind === 'path') {
    return {
      kind: 'path',
      path: {
        fillRule: shape.path.fillRule,
        subpaths: shape.path.subpaths.map((sp) => ({
          closed: sp.closed,
          nodes: sp.nodes.map((n) => ({
            anchor: [n.anchor[0], n.anchor[1]],
            handleIn: n.handleIn ? [n.handleIn[0], n.handleIn[1]] : null,
            handleOut: n.handleOut ? [n.handleOut[0], n.handleOut[1]] : null,
          })),
        })),
      },
    };
  }
  return { ...shape };
}

export function cloneShapeRenderParams(p: ShapeRenderParams): ShapeRenderParams {
  return {
    shape: cloneShapeKind(p.shape),
    fill: cloneVectorFill(p.fill),
    stroke: p.stroke ? { ...p.stroke, color: [...p.stroke.color], dash: [...p.stroke.dash] } : null,
  };
}

/** Rust `ShapeRenderParams`（`deny_unknown_fields`）へ厳密一致する JSON へ直列化する。 */
export function serializeShapeRenderParams(p: ShapeRenderParams): Record<string, JsonValue> {
  const norm = parseShapeRenderParams(p);
  let shapeJson: JsonValue;
  switch (norm.shape.kind) {
    case 'rect':
      shapeJson = { kind: 'rect', width: norm.shape.width, height: norm.shape.height };
      break;
    case 'roundedRect':
      shapeJson = {
        kind: 'roundedRect',
        width: norm.shape.width,
        height: norm.shape.height,
        radius: norm.shape.radius,
      };
      break;
    case 'ellipse':
      shapeJson = { kind: 'ellipse', width: norm.shape.width, height: norm.shape.height };
      break;
    case 'polygon':
      shapeJson = {
        kind: 'polygon',
        width: norm.shape.width,
        height: norm.shape.height,
        sides: norm.shape.sides,
        rotationDeg: norm.shape.rotationDeg,
      };
      break;
    case 'star':
      shapeJson = {
        kind: 'star',
        width: norm.shape.width,
        height: norm.shape.height,
        points: norm.shape.points,
        innerRatio: norm.shape.innerRatio,
        rotationDeg: norm.shape.rotationDeg,
      };
      break;
    case 'line':
      shapeJson = {
        kind: 'line',
        x1: norm.shape.x1,
        y1: norm.shape.y1,
        x2: norm.shape.x2,
        y2: norm.shape.y2,
      };
      break;
    case 'arrow':
      shapeJson = {
        kind: 'arrow',
        x1: norm.shape.x1,
        y1: norm.shape.y1,
        x2: norm.shape.x2,
        y2: norm.shape.y2,
        headLength: norm.shape.headLength,
        headWidth: norm.shape.headWidth,
        startHead: norm.shape.startHead,
        endHead: norm.shape.endHead,
      };
      break;
    case 'path':
      shapeJson = {
        kind: 'path',
        path: {
          fillRule: norm.shape.path.fillRule,
          subpaths: norm.shape.path.subpaths.map((sp) => ({
            closed: sp.closed,
            nodes: sp.nodes.map((n) => {
              const obj: Record<string, JsonValue> = { anchor: [n.anchor[0], n.anchor[1]] };
              if (n.handleIn) obj.handleIn = [n.handleIn[0], n.handleIn[1]];
              if (n.handleOut) obj.handleOut = [n.handleOut[0], n.handleOut[1]];
              return obj;
            }),
          })),
        },
      };
      break;
  }

  const out: Record<string, JsonValue> = {
    shape: shapeJson,
    fill: serializeVectorFill(norm.fill),
  };
  if (norm.stroke) {
    out.stroke = {
      color: [...norm.stroke.color],
      width: norm.stroke.width,
      align: norm.stroke.align,
      cap: norm.stroke.cap,
      join: norm.stroke.join,
      miterLimit: norm.stroke.miterLimit,
      dash: [...norm.stroke.dash],
      dashOffset: norm.stroke.dashOffset,
    };
  } else {
    out.stroke = null;
  }
  return out;
}

export function sameShapeRenderParams(a: ShapeRenderParams, b: ShapeRenderParams): boolean {
  return (
    JSON.stringify(serializeShapeRenderParams(a)) === JSON.stringify(serializeShapeRenderParams(b))
  );
}

/** 図形ツール ID から対応する `ShapeKindParam['kind']` を返す。 */
export function shapeToolToKind(
  tool: ShapeTool,
): 'rect' | 'roundedRect' | 'ellipse' | 'polygon' | 'star' | 'line' | 'arrow' {
  switch (tool) {
    case 'shapeRect':
      return 'rect';
    case 'shapeRoundedRect':
      return 'roundedRect';
    case 'shapeEllipse':
      return 'ellipse';
    case 'shapePolygon':
      return 'polygon';
    case 'shapeStar':
      return 'star';
    case 'shapeLine':
      return 'line';
    case 'shapeArrow':
      return 'arrow';
  }
}

/** `ShapeKindParam['kind']` から対応する図形ツール ID を返す（`path` は `null`）。 */
export function shapeKindToTool(kind: ShapeKindParam['kind']): ShapeTool | null {
  switch (kind) {
    case 'rect':
      return 'shapeRect';
    case 'roundedRect':
      return 'shapeRoundedRect';
    case 'ellipse':
      return 'shapeEllipse';
    case 'polygon':
      return 'shapePolygon';
    case 'star':
      return 'shapeStar';
    case 'line':
      return 'shapeLine';
    case 'arrow':
      return 'shapeArrow';
    case 'path':
      return null;
  }
}

/**
 * 図形レイヤーのローカル座標原点 `(0, 0)` のキャンバス座標を返す。
 * `effectsPad` 拡張を差し引いた本体オフセット `layerBodyOffset` から `shapeOrigin` を引くため、
 * 影や光彩が付いていても 0px ドリフトで図形本体と厳密一致する。
 */
export function shapeCanvasAnchor(
  layers: EditLayerTreeDto | null | undefined,
  layer: EditLayerSummaryDto,
): EditPointDto {
  const bodyOff = layerBodyOffset(layer);
  const anc = layers ? ancestorIsolatedGroupInfo(layers, layer) : { offsetX: 0, offsetY: 0 };
  const ox = layer.shapeOrigin?.[0] ?? 0;
  const oy = layer.shapeOrigin?.[1] ?? 0;
  return {
    x: bodyOff.x + anc.offsetX - ox,
    y: bodyOff.y + anc.offsetY - oy,
  };
}

/** 矩形系 5 種プリミティブ（`width` / `height` ベース）か。 */
export function isBoxShapeKind(
  shape: ShapeKindParam,
): shape is Extract<
  ShapeKindParam,
  { kind: 'rect' | 'roundedRect' | 'ellipse' | 'polygon' | 'star' }
> {
  return (
    shape.kind === 'rect' ||
    shape.kind === 'roundedRect' ||
    shape.kind === 'ellipse' ||
    shape.kind === 'polygon' ||
    shape.kind === 'star'
  );
}

/** 線分系 2 種プリミティブ（`x1, y1, x2, y2` ベース）か。 */
export function isLineShapeKind(
  shape: ShapeKindParam,
): shape is Extract<ShapeKindParam, { kind: 'line' | 'arrow' }> {
  return shape.kind === 'line' || shape.kind === 'arrow';
}

/** 45° 単位に吸着した終点座標を返す（線・矢印・ベジェハンドル `⇧` ドラッグ共用）。 */
export function snapAngle45(
  originX: number,
  originY: number,
  targetX: number,
  targetY: number,
): { x: number; y: number } {
  const dx = targetX - originX;
  const dy = targetY - originY;
  const len = Math.hypot(dx, dy);
  if (len < 1e-6) return { x: originX, y: originY };
  const step = Math.PI / 4;
  const angle = Math.round(Math.atan2(dy, dx) / step) * step;
  return {
    x: originX + Math.cos(angle) * len,
    y: originY + Math.sin(angle) * len,
  };
}

/** ドラッグ開始点・現在点から矩形系ドラッグ矩形を算出する（`⇧` 正方形、`⌥` 中心基準）。 */
export function computeCreateBox(
  startX: number,
  startY: number,
  curX: number,
  curY: number,
  shift: boolean,
  alt: boolean,
): Rect {
  let dx = curX - startX;
  let dy = curY - startY;
  if (shift) {
    const side = Math.max(Math.abs(dx), Math.abs(dy));
    dx = (dx < 0 ? -1 : 1) * side;
    dy = (dy < 0 ? -1 : 1) * side;
  }
  if (alt) {
    const x1 = startX - dx;
    const y1 = startY - dy;
    const x2 = startX + dx;
    const y2 = startY + dy;
    const x = Math.round(Math.min(x1, x2));
    const y = Math.round(Math.min(y1, y2));
    const w = Math.max(SHAPE_DIM_MIN, Math.round(Math.abs(x2 - x1)));
    const h = Math.max(SHAPE_DIM_MIN, Math.round(Math.abs(y2 - y1)));
    return { x, y, w, h };
  }
  const x2 = startX + dx;
  const y2 = startY + dy;
  const x = Math.round(Math.min(startX, x2));
  const y = Math.round(Math.min(startY, y2));
  const w = Math.max(SHAPE_DIM_MIN, Math.round(Math.abs(x2 - startX)));
  const h = Math.max(SHAPE_DIM_MIN, Math.round(Math.abs(y2 - startY)));
  return { x, y, w, h };
}

/** 星の最初の内径頂点（`i = 1`、Rust `shape/render.rs:887` と厳密一致）をローカル座標で返す。 */
export function starInnerHandleLocal(shape: Extract<ShapeKindParam, { kind: 'star' }>): {
  x: number;
  y: number;
} {
  const n = Math.max(
    SHAPE_POLY_SIDES_MIN,
    Math.min(SHAPE_POLY_SIDES_MAX, Math.round(shape.points)),
  );
  const cx = shape.width * 0.5;
  const cy = shape.height * 0.5;
  const rad = ((-90 + shape.rotationDeg + 180 / n) * Math.PI) / 180;
  return {
    x: cx + cx * shape.innerRatio * Math.cos(rad),
    y: cy + cy * shape.innerRatio * Math.sin(rad),
  };
}

/** 3 次ベジェサブパス群を SVG `<path d="...">` 文字列へ変換する（画面座標変換関数渡し）。 */
export function vectorPathToSvgD(
  subpaths: readonly VectorSubpathParam[],
  toScreenPt: (lx: number, ly: number) => { x: number; y: number },
): string {
  const segs: string[] = [];
  for (const sp of subpaths) {
    if (sp.nodes.length === 0) continue;
    const first = sp.nodes[0]!;
    const s0 = toScreenPt(first.anchor[0], first.anchor[1]);
    segs.push(`M ${s0.x} ${s0.y}`);
    for (let i = 1; i < sp.nodes.length; i++) {
      const prev = sp.nodes[i - 1]!;
      const cur = sp.nodes[i]!;
      const c1 = prev.handleOut
        ? toScreenPt(prev.anchor[0] + prev.handleOut[0], prev.anchor[1] + prev.handleOut[1])
        : toScreenPt(prev.anchor[0], prev.anchor[1]);
      const c2 = cur.handleIn
        ? toScreenPt(cur.anchor[0] + cur.handleIn[0], cur.anchor[1] + cur.handleIn[1])
        : toScreenPt(cur.anchor[0], cur.anchor[1]);
      const p = toScreenPt(cur.anchor[0], cur.anchor[1]);
      segs.push(`C ${c1.x} ${c1.y}, ${c2.x} ${c2.y}, ${p.x} ${p.y}`);
    }
    if (sp.closed && sp.nodes.length >= 2) {
      const last = sp.nodes[sp.nodes.length - 1]!;
      const c1 = last.handleOut
        ? toScreenPt(last.anchor[0] + last.handleOut[0], last.anchor[1] + last.handleOut[1])
        : toScreenPt(last.anchor[0], last.anchor[1]);
      const c2 = first.handleIn
        ? toScreenPt(first.anchor[0] + first.handleIn[0], first.anchor[1] + first.handleIn[1])
        : toScreenPt(first.anchor[0], first.anchor[1]);
      segs.push(`C ${c1.x} ${c1.y}, ${c2.x} ${c2.y}, ${s0.x} ${s0.y} Z`);
    }
  }
  return segs.join(' ');
}

/** ベクターパスの全サブパス合計アンカー点数を返す。 */
export function totalVectorPathNodes(path: VectorPathParam): number {
  let count = 0;
  for (const sp of path.subpaths) count += sp.nodes.length;
  return count;
}
