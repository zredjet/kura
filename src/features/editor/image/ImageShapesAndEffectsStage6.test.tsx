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
  openEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { useNoticeStore } from '../../../stores/noticeStore';
import { handleEditorKey } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { closeEditor, isDocStep, useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import {
  DEFAULT_DROP_SHADOW_EFFECT,
  DEFAULT_STROKE_EFFECT,
  hasActiveLayerEffects,
  parseLayerEffectsParams,
  serializeLayerEffectsParams,
} from './effectsParams';
import { ImageEffectsPane } from './ImageEffectsPane';
import { ImageFloatingEditor } from './ImageFloatingEditor';
import { ImageLayersPanel } from './ImageLayersPanel';
import { ImageShapePane } from './ImageShapePane';
import {
  addShapeLayerFromDrag,
  buildDefaultShapeParams,
  commitLayerShape,
  commitPenCreateDraft,
  commitTextEdit,
  editorController,
  openFloatingEditor,
  previewLayerEffects,
  previewLayerShape,
  retouchStreamEnd,
  retouchStreamStart,
  selectLayer,
  selectLayerWithModifiers,
  selectTool,
  setFloatingEditorTab,
  setPenSelection,
  setShapeHandleDraft,
  startNewInlineTextEdit,
  startPenCreateDraft,
  startPenNewSubpathOnLayer,
  updateInlineTextParams,
  useImageStore,
} from './imageStore';
import { LayerEditorBody } from './LayerEditorBody';
import { computePreviewBadgePosition, ShapeOverlay } from './ShapeOverlay';
import {
  computeCreateBox,
  formatDashInput,
  parseDashInput,
  parseShapeRenderParams,
  serializeShapeRenderParams,
  shapeCanvasAnchor,
  snapAngle45,
  starInnerHandleLocal,
  vectorPathToSvgD,
} from './shapeParams';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, parseSettings, useToolStore } from './toolStore';
import { TransformOverlay } from './TransformOverlay';
import { VectorPenOverlay } from './VectorPenOverlay';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  selectionOpEdit: vi.fn(),
  maskViewEdit: vi.fn(async () => ({ type: 'none' })),
  closeEdit: vi.fn(async () => undefined),
  listEditFormats: vi.fn(async () => ({ current: 'png', formats: [] })),
  listPendingSaves: vi.fn(async () => []),
  histogramEdit: vi.fn(async () => null),
}));

vi.mock('../../../ipc/fonts', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/fonts')>()),
  listLibraryFonts: vi.fn(async () => []),
  listSystemFonts: vi.fn(async () => []),
  importSystemFont: vi.fn(),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;

function makeItem(id = 1, w = 800, h = 600): ItemSummaryDto {
  return {
    id,
    hash: id.toString(16).padStart(64, '0'),
    title: `shape-photo-${id}`,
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
    width: 800,
    height: 600,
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
    textNode: null,
    shapeNode: null,
    effectsNode: null,
    effectsEnabled: false,
    effectsPad: null,
    hasDownstreamTransform: false,
    textOrigin: null,
    shapeOrigin: null,
    fixedInput: null,
    standalone: false,
    ...overrides,
  };
}

function makeShapeLayer(
  id: number,
  shapeNode: number,
  overrides: Partial<EditLayerSummaryDto> = {},
): EditLayerSummaryDto {
  return makeLayer(id, {
    kind: 'shape',
    name: `図形 ${id}`,
    offset: { x: 100, y: 120 },
    width: 200,
    height: 120,
    shapeNode,
    shapeOrigin: [0, 0],
    ...overrides,
  });
}

function makeShapeNode(id: number, params: ReturnType<typeof parseShapeRenderParams>): EditNodeDto {
  return {
    id,
    op: 'shape.render',
    v: 1,
    enabled: true,
    inputs: [],
    params: serializeShapeRenderParams(params),
    log: null,
  };
}

function makeEffectsNode(
  id: number,
  params: ReturnType<typeof parseLayerEffectsParams>,
  enabled = true,
): EditNodeDto {
  return {
    id,
    op: 'layer.effects',
    v: 1,
    enabled,
    inputs: [],
    params: serializeLayerEffectsParams(params),
    log: null,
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
    canvasWidth: 800,
    canvasHeight: 600,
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
    fullWidth: 800,
    fullHeight: 600,
    width: 800,
    height: 600,
    frames: [{ index: 0, x: 0, y: 0, w: 800, h: 600, durationMs: null }],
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

function makeSelection(overrides: Partial<EditSelectionDto> = {}): EditSelectionDto {
  return {
    active: true,
    provisional: false,
    gen: 1,
    level: 0,
    fullWidth: 800,
    fullHeight: 600,
    width: 800,
    height: 600,
    tile: 256,
    bounds: { x: 10, y: 10, w: 100, h: 100 },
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

async function openWith(
  layers: EditLayerSummaryDto[],
  nodes: EditNodeDto[] = [],
  options: { selection?: EditSelectionDto | null } = {},
): Promise<void> {
  const tree = layers.length > 0 ? makeTree(layers) : null;
  const initView = makeView(tree);
  const docDto = {
    base: null,
    order: nodes.map((n) => n.id),
    nodes,
    outputs: [
      {
        id: 0,
        from:
          nodes.length > 0
            ? ({ from: 'node', id: nodes[nodes.length - 1]!.id } as const)
            : ({ from: 'input', id: 0 } as const),
        format: { type: 'keep' } as const,
        quantize: null,
        expand: { type: 'one' } as const,
      },
    ],
  };
  const opened: EditOpenedDto = {
    session: 'sess-m25-s6',
    itemId: 1,
    baseVersion: 0,
    source: {
      kind: 'image',
      width: 800,
      height: 600,
      frames: 1,
      format: 'rgba8',
      audio: null,
    },
    originalFormat: 'png',
    pixelArt: false,
    recipe: null,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    result: {
      status: makeStatus(),
      doc: docDto,
      created: [],
      rejected: null,
      notices: [],
      view: { type: 'shown', view: initView },
      selection: options.selection ?? null,
    },
    layersUnfolded: layers.length > 0,
    layerImportWarnings: [],
  };
  let rev = 1;
  vi.mocked(openEdit).mockResolvedValueOnce(opened);
  vi.mocked(viewEdit).mockImplementation(async () => ({
    status: makeStatus({ rev }),
    doc: docDto,
    created: [],
    rejected: null,
    notices: [],
    view: { type: 'shown', view: makeView(tree, { rev }) },
    selection: options.selection ?? null,
  }));
  vi.mocked(stepEdit).mockImplementation(async (_id, steps): Promise<EditStepResultDto> => {
    rev++;
    const isPreview = steps.some(
      (s) =>
        (s.type === 'updateShapeLayer' && s.commitMode === 'preview') ||
        (s.type === 'setLayerEffects' && s.commitMode === 'preview'),
    );
    return {
      status: makeStatus({
        rev,
        head: isPreview ? 1 : rev,
        dirty: !isPreview,
        canUndo: !isPreview,
        provisional: isPreview,
      }),
      doc: docDto,
      created: steps.some((s) => s.type === 'addShapeLayer') ? [99] : [],
      rejected: null,
      notices: [],
      view: { type: 'shown', view: makeView(tree, { rev }) },
      selection: useImageStore.getState().selection,
    };
  });
  await act(async () => {
    openEditor(makeItem(1));
    await Promise.resolve();
  });
  await waitFor(() => expect(useEditorStore.getState().phase).toBe('open'));
}

function setIdentityViewport(el: Element | null, w = 800, h = 600): void {
  const ctrl = editorController();
  if (ctrl) {
    Object.defineProperty(ctrl, 'transform', {
      configurable: true,
      get: () => ({ zoom: 1, ox: 0, oy: 0 }),
    });
    Object.defineProperty(ctrl, 'stageSize', {
      configurable: true,
      get: () => ({ w, h }),
    });
    vi.spyOn(ctrl, 'imagePoint').mockImplementation((lx, ly) => [Math.floor(lx), Math.floor(ly)]);
    vi.spyOn(ctrl, 'contains').mockReturnValue(true);
  }
  if (el) {
    vi.spyOn(el, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      right: w,
      bottom: h,
      width: w,
      height: h,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    } as DOMRect);
  }
}

function sentSteps(): EditStepDto[] {
  return vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1]);
}

function fireKey(key: string, opts: Partial<KeyboardEventInit> = {}, target?: Element): boolean {
  const ev = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...opts });
  if (target) {
    Object.defineProperty(ev, 'target', { value: target, configurable: true });
  }
  return handleEditorKey(ev);
}

describe('M25 段 6：図形 7 種・ベクターペン（P）・L4 図形／効果・fx バッジ・狭窓非重畳', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useNoticeStore.getState().clear();
    useToolStore.setState({ ...DEFAULT_TOOLS });
    document.documentElement.style.removeProperty('--editor-capsule-dodge-bottom');
  });

  afterEach(async () => {
    await act(async () => {
      closeEditor();
      await Promise.resolve();
    });
    vi.restoreAllMocks();
    document.documentElement.style.removeProperty('--editor-capsule-dodge-bottom');
  });

  it('shapeParams・effectsParams・toolStore 永続化の往復シリアライズと純粋幾何計算が仕様どおり動く', () => {
    // 1. 全 8 種 shapeParams 往復
    const starIn = parseShapeRenderParams({
      shape: {
        kind: 'star',
        width: 220,
        height: 180,
        points: 7,
        innerRatio: 0.35,
        rotationDeg: 15,
      },
      fill: {
        kind: 'linearGradient',
        start: [0, 0],
        end: [1, 1],
        stops: [
          { offset: 0, color: [255, 255, 255, 255] },
          { offset: 1, color: [0, 120, 255, 255] },
        ],
      },
      stroke: {
        color: [20, 30, 40, 255],
        width: 4,
        align: 'outside',
        cap: 'round',
        join: 'miter',
        miterLimit: 6,
        dash: [8, 4],
        dashOffset: 2,
      },
    });
    const starOut = serializeShapeRenderParams(starIn);
    expect(parseShapeRenderParams(starOut)).toEqual(starIn);

    // 2. 破線文字列パース＆正規化
    expect(parseDashInput('6, 4  2')).toEqual([6, 4, 2]);
    expect(parseDashInput('0, 0')).toEqual([]);
    expect(formatDashInput([6, 4])).toBe('6, 4');

    // 3. computeCreateBox（⇧ 正方形・⌥ 中心起点）＆ snapAngle45 ＆ starInnerHandleLocal
    expect(computeCreateBox(100, 100, 180, 130, true, false)).toEqual({
      x: 100,
      y: 100,
      w: 80,
      h: 80,
    });
    expect(computeCreateBox(100, 100, 140, 120, false, true)).toEqual({
      x: 60,
      y: 80,
      w: 80,
      h: 40,
    });
    const snapped = snapAngle45(0, 0, 100, 95);
    expect(Math.abs(snapped.x - snapped.y)).toBeLessThan(0.01);
    const valley = starInnerHandleLocal({
      kind: 'star',
      width: 200,
      height: 200,
      points: 5,
      innerRatio: 0.5,
      rotationDeg: 0,
    });
    expect(Math.hypot(valley.x - 100, valley.y - 100)).toBeCloseTo(50, 2);

    // 4. vectorPathToSvgD（曲線 C + 閉路 Z）
    const d = vectorPathToSvgD(
      [
        {
          closed: true,
          nodes: [
            { anchor: [0, 0], handleIn: null, handleOut: [10, 0] },
            { anchor: [40, 20], handleIn: [-10, 0], handleOut: null },
          ],
        },
      ],
      (x, y) => ({ x, y }),
    );
    expect(d).toContain('M 0 0 C 10 0, 30 20, 40 20');
    expect(d).toContain('Z');

    // 5. effectsParams 往復と hasActiveLayerEffects
    const fxIn = parseLayerEffectsParams({
      stroke: { ...DEFAULT_STROKE_EFFECT, width: 6, position: 'center' },
      dropShadow: { ...DEFAULT_DROP_SHADOW_EFFECT, offsetX: 12, blur: 18 },
    });
    expect(hasActiveLayerEffects(fxIn)).toBe(true);
    expect(parseLayerEffectsParams(serializeLayerEffectsParams(fxIn))).toEqual(fxIn);
    expect(hasActiveLayerEffects(parseLayerEffectsParams({}))).toBe(false);

    // 6. toolStore 永続化サニタイズ
    const parsedTools = parseSettings(
      JSON.stringify({
        ...DEFAULT_TOOLS,
        shapeStrokeWidth: 5,
        shapeStrokeAlign: 'inside',
        shapeStrokeDash: [10, 3],
        shapeStarPoints: 8,
        shapeStarInnerRatio: 0.6,
        shapeFillRule: 'evenOdd',
      }),
    );
    expect(parsedTools.shapeStrokeWidth).toBe(5);
    expect(parsedTools.shapeStrokeAlign).toBe('inside');
    expect(parsedTools.shapeStrokeDash).toEqual([10, 3]);
    expect(parsedTools.shapeStarPoints).toBe(8);
    expect(parsedTools.shapeStarInnerRatio).toBe(0.6);
    expect(parsedTools.shapeFillRule).toBe('evenOdd');
  });

  it('図形 7 種のドラッグ作成：⇧ 正方形・⌥ 中心・矢印 ⇧ 45°・<4px 破棄 0 IPC・Escape 後の pointerup 誤確定防止', async () => {
    const bg = makeLayer(10, { kind: 'pixel', name: 'レイヤー 1' });
    await openWith([bg]);
    const view = render(<EditorCanvas />);
    const host = view.container.querySelector('[data-cursor]') as HTMLElement;
    const canvas = view.container.querySelector('canvas') as HTMLCanvasElement;
    setIdentityViewport(host);

    // 1. 長方形 + ⇧ 正方形ドラッグ → addShapeLayer(1 Undo 単位)
    act(() => selectTool('shapeRect'));
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, clientX: 100, clientY: 120 });
    fireEvent.pointerMove(canvas, {
      pointerId: 1,
      clientX: 220,
      clientY: 160,
      shiftKey: true,
    });
    expect(view.container.querySelector('[data-shape-create-preview="true"]')).toBeTruthy();
    fireEvent.pointerUp(canvas, {
      pointerId: 1,
      button: 0,
      clientX: 220,
      clientY: 160,
      shiftKey: true,
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));
    const rectStep = sentSteps().find((s) => s.type === 'addShapeLayer');
    expect(rectStep?.type === 'addShapeLayer' && rectStep.anchor).toEqual({ x: 100, y: 120 });
    expect(
      rectStep?.type === 'addShapeLayer' && (rectStep.params as Record<string, unknown>).shape,
    ).toEqual({ kind: 'rect', width: 120, height: 120 });

    // 2. 楕円 + ⌥ 中心起点ドラッグ
    vi.mocked(stepEdit).mockClear();
    act(() => selectTool('shapeEllipse'));
    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, clientX: 200, clientY: 200 });
    fireEvent.pointerMove(canvas, { pointerId: 2, clientX: 250, clientY: 230, altKey: true });
    fireEvent.pointerUp(canvas, {
      pointerId: 2,
      button: 0,
      clientX: 250,
      clientY: 230,
      altKey: true,
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));
    const ellStep = sentSteps().find((s) => s.type === 'addShapeLayer');
    expect(ellStep?.type === 'addShapeLayer' && ellStep.anchor).toEqual({ x: 150, y: 170 });
    expect(
      ellStep?.type === 'addShapeLayer' && (ellStep.params as Record<string, unknown>).shape,
    ).toEqual({ kind: 'ellipse', width: 100, height: 60 });

    // 3. 矢印 + ⇧ 45° 吸着
    vi.mocked(stepEdit).mockClear();
    act(() => selectTool('shapeArrow'));
    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(canvas, { pointerId: 3, clientX: 200, clientY: 196, shiftKey: true });
    fireEvent.pointerUp(canvas, {
      pointerId: 3,
      button: 0,
      clientX: 200,
      clientY: 196,
      shiftKey: true,
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));
    const arrowStep = sentSteps().find((s) => s.type === 'addShapeLayer');
    const arrowShape =
      arrowStep?.type === 'addShapeLayer'
        ? ((arrowStep.params as Record<string, unknown>).shape as Record<string, number>)
        : null;
    expect(arrowShape?.kind).toBe('arrow');
    expect(Math.abs((arrowShape?.x2 ?? 0) - (arrowShape?.y2 ?? 999))).toBeLessThan(0.1);

    // 4. <4px の誤クリックは 0 IPC で破棄
    vi.mocked(stepEdit).mockClear();
    act(() => selectTool('shapeStar'));
    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, clientX: 300, clientY: 300 });
    fireEvent.pointerMove(canvas, { pointerId: 4, clientX: 302, clientY: 301 });
    fireEvent.pointerUp(canvas, { pointerId: 4, button: 0, clientX: 302, clientY: 301 });
    expect(sentSteps()).toHaveLength(0);

    // 5. ドラッグ中の Escape 後に pointerup が来ても誤確定（0 IPC）させない
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(canvas, { pointerId: 5, button: 0, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(canvas, { pointerId: 5, clientX: 240, clientY: 220 });
    expect(useImageStore.getState().shapeCreateDraft).not.toBeNull();
    act(() => {
      expect(fireKey('Escape')).toBe(true);
    });
    expect(useImageStore.getState().shapeCreateDraft).toBeNull();
    fireEvent.pointerUp(canvas, { pointerId: 5, button: 0, clientX: 240, clientY: 220 });
    expect(sentSteps()).toHaveLength(0);
  });

  it('既存図形のキャンバスハンドル：nw リサイズ 1 操作原子 anchorDelta・角丸／星内径・矢印終点 ⇧ 45°・Escape ロールバック', async () => {
    const rrParams = parseShapeRenderParams({
      shape: { kind: 'roundedRect', width: 200, height: 120, radius: 16 },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: null,
    });
    const starParams = parseShapeRenderParams({
      shape: { kind: 'star', width: 200, height: 200, points: 5, innerRatio: 0.45, rotationDeg: 0 },
      fill: { kind: 'solid', color: [255, 200, 0, 255] },
      stroke: null,
    });
    const rrLayer = makeShapeLayer(11, 21, { offset: { x: 100, y: 100 }, width: 200, height: 120 });
    const starLayer = makeShapeLayer(12, 22, {
      offset: { x: 200, y: 150 },
      width: 200,
      height: 200,
    });
    await openWith(
      [rrLayer, starLayer],
      [makeShapeNode(21, rrParams), makeShapeNode(22, starParams)],
    );

    act(() => {
      selectLayer(rrLayer.id);
      selectTool('shapeRoundedRect');
    });
    const view = render(<ShapeOverlay />);
    const overlay = view.container.querySelector('[data-shape-overlay="true"]') as HTMLElement;
    setIdentityViewport(overlay);
    view.rerender(<ShapeOverlay />);

    // 1. nw ハンドルドラッグ → preview → step で anchorDelta: { x: -20, y: -10 } + width: 220, height: 130 を 1 操作送信
    const nwBtn = view.container.querySelector('[data-shape-handle="nw"]') as HTMLButtonElement;
    fireEvent.pointerDown(nwBtn, { pointerId: 1, button: 0, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(nwBtn, { pointerId: 1, clientX: 80, clientY: 90 });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'preview'),
      ).toBe(true),
    );
    fireEvent.pointerUp(nwBtn, { pointerId: 1, button: 0, clientX: 80, clientY: 90 });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step'),
      ).toBe(true),
    );
    const nwCommit = sentSteps().find(
      (s) => s.type === 'updateShapeLayer' && s.commitMode === 'step',
    );
    expect(nwCommit?.type === 'updateShapeLayer' && nwCommit.anchorDelta).toEqual({
      x: -20,
      y: -10,
    });
    expect(
      nwCommit?.type === 'updateShapeLayer' && (nwCommit.params as Record<string, unknown>).shape,
    ).toEqual({ kind: 'roundedRect', width: 220, height: 130, radius: 16 });

    // 2. 角丸半径ハンドルドラッグ → Escape で cancelPreview、直後 pointerup でも step 誤確定しない
    vi.mocked(stepEdit).mockClear();
    const radBtn = view.container.querySelector(
      '[data-shape-handle="radius"]',
    ) as HTMLButtonElement;
    fireEvent.pointerDown(radBtn, { pointerId: 2, button: 0, clientX: 116, clientY: 114 });
    fireEvent.pointerMove(radBtn, { pointerId: 2, clientX: 140, clientY: 114 });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'preview'),
      ).toBe(true),
    );
    act(() => {
      expect(fireKey('Escape')).toBe(true);
    });
    // 同一ティック pointerup が来ても commit しない
    fireEvent.pointerUp(radBtn, { pointerId: 2, button: 0, clientX: 140, clientY: 114 });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'cancelPreview')).toBe(true));
    expect(sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step')).toBe(
      false,
    );

    // 3. 星の内径比ハンドル（innerRatio）
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectLayer(starLayer.id);
      selectTool('shapeStar');
    });
    view.rerender(<ShapeOverlay />);
    const innerBtn = view.container.querySelector(
      '[data-shape-handle="innerRatio"]',
    ) as HTMLButtonElement;
    expect(innerBtn).toBeTruthy();
    fireEvent.pointerDown(innerBtn, { pointerId: 3, button: 0, clientX: 326, clientY: 214 });
    fireEvent.pointerMove(innerBtn, { pointerId: 3, clientX: 370, clientY: 250 });
    fireEvent.pointerUp(innerBtn, { pointerId: 3, button: 0, clientX: 370, clientY: 250 });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step'),
      ).toBe(true),
    );
    const starCommit = sentSteps().find(
      (s) => s.type === 'updateShapeLayer' && s.commitMode === 'step',
    );
    const starShape =
      starCommit?.type === 'updateShapeLayer'
        ? ((starCommit.params as Record<string, unknown>).shape as Record<string, number>)
        : null;
    expect(starShape?.kind).toBe('star');
    expect(starShape?.innerRatio).toBeCloseTo(0.7, 2);
  });

  it('hasDownstreamTransform またはロック時はキャンバスハンドルを抑止し、L4 図形タブは注記表示＋安全編集・ロック時は無効化', async () => {
    const params = parseShapeRenderParams({
      shape: { kind: 'rect', width: 160, height: 100 },
      fill: { kind: 'solid', color: [100, 180, 255, 255] },
      stroke: null,
    });
    const deformed = makeShapeLayer(11, 21, { hasDownstreamTransform: true });
    const locked = makeShapeLayer(12, 22, { locked: true });
    await openWith([deformed, locked], [makeShapeNode(21, params), makeShapeNode(22, params)]);

    act(() => {
      selectLayer(deformed.id);
      selectTool('shapeRect');
    });
    const ov = render(<ShapeOverlay />);
    expect(ov.container.querySelector('[data-shape-overlay="true"]')).toBeNull();
    ov.unmount();

    // L4 図形タブは hasDownstreamTransform 注記を出したうえで幅を編集できる
    const pane = render(<ImageShapePane layer={deformed} />);
    expect(pane.container.querySelector('[data-downstream-transform-note="true"]')).toBeTruthy();
    const widthInput = screen.getByLabelText(t.vectorShape.width);
    fireEvent.change(widthInput, { target: { value: '240' } });
    fireEvent.blur(widthInput);
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true));
    pane.unmount();

    // ロック済み図形レイヤーは <fieldset disabled> で全操作を遮断
    const lockedPane = render(<ImageShapePane layer={locked} />);
    const fs = lockedPane.container.querySelector('fieldset');
    expect(fs?.disabled).toBe(true);
    lockedPane.unmount();
  });

  it('ConvertShapeToPath：L4 図形タブおよび下部カプセル詳細から 1 回の Undo でベクターパス変換できる', async () => {
    const params = parseShapeRenderParams({
      shape: { kind: 'polygon', width: 180, height: 180, sides: 6, rotationDeg: 0 },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: null,
    });
    const layer = makeShapeLayer(11, 21);
    await openWith([layer], [makeShapeNode(21, params)]);

    act(() => {
      selectLayer(layer.id);
      selectTool('shapePolygon');
    });

    // 1. L4 図形タブから変換
    const pane = render(<ImageShapePane layer={layer} />);
    fireEvent.click(screen.getByRole('button', { name: t.vectorShape.convertToPath }));
    await waitFor(() =>
      expect(sentSteps()).toContainEqual({ type: 'convertShapeToPath', layer: layer.id }),
    );
    expect(useNoticeStore.getState().message).toBe(t.vectorShape.convertedToPathNotice);
    pane.unmount();

    // 2. 下部カプセル［詳細 ▾］からも変換
    vi.mocked(stepEdit).mockClear();
    const cap = render(<ToolSettings />);
    fireEvent.click(screen.getByRole('button', { name: t.vectorShape.detailButton }));
    fireEvent.click(screen.getByRole('button', { name: t.vectorShape.convertToPath }));
    await waitFor(() =>
      expect(sentSteps()).toContainEqual({ type: 'convertShapeToPath', layer: layer.id }),
    );
    cap.unmount();
  });

  it('ベクターペン（P）新規作成：直線・対称接線・⌥ 独立折れ角 cusp・8px 閉路確定・ダブルクリック重複除去・<2 点破棄 0 IPC', async () => {
    const bg = makeLayer(10, { kind: 'pixel' });
    await openWith([bg]);
    const view = render(<EditorCanvas />);
    const host = view.container.querySelector('[data-cursor]') as HTMLElement;
    const canvas = view.container.querySelector('canvas') as HTMLCanvasElement;
    setIdentityViewport(host);

    act(() => selectTool('vectorPen'));

    // 1. 点 0 クリック（直線）→ 点 1 対称接線ドラッグ → 点 2 ⌥ 独立折れ角ドラッグ → 始点 4px 以内クリックで閉路確定
    fireEvent.pointerDown(canvas, { pointerId: 1, button: 0, clientX: 100, clientY: 100 });
    fireEvent.pointerUp(canvas, { pointerId: 1, button: 0, clientX: 100, clientY: 100 });

    fireEvent.pointerDown(canvas, { pointerId: 2, button: 0, clientX: 200, clientY: 100 });
    fireEvent.pointerMove(canvas, { pointerId: 2, clientX: 230, clientY: 120 });
    fireEvent.pointerUp(canvas, { pointerId: 2, button: 0, clientX: 230, clientY: 120 });

    fireEvent.pointerDown(canvas, { pointerId: 3, button: 0, clientX: 200, clientY: 200 });
    fireEvent.pointerMove(canvas, { pointerId: 3, clientX: 170, clientY: 220, altKey: true });
    fireEvent.pointerUp(canvas, {
      pointerId: 3,
      button: 0,
      clientX: 170,
      clientY: 220,
      altKey: true,
    });

    // 始点 (100, 100) から 4px の位置をクリック → 閉路して 1 Undo addShapeLayer
    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, clientX: 103, clientY: 102 });
    fireEvent.pointerUp(canvas, { pointerId: 4, button: 0, clientX: 103, clientY: 102 });

    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));
    const closedStep = sentSteps().find((s) => s.type === 'addShapeLayer');
    const closedPath =
      closedStep?.type === 'addShapeLayer'
        ? (
            (closedStep.params as Record<string, unknown>).shape as {
              kind: string;
              path: {
                subpaths: {
                  closed: boolean;
                  nodes: {
                    anchor: [number, number];
                    handleIn: [number, number] | null;
                    handleOut: [number, number] | null;
                  }[];
                }[];
              };
            }
          ).path
        : null;
    expect(closedPath?.subpaths).toHaveLength(1);
    expect(closedPath?.subpaths[0]?.closed).toBe(true);
    expect(closedPath?.subpaths[0]?.nodes).toHaveLength(3);
    // 点 1 は対称接線
    expect(closedPath?.subpaths[0]?.nodes[1]?.handleOut).toEqual([30, 20]);
    expect(closedPath?.subpaths[0]?.nodes[1]?.handleIn).toEqual([-30, -20]);
    // 点 2 は ⌥ 独立折れ角（handleIn が未設定のまま）
    expect(closedPath?.subpaths[0]?.nodes[2]?.handleOut).toEqual([-30, 20]);
    expect(closedPath?.subpaths[0]?.nodes[2]?.handleIn).toBeUndefined();

    // 2. ダブルクリック開パス確定：2 打目の重複 0 長アンカーを自動除去して 2 点パスを確定
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(canvas, { pointerId: 10, button: 0, clientX: 50, clientY: 50 });
    fireEvent.pointerUp(canvas, { pointerId: 10, button: 0, clientX: 50, clientY: 50 });
    fireEvent.pointerDown(canvas, { pointerId: 11, button: 0, clientX: 150, clientY: 80 });
    fireEvent.pointerUp(canvas, { pointerId: 11, button: 0, clientX: 150, clientY: 80 });
    // ダブルクリック 2 打目（同座標）
    fireEvent.pointerDown(canvas, { pointerId: 12, button: 0, clientX: 150, clientY: 80 });
    fireEvent.pointerUp(canvas, { pointerId: 12, button: 0, clientX: 150, clientY: 80 });
    fireEvent.doubleClick(canvas, { clientX: 150, clientY: 80 });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));
    const openStep = sentSteps().find((s) => s.type === 'addShapeLayer');
    const openNodes =
      openStep?.type === 'addShapeLayer'
        ? (
            (openStep.params as Record<string, unknown>).shape as {
              path: { subpaths: { closed: boolean; nodes: unknown[] }[] };
            }
          ).path.subpaths[0]
        : null;
    expect(openNodes?.closed).toBe(false);
    expect(openNodes?.nodes).toHaveLength(2);

    // 3. 1 点のみで Enter 確定 → 2 点未満クリーン破棄（0 IPC）
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(canvas, { pointerId: 20, button: 0, clientX: 300, clientY: 300 });
    fireEvent.pointerUp(canvas, { pointerId: 20, button: 0, clientX: 300, clientY: 300 });
    expect(useImageStore.getState().penCreateDraft).not.toBeNull();
    act(() => {
      expect(fireKey('Enter')).toBe(true);
    });
    expect(useImageStore.getState().penCreateDraft).toBeNull();
    expect(sentSteps()).toHaveLength(0);

    // 4. 2 点打って Escape → 0 IPC ロールバック
    fireEvent.pointerDown(canvas, { pointerId: 21, button: 0, clientX: 310, clientY: 310 });
    fireEvent.pointerUp(canvas, { pointerId: 21, button: 0, clientX: 310, clientY: 310 });
    fireEvent.pointerDown(canvas, { pointerId: 22, button: 0, clientX: 390, clientY: 340 });
    fireEvent.pointerUp(canvas, { pointerId: 22, button: 0, clientX: 390, clientY: 340 });
    act(() => {
      expect(fireKey('Escape')).toBe(true);
    });
    expect(useImageStore.getState().penCreateDraft).toBeNull();
    expect(sentSteps()).toHaveLength(0);
  });

  it('既存 path レイヤーの接線ドラッグ（通常＝滑らか連動・⌥＝片側独立 cusp）・Escape 防護・新規サブパス追加', async () => {
    const pathParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: [-20, 0], handleOut: [20, 0] },
                { anchor: [100, 0], handleIn: [-20, 0], handleOut: [20, 0] },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: {
        color: [255, 255, 255, 255],
        width: 2,
        align: 'center',
        cap: 'round',
        join: 'round',
        miterLimit: 4,
        dash: [],
        dashOffset: 0,
      },
    });
    const pathLayer = makeShapeLayer(11, 21, { offset: { x: 100, y: 100 }, shapeOrigin: [0, 0] });
    await openWith([pathLayer], [makeShapeNode(21, pathParams)]);

    act(() => {
      selectLayer(pathLayer.id);
      selectTool('vectorPen');
    });
    const view = render(<VectorPenOverlay />);
    const overlay = view.container.querySelector('[data-pen-overlay="true"]') as HTMLElement;
    setIdentityViewport(overlay);
    view.rerender(<VectorPenOverlay />);

    // 1. 通常ドラッグ：node 0 の handleOut を下へ回すと反対側 handleIn も上へ対称連動
    const hOut = view.container.querySelector(
      '[data-pen-part="handleOut"][data-node="0"]',
    ) as HTMLButtonElement;
    fireEvent.pointerDown(hOut, { pointerId: 1, button: 0, clientX: 120, clientY: 100 });
    fireEvent.pointerMove(hOut, { pointerId: 1, clientX: 100, clientY: 130 });
    fireEvent.pointerUp(hOut, { pointerId: 1, button: 0, clientX: 100, clientY: 130 });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step'),
      ).toBe(true),
    );
    const smoothStep = sentSteps().find(
      (s) => s.type === 'updateShapeLayer' && s.commitMode === 'step',
    );
    const smoothNode0 =
      smoothStep?.type === 'updateShapeLayer'
        ? (
            (smoothStep.params as Record<string, unknown>).shape as {
              path: {
                subpaths: {
                  nodes: { handleIn: [number, number]; handleOut: [number, number] }[];
                }[];
              };
            }
          ).path.subpaths[0]?.nodes[0]
        : null;
    expect(smoothNode0?.handleOut).toEqual([0, 30]);
    expect(smoothNode0?.handleIn).toEqual([0, -20]);

    // 2. ⌥ ドラッグ：反対側 handleIn は元の [-20, 0] を維持（独立折れ角 cusp）
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(hOut, { pointerId: 2, button: 0, clientX: 120, clientY: 100 });
    fireEvent.pointerMove(hOut, { pointerId: 2, clientX: 100, clientY: 140, altKey: true });
    fireEvent.pointerUp(hOut, {
      pointerId: 2,
      button: 0,
      clientX: 100,
      clientY: 140,
      altKey: true,
    });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step'),
      ).toBe(true),
    );
    const cuspStep = sentSteps().find(
      (s) => s.type === 'updateShapeLayer' && s.commitMode === 'step',
    );
    const cuspNode0 =
      cuspStep?.type === 'updateShapeLayer'
        ? (
            (cuspStep.params as Record<string, unknown>).shape as {
              path: {
                subpaths: {
                  nodes: { handleIn: [number, number]; handleOut: [number, number] }[];
                }[];
              };
            }
          ).path.subpaths[0]?.nodes[0]
        : null;
    expect(cuspNode0?.handleOut).toEqual([0, 40]);
    expect(cuspNode0?.handleIn).toEqual([-20, 0]);

    // 3. Escape + 同一ティック pointerup は cancelPreview のみで commit しない
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(hOut, { pointerId: 3, button: 0, clientX: 120, clientY: 100 });
    fireEvent.pointerMove(hOut, { pointerId: 3, clientX: 145, clientY: 145 });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'preview'),
      ).toBe(true),
    );
    act(() => {
      expect(fireKey('Escape')).toBe(true);
    });
    fireEvent.pointerUp(hOut, { pointerId: 3, button: 0, clientX: 145, clientY: 145 });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'cancelPreview')).toBe(true));
    expect(sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step')).toBe(
      false,
    );

    // 4. startPenNewSubpathOnLayer → 2 点追加して Enter 確定でサブパスが 2 本に増える
    vi.mocked(stepEdit).mockClear();
    view.unmount();
    const canvasView = render(<EditorCanvas />);
    const host = canvasView.container.querySelector('[data-cursor]') as HTMLElement;
    const canvas = canvasView.container.querySelector('canvas') as HTMLCanvasElement;
    setIdentityViewport(host);
    act(() => {
      expect(startPenNewSubpathOnLayer(pathLayer.id)).toBe(true);
    });
    fireEvent.pointerDown(canvas, { pointerId: 4, button: 0, clientX: 150, clientY: 200 });
    fireEvent.pointerUp(canvas, { pointerId: 4, button: 0, clientX: 150, clientY: 200 });
    fireEvent.pointerDown(canvas, { pointerId: 5, button: 0, clientX: 250, clientY: 200 });
    fireEvent.pointerUp(canvas, { pointerId: 5, button: 0, clientX: 250, clientY: 200 });
    act(() => {
      expect(fireKey('Enter')).toBe(true);
    });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step'),
      ).toBe(true),
    );
    const subStep = sentSteps().find(
      (s) => s.type === 'updateShapeLayer' && s.commitMode === 'step',
    );
    const subCount =
      subStep?.type === 'updateShapeLayer'
        ? (
            (subStep.params as Record<string, unknown>).shape as {
              path: { subpaths: unknown[] };
            }
          ).path.subpaths.length
        : 0;
    expect(subCount).toBe(2);
  });

  it('ベクターペン（P）の ⌫ 優先順位：アンカー点のみ削除しレイヤー削除へ誤爆しない・2 点未満ガード・右パネルフォーカス時はレイヤー削除', async () => {
    const threeNodeParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [50, 0], handleIn: null, handleOut: null },
                { anchor: [100, 0], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: {
        color: [255, 255, 255, 255],
        width: 2,
        align: 'center',
        cap: 'round',
        join: 'round',
        miterLimit: 4,
        dash: [],
        dashOffset: 0,
      },
    });
    const twoNodeParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [50, 0], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: null,
    });
    const layer3 = makeShapeLayer(11, 21);
    const layer2 = makeShapeLayer(12, 22);
    await openWith(
      [layer3, layer2],
      [makeShapeNode(21, threeNodeParams), makeShapeNode(22, twoNodeParams)],
    );

    act(() => {
      useEditorStore.setState({ panel: 'ops' });
      useImageStore.setState({ rightTab: 'layers' });
      selectLayer(layer3.id);
      selectTool('vectorPen');
      setPenSelection({ layerId: layer3.id, subpathIndex: 0, nodeIndex: 1 });
    });

    // 1. 3 点パスでアンカー選択中に ⌫ → updateShapeLayer(2 点) のみ、removeLayer は絶対に送らない
    act(() => {
      expect(fireKey('Backspace')).toBe(true);
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true));
    expect(sentSteps().some((s) => s.type === 'removeLayer')).toBe(false);

    // 2. 2 点パスでアンカー選択中に ⌫ → deleteAnchorMinNotice を出し、レイヤー削除も update も送らない
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectLayer(layer2.id);
      setPenSelection({ layerId: layer2.id, subpathIndex: 0, nodeIndex: 0 });
      expect(fireKey('Backspace')).toBe(true);
    });
    expect(useNoticeStore.getState().message).toBe(t.vectorShape.deleteAnchorMinNotice);
    expect(sentSteps()).toHaveLength(0);

    // 3. 右パネル（[data-editor-panel]）内にフォーカスがあるときの ⌫ は仕様どおりレイヤー削除
    const panelEl = document.createElement('div');
    panelEl.setAttribute('data-editor-panel', 'true');
    const rowBtn = document.createElement('button');
    panelEl.appendChild(rowBtn);
    document.body.appendChild(panelEl);
    act(() => {
      expect(fireKey('Backspace', {}, rowBtn)).toBe(true);
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'removeLayer')).toBe(true));
    document.body.removeChild(panelEl);
  });

  it('案 L4 図形タブ（ImageShapePane）：塗り 4 種・inline ColorPicker・破線 no-op ガード・パス設定・比較ホールド無効化', async () => {
    const pathParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [100, 50], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'solid', color: [255, 100, 50, 255] },
      stroke: {
        color: [255, 255, 255, 255],
        width: 3,
        align: 'center',
        cap: 'butt',
        join: 'miter',
        miterLimit: 4,
        dash: [],
        dashOffset: 0,
      },
    });
    const pathLayer = makeShapeLayer(11, 21);
    await openWith([pathLayer], [makeShapeNode(21, pathParams)]);

    const view = render(<ImageShapePane layer={pathLayer} />);

    // 1. 破線欄を無変更で blur しても余分なステップを送らない
    const dashInput = screen.getByLabelText(t.vectorShape.dashPattern);
    fireEvent.focus(dashInput);
    fireEvent.blur(dashInput);
    expect(sentSteps()).toHaveLength(0);

    // 2. 破線 "8, 4" を入力して Enter → blur で dash: [8, 4] を確定送信
    fireEvent.change(dashInput, { target: { value: '8, 4' } });
    fireEvent.blur(dashInput);
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true));
    const dashStep = sentSteps().find((s) => s.type === 'updateShapeLayer');
    expect(
      dashStep?.type === 'updateShapeLayer' &&
        ((dashStep.params as Record<string, unknown>).stroke as { dash: number[] })?.dash,
    ).toEqual([8, 4]);

    // 3. 塗り種別を線形グラデへ切替（<select> C3）
    vi.mocked(stepEdit).mockClear();
    fireEvent.change(screen.getByLabelText(t.vectorShape.fillLabel), {
      target: { value: 'linearGradient' },
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true));

    // 4. 塗り規則を偶奇（evenOdd）へ切替
    vi.mocked(stepEdit).mockClear();
    fireEvent.click(screen.getByRole('button', { name: t.vectorShape.fillRules.evenOdd }));
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true));

    // 5. 比較ホールド（disabled=true）時は fieldset disabled で遮断
    view.rerender(<ImageShapePane layer={pathLayer} disabled />);
    expect(view.container.querySelector('fieldset')?.disabled).toBe(true);
  });

  it('案 L4 効果タブ（ImageEffectsPane）：4 効果個別 Switch・スライダー preview → step・Escape ロールバック・無効ノード案内・すべて外す', async () => {
    const fxParams = parseLayerEffectsParams({
      stroke: { ...DEFAULT_STROKE_EFFECT, enabled: true, width: 4 },
      dropShadow: { ...DEFAULT_DROP_SHADOW_EFFECT, enabled: false },
    });
    const fxLayer = makeLayer(11, {
      kind: 'pixel',
      effectsNode: 31,
      effectsEnabled: false,
      effectsPad: null,
    });
    await openWith([fxLayer], [makeEffectsNode(31, fxParams, false)]);

    const view = render(<ImageEffectsPane layer={fxLayer} />);
    // 1. 操作タブで無効になっている案内が表示される
    expect(screen.getByText(t.effects.disabledNodeNote)).toBeTruthy();

    // 2. ドロップシャドウ Switch を ON → setLayerEffects(step)
    const dsSwitch = screen.getByRole('switch', {
      name: t.effects.toggleEffectLabel(t.effects.dropShadow),
    });
    fireEvent.click(dsSwitch);
    await waitFor(() =>
      expect(sentSteps().some((s) => s.type === 'setLayerEffects' && s.commitMode === 'step')).toBe(
        true,
      ),
    );

    // 3. 境界線幅スライダードラッグ → preview → Escape で cancelPreview（step 誤確定なし）
    vi.mocked(stepEdit).mockClear();
    const widthSlider = screen.getByRole('slider', {
      name: `${t.effects.stroke} ${t.effects.width}`,
    });
    fireEvent.pointerDown(widthSlider, { pointerId: 1, button: 0 });
    fireEvent.change(widthSlider, { target: { value: '12' } });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'setLayerEffects' && s.commitMode === 'preview'),
      ).toBe(true),
    );
    act(() => {
      expect(fireKey('Escape')).toBe(true);
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'cancelPreview')).toBe(true));

    // 4. 境界線色スウォッチクリック → inline ColorPicker 開く
    const strokeSwatch = screen.getByRole('button', {
      name: t.effects.colorLabel(t.effects.stroke, '#FFFFFF'),
    });
    fireEvent.click(strokeSwatch);
    expect(view.container.querySelector('[data-sheet]')).toBeTruthy();

    // 5. ［効果をすべて外す］→ removeLayerEffects
    vi.mocked(stepEdit).mockClear();
    fireEvent.click(screen.getByRole('button', { name: t.effects.removeAllBtn }));
    await waitFor(() =>
      expect(sentSteps()).toContainEqual({ type: 'removeLayerEffects', layer: fxLayer.id }),
    );

    // 6. disabled=true 時は fieldset disabled
    view.rerender(<ImageEffectsPane layer={fxLayer} disabled />);
    expect(view.container.querySelector('fieldset')?.disabled).toBe(true);
  });

  it('M27-2 ImageEffectsPane：マスク切り抜きシルエット効果の 1 クリック自動化・状態表示・ガード', async () => {
    // 1. Case A: 適格なマスク付きレイヤー → ボタン表示・押下で wrapMaskedLayerForEffects 送出 → 新規分離グループ選択＆効果タブ維持
    const maskedLayer = makeLayer(15, {
      kind: 'pixel',
      name: '切り抜き',
      hasMask: true,
      maskNode: 40,
      effectsNode: null,
    });
    const wrappedGroup = makeLayer(50, {
      kind: 'isolatedGroup',
      name: '切り抜き（効果）',
      parent: null,
      chain: { type: 'root' },
      indexInChain: 0,
      hasMask: false,
      effectsNode: null,
    });
    const wrappedChild = makeLayer(15, {
      kind: 'pixel',
      name: '切り抜き',
      parent: 50,
      chain: { type: 'group', node: 50 },
      indexInChain: 0,
      hasMask: true,
      maskNode: 40,
      effectsNode: null,
    });
    await openWith([maskedLayer]);
    vi.mocked(stepEdit).mockImplementationOnce(async (_session, steps) => {
      expect(steps).toEqual([{ type: 'wrapMaskedLayerForEffects', layer: 15 }]);
      return {
        status: makeStatus({ rev: 2, head: 2, dirty: true, canUndo: true }),
        doc: { base: 1, order: [], nodes: [], outputs: [] },
        created: [50],
        rejected: null,
        notices: [],
        view: {
          type: 'shown',
          view: makeView(makeTree([wrappedGroup, wrappedChild]), { rev: 2 }),
        },
        selection: null,
      };
    });

    const view = render(<ImageEffectsPane layer={maskedLayer} />);
    const wrapBtn = screen.getByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn });
    expect(wrapBtn).toBeTruthy();
    expect(screen.getByText(t.effects.maskedSilhouetteHint)).toBeTruthy();
    expect(screen.getByText(t.effects.maskedSilhouetteCaveat)).toBeTruthy();
    expect(isDocStep({ type: 'wrapMaskedLayerForEffects', layer: 15 })).toBe(true);

    fireEvent.click(wrapBtn);
    await waitFor(() => {
      expect(useImageStore.getState().selectedLayerId).toBe(50);
      expect(useImageStore.getState().floatingEditor).toEqual({ layerId: 50, tab: 'effects' });
    });

    // 2. Case B: 単一マスク子を包む分離グループ → 効果なし / 有効 / 無効の 3 状態で適切な案内ノート
    view.rerender(<ImageEffectsPane layer={wrappedGroup} />);
    expect(screen.queryByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn })).toBeNull();
    expect(screen.getByText(t.effects.maskedSilhouetteGroupReadyNote)).toBeTruthy();

    view.rerender(
      <ImageEffectsPane layer={{ ...wrappedGroup, effectsNode: 70, effectsEnabled: true }} />,
    );
    expect(screen.getByText(t.effects.maskedSilhouetteActiveNote)).toBeTruthy();

    view.rerender(
      <ImageEffectsPane layer={{ ...wrappedGroup, effectsNode: 70, effectsEnabled: false }} />,
    );
    expect(screen.getByText(t.effects.maskedSilhouetteGroupDisabledNote)).toBeTruthy();

    // グループ自身にもマスクがある場合は Case B ではない
    view.rerender(<ImageEffectsPane layer={{ ...wrappedGroup, hasMask: true }} />);
    expect(view.container.querySelector('[data-silhouette-fx-state]')).toBeNull();

    // 3. すでに分離グループの単独子であるマスク付きレイヤー → ボタンなし・Case B ノートなし
    view.rerender(<ImageEffectsPane layer={wrappedChild} />);
    expect(screen.queryByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn })).toBeNull();
    expect(screen.queryByText(t.effects.maskedSilhouetteActiveNote)).toBeNull();

    // 4. マスクなしレイヤー → ボタンも案内もなし
    const unmasked = makeLayer(16, { kind: 'pixel', hasMask: false });
    await openWith([unmasked]);
    view.rerender(<ImageEffectsPane layer={unmasked} />);
    expect(screen.queryByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn })).toBeNull();
    expect(screen.queryByText(t.effects.maskedSilhouetteActiveNote)).toBeNull();
    expect(view.container.querySelector('[data-silhouette-fx-state]')).toBeNull();

    // 5. Case C: clipped / clippedBase / maskReadsPrevPixels なマスク付きレイヤー → ボタンなし・理由ノート表示
    const clippedMasked = makeLayer(17, {
      kind: 'pixel',
      hasMask: true,
      clipped: true,
      chain: { type: 'clip', node: 16 },
      parent: 16,
    });
    const baseMasked = makeLayer(16, {
      kind: 'pixel',
      hasMask: true,
      clippedBase: true,
    });
    const prevPixelMasked = makeLayer(18, {
      kind: 'pixel',
      hasMask: true,
      maskReadsPrevPixels: true,
    });
    await openWith([baseMasked, clippedMasked, prevPixelMasked]);
    view.rerender(<ImageEffectsPane layer={clippedMasked} />);
    expect(screen.queryByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn })).toBeNull();
    expect(screen.getByText(t.effects.maskedSilhouetteIneligible.clipped)).toBeTruthy();

    view.rerender(<ImageEffectsPane layer={baseMasked} />);
    expect(screen.queryByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn })).toBeNull();
    expect(screen.getByText(t.effects.maskedSilhouetteIneligible.clippedBase)).toBeTruthy();

    view.rerender(<ImageEffectsPane layer={prevPixelMasked} />);
    expect(screen.queryByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn })).toBeNull();
    expect(screen.getByText(t.effects.maskedSilhouetteIneligible.maskReadsPrevPixels)).toBeTruthy();

    // 6. 兄弟が 2 つ以上ある分離グループ内のマスク付きレイヤー → 適格（ボタンあり）
    const outerIso = makeLayer(60, { kind: 'isolatedGroup' });
    const sibA = makeLayer(61, {
      kind: 'pixel',
      hasMask: true,
      parent: 60,
      chain: { type: 'group', node: 60 },
      indexInChain: 0,
    });
    const sibB = makeLayer(62, {
      kind: 'pixel',
      hasMask: false,
      parent: 60,
      chain: { type: 'group', node: 60 },
      indexInChain: 1,
    });
    await openWith([outerIso, sibA, sibB]);
    view.rerender(<ImageEffectsPane layer={sibA} />);
    expect(screen.getByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn })).toBeTruthy();

    // 7. active な効果プレビュー中にラップすると cancelPreview が送られ、連打を抑止し、reject 時は openFloatingOnCreated を漏らさない
    const retryLayer = makeLayer(71, { kind: 'pixel', hasMask: true, effectsNode: 72 });
    const retryFxNode = makeEffectsNode(
      72,
      parseLayerEffectsParams({ stroke: { ...DEFAULT_STROKE_EFFECT, enabled: true, width: 3 } }),
      true,
    );
    await openWith([retryLayer], [retryFxNode]);
    view.rerender(<ImageEffectsPane layer={retryLayer} />);
    vi.mocked(stepEdit).mockClear();
    let releaseWrap!: () => void;
    const wrapGate = new Promise<void>((resolve) => {
      releaseWrap = resolve;
    });
    vi.mocked(stepEdit).mockImplementation(async (_session, steps) => {
      if (steps.some((s) => s.type === 'wrapMaskedLayerForEffects')) {
        await wrapGate;
        return {
          status: makeStatus({ rev: 2, head: 2 }),
          doc: { base: 1, order: [], nodes: [], outputs: [] },
          created: [],
          rejected: { index: 0, problem: { code: 'Invalid', message: '拒否テスト', issues: [] } },
          notices: [],
          view: { type: 'shown', view: makeView(makeTree([retryLayer]), { rev: 2 }) },
          selection: null,
        };
      }
      if (steps.some((s) => s.type === 'addPixelLayer')) {
        const added = makeLayer(88, { kind: 'pixel', hasMask: false });
        return {
          status: makeStatus({ rev: 3, head: 3, dirty: true, canUndo: true }),
          doc: { base: 1, order: [], nodes: [], outputs: [] },
          created: [88],
          rejected: null,
          notices: [],
          view: { type: 'shown', view: makeView(makeTree([retryLayer, added]), { rev: 3 }) },
          selection: null,
        };
      }
      return {
        status: makeStatus({ rev: 1, head: 1 }),
        doc: { base: 1, order: [], nodes: [], outputs: [] },
        created: [],
        rejected: null,
        notices: [],
        view: { type: 'shown', view: makeView(makeTree([retryLayer])) },
        selection: null,
      };
    });

    previewLayerEffects(
      retryLayer.id,
      parseLayerEffectsParams({ stroke: { ...DEFAULT_STROKE_EFFECT, enabled: true, width: 8 } }),
    );
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'setLayerEffects' && s.commitMode === 'preview'),
      ).toBe(true),
    );
    const retryBtn = screen.getByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn });
    fireEvent.click(retryBtn);
    fireEvent.click(retryBtn);
    await waitFor(() =>
      expect(sentSteps().filter((s) => s.type === 'wrapMaskedLayerForEffects')).toHaveLength(1),
    );
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'cancelPreview')).toBe(true));
    releaseWrap();
    await waitFor(() => expect(useNoticeStore.getState().message).toBe('拒否テスト'));

    // 後続の無関係な新規画素レイヤー追加で 'effects' タブが誤って乗っ取られないこと
    act(() => {
      useImageStore.setState({ floatingEditor: null });
    });
    const imgCtx = useEditorStore.getState();
    expect(imgCtx.phase).toBe('open');
    await act(async () => {
      const mod = await import('./imageStore');
      mod.addPixelLayer();
    });
    await waitFor(() => expect(useImageStore.getState().selectedLayerId).toBe(88));
    expect(useImageStore.getState().floatingEditor).toBeNull();

    // 8. 先行 req #1（commitTextEdit 等）の created / superseded が、キュー待ち req #2（wrapMaskedLayerForEffects）の
    //    wrapInFlight や 'effects' タブ遷移を奪ったり消去したりしないこと
    const maskedText = makeLayer(90, {
      kind: 'text',
      name: '見出し',
      hasMask: true,
      maskNode: 91,
      textNode: 92,
      textOrigin: [0, 0],
    });
    const textNode: EditNodeDto = {
      id: 92,
      op: 'text.render',
      v: 1,
      enabled: true,
      inputs: [],
      log: null,
      params: {
        text: 'Hello',
        faceIndex: 0,
        fallbackFaceIndices: [],
        fontSize: 24,
        writingMode: 'horizontal',
        layout: 'point',
        boxExtent: null,
        align: 'start',
        lineHeight: 1.2,
        letterSpacing: 0,
        underline: false,
        strikethrough: false,
        variations: [],
        fill: { kind: 'solid', color: [255, 255, 255, 255] },
        stroke: null,
      },
    };
    const wrappedTextGroup = makeLayer(95, {
      kind: 'isolatedGroup',
      name: '見出し（効果）',
      parent: null,
      chain: { type: 'root' },
      indexInChain: 0,
    });
    const wrappedTextChild = makeLayer(90, {
      kind: 'text',
      name: '見出し',
      parent: 95,
      chain: { type: 'group', node: 95 },
      indexInChain: 0,
      hasMask: true,
      maskNode: 91,
      textNode: 92,
      textOrigin: [0, 0],
    });
    await openWith([maskedText], [textNode]);
    const newTextParams = {
      text: 'New',
      faceIndex: 0,
      fallbackFaceIndices: [],
      fontSize: 24,
      writingMode: 'horizontal' as const,
      layout: 'point' as const,
      boxExtent: null,
      align: 'start' as const,
      lineHeight: 1.2,
      letterSpacing: 0,
      underline: false,
      strikethrough: false,
      variations: [],
      fill: {
        kind: 'solid' as const,
        color: [255, 255, 255, 255] as [number, number, number, number],
      },
      stroke: null,
    };
    act(() => {
      useImageStore.setState({
        floatingEditor: { layerId: 90, tab: 'effects' },
        textEdit: {
          isNew: true,
          layerId: null,
          anchor: { x: 10, y: 10 },
          insertTarget: { type: 'root' },
          insertAt: null,
          params: newTextParams,
          fontItemIds: [1],
          fontSlots: [1],
          fontChanged: false,
          initialParams: { ...newTextParams, text: '' },
          initialFontItemIds: [1],
          initialFontSlots: [1],
          boxDragSnapshot: null,
        },
      });
    });
    vi.mocked(stepEdit).mockClear();
    let releaseReq1!: () => void;
    const req1Gate = new Promise<void>((resolve) => {
      releaseReq1 = resolve;
    });
    vi.mocked(stepEdit).mockImplementation(async (_session, steps) => {
      if (steps.some((s) => s.type === 'addTextLayer')) {
        await req1Gate;
        const addedText = makeLayer(93, {
          kind: 'text',
          name: 'New',
          textNode: 94,
          textOrigin: [0, 0],
        });
        return {
          status: makeStatus({ rev: 2, head: 2, dirty: true, canUndo: true }),
          doc: { base: 1, order: [], nodes: [], outputs: [] },
          created: [93],
          rejected: null,
          notices: [],
          view: { type: 'shown', view: makeView(makeTree([maskedText, addedText]), { rev: 2 }) },
          selection: null,
        };
      }
      if (steps.some((s) => s.type === 'wrapMaskedLayerForEffects')) {
        return {
          status: makeStatus({ rev: 3, head: 3, dirty: true, canUndo: true }),
          doc: { base: 1, order: [], nodes: [], outputs: [] },
          created: [95],
          rejected: null,
          notices: [],
          view: {
            type: 'shown',
            view: makeView(makeTree([wrappedTextGroup, wrappedTextChild]), { rev: 3 }),
          },
          selection: null,
        };
      }
      return {
        status: makeStatus({ rev: 1, head: 1 }),
        doc: { base: 1, order: [], nodes: [], outputs: [] },
        created: [],
        rejected: null,
        notices: [],
        view: { type: 'shown', view: makeView(makeTree([maskedText])) },
        selection: null,
      };
    });

    view.rerender(<ImageEffectsPane layer={maskedText} />);
    const wrapTextBtn = screen.getByRole('button', { name: t.effects.wrapMaskedSilhouetteBtn });
    fireEvent.click(wrapTextBtn);
    // req #1 実行中でも req #2 は二重送信されない
    fireEvent.click(wrapTextBtn);
    releaseReq1();
    await waitFor(() => {
      expect(useImageStore.getState().selectedLayerId).toBe(95);
      expect(useImageStore.getState().floatingEditor).toEqual({ layerId: 95, tab: 'effects' });
    });
    expect(sentSteps().filter((s) => s.type === 'wrapMaskedLayerForEffects')).toHaveLength(1);
  });

  it('ImageLayersPanel：fx バッジ（有効／無効薄表示）・.addBar ［fx］ボタン対応／非対応・調整は［調整｜マスク］厳守・図形サムネクリックで図形タブ', async () => {
    const shapeParams = parseShapeRenderParams({
      shape: { kind: 'rect', width: 100, height: 80 },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: null,
    });
    const shapeLayer = makeShapeLayer(11, 21, {
      name: '角丸枠',
      effectsNode: 31,
      effectsEnabled: false,
    });
    const pixelLayer = makeLayer(12, {
      kind: 'pixel',
      name: '画素',
      effectsNode: 32,
      effectsEnabled: true,
    });
    const adjLayer = makeLayer(13, {
      kind: 'adjustment',
      name: '露出',
      opNode: 41,
      opName: 'tone.exposure',
      hasMask: true,
      maskNode: 42,
    });
    const ptGroup = makeLayer(14, { kind: 'passThroughGroup', name: '通過グループ' });
    const adjNode: EditNodeDto = {
      id: 41,
      op: 'tone.exposure',
      v: 1,
      enabled: true,
      inputs: [],
      params: { stops: 0.2 },
      log: null,
    };

    await openWith(
      [shapeLayer, pixelLayer, adjLayer, ptGroup],
      [
        makeShapeNode(21, shapeParams),
        makeEffectsNode(31, parseLayerEffectsParams({}), false),
        makeEffectsNode(32, parseLayerEffectsParams({ stroke: DEFAULT_STROKE_EFFECT }), true),
        adjNode,
      ],
    );

    act(() => {
      useEditorStore.setState({ panel: 'ops' });
      useImageStore.setState({ rightTab: 'layers' });
      selectLayer(shapeLayer.id);
    });
    const view = render(<ImageLayersPanel />);

    // 1. 無効効果ノード持ちの図形レイヤーには薄表示（data-dimmed="true"）の fx バッジ、有効画素レイヤーは通常 fx バッジ
    const shapeFx = screen.getByRole('button', { name: t.text.fxBadgeLabel('角丸枠') });
    expect(shapeFx.dataset.dimmed).toBe('true');
    const pixelFx = screen.getByRole('button', { name: t.text.fxBadgeLabel('画素') });
    expect(pixelFx.dataset.dimmed).toBeUndefined();

    // 2. fx バッジクリックで L4 効果タブが開く／再クリックで閉じる
    fireEvent.click(shapeFx);
    expect(useImageStore.getState().floatingEditor).toEqual({
      layerId: shapeLayer.id,
      tab: 'effects',
    });
    fireEvent.click(shapeFx);
    expect(useImageStore.getState().floatingEditor).toBeNull();

    // 3. .addBar の［fx］ボタン：対応レイヤー（pixel）なら効果タブを開き、調整／通過／背景なら非対応トースト
    const addFxBtn = view.container.querySelector('[data-add-fx-btn="true"]') as HTMLButtonElement;
    expect(addFxBtn).toBeTruthy();

    act(() => selectLayer(pixelLayer.id));
    fireEvent.click(addFxBtn);
    expect(useImageStore.getState().floatingEditor).toEqual({
      layerId: pixelLayer.id,
      tab: 'effects',
    });

    act(() => selectLayer(adjLayer.id, { openAdjust: false }));
    fireEvent.click(addFxBtn);
    expect(useNoticeStore.getState().message).toBe(t.text.effectsUnsupportedNotice);

    useNoticeStore.getState().clear();
    act(() => selectLayer(ptGroup.id));
    fireEvent.click(addFxBtn);
    expect(useNoticeStore.getState().message).toBe(t.text.effectsUnsupportedNotice);

    useNoticeStore.getState().clear();
    act(() => selectLayer(null));
    fireEvent.click(addFxBtn);
    expect(useNoticeStore.getState().message).toBe(t.text.effectsUnsupportedNotice);

    // 4. 疎結合 LayerEditorBody：図形レイヤーは［図形｜効果｜マスク］、調整レイヤーは［調整｜マスク］厳守
    view.unmount();
    const shapeBody = render(
      <LayerEditorBody layer={shapeLayer} tab="shape" onSelectTab={() => undefined} />,
    );
    expect(
      within(shapeBody.container)
        .getAllByRole('tab')
        .map((el) => el.textContent),
    ).toEqual([t.text.tabs.shape, t.text.tabs.effects, t.selection.tabMask]);
    shapeBody.unmount();

    act(() => openFloatingEditor(adjLayer.id, 'adjust'));
    const adjFloat = render(<ImageFloatingEditor />);
    expect(
      within(adjFloat.container)
        .getAllByRole('tab')
        .map((el) => el.textContent),
    ).toEqual([t.selection.tabAdjust, t.selection.tabMask]);
    adjFloat.unmount();
  });

  it('effectsPad 除外・本体スナップ外接枠（通常レイヤー＆ClippedBase で ShapeOverlay／VectorPenOverlay／TransformOverlay が 0px 一致）', async () => {
    const rectParams = parseShapeRenderParams({
      shape: { kind: 'rect', width: 200, height: 120 },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: {
        color: [0, 0, 0, 255],
        width: 8,
        align: 'center',
        cap: 'butt',
        join: 'miter',
        miterLimit: 4,
        dash: [],
        dashOffset: 0,
      },
    });
    // 通常レイヤー：本体左上 (100, 120)、shapeOrigin [-4, -4] → raster (96, 116)、effectsPad [20, 30, 24, 34] → blend.offset = (76, 86)
    const normalShape = makeShapeLayer(11, 21, {
      offset: { x: 76, y: 86 },
      width: 208 + 20 + 24,
      height: 128 + 30 + 34,
      shapeOrigin: [-4, -4],
      effectsNode: 31,
      effectsEnabled: true,
      effectsPad: [20, 30, 24, 34],
      clippedBase: false,
    });
    // ClippedBase：offset はすでに本体基準 l0_place.offset (96, 116)、effectsPad は二重加算しない
    const clippedShape = makeShapeLayer(12, 22, {
      offset: { x: 96, y: 116 },
      width: 208,
      height: 128,
      shapeOrigin: [-4, -4],
      effectsNode: 32,
      effectsEnabled: true,
      effectsPad: [20, 30, 24, 34],
      clippedBase: true,
    });
    const tree = makeTree([normalShape, clippedShape]);
    expect(shapeCanvasAnchor(tree, normalShape)).toEqual({ x: 100, y: 120 });
    expect(shapeCanvasAnchor(tree, clippedShape)).toEqual({ x: 100, y: 120 });

    await openWith(
      [normalShape, clippedShape],
      [makeShapeNode(21, rectParams), makeShapeNode(22, rectParams)],
    );

    // ShapeOverlay の nw ハンドル位置が (100, 120) に一致
    act(() => {
      selectLayer(normalShape.id);
      selectTool('shapeRect');
    });
    const shapeView = render(<ShapeOverlay />);
    const shapeOv = shapeView.container.querySelector('[data-shape-overlay="true"]') as HTMLElement;
    setIdentityViewport(shapeOv);
    shapeView.rerender(<ShapeOverlay />);
    const nw = shapeView.container.querySelector('[data-shape-handle="nw"]') as HTMLElement;
    expect(nw.style.left).toBe('100px');
    expect(nw.style.top).toBe('120px');
    shapeView.unmount();

    // TransformOverlay（V）の枠も effectsPad [20, 30, 24, 34] を除いた本体 (96, 116, 208×128) に一致
    act(() => selectTool('move'));
    const trView = render(<TransformOverlay />);
    const trBox = trView.container.querySelector('[data-handle="move"]') as HTMLElement;
    expect(trBox.style.left).toBe('96px');
    expect(trBox.style.top).toBe('116px');
    expect(trBox.style.width).toBe('208px');
    expect(trBox.style.height).toBe('128px');
    trView.unmount();
  });

  it('狭窓 960×600：下部カプセル詳細ポップオーバー bottom 基準 maxHeight クランプ・入れ子 Escape・--editor-capsule-dodge-bottom 同期', async () => {
    const origW = window.innerWidth;
    const origH = window.innerHeight;
    Object.defineProperty(window, 'innerWidth', { value: 960, configurable: true });
    Object.defineProperty(window, 'innerHeight', { value: 600, configurable: true });

    try {
      const layer = makeShapeLayer(11, 21);
      const starParams = parseShapeRenderParams({
        shape: {
          kind: 'star',
          width: 160,
          height: 160,
          points: 5,
          innerRatio: 0.45,
          rotationDeg: 0,
        },
        fill: {
          kind: 'linearGradient',
          start: [0, 0],
          end: [1, 1],
          stops: [
            { offset: 0, color: [255, 255, 255, 255] },
            { offset: 1, color: [255, 120, 60, 255] },
          ],
        },
        stroke: {
          color: [255, 255, 255, 255],
          width: 2,
          align: 'center',
          cap: 'butt',
          join: 'miter',
          miterLimit: 4,
          dash: [],
          dashOffset: 0,
        },
      });
      await openWith([layer], [makeShapeNode(21, starParams)], { selection: makeSelection() });
      act(() => {
        selectLayer(layer.id);
        selectTool('shapeStar');
      });

      const view = render(
        <div data-editor-stage="">
          <ToolSettings />
        </div>,
      );
      const stageEl = view.container.querySelector('[data-editor-stage]') as HTMLElement;
      const capEl = stageEl.firstElementChild as HTMLElement;
      vi.spyOn(stageEl, 'getBoundingClientRect').mockReturnValue({
        left: 0,
        top: 0,
        right: 960,
        bottom: 560,
        width: 960,
        height: 560,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      } as DOMRect);
      vi.spyOn(capEl, 'getBoundingClientRect').mockReturnValue({
        left: 200,
        top: 484,
        right: 760,
        bottom: 584,
        width: 560,
        height: 100,
        x: 200,
        y: 484,
        toJSON: () => ({}),
      } as DOMRect);
      act(() => {
        window.dispatchEvent(new Event('resize'));
      });
      // .stage 基準（--capsule-dodge-bottom）と viewport 基準（--editor-capsule-dodge-bottom）を分離同期する（M1）
      expect(stageEl.style.getPropertyValue('--capsule-dodge-bottom')).toBe('84px');
      const dodgeVar = document.documentElement.style.getPropertyValue(
        '--editor-capsule-dodge-bottom',
      );
      expect(dodgeVar).toBe('124px');

      // 詳細ボタンの rect を 960×600 の画面下端付近に配置してポップオーバーを開く
      const detailBtn = screen.getByRole('button', { name: t.vectorShape.detailButton });
      vi.spyOn(detailBtn, 'getBoundingClientRect').mockReturnValue({
        left: 420,
        top: 540,
        right: 492,
        bottom: 572,
        width: 72,
        height: 32,
        x: 420,
        y: 540,
        toJSON: () => ({}),
      } as DOMRect);

      fireEvent.click(detailBtn);
      const pop = document.querySelector('[data-popover="true"]') as HTMLElement;
      expect(pop).toBeTruthy();
      const bottomPx = Number.parseFloat(pop.style.bottom);
      const maxHPx = Number.parseFloat(pop.style.maxHeight);
      expect(bottomPx).toBeGreaterThanOrEqual(60);
      expect(bottomPx + maxHPx).toBeLessThanOrEqual(600 - 8);

      // ポップオーバー内でグラデ始点 ColorPicker（data-sheet）を開く → 1 回目 Escape は ColorPicker のみ閉じ、2 回目 Escape でポップオーバーが閉じる
      const startSwatch = within(pop).getByRole('button', {
        name: new RegExp(`^${t.text.gradientStart}`),
      });
      fireEvent.click(startSwatch);
      expect(pop.querySelector('[data-sheet]')).toBeTruthy();

      fireEvent.keyDown(window, { key: 'Escape' });
      expect(pop.querySelector('[data-sheet]')).toBeNull();
      expect(document.querySelector('[data-popover="true"]')).toBeTruthy();

      fireEvent.keyDown(window, { key: 'Escape' });
      expect(document.querySelector('[data-popover="true"]')).toBeNull();

      // アンマウントで --editor-capsule-dodge-bottom がクリーンアップされる
      view.unmount();
      expect(document.documentElement.style.getPropertyValue('--editor-capsule-dodge-bottom')).toBe(
        '',
      );
    } finally {
      Object.defineProperty(window, 'innerWidth', { value: origW, configurable: true });
      Object.defineProperty(window, 'innerHeight', { value: origH, configurable: true });
    }
  });

  it('非同期パイプライン不変条件：isDocStep・finishingRetouch 保留 FIFO の shapePreview／effectsPreview gateId 伝搬・同一レイヤー保護', async () => {
    // 1. isDocStep 契約
    const baseShape = buildDefaultShapeParams({ kind: 'rect', width: 100, height: 80 });
    expect(
      isDocStep({
        type: 'updateShapeLayer',
        layer: 11,
        params: serializeShapeRenderParams(baseShape),
        commitMode: 'preview',
      }),
    ).toBe(false);
    expect(
      isDocStep({
        type: 'updateShapeLayer',
        layer: 11,
        params: serializeShapeRenderParams(baseShape),
        commitMode: 'step',
      }),
    ).toBe(true);
    expect(
      isDocStep({
        type: 'setLayerEffects',
        layer: 11,
        params: serializeLayerEffectsParams(parseLayerEffectsParams({})),
        commitMode: 'preview',
      }),
    ).toBe(false);
    expect(
      isDocStep({
        type: 'setLayerEffects',
        layer: 11,
        params: serializeLayerEffectsParams(parseLayerEffectsParams({})),
        commitMode: 'step',
      }),
    ).toBe(true);
    expect(isDocStep({ type: 'convertShapeToPath', layer: 11 })).toBe(true);
    expect(isDocStep({ type: 'removeLayerEffects', layer: 11 })).toBe(true);

    // 2. finishingRetouch 保留ゲート中に previewLayerShape → previewLayerEffects → commitLayerShape を投入しても永久 FIFO デッドロックしない
    const layer1 = makeShapeLayer(11, 21);
    const layer2 = makeShapeLayer(12, 22);
    await openWith([layer1, layer2], [makeShapeNode(21, baseShape), makeShapeNode(22, baseShape)]);

    const resolvers: (() => void)[] = [];
    const deferredTree = makeTree([layer1, layer2]);
    vi.mocked(stepEdit).mockImplementation(
      () =>
        new Promise<EditStepResultDto>((resolve) => {
          resolvers.push(() =>
            resolve({
              status: makeStatus({ rev: 2, head: 2, dirty: true, canUndo: true }),
              doc: {
                base: null,
                order: [21, 22],
                nodes: [makeShapeNode(21, baseShape), makeShapeNode(22, baseShape)],
                outputs: [
                  {
                    id: 0,
                    from: { from: 'node', id: 22 },
                    format: { type: 'keep' },
                    quantize: null,
                    expand: { type: 'one' },
                  },
                ],
              },
              created: [],
              rejected: null,
              notices: [],
              view: { type: 'shown', view: makeView(deferredTree) },
              selection: null,
            }),
          );
        }),
    );

    act(() => {
      // 背景（描画可能ターゲット）でぼかしストリーミング開始 → 先行チャンク飛行中に pointerup → finishingRetouch ゲート起動
      selectLayer(null);
      selectTool('blur');
      expect(retouchStreamStart('blur', [100 * 256, 100 * 256])).toBe(true);
      retouchStreamEnd();
      // 保留ゲート中は shapePreview・effectsPreview が直接 stepEdit へ割り込まず FIFO 保留される
      previewLayerShape(layer1.id, baseShape, null);
      previewLayerEffects(layer1.id, parseLayerEffectsParams({ stroke: DEFAULT_STROKE_EFFECT }));
    });
    expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(false);
    expect(sentSteps().some((s) => s.type === 'setLayerEffects')).toBe(false);

    // 全インフライト応答を順番に完了させ、保留 FIFO から shapePreview・effectsPreview 両方が gateId 付きで排出・解放されることを確認
    for (let i = 0; i < 16 && resolvers.length > 0; i++) {
      const fn = resolvers.shift()!;
      await act(async () => {
        fn();
        await Promise.resolve();
      });
    }
    expect(
      sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'preview'),
    ).toBe(true);
    expect(
      sentSteps().some((s) => s.type === 'setLayerEffects' && s.commitMode === 'preview'),
    ).toBe(true);
    // ゲート解放後に後続 commitLayerShape がデッドロックせず即座に送信される
    act(() => {
      commitLayerShape(layer1.id, baseShape, { x: 4, y: 0 }, 'step');
    });
    for (let i = 0; i < 8 && resolvers.length > 0; i++) {
      const fn = resolvers.shift()!;
      await act(async () => {
        fn();
        await Promise.resolve();
      });
    }
    expect(sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step')).toBe(
      true,
    );

    // 3. 同一レイヤーのハンドル編集中に openFloatingEditor(sameLayer, 'effects') を呼んでも shapeHandleDraft を破壊しない／別レイヤーへ切替時は確実に破棄する
    act(() => {
      selectLayer(layer1.id);
      setShapeHandleDraft({
        layerId: layer1.id,
        startAnchor: { x: 100, y: 120 },
        params: baseShape,
        anchorDelta: { x: 2, y: 0 },
      });
      openFloatingEditor(layer1.id, 'effects');
    });
    expect(useImageStore.getState().shapeHandleDraft?.layerId).toBe(layer1.id);
    act(() => {
      setFloatingEditorTab('shape');
    });
    expect(useImageStore.getState().floatingEditor).toEqual({
      layerId: layer1.id,
      tab: 'shape',
    });
    act(() => {
      openFloatingEditor(layer2.id, 'shape');
    });
    expect(useImageStore.getState().shapeHandleDraft).toBeNull();
  });

  it('VectorPenOverlay も effectsPad 除外で通常レイヤー＆ClippedBase のアンカー座標が 0px 一致する', async () => {
    const pathParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [10, 20], handleIn: null, handleOut: null },
                { anchor: [110, 20], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: {
        color: [255, 255, 255, 255],
        width: 4,
        align: 'center',
        cap: 'butt',
        join: 'miter',
        miterLimit: 4,
        dash: [],
        dashOffset: 0,
      },
    });
    // 本体原点 (100, 120)、shapeOrigin [8, 18] → raster (108, 138)、effectsPad [16, 20, 16, 20] → blend.offset = (92, 118)
    const normalPath = makeShapeLayer(11, 21, {
      offset: { x: 92, y: 118 },
      shapeOrigin: [8, 18],
      effectsNode: 31,
      effectsEnabled: true,
      effectsPad: [16, 20, 16, 20],
      clippedBase: false,
    });
    const clippedPath = makeShapeLayer(12, 22, {
      offset: { x: 108, y: 138 },
      shapeOrigin: [8, 18],
      effectsNode: 32,
      effectsEnabled: true,
      effectsPad: [16, 20, 16, 20],
      clippedBase: true,
    });
    await openWith(
      [normalPath, clippedPath],
      [makeShapeNode(21, pathParams), makeShapeNode(22, pathParams)],
    );

    act(() => {
      selectLayer(normalPath.id);
      selectTool('vectorPen');
    });
    const view = render(<VectorPenOverlay />);
    const ov = view.container.querySelector('[data-pen-overlay="true"]') as HTMLElement;
    setIdentityViewport(ov);
    view.rerender(<VectorPenOverlay />);
    const a0Normal = view.container.querySelector(
      '[data-pen-part="anchor"][data-node="0"]',
    ) as HTMLElement;
    // canvas anchor = (100, 120) + local (10, 20) = (110, 140)
    expect(a0Normal.style.left).toBe('110px');
    expect(a0Normal.style.top).toBe('140px');

    act(() => selectLayer(clippedPath.id));
    view.rerender(<VectorPenOverlay />);
    const a0Clipped = view.container.querySelector(
      '[data-pen-part="anchor"][data-node="0"]',
    ) as HTMLElement;
    expect(a0Clipped.style.left).toBe('110px');
    expect(a0Clipped.style.top).toBe('140px');
  });

  it('PenDetailPopover（960×600 maxHeight・塗り規則・アンカー削除・サブパス追加・無効時自動閉鎖）＆ penCreateDraft 時の選択行非表示', async () => {
    const origW = window.innerWidth;
    const origH = window.innerHeight;
    Object.defineProperty(window, 'innerWidth', { value: 960, configurable: true });
    Object.defineProperty(window, 'innerHeight', { value: 600, configurable: true });
    try {
      const pathParams = parseShapeRenderParams({
        shape: {
          kind: 'path',
          path: {
            fillRule: 'nonZero',
            subpaths: [
              {
                closed: false,
                nodes: [
                  { anchor: [0, 0], handleIn: null, handleOut: null },
                  { anchor: [60, 0], handleIn: null, handleOut: null },
                  { anchor: [120, 40], handleIn: null, handleOut: null },
                ],
              },
            ],
          },
        },
        fill: { kind: 'none' },
        stroke: {
          color: [255, 255, 255, 255],
          width: 2,
          align: 'center',
          cap: 'round',
          join: 'round',
          miterLimit: 4,
          dash: [],
          dashOffset: 0,
        },
      });
      const pathLayer = makeShapeLayer(11, 21);
      await openWith([pathLayer], [makeShapeNode(21, pathParams)], { selection: makeSelection() });
      act(() => {
        selectLayer(pathLayer.id);
        selectTool('vectorPen');
        setPenSelection({ layerId: pathLayer.id, subpathIndex: 0, nodeIndex: 1 });
      });

      const view = render(<ToolSettings />);
      const detailBtn = screen.getByRole('button', { name: t.vectorShape.detailButton });
      vi.spyOn(detailBtn, 'getBoundingClientRect').mockReturnValue({
        left: 440,
        top: 540,
        right: 512,
        bottom: 572,
        width: 72,
        height: 32,
        x: 440,
        y: 540,
        toJSON: () => ({}),
      } as DOMRect);

      fireEvent.click(detailBtn);
      const pop = document.querySelector('[data-popover="true"]') as HTMLElement;
      expect(pop).toBeTruthy();
      expect(
        Number.parseFloat(pop.style.bottom) + Number.parseFloat(pop.style.maxHeight),
      ).toBeLessThanOrEqual(600 - 8);

      // 塗り規則切替 → updateShapeLayer
      fireEvent.click(within(pop).getByRole('button', { name: t.vectorShape.fillRules.evenOdd }));
      await waitFor(() =>
        expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true),
      );

      // アンカー削除ボタン押下 → updateShapeLayer(2 点)
      vi.mocked(stepEdit).mockClear();
      fireEvent.click(
        within(pop).getByRole('button', { name: t.withKey(t.vectorShape.deleteAnchorBtn, '⌫') }),
      );
      await waitFor(() =>
        expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true),
      );

      // 新規サブパス追加ボタン押下 → penCreateDraft 起動し、選択アクション行が隠れる
      fireEvent.click(within(pop).getByRole('button', { name: t.vectorShape.addSubpathBtn }));
      expect(useImageStore.getState().penCreateDraft?.targetLayerId).toBe(pathLayer.id);
      view.rerender(<ToolSettings />);
      expect(screen.queryByRole('button', { name: t.selection.clear })).toBeNull();
    } finally {
      Object.defineProperty(window, 'innerWidth', { value: origW, configurable: true });
      Object.defineProperty(window, 'innerHeight', { value: origH, configurable: true });
    }
  });

  it('矢印レイヤーの始終点ハンドル（p2 ⇧ 45°）＆本体移動ハンドル（anchorDelta）＆直線ツールの塗りスウォッチ無効化', async () => {
    const arrowParams = parseShapeRenderParams({
      shape: {
        kind: 'arrow',
        x1: 0,
        y1: 0,
        x2: 100,
        y2: 0,
        headLength: 20,
        headWidth: 16,
        startHead: false,
        endHead: true,
      },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: {
        color: [255, 255, 255, 255],
        width: 3,
        align: 'center',
        cap: 'round',
        join: 'round',
        miterLimit: 4,
        dash: [],
        dashOffset: 0,
      },
    });
    const arrowLayer = makeShapeLayer(11, 21, { offset: { x: 100, y: 100 }, shapeOrigin: [0, 0] });
    await openWith([arrowLayer], [makeShapeNode(21, arrowParams)]);

    act(() => {
      selectLayer(arrowLayer.id);
      selectTool('shapeArrow');
    });
    const view = render(<ShapeOverlay />);
    const ov = view.container.querySelector('[data-shape-overlay="true"]') as HTMLElement;
    setIdentityViewport(ov);
    view.rerender(<ShapeOverlay />);

    // 1. p2 を ⇧ ドラッグ → 45° 吸着
    const p2Btn = view.container.querySelector('[data-shape-handle="p2"]') as HTMLButtonElement;
    fireEvent.pointerDown(p2Btn, { pointerId: 1, button: 0, clientX: 200, clientY: 100 });
    fireEvent.pointerMove(p2Btn, { pointerId: 1, clientX: 200, clientY: 198, shiftKey: true });
    fireEvent.pointerUp(p2Btn, {
      pointerId: 1,
      button: 0,
      clientX: 200,
      clientY: 198,
      shiftKey: true,
    });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step'),
      ).toBe(true),
    );
    const p2Step = sentSteps().find(
      (s) => s.type === 'updateShapeLayer' && s.commitMode === 'step',
    );
    const p2Shape =
      p2Step?.type === 'updateShapeLayer'
        ? ((p2Step.params as Record<string, unknown>).shape as Record<string, number>)
        : null;
    expect(Math.abs((p2Shape?.x2 ?? 0) - (p2Shape?.y2 ?? 999))).toBeLessThan(0.1);

    // 2. 本体移動ドラッグ → anchorDelta: { x: 15, y: -10 } を 1 Undo で送信
    vi.mocked(stepEdit).mockClear();
    const moveLine = view.container.querySelector('[data-shape-handle="move"]') as Element;
    fireEvent.pointerDown(moveLine, { pointerId: 2, button: 0, clientX: 150, clientY: 100 });
    fireEvent.pointerMove(moveLine, { pointerId: 2, clientX: 165, clientY: 90 });
    fireEvent.pointerUp(moveLine, { pointerId: 2, button: 0, clientX: 165, clientY: 90 });
    await waitFor(() =>
      expect(
        sentSteps().some((s) => s.type === 'updateShapeLayer' && s.commitMode === 'step'),
      ).toBe(true),
    );
    const mvStep = sentSteps().find(
      (s) => s.type === 'updateShapeLayer' && s.commitMode === 'step',
    );
    expect(mvStep?.type === 'updateShapeLayer' && mvStep.anchorDelta).toEqual({ x: 15, y: -10 });
    view.unmount();

    // 3. 直線ツール（shapeLine）では下部カプセルの塗りスウォッチが無効化される
    act(() => {
      selectLayer(null);
      selectTool('shapeLine');
    });
    const cap = render(<ToolSettings />);
    const fillSwatch = screen.getByRole('button', { name: t.vectorShape.fillNoneLabel });
    expect(fillSwatch).toBeDisabled();
    cap.unmount();
  });

  it('回帰 C1：ShapeOverlay ハンドルドラッグ中に preview 応答が layer.offset を更新しても anchorDelta を二重加算（2×ジャンプ）しない', async () => {
    const rectParams = parseShapeRenderParams({
      shape: { kind: 'rect', width: 200, height: 120 },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: null,
    });
    const rectLayer = makeShapeLayer(11, 21, {
      offset: { x: 100, y: 100 },
      width: 200,
      height: 120,
    });
    await openWith([rectLayer], [makeShapeNode(21, rectParams)]);

    // preview 応答が Rust 実挙動どおり layer.offset へ anchorDelta を反映済みの view.layers を返すモック
    let rev = 10;
    vi.mocked(stepEdit).mockImplementation(async (_id, steps): Promise<EditStepResultDto> => {
      rev++;
      const upd = steps.find((s) => s.type === 'updateShapeLayer');
      const delta =
        upd?.type === 'updateShapeLayer' ? (upd.anchorDelta ?? { x: 0, y: 0 }) : { x: 0, y: 0 };
      const updatedLayer: EditLayerSummaryDto = {
        ...rectLayer,
        offset: { x: rectLayer.offset.x + delta.x, y: rectLayer.offset.y + delta.y },
      };
      const updatedTree = makeTree([updatedLayer]);
      return {
        status: makeStatus({ rev, head: 1, provisional: true }),
        doc: {
          base: null,
          order: [21],
          nodes: [makeShapeNode(21, rectParams)],
          outputs: [
            {
              id: 0,
              from: { from: 'node', id: 21 },
              format: { type: 'keep' },
              quantize: null,
              expand: { type: 'one' },
            },
          ],
        },
        created: [],
        rejected: null,
        notices: [],
        view: { type: 'shown', view: makeView(updatedTree, { rev }) },
        selection: null,
      };
    });

    act(() => {
      selectLayer(rectLayer.id);
      selectTool('shapeRect');
    });
    const view = render(<ShapeOverlay />);
    const ov = view.container.querySelector('[data-shape-overlay="true"]') as HTMLElement;
    setIdentityViewport(ov);
    view.rerender(<ShapeOverlay />);

    const nwBtn = view.container.querySelector('[data-shape-handle="nw"]') as HTMLButtonElement;
    // .vectorMoveArea が role="group" を持つことも確認（m2）
    expect(view.container.querySelector('[data-shape-handle="move"]')?.getAttribute('role')).toBe(
      'group',
    );
    fireEvent.pointerDown(nwBtn, { pointerId: 1, button: 0, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(nwBtn, { pointerId: 1, clientX: 80, clientY: 90 });

    // preview 応答が layer.offset を (80, 90) へ更新した後も、ハンドルは 1× (80px, 90px) を維持（2× の 60px/80px に飛ばない）
    await waitFor(() =>
      expect(useImageStore.getState().view?.layers?.layers[0]?.offset).toEqual({ x: 80, y: 90 }),
    );
    view.rerender(<ShapeOverlay />);
    const nwAfter = view.container.querySelector('[data-shape-handle="nw"]') as HTMLElement;
    expect(nwAfter.style.left).toBe('80px');
    expect(nwAfter.style.top).toBe('90px');
    fireEvent.pointerUp(nwBtn, { pointerId: 1, button: 0, clientX: 80, clientY: 90 });
  });

  it('回帰 C2・M3：移動済み IsolatedGroup 配下の図形／ペン作成でグループ座標減算・変形済み祖先グループ配下はハンドル抑止', async () => {
    const rectParams = parseShapeRenderParams({
      shape: { kind: 'rect', width: 100, height: 80 },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: null,
    });
    const pathParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [80, 0], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: null,
    });
    const movedGroup = makeLayer(10, {
      kind: 'isolatedGroup',
      name: '移動グループ',
      offset: { x: 50, y: 30 },
    });
    const childPixel = makeLayer(11, {
      kind: 'pixel',
      parent: 10,
      chain: { type: 'group', node: 10 },
      indexInChain: 0,
      depth: 1,
    });
    const resizedGroup = makeLayer(20, {
      kind: 'isolatedGroup',
      name: '変形グループ',
      resizeNode: 90,
      offset: { x: 10, y: 10 },
    });
    const childShape = makeShapeLayer(21, 31, {
      parent: 20,
      chain: { type: 'group', node: 20 },
      indexInChain: 0,
      depth: 1,
      hasDownstreamTransform: false,
    });
    const childPath = makeShapeLayer(22, 32, {
      parent: 20,
      chain: { type: 'group', node: 20 },
      indexInChain: 1,
      depth: 1,
      hasDownstreamTransform: false,
    });
    await openWith(
      [movedGroup, childPixel, resizedGroup, childShape, childPath],
      [makeShapeNode(31, rectParams), makeShapeNode(32, pathParams)],
    );

    // 1. 移動済み IsolatedGroup(50, 30) 内の子を選択中に図形作成 → anchor から (50, 30) が減算される
    act(() => {
      selectLayer(childPixel.id);
      addShapeLayerFromDrag(rectParams, { x: 200, y: 150 });
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));
    const shapeStep = sentSteps().find((s) => s.type === 'addShapeLayer');
    expect(shapeStep?.type === 'addShapeLayer' && shapeStep.target).toEqual({
      type: 'group',
      node: 10,
    });
    expect(shapeStep?.type === 'addShapeLayer' && shapeStep.anchor).toEqual({ x: 150, y: 120 });

    // 2. 同グループ内でベクターペン確定 → プレビューはキャンバス座標 (240, 180) だが確定時 anchor から (50, 30) を減算
    vi.mocked(stepEdit).mockClear();
    act(() => {
      startPenCreateDraft({
        targetLayerId: null,
        anchor: { x: 240, y: 180 },
        insertTarget: { type: 'group', node: 10 },
        insertAt: 1,
        params: pathParams,
        activeSubpath: 0,
        selectedNode: 1,
      });
      commitPenCreateDraft();
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));
    const penStep = sentSteps().find((s) => s.type === 'addShapeLayer');
    expect(penStep?.type === 'addShapeLayer' && penStep.anchor).toEqual({ x: 190, y: 150 });

    // 3. 変形済み祖先 IsolatedGroup(resizeNode: 90) 配下の図形／パスはハンドル抑止＆L4 注記＋サブパス追加無効
    act(() => {
      selectLayer(childShape.id);
      selectTool('shapeRect');
    });
    const ovShape = render(<ShapeOverlay />);
    expect(ovShape.container.querySelector('[data-shape-overlay="true"]')).toBeNull();
    ovShape.unmount();

    act(() => {
      selectLayer(childPath.id);
      selectTool('vectorPen');
    });
    const ovPen = render(<VectorPenOverlay />);
    expect(ovPen.container.querySelector('[data-pen-overlay="true"]')).toBeNull();
    ovPen.unmount();
    expect(startPenNewSubpathOnLayer(childPath.id)).toBe(false);

    const pane = render(<ImageShapePane layer={childPath} />);
    expect(pane.container.querySelector('[data-downstream-transform-note="true"]')).toBeTruthy();
    expect(screen.getByRole('button', { name: t.vectorShape.addSubpathBtn })).toBeDisabled();
    pane.unmount();
  });

  it('回帰 M1・M2・m1：1 点孤立サブパス防止・Undo 後範囲外 penSelection 掃除・複数サブパス閉じる対象一致・1 点目ダブルクリック 0 IPC', async () => {
    const twoSubPath = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [40, 0], handleIn: null, handleOut: null },
                { anchor: [80, 0], handleIn: null, handleOut: null },
              ],
            },
            {
              closed: true,
              nodes: [
                { anchor: [0, 50], handleIn: null, handleOut: null },
                { anchor: [60, 50], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: null,
    });
    const layer = makeShapeLayer(11, 21);
    await openWith([layer], [makeShapeNode(21, twoSubPath)]);

    // 1. M2：subpath 1（closed: true）選択中に ImageShapePane の「パスを閉じる」Switch は subpath 1 を表示・切替する
    act(() => {
      selectLayer(layer.id);
      selectTool('vectorPen');
      setPenSelection({ layerId: layer.id, subpathIndex: 1, nodeIndex: 0 });
    });
    const pane = render(<ImageShapePane layer={layer} />);
    const closeSwitch = screen.getByRole('switch', { name: t.vectorShape.subpathClosed });
    expect(closeSwitch).toBeChecked();
    fireEvent.click(closeSwitch);
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true));
    const toggleStep = sentSteps().find((s) => s.type === 'updateShapeLayer');
    const toggledSubpaths =
      toggleStep?.type === 'updateShapeLayer'
        ? (
            (toggleStep.params as Record<string, unknown>).shape as {
              path: { subpaths: { closed: boolean }[] };
            }
          ).path.subpaths
        : [];
    expect(toggledSubpaths[0]?.closed).toBe(false);
    expect(toggledSubpaths[1]?.closed).toBe(false);
    pane.unmount();

    // 2. M1：subpath 1（2 点）の 1 点を ⌫ 削除すると 1 点孤立サブパスを残さず subpath 1 ごと除去し subpath 0（3 点）のみ残す
    vi.mocked(stepEdit).mockClear();
    act(() => {
      setPenSelection({ layerId: layer.id, subpathIndex: 1, nodeIndex: 1 });
      expect(fireKey('Backspace')).toBe(true);
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true));
    const delStep = sentSteps().find((s) => s.type === 'updateShapeLayer');
    const delSubpaths =
      delStep?.type === 'updateShapeLayer'
        ? (
            (delStep.params as Record<string, unknown>).shape as {
              path: { subpaths: { nodes: unknown[] }[] };
            }
          ).path.subpaths
        : [];
    expect(delSubpaths).toHaveLength(1);
    expect(delSubpaths[0]?.nodes).toHaveLength(3);

    // 3. M1：Undo 応答でノード数が減り penSelection が範囲外になったら settle(doc) が penSelection を null に掃除する
    const shrunkPath = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [40, 0], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: null,
    });
    vi.mocked(stepEdit).mockResolvedValueOnce({
      status: makeStatus({ rev: 20, head: 20 }),
      doc: {
        base: null,
        order: [21],
        nodes: [makeShapeNode(21, shrunkPath)],
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 21 },
            format: { type: 'keep' },
            quantize: null,
            expand: { type: 'one' },
          },
        ],
      },
      created: [],
      rejected: null,
      notices: [],
      view: { type: 'shown', view: makeView(makeTree([layer]), { rev: 20 }) },
      selection: null,
    });
    act(() => {
      setPenSelection({ layerId: layer.id, subpathIndex: 0, nodeIndex: 2 });
      commitLayerShape(layer.id, shrunkPath, null, 'step');
    });
    await waitFor(() => expect(useImageStore.getState().penSelection).toBeNull());

    // 4. m1：1 点目ダブルクリック（[P0, P0]）では重複終点を除去し <2 点で 0 IPC 破棄する
    vi.mocked(stepEdit).mockClear();
    const cv = render(<EditorCanvas />);
    const host = cv.container.querySelector('[data-cursor]') as HTMLElement;
    const canvas = cv.container.querySelector('canvas') as HTMLCanvasElement;
    setIdentityViewport(host);
    fireEvent.pointerDown(canvas, { pointerId: 30, button: 0, clientX: 120, clientY: 120 });
    fireEvent.pointerUp(canvas, { pointerId: 30, button: 0, clientX: 120, clientY: 120 });
    fireEvent.pointerDown(canvas, { pointerId: 31, button: 0, clientX: 120, clientY: 120 });
    fireEvent.pointerUp(canvas, { pointerId: 31, button: 0, clientX: 120, clientY: 120 });
    fireEvent.doubleClick(canvas, { clientX: 120, clientY: 120 });
    expect(useImageStore.getState().penCreateDraft).toBeNull();
    expect(sentSteps()).toHaveLength(0);
    cv.unmount();
  });

  it('回帰 M3-store・M4：selectLayerWithModifiers／openFloatingEditor の penCreateDraft 確定 ＆ レイヤー未選択時 ShapeDetailPopover スライダー Escape 既定復元', async () => {
    const pathParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [90, 20], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: null,
    });
    const bgLayer = makeLayer(11, { kind: 'pixel' });
    await openWith([bgLayer]);

    // 1. selectLayerWithModifiers（同一レイヤー ⌘クリック）でも新規 penCreateDraft を残留させず確定する
    act(() => {
      selectLayer(bgLayer.id);
      startPenCreateDraft({
        targetLayerId: null,
        anchor: { x: 100, y: 100 },
        insertTarget: { type: 'root' },
        insertAt: 1,
        params: pathParams,
        activeSubpath: 0,
        selectedNode: 1,
      });
      selectLayerWithModifiers(bgLayer.id, { meta: true });
    });
    expect(useImageStore.getState().penCreateDraft).toBeNull();
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));

    // 2. openFloatingEditor（同一レイヤー）でも新規 penCreateDraft を確定する
    vi.mocked(stepEdit).mockClear();
    act(() => {
      startPenCreateDraft({
        targetLayerId: null,
        anchor: { x: 120, y: 120 },
        insertTarget: { type: 'root' },
        insertAt: 1,
        params: pathParams,
        activeSubpath: 0,
        selectedNode: 1,
      });
      openFloatingEditor(bgLayer.id, 'effects');
    });
    expect(useImageStore.getState().penCreateDraft).toBeNull();
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addShapeLayer')).toBe(true));

    // 3. M4：targetShapeLayer === null 時に ShapeDetailPopover の角丸スライダーを動かして Escape → toolStore 既定値が元へ戻る
    act(() => {
      selectLayer(null);
      useToolStore.getState().setShapeCornerRadius(16);
      selectTool('shapeRoundedRect');
    });
    const cap = render(<ToolSettings />);
    fireEvent.click(screen.getByRole('button', { name: t.vectorShape.detailButton }));
    const pop = document.querySelector('[data-popover="true"]') as HTMLElement;
    const radSlider = within(pop).getByRole('slider', { name: t.vectorShape.cornerRadius });
    fireEvent.pointerDown(radSlider, { pointerId: 1, button: 0 });
    fireEvent.change(radSlider, { target: { value: '48' } });
    expect(useToolStore.getState().shapeCornerRadius).toBe(48);
    // 1 回目 Escape はスライダードラッグのみロールバックし、toolStore.shapeCornerRadius が 16 へ戻る
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(useToolStore.getState().shapeCornerRadius).toBe(16);
    expect(document.querySelector('[data-popover="true"]')).toBeTruthy();
    cap.unmount();
  });

  it('回帰 m1-UI・m3-UI：詳細ポップオーバー外側クリック時の未確定 dashText フラッシュ ＆ PenDetailPopover の miterLimit 表示', async () => {
    const pathParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [100, 0], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'none' },
      stroke: {
        color: [255, 255, 255, 255],
        width: 3,
        align: 'center',
        cap: 'butt',
        join: 'miter',
        miterLimit: 5,
        dash: [],
        dashOffset: 0,
      },
    });
    const layer = makeShapeLayer(11, 21);
    await openWith([layer], [makeShapeNode(21, pathParams)]);
    act(() => {
      selectLayer(layer.id);
      selectTool('vectorPen');
    });

    const cap = render(<ToolSettings />);
    fireEvent.click(screen.getByRole('button', { name: t.vectorShape.detailButton }));
    const pop = document.querySelector('[data-popover="true"]') as HTMLElement;
    // m3-UI：stroke.join === 'miter' 時に PenDetailPopover にマイター上限欄が表示される
    expect(within(pop).getByLabelText(t.vectorShape.miterLimit)).toBeTruthy();
    // m1-UI：dashInput を変更した直後に blur せず外側クリックで閉じても dash: [10, 4] がフラッシュ送信される
    const dashInput = within(pop).getByLabelText(t.vectorShape.dashPattern);
    fireEvent.change(dashInput, { target: { value: '10, 4' } });
    fireEvent.pointerDown(document.body);
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'updateShapeLayer')).toBe(true));
    const flushed = sentSteps().find((s) => s.type === 'updateShapeLayer');
    expect(
      flushed?.type === 'updateShapeLayer' &&
        ((flushed.params as Record<string, unknown>).stroke as { dash: number[] })?.dash,
    ).toEqual([10, 4]);
    cap.unmount();
  });

  it('回帰 R2-M1・R2-M2：新規サブパス描画中の L4 図形タブ編集は penCreateDraft のみ更新（0 IPC）＆ 移動済み IsolatedGroup 配下の addTextLayer 座標減算', async () => {
    const pathParams = parseShapeRenderParams({
      shape: {
        kind: 'path',
        path: {
          fillRule: 'nonZero',
          subpaths: [
            {
              closed: false,
              nodes: [
                { anchor: [0, 0], handleIn: null, handleOut: null },
                { anchor: [80, 0], handleIn: null, handleOut: null },
              ],
            },
          ],
        },
      },
      fill: { kind: 'solid', color: [255, 255, 255, 255] },
      stroke: {
        color: [0, 0, 0, 255],
        width: 2,
        align: 'center',
        cap: 'butt',
        join: 'miter',
        miterLimit: 4,
        dash: [],
        dashOffset: 0,
      },
    });
    const movedGroup = makeLayer(10, {
      kind: 'isolatedGroup',
      name: '移動グループ',
      offset: { x: 50, y: 30 },
    });
    const childPixel = makeLayer(11, {
      kind: 'pixel',
      parent: 10,
      chain: { type: 'group', node: 10 },
      indexInChain: 0,
      depth: 1,
    });
    const pathLayer = makeShapeLayer(12, 22);
    await openWith([movedGroup, childPixel, pathLayer], [makeShapeNode(22, pathParams)]);

    // 1. R2-M1：pathLayer へ新規サブパス描画中（末尾が空サブパス）に L4 図形タブで塗り／塗り規則／線幅を変更・Escape しても
    //    commitLayerShape / cancelPreview を 1 度も送らず penCreateDraft のみ更新・復元する
    act(() => {
      selectLayer(pathLayer.id);
      expect(startPenNewSubpathOnLayer(pathLayer.id)).toBe(true);
    });
    const pane = render(<ImageShapePane layer={pathLayer} />);
    vi.mocked(stepEdit).mockClear();

    fireEvent.change(screen.getByLabelText(t.vectorShape.fillLabel), {
      target: { value: 'linearGradient' },
    });
    fireEvent.click(screen.getByRole('button', { name: t.vectorShape.fillRules.evenOdd }));

    const strokeSlider = screen.getByRole('slider', { name: t.vectorShape.strokeWidthLabel });
    fireEvent.pointerDown(strokeSlider, { pointerId: 1, button: 0 });
    fireEvent.change(strokeSlider, { target: { value: '12' } });
    expect(useImageStore.getState().penCreateDraft?.params.stroke?.width).toBe(12);
    // Escape でドラフトの線幅のみ元の 2 へ巻き戻り、penCreateDraft 自体は破壊されない
    act(() => {
      expect(fireKey('Escape')).toBe(true);
    });

    const draft = useImageStore.getState().penCreateDraft;
    expect(draft?.targetLayerId).toBe(pathLayer.id);
    expect(draft?.params.fill.kind).toBe('linearGradient');
    expect(draft?.params.shape.kind === 'path' && draft.params.shape.path.fillRule).toBe('evenOdd');
    expect(draft?.params.shape.kind === 'path' && draft.params.shape.path.subpaths).toHaveLength(2);
    expect(draft?.params.stroke?.width).toBe(2);
    expect(sentSteps()).toHaveLength(0);
    pane.unmount();

    // 2. R2-M2：移動済み IsolatedGroup(50, 30) 内の子を選択中に新規文字レイヤー確定 → anchor から (50, 30) 減算
    vi.mocked(stepEdit).mockClear();
    act(() => {
      useToolStore.getState().setTextFont(101, 0);
      selectLayer(childPixel.id);
      startNewInlineTextEdit({ x: 200, y: 150 }, 'point');
      updateInlineTextParams({ text: 'グループ見出し' }, { fontItemIds: [101] });
      expect(commitTextEdit()).toBe(true);
    });
    await waitFor(() => expect(sentSteps().some((s) => s.type === 'addTextLayer')).toBe(true));
    const textStep = sentSteps().find((s) => s.type === 'addTextLayer');
    expect(textStep?.type === 'addTextLayer' && textStep.target).toEqual({
      type: 'group',
      node: 10,
    });
    expect(textStep?.type === 'addTextLayer' && textStep.anchor).toEqual({ x: 150, y: 120 });
  });

  it('ShapeOverlay 作成プレビューの寸法バッジ：上部ツールバーは下側反転し、左右ステージ端へクランプされる', async () => {
    // 1. 純粋関数ユニット検証（通常・上部反転・左右端クランプ）
    expect(computePreviewBadgePosition(250, 200, 280, 800, 600)).toEqual({
      left: 250,
      top: 188,
      below: false,
    });
    expect(computePreviewBadgePosition(250, 20, 80, 800, 600)).toEqual({
      left: 250,
      top: 92,
      below: true,
    });
    expect(computePreviewBadgePosition(10, 15, 20, 800, 600)).toEqual({
      left: 48,
      top: 56,
      below: true,
    });
    expect(computePreviewBadgePosition(790, 200, 260, 800, 600)).toEqual({
      left: 752,
      top: 188,
      below: false,
    });

    // 2. 実コンポーネント描画（EditorCanvas 上で上部バー付近・右端付近をドラッグ作成）
    const bg = makeLayer(10, { kind: 'pixel', name: 'レイヤー 1' });
    await openWith([bg]);
    const view = render(<EditorCanvas />);
    const host = view.container.querySelector('[data-cursor]') as HTMLElement;
    const canvas = view.container.querySelector('canvas') as HTMLCanvasElement;
    setIdentityViewport(host);

    // 上部ツールバー直下（y=16..56）・左端寄り（x=4..24）で矩形ドラッグ → below 反転＆左端クランプ
    act(() => selectTool('shapeRect'));
    fireEvent.pointerDown(canvas, { pointerId: 10, button: 0, clientX: 4, clientY: 16 });
    fireEvent.pointerMove(canvas, { pointerId: 10, clientX: 24, clientY: 56 });
    const rectBadge = view.container.querySelector('[data-shape-create-badge]') as HTMLElement;
    expect(rectBadge).toBeTruthy();
    expect(rectBadge.getAttribute('data-shape-create-badge')).toBe('below');
    expect(Number.parseInt(rectBadge.style.left, 10)).toBe(48);
    expect(Number.parseInt(rectBadge.style.top, 10)).toBeGreaterThanOrEqual(56);
    fireEvent.pointerCancel(canvas, { pointerId: 10 });

    // 右端寄り（x=780..796, y=200..260）で直線ドラッグ → above かつ右端クランプ（<= 752）
    act(() => selectTool('shapeLine'));
    fireEvent.pointerDown(canvas, { pointerId: 11, button: 0, clientX: 780, clientY: 200 });
    fireEvent.pointerMove(canvas, { pointerId: 11, clientX: 796, clientY: 260 });
    const lineBadge = view.container.querySelector('[data-shape-create-badge]') as HTMLElement;
    expect(lineBadge).toBeTruthy();
    expect(lineBadge.getAttribute('data-shape-create-badge')).toBe('above');
    expect(Number.parseInt(lineBadge.style.left, 10)).toBe(752);
    expect(Number.parseInt(lineBadge.style.top, 10)).toBe(188);
    fireEvent.pointerCancel(canvas, { pointerId: 11 });
  });
});
