import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import {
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
import type { ItemSummaryDto } from '../../../ipc/items';
import { handleEditorKey } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { closeEditor } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import { FreeTransformOverlay } from './FreeTransformOverlay';
import { GuidesOverlay } from './GuidesOverlay';
import { ImageTools } from './ImageParts';
import {
  addGuide,
  clearActiveSnapLines,
  clearGuides,
  editorController,
  selectLayer,
  selectTool,
  setActiveSnapLines,
  startFreeTransform,
  startInlineTextEditForLayer,
  useImageStore,
} from './imageStore';
import { RULER_SIZE, RulersOverlay } from './RulersOverlay';
import { ShapeOverlay } from './ShapeOverlay';
import { parseShapeRenderParams, serializeShapeRenderParams } from './shapeParams';
import { TextInlineOverlay } from './TextInlineOverlay';
import { parseTextRenderParams, serializeTextRenderParams } from './textParams';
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

vi.mock('../../../ipc/fonts', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/fonts')>()),
  listLibraryFonts: vi.fn(async () => []),
  listSystemFonts: vi.fn(async () => []),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = ja.editor;

function makeItem(id = 1, w = 800, h = 600): ItemSummaryDto {
  return {
    id,
    hash: id.toString(16).padStart(64, '0'),
    title: `guides-${id}`,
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
    offset: { x: 100, y: 100 },
    width: 100,
    height: 80,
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
    effectsPad: null,
    hasDownstreamTransform: false,
    ...overrides,
  };
}

function makeTree(layers: EditLayerSummaryDto[], w = 800, h = 600): EditLayerTreeDto {
  return {
    rootInput: { from: 'input', id: 0 },
    rootPaintNode: null,
    rootTransformNode: null,
    rootWarpNode: null,
    rootLiquifyNode: null,
    rootHasAlpha: true,
    rootFormat: 'rgba8',
    canvasWidth: w,
    canvasHeight: h,
    layers,
  };
}

function makeView(tree: EditLayerTreeDto, rev = 1): EditImageView {
  return {
    type: 'image',
    rev,
    level: 0,
    fallback: null,
    fullWidth: tree.canvasWidth,
    fullHeight: tree.canvasHeight,
    width: tree.canvasWidth,
    height: tree.canvasHeight,
    tile: 256,
    frames: [{ index: 0, x: 0, y: 0, w: tree.canvasWidth, h: tree.canvasHeight, durationMs: null }],
    changed: { type: 'all' },
    metaChanged: false,
    format: 'rgba8',
    colorSpace: 'srgb',
    unmanagedColorProfile: null,
    nodes: [],
    warnings: [],
    layers: tree,
    spaceReset: false,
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
    canUndo: false,
    canRedo: false,
    saving: null,
    needsReopen: false,
  };
}

function makeStepResult(
  tree: EditLayerTreeDto,
  nodes: EditNodeDto[] = [],
  rev = 1,
): EditStepResultDto {
  return {
    status: makeStatus(rev),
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
    view: { type: 'shown', view: makeView(tree, rev) },
    selection: null,
    created: [],
    rejected: null,
    notices: [],
  };
}

async function openEditorWith(
  layers: EditLayerSummaryDto[],
  nodes: EditNodeDto[] = [],
  w = 800,
  h = 600,
) {
  const tree = makeTree(layers, w, h);
  const item = makeItem(1, w, h);
  const opened: EditOpenedDto = {
    session: '0123456789abcdef',
    itemId: item.id,
    baseVersion: 0,
    source: { kind: 'image', width: w, height: h, frames: 1, format: 'rgba8', audio: null },
    originalFormat: 'png',
    pixelArt: false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: makeStepResult(tree, nodes, 1),
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  };
  vi.mocked(openEdit).mockResolvedValueOnce(opened);
  vi.mocked(stepEdit).mockResolvedValue(makeStepResult(tree, nodes, 2));
  vi.mocked(viewEdit).mockResolvedValue(opened.result);
  await act(async () => {
    await openEditor(item);
  });
  const ctrl = editorController()!;
  ctrl.resize(w, h, 1);
  Object.defineProperty(ctrl, 'transform', {
    configurable: true,
    get: () => ({ zoom: 1, ox: 0, oy: 0 }),
  });
  return { tree, ctrl };
}

function attachBoxRect(el: HTMLElement, w = 800, h = 600) {
  el.getBoundingClientRect = () =>
    ({
      left: 0,
      top: 0,
      right: w,
      bottom: h,
      width: w,
      height: h,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    }) as DOMRect;
  el.setPointerCapture = vi.fn();
  el.releasePointerCapture = vi.fn();
}

beforeEach(() => {
  vi.clearAllMocks();
  window.localStorage.clear();
  useToolStore.setState({ ...DEFAULT_TOOLS, snapTargets: { ...DEFAULT_TOOLS.snapTargets } });
});

afterEach(async () => {
  await closeEditor();
  useToolStore.setState({ ...DEFAULT_TOOLS, snapTargets: { ...DEFAULT_TOOLS.snapTargets } });
});

describe('M27-1：定規・ガイド・スナップ UI と操作', () => {
  it('定規の表示切替（⌘R）・単位切替（px ⇔ %）・カーソル追従が動作する', async () => {
    await openEditorWith([makeLayer(10)]);
    const { container, rerender } = render(<RulersOverlay pointer={{ x: 120, y: 80 }} />);

    // 既定は非表示
    expect(container.querySelector('[data-rulers-overlay="true"]')).toBeNull();

    // ⌘R で表示 ON
    act(() => {
      const ev = new KeyboardEvent('keydown', { key: 'r', code: 'KeyR', metaKey: true });
      expect(handleEditorKey(ev)).toBe(true);
    });
    expect(useToolStore.getState().rulersVisible).toBe(true);
    rerender(<RulersOverlay pointer={{ x: 120, y: 80 }} />);

    expect(container.querySelector('[data-rulers-overlay="true"]')).toBeTruthy();
    expect(container.querySelector('[data-ruler-cursor="top"]')).toBeTruthy();
    expect(container.querySelector('[data-ruler-cursor="left"]')).toBeTruthy();

    // コーナーボタンで px → % 切替
    const corner = container.querySelector<HTMLButtonElement>('[data-ruler-corner="true"]')!;
    expect(corner.textContent).toBe('px');
    fireEvent.click(corner);
    expect(useToolStore.getState().rulerUnit).toBe('percent');
    expect(corner.textContent).toBe('%');
    expect(container.textContent).toContain('50%');

    // 再度 ⌘R で非表示 OFF
    act(() => {
      const ev = new KeyboardEvent('keydown', { key: 'r', code: 'KeyR', metaKey: true });
      expect(handleEditorKey(ev)).toBe(true);
    });
    expect(useToolStore.getState().rulersVisible).toBe(false);
  });

  it('上定規／左定規からのドラッグで水平／垂直ガイドをスナップ付きで作成し、定規領域へ戻すと取り消せる', async () => {
    await openEditorWith([makeLayer(10)]);
    useToolStore.getState().setRulersVisible(true);
    useToolStore.getState().setGuidesVisible(false);

    const { container } = render(<RulersOverlay pointer={null} />);
    const layer = container.querySelector<HTMLDivElement>('[data-rulers-overlay="true"]')!;
    attachBoxRect(layer);

    // 1. 上定規からキャンバス中央付近（y=297 → 中央 300 へスナップ）へドラッグ → 水平ガイド作成＆ガイド表示自動 ON
    const topRuler = container.querySelector<HTMLDivElement>('[data-ruler="top"]')!;
    fireEvent.pointerDown(topRuler, { button: 0, pointerId: 1, clientX: 200, clientY: 10 });
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 200, clientY: 297 });
    expect(container.querySelector('[data-guide-draft="y"]')).toBeTruthy();
    expect(container.querySelector('[data-guide-draft-badge="true"]')?.textContent).toBe(
      'Y 300 px',
    );
    expect(useImageStore.getState().activeSnapLines).toHaveLength(1);
    fireEvent.pointerUp(window, { pointerId: 1, clientX: 200, clientY: 297 });

    expect(useImageStore.getState().guides).toHaveLength(1);
    expect(useImageStore.getState().guides[0]).toMatchObject({ axis: 'y', pos: 300 });
    expect(useToolStore.getState().guidesVisible).toBe(true);
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);

    // 2. 左定規から右へドラッグ → 垂直ガイド作成
    const leftRuler = container.querySelector<HTMLDivElement>('[data-ruler="left"]')!;
    fireEvent.pointerDown(leftRuler, { button: 0, pointerId: 2, clientX: 8, clientY: 200 });
    fireEvent.pointerMove(window, { pointerId: 2, clientX: 250, clientY: 200 });
    fireEvent.pointerUp(window, { pointerId: 2, clientX: 250, clientY: 200 });
    expect(useImageStore.getState().guides).toHaveLength(2);
    expect(useImageStore.getState().guides[1]).toMatchObject({ axis: 'x', pos: 250 });

    // 3. 定規領域内（y < RULER_SIZE）で離すと作成を取り消す
    fireEvent.pointerDown(topRuler, { button: 0, pointerId: 3, clientX: 200, clientY: 10 });
    fireEvent.pointerMove(window, { pointerId: 3, clientX: 200, clientY: 120 });
    fireEvent.pointerMove(window, { pointerId: 3, clientX: 200, clientY: RULER_SIZE - 5 });
    expect(container.querySelector('[data-guide-draft-badge="true"]')?.textContent).toBe(
      t.guides.dragToRemove,
    );
    fireEvent.pointerUp(window, { pointerId: 3, clientX: 200, clientY: RULER_SIZE - 5 });
    expect(useImageStore.getState().guides).toHaveLength(2);
  });

  it('GuidesOverlay：既存ガイドの移動・定規へ戻して削除・Delete 削除・Esc ロールバック・スナップ線描画', async () => {
    await openEditorWith([makeLayer(10)]);
    selectTool('move');
    useToolStore.getState().setRulersVisible(true);
    const idX = addGuide('x', 220);
    const idY = addGuide('y', 180);

    const { container } = render(<GuidesOverlay />);
    const layer = container.querySelector<HTMLDivElement>('[data-guides-overlay="true"]')!;
    attachBoxRect(layer);

    // ドラッグ移動：x=396 → キャンバス中央 400 へスナップ
    const gX = container.querySelector<HTMLButtonElement>(`[data-guide-id="${idX}"]`)!;
    expect(gX.dataset.interactive).toBe('true');
    fireEvent.pointerDown(gX, { button: 0, pointerId: 10, clientX: 220, clientY: 150 });
    fireEvent.pointerMove(window, { pointerId: 10, clientX: 396, clientY: 150 });
    expect(useImageStore.getState().guides.find((g) => g.id === idX)?.pos).toBe(400);
    expect(container.querySelectorAll('[data-snap-line="center"]')).toHaveLength(1);
    fireEvent.pointerUp(window, { pointerId: 10, clientX: 396, clientY: 150 });
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);

    // ドラッグ中の Escape で開始位置へロールバック
    fireEvent.pointerDown(gX, { button: 0, pointerId: 11, clientX: 400, clientY: 150 });
    fireEvent.pointerMove(window, { pointerId: 11, clientX: 310, clientY: 150 });
    expect(useImageStore.getState().guides.find((g) => g.id === idX)?.pos).toBe(310);
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(useImageStore.getState().guides.find((g) => g.id === idX)?.pos).toBe(400);

    // 定規領域（sx < RULER_SIZE）へ戻して離すと削除
    fireEvent.pointerDown(gX, { button: 0, pointerId: 12, clientX: 400, clientY: 150 });
    fireEvent.pointerMove(window, { pointerId: 12, clientX: 5, clientY: 150 });
    fireEvent.pointerUp(window, { pointerId: 12, clientX: 5, clientY: 150 });
    expect(useImageStore.getState().guides.find((g) => g.id === idX)).toBeUndefined();

    // フォーカス中ガイドへの矢印微調整と Backspace 削除
    const gY = container.querySelector<HTMLButtonElement>(`[data-guide-id="${idY}"]`)!;
    fireEvent.keyDown(gY, { key: 'ArrowDown', shiftKey: true });
    expect(useImageStore.getState().guides.find((g) => g.id === idY)?.pos).toBe(190);
    fireEvent.keyDown(gY, { key: 'Backspace' });
    expect(useImageStore.getState().guides).toHaveLength(0);

    // アクティブスナップ線の描画と消去
    act(() => {
      setActiveSnapLines([{ axis: 'x', pos: 400, from: 0, to: 600, source: 'center' }]);
    });
    expect(container.querySelectorAll('[data-snap-line="center"]')).toHaveLength(1);
    act(() => {
      clearActiveSnapLines();
    });
    expect(container.querySelectorAll('[data-snap-line]')).toHaveLength(0);
  });

  it('設定ポップオーバー（GuidesSnapPopover）から定規・ガイド全消去・グリッド・スナップ対象・単位を操作できる', async () => {
    await openEditorWith([makeLayer(10)]);
    addGuide('x', 100);
    addGuide('y', 200);

    render(<ImageTools />);
    const trigger = screen.getByRole('button', { name: t.guides.buttonLabel });
    fireEvent.click(trigger);

    const dialog = screen.getByRole('dialog', { name: t.guides.popoverTitle });
    // 定規スイッチ
    fireEvent.click(within(dialog).getByRole('switch', { name: t.guides.rulers }));
    expect(useToolStore.getState().rulersVisible).toBe(true);
    // ガイドすべて消去
    fireEvent.click(within(dialog).getByRole('button', { name: t.guides.clearGuides }));
    expect(useImageStore.getState().guides).toHaveLength(0);
    // スナップ対象「他レイヤー」切替
    const layersChip = within(dialog).getByRole('button', { name: t.guides.targets.layers });
    expect(layersChip).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(layersChip);
    expect(useToolStore.getState().snapTargets.layers).toBe(false);
    // 単位 % 切替
    fireEvent.click(within(dialog).getByRole('button', { name: '%' }));
    expect(useToolStore.getState().rulerUnit).toBe('percent');
    // グリッド表示 ON
    fireEvent.click(within(dialog).getByRole('switch', { name: t.guides.showGrid }));
    expect(useToolStore.getState().gridVisible).toBe(true);
    // Escape で閉じる
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('dialog', { name: t.guides.popoverTitle })).toBeNull();
  });

  it('セッション開閉（closeEditor / openEditor）でガイドとスナップ線がクリーンに初期化される', async () => {
    await openEditorWith([makeLayer(10)]);
    addGuide('x', 150);
    setActiveSnapLines([{ axis: 'x', pos: 150, from: 0, to: 600, source: 'guide' }]);
    expect(useImageStore.getState().guides).toHaveLength(1);
    expect(useImageStore.getState().activeSnapLines).toHaveLength(1);

    await closeEditor();
    expect(useImageStore.getState().guides).toHaveLength(0);
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);
  });
});

describe('M27-1：4 オーバーレイのスナップ統合・修飾キー一時解除・スナップ線クリア', () => {
  it('TransformOverlay：ガイド吸着・⌘ 一時解除・pointerup / pointercancel でのスナップ線クリア', async () => {
    const layer = makeLayer(10, { offset: { x: 100, y: 100 }, width: 100, height: 80 });
    await openEditorWith([layer]);
    selectTool('move');
    selectLayer(10);
    addGuide('x', 260); // ガイド X=260（左端 256 で +4px 吸着 → x=260）

    const { container } = render(<TransformOverlay />);
    const overlay = container.querySelector<HTMLDivElement>('[role="group"]')!;
    const box = overlay.querySelector<HTMLDivElement>('[data-handle="move"]')!;
    attachBoxRect(overlay);
    attachBoxRect(box);

    // 通常ドラッグ：+156px → x=256 はガイド 260 にスナップして x=260
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(box, { button: 0, pointerId: 1, clientX: 120, clientY: 120 });
    fireEvent.pointerMove(box, { pointerId: 1, clientX: 276, clientY: 120 });
    expect(useImageStore.getState().transformDraft?.rect.x).toBe(260);
    expect(useImageStore.getState().activeSnapLines.some((l) => l.source === 'guide')).toBe(true);
    fireEvent.pointerUp(box, { pointerId: 1, clientX: 276, clientY: 120 });
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);

    // ⌘（metaKey）押下でスナップ一時解除 → ガイド 260 の 4px 手前（256）へドラッグしても吸着せず、スナップ線も出ない
    fireEvent.pointerDown(box, { button: 0, pointerId: 2, clientX: 280, clientY: 120 });
    fireEvent.pointerMove(box, { pointerId: 2, clientX: 276, clientY: 120, metaKey: true });
    expect(useImageStore.getState().transformDraft?.rect.x).toBe(256);
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);
    fireEvent.pointerCancel(box, { pointerId: 2 });
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);
    clearGuides();
  });

  it('ShapeOverlay ＆ EditorCanvas 図形作成：ガイド吸着・⌘ 解除・終了時スナップ線クリア', async () => {
    const shapeParams = parseShapeRenderParams({
      shape: { kind: 'rect', width: 100, height: 80 },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: null,
    });
    const shapeNode: EditNodeDto = {
      id: 21,
      op: 'shape.render',
      v: 1,
      enabled: true,
      inputs: [],
      params: serializeShapeRenderParams(shapeParams),
      log: null,
    };
    const shapeLayer = makeLayer(11, {
      kind: 'shape',
      shapeNode: 21,
      offset: { x: 100, y: 100 },
      width: 100,
      height: 80,
    });
    await openEditorWith([shapeLayer], [shapeNode]);
    selectTool('shapeRect');
    selectLayer(11);
    addGuide('x', 240);

    const { container } = render(<ShapeOverlay />);
    const overlay = container.querySelector<HTMLDivElement>('[data-shape-overlay="true"]')!;
    const moveArea = container.querySelector<HTMLDivElement>('[data-shape-handle="move"]')!;
    attachBoxRect(overlay);
    attachBoxRect(moveArea);

    // 既存図形移動：+137 → x=237 → ガイド 240 へスナップ（anchorDelta.x = 140）
    fireEvent.pointerDown(moveArea, { button: 0, pointerId: 1, clientX: 120, clientY: 120 });
    fireEvent.pointerMove(moveArea, { pointerId: 1, clientX: 257, clientY: 120 });
    expect(useImageStore.getState().shapeHandleDraft?.anchorDelta.x).toBe(140);
    expect(useImageStore.getState().activeSnapLines.some((l) => l.source === 'guide')).toBe(true);
    fireEvent.pointerUp(moveArea, { pointerId: 1, clientX: 257, clientY: 120 });
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);

    // 新規図形ドラッグ作成（EditorCanvas）：終点 X=237 → ガイド 240 へスナップ
    const canvasView = render(<EditorCanvas />);
    const host = canvasView.container.querySelector<HTMLElement>('[data-cursor]')!;
    const canvas = canvasView.container.querySelector<HTMLCanvasElement>('canvas')!;
    attachBoxRect(host);
    attachBoxRect(canvas);
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 140, clientY: 140 });
    fireEvent.pointerMove(canvas, { pointerId: 2, clientX: 237, clientY: 220 });
    expect(useImageStore.getState().shapeCreateDraft?.curX).toBe(240);
    expect(useImageStore.getState().activeSnapLines.some((l) => l.source === 'guide')).toBe(true);
    fireEvent.pointerUp(canvas, { button: 0, pointerId: 2, clientX: 237, clientY: 220 });
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);
    await waitFor(() => {
      const addStep = vi
        .mocked(stepEdit)
        .mock.calls.flatMap((c) => c[1] as EditStepDto[])
        .find((s) => s.type === 'addShapeLayer');
      expect(addStep?.type === 'addShapeLayer' && addStep.anchor).toEqual({ x: 140, y: 140 });
      expect(
        addStep?.type === 'addShapeLayer' &&
          (addStep.params as { shape?: { width?: number } }).shape?.width,
      ).toBe(100);
    });
  });

  it('FreeTransformOverlay：移動ドラッグでガイドへスナップし、pointerup でスナップ線をクリアする', async () => {
    const layer = makeLayer(10, { offset: { x: 100, y: 100 }, width: 100, height: 80 });
    await openEditorWith([layer]);
    selectLayer(10);
    addGuide('x', 260);
    act(() => {
      expect(startFreeTransform('free')).toBe(true);
    });

    const { container } = render(<FreeTransformOverlay />);
    const overlay = container.querySelector<HTMLDivElement>(
      '[data-free-transform-overlay="free"]',
    )!;
    attachBoxRect(overlay);

    // 枠内 (150, 140) から +156px 右へ移動 → 左端 256 がガイド 260 へスナップ（+160px）
    fireEvent.pointerDown(overlay, { button: 0, pointerId: 1, clientX: 150, clientY: 140 });
    fireEvent.pointerMove(overlay, { pointerId: 1, clientX: 306, clientY: 140 });
    expect(useImageStore.getState().activeSnapLines.some((l) => l.source === 'guide')).toBe(true);
    const ft = useImageStore.getState().freeTransform!;
    expect(Math.round(ft.boxRect.x + ft.corners[0][0] * ft.boxRect.w)).toBe(260);
    fireEvent.pointerUp(overlay, { pointerId: 1, clientX: 306, clientY: 140 });
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);
  });

  it('TextInlineOverlay：ボックス幅ハンドルがガイドへスナップし、Ctrl で一時解除・終了でスナップ線をクリアする', async () => {
    const textParams = parseTextRenderParams({
      text: 'テスト',
      layout: 'box',
      writingMode: 'horizontal',
      boxExtent: 200,
    });
    const textNode: EditNodeDto = {
      id: 31,
      op: 'text.render',
      v: 1,
      enabled: true,
      inputs: [],
      params: serializeTextRenderParams(textParams),
      log: null,
    };
    const textLayer = makeLayer(12, {
      kind: 'text',
      textNode: 31,
      offset: { x: 100, y: 100 },
      width: 200,
      height: 60,
    });
    await openEditorWith([textLayer], [textNode]);
    addGuide('x', 360); // ボックス左端 100 + 幅 260 = 右端 360

    act(() => {
      expect(startInlineTextEditForLayer(12)).toBe(true);
    });
    const { container } = render(<TextInlineOverlay />);
    const handle = container.querySelector<HTMLButtonElement>('[data-text-box-handle="true"]')!;

    // +57px ドラッグ → 右端 357 がガイド 360 へスナップ → boxExtent=260
    fireEvent.pointerDown(handle, { button: 0, pointerId: 1, clientX: 300, clientY: 130 });
    fireEvent.pointerMove(window, { pointerId: 1, clientX: 357, clientY: 130 });
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(260);
    expect(useImageStore.getState().activeSnapLines.some((l) => l.source === 'guide')).toBe(true);
    fireEvent.pointerUp(window, { pointerId: 1, clientX: 357, clientY: 130 });
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);

    // Ctrl 押下でスナップ一時解除 → 生の幅 260 + 57? いや開始は 260 なので +10 戻す等ではなく -3px（右端 357）で確認
    fireEvent.pointerDown(handle, { button: 0, pointerId: 2, clientX: 360, clientY: 130 });
    fireEvent.pointerMove(window, { pointerId: 2, clientX: 357, clientY: 130, ctrlKey: true });
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(257);
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);
    fireEvent.pointerCancel(window, { pointerId: 2 });
    expect(useImageStore.getState().activeSnapLines).toHaveLength(0);
  });
});
