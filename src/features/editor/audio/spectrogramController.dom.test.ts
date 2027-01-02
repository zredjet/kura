import { describe, expect, it, vi } from 'vitest';

import type { EditSpectroDto } from '../../../ipc/edit';
import { editSpecUrl } from '../../../ipc/media';
import { DEFAULT_SPECTRO_STOPS } from './spectroLut';
import {
  type SpectroBitmap,
  type SpectroScene,
  SpectrogramController,
  answersChannels,
  outToPort,
  placeTile,
  tileSamples,
  visibleTiles,
} from './spectrogramController';
import { specBands } from './spectrumMath';
import { audioView, fakeClock, fakeFetch, settle, specTileBytes } from './testAudioView';

const SESSION = 'ab12';
const RATE = 8_000;
const N = 512;
const HOP = 128;
const PER = 65_536 / HOP;
const BANDS = specBands(RATE).length;
const C = 65_536;
const FRAMES = 40 * C;
const KEY = '11'.repeat(16);
const KEY2 = '22'.repeat(16);

function info(over: Partial<EditSpectroDto> = {}): EditSpectroDto {
  return {
    node: null,
    side: 'output',
    portChannels: 2,
    channels: [
      { type: 'index', index: 0 },
      { type: 'index', index: 1 },
    ],
    key: KEY,
    rate: RATE,
    frames: FRAMES,
    n: N,
    hop: HOP,
    bands: BANDS,
    map: [{ outStart: 0, outEnd: FRAMES, inStart: 0, inRate: RATE, outRate: RATE }],
    level: 1,
    perColumn: 4,
    ready: [{ start: 0, end: 10 }],
    pending: false,
    wanted: 40,
    built: 40,
    ...over,
  };
}

/** レベル `level`（1 列 f フレーム）のタイル t のバイト列（チャンネルの番号 ch）。 */
function levelTile(level: number, t: number, ch = 0, value = 100): ArrayBuffer {
  const f = 4 ** level;
  const first = t * f * PER;
  const totalFrames = Math.ceil(FRAMES / HOP);
  const frames = Math.ceil(Math.min(PER * f, totalFrames - first) / f);
  return specTileBytes({
    rate: RATE,
    n: N,
    hop: HOP,
    bands: BANDS,
    code: ch,
    firstFrame: first,
    frames,
    perColumn: f,
    value: () => value,
  });
}

function setup() {
  const clock = fakeClock();
  const io = fakeFetch();
  const scenes: SpectroScene[] = [];
  const bitmaps: (SpectroBitmap & { px: Uint8ClampedArray; close: ReturnType<typeof vi.fn> })[] =
    [];
  const onStale = vi.fn();
  const onRequest = vi.fn();
  const onFallback = vi.fn();
  const c = new SpectrogramController({
    fetch: io.fetch,
    scheduler: clock.scheduler,
    now: clock.now,
    makeBitmap: async (px, width, height) => {
      const b = { width, height, px, close: vi.fn() };
      bitmaps.push(b);
      return b;
    },
    paint: (_canvas, scene) => scenes.push(scene),
    onStale,
    onRequest,
    onFallback,
  });
  c.attach(document.createElement('canvas'));
  c.resize(1000, 400, 1);
  c.setSession(SESSION);
  // 窓は出力の 0〜10 チャンク、幅 1000 px、レーン 2 つ
  c.setGeometry({
    inner: { x: 0, y: 0, w: 1000, h: 400 },
    lanes: [
      { y: 40, h: 150 },
      { y: 200, h: 150 },
    ],
    window: { start: 0, span: 10 * C },
  });
  onRequest.mockClear();
  return { c, clock, io, scenes, bitmaps, onStale, onRequest, onFallback };
}

/** 要求したタイルをすべて応答する。 */
async function serveAll(io: ReturnType<typeof fakeFetch>, key = KEY, value = 100): Promise<void> {
  for (const url of io.pending()) {
    const m = new RegExp(`/spec/${key}/(\\d+)/(\\d+)/(\\d+)$`).exec(url);
    if (!m) continue;
    io.resolve(url, levelTile(Number(m[2]), Number(m[3]), Number(m[1]), value));
  }
  await settle();
  await settle();
}

describe('スペクトログラムの写像', () => {
  it('タイルのサンプルの区間：列は f·hop サンプルで、中心 ± hop/2。末尾のタイルは列が少ない', () => {
    const i = info();
    expect(tileSamples(i, 1, 0)).toEqual({ start: -64, columnSamples: 512, columns: 512 });
    expect(tileSamples(i, 0, 3)).toEqual({ start: 3 * C - 64, columnSamples: 128, columns: 512 });
    // 40 チャンクをレベル 2（16 チャンク）で：タイル 2 は 8 チャンクぶん
    expect(tileSamples(i, 2, 2)).toEqual({
      start: 32 * C - 64,
      columnSamples: 16 * HOP,
      columns: (8 * PER) / 16,
    });
    expect(tileSamples(i, 2, 3)).toBeNull();
  });

  it('見えているタイルは、出力の窓をポートの写像（trim・resample）で写像したもの', () => {
    // 出力（16 kHz）の 0..20C はポートの 3C+100 .. 13C+100
    const i = info({
      map: [
        { outStart: 0, outEnd: 2 * FRAMES, inStart: 3 * C + 100, inRate: 8_000, outRate: 16_000 },
      ],
    });
    expect(outToPort(i, 0, 20 * C)).toEqual([[3 * C + 100, 13 * C + 100]]);
    expect(visibleTiles(i, 0, { start: 0, span: 20 * C })).toEqual([
      3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13,
    ]);
    expect(visibleTiles(i, 1, { start: 0, span: 20 * C })).toEqual([0, 1, 2, 3]);
    // タイル 4（レベル 0）は出力の (4C − 64 − 3C − 100)·2 から 1 チャンク × 2
    const w = { start: 0, span: 20 * C };
    const [p] = placeTile(i, 0, 4, w, 1000);
    const x = (out: number) => (out / (20 * C)) * 1000;
    expect(p?.sx).toBe(0);
    expect(p?.sw).toBeCloseTo(512, 6);
    expect(p?.dx).toBeCloseTo(x((4 * C - 64 - 3 * C - 100) * 2), 6);
    expect(p?.dw).toBeCloseTo(x(2 * C), 6);
    // 写像の外（trim で切った前）は描かない：タイル 3 は 3C+100 から
    const [q] = placeTile(i, 0, 3, w, 1000);
    expect(q?.sx).toBeCloseTo((100 + 64) / HOP, 6);
    expect(q?.dx).toBeCloseTo(0, 6);
  });
});

describe('スペクトログラムの面の制御', () => {
  it('要求はポート・チャンネルの選び方・幅・作り始め位置（チャンクの先頭に丸める）', () => {
    const { c, onRequest } = setup();
    c.setAnchor(3 * C + 12_345.6);
    expect(c.request()).toEqual({
      node: null,
      side: 'output',
      channels: { type: 'split' },
      width: 1000,
      anchor: 3 * C,
    });
    // 再生中に位置が同じチャンクの中で進んでも、要求は替わらない
    c.setAnchor(3 * C + 40_000);
    expect(c.request().anchor).toBe(3 * C);
    c.setAnchor(null);
    expect(c.request().anchor).toBeNull();
    c.setPort({ node: 3, side: 'input' });
    c.setSettings({ channels: { type: 'one', channel: { type: 'mid' } }, floor: -60 });
    expect(c.request()).toMatchObject({ node: 3, side: 'input', channels: { type: 'one' } });
    expect(onRequest).toHaveBeenCalledTimes(2);
    // 幅が変われば再要求する
    c.setGeometry({
      inner: { x: 0, y: 0, w: 600, h: 400 },
      lanes: [{ y: 40, h: 300 }],
      window: { start: 0, span: 10 * C },
    });
    expect(onRequest).toHaveBeenCalledTimes(3);
  });

  it('今のレベルの、見えている部分の ready のタイルだけを取り、塗ってレーンごとに描く。404 は再要求する', async () => {
    const { c, io, clock, scenes, onStale } = setup();
    c.applyView(
      audioView({ rate: RATE, frames: FRAMES, spectro: info({ ready: [{ start: 0, end: 2 }] }) }),
    );
    // 窓 0..10C はレベル 1 のタイル 0..2（タイル 2 は ready の外）
    const urls = io.pending();
    expect(urls.sort()).toEqual(
      [
        editSpecUrl(SESSION, KEY, { type: 'index', index: 0 }, 1, 0),
        editSpecUrl(SESSION, KEY, { type: 'index', index: 1 }, 1, 0),
        editSpecUrl(SESSION, KEY, { type: 'index', index: 0 }, 1, 1),
        editSpecUrl(SESSION, KEY, { type: 'index', index: 1 }, 1, 1),
      ].sort(),
    );
    await serveAll(io);
    clock.flushFrames();
    const scene = scenes[scenes.length - 1];
    expect(scene?.draws.map((d) => d.lane).sort()).toEqual([0, 0, 1, 1]);
    const first = scene?.draws.find((d) => d.lane === 0 && d.sx === 64 / 512);
    expect(first?.sh).toBe(BANDS);
    // ストアから消えていた
    c.applyView(
      audioView({ rate: RATE, frames: FRAMES, spectro: info({ ready: [{ start: 2, end: 3 }] }) }),
    );
    io.reject(editSpecUrl(SESSION, KEY, { type: 'index', index: 0 }, 1, 2), { status: 404 });
    await settle();
    expect(onStale).toHaveBeenCalledTimes(1);
    c.setGeometry({
      inner: { x: 0, y: 0, w: 1000, h: 400 },
      lanes: [
        { y: 40, h: 150 },
        { y: 200, h: 150 },
      ],
      window: { start: C, span: 10 * C },
    });
    expect(io.pending()).not.toContain(
      editSpecUrl(SESSION, KEY, { type: 'index', index: 0 }, 1, 2),
    );
  });

  it('キーが替わったら、新しいキーが見えている部分でそろうまで前のキーの画像を下に描く。レートが違えば捨てる', async () => {
    const { c, io, clock, scenes } = setup();
    c.applyView(
      audioView({ rate: RATE, frames: FRAMES, spectro: info({ ready: [{ start: 0, end: 3 }] }) }),
    );
    await serveAll(io);
    clock.flushFrames();
    const old = scenes[scenes.length - 1]?.draws.length ?? 0;
    expect(old).toBeGreaterThan(0);
    // 編集でキーが替わった（まだ作っていない）
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        spectro: info({ key: KEY2, ready: [], pending: true, built: 0 }),
      }),
    );
    clock.flushFrames();
    expect(scenes[scenes.length - 1]?.draws.length).toBe(old);
    // ドラッグの途中でさらに替わっても、描けていたキーを残す
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        spectro: info({ key: '33'.repeat(16), ready: [], pending: true, built: 0 }),
      }),
    );
    clock.flushFrames();
    expect(scenes[scenes.length - 1]?.draws.length).toBe(old);
    expect(c.status()).toEqual({ building: true, percent: 0 });
    // 新しいキーがそろうと前の画像を捨てる
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        spectro: info({ key: KEY2, ready: [{ start: 0, end: 3 }] }),
      }),
    );
    await serveAll(io, KEY2);
    clock.flushFrames();
    const draws = scenes[scenes.length - 1]?.draws ?? [];
    expect(draws.length).toBe(old);
    // レートが違うキーでは前の画像を描かない
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        spectro: info({ key: '44'.repeat(16), rate: 16_000, ready: [] }),
      }),
    );
    clock.flushFrames();
    expect(scenes[scenes.length - 1]?.draws.length).toBe(0);
  });

  it('今のレベルのタイルがない部分は、同じキーのほかのレベルで埋める（粗いレベルが先、今のレベルが最後）', async () => {
    const { c, io, clock, scenes } = setup();
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        spectro: info({ level: 2, perColumn: 16, ready: [{ start: 0, end: 3 }] }),
      }),
    );
    await serveAll(io);
    // ズームしてレベル 1 に：タイルが届くまでレベル 2 で描く
    c.applyView(audioView({ rate: RATE, frames: FRAMES, spectro: info({ ready: [] }) }));
    clock.flushFrames();
    const coarse = scenes[scenes.length - 1]?.draws ?? [];
    expect(coarse.length).toBeGreaterThan(0);
    expect(coarse.every((d) => d.bitmap.width === (16 * PER) / 16)).toBe(true);
  });

  it('下限を替えたら手元のタイルを塗り直す（Rust には要求しない）', async () => {
    const { c, io, clock, bitmaps, onRequest } = setup();
    c.applyView(
      audioView({ rate: RATE, frames: FRAMES, spectro: info({ ready: [{ start: 0, end: 1 }] }) }),
    );
    await serveAll(io, KEY, 150);
    clock.flushFrames();
    const before = bitmaps.length;
    const px = bitmaps[0]?.px[0];
    c.setSettings({ channels: { type: 'split' }, floor: -60 });
    expect(onRequest).not.toHaveBeenCalled();
    await settle();
    expect(bitmaps.length).toBe(before + 2);
    // 下限が浅いと −45 dB は暗くなる
    expect(bitmaps[before]?.px[0]).toBeLessThan(px ?? 0);
    expect(io.pending()).toEqual([]);
    // 塗り直した前の画像は閉じる
    expect(bitmaps[0]?.close).toHaveBeenCalled();
  });

  it('選べなくなったチャンネル・消えたノードは戻す', () => {
    const { c, onFallback, onRequest } = setup();
    c.setSettings({ channels: { type: 'one', channel: { type: 'mid' } }, floor: -90 });
    c.applyView(
      audioView({ rate: RATE, frames: FRAMES, spectro: info({ channels: [], portChannels: 1 }) }),
    );
    expect(onFallback).toHaveBeenCalledWith('channels');
    expect(c.currentSettings.channels).toEqual({ type: 'split' });
    c.setPort({ node: 4, side: 'output' });
    onRequest.mockClear();
    c.applyView(audioView({ rate: RATE, frames: FRAMES, nodes: [], spectro: null }));
    expect(onFallback).toHaveBeenCalledWith('port');
    expect(c.currentPort).toEqual({ node: null, side: 'output' });
    expect(onRequest).toHaveBeenCalled();
    // 外したノードも戻す（Rust は外したノードのポートも描くが、表示対象のラベルとメニューは有効なノードだけを並べる）
    c.setPort({ node: 5, side: 'input' });
    onFallback.mockClear();
    const off = {
      id: 5,
      op: 'audio.eq',
      enabled: false,
      inRate: RATE,
      inFrames: FRAMES,
      inChannels: 2,
      marks: null,
    };
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        nodes: [off],
        spectro: info({ node: 5, side: 'input' }),
      }),
    );
    expect(onFallback).toHaveBeenCalledWith('port');
    expect(c.currentPort).toEqual({ node: null, side: 'output' });
    // 有効なら戻さない
    c.setPort({ node: 5, side: 'input' });
    onFallback.mockClear();
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        nodes: [{ ...off, enabled: true }],
        spectro: info({ node: 5, side: 'input' }),
      }),
    );
    expect(onFallback).not.toHaveBeenCalled();
    expect(c.state?.node).toBe(5);
  });

  it('チャンネルの選び方を替えた直後の古い応答（前の選び方のもの）は適用しない', () => {
    const { c } = setup();
    c.applyView(audioView({ rate: RATE, frames: FRAMES, spectro: info() }));
    c.setSettings({ channels: { type: 'one', channel: { type: 'mid' } }, floor: -90 });
    c.applyView(audioView({ rate: RATE, frames: FRAMES, spectro: info() }));
    expect(c.state).toBeNull();
    c.applyView(
      audioView({ rate: RATE, frames: FRAMES, spectro: info({ channels: [{ type: 'mid' }] }) }),
    );
    expect(c.state?.channels).toEqual([{ type: 'mid' }]);
    const split = { type: 'split' } as const;
    const mid = { type: 'one', channel: { type: 'mid' } } as const;
    const second = { type: 'one', channel: { type: 'index', index: 1 } } as const;
    expect(answersChannels(split, info())).toBe(true);
    expect(answersChannels(split, info({ channels: [{ type: 'mid' }] }))).toBe(false);
    expect(answersChannels(split, info({ portChannels: 3 }))).toBe(false);
    expect(answersChannels(mid, info({ channels: [] }))).toBe(true);
    expect(answersChannels(mid, info({ channels: [{ type: 'side' }] }))).toBe(false);
    expect(answersChannels(second, info({ channels: [{ type: 'index', index: 1 }] }))).toBe(true);
    expect(answersChannels(second, info({ channels: [{ type: 'index', index: 0 }] }))).toBe(false);
  });

  it('下限を替えたら、埋めに使うほかのレベルのタイルも塗り直す。同じ色を渡し直しても塗り直さない', async () => {
    const { c, io, clock, bitmaps } = setup();
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        spectro: info({ level: 2, perColumn: 16, ready: [{ start: 0, end: 3 }] }),
      }),
    );
    await serveAll(io);
    clock.flushFrames();
    // レベル 1 にズーム（タイルはまだ）：レベル 2 で埋める
    c.applyView(audioView({ rate: RATE, frames: FRAMES, spectro: info({ ready: [] }) }));
    clock.flushFrames();
    await settle();
    const before = bitmaps.length;
    // 面を開き直した（同じ色）：塗り直さない
    c.setColors(DEFAULT_SPECTRO_STOPS, 'black');
    clock.flushFrames();
    await settle();
    expect(bitmaps.length).toBe(before);
    c.setSettings({ channels: { type: 'split' }, floor: -60 });
    clock.flushFrames();
    await settle();
    expect(bitmaps.length).toBe(before + 2);
    expect(io.pending()).toEqual([]);
  });

  it('波形の面と同じ描く時刻に描ける（待っている描き直しはやめる）', () => {
    const { c, clock, scenes } = setup();
    clock.flushFrames();
    scenes.length = 0;
    c.setGeometry({
      inner: { x: 0, y: 0, w: 1000, h: 400 },
      lanes: [{ y: 40, h: 300 }],
      window: { start: C, span: 10 * C },
    });
    expect(clock.pendingFrames()).toBe(1);
    c.drawNow();
    expect(scenes).toHaveLength(1);
    expect(scenes[0]?.lanes).toEqual([{ y: 40, h: 300 }]);
    expect(clock.pendingFrames()).toBe(0);
  });

  it('作っている間の進み', () => {
    const { c } = setup();
    c.applyView(
      audioView({
        rate: RATE,
        frames: FRAMES,
        spectro: info({ pending: true, wanted: 40, built: 13 }),
      }),
    );
    expect(c.status()).toEqual({ building: true, percent: 32 });
    c.applyView(audioView({ rate: RATE, frames: FRAMES, spectro: info() }));
    expect(c.status()).toEqual({ building: false, percent: 100 });
  });
});
