import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { type DownloadJobDto, listDownloads } from '../ipc/downloads';
import type { JobProgress } from '../ipc/jobs';
import { countJobs, filterJobs, mergeEvent, useDownloadsStore } from './downloadsStore';

vi.mock('../ipc/downloads', async (original) => ({
  ...(await original<typeof import('../ipc/downloads')>()),
  listDownloads: vi.fn(async () => []),
}));

function job(
  id: number,
  state: DownloadJobDto['state'],
  finishedAt: number | null = null,
): DownloadJobDto {
  return {
    id,
    state,
    progress: null,
    message: null,
    errorCode: null,
    url: `https://example.org/${id}`,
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
    finishedAt,
  };
}

function event(id: number, patch: Partial<JobProgress>): JobProgress {
  return {
    id,
    sessionId: 1,
    kind: 'download',
    state: 'running',
    progress: null,
    message: null,
    resultJson: null,
    ...patch,
  };
}

beforeEach(() => {
  useDownloadsStore.getState().resetForLibrary();
  vi.mocked(listDownloads).mockReset();
  vi.mocked(listDownloads).mockResolvedValue([]);
});

describe('useDownloadsStore.apply', () => {
  it('follows download and capture jobs but not others', () => {
    useDownloadsStore.setState({
      jobs: [job(1, 'running'), { ...job(2, 'running'), kind: 'capture' }],
    });
    const apply = useDownloadsStore.getState().apply;
    apply(event(2, { kind: 'capture', progress: 0.5 }));
    apply(event(1, { kind: 'import', progress: 0.9 }));
    const [a, b] = useDownloadsStore.getState().jobs;
    expect([a?.progress, b?.progress]).toEqual([null, 0.5]);
  });
});

describe('mergeEvent', () => {
  it('keeps values the event does not carry', () => {
    const a = mergeEvent(job(1, 'queued'), event(1, { progress: 0.4, message: '4 / 10 枚' }));
    expect([a.state, a.progress, a.message]).toEqual(['running', 0.4, '4 / 10 枚']);
    const b = mergeEvent(a, event(1, { resultJson: '{"title":"作品","added":2,"itemIds":[5,6]}' }));
    expect([b.progress, b.message, b.title, b.added, b.itemIds]).toEqual([
      0.4,
      '4 / 10 枚',
      '作品',
      2,
      [5, 6],
    ]);
    const c = mergeEvent(b, event(1, { state: 'done', resultJson: 'not json' }));
    expect([c.state, c.title]).toEqual(['done', '作品']);
  });
});

describe('filterJobs and countJobs', () => {
  const now = new Date(2026, 9, 11, 15, 0);
  const today = new Date(2026, 9, 11, 9, 0).getTime();
  const yesterday = new Date(2026, 9, 10, 23, 0).getTime();
  const jobs = [
    job(1, 'running'),
    job(2, 'queued'),
    job(3, 'paused'),
    job(4, 'done', today),
    job(5, 'done', yesterday),
    job(6, 'failed'),
    job(7, 'canceled'),
  ];

  it('filters by tab', () => {
    const ids = (tab: Parameters<typeof filterJobs>[1]) => filterJobs(jobs, tab).map((j) => j.id);
    expect(ids('all')).toEqual([1, 2, 3, 4, 5, 6, 7]);
    expect(ids('active')).toEqual([1, 2, 3]);
    expect(ids('done')).toEqual([4, 5]);
    expect(ids('failed')).toEqual([6, 7]);
  });

  it('counts the header numbers', () => {
    expect(countJobs(jobs, now)).toEqual({ active: 1, queued: 2, doneToday: 1, failed: 1 });
  });
});

describe('useDownloadsStore.resetForLibrary と世代ガード', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('resetForLibrary は一覧・loaded を初期化し、待機中の遅延読み直しタイマーを解除する', () => {
    useDownloadsStore.setState({ jobs: [job(1, 'running')], loaded: true });
    // 未知のジョブイベントで 250ms 後の reloadTimer を予約させる
    useDownloadsStore.getState().apply(event(99, { state: 'queued' }));

    useDownloadsStore.getState().resetForLibrary();
    expect(useDownloadsStore.getState()).toMatchObject({ jobs: [], loaded: false });

    vi.advanceTimersByTime(500);
    expect(listDownloads).not.toHaveBeenCalled();
  });

  it('ライブラリ A の遅い load() が resetForLibrary() やライブラリ B の load() の後に返っても破棄される', async () => {
    let resolveA: (jobs: DownloadJobDto[]) => void = () => undefined;
    vi.mocked(listDownloads).mockImplementationOnce(
      () => new Promise<DownloadJobDto[]>((resolve) => (resolveA = resolve)),
    );
    const loadingA = useDownloadsStore.getState().load();

    // ライブラリ B へ切り替え、B の load() を先に完了させる
    useDownloadsStore.getState().resetForLibrary();
    vi.mocked(listDownloads).mockResolvedValueOnce([job(20, 'done')]);
    await useDownloadsStore.getState().load();
    expect(useDownloadsStore.getState()).toMatchObject({
      jobs: [expect.objectContaining({ id: 20 })],
      loaded: true,
    });

    // 遅れて届いたライブラリ A の応答は破棄され、B の一覧を上書きしない
    resolveA([job(10, 'running')]);
    await loadingA;
    expect(useDownloadsStore.getState().jobs.map((j) => j.id)).toEqual([20]);
    expect(useDownloadsStore.getState().loaded).toBe(true);

    // 切り替え後にまだ load() を呼んでいない状態でも、古い応答は破棄され loaded も false のまま
    let resolveB2: (jobs: DownloadJobDto[]) => void = () => undefined;
    vi.mocked(listDownloads).mockImplementationOnce(
      () => new Promise<DownloadJobDto[]>((resolve) => (resolveB2 = resolve)),
    );
    const loadingB2 = useDownloadsStore.getState().load();
    useDownloadsStore.getState().resetForLibrary();
    resolveB2([job(30, 'queued')]);
    await loadingB2;
    expect(useDownloadsStore.getState()).toMatchObject({ jobs: [], loaded: false });
  });

  it('同一ライブラリ内では明示的な load() が挟まっても予約済みの遅延読み直しは失われない', async () => {
    useDownloadsStore.setState({ jobs: [job(1, 'running')], loaded: true });
    // 状態変化イベントで 250ms 後の reloadTimer を予約
    useDownloadsStore.getState().apply(event(1, { state: 'done' }));
    // タイマー発火前に明示的な load() が完了
    vi.mocked(listDownloads).mockResolvedValueOnce([job(1, 'done')]);
    await useDownloadsStore.getState().load();
    expect(listDownloads).toHaveBeenCalledTimes(1);

    // タイマー発火時にも同一ライブラリなので予定通り読み直す
    vi.mocked(listDownloads).mockResolvedValueOnce([job(1, 'done'), job(2, 'queued')]);
    await vi.advanceTimersByTimeAsync(250);
    expect(listDownloads).toHaveBeenCalledTimes(2);
    expect(useDownloadsStore.getState().jobs.map((j) => j.id)).toEqual([1, 2]);
  });

  it('250ms ごとの連続イベントが来ても進行中の listDownloads() を飢餓させず反映し、終了後に 1 回だけ追従再読込する', async () => {
    let resolveFirst: (jobs: DownloadJobDto[]) => void = () => undefined;
    let resolveSecond: (jobs: DownloadJobDto[]) => void = () => undefined;
    vi.mocked(listDownloads)
      .mockImplementationOnce(() => new Promise((resolve) => (resolveFirst = resolve)))
      .mockImplementationOnce(() => new Promise((resolve) => (resolveSecond = resolve)));

    const loading = useDownloadsStore.getState().load();
    // 1 回目の listDownloads が遅いあいだに未知ジョブ（99, 100）のイベントが何度も届き 250ms タイマーが繰り返し発火する
    useDownloadsStore.getState().apply(event(99, { state: 'queued' }));
    await vi.advanceTimersByTimeAsync(250);
    useDownloadsStore.getState().apply(event(100, { state: 'queued' }));
    await vi.advanceTimersByTimeAsync(250);
    // 同時多重発行は起きず 1 本目の完了を待つ
    expect(listDownloads).toHaveBeenCalledTimes(1);

    // 1 本目が返ると呼び出し元の Promise も飢餓せず即座に解決し、追従の 2 本目が 1 回だけ走る
    resolveFirst([job(10, 'running')]);
    await loading;
    expect(useDownloadsStore.getState()).toMatchObject({
      jobs: [expect.objectContaining({ id: 10, state: 'running' })],
      loaded: true,
    });
    expect(listDownloads).toHaveBeenCalledTimes(2);

    resolveSecond([job(100, 'queued'), job(99, 'queued'), job(10, 'running')]);
    await Promise.resolve();
    await Promise.resolve();
    expect(useDownloadsStore.getState().jobs.map((j) => j.id)).toEqual([100, 99, 10]);
  });

  it('失敗した load() 中に pendingReload が立っていても無限スピンせず 1 回で止まる', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    let rejectFirst: (err: Error) => void = () => undefined;
    vi.mocked(listDownloads).mockImplementationOnce(
      () => new Promise((_resolve, reject) => (rejectFirst = reject)),
    );
    const loading = useDownloadsStore.getState().load();
    void useDownloadsStore.getState().load();
    rejectFirst(new Error('失敗'));
    await loading;
    expect(listDownloads).toHaveBeenCalledTimes(1);
    warn.mockRestore();
  });

  it('後続の load() が失敗しても先に成功した一覧・loaded を壊さない', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    vi.mocked(listDownloads).mockResolvedValueOnce([job(1, 'done')]);
    await useDownloadsStore.getState().load();
    expect(useDownloadsStore.getState().jobs.map((j) => j.id)).toEqual([1]);

    vi.mocked(listDownloads).mockRejectedValueOnce(new Error('一時失敗'));
    await useDownloadsStore.getState().load();
    expect(useDownloadsStore.getState()).toMatchObject({
      jobs: [expect.objectContaining({ id: 1, state: 'done' })],
      loaded: true,
    });
    warn.mockRestore();
  });

  it('進行中の load() の間に届いたライブ done イベントや既存終了状態を古い running 行で巻き戻さない', async () => {
    let resolveList: (jobs: DownloadJobDto[]) => void = () => undefined;
    vi.mocked(listDownloads).mockImplementationOnce(
      () => new Promise((resolve) => (resolveList = resolve)),
    );
    useDownloadsStore.setState({ jobs: [job(2, 'done')], loaded: true });
    const loading = useDownloadsStore.getState().load();

    // listDownloads 待機中に job 1 の進捗→完了イベント（＋遅着 running）が届く
    useDownloadsStore.getState().apply(event(1, { state: 'running', progress: 0.8 }));
    useDownloadsStore
      .getState()
      .apply(event(1, { state: 'done', progress: null, resultJson: '{"title":"完了タイトル"}' }));
    useDownloadsStore.getState().apply(event(1, { state: 'running', progress: 0.9 }));

    // listDownloads が古い running 行を返しても終了済み状態（done）を巻き戻さない
    resolveList([job(1, 'running'), job(2, 'running')]);
    await loading;
    expect(useDownloadsStore.getState().jobs[0]).toMatchObject({
      id: 1,
      state: 'done',
      progress: 0.8,
      title: '完了タイトル',
    });
    expect(useDownloadsStore.getState().jobs[1]).toMatchObject({ id: 2, state: 'done' });
  });
});
