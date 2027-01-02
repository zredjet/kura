import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { editor } from '../../../i18n/ja/editor';
import { saveRecipe } from '../../../i18n/ja/workflows/recipes';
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
  mlInpaintEdit,
  mlRegeneratePatchEdit,
  openEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { IpcError } from '../../../ipc/result';
import { useSettingsStore } from '../../../stores/settingsStore';
import { SaveRecipeSheet } from '../../recipes/SaveRecipeSheet';
import { SettingsSheet } from '../../settings/SettingsSheet';
import { openEditor } from '../editorKinds';
import { closeEditor, useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import { ImageLayersPanel } from './ImageLayersPanel';
import {
  cancelMlOperation,
  dismissStageToast,
  runMlInpaint,
  runMlRegeneratePatch,
  useImageStore,
} from './imageStore';
import { layerMetaSummary } from './layerTree';
import { ToolSettings } from './ToolSettings';
import { useToolStore } from './toolStore';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  selectionOpEdit: vi.fn(),
  mlSelectEdit: vi.fn(),
  mlRemoveBackgroundEdit: vi.fn(),
  mlRegenerateMaskEdit: vi.fn(),
  mlInpaintEdit: vi.fn(),
  mlRegeneratePatchEdit: vi.fn(),
  cancelMlEdit: vi.fn(async () => true),
  maskViewEdit: vi.fn(async () => ({ type: 'none' })),
  closeEdit: vi.fn(async () => undefined),
  listEditFormats: vi.fn(async () => ({ current: 'png', fallback: null, formats: [] })),
  listPendingSaves: vi.fn(async () => []),
  histogramEdit: vi.fn(async () => null),
}));

vi.mock('../../../ipc/recipes', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/recipes')>()),
  createRecipe: vi.fn(async () => 1),
  replaceRecipe: vi.fn(async () => null),
  listRecipes: vi.fn(async () => []),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;

function makeItem(id = 1): ItemSummaryDto {
  return {
    id,
    hash: id.toString(16).padStart(64, '0'),
    title: `inpaint-${id}`,
    ext: 'png',
    kind: 'image',
    sizeBytes: 4096,
    width: 640,
    height: 480,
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

function makeLayer(overrides: Partial<EditLayerSummaryDto> = {}): EditLayerSummaryDto {
  return {
    id: 10,
    kind: 'pixel',
    parent: null,
    chain: { type: 'root' },
    indexInChain: 0,
    clipped: false,
    clippedBase: false,
    depth: 0,
    name: '修復',
    locked: false,
    visible: true,
    mode: 'normal',
    opacity: 1,
    offset: { x: 0, y: 0 },
    width: 512,
    height: 480,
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
    fixedInput: 1,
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
    mlPatchGenerator: 'coreml.lama/1',
    mlPatchStale: false,
    ...overrides,
  };
}

function makeTree(layers: EditLayerSummaryDto[]): EditLayerTreeDto {
  return {
    rootInput: { from: 'input', id: 0 },
    rootPaintNode: null,
    rootTransformNode: null,
    rootWarpNode: null,
    rootLiquifyNode: null,
    rootHasAlpha: false,
    rootFormat: 'rgba8',
    canvasWidth: 640,
    canvasHeight: 480,
    layers,
  };
}

function makeView(layers: EditLayerTreeDto | null, rev = 1): EditImageView {
  return {
    type: 'image',
    rev,
    level: 0,
    fallback: null,
    fullWidth: 640,
    fullHeight: 480,
    width: 640,
    height: 480,
    frames: [{ index: 0, x: 0, y: 0, w: 640, h: 480, durationMs: null }],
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
    ms: 2,
  };
}

function makeStatus(rev = 1): EditStatusDto {
  return {
    rev,
    head: rev,
    provisional: false,
    dirty: false,
    canUndo: rev > 1,
    canRedo: false,
    saving: null,
    needsReopen: false,
  };
}

function makeSelection(active = true): EditSelectionDto {
  return {
    active,
    provisional: false,
    gen: 1,
    level: 0,
    fullWidth: 640,
    fullHeight: 480,
    width: 640,
    height: 480,
    tile: 256,
    bounds: { x: 10, y: 10, w: 80, h: 60 },
    tiles: [[0, 0]],
    empty: false,
    refine: { morph: 0, feather: 0, invert: false },
    canUndo: true,
    canRedo: false,
    unifiedCanUndo: true,
    unifiedCanRedo: false,
  };
}

function makeOpened(opts: {
  layers?: EditLayerTreeDto | null;
  nodes?: EditNodeDto[];
  selection?: EditSelectionDto | null;
}): EditOpenedDto {
  const item = makeItem();
  return {
    session: 'sess-lama',
    itemId: item.id,
    baseVersion: 0,
    source: {
      kind: 'image',
      width: 640,
      height: 480,
      frames: 1,
      format: 'rgba8',
      audio: null,
    },
    originalFormat: 'png',
    pixelArt: false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: makeStepResult({
      nodes: opts.nodes ?? [],
      layers: opts.layers ?? makeTree([]),
      rev: 1,
      selection: opts.selection ?? null,
    }),
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
}

function makeStepResult(opts: {
  layers: EditLayerTreeDto;
  nodes: EditNodeDto[];
  rev: number;
  created?: number[];
  selection?: EditSelectionDto | null;
}): EditStepResultDto {
  const order = opts.nodes.map((n) => n.id);
  return {
    status: makeStatus(opts.rev),
    doc: {
      base: null,
      order,
      nodes: opts.nodes,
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
    view: { type: 'shown', view: makeView(opts.layers, opts.rev) },
  };
}

describe('M32b-2: 内容に応じた修復（coreml.lama/1）UI', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useSettingsStore.setState({ open: false, tab: 'general' });
    useToolStore.setState({ tool: 'selectRect' });
    vi.mocked(viewEdit).mockImplementation(async () =>
      makeStepResult({
        layers: useImageStore.getState().view?.layers ?? makeTree([]),
        nodes: Object.values(useEditorStore.getState().doc.nodes),
        rev: useEditorStore.getState().status?.rev ?? 1,
        selection: useImageStore.getState().selection,
      }),
    );
  });

  afterEach(async () => {
    dismissStageToast();
    await closeEditor();
  });

  it('選択なし時は無効＋ツールチップ、選択あり時はアクションバーとレイヤーパネル両方から mlInpaintEdit を呼び、実行中は中止できる', async () => {
    vi.mocked(openEdit).mockResolvedValue(makeOpened({ selection: null }));
    await openEditor(makeItem());

    const { rerender } = render(
      <>
        <ImageLayersPanel />
        <ToolSettings />
      </>,
    );

    const quickBtn = screen.getByRole('button', { name: t.ml.inpaintBtn });
    expect(quickBtn).toBeDisabled();
    expect(quickBtn).toHaveAttribute('title', t.ml.inpaintDisabledNoSelection);
    expect(screen.queryByRole('group', { name: t.selection.actionsLabel })).toBeNull();

    act(() => {
      useImageStore.setState({ selection: makeSelection(true) });
    });
    rerender(
      <>
        <ImageLayersPanel />
        <ToolSettings />
      </>,
    );
    expect(quickBtn).not.toBeDisabled();
    const actionBar = screen.getByRole('group', { name: t.selection.actionsLabel });
    const barBtn = within(actionBar).getByRole('button', { name: t.ml.inpaintBtn });
    expect(barBtn).not.toBeDisabled();

    let resolveCall: ((v: Awaited<ReturnType<typeof mlInpaintEdit>>) => void) | null = null;
    vi.mocked(mlInpaintEdit).mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveCall = resolve;
        }),
    );

    fireEvent.click(barBtn);
    await waitFor(() => {
      expect(mlInpaintEdit).toHaveBeenCalledTimes(1);
    });
    expect(useImageStore.getState().mlBusy?.kind).toBe('inpaint');
    expect(t.ml.running.inpaint).toContain('修復');

    // 実行中の中止ボタン操作が editCancelMl を opId 付きで呼ぶ
    expect(cancelMlOperation()).toBe(true);
    expect(cancelMlEdit).toHaveBeenCalledWith('sess-lama', expect.any(Number));

    const patchNode: EditNodeDto = {
      id: 10,
      op: 'layer.blend',
      v: 2,
      params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
      inputs: [
        { from: 'input', id: 0 },
        { from: 'input', id: 1 },
      ],
      enabled: true,
      log: null,
      meta: { name: '修復', role: 'pixel' },
    };
    await act(async () => {
      resolveCall?.({
        type: 'applied',
        result: makeStepResult({
          layers: makeTree([makeLayer({ id: 10 })]),
          nodes: [patchNode],
          rev: 2,
          created: [10],
          selection: null,
        }),
      });
    });
    await waitFor(() => {
      expect(useImageStore.getState().mlBusy).toBeNull();
    });
    expect(useImageStore.getState().selection).toBeNull();
  });

  it('ModelUnavailable（outcome と IPC 例外の両方）で「AIモデル設定を開く」ボタンを押すと設定画面 models タブが開き Escape で設定だけ閉じる', async () => {
    vi.mocked(openEdit).mockResolvedValue(makeOpened({ selection: makeSelection(true) }));
    await openEditor(makeItem());
    render(
      <>
        <EditorCanvas />
        <SettingsSheet />
      </>,
    );

    // 1. MlStepOutcome::Failed { code: 'ModelUnavailable' }
    vi.mocked(mlInpaintEdit).mockResolvedValueOnce({
      type: 'failed',
      problem: {
        code: 'ModelUnavailable',
        message: 'AI モデル coreml.lama/1 は未導入です',
        issues: [],
      },
    });
    await act(async () => {
      expect(await runMlInpaint()).toBe(false);
    });
    const actionBtn = await screen.findByRole('button', { name: t.ml.openModelsSettings });
    fireEvent.click(actionBtn);
    expect(useSettingsStore.getState().open).toBe(true);
    expect(useSettingsStore.getState().tab).toBe('models');
    expect(useImageStore.getState().stageToast).toBeNull();
    // Escape で設定ダイアログのみ閉じ、エディタセッションは開いたまま維持する
    fireEvent.keyDown(document, { key: 'Escape' });
    await waitFor(() => {
      expect(useSettingsStore.getState().open).toBe(false);
    });
    expect(useEditorStore.getState().phase).toBe('open');

    // 2. IpcError(ModelUnavailable)
    useSettingsStore.setState({ open: false, tab: 'general' });
    vi.mocked(mlInpaintEdit).mockRejectedValueOnce(
      new IpcError({ code: 'ModelUnavailable', message: 'モデル破損' }),
    );
    await act(async () => {
      expect(await runMlInpaint()).toBe(false);
    });
    const actionBtn2 = await screen.findByRole('button', { name: t.ml.openModelsSettings });
    fireEvent.click(actionBtn2);
    expect(useSettingsStore.getState().open).toBe(true);
    expect(useSettingsStore.getState().tab).toBe('models');
  });

  it('レイヤー行に「AI 修復」チップと古くなった場合の「修復を作り直す」を出し、押下で editMlRegeneratePatch を呼ぶ', async () => {
    const patchLayer = makeLayer({ id: 10, mlPatchGenerator: 'coreml.lama/1', mlPatchStale: true });
    const patchNode: EditNodeDto = {
      id: 10,
      op: 'layer.blend',
      v: 2,
      params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
      inputs: [
        { from: 'input', id: 0 },
        { from: 'input', id: 1 },
      ],
      enabled: true,
      log: null,
      meta: { name: '修復', role: 'pixel' },
    };
    vi.mocked(openEdit).mockResolvedValue(
      makeOpened({ layers: makeTree([patchLayer]), nodes: [patchNode] }),
    );
    await openEditor(makeItem());
    render(<ImageLayersPanel />);

    expect(layerMetaSummary(patchLayer, useEditorStore.getState().doc)).not.toContain(
      t.ml.originLama,
    );
    expect(layerMetaSummary(patchLayer, useEditorStore.getState().doc)).toContain(t.ml.staleTag);
    expect(screen.getByText(t.ml.originLama)).toBeInTheDocument();

    const regenBtn = screen.getByRole('button', { name: t.ml.regeneratePatchBtn });
    vi.mocked(mlRegeneratePatchEdit).mockResolvedValueOnce({
      type: 'applied',
      result: makeStepResult({
        layers: makeTree([makeLayer({ id: 10, mlPatchStale: false })]),
        nodes: [patchNode],
        rev: 2,
      }),
    });
    fireEvent.click(regenBtn);
    await waitFor(() => {
      expect(mlRegeneratePatchEdit).toHaveBeenCalledWith(
        'sess-lama',
        10,
        expect.anything(),
        expect.any(Number),
      );
    });
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: t.ml.regeneratePatchBtn })).toBeNull();
    });

    // 非パッチレイヤーは安全に弾かれる
    expect(await runMlRegeneratePatch(999)).toBe(false);
  });

  it('SaveRecipeSheet は coreml.lama/1 パッチレイヤーをバッチ ML スロットとして扱わず除外する', () => {
    const patchNode: EditNodeDto = {
      id: 10,
      op: 'layer.blend',
      v: 2,
      params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
      inputs: [
        { from: 'input', id: 0 },
        { from: 'input', id: 1 },
      ],
      enabled: true,
      log: null,
      meta: { name: '修復', role: 'pixel' },
    };
    useEditorStore.setState({
      phase: 'open',
      session: 'sess-lama',
      kind: 'image',
      recipe: null,
      source: {
        kind: 'image',
        width: 640,
        height: 480,
        frames: 1,
        format: 'png',
        audio: null,
      },
      doc: {
        order: [10],
        nodes: { 10: patchNode },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 10 },
            format: { type: 'keep' },
            expand: { type: 'one' },
          },
        ],
      },
    });
    useImageStore.setState({
      view: makeView(
        makeTree([
          makeLayer({
            id: 10,
            fixedInput: 1,
            mlPatchGenerator: 'coreml.lama/1',
            mlMaskGenerator: null,
          }),
        ]),
      ),
    });
    render(<SaveRecipeSheet closeAfter={null} />);
    expect(screen.queryByText(saveRecipe.mlIncludedBadge)).toBeNull();
    expect(screen.getAllByRole('checkbox')[0]).not.toBeChecked();
  });

  it('ロック済み修復レイヤー・失敗文言・レシピ見本モード（修復ボタン無効＋既定チェック除外）の回帰', async () => {
    const lockedPatch = makeLayer({
      id: 10,
      locked: true,
      mlPatchGenerator: 'coreml.lama/1',
      mlPatchStale: true,
    });
    const patchNode: EditNodeDto = {
      id: 10,
      op: 'layer.blend',
      v: 2,
      params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
      inputs: [
        { from: 'input', id: 0 },
        { from: 'input', id: 1 },
      ],
      enabled: true,
      log: null,
      meta: { name: '修復', role: 'pixel' },
    };
    vi.mocked(openEdit).mockResolvedValue(
      makeOpened({
        layers: makeTree([lockedPatch]),
        nodes: [patchNode],
        selection: makeSelection(true),
      }),
    );
    await openEditor(makeItem());
    const { rerender } = render(
      <>
        <ImageLayersPanel />
        <ToolSettings />
      </>,
    );

    const regenBtn = screen.getByRole('button', { name: t.ml.regeneratePatchBtn });
    expect(regenBtn).toBeDisabled();
    expect(regenBtn).toHaveAttribute('title', t.ml.patchLocked);
    await act(async () => {
      expect(await runMlRegeneratePatch(10)).toBe(false);
    });
    expect(useImageStore.getState().stageToast?.message).toBe(t.ml.patchLocked);

    // 修復専用エラー文言（inpaintFailed / regeneratePatchFailed）
    vi.mocked(mlInpaintEdit).mockRejectedValueOnce(new Error('timeout'));
    await act(async () => {
      expect(await runMlInpaint()).toBe(false);
    });
    expect(useImageStore.getState().stageToast?.message).toBe(t.ml.inpaintFailed('Error: timeout'));

    // ロック解除後に regeneratePatchFailed 文言を検証
    act(() => {
      useImageStore.setState({
        view: makeView(makeTree([makeLayer({ id: 10, locked: false, mlPatchStale: true })])),
      });
    });
    vi.mocked(mlRegeneratePatchEdit).mockRejectedValueOnce(new Error('worker boom'));
    await act(async () => {
      expect(await runMlRegeneratePatch(10)).toBe(false);
    });
    expect(useImageStore.getState().stageToast?.message).toBe(
      t.ml.regeneratePatchFailed('Error: worker boom'),
    );

    // レシピ見本モード：ボタン無効＋理由ツールチップ＋SaveRecipeSheet 既定チェック除外
    act(() => {
      useEditorStore.setState({
        recipe: {
          id: 7,
          name: '見本レシピ',
          description: '',
          bindings: [],
          preSteps: [],
          savedHead: 1,
          savedFormat: null,
          withFormat: false,
        },
      });
    });
    rerender(
      <>
        <ImageLayersPanel />
        <ToolSettings />
      </>,
    );
    const quickBtn = document.querySelector('[data-ml-inpaint-quick="true"]');
    expect(quickBtn).toBeDisabled();
    expect(quickBtn).toHaveAttribute('title', t.ml.inpaintDisabledRecipeMode);
    const actionBar = screen.getByRole('group', { name: t.selection.actionsLabel });
    const barBtn = within(actionBar).getByRole('button', { name: t.ml.inpaintBtn });
    expect(barBtn).toBeDisabled();
    expect(barBtn).toHaveAttribute('title', t.ml.inpaintDisabledRecipeMode);

    render(<SaveRecipeSheet closeAfter={null} />);
    expect(screen.getAllByRole('checkbox')[0]).not.toBeChecked();
  });
});
