import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { editor } from '../../../i18n/ja/editor';
import {
  type EditImageView,
  type EditLayerSummaryDto,
  type EditLayerTreeDto,
  type EditNodeDto,
  type EditOpenedDto,
  type EditSelectionDto,
  type EditStatusDto,
  type EditStepResultDto,
  mlRegenerateMaskEdit,
  mlRemoveBackgroundEdit,
  mlSelectEdit,
  cancelMlEdit,
  openEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { IpcError } from '../../../ipc/result';
import { useSettingsStore } from '../../../stores/settingsStore';
import { openEditor } from '../editorKinds';
import { closeEditor, useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import { ImageLayersPanel } from './ImageLayersPanel';
import { ImageMaskPane } from './ImageMaskPane';
import { cancelMlOperation, dismissStageToast, useImageStore } from './imageStore';
import { layerMetaSummary } from './layerTree';
import { MlQuickPopover } from './MlQuickPopover';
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

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;

function makeItem(id = 1): ItemSummaryDto {
  return {
    id,
    hash: id.toString(16).padStart(64, '0'),
    title: `birefnet-${id}`,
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
    mlMaskGenerator: 'coreml.birefnet/1',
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
    ms: 1,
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

function makeSelection(active = false, gen = 1): EditSelectionDto {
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
    bounds: active ? { x: 100, y: 80, w: 300, h: 280 } : null,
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

const sampleNodes: EditNodeDto[] = [
  {
    id: 11,
    op: 'mask.refine',
    v: 1,
    enabled: true,
    inputs: [{ from: 'input', id: 1 }],
    params: { morph: 0, feather: 0, invert: false },
    log: null,
    meta: null,
  },
  {
    id: 10,
    op: 'layer.blend',
    v: 2,
    enabled: true,
    inputs: [
      { from: 'input', id: 0 },
      { from: 'input', id: 0 },
      { from: 'node', id: 11 },
    ],
    params: { mode: 'normal', composite: 'over', opacity: 1, offset: { x: 0, y: 0 } },
    log: null,
    meta: { name: '背景', role: 'image' },
  },
];

async function openImageFixture(layers: EditLayerTreeDto | null = null): Promise<void> {
  const nodes = layers ? sampleNodes : [];
  const opened: EditOpenedDto = {
    session: 'sess-bi-1',
    itemId: 1,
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
      layers: layers ?? makeTree([]),
      nodes,
      rev: 1,
      selection: makeSelection(false, 1),
    }),
    recipe: null,
    layersUnfolded: Boolean(layers),
    layerImportWarnings: [],
  };
  vi.mocked(openEdit).mockResolvedValueOnce(opened);
  vi.mocked(viewEdit).mockImplementation(async () =>
    makeStepResult({
      layers: layers ?? makeTree([]),
      nodes,
      rev: 1,
      selection: makeSelection(false, 1),
    }),
  );
  await openEditor(makeItem(1));
}

describe('ImageMlBiRefNet (M32b-4)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useToolStore.setState({ tool: 'selectSubject', selectionCombine: 'replace' });
  });

  afterEach(async () => {
    dismissStageToast();
    await closeEditor();
    useSettingsStore.setState({ open: false, tab: 'general' });
  });

  it('下部カプセルの［高精度切り抜き (BiRefNet)］が coreml.birefnet/1 で選択を実行する', async () => {
    vi.mocked(mlSelectEdit).mockResolvedValueOnce({
      type: 'applied',
      selection: makeSelection(true, 2),
    });
    await openImageFixture(null);
    render(<ToolSettings />);
    const btn = screen.getByRole('button', { name: t.ml.selectBiRefNetBtn });
    fireEvent.click(btn);
    await waitFor(() => {
      expect(mlSelectEdit).toHaveBeenCalledWith(
        'sess-bi-1',
        'coreml.birefnet/1',
        'replace',
        expect.any(Object),
        expect.any(Number),
      );
    });
    expect(useImageStore.getState().selection?.active).toBe(true);
  });

  it('レイヤーパネルの［背景を削除 (BiRefNet)］が coreml.birefnet/1 を渡して実行する', async () => {
    const stepResult = makeStepResult({
      layers: makeTree([makeLayer({ mlMaskGenerator: 'coreml.birefnet/1' })]),
      nodes: sampleNodes,
      rev: 2,
      created: [10],
      selection: makeSelection(false, 1),
    });
    vi.mocked(mlRemoveBackgroundEdit).mockResolvedValueOnce({
      type: 'applied',
      result: stepResult,
    });
    await openImageFixture(null);
    render(<ImageLayersPanel />);
    const btn = screen.getByRole('button', { name: t.ml.removeBgBiRefNetBtn });
    fireEvent.click(btn);
    await waitFor(() => {
      expect(mlRemoveBackgroundEdit).toHaveBeenCalledWith(
        'sess-bi-1',
        { type: 'background' },
        expect.any(Object),
        'coreml.birefnet/1',
        expect.any(Number),
      );
    });
  });

  it('ModelUnavailable 時に警告トーストの［AIモデル設定を開く］から設定 models タブを開く', async () => {
    const showSpy = vi.spyOn(useSettingsStore.getState(), 'show');
    vi.mocked(mlSelectEdit).mockRejectedValueOnce(
      new IpcError({
        code: 'ModelUnavailable',
        message: 'BiRefNet モデルが未導入です（設定 › AIモデル から導入してください）',
      }),
    );
    await openImageFixture(null);
    render(
      <>
        <ToolSettings />
        <EditorCanvas />
      </>,
    );
    fireEvent.click(screen.getByRole('button', { name: t.ml.selectBiRefNetBtn }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: t.ml.openModelsSettings })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole('button', { name: t.ml.openModelsSettings }));
    expect(showSpy).toHaveBeenCalledWith('models');
    showSpy.mockRestore();
  });

  it('レイヤー行とマスクタブで「AI 切り抜き (BiRefNet)」チップを表示し、古いマスクを作り直せる', async () => {
    const staleLayer = makeLayer({
      mlMaskGenerator: 'coreml.birefnet/1',
      mlMaskStale: true,
    });
    const stepResult = makeStepResult({
      layers: makeTree([makeLayer({ mlMaskGenerator: 'coreml.birefnet/1', mlMaskStale: false })]),
      nodes: sampleNodes,
      rev: 2,
      selection: makeSelection(false, 1),
    });
    vi.mocked(mlRegenerateMaskEdit).mockResolvedValueOnce({
      type: 'applied',
      result: stepResult,
    });

    await openImageFixture(makeTree([staleLayer]));
    expect(layerMetaSummary(staleLayer, useEditorStore.getState().doc)).toContain(
      t.ml.originBiRefNet,
    );
    render(<ImageMaskPane layer={staleLayer} />);
    expect(screen.getByText(t.ml.originBiRefNet)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: t.ml.regenerateMaskBtn }));
    await waitFor(() => {
      expect(mlRegenerateMaskEdit).toHaveBeenCalledWith(
        'sess-bi-1',
        10,
        expect.any(Object),
        expect.any(Number),
      );
    });
  });

  it('BiRefNet 適用済みレイヤーで data-applied=true と再実行ラベルを表示し、Vision 側は未適用になる', async () => {
    const biLayer = makeLayer({ mlMaskGenerator: 'coreml.birefnet/1', fixedInput: 0 });
    await openImageFixture(makeTree([biLayer]));
    useImageStore.setState({ selectedLayerId: 10, selectedLayerIds: [10] });
    render(<ImageLayersPanel />);
    const biBtn = document.querySelector('[data-remove-bg-birefnet-quick="true"]');
    const visionBtn = document.querySelector('[data-remove-bg-quick="true"]');
    expect(biBtn).toHaveAttribute('data-applied', 'true');
    expect(biBtn).toHaveAttribute('title', t.ml.removeBgBiRefNetReapplyTitle);
    expect(biBtn).toHaveTextContent(t.ml.removeBgBiRefNetAppliedBtn);
    expect(visionBtn).toHaveAttribute('data-applied', 'false');
  });

  it('BiRefNet 選択中の cancelMlOperation が同じ opId を cancelMlEdit へ渡す', async () => {
    let resolveSel!: (v: Awaited<ReturnType<typeof mlSelectEdit>>) => void;
    vi.mocked(mlSelectEdit).mockImplementationOnce(
      () =>
        new Promise((res) => {
          resolveSel = res;
        }),
    );
    await openImageFixture(null);
    render(<ToolSettings />);
    fireEvent.click(screen.getByRole('button', { name: t.ml.selectBiRefNetBtn }));
    await waitFor(() => {
      expect(mlSelectEdit).toHaveBeenCalledTimes(1);
    });
    const opSeq = vi.mocked(mlSelectEdit).mock.calls[0]?.[4];
    expect(typeof opSeq).toBe('number');
    expect(cancelMlOperation()).toBe(true);
    expect(cancelMlEdit).toHaveBeenCalledWith('sess-bi-1', opSeq);
    resolveSel({ type: 'canceled' });
  });

  it('設定ダイアログが開くと MlQuickPopover を自動的に閉じる', async () => {
    await openImageFixture(null);
    render(<MlQuickPopover disabled={false} />);
    const trigger = screen.getByRole('button', { name: t.ml.quickTrigger });
    fireEvent.click(trigger);
    expect(screen.getByRole('menu', { name: t.ml.quickMenuLabel })).toBeInTheDocument();
    useSettingsStore.setState({ open: true, tab: 'models' });
    await waitFor(() => {
      expect(screen.queryByRole('menu', { name: t.ml.quickMenuLabel })).toBeNull();
    });
  });

  it('ModelUnavailable トースト CTA クリックでトースト消去前に安定要素へフォーカスを移す', async () => {
    vi.mocked(mlSelectEdit).mockRejectedValueOnce(
      new IpcError({
        code: 'ModelUnavailable',
        message: 'BiRefNet モデルが未導入です',
      }),
    );
    await openImageFixture(null);
    const top = document.createElement('div');
    top.setAttribute('data-editor-top', 'true');
    const topBtn = document.createElement('button');
    topBtn.textContent = '戻る';
    top.appendChild(topBtn);
    document.body.appendChild(top);
    try {
      render(
        <>
          <ToolSettings />
          <EditorCanvas />
        </>,
      );
      fireEvent.click(screen.getByRole('button', { name: t.ml.selectBiRefNetBtn }));
      const cta = await screen.findByRole('button', { name: t.ml.openModelsSettings });
      cta.focus();
      fireEvent.click(cta);
      expect(document.activeElement).toBe(topBtn);
      expect(useSettingsStore.getState().open).toBe(true);
      expect(useSettingsStore.getState().tab).toBe('models');
    } finally {
      top.remove();
    }
  });
});
