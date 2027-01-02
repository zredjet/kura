import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Menu } from '../../../components/Menu/Menu';
import { useMenuStore } from '../../../components/Menu/menuStore';
import { editor } from '../../../i18n/ja/editor';
import { saveRecipe } from '../../../i18n/ja/workflows/recipes';
import { pickPsdSaveLocation } from '../../../ipc/dialogs';
import {
  cancelExportEditPsd,
  closeEdit,
  discardEditDraft,
  type EditImageView,
  type EditLayerSummaryDto,
  type EditLayerTreeDto,
  type EditNodeDto,
  type EditOpenedDto,
  type EditPsdExportedDto,
  type EditStatusDto,
  type EditStepResultDto,
  exportEditPsd,
  layerThumbEdit,
  maskViewEdit,
  openEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { revealPath } from '../../../ipc/library';
import { useNoticeStore } from '../../../stores/noticeStore';
import { SaveRecipeSheet } from '../../recipes/SaveRecipeSheet';
import { Editor } from '../Editor';
import { handleEditorKey } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { closeEditor, type EditorDoc, useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import { ImageFloatingEditor } from './ImageFloatingEditor';
import { ImageLayersPanel } from './ImageLayersPanel';
import { ImageOps } from './ImageParts';
import { openFloatingEditor, selectLayer, setImageRightTab, useImageStore } from './imageStore';
import {
  clearLayerThumbCache,
  LayerThumbnail,
  MAX_LAYER_THUMB_CONCURRENCY,
} from './LayerThumbnail';
import {
  BLEND_MODE_GROUPS,
  buildVisibleLayerRows,
  canFlattenLayers,
  canGroupLayers,
  canMergeDown,
  canMergeLayers,
  canMoveLayer,
  canRemoveLayer,
  canToggleClip,
  canUngroupLayer,
  computeLayerDropTarget,
  MAX_LAYER_DEPTH,
} from './layerTree';
import { clearMaskThumbCache } from './MaskThumbnail';
import { DEFAULT_TOOLS, useToolStore } from './toolStore';

vi.mock('../../../ipc/dialogs', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/dialogs')>()),
  pickPsdSaveLocation: vi.fn(),
}));

vi.mock('../../../ipc/library', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/library')>()),
  revealPath: vi.fn(async () => undefined),
}));

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  closeEdit: vi.fn(async () => undefined),
  discardEditDraft: vi.fn(async () => true),
  listEditFormats: vi.fn(async () => ({ current: 'png', formats: [] })),
  listPendingSaves: vi.fn(async () => []),
  histogramEdit: vi.fn(async () => null),
  layerThumbEdit: vi.fn(async () => ({ type: 'superseded' as const })),
  maskViewEdit: vi.fn(async () => ({ type: 'superseded' as const })),
  exportEditPsd: vi.fn(),
  cancelExportEditPsd: vi.fn(async () => undefined),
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
    title: `layered-${id}`,
    ext: 'psd',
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
    v: 1,
    enabled: true,
    inputs: [{ from: 'input', id: 0 }],
    params: {},
    log: null,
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

function makeView(layers: EditLayerTreeDto, overrides: Partial<EditImageView> = {}): EditImageView {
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
  layers: EditLayerTreeDto,
  doc: EditorDoc,
  overrides: Partial<EditStepResultDto> = {},
  viewOverrides: Partial<EditImageView> = {},
  statusOverrides: Partial<EditStatusDto> = {},
): EditStepResultDto {
  const rev = statusOverrides.rev ?? viewOverrides.rev ?? 2;
  return {
    status: makeStatus({ rev, head: rev, canUndo: true, dirty: true, ...statusOverrides }),
    doc: {
      base: null,
      order: doc.order,
      nodes: doc.order.map((id) => doc.nodes[id]!).filter(Boolean),
      outputs: doc.outputs,
    },
    view: { type: 'shown', view: makeView(layers, { rev, ...viewOverrides }) },
    selection: null,
    created: [],
    rejected: null,
    notices: [],
    ...overrides,
  };
}

const TEST_SESSION = '0123456789abcdef';

function makeOpened(
  layers: EditLayerTreeDto,
  doc: EditorDoc,
  overrides: Partial<EditOpenedDto> = {},
): EditOpenedDto {
  return {
    session: TEST_SESSION,
    itemId: 1,
    baseVersion: 0,
    source: { kind: 'image', width: 400, height: 300, frames: 1, format: 'rgba8', audio: null },
    originalFormat: 'psd',
    pixelArt: false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: makeStepResult(
      layers,
      doc,
      {},
      { rev: 1 },
      { rev: 1, head: 1, canUndo: false, dirty: false },
    ),
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
    ...overrides,
  };
}

function makeLayerTree(layers: EditLayerSummaryDto[]): EditLayerTreeDto {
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
  };
}

/** テスト用の代表的な多層レイヤーツリー（基底画素＋クリップ調整＋マスク付き調整＋グループ＋子画像）。 */
function sampleLayerFixture(): { layers: EditLayerTreeDto; doc: EditorDoc } {
  const base = makeLayer(10, {
    kind: 'pixel',
    name: '背景',
    indexInChain: 0,
    clippedBase: true,
    paintNode: 9,
  });
  const clipAdj = makeLayer(20, {
    kind: 'adjustment',
    name: null,
    indexInChain: 0,
    parent: 10,
    depth: 1,
    chain: { type: 'clip', node: 10 },
    clipped: true,
    opNode: 19,
    opName: 'adjust.exposure',
    paintNode: null,
    width: null,
    height: null,
  });
  const maskedAdj = makeLayer(30, {
    kind: 'adjustment',
    name: '明るさ補正',
    indexInChain: 1,
    mode: 'multiply',
    opacity: 0.8,
    hasMask: true,
    maskNode: 28,
    opNode: 29,
    opName: 'adjust.exposure',
    paintNode: null,
    width: null,
    height: null,
  });
  const group = makeLayer(40, {
    kind: 'passThroughGroup',
    name: '人物',
    mode: 'passThrough',
    indexInChain: 2,
    paintNode: null,
  });
  const childImg = makeLayer(50, {
    kind: 'image',
    name: 'キャラ.png',
    indexInChain: 0,
    parent: 40,
    depth: 1,
    chain: { type: 'group', node: 40 },
    fixedInput: 1,
    paintNode: null,
  });
  const layers = makeLayerTree([base, clipAdj, maskedAdj, group, childImg]);
  const doc: EditorDoc = {
    order: [9, 10, 19, 20, 28, 29, 30, 40, 50],
    nodes: {
      9: makeNode(9, 'paint.actions'),
      10: makeNode(10, 'layer.blend', { v: 2, params: { mode: 'normal', opacity: 1 } }),
      19: makeNode(19, 'adjust.exposure', { params: { exposure: 0.5 } }),
      20: makeNode(20, 'layer.blend', { v: 2, params: { mode: 'normal', opacity: 1 } }),
      28: makeNode(28, 'mask.refine', { params: { feather: 4, morph: 2, invert: false } }),
      29: makeNode(29, 'adjust.exposure', { params: { exposure: 1.0 } }),
      30: makeNode(30, 'layer.blend', { v: 2, params: { mode: 'multiply', opacity: 0.8 } }),
      40: makeNode(40, 'layer.blend', { v: 2, params: { mode: 'normal', opacity: 1 } }),
      50: makeNode(50, 'layer.blend', {
        v: 2,
        inputs: [
          { from: 'node', id: 40 },
          { from: 'input', id: 1 },
        ],
        params: { mode: 'normal', opacity: 1 },
      }),
    },
    outputs: [
      {
        id: 0,
        from: { from: 'node', id: 50 },
        format: { type: 'keep' },
        quantize: null,
        expand: { type: 'one' },
      },
    ],
  };
  return { layers, doc };
}

async function openSampleEditor(
  overrides: Partial<EditOpenedDto> = {},
  fixture = sampleLayerFixture(),
) {
  const opened = makeOpened(fixture.layers, fixture.doc, overrides);
  vi.mocked(openEdit).mockResolvedValueOnce(opened);
  vi.mocked(stepEdit).mockImplementation(async () => makeStepResult(fixture.layers, fixture.doc));
  vi.mocked(viewEdit).mockImplementation(async () =>
    makeStepResult(
      fixture.layers,
      fixture.doc,
      {},
      { rev: 1 },
      { rev: 1, head: 1, canUndo: false, dirty: false },
    ),
  );
  await openEditor(makeItem(1));
  await waitFor(() => expect(useEditorStore.getState().phase).toBe('open'));
  return fixture;
}

describe('M22 段 6：layerTree 純粋関数', () => {
  it('表示順は上＝前面・下＝背面、クリップ子は基底の上、グループ子は下にインデント、折りたたみや非可視伝播が正確', () => {
    const { layers, doc } = sampleLayerFixture();
    // グループ 40 を非可視にすると子 50 も effectiveVisible = false
    const hiddenGroupLayers: EditLayerTreeDto = {
      ...layers,
      layers: layers.layers.map((l) => (l.id === 40 ? { ...l, visible: false } : l)),
    };
    const expanded = buildVisibleLayerRows(hiddenGroupLayers, new Set(), doc);
    expect(expanded.map((r) => [r.layer.id, r.visualDepth, r.effectiveVisible])).toEqual([
      [40, 0, false], // 最前面グループ
      [50, 1, false], // グループ子（インデント 1・親非可視を継承）
      [30, 0, true], // マスク付き調整
      [20, 0, true], // クリップ子は基底 10 の上（前面側）
      [10, 0, true], // 最背面基底
    ]);

    // グループ 40 を折りたたむと子 50 が一覧から隠れる
    const collapsed = buildVisibleLayerRows(hiddenGroupLayers, new Set([40]), doc);
    expect(collapsed.map((r) => r.layer.id)).toEqual([40, 30, 20, 10]);
  });

  it('操作可否ガード（Clip・Group・Ungroup・Remove・MergeDown・MergeLayers・Flatten・深さ 64・循環 D&D）が Rust 規則と 1:1 一致', () => {
    const { layers } = sampleLayerFixture();
    const byId = (id: number) => layers.layers.find((l) => l.id === id)!;

    // canToggleClip：最背面 10 は不可、既にクリップ中の 20 は解除可、基底 10 の上の 30 はクリップ可、通過グループ 40 は不可
    expect(canToggleClip(layers, byId(10))).toBe(false);
    expect(canToggleClip(layers, byId(20))).toBe(true);
    expect(canToggleClip(layers, byId(30))).toBe(true);
    expect(canToggleClip(layers, byId(40))).toBe(false);

    // canGroupLayers：同一チェーン（30 と 40）は可、異チェーン（30 と 50）は不可
    expect(canGroupLayers(layers, [30, 40])).toBe(true);
    expect(canGroupLayers(layers, [30, 50])).toBe(false);

    // canUngroupLayer：通過グループ 40 は可、リサイズ付き独立グループは不可
    expect(canUngroupLayer(layers, byId(40))).toBe(true);
    expect(
      canUngroupLayer(layers, {
        ...byId(40),
        kind: 'isolatedGroup',
        resizeNode: 999,
      }),
    ).toBe(false);

    // canRemoveLayer：配下の子 50 がロック中なら親グループ 40 も削除不可
    const lockedChildTree: EditLayerTreeDto = {
      ...layers,
      layers: layers.layers.map((l) => (l.id === 50 ? { ...l, locked: true } : l)),
    };
    expect(
      canRemoveLayer(
        lockedChildTree,
        lockedChildTree.layers.find((l) => l.id === 40)!,
      ),
    ).toBe(false);

    // canMergeDown / canMergeLayers / canFlattenLayers：Rust 規則と 1:1 一致（レシピモードではすべて不可）
    // Root 先頭 10 はケース A（背景へ結合）で可、グループ内先頭 50・クリップ子 20 は不可
    expect(canMergeDown(layers, byId(30), false)).toBe(true);
    expect(canMergeDown(layers, byId(10), false)).toBe(true);
    expect(canMergeDown(layers, byId(50), false)).toBe(false);
    expect(canMergeDown(layers, byId(20), false)).toBe(false);
    expect(canMergeDown(layers, byId(30), true)).toBe(false);
    // canMergeLayers：同一チェーンの画素・画像・独立グループ同士のみ可（調整・通過グループは不可）
    const mergeableTree = makeLayerTree([
      makeLayer(10, { kind: 'pixel', indexInChain: 0 }),
      makeLayer(11, { kind: 'image', indexInChain: 1 }),
    ]);
    expect(canMergeLayers(mergeableTree, [10, 11], false)).toBe(true);
    expect(canMergeLayers(layers, [30, 40], false)).toBe(false);
    expect(canMergeLayers(mergeableTree, [10], false)).toBe(false);
    expect(canMergeLayers(mergeableTree, [10, 11], true)).toBe(false);
    expect(canFlattenLayers(layers, false)).toBe(true);
    expect(canFlattenLayers(layers, true)).toBe(false);
    expect(canFlattenLayers(lockedChildTree, false)).toBe(false);

    // canMoveLayer：親グループ 40 を自分の子孫（group 40 自身）へ移動する循環は拒否
    expect(canMoveLayer(layers, 40, { type: 'group', node: 40 }, 0)).toBe(false);

    // MAX_LAYER_DEPTH (64) 上限：depth = 63 のグループ内へ移動すると 64 になるため拒否
    const deepGroup = makeLayer(900, { kind: 'isolatedGroup', depth: MAX_LAYER_DEPTH - 1 });
    const leaf = makeLayer(901, { kind: 'pixel', depth: 0 });
    const deepTree = makeLayerTree([deepGroup, leaf]);
    expect(canMoveLayer(deepTree, 901, { type: 'group', node: 900 }, 0)).toBe(false);
  });

  it('computeLayerDropTarget がグループ中央 into・同一チェーン切り離し後 at・循環ブロックを計算する', () => {
    const { layers, doc } = sampleLayerFixture();
    const rows = buildVisibleLayerRows(layers, new Set(), doc);
    // rows: [0: 40(group), 1: 50(childImg), 2: 30(maskedAdj), 3: 20(clipAdj), 4: 10(base)]

    // 30 をグループ 40 の中央（ratio 0.5）へドロップ → group 40 末尾（at = 1）へ into
    const intoGroup = computeLayerDropTarget(rows, layers, 30, 0, 0.5);
    expect(intoGroup).toEqual({
      target: { type: 'group', node: 40 },
      at: 1,
      indicator: { rowIndex: 0, kind: 'into' },
    });

    // 30（root index 1）を最前面 40（root index 2）の上端（ratio 0.1）へドロップ → 切り離し後の末尾 at = 2
    const toTop = computeLayerDropTarget(rows, layers, 30, 0, 0.1);
    expect(toTop).toEqual({
      target: { type: 'root' },
      at: 2,
      indicator: { rowIndex: 0, kind: 'before' },
    });

    // 親グループ 40 を子 50 の位置へドロップ → 循環拒否で null
    expect(computeLayerDropTarget(rows, layers, 40, 1, 0.5)).toBeNull();
  });

  it('C1 & m4：ClippedBase 上半分は Clip(base) at=0、非最上位クリップ子の誤フォールバック禁止、非調整 standalone・親グループロック Unclip 拒否', () => {
    const base = makeLayer(10, { kind: 'pixel', indexInChain: 0, clippedBase: true });
    const clip0 = makeLayer(20, {
      kind: 'adjustment',
      indexInChain: 0,
      parent: 10,
      depth: 1,
      chain: { type: 'clip', node: 10 },
      clipped: true,
      opNode: 19,
      opName: 'adjust.exposure',
    });
    const clip1 = makeLayer(21, {
      kind: 'pixel',
      indexInChain: 1,
      parent: 10,
      depth: 1,
      chain: { type: 'clip', node: 10 },
      clipped: true,
    });
    const ptGroup = makeLayer(30, {
      kind: 'passThroughGroup',
      mode: 'passThrough',
      indexInChain: 1,
    });
    const freePx = makeLayer(40, { kind: 'pixel', indexInChain: 2 });
    const standaloneFlip = makeLayer(50, {
      kind: 'adjustment',
      indexInChain: 3,
      standalone: true,
      opNode: 50,
      opName: 'image.flip',
    });
    const tree = makeLayerTree([base, clip0, clip1, ptGroup, freePx, standaloneFlip]);
    const doc: EditorDoc = { order: [], nodes: {}, outputs: [] };
    const rows = buildVisibleLayerRows(tree, new Set(), doc);
    // rows: [0:50(flip), 1:40(freePx), 2:30(ptGroup), 3:21(clip1 最上位), 4:20(clip0 非最上位), 5:10(base)]
    const idxBase = rows.findIndex((r) => r.layer.id === 10);
    const idxClip0 = rows.findIndex((r) => r.layer.id === 20);

    // 1. ClippedBase(10) 上半分へ通常レイヤー(40)をドロップ → Clip(10) の最背面端 at = 0（視覚青線と一致）
    expect(computeLayerDropTarget(rows, tree, 40, idxBase, 0.2)).toEqual({
      target: { type: 'clip', node: 10 },
      at: 0,
      indicator: { rowIndex: idxBase, kind: 'before' },
    });
    // ClippedBase(10) 上半分へ PassThroughGroup(30) は Clip 不可のため null（親チェーンへワープしない）
    expect(computeLayerDropTarget(rows, tree, 30, idxBase, 0.2)).toBeNull();
    // Clip0(20) 自身を Base(10) 上半分へドラッグ → 既に Clip(10) index=0 のため noop (null) で上に飛び出さない
    expect(computeLayerDropTarget(rows, tree, 20, idxBase, 0.2)).toBeNull();

    // 2. PassThroughGroup(30) を非最上位クリップ子 Clip0(20) 上半分へドロップ → 誤フォールバック禁止で null
    expect(computeLayerDropTarget(rows, tree, 30, idxClip0, 0.2)).toBeNull();
    // 最上位クリップ子 Clip1(21) 上半分のみ、視覚位置が基底直上と一致するため root 側へ安全フォールバック
    const pt0 = makeLayer(64, { kind: 'passThroughGroup', mode: 'passThrough', indexInChain: 0 });
    const freeBase = makeLayer(60, { kind: 'pixel', indexInChain: 1, clippedBase: true });
    const pt2 = makeLayer(61, { kind: 'passThroughGroup', mode: 'passThrough', indexInChain: 2 });
    const c0 = makeLayer(62, {
      kind: 'pixel',
      indexInChain: 0,
      parent: 60,
      depth: 1,
      chain: { type: 'clip', node: 60 },
      clipped: true,
    });
    const c1 = makeLayer(63, {
      kind: 'pixel',
      indexInChain: 1,
      parent: 60,
      depth: 1,
      chain: { type: 'clip', node: 60 },
      clipped: true,
    });
    const tree2 = makeLayerTree([pt0, freeBase, pt2, c0, c1]);
    const rows2 = buildVisibleLayerRows(tree2, new Set(), doc);
    const idxC0 = rows2.findIndex((r) => r.layer.id === 62);
    const idxC1 = rows2.findIndex((r) => r.layer.id === 63);
    expect(computeLayerDropTarget(rows2, tree2, 64, idxC0, 0.2)).toBeNull();
    // pt0 (root idx=0) を freeBase (root idx=1) 直上へ移動 → rawAt = 2 → 切り離し後 at = 1
    expect(computeLayerDropTarget(rows2, tree2, 64, idxC1, 0.2)).toEqual({
      target: { type: 'root' },
      at: 1,
      indicator: { rowIndex: idxC1, kind: 'before' },
    });

    // 3. m4：非 adjust/filter の standalone（image.flip）は Clip 不可
    expect(canToggleClip(tree, standaloneFlip)).toBe(false);
    expect(canMoveLayer(tree, 50, { type: 'clip', node: 10 }, 0)).toBe(false);

    // 4. m4：ロックされた親グループ内の基底にクリップされた子は Unclip 不可
    const lockedParent = makeLayer(70, { kind: 'isolatedGroup', locked: true, indexInChain: 0 });
    const baseInLocked = makeLayer(71, {
      kind: 'pixel',
      parent: 70,
      depth: 1,
      chain: { type: 'group', node: 70 },
      indexInChain: 0,
      clippedBase: true,
    });
    const childInLocked = makeLayer(72, {
      kind: 'pixel',
      parent: 71,
      depth: 2,
      chain: { type: 'clip', node: 71 },
      indexInChain: 0,
      clipped: true,
    });
    const lockedParentTree = makeLayerTree([lockedParent, baseInLocked, childInLocked]);
    expect(canToggleClip(lockedParentTree, childInLocked)).toBe(false);
  });
});

describe('M22 段 6：右パネル［レイヤー｜操作］・案 L4 フローティング編集パネル・レイヤー操作 UI', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(layerThumbEdit).mockReset();
    vi.mocked(layerThumbEdit).mockResolvedValue({ type: 'superseded' });
    clearLayerThumbCache();
    clearMaskThumbCache();
    useMenuStore.getState().close();
    useNoticeStore.setState({ message: null, action: null });
    useToolStore.setState({ ...DEFAULT_TOOLS });
    useImageStore.setState({
      rightTab: 'ops',
      selectedLayerId: null,
      selectedLayerIds: [],
      collapsedLayerGroups: [],
      floatingEditor: null,
      selection: null,
      nodeMaskOverlay: null,
      maskPaintMode: null,
    });
  });

  afterEach(async () => {
    useMenuStore.getState().close();
    await closeEditor();
    clearLayerThumbCache();
    clearMaskThumbCache();
    document.body.innerHTML = '';
  });

  it('layersUnfolded: true で開くと自動で「レイヤー」タブになり、WAI-ARIA キー操作で［レイヤー｜操作］を切り替えられ、複数フレーム時はタブを隠す', async () => {
    await openSampleEditor({ layersUnfolded: true });
    expect(useImageStore.getState().rightTab).toBe('layers');

    render(<ImageOps />);
    const layersTab = screen.getByRole('tab', { name: new RegExp(t.layers.tabLayers) });
    const opsTab = screen.getByRole('tab', { name: new RegExp(t.layers.tabOps) });
    expect(layersTab).toHaveAttribute('aria-selected', 'true');
    expect(opsTab).toHaveAttribute('aria-selected', 'false');

    // ArrowRight で操作タブへ切替＋フォーカス移動
    layersTab.focus();
    fireEvent.keyDown(layersTab, { key: 'ArrowRight' });
    expect(useImageStore.getState().rightTab).toBe('ops');
    expect(opsTab).toHaveAttribute('aria-selected', 'true');
    expect(document.activeElement).toBe(opsTab);

    // Home でレイヤータブへ戻る
    fireEvent.keyDown(opsTab, { key: 'Home' });
    expect(useImageStore.getState().rightTab).toBe('layers');
    expect(layersTab).toHaveAttribute('aria-selected', 'true');

    // 複数フレーム画像では 2 タブを出さない
    act(() => {
      useEditorStore.setState({
        source: {
          kind: 'frames',
          width: 400,
          height: 300,
          frames: 4,
          format: 'rgba8',
          audio: null,
        },
      });
    });
    expect(
      screen.queryByRole('tablist', { name: t.layers.panelTabsLabel }),
    ).not.toBeInTheDocument();
  });

  it('案 L4 フローティング編集パネル：調整＋マスクの WAI-ARIA タブ、ロック保護、× / Escape / ⌘I / ops タブ / 削除で自動クローズ、バナー退避属性', async () => {
    const { layers } = await openSampleEditor({ layersUnfolded: true });
    render(
      <>
        <EditorCanvas />
        <ImageFloatingEditor />
        <ImageOps />
      </>,
    );

    // マスク付き調整レイヤー 30（「明るさ補正」）の編集ボタンをクリック → フローティング編集パネルが開く
    const editBtn = screen.getByRole('button', { name: t.layers.openEdit('明るさ補正') });
    fireEvent.click(editBtn);
    const floating = screen.getByLabelText(t.layers.floatingEditorLabel);
    expect(floating).toHaveAttribute('data-editor-floating');

    // バナー枠があるときは data-floating-open="true" が付く
    act(() => {
      useEditorStore.setState({
        layerImportWarnings: [{ kind: 'textLayer', layerName: '題字', message: 'ラスタ済み' }],
      });
    });
    const bannerStack = document.querySelector('[data-floating-open="true"]');
    expect(bannerStack).not.toBeNull();

    // 調整＋マスクありなので WAI-ARIA ［調整｜マスク］タブが切り替わる
    const adjustTab = within(floating).getByRole('tab', { name: t.selection.tabAdjust });
    const maskTab = within(floating).getByRole('tab', { name: t.selection.tabMask });
    expect(adjustTab).toHaveAttribute('aria-selected', 'true');
    fireEvent.keyDown(adjustTab, { key: 'ArrowRight' });
    expect(maskTab).toHaveAttribute('aria-selected', 'true');
    expect(
      within(floating).getByRole('slider', { name: t.selection.refineFeather }),
    ).toBeInTheDocument();

    // ロックされたレイヤーでは調整・マスク欄が disabled になる
    act(() => {
      const curView = useImageStore.getState().view!;
      useImageStore.setState({
        view: {
          ...curView,
          layers: {
            ...layers,
            layers: layers.layers.map((l) => (l.id === 30 ? { ...l, locked: true } : l)),
          },
        },
      });
    });
    expect(
      within(floating).getByRole('slider', { name: t.selection.refineFeather }),
    ).toBeDisabled();
    expect(within(floating).getByRole('button', { name: t.selection.paintMask })).toBeDisabled();

    // Escape で閉じる
    act(() => {
      const ev = new KeyboardEvent('keydown', { key: 'Escape', cancelable: true });
      expect(handleEditorKey(ev)).toBe(true);
    });
    expect(screen.queryByLabelText(t.layers.floatingEditorLabel)).not.toBeInTheDocument();

    // 再度開いて ⌘I（情報パネル切替）で自動クローズ
    act(() => openFloatingEditor(30, 'adjust'));
    expect(screen.getByLabelText(t.layers.floatingEditorLabel)).toBeInTheDocument();
    act(() => useEditorStore.setState({ panel: 'info' }));
    expect(useImageStore.getState().floatingEditor).toBeNull();
    expect(screen.queryByLabelText(t.layers.floatingEditorLabel)).not.toBeInTheDocument();

    // 再度開いて ops タブ切替で自動クローズ
    act(() => {
      useEditorStore.setState({ panel: 'ops' });
      openFloatingEditor(30, 'mask');
    });
    expect(screen.getByLabelText(t.layers.floatingEditorLabel)).toBeInTheDocument();
    act(() => setImageRightTab('ops'));
    expect(useImageStore.getState().floatingEditor).toBeNull();

    // 再度開いて対象レイヤーが削除されると自動クローズ
    act(() => {
      setImageRightTab('layers');
      openFloatingEditor(30, 'adjust');
    });
    expect(screen.getByLabelText(t.layers.floatingEditorLabel)).toBeInTheDocument();
    act(() => {
      const curView = useImageStore.getState().view!;
      useImageStore.setState({
        view: {
          ...curView,
          layers: { ...layers, layers: layers.layers.filter((l) => l.id !== 30) },
        },
      });
    });
    expect(screen.queryByLabelText(t.layers.floatingEditorLabel)).not.toBeInTheDocument();
  });

  it('インラインリネーム（ダブルクリック・IME 無視・無変更 no-op・Enter 確定・Escape キャンセル）', async () => {
    await openSampleEditor({ layersUnfolded: true });
    render(<ImageLayersPanel />);

    // 既定名のクリップ調整レイヤー 20 をダブルクリック → 無変更 Enter は stepEdit を送らない
    const rowMain = (id: number) =>
      document.querySelector<HTMLButtonElement>(`[data-layer-item="${id}"] [data-layer-main]`)!;
    fireEvent.doubleClick(rowMain(20));
    const input1 = screen.getByRole('textbox', { name: t.layers.renameInputLabel });
    fireEvent.keyDown(input1, { key: 'Enter' });
    expect(stepEdit).not.toHaveBeenCalled();

    // 背景レイヤー 10 を Enter でリネーム開始 → IME Enter 無視 → 新名で Enter 確定
    fireEvent.keyDown(rowMain(10), { key: 'Enter' });
    const input2 = screen.getByRole('textbox', { name: t.layers.renameInputLabel });
    fireEvent.change(input2, { target: { value: '空の背景' } });
    fireEvent.keyDown(input2, { key: 'Enter', isComposing: true });
    expect(stepEdit).not.toHaveBeenCalled();
    fireEvent.keyDown(input2, { key: 'Enter' });
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([
          expect.objectContaining({
            type: 'setLayerMeta',
            layer: 10,
            name: '空の背景',
          }),
        ]),
        expect.anything(),
      ),
    );

    // 再度リネーム開始 → Escape でキャンセル（stepEdit 未増加）
    vi.mocked(stepEdit).mockClear();
    fireEvent.doubleClick(rowMain(10));
    const input3 = screen.getByRole('textbox', { name: t.layers.renameInputLabel });
    fireEvent.change(input3, { target: { value: 'キャンセル名' } });
    fireEvent.keyDown(input3, { key: 'Escape' });
    expect(
      screen.queryByRole('textbox', { name: t.layers.renameInputLabel }),
    ).not.toBeInTheDocument();
    expect(stepEdit).not.toHaveBeenCalled();
  });

  it('上部合成バー：全 20 モード＋グループ時のみ「通過」、不透明度ドラッグ preview 合流→確定／Escape キャンセル', async () => {
    await openSampleEditor({ layersUnfolded: true });
    act(() => selectLayer(30));
    render(<ImageLayersPanel />);

    const select = screen.getByRole('combobox', { name: t.layers.blendMode }) as HTMLSelectElement;
    // 通常レイヤー時は 20 モード（「通過」なし）
    const all20 = BLEND_MODE_GROUPS.flatMap((g) => g.modes);
    expect(all20).toHaveLength(20);
    expect(
      within(select).queryByRole('option', { name: t.layers.passThrough }),
    ).not.toBeInTheDocument();
    expect(within(select).getAllByRole('option')).toHaveLength(20);

    // 合成モード変更で SetLayerBlend 1 操作
    fireEvent.change(select, { target: { value: 'screen' } });
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([
          expect.objectContaining({
            type: 'setLayerBlend',
            layer: 30,
            mode: 'screen',
            commitMode: 'step',
          }),
        ]),
        expect.anything(),
      ),
    );

    // グループ 40 を選ぶと「通過」オプションが先頭に現れる
    act(() => selectLayer(40));
    expect(within(select).getByRole('option', { name: t.layers.passThrough })).toBeInTheDocument();
    expect(within(select).getAllByRole('option')).toHaveLength(21);

    // 不透明度スライダードラッグ → preview 送信 → pointerup で確定 SetLayerBlend
    act(() => selectLayer(30));
    vi.mocked(stepEdit).mockClear();
    const slider = screen.getByRole('slider', { name: t.layers.opacity }) as HTMLInputElement;
    fireEvent.pointerDown(slider, { button: 0, pointerId: 7 });
    fireEvent.change(slider, { target: { value: '50' } });
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([
          expect.objectContaining({
            type: 'setLayerBlend',
            layer: 30,
            opacity: 0.5,
            commitMode: 'preview',
          }),
        ]),
        expect.anything(),
      ),
    );
    fireEvent.pointerUp(window, { pointerId: 7 });
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([
          expect.objectContaining({
            type: 'setLayerBlend',
            layer: 30,
            opacity: 0.5,
            commitMode: 'step',
          }),
        ]),
        expect.anything(),
      ),
    );

    // ドラッグ中の Escape で cancelPreview を送り、スライダーが元の 80% へ戻る
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(slider, { button: 0, pointerId: 8 });
    fireEvent.change(slider, { target: { value: '20' } });
    act(() => {
      handleEditorKey(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    });
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([{ type: 'cancelPreview' }]),
        expect.anything(),
      ),
    );
    expect(slider.value).toBe('80');
    fireEvent.pointerUp(window, { pointerId: 8 });
  });

  it('複数選択（⌘ クリック）→ グループ化・選択レイヤー結合、4 列追加バー（画素・調整＋選択マスク添付・画像ピッカー・グループ）', async () => {
    await openSampleEditor({ layersUnfolded: true });
    act(() => {
      useImageStore.setState({
        selection: {
          active: true,
          provisional: false,
          gen: 1,
          level: 0,
          fullWidth: 400,
          fullHeight: 300,
          width: 400,
          height: 300,
          tile: 256,
          bounds: { x: 10, y: 10, w: 50, h: 50 },
          tiles: [[0, 0]],
          empty: false,
          refine: { morph: 0, feather: null, invert: false },
          canUndo: false,
          canRedo: false,
          unifiedCanUndo: false,
          unifiedCanRedo: false,
        },
      });
    });
    render(
      <>
        <ImageLayersPanel />
        <Menu />
      </>,
    );

    const rowMain = (id: number) =>
      document.querySelector<HTMLButtonElement>(`[data-layer-item="${id}"] [data-layer-main]`)!;

    // 30 と 40 を ⌘ クリックで複数選択 → 下部［+ グループ］で GroupLayers
    fireEvent.click(rowMain(30));
    fireEvent.click(rowMain(40), { metaKey: true });
    expect(useImageStore.getState().selectedLayerIds).toEqual([30, 40]);

    fireEvent.click(screen.getByRole('button', { name: t.layers.addGroupBtn }));
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([
          expect.objectContaining({ type: 'groupLayers', layers: [30, 40] }),
        ]),
        expect.anything(),
      ),
    );

    // 結合可能な画素＋画像レイヤーの複数選択で右クリックメニューから「選択レイヤーを結合」を実行
    const mergeFixture = sampleLayerFixture();
    const px2 = makeLayer(60, {
      kind: 'pixel',
      name: 'ハイライト',
      indexInChain: 3,
      paintNode: 59,
    });
    const img2 = makeLayer(70, {
      kind: 'image',
      name: 'テクスチャ',
      indexInChain: 4,
      fixedInput: 2,
      paintNode: null,
    });
    const mergedViewLayers: EditLayerTreeDto = {
      ...mergeFixture.layers,
      layers: [...mergeFixture.layers.layers, px2, img2],
    };
    act(() => {
      const curView = useImageStore.getState().view!;
      useImageStore.setState({
        view: { ...curView, layers: mergedViewLayers },
        selectedLayerId: 70,
        selectedLayerIds: [60, 70],
      });
    });
    vi.mocked(stepEdit).mockClear();
    const row70 = document.querySelector('[data-layer-item="70"]')!;
    fireEvent.contextMenu(row70, { clientX: 100, clientY: 100 });
    const mergeBtn = await screen.findByRole('menuitem', {
      name: t.layers.contextMenu.mergeSelected,
    });
    fireEvent.click(mergeBtn);
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([
          expect.objectContaining({ type: 'mergeLayers', layers: [60, 70] }),
        ]),
        expect.anything(),
      ),
    );

    // 4 列追加バー：+ 画素
    vi.mocked(stepEdit).mockClear();
    fireEvent.click(screen.getByRole('button', { name: t.layers.addPixelBtn }));
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([expect.objectContaining({ type: 'addPixelLayer' })]),
        expect.anything(),
      ),
    );

    // 4 列追加バー：+ 調整 ▾（選択範囲あり時はマスク添付トグル既定 ON → AddAdjustmentLayer { attachSelection: true }）
    act(() => {
      useImageStore.setState({
        selection: {
          active: true,
          provisional: false,
          gen: 2,
          level: 0,
          fullWidth: 400,
          fullHeight: 300,
          width: 400,
          height: 300,
          tile: 256,
          bounds: { x: 10, y: 10, w: 50, h: 50 },
          tiles: [[0, 0]],
          empty: false,
          refine: { morph: 0, feather: null, invert: false },
          canUndo: false,
          canRedo: false,
          unifiedCanUndo: false,
          unifiedCanRedo: false,
        },
      });
    });
    vi.mocked(stepEdit).mockClear();
    fireEvent.click(screen.getByRole('button', { name: t.layers.addAdjustTitle }));
    const pop = screen.getByRole('dialog', { name: t.layers.addAdjustTitle });
    expect(within(pop).getByRole('checkbox')).toBeChecked();
    fireEvent.click(within(pop).getByRole('menuitem', { name: /露出/ }));
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([
          expect.objectContaining({
            type: 'addAdjustmentLayer',
            op: 'adjust.exposure',
            attachSelection: true,
          }),
        ]),
        expect.anything(),
      ),
    );

    // 4 列追加バー：+ 画像… で画像ピッカーシートを開く
    fireEvent.click(screen.getByRole('button', { name: t.layers.addImageBarBtn }));
    expect(useEditorStore.getState().sheet?.kind).toBe('addImageLayer');
  });

  it('ポインタ縦ドラッグ並べ替えで MoveLayer を発行し、ドラッグ中 Escape でキャンセルする', async () => {
    await openSampleEditor({ layersUnfolded: true });
    render(<ImageLayersPanel />);

    // 各行に仮想の縦位置を割り当てる（40px 間隔）
    const items = Array.from(document.querySelectorAll<HTMLElement>('[data-layer-item]'));
    items.forEach((el, i) => {
      vi.spyOn(el, 'getBoundingClientRect').mockReturnValue({
        top: i * 40,
        bottom: (i + 1) * 40,
        left: 0,
        right: 300,
        width: 300,
        height: 40,
        x: 0,
        y: i * 40,
        toJSON: () => ({}),
      });
    });

    // rows: [0: 40(group, 0..40), 1: 50(childImg, 40..80), 2: 30(maskedAdj, 80..120), ...]
    const row30Btn = document.querySelector<HTMLButtonElement>(
      '[data-layer-item="30"] [data-layer-main]',
    )!;
    // 1. ドラッグしてグループ 40 の中央（y = 20）で離すと group 40 の中へ MoveLayer
    fireEvent.pointerDown(row30Btn, { button: 0, pointerId: 11, clientY: 100 });
    fireEvent.pointerMove(window, { pointerId: 11, clientY: 20 });
    expect(document.querySelector('[data-layer-item="30"]')).toHaveAttribute(
      'data-dragging',
      'true',
    );
    expect(document.querySelector('[data-layer-item="40"]')).toHaveAttribute('data-drop', 'into');
    fireEvent.pointerUp(window, { pointerId: 11, clientY: 20 });
    await waitFor(() =>
      expect(stepEdit).toHaveBeenCalledWith(
        TEST_SESSION,
        expect.arrayContaining([
          expect.objectContaining({
            type: 'moveLayer',
            layer: 30,
            target: { type: 'group', node: 40 },
            at: 1,
          }),
        ]),
        expect.anything(),
      ),
    );

    // 2. ドラッグ中に Escape を押すと MoveLayer を送らず中止する
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(row30Btn, { button: 0, pointerId: 12, clientY: 100 });
    fireEvent.pointerMove(window, { pointerId: 12, clientY: 20 });
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.pointerUp(window, { pointerId: 12, clientY: 20 });
    expect(stepEdit).not.toHaveBeenCalled();
  });

  it('LayerThumbnail：最大 4 並列キュー・LRU 再利用・404 非汚染・旧 rev 応答破棄', async () => {
    await openSampleEditor({ layersUnfolded: true });

    // 1. 同時 6 件マウントしても同時実行数は MAX_LAYER_THUMB_CONCURRENCY (4) 以内
    let inFlightCount = 0;
    let maxInFlight = 0;
    const resolvers: (() => void)[] = [];
    vi.mocked(layerThumbEdit).mockImplementation(async (_session, nodeId) => {
      inFlightCount++;
      maxInFlight = Math.max(maxInFlight, inFlightCount);
      await new Promise<void>((resolve) => {
        resolvers.push(() => {
          inFlightCount--;
          resolve();
        });
      });
      return {
        type: 'shown' as const,
        thumb: {
          node: nodeId,
          rev: 1,
          key: nodeId.toString(16).padStart(16, '0'),
          level: 0,
          fullWidth: 400,
          fullHeight: 300,
          width: 4,
          height: 4,
          tile: 256,
          colorSpace: 'srgb',
          tiles: [],
          empty: true,
          ms: 1,
        },
      };
    });

    const { unmount } = render(
      <>
        {[1, 2, 3, 4, 5, 6].map((id) => (
          <LayerThumbnail key={id} nodeId={id} />
        ))}
      </>,
    );
    await waitFor(() => expect(resolvers.length).toBe(MAX_LAYER_THUMB_CONCURRENCY));
    expect(maxInFlight).toBe(MAX_LAYER_THUMB_CONCURRENCY);
    // 全解決
    while (resolvers.length > 0 || vi.mocked(layerThumbEdit).mock.calls.length < 6) {
      const fn = resolvers.shift();
      if (fn) {
        await act(async () => {
          fn();
        });
      } else {
        await waitFor(() => expect(resolvers.length).toBeGreaterThan(0));
      }
    }
    expect(maxInFlight).toBe(MAX_LAYER_THUMB_CONCURRENCY);
    unmount();

    // 2. 同じ (session, rev=1, nodeId=1) を再マウントすると LRU キャッシュヒットで再要求しない
    vi.mocked(layerThumbEdit).mockClear();
    render(<LayerThumbnail nodeId={1} />);
    await new Promise((r) => setTimeout(r, 10));
    expect(layerThumbEdit).not.toHaveBeenCalled();

    // 3. タイル fetch 404 はキャッシュ汚染しない（次回の再マウントで再試行される）
    const origFetch = globalThis.fetch;
    const fetchMock = vi.fn(async () => ({ ok: false, status: 404 }) as Response);
    globalThis.fetch = fetchMock;
    try {
      vi.mocked(layerThumbEdit).mockResolvedValueOnce({
        type: 'shown',
        thumb: {
          node: 77,
          rev: 1,
          key: '0000000000000404',
          level: 0,
          fullWidth: 400,
          fullHeight: 300,
          width: 4,
          height: 4,
          tile: 256,
          colorSpace: 'srgb',
          tiles: [[0, 0]],
          empty: false,
          ms: 1,
        },
      });
      const first404 = render(<LayerThumbnail nodeId={77} />);
      await waitFor(() => expect(fetchMock).toHaveBeenCalledTimes(1));
      first404.unmount();

      vi.mocked(layerThumbEdit).mockResolvedValueOnce({ type: 'superseded' });
      render(<LayerThumbnail nodeId={77} />);
      await waitFor(() => expect(layerThumbEdit).toHaveBeenCalledTimes(2));

      // 4. 応答 rev が期待 rev (1) と食い違う場合はキャッシュへ混入しない
      vi.mocked(layerThumbEdit).mockClear();
      vi.mocked(layerThumbEdit).mockResolvedValueOnce({
        type: 'shown',
        thumb: {
          node: 88,
          rev: 99,
          key: '0000000000000088',
          level: 0,
          fullWidth: 400,
          fullHeight: 300,
          width: 4,
          height: 4,
          tile: 256,
          colorSpace: 'srgb',
          tiles: [],
          empty: true,
          ms: 1,
        },
      });
      const stale = render(<LayerThumbnail nodeId={88} />);
      await waitFor(() => expect(layerThumbEdit).toHaveBeenCalledTimes(1));
      stale.unmount();
      vi.mocked(layerThumbEdit).mockResolvedValueOnce({ type: 'superseded' });
      render(<LayerThumbnail nodeId={88} />);
      await waitFor(() => expect(layerThumbEdit).toHaveBeenCalledTimes(2));
    } finally {
      globalThis.fetch = origFetch;
    }
  });

  it('エディタの PSD 書き出し（保存 ▾ → 書き出し中バナー＆中止 → 完了時 Finder 表示通知、30,000px 超無効）', async () => {
    await openSampleEditor({ layersUnfolded: true });
    vi.mocked(pickPsdSaveLocation).mockResolvedValueOnce('/Users/me/out/layered-1.psd');
    let resolveExport!: (res: EditPsdExportedDto) => void;
    vi.mocked(exportEditPsd).mockImplementationOnce(
      () =>
        new Promise<EditPsdExportedDto>((resolve) => {
          resolveExport = resolve;
        }),
    );

    render(
      <>
        <Editor />
        <Menu />
      </>,
    );

    // ［保存 ▾］メニューを開いて「レイヤー付きで書き出す（PSD）…」を選択
    fireEvent.click(screen.getByRole('button', { name: t.saveMore }));
    const psdItem = await screen.findByRole('menuitem', { name: t.layers.exportPsdMenu });
    expect(psdItem).not.toBeDisabled();
    fireEvent.click(psdItem);

    // 実行中バナーと［中止］ボタンが出現し、押すと cancelExportEditPsd が呼ばれる
    expect(await screen.findByText(t.layers.exportPsdRunning)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: t.layers.exportPsdCancel }));
    expect(cancelExportEditPsd).toHaveBeenCalledWith(TEST_SESSION);

    // 完了するとバナーが消え、Finder で表示アクション付き通知が出る
    await act(async () => {
      resolveExport({
        path: '/Users/me/out/layered-1.psd',
        sizeBytes: 12345,
        width: 400,
        height: 300,
        depth: 8,
        layerCount: 5,
      });
    });
    await waitFor(() =>
      expect(screen.queryByText(t.layers.exportPsdRunning)).not.toBeInTheDocument(),
    );
    const noticeState = useNoticeStore.getState();
    expect(noticeState.message).toBe(t.layers.exportPsdDone);
    expect(noticeState.action?.label).toBe(t.layers.revealInFinder);
    noticeState.action?.run();
    expect(revealPath).toHaveBeenCalledWith('/Users/me/out/layered-1.psd');

    // 30,000 px 超の画像ではメニュー項目が無効化される
    act(() => {
      const curView = useImageStore.getState().view!;
      useImageStore.setState({ view: { ...curView, fullWidth: 30_001 } });
    });
    fireEvent.click(screen.getByRole('button', { name: t.saveMore }));
    const tooLargeItem = await screen.findByRole('menuitem', {
      name: t.layers.exportPsdTooLarge,
    });
    expect(tooLargeItem).toBeDisabled();
  });

  it('PSD 未対応要素バナー：詳細展開・閉じる・クリーン時即 flattenLayers 再オープン・未保存時確認シート経由再オープン', async () => {
    const fixture = await openSampleEditor({
      layersUnfolded: true,
      layerImportWarnings: [
        { kind: 'layerEffects', layerName: 'ロゴ', message: 'ドロップシャドウは省略しました' },
      ],
    });
    render(<Editor />);

    expect(screen.getByText(t.layers.importWarningsTitle('1'))).toBeInTheDocument();
    // 詳細トグル展開
    fireEvent.click(screen.getByRole('button', { name: t.layers.importWarningsDetails }));
    expect(screen.getByText(/ロゴ.*ドロップシャドウは省略しました/)).toBeInTheDocument();

    // 1. クリーン状態で［合成済み 1 枚画像として開き直す］→ 即 openEdit(..., true)
    vi.mocked(openEdit).mockResolvedValueOnce(
      makeOpened(
        makeLayerTree([]),
        { order: [], nodes: {}, outputs: fixture.doc.outputs },
        { layersUnfolded: false, layerImportWarnings: [] },
      ),
    );
    fireEvent.click(screen.getByRole('button', { name: t.layers.reopenFlattened }));
    await waitFor(() =>
      expect(openEdit).toHaveBeenLastCalledWith(
        1,
        expect.objectContaining({ type: 'image' }),
        null,
        true,
      ),
    );

    // 2. 未保存（dirty: true）状態で押すと確認シートが出て、［開き直す］で下書き破棄＋flattenLayers: true
    act(() => {
      useEditorStore.setState({
        status: makeStatus({ rev: 3, head: 3, dirty: true }),
        layerImportWarnings: [{ kind: 'smartObject', layerName: null, message: 'ラスタ済み' }],
      });
    });
    fireEvent.click(screen.getByRole('button', { name: t.layers.reopenFlattened }));
    expect(screen.getByText(t.layers.reopenFlattenedTitle)).toBeInTheDocument();

    vi.mocked(openEdit).mockResolvedValueOnce(
      makeOpened(
        makeLayerTree([]),
        { order: [], nodes: {}, outputs: fixture.doc.outputs },
        { layersUnfolded: false, layerImportWarnings: [] },
      ),
    );
    fireEvent.click(screen.getByRole('button', { name: t.layers.reopenFlattenedConfirm }));
    await waitFor(() => expect(closeEdit).toHaveBeenCalledWith(TEST_SESSION));
    await waitFor(() => expect(discardEditDraft).toHaveBeenCalledWith(1));
    await waitFor(() =>
      expect(openEdit).toHaveBeenLastCalledWith(
        1,
        expect.objectContaining({ type: 'image' }),
        null,
        true,
      ),
    );

    // 3. 閉じるボタンでバナーを消せる
    act(() => {
      useEditorStore.setState({
        layerImportWarnings: [{ kind: 'vectorMask', layerName: '枠', message: '省略' }],
      });
    });
    fireEvent.click(screen.getByRole('button', { name: t.layers.dismissWarnings }));
    expect(useEditorStore.getState().layerImportWarnings).toEqual([]);
  });

  it('SaveRecipeSheet：PSD レイヤー展開時と固定素材画像レイヤーあり時に案内注記を出し、固定素材レイヤーを既定チェックオフにする', async () => {
    await openSampleEditor({ layersUnfolded: true });
    render(<SaveRecipeSheet closeAfter={null} />);

    expect(screen.getByText(saveRecipe.layersUnfoldedNote)).toBeInTheDocument();
    expect(screen.getByText(saveRecipe.fixedLayersNote)).toBeInTheDocument();
    // 固定素材（Input(1)）を持つ layer.blend 50 や image.blank 系は既定チェックオフ
    const checkboxes = screen.getAllByRole('checkbox') as HTMLInputElement[];
    // 少なくとも 1 つは既定オフになっている（layer.blend 群）
    expect(checkboxes.some((c) => !c.checked)).toBe(true);
  });

  it('M1：ロック済み調整レイヤー（およびロック親グループ配下）の案 L4「調整」タブで入力・リセットが遮断され「ロック中」バッジのみ表示される', async () => {
    const fixture = sampleLayerFixture();
    // 露出に非既定値（ev: 1.5）を与えてリセットボタンを出した上で、表示＆有効かつロックにする
    fixture.doc.nodes[29] = makeNode(29, 'adjust.exposure', { params: { ev: 1.5 } });
    fixture.layers = makeLayerTree(
      fixture.layers.layers.map((l) => (l.id === 30 ? { ...l, locked: true } : l)),
    );
    await openSampleEditor({ layersUnfolded: true }, fixture);
    render(<ImageFloatingEditor />);

    act(() => openFloatingEditor(30, 'adjust'));
    const floating = screen.getByLabelText(t.layers.floatingEditorLabel);
    expect(within(floating).getByText(t.layers.lockedBadge)).toBeInTheDocument();
    expect(within(floating).queryByText(t.disabledOp)).not.toBeInTheDocument();
    const resetBtn = within(floating).getByRole('button', {
      name: t.resetOpLabel(editor.ops['adjust.exposure']!.name),
    });
    expect(resetBtn).toBeDisabled();
    const fieldset = floating.querySelector('fieldset');
    expect(fieldset).not.toBeNull();
    expect(fieldset).toBeDisabled();
    expect(fieldset).toHaveAttribute('inert');

    // ロック解除すると <fieldset disabled inert> と「ロック中」バッジが消え、通常編集へ復帰する
    act(() => {
      const curView = useImageStore.getState().view!;
      useImageStore.setState({
        view: {
          ...curView,
          layers: makeLayerTree(
            fixture.layers.layers.map((l) => (l.id === 30 ? { ...l, locked: false } : l)),
          ),
        },
      });
    });
    expect(floating.querySelector('fieldset')).toBeNull();
    expect(within(floating).queryByText(t.layers.lockedBadge)).not.toBeInTheDocument();
    expect(
      within(floating).getByRole('button', {
        name: t.resetOpLabel(editor.ops['adjust.exposure']!.name),
      }),
    ).not.toBeDisabled();
  });

  it('M2：調整レイヤーのマスク追加を ⌘Z（Undo）で消した瞬間に maskPaintMode と nodeMaskOverlay が即座に解除される', async () => {
    const fixture = await openSampleEditor({ layersUnfolded: true });
    // ノード 30 は最初 3 入力（マスクあり）にして maskPaintMode / nodeMaskOverlay を ON にする
    act(() => {
      const curDoc = useEditorStore.getState().doc;
      useEditorStore.setState({
        doc: {
          ...curDoc,
          nodes: {
            ...curDoc.nodes,
            30: makeNode(30, 'layer.blend', {
              v: 2,
              inputs: [
                { from: 'node', id: 20 },
                { from: 'node', id: 29 },
                { from: 'node', id: 28 },
              ],
              params: { mode: 'multiply', opacity: 0.8 },
            }),
          },
        },
      });
      useImageStore.setState({
        floatingEditor: { layerId: 30, tab: 'mask' },
        maskPaintMode: {
          node: 30,
          hadNodeOverlay: false,
        },
        nodeMaskOverlay: {
          node: 30,
          view: null,
          forViewRev: 1,
          forViewLevel: 0,
        },
      });
    });
    expect(useImageStore.getState().maskPaintMode).not.toBeNull();
    expect(useImageStore.getState().nodeMaskOverlay).not.toBeNull();

    // ⌘Z でマスク追加が取り消され、ノード 30 自体は残ったまま 2 入力へ戻った状態を反映
    act(() => {
      const curDoc = useEditorStore.getState().doc;
      useEditorStore.setState({
        doc: {
          ...curDoc,
          nodes: {
            ...curDoc.nodes,
            30: makeNode(30, 'layer.blend', {
              v: 2,
              inputs: [
                { from: 'node', id: 20 },
                { from: 'node', id: 29 },
              ],
              params: { mode: 'multiply', opacity: 0.8 },
            }),
          },
        },
      });
      const curView = useImageStore.getState().view!;
      useImageStore.setState({
        view: {
          ...curView,
          layers: makeLayerTree(
            fixture.layers.layers.map((l) =>
              l.id === 30 ? { ...l, hasMask: false, maskNode: null } : l,
            ),
          ),
        },
      });
    });
    expect(useImageStore.getState().maskPaintMode).toBeNull();
    expect(useImageStore.getState().nodeMaskOverlay).toBeNull();
  });

  it('M3：不透明度ドラッグ中のレイヤー切替で別レイヤーを上書きせず、リリース直後も応答前スナップバックを起こさない', async () => {
    await openSampleEditor({ layersUnfolded: true });
    act(() => selectLayer(30));
    render(<ImageLayersPanel />);

    const slider = screen.getByRole('slider', { name: t.layers.opacity }) as HTMLInputElement;
    // 1. ドラッグ開始（layer 30, 80%）→ 40% へ preview → リリース直前は 40% を保ちスナップバックしない
    let resolveStep!: (res: EditStepResultDto) => void;
    vi.mocked(stepEdit).mockImplementationOnce(
      () =>
        new Promise<EditStepResultDto>((r) => {
          resolveStep = r;
        }),
    );
    fireEvent.pointerDown(slider, { button: 0, pointerId: 21 });
    fireEvent.change(slider, { target: { value: '40' } });
    fireEvent.pointerUp(window, { pointerId: 21 });
    // サーバー応答（layer.opacity = 0.8 のまま）到着前でも 40% を維持し 80% へ戻らない
    expect(slider.value).toBe('40');
    const fixture = sampleLayerFixture();
    await act(async () => {
      resolveStep(makeStepResult(fixture.layers, fixture.doc));
    });

    // 2. ドラッグ途中で別レイヤー（10）へ切り替わると旧ドラッグをキャンセルし、layer 10 を上書きしない
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(slider, { button: 0, pointerId: 22 });
    fireEvent.change(slider, { target: { value: '25' } });
    act(() => selectLayer(10));
    fireEvent.pointerUp(window, { pointerId: 22 });
    const calls = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1]);
    expect(calls.some((s) => s.type === 'setLayerBlend' && s.layer === 10)).toBe(false);

    // 3. R2-M1：送信ブロック等で setLayerOpacityField が null を返したとき、値が固着せず committedPct (80%) に留まる
    await closeEditor();
    act(() => {
      useEditorStore.setState({ phase: 'open' });
      useImageStore.setState({
        view: makeView(fixture.layers),
        selectedLayerId: 30,
        selectedLayerIds: [30],
      });
    });
    const blockedSlider = screen.getByRole('slider', {
      name: t.layers.opacity,
    }) as HTMLInputElement;
    expect(blockedSlider.value).toBe('80');
    fireEvent.change(blockedSlider, { target: { value: '33' } });
    expect(blockedSlider.value).toBe('80');
    const numInput = screen.getByRole('spinbutton', { name: t.layers.opacity }) as HTMLInputElement;
    fireEvent.change(numInput, { target: { value: '25' } });
    fireEvent.blur(numInput);
    expect(blockedSlider.value).toBe('80');
  });

  it('M4：マスクなし 2 入力調整レイヤーが［操作］タブで調整名として編集でき、SaveRecipeSheet で既定チェックオンになる', async () => {
    const expNode = makeNode(11, 'adjust.exposure', {
      inputs: [{ from: 'input', id: 0 }],
      params: { ev: 0.7 },
    });
    const blendNode = makeNode(12, 'layer.blend', {
      v: 2,
      inputs: [
        { from: 'input', id: 0 },
        { from: 'node', id: 11 },
      ],
      params: { mode: 'normal', composite: 'over', opacity: 0.75, offset: { x: 0, y: 0 } },
    });
    const adjLayer = makeLayer(12, {
      kind: 'adjustment',
      name: null,
      indexInChain: 0,
      opacity: 0.75,
      opNode: 11,
      opName: 'adjust.exposure',
      paintNode: null,
      width: null,
      height: null,
    });
    const doc: EditorDoc = {
      order: [11, 12],
      nodes: { 11: expNode, 12: blendNode },
      outputs: [
        {
          id: 0,
          from: { from: 'node', id: 12 },
          format: { type: 'keep' },
          quantize: null,
          expand: { type: 'one' },
        },
      ],
    };
    const layers = makeLayerTree([adjLayer]);
    await openSampleEditor({ layersUnfolded: false }, { layers, doc });
    act(() => setImageRightTab('ops'));

    const opsView = render(<ImageOps />);
    const expRowBtn = screen.getByRole('button', {
      name: t.selectOp(editor.ops['adjust.exposure']!.name),
    });
    fireEvent.click(expRowBtn);
    // マスクなしなのでマスクタブは出ず、調整本体と下端不透明度スライダーが出る
    expect(screen.queryByRole('tab', { name: t.selection.tabMask })).not.toBeInTheDocument();
    expect(screen.getByRole('slider', { name: t.selection.opacity })).toBeInTheDocument();
    opsView.unmount();

    // SaveRecipeSheet でも既定チェック ON になる
    render(<SaveRecipeSheet closeAfter={null} />);
    const check = screen.getByRole('checkbox', {
      name: new RegExp(editor.ops['adjust.exposure']!.name),
    });
    expect(check).toBeChecked();
  });

  it('S-M2：調整レイヤー行クリックで案 L4 フローティング編集パネルが自動で開き、× で閉じた後の再クリックで再び開く', async () => {
    await openSampleEditor({ layersUnfolded: true });
    render(
      <>
        <ImageFloatingEditor />
        <ImageLayersPanel />
      </>,
    );

    // 初期選択はグループ 40 なので編集パネルは閉じている
    expect(screen.queryByLabelText(t.layers.floatingEditorLabel)).not.toBeInTheDocument();

    // 調整レイヤー 30 の行をクリック → 自動で案 L4 編集パネルが開く
    const row30Main = document.querySelector<HTMLButtonElement>(
      '[data-layer-item="30"] [data-layer-main]',
    )!;
    fireEvent.click(row30Main);
    expect(screen.getByLabelText(t.layers.floatingEditorLabel)).toBeInTheDocument();
    expect(useImageStore.getState().floatingEditor).toEqual({ layerId: 30, tab: 'adjust' });

    // × ボタンで閉じる → 閉じたまま維持
    fireEvent.click(screen.getByRole('button', { name: t.layers.closeFloatingEditor }));
    expect(screen.queryByLabelText(t.layers.floatingEditorLabel)).not.toBeInTheDocument();

    // 同じ調整レイヤー 30 の行を再クリック → 再び案 L4 編集パネルが開く
    fireEvent.click(row30Main);
    expect(screen.getByLabelText(t.layers.floatingEditorLabel)).toBeInTheDocument();
    expect(useImageStore.getState().floatingEditor).toEqual({ layerId: 30, tab: 'adjust' });
  });

  it('m1：LayerThumbnail は同一ノードのバージョン進行中 Superseded で既存キャンバスを白紙化しない', async () => {
    await openSampleEditor({ layersUnfolded: true });
    const clearRect = vi.fn();
    const getCtxSpy = vi
      .spyOn(HTMLCanvasElement.prototype, 'getContext')
      .mockReturnValue({ clearRect } as unknown as CanvasRenderingContext2D);
    try {
      vi.mocked(layerThumbEdit).mockResolvedValueOnce({
        type: 'shown',
        thumb: {
          node: 55,
          rev: 1,
          key: '0000000000000055',
          level: 0,
          fullWidth: 400,
          fullHeight: 300,
          width: 4,
          height: 4,
          tile: 256,
          colorSpace: 'srgb',
          tiles: [],
          empty: true,
          ms: 1,
        },
      });
      render(<LayerThumbnail nodeId={55} />);
      await waitFor(() => expect(clearRect).toHaveBeenCalledTimes(1));

      // rev が進んで一時的に Superseded が返っても clearRect で白紙化しない
      clearRect.mockClear();
      vi.mocked(layerThumbEdit).mockResolvedValueOnce({ type: 'superseded' });
      act(() => {
        useEditorStore.setState({ status: makeStatus({ rev: 2, head: 2 }) });
      });
      await waitFor(() => expect(layerThumbEdit).toHaveBeenCalledTimes(2));
      expect(clearRect).not.toHaveBeenCalled();
    } finally {
      getCtxSpy.mockRestore();
    }
  });
});

// maskViewEdit は ImageMaskPane の MaskThumbnail で利用するため未使用警告抑止用に参照を確認
void (maskViewEdit as unknown);
