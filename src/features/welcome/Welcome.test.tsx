import { homeDir } from '@tauri-apps/api/path';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { jaApp } from '../../i18n/ja/app';
import { pickExistingLibrary } from '../../ipc/dialogs';
import {
  checkLocation,
  createLibrary,
  listRecentLibraries,
  openLibrary,
  pinRecentLibrary,
  removeRecentLibrary,
} from '../../ipc/library';
import { IpcError } from '../../ipc/result';
import { useLibraryStore } from '../../stores/libraryStore';
import { Welcome } from './Welcome';

vi.mock('@tauri-apps/api/path', () => ({
  homeDir: vi.fn(async () => '/Users/me'),
  pictureDir: vi.fn(async () => '/Users/me/Pictures'),
  join: vi.fn(async (...parts: string[]) => parts.join('/')),
}));
vi.mock('../../ipc/dialogs', () => ({
  pickNewLibraryLocation: vi.fn(
    async () => '/Users/me/Library/Mobile Documents/com~apple~CloudDocs/K',
  ),
  pickExistingLibrary: vi.fn(async () => null),
}));
vi.mock('../../ipc/library', () => ({
  checkLocation: vi.fn(),
  createLibrary: vi.fn(),
  openLibrary: vi.fn(),
  restoreLibrary: vi.fn(),
  libraryInfo: vi.fn(),
  listRecentLibraries: vi.fn(async () => []),
  pinRecentLibrary: vi.fn(async () => []),
  removeRecentLibrary: vi.fn(async () => []),
  onLibraryUpgrade: vi.fn(async () => () => {}),
}));

const DEFAULT = '/Users/me/Pictures/Kura Library.kuralib';

beforeEach(() => {
  vi.clearAllMocks();
  useLibraryStore.setState({
    status: 'none',
    info: null,
    missingPath: null,
    restoreError: null,
    switching: false,
  });
  vi.mocked(listRecentLibraries).mockResolvedValue([]);
  vi.mocked(checkLocation).mockImplementation(async (path) => ({
    path: path.endsWith('.kuralib') ? path : `${path}.kuralib`,
    status: 'new',
    syncService: path.includes('Mobile Documents') ? 'iCloud Drive' : null,
  }));
  vi.mocked(createLibrary).mockResolvedValue({
    name: 'Kura Library',
    path: DEFAULT,
    itemCount: 0,
    integrity: null,
    sessionId: 1,
  });
});

describe('Welcome', () => {
  it('既定の場所に新しいライブラリを作る', async () => {
    render(<Welcome />);
    expect(await screen.findByText('~/Pictures/Kura Library.kuralib')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: '新しいライブラリを作る' }));
    await waitFor(() => expect(useLibraryStore.getState().status).toBe('open'));
    expect(createLibrary).toHaveBeenCalledWith(DEFAULT);
  });

  it('同期フォルダを選んだら警告する', async () => {
    render(<Welcome />);
    await screen.findByText('~/Pictures/Kura Library.kuralib');
    fireEvent.click(screen.getByRole('button', { name: '場所を変更…' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('iCloud Drive の中です');
  });

  it('既存のライブラリがある場所なら「開く」にする', async () => {
    vi.mocked(checkLocation).mockResolvedValue({
      path: DEFAULT,
      status: 'existingLibrary',
      syncService: null,
    });
    render(<Welcome />);
    expect(await screen.findByRole('button', { name: 'このライブラリを開く' })).toBeEnabled();
  });
});

describe('Welcome（ライブラリを開けなかったとき。M11）', () => {
  it('前回のライブラリを開けなかった理由を、見出し・説明・場所で出す（見つからないとは言わない）', async () => {
    const message =
      'ディスクの空き容量が足りないため、ライブラリを新しいバージョンにできません。あと約 120 MB の空きを作ってから開き直してください（ライブラリは変えていません）';
    useLibraryStore.setState({
      restoreError: { path: '/Users/me/Pictures/L.kuralib', error: { code: 'NoSpace', message } },
    });
    render(<Welcome />);
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(jaApp.libraryOpen.failure.NoSpace);
    expect(alert).toHaveTextContent(message);
    expect(alert).toHaveTextContent('~/Pictures/L.kuralib');
    expect(screen.queryByText(/前回のライブラリが見つかりません/)).toBeNull();
  });

  it('既存のライブラリを開いて、新しいバージョンの Kura のものだったら理由を出す', async () => {
    vi.mocked(checkLocation).mockResolvedValue({
      path: DEFAULT,
      status: 'existingLibrary',
      syncService: null,
    });
    vi.mocked(openLibrary).mockRejectedValue(
      new IpcError({
        code: 'LibraryTooNew',
        message: 'このライブラリは新しいバージョンの Kura で作られています（スキーマ 12）',
      }),
    );
    render(<Welcome />);
    fireEvent.click(await screen.findByRole('button', { name: 'このライブラリを開く' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(jaApp.libraryOpen.failure.LibraryTooNew);
    expect(alert).toHaveTextContent('スキーマ 12');
  });
});

describe('Welcome（ほかのアプリが開いているライブラリ。M12）', () => {
  it('起動時に前回のライブラリをほかのアプリが開いていたら、見出し・説明・場所を出す', async () => {
    useLibraryStore.setState({
      restoreError: {
        path: '/Users/me/Pictures/L.kuralib',
        error: {
          code: 'LibraryInUse',
          message: 'このライブラリはほかのアプリで開かれています。同じライブラリを…',
        },
      },
    });
    render(<Welcome />);
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('このライブラリはほかのアプリで開かれています');
    expect(alert).toHaveTextContent(
      '同じライブラリを 2 つのアプリで同時に開くことはできません。もう一方を終了してから開き直してください。',
    );
    expect(alert).toHaveTextContent('~/Pictures/L.kuralib');
    expect(screen.queryByText(/前回のライブラリが見つかりません/)).toBeNull();
  });

  it('既存のライブラリを開いて、ほかのアプリが開いていたら理由を出す', async () => {
    vi.mocked(checkLocation).mockResolvedValue({
      path: DEFAULT,
      status: 'existingLibrary',
      syncService: null,
    });
    vi.mocked(openLibrary).mockRejectedValue(
      new IpcError({
        code: 'LibraryInUse',
        message: 'このライブラリはほかのアプリで開かれています。',
      }),
    );
    render(<Welcome />);
    fireEvent.click(await screen.findByRole('button', { name: 'このライブラリを開く' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(jaApp.libraryOpen.failure.LibraryInUse);
    expect(alert).toHaveTextContent(jaApp.libraryOpen.inUseDetail);
  });
});

describe('Welcome（最近使ったライブラリ。FR-SYS-04）', () => {
  it('最近のライブラリを一覧表示し、1 クリックで開く／ピン留め／削除／不在通知ができる', async () => {
    const recents = [
      {
        path: '/Users/me/Work.kuralib',
        name: 'Work',
        lastOpenedAt: 200,
        pinned: true,
        exists: true,
        active: false,
      },
      {
        path: '/Volumes/Missing/Old.kuralib',
        name: 'Old',
        lastOpenedAt: 100,
        pinned: false,
        exists: false,
        active: false,
      },
    ];
    vi.mocked(listRecentLibraries).mockResolvedValueOnce(recents);
    vi.mocked(pinRecentLibrary).mockResolvedValueOnce([
      { ...recents[0]!, pinned: false },
      recents[1]!,
    ]);
    vi.mocked(removeRecentLibrary).mockResolvedValueOnce([{ ...recents[0]!, pinned: false }]);
    vi.mocked(openLibrary).mockResolvedValueOnce({
      name: 'Work',
      path: '/Users/me/Work.kuralib',
      itemCount: 4,
      integrity: null,
      sessionId: 2,
    });

    render(<Welcome />);
    expect(await screen.findByText('Work')).toBeInTheDocument();
    expect(screen.getByText('~/Work.kuralib')).toBeInTheDocument();
    expect(screen.getByText(jaApp.welcome.missingBadge)).toBeInTheDocument();

    // 不在ライブラリをクリックすると最新状態を再確認し、依然不在なら openLibrary を呼ばず通知を出す
    vi.mocked(listRecentLibraries).mockResolvedValueOnce(recents);
    fireEvent.click(screen.getByText('Old').closest('button')!);
    expect(await screen.findByRole('alert')).toHaveTextContent(jaApp.welcome.missingNotice('Old'));
    expect(openLibrary).not.toHaveBeenCalled();

    // ピン解除・履歴削除
    fireEvent.click(screen.getByRole('button', { name: jaApp.welcome.unpin('Work') }));
    await waitFor(() =>
      expect(pinRecentLibrary).toHaveBeenCalledWith('/Users/me/Work.kuralib', false),
    );
    fireEvent.click(screen.getByRole('button', { name: jaApp.welcome.removeRecent('Old') }));
    await waitFor(() =>
      expect(removeRecentLibrary).toHaveBeenCalledWith('/Volumes/Missing/Old.kuralib'),
    );
    await waitFor(() => expect(screen.queryByText('Old')).toBeNull());

    // 実在するライブラリを 1 クリックで開く
    fireEvent.click(screen.getByText('Work').closest('button')!);
    await waitFor(() => expect(openLibrary).toHaveBeenCalledWith('/Users/me/Work.kuralib'));
    expect(useLibraryStore.getState().status).toBe('open');
  });

  it('homeDir 取得に失敗しても履歴一覧を表示し、window focus で再取得・復帰した履歴をそのまま開ける', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    vi.mocked(homeDir).mockRejectedValueOnce(new Error('home unavailable'));
    const offline = [
      {
        path: '/Volumes/SSD/Photo.kuralib',
        name: 'Photo',
        lastOpenedAt: 300,
        pinned: false,
        exists: false,
        active: false,
      },
    ];
    const online = [{ ...offline[0]!, exists: true }];
    vi.mocked(listRecentLibraries).mockResolvedValueOnce(offline).mockResolvedValueOnce(online);
    vi.mocked(openLibrary).mockResolvedValueOnce({
      name: 'Photo',
      path: '/Volumes/SSD/Photo.kuralib',
      itemCount: 1,
      integrity: null,
      sessionId: 9,
    });

    try {
      render(<Welcome />);
      expect(await screen.findByText('Photo')).toBeInTheDocument();
      expect(screen.getByText(jaApp.welcome.missingBadge)).toBeInTheDocument();

      // ウインドウ復帰（focus）で最新状態を再取得し、不在バッジが消える
      fireEvent.focus(window);
      await waitFor(() => expect(screen.queryByText(jaApp.welcome.missingBadge)).toBeNull());

      fireEvent.click(screen.getByText('Photo').closest('button')!);
      await waitFor(() => expect(openLibrary).toHaveBeenCalledWith('/Volumes/SSD/Photo.kuralib'));
    } finally {
      warn.mockRestore();
    }
  });

  it('openExisting は共有切替ロックで二重起動を抑止する', async () => {
    let resolvePick!: (path: string | null) => void;
    vi.mocked(pickExistingLibrary).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolvePick = resolve;
        }),
    );

    render(<Welcome />);
    const btn = screen.getByRole('button', { name: jaApp.welcome.openExisting });
    fireEvent.click(btn);
    fireEvent.click(btn);
    await waitFor(() => expect(pickExistingLibrary).toHaveBeenCalledTimes(1));
    resolvePick(null);
  });
});
