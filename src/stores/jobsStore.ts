import { create } from 'zustand';

import { type EditPendingSaveDto, listPendingSaves } from '../ipc/edit';
import { listJobs, type JobProgress, onJobProgress, progressFromJob } from '../ipc/jobs';
import { useDownloadsStore } from './downloadsStore';
import { refreshAnalyzing, refreshThumbnails } from './itemCache';
import { onLibraryReset } from './libraryReset';
import { useLibraryStore } from './libraryStore';
import { useSidebarStore } from './sidebarStore';

/** 取り込み中に一覧を読み直す間隔・サムネイルのでき具合・解析の結果を反映する間隔（ms）。 */
const LIST_RELOAD_MS = 1000;
const THUMB_REFRESH_MS = 500;
const ANALYSIS_REFRESH_MS = 1000;
/**
 * 保存のジョブをカプセルに出すまでの時間（ms）。画像の保存のように一瞬で終わるものでカプセルがちらつかないように（一時停止中は
 * すぐ出す）。
 */
export const SAVE_CAPSULE_DELAY_MS = 1000;
/** カプセルに並べる保存のジョブの数（古い順。動くのは 1 本ずつで、終わると次が出る）。 */
const MAX_SAVE_CAPSULES = 3;

type Coalesced = (() => void) & { cancel: () => void };

/** 呼ばれてから `ms` のあいだに何度呼ばれても 1 回にまとめる。 */
function coalesce(ms: number, run: () => void): Coalesced {
  let timer: ReturnType<typeof setTimeout> | null = null;
  const schedule = (() => {
    if (timer === null) {
      timer = setTimeout(() => {
        timer = null;
        run();
      }, ms);
    }
  }) as Coalesced;
  schedule.cancel = () => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  };
  return schedule;
}

/** 一覧・件数を読み直す（取り込み・取得・撮影でアイテムが増えたとき。続けて呼ばれても 1 回）。 */
export const reloadList = coalesce(LIST_RELOAD_MS, () => {
  void useLibraryStore.getState().loadList();
  void useLibraryStore.getState().refresh();
  void useSidebarStore.getState().load();
});
const refreshThumbs = coalesce(THUMB_REFRESH_MS, () => refreshThumbnails());
const refreshAnalysis = coalesce(ANALYSIS_REFRESH_MS, () => refreshAnalyzing());

/** ジョブの進みに合わせて画面のデータを更新する（取り込み → 一覧、サムネイル・解析 → タイル）。 */
export function reactToJob(event: JobProgress): void {
  if (event.kind === 'import' && (event.state === 'running' || event.state === 'done')) {
    reloadList();
  } else if ((event.kind === 'download' || event.kind === 'capture') && event.state === 'done') {
    // 取得・撮影したものがライブラリに入った
    reloadList();
  } else if (event.kind === 'thumbnail') {
    refreshThumbs();
  } else if (event.kind === 'analyze') {
    // 透過・ドット絵・アニメ・ループのマーク（市松模様・最近傍・タイルのマーク）が届く
    refreshAnalysis();
  }
}

/**
 * 終わっていない保存のジョブ（`kind = 'edit'`。グリッドの下のカプセルと、前の保存のシートが読む。ADR-189）。
 * 終わったら表から消す（カプセルに完了の状態は出さない。通知はエディタの保存の流れ）。
 */
export interface SaveJob {
  id: number;
  itemId: number;
  /** 保存しているアイテムの表示名（行がなければ null）。 */
  itemTitle: string | null;
  mode: 'overwrite' | 'saveAs' | 'revert';
  /** 別名で保存の名前。 */
  newTitle: string | null;
  state: JobProgress['state'];
  progress: number | null;
  message: string | null;
  /** カプセルに出す（`SAVE_CAPSULE_DELAY_MS` 動いた・一時停止した）。 */
  shown: boolean;
}

/**
 * 保存のジョブのイベントのあとの進捗。一時停止のイベントは止めた時点の値を保つ（イベントの値は DB のもので、保存のジョブは進捗を DB
 * に書かないので、古い行だけが持つ古い値。一覧で知ったばかりで前の値がなければそれを使う）。再開（一時停止から待ちへ）は初めから
 * 書き直すので進捗も先頭から。
 */
export function nextSaveProgress(
  previous: { state: JobProgress['state']; progress: number | null },
  event: Pick<JobProgress, 'state' | 'progress'>,
): number | null {
  if (previous.state === 'paused' && event.state === 'queued') return null;
  if (event.state === 'paused') return previous.progress ?? event.progress;
  return event.progress ?? previous.progress;
}

/** カプセルに出す保存のジョブ（古い順）。 */
export function shownSaves(saves: Record<number, SaveJob>): SaveJob[] {
  return Object.values(saves)
    .filter((job) => job.shown)
    .sort((a, b) => a.id - b.id)
    .slice(0, MAX_SAVE_CAPSULES);
}

/** アイテムの終わっていない保存のジョブ（同じアイテムは同時に 1 つ）。 */
export function selectItemSave(saves: Record<number, SaveJob>, itemId: number): SaveJob | null {
  return Object.values(saves).find((job) => job.itemId === itemId) ?? null;
}

/** Rust の一覧の行を、表の形にする。 */
function saveFromDto(row: EditPendingSaveDto): Omit<SaveJob, 'shown'> {
  return {
    id: row.job,
    itemId: row.itemId,
    itemTitle: row.itemTitle,
    mode: row.mode.type,
    newTitle: row.mode.type === 'saveAs' ? row.mode.title : null,
    state: row.state,
    progress: row.progress,
    message: row.message,
  };
}

/** 読み込み・読み直しの世代（ライブラリを替えたあとに届いた前のライブラリの結果を捨てる）。 */
let loadEpoch = 0;
let savesEpoch = 0;
/** ジョブ ID ごとのライブイベント受信連番（進行中 load() が最新の完了イベントを古い DB 行で上書きしないため）。 */
let importEventSeq = 0;
const importEventSeqById = new Map<number, number>();
/** 保存カプセル表示遅延タイマー（ライブラリ切り替え・完了時に必ず解除する）。 */
const saveTimers = new Map<number, ReturnType<typeof setTimeout>>();

function clearSaveTimer(id: number): void {
  const timer = saveTimers.get(id);
  if (timer !== undefined) {
    clearTimeout(timer);
    saveTimers.delete(id);
  }
}

function clearAllSaveTimers(): void {
  for (const timer of saveTimers.values()) clearTimeout(timer);
  saveTimers.clear();
}

interface JobsState {
  /** 取り込み・書き出しのジョブの最新の状態（ID ごと）。 */
  imports: Record<number, JobProgress>;
  /** 画面から消したジョブ。 */
  dismissed: Record<number, true>;
  /** 終わっていない保存のジョブ（ID ごと）。 */
  saves: Record<number, SaveJob>;
  /** 終わったと分かった保存のジョブ（投入する応答・一覧の応答より先に終わりが届いても、動いていることにしない）。 */
  endedSaves: Record<number, true>;
  /** 進捗イベントを反映する。 */
  apply: (event: JobProgress) => void;
  /** 表示から消す。 */
  dismiss: (id: number) => void;
  /** 終わっていない取り込み・書き出しのジョブを読み込む（起動時に再開したもの）。 */
  load: () => Promise<void>;
  /** ライブラリを切り替えたときに、前のライブラリのジョブ・予約・進行中の読み込み結果を捨てる。 */
  resetForLibrary: () => void;
  /** 保存のジョブを表に載せる（投入した・一覧で知った。知っている・終わったジョブなら何もしない）。 */
  trackSave: (job: Omit<SaveJob, 'shown'>) => void;
  /**
   * 終わっていない保存のジョブを Rust に聞いて表に合わせる（エディタを開いたとき・開かずに止めたとき・Rust が Busy で拒否したとき）。
   * 要求する前から知っていて一覧にないジョブは終わった（イベントを取りこぼした）ものとして消す。知っているジョブの状態はイベントの
   * ほうが新しいので替えない。今のライブラリの一覧を読めたら真。
   */
  readSaves: () => Promise<boolean>;
  /** 表を捨てて読み直す（ライブラリを開いた・替えた。一時停止した保存はアプリを開き直しても残っている）。 */
  reloadSaves: () => Promise<boolean>;
}

export const useJobsStore = create<JobsState>((set, get) => ({
  imports: {},
  dismissed: {},
  saves: {},
  endedSaves: {},
  apply: (event) => {
    if (event.kind === 'edit') {
      if (event.state === 'done' || event.state === 'failed' || event.state === 'canceled') {
        clearSaveTimer(event.id);
      }
      set((state) => {
        const previous = state.saves[event.id];
        if (event.state === 'done' || event.state === 'failed' || event.state === 'canceled') {
          const saves = { ...state.saves };
          delete saves[event.id];
          return { saves, endedSaves: { ...state.endedSaves, [event.id]: true } };
        }
        if (!previous) return state;
        const restarted = previous.state === 'paused' && event.state === 'queued';
        const next: SaveJob = {
          ...previous,
          state: event.state,
          progress: nextSaveProgress(previous, event),
          message: restarted ? null : (event.message ?? previous.message),
          shown: previous.shown || event.state === 'paused',
        };
        return { saves: { ...state.saves, [event.id]: next } };
      });
      return;
    }
    // 進捗のカプセルに出すのは取り込みと書き出し（と、上の保存）
    if (event.kind !== 'import' && event.kind !== 'export') {
      return;
    }
    importEventSeqById.set(event.id, ++importEventSeq);
    set((state) => {
      const previous = state.imports[event.id];
      const next: JobProgress = {
        ...event,
        // 状態の変わり目のイベントは進捗を持たないことがあるので、前の値を引き継ぐ
        progress: event.progress ?? previous?.progress ?? null,
        message: event.message ?? previous?.message ?? null,
        resultJson: event.resultJson ?? previous?.resultJson ?? null,
      };
      return { imports: { ...state.imports, [event.id]: next } };
    });
  },
  dismiss: (id) => set((state) => ({ dismissed: { ...state.dismissed, [id]: true } })),
  load: async () => {
    const epoch = ++loadEpoch;
    const seenAtStart = new Map(importEventSeqById);
    try {
      const jobs = await listJobs({
        kinds: ['import', 'export'],
        states: ['queued', 'running', 'paused'],
      });
      if (epoch !== loadEpoch) return;
      set((state) => {
        let changed = false;
        const imports = { ...state.imports };
        for (const job of jobs) {
          // listJobs の待機中にライブイベントが届いたジョブ・既に終了済みのジョブは古い DB スナップショットで上書きしない（done → running の逆戻り防止）
          if (importEventSeqById.get(job.id) !== seenAtStart.get(job.id)) continue;
          const previous = imports[job.id];
          if (
            previous &&
            (previous.state === 'done' ||
              previous.state === 'failed' ||
              previous.state === 'canceled') &&
            job.state !== 'done' &&
            job.state !== 'failed' &&
            job.state !== 'canceled'
          ) {
            continue;
          }
          const ev = progressFromJob(job);
          imports[ev.id] = {
            ...ev,
            progress: ev.progress ?? previous?.progress ?? null,
            message: ev.message ?? previous?.message ?? null,
            resultJson: ev.resultJson ?? previous?.resultJson ?? null,
          };
          changed = true;
        }
        return changed ? { imports } : state;
      });
    } catch (error) {
      if (epoch !== loadEpoch) return;
      console.warn('ジョブを読めませんでした', error);
    }
  },
  resetForLibrary: () => {
    loadEpoch++;
    savesEpoch++;
    importEventSeqById.clear();
    clearAllSaveTimers();
    reloadList.cancel();
    refreshThumbs.cancel();
    refreshAnalysis.cancel();
    set({ imports: {}, dismissed: {}, saves: {}, endedSaves: {} });
  },
  trackSave: (job) => {
    const { saves, endedSaves } = get();
    if (saves[job.id] || endedSaves[job.id]) return;
    const shown = job.state === 'paused';
    set({ saves: { ...saves, [job.id]: { ...job, shown } } });
    if (shown) return;
    clearSaveTimer(job.id);
    const epoch = savesEpoch;
    const timer = setTimeout(() => {
      saveTimers.delete(job.id);
      if (epoch !== savesEpoch) return;
      set((state) => {
        const now = state.saves[job.id];
        return now && !now.shown
          ? { saves: { ...state.saves, [job.id]: { ...now, shown: true } } }
          : state;
      });
    }, SAVE_CAPSULE_DELAY_MS);
    saveTimers.set(job.id, timer);
  },
  readSaves: async () => {
    const epoch = savesEpoch;
    const known = Object.values(get().saves).map((job) => job.id);
    try {
      const list = await listPendingSaves();
      if (epoch !== savesEpoch) return false;
      const alive = new Set(list.map((row) => row.job));
      const gone = known.filter((id) => !alive.has(id));
      if (gone.length > 0) {
        for (const id of gone) clearSaveTimer(id);
        set((state) => {
          const saves = { ...state.saves };
          const endedSaves = { ...state.endedSaves };
          for (const id of gone) {
            delete saves[id];
            endedSaves[id] = true;
          }
          return { saves, endedSaves };
        });
      }
      for (const row of list) get().trackSave(saveFromDto(row));
      return true;
    } catch (error) {
      if (epoch !== savesEpoch) return false;
      console.warn('保存のジョブを読めませんでした', error);
      return false;
    }
  },
  reloadSaves: () => {
    savesEpoch++;
    clearAllSaveTimers();
    set({ saves: {}, endedSaves: {} });
    return get().readSaves();
  },
}));

// ライブラリ切り替え・切り替え失敗で前のライブラリが閉じた直後に、ジョブ状態と予約タイマーも即座に破棄する
onLibraryReset(() => {
  useJobsStore.getState().resetForLibrary();
});

/** 画面に出す取り込み・書き出しのジョブ（消していないもののうち新しいもの）。 */
export function selectCurrentImport(state: JobsState): JobProgress | null {
  const candidates = Object.values(state.imports)
    .filter((job) => !state.dismissed[job.id])
    .sort((a, b) => b.id - a.id);
  return candidates[0] ?? null;
}

/** 進捗イベントをほかの画面へ回す先（画像エディタの保存のジョブ。jobsStore から画面を読み込まないための関数）。 */
const jobListeners = new Set<(event: JobProgress) => void>();

/** 進捗イベントを受ける（戻り値で外す）。 */
export function onAnyJob(listener: (event: JobProgress) => void): () => void {
  jobListeners.add(listener);
  return () => {
    jobListeners.delete(listener);
  };
}

/** 進捗イベントの受け取りを始める。戻り値で止める。 */
export function startJobEvents(): () => void {
  let stop: (() => void) | null = null;
  let stopped = false;
  onJobProgress((event) => {
    if (stopped) return;
    // 前のライブラリセッションからの遅着イベントや未オープン時のイベントを破棄する
    const lib = useLibraryStore.getState();
    if (lib.status !== 'open' || lib.info?.sessionId !== event.sessionId) {
      return;
    }
    useJobsStore.getState().apply(event);
    useDownloadsStore.getState().apply(event);
    reactToJob(event);
    for (const listener of jobListeners) listener(event);
  })
    .then((unlisten) => {
      if (stopped) {
        unlisten();
      } else {
        stop = unlisten;
      }
    })
    .catch((error: unknown) => console.warn('進捗イベントを受け取れませんでした', error));
  return () => {
    stopped = true;
    stop?.();
  };
}
