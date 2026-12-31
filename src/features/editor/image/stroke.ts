/**
 * 描いている最中の仮のストローク・柔らかいブラシ・グラデーション（docs/editing.md §10・§23.2・§23.3）。
 *
 * - `StrokeBuilder`：ドット絵ペン・ドット消しゴムの仮のストローク。`src/lib/paint.ts` の `path`・`footprint` で経路を求め直し、
 *   増えた画素だけを `plot` に渡す。置いた画素の和はエンジンの `strokePixels` と同じ（stroke.test.ts が照合する）。
 * - `SoftStrokeBuilder`：M23 柔らかいブラシ・柔らかい消しゴムの仮のストローク。`1/256 px` 固定小数点座標を `PulledStringStabilizer`
 *   で安定化し、`softStrokeDabs`（`carryRem`・`skipFirst` 引き継ぎ）・`softBrushRadii`・`dabCoverage` と疎な `256×256`
 *   `Uint16Array` 累積マスクで 60fps 仮描画する（単クリックでも始点 1 ダブ保証、エンジン `apply_soft_stroke` と 1 ビット同一規則）。
 * - `GradientOverlay`：M23 グラデーションのドラッグ中 60fps ライブ仮描画。`applyGradientRgba8`（凍結 64×64 ブルーノイズ共有）
 *   と整数 15 合成モードで描画し、確定後は `OverlayTracker` により Rust タイル到着まで 0 ms フリッカーなしで引き継ぐ。
 * - `StrokeOverlay`：仮の画素を 256 の区画ごとの RGBA のバー（色）とオーバーレイ（アルファ）に持つ。描き方は重ねる（色を
 *   source-over または整数 15 合成モード）・置き換え（オーバーレイで destination-out してから色）・消しゴム（オーバーレイで destination-out）・
 *   `eraseGuide`（レイヤー文書での非破壊仮軌跡：背景をくり抜かずに表示）。
 * - `OverlayTracker`：仮のストローク・グラデーションの寿命管理。
 */

import {
  type Brush,
  dabCoverage,
  footprint,
  type GradientKind,
  type GradientStop,
  packFixedPoints,
  packPoints,
  path,
  type Point,
  PulledStringStabilizer,
  type SoftBlendMode,
  type SoftBrush,
  softBrushRadii,
  softStrokeDabs,
} from '../../../lib/paint';
import type { Rect } from './viewMath';

/** 描画の色（RGBA8 のストレート。パレットの画像はスポイトで取得した番号）。 */
export interface PaintColor {
  rgba: [number, number, number, number];
  index: number | null;
}

export type StrokeTool = 'pen' | 'eraser';
export type Blend = 'over' | 'replace';

/** 1 本のブラシ（ドット絵ペン／ドット消しゴム）の条件。 */
export interface StrokeSpec {
  tool: StrokeTool;
  /** ペンの色（消しゴムは null）。 */
  color: PaintColor | null;
  blend: Blend;
  brush: Brush;
  pixelPerfect: boolean;
  /** フレームの番号（画像は 0）。 */
  frame: number;
  /** 描ける範囲（フレームの矩形、レイヤー文書では対象レイヤーとキャンバスの交差矩形）。外の画素は仮描きしない。 */
  bounds: Rect;
  /** パレットの画像（色は番号で送り、置き換えだけ）。 */
  indexed: boolean;
  /** レイヤー文書へ描くか（true のとき合成済み背景へ destination-out を掛けない。M22 段 5 C2）。 */
  layered?: boolean;
}

/** 1 本の柔らかいブラシ／柔らかい消しゴムの条件（M23 段 5）。 */
export interface SoftStrokeSpec {
  tool: 'brush' | 'eraser';
  /** ブラシの色（消しゴムは null）。 */
  color: PaintColor | null;
  /** 合成モード（消しゴム時は `'normal'`）。 */
  blend: SoftBlendMode;
  brush: SoftBrush;
  /** 流量（1..=100 %）。 */
  flow: number;
  /** 不透明度（1..=100 %）。 */
  opacity: number;
  /** Pulled String 手ぶれ補正のひも長（0..=100 px）。 */
  stabilizerPx: number;
  /** フレームの番号（画像は 0）。 */
  frame: number;
  /** 描ける範囲（キャンバス座標系）。 */
  bounds: Rect;
  /** レイヤー文書へ描くか（true のとき消しゴム仮描画は下層貫通を避ける非破壊 `eraseGuide`）。 */
  layered?: boolean;
}

/** グラデーション 1 回の条件（M23 段 5）。 */
export interface GradientSpec {
  kind: GradientKind;
  /** 始点座標（`1/256 px` 固定小数点）。 */
  start: Point;
  /** 終点座標（`1/256 px` 固定小数点）。 */
  end: Point;
  /** 停車点列（2〜32 個、`pos: 0..=65535` 昇順）。 */
  stops: readonly GradientStop[];
  /** 不透明度（1..=100 %）。 */
  opacity: number;
  /** 合成モード（整数 15 種）。 */
  blend: SoftBlendMode;
  /** 64×64 ブルーノイズディザ ON/OFF。 */
  dither: boolean;
  /** フレームの番号（画像は 0）。 */
  frame: number;
  /** 描ける範囲（キャンバス座標系）。 */
  bounds: Rect;
}

/** 点を足しながら経路と画素を求める（ドット絵ペン／ドット消しゴム）。 */
export class StrokeBuilder {
  readonly points: Point[] = [];
  private placed = 0;
  private trail: Point[] = [];
  private readonly stamp: Point[];

  constructor(
    readonly spec: StrokeSpec,
    private readonly plot: (x: number, y: number) => void,
  ) {
    this.stamp = footprint(spec.brush);
  }

  /** 点を足す（前と同じ点なら何もしない）。新しく置いた経路の点の数を返す。 */
  add(p: Point): number {
    const last = this.points[this.points.length - 1];
    if (last && last[0] === p[0] && last[1] === p[1]) return 0;
    this.points.push([p[0], p[1]]);
    return this.place(false);
  }

  /** 描き終える（最後の点も置く）。 */
  finish(): number {
    return this.place(true);
  }

  /** 求め直した軌跡（テスト用）。 */
  get pathPoints(): readonly Point[] {
    return this.trail;
  }

  private place(final: boolean): number {
    const next = path(this.points, this.spec.pixelPerfect);
    const keep = Math.min(this.placed, next.length);
    this.trail = next;
    const upto = final || !this.spec.pixelPerfect ? next.length : next.length - 1;
    let n = 0;
    for (let i = keep; i < upto; i++) {
      const c = next[i];
      if (!c) continue;
      for (const [dx, dy] of this.stamp) this.plot(c[0] + dx, c[1] + dy);
      n++;
    }
    this.placed = Math.max(keep, upto);
    return n;
  }
}

/**
 * 柔らかいブラシ・柔らかい消しゴムの進行中ビルダー（M23 段 5）。
 * - `PulledStringStabilizer` で手ぶれ補正しつつ、`softStrokeDabs`（`carryRem`/`skipFirst` 引き継ぎ）で
 *   増分ダブのみを `StrokeOverlay` へスタンプする。
 * - 単クリック（移動量 `<= R_stab`）でも必ず始点 1 点 `[P_0]`・1 ダブを保証する。
 */
export class SoftStrokeBuilder {
  readonly points: Point[] = [];
  private readonly stabilizer: PulledStringStabilizer;
  private carryRem = 0;
  private dabCount = 0;

  constructor(
    readonly spec: SoftStrokeSpec,
    private readonly overlay: StrokeOverlay,
  ) {
    this.stabilizer = new PulledStringStabilizer(spec.stabilizerPx);
  }

  /** 現在の安定化済みペン先位置（`1/256 px`）。 */
  get anchorPoint(): Point | null {
    return this.points.length > 0 ? (this.points[this.points.length - 1] ?? null) : null;
  }

  /** 描き始めの 1 点を渡す（必ず始点 1 ダブを打つ）。 */
  start(rawFixedPoint: Point): number {
    const emitted = this.stabilizer.push(rawFixedPoint);
    if (!emitted) return 0;
    return this.appendStabilized(emitted);
  }

  /** ドラッグ中の `1/256 px` 座標を 1 点足す（ひも長未満の移動は保留）。 */
  add(rawFixedPoint: Point): number {
    const emitted = this.stabilizer.push(rawFixedPoint);
    if (!emitted) return 0;
    return this.appendStabilized(emitted);
  }

  /** ⇧ クリック直線用：手ぶれ補正を経由せず指定座標まで直結し、以後の継続ドラッグ用にアンカーも同期する。 */
  addDirect(fixedPoint: Point): number {
    const pt: Point = [Math.round(fixedPoint[0]), Math.round(fixedPoint[1])];
    this.stabilizer.reset(pt);
    return this.appendStabilized(pt);
  }

  /** 描き終え（`start()` が必ず `[P_0]` 1 点を即時確定するため、単クリック時も 1 ダブを保証）。 */
  finish(): readonly Point[] {
    return this.points;
  }

  /** 打ったダブ総数（テスト用）。 */
  get totalDabs(): number {
    return this.dabCount;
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
    const colorA = this.spec.tool === 'brush' ? (this.spec.color?.rgba[3] ?? 255) : 255;
    this.overlay.stampSoftDabs(
      dabs,
      this.spec.brush,
      this.spec.flow,
      this.spec.opacity,
      this.spec.tool === 'brush' ? colorA : null,
    );
    return dabs.length;
  }
}

/** 区画の 1 辺（タイルと同じ）。 */
export const CHUNK = 256;

/** 仮の画素の区画（キャンバスの座標の 256 の格子）。 */
export interface OverlayChunk {
  readonly cx: number;
  readonly cy: number;
  /** 色（RGBA のストレート。置いた画素だけ）。 */
  readonly color: Uint8ClampedArray;
  /** オーバーレイ（置いた画素のアルファ `0..=255`）。 */
  readonly mask: Uint8ClampedArray;
  /** 内容が変わるたびに増える（描く側が貼り直す）。 */
  version: number;
}

/** 仮のストロークの描き方（`eraseGuide` はレイヤー文書での消しゴム仮軌跡：背景をくり抜かずに表示）。 */
export type OverlayMode = 'over' | 'replace' | 'erase' | 'eraseGuide';

/** ブラシの条件から描き方を決める。 */
export function overlayMode(
  spec: Pick<StrokeSpec, 'tool' | 'blend' | 'indexed' | 'layered'>,
): OverlayMode {
  if (spec.tool === 'eraser') return spec.layered ? 'eraseGuide' : 'erase';
  if (spec.layered) return 'over';
  return spec.blend === 'replace' || spec.indexed ? 'replace' : 'over';
}

/** 柔らかいブラシ／柔らかい消しゴムの描き方を決める。 */
export function softOverlayMode(spec: Pick<SoftStrokeSpec, 'tool' | 'layered'>): OverlayMode {
  if (spec.tool === 'eraser') return spec.layered ? 'eraseGuide' : 'erase';
  return 'over';
}

/** 仮の画素（ハードブラシ・柔らかいブラシ・柔らかい消しゴム共用）。 */
export class StrokeOverlay {
  readonly kind = 'stroke' as const;
  readonly chunks = new Map<string, OverlayChunk>();
  readonly mode: OverlayMode;
  /** 柔らかいブラシの合成モード（通常は `'normal'`）。 */
  readonly softBlend: SoftBlendMode;
  private readonly rgba: readonly [number, number, number, number];
  /** 柔らかい筆用の疎な `256×256` `u16` 累積マスク（`0..=65535`）。 */
  private accChunks: Map<string, Uint16Array> | null = null;

  constructor(
    readonly frame: number,
    readonly bounds: Rect,
    mode: OverlayMode,
    rgba: readonly [number, number, number, number],
    softBlend: SoftBlendMode = 'normal',
  ) {
    this.mode = mode;
    this.rgba = rgba;
    this.softBlend = softBlend;
  }

  /** 画素を 1 つ置く（ハード筆用。範囲の外・置いたものは何もしない）。置いたら true。 */
  plot(x: number, y: number): boolean {
    const b = this.bounds;
    if (x < b.x || y < b.y || x >= b.x + b.w || y >= b.y + b.h) return false;
    const cx = Math.floor(x / CHUNK);
    const cy = Math.floor(y / CHUNK);
    const key = `${cx},${cy}`;
    const chunk = this.ensureChunk(key, cx, cy);
    const i = ((y - cy * CHUNK) * CHUNK + (x - cx * CHUNK)) * 4;
    if (chunk.mask[i + 3] === 255) return false;
    chunk.mask[i + 3] = 255;
    chunk.color[i] = this.rgba[0];
    chunk.color[i + 1] = this.rgba[1];
    chunk.color[i + 2] = this.rgba[2];
    chunk.color[i + 3] = this.rgba[3];
    chunk.version++;
    return true;
  }

  /**
   * 柔らかいブラシ・柔らかい消しゴムのダブ群を疎 `256×256` `Uint16Array` 累積マスクへ反映し、
   * エンジン `apply_soft_stroke` と 1 ビット同一の `aEff` を `color` / `mask` へ書き込む。
   * `colorAlpha === null` のときは消しゴム扱い（色アルファ乗算なし）。
   */
  stampSoftDabs(
    dabs: readonly Point[],
    brush: SoftBrush,
    flow: number,
    opacity: number,
    colorAlpha: number | null,
  ): void {
    if (dabs.length === 0) return;
    if (colorAlpha !== null && colorAlpha === 0) return;
    const b = this.bounds;
    if (b.w <= 0 || b.h <= 0) return;

    const { rIn, rOut, span } = softBrushRadii(brush);
    const f16 = Math.floor((flow * 65_535 + 50) / 100);
    const o16 = Math.floor((opacity * 65_535 + 50) / 100);
    const colorA16 = colorAlpha !== null && colorAlpha < 255 ? colorAlpha * 257 : 65_535;
    if (!this.accChunks) this.accChunks = new Map();
    const touched = new Set<OverlayChunk>();

    const bx1 = b.x + b.w - 1;
    const by1 = b.y + b.h - 1;
    const r = this.rgba[0];
    const g = this.rgba[1];
    const bl = this.rgba[2];

    for (const [dabX, dabY] of dabs) {
      const pxMin = Math.floor((dabX - rOut - 128) / 256) + 1;
      const pxMax = Math.floor((dabX + rOut - 129) / 256);
      const pyMin = Math.floor((dabY - rOut - 128) / 256) + 1;
      const pyMax = Math.floor((dabY + rOut - 129) / 256);
      if (pxMax < b.x || pyMax < b.y || pxMin > bx1 || pyMin > by1) continue;

      const x0 = Math.max(b.x, pxMin);
      const x1 = Math.min(bx1, pxMax);
      const y0 = Math.max(b.y, pyMin);
      const y1 = Math.min(by1, pyMax);

      const cx0 = Math.floor(x0 / CHUNK);
      const cx1 = Math.floor(x1 / CHUNK);
      const cy0 = Math.floor(y0 / CHUNK);
      const cy1 = Math.floor(y1 / CHUNK);

      for (let cy = cy0; cy <= cy1; cy++) {
        const baseY = cy * CHUNK;
        const ly0 = Math.max(y0, baseY);
        const ly1 = Math.min(y1, baseY + CHUNK - 1);
        for (let cx = cx0; cx <= cx1; cx++) {
          const baseX = cx * CHUNK;
          const lx0 = Math.max(x0, baseX);
          const lx1 = Math.min(x1, baseX + CHUNK - 1);
          const key = `${cx},${cy}`;
          let chunk = this.chunks.get(key);
          let acc = this.accChunks.get(key);
          let dirty = false;

          for (let py = ly0; py <= ly1; py++) {
            const dy = Math.abs(py * 256 + 128 - dabY);
            const rowOff = (py - baseY) * CHUNK;
            for (let px = lx0; px <= lx1; px++) {
              const dx = Math.abs(px * 256 + 128 - dabX);
              const cov = dabCoverage(brush.shape, dx, dy, rIn, rOut, span);
              if (cov === 0) continue;
              const aDab = Math.floor((cov * f16 + 32_767) / 65_535);
              if (aDab === 0) continue;
              if (!chunk) chunk = this.ensureChunk(key, cx, cy);
              if (!acc) {
                acc = new Uint16Array(CHUNK * CHUNK);
                this.accChunks.set(key, acc);
              }
              const localIdx = rowOff + (px - baseX);
              const prev = acc[localIdx] ?? 0;
              const next = prev + Math.floor(((65_535 - prev) * aDab + 32_767) / 65_535);
              if (next === prev) continue;
              acc[localIdx] = next;

              let a16 = Math.floor((next * o16 + 32_767) / 65_535);
              if (colorA16 < 65_535) {
                a16 = Math.floor((a16 * colorA16 + 32_767) / 65_535);
              }
              const aEff = Math.floor((a16 + 128) / 257);
              const off = localIdx * 4;
              if (this.mode === 'erase') {
                chunk.mask[off + 3] = aEff;
              } else if (this.mode === 'eraseGuide') {
                chunk.color[off] = 255;
                chunk.color[off + 1] = 255;
                chunk.color[off + 2] = 255;
                chunk.color[off + 3] = Math.round((aEff * 112) / 255);
              } else {
                chunk.color[off] = r;
                chunk.color[off + 1] = g;
                chunk.color[off + 2] = bl;
                chunk.color[off + 3] = aEff;
              }
              dirty = true;
            }
          }
          if (dirty && chunk) touched.add(chunk);
        }
      }
    }

    for (const chunk of touched) chunk.version++;
  }

  /** 置いた画素の数（テスト用）。 */
  get pixelCount(): number {
    let n = 0;
    for (const c of this.chunks.values()) {
      for (let i = 3; i < c.mask.length; i += 4) {
        if ((c.mask[i] ?? 0) > 0 || (c.color[i] ?? 0) > 0) n++;
      }
    }
    return n;
  }

  private ensureChunk(key: string, cx: number, cy: number): OverlayChunk {
    let chunk = this.chunks.get(key);
    if (!chunk) {
      chunk = {
        cx,
        cy,
        color: new Uint8ClampedArray(CHUNK * CHUNK * 4),
        mask: new Uint8ClampedArray(CHUNK * CHUNK * 4),
        version: 0,
      };
      this.chunks.set(key, chunk);
    }
    return chunk;
  }
}

/** グラデーションのドラッグ中・確定待ちライブ仮描画オーバーレイ（M23 段 5）。 */
export class GradientOverlay {
  readonly kind = 'gradient' as const;
  readonly frame: number;
  readonly bounds: Rect;
  spec: GradientSpec;
  version = 0;

  constructor(spec: GradientSpec) {
    this.frame = spec.frame;
    this.bounds = spec.bounds;
    this.spec = spec;
  }

  updateEnd(end: Point): boolean {
    if (this.spec.end[0] === end[0] && this.spec.end[1] === end[1]) return false;
    this.spec = { ...this.spec, end: [end[0], end[1]] };
    this.version++;
    return true;
  }
}

export type CanvasOverlay = StrokeOverlay | GradientOverlay;

/** 送った・送る仮のストロークまたはグラデーション。 */
export interface PendingStroke {
  readonly overlay: CanvasOverlay;
  /** 送った要求の通し番号（まだ送っていなければ null）。 */
  seq: number | null;
  /** 要求の中の編集操作の位置。 */
  index: number | null;
  /** 解き終えるのを待つタイルのキーと、待つ rev（表示が届く前は null）。 */
  waiting: Map<string, number> | null;
}

/** 仮のストローク・グラデーションの寿命管理。どれも描き直しが要れば true を返す。 */
export class OverlayTracker {
  active: CanvasOverlay | null = null;
  readonly pending: PendingStroke[] = [];

  begin(overlay: CanvasOverlay): void {
    this.active = overlay;
  }

  /** 描いているブラシ・グラデーションをやめる（送らない）。 */
  cancel(): boolean {
    const had = this.active !== null;
    this.active = null;
    return had;
  }

  /** 描き終えたブラシ・グラデーションを、送るのを待つものにする。 */
  commit(): PendingStroke | null {
    if (!this.active) return null;
    const p: PendingStroke = { overlay: this.active, seq: null, index: null, waiting: null };
    this.active = null;
    this.pending.push(p);
    return p;
  }

  /** 送信前に棄却された（`ctx.push(...) === false` だった）未送信の仮描画を即座に外す。 */
  dropPending(target: PendingStroke): boolean {
    return this.drop((p) => p === target);
  }

  /** 送った（要求の通し番号と編集操作の位置）。 */
  sent(p: PendingStroke, seq: number, index: number): void {
    p.seq = seq;
    p.index = index;
  }

  /** 要求 `seq` の `index` 番目の編集操作で拒否された（それより後の編集操作は適用されていない）。 */
  rejected(seq: number, index: number): boolean {
    return this.drop((p) => p.seq === seq && (p.index ?? 0) >= index);
  }

  /** 要求 `seq` が失敗した・表示が描けなかった（その要求までに送ったブラシを外す）。 */
  failed(seq: number): boolean {
    return this.drop((p) => p.seq !== null && p.seq <= seq);
  }

  /** 要求 `seq` の表示が届いた。 */
  shown(seq: number, wait: ReadonlyMap<string, number>): boolean {
    for (const p of this.pending) {
      if (p.seq !== null && p.seq <= seq) p.waiting = new Map(wait);
    }
    return this.drop((p) => p.waiting !== null && p.waiting.size === 0);
  }

  /** タイル `key` の rev `rev` の画像を解き終えた（か、その rev で読めなかった）。 */
  tileReady(key: string, rev: number): boolean {
    for (const p of this.pending) {
      if (p.waiting?.get(key) === rev) p.waiting.delete(key);
    }
    return this.drop((p) => p.waiting !== null && p.waiting.size === 0);
  }

  /** 描く順の仮オーバーレイ（送ったもの・描いているもの）。 */
  overlays(): CanvasOverlay[] {
    const out = this.pending.map((p) => p.overlay);
    if (this.active) out.push(this.active);
    return out;
  }

  clear(): void {
    this.active = null;
    this.pending.length = 0;
  }

  private drop(pred: (p: PendingStroke) => boolean): boolean {
    let changed = false;
    for (let i = this.pending.length - 1; i >= 0; i--) {
      const p = this.pending[i];
      if (p && pred(p)) {
        this.pending.splice(i, 1);
        changed = true;
      }
    }
    return changed;
  }
}

/** グラデーションの終点を `⇧` 押下時に 45° 刻みへスナップする（`1/256 px` 固定小数点座標）。 */
export function snapGradientEnd(start: Point, end: Point, shift: boolean): Point {
  if (!shift) return [Math.round(end[0]), Math.round(end[1])];
  const dx = end[0] - start[0];
  const dy = end[1] - start[1];
  if (dx === 0 && dy === 0) return [start[0], start[1]];
  const len = Math.hypot(dx, dy);
  const sector = Math.round(Math.atan2(dy, dx) / (Math.PI / 4));
  const angle = sector * (Math.PI / 4);
  return [
    start[0] + Math.round(Math.cos(angle) * len),
    start[1] + Math.round(Math.sin(angle) * len),
  ];
}

/** 描画の動作の色の JSON（`{"rgba":[..]}` か `{"index":n}`）。 */
function colorJson(color: PaintColor, indexed: boolean): { rgba: number[] } | { index: number } {
  return indexed && color.index !== null ? { index: color.index } : { rgba: [...color.rgba] };
}

/** ストローク 1 本の動作（`paint.actions` の要素。docs/editing.md §10）。 */
export function strokeAction(spec: StrokeSpec, points: readonly Point[]) {
  const pen = spec.tool === 'pen';
  return {
    type: 'stroke' as const,
    tool: spec.tool,
    color: pen && spec.color ? colorJson(spec.color, spec.indexed) : null,
    blend: pen && !spec.indexed ? spec.blend : ('replace' as const),
    brush: { shape: spec.brush.shape, size: spec.brush.size },
    pixelPerfect: spec.pixelPerfect,
    frame: spec.frame,
    points: packPoints(points),
  };
}

/** 柔らかいブラシ／柔らかい消しゴム 1 本の動作（`paint.actions` v2。docs/editing.md §23.2）。 */
export function softStrokeAction(spec: SoftStrokeSpec, points: readonly Point[]) {
  const isBrush = spec.tool === 'brush';
  return {
    type: 'softStroke' as const,
    tool: spec.tool,
    color: isBrush && spec.color ? { rgba: [...spec.color.rgba] } : null,
    blend: isBrush ? spec.blend : ('normal' as SoftBlendMode),
    brush: {
      shape: spec.brush.shape,
      size: spec.brush.size,
      hardness: spec.brush.hardness,
      spacing: spec.brush.spacing,
    },
    flow: spec.flow,
    opacity: spec.opacity,
    frame: spec.frame,
    points: packFixedPoints(points),
  };
}

/** グラデーション 1 回の動作（`paint.actions` v2。docs/editing.md §23.3）。 */
export function gradientAction(spec: GradientSpec) {
  return {
    type: 'gradient' as const,
    kind: spec.kind,
    start: { x: Math.round(spec.start[0]), y: Math.round(spec.start[1]) },
    end: { x: Math.round(spec.end[0]), y: Math.round(spec.end[1]) },
    stops: spec.stops.map((st) => ({
      pos: st.pos,
      color: [st.color[0], st.color[1], st.color[2], st.color[3]],
    })),
    opacity: spec.opacity,
    blend: spec.blend,
    dither: spec.dither,
    frame: spec.frame,
  };
}

/** 塗りつぶしの条件。 */
export interface FillSpec {
  color: PaintColor;
  tolerance: number;
  connectivity: 'four' | 'eight';
  contiguous: boolean;
  frame: number;
  indexed: boolean;
}

/** 塗りつぶし 1 つの動作（パレットの画像は許容差 0）。 */
export function fillAction(spec: FillSpec, at: Point) {
  return {
    type: 'fill' as const,
    at: { x: at[0], y: at[1] },
    color: colorJson(spec.color, spec.indexed),
    tolerance: spec.indexed ? 0 : spec.tolerance,
    connectivity: spec.connectivity,
    contiguous: spec.contiguous,
    frame: spec.frame,
  };
}
