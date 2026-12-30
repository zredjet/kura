import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { batchResult, type BatchResultDto } from '../../ipc/batch';
import { type JobDto, type JobProgress, listJobs } from '../../ipc/jobs';
import { notifyLibraryReset } from '../../stores/libraryReset';
import { useBatchJobsStore } from './batchJobsStore';

vi.mock('../../ipc/batch', () => ({
  batchResult: vi.fn(),
}));

vi.mock('../../ipc/jobs', async (original) => ({
  ...(await original<typeof import('../../ipc/jobs')>()),
  listJobs: vi.fn(async () => []),
}));

function batchDto(over: Partial<JobDto> = {}): JobDto {
  return {
    id: 1,
    kind: 'batch',
    state: 'running',
    progress: 0.2,
    message: '一括中',
    resultJson: null,
    errorCode: null,
    createdAt: 0,
    startedAt: 0,
    finishedAt: null,
    ...over,
  };
}

function batchEvent(over: Partial<JobProgress> = {}): JobProgress {
  return {
    id: 1,
    sessionId: 1,
    kind: 'batch',
    state: 'running',
    progress: 0.5,
    message: null,
    resultJson: null,
    ...over,
  };
}

const emptyResult: BatchResultDto = {
  job: 5,
  state: 'running',
  action: { type: 'overwrite' },
  recipe: 'R',
  mlInputs: [],
  preSteps: [],
  includeDrafts: false,
  total: 0,
  groups: [],
  created: [],
  undoneBy: [],
  undoAvailable: 0,
  warnings: [],
};

beforeEach(() => {
  vi.useFakeTimers();
  useBatchJobsStore.getState().clear();
  vi.mocked(batchResult).mockReset();
  vi.mocked(batchResult).mockResolvedValue(emptyResult);
  vi.mocked(listJobs).mockReset();
  vi.mocked(listJobs).mockResolvedValue([]);
});

afterEach(() => {
  vi.useRealTimers();
});

describe('batchJobsStore ライブラリ切替・スナップショット整合性', () => {
  it('notifyLibraryReset は保留中の 1 秒タイマーと一括ジョブを即座に破棄し、遅着エラー警告も出さない', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    let rejectFirst: (err: Error) => void = () => undefined;
    vi.mocked(batchResult).mockImplementationOnce(
      () => new Promise<BatchResultDto>((_resolve, reject) => (rejectFirst = reject)),
    );

    // 初回 apply は即時 readResult、2 回目の進捗更新は 1 秒タイマーを予約する
    useBatchJobsStore.getState().apply(batchEvent({ id: 5, state: 'running', progress: 0.2 }));
    useBatchJobsStore.getState().apply(batchEvent({ id: 5, state: 'running', progress: 0.4 }));
    expect(batchResult).toHaveBeenCalledTimes(1);

    // ライブラリ切替・失敗時のリセット通知
    notifyLibraryReset();
    expect(useBatchJobsStore.getState().jobs).toEqual({});

    // 予約されていた 1 秒タイマーは解除されており、追加呼び出しされない
    await vi.advanceTimersByTimeAsync(2000);
    expect(batchResult).toHaveBeenCalledTimes(1);

    // 前の世代の batchResult が reject しても警告を出さない
    rejectFirst(new Error('closed'));
    await Promise.resolve();
    expect(warn).not.toHaveBeenCalled();
    warn.mockRestore();
  });

  it('進行中の load() の間に届いたライブ done イベントを古い running スナップショットで上書きしない', async () => {
    let resolveList: (jobs: JobDto[]) => void = () => undefined;
    vi.mocked(listJobs).mockImplementationOnce(
      () => new Promise<JobDto[]>((resolve) => (resolveList = resolve)),
    );
    const loading = useBatchJobsStore.getState().load();

    // listJobs 待機中に job 10 の完了イベントが届く
    useBatchJobsStore
      .getState()
      .apply(batchEvent({ id: 10, state: 'done', progress: 1, message: '完了' }));

    // listJobs が古い running 行と未受信の job 11 を返す
    resolveList([
      batchDto({ id: 10, state: 'running', progress: 0.3 }),
      batchDto({ id: 11, state: 'paused', progress: 0.5 }),
    ]);
    await loading;

    expect(useBatchJobsStore.getState().jobs[10]).toMatchObject({
      state: 'done',
      progress: 1,
      message: '完了',
    });
    expect(useBatchJobsStore.getState().jobs[11]).toMatchObject({
      state: 'paused',
      progress: 0.5,
    });
  });

  it('同一セッション内で重複した load() のうち古い応答は破棄され、新しい応答を上書きしない', async () => {
    let resolveFirst: (jobs: JobDto[]) => void = () => undefined;
    let resolveSecond: (jobs: JobDto[]) => void = () => undefined;
    vi.mocked(listJobs)
      .mockImplementationOnce(() => new Promise((resolve) => (resolveFirst = resolve)))
      .mockImplementationOnce(() => new Promise((resolve) => (resolveSecond = resolve)));

    const first = useBatchJobsStore.getState().load();
    const second = useBatchJobsStore.getState().load();

    resolveSecond([batchDto({ id: 20, state: 'paused', progress: 0.8 })]);
    await second;
    resolveFirst([batchDto({ id: 20, state: 'running', progress: 0.1 })]);
    await first;

    expect(useBatchJobsStore.getState().jobs[20]).toMatchObject({
      state: 'paused',
      progress: 0.8,
    });
  });
});
