import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { editor } from '../../../i18n/ja/editor';
import {
  type EditImageView,
  type EditLayerSummaryDto,
  type EditLayerTreeDto,
  type EditNodeDto,
  type EditOpenedDto,
  type EditStatusDto,
  type EditStepDto,
  type EditStepResultDto,
  type JsonValue,
  openEdit,
  sampleEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { packFixedPoints, unpackFixedPoints } from '../../../lib/paint';
import { useNoticeStore } from '../../../stores/noticeStore';
import { handleEditorKey, handleEditorKeyUp } from '../editorKeys';
import { openEditor } from '../editorKinds';
import {
  closeEditor,
  type EditorAdapterContext,
  type EditorDoc,
  editorRedo,
  editorUndo,
  isDocStep,
  useEditorStore,
} from '../editorStore';
import { OpsPanel } from '../OpsPanel';
import { EditorCanvas } from './EditorCanvas';
import { ImageLayersPanel } from './ImageLayersPanel';
import {
  addAdjustmentLayer,
  addGroupLayer,
  addPixelLayer,
  cancelCrop,
  commitLayerBlend,
  editorController,
  IMAGE_ADAPTER,
  type ImageStepTag,
  previewLayerBlend,
  retouchStreamStart,
  selectAdjacentLayer,
  selectLayer,
  selectTool,
  setLayerVisible,
  startCrop,
  useImageStore,
} from './imageStore';
import { insertTargetAboveLayer } from './layerTree';
import type { RetouchActionJson } from './retouchStream';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, useToolStore } from './toolStore';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  sampleEdit: vi.fn(),
  closeEdit: vi.fn(async () => undefined),
  discardEditDraft: vi.fn(async () => true),
  listEditFormats: vi.fn(async () => ({ current: 'png', formats: [] })),
  listPendingSaves: vi.fn(async () => []),
  histogramEdit: vi.fn(async () => null),
  layerThumbEdit: vi.fn(async () => ({ type: 'superseded' as const })),
  maskViewEdit: vi.fn(async () => ({ type: 'superseded' as const })),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;
const TEST_SESSION = '0123456789abcdef';

function makeItem(id = 1, overrides: Partial<ItemSummaryDto> = {}): ItemSummaryDto {
  return {
    id,
    hash: id.toString(16).padStart(64, '0'),
    title: `retouch-${id}`,
    ext: 'png',
    kind: 'image',
    sizeBytes: 4096,
    width: 400,
    height: 300,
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
    name: null,
    visible: true,
    locked: false,
    mode: 'normal',
    opacity: 1,
    hasMask: false,
    clipped: false,
    clippedBase: false,
    parent: null,
    depth: 0,
    indexInChain: 0,
    chain: { type: 'root' },
    width: 400,
    height: 300,
    format: 'rgba8',
    offset: { x: 0, y: 0 },
    interpolation: null,
    standalone: false,
    paintNode: id - 1,
    opNode: null,
    opName: null,
    resizeNode: null,
    transformNode: null,
    warpNode: null,
    liquifyNode: null,
    maskNode: null,
    fixedInput: null,
    ...overrides,
  };
}

function makeNode(id: number, op: string, overrides: Partial<EditNodeDto> = {}): EditNodeDto {
  return {
    id,
    op,
    v: 2,
    enabled: true,
    inputs: [{ from: 'input', id: 0 }],
    params: {},
    log: null,
    ...overrides,
  };
}

function makeTree(
  layers: EditLayerSummaryDto[] = [],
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
    canvasWidth: 400,
    canvasHeight: 300,
    layers,
    ...overrides,
  };
}

function makeStatus(overrides: Partial<EditStatusDto> = {}): EditStatusDto {
  return {
    rev: 1,
    head: 1,
    provisional: false,
    canUndo: false,
    canRedo: false,
    dirty: false,
    saving: null,
    needsReopen: false,
    ...overrides,
  };
}

function makeView(
  overrides: Partial<EditImageView> = {},
  layers: EditLayerTreeDto = makeTree(),
): EditImageView {
  return {
    type: 'image',
    rev: 1,
    level: 0,
    fallback: null,
    fullWidth: 400,
    fullHeight: 300,
    width: 400,
    height: 300,
    frames: [{ index: 0, x: 0, y: 0, w: 400, h: 300, durationMs: null }],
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

function makeStepResult(
  opts: {
    doc?: EditorDoc;
    view?: Partial<EditImageView>;
    layers?: EditLayerTreeDto;
    status?: Partial<EditStatusDto>;
    rejected?: EditStepResultDto['rejected'];
    created?: number[];
  } = {},
): EditStepResultDto {
  const doc = opts.doc ?? { order: [], nodes: {}, outputs: [] };
  const layers = opts.layers ?? makeTree();
  const rev = opts.status?.rev ?? opts.view?.rev ?? 2;
  return {
    status: makeStatus({ rev, head: rev, canUndo: true, dirty: true, ...opts.status }),
    doc: {
      base: null,
      order: doc.order,
      nodes: doc.order.map((id) => doc.nodes[id]!).filter(Boolean),
      outputs: doc.outputs,
    },
    view: { type: 'shown', view: makeView({ rev, ...opts.view }, layers) },
    selection: null,
    created: opts.created ?? [],
    rejected: opts.rejected ?? null,
    notices: [],
  };
}

function makeOpened(
  opts: {
    item?: ItemSummaryDto;
    format?: string;
    layers?: EditLayerTreeDto;
    doc?: EditorDoc;
  } = {},
): EditOpenedDto {
  const format = opts.format ?? 'rgba8';
  const layers =
    opts.layers ?? makeTree([], { rootFormat: format, rootHasAlpha: format !== 'rgb8' });
  const doc = opts.doc ?? { order: [], nodes: {}, outputs: [] };
  return {
    session: TEST_SESSION,
    itemId: opts.item?.id ?? 1,
    baseVersion: 0,
    source: { kind: 'image', width: 400, height: 300, frames: 1, format, audio: null },
    originalFormat: 'png',
    pixelArt: false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: makeStepResult({
      doc,
      layers,
      view: { format, rev: 1 },
      status: { rev: 1, head: 1, canUndo: false, dirty: false },
    }),
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function setupCanvasGeometry(canvas: HTMLCanvasElement) {
  const host = canvas.parentElement!;
  vi.spyOn(host, 'getBoundingClientRect').mockReturnValue({
    x: 0,
    y: 0,
    left: 0,
    top: 0,
    width: 400,
    height: 300,
    right: 400,
    bottom: 300,
    toJSON: () => ({}),
  });
  Object.defineProperty(canvas, 'setPointerCapture', {
    value: vi.fn(),
    configurable: true,
  });
  const ctrl = editorController()!;
  ctrl.resize(400, 300, 1);
  ctrl.setInsets({ top: 0, right: 0, bottom: 0, left: 0 });
  ctrl.setZoom(1);
}

/** キャンバス上の画像座標 `(ix, iy)` を `EditorCanvas` の `clientX`/`clientY` へ変換する。 */
function clientForImage(ix: number, iy: number): { clientX: number; clientY: number } {
  const ctrl = editorController()!;
  const tr = ctrl.transform;
  return { clientX: tr.ox + ix * tr.zoom, clientY: tr.oy + iy * tr.zoom };
}

async function openTestEditor(
  opts: {
    item?: ItemSummaryDto;
    format?: string;
    layers?: EditLayerTreeDto;
    doc?: EditorDoc;
  } = {},
) {
  const item = opts.item ?? makeItem();
  const opened = makeOpened({ ...opts, item });
  vi.mocked(openEdit).mockResolvedValueOnce(opened);
  vi.mocked(viewEdit).mockResolvedValue(opened.result);
  vi.mocked(stepEdit).mockResolvedValue(
    makeStepResult({
      doc: opts.doc,
      layers: opts.layers,
      view: { format: opts.format ?? 'rgba8' },
    }),
  );
  await openEditor(item);
  await act(async () => {
    await Promise.resolve();
  });
  vi.mocked(stepEdit).mockClear();
  vi.mocked(sampleEdit).mockClear();
  return opened;
}

beforeEach(() => {
  vi.clearAllMocks();
  useToolStore.setState({ ...DEFAULT_TOOLS, softStabilizer: 0 });
  useNoticeStore.getState().clear();
});

afterEach(async () => {
  await closeEditor();
});

// ===== 1. ストリーミング修正 5 種：単一 in-flight 合流・E21 チャンク境界・1 操作確定 =====

describe('M23 段 6：修正ストリーミング 5 種の単一 in-flight 合流・E21 境界・確定', () => {
  it('指先（Smudge）：飛行中の複数 pointermove を 1 チャンクへ合流し、0 ダブ微小区間を挟んでも prevDab/carryRem を維持して commitPreview(step) で確定する', async () => {
    await openTestEditor();
    selectTool('smudge');
    useToolStore.setState({
      softSize: 40,
      softHardness: 50,
      softSpacing: 100, // step = 40 * 256 = 10240
      softStabilizer: 0,
      retouchStrength: 65,
    });

    const d1 = deferred<EditStepResultDto>();
    const d2 = deferred<EditStepResultDto>();
    const d3 = deferred<EditStepResultDto>();
    const d4 = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(d1.promise)
      .mockReturnValueOnce(d2.promise)
      .mockReturnValueOnce(d3.promise)
      .mockReturnValueOnce(d4.promise);

    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // 1) pointerdown -> チャンク 1 即時送信（skipFirst: false, carryRem: 0, prevDab なし）
    const p0 = clientForImage(20, 40);
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...p0 });
    expect(useImageStore.getState().retouchStreaming).toBe(true);
    expect(canvas).toHaveAttribute('data-drawing', 'true');
    // paintStream は仮描画扱いなので pendingSteps は false のまま
    expect(isDocStep({ type: 'paintStream', actions: [] })).toBe(false);
    expect(useEditorStore.getState().pendingSteps).toBe(false);

    expect(stepEdit).toHaveBeenCalledTimes(1);
    const call1Steps = vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[];
    expect(call1Steps).toHaveLength(1);
    expect(call1Steps[0]!.type).toBe('paintStream');
    const a1 = (call1Steps[0] as Extract<EditStepDto, { type: 'paintStream' }>)
      .actions[0] as RetouchActionJson;
    expect(a1.kind).toEqual({ tool: 'smudge', strength: 65 });
    expect(a1.skipFirst).toBe(false);
    expect(a1.carryRem).toBe(0);
    expect('prevDab' in a1).toBe(false);
    expect(unpackFixedPoints(a1.points)).toEqual([[20 * 256, 40 * 256]]);

    // 2) チャンク 1 飛行中に 2 回 pointermove（微小移動 10px ずつ → 合計 20px < step 40px なので 0 ダブ微小区間！）
    //    単一 in-flight 合流により stepEdit は増えず 1 回のまま
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(30, 40) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(40, 40) });
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // チャンク 1 完了 → バッファの 2 点が 1 チャンク（チャンク 2）へ合流送信される
    await act(async () => {
      d1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(stepEdit).toHaveBeenCalledTimes(2);
    const call2Steps = vi.mocked(stepEdit).mock.calls[1]![1] as EditStepDto[];
    const a2 = (call2Steps[0] as Extract<EditStepDto, { type: 'paintStream' }>)
      .actions[0] as RetouchActionJson;
    expect(a2.skipFirst).toBe(true);
    expect(a2.carryRem).toBe(0);
    expect(a2.prevDab).toEqual({ x: 20 * 256, y: 40 * 256 });
    expect(unpackFixedPoints(a2.points)).toEqual([
      [20 * 256, 40 * 256],
      [30 * 256, 40 * 256],
      [40 * 256, 40 * 256],
    ]);

    // 3) チャンク 2 飛行中にさらに 30px 先（70px）へ移動（合計 50px >= 40px → 新ダブ 60px 発火、チャンク 2 は 0 ダブだったので prevDab は 20px を維持！）
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(70, 40) });
    expect(stepEdit).toHaveBeenCalledTimes(2);

    await act(async () => {
      d2.resolve(makeStepResult({ status: { rev: 3, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(stepEdit).toHaveBeenCalledTimes(3);
    const a3 = (
      vi.mocked(stepEdit).mock.calls[2]![1][0] as Extract<EditStepDto, { type: 'paintStream' }>
    ).actions[0] as RetouchActionJson;
    expect(a3.skipFirst).toBe(true);
    expect(a3.carryRem).toBe(20 * 256);
    // 0 ダブ微小区間越しに直前ダブ中心 [20*256, 40*256] が厳密維持されている！
    expect(a3.prevDab).toEqual({ x: 20 * 256, y: 40 * 256 });
    expect(unpackFixedPoints(a3.points)).toEqual([
      [40 * 256, 40 * 256],
      [70 * 256, 40 * 256],
    ]);

    // 4) pointerup で残余点 + commitPreview(step) を確定送信
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(110, 40) });
    expect(useImageStore.getState().retouchStreaming).toBe(false);

    await act(async () => {
      d3.resolve(makeStepResult({ status: { rev: 4, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(stepEdit).toHaveBeenCalledTimes(4);
    const finalSteps = vi.mocked(stepEdit).mock.calls[3]![1] as EditStepDto[];
    expect(finalSteps.map((s) => s.type)).toEqual(['paintStream', 'commitPreview']);
    const a4 = (finalSteps[0] as Extract<EditStepDto, { type: 'paintStream' }>)
      .actions[0] as RetouchActionJson;
    expect(a4.skipFirst).toBe(true);
    expect(a4.carryRem).toBe(10 * 256);
    // チャンク 3 で発火した 60px ダブへ正しく更新されている
    expect(a4.prevDab).toEqual({ x: 60 * 256, y: 40 * 256 });
    expect(finalSteps[1]).toEqual({ type: 'commitPreview', mode: 'step' });

    await act(async () => {
      d4.resolve(makeStepResult({ status: { rev: 5, head: 5, provisional: false } }));
      await Promise.resolve();
    });
    expect(useEditorStore.getState().pendingSteps).toBe(false);
  });

  it('覆い焼き・焼き込み・スポンジ・ぼかし・シャープの全ストリーミングツールが正しい RetouchKind（prevDab なし）で送信・確定される', async () => {
    await openTestEditor();
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    const cases: {
      tool: 'dodge' | 'burn' | 'sponge' | 'blur' | 'sharpen';
      expectedKind: RetouchActionJson['kind'];
    }[] = [
      {
        tool: 'dodge',
        expectedKind: { tool: 'dodgeBurn', kind: 'dodge', range: 'midtones', exposure: 50 },
      },
      {
        tool: 'burn',
        expectedKind: { tool: 'dodgeBurn', kind: 'burn', range: 'midtones', exposure: 50 },
      },
      { tool: 'sponge', expectedKind: { tool: 'sponge', mode: 'saturate', flow: 50 } },
      { tool: 'blur', expectedKind: { tool: 'blurSharpen', kind: 'blur', strength: 50 } },
      { tool: 'sharpen', expectedKind: { tool: 'blurSharpen', kind: 'sharpen', strength: 50 } },
    ];

    for (const c of cases) {
      vi.mocked(stepEdit).mockClear();
      selectTool(c.tool);
      const d1 = deferred<EditStepResultDto>();
      const d2 = deferred<EditStepResultDto>();
      vi.mocked(stepEdit).mockReturnValueOnce(d1.promise).mockReturnValueOnce(d2.promise);

      fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(40, 40) });
      fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(80, 40) });
      fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(80, 40) });

      await act(async () => {
        d1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
        await Promise.resolve();
        await Promise.resolve();
      });
      await act(async () => {
        d2.resolve(makeStepResult({ status: { rev: 3, head: 3, provisional: false } }));
        await Promise.resolve();
        await Promise.resolve();
      });

      expect(stepEdit).toHaveBeenCalledTimes(2);
      const s1 = vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<
        EditStepDto,
        { type: 'paintStream' }
      >;
      const s2Steps = vi.mocked(stepEdit).mock.calls[1]![1] as EditStepDto[];
      expect((s1.actions[0] as RetouchActionJson).kind).toEqual(c.expectedKind);
      expect('prevDab' in (s1.actions[0] as RetouchActionJson)).toBe(false);
      expect(s2Steps.map((st) => st.type)).toEqual(['paintStream', 'commitPreview']);
      const a2 = (s2Steps[0] as Extract<EditStepDto, { type: 'paintStream' }>)
        .actions[0] as RetouchActionJson;
      expect(a2.skipFirst).toBe(true);
      expect('prevDab' in a2).toBe(false);
    }
  });
});

// ===== 2. streamGen 割り込み打切り・0 汚染取消（Escape / Undo / ツール切替 / レイヤー切替 / 拒否） =====

describe('M23 段 6：streamGen 割り込み打切り＆0 汚染取消', () => {
  it('ドラッグ中の Escape で即 streamGen 打切り＋cancelPreview 送信し、遅延チャンク応答の残余点送信を無視する', async () => {
    await openTestEditor();
    selectTool('smudge');
    const d1 = deferred<EditStepResultDto>();
    const dCancel = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(d1.promise).mockReturnValueOnce(dCancel.promise);

    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(90, 20) });
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // Escape で中断
    act(() => {
      handleEditorKey(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    });
    expect(useImageStore.getState().retouchStreaming).toBe(false);

    // 先行チャンク 1 が後から到着してもバッファ済みチャンク 2 は一切送らず、cancelPreview のみ送信
    await act(async () => {
      d1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1]).toEqual([{ type: 'cancelPreview' }]);

    // 中断後の pointermove / pointerup は完全に無反応
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(120, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(120, 20) });
    await act(async () => {
      dCancel.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
  });

  it('M3 回帰：ドラッグ中の ⌘Z/⇧⌘Z は adapter.busy() でブロックされ前の確定した編集操作を壊さず、Escape / ツール切替 / pointercancel / チャンク 2 拒否で cancelPreview 破棄される', async () => {
    await openTestEditor();
    selectTool('blur');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // 1) アクティブドラッグ中の Undo / Redo はブロックされ、unifiedUndo は送信されない（前の確定した編集操作を巻き戻さない）
    const d1 = deferred<EditStepResultDto>();
    const d2 = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(d1.promise).mockReturnValueOnce(d2.promise);

    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(30, 30) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(60, 30) });
    act(() => {
      editorUndo();
      editorRedo();
      handleEditorKey(new KeyboardEvent('keydown', { key: 'z', metaKey: true, cancelable: true }));
    });
    // ドラッグ中はブロックされているためストリーミング継続中、unifiedUndo は一切送られない
    expect(useImageStore.getState().retouchStreaming).toBe(true);
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // Escape で現在ストリームのみ cancelPreview で 0 汚染取消する
    act(() => {
      handleEditorKey(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    });
    expect(useImageStore.getState().retouchStreaming).toBe(false);

    await act(async () => {
      d1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      d2.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });

    // 2) ツール切替割り込み
    vi.mocked(stepEdit).mockClear();
    const d3 = deferred<EditStepResultDto>();
    const d4 = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(d3.promise).mockReturnValueOnce(d4.promise);

    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(50, 50) });
    fireEvent.pointerMove(canvas, { pointerId: 2, ...clientForImage(80, 50) });
    act(() => {
      selectTool('pen');
    });
    expect(useImageStore.getState().retouchStreaming).toBe(false);
    await act(async () => {
      d3.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      d4.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });

    // 3) pointercancel 割り込み + チャンク 2 拒否時の自動 cancelPreview 保護
    vi.mocked(stepEdit).mockClear();
    selectTool('smudge');
    const d5 = deferred<EditStepResultDto>();
    const d6 = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(d5.promise).mockReturnValueOnce(d6.promise);

    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerMove(canvas, { pointerId: 3, ...clientForImage(40, 20) });
    fireEvent.pointerCancel(canvas, { pointerId: 3, ...clientForImage(40, 20) });
    expect(useImageStore.getState().retouchStreaming).toBe(false);
    await act(async () => {
      d5.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      d6.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });

    // 4) チャンク 2 拒否時（チャンク 1 成功後）はストリームを打切り cancelPreview で 0 汚染回復する
    vi.mocked(stepEdit).mockClear();
    const d7 = deferred<EditStepResultDto>();
    const d8 = deferred<EditStepResultDto>();
    const d9 = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(d7.promise)
      .mockReturnValueOnce(d8.promise)
      .mockReturnValueOnce(d9.promise);

    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerMove(canvas, { pointerId: 4, ...clientForImage(60, 20) });
    await act(async () => {
      d7.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    await act(async () => {
      d8.resolve(
        makeStepResult({
          rejected: {
            index: 0,
            problem: { code: 'Invalid', message: '不正なチャンク', issues: [] },
          },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useImageStore.getState().retouchStreaming).toBe(false);
    expect(stepEdit).toHaveBeenCalledTimes(3);
    expect(vi.mocked(stepEdit).mock.calls[2]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      d9.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });
  });

  it('C1-1 回帰：飛行中 pointerup（finishing 待機）中に先行チャンクが拒否された場合、tail/commitPreview を送らず既反映分のみ cancelPreview で掃除する', async () => {
    await openTestEditor();
    selectTool('smudge');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // ケース A：チャンク 1 飛行中に pointerup -> チャンク 1 が拒否 -> tail も commitPreview も cancelPreview も送らない
    const c1 = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(c1.promise);

    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(60, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(80, 20) });
    expect(useImageStore.getState().retouchStreaming).toBe(false);
    // finishing 待機中のため、チャンク 1 完了前には [tail, commitPreview] を投入しない！
    expect(stepEdit).toHaveBeenCalledTimes(1);

    await act(async () => {
      c1.resolve(
        makeStepResult({
          rejected: {
            index: 0,
            problem: { code: 'Invalid', message: 'チャンク 1 拒否', issues: [] },
          },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    // チャンク 1 が拒否されたので、欠落ストロークの tail / commitPreview は一切送られない
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // ケース B：チャンク 1 成功 → チャンク 2 飛行中に pointerup → チャンク 2 拒否 → tail/commitPreview は送らず cancelPreview で掃除
    vi.mocked(stepEdit).mockClear();
    const b1 = deferred<EditStepResultDto>();
    const b2 = deferred<EditStepResultDto>();
    const bCancel = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(b1.promise)
      .mockReturnValueOnce(b2.promise)
      .mockReturnValueOnce(bCancel.promise);

    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(20, 40) });
    fireEvent.pointerMove(canvas, { pointerId: 2, ...clientForImage(50, 40) });
    await act(async () => {
      b1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    // チャンク 2 飛行中にさらに移動＋pointerup
    fireEvent.pointerMove(canvas, { pointerId: 2, ...clientForImage(90, 40) });
    fireEvent.pointerUp(canvas, { pointerId: 2, ...clientForImage(110, 40) });
    expect(stepEdit).toHaveBeenCalledTimes(2);

    await act(async () => {
      b2.resolve(
        makeStepResult({
          rejected: {
            index: 0,
            problem: { code: 'Invalid', message: 'チャンク 2 拒否', issues: [] },
          },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(3);
    expect(vi.mocked(stepEdit).mock.calls[2]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      bCancel.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });
  });

  it('C1-2 & C1-3 回帰：末尾 [tail, commitPreview] 拒否／失敗およびチャンク 2 onFailed 時に必ず cancelPreview を送る', async () => {
    await openTestEditor();
    selectTool('blur');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // 1) 末尾 [tail, commitPreview] の onRejected -> cancelPreview 送信
    const r1 = deferred<EditStepResultDto>();
    const rFinish = deferred<EditStepResultDto>();
    const rCancel = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(r1.promise)
      .mockReturnValueOnce(rFinish.promise)
      .mockReturnValueOnce(rCancel.promise);

    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(30, 30) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(60, 30) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(60, 30) });
    await act(async () => {
      r1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1].map((s) => s.type)).toEqual([
      'paintStream',
      'commitPreview',
    ]);
    await act(async () => {
      rFinish.resolve(
        makeStepResult({
          rejected: {
            index: 0,
            problem: { code: 'Invalid', message: '末尾チャンク拒否', issues: [] },
          },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(3);
    expect(vi.mocked(stepEdit).mock.calls[2]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      rCancel.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });

    // 2) 末尾 [tail, commitPreview] の onFailed -> cancelPreview 送信
    vi.mocked(stepEdit).mockClear();
    const f1 = deferred<EditStepResultDto>();
    const fFinish = deferred<EditStepResultDto>();
    const fCancel = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(f1.promise)
      .mockReturnValueOnce(fFinish.promise)
      .mockReturnValueOnce(fCancel.promise);

    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(30, 50) });
    fireEvent.pointerMove(canvas, { pointerId: 2, ...clientForImage(60, 50) });
    fireEvent.pointerUp(canvas, { pointerId: 2, ...clientForImage(60, 50) });
    await act(async () => {
      f1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    await act(async () => {
      fFinish.reject(new Error('ipc fail on finish'));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(3);
    expect(vi.mocked(stepEdit).mock.calls[2]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      fCancel.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });

    // 3) チャンク 2 の onFailed（チャンク 1 成功後）-> cancelPreview 送信
    vi.mocked(stepEdit).mockClear();
    const k1 = deferred<EditStepResultDto>();
    const k2 = deferred<EditStepResultDto>();
    const kCancel = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(k1.promise)
      .mockReturnValueOnce(k2.promise)
      .mockReturnValueOnce(kCancel.promise);

    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, ...clientForImage(30, 70) });
    fireEvent.pointerMove(canvas, { pointerId: 3, ...clientForImage(70, 70) });
    await act(async () => {
      k1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    await act(async () => {
      k2.reject(new Error('ipc fail on chunk 2'));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useImageStore.getState().retouchStreaming).toBe(false);
    expect(stepEdit).toHaveBeenCalledTimes(3);
    expect(vi.mocked(stepEdit).mock.calls[2]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      kCancel.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });
  });

  it('C2-1 回帰：1 ストローク目の finishing 待機中に素早く 2 ストローク目を開始してもバッチ混載・flyingSeq 上書きせず独立確定する', async () => {
    await openTestEditor();
    selectTool('smudge');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    const s1c1 = deferred<EditStepResultDto>();
    const s1fin = deferred<EditStepResultDto>();
    const s2c1 = deferred<EditStepResultDto>();
    const s2fin = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(s1c1.promise)
      .mockReturnValueOnce(s1fin.promise)
      .mockReturnValueOnce(s2c1.promise)
      .mockReturnValueOnce(s2fin.promise);

    // 1 ストローク目開始 → 移動 → チャンク 1 飛行中に pointerup（finishing 待機へ）
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(50, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(50, 20) });
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // 1 ストローク目のチャンク 1 がまだ飛行中のまま素早く 2 ストローク目を開始＆ドラッグ！
    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(120, 80) });
    fireEvent.pointerMove(canvas, { pointerId: 2, ...clientForImage(160, 80) });
    expect(useImageStore.getState().retouchStreaming).toBe(true);
    // 1 ストローク目 finishing 中なので 2 ストローク目はまだ送出されず 1 ストローク目へ混載されない
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // 1 ストローク目チャンク 1 完了 → 1 ストローク目の [tail1, commitPreview] のみが独立要求として送られる
    await act(async () => {
      s1c1.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    const call2 = vi.mocked(stepEdit).mock.calls[1]![1] as EditStepDto[];
    expect(call2.map((s) => s.type)).toEqual(['paintStream', 'commitPreview']);
    const s1Tail = (call2[0] as Extract<EditStepDto, { type: 'paintStream' }>)
      .actions[0] as RetouchActionJson;
    expect(s1Tail.skipFirst).toBe(true);
    expect(unpackFixedPoints(s1Tail.points)).toEqual([
      [20 * 256, 20 * 256],
      [50 * 256, 20 * 256],
    ]);

    // 1 ストローク目 finish 完了 → ここで初めて 2 ストローク目初回チャンク（skipFirst: false）が送出される！
    await act(async () => {
      s1fin.resolve(makeStepResult({ status: { rev: 3, head: 3, provisional: false } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(3);
    const call3 = vi.mocked(stepEdit).mock.calls[2]![1] as EditStepDto[];
    expect(call3.map((s) => s.type)).toEqual(['paintStream']);
    const s2First = (call3[0] as Extract<EditStepDto, { type: 'paintStream' }>)
      .actions[0] as RetouchActionJson;
    expect(s2First.skipFirst).toBe(false);
    expect(unpackFixedPoints(s2First.points)).toEqual([
      [120 * 256, 80 * 256],
      [160 * 256, 80 * 256],
    ]);

    // 2 ストローク目 pointerup → s2c1 完了後に s2fin（commitPreview）で正常確定
    fireEvent.pointerUp(canvas, { pointerId: 2, ...clientForImage(160, 80) });
    await act(async () => {
      s2c1.resolve(makeStepResult({ status: { rev: 4, head: 3, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(4);
    expect(vi.mocked(stepEdit).mock.calls[3]![1]).toEqual([
      { type: 'commitPreview', mode: 'step' },
    ]);
    await act(async () => {
      s2fin.resolve(makeStepResult({ status: { rev: 5, head: 5, provisional: false } }));
      await Promise.resolve();
    });
  });

  it('C2-2 回帰：ctx.send が false を返したとき inFlight が永久ロックせず安全破棄される', () => {
    let allowSend = false;
    const sendSpy = vi.fn(() => allowSend);
    const fakeCtx: EditorAdapterContext<ImageStepTag> = {
      current: () => true,
      session: () => 'sess-c2-2',
      requestView: vi.fn(),
      push: vi.fn(() => true),
      send: sendSpy,
      pushedCount: () => 0,
      syncPending: vi.fn(),
      setMlBusy: vi.fn(),
      applyExternalResult: vi.fn(),
    };
    const item = makeItem(42);
    const adapter = IMAGE_ADAPTER.create(item, fakeCtx);
    try {
      adapter.begin?.();
      adapter.opened(makeOpened({ item }));
      adapter.applyView(makeView(), {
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
      editorController()!.resize(400, 300, 1);

      // send === false 時は false を返し、retouchStreaming も inFlight もロックしない
      expect(retouchStreamStart('smudge', [20 * 256, 20 * 256])).toBe(false);
      expect(useImageStore.getState().retouchStreaming).toBe(false);
      expect(sendSpy).toHaveBeenCalledTimes(1);

      // send が復旧して true を返すようになれば次ストロークが通常どおり開始できる
      allowSend = true;
      expect(retouchStreamStart('smudge', [30 * 256, 30 * 256])).toBe(true);
      expect(useImageStore.getState().retouchStreaming).toBe(true);
      expect(sendSpy).toHaveBeenCalledTimes(2);
    } finally {
      adapter.dispose(true);
    }
  });

  it('R2-C1 回帰：finishingRetouch（!finishSent）中に startCrop や不透明度プレビュー（ctx.send）が呼ばれても sendStreamFinish より前へ割り込まず、1 ストローク目確定後に到着順で実行される', async () => {
    const layer = makeLayer(10, { kind: 'pixel', name: '画素 1', paintNode: 9, indexInChain: 0 });
    const tree = makeTree([layer]);
    const cropNode = makeNode(5, 'image.crop', {
      v: 1,
      enabled: true,
      params: { rect: { x: 10, y: 10, w: 200, h: 150 } },
    });
    const doc: EditorDoc = {
      order: [5, 9, 10],
      nodes: {
        5: cropNode,
        9: makeNode(9, 'paint.actions', { inputs: [{ from: 'node', id: 5 }] }),
        10: makeNode(10, 'layer.blend', {
          inputs: [
            { from: 'node', id: 5 },
            { from: 'node', id: 9 },
          ],
        }),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 10 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await openTestEditor({ layers: tree, doc });
    selectTool('smudge');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    const dChunk1 = deferred<EditStepResultDto>();
    const dFinish = deferred<EditStepResultDto>();
    const dBlend = deferred<EditStepResultDto>();
    const dCrop = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(dChunk1.promise)
      .mockReturnValueOnce(dFinish.promise)
      .mockReturnValueOnce(dBlend.promise)
      .mockReturnValueOnce(dCrop.promise);

    // 1 ストローク目開始 → 移動 → チャンク 1 飛行中に pointerup（finishingRetouch, !finishSent）
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(60, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(60, 20) });
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // finishingRetouch 中は ⌘Z も busy() でブロックされる
    act(() => {
      editorUndo();
    });
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // finishingRetouch（!finishSent）中に ctx.send 経路の previewLayerBlend・startCrop を連続呼出
    act(() => {
      previewLayerBlend(10, 0.5);
      startCrop();
    });
    // 単一 FIFO ゲートへ保留されるため RequestQueue へ先行割り込みしない
    expect(stepEdit).toHaveBeenCalledTimes(1);
    expect(useImageStore.getState().crop?.previewed).toBe(true);
    expect(useImageStore.getState().crop?.bounds).toBeNull();

    // チャンク 1 完了（provisional: true）→ sendStreamFinish のみが単独送出され、crop.bounds も早まって誤確定しない
    await act(async () => {
      dChunk1.resolve(
        makeStepResult({
          doc,
          layers: tree,
          view: { fullWidth: 200, fullHeight: 150, width: 200, height: 150 },
          status: { rev: 2, head: 1, provisional: true },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1].map((s) => s.type)).toEqual([
      'paintStream',
      'commitPreview',
    ]);
    // チャンク 1 の provisional 応答で crop.bounds が切り抜き後サイズに誤確定していない
    expect(useImageStore.getState().crop?.bounds).toBeNull();

    // 1 ストローク目 finish 完了 → 保留 FIFO の先頭（previewLayerBlend）が独立要求として送出される
    await act(async () => {
      dFinish.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 3, head: 3, provisional: false } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(3);
    expect(vi.mocked(stepEdit).mock.calls[2]![1]).toEqual([
      { type: 'setLayerBlend', layer: 10, opacity: 0.5, commitMode: 'preview' },
    ]);

    // previewLayerBlend 完了（切り抜き後 200×150 の provisional: true）→ crop.bounds はまだ確定せず null のまま！
    // 保留 FIFO の 2 件目（startCrop の preview setEnabled: false）が到着順で送出される（R3-C1）
    await act(async () => {
      dBlend.resolve(
        makeStepResult({
          doc,
          layers: tree,
          view: { fullWidth: 200, fullHeight: 150, width: 200, height: 150 },
          status: { rev: 4, head: 3, provisional: true },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useImageStore.getState().crop?.bounds).toBeNull();
    expect(stepEdit).toHaveBeenCalledTimes(4);
    expect(vi.mocked(stepEdit).mock.calls[3]![1]).toEqual([
      { type: 'preview', edit: { type: 'setEnabled', node: 5, enabled: false } },
    ]);

    // startCrop 自身の provisional 応答で初めて入力全体サイズ (400×300) が crop.bounds へ入る
    await act(async () => {
      dCrop.resolve(
        makeStepResult({
          doc,
          layers: tree,
          view: { fullWidth: 400, fullHeight: 300, width: 400, height: 300 },
          status: { rev: 5, head: 3, provisional: true },
        }),
      );
      await Promise.resolve();
    });
    expect(useImageStore.getState().crop?.bounds).toEqual({ w: 400, h: 300 });
  });

  it('R3-C1 回帰：保留中 startCrop は先行バッチ拒否で誤破棄（孤立 provisional）にならず、送信前 cancelCrop は未送出 preview を除去し、自身の拒否でのみ切り抜き解除する', async () => {
    const layer = makeLayer(10, { kind: 'pixel', name: '画素 1', paintNode: 9, indexInChain: 0 });
    const tree = makeTree([layer]);
    const cropNode = makeNode(5, 'image.crop', {
      v: 1,
      enabled: true,
      params: { rect: { x: 10, y: 10, w: 200, h: 150 } },
    });
    const doc: EditorDoc = {
      order: [5, 9, 10],
      nodes: {
        5: cropNode,
        9: makeNode(9, 'paint.actions', { inputs: [{ from: 'node', id: 5 }] }),
        10: makeNode(10, 'layer.blend', {
          inputs: [
            { from: 'node', id: 5 },
            { from: 'node', id: 9 },
          ],
        }),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 10 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await openTestEditor({ layers: tree, doc });
    selectTool('smudge');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // ケース A：先行 finishingRetouch（チャンク 1）が拒否されても保留中 startCrop は維持され、続いて自身の preview が送出・確定される
    const dChunk1 = deferred<EditStepResultDto>();
    const dCropPreview = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(dChunk1.promise)
      .mockReturnValueOnce(dCropPreview.promise);

    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(20, 20) });
    act(() => {
      startCrop();
    });
    expect(useImageStore.getState().crop?.previewed).toBe(true);
    expect(useToolStore.getState().tool).toBe('crop');

    // チャンク 1 が拒否されても startCrop 自身の要求ではないため crop は破棄されず、直後に startCrop preview が送出される
    await act(async () => {
      dChunk1.resolve(
        makeStepResult({
          doc,
          layers: tree,
          rejected: {
            index: 0,
            problem: { code: 'Invalid', message: '先行チャンク拒否', issues: [] },
          },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useImageStore.getState().crop).not.toBeNull();
    expect(useToolStore.getState().tool).toBe('crop');
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1]).toEqual([
      { type: 'preview', edit: { type: 'setEnabled', node: 5, enabled: false } },
    ]);

    // 今度は startCrop 自身の preview が拒否 → 初めて crop が解除され元のツール smudge へ戻る
    await act(async () => {
      dCropPreview.resolve(
        makeStepResult({
          doc,
          layers: tree,
          rejected: {
            index: 0,
            problem: { code: 'Invalid', message: '切り抜きプレビュー拒否', issues: [] },
          },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useImageStore.getState().crop).toBeNull();
    expect(useToolStore.getState().tool).toBe('smudge');

    // ケース B：保留 FIFO に未送出のまま残っている startCrop を cancelCrop() すると、未送出 preview 自体が除去され冗長な cancelPreview も送られない
    vi.mocked(stepEdit).mockClear();
    const dChunk2 = deferred<EditStepResultDto>();
    const dFinish2 = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(dChunk2.promise).mockReturnValueOnce(dFinish2.promise);

    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(30, 30) });
    fireEvent.pointerUp(canvas, { pointerId: 2, ...clientForImage(30, 30) });
    act(() => {
      startCrop();
      cancelCrop();
    });
    expect(useImageStore.getState().crop).toBeNull();
    expect(useToolStore.getState().tool).toBe('smudge');

    await act(async () => {
      dChunk2.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 2, head: 1, provisional: true } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    await act(async () => {
      dFinish2.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 3, head: 3, provisional: false } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    // 未送出の cropPreview も cancelPreview も一切送られず、1 ストローク目の chunk + commitPreview の 2 回のみで完結
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1]).toEqual([
      { type: 'commitPreview', mode: 'step' },
    ]);
  });

  it('R3-M1 回帰：先行要求が rejected でも onRejected 内で送出された次バッチの selectCreated が消去されず作成ノードが選ばれる', async () => {
    const layer = makeLayer(10, { kind: 'pixel', name: '画素 1', paintNode: 9, indexInChain: 0 });
    const tree = makeTree([layer]);
    const doc: EditorDoc = {
      order: [9, 10],
      nodes: {
        9: makeNode(9, 'paint.actions'),
        10: makeNode(10, 'layer.blend'),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 10 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await openTestEditor({ layers: tree, doc });
    selectTool('smudge');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    const dChunk1 = deferred<EditStepResultDto>();
    const dAddAdj = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(dChunk1.promise).mockReturnValueOnce(dAddAdj.promise);

    // 1 ストローク目 finishing 待機中に addAdjustmentLayer（selectCreated: true）を呼ぶ → 保留 FIFO へ入る
    expect(useEditorStore.getState().selected).toBeNull();
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(20, 20) });
    act(() => {
      addAdjustmentLayer('adjust.exposure');
    });
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // 先行チャンク 1 が rejected → onRejected 内で addAdjustmentLayer が送出され rt.selectCreated = true が立つ
    await act(async () => {
      dChunk1.resolve(
        makeStepResult({
          doc,
          layers: tree,
          rejected: {
            index: 0,
            problem: { code: 'Invalid', message: 'チャンク 1 拒否', issues: [] },
          },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1][0]).toMatchObject({
      type: 'addAdjustmentLayer',
      op: 'adjust.exposure',
    });

    // addAdjustmentLayer が created: [31, 30] を返す → rt.selectCreated が消えていないため null のままにならず作成ノード 30 が選ばれる！
    const adjLayer = makeLayer(30, {
      kind: 'adjustment',
      name: '露出',
      paintNode: null,
      opNode: 31,
      opName: 'adjust.exposure',
      format: null,
      indexInChain: 1,
    });
    const nextTree = makeTree([layer, adjLayer]);
    const nextDoc: EditorDoc = {
      order: [9, 10, 31, 30],
      nodes: {
        ...doc.nodes,
        31: makeNode(31, 'adjust.exposure', { v: 1 }),
        30: makeNode(30, 'layer.blend', { v: 2 }),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 30 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await act(async () => {
      dAddAdj.resolve(
        makeStepResult({
          doc: nextDoc,
          layers: nextTree,
          created: [31, 30],
          status: { rev: 2, head: 2, provisional: false },
        }),
      );
      await Promise.resolve();
    });
    expect(useEditorStore.getState().selected).toBe(30);
    expect(useImageStore.getState().selectedLayerId).toBe(30);
    expect(useImageStore.getState().floatingEditor).toEqual({ layerId: 30, tab: 'adjust' });
  });

  it('R3-M2 & R3-m1 回帰：クリーン文書での pointerup 直後〜finish 完了まで pendingSteps が途切れず true を保ち、ゲート中の commitLayerBlend チケットも finish 完了で早解除されない', async () => {
    const layer = makeLayer(10, { kind: 'pixel', name: '画素 1', paintNode: 9, indexInChain: 0 });
    const tree = makeTree([layer]);
    const doc: EditorDoc = {
      order: [9, 10],
      nodes: {
        9: makeNode(9, 'paint.actions'),
        10: makeNode(10, 'layer.blend'),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 10 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await openTestEditor({ layers: tree, doc });
    selectTool('smudge');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    const dChunk1 = deferred<EditStepResultDto>();
    const dFinish = deferred<EditStepResultDto>();
    const dBlendCommit = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(dChunk1.promise)
      .mockReturnValueOnce(dFinish.promise)
      .mockReturnValueOnce(dBlendCommit.promise);

    // クリーン文書：ドラッグ開始（paintStream 仮描画中）は pendingSteps === false
    expect(useEditorStore.getState().pendingSteps).toBe(false);
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    expect(useEditorStore.getState().pendingSteps).toBe(false);

    // pointerup で finishingRetouch（!finishSent）に入った瞬間から pendingSteps === true に即時同期される（R3-M2）
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(20, 20) });
    expect(useEditorStore.getState().pendingSteps).toBe(true);

    // チャンク 1 完了 → settle で sendStreamFinish が commitPreview(step) を送出し、applyResult 後も pendingSteps は false へ巻き戻らない！（R3-M2）
    await act(async () => {
      dChunk1.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 2, head: 1, provisional: true } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(useEditorStore.getState().pendingSteps).toBe(true);

    // finish 飛行中（finishSent === true）に commitLayerBlend を呼ぶ → 保留 FIFO 下界を含めたチケット番号が返る（R3-m1）
    let ticket: number | null = null;
    act(() => {
      ticket = commitLayerBlend(10, 0.4);
    });
    expect(ticket).not.toBeNull();
    expect(ticket!).toBeGreaterThan(useEditorStore.getState().acked);

    // finish 完了時点では commitLayerBlend がまだ保留／飛行中のため、acked < ticket かつ pendingSteps === true のまま！
    await act(async () => {
      dFinish.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 3, head: 3, provisional: false } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(3);
    expect(useEditorStore.getState().acked).toBeLessThan(ticket!);
    expect(useEditorStore.getState().pendingSteps).toBe(true);

    // commitLayerBlend 完了で acked >= ticket かつ pendingSteps === false に収束する
    await act(async () => {
      dBlendCommit.resolve(
        makeStepResult({
          doc,
          layers: makeTree([{ ...layer, opacity: 0.4 }]),
          status: { rev: 4, head: 4, provisional: false },
        }),
      );
      await Promise.resolve();
    });
    expect(useEditorStore.getState().acked).toBeGreaterThanOrEqual(ticket!);
    expect(useEditorStore.getState().pendingSteps).toBe(false);
  });

  it('R2-M1 回帰（正常）：finishingRetouch 中の素早い 2 ストローク目タップとレイヤー可視切替（ctx.push）で 1 ストローク目・2 ストローク目とも消失せず到着順で確定される', async () => {
    const layer = makeLayer(10, { kind: 'pixel', name: '画素 1', paintNode: 9, indexInChain: 0 });
    const tree = makeTree([layer]);
    const doc: EditorDoc = {
      order: [9, 10],
      nodes: {
        9: makeNode(9, 'paint.actions'),
        10: makeNode(10, 'layer.blend'),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 10 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await openTestEditor({ layers: tree, doc });
    selectTool('smudge');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    const dChunk1 = deferred<EditStepResultDto>();
    const dFinish1 = deferred<EditStepResultDto>();
    const dStroke2 = deferred<EditStepResultDto>();
    const dVisible = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(dChunk1.promise)
      .mockReturnValueOnce(dFinish1.promise)
      .mockReturnValueOnce(dStroke2.promise)
      .mockReturnValueOnce(dVisible.promise);

    // 1 ストローク目：チャンク 1 飛行中に pointerup
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(50, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(50, 20) });

    // 2 ストローク目：1 ストローク目 finishing 中に素早い単タップ完了 → 単一 paint として FIFO へ投入される
    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(120, 80) });
    fireEvent.pointerUp(canvas, { pointerId: 2, ...clientForImage(120, 80) });

    // 続けて ctx.push（setLayerVisible）を実行しても、pointerup 済み 1 ストローク目・2 ストローク目を破棄せず FIFO 末尾へ投入される
    act(() => {
      setLayerVisible(10, false);
    });
    expect(useEditorStore.getState().pendingSteps).toBe(true);
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // 1) チャンク 1 完了 → 1 ストローク目の [tail1, commitPreview] を単独送出
    await act(async () => {
      dChunk1.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 2, head: 1, provisional: true } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1].map((s) => s.type)).toEqual([
      'paintStream',
      'commitPreview',
    ]);

    // 2) 1 ストローク目 finish 完了 → 2 ストローク目の単一 paint が単独送出される（サイレント消失しない！）
    await act(async () => {
      dFinish1.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 3, head: 3, provisional: false } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(3);
    const call3 = vi.mocked(stepEdit).mock.calls[2]![1] as EditStepDto[];
    expect(call3.map((s) => s.type)).toEqual(['paint']);
    const act2 = (call3[0] as Extract<EditStepDto, { type: 'paint' }>)
      .actions[0] as RetouchActionJson;
    expect(act2.skipFirst).toBe(false);
    expect(unpackFixedPoints(act2.points)).toEqual([[120 * 256, 80 * 256]]);

    // 3) 2 ストローク目完了 → 最後に setLayerVisible(10, false) が送出される
    await act(async () => {
      dStroke2.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 4, head: 4, provisional: false } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(4);
    expect(vi.mocked(stepEdit).mock.calls[3]![1]).toEqual([
      { type: 'setLayerVisible', layer: 10, visible: false },
    ]);

    await act(async () => {
      dVisible.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 5, head: 5, provisional: false } }),
      );
      await Promise.resolve();
    });
    expect(useEditorStore.getState().pendingSteps).toBe(false);

    // 4) finishingRetouch 中に overlay タグ付き pen ストロークが保留された状態で dispose しても dropPendingOverlay で解放される
    vi.mocked(stepEdit).mockClear();
    const dHold = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(dHold.promise);
    const ctrl = editorController()!;
    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 3, ...clientForImage(20, 20) });
    act(() => {
      selectTool('pen');
    });
    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, ...clientForImage(40, 40) });
    fireEvent.pointerUp(canvas, { pointerId: 4, ...clientForImage(45, 40) });
    expect(ctrl.overlayCount).toBe(1);
    expect(stepEdit).toHaveBeenCalledTimes(1);
    await closeEditor();
    expect(ctrl.overlayCount).toBe(0);
  });

  it('R2-M1 回帰（異常）：finishingRetouch の finish が拒否されたとき、保留中後続ステップより必ず先に cancelPreview が単独送出される', async () => {
    const layer = makeLayer(10, { kind: 'pixel', name: '画素 1', paintNode: 9, indexInChain: 0 });
    const tree = makeTree([layer]);
    const doc: EditorDoc = {
      order: [9, 10],
      nodes: {
        9: makeNode(9, 'paint.actions'),
        10: makeNode(10, 'layer.blend'),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 10 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await openTestEditor({ layers: tree, doc });
    selectTool('blur');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    const dChunk1 = deferred<EditStepResultDto>();
    const dFinish = deferred<EditStepResultDto>();
    const dCancel = deferred<EditStepResultDto>();
    const dVisible = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(dChunk1.promise)
      .mockReturnValueOnce(dFinish.promise)
      .mockReturnValueOnce(dCancel.promise)
      .mockReturnValueOnce(dVisible.promise);

    // 1 ストローク目：チャンク 1 完了 → finish 送出中（finishSent === true）
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(20, 20) });
    fireEvent.pointerMove(canvas, { pointerId: 1, ...clientForImage(60, 20) });
    fireEvent.pointerUp(canvas, { pointerId: 1, ...clientForImage(60, 20) });
    await act(async () => {
      dChunk1.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 2, head: 1, provisional: true } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1].map((s) => s.type)).toEqual([
      'paintStream',
      'commitPreview',
    ]);

    // finish 飛行中に後続ステップ（setLayerVisible）を実行 → FIFO へ保留される
    act(() => {
      setLayerVisible(10, false);
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);

    // finish が拒否（onRejected）→ 保留していた setLayerVisible より先に cancelPreview が単独送出される！
    await act(async () => {
      dFinish.resolve(
        makeStepResult({
          doc,
          layers: tree,
          rejected: {
            index: 0,
            problem: { code: 'Invalid', message: '末尾チャンク拒否', issues: [] },
          },
        }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(3);
    expect(vi.mocked(stepEdit).mock.calls[2]![1]).toEqual([{ type: 'cancelPreview' }]);

    // cancelPreview 完了後に初めて後続の setLayerVisible が送出される
    await act(async () => {
      dCancel.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 1, head: 1, provisional: false } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(4);
    expect(vi.mocked(stepEdit).mock.calls[3]![1]).toEqual([
      { type: 'setLayerVisible', layer: 10, visible: false },
    ]);

    await act(async () => {
      dVisible.resolve(
        makeStepResult({ doc, layers: tree, status: { rev: 2, head: 2, provisional: false } }),
      );
      await Promise.resolve();
    });
    expect(useEditorStore.getState().pendingSteps).toBe(false);
  });
});

// ===== 3. ⌥+クリック ソース指定・未指定トースト・aligned ON/OFF・ソース十字 '+' =====

describe('M23 段 6：⌥+クリック ソース指定・aligned ON/OFF・ソース十字ライブ追従', () => {
  it('コピースタンプ：未指定ドラッグをトースト案内でブロックし、⌥+クリックでスポイト誤爆せず座標バッジ・詳細・ソース十字を更新し aligned ON/OFF が正しく働く', async () => {
    await openTestEditor();
    selectTool('cloneStamp');
    useToolStore.setState({ cloneAligned: true, cloneFlow: 80, softStabilizer: 0 });

    render(
      <>
        <EditorCanvas />
        <ToolSettings />
      </>,
    );
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // 1) 未指定でドラッグ開始 → stepEdit を送らず日本語トースト表示
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(150, 120) });
    expect(stepEdit).not.toHaveBeenCalled();
    expect(useImageStore.getState().retouchStreaming).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.brush.sourceRequired);

    // 2) Alt 押下でソース指定モード（一時スポイトにしない・上部案内バナー表示）
    act(() => {
      handleEditorKey(new KeyboardEvent('keydown', { key: 'Alt', altKey: true, cancelable: true }));
    });
    expect(useImageStore.getState().temporary).toBeNull();
    expect(useImageStore.getState().sourcePickMode).toBe(true);
    expect(screen.getByText(t.brush.pickSourceBanner)).toBeInTheDocument();

    // 3) ⌥+クリック (100, 80) → sampleEdit は呼ばれず、cloneSource・ソース十字 '+' が更新（主バーは 1280pt 収容のため座標バッジなし、［詳細 ▾］内のみ表示）
    fireEvent.pointerDown(canvas, {
      pointerId: 2,
      button: 0,
      altKey: true,
      ...clientForImage(100, 80),
    });
    expect(sampleEdit).not.toHaveBeenCalled();
    expect(stepEdit).not.toHaveBeenCalled();
    expect(useImageStore.getState().cloneSource).toEqual({
      point: [100 * 256, 80 * 256],
      delta: null,
    });
    expect(document.querySelector('[data-source-badge="clone"]')).toBeNull();

    const crosshair0 = document.querySelector('[data-source-crosshair="true"]')!;
    expect(crosshair0).toHaveAttribute('data-source-x', '100');
    expect(crosshair0).toHaveAttribute('data-source-y', '80');

    act(() => {
      handleEditorKeyUp(new KeyboardEvent('keyup', { key: 'Alt' }));
    });
    expect(useImageStore.getState().sourcePickMode).toBe(false);

    // 3b) 最初のストロークを Escape 中断しても cloneSource.delta は未確定 null へ戻る（誤ロックしない）
    const dAbort = deferred<EditStepResultDto>();
    const dAbortCancel = deferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReturnValueOnce(dAbort.promise)
      .mockReturnValueOnce(dAbortCancel.promise);
    fireEvent.pointerDown(canvas, { pointerId: 20, button: 0, ...clientForImage(140, 110) });
    expect(useImageStore.getState().cloneSource?.delta).toEqual([-40 * 256, -30 * 256]);
    act(() => {
      handleEditorKey(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    });
    expect(useImageStore.getState().cloneSource?.delta).toBeNull();
    await act(async () => {
      dAbort.resolve(makeStepResult({ status: { rev: 2, head: 1, provisional: true } }));
      await Promise.resolve();
      await Promise.resolve();
    });
    await act(async () => {
      dAbortCancel.resolve(makeStepResult({ status: { rev: 1, head: 1, provisional: false } }));
      await Promise.resolve();
    });
    vi.mocked(stepEdit).mockClear();

    // 4) aligned ON：1 ストローク目 (150, 120) で delta = S - D_0 = (-50, -40) 確定
    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, ...clientForImage(150, 120) });
    fireEvent.pointerUp(canvas, { pointerId: 3, ...clientForImage(150, 120) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    const firstAction = (
      vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<EditStepDto, { type: 'paintStream' }>
    ).actions[0] as RetouchActionJson;
    expect(firstAction.kind).toEqual({
      tool: 'clone',
      delta: { x: -50 * 256, y: -40 * 256 },
      flow: 80,
      blend: 'normal',
    });

    // aligned 確定後のホバー (180, 140) でソース十字が delta 連動で (130, 100) へリアルタイム追従
    fireEvent.pointerMove(canvas, { pointerId: 3, ...clientForImage(180, 140) });
    const crosshairHover = document.querySelector('[data-source-crosshair="true"]')!;
    expect(crosshairHover).toHaveAttribute('data-source-x', '130');
    expect(crosshairHover).toHaveAttribute('data-source-y', '100');

    // 2 ストローク目 (200, 160)：aligned ON なので 1 ストローク目と同じ delta (-50, -40) を維持！
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, ...clientForImage(200, 160) });
    fireEvent.pointerUp(canvas, { pointerId: 4, ...clientForImage(200, 160) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    const secondAction = (
      vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<EditStepDto, { type: 'paintStream' }>
    ).actions[0] as RetouchActionJson;
    expect(secondAction.kind).toEqual({
      tool: 'clone',
      delta: { x: -50 * 256, y: -40 * 256 },
      flow: 80,
      blend: 'normal',
    });

    // 5) ［詳細 ▾］ポップオーバーでソース座標表示を確認し、位置合わせ OFF に切替 → 毎筆 delta 再計算
    fireEvent.click(
      screen.getByRole('button', { name: t.brush.detailTitle(t.toolNames.cloneStamp) }),
    );
    expect(screen.getByText(t.brush.sourceDetailSet('100', '80'))).toBeInTheDocument();
    fireEvent.click(screen.getByRole('switch', { name: t.brush.cloneAligned }));
    expect(useToolStore.getState().cloneAligned).toBe(false);
    expect(useImageStore.getState().cloneSource?.delta).toBeNull();

    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(canvas, { pointerId: 5, button: 0, ...clientForImage(200, 160) });
    fireEvent.pointerUp(canvas, { pointerId: 5, ...clientForImage(200, 160) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    const unalignedAction = (
      vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<EditStepDto, { type: 'paintStream' }>
    ).actions[0] as RetouchActionJson;
    expect(unalignedAction.kind).toEqual({
      tool: 'clone',
      delta: { x: -100 * 256, y: -80 * 256 },
      flow: 80,
      blend: 'normal',
    });
    // pointerup 後に aligned OFF なので delta は null へ戻る
    expect(useImageStore.getState().cloneSource?.delta).toBeNull();
  });
});

// ===== 4. 修復ブラシ（スポット修復 J / 修復ブラシ ⇧J）：赤マスク仮描画・単一確定・失敗時破棄 =====

describe('M23 段 6：修復ブラシ（spotHeal / healBrush）赤マスク仮描画・単一確定・失敗時破棄', () => {
  it('スポット修復はドラッグ中赤マスク仮描画→pointerup 単一 paint 確定し、Escape で 0 汚染消去・TooLarge 拒否で即オーバーレイ破棄する', async () => {
    await openTestEditor();
    selectTool('spotHeal');
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);
    const ctrl = editorController()!;

    // 1) Escape キャンセル：赤マスクが消えて stepEdit は 0 回
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(50, 50) });
    expect(ctrl.drawingHeal).toBe(true);
    expect(ctrl.overlayCount).toBe(1);
    act(() => {
      handleEditorKey(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    });
    expect(ctrl.drawingHeal).toBe(false);
    expect(ctrl.overlayCount).toBe(0);
    expect(stepEdit).not.toHaveBeenCalled();

    // 2) 通常確定：非ストリーミング単一 paint ステップ（skipFirst: false, prevDab なし）
    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(60, 60) });
    fireEvent.pointerMove(canvas, { pointerId: 2, ...clientForImage(90, 60) });
    expect(stepEdit).not.toHaveBeenCalled();
    fireEvent.pointerUp(canvas, { pointerId: 2, ...clientForImage(90, 60) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(1);
    const healStep = vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<
      EditStepDto,
      { type: 'paint' }
    >;
    expect(healStep.type).toBe('paint');
    const healAct = healStep.actions[0] as RetouchActionJson;
    expect(healAct.kind).toEqual({ tool: 'heal', mode: { mode: 'spot' } });
    expect(healAct.skipFirst).toBe(false);
    expect(healAct.carryRem).toBe(0);
    expect('prevDab' in healAct).toBe(false);

    // 3) Rust 拒否（TooLarge）時に仮赤マスクオーバーレイが残留せず即破棄される
    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValueOnce(
        makeStepResult({
          rejected: {
            index: 0,
            problem: { code: 'TooLarge', message: '修復範囲が大きすぎます', issues: [] },
          },
        }),
      );
    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, ...clientForImage(100, 100) });
    fireEvent.pointerUp(canvas, { pointerId: 3, ...clientForImage(120, 100) });
    await waitFor(() => expect(ctrl.overlayCount).toBe(0));
    expect(useNoticeStore.getState().message).toBe('修復範囲が大きすぎます');

    // 4) IPC 失敗（onFailed）時にも仮赤マスクオーバーレイが即破棄される
    vi.mocked(stepEdit).mockReset().mockRejectedValueOnce(new Error('network fail'));
    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, ...clientForImage(110, 110) });
    fireEvent.pointerUp(canvas, { pointerId: 4, ...clientForImage(125, 110) });
    await waitFor(() => expect(ctrl.overlayCount).toBe(0));
  });

  it('修復ブラシ（healBrush）は未指定ブロック・⌥+クリック指定・ドラッグ中ソース十字追従・単一 paint 確定が動作する', async () => {
    await openTestEditor();
    selectTool('healBrush');
    render(
      <>
        <EditorCanvas />
        <ToolSettings />
      </>,
    );
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // 未指定はブロック
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(120, 100) });
    expect(stepEdit).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBe(t.brush.sourceRequired);

    // ⌥+クリック (80, 60) で指定
    fireEvent.pointerDown(canvas, {
      pointerId: 2,
      button: 0,
      altKey: true,
      ...clientForImage(80, 60),
    });
    const badge = document.querySelector('[data-source-badge="heal"]')!;
    expect(badge).toHaveAttribute('data-source-set', 'true');
    expect(badge.textContent).toBe(t.brush.sourceCoords('80', '60'));

    // ドラッグ開始 (120, 100) -> delta = (-40, -40)、ドラッグ移動 (135, 115) -> ソース十字 (95, 75)
    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, ...clientForImage(120, 100) });
    fireEvent.pointerMove(canvas, { pointerId: 3, ...clientForImage(135, 115) });
    const crosshair = document.querySelector('[data-source-crosshair="true"]')!;
    expect(crosshair).toHaveAttribute('data-source-x', '95');
    expect(crosshair).toHaveAttribute('data-source-y', '75');

    fireEvent.pointerUp(canvas, { pointerId: 3, ...clientForImage(135, 115) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(1);
    const step = vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<
      EditStepDto,
      { type: 'paint' }
    >;
    expect(step.type).toBe('paint');
    expect((step.actions[0] as RetouchActionJson).kind).toEqual({
      tool: 'heal',
      mode: { mode: 'source', delta: { x: -40 * 256, y: -40 * 256 } },
    });
    // 完了後は delta をリセットしつつ source 点自体は保持
    expect(useImageStore.getState().healSource).toEqual({
      point: [80 * 256, 60 * 256],
      delta: null,
    });
  });
});

// ===== 5. 右パネル最下部「背景」行・ターゲットルーティング・ブロック案内・OpsPanel v2 要約 =====

describe('M23 段 6：右パネル「背景」行・ターゲットルーティング・OpsPanel v2 要約', () => {
  it('「背景」行クリックで background ターゲットへ切替＆描画後も維持し、画像レイヤー選択・調整／グループ選択ブロックが正しく働く', async () => {
    const imgLayer = makeLayer(20, {
      kind: 'image',
      name: '配置写真',
      paintNode: null,
      fixedInput: 1,
      format: 'rgba8',
      indexInChain: 0,
    });
    const adjLayer = makeLayer(30, {
      kind: 'adjustment',
      name: '露出',
      paintNode: null,
      opNode: 31,
      opName: 'adjust.exposure',
      format: null,
      indexInChain: 1,
    });
    const tree = makeTree([imgLayer, adjLayer], {
      rootHasAlpha: false,
      rootFormat: 'rgb8',
    });
    const doc: EditorDoc = {
      order: [20, 31, 30],
      nodes: {
        20: makeNode(20, 'layer.blend', { v: 2 }),
        31: makeNode(31, 'adjust.exposure', { v: 1 }),
        30: makeNode(30, 'layer.blend', { v: 2 }),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 30 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };

    await openTestEditor({ layers: tree, doc, format: 'rgba8' });
    render(
      <>
        <EditorCanvas />
        <ImageLayersPanel />
      </>,
    );
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // 1) 最下部に「背景」ターゲット行が表示され（data-layer-item には含めない）、不透明タグが出る
    expect(document.querySelectorAll('[data-layer-item]')).toHaveLength(2);
    const bgItem = document.querySelector('[data-layer-background="true"]')!;
    expect(bgItem).toBeInTheDocument();
    expect(bgItem.textContent).toContain(t.layers.backgroundName);
    expect(bgItem.textContent).toContain(t.layers.backgroundOpaqueTag);

    // 2) 初期選択の調整レイヤー 30 上で指先ドラッグ → ブロック＆案内トースト
    selectTool('smudge');
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, ...clientForImage(40, 40) });
    expect(stepEdit).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBe(t.layers.paintBlocked.notPixel);

    // 3) 「背景」行をクリック → selectedLayerId === null / backgroundSelected === true
    const bgBtn = document.querySelector<HTMLButtonElement>('[data-layer-background-btn]')!;
    fireEvent.click(bgBtn);
    expect(useImageStore.getState().selectedLayerId).toBeNull();
    expect(useImageStore.getState().backgroundSelected).toBe(true);
    expect(bgItem).toHaveAttribute('data-selected', 'true');

    // 不透明背景選択時は消しゴムが拒否される
    selectTool('eraser');
    expect(useToolStore.getState().tool).toBe('smudge');
    expect(useNoticeStore.getState().message).toBe(t.brush.opaqueBackgroundEraserUnavailable);

    // 背景上で指先ストリーミング → target: { type: 'background' } で送信され、applyView 後も背景選択を維持！
    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(50, 50) });
    fireEvent.pointerUp(canvas, { pointerId: 2, ...clientForImage(60, 50) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    const bgStep = vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<
      EditStepDto,
      { type: 'paintStream' }
    >;
    expect(bgStep.target).toEqual({ type: 'background' });
    expect(useImageStore.getState().selectedLayerId).toBeNull();
    expect(useImageStore.getState().backgroundSelected).toBe(true);

    // 4) 画像レイヤー 20 を選択してスポット修復 → target: { type: 'layer', node: 20 } で送信
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectLayer(20);
      selectTool('spotHeal');
    });
    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, ...clientForImage(70, 70) });
    fireEvent.pointerUp(canvas, { pointerId: 3, ...clientForImage(80, 70) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    const imgStep = vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<
      EditStepDto,
      { type: 'paint' }
    >;
    expect(imgStep.target).toEqual({ type: 'layer', node: 20 });

    // 5) レイヤー切替によるストリーミング中断（cancelPreview 送信）
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectLayer(20);
      selectTool('smudge');
    });
    const dSw1 = deferred<EditStepResultDto>();
    const dSwCancel = deferred<EditStepResultDto>();
    vi.mocked(stepEdit).mockReturnValueOnce(dSw1.promise).mockReturnValueOnce(dSwCancel.promise);
    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, ...clientForImage(40, 40) });
    fireEvent.pointerMove(canvas, { pointerId: 4, ...clientForImage(80, 40) });
    act(() => {
      selectLayer(null);
    });
    expect(useImageStore.getState().retouchStreaming).toBe(false);
    await act(async () => {
      dSw1.resolve(
        makeStepResult({ layers: tree, doc, status: { rev: 2, head: 1, provisional: true } }),
      );
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(stepEdit).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1]).toEqual([{ type: 'cancelPreview' }]);
    await act(async () => {
      dSwCancel.resolve(
        makeStepResult({ layers: tree, doc, status: { rev: 1, head: 1, provisional: false } }),
      );
      await Promise.resolve();
    });

    // 6) グループレイヤー選択中の描画・修正ブロック案内
    vi.mocked(stepEdit).mockClear();
    const grpLayer = makeLayer(40, {
      kind: 'isolatedGroup',
      name: 'グループ',
      paintNode: null,
      format: null,
      indexInChain: 2,
    });
    const treeWithGrp = makeTree([imgLayer, adjLayer, grpLayer], {
      rootHasAlpha: false,
      rootFormat: 'rgb8',
    });
    act(() => {
      const curView = useImageStore.getState().view!;
      useImageStore.setState({
        view: { ...curView, layers: treeWithGrp },
        selectedLayerId: 40,
        selectedLayerIds: [40],
        backgroundSelected: false,
      });
    });
    fireEvent.pointerDown(canvas, { pointerId: 5, button: 0, ...clientForImage(40, 40) });
    expect(stepEdit).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBe(t.layers.paintBlocked.notPixel);
  });

  it('OpsPanel で softStroke・gradient・retouch を含む paint.actions v2 ノードが自然な日本語で要約・展開表示され例外や undefined を出さない', async () => {
    const v2Actions: JsonValue[] = [
      {
        type: 'softStroke',
        tool: 'brush',
        color: { rgba: [255, 0, 0, 255] },
        blend: 'normal',
        brush: { shape: 'circle', size: 20, hardness: 50, spacing: 25 },
        flow: 100,
        opacity: 100,
        frame: 0,
        points: packFixedPoints([[2560, 2560]]),
      },
      {
        type: 'gradient',
        kind: 'linear',
        start: { x: 0, y: 0 },
        end: { x: 25600, y: 0 },
        stops: [
          { pos: 0, color: [0, 0, 0, 255] },
          { pos: 65535, color: [255, 255, 255, 255] },
        ],
        opacity: 100,
        blend: 'normal',
        dither: true,
        frame: 0,
      },
      {
        type: 'retouch',
        kind: { tool: 'smudge', strength: 60 },
        brush: { shape: 'circle', size: 24, hardness: 50, spacing: 25 },
        points: packFixedPoints([[5120, 5120]]),
        carryRem: 0,
        skipFirst: false,
        frame: 0,
      },
    ];

    const doc: EditorDoc = {
      order: [1, 2],
      nodes: {
        1: makeNode(1, 'paint.actions', {
          v: 2,
          params: { actions: [] },
          log: { field: 'actions', count: 3 },
        }),
        2: makeNode(2, 'paint.actions', {
          v: 2,
          inputs: [{ from: 'node', id: 1 }],
          params: { actions: v2Actions },
          log: null,
        }),
      },
      outputs: [
        { id: 0, from: { from: 'node', id: 2 }, format: { type: 'keep' }, expand: { type: 'one' } },
      ],
    };

    await openTestEditor({ doc });
    useEditorStore.setState({ selected: 1 });
    render(<OpsPanel size={{ w: 400, h: 300 }} />);

    // log あり・log なし（生 actions 配列）どちらも「描画」「3 本」と自然に表示され undefined が出ない
    expect(screen.getAllByText('描画')).toHaveLength(2);
    expect(screen.getAllByText(t.strokeCount('3'))).toHaveLength(2);
    expect(document.body.textContent).not.toContain('undefined');

    // 展開本体で「描いたもの」=「3」が表示され、破壊的な［リセット］ボタンは出ない
    expect(screen.getByText('描いたもの')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: t.resetOpLabel('描画') })).not.toBeInTheDocument();

    // log なしの生 v2 ノード 2 へ切替えても例外なく「3」表示・リセットなし
    act(() => {
      useEditorStore.setState({ selected: 2 });
    });
    expect(screen.getByText('描いたもの')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: t.resetOpLabel('描画') })).not.toBeInTheDocument();
  });

  it('M2 & Minor 1 回帰：↑/↓ で最背面レイヤー⇔背景行をワープせず往復でき、背景明示選択中の追加は背景直上 (at: 0) になる', async () => {
    const bottomLayer = makeLayer(10, {
      kind: 'pixel',
      name: '下のレイヤー',
      indexInChain: 0,
    });
    const topLayer = makeLayer(20, {
      kind: 'pixel',
      name: '上のレイヤー',
      indexInChain: 1,
    });
    const tree = makeTree([bottomLayer, topLayer]);
    const doc: EditorDoc = {
      order: [9, 10, 19, 20],
      nodes: {
        9: makeNode(9, 'paint.actions'),
        10: makeNode(10, 'layer.blend'),
        19: makeNode(19, 'paint.actions'),
        20: makeNode(20, 'layer.blend'),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 20 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await openTestEditor({ layers: tree, doc });
    // 初期選択は最前面の 20
    expect(useImageStore.getState().selectedLayerId).toBe(20);
    // 最前面 + ↑ は停止（false）
    expect(selectAdjacentLayer(-1)).toBe(false);
    expect(useImageStore.getState().selectedLayerId).toBe(20);
    // 20 + ↓ -> 10
    expect(selectAdjacentLayer(1)).toBe(true);
    expect(useImageStore.getState().selectedLayerId).toBe(10);
    // 最背面 10 + ↓ -> 背景（selectedLayerId: null, backgroundSelected: true）
    expect(selectAdjacentLayer(1)).toBe(true);
    expect(useImageStore.getState().selectedLayerId).toBeNull();
    expect(useImageStore.getState().backgroundSelected).toBe(true);
    // 背景 + ↓ は最前面へワープせず背景に留まる（false）
    expect(selectAdjacentLayer(1)).toBe(false);
    expect(useImageStore.getState().selectedLayerId).toBeNull();
    expect(useImageStore.getState().backgroundSelected).toBe(true);

    // Minor 1：背景明示選択中は insertTargetAboveLayer / 各レイヤー追加が背景直上（at: 0）になる
    expect(insertTargetAboveLayer(tree, null, true)).toEqual({ target: { type: 'root' }, at: 0 });
    expect(insertTargetAboveLayer(tree, null, false)).toEqual({
      target: { type: 'root' },
      at: null,
    });
    vi.mocked(stepEdit).mockClear();
    addPixelLayer();
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls[0]![1][0]).toMatchObject({
      type: 'addPixelLayer',
      target: { type: 'root' },
      at: 0,
    });
    vi.mocked(stepEdit).mockClear();
    addAdjustmentLayer('adjust.exposure');
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls[0]![1][0]).toMatchObject({
      type: 'addAdjustmentLayer',
      target: { type: 'root' },
      at: 0,
    });
    vi.mocked(stepEdit).mockClear();
    addGroupLayer();
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls[0]![1][0]).toMatchObject({
      type: 'addGroupLayer',
      target: { type: 'root' },
      at: 0,
    });

    // 背景 + ↑ -> 最背面レイヤー 10 へ戻る
    expect(selectAdjacentLayer(-1)).toBe(true);
    expect(useImageStore.getState().selectedLayerId).toBe(10);
    expect(useImageStore.getState().backgroundSelected).toBe(false);
    // 10 + ↑ -> 20
    expect(selectAdjacentLayer(-1)).toBe(true);
    expect(useImageStore.getState().selectedLayerId).toBe(20);
  });

  it('オフセット (ox, oy) 付きレイヤー上での ⌥+クリック → cloneStamp/healBrush の delta・ソース十字一致と、全レイヤー削除後の backboneTail 復帰', async () => {
    const offsetLayer = makeLayer(20, {
      kind: 'pixel',
      name: 'ずれた画素',
      width: 240,
      height: 180,
      offset: { x: 40, y: 25 },
      paintNode: 19,
      indexInChain: 0,
    });
    const tree = makeTree([offsetLayer]);
    const doc: EditorDoc = {
      order: [19, 20],
      nodes: {
        19: makeNode(19, 'paint.actions'),
        20: makeNode(20, 'layer.blend'),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 20 },
          format: { type: 'keep' },
          expand: { type: 'one' },
        },
      ],
    };
    await openTestEditor({ layers: tree, doc });
    render(<EditorCanvas />);
    const canvas = screen.getByRole('img') as HTMLCanvasElement;
    setupCanvasGeometry(canvas);

    // 1) オフセット (40, 25) 付きレイヤー選択中に cloneStamp で ⌥+クリック (100, 80) -> (150, 120) 開始
    //    delta はレイヤーオフセット非シフトの厳密キャンバス座標差 (-50, -40)
    selectTool('cloneStamp');
    fireEvent.pointerDown(canvas, {
      pointerId: 1,
      button: 0,
      altKey: true,
      ...clientForImage(100, 80),
    });
    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, ...clientForImage(150, 120) });
    fireEvent.pointerMove(canvas, { pointerId: 2, ...clientForImage(170, 130) });
    const cloneCrosshair = document.querySelector('[data-source-crosshair="true"]')!;
    expect(cloneCrosshair).toHaveAttribute('data-source-x', '120');
    expect(cloneCrosshair).toHaveAttribute('data-source-y', '90');
    fireEvent.pointerUp(canvas, { pointerId: 2, ...clientForImage(170, 130) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    const cloneStep = vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<
      EditStepDto,
      { type: 'paintStream' }
    >;
    expect(cloneStep.target).toEqual({ type: 'layer', node: 20 });
    expect((cloneStep.actions[0] as RetouchActionJson).kind).toEqual({
      tool: 'clone',
      delta: { x: -50 * 256, y: -40 * 256 },
      flow: 100,
      blend: 'normal',
    });

    // 2) healBrush でも同様に非シフトの厳密キャンバス座標差 (-50, -40) とソース十字一致
    vi.mocked(stepEdit).mockClear();
    selectTool('healBrush');
    fireEvent.pointerDown(canvas, {
      pointerId: 3,
      button: 0,
      altKey: true,
      ...clientForImage(100, 80),
    });
    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, ...clientForImage(150, 120) });
    fireEvent.pointerMove(canvas, { pointerId: 4, ...clientForImage(165, 135) });
    const healCrosshair = document.querySelector('[data-source-crosshair="true"]')!;
    expect(healCrosshair).toHaveAttribute('data-source-x', '115');
    expect(healCrosshair).toHaveAttribute('data-source-y', '95');
    fireEvent.pointerUp(canvas, { pointerId: 4, ...clientForImage(165, 135) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    const healStep = vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<
      EditStepDto,
      { type: 'paint' }
    >;
    expect(healStep.target).toEqual({ type: 'layer', node: 20 });
    expect((healStep.actions[0] as RetouchActionJson).kind).toEqual({
      tool: 'heal',
      mode: { mode: 'source', delta: { x: -50 * 256, y: -40 * 256 } },
    });

    // 3) 背景選択中に全レイヤーが削除されて平坦文書（layers: []）へ戻った場合、backgroundSelected が解除され描画先は backboneTail へ復帰する
    act(() => {
      selectLayer(null);
    });
    expect(useImageStore.getState().backgroundSelected).toBe(true);
    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValueOnce(
        makeStepResult({
          layers: makeTree([]),
          doc: { order: [], nodes: {}, outputs: [] },
          status: { rev: 6, head: 6, provisional: false },
        }),
      )
      .mockResolvedValue(
        makeStepResult({
          layers: makeTree([]),
          doc: { order: [], nodes: {}, outputs: [] },
          status: { rev: 7, head: 7, provisional: false },
        }),
      );
    // removeLayer 相当の応答（空のレイヤーツリー）を受け取る
    selectTool('smudge');
    fireEvent.pointerDown(canvas, { pointerId: 5, button: 0, ...clientForImage(60, 60) });
    fireEvent.pointerUp(canvas, { pointerId: 5, ...clientForImage(60, 60) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    // 空レイヤー木適用後は backgroundSelected が false に戻る
    expect(useImageStore.getState().backgroundSelected).toBe(false);
    expect(useImageStore.getState().selectedLayerId).toBeNull();

    // 平坦文書復帰後の次ストロークは target: { type: 'backboneTail' } で送信される
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(canvas, { pointerId: 6, button: 0, ...clientForImage(80, 80) });
    fireEvent.pointerUp(canvas, { pointerId: 6, ...clientForImage(80, 80) });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    const flatStep = vi.mocked(stepEdit).mock.calls[0]![1][0] as Extract<
      EditStepDto,
      { type: 'paintStream' }
    >;
    expect(flatStep.target).toEqual({ type: 'backboneTail' });
  });
});
