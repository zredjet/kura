import { act, render, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { GridSheet } from '../features/asset/GridSheet';
import { imageAsset } from '../features/asset/testAssets';
import { useEditorStore } from '../features/editor/editorStore';
import { useImageStore } from '../features/editor/image/imageStore';
import { CurvesEditor } from '../features/editor/image/widgets/CurvesEditor';
import { HistogramBox } from '../features/editor/image/widgets/HistogramBox';
import { LevelsEditor } from '../features/editor/image/widgets/LevelsEditor';
import type { EditNodeDto } from '../ipc/edit';
import { DEFAULT_CANVAS_BG, useThemeStore } from './themeStore';

vi.mock('../ipc/asset', () => ({ setAssetSettings: vi.fn(async () => 1) }));
vi.mock('../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../ipc/edit')>()),
  histogramEdit: vi.fn(async () => null),
}));
vi.mock('../features/editor/image/imageStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../features/editor/image/imageStore')>()),
  requestNodeHistogram: vi.fn(async () => undefined),
}));

function makeFake2dContext() {
  return {
    clearRect: vi.fn(),
    fillRect: vi.fn(),
    beginPath: vi.fn(),
    moveTo: vi.fn(),
    lineTo: vi.fn(),
    closePath: vi.fn(),
    stroke: vi.fn(),
    fill: vi.fn(),
    save: vi.fn(),
    restore: vi.fn(),
    setLineDash: vi.fn(),
    strokeStyle: '',
    fillStyle: '',
    lineWidth: 1,
    globalCompositeOperation: 'source-over',
  } as unknown as CanvasRenderingContext2D;
}

const SAMPLE_HIST = {
  rev: 1,
  frame: 0,
  r: Array.from({ length: 256 }, (_, i) => i),
  g: Array.from({ length: 256 }, (_, i) => 255 - i),
  b: Array.from({ length: 256 }, () => 10),
  y: Array.from({ length: 256 }, (_, i) => i),
  count: 1000,
  node: 1,
};

beforeEach(() => {
  localStorage.clear();
  useThemeStore.setState({
    preference: 'dark',
    resolved: 'dark',
    canvasBg: DEFAULT_CANVAS_BG,
    themeRevision: 0,
  });
  useEditorStore.setState({
    phase: 'open',
    kind: 'image',
    session: 'sess-theme',
    source: { kind: 'image', width: 64, height: 64, frames: null, format: 'rgba8', audio: null },
    doc: { order: [], nodes: {}, outputs: [] },
    selected: null,
    acked: 0,
  });
  useImageStore.setState({
    view: null,
    frame: 0,
    histogramOpen: true,
    histogram: SAMPLE_HIST,
    nodeHistogram: SAMPLE_HIST,
  });
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe('テーマ切替（themeRevision）に伴う Canvas2D 即時再描画（M28-2）', () => {
  it('CurvesEditor / LevelsEditor / HistogramBox が themeRevision 増加で再描画する', async () => {
    const ctx = makeFake2dContext();
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(ctx);
    const curvesNode: EditNodeDto = {
      id: 1,
      op: 'adjust.curves',
      v: 1,
      enabled: true,
      params: {},
      log: null,
    } as EditNodeDto;
    const levelsNode: EditNodeDto = {
      id: 2,
      op: 'adjust.levels',
      v: 1,
      enabled: true,
      params: {},
      log: null,
    } as EditNodeDto;

    render(
      <>
        <CurvesEditor node={curvesNode} />
        <LevelsEditor node={levelsNode} />
        <HistogramBox />
      </>,
    );

    const clearBefore = vi.mocked(ctx.clearRect).mock.calls.length;
    const strokeBefore = vi.mocked(ctx.stroke).mock.calls.length;
    expect(clearBefore).toBeGreaterThanOrEqual(3);
    expect(strokeBefore).toBeGreaterThanOrEqual(1);

    await act(async () => {
      await useThemeStore.getState().setTheme('light', { persist: async () => undefined });
    });

    // 3 つすべてのキャンバスが themeRevision の変化で再描画される
    expect(vi.mocked(ctx.clearRect).mock.calls.length).toBeGreaterThanOrEqual(clearBefore + 3);
    expect(vi.mocked(ctx.stroke).mock.calls.length).toBeGreaterThan(strokeBefore);

    // キャンバス背景切替でも再描画される
    const clearAfterLight = vi.mocked(ctx.clearRect).mock.calls.length;
    act(() => {
      useThemeStore.getState().setCanvasBg('white');
    });
    expect(vi.mocked(ctx.clearRect).mock.calls.length).toBeGreaterThanOrEqual(clearAfterLight + 3);
  });

  it('GridSheet がテーマ切替で格子オーバーレイ（overlay）を再描画する', async () => {
    const overlay = vi.fn();
    render(
      <GridSheet
        asset={imageAsset({ width: 64, height: 32 })}
        onClose={vi.fn()}
        onSaved={vi.fn()}
        draw={() => undefined}
        overlay={overlay}
        load={async () => ({}) as CanvasImageSource}
      />,
    );
    await waitFor(() => expect(overlay.mock.calls.length).toBeGreaterThanOrEqual(1));
    const before = overlay.mock.calls.length;

    await act(async () => {
      await useThemeStore.getState().setTheme('light', { persist: async () => undefined });
    });
    expect(overlay.mock.calls.length).toBeGreaterThan(before);
  });
});
