import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import docTokensRaw from '../../../../docs/design/tokens.css?raw';
import { historyMenuState, imageLayerMenuItems, runMenuAction } from '../../../app/appMenu';
import { useMenuStore } from '../../../components/Menu/menuStore';
import { jaApp as jaA } from '../../../i18n/ja/app';
import { editor } from '../../../i18n/ja/editor';
import {
  cancelMlEdit,
  type EditImageView,
  type EditLayerSummaryDto,
  type EditLayerTreeDto,
  type EditNodeDto,
  type EditOpenedDto,
  type EditSelectionDto,
  type EditStatusDto,
  type EditStepResultDto,
  listEditFormats,
  mlRegenerateMaskEdit,
  mlRemoveBackgroundEdit,
  mlSelectEdit,
  openEdit,
  selectionOpEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { markReplayed } from '../../../lib/keys';
import appTokensRaw from '../../../styles/tokens.css?raw';
import { handleEditorKey } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { answerUnsaved, openSaveAs, requestExportPsd, requestSave } from '../editorSave';
import { EditorSheets } from '../EditorSheets';
import {
  canSaveEditor,
  closeEditor,
  editorRedo,
  editorUndo,
  openSavePreset,
  pushEditorSteps,
  removeNode,
  useEditorStore,
} from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import { ImageLayersPanel } from './ImageLayersPanel';
import { ImageOps } from './ImageParts';
import { ImageToolRail } from './ImageToolRail';
import {
  cancelMlOperation,
  dismissStageToast,
  isBlankRootDocument,
  mlMaskOriginLabel,
  openFloatingEditor,
  resolveRemoveBackgroundTarget,
  runMlRegenerateMask,
  runMlRemoveBackground,
  runMlSelect,
  selectLayer,
  selectTool,
  setImageRightTab,
  showStageToast,
  startCompare,
  startCrop,
  startFreeTransform,
  startPerspective,
  stopCompare,
  useImageStore,
} from './imageStore';
import { LayerEditorBody } from './LayerEditorBody';
import { layerMetaSummary } from './layerTree';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, parseSettings, useToolStore } from './toolStore';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  selectionOpEdit: vi.fn(),
  mlSelectEdit: vi.fn(),
  mlRemoveBackgroundEdit: vi.fn(),
  mlRegenerateMaskEdit: vi.fn(),
  cancelMlEdit: vi.fn(async () => true),
  maskViewEdit: vi.fn(async () => ({ type: 'none' })),
  closeEdit: vi.fn(async () => undefined),
  listEditFormats: vi.fn(async () => ({ current: 'png', fallback: null, formats: [] })),
  listPendingSaves: vi.fn(async () => []),
  histogramEdit: vi.fn(async () => null),
}));

vi.mock('../../../ipc/fonts', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/fonts')>()),
  listLibraryFonts: vi.fn(async () => []),
  listSystemFonts: vi.fn(async () => []),
  importSystemFont: vi.fn(),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;

function makeItem(id = 1, w = 800, h = 600): ItemSummaryDto {
  return {
    id,
    hash: id.toString(16).padStart(64, '0'),
    title: `ml-photo-${id}`,
    ext: 'jpg',
    kind: 'image',
    sizeBytes: 8192,
    width: w,
    height: h,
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
  };
}

function makeLayer(id: number, overrides: Partial<EditLayerSummaryDto> = {}): EditLayerSummaryDto {
  return {
    id,
    kind: 'image',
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
    width: 800,
    height: 600,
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
    transformBaseWidth: null,
    transformBaseHeight: null,
    paintNode: null,
    fixedInput: null,
    standalone: false,
    textNode: null,
    shapeNode: null,
    effectsNode: null,
    effectsEnabled: false,
    effectsPad: null,
    textOrigin: null,
    textFontHashes: null,
    shapeOrigin: null,
    hasDownstreamTransform: false,
    mlMaskGenerator: null,
    mlMaskStale: false,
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
    rootHasAlpha: false,
    rootFormat: 'rgba8',
    canvasWidth: 800,
    canvasHeight: 600,
    layers,
    ...overrides,
  };
}

function makeFrames(count: number) {
  return Array.from({ length: count }, (_, index) => ({
    index,
    x: 0,
    y: 0,
    w: 800,
    h: 600,
    durationMs: count > 1 ? 100 : null,
  }));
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
    fullWidth: 800,
    fullHeight: 600,
    width: 800,
    height: 600,
    frames: makeFrames(1),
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
    ms: 3,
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

function makeSelection(overrides: Partial<EditSelectionDto> = {}): EditSelectionDto {
  return {
    active: true,
    provisional: false,
    gen: 1,
    level: 0,
    fullWidth: 800,
    fullHeight: 600,
    width: 800,
    height: 600,
    tile: 256,
    bounds: { x: 100, y: 80, w: 300, h: 420 },
    tiles: [[0, 0]],
    empty: false,
    refine: { morph: 0, feather: 0, invert: false },
    canUndo: true,
    canRedo: false,
    unifiedCanUndo: true,
    unifiedCanRedo: false,
    ...overrides,
  };
}

function makeStepResult(opts: {
  nodes?: EditNodeDto[];
  order?: number[];
  layers?: EditLayerTreeDto | null;
  status?: Partial<EditStatusDto>;
  viewOverrides?: Partial<EditImageView>;
  created?: number[];
  selection?: EditSelectionDto | null;
}): EditStepResultDto {
  const nodes = opts.nodes ?? [];
  const order = opts.order ?? nodes.map((n) => n.id);
  const rev = opts.status?.rev ?? 1;
  return {
    status: makeStatus({ rev, head: rev, ...opts.status }),
    doc: {
      base: null,
      order,
      nodes,
      outputs: [
        {
          id: 0,
          from:
            order.length > 0
              ? { from: 'node', id: order[order.length - 1]! }
              : { from: 'input', id: 0 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    },
    created: opts.created ?? [],
    rejected: null,
    notices: [],
    selection: opts.selection ?? null,
    view: {
      type: 'shown',
      view: makeView(opts.layers ?? null, { rev, ...opts.viewOverrides }),
    },
  };
}

function makeOpened(
  opts: {
    item?: ItemSummaryDto;
    session?: string;
    nodes?: EditNodeDto[];
    layers?: EditLayerTreeDto | null;
    frames?: number;
    status?: Partial<EditStatusDto>;
    selection?: EditSelectionDto | null;
  } = {},
): EditOpenedDto {
  const item = opts.item ?? makeItem();
  const frames = opts.frames ?? 1;
  return {
    session: opts.session ?? 'sess-ml-1',
    itemId: item.id,
    baseVersion: 0,
    source: {
      kind: 'image',
      width: item.width ?? 800,
      height: item.height ?? 600,
      frames,
      format: 'rgba8',
      audio: null,
    },
    originalFormat: 'jpeg',
    pixelArt: false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: makeStepResult({
      nodes: opts.nodes ?? [],
      layers: opts.layers ?? makeTree([]),
      status: opts.status,
      viewOverrides: { frames: makeFrames(frames) },
      selection: opts.selection,
    }),
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
}

function deferred<T>() {
  let resolveFn!: (value: T) => void;
  let rejectFn!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolveFn = res;
    rejectFn = rej;
  });
  return { promise, resolve: resolveFn, reject: rejectFn };
}

function resetTools(): void {
  useToolStore.setState({
    ...DEFAULT_TOOLS,
    selectionGroups: { ...DEFAULT_TOOLS.selectionGroups },
    recent: [...DEFAULT_TOOLS.recent],
  });
}

async function openMlEditor(opts: Parameters<typeof makeOpened>[0] = {}): Promise<void> {
  const opened = makeOpened(opts);
  vi.mocked(openEdit).mockResolvedValueOnce(opened);
  vi.mocked(viewEdit).mockResolvedValue(opened.result);
  await act(async () => {
    await openEditor(opts.item ?? makeItem());
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(cancelMlEdit).mockResolvedValue(true);
  vi.mocked(listEditFormats).mockResolvedValue({ current: 'png', fallback: null, formats: [] });
  resetTools();
  useMenuStore.getState().close();
});

afterEach(async () => {
  dismissStageToast();
  useMenuStore.getState().close();
  await act(async () => {
    await closeEditor();
  });
});

describe('M26 段 4（E93）：左レール 12 枠・フライアウト・⇧W 巡回・toolStore 永続化', () => {
  it('左ツールレールは厳密 12 枠を維持し、色・ブラシ・被写体選択フライアウトに区切り線付きで被写体・人物選択が並ぶ', async () => {
    await openMlEditor();
    render(<ImageToolRail />);

    const rail = document.querySelector('[data-editor-rail]');
    expect(rail).not.toBeNull();
    const slotButtons = within(rail as HTMLElement).getAllByRole('button');
    expect(slotButtons).toHaveLength(12);

    // 5 枠目（色・ブラシ・被写体選択）のフライアウトを右クリックで開く
    const colorBrushBtn = screen.getByRole('button', {
      name: new RegExp(t.toolNames.selectWand),
    });
    fireEvent.contextMenu(colorBrushBtn);

    const flyout = screen.getByRole('menu', { name: t.selection.groups.colorBrush });
    const items = within(flyout).getAllByRole('menuitemradio');
    expect(items).toHaveLength(5);
    expect(within(flyout).getByRole('separator')).toBeInTheDocument();
    expect(items[3]).toHaveTextContent(t.toolNames.selectSubject);
    expect(items[3]).toHaveTextContent(t.toolKeys.selectSubject);
    expect(items[4]).toHaveTextContent(t.toolNames.sam);
    expect(items[4]).toHaveTextContent(t.toolKeys.sam);

    fireEvent.click(items[3]!);
    expect(useToolStore.getState().tool).toBe('selectSubject');
    expect(useToolStore.getState().selectionGroups.colorBrush).toBe('selectSubject');
  });

  it('⇧W で 4 ツールを順送り巡回し、W で直近の被写体・人物選択を呼び戻す（isReplayed は無視）', async () => {
    await openMlEditor();

    // W → selectWand（既定）
    const press = (key: string, shiftKey = false, replayed = false) => {
      const ev = new KeyboardEvent('keydown', { key, shiftKey, bubbles: true, cancelable: true });
      if (replayed) markReplayed(ev);
      handleEditorKey(ev);
    };

    press('w');
    expect(useToolStore.getState().tool).toBe('selectWand');

    // isReplayed の ⇧W はツールを切り替えない
    press('W', true, true);
    expect(useToolStore.getState().tool).toBe('selectWand');

    // ⇧W 5 巡回：selectWand -> selectColorRange -> selectBrush -> selectSubject -> sam -> selectWand
    press('W', true);
    expect(useToolStore.getState().tool).toBe('selectColorRange');
    press('W', true);
    expect(useToolStore.getState().tool).toBe('selectBrush');
    press('W', true);
    expect(useToolStore.getState().tool).toBe('selectSubject');
    press('W', true);
    expect(useToolStore.getState().tool).toBe('sam');
    press('W', true);
    expect(useToolStore.getState().tool).toBe('selectWand');

    // selectSubject を選んで別ツールへ切替後、W 単押しで selectSubject を呼び戻す
    selectTool('selectSubject');
    selectTool('move');
    expect(useToolStore.getState().tool).toBe('move');
    press('w');
    expect(useToolStore.getState().tool).toBe('selectSubject');

    // localStorage 復元（parseSettings）が selectSubject を保持する
    const parsed = parseSettings(
      JSON.stringify({
        tool: 'selectSubject',
        selectionGroups: { colorBrush: 'selectSubject' },
      }),
    );
    expect(parsed.tool).toBe('selectSubject');
    expect(parsed.selectionGroups.colorBrush).toBe('selectSubject');
  });

  it('複数フレーム画像では被写体・人物選択を無効化し、ML 推論中はレール全体無効＆フライアウト自動閉鎖', async () => {
    await openMlEditor({ frames: 4 });
    const { rerender } = render(<ImageToolRail />);

    const colorBrushBtn = document.querySelector(
      '[data-tool-group="colorBrush"]',
    ) as HTMLButtonElement;
    expect(colorBrushBtn).not.toBeNull();
    expect(colorBrushBtn).toBeDisabled();
    expect(await runMlSelect('vision.foreground/1')).toBeNull();
    expect(mlSelectEdit).not.toHaveBeenCalled();

    // 単フレームへ開き直し、フライアウトを開いた状態で mlBusy へ遷移
    await openMlEditor({ frames: 1 });
    rerender(<ImageToolRail />);
    const btn = screen.getByRole('button', { name: new RegExp(t.toolNames.selectWand) });
    fireEvent.contextMenu(btn);
    expect(screen.getByRole('menu', { name: t.selection.groups.colorBrush })).toBeInTheDocument();

    const pend = deferred<Awaited<ReturnType<typeof mlSelectEdit>>>();
    vi.mocked(mlSelectEdit).mockReturnValueOnce(pend.promise);
    act(() => {
      void runMlSelect('vision.foreground/1');
    });

    await waitFor(() => {
      expect(screen.queryByRole('menu', { name: t.selection.groups.colorBrush })).toBeNull();
    });
    const rail = document.querySelector('[data-editor-rail]') as HTMLElement;
    for (const b of within(rail).getAllByRole('button')) {
      expect(b).toBeDisabled();
    }

    await act(async () => {
      pend.resolve({ type: 'canceled' });
      await pend.promise;
    });
  });
});

describe('M26 段 4（E93）：下部カプセル・［被写体 ▾］ポップオーバー・結合修飾子', () => {
  it('被写体・人物選択カプセルで 4 種結合モード・［被写体を選択］・［人物を選択］・⇧/⌥/⇧⌥ 修飾子が機能する', async () => {
    await openMlEditor();
    selectTool('selectSubject');
    useToolStore.getState().setSelectionCombine('replace');

    const sel = makeSelection();
    vi.mocked(mlSelectEdit).mockResolvedValue({ type: 'applied', selection: sel });

    render(<ToolSettings />);

    const subjectBtn = screen.getByRole('button', { name: t.ml.selectSubjectBtn });
    const personBtn = screen.getByRole('button', { name: t.ml.selectPersonBtn });
    expect(subjectBtn).toBeInTheDocument();
    expect(personBtn).toBeInTheDocument();

    // 通常クリック → replace
    await act(async () => {
      fireEvent.click(subjectBtn);
    });
    expect(mlSelectEdit).toHaveBeenLastCalledWith(
      'sess-ml-1',
      'vision.foreground/1',
      'replace',
      expect.objectContaining({ type: 'image' }),
      expect.any(Number),
    );
    expect(useImageStore.getState().selection).toEqual(sel);
    expect(useImageStore.getState().colorRangeLive).toBe(false);
    expect(historyMenuState().undo).toBe(true);

    // ⇧ クリック → add
    await act(async () => {
      fireEvent.click(personBtn, { shiftKey: true });
    });
    expect(mlSelectEdit).toHaveBeenLastCalledWith(
      'sess-ml-1',
      'vision.person/1',
      'add',
      expect.anything(),
      expect.any(Number),
    );

    // ⌥ クリック → subtract
    await act(async () => {
      fireEvent.click(subjectBtn, { altKey: true });
    });
    expect(mlSelectEdit).toHaveBeenLastCalledWith(
      'sess-ml-1',
      'vision.foreground/1',
      'subtract',
      expect.anything(),
      expect.any(Number),
    );

    // ⇧⌥ クリック → intersect
    await act(async () => {
      fireEvent.click(personBtn, { shiftKey: true, altKey: true });
    });
    expect(mlSelectEdit).toHaveBeenLastCalledWith(
      'sess-ml-1',
      'vision.person/1',
      'intersect',
      expect.anything(),
      expect.any(Number),
    );
  });

  it('図形選択・パス選択カプセルでは shapeHint を省き［被写体 ▾］を配置し、WAI-ARIA 操作・ネスト Esc・自動閉鎖・960×600 クランプを守る', async () => {
    // 調整レイヤーを選択して「背景を削除」だけ無効にする
    const adjLayer = makeLayer(20, { kind: 'adjustment', opNode: 19, opName: 'color.exposure' });
    await openMlEditor({
      layers: makeTree([adjLayer]),
      selection: makeSelection(),
    });
    act(() => {
      selectLayer(20, { openAdjust: false });
      selectTool('selectRect');
    });

    const origW = window.innerWidth;
    const origH = window.innerHeight;
    Object.defineProperty(window, 'innerWidth', { value: 960, configurable: true });
    Object.defineProperty(window, 'innerHeight', { value: 600, configurable: true });

    try {
      render(<ToolSettings />);
      // 長文ヒント（rectHint）は表示されない
      expect(screen.queryByText(t.selection.rectHint)).toBeNull();

      const trigger = screen.getByRole('button', { name: t.ml.quickTrigger });
      expect(trigger).toHaveAttribute('aria-haspopup', 'menu');
      expect(trigger).toHaveAttribute('aria-expanded', 'false');

      // アンカー矩形を 960×600 下部位置にモック
      vi.spyOn(trigger, 'getBoundingClientRect').mockReturnValue({
        left: 360,
        right: 450,
        top: 530,
        bottom: 564,
        width: 90,
        height: 34,
        x: 360,
        y: 530,
        toJSON: () => ({}),
      });

      // ArrowDown で開くと最初の有効メニュー項目へフォーカス
      fireEvent.keyDown(trigger, { key: 'ArrowDown' });
      const menu = screen.getByRole('menu', { name: t.ml.quickMenuLabel });
      expect(menu).toHaveAttribute('data-popover', 'true');
      const maxHeight = Number.parseInt(menu.style.maxHeight, 10);
      expect(maxHeight).toBeGreaterThanOrEqual(140);
      expect(maxHeight).toBeLessThanOrEqual(530 - 8 - 56);

      const items = within(menu).getAllByRole('menuitem');
      expect(items).toHaveLength(5);
      expect(items[3]).toBeDisabled(); // 調整レイヤーなので「背景を削除」は無効
      expect(items[4]).toBeDisabled(); // 調整レイヤーなので「背景を削除（BiRefNet）」も無効
      expect(document.activeElement).toBe(items[0]);

      // ArrowDown → items[1] → items[2]、さらに ArrowDown → disabled items[3..4] をスキップして items[0] へ折り返す
      fireEvent.keyDown(menu, { key: 'ArrowDown' });
      expect(document.activeElement).toBe(items[1]);
      fireEvent.keyDown(menu, { key: 'ArrowDown' });
      expect(document.activeElement).toBe(items[2]);
      fireEvent.keyDown(menu, { key: 'ArrowDown' });
      expect(document.activeElement).toBe(items[0]);
      fireEvent.keyDown(menu, { key: 'End' });
      expect(document.activeElement).toBe(items[2]);
      fireEvent.keyDown(menu, { key: 'Home' });
      expect(document.activeElement).toBe(items[0]);

      // ネスト Esc：ポップオーバーのみ閉じ、トリガーへフォーカス復帰・選択解除しない・エディタ閉じない
      fireEvent.keyDown(window, { key: 'Escape' });
      expect(screen.queryByRole('menu', { name: t.ml.quickMenuLabel })).toBeNull();
      expect(document.activeElement).toBe(trigger);
      expect(useImageStore.getState().selection?.active).toBe(true);
      expect(useEditorStore.getState().phase).toBe('open');

      // 再度開いて compareHold へ遷移 → 自動閉鎖
      fireEvent.click(trigger);
      expect(screen.getByRole('menu', { name: t.ml.quickMenuLabel })).toBeInTheDocument();
      act(() => {
        useImageStore.setState({
          compare: {
            mode: 'original',
            node: null,
            source: 'key',
            opName: null,
          },
        });
      });
      await waitFor(() => {
        expect(screen.queryByRole('menu', { name: t.ml.quickMenuLabel })).toBeNull();
      });
      act(() => {
        stopCompare();
      });

      // 再度開いて外側 pointerdown → 閉鎖
      fireEvent.click(trigger);
      expect(screen.getByRole('menu', { name: t.ml.quickMenuLabel })).toBeInTheDocument();
      fireEvent.pointerDown(document.body);
      expect(screen.queryByRole('menu', { name: t.ml.quickMenuLabel })).toBeNull();
    } finally {
      Object.defineProperty(window, 'innerWidth', { value: origW, configurable: true });
      Object.defineProperty(window, 'innerHeight', { value: origH, configurable: true });
    }
  });

  it('［被写体 ▾］ポップオーバーから「被写体を選択」「人物を選択（⇧=add）」「背景を削除（非破壊マスク）」を直接実行できる', async () => {
    const imgLayer = makeLayer(15, { kind: 'image' });
    await openMlEditor({ layers: makeTree([imgLayer]) });
    act(() => {
      selectLayer(15, { openAdjust: false });
      selectTool('selectLasso');
    });

    vi.mocked(mlSelectEdit).mockResolvedValue({ type: 'applied', selection: makeSelection() });
    vi.mocked(mlRemoveBackgroundEdit).mockResolvedValue({
      type: 'applied',
      result: makeStepResult({
        layers: makeTree([
          makeLayer(15, { kind: 'image', hasMask: true, mlMaskGenerator: 'vision.foreground/1' }),
        ]),
        status: { rev: 2, head: 2, dirty: true, canUndo: true },
      }),
    });

    render(<ToolSettings />);
    const trigger = screen.getByRole('button', { name: t.ml.quickTrigger });

    // 1. 人物を選択（⇧ クリック → add）
    fireEvent.click(trigger);
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: t.ml.selectPersonBtn }), {
        shiftKey: true,
      });
    });
    expect(mlSelectEdit).toHaveBeenLastCalledWith(
      'sess-ml-1',
      'vision.person/1',
      'add',
      expect.anything(),
      expect.any(Number),
    );
    expect(screen.queryByRole('menu', { name: t.ml.quickMenuLabel })).toBeNull();

    // 2. 背景を削除（非破壊マスク）
    fireEvent.click(trigger);
    await act(async () => {
      fireEvent.click(screen.getByRole('menuitem', { name: t.ml.removeBgMenuItem }));
    });
    expect(mlRemoveBackgroundEdit).toHaveBeenLastCalledWith(
      'sess-ml-1',
      { type: 'layer', node: 15 },
      expect.anything(),
      'vision.foreground/1',
      expect.any(Number),
    );
  });
});

describe('M26 段 4（E93）：非破壊「背景を削除」4 入口・対象判定 1:1・結果反映', () => {
  it('resolveRemoveBackgroundTarget が全 12 無効条件と有効対象を Rust と 1:1 で判定する', () => {
    const emptyDoc = { order: [], nodes: {}, outputs: [] };
    const blankDoc = {
      order: [1],
      nodes: {
        1: { id: 1, op: 'image.blank', v: 1, enabled: true, inputs: [], params: {}, log: null },
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node' as const, id: 1 },
          format: { type: 'keep' as const },
          expand: { type: 'one' as const },
        },
      ],
    };
    const selTxDoc = {
      order: [30],
      nodes: {
        30: {
          id: 30,
          op: 'layer.blend',
          v: 1,
          enabled: true,
          inputs: [],
          params: {},
          log: null,
          meta: { role: 'selectionTransform' as const },
        },
      },
      outputs: [],
    };
    const r = t.ml.disabledReasons;

    // 1. notOpen
    expect(
      resolveRemoveBackgroundTarget({
        open: false,
        mlBusy: false,
        compareHold: false,
        multiFrame: false,
        layers: makeTree([]),
        doc: emptyDoc,
        selectedLayer: null,
      }),
    ).toEqual({ ok: false, reason: r.notOpen });

    // 2. mlBusy
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: true,
        compareHold: false,
        multiFrame: false,
        layers: makeTree([]),
        doc: emptyDoc,
        selectedLayer: null,
      }),
    ).toEqual({ ok: false, reason: r.busy });

    // 3. compareHold
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: false,
        compareHold: true,
        multiFrame: false,
        layers: makeTree([]),
        doc: emptyDoc,
        selectedLayer: null,
      }),
    ).toEqual({ ok: false, reason: r.compare });

    // 4. multiFrame
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: false,
        compareHold: false,
        multiFrame: true,
        layers: makeTree([]),
        doc: emptyDoc,
        selectedLayer: null,
      }),
    ).toEqual({ ok: false, reason: r.multiFrame });

    // 5. blankRoot
    const blankTree = makeTree([], { rootInput: { from: 'node', id: 1 }, rootHasAlpha: true });
    expect(isBlankRootDocument(blankTree, blankDoc)).toBe(true);
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: false,
        compareHold: false,
        multiFrame: false,
        layers: blankTree,
        doc: blankDoc,
        selectedLayer: null,
      }),
    ).toEqual({ ok: false, reason: r.blankRoot });

    // 6. 有効な背景
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: false,
        compareHold: false,
        multiFrame: false,
        layers: makeTree([]),
        doc: emptyDoc,
        selectedLayer: null,
      }),
    ).toEqual({ ok: true, target: { type: 'background' }, applied: false });

    // 7. 直接ロック / 祖先グループロック
    const lockedParent = makeLayer(1, { kind: 'isolatedGroup', locked: true });
    const childUnderLocked = makeLayer(2, { kind: 'image', parent: 1 });
    const treeLocked = makeTree([lockedParent, childUnderLocked]);
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: false,
        compareHold: false,
        multiFrame: false,
        layers: treeLocked,
        doc: emptyDoc,
        selectedLayer: lockedParent,
      }),
    ).toEqual({ ok: false, reason: r.locked });
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: false,
        compareHold: false,
        multiFrame: false,
        layers: treeLocked,
        doc: emptyDoc,
        selectedLayer: childUnderLocked,
      }),
    ).toEqual({ ok: false, reason: r.locked });

    // 8. selectionTransform
    const selTxLayer = makeLayer(30, { kind: 'adjustment' });
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: false,
        compareHold: false,
        multiFrame: false,
        layers: makeTree([selTxLayer]),
        doc: selTxDoc,
        selectedLayer: selTxLayer,
      }),
    ).toEqual({ ok: false, reason: r.selectionTransform });

    // 9〜12. adjustment / passThroughGroup / text / shape
    for (const [kind, reason] of [
      ['adjustment', r.adjustment],
      ['passThroughGroup', r.passThroughGroup],
      ['text', r.text],
      ['shape', r.shape],
    ] as const) {
      const layer = makeLayer(40, { kind });
      expect(
        resolveRemoveBackgroundTarget({
          open: true,
          mlBusy: false,
          compareHold: false,
          multiFrame: false,
          layers: makeTree([layer]),
          doc: emptyDoc,
          selectedLayer: layer,
        }),
      ).toEqual({ ok: false, reason });
    }

    // 有効レイヤー（image / pixel / isolatedGroup）＆適用済み applied フラグ
    const appliedImage = makeLayer(50, {
      kind: 'image',
      hasMask: true,
      mlMaskGenerator: 'vision.foreground/1',
    });
    expect(
      resolveRemoveBackgroundTarget({
        open: true,
        mlBusy: false,
        compareHold: false,
        multiFrame: false,
        layers: makeTree([appliedImage]),
        doc: emptyDoc,
        selectedLayer: appliedImage,
      }),
    ).toEqual({ ok: true, target: { type: 'layer', node: 50 }, applied: true });
  });

  it('右パネル専用クイック行・既存 4 ボタン維持・右クリック／背景行／ネイティブメニューから非破壊背景削除でき、昇格後に layers タブ＆形式再読込が同期する', async () => {
    const imgLayer = makeLayer(10, { kind: 'image', name: '人物' });
    await openMlEditor({
      layers: makeTree([imgLayer]),
    });

    // 初期状態は背景未選択（単層昇格テストのため背景選択にする）
    act(() => {
      setImageRightTab('ops');
      selectLayer(null);
    });

    const promotedLayer = makeLayer(101, {
      kind: 'image',
      name: '背景',
      hasMask: true,
      maskNode: 100,
      mlMaskGenerator: 'vision.foreground/1',
      mlMaskStale: false,
    });
    const promotedResult = makeStepResult({
      nodes: [
        { id: 99, op: 'image.blank', v: 1, enabled: true, inputs: [], params: {}, log: null },
        {
          id: 100,
          op: 'mask.refine',
          v: 1,
          enabled: true,
          inputs: [],
          params: { feather: 0, morph: 0, invert: false },
          log: null,
        },
        {
          id: 101,
          op: 'layer.blend',
          v: 1,
          enabled: true,
          inputs: [
            { from: 'node', id: 99 },
            { from: 'input', id: 0 },
            { from: 'node', id: 100 },
          ],
          params: { mode: 'normal', opacity: 1 },
          log: null,
        },
      ],
      layers: makeTree([promotedLayer, imgLayer], {
        rootInput: { from: 'node', id: 99 },
        rootHasAlpha: true,
      }),
      created: [101],
      status: { rev: 2, head: 2, dirty: true, canUndo: true },
    });
    vi.mocked(mlRemoveBackgroundEdit).mockResolvedValueOnce({
      type: 'applied',
      result: promotedResult,
    });

    render(<ImageLayersPanel />);

    // 既存上部合成バーの 4 アイコンボタンは維持（clip / mask / lock / more）
    expect(screen.getByRole('button', { name: t.layers.clipToggle })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: t.layers.maskQuickAdd })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: t.layers.lockToggle })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: t.layers.moreMenu })).toBeInTheDocument();

    // 専用クイック行［背景を削除］を押す（背景昇格）
    const quickBtn = screen.getByRole('button', { name: t.ml.removeBgBtn });
    expect(quickBtn).toHaveAttribute('data-remove-bg-quick', 'true');
    expect(quickBtn).not.toBeDisabled();

    await act(async () => {
      fireEvent.click(quickBtn);
    });

    expect(mlRemoveBackgroundEdit).toHaveBeenCalledWith(
      'sess-ml-1',
      { type: 'background' },
      expect.objectContaining({ type: 'image' }),
      'vision.foreground/1',
      expect.any(Number),
    );
    expect(useImageStore.getState().rightTab).toBe('layers');
    expect(useImageStore.getState().selectedLayerId).toBe(101);
    expect(useEditorStore.getState().status?.rev).toBe(2);
    expect(useEditorStore.getState().status?.canUndo).toBe(true);
    expect(listEditFormats).toHaveBeenCalled();

    // 昇格済みの 101 は data-applied="true" ＆「背景を削除済み」表示（M2）になり、背景行は blankRoot なので背景右クリック内では無効
    await waitFor(() => {
      const appliedBtn = screen.getByRole('button', { name: t.ml.removeBgAppliedBtn });
      expect(appliedBtn).toHaveAttribute('data-applied', 'true');
      expect(appliedBtn).toHaveAttribute('title', t.ml.removeBgReapplyTitle);
    });

    // レイヤー行右クリックメニューに「背景を削除（非破壊マスク）」があり実行できる
    const layerRow = document.querySelector('[data-layer-item="10"]') as HTMLElement;
    expect(layerRow).not.toBeNull();
    fireEvent.contextMenu(layerRow);
    const openMenu = useMenuStore.getState().menu;
    expect(openMenu).not.toBeNull();
    const removeEntry = openMenu?.entries.find(
      (e) =>
        e !== 'separator' && !('submenu' in e) && e.label === t.layers.contextMenu.removeBackground,
    );
    expect(removeEntry).toBeDefined();

    const layerMaskedResult = makeStepResult({
      nodes: promotedResult.doc.nodes,
      layers: makeTree(
        [
          promotedLayer,
          makeLayer(10, {
            kind: 'image',
            name: '人物',
            hasMask: true,
            mlMaskGenerator: 'vision.foreground/1',
          }),
        ],
        { rootInput: { from: 'node', id: 99 }, rootHasAlpha: true },
      ),
      created: [],
      status: { rev: 3, head: 3, dirty: true, canUndo: true },
    });
    vi.mocked(mlRemoveBackgroundEdit).mockResolvedValueOnce({
      type: 'applied',
      result: layerMaskedResult,
    });

    await act(async () => {
      if (removeEntry && removeEntry !== 'separator' && !('submenu' in removeEntry)) {
        removeEntry.onSelect();
      }
    });
    expect(mlRemoveBackgroundEdit).toHaveBeenLastCalledWith(
      'sess-ml-1',
      { type: 'layer', node: 10 },
      expect.anything(),
      'vision.foreground/1',
      expect.any(Number),
    );
    expect(useImageStore.getState().selectedLayerId).toBe(10);

    // 背景行右クリックメニューにも項目が出る（blankRoot 済みなので disabled）
    const bgRow = document.querySelector('[data-layer-background="true"]') as HTMLElement;
    expect(bgRow).not.toBeNull();
    fireEvent.contextMenu(bgRow);
    const bgMenu = useMenuStore.getState().menu;
    const bgRemoveEntry = bgMenu?.entries.find(
      (e) =>
        e !== 'separator' && !('submenu' in e) && e.label === t.layers.contextMenu.removeBackground,
    );
    expect(bgRemoveEntry).toBeDefined();
    if (bgRemoveEntry && bgRemoveEntry !== 'separator' && !('submenu' in bgRemoveEntry)) {
      expect(bgRemoveEntry.disabled).toBe(true);
    }

    // ネイティブメニュー（appMenu.ts）に項目があり runMenuAction で呼ばれる
    const layerMenuItems = imageLayerMenuItems(() => undefined);
    const nativeItem = layerMenuItems.find(
      (it) => 'text' in it && it.text === jaA.appMenu.removeBackground,
    );
    expect(nativeItem).toBeDefined();

    act(() => {
      selectLayer(10, { openAdjust: false });
    });
    vi.mocked(mlRemoveBackgroundEdit).mockResolvedValueOnce({
      type: 'applied',
      result: layerMaskedResult,
    });
    await act(async () => {
      runMenuAction({ kind: 'command', id: 'removeBackground' });
    });
    await waitFor(() => {
      expect(mlRemoveBackgroundEdit).toHaveBeenCalledTimes(3);
    });
  });
});

describe('M26 段 4（E93）：非同期結果（empty / canceled / superseded / failed / 閉鎖）と競合抑止', () => {
  it('empty はエラーシートを出さずステージトーストを表示し、［×］で閉じられる', async () => {
    await openMlEditor();
    vi.mocked(mlSelectEdit).mockResolvedValueOnce({
      type: 'empty',
      message: t.ml.emptySubject,
    });

    render(<EditorCanvas />);
    await act(async () => {
      const res = await runMlSelect('vision.foreground/1');
      expect(res).toBeNull();
    });

    const toast = document.querySelector('[data-stage-toast="true"]') as HTMLElement;
    expect(toast).not.toBeNull();
    expect(toast).toHaveAttribute('data-tone', 'info');
    expect(toast).toHaveTextContent(t.ml.emptySubject);
    expect(useEditorStore.getState().failure).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: t.ml.dismissToast }));
    expect(document.querySelector('[data-stage-toast="true"]')).toBeNull();
  });

  it('推論中は進捗ピル＋［中止］(Esc) を表示し、2 重 Esc で重複キャンセル・選択解除・エディタ閉鎖を起こさず canceled で綺麗に終了する', async () => {
    await openMlEditor({ selection: makeSelection() });
    const pend = deferred<Awaited<ReturnType<typeof mlSelectEdit>>>();
    vi.mocked(mlSelectEdit).mockReturnValueOnce(pend.promise);

    render(<EditorCanvas />);

    let runPromise!: Promise<EditSelectionDto | null>;
    act(() => {
      runPromise = runMlSelect('vision.foreground/1');
    });

    const pill = await waitFor(() => {
      const el = document.querySelector('[data-ml-progress="true"]');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    expect(pill).toHaveTextContent(t.ml.running.selectForeground);

    // 1 回目の Esc → edit_cancel_ml を 1 回だけ呼ぶ
    const esc1 = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    act(() => {
      handleEditorKey(esc1);
    });
    expect(cancelMlEdit).toHaveBeenCalledTimes(1);
    expect(cancelMlEdit).toHaveBeenCalledWith('sess-ml-1', expect.any(Number));
    expect(screen.getByRole('button', { name: t.ml.cancelLabel })).toBeDisabled();

    // 2 回目の Esc → 重複送信しない、選択解除しない、エディタを閉じない
    const esc2 = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    act(() => {
      handleEditorKey(esc2);
    });
    expect(cancelMlEdit).toHaveBeenCalledTimes(1);
    expect(useImageStore.getState().selection?.active).toBe(true);
    expect(useEditorStore.getState().phase).toBe('open');

    // canceled で終了 → failure なし・トーストなし・mlBusy 解除
    await act(async () => {
      pend.resolve({ type: 'canceled' });
      await runPromise;
    });
    expect(useImageStore.getState().mlBusy).toBeNull();
    expect(useEditorStore.getState().mlBusy).toBe(false);
    expect(useEditorStore.getState().failure).toBeNull();
    expect(document.querySelector('[data-stage-toast="true"]')).toBeNull();
  });

  it('superseded は静かに終了し、failed（TooLarge/Busy/IPC 例外）は警告トーストを出して確実に mlBusy を解除する', async () => {
    await openMlEditor();
    render(<EditorCanvas />);

    vi.mocked(mlSelectEdit).mockResolvedValueOnce({ type: 'superseded' });
    await act(async () => {
      await runMlSelect('vision.foreground/1');
    });
    expect(useImageStore.getState().mlBusy).toBeNull();
    expect(document.querySelector('[data-stage-toast="true"]')).toBeNull();

    vi.mocked(mlSelectEdit).mockResolvedValueOnce({
      type: 'failed',
      problem: { code: 'TooLarge', message: '画像が大きすぎます', issues: [] },
    });
    await act(async () => {
      await runMlSelect('vision.foreground/1');
    });
    expect(useImageStore.getState().mlBusy).toBeNull();
    expect(document.querySelector('[data-stage-toast="true"]')).toHaveAttribute(
      'data-tone',
      'warn',
    );
    expect(document.querySelector('[data-stage-toast="true"]')).toHaveTextContent(
      '画像が大きすぎます',
    );

    vi.mocked(mlSelectEdit).mockRejectedValueOnce(new Error('worker exited'));
    await act(async () => {
      await runMlSelect('vision.person/1');
    });
    expect(useImageStore.getState().mlBusy).toBeNull();
    expect(document.querySelector('[data-stage-toast="true"]')).toHaveAttribute(
      'data-tone',
      'warn',
    );
  });

  it('推論中にエディタを閉じると edit_cancel_ml を即送信し、後から到着した applied 応答を安全に破棄する', async () => {
    await openMlEditor();
    const pend = deferred<Awaited<ReturnType<typeof mlSelectEdit>>>();
    vi.mocked(mlSelectEdit).mockReturnValueOnce(pend.promise);

    let runPromise!: Promise<EditSelectionDto | null>;
    act(() => {
      runPromise = runMlSelect('vision.foreground/1');
    });
    await waitFor(() => {
      expect(useImageStore.getState().mlBusy).not.toBeNull();
    });

    await act(async () => {
      await closeEditor();
    });
    expect(cancelMlEdit).toHaveBeenCalledWith('sess-ml-1');
    expect(useEditorStore.getState().phase).toBe('closed');

    // 遅延到着した applied は一切適用されない
    await act(async () => {
      pend.resolve({ type: 'applied', selection: makeSelection() });
      const res = await runPromise;
      expect(res).toBeNull();
    });
    expect(useImageStore.getState().selection).toBeNull();
    expect(useEditorStore.getState().mlBusy).toBe(false);
  });

  it('mlBusy 中は保存・Undo/Redo・ツール切替・レイヤー選択・ショートカット・キャンバス入力を遮断し、Tab と［中止］Enter/Space・比較優先 Esc を維持する', async () => {
    const imgLayer = makeLayer(10, { kind: 'image', hasMask: true });
    const imgLayer2 = makeLayer(11, { kind: 'pixel', name: '描画層' });
    await openMlEditor({
      layers: makeTree([imgLayer, imgLayer2]),
      status: { rev: 2, head: 2, dirty: true, canUndo: true, canRedo: true },
    });
    act(() => {
      selectLayer(10, { openAdjust: false });
      selectTool('selectSubject');
    });
    expect(useImageStore.getState().selectedLayerId).toBe(10);

    const pend = deferred<Awaited<ReturnType<typeof mlSelectEdit>>>();
    vi.mocked(mlSelectEdit).mockReturnValueOnce(pend.promise);

    render(<EditorCanvas />);
    let runPromise!: Promise<EditSelectionDto | null>;
    act(() => {
      runPromise = runMlSelect('vision.foreground/1');
    });
    await waitFor(() => {
      expect(useEditorStore.getState().mlBusy).toBe(true);
    });

    // 保存・履歴・ステップ投入はすべてブロック
    expect(canSaveEditor(useEditorStore.getState())).toBe(false);
    expect(historyMenuState()).toEqual({ undo: false, redo: false });
    expect(pushEditorSteps([{ type: 'seal' }])).toBe(false);
    editorUndo();
    editorRedo();
    await requestSave();
    openSaveAs();
    await requestExportPsd();
    expect(stepEdit).not.toHaveBeenCalled();
    expect(useEditorStore.getState().sheet).toBeNull();

    // ツール切替・レイヤー選択・編集モード開始もすべてブロック
    selectTool('move');
    expect(useToolStore.getState().tool).toBe('selectSubject');
    selectLayer(11);
    expect(useImageStore.getState().selectedLayerId).toBe(10);
    setImageRightTab('ops');
    expect(useImageStore.getState().rightTab).toBe('layers');
    openFloatingEditor(10, 'mask');
    expect(useImageStore.getState().floatingEditor).toBeNull();
    startCrop();
    expect(useImageStore.getState().crop).toBeNull();
    startFreeTransform();
    expect(useImageStore.getState().freeTransform).toBeNull();
    startPerspective();
    expect(useImageStore.getState().perspective).toBeNull();
    void startCompare('original', 'key');
    expect(useImageStore.getState().compare).toBeNull();

    // キャンバス pointerdown / dblclick も遮断される
    const canvas = screen.getByRole('img', { name: t.canvasOf('ml-photo-1') });
    fireEvent.pointerDown(canvas, { button: 0, clientX: 50, clientY: 50, pointerId: 1 });
    fireEvent.doubleClick(canvas);
    expect(useImageStore.getState().drawing).toBe(false);
    expect(useImageStore.getState().selectionDraft).toBeNull();

    // ショートカット（⌘Z / ⌘S / ⌘A / V / \）は飲み込む
    for (const init of [
      { key: 'z', metaKey: true },
      { key: 's', metaKey: true },
      { key: 'a', metaKey: true },
      { key: 'v' },
      { key: '\\', code: 'Backslash' },
    ]) {
      const ev = new KeyboardEvent('keydown', { ...init, bubbles: true, cancelable: true });
      expect(handleEditorKey(ev)).toBe(true);
    }

    // Tab は a11y フォーカス移動のため通す
    const tabEv = new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true });
    expect(handleEditorKey(tabEv)).toBe(false);

    // ［中止］ボタン上の Enter / Space は通す
    const cancelBtn = screen.getByRole('button', { name: t.ml.cancelLabel });
    const btnEnter = new KeyboardEvent('keydown', {
      key: 'Enter',
      bubbles: true,
      cancelable: true,
    });
    Object.defineProperty(btnEnter, 'target', { value: cancelBtn });
    expect(handleEditorKey(btnEnter)).toBe(false);

    // もし compareHold が立っていたら Esc は compareHold を最優先で解除し、mlBusy キャンセルより先になる
    act(() => {
      useImageStore.setState({
        compare: { mode: 'original', node: null, source: 'key', opName: null },
      });
    });
    const escCmp = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    act(() => {
      handleEditorKey(escCmp);
    });
    expect(useImageStore.getState().compare).toBeNull();
    expect(cancelMlEdit).not.toHaveBeenCalled();

    // 次の Esc（または［中止］クリック）で mlBusy をキャンセル
    act(() => {
      fireEvent.click(cancelBtn);
    });
    expect(cancelMlEdit).toHaveBeenCalledTimes(1);

    await act(async () => {
      pend.resolve({ type: 'canceled' });
      await runPromise;
    });
    expect(cancelMlOperation()).toBe(false);
  });

  it('右パネル［レイヤー｜操作］タブおよび操作スタック／出力形式も mlBusy 中は完全無効化される', async () => {
    const imgLayer = makeLayer(10, { kind: 'image' });
    await openMlEditor({ layers: makeTree([imgLayer]) });

    const pend = deferred<Awaited<ReturnType<typeof mlSelectEdit>>>();
    vi.mocked(mlSelectEdit).mockReturnValueOnce(pend.promise);

    render(<ImageOps />);
    let runPromise!: Promise<EditSelectionDto | null>;
    act(() => {
      runPromise = runMlSelect('vision.foreground/1');
    });
    await waitFor(() => {
      expect(useEditorStore.getState().mlBusy).toBe(true);
    });

    const tabs = screen.getAllByRole('tab');
    expect(tabs.length).toBeGreaterThanOrEqual(2);
    for (const tab of tabs) {
      expect(tab).toBeDisabled();
    }

    await act(async () => {
      pend.resolve({ type: 'canceled' });
      await runPromise;
    });
    await waitFor(() => {
      for (const tab of screen.getAllByRole('tab')) {
        expect(tab).not.toBeDisabled();
      }
    });
  });

  it('背景削除・マスク作り直しの empty / failed 応答で文書を壊さずトーストを出し mlBusy を確実に解放する', async () => {
    const staleLayer = makeLayer(25, {
      kind: 'image',
      hasMask: true,
      mlMaskGenerator: 'vision.person/1',
      mlMaskStale: true,
    });
    await openMlEditor({ layers: makeTree([staleLayer]) });
    render(<EditorCanvas />);

    vi.mocked(mlRemoveBackgroundEdit).mockResolvedValueOnce({
      type: 'empty',
      message: t.ml.emptySubject,
    });
    expect(await act(() => runMlRemoveBackground({ type: 'layer', node: 25 }))).toBe(false);
    expect(useImageStore.getState().mlBusy).toBeNull();
    expect(document.querySelector('[data-stage-toast="true"]')).toHaveTextContent(
      t.ml.emptySubject,
    );

    vi.mocked(mlRegenerateMaskEdit).mockResolvedValueOnce({
      type: 'empty',
      message: '',
    });
    expect(await act(() => runMlRegenerateMask(25))).toBe(false);
    expect(useImageStore.getState().mlBusy).toBeNull();
    expect(document.querySelector('[data-stage-toast="true"]')).toHaveTextContent(t.ml.emptyPerson);

    vi.mocked(mlRemoveBackgroundEdit).mockResolvedValueOnce({
      type: 'failed',
      problem: { code: 'Busy', message: '別の処理が実行中です', issues: [] },
    });
    expect(await act(() => runMlRemoveBackground({ type: 'layer', node: 25 }))).toBe(false);
    expect(useImageStore.getState().mlBusy).toBeNull();
    expect(document.querySelector('[data-stage-toast="true"]')).toHaveAttribute(
      'data-tone',
      'warn',
    );
  });
});

describe('M26 段 4（E93）：L4 マスクタブ由来チップ・stale カード・マスク作り直し・狭窓 960×600 非衝突', () => {
  it('L4 マスクタブに由来チップと stale 警告カードを表示し、［マスクを作り直す］で 1 操作再生成（L4 開いたまま stale 解除）＆ロック時無効を守る', async () => {
    const staleLayer = makeLayer(25, {
      kind: 'image',
      name: 'ポートレート',
      hasMask: true,
      maskNode: 24,
      mlMaskGenerator: 'vision.person/1',
      mlMaskStale: true,
    });
    const nodes: EditNodeDto[] = [
      {
        id: 24,
        op: 'mask.refine',
        v: 1,
        enabled: true,
        inputs: [],
        params: { feather: 4, morph: 0, invert: false },
        log: null,
      },
      {
        id: 25,
        op: 'layer.blend',
        v: 1,
        enabled: true,
        inputs: [
          { from: 'input', id: 0 },
          { from: 'input', id: 0 },
          { from: 'node', id: 24 },
        ],
        params: { mode: 'normal', opacity: 1 },
        log: null,
      },
    ];
    await openMlEditor({
      nodes,
      layers: makeTree([staleLayer]),
    });
    act(() => {
      openFloatingEditor(25, 'mask');
    });

    // layerMetaSummary & mlMaskOriginLabel の確認
    expect(mlMaskOriginLabel('vision.foreground/1')).toBe(t.ml.originForeground);
    expect(mlMaskOriginLabel('vision.person/1')).toBe(t.ml.originPerson);
    expect(mlMaskOriginLabel(null)).toBeNull();
    const meta = layerMetaSummary(staleLayer, useEditorStore.getState().doc);
    expect(meta).toContain(t.ml.originPerson);
    expect(meta).toContain(t.ml.staleTag);

    // ImageLayersPanel のマスクサムネに data-stale="true" と stale 文言入り aria-label が付く（Minor 12）
    const panelView = render(<ImageLayersPanel />);
    const maskThumbBtn = screen.getByRole('button', {
      name: `${t.layers.openMaskEdit('ポートレート')}（${t.ml.staleTitle}）`,
    });
    expect(maskThumbBtn).toHaveAttribute('data-stale', 'true');
    panelView.unmount();

    // LayerEditorBody（マスクタブ）に由来チップ・stale カード・［マスクを作り直す］が出る
    const { rerender } = render(
      <LayerEditorBody
        layer={staleLayer}
        tab="mask"
        onSelectTab={() => undefined}
        onClose={() => undefined}
      />,
    );

    expect(screen.getByText(t.ml.originPerson)).toBeInTheDocument();
    expect(document.querySelector('[data-ml-stale-card="true"]')).not.toBeNull();
    const regenBtn = screen.getByRole('button', { name: t.ml.regenerateMaskBtn });
    expect(regenBtn).not.toBeDisabled();

    // ［マスクを作り直す］実行 → fresh な結果で stale 解除・L4 マスクタブ維持
    const freshLayer = makeLayer(25, {
      ...staleLayer,
      mlMaskStale: false,
    });
    const freshResult = makeStepResult({
      nodes,
      layers: makeTree([freshLayer]),
      status: { rev: 3, head: 3, dirty: true, canUndo: true },
    });
    vi.mocked(mlRegenerateMaskEdit).mockResolvedValueOnce({
      type: 'applied',
      result: freshResult,
    });

    await act(async () => {
      fireEvent.click(regenBtn);
    });
    expect(mlRegenerateMaskEdit).toHaveBeenCalledWith(
      'sess-ml-1',
      25,
      expect.objectContaining({ type: 'image' }),
      expect.any(Number),
    );
    expect(useImageStore.getState().floatingEditor).toEqual({ layerId: 25, tab: 'mask' });
    expect(useEditorStore.getState().status?.rev).toBe(3);

    rerender(
      <LayerEditorBody
        layer={freshLayer}
        tab="mask"
        onSelectTab={() => undefined}
        onClose={() => undefined}
      />,
    );
    expect(document.querySelector('[data-ml-stale-card="true"]')).toBeNull();
    expect(screen.getByText(t.ml.originPerson)).toBeInTheDocument();

    // ロックされたレイヤーでは［マスクを作り直す］が無効かつ実行拒否
    const lockedStale = makeLayer(25, { ...staleLayer, locked: true });
    act(() => {
      useImageStore.setState({
        view: makeView(makeTree([lockedStale])),
      });
    });
    rerender(
      <LayerEditorBody
        layer={lockedStale}
        tab="mask"
        onSelectTab={() => undefined}
        onClose={() => undefined}
      />,
    );
    expect(screen.getByRole('button', { name: t.ml.regenerateMaskBtn })).toBeDisabled();
    expect(await runMlRegenerateMask(25)).toBe(false);
    expect(mlRegenerateMaskEdit).toHaveBeenCalledTimes(1);
  });

  it('狭窓 960×600 で L4 編集パネルが開いている間、トーストは上部スタック（data-placement="top"）へ配置され --floating-top-dodge を同期する', async () => {
    const layer = makeLayer(12, {
      kind: 'image',
      hasMask: true,
      mlMaskGenerator: 'vision.foreground/1',
    });
    await openMlEditor({ layers: makeTree([layer]) });

    const origW = window.innerWidth;
    Object.defineProperty(window, 'innerWidth', { value: 960, configurable: true });
    try {
      act(() => {
        setImageRightTab('layers');
        openFloatingEditor(12, 'mask');
        showStageToast(t.ml.emptySubject, 'info');
      });

      const { container } = render(
        <div data-editor-stage="">
          <EditorCanvas />
        </div>,
      );

      const stage = container.querySelector('[data-editor-stage]') as HTMLElement;
      const toast = container.querySelector('[data-stage-toast="true"]') as HTMLElement;
      expect(toast).not.toBeNull();
      expect(toast).toHaveAttribute('data-placement', 'top');
      expect(toast).toHaveAttribute('data-floating-open', 'true');
      expect(stage.style.getPropertyValue('--floating-top-dodge')).not.toBe('');
    } finally {
      Object.defineProperty(window, 'innerWidth', { value: origW, configurable: true });
    }
  });
});

const editorCssByPath = import.meta.glob<string>('/src/features/editor/**/*.module.css', {
  query: '?raw',
  import: 'default',
  eager: true,
});
const editorCssModules = Object.entries(editorCssByPath);
const allEditorCssRaw = Object.values(editorCssByPath).join('\n');

describe('M26 段 4 静的規約・L4 疎結合・用語・トークン整合ガード', () => {
  it('エディタ配下の全 CSS Modules に .floatingEditor 子孫セレクタが 0 件である（L4 疎結合不変条件）', () => {
    const loadedPaths = editorCssModules.map(([path]) => path);
    for (const expected of [
      '/src/features/editor/Editor.module.css',
      '/src/features/editor/OpsPanel.module.css',
      '/src/features/editor/image/LayersPanel.module.css',
      '/src/features/editor/image/Overlays.module.css',
      '/src/features/editor/image/VectorTextPanes.module.css',
      '/src/features/editor/image/ToolCapsule.module.css',
    ]) {
      expect(loadedPaths).toContain(expected);
    }

    const hasFloatingShell = editorCssModules.some(([, css]) => /\.floatingEditor\b/.test(css));
    expect(hasFloatingShell).toBe(true);

    const violations = editorCssModules.flatMap(([path, css]) =>
      (css.match(/\.floatingEditor\s+[^\s{,]/g) ?? []).map((match) => `${path}: ${match}`),
    );
    expect(violations).toEqual([]);
  });

  it('src/styles/tokens.css と docs/design/tokens.css が 1 バイト単位で一致する', () => {
    expect(appTokensRaw).toBe(docTokensRaw);
  });

  it('ja.editor.ml の利用者向け文言に内部実装用語が一切含まれない', () => {
    const allTexts: string[] = [
      t.ml.quickTrigger,
      t.ml.quickMenuLabel,
      t.ml.quickMenuTitle,
      t.ml.selectSubjectBtn,
      t.ml.selectPersonBtn,
      t.ml.removeBgBtn,
      t.ml.removeBgAppliedBtn,
      t.ml.removeBgReapplyTitle,
      t.ml.removeBgMenuItem,
      t.ml.cancelBtn,
      t.ml.cancelLabel,
      t.ml.emptySubject,
      t.ml.emptyPerson,
      t.ml.originForeground,
      t.ml.originPerson,
      t.ml.staleTag,
      t.ml.staleTitle,
      t.ml.staleBody,
      t.ml.regenerateMaskBtn,
      t.ml.dismissToast,
      ...Object.values(t.ml.running),
      ...Object.values(t.ml.disabledReasons),
    ];
    const forbidden = [
      'mask.refine',
      'Vision',
      'CoreML',
      '固定素材',
      'InputRole',
      'LayerKind',
      'image.blank',
      'mlMaskStale',
    ];
    for (const text of allTexts) {
      for (const word of forbidden) {
        expect(text).not.toContain(word);
      }
    }
  });

  it('Round-1 回帰（C1・C2・M1・M4・Minor 11）：.lockedFieldset は :disabled 限定、.stackActionsFieldset は全幅 flex、未定義トークン・生 2px・左レール接触・詳細度負けが 0 件', () => {
    const overlaysCssRaw = editorCssByPath['/src/features/editor/image/Overlays.module.css'] ?? '';

    // C1: .lockedFieldset 自体に pointer-events: none や opacity がなく、:disabled ルール側に限定されている
    const baseLockedMatch = allEditorCssRaw.match(/\.lockedFieldset\s*\{([^}]*)\}/);
    expect(baseLockedMatch).not.toBeNull();
    expect(baseLockedMatch![1]).not.toMatch(/pointer-events:\s*none/);
    expect(baseLockedMatch![1]).not.toMatch(/opacity:/);
    const disabledLockedMatch = allEditorCssRaw.match(/\.lockedFieldset:disabled\s*\{([^}]*)\}/);
    expect(disabledLockedMatch).not.toBeNull();
    expect(disabledLockedMatch![1]).toMatch(/pointer-events:\s*none/);

    // C2: .stackActionsFieldset が flex: 1; width: 100% を持つ
    const stackFsMatch = allEditorCssRaw.match(/\.stackActionsFieldset\s*\{([^}]*)\}/);
    expect(stackFsMatch).not.toBeNull();
    expect(stackFsMatch![1]).toMatch(/display:\s*flex/);
    expect(stackFsMatch![1]).toMatch(/flex:\s*1/);
    expect(stackFsMatch![1]).toMatch(/width:\s*100%/);

    // M1: 未定義トークン --weight-medium ゼロ＆.mlOriginChip/.staleIcon に生 2px ゼロ
    expect(allEditorCssRaw).not.toContain('--weight-medium');
    const originChipMatch = allEditorCssRaw.match(/\.mlOriginChip\s*\{([^}]*)\}/);
    expect(originChipMatch).not.toBeNull();
    expect(originChipMatch![1]).not.toContain('2px');
    const staleIconMatch = allEditorCssRaw.match(/\.staleIcon\s*\{([^}]*)\}/);
    expect(staleIconMatch).not.toBeNull();
    expect(staleIconMatch![1]).not.toContain('2px');

    // M4: .stageBannerStack / .stageToastWrap は left: 64px（.toolRail 56px + 8px 余白）＆同一モジュールの狭窓 @media で [data-floating-open='true'] にも優先される
    const bannerStackMatch = overlaysCssRaw.match(/\.stageBannerStack\s*\{([^}]*)\}/);
    expect(bannerStackMatch).not.toBeNull();
    expect(bannerStackMatch![1]).toMatch(/left:\s*64px/);
    const toastWrapMatch = overlaysCssRaw.match(/\.stageToastWrap\s*\{([^}]*)\}/);
    expect(toastWrapMatch).not.toBeNull();
    expect(toastWrapMatch![1]).toMatch(/left:\s*64px/);
    const narrowMediaIdx = overlaysCssRaw.lastIndexOf('@media (max-width: 1120px)');
    expect(narrowMediaIdx).toBeGreaterThan(overlaysCssRaw.indexOf('.stageToastWrap'));
    const narrowMedia = overlaysCssRaw.slice(narrowMediaIdx);
    expect(narrowMedia).toContain(".stageToastWrap[data-floating-open='true']");

    // Minor 11: .capsuleInlineFieldset に justify-content: inherit
    const capFsMatch = allEditorCssRaw.match(/\.capsuleInlineFieldset\s*\{([^}]*)\}/);
    expect(capFsMatch).not.toBeNull();
    expect(capFsMatch![1]).toMatch(/justify-content:\s*inherit/);
  });

  it('Round-1 回帰（M3・M5・M6・M7・Minor 10/12）：状態アイコン＆alert、欠損レイヤー背景フォールバック拒否、選択仮プレビュー解除、input フォーカス時 mlBusy Esc＆UnsavedSheet 保存抑止、ArrowUp・折りたたみボタン', async () => {
    const groupLayer = makeLayer(5, { kind: 'isolatedGroup', name: 'グループ' });
    const childLayer = makeLayer(6, { kind: 'image', parent: 5, name: '子画像' });
    const nodes: EditNodeDto[] = [
      {
        id: 1,
        op: 'color.exposure',
        v: 1,
        enabled: true,
        inputs: [],
        params: { ev: 0 },
        log: null,
      },
    ];
    await openMlEditor({
      nodes,
      layers: makeTree([groupLayer, childLayer]),
      status: { rev: 2, head: 2, dirty: true, canUndo: true },
      selection: makeSelection({ provisional: true }),
    });

    // M5: 存在しない explicitTarget layer ID は背景へフォールバックせず即 false
    expect(await act(() => runMlRemoveBackground({ type: 'layer', node: 9999 }))).toBe(false);
    expect(mlRemoveBackgroundEdit).not.toHaveBeenCalled();

    // M6: selection.provisional / colorRangeLive は ML 推論前に selectionOpEdit(cancelPreview) で解除
    const callOrder: string[] = [];
    vi.mocked(selectionOpEdit).mockImplementationOnce(async (_s, op) => {
      callOrder.push(`sel:${op.type}`);
      return { type: 'shown', selection: makeSelection({ provisional: false }) };
    });
    const pend = deferred<Awaited<ReturnType<typeof mlSelectEdit>>>();
    vi.mocked(mlSelectEdit).mockImplementationOnce(() => {
      callOrder.push('ml:select');
      return pend.promise;
    });
    act(() => {
      useImageStore.setState({ colorRangeLive: true });
    });

    // グループ折りたたみボタンと EditorCanvas・EditorSheets・input を描画
    const view = render(
      <>
        <input data-testid="focused-input" />
        <EditorCanvas />
        <ImageLayersPanel />
        <EditorSheets />
      </>,
    );

    let runPromise!: Promise<EditSelectionDto | null>;
    act(() => {
      runPromise = runMlSelect('vision.foreground/1');
    });
    await waitFor(() => {
      expect(useEditorStore.getState().mlBusy).toBe(true);
    });
    expect(callOrder).toEqual(['sel:cancelPreview', 'ml:select']);
    expect(useImageStore.getState().colorRangeLive).toBe(false);

    // Minor 12: mlBusy 中はグループ折りたたみボタンも disabled
    const chevBtn = screen.getByRole('button', {
      name: t.layers.toggleGroupFold('グループ', true),
    });
    expect(chevBtn).toBeDisabled();

    // M7: openSavePreset / removeNode は mlBusy 中に状態を変えない
    act(() => {
      useEditorStore.setState({ selected: 1 });
    });
    openSavePreset();
    expect(useEditorStore.getState().sheet).toBeNull();
    removeNode(1);
    expect(useEditorStore.getState().selected).toBe(1);
    expect(stepEdit).not.toHaveBeenCalled();

    // M7: input フォーカス残存中でも mlBusy 中のメニュー再送 ⌘T は遮断し、Esc は cancelMlEdit を呼ぶ
    const inp = screen.getByTestId('focused-input');
    inp.focus();
    const replayedCmdT = new KeyboardEvent('keydown', {
      key: 't',
      metaKey: true,
      bubbles: true,
      cancelable: true,
    });
    markReplayed(replayedCmdT);
    Object.defineProperty(replayedCmdT, 'target', { value: inp });
    expect(handleEditorKey(replayedCmdT)).toBe(true);
    expect(useImageStore.getState().freeTransform).toBeNull();

    const escOnInput = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    Object.defineProperty(escOnInput, 'target', { value: inp });
    act(() => {
      expect(handleEditorKey(escOnInput)).toBe(true);
    });
    expect(cancelMlEdit).toHaveBeenCalledTimes(1);

    // M7: 未保存変更あり×mlBusy 中に UnsavedSheet を開くと「保存」は disabled＆answerUnsaved('save') もシートを閉じない
    act(() => {
      useEditorStore.setState({ sheet: { kind: 'unsaved', then: 'none' } });
    });
    const saveBtn = screen.getByRole('button', { name: t.save });
    expect(saveBtn).toBeDisabled();
    act(() => {
      answerUnsaved('save');
    });
    expect(useEditorStore.getState().sheet).toEqual({ kind: 'unsaved', then: 'none' });
    act(() => {
      answerUnsaved('cancel');
    });
    expect(useEditorStore.getState().sheet).toBeNull();

    await act(async () => {
      pend.resolve({ type: 'canceled' });
      await runPromise;
    });

    // M3: stageToast info=status+icon / warn=alert+assertive+icon
    act(() => {
      showStageToast(t.ml.emptySubject, 'info');
    });
    const infoToast = document.querySelector('[data-stage-toast="true"]') as HTMLElement;
    expect(infoToast).toHaveAttribute('role', 'status');
    expect(infoToast.querySelector('svg')).not.toBeNull();

    act(() => {
      showStageToast('失敗しました', 'warn');
    });
    const warnToast = document.querySelector('[data-stage-toast="true"]') as HTMLElement;
    expect(warnToast).toHaveAttribute('role', 'alert');
    expect(warnToast).toHaveAttribute('aria-live', 'assertive');
    expect(warnToast.querySelector('svg')).not.toBeNull();
    view.unmount();

    // Minor 10: MlQuickPopover 未フォーカス状態（menu 上）の ArrowUp は末尾有効項目へフォーカスし、[data-sheet] 表示中は Esc を奪わない
    act(() => {
      selectTool('selectRect');
      selectLayer(6, { openAdjust: false });
    });
    const tsView = render(<ToolSettings />);
    const trigger = screen.getByRole('button', { name: t.ml.quickTrigger });
    fireEvent.click(trigger);
    const menu = screen.getByRole('menu', { name: t.ml.quickMenuLabel });
    const items = within(menu).getAllByRole('menuitem');
    menu.focus();
    fireEvent.keyDown(menu, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(items[items.length - 1]);

    // [data-sheet] が存在する間は Esc で MlQuickPopover を閉じない
    const fakeSheet = document.createElement('div');
    fakeSheet.setAttribute('data-sheet', 'true');
    document.body.appendChild(fakeSheet);
    try {
      fireEvent.keyDown(window, { key: 'Escape' });
      expect(screen.getByRole('menu', { name: t.ml.quickMenuLabel })).toBeInTheDocument();
    } finally {
      fakeSheet.remove();
    }
    tsView.unmount();
  });
});
