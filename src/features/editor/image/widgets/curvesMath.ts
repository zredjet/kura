/**
 * トーンカーブ（`adjust.curves`）の純粋な数学関数（M19 段 7）。
 *
 * - Fritsch–Carlson 単調 3 次エルミート補間は `crates/kura-engine/src/ops/adjust/curves.rs` の
 *   `Spline::new` / `Spline::eval` と完全に同一の式を使う。
 * - 点の編集・追加・削除は、触っていない他の点の `f64` 座標を再量子化せずそのまま保持する（M6）。
 * - すべての操作で 2〜16 点・各座標 `[0, 1]`・狭義単調増加 `prev.x < x < next.x` を保証する。
 */

import type { JsonValue } from '../../../../ipc/edit';

export type CurvePoint = [number, number];

export const CURVE_MIN_POINTS = 2;
export const CURVE_MAX_POINTS = 16;

export const CURVE_IDENTITY: readonly CurvePoint[] = [
  [0, 0],
  [1, 1],
];

/** 既定（恒等）の点列のコピーを返す。 */
export function identityCurvePoints(): CurvePoint[] {
  return [
    [0, 0],
    [1, 1],
  ];
}

/** 恒等カーブ（`[[0, 0], [1, 1]]`）か。 */
export function isCurveIdentity(pts: readonly CurvePoint[]): boolean {
  return (
    pts.length === 2 &&
    pts[0]?.[0] === 0 &&
    pts[0]?.[1] === 0 &&
    pts[1]?.[0] === 1 &&
    pts[1]?.[1] === 1
  );
}

/** JSON 値から安全に点列を読む（不正なら恒等カーブ）。元の `f64` を一切丸めずに保つ。 */
export function readCurvePoints(value: JsonValue | undefined): CurvePoint[] {
  if (!Array.isArray(value) || value.length < CURVE_MIN_POINTS || value.length > CURVE_MAX_POINTS) {
    return identityCurvePoints();
  }
  const out: CurvePoint[] = [];
  let prevX = -Infinity;
  for (const item of value) {
    if (!Array.isArray(item) || item.length !== 2) return identityCurvePoints();
    const x = item[0];
    const y = item[1];
    if (
      typeof x !== 'number' ||
      typeof y !== 'number' ||
      !Number.isFinite(x) ||
      !Number.isFinite(y) ||
      x < 0 ||
      x > 1 ||
      y < 0 ||
      y > 1 ||
      !(x > prevX)
    ) {
      return identityCurvePoints();
    }
    out.push([x, y]);
    prevX = x;
  }
  return out;
}

/** Fritsch–Carlson 単調 3 次エルミート補間（`curves.rs::Spline` と完全一致）。 */
export class CurveSpline {
  private readonly x: number[];
  private readonly y: number[];
  private readonly m: number[];

  constructor(points: readonly CurvePoint[]) {
    this.x = points.map((p) => p[0]);
    this.y = points.map((p) => p[1]);
    const n = this.x.length;
    if (n < 2) {
      this.m = new Array<number>(n).fill(0);
      return;
    }
    const d: number[] = [];
    for (let k = 0; k < n - 1; k++) {
      d.push(((this.y[k + 1] ?? 0) - (this.y[k] ?? 0)) / ((this.x[k + 1] ?? 1) - (this.x[k] ?? 0)));
    }
    const m = new Array<number>(n).fill(0);
    m[0] = d[0] ?? 0;
    m[n - 1] = d[n - 2] ?? 0;
    for (let k = 1; k < n - 1; k++) {
      const dk0 = d[k - 1] ?? 0;
      const dk1 = d[k] ?? 0;
      m[k] = dk0 * dk1 <= 0 ? 0 : (dk0 + dk1) / 2;
    }
    for (let k = 0; k < n - 1; k++) {
      const dk = d[k] ?? 0;
      if (dk === 0) {
        m[k] = 0;
        m[k + 1] = 0;
      } else {
        const a = (m[k] ?? 0) / dk;
        const b = (m[k + 1] ?? 0) / dk;
        const s = a * a + b * b;
        if (s > 9) {
          const tau = 3 / Math.sqrt(s);
          m[k] = (m[k] ?? 0) * tau;
          m[k + 1] = (m[k + 1] ?? 0) * tau;
        }
      }
    }
    this.m = m;
  }

  /** `v ∈ [0, 1]` における補間値を返す。 */
  eval(v: number): number {
    const n = this.x.length;
    if (n === 0) return v;
    const x0 = this.x[0] ?? 0;
    const y0End = this.y[0] ?? 0;
    if (v <= x0) return y0End;
    const xLast = this.x[n - 1] ?? 1;
    const yLast = this.y[n - 1] ?? 1;
    if (v >= xLast) return yLast;
    let k = 0;
    while (k + 2 < n && v >= (this.x[k + 1] ?? 1)) k++;
    const xk = this.x[k] ?? 0;
    const xk1 = this.x[k + 1] ?? 1;
    const y0 = this.y[k] ?? 0;
    const y1 = this.y[k + 1] ?? 1;
    const mk = this.m[k] ?? 0;
    const mk1 = this.m[k + 1] ?? 0;
    const h = xk1 - xk;
    const t = (v - xk) / h;
    const t2 = t * t;
    const t3 = t2 * t;
    const h00 = 2 * t3 - 3 * t2 + 1;
    const h10 = t3 - 2 * t2 + t;
    const h01 = -2 * t3 + 3 * t2;
    const h11 = t3 - t2;
    const s = h00 * y0 + h10 * h * mk + h01 * y1 + h11 * h * mk1;
    return Math.min(Math.max(s, Math.min(y0, y1)), Math.max(y0, y1));
  }
}

function clamp01(v: number): number {
  return Math.min(1, Math.max(0, v));
}

/** 狭義単調増加 `prev.x < x < next.x` を満たすよう、対象点 `index` の X を安全な範囲に収める。 */
export function clampPointX(pts: readonly CurvePoint[], index: number, rawX: number): number {
  const minX = index > 0 ? (pts[index - 1]?.[0] ?? 0) : 0;
  const maxX = index < pts.length - 1 ? (pts[index + 1]?.[0] ?? 1) : 1;
  const span = maxX - minX;
  const gap = Math.min(1 / 1024, span * 0.25);
  const lo = index > 0 ? Math.max(minX + Number.EPSILON * 8, minX + gap) : 0;
  const hi = index < pts.length - 1 ? Math.min(maxX - Number.EPSILON * 8, maxX - gap) : 1;
  if (!(lo <= hi)) return (minX + maxX) / 2;
  return Math.min(hi, Math.max(lo, clamp01(rawX)));
}

/** 選択点 `index` の X と Y を更新する（他の点の `f64` は一切触らない。M6）。 */
export function moveCurvePoint(
  pts: readonly CurvePoint[],
  index: number,
  rawX: number,
  rawY: number,
): CurvePoint[] {
  if (index < 0 || index >= pts.length) return pts.map((p) => [p[0], p[1]]);
  const nextX = clampPointX(pts, index, rawX);
  const nextY = clamp01(rawY);
  return pts.map((p, i) => (i === index ? [nextX, nextY] : [p[0], p[1]]));
}

/** 選択点 `index` の X のみを更新する（同一点の Y および他点の `f64` を一切触らない。M6）。 */
export function updateCurvePointX(
  pts: readonly CurvePoint[],
  index: number,
  rawX: number,
): CurvePoint[] {
  if (index < 0 || index >= pts.length) return pts.map((p) => [p[0], p[1]]);
  const nextX = clampPointX(pts, index, rawX);
  return pts.map((p, i) => (i === index ? [nextX, p[1]] : [p[0], p[1]]));
}

/** 選択点 `index` の Y のみを更新する（同一点の X および他点の `f64` を一切触らない。M6）。 */
export function updateCurvePointY(
  pts: readonly CurvePoint[],
  index: number,
  rawY: number,
): CurvePoint[] {
  if (index < 0 || index >= pts.length) return pts.map((p) => [p[0], p[1]]);
  const nextY = clamp01(rawY);
  return pts.map((p, i) => (i === index ? [p[0], nextY] : [p[0], p[1]]));
}

/** 点 `(rawX, rawY)` を狭義単調増加を保って挿入する（最大 16 点。既存点の `f64` は不変）。 */
export function insertCurvePoint(
  pts: readonly CurvePoint[],
  rawX: number,
  rawY: number,
): { points: CurvePoint[]; index: number } | null {
  if (pts.length >= CURVE_MAX_POINTS) return null;
  const x = clamp01(rawX);
  const y = clamp01(rawY);
  let insertAt = pts.findIndex((p) => p[0] > x);
  if (insertAt < 0) insertAt = pts.length;
  const prevX = insertAt > 0 ? (pts[insertAt - 1]?.[0] ?? -1) : -1;
  const nextX = insertAt < pts.length ? (pts[insertAt]?.[0] ?? 2) : 2;
  // 既存点と近すぎる（隙間に狭義単調増加で入らない）場合は挿入しない
  const minGap = 1 / 2048;
  let finalX = x;
  if (insertAt > 0 && finalX <= prevX + minGap) {
    finalX = prevX + minGap;
  }
  if (insertAt < pts.length && finalX >= nextX - minGap) {
    finalX = nextX - minGap;
  }
  finalX = clamp01(finalX);
  if ((insertAt > 0 && !(finalX > prevX)) || (insertAt < pts.length && !(finalX < nextX))) {
    return null;
  }
  const out = pts.map((p): CurvePoint => [p[0], p[1]]);
  out.splice(insertAt, 0, [finalX, y]);
  return { points: out, index: insertAt };
}

/** 点 `index` を削除する（最低 2 点は維持。残る点の `f64` は不変）。 */
export function removeCurvePoint(
  pts: readonly CurvePoint[],
  index: number,
): { points: CurvePoint[]; nextSelected: number } | null {
  if (pts.length <= CURVE_MIN_POINTS || index < 0 || index >= pts.length) return null;
  const out: CurvePoint[] = [];
  for (let i = 0; i < pts.length; i++) {
    if (i !== index) {
      const p = pts[i];
      if (p) out.push([p[0], p[1]]);
    }
  }
  return { points: out, nextSelected: Math.min(index, out.length - 1) };
}
