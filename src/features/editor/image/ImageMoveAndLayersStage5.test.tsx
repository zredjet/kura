import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { editor } from '../../../i18n/ja/editor';
import {
  closeEdit,
  type EditImageView,
  type EditLayerSummaryDto,
  type EditLayerTreeDto,
  type EditNodeDto,
  type EditOpenedDto,
  type EditStatusDto,
  type EditStepDto,
  type EditStepResultDto,
  openEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import { getItems, type ItemSummaryDto, queryIds } from '../../../ipc/items';
import { useNoticeStore } from '../../../stores/noticeStore';
import { handleEditorKey } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { requestCloseEditor } from '../editorSave';
import { EditorSheets } from '../EditorSheets';
import { closeEditor, isDocStep, useEditorStore } from '../editorStore';
import { buildImagePickerQuery, IMAGE_PICKER_PAGE_SIZE } from './AddImageLayerSheet';
import { drawScene } from './drawScene';
import {
  editorController,
  fillAt,
  openAddImageLayerPicker,
  selectLayer,
  selectTool,
  strokeEnd,
  strokeStart,
  useImageStore,
} from './imageStore';
import { ImageToolRail } from './ImageToolRail';
import {
  ancestorIsolatedGroupInfo,
  bodyLocalToBlendOffset,
  canPaintOnSelectedLayer,
  dragTransformMove,
  dragTransformResize,
  layerBodyDims,
  layerBodyOffset,
  pixelLayerPaintBounds,
  resizeFieldsKeepingRatio,
  resolveLayerTransformTarget,
  resolveSelectedLayerId,
} from './layerTransform';
import { overlayMode, StrokeOverlay } from './stroke';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, useToolStore } from './toolStore';
import { TransformOverlay } from './TransformOverlay';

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

vi.mock('../../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/items')>()),
  queryIds: vi.fn(),
  getItems: vi.fn(),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;

function makeItem(id: number, overrides: Partial<ItemSummaryDto> = {}): ItemSummaryDto {
  return {
    id,
    hash: `${id.toString(16).padStart(64, '0')}`,
    title: `photo-${id}`,
    ext: 'png',
    kind: 'image',
    sizeBytes: 1024,
    width: 200,
    height: 100,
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
    height: 100,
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
    canvasHeight: 100,
    layers,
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

function makeImageView(
  layers: EditLayerTreeDto | null,
  overrides: Partial<EditImageView> = {},
): EditImageView {
  return {
    type: 'image',
    rev: 1,
    level: 0,
    fallback: null,
    fullWidth: 200,
    fullHeight: 100,
    width: 200,
    height: 100,
    frames: [{ index: 0, x: 0, y: 0, w: 200, h: 100, durationMs: null }],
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
  layers: EditLayerTreeDto | null,
  overrides: Partial<EditStepResultDto> = {},
  viewOverrides: Partial<EditImageView> = {},
  statusOverrides: Partial<EditStatusDto> = {},
): EditStepResultDto {
  const rev = statusOverrides.rev ?? viewOverrides.rev ?? 1;
  return {
    status: makeStatus({ rev, head: rev, ...statusOverrides }),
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
    view: { type: 'shown', view: makeImageView(layers, { rev, ...viewOverrides }) },
    selection: null,
    created: [],
    rejected: null,
    notices: [],
    ...overrides,
  };
}

async function openLayeredEditor(
  layers: EditLayerTreeDto | null,
  options: {
    item?: ItemSummaryDto;
    viewOverrides?: Partial<EditImageView>;
    nodes?: EditNodeDto[];
    sourceKind?: 'image' | 'frames';
  } = {},
): Promise<void> {
  const item = options.item ?? makeItem(1);
  const nodes = options.nodes ?? [];
  const opened: EditOpenedDto = {
    session: '0123456789abcdef',
    itemId: item.id,
    baseVersion: 0,
    source: {
      kind: options.sourceKind ?? 'image',
      width: item.width ?? 200,
      height: item.height ?? 100,
      format: options.viewOverrides?.format ?? 'rgba8',
      frames: options.sourceKind === 'frames' ? 2 : 1,
      audio: null,
    },
    originalFormat: 'png',
    pixelArt: false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: makeStepResult(
      layers,
      {
        doc: {
          base: null,
          order: nodes.map((n) => n.id),
          nodes,
          outputs: [
            {
              id: 0,
              from:
                nodes.length > 0
                  ? { from: 'node', id: nodes[nodes.length - 1]!.id }
                  : { from: 'input', id: 0 },
              format: { type: 'keep' },
              quantize: null,
              expand: { type: 'one' },
            },
          ],
        },
      },
      options.viewOverrides,
    ),
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
  vi.mocked(openEdit).mockResolvedValueOnce(opened);
  vi.mocked(viewEdit).mockResolvedValue(opened.result);
  vi.mocked(stepEdit).mockResolvedValue(makeStepResult(layers, {}, options.viewOverrides));
  await act(async () => {
    await openEditor(item);
  });
}

function makeDeferred<T>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

beforeEach(() => {
  vi.clearAllMocks();
  useToolStore.setState({ ...DEFAULT_TOOLS });
  useNoticeStore.getState().clear();
});

afterEach(async () => {
  await act(async () => {
    await closeEditor();
  });
  vi.clearAllMocks();
});

// ===== 1. 純粋計算テスト（layerTransform.ts） =====

describe('M22 段 5：layerTransform 純粋計算と座標不変条件', () => {
  it('ClippedBase クリップ子は基底 IsolatedGroup の offset・resizeNode を誤適用しない（Group 内子のみ適用）', () => {
    const outerIso = makeLayer(10, {
      kind: 'isolatedGroup',
      offset: { x: 15, y: 5 },
      width: 120,
      height: 80,
    });
    const baseIso = makeLayer(20, {
      kind: 'isolatedGroup',
      parent: 10,
      chain: { type: 'group', node: 10 },
      clippedBase: true,
      offset: { x: 40, y: 30 },
      resizeNode: 99, // 基底が拡大縮小済み！
      width: 100,
      height: 60,
    });
    // baseIso のクリップ子（outerIso の中、baseIso の外側座標系！）
    const clipChild = makeLayer(21, {
      kind: 'pixel',
      parent: 20,
      chain: { type: 'clip', node: 20 },
      clipped: true,
      offset: { x: 8, y: 12 },
      width: 50,
      height: 40,
    });
    // baseIso のグループ内子（baseIso の内側座標系！）
    const groupChild = makeLayer(22, {
      kind: 'pixel',
      parent: 20,
      chain: { type: 'group', node: 20 },
      offset: { x: 5, y: 6 },
      width: 30,
      height: 20,
    });
    const tree = makeTree([outerIso, baseIso, groupChild, clipChild]);
    const emptyDoc = { order: [], nodes: {}, outputs: [] };

    // クリップ子：baseIso の offset(40,30) は非加算（outerIso の (15,5) のみ加算）、baseIso.resizeNode=99 でも拒否されない！
    const clipAnc = ancestorIsolatedGroupInfo(tree, clipChild);
    expect(clipAnc).toEqual({ offsetX: 15, offsetY: 5, hasResizedAncestor: false });
    const clipTarget = resolveLayerTransformTarget(tree, emptyDoc, 21);
    expect(clipTarget.mode).toBe('full');
    if (clipTarget.mode === 'full') {
      expect(clipTarget.rect).toEqual({ x: 23, y: 17, w: 50, h: 40 });
      expect(clipTarget.ancestorOffset).toEqual({ x: 15, y: 5 });
    }
    expect(canPaintOnSelectedLayer(tree, emptyDoc, 21)).toEqual({ ok: true, targetLayer: 21 });

    // グループ内子：baseIso の offset と outerIso の offset の和、かつ baseIso.resizeNode により安全拒否
    const grpAnc = ancestorIsolatedGroupInfo(tree, groupChild);
    expect(grpAnc).toEqual({ offsetX: 55, offsetY: 35, hasResizedAncestor: true });
    const grpTarget = resolveLayerTransformTarget(tree, emptyDoc, 22);
    expect(grpTarget.mode).toBe('disabled');
    if (grpTarget.mode === 'disabled') {
      expect(grpTarget.reason).toBe('resizedGroupAncestor');
    }
    expect(canPaintOnSelectedLayer(tree, emptyDoc, 22)).toEqual({
      ok: false,
      reason: 'resizedGroupAncestor',
    });
  });

  it('移動ドラッグの整数スナップ・⇧軸吸着、拡大縮小の比率ロック／⇧反転／⌥中心基準・クランプ', () => {
    const start = { x: 20, y: 10, w: 100, h: 50 };
    expect(dragTransformMove(start, 12.6, -4.4, false)).toEqual({
      rect: { x: 33, y: 6, w: 100, h: 50 },
      delta: { x: 13, y: -4 },
    });
    // ⇧ 軸吸着：横優勢
    expect(dragTransformMove(start, 15, 6, true)).toEqual({
      rect: { x: 35, y: 10, w: 100, h: 50 },
      delta: { x: 15, y: 0 },
    });
    // ⇧ 軸吸着：縦優勢
    expect(dragTransformMove(start, 4, -18, true)).toEqual({
      rect: { x: 20, y: -8, w: 100, h: 50 },
      delta: { x: 0, y: -18 },
    });

    // SE ハンドル：比率ロック ON（2:1 維持）
    expect(dragTransformResize(start, 'se', 50, 10, true, false)).toEqual({
      x: 20,
      y: 10,
      w: 150,
      h: 75,
    });
    // SE ハンドル：自由変形（比率ロック OFF）
    expect(dragTransformResize(start, 'se', 50, 10, false, false)).toEqual({
      x: 20,
      y: 10,
      w: 150,
      h: 60,
    });
    // NW ハンドル：中心基準（⌥）＋比率ロック ON（cx=70, cy=35 → 35 - 37.5 = -2.5 → Math.round = -2）
    expect(dragTransformResize(start, 'nw', -25, -5, true, true)).toEqual({
      x: -5,
      y: -2,
      w: 150,
      h: 75,
    });
    // 1..=30000 クランプ
    expect(dragTransformResize(start, 'se', -999, -999, false, false)).toEqual({
      x: 20,
      y: 10,
      w: 1,
      h: 1,
    });
    expect(dragTransformResize(start, 'se', 99999, 99999, false, false)).toEqual({
      x: 20,
      y: 10,
      w: 30000,
      h: 30000,
    });
    // 数値欄の比率連動
    expect(resizeFieldsKeepingRatio(200, 100, 'w', 300, true)).toEqual({ width: 300, height: 150 });
    expect(resizeFieldsKeepingRatio(200, 100, 'h', 50, true)).toEqual({ width: 100, height: 50 });
    expect(resizeFieldsKeepingRatio(200, 100, 'w', 300, false)).toEqual({
      width: 300,
      height: 100,
    });
  });

  it('resolveSelectedLayerId は created 優先 → 既存維持 → 最前面フォールバックに従う', () => {
    const tree = makeTree([makeLayer(1), makeLayer(2), makeLayer(3)]);
    expect(resolveSelectedLayerId(tree, null)).toBe(3);
    expect(resolveSelectedLayerId(tree, 2)).toBe(2);
    expect(resolveSelectedLayerId(tree, 2, [99, 1])).toBe(1);
    expect(resolveSelectedLayerId(tree, 999)).toBe(3);
    expect(resolveSelectedLayerId(null, 2)).toBeNull();
  });
});

// ===== 2. 左ツールレール 10 枠・V キー・複数フレーム無効化 =====

describe('M22 段 5：左端縦ツールレール（M23 で 12 枠化）と V キー', () => {
  it('先頭に移動（V）を置いた 12 枠＋区切り線 2 本で、V キー切替および複数フレーム無効化が動く', async () => {
    const tree = makeTree([makeLayer(10)]);
    await openLayeredEditor(tree);

    const { container, rerender } = render(<ImageToolRail />);
    const rail = container.querySelector('[data-editor-rail]')!;
    const buttons = rail.querySelectorAll('button');
    const seps = rail.querySelectorAll('[role="separator"]');
    expect(buttons).toHaveLength(12);
    expect(seps).toHaveLength(2);
    expect(buttons[0]).toHaveAttribute(
      'aria-label',
      t.selection.groupButtonLabel(t.toolGroups.transform, t.toolNames.move, t.toolKeys.move),
    );
    expect(buttons[0]).not.toBeDisabled();

    // V キーで移動ツールへ切替
    act(() => {
      const e = new KeyboardEvent('keydown', { key: 'v', bubbles: true, cancelable: true });
      handleEditorKey(e);
    });
    expect(useToolStore.getState().tool).toBe('move');
    expect(buttons[0]).toHaveAttribute('aria-pressed', 'true');

    // 複数フレーム画像では無効化＋理由ツールチップ＋V キー拒否通知
    await openLayeredEditor(null, {
      sourceKind: 'frames',
      viewOverrides: {
        frames: [
          { index: 0, x: 0, y: 0, w: 64, h: 64, durationMs: 100 },
          { index: 1, x: 64, y: 0, w: 64, h: 64, durationMs: 100 },
        ],
      },
    });
    // 複数フレーム（非ドット絵）を開いたとき移動ツールは自動で既定の softBrush に戻る
    expect(useToolStore.getState().tool).toBe('softBrush');
    rerender(<ImageToolRail />);
    // 案 R-A1：複数フレーム時は枠 1 は手のひら (H) へフォールバックし、メニュー内の「移動」を個別無効化
    const moveBtn = container.querySelectorAll('[data-editor-rail] button')[0]!;
    expect(moveBtn).not.toBeDisabled();
    expect(moveBtn.getAttribute('aria-label')).toContain(t.toolNames.hand);
    fireEvent.contextMenu(moveBtn);
    const tfMenu = screen.getByRole('menu', { name: t.toolGroups.transform });
    const moveItem = within(tfMenu).getByRole('menuitemradio', { name: /移動/ });
    expect(moveItem).toBeDisabled();
    expect(moveItem).toHaveAttribute('title', t.layers.framesMoveUnavailable);
    fireEvent.keyDown(window, { key: 'Escape' });

    act(() => {
      const e = new KeyboardEvent('keydown', { key: 'v', bubbles: true, cancelable: true });
      handleEditorKey(e);
    });
    expect(useToolStore.getState().tool).toBe('softBrush');
    expect(useNoticeStore.getState().message).toBe(t.layers.framesMoveUnavailable);
  });
});

// ===== 3. TransformOverlay：移動・単一スロット合流・Escape・8 ハンドル拡大縮小・PassThroughGroup =====

describe('M22 段 5：TransformOverlay ドラッグ・単一スロット合流・Escape・矢印微調整', () => {
  it('移動ドラッグは単一スロット preview 合流 → pointerup で 1 操作確定、移動量 0 は cancelPreview のみ、Escape で確定を抑止する', async () => {
    const layer = makeLayer(10, { offset: { x: 10, y: 20 }, width: 80, height: 40 });
    const tree = makeTree([layer]);
    await openLayeredEditor(tree);
    selectTool('move');
    const ctrl = editorController()!;
    // 座標 1:1 になるようステージを設定
    ctrl.resize(400, 300, 1);

    const { container } = render(<TransformOverlay />);
    const overlay = container.querySelector<HTMLDivElement>('[role="group"]')!;
    overlay.setPointerCapture = vi.fn();
    overlay.getBoundingClientRect = () =>
      ({
        left: 0,
        top: 0,
        width: 400,
        height: 300,
        right: 400,
        bottom: 300,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }) as DOMRect;
    const box = overlay.querySelector<HTMLDivElement>('[data-handle="move"]')!;
    box.setPointerCapture = vi.fn();
    expect(box).not.toBeNull();
    // 8 ハンドルが揃っている
    expect(overlay.querySelectorAll('[data-pos]')).toHaveLength(8);

    // 1. 飛行中に複数回 pointerMove → 単一スロット最新合流 → 応答後に最新 1 回のみ → pointerUp で 1 操作 step 確定
    const first = makeDeferred<EditStepResultDto>();
    const second = makeDeferred<EditStepResultDto>();
    const third = makeDeferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReset()
      .mockImplementationOnce(() => first.promise)
      .mockImplementationOnce(() => second.promise)
      .mockImplementationOnce(() => third.promise);

    const z = ctrl.transform.zoom;
    const ox = ctrl.transform.ox;
    const oy = ctrl.transform.oy;
    const sx = (ix: number) => ox + ix * z;
    const sy = (iy: number) => oy + iy * z;

    fireEvent.pointerDown(box, {
      button: 0,
      pointerId: 1,
      clientX: sx(20),
      clientY: sy(30),
    });
    // 1 回目の移動：即 1 本目が飛行開始
    fireEvent.pointerMove(box, { pointerId: 1, clientX: sx(30), clientY: sy(30) });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(1);
    const call1Steps = vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[];
    expect(call1Steps).toEqual([
      { type: 'setLayerTransform', layer: 10, offset: { x: 20, y: 20 }, commitMode: 'preview' },
    ]);
    // preview は未保存 pendingSteps を立てない
    expect(isDocStep(call1Steps[0]!)).toBe(false);

    // M3 回帰：変形ドラッグ中の Space キーで一時手のひらに切り替わらずドラッグが維持される
    act(() => {
      handleEditorKey(new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
    });
    expect(useImageStore.getState().temporary).toBeNull();
    expect(useImageStore.getState().transformDraft).not.toBeNull();

    // 飛行中に 2 回連続移動（中間 x=25 は最新 x=35 で上書き合流され、IPC はまだ増えない！）
    fireEvent.pointerMove(box, { pointerId: 1, clientX: sx(35), clientY: sy(30) });
    fireEvent.pointerMove(box, {
      pointerId: 1,
      clientX: sx(45),
      clientY: sy(36),
      shiftKey: true,
    });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(1);

    // 1 本目が完了 → 最新 1 件（⇧軸吸着で dy=0, dx=+25 → offset=(35, 20)）のみが 2 本目として飛ぶ
    await act(async () => {
      first.resolve(makeStepResult(tree, {}, {}, { rev: 2, provisional: true }));
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(2);
    expect(vi.mocked(stepEdit).mock.calls[1]![1]).toEqual([
      { type: 'setLayerTransform', layer: 10, offset: { x: 35, y: 20 }, commitMode: 'preview' },
    ]);

    // pointerUp：2 本目の完了後に commitMode: 'step' で 1 Undo 単位確定
    // M2 回帰：確定 IPC 応答到着前も pendingTransformRect が移動先 (35,20) を保持してスナップバックしない
    fireEvent.pointerUp(box, { pointerId: 1, clientX: sx(45), clientY: sy(36) });
    expect(useImageStore.getState().transformDraft).toBeNull();
    expect(useImageStore.getState().pendingTransformRect?.rect).toEqual({
      x: 35,
      y: 20,
      w: 80,
      h: 40,
    });
    await act(async () => {
      second.resolve(makeStepResult(tree, {}, {}, { rev: 3, provisional: true }));
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(3);
    expect(vi.mocked(stepEdit).mock.calls[2]![1]).toEqual([
      { type: 'setLayerTransform', layer: 10, offset: { x: 35, y: 20 }, commitMode: 'step' },
    ]);
    // 確定完了前はスナップバックせず保持、確定完了後に自動解放される
    expect(useImageStore.getState().pendingTransformRect?.rect).toEqual({
      x: 35,
      y: 20,
      w: 80,
      h: 40,
    });
    await act(async () => {
      third.resolve(makeStepResult(tree, {}, {}, { rev: 4, provisional: false }));
      await Promise.resolve();
    });
    expect(useImageStore.getState().pendingTransformRect).toBeNull();

    // 2. 動かして元の位置 (0,0) に戻して離す → cancelPreview のみ（確定ステップなし）
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    fireEvent.pointerDown(box, { button: 0, pointerId: 2, clientX: sx(20), clientY: sy(30) });
    fireEvent.pointerMove(box, { pointerId: 2, clientX: sx(30), clientY: sy(30) });
    await act(async () => {
      await Promise.resolve();
    });
    fireEvent.pointerMove(box, { pointerId: 2, clientX: sx(20), clientY: sy(30) });
    fireEvent.pointerUp(box, { pointerId: 2, clientX: sx(20), clientY: sy(30) });
    await act(async () => {
      await Promise.resolve();
    });
    const lastSteps = vi.mocked(stepEdit).mock.calls.at(-1)![1] as EditStepDto[];
    expect(lastSteps).toEqual([{ type: 'cancelPreview' }]);

    // 3. ドラッグ中の Escape → cancelPreview のみ、後続 pointerUp でも確定は絶対に飛ばない
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    fireEvent.pointerDown(box, { button: 0, pointerId: 3, clientX: sx(20), clientY: sy(30) });
    fireEvent.pointerMove(box, { pointerId: 3, clientX: sx(40), clientY: sy(30) });
    await act(async () => {
      await Promise.resolve();
    });
    act(() => {
      const esc = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
      handleEditorKey(esc);
    });
    await act(async () => {
      await Promise.resolve();
    });
    const afterEscCount = vi.mocked(stepEdit).mock.calls.length;
    expect(vi.mocked(stepEdit).mock.calls[afterEscCount - 1]![1]).toEqual([
      { type: 'cancelPreview' },
    ]);
    // 直後の pointerUp では 1 回も stepEdit が追加されない
    fireEvent.pointerUp(box, { pointerId: 3, clientX: sx(40), clientY: sy(30) });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(afterEscCount);

    // S-m1/S-m2 回帰：枠内ホバーで setEditorPointer がリアルタイム更新される
    fireEvent.pointerMove(box, { pointerId: 4, clientX: sx(25), clientY: sy(35) });
    expect(useImageStore.getState().pointer).toEqual([25, 35]);
    fireEvent.pointerLeave(box);
    expect(useImageStore.getState().pointer).toBeNull();
  });

  it('8 ハンドル拡大縮小（比率ロック既定 ON / ⇧ 自由比 / ⌥ 中心基準）と PassThroughGroup 移動専用（delta 送信）', async () => {
    const imgLayer = makeLayer(11, {
      kind: 'image',
      offset: { x: 20, y: 10 },
      width: 100,
      height: 50,
    });
    const ptGroup = makeLayer(30, {
      kind: 'passThroughGroup',
      width: null,
      height: null,
    });
    const ptChildA = makeLayer(31, {
      kind: 'pixel',
      parent: 30,
      chain: { type: 'group', node: 30 },
      offset: { x: 10, y: 20 },
      width: 40,
      height: 30,
    });
    const ptChildB = makeLayer(32, {
      kind: 'image',
      parent: 30,
      chain: { type: 'group', node: 30 },
      offset: { x: 60, y: 10 },
      width: 50,
      height: 60,
    });
    const tree = makeTree([imgLayer, ptGroup, ptChildA, ptChildB]);
    await openLayeredEditor(tree);
    // M27-1 スナップ既定 ON：純粋な拡大縮小・PassThroughGroup 移動量を検証するため一時 OFF
    useToolStore.getState().setSnapEnabled(false);
    selectTool('move');
    selectLayer(11);
    const ctrl = editorController()!;
    ctrl.resize(400, 300, 1);
    const z = ctrl.transform.zoom;
    const ox = ctrl.transform.ox;
    const oy = ctrl.transform.oy;
    const sx = (ix: number) => ox + ix * z;
    const sy = (iy: number) => oy + iy * z;

    const { container, rerender } = render(<TransformOverlay />);
    const overlay = container.querySelector<HTMLDivElement>('[role="group"]')!;
    overlay.getBoundingClientRect = () =>
      ({
        left: 0,
        top: 0,
        width: 400,
        height: 300,
        right: 400,
        bottom: 300,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }) as DOMRect;
    const box = overlay.querySelector<HTMLDivElement>('[data-handle="move"]')!;
    box.setPointerCapture = vi.fn();

    // 1. SE ハンドル：既定比率ロック ON で幅 +50 → 高さ自動で 75
    const se = overlay.querySelector<HTMLSpanElement>('[data-pos="se"]')!;
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    fireEvent.pointerDown(se, { button: 0, pointerId: 10, clientX: sx(120), clientY: sy(60) });
    fireEvent.pointerMove(box, { pointerId: 10, clientX: sx(170), clientY: sy(65) });
    fireEvent.pointerUp(box, { pointerId: 10, clientX: sx(170), clientY: sy(65) });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      {
        type: 'setLayerTransform',
        layer: 11,
        offset: { x: 20, y: 10 },
        resize: { width: 150, height: 75, interpolation: 'auto' },
        commitMode: 'step',
      },
    ]);

    // 2. SE ハンドル + ⇧（比率ロック一時反転→自由比）+ ⌥（中心基準）
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    fireEvent.pointerDown(se, { button: 0, pointerId: 11, clientX: sx(120), clientY: sy(60) });
    fireEvent.pointerMove(box, {
      pointerId: 11,
      clientX: sx(130),
      clientY: sy(70),
      shiftKey: true,
      altKey: true,
    });
    fireEvent.pointerUp(box, { pointerId: 11, clientX: sx(130), clientY: sy(70) });
    await act(async () => {
      await Promise.resolve();
    });
    // 中心 (70, 35)、幅 100 + 2*10 = 120、高さ 50 + 2*10 = 70 → offset = (10, 0)
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      {
        type: 'setLayerTransform',
        layer: 11,
        offset: { x: 10, y: 0 },
        resize: { width: 120, height: 70, interpolation: 'auto' },
        commitMode: 'step',
      },
    ]);

    // 3. PassThroughGroup 選択：8 リサイズハンドルなし・合併矩形・delta 送信
    act(() => {
      selectLayer(30);
    });
    rerender(<TransformOverlay />);
    const ptOverlay = container.querySelector<HTMLDivElement>('[role="group"]')!;
    ptOverlay.getBoundingClientRect = () =>
      ({
        left: 0,
        top: 0,
        width: 400,
        height: 300,
        right: 400,
        bottom: 300,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }) as DOMRect;
    const ptBox = ptOverlay.querySelector<HTMLDivElement>('[data-handle="move"]')!;
    ptBox.setPointerCapture = vi.fn();
    expect(ptOverlay.querySelectorAll('[data-pos]')).toHaveLength(0);

    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    fireEvent.pointerDown(ptBox, {
      button: 0,
      pointerId: 12,
      clientX: sx(30),
      clientY: sy(30),
    });
    fireEvent.pointerMove(ptBox, { pointerId: 12, clientX: sx(42), clientY: sy(25) });
    fireEvent.pointerUp(ptBox, { pointerId: 12, clientX: sx(42), clientY: sy(25) });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      {
        type: 'setLayerTransform',
        layer: 30,
        delta: { x: 12, y: -5 },
        commitMode: 'step',
      },
    ]);

    // 4. M27-1 既定スナップ ON 時の対検証：PassThroughGroup 移動（開始 x=10, +12 → 22）が兄弟 imgLayer（x=20）へ吸着し delta.x=10 を送る
    useToolStore.getState().setSnapEnabled(true);
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    fireEvent.pointerDown(ptBox, {
      button: 0,
      pointerId: 13,
      clientX: sx(30),
      clientY: sy(30),
    });
    fireEvent.pointerMove(ptBox, { pointerId: 13, clientX: sx(42), clientY: sy(25) });
    fireEvent.pointerUp(ptBox, { pointerId: 13, clientX: sx(42), clientY: sy(25) });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      {
        type: 'setLayerTransform',
        layer: 30,
        delta: { x: 10, y: -5 },
        commitMode: 'step',
      },
    ]);
  });

  it('矢印キー 1px / ⇧10px 微調整（右パネル内フォーカス時は非発火、ツール切替で seal）', async () => {
    const tree = makeTree([makeLayer(10, { offset: { x: 0, y: 0 }, width: 80, height: 40 })]);
    await openLayeredEditor(tree);
    selectTool('move');
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));

    const { container } = render(
      <div>
        <section data-editor-stage="" tabIndex={-1} />
        <aside data-editor-panel="">
          <button type="button">右パネル内ボタン</button>
        </aside>
      </div>,
    );
    const stage = container.querySelector<HTMLElement>('[data-editor-stage]')!;
    const panelBtn = screen.getByRole('button', { name: '右パネル内ボタン' });

    // キャンバス側フォーカス：→ 1px、⇧↑ 10px
    stage.focus();
    act(() => {
      handleEditorKey(
        new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }),
      );
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      { type: 'setLayerTransform', layer: 10, delta: { x: 1, y: 0 }, commitMode: 'merge' },
    ]);

    act(() => {
      handleEditorKey(
        new KeyboardEvent('keydown', {
          key: 'ArrowUp',
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      { type: 'setLayerTransform', layer: 10, delta: { x: 0, y: -10 }, commitMode: 'merge' },
    ]);

    // 右パネル内フォーカス時は移動ツール矢印キー微調整は発火しない（ArrowRight はレイヤー選択移動にも該当しない）
    const countBeforePanel = vi.mocked(stepEdit).mock.calls.length;
    panelBtn.focus();
    act(() => {
      const ev = new KeyboardEvent('keydown', {
        key: 'ArrowRight',
        bubbles: true,
        cancelable: true,
      });
      Object.defineProperty(ev, 'target', { value: panelBtn });
      handleEditorKey(ev);
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(countBeforePanel);

    // ツール切替で未封印 merge 編集操作を seal する
    act(() => {
      selectTool('pen');
    });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([{ type: 'seal' }]);
  });
});

// ===== 4. 下部カプセル（ToolSettings move モード） =====

describe('M22 段 5：下部カプセル X/Y/W/H・比率ロック・補間 Segmented', () => {
  it('X/Y/W/H 変更（比率ロック連動・OFF で独立・seal）と補間 Segmented の即時更新', async () => {
    const layer = makeLayer(15, {
      kind: 'image',
      offset: { x: 10, y: 20 },
      width: 200,
      height: 100,
      resizeNode: 88,
      interpolation: 'auto',
    });
    const tree = makeTree([layer]);
    await openLayeredEditor(tree);
    selectTool('move');
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));

    render(<ToolSettings />);

    // X 欄変更 → merge、blur で seal
    const xInput = screen.getByLabelText(t.layers.axes.x);
    fireEvent.change(xInput, { target: { value: '-15' } });
    fireEvent.blur(xInput);
    await act(async () => {
      await Promise.resolve();
    });
    const xSteps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
    expect(xSteps).toContainEqual({
      type: 'setLayerTransform',
      layer: 15,
      offset: { x: -15, y: 20 },
      commitMode: 'merge',
    });
    expect(xSteps).toContainEqual({ type: 'seal' });

    // W 欄変更（既定比率ロック ON → 2:1 を保って H=150 も同時送信）
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    const wInput = screen.getByLabelText(t.layers.axes.w);
    fireEvent.change(wInput, { target: { value: '300' } });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      {
        type: 'setLayerTransform',
        layer: 15,
        offset: { x: 10, y: 20 },
        resize: { width: 300, height: 150, interpolation: 'auto' },
        commitMode: 'merge',
      },
    ]);

    // 比率ロック OFF に切り替え → W 変更で H=100 のまま独立変更
    const lockBtn = screen.getByRole('button', { name: t.layers.aspectLock });
    expect(lockBtn).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(lockBtn);
    expect(lockBtn).toHaveAttribute('aria-pressed', 'false');

    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    fireEvent.change(wInput, { target: { value: '240' } });
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      {
        type: 'setLayerTransform',
        layer: 15,
        offset: { x: 10, y: 20 },
        resize: { width: 240, height: 100, interpolation: 'auto' },
        commitMode: 'merge',
      },
    ]);

    // 補間 Segmented を「最近傍」に切替 → resizeNode !== null なので即 1 操作 step で更新
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    const interpGroup = screen.getByRole('group', { name: t.layers.interpolation });
    fireEvent.click(
      within(interpGroup).getByRole('button', { name: t.layers.interpolations.nearest }),
    );
    await act(async () => {
      await Promise.resolve();
    });
    expect(vi.mocked(stepEdit).mock.calls.at(-1)![1]).toEqual([
      {
        type: 'setLayerTransform',
        layer: 15,
        offset: { x: 10, y: 20 },
        resize: { width: 200, height: 100, interpolation: 'nearest' },
        commitMode: 'step',
      },
    ]);
  });

  it('調整レイヤーやロック中レイヤーでは理由ヒントを表示する', async () => {
    const adj = makeLayer(5, { kind: 'adjustment', opNode: 6, opName: 'adjust.exposure' });
    const locked = makeLayer(7, { kind: 'pixel', locked: true });
    await openLayeredEditor(makeTree([adj, locked]));
    selectTool('move');
    const { rerender } = render(<ToolSettings />);
    // 最前面 locked が選択中
    expect(screen.getByText(t.layers.transformDisabled.locked)).toBeInTheDocument();

    // 調整レイヤーやロック中レイヤーでは理由ヒントを表示する
    act(() => {
      selectLayer(5);
    });
    rerender(<ToolSettings />);
    expect(screen.getByText(t.layers.transformDisabled.adjustment)).toBeInTheDocument();
  });

  it('PassThroughGroup の下部カプセル連続 X 入力で二重 delta にならず、W/H・比率ロックは disabled、選択範囲とは 2 段共存する', async () => {
    const pt = makeLayer(30, { kind: 'passThroughGroup', width: null, height: null });
    const child = makeLayer(31, {
      kind: 'pixel',
      parent: 30,
      chain: { type: 'group', node: 30 },
      offset: { x: 10, y: 20 },
      width: 60,
      height: 40,
    });
    const tree = makeTree([pt, child]);
    await openLayeredEditor(tree);
    selectTool('move');
    selectLayer(30);
    // 選択範囲あり状態にして 2 段共存も確認
    useImageStore.setState({
      selection: {
        active: true,
        provisional: false,
        gen: 1,
        level: 0,
        fullWidth: 200,
        fullHeight: 100,
        width: 200,
        height: 100,
        tile: 256,
        tiles: [[0, 0]],
        empty: false,
        bounds: { x: 0, y: 0, w: 50, h: 50 },
        refine: { morph: 0, feather: 0, invert: false },
        canUndo: true,
        canRedo: false,
        unifiedCanUndo: true,
        unifiedCanRedo: false,
      },
    });
    const deferred = makeDeferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReset()
      .mockImplementation(() => deferred.promise);

    render(<ToolSettings />);
    // 上段アクションバーと下段移動設定が共存する
    expect(screen.getByRole('group', { name: t.selection.actionsLabel })).toBeInTheDocument();
    expect(screen.getByText(t.layers.passThroughMoveHint)).toBeInTheDocument();
    expect(screen.getByLabelText(t.layers.axes.w)).toBeDisabled();
    expect(screen.getByLabelText(t.layers.axes.h)).toBeDisabled();
    expect(screen.getByRole('button', { name: t.layers.aspectLock })).toBeDisabled();

    // M1 回帰：req #1 飛行中に req #2 を投入し、req #1 完了・req #2 飛行中に req #3 を入力しても二重 delta にならない
    const req1 = makeDeferred<EditStepResultDto>();
    const req2 = makeDeferred<EditStepResultDto>();
    const req3 = makeDeferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReset()
      .mockImplementationOnce(() => req1.promise)
      .mockImplementationOnce(() => req2.promise)
      .mockImplementationOnce(() => req3.promise);

    const xInput = screen.getByLabelText(t.layers.axes.x);
    fireEvent.change(xInput, { target: { value: '15' } }); // req #1: +5 (pending x=15)
    fireEvent.change(xInput, { target: { value: '18' } }); // queued for req #2: +3 (pending x=18)
    await act(async () => {
      // req #1 の応答が古い x=10 のまま返っても、req #2 が未完了のため pending x=18 を消さない！
      req1.resolve(makeStepResult(tree, {}, { rev: 2 }, { rev: 2 }));
      await Promise.resolve();
    });
    fireEvent.change(xInput, { target: { value: '25' } }); // queued for req #3: +7 (pending x=25)
    await act(async () => {
      req2.resolve(makeStepResult(tree, {}, { rev: 3 }, { rev: 3 }));
      await Promise.resolve();
    });
    await act(async () => {
      req3.resolve(makeStepResult(tree, {}, { rev: 4 }, { rev: 4 }));
      await Promise.resolve();
    });
    const sentDeltas = vi
      .mocked(stepEdit)
      .mock.calls.flatMap((c) => c[1] as EditStepDto[])
      .filter((s) => s.type === 'setLayerTransform')
      .map((s) => (s as { delta?: { x: number; y: number } }).delta);
    expect(sentDeltas).toEqual([
      { x: 5, y: 0 },
      { x: 3, y: 0 },
      { x: 7, y: 0 },
    ]);
  });

  it('M1 回帰：full モードで応答到着前の X → Y 連続入力で X が古い値へ巻き戻らない', async () => {
    const layer = makeLayer(16, {
      kind: 'image',
      offset: { x: 0, y: 0 },
      width: 100,
      height: 80,
    });
    const tree = makeTree([layer]);
    await openLayeredEditor(tree);
    selectTool('move');
    const req1 = makeDeferred<EditStepResultDto>();
    const req2 = makeDeferred<EditStepResultDto>();
    vi.mocked(stepEdit)
      .mockReset()
      .mockImplementationOnce(() => req1.promise)
      .mockImplementationOnce(() => req2.promise);

    render(<ToolSettings />);
    const xInput = screen.getByLabelText(t.layers.axes.x);
    const yInput = screen.getByLabelText(t.layers.axes.y);
    fireEvent.change(xInput, { target: { value: '50' } });
    fireEvent.change(yInput, { target: { value: '30' } });
    await act(async () => {
      req1.resolve(makeStepResult(tree, {}, { rev: 2 }, { rev: 2 }));
      await Promise.resolve();
    });
    await act(async () => {
      req2.resolve(makeStepResult(tree, {}, { rev: 3 }, { rev: 3 }));
      await Promise.resolve();
    });
    const sentOffsets = vi
      .mocked(stepEdit)
      .mock.calls.flatMap((c) => c[1] as EditStepDto[])
      .filter((s) => s.type === 'setLayerTransform')
      .map((s) => (s as { offset?: { x: number; y: number } }).offset);
    expect(sentOffsets).toEqual([
      { x: 50, y: 0 },
      { x: 50, y: 30 },
    ]);
  });

  it('m3 回帰：非表示の通過グループでも配下の移動可能子孫の合併矩形へフォールバックする', () => {
    const pt = makeLayer(40, {
      kind: 'passThroughGroup',
      visible: false,
      width: null,
      height: null,
    });
    const child = makeLayer(41, {
      kind: 'pixel',
      parent: 40,
      chain: { type: 'group', node: 40 },
      offset: { x: 12, y: 8 },
      width: 40,
      height: 30,
    });
    const target = resolveLayerTransformTarget(
      makeTree([pt, child]),
      { order: [], nodes: {}, outputs: [] },
      40,
    );
    expect(target.mode).toBe('moveOnly');
    if (target.mode === 'moveOnly') {
      expect(target.rect).toEqual({ x: 12, y: 8, w: 40, h: 30 });
    }
  });

  it('下流幾何操作あり時は描画・枠を安全拒否し、一時手のひら（Space）中は TransformOverlay が非表示になる', async () => {
    const px = makeLayer(10, { kind: 'pixel', indexInChain: 0, width: 80, height: 60 });
    const cropLayer = makeLayer(11, {
      kind: 'adjustment',
      standalone: true,
      indexInChain: 1,
      opName: 'image.crop',
      visible: true,
    });
    const cropNode: EditNodeDto = {
      id: 11,
      op: 'image.crop',
      v: 1,
      enabled: true,
      inputs: [{ from: 'node', id: 10 }],
      params: { rect: { x: 0, y: 0, w: 50, h: 50 } },
      log: null,
      meta: null,
    };
    const pxNode: EditNodeDto = {
      id: 10,
      op: 'layer.blend',
      v: 2,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
      log: null,
      meta: null,
    };
    const tree = makeTree([px, cropLayer]);
    await openLayeredEditor(tree, { nodes: [pxNode, cropNode] });
    selectLayer(10);
    selectTool('pen');
    expect(strokeStart([10, 10], false)).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.layers.paintBlocked.downstreamGeometry);

    selectTool('move');
    const { container, rerender } = render(
      <>
        <TransformOverlay />
        <ToolSettings />
      </>,
    );
    expect(container.querySelector('[role="group"][aria-label*="枠"]')).toBeNull();
    expect(screen.getByText(t.layers.transformDisabled.downstreamGeometry)).toBeInTheDocument();

    // 下流の image.crop を無効化すると枠が復活し、一時 Space 手のひら中は非表示になる
    act(() => {
      useEditorStore.setState((s) => ({
        doc: {
          ...s.doc,
          nodes: { ...s.doc.nodes, 11: { ...cropNode, enabled: false } },
        },
      }));
    });
    rerender(
      <>
        <TransformOverlay />
        <ToolSettings />
      </>,
    );
    expect(
      container.querySelector(`[role="group"][aria-label="${t.layers.transformFrame}"]`),
    ).not.toBeNull();

    act(() => {
      useImageStore.setState({ temporary: 'hand' });
    });
    rerender(
      <>
        <TransformOverlay />
        <ToolSettings />
      </>,
    );
    expect(
      container.querySelector(`[role="group"][aria-label="${t.layers.transformFrame}"]`),
    ).toBeNull();
  });
});

// ===== 5. 画素レイヤー描画ルーティング =====

describe('M22 段 5：画素レイヤー描画ルーティングと非レイヤー互換', () => {
  it('非レイヤー文書（0 ノード・全 standalone）では targetLayer なしで従来どおりメインチェーン末尾へ描画する', async () => {
    await openLayeredEditor(makeTree([]));
    selectTool('pen');
    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValue(makeStepResult(makeTree([])));

    expect(strokeStart([10, 10], false)).toBe(true);
    strokeEnd();
    await act(async () => {
      await Promise.resolve();
    });
    const steps = vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[];
    expect(steps[0]?.type).toBe('paint');
    expect('targetLayer' in steps[0]!).toBe(false);

    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValue(makeStepResult(makeTree([])));
    fillAt([12, 14]);
    await act(async () => {
      await Promise.resolve();
    });
    const fillSteps = vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[];
    expect(fillSteps[0]?.type).toBe('paint');
    expect('targetLayer' in fillSteps[0]!).toBe(false);
  });

  it('レイヤー文書：有効画素レイヤー（offset != 0・rgb8 出力上消しゴム含む）は targetLayer 付き送信、不可時は拒否＆通知し誤フォールバックしない', async () => {
    const px = makeLayer(20, { kind: 'pixel', offset: { x: 50, y: -20 }, width: 100, height: 80 });
    const img = makeLayer(21, { kind: 'image', width: 100, height: 80 });
    const lockedPx = makeLayer(22, { kind: 'pixel', locked: true });
    const hiddenGrp = makeLayer(23, { kind: 'isolatedGroup', visible: false });
    const hiddenChild = makeLayer(24, {
      kind: 'pixel',
      parent: 23,
      chain: { type: 'group', node: 23 },
      visible: true,
    });
    const tree = makeTree([px, img, lockedPx, hiddenGrp, hiddenChild]);
    // 背景 JPEG (rgb8) の上に透明画素レイヤーがあるケース
    await openLayeredEditor(tree, { viewOverrides: { format: 'rgb8' } });

    // 1. 有効な画素レイヤー（offset=(50,-20)）へキャンバス座標でペン・消しゴム・塗りつぶし
    selectLayer(20);
    selectTool('pen');
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    expect(strokeStart([25, 30], false)).toBe(true);
    strokeEnd();
    await act(async () => {
      await Promise.resolve();
    });
    const penStep = (vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[])[0]!;
    expect(penStep.type).toBe('paint');
    expect((penStep as { targetLayer?: number }).targetLayer).toBe(20);

    // 不透明 rgb8 出力上でも画素レイヤーには消しゴムが使える
    selectTool('eraser');
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    expect(strokeStart([25, 30], false)).toBe(true);
    strokeEnd();
    await act(async () => {
      await Promise.resolve();
    });
    expect(
      ((vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[])[0] as { targetLayer?: number })
        .targetLayer,
    ).toBe(20);

    selectTool('fill');
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    fillAt([30, 40]);
    await act(async () => {
      await Promise.resolve();
    });
    expect(
      ((vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[])[0] as { targetLayer?: number })
        .targetLayer,
    ).toBe(20);

    // 2. 画像レイヤー選択時は M23 から非破壊直接描画が許可され、グループ（23）選択時は拒否＋通知、stepEdit は呼ばれない
    selectLayer(21);
    selectTool('pen');
    vi.mocked(stepEdit).mockReset().mockResolvedValue(makeStepResult(tree));
    expect(strokeStart([10, 10], false)).toBe(true);
    strokeEnd();
    await act(async () => {
      await Promise.resolve();
    });
    expect(
      ((vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[])[0] as { targetLayer?: number })
        .targetLayer,
    ).toBe(21);

    selectLayer(23);
    selectTool('pen');
    vi.mocked(stepEdit).mockReset();
    expect(strokeStart([10, 10], false)).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.layers.paintBlocked.notPixel);
    expect(vi.mocked(stepEdit)).not.toHaveBeenCalled();

    // 3. ロック中画素レイヤー選択時は拒否＋通知
    selectLayer(22);
    useNoticeStore.getState().clear();
    expect(strokeStart([10, 10], false)).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.layers.paintBlocked.locked);

    // 4. 祖先グループ非表示の画素レイヤー選択時は拒否＋通知（fillAt も同様）
    selectLayer(24);
    useNoticeStore.getState().clear();
    fillAt([10, 10]);
    expect(useNoticeStore.getState().message).toBe(t.layers.paintBlocked.hidden);
    expect(vi.mocked(stepEdit)).not.toHaveBeenCalled();
  });

  it('C2 回帰：レイヤー文書の画素レイヤー仮描画はレイヤー矩形へクリップされ、消しゴムは背景へ destination-out を掛けない', async () => {
    // 1. モード分岐：非レイヤー文書は従来通り destination-out、レイヤー文書は eraseGuide / over
    expect(overlayMode({ tool: 'eraser', blend: 'over', indexed: false })).toBe('erase');
    expect(overlayMode({ tool: 'pen', blend: 'replace', indexed: false })).toBe('replace');
    expect(overlayMode({ tool: 'eraser', blend: 'over', indexed: false, layered: true })).toBe(
      'eraseGuide',
    );
    expect(overlayMode({ tool: 'pen', blend: 'replace', indexed: false, layered: true })).toBe(
      'over',
    );

    // 2. drawScene が eraseGuide で destination-out を呼ばず、非レイヤー erase では呼ぶことを確認
    const opsLayered: string[] = [];
    const opsFlat: string[] = [];
    const makeFakeCanvas = (ops: string[]) =>
      ({
        width: 200,
        height: 100,
        getContext: () => ({
          setTransform: vi.fn(),
          clearRect: vi.fn(),
          save: vi.fn(),
          restore: vi.fn(),
          beginPath: vi.fn(),
          rect: vi.fn(),
          clip: vi.fn(),
          putImageData: vi.fn(),
          drawImage: vi.fn(function (this: { globalCompositeOperation: string }) {
            ops.push(this.globalCompositeOperation);
          }),
          globalCompositeOperation: 'source-over',
          imageSmoothingEnabled: false,
          imageSmoothingQuality: 'high',
        }),
      }) as unknown as HTMLCanvasElement;

    const ovGuide = new StrokeOverlay(
      0,
      { x: 20, y: 10, w: 30, h: 20 },
      'eraseGuide',
      [255, 255, 255, 112],
    );
    ovGuide.plot(25, 15);
    // 枠外はクリップされて plot されない
    expect(ovGuide.plot(5, 5)).toBe(false);
    expect(ovGuide.pixelCount).toBe(1);
    const guideChunk = [...ovGuide.chunks.values()][0]!;
    drawScene(
      { canvas: makeFakeCanvas(opsLayered), checker: null },
      {
        width: 200,
        height: 100,
        colorSpace: 'srgb',
        clip: { x: 0, y: 0, w: 200, h: 100 },
        tiles: [],
        overlays: [
          {
            mode: 'eraseGuide',
            smoothing: false,
            chunks: [{ chunk: guideChunk, dx: 0, dy: 0, dw: 256, dh: 256 }],
          },
        ],
        checker: null,
      },
    );
    expect(opsLayered).toEqual(['source-over']);
    expect(opsLayered).not.toContain('destination-out');

    drawScene(
      { canvas: makeFakeCanvas(opsFlat), checker: null },
      {
        width: 200,
        height: 100,
        colorSpace: 'srgb',
        clip: { x: 0, y: 0, w: 200, h: 100 },
        tiles: [],
        overlays: [
          {
            mode: 'erase',
            smoothing: false,
            chunks: [{ chunk: guideChunk, dx: 0, dy: 0, dw: 256, dh: 256 }],
          },
        ],
        checker: null,
      },
    );
    expect(opsFlat).toEqual(['destination-out']);

    // 3. オフセット付き小寸法画素レイヤーの交差クリップ＆キャンバス外レイヤーの拒否
    const smallPx = makeLayer(25, {
      kind: 'pixel',
      offset: { x: 180, y: 10 },
      width: 50,
      height: 40,
    });
    const offscreenPx = makeLayer(26, {
      kind: 'pixel',
      offset: { x: 300, y: 10 },
      width: 40,
      height: 40,
    });
    const tree = makeTree([smallPx, offscreenPx]);
    expect(pixelLayerPaintBounds(tree, 25, { x: 0, y: 0, w: 200, h: 100 })).toEqual({
      x: 180,
      y: 10,
      w: 20,
      h: 40,
    });
    expect(pixelLayerPaintBounds(tree, 26, { x: 0, y: 0, w: 200, h: 100 })).toBeNull();

    await openLayeredEditor(tree);
    selectLayer(26);
    selectTool('pen');
    useNoticeStore.getState().clear();
    expect(strokeStart([10, 10], false)).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.layers.paintBlocked.outsideCanvas);
  });
});

// ===== 6. ライブラリからの画像レイヤー追加ピッカー（AddImageLayerSheet） =====

describe('M22 段 5：AddImageLayerSheet ピッカー・検索・確定・シート排他', () => {
  it('画像のみを一覧・検索し、追加確定で addImageLayer を送り新規レイヤーを自動選択、シート表示中は閉じる要求をブロックする', async () => {
    const baseLayer = makeLayer(10);
    const initialTree = makeTree([baseLayer]);
    await openLayeredEditor(initialTree);

    const imgA = makeItem(101, { title: '空の風景', ext: 'png', width: 1200, height: 800 });
    const audioX = makeItem(102, {
      title: 'BGM',
      ext: 'wav',
      kind: 'audio',
      width: null,
      height: null,
    });
    const imgB = makeItem(103, { title: '猫のスタンプ', ext: 'webp', width: 512, height: 512 });

    vi.mocked(queryIds).mockImplementation(async (_view, opts) => {
      const q = opts?.query ?? '';
      const ids = q.includes('猫') ? [103] : [101, 102, 103];
      return {
        ids: new Uint32Array(ids),
        aspects: new Uint16Array(ids.map(() => 1000)),
        groups: [],
      };
    });
    vi.mocked(getItems).mockImplementation(async (ids) =>
      [imgA, audioX, imgB].filter((it) => ids.includes(it.id)),
    );

    render(<EditorSheets />);
    act(() => {
      openAddImageLayerPicker({ target: { type: 'root' }, at: null });
    });

    // シート表示中はエディタ閉じる要求（‹ / ⌘W）がブロックされる（design.md L219）
    expect(await requestCloseEditor()).toBe(false);
    expect(useEditorStore.getState().phase).toBe('open');
    expect(closeEdit).not.toHaveBeenCalled();

    // C1 回帰：初回読み込みは SQL フィルタ 'type:image' を渡す
    const dialog = await screen.findByRole('dialog', { name: t.layers.addImageTitle });
    expect(vi.mocked(queryIds)).toHaveBeenCalledWith({ kind: 'all' }, { query: 'type:image' });
    expect(await within(dialog).findByText('空の風景')).toBeInTheDocument();
    expect(within(dialog).getByText('猫のスタンプ')).toBeInTheDocument();
    expect(within(dialog).queryByText('BGM')).toBeNull();

    // S-M3 回帰：listbox に冗長な tabIndex はなく、option がフォーカス可能
    const listbox = within(dialog).getByRole('listbox', { name: t.layers.addImageListLabel });
    expect(listbox).not.toHaveAttribute('tabindex');

    // 検索絞り込み（OR 優先順位保護の括弧付き 'type:image (猫)'）
    const search = within(dialog).getByRole('searchbox', { name: t.layers.addImageSearchLabel });
    fireEvent.change(search, { target: { value: '猫' } });
    await waitFor(() => {
      expect(within(dialog).queryByText('空の風景')).toBeNull();
    });
    expect(vi.mocked(queryIds)).toHaveBeenLastCalledWith(
      { kind: 'all' },
      { query: 'type:image (猫)' },
    );
    expect(buildImagePickerQuery('空 | 猫')).toBe('type:image (空 | 猫)');
    expect(within(dialog).getByText('猫のスタンプ')).toBeInTheDocument();

    // 確定：Step::AddImageLayer 送信＆応答の created で新規画像レイヤー（ID=42）を自動選択
    const newImageLayer = makeLayer(42, { kind: 'image', name: '猫のスタンプ', fixedInput: 1 });
    const updatedTree = makeTree([baseLayer, newImageLayer]);
    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValueOnce(
        makeStepResult(updatedTree, { created: [42] }, { rev: 2 }, { rev: 2, dirty: true }),
      );

    fireEvent.click(within(dialog).getByRole('button', { name: t.layers.addImageSubmit }));
    await waitFor(() => {
      expect(useEditorStore.getState().sheet).toBeNull();
    });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(1);
    expect(vi.mocked(stepEdit).mock.calls[0]![1]).toEqual([
      {
        type: 'addImageLayer',
        itemId: 103,
        target: { type: 'root' },
        at: null,
        name: null,
      },
    ]);
    await waitFor(() => {
      expect(useImageStore.getState().selectedLayerId).toBe(42);
    });

    // Escape でシートのみ閉じる（エディタは開いたまま）
    act(() => {
      openAddImageLayerPicker();
    });
    await screen.findByRole('dialog', { name: t.layers.addImageTitle });
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(useEditorStore.getState().sheet).toBeNull();
    expect(useEditorStore.getState().phase).toBe('open');
  });

  it('0 件空状態・エラー再読み込み・矢印移動＋Enter 確定が動く', async () => {
    await openLayeredEditor(makeTree([makeLayer(10)]));
    vi.mocked(queryIds).mockRejectedValueOnce(new Error('DB 読み込み失敗'));
    render(<EditorSheets />);
    act(() => {
      openAddImageLayerPicker();
    });
    const dialog = await screen.findByRole('dialog', { name: t.layers.addImageTitle });
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('DB 読み込み失敗');

    // 再読み込み → 空状態
    vi.mocked(queryIds).mockResolvedValueOnce({
      ids: new Uint32Array([]),
      aspects: new Uint16Array([]),
      groups: [],
    });
    fireEvent.click(within(dialog).getByRole('button', { name: t.layers.addImageRetry }));
    expect(await within(dialog).findByText(t.layers.addImageEmpty)).toBeInTheDocument();

    // 2 件返る状態にして、矢印キー ↓ で 2 件目を選び Enter で確定
    const img1 = makeItem(201, { title: '背景素材', ext: 'png', width: 400, height: 300 });
    const img2 = makeItem(202, { title: '前景ロゴ', ext: 'webp', width: 128, height: 128 });
    vi.mocked(queryIds).mockResolvedValueOnce({
      ids: new Uint32Array([201, 202]),
      aspects: new Uint16Array([1333, 1000]),
      groups: [],
    });
    vi.mocked(getItems).mockResolvedValueOnce([img1, img2]);
    // 検索入力クリアではなく一度閉じて開き直す
    fireEvent.keyDown(document, { key: 'Escape' });
    act(() => {
      openAddImageLayerPicker({ target: { type: 'root' }, at: 0 });
    });
    const dialog2 = await screen.findByRole('dialog', { name: t.layers.addImageTitle });
    expect(await within(dialog2).findByText('前景ロゴ')).toBeInTheDocument();
    const search2 = within(dialog2).getByRole('searchbox', { name: t.layers.addImageSearchLabel });
    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValueOnce(
        makeStepResult(makeTree([makeLayer(10), makeLayer(55, { kind: 'image' })]), {
          created: [55],
        }),
      );
    fireEvent.keyDown(search2, { key: 'ArrowDown' });
    fireEvent.keyDown(search2, { key: 'Enter' });
    await waitFor(() => {
      expect(useEditorStore.getState().sheet).toBeNull();
    });
    expect(vi.mocked(stepEdit).mock.calls[0]![1]).toEqual([
      {
        type: 'addImageLayer',
        itemId: 202,
        target: { type: 'root' },
        at: 0,
        name: null,
      },
    ]);
  });

  it('C1 回帰：ページ上限を超えるライブラリでは 1 回の getItems で初期表示し「さらに読み込む」で追記取得する', async () => {
    await openLayeredEditor(makeTree([makeLayer(10)]));
    const total = IMAGE_PICKER_PAGE_SIZE + 5;
    const allIds = Array.from({ length: total }, (_, i) => i + 1);
    vi.mocked(queryIds).mockResolvedValueOnce({
      ids: new Uint32Array(allIds),
      aspects: new Uint16Array(allIds.map(() => 1000)),
      groups: [],
    });
    vi.mocked(getItems).mockImplementation(async (ids) =>
      ids.map((id) => makeItem(id, { title: `画像 ${id}` })),
    );

    render(<EditorSheets />);
    act(() => {
      openAddImageLayerPicker();
    });
    const dialog = await screen.findByRole('dialog', { name: t.layers.addImageTitle });
    expect(await within(dialog).findByText('画像 1')).toBeInTheDocument();
    expect(vi.mocked(getItems)).toHaveBeenCalledTimes(1);
    expect(vi.mocked(getItems).mock.calls[0]![0]).toHaveLength(IMAGE_PICKER_PAGE_SIZE);

    const moreBtn = within(dialog).getByRole('button', {
      name: t.layers.addImageLoadMore('5'),
    });
    // 同期連打でも二重取得・重複行追加にならないこと（R2-m1）
    fireEvent.click(moreBtn);
    fireEvent.click(moreBtn);
    expect(await within(dialog).findByText(`画像 ${total}`)).toBeInTheDocument();
    expect(vi.mocked(getItems)).toHaveBeenCalledTimes(2);
    expect(within(dialog).getAllByRole('option')).toHaveLength(total);
    expect(within(dialog).queryByRole('button', { name: /さらに読み込む/ })).toBeNull();
  });

  it('R2-M1 回帰：生 { code, message } reject で "[object Object]" にならず日本語メッセージを表示し、検索語修正で正常復帰する', async () => {
    await openLayeredEditor(makeTree([makeLayer(10)]));
    const imgOk = makeItem(301, { title: '復帰後の画像', ext: 'png', width: 640, height: 480 });
    vi.mocked(queryIds).mockImplementation(async (_view, opts) => {
      if (opts?.query === 'type:image (foo ()') {
        throw { code: 'InvalidQuery', message: '「)」で閉じていません' };
      }
      return {
        ids: new Uint32Array([301]),
        aspects: new Uint16Array([1333]),
        groups: [],
      };
    });
    vi.mocked(getItems).mockResolvedValue([imgOk]);

    render(<EditorSheets />);
    act(() => {
      openAddImageLayerPicker();
    });
    const dialog = await screen.findByRole('dialog', { name: t.layers.addImageTitle });
    expect(await within(dialog).findByText('復帰後の画像')).toBeInTheDocument();

    const search = within(dialog).getByRole('searchbox', { name: t.layers.addImageSearchLabel });
    fireEvent.change(search, { target: { value: 'foo (' } });
    const alert = await within(dialog).findByRole('alert');
    expect(alert).toHaveTextContent('「)」で閉じていません');
    expect(alert.textContent).not.toContain('[object Object]');

    fireEvent.change(search, { target: { value: '復帰' } });
    expect(await within(dialog).findByText('復帰後の画像')).toBeInTheDocument();
    expect(within(dialog).queryByRole('alert')).toBeNull();
  });

  it('M25 C2 回帰：effectsPad 付き通常レイヤーと ClippedBase の移動・数値入力で (+padL, +padT) テレポートしない', async () => {
    // 1. 通常レイヤー：本体 (60, 40, 100x80)、effectsPad = [20, 15, 20, 15]
    //    → Rust の layer.offset = (40, 25)、width = 140、height = 110
    const fxLayer = makeLayer(31, {
      kind: 'shape',
      clippedBase: false,
      offset: { x: 40, y: 25 },
      width: 140,
      height: 110,
      effectsNode: 32,
      effectsEnabled: true,
      effectsPad: [20, 15, 20, 15],
    });
    expect(layerBodyOffset(fxLayer)).toEqual({ x: 60, y: 40 });
    expect(layerBodyDims(fxLayer)).toEqual({ w: 100, h: 80 });
    expect(bodyLocalToBlendOffset(fxLayer, { x: 65, y: 42 })).toEqual({ x: 45, y: 27 });

    const tree = makeTree([fxLayer]);
    const target = resolveLayerTransformTarget(tree, { order: [], nodes: {}, outputs: [] }, 31);
    expect(target.mode).toBe('full');
    if (target.mode === 'full') {
      expect(target.rect).toEqual({ x: 60, y: 40, w: 100, h: 80 });
    }

    // 数値入力で X=70（本体 +10px）→ blend.offset は 70 - 20 = 50, Y は 40 - 15 = 25 を送る（テレポート 0）
    await openLayeredEditor(tree);
    selectTool('move');
    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValue(makeStepResult(tree, {}, { rev: 2 }, { rev: 2 }));

    const { unmount } = render(<ToolSettings />);
    const xInput = screen.getByLabelText(t.layers.axes.x);
    fireEvent.change(xInput, { target: { value: '70' } });
    await waitFor(() => {
      expect(stepEdit).toHaveBeenCalled();
    });
    const fieldStep = vi
      .mocked(stepEdit)
      .mock.calls.flatMap((c) => c[1] as EditStepDto[])
      .find((s) => s.type === 'setLayerTransform');
    expect(fieldStep).toEqual({
      type: 'setLayerTransform',
      layer: 31,
      offset: { x: 50, y: 25 },
      commitMode: 'merge',
    });
    unmount();

    // TransformOverlay ドラッグ：+10px 右・+5px 下 → 本体 (70, 45) → blend.offset = (50, 30)
    await closeEditor();
    await openLayeredEditor(tree);
    // M27-1 スナップ既定 ON：effectsPad 座標変換の純粋移動量を検証するため一時 OFF
    useToolStore.getState().setSnapEnabled(false);
    selectTool('move');
    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValue(makeStepResult(tree, {}, { rev: 2 }, { rev: 2 }));
    const ctrl = editorController()!;
    ctrl.resize(400, 300, 1);
    const { container } = render(<TransformOverlay />);
    const overlay = container.querySelector<HTMLDivElement>('[role="group"]')!;
    const box = container.querySelector<HTMLDivElement>('[data-handle="move"]')!;
    overlay.setPointerCapture = vi.fn();
    overlay.releasePointerCapture = vi.fn();
    box.setPointerCapture = vi.fn();
    box.releasePointerCapture = vi.fn();
    overlay.getBoundingClientRect = () =>
      ({
        left: 0,
        top: 0,
        right: 400,
        bottom: 300,
        width: 400,
        height: 300,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }) as DOMRect;

    const z = ctrl.transform.zoom;
    const sx = (ix: number) => ctrl.transform.ox + ix * z;
    const sy = (iy: number) => ctrl.transform.oy + iy * z;
    fireEvent.pointerDown(box, { button: 0, pointerId: 1, clientX: sx(80), clientY: sy(60) });
    fireEvent.pointerMove(box, { pointerId: 1, clientX: sx(90), clientY: sy(65) });
    fireEvent.pointerUp(box, { pointerId: 1, clientX: sx(90), clientY: sy(65) });
    await waitFor(() => {
      const steps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(steps.some((s) => s.type === 'setLayerTransform' && s.commitMode === 'step')).toBe(
        true,
      );
    });
    const commitDrag = vi
      .mocked(stepEdit)
      .mock.calls.flatMap((c) => c[1] as EditStepDto[])
      .find((s) => s.type === 'setLayerTransform' && s.commitMode === 'step');
    expect(commitDrag).toEqual({
      type: 'setLayerTransform',
      layer: 31,
      offset: { x: 50, y: 30 },
      commitMode: 'step',
    });

    // 1b. M27-1 既定スナップ ON 時の対検証：本体上端 y=45（キャンバス中央 50 から 5px）が y=50 へ吸着し blend.offset.y=35（50 - padT 15）を送る
    useToolStore.getState().setSnapEnabled(true);
    vi.mocked(stepEdit)
      .mockReset()
      .mockResolvedValue(makeStepResult(tree, {}, { rev: 3 }, { rev: 3 }));
    fireEvent.pointerDown(box, { button: 0, pointerId: 2, clientX: sx(80), clientY: sy(60) });
    fireEvent.pointerMove(box, { pointerId: 2, clientX: sx(90), clientY: sy(65) });
    fireEvent.pointerUp(box, { pointerId: 2, clientX: sx(90), clientY: sy(65) });
    await waitFor(() => {
      const steps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(steps.some((s) => s.type === 'setLayerTransform' && s.commitMode === 'step')).toBe(
        true,
      );
    });
    const snappedCommit = vi
      .mocked(stepEdit)
      .mock.calls.flatMap((c) => c[1] as EditStepDto[])
      .find((s) => s.type === 'setLayerTransform' && s.commitMode === 'step');
    expect(snappedCommit).toEqual({
      type: 'setLayerTransform',
      layer: 31,
      offset: { x: 50, y: 35 },
      commitMode: 'step',
    });

    // 2. ClippedBase レイヤー：offset は l0_place.offset（本体位置そのまま）・width/height も本体寸法
    const cbLayer = makeLayer(41, {
      kind: 'shape',
      clippedBase: true,
      offset: { x: 60, y: 40 },
      width: 100,
      height: 80,
      effectsNode: 42,
      effectsEnabled: true,
      effectsPad: [20, 15, 20, 15],
    });
    expect(layerBodyOffset(cbLayer)).toEqual({ x: 60, y: 40 });
    expect(layerBodyDims(cbLayer)).toEqual({ w: 100, h: 80 });
    expect(bodyLocalToBlendOffset(cbLayer, { x: 75, y: 48 })).toEqual({ x: 75, y: 48 });
  });
});
