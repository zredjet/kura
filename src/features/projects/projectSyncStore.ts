import { create } from 'zustand';
import { jaApp as jaA } from '../../i18n/ja/app';
import { projectSync } from '../../i18n/ja/workflows/projects';
import { cancelJob, type JobProgress, resumeJob } from '../../ipc/jobs';
import {
  projectSyncAdopt,
  projectSyncApply,
  projectSyncLastResult,
  projectSyncStatus,
  projectSyncUnlink,
  projectUnusedCancel,
  projectUnusedScan,
  type ProjectSyncApplySummaryDto,
  type ProjectSyncApplyTargetDto,
  type ProjectSyncStatusDto,
  type ProjectUnusedReportDto,
} from '../../ipc/projects';
import { formatCount } from '../../lib/format';
import { onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';

export type ProjectSyncTab = 'sync' | 'unused';

/** 1 回の再同期 IPC で送信できる上限件数（`kura_core::project::sync_apply::MAX_SYNC_APPLY_TARGETS` と一致）。 */
export const MAX_SYNC_TARGETS = 4096;

export interface SyncJobProgressState {
  progress: number | null;
  message: string | null;
}

interface ActiveProjectSyncJob {
  jobId: number;
  sessionSeq: number;
  sessionId: number | null;
  state: 'queued' | 'running' | 'paused';
  progress: SyncJobProgressState;
}

interface ProjectSyncState {
  projectId: number | null;
  tab: ProjectSyncTab;
  syncStatus: ProjectSyncStatusDto | null;
  syncLoading: boolean;
  syncError: string | null;
  activeSyncJobId: number | null;
  syncApplying: boolean;
  syncPaused: boolean;
  syncJobProgress: SyncJobProgressState | null;
  lastSyncSummary: ProjectSyncApplySummaryDto | null;
  unusedReport: ProjectUnusedReportDto | null;
  unusedLoading: boolean;
  unusedError: string | null;
  busyPath: string | null;
  open: (projectId: number, tab?: ProjectSyncTab) => void;
  close: () => void;
  setTab: (tab: ProjectSyncTab) => void;
  refreshSyncStatus: () => Promise<void>;
  adopt: (relPath: string, itemId: number) => Promise<boolean>;
  unlink: (relPath: string) => Promise<boolean>;
  applySync: (targets: ProjectSyncApplyTargetDto[]) => Promise<boolean>;
  resumeSyncJob: () => Promise<void>;
  cancelSyncJob: () => Promise<void>;
  handleProjectJobEvent: (event: JobProgress) => void;
  dismissSyncSummary: () => void;
  runUnusedScan: () => Promise<void>;
  reset: () => void;
}

/** ライブラリリセット世代（`reset()` / `onLibraryReset()` でのみ増加し、シート閉鎖では増やさない）。 */
let libraryResetEpoch = 0;
/** 読み取り確認用シーケンス（変更操作用と分離し、互いの競合・ボタン固着を防ぐ）。 */
let syncReqSeq = 0;
/** 変更操作（adopt / unlink / applySync）の直列化シーケンスと実行中トークン。 */
let mutationSeq = 0;
let activeMutationToken: number | null = null;
/** 再同期ジョブ結果取得・再接続用シーケンス。 */
let syncResultSeq = 0;
/** セッション単位の進行中 SyncApply ジョブ記憶（シート開閉を跨いで再接続し、onLibraryReset で破棄する）。 */
const activeSyncJobsByProject = new Map<number, ActiveProjectSyncJob>();
/** IPC 応答より先に届いた高速完了ジョブイベントの有界バッファ（レース解消用）。 */
const MAX_BUFFERED_EVENTS = 32;
const completedJobEvents = new Map<number, JobProgress>();
/** オンデマンド未使用素材スキャン用シーケンスおよび実行中スコープ（sessionId + scanToken）。 */
let unusedReqSeq = 0;
let activeUnusedSessionId: number | null = null;
let activeUnusedToken: number | null = null;

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function captureSession(): { sessionSeq: number; sessionId: number | null } {
  const { sessionSeq, info } = useLibraryStore.getState();
  return { sessionSeq, sessionId: info?.sessionId ?? null };
}

function isSameSession(expectedSeq: number, expectedSessionId: number | null): boolean {
  const { sessionSeq, info } = useLibraryStore.getState();
  return sessionSeq === expectedSeq && (info?.sessionId ?? null) === expectedSessionId;
}

function cancelRunningUnusedScan(wasLoading: boolean): void {
  const sessionId = activeUnusedSessionId;
  const token = activeUnusedToken;
  activeUnusedSessionId = null;
  activeUnusedToken = null;
  if (wasLoading && token !== null) {
    void projectUnusedCancel(sessionId, token).catch(() => undefined);
  }
}

function isTerminalState(state: JobProgress['state']): boolean {
  return state === 'done' || state === 'failed' || state === 'canceled';
}

function bufferCompletedEvent(event: JobProgress): void {
  if (completedJobEvents.size >= MAX_BUFFERED_EVENTS) {
    const oldest = completedJobEvents.keys().next().value;
    if (oldest !== undefined) {
      completedJobEvents.delete(oldest);
    }
  }
  completedJobEvents.set(event.id, event);
}

function findTrackedJobByJobId(jobId: number): [number, ActiveProjectSyncJob] | null {
  for (const [pid, entry] of activeSyncJobsByProject) {
    if (entry.jobId === jobId) {
      return [pid, entry];
    }
  }
  return null;
}

/** 再同期結果サマリーの簡潔な内訳テキストを組み立てる。 */
export function formatSyncSummaryBreakdown(summary: ProjectSyncApplySummaryDto): string {
  const t = projectSync;
  const parts: string[] = [t.resyncResultApplied(formatCount(summary.applied))];
  if (summary.alreadyUpToDate > 0) {
    parts.push(t.resyncResultUpToDate(formatCount(summary.alreadyUpToDate)));
  }
  if (summary.skippedConflict > 0) {
    parts.push(t.resyncResultSkippedConflict(formatCount(summary.skippedConflict)));
  }
  if (summary.skippedMissing > 0) {
    parts.push(t.resyncResultSkippedMissing(formatCount(summary.skippedMissing)));
  }
  if (summary.skippedUnowned > 0) {
    parts.push(t.resyncResultSkippedUnowned(formatCount(summary.skippedUnowned)));
  }
  if (summary.skippedOriginalSource > 0) {
    parts.push(t.resyncResultSkippedOriginalSource(formatCount(summary.skippedOriginalSource)));
  }
  if (summary.failed > 0) {
    parts.push(t.resyncResultFailed(formatCount(summary.failed)));
  }
  return parts.join(' · ');
}

function resetViewTrackingState(): void {
  syncReqSeq += 1;
  mutationSeq += 1;
  activeMutationToken = null;
  syncResultSeq += 1;
  unusedReqSeq += 1;
}

function resetAllTrackingState(): void {
  libraryResetEpoch += 1;
  resetViewTrackingState();
  activeSyncJobsByProject.clear();
  completedJobEvents.clear();
}

/** プロジェクト同期状況・未使用素材シートの状態（M31a/M31b。全非同期応答を sessionId / sessionSeq / 系統別 reqSeq で防護）。 */
export const useProjectSyncStore = create<ProjectSyncState>((set, get) => {
  const finalizeSyncJob = async (
    projectId: number,
    jobId: number,
    eventState: JobProgress['state'],
    eventMessage: string | null,
    sessionSeq: number,
    sessionId: number | null,
  ) => {
    const req = ++syncResultSeq;
    let summary: ProjectSyncApplySummaryDto | null;
    try {
      summary = await projectSyncLastResult(projectId, jobId, sessionId);
    } catch {
      summary = null;
    }
    if (
      !isSameSession(sessionSeq, sessionId) ||
      get().projectId !== projectId ||
      syncResultSeq !== req
    ) {
      return;
    }
    if (summary !== null) {
      set({ lastSyncSummary: summary });
    }
    const t = projectSync;
    if (eventState === 'canceled') {
      notify(t.resyncCanceledToast);
    } else if (eventState === 'failed') {
      notify(t.resyncFailedToast(summary?.message ?? eventMessage ?? t.unknownError));
    } else if (summary !== null) {
      notify(t.resyncDoneToast(formatSyncSummaryBreakdown(summary)));
    } else if (eventMessage) {
      notify(eventMessage);
    }
    await get().refreshSyncStatus();
  };

  const reconcileTrackedJobOnOpen = async (projectId: number, entry: ActiveProjectSyncJob) => {
    const req = ++syncResultSeq;
    let summary: ProjectSyncApplySummaryDto | null;
    try {
      summary = await projectSyncLastResult(projectId, entry.jobId, entry.sessionId);
    } catch {
      return;
    }
    if (
      !isSameSession(entry.sessionSeq, entry.sessionId) ||
      get().projectId !== projectId ||
      syncResultSeq !== req
    ) {
      return;
    }
    if (summary === null) {
      // ジョブが DB 上で消滅（NotFound / 別プロジェクト等）していれば追跡を解除して操作ロックから復帰する
      if (activeSyncJobsByProject.get(projectId)?.jobId === entry.jobId) {
        activeSyncJobsByProject.delete(projectId);
      }
      if (get().activeSyncJobId === entry.jobId) {
        activeMutationToken = null;
        set({
          activeSyncJobId: null,
          syncApplying: false,
          syncPaused: false,
          syncJobProgress: null,
        });
      }
      await get().refreshSyncStatus();
      return;
    }
    if (isTerminalState(summary.state)) {
      if (activeSyncJobsByProject.get(projectId)?.jobId === entry.jobId) {
        activeSyncJobsByProject.delete(projectId);
      }
      set({
        activeSyncJobId: null,
        syncApplying: false,
        syncPaused: false,
        syncJobProgress: null,
        lastSyncSummary: summary,
      });
      const t = projectSync;
      if (summary.state === 'canceled') {
        notify(t.resyncCanceledToast);
      } else if (summary.state === 'failed') {
        notify(t.resyncFailedToast(summary.message ?? t.unknownError));
      } else {
        notify(t.resyncDoneToast(formatSyncSummaryBreakdown(summary)));
      }
      await get().refreshSyncStatus();
      return;
    }
    if (summary.state === 'paused') {
      entry.state = 'paused';
      entry.progress = {
        progress: entry.progress.progress,
        message: summary.message ?? projectSync.resyncPaused,
      };
      set({
        syncPaused: true,
        syncJobProgress: entry.progress,
      });
    } else if (summary.state === 'running' || summary.state === 'queued') {
      entry.state = summary.state;
      if (summary.message) {
        entry.progress = {
          progress: entry.progress.progress,
          message: summary.message,
        };
      }
      set({
        syncPaused: false,
        syncJobProgress: entry.progress,
      });
    }
  };

  return {
    projectId: null,
    tab: 'sync',
    syncStatus: null,
    syncLoading: false,
    syncError: null,
    activeSyncJobId: null,
    syncApplying: false,
    syncPaused: false,
    syncJobProgress: null,
    lastSyncSummary: null,
    unusedReport: null,
    unusedLoading: false,
    unusedError: null,
    busyPath: null,
    open: (projectId, tab = 'sync') => {
      const prev = get();
      const { sessionSeq, sessionId } = captureSession();
      const tracked = activeSyncJobsByProject.get(projectId);
      const validTracked =
        tracked && tracked.sessionSeq === sessionSeq && tracked.sessionId === sessionId
          ? tracked
          : undefined;
      if (tracked && !validTracked) {
        activeSyncJobsByProject.delete(projectId);
      }

      if (prev.projectId !== projectId) {
        const wasUnusedLoading = prev.unusedLoading;
        resetViewTrackingState();
        cancelRunningUnusedScan(wasUnusedLoading);
        set({
          projectId,
          tab,
          syncStatus: null,
          syncLoading: false,
          syncError: null,
          activeSyncJobId: validTracked?.jobId ?? null,
          syncApplying: validTracked !== undefined,
          syncPaused: validTracked?.state === 'paused',
          syncJobProgress: validTracked?.progress ?? null,
          lastSyncSummary: null,
          unusedReport: null,
          unusedLoading: false,
          unusedError: null,
          busyPath: null,
        });
      } else {
        set({
          projectId,
          tab,
          ...(validTracked
            ? {
                activeSyncJobId: validTracked.jobId,
                syncApplying: true,
                syncPaused: validTracked.state === 'paused',
                syncJobProgress: validTracked.progress,
              }
            : {}),
        });
      }

      if (validTracked) {
        void reconcileTrackedJobOnOpen(projectId, validTracked);
        // 進行中の再同期があっても一覧自体は初期ロードできるよう、syncStatus が未取得なら読み込む
        if (get().syncStatus === null && get().busyPath === null) {
          void get().refreshSyncStatus();
        }
      } else if (get().busyPath === null && !get().syncApplying) {
        void get().refreshSyncStatus();
      }
    },
    close: () => {
      const wasUnusedLoading = get().unusedLoading;
      // 進行中の SyncApply ジョブ記憶（activeSyncJobsByProject）はセッション内再接続のため保持する
      resetViewTrackingState();
      cancelRunningUnusedScan(wasUnusedLoading);
      set({
        projectId: null,
        tab: 'sync',
        syncStatus: null,
        syncLoading: false,
        syncError: null,
        activeSyncJobId: null,
        syncApplying: false,
        syncPaused: false,
        syncJobProgress: null,
        lastSyncSummary: null,
        unusedReport: null,
        unusedLoading: false,
        unusedError: null,
        busyPath: null,
      });
    },
    setTab: (tab) => set({ tab }),
    refreshSyncStatus: async () => {
      const { projectId, busyPath, syncApplying, syncPaused, syncStatus } = get();
      // 進行中かつ既に表示済みの一覧がある場合のみ排他（初回ロードや一時停止中は再確認を許可）
      if (
        projectId === null ||
        busyPath !== null ||
        (syncApplying && !syncPaused && syncStatus !== null)
      ) {
        return;
      }
      const { sessionSeq, sessionId } = captureSession();
      const req = ++syncReqSeq;
      set({ syncLoading: true, syncError: null });
      try {
        const status = await projectSyncStatus(projectId, sessionId);
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          syncReqSeq !== req
        ) {
          return;
        }
        set({ syncStatus: status, syncLoading: false, syncError: null });
      } catch (error) {
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          syncReqSeq !== req
        ) {
          return;
        }
        set({ syncLoading: false, syncError: messageOf(error) });
      }
    },
    adopt: async (relPath, itemId) => {
      const { projectId, busyPath, syncApplying } = get();
      if (projectId === null || busyPath !== null || syncApplying) return false;
      const { sessionSeq, sessionId } = captureSession();
      const token = ++mutationSeq;
      activeMutationToken = token;
      // 先行する読み取り確認が古いスナップショットを書き戻さないよう無効化する
      syncReqSeq += 1;
      set({ busyPath: relPath, syncLoading: false });
      try {
        await projectSyncAdopt(projectId, relPath, itemId, sessionId);
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          activeMutationToken !== token
        ) {
          return false;
        }
        notify(projectSync.adopted(relPath));
      } catch (error) {
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          activeMutationToken !== token
        ) {
          return false;
        }
        notify(jaA.common.failed(messageOf(error)));
        return false;
      } finally {
        if (activeMutationToken === token) {
          activeMutationToken = null;
          set({ busyPath: null });
        }
      }
      if (isSameSession(sessionSeq, sessionId) && get().projectId === projectId) {
        await get().refreshSyncStatus();
      }
      return true;
    },
    unlink: async (relPath) => {
      const { projectId, busyPath, syncApplying } = get();
      if (projectId === null || busyPath !== null || syncApplying) return false;
      const { sessionSeq, sessionId } = captureSession();
      const token = ++mutationSeq;
      activeMutationToken = token;
      syncReqSeq += 1;
      set({ busyPath: relPath, syncLoading: false });
      try {
        await projectSyncUnlink(projectId, relPath, sessionId);
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          activeMutationToken !== token
        ) {
          return false;
        }
        notify(projectSync.unlinked(relPath));
      } catch (error) {
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          activeMutationToken !== token
        ) {
          return false;
        }
        notify(jaA.common.failed(messageOf(error)));
        return false;
      } finally {
        if (activeMutationToken === token) {
          activeMutationToken = null;
          set({ busyPath: null });
        }
      }
      if (isSameSession(sessionSeq, sessionId) && get().projectId === projectId) {
        await get().refreshSyncStatus();
      }
      return true;
    },
    applySync: async (targets) => {
      const { projectId, busyPath, syncApplying } = get();
      if (projectId === null || busyPath !== null || syncApplying || targets.length === 0) {
        return false;
      }
      const boundedTargets = targets.slice(0, MAX_SYNC_TARGETS);
      const { sessionSeq, sessionId } = captureSession();
      const resetEpoch = libraryResetEpoch;
      const token = ++mutationSeq;
      activeMutationToken = token;
      syncReqSeq += 1;
      syncResultSeq += 1;
      const initialProgress: SyncJobProgressState = {
        progress: null,
        message: projectSync.resyncQueued,
      };
      set({
        syncApplying: true,
        syncPaused: false,
        activeSyncJobId: null,
        syncJobProgress: initialProgress,
        lastSyncSummary: null,
        syncLoading: false,
      });
      try {
        const queued = await projectSyncApply({ projectId, targets: boundedTargets }, sessionId);
        if (libraryResetEpoch !== resetEpoch || !isSameSession(sessionSeq, sessionId)) {
          return false;
        }
        // 高速完了により IPC 応答より先に届いた完了イベントがあれば回収する
        const buffered = completedJobEvents.get(queued.jobId);
        if (buffered) {
          completedJobEvents.delete(queued.jobId);
          activeSyncJobsByProject.delete(projectId);
          if (get().projectId === projectId && activeMutationToken === token) {
            activeMutationToken = null;
            set({
              activeSyncJobId: null,
              syncApplying: false,
              syncPaused: false,
              syncJobProgress: null,
            });
            void finalizeSyncJob(
              projectId,
              queued.jobId,
              buffered.state,
              buffered.message,
              sessionSeq,
              sessionId,
            );
          }
          return true;
        }
        activeSyncJobsByProject.set(projectId, {
          jobId: queued.jobId,
          sessionSeq,
          sessionId,
          state: 'queued',
          progress: initialProgress,
        });
        if (get().projectId !== projectId || activeMutationToken !== token) {
          return true;
        }
        set({ activeSyncJobId: queued.jobId });
        return true;
      } catch (error) {
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          activeMutationToken !== token
        ) {
          return false;
        }
        activeMutationToken = null;
        set({
          activeSyncJobId: null,
          syncApplying: false,
          syncPaused: false,
          syncJobProgress: null,
        });
        notify(jaA.common.failed(messageOf(error)));
        return false;
      }
    },
    resumeSyncJob: async () => {
      const { activeSyncJobId, projectId } = get();
      if (activeSyncJobId === null || projectId === null) return;
      const { sessionSeq, sessionId } = captureSession();
      try {
        await resumeJob(activeSyncJobId);
        if (!isSameSession(sessionSeq, sessionId) || get().activeSyncJobId !== activeSyncJobId) {
          return;
        }
        const entry = activeSyncJobsByProject.get(projectId);
        if (entry && entry.jobId === activeSyncJobId && entry.state === 'paused') {
          entry.state = 'queued';
          entry.progress = {
            progress: entry.progress.progress,
            message: projectSync.resyncQueued,
          };
        }
        set((s) =>
          s.syncPaused && s.activeSyncJobId === activeSyncJobId
            ? {
                syncPaused: false,
                syncJobProgress: {
                  progress: s.syncJobProgress?.progress ?? null,
                  message: projectSync.resyncQueued,
                },
              }
            : s,
        );
      } catch (error) {
        if (!isSameSession(sessionSeq, sessionId)) {
          return;
        }
        notify(jaA.common.failed(messageOf(error)));
      }
    },
    cancelSyncJob: async () => {
      const { activeSyncJobId } = get();
      if (activeSyncJobId === null) return;
      const { sessionSeq, sessionId } = captureSession();
      try {
        await cancelJob(activeSyncJobId);
      } catch (error) {
        if (!isSameSession(sessionSeq, sessionId)) {
          return;
        }
        notify(jaA.common.failed(messageOf(error)));
      }
    },
    handleProjectJobEvent: (event) => {
      if (event.kind !== 'project') return;
      const { sessionSeq, sessionId } = captureSession();
      if (sessionId === null || event.sessionId !== sessionId) return;
      const { projectId, activeSyncJobId, syncApplying } = get();

      if (isTerminalState(event.state)) {
        const tracked = findTrackedJobByJobId(event.id);
        if (tracked) {
          activeSyncJobsByProject.delete(tracked[0]);
        }
        if (activeSyncJobId === null && syncApplying) {
          bufferCompletedEvent(event);
          return;
        }
        if (projectId !== null && activeSyncJobId === event.id) {
          activeMutationToken = null;
          set({
            activeSyncJobId: null,
            syncApplying: false,
            syncPaused: false,
            syncJobProgress: null,
          });
          void finalizeSyncJob(
            projectId,
            event.id,
            event.state,
            event.message,
            sessionSeq,
            sessionId,
          );
        }
        return;
      }

      const nextProgress: SyncJobProgressState = {
        progress: event.progress,
        message:
          event.message ??
          (event.state === 'paused' ? projectSync.resyncPaused : projectSync.resyncRunning),
      };
      const tracked = findTrackedJobByJobId(event.id);
      if (tracked) {
        tracked[1].state =
          event.state === 'paused' ? 'paused' : event.state === 'running' ? 'running' : 'queued';
        tracked[1].progress = {
          progress: event.progress ?? tracked[1].progress.progress,
          message: nextProgress.message,
        };
      }

      if (projectId !== null && activeSyncJobId === event.id) {
        set((s) => ({
          syncPaused: event.state === 'paused',
          syncJobProgress: {
            progress: event.progress ?? s.syncJobProgress?.progress ?? null,
            message: nextProgress.message,
          },
        }));
      }
    },
    dismissSyncSummary: () => set({ lastSyncSummary: null }),
    runUnusedScan: async () => {
      const projectId = get().projectId;
      if (projectId === null) return;
      const { sessionSeq, sessionId } = captureSession();
      const req = ++unusedReqSeq;
      activeUnusedSessionId = sessionId;
      activeUnusedToken = req;
      set({ unusedLoading: true, unusedError: null });
      try {
        const report = await projectUnusedScan(projectId, sessionId, req);
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          unusedReqSeq !== req
        ) {
          return;
        }
        set({ unusedReport: report, unusedLoading: false, unusedError: null });
      } catch (error) {
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          unusedReqSeq !== req
        ) {
          return;
        }
        set({ unusedLoading: false, unusedError: messageOf(error) });
      } finally {
        if (activeUnusedToken === req) {
          activeUnusedSessionId = null;
          activeUnusedToken = null;
        }
      }
    },
    reset: () => {
      const wasUnusedLoading = get().unusedLoading;
      resetAllTrackingState();
      cancelRunningUnusedScan(wasUnusedLoading);
      set({
        projectId: null,
        tab: 'sync',
        syncStatus: null,
        syncLoading: false,
        syncError: null,
        activeSyncJobId: null,
        syncApplying: false,
        syncPaused: false,
        syncJobProgress: null,
        lastSyncSummary: null,
        unusedReport: null,
        unusedLoading: false,
        unusedError: null,
        busyPath: null,
      });
    },
  };
});

onLibraryReset(() => {
  useProjectSyncStore.getState().reset();
});

export function openProjectSyncSheet(projectId: number, tab: ProjectSyncTab = 'sync'): void {
  useProjectSyncStore.getState().open(projectId, tab);
}

export function closeProjectSyncSheet(): void {
  useProjectSyncStore.getState().close();
}
