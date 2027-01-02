import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { editor } from '../../../i18n/ja/editor';
import { type AssetDto, getAsset } from '../../../ipc/asset';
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
import { closeEditor, editorUndo, useEditorStore } from '../editorStore';
import { BrushCursorOverlay } from './BrushCursorOverlay';
import { EditorCanvas } from './EditorCanvas';
import {
  clampPerspectiveQuadTransition,
  isValidPerspectiveQuad,
  PERSPECTIVE_QUAD_MAX,
  PERSPECTIVE_QUAD_MIN,
  type Quad,
  UNIT_QUAD,
} from './freeTransformMath';
import { ImageLayersPanel } from './ImageLayersPanel';
import { ImageOps, ImageTools } from './ImageParts';
import {
  cancelLiquifyStream,
  cancelPerspective,
  confirmPerspective,
  editorController,
  liquifyStreamEnd,
  liquifyStreamMove,
  liquifyStreamStart,
  liquifyTargetNodes,
  nudgePerspective,
  resetLiquifyForCurrentTarget,
  resolveLiquifyTarget,
  selectLayer,
  selectTool,
  startPerspective,
  switchPerspectiveMode,
  updatePerspectiveSliders,
  useImageStore,
} from './imageStore';
import { ImageToolRail } from './ImageToolRail';
import { liquifyDabStep, LiquifyStreamBuilder, resolveLiquifyEngineTool } from './liquifyStream';
import { PerspectiveOverlay } from './PerspectiveOverlay';
import { SelectionOverlay } from './SelectionOverlay';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, useToolStore } from './toolStore';

vi.mock('../../../ipc/asset', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/asset')>()),
  getAsset: vi.fn(),
}));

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

function makeAssetDto(withSettings: boolean): AssetDto {
  return {
    settings: {
      pixelArt: null,
      pixelScale: null,
      grid: withSettings
        ? {
            cellW: 32,
            cellH: 32,
            offsetX: 0,
            offsetY: 0,
            gapX: 0,
            gapY: 0,
            count: null,
          }
        : null,
      frameMs: null,
      pivot: null,
      loopRange: null,
      animTag: null,
      updatedAt: withSettings ? 1700000000 : null,
    },
  } as AssetDto;
}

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

function makeDoc(nodes: EditNodeDto[]) {
  return {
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
        format: { type: 'keep' as const },
        quantize: null,
        expand: { type: 'one' as const },
      },
    ],
  };
}

function makeStepResult(
  layers: EditLayerTreeDto | null,
  nodes: EditNodeDto[],
  options: {
    rev?: number;
    provisional?: boolean;
    viewOverrides?: Partial<EditImageView>;
    statusOverrides?: Partial<EditStatusDto>;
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
      ...options.statusOverrides,
    }),
    doc: makeDoc(nodes),
    created: [],
    rejected: null,
    notices: [],
    view: { type: 'shown', view: makeView(layers, { rev, ...options.viewOverrides }) },
    selection: options.selection ?? null,
  };
}

function makeOpened(
  layers: EditLayerTreeDto | null,
  nodes: EditNodeDto[],
  viewOverrides: Partial<EditImageView> = {},
  sourceOverrides: Partial<EditOpenedDto['source']> = {},
): EditOpenedDto {
  const w = viewOverrides.fullWidth ?? 600;
  const h = viewOverrides.fullHeight ?? 400;
  const format = viewOverrides.format ?? 'rgba8';
  return {
    session: '0123456789abcdef',
    itemId: 1,
    baseVersion: 0,
    source: {
      kind: 'image',
      width: w,
      height: h,
      frames: 1,
      format,
      audio: null,
      ...sourceOverrides,
    },
    originalFormat: 'png',
    pixelArt: false,
    draft: { exists: false, fresh: false, opened: false, updatedAt: null },
    layersUnfolded: false,
    layerImportWarnings: [],
    recipe: null,
    result: {
      status: makeStatus(),
      doc: makeDoc(nodes),
      created: [],
      rejected: null,
      notices: [],
      view: { type: 'shown', view: makeView(layers, viewOverrides) },
      selection: null,
    },
  };
}

function makeActiveSelection(bounds = { x: 100, y: 80, w: 200, h: 120 }): EditSelectionDto {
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
    bounds,
    tiles: [[0, 0]],
    empty: false,
    refine: { morph: 0, feather: 0, invert: false },
    canUndo: true,
    canRedo: false,
    unifiedCanUndo: true,
    unifiedCanRedo: false,
  };
}

function attachIdentityCanvas() {
  const ctrl = editorController();
  if (!ctrl) return;
  ctrl.resize(600, 400, 1);
  ctrl.setInsets({ top: 0, right: 0, bottom: 0, left: 0 });
  ctrl.actualSize();
  Object.defineProperty(ctrl, 'transform', {
    configurable: true,
    get: () => ({ ox: 0, oy: 0, zoom: 1 }),
  });
}

function mockStepOk(
  nodes: EditNodeDto[],
  layers: EditLayerTreeDto | null = null,
  viewOverrides: Partial<EditImageView> = {},
  statusOverrides: Partial<EditStatusDto> = {},
) {
  let rev = 2;
  vi.mocked(stepEdit).mockImplementation(async () =>
    makeStepResult(layers, nodes, { rev: rev++, viewOverrides, statusOverrides }),
  );
}

async function openTestDoc(
  layers: EditLayerTreeDto | null,
  nodes: EditNodeDto[],
  options?: {
    viewOverrides?: Partial<EditImageView>;
    sourceOverrides?: Partial<EditOpenedDto['source']>;
    assetSettings?: boolean;
  },
) {
  vi.mocked(getAsset).mockResolvedValue(makeAssetDto(Boolean(options?.assetSettings)));
  vi.mocked(openEdit).mockResolvedValueOnce(
    makeOpened(layers, nodes, options?.viewOverrides, options?.sourceOverrides),
  );
  mockStepOk(nodes, layers, options?.viewOverrides);
  vi.mocked(viewEdit).mockImplementation(async () =>
    makeStepResult(layers, nodes, { viewOverrides: options?.viewOverrides }),
  );
  openEditor(
    makeItem(
      1,
      options?.viewOverrides?.fullWidth ?? 600,
      options?.viewOverrides?.fullHeight ?? 400,
    ),
  );
  await waitFor(() => expect(useEditorStore.getState().phase).toBe('open'));
  await act(async () => {
    await Promise.resolve();
  });
  attachIdentityCanvas();
}

function flattenSentSteps(): EditStepDto[] {
  return vi.mocked(stepEdit).mock.calls.flatMap((call) => call[1] as readonly EditStepDto[]);
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  useToolStore.setState({ ...DEFAULT_TOOLS });
  useNoticeStore.getState().clear();
  vi.mocked(getAsset).mockResolvedValue(makeAssetDto(false));
});

afterEach(() => {
  closeEditor();
  vi.useRealTimers();
});

// ============================================================================
// 1. 遠近の補正（⇧C、`image.perspective` v1）
// ============================================================================
describe('M24 段 6：遠近の補正（⇧C）', () => {
  it('T1: ⇧C で sliders 確定モードに入り、3×3 ガイド・カプセルを表示し、選択バー／オーバーレイトグル／比較ボタンを抑止する', async () => {
    const nodes: EditNodeDto[] = [
      {
        id: 1,
        op: 'color.exposure',
        v: 1,
        enabled: true,
        inputs: [{ from: 'input', id: 0 }],
        params: { stops: 0.5 },
        log: null,
      },
    ];
    await openTestDoc(null, nodes);
    act(() => {
      useImageStore.setState({ selection: makeActiveSelection() });
    });

    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <ImageTools />
        <PerspectiveOverlay />
        <ToolSettings />
      </div>,
    );

    // 選択あり時は通常状態で選択アクションバー・オーバーレイトグル・比較ボタンが有効
    expect(screen.getByRole('button', { name: t.selection.overlayLabel })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: t.compare.originalLabel })).not.toBeDisabled();

    // ⇧C で遠近の補正へ入る
    act(() => {
      const ev = new KeyboardEvent('keydown', { key: 'C', code: 'KeyC', shiftKey: true });
      expect(handleEditorKey(ev)).toBe(true);
    });

    expect(useImageStore.getState().perspective?.mode).toBe('sliders');
    expect(useToolStore.getState().tool).toBe('perspective');
    expect(container.querySelector('[data-persp-overlay="sliders"]')).not.toBeNull();
    // 選択アクションバー・オーバーレイトグルは非表示、比較ボタンは両方無効
    expect(screen.queryByRole('button', { name: t.selection.overlayLabel })).toBeNull();
    expect(screen.queryByRole('button', { name: t.selection.applyFill })).toBeNull();
    expect(screen.getByRole('button', { name: t.compare.originalLabel })).toBeDisabled();
    expect(screen.getByRole('button', { name: t.compare.beforeOpLabel })).toBeDisabled();
    // 下部カプセルに WAI-ARIA tablist（data-key-owner="true"）と［やめる］［適用］
    const tablist = screen.getByRole('tablist', { name: t.transform.perspModeGroup });
    expect(tablist).toHaveAttribute('data-key-owner', 'true');
    expect(
      within(tablist).getByRole('tab', { name: t.transform.perspModeSliders }),
    ).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByRole('button', { name: t.transform.cancel })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: t.transform.apply })).toBeInTheDocument();
  });

  it('T2: sliders ライブ仮更新・詳細ポップオーバー（縦横比／余白／補間／リセット）・未変更なら 0 操作で閉じる・Enter 1 操作確定', async () => {
    await openTestDoc(null, []);
    render(
      <div data-editor-stage="" tabIndex={-1}>
        <PerspectiveOverlay />
        <ToolSettings />
      </div>,
    );

    act(() => {
      expect(startPerspective()).toBe(true);
    });

    // 未変更で Enter → 0 操作で静かに閉じる
    act(() => {
      expect(confirmPerspective()).toBe(true);
    });
    expect(useImageStore.getState().perspective).toBeNull();
    expect(flattenSentSteps()).toHaveLength(0);

    // 再開して垂直スライダー＋詳細ポップオーバー（縦横比・余白 expand・補間 bilinear）を操作
    act(() => {
      expect(startPerspective()).toBe(true);
      updatePerspectiveSliders({ vertical: 24, horizontal: -12 });
    });
    await waitFor(() =>
      expect(
        flattenSentSteps().some(
          (s) =>
            s.type === 'applyPerspective' &&
            s.commitMode === 'preview' &&
            s.mode === 'sliders' &&
            s.vertical === 24 &&
            s.horizontal === -12,
        ),
      ).toBe(true),
    );

    // 詳細ポップオーバーを開いて縦横比・余白・補間を変更
    fireEvent.click(screen.getByRole('button', { name: t.transform.perspDetailTitle }));
    const dialog = screen.getByRole('dialog', { name: t.transform.perspDetailTitle });
    fireEvent.change(within(dialog).getByLabelText(t.transform.perspAspect), {
      target: { value: '15' },
    });
    fireEvent.change(within(dialog).getByLabelText(t.transform.perspCanvas), {
      target: { value: 'expand' },
    });
    fireEvent.change(within(dialog).getByLabelText(t.transform.perspFilterLabel), {
      target: { value: 'bilinear' },
    });
    expect(useImageStore.getState().perspective?.aspect).toBe(15);
    expect(useImageStore.getState().perspective?.canvas).toBe('expand');
    expect(useImageStore.getState().perspective?.filter).toBe('bilinear');

    // リセットボタンで初期値へ戻り、cancelPreview が送られる
    fireEvent.click(within(dialog).getByRole('button', { name: t.transform.perspResetLabel }));
    expect(useImageStore.getState().perspective?.vertical).toBe(0);
    expect(useImageStore.getState().perspective?.horizontal).toBe(0);
    expect(useImageStore.getState().perspective?.aspect).toBe(0);
    expect(useImageStore.getState().perspective?.canvas).toBe('crop');
    // ポップオーバーを Esc で閉じてから舞台へフォーカスを戻し、再度値を設定して Enter 確定 → commitMode: 'step' 1 操作
    act(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    });
    expect(screen.queryByRole('dialog', { name: t.transform.perspDetailTitle })).toBeNull();
    (document.querySelector('[data-editor-stage]') as HTMLElement | null)?.focus();

    act(() => {
      updatePerspectiveSliders({ vertical: 18 });
      const ev = new KeyboardEvent('keydown', { key: 'Enter' });
      expect(handleEditorKey(ev)).toBe(true);
    });
    await waitFor(() =>
      expect(
        flattenSentSteps().some(
          (s) =>
            s.type === 'applyPerspective' &&
            s.commitMode === 'step' &&
            s.mode === 'sliders' &&
            s.vertical === 18 &&
            s.filter === 'bilinear',
        ),
      ).toBe(true),
    );
    expect(useImageStore.getState().perspective).toBeNull();
    expect(useToolStore.getState().tool).not.toBe('perspective');
  });

  it('T3: sliders ⇔ quad 切替で未変形入力表示（新規は cancelPreview・既存ノードは quad=UNIT_QUAD 恒等仮更新）と tablist キー操作', async () => {
    // 1) 新規ノードケース
    await openTestDoc(null, []);
    const { unmount } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <PerspectiveOverlay />
        <ToolSettings />
      </div>,
    );

    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 30 });
    });
    await waitFor(() =>
      expect(flattenSentSteps().some((s) => s.type === 'applyPerspective')).toBe(true),
    );

    // tablist の ArrowRight で 4 点モードへ切替 → cancelPreview で未変形入力へ戻る
    const slidersTab = screen.getByRole('tab', { name: t.transform.perspModeSliders });
    const quadTab = screen.getByRole('tab', { name: t.transform.perspModeQuad });
    fireEvent.keyDown(slidersTab, { key: 'ArrowRight' });
    expect(useImageStore.getState().perspective?.mode).toBe('quad');
    expect(document.activeElement).toBe(quadTab);
    await waitFor(() =>
      expect(flattenSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true),
    );

    // Home で sliders へ戻る
    fireEvent.keyDown(quadTab, { key: 'Home' });
    expect(useImageStore.getState().perspective?.mode).toBe('sliders');
    expect(document.activeElement).toBe(slidersTab);

    unmount();
    closeEditor();

    // 2) 既存有効な image.perspective ノード（mode: 'quad'）を再編集
    const perspNode: EditNodeDto = {
      id: 42,
      op: 'image.perspective',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: {
        mode: 'quad',
        vertical: 0,
        horizontal: 0,
        aspect: 0,
        quad: [
          [0.1, 0.1],
          [0.9, 0.05],
          [0.95, 0.9],
          [0.05, 0.95],
        ],
        canvas: 'crop',
        filter: 'lanczos3',
      },
      log: null,
    };
    await openTestDoc(null, [perspNode]);
    vi.mocked(stepEdit).mockClear();

    act(() => {
      expect(startPerspective()).toBe(true);
    });
    expect(useImageStore.getState().perspective?.node).toBe(42);
    expect(useImageStore.getState().perspective?.mode).toBe('quad');

    // 未変形入力表示のため quad=UNIT_QUAD の preview が送られる
    await waitFor(() =>
      expect(
        flattenSentSteps().some(
          (s) =>
            s.type === 'applyPerspective' &&
            s.commitMode === 'preview' &&
            s.mode === 'quad' &&
            s.node === 42 &&
            JSON.stringify(s.quad) === JSON.stringify(UNIT_QUAD),
        ),
      ).toBe(true),
    );

    // Esc で 0 汚染 cancelPreview
    act(() => {
      cancelPerspective();
    });
    await waitFor(() =>
      expect(flattenSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true),
    );
  });

  it('T4: quad 4 点ピンの [-1.0, 2.0] 凸クランプ・ドラッグ中 Esc / pointercancel / window blur ロールバック・舞台フォーカス復帰・矢印微調整', async () => {
    // 数学的クランプ単体検証
    expect(isValidPerspectiveQuad(UNIT_QUAD)).toBe(true);
    const outOfRange: Quad = [
      [PERSPECTIVE_QUAD_MIN - 0.5, 0],
      [PERSPECTIVE_QUAD_MAX + 0.5, 0],
      [1, 1],
      [0, 1],
    ];
    expect(isValidPerspectiveQuad(outOfRange)).toBe(false);
    const clampedRange = clampPerspectiveQuadTransition(UNIT_QUAD, outOfRange);
    expect(isValidPerspectiveQuad(clampedRange)).toBe(true);
    for (const [u, v] of clampedRange) {
      expect(u).toBeGreaterThanOrEqual(PERSPECTIVE_QUAD_MIN);
      expect(u).toBeLessThanOrEqual(PERSPECTIVE_QUAD_MAX);
      expect(v).toBeGreaterThanOrEqual(PERSPECTIVE_QUAD_MIN);
      expect(v).toBeLessThanOrEqual(PERSPECTIVE_QUAD_MAX);
    }
    // 凹・自己交差クアッドは二分探索で凸に保つ
    const concave: Quad = [
      [0.9, 0.9],
      [1, 0],
      [1, 1],
      [0, 1],
    ];
    expect(isValidPerspectiveQuad(concave)).toBe(false);
    const clampedConvex = clampPerspectiveQuadTransition(UNIT_QUAD, concave);
    expect(isValidPerspectiveQuad(clampedConvex)).toBe(true);

    await openTestDoc(null, []);
    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <button type="button" data-side-focus="">
          右パネルダミー
        </button>
        <PerspectiveOverlay />
        <ToolSettings />
      </div>,
    );
    const stage = container.querySelector('[data-editor-stage]') as HTMLElement;
    const sideBtn = container.querySelector('[data-side-focus]') as HTMLElement;
    sideBtn.focus();

    act(() => {
      startPerspective();
      switchPerspectiveMode('quad');
    });

    const overlay = container.querySelector('[data-persp-overlay="quad"]') as HTMLElement;
    vi.spyOn(overlay, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      width: 600,
      height: 400,
      right: 600,
      bottom: 400,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    const pin0 = container.querySelector('[data-persp-pin="0"]') as HTMLElement;

    // 1) ピン 0 をドラッグ開始 → 舞台フォーカス復帰＆凸クランプ移動 → window blur で 1 ドラッグのみロールバック（セッション継続）
    fireEvent.pointerDown(pin0, { button: 0, pointerId: 1, clientX: 0, clientY: 0 });
    expect(document.activeElement).toBe(stage);
    fireEvent.pointerMove(overlay, { pointerId: 1, clientX: 60, clientY: 40 });
    expect(useImageStore.getState().perspective?.quad[0][0]).toBeCloseTo(0.1, 3);
    expect(useImageStore.getState().perspective?.quad[0][1]).toBeCloseTo(0.1, 3);
    act(() => {
      window.dispatchEvent(new Event('blur'));
    });
    expect(useImageStore.getState().perspective).not.toBeNull();
    expect(useImageStore.getState().perspective?.quad[0]).toEqual([0, 0]);

    // 2) ピン 0 をドラッグ中に pointercancel → ロールバック
    fireEvent.pointerDown(pin0, { button: 0, pointerId: 2, clientX: 0, clientY: 0 });
    fireEvent.pointerMove(overlay, { pointerId: 2, clientX: 120, clientY: 0 });
    expect(useImageStore.getState().perspective?.quad[0][0]).toBeCloseTo(0.2, 3);
    fireEvent.pointerCancel(overlay, { pointerId: 2 });
    expect(useImageStore.getState().perspective?.quad[0][0]).toBe(0);

    // 3) ピン 0 をドラッグ中に Esc → 1 ドラッグロールバック、2 回目の Esc でセッション終了
    fireEvent.pointerDown(pin0, { button: 0, pointerId: 3, clientX: 0, clientY: 0 });
    fireEvent.pointerMove(overlay, { pointerId: 3, clientX: 90, clientY: 60 });
    act(() => {
      expect(handleEditorKey(new KeyboardEvent('keydown', { key: 'Escape' }))).toBe(true);
    });
    expect(useImageStore.getState().perspective).not.toBeNull();
    expect(useImageStore.getState().perspective?.quad[0]).toEqual([0, 0]);

    // 4) ピン 0 を選択した状態で矢印キー ⇧ArrowRight (+10px = 10/600) で微調整 → Enter で 1 操作確定
    fireEvent.pointerDown(pin0, { button: 0, pointerId: 4, clientX: 0, clientY: 0 });
    fireEvent.pointerUp(overlay, { pointerId: 4 });
    act(() => {
      expect(
        handleEditorKey(new KeyboardEvent('keydown', { key: 'ArrowRight', shiftKey: true })),
      ).toBe(true);
    });
    expect(useImageStore.getState().perspective?.quad[0][0]).toBeCloseTo(10 / 600, 6);

    // 2 回目以降の Esc なしで Enter 確定
    act(() => {
      expect(handleEditorKey(new KeyboardEvent('keydown', { key: 'Enter' }))).toBe(true);
    });
    await waitFor(() =>
      expect(
        flattenSentSteps().some(
          (s) =>
            s.type === 'applyPerspective' &&
            s.commitMode === 'step' &&
            s.mode === 'quad' &&
            s.quad != null &&
            Math.abs((s.quad[0]?.[0] ?? 0) - 10 / 600) < 1e-6,
        ),
      ).toBe(true),
    );
  });

  it('T5: 下流幾何あり拒否・ロック拒否・OpsPanel［キャンバスで直す（⇧C）］・左レール再クリック維持・非同期 C1 世代保護', async () => {
    // 1) 下流幾何ありの既存 image.perspective は perspUseParams で拒否し ops パネル選択
    const nodesWithDownstream: EditNodeDto[] = [
      {
        id: 10,
        op: 'image.perspective',
        v: 1,
        enabled: true,
        inputs: [{ from: 'input', id: 0 }],
        params: {
          mode: 'sliders',
          vertical: 10,
          horizontal: 0,
          aspect: 0,
          quad: [
            [0, 0],
            [1, 0],
            [1, 1],
            [0, 1],
          ],
          canvas: 'crop',
          filter: 'lanczos3',
        },
        log: null,
      },
      {
        id: 11,
        op: 'image.crop',
        v: 1,
        enabled: true,
        inputs: [{ from: 'node', id: 10 }],
        params: { rect: { x: 10, y: 10, w: 400, h: 300 } },
        log: null,
      },
    ];
    await openTestDoc(null, nodesWithDownstream);
    act(() => {
      expect(startPerspective()).toBe(false);
    });
    expect(useNoticeStore.getState().message).toBe(t.transform.perspUseParams);
    expect(useEditorStore.getState().selected).toBe(10);
    closeEditor();

    // 2) 直接ロックされた image.perspective は perspLockedBlocked で拒否
    const lockedPersp: EditNodeDto = {
      id: 20,
      op: 'image.perspective',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: {
        mode: 'sliders',
        vertical: 5,
        horizontal: 0,
        aspect: 0,
        quad: [
          [0, 0],
          [1, 0],
          [1, 1],
          [0, 1],
        ],
        canvas: 'crop',
        filter: 'lanczos3',
      },
      log: null,
      meta: { locked: true },
    };
    await openTestDoc(null, [lockedPersp]);
    act(() => {
      expect(startPerspective(20)).toBe(false);
    });
    expect(useNoticeStore.getState().message).toBe(t.transform.perspLockedBlocked);
    closeEditor();

    // 3) OpsPanel［キャンバスで直す（⇧C）］＋左レール再クリック維持＋非同期 C1 世代保護
    const editablePersp: EditNodeDto = {
      id: 30,
      op: 'image.perspective',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: {
        mode: 'sliders',
        vertical: 12,
        horizontal: 0,
        aspect: 0,
        quad: [
          [0, 0],
          [1, 0],
          [1, 1],
          [0, 1],
        ],
        canvas: 'crop',
        filter: 'lanczos3',
      },
      log: null,
    };
    await openTestDoc(null, [editablePersp]);
    act(() => {
      useImageStore.setState({ rightTab: 'ops' });
      useEditorStore.setState({ selected: 30, panel: 'ops' });
    });

    render(
      <div data-editor-stage="" tabIndex={-1}>
        <ImageToolRail />
        <ImageOps />
      </div>,
    );

    fireEvent.click(screen.getByRole('button', { name: t.transform.perspEditOnCanvas }));
    expect(useImageStore.getState().perspective?.node).toBe(30);
    expect(useImageStore.getState().perspective?.vertical).toBe(12);

    // 値を変更して左レールから遠近の補正を再クリック → セッションは壊れず維持される
    act(() => {
      updatePerspectiveSliders({ vertical: 35 });
      selectTool('perspective');
    });
    expect(useImageStore.getState().perspective?.vertical).toBe(35);
    await waitFor(() => expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(1));

    // 飛行中プレビューを保留させたまま Esc → cancelPreview が必ず送られ、旧応答到着で新世代が汚染されない
    let resolveInFlight!: (r: EditStepResultDto) => void;
    vi.mocked(stepEdit).mockImplementationOnce(
      () =>
        new Promise<EditStepResultDto>((r) => {
          resolveInFlight = r;
        }),
    );
    act(() => {
      updatePerspectiveSliders({ horizontal: 20 });
    });
    await waitFor(() => expect(resolveInFlight).toBeTypeOf('function'));
    act(() => {
      expect(cancelPerspective()).toBe(true);
    });
    await act(async () => {
      resolveInFlight(makeStepResult(null, [editablePersp], { rev: 99, provisional: true }));
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(flattenSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true),
    );
    expect(useImageStore.getState().perspective).toBeNull();
  });
});

// ============================================================================
// 2. ゆがみ（Y、`image.liquify` v1、`Step::LiquifyStream`）
// ============================================================================
describe('M24 段 6：ゆがみ（Y）ストリーミング UI', () => {
  it('T6: LiquifyStreamBuilder が Rust LiquifyStroke::check と 1 ビット整合する（全 6 モード・0 ダブ微小移動 prevDab 保持）', () => {
    // 5 UI サブツール → 6 Rust エンジンモード
    expect(resolveLiquifyEngineTool('push', 'cw')).toBe('push');
    expect(resolveLiquifyEngineTool('bloat', 'cw')).toBe('bloat');
    expect(resolveLiquifyEngineTool('pinch', 'cw')).toBe('pinch');
    expect(resolveLiquifyEngineTool('twirl', 'cw')).toBe('twirlCw');
    expect(resolveLiquifyEngineTool('twirl', 'ccw')).toBe('twirlCcw');
    expect(resolveLiquifyEngineTool('reconstruct', 'cw')).toBe('reconstruct');

    const step = liquifyDabStep(72, 15);
    expect(step).toBe(Math.max(64, Math.floor((72 * 256 * 15) / 100)));

    // push：初回は skipFirst=false, carryRem=0, prevDab=undefined；続行チャンクは skipFirst=true, 0<=carryRem<step, prevDab 必須
    const pushB = new LiquifyStreamBuilder({
      tool: 'push',
      size: 72,
      hardness: 50,
      strength: 60,
      spacing: 15,
    });
    pushB.start([100 * 256, 100 * 256]);
    const c1 = pushB.takeChunk()!;
    expect(c1.skipFirst).toBe(false);
    expect(c1.carryRem).toBe(0);
    expect(c1.prevDab).toBeUndefined();

    // 0 ダブ微小移動（1/256 px 未満ステップ）でも prevDab は前回確定ダブ [100*256, 100*256] を保持する
    pushB.add([100 * 256 + 10, 100 * 256]);
    const c2 = pushB.takeChunk()!;
    expect(c2.skipFirst).toBe(true);
    expect(c2.carryRem).toBeGreaterThanOrEqual(0);
    expect(c2.carryRem).toBeLessThan(step);
    expect(c2.prevDab).toEqual({ x: 100 * 256, y: 100 * 256 });

    // さらに微小移動しても lastDab が失われず prevDab が同一のまま維持される
    pushB.add([100 * 256 + 20, 100 * 256]);
    const c3 = pushB.takeChunk()!;
    expect(c3.skipFirst).toBe(true);
    expect(c3.prevDab).toEqual({ x: 100 * 256, y: 100 * 256 });

    // 非 push モード（bloat / pinch / twirlCw / twirlCcw / reconstruct）は skipFirst=true でも prevDab を絶対に出さない
    for (const tool of ['bloat', 'pinch', 'twirlCw', 'twirlCcw', 'reconstruct'] as const) {
      const b = new LiquifyStreamBuilder({
        tool,
        size: 72,
        hardness: 50,
        strength: 60,
        spacing: 15,
      });
      b.start([50 * 256, 50 * 256]);
      expect(b.takeChunk()?.prevDab).toBeUndefined();
      b.add([80 * 256, 50 * 256]);
      const cont = b.takeChunk()!;
      expect(cont.skipFirst).toBe(true);
      expect(cont.carryRem).toBeGreaterThanOrEqual(0);
      expect(cont.carryRem).toBeLessThan(step);
      expect(cont.prevDab).toBeUndefined();
    }
  });

  it('T7: Y 下部カプセル 5 ツール・［詳細 ▾］・[ / ] 5 帯域適応刻み・⇧[ / ⇧] 硬さ ±10%・BrushCursorOverlay 円＋破線核／クロスヘア切替', async () => {
    await openTestDoc(null, []);
    act(() => {
      useImageStore.setState({ selection: makeActiveSelection() });
      selectTool('liquify');
    });

    const { container, rerender } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <BrushCursorOverlay pointer={{ x: 100, y: 100 }} panning={false} />
        <ToolSettings />
      </div>,
    );

    // 下部カプセルに 5 ツールアイコンセグメント＋大きさ＋強さ＋詳細＋選択あり時のオーバーレイトグル
    const seg = screen.getByRole('group', { name: t.transform.liquifyToolsLabel });
    expect(within(seg).getAllByRole('button')).toHaveLength(5);
    expect(screen.getByRole('button', { name: t.selection.overlayLabel })).toBeInTheDocument();

    // 渦ボタン切替＋詳細ポップオーバーで反時計・透明・標準フィルタ切替
    fireEvent.click(within(seg).getByRole('button', { name: t.transform.liquifySubtools.twirl }));
    expect(useToolStore.getState().liquifySubtool).toBe('twirl');

    fireEvent.click(screen.getByRole('button', { name: t.transform.liquifyDetailTitle }));
    const dialog = screen.getByRole('dialog', { name: t.transform.liquifyDetailTitle });
    fireEvent.click(within(dialog).getByRole('button', { name: t.transform.liquifyTwirlCcw }));
    expect(useToolStore.getState().liquifyTwirlDir).toBe('ccw');
    fireEvent.change(within(dialog).getByLabelText(t.transform.liquifyEdge), {
      target: { value: 'transparent' },
    });
    expect(useToolStore.getState().liquifyEdge).toBe('transparent');
    fireEvent.change(within(dialog).getByLabelText(t.transform.perspFilterLabel), {
      target: { value: 'bilinear' },
    });
    expect(useToolStore.getState().liquifyFilter).toBe('bilinear');
    // まだ image.liquify ノードが無いので［すべてリセット］は無効
    expect(
      within(dialog).getByRole('button', { name: t.transform.liquifyResetAll }),
    ).toBeDisabled();

    // 詳細ポップオーバーを閉じて舞台へフォーカスを戻す（<select> にフォーカスが残ると [ / ] がフォーム入力へ吸われる）
    act(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    });
    expect(screen.queryByRole('dialog', { name: t.transform.liquifyDetailTitle })).toBeNull();
    (container.querySelector('[data-editor-stage]') as HTMLElement | null)?.focus();

    // [ / ] 5 帯域適応刻み（初期 72 [31..100] → ] で +5 = 77、120 [101..250] → ] で +10 = 130）
    expect(useToolStore.getState().liquifySize).toBe(72);
    act(() => {
      handleEditorKey(new KeyboardEvent('keydown', { key: ']', code: 'BracketRight' }));
    });
    expect(useToolStore.getState().liquifySize).toBe(77);
    act(() => {
      useToolStore.getState().setLiquifySize(120);
      handleEditorKey(new KeyboardEvent('keydown', { key: ']', code: 'BracketRight' }));
    });
    expect(useToolStore.getState().liquifySize).toBe(130);
    // ⇧[ / ⇧] 硬さ ±10%
    expect(useToolStore.getState().liquifyHardness).toBe(50);
    act(() => {
      handleEditorKey(
        new KeyboardEvent('keydown', { key: '}', code: 'BracketRight', shiftKey: true }),
      );
    });
    expect(useToolStore.getState().liquifyHardness).toBe(60);

    // BrushCursorOverlay：size=72, hardness=60 → 円＋内側破線核
    act(() => {
      useToolStore.getState().setLiquifySize(72);
    });
    rerender(
      <div data-editor-stage="" tabIndex={-1}>
        <BrushCursorOverlay pointer={{ x: 100, y: 100 }} panning={false} />
        <ToolSettings />
      </div>,
    );
    const svg = container.querySelector('[data-brush-cursor="ring"]');
    expect(svg).not.toBeNull();
    expect(svg?.querySelector('[data-brush-core="true"]')).not.toBeNull();

    // 直径 < 6px → crosshair フォールバック
    act(() => {
      useToolStore.getState().setLiquifySize(4);
    });
    rerender(
      <div data-editor-stage="" tabIndex={-1}>
        <BrushCursorOverlay pointer={{ x: 100, y: 100 }} panning={false} />
        <ToolSettings />
      </div>,
    );
    expect(container.querySelector('[data-brush-cursor="crosshair"]')).not.toBeNull();

    // 遠近の補正中はブラシカーソル非表示
    act(() => {
      startPerspective();
    });
    rerender(
      <div data-editor-stage="" tabIndex={-1}>
        <BrushCursorOverlay pointer={{ x: 100, y: 100 }} panning={false} />
        <ToolSettings />
      </div>,
    );
    expect(container.querySelector('[data-brush-cursor]')).toBeNull();
  });

  it('T8: 単一 in-flight 合流・pointerup 共有 FIFO 終了ゲート・Esc/window blur 0 汚染取消・［すべてリセット］1 回の Undo', async () => {
    const liquifyNode: EditNodeDto = {
      id: 77,
      op: 'image.liquify',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: { strokes: [], filter: 'lanczos3', edge: 'clamp' },
      log: { field: 'strokes', count: 2 },
    };
    await openTestDoc(null, [liquifyNode]);
    act(() => {
      selectTool('liquify');
    });

    // 1) 単一 in-flight 合流 + pointerup FIFO 終了ゲート
    const resolvers: ((r: EditStepResultDto) => void)[] = [];
    vi.mocked(stepEdit).mockImplementation(
      () =>
        new Promise<EditStepResultDto>((r) => {
          resolvers.push(r);
        }),
    );

    act(() => {
      expect(liquifyStreamStart([100 * 256, 100 * 256])).toBe(true);
    });
    expect(useImageStore.getState().liquifyStreaming).toBe(true);
    // 1 チャンク目が in-flight の間に移動を 2 回追加する → まだ 2 回目の stepEdit は飛んでいない
    act(() => {
      liquifyStreamMove([
        [120 * 256, 100 * 256],
        [140 * 256, 100 * 256],
      ]);
    });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(1);

    // 飛行中のまま pointerup (liquifyStreamEnd) → finishingRetouch ゲート起動、さらに後続操作を追加すると FIFO 保留される
    act(() => {
      liquifyStreamEnd();
    });
    expect(useImageStore.getState().liquifyStreaming).toBe(false);
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(1);

    // 1 チャンク目完了 → 末尾チャンク + commitPreview(step) が 1 バッチで飛ぶ
    await act(async () => {
      resolvers.shift()?.(makeStepResult(null, [liquifyNode], { rev: 2, provisional: true }));
      await Promise.resolve();
    });
    await waitFor(() => expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(2));
    const finishBatch = vi.mocked(stepEdit).mock.calls[1]![1] as EditStepDto[];
    expect(finishBatch.some((s) => s.type === 'liquifyStream' && s.stream === true)).toBe(true);
    expect(finishBatch.some((s) => s.type === 'commitPreview' && s.mode === 'step')).toBe(true);

    // 完了させる
    await act(async () => {
      resolvers.shift()?.(makeStepResult(null, [liquifyNode], { rev: 3, provisional: false }));
      await Promise.resolve();
    });

    // 2) EditorCanvas 上でドラッグ中に window blur → 0 汚染 cancelPreview
    mockStepOk([liquifyNode]);
    vi.mocked(stepEdit).mockClear();
    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <ImageTools />
        <EditorCanvas />
        <ToolSettings />
      </div>,
    );
    const canvas = container.querySelector('canvas') as HTMLCanvasElement;
    vi.spyOn(canvas, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      width: 600,
      height: 400,
      right: 600,
      bottom: 400,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    const host = canvas.parentElement as HTMLElement;
    vi.spyOn(host, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      width: 600,
      height: 400,
      right: 600,
      bottom: 400,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });

    fireEvent.pointerDown(canvas, { button: 0, pointerId: 9, clientX: 50, clientY: 50 });
    expect(useImageStore.getState().liquifyStreaming).toBe(true);
    expect(canvas).toHaveAttribute('data-drawing', 'true');
    expect(screen.getByRole('button', { name: t.compare.originalLabel })).toBeDisabled();

    act(() => {
      window.dispatchEvent(new Event('blur'));
    });
    expect(useImageStore.getState().liquifyStreaming).toBe(false);
    await waitFor(() =>
      expect(flattenSentSteps().some((s) => s.type === 'cancelPreview')).toBe(true),
    );
    expect(cancelLiquifyStream()).toBe(false);

    // 3) ［すべてリセット］→ 1 回の Undo で setParam(strokes: []) を送出
    vi.mocked(stepEdit).mockClear();
    expect(liquifyTargetNodes(null, useEditorStore.getState().doc, null)).toEqual([77]);
    act(() => {
      expect(resetLiquifyForCurrentTarget()).toBe(true);
    });
    await waitFor(() =>
      expect(
        flattenSentSteps().some(
          (s) =>
            s.type === 'commit' &&
            s.mode === 'step' &&
            s.edit.type === 'setParam' &&
            s.edit.node === 77 &&
            s.edit.key === 'strokes' &&
            Array.isArray(s.edit.value) &&
            s.edit.value.length === 0,
        ),
      ).toBe(true),
    );
  });

  it('T9: ゆがみ対象判定（通過グループ／調整／ロック／非表示／複数フレーム拒否、分離グループ＆Indexed8 許可）', async () => {
    const passGroup = makeLayer(10, { kind: 'passThroughGroup' });
    const adjLayer = makeLayer(11, { kind: 'adjustment', opNode: 110, opName: 'color.exposure' });
    const lockedLayer = makeLayer(12, { kind: 'pixel', locked: true });
    const hiddenLayer = makeLayer(13, { kind: 'pixel', visible: false });
    const isoGroup = makeLayer(14, { kind: 'isolatedGroup' });
    const tree = makeTree([passGroup, adjLayer, lockedLayer, hiddenLayer, isoGroup]);
    const nodes: EditNodeDto[] = [
      {
        id: 10,
        op: 'layer.blend',
        v: 2,
        enabled: true,
        inputs: [{ from: 'input', id: 0 }],
        params: {},
        log: null,
      },
    ];
    await openTestDoc(tree, nodes);

    const doc = useEditorStore.getState().doc;
    expect(resolveLiquifyTarget(tree, doc, 10)).toEqual({ ok: false, reason: 'passThrough' });
    expect(resolveLiquifyTarget(tree, doc, 11)).toEqual({ ok: false, reason: 'adjustment' });
    expect(resolveLiquifyTarget(tree, doc, 12)).toEqual({ ok: false, reason: 'locked' });
    expect(resolveLiquifyTarget(tree, doc, 13)).toEqual({ ok: false, reason: 'hidden' });
    expect(resolveLiquifyTarget(tree, doc, 14)).toEqual({
      ok: true,
      target: { type: 'layer', node: 14 },
    });

    // ロックレイヤーへ直接描画しようとすると日本語通知が出て開始しない
    act(() => {
      selectLayer(12);
      expect(liquifyStreamStart([50 * 256, 50 * 256])).toBe(false);
    });
    expect(useNoticeStore.getState().message).toBe(t.transform.liquifyLockedBlocked);
    closeEditor();

    // Indexed8 単コマ画像でもゆがみ許可（自動 Rgba8 昇格）
    await openTestDoc(null, [], { viewOverrides: { format: 'indexed8' } });
    act(() => {
      selectTool('liquify');
      expect(liquifyStreamStart([20 * 256, 20 * 256])).toBe(true);
    });
    expect(useToolStore.getState().tool).toBe('liquify');
    act(() => {
      cancelLiquifyStream();
    });
    closeEditor();

    // 複数フレーム画像ではゆがみ拒否
    await openTestDoc(null, [], {
      sourceOverrides: { frames: 4 },
      viewOverrides: {
        frames: [
          { index: 0, x: 0, y: 0, w: 600, h: 400, durationMs: 100 },
          { index: 1, x: 0, y: 0, w: 600, h: 400, durationMs: 100 },
        ],
      },
    });
    act(() => {
      selectTool('liquify');
    });
    expect(useNoticeStore.getState().message).toBe(t.transform.framesUnavailable);
  });
});

// ============================================================================
// 3. SpaceMap::Reset 2 層通知（右パネル両タブ警告＋初回確定トースト＋英語識別子ゼロ）
// ============================================================================
describe('M24 段 6：SpaceMap::Reset 2 層通知 UI', () => {
  it('T10: 素材設定あり画像で親メインチェーン確定 false → true 時のみトースト 1 回・レイヤー／操作両タブ警告表示・英語識別子ゼロ', async () => {
    const pixelLayer = makeLayer(10, { kind: 'pixel' });
    const tree = makeTree([pixelLayer]);
    const nodes: EditNodeDto[] = [
      {
        id: 10,
        op: 'layer.blend',
        v: 2,
        enabled: true,
        inputs: [{ from: 'input', id: 0 }],
        params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
        log: null,
      },
    ];
    await openTestDoc(tree, nodes, { assetSettings: true });
    // spaceReset が false のうちは不要な getAsset IPC を発火しない
    expect(vi.mocked(getAsset)).not.toHaveBeenCalled();
    expect(useImageStore.getState().hasAssetSettings).toBeNull();

    const { container } = render(
      <div>
        <ImageLayersPanel />
        <ImageOps />
      </div>,
    );

    // 初期状態（spaceReset: false）では警告ボックスもトーストも出ない
    expect(container.querySelector('[data-space-reset-warning="true"]')).toBeNull();
    expect(useNoticeStore.getState().message).toBeNull();

    // 仮プレビュー（provisional: true, spaceReset: true）では遅延 getAsset のみ動き、トーストは出さない
    let rev = 2;
    vi.mocked(stepEdit).mockImplementationOnce(async () =>
      makeStepResult(tree, nodes, {
        rev: rev++,
        provisional: true,
        viewOverrides: { spaceReset: true },
      }),
    );
    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 20 });
    });
    await waitFor(() => expect(useImageStore.getState().view?.spaceReset).toBe(true));
    await waitFor(() => expect(useImageStore.getState().hasAssetSettings).toBe(true));
    expect(vi.mocked(getAsset)).toHaveBeenCalledTimes(1);
    expect(useNoticeStore.getState().message).toBeNull();

    // 確定した編集操作（provisional: false, spaceReset: false → true）でトーストがちょうど 1 回発火
    vi.mocked(stepEdit).mockImplementationOnce(async () =>
      makeStepResult(tree, nodes, {
        rev: rev++,
        provisional: false,
        viewOverrides: { spaceReset: true },
      }),
    );
    act(() => {
      confirmPerspective();
    });
    await waitFor(() =>
      expect(useNoticeStore.getState().message).toBe(t.transform.spaceResetToast),
    );

    // 2 回目の確定ではトーストを再発火しない
    act(() => {
      useNoticeStore.getState().clear();
    });
    vi.mocked(stepEdit).mockImplementationOnce(async () =>
      makeStepResult(tree, nodes, {
        rev: rev++,
        provisional: false,
        viewOverrides: { spaceReset: true },
      }),
    );
    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 10 });
    });
    await waitFor(() => expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(3));
    expect(useNoticeStore.getState().message).toBeNull();

    // 右パネル「レイヤー」タブの控えめな警告ボックスが表示される
    const warnBox = container.querySelector('[data-space-reset-warning="true"]') as HTMLElement;
    expect(warnBox).not.toBeNull();
    expect(warnBox).toHaveAttribute('role', 'status');
    expect(warnBox.textContent).toContain(t.transform.spaceResetPanelTitle);

    // 右パネル「操作」タブへ切り替えると extraWarnings に自然な日本語警告が表示される
    act(() => {
      useImageStore.setState({ rightTab: 'ops' });
    });
    await waitFor(() =>
      expect(screen.getByText(t.transform.spaceResetOpsWarning)).toBeInTheDocument(),
    );

    // T12：画面文言・トーストに英語／Rust 内部識別子が一切混入していない
    const allUiText = [
      warnBox.textContent ?? '',
      t.transform.spaceResetOpsWarning,
      t.transform.spaceResetToast,
    ].join('\n');
    expect(allUiText).not.toMatch(
      /SpaceMap|MetadataDropped|AssetSettings|Liquify|Perspective|Reset/,
    );
  });

  it('T11: 通常写真（素材設定なし）・単体レイヤーブランチ変形（spaceReset=false）・既存下書き再オープンではトースト／警告を出さない', async () => {
    // 1) 通常写真（assetSettings: false）で spaceReset=true を確定 → トースト・警告ゼロ
    await openTestDoc(null, [], { assetSettings: false });
    let rev = 2;
    vi.mocked(stepEdit).mockImplementation(async (_session, steps) => {
      const provisional = steps.some(
        (st) => st.type === 'applyPerspective' && st.commitMode === 'preview',
      );
      return makeStepResult(null, [], {
        rev: rev++,
        provisional,
        viewOverrides: { spaceReset: true },
      });
    });
    const { container, unmount } = render(
      <div>
        <ImageLayersPanel />
        <ImageOps />
      </div>,
    );
    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 10 });
      confirmPerspective();
    });
    await waitFor(() => expect(useImageStore.getState().view?.spaceReset).toBe(true));
    await waitFor(() => expect(useImageStore.getState().hasAssetSettings).toBe(false));
    expect(useNoticeStore.getState().message).toBeNull();
    expect(container.querySelector('[data-space-reset-warning="true"]')).toBeNull();
    expect(screen.queryByText(t.transform.spaceResetOpsWarning)).toBeNull();
    unmount();
    closeEditor();

    // 2) 素材設定ありでも起動時すでに spaceReset=true（既存下書き再オープン）ならトーストを出さない
    await openTestDoc(null, [], { assetSettings: true, viewOverrides: { spaceReset: true } });
    await waitFor(() => expect(useImageStore.getState().hasAssetSettings).toBe(true));
    expect(useNoticeStore.getState().message).toBeNull();
    closeEditor();

    // 3) getAsset が遅延解決しても初回確定でトーストが 1 回発火する
    let resolveAsset!: (v: AssetDto) => void;
    vi.mocked(getAsset).mockImplementationOnce(
      () =>
        new Promise<AssetDto>((r) => {
          resolveAsset = r;
        }),
    );
    vi.mocked(openEdit).mockResolvedValueOnce(makeOpened(null, []));
    let rev3 = 2;
    vi.mocked(stepEdit).mockImplementation(async (_session, steps) => {
      const provisional = steps.some(
        (st) => st.type === 'applyPerspective' && st.commitMode === 'preview',
      );
      return makeStepResult(null, [], {
        rev: rev3++,
        provisional,
        viewOverrides: { spaceReset: true },
      });
    });
    vi.mocked(viewEdit).mockResolvedValue(makeStepResult(null, []));
    openEditor(makeItem(2));
    await waitFor(() => expect(useEditorStore.getState().phase).toBe('open'));
    expect(useImageStore.getState().hasAssetSettings).toBeNull();

    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 15 });
      confirmPerspective();
    });
    await waitFor(() => expect(useImageStore.getState().view?.spaceReset).toBe(true));
    expect(useNoticeStore.getState().message).toBeNull();

    await act(async () => {
      resolveAsset(makeAssetDto(true));
      await Promise.resolve();
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(useNoticeStore.getState().message).toBe(t.transform.spaceResetToast),
    );
  });

  it('T12: getAsset 解決前の Undo による遅延トースト抑止・単体レイヤーブランチ変形（spaceReset=false）非発火・狭窓 --capsule-dodge-bottom 連動', async () => {
    // 1) 遅延 getAsset 解決前に spaceReset=false へ戻されたら古いトーストを発火しない
    let resolveAsset!: (v: AssetDto) => void;
    vi.mocked(getAsset).mockImplementationOnce(
      () =>
        new Promise<AssetDto>((r) => {
          resolveAsset = r;
        }),
    );
    vi.mocked(openEdit).mockResolvedValueOnce(makeOpened(null, []));
    vi.mocked(stepEdit)
      .mockResolvedValueOnce(
        makeStepResult(null, [], {
          rev: 2,
          provisional: true,
          viewOverrides: { spaceReset: true },
        }),
      )
      .mockResolvedValueOnce(
        makeStepResult(null, [], {
          rev: 3,
          provisional: false,
          viewOverrides: { spaceReset: true },
        }),
      )
      .mockResolvedValueOnce(
        makeStepResult(null, [], {
          rev: 4,
          provisional: false,
          viewOverrides: { spaceReset: false },
        }),
      );
    vi.mocked(viewEdit).mockResolvedValue(makeStepResult(null, []));
    openEditor(makeItem(3));
    await waitFor(() => expect(useEditorStore.getState().phase).toBe('open'));

    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 20 });
      confirmPerspective();
    });
    await waitFor(() => expect(useImageStore.getState().view?.spaceReset).toBe(true));

    // 解決前に Undo で spaceReset=false へ戻す
    act(() => {
      editorUndo();
    });
    await waitFor(() => expect(useImageStore.getState().view?.spaceReset).toBe(false));

    await act(async () => {
      resolveAsset(makeAssetDto(true));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useNoticeStore.getState().message).toBeNull();
    closeEditor();

    // 2) 単体レイヤーブランチ変形（spaceReset=false のまま）は assetSettings ありでも警告・トーストを出さない
    const layerTree = makeTree([makeLayer(10, { kind: 'pixel' })]);
    await openTestDoc(layerTree, [], { assetSettings: true });
    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <ImageLayersPanel />
        <ImageOps />
        <ToolSettings />
      </div>,
    );
    expect(container.querySelector('[data-space-reset-warning="true"]')).toBeNull();
    expect(screen.queryByText(t.transform.spaceResetOpsWarning)).toBeNull();
    expect(useNoticeStore.getState().message).toBeNull();

    // 3) 狭窓（960×600）：perspective モード切替時に --capsule-dodge-bottom が更新される
    const stage = container.querySelector('[data-editor-stage]') as HTMLElement;
    const cap = container.querySelector('[data-editor-capsule]') as HTMLElement;
    vi.spyOn(stage, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      width: 590,
      height: 550,
      right: 590,
      bottom: 550,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    vi.spyOn(cap, 'getBoundingClientRect').mockReturnValue({
      left: 40,
      top: 410,
      width: 500,
      height: 86,
      right: 540,
      bottom: 496,
      x: 40,
      y: 410,
      toJSON: () => ({}),
    });
    act(() => {
      startPerspective();
    });
    expect(stage.style.getPropertyValue('--capsule-dodge-bottom')).toBe('148px');
    act(() => {
      switchPerspectiveMode('quad');
    });
    expect(stage.style.getPropertyValue('--capsule-dodge-bottom')).toBe('148px');
  });
});

// ============================================================================
// 4. Round-1 監査回帰テスト（C1・M1・M2・m1・m2・Major 1〜3）
// ============================================================================
describe('M24 段 6：Round-1 監査回帰テスト', () => {
  it('T13 (C1): 既存変形済み image.perspective の quad 再編集・sliders→quad 切替で未変形応答到着までピン非表示＆矢印抑止し、到着後に正確な未変形寸法で確定する（失敗時は安全解除）', async () => {
    // 1) 既存有効ノード（入力 600×400 → 出力 360×240 に crop 済み）を quad で再編集
    const warpedPersp: EditNodeDto = {
      id: 42,
      op: 'image.perspective',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: {
        mode: 'quad',
        vertical: 0,
        horizontal: 0,
        aspect: 0,
        quad: [
          [0.1, 0.1],
          [0.9, 0.1],
          [0.9, 0.9],
          [0.1, 0.9],
        ],
        canvas: 'crop',
        filter: 'lanczos3',
      },
      log: null,
    };
    await openTestDoc(null, [warpedPersp], {
      viewOverrides: { fullWidth: 360, fullHeight: 240, width: 360, height: 240 },
    });

    let resolveUnwarped!: (r: EditStepResultDto) => void;
    vi.mocked(stepEdit).mockImplementationOnce(
      () =>
        new Promise<EditStepResultDto>((r) => {
          resolveUnwarped = r;
        }),
    );

    const { container, unmount } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <PerspectiveOverlay />
      </div>,
    );

    act(() => {
      expect(startPerspective(42)).toBe(true);
    });
    // 未変形応答の到着前：quadBounds === null、オーバーレイ非表示、矢印微調整は false で抑止
    expect(useImageStore.getState().perspective?.quadBounds).toBeNull();
    expect(container.querySelector('[data-persp-overlay="quad"]')).toBeNull();
    expect(nudgePerspective('ArrowRight', true)).toBe(false);
    expect(useImageStore.getState().perspective?.quad[0][0]).toBe(0.1);

    // 未変形 600×400 の応答到着で quadBounds 確定・オーバーレイ表示・矢印は 10/600 基準（10/360 ではない）
    await act(async () => {
      resolveUnwarped(
        makeStepResult(null, [warpedPersp], {
          rev: 2,
          provisional: true,
          viewOverrides: { fullWidth: 600, fullHeight: 400, width: 600, height: 400 },
        }),
      );
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(useImageStore.getState().perspective?.quadBounds).toEqual({ w: 600, h: 400 }),
    );
    expect(container.querySelector('[data-persp-overlay="quad"]')).not.toBeNull();
    act(() => {
      expect(nudgePerspective('ArrowRight', true)).toBe(true);
    });
    expect(useImageStore.getState().perspective?.quad[0][0]).toBeCloseTo(0.1 + 10 / 600, 6);
    unmount();
    closeEditor();

    // 2) 新規ノード sliders（仮更新 360×240 適用済み）→ quad 切替：cancelPreview 応答待ち中はピン非表示、600×400 到着後に表示
    await openTestDoc(null, []);
    vi.mocked(stepEdit).mockResolvedValueOnce(
      makeStepResult(null, [], {
        rev: 2,
        provisional: true,
        viewOverrides: { fullWidth: 360, fullHeight: 240, width: 360, height: 240 },
      }),
    );
    let resolveCancel!: (r: EditStepResultDto) => void;
    vi.mocked(stepEdit).mockImplementationOnce(
      () =>
        new Promise<EditStepResultDto>((r) => {
          resolveCancel = r;
        }),
    );
    const { container: c2, unmount: unmount2 } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <PerspectiveOverlay />
      </div>,
    );
    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 25 });
    });
    await waitFor(() => expect(useImageStore.getState().view?.fullWidth).toBe(360));
    act(() => {
      switchPerspectiveMode('quad');
    });
    expect(useImageStore.getState().perspective?.quadBounds).toBeNull();
    expect(c2.querySelector('[data-persp-overlay="quad"]')).toBeNull();
    expect(nudgePerspective('ArrowRight', false)).toBe(false);

    await act(async () => {
      resolveCancel(
        makeStepResult(null, [], {
          rev: 3,
          provisional: false,
          viewOverrides: { fullWidth: 600, fullHeight: 400, width: 600, height: 400 },
        }),
      );
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(useImageStore.getState().perspective?.quadBounds).toEqual({ w: 600, h: 400 }),
    );
    expect(c2.querySelector('[data-persp-overlay="quad"]')).not.toBeNull();
    unmount2();
    closeEditor();

    // 3) 未変形リクエスト失敗（reject）時は変形済み画面にピンを残さずセッション安全終了
    await openTestDoc(null, [warpedPersp], {
      viewOverrides: { fullWidth: 360, fullHeight: 240, width: 360, height: 240 },
    });
    vi.mocked(stepEdit).mockRejectedValueOnce(new Error('network fail'));
    act(() => {
      expect(startPerspective(42)).toBe(true);
    });
    await waitFor(() => expect(useImageStore.getState().perspective).toBeNull());
    expect(useToolStore.getState().tool).not.toBe('perspective');
  });

  it('T14 (M1/m2/Major 2/Major 3): lostpointercapture ロールバック・右クリック抑止・SelectionOverlay 非表示・WAI-ARIA group＆<span> ピン', async () => {
    await openTestDoc(null, []);
    act(() => {
      useImageStore.setState({ selection: makeActiveSelection() });
    });
    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <SelectionOverlay />
        <PerspectiveOverlay />
      </div>,
    );

    const selCanvas = container.querySelector('[data-selection-overlay]') as HTMLElement;
    expect(selCanvas).not.toHaveAttribute('data-suppressed');

    act(() => {
      startPerspective();
      switchPerspectiveMode('quad');
    });
    // Major 2：遠近の補正中は SelectionOverlay が抑止される
    expect(selCanvas).toHaveAttribute('data-suppressed', 'true');

    // Major 3：role="group" + aria-label(perspOverlayQuad) + 4 ピンが <span>（role="button" でない）
    const overlay = screen.getByRole('group', { name: t.transform.perspOverlayQuad });
    expect(overlay).toHaveAttribute('data-persp-overlay', 'quad');
    const pins = overlay.querySelectorAll('[data-persp-pin]');
    expect(pins).toHaveLength(4);
    pins.forEach((pin, idx) => {
      expect(pin.tagName).toBe('SPAN');
      expect(pin.getAttribute('role')).toBeNull();
      expect(pin.getAttribute('title')).toBe(t.transform.perspPinLabel(String(idx + 1)));
    });

    vi.spyOn(overlay, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      width: 600,
      height: 400,
      right: 600,
      bottom: 400,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    const pin0 = pins[0] as HTMLElement;

    // m2：右クリックメニュー抑止
    const ctxEv = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
    overlay.dispatchEvent(ctxEv);
    expect(ctxEv.defaultPrevented).toBe(true);

    // M1：ドラッグ中の予期せぬ lostpointercapture は確定させずロールバック（セッション維持）
    fireEvent.pointerDown(pin0, { button: 0, pointerId: 11, clientX: 0, clientY: 0 });
    fireEvent.pointerMove(overlay, { pointerId: 11, clientX: 90, clientY: 60 });
    expect(useImageStore.getState().perspective?.quad[0][0]).toBeCloseTo(0.15, 3);
    fireEvent.lostPointerCapture(overlay, { pointerId: 11 });
    expect(useImageStore.getState().perspective).not.toBeNull();
    expect(useImageStore.getState().perspective?.quad[0]).toEqual([0, 0]);

    // 正常 pointerUp → lostPointerCapture では確定値を維持
    fireEvent.pointerDown(pin0, { button: 0, pointerId: 12, clientX: 0, clientY: 0 });
    fireEvent.pointerMove(overlay, { pointerId: 12, clientX: 60, clientY: 40 });
    fireEvent.pointerUp(overlay, { pointerId: 12 });
    fireEvent.lostPointerCapture(overlay, { pointerId: 12 });
    expect(useImageStore.getState().perspective?.quad[0][0]).toBeCloseTo(0.1, 3);

    // 遠近の補正終了で SelectionOverlay の抑止が解除される
    act(() => {
      cancelPerspective();
    });
    expect(selCanvas).not.toHaveAttribute('data-suppressed');
  });

  it('T15 (M2): ClippedBase・背景 SelectionTransform 越し・平坦ロックノードでの liquifyTargetNodes / ［すべてリセット］', async () => {
    // 1) ClippedBase + 背景 SelectionTransform 後続のレイヤー文書
    //   Input(0) -> bgLiq(50) -> bgSelTx(51, role=selectionTransform) -> outerBase(100, over, inputs=[51, atopChild(102)])
    //   ClippedBase 内側: l0Blank(99) -> l0Liq(90) -> l0SelTx(91, role=selectionTransform) -> l0Place(101, over, inputs=[99, 91]) -> atopChild(102, atop, inputs=[101, 95])
    const nodes: EditNodeDto[] = [
      {
        id: 50,
        op: 'image.liquify',
        v: 1,
        enabled: true,
        inputs: [{ from: 'input', id: 0 }],
        params: { strokes: [], filter: 'lanczos3', edge: 'clamp' },
        log: { field: 'strokes', count: 2 },
      },
      {
        id: 51,
        op: 'layer.blend',
        v: 2,
        enabled: true,
        inputs: [
          { from: 'node', id: 50 },
          { from: 'node', id: 50 },
        ],
        params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'mix' },
        log: null,
        meta: { role: 'selectionTransform' },
      },
      {
        id: 90,
        op: 'image.liquify',
        v: 1,
        enabled: true,
        inputs: [{ from: 'input', id: 1 }],
        params: { strokes: [], filter: 'lanczos3', edge: 'clamp' },
        log: { field: 'strokes', count: 3 },
      },
      {
        id: 91,
        op: 'layer.blend',
        v: 2,
        enabled: true,
        inputs: [
          { from: 'node', id: 90 },
          { from: 'node', id: 90 },
        ],
        params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'mix' },
        log: null,
        meta: { role: 'selectionTransform' },
      },
      {
        id: 101,
        op: 'layer.blend',
        v: 2,
        enabled: true,
        inputs: [
          { from: 'node', id: 99 },
          { from: 'node', id: 91 },
        ],
        params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
        log: null,
      },
      {
        id: 102,
        op: 'layer.blend',
        v: 2,
        enabled: true,
        inputs: [
          { from: 'node', id: 101 },
          { from: 'input', id: 2 },
        ],
        params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'atop' },
        log: null,
      },
      {
        id: 100,
        op: 'layer.blend',
        v: 2,
        enabled: true,
        inputs: [
          { from: 'node', id: 51 },
          { from: 'node', id: 102 },
        ],
        params: { mode: 'normal', opacity: 1, offset: { x: 0, y: 0 }, composite: 'over' },
        log: null,
      },
    ];
    const baseLayer = makeLayer(100, {
      kind: 'pixel',
      clippedBase: true,
      indexInChain: 0,
      liquifyNode: null,
    });
    const clipLayer = makeLayer(102, {
      kind: 'pixel',
      clipped: true,
      parent: 100,
      chain: { type: 'clip', node: 100 },
      indexInChain: 0,
    });
    // rootLiquifyNode 等が SelectionTransform の後ろにあるためすべて null の状態でも辿れること
    const tree = makeTree([baseLayer, clipLayer], {
      rootLiquifyNode: null,
      rootTransformNode: null,
      rootWarpNode: null,
      rootPaintNode: null,
    });
    await openTestDoc(tree, nodes);

    const doc = useEditorStore.getState().doc;
    // ① ClippedBase レイヤー：atop → L0_place.inputs[1] → SelectionTransform 越しに 90 を検出＆リセット
    expect(liquifyTargetNodes(tree, doc, 100)).toEqual([90]);
    // ② 背景ターゲット：firstRoot(100).inputs[0] → SelectionTransform(51) 越しに 50 を検出
    expect(liquifyTargetNodes(tree, doc, null)).toEqual([50]);

    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectLayer(100);
      expect(resetLiquifyForCurrentTarget()).toBe(true);
    });
    await waitFor(() =>
      expect(
        flattenSentSteps().some(
          (s) =>
            s.type === 'commit' &&
            s.mode === 'step' &&
            s.edit.type === 'setParam' &&
            s.edit.node === 90 &&
            s.edit.key === 'strokes',
        ),
      ).toBe(true),
    );
    closeEditor();

    // ③ 平坦文書：ロック済み image.liquify（81）は除外し、非ロック（80）のみ対象とする
    const flatNodes: EditNodeDto[] = [
      {
        id: 80,
        op: 'image.liquify',
        v: 1,
        enabled: true,
        inputs: [{ from: 'input', id: 0 }],
        params: { strokes: [], filter: 'lanczos3', edge: 'clamp' },
        log: { field: 'strokes', count: 1 },
      },
      {
        id: 81,
        op: 'image.liquify',
        v: 1,
        enabled: true,
        inputs: [{ from: 'node', id: 80 }],
        params: { strokes: [], filter: 'lanczos3', edge: 'clamp' },
        log: { field: 'strokes', count: 1 },
        meta: { locked: true },
      },
    ];
    await openTestDoc(null, flatNodes);
    expect(liquifyTargetNodes(null, useEditorStore.getState().doc, null)).toEqual([80]);
  });

  it('T16 (m1/Major 1): Commit→Undo→仮プレビュー中の遅延 getAsset 解決でトースト非発火・Liquify 大きさ非表示 px＋アクセシブル名・4 点案内 11px', async () => {
    // 1) m1：Commit(spaceReset=true, getAsset 待機) → Undo(spaceReset=false) → 新規 sliders 仮プレビュー(provisional=true, spaceReset=true)
    //    中に getAsset が返っても prevCommittedSpaceReset===false のためトーストを出さない
    let resolveAsset!: (v: AssetDto) => void;
    vi.mocked(getAsset).mockImplementationOnce(
      () =>
        new Promise<AssetDto>((r) => {
          resolveAsset = r;
        }),
    );
    vi.mocked(openEdit).mockResolvedValueOnce(makeOpened(null, []));
    vi.mocked(stepEdit)
      .mockResolvedValueOnce(
        makeStepResult(null, [], {
          rev: 2,
          provisional: true,
          viewOverrides: { spaceReset: true },
        }),
      )
      .mockResolvedValueOnce(
        makeStepResult(null, [], {
          rev: 3,
          provisional: false,
          viewOverrides: { spaceReset: true },
        }),
      )
      .mockResolvedValueOnce(
        makeStepResult(null, [], {
          rev: 4,
          provisional: false,
          viewOverrides: { spaceReset: false },
        }),
      )
      .mockResolvedValueOnce(
        makeStepResult(null, [], {
          rev: 5,
          provisional: true,
          viewOverrides: { spaceReset: true },
        }),
      );
    vi.mocked(viewEdit).mockResolvedValue(makeStepResult(null, []));
    openEditor(makeItem(9));
    await waitFor(() => expect(useEditorStore.getState().phase).toBe('open'));

    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 20 });
      confirmPerspective();
    });
    await waitFor(() => expect(useImageStore.getState().view?.spaceReset).toBe(true));

    act(() => {
      editorUndo();
    });
    await waitFor(() => expect(useImageStore.getState().view?.spaceReset).toBe(false));

    // 再度 sliders 仮プレビュー（provisional: true, spaceReset: true）中に getAsset が解決
    act(() => {
      startPerspective();
      updatePerspectiveSliders({ vertical: 15 });
    });
    await waitFor(() => expect(useImageStore.getState().view?.spaceReset).toBe(true));

    await act(async () => {
      resolveAsset(makeAssetDto(true));
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useNoticeStore.getState().message).toBeNull();
    closeEditor();

    // 2) Major 1：LiquifyGroup の大きさ欄（視覚 px なし・aria-label=大きさ（px））と PerspectiveGroup 4 点案内
    await openTestDoc(null, []);
    act(() => {
      selectTool('liquify');
    });
    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <ToolSettings />
      </div>,
    );
    const sizeInput = screen.getByLabelText(t.transform.liquifySizeLabel);
    expect(sizeInput).toBeInTheDocument();
    expect(container.textContent).not.toContain('px');

    act(() => {
      startPerspective();
      switchPerspectiveMode('quad');
    });
    expect(screen.getByText(t.transform.perspQuadHint)).toBeInTheDocument();
  });

  it('T17 (R2-C1/R2-C2): finishingRetouch 待機中 sliders→quad の非デッドロック確定、および deferredInFlight 中 sliders→quad→Esc での保留 cancelPreview 保護', async () => {
    // 1) R2-C1：既存有効 image.perspective で finishingRetouch 待機中に sliders 操作→即 quad 切替しても
    //    perspectivePreviewInFlight がリセットされて UNIT_QUAD が送出され quadBounds が確定する
    const warpedPersp: EditNodeDto = {
      id: 42,
      op: 'image.perspective',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: {
        mode: 'sliders',
        vertical: 15,
        horizontal: 0,
        aspect: 0,
        quad: [
          [0, 0],
          [1, 0],
          [1, 1],
          [0, 1],
        ],
        canvas: 'crop',
        filter: 'lanczos3',
      },
      log: null,
    };
    await openTestDoc(null, [warpedPersp], {
      viewOverrides: { fullWidth: 360, fullHeight: 240, width: 360, height: 240 },
    });

    const resolvers1: ((r: EditStepResultDto) => void)[] = [];
    vi.mocked(stepEdit).mockImplementation(
      () =>
        new Promise<EditStepResultDto>((r) => {
          resolvers1.push(r);
        }),
    );

    // liquify 1 チャンク飛行中に pointerup → finishingRetouch ゲートを起動
    act(() => {
      selectTool('liquify');
      expect(liquifyStreamStart([50 * 256, 50 * 256])).toBe(true);
      liquifyStreamEnd();
    });
    expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(1);

    // ゲート待機中のまま既存ノード sliders → 即 sliders→quad 切替（旧実装はここで永久デッドロック）
    act(() => {
      expect(startPerspective(42)).toBe(true);
      updatePerspectiveSliders({ vertical: 30 });
      switchPerspectiveMode('quad');
    });
    expect(useImageStore.getState().perspective?.quadBounds).toBeNull();

    // liquify チャンク 1 完了 → finish(commitPreview) 送出 → finish 完了 → UNIT_QUAD が排出される
    await act(async () => {
      resolvers1.shift()?.(
        makeStepResult(null, [warpedPersp], {
          rev: 2,
          provisional: true,
          viewOverrides: { fullWidth: 360, fullHeight: 240, width: 360, height: 240 },
        }),
      );
      await Promise.resolve();
    });
    await waitFor(() => expect(resolvers1).toHaveLength(1));
    await act(async () => {
      resolvers1.shift()?.(
        makeStepResult(null, [warpedPersp], {
          rev: 3,
          provisional: false,
          viewOverrides: { fullWidth: 360, fullHeight: 240, width: 360, height: 240 },
        }),
      );
      await Promise.resolve();
    });
    await waitFor(() => expect(resolvers1).toHaveLength(1));
    const unitQuadSteps = vi.mocked(stepEdit).mock.calls[2]![1] as EditStepDto[];
    expect(
      unitQuadSteps.some(
        (s) =>
          s.type === 'applyPerspective' &&
          s.commitMode === 'preview' &&
          s.mode === 'quad' &&
          s.node === 42,
      ),
    ).toBe(true);

    // UNIT_QUAD 応答到着で 600×400 が確定する
    await act(async () => {
      resolvers1.shift()?.(
        makeStepResult(null, [warpedPersp], {
          rev: 4,
          provisional: true,
          viewOverrides: { fullWidth: 600, fullHeight: 400, width: 600, height: 400 },
        }),
      );
      await Promise.resolve();
    });
    await waitFor(() =>
      expect(useImageStore.getState().perspective?.quadBounds).toEqual({ w: 600, h: 400 }),
    );
    closeEditor();

    // 2) R2-C2：deferredInFlight 中の sliders→quad→Esc で保留 cancelPreview が誤削除されず確実に Rust へ届く
    await openTestDoc(null, []);
    vi.mocked(stepEdit).mockClear();
    const resolvers2: ((r: EditStepResultDto) => void)[] = [];
    vi.mocked(stepEdit).mockImplementation(
      () =>
        new Promise<EditStepResultDto>((r) => {
          resolvers2.push(r);
        }),
    );

    // finishingRetouch を立てた上で新規 sliders プレビューを保留キューへ投入する
    act(() => {
      selectTool('liquify');
      expect(liquifyStreamStart([40 * 256, 40 * 256])).toBe(true);
      liquifyStreamEnd();
      expect(startPerspective()).toBe(true);
      updatePerspectiveSliders({ vertical: 20 });
    });

    // liquify チャンク 1 → finish 完了で pumpDeferredBatches が sliders プレビューを排出（deferredInFlight=true, perspectiveQueuedDirect=true）
    await act(async () => {
      resolvers2.shift()?.(makeStepResult(null, [], { rev: 2, provisional: true }));
      await Promise.resolve();
    });
    await waitFor(() => expect(resolvers2).toHaveLength(1));
    await act(async () => {
      resolvers2.shift()?.(makeStepResult(null, [], { rev: 3, provisional: false }));
      await Promise.resolve();
    });
    await waitFor(() => expect(resolvers2).toHaveLength(1));
    const slidersSteps = vi.mocked(stepEdit).mock.calls[2]![1] as EditStepDto[];
    expect(slidersSteps.some((s) => s.type === 'applyPerspective' && s.mode === 'sliders')).toBe(
      true,
    );

    // sliders プレビュー飛行中（deferredInFlight=true）に sliders→quad（cancelPreview 保留）→即 Esc
    act(() => {
      switchPerspectiveMode('quad');
      expect(cancelPerspective()).toBe(true);
    });

    // 飛行中 sliders プレビューが完了すると、保護されていた保留 cancelPreview が確実に Rust へ送出される
    await act(async () => {
      resolvers2.shift()?.(makeStepResult(null, [], { rev: 4, provisional: true }));
      await Promise.resolve();
    });
    await waitFor(() => expect(vi.mocked(stepEdit)).toHaveBeenCalledTimes(4));
    const finalSteps = vi.mocked(stepEdit).mock.calls[3]![1] as EditStepDto[];
    expect(finalSteps.some((s) => s.type === 'cancelPreview')).toBe(true);
  });
});
