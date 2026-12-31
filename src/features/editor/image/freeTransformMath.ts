/**
 * 自由変形（`image.transform` v1）および制御格子ワープ（`image.warp` v1）の純粋幾何・補間計算（M24 段 5）。
 *
 * Rust 側 `kura-engine/src/imaging/warp.rs`・`ops/image/{transform,warp}.rs`・`layers/ops.rs` と 1:1 で一致する規則：
 * - 四隅 `corners = [TL, TR, BR, BL]` は対象矩形 `refRect` 正規化座標（各成分 `[-4.0, 5.0]`）。
 * - すべてのハンドル操作・回転は実キャンバスピクセル座標（`refW × refH`）で計算し、非正方形（3:2 等）画像でもシアー歪み 0。
 * - `⌘`＋隅ドラッグは凸性・同一向き・`[-4.0, 5.0]` 範囲（サブボックス選択時は親バッファ射影四隅も含む）を二分探索クランプで厳密保証し、
 *   エンジン `BadParams` 拒否を防ぐ。
 * - `canvas: expand` の出力原点 `(x0, y0)` 計算（自由変形は四隅 min/max、ワープは双 3 次 Bézier 16 制御点厳密凸包）を Rust と完全一致させ、
 *   既存 `transform_node` / `warp_node` 再編集および移動後再編集のドリフトを 0px に保つ。
 */

import type { EditTransformCanvasDto } from '../../../ipc/edit';
import type { Rect } from './viewMath';

/** 2 次元座標 `[x, y]`。 */
export type Vec2 = readonly [number, number];
/** 四隅 `[TL, TR, BR, BL]`（正規化またはキャンバスピクセル座標）。 */
export type Quad = readonly [Vec2, Vec2, Vec2, Vec2];

/** 自由変形・ワープの正規化座標下限・上限（Rust `TRANSFORM_COORD_MIN/MAX`, `WARP_COORD_MIN/MAX`）。 */
export const TRANSFORM_COORD_MIN = -4.0;
export const TRANSFORM_COORD_MAX = 5.0;

/** 遠近の補正（`image.perspective` `quad` モード）の正規化座標下限・上限（Rust `PERSPECTIVE_QUAD_MIN/MAX`）。 */
export const PERSPECTIVE_QUAD_MIN = -1.0;
export const PERSPECTIVE_QUAD_MAX = 2.0;

/** 恒等四隅 `[[0, 0], [1, 0], [1, 1], [0, 1]]`。 */
export const UNIT_QUAD: Quad = [
  [0, 0],
  [1, 0],
  [1, 1],
  [0, 1],
];

/** 自由変形の 8 ハンドル識別子。 */
export type FreeHandleId = 'tl' | 't' | 'tr' | 'r' | 'br' | 'b' | 'bl' | 'l';
export const FREE_CORNER_HANDLES = ['tl', 'tr', 'br', 'bl'] as const;
export const FREE_EDGE_HANDLES = ['t', 'r', 'b', 'l'] as const;
export const FREE_ALL_HANDLES: readonly FreeHandleId[] = [
  'tl',
  't',
  'tr',
  'r',
  'br',
  'b',
  'bl',
  'l',
];

/** ワープのプリセット種別（`none` は均一格子）。 */
export type WarpPresetId = 'none' | 'arch' | 'flag' | 'bulge' | 'fisheye' | 'wave';
export const WARP_PRESETS: readonly WarpPresetId[] = [
  'none',
  'arch',
  'flag',
  'bulge',
  'fisheye',
  'wave',
];

const IDENTITY_EPS = 1e-12;
const MIN_EDGE_LEN_SQ_UI = 1e-6;
const MIN_CROSS_UI = 1e-5;
export const MIN_PIXEL_SPAN = 2.0;

/** 自由変形が恒等か（Rust `ops::image::transform::is_identity` 互換）。 */
export function isIdentityQuad(corners: Quad): boolean {
  for (let i = 0; i < 4; i++) {
    const c = corners[i]!;
    const u = UNIT_QUAD[i]!;
    if (Math.abs(c[0] - u[0]) > IDENTITY_EPS || Math.abs(c[1] - u[1]) > IDENTITY_EPS) {
      return false;
    }
  }
  return true;
}

/** 2 つの四隅配列が実用上同一か。 */
export function sameQuad(a: Quad, b: Quad): boolean {
  for (let i = 0; i < 4; i++) {
    if (Math.abs(a[i]![0] - b[i]![0]) > 1e-12 || Math.abs(a[i]![1] - b[i]![1]) > 1e-12) {
      return false;
    }
  }
  return true;
}

/** 四隅の符号付き向き（`+1` = 時計回り／通常、`−1` = 反転、`0` = 非凸または退化）。 */
export function quadOrientation(corners: Quad): -1 | 0 | 1 {
  const edges: [number, number][] = [];
  for (let k = 0; k < 4; k++) {
    const p = corners[k]!;
    const q = corners[(k + 1) % 4]!;
    const dx = q[0] - p[0];
    const dy = q[1] - p[1];
    const lenSq = dx * dx + dy * dy;
    if (!Number.isFinite(lenSq) || lenSq < MIN_EDGE_LEN_SQ_UI) return 0;
    edges.push([dx, dy]);
  }
  let allPos = true;
  let allNeg = true;
  for (let k = 0; k < 4; k++) {
    const e0 = edges[k]!;
    const e1 = edges[(k + 1) % 4]!;
    const cross = e0[0] * e1[1] - e0[1] * e1[0];
    if (!Number.isFinite(cross)) return 0;
    if (cross <= MIN_CROSS_UI) allPos = false;
    if (cross >= -MIN_CROSS_UI) allNeg = false;
  }
  if (allPos) return 1;
  if (allNeg) return -1;
  return 0;
}

/** 四隅が Rust `validate_quad`（有限・`[-4.0, 5.0]`・厳密凸・非退化）を確実に満たすか。 */
export function isValidTransformQuad(corners: Quad, requiredOrientation?: -1 | 1): boolean {
  return isValidQuadInRange(corners, TRANSFORM_COORD_MIN, TRANSFORM_COORD_MAX, requiredOrientation);
}

/** 遠近の補正 `quad`（4 点正面化）が Rust `validate_quad(-1.0, 2.0)` を確実に満たすか。 */
export function isValidPerspectiveQuad(quad: Quad, requiredOrientation?: -1 | 1): boolean {
  return isValidQuadInRange(quad, PERSPECTIVE_QUAD_MIN, PERSPECTIVE_QUAD_MAX, requiredOrientation);
}

function isValidQuadInRange(
  corners: Quad,
  minCoord: number,
  maxCoord: number,
  requiredOrientation?: -1 | 1,
): boolean {
  for (const [x, y] of corners) {
    if (
      !Number.isFinite(x) ||
      !Number.isFinite(y) ||
      x < minCoord ||
      x > maxCoord ||
      y < minCoord ||
      y > maxCoord
    ) {
      return false;
    }
  }
  const orient = quadOrientation(corners);
  if (orient === 0) return false;
  if (requiredOrientation !== undefined && orient !== requiredOrientation) return false;
  return true;
}

/**
 * 遠近の補正 `quad` 候補が厳密凸・向き維持・`[-1.0, 2.0]` 範囲内かを検証し、
 * 無効なら直前の有効 `prevQuad` との線分上を二分探索して最遠の有効クアッドを返す。
 */
export function clampPerspectiveQuadTransition(prevQuad: Quad, candidateQuad: Quad): Quad {
  const prevOrient = quadOrientation(prevQuad);
  const reqOrient = prevOrient !== 0 ? prevOrient : undefined;
  const ok = (q: Quad): boolean => isValidPerspectiveQuad(q, reqOrient);
  if (ok(candidateQuad)) return candidateQuad;
  let lo = 0;
  let hi = 1;
  for (let iter = 0; iter < 24; iter++) {
    const mid = (lo + hi) * 0.5;
    const test: Quad = [
      [
        prevQuad[0][0] + (candidateQuad[0][0] - prevQuad[0][0]) * mid,
        prevQuad[0][1] + (candidateQuad[0][1] - prevQuad[0][1]) * mid,
      ],
      [
        prevQuad[1][0] + (candidateQuad[1][0] - prevQuad[1][0]) * mid,
        prevQuad[1][1] + (candidateQuad[1][1] - prevQuad[1][1]) * mid,
      ],
      [
        prevQuad[2][0] + (candidateQuad[2][0] - prevQuad[2][0]) * mid,
        prevQuad[2][1] + (candidateQuad[2][1] - prevQuad[2][1]) * mid,
      ],
      [
        prevQuad[3][0] + (candidateQuad[3][0] - prevQuad[3][0]) * mid,
        prevQuad[3][1] + (candidateQuad[3][1] - prevQuad[3][1]) * mid,
      ],
    ];
    if (ok(test)) lo = mid;
    else hi = mid;
  }
  if (lo === 0) return prevQuad;
  return [
    [
      prevQuad[0][0] + (candidateQuad[0][0] - prevQuad[0][0]) * lo,
      prevQuad[0][1] + (candidateQuad[0][1] - prevQuad[0][1]) * lo,
    ],
    [
      prevQuad[1][0] + (candidateQuad[1][0] - prevQuad[1][0]) * lo,
      prevQuad[1][1] + (candidateQuad[1][1] - prevQuad[1][1]) * lo,
    ],
    [
      prevQuad[2][0] + (candidateQuad[2][0] - prevQuad[2][0]) * lo,
      prevQuad[2][1] + (candidateQuad[2][1] - prevQuad[2][1]) * lo,
    ],
    [
      prevQuad[3][0] + (candidateQuad[3][0] - prevQuad[3][0]) * lo,
      prevQuad[3][1] + (candidateQuad[3][1] - prevQuad[3][1]) * lo,
    ],
  ];
}

/** 正規化四隅 → キャンバスピクセル四隅。 */
export function quadToCanvas(corners: Quad, rect: Rect): Quad {
  return [
    [rect.x + corners[0][0] * rect.w, rect.y + corners[0][1] * rect.h],
    [rect.x + corners[1][0] * rect.w, rect.y + corners[1][1] * rect.h],
    [rect.x + corners[2][0] * rect.w, rect.y + corners[2][1] * rect.h],
    [rect.x + corners[3][0] * rect.w, rect.y + corners[3][1] * rect.h],
  ];
}

/** キャンバスピクセル四隅 → 正規化四隅。 */
export function canvasToQuad(canvasQuad: Quad, rect: Rect): Quad {
  const w = Math.max(1e-9, rect.w);
  const h = Math.max(1e-9, rect.h);
  return [
    [(canvasQuad[0][0] - rect.x) / w, (canvasQuad[0][1] - rect.y) / h],
    [(canvasQuad[1][0] - rect.x) / w, (canvasQuad[1][1] - rect.y) / h],
    [(canvasQuad[2][0] - rect.x) / w, (canvasQuad[2][1] - rect.y) / h],
    [(canvasQuad[3][0] - rect.x) / w, (canvasQuad[3][1] - rect.y) / h],
  ];
}

/** 2 つの矩形が一致するか（サブボックス投影省略判定）。 */
export function sameRectF(a: Rect, b: Rect): boolean {
  return (
    Math.abs(a.x - b.x) < 1e-9 &&
    Math.abs(a.y - b.y) < 1e-9 &&
    Math.abs(a.w - b.w) < 1e-9 &&
    Math.abs(a.h - b.h) < 1e-9
  );
}

/**
 * 単位正方形 `[0, 1]²` の 4 隅を `dst = [TL, TR, BR, BL]` へコピーする 3×3 ホモグラフィ行列（9 要素、行優先）を閉形式で求める。
 * 退化していれば `null`。
 */
export function solveUnitSquareHomography(dst: Quad): readonly number[] | null {
  const [x0, y0] = dst[0];
  const [x1, y1] = dst[1];
  const [x2, y2] = dst[2];
  const [x3, y3] = dst[3];
  const dx1 = x1 - x2;
  const dy1 = y1 - y2;
  const dx2 = x3 - x2;
  const dy2 = y3 - y2;
  const sx = x0 - x1 + x2 - x3;
  const sy = y0 - y1 + y2 - y3;
  const det = dx1 * dy2 - dx2 * dy1;
  if (!Number.isFinite(det) || Math.abs(det) < 1e-12) return null;
  const g = (sx * dy2 - dx2 * sy) / det;
  const h = (dx1 * sy - sx * dy1) / det;
  const a = x1 - x0 + g * x1;
  const b = x3 - x0 + h * x3;
  const c = x0;
  const d = y1 - y0 + g * y1;
  const e = y3 - y0 + h * y3;
  const f = y0;
  return [a, b, c, d, e, f, g, h, 1];
}

/**
 * 選択範囲サブボックス `boxRect` 上の変形（`boxCorners`）と幾何学的に等価な、
 * ターゲットバッファ矩形 `refRect` 上の正規化四隅 `targetCorners` を計算する。
 * 射影分母が消失線へ近づく・非凸・範囲外のときは `null`。
 */
export function projectBoxCornersToRef(
  boxCorners: Quad,
  boxRect: Rect,
  refRect: Rect,
): Quad | null {
  if (sameRectF(boxRect, refRect)) {
    return isValidTransformQuad(boxCorners) ? boxCorners : null;
  }
  const boxCanvas = quadToCanvas(boxCorners, boxRect);
  const H = solveUnitSquareHomography(boxCanvas);
  if (!H) return null;
  const [a, b, c, d, e, f, g, h] = H as [
    number,
    number,
    number,
    number,
    number,
    number,
    number,
    number,
    number,
  ];
  const bw = Math.max(1e-9, boxRect.w);
  const bh = Math.max(1e-9, boxRect.h);
  const rw = Math.max(1e-9, refRect.w);
  const rh = Math.max(1e-9, refRect.h);
  const refCanvasPts: Vec2[] = [
    [refRect.x, refRect.y],
    [refRect.x + refRect.w, refRect.y],
    [refRect.x + refRect.w, refRect.y + refRect.h],
    [refRect.x, refRect.y + refRect.h],
  ];
  // 中心の射影分母で符号・消失線マージンを正規化する
  const wc = g * 0.5 + h * 0.5 + 1;
  if (!Number.isFinite(wc) || Math.abs(wc) < 1e-6) return null;
  const out: [number, number][] = [];
  for (const [rx, ry] of refCanvasPts) {
    const u = (rx - boxRect.x) / bw;
    const v = (ry - boxRect.y) / bh;
    const w = g * u + h * v + 1;
    if (!Number.isFinite(w) || w * wc <= 1e-3 * wc * wc) return null;
    const px = (a * u + b * v + c) / w;
    const py = (d * u + e * v + f) / w;
    out.push([(px - refRect.x) / rw, (py - refRect.y) / rh]);
  }
  const target: Quad = [out[0]!, out[1]!, out[2]!, out[3]!];
  if (!isValidTransformQuad(target)) return null;
  return target;
}

/**
 * 候補 `boxCorners` が `boxRect` と `refRect` の双方で有効（凸・向き維持・範囲内）かを検証し、
 * 無効なら直前の有効 `prevBoxCorners` との線分上を二分探索して最遠の有効点を返す。
 */
export function clampQuadTransition(
  prevBoxCorners: Quad,
  candidateBoxCorners: Quad,
  boxRect: Rect,
  refRect: Rect,
  preserveOrientation = true,
): Quad {
  const prevOrient = quadOrientation(prevBoxCorners);
  const reqOrient = preserveOrientation && prevOrient !== 0 ? prevOrient : undefined;
  const ok = (q: Quad): boolean => {
    if (!isValidTransformQuad(q, reqOrient)) return false;
    const target = projectBoxCornersToRef(q, boxRect, refRect);
    if (!target) return false;
    if (reqOrient !== undefined && quadOrientation(target) !== reqOrient) return false;
    return true;
  };
  if (ok(candidateBoxCorners)) return candidateBoxCorners;
  let lo = 0;
  let hi = 1;
  for (let iter = 0; iter < 24; iter++) {
    const mid = (lo + hi) * 0.5;
    const test: Quad = [
      [
        prevBoxCorners[0][0] + (candidateBoxCorners[0][0] - prevBoxCorners[0][0]) * mid,
        prevBoxCorners[0][1] + (candidateBoxCorners[0][1] - prevBoxCorners[0][1]) * mid,
      ],
      [
        prevBoxCorners[1][0] + (candidateBoxCorners[1][0] - prevBoxCorners[1][0]) * mid,
        prevBoxCorners[1][1] + (candidateBoxCorners[1][1] - prevBoxCorners[1][1]) * mid,
      ],
      [
        prevBoxCorners[2][0] + (candidateBoxCorners[2][0] - prevBoxCorners[2][0]) * mid,
        prevBoxCorners[2][1] + (candidateBoxCorners[2][1] - prevBoxCorners[2][1]) * mid,
      ],
      [
        prevBoxCorners[3][0] + (candidateBoxCorners[3][0] - prevBoxCorners[3][0]) * mid,
        prevBoxCorners[3][1] + (candidateBoxCorners[3][1] - prevBoxCorners[3][1]) * mid,
      ],
    ];
    if (ok(test)) lo = mid;
    else hi = mid;
  }
  if (lo === 0) return prevBoxCorners;
  return [
    [
      prevBoxCorners[0][0] + (candidateBoxCorners[0][0] - prevBoxCorners[0][0]) * lo,
      prevBoxCorners[0][1] + (candidateBoxCorners[0][1] - prevBoxCorners[0][1]) * lo,
    ],
    [
      prevBoxCorners[1][0] + (candidateBoxCorners[1][0] - prevBoxCorners[1][0]) * lo,
      prevBoxCorners[1][1] + (candidateBoxCorners[1][1] - prevBoxCorners[1][1]) * lo,
    ],
    [
      prevBoxCorners[2][0] + (candidateBoxCorners[2][0] - prevBoxCorners[2][0]) * lo,
      prevBoxCorners[2][1] + (candidateBoxCorners[2][1] - prevBoxCorners[2][1]) * lo,
    ],
    [
      prevBoxCorners[3][0] + (candidateBoxCorners[3][0] - prevBoxCorners[3][0]) * lo,
      prevBoxCorners[3][1] + (candidateBoxCorners[3][1] - prevBoxCorners[3][1]) * lo,
    ],
  ];
}

/** キャンバス四隅の 4 隅平均重心。 */
export function quadCenter(cq: Quad): Vec2 {
  return [
    (cq[0][0] + cq[1][0] + cq[2][0] + cq[3][0]) * 0.25,
    (cq[0][1] + cq[1][1] + cq[2][1] + cq[3][1]) * 0.25,
  ];
}

/** キャンバス四隅の 8 ハンドル位置（実キャンバスピクセル座標）。 */
export function quadHandleCanvasPos(cq: Quad, handle: FreeHandleId): Vec2 {
  switch (handle) {
    case 'tl':
      return cq[0];
    case 'tr':
      return cq[1];
    case 'br':
      return cq[2];
    case 'bl':
      return cq[3];
    case 't':
      return [(cq[0][0] + cq[1][0]) * 0.5, (cq[0][1] + cq[1][1]) * 0.5];
    case 'r':
      return [(cq[1][0] + cq[2][0]) * 0.5, (cq[1][1] + cq[2][1]) * 0.5];
    case 'b':
      return [(cq[2][0] + cq[3][0]) * 0.5, (cq[2][1] + cq[3][1]) * 0.5];
    case 'l':
      return [(cq[3][0] + cq[0][0]) * 0.5, (cq[3][1] + cq[0][1]) * 0.5];
  }
}

/** 点が凸四隅（キャンバス座標）の内部または辺上にあるか。 */
export function pointInQuad(pt: Vec2, cq: Quad): boolean {
  let pos = 0;
  let neg = 0;
  for (let i = 0; i < 4; i++) {
    const a = cq[i]!;
    const b = cq[(i + 1) % 4]!;
    const cross = (b[0] - a[0]) * (pt[1] - a[1]) - (b[1] - a[1]) * (pt[0] - a[0]);
    if (cross > 0) pos++;
    else if (cross < 0) neg++;
  }
  return pos === 0 || neg === 0;
}

/** キャンバス四隅を `(dx, dy)` ピクセル平行移動する。 */
export function translateCanvasQuad(cq: Quad, dx: number, dy: number): Quad {
  return [
    [cq[0][0] + dx, cq[0][1] + dy],
    [cq[1][0] + dx, cq[1][1] + dy],
    [cq[2][0] + dx, cq[2][1] + dy],
    [cq[3][0] + dx, cq[3][1] + dy],
  ];
}

/**
 * キャンバス四隅を回転中心 `pivotCanvas` 回りに `deltaRad` ラジアン回転する。
 * 実キャンバスピクセル座標で回転するため、非正方形（3:2 等）画像でもシアー歪みは一切生じない。
 */
export function rotateCanvasQuad(cq: Quad, pivotCanvas: Vec2, deltaRad: number): Quad {
  const c = Math.cos(deltaRad);
  const s = Math.sin(deltaRad);
  const [px, py] = pivotCanvas;
  const rot = ([x, y]: Vec2): Vec2 => {
    const dx = x - px;
    const dy = y - py;
    return [px + dx * c - dy * s, py + dx * s + dy * c];
  };
  return [rot(cq[0]), rot(cq[1]), rot(cq[2]), rot(cq[3])];
}

/** 自由変形の分解数値（下部カプセル `回転°` および `［詳細 ▾］` 用）。 */
export interface DecomposedTransform {
  /** 外接矩形左上 X（px）。 */
  x: number;
  /** 外接矩形左上 Y（px）。 */
  y: number;
  /** ローカル横幅（px）。 */
  w: number;
  /** ローカル縦高（px）。 */
  h: number;
  /** 回転角（度、`(-180, 180]`）。 */
  angleDeg: number;
  /** 横シアー角（度、`[-75, 75]`）。 */
  skewXDeg: number;
  /** 縦シアー角（度、`[-75, 75]`）。 */
  skewYDeg: number;
}

function normAngleDeg(deg: number): number {
  let a = ((((deg + 180) % 360) + 360) % 360) - 180;
  if (a <= -180) a += 360;
  if (Object.is(a, -0)) a = 0;
  return a;
}

/** キャンバス四隅から `X / Y / W / H / 回転 / 傾け X / 傾け Y` を読み取る。 */
export function decomposeCanvasQuad(cq: Quad): DecomposedTransform {
  const minX = Math.min(cq[0][0], cq[1][0], cq[2][0], cq[3][0]);
  const minY = Math.min(cq[0][1], cq[1][1], cq[2][1], cq[3][1]);
  // 平均横軸・平均縦軸
  const exx = (cq[1][0] - cq[0][0] + (cq[2][0] - cq[3][0])) * 0.5;
  const exy = (cq[1][1] - cq[0][1] + (cq[2][1] - cq[3][1])) * 0.5;
  const eyx = (cq[3][0] - cq[0][0] + (cq[2][0] - cq[1][0])) * 0.5;
  const eyy = (cq[3][1] - cq[0][1] + (cq[2][1] - cq[1][1])) * 0.5;
  const w = Math.hypot(exx, exy);
  const h = Math.hypot(eyx, eyy);
  const angleRad = Math.atan2(exy, exx);
  const c = Math.cos(-angleRad);
  const s = Math.sin(-angleRad);
  // 縦軸を -angleRad 戻した成分から横シアー（傾け X）を算出
  const eyu = eyx * c - eyy * s;
  const eyv = eyx * s + eyy * c;
  const skewXDeg =
    Math.abs(eyv) > 1e-6 ? Math.max(-75, Math.min(75, (Math.atan2(eyu, eyv) * 180) / Math.PI)) : 0;
  return {
    x: minX,
    y: minY,
    w: Math.max(1, w),
    h: Math.max(1, h),
    angleDeg: normAngleDeg((angleRad * 180) / Math.PI),
    skewXDeg,
    skewYDeg: 0,
  };
}

/** キャンバス四隅のローカル基底 `(uUnit, vUnit, uLen, vLen)` を計算する。 */
function localBasis(cq: Quad): {
  ux: number;
  uy: number;
  vx: number;
  vy: number;
  uLen: number;
  vLen: number;
  det: number;
} {
  const exx = (cq[1][0] - cq[0][0] + (cq[2][0] - cq[3][0])) * 0.5;
  const exy = (cq[1][1] - cq[0][1] + (cq[2][1] - cq[3][1])) * 0.5;
  const eyx = (cq[3][0] - cq[0][0] + (cq[2][0] - cq[1][0])) * 0.5;
  const eyy = (cq[3][1] - cq[0][1] + (cq[2][1] - cq[1][1])) * 0.5;
  const uLen = Math.max(1e-6, Math.hypot(exx, exy));
  const vLen = Math.max(1e-6, Math.hypot(eyx, eyy));
  const ux = exx / uLen;
  const uy = exy / uLen;
  const vx = eyx / vLen;
  const vy = eyy / vLen;
  const det = ux * vy - uy * vx;
  return { ux, uy, vx, vy, uLen, vLen, det };
}

/**
 * 開始四隅 `startCq` のローカル基底で `(sx, sy)` 倍に拡大縮小する（`anchor` 固定）。
 * 回転後・遠近変形後の四隅にも自然に適用できる。
 */
export function scaleCanvasQuadInBasis(startCq: Quad, anchor: Vec2, sx: number, sy: number): Quad {
  const { ux, uy, vx, vy, det } = localBasis(startCq);
  if (Math.abs(det) < 1e-6) return startCq;
  const [ax, ay] = anchor;
  const mapPt = ([x, y]: Vec2): Vec2 => {
    const dx = x - ax;
    const dy = y - ay;
    const lu = (dx * vy - dy * vx) / det;
    const lv = (-dx * uy + dy * ux) / det;
    const su = lu * sx;
    const sv = lv * sy;
    return [ax + su * ux + sv * vx, ay + su * uy + sv * vy];
  };
  return [mapPt(startCq[0]), mapPt(startCq[1]), mapPt(startCq[2]), mapPt(startCq[3])];
}

/** 自由変形ハンドルドラッグの 1 フレーム計算（キャンバスピクセル座標）。 */
export function dragFreeTransformHandle(params: {
  handle: FreeHandleId;
  startCanvasQuad: Quad;
  pivotCanvas: Vec2;
  pointerCanvas: Vec2;
  startPointerCanvas: Vec2;
  shift: boolean;
  alt: boolean;
  meta: boolean;
}): Quad {
  const {
    handle,
    startCanvasQuad: sq,
    pivotCanvas,
    pointerCanvas,
    startPointerCanvas,
    shift,
    alt,
    meta,
  } = params;

  // 1) ⌘＋隅ドラッグ：1 隅単独の遠近変形
  if (meta && (handle === 'tl' || handle === 'tr' || handle === 'br' || handle === 'bl')) {
    const idx = handle === 'tl' ? 0 : handle === 'tr' ? 1 : handle === 'br' ? 2 : 3;
    const dx = pointerCanvas[0] - startPointerCanvas[0];
    const dy = pointerCanvas[1] - startPointerCanvas[1];
    const next: [Vec2, Vec2, Vec2, Vec2] = [sq[0], sq[1], sq[2], sq[3]];
    next[idx] = [sq[idx][0] + dx, sq[idx][1] + dy];
    return next;
  }

  // 2) ⇧⌘＋辺ドラッグ：辺シアー（傾け）
  if (meta && shift && (handle === 't' || handle === 'r' || handle === 'b' || handle === 'l')) {
    const dx = pointerCanvas[0] - startPointerCanvas[0];
    const dy = pointerCanvas[1] - startPointerCanvas[1];
    const edgeIdx: [number, number] =
      handle === 't' ? [0, 1] : handle === 'r' ? [1, 2] : handle === 'b' ? [2, 3] : [3, 0];
    const oppIdx: [number, number] =
      handle === 't' ? [3, 2] : handle === 'r' ? [0, 3] : handle === 'b' ? [1, 0] : [2, 1];
    const a = sq[edgeIdx[0]]!;
    const b = sq[edgeIdx[1]]!;
    const tx = b[0] - a[0];
    const ty = b[1] - a[1];
    const tLen = Math.hypot(tx, ty);
    if (tLen < 1e-6) return sq;
    const ux = tx / tLen;
    const uy = ty / tLen;
    const proj = dx * ux + dy * uy;
    const sx = ux * proj;
    const sy = uy * proj;
    const next: [Vec2, Vec2, Vec2, Vec2] = [sq[0], sq[1], sq[2], sq[3]];
    next[edgeIdx[0]] = [sq[edgeIdx[0]]![0] + sx, sq[edgeIdx[0]]![1] + sy];
    next[edgeIdx[1]] = [sq[edgeIdx[1]]![0] + sx, sq[edgeIdx[1]]![1] + sy];
    if (alt) {
      next[oppIdx[0]] = [sq[oppIdx[0]]![0] - sx, sq[oppIdx[0]]![1] - sy];
      next[oppIdx[1]] = [sq[oppIdx[1]]![0] - sx, sq[oppIdx[1]]![1] - sy];
    }
    return next;
  }

  // 3) 通常の隅／辺ドラッグ：ローカル基底拡大縮小（⇧ で縦横比ロック、⌥ でピボット基準）
  const { ux, uy, vx, vy, uLen, vLen, det } = localBasis(sq);
  if (Math.abs(det) < 1e-6) return sq;
  const oppHandle: Record<FreeHandleId, FreeHandleId> = {
    tl: 'br',
    tr: 'bl',
    br: 'tl',
    bl: 'tr',
    t: 'b',
    b: 't',
    l: 'r',
    r: 'l',
  };
  const anchor = alt ? pivotCanvas : quadHandleCanvasPos(sq, oppHandle[handle]);
  const handleStart = quadHandleCanvasPos(sq, handle);
  const toLocal = (pt: Vec2): [number, number] => {
    const dx = pt[0] - anchor[0];
    const dy = pt[1] - anchor[1];
    return [(dx * vy - dy * vx) / det, (-dx * uy + dy * ux) / det];
  };
  const [su0, sv0] = toLocal(handleStart);
  const [su1, sv1] = toLocal([
    handleStart[0] + (pointerCanvas[0] - startPointerCanvas[0]),
    handleStart[1] + (pointerCanvas[1] - startPointerCanvas[1]),
  ]);

  const isHorizontal = handle === 'l' || handle === 'r';
  const isVertical = handle === 't' || handle === 'b';
  const minSx = MIN_PIXEL_SPAN / uLen;
  const minSy = MIN_PIXEL_SPAN / vLen;

  let sx = 1;
  let sy = 1;
  if (!isVertical && Math.abs(su0) > 1e-6) {
    sx = Math.max(minSx, su1 / su0);
  }
  if (!isHorizontal && Math.abs(sv0) > 1e-6) {
    sy = Math.max(minSy, sv1 / sv0);
  }
  if (shift && !isHorizontal && !isVertical) {
    // 縦横比ロック：変化量の大きい軸に合わせる
    const uniform = Math.abs(sx - 1) >= Math.abs(sy - 1) ? sx : sy;
    const clamped = Math.max(minSx, minSy, uniform);
    sx = clamped;
    sy = clamped;
  }
  return scaleCanvasQuadInBasis(sq, anchor, sx, sy);
}

/**
 * キャンバス四隅へローカル横シアー（`傾け X`）を適用する（重心基準）。
 *
 * 斜交基底ではなく横辺方向単位ベクトル `u` と直交ベクトル `uPerp = (-uy, ux)` の正規直交基底で
 * 正接増分 `tan(target) - tan(cur)` を適用するため、`u`・`uPerp` が不変のまま保たれ
 * `+45° → 0°`・`15° → 30° → 0°` の往復が丸め誤差のみで元の四角形へ厳密復帰する。
 */
export function shearCanvasQuadX(cq: Quad, curSkewXDeg: number, targetSkewXDeg: number): Quad {
  const center = quadCenter(cq);
  const { ux, uy } = localBasis(cq);
  const perpX = -uy;
  const perpY = ux;
  const curRad = (Math.max(-75, Math.min(75, curSkewXDeg)) * Math.PI) / 180;
  const targetRad = (Math.max(-75, Math.min(75, targetSkewXDeg)) * Math.PI) / 180;
  const dt = Math.tan(targetRad) - Math.tan(curRad);
  if (Math.abs(dt) < 1e-15) return cq;
  const [cx, cy] = center;
  const mapPt = ([x, y]: Vec2): Vec2 => {
    const dx = x - cx;
    const dy = y - cy;
    const pu = dx * ux + dy * uy;
    const pPerp = dx * perpX + dy * perpY;
    const nu = pu + dt * pPerp;
    return [cx + nu * ux + pPerp * perpX, cy + nu * uy + pPerp * perpY];
  };
  return [mapPt(cq[0]), mapPt(cq[1]), mapPt(cq[2]), mapPt(cq[3])];
}

/**
 * キャンバス四隅へローカル縦シアー（`傾け Y`）を適用する（重心基準）。
 *
 * 縦辺方向単位ベクトル `v` と直交ベクトル `vPerp = (vy, -vx)`（`det([vPerp, v]) = +1`）の
 * 正規直交基底で正接増分 `tan(target) - tan(cur)` を適用するため、`v`・`vPerp` が不変に保たれ
 * `+45° → 0°`・`15° → 30° → 0°` の往復が元の四角形へ厳密復帰する。
 */
export function shearCanvasQuadY(cq: Quad, curSkewYDeg: number, targetSkewYDeg: number): Quad {
  const center = quadCenter(cq);
  const { vx, vy } = localBasis(cq);
  const perpX = vy;
  const perpY = -vx;
  const curRad = (Math.max(-75, Math.min(75, curSkewYDeg)) * Math.PI) / 180;
  const targetRad = (Math.max(-75, Math.min(75, targetSkewYDeg)) * Math.PI) / 180;
  const dt = Math.tan(targetRad) - Math.tan(curRad);
  if (Math.abs(dt) < 1e-15) return cq;
  const [cx, cy] = center;
  const mapPt = ([x, y]: Vec2): Vec2 => {
    const dx = x - cx;
    const dy = y - cy;
    const pPerp = dx * perpX + dy * perpY;
    const pv = dx * vx + dy * vy;
    const nv = pv + dt * pPerp;
    return [cx + pPerp * perpX + nv * vx, cy + pPerp * perpY + nv * vy];
  };
  return [mapPt(cq[0]), mapPt(cq[1]), mapPt(cq[2]), mapPt(cq[3])];
}

/**
 * キャンバス四隅の縦シアー正接 `(ex · v) / (ex · vPerp)` を返す（`vPerp = (vy, -vx)`）。
 * `⇧⌘`＋左右辺ドラッグ時の `傾け Y` 増分算出に使用する。
 */
export function verticalSkewTanOf(cq: Quad): number {
  const exx = (cq[1][0] - cq[0][0] + (cq[2][0] - cq[3][0])) * 0.5;
  const exy = (cq[1][1] - cq[0][1] + (cq[2][1] - cq[3][1])) * 0.5;
  const { vx, vy } = localBasis(cq);
  const perpX = vy;
  const perpY = -vx;
  const exV = exx * vx + exy * vy;
  const exPerp = exx * perpX + exy * perpY;
  return Math.abs(exPerp) > 1e-6 ? exV / exPerp : 0;
}

/**
 * 自由変形 `output_bounds_exact`（Rust `ops/image/transform.rs:193` と 1:1 一致）。
 * `canvas === 'expand'` 時の出力原点 `(x0, y0)` と出力寸法 `(ow, oh)` を返す。
 */
export function transformOutputBoundsExact(
  corners: Quad,
  iw: number,
  ih: number,
  canvas: EditTransformCanvasDto,
): { x0: number; y0: number; ow: number; oh: number } {
  if (canvas === 'keep' || iw <= 0 || ih <= 0) {
    return { x0: 0, y0: 0, ow: Math.max(1, Math.round(iw)), oh: Math.max(1, Math.round(ih)) };
  }
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (const [cx, cy] of corners) {
    const px = cx * iw;
    const py = cy * ih;
    if (px < minX) minX = px;
    if (px > maxX) maxX = px;
    if (py < minY) minY = py;
    if (py > maxY) maxY = py;
  }
  const x0 = Math.floor(minX);
  const y0 = Math.floor(minY);
  const x1 = Math.ceil(maxX);
  const y1 = Math.ceil(maxY);
  return { x0, y0, ow: Math.max(1, x1 - x0), oh: Math.max(1, y1 - y0) };
}

// ===== ワープ（区分双 3 次 Catmull-Rom → 双 3 次 Bézier 凸包） =====

/** 均一制御格子 `[i / cols, j / rows]` を生成する（Rust `uniform_warp_grid` と 1:1 一致）。 */
export function uniformWarpGrid(cols: number, rows: number): [number, number][] {
  const c = Math.max(1, Math.min(8, Math.round(cols)));
  const r = Math.max(1, Math.min(8, Math.round(rows)));
  const pts: [number, number][] = [];
  for (let j = 0; j <= r; j++) {
    const y = j / r;
    for (let i = 0; i <= c; i++) {
      pts.push([i / c, y]);
    }
  }
  return pts;
}

/** ワープ制御点が厳密均一格子か。 */
export function isIdentityWarp(cols: number, rows: number, points: readonly Vec2[]): boolean {
  const uni = uniformWarpGrid(cols, rows);
  if (points.length !== uni.length) return false;
  for (let i = 0; i < uni.length; i++) {
    const p = points[i]!;
    const u = uni[i]!;
    if (Math.abs(p[0] - u[0]) > IDENTITY_EPS || Math.abs(p[1] - u[1]) > IDENTITY_EPS) {
      return false;
    }
  }
  return true;
}

/**
 * ワーププリセットの制御点列を生成する（Rust `ops/image/warp.rs::warp_preset_grid` と完全同式）。
 */
export function warpPresetGrid(
  preset: WarpPresetId,
  cols: number,
  rows: number,
  bend = 0.5,
): [number, number][] {
  const c = Math.max(1, Math.min(8, Math.round(cols)));
  const r = Math.max(1, Math.min(8, Math.round(rows)));
  if (preset === 'none' || !Number.isFinite(bend) || bend === 0) {
    return uniformWarpGrid(c, r);
  }
  const b = Math.min(1, Math.max(-1, bend));
  const twoPi = 2 * Math.PI;
  const pts: [number, number][] = [];
  for (let j = 0; j <= r; j++) {
    const v = j / r;
    const t = 2 * v - 1;
    for (let i = 0; i <= c; i++) {
      const u = i / c;
      const s = 2 * u - 1;
      let x = u;
      let y = v;
      if (preset === 'arch') {
        x = u;
        y = v - 0.25 * b * (1 - s * s);
      } else if (preset === 'flag') {
        x = u;
        y = v + 0.15 * b * Math.sin(twoPi * u);
      } else if (preset === 'bulge') {
        const r2 = s * s + t * t;
        const factor = 1 + 0.35 * b * Math.max(0, 1 - 0.5 * r2);
        x = 0.5 + 0.5 * s * factor;
        y = 0.5 + 0.5 * t * factor;
      } else if (preset === 'fisheye') {
        const factor = 1 + 0.45 * b * (1 - s * s) * (1 - t * t);
        x = 0.5 + 0.5 * s * factor;
        y = 0.5 + 0.5 * t * factor;
      } else if (preset === 'wave') {
        x = u + 0.1 * b * Math.sin(twoPi * v);
        y = v + 0.1 * b * Math.sin(twoPi * u);
      }
      pts.push([
        Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, x)),
        Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, y)),
      ]);
    }
  }
  return pts;
}

/** 1D Catmull-Rom 4 点 → 3 次 Bézier 4 制御点（Rust `catmull_rom_to_bezier_1d` と完全同式）。 */
function catmullRomToBezier1D(
  p0: number,
  p1: number,
  p2: number,
  p3: number,
): [number, number, number, number] {
  return [p1, p1 + (p2 - p0) / 6, p2 - (p3 - p1) / 6, p2];
}

/** 1D 3 次 Bézier 評価（Bernstein 多項式）。 */
function evalCubicBezier1D(b: readonly [number, number, number, number], t: number): number {
  const mt = 1 - t;
  const mt2 = mt * mt;
  const t2 = t * t;
  return mt2 * mt * b[0] + 3 * mt2 * t * b[1] + 3 * mt * t2 * b[2] + t2 * t * b[3];
}

/** 拡張格子 `(j, i)` の線形反射外挿点（Rust `reflected_grid_point` と完全同式）。 */
function reflectedGridPoint(
  points: readonly Vec2[],
  cols: number,
  rows: number,
  j: number,
  i: number,
): [number, number] {
  const nc = cols + 1;
  const raw = (row: number, col: number): [number, number] => {
    const p = points[row * nc + col]!;
    return [p[0], p[1]];
  };
  const horiz = (row: number, ci: number): [number, number] => {
    if (ci < 0) {
      const p0 = raw(row, 0);
      const p1 = raw(row, 1);
      return [2 * p0[0] - p1[0], 2 * p0[1] - p1[1]];
    }
    if (ci > cols) {
      const pn = raw(row, cols);
      const pm = raw(row, cols - 1);
      return [2 * pn[0] - pm[0], 2 * pn[1] - pm[1]];
    }
    return raw(row, ci);
  };
  if (j < 0) {
    const p0 = horiz(0, i);
    const p1 = horiz(1, i);
    return [2 * p0[0] - p1[0], 2 * p0[1] - p1[1]];
  }
  if (j > rows) {
    const pn = horiz(rows, i);
    const pm = horiz(rows - 1, i);
    return [2 * pn[0] - pm[0], 2 * pn[1] - pm[1]];
  }
  return horiz(j, i);
}

/** セル `(cellY, cellX)` の双 3 次 Bézier 16 制御点 `[bx[4][4], by[4][4]]` を算出する。 */
export function cellBicubicBezier(
  points: readonly Vec2[],
  cols: number,
  rows: number,
  cellX: number,
  cellY: number,
): { bx: number[][]; by: number[][] } {
  const hx: number[][] = [];
  const hy: number[][] = [];
  for (let dr = 0; dr < 4; dr++) {
    const r = cellY - 1 + dr;
    const p0 = reflectedGridPoint(points, cols, rows, r, cellX - 1);
    const p1 = reflectedGridPoint(points, cols, rows, r, cellX);
    const p2 = reflectedGridPoint(points, cols, rows, r, cellX + 1);
    const p3 = reflectedGridPoint(points, cols, rows, r, cellX + 2);
    hx.push(catmullRomToBezier1D(p0[0], p1[0], p2[0], p3[0]));
    hy.push(catmullRomToBezier1D(p0[1], p1[1], p2[1], p3[1]));
  }
  const bx: number[][] = [
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
  ];
  const by: number[][] = [
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
    [0, 0, 0, 0],
  ];
  for (let c = 0; c < 4; c++) {
    const vx = catmullRomToBezier1D(hx[0]![c]!, hx[1]![c]!, hx[2]![c]!, hx[3]![c]!);
    const vy = catmullRomToBezier1D(hy[0]![c]!, hy[1]![c]!, hy[2]![c]!, hy[3]![c]!);
    for (let r = 0; r < 4; r++) {
      bx[r]![c] = vx[r]!;
      by[r]![c] = vy[r]!;
    }
  }
  return { bx, by };
}

/** 区分双 3 次 Catmull-Rom 曲面 `F(u, v)`（`u, v ∈ [0, 1]`）を評価する。 */
export function evalWarpSurface(
  points: readonly Vec2[],
  cols: number,
  rows: number,
  u: number,
  v: number,
): [number, number] {
  const uc = Math.min(1, Math.max(0, u)) * cols;
  const vc = Math.min(1, Math.max(0, v)) * rows;
  const cellX = Math.min(cols - 1, Math.max(0, Math.floor(uc)));
  const cellY = Math.min(rows - 1, Math.max(0, Math.floor(vc)));
  const s = uc - cellX;
  const t = vc - cellY;
  const { bx, by } = cellBicubicBezier(points, cols, rows, cellX, cellY);
  const rx: [number, number, number, number] = [0, 0, 0, 0];
  const ry: [number, number, number, number] = [0, 0, 0, 0];
  for (let r = 0; r < 4; r++) {
    rx[r] = evalCubicBezier1D(bx[r] as [number, number, number, number], s);
    ry[r] = evalCubicBezier1D(by[r] as [number, number, number, number], s);
  }
  return [evalCubicBezier1D(rx, t), evalCubicBezier1D(ry, t)];
}

/**
 * 格子分割変更時（`2×2` / `3×3` / `4×4`）に現在のワープ形状を滑らかに再サンプリングする。
 * 恒等なら厳密均一格子を返す。
 */
export function resampleWarpGrid(
  oldCols: number,
  oldRows: number,
  oldPoints: readonly Vec2[],
  newCols: number,
  newRows: number,
): [number, number][] {
  if (isIdentityWarp(oldCols, oldRows, oldPoints)) {
    return uniformWarpGrid(newCols, newRows);
  }
  const out: [number, number][] = [];
  for (let j = 0; j <= newRows; j++) {
    const v = j / newRows;
    for (let i = 0; i <= newCols; i++) {
      const u = i / newCols;
      const [x, y] = evalWarpSurface(oldPoints, oldCols, oldRows, u, v);
      out.push([
        Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, x)),
        Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, y)),
      ]);
    }
  }
  return out;
}

/**
 * ワープ `output_bounds_exact`（Rust `ops/image/warp.rs::output_bounds_exact` の双 3 次 Bézier 厳密凸包と 1:1 一致）。
 */
export function warpOutputBoundsExact(
  cols: number,
  rows: number,
  points: readonly Vec2[],
  iw: number,
  ih: number,
  canvas: EditTransformCanvasDto,
): { x0: number; y0: number; ow: number; oh: number } {
  if (canvas === 'keep' || iw <= 0 || ih <= 0) {
    return { x0: 0, y0: 0, ow: Math.max(1, Math.round(iw)), oh: Math.max(1, Math.round(ih)) };
  }
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (let cy = 0; cy < rows; cy++) {
    for (let cx = 0; cx < cols; cx++) {
      const { bx, by } = cellBicubicBezier(points, cols, rows, cx, cy);
      for (let r = 0; r < 4; r++) {
        for (let c = 0; c < 4; c++) {
          const px = bx[r]![c]! * iw;
          const py = by[r]![c]! * ih;
          if (px < minX) minX = px;
          if (px > maxX) maxX = px;
          if (py < minY) minY = py;
          if (py > maxY) maxY = py;
        }
      }
    }
  }
  const x0 = Math.floor(minX);
  const y0 = Math.floor(minY);
  const x1 = Math.ceil(maxX);
  const y1 = Math.ceil(maxY);
  return { x0, y0, ow: Math.max(1, x1 - x0), oh: Math.max(1, y1 - y0) };
}

/** 自由変形四隅からワープ制御格子（`cols × rows`）を双線形／射影サンプリングで初期化する（モード切替用）。 */
export function warpGridFromQuad(corners: Quad, cols: number, rows: number): [number, number][] {
  if (isIdentityQuad(corners)) return uniformWarpGrid(cols, rows);
  const H = solveUnitSquareHomography(corners);
  const out: [number, number][] = [];
  for (let j = 0; j <= rows; j++) {
    const v = j / rows;
    for (let i = 0; i <= cols; i++) {
      const u = i / cols;
      let x: number;
      let y: number;
      if (H) {
        const [a, b, c, d, e, f, g, h] = H as [
          number,
          number,
          number,
          number,
          number,
          number,
          number,
          number,
          number,
        ];
        const w = g * u + h * v + 1;
        if (Math.abs(w) > 1e-6) {
          x = (a * u + b * v + c) / w;
          y = (d * u + e * v + f) / w;
        } else {
          x = u;
          y = v;
        }
      } else {
        const topX = corners[0][0] * (1 - u) + corners[1][0] * u;
        const topY = corners[0][1] * (1 - u) + corners[1][1] * u;
        const botX = corners[3][0] * (1 - u) + corners[2][0] * u;
        const botY = corners[3][1] * (1 - u) + corners[2][1] * u;
        x = topX * (1 - v) + botX * v;
        y = topY * (1 - v) + botY * v;
      }
      out.push([
        Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, x)),
        Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, y)),
      ]);
    }
  }
  return out;
}

/** 1 本の Catmull-Rom 格子線（縦または横）を SVG パス文字列 `M ... C ...` へ変換する。 */
export function warpGridLineSvgPath(
  points: readonly Vec2[],
  cols: number,
  rows: number,
  rect: Rect,
  toScreen: (canvasX: number, canvasY: number) => [number, number],
  axis: 'row' | 'col',
  lineIndex: number,
): string {
  const segCount = axis === 'row' ? cols : rows;
  const parts: string[] = [];
  for (let s = 0; s < segCount; s++) {
    const p0 =
      axis === 'row'
        ? reflectedGridPoint(points, cols, rows, lineIndex, s - 1)
        : reflectedGridPoint(points, cols, rows, s - 1, lineIndex);
    const p1 =
      axis === 'row'
        ? reflectedGridPoint(points, cols, rows, lineIndex, s)
        : reflectedGridPoint(points, cols, rows, s, lineIndex);
    const p2 =
      axis === 'row'
        ? reflectedGridPoint(points, cols, rows, lineIndex, s + 1)
        : reflectedGridPoint(points, cols, rows, s + 1, lineIndex);
    const p3 =
      axis === 'row'
        ? reflectedGridPoint(points, cols, rows, lineIndex, s + 2)
        : reflectedGridPoint(points, cols, rows, s + 2, lineIndex);
    const bx = catmullRomToBezier1D(p0[0], p1[0], p2[0], p3[0]);
    const by = catmullRomToBezier1D(p0[1], p1[1], p2[1], p3[1]);
    const [sx0, sy0] = toScreen(rect.x + bx[0] * rect.w, rect.y + by[0] * rect.h);
    const [sx1, sy1] = toScreen(rect.x + bx[1] * rect.w, rect.y + by[1] * rect.h);
    const [sx2, sy2] = toScreen(rect.x + bx[2] * rect.w, rect.y + by[2] * rect.h);
    const [sx3, sy3] = toScreen(rect.x + bx[3] * rect.w, rect.y + by[3] * rect.h);
    if (s === 0) {
      parts.push(`M${sx0.toFixed(2)},${sy0.toFixed(2)}`);
    }
    parts.push(
      `C${sx1.toFixed(2)},${sy1.toFixed(2)} ${sx2.toFixed(2)},${sy2.toFixed(2)} ${sx3.toFixed(2)},${sy3.toFixed(2)}`,
    );
  }
  return parts.join(' ');
}
