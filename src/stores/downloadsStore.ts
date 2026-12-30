import { create } from 'zustand';

import { type DownloadJobDto, listDownloads } from '../ipc/downloads';
import type { JobProgress } from '../ipc/jobs';
import { onLibraryReset } from './libraryReset';

/** 一覧のタブ（Downloads.dc.html）。 */
export type DownloadTab = 'all' | 'active' | 'done' | 'failed';

/** 動いている・待っている状態。 */
const ACTIVE = new Set(['running', 'queued', 'paused']);
/** 終了済みの状態（古いスナップショットや遅着の実行中イベントで巻き戻さない）。 */
const TERMINAL = new Set<JobProgress['state']>(['done', 'failed', 'canceled']);

/** ジョブの結果（kura-core の DownloadResult。camelCase）。 */
interface DownloadResultJson {
  title?: string | null;
  files?: number;
  added?: number;
  duplicates?: number;
  skipped?: number;
  tags?: number;
  itemIds?: number[];
  unitIds?: number[];
}

/** 進捗イベントを一覧の 1 件に重ねる（来なかった値は前のまま）。 */
export function mergeEvent(job: DownloadJobDto, event: JobProgress): DownloadJobDto {
  let result: DownloadResultJson = {};
  if (event.resultJson) {
    try {
      result = JSON.parse(event.resultJson) as DownloadResultJson;
    } catch {
      result = {};
    }
  }
  return {
    ...job,
    state: event.state,
    progress: event.progress ?? job.progress,
    message: event.message ?? job.message,
    title: result.title ?? job.title,
    files: result.files ?? job.files,
    added: result.added ?? job.added,
    duplicates: result.duplicates ?? job.duplicates,
    skipped: result.skipped ?? job.skipped,
    tags: result.tags ?? job.tags,
    itemIds: result.itemIds ?? job.itemIds,
    unitIds: result.unitIds ?? job.unitIds,
  };
}

/** タブに当てはまるものだけ。 */
export function filterJobs(jobs: readonly DownloadJobDto[], tab: DownloadTab): DownloadJobDto[] {
  switch (tab) {
    case 'all':
      return [...jobs];
    case 'active':
      return jobs.filter((j) => ACTIVE.has(j.state));
    case 'done':
      return jobs.filter((j) => j.state === 'done');
    case 'failed':
      return jobs.filter((j) => j.state === 'failed' || j.state === 'canceled');
  }
}

/** 見出しの数（進行中・待機・今日の完了・失敗）。今日は端末の時刻で 0 時から。 */
export function countJobs(
  jobs: readonly DownloadJobDto[],
  now: Date,
): { active: number; queued: number; doneToday: number; failed: number } {
  const midnight = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
  let active = 0;
  let queued = 0;
  let doneToday = 0;
  let failed = 0;
  for (const job of jobs) {
    if (job.state === 'running') {
      active += 1;
    } else if (job.state === 'queued' || job.state === 'paused') {
      queued += 1;
    } else if (job.state === 'done' && (job.finishedAt ?? 0) >= midnight) {
      doneToday += 1;
    } else if (job.state === 'failed') {
      failed += 1;
    }
  }
  return { active, queued, doneToday, failed };
}

interface DownloadsState {
  /** 新しい順。 */
  jobs: DownloadJobDto[];
  loaded: boolean;
  load: () => Promise<void>;
  /** 進捗イベントを反映する（知らないジョブ・状態の変わり目は読み直す）。 */
  apply: (event: JobProgress) => void;
  /** ライブラリを切り替えたときに、前のライブラリの一覧・読み直し予定・進行中の読み込み結果を捨てる。 */
  resetForLibrary: () => void;
}

let reloadTimer: ReturnType<typeof setTimeout> | null = null;
/** ライブラリ切り替えの世代（前のライブラリの遅延読み直し・応答を捨てる）。 */
let libraryEpoch = 0;
/** 現在の世代で進行中の listDownloads()（同時多重発行による飢餓を防ぐ）。 */
let inFlightLoad: Promise<void> | null = null;
/** 進行中の load() の間に再度 load() が求められた（完了後にもう 1 回だけ読む）。 */
let pendingReload = false;
/** 進行中の load() の間に届いたライブイベント（スナップショット反映時に上書き巻き戻しを防ぐ）。 */
let liveEventSeq = 0;
const recentLiveEvents: Array<{ seq: number; event: JobProgress }> = [];

/** `startSeq` より後に届いたライブイベントを取得済み一覧へ重ねる（終了済み状態から実行中への巻き戻しは防ぐ）。 */
function reconcileWithLiveEvents(
  jobs: readonly DownloadJobDto[],
  currentJobs: readonly DownloadJobDto[],
  startSeq: number,
): DownloadJobDto[] {
  const currentById = new Map<number, DownloadJobDto>(currentJobs.map((j) => [j.id, j]));
  const newer = recentLiveEvents.filter((entry) => entry.seq > startSeq);
  const byId = new Map<number, JobProgress[]>();
  for (const { event } of newer) {
    const list = byId.get(event.id);
    if (list) list.push(event);
    else byId.set(event.id, [event]);
  }
  return jobs.map((dto) => {
    const current = currentById.get(dto.id);
    let merged = current && TERMINAL.has(current.state) && !TERMINAL.has(dto.state) ? current : dto;
    const events = byId.get(dto.id);
    if (!events) return merged;
    for (const ev of events) {
      if (TERMINAL.has(merged.state) && !TERMINAL.has(ev.state)) {
        continue;
      }
      merged = mergeEvent(merged, ev);
    }
    return merged;
  });
}

/** 少し待ってから読み直す（続けて来たイベントは 1 回にまとめる）。 */
function scheduleReload(): void {
  if (reloadTimer !== null) {
    return;
  }
  const epoch = libraryEpoch;
  reloadTimer = setTimeout(() => {
    reloadTimer = null;
    if (epoch !== libraryEpoch) {
      return;
    }
    void useDownloadsStore.getState().load();
  }, 250);
}

export const useDownloadsStore = create<DownloadsState>((set, get) => ({
  jobs: [],
  loaded: false,
  load: () => {
    if (inFlightLoad) {
      pendingReload = true;
      return inFlightLoad;
    }
    const mine = libraryEpoch;
    const startSeq = liveEventSeq;
    let succeeded = false;
    const task = (async () => {
      try {
        const jobs = await listDownloads();
        if (mine !== libraryEpoch) {
          return;
        }
        succeeded = true;
        set({ jobs: reconcileWithLiveEvents(jobs, get().jobs, startSeq), loaded: true });
      } catch (error) {
        if (mine !== libraryEpoch) {
          return;
        }
        console.warn('ダウンロードの一覧を読めませんでした', error);
      } finally {
        if (mine === libraryEpoch) {
          inFlightLoad = null;
          recentLiveEvents.length = 0;
          const shouldFollowUp = pendingReload && succeeded;
          pendingReload = false;
          if (shouldFollowUp) {
            void get().load();
          }
        }
      }
    })();
    inFlightLoad = task;
    return task;
  },
  apply: (event) => {
    // ダウンロードとキャプチャの一覧（docs/design.md §3.1）
    if (event.kind !== 'download' && event.kind !== 'capture') {
      return;
    }
    if (inFlightLoad !== null) {
      recentLiveEvents.push({ seq: ++liveEventSeq, event });
    }
    const jobs = get().jobs;
    const index = jobs.findIndex((j) => j.id === event.id);
    const current = jobs[index];
    if (!current) {
      scheduleReload();
      return;
    }
    const next = [...jobs];
    next[index] = mergeEvent(current, event);
    set({ jobs: next });
    // 終わったとき（エラーの内容・終わった時刻）と待ち行列の並びが変わったときは読み直す
    if (current.state !== event.state && event.state !== 'running') {
      scheduleReload();
    }
  },
  resetForLibrary: () => {
    libraryEpoch += 1;
    inFlightLoad = null;
    pendingReload = false;
    recentLiveEvents.length = 0;
    if (reloadTimer !== null) {
      clearTimeout(reloadTimer);
      reloadTimer = null;
    }
    set({ jobs: [], loaded: false });
  },
}));

// ライブラリ切り替え・切り替え失敗で前のライブラリが閉じた直後に、ダウンロード状態と予約タイマーも即座に破棄する
onLibraryReset(() => {
  useDownloadsStore.getState().resetForLibrary();
});

/** サイドバーに出す数（取得中と待機中）。 */
export function selectActiveCount(state: DownloadsState): number {
  return state.jobs.filter((j) => ACTIVE.has(j.state)).length;
}
