import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import {
  type EditImageView,
  type EditLayerSummaryDto,
  type EditLayerTreeDto,
  type EditOpenedDto,
  type EditStatusDto,
  type EditStepDto,
  type EditStepResultDto,
  openEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import {
  applyGradientRgba8,
  compositeOverInt8,
  SOFT_BLEND_MODES,
  softBrushRadii,
  unpackFixedPoints,
} from '../../../lib/paint';
import { useNoticeStore } from '../../../stores/noticeStore';
import { handleEditorKey, handleEditorKeyUp } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { closeEditor, type EditorAdapterContext } from '../editorStore';
import { BrushCursorOverlay } from './BrushCursorOverlay';
import { canvasBlendOp, drawScene } from './drawScene';
import { EditorCanvas } from './EditorCanvas';
import { GradientOverlay as GradientOverlaySvg } from './GradientOverlay';
import {
  cancelGradientDrag,
  editorController,
  gradientEnd,
  gradientMove,
  gradientStart,
  IMAGE_ADAPTER,
  type ImageStepTag,
  selectLayer,
  selectTool,
  softStrokeMove,
  softStrokeStart,
  strokeCancel,
  strokeEnd,
  useImageStore,
} from './imageStore';
import { ImageToolRail, LONG_PRESS_MS } from './ImageToolRail';
import { GradientOverlay, StrokeOverlay } from './stroke';
import { ToolSettings } from './ToolSettings';
import { adaptiveBrushStep, DEFAULT_TOOLS, useToolStore } from './toolStore';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  closeEdit: vi.fn(async () => undefined),
  listEditFormats: vi.fn(async () => ({ current: 'png', formats: [] })),
  listPendingSaves: vi.fn(async () => []),
  histogramEdit: vi.fn(async () => null),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
  makeImageData: (data: Uint8ClampedArray, w: number, h: number) =>
    ({ data, width: w, height: h }) as unknown as ImageData,
}));

const t = ja.editor;

function makeItem(id: number, overrides: Partial<ItemSummaryDto> = {}): ItemSummaryDto {
  return {
    id,
    hash: `${id.toString(16).padStart(64, '0')}`,
    title: `photo-${id}.png`,
    ext: 'png',
    kind: 'image',
    sizeBytes: 2048,
    width: 200,
    height: 120,
    durationMs: null,
    rating: 0,
    sourceSite: null,
    importedAt: 1700000000,
    capturedAt: null,
    thumbState: 'ready',
    proxyState: 'none',
    lastPlayedAt: null,
    thumbRev: 1,
    analysisState: 'ready',
    alpha: null,
    pixelArt: false,
    pixelArtSetting: null,
    animated: false,
    frameCount: null,
    hasLoop: false,
    ...overrides,
  };
}

function makeLayer(id: number, overrides: Partial<EditLayerSummaryDto> = {}): EditLayerSummaryDto {
  return {
    id,
    kind: 'pixel',
    parent: null,
    chain: { type: 'root' },
    indexInChain: 0,
    clipped: false,
    clippedBase: false,
    depth: 0,
    name: `レイヤー ${id}`,
    locked: false,
    visible: true,
    mode: 'normal',
    opacity: 1,
    offset: { x: 0, y: 0 },
    width: 200,
    height: 120,
    format: 'rgba8',
    opNode: null,
    opName: null,
    maskNode: null,
    hasMask: false,
    resizeNode: null,
    interpolation: null,
    transformNode: null,
    warpNode: null,
    liquifyNode: null,
    paintNode: null,
    fixedInput: null,
    standalone: false,
    ...overrides,
  };
}

function makeTree(
  layers: EditLayerSummaryDto[],
  overrides: Partial<EditLayerTreeDto> = {},
): EditLayerTreeDto {
  return {
    rootInput: { from: 'input', id: 0 },
    rootPaintNode: null,
    rootTransformNode: null,
    rootWarpNode: null,
    rootLiquifyNode: null,
    rootHasAlpha: true,
    rootFormat: 'rgba8',
    canvasWidth: 200,
    canvasHeight: 120,
    layers,
    ...overrides,
  };
}

function makeView(
  layers: EditLayerTreeDto | null,
  overrides: Partial<EditImageView> = {},
): EditImageView {
  return {
    type: 'image',
    rev: 1,
    level: 0,
    fallback: null,
    fullWidth: 200,
    fullHeight: 120,
    width: 200,
    height: 120,
    frames: [{ index: 0, x: 0, y: 0, w: 200, h: 120, durationMs: null }],
    format: 'rgba8',
    colorSpace: 'srgb',
    unmanagedColorProfile: null,
    nodes: [],
    layers,
    spaceReset: false,
    tile: 256,
    changed: { type: 'all' },
    metaChanged: false,
    warnings: [],
    drawnNodes: 1,
    ms: 1,
    ...overrides,
  };
}

function makeStatus(overrides: Partial<EditStatusDto> = {}): EditStatusDto {
  return {
    rev: 1,
    head: 1,
    provisional: false,
    dirty: false,
    canUndo: false,
    canRedo: false,
    saving: null,
    needsReopen: false,
    ...overrides,
  };
}

function makeStepResult(
  layers: EditLayerTreeDto | null,
  viewOverrides: Partial<EditImageView> = {},
  rev = 2,
): EditStepResultDto {
  return {
    status: makeStatus({ rev, head: rev, dirty: rev > 1, canUndo: rev > 1 }),
    doc: {
      base: null,
      order: [],
      nodes: [],
      outputs: [
        {
          id: 0,
          from: { from: 'input', id: 0 },
          format: { type: 'keep' },
          quantize: null,
          expand: { type: 'one' },
        },
      ],
    },
    view: { type: 'shown', view: makeView(layers, { rev, ...viewOverrides }) },
    selection: null,
    created: [],
    rejected: null,
    notices: [],
  };
}

async function openImageEditor(
  options: {
    pixelArt?: boolean;
    format?: string;
    layers?: EditLayerTreeDto | null;
    multiFrame?: boolean;
    viewOverrides?: Partial<EditImageView>;
  } = {},
) {
  const format = options.format ?? 'rgba8';
  const layers = options.layers ?? null;
  const frames = options.multiFrame
    ? [
        { index: 0, x: 0, y: 0, w: 200, h: 120, durationMs: 100 },
        { index: 1, x: 200, y: 0, w: 200, h: 120, durationMs: 100 },
      ]
    : [{ index: 0, x: 0, y: 0, w: 200, h: 120, durationMs: null }];
  const viewOverrides: Partial<EditImageView> = { format, frames, ...options.viewOverrides };
  const initialResult = makeStepResult(layers, viewOverrides, 1);
  const item = makeItem(1, { pixelArt: options.pixelArt ?? false });
  const opened: EditOpenedDto = {
    session: '0123456789abcdef',
    itemId: item.id,
    baseVersion: 0,
    source: {
      kind: options.multiFrame ? 'frames' : 'image',
      width: 200,
      height: 120,
      frames: frames.length,
      format,
      audio: null,
    },
    originalFormat: 'png',
    pixelArt: options.pixelArt ?? false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: initialResult,
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
  vi.mocked(openEdit).mockResolvedValue(opened);
  vi.mocked(viewEdit).mockResolvedValue(initialResult);
  vi.mocked(stepEdit).mockResolvedValue(makeStepResult(layers, viewOverrides, 2));
  await act(async () => {
    await openEditor(item);
  });
  editorController()?.resize(800, 600, 1);
  return item;
}

function press(key: string, init: KeyboardEventInit = {}): boolean {
  const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  return handleEditorKey(e);
}

beforeEach(() => {
  vi.clearAllMocks();
  useToolStore.setState({ ...DEFAULT_TOOLS });
  useNoticeStore.getState().clear();
});

afterEach(async () => {
  vi.useRealTimers();
  await closeEditor();
});

// ===== 1. 左端縦ツールレール 12 枠・7 組・形式別無効化・自動既定切替 =====

describe('M23 段 5：左端縦ガラスツールレール 12 枠・7 組ポップオーバー・自動既定切替', () => {
  it('12 枠＋区切り線 2 本＋7 組ポップオーバー（修正ブラシは 質感／明暗・彩度 の 2 群区切り）を備え、装飾 SVG はすべて aria-hidden', async () => {
    await openImageEditor();
    const { container } = render(<ImageToolRail />);
    const rail = container.querySelector('[data-editor-rail]')!;
    expect(rail.querySelectorAll('button')).toHaveLength(12);
    expect(rail.querySelectorAll('[role="separator"]')).toHaveLength(2);
    const groups = rail.querySelectorAll<HTMLButtonElement>('[data-tool-group]');
    expect(groups).toHaveLength(9);
    for (const svg of rail.querySelectorAll('svg')) {
      expect(svg).toHaveAttribute('aria-hidden', 'true');
    }

    // 修正ブラシ組を右クリック展開 → 質感 3 種＋区切り線＋明暗・彩度 3 種（計 6 種）
    const retouchBtn = rail.querySelector<HTMLButtonElement>('[data-tool-group="retouch"]')!;
    fireEvent.contextMenu(retouchBtn);
    const menu = screen.getByRole('menu', { name: t.toolGroups.retouch });
    expect(within(menu).getByText(t.retouchSections.texture)).toBeInTheDocument();
    expect(within(menu).getByText(t.retouchSections.tone)).toBeInTheDocument();
    expect(within(menu).getByRole('separator')).toBeInTheDocument();
    const items = within(menu).getAllByRole('menuitemradio');
    expect(items).toHaveLength(6);

    // 覆い焼きを選んで記憶される
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: /覆い焼き/ }));
    expect(useToolStore.getState().tool).toBe('dodge');
    expect(useToolStore.getState().toolGroups.retouch).toBe('dodge');
    expect(screen.queryByRole('menu', { name: t.toolGroups.retouch })).toBeNull();
  });

  it('ブラシ組は長押し 320ms・キーボード（Space / ArrowDown / Home / End / Escape）で操作できフォーカス復帰する', async () => {
    vi.useFakeTimers();
    await openImageEditor();
    render(<ImageToolRail />);
    const brushBtn = document.querySelector<HTMLButtonElement>('[data-tool-group="brush"]')!;

    // 長押し 320ms で展開
    fireEvent.pointerDown(brushBtn, { button: 0, pointerId: 1 });
    act(() => {
      vi.advanceTimersByTime(LONG_PRESS_MS);
    });
    expect(screen.getByRole('menu', { name: t.toolGroups.brush })).toBeInTheDocument();
    fireEvent.pointerUp(brushBtn, { pointerId: 1 });
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('menu', { name: t.toolGroups.brush })).toBeNull();
    expect(document.activeElement).toBe(brushBtn);

    // キーボード ArrowRight で開いて ArrowDown → Home → End → ArrowLeft で復帰
    fireEvent.keyDown(brushBtn, { key: 'ArrowRight' });
    const menu = screen.getByRole('menu', { name: t.toolGroups.brush });
    const items = within(menu).getAllByRole('menuitemradio');
    expect(items).toHaveLength(2);
    expect(document.activeElement).toBe(items[0]);
    fireEvent.keyDown(menu, { key: 'End' });
    expect(document.activeElement).toBe(items[1]);
    fireEvent.keyDown(menu, { key: 'Home' });
    expect(document.activeElement).toBe(items[0]);
    fireEvent.keyDown(window, { key: 'ArrowLeft' });
    expect(screen.queryByRole('menu', { name: t.toolGroups.brush })).toBeNull();
    expect(document.activeElement).toBe(brushBtn);
  });

  it('開く時の自動既定：通常写真は柔らかい筆、ドット絵および Indexed8 はペン（ドット絵）', async () => {
    await openImageEditor({ pixelArt: false, format: 'rgba8' });
    expect(useToolStore.getState().tool).toBe('softBrush');
    await closeEditor();

    await openImageEditor({ pixelArt: true, format: 'rgba8' });
    expect(useToolStore.getState().tool).toBe('pen');
    await closeEditor();

    await openImageEditor({ pixelArt: false, format: 'indexed8' });
    expect(useToolStore.getState().tool).toBe('pen');
  });

  it('Indexed8・Gray8・不透明背景（rootHasAlpha=false）の無効化と案内・フォールバックが仕様どおり動く', async () => {
    // 1. Indexed8：修復・修正 2 組全体が無効、ブラシ組内の柔らかい筆・塗り組内のグラデーションも無効（キーボード移動は有効項目へ着地）
    await openImageEditor({ format: 'indexed8' });
    const { rerender, unmount } = render(<ImageToolRail />);
    const healBtn = document.querySelector<HTMLButtonElement>('[data-tool-group="healStamp"]')!;
    const retouchBtn = document.querySelector<HTMLButtonElement>('[data-tool-group="retouch"]')!;
    expect(healBtn).toBeDisabled();
    expect(healBtn).toHaveAttribute('title', t.brush.indexedRetouchUnavailable);
    expect(retouchBtn).toBeDisabled();

    const brushBtn = document.querySelector<HTMLButtonElement>('[data-tool-group="brush"]')!;
    fireEvent.keyDown(brushBtn, { key: 'ArrowDown' });
    const brushMenu = screen.getByRole('menu', { name: t.toolGroups.brush });
    const softItem = within(brushMenu).getByRole('menuitemradio', { name: /柔らかい筆/ });
    const penItem = within(brushMenu).getByRole('menuitemradio', { name: /ペン（ドット絵）/ });
    expect(softItem).toBeDisabled();
    expect(softItem).toHaveAttribute('title', t.brush.indexedSoftBrushUnavailable);
    expect(document.activeElement).toBe(penItem);
    fireEvent.keyDown(window, { key: 'Escape' });

    const fillBtn = document.querySelector<HTMLButtonElement>('[data-tool-group="paintFill"]')!;
    fireEvent.contextMenu(fillBtn);
    const fillMenu = screen.getByRole('menu', { name: t.toolGroups.paintFill });
    expect(within(fillMenu).getByRole('menuitemradio', { name: /グラデーション/ })).toBeDisabled();
    unmount();
    await closeEditor();

    // 2. Gray8：スポンジのみ無効
    await openImageEditor({ format: 'gray8' });
    const { unmount: unmountGray } = render(<ImageToolRail />);
    fireEvent.contextMenu(
      document.querySelector<HTMLButtonElement>('[data-tool-group="retouch"]')!,
    );
    const grayMenu = screen.getByRole('menu', { name: t.toolGroups.retouch });
    const spongeItem = within(grayMenu).getByRole('menuitemradio', { name: /スポンジ/ });
    expect(spongeItem).toBeDisabled();
    expect(spongeItem).toHaveAttribute('title', t.brush.graySpongeUnavailable);
    unmountGray();
    await closeEditor();

    // 3. レイヤー文書の不透明背景（rootHasAlpha: false）：背景選択中は消しゴム無効、透明画素レイヤーでは有効、背景へ戻すと自動退避
    const px = makeLayer(10, { kind: 'pixel' });
    const tree = makeTree([px], { rootHasAlpha: false });
    await openImageEditor({ format: 'rgb8', layers: tree });
    selectLayer(null);
    const { rerender: rerenderOpaque } = render(<ImageToolRail />);
    const eraserBtn = screen.getByRole('button', { name: t.withKey(t.toolNames.eraser, 'E') });
    expect(eraserBtn).toBeDisabled();
    expect(eraserBtn).toHaveAttribute('title', t.brush.opaqueBackgroundEraserUnavailable);

    // 画素レイヤー選択で消しゴム有効化 → 選択できる
    act(() => selectLayer(10));
    rerenderOpaque(<ImageToolRail />);
    expect(eraserBtn).toBeEnabled();
    act(() => selectTool('eraser'));
    expect(useToolStore.getState().tool).toBe('eraser');

    // 不透明背景へ戻すと消しゴムから柔らかい筆へ自動フォールバック
    act(() => selectLayer(null));
    expect(useToolStore.getState().tool).toBe('softBrush');
    void rerender;
  });
});

// ===== 2. `[`/`]`・`⇧[`/`⇧]` 厳密 3 分岐と `⌥` スポイト =====

describe('M23 段 5：[ / ]・⇧[ / ⇧] 厳密 3 分岐と ⌥ 一時スポイト', () => {
  it('adaptiveBrushStep は 5 帯域（1..10:±1, 10..30:±2, 30..100:±5, 100..250:±10, 250..512:±25）で 1..512 クランプする', () => {
    expect(adaptiveBrushStep(1, -1)).toBe(1);
    expect(adaptiveBrushStep(9, 1)).toBe(10);
    expect(adaptiveBrushStep(10, 1)).toBe(12);
    expect(adaptiveBrushStep(10, -1)).toBe(9);
    expect(adaptiveBrushStep(30, 1)).toBe(35);
    expect(adaptiveBrushStep(30, -1)).toBe(28);
    expect(adaptiveBrushStep(100, 1)).toBe(110);
    expect(adaptiveBrushStep(100, -1)).toBe(95);
    expect(adaptiveBrushStep(250, 1)).toBe(275);
    expect(adaptiveBrushStep(250, -1)).toBe(240);
    expect(adaptiveBrushStep(500, 1)).toBe(512);
  });

  it('① M23 柔らかい筆・修正、② ドット絵ペン／ドット消しゴム／筆で選ぶ、③ 非ブラシ道具の 3 分岐を厳守する', async () => {
    await openImageEditor();

    // ① M23 柔らかい筆（JIS Backslash 含む）
    useToolStore.setState({ tool: 'softBrush', softSize: 30, softHardness: 50, size: 4 });
    expect(press(']', { code: 'Backslash' })).toBe(true);
    expect(useToolStore.getState().softSize).toBe(35);
    expect(useToolStore.getState().size).toBe(4);
    expect(press('[', { code: 'BracketRight' })).toBe(true);
    expect(useToolStore.getState().softSize).toBe(30);
    expect(press('}', { shiftKey: true, code: 'Backslash' })).toBe(true);
    expect(useToolStore.getState().softHardness).toBe(60);
    expect(press('{', { shiftKey: true, code: 'BracketRight' })).toBe(true);
    expect(useToolStore.getState().softHardness).toBe(50);

    // ② ドット絵消しゴム（eraser + eraserMode: 'pixel'）は ±1 / ±10、softSize に触れない
    useToolStore.setState({ tool: 'eraser', eraserMode: 'pixel', size: 5, softSize: 30 });
    expect(press(']', { code: 'BracketRight' })).toBe(true);
    expect(useToolStore.getState().size).toBe(6);
    expect(useToolStore.getState().softSize).toBe(30);
    expect(press('}', { shiftKey: true, code: 'BracketRight' })).toBe(true);
    expect(useToolStore.getState().size).toBe(16);

    // ③ 非ブラシ道具（move / hand / fill / gradient / eyedropper）は消費しつつ全パラメータ無変更
    for (const nonBrush of [
      'move',
      'hand',
      'fill',
      'gradient',
      'eyedropper',
      'selectRect',
    ] as const) {
      useToolStore.setState({
        tool: nonBrush,
        softSize: 32,
        softHardness: 75,
        size: 7,
        selectBrushSize: 12,
      });
      expect(press(']', { code: 'BracketRight' })).toBe(true);
      expect(press('{', { shiftKey: true, code: 'BracketLeft' })).toBe(true);
      const st = useToolStore.getState();
      expect(st.softSize).toBe(32);
      expect(st.softHardness).toBe(75);
      expect(st.size).toBe(7);
      expect(st.selectBrushSize).toBe(12);
    }

    // ⌥ 一時スポイト：柔らかい筆・グラデーションは効き、修復ブラシ・コピースタンプ・指先では効かない
    useToolStore.setState({ tool: 'softBrush' });
    press('Alt', { altKey: true });
    expect(useImageStore.getState().temporary).toBe('eyedropper');
    handleEditorKeyUp(new KeyboardEvent('keyup', { key: 'Alt' }));
    expect(useImageStore.getState().temporary).toBeNull();

    useToolStore.setState({ tool: 'cloneStamp' });
    press('Alt', { altKey: true });
    expect(useImageStore.getState().temporary).toBeNull();
  });
});

// ===== 3. 実寸ブラシ輪郭カーソル（BrushCursorOverlay） =====

describe('M23 段 5：実寸ブラシ輪郭カーソル（BrushCursorOverlay）', () => {
  it('円／四角の 2 重輪郭、hardness < 100 時の内側核 R_in 破線、6px 未満クロスヘア、比較／パン時非表示が動く', async () => {
    await openImageEditor();
    const ctrl = editorController()!;
    ctrl.setZoom(2);

    // 円・size=20・zoom=2 → 直径 40px、hardness=50 → 内側核 R_in 破線あり
    useToolStore.setState({
      tool: 'softBrush',
      softShape: 'circle',
      softSize: 20,
      softHardness: 50,
    });
    const { container, rerender } = render(
      <BrushCursorOverlay pointer={{ x: 100, y: 80 }} panning={false} />,
    );
    const svg = container.querySelector('[data-brush-cursor="ring"]')!;
    expect(svg).toHaveAttribute('data-brush-shape', 'circle');
    expect(svg).toHaveAttribute('data-brush-diameter', '40.0');
    const core = svg.querySelector('[data-brush-core="true"]');
    expect(core).not.toBeNull();
    const expectedRIn =
      (softBrushRadii({ shape: 'circle', size: 20, hardness: 50, spacing: 25 }).rIn / 256) * 2;
    const coreCircle = core!.querySelector('circle')!;
    expect(Number(coreCircle.getAttribute('r'))).toBeCloseTo(expectedRIn, 4);

    // 四角・hardness=100 → 四角輪郭のみ、内側核なし
    act(() => {
      useToolStore.setState({ softShape: 'square', softHardness: 100 });
    });
    rerender(<BrushCursorOverlay pointer={{ x: 100, y: 80 }} panning={false} />);
    const sqSvg = container.querySelector('[data-brush-cursor="ring"]')!;
    expect(sqSvg).toHaveAttribute('data-brush-shape', 'square');
    expect(sqSvg.querySelector('rect')).not.toBeNull();
    expect(sqSvg.querySelector('[data-brush-core="true"]')).toBeNull();

    // size=2・zoom=2 → 直径 4px (< 6px) → クロスヘアへフォールバック
    act(() => {
      useToolStore.setState({ softSize: 2 });
    });
    rerender(<BrushCursorOverlay pointer={{ x: 100, y: 80 }} panning={false} />);
    expect(container.querySelector('[data-brush-cursor="crosshair"]')).not.toBeNull();

    // パン中・比較ホールド中・ポインタ離脱時は非表示
    rerender(<BrushCursorOverlay pointer={{ x: 100, y: 80 }} panning={true} />);
    expect(container.firstChild).toBeNull();
    rerender(<BrushCursorOverlay pointer={null} panning={false} />);
    expect(container.firstChild).toBeNull();
    act(() => {
      useImageStore.setState({
        compare: { mode: 'original', node: null, source: 'key', opName: null },
      });
    });
    rerender(<BrushCursorOverlay pointer={{ x: 100, y: 80 }} panning={false} />);
    expect(container.firstChild).toBeNull();
  });
});

// ===== 4. 柔らかい筆・グラデーションのコミット・キャンセル・drawScene カスタム合成 =====

describe('M23 段 5：柔らかい筆・グラデーション送信／キャンセルと drawScene 15 合成・非二重シフト', () => {
  it('柔らかい筆は EditPaintTargetDto 付きで PaintAction::SoftStroke を確定し、Esc で 0 汚染キャンセルする', async () => {
    const imgLayer = makeLayer(25, { kind: 'image', width: 200, height: 120 });
    const tree = makeTree([imgLayer]);
    await openImageEditor({ layers: tree });
    selectLayer(25);
    selectTool('softBrush');
    useToolStore.setState({
      color: { rgba: [200, 100, 50, 255], index: null },
      softSize: 16,
      softHardness: 60,
      softFlow: 80,
      softOpacity: 90,
      softBlend: 'multiply',
      softStabilizer: 0,
    });

    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    expect(softStrokeStart([10 * 256, 20 * 256], false)).toBe(true);
    expect(useImageStore.getState().drawing).toBe(true);
    softStrokeMove([[30 * 256, 40 * 256]]);
    strokeEnd();
    await act(async () => {
      await Promise.resolve();
    });
    expect(useImageStore.getState().drawing).toBe(false);
    expect(stepEdit).toHaveBeenCalledTimes(1);
    const step = (vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[])[0]!;
    expect(step.type).toBe('paint');
    if (step.type === 'paint') {
      expect(step.target).toEqual({ type: 'layer', node: 25 });
      const act0 = step.actions[0] as { type: string; blend: string; points: string };
      expect(act0.type).toBe('softStroke');
      expect(act0.blend).toBe('multiply');
      expect(unpackFixedPoints(act0.points)).toEqual([
        [10 * 256, 20 * 256],
        [30 * 256, 40 * 256],
      ]);
    }

    // ドラッグ中に Escape → 0 汚染キャンセル
    vi.mocked(stepEdit).mockReset();
    expect(softStrokeStart([15 * 256, 15 * 256], false)).toBe(true);
    expect(press('Escape')).toBe(true);
    expect(useImageStore.getState().drawing).toBe(false);
    strokeEnd();
    expect(stepEdit).not.toHaveBeenCalled();
  });

  it('グラデーションはドラッグ中 GradientOverlay 表示・⇧ 45° スナップ・pointerup 確定、0 長・Esc・道具切替で安全キャンセル', async () => {
    const tree = makeTree([makeLayer(10)]);
    await openImageEditor({ layers: tree });
    selectLayer(null); // 背景ターゲット
    selectTool('gradient');
    useToolStore.setState({
      gradientKind: 'radial',
      gradientOpacity: 85,
      gradientBlend: 'linearBurn',
      gradientDither: true,
    });

    const { container } = render(<GradientOverlaySvg />);
    expect(container.firstChild).toBeNull();

    // ドラッグ開始＋⇧ 45° スナップ移動
    act(() => {
      expect(gradientStart([20 * 256, 30 * 256])).toBe(true);
      gradientMove([60 * 256, 34 * 256], true);
    });
    expect(container.querySelector('[data-gradient-overlay="radial"]')).not.toBeNull();

    // 確定送信（target: { type: 'background' }）
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    act(() => {
      gradientEnd();
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(useImageStore.getState().gradientDraft).toBeNull();
    expect(stepEdit).toHaveBeenCalledTimes(1);
    const step = (vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[])[0]!;
    expect(step.type).toBe('paint');
    if (step.type === 'paint') {
      expect(step.target).toEqual({ type: 'background' });
      const act0 = step.actions[0] as {
        type: string;
        kind: string;
        start: { x: number; y: number };
        end: { x: number; y: number };
        blend: string;
      };
      expect(act0.type).toBe('gradient');
      expect(act0.kind).toBe('radial');
      expect(act0.blend).toBe('linearBurn');
      expect(act0.end.y).toBe(act0.start.y); // 0° に水平スナップされた
    }

    // 0 長クリックは送信しない
    vi.mocked(stepEdit).mockReset();
    act(() => {
      expect(gradientStart([20 * 256, 20 * 256])).toBe(true);
      gradientEnd();
    });
    expect(stepEdit).not.toHaveBeenCalled();

    // Escape でキャンセル（0 汚染）
    act(() => {
      expect(gradientStart([20 * 256, 20 * 256])).toBe(true);
      gradientMove([40 * 256, 40 * 256], false);
    });
    expect(press('Escape')).toBe(true);
    expect(useImageStore.getState().gradientDraft).toBeNull();
    expect(stepEdit).not.toHaveBeenCalled();

    // 道具切替でもキャンセル
    act(() => {
      expect(gradientStart([20 * 256, 20 * 256])).toBe(true);
      selectTool('hand');
    });
    expect(useImageStore.getState().gradientDraft).toBeNull();
    expect(cancelGradientDrag()).toBe(false);
    expect(strokeCancel()).toBe(false);
  });

  it('drawScene：15 合成モードの Canvas2D 分岐・4 カスタム合成モード（linearBurn 等）およびオフセット付きグラデーション非二重シフトを検証', () => {
    // 11 種ネイティブ・4 種 null（compositeOverInt8 経路）
    expect(SOFT_BLEND_MODES).toHaveLength(15);
    const customModes = SOFT_BLEND_MODES.filter((m) => canvasBlendOp(m) === null);
    expect(customModes).toEqual(['linearBurn', 'linearDodge', 'subtract', 'divide']);
    expect(canvasBlendOp('multiply')).toBe('multiply');
    expect(canvasBlendOp('hardLight')).toBe('hard-light');

    // オフセット vis = { x: 10, y: 20, w: 4, h: 2 } のグラデーション生成が二重シフトせず applyGradientRgba8 と完全一致する
    const origCreate = document.createElement.bind(document);
    let capturedGradData: Uint8ClampedArray | null = null;
    const createSpy = vi.spyOn(document, 'createElement').mockImplementation((tag: string) => {
      const el = origCreate(tag);
      if (tag === 'canvas') {
        const fakeCtx = {
          putImageData: (img: ImageData) => {
            capturedGradData = new Uint8ClampedArray(img.data);
          },
          setTransform: vi.fn(),
          clearRect: vi.fn(),
          drawImage: vi.fn(),
          getImageData: () => ({ data: new Uint8ClampedArray(32), width: 4, height: 2 }),
        } as unknown as CanvasRenderingContext2D;
        (el as HTMLCanvasElement).getContext = vi.fn(() => fakeCtx) as never;
      }
      return el;
    });
    try {
      const stops = [
        { pos: 0, color: [255, 0, 0, 255] as const },
        { pos: 65_535, color: [0, 0, 255, 255] as const },
      ];
      const go = new GradientOverlay({
        kind: 'linear',
        start: [10 * 256, 20 * 256],
        end: [14 * 256, 20 * 256],
        stops,
        opacity: 100,
        blend: 'normal',
        dither: false,
        frame: 0,
        bounds: { x: 0, y: 0, w: 40, h: 40 },
      });
      const mainCanvas = origCreate('canvas');
      mainCanvas.width = 40;
      mainCanvas.height = 40;
      const mainCtx = {
        setTransform: vi.fn(),
        clearRect: vi.fn(),
        save: vi.fn(),
        restore: vi.fn(),
        beginPath: vi.fn(),
        rect: vi.fn(),
        clip: vi.fn(),
        drawImage: vi.fn(),
        globalCompositeOperation: 'source-over',
        imageSmoothingEnabled: false,
      } as unknown as CanvasRenderingContext2D;
      mainCanvas.getContext = vi.fn(() => mainCtx) as never;

      drawScene(
        { canvas: mainCanvas, checker: null },
        {
          width: 40,
          height: 40,
          colorSpace: 'srgb',
          clip: { x: 0, y: 0, w: 40, h: 40 },
          tiles: [],
          checker: null,
          overlays: [
            {
              kind: 'gradient',
              overlay: go,
              vis: { x: 10, y: 20, w: 4, h: 2 },
              dx: 10,
              dy: 20,
              dw: 4,
              dh: 2,
              smoothing: false,
            },
          ],
        },
      );
      const expected = new Uint8ClampedArray(4 * 2 * 4);
      applyGradientRgba8(expected, 4, 2, {
        kind: 'linear',
        start: [10 * 256, 20 * 256],
        end: [14 * 256, 20 * 256],
        stops,
        opacity: 100,
        blend: 'normal',
        dither: false,
        offset: [10, 20],
      });
      expect(capturedGradData).not.toBeNull();
      expect([...capturedGradData!]).toEqual([...expected]);

      // カスタム合成（subtract）が compositeOverInt8 の結果を putImageData へ書き戻す
      const dstBuf = new Uint8ClampedArray([200, 150, 100, 255]);
      const srcBuf = new Uint8ClampedArray([50, 60, 70, 255]);
      let written: Uint8ClampedArray | null = null;
      const subCanvas = origCreate('canvas');
      subCanvas.width = 1;
      subCanvas.height = 1;
      const subCtx = {
        setTransform: vi.fn(),
        clearRect: vi.fn(),
        save: vi.fn(),
        restore: vi.fn(),
        beginPath: vi.fn(),
        rect: vi.fn(),
        clip: vi.fn(),
        drawImage: vi.fn(),
        getImageData: () => ({ data: new Uint8ClampedArray(dstBuf), width: 1, height: 1 }),
        putImageData: (img: ImageData) => {
          written = new Uint8ClampedArray(img.data);
        },
        globalCompositeOperation: 'source-over',
        imageSmoothingEnabled: false,
      } as unknown as CanvasRenderingContext2D;
      subCanvas.getContext = vi.fn(() => subCtx) as never;
      createSpy.mockImplementation((tag: string) => {
        const el = origCreate(tag);
        if (tag === 'canvas') {
          const sCtx = {
            setTransform: vi.fn(),
            clearRect: vi.fn(),
            drawImage: vi.fn(),
            putImageData: vi.fn(),
            getImageData: () => ({ data: new Uint8ClampedArray(srcBuf), width: 1, height: 1 }),
          } as unknown as CanvasRenderingContext2D;
          (el as HTMLCanvasElement).getContext = vi.fn(() => sCtx) as never;
        }
        return el;
      });
      const so = new StrokeOverlay(
        0,
        { x: 0, y: 0, w: 1, h: 1 },
        'over',
        [50, 60, 70, 255],
        'subtract',
      );
      so.plot(0, 0);
      drawScene(
        { canvas: subCanvas, checker: null },
        {
          width: 1,
          height: 1,
          colorSpace: 'srgb',
          clip: { x: 0, y: 0, w: 1, h: 1 },
          tiles: [],
          checker: null,
          overlays: [
            {
              kind: 'stroke',
              mode: 'over',
              softBlend: 'subtract',
              smoothing: false,
              chunks: [{ chunk: so.chunks.get('0,0')!, dx: 0, dy: 0, dw: 1, dh: 1 }],
            },
          ],
        },
      );
      expect(written).not.toBeNull();
      expect([...written!]).toEqual([
        ...compositeOverInt8('subtract', [200, 150, 100, 255], [50, 60, 70], 255),
      ]);
    } finally {
      createSpy.mockRestore();
    }
  });
});

// ===== 5. 下部カプセル・［詳細 ▾］・グラデーションストップ編集ポップオーバー =====

describe('M23 段 5：下部カプセル・［詳細 ▾］ポップオーバー・GradientStopPopover', () => {
  it('柔らかい筆・消しゴム（柔らかい／ドット）・修復／修正・グラデーションのカプセルと［詳細 ▾］ポップオーバーが動く', async () => {
    await openImageEditor();
    const { rerender } = render(<ToolSettings />);

    // 柔らかい筆：既定値（docs/editing.md §23.2：24 / 80 / 15）と大きさ・硬さ・不透明度・［詳細 ▾］
    expect(screen.getByRole('spinbutton', { name: t.brush.size })).toHaveValue(24);
    expect(screen.getByRole('spinbutton', { name: t.brush.hardness })).toHaveValue(80);
    expect(screen.getByRole('spinbutton', { name: t.brush.opacity })).toHaveValue(100);
    expect(useToolStore.getState().softSpacing).toBe(15);
    const detailBtn = screen.getByRole('button', {
      name: t.brush.detailTitle(t.toolNames.softBrush),
    });
    fireEvent.click(detailBtn);
    const dialog = screen.getByRole('dialog', { name: t.brush.detailTitle(t.toolNames.softBrush) });
    // ポップオーバー開中はエディタショートカット（Backspace / 矢印 / B / E / \）を全遮断
    expect(press('Backspace')).toBe(false);
    expect(press('ArrowDown')).toBe(false);
    expect(press('b')).toBe(false);
    expect(press('e')).toBe(false);
    expect(press('\\')).toBe(false);
    // 内部 NumberInput 編集中の Escape は入力取消のみでポップオーバーを閉じない
    const spacingInput = within(dialog).getByRole('spinbutton', { name: t.brush.spacing });
    fireEvent.change(spacingInput, { target: { value: '99' } });
    fireEvent.keyDown(spacingInput, { key: 'Escape' });
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    const blendSel = within(dialog).getByLabelText(t.brush.blendModeDetail) as HTMLSelectElement;
    expect(blendSel.options).toHaveLength(15);
    fireEvent.change(blendSel, { target: { value: 'divide' } });
    expect(useToolStore.getState().softBlend).toBe('divide');
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(document.activeElement).toBe(detailBtn);

    // 消しゴム（柔らかい）：主バーに硬さはなく［詳細 ▾］側にあり、［ドット］切替時も副設定（形・ピクセルパーフェクト）は［詳細 ▾］へ収まる（M5a）
    act(() => useToolStore.setState({ tool: 'eraser', eraserMode: 'soft' }));
    rerender(<ToolSettings />);
    expect(screen.queryByRole('spinbutton', { name: t.brush.hardness })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: t.brush.detailTitle(t.toolNames.eraser) }));
    expect(screen.getByRole('spinbutton', { name: t.brush.hardness })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.click(screen.getByRole('button', { name: t.brush.eraserPixel }));
    expect(useToolStore.getState().eraserMode).toBe('pixel');
    expect(screen.queryByText(t.pixelPerfect)).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: t.brush.detailTitle(t.toolNames.eraser) }));
    expect(screen.getByRole('switch', { name: t.pixelPerfect })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'Escape' });

    // 修復ブラシはコピー元案内、覆い焼きは範囲 select、スポンジはモード select を出す
    act(() => useToolStore.setState({ tool: 'healBrush' }));
    rerender(<ToolSettings />);
    expect(screen.getByText(t.brush.sourceHint)).toBeInTheDocument();

    act(() => useToolStore.setState({ tool: 'dodge' }));
    rerender(<ToolSettings />);
    const rangeSel = screen.getByLabelText(t.brush.retouchRange) as HTMLSelectElement;
    fireEvent.change(rangeSel, { target: { value: 'highlights' } });
    expect(useToolStore.getState().dodgeBurnRange).toBe('highlights');

    act(() => useToolStore.setState({ tool: 'sponge' }));
    rerender(<ToolSettings />);
    const modeSel = screen.getByLabelText(t.brush.spongeMode) as HTMLSelectElement;
    fireEvent.change(modeSel, { target: { value: 'desaturate' } });
    expect(useToolStore.getState().spongeMode).toBe('desaturate');
  });

  it('GradientStopPopover：ストップ追加・安定 DOM ピン横ドラッグ・リスナ解放・削除下限 2・反転・3 プリセット・Esc フォーカス復帰', async () => {
    await openImageEditor();
    useToolStore.setState({
      tool: 'gradient',
      color: { rgba: [255, 122, 69, 255], index: null },
      gradientStops: [
        { pos: 0, color: [255, 122, 69, 255] },
        { pos: 65_535, color: [255, 122, 69, 0] },
      ],
    });
    render(<ToolSettings />);

    // 種類切替＋［詳細 ▾］ディザトグル
    fireEvent.click(screen.getByRole('button', { name: t.brush.gradientKinds.angular }));
    expect(useToolStore.getState().gradientKind).toBe('angular');
    fireEvent.click(
      screen.getByRole('button', { name: t.brush.detailTitle(t.toolNames.gradient) }),
    );
    const ditherSw = screen.getByRole('switch', { name: t.brush.gradientDither });
    expect(ditherSw).toBeChecked();
    fireEvent.click(ditherSw);
    expect(useToolStore.getState().gradientDither).toBe(false);
    fireEvent.keyDown(window, { key: 'Escape' });

    // ストップ編集ポップオーバーを開く
    const barTrigger = screen.getByRole('button', { name: t.brush.gradientBarLabel });
    fireEvent.click(barTrigger);
    const pop = screen.getByRole('dialog', { name: t.brush.gradientPopoverTitle('2') });
    const delBtn = within(pop).getByRole('button', { name: t.brush.gradientDeleteStop });
    expect(delBtn).toBeDisabled();

    // 帯クリックで中央付近にストップ追加（2 → 3 点）
    const addBar = within(pop).getByRole('button', { name: t.brush.gradientAddBarLabel });
    addBar.getBoundingClientRect = () =>
      ({
        left: 0,
        top: 0,
        width: 200,
        height: 26,
        right: 200,
        bottom: 26,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }) as DOMRect;
    fireEvent.click(addBar, { clientX: 100, detail: 1 });
    expect(useToolStore.getState().gradientStops).toHaveLength(3);
    expect(delBtn).toBeEnabled();

    // ピン横ドラッグ中に DOM 要素が再構築されず、pointercancel / blur で window リスナが完全解除される
    const addSpy = vi.spyOn(window, 'addEventListener');
    const remSpy = vi.spyOn(window, 'removeEventListener');
    const pinsBefore = pop.querySelectorAll<HTMLButtonElement>('[data-stop-id]');
    const midPin = pinsBefore[2]!;
    fireEvent.pointerDown(midPin, { button: 0, clientX: 100 });
    fireEvent.pointerMove(window, { clientX: 150 });
    // 同じ DOM ノードのまま移動している（ドラッグ途中で破棄されない）
    expect(pop.querySelector(`[data-stop-id="${midPin.dataset.stopId}"]`)).toBe(midPin);
    expect(useToolStore.getState().gradientStops.some((s) => Math.abs(s.pos - 49_151) <= 2)).toBe(
      true,
    );
    fireEvent.pointerCancel(window);
    const addedMoves = addSpy.mock.calls.filter((c) => c[0] === 'pointermove').length;
    const removedMoves = remSpy.mock.calls.filter((c) => c[0] === 'pointermove').length;
    expect(removedMoves).toBeGreaterThanOrEqual(addedMoves);

    // 色入力・不透明度変更でも input DOM が維持される
    const colorInput = within(pop).getByLabelText(t.brush.gradientStopColor) as HTMLInputElement;
    fireEvent.change(colorInput, { target: { value: '#112233' } });
    expect(within(pop).getByLabelText(t.brush.gradientStopColor)).toBe(colorInput);
    expect(
      useToolStore
        .getState()
        .gradientStops.some(
          (s) => s.color[0] === 0x11 && s.color[1] === 0x22 && s.color[2] === 0x33,
        ),
    ).toBe(true);

    // 削除（3 → 2 点）
    fireEvent.click(delBtn);
    expect(useToolStore.getState().gradientStops).toHaveLength(2);
    expect(delBtn).toBeDisabled();

    // プリセット 3 種（前景色→透明 / 前景色→白黒 / 虹）＋反転
    fireEvent.click(within(pop).getByRole('button', { name: t.brush.gradientPresets.rainbow }));
    expect(useToolStore.getState().gradientStops).toHaveLength(5);
    fireEvent.click(within(pop).getByRole('button', { name: t.brush.gradientPresets.fgBw }));
    expect(useToolStore.getState().gradientStops).toHaveLength(3);
    expect(useToolStore.getState().gradientStops[0]!.color).toEqual([255, 122, 69, 255]);
    fireEvent.click(within(pop).getByRole('button', { name: t.brush.gradientReverse }));
    expect(useToolStore.getState().gradientStops[0]!.color).toEqual([0, 0, 0, 255]);
    fireEvent.click(within(pop).getByRole('button', { name: t.brush.gradientPresets.fgTrans }));
    expect(useToolStore.getState().gradientStops).toHaveLength(2);
    expect(useToolStore.getState().gradientStops[1]!.color[3]).toBe(0);

    // Escape で閉じてトリガーボタンへフォーカス復帰
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(document.activeElement).toBe(barTrigger);
    addSpy.mockRestore();
    remSpy.mockRestore();
  });

  it('M2 回帰：ctx.push が false を返したとき strokeEnd / gradientEnd は未送信オーバーレイを即座に破棄し最近の色も記録しない', () => {
    const view = makeView(null);
    const fakeCtx: EditorAdapterContext<ImageStepTag> = {
      current: () => true,
      session: () => 'sess-m2',
      requestView: vi.fn(),
      push: vi.fn(() => false),
      send: vi.fn(() => true),
      pushedCount: () => 0,
      syncPending: vi.fn(),
    };
    const item = makeItem(99);
    const adapter = IMAGE_ADAPTER.create(item, fakeCtx);
    try {
      adapter.begin?.();
      adapter.opened({
        session: 'sess-m2',
        itemId: 99,
        baseVersion: 0,
        source: { kind: 'image', width: 200, height: 120, frames: 1, format: 'rgba8', audio: null },
        originalFormat: 'png',
        pixelArt: false,
        draft: { exists: false, fresh: false, opened: false, updatedAt: null },
        result: makeStepResult(null, {}, 1),
        recipe: null,
        layersUnfolded: false,
        layerImportWarnings: [],
      });
      adapter.applyView(view, {
        seq: 1,
        provisional: false,
        viewport: {
          type: 'image',
          frame: 0,
          rect: null,
          scale: 1,
          interacting: false,
          focus: null,
        },
        created: [],
      });
      adapter.settle({ order: [], nodes: {}, outputs: [] });
      editorController()!.resize(800, 600, 1);

      useToolStore.setState({
        tool: 'softBrush',
        color: { rgba: [12, 34, 56, 255], index: null },
        recent: [],
      });
      expect(softStrokeStart([10 * 256, 10 * 256], false)).toBe(true);
      softStrokeMove([[20 * 256, 20 * 256]]);
      strokeEnd();
      expect(fakeCtx.push).toHaveBeenCalledTimes(1);
      expect(editorController()!.overlayCount).toBe(0);
      expect(useToolStore.getState().recent).toEqual([]);

      // グラデーションでも ctx.push === false なら未送信オーバーレイが即座に消える
      useToolStore.setState({ tool: 'gradient' });
      expect(gradientStart([10 * 256, 10 * 256])).toBe(true);
      gradientMove([50 * 256, 10 * 256], false);
      gradientEnd();
      expect(fakeCtx.push).toHaveBeenCalledTimes(2);
      expect(editorController()!.overlayCount).toBe(0);
    } finally {
      adapter.dispose(true);
    }
  });

  it('M3・M4 回帰：レイヤー別画素形式（JPEG rgb8 / Indexed8 / Gray8）による消しゴム・スポンジ・有彩色事前拒否・虹プリセット無効化・E キー通知', async () => {
    const rgbImg = makeLayer(30, { kind: 'image', format: 'rgb8' });
    const idxImg = makeLayer(31, { kind: 'image', format: 'indexed8' });
    const grayImg = makeLayer(32, { kind: 'image', format: 'gray8' });
    const tree = makeTree([rgbImg, idxImg, grayImg], { rootHasAlpha: true, rootFormat: 'rgba8' });
    await openImageEditor({ format: 'rgba8', layers: tree });

    // 1. 不透明 JPEG 画像レイヤー（format: 'rgb8'）選択：消しゴム無効＋E キーで不可通知トースト
    selectLayer(30);
    const { rerender, unmount } = render(<ImageToolRail />);
    const eraserBtn = screen.getByRole('button', { name: t.withKey(t.toolNames.eraser, 'E') });
    expect(eraserBtn).toBeDisabled();
    expect(eraserBtn).toHaveAttribute('title', t.brush.opaqueLayerEraserUnavailable);
    useNoticeStore.getState().clear();
    expect(press('e')).toBe(true);
    expect(useToolStore.getState().tool).not.toBe('eraser');
    expect(useNoticeStore.getState().message).toBe(t.brush.opaqueLayerEraserUnavailable);

    // 2. Indexed8 画像レイヤー選択：柔らかい筆からペンへ自動退避、修復・修正 2 組も無効化
    act(() => selectLayer(31));
    expect(useToolStore.getState().tool).toBe('pen');
    rerender(<ImageToolRail />);
    expect(
      document.querySelector<HTMLButtonElement>('[data-tool-group="healStamp"]'),
    ).toBeDisabled();
    expect(document.querySelector<HTMLButtonElement>('[data-tool-group="retouch"]')).toBeDisabled();

    // 3. Gray8 画像レイヤー選択：スポンジ自動退避、有彩色の柔らかい筆・グラデーションを仮描画開始前に拒否（色は黙って変えない）
    act(() => selectLayer(30));
    act(() => selectTool('sponge'));
    expect(useToolStore.getState().tool).toBe('sponge');
    act(() => selectLayer(32));
    expect(useToolStore.getState().tool).toBe('softBrush');

    useToolStore.setState({
      tool: 'softBrush',
      color: { rgba: [255, 40, 20, 255], index: null },
    });
    useNoticeStore.getState().clear();
    expect(softStrokeStart([10 * 256, 10 * 256], false)).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.brush.grayChromaticColorUnavailable);
    expect(useToolStore.getState().color.rgba).toEqual([255, 40, 20, 255]);
    expect(useImageStore.getState().drawing).toBe(false);

    // 無彩色なら Gray8 画像レイヤーへ柔らかい筆が通る
    useToolStore.setState({ color: { rgba: [120, 120, 120, 255], index: null } });
    expect(softStrokeStart([10 * 256, 10 * 256], false)).toBe(true);
    strokeCancel();

    // Gray8 対象で有彩色ストップを持つグラデーションは仮描画前に拒否、虹プリセットも無効化
    useToolStore.setState({
      tool: 'gradient',
      gradientStops: [
        { pos: 0, color: [255, 0, 0, 255] },
        { pos: 65_535, color: [0, 0, 255, 255] },
      ],
    });
    useNoticeStore.getState().clear();
    expect(gradientStart([10 * 256, 10 * 256])).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.brush.grayChromaticGradientUnavailable);
    expect(useImageStore.getState().gradientDraft).toBeNull();
    unmount();

    render(<ToolSettings />);
    fireEvent.click(screen.getByRole('button', { name: t.brush.gradientBarLabel }));
    const pop = screen.getByRole('dialog');
    const rainbowBtn = within(pop).getByRole('button', { name: t.brush.gradientPresets.rainbow });
    expect(rainbowBtn).toBeDisabled();
    expect(rainbowBtn).toHaveAttribute('title', t.brush.grayChromaticGradientUnavailable);
    fireEvent.keyDown(window, { key: 'Escape' });
  });

  it('M5b・Minor 回帰：狭窓 --capsule-dodge-bottom 動的同期、ハードステップ反転順序、初期ポインタ未進入時のカーソル維持', async () => {
    await openImageEditor();

    // 1. ポインタ未進入（cursorPos === null）では data-cursor="brush" (cursor: none) にせず softBrush (crosshair) を維持
    const { container: canvasBox, unmount: unmountCanvas } = render(<EditorCanvas />);
    const host = canvasBox.querySelector('[data-cursor]')!;
    expect(host).toHaveAttribute('data-cursor', 'softBrush');
    unmountCanvas();

    // 2. 同位置ハードステップの反転で左右順序が正しく鏡像反転される
    useToolStore.setState({
      tool: 'gradient',
      gradientStops: [
        { pos: 0, color: [255, 0, 0, 255] },
        { pos: 32_768, color: [255, 0, 0, 255] },
        { pos: 32_768, color: [0, 0, 255, 255] },
        { pos: 65_535, color: [0, 0, 255, 255] },
      ],
    });
    const { container: stageBox, unmount: unmountStage } = render(
      <div data-editor-stage="">
        <ToolSettings />
      </div>,
    );
    const stageEl = stageBox.querySelector<HTMLElement>('[data-editor-stage]')!;
    const capEl = stageBox.querySelector<HTMLElement>('[data-editor-capsule]')!;
    stageEl.getBoundingClientRect = () =>
      ({
        top: 0,
        left: 0,
        right: 590,
        bottom: 580,
        width: 590,
        height: 580,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }) as DOMRect;
    capEl.getBoundingClientRect = () =>
      ({
        top: 400,
        left: 44,
        right: 546,
        bottom: 526,
        width: 502,
        height: 126,
        x: 44,
        y: 400,
        toJSON: () => ({}),
      }) as DOMRect;
    act(() => {
      window.dispatchEvent(new Event('resize'));
    });
    expect(stageEl.style.getPropertyValue('--capsule-dodge-bottom')).toBe('188px');

    fireEvent.click(screen.getByRole('button', { name: t.brush.gradientBarLabel }));
    const pop = screen.getByRole('dialog');
    // ポップオーバー開中の NumberInput 編集中（範囲外の途中入力 '999'）Escape は入力取消のみでポップオーバーを閉じない
    const posInput = within(pop).getByRole('spinbutton', { name: t.brush.gradientStopPos });
    fireEvent.change(posInput, { target: { value: '999' } });
    fireEvent.keyDown(posInput, { key: 'Escape' });
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(posInput).toHaveValue(0);

    fireEvent.click(within(pop).getByRole('button', { name: t.brush.gradientReverse }));
    const reversed = useToolStore.getState().gradientStops;
    expect(reversed.map((s) => [s.pos, s.color[0], s.color[2]])).toEqual([
      [0, 0, 255],
      [32_767, 0, 255],
      [32_767, 255, 0],
      [65_535, 255, 0],
    ]);
    fireEvent.keyDown(window, { key: 'Escape' });

    unmountStage();
    expect(stageEl.style.getPropertyValue('--capsule-dodge-bottom')).toBe('');
  });
});
