import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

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
  mlInpaintEdit,
  mlSamEndEdit,
  mlSamSelectEdit,
  openEdit,
  selectionOpEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { IpcError } from '../../../ipc/result';
import { useSettingsStore } from '../../../stores/settingsStore';
import { handleEditorKey } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { closeEditor, editorRedo, editorUndo, useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import { ImageMaskPane } from './ImageMaskPane';
import { ImageToolRail } from './ImageToolRail';
import {
  addSamPoint,
  clearSelection,
  dismissStageToast,
  editorController,
  mlMaskOriginLabel,
  removeSamPoint,
  SAM_MAX_POINTS,
  selectTool,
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
  mlSamSelectEdit: vi.fn(),
  mlSamEndEdit: vi.fn(),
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

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;

function makeItem(id = 1): ItemSummaryDto {
  return {
    id,
    hash: id.toString(16).padStart(64, '0'),
    title: `sam-${id}`,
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
    kind: 'image',
    parent: null,
    chain: { type: 'root' },
    indexInChain: 0,
    clipped: false,
    clippedBase: false,
    depth: 0,
    name: '背景',
    locked: false,
    visible: true,
    mode: 'normal',
    opacity: 1,
    offset: { x: 0, y: 0 },
    width: 640,
    height: 480,
    format: 'rgba8',
    opNode: null,
    opName: null,
    maskNode: 11,
    hasMask: true,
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
    mlMaskGenerator: 'coreml.sam2/1',
    mlMaskStale: false,
    mlPatchGenerator: null,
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

function makeSelection(gen = 1, active = true): EditSelectionDto {
  return {
    active,
    provisional: false,
    gen,
    level: 0,
    fullWidth: 640,
    fullHeight: 480,
    width: 640,
    height: 480,
    tile: 256,
    bounds: active ? { x: 40, y: 30, w: 120, h: 90 } : null,
    tiles: active ? [[0, 0]] : [],
    empty: !active,
    refine: { morph: 0, feather: 0, invert: false },
    canUndo: active,
    canRedo: false,
    unifiedCanUndo: active,
    unifiedCanRedo: false,
  };
}

function makeStepResult(opts: {
  layers?: EditLayerTreeDto;
  nodes?: EditNodeDto[];
  rev?: number;
  selection?: EditSelectionDto | null;
}): EditStepResultDto {
  const nodes = opts.nodes ?? [];
  const order = nodes.map((n) => n.id);
  const rev = opts.rev ?? 1;
  return {
    status: makeStatus(rev),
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
    created: [],
    rejected: null,
    notices: [],
    selection: opts.selection ?? null,
    view: { type: 'shown', view: makeView(opts.layers ?? makeTree([]), rev) },
  };
}

function makeOpened(
  opts: {
    layers?: EditLayerTreeDto;
    nodes?: EditNodeDto[];
    recipe?: EditOpenedDto['recipe'];
  } = {},
): EditOpenedDto {
  const item = makeItem();
  return {
    session: '0123456789abcdef0123456789abcdef',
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
      layers: opts.layers ?? makeTree([]),
      nodes: opts.nodes ?? [],
      rev: 1,
      selection: null,
    }),
    recipe: opts.recipe ?? null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
}

function mockCanvasRect(el: HTMLElement) {
  vi.spyOn(el, 'getBoundingClientRect').mockReturnValue({
    x: 0,
    y: 0,
    left: 0,
    top: 0,
    right: 640,
    bottom: 480,
    width: 640,
    height: 480,
    toJSON: () => ({}),
  } as DOMRect);
}

describe('M32b-3: AI クリック選択（coreml.sam2/1）UI', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useSettingsStore.setState({ open: false, tab: 'general' });
    useToolStore.setState({ tool: 'selectRect', selectionCombine: 'replace' });
    vi.mocked(openEdit).mockResolvedValue(makeOpened());
    vi.mocked(stepEdit).mockResolvedValue(makeStepResult({}));
    vi.mocked(viewEdit).mockResolvedValue(makeStepResult({}));
    vi.mocked(selectionOpEdit).mockResolvedValue({
      type: 'shown',
      selection: makeSelection(99, false),
    });
    let gen = 0;
    vi.mocked(mlSamSelectEdit).mockImplementation(async () => ({
      type: 'applied',
      selection: makeSelection(++gen, true),
    }));
    vi.mocked(mlSamEndEdit).mockImplementation(async (_session, restoreBase) =>
      makeSelection(++gen, !restoreBase),
    );
  });

  afterEach(async () => {
    dismissStageToast();
    await closeEditor();
  });

  it('左クリックで正例(+)・⌥クリック／右クリックで負例(−)を追加し、ピンクリックで削除できる', async () => {
    await openEditor(makeItem());
    const { container } = render(
      <>
        <EditorCanvas />
        <ToolSettings />
      </>,
    );
    const host = container.querySelector('[data-cursor]') as HTMLElement;
    const canvas = screen.getByRole('img', { name: t.canvasOf('sam-1') });
    mockCanvasRect(host);
    editorController()?.resize(640, 480, 1);
    editorController()?.actualSize();

    act(() => {
      selectTool('sam');
    });
    expect(host).toHaveAttribute('data-cursor', 'sam');

    // 左クリック -> 正例 (+)
    const ctrl = editorController()!;
    const p1x = ctrl.transform.ox + 120 * ctrl.transform.zoom;
    const p1y = ctrl.transform.oy + 100 * ctrl.transform.zoom;
    fireEvent.pointerDown(canvas, { button: 0, clientX: p1x, clientY: p1y });

    await waitFor(() => expect(mlSamSelectEdit).toHaveBeenCalledTimes(1));
    expect(mlSamSelectEdit).toHaveBeenLastCalledWith(
      '0123456789abcdef0123456789abcdef',
      [{ x: 120, y: 100, positive: true }],
      'replace',
      expect.any(Object),
      expect.any(Number),
    );
    expect(useImageStore.getState().samPoints).toEqual([{ x: 120, y: 100, positive: true }]);
    expect(container.querySelectorAll('[data-sam-pin="positive"]')).toHaveLength(1);

    // Option+クリック -> 負例 (−)（selectionCombine を 'subtract' に汚染しない）
    const p2x = ctrl.transform.ox + 260 * ctrl.transform.zoom;
    const p2y = ctrl.transform.oy + 180 * ctrl.transform.zoom;
    fireEvent.pointerDown(canvas, { button: 0, altKey: true, clientX: p2x, clientY: p2y });

    await waitFor(() => expect(mlSamSelectEdit).toHaveBeenCalledTimes(2));
    expect(mlSamSelectEdit).toHaveBeenLastCalledWith(
      '0123456789abcdef0123456789abcdef',
      [
        { x: 120, y: 100, positive: true },
        { x: 260, y: 180, positive: false },
      ],
      'replace',
      expect.any(Object),
      expect.any(Number),
    );

    // 右クリック -> 負例 (−) ＋コンテキストメニュー抑止
    const p3x = ctrl.transform.ox + 340 * ctrl.transform.zoom;
    const p3y = ctrl.transform.oy + 220 * ctrl.transform.zoom;
    fireEvent.pointerDown(canvas, { button: 2, clientX: p3x, clientY: p3y });
    const ctxEv = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
    canvas.dispatchEvent(ctxEv);
    expect(ctxEv.defaultPrevented).toBe(true);

    await waitFor(() => expect(mlSamSelectEdit).toHaveBeenCalledTimes(3));
    expect(useImageStore.getState().samPoints).toHaveLength(3);
    expect(container.querySelectorAll('[data-sam-pin="positive"]')).toHaveLength(1);
    expect(container.querySelectorAll('[data-sam-pin="negative"]')).toHaveLength(2);
    expect(container.querySelector('[data-sam-count="true"]')).toHaveTextContent(
      '3 / 14（+1 / −2）',
    );

    // 既存ピンをクリックすると該当点のみ削除して再推論する
    const firstNegPin = container.querySelectorAll('[data-sam-pin="negative"]')[0]!;
    fireEvent.click(firstNegPin);
    await waitFor(() => expect(mlSamSelectEdit).toHaveBeenCalledTimes(4));
    expect(useImageStore.getState().samPoints).toEqual([
      { x: 120, y: 100, positive: true },
      { x: 340, y: 220, positive: false },
    ]);
  });

  it('最大 14 点上限を強制し、15 点目を拒否して上限ヒントを表示する', async () => {
    await openEditor(makeItem());
    const { container } = render(
      <>
        <EditorCanvas />
        <ToolSettings />
      </>,
    );
    act(() => {
      selectTool('sam');
    });

    for (let i = 0; i < SAM_MAX_POINTS; i++) {
      await act(async () => {
        await addSamPoint(10 + i * 20, 40, i % 2 === 0);
      });
    }
    expect(mlSamSelectEdit).toHaveBeenCalledTimes(SAM_MAX_POINTS);
    expect(useImageStore.getState().samPoints).toHaveLength(SAM_MAX_POINTS);
    expect(container.querySelector('[data-sam-hint="true"]')).toHaveTextContent(
      t.ml.samMaxPointsHint,
    );

    // 15 点目は追加されず IPC も発火しない
    await act(async () => {
      const res = await addSamPoint(500, 300, true);
      expect(res).toBeNull();
    });
    expect(mlSamSelectEdit).toHaveBeenCalledTimes(SAM_MAX_POINTS);
    expect(useImageStore.getState().samPoints).toHaveLength(SAM_MAX_POINTS);
    expect(useImageStore.getState().stageToast?.message).toBe(t.ml.samMaxPointsHint);
  });

  it('1点戻す・点をクリア・確定（マーチングアンツ保持のまま LaMa 修復可能）・ツール切替クリア', async () => {
    await openEditor(makeItem());
    render(<ToolSettings />);
    act(() => {
      selectTool('sam');
    });

    await act(async () => {
      await addSamPoint(80, 90, true);
    });
    await act(async () => {
      await addSamPoint(180, 190, false);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(2);

    // [1点戻す]
    fireEvent.click(screen.getByRole('button', { name: t.ml.samUndoPoint }));
    await waitFor(() => expect(useImageStore.getState().samPoints).toHaveLength(1));
    expect(mlSamSelectEdit).toHaveBeenCalledTimes(3);

    // [確定] -> 一時ピンはクリアされ sam から抜けるが、選択範囲は保持されて「内容に応じて修復」がすぐ押せる
    fireEvent.click(screen.getByRole('button', { name: t.ml.samConfirm }));
    expect(useImageStore.getState().samPoints).toHaveLength(0);
    expect(useToolStore.getState().tool).toBe('selectRect');
    expect(useImageStore.getState().selection?.active).toBe(true);

    vi.mocked(mlInpaintEdit).mockResolvedValueOnce({
      type: 'applied',
      result: makeStepResult({ rev: 2 }),
    });
    const actionBar = screen.getByRole('group', { name: t.selection.actionsLabel });
    fireEvent.click(within(actionBar).getByRole('button', { name: t.ml.inpaintBtn }));
    await waitFor(() => expect(mlInpaintEdit).toHaveBeenCalledTimes(1));

    // 再び sam で点を打ってから [点をクリア] -> ピン消去＋ mlSamEndEdit(restoreBase=true) で S0 復元
    act(() => {
      selectTool('sam');
    });
    await act(async () => {
      await addSamPoint(100, 100, true);
    });
    vi.mocked(mlSamEndEdit).mockClear();
    fireEvent.click(screen.getByRole('button', { name: t.ml.samClearPoints }));
    expect(useImageStore.getState().samPoints).toHaveLength(0);
    await waitFor(() =>
      expect(mlSamEndEdit).toHaveBeenCalledWith(
        '0123456789abcdef0123456789abcdef',
        true,
        expect.any(Object),
      ),
    );

    // 別ツールへ切り替えると一時ピンはクリアされ mlSamEndEdit(restoreBase=false) で選択保持終了
    await act(async () => {
      await addSamPoint(120, 120, true);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(1);
    vi.mocked(mlSamEndEdit).mockClear();
    act(() => {
      selectTool('move');
    });
    expect(useImageStore.getState().samPoints).toHaveLength(0);
    await waitFor(() =>
      expect(mlSamEndEdit).toHaveBeenCalledWith(
        '0123456789abcdef0123456789abcdef',
        false,
        expect.any(Object),
      ),
    );
  });

  it('ModelUnavailable で「AIモデル設定を開く」を表示し、クリックで settingsStore models タブを開く', async () => {
    await openEditor(makeItem());
    render(<EditorCanvas />);
    act(() => {
      selectTool('sam');
    });

    vi.mocked(mlSamSelectEdit).mockResolvedValueOnce({
      type: 'failed',
      problem: {
        code: 'ModelUnavailable',
        message: 'SAM 2.1 モデルが未導入です',
        issues: [],
      },
    });

    await act(async () => {
      await addSamPoint(150, 150, true);
    });

    // 失敗時は未適用の仮ピンをロールバック
    expect(useImageStore.getState().samPoints).toHaveLength(0);

    const openBtn = await screen.findByRole('button', { name: t.ml.openModelsSettings });
    fireEvent.click(openBtn);
    expect(useSettingsStore.getState().open).toBe(true);
    expect(useSettingsStore.getState().tab).toBe('models');

    // IpcError('ModelUnavailable') 経路も同様
    useSettingsStore.setState({ open: false, tab: 'general' });
    vi.mocked(mlSamSelectEdit).mockRejectedValueOnce(
      new IpcError({
        code: 'ModelUnavailable',
        message: 'SAM 2.1 モデルファイルが破損しています',
      }),
    );
    await act(async () => {
      await addSamPoint(200, 200, true);
    });
    const openBtn2 = await screen.findByRole('button', { name: t.ml.openModelsSettings });
    fireEvent.click(openBtn2);
    expect(useSettingsStore.getState().open).toBe(true);
    expect(useSettingsStore.getState().tab).toBe('models');
  });

  it('推論中の Esc で op_id 指定の edit_cancel_ml を送り、待機中の Esc で指定点をクリアする', async () => {
    await openEditor(makeItem());
    let resolveSam!: (v: Awaited<ReturnType<typeof mlSamSelectEdit>>) => void;
    vi.mocked(mlSamSelectEdit).mockImplementationOnce(
      () => new Promise((resolve) => (resolveSam = resolve)),
    );
    render(<EditorCanvas />);
    act(() => {
      selectTool('sam');
    });

    const p = addSamPoint(110, 110, true);
    await waitFor(() => expect(useImageStore.getState().mlBusy?.kind).toBe('selectSam'));
    const opSeq = useImageStore.getState().mlBusy!.seq;
    expect(screen.getByText(t.ml.running.selectSam)).toBeInTheDocument();

    act(() => {
      handleEditorKey(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(cancelMlEdit).toHaveBeenCalledWith('0123456789abcdef0123456789abcdef', opSeq);

    resolveSam({ type: 'canceled' });
    await p;
    expect(useImageStore.getState().mlBusy).toBeNull();
    // H2: Esc キャンセル時は未適用の仮ピンが prevPoints（0 点）へ厳密ロールバックされる
    expect(useImageStore.getState().samPoints).toHaveLength(0);

    // 1 点確定してから待機中の Esc を押すと一時指定点をクリアして mlSamEndEdit(restoreBase=true) で S0 復元
    await act(async () => {
      await addSamPoint(120, 120, true);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(1);
    vi.mocked(mlSamEndEdit).mockClear();
    act(() => {
      handleEditorKey(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
    });
    expect(useImageStore.getState().samPoints).toHaveLength(0);
    await waitFor(() =>
      expect(mlSamEndEdit).toHaveBeenCalledWith(
        '0123456789abcdef0123456789abcdef',
        true,
        expect.any(Object),
      ),
    );
  });

  it('レシピ見本モードでは AI クリック選択ツールを無効化し、ツールレール・selectTool・⇧W を遮断する', async () => {
    vi.mocked(openEdit).mockResolvedValueOnce(
      makeOpened({
        recipe: {
          id: 5,
          name: '見本レシピ',
          description: '',
          bindings: [],
          withFormat: false,
          preSteps: [],
        },
      }),
    );
    await openEditor(makeItem());
    const { unmount } = render(<ImageToolRail />);

    const colorBrushBtn = document.querySelector(
      '[data-tool-group="colorBrush"]',
    ) as HTMLButtonElement;
    fireEvent.contextMenu(colorBrushBtn);
    const flyout = screen.getByRole('menu', { name: t.selection.groups.colorBrush });
    const samItem = within(flyout).getByRole('menuitemradio', {
      name: new RegExp(t.toolNames.sam),
    });
    expect(samItem).toBeDisabled();
    expect(samItem).toHaveAttribute('title', t.ml.samDisabledRecipeMode);
    unmount();

    // 直接 selectTool('sam') しても切り替わらない
    act(() => {
      selectTool('selectWand');
      selectTool('sam');
    });
    expect(useToolStore.getState().tool).toBe('selectWand');

    // ⇧W 巡回でも sam をスキップして selectWand に戻る
    act(() => {
      selectTool('selectSubject');
      handleEditorKey(
        new KeyboardEvent('keydown', { key: 'W', shiftKey: true, bubbles: true, cancelable: true }),
      );
    });
    expect(useToolStore.getState().tool).toBe('selectWand');
  });

  it('coreml.sam2/1 レイヤーマスクの由来ラベルと ImageMaskPane チップに「AI クリック選択」を表示する', async () => {
    const samLayer = makeLayer({ id: 10, hasMask: true, mlMaskGenerator: 'coreml.sam2/1' });
    const blendNode: EditNodeDto = {
      id: 10,
      op: 'layer.blend',
      v: 2,
      params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
      inputs: [
        { from: 'input', id: 0 },
        { from: 'input', id: 0 },
        { from: 'node', id: 11 },
      ],
      enabled: true,
      log: null,
      meta: null,
    };
    const refineNode: EditNodeDto = {
      id: 11,
      op: 'mask.refine',
      v: 1,
      params: { morph: 0, feather: 0, invert: false },
      inputs: [{ from: 'input', id: 1 }],
      enabled: true,
      log: null,
      meta: null,
    };
    vi.mocked(openEdit).mockResolvedValueOnce(
      makeOpened({
        layers: makeTree([samLayer]),
        nodes: [refineNode, blendNode],
      }),
    );
    await openEditor(makeItem());

    expect(mlMaskOriginLabel('coreml.sam2/1')).toBe('AI クリック選択');
    expect(layerMetaSummary(samLayer, useEditorStore.getState().doc)).toContain('AI クリック選択');

    render(<ImageMaskPane layer={samLayer} />);
    const chip = document.querySelector('[data-ml-origin="coreml.sam2/1"]');
    expect(chip).not.toBeNull();
    expect(chip).toHaveTextContent('AI クリック選択');
  });

  it('H1/H2: 最後のピン削除で S0 復元、empty/removeSamPoint 失敗でピンロールバック、Ctrl+click は負例(−)', async () => {
    await openEditor(makeItem());
    const { container } = render(<EditorCanvas />);
    const host = container.querySelector('[data-cursor]') as HTMLElement;
    const canvas = screen.getByRole('img', { name: t.canvasOf('sam-1') });
    mockCanvasRect(host);
    editorController()?.resize(640, 480, 1);
    editorController()?.actualSize();

    act(() => {
      selectTool('sam');
    });

    // macOS Ctrl+click（button=0, ctrlKey=true）が負例(−)になること
    const ctrl = editorController()!;
    const cx = ctrl.transform.ox + 150 * ctrl.transform.zoom;
    const cy = ctrl.transform.oy + 120 * ctrl.transform.zoom;
    fireEvent.pointerDown(canvas, { button: 0, ctrlKey: true, clientX: cx, clientY: cy });
    await waitFor(() => expect(mlSamSelectEdit).toHaveBeenCalledTimes(1));
    expect(mlSamSelectEdit).toHaveBeenLastCalledWith(
      '0123456789abcdef0123456789abcdef',
      [{ x: 150, y: 120, positive: false }],
      'replace',
      expect.any(Object),
      expect.any(Number),
    );
    expect(useImageStore.getState().samPoints).toEqual([{ x: 150, y: 120, positive: false }]);

    // empty 応答で追加ピンがロールバックされること
    vi.mocked(mlSamSelectEdit).mockResolvedValueOnce({ type: 'empty', message: '見つかりません' });
    await act(async () => {
      await addSamPoint(220, 160, true);
    });
    expect(useImageStore.getState().samPoints).toEqual([{ x: 150, y: 120, positive: false }]);

    // 2 点目を追加してから removeSamPoint が失敗したとき 2 点へロールバックされること
    await act(async () => {
      await addSamPoint(220, 160, true);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(2);
    vi.mocked(mlSamSelectEdit).mockResolvedValueOnce({
      type: 'failed',
      problem: { code: 'Internal', message: '推論に失敗しました', issues: [] },
    });
    await act(async () => {
      await removeSamPoint(1);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(2);

    // 正常に 2 点目を削除 → 残り 1 点、さらに最後の 1 点を削除 → mlSamEndEdit(restoreBase=true) で S0 復元
    const s0Selection = makeSelection(77, true);
    vi.mocked(mlSamEndEdit).mockResolvedValueOnce(s0Selection);
    await act(async () => {
      await removeSamPoint(1);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(1);
    vi.mocked(mlSamEndEdit).mockClear();
    await act(async () => {
      await removeSamPoint(0);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(0);
    expect(mlSamEndEdit).toHaveBeenCalledWith(
      '0123456789abcdef0123456789abcdef',
      true,
      expect.any(Object),
    );
    expect(useImageStore.getState().selection).toEqual(s0Selection);
  });

  it('H2: sam → crop / freeTransform / warp / perspective 切替でピン消去＆進行中推論中止、⌘Z / ⇧⌘Z / ⌘D でピン同期クリア', async () => {
    await openEditor(makeItem());
    render(<EditorCanvas />);

    // 1. crop / freeTransform / warp / perspective への遷移（待機中・推論中それぞれ）でピン消去＆進行中 SAM 中止
    for (const targetTool of ['crop', 'freeTransform', 'warp', 'perspective'] as const) {
      // (a) 待機中（確定ピンあり）→ targetTool 遷移でピン消去＆ mlSamEndEdit(restoreBase=false)
      act(() => {
        selectTool('sam');
      });
      await act(async () => {
        await addSamPoint(100, 100, true);
      });
      expect(useImageStore.getState().samPoints).toHaveLength(1);
      vi.mocked(mlSamEndEdit).mockClear();
      act(() => {
        selectTool(targetTool);
      });
      expect(useImageStore.getState().samPoints).toHaveLength(0);
      await waitFor(() =>
        expect(mlSamEndEdit).toHaveBeenCalledWith(
          '0123456789abcdef0123456789abcdef',
          false,
          expect.any(Object),
        ),
      );

      // (b) 推論中 → targetTool 遷移で進行中 SAM 中止（cancelMlEdit）＆ピン消去
      act(() => {
        selectTool('sam');
      });
      await act(async () => {
        await addSamPoint(100, 100, true);
      });
      let resolveInFlight!: (v: Awaited<ReturnType<typeof mlSamSelectEdit>>) => void;
      vi.mocked(mlSamSelectEdit).mockImplementationOnce(
        () => new Promise((resolve) => (resolveInFlight = resolve)),
      );
      const pending = addSamPoint(180, 120, false);
      await waitFor(() => expect(useImageStore.getState().mlBusy?.kind).toBe('selectSam'));
      vi.mocked(cancelMlEdit).mockClear();

      act(() => {
        selectTool(targetTool);
      });
      expect(useImageStore.getState().samPoints).toHaveLength(0);
      expect(cancelMlEdit).toHaveBeenCalledTimes(1);

      resolveInFlight({ type: 'canceled' });
      await pending;
      expect(useImageStore.getState().samPoints).toHaveLength(0);
    }

    // 2. ⌘Z (editorUndo) / ⇧⌘Z (editorRedo) / ⌘D (clearSelection) で samPoints がクリアされ次クリックに旧点が混入しない
    act(() => {
      selectTool('sam');
    });
    await act(async () => {
      await addSamPoint(90, 90, true);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(1);

    act(() => {
      editorUndo();
    });
    await waitFor(() => expect(useImageStore.getState().samPoints).toHaveLength(0));

    await act(async () => {
      await addSamPoint(110, 110, true);
    });
    expect(mlSamSelectEdit).toHaveBeenLastCalledWith(
      '0123456789abcdef0123456789abcdef',
      [{ x: 110, y: 110, positive: true }],
      'replace',
      expect.any(Object),
      expect.any(Number),
    );

    act(() => {
      editorRedo();
    });
    await waitFor(() => expect(useImageStore.getState().samPoints).toHaveLength(0));

    await act(async () => {
      await addSamPoint(130, 130, true);
    });
    expect(useImageStore.getState().samPoints).toHaveLength(1);

    act(() => {
      clearSelection();
    });
    expect(useImageStore.getState().samPoints).toHaveLength(0);

    await act(async () => {
      await addSamPoint(140, 140, true);
    });
    expect(mlSamSelectEdit).toHaveBeenLastCalledWith(
      '0123456789abcdef0123456789abcdef',
      [{ x: 140, y: 140, positive: true }],
      'replace',
      expect.any(Object),
      expect.any(Number),
    );
  });
});
