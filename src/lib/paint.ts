/**
 * 描画の規則（エンジンの `crates/kura-engine/src/paint` と同じ。docs/editing.md §10）。
 *
 * エディタで描いている最中の仮の表示に使い、確定したらエンジンの描画結果に置き換える。
 * 両者が同じになることを、エンジンが凍結した共有のベクタ（`crates/kura-engine/tests/vectors/paint/`）で確かめる。
 * どれも整数だけで計算する（32 ビットを超える値があるので、ビット演算ではなく四則演算で書く）。
 */

/** 画素の整数座標 [x, y]。 */
export type Point = readonly [number, number];

/** 筆の形。 */
export type BrushShape = 'square' | 'circle';

/** 筆（大きさは 1〜255）。 */
export interface Brush {
  shape: BrushShape;
  size: number;
}

const ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_';

/** 座標として受け付ける範囲（±2^31。エンジンの `geom::COORD_LIMIT`）。 */
const COORD_LIMIT = 2 ** 31;

/** 固定小数点座標の 1 画素あたりの刻み（`1/256 px`。エンジンの `geom::FIXED_SCALE`）。 */
export const FIXED_SCALE = 256;

/** 固定小数点座標の許容範囲（±2^31 · 256。エンジンの `geom::FIXED_COORD_LIMIT`）。 */
export const FIXED_COORD_LIMIT = COORD_LIMIT * FIXED_SCALE;

/** 固定小数点点列の最大頂点数（エンジンの `paint::MAX_PATH_VERTICES`）。 */
export const MAX_PATH_VERTICES = 262_144;

/** 固定小数点点列の正規 base64url 文字数上限（デコード前拒否用）。 */
const MAX_FIXED_PACKED_CHARS = Math.ceil((MAX_PATH_VERTICES * 20 * 4) / 3);

function zigzag(v: number): number {
  return v >= 0 ? v * 2 : -v * 2 - 1;
}

function unzigzag(v: number): number {
  return v % 2 === 0 ? v / 2 : -(v + 1) / 2;
}

function putVarint(v: number, out: number[]): void {
  let rest = v;
  for (;;) {
    const b = rest % 128;
    rest = Math.floor(rest / 128);
    if (rest === 0) {
      out.push(b);
      return;
    }
    out.push(b + 128);
  }
}

function base64(bytes: readonly number[]): string {
  let out = '';
  for (let i = 0; i < bytes.length; i += 3) {
    const n = Math.min(3, bytes.length - i);
    const v = (bytes[i] ?? 0) * 65536 + (bytes[i + 1] ?? 0) * 256 + (bytes[i + 2] ?? 0);
    for (let k = 0; k <= n; k++) {
      out += ALPHABET[Math.floor(v / 2 ** (18 - 6 * k)) % 64];
    }
  }
  return out;
}

/** 点の列を詰めた文字列にする（差分の zigzag・LEB128・base64url。`=` なし）。 */
export function packPoints(points: readonly Point[]): string {
  const bytes: number[] = [];
  let px = 0;
  let py = 0;
  points.forEach(([x, y], i) => {
    putVarint(zigzag(i === 0 ? x : x - px), bytes);
    putVarint(zigzag(i === 0 ? y : y - py), bytes);
    px = x;
    py = y;
  });
  return base64(bytes);
}

/** 詰めた文字列から点の列を読む。正規の書き方でない・座標が範囲の外なら null（エンジンの `PointList::unpack` と同じ）。 */
export function unpackPoints(text: string): Point[] | null {
  if (text.length % 4 === 1) return null;
  const bytes: number[] = [];
  for (let i = 0; i < text.length; i += 4) {
    const chunk = text.slice(i, i + 4);
    let v = 0;
    for (let k = 0; k < chunk.length; k++) {
      const d = ALPHABET.indexOf(chunk.charAt(k));
      if (d < 0) return null;
      v += d * 2 ** (18 - 6 * k);
    }
    for (let k = 0; k < chunk.length - 1; k++) {
      bytes.push(Math.floor(v / 2 ** (16 - 8 * k)) % 256);
    }
  }
  const values: number[] = [];
  let at = 0;
  while (at < bytes.length) {
    let v = 0;
    let scale = 1;
    // エンジンと同じく、1 つの値は 10 バイトまで。値は整数で正確に表せる範囲（2^53）まで
    for (let n = 0; ; n++) {
      const b = bytes[at++];
      if (b === undefined || n >= 10) return null;
      v += (b % 128) * scale;
      scale *= 128;
      if (!Number.isSafeInteger(v)) return null;
      if (b < 128) break;
    }
    values.push(unzigzag(v));
  }
  if (values.length % 2 !== 0) return null;
  const points: Point[] = [];
  for (let i = 0; i < values.length; i += 2) {
    const dx = values[i] ?? 0;
    const dy = values[i + 1] ?? 0;
    const prev = points[points.length - 1];
    const p: Point = prev ? [prev[0] + dx, prev[1] + dy] : [dx, dy];
    // 座標は ±2^31 まで（エンジンの coord_ok と同じ）
    if (Math.abs(p[0]) > COORD_LIMIT || Math.abs(p[1]) > COORD_LIMIT) return null;
    points.push(p);
  }
  return packPoints(points) === text ? points : null;
}

/** 固定小数点（`1/256 px`）の点列を詰めた文字列にする（エンジンの `FixedPointList::pack` と同一）。 */
export function packFixedPoints(points: readonly Point[]): string {
  return packPoints(points);
}

/** 詰めた文字列から固定小数点（`1/256 px`）の点列を読む（エンジンの `FixedPointList::unpack` と同一）。 */
export function unpackFixedPoints(text: string): Point[] | null {
  if (text.length > MAX_FIXED_PACKED_CHARS || text.length % 4 === 1) return null;
  const bytes: number[] = [];
  for (let i = 0; i < text.length; i += 4) {
    const chunk = text.slice(i, i + 4);
    let v = 0;
    for (let k = 0; k < chunk.length; k++) {
      const d = ALPHABET.indexOf(chunk.charAt(k));
      if (d < 0) return null;
      v += d * 2 ** (18 - 6 * k);
    }
    for (let k = 0; k < chunk.length - 1; k++) {
      bytes.push(Math.floor(v / 2 ** (16 - 8 * k)) % 256);
    }
  }
  const values: number[] = [];
  let at = 0;
  while (at < bytes.length) {
    let v = 0;
    let scale = 1;
    for (let n = 0; ; n++) {
      const b = bytes[at++];
      if (b === undefined || n >= 10) return null;
      v += (b % 128) * scale;
      scale *= 128;
      if (!Number.isSafeInteger(v)) return null;
      if (b < 128) break;
    }
    values.push(unzigzag(v));
    if (values.length > MAX_PATH_VERTICES * 2) return null;
  }
  if (values.length % 2 !== 0) return null;
  const points: Point[] = [];
  for (let i = 0; i < values.length; i += 2) {
    const dx = values[i] ?? 0;
    const dy = values[i + 1] ?? 0;
    const prev = points[points.length - 1];
    const p: Point = prev ? [prev[0] + dx, prev[1] + dy] : [dx, dy];
    if (Math.abs(p[0]) > FIXED_COORD_LIMIT || Math.abs(p[1]) > FIXED_COORD_LIMIT) return null;
    points.push(p);
  }
  return packFixedPoints(points) === text ? points : null;
}

/** ブレゼンハムの線（両端を含む）。 */
function line(a: Point, b: Point): Point[] {
  let [x, y] = a;
  const [x1, y1] = b;
  const dx = Math.abs(x1 - x);
  const dy = -Math.abs(y1 - y);
  const sx = x < x1 ? 1 : -1;
  const sy = y < y1 ? 1 : -1;
  let err = dx + dy;
  const out: Point[] = [];
  for (;;) {
    out.push([x, y]);
    if (x === x1 && y === y1) return out;
    const e2 = 2 * err;
    if (e2 >= dy) {
      err += dy;
      x += sx;
    }
    if (e2 <= dx) {
      err += dx;
      y += sy;
    }
  }
}

function isL(p: Point, c: Point, n: Point): boolean {
  return (
    (p[0] === c[0] || p[1] === c[1]) &&
    (n[0] === c[0] || n[1] === c[1]) &&
    p[0] !== n[0] &&
    p[1] !== n[1]
  );
}

/** 点の列をつないだ道（同じ点が続いたら 1 つ。ピクセルパーフェクトなら L 字の角を除く）。 */
export function path(points: readonly Point[], pixelPerfect: boolean): Point[] {
  const raw: Point[] = [];
  const first = points[0];
  if (!first) return raw;
  raw.push(first);
  for (let i = 1; i < points.length; i++) {
    const a = points[i - 1];
    const b = points[i];
    if (!a || !b) continue;
    for (const p of line(a, b).slice(1)) {
      const last = raw[raw.length - 1];
      if (!last || last[0] !== p[0] || last[1] !== p[1]) raw.push(p);
    }
  }
  if (!pixelPerfect) return raw;
  const out: Point[] = [];
  for (let i = 0; i < raw.length; i++) {
    const c = raw[i];
    if (!c) continue;
    const p = out[out.length - 1];
    const n = raw[i + 1];
    if (p && n && isL(p, c, n)) continue;
    out.push(c);
  }
  return out;
}

/** 筆の形の画素（点からのずれ。行の順）。 */
export function footprint(brush: Brush): Point[] {
  const s = Math.max(1, brush.size);
  const o = Math.floor((s - 1) / 2);
  const out: Point[] = [];
  for (let j = 0; j < s; j++) {
    for (let i = 0; i < s; i++) {
      const u = 2 * i + 1 - s;
      const v = 2 * j + 1 - s;
      if (brush.shape === 'square' || u * u + v * v <= s * s - s) out.push([i - o, j - o]);
    }
  }
  return out;
}

/** ストロークの画素（幅 × 高さの画像の中だけ。行の順、重なりなし）。 */
export function strokePixels(
  points: readonly Point[],
  brush: Brush,
  pixelPerfect: boolean,
  width: number,
  height: number,
): Point[] {
  const mask = new Uint8Array(width * height);
  const fp = footprint(brush);
  for (const [x, y] of path(points, pixelPerfect)) {
    for (const [dx, dy] of fp) {
      const px = x + dx;
      const py = y + dy;
      if (px >= 0 && py >= 0 && px < width && py < height) mask[py * width + px] = 1;
    }
  }
  const out: Point[] = [];
  mask.forEach((v, i) => {
    if (v) out.push([i % width, Math.floor(i / width)]);
  });
  return out;
}

/**
 * ストレートのアルファの source-over（8 ビット。並びは色＋アルファで、RGBA8 か GrayA8）。
 * エンジンの `imaging::composite::over` と同じ整数の式。
 */
export function over8(dst: readonly number[], src: readonly number[]): number[] {
  const n = src.length - 1;
  const sa = src[n] ?? 0;
  const da = dst[n] ?? 0;
  if (sa === 255) return [...src];
  if (sa === 0) return [...dst];
  const da2 = Math.floor((da * (255 - sa) + 127) / 255);
  const oa = sa + da2;
  if (oa === 0) return src.map(() => 0);
  const out = src.map((s, i) =>
    i === n ? oa : Math.floor((s * sa + (dst[i] ?? 0) * da2 + Math.floor(oa / 2)) / oa),
  );
  return out;
}

// ===== M23 段 1：柔らかい筆・柔らかい消しゴム（純整数・エンジンと 1 ビット完全一致） =====

/** 柔らかい筆の道具種別。 */
export type SoftTool = 'brush' | 'eraser';

/** 柔らかい筆・グラデーション・コピースタンプで共有する純整数 15 合成モード（docs/editing.md §23.2）。 */
export type SoftBlendMode =
  | 'normal'
  | 'darken'
  | 'multiply'
  | 'colorBurn'
  | 'linearBurn'
  | 'lighten'
  | 'screen'
  | 'colorDodge'
  | 'linearDodge'
  | 'overlay'
  | 'hardLight'
  | 'difference'
  | 'exclusion'
  | 'subtract'
  | 'divide';

/** 純整数 15 合成モードの定義順一覧。 */
export const SOFT_BLEND_MODES: readonly SoftBlendMode[] = [
  'normal',
  'darken',
  'multiply',
  'colorBurn',
  'linearBurn',
  'lighten',
  'screen',
  'colorDodge',
  'linearDodge',
  'overlay',
  'hardLight',
  'difference',
  'exclusion',
  'subtract',
  'divide',
];

/** 柔らかい筆の設定（`size: 1..=512`, `hardness: 0..=100`, `spacing: 1..=500`）。 */
export interface SoftBrush {
  shape: BrushShape;
  size: number;
  hardness: number;
  spacing: number;
}

/** `applySoftStrokeRgba8` の入力引数。 */
export interface SoftStrokeParams {
  tool: SoftTool;
  color: readonly [number, number, number, number] | null;
  blend: SoftBlendMode;
  brush: SoftBrush;
  flow: number;
  opacity: number;
  points: readonly Point[];
}

/** 非負 `BigInt` の床整数平方根（Rust `u128::isqrt()` と 1 ビット完全一致）。 */
function isqrtBig(n: bigint): bigint {
  if (n <= 0n) return 0n;
  if (n < 4n) return 1n;
  const bits = n.toString(2).length;
  let x = 1n << BigInt((bits + 1) >> 1);
  for (;;) {
    const y = (x + n / x) >> 1n;
    if (y >= x) return x;
    x = y;
  }
}

/** `BigInt` 最近偶数丸め除算（`d > 0n`。Rust `geom::div_round_half_even` と 1 ビット完全一致）。 */
function divRoundHalfEvenBig(n: bigint, d: bigint): bigint {
  let q = n / d;
  let r = n % d;
  if (r < 0n) {
    r += d;
    q -= 1n;
  }
  const twice = r * 2n;
  if (twice > d || (twice === d && (q & 1n) !== 0n)) {
    q += 1n;
  }
  return q;
}

/**
 * 空間ベース手ぶれ補正「ひも引っ張り（Pulled String）」の状態保持クラス（docs/editing.md §23.2）。
 * 入力・出力とも単位 `1/256 px` の整数座標。単クリック（移動量 ≤ R_stab）でも始点 `[P_0]` を必ず出力する。
 */
export class PulledStringStabilizer {
  private readonly rStab: bigint;
  private ax = 0n;
  private ay = 0n;
  private initialized = false;

  constructor(stabilizerPx: number) {
    const clamped = Number.isFinite(stabilizerPx)
      ? Math.max(0, Math.min(100, Math.trunc(stabilizerPx)))
      : 0;
    this.rStab = BigInt(clamped) * 256n;
  }

  /** 生の `1/256 px` 入力点を 1 点送り、アンカーが進めば確定点を返す。 */
  push(q: Point): Point | null {
    const qx = BigInt(q[0]);
    const qy = BigInt(q[1]);
    if (!this.initialized) {
      this.initialized = true;
      this.ax = qx;
      this.ay = qy;
      return [q[0], q[1]];
    }
    if (this.rStab === 0n) {
      this.ax = qx;
      this.ay = qy;
      return [q[0], q[1]];
    }
    const dx = qx - this.ax;
    const dy = qy - this.ay;
    const dist = isqrtBig(dx * dx + dy * dy);
    if (dist <= this.rStab) {
      return null;
    }
    const move = dist - this.rStab;
    // JS BigInt `/` はゼロ方向切り捨て（trunc_div）
    this.ax += (dx * move) / dist;
    this.ay += (dy * move) / dist;
    return [Number(this.ax), Number(this.ay)];
  }
}

/**
 * 空間ベース手ぶれ補正（Pulled String、docs/editing.md §23.2）。
 * 入力・出力とも `1/256 px` の整数座標。単クリック／微小移動でも始点 1 点を必ず返す。
 */
export function stabilizePulledString(
  rawFixedPoints: readonly Point[],
  stabilizerPx: number,
): Point[] {
  if (rawFixedPoints.length === 0) return [];
  const stab = new PulledStringStabilizer(stabilizerPx);
  const out: Point[] = [];
  for (const pt of rawFixedPoints) {
    const emitted = stab.push(pt);
    if (emitted !== null) out.push(emitted);
  }
  return out;
}

/** 柔らかい筆のダブ間隔 `step`（単位 `1/256 px`、最小 `64`）。エンジンの `dab_step` と同一。 */
export function softBrushStep(brush: SoftBrush): number {
  return Math.max(64, Math.floor((brush.size * 256 * brush.spacing) / 100));
}

/** 柔らかい筆の内側核半径 `rIn`・外縁半径 `rOut`・遷移幅 `span`（単位 `1/256 px`）。 */
export function softBrushRadii(brush: SoftBrush): { rIn: number; rOut: number; span: number } {
  const r = brush.size * 128;
  const rOut = r + 128;
  const rIn = Math.min(Math.floor((r * brush.hardness) / 100), Math.max(0, r - 128));
  return { rIn, rOut, span: rOut - rIn };
}

/**
 * 折れ線上のダブ中心列と終端余り距離を純整数で生成する（エンジンの `for_each_dab` と 1 ビット完全一致）。
 */
export function softStrokeDabs(
  points: readonly Point[],
  brush: SoftBrush,
  opts?: { carryRem?: number; skipFirst?: boolean },
): { dabs: Point[]; rem: number } {
  const skipFirst = opts?.skipFirst ?? false;
  const carryRem = opts?.carryRem ?? 0;
  const stepNum = softBrushStep(brush);
  if (skipFirst && (!Number.isInteger(carryRem) || carryRem < 0 || carryRem >= stepNum)) {
    throw new RangeError(`carryRem (${carryRem}) must be an integer in [0, ${stepNum})`);
  }
  if (points.length === 0) {
    return { dabs: [], rem: carryRem };
  }
  const step = BigInt(stepNum);
  let rem = skipFirst ? BigInt(carryRem) : 0n;
  const dabs: Point[] = [];
  const p0 = points[0];
  if (!skipFirst && p0) {
    dabs.push([p0[0], p0[1]]);
  }
  for (let i = 1; i < points.length; i++) {
    const a = points[i - 1];
    const b = points[i];
    if (!a || !b) continue;
    const ax = BigInt(a[0]);
    const ay = BigInt(a[1]);
    const dx = BigInt(b[0]) - ax;
    const dy = BigInt(b[1]) - ay;
    const segLen = isqrtBig(dx * dx + dy * dy);
    if (segLen === 0n) continue;
    let d = step - rem;
    if (d > segLen) {
      rem += segLen;
      continue;
    }
    let lastD = d;
    while (d <= segLen) {
      const cx = ax + divRoundHalfEvenBig(dx * d, segLen);
      const cy = ay + divRoundHalfEvenBig(dy * d, segLen);
      dabs.push([Number(cx), Number(cy)]);
      lastD = d;
      d += step;
    }
    rem = segLen - lastD;
  }
  return { dabs, rem: Number(rem) };
}

const SMOOTH_M = 65_535;
const SMOOTH_3M = 3 * SMOOTH_M;
const SMOOTH_M2 = SMOOTH_M * SMOOTH_M;
const SMOOTH_HALF_M2 = Math.floor(SMOOTH_M2 / 2);

function coverageFromDist(dist: number, rIn: number, rOut: number, span: number): number {
  if (dist <= rIn) return 65_535;
  if (dist >= rOut) return 0;
  const t = Math.floor(((rOut - dist) * SMOOTH_M) / span);
  return Math.floor((t * t * (SMOOTH_3M - 2 * t) + SMOOTH_HALF_M2) / SMOOTH_M2);
}

/** 1 画素のダブカバレッジ `0..=65535`（エンジンの `dab_coverage` と 1 ビット完全一致）。 */
export function dabCoverage(
  shape: BrushShape,
  dx: number,
  dy: number,
  rIn: number,
  rOut: number,
  span: number,
): number {
  if (dx >= rOut || dy >= rOut) return 0;
  const dist = shape === 'circle' ? Math.floor(Math.sqrt(dx * dx + dy * dy)) : Math.max(dx, dy);
  return coverageFromDist(dist, rIn, rOut, span);
}

function roundDiv(n: number, d: number): number {
  return Math.floor((2 * n + d) / (2 * d));
}

/** 純整数 15 合成モードの 8 ビットチャンネル演算（エンジンの `blend_channel_int(..., 255)` と 1 ビット一致）。 */
export function blendChannelInt8(mode: SoftBlendMode, b: number, s: number): number {
  switch (mode) {
    case 'normal':
      return s;
    case 'darken':
      return Math.min(b, s);
    case 'multiply':
      return roundDiv(b * s, 255);
    case 'colorBurn':
      if (b === 255) return 255;
      if (s === 0) return 0;
      return 255 - Math.min(255, roundDiv((255 - b) * 255, s));
    case 'linearBurn':
      return Math.max(0, b + s - 255);
    case 'lighten':
      return Math.max(b, s);
    case 'screen':
      return b + s - roundDiv(b * s, 255);
    case 'colorDodge':
      if (b === 0) return 0;
      if (s === 255) return 255;
      return Math.min(255, roundDiv(b * 255, 255 - s));
    case 'linearDodge':
      return Math.min(255, b + s);
    case 'hardLight':
      if (2 * s <= 255) return roundDiv(b * (2 * s), 255);
      {
        const s2 = 2 * s - 255;
        return b + s2 - roundDiv(b * s2, 255);
      }
    case 'overlay':
      if (2 * b <= 255) return roundDiv(s * (2 * b), 255);
      {
        const b2 = 2 * b - 255;
        return s + b2 - roundDiv(s * b2, 255);
      }
    case 'difference':
      return Math.abs(b - s);
    case 'exclusion':
      return b + s - roundDiv(2 * b * s, 255);
    case 'subtract':
      return Math.max(0, b - s);
    case 'divide':
      if (b === 0) return 0;
      if (s === 0) return 255;
      return Math.min(255, roundDiv(b * 255, s));
  }
}

/** 純整数 15 モードの 8 ビット RGBA Straight Alpha `source-over` 合成（エンジンと 1 ビット一致）。 */
export function compositeOverInt8(
  mode: SoftBlendMode,
  b: readonly [number, number, number, number],
  tRgb: readonly [number, number, number],
  aS: number,
): [number, number, number, number] {
  if (aS === 0) return [b[0], b[1], b[2], b[3]];
  const aB = b[3];
  if (aB === 0) return [tRgb[0], tRgb[1], tRgb[2], aS];
  const bl0 = blendChannelInt8(mode, b[0], tRgb[0]);
  const bl1 = blendChannelInt8(mode, b[1], tRgb[1]);
  const bl2 = blendChannelInt8(mode, b[2], tRgb[2]);
  if (aB === 255) {
    if (aS === 255) return [bl0, bl1, bl2, 255];
    const inv = 255 - aS;
    return [
      roundDiv(bl0 * aS + b[0] * inv, 255),
      roundDiv(bl1 * aS + b[1] * inv, 255),
      roundDiv(bl2 * aS + b[2] * inv, 255),
      255,
    ];
  }
  const wSrc = aS * (255 - aB);
  const wBoth = aS * aB;
  const wBase = aB * (255 - aS);
  const wOut = wSrc + wBoth + wBase;
  const aOut = roundDiv(wOut, 255);
  return [
    roundDiv(tRgb[0] * wSrc + bl0 * wBoth + b[0] * wBase, wOut),
    roundDiv(tRgb[1] * wSrc + bl1 * wBoth + b[1] * wBase, wOut),
    roundDiv(tRgb[2] * wSrc + bl2 * wBoth + b[2] * wBase, wOut),
    aOut,
  ];
}

const SOFT_TILE = 256;

/**
 * 柔らかい筆・柔らかい消しゴム 1 ストロークを RGBA8 画素バッファへ破壊的に適用する
 * （エンジンの `apply_soft_stroke` と 1 ビット完全一致。docs/editing.md §23.2）。
 */
export function applySoftStrokeRgba8(
  pixels: Uint8Array | Uint8ClampedArray,
  width: number,
  height: number,
  params: SoftStrokeParams,
): void {
  if (width <= 0 || height <= 0 || params.points.length === 0) return;
  const rgba: readonly [number, number, number, number] =
    params.tool === 'brush' ? (params.color ?? [0, 0, 0, 0]) : [0, 0, 0, 255];
  if (params.tool === 'brush' && rgba[3] === 0) return;

  const { rIn, rOut, span } = softBrushRadii(params.brush);
  const rOutSq = rOut * rOut;
  const rInPlus1Sq = (rIn + 1) * (rIn + 1);
  const f16 = Math.floor((params.flow * 65_535 + 50) / 100);
  const o16 = Math.floor((params.opacity * 65_535 + 50) / 100);
  const tilesX = Math.ceil(width / SOFT_TILE);
  const accTiles = new Map<number, Uint16Array>();

  const { dabs } = softStrokeDabs(params.points, params.brush);
  for (const [cx, cy] of dabs) {
    const pxMin = Math.floor((cx - rOut - 128) / 256) + 1;
    const pxMax = Math.floor((cx + rOut - 129) / 256);
    const pyMin = Math.floor((cy - rOut - 128) / 256) + 1;
    const pyMax = Math.floor((cy + rOut - 129) / 256);
    if (pxMax < 0 || pyMax < 0 || pxMin >= width || pyMin >= height) continue;

    const x0 = Math.max(0, pxMin);
    const x1 = Math.min(width - 1, pxMax);
    const y0 = Math.max(0, pyMin);
    const y1 = Math.min(height - 1, pyMax);

    const tx0 = Math.floor(x0 / SOFT_TILE);
    const tx1 = Math.floor(x1 / SOFT_TILE);
    const ty0 = Math.floor(y0 / SOFT_TILE);
    const ty1 = Math.floor(y1 / SOFT_TILE);

    for (let ty = ty0; ty <= ty1; ty++) {
      const trY = ty * SOFT_TILE;
      const trH = Math.min(SOFT_TILE, height - trY);
      const ly0 = Math.max(y0, trY);
      const ly1 = Math.min(y1, trY + trH - 1);
      for (let tx = tx0; tx <= tx1; tx++) {
        const trX = tx * SOFT_TILE;
        const trW = Math.min(SOFT_TILE, width - trX);
        const lx0 = Math.max(x0, trX);
        const lx1 = Math.min(x1, trX + trW - 1);
        const key = ty * tilesX + tx;
        let tileBuf = accTiles.get(key);

        for (let py = ly0; py <= ly1; py++) {
          const dy = Math.abs(py * 256 + 128 - cy);
          const dySq = dy * dy;
          const rowOff = (py - trY) * trW;
          for (let px = lx0; px <= lx1; px++) {
            const dx = Math.abs(px * 256 + 128 - cx);
            let cov: number;
            if (params.brush.shape === 'circle') {
              const d2 = dx * dx + dySq;
              if (d2 >= rOutSq) continue;
              cov =
                d2 < rInPlus1Sq
                  ? 65_535
                  : coverageFromDist(Math.floor(Math.sqrt(d2)), rIn, rOut, span);
            } else {
              const dist = Math.max(dx, dy);
              if (dist >= rOut) continue;
              cov = dist <= rIn ? 65_535 : coverageFromDist(dist, rIn, rOut, span);
            }
            if (cov === 0) continue;
            const aDab = Math.floor((cov * f16 + 32_767) / 65_535);
            if (aDab === 0) continue;
            if (!tileBuf) {
              tileBuf = new Uint16Array(trW * trH);
              accTiles.set(key, tileBuf);
            }
            const idx = rowOff + (px - trX);
            const prev = tileBuf[idx] ?? 0;
            tileBuf[idx] = prev + Math.floor(((65_535 - prev) * aDab + 32_767) / 65_535);
          }
        }
      }
    }
  }

  const colorA = rgba[3];
  const sRgb: readonly [number, number, number] = [rgba[0], rgba[1], rgba[2]];

  for (const [key, tileBuf] of accTiles) {
    const ty = Math.floor(key / tilesX);
    const tx = key % tilesX;
    const trX = tx * SOFT_TILE;
    const trY = ty * SOFT_TILE;
    const trW = Math.min(SOFT_TILE, width - trX);
    const trH = Math.min(SOFT_TILE, height - trY);

    for (let ry = 0; ry < trH; ry++) {
      const dstRow = (trY + ry) * width + trX;
      const accRow = ry * trW;
      for (let rx = 0; rx < trW; rx++) {
        const accV = tileBuf[accRow + rx] ?? 0;
        if (accV === 0) continue;
        let a16 = Math.floor((accV * o16 + 32_767) / 65_535);
        if (params.tool === 'brush' && colorA < 255) {
          a16 = Math.floor((a16 * (colorA * 257) + 32_767) / 65_535);
        }
        const aEff = Math.floor((a16 + 128) / 257);
        if (aEff === 0) continue;
        const off = (dstRow + rx) * 4;
        if (params.tool === 'eraser') {
          const da = pixels[off + 3] ?? 0;
          const daNew = da - Math.floor((da * aEff + 127) / 255);
          if (daNew === 0) {
            pixels[off] = 0;
            pixels[off + 1] = 0;
            pixels[off + 2] = 0;
            pixels[off + 3] = 0;
          } else {
            pixels[off + 3] = daNew;
          }
        } else {
          const out = compositeOverInt8(
            params.blend,
            [pixels[off] ?? 0, pixels[off + 1] ?? 0, pixels[off + 2] ?? 0, pixels[off + 3] ?? 0],
            sRgb,
            aEff,
          );
          pixels[off] = out[0];
          pixels[off + 1] = out[1];
          pixels[off + 2] = out[2];
          pixels[off + 3] = out[3];
        }
      }
    }
  }
}
