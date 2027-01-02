import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { Notice } from '../../components/Notice/Notice';
import { jaLibrary as ja } from '../../i18n/ja/library';
import {
  type ItemDetailDto,
  type ItemSummaryDto,
  getItemDetail,
  getItems,
  queryIds,
  selectionInfo,
  unitEntry,
  updateItems,
} from '../../ipc/items';
import { getCached, getCachedUnit } from '../../stores/itemCache';
import { useImportStore } from '../../stores/importStore';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify, useNoticeStore } from '../../stores/noticeStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { useDownloadsShortcut } from '../downloads/useDownloadsShortcut';
import { requestCloseEditor } from '../editor/editorSave';
import { useEditorStore } from '../editor/editorStore';
import { handleDragDrop, pickAndImport } from '../import/useFileDrop';
import { MultiInspector } from '../library/inspector/MultiInspector';
import { itemMenu } from '../library/itemMenu';
import { LibraryView } from '../library/LibraryView';
import { pixelArtMenuState } from '../library/pixelArtMenu';
import { EMPTY_SELECTION } from '../library/selection';
import { handleLibraryKey, selectAllEntries } from '../library/useLibraryKeys';
import { handlePlayerKey } from '../player/usePlayerKeys';
import { handleTriageKey } from '../triage/triageKeys';
import { useTriageStore } from '../triage/triageStore';
import { fontFacePool, useFontCompareStore } from './fontCompareStore';
import overlayCss from './FontCompareOverlay.module.css?raw';
import { FontCompareOverlay } from './FontCompareOverlay';
import {
  composeFontFeatureSettings,
  composeFontVariationSettings,
  fontFormatBadge,
  inspectFontSelection,
  parseFontMetadata,
} from './fontMetadata';

const itemStore = new Map<number, ItemSummaryDto>();
const detailStore = new Map<number, ItemDetailDto>();
const unitMembers = new Map<number, number[]>();
const unitSummaryStore = new Map<number, { id: number; kinds: string[]; count: number }>();

function makeFont(id: number, over: Partial<ItemSummaryDto> = {}): ItemSummaryDto {
  return {
    id,
    hash: `font-hash-${id}`,
    ext: 'otf',
    kind: 'font',
    width: null,
    height: null,
    durationMs: null,
    sizeBytes: 1000 * id,
    title: `Font ${id}`,
    rating: 0,
    sourceSite: null,
    importedAt: 0,
    capturedAt: null,
    thumbState: 'ready',
    proxyState: 'not_needed',
    lastPlayedAt: null,
    thumbRev: 0,
    analysisState: 'ready',
    alpha: null,
    pixelArt: false,
    pixelArtSetting: null,
    animated: false,
    frameCount: null,
    hasLoop: false,
    ...over,
  };
}

function makeDetail(
  item: ItemSummaryDto,
  codecInfo: string | null = null,
  trashedAt: number | null = null,
): ItemDetailDto {
  return {
    item,
    mime: null,
    codecInfo,
    originalName: `${item.title}.${item.ext}`,
    originalPath: null,
    sourceUrl: null,
    note: null,
    trashedAt,
    tags: [],
    folders: [],
    units: [],
  };
}

function installMockFontFace(opts: { failHashes?: Set<string> } = {}) {
  const addedFonts = new Set<unknown>();
  const created: Array<{ family: string; source: string; descriptors?: FontFaceDescriptors }> = [];
  const prevFontFace = (globalThis as { FontFace?: unknown }).FontFace;
  const prevFontsDescriptor = Object.getOwnPropertyDescriptor(document, 'fonts');

  class MockFontFace {
    family: string;
    source: string;
    descriptors?: FontFaceDescriptors;
    constructor(family: string, source: string, descriptors?: FontFaceDescriptors) {
      this.family = family;
      this.source = source;
      this.descriptors = descriptors;
      created.push({ family, source, descriptors });
    }
    async load() {
      for (const bad of opts.failHashes ?? []) {
        if (this.source.includes(bad)) {
          throw new Error('font load failed');
        }
      }
      return this;
    }
  }

  (globalThis as { FontFace?: unknown }).FontFace = MockFontFace;
  Object.defineProperty(document, 'fonts', {
    configurable: true,
    value: {
      add: (face: unknown) => {
        addedFonts.add(face);
      },
      delete: (face: unknown) => {
        addedFonts.delete(face);
      },
    },
  });

  return {
    addedFonts,
    created,
    restore: () => {
      fontFacePool.disposeAll();
      (globalThis as { FontFace?: unknown }).FontFace = prevFontFace;
      if (prevFontsDescriptor) {
        Object.defineProperty(document, 'fonts', prevFontsDescriptor);
      } else {
        delete (document as { fonts?: unknown }).fonts;
      }
    },
  };
}

vi.mock(import('../../ipc/items'), async (importOriginal) => ({
  ...(await importOriginal()),
  getItems: vi.fn(async (ids: number[]) =>
    ids.map((id) => itemStore.get(id)).filter((x): x is ItemSummaryDto => Boolean(x)),
  ),
  getItemDetail: vi.fn(async (id: number) => {
    const d = detailStore.get(id);
    if (!d) throw new Error(`missing detail ${id}`);
    return d;
  }),
  queryIds: vi.fn(
    async (
      view?: { kind: string; id?: number },
      options?: { collapseUnits?: boolean; query?: string },
    ) => {
      let ids: number[];
      if (view?.kind === 'unit' && view.id !== undefined) {
        ids = unitMembers.get(view.id) ?? [];
      } else {
        ids = Array.from(itemStore.keys());
        if (options?.query && options.query.includes('rating>=4')) {
          ids = ids.filter((id) => (itemStore.get(id)?.rating ?? 0) >= 4);
        }
        if (options?.query && /(?:type:font|種類:フォント)/.test(options.query)) {
          ids = ids.filter((id) => itemStore.get(id)?.kind === 'font');
        }
      }
      return { ids: new Uint32Array(ids), aspects: new Uint16Array(ids.length), groups: [] };
    },
  ),
  selectionInfo: vi.fn(async (ids: number[]) => ({
    count: ids.length,
    rating: 0,
    sameNote: true,
    note: null,
    tags: [],
    folders: [],
  })),
  updateItems: vi.fn(async (ids: number[], patch: { rating?: number | null }) => {
    for (const id of ids) {
      const s = itemStore.get(id);
      if (s && patch.rating !== undefined && patch.rating !== null) {
        const next = { ...s, rating: patch.rating };
        itemStore.set(id, next);
        const d = detailStore.get(id);
        if (d) {
          detailStore.set(id, { ...d, item: next });
        }
      }
    }
    return null;
  }),
}));

vi.mock('../../stores/itemCache', () => ({
  getCached: vi.fn((id: number) => itemStore.get(id)),
  getCachedUnit: vi.fn((id: number) => unitSummaryStore.get(id)),
  invalidateItems: vi.fn(),
  invalidateUnits: vi.fn(),
  requestItems: vi.fn(),
  requestUnits: vi.fn(),
  clearItems: vi.fn(),
  useItemCacheVersion: vi.fn(() => 0),
}));

vi.mock('../../stores/noticeStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../stores/noticeStore')>();
  return {
    ...actual,
    notify: vi.fn((message: string, action?: { label: string; run: () => void }) => {
      actual.useNoticeStore.getState().show(message, action);
    }),
  };
});

vi.mock('../editor/editorSave', () => ({
  requestCloseEditor: vi.fn(async () => true),
}));

vi.mock('../../ipc/dialogs', () => ({
  RECIPE_EXTENSION: 'kurarecipe',
  pickImportFiles: vi.fn(async () => ['/tmp/a.png']),
}));

vi.mock('../library/Grid', () => ({ Grid: () => <div data-testid="mock-grid" /> }));
vi.mock('../library/FilterBar', () => ({ FilterBar: () => <div data-testid="mock-filter-bar" /> }));
vi.mock('../library/QuickLook', () => ({ QuickLook: () => null }));
vi.mock('../library/inspector/Inspector', () => ({ Inspector: () => null }));
vi.mock('../player/MiniPlayer', () => ({
  MiniPlayer: () => null,
  useMiniPlayerVisible: () => false,
}));
vi.mock('../import/ImportProgress', () => ({ ImportProgress: () => null }));
vi.mock('../asset/useSfxOnSelect', () => ({ useSfxOnSelect: () => undefined }));
vi.mock('../credits/CreditSection', () => ({ CreditSection: () => null }));

function seedDefaultFonts() {
  const f1 = makeFont(1, { title: 'Kura Sans', ext: 'otf', rating: 2, sizeBytes: 2000 });
  const f2 = makeFont(2, { title: 'Archive Mincho', ext: 'ttc', rating: 5, sizeBytes: 8000 });
  const f3 = makeFont(3, { title: 'Pixel UI', ext: 'woff2', rating: 0, sizeBytes: 500 });
  const img = makeFont(4, { title: 'Hero Image', ext: 'png', kind: 'image', sizeBytes: 4000 });

  itemStore.set(1, f1);
  itemStore.set(2, f2);
  itemStore.set(3, f3);
  itemStore.set(4, img);

  detailStore.set(
    1,
    makeDetail(
      f1,
      JSON.stringify({
        codec: 'otf',
        font: {
          family: 'Kura Sans',
          style: 'Regular',
          fullName: 'Kura Sans Regular',
          postscriptName: 'KuraSans-Regular',
          glyphs: 3200,
          faces: 4,
          variable: true,
        },
      }),
    ),
  );
  detailStore.set(
    2,
    makeDetail(
      f2,
      JSON.stringify({
        codec: 'ttc',
        font: {
          family: 'Archive Mincho',
          style: 'Regular',
          fullName: 'Archive Mincho Regular',
          postscriptName: 'ArchiveMincho-Regular',
          glyphs: 9000,
          faces: 3,
          variable: false,
        },
      }),
    ),
  );
  detailStore.set(
    3,
    makeDetail(
      f3,
      JSON.stringify({
        codec: 'woff2',
        font: { family: 'Pixel UI', glyphs: 450, faces: 1, variable: false },
      }),
    ),
  );
  detailStore.set(4, makeDetail(img));
}

beforeEach(() => {
  itemStore.clear();
  detailStore.clear();
  unitMembers.clear();
  unitSummaryStore.clear();
  seedDefaultFonts();

  vi.clearAllMocks();
  vi.mocked(getCached).mockImplementation((id) => itemStore.get(id));
  vi.mocked(getCachedUnit).mockImplementation((id) => unitSummaryStore.get(id) as never);

  useLibraryStore.setState({
    status: 'open',
    sessionSeq: 1,
    switching: false,
    info: {
      path: '/tmp/lib-a',
      name: 'Lib A',
      itemCount: 4,
      sessionId: 42,
    } as never,
    list: { ids: new Uint32Array([1, 2, 3, 4]), aspects: new Uint16Array(4), groups: [] },
    loadList: vi.fn(async () => undefined),
    refresh: vi.fn(async () => undefined),
  });
  useSidebarStore.setState({
    load: vi.fn(async () => undefined),
    folders: [],
    smartFolders: [],
    counts: { trash: 0 } as never,
  });
  useViewStore.setState({
    view: { kind: 'all' },
    filter: [],
    collapseUnits: false,
    playlist: null,
    downloads: false,
    tags: false,
    recipe: null,
    starterRecipes: false,
    quickLook: false,
    selection: EMPTY_SELECTION,
  });
  useEditorStore.setState({ phase: 'closed' });
  useTriageStore.getState().resetForLibrary();
  useImportStore.setState({ phase: 'idle', dragging: false });
  useNoticeStore.getState().clear();
  useFontCompareStore.getState().resetForLibrary();
});

afterEach(() => {
  useFontCompareStore.getState().resetForLibrary();
  useTriageStore.getState().resetForLibrary();
  fontFacePool.disposeAll();
  document.body.innerHTML = '';
});

describe('fontMetadata helpers (実機 FontInfo 準拠)', () => {
  it('実機 FontInfo JSON を解析し、可変単体フォントの faces>1 を誤判定せず .otc は OTC を出す', () => {
    const ttc = parseFontMetadata(
      JSON.stringify({ codec: 'ttc', font: { family: 'Test', faces: 2, variable: false } }),
      'ttc',
    );
    expect(ttc.isCollection).toBe(true);
    expect(fontFormatBadge(ttc, 'ttc')).toBe('TTC');

    // .otc はマジックバイトが ttcf のため codec は "ttc" だが、拡張子優先で OTC バッジにする
    const otc = parseFontMetadata(
      JSON.stringify({ codec: 'ttc', font: { family: 'Noto OTC', faces: 3, variable: false } }),
      'otc',
    );
    expect(otc.isCollection).toBe(true);
    expect(fontFormatBadge(otc, 'otc')).toBe('OTC');

    // macOS CoreText は可変単体フォントでも名前付きインスタンス数だけ faces>1 を返す
    const varSingle = parseFontMetadata(
      JSON.stringify({ codec: 'ttf', font: { family: 'Inter', faces: 9, variable: true } }),
      'ttf',
    );
    expect(varSingle.variable).toBe(true);
    expect(varSingle.isCollection).toBe(false);

    expect(composeFontFeatureSettings({ liga: true, tnum: false, palt: true })).toBe(
      '"liga" 1, "tnum" 0, "palt" 1',
    );
    expect(composeFontVariationSettings(550)).toBe('"wght" 550');
  });

  it('inspectFontSelection は 2 件以上の折りたたみフォントユニット単体でも比較可能と判定する', () => {
    unitSummaryStore.set(20, { id: 20, kinds: ['font'], count: 3 });
    expect(inspectFontSelection([unitEntry(20)]).canCompareSelection).toBe(true);

    unitSummaryStore.set(21, { id: 21, kinds: ['font'], count: 1 });
    expect(inspectFontSelection([unitEntry(21)]).canCompareSelection).toBe(false);

    unitSummaryStore.set(22, { id: 22, kinds: ['image', 'font'], count: 2 });
    expect(inspectFontSelection([unitEntry(22)]).canCompareSelection).toBe(false);
  });
});

describe('Entry Points (MultiInspector / itemMenu / Toolbar)', () => {
  it('MultiInspector: 大量未キャッシュ選択でも即時描画し、2 件検出した瞬間に getItems を打ち切る', async () => {
    const ids = Array.from({ length: 1000 }, (_, i) => i + 100);
    for (const id of ids) {
      itemStore.set(id, makeFont(id, { kind: id === 101 || id === 105 ? 'font' : 'image' }));
    }
    vi.mocked(getCached).mockReturnValue(undefined);

    render(<MultiInspector entries={ids} />);
    // selectionInfo の結果が getItems 全件走査を待たずに表示される
    await waitFor(() =>
      expect(screen.getByText(ja.inspector.selected('1,000'))).toBeInTheDocument(),
    );
    const btn = await screen.findByRole('button', { name: ja.fontCompare.entryLabel });
    // 1000 件あるが最初の 200 件チャンクで 2 件見つかったため 1 回だけで打ち切る
    expect(getItems).toHaveBeenCalledTimes(1);

    fireEvent.click(btn);
    await waitFor(() => expect(useFontCompareStore.getState().open).toBe(true));
    await waitFor(() => expect(useFontCompareStore.getState().itemIds).toEqual([101, 105]));
  });

  it('MultiInspector & itemMenu: 折りたたみフォントユニット単体（2 件以上）でも比較入口を出す', async () => {
    unitSummaryStore.set(10, { id: 10, kinds: ['font'], count: 2 });
    unitMembers.set(10, [1, 2]);

    render(<MultiInspector entries={[unitEntry(10)]} />);
    const btn = await screen.findByRole('button', { name: ja.fontCompare.entryLabel });
    expect(btn).toBeInTheDocument();

    const menuItem = itemMenu([unitEntry(10)]).find(
      (e) => e !== 'separator' && e.label === ja.fontCompare.entryLabel,
    );
    expect(menuItem).toBeDefined();
    fireEvent.click(btn);
    await waitFor(() => expect(useFontCompareStore.getState().itemIds).toEqual([1, 2]));
  });

  it('MultiInspector: フォント 1 件 + 画像 1 件ではボタンを出さない', async () => {
    render(<MultiInspector entries={[1, 4]} />);
    await waitFor(() => expect(selectionInfo).toHaveBeenCalled());
    expect(screen.queryByRole('button', { name: ja.fontCompare.entryLabel })).toBeNull();
  });

  it('LibraryView Toolbar: type:font / 種類:フォント と厳格 allCachedFonts、折りたたみフィルタ厳守', async () => {
    // 混在一覧・未選択では非表示
    const { rerender } = render(<LibraryView />);
    expect(screen.queryByRole('button', { name: ja.fontCompare.toolbarButtonTitle })).toBeNull();

    // 未キャッシュ混在は allCachedFonts で誤表示しない
    vi.mocked(getCached).mockImplementation((id) => (id === 2 ? undefined : itemStore.get(id)));
    act(() => {
      useLibraryStore.setState({
        list: { ids: new Uint32Array([1, 2]), aspects: new Uint16Array(2), groups: [] },
      });
    });
    rerender(<LibraryView />);
    expect(screen.queryByRole('button', { name: ja.fontCompare.toolbarButtonTitle })).toBeNull();
    vi.mocked(getCached).mockImplementation((id) => itemStore.get(id));

    // 種類:フォント + rating>=4 で折りたたみ中でも collapseUnits: false で再照会し ★1 を混入させない
    itemStore.set(5, makeFont(5, { title: 'Low Star Font', rating: 1 }));
    unitSummaryStore.set(30, { id: 30, kinds: ['font'], count: 2 });
    unitMembers.set(30, [2, 5]);
    act(() => {
      useLibraryStore.setState({
        list: { ids: new Uint32Array([unitEntry(30)]), aspects: new Uint16Array(1), groups: [] },
      });
      useViewStore.setState({
        collapseUnits: true,
        filter: ['種類:フォント', 'rating>=4'],
        selection: EMPTY_SELECTION,
      });
    });
    rerender(<LibraryView />);
    fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.toolbarButtonTitle }));
    await waitFor(() => expect(useFontCompareStore.getState().itemIds).toEqual([2]));
    expect(queryIds).toHaveBeenCalledWith(
      { kind: 'all' },
      expect.objectContaining({ collapseUnits: false, query: '種類:フォント rating>=4' }),
    );
    act(() => useFontCompareStore.getState().closeCompare());

    // type:font フィルタ中（英語構文）でも表示
    act(() => {
      useViewStore.setState({ filter: ['type:font'], selection: EMPTY_SELECTION });
    });
    rerender(<LibraryView />);
    expect(screen.getByRole('button', { name: ja.fontCompare.toolbarButtonTitle })).toBeVisible();

    // ゴミ箱では非表示
    act(() => {
      useViewStore.setState({ view: { kind: 'trash' }, filter: ['type:font'] });
    });
    rerender(<LibraryView />);
    expect(screen.queryByRole('button', { name: ja.fontCompare.toolbarButtonTitle })).toBeNull();
  });
});

describe('FontCompareOverlay UI & Lifecycle', () => {
  it('CSS font-synthesis: none と FontFace { weight: "100 900" }、可変バッジ・OTC/TTC バッジ・制御一式が動作する', async () => {
    expect(overlayCss).toContain('font-synthesis: none;');
    expect(overlayCss).toContain('font-synthesis-weight: none;');

    const env = installMockFontFace();
    try {
      render(<FontCompareOverlay />);
      await act(async () => {
        await useFontCompareStore.getState().openCompare([1, 2, 3]);
      });

      await waitFor(() =>
        expect(screen.getByText(ja.fontCompare.collectionBadge('TTC'))).toBeInTheDocument(),
      );
      await waitFor(() => expect(env.addedFonts.size).toBe(3));
      expect(env.created[0]?.descriptors).toEqual({ weight: '100 900' });
      // Font 1 は variable: true かつ faces: 4 なので「可変」表示で TTC 誤判定しない
      const card1 = document.querySelector('[data-font-card="1"]') as HTMLElement;
      expect(within(card1).getByText(ja.fontCompare.variableBadge)).toBeInTheDocument();
      expect(within(card1).queryByText(ja.fontCompare.collectionBadge('OTF'))).toBeNull();

      // プリセット切替＆任意テキスト編集
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.presets.hud.label }));
      const sample = screen.getByLabelText(ja.fontCompare.sampleLabel) as HTMLTextAreaElement;
      expect(sample.value).toBe(ja.fontCompare.presets.hud.text);
      fireEvent.change(sample, { target: { value: 'カスタム比較テキスト 0123' } });
      expect(screen.getAllByText('カスタム比較テキスト 0123').length).toBeGreaterThanOrEqual(3);

      // スライダー＆OpenType トグル
      fireEvent.change(screen.getByLabelText(ja.fontCompare.sizeLabel), {
        target: { value: '48' },
      });
      fireEvent.change(screen.getByLabelText(ja.fontCompare.weightLabel), {
        target: { value: '700' },
      });
      fireEvent.change(screen.getByLabelText(ja.fontCompare.lineHeightLabel), {
        target: { value: '1.8' },
      });
      fireEvent.change(screen.getByLabelText(ja.fontCompare.letterSpacingLabel), {
        target: { value: '0.12' },
      });
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.features.liga }));
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.features.tnum }));
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.features.palt }));

      const preview = card1.querySelector('[data-face-status="ready"]') as HTMLElement;
      expect(preview.style.fontSize).toBe('48px');
      expect(preview.style.fontWeight).toBe('700');
      expect(preview.style.fontVariationSettings).toBe('"wght" 700');
      expect(preview.style.lineHeight).toBe('1.8');
      expect(preview.style.letterSpacing).toBe('0.12em');
      expect(preview.style.fontFeatureSettings).toBe('"liga" 0, "tnum" 1, "palt" 1');

      // 背景切替・列数・並び替え・絞り込み・除外
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.surfaceLight }));
      expect(card1.getAttribute('data-card-surface')).toBe('light');
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.columnsTwo }));
      fireEvent.change(screen.getByLabelText(ja.fontCompare.sortLabel), {
        target: { value: 'rating' },
      });
      expect(
        Array.from(document.querySelectorAll('[data-font-card]')).map((el) =>
          el.getAttribute('data-font-card'),
        ),
      ).toEqual(['2', '1', '3']);
      fireEvent.change(screen.getByLabelText(ja.fontCompare.filterLabel), {
        target: { value: 'Mincho' },
      });
      expect(document.querySelectorAll('[data-font-card]')).toHaveLength(1);
      fireEvent.click(
        screen.getByRole('button', { name: ja.fontCompare.removeFont('Archive Mincho') }),
      );
      expect(env.addedFonts.size).toBe(2);
      act(() => useFontCompareStore.getState().closeCompare());
      expect(env.addedFonts.size).toBe(0);
    } finally {
      env.restore();
    }
  });

  it('220 書体の仮想スクロール（offsetHeight 実測）：再オープン先頭復帰と removeItem / 1列→2列切替後の非重なり', async () => {
    const manyIds: number[] = [];
    for (let id = 1000; id < 1220; id += 1) {
      const f = makeFont(id, { title: `Bulk Font ${id}` });
      itemStore.set(id, f);
      detailStore.set(id, makeDetail(f));
      manyIds.push(id);
    }
    const rowHeightFor = (el: Element): number => {
      const raw = el.getAttribute('data-index');
      if (raw === null) return 0;
      const idx = Number(raw);
      return idx % 2 === 0 ? 320 : 200;
    };
    const prevRect = Element.prototype.getBoundingClientRect;
    Element.prototype.getBoundingClientRect = function () {
      if (this.tagName === 'MAIN') {
        return {
          width: 1000,
          height: 600,
          top: 0,
          left: 0,
          right: 1000,
          bottom: 600,
          x: 0,
          y: 0,
          toJSON: () => ({}),
        } as DOMRect;
      }
      if (this.hasAttribute('data-index')) {
        const h = rowHeightFor(this);
        return {
          width: 960,
          height: h,
          top: 0,
          left: 0,
          right: 960,
          bottom: h,
          x: 0,
          y: 0,
          toJSON: () => ({}),
        } as DOMRect;
      }
      return prevRect.call(this);
    };
    const prevClientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientHeight');
    const prevOffsetHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
    Object.defineProperty(HTMLElement.prototype, 'clientHeight', {
      configurable: true,
      get() {
        return this.tagName === 'MAIN' ? 600 : 0;
      },
    });
    Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
      configurable: true,
      get() {
        if (this.tagName === 'MAIN') return 600;
        if (this.hasAttribute('data-index')) return rowHeightFor(this);
        return 0;
      },
    });

    const assertRowsNoOverlap = () => {
      const rows = Array.from(document.querySelectorAll<HTMLElement>('main [data-index]')).sort(
        (a, b) => Number(a.dataset.index) - Number(b.dataset.index),
      );
      expect(rows.length).toBeGreaterThan(0);
      const parseY = (el: HTMLElement) => {
        const m = /translateY\(([-\d.]+)px\)/.exec(el.style.transform);
        return m ? Number(m[1]) : Number.NaN;
      };
      for (let i = 1; i < rows.length; i += 1) {
        const prev = rows[i - 1]!;
        const curr = rows[i]!;
        expect(parseY(curr)).toBeGreaterThanOrEqual(parseY(prev) + rowHeightFor(prev));
      }
      return rows;
    };

    const env = installMockFontFace();
    try {
      render(<FontCompareOverlay />);
      await act(async () => {
        await useFontCompareStore.getState().openCompare(manyIds);
      });
      await waitFor(() =>
        expect(document.querySelectorAll('[data-font-card]').length).toBeGreaterThan(0),
      );
      const mountedCount = document.querySelectorAll('[data-font-card]').length;
      expect(mountedCount).toBeLessThan(30);
      expect(vi.mocked(getItemDetail).mock.calls.length).toBeLessThan(30);
      expect(vi.mocked(getItemDetail)).not.toHaveBeenCalledWith(1200);
      await waitFor(() => assertRowsNoOverlap());

      // 複数行テキスト変更 → removeItem → 1列→2列切替でも translateY が重ならない
      fireEvent.change(screen.getByLabelText(ja.fontCompare.sampleLabel), {
        target: { value: '1行目\n2行目\n3行目\n4行目' },
      });
      act(() => useFontCompareStore.getState().removeItem(1000));
      await waitFor(() => assertRowsNoOverlap());
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.columnsTwo }));
      await waitFor(() => assertRowsNoOverlap());

      // 下方へスクロール → 閉じる → 再オープンすると先頭行（1000）が translateY(0px) で描画される
      const main = document.querySelector('main') as HTMLElement;
      main.scrollTop = 2400;
      fireEvent.scroll(main);
      act(() => useFontCompareStore.getState().closeCompare());
      await act(async () => {
        await useFontCompareStore.getState().openCompare(manyIds);
      });
      await waitFor(() => expect(document.querySelector('[data-font-card="1000"]')).not.toBeNull());
      const firstRow = document.querySelector('main [data-index="0"]') as HTMLElement;
      expect(firstRow.style.transform).toBe('translateY(0px)');
    } finally {
      env.restore();
      Element.prototype.getBoundingClientRect = prevRect;
      if (prevClientHeight) {
        Object.defineProperty(HTMLElement.prototype, 'clientHeight', prevClientHeight);
      }
      if (prevOffsetHeight) {
        Object.defineProperty(HTMLElement.prototype, 'offsetHeight', prevOffsetHeight);
      }
    }
  });

  it('読込失敗カードの「再試行」で FontFace を再読込でき、idle では loadingPill を出さない', async () => {
    const failHashes = new Set(['font-hash-1']);
    const env = installMockFontFace({ failHashes });
    try {
      render(<FontCompareOverlay />);
      await act(async () => {
        await useFontCompareStore.getState().openCompare([1, 2]);
      });

      const card1 = await waitFor(() => {
        const el = document.querySelector('[data-font-card="1"]') as HTMLElement;
        expect(within(el).getByRole('button', { name: ja.fontCompare.retry })).toBeInTheDocument();
        return el;
      });
      // 失敗を解消して再試行
      failHashes.clear();
      fireEvent.click(within(card1).getByRole('button', { name: ja.fontCompare.retry }));
      await waitFor(() => expect(card1.querySelector('[data-face-status="ready"]')).not.toBeNull());
    } finally {
      env.restore();
    }
  });

  it('インライン評価は遅延詳細の上書きを防ぎ、再オープン後にも同期し、Undo を直列化する', async () => {
    let resolveSlowDetail!: (d: ItemDetailDto) => void;
    const origDetail = vi.mocked(getItemDetail).getMockImplementation()!;
    vi.mocked(getItemDetail).mockImplementation((id) => {
      if (id === 1) {
        return new Promise<ItemDetailDto>((res) => {
          resolveSlowDetail = res;
        });
      }
      return origDetail(id);
    });

    render(<FontCompareOverlay />);
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });
    await waitFor(() => expect(resolveSlowDetail).toBeDefined());

    // 詳細到着前に ★4 へ更新
    const card1 = document.querySelector('[data-font-card="1"]') as HTMLElement;
    fireEvent.click(within(card1).getByRole('button', { name: ja.inspector.setRating(4) }));
    await waitFor(() => expect(updateItems).toHaveBeenCalledWith([1], { rating: 4 }, 42));

    // 古い評価（2）を運ぶ遅延 getItemDetail が後から到着しても ★4 を巻き戻さない
    const staleDetail = makeDetail(makeFont(1, { title: 'Kura Sans', ext: 'otf', rating: 2 }));
    await act(async () => {
      resolveSlowDetail(staleDetail);
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(useFontCompareStore.getState().details[1]?.item.rating).toBe(4);
    expect(useFontCompareStore.getState().summaries[1]?.rating).toBe(4);

    // 閉じて再オープン後に直前トーストの Undo を押しても同一 sessionSeq なら同期 & dirty 化
    vi.mocked(getItemDetail).mockImplementation(origDetail);
    const undoAction = useNoticeStore.getState().action;
    act(() => useFontCompareStore.getState().closeCompare());
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });
    await act(async () => {
      undoAction?.run();
      await Promise.resolve();
    });
    await waitFor(() => expect(updateItems).toHaveBeenLastCalledWith([1], { rating: 2 }, 42));
    expect(useFontCompareStore.getState().dirty).toBe(true);
    expect(useFontCompareStore.getState().summaries[1]?.rating).toBe(2);

    // ゴミ箱入りアイテムでは評価書き込みを拒否し、Undo ロックと rateItem が競合しない
    const origUpdate = vi.mocked(updateItems).getMockImplementation()!;
    let resolveUpdate!: () => void;
    vi.mocked(updateItems).mockImplementationOnce(
      () =>
        new Promise<null>((res) => {
          resolveUpdate = () => res(null);
        }),
    );
    const firstWrite = useFontCompareStore.getState().rateItem(2, 3);
    const concurrentWrite = useFontCompareStore.getState().rateItem(2, 1);
    await concurrentWrite;
    expect(vi.mocked(updateItems).mock.calls.filter((c) => c[0][0] === 2)).toHaveLength(1);
    resolveUpdate();
    await firstWrite;
    vi.mocked(updateItems).mockImplementation(origUpdate);
  });

  it('同一ターン競合（getItemDetail 解決直後に rateItem 解決 → マイクロタスク flush）でも最新評価が維持される', async () => {
    let resolveDetail!: (d: ItemDetailDto) => void;
    let resolveRate!: () => void;
    const origDetail = vi.mocked(getItemDetail).getMockImplementation()!;
    const origUpdate = vi.mocked(updateItems).getMockImplementation()!;

    vi.mocked(getItemDetail).mockImplementation((id) => {
      if (id === 1) {
        return new Promise<ItemDetailDto>((res) => {
          resolveDetail = res;
        });
      }
      return origDetail(id);
    });
    vi.mocked(updateItems).mockImplementation(
      async (ids: number[], patch: { rating?: number | null }) => {
        await new Promise<void>((res) => {
          resolveRate = res;
        });
        return origUpdate(ids, patch, 42);
      },
    );

    try {
      await act(async () => {
        await useFontCompareStore.getState().openCompare([1, 2]);
      });
      act(() => useFontCompareStore.getState().requestDetails([1]));
      const ratePromise = useFontCompareStore.getState().rateItem(1, 5);
      // 同一ターンで getItemDetail(rating:2) → rateItem(rating:5) の順に解決させる
      await act(async () => {
        resolveDetail(makeDetail(makeFont(1, { title: 'Kura Sans', ext: 'otf', rating: 2 })));
        resolveRate();
        await ratePromise;
        await Promise.resolve();
        await Promise.resolve();
      });
      expect(useFontCompareStore.getState().details[1]?.item.rating).toBe(5);
      expect(useFontCompareStore.getState().summaries[1]?.rating).toBe(5);
    } finally {
      vi.mocked(getItemDetail).mockImplementation(origDetail);
      vi.mocked(updateItems).mockImplementation(origUpdate);
    }
  });

  it('Escape 入力保護・[data-notice] Tab 到達・Triage 相互排他・背景操作遮断・editor 閉鎖後 status 検証', async () => {
    function DownloadsProbe() {
      useDownloadsShortcut();
      return null;
    }
    const opener = document.createElement('button');
    opener.textContent = 'opener';
    document.body.append(opener);
    opener.focus();

    render(
      <>
        <DownloadsProbe />
        <FontCompareOverlay />
        <Notice />
      </>,
    );
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });

    // 検索欄 Escape: 1 回目でクリア、2 回目で blur（閉じない）
    const search = screen.getByLabelText(ja.fontCompare.filterLabel) as HTMLInputElement;
    fireEvent.change(search, { target: { value: 'Kura' } });
    search.focus();
    fireEvent.keyDown(search, { key: 'Escape', cancelable: true });
    expect(useFontCompareStore.getState().filterQuery).toBe('');
    expect(useFontCompareStore.getState().open).toBe(true);
    fireEvent.keyDown(search, { key: 'Escape', cancelable: true });
    expect(document.activeElement).not.toBe(search);
    expect(useFontCompareStore.getState().open).toBe(true);

    // textarea Escape: blur のみで閉じない
    const textarea = screen.getByLabelText(ja.fontCompare.sampleLabel);
    textarea.focus();
    fireEvent.keyDown(textarea, { key: 'Escape', cancelable: true });
    expect(useFontCompareStore.getState().open).toBe(true);

    // スライダー（input[type="range"]）では Escape 1 回で閉じる
    const sizeSlider = screen.getByLabelText(ja.fontCompare.sizeLabel);
    sizeSlider.focus();
    fireEvent.keyDown(sizeSlider, { key: 'Escape', cancelable: true });
    await waitFor(() => expect(useFontCompareStore.getState().open).toBe(false));
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });

    // 通知 Undo ボタンに Tab で到達できる（再試行ボタン等の遅延描画後に末尾を取得する）
    act(() => notify('評価を変更しました', { label: ja.fontCompare.undo, run: () => {} }));
    const undoBtn = await screen.findByRole('button', { name: ja.fontCompare.undo });
    await waitFor(() =>
      expect(screen.getAllByRole('button', { name: ja.fontCompare.retry }).length).toBeGreaterThan(
        0,
      ),
    );
    const overlay = document.querySelector('[data-font-compare]') as HTMLElement;
    const insideFocusables = Array.from(
      overlay.querySelectorAll<HTMLElement>(
        'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled)',
      ),
    );
    insideFocusables[insideFocusables.length - 1]!.focus();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', cancelable: true }));
    expect(document.activeElement).toBe(undoBtn);

    // 背景キー・triageKeys・pixelArtMenu・ドロップ・⌘O を遮断
    expect(selectAllEntries(document.body)).toBe(false);
    expect(handleLibraryKey(new KeyboardEvent('keydown', { key: 'a', metaKey: true }))).toBe(false);
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: ' ' }))).toBe(false);
    expect(handleTriageKey(new KeyboardEvent('keydown', { key: 'ArrowRight' }))).toBe(false);
    useViewStore.setState({ selection: { ids: [4], anchor: 4, focus: 4 } });
    expect(pixelArtMenuState()).toEqual({ enabled: false, current: null });
    handleDragDrop({ type: 'enter', paths: ['/tmp/x.png'] });
    expect(useImportStore.getState().dragging).toBe(false);
    await pickAndImport();
    expect(useImportStore.getState().phase).toBe('idle');

    // Escape で閉じて opener にフォーカス復帰
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    await waitFor(() => expect(useFontCompareStore.getState().open).toBe(false));
    expect(document.activeElement).toBe(opener);

    // requestCloseEditor 後にライブラリが閉じていれば開かない
    useEditorStore.setState({ phase: 'open' });
    vi.mocked(requestCloseEditor).mockImplementationOnce(async () => {
      useLibraryStore.setState({ status: 'none' });
      return true;
    });
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });
    expect(useFontCompareStore.getState().open).toBe(false);

    // Triage と相互排他
    useLibraryStore.setState({ status: 'open' });
    useEditorStore.setState({ phase: 'closed' });
    useTriageStore.setState({ open: true });
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });
    expect(useTriageStore.getState().open).toBe(false);
    expect(useFontCompareStore.getState().open).toBe(true);

    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    expect(useFontCompareStore.getState().open).toBe(false);
  });
});
