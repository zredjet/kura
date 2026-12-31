/**
 * 描画の規則（エンジンの `crates/kura-engine/src/paint` と同じ。docs/editing.md §10）。
 *
 * エディタで描いている最中の仮の表示に使い、確定したらエンジンの描画結果に置き換える。
 * 両者が同じになることを、エンジンが凍結した共有のベクタ（`crates/kura-engine/tests/vectors/paint/`）で確認する。
 * どれも整数だけで計算する（32 ビットを超える値があるので、ビット演算ではなく四則演算で書く）。
 */

/** 画素の整数座標 [x, y]。 */
export type Point = readonly [number, number];

/** ブラシの形。 */
export type BrushShape = 'square' | 'circle';

/** ブラシ（大きさは 1〜255）。 */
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

/** 点の列をつないだ軌跡（同じ点が続いたら 1 つ。ピクセルパーフェクトなら L 文字の角を除く）。 */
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

/** ブラシの形の画素（点からのずれ。行の順）。 */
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

// ===== M23 段 1：柔らかいブラシ・柔らかい消しゴム（純整数・エンジンと 1 ビット完全一致） =====

/** 柔らかいブラシのツール種別。 */
export type SoftTool = 'brush' | 'eraser';

/** 柔らかいブラシ・グラデーション・コピースタンプで共有する純整数 15 合成モード（docs/editing.md §23.2）。 */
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

/** 柔らかいブラシの設定（`size: 1..=512`, `hardness: 0..=100`, `spacing: 1..=500`）。 */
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

  /** アンカーを指定座標（`1/256 px`）へ直接同期する（⇧+クリック直線の終点引き継ぎ用）。 */
  reset(anchor: Point): void {
    this.initialized = true;
    this.ax = BigInt(Math.round(anchor[0]));
    this.ay = BigInt(Math.round(anchor[1]));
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

/** 柔らかいブラシのダブ間隔 `step`（単位 `1/256 px`、最小 `64`）。エンジンの `dab_step` と同一。 */
export function softBrushStep(brush: SoftBrush): number {
  return Math.max(64, Math.floor((brush.size * 256 * brush.spacing) / 100));
}

/** 柔らかいブラシの内側核半径 `rIn`・外縁半径 `rOut`・遷移幅 `span`（単位 `1/256 px`）。 */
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
 * 柔らかいブラシ・柔らかい消しゴム 1 ストロークを RGBA8 画素バッファへ破壊的に適用する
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

// ===== M23 段 2：グラデーション（線形・円形・角度＋凍結 64×64 ブルーノイズ RPDF ディザ） =====

/** グラデーションの種別（docs/editing.md §23.3）。 */
export type GradientKind = 'linear' | 'radial' | 'angular';

/** グラデーションの停車点（ストップ）。 */
export interface GradientStop {
  /** 位置（`0..=65535`）。 */
  pos: number;
  /** 色（RGBA8 ストレートアルファ）。 */
  color: readonly [number, number, number, number];
}

/** `applyGradientRgba8` の入力引数。 */
export interface GradientParams {
  kind: GradientKind;
  /** 始点座標（`1/256 px` 固定小数点）。 */
  start: Point;
  /** 終点座標（`1/256 px` 固定小数点）。 */
  end: Point;
  stops: readonly GradientStop[];
  /** 不透明度（`1..=100`）。 */
  opacity: number;
  blend: SoftBlendMode;
  dither: boolean;
  /** トリム済みフレームのキャンバス座標オフセット（画像は `[0, 0]`）。 */
  offset?: Point;
}

const BLUE_NOISE_64_B64 =
  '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';

const STD_B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';

function decodeStdBase64(text: string): Uint8Array {
  const clean = text.replace(/=+$/, '');
  const out = new Uint8Array(Math.floor((clean.length * 3) / 4));
  let pos = 0;
  for (let i = 0; i < clean.length; i += 4) {
    const c0 = STD_B64.indexOf(clean.charAt(i));
    const c1 = STD_B64.indexOf(clean.charAt(i + 1));
    const c2 = i + 2 < clean.length ? STD_B64.indexOf(clean.charAt(i + 2)) : -1;
    const c3 = i + 3 < clean.length ? STD_B64.indexOf(clean.charAt(i + 3)) : -1;
    const v = (c0 << 18) | (c1 << 12) | ((c2 >= 0 ? c2 : 0) << 6) | (c3 >= 0 ? c3 : 0);
    out[pos++] = (v >>> 16) & 0xff;
    if (c2 >= 0) out[pos++] = (v >>> 8) & 0xff;
    if (c3 >= 0) out[pos++] = v & 0xff;
  }
  return out;
}

/** 凍結 64×64 Void-and-Cluster ブルーノイズ表（4,096 バイト、`BLUE_NOISE_64[(y & 63) * 64 + (x & 63)]`）。 */
export const BLUE_NOISE_64: Uint8Array = decodeStdBase64(BLUE_NOISE_64_B64);

const TAU = Math.PI * 2;
const FRAC_PI_2 = Math.PI / 2;
const FRAC_PI_4 = Math.PI / 4;
const RAD_TO_U16 = 65_535 / TAU;

const ATAN2_A0 = 0.9999989409722454;
const ATAN2_A1 = 0.6568035033003334;
const ATAN2_A2 = 0.04064813111547758;
const ATAN2_B1 = 0.9900823271836042;
const ATAN2_B2 = 0.17117887063392503;

function isSignNegative(v: number): boolean {
  return v < 0 || Object.is(v, -0);
}

function atan2ApproxFinite(y: number, x: number): number {
  const ax = Math.abs(x);
  const ay = Math.abs(y);
  const swap = ay > ax;
  const mn = swap ? ax : ay;
  const mx = swap ? ay : ax;
  const m2 = mn * mn;
  const mx2 = mx * mx;
  const mx4 = mx2 * mx2;
  const num = mn * (ATAN2_A0 * mx4 + m2 * (ATAN2_A1 * mx2 + ATAN2_A2 * m2));
  const den = mx * (mx4 + m2 * (ATAN2_B1 * mx2 + ATAN2_B2 * m2));
  const r0 = num / den;
  const r1 = swap ? FRAC_PI_2 - r0 : r0;
  const r2 = x < 0 ? Math.PI - r1 : r1;
  return isSignNegative(y) ? -r2 : r2;
}

/**
 * 2 引数の逆正接の純 IEEE-754 `f64` 四則近似（Rust `math::atan2_approx` と 1 ビット完全一致。docs/editing.md §23.3）。
 *
 * `+ - * /` と `Math.abs` のみ（`[5/4]` 斉次有理式）で計算するため V8 / WebKit JSC / Rust（arm64・x86_64）間で
 * 1 ビットまで一致する。最大誤差 `< 3 × 10⁻⁷ rad`（`u16` 1 LSB の 1/300 以下）。式と係数は凍結する。
 */
export function atan2Approx(y: number, x: number): number {
  if (Number.isNaN(x) || Number.isNaN(y)) return Number.NaN;
  const ax = Math.abs(x);
  const ay = Math.abs(y);
  if (ax === 0 && ay === 0) {
    if (isSignNegative(x)) {
      return isSignNegative(y) ? -Math.PI : Math.PI;
    }
    return isSignNegative(y) ? -0 : 0;
  }
  if (!Number.isFinite(ax) || !Number.isFinite(ay)) {
    let r: number;
    if (!Number.isFinite(ax) && !Number.isFinite(ay)) {
      r = x < 0 ? 3 * FRAC_PI_4 : FRAC_PI_4;
    } else if (!Number.isFinite(ay)) {
      r = FRAC_PI_2;
    } else if (x < 0) {
      r = Math.PI;
    } else {
      r = 0;
    }
    return isSignNegative(y) ? -r : r;
  }
  const mx = ay > ax ? ay : ax;
  if (mx > 1e50 || mx < 1e-50) {
    return atan2ApproxFinite(y / mx, x / mx);
  }
  return atan2ApproxFinite(y, x);
}

function divRoundHalfEvenBigUnsigned(n: bigint, d: bigint): bigint {
  const q = n / d;
  const r = n - q * d;
  const hi = d - r;
  return r > hi || (r === hi && (q & 1n) !== 0n) ? q + 1n : q;
}

function roundTiesEven(x: number): number {
  const f = Math.floor(x);
  const frac = x - f;
  if (frac > 0.5) return f + 1;
  if (frac < 0.5) return f;
  return f % 2 === 0 ? f : f + 1;
}

/**
 * キャンバス整数座標 `(x, y)` の画素中心におけるグラデーション位置 `t ∈ [0, 65535]`
 * （`linear`/`radial`/`angular` すべてエンジンの `gradient_t` と 1 ビット完全一致）。
 */
export function gradientPosition(
  kind: GradientKind,
  start: Point,
  end: Point,
  x: number,
  y: number,
): number {
  const sx = BigInt(start[0]);
  const sy = BigInt(start[1]);
  const dx = BigInt(end[0]) - sx;
  const dy = BigInt(end[1]) - sy;
  const cx = BigInt(x) * 256n + 128n;
  const cy = BigInt(y) * 256n + 128n;
  const px = cx - sx;
  const py = cy - sy;

  if (kind === 'linear') {
    const lenSq = dx * dx + dy * dy;
    if (lenSq === 0n) return 0;
    const dot = px * dx + py * dy;
    if (dot <= 0n) return 0;
    if (dot >= lenSq) return 65_535;
    return Number(divRoundHalfEvenBigUnsigned(dot * 65_535n, lenSq));
  }
  if (kind === 'radial') {
    const r = isqrtBig(dx * dx + dy * dy);
    if (r === 0n) return 65_535;
    const d = isqrtBig(px * px + py * py);
    if (d >= r) return 65_535;
    return Number(divRoundHalfEvenBigUnsigned(d * 65_535n, r));
  }
  // angular（純 IEEE-754 四則 atan2Approx で Rust と 1 ビット完全一致）
  if ((dx === 0n && dy === 0n) || (px === 0n && py === 0n)) return 0;
  const a0 = atan2Approx(Number(dy), Number(dx));
  const a = atan2Approx(Number(py), Number(px));
  const d0 = a - a0;
  const d1 = d0 < 0 ? d0 + TAU : d0;
  const delta = d1 >= TAU ? 0 : d1;
  return Math.max(0, Math.min(65_535, roundTiesEven(delta * RAD_TO_U16)));
}

function expandStopColor16(
  c: readonly [number, number, number, number],
): [number, number, number, number] {
  if (c[3] === 0) return [0, 0, 0, 0];
  return [c[0] * 257, c[1] * 257, c[2] * 257, c[3] * 257];
}

/**
 * 多点ストップを位置 `t ∈ [0, 65535]` で 16 ビット乗算済み線形補間し、ストレート RGBA16 を返す
 * （エンジンの `sample_stops_16` と 1 ビット完全一致）。
 */
export function sampleGradientStop16(
  stops: readonly GradientStop[],
  t: number,
): [number, number, number, number] {
  if (stops.length === 0) return [0, 0, 0, 0];
  const first = stops[0];
  const last = stops[stops.length - 1];
  if (!first || !last) return [0, 0, 0, 0];
  if (t <= first.pos) return expandStopColor16(first.color);
  if (t >= last.pos) return expandStopColor16(last.color);
  // upper_bound: stops[i].pos > t となる最初の添字
  let lo = 0;
  let hi = stops.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    const s = stops[mid];
    if (s && s.pos <= t) {
      lo = mid + 1;
    } else {
      hi = mid;
    }
  }
  const s0 = stops[lo - 1];
  const s1 = stops[lo];
  if (!s0 || !s1) return [0, 0, 0, 0];
  const span = s1.pos - s0.pos;
  const w1 = t - s0.pos;
  if (w1 === 0) return expandStopColor16(s0.color);
  const w0 = span - w1;
  const a0 = s0.color[3] * 257;
  const a1 = s1.color[3] * 257;
  const aSum = a0 * w0 + a1 * w1;
  const a16 = roundDiv(aSum, span);
  if (a16 === 0) return [0, 0, 0, 0];
  const r0 = s0.color[0] * 257;
  const g0 = s0.color[1] * 257;
  const b0 = s0.color[2] * 257;
  const r1 = s1.color[0] * 257;
  const g1 = s1.color[1] * 257;
  const b1 = s1.color[2] * 257;
  return [
    roundDiv(r0 * a0 * w0 + r1 * a1 * w1, aSum),
    roundDiv(g0 * a0 * w0 + g1 * a1 * w1, aSum),
    roundDiv(b0 * a0 * w0 + b1 * a1 * w1, aSum),
    a16,
  ];
}

/** 16 ビット値を 8 ビット値へ量子化する（`dither === true` 時は 64×64 ブルーノイズ無偏 RPDF）。 */
export function dither16To8(v16: number, x: number, y: number, dither: boolean): number {
  if (dither) {
    const bn = BLUE_NOISE_64[((y & 63) << 6) | (x & 63)] ?? 0;
    return Math.floor((v16 + bn + 1) / 257);
  }
  return Math.floor((v16 + 128) / 257);
}

/**
 * グラデーション 1 回を RGBA8 画素バッファへ破壊的に適用する
 * （線形・円形・角度すべてエンジンの `apply_gradient` と 1 ビット完全一致。docs/editing.md §23.3）。
 */
export function applyGradientRgba8(
  pixels: Uint8Array | Uint8ClampedArray,
  width: number,
  height: number,
  params: GradientParams,
): void {
  if (width <= 0 || height <= 0 || params.opacity <= 0 || params.stops.length === 0) return;
  const ox = params.offset?.[0] ?? 0;
  const oy = params.offset?.[1] ?? 0;
  const o16 = Math.floor((params.opacity * 65_535 + 50) / 100);
  for (let ly = 0; ly < height; ly++) {
    const y = oy + ly;
    const bnRowOff = (y & 63) << 6;
    for (let lx = 0; lx < width; lx++) {
      const x = ox + lx;
      const t = gradientPosition(params.kind, params.start, params.end, x, y);
      const rgba16 = sampleGradientStop16(params.stops, t);
      const aEff16 =
        params.opacity === 100 ? rgba16[3] : Math.floor((rgba16[3] * o16 + 32_767) / 65_535);
      const a8 = Math.floor((aEff16 + 128) / 257);
      if (a8 === 0) continue;
      const bias = params.dither ? (BLUE_NOISE_64[bnRowOff | (x & 63)] ?? 0) + 1 : 128;
      const r8 = Math.floor((rgba16[0] + bias) / 257);
      const g8 = Math.floor((rgba16[1] + bias) / 257);
      const b8 = Math.floor((rgba16[2] + bias) / 257);
      const off = (ly * width + lx) * 4;
      if (params.blend === 'normal' && a8 === 255) {
        pixels[off] = r8;
        pixels[off + 1] = g8;
        pixels[off + 2] = b8;
        pixels[off + 3] = 255;
      } else {
        const out = compositeOverInt8(
          params.blend,
          [pixels[off] ?? 0, pixels[off + 1] ?? 0, pixels[off + 2] ?? 0, pixels[off + 3] ?? 0],
          [r8, g8, b8],
          a8,
        );
        pixels[off] = out[0];
        pixels[off + 1] = out[1];
        pixels[off + 2] = out[2];
        pixels[off + 3] = out[3];
      }
    }
  }
}
