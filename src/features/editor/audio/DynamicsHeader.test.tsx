import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import { sendParam, sendParams, useEditorStore } from '../editorStore';
import { AUDIO_KEYS } from './audioKeys';
import { audioController, useAudioStore } from './audioStore';
import {
  cancelCurveDrag,
  deepestOf,
  DynamicsHeader,
  dynamicsHeaderAfter,
  meterFraction,
} from './DynamicsHeader';
import type { DynSample } from './dynTiles';

vi.mock('../editorStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../editorStore')>()),
  sendParam: vi.fn(() => 1),
  sendParams: vi.fn(() => 1),
}));

/** 圧縮量のレベルの受け手（店の `subscribeDynamics`。レベルが届いた・替わったことをテストから通知する）。 */
const dynListeners = vi.hoisted(() => new Set<() => void>());

vi.mock('./audioStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./audioStore')>()),
  audioController: vi.fn(() => null),
  subscribeDynamics: (f: () => void) => {
    dynListeners.add(f);
    return () => {
      dynListeners.delete(f);
    };
  },
}));

/** レベルが届いた・替わった（店の `onDynamics`）。 */
function dynChanged() {
  for (const f of [...dynListeners]) f();
}

const d = ja.editor.audio.dynamics;
/** 曲線の左の余白と大きさ（CSS px）。jsdom の矩形は 0 なので、clientX − 22 が曲線の x。 */
const PAD_L = 22;
const SIZE = 176;
const px = (db: number) => ((db + 60) / 60) * SIZE;

function setDoc(op: string, params: Record<string, unknown>) {
  useEditorStore.setState({
    doc: {
      order: [5],
      nodes: { 5: { id: 5, op, v: 1, enabled: true, params, log: null } },
      outputs: [],
    } as never,
  });
}

let frames: FrameRequestCallback[] = [];

beforeEach(() => {
  vi.mocked(sendParam).mockClear();
  vi.mocked(sendParams).mockClear();
  vi.mocked(audioController).mockReturnValue(null);
  frames = [];
  vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => {
    frames.push(cb);
    return frames.length;
  });
  vi.stubGlobal('cancelAnimationFrame', () => undefined);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

/** 描く時刻を 1 回進める。 */
function tick() {
  const now = frames;
  frames = [];
  act(() => {
    for (const cb of now) cb(0);
  });
}

describe('ダイナミクスの見出し（M18 段 5）', () => {
  it('見出しのストア：コンプレッサーはスタイルの下、リミッターは欄の前。ほかの操作では出さない', () => {
    expect(dynamicsHeaderAfter('audio.compress')).toBe('style');
    expect(dynamicsHeaderAfter('audio.limit')).toBeNull();
    setDoc('audio.gain', { db: 0 });
    const { container } = render(<DynamicsHeader node={5} op="audio.gain" />);
    expect(container).toBeEmptyDOMElement();
  });

  it('曲線は要約を読む画像。しきい値の点を左右にドラッグするとしきい値（⌥ で 1/10）、離して確定', () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 6 });
    const { container } = render(<DynamicsHeader node={5} op="audio.compress" />);
    const curve = screen.getByRole('img', {
      name: d.curveCompress('−18.0', ja.editor.compressionRatio('4'), '6.0'),
    });
    const handle = container.querySelector('[data-curve-handle="threshold"]') as Element;
    const x0 = PAD_L + px(-18);
    fireEvent.pointerDown(handle, { button: 0, pointerId: 1, clientX: x0, clientY: 100 });
    fireEvent.pointerMove(curve, { pointerId: 1, clientX: x0 + px(-45), clientY: 100 });
    expect(sendParam).toHaveBeenLastCalledWith(5, 'thresholdDb', { kind: 'drag', value: -3 });
    // 手元の値で描き直す
    expect(
      screen.getByRole('img', {
        name: d.curveCompress('−3.0', ja.editor.compressionRatio('4'), '6.0'),
      }),
    ).toBeInTheDocument();
    fireEvent.pointerMove(curve, {
      pointerId: 1,
      altKey: true,
      clientX: x0 + px(-45),
      clientY: 100,
    });
    expect(sendParam).toHaveBeenLastCalledWith(5, 'thresholdDb', { kind: 'drag', value: -16.5 });
    fireEvent.pointerUp(curve, { pointerId: 1, clientX: x0, clientY: 100 });
    expect(sendParam).toHaveBeenLastCalledWith(5, '', { kind: 'release' });
  });

  it('しきい値より上の線を上下にドラッグすると、点を通る比。ニーの端は左右で幅。esc（音声エディタの連鎖）でやめる', () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 6 });
    const { container } = render(<DynamicsHeader node={5} op="audio.compress" />);
    const curve = screen.getByRole('img');
    const line = container.querySelector('[data-curve-handle="ratio"]') as Element;
    const x = PAD_L + px(-6);
    fireEvent.pointerDown(line, { button: 0, pointerId: 2, clientX: x, clientY: 60 });
    fireEvent.pointerMove(curve, { pointerId: 2, clientX: x, clientY: SIZE - px(-12) });
    expect(sendParam).toHaveBeenLastCalledWith(5, 'ratio', { kind: 'drag', value: 2 });
    // esc は音声エディタの連鎖で最初に曲線のドラッグをやめる（選択を外す・閉じるへ進まない）
    act(() => {
      expect(AUDIO_KEYS.escape?.()).toBe(true);
    });
    expect(sendParam).toHaveBeenLastCalledWith(5, '', { kind: 'cancel' });
    expect(cancelCurveDrag()).toBe(false);
    // 手元の値を捨てる
    expect(curve).toHaveAccessibleName(
      d.curveCompress('−18.0', ja.editor.compressionRatio('4'), '6.0'),
    );

    vi.mocked(sendParam).mockClear();
    const hi = container.querySelector('[data-curve-handle="kneeHi"]') as Element;
    const k0 = PAD_L + px(-15);
    fireEvent.pointerDown(hi, { button: 0, pointerId: 3, clientX: k0, clientY: 60 });
    fireEvent.pointerMove(curve, { pointerId: 3, clientX: k0 + px(-57), clientY: 60 });
    // 右の端を 3 dB 右へ：幅は 2 × 3 dB 広がる
    expect(sendParam).toHaveBeenLastCalledWith(5, 'kneeDb', { kind: 'drag', value: 12 });
    fireEvent.pointerUp(curve, { pointerId: 3 });
    // 押しただけ（動かさない）なら編集操作を送らない
    vi.mocked(sendParam).mockClear();
    fireEvent.pointerDown(hi, { button: 0, pointerId: 4, clientX: k0, clientY: 60 });
    fireEvent.pointerUp(curve, { pointerId: 4 });
    expect(sendParam).not.toHaveBeenCalled();
  });

  it('ドラッグの途中で曲線が外されたら（ほかのノードを選んだ・消した）、仮の値を捨てる', () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 6 });
    const { container, unmount } = render(<DynamicsHeader node={5} op="audio.compress" />);
    const curve = screen.getByRole('img');
    const handle = container.querySelector('[data-curve-handle="threshold"]') as Element;
    const x0 = PAD_L + px(-18);
    fireEvent.pointerDown(handle, { button: 0, pointerId: 1, clientX: x0, clientY: 100 });
    fireEvent.pointerMove(curve, { pointerId: 1, clientX: x0 + px(-50), clientY: 100 });
    unmount();
    expect(sendParam).toHaveBeenLastCalledWith(5, '', { kind: 'cancel' });
    expect(cancelCurveDrag()).toBe(false);
  });

  it('手元の値で曲線が動いたら、同じ列の点も曲線の上に置き直す', () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 0 });
    const sample: DynSample = { series: [-3, 0, -3, 0], input: -6, output: -9, bin: 256 };
    const dyn = { target: 5, state: { key: 'k' }, sampleAt: vi.fn(() => sample) };
    vi.mocked(audioController).mockReturnValue({ dyn } as never);
    const { container } = render(<DynamicsHeader node={5} op="audio.compress" />);
    tick();
    const point = container.querySelector('[data-curve-point]') as SVGCircleElement;
    expect(Number(point.getAttribute('cy'))).toBeCloseTo(SIZE - px(-15), 1);
    // しきい値を −18 → −12：−6 dB の入力は −12 + 6/4 = −10.5 dB（列は同じなので描く時刻を進めずに）
    const curve = screen.getByRole('img');
    const handle = container.querySelector('[data-curve-handle="threshold"]') as Element;
    const x0 = PAD_L + px(-18);
    fireEvent.pointerDown(handle, { button: 0, pointerId: 1, clientX: x0, clientY: 100 });
    fireEvent.pointerMove(curve, { pointerId: 1, clientX: x0 + px(-54), clientY: 100 });
    expect(Number(point.getAttribute('cy'))).toBeCloseTo(SIZE - px(-10.5), 1);
    fireEvent.pointerUp(curve, { pointerId: 1 });
  });

  it('リミッター：点を左右で入力の利得、上下で上限（2 つの引数を 1 つの編集操作で）', () => {
    setDoc('audio.limit', { ceilingDb: -1, inputGainDb: 0 });
    const { container } = render(<DynamicsHeader node={5} op="audio.limit" />);
    const curve = screen.getByRole('img', { name: d.curveLimit('−1.0', '0.0') });
    const point = container.querySelector('[data-curve-handle="limit"]') as Element;
    const x = PAD_L + px(-1);
    const y = SIZE - px(-1);
    fireEvent.pointerDown(point, { button: 0, pointerId: 1, clientX: x, clientY: y });
    // 左へ 6 dB・下へ 2 dB
    fireEvent.pointerMove(curve, {
      pointerId: 1,
      clientX: x - px(-54),
      clientY: y + px(-58),
    });
    expect(sendParams).toHaveBeenLastCalledWith(5, { ceilingDb: -3, inputGainDb: 4 }, 'drag');
    fireEvent.pointerUp(curve, { pointerId: 1 });
    expect(sendParams).toHaveBeenLastCalledWith(5, {}, 'release');
  });

  it('メーター：レベルがなければ「—」。列が届いたら入力・出力・圧縮量の値と高さ、曲線の点を出す', () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 0 });
    const sample: DynSample = { series: [-4.5, -1, -2, 0], input: -6, output: -10.5, bin: 256 };
    const dyn = { target: 5, state: { key: 'k' }, sampleAt: vi.fn(() => sample) };
    const { container } = render(<DynamicsHeader node={5} op="audio.compress" />);
    const meters = screen.getByRole('group', { name: d.meters });
    expect(within(meters).getAllByText(d.meterNone)).toHaveLength(3);
    vi.mocked(audioController).mockReturnValue({ dyn } as never);
    tick();
    expect(meters).toHaveAccessibleName(d.meterLabel('−6.0', '−10.5', '−4.5'));
    expect(within(meters).getByText('−4.5')).toBeInTheDocument();
    const gr = container.querySelector('[data-meter="gr"]') as HTMLElement;
    expect(gr.style.height).toBe(`${(4.5 / 24) * 100}%`);
    const point = container.querySelector('[data-curve-point]') as SVGCircleElement;
    expect(point.getAttribute('visibility')).toBe('visible');
    // 静的な曲線の上：−6 dB の入力は −18 + 12/4 = −15 dB
    expect(Number(point.getAttribute('cy'))).toBeCloseTo(SIZE - px(-15), 1);
    // 要求するノードが違えば読まない（要求するノードが替わるとレベルの通知が来る）
    vi.mocked(audioController).mockReturnValue({ dyn: { ...dyn, target: 7 } } as never);
    dynChanged();
    tick();
    expect(within(meters).getAllByText(d.meterNone)).toHaveLength(3);
    expect(point.getAttribute('visibility')).toBe('hidden');
  });

  it('描く時刻のループは鳴らしている間だけ回し、止まっている間はカーソル・再生・レベルが替わったときだけ 1 回読む（M18 段 6）', () => {
    setDoc('audio.compress', { thresholdDb: -18, ratio: 4, kneeDb: 0 });
    useAudioStore.setState({ cursor: 0, play: { status: 'idle', mode: 'cursor' } });
    const at = (frame: number): DynSample => ({
      series: [-frame, 0],
      input: -6,
      output: -9,
      bin: 256,
    });
    const sampleAt = vi.fn((frame: number) => (frame < 10 ? at(frame) : null));
    vi.mocked(audioController).mockReturnValue({
      dyn: { target: 5, state: { key: 'k' }, sampleAt },
    } as never);
    const { unmount } = render(<DynamicsHeader node={5} op="audio.compress" />);
    const meters = screen.getByRole('group', { name: d.meters });
    tick();
    expect(meters).toHaveAccessibleName(d.meterLabel('−6.0', '−9.0', '0.0'));
    // 止まっていて何も替わらなければ、次の描く時刻を要求しない
    expect(frames).toHaveLength(0);
    act(() => useAudioStore.setState({ cursor: 3 }));
    expect(frames).toHaveLength(1);
    // 同じ描く時刻までに何度替わっても 1 回
    act(() => useAudioStore.setState({ cursor: 4 }));
    dynChanged();
    expect(frames).toHaveLength(1);
    tick();
    expect(sampleAt).toHaveBeenLastCalledWith(4);
    expect(meters).toHaveAccessibleName(d.meterLabel('−6.0', '−9.0', '−4.0'));
    expect(frames).toHaveLength(0);
    // レベルが届いた（止まっていても読み直す）
    sampleAt.mockClear();
    dynChanged();
    tick();
    expect(sampleAt).toHaveBeenCalledTimes(1);
    expect(frames).toHaveLength(0);
    // 鳴らしている間は描く時刻ごとに読む
    act(() => useAudioStore.setState({ play: { status: 'playing', mode: 'cursor' } }));
    tick();
    tick();
    expect(frames).toHaveLength(1);
    // 止めたら、次の描く時刻で最後に 1 回読んで止める
    act(() => useAudioStore.setState({ play: { status: 'idle', mode: 'cursor' } }));
    tick();
    expect(frames).toHaveLength(0);
    // 外したら受けない
    unmount();
    expect(dynListeners.size).toBe(0);
    act(() => useAudioStore.setState({ cursor: 5 }));
    expect(frames).toHaveLength(0);
  });

  it('値の読み：最も深い系列・メーターの割合', () => {
    expect(deepestOf({ series: [-1, 0, -7.5, -2], input: 0, output: 0, bin: 256 })).toBe(-7.5);
    expect(deepestOf({ series: [], input: 0, output: 0, bin: 256 })).toBe(0);
    expect(meterFraction(-30, false)).toBe(0.5);
    expect(meterFraction(-90, false)).toBe(0);
    expect(meterFraction(Number.NEGATIVE_INFINITY, false)).toBe(0);
    expect(meterFraction(-12, true)).toBe(0.5);
    expect(meterFraction(-40, true)).toBe(1);
  });
});
