import { act, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../i18n/ja';
import { listDownloads } from '../ipc/downloads';
import { listPendingSaves } from '../ipc/edit';
import { listJobs } from '../ipc/jobs';
import { restoreLibrary } from '../ipc/library';
import { useDownloadsStore } from '../stores/downloadsStore';
import { useJobsStore } from '../stores/jobsStore';
import { useLibraryStore } from '../stores/libraryStore';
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
  checkLocation: vi.fn(async (path: string) => ({ path, status: 'new', syncService: null })),
  libraryUsage: vi.fn(async () => ({
    libraryBytes: 0,
    volumeTotalBytes: null,
    volumeAvailableBytes: null,
  })),
}));
vi.mock('../ipc/jobs', () => ({
  listJobs: vi.fn(async () => []),
  onJobProgress: vi.fn(async () => () => {}),
  progressFromJob: vi.fn(),
  cancelJob: vi.fn(),
  pauseJob: vi.fn(),
  resumeJob: vi.fn(),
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
};

beforeEach(() => {
  useLibraryStore.setState({
    status: 'loading',
    info: null,
    missingPath: null,
    restoreError: null,
  });
  vi.mocked(restoreLibrary).mockReset();
});

describe('App（前回のライブラリを開けたとき）', () => {
  beforeEach(() => {
    vi.mocked(restoreLibrary).mockResolvedValue({ info, lastPath: info.path });
  });

  it('サイドバー・ツールバー・グリッド領域・インスペクタがある', async () => {
    render(<App />);

    expect(await screen.findByRole('navigation', { name: ja.sidebar.label })).toBeInTheDocument();
    expect(screen.getByRole('main')).toBeInTheDocument();
    expect(
      screen.getByRole('heading', { level: 1, name: ja.library.allItems }),
    ).toBeInTheDocument();
    expect(screen.getByText('12,480 項目 · 追加日の新しい順')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: ja.library.importFiles })).toBeInTheDocument();
    expect(screen.getByRole('region', { name: ja.library.gridLabel })).toBeInTheDocument();
    expect(
      screen.getByRole('complementary', { name: ja.library.inspectorLabel }),
    ).toBeInTheDocument();
  });

  it('ライブラリを開いたら・替えたら、終わっていない保存・ジョブ・ダウンロードをリセットして読み直す', async () => {
    vi.mocked(listPendingSaves).mockClear();
    vi.mocked(listJobs).mockClear();
    vi.mocked(listDownloads).mockClear();
    render(<App />);
    await screen.findByRole('navigation', { name: ja.sidebar.label });
    expect(listPendingSaves).toHaveBeenCalledTimes(1);
    expect(listDownloads).toHaveBeenCalledTimes(1);
    expect(
      vi.mocked(listJobs).mock.calls.filter(([filter]) => filter?.kinds?.includes('import')).length,
    ).toBe(1);

    // ライブラリ A のジョブ・ダウンロードが残っている状態でライブラリ B へ切り替える
    act(() => {
      useJobsStore.setState({
        imports: {
          1: {
            id: 1,
            kind: 'import',
            state: 'running',
            progress: 0.5,
            message: 'A',
            resultJson: null,
          },
        },
        dismissed: { 1: true },
      });
      useDownloadsStore.setState({
        jobs: [
          {
            id: 1,
            state: 'running',
            progress: 0.2,
            message: null,
            errorCode: null,
            url: 'https://example.org/a',
            kind: 'download',
            siteLabel: 'YouTube',
            toolLabel: 'yt-dlp',
            ruleName: null,
            audioOnly: false,
            redownload: false,
            title: null,
            files: 0,
            added: 0,
            duplicates: 0,
            skipped: 0,
            tags: 0,
            itemIds: [],
            unitIds: [],
            createdAt: 0,
            finishedAt: null,
          },
        ],
        loaded: true,
      });
      useLibraryStore.setState({ info: { ...info, path: '/Users/me/other.kuralib' } });
    });

    await waitFor(() => expect(listPendingSaves).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(listDownloads).toHaveBeenCalledTimes(2));
    expect(
      vi.mocked(listJobs).mock.calls.filter(([filter]) => filter?.kinds?.includes('import')).length,
    ).toBe(2);
    expect(useJobsStore.getState().imports).toEqual({});
    expect(useJobsStore.getState().dismissed).toEqual({});
    expect(useDownloadsStore.getState().jobs).toEqual([]);
  });

  it('サイドバーの先頭行とツールバーがウィンドウのドラッグ領域になっている', async () => {
    render(<App />);

    const nav = await screen.findByRole('navigation', { name: ja.sidebar.label });
    expect(nav.firstElementChild).toHaveAttribute('data-tauri-drag-region');

    const heading = screen.getByRole('heading', { level: 1 });
    expect(heading).toHaveAttribute('data-tauri-drag-region');
    expect(heading.closest('header')).toHaveAttribute('data-tauri-drag-region');
  });
});

describe('App（ライブラリがないとき）', () => {
  it('初回起動の画面を出し、前回の場所が見つからなければ知らせる', async () => {
    vi.mocked(restoreLibrary).mockResolvedValue({
      info: null,
      lastPath: '/Volumes/SSD/Kura Library.kuralib',
    });
    render(<App />);

    expect(
      await screen.findByRole('heading', { level: 1, name: ja.welcome.title }),
    ).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent('/Volumes/SSD/Kura Library.kuralib');
  });

  it('前回のライブラリを新しい版にできなければ、初回の画面に理由を出す（M11）', async () => {
    vi.mocked(restoreLibrary).mockResolvedValue({
      info: null,
      lastPath: '/Volumes/SSD/Kura Library.kuralib',
      error: {
        code: 'BackupFailed',
        message: 'バックアップを作れませんでした（ライブラリは変えていません）',
      },
    });
    render(<App />);

    expect(await screen.findByRole('alert')).toHaveTextContent(ja.libraryOpen.failure.BackupFailed);
    expect(screen.queryByRole('status')).toBeNull();
  });
});
