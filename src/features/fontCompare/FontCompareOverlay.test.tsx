import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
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
import { getCached, getCachedUnit, invalidateItems, invalidateUnits } from '../../stores/itemCache';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify, useNoticeStore } from '../../stores/noticeStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { useDownloadsShortcut } from '../downloads/useDownloadsShortcut';
import { MultiInspector } from '../library/inspector/MultiInspector';
import { itemMenu } from '../library/itemMenu';
import { LibraryView } from '../library/LibraryView';
import { pixelArtMenuState } from '../library/pixelArtMenu';
import { EMPTY_SELECTION } from '../library/selection';
import { handleLibraryKey, selectAllEntries } from '../library/useLibraryKeys';
import { handlePlayerKey } from '../player/usePlayerKeys';
import { fontFacePool, useFontCompareStore } from './fontCompareStore';
import { FontCompareOverlay } from './FontCompareOverlay';
import {
  composeFontFeatureSettings,
  composeFontVariationSettings,
  parseFontMetadata,
} from './fontMetadata';

const itemStore = new Map<number, ItemSummaryDto>();
const detailStore = new Map<number, ItemDetailDto>();
const unitMembers = new Map<number, number[]>();
const unitSummaryStore = new Map<number, { id: number; kinds: string[] }>();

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
  queryIds: vi.fn(async (view?: { kind: string; id?: number }) => {
    const ids =
      view?.kind === 'unit' && view.id !== undefined ? (unitMembers.get(view.id) ?? []) : [];
    return { ids: new Uint32Array(ids), aspects: new Uint16Array(ids.length), groups: [] };
  }),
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
          glyphs: 3200,
          faces: 1,
          variable: true,
          axes: [{ tag: 'wght', min: 200, max: 900 }],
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
          glyphs: 9000,
          faces: 3,
          variable: false,
        },
      }),
    ),
  );
  detailStore.set(
    3,
    makeDetail(f3, JSON.stringify({ codec: 'woff2', font: { family: 'Pixel UI', glyphs: 450 } })),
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
    playlist: null,
    downloads: false,
    tags: false,
    recipe: null,
    starterRecipes: false,
    quickLook: false,
    selection: EMPTY_SELECTION,
  });
  useNoticeStore.getState().clear();
  useFontCompareStore.getState().resetForLibrary();
});

afterEach(() => {
  useFontCompareStore.getState().resetForLibrary();
  fontFacePool.disposeAll();
  document.body.innerHTML = '';
});

describe('fontMetadata helpers', () => {
  it('codecInfo を安全に解析し .ttc / 可変軸・CSS 文字列を組み立てる', () => {
    const ttc = parseFontMetadata(
      JSON.stringify({ codec: 'ttc', font: { family: 'Test', faces: 2, variable: false } }),
      'ttc',
    );
    expect(ttc.isCollection).toBe(true);
    expect(ttc.format).toBe('ttc');

    const otcByExt = parseFontMetadata('{broken', 'otc');
    expect(otcByExt.isCollection).toBe(true);

    const varFont = parseFontMetadata(
      JSON.stringify({
        codec: 'ttf',
        font: { variable: true, axes: [{ tag: 'wght', min: 100, max: 800 }] },
      }),
      'ttf',
    );
    expect(varFont.variable).toBe(true);
    expect(varFont.wghtRange).toEqual({ min: 100, max: 800 });

    expect(composeFontFeatureSettings({ liga: true, tnum: false, palt: true })).toBe(
      '"liga" 1, "tnum" 0, "palt" 1',
    );
    expect(composeFontVariationSettings(550)).toBe('"wght" 550');
  });
});

describe('Entry Points (MultiInspector / itemMenu / Toolbar)', () => {
  it('MultiInspector: フォントが 2 件以上（混在・ユニット展開含む）のとき「フォントを比較」ボタンを出して起動する', async () => {
    unitSummaryStore.set(10, { id: 10, kinds: ['font'] });
    unitMembers.set(10, [1, 2]);
    // ユニット 10 + 画像 4（ユニット展開でフォント 2 件になる）
    render(<MultiInspector entries={[unitEntry(10), 4]} />);
    const btn = await screen.findByRole('button', { name: ja.fontCompare.entryLabel });
    fireEvent.click(btn);
    await waitFor(() => expect(useFontCompareStore.getState().open).toBe(true));
    await waitFor(() => expect(useFontCompareStore.getState().itemIds).toEqual([1, 2]));
  });

  it('MultiInspector: フォント 1 件 + 画像 1 件ではボタンを出さない', async () => {
    render(<MultiInspector entries={[1, 4]} />);
    await waitFor(() => expect(selectionInfo).toHaveBeenCalled());
    expect(screen.queryByRole('button', { name: ja.fontCompare.entryLabel })).toBeNull();
  });

  it('itemMenu: 複数選択にフォントが 2 件以上含まれるときだけ「フォントを比較」を出す', async () => {
    const find = (entries: ReturnType<typeof itemMenu>) =>
      entries.find((e) => e !== 'separator' && e.label === ja.fontCompare.entryLabel);

    expect(find(itemMenu([1, 4]))).toBeUndefined();
    expect(find(itemMenu([1]))).toBeUndefined();

    const compareEntry = find(itemMenu([1, 2, 4]));
    expect(compareEntry && compareEntry !== 'separator' && !('submenu' in compareEntry)).toBe(true);
    if (compareEntry && compareEntry !== 'separator' && 'onSelect' in compareEntry) {
      compareEntry.onSelect();
    }
    await waitFor(() => expect(useFontCompareStore.getState().itemIds).toEqual([1, 2]));
  });

  it('LibraryView Toolbar: kind:font フィルタ・フォント 2 件選択で表示し、ゴミ箱では隠す', async () => {
    // 混在一覧・未選択では非表示
    const { rerender } = render(<LibraryView />);
    expect(screen.queryByRole('button', { name: ja.fontCompare.toolbarButtonTitle })).toBeNull();

    // 混在一覧でもフォント 2 件選択中なら表示し、選択フォントだけを比較
    act(() => {
      useViewStore.setState({ selection: { ids: [1, 3, 4], anchor: 1, focus: 4 } });
    });
    rerender(<LibraryView />);
    fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.toolbarButtonTitle }));
    await waitFor(() => expect(useFontCompareStore.getState().itemIds).toEqual([1, 3]));
    act(() => useFontCompareStore.getState().closeCompare());

    // kind:font フィルタ中は選択なしでも表示し、表示中一覧を比較
    act(() => {
      useLibraryStore.setState({
        list: { ids: new Uint32Array([1, 2, 3]), aspects: new Uint16Array(3), groups: [] },
      });
      useViewStore.setState({ filter: ['kind:font'], selection: EMPTY_SELECTION });
    });
    rerender(<LibraryView />);
    fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.toolbarButtonTitle }));
    await waitFor(() => expect(useFontCompareStore.getState().itemIds).toEqual([1, 2, 3]));

    // ゴミ箱では非表示
    act(() => {
      useViewStore.setState({ view: { kind: 'trash' }, filter: ['kind:font'] });
    });
    rerender(<LibraryView />);
    expect(screen.queryByRole('button', { name: ja.fontCompare.toolbarButtonTitle })).toBeNull();
  });
});

describe('FontCompareOverlay UI & Lifecycle', () => {
  it('サンプル文字・プリセット・タイポグラフィ制御・OpenType 機能・背景切替・列数・並び順・絞り込み・除外が動作する', async () => {
    const addedFonts = new Set<unknown>();
    const prevFontFace = (globalThis as { FontFace?: unknown }).FontFace;
    const prevFontsDescriptor = Object.getOwnPropertyDescriptor(document, 'fonts');

    class MockFontFace {
      family: string;
      source: string;
      constructor(family: string, source: string) {
        this.family = family;
        this.source = source;
      }
      async load() {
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

    try {
      render(<FontCompareOverlay />);
      await act(async () => {
        await useFontCompareStore.getState().openCompare([1, 2, 3]);
      });

      await waitFor(() => expect(screen.getByText(ja.fontCompare.ttcBadge)).toBeInTheDocument());
      await waitFor(() => expect(addedFonts.size).toBe(3));
      expect(screen.getByText(ja.fontCompare.variableWghtBadge(200, 900))).toBeInTheDocument();
      expect(screen.getByText(ja.fontCompare.ttcBadge)).toHaveAttribute(
        'title',
        ja.fontCompare.ttcTooltip,
      );

      // プリセット切替
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.presets.hud.label }));
      const sample = screen.getByLabelText(ja.fontCompare.sampleLabel) as HTMLTextAreaElement;
      expect(sample.value).toBe(ja.fontCompare.presets.hud.text);

      // 任意テキスト編集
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

      const card1 = document.querySelector('[data-font-card="1"]') as HTMLElement;
      const preview = card1.querySelector('[data-face-status="ready"]') as HTMLElement;
      expect(preview).not.toBeNull();
      expect(preview.style.fontSize).toBe('48px');
      expect(preview.style.fontWeight).toBe('700');
      expect(preview.style.fontVariationSettings).toBe('"wght" 700');
      expect(preview.style.lineHeight).toBe('1.8');
      expect(preview.style.letterSpacing).toBe('0.12em');
      expect(preview.style.fontFeatureSettings).toBe('"liga" 0, "tnum" 1, "palt" 1');

      // カード背景 Dark -> Light 切替
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.surfaceLight }));
      expect(card1.getAttribute('data-card-surface')).toBe('light');

      // 2 列切替
      fireEvent.click(screen.getByRole('button', { name: ja.fontCompare.columnsTwo }));
      expect(screen.getByRole('button', { name: ja.fontCompare.columnsTwo })).toHaveAttribute(
        'aria-pressed',
        'true',
      );

      // 並び替え（評価順: 2(★5) -> 1(★2) -> 3(★0)）
      fireEvent.change(screen.getByLabelText(ja.fontCompare.sortLabel), {
        target: { value: 'rating' },
      });
      const orderByRating = Array.from(document.querySelectorAll('[data-font-card]')).map((el) =>
        el.getAttribute('data-font-card'),
      );
      expect(orderByRating).toEqual(['2', '1', '3']);

      // 絞り込み
      fireEvent.change(screen.getByLabelText(ja.fontCompare.filterLabel), {
        target: { value: 'Mincho' },
      });
      expect(document.querySelectorAll('[data-font-card]')).toHaveLength(1);

      // 比較から除外すると document.fonts からも削除される
      fireEvent.click(
        screen.getByRole('button', { name: ja.fontCompare.removeFont('Archive Mincho') }),
      );
      expect(useFontCompareStore.getState().itemIds).toEqual([1, 3]);
      expect(addedFonts.size).toBe(2);

      // 閉鎖時に残りの FontFace もすべて削除される
      act(() => useFontCompareStore.getState().closeCompare());
      expect(addedFonts.size).toBe(0);
    } finally {
      fontFacePool.disposeAll();
      (globalThis as { FontFace?: unknown }).FontFace = prevFontFace;
      if (prevFontsDescriptor) {
        Object.defineProperty(document, 'fonts', prevFontsDescriptor);
      } else {
        delete (document as { fonts?: unknown }).fonts;
      }
    }
  });

  it('インライン評価は sessionId を明示し、ADR-117 単発 Undo（上書き時は中止）と閉鎖時 loadList() を行う', async () => {
    render(<FontCompareOverlay />);
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });
    await waitFor(() => expect(getItemDetail).toHaveBeenCalledWith(1));

    const card1 = document.querySelector('[data-font-card="1"]') as HTMLElement;
    const star4 = within(card1).getByRole('button', { name: ja.inspector.setRating(4) });
    fireEvent.click(star4);

    await waitFor(() => expect(updateItems).toHaveBeenCalledWith([1], { rating: 4 }, 42));
    expect(invalidateItems).toHaveBeenCalledWith([1]);
    expect(invalidateUnits).toHaveBeenCalled();

    // トースト Undo（現行値が 4 のままなら 2 へ戻す）
    const action = useNoticeStore.getState().action;
    expect(action?.label).toBe(ja.fontCompare.undo);
    await act(async () => {
      action?.run();
      await Promise.resolve();
    });
    await waitFor(() => expect(updateItems).toHaveBeenLastCalledWith([1], { rating: 2 }, 42));

    // 別操作で上書き済みの場合は Undo を中止して通知する
    fireEvent.click(within(card1).getByRole('button', { name: ja.inspector.setRating(5) }));
    await waitFor(() => expect(updateItems).toHaveBeenLastCalledWith([1], { rating: 5 }, 42));
    const overwrittenAction = useNoticeStore.getState().action;
    // 外部で 3 に変更された状態をシミュレート
    const f1 = itemStore.get(1)!;
    itemStore.set(1, { ...f1, rating: 3 });
    detailStore.set(1, makeDetail({ ...f1, rating: 3 }));
    const callsBefore = vi.mocked(updateItems).mock.calls.length;
    await act(async () => {
      overwrittenAction?.run();
    });
    await waitFor(() => expect(notify).toHaveBeenCalledWith(ja.fontCompare.noticeUndoSkipped));
    expect(vi.mocked(updateItems).mock.calls.length).toBe(callsBefore);

    // 閉じると dirty なので一覧を再読込する
    const loadList = vi.mocked(useLibraryStore.getState().loadList);
    loadList.mockClear();
    act(() => useFontCompareStore.getState().closeCompare());
    expect(loadList).toHaveBeenCalledOnce();
  });

  it('[data-font-compare] 表示中は裏のショートカット・pixelArtMenu を遮断する', async () => {
    function DownloadsProbe() {
      useDownloadsShortcut();
      return null;
    }
    render(
      <>
        <DownloadsProbe />
        <FontCompareOverlay />
      </>,
    );
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });

    expect(selectAllEntries(document.body)).toBe(false);
    expect(
      handleLibraryKey(new KeyboardEvent('keydown', { key: 'a', metaKey: true, cancelable: true })),
    ).toBe(false);
    expect(
      handleLibraryKey(new KeyboardEvent('keydown', { key: 'ArrowRight', cancelable: true })),
    ).toBe(false);
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: ' ', cancelable: true }))).toBe(
      false,
    );
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }))).toBe(
      false,
    );

    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'd', metaKey: true, shiftKey: true, cancelable: true }),
    );
    expect(useViewStore.getState().downloads).toBe(false);

    useViewStore.setState({ selection: { ids: [4], anchor: 4, focus: 4 } });
    expect(pixelArtMenuState()).toEqual({ enabled: false, current: null });
  });

  it('Escape は上位シート・ポップオーバー表示中は譲り、フォーカストラップと閉鎖時フォーカス復帰が機能する', async () => {
    const opener = document.createElement('button');
    opener.textContent = 'opener';
    document.body.append(opener);
    opener.focus();

    render(<FontCompareOverlay />);
    await act(async () => {
      await useFontCompareStore.getState().openCompare([1, 2]);
    });

    const overlay = document.querySelector('[data-font-compare]') as HTMLElement;
    expect(document.activeElement).toBe(overlay);

    // 上位シートがある間は Escape で閉じない
    const sheet = document.createElement('div');
    sheet.setAttribute('data-sheet', 'true');
    document.body.append(sheet);
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    expect(useFontCompareStore.getState().open).toBe(true);
    sheet.remove();

    // Tab フォーカストラップ（先頭で Shift+Tab -> 末尾、末尾で Tab -> 先頭）
    const focusables = Array.from(
      overlay.querySelectorAll<HTMLElement>(
        'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled)',
      ),
    );
    expect(focusables.length).toBeGreaterThan(2);
    focusables[0]!.focus();
    window.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, cancelable: true }),
    );
    expect(document.activeElement).toBe(focusables[focusables.length - 1]);

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', cancelable: true }));
    expect(document.activeElement).toBe(focusables[0]);

    // Escape で閉じて opener にフォーカス復帰
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }));
    await waitFor(() => expect(useFontCompareStore.getState().open).toBe(false));
    expect(document.activeElement).toBe(opener);
  });

  it('resetForLibrary() で即座に閉じて FontFace プールを全解放し、未キャッシュ項目は getItems で補完する', async () => {
    // キャッシュ外 ID=99 を含むケース
    const f99 = makeFont(99, { title: 'Uncached Font', ext: 'ttf' });
    detailStore.set(99, makeDetail(f99));
    vi.mocked(getCached).mockImplementation((id) => (id === 99 ? undefined : itemStore.get(id)));
    vi.mocked(getItems).mockResolvedValueOnce([f99]);

    const disposeSpy = vi.spyOn(fontFacePool, 'disposeAll');
    await act(async () => {
      await useFontCompareStore.getState().openCompare([99]);
    });
    expect(useFontCompareStore.getState().itemIds).toEqual([99]);
    expect(useFontCompareStore.getState().summaries[99]?.title).toBe('Uncached Font');

    disposeSpy.mockClear();
    act(() => {
      useFontCompareStore.getState().resetForLibrary();
    });
    expect(disposeSpy).toHaveBeenCalledOnce();
    expect(useFontCompareStore.getState().open).toBe(false);
    expect(useFontCompareStore.getState().itemIds).toEqual([]);
    expect(queryIds).not.toHaveBeenCalled();
  });
});
