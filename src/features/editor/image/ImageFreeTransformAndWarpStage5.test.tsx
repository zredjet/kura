import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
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
  type EditStepDto,
  type EditStepResultDto,
  maskViewEdit,
  openEdit,
  selectionOpEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { useNoticeStore } from '../../../stores/noticeStore';
import { handleEditorKey } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { closeEditor, editorUndo, useEditorStore } from '../editorStore';
import {
  clampQuadTransition,
  decomposeCanvasQuad,
  isValidTransformQuad,
  projectBoxCornersToRef,
  type Quad,
  quadToCanvas,
  rotateCanvasQuad,
  shearCanvasQuadX,
  shearCanvasQuadY,
  transformOutputBoundsExact,
  UNIT_QUAD,
  warpOutputBoundsExact,
  warpPresetGrid,
} from './freeTransformMath';
import { FreeTransformOverlay } from './FreeTransformOverlay';
import { ImageMaskPane } from './ImageMaskPane';
import { ImageTools } from './ImageParts';
import {
  cancelFreeTransform,
  confirmFreeTransform,
  editorController,
  retouchStreamEnd,
  retouchStreamStart,
  selectLayer,
  selectLayerWithModifiers,
  selectTool,
  startFreeTransform,
  startNodeMaskTransform,
  startSelectionMaskTransform,
  startSelectionPixelsTransform,
  switchFreeTransformMode,
  updateFreeTransformField,
  useImageStore,
} from './imageStore';
import { ImageToolRail } from './ImageToolRail';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, parseSettings, useToolStore } from './toolStore';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  selectionOpEdit: vi.fn(),
  maskViewEdit: vi.fn(async () => ({
    type: 'shown',
    view: {
      node: 10,
      rev: 1,
      level: 0,
      width: 600,
      height: 400,
      tile: 256,
      tiles: [],
    },
  })),
  closeEdit: vi.fn(async () => undefined),
  listEditFormats: vi.fn(async () => ({ current: 'png', formats: [] })),
  listPendingSaves: vi.fn(async () => []),
  histogramEdit: vi.fn(async () => null),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;

function makeItem(id = 1, w = 600, h = 400): ItemSummaryDto {
  return {
    id,
    hash: `${id.toString(16).padStart(64, '0')}`,
    title: `photo-${id}`,
    ext: 'png',
    kind: 'image',
    sizeBytes: 4096,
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
    width: 600,
    height: 400,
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
    canvasWidth: 600,
    canvasHeight: 400,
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
    fullWidth: 600,
    fullHeight: 400,
    width: 600,
    height: 400,
    frames: [{ index: 0, x: 0, y: 0, w: 600, h: 400, durationMs: null }],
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
    dirty: false,
    canUndo: false,
    canRedo: false,
    provisional: false,
    saving: null,
    needsReopen: false,
    ...overrides,
  };
}

function makeStepResult(
  layers: EditLayerTreeDto | null,
  options: {
    rev?: number;
    provisional?: boolean;
    nodes?: EditNodeDto[];
    viewOverrides?: Partial<EditImageView>;
    selection?: EditSelectionDto | null;
  } = {},
): EditStepResultDto {
  const rev = options.rev ?? 2;
  const provisional = options.provisional ?? false;
  return {
    status: makeStatus({
      rev,
      head: provisional ? 1 : rev,
      dirty: !provisional,
      canUndo: !provisional,
      provisional,
    }),
    doc: options.nodes
      ? {
          base: null,
          order: options.nodes.map((n) => n.id),
          nodes: options.nodes,
          outputs: [
            {
              id: 0,
              from:
                options.nodes.length > 0
                  ? { from: 'node', id: options.nodes[options.nodes.length - 1]!.id }
                  : { from: 'input', id: 0 },
              format: { type: 'keep' },
              quantize: null,
              expand: { type: 'one' },
            },
          ],
        }
      : {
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
    created: [],
    rejected: null,
    notices: [],
    view: { type: 'shown', view: makeView(layers, { rev, ...options.viewOverrides }) },
    selection: options.selection ?? null,
  };
}

function makeSelection(overrides: Partial<EditSelectionDto> = {}): EditSelectionDto {
  return {
    active: true,
    provisional: false,
    gen: 1,
    level: 0,
    fullWidth: 600,
    fullHeight: 400,
    width: 600,
    height: 400,
    tile: 256,
    bounds: { x: 100, y: 80, w: 200, h: 150 },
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

async function openTestEditor(
  layers: EditLayerTreeDto | null = makeTree([makeLayer(10)]),
  options: {
    width?: number;
    height?: number;
    format?: string;
    sourceKind?: 'image' | 'frames';
    nodes?: EditNodeDto[];
    viewOverrides?: Partial<EditImageView>;
    selection?: EditSelectionDto | null;
  } = {},
) {
  const w = options.width ?? 600;
  const h = options.height ?? 400;
  const format = options.format ?? 'rgba8';
  const item = makeItem(1, w, h);
  const nodes = options.nodes ?? [];
  const initView = makeView(layers, {
    fullWidth: w,
    fullHeight: h,
    width: w,
    height: h,
    format,
    frames:
      options.sourceKind === 'frames'
        ? [
            { index: 0, x: 0, y: 0, w, h, durationMs: 100 },
            { index: 1, x: w, y: 0, w, h, durationMs: 100 },
          ]
        : [{ index: 0, x: 0, y: 0, w, h, durationMs: null }],
    ...options.viewOverrides,
  });
  const opened: EditOpenedDto = {
    session: '0123456789abcdef',
    itemId: item.id,
    baseVersion: 0,
    source: {
      kind: options.sourceKind ?? 'image',
      width: w,
      height: h,
      frames: options.sourceKind === 'frames' ? 2 : 1,
      format,
      audio: null,
    },
    originalFormat: 'png',
    pixelArt: false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: {
      status: makeStatus(),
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
      created: [],
      rejected: null,
      notices: [],
      view: { type: 'shown', view: initView },
      selection: options.selection ?? null,
    },
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
  vi.mocked(openEdit).mockResolvedValue(opened);
  vi.mocked(viewEdit).mockResolvedValue({
    status: makeStatus(),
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
    created: [],
    rejected: null,
    notices: [],
    view: { type: 'shown', view: initView },
    selection: options.selection ?? null,
  });
  vi.mocked(stepEdit).mockImplementation(async (_session, steps) => {
    const isPrev = steps.some(
      (s) =>
        ('commitMode' in s && s.commitMode === 'preview') ||
        s.type === 'paintStream' ||
        s.type === 'preview',
    );
    return makeStepResult(layers, {
      provisional: isPrev,
      nodes,
      viewOverrides: { fullWidth: w, fullHeight: h, width: w, height: h, format },
    });
  });
  vi.mocked(selectionOpEdit).mockImplementation(async (_session, op) => {
    const isCancel = op.type === 'cancelPreview';
    return {
      type: 'shown',
      selection: makeSelection({ gen: isCancel ? 1 : 2 }),
    };
  });
  await act(async () => {
    await openEditor(item);
  });
  editorController()?.resize(w, h, 1);
  // 1:1 座標系にしてテストのポインタ座標検証を明快にする
  const ctrl = editorController();
  if (ctrl) {
    ctrl.actualSize();
    const tf = ctrl.transform;
    ctrl.panBy(-tf.ox, -tf.oy);
  }
  return item;
}

function pressKey(key: string, init: KeyboardEventInit = {}): boolean {
  const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  return handleEditorKey(e);
}

function lastSentSteps(): EditStepDto[] {
  const calls = vi.mocked(stepEdit).mock.calls;
  return calls.length > 0 ? (calls[calls.length - 1]![1] as EditStepDto[]) : [];
}

function allSentSteps(): EditStepDto[] {
  return vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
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

// ===== 1. 左ツールレール 12 枠組化・空括弧なし・複数フレーム／Indexed8・ショートカット =====

describe('M24 段 5：左ツールレール 12 枠組化・空括弧ゼロ・複数フレーム／Indexed8・ショートカット', () => {
  it('12 枠＋区切り 2 本＋9 組を維持し、枠 1（移動・変形）のワープに空括弧 () を一切出さない', async () => {
    await openTestEditor();
    const { container } = render(<ImageToolRail />);
    const rail = container.querySelector('[data-editor-rail]')!;
    expect(rail.querySelectorAll('button')).toHaveLength(12);
    expect(rail.querySelectorAll('[role="separator"]')).toHaveLength(2);
    expect(rail.querySelectorAll('[data-tool-group]')).toHaveLength(9);
    for (const svg of rail.querySelectorAll('svg')) {
      expect(svg).toHaveAttribute('aria-hidden', 'true');
    }

    // 枠 1（移動・変形・ナビ）を右クリック展開 → 5 項目（移動 V / 手のひら H / 自由変形 ⌘T / ワープ [空括弧なし] / ゆがみ Y）
    const tfBtn = rail.querySelector<HTMLButtonElement>('[data-tool-group="transform"]')!;
    fireEvent.contextMenu(tfBtn);
    const menu = screen.getByRole('menu', { name: t.toolGroups.transform });
    const items = within(menu).getAllByRole('menuitemradio');
    expect(items).toHaveLength(5);
    const warpItem = within(menu).getByRole('menuitemradio', { name: t.toolNames.warp });
    expect(warpItem.textContent).not.toContain('()');
    expect(warpItem.textContent).not.toContain('（）');
    expect(warpItem.getAttribute('title')).toBe(t.toolNames.warp);
    // ワープにはショートカットキーチップが存在しない
    expect(warpItem.querySelectorAll('span')).toHaveLength(1);

    // ワープを選んだあとも親ボタンの aria-label / title に空括弧 () が出ない
    fireEvent.click(warpItem);
    expect(useImageStore.getState().freeTransform?.mode).toBe('warp');
    expect(tfBtn.getAttribute('aria-label')).not.toMatch(/（\s*）|\(\s*\)|（・/);
    expect(tfBtn.getAttribute('title')).not.toMatch(/（\s*）|\(\s*\)|（・/);
  });

  it('複数フレーム時は枠 1 全項目無効、枠 3（切り抜き・遠近）は組無効にせず遠近のみ無効＋crop フォールバック、1 コマ Indexed8 では全変形ツールが有効', async () => {
    // 1) 複数フレーム（直前に perspective を記憶していても crop へフォールバック）
    useToolStore.setState({
      toolGroups: { ...DEFAULT_TOOLS.toolGroups, cropPerspective: 'perspective' },
    });
    await openTestEditor(null, { sourceKind: 'frames' });
    const { container, rerender } = render(<ImageToolRail />);
    const rail = container.querySelector('[data-editor-rail]')!;

    // 案 R-A1：複数フレーム時も枠 1 は手のひら (H) を有効維持（他 4 項目は個別無効＋hand へフォールバック）
    const tfBtn = rail.querySelector<HTMLButtonElement>('[data-tool-group="transform"]')!;
    expect(tfBtn).not.toBeDisabled();
    expect(tfBtn.getAttribute('aria-label')).toContain(t.toolNames.hand);
    fireEvent.contextMenu(tfBtn);
    const tfMenu = screen.getByRole('menu', { name: t.toolGroups.transform });
    expect(within(tfMenu).getByRole('menuitemradio', { name: /手のひら/ })).not.toBeDisabled();
    expect(within(tfMenu).getByRole('menuitemradio', { name: /移動/ })).toBeDisabled();
    expect(within(tfMenu).getByRole('menuitemradio', { name: /自由変形/ })).toBeDisabled();
    expect(within(tfMenu).getByRole('menuitemradio', { name: /^ワープ$/ })).toBeDisabled();
    expect(within(tfMenu).getByRole('menuitemradio', { name: /ゆがみ/ })).toBeDisabled();
    fireEvent.keyDown(window, { key: 'Escape' });

    // 枠 3 は有効のまま、表示ツールは切り抜き（C）へフォールバック
    const cpBtn = rail.querySelector<HTMLButtonElement>('[data-tool-group="cropPerspective"]')!;
    expect(cpBtn).not.toBeDisabled();
    expect(cpBtn.getAttribute('aria-label')).toContain(t.toolNames.crop);

    // 枠 3 ポップオーバー内：切り抜き有効・遠近の補正のみ個別無効
    fireEvent.contextMenu(cpBtn);
    const cpMenu = screen.getByRole('menu', { name: t.toolGroups.cropPerspective });
    const cropItem = within(cpMenu).getByRole('menuitemradio', { name: /切り抜き/ });
    const perspItem = within(cpMenu).getByRole('menuitemradio', { name: /遠近の補正/ });
    expect(cropItem).not.toBeDisabled();
    expect(perspItem).toBeDisabled();
    expect(perspItem).toHaveAttribute('title', t.transform.perspectiveFramesUnavailable);

    // 2) 1 コマ Indexed8 画像では移動・変形 4 種も切り抜き・遠近 2 種もすべて有効（自動 Rgba8 昇格）
    await closeEditor();
    await openTestEditor(null, { format: 'indexed8' });
    rerender(<ImageToolRail />);
    const tfBtnIdx = container.querySelector<HTMLButtonElement>('[data-tool-group="transform"]')!;
    const cpBtnIdx = container.querySelector<HTMLButtonElement>(
      '[data-tool-group="cropPerspective"]',
    )!;
    expect(tfBtnIdx).not.toBeDisabled();
    expect(cpBtnIdx).not.toBeDisabled();
    fireEvent.contextMenu(tfBtnIdx);
    const idxMenu = screen.getByRole('menu', { name: t.toolGroups.transform });
    for (const item of within(idxMenu).getAllByRole('menuitemradio')) {
      expect(item).not.toBeDisabled();
    }
  });

  it('V / Y / C / ⇧C / ⌘T ショートカットおよび確定モードツールの起動時非復元（parseSettings）が仕様通り動く', async () => {
    expect(parseSettings(JSON.stringify({ tool: 'freeTransform' })).tool).toBe(DEFAULT_TOOLS.tool);
    expect(parseSettings(JSON.stringify({ tool: 'warp' })).tool).toBe(DEFAULT_TOOLS.tool);
    expect(parseSettings(JSON.stringify({ tool: 'perspective' })).tool).toBe(DEFAULT_TOOLS.tool);

    await openTestEditor();

    act(() => {
      pressKey('v');
    });
    expect(useToolStore.getState().tool).toBe('move');

    act(() => {
      pressKey('y');
    });
    expect(useToolStore.getState().tool).toBe('liquify');

    act(() => {
      pressKey('C', { shiftKey: true, code: 'KeyC' });
    });
    expect(useToolStore.getState().tool).toBe('perspective');

    act(() => {
      pressKey('c', { shiftKey: false, code: 'KeyC' });
    });
    expect(useToolStore.getState().tool).toBe('crop');
    expect(useImageStore.getState().crop).not.toBeNull();

    // ⌘T で切り抜きを閉じて自由変形を開始
    act(() => {
      pressKey('t', { metaKey: true, code: 'KeyT' });
    });
    expect(useImageStore.getState().crop).toBeNull();
    expect(useImageStore.getState().freeTransform?.mode).toBe('free');
    expect(useImageStore.getState().freeTransform?.target.kind).toBe('layer');
  });
});

// ===== 2. 純粋幾何・3:2 非正方形回転ゼロ歪み・凸性クランプ・0px ドリフト再編集 =====

describe('M24 段 5：3:2 非正方形回転ゼロ歪み・凸性クランプ・既存ノード 0px ドリフト再編集', () => {
  it('600×400（3:2）画像の回転でシアー歪み 0・辺長厳密保存', async () => {
    await openTestEditor(makeTree([makeLayer(10, { width: 600, height: 400 })]), {
      width: 600,
      height: 400,
    });
    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 90 });
    });
    const ft = useImageStore.getState().freeTransform!;
    const cq = quadToCanvas(ft.corners, ft.boxRect);
    const ux = cq[1][0] - cq[0][0];
    const uy = cq[1][1] - cq[0][1];
    const vx = cq[3][0] - cq[0][0];
    const vy = cq[3][1] - cq[0][1];
    expect(Math.hypot(ux, uy)).toBeCloseTo(600, 6);
    expect(Math.hypot(vx, vy)).toBeCloseTo(400, 6);
    expect(ux * vx + uy * vy).toBeCloseTo(0, 6);

    // 45° でも完全直交
    const rot45 = rotateCanvasQuad(
      quadToCanvas(UNIT_QUAD, { x: 0, y: 0, w: 600, h: 400 }),
      [300, 200],
      Math.PI / 4,
    );
    const e1x = rot45[1][0] - rot45[0][0];
    const e1y = rot45[1][1] - rot45[0][1];
    const e2x = rot45[3][0] - rot45[0][0];
    const e2y = rot45[3][1] - rot45[0][1];
    expect(Math.hypot(e1x, e1y)).toBeCloseTo(600, 6);
    expect(Math.hypot(e2x, e2y)).toBeCloseTo(400, 6);
    expect(e1x * e2x + e1y * e2y).toBeCloseTo(0, 6);
  });

  it('⌘ 1 隅遠近で対角線越え／範囲外へドラッグしても凸性維持クランプで常に有効クアッドを守る（サブボックス選択含む）', () => {
    const full = { x: 0, y: 0, w: 600, h: 400 };
    // 左上を右下 (1.5, 1.5) へ突き抜ける不正候補
    const concave: Quad = [
      [1.5, 1.5],
      [1, 0],
      [1, 1],
      [0, 1],
    ];
    const clamped = clampQuadTransition(UNIT_QUAD, concave, full, full, true);
    expect(isValidTransformQuad(clamped, 1)).toBe(true);

    // サブボックス選択 (100,80,200,150) 上で極端な 1 隅遠近をかけても親バッファ射影四隅まで有効
    const selBox = { x: 100, y: 80, w: 200, h: 150 };
    const extremeSub: Quad = [
      [0.45, 0.45],
      [1, 0],
      [1, 1],
      [0, 1],
    ];
    const clampedSub = clampQuadTransition(UNIT_QUAD, extremeSub, selBox, full, true);
    expect(isValidTransformQuad(clampedSub, 1)).toBe(true);
    const projected = projectBoxCornersToRef(clampedSub, selBox, full);
    expect(projected).not.toBeNull();
    expect(isValidTransformQuad(projected!, 1)).toBe(true);
  });

  it('既存 transform_node を持つレイヤーを V 移動後に再度 ⌘T で開いても 0px ドリフトで再編集できる（warp_node も同様）', async () => {
    const savedCorners: Quad = [
      [-0.1, -0.05],
      [1.1, 0.05],
      [1.05, 1.1],
      [-0.05, 0.95],
    ];
    const iw = 200;
    const ih = 100;
    const { x0, y0, ow, oh } = transformOutputBoundsExact(savedCorners, iw, ih, 'expand');
    // 元の base_offset = (40, 30) に対して V 移動 (+25, -10) → 新 base_offset = (65, 20)
    // よって Rust 側の layer.offset = (65 + x0, 20 + y0)
    const layerOffset = { x: 65 + x0, y: 20 + y0 };
    const tNode: EditNodeDto = {
      id: 21,
      op: 'image.transform',
      v: 1,
      enabled: true,
      inputs: [{ from: 'node', id: 20 }],
      params: {
        corners: savedCorners.map(([x, y]) => [x, y]),
        canvas: 'expand',
        outside: 'transparent',
        filter: 'bilinear',
      },
      log: null,
    };
    const layer = makeLayer(10, {
      offset: layerOffset,
      width: ow,
      height: oh,
      transformNode: 21,
      transformBaseWidth: iw,
      transformBaseHeight: ih,
    });
    await openTestEditor(makeTree([layer]), { nodes: [tNode] });

    act(() => {
      startFreeTransform('free');
    });
    const ft = useImageStore.getState().freeTransform!;
    expect(ft.refRect).toEqual({ x: 65, y: 20, w: 200, h: 100 });
    expect(ft.corners).toEqual(savedCorners);
    expect(ft.filter).toBe('bilinear');

    // 未変更のまま Enter 確定 → 0 操作（stepEdit 呼ばれない）
    vi.mocked(stepEdit).mockClear();
    act(() => {
      confirmFreeTransform();
    });
    expect(stepEdit).not.toHaveBeenCalled();

    // 既存 warp_node の 0px ドリフト復元も検証
    const archPts = warpPresetGrid('arch', 3, 3, 0.5);
    const wb = warpOutputBoundsExact(3, 3, archPts, iw, ih, 'expand');
    const wNode: EditNodeDto = {
      id: 22,
      op: 'image.warp',
      v: 1,
      enabled: true,
      inputs: [{ from: 'node', id: 20 }],
      params: {
        cols: 3,
        rows: 3,
        points: archPts,
        canvas: 'expand',
        outside: 'transparent',
        filter: 'lanczos3',
      },
      log: null,
    };
    const wLayer = makeLayer(10, {
      offset: { x: 50 + wb.x0, y: 40 + wb.y0 },
      width: wb.ow,
      height: wb.oh,
      warpNode: 22,
      transformBaseWidth: iw,
      transformBaseHeight: ih,
    });
    await closeEditor();
    await openTestEditor(makeTree([wLayer]), { nodes: [wNode] });
    act(() => {
      startFreeTransform('warp');
    });
    const wFt = useImageStore.getState().freeTransform!;
    expect(wFt.refRect).toEqual({ x: 50, y: 40, w: 200, h: 100 });
    expect(wFt.warpPoints).toEqual(archPts);
  });
});

// ===== 3. 自由変形オーバーレイ操作（8 ハンドル・回転・⌘遠近・⇧⌘シアー・ピボット・Escape 2 段・矢印・詳細ポップオーバー） =====

describe('M24 段 5：FreeTransformOverlay・ToolSettings・TransformDetailPopover 対話操作', () => {
  it('8 ハンドル／ピボット移動／⌘ 1 隅遠近／⇧⌘ 辺シアー／枠外回転（⇧15°）／ドラッグ中 Esc 1 段ロールバック／矢印移動／詳細ポップオーバー／Enter 確定', async () => {
    await openTestEditor();
    const { container } = render(
      <>
        <FreeTransformOverlay />
        <ToolSettings />
      </>,
    );

    act(() => {
      pressKey('t', { metaKey: true, code: 'KeyT' });
    });

    const overlay = container.querySelector<HTMLDivElement>(
      '[data-free-transform-overlay="free"]',
    )!;
    expect(overlay).not.toBeNull();
    expect(overlay.querySelectorAll('[data-ft-handle]')).toHaveLength(8);
    expect(overlay.querySelector('[data-ft-pivot="true"]')).not.toBeNull();

    // 1) ドラッグ中に Escape → その 1 ドラッグだけ巻き戻し、セッションは維持される
    const tlHandle = overlay.querySelector<HTMLElement>('[data-ft-handle="tl"]')!;
    fireEvent.pointerDown(tlHandle, {
      button: 0,
      pointerId: 1,
      clientX: 0,
      clientY: 0,
      metaKey: true,
    });
    fireEvent.pointerMove(overlay, {
      pointerId: 1,
      clientX: 60,
      clientY: 40,
      metaKey: true,
    });
    expect(useImageStore.getState().freeTransform!.corners[0][0]).toBeGreaterThan(0.05);

    act(() => {
      pressKey('Escape');
    });
    // 1 ドラッグだけロールバックしセッション継続
    expect(useImageStore.getState().freeTransform).not.toBeNull();
    expect(useImageStore.getState().freeTransform!.corners).toEqual(UNIT_QUAD);
    // ロールバック後の pointermove は無視される
    fireEvent.pointerMove(overlay, { pointerId: 1, clientX: 120, clientY: 80, metaKey: true });
    expect(useImageStore.getState().freeTransform!.corners).toEqual(UNIT_QUAD);
    fireEvent.pointerUp(overlay, { pointerId: 1 });

    // 2) ⌘ 1 隅遠近ドラッグ（左上だけ移動、他 3 隅は不変）
    fireEvent.pointerDown(tlHandle, {
      button: 0,
      pointerId: 2,
      clientX: 0,
      clientY: 0,
      metaKey: true,
    });
    fireEvent.pointerMove(overlay, {
      pointerId: 2,
      clientX: 60,
      clientY: 40,
      metaKey: true,
    });
    fireEvent.pointerUp(overlay, { pointerId: 2 });
    const afterPersp = useImageStore.getState().freeTransform!.corners;
    expect(afterPersp[0][0]).toBeCloseTo(60 / 600, 4);
    expect(afterPersp[0][1]).toBeCloseTo(40 / 400, 4);
    expect(afterPersp[1]).toEqual([1, 0]);
    expect(afterPersp[2]).toEqual([1, 1]);
    expect(afterPersp[3]).toEqual([0, 1]);

    // 3) ⇧⌘＋上辺ドラッグで辺シアー（上辺 TL/TR のみ右へシフト）
    const tHandle = overlay.querySelector<HTMLElement>('[data-ft-handle="t"]')!;
    const beforeShear = useImageStore.getState().freeTransform!.corners;
    fireEvent.pointerDown(tHandle, {
      button: 0,
      pointerId: 3,
      clientX: 300,
      clientY: 0,
      metaKey: true,
      shiftKey: true,
    });
    fireEvent.pointerMove(overlay, {
      pointerId: 3,
      clientX: 330,
      clientY: 0,
      metaKey: true,
      shiftKey: true,
    });
    fireEvent.pointerUp(overlay, { pointerId: 3 });
    const afterShear = useImageStore.getState().freeTransform!.corners;
    expect(afterShear[0][0]).toBeGreaterThan(beforeShear[0][0]);
    expect(afterShear[1][0]).toBeGreaterThan(beforeShear[1][0]);
    expect(afterShear[2]).toEqual(beforeShear[2]);
    expect(afterShear[3]).toEqual(beforeShear[3]);

    // 4) ピボットドラッグ＆ダブルクリック中心リセット
    const pivot = overlay.querySelector<HTMLElement>('[data-ft-pivot="true"]')!;
    fireEvent.pointerDown(pivot, { button: 0, pointerId: 4, clientX: 300, clientY: 200 });
    fireEvent.pointerMove(overlay, { pointerId: 4, clientX: 150, clientY: 120 });
    fireEvent.pointerUp(overlay, { pointerId: 4 });
    expect(useImageStore.getState().freeTransform!.pivotCanvas).toEqual([150, 120]);
    fireEvent.doubleClick(pivot);
    expect(useImageStore.getState().freeTransform!.pivotCanvas[0]).toBeGreaterThan(250);

    // 5) 詳細ポップオーバー（リセット→矢印移動 1px / ⇧10px→枠外ドラッグ回転 ⇧15°）
    const detailBtn = screen.getByRole('button', { name: t.transform.detailTitleFree });
    fireEvent.click(detailBtn);
    const dialog = screen.getByRole('dialog', { name: t.transform.detailTitleFree });
    fireEvent.click(within(dialog).getByRole('button', { name: t.transform.reset }));
    expect(useImageStore.getState().freeTransform!.corners).toEqual(UNIT_QUAD);
    // ポップオーバー表示中の Escape はポップオーバーだけ閉じ、自由変形は維持
    act(() => {
      fireEvent.keyDown(window, { key: 'Escape' });
    });
    expect(screen.queryByRole('dialog', { name: t.transform.detailTitleFree })).toBeNull();
    expect(useImageStore.getState().freeTransform).not.toBeNull();

    // 矢印移動（1px と ⇧10px）
    act(() => {
      pressKey('ArrowRight');
      pressKey('ArrowDown', { shiftKey: true });
    });
    const nudgedCq = quadToCanvas(
      useImageStore.getState().freeTransform!.corners,
      useImageStore.getState().freeTransform!.boxRect,
    );
    expect(nudgedCq[0][0]).toBeCloseTo(1, 5);
    expect(nudgedCq[0][1]).toBeCloseTo(10, 5);

    // 枠外ドラッグ回転（⇧ で 15° 刻み吸着）
    const curPivot = useImageStore.getState().freeTransform!.pivotCanvas;
    fireEvent.pointerDown(overlay, {
      button: 0,
      pointerId: 5,
      clientX: curPivot[0] + 400,
      clientY: curPivot[1],
    });
    fireEvent.pointerMove(overlay, {
      pointerId: 5,
      clientX: curPivot[0] + 380,
      clientY: curPivot[1] + 120,
      shiftKey: true,
    });
    fireEvent.pointerUp(overlay, { pointerId: 5 });
    const rotDeg = decomposeCanvasQuad(
      quadToCanvas(
        useImageStore.getState().freeTransform!.corners,
        useImageStore.getState().freeTransform!.boxRect,
      ),
    ).angleDeg;
    expect(Math.abs(rotDeg % 15)).toBeLessThan(1e-6);

    // Enter で 1 操作確定（先に直前プレビューを settle させてから確定ステップ単独を確認）
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    vi.mocked(stepEdit).mockClear();
    act(() => {
      pressKey('Enter');
    });
    await waitFor(() => {
      expect(stepEdit).toHaveBeenCalled();
    });
    const commitSteps = lastSentSteps();
    expect(commitSteps).toHaveLength(1);
    expect(commitSteps[0]).toMatchObject({
      type: 'setLayerFreeTransform',
      commitMode: 'step',
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
  });
});

// ===== 4. ワープ制御格子ドラッグ・プリセット・格子分割変更・タブ切替 =====

describe('M24 段 5：ワープ制御格子ドラッグ・プリセット・格子分割変更・モード切替', () => {
  it('［自由変形｜ワープ］タブ切替・16 制御点ドラッグ・プリセット適用・格子 2×2/3×3/4×4 変更・適用確定が動く', async () => {
    await openTestEditor();
    const { container } = render(
      <>
        <FreeTransformOverlay />
        <ToolSettings />
      </>,
    );

    act(() => {
      startFreeTransform('free');
    });
    const warpTab = screen.getByRole('tab', { name: t.transform.modeWarp });
    fireEvent.click(warpTab);
    expect(warpTab).toHaveAttribute('aria-selected', 'true');

    const overlay = container.querySelector<HTMLDivElement>(
      '[data-free-transform-overlay="warp"]',
    )!;
    expect(overlay).not.toBeNull();
    // 既定 3×3 格子 → 16 制御点・8 本の Catmull-Rom SVG パス
    expect(overlay.querySelectorAll('[data-warp-point]')).toHaveLength(16);
    expect(overlay.querySelectorAll('svg path')).toHaveLength(8);

    // 制御点ドラッグ → setLayerWarp(preview)
    const pt5 = overlay.querySelector<HTMLElement>('[data-warp-point="5"]')!;
    fireEvent.pointerDown(pt5, { button: 0, pointerId: 10, clientX: 200, clientY: 133 });
    fireEvent.pointerMove(overlay, { pointerId: 10, clientX: 240, clientY: 170 });
    fireEvent.pointerUp(overlay, { pointerId: 10 });
    await waitFor(() => {
      expect(
        allSentSteps().some((s) => s.type === 'setLayerWarp' && s.commitMode === 'preview'),
      ).toBe(true);
    });

    // 形プリセット選択（アーチ）
    const shapeSelect = screen.getByLabelText(t.transform.shape);
    fireEvent.change(shapeSelect, { target: { value: 'arch' } });
    expect(useImageStore.getState().freeTransform!.warpPreset).toBe('arch');
    expect(useImageStore.getState().freeTransform!.warpPoints).toEqual(
      warpPresetGrid('arch', 3, 3, 0.5),
    );

    // ［詳細 ▾］から格子分割を 4×4 へ変更 → 25 制御点
    fireEvent.click(screen.getByRole('button', { name: t.transform.detailTitleWarp }));
    const dialog = screen.getByRole('dialog', { name: t.transform.detailTitleWarp });
    fireEvent.click(within(dialog).getByRole('button', { name: t.transform.gridSizes['4'] }));
    expect(overlay.querySelectorAll('[data-warp-point]')).toHaveLength(25);

    // 2×2 へ変更 → 9 制御点
    fireEvent.click(within(dialog).getByRole('button', { name: t.transform.gridSizes['2'] }));
    expect(overlay.querySelectorAll('[data-warp-point]')).toHaveLength(9);

    // 適用ボタンで setLayerWarp(step) 確定
    vi.mocked(stepEdit).mockClear();
    fireEvent.click(screen.getByRole('button', { name: t.transform.apply }));
    await waitFor(() => {
      expect(stepEdit).toHaveBeenCalled();
    });
    expect(lastSentSteps()[0]).toMatchObject({
      type: 'setLayerWarp',
      cols: 2,
      rows: 2,
      commitMode: 'step',
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
  });
});

// ===== 5. 選択範囲の変形 UI（選択画素変形・選択マスク変形・ノードマスク変形） =====

describe('M24 段 5：選択アクションバー［変形］・［整える ▾］→［選択範囲を変形］・ノードマスク変形', () => {
  it('選択アクションバー［変形］で TransformSelectedPixels 起動・上段帯抑止・ワープタブ無効・確定まで通る', async () => {
    await openTestEditor(makeTree([makeLayer(10)]), { selection: makeSelection() });
    render(<ToolSettings />);

    // 選択アクションバーに［変形］がある
    const actionBar = screen.getByRole('group', { name: t.selection.actionsLabel });
    const tfBtn = within(actionBar).getByRole('button', { name: t.selection.applyTransform });
    fireEvent.click(tfBtn);

    const ft = useImageStore.getState().freeTransform!;
    expect(ft.target.kind).toBe('selectionPixels');
    expect(ft.boxRect).toEqual({ x: 100, y: 80, w: 200, h: 150 });
    // 確定モード中は上段選択アクションバーを抑止して二重表示を防ぐ
    expect(screen.queryByRole('group', { name: t.selection.actionsLabel })).toBeNull();
    // ワープタブは選択画素変形では無効（ツールチップ付き）
    const warpTab = screen.getByRole('tab', { name: t.transform.modeWarp });
    expect(warpTab).toBeDisabled();
    expect(warpTab).toHaveAttribute('title', t.transform.warpDisabledSelectionPixels);

    // 角度回転 → preview → 適用で transformSelectedPixels(step)
    act(() => {
      updateFreeTransformField({ angleDeg: 15 });
    });
    await waitFor(() => {
      expect(
        allSentSteps().some(
          (s) => s.type === 'transformSelectedPixels' && s.commitMode === 'preview',
        ),
      ).toBe(true);
    });
    vi.mocked(stepEdit).mockClear();
    fireEvent.click(screen.getByRole('button', { name: t.transform.apply }));
    await waitFor(() => {
      expect(stepEdit).toHaveBeenCalled();
    });
    expect(lastSentSteps()[0]).toMatchObject({
      type: 'transformSelectedPixels',
      commitMode: 'step',
    });
  });

  it('［整える ▾］→［選択範囲を変形］で SelectionOp::{Transform, Warp} プレビュー・取消・確定が動く', async () => {
    await openTestEditor(makeTree([makeLayer(10)]), { selection: makeSelection() });
    render(<ToolSettings />);

    const refineBtn = screen.getByRole('button', { name: t.selection.refine });
    fireEvent.click(refineBtn);
    const pop = screen.getByRole('dialog', { name: t.selection.refineTitle });
    fireEvent.click(within(pop).getByRole('button', { name: t.selection.refineTransformMask }));

    expect(useImageStore.getState().freeTransform?.target.kind).toBe('selectionMask');
    expect(screen.queryByRole('dialog', { name: t.selection.refineTitle })).toBeNull();

    // 自由変形プレビュー → SelectionOp::Transform(preview: true)
    vi.mocked(selectionOpEdit).mockClear();
    act(() => {
      updateFreeTransformField({ angleDeg: 20 });
    });
    await waitFor(() => {
      expect(selectionOpEdit).toHaveBeenCalledWith(
        '0123456789abcdef',
        expect.objectContaining({ type: 'transform', preview: true }),
        expect.anything(),
      );
    });

    // ワープへ切替 → プリセット → Enter で SelectionOp::Warp(preview: false)
    act(() => {
      switchFreeTransformMode('warp');
    });
    fireEvent.change(screen.getByLabelText(t.transform.shape), { target: { value: 'flag' } });
    await waitFor(() => {
      expect(selectionOpEdit).toHaveBeenCalledWith(
        '0123456789abcdef',
        expect.objectContaining({ type: 'warp', preview: true }),
        expect.anything(),
      );
    });
    vi.mocked(selectionOpEdit).mockClear();
    act(() => {
      pressKey('Enter');
    });
    await waitFor(() => {
      expect(selectionOpEdit).toHaveBeenCalledWith(
        '0123456789abcdef',
        expect.objectContaining({ type: 'warp', preview: false }),
        expect.anything(),
      );
    });

    // 再び開いて Escape 取消 → SelectionOp::CancelPreview
    fireEvent.click(screen.getByRole('button', { name: t.selection.refine }));
    fireEvent.click(
      within(screen.getByRole('dialog', { name: t.selection.refineTitle })).getByRole('button', {
        name: t.selection.refineTransformMask,
      }),
    );
    act(() => {
      updateFreeTransformField({ angleDeg: 10 });
    });
    vi.mocked(selectionOpEdit).mockClear();
    act(() => {
      pressKey('Escape');
    });
    await waitFor(() => {
      expect(selectionOpEdit).toHaveBeenCalledWith(
        '0123456789abcdef',
        { type: 'cancelPreview' },
        expect.anything(),
      );
    });
  });

  it('マスクタブ［マスクを変形］から Step::TransformNodeMask / Step::WarpNodeMask が送れる', async () => {
    const maskedBlend: EditNodeDto = {
      id: 10,
      op: 'layer.blend',
      v: 2,
      enabled: true,
      inputs: [
        { from: 'input', id: 0 },
        { from: 'node', id: 9 },
        { from: 'node', id: 11 },
      ],
      params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
      log: null,
    };
    const maskBlank: EditNodeDto = {
      id: 11,
      op: 'image.blank',
      v: 1,
      enabled: true,
      inputs: [],
      params: { width: 600, height: 400, format: 'gray8', color: [255, 255, 255, 255] },
      log: null,
    };
    const layer = makeLayer(10, { hasMask: true, maskNode: 11 });
    await openTestEditor(makeTree([layer]), { nodes: [maskBlank, maskedBlend] });

    render(<ImageMaskPane layer={layer} />);
    const maskTransformBtn = screen.getByRole('button', { name: t.selection.transformNodeMask });
    fireEvent.click(maskTransformBtn);
    expect(useImageStore.getState().freeTransform?.target.kind).toBe('nodeMask');
    expect(maskViewEdit).toHaveBeenCalled();

    // 自由変形確定 → Step::TransformNodeMask
    act(() => {
      updateFreeTransformField({ angleDeg: 12 });
    });
    vi.mocked(stepEdit).mockClear();
    act(() => {
      confirmFreeTransform();
    });
    await waitFor(() => {
      expect(stepEdit).toHaveBeenCalled();
    });
    expect(lastSentSteps()[0]).toMatchObject({
      type: 'transformNodeMask',
      node: 10,
      commitMode: 'step',
    });

    // ワープ確定 → Step::WarpNodeMask
    act(() => {
      startNodeMaskTransform(10, 'warp');
    });
    const ft = useImageStore.getState().freeTransform!;
    expect(ft.mode).toBe('warp');
    act(() => {
      useImageStore.setState({
        freeTransform: {
          ...ft,
          warpPoints: warpPresetGrid('wave', ft.warpCols, ft.warpRows, 0.5),
          warpPreset: 'wave',
        },
      });
    });
    vi.mocked(stepEdit).mockClear();
    act(() => {
      confirmFreeTransform();
    });
    await waitFor(() => {
      expect(stepEdit).toHaveBeenCalled();
    });
    expect(lastSentSteps()[0]).toMatchObject({
      type: 'warpNodeMask',
      node: 10,
      commitMode: 'step',
    });
  });
});

// ===== 6. 通過グループ・ロック・調整拒否＆非同期飛行中の割り込み安全性 =====

describe('M24 段 5：通過グループ／ロック拒否＆非同期飛行中・FIFO ゲート待機中の割り込み安全性', () => {
  it('通過グループ・ロック中レイヤー・祖先ロック子・調整レイヤーは明示案内で拒否しセッションへ入らない', async () => {
    const pt = makeLayer(10, { kind: 'passThroughGroup' });
    const locked = makeLayer(11, { locked: true, indexInChain: 1 });
    const lockedGroup = makeLayer(12, { kind: 'isolatedGroup', locked: true, indexInChain: 2 });
    const childOfLocked = makeLayer(13, {
      parent: 12,
      chain: { type: 'group', node: 12 },
      depth: 1,
    });
    const adj = makeLayer(14, { kind: 'adjustment', opNode: 15, indexInChain: 3 });

    await openTestEditor(makeTree([pt, locked, lockedGroup, childOfLocked, adj]));

    act(() => selectLayer(10));
    expect(startFreeTransform('free')).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.transform.passThroughBlocked);
    expect(useImageStore.getState().freeTransform).toBeNull();

    act(() => selectLayer(11));
    expect(startFreeTransform('free')).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.transform.lockedBlocked);

    act(() => selectLayer(13));
    expect(startFreeTransform('free')).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.transform.lockedBlocked);

    act(() => selectLayer(14));
    expect(startFreeTransform('free')).toBe(false);
    expect(useNoticeStore.getState().message).toBe(t.transform.adjustmentBlocked);
  });

  it('プレビュー単一 in-flight 合流・飛行中 Esc／ツール切替／Undo／finishingRetouch ゲート待機中 Esc で孤立 provisional ゼロ', async () => {
    const layers = makeTree([makeLayer(10), makeLayer(11, { indexInChain: 1 })]);
    await openTestEditor(layers);

    // 1) 単一 in-flight 合流：5 連続更新中、最初 1 件のみ即送出し残り 4 件は最新 1 件へ合流
    let resolveFirst!: (v: EditStepResultDto) => void;
    let calls = 0;
    vi.mocked(stepEdit).mockImplementation(() => {
      calls++;
      if (calls === 1) {
        return new Promise<EditStepResultDto>((res) => {
          resolveFirst = res;
        });
      }
      return Promise.resolve(makeStepResult(layers, { rev: calls + 1, provisional: true }));
    });

    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 5 });
      updateFreeTransformField({ angleDeg: 10 });
      updateFreeTransformField({ angleDeg: 15 });
      updateFreeTransformField({ angleDeg: 20 });
      updateFreeTransformField({ angleDeg: 25 });
    });
    expect(stepEdit).toHaveBeenCalledTimes(1);

    // 飛行中に Esc で中止 → 未送信 25° は破棄され、飛行中完了後に cancelPreview だけ送られる
    act(() => {
      cancelFreeTransform();
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
    await act(async () => {
      resolveFirst(makeStepResult(layers, { rev: 2, provisional: true }));
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true);
    });
    // 25° への遅延プレビューは絶対に送られない
    const previewSteps = allSentSteps().filter((s) => s.type === 'setLayerFreeTransform');
    expect(previewSteps).toHaveLength(1);

    // 2) ツール切替・レイヤー切替・Undo（beforeSteps）でも clean cancelPreview
    vi.mocked(stepEdit).mockImplementation(async () =>
      makeStepResult(layers, { rev: 4, provisional: false }),
    );
    vi.mocked(stepEdit).mockClear();
    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 12 });
    });
    await waitFor(() => expect(stepEdit).toHaveBeenCalledTimes(1));
    act(() => {
      selectTool('softBrush');
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true);
    });

    // Undo (beforeSteps) 経由の自動取消
    vi.mocked(stepEdit).mockClear();
    useEditorStore.setState({
      status: makeStatus({ rev: 4, head: 4, canUndo: true, dirty: true }),
    });
    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 8 });
    });
    await waitFor(() => expect(stepEdit).toHaveBeenCalledTimes(1));
    act(() => {
      editorUndo();
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
    await waitFor(() => {
      const steps = allSentSteps();
      const cancelIdx = steps.findIndex((s) => s.type === 'cancelPreview');
      const undoIdx = steps.findIndex((s) => s.type === 'unifiedUndo');
      expect(cancelIdx).toBeGreaterThanOrEqual(0);
      expect(undoIdx).toBeGreaterThan(cancelIdx);
    });

    // 3) finishingRetouch FIFO ゲート待機中に自由変形プレビュー→即 Esc で未送出除去され冗長 cancelPreview も孤立 provisional も残らない
    let resolveRetouchChunk!: (v: EditStepResultDto) => void;
    let retouchCalls = 0;
    vi.mocked(stepEdit).mockImplementation((_s, steps) => {
      retouchCalls++;
      if (retouchCalls === 1 && steps.some((st) => st.type === 'paintStream')) {
        return new Promise<EditStepResultDto>((res) => {
          resolveRetouchChunk = res;
        });
      }
      return Promise.resolve(makeStepResult(layers, { rev: 10 + retouchCalls }));
    });
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectTool('smudge');
      retouchStreamStart('smudge', [256 * 20, 256 * 20]);
      // チャンク 1 飛行中に pointerup → finishingRetouch ゲート起動
      retouchStreamEnd();
      // ゲート待機中に自由変形を開いて少し回し、ゲート排出前に Esc 取消
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 7 });
      cancelFreeTransform();
    });
    // ゲート待機中だった freeTransformPreview は未送出除去済み
    await act(async () => {
      resolveRetouchChunk(makeStepResult(layers, { rev: 11, provisional: true }));
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'commitPreview')).toBe(true);
    });
    const afterGateSteps = allSentSteps();
    expect(afterGateSteps.some((s) => s.type === 'setLayerFreeTransform')).toBe(false);
    expect(afterGateSteps.some((s) => s.type === 'cancelPreview')).toBe(false);
    expect(useEditorStore.getState().pendingSteps).toBe(false);
  });
});

// ===== 7. Round-1 監査回帰テスト（C1・C2・M1〜M4・Major 1〜4） =====

describe('M24 段 5：Round-1 二重監査の回帰保証', () => {
  it('C1: 旧世代 sent() が現世代フラグを汚染せず、pumpDeferredBatches 直後〜sent() 前の Esc で cancelPreview を送る', async () => {
    const layers = makeTree([makeLayer(10), makeLayer(11, { indexInChain: 1 })]);
    await openTestEditor(layers);

    // ① 先行要求飛行中に freeTransformPreview(gen=1) を投入して即 Esc → 旧 gen=1 の sent() が後続セッションを汚染しない
    let resolveSlow!: (v: EditStepResultDto) => void;
    let stepCall = 0;
    vi.mocked(stepEdit).mockImplementation(() => {
      stepCall++;
      if (stepCall === 1) {
        return new Promise<EditStepResultDto>((res) => {
          resolveSlow = res;
        });
      }
      return Promise.resolve(makeStepResult(layers, { rev: stepCall + 1, provisional: true }));
    });

    // 先行する無関係な要求（スモッジ 1 チャンク）ではなく、通常ステップで RequestQueue を飛行中にする
    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 5 }); // req 1: 飛行中
      cancelFreeTransform(); // gen=2, cancelPreview を RequestQueue.steps に投入する
      // まだ req 1 が飛行中の状態で Session 2（gen=3）を開始し 10° プレビューを投入した直後に即 Esc（gen=4）
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 10 }); // gen=3 が RequestQueue.steps に滞留（sent 未発火）
      cancelFreeTransform(); // gen=4, cancelPreview を後ろに投入する
      // まだ req 1 飛行中のまま Session 3（gen=5）を未変更のまま開始
      startFreeTransform('free');
    });

    // req 1 を完了させる → 滞留していた [cancelPreview, preview(gen=3), cancelPreview] が sent() 発火（gen=3 !== 5）
    await act(async () => {
      resolveSlow(makeStepResult(layers, { rev: 2, provisional: true }));
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(stepCall).toBeGreaterThanOrEqual(2);
    });

    // Session 3（gen=5）は未変更のため、旧 gen=3 の sent() で freeTransformQueuedDirect が汚染されていなければ
    // Esc しても余計な cancelPreview を送らない
    vi.mocked(stepEdit).mockClear();
    act(() => {
      cancelFreeTransform();
    });
    await Promise.resolve();
    expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(false);

    // 続く Session 4（gen=6）は stale inFlight に詰まらず即座にプレビュー送出できる
    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 24 });
    });
    await waitFor(() => {
      expect(
        allSentSteps().some(
          (s) => s.type === 'setLayerFreeTransform' && s.commitMode === 'preview',
        ),
      ).toBe(true);
    });
    act(() => {
      cancelFreeTransform();
    });
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true);
    });

    // ② pumpDeferredBatches 移送直後〜sent() 発火前の隙間に Esc → freeTransformQueuedDirect=true により必ず cancelPreview を送る
    let resolveRetouchChunk!: (v: EditStepResultDto) => void;
    let resolveRetouchCommit!: (v: EditStepResultDto) => void;
    let resolveViewHold!: (v: EditStepResultDto) => void;
    vi.mocked(viewEdit).mockImplementation(
      () =>
        new Promise<EditStepResultDto>((res) => {
          resolveViewHold = res;
        }),
    );
    vi.mocked(stepEdit).mockImplementation((_s, steps) => {
      if (steps.some((st) => st.type === 'paintStream')) {
        return new Promise<EditStepResultDto>((res) => {
          resolveRetouchChunk = res;
        });
      }
      if (steps.some((st) => st.type === 'commitPreview')) {
        return new Promise<EditStepResultDto>((res) => {
          resolveRetouchCommit = res;
        });
      }
      return Promise.resolve(makeStepResult(layers, { rev: 30, provisional: true }));
    });
    vi.mocked(stepEdit).mockClear();

    act(() => {
      selectTool('smudge');
      retouchStreamStart('smudge', [256 * 10, 256 * 10]);
      retouchStreamEnd(); // finishingRetouch ゲート起動
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 14 }); // deferredBatches へ保留（wasDeferred=true）
    });
    // チャンク 1 完了 → commitPreview 送出（飛行中）
    await act(async () => {
      resolveRetouchChunk(makeStepResult(layers, { rev: 21, provisional: true }));
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'commitPreview')).toBe(true);
    });

    // commitPreview settle の patch.view 適用タイミングで同期 viewEdit（setFrame）を発火させ、
    // pumpDeferredBatches 実行時に RequestQueue.flying が viewEdit で埋まっている状態を作る
    let firedView = false;
    const unsub = useImageStore.subscribe((st) => {
      if (!firedView && st.view?.rev === 22) {
        firedView = true;
        editorController()?.setFrame(1);
      }
    });
    await act(async () => {
      resolveRetouchCommit(makeStepResult(layers, { rev: 22, provisional: false }));
      await Promise.resolve();
    });
    unsub();

    // この瞬間：pumpDeferredBatches は freeTransformPreview を RequestQueue.steps へ移送済みだが、
    // viewEdit が飛行中のため sent() はまだ呼ばれていない！ここで Esc を押す。
    expect(allSentSteps().some((s) => s.type === 'setLayerFreeTransform')).toBe(false);
    act(() => {
      cancelFreeTransform();
    });

    // viewEdit を完了させると RequestQueue が [setLayerFreeTransform(preview), cancelPreview] を排出する
    await act(async () => {
      resolveViewHold(makeStepResult(layers, { rev: 22, provisional: false }));
      await Promise.resolve();
    });
    await waitFor(() => {
      const steps = allSentSteps();
      const ftIdx = steps.findIndex(
        (s) => s.type === 'setLayerFreeTransform' && s.commitMode === 'preview',
      );
      const cancelIdx = steps.findIndex((s, i) => i > ftIdx && s.type === 'cancelPreview');
      expect(ftIdx).toBeGreaterThanOrEqual(0);
      expect(cancelIdx).toBeGreaterThan(ftIdx);
    });
  });

  it('C2: selectionMask の free → warp → free 往復および warp → free 切替で基準枠 initialBoxRect が二重移動しない', async () => {
    const initialBounds = { x: 100, y: 80, w: 200, h: 150 };
    const shiftedBounds = { x: 145, y: 112, w: 224, h: 168 };
    await openTestEditor(makeTree([makeLayer(10)]), {
      selection: makeSelection({ bounds: initialBounds }),
    });
    vi.mocked(selectionOpEdit).mockImplementation(async (_s, op) => ({
      type: 'shown',
      selection:
        op.type === 'cancelPreview'
          ? makeSelection({ bounds: initialBounds, provisional: false, gen: 1 })
          : makeSelection({
              bounds: shiftedBounds,
              provisional: op.type === 'transform' || op.type === 'warp' ? op.preview : false,
              gen: 2,
            }),
    }));

    act(() => {
      startSelectionMaskTransform('free');
      updateFreeTransformField({ x: 130, y: 105 });
    });
    await waitFor(() => {
      expect(useImageStore.getState().selection?.bounds).toEqual(shiftedBounds);
    });

    const before = useImageStore.getState().freeTransform!;
    const cqBefore = quadToCanvas(before.corners, before.boxRect);

    act(() => {
      switchFreeTransformMode('warp');
      switchFreeTransformMode('free');
    });
    const after = useImageStore.getState().freeTransform!;
    expect(after.boxRect).toEqual(initialBounds);
    const cqAfter = quadToCanvas(after.corners, after.boxRect);
    for (let i = 0; i < 4; i++) {
      expect(cqAfter[i]![0]).toBeCloseTo(cqBefore[i]![0], 12);
      expect(cqAfter[i]![1]).toBeCloseTo(cqBefore[i]![1], 12);
    }

    // warp から開始してプレビューで bounds が動いたあと free へ切り替えても initialBoxRect を保持する
    act(() => {
      cancelFreeTransform();
    });
    await waitFor(() => {
      expect(useImageStore.getState().selection?.bounds).toEqual(initialBounds);
    });
    act(() => {
      startSelectionMaskTransform('warp');
      const cur = useImageStore.getState().freeTransform!;
      useImageStore.setState({
        freeTransform: {
          ...cur,
          warpPoints: warpPresetGrid('arch', cur.warpCols, cur.warpRows, 0.5),
          warpPreset: 'arch',
        },
      });
      switchFreeTransformMode('free');
    });
    expect(useImageStore.getState().freeTransform!.boxRect).toEqual(initialBounds);
  });

  it('M1: 自由変形中に左レール selectTool(freeTransform / warp) を呼んでも進行中の変形が消失せず引き継がれる', async () => {
    await openTestEditor(makeTree([makeLayer(10)]));
    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 22 });
    });
    await waitFor(() => {
      expect(
        allSentSteps().some(
          (s) => s.type === 'setLayerFreeTransform' && s.commitMode === 'preview',
        ),
      ).toBe(true);
    });
    const cornersBefore = useImageStore.getState().freeTransform!.corners;

    // 自由変形の再クリック：進行中変形を保持し cancelPreview を送らない
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectTool('freeTransform');
    });
    expect(useImageStore.getState().freeTransform?.mode).toBe('free');
    expect(useImageStore.getState().freeTransform?.corners).toEqual(cornersBefore);
    expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(false);

    // 左レールからワープへ切替：回転済み四隅をワープ格子へ引き継ぎ cancelPreview を送らない
    act(() => {
      selectTool('warp');
    });
    const warped = useImageStore.getState().freeTransform!;
    expect(warped.mode).toBe('warp');
    expect(warped.corners).toEqual(cornersBefore);
    expect(warped.warpPoints[0]![0]).not.toBeCloseTo(0, 3);
    expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(false);

    // 別の通常ツール（移動）へ切り替えると確実に cancelPreview で終了する
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectTool('move');
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true);
    });
  });

  it('M2: shearCanvasQuadX / shearCanvasQuadY の厳密往復（< 1e-12）と ⇧⌘ 左右辺シアーの skewYDeg・詳細パネル完全同期', async () => {
    // 1) 純粋数学：単位正方形・30° 回転矩形の双方で +45° → 0° および 15° → 30° → 0° が 1e-12 以内で厳密復帰
    const baseRect: Quad = [
      [100, 80],
      [300, 80],
      [300, 230],
      [100, 230],
    ];
    const rotatedRect = rotateCanvasQuad(baseRect, [200, 155], (30 * Math.PI) / 180);
    for (const q0 of [baseRect, rotatedRect]) {
      const baseSkewX = decomposeCanvasQuad(q0).skewXDeg;
      const x45 = shearCanvasQuadX(q0, baseSkewX, 45);
      expect(decomposeCanvasQuad(x45).skewXDeg).toBeCloseTo(45, 10);
      const xBack = shearCanvasQuadX(x45, decomposeCanvasQuad(x45).skewXDeg, baseSkewX);
      for (let i = 0; i < 4; i++) {
        expect(Math.abs(xBack[i]![0] - q0[i]![0])).toBeLessThan(1e-12);
        expect(Math.abs(xBack[i]![1] - q0[i]![1])).toBeLessThan(1e-12);
      }

      const x15 = shearCanvasQuadX(q0, baseSkewX, 15);
      const x30 = shearCanvasQuadX(x15, decomposeCanvasQuad(x15).skewXDeg, 30);
      const x0 = shearCanvasQuadX(x30, decomposeCanvasQuad(x30).skewXDeg, baseSkewX);
      for (let i = 0; i < 4; i++) {
        expect(Math.abs(x0[i]![0] - q0[i]![0])).toBeLessThan(1e-12);
        expect(Math.abs(x0[i]![1] - q0[i]![1])).toBeLessThan(1e-12);
      }

      const y45 = shearCanvasQuadY(q0, 0, 45);
      const yBack = shearCanvasQuadY(y45, 45, 0);
      for (let i = 0; i < 4; i++) {
        expect(Math.abs(yBack[i]![0] - q0[i]![0])).toBeLessThan(1e-12);
        expect(Math.abs(yBack[i]![1] - q0[i]![1])).toBeLessThan(1e-12);
      }

      const y15 = shearCanvasQuadY(q0, 0, 15);
      const y30 = shearCanvasQuadY(y15, 15, 30);
      const y0 = shearCanvasQuadY(y30, 30, 0);
      for (let i = 0; i < 4; i++) {
        expect(Math.abs(y0[i]![0] - q0[i]![0])).toBeLessThan(1e-12);
        expect(Math.abs(y0[i]![1] - q0[i]![1])).toBeLessThan(1e-12);
      }
    }

    // 2) ストア経由の 傾け X / 傾け Y 往復
    await openTestEditor(makeTree([makeLayer(10)]));
    const { container } = render(
      <>
        <FreeTransformOverlay />
        <ToolSettings />
      </>,
    );
    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ skewXDeg: 45 });
      updateFreeTransformField({ skewXDeg: 0 });
    });
    for (let i = 0; i < 4; i++) {
      expect(
        Math.abs(useImageStore.getState().freeTransform!.corners[i]![0] - UNIT_QUAD[i]![0]),
      ).toBeLessThan(1e-12);
      expect(
        Math.abs(useImageStore.getState().freeTransform!.corners[i]![1] - UNIT_QUAD[i]![1]),
      ).toBeLessThan(1e-12);
    }

    act(() => {
      updateFreeTransformField({ skewYDeg: 15 });
      updateFreeTransformField({ skewYDeg: 30 });
      updateFreeTransformField({ skewYDeg: 0 });
    });
    for (let i = 0; i < 4; i++) {
      expect(
        Math.abs(useImageStore.getState().freeTransform!.corners[i]![0] - UNIT_QUAD[i]![0]),
      ).toBeLessThan(1e-12);
      expect(
        Math.abs(useImageStore.getState().freeTransform!.corners[i]![1] - UNIT_QUAD[i]![1]),
      ).toBeLessThan(1e-12);
    }

    // 3) ⇧⌘＋右辺ハンドルドラッグ → ライブバッジに Y 軸角度を表示し skewYDeg・詳細ポップオーバーと完全同期
    const overlay = container.querySelector<HTMLDivElement>(
      '[data-free-transform-overlay="free"]',
    )!;
    overlay.getBoundingClientRect = () =>
      ({
        left: 0,
        top: 0,
        width: 600,
        height: 400,
        right: 600,
        bottom: 400,
        x: 0,
        y: 0,
        toJSON: () => {},
      }) as DOMRect;
    const rightHandle = overlay.querySelector<HTMLElement>('[data-ft-handle="r"]')!;
    fireEvent.pointerDown(rightHandle, { button: 0, pointerId: 30, clientX: 600, clientY: 200 });
    fireEvent.pointerMove(overlay, {
      pointerId: 30,
      clientX: 600,
      clientY: 500,
      metaKey: true,
      shiftKey: true,
    });
    const duringShear = useImageStore.getState().freeTransform!;
    const expectedDeg = (Math.atan(300 / 600) * 180) / Math.PI;
    expect(duringShear.skewYDeg).toBeCloseTo(expectedDeg, 1);
    expect(duringShear.liveBadge).toContain('Y');
    expect(duringShear.liveBadge).toContain((Math.round(expectedDeg * 10) / 10).toFixed(1));
    fireEvent.pointerUp(overlay, { pointerId: 30 });

    // ［詳細 ▾］を開くと 傾け Y が同じ値を示し、0 を戻すと水平上辺・下辺へ戻る
    fireEvent.click(screen.getByRole('button', { name: t.transform.detailTitleFree }));
    const dialog = screen.getByRole('dialog', { name: t.transform.detailTitleFree });
    const skewYInput = within(dialog).getByLabelText<HTMLInputElement>(t.transform.skewY);
    expect(Number(skewYInput.value)).toBeCloseTo(Math.round(expectedDeg * 10) / 10, 1);
    act(() => {
      updateFreeTransformField({ skewYDeg: 0 });
    });
    const afterZero = useImageStore.getState().freeTransform!;
    expect(afterZero.skewYDeg).toBe(0);
    const cqAfterZero = quadToCanvas(afterZero.corners, afterZero.boxRect);
    expect(Math.abs(cqAfterZero[1]![1] - cqAfterZero[0]![1])).toBeLessThan(1e-10);
  });

  it('M3 / Major 3: pointercancel・window blur で 1 ドラッグ巻き戻し＆busy 解除し、マスクパネル起動後も pointerdown で舞台フォーカス復帰し矢印微調整が効く', async () => {
    const maskedBlend: EditNodeDto = {
      id: 10,
      op: 'layer.blend',
      v: 2,
      enabled: true,
      inputs: [
        { from: 'input', id: 0 },
        { from: 'node', id: 9 },
        { from: 'node', id: 11 },
      ],
      params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
      log: null,
    };
    const maskBlank: EditNodeDto = {
      id: 11,
      op: 'image.blank',
      v: 1,
      enabled: true,
      inputs: [],
      params: { width: 600, height: 400, format: 'gray8', color: [255, 255, 255, 255] },
      log: null,
    };
    const layer = makeLayer(10, { hasMask: true, maskNode: 11 });
    await openTestEditor(makeTree([layer]), { nodes: [maskBlank, maskedBlend] });

    const { container } = render(
      <div>
        <div data-editor-stage="" tabIndex={-1}>
          <FreeTransformOverlay />
        </div>
        <aside data-editor-panel="">
          <ImageMaskPane layer={layer} />
        </aside>
      </div>,
    );
    const stage = container.querySelector<HTMLElement>('[data-editor-stage]')!;

    // パネル内の［マスクを変形］をクリック → フォーカスはパネル内に残留
    const maskBtn = screen.getByRole('button', { name: t.selection.transformNodeMask });
    maskBtn.focus();
    fireEvent.click(maskBtn);
    expect(document.activeElement?.closest('[data-editor-panel]')).not.toBeNull();

    // キャンバス上のオーバーレイを触る → 舞台へフォーカス復帰
    const overlay = container.querySelector<HTMLDivElement>(
      '[data-free-transform-overlay="free"]',
    )!;
    overlay.getBoundingClientRect = () =>
      ({
        left: 0,
        top: 0,
        width: 600,
        height: 400,
        right: 600,
        bottom: 400,
        x: 0,
        y: 0,
        toJSON: () => {},
      }) as DOMRect;
    useEditorStore.setState({
      status: makeStatus({ rev: 2, head: 2, canUndo: true, dirty: true }),
    });
    const br = overlay.querySelector<HTMLElement>('[data-ft-handle="br"]')!;
    fireEvent.pointerDown(br, { button: 0, pointerId: 40, clientX: 600, clientY: 400 });
    expect(document.activeElement).toBe(stage);
    // ドラッグ中は adapter.busy() === true により ⌘Z（editorUndo）が抑止される
    vi.mocked(stepEdit).mockClear();
    act(() => {
      editorUndo();
    });
    expect(allSentSteps().some((s) => s.type === 'unifiedUndo')).toBe(false);

    // 1) pointercancel → 確定せず巻き戻し＋dragSnapshot 解除
    fireEvent.pointerMove(overlay, { pointerId: 40, clientX: 500, clientY: 320 });
    expect(useImageStore.getState().freeTransform!.corners[2]![0]).toBeLessThan(0.95);
    fireEvent.pointerCancel(overlay, { pointerId: 40 });
    expect(useImageStore.getState().freeTransform!.corners).toEqual(UNIT_QUAD);
    expect(useImageStore.getState().freeTransform!.dragSnapshot).toBeNull();

    // 2) window blur → ドラッグ中でも巻き戻し＋dragSnapshot 解除（busy 解放）
    fireEvent.pointerDown(br, { button: 0, pointerId: 41, clientX: 600, clientY: 400 });
    fireEvent.pointerMove(overlay, { pointerId: 41, clientX: 480, clientY: 300 });
    expect(useImageStore.getState().freeTransform!.dragSnapshot).not.toBeNull();
    act(() => {
      window.dispatchEvent(new Event('blur'));
    });
    expect(useImageStore.getState().freeTransform!.corners).toEqual(UNIT_QUAD);
    expect(useImageStore.getState().freeTransform!.dragSnapshot).toBeNull();

    // 3) 舞台にフォーカスが戻っているので矢印キー微調整（+1px）がそのまま通る
    act(() => {
      const ev = new KeyboardEvent('keydown', {
        key: 'ArrowRight',
        bubbles: true,
        cancelable: true,
      });
      stage.dispatchEvent(ev);
      handleEditorKey(ev);
    });
    expect(useImageStore.getState().freeTransform!.corners[0]![0]).toBeCloseTo(1 / 600, 6);

    // 4) blur 後は busy 解除済みのため ⌘Z（editorUndo）も永久不能にならず通る
    vi.mocked(stepEdit).mockClear();
    act(() => {
      editorUndo();
    });
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'unifiedUndo')).toBe(true);
    });
  });

  it('M4: selectLayerWithModifiers（⌘ トグル・⇧ 範囲選択）で進行中の自由変形が cancelPreview 付きで解除される', async () => {
    await openTestEditor(makeTree([makeLayer(10), makeLayer(11, { indexInChain: 1 })]));
    // 初期選択は最前面レイヤー 11
    expect(useImageStore.getState().selectedLayerId).toBe(11);

    // ⌘ クリックによる複数選択（[11] → [11, 10]）
    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: 15 });
    });
    await waitFor(() => {
      expect(
        allSentSteps().some(
          (s) => s.type === 'setLayerFreeTransform' && s.commitMode === 'preview',
        ),
      ).toBe(true);
    });
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectLayerWithModifiers(10, { meta: true });
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
    expect(useImageStore.getState().selectedLayerIds).toEqual([11, 10]);
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true);
    });

    // ⇧ クリックによる範囲選択
    act(() => {
      selectLayer(10);
      startFreeTransform('free');
      updateFreeTransformField({ angleDeg: -10 });
    });
    await waitFor(() => {
      expect(
        allSentSteps().some(
          (s) => s.type === 'setLayerFreeTransform' && s.commitMode === 'preview',
        ),
      ).toBe(true);
    });
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectLayerWithModifiers(11, { shift: true });
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true);
    });
  });

  it('Major 1 / Major 2 / Major 4: カプセル簡素化・tablist WAI-ARIA キー契約＆data-key-owner・比較ホールド無効化とオーバーレイ非表示', async () => {
    const sampleNode: EditNodeDto = {
      id: 1,
      op: 'adjust.exposure',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: { ev: 0.5 },
      log: null,
    };
    await openTestEditor(makeTree([makeLayer(10)]), {
      nodes: [sampleNode],
      selection: makeSelection(),
    });
    useEditorStore.setState({ selected: 1 });

    const { container } = render(
      <>
        <ImageTools />
        <FreeTransformOverlay />
        <ToolSettings />
      </>,
    );

    // Major 1 (a): SelectionActionRow の 反転・解除ボタンにインライン .capKbd が無く aria-label / title で案内する
    const invertBtn = screen.getByRole('button', { name: t.selection.invertLabel });
    const clearBtn = screen.getByRole('button', { name: t.selection.clearLabel });
    expect(invertBtn.textContent).toBe(t.selection.invert);
    expect(clearBtn.textContent).toBe(t.selection.clear);
    expect(invertBtn).toHaveAttribute('title', t.selection.invertLabel);
    expect(clearBtn).toHaveAttribute('title', t.selection.clearLabel);

    // 自由変形前は比較ボタンが有効
    const origBtn = screen.getByRole('button', { name: t.compare.originalLabel });
    const beforeBtn = screen.getByRole('button', { name: t.compare.beforeOpLabel });
    expect(origBtn).not.toBeDisabled();
    expect(beforeBtn).not.toBeDisabled();

    // 自由変形開始 → Major 4: 上部比較ホールド 2 ボタンが無効化される
    act(() => {
      startFreeTransform('free');
    });
    expect(origBtn).toBeDisabled();
    expect(beforeBtn).toBeDisabled();

    // Major 1 (b): ［やめる］・［適用］は capBtn / capBtnPrimary（capDivider なし）
    const cancelBtn = screen.getByRole('button', { name: t.transform.cancel });
    const applyBtn = screen.getByRole('button', { name: t.transform.apply });
    expect(cancelBtn.className).toContain('capBtn');
    expect(applyBtn.className).toContain('capBtnPrimary');
    expect(cancelBtn.previousElementSibling?.className ?? '').not.toContain('capDivider');

    // Major 2: tablist に data-key-owner="true"、roving tabIndex、Arrow/Home/End でモード切替＆フォーカス移動
    const tablist = screen.getByRole('tablist', { name: t.transform.modeGroup });
    expect(tablist).toHaveAttribute('data-key-owner', 'true');
    const freeTab = within(tablist).getByRole('tab', { name: t.transform.modeFree });
    const warpTab = within(tablist).getByRole('tab', { name: t.transform.modeWarp });
    expect(freeTab).toHaveAttribute('tabindex', '0');
    expect(warpTab).toHaveAttribute('tabindex', '-1');
    freeTab.focus();
    fireEvent.keyDown(freeTab, { key: 'ArrowRight' });
    expect(useImageStore.getState().freeTransform?.mode).toBe('warp');
    expect(document.activeElement).toBe(warpTab);
    expect(warpTab).toHaveAttribute('tabindex', '0');
    expect(freeTab).toHaveAttribute('tabindex', '-1');
    fireEvent.keyDown(warpTab, { key: 'Home' });
    expect(useImageStore.getState().freeTransform?.mode).toBe('free');
    expect(document.activeElement).toBe(freeTab);

    // 選択画素変形（warpDisabled=true）では ArrowRight / End でワープへ遷移しない
    act(() => {
      startSelectionPixelsTransform();
    });
    const freeTabPx = screen.getByRole('tab', { name: t.transform.modeFree });
    const warpTabPx = screen.getByRole('tab', { name: t.transform.modeWarp });
    expect(warpTabPx).toBeDisabled();
    freeTabPx.focus();
    fireEvent.keyDown(freeTabPx, { key: 'ArrowRight' });
    expect(useImageStore.getState().freeTransform?.mode).toBe('free');
    expect(document.activeElement).toBe(freeTabPx);

    // Major 4: compare 表示中は FreeTransformOverlay を非表示にする
    expect(container.querySelector('[data-free-transform-overlay]')).not.toBeNull();
    act(() => {
      useImageStore.setState({
        compare: { mode: 'original', node: null, source: 'pointer', opName: null },
      });
    });
    expect(container.querySelector('[data-free-transform-overlay]')).toBeNull();
  });

  it('R2-M1 / R2-m1: 横長矩形での 傾け Y 境界クランプ後 0° 厳密復帰と、無変化 ⌘/⇧ レイヤークリックの変形維持', async () => {
    // R2-M1: 1000×100 の横長レイヤーで 傾け Y = 60° → [-4, 5] 境界クランプ発動（実角 ≈ 38.7°）
    // → 続いて 傾け Y = 0° を入力したとき、未クランプ 60° 差分で逆歪みせず元の 1000×100 矩形へ厳密復帰する
    const wideLayer = makeLayer(10, { width: 1000, height: 100 });
    const secondLayer = makeLayer(11, { width: 1000, height: 100, indexInChain: 1 });
    await openTestEditor(
      makeTree([wideLayer, secondLayer], { canvasWidth: 1000, canvasHeight: 100 }),
      { width: 1000, height: 100 },
    );

    act(() => {
      startFreeTransform('free');
      updateFreeTransformField({ skewYDeg: 60 });
    });
    const clamped = useImageStore.getState().freeTransform!;
    // 境界クランプが効いた実適用角（≈ 38.66°）が保存されており、未クランプ 60° ではない
    expect(clamped.skewYDeg).toBeLessThan(45);
    expect(clamped.skewYDeg).toBeGreaterThan(35);
    // 続いて 傾け Y = 0° を入力すると、元の水平・垂直矩形（UNIT_QUAD）へ誤差 < 1e-12 で厳密復帰
    act(() => {
      updateFreeTransformField({ skewYDeg: 0 });
    });
    const restored = useImageStore.getState().freeTransform!;
    expect(restored.skewYDeg).toBe(0);
    for (let i = 0; i < 4; i++) {
      expect(Math.abs(restored.corners[i]![0] - UNIT_QUAD[i]![0])).toBeLessThan(1e-12);
      expect(Math.abs(restored.corners[i]![1] - UNIT_QUAD[i]![1])).toBeLessThan(1e-12);
    }

    // R2-m1: 単一レイヤー 11 選択中に同一レイヤー 11 を ⌘ / ⇧ クリック（選択無変化）しても freeTransform を破棄しない
    expect(useImageStore.getState().selectedLayerId).toBe(11);
    act(() => {
      updateFreeTransformField({ angleDeg: 18 });
    });
    await waitFor(() => {
      expect(
        allSentSteps().some(
          (s) => s.type === 'setLayerFreeTransform' && s.commitMode === 'preview',
        ),
      ).toBe(true);
    });
    const cornersKept = useImageStore.getState().freeTransform!.corners;
    vi.mocked(stepEdit).mockClear();

    act(() => {
      selectLayerWithModifiers(11, { meta: true });
      selectLayerWithModifiers(11, { shift: true });
    });
    expect(useImageStore.getState().freeTransform).not.toBeNull();
    expect(useImageStore.getState().freeTransform!.corners).toEqual(cornersKept);
    expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(false);

    // 別レイヤー 10 を ⌘ クリックして選択が実際に変わったときだけ freeTransform を解除し cancelPreview を送る
    act(() => {
      selectLayerWithModifiers(10, { meta: true });
    });
    expect(useImageStore.getState().freeTransform).toBeNull();
    expect(useImageStore.getState().selectedLayerIds).toEqual([11, 10]);
    await waitFor(() => {
      expect(allSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true);
    });
  });

  it('M25 C2 回帰：effectsPad 付き通常レイヤー＆ClippedBase の自由変形・ワープ再編集・選択画素変形 refRect が本体座標・本体寸法と厳密一致する', async () => {
    // 1. 新規自由変形（非 ClippedBase）：本体 (60, 40, 100x80)、effectsPad = [20, 15, 20, 15]
    //    → Rust 報告 layer.offset = (40, 25)、width = 140、height = 110
    const fxLayer = makeLayer(10, {
      kind: 'pixel',
      clippedBase: false,
      offset: { x: 40, y: 25 },
      width: 140,
      height: 110,
      effectsNode: 15,
      effectsEnabled: true,
      effectsPad: [20, 15, 20, 15],
    });
    await openTestEditor(makeTree([fxLayer]));
    act(() => {
      startFreeTransform('free');
    });
    expect(useImageStore.getState().freeTransform?.refRect).toEqual({
      x: 60,
      y: 40,
      w: 100,
      h: 80,
    });
    act(() => {
      cancelFreeTransform();
    });

    // 2. 選択画素変形（startSelectionPixelsTransform）も本体矩形を refRect とする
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
        bounds: { x: 70, y: 50, w: 40, h: 30 },
        tiles: [],
        empty: false,
        refine: { morph: 0, feather: 0, invert: false },
        canUndo: true,
        canRedo: false,
        unifiedCanUndo: true,
        unifiedCanRedo: false,
      },
    });
    act(() => {
      startSelectionPixelsTransform();
    });
    expect(useImageStore.getState().freeTransform?.target.kind).toBe('selectionPixels');
    expect(useImageStore.getState().freeTransform?.refRect).toEqual({
      x: 60,
      y: 40,
      w: 100,
      h: 80,
    });
    act(() => {
      cancelFreeTransform();
    });

    // 3. 既存 transform_node を持つ effectsPad 付き通常レイヤーの再編集：
    //    本体 base_offset = (65, 20)、入力本体 200x100、effectsPad = [20, 15, 20, 15]
    //    → Rust layer.offset = (65 + x0 - 20, 20 + y0 - 15)
    const savedCorners: Quad = [
      [-0.1, -0.05],
      [1.1, 0.05],
      [1.05, 1.1],
      [-0.05, 0.95],
    ];
    const iw = 200;
    const ih = 100;
    const { x0, y0, ow, oh } = transformOutputBoundsExact(savedCorners, iw, ih, 'expand');
    const tNode: EditNodeDto = {
      id: 21,
      op: 'image.transform',
      v: 1,
      enabled: true,
      inputs: [{ from: 'node', id: 20 }],
      params: {
        corners: savedCorners.map(([x, y]) => [x, y]),
        canvas: 'expand',
        outside: 'transparent',
        filter: 'bilinear',
      },
      log: null,
    };
    const fxTransformed = makeLayer(10, {
      kind: 'shape',
      clippedBase: false,
      offset: { x: 65 + x0 - 20, y: 20 + y0 - 15 },
      width: ow + 40,
      height: oh + 30,
      transformNode: 21,
      transformBaseWidth: iw,
      transformBaseHeight: ih,
      effectsNode: 25,
      effectsEnabled: true,
      effectsPad: [20, 15, 20, 15],
    });
    await closeEditor();
    await openTestEditor(makeTree([fxTransformed]), { nodes: [tNode] });
    act(() => {
      startFreeTransform('free');
    });
    expect(useImageStore.getState().freeTransform?.refRect).toEqual({
      x: 65,
      y: 20,
      w: 200,
      h: 100,
    });

    // 4. ClippedBase + effectsPad：layer.offset は l0_place.offset（本体位置そのまま）なので二重加算されない
    const cbFx = makeLayer(10, {
      kind: 'shape',
      clippedBase: true,
      offset: { x: 60, y: 40 },
      width: 100,
      height: 80,
      effectsNode: 35,
      effectsEnabled: true,
      effectsPad: [20, 15, 20, 15],
    });
    await closeEditor();
    await openTestEditor(makeTree([cbFx]));
    act(() => {
      startFreeTransform('free');
    });
    expect(useImageStore.getState().freeTransform?.refRect).toEqual({
      x: 60,
      y: 40,
      w: 100,
      h: 80,
    });
  });
});
