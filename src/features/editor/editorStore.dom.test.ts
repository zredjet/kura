import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  closeEdit,
  compareViewEdit,
  type EditStatusDto,
  type EditStepResultDto,
  type EditImageView,
  type EditSelectionDto,
  type EditSelectionResultDto,
  histogramEdit,
  maskViewEdit,
  openEdit,
  sampleEdit,
  selectionOpEdit,
  stepEdit,
  viewEdit,
} from '../../ipc/edit';
import type { ItemSummaryDto } from '../../ipc/items';
import { editor } from '../../i18n/ja/editor';
import { IpcError } from '../../ipc/result';
import { unpackPoints } from '../../lib/paint';
import { useNoticeStore } from '../../stores/noticeStore';
import { openEditor } from './editorKinds';
import {
  addOp,
  applyDocDelta,
  applyPreset,
  autoAdjustNode,
  canSaveEditor,
  closeEditor,
  editorRedo,
  editorUndo,
  hasUnsavedChanges,
  isDocStep,
  moveNodeTo,
  moveSelected,
  refreshEditorView,
  removeNode,
  selectAdjacent,
  selectNode,
  sendParam,
  toggleEditorInfo,
  useEditorStore,
} from './editorStore';
import {
  applySelectionAdjust,
  applySelectionErase,
  applySelectionFill,
  cancelCrop,
  cancelSelectionRefine,
  commitNodeMaskBrush,
  commitSelectionPolygon,
  commitSelectionRect,
  confirmCrop,
  editorController,
  fillAt,
  focusNode,
  HISTOGRAM_OPEN_KEY,
  loadSelectionFromNode,
  nudgeCropRect,
  pickWhiteBalanceAt,
  previewSelectionRefine,
  removeNodeMask,
  requestHistogram,
  requestNodeHistogram,
  sampleAt,
  selectTool,
  setCropRect,
  setEditorFrame,
  setHistogramOpen,
  setSelectionDraft,
  startCompare,
  startCrop,
  startMaskPaintMode,
  stopCompare,
  strokeEnd,
  strokeStart,
  toggleNodeMaskOverlay,
  toggleWhiteBalancePick,
  useImageStore,
} from './image/imageStore';
import { DEFAULT_TOOLS, useToolStore } from './image/toolStore';

vi.mock('../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  sampleEdit: vi.fn(),
  selectionOpEdit: vi.fn(),
  maskViewEdit: vi.fn(async () => ({
    type: 'shown',
    view: {
      key: 'cafebabe01234567',
      rev: 1,
      node: 4,
      level: 0,
      fullWidth: 64,
      fullHeight: 32,
      width: 64,
      height: 32,
      tile: 256,
      tiles: [],
      empty: true,
      ms: 0.3,
    },
  })),
  histogramEdit: vi.fn(async () => null),
  compareViewEdit: vi.fn(async () => ({
    type: 'shown',
    view: {
      key: '0123456789abcdef',
      level: 0,
      fullWidth: 64,
      fullHeight: 32,
      width: 64,
      height: 32,
      frames: [{ index: 0, x: 0, y: 0, w: 64, h: 32, durationMs: null }],
      format: 'rgba8',
      colorSpace: 'srgb',
      tile: 256,
      mapping: null,
      ms: 1,
    },
  })),
  closeEdit: vi.fn(async () => null),
  discardEditDraft: vi.fn(async () => true),
}));

function item(over: Partial<ItemSummaryDto> = {}): ItemSummaryDto {
  return {
    id: 7,
    hash: 'ab'.repeat(32),
    ext: 'png',
    kind: 'image',
    width: 64,
    height: 32,
    durationMs: null,
    sizeBytes: 100,
    title: 'hero.png',
    rating: 0,
    sourceSite: null,
    importedAt: 0,
    capturedAt: null,
    thumbState: 'ready',
    proxyState: 'none',
    lastPlayedAt: null,
    thumbRev: 0,
    analysisState: 'done',
    alpha: 'binary',
    pixelArt: true,
    pixelArtSetting: null,
    animated: false,
    frameCount: null,
    hasLoop: false,
    ...over,
  } as ItemSummaryDto;
}

function status(over: Partial<EditStatusDto> = {}): EditStatusDto {
  return {
    rev: 1,
    head: 1,
    provisional: false,
    canUndo: false,
    canRedo: false,
    dirty: false,
    saving: null,
    needsReopen: false,
    ...over,
  };
}

function viewDto(over: Partial<EditImageView> = {}): EditImageView {
  return {
    type: 'image',
    rev: 1,
    level: 0,
    fallback: null,
    fullWidth: 64,
    fullHeight: 32,
    width: 64,
    height: 32,
    frames: [{ index: 0, x: 0, y: 0, w: 64, h: 32, durationMs: null }],
    format: 'rgba8',
    colorSpace: 'srgb',
    unmanagedColorProfile: null,
    spaceReset: false,
    tile: 256,
    changed: { type: 'all' },
    metaChanged: true,
    warnings: [],
    nodes: [],
    drawnNodes: 0,
    ms: 1,
    ...over,
  };
}

function result(over: Partial<EditStepResultDto> = {}): EditStepResultDto {
  return {
    status: status(),
    created: [],
    rejected: null,
    doc: { base: null, order: [], nodes: [], outputs: null },
    view: { type: 'shown', view: viewDto() },
    selection: null,
    notices: [],
    ...over,
  };
}

function opened(session = 'aa01', over: Partial<EditStepResultDto> = {}) {
  return {
    session,
    itemId: 7,
    baseVersion: 0,
    source: { kind: 'image', width: 64, height: 32, frames: null, format: 'png', audio: null },
    originalFormat: 'png',
    pixelArt: true,
    draft: { exists: false, fresh: true, updatedAt: null, opened: false },
    result: result(over),
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

beforeEach(() => {
  vi.mocked(openEdit).mockReset();
  vi.mocked(stepEdit).mockReset();
  vi.mocked(viewEdit).mockReset();
  vi.mocked(sampleEdit).mockReset();
  vi.mocked(histogramEdit).mockReset();
  vi.mocked(histogramEdit).mockResolvedValue(null);
  vi.mocked(closeEdit).mockClear();
  // 表示だけの要求は、今の状態のまま変わったタイルなし
  vi.mocked(viewEdit).mockImplementation(async () =>
    result({
      status: useEditorStore.getState().status ?? status(),
      doc: { base: 1, order: useEditorStore.getState().doc.order, nodes: [], outputs: null },
      view: { type: 'shown', view: viewDto({ changed: { type: 'tiles', frames: [] } }) },
    }),
  );
  vi.mocked(stepEdit).mockImplementation(async () =>
    result({
      view: { type: 'shown', view: viewDto({ rev: 2, changed: { type: 'tiles', frames: [] } }) },
    }),
  );
  useToolStore.setState({ ...DEFAULT_TOOLS });
  useNoticeStore.setState({ message: null });
});

afterEach(() => {
  closeEditor();
});

describe('開く・閉じる', () => {
  it('画像を開くと、窓から見積もった表示の要求で edit_open を呼び、状態・文書・表示を持つ', async () => {
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', {
        status: status({ rev: 3, canUndo: true }),
        doc: {
          base: null,
          order: [2],
          nodes: [
            {
              id: 2,
              op: 'paint.actions',
              v: 1,
              enabled: true,
              inputs: [],
              params: { actions: [] },
              log: { field: 'actions', count: 4 },
            },
          ],
          outputs: null,
        },
      }),
    );
    const pending = openEditor(item());
    expect(useEditorStore.getState()).toMatchObject({ phase: 'opening', item: { id: 7 } });
    await pending;
    expect(openEdit).toHaveBeenCalledWith(
      7,
      expect.objectContaining({ frame: 0, rect: null }),
      null,
    );
    const s = useEditorStore.getState();
    expect(s).toMatchObject({ phase: 'open', session: 'aa01' });
    expect(useImageStore.getState()).toMatchObject({ pixelArt: true });
    expect(s.status?.canUndo).toBe(true);
    expect(s.doc.order).toEqual([2]);
    expect(useImageStore.getState().view).toMatchObject({
      level: 0,
      fullWidth: 64,
      format: 'rgba8',
    });
    expect(editorController()?.focus).toBe(2);
  });

  it('エディタで開けない種類（動画）は開かない', async () => {
    await openEditor(item({ kind: 'video' }));
    expect(openEdit).not.toHaveBeenCalled();
    expect(useEditorStore.getState().phase).toBe('closed');
  });

  it('開けなければ理由を出す（code つき）', async () => {
    vi.mocked(openEdit).mockRejectedValue(
      new IpcError({ code: 'TooLarge', message: '大きすぎます' }),
    );
    await openEditor(item());
    expect(useEditorStore.getState()).toMatchObject({
      phase: 'error',
      failure: { kind: 'open', code: 'TooLarge', message: '大きすぎます' },
    });
  });

  it('閉じると edit_close を呼び、状態を空にする', async () => {
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    await openEditor(item());
    closeEditor();
    expect(closeEdit).toHaveBeenCalledWith('aa01');
    expect(useEditorStore.getState()).toMatchObject({ phase: 'closed', session: null, item: null });
    expect(editorController()).toBeNull();
  });

  it('別の画像を開くと前のセッションを閉じる。開いている途中に替えたら、遅れて届いたセッションも閉じる', async () => {
    vi.mocked(openEdit).mockResolvedValueOnce(opened('aa01'));
    await openEditor(item());
    let resolveSlow: (v: ReturnType<typeof opened>) => void = () => undefined;
    vi.mocked(openEdit).mockReturnValueOnce(new Promise((r) => (resolveSlow = r)));
    const slow = openEditor(item({ id: 8 }));
    expect(closeEdit).toHaveBeenCalledWith('aa01');
    vi.mocked(openEdit).mockResolvedValueOnce(opened('cc03'));
    await openEditor(item({ id: 9 }));
    resolveSlow(opened('bb02'));
    await slow;
    expect(closeEdit).toHaveBeenCalledWith('bb02');
    expect(useEditorStore.getState().session).toBe('cc03');
  });
});

describe('編集操作', () => {
  beforeEach(async () => {
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    await openEditor(item());
    // 開いたあとの再要求を流してから
    await flush();
    vi.mocked(viewEdit).mockClear();
  });

  it('⌘Z・⇧⌘Z は画像エディタでは unifiedUndo・unifiedRedo の編集操作を送る（出している要求があれば、まとめて次に送る）', async () => {
    editorUndo();
    editorRedo();
    editorUndo();
    await flush();
    const steps = vi.mocked(stepEdit).mock.calls.map((c) => c[1]);
    expect(steps).toEqual([
      [{ type: 'unifiedUndo' }],
      [{ type: 'unifiedRedo' }, { type: 'unifiedUndo' }],
    ]);
    expect(stepEdit).toHaveBeenCalledWith(
      'aa01',
      expect.anything(),
      expect.objectContaining({ frame: 0 }),
    );
  });

  it('ブラシは離したら paint の 1 操作で送り、色を最近の色に入れる', async () => {
    expect(strokeStart([1, 1], false)).toBe(true);
    expect(useImageStore.getState().drawing).toBe(true);
    editorController()?.extendStroke([[4, 1]]);
    strokeEnd();
    expect(useImageStore.getState().drawing).toBe(false);
    const [, steps] = vi.mocked(stepEdit).mock.calls[0] ?? [];
    const step = steps?.[0];
    expect(step?.type).toBe('paint');
    const action = (step as unknown as { actions: { points: string; tool: string }[] }).actions[0];
    expect(action?.tool).toBe('pen');
    expect(unpackPoints(action?.points ?? '')).toEqual([
      [1, 1],
      [4, 1],
    ]);
    expect(useToolStore.getState().recent).toEqual([DEFAULT_TOOLS.color]);
    await flush();
    expect(useImageStore.getState().view?.rev).toBe(2);
  });

  it('透明を持てない形式では消しゴムを使わない', async () => {
    useImageStore.setState({ view: { ...useImageStore.getState().view!, format: 'rgb8' } });
    useToolStore.setState({ tool: 'eraser' });
    expect(strokeStart([1, 1], false)).toBe(false);
    expect(useNoticeStore.getState().message).toBeTruthy();
    expect(stepEdit).not.toHaveBeenCalled();
  });

  it('塗りつぶしは仮描きせずに送る。画像の外は何もしない', () => {
    fillAt([100, 100]);
    expect(stepEdit).not.toHaveBeenCalled();
    fillAt([2, 3]);
    const [, steps] = vi.mocked(stepEdit).mock.calls[0] ?? [];
    expect(steps?.[0]).toMatchObject({
      type: 'paint',
      actions: [{ type: 'fill', at: { x: 2, y: 3 } }],
    });
  });

  it('スポイトはクリックのときだけ edit_sample を呼び、色にする（パレットの番号も）', async () => {
    vi.mocked(sampleEdit).mockResolvedValue({ rgba: [1, 2, 3, 4], index: 9 });
    await sampleAt([5, 6]);
    expect(sampleEdit).toHaveBeenCalledWith('aa01', 0, 5, 6);
    expect(useToolStore.getState().color).toEqual({ rgba: [1, 2, 3, 4], index: 9 });
    await sampleAt([500, 6]);
    expect(sampleEdit).toHaveBeenCalledOnce();
  });

  it('拒否された編集操作は通知、描けなかった表示は失敗として出す（編集操作は適用されている）', async () => {
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({
        status: status({ rev: 2, canUndo: true }),
        rejected: {
          index: 0,
          problem: { code: 'Invalid', message: 'この色は使えません', issues: [] },
        },
        view: {
          type: 'failed',
          problem: { code: 'TooLarge', message: 'メモリが足りません', issues: [] },
        },
      }),
    );
    editorUndo();
    await flush();
    expect(useNoticeStore.getState().message).toBe('この色は使えません');
    expect(useEditorStore.getState().failure).toEqual({
      kind: 'view',
      code: 'TooLarge',
      message: 'メモリが足りません',
    });
    expect(useEditorStore.getState().status?.canUndo).toBe(true);
  });

  it('要求そのものが通らなければ失敗として出す', async () => {
    vi.mocked(stepEdit).mockRejectedValueOnce(
      new IpcError({ code: 'NotFound', message: 'エディタがありません' }),
    );
    editorUndo();
    await flush();
    expect(useEditorStore.getState().failure).toMatchObject({ kind: 'request', code: 'NotFound' });
  });
});

describe('右パネル', () => {
  const crop = (id: number, rect = { x: 0, y: 0, w: 64, h: 32 }, enabled = true) => ({
    id,
    op: 'image.crop',
    v: 1,
    enabled,
    inputs: [],
    params: { rect },
    log: null,
  });
  const flip = (id: number) => ({
    id,
    op: 'image.flip',
    v: 1,
    enabled: true,
    inputs: [],
    params: { axis: 'horizontal' },
    log: null,
  });

  async function openWith(nodes: ReturnType<typeof crop | typeof flip>[]) {
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', {
        doc: { base: null, order: nodes.map((n) => n.id), nodes, outputs: null },
      }),
    );
    await openEditor(item());
    await flush();
    vi.mocked(viewEdit).mockClear();
    vi.mocked(stepEdit).mockClear();
  }

  const sent = () => vi.mocked(stepEdit).mock.calls.map((c) => c[1]);

  it('↑↓ で選び、消すと次の操作を選び、⌥⌘↑↓ で並べ替える', async () => {
    await openWith([crop(1), flip(2), flip(3)]);
    selectAdjacent(1);
    expect(useEditorStore.getState().selected).toBe(1);
    selectAdjacent(1);
    selectAdjacent(1);
    selectAdjacent(1);
    expect(useEditorStore.getState().selected).toBe(3);
    selectAdjacent(-1);
    expect(useEditorStore.getState().selected).toBe(2);
    moveSelected(-1);
    removeNode(2);
    expect(useEditorStore.getState().selected).toBe(3);
    await flush();
    expect(sent()).toEqual([
      [{ type: 'commit', edit: { type: 'moveNode', node: 2, to: 0 }, mode: 'step' }],
      [{ type: 'commit', edit: { type: 'removeNode', node: 2 }, mode: 'step' }],
    ]);
  });

  it('操作を足すと選んだ操作のあとに足し、足したノードを選ぶ', async () => {
    await openWith([flip(2)]);
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({
        created: [5],
        doc: { base: 1, order: [2, 5], nodes: [crop(5)], outputs: null },
        view: { type: 'shown', view: viewDto({ rev: 2, changed: { type: 'tiles', frames: [] } }) },
      }),
    );
    addOp('image.crop');
    await flush();
    expect(sent()[0]).toEqual([
      {
        type: 'commit',
        edit: {
          type: 'addNode',
          at: 1,
          op: 'image.crop',
          v: 1,
          params: { rect: { x: 0, y: 0, w: 64, h: 32 } },
        },
        mode: 'step',
      },
    ]);
    expect(useEditorStore.getState().selected).toBe(5);
  });

  it('拒否された編集操作の指摘を持ち、次に編集操作を送るまで残す', async () => {
    await openWith([crop(1)]);
    const issue = {
      node: 1,
      param: 'rect',
      code: 'outOfRange' as const,
      severity: 'error' as const,
      message: '入力の外です',
    };
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({
        rejected: {
          index: 0,
          problem: { code: 'Invalid', message: '入力の外です', issues: [issue] },
        },
        view: { type: 'shown', view: viewDto({ changed: { type: 'tiles', frames: [] } }) },
      }),
    );
    sendParam(1, 'rect', { kind: 'nudge', value: { x: 0, y: 0, w: 99, h: 32 } });
    await flush();
    expect(useEditorStore.getState().issues).toEqual([issue]);
    sendParam(1, 'rect', { kind: 'seal' });
    await flush();
    expect(useEditorStore.getState().issues).toEqual([]);
  });

  it('保存していない変更：保存のジョブが今のヘッドを保存している途中なら含めない', () => {
    const st = status({ dirty: true, head: 4 });
    const save = {
      job: 9,
      mode: 'overwrite' as const,
      rev: 4,
      state: 'running' as const,
      progress: null,
      slow: false,
      title: null,
      before: null,
      after: null,
    };
    expect(hasUnsavedChanges({ status: st, save: null })).toBe(true);
    expect(hasUnsavedChanges({ status: st, save })).toBe(false);
    expect(hasUnsavedChanges({ status: { ...st, head: 5 }, save })).toBe(true);
    expect(hasUnsavedChanges({ status: st, save: { ...save, state: 'failed' } })).toBe(true);
    expect(hasUnsavedChanges({ status: status({ dirty: false }), save: null })).toBe(false);
    // 応答の来ていない文書の編集操作（送った・ためた編集操作）も未保存に数える
    expect(
      hasUnsavedChanges({ status: status({ dirty: false }), save: null, pendingSteps: true }),
    ).toBe(true);
    expect(hasUnsavedChanges({ status: st, save, pendingSteps: true })).toBe(true);
  });

  it('開き終える前（originalFormat がない）は、元のファイルの形式をアイテムの拡張子から推す（source.format は画素の形式。PNG を開いただけでは保存できない）', () => {
    const open = {
      phase: 'open' as const,
      save: null,
      status: status({ dirty: false }),
      pendingSteps: false,
      doc: { order: [], nodes: {}, outputs: [] },
    };
    expect(canSaveEditor({ ...open, item: item({ ext: 'png' }) })).toBe(false);
    // 元の形式に書けない（PSD）なら、変更がなくても書ける形式で保存できる
    expect(canSaveEditor({ ...open, item: item({ ext: 'psd' }) })).toBe(true);
  });

  it('開いたあとは、元のファイルの形式を Rust の originalFormat で決める（元と違う形式で保存したアイテム）', () => {
    const open = {
      phase: 'open' as const,
      save: null,
      status: status({ dirty: false }),
      pendingSteps: false,
      doc: { order: [], nodes: {}, outputs: [] },
    };
    // HEIC の元を PNG で保存したあと：元の形式に書けないので、変更がなくても書ける形式で保存できる
    expect(canSaveEditor({ ...open, item: item({ ext: 'png' }), originalFormat: 'heic' })).toBe(
      true,
    );
    expect(canSaveEditor({ ...open, item: item({ ext: 'psd' }), originalFormat: 'png' })).toBe(
      false,
    );
  });
});

describe('切り抜き', () => {
  const cropNode = {
    id: 4,
    op: 'image.crop',
    v: 1,
    enabled: true,
    inputs: [],
    params: { rect: { x: 8, y: 4, w: 16, h: 8 } },
    log: null,
  };

  it('切り抜きがなければ今の出力の全体の枠。↵ で末尾に切り抜きを足し、ツールを戻す', async () => {
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    await openEditor(item());
    await flush();
    vi.mocked(stepEdit).mockClear();
    useToolStore.setState({ tool: 'fill' });
    selectTool('crop');
    expect(useToolStore.getState().tool).toBe('crop');
    expect(useImageStore.getState().crop).toMatchObject({
      node: null,
      rect: { x: 0, y: 0, w: 64, h: 32 },
      bounds: { w: 64, h: 32 },
      previewed: false,
    });
    // 全体のままなら何も足さない
    setCropRect({ x: 0, y: 0, w: 64, h: 32 });
    nudgeCropRect('ArrowRight', false);
    setCropRect({ x: 2, y: 2, w: 30, h: 20 });
    expect(nudgeCropRect('ArrowRight', true)).toBe(true);
    expect(useImageStore.getState().crop?.rect).toEqual({ x: 12, y: 2, w: 30, h: 20 });
    confirmCrop();
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      {
        type: 'commit',
        edit: {
          type: 'addNode',
          at: 0,
          op: 'image.crop',
          v: 1,
          params: { rect: { x: 12, y: 2, w: 30, h: 20 } },
        },
        mode: 'step',
      },
    ]);
    expect(useImageStore.getState().crop).toBeNull();
    expect(useToolStore.getState().tool).toBe('fill');
  });

  it('切り抜きがあれば、その操作を仮に無効にして入力を表示し、↵ で引数を替える', async () => {
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', {
        doc: { base: null, order: [4], nodes: [cropNode], outputs: null },
        view: { type: 'shown', view: viewDto({ fullWidth: 16, fullHeight: 8 }) },
      }),
    );
    await openEditor(item());
    await flush();
    vi.mocked(stepEdit).mockClear();
    // 仮に無効にした結果（入力の大きさ 64 × 32）
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({
        status: status({ rev: 5, provisional: true }),
        view: { type: 'shown', view: viewDto({ rev: 5, changed: { type: 'all' } }) },
      }),
    );
    selectTool('crop');
    expect(useImageStore.getState().crop).toMatchObject({
      node: 4,
      bounds: null,
      previewed: true,
    });
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      { type: 'preview', edit: { type: 'setEnabled', node: 4, enabled: false } },
    ]);
    expect(useImageStore.getState().crop).toMatchObject({
      bounds: { w: 64, h: 32 },
      rect: { x: 8, y: 4, w: 16, h: 8 },
    });
    setCropRect({ x: 0, y: 0, w: 20, h: 10 });
    confirmCrop();
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[1]?.[1]).toEqual([
      { type: 'cancelPreview' },
      {
        type: 'commit',
        edit: { type: 'setParam', node: 4, key: 'rect', value: { x: 0, y: 0, w: 20, h: 10 } },
        mode: 'step',
      },
    ]);
  });

  it('esc・ほかのツール・ほかの編集操作で切り抜きをやめる（仮の値を捨てる）', async () => {
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', { doc: { base: null, order: [4], nodes: [cropNode], outputs: null } }),
    );
    await openEditor(item());
    await flush();
    vi.mocked(stepEdit).mockClear();
    // 編集操作の結果は文書を変えない（差分なし）
    vi.mocked(stepEdit).mockImplementation(async () =>
      result({
        doc: { base: 1, order: [4], nodes: [], outputs: null },
        view: { type: 'shown', view: viewDto({ changed: { type: 'tiles', frames: [] } }) },
      }),
    );
    selectTool('crop');
    await flush();
    cancelCrop();
    await flush();
    expect(vi.mocked(stepEdit).mock.calls.map((c) => c[1])).toEqual([
      [{ type: 'preview', edit: { type: 'setEnabled', node: 4, enabled: false } }],
      [{ type: 'cancelPreview' }],
    ]);
    expect(useToolStore.getState().tool).toBe('pen');
    // ⌘Z は切り抜きをやめてから
    selectTool('crop');
    await flush();
    vi.mocked(stepEdit).mockClear();
    editorUndo();
    await flush();
    await flush();
    expect(vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1])).toEqual([
      { type: 'cancelPreview' },
      { type: 'unifiedUndo' },
    ]);
    expect(useImageStore.getState().crop).toBeNull();
  });
});

describe('文書の差分', () => {
  const node = (id: number, op = 'image.flip', count?: number) => ({
    id,
    op,
    v: 1,
    enabled: true,
    inputs: [],
    params: {},
    log: count === undefined ? null : { field: 'actions', count },
  });

  it('全体なら置き換え、差分なら変わったノードだけ足し、並びにないノードは消す', () => {
    const a = applyDocDelta(
      { order: [], nodes: {}, outputs: [] },
      { base: null, order: [1, 2], nodes: [node(1), node(2, 'paint.actions', 1)], outputs: null },
    );
    expect(a.order).toEqual([1, 2]);
    const b = applyDocDelta(a, {
      base: 3,
      order: [2],
      nodes: [node(2, 'paint.actions', 5)],
      outputs: null,
    });
    expect(b.order).toEqual([2]);
    expect(b.nodes[1]).toBeUndefined();
    expect(b.nodes[2]?.log?.count).toBe(5);
    // 何も変わらなければ同じもの
    expect(applyDocDelta(b, { base: 4, order: [2], nodes: [], outputs: null })).toBe(b);
  });

  it('編集中のノードは、末尾が有効な描画のときだけ', () => {
    expect(
      focusNode({
        order: [1, 2],
        nodes: { 1: node(1), 2: node(2, 'paint.actions', 1) },
        outputs: [],
      }),
    ).toBe(2);
    expect(
      focusNode({
        order: [2, 1],
        nodes: { 1: node(1), 2: node(2, 'paint.actions', 1) },
        outputs: [],
      }),
    ).toBeNull();
    expect(focusNode({ order: [], nodes: {}, outputs: [] })).toBeNull();
  });
});

describe('応答の来ていない編集操作と、結果が確定した編集操作の番号', () => {
  beforeEach(async () => {
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    await openEditor(item());
    await flush();
    vi.mocked(stepEdit).mockClear();
  });

  it('送った・ためた文書の編集操作があれば pendingSteps（未保存に数える）、結果が届けば外す', async () => {
    let answer: ((r: EditStepResultDto) => void) | null = null;
    vi.mocked(stepEdit).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    expect(useEditorStore.getState().pendingSteps).toBe(false);
    expect(sendParam(1, 'rect', { kind: 'nudge', value: { x: 0, y: 0, w: 9, h: 9 } })).toBe(1);
    expect(useEditorStore.getState().pendingSteps).toBe(true);
    // まとめを閉じる編集操作は文書を変えないが、前の編集操作の応答がまだ
    expect(sendParam(1, 'rect', { kind: 'seal' })).toBe(2);
    expect(hasUnsavedChanges(useEditorStore.getState())).toBe(true);
    answer!(result({ status: status({ rev: 2, dirty: true }) }));
    await flush();
    await flush();
    expect(useEditorStore.getState().pendingSteps).toBe(false);
    expect(useEditorStore.getState().acked).toBe(2);
  });

  it('拒否された・仮でない結果で acked を進め、仮の結果（preview）では進めない', async () => {
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({ status: status({ rev: 2, provisional: true }) }),
    );
    const drag = sendParam(1, 'rect', { kind: 'drag', value: { x: 0, y: 0, w: 9, h: 9 } });
    await flush();
    expect(useEditorStore.getState().acked).toBeLessThan(drag ?? 0);
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({
        status: status({ rev: 2, provisional: true }),
        rejected: { index: 0, problem: { code: 'Invalid', message: '大きすぎます', issues: [] } },
      }),
    );
    const rejected = sendParam(1, 'rect', { kind: 'drag', value: { x: 0, y: 0, w: 999, h: 9 } });
    await flush();
    expect(useEditorStore.getState().acked).toBe(rejected);
    // 要求そのものが通らなくても確定（欄は文書の値に戻す）
    vi.mocked(stepEdit).mockRejectedValueOnce(new IpcError({ code: 'Internal', message: 'x' }));
    const failed = sendParam(1, 'rect', { kind: 'release' });
    await flush();
    expect(useEditorStore.getState().acked).toBe(failed);
  });
});

describe('パレットの番号・スポイトの順番', () => {
  it('パレットの番号は開くたびに捨て、パレットの画像はこの画像で番号を取得するまで描かない', async () => {
    useToolStore.setState({ color: { rgba: [255, 0, 0, 255], index: 200 } });
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    await openEditor(item());
    await flush();
    useImageStore.setState({ view: { ...useImageStore.getState().view!, format: 'indexed8' } });
    vi.mocked(stepEdit).mockClear();
    expect(useToolStore.getState().color).toEqual({ rgba: [255, 0, 0, 255], index: null });
    expect(strokeStart([1, 1], false)).toBe(false);
    fillAt([1, 1]);
    expect(stepEdit).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBe(editor.indexedPick);
    // 取得した番号で描く
    vi.mocked(sampleEdit).mockResolvedValue({ rgba: [0, 0, 255, 255], index: 3 });
    await sampleAt([2, 2]);
    fillAt([1, 1]);
    const [, steps] = vi.mocked(stepEdit).mock.calls[0] ?? [];
    expect(steps?.[0]).toMatchObject({ type: 'paint', actions: [{ color: { index: 3 } }] });
  });

  it('スポイトの応答が入れ替わっても、最後にクリックした画素の色にする', async () => {
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    await openEditor(item());
    await flush();
    const answers: ((v: { rgba: [number, number, number, number]; index: null }) => void)[] = [];
    vi.mocked(sampleEdit).mockImplementation(
      () =>
        new Promise((resolve) => {
          answers.push(resolve);
        }),
    );
    const first = sampleAt([1, 1]);
    const second = sampleAt([2, 2]);
    answers[1]?.({ rgba: [2, 2, 2, 255], index: null });
    await second;
    answers[0]?.({ rgba: [1, 1, 1, 255], index: null });
    await first;
    expect(useToolStore.getState().color.rgba).toEqual([2, 2, 2, 255]);
  });
});

describe('切り抜きの枠の基準', () => {
  const cropNode = {
    id: 4,
    op: 'image.crop',
    v: 1,
    enabled: true,
    inputs: [],
    params: { rect: { x: 8, y: 4, w: 16, h: 8 } },
    log: null,
  };
  const resizeNode = (enabled = true) => ({
    id: 5,
    op: 'image.resize',
    v: 1,
    enabled,
    inputs: [],
    params: { width: { px: 8 }, height: 'auto', filter: 'nearest' },
    log: null,
  });

  it('後ろに有効な幾何の操作がある切り抜きは、枠を出さずに選んで引数パネルで直す（編集操作を送らない）', async () => {
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', {
        doc: { base: null, order: [4, 5], nodes: [cropNode, resizeNode()], outputs: null },
        view: { type: 'shown', view: viewDto({ fullWidth: 8, fullHeight: 4 }) },
      }),
    );
    await openEditor(item());
    await flush();
    vi.mocked(stepEdit).mockClear();
    useToolStore.setState({ tool: 'pen' });
    selectTool('crop');
    await flush();
    expect(useImageStore.getState().crop).toBeNull();
    expect(useEditorStore.getState().selected).toBe(4);
    expect(useToolStore.getState().tool).toBe('pen');
    expect(useNoticeStore.getState().message).toBe(editor.cropUseParams);
    confirmCrop();
    await flush();
    expect(stepEdit).not.toHaveBeenCalled();
  });

  it('後ろの幾何の操作が無効なら、今までどおり枠で直す', async () => {
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', {
        doc: { base: null, order: [4, 5], nodes: [cropNode, resizeNode(false)], outputs: null },
      }),
    );
    await openEditor(item());
    await flush();
    selectTool('crop');
    expect(useImageStore.getState().crop).toMatchObject({ node: 4, previewed: true });
  });

  it('枠を出している間に操作を足すと、切り抜きを始める前の出力の大きさを既定にする', async () => {
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', {
        doc: { base: null, order: [4], nodes: [cropNode], outputs: null },
        view: { type: 'shown', view: viewDto({ fullWidth: 16, fullHeight: 8 }) },
      }),
    );
    await openEditor(item());
    await flush();
    // 今の出力（切り抜いたあと）は 16 × 8
    useImageStore.setState({
      view: { ...useImageStore.getState().view!, fullWidth: 16, fullHeight: 8 },
    });
    vi.mocked(stepEdit).mockClear();
    // 仮に無効にした結果（入力の大きさ 64 × 32。文書は変わらない）
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({
        status: status({ rev: 5, provisional: true }),
        doc: { base: 1, order: [4], nodes: [], outputs: null },
        view: { type: 'shown', view: viewDto({ rev: 5, changed: { type: 'all' } }) },
      }),
    );
    selectTool('crop');
    await flush();
    expect(useImageStore.getState().view?.fullWidth).toBe(64);
    addOp('image.resize');
    await flush();
    expect(
      vi
        .mocked(stepEdit)
        .mock.calls.flatMap((c) => c[1])
        .slice(1),
    ).toEqual([
      { type: 'cancelPreview' },
      {
        type: 'commit',
        edit: {
          type: 'addNode',
          at: 1,
          op: 'image.resize',
          v: 1,
          params: { width: { px: 16 }, height: 'auto', filter: 'nearest' },
        },
        mode: 'step',
      },
    ]);
  });
});

describe('自動補正と表示用ヒストグラム（M19 段 5）', () => {
  it('autoAdjustNode は RequestQueue（edit_step）を通る文書の編集操作として送られる', async () => {
    expect(isDocStep({ type: 'autoAdjust', node: 5 })).toBe(true);
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    vi.mocked(stepEdit).mockResolvedValue(
      result({
        status: status({ rev: 2, head: 2, dirty: true, canUndo: true }),
      }),
    );
    await openEditor(item());
    await flush();
    vi.mocked(stepEdit).mockClear();
    expect(autoAdjustNode(5)).toBe(true);
    await flush();
    expect(stepEdit).toHaveBeenCalledOnce();
    const [session, steps] = vi.mocked(stepEdit).mock.calls[0] ?? [];
    expect(session).toBe('aa01');
    expect(steps).toEqual([{ type: 'autoAdjust', node: 5 }]);
  });

  it('表示用ヒストグラムは現在の rev と一致する応答だけを保存し、古い rev や null は捨てる', async () => {
    const bins = Array.from({ length: 256 }, () => 0);
    bins[128] = 100;
    const histRev1 = {
      rev: 1,
      frame: 0,
      node: null,
      r: bins,
      g: bins,
      b: bins,
      y: bins,
      count: 100,
    };
    const histStale = {
      rev: 0,
      frame: 0,
      node: null,
      r: bins,
      g: bins,
      b: bins,
      y: bins,
      count: 1,
    };
    vi.mocked(histogramEdit).mockResolvedValueOnce(histRev1);
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    await openEditor(item());
    await flush();
    expect(histogramEdit).toHaveBeenCalledWith('aa01', 0);
    expect(useImageStore.getState().histogram).toEqual(histRev1);

    // 古い rev の応答は上書きしない
    vi.mocked(histogramEdit).mockResolvedValueOnce(histStale);
    await requestHistogram();
    expect(useImageStore.getState().histogram).toEqual(histRev1);

    // 取って代わられた null も今の値を壊さない
    vi.mocked(histogramEdit).mockResolvedValueOnce(null);
    await requestHistogram();
    expect(useImageStore.getState().histogram).toEqual(histRev1);
  });

  it('初回 histogramEdit が null で中断されても、続く同一 rev の edit_view 完了で再取得され、取得済みは重複しない', async () => {
    const bins = Array.from({ length: 256 }, () => 0);
    bins[64] = 50;
    const histRev1 = {
      rev: 1,
      frame: 0,
      node: null,
      r: bins,
      g: bins,
      b: bins,
      y: bins,
      count: 50,
    };
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    // 初回（openEditor 直後の settle）は直後に走る edit_view に supersede されて null で返り、
    // edit_view 完了後の settle で自動再取得されて histRev1 が入る
    vi.mocked(histogramEdit).mockResolvedValueOnce(null).mockResolvedValueOnce(histRev1);
    await openEditor(item());
    await flush();
    expect(histogramEdit).toHaveBeenCalledTimes(2);
    expect(useImageStore.getState().histogram).toEqual(histRev1);

    // すでに (rev=1, frame=0) を取得済みなら、再度の edit_view では重複送信しない
    refreshEditorView();
    await flush();
    expect(histogramEdit).toHaveBeenCalledTimes(2);
  });

  it('histogramEdit が一時エラー（Busy 等）で失敗しても、次の確定 edit_view で再取得される', async () => {
    const bins = Array.from({ length: 256 }, () => 0);
    bins[32] = 75;
    const histRev1 = {
      rev: 1,
      frame: 0,
      node: null,
      r: bins,
      g: bins,
      b: bins,
      y: bins,
      count: 75,
    };
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    // openEditor の 2 回とも一時失敗しても、その後の edit_view で再取得して復旧する
    vi.mocked(histogramEdit)
      .mockRejectedValueOnce(new Error('Busy'))
      .mockRejectedValueOnce(new Error('Busy'))
      .mockResolvedValueOnce(histRev1);
    await openEditor(item());
    await flush();
    expect(useImageStore.getState().histogram).toBeNull();
    expect(histogramEdit).toHaveBeenCalledTimes(2);

    refreshEditorView();
    await flush();
    expect(histogramEdit).toHaveBeenCalledTimes(3);
    expect(useImageStore.getState().histogram).toEqual(histRev1);
  });

  it('出力ヒストグラム折りたたみ中は histogramEdit を呼ばず、ノード入力ヒストグラムとは独立管理する（M3）', async () => {
    const bins = Array.from({ length: 256 }, () => 0);
    bins[10] = 40;
    const nodeHist = { rev: 1, frame: 0, node: 5, r: bins, g: bins, b: bins, y: bins, count: 40 };
    localStorage.setItem(HISTOGRAM_OPEN_KEY, 'false');
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    await openEditor(item());
    await flush();
    // 折りたたみ中は出力ヒストグラムを要求しない
    expect(histogramEdit).not.toHaveBeenCalled();

    // ノード入力ヒストグラムは出力とは独立して要求・保持できる
    vi.mocked(histogramEdit).mockResolvedValueOnce(nodeHist);
    await requestNodeHistogram(5);
    expect(histogramEdit).toHaveBeenCalledWith('aa01', 0, { type: 'nodeInput', node: 5 });
    expect(useImageStore.getState().nodeHistogram).toEqual(nodeHist);
    expect(useImageStore.getState().histogram).toBeNull();

    // 展開すると出力ヒストグラムを自動で取り直す
    const outHist = { rev: 1, frame: 0, node: null, r: bins, g: bins, b: bins, y: bins, count: 40 };
    vi.mocked(histogramEdit).mockResolvedValueOnce(outHist);
    setHistogramOpen(true);
    await flush();
    expect(useImageStore.getState().histogram).toEqual(outHist);
    expect(useImageStore.getState().nodeHistogram).toEqual(nodeHist);
    localStorage.removeItem(HISTOGRAM_OPEN_KEY);
  });

  it('WB グレー点スポイト：下流逆写像不能（mappableFromOutput=false）なら自動でノード入力比較を開き inNodeSpace=true で送信する', async () => {
    const wbDoc = {
      base: null,
      order: [5],
      nodes: [
        {
          id: 5,
          op: 'adjust.white_balance',
          v: 1,
          enabled: true,
          inputs: [],
          params: {},
          log: null,
        },
      ],
      outputs: [],
    };
    const unmappableView = viewDto({
      nodes: [{ id: 5, inFormat: 'rgba8', outFormat: 'rgba8', mappableFromOutput: false }],
    });
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', {
        doc: wbDoc,
        view: { type: 'shown', view: unmappableView },
      }),
    );
    vi.mocked(viewEdit).mockResolvedValue(
      result({ doc: wbDoc, view: { type: 'shown', view: unmappableView } }),
    );
    vi.mocked(stepEdit).mockResolvedValue(
      result({ status: status({ rev: 2, head: 2, dirty: true, canUndo: true }) }),
    );
    await openEditor(item());
    await flush();
    vi.mocked(stepEdit).mockClear();

    toggleWhiteBalancePick(5);
    await flush();
    expect(useImageStore.getState().whiteBalancePick).toEqual({ node: 5, inNodeSpace: true });
    expect(useImageStore.getState().compare?.mode).toBe('beforeOp');
    expect(useImageStore.getState().compare?.source).toBe('wbPick');
    expect(compareViewEdit).toHaveBeenCalledWith('aa01', expect.anything(), {
      type: 'nodeInput',
      node: 5,
    });

    pickWhiteBalanceAt([12, 24]);
    await flush();
    expect(useImageStore.getState().whiteBalancePick).toBeNull();
    expect(useImageStore.getState().compare).toBeNull();
    expect(stepEdit).toHaveBeenCalledWith(
      'aa01',
      [{ type: 'whiteBalancePick', node: 5, frame: 0, x: 12, y: 24, inNodeSpace: true }],
      expect.anything(),
    );
  });

  it('比較中のコマ送り後に stopCompare すると通常表示を再取得し、未移動ホールド解除は 0 IPC を維持する（C3）', async () => {
    const animDoc = {
      base: null,
      order: [1],
      nodes: [
        {
          id: 1,
          op: 'adjust.exposure',
          v: 1,
          enabled: true,
          inputs: [],
          params: { ev: 1 },
          log: null,
        },
      ],
      outputs: [],
    };
    const animView = viewDto({
      frames: [
        { index: 0, x: 0, y: 0, w: 64, h: 32, durationMs: 100 },
        { index: 1, x: 0, y: 0, w: 64, h: 32, durationMs: 100 },
      ],
    });
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', { doc: animDoc, view: { type: 'shown', view: animView } }),
    );
    vi.mocked(viewEdit).mockResolvedValue(
      result({ doc: animDoc, view: { type: 'shown', view: animView } }),
    );
    vi.mocked(compareViewEdit).mockResolvedValue({
      type: 'shown',
      view: {
        key: '0123456789abcdef',
        rev: 1,
        level: 0,
        fallback: null,
        fullWidth: 64,
        fullHeight: 32,
        width: 64,
        height: 32,
        frames: animView.frames,
        format: 'rgba8',
        colorSpace: 'srgb',
        tile: 256,
        changed: { type: 'all' },
        mapping: { scaleX: 1, scaleY: 1, offsetX: 0, offsetY: 0 },
        ms: 1,
      },
    });
    await openEditor(item());
    await flush();
    vi.mocked(viewEdit).mockClear();

    // 1. パン・ズーム・コマ送りせずに比較を開いて離す → 通常 viewEdit は一切呼ばれない（0 ms 復元）
    await startCompare('original', 'key');
    stopCompare();
    await flush();
    expect(viewEdit).not.toHaveBeenCalled();

    // 2. 比較中にコマ送りして通常表示が古くなったあとに stopCompare → 通常 viewEdit で再取得する
    await startCompare('original', 'key');
    setEditorFrame(1);
    await flush();
    expect(viewEdit).not.toHaveBeenCalled();
    stopCompare();
    await flush();
    expect(viewEdit).toHaveBeenCalledTimes(1);
  });

  it('WB スポイト（inNodeSpace）の比較取得失敗時は whiteBalancePick も同時に解除し、startCrop は比較を解除する（C4・M4）', async () => {
    const wbDoc = {
      base: null,
      order: [5],
      nodes: [
        {
          id: 5,
          op: 'adjust.white_balance',
          v: 1,
          enabled: true,
          inputs: [],
          params: {},
          log: null,
        },
      ],
      outputs: [],
    };
    const unmappableView = viewDto({
      nodes: [{ id: 5, inFormat: 'rgba8', outFormat: 'rgba8', mappableFromOutput: false }],
    });
    vi.mocked(openEdit).mockResolvedValue(
      opened('aa01', { doc: wbDoc, view: { type: 'shown', view: unmappableView } }),
    );
    vi.mocked(viewEdit).mockResolvedValue(
      result({ doc: wbDoc, view: { type: 'shown', view: unmappableView } }),
    );
    await openEditor(item());
    await flush();

    // C4: compareViewEdit が失敗すると compare とともに whiteBalancePick も解除される
    vi.mocked(compareViewEdit).mockResolvedValueOnce({
      type: 'failed',
      problem: { code: 'Busy', message: '混んでいます', issues: [] },
    });
    toggleWhiteBalancePick(5);
    await flush();
    expect(useImageStore.getState().compare).toBeNull();
    expect(useImageStore.getState().whiteBalancePick).toBeNull();

    // M4: startCrop() の開始時に比較表示を解除する
    vi.mocked(compareViewEdit).mockResolvedValueOnce({
      type: 'shown',
      view: {
        key: '0123456789abcdef',
        rev: 1,
        level: 0,
        fallback: null,
        fullWidth: 64,
        fullHeight: 32,
        width: 64,
        height: 32,
        frames: unmappableView.frames,
        format: 'rgba8',
        colorSpace: 'srgb',
        tile: 256,
        changed: { type: 'all' },
        mapping: { scaleX: 1, scaleY: 1, offsetX: 0, offsetY: 0 },
        ms: 1,
      },
    });
    // Minor 8: startCrop() は比較表示と作成中の selectionDraft を解除する
    setSelectionDraft({
      kind: 'polygon',
      points: [[1, 1]],
      cursor: [5, 5],
      combine: 'replace',
    });
    await startCompare('original', 'key');
    expect(useImageStore.getState().compare).not.toBeNull();
    startCrop();
    expect(useImageStore.getState().compare).toBeNull();
    expect(useImageStore.getState().selectionDraft).toBeNull();
    expect(useImageStore.getState().crop).not.toBeNull();
    cancelCrop();

    // Minor 8: toggleWhiteBalancePick() も作成中の selectionDraft を解除する
    setSelectionDraft({
      kind: 'polygon',
      points: [[2, 2]],
      cursor: [6, 6],
      combine: 'replace',
    });
    vi.mocked(compareViewEdit).mockResolvedValueOnce({
      type: 'shown',
      view: {
        key: '0123456789abcdef',
        rev: 1,
        level: 0,
        fallback: null,
        fullWidth: 64,
        fullHeight: 32,
        width: 64,
        height: 32,
        frames: unmappableView.frames,
        format: 'rgba8',
        colorSpace: 'srgb',
        tile: 256,
        changed: { type: 'all' },
        mapping: { scaleX: 1, scaleY: 1, offsetX: 0, offsetY: 0 },
        ms: 1,
      },
    });
    toggleWhiteBalancePick(5);
    expect(useImageStore.getState().selectionDraft).toBeNull();
    await flush();
    toggleWhiteBalancePick(5);
  });
});

describe('選択範囲の直列化・適用の編集操作・統合履歴同期（M21 段 5）', () => {
  const activeSel = (over: Partial<EditSelectionDto> = {}): EditSelectionDto => ({
    active: true,
    provisional: false,
    gen: 1,
    level: 0,
    fullWidth: 64,
    fullHeight: 32,
    width: 64,
    height: 32,
    tile: 256,
    bounds: { x: 4, y: 4, w: 20, h: 16 },
    tiles: [[0, 0]],
    empty: false,
    refine: { morph: 0, feather: null, invert: false },
    canUndo: true,
    canRedo: false,
    unifiedCanUndo: true,
    unifiedCanRedo: false,
    ...over,
  });

  beforeEach(async () => {
    vi.mocked(openEdit).mockResolvedValue(opened('aa01'));
    vi.mocked(stepEdit).mockResolvedValue(result());
    await openEditor(item());
    await flush();
    vi.mocked(stepEdit).mockClear();
    vi.mocked(selectionOpEdit).mockClear();
  });

  it('確定 edit_selection_op の完了前に送った edit_step（unifiedUndo / 適用の編集操作）は追い越さず FIFO 直列化される', async () => {
    const order: string[] = [];
    let resolveSel!: (v: EditSelectionResultDto) => void;
    vi.mocked(selectionOpEdit).mockImplementationOnce(
      () =>
        new Promise<EditSelectionResultDto>((r) => {
          order.push('sel:start');
          resolveSel = (v) => {
            order.push('sel:end');
            r(v);
          };
        }),
    );
    vi.mocked(stepEdit).mockImplementationOnce(async () => {
      order.push('step:start');
      return result({ selection: activeSel({ active: false, empty: true, gen: 0, tiles: [] }) });
    });

    const p = commitSelectionRect({ x: 0, y: 0, w: 2560, h: 2560 }, 'replace');
    // 確定選択が応答する前に ⌘Z（unifiedUndo）を送る → stepEdit はまだ発火しない
    editorUndo();
    expect(order).toEqual(['sel:start']);
    expect(stepEdit).not.toHaveBeenCalled();

    // 確定選択が完了した直後に FIFO で stepEdit が発火し、結果の selection が同期される
    resolveSel({ type: 'shown', selection: activeSel({ gen: 3 }) });
    await p;
    await flush();
    await flush();
    expect(order).toEqual(['sel:start', 'sel:end', 'step:start']);
    expect(useImageStore.getState().selection?.active).toBe(false);
  });

  it('preview: true は単一スロット最新合流かつ serialTail と直列化され、確定／キャンセルへの逆転到達を完全に防ぐ（C3）', async () => {
    const sent: string[] = [];
    let resolveP1!: (v: EditSelectionResultDto) => void;
    let resolveP3!: (v: EditSelectionResultDto) => void;
    vi.mocked(selectionOpEdit)
      .mockImplementationOnce((_s, op) => {
        sent.push(`preview:${op.type === 'refine' ? op.feather : -1}`);
        return new Promise<EditSelectionResultDto>((r) => {
          resolveP1 = r;
        });
      })
      .mockImplementationOnce((_s, op) => {
        sent.push(`preview:${op.type === 'refine' ? op.feather : -1}`);
        return new Promise<EditSelectionResultDto>((r) => {
          resolveP3 = r;
        });
      })
      .mockImplementationOnce(async (_s, op) => {
        sent.push(`confirm:${op.type}`);
        return { type: 'shown', selection: activeSel({ gen: 9, provisional: false }) };
      });

    // 1. P1 送信中に P2・P3 が連続到着 → P2 は送信されず即 null 解決、P3 が P1 完了後に送信される
    const p1 = previewSelectionRefine(0, 4, false);
    const p2 = previewSelectionRefine(0, 8, false);
    const p3 = previewSelectionRefine(0, 12, false);
    expect(sent).toEqual(['preview:4']);
    expect(await p2).toBeNull();

    resolveP1({ type: 'shown', selection: activeSel({ gen: 2, provisional: true }) });
    await p1;
    await flush();
    expect(sent).toEqual(['preview:4', 'preview:12']);
    // すでに新しい P3 があるため、古い P1 の応答（gen: 2）は UI を上書きしない
    expect(useImageStore.getState().selection).toBeNull();

    // 2. P3 実行中に未送信 P4 が来た直後に CancelPreview（確定）が到着 → P4 を破棄し、P3 完了後に CancelPreview が送信される
    const p4 = previewSelectionRefine(0, 20, false);
    const cancel = cancelSelectionRefine();
    expect(await p4).toBeNull();
    expect(sent).toEqual(['preview:4', 'preview:12']);

    resolveP3({ type: 'shown', selection: activeSel({ gen: 3, provisional: true }) });
    await p3;
    await cancel;
    expect(sent).toEqual(['preview:4', 'preview:12', 'confirm:cancelPreview']);
    expect(useImageStore.getState().selection?.gen).toBe(9);
    expect(useImageStore.getState().selection?.provisional).toBe(false);
  });

  it('preview: true 実行中に applySelectionFill（stepEdit）が来ても preview 完了後に実行され順序逆転しない（C3）', async () => {
    useImageStore.setState({ selection: activeSel({ gen: 4 }) });
    const order: string[] = [];
    let resolveP1!: (v: EditSelectionResultDto) => void;
    vi.mocked(selectionOpEdit).mockImplementationOnce(
      () =>
        new Promise<EditSelectionResultDto>((r) => {
          order.push('preview:start');
          resolveP1 = (v) => {
            order.push('preview:end');
            r(v);
          };
        }),
    );
    vi.mocked(stepEdit).mockImplementationOnce(async () => {
      order.push('fill:start');
      return result({ selection: activeSel({ active: false, empty: true, gen: 0, tiles: [] }) });
    });

    const p1 = previewSelectionRefine(2, 6, false);
    const p2 = previewSelectionRefine(4, 10, false);
    expect(applySelectionFill()).toBe(true);
    // 未送信 P2 は即破棄され、fill は P1 完了まで待機する
    expect(await p2).toBeNull();
    expect(order).toEqual(['preview:start']);
    expect(stepEdit).not.toHaveBeenCalled();

    resolveP1({ type: 'shown', selection: activeSel({ gen: 5, provisional: true }) });
    await p1;
    await flush();
    await flush();
    expect(order).toEqual(['preview:start', 'preview:end', 'fill:start']);
    expect(useImageStore.getState().selection?.active).toBe(false);
  });

  it('R2-M1：in-flight viewEdit 中に投入された preview: true が viewEdit 完了時の applySelection で無言破棄されずに実行される', async () => {
    let resolveView!: (v: EditStepResultDto) => void;
    vi.mocked(viewEdit).mockImplementationOnce(
      () =>
        new Promise<EditStepResultDto>((r) => {
          resolveView = r;
        }),
    );
    vi.mocked(selectionOpEdit).mockResolvedValueOnce({
      type: 'shown',
      selection: activeSel({ gen: 11, provisional: true }),
    });

    // viewEdit（supersedePreview: false）が進行中に preview: true を投入する
    refreshEditorView();
    const previewPromise = previewSelectionRefine(0, 6, false);
    expect(selectionOpEdit).not.toHaveBeenCalled();

    // 先行 viewEdit 完了後、投入されていた preview: true が捨てられずに実行・反映される
    resolveView(result({ selection: activeSel({ gen: 10, provisional: false }) }));
    const res = await previewPromise;
    expect(selectionOpEdit).toHaveBeenCalledTimes(1);
    expect(res?.gen).toBe(11);
    expect(useImageStore.getState().selection?.gen).toBe(11);
    expect(useImageStore.getState().selection?.provisional).toBe(true);
  });

  it('R2-M2：[in-flight A] → [Preview #1] → [Commit B] → [Preview #2] で Preview #2 が Commit B を追い越さず A → Commit B → Preview #2 の順に送られる', async () => {
    const sent: string[] = [];
    let resolveA!: (v: EditSelectionResultDto) => void;
    vi.mocked(selectionOpEdit)
      .mockImplementationOnce((_s, op) => {
        sent.push(`A:${op.type}`);
        return new Promise<EditSelectionResultDto>((r) => {
          resolveA = r;
        });
      })
      .mockImplementationOnce(async (_s, op) => {
        sent.push(`second:${op.type}`);
        return { type: 'shown', selection: activeSel({ gen: 21, provisional: false }) };
      })
      .mockImplementationOnce(async (_s, op) => {
        sent.push(`third:${op.type}:${op.type === 'refine' ? op.feather : -1}`);
        return { type: 'shown', selection: activeSel({ gen: 22, provisional: true }) };
      });

    // A が in-flight の間に Preview #1 → Commit B → Preview #2 を順に投入する
    const callA = commitSelectionRect({ x: 0, y: 0, w: 512, h: 512 }, 'replace');
    const preview1 = previewSelectionRefine(0, 4, false);
    const commitB = cancelSelectionRefine();
    const preview2 = previewSelectionRefine(0, 18, false);

    // Preview #1 は Commit B に破棄されて即 null 解決
    expect(await preview1).toBeNull();
    expect(sent).toEqual(['A:shape']);

    resolveA({ type: 'shown', selection: activeSel({ gen: 20 }) });
    await callA;
    await commitB;
    const res2 = await preview2;
    expect(sent).toEqual(['A:shape', 'second:cancelPreview', 'third:refine:18']);
    expect(res2?.gen).toBe(22);
    expect(useImageStore.getState().selection?.gen).toBe(22);
  });

  it('applySelectionAdjust は実 Rust 応答 created=[blendId] から layer.blend.inputs[1] の調整本体ノードを選択する（M1）', async () => {
    useImageStore.setState({ selection: activeSel() });
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({
        // 実 Rust の apply_selection_adjust は created に layer.blend の ID のみ（1 件）を返す
        created: [13],
        doc: {
          base: null,
          order: [10, 11, 12, 13],
          nodes: [
            {
              id: 10,
              op: 'mask.shape',
              v: 1,
              enabled: true,
              inputs: [{ from: 'input', id: 0 }],
              params: {},
              log: null,
            },
            {
              id: 11,
              op: 'mask.refine',
              v: 1,
              enabled: true,
              inputs: [{ from: 'node', id: 10 }],
              params: {},
              log: null,
            },
            {
              id: 12,
              op: 'adjust.exposure',
              v: 1,
              enabled: true,
              inputs: [{ from: 'input', id: 0 }],
              params: { ev: 0 },
              log: null,
            },
            {
              id: 13,
              op: 'layer.blend',
              v: 1,
              enabled: true,
              inputs: [
                { from: 'input', id: 0 },
                { from: 'node', id: 12 },
                { from: 'node', id: 11 },
              ],
              params: {},
              log: null,
            },
          ],
          outputs: [],
        },
        selection: activeSel({ active: false, empty: true, gen: 0, tiles: [] }),
      }),
    );

    expect(applySelectionAdjust('adjust.exposure')).toBe(true);
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      expect.objectContaining({ type: 'applySelectionAdjust', op: 'adjust.exposure', at: null }),
    ]);
    // created=[13]（layer.blend）の inputs[1] から調整本体（id: 12）が選ばれ、画面の選択範囲は自動解除される
    expect(useEditorStore.getState().selected).toBe(12);
    expect(useImageStore.getState().selection?.active).toBe(false);
  });

  it('applySelectionErase は選択範囲があるときだけ applySelectionErase を送信し、編集で寸法が変わった自動クリアも反映する', async () => {
    useImageStore.setState({ selection: null });
    expect(applySelectionErase()).toBe(false);
    useImageStore.setState({ selection: activeSel() });
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result({
        selection: activeSel({ active: false, empty: true, gen: 0, tiles: [], fullWidth: 32 }),
      }),
    );
    expect(applySelectionErase()).toBe(true);
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      { type: 'applySelectionErase', opacity: 1, at: null },
    ]);
    expect(useImageStore.getState().selection?.active).toBe(false);
  });

  it('commitSelectionPolygon は 1/256 px 固定小数点の path 選択 IPC を送り仮選択をクリアする', async () => {
    vi.mocked(selectionOpEdit).mockResolvedValueOnce({
      type: 'shown',
      selection: activeSel({ gen: 7 }),
    });
    setSelectionDraft({
      kind: 'polygon',
      points: [
        [5, 5],
        [25, 5],
        [25, 25],
      ],
      cursor: [25, 25],
      combine: 'add',
    });
    expect(commitSelectionPolygon()).toBe(true);
    await flush();
    expect(useImageStore.getState().selectionDraft).toBeNull();
    expect(selectionOpEdit).toHaveBeenCalledWith(
      'aa01',
      {
        type: 'shape',
        kind: 'path',
        path: [
          [
            [5 * 256, 5 * 256],
            [25 * 256, 5 * 256],
            [25 * 256, 25 * 256],
          ],
        ],
        fillRule: 'nonzero',
        antialias: true,
        combine: 'add',
        preview: false,
      },
      expect.anything(),
    );
    expect(useImageStore.getState().selection?.gen).toBe(7);
  });

  it('マスク付き調整ダイヤモンドを含む文書でメインチェーン単位の移動・削除・挿入・プリセットが代表 ID とメインチェーンインデックスを送る（M21 段 6）', async () => {
    const dagDoc = {
      order: [1, 2, 3, 4, 5],
      nodes: {
        1: {
          id: 1,
          op: 'mask.shape',
          v: 1,
          enabled: true,
          inputs: [{ from: 'input' as const, id: 0 }],
          params: {},
          log: null,
        },
        2: {
          id: 2,
          op: 'mask.refine',
          v: 1,
          enabled: true,
          inputs: [{ from: 'node' as const, id: 1 }],
          params: { morph: 0, feather: 0, invert: false },
          log: null,
        },
        3: {
          id: 3,
          op: 'adjust.exposure',
          v: 1,
          enabled: true,
          inputs: [{ from: 'input' as const, id: 0 }],
          params: { ev: 0.5 },
          log: null,
        },
        4: {
          id: 4,
          op: 'layer.blend',
          v: 1,
          enabled: true,
          inputs: [
            { from: 'input' as const, id: 0 },
            { from: 'node' as const, id: 3 },
            { from: 'node' as const, id: 2 },
          ],
          params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 } },
          log: null,
        },
        5: {
          id: 5,
          op: 'image.flip',
          v: 1,
          enabled: true,
          inputs: [{ from: 'node' as const, id: 4 }],
          params: { axis: 'horizontal' },
          log: null,
        },
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node' as const, id: 5 },
          format: { type: 'keep' as const },
          quantize: null,
          expand: { type: 'one' as const },
        },
      ],
    };
    useEditorStore.setState({ doc: dagDoc, selected: 3 });

    // ↑↓ で 2 単位（露出 3 ⇔ 反転 5）間を行き来し、内部ノード 1/2/4 へ迷い込まない
    selectAdjacent(1);
    expect(useEditorStore.getState().selected).toBe(5);
    selectAdjacent(-1);
    expect(useEditorStore.getState().selected).toBe(3);

    // 露出（id=3）を選択中に addOp / applyPreset → メインチェーン位置 at = 1（4 ノード目の doc.order index=3 ではない！）
    addOp('adjust.tone');
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      expect.objectContaining({
        type: 'commit',
        edit: expect.objectContaining({ type: 'addNode', at: 1, op: 'adjust.tone' }),
      }),
    ]);

    vi.mocked(stepEdit).mockClear();
    useEditorStore.setState({ doc: dagDoc, selected: 3 });
    applyPreset(99);
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      { type: 'applyPreset', recipeId: 99, at: 1 },
    ]);

    // 露出（id=3）の並べ替え → 代表ノード node = 4、メインチェーン位置 to = 1
    vi.mocked(stepEdit).mockClear();
    useEditorStore.setState({ doc: dagDoc, selected: 3 });
    moveSelected(1);
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      { type: 'commit', edit: { type: 'moveNode', node: 4, to: 1 }, mode: 'step' },
    ]);

    vi.mocked(stepEdit).mockClear();
    useEditorStore.setState({ doc: dagDoc, selected: 3 });
    moveNodeTo(3, 1);
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      { type: 'commit', edit: { type: 'moveNode', node: 4, to: 1 }, mode: 'step' },
    ]);

    // 露出（id=3）の削除 → 代表ノード node = 4、選択は次の単位 5 へ移る
    vi.mocked(stepEdit).mockClear();
    useEditorStore.setState({ doc: dagDoc, selected: 3 });
    removeNode(3);
    expect(useEditorStore.getState().selected).toBe(5);
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      { type: 'commit', edit: { type: 'removeNode', node: 4 }, mode: 'step' },
    ]);
  });

  it('確定済みマスクのブラシ編集・マスク解除・選択復元・キャンバスオーバーレイ表示の IPC を正しく送る（M21 段 6）', async () => {
    vi.mocked(stepEdit).mockResolvedValue(result({ created: [3] }));
    expect(
      commitNodeMaskBrush(4, 'add', { shape: 'circle', size: 12 }, [
        [2, 3],
        [4, 5],
      ]),
    ).toBe(true);
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([
      {
        type: 'paintNodeMask',
        node: 4,
        actions: [
          {
            mode: 'add',
            value: 255,
            brush: { shape: 'circle', size: 12 },
            points: expect.any(String),
          },
        ],
      },
    ]);

    vi.mocked(stepEdit).mockClear();
    expect(removeNodeMask(4)).toBe(true);
    await flush();
    expect(vi.mocked(stepEdit).mock.calls[0]?.[1]).toEqual([{ type: 'removeNodeMask', node: 4 }]);

    vi.mocked(selectionOpEdit).mockResolvedValueOnce({
      type: 'shown',
      selection: activeSel({ gen: 9 }),
    });
    await loadSelectionFromNode(4);
    expect(selectionOpEdit).toHaveBeenCalledWith(
      'aa01',
      { type: 'loadFromNode', node: 4, combine: 'replace' },
      expect.anything(),
    );
    expect(useImageStore.getState().selection?.gen).toBe(9);

    useEditorStore.setState({
      doc: {
        order: [1, 2, 3, 4],
        nodes: {
          1: {
            id: 1,
            op: 'mask.shape',
            v: 1,
            enabled: true,
            inputs: [{ from: 'input' as const, id: 0 }],
            params: {},
            log: null,
          },
          2: {
            id: 2,
            op: 'mask.refine',
            v: 1,
            enabled: true,
            inputs: [{ from: 'node' as const, id: 1 }],
            params: { morph: 0, feather: 0, invert: false },
            log: null,
          },
          3: {
            id: 3,
            op: 'adjust.exposure',
            v: 1,
            enabled: true,
            inputs: [{ from: 'input' as const, id: 0 }],
            params: { ev: 0.5 },
            log: null,
          },
          4: {
            id: 4,
            op: 'layer.blend',
            v: 1,
            enabled: true,
            inputs: [
              { from: 'input' as const, id: 0 },
              { from: 'node' as const, id: 3 },
              { from: 'node' as const, id: 2 },
            ],
            params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 } },
            log: null,
          },
        },
        outputs: [
          {
            id: 0,
            from: { from: 'node' as const, id: 4 },
            format: { type: 'keep' as const },
            quantize: null,
            expand: { type: 'one' as const },
          },
        ],
      },
      selected: 3,
      panel: 'ops',
    });

    toggleNodeMaskOverlay(4);
    await flush();
    expect(maskViewEdit).toHaveBeenCalledWith('aa01', 4, expect.objectContaining({ frame: 0 }));
    expect(useImageStore.getState().nodeMaskOverlay?.node).toBe(4);
    expect(useImageStore.getState().nodeMaskOverlay?.view?.key).toBe('cafebabe01234567');

    // M2：⌘I で右パネルを「情報」へ切り替えると maskPaintMode と nodeMaskOverlay が両方自動解除される
    startMaskPaintMode(4);
    expect(useImageStore.getState().maskPaintMode?.node).toBe(4);
    toggleEditorInfo();
    expect(useEditorStore.getState().panel).toBe('info');
    expect(useImageStore.getState().maskPaintMode).toBeNull();
    expect(useImageStore.getState().nodeMaskOverlay).toBeNull();

    // パネルを操作へ戻し、選択を外しても nodeMaskOverlay が自動解除される
    toggleEditorInfo();
    toggleNodeMaskOverlay(4);
    expect(useImageStore.getState().nodeMaskOverlay?.node).toBe(4);
    selectNode(null);
    expect(useImageStore.getState().nodeMaskOverlay).toBeNull();

    // C2：メインチェーン末尾の有効 paint.actions はマスク付き調整の後でも focusNode で正しく返る
    expect(
      focusNode({
        order: [1, 2, 3, 4, 5],
        nodes: {
          ...useEditorStore.getState().doc.nodes,
          5: {
            id: 5,
            op: 'paint.actions',
            v: 1,
            enabled: true,
            inputs: [{ from: 'node' as const, id: 4 }],
            params: { actions: [] },
            log: null,
          },
        },
        outputs: [
          {
            id: 0,
            from: { from: 'node' as const, id: 5 },
            format: { type: 'keep' as const },
            quantize: null,
            expand: { type: 'one' as const },
          },
        ],
      }),
    ).toBe(5);
  });
});
