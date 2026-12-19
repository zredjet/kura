import { act, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import * as imageStoreMod from './imageStore';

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
  imageStoreMod.useImageStore.setState({ view: null, drawing: false });
});

describe('EditorCanvas の色空間切替ライフサイクル', () => {
  it('colorSpace が display-p3 → srgb へ替わると canvas を再マウントし、進行中の筆も安全に解除する', () => {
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
    });

    useEditorStore.setState({ phase: 'open', openId: 1, item: null });
    imageStoreMod.useImageStore.setState({ view: view('display-p3'), drawing: true });
    fakeController.drawing = true;

    const { container } = render(<EditorCanvas />);
    const firstCanvas = container.querySelector('canvas');
    expect(firstCanvas).not.toBeNull();
    expect(fakeController.attach).toHaveBeenCalledTimes(1);

    // 色空間切替で <canvas key={colorSpace} /> が再マウントされ、描画中の筆が解除される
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
});
