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
import {
  type ImportedFontDto,
  importSystemFont,
  type LibraryFontDto,
  listLibraryFonts,
  listSystemFonts,
  type SystemFontDto,
} from '../../../ipc/fonts';
import type { ItemSummaryDto } from '../../../ipc/items';
import { markReplayed } from '../../../lib/keys';
import { useNoticeStore } from '../../../stores/noticeStore';
import { handleEditorKey } from '../editorKeys';
import { openEditor } from '../editorKinds';
import { closeEditor, isDocStep, useEditorStore } from '../editorStore';
import { EditorCanvas } from './EditorCanvas';
import { resetFontCatalog } from './fontCatalog';
import { FontPickerPopover } from './FontPickerPopover';
import { ImageFloatingEditor } from './ImageFloatingEditor';
import { ImageLayersPanel } from './ImageLayersPanel';
import {
  addPixelLayer,
  applyFontSelection,
  cancelTextEdit,
  commitTextEdit,
  editorController,
  openFloatingEditor,
  previewLayerText,
  resolveTextLayerFontSlots,
  retouchStreamEnd,
  retouchStreamStart,
  selectAllImage,
  selectLayer,
  selectLayerWithModifiers,
  selectTool,
  startInlineTextEditForLayer,
  startNewInlineTextEdit,
  updateInlineTextParams,
  useImageStore,
} from './imageStore';
import { ImageToolRail } from './ImageToolRail';
import { LayerEditorBody } from './LayerEditorBody';
import { TextInlineOverlay } from './TextInlineOverlay';
import { TextRangeSlider } from './TextRangeSlider';
import { parseTextRenderParams, serializeTextRenderParams } from './textParams';
import { ToolSettings } from './ToolSettings';
import { DEFAULT_TOOLS, parseSettings, useToolStore } from './toolStore';
import { TransformOverlay } from './TransformOverlay';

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
  listLibraryFonts: vi.fn(),
  listSystemFonts: vi.fn(),
  importSystemFont: vi.fn(),
}));

vi.mock('./tiles', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./tiles')>()),
  loadTile: vi.fn(async () => ({ close: vi.fn() })),
}));

const t = editor;

const FONT_HASH_A = 'a'.repeat(64);
const FONT_HASH_B = 'b'.repeat(64);
const FONT_HASH_C = 'c'.repeat(64);
const FONT_HASH_UNSUP = 'd'.repeat(64);

const LIB_FONT_SANS: LibraryFontDto = {
  itemId: 101,
  hash: FONT_HASH_A,
  ext: 'ttf',
  title: 'NotoSansJP-Regular',
  sizeBytes: 420_000,
  family: 'Noto Sans JP',
  style: 'Regular',
  fullName: 'Noto Sans JP Regular',
  postscriptName: 'NotoSansJP-Regular',
  faces: 1,
  variable: true,
  supported: true,
  unsupportedReason: null,
};

const LIB_FONT_TTC: LibraryFontDto = {
  itemId: 102,
  hash: FONT_HASH_B,
  ext: 'ttc',
  title: 'HiraginoSans.ttc',
  sizeBytes: 1_200_000,
  family: 'ヒラギノ角ゴシック',
  style: 'W3',
  fullName: 'ヒラギノ角ゴシック W3',
  postscriptName: 'HiraginoSans-W3',
  faces: 3,
  variable: false,
  supported: true,
  unsupportedReason: null,
};

const LIB_FONT_UNSUP: LibraryFontDto = {
  itemId: 103,
  hash: FONT_HASH_UNSUP,
  ext: 'woff2',
  title: 'WebOnly.woff2',
  sizeBytes: 120_000,
  family: 'WebOnly',
  style: 'Regular',
  fullName: 'WebOnly Regular',
  postscriptName: 'WebOnly-Regular',
  faces: 1,
  variable: false,
  supported: false,
  unsupportedReason: 'WOFF2 形式は文字レイヤー未対応です（TTF / OTF / TTC / WOFF1 に対応）',
};

const SYS_FONT_EXISTING: SystemFontDto = {
  family: 'Noto Sans JP',
  style: 'Regular',
  postscriptName: 'NotoSansJP-Regular',
  path: '/Library/Fonts/NotoSansJP-Regular.ttf',
  faceIndex: 0,
  format: 'ttf',
  supported: true,
  unsupportedReason: null,
};

const SYS_FONT_NEW_MAC: SystemFontDto = {
  family: 'Helvetica Neue',
  style: 'Medium',
  postscriptName: 'HelveticaNeue-Medium',
  path: '/System/Library/Fonts/HelveticaNeue.ttc',
  faceIndex: 2,
  format: 'ttc',
  supported: true,
  unsupportedReason: null,
};

const SYS_FONT_EMOJI_UNSUP: SystemFontDto = {
  family: 'Apple Color Emoji',
  style: 'Regular',
  postscriptName: 'AppleColorEmoji',
  path: '/System/Library/Fonts/Apple Color Emoji.ttc',
  faceIndex: 0,
  format: 'ttc',
  supported: false,
  unsupportedReason: 'カラービットマップ絵文字フォントは文字レイヤー未対応です',
};

function makeItem(
  id = 1,
  w = 800,
  h = 600,
  overrides: Partial<ItemSummaryDto> = {},
): ItemSummaryDto {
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
    hasDownstreamTransform: false,
    textOrigin: null,
    textFontHashes: undefined,
    fixedInput: null,
    standalone: false,
    ...overrides,
  };
}

function makeTextLayer(
  id: number,
  textNode: number,
  overrides: Partial<EditLayerSummaryDto> = {},
): EditLayerSummaryDto {
  return makeLayer(id, {
    kind: 'text',
    name: '見出しテキスト',
    offset: { x: 100, y: 120 },
    width: 240,
    height: 64,
    textNode,
    textOrigin: [0, 0],
    textFontHashes: [FONT_HASH_A],
    ...overrides,
  });
}

function makeTextNode(
  id: number,
  paramOverrides: Partial<ReturnType<typeof parseTextRenderParams>> = {},
): EditNodeDto {
  const params = parseTextRenderParams({
    text: 'こんにちは世界',
    fontSize: 48,
    writingMode: 'horizontal',
    layout: 'point',
    align: 'start',
    ...paramOverrides,
  });
  return {
    id,
    op: 'text.render',
    v: 1,
    enabled: true,
    inputs: [],
    params: serializeTextRenderParams(params),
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
  options: {
    sourceKind?: 'image' | 'frames';
    viewOverrides?: Partial<EditImageView>;
    selection?: EditSelectionDto | null;
    itemOverrides?: Partial<ItemSummaryDto>;
  } = {},
): Promise<void> {
  const tree = layers.length > 0 ? makeTree(layers) : null;
  const isFrames = options.sourceKind === 'frames';
  const initView = makeView(tree, {
    frames: isFrames
      ? [
          { index: 0, x: 0, y: 0, w: 800, h: 600, durationMs: 100 },
          { index: 1, x: 800, y: 0, w: 800, h: 600, durationMs: 100 },
        ]
      : [{ index: 0, x: 0, y: 0, w: 800, h: 600, durationMs: null }],
    ...options.viewOverrides,
  });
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
    session: 'sess-m25-s5',
    itemId: 1,
    baseVersion: 0,
    source: {
      kind: options.sourceKind ?? 'image',
      width: 800,
      height: 600,
      frames: isFrames ? 2 : 1,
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
    view: { type: 'shown', view: makeView(tree, { rev, ...options.viewOverrides }) },
    selection: options.selection ?? null,
  }));
  vi.mocked(stepEdit).mockImplementation(async (_session, steps) => {
    rev++;
    const isPreview = steps.some((s) => s.type === 'updateTextLayer' && s.commitMode === 'preview');
    return {
      status: makeStatus({
        rev,
        head: isPreview ? 1 : rev,
        dirty: !isPreview,
        canUndo: !isPreview,
        provisional: isPreview,
      }),
      doc: docDto,
      created: [],
      rejected: null,
      notices: [],
      view: { type: 'shown', view: makeView(tree, { rev, ...options.viewOverrides }) },
      selection: options.selection ?? null,
    } satisfies EditStepResultDto;
  });
  await act(async () => {
    await openEditor(makeItem(1, 800, 600, options.itemOverrides));
  });
  await waitFor(() => expect(useEditorStore.getState().phase).toBe('open'));
}

function dispatchKey(
  key: string,
  init: KeyboardEventInit & {
    target?: EventTarget | null;
    keyCode?: number;
    replayed?: boolean;
  } = {},
): KeyboardEvent {
  const { target = null, keyCode, replayed = false, ...rest } = init;
  const ev = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...rest });
  if (keyCode !== undefined) {
    Object.defineProperty(ev, 'keyCode', { value: keyCode });
  }
  if (target !== null) {
    Object.defineProperty(ev, 'target', { value: target });
  }
  if (replayed) markReplayed(ev);
  return ev;
}

function attachMockCanvasRect(canvas: HTMLCanvasElement, w = 800, h = 600): void {
  Object.defineProperty(canvas, 'getBoundingClientRect', {
    value: () => ({
      left: 0,
      top: 0,
      right: w,
      bottom: h,
      width: w,
      height: h,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    }),
  });
  const parent = canvas.parentElement;
  if (parent) {
    Object.defineProperty(parent, 'getBoundingClientRect', {
      value: () => ({
        left: 0,
        top: 0,
        right: w,
        bottom: h,
        width: w,
        height: h,
        x: 0,
        y: 0,
        toJSON: () => ({}),
      }),
    });
  }
  const ctrl = editorController();
  if (ctrl) {
    Object.defineProperty(ctrl, 'transform', {
      configurable: true,
      get: () => ({ zoom: 1, ox: 0, oy: 0 }),
    });
    vi.spyOn(ctrl, 'imagePoint').mockImplementation((lx, ly) => [Math.floor(lx), Math.floor(ly)]);
    vi.spyOn(ctrl, 'contains').mockReturnValue(true);
  }
}

beforeEach(() => {
  vi.clearAllMocks();
  resetFontCatalog();
  useNoticeStore.setState({ message: null, action: null });
  useToolStore.setState({ ...DEFAULT_TOOLS });
  vi.mocked(listLibraryFonts).mockResolvedValue([LIB_FONT_SANS, LIB_FONT_TTC, LIB_FONT_UNSUP]);
  vi.mocked(listSystemFonts).mockResolvedValue([
    SYS_FONT_EXISTING,
    SYS_FONT_NEW_MAC,
    SYS_FONT_EMOJI_UNSUP,
  ]);
  vi.mocked(importSystemFont).mockResolvedValue({
    itemId: 201,
    hash: FONT_HASH_C,
    ext: 'ttc',
    alreadyExisted: false,
  } satisfies ImportedFontDto);
});

afterEach(async () => {
  await act(async () => {
    await closeEditor();
  });
  resetFontCatalog();
});

describe('M25 段 5: 左ツールレール 12 枠案 R-A1・ショートカット・設定安全復元', () => {
  it('12 枠（2+3+7・区切り 2 本）・9 組＋3 単体・ドットペン・修正修復 3 セクション・文字単体・図形パス 2 セクションを構成する', async () => {
    await openWith([makeLayer(10)]);
    const { container } = render(<ImageToolRail />);

    const nav = screen.getByRole('navigation', { name: t.tools });
    const slots = nav.querySelectorAll(':scope > button');
    const separators = nav.querySelectorAll(':scope > [role="separator"]');
    expect(slots).toHaveLength(12);
    expect(separators).toHaveLength(2);

    // スロット 1：移動・変形・ナビグループに H（手のひら）を統合（5 項目）
    const transformTrigger = container.querySelector<HTMLButtonElement>(
      'button[data-tool-group="transform"]',
    )!;
    fireEvent.contextMenu(transformTrigger);
    const transformMenu = screen.getByRole('menu');
    expect(within(transformMenu).getAllByRole('menuitemradio')).toHaveLength(5);
    expect(within(transformMenu).getByText(t.toolNames.hand)).toBeTruthy();

    // 筆組：ドットペン (⇧B) 表記
    const brushTrigger = container.querySelector<HTMLButtonElement>(
      'button[data-tool-group="brush"]',
    )!;
    fireEvent.contextMenu(brushTrigger);
    const brushMenu = screen.getByRole('menu');
    expect(within(brushMenu).getByText(t.toolNames.pen)).toBeTruthy();
    expect(t.toolNames.pen).toBe('ドットペン');

    // 修正・修復グループ：3 セクション＋区切り 2 本（計 9 項目）
    const retouchTrigger = container.querySelector<HTMLButtonElement>(
      'button[data-tool-group="retouch"]',
    )!;
    fireEvent.contextMenu(retouchTrigger);
    const retouchMenu = screen.getByRole('menu');
    expect(within(retouchMenu).getAllByRole('menuitemradio')).toHaveLength(9);
    expect(within(retouchMenu).getAllByRole('separator')).toHaveLength(2);

    // 文字 (T) 単体ボタン
    const textBtn = screen.getByRole('button', { name: new RegExp(`^${t.toolNames.text}`) });
    expect(textBtn.dataset.toolGroup).toBeUndefined();

    // 図形・パスグループ：2 セクション＋区切り 1 本（図形 7 種＋ベクターペン P = 8 項目）
    const vectorTrigger = container.querySelector<HTMLButtonElement>(
      'button[data-tool-group="vector"]',
    )!;
    fireEvent.contextMenu(vectorTrigger);
    const vectorMenu = screen.getByRole('menu');
    expect(within(vectorMenu).getAllByRole('menuitemradio')).toHaveLength(8);
    expect(within(vectorMenu).getAllByRole('separator')).toHaveLength(1);
    expect(within(vectorMenu).getByText(t.toolNames.shapeRect)).toBeTruthy();
    expect(within(vectorMenu).getByText(t.toolNames.vectorPen)).toBeTruthy();
  });

  it('複数フレーム画像では H のみ有効で他 4 項目無効・T と図形パスグループが無効化される', async () => {
    await openWith([], [], {
      sourceKind: 'frames',
      itemOverrides: { animated: true, frameCount: 2 },
    });
    const { container } = render(<ImageToolRail />);

    const textBtn = screen.getByRole('button', { name: new RegExp(`^${t.toolNames.text}`) });
    expect(textBtn).toBeDisabled();

    const vectorTrigger = container.querySelector<HTMLButtonElement>(
      'button[data-tool-group="vector"]',
    )!;
    expect(vectorTrigger).toBeDisabled();

    // スロット 1 は hand へフォールバックし、メニュー内でも hand のみ有効・他 4 項目無効
    const transformTrigger = container.querySelector<HTMLButtonElement>(
      'button[data-tool-group="transform"]',
    )!;
    expect(transformTrigger).not.toBeDisabled();
    fireEvent.contextMenu(transformTrigger);
    const items = within(screen.getByRole('menu')).getAllByRole('menuitemradio');
    expect(items).toHaveLength(5);
    const handItem = items.find((el) => el.textContent?.includes(t.toolNames.hand))!;
    expect(handItem).not.toBeDisabled();
    for (const item of items) {
      if (item !== handItem) expect(item).toBeDisabled();
    }
  });

  it('ショートカット T・U / ⇧U（7 種巡回＆P 跨ぎ記憶）・P・H が動作し isReplayed 再送は除外される', async () => {
    await openWith([makeLayer(10)]);

    // ライブラリメニュー再送（isReplayed）の T / P / U は無視
    useToolStore.getState().setTool('move');
    expect(handleEditorKey(dispatchKey('t', { replayed: true }))).toBe(false);
    expect(handleEditorKey(dispatchKey('p', { replayed: true }))).toBe(false);
    expect(handleEditorKey(dispatchKey('u', { replayed: true }))).toBe(false);
    expect(useToolStore.getState().tool).toBe('move');

    // 生 T / P / U / ⇧U / H
    expect(handleEditorKey(dispatchKey('t'))).toBe(true);
    expect(useToolStore.getState().tool).toBe('text');

    expect(handleEditorKey(dispatchKey('u'))).toBe(true);
    expect(useToolStore.getState().tool).toBe('shapeRect');

    // ⇧U で図形 7 種を順に巡回
    const expectedCycle = [
      'shapeRoundedRect',
      'shapeEllipse',
      'shapePolygon',
      'shapeStar',
      'shapeLine',
      'shapeArrow',
      'shapeRect',
    ];
    for (const expected of expectedCycle) {
      expect(handleEditorKey(dispatchKey('U', { shiftKey: true }))).toBe(true);
      expect(useToolStore.getState().tool).toBe(expected);
    }

    // ⇧U で角丸四角形にしてから P へ移り、再度 U を押すと角丸四角形に戻る
    expect(handleEditorKey(dispatchKey('U', { shiftKey: true }))).toBe(true);
    expect(useToolStore.getState().tool).toBe('shapeRoundedRect');
    expect(handleEditorKey(dispatchKey('p'))).toBe(true);
    expect(useToolStore.getState().tool).toBe('vectorPen');
    expect(handleEditorKey(dispatchKey('u'))).toBe(true);
    expect(useToolStore.getState().tool).toBe('shapeRoundedRect');

    expect(handleEditorKey(dispatchKey('h'))).toBe(true);
    expect(useToolStore.getState().tool).toBe('hand');
  });

  it('parseSettings が旧 healStamp 組退避・textFontItemId 非永続化・文字既定値クランプを安全に行う', () => {
    const restored = parseSettings(
      JSON.stringify({
        tool: 'text',
        toolGroups: { retouch: 'healStamp', healStamp: 'healBrush' },
        lastShapeTool: 'shapeStar',
        textSize: 99999,
        textAlign: 'center',
        textWritingMode: 'vertical',
        textFontItemId: 999,
      }),
    );
    expect(restored.tool).toBe('text');
    expect(restored.toolGroups.retouch).toBe('healBrush');
    expect(restored.lastShapeTool).toBe('shapeStar');
    expect(restored.textSize).toBe(2000);
    expect(restored.textAlign).toBe('center');
    expect(restored.textWritingMode).toBe('vertical');
    expect(restored.textFontItemId).toBeNull();
  });
});

describe('M25 段 5: キャンバスインライン文字編集・IME 保護・キー遮断・Escape 優先順位・ボックスハンドル', () => {
  it('T クリック（ポイント文字）→ 入力 → ⌘Enter で 1 操作 addTextLayer 送信＆枠外クリック確定・連続ボックス非生成', async () => {
    await openWith([makeLayer(10)]);
    selectTool('text');
    await waitFor(() => expect(listLibraryFonts).toHaveBeenCalled());

    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <EditorCanvas />
      </div>,
    );
    const canvas = container.querySelector('canvas')!;
    attachMockCanvasRect(canvas);

    // クリック（< 4px）でポイント文字開始
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 1, clientX: 140, clientY: 160 });
    fireEvent.pointerUp(canvas, { button: 0, pointerId: 1, clientX: 141, clientY: 161 });

    const textarea = await screen.findByRole('textbox', { name: t.text.inlineInputLabel });
    expect(useImageStore.getState().textEdit?.params.layout).toBe('point');
    expect(document.activeElement).toBe(textarea);

    fireEvent.change(textarea, { target: { value: '新作見出し' } });
    fireEvent.keyDown(textarea, { key: 'Enter', metaKey: true });

    await waitFor(() => expect(stepEdit).toHaveBeenCalledTimes(1));
    const sentSteps = vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[];
    expect(sentSteps).toHaveLength(1);
    expect(sentSteps[0]).toMatchObject({
      type: 'addTextLayer',
      fontItemId: LIB_FONT_SANS.itemId,
      anchor: { x: 140, y: 160 },
    });
    expect(useImageStore.getState().textEdit).toBeNull();
    expect(document.activeElement).toBe(container.querySelector('[data-editor-stage]'));

    // 再度開始して文字入力し、枠外キャンバスをクリックすると確定して新規ボックスを連続生成しない
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 200, clientY: 220 });
    fireEvent.pointerUp(canvas, { button: 0, pointerId: 2, clientX: 200, clientY: 220 });
    const textarea2 = await screen.findByRole('textbox', { name: t.text.inlineInputLabel });
    fireEvent.change(textarea2, { target: { value: '枠外確定' } });

    fireEvent.pointerDown(canvas, { button: 0, pointerId: 3, clientX: 400, clientY: 400 });
    fireEvent.pointerUp(canvas, { button: 0, pointerId: 3, clientX: 400, clientY: 400 });

    await waitFor(() => expect(stepEdit).toHaveBeenCalledTimes(1));
    expect(useImageStore.getState().textEdit).toBeNull();
  });

  it('T ドラッグ（>= 4px）で仮枠を表示し横書きは幅・縦書きは高さを boxExtent にしてボックス文字を開始する', async () => {
    await openWith([makeLayer(10)]);
    selectTool('text');

    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <EditorCanvas />
      </div>,
    );
    const canvas = container.querySelector('canvas')!;
    attachMockCanvasRect(canvas);

    // 横書きドラッグ（幅 280）
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 1, clientX: 100, clientY: 80 });
    fireEvent.pointerMove(canvas, { pointerId: 1, clientX: 380, clientY: 200 });
    expect(container.querySelector('[data-text-drag-box="true"]')).toBeTruthy();
    fireEvent.pointerUp(canvas, { button: 0, pointerId: 1, clientX: 380, clientY: 200 });

    expect(useImageStore.getState().textEdit?.params.layout).toBe('box');
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(280);
    act(() => {
      cancelTextEdit();
    });

    // 縦書きドラッグ（高さ 320）
    useToolStore.getState().setTextWritingMode('vertical');
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 2, clientX: 100, clientY: 80 });
    fireEvent.pointerMove(canvas, { pointerId: 2, clientX: 180, clientY: 400 });
    fireEvent.pointerUp(canvas, { button: 0, pointerId: 2, clientX: 180, clientY: 400 });

    expect(useImageStore.getState().textEdit?.params.layout).toBe('box');
    expect(useImageStore.getState().textEdit?.params.writingMode).toBe('vertical');
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(320);
  });

  it('新規空文字の確定・キャンセル・枠外クリック・ツール切替は 0 IPC でゴミレイヤーを作らない', async () => {
    await openWith([makeLayer(10)]);
    selectTool('text');

    act(() => {
      startNewInlineTextEdit({ x: 50, y: 50 }, 'point');
    });
    expect(useImageStore.getState().textEdit).not.toBeNull();
    act(() => {
      updateInlineTextParams({ text: '   ' });
      commitTextEdit();
    });
    expect(useImageStore.getState().textEdit).toBeNull();
    expect(stepEdit).not.toHaveBeenCalled();

    // ツール切替でも 0 IPC 破棄
    act(() => {
      startNewInlineTextEdit({ x: 60, y: 60 }, 'point');
      selectTool('move');
    });
    expect(useImageStore.getState().textEdit).toBeNull();
    expect(useToolStore.getState().tool).toBe('move');
    expect(stepEdit).not.toHaveBeenCalled();
  });

  it('フォント未設定の新規非空文字確定はテキストを失わずトースト通知して編集を維持する', async () => {
    vi.mocked(listLibraryFonts).mockResolvedValue([]);
    await openWith([makeLayer(10)]);
    selectTool('text');

    act(() => {
      startNewInlineTextEdit({ x: 80, y: 80 }, 'point');
      updateInlineTextParams({ text: '書体待ち' });
    });
    expect(commitTextEdit()).toBe(false);
    expect(useImageStore.getState().textEdit?.params.text).toBe('書体待ち');
    expect(useNoticeStore.getState().message).toBe(t.text.fontRequired);
    expect(stepEdit).not.toHaveBeenCalled();
  });

  it('既存文字レイヤーの 3 経路再編集（T クリック / V ダブルクリック / レイヤー行ダブルクリック）・ライブ preview・1 操作確定・未変更非送信・Esc 巻き戻し・ロック拒否', async () => {
    const textNode = makeTextNode(20, { text: '元の見出し' });
    const textLayer = makeTextLayer(11, 20);
    const lockedTextLayer = makeTextLayer(12, 21, {
      name: 'ロック文字',
      locked: true,
      offset: { x: 420, y: 120 },
    });
    await openWith([textLayer, lockedTextLayer], [textNode, makeTextNode(21, { text: '固定' })]);
    selectLayer(11);

    // 1. レイヤー行ダブルクリックで再編集開始
    const layersView = render(<ImageLayersPanel />);
    const rowMainBtn = screen.getByRole('button', { name: /見出しテキスト48px/ });
    fireEvent.doubleClick(rowMainBtn);
    expect(useImageStore.getState().textEdit?.layerId).toBe(11);
    expect(useImageStore.getState().textEdit?.isNew).toBe(false);
    expect(useImageStore.getState().textEdit?.params.text).toBe('元の見出し');
    // T アイコンダブルクリックでも開始できること
    act(() => {
      cancelTextEdit();
    });
    const tIconBtn = screen.getByRole('button', {
      name: t.text.editLayerOnCanvas('見出しテキスト'),
    });
    fireEvent.doubleClick(tIconBtn);
    expect(useImageStore.getState().textEdit?.layerId).toBe(11);
    layersView.unmount();

    // ライブ更新は updateTextLayer(preview) を送信、Esc で cancelPreview 巻き戻し
    act(() => {
      updateInlineTextParams({ text: '編集中テキスト' });
    });
    await waitFor(() => expect(stepEdit).toHaveBeenCalled());
    const previewCall = vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[];
    expect(previewCall[0]).toMatchObject({
      type: 'updateTextLayer',
      layer: 11,
      commitMode: 'preview',
    });

    vi.mocked(stepEdit).mockClear();
    act(() => {
      cancelTextEdit();
    });
    await waitFor(() => expect(stepEdit).toHaveBeenCalled());
    const cancelCall = vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[];
    expect(cancelCall[0]).toEqual({ type: 'cancelPreview' });
    expect(useImageStore.getState().textEdit).toBeNull();

    // 未変更のまま確定した場合は updateTextLayer(step) を送らない
    vi.mocked(stepEdit).mockClear();
    act(() => {
      startInlineTextEditForLayer(11);
      commitTextEdit();
    });
    expect(stepEdit).not.toHaveBeenCalled();

    // 2. V ツール TransformOverlay ダブルクリックで再編集開始 → 変更 → ⌘Enter で 1 操作 step
    selectTool('move');
    const transformView = render(
      <div data-editor-stage="" tabIndex={-1}>
        <TransformOverlay />
        <TextInlineOverlay />
      </div>,
    );
    const ctrl = editorController();
    if (ctrl) {
      Object.defineProperty(ctrl, 'transform', {
        configurable: true,
        get: () => ({ zoom: 1, ox: 0, oy: 0 }),
      });
    }
    transformView.rerender(
      <div data-editor-stage="" tabIndex={-1}>
        <TransformOverlay />
        <TextInlineOverlay />
      </div>,
    );
    const moveBox = transformView.container.querySelector('[data-handle="move"]')!;
    fireEvent.doubleClick(moveBox);
    expect(useImageStore.getState().textEdit?.layerId).toBe(11);

    vi.mocked(stepEdit).mockClear();
    const textarea = await screen.findByRole('textbox', { name: t.text.inlineInputLabel });
    fireEvent.change(textarea, { target: { value: '確定後見出し' } });
    fireEvent.keyDown(textarea, { key: 'Enter', metaKey: true });

    await waitFor(() => {
      const hasStep = vi
        .mocked(stepEdit)
        .mock.calls.some((c) =>
          (c[1] as EditStepDto[]).some(
            (s) => s.type === 'updateTextLayer' && s.commitMode === 'step',
          ),
        );
      expect(hasStep).toBe(true);
    });
    expect(useImageStore.getState().textEdit).toBeNull();
    transformView.unmount();

    // 3. T ツールクリックヒットテストで既存文字再編集開始
    selectTool('text');
    const canvasView = render(
      <div data-editor-stage="" tabIndex={-1}>
        <EditorCanvas />
      </div>,
    );
    const canvas = canvasView.container.querySelector('canvas')!;
    attachMockCanvasRect(canvas);
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 4, clientX: 150, clientY: 140 });
    fireEvent.pointerUp(canvas, { button: 0, pointerId: 4, clientX: 150, clientY: 140 });
    expect(useImageStore.getState().textEdit?.layerId).toBe(11);
    act(() => {
      cancelTextEdit();
    });
    canvasView.unmount();

    // 4. ロック中文字レイヤーは拒否トーストが出て開始しない
    expect(startInlineTextEditForLayer(12)).toBe(false);
    expect(useImageStore.getState().textEdit).toBeNull();
    expect(useNoticeStore.getState().message).toBe(t.text.lockedBlocked);
  });

  it('インライン文字編集中は V/H/B/E/T/U/P/Q/\\/Space/矢印/⌫ を完全遮断し、IME 変換中の Enter/Esc を消費しない', async () => {
    const textLayer = makeTextLayer(11, 20);
    await openWith([textLayer], [makeTextNode(20, { text: '日本語' })]);
    selectTool('text');
    act(() => {
      startInlineTextEditForLayer(11);
    });

    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <TextInlineOverlay />
      </div>,
    );
    const stage = container.querySelector<HTMLElement>('[data-editor-stage]')!;
    const textarea = screen.getByRole('textbox', { name: t.text.inlineInputLabel });

    // 1. IME 変換中（isComposing / keyCode 229 / compositionstart..end）は Enter も Escape も確定・中止しない
    fireEvent.compositionStart(textarea);
    fireEvent.keyDown(textarea, { key: 'Enter', metaKey: true });
    fireEvent.keyDown(textarea, { key: 'Escape' });
    expect(useImageStore.getState().textEdit).not.toBeNull();
    fireEvent.compositionEnd(textarea, { target: { value: '日本語入力' } });

    const imeEnter = new KeyboardEvent('keydown', {
      key: 'Enter',
      metaKey: true,
      bubbles: true,
      cancelable: true,
    });
    Object.defineProperty(imeEnter, 'isComposing', { value: true });
    textarea.dispatchEvent(imeEnter);
    expect(useImageStore.getState().textEdit).not.toBeNull();

    const imeEsc229 = new KeyboardEvent('keydown', {
      key: 'Escape',
      bubbles: true,
      cancelable: true,
    });
    Object.defineProperty(imeEsc229, 'keyCode', { value: 229 });
    textarea.dispatchEvent(imeEsc229);
    expect(useImageStore.getState().textEdit).not.toBeNull();

    // 非 IME の単独 Enter は改行であり確定しない
    fireEvent.keyDown(textarea, { key: 'Enter' });
    expect(useImageStore.getState().textEdit).not.toBeNull();

    // 2. フォーカスが一時的に .stage へ移っていても単文字キー・Space・矢印・⌫・\ をすべて遮断
    vi.mocked(stepEdit).mockClear();
    const blockedKeys = [
      'v',
      'h',
      'b',
      'e',
      't',
      'u',
      'p',
      'q',
      '\\',
      ' ',
      'ArrowLeft',
      'ArrowRight',
      'ArrowUp',
      'ArrowDown',
      'Backspace',
      'Delete',
    ];
    for (const k of blockedKeys) {
      expect(handleEditorKey(dispatchKey(k, { target: stage }))).toBe(true);
    }
    expect(useToolStore.getState().tool).toBe('text');
    expect(useImageStore.getState().temporary).toBeNull();
    expect(useImageStore.getState().compare).toBeNull();
    expect(useImageStore.getState().textEdit).not.toBeNull();
    expect(stepEdit).not.toHaveBeenCalled();

    // Tab は遮断しない（キーボード移動維持）
    expect(handleEditorKey(dispatchKey('Tab', { target: stage }))).toBe(false);
  });

  it('Escape 優先順位：開いているポップオーバーを先に閉じ、2 回目 Escape でインライン編集終了＆.stage フォーカス復帰', async () => {
    await openWith([makeLayer(10)]);
    selectTool('text');
    act(() => {
      startNewInlineTextEdit({ x: 80, y: 80 }, 'point');
    });

    const { container } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <TextInlineOverlay />
        <ToolSettings />
      </div>,
    );
    const stage = container.querySelector<HTMLElement>('[data-editor-stage]')!;

    // フォントピッカーを開く
    const fontBtn = screen.getByRole('button', { name: new RegExp(t.text.fontButtonLabel) });
    fireEvent.click(fontBtn);
    expect(await screen.findByRole('tablist', { name: t.text.fontTabsLabel })).toBeTruthy();

    // 1 回目 Escape：ポップオーバーのみ閉じ、textEdit は維持
    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() =>
      expect(screen.queryByRole('tablist', { name: t.text.fontTabsLabel })).toBeNull(),
    );
    expect(useImageStore.getState().textEdit).not.toBeNull();

    // 2 回目 Escape：textEdit 終了＆.stage へフォーカス復帰
    const handled = handleEditorKey(dispatchKey('Escape', { target: fontBtn }));
    expect(handled).toBe(true);
    expect(useImageStore.getState().textEdit).toBeNull();
    expect(document.activeElement).toBe(stage);
  });

  it('ボックス幅ハンドル：横書き/縦書きドラッグで preview→1 操作 step・pointercancel 巻き戻し・hasDownstreamTransform 時は非表示', async () => {
    const boxNode = makeTextNode(20, { layout: 'box', boxExtent: 300, writingMode: 'horizontal' });
    const boxLayer = makeTextLayer(11, 20);
    const warpedBoxLayer = makeTextLayer(12, 21, { hasDownstreamTransform: true });
    await openWith(
      [boxLayer, warpedBoxLayer],
      [boxNode, makeTextNode(21, { layout: 'box', boxExtent: 300 })],
    );

    act(() => {
      startInlineTextEditForLayer(11);
    });
    const ctrl = editorController();
    if (ctrl) {
      Object.defineProperty(ctrl, 'transform', {
        configurable: true,
        get: () => ({ zoom: 1, ox: 0, oy: 0 }),
      });
    }

    const { container, rerender } = render(
      <div data-editor-stage="" tabIndex={-1}>
        <TextInlineOverlay />
      </div>,
    );

    const handle = container.querySelector<HTMLButtonElement>('[data-text-box-handle="true"]')!;
    expect(handle).toBeTruthy();
    expect(handle.dataset.dir).toBe('horizontal');

    // ドラッグ → pointercancel で元の 300 に巻き戻し
    fireEvent.pointerDown(handle, { button: 0, pointerId: 10, clientX: 400, clientY: 150 });
    fireEvent.pointerMove(window, { pointerId: 10, clientX: 460, clientY: 150 });
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(360);
    fireEvent.pointerCancel(window, { pointerId: 10 });
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(300);

    // ドラッグ → pointerup で preview を維持（未確定編集を強制確定せず、後続 Escape で全体巻き戻し可）
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(handle, { button: 0, pointerId: 11, clientX: 400, clientY: 150 });
    fireEvent.pointerMove(window, { pointerId: 11, clientX: 480, clientY: 150 });
    fireEvent.pointerUp(window, { pointerId: 11, clientX: 480, clientY: 150 });
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(380);
    expect(useImageStore.getState().textEdit?.boxDragSnapshot).toBeNull();
    // pointerup 時点ではまだ step を強制送出していない
    const prematureSteps = vi
      .mocked(stepEdit)
      .mock.calls.flatMap((c) => c[1] as EditStepDto[])
      .filter((s) => s.type === 'updateTextLayer' && s.commitMode === 'step');
    expect(prematureSteps).toHaveLength(0);

    // ⌘Enter で本文・幅まとめて 1 操作 updateTextLayer(step) 確定
    act(() => {
      commitTextEdit();
    });
    await waitFor(() => {
      const hasStep = vi
        .mocked(stepEdit)
        .mock.calls.some((c) =>
          (c[1] as EditStepDto[]).some(
            (s) => s.type === 'updateTextLayer' && s.commitMode === 'step',
          ),
        );
      expect(hasStep).toBe(true);
    });

    // hasDownstreamTransform: true のレイヤーではボックスハンドルを抑止
    act(() => {
      startInlineTextEditForLayer(12);
    });
    rerender(
      <div data-editor-stage="" tabIndex={-1}>
        <TextInlineOverlay />
      </div>,
    );
    expect(container.querySelector('[data-text-box-handle="true"]')).toBeNull();
  });
});

describe('M25 段 5: フォントピッカー 2 タブ「ライブラリ｜この Mac」・遅延取得・同期取り込み', () => {
  it('ライブラリタブ（TTC faceIndex チップ・非対応理由）→ この Mac タブ遅延取得キャッシュ・取り込み済みバッジ・1 ファイル同期取込・エラー通知', async () => {
    const onPick = vi.fn();
    render(
      <FontPickerPopover
        selectedItemId={LIB_FONT_SANS.itemId}
        selectedFaceIndex={0}
        onPick={onPick}
      />,
    );

    const trigger = screen.getByRole('button', { name: new RegExp(t.text.fontButtonLabel) });
    fireEvent.click(trigger);

    // 開いた直後はライブラリ一覧のみ取得し、OS システム一覧はまだ呼ばない
    await waitFor(() => expect(listLibraryFonts).toHaveBeenCalledTimes(1));
    expect(listSystemFonts).not.toHaveBeenCalled();

    // 非対応ライブラリフォント（WOFF2）は無効＋日本語理由を表示
    const unsupBtn = screen.getByText('WebOnly').closest('button')!;
    expect(unsupBtn).toBeDisabled();
    expect(screen.getByText(LIB_FONT_UNSUP.unsupportedReason!)).toBeTruthy();

    // TTC 複数書体の faceIndex チップで書体 #1 を選択できる
    const face1Btn = screen.getByRole('button', { name: t.text.faceChip('1') });
    fireEvent.click(face1Btn);
    expect(onPick).toHaveBeenLastCalledWith(LIB_FONT_TTC.itemId, 1, LIB_FONT_TTC);

    // WAI-ARIA キーボード ArrowRight で「この Mac」タブへ切替 → 初めて listSystemFonts を呼ぶ
    const libTab = screen.getByRole('tab', { name: t.text.fontTabLibrary });
    const macTab = screen.getByRole('tab', { name: t.text.fontTabMac });
    fireEvent.keyDown(libTab, { key: 'ArrowRight' });
    expect(macTab).toHaveAttribute('aria-selected', 'true');
    await waitFor(() => expect(listSystemFonts).toHaveBeenCalledTimes(1));

    // 既存ライブラリ書体に「取り込み済み」バッジ、Apple Color Emoji は無効＋理由
    expect(screen.getByText(t.text.fontImportedBadge)).toBeTruthy();
    const emojiBtn = screen.getByRole('button', { name: /Apple Color Emoji/ });
    expect(emojiBtn).toBeDisabled();
    expect(screen.getByText(SYS_FONT_EMOJI_UNSUP.unsupportedReason!)).toBeTruthy();

    // IME 変換中は検索欄フィルタを走らせない
    const search = screen.getByRole('searchbox', { name: t.text.fontSearchLabel });
    fireEvent.compositionStart(search);
    fireEvent.change(search, { target: { value: 'zzzz-no-match' } });
    expect(screen.getByRole('button', { name: /Helvetica Neue/ })).toBeTruthy();
    fireEvent.compositionEnd(search, { target: { value: 'Helvetica' } });
    expect(screen.getByRole('button', { name: /Helvetica Neue/ })).toBeTruthy();
    expect(screen.queryByRole('button', { name: /Apple Color Emoji/ })).toBeNull();

    // 対応 OS 書体クリックで 1 ファイル同期取り込み → ライブラリ再読込 → 即適用
    const importedLibFont: LibraryFontDto = {
      itemId: 201,
      hash: FONT_HASH_C,
      ext: 'ttc',
      title: 'HelveticaNeue.ttc',
      sizeBytes: 800_000,
      family: 'Helvetica Neue',
      style: 'Medium',
      fullName: 'Helvetica Neue Medium',
      postscriptName: 'HelveticaNeue-Medium',
      faces: 6,
      variable: false,
      supported: true,
      unsupportedReason: null,
    };
    vi.mocked(listLibraryFonts).mockResolvedValueOnce([
      LIB_FONT_SANS,
      LIB_FONT_TTC,
      LIB_FONT_UNSUP,
      importedLibFont,
    ]);
    fireEvent.click(screen.getByRole('button', { name: /Helvetica Neue/ }));
    await waitFor(() => expect(importSystemFont).toHaveBeenCalledWith(SYS_FONT_NEW_MAC.path));
    await waitFor(() => expect(onPick).toHaveBeenLastCalledWith(201, 2, importedLibFont));
    expect(useNoticeStore.getState().message).toContain('Helvetica Neue');

    // ポップオーバーを閉じてもう一度「この Mac」を開いても listSystemFonts はキャッシュ再利用（再呼出なし）
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.click(trigger);
    expect(listSystemFonts).toHaveBeenCalledTimes(1);

    // 取り込み失敗時はアラートとトーストで案内
    vi.mocked(importSystemFont).mockRejectedValueOnce(new Error('破損フォント'));
    fireEvent.change(screen.getByRole('searchbox', { name: t.text.fontSearchLabel }), {
      target: { value: '' },
    });
    fireEvent.click(screen.getByRole('button', { name: /Noto Sans JP Regular/ }));
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('破損フォント'));
  });
});

describe('M25 段 5: 下部ガラスカプセル・疎結合 L4（LayerEditorBody 単体マウント）・レイヤーパネル連携', () => {
  it('下部カプセル：文字ツール詳細ポップオーバー（fvar 可変軸・縁取り・補助フォント）・比較ホールド無効化・図形/ベクター安全描画', async () => {
    const textLayer = makeTextLayer(11, 20);
    await openWith([textLayer], [makeTextNode(20, { text: '詳細テスト' })], {
      selection: makeSelection(),
    });
    selectLayer(11);
    selectTool('text');
    await waitFor(() => expect(listLibraryFonts).toHaveBeenCalled());

    const { rerender } = render(<ToolSettings />);
    const detailBtn = screen.getByRole('button', { name: t.text.detailButton });
    fireEvent.click(detailBtn);

    // 可変フォント（LIB_FONT_SANS.variable === true）の fvar 軸スライダーが表示される
    expect(await screen.findByText(t.text.variations)).toBeTruthy();
    expect(screen.getByRole('slider', { name: t.text.variationAxes.wght })).toBeTruthy();

    // 縦書き切替 → updateTextLayer 送信
    fireEvent.click(screen.getByRole('button', { name: t.text.writingModes.vertical }));
    await waitFor(() => expect(stepEdit).toHaveBeenCalled());

    // 比較ホールド中はカプセルボタンが無効化される
    act(() => {
      useImageStore.setState({
        compare: { mode: 'original', node: null, source: 'key', opName: null },
      });
    });
    rerender(<ToolSettings />);
    expect(screen.getByRole('button', { name: t.text.detailButton })).toBeDisabled();
    act(() => {
      useImageStore.setState({ compare: null });
    });

    // インライン文字編集中は SelectionActionRow が隠れる
    act(() => {
      startInlineTextEditForLayer(11);
    });
    rerender(<ToolSettings />);
    expect(screen.queryByRole('button', { name: t.selection.clear })).toBeNull();
    act(() => {
      cancelTextEdit();
    });

    // 図形 7 種・ベクターペンはクラッシュせず安全に基本カプセルを表示する
    selectTool('shapeStar');
    rerender(<ToolSettings />);
    expect(screen.getByText(t.toolNames.shapeStar)).toBeTruthy();

    selectTool('vectorPen');
    rerender(<ToolSettings />);
    expect(screen.getByRole('button', { name: t.vectorShape.closePathBtn })).toBeTruthy();
  });

  it('疎結合 L4：LayerEditorBody を外側シェルなしで単体マウント可能・文字 3 タブ・調整は［調整｜マスク］厳守・hasDownstreamTransform 注記・補助フォント衝突整合', async () => {
    const textNode = makeTextNode(20, {
      text: '多タブ検証',
      fallbackFaceIndices: [1, 2],
    });
    const textLayer = makeTextLayer(11, 20, {
      hasDownstreamTransform: true,
      effectsEnabled: true,
      textFontHashes: [FONT_HASH_A, FONT_HASH_B, FONT_HASH_C],
    });
    const adjNode: EditNodeDto = {
      id: 30,
      op: 'tone.exposure',
      v: 1,
      enabled: true,
      inputs: [],
      params: { stops: 0.5 },
      log: null,
    };
    const adjLayer = makeLayer(12, {
      kind: 'adjustment',
      name: '露出',
      opNode: 30,
      opName: 'tone.exposure',
      hasMask: true,
      maskNode: 31,
    });
    const shapeLayer = makeLayer(13, {
      kind: 'shape',
      name: '星図形',
      shapeNode: 40,
      effectsEnabled: true,
    });
    const thirdFont: LibraryFontDto = {
      itemId: 104,
      hash: FONT_HASH_C,
      ext: 'otf',
      title: 'SourceHanSerif.otf',
      sizeBytes: 900_000,
      family: 'Source Han Serif',
      style: 'Bold',
      fullName: 'Source Han Serif Bold',
      postscriptName: 'SourceHanSerif-Bold',
      faces: 1,
      variable: false,
      supported: true,
      unsupportedReason: null,
    };
    vi.mocked(listLibraryFonts).mockResolvedValue([LIB_FONT_SANS, LIB_FONT_TTC, thirdFont]);

    await openWith([textLayer, adjLayer, shapeLayer], [textNode, adjNode]);
    selectLayer(11);

    // 1. LayerEditorBody 単体マウント（.floatingEditor なし：将来の右ドッキング配置疎結合検証）
    const onSelectTab = vi.fn();
    const bodyView = render(
      <LayerEditorBody layer={textLayer} tab="text" onSelectTab={onSelectTab} />,
    );
    expect(bodyView.container.querySelector('[data-editor-floating]')).toBeNull();
    expect(bodyView.container.querySelector('[data-layer-editor-body]')).toBeTruthy();

    const tabs = within(bodyView.container).getAllByRole('tab');
    expect(tabs.map((el) => el.textContent)).toEqual([
      t.text.tabs.text,
      t.text.tabs.effects,
      t.text.tabs.mask,
    ]);
    // hasDownstreamTransform 注記が表示される
    expect(
      bodyView.container.querySelector('[data-downstream-transform-note="true"]'),
    ).toHaveTextContent(t.text.downstreamTransformNote);

    // キーボード ArrowRight でタブ切替通知
    fireEvent.keyDown(tabs[0]!, { key: 'ArrowRight' });
    expect(onSelectTab).toHaveBeenCalledWith('effects');

    // 塗りを線形グラデーションへ切替 → updateTextLayer(step)
    const fillSelect = within(bodyView.container).getByRole('combobox', { name: t.text.fill });
    fireEvent.change(fillSelect, { target: { value: 'linearGradient' } });
    await waitFor(() => {
      const hasGrad = vi
        .mocked(stepEdit)
        .mock.calls.some((c) =>
          (c[1] as EditStepDto[]).some(
            (s) =>
              s.type === 'updateTextLayer' &&
              (s.params as { fill?: { kind?: string } }).fill?.kind === 'linearGradient',
          ),
        );
      expect(hasGrad).toBe(true);
    });

    // 主書体を既存補助フォント 102（index 0, face 1）の同一 (itemId=102, face=1) へ切り替えたとき
    // 同一 (itemId, faceIndex) のみ除去されて fallbackFaceIndices が [2] に整合すること
    vi.mocked(stepEdit).mockClear();
    await waitFor(() => expect(listLibraryFonts).toHaveBeenCalled());
    act(() => {
      applyFontSelection(LIB_FONT_TTC.itemId, 1, textLayer.id);
    });
    await waitFor(() => expect(stepEdit).toHaveBeenCalled());
    const fontStep = (vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[])[0]!;
    expect(fontStep).toMatchObject({
      type: 'updateTextLayer',
      layer: textLayer.id,
      fontItemIds: [LIB_FONT_TTC.itemId, thirdFont.itemId],
    });
    if (fontStep.type === 'updateTextLayer') {
      expect((fontStep.params as { fallbackFaceIndices?: number[] }).fallbackFaceIndices).toEqual([
        2,
      ]);
    }
    bodyView.unmount();

    // 2. 調整レイヤーは［調整｜マスク］厳守（効果タブなし・openFloatingEditor(adj, 'effects') は非対応案内）
    act(() => {
      useEditorStore.setState({ panel: 'ops' });
      useImageStore.setState({ rightTab: 'layers' });
      openFloatingEditor(adjLayer.id, 'effects');
    });
    expect(useNoticeStore.getState().message).toBe(t.text.effectsUnsupportedNotice);
    expect(useImageStore.getState().floatingEditor).toBeNull();

    act(() => {
      openFloatingEditor(adjLayer.id, 'adjust');
    });
    const floatView = render(<ImageFloatingEditor />);
    const adjTabs = within(floatView.container).getAllByRole('tab');
    expect(adjTabs.map((el) => el.textContent)).toEqual([
      t.selection.tabAdjust,
      t.selection.tabMask,
    ]);
    floatView.unmount();

    // 3. ImageLayersPanel：text / shape アイコンと fx バッジクリックで効果タブを開く
    const panelView = render(<ImageLayersPanel />);
    const shapeFxBtn = within(panelView.container).getByRole('button', {
      name: t.text.fxBadgeLabel('星図形'),
    });
    fireEvent.click(shapeFxBtn);
    expect(useImageStore.getState().floatingEditor).toEqual({
      layerId: shapeLayer.id,
      tab: 'effects',
    });
    panelView.unmount();
  });

  it('textParams 往復シリアライズが Rust deny_unknown_fields 契約（writingMode/layout/boxExtent/fill/stroke/variations）を満たす', () => {
    const parsed = parseTextRenderParams({
      text: 'テスト\n2行目',
      faceIndex: 2,
      fallbackFaceIndices: [0, 3],
      fontSize: 64,
      writingMode: 'vertical',
      layout: 'box',
      boxExtent: 420,
      align: 'end',
      lineHeight: 1.5,
      letterSpacing: 4,
      underline: true,
      strikethrough: false,
      variations: [{ tag: 'wght', value: 700 }],
      fill: {
        kind: 'radialGradient',
        center: [0.5, 0.5],
        edge: [1, 0.5],
        stops: [
          { offset: 0, color: [255, 255, 255, 255] },
          { offset: 1, color: [30, 120, 240, 255] },
        ],
      },
      stroke: { color: [0, 0, 0, 255], width: 3, join: 'bevel' },
    });
    const raw = serializeTextRenderParams(parsed);
    expect(raw.text).toBe('テスト\n2行目');
    expect(raw.faceIndex).toBe(2);
    expect(raw.fallbackFaceIndices).toEqual([0, 3]);
    expect(raw.writingMode).toBe('vertical');
    expect(raw.layout).toBe('box');
    expect(raw.boxExtent).toBe(420);
    expect(raw.variations).toEqual([{ tag: 'wght', value: 700 }]);
    expect(raw.stroke).toEqual({ color: [0, 0, 0, 255], width: 3, join: 'bevel' });
    // point レイアウトでは boxExtent を出力しない（deny_unknown_fields / skip_serializing_if 整合）
    const pointRaw = serializeTextRenderParams(parseTextRenderParams({ layout: 'point' }));
    expect('boxExtent' in pointRaw).toBe(false);
    expect('stroke' in pointRaw).toBe(false);
  });

  it('縦書きボックスハンドル（data-dir="vertical"）・window blur によるドラッグ枠キャンセル・ImageTextPane ロック無効＆スライダー操作', async () => {
    const vertNode = makeTextNode(20, { layout: 'box', boxExtent: 260, writingMode: 'vertical' });
    const vertLayer = makeTextLayer(11, 20);
    const lockedLayer = makeTextLayer(12, 21, { locked: true, name: '鍵付き文字' });
    await openWith([vertLayer, lockedLayer], [vertNode, makeTextNode(21, { text: '鍵' })]);

    // 1. 縦書きボックスハンドルは Y ドラッグで boxExtent を更新する
    act(() => {
      startInlineTextEditForLayer(11);
    });
    const ctrl = editorController();
    if (ctrl) {
      Object.defineProperty(ctrl, 'transform', {
        configurable: true,
        get: () => ({ zoom: 1, ox: 0, oy: 0 }),
      });
    }
    const overlayView = render(<TextInlineOverlay />);
    const vHandle = overlayView.container.querySelector<HTMLButtonElement>(
      '[data-text-box-handle="true"]',
    )!;
    expect(vHandle.dataset.dir).toBe('vertical');
    fireEvent.pointerDown(vHandle, { button: 0, pointerId: 20, clientX: 200, clientY: 300 });
    fireEvent.pointerMove(window, { pointerId: 20, clientX: 200, clientY: 370 });
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(330);
    fireEvent.pointerUp(window, { pointerId: 20, clientX: 200, clientY: 370 });
    expect(useImageStore.getState().textEdit?.params.boxExtent).toBe(330);
    act(() => {
      cancelTextEdit();
    });
    overlayView.unmount();

    // 2. T ドラッグ中に window blur が起きたら仮枠を綺麗に破棄し新規編集を開始しない
    selectTool('text');
    const canvasView = render(
      <div data-editor-stage="" tabIndex={-1}>
        <EditorCanvas />
      </div>,
    );
    const canvas = canvasView.container.querySelector('canvas')!;
    attachMockCanvasRect(canvas);
    fireEvent.pointerDown(canvas, { button: 0, pointerId: 21, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(canvas, { pointerId: 21, clientX: 250, clientY: 180 });
    expect(useImageStore.getState().textDragBox).not.toBeNull();
    fireEvent.blur(window);
    expect(useImageStore.getState().textDragBox).toBeNull();
    expect(useImageStore.getState().textEdit).toBeNull();
    canvasView.unmount();

    // 3. ロック中文字レイヤーの LayerEditorBody は <fieldset disabled> で編集を封じる
    const lockedBody = render(
      <LayerEditorBody layer={lockedLayer} tab="text" onSelectTab={vi.fn()} />,
    );
    const fieldset = lockedBody.container.querySelector('fieldset');
    expect(fieldset).toBeTruthy();
    expect(fieldset).toBeDisabled();
    lockedBody.unmount();

    // 4. 非ロック ImageTextPane のサイズスライダー：キーボード変更（merge）→ blur（seal）
    vi.mocked(stepEdit).mockClear();
    const editBody = render(<LayerEditorBody layer={vertLayer} tab="text" onSelectTab={vi.fn()} />);
    const sizeSlider = within(editBody.container).getByRole('slider', { name: t.text.sizeLabel });
    fireEvent.change(sizeSlider, { target: { value: '72' } });
    fireEvent.blur(sizeSlider);
    await waitFor(() => {
      const steps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(steps.some((s) => s.type === 'updateTextLayer' && s.commitMode === 'merge')).toBe(
        true,
      );
      expect(steps.some((s) => s.type === 'seal')).toBe(true);
    });
    editBody.unmount();
  });

  it('フォントピッカー：取り込み進行中の二重クリック抑止と Home/End/ArrowLeft WAI-ARIA タブ移動', async () => {
    let resolveImport!: (v: ImportedFontDto) => void;
    vi.mocked(importSystemFont).mockImplementationOnce(
      () =>
        new Promise<ImportedFontDto>((res) => {
          resolveImport = res;
        }),
    );
    const onPick = vi.fn();
    render(<FontPickerPopover selectedItemId={null} onPick={onPick} />);

    fireEvent.click(screen.getByRole('button', { name: new RegExp(t.text.fontButtonLabel) }));
    const libTab = await screen.findByRole('tab', { name: t.text.fontTabLibrary });
    const macTab = screen.getByRole('tab', { name: t.text.fontTabMac });
    fireEvent.keyDown(libTab, { key: 'End' });
    expect(macTab).toHaveAttribute('aria-selected', 'true');
    fireEvent.keyDown(macTab, { key: 'Home' });
    expect(libTab).toHaveAttribute('aria-selected', 'true');
    fireEvent.keyDown(libTab, { key: 'ArrowLeft' });
    expect(macTab).toHaveAttribute('aria-selected', 'true');

    const macBtn = await screen.findByRole('button', { name: /Helvetica Neue/ });
    // 二重クリックしても importSystemFont は 1 回だけ呼ばれる
    fireEvent.click(macBtn);
    fireEvent.click(macBtn);
    expect(importSystemFont).toHaveBeenCalledTimes(1);

    await act(async () => {
      resolveImport({
        itemId: 201,
        hash: FONT_HASH_C,
        ext: 'ttc',
        alreadyExisted: true,
      });
    });
    await waitFor(() => expect(onPick).toHaveBeenCalledWith(201, 2, null));
  });
});

describe('M25 段 5 Round-1 監査回帰テスト（C1〜C2・M1〜M6）', () => {
  it('[C1] finishingRetouch 中に保留された textPreview が gateId で正常排出し後続ステップがデッドロックしない', async () => {
    const pixelLayer = makeLayer(10);
    const textLayer = makeTextLayer(11, 20);
    await openWith([pixelLayer, textLayer], [makeTextNode(20, { text: 'FIFO' })]);
    selectLayer(10);

    let resolveChunk!: (r: EditStepResultDto) => void;
    const baseResult: EditStepResultDto = {
      status: makeStatus({ rev: 2, head: 1, provisional: true }),
      doc: {
        base: null,
        order: [20],
        nodes: [makeTextNode(20, { text: 'FIFO' })],
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 20 },
            format: { type: 'keep' },
            quantize: null,
            expand: { type: 'one' },
          },
        ],
      },
      created: [],
      rejected: null,
      notices: [],
      view: { type: 'shown', view: makeView(makeTree([pixelLayer, textLayer]), { rev: 2 }) },
      selection: null,
    };

    // 1 回目の paintStream チャンク応答を保留し finishingRetouch 状態を作る
    vi.mocked(stepEdit).mockImplementationOnce(
      () =>
        new Promise<EditStepResultDto>((res) => {
          resolveChunk = res;
        }),
    );

    act(() => {
      retouchStreamStart('blur', [100 * 256, 100 * 256]);
      retouchStreamEnd();
    });

    // finishingRetouch 中に textPreview を投入（deferredBatches へ保留される）
    act(() => {
      previewLayerText(11, parseTextRenderParams({ text: '保留文字' }));
    });

    // 先行チャンクを解決 → finishingRetouch 完了 → textPreview が gateId 付きで排出・完了する
    await act(async () => {
      resolveChunk(baseResult);
    });
    await waitFor(() => {
      const sentTypes = vi
        .mocked(stepEdit)
        .mock.calls.flatMap((c) => (c[1] as EditStepDto[]).map((s) => s.type));
      expect(sentTypes).toContain('updateTextLayer');
    });

    // gateId 完了により deferredInFlight が正しく解放されているため、後続 addPixelLayer がデッドロックせず送出される
    act(() => {
      addPixelLayer();
    });
    await waitFor(() => {
      const sentTypes = vi
        .mocked(stepEdit)
        .mock.calls.flatMap((c) => (c[1] as EditStepDto[]).map((s) => s.type));
      expect(sentTypes).toContain('addPixelLayer');
    });
  });

  it('[C2] FontPickerPopover の非同期 importMacFont 完了前に別選択・ポップオーバー閉じ・resetFontCatalog が起きても stale onPick を発火しない', async () => {
    let resolveMac!: (v: ImportedFontDto) => void;
    vi.mocked(importSystemFont).mockImplementationOnce(
      () =>
        new Promise<ImportedFontDto>((res) => {
          resolveMac = res;
        }),
    );
    const onPick = vi.fn();
    render(<FontPickerPopover selectedItemId={LIB_FONT_SANS.itemId} onPick={onPick} />);

    fireEvent.click(screen.getByRole('button', { name: new RegExp(t.text.fontButtonLabel) }));
    fireEvent.click(await screen.findByRole('tab', { name: t.text.fontTabMac }));
    fireEvent.click(await screen.findByRole('button', { name: /Helvetica Neue/ }));
    expect(importSystemFont).toHaveBeenCalledTimes(1);

    // 完了前にライブラリタブへ戻って別書体を選択（pickSeq 進行）
    fireEvent.click(screen.getByRole('tab', { name: t.text.fontTabLibrary }));
    fireEvent.click(screen.getByRole('button', { name: /ヒラギノ角ゴシック/ }));
    expect(onPick).toHaveBeenCalledTimes(1);
    expect(onPick).toHaveBeenLastCalledWith(LIB_FONT_TTC.itemId, 0, LIB_FONT_TTC);

    // stale な Mac 取り込みが完了しても onPick は再発火しない
    await act(async () => {
      resolveMac({ itemId: 201, hash: FONT_HASH_C, ext: 'ttc', alreadyExisted: false });
    });
    await waitFor(() => expect(onPick).toHaveBeenCalledTimes(1));

    // さらに別ライブラリ切替（resetFontCatalog）相当でも stale 完了は無視される
    let resolveMac2!: (v: ImportedFontDto) => void;
    vi.mocked(importSystemFont).mockImplementationOnce(
      () =>
        new Promise<ImportedFontDto>((res) => {
          resolveMac2 = res;
        }),
    );
    fireEvent.click(screen.getByRole('tab', { name: t.text.fontTabMac }));
    fireEvent.click(await screen.findByRole('button', { name: /Helvetica Neue/ }));
    act(() => {
      resetFontCatalog();
    });
    await act(async () => {
      resolveMac2({ itemId: 999, hash: FONT_HASH_C, ext: 'ttc', alreadyExisted: false });
    });
    expect(onPick).toHaveBeenCalledTimes(1);
  });

  it('[C1-UI + C2-UI] ImageTextPane / TextDetailPopover の全 ColorPicker が inline 展開・入れ子 Escape 分離・狭窓 maxHeight/top 動的クランプを満たす', async () => {
    const textNode = makeTextNode(20, { text: '色と位置' });
    const textLayer = makeTextLayer(11, 20);
    await openWith([textLayer], [textNode]);
    selectLayer(11);
    selectTool('text');
    await waitFor(() => expect(listLibraryFonts).toHaveBeenCalled());

    // 1. ImageTextPane の単色・縁取り ColorPicker はすべて inline（pickerInline）で展開される
    const paneView = render(<LayerEditorBody layer={textLayer} tab="text" onSelectTab={vi.fn()} />);
    const solidSwatch = within(paneView.container).getByRole('button', { name: /文字色/ });
    fireEvent.click(solidSwatch);
    const inlineDialog = within(paneView.container).getByRole('dialog', {
      name: t.text.fillKinds.solid,
    });
    expect(inlineDialog.className).toContain('pickerInline');
    paneView.unmount();

    // 2. TextDetailPopover：960×600 でアンカー top=520・実高 575px でも maxHeight<=504・top+maxHeight<=512 に収まる
    const prevInnerH = window.innerHeight;
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 600 });
    const capView = render(<ToolSettings />);
    const detailBtn = screen.getByRole('button', { name: t.text.detailButton });
    vi.spyOn(detailBtn, 'getBoundingClientRect').mockReturnValue({
      left: 500,
      top: 520,
      right: 570,
      bottom: 548,
      width: 70,
      height: 28,
      x: 500,
      y: 520,
      toJSON: () => ({}),
    });
    fireEvent.click(detailBtn);
    const detailPop = await screen.findByRole('dialog', { name: t.text.detailTitle });
    const maxH = Number.parseFloat(detailPop.style.maxHeight);
    const bottomPos = Number.parseFloat(detailPop.style.bottom);
    // bottom アンカー固定により実高が 575px に膨らんでも常に下端が anchor.top - 8 (= 512px) 以下・上端が 8px 以上に収まる
    expect(maxH).toBeLessThanOrEqual(520 - 8 - 8);
    expect(bottomPos).toBeGreaterThanOrEqual(600 - (520 - 8));
    expect(600 - bottomPos - maxH).toBeGreaterThanOrEqual(8);

    // 縁取り ColorPicker も inline で展開し、1 回目 Escape で色ピッカーのみ閉じ、2 回目 Escape で詳細ポップオーバーが閉じる
    const strokeSwatch = within(detailPop).getByRole('button', { name: /縁取り色/ });
    fireEvent.click(strokeSwatch);
    const strokeDialog = within(detailPop).getByRole('dialog', { name: t.text.strokeColor });
    expect(strokeDialog.className).toContain('pickerInline');

    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() =>
      expect(within(detailPop).queryByRole('dialog', { name: t.text.strokeColor })).toBeNull(),
    );
    expect(screen.getByRole('dialog', { name: t.text.detailTitle })).toBeTruthy();

    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: t.text.detailTitle })).toBeNull(),
    );
    capView.unmount();
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: prevInnerH });
  });

  it('[M1 + M2 + M3] isDocStep preview=false・ボックスハンドル後 Escape 全体巻き戻し・非インライン IME 0 IPC・スライダー Escape キャンセル', async () => {
    expect(
      isDocStep({
        type: 'updateTextLayer',
        layer: 11,
        params: {},
        fontItemIds: null,
        commitMode: 'preview',
      }),
    ).toBe(false);
    expect(
      isDocStep({
        type: 'updateTextLayer',
        layer: 11,
        params: {},
        fontItemIds: null,
        commitMode: 'step',
      }),
    ).toBe(true);

    const boxNode = makeTextNode(20, { text: '初期本文', layout: 'box', boxExtent: 300 });
    const boxLayer = makeTextLayer(11, 20);
    await openWith([boxLayer], [boxNode]);

    // 1. 本文編集 → ボックス幅ドラッグ離し → Escape で本文も幅も一括巻き戻し（step 0 件）
    act(() => {
      startInlineTextEditForLayer(11);
      updateInlineTextParams({ text: '書き換え後' });
    });
    const ctrl = editorController();
    if (ctrl) {
      Object.defineProperty(ctrl, 'transform', {
        configurable: true,
        get: () => ({ zoom: 1, ox: 0, oy: 0 }),
      });
    }
    const ov = render(<TextInlineOverlay />);
    const handle = ov.container.querySelector<HTMLButtonElement>('[data-text-box-handle="true"]')!;
    vi.mocked(stepEdit).mockClear();
    fireEvent.pointerDown(handle, { button: 0, pointerId: 30, clientX: 400, clientY: 150 });
    fireEvent.pointerMove(window, { pointerId: 30, clientX: 450, clientY: 150 });
    fireEvent.pointerUp(window, { pointerId: 30, clientX: 450, clientY: 150 });

    // さらに別のボックスドラッグ中にアンマウントしたら boxDragSnapshot が残らない
    fireEvent.pointerDown(handle, { button: 0, pointerId: 31, clientX: 450, clientY: 150 });
    expect(useImageStore.getState().textEdit?.boxDragSnapshot).not.toBeNull();
    ov.unmount();
    expect(useImageStore.getState().textEdit?.boxDragSnapshot).toBeNull();

    // Escape でセッション全体をキャンセル（step は 1 回も送られておらず cancelPreview が送られる）
    act(() => {
      cancelTextEdit();
    });
    await waitFor(() => {
      const allSteps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(allSteps.some((s) => s.type === 'updateTextLayer' && s.commitMode === 'step')).toBe(
        false,
      );
      expect(allSteps.some((s) => s.type === 'cancelPreview')).toBe(true);
    });

    // 2. 非インライン ImageTextPane の textarea：IME 変換中は 0 IPC、compositionEnd で送信
    vi.mocked(stepEdit).mockClear();
    const pane = render(<LayerEditorBody layer={boxLayer} tab="text" onSelectTab={vi.fn()} />);
    const area = within(pane.container).getByRole('textbox', { name: t.text.bodyTextLabel });
    fireEvent.compositionStart(area);
    fireEvent.change(area, { target: { value: 'にほんご' } });
    expect(stepEdit).not.toHaveBeenCalled();
    fireEvent.compositionEnd(area, { target: { value: '日本語' } });
    await waitFor(() => expect(stepEdit).toHaveBeenCalledTimes(1));

    // 3. スライダーポインタドラッグ → Escape で preview キャンセル（cancelPreview 送出、step 0 件）
    vi.mocked(stepEdit).mockClear();
    const sizeSlider = within(pane.container).getByRole('slider', { name: t.text.sizeLabel });
    fireEvent.pointerDown(sizeSlider, { button: 0, pointerId: 40 });
    fireEvent.change(sizeSlider, { target: { value: '96' } });
    await waitFor(() => {
      const steps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(steps.some((s) => s.type === 'updateTextLayer' && s.commitMode === 'preview')).toBe(
        true,
      );
    });
    expect(handleEditorKey(dispatchKey('Escape'))).toBe(true);
    await waitFor(() => {
      const steps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(steps.some((s) => s.type === 'cancelPreview')).toBe(true);
      expect(steps.some((s) => s.type === 'updateTextLayer' && s.commitMode === 'step')).toBe(
        false,
      );
    });
    pane.unmount();
  });

  it('[M4 + M5 + M1/M4/M5/M6-UI] 別レイヤー遷移確定・部分未解決フォント保持・同一 TTC 別 faceIndex 併用・比較ホールド L4 無効・T 単クリック・⌘A テキスト全選択・faceIndex クランプ', async () => {
    const textNode = makeTextNode(20, { text: '切替前', faceIndex: 0, fallbackFaceIndices: [2] });
    const textLayer = makeTextLayer(11, 20, {
      textFontHashes: [FONT_HASH_B, FONT_HASH_B, 'f'.repeat(64)],
    });
    const otherLayer = makeLayer(12, { name: '別レイヤー' });
    await openWith([textLayer, otherLayer], [textNode]);
    selectTool('text');
    await waitFor(() => expect(listLibraryFonts).toHaveBeenCalled());

    // [M5] 補助スロット 2 がライブラリ未一致（'f'*64）でもスロット 0・1 の itemId を保持する
    const slots = resolveTextLayerFontSlots(textLayer, [LIB_FONT_SANS, LIB_FONT_TTC]);
    expect(slots).toEqual([LIB_FONT_TTC.itemId, LIB_FONT_TTC.itemId, null]);

    // [M5] 同一 .ttc（itemId=102）の faceIndex=0 を主書体・faceIndex=2 を補助書体として併用しても補助が消えない
    vi.mocked(stepEdit).mockClear();
    act(() => {
      applyFontSelection(LIB_FONT_TTC.itemId, 0, textLayer.id);
    });
    await waitFor(() => expect(stepEdit).toHaveBeenCalled());
    const ttcStep = (vi.mocked(stepEdit).mock.calls[0]![1] as EditStepDto[])[0]!;
    expect(ttcStep).toMatchObject({
      type: 'updateTextLayer',
      layer: textLayer.id,
      fontItemIds: [LIB_FONT_TTC.itemId, LIB_FONT_TTC.itemId],
    });
    if (ttcStep.type === 'updateTextLayer') {
      expect((ttcStep.params as { fallbackFaceIndices?: number[] }).fallbackFaceIndices).toEqual([
        2,
      ]);
    }

    // [M4-UI] ImageLayersPanel の T サムネイルボタン単クリックでインライン文字編集を開始できる
    const panelView = render(<ImageLayersPanel />);
    const tBtn = within(panelView.container).getByRole('button', {
      name: t.text.editLayerOnCanvas('見出しテキスト'),
    });
    fireEvent.click(tBtn);
    expect(useImageStore.getState().textEdit?.layerId).toBe(11);
    panelView.unmount();

    // [M5-UI] textEdit 中の ⌘A は背後ライブラリへ漏らさず true を返し textarea を全選択する
    const ov = render(<TextInlineOverlay />);
    const textarea = screen.getByRole('textbox', {
      name: t.text.inlineInputLabel,
    }) as HTMLTextAreaElement;
    expect(selectAllImage()).toBe(true);
    expect(document.activeElement).toBe(textarea);
    expect(textarea.selectionStart).toBe(0);
    expect(textarea.selectionEnd).toBe(textarea.value.length);
    ov.unmount();

    // [M4] selectLayerWithModifiers / openFloatingEditor で別レイヤーへ移ると編集中の textEdit が自動確定される
    vi.mocked(stepEdit).mockClear();
    act(() => {
      updateInlineTextParams({ text: '切替確定' });
      selectLayerWithModifiers(12, { meta: true });
    });
    expect(useImageStore.getState().textEdit).toBeNull();
    await waitFor(() => {
      const steps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(steps.some((s) => s.type === 'updateTextLayer' && s.commitMode === 'step')).toBe(true);
    });

    // [M1-UI] 比較ホールド中は LayerEditorBody / ImageTextPane の操作が無効化され、Swatch も disabled になる
    act(() => {
      useImageStore.setState({
        compare: { mode: 'original', node: null, source: 'key', opName: null },
      });
    });
    const compareBody = render(
      <LayerEditorBody layer={textLayer} tab="text" onSelectTab={vi.fn()} />,
    );
    const bodyFieldset = compareBody.container.querySelector('fieldset');
    expect(bodyFieldset).toBeDisabled();
    expect(bodyFieldset).toHaveAttribute('aria-disabled', 'true');
    const bodyTabs = within(compareBody.container).getAllByRole('tab');
    for (const tb of bodyTabs) expect(tb).toBeDisabled();
    compareBody.unmount();

    const compareCap = render(<ToolSettings />);
    const swatchBtn = screen.getByRole('button', { name: /文字色/ });
    expect(swatchBtn).toBeDisabled();
    compareCap.unmount();

    act(() => {
      useImageStore.setState({ compare: null });
    });

    // [M6-UI] parseSettings が textFaceIndex を常に 0 へリセットし、startNewInlineTextEdit も faces 範囲へクランプする
    const parsedSettings = parseSettings(JSON.stringify({ textFontItemId: 102, textFaceIndex: 5 }));
    expect(parsedSettings.textFontItemId).toBeNull();
    expect(parsedSettings.textFaceIndex).toBe(0);

    useToolStore.getState().setTextFont(LIB_FONT_SANS.itemId, 9);
    act(() => {
      startNewInlineTextEdit({ x: 10, y: 10 }, 'point');
    });
    expect(useImageStore.getState().textEdit?.params.faceIndex).toBe(0);
    act(() => {
      cancelTextEdit();
    });
  });

  it('[R2-M1..M3 + R2-m1..m2] 同一レイヤー編集中の preview 非破棄・新規 selectLayer(null) 確定・IPC 拒否後 bodyDraft 復元・部分未解決補助 faceIndex 1:1 対応＆主未解決 +追加無効・同ティック slider・再クリック閉じ stale 遮断', async () => {
    const partialNode = makeTextNode(20, {
      text: '元の本文',
      faceIndex: 0,
      fallbackFaceIndices: [1, 2],
    });
    const partialLayer = makeTextLayer(11, 20, {
      // [主: SANS, 未解決スロット, 補助: TTC(faceIndex=2)]
      textFontHashes: [FONT_HASH_A, 'e'.repeat(64), FONT_HASH_B],
    });
    const unresolvedNode = makeTextNode(21, { text: '主未解決', faceIndex: 0 });
    const unresolvedLayer = makeTextLayer(12, 21, {
      name: '主未解決レイヤー',
      textFontHashes: ['f'.repeat(64)],
    });
    await openWith([partialLayer, unresolvedLayer], [partialNode, unresolvedNode]);
    selectTool('text');
    await waitFor(() => expect(listLibraryFonts).toHaveBeenCalled());

    // [R2-M1 (a)] 既存文字レイヤー 11 をインライン編集中（preview 送出済み）に同一レイヤーで
    // openFloatingEditor(11, 'text') を呼んでも cancelPreview をスキップせず textEdit を維持する
    act(() => {
      startInlineTextEditForLayer(11);
      updateInlineTextParams({ text: '仮更新中' });
    });
    await waitFor(() => {
      const steps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(steps.some((s) => s.type === 'updateTextLayer' && s.commitMode === 'preview')).toBe(
        true,
      );
    });
    vi.mocked(stepEdit).mockClear();
    act(() => {
      openFloatingEditor(11, 'text');
    });
    expect(useImageStore.getState().textEdit?.layerId).toBe(11);
    expect(useImageStore.getState().floatingEditor).toEqual({ layerId: 11, tab: 'text' });
    const afterOpenSteps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
    expect(afterOpenSteps.some((s) => s.type === 'cancelPreview')).toBe(false);

    // [R2-M3 (a)] インライン編集中も fontSlots が未解決穴を保持し、ToolSettings → TextDetailPopover と
    // ImageTextPane の両方で TTC 補助チップが元の添字 1 の faceIndex=2 を表示する（前詰めズレしない）
    expect(useImageStore.getState().textEdit?.fontSlots).toEqual([
      LIB_FONT_SANS.itemId,
      null,
      LIB_FONT_TTC.itemId,
    ]);
    const capView = render(<ToolSettings />);
    fireEvent.click(screen.getByRole('button', { name: t.text.detailButton }));
    expect(screen.getByText(/ヒラギノ角ゴシック.*書体 2/)).toBeInTheDocument();
    expect(screen.queryByText(/ヒラギノ角ゴシック.*書体 1/)).toBeNull();
    capView.unmount();

    // [R2-M3 (b)] インライン編集中に applyFontSelection を呼んでも元スロットの faceIndex=2 を維持し
    // fontChanged=true になる（未解決スロット削除と fallbackFaceIndices 短縮が同期する）
    act(() => {
      applyFontSelection(LIB_FONT_SANS.itemId, 0, 11);
    });
    expect(useImageStore.getState().textEdit?.fontChanged).toBe(true);
    expect(useImageStore.getState().textEdit?.params.fallbackFaceIndices).toEqual([2]);
    expect(useImageStore.getState().textEdit?.fontItemIds).toEqual([
      LIB_FONT_SANS.itemId,
      LIB_FONT_TTC.itemId,
    ]);
    act(() => {
      cancelTextEdit();
    });

    // [R2-M3 (c)] 非インラインでも ToolSettings → TextDetailPopover で TTC が書体 2 表示になり、
    // 主書体未解決レイヤー（layer 12）では ImageTextPane・TextDetailPopover とも「+ 追加」が disabled
    act(() => {
      selectLayer(11);
    });
    const capNonInline = render(<ToolSettings />);
    fireEvent.click(screen.getByRole('button', { name: t.text.detailButton }));
    expect(screen.getByText(/ヒラギノ角ゴシック.*書体 2/)).toBeInTheDocument();
    capNonInline.unmount();

    act(() => {
      selectLayer(12);
    });
    const paneUnresolved = render(
      <LayerEditorBody layer={unresolvedLayer} tab="text" onSelectTab={vi.fn()} />,
    );
    expect(
      within(paneUnresolved.container).getByRole('button', { name: t.text.fallbackAdd }),
    ).toBeDisabled();
    paneUnresolved.unmount();
    const capUnresolved = render(<ToolSettings />);
    fireEvent.click(screen.getByRole('button', { name: t.text.detailButton }));
    expect(screen.getByRole('button', { name: t.text.fallbackAdd })).toBeDisabled();
    capUnresolved.unmount();

    // [R2-M1 (b)] 新規 textEdit（isNew=true, layerId=null）中に背景選択済み状態から
    // selectLayer(null) を呼んでも addTextLayer で自動確定される
    act(() => {
      selectLayer(null);
      startNewInlineTextEdit({ x: 30, y: 40 }, 'point');
      updateInlineTextParams({ text: '背景クリック確定' });
    });
    vi.mocked(stepEdit).mockClear();
    act(() => {
      selectLayer(null);
    });
    expect(useImageStore.getState().textEdit).toBeNull();
    await waitFor(() => {
      const steps = vi.mocked(stepEdit).mock.calls.flatMap((c) => c[1] as EditStepDto[]);
      expect(steps.some((s) => s.type === 'addTextLayer')).toBe(true);
    });

    // [R2-M2] 非インライン ImageTextPane で IPC が rejected になった場合、bodyDraft が元の params.text へ戻る
    act(() => {
      selectLayer(11);
    });
    const prevImpl = vi.mocked(stepEdit).getMockImplementation()!;
    vi.mocked(stepEdit).mockImplementationOnce(async (session, steps, vp) => {
      const baseRes = await prevImpl(session, steps, vp);
      return {
        ...baseRes,
        rejected: {
          index: 0,
          problem: { code: 'Invalid', message: '拒否テスト', issues: [] },
        },
      };
    });
    const paneReject = render(
      <LayerEditorBody layer={partialLayer} tab="text" onSelectTab={vi.fn()} />,
    );
    const bodyArea = within(paneReject.container).getByRole('textbox', {
      name: t.text.bodyTextLabel,
    }) as HTMLTextAreaElement;
    fireEvent.change(bodyArea, { target: { value: '拒否される本文' } });
    await waitFor(() => {
      expect(bodyArea.value).toBe('元の本文');
    });
    paneReject.unmount();
    if (prevImpl) vi.mocked(stepEdit).mockImplementation(prevImpl);

    // [R2-m1] TextRangeSlider で change と pointerup が同一ティックに起きても最新値が onCommit へ渡る
    const onPreview = vi.fn();
    const onCommit = vi.fn(() => null);
    const sliderView = render(
      <TextRangeSlider
        ariaLabel="同ティックテスト"
        min={8}
        max={240}
        step={1}
        value={48}
        scopeKey={11}
        onPreview={onPreview}
        onCommit={onCommit}
        onMerge={vi.fn(() => null)}
        onCancel={vi.fn()}
        onSeal={vi.fn()}
      />,
    );
    const sliderEl = within(sliderView.container).getByRole('slider', { name: '同ティックテスト' });
    fireEvent.pointerDown(sliderEl, { button: 0, pointerId: 55 });
    fireEvent.change(sliderEl, { target: { value: '120' } });
    fireEvent.pointerUp(window, { pointerId: 55 });
    expect(onCommit).toHaveBeenCalledWith(120);
    sliderView.unmount();

    // [R2-m2] FontPickerPopover で Mac フォント取込飛行中にトリガー再クリックで閉じ→再オープンすると
    // 旧取込完了が onPick へ漏れない
    let resolveSlowImport!: (v: ImportedFontDto) => void;
    vi.mocked(importSystemFont).mockImplementationOnce(
      () =>
        new Promise<ImportedFontDto>((res) => {
          resolveSlowImport = res;
        }),
    );
    const onPick = vi.fn();
    const fpView = render(
      <FontPickerPopover selectedItemId={LIB_FONT_SANS.itemId} onPick={onPick} />,
    );
    const trigger = within(fpView.container).getByRole('button', { name: t.text.fontButtonLabel });
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole('tab', { name: t.text.fontTabMac }));
    await waitFor(() => expect(screen.getByText('Helvetica Neue Medium')).toBeInTheDocument());
    fireEvent.click(screen.getByText('Helvetica Neue Medium'));
    // トリガー再クリックで閉じ → すぐ再オープン
    fireEvent.click(trigger);
    fireEvent.click(trigger);
    await act(async () => {
      resolveSlowImport({
        itemId: 999,
        hash: FONT_HASH_C,
        ext: 'ttc',
        alreadyExisted: false,
      });
      await Promise.resolve();
    });
    expect(onPick).not.toHaveBeenCalled();
    fpView.unmount();
  });
});
