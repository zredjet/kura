import { describe, expect, it } from 'vitest';

import dynamicsRs from '../../../../crates/kura-core/src/edit/editor/audio/dynamics.rs?raw';
import vectorText from '../../../../crates/kura-core/tests/vectors/edit/dyn_tile.json?raw';
import type { EditSeriesSlotDto, EditSourcePieceDto } from '../../../ipc/edit';
import {
  bandMotion,
  DYN_BINS,
  DYN_SILENT,
  DYN_TILE_BINS,
  DYN_TILE_HEADER,
  dynBinOrder,
  dynSampleAt,
  type DynTile,
  DynTileCache,
  dynTileRange,
  fillGrColumns,
  grLanes,
  grScale,
  outSpanToNode,
  outToNode,
  parseEditDynTile,
} from './dynTiles';

interface Vector {
  count: number;
  width: number;
  frames: number;
  bin: number;
  chunks: { chunk: number; column: number[] }[];
  tiles: { bin: number; tile: number; hex: string | null }[];
}

const vector = JSON.parse(vectorText) as Vector;

function fromHex(hex: string): ArrayBuffer {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return out.buffer;
}

/** タイルを書く（テスト用。Rust の `tile_header` と同じ並び）。 */
function writeTile(t: Omit<DynTile, 'count'> & { count?: number }): ArrayBuffer {
  const count = t.count ?? t.data.length / t.width;
  const buf = new ArrayBuffer(DYN_TILE_HEADER + t.data.length * 2);
  const v = new DataView(buf);
  [0x6b, 0x64, 0x79, 0x31].forEach((b, i) => v.setUint8(i, b));
  v.setUint16(4, t.width, true);
  v.setUint32(8, t.bin, true);
  v.setUint32(12, t.tile, true);
  v.setUint32(16, count, true);
  v.setBigUint64(24, BigInt(t.frames), true);
  t.data.forEach((x, i) => v.setInt16(DYN_TILE_HEADER + i * 2, x, true));
  return buf;
}

/** 系列 1 本・幅 4 の列（圧縮量 `gr`・入力・出力）を `n` 列。 */
function grTile(bin: number, tile: number, frames: number, gr: (i: number) => number): DynTile {
  const levelBins = Math.ceil(frames / bin);
  const count = Math.min(DYN_TILE_BINS, levelBins - tile * DYN_TILE_BINS);
  const data = new Int16Array(count * 4);
  for (let i = 0; i < count; i++) {
    const v = gr(tile * DYN_TILE_BINS + i);
    data.set([v, 0, -600, -900], i * 4);
  }
  return { width: 4, bin, tile, count, frames, data };
}

const identity = (frames: number): EditSourcePieceDto[] => [
  { outStart: 0, outEnd: frames, inStart: 0, inRate: 48_000, outRate: 48_000 },
];

const channel = (index: number): EditSeriesSlotDto => ({
  band: null,
  signal: { type: 'channel', index },
  active: true,
});

describe('圧縮量のタイルを読む（Rust と共有のベクタ）', () => {
  it('レベルとタイルの大きさ・無音は Rust と同じ', () => {
    expect(dynamicsRs).toContain(`pub const DYN_TILE_BINS: u32 = 1_024;`);
    expect(dynamicsRs).toContain(`pub const DYN_TILE_HEADER: usize = ${DYN_TILE_HEADER};`);
    expect(dynamicsRs).toContain('pub const SILENT: i16 = i16::MIN;');
    expect(DYN_SILENT).toBe(-32_768);
    expect(DYN_BINS).toEqual([256, 1_024, 4_096, 16_384, 65_536]);
  });

  it('ベクタのタイルを読むと、チャンクの列がそのまま並ぶ', () => {
    for (const t of vector.tiles) {
      if (t.hex === null) continue;
      const tile = parseEditDynTile(fromHex(t.hex));
      expect(tile).not.toBeNull();
      if (!tile) continue;
      expect(tile.width).toBe(vector.width);
      expect(tile.bin).toBe(t.bin);
      expect(tile.tile).toBe(t.tile);
      expect(tile.frames).toBe(vector.frames);
      expect(tile.count).toBe(vector.chunks.length);
      expect([...tile.data]).toEqual(vector.chunks.flatMap((c) => c.column));
    }
  });

  it('列を dB で読む（無音は −∞）', () => {
    const hex = vector.tiles.find((t) => t.hex !== null)?.hex ?? '';
    const cache = new DynTileCache();
    const tile = parseEditDynTile(fromHex(hex));
    if (!tile) throw new Error('読めない');
    cache.put('k', tile);
    const first = dynSampleAt(cache, 'k', vector.frames, 10);
    expect(first).toEqual({
      series: [-4.88, -0.12, 0, 0],
      input: -6.02,
      output: -12.04,
      bin: 65_536,
    });
    const second = dynSampleAt(cache, 'k', vector.frames, 65_536);
    expect(second?.input).toBe(Number.NEGATIVE_INFINITY);
    expect(second?.output).toBe(Number.NEGATIVE_INFINITY);
    expect(dynSampleAt(cache, 'k', vector.frames, vector.frames)).toBeNull();
    expect(dynSampleAt(cache, 'other', vector.frames, 10)).toBeNull();
  });

  it('壊れたタイルは読まない', () => {
    const good = (): Omit<DynTile, 'count'> => ({
      width: 4,
      bin: 65_536,
      tile: 0,
      frames: 2 * 65_536,
      data: new Int16Array([-100, 0, -600, -900, -50, 0, -700, -800]),
    });
    expect(parseEditDynTile(writeTile(good()))).not.toBeNull();
    const cases: ArrayBuffer[] = [
      new ArrayBuffer(8),
      writeTile({ ...good(), width: 3 }),
      writeTile({ ...good(), width: 0, data: new Int16Array(0) }),
      writeTile({ ...good(), bin: 300 }),
      writeTile({ ...good(), tile: 1 }),
      writeTile({ ...good(), frames: 3 * 65_536 }),
      writeTile({ ...good(), data: new Int16Array([1, 0, -600, -900, -50, 0, -700, -800]) }),
      writeTile({ ...good(), count: 3 }),
    ];
    const bad = new Uint8Array(writeTile(good()));
    bad[0] = 0;
    cases.push(bad.buffer);
    const reserved = writeTile(good());
    new DataView(reserved).setUint32(20, 1, true);
    cases.push(reserved);
    const tail = new Uint8Array(writeTile(good()).byteLength + 2);
    tail.set(new Uint8Array(writeTile(good())));
    cases.push(tail.buffer);
    for (const buf of cases) expect(parseEditDynTile(buf)).toBeNull();
  });
});

describe('手元のタイルの表', () => {
  it('上限を超えたら長く使っていないものから捨てる', () => {
    const tile = (t: number) => grTile(65_536, t, 65_536 * 1024 * 3, () => 0);
    const one = tile(0).data.byteLength + 64;
    const cache = new DynTileCache(one * 2);
    cache.put('k', tile(0));
    cache.put('k', tile(1));
    cache.get('k', 65_536, 0);
    cache.put('k', tile(2));
    expect(cache.peek('k', 65_536, 0)).toBeDefined();
    expect(cache.peek('k', 65_536, 1)).toBeUndefined();
    expect(cache.peek('k', 65_536, 2)).toBeDefined();
    expect(cache.size).toBe(2);
    expect(cache.bytes).toBe(one * 2);
    cache.clear();
    expect(cache.size).toBe(0);
  });

  it('列を読む・重ねを埋めると使ったマークが付く（読んでいるタイルを追い出さない）', () => {
    const frames = 65_536 * 1024 * 3;
    const tile = (t: number) => grTile(65_536, t, frames, () => -100);
    const one = tile(0).data.byteLength + 64;
    const cache = new DynTileCache(one * 2);
    cache.put('k', tile(0));
    cache.put('k', tile(1));
    expect(dynSampleAt(cache, 'k', frames, 0)).not.toBeNull();
    cache.put('k', tile(2));
    expect(cache.peek('k', 65_536, 0)).toBeDefined();
    expect(cache.peek('k', 65_536, 1)).toBeUndefined();
    // 重ね：タイル 2 を読んでからタイル 1 を入れると、タイル 0 が出る
    const out = new Float32Array(4);
    const has = new Uint8Array(4);
    fillGrColumns(
      {
        cache,
        key: 'k',
        frames,
        map: [{ outStart: 0, outEnd: frames, inStart: 0, inRate: 48_000, outRate: 48_000 }],
        bins: [65_536],
        lanes: [[0]],
        start: 2 * 65_536 * 1024,
        span: 65_536 * 4,
        columns: 4,
      },
      out,
      has,
    );
    expect(has[0]).toBe(1);
    cache.put('k', tile(1));
    expect(cache.peek('k', 65_536, 2)).toBeDefined();
    expect(cache.peek('k', 65_536, 0)).toBeUndefined();
  });
});

describe('コピーとレベル', () => {
  it('出力のフレームをノードのフレームに写像する', () => {
    const map: EditSourcePieceDto[] = [
      { outStart: 0, outEnd: 100, inStart: 1_000, inRate: 48_000, outRate: 48_000 },
      { outStart: 100, outEnd: 200, inStart: 0, inRate: 96_000, outRate: 48_000 },
    ];
    expect(outToNode(map, 10)).toBe(1_010);
    expect(outToNode(map, 150)).toBe(100);
    expect(outToNode(map, 200)).toBeNull();
    expect(outSpanToNode(map, 50, 150)).toEqual([
      [1_050, 1_100],
      [0, 100],
    ]);
  });

  it('タイルの範囲と試すレベルの順', () => {
    expect(dynTileRange(0, 300_000, 256, 1_000_000)).toEqual([0, 2]);
    expect(dynTileRange(0, 2_000_000, 256, 1_000_000)).toEqual([0, 4]);
    expect(dynTileRange(0, 10, 256, 0)).toEqual([0, 0]);
    expect(dynBinOrder(4_096)).toEqual([4_096, 16_384, 65_536, 1_024, 256]);
    expect(dynBinOrder(256)).toEqual([256, 1_024, 4_096, 16_384, 65_536]);
    expect(dynBinOrder(65_536)).toEqual([65_536, 16_384, 4_096, 1_024, 256]);
  });

  it('尺は全体の最も深い量で 12・24・48 dB', () => {
    expect(grScale(null)).toBe(12);
    expect(grScale(0)).toBe(12);
    expect(grScale(-1_200)).toBe(12);
    expect(grScale(-1_201)).toBe(24);
    expect(grScale(-2_400)).toBe(24);
    expect(grScale(-3_000)).toBe(48);
    expect(grScale(-9_000)).toBe(48);
  });
});

describe('レベルの割り当て（ADR-247）', () => {
  it('L/R で数が同じならレベルごと', () => {
    expect(grLanes([channel(0), channel(1)], 2, 2)).toEqual({ lanes: [[0], [1]], merged: null });
  });

  it('M/S は、どのレベルにも深いほう', () => {
    const ms: EditSeriesSlotDto[] = [
      { band: null, signal: { type: 'mid' }, active: true },
      { band: null, signal: { type: 'side' }, active: true },
    ];
    expect(grLanes(ms, 2, 2)).toEqual({
      lanes: [
        [0, 1],
        [0, 1],
      ],
      merged: 'midSide',
    });
  });

  it('数が違えば、どのレベルにもすべての系列', () => {
    expect(grLanes([channel(0), channel(1)], 2, 1)).toEqual({
      lanes: [[0, 1]],
      merged: 'channels',
    });
    expect(grLanes([channel(0)], 1, 2)).toEqual({
      lanes: [[0], [0]],
      merged: 'channels',
    });
  });
});

describe('重ねの列を埋める', () => {
  const frames = 65_536 * 8;

  it('列ごとの最も深い量と、見えている範囲の最も深い箇所', () => {
    const cache = new DynTileCache();
    // ビン 4,096 の列 i の圧縮量は −(i mod 100) × 0.1 dB
    cache.put(
      'k',
      grTile(4_096, 0, frames, (i) => -(i % 100) * 10),
    );
    const out = new Float32Array(8);
    const has = new Uint8Array(8);
    const deepest = fillGrColumns(
      {
        cache,
        key: 'k',
        frames,
        map: identity(frames),
        bins: dynBinOrder(4_096),
        lanes: [[0]],
        start: 0,
        span: 4_096 * 8,
        columns: 8,
      },
      out,
      has,
    );
    expect([...has]).toEqual([1, 1, 1, 1, 1, 1, 1, 1]);
    expect([...out].map((v) => Math.round(v * 10) / 10)).toEqual([
      0, -0.1, -0.2, -0.3, -0.4, -0.5, -0.6, -0.7,
    ]);
    expect(deepest?.column).toBe(7);
    expect(deepest?.db).toBeCloseTo(-0.7);
    expect(deepest?.frame).toBe(4_096 * 7.5);
  });

  it('選んだレベルがなければ粗いレベル、それもなければ細かいレベルで埋める', () => {
    const cache = new DynTileCache();
    cache.put(
      'k',
      grTile(65_536, 0, frames, () => -300),
    );
    const out = new Float32Array(4);
    const has = new Uint8Array(4);
    const input = {
      cache,
      key: 'k',
      frames,
      map: identity(frames),
      bins: dynBinOrder(4_096),
      lanes: [[0]],
      start: 0,
      span: 65_536 * 4,
      columns: 4,
    };
    fillGrColumns(input, out, has);
    expect([...has]).toEqual([1, 1, 1, 1]);
    expect([...out]).toEqual([-3, -3, -3, -3]);
    const fine = new DynTileCache();
    fine.put(
      'k',
      grTile(256, 0, frames, () => -100),
    );
    fillGrColumns({ ...input, cache: fine }, out, has);
    // ビン 256 のタイル 0 は 1,024 列（4 チャンク）：全部埋まる
    expect([...has]).toEqual([1, 1, 1, 1]);
    expect([...out]).toEqual([-1, -1, -1, -1]);
  });

  it('タイルのない列・コピーの外の列は埋めない（深さ 0 だけなら最も深い箇所はない）', () => {
    const cache = new DynTileCache();
    cache.put(
      'k',
      grTile(65_536, 0, frames, () => 0),
    );
    const out = new Float32Array(4);
    const has = new Uint8Array(4);
    const deepest = fillGrColumns(
      {
        cache,
        key: 'k',
        frames,
        map: [{ outStart: 0, outEnd: 65_536 * 2, inStart: 0, inRate: 48_000, outRate: 48_000 }],
        bins: dynBinOrder(65_536),
        lanes: [[0]],
        start: 0,
        span: 65_536 * 4,
        columns: 4,
      },
      out,
      has,
    );
    expect([...has]).toEqual([1, 1, 0, 0]);
    expect(deepest).toBeNull();
    fillGrColumns(
      {
        cache: new DynTileCache(),
        key: 'k',
        frames,
        map: identity(frames),
        bins: dynBinOrder(65_536),
        lanes: [[0]],
        start: 0,
        span: 65_536 * 4,
        columns: 4,
      },
      out,
      has,
    );
    expect([...has]).toEqual([0, 0, 0, 0]);
  });

  it('レベルごとに系列を分ける・深いほうを描く', () => {
    const cache = new DynTileCache();
    const data = new Int16Array(8 * 6);
    for (let i = 0; i < 8; i++) data.set([-200, 0, -500, 0, -600, -900], i * 6);
    cache.put('k', { width: 6, bin: 65_536, tile: 0, count: 8, frames, data });
    const out = new Float32Array(2);
    const has = new Uint8Array(1);
    const base = {
      cache,
      key: 'k',
      frames,
      map: identity(frames),
      bins: dynBinOrder(65_536),
      start: 0,
      span: 65_536,
      columns: 1,
    };
    fillGrColumns({ ...base, lanes: [[0], [1]] }, out, has);
    expect([...out]).toEqual([-2, -5]);
    fillGrColumns(
      {
        ...base,
        lanes: [
          [0, 1],
          [0, 1],
        ],
      },
      out,
      has,
    );
    expect([...out]).toEqual([-5, -5]);
  });
});

describe('ダイナミック EQ のバンドの今の利得（M18 段 5）', () => {
  const layout = [
    { band: 1, signal: { type: 'channel' as const, index: 0 }, active: true },
    { band: 1, signal: { type: 'channel' as const, index: 1 }, active: true },
    { band: 3, signal: { type: 'channel' as const, index: 0 }, active: false },
    { band: 3, signal: { type: 'channel' as const, index: 1 }, active: true },
  ];
  // 系列ごとの［低, 高］：0 から遠いほうを読む
  const sample = { series: [-2, 0.5, -0.5, 4, 0, 0, -1, 0], input: -6, output: -8, bin: 256 };

  it('面のチャンネルに合う信号の値。和・合わない・掛からない信号のときは最も大きく動いた値', () => {
    expect(bandMotion(layout, sample, 1, { type: 'index', index: 0 })).toBe(-2);
    expect(bandMotion(layout, sample, 1, { type: 'index', index: 1 })).toBe(4);
    expect(bandMotion(layout, sample, 1, { type: 'sum' })).toBe(4);
    expect(bandMotion(layout, sample, 1, { type: 'mid' })).toBe(4);
    // 番号 0 の信号に掛からないバンド：掛かる信号の値
    expect(bandMotion(layout, sample, 3, { type: 'index', index: 0 })).toBe(-1);
    expect(bandMotion(layout, sample, 2, { type: 'sum' })).toBeNull();
    expect(bandMotion(layout, { ...sample, series: [] }, 1, { type: 'sum' })).toBeNull();
    const ms = [
      { band: 0, signal: { type: 'mid' as const }, active: true },
      { band: 0, signal: { type: 'side' as const }, active: true },
    ];
    const v = { series: [-1, 0, -3, 0], input: 0, output: 0, bin: 256 };
    expect(bandMotion(ms, v, 0, { type: 'mid' })).toBe(-1);
    expect(bandMotion(ms, v, 0, { type: 'side' })).toBe(-3);
    expect(bandMotion(ms, v, 0, { type: 'index', index: 0 })).toBe(-3);
  });
});
