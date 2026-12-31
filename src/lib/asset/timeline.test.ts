import { describe, expect, it } from 'vitest';

import gridText from '../../../crates/kura-engine/tests/vectors/sprite/grid-cells.json?raw';

import {
  type AnimTag,
  type Direction,
  MAX_ANIM_DELTA_MS,
  MAX_FRAMES,
  cellsOnAxis,
  clampAnimDelta,
  effectiveDuration,
  frameAt,
  gridCells,
  rebaseElapsed,
  sequence,
  startOfStep,
  stepDurationMs,
  stripCell,
  summarizeTag,
  track,
} from './timeline';

interface AxisCase {
  len: number;
  offset: number;
  cell: number;
  gap: number;
  count: number;
}

interface GridCase {
  name: string;
  width: number;
  height: number;
  grid: {
    cellW: number;
    cellH: number;
    offsetX: number;
    offsetY: number;
    gapX: number;
    gapY: number;
  };
  cells: [number, number, number, number][];
}

const vectors = JSON.parse(gridText) as { axis: AxisCase[]; grids: GridCase[] };

const tag = (direction: Direction, from = 1, to = 4): AnimTag => ({
  name: 't',
  from,
  to,
  direction,
  repeat: 0,
});

describe('アニメのコマの並び', () => {
  it('向きごとの 1 周（ピンポンは端のコマを重ねない）', () => {
    expect(sequence(6)).toEqual([0, 1, 2, 3, 4, 5]);
    expect(sequence(6, tag('forward'))).toEqual([1, 2, 3, 4]);
    expect(sequence(6, tag('reverse'))).toEqual([4, 3, 2, 1]);
    expect(sequence(6, tag('pingPong'))).toEqual([1, 2, 3, 4, 3, 2]);
    expect(sequence(6, tag('pingPongReverse'))).toEqual([4, 3, 2, 1, 2, 3]);
  });

  it('1 コマ・2 コマのピンポン（Rust expand_tag_frames と共有ベクタ）', () => {
    expect(sequence(6, tag('pingPong', 2, 2))).toEqual([2]);
    expect(sequence(6, tag('pingPong', 2, 3))).toEqual([2, 3]);
    expect(sequence(6, tag('pingPongReverse', 2, 2))).toEqual([2]);
    expect(sequence(6, tag('pingPongReverse', 2, 3))).toEqual([3, 2]);
  });

  it('タグの範囲は [0, frameCount - 1] へクランプ（summarizeTag・pngSequencePreview・Rust と一致）', () => {
    expect(sequence(3, tag('forward', 1, 9))).toEqual([1, 2]);
    expect(sequence(3, tag('forward', 9, 1))).toEqual([1, 2]);
    expect(sequence(6, tag('forward', 4, 1))).toEqual([1, 2, 3, 4]);
    expect(sequence(3, tag('forward', 7, 9))).toEqual([2]);
    expect(summarizeTag([100, 100, 100], tag('forward', 7, 9))).toEqual({
      fromFrame: 3,
      toFrame: 3,
      stepCount: 1,
      direction: 'forward',
      durationMs: 100,
    });
    expect(sequence(0)).toEqual([]);
    expect(sequence(0, tag('pingPong'))).toEqual([]);
  });
});

describe('コマの長さと時間軸', () => {
  it('0ms（と読めない値）は 100ms、ほかはファイルのまま', () => {
    expect(effectiveDuration(0)).toBe(100);
    expect(effectiveDuration(-5)).toBe(100);
    expect(effectiveDuration(Number.NaN)).toBe(100);
    expect(effectiveDuration(1)).toBe(1);
    expect(effectiveDuration(16)).toBe(16);
    expect(effectiveDuration(65_535)).toBe(65_535);
  });

  it('経過時間からコマを決める（刻みに依らない・周期で回る）', () => {
    const tr = track([100, 50, 0, 200]);
    expect(tr.period).toBe(100 + 50 + 100 + 200);
    expect(frameAt(tr, 0)).toEqual({ frame: 0, step: 0 });
    expect(frameAt(tr, 99.9).frame).toBe(0);
    expect(frameAt(tr, 100).frame).toBe(1);
    expect(frameAt(tr, 150).frame).toBe(2);
    expect(frameAt(tr, 449).frame).toBe(3);
    expect(frameAt(tr, 450).frame).toBe(0);
    expect(frameAt(tr, 450 * 1000 + 160).frame).toBe(2);
    expect(frameAt(tr, -1).frame).toBe(3);
    expect(frameAt(track([]), 10)).toEqual({ frame: 0, step: 0 });
  });

  it('タグの向きで時刻の表を作る（ピンポンの戻りもコマの長さで）', () => {
    const tr = track([10, 20, 30, 40, 50], tag('pingPong', 1, 3));
    expect(tr.steps).toEqual([1, 2, 3, 2]);
    // コマ 1・2・3・2 の長さは 20・30・40・30
    expect(tr.starts).toEqual([0, 20, 50, 90]);
    expect(tr.period).toBe(120);
    expect(frameAt(tr, 95)).toEqual({ frame: 2, step: 3 });
  });

  it('1ms のコマが続いても全体の時間は正しい（16ms の刻みでスキップするだけ）', () => {
    const tr = track(new Array<number>(100).fill(1));
    expect(tr.period).toBe(100);
    expect(frameAt(tr, 16).frame).toBe(16);
    expect(frameAt(tr, 116).frame).toBe(16);
  });

  it('コマ送り：手順の始まりの時刻（前へも回る）', () => {
    const tr = track([100, 50, 0, 200]);
    expect(startOfStep(tr, 0)).toBe(0);
    expect(startOfStep(tr, 2)).toBe(150);
    expect(startOfStep(tr, 4)).toBe(0);
    expect(startOfStep(tr, -1)).toBe(250);
    expect(startOfStep(track([]), 3)).toBe(0);
    expect(frameAt(tr, startOfStep(tr, 3)).step).toBe(3);
  });

  it('速度倍率・固定 FPS のトラック計算と滑らかな時間リベース（M29-2）', () => {
    // 1× → 2× でステップ内経過率（50%）を保ったままリベースされる
    const t1 = track([100, 200, 100, 100]);
    const t2 = track([100, 200, 100, 100], undefined, { speed: 2 });
    expect(t2.period).toBe(250);
    // step 1（[100, 300)）のちょうど半分（elapsed = 200ms）
    const rebasedFast = rebaseElapsed(t1, 200, t2);
    // 2× では step 1 が [50, 150) なので半分は 100ms
    expect(rebasedFast).toBeCloseTo(100, 6);
    expect(frameAt(t2, rebasedFast)).toEqual({ frame: 1, step: 1 });

    // 元データ → 固定 12 FPS へ切り替えてもステップ内経過率を維持
    const tFps = track([100, 200, 100, 100], undefined, { fixedFps: 12 });
    expect(stepDurationMs(200, { fixedFps: 12 })).toBeCloseTo(1000 / 12, 6);
    const rebasedFps = rebaseElapsed(t1, 200, tFps);
    expect(rebasedFps).toBeCloseTo((1000 / 12) * 1.5, 6);
    expect(frameAt(tFps, rebasedFps)).toEqual({ frame: 1, step: 1 });

    // 巨大な rAF デルタはクランプされ、負や NaN は 0 になる
    expect(clampAnimDelta(60_000)).toBe(MAX_ANIM_DELTA_MS);
    expect(clampAnimDelta(120)).toBe(120);
    expect(clampAnimDelta(-10)).toBe(0);
    expect(clampAnimDelta(Number.NaN)).toBe(0);
  });

  it('12 FPS 3 コマ境界（83.33333333333333ms）で丸め誤差による前コマ逆戻りが起きない（M29-2 回帰）', () => {
    const tr12 = track([100, 100, 100], undefined, { fixedFps: 12 });
    const step1Start = startOfStep(tr12, 1);
    const step2Start = startOfStep(tr12, 2);
    expect(frameAt(tr12, step1Start)).toEqual({ frame: 1, step: 1 });
    expect(frameAt(tr12, step2Start)).toEqual({ frame: 2, step: 2 });
    // 同じトラック／速度変更へリベースしても step 1 のまま逆戻りしない
    const tr24 = track([100, 100, 100], undefined, { fixedFps: 24 });
    const rebased = rebaseElapsed(tr12, step1Start, tr24);
    expect(frameAt(tr24, rebased)).toEqual({ frame: 1, step: 1 });
  });

  it('タグの要約（1 始まり範囲・方向・1 周合計時間）を正しく計算する', () => {
    const s = summarizeTag([100, 50, 0, 200, 100], tag('pingPong', 1, 3));
    // frames 1..=3（1 始まり 2–4）、steps=[1,2,3,2]、durations=[50,100,200,100] -> 450ms
    expect(s).toEqual({
      fromFrame: 2,
      toFrame: 4,
      stepCount: 4,
      direction: 'pingPong',
      durationMs: 450,
    });
  });
});

describe('格子のセル（エンジンと共有のベクタ。sprite.split_grid と同じ数え方・並び）', () => {
  it('ベクタがある', () => {
    expect(vectors.axis.length).toBeGreaterThan(10);
    expect(vectors.grids.length).toBeGreaterThan(5);
  });

  it('1 つの軸に収まるセルの数', () => {
    for (const c of vectors.axis) {
      expect(cellsOnAxis(c.len, c.offset, c.cell, c.gap), JSON.stringify(c)).toBe(c.count);
    }
  });

  for (const c of vectors.grids) {
    it(`セルの矩形：${c.name}`, () => {
      expect(gridCells(c.width, c.height, c.grid).map((r) => [r.x, r.y, r.w, r.h])).toEqual(
        c.cells,
      );
    });
  }

  it('数を絞る・既定の上限はエンジンのコマの数の上限（4,096）', () => {
    const g = { cellW: 16, cellH: 8, offsetX: 2, offsetY: 1, gapX: 2, gapY: 2 };
    expect(gridCells(36, 20, g, 3)).toHaveLength(3);
    expect(gridCells(36, 20, g, 0)).toEqual([]);
    expect(MAX_FRAMES).toBe(4096);
    const one = { cellW: 1, cellH: 1, offsetX: 0, offsetY: 0, gapX: 0, gapY: 0 };
    expect(gridCells(2 ** 32 - 1, 2 ** 32 - 1, one)).toHaveLength(MAX_FRAMES);
  });

  it('ストリップの中のコマの位置（行ごとに左から cols 個ずつ）', () => {
    expect(stripCell(0, 4, 32, 24)).toEqual({ x: 0, y: 0 });
    expect(stripCell(5, 4, 32, 24)).toEqual({ x: 32, y: 24 });
    expect(stripCell(3, 1, 32, 24)).toEqual({ x: 0, y: 72 });
    expect(stripCell(3, 0, 32, 24)).toEqual({ x: 0, y: 0 });
  });
});
