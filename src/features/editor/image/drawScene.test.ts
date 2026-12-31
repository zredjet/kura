import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Scene } from './canvasController';
import { drawScene } from './drawScene';
import { CHUNK, type OverlayChunk } from './stroke';

function mockCtx() {
  return {
    setTransform: vi.fn(),
    clearRect: vi.fn(),
    save: vi.fn(),
    restore: vi.fn(),
    beginPath: vi.fn(),
    rect: vi.fn(),
    clip: vi.fn(),
    drawImage: vi.fn(),
    putImageData: vi.fn(),
    globalCompositeOperation: 'source-over',
    imageSmoothingEnabled: false,
    imageSmoothingQuality: 'low',
  } as unknown as CanvasRenderingContext2D;
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe('drawScene の色空間管理', () => {
  it('colorSpace または clip が null のときは getContext を呼ばずに早期終了する（初回ロック回避）', () => {
    const canvas = document.createElement('canvas');
    const getContext = vi.spyOn(canvas, 'getContext').mockReturnValue(mockCtx());
    const base: Scene = {
      width: 100,
      height: 100,
      colorSpace: null,
      clip: { x: 0, y: 0, w: 100, h: 100 },
      tiles: [],
      overlays: [],
      checker: null,
    };
    drawScene({ canvas, checker: null }, base);
    drawScene({ canvas, checker: null }, { ...base, colorSpace: 'display-p3', clip: null });
    expect(getContext).not.toHaveBeenCalled();
  });

  it('Display P3 のとき { colorSpace: "display-p3" } でコンテキストを取得する', () => {
    const canvas = document.createElement('canvas');
    const ctx = mockCtx();
    const getContext = vi.spyOn(canvas, 'getContext').mockReturnValue(ctx);
    drawScene(
      { canvas, checker: null },
      {
        width: 100,
        height: 100,
        colorSpace: 'display-p3',
        clip: { x: 0, y: 0, w: 100, h: 100 },
        tiles: [],
        overlays: [],
        checker: null,
      },
    );
    expect(getContext).toHaveBeenCalledWith('2d', { colorSpace: 'display-p3' });
  });

  it('仮のストロークの区画 surface は色空間が切り替わると canvas 自体を作り直す', () => {
    const FakeImageData = vi.fn(function (
      this: { data: Uint8ClampedArray; width: number; height: number; colorSpace?: string },
      data: Uint8ClampedArray,
      w: number,
      h: number,
      opts?: { colorSpace?: string },
    ) {
      this.data = data;
      this.width = w;
      this.height = h;
      this.colorSpace = opts?.colorSpace ?? 'srgb';
    });
    vi.stubGlobal('ImageData', FakeImageData);

    const createdCanvases: HTMLCanvasElement[] = [];
    const origCreate = document.createElement.bind(document);
    vi.spyOn(document, 'createElement').mockImplementation(((tag: string) => {
      const el = origCreate(tag);
      if (tag === 'canvas') {
        const c = el as HTMLCanvasElement;
        vi.spyOn(c, 'getContext').mockReturnValue(mockCtx());
        createdCanvases.push(c);
      }
      return el;
    }) as typeof document.createElement);

    const mainCanvas = origCreate('canvas');
    const mainCtx = mockCtx();
    vi.spyOn(mainCanvas, 'getContext').mockReturnValue(mainCtx);

    const chunk: OverlayChunk = {
      cx: 0,
      cy: 0,
      color: new Uint8ClampedArray(CHUNK * CHUNK * 4),
      mask: new Uint8ClampedArray(CHUNK * CHUNK * 4),
      version: 1,
    };
    const sceneFor = (colorSpace: 'display-p3' | 'srgb'): Scene => ({
      width: CHUNK,
      height: CHUNK,
      colorSpace,
      clip: { x: 0, y: 0, w: CHUNK, h: CHUNK },
      tiles: [],
      overlays: [
        { mode: 'over', smoothing: false, chunks: [{ chunk, dx: 0, dy: 0, dw: CHUNK, dh: CHUNK }] },
      ],
      checker: null,
    });

    drawScene({ canvas: mainCanvas, checker: null }, sceneFor('display-p3'));
    expect(createdCanvases).toHaveLength(2);
    const firstColorCanvas = createdCanvases[0];
    expect(firstColorCanvas?.getContext).toHaveBeenCalledWith('2d', { colorSpace: 'display-p3' });

    // 同じ色空間・同じ version なら作り直さない
    drawScene({ canvas: mainCanvas, checker: null }, sceneFor('display-p3'));
    expect(createdCanvases).toHaveLength(2);

    // 色空間が sRGB に変わったら canvas 自体を作り直す（2 枚追加）
    drawScene({ canvas: mainCanvas, checker: null }, sceneFor('srgb'));
    expect(createdCanvases).toHaveLength(4);
    expect(createdCanvases[2]).not.toBe(firstColorCanvas);
    expect(createdCanvases[2]?.getContext).toHaveBeenCalledWith('2d');
  });
});
