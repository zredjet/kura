import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import dialogCss from '../../components/Dialog/Dialog.module.css?raw';
import { jaLibrary as ja } from '../../i18n/ja/library';
import { type ItemDetailDto, unitEntry } from '../../ipc/items';
import { IpcError } from '../../ipc/result';
import { markReplayed } from '../../lib/keys';
import type { SeekTarget } from '../../lib/seekKeys';
import { invalidateItems, invalidateUnits } from '../../stores/itemCache';
import { useLibraryStore } from '../../stores/libraryStore';
import { useNoticeStore } from '../../stores/noticeStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { stopAudition } from '../asset/auditionStore';
import editorCss from '../editor/Editor.module.css?raw';
import { openEditor } from '../editor/editorKinds';
import { registerQuickLookMedia } from '../library/quickLookMedia';
import { usePlayerStore } from '../player/playerStore';
import { handleTriageKey } from './triageKeys';
import triageCss from './TriageOverlay.module.css?raw';
import { TriageOverlay } from './TriageOverlay';
import { useTriageStore } from './triageStore';

const mockTriageSnapshot = vi.fn();
const mockGetItemDetail = vi.fn();
const mockQueryIds = vi.fn();
const mockUpdateEntries = vi.fn();
const mockTrashItems = vi.fn();
const mockRestoreItems = vi.fn();
const mockSetItemFolders = vi.fn();
const mockCreateFolder = vi.fn();
const mockSuggestTags = vi.fn();
const mockResolveTag = vi.fn();
const mockSfxStop = vi.fn();
const mockPlayerPause = vi.fn();

vi.mock('../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/items')>()),
  triageSnapshot: (...args: unknown[]) => mockTriageSnapshot(...args),
  getItemDetail: (...args: unknown[]) => mockGetItemDetail(...args),
  queryIds: (...args: unknown[]) => mockQueryIds(...args),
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
  resolveTag: (...args: unknown[]) => mockResolveTag(...args),
}));

vi.mock('../../stores/itemCache', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../stores/itemCache')>()),
  invalidateItems: vi.fn(),
  invalidateUnits: vi.fn(),
  requestItems: vi.fn(),
}));

vi.mock('../asset/auditionStore', () => ({
  stopAudition: vi.fn(),
}));

vi.mock('../asset/audioRuntime', () => ({
  audioRuntime: () => ({ sfx: { stop: mockSfxStop } }),
}));

vi.mock('../player/playerActions', () => ({
  playerController: () => ({ pause: mockPlayerPause }),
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

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('Unsorted Triage (M28-1)', () => {
  const loadSidebar = vi.fn(() => Promise.resolve());
  const loadList = vi.fn(() => Promise.resolve());
  const refreshLibrary = vi.fn(() => Promise.resolve());

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
    useNoticeStore.setState({ message: null, action: null, serial: 0 });
    useViewStore.setState({
      view: { kind: 'all' },
      parent: null,
      playlist: null,
      downloads: false,
      tags: false,
      recipe: null,
      starterRecipes: false,
      quickLook: false,
    });
    usePlayerStore.setState({
      active: false,
      snapshot: { ...usePlayerStore.getState().snapshot, playing: false },
    });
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
    mockQueryIds.mockResolvedValue({
      ids: Uint32Array.from([101, 102]),
      aspects: new Uint16Array([1000, 1000]),
      groups: [],
    });
    mockUpdateEntries.mockResolvedValue({ itemIds: [1], members: 0 });
    mockTrashItems.mockResolvedValue(1);
    mockRestoreItems.mockResolvedValue(1);
    mockSetItemFolders.mockResolvedValue(null);
    mockCreateFolder.mockResolvedValue(99);
    mockSuggestTags.mockResolvedValue([]);
    mockResolveTag.mockResolvedValue(null);
  });

  afterEach(() => {
    useTriageStore.getState().resetForLibrary();
    document.body.innerHTML = '';
    document.documentElement.style.removeProperty('--triage-notice-bottom');
  });

  it('places overlay above Theater/Editor and below Dialog/Notice/Menu', () => {
    const triageZ = Number(triageCss.match(/\.overlay\s*\{[^}]*z-index:\s*(\d+)/)?.[1]);
    const dialogZ = Number(dialogCss.match(/z-index:\s*(\d+)/)?.[1]);
    const editorZ = Number(editorCss.match(/z-index:\s*(\d+)/)?.[1]);
    expect(triageZ).toBe(17);
    expect(triageZ).toBeGreaterThan(editorZ);
    expect(triageZ).toBeLessThan(dialogZ);
  });

  it('stops audition, sfx, and active playing player on openTriage', async () => {
    usePlayerStore.setState({
      active: true,
      snapshot: { ...usePlayerStore.getState().snapshot, playing: true },
    });
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    expect(mockPlayerPause).toHaveBeenCalledTimes(1);
    expect(stopAudition).toHaveBeenCalledTimes(1);
    expect(mockSfxStop).toHaveBeenCalledTimes(1);
  });

  it('keeps snapshot queue stable when background library list changes', async () => {
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    expect(useTriageStore.getState().queue).toEqual([1, 2, 3]);

    // バックグラウンドの一覧が再読み込みで変わっても queue は固定のまま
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

  it('disables current preset from trash and non-list screens and expands collapsed units', async () => {
    render(<TriageOverlay />);
    for (const patch of [
      { view: { kind: 'trash' as const } },
      { tags: true },
      { playlist: 5 },
      { downloads: true },
      { recipe: 2 },
      { starterRecipes: true },
    ]) {
      act(() => {
        useViewStore.setState({
          view: { kind: 'all' },
          playlist: null,
          downloads: false,
          tags: false,
          recipe: null,
          starterRecipes: false,
          ...patch,
        });
      });
      await act(async () => {
        await useTriageStore.getState().openTriage('current');
      });
      expect(useTriageStore.getState().currentAvailable).toBe(false);
      expect(useTriageStore.getState().preset).toBe('unsorted');
      expect(screen.getByRole('button', { name: ja.triage.presets.current })).toBeDisabled();
      act(() => {
        useTriageStore.getState().closeTriage();
      });
    }

    // 通常一覧で折りたたみユニットを含む場合はメンバーに展開する
    act(() => {
      useViewStore.setState({
        view: { kind: 'all' },
        playlist: null,
        downloads: false,
        tags: false,
        recipe: null,
        starterRecipes: false,
      });
    });
    await act(async () => {
      await useTriageStore.getState().openTriage('current', [unitEntry(7), 2]);
    });
    expect(mockQueryIds).toHaveBeenCalledWith({ kind: 'unit', id: 7 });
    expect(useTriageStore.getState().queue).toEqual([101, 102, 2]);
  });

  it('supports rating, alias-aware favorite tag toggle, single-step undo, and ADR-117 no-Cmd-Z', async () => {
    // tag_resolve がエイリアス「お気に入り」→ 正規タグ ID 77（fav）を返す場合
    mockResolveTag.mockResolvedValue(77);
    render(<TriageOverlay />);
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    expect(mockResolveTag).toHaveBeenCalledWith(ja.triage.favoriteTag, 42);

    // ⌘Z はトリアージでは受けない（ADR-117）
    expect(key({ key: 'z', code: 'KeyZ', metaKey: true })).toBe(false);

    // 評価 4 → トースト Undo（現行値 4 を照合）で 0 に戻し、reviewedIds も復元する
    await act(async () => {
      expect(key({ key: '4', code: 'Digit4' })).toBe(true);
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([1], { rating: 4 }, 42);
    });
    expect(useTriageStore.getState().reviewedIds).toEqual([1]);

    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(1, { item: { ...makeDetail(1).item, rating: 4 } }),
    );
    await act(async () => {
      useNoticeStore.getState().action?.run();
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([1], { rating: 0 }, 42);
    });
    expect(useTriageStore.getState().reviewedIds).toEqual([]);

    // エイリアス付きお気に入りタグが付いていれば星が点灯し、F で正規 ID 77 を外せる
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(1, {
        tags: [{ id: 77, namespace: '', name: 'fav', color: null }],
      }),
    );
    await act(async () => {
      await useTriageStore.getState().stepBack();
    });
    // まだ index=0 なので直接 detail を再読込して確認
    await act(async () => {
      await useTriageStore.getState().switchPreset('unsorted');
    });
    await waitFor(() => {
      expect(
        screen.getByRole('button', { name: new RegExp(ja.triage.favoriteActive) }),
      ).toHaveAttribute('aria-pressed', 'true');
    });
    await act(async () => {
      expect(key({ key: 'f', code: 'KeyF' })).toBe(true);
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([1], { removeTags: [77] }, 42);
    });
    expect(useNoticeStore.getState().message).toBe(ja.triage.noticeFavoriteRemoved);
  });

  it('guards repeat/loading/trashed trash, suppresses 0-count undo, and renders restore UI on revisit', async () => {
    render(<TriageOverlay />);
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    await waitFor(() => {
      expect(screen.getByTestId('triage-media')).toHaveAttribute('data-item-id', '1');
    });

    // e.repeat は変更系キーで無視される
    expect(key({ key: 'x', code: 'KeyX', repeat: true })).toBe(false);
    expect(key({ key: '5', code: 'Digit5', repeat: true })).toBe(false);
    expect(key({ key: 'f', code: 'KeyF', repeat: true })).toBe(false);
    expect(mockTrashItems).not.toHaveBeenCalled();

    // 読込中はゴミ箱ボタン・編集ボタンを無効化
    act(() => {
      useTriageStore.setState({ detailStatus: 'loading', detail: null });
    });
    expect(screen.getByRole('button', { name: new RegExp(ja.triage.trash) })).toBeDisabled();
    expect(key({ key: 'x', code: 'KeyX' })).toBe(false);

    // 復帰して 0 件（既に削除済み）のときは Undo を出さない
    mockGetItemDetail.mockResolvedValueOnce(makeDetail(1));
    await act(async () => {
      await useTriageStore.getState().switchPreset('unsorted');
    });
    mockTrashItems.mockResolvedValueOnce(0);
    await act(async () => {
      expect(key({ key: 'x', code: 'KeyX' })).toBe(true);
    });
    await waitFor(() => {
      expect(mockTrashItems).toHaveBeenCalledWith([1], 42);
    });
    expect(useNoticeStore.getState().action).toBeNull();
    expect(useTriageStore.getState().trashedIds).toEqual([]);

    // 通常の削除 → 次の項目へ → ← で戻るとゴミ箱済みカードと復元ボタンを表示し操作を無効化する
    mockTrashItems.mockResolvedValueOnce(1);
    await act(async () => {
      expect(key({ key: 'x', code: 'KeyX' })).toBe(true);
    });
    await waitFor(() => {
      expect(useTriageStore.getState().index).toBe(1);
    });
    expect(useTriageStore.getState().trashedIds).toEqual([1]);

    mockGetItemDetail.mockResolvedValueOnce(makeDetail(1, { trashedAt: 999 }));
    await act(async () => {
      expect(key({ key: 'ArrowLeft' })).toBe(true);
    });
    await waitFor(() => {
      expect(screen.getByText(ja.triage.trashedTitle)).toBeInTheDocument();
    });
    expect(screen.getByRole('button', { name: new RegExp(ja.triage.trash) })).toBeDisabled();
    expect(screen.getByRole('button', { name: new RegExp(ja.triage.favoriteAdd) })).toBeDisabled();
    expect(key({ key: 'x', code: 'KeyX' })).toBe(false);

    // 復元ボタンで戻せる
    mockGetItemDetail.mockResolvedValueOnce(makeDetail(1));
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: ja.triage.restore }));
    });
    await waitFor(() => {
      expect(mockRestoreItems).toHaveBeenCalledWith([1], 42);
      expect(useTriageStore.getState().trashedIds).toEqual([]);
    });
  });

  it('keeps sync, unit invalidation, and undo toast when closing mid-write, and blocks E while busy', async () => {
    const pendingWrite = deferred<{ itemIds: number[]; members: number }>();
    mockUpdateEntries.mockReturnValueOnce(pendingWrite.promise);

    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    const ratingPromise = useTriageStore.getState().rateItem(5);
    expect(useTriageStore.getState().busy).toBe(true);

    // 書き込み中は E でエディタを開かない
    expect(key({ key: 'e', code: 'KeyE' })).toBe(false);
    expect(openEditor).not.toHaveBeenCalled();

    // 書き込み完了前に Esc で閉じても、成功後の同期・ユニットキャッシュ無効化・Undo トーストは消えない
    act(() => {
      expect(key({ key: 'Escape' })).toBe(true);
    });
    expect(useTriageStore.getState().open).toBe(false);

    await act(async () => {
      pendingWrite.resolve({ itemIds: [1], members: 0 });
      await ratingPromise;
    });
    expect(invalidateItems).toHaveBeenCalledWith([1]);
    expect(invalidateUnits).toHaveBeenCalled();
    expect(loadList).toHaveBeenCalled();
    expect(loadSidebar).toHaveBeenCalled();
    expect(useNoticeStore.getState().action?.label).toBe(ja.triage.undo);

    // タグ削除後に詳細再読込が失敗しても Undo トーストを維持してエラーを分離通知し、popover も閉じる
    await act(async () => {
      mockGetItemDetail.mockResolvedValueOnce(
        makeDetail(1, { tags: [{ id: 12, namespace: '', name: 'tagA', color: null }] }),
      );
      await useTriageStore.getState().openTriage('unsorted');
    });
    act(() => {
      useTriageStore.getState().setPopover('tags');
    });
    mockUpdateEntries.mockResolvedValueOnce({ itemIds: [1], members: 0 });
    mockGetItemDetail.mockRejectedValueOnce(new Error('reload boom'));
    await act(async () => {
      await useTriageStore.getState().removeTag(12);
    });
    expect(useNoticeStore.getState().message).toBe(
      ja.triage.noticeDetailReloadFailed('reload boom'),
    );
    expect(useTriageStore.getState().popover).toBe('none');

    // タグ追加後に trashedAt !== null になっていた場合も popover を閉じる
    await act(async () => {
      mockGetItemDetail.mockResolvedValueOnce(makeDetail(1));
      await useTriageStore.getState().openTriage('unsorted');
    });
    act(() => {
      useTriageStore.getState().setPopover('tags');
    });
    mockUpdateEntries.mockResolvedValueOnce({ itemIds: [1], members: 0 });
    mockGetItemDetail.mockResolvedValueOnce(makeDetail(1, { trashedAt: 1234 }));
    await act(async () => {
      await useTriageStore.getState().addTag('trashTag');
    });
    expect(useTriageStore.getState().popover).toBe('none');
    expect(key({ key: 'Escape' })).toBe(true);
    expect(useTriageStore.getState().open).toBe(false);
  });

  it('serializes undo, checks openSeq, skips stale external edits, and handles autoAdvanceOnRate undo', async () => {
    useTriageStore.setState({ autoAdvanceOnRate: true });
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });

    // 既に同じ評価（0）で autoAdvanceOnRate がオンのときも reviewed として計上して次へ
    await act(async () => {
      await useTriageStore.getState().rateItem(0);
    });
    expect(useTriageStore.getState().reviewedIds).toEqual([1]);
    expect(useTriageStore.getState().index).toBe(1);

    // 別項目（2）を評価 3 → 自動で次へ（index 2）→ Undo で 2 へ戻り確認通知を出す
    await act(async () => {
      await useTriageStore.getState().rateItem(3);
    });
    expect(useTriageStore.getState().index).toBe(2);
    const rateUndo = useNoticeStore.getState().action;
    mockUpdateEntries.mockClear();
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(2, { item: { ...makeDetail(2).item, rating: 3 } }),
    );
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(2, { item: { ...makeDetail(2).item, rating: 0 } }),
    );
    await act(async () => {
      rateUndo?.run();
      rateUndo?.run(); // 2 回目の連打は直列ロックで無視
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledTimes(1);
      expect(mockUpdateEntries).toHaveBeenCalledWith([2], { rating: 0 }, 42);
      expect(useTriageStore.getState().index).toBe(1);
    });
    expect(useTriageStore.getState().reviewedIds).toEqual([1]);
    expect(useNoticeStore.getState().message).toBe(ja.triage.noticeRated(0));

    // 外部で評価が変わったあとの古い Undo は上書きせず中止する
    mockUpdateEntries.mockClear();
    await act(async () => {
      await useTriageStore.getState().rateItem(4);
    });
    const staleEditUndo = useNoticeStore.getState().action;
    mockUpdateEntries.mockClear();
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(2, { item: { ...makeDetail(2).item, rating: 1 } }),
    );
    await act(async () => {
      staleEditUndo?.run();
    });
    await waitFor(() => {
      expect(useNoticeStore.getState().message).toBe(ja.triage.noticeUndoSkipped);
    });
    expect(mockUpdateEntries).not.toHaveBeenCalled();

    // プリセット切替（openSeq 変化）後の古い Undo は新プリセットへ誤ジャンプしない（item 2 の自動送りで今は item 3）
    await act(async () => {
      await useTriageStore.getState().rateItem(5);
    });
    const oldPresetUndo = useNoticeStore.getState().action;
    mockTriageSnapshot.mockResolvedValueOnce({ ids: [8, 9], total: 2, truncated: false });
    await act(async () => {
      await useTriageStore.getState().switchPreset('untagged');
    });
    expect(useTriageStore.getState().queue).toEqual([8, 9]);
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(3, { item: { ...makeDetail(3).item, rating: 5 } }),
    );
    await act(async () => {
      oldPresetUndo?.run();
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([3], { rating: 0 }, 42);
    });
    expect(useTriageStore.getState().queue).toEqual([8, 9]);
    expect(useTriageStore.getState().index).toBe(0);
    expect(useTriageStore.getState().dirty).toBe(true);

    // 閉じて再オープンし、同じ項目（3）が表示中なら openSeq 変化後でも詳細を再読込する
    mockTriageSnapshot.mockResolvedValueOnce({ ids: [3, 4], total: 2, truncated: false });
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    await act(async () => {
      await useTriageStore.getState().rateItem(4);
    });
    const sameItemUndo = useNoticeStore.getState().action;
    mockTriageSnapshot.mockResolvedValueOnce({ ids: [3], total: 1, truncated: false });
    await act(async () => {
      useTriageStore.getState().closeTriage();
      await useTriageStore.getState().openTriage('unsorted');
    });
    mockGetItemDetail.mockClear();
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(3, { item: { ...makeDetail(3).item, rating: 4 } }),
    );
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(3, { item: { ...makeDetail(3).item, rating: 0 } }),
    );
    await act(async () => {
      sameItemUndo?.run();
    });
    await waitFor(() => {
      expect(useTriageStore.getState().dirty).toBe(true);
      expect(useTriageStore.getState().detail?.item.rating).toBe(0);
    });
  });

  it('opens tag suggestions upward, dodges notice, disables popovers while busy, and traps/restores focus', async () => {
    const opener = document.createElement('button');
    opener.textContent = 'open triage';
    document.body.appendChild(opener);
    opener.focus();

    mockSuggestTags.mockResolvedValue([
      { tag: { id: 5, namespace: '', name: '夕景', color: null }, count: 2, alias: null },
    ]);
    render(<TriageOverlay />);
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    await waitFor(() => {
      expect(screen.getByTestId('triage-media')).toHaveAttribute('data-item-id', '1');
    });
    expect(document.documentElement.style.getPropertyValue('--triage-notice-bottom')).not.toBe('');

    // T でタグポップオーバーを開き、候補が上方向展開になること
    act(() => {
      expect(key({ key: 't', code: 'KeyT' })).toBe(true);
    });
    const tagInput = screen.getByRole('combobox', { name: ja.triage.tagPopoverTitle });
    expect(document.activeElement).toBe(tagInput);
    await waitFor(() => {
      expect(screen.getByRole('listbox', { name: ja.triage.tagPopoverTitle })).toHaveAttribute(
        'data-placement',
        'up',
      );
    });

    // busy 中は readOnly + aria-disabled でフォーカスを保持し、候補は非表示（aria-expanded="false"）
    act(() => {
      useTriageStore.setState({ busy: true });
    });
    expect(tagInput).not.toBeDisabled();
    expect(tagInput).toHaveAttribute('readonly');
    expect(tagInput).toHaveAttribute('aria-disabled', 'true');
    expect(tagInput).toHaveAttribute('aria-expanded', 'false');
    expect(document.activeElement).toBe(tagInput);
    act(() => {
      useTriageStore.setState({ busy: false });
    });
    // 連続入力：1 件目・2 件目をキーボードから続けて確定できる（"お気に入り" なら favoriteTagId も同期）
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(1, {
        tags: [{ id: 88, namespace: '', name: ja.triage.favoriteTag, color: null }],
      }),
    );
    await act(async () => {
      fireEvent.change(tagInput, { target: { value: ja.triage.favoriteTag } });
      fireEvent.keyDown(tagInput, { key: 'Enter' });
    });
    await waitFor(() => {
      expect(useTriageStore.getState().favoriteTagId).toBe(88);
    });
    expect(document.activeElement).toBe(tagInput);
    mockGetItemDetail.mockResolvedValueOnce(
      makeDetail(1, {
        tags: [
          { id: 88, namespace: '', name: ja.triage.favoriteTag, color: null },
          { id: 89, namespace: '', name: 'tag2', color: null },
        ],
      }),
    );
    await act(async () => {
      fireEvent.change(tagInput, { target: { value: 'tag2' } });
      fireEvent.keyDown(tagInput, { key: 'Enter' });
    });
    await waitFor(() => {
      expect(mockUpdateEntries).toHaveBeenCalledWith([1], { addTags: ['tag2'] }, 42);
    });
    act(() => {
      fireEvent.keyDown(tagInput, { key: 'Escape' });
    });

    // M のフォルダポップオーバーも busy 中は readOnly でフォーカスを維持し連続入力できる
    act(() => {
      expect(key({ key: 'm', code: 'KeyM' })).toBe(true);
    });
    const folderInput = screen.getByRole('textbox', { name: ja.triage.folderPopoverTitle });
    act(() => {
      useTriageStore.setState({ busy: true });
    });
    expect(folderInput).not.toBeDisabled();
    expect(folderInput).toHaveAttribute('readonly');
    expect(folderInput).toHaveAttribute('aria-disabled', 'true');
    expect(document.activeElement).toBe(folderInput);
    act(() => {
      useTriageStore.setState({ busy: false });
      fireEvent.keyDown(folderInput, { key: 'Escape' });
    });

    // 閉じるとフォーカスが opener へ戻り、--triage-notice-bottom も消える
    act(() => {
      expect(key({ key: 'Escape' })).toBe(true);
    });
    expect(document.activeElement).toBe(opener);
    expect(document.documentElement.style.getPropertyValue('--triage-notice-bottom')).toBe('');

    // Tab フォーカストラップがオーバーレイ内で循環する
    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    const dialog = screen.getByRole('dialog', { name: ja.triage.label });
    const skipButton = screen.getByRole('button', { name: new RegExp(ja.triage.skip) });
    skipButton.focus();
    fireEvent.keyDown(skipButton, { key: 'Tab' });
    expect(dialog.contains(document.activeElement)).toBe(true);
    expect(document.activeElement).not.toBe(skipButton);
  });

  it('protects focused buttons from Space and wires J/K/L/Space seek controls for audio/video', async () => {
    const seekTarget: SeekTarget = {
      positionMs: () => 10_000,
      endMs: () => 60_000,
      seek: vi.fn(),
      pause: vi.fn(),
      togglePlay: vi.fn(),
      frameMs: () => null,
    };
    const unregister = registerQuickLookMedia(seekTarget);
    try {
      mockGetItemDetail.mockImplementation((id: number) =>
        Promise.resolve(
          makeDetail(id, id === 2 ? { item: { ...makeDetail(2).item, kind: 'audio' } } : {}),
        ),
      );
      await act(async () => {
        await useTriageStore.getState().openTriage('unsorted');
      });

      // ボタンにフォーカスがあるときは Space を奪わない
      const btn = document.createElement('button');
      document.body.appendChild(btn);
      expect(key({ key: ' ' }, btn)).toBe(false);
      expect(useTriageStore.getState().index).toBe(0);

      // メニュー再送キー（isReplayed）は F / Space とも無視する
      const replayedFav = new KeyboardEvent('keydown', {
        key: 'f',
        code: 'KeyF',
        cancelable: true,
      });
      markReplayed(replayedFav);
      expect(handleTriageKey(replayedFav)).toBe(false);
      const replayedSpace = new KeyboardEvent('keydown', { key: ' ', cancelable: true });
      markReplayed(replayedSpace);
      expect(handleTriageKey(replayedSpace)).toBe(false);
      expect(mockUpdateEntries).not.toHaveBeenCalled();

      // popover === 'none' でテキスト入力中（TimeJump 等）の Escape はトリアージを閉じない
      const timeInput = document.createElement('input');
      document.body.appendChild(timeInput);
      expect(key({ key: 'Escape' }, timeInput)).toBe(false);
      expect(useTriageStore.getState().open).toBe(true);
      timeInput.remove();

      // 画像でボタン非フォーカスなら Space で次へ
      await act(async () => {
        expect(key({ key: ' ' })).toBe(true);
      });
      await waitFor(() => {
        expect(useTriageStore.getState().index).toBe(1);
      });

      // 音声では Space で再生切替、J/K/L でシーク・再生切替
      expect(key({ key: ' ' })).toBe(true);
      expect(seekTarget.togglePlay).toHaveBeenCalledTimes(1);
      expect(key({ key: 'l', code: 'KeyL' })).toBe(true);
      expect(seekTarget.seek).toHaveBeenLastCalledWith(15_000);
      expect(key({ key: 'j', code: 'KeyJ' })).toBe(true);
      expect(seekTarget.seek).toHaveBeenLastCalledWith(5_000);
      expect(key({ key: 'k', code: 'KeyK' })).toBe(true);
      expect(seekTarget.togglePlay).toHaveBeenCalledTimes(2);
      expect(useTriageStore.getState().index).toBe(1);
    } finally {
      unregister();
    }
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

    act(() => {
      useLibraryStore.setState({ sessionSeq: 2 });
      useTriageStore.getState().resetForLibrary();
    });
    expect(useTriageStore.getState().open).toBe(false);

    await act(async () => {
      resolveOld({ ids: [1, 2, 3], total: 3, truncated: false });
      await opening;
    });
    expect(useTriageStore.getState().open).toBe(false);
    expect(useTriageStore.getState().queue).toEqual([]);

    await act(async () => {
      await useTriageStore.getState().openTriage('unsorted');
    });
    await act(async () => {
      await useTriageStore.getState().rateItem(5);
    });
    const staleUndo = useNoticeStore.getState().action;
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
