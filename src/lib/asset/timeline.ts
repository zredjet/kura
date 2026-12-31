/**
 * アニメのプレビュー（aseprite・GIF・APNG・アニメの WebP・格子のスプライトシート）の時間軸と格子（docs/design.md §3.1）。
 * DOM に触れない純粋な関数。経過時間からコマを決めるので、タイマーの刻みに依らず全体の時間が正しい。
 */

/** aseprite のタグの向き（kura-engine の `TagDirection` と同じ綴り）。 */
export type Direction = 'forward' | 'reverse' | 'pingPong' | 'pingPongReverse';

/** アニメのタグ（kura-engine の `AnimTag` と同じ形）。`from`・`to` は両端を含む。 */
export interface AnimTag {
  name: string;
  from: number;
  to: number;
  direction: Direction;
  /** 0 は無限。プレビューでは使わない（ずっと回す）。 */
  repeat: number;
}

/** 表示時間が 0 のコマの長さ（GIF の慣習）。 */
export const ZERO_DURATION_MS = 100;

/** コマの数の上限（kura-engine の `Limits::max_frames`）。 */
export const MAX_FRAMES = 4096;

/** 再生速度プリセット。 */
export const SPEED_OPTIONS = [0.25, 0.5, 0.75, 1, 1.5, 2] as const;

/** 固定 FPS プリセット。 */
export const FPS_PRESETS = [6, 12, 24, 30, 60] as const;

/** カスタム FPS の許容範囲。 */
export const MIN_CUSTOM_FPS = 1;
export const MAX_CUSTOM_FPS = 120;

/** バックグラウンド復帰時などの巨大な rAF 経過時間クランプ上限（ms）。 */
export const MAX_ANIM_DELTA_MS = 500;

/** トラック生成のタイミング上書き。 */
export interface TrackOptions {
  /** 再生速度倍率（正の有限数。省けば 1）。 */
  speed?: number;
  /** 固定 FPS 上書き（null / 省略は元データのコマ時間を使用）。 */
  fixedFps?: number | null;
}

/** タグの要約情報（1 始まりの範囲・ステップ数・向き・1 周合計時間）。 */
export interface TagSummary {
  fromFrame: number;
  toFrame: number;
  stepCount: number;
  direction: Direction;
  durationMs: number;
}

/**
 * 1 周分のコマの番号の列。ピンポンは端を重ねない（1..4 なら 1 2 3 4 3 2 → 1 …）。
 * タグの範囲は `[0, frameCount - 1]` へクランプし、逆向きの範囲は入れ替える（`summarizeTag`・
 * `pngSequencePreview.ts`・Rust `expand_tag_frames` と完全一致）。
 */
export function sequence(frameCount: number, tag?: AnimTag): number[] {
  if (!(frameCount > 0)) return [];
  const last = frameCount - 1;
  const lo = tag ? Math.max(0, Math.min(tag.from, tag.to, last)) : 0;
  const hi = tag ? Math.max(0, Math.min(last, Math.max(tag.from, tag.to))) : last;
  const up: number[] = [];
  for (let i = lo; i <= hi; i++) up.push(i);
  const down = [...up].reverse();
  switch (tag?.direction ?? 'forward') {
    case 'forward':
      return up;
    case 'reverse':
      return down;
    case 'pingPong':
      return [...up, ...down.slice(1, -1)];
    case 'pingPongReverse':
      return [...down, ...up.slice(1, -1)];
  }
}

/** コマの表示時間（ms）。0 と読めない値は 100ms、ほかはファイルのまま。 */
export function effectiveDuration(ms: number): number {
  return Number.isFinite(ms) && ms > 0 ? ms : ZERO_DURATION_MS;
}

/** 固定 FPS と再生速度を反映した 1 ステップの実効時間（ms）。 */
export function stepDurationMs(rawDurationMs: number, options?: TrackOptions): number {
  const fixedFps = options?.fixedFps;
  const base =
    fixedFps !== null && fixedFps !== undefined && Number.isFinite(fixedFps) && fixedFps > 0
      ? 1000 / fixedFps
      : effectiveDuration(rawDurationMs);
  const speed =
    options?.speed !== undefined && Number.isFinite(options.speed) && options.speed > 0
      ? options.speed
      : 1;
  return base / speed;
}

/** rAF の 1 ティック経過時間を安全にクランプする（タブ非表示復帰時の巨大ジャンプ防止）。 */
export function clampAnimDelta(rawDeltaMs: number, maxDeltaMs = MAX_ANIM_DELTA_MS): number {
  if (!Number.isFinite(rawDeltaMs) || rawDeltaMs <= 0) return 0;
  return Math.min(rawDeltaMs, maxDeltaMs);
}

export interface Track {
  /** 再生するコマの番号の列（1 周分）。 */
  steps: number[];
  /** steps[i] の始まりの時刻（ms）。starts[0] = 0。 */
  starts: number[];
  /** 1 周の長さ（ms）。 */
  period: number;
}

/** コマごとの表示時間とタグ（および任意の速度・固定 FPS）から、1 周分の時刻の表を作る。 */
export function track(durations: readonly number[], tag?: AnimTag, options?: TrackOptions): Track {
  const steps = sequence(durations.length, tag);
  const starts: number[] = [];
  let t = 0;
  for (const f of steps) {
    starts.push(t);
    t += stepDurationMs(durations[f] ?? 0, options);
  }
  return { steps, starts, period: t };
}

/** トラック内の `step` 番目のステップの長さ（ms）。 */
export function stepDurationAt(tr: Track, step: number): number {
  if (step < 0 || step >= tr.starts.length) return 0;
  const start = tr.starts[step] ?? 0;
  const end = tr.starts[step + 1] ?? tr.period;
  return Math.max(0, end - start);
}

/**
 * 経過時間を `[0, period)` へ正規化する。
 * 既に非負の剰余へ不要な `+ period` を行わないことで、`1000 / 12` 等の小数 FPS で
 * 浮動小数丸め誤差により直前ステップへ逆戻りする境界バグを防ぐ。
 */
export function wrapTime(elapsedMs: number, period: number): number {
  if (!(period > 0) || !Number.isFinite(elapsedMs)) return 0;
  if (elapsedMs >= 0 && elapsedMs < period) return elapsedMs;
  const rem = elapsedMs % period;
  if (rem >= 0) return rem === 0 ? 0 : rem;
  const wrapped = rem + period;
  return wrapped >= period ? 0 : wrapped;
}

/**
 * 速度倍率や固定 FPS を切り替えたときに、現在のステップ内経過率（fraction）を保ったまま
 * 新しいトラック上の経過時間へリベースする（再生位置が前後にジャンプしない）。
 */
export function rebaseElapsed(oldTrack: Track, oldElapsedMs: number, newTrack: Track): number {
  if (
    oldTrack.steps.length === 0 ||
    newTrack.steps.length === 0 ||
    !(oldTrack.period > 0) ||
    !(newTrack.period > 0) ||
    !Number.isFinite(oldElapsedMs)
  ) {
    return 0;
  }
  const wrapped = wrapTime(oldElapsedMs, oldTrack.period);
  const { step } = frameAt(oldTrack, wrapped);
  const oldStart = oldTrack.starts[step] ?? 0;
  const oldDur = stepDurationAt(oldTrack, step);
  const frac = oldDur > 0 ? Math.min(1, Math.max(0, (wrapped - oldStart) / oldDur)) : 0;
  const targetStep = Math.min(step, newTrack.steps.length - 1);
  const newStart = newTrack.starts[targetStep] ?? 0;
  const newDur = stepDurationAt(newTrack, targetStep);
  return newStart + frac * newDur;
}

/** タグの表示用サマリー（1 始まり範囲・方向・1 周合計時間）。 */
export function summarizeTag(durations: readonly number[], tag: AnimTag): TagSummary {
  const count = durations.length;
  const last = count - 1;
  const lo = count > 0 ? Math.max(0, Math.min(tag.from, tag.to, last)) : 0;
  const hi = count > 0 ? Math.max(0, Math.min(last, Math.max(tag.from, tag.to))) : 0;
  const tr = track(durations, tag);
  return {
    fromFrame: count > 0 ? lo + 1 : 0,
    toFrame: count > 0 ? hi + 1 : 0,
    stepCount: tr.steps.length,
    direction: tag.direction,
    durationMs: Math.round(tr.period),
  };
}

/** 経過時間 `elapsedMs` に出すコマの番号と、列の中の位置（周期で回る。負の時間は前の周）。 */
export function frameAt(tr: Track, elapsedMs: number): { frame: number; step: number } {
  if (tr.steps.length === 0 || !(tr.period > 0) || !Number.isFinite(elapsedMs)) {
    return { frame: tr.steps[0] ?? 0, step: 0 };
  }
  const t = wrapTime(elapsedMs, tr.period);
  // starts[step] <= t となる最大の step（二分探索）
  let lo = 0;
  let hi = tr.starts.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if ((tr.starts[mid] ?? 0) <= t) lo = mid;
    else hi = mid - 1;
  }
  return { frame: tr.steps[lo] ?? 0, step: lo };
}

/** 列の位置 `step` の始まりの時刻（コマ送り。列の長さで回り、負の位置は後ろから）。 */
export function startOfStep(tr: Track, step: number): number {
  const n = tr.starts.length;
  if (n === 0) return 0;
  const i = ((Math.trunc(step) % n) + n) % n;
  return tr.starts[i] ?? 0;
}

/** 格子（kura-engine の `Grid` と同じ欄）。 */
export interface Grid {
  cellW: number;
  cellH: number;
  offsetX: number;
  offsetY: number;
  gapX: number;
  gapY: number;
}

export interface Cell {
  x: number;
  y: number;
  w: number;
  h: number;
}

/**
 * 1 つの軸に収まるセルの数（kura-engine の `sprite::split_grid::cells_on_axis` と同じ式。端の欠けたセルは数えない）。
 * 共有のベクタ（crates/kura-engine/tests/vectors/sprite/grid-cells.json）で照合する。
 */
export function cellsOnAxis(len: number, offset: number, cell: number, gap: number): number {
  if (cell <= 0 || offset + cell > len) return 0;
  return Math.floor((len - offset - cell) / (cell + gap)) + 1;
}

/** セルの矩形（行ごとに左から。`sprite.split_grid` と同じ並び）。`limit` で先頭からの数を絞る。 */
export function gridCells(w: number, h: number, g: Grid, limit = MAX_FRAMES): Cell[] {
  const cols = cellsOnAxis(w, g.offsetX, g.cellW, g.gapX);
  const rows = cellsOnAxis(h, g.offsetY, g.cellH, g.gapY);
  const out: Cell[] = [];
  for (let r = 0; r < rows; r++) {
    for (let c = 0; c < cols; c++) {
      if (out.length >= limit) return out;
      out.push({
        x: g.offsetX + c * (g.cellW + g.gapX),
        y: g.offsetY + r * (g.cellH + g.gapY),
        w: g.cellW,
        h: g.cellH,
      });
    }
  }
  return out;
}

/**
 * ストリップ（`/anim/{hash}/1` の PNG）の中のコマ f の左上。ストリップはキャンバスの大きさのセルを行ごとに左から `cols` 個ずつ、
 * 隙間なく並べたもの。
 */
export function stripCell(
  f: number,
  cols: number,
  canvasW: number,
  canvasH: number,
): { x: number; y: number } {
  if (!(cols > 0)) return { x: 0, y: 0 };
  return { x: (f % cols) * canvasW, y: Math.floor(f / cols) * canvasH };
}
