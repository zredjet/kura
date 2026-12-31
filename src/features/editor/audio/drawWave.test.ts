import { describe, expect, it } from 'vitest';

import { drawWave, GR_HEIGHT, grMarkerAt, grTipAt } from './drawWave';
import {
  audioView,
  dynamicsInfo,
  dynTileBytes,
  fakeClock,
  settle,
  tileBytes,
} from './testAudioView';
import { WaveController } from './waveController';

/** 呼んだ関数を書き残す 2D のコンテキストのまね（プロパティは受けるだけ）。 */
function recordingCanvas() {
  const calls: [string, unknown[]][] = [];
  const ctx = new Proxy(
    {},
    {
      get: (_t, key) => {
        if (key === 'canvas') return undefined;
        return (...args: unknown[]) => {
          calls.push([String(key), args]);
        };
      },
      set: (_t, key, value) => {
        calls.push([`set:${String(key)}`, [value]]);
        return true;
      },
    },
  );
  const canvas = {
    width: 1000,
    height: 300,
    getContext: () => ctx,
  } as unknown as HTMLCanvasElement;
  return { canvas, calls };
}

describe('波形を描く', () => {
  it('レーンの列・L R のマーカー・ループ・選択・切り詰めの外・フェード・カーソル・目盛り・全体図の枠を描く', async () => {
    const clock = fakeClock();
    const total = 48_000 * 10;
    const c = new WaveController({
      scheduler: clock.scheduler,
      fetch: async () => tileBytes(65536, 0, total, 2, 1000),
    });
    c.resize(1000, 300, 1);
    c.setSession('ab');
    c.applyView(audioView({ frames: total, peaks: { frames: total, rev: 1 } }));
    await settle();
    c.setOverlay({
      cursor: 1000,
      selection: { start: 0, end: 48_000 },
      trim: { start: 48_000, end: 96_000 },
      fade: {
        inStart: 0,
        inEnd: 4800,
        outStart: total - 4800,
        outEnd: total,
        curve: 'equalPower',
        handles: true,
      },
      loop: { start: 96_000, end: 192_000 },
      loopFlags: true,
      markers: [{ pos: 10, name: 'a' }],
    });
    const { canvas, calls } = recordingCanvas();
    drawWave(canvas, c.scene());
    const names = calls.map(([n]) => n);
    expect(names.filter((n) => n === 'fillRect').length).toBeGreaterThan(500);
    const texts = calls.filter(([n]) => n === 'fillText').map(([, a]) => a[0]);
    expect(texts).toContain('L');
    expect(texts).toContain('R');
    expect(texts).toContain('0:01');
    expect(names).toContain('strokeRect');
    expect(names).toContain('stroke');
  });

  it('フェードの見かけの始まり・終わりが null なら曲線を描かず三角だけ。負の見かけの始まりは先頭のゲインから引く', async () => {
    const clock = fakeClock();
    const total = 48_000 * 10;
    const c = new WaveController({
      scheduler: clock.scheduler,
      fetch: async () => tileBytes(65536, 0, total, 2, 1000),
    });
    c.resize(1000, 300, 1);
    c.setSession('ab');
    c.applyView(audioView({ frames: total, peaks: { frames: total, rev: 1 } }));
    await settle();
    const overlay = (inStart: number | null, outEnd: number | null) => ({
      cursor: null,
      selection: null,
      trim: null,
      fade: {
        inStart,
        inEnd: 4800,
        outStart: total - 4800,
        outEnd,
        curve: 'linear',
        handles: true,
      },
      loop: null,
      loopFlags: false,
      markers: [],
    });
    c.setOverlay(overlay(null, null));
    const none = recordingCanvas();
    drawWave(none.canvas, c.scene());
    const names = none.calls.map(([n]) => n);
    expect(names).not.toContain('stroke');
    expect(names.filter((n) => n === 'fill').length).toBe(2);
    // 見かけの始まり −4,800（先頭のゲインは 1/2）：曲線の最初の点はレーンの下ではなく、半分の高さ
    c.setOverlay(overlay(-4800, null));
    const half = recordingCanvas();
    drawWave(half.canvas, c.scene());
    expect(half.calls.filter(([n]) => n === 'stroke').length).toBe(1);
    // 曲線の点（stroke の前の moveTo とそのあとの lineTo）
    const strokeAt = half.calls.findIndex(([n]) => n === 'stroke');
    const before = half.calls.slice(0, strokeAt);
    const startAt = before.map(([n]) => n).lastIndexOf('moveTo');
    const path = before.slice(startAt).filter(([n]) => n === 'moveTo' || n === 'lineTo');
    const scene = c.scene();
    const lanes = scene.layout.lanes;
    const top = scene.inner.y + (lanes[0]?.y ?? 0);
    const lastLane = lanes[lanes.length - 1];
    const bottom = scene.inner.y + (lastLane ? lastLane.y + lastLane.h : 0);
    const [x0, y0] = (path[0]?.[1] ?? []) as number[];
    const [x1, y1] = (path[path.length - 1]?.[1] ?? []) as number[];
    // 最初の点は出力の先頭（x は面の左端）でゲイン 1/2、最後の点は三角の位置でゲイン 1
    expect(x0).toBeCloseTo(scene.inner.x, 6);
    expect(y0).toBeCloseTo(bottom - (bottom - top) / 2, 6);
    expect(x1).toBeCloseTo(scene.inner.x + (4800 / total) * scene.inner.w, 6);
    expect(y1).toBeCloseTo(top, 6);
  });

  it('スペクトログラムの面：レーンの線を描かず、周波数（100・1k・10k）とレーンの名前、選択の両端の線を描く', async () => {
    const clock = fakeClock();
    const total = 48_000 * 10;
    const make = async (spectro: boolean) => {
      const c = new WaveController({
        scheduler: clock.scheduler,
        fetch: async () => tileBytes(65536, 0, total, 2, 1000),
      });
      c.resize(1000, 300, 1);
      c.setSession('ab');
      if (spectro) c.setSpectrogram({ names: ['L', 'R'], bands: 491, nyquist: 24_000 });
      c.applyView(audioView({ frames: total, peaks: { frames: total, rev: 1 } }));
      await settle();
      c.setOverlay({
        cursor: null,
        selection: { start: 48_000, end: 96_000 },
        trim: null,
        fade: null,
        loop: null,
        loopFlags: false,
        markers: [],
      });
      const { canvas, calls } = recordingCanvas();
      drawWave(canvas, c.scene());
      return { calls, scene: c.scene() };
    };
    const wave = await make(false);
    const spectro = await make(true);
    const rects = (calls: [string, unknown[]][]) => calls.filter(([n]) => n === 'fillRect').length;
    // レーンの線（1 列 1 本）がないぶん少ない
    expect(rects(wave.calls)).toBeGreaterThan(rects(spectro.calls) + 500);
    const texts = spectro.calls.filter(([n]) => n === 'fillText').map(([, a]) => a[0]);
    for (const label of ['100', '1k', '10k', 'L', 'R']) expect(texts).toContain(label);
    // 選択の両端の 1px（レーンの高さいっぱいで幅 1 の矩形。波形の面にはない）
    const { inner, layout } = spectro.scene;
    const a = Math.round(inner.x + (48_000 / total) * inner.w);
    const b = Math.round(inner.x + (96_000 / total) * inner.w);
    const last = layout.lanes[layout.lanes.length - 1];
    const lanesH = (last ? last.y + last.h : 0) - (layout.lanes[0]?.y ?? 0);
    const edges = (calls: [string, unknown[]][]) =>
      calls
        .filter(([n, args]) => n === 'fillRect' && args[2] === 1 && args[3] === lanesH)
        .map(([, args]) => args[0]);
    expect(edges(spectro.calls)).toEqual([a, b - 1]);
    expect(edges(wave.calls)).toEqual([]);
  });

  it('圧縮量の重ね（M18 段 5）：レーンの上から下への塗りと線、尺の目盛りとラベル、最も深い箇所のマーカー（吹き出しの位置）', async () => {
    const clock = fakeClock();
    const total = 48_000 * 10;
    const c = new WaveController({
      scheduler: clock.scheduler,
      fetch: async (url) =>
        url.includes('/dyn/')
          ? dynTileBytes(65_536, 0, total, 2, (col) => (col === 3 ? -1_200 : -300))
          : tileBytes(65536, 0, total, 2, 1000),
    });
    c.resize(1000, 300, 1);
    c.setSession('ab');
    c.setDynamics({ node: 2, anchor: 0, overlay: true });
    c.applyView(
      audioView({
        frames: total,
        peaks: { frames: total, rev: 1 },
        dynamics: dynamicsInfo({
          frames: total,
          ready: [{ start: 0, end: 1 }],
          extent: { low: -1_200, high: 0 },
          map: [{ outStart: 0, outEnd: total, inStart: 0, inRate: 48_000, outRate: 48_000 }],
        }),
      }),
    );
    await settle();
    const scene = c.scene();
    const { canvas, calls } = recordingCanvas();
    drawWave(canvas, scene);
    const texts = calls.filter(([n]) => n === 'fillText').map(([, a]) => a[0]);
    expect(texts.filter((x) => x === '圧縮量')).toHaveLength(2);
    expect(texts).toContain('−6');
    expect(texts).toContain('−12');
    expect(calls.some(([n]) => n === 'arc')).toBe(true);
    // 目盛りとラベルは波形の上（レーンごとの重ねの線を描き終えてから）
    const firstLabel = calls.findIndex(([n, a]) => n === 'fillText' && a[0] === '圧縮量');
    const arc = calls.findIndex(([n]) => n === 'arc');
    const lines = calls.flatMap(([n], i) => (n === 'stroke' && i < arc ? [i] : []));
    expect(lines).toHaveLength(2);
    expect(firstLabel).toBeGreaterThan(lines[1] ?? Infinity);
    // 最も深い箇所（列 3 のチャンク：−12 dB）は尺 12 dB の底（レーンの高さの GR_HEIGHT）
    const at = grMarkerAt(scene);
    const lane = scene.layout.lanes[0];
    expect(at).not.toBeNull();
    if (!at || !lane) return;
    expect(at.y).toBeCloseTo(scene.inner.y + lane.y + lane.h * GR_HEIGHT, 5);
    // 表示で −0.0 dB になる深さにはマーカーを出さない
    const gr0 = scene.gr;
    const d0 = gr0?.deepest;
    if (!gr0 || !d0) return;
    expect(grMarkerAt({ ...scene, gr: { ...gr0, deepest: { ...d0, db: -0.04 } } })).toBeNull();
    expect(grMarkerAt({ ...scene, gr: { ...gr0, deepest: { ...d0, db: -0.05 } } })).not.toBeNull();
    // 最も深い列はチャンク 3 に掛かる最初の列（1 列 480 フレーム）
    const frame = scene.gr?.deepest?.frame ?? -1;
    expect(frame).toBeGreaterThan(3 * 65_536 - 480);
    expect(frame).toBeLessThan(3 * 65_536 + 480);
    // M/S（数が違う）ならラベルに添える
    c.applyView(
      audioView({
        frames: total,
        peaks: { frames: total, rev: 1, changed: { type: 'spans', spans: [] } },
        dynamics: dynamicsInfo({
          frames: total,
          ready: [{ start: 0, end: 1 }],
          layout: [
            { band: null, signal: { type: 'mid' }, active: true },
            { band: null, signal: { type: 'side' }, active: true },
          ],
          map: [{ outStart: 0, outEnd: total, inStart: 0, inRate: 48_000, outRate: 48_000 }],
        }),
      }),
    );
    const ms = recordingCanvas();
    drawWave(ms.canvas, c.scene());
    const msTexts = ms.calls.filter(([n]) => n === 'fillText').map(([, a]) => a[0]);
    expect(msTexts).toContain('圧縮量（M/S の深いほう）');
  });

  it('コンテキストが取れなければ何もしない', () => {
    const canvas = { getContext: () => null } as unknown as HTMLCanvasElement;
    const c = new WaveController();
    expect(() => drawWave(canvas, c.scene())).not.toThrow();
  });
});

describe('圧縮量の吹き出しの表示位置（M18 段 5）', () => {
  it('マーカーの上の中央に置き、面の幅に収める。上に余地がなければマーカーの下', () => {
    expect(grTipAt({ x: 500, y: 100 }, 120, 40, 1_000)).toEqual({ x: 440, y: 52 });
    expect(grTipAt({ x: 990, y: 100 }, 120, 40, 1_000)).toEqual({ x: 876, y: 52 });
    expect(grTipAt({ x: 10, y: 100 }, 120, 40, 1_000)).toEqual({ x: 4, y: 52 });
    expect(grTipAt({ x: 500, y: 30 }, 120, 40, 1_000)).toEqual({ x: 440, y: 38 });
  });
});
