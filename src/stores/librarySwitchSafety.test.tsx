import { render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { useOverlayStore } from '../components/Overlay/overlayStore';
import {
  emptyTrashWithConfirm,
  deleteFolderWithConfirm,
  setRating,
  trashEntries,
} from '../features/library/actions';
import { handleLibraryKey } from '../features/library/useLibraryKeys';
import { SettingsSheet } from '../features/settings/SettingsSheet';
import { deleteFolder, setItemFolders } from '../ipc/folders';
import { emptyTrash, trashItems, updateEntries } from '../ipc/items';
import {
  libraryCacheUsage,
  libraryInfo,
  libraryUsage,
  listBackups,
  openLibrary,
} from '../ipc/library';
import { onBeforeLibrarySwitch, onLibraryReset } from './libraryReset';
import { useLibraryStore } from './libraryStore';
import { useSettingsStore } from './settingsStore';
import { useSidebarStore } from './sidebarStore';
import { useViewStore } from './viewStore';

vi.mock('@tauri-apps/api/path', () => ({ homeDir: async () => '/Users/me' }));
vi.mock('../features/downloads/ToolsPanel', () => ({ ToolsPanel: () => <div /> }));
vi.mock('../features/player/playerActions', () => ({ updatePlayerPrefs: vi.fn() }));
vi.mock('../ipc/downloads', () => ({
  downloadArchives: vi.fn(async () => []),
  clearDownloadArchive: vi.fn(async () => null),
  toolCommand: () => 'yt-dlp',
}));
vi.mock('../ipc/library', () => ({
  onLibraryUpgrade: vi.fn(async () => () => {}),
  restoreLibrary: vi.fn(),
  openLibrary: vi.fn(),
  createLibrary: vi.fn(),
  libraryInfo: vi.fn(async () => ({ integrity: null })),
  listBackups: vi.fn(async () => []),
  backupNow: vi.fn(),
  checkLibrary: vi.fn(),
  libraryUsage: vi.fn(async () => ({
    libraryBytes: 1_000,
    volumeTotalBytes: 10_000,
    volumeAvailableBytes: 5_000,
  })),
  libraryCacheUsage: vi.fn(async () => ({
    thumbsBytes: 100,
    thumbsFiles: 1,
    peaksBytes: 0,
    peaksFiles: 0,
    animBytes: 0,
    animFiles: 0,
  })),
  revealPath: vi.fn(),
}));
vi.mock('../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../ipc/items')>()),
  updateEntries: vi.fn(async () => ({ itemIds: [1], members: 0 })),
  updateItems: vi.fn(async () => null),
  trashItems: vi.fn(async () => 1),
  restoreItems: vi.fn(async () => 1),
  emptyTrash: vi.fn(async () => ({ items: 1, bytes: 10, failed: 0 })),
}));
vi.mock('../ipc/folders', () => ({
  foldersTree: vi.fn(async () => []),
  createFolder: vi.fn(async () => 10),
  updateFolder: vi.fn(async () => null),
  moveFolder: vi.fn(async () => null),
  deleteFolder: vi.fn(async () => 1),
  setItemFolders: vi.fn(async () => null),
}));

const LIB_A = {
  name: 'Alpha',
  path: '/Users/me/Alpha.kuralib',
  itemCount: 5,
  integrity: null,
  sessionId: 101,
};

const LIB_B = {
  name: 'Beta',
  path: '/Users/me/Beta.kuralib',
  itemCount: 3,
  integrity: null,
  sessionId: 202,
};

beforeEach(() => {
  vi.clearAllMocks();
  useOverlayStore.setState({ overlay: null });
  useSettingsStore.setState({ open: false, tab: 'general' });
  useLibraryStore.setState({
    status: 'open',
    info: LIB_A,
    sessionSeq: 1,
    switching: false,
    missingPath: null,
    restoreError: null,
    list: { ids: Uint32Array.from([1, 2]), aspects: new Uint16Array(2), groups: [] },
  });
  useSidebarStore.setState({
    counts: { all: 5, recent: 0, unsorted: 0, untagged: 0, trash: 3, captures: 0 },
    folders: [{ id: 7, parentId: null, name: 'F', color: null, pos: 0, count: 1, unitId: null }],
  });
  useViewStore.setState({
    view: { kind: 'all' },
    selection: { ids: [1], anchor: 1, focus: 1 },
    quickLook: false,
  });
});

describe('ライブラリ切替時の破壊的操作・セッション整合・設定シート安全装置（M28-2 tri-review）', () => {
  it('[C1] ゴミ箱を空にする確認ダイアログ表示中に別ライブラリへ切り替えると確認がキャンセルされ、B のゴミ箱は一切消えない', async () => {
    vi.mocked(openLibrary).mockResolvedValueOnce(LIB_B);

    // ライブラリ A で「ゴミ箱を空にする」確認ダイアログを開く
    const pendingTrash = emptyTrashWithConfirm();
    await waitFor(() => expect(useOverlayStore.getState().overlay?.kind).toBe('confirm'));

    // 確認中に別ライブラリ B へ切り替え
    await useLibraryStore.getState().open(LIB_B.path);
    await pendingTrash;

    // 確認ダイアログは閉じられ、emptyTrash は一度も呼ばれない
    expect(useOverlayStore.getState().overlay).toBeNull();
    expect(emptyTrash).not.toHaveBeenCalled();

    // フォルダ削除の確認も同様にキャンセルされる
    useLibraryStore.setState({ status: 'open', info: LIB_A, switching: false });
    const pendingFolder = deleteFolderWithConfirm({
      id: 7,
      parentId: null,
      name: 'F',
      color: null,
      pos: 0,
      count: 1,
      unitId: null,
    });
    await waitFor(() => expect(useOverlayStore.getState().overlay?.kind).toBe('confirm'));
    vi.mocked(openLibrary).mockResolvedValueOnce(LIB_B);
    await useLibraryStore.getState().open(LIB_B.path);
    await pendingFolder;
    expect(deleteFolder).not.toHaveBeenCalled();
  });

  it('[C1/H3] 通常の変更・削除操作は発信元 sessionId を Rust へ渡し、switching 中はショートカットと変更操作をすべて抑止する', async () => {
    await setRating([1], 4);
    expect(updateEntries).toHaveBeenCalledWith([1], { rating: 4 }, 101);

    await trashEntries([1]);
    expect(trashItems).toHaveBeenCalledWith([1], 101);

    // ゴミ箱を空にする（通常確定時は sessionId=101 を渡す）
    const p = emptyTrashWithConfirm();
    await waitFor(() => expect(useOverlayStore.getState().overlay?.kind).toBe('confirm'));
    const ov = useOverlayStore.getState().overlay;
    if (ov?.kind === 'confirm') ov.resolve(true);
    await p;
    expect(emptyTrash).toHaveBeenCalledWith(101);

    // switching=true の間は操作もショートカットも完全抑止
    vi.mocked(updateEntries).mockClear();
    vi.mocked(trashItems).mockClear();
    vi.mocked(setItemFolders).mockClear();
    useLibraryStore.setState({ switching: true });
    await setRating([1], 5);
    await trashEntries([1]);
    const handled = handleLibraryKey(new KeyboardEvent('keydown', { key: '5', cancelable: true }));
    expect(handled).toBe(false);
    expect(updateEntries).not.toHaveBeenCalled();
    expect(trashItems).not.toHaveBeenCalled();
  });

  it('[H1+H2] ライブラリ切替時は openLibrary の前に onBeforeLibrarySwitch が完了し、切替後に onLibraryReset が走る', async () => {
    const order: string[] = [];
    const unsubBefore = onBeforeLibrarySwitch(async () => {
      order.push(`before:${useLibraryStore.getState().info?.sessionId}`);
    });
    const unsubReset = onLibraryReset(() => {
      order.push('reset');
    });
    vi.mocked(openLibrary).mockImplementationOnce(async () => {
      order.push('openLibrary');
      return LIB_B;
    });

    try {
      await useLibraryStore.getState().open(LIB_B.path);
      expect(order).toEqual(['before:101', 'openLibrary', 'reset']);
    } finally {
      unsubBefore();
      unsubReset();
    }
  });

  it('[H3/M2] SettingsSheet のライブラリタブ表示中に切替すると自動で閉じ、再表示時は新しいライブラリの容量・キャッシュを再取得する', async () => {
    useSettingsStore.setState({ open: true, tab: 'library' });
    vi.mocked(openLibrary).mockResolvedValueOnce(LIB_B);

    render(<SettingsSheet />);
    await waitFor(() => expect(libraryUsage).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(libraryCacheUsage).toHaveBeenCalledTimes(1));
    expect(screen.getByText('~/Alpha.kuralib')).toBeInTheDocument();

    // ライブラリ切替で SettingsSheet が自動的に閉じる
    await useLibraryStore.getState().open(LIB_B.path);
    expect(useSettingsStore.getState().open).toBe(false);

    // 再度ライブラリタブを開くと新ライブラリ B の情報が新規マウントで読み込まれる
    vi.mocked(libraryInfo).mockResolvedValueOnce({ integrity: null } as never);
    vi.mocked(listBackups).mockResolvedValueOnce([]);
    useSettingsStore.setState({ open: true, tab: 'library' });
    expect(await screen.findByText('~/Beta.kuralib')).toBeInTheDocument();
    await waitFor(() => expect(libraryUsage).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(libraryCacheUsage).toHaveBeenCalledTimes(2));
  });
});
