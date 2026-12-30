import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
import type { ItemDetailDto } from '../../ipc/items';
import { IpcError } from '../../ipc/result';
import { useLibraryStore } from '../../stores/libraryStore';
import { useNoticeStore } from '../../stores/noticeStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { openEditor } from '../editor/editorKinds';
import { handleTriageKey } from './triageKeys';
import { TriageOverlay } from './TriageOverlay';
import { useTriageStore } from './triageStore';

const mockTriageSnapshot = vi.fn();
const mockGetItemDetail = vi.fn();
const mockUpdateEntries = vi.fn();
const mockTrashItems = vi.fn();
const mockRestoreItems = vi.fn();
const mockSetItemFolders = vi.fn();
const mockCreateFolder = vi.fn();
const mockSuggestTags = vi.fn();

vi.mock('../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/items')>()),
  triageSnapshot: (...args: unknown[]) => mockTriageSnapshot(...args),
  getItemDetail: (...args: unknown[]) => mockGetItemDetail(...args),
  updateEntries: (...args: unknown[]) => mockUpdateEntries(...args),
  trashItems: (...args: unknown[]) => mockTrashItems(...args),
  restoreItems: (...args: unknown[]) => mockRestoreItems(...args),
}));

vi.mock('../../ipc/folders', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/folders')>()),
  setItemFolders: (...args: unknown[]) => mockSetItemFolders(...args),
  createFolder: (...args: unknown[]) => mockCreateFolder(...args),
}));

vi.mock('../../ipc/tags', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/tags')>()),
  suggestTags: (...args: unknown[]) => mockSuggestTags(...args),
}));

vi.mock('../../stores/itemCache', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../stores/itemCache')>()),
  invalidateItems: vi.fn(),
  requestItems: vi.fn(),
}));

vi.mock('../editor/editorKinds', () => ({
  canEdit: (item: { kind: string }) => item.kind === 'image' || item.kind === 'audio',
  openEditor: vi.fn(() => Promise.resolve()),
}));

vi.mock('./TriageMedia', () => ({
  TriageMedia: ({ item }: { item: { id: number; title: string } }) => (
    <div data-testid="triage-media" data-item-id={item.id}>
      {item.title}
    </div>
  ),
}));

function makeDetail(id: number, overrides: Partial<ItemDetailDto> = {}): ItemDetailDto {
  return {
    item: {
      id,
      hash: String(id).padStart(2, '0').repeat(32),
      ext: 'png',
      kind: 'image',
      width: 800,
      height: 600,
      durationMs: null,
      sizeBytes: 1024,
      title: `Item ${id}`,
      rating: 0,
      sourceSite: 'local',
      importedAt: id * 1000,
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
      frameCount: 1,
      hasLoop: false,
      ...overrides.item,
    },
    mime: 'image/png',
    codecInfo: null,
    originalName: `item-${id}.png`,
    originalPath: null,
    sourceUrl: null,
    note: null,
    trashedAt: null,
    tags: [],
    folders: [],
    units: [],
    ...overrides,
  };
}

function key(init: KeyboardEventInit, target: HTMLElement = document.body): boolean {
  const event = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
  Object.defineProperty(event, 'target', { value: target });
  return handleTriageKey(event);
}

describe('Unsorted Triage (M28-1)', () => {
  const loadSidebar = vi.fn(() => Promise.resolve());
  const loadList = vi.fn(() => Promise.resolve());
  const refreshLibrary = vi.fn(() => Promise.resolve());

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    useNoticeStore.setState({ message: null, action: null, serial: 0 });
    useSidebarStore.setState({
      folders: [
        { id: 10, parentId: null, name: '写真', color: null, pos: 1, count: 0, unitId: null },
        { id: 11, parentId: 10, name: '旅行', color: null, pos: 1, count: 0, unitId: null },
      ],
      load: loadSidebar,
    });
    useLibraryStore.setState({
      status: 'open',
      sessionSeq: 1,
      info: {
        name: 'TestLib',
        path: '/tmp/test.kuralib',
        itemCount: 3,
        integrity: null,
        sessionId: 42,
      },
      list: {
        ids: Uint32Array.from([1, 2, 3]),
        aspects: new Uint16Array([1000, 1000, 1000]),
        groups: [],
      },
      loadList,
      refresh: refreshLibrary,
    });
    useTriageStore.getState().resetForLibrary();
    useTriageStore.setState({ autoAdvanceOnRate: false });

    mockTriageSnapshot.mockResolvedValue({ ids: [1, 2, 3], total: 3, truncated: false });
    mockGetItemDetail.mockImplementation((id: number) => Promise.resolve(makeDetail(id)));
    mockUpdateEntries.mockResolvedValue({ itemIds: [1], members: 0 });
    mockTrashItems.mockResolvedValue(1);
    mockRestoreItems.mockResolvedValue(1);
    mockSetItemFolders.mockResolvedValue(null);
    mockCreateFolder.mockResolvedValue(99);
    mockSuggestTags.mockResolvedValue([]);
  });

  afterEach(() => {
    useTriageStore.getState().resetForLibrary();
    document.body.innerHTML = '';
  });

  it('keeps snapshot queue stable when background library list changes', async () => {
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    expect(useTriageStore.getState().queue).toEqual([1, 2, 3]);

    // 裏の一覧が再読み込みで変わっても queue は固定のまま
    act(() => {
      useLibraryStore.setState({
        list: {
          ids: Uint32Array.from([99, 2]),
          aspects: new Uint16Array([1000, 1000]),
          groups: [],
        },
      });
    });
    expect(useTriageStore.getState().queue).toEqual([1, 2, 3]);
    expect(useTriageStore.getState().index).toBe(0);
    expect(useTriageStore.getState().detail?.item.id).toBe(1);
  });

  it('supports rating, favorite tag toggle, single-step undo, and ADR-117 no-Cmd-Z', async () => {
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });

    // ⌘Z はトリアージでは受けない（ADR-117）
    expect(key({ key: 'z', code: 'KeyZ', metaKey: true })).toBe(false);

    // 評価 4 → トースト Undo で 0 に戻す
    await act(async () => {
      expect(key({ key: '4', code: 'Digit4' })).toBe(true);
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([1], { rating: 4 });
    });
    expect(useTriageStore.getState().detail?.item.rating).toBe(4);
    expect(useNoticeStore.getState().message).toBe(ja.triage.noticeRated(4));
    expect(useNoticeStore.getState().action?.label).toBe(ja.triage.undo);

    await act(async () => {
      useNoticeStore.getState().action?.run();
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([1], { rating: 0 });
    });

    // お気に入りトグル（F）→ タグ「お気に入り」を付け、Undo で外す
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(1, {
        tags: [{ id: 50, namespace: '', name: ja.triage.favoriteTag, color: null }],
      }),
    );
    await act(async () => {
      expect(key({ key: 'f', code: 'KeyF' })).toBe(true);
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([1], { addTags: [ja.triage.favoriteTag] });
    });
    expect(useNoticeStore.getState().message).toBe(ja.triage.noticeFavoriteAdded);

    await act(async () => {
      useNoticeStore.getState().action?.run();
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([1], { removeTags: [50] });
    });
  });

  it('handles T/M popovers, input-focus suppression, and popover-first Esc', async () => {
    render(<TriageOverlay />);
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    await waitFor(() => {
      expect(screen.getByTestId('triage-media')).toHaveAttribute('data-item-id', '1');
    });

    // T でタグポップオーバーを開く
    act(() => {
      expect(key({ key: 't', code: 'KeyT' })).toBe(true);
    });
    expect(useTriageStore.getState().popover).toBe('tags');
    const tagInput = screen.getByRole('combobox', { name: ja.triage.tagPopoverTitle });
    expect(document.activeElement).toBe(tagInput);

    // 入力欄では単一キー操作を完全に抑止する
    expect(key({ key: 'x', code: 'KeyX' }, tagInput)).toBe(false);
    expect(key({ key: 's', code: 'KeyS' }, tagInput)).toBe(false);
    expect(key({ key: '5', code: 'Digit5' }, tagInput)).toBe(false);
    expect(mockTrashItems).not.toHaveBeenCalled();

    // Esc 1 回目はポップオーバーだけ閉じる
    act(() => {
      fireEvent.keyDown(tagInput, { key: 'Escape' });
    });
    expect(useTriageStore.getState().popover).toBe('none');
    expect(useTriageStore.getState().open).toBe(true);

    // M でフォルダポップオーバーを開く
    act(() => {
      expect(key({ key: 'm', code: 'KeyM' })).toBe(true);
    });
    expect(useTriageStore.getState().popover).toBe('folders');
    const folderInput = screen.getByRole('textbox', { name: ja.triage.folderPopoverTitle });
    expect(document.activeElement).toBe(folderInput);

    // Esc でフォルダポップオーバーだけ閉じる
    act(() => {
      fireEvent.keyDown(folderInput, { key: 'Escape' });
    });
    expect(useTriageStore.getState().popover).toBe('none');
    expect(useTriageStore.getState().open).toBe(true);

    // 次の Esc でトリアージ全体を閉じる
    act(() => {
      expect(key({ key: 'Escape' })).toBe(true);
    });
    expect(useTriageStore.getState().open).toBe(false);
  });

  it('trashes item, advances, and trash undo restores and steps back', async () => {
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });

    await act(async () => {
      expect(key({ key: 'x', code: 'KeyX' })).toBe(true);
    });
    await waitFor(() => {
      expect(mockTrashItems).toHaveBeenCalledWith([1]);
      expect(useTriageStore.getState().index).toBe(1);
    });
    expect(useTriageStore.getState().trashedIds).toEqual([1]);
    expect(useNoticeStore.getState().message).toBe(ja.triage.noticeTrashed);

    await act(async () => {
      useNoticeStore.getState().action?.run();
    });
    await waitFor(() => {
      expect(mockRestoreItems).toHaveBeenCalledWith([1]);
      expect(useTriageStore.getState().index).toBe(0);
    });
    expect(useTriageStore.getState().trashedIds).toEqual([]);
  });

  it('skips with S/ArrowRight, steps back with ArrowLeft, and disables Space for audio', async () => {
    mockGetItemDetail.mockImplementation((id: number) =>
      Promise.resolve(
        makeDetail(id, id === 2 ? { item: { ...makeDetail(2).item, kind: 'audio' } } : {}),
      ),
    );
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });

    // 画像では Space で次へ
    await act(async () => {
      expect(key({ key: ' ' })).toBe(true);
    });
    await waitFor(() => {
      expect(useTriageStore.getState().index).toBe(1);
    });
    expect(useTriageStore.getState().detail?.item.kind).toBe('audio');

    // 音声では Space でスキップしない
    expect(key({ key: ' ' })).toBe(false);
    expect(useTriageStore.getState().index).toBe(1);

    // ArrowRight で次へ、ArrowLeft で戻る
    await act(async () => {
      expect(key({ key: 'ArrowRight' })).toBe(true);
    });
    await waitFor(() => {
      expect(useTriageStore.getState().index).toBe(2);
    });
    await act(async () => {
      expect(key({ key: 'ArrowLeft' })).toBe(true);
    });
    await waitFor(() => {
      expect(useTriageStore.getState().index).toBe(1);
    });
  });

  it('opens editable image in editor after closing triage on E', async () => {
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    act(() => {
      expect(key({ key: 'e', code: 'KeyE' })).toBe(true);
    });
    expect(useTriageStore.getState().open).toBe(false);
    expect(openEditor).toHaveBeenCalledWith(expect.objectContaining({ id: 1 }));
  });

  it('cancels in-flight snapshot and blocks stale toast undo after library switch', async () => {
    let resolveOld!: (v: unknown) => void;
    mockTriageSnapshot.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveOld = resolve;
        }),
    );
    const opening = useTriageStore.getState().openTriage('unsorted');
    expect(useTriageStore.getState().open).toBe(true);

    // ライブラリ切替（sessionSeq 増加 + resetForLibrary）
    act(() => {
      useLibraryStore.setState({ sessionSeq: 2 });
      useTriageStore.getState().resetForLibrary();
    });
    expect(useTriageStore.getState().open).toBe(false);

    // 古いライブラリの応答が後から届いても無視する
    await act(async () => {
      resolveOld({ ids: [1, 2, 3], total: 3, truncated: false });
      await opening;
    });
    expect(useTriageStore.getState().open).toBe(false);
    expect(useTriageStore.getState().queue).toEqual([]);

    // 切替前の Undo トーストを押しても新ライブラリに書き込まない
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    await act(async () => {
      await useTriageStore.getState().rateItem(5);
    });
    const staleUndo = useNoticeStore.getState().action;
    expect(staleUndo).not.toBeNull();
    mockUpdateEntries.mockClear();

    act(() => {
      useLibraryStore.setState({ sessionSeq: 3 });
      useTriageStore.getState().resetForLibrary();
    });
    await act(async () => {
      staleUndo?.run();
    });
    expect(mockUpdateEntries).not.toHaveBeenCalled();
  });

  it('renders empty state, missing-item recovery, and completion retry for skipped items', async () => {
    mockTriageSnapshot.mockResolvedValueOnce({ ids: [], total: 0, truncated: false });
    render(<TriageOverlay />);
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    expect(screen.getByText(ja.triage.emptyTitle)).toBeInTheDocument();

    // NotFound でも落ちずに「次の項目へ」を出せる
    mockTriageSnapshot.mockResolvedValueOnce({ ids: [7, 8], total: 2, truncated: false });
    mockGetItemDetail.mockImplementation((id: number) =>
      id === 7
        ? Promise.reject(new IpcError({ code: 'NotFound', message: 'not found' }))
        : Promise.resolve(makeDetail(id)),
    );
    await act(async () => {
      await useTriageStore.getState().switchPreset('untagged');
    });
    await waitFor(() => {
      expect(screen.getByText(ja.triage.missingTitle)).toBeInTheDocument();
    });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: ja.triage.skipToNext }));
    });
    await waitFor(() => {
      expect(screen.getByTestId('triage-media')).toHaveAttribute('data-item-id', '8');
    });

    // 最後までスキップして完了サマリーと「スキップした項目をやり直す」を表示
    await act(async () => {
      expect(key({ key: 's', code: 'KeyS' })).toBe(true);
    });
    expect(screen.getByText(ja.triage.doneTitle)).toBeInTheDocument();
    const retryBtn = screen.getByRole('button', { name: ja.triage.retrySkipped('2') });
    await act(async () => {
      fireEvent.click(retryBtn);
    });
    expect(useTriageStore.getState().queue).toEqual([7, 8]);
    expect(useTriageStore.getState().index).toBe(0);
  });
});
