import { act, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { jaApp } from '../i18n/ja/app';
import { jaLibrary } from '../i18n/ja/library';
import { type DownloadJobDto, listDownloads } from '../ipc/downloads';
import { listPendingSaves } from '../ipc/edit';
import { foldersTree } from '../ipc/folders';
import { libraryCounts } from '../ipc/items';
import { type JobDto, listJobs } from '../ipc/jobs';
import { openLibrary, restoreLibrary } from '../ipc/library';
import { useBatchJobsStore } from '../features/recipes/batchJobsStore';
import { useDownloadsStore } from '../stores/downloadsStore';
import { useJobsStore } from '../stores/jobsStore';
import { useLibraryStore } from '../stores/libraryStore';
import { useSidebarStore } from '../stores/sidebarStore';
import { App } from './App';

vi.mock(import('../ipc/downloads'), async (importOriginal) => ({
  ...(await importOriginal()),
  listDownloads: vi.fn(async () => []),
}));

vi.mock(import('../ipc/edit'), async (importOriginal) => ({
  ...(await importOriginal()),
  listPendingSaves: vi.fn(async () => []),
}));
vi.mock('../ipc/library', () => ({
  onLibraryUpgrade: vi.fn(async () => () => {}),
  restoreLibrary: vi.fn(),
  libraryInfo: vi.fn(),
  createLibrary: vi.fn(),
  openLibrary: vi.fn(),
  listRecentLibraries: vi.fn(async () => []),
  pinRecentLibrary: vi.fn(async () => []),
  removeRecentLibrary: vi.fn(async () => []),
  checkLocation: vi.fn(async (path: string) => ({ path, status: 'new', syncService: null })),
  libraryUsage: vi.fn(async () => ({
    libraryBytes: 0,
    volumeTotalBytes: null,
    volumeAvailableBytes: null,
  })),
}));
vi.mock(import('../ipc/jobs'), async (importOriginal) => ({
  ...(await importOriginal()),
  listJobs: vi.fn(async () => []),
  onJobProgress: vi.fn(async () => () => {}),
  cancelJob: vi.fn(),
  pauseJob: vi.fn(),
  resumeJob: vi.fn(),
}));
vi.mock('../ipc/playlists', () => ({
  listPlaylists: vi.fn(async () => []),
}));
vi.mock(import('../ipc/items'), async (importOriginal) => ({
  ...(await importOriginal()),
  queryIds: vi.fn(async () => ({ ids: new Uint32Array(), aspects: new Uint16Array(), groups: [] })),
  getItems: vi.fn(async () => []),
  getItemDetail: vi.fn(),
  libraryCounts: vi.fn(async () => ({
    all: 12480,
    recent: 0,
    unsorted: 0,
    untagged: 0,
    trash: 0,
    captures: 0,
  })),
}));
vi.mock('../ipc/folders', () => ({
  foldersTree: vi.fn(async () => []),
}));
vi.mock('../ipc/search', () => ({
  smartFolders: vi.fn(async () => []),
  queryParse: vi.fn(),
  querySuggest: vi.fn(async () => []),
}));
vi.mock('@tauri-apps/api/path', () => ({
  homeDir: async () => '/Users/me',
  pictureDir: async () => '/Users/me/Pictures',
  join: async (...parts: string[]) => parts.join('/'),
}));

const info = {
  name: 'Kura Library',
  path: '/Users/me/Pictures/Kura Library.kuralib',
  itemCount: 12480,
  integrity: null,
  sessionId: 1,
};

beforeEach(() => {
  useLibraryStore.setState({
    status: 'loading',
    info: null,
    sessionSeq: 0,
    missingPath: null,
    restoreError: null,
  });
  useJobsStore.getState().resetForLibrary();
  useDownloadsStore.getState().resetForLibrary();
  useBatchJobsStore.getState().clear();
  useSidebarStore.getState().clear();
  vi.mocked(restoreLibrary).mockReset();
  vi.mocked(openLibrary).mockReset();
  vi.mocked(listPendingSaves).mockReset();
  vi.mocked(listPendingSaves).mockResolvedValue([]);
  vi.mocked(listJobs).mockReset();
  vi.mocked(listJobs).mockResolvedValue([]);
  vi.mocked(listDownloads).mockReset();
  vi.mocked(listDownloads).mockResolvedValue([]);
  vi.mocked(libraryCounts).mockReset();
  vi.mocked(libraryCounts).mockResolvedValue({
    all: 12480,
    recent: 0,
    unsorted: 0,
    untagged: 0,
    trash: 0,
    captures: 0,
  });
  vi.mocked(foldersTree).mockReset();
  vi.mocked(foldersTree).mockResolvedValue([]);
});

describe('App（前回のライブラリを開けたとき）', () => {
  beforeEach(() => {
    vi.mocked(restoreLibrary).mockResolvedValue({ info, lastPath: info.path });
  });

  it('サイドバー・ツールバー・グリッド領域・インスペクタがある', async () => {
    render(<App />);

    expect(
      await screen.findByRole('navigation', { name: jaLibrary.sidebar.label }),
    ).toBeInTheDocument();
    expect(screen.getByRole('main')).toBeInTheDocument();
    expect(
      screen.getByRole('heading', { level: 1, name: jaLibrary.library.allItems }),
    ).toBeInTheDocument();
    expect(screen.getByText('12,480 項目 · 追加日の新しい順')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: jaLibrary.library.importFiles })).toBeInTheDocument();
    expect(screen.getByRole('region', { name: jaLibrary.library.gridLabel })).toBeInTheDocument();
    expect(
      screen.getByRole('complementary', { name: jaLibrary.library.inspectorLabel }),
    ).toBeInTheDocument();
  });

  it('同一パスを再オープンしても・別ライブラリ B へ切り替えても、ジョブ・保存・ダウンロード・サイドバーが B の実データで再読込される', async () => {
    const makeDownload = (id: number, title: string): DownloadJobDto => ({
      id,
      state: 'running',
      progress: 0.2,
      message: null,
      errorCode: null,
      url: `https://example.org/${id}`,
      kind: 'download',
      siteLabel: 'YouTube',
      toolLabel: 'yt-dlp',
      ruleName: null,
      audioOnly: false,
      redownload: false,
      title,
      files: 0,
      added: 0,
      duplicates: 0,
      skipped: 0,
      tags: 0,
      itemIds: [],
      unitIds: [],
      createdAt: 0,
      finishedAt: null,
    });
    const makeImportJob = (id: number, message: string): JobDto => ({
      id,
      kind: 'import',
      state: 'running',
      progress: 0.5,
      message,
      resultJson: null,
      errorCode: null,
      createdAt: 0,
      startedAt: 0,
      finishedAt: null,
    });

    render(<App />);
    await screen.findByRole('navigation', { name: jaLibrary.sidebar.label });
    await waitFor(() => expect(listPendingSaves).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(listDownloads).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(libraryCounts).toHaveBeenCalledTimes(1));
    expect(
      vi.mocked(listJobs).mock.calls.filter(([filter]) => filter?.kinds?.includes('import')).length,
    ).toBe(1);

    // 1. 同一ライブラリパスを実際の libraryStore.open() で開き直す → sessionSeq が進み全ストア再読込
    act(() => {
      useJobsStore.setState({
        imports: {
          1: {
            id: 1,
            sessionId: 1,
            kind: 'import',
            state: 'running',
            progress: 0.5,
            message: 'A-old',
            resultJson: null,
          },
        },
        dismissed: { 1: true },
      });
      useDownloadsStore.setState({ jobs: [makeDownload(1, 'A-dl')], loaded: true });
    });
    vi.mocked(libraryCounts).mockClear();
    vi.mocked(libraryCounts).mockResolvedValue({
      all: 99,
      recent: 0,
      unsorted: 0,
      untagged: 0,
      trash: 0,
      captures: 0,
    });
    vi.mocked(openLibrary).mockResolvedValueOnce({ ...info, sessionId: 2 });
    await act(async () => {
      await useLibraryStore.getState().open(info.path);
    });
    await waitFor(() => expect(listPendingSaves).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(listDownloads).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(useSidebarStore.getState().counts?.all).toBe(99));
    expect(libraryCounts).toHaveBeenCalled();
    expect(
      vi.mocked(listJobs).mock.calls.filter(([filter]) => filter?.kinds?.includes('import')).length,
    ).toBe(2);
    expect(useJobsStore.getState().imports).toEqual({});
    expect(useJobsStore.getState().dismissed).toEqual({});

    // 2. 別ライブラリ B へ実際の libraryStore.open() で切り替え、B の実データ（ジョブ・ダウンロード・サイドバー）が反映される
    vi.mocked(openLibrary).mockResolvedValueOnce({
      name: 'Library B',
      path: '/Users/me/other.kuralib',
      itemCount: 42,
      integrity: null,
      sessionId: 3,
    });
    vi.mocked(listJobs).mockImplementation(async (filter) =>
      filter?.kinds?.includes('import') ? [makeImportJob(20, 'B の取り込み')] : [],
    );
    vi.mocked(listDownloads).mockResolvedValue([makeDownload(30, 'B のダウンロード')]);
    vi.mocked(libraryCounts).mockResolvedValue({
      all: 42,
      recent: 3,
      unsorted: 1,
      untagged: 0,
      trash: 0,
      captures: 0,
    });
    vi.mocked(foldersTree).mockResolvedValue([
      {
        id: 9,
        parentId: null,
        name: 'B 専用フォルダ',
        color: null,
        pos: 0,
        count: 7,
        unitId: null,
      },
    ]);

    await act(async () => {
      await useLibraryStore.getState().open('/Users/me/other.kuralib');
      // 切替確定直後（passive effect 実行前）に届いた B の早期イベントが二重リセットで消されないことも確認
      useJobsStore.getState().apply({
        id: 21,
        sessionId: 3,
        kind: 'export',
        state: 'running',
        progress: 0.1,
        message: 'B 早期イベント',
        resultJson: null,
      });
    });

    await waitFor(() => expect(useJobsStore.getState().imports[20]?.message).toBe('B の取り込み'));
    expect(useJobsStore.getState().imports[21]?.message).toBe('B 早期イベント');
    expect(useJobsStore.getState().imports[1]).toBeUndefined();
    await waitFor(() =>
      expect(useDownloadsStore.getState().jobs.map((j) => j.title)).toEqual(['B のダウンロード']),
    );
    await waitFor(() => expect(useSidebarStore.getState().counts?.all).toBe(42));
    expect(useSidebarStore.getState().folders.map((f) => f.name)).toEqual(['B 専用フォルダ']);
  });

  it('サイドバーの先頭行とツールバーがウインドウのドラッグ領域になっている', async () => {
    render(<App />);

    const nav = await screen.findByRole('navigation', { name: jaLibrary.sidebar.label });
    expect(nav.firstElementChild).toHaveAttribute('data-tauri-drag-region');

    const heading = screen.getByRole('heading', { level: 1 });
    expect(heading).toHaveAttribute('data-tauri-drag-region');
    expect(heading.closest('header')).toHaveAttribute('data-tauri-drag-region');
  });
});

describe('App（ライブラリがないとき）', () => {
  it('初回起動の画面を出し、前回の場所が見つからなければ通知する', async () => {
    vi.mocked(restoreLibrary).mockResolvedValue({
      info: null,
      lastPath: '/Volumes/SSD/Kura Library.kuralib',
    });
    render(<App />);

    expect(
      await screen.findByRole('heading', { level: 1, name: jaApp.welcome.title }),
    ).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('/Volumes/SSD/Kura Library.kuralib');
  });

  it('前回のライブラリを新しいバージョンにできなければ、初回の画面に理由を出す（M11）', async () => {
    vi.mocked(restoreLibrary).mockResolvedValue({
      info: null,
      lastPath: '/Volumes/SSD/Kura Library.kuralib',
      error: {
        code: 'BackupFailed',
        message: 'バックアップを作れませんでした（ライブラリは変えていません）',
      },
    });
    render(<App />);

    expect(await screen.findByRole('alert')).toHaveTextContent(
      jaApp.libraryOpen.failure.BackupFailed,
    );
    expect(screen.queryByRole('status')).toBeNull();
  });
});
