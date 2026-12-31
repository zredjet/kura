/**
 * 修正ブラシ 6 種のストリーミングチャンク生成と修復赤マスク仮描画（M23 段 6。docs/editing.md §23.4・§23.5）。
 *
 * - `RetouchStreamBuilder`（指先・コピースタンプ・覆い焼き／焼き込み・スポンジ・ぼかし／シャープ）：
 *   1. 入力座標（`1/256 px`）を `PulledStringStabilizer`（0..=100px、単クリック `[P_0]` 保証）へ通す。
 *   2. 飛行中の `pointermove` 点をクライアントバッファへ蓄積し、次チャンク送出時に 1 つの
 *      `PaintAction::Retouch` へ合流する（単一 in-flight 制御と組み合わせて IPC 滞留を防ぐ）。
 *   3. `softStrokeDabs`（エンジン `for_each_dab` と 1 ビット同一）でチャンク境界の
 *      `carryRem`・`skipFirst`・`prevDab`（`smudge` 専用）を厳密追跡する。
 *      0 ダブ発火に終わった微小区間では直前の `prevDab` を上書きせず次チャンクへ維持し、E21 1 ビット一致を保つ。
 * - `HealStrokeBuilder`（スポット修復・修復ブラシ）：
 *   - 非ストリーミング単一確定（`skipFirst: false` 固定）。ドラッグ中は `tokens.css` の `--mask-overlay` を
 *     `selectionDraw::resolveSelectionColors` で実行時解決した半透明赤を `StrokeOverlay` へ 60fps 仮描画し、`pointerup` で 1 操作確定する。
 */

import {
  packFixedPoints,
  type Point,
  PulledStringStabilizer,
  type SoftBlendMode,
  type SoftBrush,
  softStrokeDabs,
} from '../../../lib/paint';
import { resolveSelectionColors } from './selectionDraw';
import { StrokeOverlay } from './stroke';
import type { EditorTool, SpongeMode, ToneRange } from './toolStore';
import type { Rect } from './viewMath';

/** 修復マスク仮描画の 8bit RGBA タプル。 */
export type HealMaskRgba = readonly [number, number, number, number];

/**
 * `tokens.css` の `--mask-overlay` を `selectionDraw::resolveSelectionColors` 経由で実行時解決し、
 * `StrokeOverlay` 用の 8bit RGBA（`[r, g, b, a8]`）を返す（未解決時は `null`）。
 */
export function resolveHealMaskRgba(el: Element | null | undefined): HealMaskRgba | null {
  const target = el ?? (typeof document !== 'undefined' ? document.documentElement : null);
  if (!target) return null;
  const rgba = resolveSelectionColors(target).overlayRgba;
  if (!rgba) return null;
  return [
    Math.round(rgba[0]),
    Math.round(rgba[1]),
    Math.round(rgba[2]),
    Math.min(255, Math.max(0, Math.round(rgba[3] * 255))),
  ];
}

/** `Step::PaintStream` でストリーミング送信する修正ツール 7 種（Rust `RetouchKind` 5 種へ対応）。 */
export type StreamingRetouchTool =
  'smudge' | 'cloneStamp' | 'dodge' | 'burn' | 'sponge' | 'blur' | 'sharpen';

/** `Step::PaintStream` 対象の修正ツールか（修復 2 種は非ストリーミング単一確定のため含めない）。 */
export function isStreamingRetouchTool(tool: EditorTool): tool is StreamingRetouchTool {
  return (
    tool === 'smudge' ||
    tool === 'cloneStamp' ||
    tool === 'dodge' ||
    tool === 'burn' ||
    tool === 'sponge' ||
    tool === 'blur' ||
    tool === 'sharpen'
  );
}

/** Rust `RetouchKind` に対応する JSON 表現（`deny_unknown_fields` 厳守）。 */
export type RetouchKindJson =
  | { tool: 'smudge'; strength: number }
  | { tool: 'clone'; delta: { x: number; y: number }; flow: number; blend: SoftBlendMode }
  | { tool: 'heal'; mode: { mode: 'spot' } | { mode: 'source'; delta: { x: number; y: number } } }
  | { tool: 'dodgeBurn'; kind: 'dodge' | 'burn'; range: ToneRange; exposure: number }
  | { tool: 'sponge'; mode: SpongeMode; flow: number }
  | { tool: 'blurSharpen'; kind: 'blur' | 'sharpen'; strength: number };

/** Rust `PaintAction::Retouch` の JSON 表現（`prevDab` は `smudge && skipFirst` 時のみ出力）。 */
export type RetouchActionJson = {
  type: 'retouch';
  kind: RetouchKindJson;
  brush: {
    shape: SoftBrush['shape'];
    size: number;
    hardness: number;
    spacing: number;
  };
  points: string;
  carryRem: number;
  skipFirst: boolean;
  prevDab?: { x: number; y: number };
  frame: number;
};

/** `PaintAction::Retouch` 1 件の JSON を組み立てる（Rust `check_retouch` / `deny_unknown_fields` 厳守）。 */
export function retouchAction(args: {
  kind: RetouchKindJson;
  brush: SoftBrush;
  points: readonly Point[];
  carryRem: number;
  skipFirst: boolean;
  prevDab?: Point | null;
  frame: number;
}): RetouchActionJson {
  const base: RetouchActionJson = {
    type: 'retouch',
    kind: args.kind,
    brush: {
      shape: args.brush.shape,
      size: args.brush.size,
      hardness: args.brush.hardness,
      spacing: args.brush.spacing,
    },
    points: packFixedPoints(args.points),
    carryRem: args.skipFirst ? args.carryRem : 0,
    skipFirst: args.skipFirst,
    frame: args.frame,
  };
  if (args.skipFirst && args.kind.tool === 'smudge' && args.prevDab) {
    base.prevDab = { x: Math.round(args.prevDab[0]), y: Math.round(args.prevDab[1]) };
  }
  return base;
}

/** ストリーミング修正 1 ストロークの条件。 */
export interface RetouchStreamSpec {
  kind: Exclude<RetouchKindJson, { tool: 'heal' }>;
  brush: SoftBrush;
  stabilizerPx: number;
  frame: number;
}

/**
 * ストリーミング修正 5 種のクライアント側チャンク生成器。
 * - `start(rawFixed)` で始点 `[P_0]` を確定し、`add(rawFixed)` で後続点を `PulledStringStabilizer` 経由で蓄積する。
 * - `takeChunk()` で未送信点列を 1 つの `PaintAction::Retouch` へ合ストリーミング、チャンク 2 以降は直前末尾点を先頭へ連結して
 *   `skipFirst: true`・`carryRem`・（`smudge` 専用）`prevDab` を 1 ビット厳密引き継ぎする。
 */
export class RetouchStreamBuilder {
  private readonly stabilizer: PulledStringStabilizer;
  private buffer: Point[] = [];
  private sentFirst = false;
  private lastSentPoint: Point | null = null;
  private carryRem = 0;
  private lastDab: Point | null = null;

  constructor(readonly spec: RetouchStreamSpec) {
    this.stabilizer = new PulledStringStabilizer(spec.stabilizerPx);
  }

  /** 現在の安定化済みペン先位置（`1/256 px`。Pulled String ガイド線・ソース十字追従用）。 */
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

  /** ドラッグ開始点を渡す（単クリックでも始点 `[P_0]` 1 点を必ずバッファへ投入する）。 */
  start(rawFixedPoint: Point): void {
    const pt: Point = [Math.round(rawFixedPoint[0]), Math.round(rawFixedPoint[1])];
    const emitted = this.stabilizer.push(pt);
    if (emitted) this.buffer.push([emitted[0], emitted[1]]);
  }

  /** ドラッグ中の `1/256 px` 点を 1 点足す（ひも長未満・直前重複点は無視）。追加したら true。 */
  add(rawFixedPoint: Point): boolean {
    const pt: Point = [Math.round(rawFixedPoint[0]), Math.round(rawFixedPoint[1])];
    const emitted = this.stabilizer.push(pt);
    if (!emitted) return false;
    const prev = this.buffer[this.buffer.length - 1] ?? this.lastSentPoint;
    if (prev && prev[0] === emitted[0] && prev[1] === emitted[1]) return false;
    this.buffer.push([emitted[0], emitted[1]]);
    return true;
  }

  /**
   * 蓄積された未送出点列を 1 つのチャンク `RetouchActionJson` として取り出す。
   * - 未送出点がなければ `null`。
   * - 初回チャンク：`skipFirst: false, carryRem: 0`（`prevDab` なし）。
   * - 継続チャンク：`[lastSentPoint, ...buffer]`、`skipFirst: true`、前回 `carryRem`、および `smudge` 時のみ前回 `lastDab`。
   *   当該チャンク内で 0 ダブ発火に終わった微小区間でも `lastDab` を維持して次チャンクへ渡す（E21 厳守）。
   */
  takeChunk(): RetouchActionJson | null {
    if (this.buffer.length === 0) return null;
    if (!this.sentFirst) {
      const pts = this.buffer;
      this.buffer = [];
      const { dabs, rem } = softStrokeDabs(pts, this.spec.brush, {
        carryRem: 0,
        skipFirst: false,
      });
      this.carryRem = rem;
      this.lastSentPoint = pts[pts.length - 1] ?? pts[0]!;
      this.lastDab = dabs.length > 0 ? dabs[dabs.length - 1]! : pts[0]!;
      this.sentFirst = true;
      return retouchAction({
        kind: this.spec.kind,
        brush: this.spec.brush,
        points: pts,
        carryRem: 0,
        skipFirst: false,
        frame: this.spec.frame,
      });
    }
    const anchor = this.lastSentPoint!;
    const pts: Point[] = [anchor, ...this.buffer];
    this.buffer = [];
    const sendCarryRem = this.carryRem;
    const sendPrevDab = this.spec.kind.tool === 'smudge' ? this.lastDab : null;
    const { dabs, rem } = softStrokeDabs(pts, this.spec.brush, {
      carryRem: sendCarryRem,
      skipFirst: true,
    });
    this.carryRem = rem;
    this.lastSentPoint = pts[pts.length - 1] ?? anchor;
    // 0 ダブ微小区間では直前の lastDab を保持する（E21）
    if (dabs.length > 0) {
      this.lastDab = dabs[dabs.length - 1]!;
    }
    return retouchAction({
      kind: this.spec.kind,
      brush: this.spec.brush,
      points: pts,
      carryRem: sendCarryRem,
      skipFirst: true,
      prevDab: sendPrevDab,
      frame: this.spec.frame,
    });
  }
}

/** 修復ブラシ（スポット修復／修復ブラシ）の 1 本の条件。 */
export interface HealStrokeSpec {
  mode: { mode: 'spot' } | { mode: 'source'; delta: { x: number; y: number } };
  brush: SoftBrush;
  stabilizerPx: number;
  frame: number;
  /** 描ける範囲（キャンバス座標系。対象レイヤーがある場合は `pixelLayerPaintBounds` 交差矩形）。 */
  bounds: Rect;
}

/**
 * 修復ブラシの進行中ビルダー（M23 段 6）：
 * - ドラッグ中は `PulledStringStabilizer`＋`softStrokeDabs` で半透明赤マスク（`--mask-overlay`）を
 *   `StrokeOverlay` へ 60fps 仮描画する。
 * - `pointerup` で非ストリーミング単一 `PaintAction::Retouch { kind: { tool: 'heal', mode } }` を返す。
 */
export class HealStrokeBuilder {
  readonly points: Point[] = [];
  private readonly stabilizer: PulledStringStabilizer;
  private readonly maskAlpha: number;
  private carryRem = 0;
  private dabCount = 0;

  constructor(
    readonly spec: HealStrokeSpec,
    private readonly overlay: StrokeOverlay,
    maskRgba: HealMaskRgba | null,
  ) {
    this.stabilizer = new PulledStringStabilizer(spec.stabilizerPx);
    this.maskAlpha = maskRgba ? maskRgba[3] : 0;
  }

  /** 現在の安定化済みペン先位置（`1/256 px`）。 */
  get anchorPoint(): Point | null {
    return this.points.length > 0 ? (this.points[this.points.length - 1] ?? null) : null;
  }

  /** 打った仮マスクダブ数（テスト用）。 */
  get totalDabs(): number {
    return this.dabCount;
  }

  /** 描き始めの 1 点を渡す（必ず始点 1 ダブを打つ）。 */
  start(rawFixedPoint: Point): number {
    const pt: Point = [Math.round(rawFixedPoint[0]), Math.round(rawFixedPoint[1])];
    const emitted = this.stabilizer.push(pt);
    if (!emitted) return 0;
    return this.appendStabilized(emitted);
  }

  /** ドラッグ中の `1/256 px` 座標を 1 点足す。 */
  add(rawFixedPoint: Point): number {
    const pt: Point = [Math.round(rawFixedPoint[0]), Math.round(rawFixedPoint[1])];
    const emitted = this.stabilizer.push(pt);
    if (!emitted) return 0;
    return this.appendStabilized(emitted);
  }

  /** 非ストリーミング単一 `PaintAction::Retouch`（`Heal`）を組み立てて返す。 */
  finish(): RetouchActionJson {
    return retouchAction({
      kind: { tool: 'heal', mode: this.spec.mode },
      brush: this.spec.brush,
      points: this.points,
      carryRem: 0,
      skipFirst: false,
      frame: this.spec.frame,
    });
  }

  private appendStabilized(pt: Point): number {
    const prev = this.points[this.points.length - 1];
    if (prev && prev[0] === pt[0] && prev[1] === pt[1]) return 0;
    const isFirst = this.points.length === 0;
    this.points.push([pt[0], pt[1]]);
    const { dabs, rem } = isFirst
      ? softStrokeDabs([pt], this.spec.brush, { carryRem: 0, skipFirst: false })
      : softStrokeDabs([prev!, pt], this.spec.brush, { carryRem: this.carryRem, skipFirst: true });
    this.carryRem = rem;
    if (dabs.length === 0) return 0;
    this.dabCount += dabs.length;
    // `--mask-overlay` から実行時解決したアルファで 60fps 赤マスク軌跡を仮描画
    if (this.maskAlpha > 0) {
      this.overlay.stampSoftDabs(dabs, this.spec.brush, 100, 100, this.maskAlpha);
    }
    return dabs.length;
  }
}

/** 修復ブラシの赤マスク仮描画用 `StrokeOverlay` を作る（`maskRgba` は `--mask-overlay` の実行時解決値）。 */
export function createHealMaskOverlay(
  spec: HealStrokeSpec,
  maskRgba: HealMaskRgba | null,
): StrokeOverlay {
  return new StrokeOverlay(spec.frame, spec.bounds, 'over', maskRgba ?? [0, 0, 0, 0], 'normal');
}
