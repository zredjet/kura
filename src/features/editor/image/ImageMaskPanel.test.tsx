import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { editor } from '../../../i18n/ja/editor';
import { saveRecipe } from '../../../i18n/ja/workflows/recipes';
import type { EditMaskViewDto, EditNodeDto, EditSelectionDto, OutputSpec } from '../../../ipc/edit';
import * as editIpc from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import * as recipesIpc from '../../../ipc/recipes';
import { RecipeView } from '../../recipes/RecipeView';
import { useRecipeStore } from '../../recipes/recipeStore';
import { SaveRecipeSheet } from '../../recipes/SaveRecipeSheet';
import { handleEditorKey } from '../editorKeys';
import * as editorStoreMod from '../editorStore';
import { useEditorStore } from '../editorStore';
import { opName } from '../opsCatalog';
import './imageKind';
import { EditorCanvas } from './EditorCanvas';
import { ImageOps } from './ImageParts';
import * as imageStoreMod from './imageStore';
import { useImageStore } from './imageStore';
import { clearMaskThumbCache, MaskThumbnail, MAX_THUMB_CONCURRENCY } from './MaskThumbnail';
import { SelectionOverlay } from './SelectionOverlay';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, useToolStore } from './toolStore';
const fakeController = {
  drawing: false,
  attach: vi.fn(),
  detach: vi.fn(),
  setInsets: vi.fn(),
  resize: vi.fn(),
  zoom: 1,
  zoomAt: vi.fn(),
  zoomGesture: vi.fn(),
  panBy: vi.fn(),
  imagePoint: vi.fn(
    (sx: number, sy: number) => [Math.floor(sx), Math.floor(sy)] as [number, number],
  ),
  compareImagePoint: vi.fn(() => [0, 0] as [number, number]),
  contains: vi.fn(() => true),
  subscribe: vi.fn(() => () => undefined),
  viewport: vi.fn(() => ({
    type: 'image' as const,
    frame: 0,
    rect: { x: 0, y: 0, w: 100, h: 80 },
    scale: 1,
    interacting: false,
    focus: null,
  })),
  imageModel: { w: 100, h: 80, pixelArt: false },
  transform: { zoom: 1, ox: 0, oy: 0 },
};

const FAKE_MASK_VIEW: EditMaskViewDto = {
  key: 'deadbeef01234567',
  rev: 3,
  node: 4,
  level: 0,
  fullWidth: 100,
  fullHeight: 80,
  width: 100,
  height: 80,
  tile: 256,
  tiles: [],
  empty: true,
  ms: 0.4,
};

vi.mock('../../../ipc/edit', async (importOriginal) => {
  const orig = await importOriginal<typeof import('../../../ipc/edit')>();
  return {
    ...orig,
    listPendingSaves: vi.fn(async () => []),
    maskViewEdit: vi.fn(async () => ({ type: 'shown' as const, view: FAKE_MASK_VIEW })),
  };
});

vi.mock('../../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/items')>()),
  getItemDetail: vi.fn(async () => ({ originalName: 'hero.png' })),
}));

vi.mock('../../../ipc/recipes', async (importOriginal) => {
  const orig = await importOriginal<typeof import('../../../ipc/recipes')>();
  return {
    ...orig,
    createRecipe: vi.fn(async () => 42),
    replaceRecipe: vi.fn(async () => undefined),
    getRecipe: vi.fn(),
    listRecipes: vi.fn(async () => []),
  };
});

vi.mock('../editorStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../editorStore')>();
  return {
    ...actual,
    addOp: vi.fn(),
    moveNode: vi.fn(),
    moveNodeTo: vi.fn(),
    removeNode: vi.fn(),
    resetNodeParams: vi.fn(() => true),
    selectNode: vi.fn((id: number | null, by: 'pointer' | 'key' | 'created' = 'pointer') =>
      actual.useEditorStore.setState({ selected: id, selectedBy: by }),
    ),
    sendParam: vi.fn(() => 1),
    setNodeEnabled: vi.fn(),
    setOutputFormat: vi.fn(),
  };
});

vi.mock('./imageStore', async (importOriginal) => {
  const orig = await importOriginal<typeof import('./imageStore')>();
  return {
    ...orig,
    editorController: () => fakeController,
    applySelectionAdjust: vi.fn(() => true),
    requestNodeMaskOverlay: vi.fn(async (repId: number) => {
      orig.useImageStore.setState({
        nodeMaskOverlay: {
          node: repId,
          view: { ...FAKE_MASK_VIEW, node: repId },
          forViewRev: 3,
          forViewLevel: 0,
        },
      });
      return { ...FAKE_MASK_VIEW, node: repId };
    }),
    commitNodeMaskBrush: vi.fn(() => true),
    loadSelectionFromNode: vi.fn(async () => null),
    removeNodeMask: vi.fn(() => true),
    strokeStart: vi.fn(() => true),
    strokeCancel: vi.fn(() => false),
  };
});

const t = editor;

const SINGLE_VIEW = {
  rev: 3,
  level: 0,
  fullWidth: 100,
  fullHeight: 80,
  frames: [{ index: 0, x: 0, y: 0, w: 100, h: 80, durationMs: null }],
  format: 'rgba8',
  colorSpace: 'srgb' as const,
  unmanagedColorProfile: null,
  fallback: null,
  nodes: [],
};

const ACTIVE_SELECTION: EditSelectionDto = {
  active: true,
  provisional: false,
  gen: 2,
  level: 0,
  fullWidth: 100,
  fullHeight: 80,
  width: 100,
  height: 80,
  tile: 256,
  tiles: [[0, 0]],
  empty: false,
  bounds: { x: 10, y: 10, w: 40, h: 30 },
  refine: { morph: 0, feather: 0, invert: false },
  canUndo: true,
  canRedo: false,
  unifiedCanUndo: true,
  unifiedCanRedo: false,
};

function mkNode(
  id: number,
  op: string,
  inputs: EditNodeDto['inputs'],
  params: Record<string, unknown> = {},
  enabled = true,
): EditNodeDto {
  return { id, op, v: 1, enabled, inputs, params, log: null } as EditNodeDto;
}

/** マスク付き露出（1..4）＋ トーン調整（5：座標系恒等）の 2 単位文書。 */
function maskedExposureAndToneDoc() {
  const nodes: EditNodeDto[] = [
    mkNode(1, 'mask.shape', [{ from: 'input', id: 0 }], { kind: 'rect' }),
    mkNode(2, 'mask.refine', [{ from: 'node', id: 1 }], { morph: 3, feather: 6, invert: false }),
    mkNode(3, 'adjust.exposure', [{ from: 'input', id: 0 }], { ev: 0.8 }),
    mkNode(
      4,
      'layer.blend',
      [
        { from: 'input', id: 0 },
        { from: 'node', id: 3 },
        { from: 'node', id: 2 },
      ],
      { mode: 'normal', opacity: 0.85, offset: { x: 0, y: 0 } },
    ),
    mkNode(5, 'adjust.tone', [{ from: 'node', id: 4 }], { contrast: 10 }),
  ];
  return {
    order: nodes.map((n) => n.id),
    nodes: Object.fromEntries(nodes.map((n) => [n.id, n])),
    outputs: [
      { id: 0, from: { from: 'node', id: 5 }, format: { type: 'keep' }, expand: { type: 'one' } },
    ] as unknown as OutputSpec[],
  };
}

/** マスク付き露出（1..4）＋ 反転（5：下流幾何操作）の 2 単位文書。 */
function maskedExposureAndFlipDoc() {
  const nodes: EditNodeDto[] = [
    mkNode(1, 'mask.shape', [{ from: 'input', id: 0 }], { kind: 'rect' }),
    mkNode(2, 'mask.refine', [{ from: 'node', id: 1 }], { morph: 3, feather: 6, invert: false }),
    mkNode(3, 'adjust.exposure', [{ from: 'input', id: 0 }], { ev: 0.8 }),
    mkNode(
      4,
      'layer.blend',
      [
        { from: 'input', id: 0 },
        { from: 'node', id: 3 },
        { from: 'node', id: 2 },
      ],
      { mode: 'normal', opacity: 0.85, offset: { x: 0, y: 0 } },
    ),
    mkNode(5, 'image.flip', [{ from: 'node', id: 4 }], { axis: 'horizontal' }),
  ];
  return {
    order: nodes.map((n) => n.id),
    nodes: Object.fromEntries(nodes.map((n) => [n.id, n])),
    outputs: [
      { id: 0, from: { from: 'node', id: 5 }, format: { type: 'keep' }, expand: { type: 'one' } },
    ] as unknown as OutputSpec[],
  };
}

function setupOpenDoc(
  doc = maskedExposureAndFlipDoc(),
  selected: number | null = null,
  selection: EditSelectionDto | null = null,
) {
  useEditorStore.setState({
    phase: 'open',
    kind: 'image',
    openId: 1,
    session: 'cafe01',
    item: { id: 7, title: 'hero', ext: 'png', kind: 'image' } as ItemSummaryDto,
    source: { kind: 'image', width: 100, height: 80, frames: null, format: 'png', audio: null },
    status: {
      rev: 3,
      head: 3,
      provisional: false,
      canUndo: true,
      canRedo: false,
      dirty: true,
      saving: null,
      needsReopen: false,
    },
    doc,
    selected,
    selectedBy: 'pointer',
    recipe: null,
    issues: [],
    warnings: [],
    acked: 0,
    pendingSteps: false,
  });
  useImageStore.setState({
    view: SINGLE_VIEW,
    ready: true,
    crop: null,
    compare: null,
    whiteBalancePick: null,
    selection,
    selectionDraft: null,
    maskOverlay: false,
    maskOverlayAuto: false,
    maskOverlayTone: 'red',
    nodeMaskOverlay: null,
    maskPaintMode: null,
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  clearMaskThumbCache();
  useToolStore.setState({ ...DEFAULT_TOOLS, tool: 'pen' });
});

afterEach(() => {
  useEditorStore.setState({
    phase: 'closed',
    session: null,
    selected: null,
    item: null,
    recipe: null,
    doc: { order: [], nodes: {}, outputs: [] },
  });
  useImageStore.setState({
    view: null,
    selection: null,
    selectionDraft: null,
    nodeMaskOverlay: null,
    maskPaintMode: null,
  });
  useRecipeStore.setState({ list: [] });
});

describe('案 3A：右パネル OpsPanel のマスク付き操作とマスクタブ', () => {
  it('マスク付き露出（4 ノード）と反転（1 ノード）を 2 行に集約し、サムネイルクリックでマスクタブへ直行する', () => {
    setupOpenDoc();
    render(<ImageOps />);

    const list = screen.getByRole('list', { name: t.stack });
    const items = within(list).getAllByRole('listitem');
    expect(items).toHaveLength(2);
    expect(within(items[0]!).getByText(opName('adjust.exposure'))).toBeTruthy();
    expect(within(items[0]!).getByText(/85%/)).toBeTruthy();
    expect(within(items[1]!).getByText(opName('image.flip'))).toBeTruthy();

    // 内部ノード名（図形マスク・合成）が独立行として露出していないこと
    expect(within(list).queryByText(opName('mask.shape'))).toBeNull();
    expect(within(list).queryByText(opName('layer.blend'))).toBeNull();

    // 24×18px マスクサムネイルボタンは .opMain の兄弟であり入れ子ではない
    const mainBtn = within(items[0]!).getByRole('button', {
      name: t.selectOp(opName('adjust.exposure')),
    });
    const thumbBtn = within(items[0]!).getByRole('button', {
      name: t.selection.openMaskTab(opName('adjust.exposure')),
    });
    expect(mainBtn.contains(thumbBtn)).toBe(false);

    // サムネイルをクリックすると展開され、最初から「マスク」タブが開く
    fireEvent.click(thumbBtn);
    expect(useEditorStore.getState().selected).toBe(3);
    const tabs = screen.getByRole('tablist', { name: t.selection.tabsLabel });
    expect(
      within(tabs).getByRole('tab', { name: t.selection.tabMask }).getAttribute('aria-selected'),
    ).toBe('true');
    expect(
      within(tabs).getByRole('tab', { name: t.selection.tabAdjust }).getAttribute('aria-selected'),
    ).toBe('false');

    // 行の有効スイッチ・削除ボタンは代表ノード blend.id (4) を渡す
    const enableSw = within(items[0]!).getByRole('switch', {
      name: t.enableOp(opName('adjust.exposure')),
    });
    fireEvent.click(enableSw);
    expect(editorStoreMod.setNodeEnabled).toHaveBeenCalledWith(4, false);

    const removeBtn = within(items[0]!).getByRole('button', {
      name: t.removeOp(opName('adjust.exposure')),
    });
    fireEvent.click(removeBtn);
    expect(editorStoreMod.removeNode).toHaveBeenCalledWith(4);
  });

  it('行の小型サムネイルとマスクタブの大サムネイルが同一 (session, rev, nodeId) で edit_mask_view を 1 回だけ共有する', async () => {
    setupOpenDoc();
    render(<ImageOps />);
    const thumbBtn = screen.getByRole('button', {
      name: t.selection.openMaskTab(opName('adjust.exposure')),
    });
    fireEvent.click(thumbBtn);
    await act(async () => {
      await Promise.resolve();
    });
    expect(editIpc.maskViewEdit).toHaveBeenCalledTimes(1);
    expect(editIpc.maskViewEdit).toHaveBeenCalledWith(
      'cafe01',
      4,
      expect.objectContaining({ frame: 0 }),
    );
  });

  it('調整タブに露出設定と不透明度フッター、マスクタブに refine 3 項目と 3 アクションが出る（WAI-ARIA Tabs キー操作・M3 チケット解除含む）', () => {
    setupOpenDoc(maskedExposureAndToneDoc(), 3);
    render(<ImageOps />);

    // 既定は「調整」タブ：露出と最下部不透明度スライダー（layer.blend id=4）
    const opacitySlider = screen.getByRole('slider', { name: t.selection.opacity });
    fireEvent.change(opacitySlider, { target: { value: '50' } });
    expect(editorStoreMod.sendParam).toHaveBeenCalledWith(4, 'opacity', {
      kind: 'nudge',
      value: 0.5,
    });

    // 仕様監査 1：タブの WAI-ARIA キーボード操作（ArrowRight/ArrowLeft・Space 非横取り）
    const adjustTab = screen.getByRole('tab', { name: t.selection.tabAdjust });
    const maskTab = screen.getByRole('tab', { name: t.selection.tabMask });
    adjustTab.focus();
    const spaceEv = new KeyboardEvent('keydown', { key: ' ', bubbles: true });
    Object.defineProperty(spaceEv, 'target', { value: adjustTab });
    expect(handleEditorKey(spaceEv)).toBe(false);
    fireEvent.keyDown(adjustTab, { key: 'ArrowRight' });
    expect(maskTab.getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(maskTab);
    expect(
      screen.getByRole('tabpanel', { name: t.selection.tabMask }).getAttribute('aria-labelledby'),
    ).toBe(maskTab.id);
    fireEvent.keyDown(maskTab, { key: 'ArrowLeft' });
    expect(adjustTab.getAttribute('aria-selected')).toBe('true');
    fireEvent.keyDown(adjustTab, { key: 'End' });
    expect(maskTab.getAttribute('aria-selected')).toBe('true');

    // mask.refine (id=2) の 3 項目（ぼかし・広げる／狭める・反転）
    vi.mocked(editorStoreMod.sendParam).mockReturnValueOnce(7).mockReturnValueOnce(8);
    const featherSlider = screen.getByRole('slider', {
      name: t.selection.refineFeather,
    }) as HTMLInputElement;
    fireEvent.pointerDown(featherSlider, { button: 0, pointerId: 1 });
    fireEvent.change(featherSlider, { target: { value: '12' } });
    expect(editorStoreMod.sendParam).toHaveBeenCalledWith(2, 'feather', {
      kind: 'drag',
      value: 12,
    });
    expect(featherSlider.value).toBe('12');
    fireEvent.pointerUp(window, { pointerId: 1 });
    expect(editorStoreMod.sendParam).toHaveBeenCalledWith(2, 'feather', { kind: 'release' });
    // M3：release が拒否されて文書値が 6 のまま acked がチケット 8 へ進むと、スライダーが永久張り付きせず 6 へ戻る
    act(() => {
      useEditorStore.setState({ acked: 8 });
    });
    expect(featherSlider.value).toBe('6');

    const morphSlider = screen.getByRole('slider', { name: t.selection.refineMorph });
    fireEvent.pointerDown(morphSlider, { button: 0, pointerId: 2 });
    fireEvent.change(morphSlider, { target: { value: '-5' } });
    expect(editorStoreMod.sendParam).toHaveBeenCalledWith(2, 'morph', {
      kind: 'drag',
      value: -5,
    });
    // Escape でドラッグキャンセル（editorKeys 経由の cancelParamDrag）
    expect(handleEditorKey(new KeyboardEvent('keydown', { key: 'Escape' }))).toBe(true);
    expect(editorStoreMod.sendParam).toHaveBeenCalledWith(2, 'morph', { kind: 'cancel' });

    const invertSw = screen.getByRole('switch', { name: t.selection.maskInvert });
    fireEvent.click(invertSw);
    expect(editorStoreMod.sendParam).toHaveBeenCalledWith(2, 'invert', {
      kind: 'set',
      value: true,
    });

    // ［キャンバスにオーバーレイを表示］トグル（プレビュー枠は maskThumbLabel で命名）
    expect(
      screen.getByRole('img', { name: t.selection.maskThumbLabel(opName('adjust.exposure')) }),
    ).toBeTruthy();
    const overlayBtn = screen.getByRole('button', { name: t.selection.showCanvasOverlay });
    expect(overlayBtn.getAttribute('aria-pressed')).toBe('false');
    fireEvent.click(overlayBtn);
    expect(useImageStore.getState().nodeMaskOverlay?.node).toBe(4);
    expect(overlayBtn.getAttribute('aria-pressed')).toBe('true');

    // ［選択範囲に戻す］
    fireEvent.click(screen.getByRole('button', { name: t.selection.loadToSelection }));
    expect(imageStoreMod.loadSelectionFromNode).toHaveBeenCalledWith(4);

    // ［マスクを外す］
    fireEvent.click(screen.getByRole('button', { name: t.selection.removeMask }));
    expect(imageStoreMod.removeNodeMask).toHaveBeenCalledWith(4);
  });

  it('C1：下流に有効な幾何操作があるマスク付き操作ではオーバーレイ・ブラシで修正・選択に戻すを無効化して理由を表示し、無効化で復帰する', () => {
    setupOpenDoc(maskedExposureAndFlipDoc(), 3);
    render(<ImageOps />);

    fireEvent.click(screen.getByRole('tab', { name: t.selection.tabMask }));
    const overlayBtn = screen.getByRole('button', {
      name: t.selection.showCanvasOverlay,
    }) as HTMLButtonElement;
    const loadBtn = screen.getByRole('button', {
      name: t.selection.loadToSelection,
    }) as HTMLButtonElement;
    const paintBtn = screen.getByRole('button', {
      name: t.selection.paintMask,
    }) as HTMLButtonElement;
    expect(overlayBtn.disabled).toBe(true);
    expect(loadBtn.disabled).toBe(true);
    expect(paintBtn.disabled).toBe(true);
    expect(screen.getByText(t.selection.downstreamGeometryMaskHint)).toBeTruthy();

    // 下流の image.flip (id=5) を無効化すると 3 ボタンが有効化し理由注記が消える
    act(() => {
      const cur = useEditorStore.getState().doc;
      useEditorStore.setState({
        doc: {
          ...cur,
          nodes: { ...cur.nodes, 5: { ...cur.nodes[5]!, enabled: false } },
        },
      });
    });
    expect(overlayBtn.disabled).toBe(false);
    expect(loadBtn.disabled).toBe(false);
    expect(paintBtn.disabled).toBe(false);
    expect(screen.queryByText(t.selection.downstreamGeometryMaskHint)).toBeNull();
  });

  it('mask.erase の調整タブは 0..100% 不透明度スライダーを出し「設定はありません」を出さない', () => {
    const nodes: EditNodeDto[] = [
      mkNode(1, 'mask.shape', [{ from: 'input', id: 0 }], { kind: 'rect' }),
      mkNode(2, 'mask.refine', [{ from: 'node', id: 1 }], { morph: 0, feather: 0, invert: false }),
      mkNode(
        3,
        'mask.erase',
        [
          { from: 'input', id: 0 },
          { from: 'node', id: 2 },
        ],
        { opacity: 0.7 },
      ),
    ];
    setupOpenDoc(
      {
        order: [1, 2, 3],
        nodes: Object.fromEntries(nodes.map((n) => [n.id, n])),
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 3 },
            format: { type: 'keep' },
            expand: { type: 'one' },
          },
        ] as unknown as OutputSpec[],
      },
      3,
    );
    render(<ImageOps />);
    expect(screen.queryByText(t.noParams)).toBeNull();
    const slider = screen.getByRole('slider', { name: t.selection.opacity }) as HTMLInputElement;
    expect(slider.value).toBe('70');
  });

  it('mask.fill のマスクタブでは［マスクを外す］を出さない', () => {
    const nodes: EditNodeDto[] = [
      mkNode(1, 'mask.shape', [{ from: 'input', id: 0 }], { kind: 'rect' }),
      mkNode(2, 'mask.refine', [{ from: 'node', id: 1 }], { morph: 0, feather: 0, invert: false }),
      mkNode(
        3,
        'mask.fill',
        [
          { from: 'input', id: 0 },
          { from: 'node', id: 2 },
        ],
        { color: [255, 0, 0, 255], opacity: 1, blend: 'over' },
      ),
    ];
    setupOpenDoc(
      {
        order: [1, 2, 3],
        nodes: Object.fromEntries(nodes.map((n) => [n.id, n])),
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 3 },
            format: { type: 'keep' },
            expand: { type: 'one' },
          },
        ] as unknown as OutputSpec[],
      },
      3,
    );
    render(<ImageOps />);
    fireEvent.click(screen.getByRole('tab', { name: t.selection.tabMask }));
    expect(screen.queryByRole('button', { name: t.selection.removeMask })).toBeNull();
    expect(screen.getByRole('button', { name: t.selection.paintMask })).toBeTruthy();
  });

  it('［ブラシで修正］でキャンバスブラシ編集とカプセルが切り替わり、ドラッグで paintNodeMask・Q/⌘A/比較抑止・Esc で終了する', () => {
    setupOpenDoc(maskedExposureAndToneDoc(), 3, ACTIVE_SELECTION);
    render(
      <>
        <EditorCanvas />
        <ToolSettings />
        <ImageOps />
      </>,
    );

    // マスクタブで［ブラシで修正］を開始
    fireEvent.click(screen.getByRole('tab', { name: t.selection.tabMask }));
    fireEvent.click(screen.getByRole('button', { name: t.selection.paintMask }));

    expect(useImageStore.getState().maskPaintMode?.node).toBe(4);
    expect(useImageStore.getState().nodeMaskOverlay?.node).toBe(4);
    expect(screen.getByText(t.selection.paintMaskBanner(opName('adjust.exposure')))).toBeTruthy();
    // 選択アクションバーは隠れ、下部カプセルはブラシ編集設定へ切り替わる
    expect(screen.queryByRole('group', { name: t.selection.actionsLabel })).toBeNull();
    expect(screen.getByRole('group', { name: t.selection.brushMode })).toBeTruthy();

    // ブラシ編集モード中は ⌥ で一時スポイト化せず、キャンバス側 ⌫ も誤爆せず、Q でオーバーレイ色調切替、⌘A/⌘D/⇧⌘I は背後選択へ漏れない
    handleEditorKey(new KeyboardEvent('keydown', { key: 'Alt', altKey: true }));
    expect(useImageStore.getState().temporary).toBeNull();
    handleEditorKey(new KeyboardEvent('keydown', { key: 'Backspace' }));
    expect(editorStoreMod.removeNode).not.toHaveBeenCalled();
    expect(useImageStore.getState().maskOverlayTone).toBe('red');
    handleEditorKey(new KeyboardEvent('keydown', { key: 'q' }));
    expect(useImageStore.getState().maskOverlayTone).toBe('scrim');
    expect(handleEditorKey(new KeyboardEvent('keydown', { key: 'a', metaKey: true }))).toBe(true);
    expect(handleEditorKey(new KeyboardEvent('keydown', { key: 'd', metaKey: true }))).toBe(true);
    expect(
      handleEditorKey(new KeyboardEvent('keydown', { key: 'i', metaKey: true, shiftKey: true })),
    ).toBe(true);
    expect(useImageStore.getState().selection?.active).toBe(true);

    // キャンバスドラッグ中は \ 比較ホールドが割り込まず、離すと commitNodeMaskBrush(4, 'subtract', ...) が呼ばれる
    const canvas = screen.getByRole('img', { name: t.canvasOf('hero') });
    canvas.setPointerCapture = vi.fn();
    fireEvent.pointerDown(canvas, {
      button: 0,
      pointerId: 10,
      clientX: 20,
      clientY: 30,
      altKey: true,
    });
    expect(handleEditorKey(new KeyboardEvent('keydown', { key: '\\' }))).toBe(false);
    expect(useImageStore.getState().compare).toBeNull();
    fireEvent.pointerMove(canvas, { pointerId: 10, clientX: 40, clientY: 50, altKey: true });
    fireEvent.pointerUp(canvas, { pointerId: 10, clientX: 40, clientY: 50, altKey: true });
    expect(imageStoreMod.commitNodeMaskBrush).toHaveBeenCalledWith(
      4,
      'subtract',
      expect.objectContaining({ shape: DEFAULT_TOOLS.selectBrushShape }),
      expect.any(Array),
    );

    // Escape でブラシ編集モード終了（同時に自動 ON だったオーバーレイも閉じる）
    act(() => {
      const handled = handleEditorKey(new KeyboardEvent('keydown', { key: 'Escape' }));
      expect(handled).toBe(true);
    });
    expect(useImageStore.getState().maskPaintMode).toBeNull();
    expect(useImageStore.getState().nodeMaskOverlay).toBeNull();
  });

  it('M1：18 行同時マウントでも同時 maskViewEdit が上限 4 並列を超えず、404 や別 rev 応答はキャッシュ汚染しない', async () => {
    setupOpenDoc(maskedExposureAndToneDoc());
    let inFlightCount = 0;
    let maxInFlight = 0;
    const resolvers: (() => void)[] = [];
    vi.mocked(editIpc.maskViewEdit).mockImplementation(async (_s, node) => {
      inFlightCount++;
      maxInFlight = Math.max(maxInFlight, inFlightCount);
      await new Promise<void>((r) => resolvers.push(r));
      inFlightCount--;
      return {
        type: 'shown',
        view: { ...FAKE_MASK_VIEW, node, rev: 3, empty: true, tiles: [] },
      };
    });

    const ids = Array.from({ length: 18 }, (_, i) => 100 + i);
    const { unmount } = render(
      <>
        {ids.map((id) => (
          <MaskThumbnail key={id} nodeId={id} variant="row" />
        ))}
      </>,
    );
    await act(async () => {
      await Promise.resolve();
    });
    expect(maxInFlight).toBeLessThanOrEqual(MAX_THUMB_CONCURRENCY);
    expect(maxInFlight).toBe(MAX_THUMB_CONCURRENCY);

    for (let round = 0; round < 10 && resolvers.length > 0; round++) {
      await act(async () => {
        const batch = resolvers.splice(0, resolvers.length);
        for (const r of batch) r();
        await Promise.resolve();
        await Promise.resolve();
      });
    }
    expect(maxInFlight).toBeLessThanOrEqual(MAX_THUMB_CONCURRENCY);
    expect(editIpc.maskViewEdit).toHaveBeenCalledTimes(18);
    unmount();

    // 404 タイルと rev 不一致応答はキャッシュ汚染しない
    clearMaskThumbCache();
    vi.mocked(editIpc.maskViewEdit).mockReset();
    const fetchSpy = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValueOnce({ ok: false, status: 404 } as Response)
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        arrayBuffer: async () => new Uint8Array(100 * 80).fill(255).buffer,
      } as unknown as Response);
    vi.mocked(editIpc.maskViewEdit)
      .mockResolvedValueOnce({
        type: 'shown',
        view: { ...FAKE_MASK_VIEW, node: 55, rev: 3, empty: false, tiles: [[0, 0]] },
      })
      .mockResolvedValueOnce({
        type: 'shown',
        view: { ...FAKE_MASK_VIEW, node: 55, rev: 99, empty: true, tiles: [] },
      })
      .mockResolvedValueOnce({
        type: 'shown',
        view: { ...FAKE_MASK_VIEW, node: 55, rev: 3, empty: false, tiles: [[0, 0]] },
      });

    const flushTicks = async () => {
      await act(async () => {
        await new Promise((r) => setTimeout(r, 0));
      });
    };

    const r1 = render(<MaskThumbnail nodeId={55} variant="row" />);
    await flushTicks();
    r1.unmount();
    expect(editIpc.maskViewEdit).toHaveBeenCalledTimes(1);
    expect(fetchSpy).toHaveBeenCalledTimes(1);

    const r2 = render(<MaskThumbnail nodeId={55} variant="row" />);
    await flushTicks();
    r2.unmount();
    expect(editIpc.maskViewEdit).toHaveBeenCalledTimes(2);
    expect(fetchSpy).toHaveBeenCalledTimes(1);

    const r3 = render(<MaskThumbnail nodeId={55} variant="row" />);
    await flushTicks();
    r3.unmount();
    expect(editIpc.maskViewEdit).toHaveBeenCalledTimes(3);
    expect(fetchSpy).toHaveBeenCalledTimes(2);

    const r4 = render(<MaskThumbnail nodeId={55} variant="row" />);
    await flushTicks();
    r4.unmount();
    expect(editIpc.maskViewEdit).toHaveBeenCalledTimes(3);
    fetchSpy.mockRestore();
  });

  it('M2：nodeMaskOverlay 表示中は背後の選択範囲があっても 60fps 点線 rAF を起動しない', () => {
    const prevMm = window.matchMedia;
    window.matchMedia = vi.fn().mockReturnValue({
      matches: false,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    });
    const rafSpy = vi.spyOn(window, 'requestAnimationFrame').mockReturnValue(1);
    const cafSpy = vi.spyOn(window, 'cancelAnimationFrame').mockImplementation(() => undefined);
    try {
      setupOpenDoc(maskedExposureAndToneDoc(), 3, ACTIVE_SELECTION);
      useImageStore.setState({
        nodeMaskOverlay: {
          node: 4,
          view: FAKE_MASK_VIEW,
          forViewRev: 3,
          forViewLevel: 0,
        },
      });
      render(
        <div>
          <SelectionOverlay />
        </div>,
      );
      expect(rafSpy).not.toHaveBeenCalled();
    } finally {
      window.matchMedia = prevMm;
      rafSpy.mockRestore();
      cafSpy.mockRestore();
    }
  });
});

describe('右パネル「操作を追加」ポップオーバーの選択範囲マスク連携', () => {
  it('選択あり時は既定 ON でマスク付き適用（下流幾何なしは選択直後挿入、下流幾何ありは末尾フォールバック）、チェック OFF で通常追加', () => {
    // 2 単位：露出（0）→ 反転（1：幾何操作あり）
    setupOpenDoc(maskedExposureAndFlipDoc(), 3, ACTIVE_SELECTION);
    render(<ImageOps />);

    fireEvent.click(screen.getByRole('button', { name: t.addOp }));
    const checkbox = screen.getByRole('checkbox', { name: t.selection.addWithSelectionLabel });
    expect((checkbox as HTMLInputElement).checked).toBe(true);

    // 下流に image.flip（幾何操作）があるため末尾フォールバック at = null で applySelectionAdjust
    const expMenu = screen.getByRole('menuitem', { name: new RegExp(opName('adjust.exposure')) });
    expect(within(expMenu).getByText(t.selection.addWithSelectionTag)).toBeTruthy();
    fireEvent.click(expMenu);
    expect(imageStoreMod.applySelectionAdjust).toHaveBeenCalledWith('adjust.exposure', null);

    // 下流幾何がない状態（1 単位目を選択、2 単位目は adjust.tone）なら直後位置 at = 1 で挿入
    const noGeoDoc = {
      order: [1, 2],
      nodes: {
        1: mkNode(1, 'adjust.exposure', [{ from: 'input', id: 0 }]),
        2: mkNode(2, 'adjust.tone', [{ from: 'node', id: 1 }]),
      },
      outputs: [
        { id: 0, from: { from: 'node', id: 2 }, format: { type: 'keep' }, expand: { type: 'one' } },
      ] as unknown as OutputSpec[],
    };
    act(() => {
      useEditorStore.setState({ doc: noGeoDoc, selected: 1 });
    });
    fireEvent.click(screen.getByRole('button', { name: t.addOp }));
    fireEvent.click(screen.getByRole('menuitem', { name: new RegExp(opName('adjust.exposure')) }));
    expect(imageStoreMod.applySelectionAdjust).toHaveBeenCalledWith('adjust.exposure', 1);

    // チェック OFF なら通常の addOp を呼ぶ
    fireEvent.click(screen.getByRole('button', { name: t.addOp }));
    fireEvent.click(screen.getByRole('checkbox', { name: t.selection.addWithSelectionLabel }));
    fireEvent.click(screen.getByRole('menuitem', { name: opName('adjust.exposure') }));
    expect(editorStoreMod.addOp).toHaveBeenCalledWith('adjust.exposure');
  });
});

describe('レシピ保存シート・レシピ詳細画面の BackboneUnit 単位化', () => {
  it('SaveRecipeSheet はマスク付き調整を 1 行で表示し、トグルで 4 ノードすべてを原子的に keep 出し入れする', async () => {
    setupOpenDoc(maskedExposureAndFlipDoc());
    render(<SaveRecipeSheet closeAfter={null} />);

    // 2 行だけ（マスク付き露出・反転）
    const checkboxes = screen.getAllByRole('checkbox');
    expect(checkboxes).toHaveLength(2);
    expect(screen.getByText(t.selection.maskedTag)).toBeTruthy();
    // 初期レシピ名は「露出 → 反転」
    const nameInput = screen.getByLabelText(saveRecipe.name) as HTMLInputElement;
    expect(nameInput.value).toBe(`${opName('adjust.exposure')} → ${opName('image.flip')}`);

    // 全選択のまま保存すると 5 ノード（1,2,3,4,5）すべてが keep に入る
    fireEvent.click(screen.getByRole('button', { name: saveRecipe.save }));
    await act(async () => {
      await Promise.resolve();
    });
    expect(recipesIpc.createRecipe).toHaveBeenCalledWith(
      `${opName('adjust.exposure')} → ${opName('image.flip')}`,
      '',
      expect.objectContaining({ keep: [1, 2, 3, 4, 5] }),
    );
  });

  it('SaveRecipeSheet でマスク付き調整を外すと 4 ノードすべてが外れ、presetDefaults ではマスク付き調整だけ残る', async () => {
    setupOpenDoc(maskedExposureAndFlipDoc());
    const { unmount } = render(<SaveRecipeSheet closeAfter={null} />);
    const checkboxes = screen.getAllByRole('checkbox');
    // 露出のチェックを外す → 反転 (5) のみ残る
    fireEvent.click(checkboxes[0]!);
    fireEvent.click(screen.getByRole('button', { name: saveRecipe.save }));
    await act(async () => {
      await Promise.resolve();
    });
    expect(recipesIpc.createRecipe).toHaveBeenLastCalledWith(
      expect.any(String),
      '',
      expect.objectContaining({ keep: [5] }),
    );
    unmount();

    // プリセットモードではマスク付き調整（露出）のみ既定 ON、反転は OFF
    render(<SaveRecipeSheet closeAfter={null} presetDefaults />);
    const pBoxes = screen.getAllByRole('checkbox') as HTMLInputElement[];
    expect(pBoxes[0]?.checked).toBe(true);
    expect(pBoxes[1]?.checked).toBe(false);
    fireEvent.click(screen.getByRole('button', { name: saveRecipe.save }));
    await act(async () => {
      await Promise.resolve();
    });
    expect(recipesIpc.createRecipe).toHaveBeenLastCalledWith(
      opName('adjust.exposure'),
      '',
      expect.objectContaining({ keep: [1, 2, 3, 4], withFormat: false }),
    );
  });

  it('RecipeView はマスク付き調整を含む DAG レシピをメインチェーン単位で集約し「マスク付き」バッジを添える', async () => {
    const doc = maskedExposureAndFlipDoc();
    vi.mocked(recipesIpc.getRecipe).mockResolvedValue({
      id: 9,
      name: '空だけ明るく',
      description: '',
      kind: 'each',
      graph: {
        schema: 4,
        inputs: [{ id: 0, role: 'main', kind: 'image' }],
        nodes: doc.order.map((id) => doc.nodes[id]!),
        outputs: doc.outputs,
      },
      bindings: [],
      mlInputs: [],
      preSteps: [],
      notes: [],
      problem: null,
      createdAt: 1_700_000_000,
      updatedAt: 1_700_000_000,
    } as unknown as recipesIpc.RecipeDto);
    useRecipeStore.setState({
      list: [
        {
          id: 9,
          name: '空だけ明るく',
          description: '',
          kind: 'each',
          nodes: 5,
          ops: ['mask.shape', 'mask.refine', 'adjust.exposure', 'layer.blend', 'image.flip'],
          bindings: 0,
          mlInputs: [],
          preSteps: [],
          createdAt: 1_700_000_000,
          updatedAt: 1_700_000_000,
        },
      ],
    });

    render(<RecipeView id={9} />);
    await screen.findByText('空だけ明るく');
    const items = screen.getAllByRole('listitem');
    expect(items).toHaveLength(2);
    expect(within(items[0]!).getByText(opName('adjust.exposure'))).toBeTruthy();
    expect(within(items[0]!).getByText(t.selection.maskedTag)).toBeTruthy();
    expect(within(items[1]!).getByText(opName('image.flip'))).toBeTruthy();
  });
});
