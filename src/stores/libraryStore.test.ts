import { beforeEach, describe, expect, it, vi } from 'vitest';

import { useBatchJobsStore } from '../features/recipes/batchJobsStore';
import {
  createLibrary,
  libraryInfo,
  onLibraryUpgrade,
  openLibrary,
  restoreLibrary,
} from '../ipc/library';
import { IpcError } from '../ipc/result';
import { useDownloadsStore } from './downloadsStore';
import { useJobsStore } from './jobsStore';
import { onLibraryReset } from './libraryReset';
import { useLibraryStore } from './libraryStore';
import { useSettingsStore } from './settingsStore';
import { useSidebarStore } from './sidebarStore';
import { receiveUpgrade, useUpgradeStore } from './upgradeStore';
import { useViewStore } from './viewStore';

const order: string[] = [];

vi.mock('../ipc/library', () => ({
  onLibraryUpgrade: vi.fn(async () => {
    // 受け取りの登録は IPC を 1 往復する（待たずに開くと、最初の通知を落とす）
    await new Promise((resolve) => setTimeout(resolve, 5));
    order.push('listen');
    return () => {};
  }),
  restoreLibrary: vi.fn(),
  openLibrary: vi.fn(),
  createLibrary: vi.fn(),
  libraryInfo: vi.fn(),
}));

const info = { name: 'L', path: '/L.kuralib', itemCount: 3, integrity: null, sessionId: 1 };

beforeEach(() => {
  useLibraryStore.setState({
    status: 'loading',
    info: null,
    sessionSeq: 0,
    missingPath: null,
    restoreError: null,
  });
  vi.mocked(restoreLibrary).mockReset();
  vi.mocked(openLibrary).mockReset();
  vi.mocked(createLibrary).mockReset();
  vi.mocked(libraryInfo).mockReset();
  useSettingsStore.setState({ open: false, tab: 'general' });
});

describe('起動のときに前回のライブラリを開く', () => {
  it('更新の通知を受け取り始めてから開く', async () => {
    vi.mocked(restoreLibrary).mockImplementation(async () => {
      order.push('restore');
      return { info, lastPath: info.path };
    });
    await useLibraryStore.getState().restore();
    expect(order).toEqual(['listen', 'restore']);
    expect(onLibraryUpgrade).toHaveBeenCalledTimes(1);
    expect(useLibraryStore.getState().status).toBe('open');
  });

  it('続けて呼ばれても（開発時の StrictMode の 2 回の effect）、開くのは 1 回だけ', async () => {
    // 同じライブラリを 2 つ並べて開くと、新しいバージョンにする前のバックアップがぶつかって両方失敗する（実測）
    vi.mocked(restoreLibrary).mockResolvedValue({ info, lastPath: info.path });
    await Promise.all([useLibraryStore.getState().restore(), useLibraryStore.getState().restore()]);
    await useLibraryStore.getState().restore();
    expect(restoreLibrary).toHaveBeenCalledTimes(1);
    expect(useLibraryStore.getState().status).toBe('open');
  });

  it('開けなかった理由があれば、見つからないとは言わずに理由と場所を持つ', async () => {
    const error = {
      code: 'NoSpace',
      message: 'あと約 120 MB の空きを作ってから開き直してください',
    } as const;
    vi.mocked(restoreLibrary).mockResolvedValue({ info: null, lastPath: '/L.kuralib', error });
    await useLibraryStore.getState().restore();
    expect(useLibraryStore.getState()).toMatchObject({
      status: 'none',
      missingPath: null,
      restoreError: { path: '/L.kuralib', error },
    });
  });

  it('理由がなければ前回の場所が見つからなかった', async () => {
    vi.mocked(restoreLibrary).mockResolvedValue({ info: null, lastPath: '/Volumes/SSD/L.kuralib' });
    await useLibraryStore.getState().restore();
    expect(useLibraryStore.getState()).toMatchObject({
      status: 'none',
      missingPath: '/Volumes/SSD/L.kuralib',
      restoreError: null,
    });
  });

  it('開き終えたら「更新しています」を残さない（通知が欠けても）', async () => {
    vi.mocked(restoreLibrary).mockImplementation(async () => {
      receiveUpgrade({
        phase: 'started',
        path: info.path,
        fromVersion: 6,
        toVersion: 9,
        dbBytes: 1,
        elapsedMs: null,
        error: null,
      });
      useUpgradeStore.setState({ visible: true });
      return { info, lastPath: info.path };
    });
    await useLibraryStore.getState().restore();
    expect(useUpgradeStore.getState()).toMatchObject({ running: null, visible: false });
  });
});

describe('ライブラリを開く', () => {
  it('開けたら前の理由を消す。開けなければ例外のまま（画面が理由を出す）', async () => {
    useLibraryStore.setState({
      status: 'none',
      restoreError: { path: '/old', error: { code: 'Db', message: 'x' } },
    });
    vi.mocked(openLibrary).mockRejectedValueOnce(
      new IpcError({ code: 'LibraryTooNew', message: '新しいバージョン' }),
    );
    await expect(useLibraryStore.getState().open('/new.kuralib')).rejects.toMatchObject({
      code: 'LibraryTooNew',
    });
    vi.mocked(openLibrary).mockResolvedValueOnce(info);
    await useLibraryStore.getState().open(info.path);
    expect(useLibraryStore.getState()).toMatchObject({ status: 'open', restoreError: null });
  });

  it('別ライブラリを開いたら jobsStore・downloadsStore・batchJobsStore・sidebarStore もリセットし sessionSeq を進める', async () => {
    useLibraryStore.setState({ status: 'open', info, sessionSeq: 1 });
    useJobsStore.setState({
      imports: {
        1: {
          id: 1,
          sessionId: 1,
          kind: 'import',
          state: 'running',
          progress: 0.4,
          message: null,
          resultJson: null,
        },
      },
      dismissed: { 1: true },
    });
    useDownloadsStore.setState({ jobs: [], loaded: true });
    useBatchJobsStore.setState({
      jobs: { 5: { id: 5, state: 'running', progress: 0.5, message: null, result: null } },
      dismissed: { 5: true },
    });
    useSidebarStore.setState({
      counts: { all: 3, recent: 0, unsorted: 0, untagged: 0, trash: 0, captures: 0 },
    });
    vi.mocked(openLibrary).mockResolvedValueOnce({
      ...info,
      path: '/other.kuralib',
      sessionId: 2,
    });
    await useLibraryStore.getState().open('/other.kuralib');
    expect(useLibraryStore.getState().sessionSeq).toBe(2);
    expect(useJobsStore.getState().imports).toEqual({});
    expect(useJobsStore.getState().dismissed).toEqual({});
    expect(useDownloadsStore.getState()).toMatchObject({ jobs: [], loaded: false });
    expect(useBatchJobsStore.getState()).toMatchObject({ jobs: {}, dismissed: {} });
    expect(useSidebarStore.getState().counts).toBeNull();
  });

  it('新規作成（create）や切替失敗で前のライブラリが閉じた場合も全ジョブ・サイドバー状態をリセットする', async () => {
    const seed = () => {
      useJobsStore.setState({
        imports: {
          2: {
            id: 2,
            sessionId: 1,
            kind: 'import',
            state: 'running',
            progress: 0.2,
            message: null,
            resultJson: null,
          },
        },
      });
      useDownloadsStore.setState({ jobs: [], loaded: true });
      useBatchJobsStore.setState({
        jobs: { 7: { id: 7, state: 'running', progress: 0.1, message: null, result: null } },
      });
      useSidebarStore.setState({
        counts: { all: 9, recent: 0, unsorted: 0, untagged: 0, trash: 0, captures: 0 },
      });
    };

    // 1. create() でリセット & sessionSeq 増加
    useLibraryStore.setState({ status: 'open', info, sessionSeq: 1 });
    seed();
    vi.mocked(createLibrary).mockResolvedValueOnce({
      ...info,
      path: '/new.kuralib',
      itemCount: 0,
      sessionId: 2,
    });
    await useLibraryStore.getState().create('/new.kuralib');
    expect(useLibraryStore.getState().sessionSeq).toBe(2);
    expect(useJobsStore.getState().imports).toEqual({});
    expect(useDownloadsStore.getState().loaded).toBe(false);
    expect(useBatchJobsStore.getState().jobs).toEqual({});
    expect(useSidebarStore.getState().counts).toBeNull();

    // 2. followFailedSwitch()（前のライブラリも閉じて status='none' へ）でも全ストアがリセットされる
    seed();
    vi.mocked(openLibrary).mockRejectedValueOnce(
      new IpcError({ code: 'LibraryTooNew', message: '新しいバージョン' }),
    );
    vi.mocked(libraryInfo).mockRejectedValueOnce(
      new IpcError({ code: 'NotFound', message: '閉じている' }),
    );
    await expect(useLibraryStore.getState().open('/bad.kuralib')).rejects.toMatchObject({
      code: 'LibraryTooNew',
    });
    expect(useLibraryStore.getState().status).toBe('none');
    expect(useJobsStore.getState().imports).toEqual({});
    expect(useDownloadsStore.getState().loaded).toBe(false);
    expect(useBatchJobsStore.getState().jobs).toEqual({});
    expect(useSidebarStore.getState().counts).toBeNull();
  });

  it('refresh() が open(B) と競合しても前のライブラリの応答・別パスの応答で上書きしない', async () => {
    const infoA = { ...info, path: '/A.kuralib', itemCount: 10, sessionId: 1 };
    const infoB = { ...info, path: '/B.kuralib', itemCount: 2, sessionId: 2 };
    useLibraryStore.setState({ status: 'open', info: infoA, sessionSeq: 1 });

    // ケース 1: refresh() が進行中に open(B) が完了 → 遅れて返った A の応答を捨てる
    let resolveRefreshA: (dto: typeof infoA) => void = () => undefined;
    vi.mocked(libraryInfo).mockImplementationOnce(
      () => new Promise((resolve) => (resolveRefreshA = resolve)),
    );
    const refreshing = useLibraryStore.getState().refresh();
    vi.mocked(openLibrary).mockResolvedValueOnce(infoB);
    await useLibraryStore.getState().open('/B.kuralib');
    resolveRefreshA({ ...infoA, itemCount: 99 });
    await refreshing;
    expect(useLibraryStore.getState().info).toEqual(infoB);

    // ケース 2: libraryInfo() が現在のパス／sessionId と違う別ライブラリの応答を返しても捨てる
    vi.mocked(libraryInfo).mockResolvedValueOnce({ ...infoA, itemCount: 77 });
    await useLibraryStore.getState().refresh();
    expect(useLibraryStore.getState().info).toEqual(infoB);
  });

  /** 開く IPC の中で「新しいバージョンにし始めた」が届き、表示が出たことにする。 */
  const startUpgrade = () => {
    receiveUpgrade({
      phase: 'started',
      path: '/new.kuralib',
      fromVersion: 6,
      toVersion: 9,
      dbBytes: 1,
      elapsedMs: null,
      error: null,
    });
    useUpgradeStore.setState({ visible: true });
  };

  it('開き終えたら・開けなくても「更新しています」を残さない（finished・failed の通知が欠けても）', async () => {
    useLibraryStore.setState({ status: 'none' });
    vi.mocked(openLibrary).mockImplementationOnce(async () => {
      startUpgrade();
      return info;
    });
    await useLibraryStore.getState().open(info.path);
    expect(useUpgradeStore.getState()).toMatchObject({ running: null, visible: false });

    useLibraryStore.setState({ status: 'none' });
    vi.mocked(openLibrary).mockImplementationOnce(async () => {
      startUpgrade();
      throw new IpcError({ code: 'UpgradeFailed', message: '戻しました' });
    });
    await expect(useLibraryStore.getState().open('/new.kuralib')).rejects.toMatchObject({
      code: 'UpgradeFailed',
    });
    expect(useUpgradeStore.getState()).toMatchObject({ running: null, visible: false });
  });

  it('起動のときより先に開いても（ほかの経路から）、更新の通知を受け取り始めてから開く', async () => {
    // 受け取りの登録は一度だけ（upgradeStore の watching）なので、まだ登録していないモジュールで確認する
    vi.resetModules();
    const fresh = await import('./libraryStore');
    const ipc = await import('../ipc/library');
    order.length = 0;
    vi.mocked(ipc.openLibrary).mockImplementationOnce(async () => {
      order.push('open');
      return info;
    });
    await fresh.useLibraryStore.getState().open(info.path);
    expect(order).toEqual(['listen', 'open']);
  });
});

// Rust は前のライブラリを閉じてから開く（src-tauri の AppState::replace_session）。開けなければ、どのライブラリも開いていない
describe('開いているライブラリから別のライブラリを開く・作るのに失敗した', () => {
  const list = { ids: Uint32Array.from([1]), aspects: new Uint16Array(1), groups: [] };
  const closed = new IpcError({ code: 'NotFound', message: 'ライブラリが開かれていません' });

  it('前のライブラリも閉じていれば、初回の画面に戻って理由と場所を出す（開くとき）', async () => {
    useLibraryStore.setState({ status: 'open', info, list });
    vi.mocked(openLibrary).mockRejectedValueOnce(
      new IpcError({
        code: 'LibraryTooNew',
        message: '新しいバージョンの Kura で作られたライブラリです',
      }),
    );
    vi.mocked(libraryInfo).mockRejectedValueOnce(closed);
    await expect(useLibraryStore.getState().open('/B.kuralib')).rejects.toMatchObject({
      code: 'LibraryTooNew',
    });
    expect(useLibraryStore.getState()).toMatchObject({
      status: 'none',
      info: null,
      list: null,
      missingPath: null,
      restoreError: {
        path: '/B.kuralib',
        error: {
          code: 'LibraryTooNew',
          message: '新しいバージョンの Kura で作られたライブラリです',
        },
      },
    });
  });

  it('作るときも同じ', async () => {
    useLibraryStore.setState({ status: 'open', info, list });
    vi.mocked(createLibrary).mockRejectedValueOnce(
      new IpcError({ code: 'Io', message: '書き込めません' }),
    );
    vi.mocked(libraryInfo).mockRejectedValueOnce(closed);
    await expect(useLibraryStore.getState().create('/C.kuralib')).rejects.toMatchObject({
      code: 'Io',
    });
    expect(useLibraryStore.getState()).toMatchObject({
      status: 'none',
      restoreError: { path: '/C.kuralib', error: { code: 'Io' } },
    });
  });

  it('前のライブラリがまだ開いていれば（閉じる前に失敗した）、そのまま', async () => {
    useLibraryStore.setState({ status: 'open', info, list });
    vi.mocked(openLibrary).mockRejectedValueOnce(new Error('切れた'));
    vi.mocked(libraryInfo).mockResolvedValueOnce(info);
    await expect(useLibraryStore.getState().open('/B.kuralib')).rejects.toThrow('切れた');
    expect(useLibraryStore.getState()).toMatchObject({ status: 'open', info, restoreError: null });
  });

  // M11 の確認 F1：設定のシート（LibraryScreen の中）のライブラリのタブから切り替えに失敗すると、初回の画面では
  // シートごと外れるのに開いたフラグが残り、次に開いたライブラリでいきなり設定のシートが出ていた
  it('初回の画面に戻ったら、設定のシートも閉じる', async () => {
    useLibraryStore.setState({ status: 'open', info, list });
    useSettingsStore.getState().show('library');
    vi.mocked(openLibrary).mockRejectedValueOnce(
      new IpcError({ code: 'LibraryTooNew', message: '新しいバージョン' }),
    );
    vi.mocked(libraryInfo).mockRejectedValueOnce(closed);
    await expect(useLibraryStore.getState().open('/B.kuralib')).rejects.toMatchObject({
      code: 'LibraryTooNew',
    });
    expect(useLibraryStore.getState().status).toBe('none');
    expect(useSettingsStore.getState().open).toBe(false);
  });

  it('まだ開いていれば、設定のシートも開いたまま（切り替えに使っていたタブに戻れる）', async () => {
    useLibraryStore.setState({ status: 'open', info, list });
    useSettingsStore.getState().show('library');
    vi.mocked(openLibrary).mockRejectedValueOnce(new Error('切れた'));
    vi.mocked(libraryInfo).mockResolvedValueOnce(info);
    await expect(useLibraryStore.getState().open('/B.kuralib')).rejects.toThrow('切れた');
    expect(useSettingsStore.getState()).toMatchObject({ open: true, tab: 'library' });
  });

  // M11 の確認 F3：F6 の修正の 2 つのブランチを守る
  it('開いているかを確認できなかった（NotFound 以外）ときは、開いたまま扱う（初回の画面に落とさない）', async () => {
    useLibraryStore.setState({ status: 'open', info, list });
    vi.mocked(openLibrary).mockRejectedValueOnce(
      new IpcError({ code: 'LibraryTooNew', message: '新しいバージョン' }),
    );
    vi.mocked(libraryInfo).mockRejectedValueOnce(
      new IpcError({ code: 'Db', message: 'database is locked' }),
    );
    await expect(useLibraryStore.getState().open('/B.kuralib')).rejects.toMatchObject({
      code: 'LibraryTooNew',
    });
    expect(useLibraryStore.getState()).toMatchObject({
      status: 'open',
      info,
      list,
      restoreError: null,
    });
  });

  it('初回の画面から開けなかったときは画面が自分で理由を出す（状態を変えない・確認しない）', async () => {
    useLibraryStore.setState({ status: 'none', info: null });
    vi.mocked(openLibrary).mockRejectedValueOnce(
      new IpcError({ code: 'NoSpace', message: '空きが足りません' }),
    );
    await expect(useLibraryStore.getState().open('/B.kuralib')).rejects.toMatchObject({
      code: 'NoSpace',
    });
    expect(useLibraryStore.getState()).toMatchObject({ status: 'none', restoreError: null });
    expect(libraryInfo).not.toHaveBeenCalled();
  });

  it('初回の画面から作れなかったときも同じ（理由のカードを重ねて出さない）', async () => {
    useLibraryStore.setState({ status: 'none', info: null });
    vi.mocked(createLibrary).mockRejectedValueOnce(
      new IpcError({ code: 'Io', message: '書き込めません' }),
    );
    // 確認しても閉じている（初回の画面）と応答する。呼べば restoreError が立つ
    vi.mocked(libraryInfo).mockRejectedValue(closed);
    await expect(useLibraryStore.getState().create('/C.kuralib')).rejects.toMatchObject({
      code: 'Io',
    });
    expect(useLibraryStore.getState()).toMatchObject({ status: 'none', restoreError: null });
    expect(libraryInfo).not.toHaveBeenCalled();
  });

  it('切替中ロック（switching）で多重 open/create を防ぎ、切替完了時に QuickLook と onLibraryReset 購読者を閉じる（M28-2）', async () => {
    useLibraryStore.setState({ status: 'open', info, switching: false });
    useViewStore.setState({
      selection: { ids: [1], anchor: 1, focus: 1 },
      quickLook: true,
    });
    const resetSpy = vi.fn();
    const unsub = onLibraryReset(resetSpy);
    let resolveOpen!: (dto: typeof info) => void;
    vi.mocked(openLibrary).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveOpen = resolve;
        }),
    );

    try {
      const p1 = useLibraryStore.getState().open('/B.kuralib');
      const p2 = useLibraryStore.getState().open('/C.kuralib');
      const p3 = useLibraryStore.getState().create('/D.kuralib');
      expect(useLibraryStore.getState().switching).toBe(true);

      await new Promise((r) => setTimeout(r, 15));
      expect(openLibrary).toHaveBeenCalledTimes(1);
      expect(openLibrary).toHaveBeenCalledWith('/B.kuralib');
      expect(createLibrary).not.toHaveBeenCalled();

      resolveOpen({ ...info, name: 'B', path: '/B.kuralib', sessionId: 2 });
      await Promise.all([p1, p2, p3]);
      expect(useLibraryStore.getState().switching).toBe(false);
      expect(useViewStore.getState().quickLook).toBe(false);
      expect(resetSpy).toHaveBeenCalledOnce();
    } finally {
      unsub();
    }
  });
});
