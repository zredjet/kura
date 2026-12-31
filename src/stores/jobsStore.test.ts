import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { listPendingSaves } from '../ipc/edit';
import { type JobDto, type JobProgress, listJobs, onJobProgress } from '../ipc/jobs';
import { useDownloadsStore } from './downloadsStore';
import { refreshAnalyzing, refreshThumbnails } from './itemCache';
import {
  onAnyJob,
  reactToJob,
  SAVE_CAPSULE_DELAY_MS,
  type SaveJob,
  selectCurrentImport,
  nextSaveProgress,
  selectItemSave,
  shownSaves,
  startJobEvents,
  useJobsStore,
} from './jobsStore';
import { useLibraryStore } from './libraryStore';

vi.mock('../ipc/jobs', async (original) => ({
  ...(await original<typeof import('../ipc/jobs')>()),
  listJobs: vi.fn(async () => []),
  onJobProgress: vi.fn(async () => () => undefined),
}));

vi.mock('../ipc/edit', async (original) => ({
  ...(await original<typeof import('../ipc/edit')>()),
  listPendingSaves: vi.fn(async () => []),
}));

vi.mock('./itemCache', async (original) => ({
  ...(await original<typeof import('./itemCache')>()),
  refreshAnalyzing: vi.fn(),
  refreshThumbnails: vi.fn(),
}));

function event(over: Partial<JobProgress>): JobProgress {
  return {
    id: 1,
    sessionId: 1,
    kind: 'import',
    state: 'running',
    progress: null,
    message: null,
    resultJson: null,
    ...over,
  };
}

const openLib = (sessionId = 1) =>
  useLibraryStore.setState({
    status: 'open',
    info: { name: 'L', path: '/L.kuralib', itemCount: 0, integrity: null, sessionId },
  });

beforeEach(() => {
  useJobsStore.getState().resetForLibrary();
  vi.mocked(listJobs).mockReset();
  vi.mocked(listJobs).mockResolvedValue([]);
  vi.mocked(listPendingSaves).mockReset();
  vi.mocked(listPendingSaves).mockResolvedValue([]);
});

describe('jobsStore', () => {
  it('取り込みのイベントだけを、前の進捗を引き継いで反映する', () => {
    const { apply } = useJobsStore.getState();
    apply(event({ progress: 0.4, message: '4 / 10 項目' }));
    apply(event({ state: 'paused' }));
    apply(event({ id: 2, kind: 'thumbnail' }));
    const job = useJobsStore.getState().imports[1];
    expect(job).toMatchObject({ state: 'paused', progress: 0.4, message: '4 / 10 項目' });
    expect(useJobsStore.getState().imports[2]).toBeUndefined();
  });

  it('消していないもののうち新しいものを出す', () => {
    const { apply, dismiss } = useJobsStore.getState();
    apply(event({ id: 3, state: 'done' }));
    apply(event({ id: 5, state: 'queued' }));
    expect(selectCurrentImport(useJobsStore.getState())?.id).toBe(5);
    dismiss(5);
    expect(selectCurrentImport(useJobsStore.getState())?.id).toBe(3);
    dismiss(3);
    expect(selectCurrentImport(useJobsStore.getState())).toBeNull();
  });
});

describe('reactToJob', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.mocked(refreshAnalyzing).mockClear();
    vi.mocked(refreshThumbnails).mockClear();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it('解析のジョブが進んだら、解析待ちのものをまとめて取り直す（透過・ドット絵・マークが届く）', () => {
    reactToJob(event({ id: 7, kind: 'analyze', progress: 0.1 }));
    reactToJob(event({ id: 7, kind: 'analyze', progress: 0.2 }));
    reactToJob(event({ id: 7, kind: 'analyze', state: 'done' }));
    expect(refreshAnalyzing).not.toHaveBeenCalled();
    vi.advanceTimersByTime(1000);
    expect(refreshAnalyzing).toHaveBeenCalledTimes(1);
    expect(refreshThumbnails).not.toHaveBeenCalled();
  });

  it('サムネイルのジョブが進んだら、まだのもの・作り直し中のものを取り直す', () => {
    reactToJob(event({ id: 8, kind: 'thumbnail' }));
    vi.advanceTimersByTime(500);
    expect(refreshThumbnails).toHaveBeenCalledTimes(1);
    expect(refreshAnalyzing).not.toHaveBeenCalled();
  });
});

describe('onAnyJob', () => {
  it('進捗イベントをほかの画面（画像エディタの保存）へ回し、外したら回さない', async () => {
    openLib(1);
    const stop = startJobEvents();
    const handler = vi.mocked(onJobProgress).mock.calls.at(-1)?.[0];
    const seen: JobProgress[] = [];
    const off = onAnyJob((e) => seen.push(e));
    handler?.(event({ id: 9, sessionId: 1, kind: 'edit', state: 'done' }));
    off();
    handler?.(event({ id: 10, sessionId: 1, kind: 'edit', state: 'done' }));
    expect(seen.map((e) => e.id)).toEqual([9]);
    stop();
  });
});

describe('保存のジョブ（カプセル・開き直したエディタ）', () => {
  /** 投入したばかりの保存を保持する。 */
  function track(over: Partial<Omit<SaveJob, 'shown'>> = {}) {
    useJobsStore.getState().trackSave({
      id: 9,
      itemId: 7,
      itemTitle: 'long-60min',
      mode: 'overwrite',
      newTitle: null,
      state: 'queued',
      progress: null,
      message: null,
      ...over,
    });
  }
  const edit = (over: Partial<JobProgress>) => event({ id: 9, kind: 'edit', ...over });
  const saves = () => useJobsStore.getState().saves;
  const shown = () => shownSaves(saves()).map((j) => j.id);

  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('一瞬で終わる保存は出さず、1 秒動いている保存だけを出す', () => {
    track();
    useJobsStore.getState().apply(edit({ state: 'running', progress: 0.5 }));
    expect(shown()).toEqual([]);
    vi.advanceTimersByTime(SAVE_CAPSULE_DELAY_MS - 1);
    expect(shown()).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(shown()).toEqual([9]);
    expect(saves()[9]).toMatchObject({ state: 'running', progress: 0.5 });
  });

  it('1 秒より前に終わったら出さず、終わったら消す（完了・失敗・中止の状態を持たない）', () => {
    track();
    useJobsStore.getState().apply(edit({ state: 'done', progress: 1 }));
    vi.advanceTimersByTime(SAVE_CAPSULE_DELAY_MS * 2);
    expect(saves()).toEqual({});

    for (const [id, state] of [
      [10, 'failed'],
      [11, 'canceled'],
    ] as const) {
      track({ id });
      vi.advanceTimersByTime(SAVE_CAPSULE_DELAY_MS);
      expect(shown()).toEqual([id]);
      useJobsStore.getState().apply(edit({ id, state }));
      expect(shown()).toEqual([]);
    }
  });

  it('一時停止中はすぐ出す。再開しても消えず、進捗は先頭から', () => {
    track();
    useJobsStore
      .getState()
      .apply(edit({ state: 'running', progress: 0.42, message: '描いています' }));
    // 一時停止のイベントは進捗を持たない（DB に進捗を書かないので）：前の値を引き継ぐ
    useJobsStore.getState().apply(edit({ state: 'paused', progress: null, message: null }));
    expect(shown()).toEqual([9]);
    expect(saves()[9]).toMatchObject({ state: 'paused', progress: 0.42 });

    useJobsStore.getState().apply(edit({ state: 'queued', progress: null }));
    expect(shown()).toEqual([9]);
    expect(saves()[9]).toMatchObject({ state: 'queued', progress: null, message: null });
    useJobsStore.getState().apply(edit({ state: 'running', progress: null }));
    expect(saves()[9]?.progress).toBeNull();
    useJobsStore.getState().apply(edit({ state: 'running', progress: 0.05 }));
    expect(saves()[9]?.progress).toBe(0.05);
  });

  it('一時停止のイベントは止めた時点の進捗を保つ（DB の古い値に戻さない）。前の値がなければイベントの値', () => {
    track();
    useJobsStore.getState().apply(edit({ state: 'running', progress: 0.7 }));
    useJobsStore.getState().apply(edit({ state: 'paused', progress: 0.36, message: null }));
    expect(saves()[9]).toMatchObject({ state: 'paused', progress: 0.7 });
    expect(
      nextSaveProgress({ state: 'queued', progress: null }, { state: 'paused', progress: 0.36 }),
    ).toBe(0.36);
  });

  it('取り込み・書き出しの表には入れない。未知のジョブのイベントでは増やさない', () => {
    useJobsStore.getState().apply(edit({ state: 'running' }));
    expect(useJobsStore.getState().imports).toEqual({});
    expect(saves()).toEqual({});
  });

  it('投入する応答より先に終わりのイベントが届いても、動いていることにしない', () => {
    useJobsStore.getState().apply(edit({ state: 'done' }));
    track();
    expect(saves()).toEqual({});
  });

  it('アイテムの保存を引ける', () => {
    track();
    track({ id: 10, itemId: 8 });
    const { saves: all } = useJobsStore.getState();
    expect(selectItemSave(all, 7)?.id).toBe(9);
    expect(selectItemSave(all, 8)?.id).toBe(10);
    expect(selectItemSave(all, 1)).toBeNull();
  });

  it('ライブラリを開いたら終わっていない保存を読み直す（前のライブラリのものは捨てる）。別名は新しい名前を持つ', async () => {
    track({ id: 3 });
    vi.mocked(listPendingSaves).mockResolvedValue([
      {
        job: 21,
        itemId: 7,
        itemTitle: 'long-60min',
        mode: { type: 'overwrite' },
        state: 'paused',
        progress: null,
        message: null,
      },
      {
        job: 22,
        itemId: 8,
        itemTitle: 'hero',
        mode: { type: 'saveAs', title: '夕方' },
        state: 'queued',
        progress: null,
        message: null,
      },
      {
        job: 23,
        itemId: 9,
        itemTitle: null,
        mode: { type: 'revert' },
        state: 'running',
        progress: 0.5,
        message: '書いています',
      },
    ]);
    await useJobsStore.getState().reloadSaves();
    expect(saves()[3]).toBeUndefined();
    expect(saves()[21]).toMatchObject({ itemId: 7, mode: 'overwrite', newTitle: null });
    expect(saves()[22]).toMatchObject({ itemId: 8, mode: 'saveAs', newTitle: '夕方' });
    expect(saves()[23]).toMatchObject({ itemTitle: null, mode: 'revert', progress: 0.5 });
    // 一時停止中はすぐ、ほかは 1 秒たってから
    expect(shown()).toEqual([21]);
    vi.advanceTimersByTime(SAVE_CAPSULE_DELAY_MS);
    expect(shown()).toEqual([21, 22, 23]);
  });

  it('読み直しの応答より先に届いたイベントを優先し、ライブラリを替えたあとの応答は捨てる', async () => {
    let answer: (list: Awaited<ReturnType<typeof listPendingSaves>>) => void = () => undefined;
    const row = {
      itemId: 7,
      itemTitle: 'a',
      mode: { type: 'overwrite' as const },
      state: 'running' as const,
      progress: null,
      message: null,
    };
    vi.mocked(listPendingSaves).mockImplementationOnce(
      () => new Promise((resolve) => (answer = resolve)),
    );
    const loading = useJobsStore.getState().reloadSaves();
    // 応答を待つ間に：ジョブ 21 は終わり、ジョブ 22 は投入して一時停止した
    useJobsStore.getState().apply(edit({ id: 21, state: 'done' }));
    track({ id: 22 });
    useJobsStore.getState().apply(edit({ id: 22, state: 'paused' }));
    answer([
      { ...row, job: 21 },
      { ...row, job: 22 },
    ]);
    await loading;
    expect(saves()[21]).toBeUndefined();
    expect(saves()[22]?.state).toBe('paused');

    // ライブラリを替えた（読み直しを再要求した）あとに前の応答が届いても使わない
    vi.mocked(listPendingSaves).mockImplementationOnce(
      () => new Promise((resolve) => (answer = resolve)),
    );
    const stale = useJobsStore.getState().reloadSaves();
    const staleAnswer = answer;
    await useJobsStore.getState().reloadSaves();
    staleAnswer([{ ...row, job: 30 }]);
    await stale;
    expect(saves()).toEqual({});
  });

  it('読み直し：要求する前から知っていて一覧にないジョブは終わったものとして消す。要求したあとに投入したものは消さない。動いているものの状態は替えない', async () => {
    track({ id: 1 });
    track({ id: 2, state: 'running', progress: 0.5 });
    let answer: (list: Awaited<ReturnType<typeof listPendingSaves>>) => void = () => undefined;
    vi.mocked(listPendingSaves).mockImplementationOnce(
      () => new Promise((resolve) => (answer = resolve)),
    );
    const reading = useJobsStore.getState().readSaves();
    track({ id: 3 });
    answer([
      {
        job: 2,
        itemId: 7,
        itemTitle: 'a',
        mode: { type: 'overwrite' },
        state: 'queued',
        progress: null,
        message: null,
      },
    ]);
    await reading;
    expect(saves()[1]).toBeUndefined();
    expect(saves()[2]).toMatchObject({ state: 'running', progress: 0.5 });
    expect(saves()[3]).toBeDefined();
    // 消したジョブは一覧の古い応答で戻さない
    track({ id: 1 });
    expect(saves()[1]).toBeUndefined();
  });

  it('読めなくても止めない', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    vi.mocked(listPendingSaves).mockRejectedValueOnce(new Error('読めない'));
    await useJobsStore.getState().reloadSaves();
    expect(saves()).toEqual({});
    expect(warn).toHaveBeenCalled();
    warn.mockRestore();
  });
});

describe('ライブラリ切り替え時のリセットと世代ガード（resetForLibrary）', () => {
  function jobDto(over: Partial<JobDto> = {}): JobDto {
    return {
      id: 1,
      kind: 'import',
      state: 'running',
      progress: 0.25,
      message: '取り込み中',
      resultJson: null,
      errorCode: null,
      createdAt: 0,
      startedAt: 0,
      finishedAt: null,
      ...over,
    };
  }

  beforeEach(() => {
    vi.useFakeTimers();
    vi.mocked(refreshAnalyzing).mockClear();
    vi.mocked(refreshThumbnails).mockClear();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('resetForLibrary は前のライブラリの imports・dismissed・saves・endedSaves と予約タイマーをすべて捨てる', () => {
    const store = useJobsStore.getState();
    store.apply(event({ id: 1, kind: 'import', state: 'running', progress: 0.5 }));
    store.dismiss(1);
    store.trackSave({
      id: 1,
      itemId: 7,
      itemTitle: 'libA',
      mode: 'overwrite',
      newTitle: null,
      state: 'running',
      progress: 0.3,
      message: null,
    });
    store.apply(event({ id: 2, kind: 'edit', state: 'done' }));
    reactToJob(event({ id: 3, kind: 'analyze' }));
    reactToJob(event({ id: 4, kind: 'thumbnail' }));

    // 400ms 経過時点（thumbnail 500ms / save 1000ms 発火前）でライブラリ B へ切り替え、同じ ID=1 の保存を投入する
    vi.advanceTimersByTime(400);
    useJobsStore.getState().resetForLibrary();

    expect(useJobsStore.getState()).toMatchObject({
      imports: {},
      dismissed: {},
      saves: {},
      endedSaves: {},
    });

    useJobsStore.getState().trackSave({
      id: 1,
      itemId: 99,
      itemTitle: 'libB',
      mode: 'overwrite',
      newTitle: null,
      state: 'running',
      progress: 0.1,
      message: null,
    });

    // ライブラリ A の予約時刻（1000ms 経過）を過ぎても、A のタイマーは発火しない
    vi.advanceTimersByTime(600);
    expect(useJobsStore.getState().saves[1]?.shown).toBe(false);
    expect(refreshAnalyzing).not.toHaveBeenCalled();
    expect(refreshThumbnails).not.toHaveBeenCalled();

    // ライブラリ B の 1 秒経過（+400ms）で初めて shown になる
    vi.advanceTimersByTime(400);
    expect(useJobsStore.getState().saves[1]?.shown).toBe(true);
  });

  it('ライブラリ A の遅い load() が resetForLibrary() やライブラリ B の load() の後に返っても破棄される', async () => {
    let resolveA: (jobs: JobDto[]) => void = () => undefined;
    vi.mocked(listJobs).mockImplementationOnce(
      () => new Promise<JobDto[]>((resolve) => (resolveA = resolve)),
    );
    const loadingA = useJobsStore.getState().load();

    // ライブラリ B へ切り替え、B の load() を先に完了させる
    useJobsStore.getState().resetForLibrary();
    vi.mocked(listJobs).mockResolvedValueOnce([
      jobDto({ id: 20, kind: 'export', state: 'paused', message: 'B の書き出し' }),
    ]);
    await useJobsStore.getState().load();
    expect(Object.keys(useJobsStore.getState().imports)).toEqual(['20']);

    // 遅れて届いたライブラリ A の応答は破棄され、B の状態を壊さない
    resolveA([jobDto({ id: 10, kind: 'import', state: 'running', message: 'A の取り込み' })]);
    await loadingA;
    expect(useJobsStore.getState().imports[10]).toBeUndefined();
    expect(useJobsStore.getState().imports[20]).toMatchObject({
      id: 20,
      kind: 'export',
      message: 'B の書き出し',
    });

    // 次の切り替え先でまだ load() を呼んでいない状態でも、古い応答は破棄される
    let resolveB2: (jobs: JobDto[]) => void = () => undefined;
    vi.mocked(listJobs).mockImplementationOnce(
      () => new Promise<JobDto[]>((resolve) => (resolveB2 = resolve)),
    );
    const loadingB2 = useJobsStore.getState().load();
    useJobsStore.getState().resetForLibrary();
    resolveB2([jobDto({ id: 30, kind: 'import', state: 'running' })]);
    await loadingB2;
    expect(useJobsStore.getState().imports).toEqual({});
  });

  it('ライブラリ A の遅い readSaves() も resetForLibrary() 後に返ったら破棄される', async () => {
    let resolveSavesA: (list: Awaited<ReturnType<typeof listPendingSaves>>) => void = () =>
      undefined;
    vi.mocked(listPendingSaves).mockImplementationOnce(
      () => new Promise((resolve) => (resolveSavesA = resolve)),
    );
    const readingA = useJobsStore.getState().readSaves();

    useJobsStore.getState().resetForLibrary();
    resolveSavesA([
      {
        job: 41,
        itemId: 7,
        itemTitle: 'libA',
        mode: { type: 'overwrite' },
        state: 'paused',
        progress: null,
        message: null,
      },
    ]);
    await expect(readingA).resolves.toBe(false);
    expect(useJobsStore.getState().saves).toEqual({});
  });

  it('startJobEvents は stop() 後に届いた遅着イベントを無視する', () => {
    openLib(1);
    const stop = startJobEvents();
    const handler = vi.mocked(onJobProgress).mock.calls.at(-1)?.[0];
    const seen: JobProgress[] = [];
    const off = onAnyJob((e) => seen.push(e));
    stop();
    handler?.(event({ id: 77, sessionId: 1, kind: 'import', state: 'running' }));
    expect(useJobsStore.getState().imports[77]).toBeUndefined();
    expect(seen).toEqual([]);
    off();
  });

  it('startJobEvents は未オープン状態や sessionId 不一致の遅着イベントを全ストア・リスナーへ通さず破棄する', () => {
    useDownloadsStore.getState().resetForLibrary();
    const stop = startJobEvents();
    const handler = vi.mocked(onJobProgress).mock.calls.at(-1)?.[0];
    const seen: JobProgress[] = [];
    const off = onAnyJob((e) => seen.push(e));

    // 1. status !== 'open' のときは破棄
    useLibraryStore.setState({ status: 'none', info: null });
    handler?.(event({ id: 50, sessionId: 1, kind: 'import', state: 'running' }));
    handler?.(event({ id: 51, sessionId: 1, kind: 'thumbnail', state: 'running' }));
    expect(useJobsStore.getState().imports).toEqual({});
    expect(seen).toEqual([]);

    // 2. ライブラリ B（sessionId: 2）が開いているときにライブラリ A（sessionId: 1）のイベントが届いても破棄
    openLib(2);
    handler?.(event({ id: 52, sessionId: 1, kind: 'import', state: 'running' }));
    handler?.(event({ id: 53, sessionId: 1, kind: 'download', state: 'running' }));
    handler?.(event({ id: 54, sessionId: 1, kind: 'analyze', state: 'running' }));
    vi.advanceTimersByTime(1500);
    expect(useJobsStore.getState().imports[52]).toBeUndefined();
    expect(refreshAnalyzing).not.toHaveBeenCalled();
    expect(refreshThumbnails).not.toHaveBeenCalled();
    expect(seen).toEqual([]);

    // 3. 現在のセッション（sessionId: 2）のイベントは正常に反映される
    handler?.(event({ id: 55, sessionId: 2, kind: 'import', state: 'running', progress: 0.6 }));
    expect(useJobsStore.getState().imports[55]).toMatchObject({ state: 'running', progress: 0.6 });
    expect(seen.map((e) => e.id)).toEqual([55]);

    off();
    stop();
  });

  it('進行中の load() の間に届いたライブ done イベントを古い running スナップショットで上書きしない', async () => {
    let resolveList: (jobs: JobDto[]) => void = () => undefined;
    vi.mocked(listJobs).mockImplementationOnce(
      () => new Promise<JobDto[]>((resolve) => (resolveList = resolve)),
    );
    const loading = useJobsStore.getState().load();

    // listJobs 待機中に job 10 の完了イベントが届く
    useJobsStore
      .getState()
      .apply(event({ id: 10, kind: 'import', state: 'done', progress: 1, message: '完了' }));

    // listJobs が古い running 行（job 10）と未受信の paused 行（job 11）を返す
    resolveList([
      jobDto({ id: 10, kind: 'import', state: 'running', progress: 0.2, message: '古い状態' }),
      jobDto({ id: 11, kind: 'export', state: 'paused', progress: 0.5, message: '一時停止' }),
    ]);
    await loading;

    expect(useJobsStore.getState().imports[10]).toMatchObject({
      state: 'done',
      progress: 1,
      message: '完了',
    });
    expect(useJobsStore.getState().imports[11]).toMatchObject({
      kind: 'export',
      state: 'paused',
      progress: 0.5,
    });

    // すでに終了済み（done）のジョブに対して後続 load() が古い running 行を返しても巻き戻さない
    vi.mocked(listJobs).mockResolvedValueOnce([
      jobDto({ id: 10, kind: 'import', state: 'running', progress: 0.1 }),
    ]);
    await useJobsStore.getState().load();
    expect(useJobsStore.getState().imports[10]).toMatchObject({ state: 'done', progress: 1 });
  });
});
