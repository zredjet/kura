import { act, render, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { GridSheet } from '../features/asset/GridSheet';
import { imageAsset } from '../features/asset/testAssets';
import { SpectrogramStage } from '../features/editor/audio/SpectrogramStage';
import { SpectrumStage } from '../features/editor/audio/SpectrumStage';
import { WaveStage } from '../features/editor/audio/WaveStage';
import { useEditorStore } from '../features/editor/editorStore';
import { useImageStore } from '../features/editor/image/imageStore';
import { SelectionOverlay } from '../features/editor/image/SelectionOverlay';
import { CurvesEditor } from '../features/editor/image/widgets/CurvesEditor';
import { HistogramBox } from '../features/editor/image/widgets/HistogramBox';
import { LevelsEditor } from '../features/editor/image/widgets/LevelsEditor';
import type { EditNodeDto } from '../ipc/edit';
import { DEFAULT_CANVAS_BG, resetThemeTrackingForTest, useThemeStore } from './themeStore';

const audioMocks = vi.hoisted(() => ({
  waveCtrl: {
    colors: {} as Record<string, string>,
    metrics: {} as Record<string, unknown>,
    sceneProbe: null as unknown,
    attach: vi.fn(),
    detach: vi.fn(),
    setInsets: vi.fn(),
    resize: vi.fn(),
    invalidate: vi.fn(),
    inner: () => ({ x: 0, y: 0, w: 100, h: 100 }),
    layout: () => ({ lanes: [{ y: 0 }] }),
  },
  specCtrl: {
    colors: {} as Record<string, string>,
    font: '11px sans-serif',
    attach: vi.fn(),
    detach: vi.fn(),
    setInsets: vi.fn(),
    resize: vi.fn(),
    setColors: vi.fn(),
    setAxis: vi.fn(),
    setMetrics: vi.fn(),
    invalidate: vi.fn(),
    resetHold: vi.fn(),
    hitTest: vi.fn(() => null),
    setHover: vi.fn(),
    probeAt: vi.fn(() => null),
  },
  spectroCtrl: {
    attach: vi.fn(),
    detach: vi.fn(),
    resize: vi.fn(),
    setColors: vi.fn(),
    invalidate: vi.fn(),
  },
  imgCtrl: {
    imageModel: { w: 64, h: 64 },
    transform: { scale: 1, tx: 0, ty: 0 },
    subscribe: vi.fn(() => () => undefined),
    subscribeView: vi.fn(() => () => undefined),
    getViewTransform: vi.fn(() => ({ scale: 1, tx: 0, ty: 0 })),
    imageToScreen: vi.fn((x: number, y: number) => ({ x, y })),
  },
  drawSelectionOverlay: vi.fn(),
  resolveSelectionColors: vi.fn<
    (el?: HTMLElement) => {
      strokeLight: string;
      strokeDark: string;
      maskTint: string;
      draftFill: string;
      draftStroke: string;
    }
  >(() => ({
    strokeLight: '#fff',
    strokeDark: '#000',
    maskTint: 'rgba(255,0,0,0.4)',
    draftFill: 'rgba(255,122,69,0.2)',
    draftStroke: '#ff7a45',
  })),
}));

vi.mock('../ipc/asset', () => ({ setAssetSettings: vi.fn(async () => 1) }));
vi.mock('../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../ipc/edit')>()),
  histogramEdit: vi.fn(async () => null),
}));
vi.mock('../features/editor/image/imageStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../features/editor/image/imageStore')>()),
  requestNodeHistogram: vi.fn(async () => undefined),
  editorController: () => audioMocks.imgCtrl,
}));
vi.mock('../features/editor/image/selectionDraw', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../features/editor/image/selectionDraw')>()),
  drawSelectionOverlay: (...args: unknown[]) => audioMocks.drawSelectionOverlay(...args),
  resolveSelectionColors: (el: HTMLElement) => audioMocks.resolveSelectionColors(el),
}));
vi.mock('../features/editor/audio/audioStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../features/editor/audio/audioStore')>()),
  audioController: () => audioMocks.waveCtrl,
  spectrumController: () => audioMocks.specCtrl,
  spectrogramController: () => audioMocks.spectroCtrl,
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
    setTransform: vi.fn(),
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
  vi.clearAllMocks();
  resetThemeTrackingForTest('dark');
  useThemeStore.setState({
    preference: 'dark',
    resolved: 'dark',
    canvasBg: DEFAULT_CANVAS_BG,
    themeRevision: 0,
  });
  useEditorStore.setState({
    phase: 'open',
    openId: 1,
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
    compare: null,
    crop: null,
    perspective: null,
  });
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe('テーマ切替（themeRevision）に伴う全 Canvas2D 即時再描画（M28-2）', () => {
  it('CurvesEditor / LevelsEditor / HistogramBox がそれぞれ独立したキャンバスコンテキストで再描画する', async () => {
    const ctxMap = new WeakMap<HTMLCanvasElement, CanvasRenderingContext2D>();
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(function (
      this: HTMLCanvasElement,
    ) {
      let ctx = ctxMap.get(this);
      if (!ctx) {
        ctx = makeFake2dContext();
        ctxMap.set(this, ctx);
      }
      return ctx;
    } as never);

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

    const { container } = render(
      <>
        <div data-testid="curves">
          <CurvesEditor node={curvesNode} />
        </div>
        <div data-testid="levels">
          <LevelsEditor node={levelsNode} />
        </div>
        <div data-testid="hist">
          <HistogramBox />
        </div>
      </>,
    );

    const curvesCanvas = container.querySelector(
      '[data-testid="curves"] canvas',
    ) as HTMLCanvasElement;
    const levelsCanvas = container.querySelector(
      '[data-testid="levels"] canvas',
    ) as HTMLCanvasElement;
    const histCanvas = container.querySelector('[data-testid="hist"] canvas') as HTMLCanvasElement;
    const curvesCtx = ctxMap.get(curvesCanvas)!;
    const levelsCtx = ctxMap.get(levelsCanvas)!;
    const histCtx = ctxMap.get(histCanvas)!;

    const before = {
      curvesClear: vi.mocked(curvesCtx.clearRect).mock.calls.length,
      curvesStroke: vi.mocked(curvesCtx.stroke).mock.calls.length,
      levelsClear: vi.mocked(levelsCtx.clearRect).mock.calls.length,
      histClear: vi.mocked(histCtx.clearRect).mock.calls.length,
    };
    expect(before.curvesClear).toBeGreaterThanOrEqual(1);
    expect(before.curvesStroke).toBeGreaterThanOrEqual(1);
    expect(before.levelsClear).toBeGreaterThanOrEqual(1);
    expect(before.histClear).toBeGreaterThanOrEqual(1);

    await act(async () => {
      await useThemeStore.getState().setTheme('light', { persist: async () => undefined });
    });

    // 各コンポーネントが個別に再描画されていることを検証
    expect(vi.mocked(curvesCtx.clearRect).mock.calls.length).toBeGreaterThan(before.curvesClear);
    expect(vi.mocked(curvesCtx.stroke).mock.calls.length).toBeGreaterThan(before.curvesStroke);
    expect(vi.mocked(levelsCtx.clearRect).mock.calls.length).toBeGreaterThan(before.levelsClear);
    expect(vi.mocked(histCtx.clearRect).mock.calls.length).toBeGreaterThan(before.histClear);

    // キャンバス背景スウォッチ切替でもそれぞれ再描画される
    const afterLight = {
      curves: vi.mocked(curvesCtx.clearRect).mock.calls.length,
      levels: vi.mocked(levelsCtx.clearRect).mock.calls.length,
      hist: vi.mocked(histCtx.clearRect).mock.calls.length,
    };
    act(() => {
      useThemeStore.getState().setCanvasBg('white');
    });
    expect(vi.mocked(curvesCtx.clearRect).mock.calls.length).toBeGreaterThan(afterLight.curves);
    expect(vi.mocked(levelsCtx.clearRect).mock.calls.length).toBeGreaterThan(afterLight.levels);
    expect(vi.mocked(histCtx.clearRect).mock.calls.length).toBeGreaterThan(afterLight.hist);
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

  it('SelectionOverlay がテーマ切替で色を再解決して再描画する', async () => {
    const ctx = makeFake2dContext();
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(ctx);
    render(
      <div>
        <SelectionOverlay />
      </div>,
    );
    const resolveBefore = audioMocks.resolveSelectionColors.mock.calls.length;
    const drawBefore = audioMocks.drawSelectionOverlay.mock.calls.length;
    expect(resolveBefore).toBeGreaterThanOrEqual(1);
    expect(drawBefore).toBeGreaterThanOrEqual(1);

    await act(async () => {
      await useThemeStore.getState().setTheme('light', { persist: async () => undefined });
    });
    expect(audioMocks.resolveSelectionColors.mock.calls.length).toBeGreaterThan(resolveBefore);
    expect(audioMocks.drawSelectionOverlay.mock.calls.length).toBeGreaterThan(drawBefore);
  });

  it('WaveStage / SpectrumStage / SpectrogramStage がテーマ切替で色を再解決して再描画要求を出す', async () => {
    useEditorStore.setState({
      phase: 'open',
      openId: 2,
      kind: 'audio',
      session: 'sess-audio',
      source: {
        kind: 'audio',
        width: 0,
        height: 0,
        frames: null,
        format: 'f32',
        audio: {
          rate: 48_000,
          channels: 2,
          frames: 480_000,
          bits: 16,
          float: false,
          loop: null,
          decoder: 'wav',
          lazy: false,
        },
      },
      doc: { order: [], nodes: {}, outputs: [] },
    });

    const waveView = render(<WaveStage />);
    const waveInvBefore = audioMocks.waveCtrl.invalidate.mock.calls.length;
    await act(async () => {
      await useThemeStore.getState().setTheme('light', { persist: async () => undefined });
    });
    expect(audioMocks.waveCtrl.invalidate.mock.calls.length).toBeGreaterThan(waveInvBefore);
    waveView.unmount();

    const specView = render(<SpectrumStage />);
    const specInvBefore = audioMocks.specCtrl.invalidate.mock.calls.length;
    await act(async () => {
      await useThemeStore.getState().setTheme('dark', { persist: async () => undefined });
    });
    expect(audioMocks.specCtrl.invalidate.mock.calls.length).toBeGreaterThan(specInvBefore);
    specView.unmount();

    const spectroView = render(<SpectrogramStage />);
    const spectroColorsBefore = audioMocks.spectroCtrl.setColors.mock.calls.length;
    await act(async () => {
      await useThemeStore.getState().setTheme('light', { persist: async () => undefined });
    });
    expect(audioMocks.spectroCtrl.setColors.mock.calls.length).toBeGreaterThan(spectroColorsBefore);
    spectroView.unmount();
  });
});
