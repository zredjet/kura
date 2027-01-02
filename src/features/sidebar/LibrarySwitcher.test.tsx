import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { jaApp } from '../../i18n/ja/app';
import { jaLibrary } from '../../i18n/ja/library';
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
import { useSearchStore } from '../../stores/searchStore';
import { useViewStore } from '../../stores/viewStore';
import { answerUnsaved } from '../editor/editorSave';
import { useEditorStore } from '../editor/editorStore';
import { handleLibraryKey } from '../library/useLibraryKeys';
import { usePlayerStore } from '../player/playerStore';
import { useTriageStore } from '../triage/triageStore';
import { createNew, LibrarySwitcher, openOther, switchToLibrary } from './LibrarySwitcher';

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
    const trigger = screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') });
    fireEvent.click(trigger);

    const dialog = await screen.findByRole('dialog', { name: jaLibrary.sidebar.switchMenu });
    expect(dialog).toBeInTheDocument();
    expect(await screen.findByText(jaLibrary.sidebar.pinnedLibraries)).toBeInTheDocument();
    expect(screen.getByText(jaLibrary.sidebar.recentLibraries)).toBeInTheDocument();

    // ピン留めが最近より前に並び、~ でパスが省略される
    const names = Array.from(dialog.querySelectorAll('[data-switcher-item="true"]')).map((el) =>
      el.textContent?.trim(),
    );
    expect(names[0]).toContain('Pinned');
    expect(names[0]).toContain('~/Pinned.kuralib');
    expect(names[1]).toContain('Alpha');
    expect(names[2]).toContain('Gone');
    expect(names[2]).toContain(jaLibrary.sidebar.missingLibrary);

    // すでに開いている Alpha をクリックしても open は呼ばず閉じるだけ
    const alphaRow = Array.from(
      dialog.querySelectorAll<HTMLButtonElement>('[data-switcher-item="true"]'),
    ).find((b) => b.textContent?.includes('Alpha'))!;
    fireEvent.click(alphaRow);
    expect(openSpy).not.toHaveBeenCalled();
    expect(screen.queryByRole('dialog', { name: jaLibrary.sidebar.switchMenu })).toBeNull();
  });

  it('別ライブラリをクリックすると requestCloseEditor("library") を通してから切り替える', async () => {
    setEditorDirty();
    render(<LibrarySwitcher />);
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') }));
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
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Pinned');
    fireEvent.click(screen.getByText('Pinned').closest('button')!);
    await waitFor(() => expect(useEditorStore.getState().sheet?.kind).toBe('unsaved'));
    answerUnsaved('discard');
    await waitFor(() => expect(openSpy).toHaveBeenCalledWith('/Users/me/Pinned.kuralib'));
    expect(useEditorStore.getState().phase).toBe('closed');
  });

  it('存在しないディレクトリを選ぶと再検証し、依然不在なら案内を出し、「履歴から削除」で取り除ける（復帰していればそのまま開く）', async () => {
    const afterRemove = RECENTS.filter((r) => r.name !== 'Gone');
    vi.mocked(removeRecentLibrary).mockResolvedValueOnce(afterRemove);

    render(<LibrarySwitcher />);
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Gone');

    // 再検証しても依然不在なら案内を出す
    vi.mocked(listRecentLibraries).mockResolvedValueOnce(RECENTS);
    fireEvent.click(screen.getByText('Gone').closest('button')!);
    expect(await screen.findByRole('status')).toHaveTextContent(
      jaLibrary.sidebar.missingLibraryNotice('Gone'),
    );
    expect(openSpy).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.removeFromHistory }));
    await waitFor(() =>
      expect(removeRecentLibrary).toHaveBeenCalledWith('/Volumes/Offline/Gone.kuralib'),
    );
    await waitFor(() => expect(screen.queryByText('Gone')).toBeNull());

    // 外付けドライブ再接続などで復帰していたらそのまま切り替える
    vi.mocked(listRecentLibraries)
      .mockResolvedValueOnce(RECENTS)
      .mockResolvedValueOnce(RECENTS.map((r) => (r.name === 'Gone' ? { ...r, exists: true } : r)));
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') }));
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Gone');
    fireEvent.click(screen.getByText('Gone').closest('button')!);
    await waitFor(() => expect(openSpy).toHaveBeenCalledWith('/Volumes/Offline/Gone.kuralib'));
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
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Pinned');

    // ピン解除
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.unpinLibrary('Pinned') }));
    await waitFor(() =>
      expect(pinRecentLibrary).toHaveBeenCalledWith('/Users/me/Pinned.kuralib', false),
    );
    await waitFor(() => expect(screen.queryByText(jaLibrary.sidebar.pinnedLibraries)).toBeNull());

    // フッター「別のライブラリを開く…」
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.openOther }));
    await waitFor(() => expect(openSpy).toHaveBeenCalledWith('/Users/me/Picked.kuralib'));

    // フッター「新しいライブラリを作る…」
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') }));
    await screen.findByRole('button', { name: jaLibrary.sidebar.createNew });
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.createNew }));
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

  it('フォーカス離脱・モーダル起動で閉じ、展開中はライブラリ単一キーと Escape を遮断する', async () => {
    useViewStore.setState({ selection: { ids: [1], anchor: 1, focus: 1 }, quickLook: false });
    const onLibKey = vi.fn((e: KeyboardEvent) => {
      if (handleLibraryKey(e)) e.preventDefault();
    });
    window.addEventListener('keydown', onLibKey);
    try {
      render(
        <div>
          <LibrarySwitcher />
          <button type="button">outside-btn</button>
        </div>,
      );
      const trigger = screen.getByRole('button', {
        name: jaLibrary.sidebar.switchLibrary('Alpha'),
      });
      fireEvent.click(trigger);
      const dialog = await screen.findByRole('dialog', { name: jaLibrary.sidebar.switchMenu });
      await screen.findByText('Pinned');

      // 展開中は Escape でポップオーバーだけ閉じ、ライブラリの選択は解除されない
      fireEvent.keyDown(window, { key: ' ', cancelable: true });
      expect(useViewStore.getState().quickLook).toBe(false);
      fireEvent.keyDown(window, { key: 'Escape', cancelable: true });
      expect(screen.queryByRole('dialog', { name: jaLibrary.sidebar.switchMenu })).toBeNull();
      expect(useViewStore.getState().selection.focus).toBe(1);

      // 外側へフォーカスが移ったら（Tab 離脱）閉じる
      fireEvent.click(trigger);
      expect(
        await screen.findByRole('dialog', { name: jaLibrary.sidebar.switchMenu }),
      ).toBeInTheDocument();
      expect(dialog).not.toBeNull();
      fireEvent.focusIn(screen.getByRole('button', { name: 'outside-btn' }));
      expect(screen.queryByRole('dialog', { name: jaLibrary.sidebar.switchMenu })).toBeNull();

      // ⌘K 検索パレットが開いたら閉じる
      fireEvent.click(trigger);
      expect(
        await screen.findByRole('dialog', { name: jaLibrary.sidebar.switchMenu }),
      ).toBeInTheDocument();
      useSearchStore.setState({ open: true });
      await waitFor(() =>
        expect(screen.queryByRole('dialog', { name: jaLibrary.sidebar.switchMenu })).toBeNull(),
      );
      useSearchStore.setState({ open: false });

      // エディタ・トリアージ・シアターが開いたときも自動で閉じる
      fireEvent.click(trigger);
      expect(
        await screen.findByRole('dialog', { name: jaLibrary.sidebar.switchMenu }),
      ).toBeInTheDocument();
      useEditorStore.setState({ phase: 'open' });
      await waitFor(() =>
        expect(screen.queryByRole('dialog', { name: jaLibrary.sidebar.switchMenu })).toBeNull(),
      );
      useEditorStore.setState({ phase: 'closed' });

      fireEvent.click(trigger);
      expect(
        await screen.findByRole('dialog', { name: jaLibrary.sidebar.switchMenu }),
      ).toBeInTheDocument();
      useTriageStore.setState({ open: true });
      await waitFor(() =>
        expect(screen.queryByRole('dialog', { name: jaLibrary.sidebar.switchMenu })).toBeNull(),
      );
      useTriageStore.setState({ open: false });

      fireEvent.click(trigger);
      expect(
        await screen.findByRole('dialog', { name: jaLibrary.sidebar.switchMenu }),
      ).toBeInTheDocument();
      usePlayerStore.setState({ active: true, mode: 'theater' });
      await waitFor(() =>
        expect(screen.queryByRole('dialog', { name: jaLibrary.sidebar.switchMenu })).toBeNull(),
      );
      usePlayerStore.setState({ active: false, mode: 'mini' });
    } finally {
      window.removeEventListener('keydown', onLibKey);
    }
  });

  it('pin / remove の応答が遅延・逆順になっても新しい状態を古い応答で上書きしない', async () => {
    let resolvePin!: (list: RecentLibraryDto[]) => void;
    let resolveRemove!: (list: RecentLibraryDto[]) => void;
    vi.mocked(pinRecentLibrary).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolvePin = resolve;
        }),
    );
    vi.mocked(removeRecentLibrary).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveRemove = resolve;
        }),
    );

    render(<LibrarySwitcher />);
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.switchLibrary('Alpha') }));
    await screen.findByText('Pinned');

    // 先にピン解除、続いて削除を連続実行（直列化＋世代ガードで古いピン応答は捨てられる）
    fireEvent.click(screen.getByRole('button', { name: jaLibrary.sidebar.unpinLibrary('Pinned') }));
    fireEvent.click(
      screen.getByRole('button', { name: jaLibrary.sidebar.removeRecentLibrary('Gone') }),
    );

    await waitFor(() => expect(pinRecentLibrary).toHaveBeenCalledOnce());
    resolvePin(RECENTS.map((r) => (r.name === 'Pinned' ? { ...r, pinned: false } : r)));
    await waitFor(() => expect(removeRecentLibrary).toHaveBeenCalledOnce());
    resolveRemove(RECENTS.filter((r) => r.name !== 'Gone').map((r) => ({ ...r, pinned: false })));

    await waitFor(() => expect(screen.queryByText('Gone')).toBeNull());
    expect(screen.queryByText(jaLibrary.sidebar.pinnedLibraries)).toBeNull();
  });

  it('初回画面（Welcome）からファイルメニュー経由で失敗したら restoreError へ反映する', async () => {
    useLibraryStore.setState({ status: 'none', info: null, restoreError: null, switching: false });
    vi.mocked(pickNewLibraryLocation).mockResolvedValueOnce('/Users/me/Busy');
    vi.mocked(checkLocation).mockResolvedValueOnce({
      path: '/Users/me/Busy.kuralib',
      status: 'occupied',
      syncService: null,
    });

    await createNew();
    expect(useLibraryStore.getState().restoreError).toMatchObject({
      path: '/Users/me/Busy.kuralib',
      error: { message: jaApp.welcome.occupied },
    });

    useLibraryStore.setState({ restoreError: null });
    vi.mocked(pickExistingLibrary).mockResolvedValueOnce('/Users/me/Bad.kuralib');
    useLibraryStore.setState({
      open: vi.fn(async () => {
        throw new Error('開けません');
      }),
    });
    await openOther();
    expect(useLibraryStore.getState().restoreError).toMatchObject({
      path: '/Users/me/Bad.kuralib',
      error: { message: '開けません' },
    });
  });
});
