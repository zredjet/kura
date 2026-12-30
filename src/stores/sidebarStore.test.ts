import { beforeEach, describe, expect, it, vi } from 'vitest';

import { foldersTree } from '../ipc/folders';
import { libraryCounts, type LibraryCountsDto } from '../ipc/items';
import { listPlaylists } from '../ipc/playlists';
import { smartFolders } from '../ipc/search';
import { useSidebarStore } from './sidebarStore';

vi.mock('../ipc/items', async (original) => ({
  ...(await original<typeof import('../ipc/items')>()),
  libraryCounts: vi.fn(),
}));
vi.mock('../ipc/folders', () => ({
  foldersTree: vi.fn(async () => []),
}));
vi.mock('../ipc/search', () => ({
  smartFolders: vi.fn(async () => []),
}));
vi.mock('../ipc/playlists', () => ({
  listPlaylists: vi.fn(async () => []),
}));

function counts(all: number): LibraryCountsDto {
  return { all, recent: 0, unsorted: 0, untagged: 0, trash: 0, captures: 0 };
}

beforeEach(() => {
  useSidebarStore.getState().clear();
  vi.mocked(libraryCounts).mockReset();
  vi.mocked(foldersTree).mockReset();
  vi.mocked(smartFolders).mockReset();
  vi.mocked(listPlaylists).mockReset();
  vi.mocked(libraryCounts).mockResolvedValue(counts(0));
  vi.mocked(foldersTree).mockResolvedValue([]);
  vi.mocked(smartFolders).mockResolvedValue([]);
  vi.mocked(listPlaylists).mockResolvedValue([]);
});

describe('sidebarStore ライブラリ切替時の世代ガード', () => {
  it('clear() はライブラリ A の遅い load() 応答を破棄し、直後のライブラリ B の load() を妨げない', async () => {
    let resolveCountsA: (c: LibraryCountsDto) => void = () => undefined;
    vi.mocked(libraryCounts).mockImplementationOnce(
      () => new Promise<LibraryCountsDto>((resolve) => (resolveCountsA = resolve)),
    );
    const loadingA = useSidebarStore.getState().load();

    // ライブラリ B へ切り替え（clear → 即座に B の load を開始できる）
    useSidebarStore.getState().clear();
    vi.mocked(libraryCounts).mockResolvedValueOnce(counts(42));
    vi.mocked(foldersTree).mockResolvedValueOnce([
      {
        id: 10,
        parentId: null,
        name: 'B フォルダ',
        color: null,
        pos: 0,
        count: 5,
        unitId: null,
      },
    ]);
    await useSidebarStore.getState().load();
    expect(useSidebarStore.getState().counts?.all).toBe(42);
    expect(useSidebarStore.getState().folders.map((f) => f.name)).toEqual(['B フォルダ']);

    // 遅れて返ったライブラリ A の応答は破棄され、B のサイドバーを上書きしない
    resolveCountsA(counts(999));
    await loadingA;
    expect(useSidebarStore.getState().counts?.all).toBe(42);
    expect(useSidebarStore.getState().folders.map((f) => f.name)).toEqual(['B フォルダ']);

    // 切り替え後にまだ load() していない場合でも古い応答は破棄される
    let resolveCountsB2: (c: LibraryCountsDto) => void = () => undefined;
    vi.mocked(libraryCounts).mockImplementationOnce(
      () => new Promise<LibraryCountsDto>((resolve) => (resolveCountsB2 = resolve)),
    );
    const loadingB2 = useSidebarStore.getState().load();
    useSidebarStore.getState().clear();
    resolveCountsB2(counts(777));
    await loadingB2;
    expect(useSidebarStore.getState().counts).toBeNull();
  });
});
