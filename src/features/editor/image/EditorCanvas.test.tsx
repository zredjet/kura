import { act, fireEvent, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import * as imageStoreMod from './imageStore';
import { useToolStore } from './toolStore';

const fakeController = {
  drawing: false,
  attach: vi.fn(),
  detach: vi.fn(),
  setInsets: vi.fn(),
  resize: vi.fn(),
  zoom: 1,
  zoomAt: vi.fn(),
  zoomGesture: vi.fn(),
  panBy: vi.fn(),
  imagePoint: vi.fn(() => [0, 0] as [number, number]),
  compareImagePoint: vi.fn(() => [42, 84] as [number, number]),
  contains: vi.fn(() => true),
  subscribe: vi.fn(() => () => undefined),
  imageModel: null,
  transform: { zoom: 1, ox: 0, oy: 0 },
};

vi.mock('./imageStore', async (importOriginal) => {
  const orig = await importOriginal<typeof import('./imageStore')>();
  return {
    ...orig,
    editorController: () => fakeController,
    strokeStart: vi.fn(() => true),
    strokeCancel: vi.fn(() => {
      fakeController.drawing = false;
      return true;
    }),
  };
});

afterEach(() => {
  vi.clearAllMocks();
  fakeController.drawing = false;
  useEditorStore.setState({ phase: 'closed', openId: 0, item: null });
  imageStoreMod.useImageStore.setState({
    view: null,
    drawing: false,
    compare: null,
    whiteBalancePick: null,
    pointer: null,
  });
  useToolStore.setState({ tool: 'pen' });
});

describe('EditorCanvas の色空間切替ライフサイクル', () => {
  it('colorSpace が display-p3 → srgb へ替わると canvas を再マウントし、進行中のブラシも安全に解除する', () => {
    const view = (colorSpace: 'display-p3' | 'srgb') => ({
      rev: 1,
      level: 0,
      fullWidth: 64,
      fullHeight: 32,
      frames: [],
      format: 'rgba8',
      colorSpace,
      unmanagedColorProfile: null,
      fallback: null,
      nodes: [],
    });

    useEditorStore.setState({ phase: 'open', openId: 1, item: null });
    imageStoreMod.useImageStore.setState({ view: view('display-p3'), drawing: true });
    fakeController.drawing = true;

    const { container } = render(<EditorCanvas />);
    const firstCanvas = container.querySelector('canvas');
    expect(firstCanvas).not.toBeNull();
    expect(fakeController.attach).toHaveBeenCalledTimes(1);

    // 色空間切替で <canvas key={colorSpace} /> が再マウントされ、描画中のブラシが解除される
    act(() => {
      imageStoreMod.useImageStore.setState({ view: view('srgb') });
    });
    const secondCanvas = container.querySelector('canvas');
    expect(secondCanvas).not.toBeNull();
    expect(secondCanvas).not.toBe(firstCanvas);
    expect(imageStoreMod.strokeCancel).toHaveBeenCalledTimes(1);
    expect(fakeController.detach).toHaveBeenCalledWith(firstCanvas);
    expect(fakeController.attach).toHaveBeenCalledTimes(2);
    expect(fakeController.drawing).toBe(false);
  });

  it('同じ srgb のまま openId が替わったとき（reopenEditorWith 等）も canvas を差し替えて残像を防ぐ', () => {
    useEditorStore.setState({ phase: 'open', openId: 1, item: null });
    imageStoreMod.useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgba8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [],
      },
      drawing: false,
    });

    const { container } = render(<EditorCanvas />);
    const firstCanvas = container.querySelector('canvas');
    expect(firstCanvas).not.toBeNull();

    // phase: 'closed' を挟まずに openId だけ進み、view が一時 null（colorSpace は 'srgb' のまま）になる
    act(() => {
      useEditorStore.setState({ phase: 'opening', openId: 2 });
      imageStoreMod.useImageStore.setState({ view: null });
    });
    const secondCanvas = container.querySelector('canvas');
    expect(secondCanvas).not.toBeNull();
    expect(secondCanvas).not.toBe(firstCanvas);
    expect(fakeController.detach).toHaveBeenCalledWith(firstCanvas);
  });

  it('通常比較中はペン描画をブロックしてパンのみ許可し、inNodeSpace WB スポイト時は比較座標を表示する（M4）', () => {
    useEditorStore.setState({ phase: 'open', openId: 1, item: null });
    useToolStore.setState({ tool: 'pen' });
    imageStoreMod.useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgba8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [],
      },
      compare: { mode: 'original', node: null, source: 'key', opName: null },
      whiteBalancePick: null,
    });

    const { container } = render(<EditorCanvas />);
    const canvas = container.querySelector('canvas')!;
    canvas.setPointerCapture = vi.fn();

    // 比較中の左ドラッグは strokeStart せずパンになる
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 1, clientX: 10, clientY: 10 });
    fireEvent.pointerMove(canvas, { pointerId: 1, clientX: 25, clientY: 30 });
    fireEvent.pointerUp(canvas, { pointerId: 1 });
    expect(imageStoreMod.strokeStart).not.toHaveBeenCalled();
    expect(fakeController.panBy).toHaveBeenCalledWith(15, 20);

    // inNodeSpace WB スポイト中のホバーは compareImagePoint の座標を出す
    act(() => {
      imageStoreMod.useImageStore.setState({
        compare: { mode: 'beforeOp', node: 5, source: 'wbPick', opName: 'ホワイトバランス' },
        whiteBalancePick: { node: 5, inNodeSpace: true },
      });
    });
    fireEvent.pointerMove(canvas, { pointerId: 2, clientX: 50, clientY: 60 });
    expect(fakeController.compareImagePoint).toHaveBeenCalled();
    expect(imageStoreMod.useImageStore.getState().pointer).toEqual([42, 84]);
  });
});
