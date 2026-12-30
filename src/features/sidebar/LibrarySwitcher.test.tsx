import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
import { pickExistingLibrary, pickNewLibraryLocation } from '../../ipc/dialogs';
import {
  checkLocation,
  listRecentLibraries,
  pinRecentLibrary,
  type RecentLibraryDto,
  removeRecentLibrary,
} from '../../ipc/library';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { answerUnsaved } from '../editor/editorSave';
import { useEditorStore } from '../editor/editorStore';
import { LibrarySwitcher, switchToLibrary } from './LibrarySwitcher';

vi.mock('@tauri-apps/api/path', () => ({
  homeDir: vi.fn(async () => '/Users/me'),
}));
vi.mock('../../ipc/dialogs', () => ({
  pickExistingLibrary: vi.fn(async () => null),
  pickNewLibraryLocation: vi.fn(async () => null),
}));
vi.mock('../../ipc/library', () => ({
  checkLocation: vi.fn(),
  listRecentLibraries: vi.fn(async () => []),
  pinRecentLibrary: vi.fn(async () => []),
  removeRecentLibrary: vi.fn(async () => []),
}));
vi.mock('../../stores/noticeStore', () => ({ notify: vi.fn() }));

const ACTIVE_INFO = {
  name: 'Alpha',
  path: '/Users/me/Alpha.kuralib',
  itemCount: 10,
  integrity: null,
  sessionId: 1,
};

const RECENTS: RecentLibraryDto[] = [
  {
    path: '/Users/me/Pinned.kuralib',
    name: 'Pinned',
    lastOpenedAt: 100,
    pinned: true,
    exists: true,
    active: false,
  },
  {
    path: '/Users/me/Alpha.kuralib',
    name: 'Alpha',
    lastOpenedAt: 300,
    pinned: false,
    exists: true,
    active: true,
  },
  {
    path: '/Volumes/Offline/Gone.kuralib',
    name: 'Gone',
    lastOpenedAt: 200,
    pinned: false,
    exists: false,
    active: false,
  },
];

function setEditorDirty() {
  useEditorStore.setState({
    phase: 'open',
    sheet: null,
    save: null,
    pendingSteps: false,
    status: {
      rev: 2,
      head: 2,
      provisional: false,
      canUndo: true,
      canRedo: false,
      dirty: true,
      saving: null,
      needsReopen: false,
    },
  });
}

describe('LibrarySwitcher ポップオーバーとマルチライブラリ切替（FR-SYS-04）', () => {
  const openSpy = vi.fn(async () => undefined);
  const createSpy = vi.fn(async () => undefined);

  beforeEach(() => {
    vi.clearAllMocks();
    useLibraryStore.setState({
      status: 'open',
      info: ACTIVE_INFO,
      switching: false,
      open: openSpy,
      create: createSpy,
    });
    useEditorStore.setState({ phase: 'closed', status: null, sheet: null });
    vi.mocked(listRecentLibraries).mockResolvedValue(RECENTS);
  });

  it('ピン留め→最近の順で一覧を出し、アクティブ項目を押しても再オープンせず閉じるだけ', async () => {
    render(<LibrarySwitcher />);
    const trigger = screen.getByRole('button', { name: ja.sidebar.switchLibrary('Alpha') });
    fireEvent.click(trigger);

    const dialog = await screen.findByRole('dialog', { name: ja.sidebar.switchMenu });
    expect(dialog).toBeInTheDocument();
    expect(await screen.findByText(ja.sidebar.pinnedLibraries)).toBeInTheDocument();
    expect(screen.getByText(ja.sidebar.recentLibraries)).toBeInTheDocument();

    // ピン留めが最近より前に並び、~ でパスが省略される
    const names = Array.from(dialog.querySelectorAll('[data-switcher-item="true"]')).map((el) =>
      el.textContent?.trim(),
    );
    expect(names[0]).toContain('Pinned');
    expect(names[0]).toContain('~/Pinned.kuralib');
    expect(names[1]).toContain('Alpha');
    expect(names[2]).toContain('Gone');
    expect(names[2]).toContain(ja.sidebar.missingLibrary);

    // すでに開いている Alpha をクリックしても open は呼ばず閉じるだけ
    const alphaRow = Array.from(
      dialog.querySelectorAll<HTMLButtonElement>('[data-switcher-item="true"]'),
    ).find((b) => b.textContent?.includes('Alpha'))!;
    fireEvent.click(alphaRow);
    expect(openSpy).not.toHaveBeenCalled();
    expect(screen.queryByRole('dialog', { name: ja.sidebar.switchMenu })).toBeNull();
  });

  it('別ライブラリをクリックすると requestCloseEditor("library") を通してから切り替える', async () => {
    setEditorDirty();
    render(<LibrarySwitcher />);
    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Pinned');

    // 未保存ダイアログでキャンセルすると切り替えない
    fireEvent.click(screen.getByText('Pinned').closest('button')!);
    await waitFor(() =>
      expect(useEditorStore.getState().sheet).toEqual({ kind: 'unsaved', then: 'library' }),
    );
    answerUnsaved('cancel');
    await waitFor(() => expect(useEditorStore.getState().sheet).toBeNull());
    expect(openSpy).not.toHaveBeenCalled();

    // 再度選んで「保存しない」を選ぶとエディタを閉じて Pinned を開く
    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Pinned');
    fireEvent.click(screen.getByText('Pinned').closest('button')!);
    await waitFor(() => expect(useEditorStore.getState().sheet?.kind).toBe('unsaved'));
    answerUnsaved('discard');
    await waitFor(() => expect(openSpy).toHaveBeenCalledWith('/Users/me/Pinned.kuralib'));
    expect(useEditorStore.getState().phase).toBe('closed');
  });

  it('存在しないディレクトリを選ぶと open せず案内を出し、「履歴から削除」で取り除ける', async () => {
    const afterRemove = RECENTS.filter((r) => r.name !== 'Gone');
    vi.mocked(removeRecentLibrary).mockResolvedValueOnce(afterRemove);

    render(<LibrarySwitcher />);
    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Gone');

    fireEvent.click(screen.getByText('Gone').closest('button')!);
    expect(openSpy).not.toHaveBeenCalled();
    expect(screen.getByRole('status')).toHaveTextContent(ja.sidebar.missingLibraryNotice('Gone'));

    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.removeFromHistory }));
    await waitFor(() =>
      expect(removeRecentLibrary).toHaveBeenCalledWith('/Volumes/Offline/Gone.kuralib'),
    );
    await waitFor(() => expect(screen.queryByText('Gone')).toBeNull());
  });

  it('ピン留め切り替え・履歴からの削除・フッターの開く／新規作成が動く', async () => {
    vi.mocked(pinRecentLibrary).mockResolvedValueOnce(
      RECENTS.map((r) => (r.name === 'Pinned' ? { ...r, pinned: false } : r)),
    );
    vi.mocked(pickExistingLibrary).mockResolvedValueOnce('/Users/me/Picked.kuralib');
    vi.mocked(pickNewLibraryLocation).mockResolvedValueOnce('/Users/me/Fresh.kuralib');
    vi.mocked(checkLocation).mockResolvedValueOnce({
      path: '/Users/me/Fresh.kuralib',
      status: 'new',
      syncService: null,
    });

    render(<LibrarySwitcher />);
    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Pinned');

    // ピン解除
    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.unpinLibrary('Pinned') }));
    await waitFor(() =>
      expect(pinRecentLibrary).toHaveBeenCalledWith('/Users/me/Pinned.kuralib', false),
    );
    await waitFor(() => expect(screen.queryByText(ja.sidebar.pinnedLibraries)).toBeNull());

    // フッター「別のライブラリを開く…」
    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.openOther }));
    await waitFor(() => expect(openSpy).toHaveBeenCalledWith('/Users/me/Picked.kuralib'));

    // フッター「新しいライブラリを作る…」
    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.switchLibrary('Alpha') }));
    await screen.findByRole('button', { name: ja.sidebar.createNew });
    fireEvent.click(screen.getByRole('button', { name: ja.sidebar.createNew }));
    await waitFor(() => expect(createSpy).toHaveBeenCalledWith('/Users/me/Fresh.kuralib'));
    expect(notify).not.toHaveBeenCalled();
  });

  it('切り替え進行中の二重呼び出しはロックで 1 回に抑止する', async () => {
    let finish!: () => void;
    const slowOpen = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    );
    useLibraryStore.setState({ open: slowOpen });

    const first = switchToLibrary('/Users/me/First.kuralib');
    const second = switchToLibrary('/Users/me/Second.kuralib');
    await waitFor(() => expect(slowOpen).toHaveBeenCalledTimes(1));
    expect(slowOpen).toHaveBeenCalledWith('/Users/me/First.kuralib');

    finish();
    await Promise.all([first, second]);
    expect(slowOpen).toHaveBeenCalledTimes(1);
  });
});
