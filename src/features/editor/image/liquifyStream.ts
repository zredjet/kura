/**
 * ゆがみ（`image.liquify` v1）のストリーミングチャンク生成（M24 段 6。docs/editing.md §24.4）。
 *
 * Rust 側 `kura-engine/src/ops/image/liquify.rs::LiquifyStroke::check` および `for_each_dab` との 1 ビット契約：
 * - 初回チャンク（`skipFirst: false`）：必ず `carryRem === 0` かつ `prevDab` フィールドなし。
 * - 継続チャンク（`skipFirst: true`）：`0 <= carryRem < liquifyDabStep(size, spacing)` を厳守し、
 *   `tool === 'push'` のときのみ直前発火ダブ中心 `prevDab: { x, y }`（`1/256 px`）を付与、
 *   非 `push`（`bloat` / `pinch` / `twirlCw` / `twirlCcw` / `reconstruct`）では `prevDab` を一切出力しない。
 * - 0 ダブ発火に終わった微小継続区間では直前の `lastDab` を上書きせず維持し、チャンク分割 ⇔ 単一ストローク E21 1 ビット一致を守る。
 */

import {
  packFixedPoints,
  type Point,
  type SoftBrush,
  softBrushStep,
  softStrokeDabs,
} from '../../../lib/paint';

/** Rust `image.liquify` の 6 モードツール識別子（`#[serde(rename_all = "camelCase")]`）。 */
export type LiquifyEngineTool = 'push' | 'bloat' | 'pinch' | 'twirlCw' | 'twirlCcw' | 'reconstruct';

/** UI 側の 5 ツール識別子（`twirl` は詳細の渦の向き設定で `twirlCw` / `twirlCcw` へ解決）。 */
export type LiquifySubtool = 'push' | 'bloat' | 'pinch' | 'twirl' | 'reconstruct';

/** 渦ツールの回転方向。 */
export type LiquifyTwirlDir = 'cw' | 'ccw';

/** UI の 5 ツール＋渦の向き → エンジン 6 モードへ解決する。 */
export function resolveLiquifyEngineTool(
  subtool: LiquifySubtool,
  twirlDir: LiquifyTwirlDir,
): LiquifyEngineTool {
  if (subtool === 'twirl') return twirlDir === 'ccw' ? 'twirlCcw' : 'twirlCw';
  return subtool;
}

/** Rust `LiquifyStroke` の JSON 表現（`deny_unknown_fields` 厳守）。 */
export type LiquifyStrokeJson = {
  tool: LiquifyEngineTool;
  size: number;
  hardness: number;
  strength: number;
  spacing: number;
  points: string;
  carryRem: number;
  skipFirst: boolean;
  prevDab?: { x: number; y: number };
};

/** ゆがみ 1 ストロークの条件（等倍キャンバス座標基準）。 */
export interface LiquifyStreamSpec {
  tool: LiquifyEngineTool;
  /** ブラシ直径（`1..=512` px）。 */
  size: number;
  /** 硬さ（`0..=100` %）。 */
  hardness: number;
  /** 強さ（`1..=100` %）。 */
  strength: number;
  /** ダブ間隔（`1..=500` %、既定 `15`）。 */
  spacing: number;
}

/** Rust `fixed_coord_ok` の上下限（`±2^31 * 256`）。 */
const FIXED_COORD_LIMIT = 2_147_483_648 * 256;

function clampFixed(v: number): number {
  const r = Math.round(v);
  if (!Number.isFinite(r)) return 0;
  return Math.max(-FIXED_COORD_LIMIT, Math.min(FIXED_COORD_LIMIT, r));
}

function clampInt(v: number, lo: number, hi: number): number {
  const r = Math.round(v);
  if (!Number.isFinite(r)) return lo;
  return Math.max(lo, Math.min(hi, r));
}

/** Rust `liquify_dab_step(size, spacing)` と 1 ビット同一のダブ間隔（単位 `1/256 px`、`>= 64`）。 */
export function liquifyDabStep(size: number, spacing: number): number {
  const s = clampInt(size, 1, 512);
  const sp = clampInt(spacing, 1, 500);
  return softBrushStep({ shape: 'circle', size: s, hardness: 0, spacing: sp });
}

/** `LiquifyStroke` 1 件の JSON を組み立てる（Rust `LiquifyStroke::check` / `deny_unknown_fields` 厳守）。 */
export function liquifyStrokeJson(args: {
  tool: LiquifyEngineTool;
  size: number;
  hardness: number;
  strength: number;
  spacing: number;
  points: readonly Point[];
  carryRem: number;
  skipFirst: boolean;
  prevDab?: Point | null;
}): LiquifyStrokeJson {
  const size = clampInt(args.size, 1, 512);
  const hardness = clampInt(args.hardness, 0, 100);
  const strength = clampInt(args.strength, 1, 100);
  const spacing = clampInt(args.spacing, 1, 500);
  const step = liquifyDabStep(size, spacing);
  const safeCarry = args.skipFirst ? clampInt(args.carryRem, 0, step - 1) : 0;
  const out: LiquifyStrokeJson = {
    tool: args.tool,
    size,
    hardness,
    strength,
    spacing,
    points: packFixedPoints(args.points),
    carryRem: safeCarry,
    skipFirst: args.skipFirst,
  };
  if (args.skipFirst && args.tool === 'push' && args.prevDab) {
    out.prevDab = { x: clampFixed(args.prevDab[0]), y: clampFixed(args.prevDab[1]) };
  }
  return out;
}

/**
 * ゆがみ（`image.liquify`）のクライアント側ストリーミングチャンク生成器。
 * - `start(rawFixed)` で始点 `[P_0]` をバッファへ追加し、初回 `takeChunk()` で必ず 1 ダブ以上を発火させて
 *   `skipFirst: false, carryRem: 0`（`prevDab` なし）を送出する。
 * - 継続 `takeChunk()` では `[lastSentPoint, ...buffer]` を連結し、`skipFirst: true`・前回 `carryRem`・
 *   （`tool === 'push'` のときのみ）直前発火ダブ `prevDab` を 1 ビット厳密に引き継ぐ。
 */
export class LiquifyStreamBuilder {
  readonly spec: LiquifyStreamSpec;
  private readonly brush: SoftBrush;
  private buffer: Point[] = [];
  private sentFirst = false;
  private lastSentPoint: Point | null = null;
  private carryRem = 0;
  private lastDab: Point | null = null;

  constructor(spec: LiquifyStreamSpec) {
    const size = clampInt(spec.size, 1, 512);
    const hardness = clampInt(spec.hardness, 0, 100);
    const strength = clampInt(spec.strength, 1, 100);
    const spacing = clampInt(spec.spacing, 1, 500);
    this.spec = { tool: spec.tool, size, hardness, strength, spacing };
    this.brush = { shape: 'circle', size, hardness, spacing };
  }

  /** 最新の入力位置（`1/256 px`）。 */
  get anchorPoint(): Point | null {
    return this.buffer[this.buffer.length - 1] ?? this.lastSentPoint;
  }

  /** 初回チャンクを送出済みか。 */
  get hasEmittedFirst(): boolean {
    return this.sentFirst;
  }

  /** 未送出のバッファ点があるか。 */
  hasPending(): boolean {
    return this.buffer.length > 0;
  }

  /** ドラッグ開始点（`1/256 px`）を投入する。 */
  start(rawFixedPoint: Point): void {
    const pt: Point = [clampFixed(rawFixedPoint[0]), clampFixed(rawFixedPoint[1])];
    this.buffer.push(pt);
  }

  /** ドラッグ中の `1/256 px` 点を追加する（直前と完全同一座標なら無視）。追加したら true。 */
  add(rawFixedPoint: Point): boolean {
    const pt: Point = [clampFixed(rawFixedPoint[0]), clampFixed(rawFixedPoint[1])];
    const prev = this.buffer[this.buffer.length - 1] ?? this.lastSentPoint;
    if (prev && prev[0] === pt[0] && prev[1] === pt[1]) return false;
    this.buffer.push(pt);
    return true;
  }

  /** 蓄積された未送出点列を 1 つの `LiquifyStrokeJson` チャンクへ合流して取り出す。 */
  takeChunk(): LiquifyStrokeJson | null {
    if (this.buffer.length === 0) return null;
    if (!this.sentFirst) {
      const pts = this.buffer;
      this.buffer = [];
      const { dabs, rem } = softStrokeDabs(pts, this.brush, {
        carryRem: 0,
        skipFirst: false,
      });
      this.carryRem = rem;
      this.lastSentPoint = pts[pts.length - 1] ?? pts[0]!;
      // skipFirst === false && pts.length >= 1 のため必ず pts[0] 以上 1 ダブ以上が発火する
      this.lastDab = dabs.length > 0 ? dabs[dabs.length - 1]! : pts[0]!;
      this.sentFirst = true;
      return liquifyStrokeJson({
        ...this.spec,
        points: pts,
        carryRem: 0,
        skipFirst: false,
      });
    }
    const anchor = this.lastSentPoint!;
    const pts: Point[] = [anchor, ...this.buffer];
    this.buffer = [];
    const sendCarryRem = this.carryRem;
    const sendPrevDab = this.spec.tool === 'push' ? this.lastDab : null;
    const { dabs, rem } = softStrokeDabs(pts, this.brush, {
      carryRem: sendCarryRem,
      skipFirst: true,
    });
    this.carryRem = rem;
    this.lastSentPoint = pts[pts.length - 1] ?? anchor;
    // 0 ダブ発火に終わった微小区間では直前の lastDab を上書きせず維持する（E21）
    if (dabs.length > 0) {
      this.lastDab = dabs[dabs.length - 1]!;
    }
    return liquifyStrokeJson({
      ...this.spec,
      points: pts,
      carryRem: sendCarryRem,
      skipFirst: true,
      prevDab: sendPrevDab,
    });
  }
}
