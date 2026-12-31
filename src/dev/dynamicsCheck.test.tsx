import { render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { dynamicsProbe, DynamicsHeader } from '../features/editor/audio/DynamicsHeader';
import type { WaveController } from '../features/editor/audio/waveController';
import { sendParam, sendParams, useEditorStore } from '../features/editor/editorStore';
import { PreviewTrips, runDynamicsBench } from './waveCheck';

vi.mock('../features/editor/editorStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../features/editor/editorStore')>()),
  sendParam: vi.fn(() => 1),
  sendParams: vi.fn(() => 1),
}));

function setDoc(op: string, params: Record<string, unknown>, extra: number[] = []) {
  const ids = [5, ...extra];
  useEditorStore.setState({
    doc: {
      order: ids,
      nodes: Object.fromEntries(
        ids.map((id) => [id, { id, op, v: 1, enabled: true, params, log: null }]),
      ),
      outputs: [],
    } as never,
    selected: 5,
  });
}

/** 圧縮量のレベルを要求している波形の面（点検が読む箇所だけ）。 */
const controller = {
  total: 48_000 * 3_600,
  rate: 48_000,
  dyn: { target: 5, state: null, scale: 12 },
} as unknown as WaveController;

type Report = {
  node: number | null;
  op?: string;
  playingFrames?: number;
  draws?: number;
  requested?: boolean;
  drag?: {
    frames: number;
    moved: number;
    curve: { p95: number } | null;
    late: number;
    missed: number;
    aborted: string | null;
    previewsSent: number;
  };
};

beforeEach(() => {
  vi.mocked(sendParam).mockClear();
  vi.mocked(sendParams).mockClear();
  // 描く時刻はすぐ次のタスクで
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) =>
    setTimeout(() => cb(performance.now()), 0),
  );
  vi.stubGlobal('cancelAnimationFrame', (id: number) => clearTimeout(id));
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('ダイナミクスの点検（edit-dynamics。M18 段 6）', () => {
  it('コンプレッサー：しきい値の点を左右にドラッグして曲線と点の描き直しを数え、最後はやめる（文書を変えない）', async () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 6 });
    render(<DynamicsHeader node={5} op="audio.compress" />);
    const trips = new PreviewTrips();
    const r = (await runDynamicsBench(
      { controller, player: { playing: false }, trips },
      3,
      8,
    )) as Report;
    expect(r).toMatchObject({ node: 5, op: 'audio.compress', playingFrames: 0, requested: true });
    expect(r.drag?.frames).toBe(8);
    expect(r.drag?.moved).toBe(8);
    expect(r.drag?.missed).toBe(0);
    expect(r.drag?.aborted).toBeNull();
    expect(r.drag?.curve).not.toBeNull();
    const calls = vi.mocked(sendParam).mock.calls;
    expect(calls.filter((c) => c[2].kind === 'drag')).toHaveLength(8);
    expect(calls.every((c) => c[1] === 'thresholdDb' || c[1] === '')).toBe(true);
    // 確定せずにやめる
    expect(calls.at(-1)).toEqual([5, '', { kind: 'cancel' }]);
    expect(calls.some((c) => c[2].kind === 'release')).toBe(false);
    // 計測の関数は外す
    expect(dynamicsProbe.curve).toBeNull();
    expect(dynamicsProbe.draw).toBeNull();
  });

  it('リミッター：点をドラッグする（2 つの引数を 1 つの編集操作で）。最後はやめる', async () => {
    setDoc('audio.limit', { ceilingDb: -1, inputGainDb: 6 });
    render(<DynamicsHeader node={5} op="audio.limit" />);
    const r = (await runDynamicsBench(
      { controller, player: { playing: false }, trips: new PreviewTrips() },
      1,
      4,
    )) as Report;
    expect(r.op).toBe('audio.limit');
    expect(r.drag?.missed).toBe(0);
    const calls = vi.mocked(sendParams).mock.calls;
    expect(calls.filter((c) => c[2] === 'drag')).toHaveLength(4);
    expect(calls.at(-1)).toEqual([5, {}, 'cancel']);
  });

  it('コンプレッサー・リミッターを選んでいなければ測らない。曲線がなければそう書く', async () => {
    setDoc('audio.gain', { db: 0 });
    expect(
      await runDynamicsBench({ controller, player: { playing: false }, trips: new PreviewTrips() }),
    ).toEqual({ node: null });
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 6 });
    const r = (await runDynamicsBench(
      { controller, player: { playing: false }, trips: new PreviewTrips() },
      1,
      2,
    )) as { drag: unknown };
    expect(r.drag).toEqual({ error: 'no-curve' });
  });

  it('選んでいるノードの曲線だけを動かす（ほかのノードの曲線が出ていても触らない）', async () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 6 }, [6]);
    render(<DynamicsHeader node={6} op="audio.compress" />);
    const r = (await runDynamicsBench(
      { controller, player: { playing: false }, trips: new PreviewTrips() },
      1,
      2,
    )) as { drag: unknown };
    expect(r.drag).toEqual({ error: 'no-curve' });
    expect(vi.mocked(sendParam)).not.toHaveBeenCalled();
  });

  it('ドラッグの途中で曲線が外されたら、そこで打ち切る（待ち続けない）', async () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 6 });
    const view = render(<DynamicsHeader node={5} op="audio.compress" />);
    let drags = 0;
    vi.mocked(sendParam).mockImplementation((_node, _key, gesture) => {
      if (gesture.kind === 'drag' && ++drags === 3) queueMicrotask(() => view.unmount());
      return 1;
    });
    const r = (await runDynamicsBench(
      { controller, player: { playing: false }, trips: new PreviewTrips() },
      1,
      8,
    )) as Report;
    expect(r.drag?.aborted).not.toBeNull();
    expect(r.drag?.moved).toBeLessThan(8);
    expect(r.drag?.missed).toBeLessThanOrEqual(1);
    expect(dynamicsProbe.curve).toBeNull();
  });
});
