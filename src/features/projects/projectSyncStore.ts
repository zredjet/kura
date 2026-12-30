import { create } from 'zustand';

import { ja } from '../../i18n/ja';
import type { JobProgress } from '../../ipc/jobs';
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

export interface SyncJobProgressState {
  progress: number | null;
  message: string | null;
}

interface ProjectSyncState {
  projectId: number | null;
  tab: ProjectSyncTab;
  syncStatus: ProjectSyncStatusDto | null;
  syncLoading: boolean;
  syncError: string | null;
  activeSyncJobId: number | null;
  syncApplying: boolean;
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
  handleProjectJobEvent: (event: JobProgress) => void;
  dismissSyncSummary: () => void;
  runUnusedScan: () => Promise<void>;
  reset: () => void;
}

/** 読み取り確認用シーケンス（変更操作用と分離し、互いの競合・ボタン固着を防ぐ）。 */
let syncReqSeq = 0;
/** 変更操作（adopt / unlink / applySync）の直列化シーケンスと実行中トークン。 */
let mutationSeq = 0;
let activeMutationToken: number | null = null;
/** 再同期ジョブ結果取得用シーケンス。 */
let syncResultSeq = 0;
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

/** 再同期結果サマリーの簡潔な内訳テキストを組み立てる。 */
export function formatSyncSummaryBreakdown(summary: ProjectSyncApplySummaryDto): string {
  const t = ja.projectSync;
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
  if (summary.failed > 0) {
    parts.push(t.resyncResultFailed(formatCount(summary.failed)));
  }
  return parts.join(' · ');
}

function resetSyncTrackingState(): void {
  syncReqSeq += 1;
  mutationSeq += 1;
  activeMutationToken = null;
  syncResultSeq += 1;
  completedJobEvents.clear();
  unusedReqSeq += 1;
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
    const t = ja.projectSync;
    if (eventState === 'canceled') {
      notify(t.resyncCanceledToast);
    } else if (eventState === 'failed') {
      notify(t.resyncFailedToast(summary?.message ?? eventMessage ?? '不明なエラー'));
    } else if (summary !== null) {
      notify(t.resyncDoneToast(formatSyncSummaryBreakdown(summary)));
    } else if (eventMessage) {
      notify(eventMessage);
    }
    await get().refreshSyncStatus();
  };

  return {
    projectId: null,
    tab: 'sync',
    syncStatus: null,
    syncLoading: false,
    syncError: null,
    activeSyncJobId: null,
    syncApplying: false,
    syncJobProgress: null,
    lastSyncSummary: null,
    unusedReport: null,
    unusedLoading: false,
    unusedError: null,
    busyPath: null,
    open: (projectId, tab = 'sync') => {
      const prev = get();
      if (prev.projectId !== projectId) {
        const wasUnusedLoading = prev.unusedLoading;
        resetSyncTrackingState();
        cancelRunningUnusedScan(wasUnusedLoading);
        set({
          projectId,
          tab,
          syncStatus: null,
          syncLoading: false,
          syncError: null,
          activeSyncJobId: null,
          syncApplying: false,
          syncJobProgress: null,
          lastSyncSummary: null,
          unusedReport: null,
          unusedLoading: false,
          unusedError: null,
          busyPath: null,
        });
      } else {
        set({ projectId, tab });
      }
      if (get().busyPath === null && !get().syncApplying) {
        void get().refreshSyncStatus();
      }
    },
    close: () => {
      const wasUnusedLoading = get().unusedLoading;
      resetSyncTrackingState();
      cancelRunningUnusedScan(wasUnusedLoading);
      set({
        projectId: null,
        tab: 'sync',
        syncStatus: null,
        syncLoading: false,
        syncError: null,
        activeSyncJobId: null,
        syncApplying: false,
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
      const { projectId, busyPath, syncApplying } = get();
      if (projectId === null || busyPath !== null || syncApplying) return;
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
        notify(ja.projectSync.adopted(relPath));
      } catch (error) {
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          activeMutationToken !== token
        ) {
          return false;
        }
        notify(ja.common.failed(messageOf(error)));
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
        notify(ja.projectSync.unlinked(relPath));
      } catch (error) {
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          activeMutationToken !== token
        ) {
          return false;
        }
        notify(ja.common.failed(messageOf(error)));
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
      const { sessionSeq, sessionId } = captureSession();
      const token = ++mutationSeq;
      activeMutationToken = token;
      syncReqSeq += 1;
      syncResultSeq += 1;
      set({
        syncApplying: true,
        activeSyncJobId: null,
        syncJobProgress: { progress: null, message: ja.projectSync.resyncQueued },
        lastSyncSummary: null,
        syncLoading: false,
      });
      try {
        const queued = await projectSyncApply({ projectId, targets }, sessionId);
        if (
          !isSameSession(sessionSeq, sessionId) ||
          get().projectId !== projectId ||
          activeMutationToken !== token
        ) {
          return false;
        }
        // 高速完了により IPC 応答より先に届いた完了イベントがあれば即座に回収する
        const buffered = completedJobEvents.get(queued.jobId);
        if (buffered) {
          completedJobEvents.delete(queued.jobId);
          activeMutationToken = null;
          set({
            activeSyncJobId: null,
            syncApplying: false,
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
          syncJobProgress: null,
        });
        notify(ja.common.failed(messageOf(error)));
        return false;
      }
    },
    handleProjectJobEvent: (event) => {
      if (event.kind !== 'project') return;
      const { sessionSeq, sessionId } = captureSession();
      if (sessionId === null || event.sessionId !== sessionId) return;
      const { projectId, activeSyncJobId, syncApplying } = get();
      if (projectId === null) return;

      if (isTerminalState(event.state)) {
        if (activeSyncJobId === null && syncApplying) {
          bufferCompletedEvent(event);
          return;
        }
        if (activeSyncJobId === event.id) {
          activeMutationToken = null;
          set({
            activeSyncJobId: null,
            syncApplying: false,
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

      if (activeSyncJobId === event.id) {
        set({
          syncJobProgress: {
            progress: event.progress,
            message: event.message ?? ja.projectSync.resyncRunning,
          },
        });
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
      resetSyncTrackingState();
      cancelRunningUnusedScan(wasUnusedLoading);
      set({
        projectId: null,
        tab: 'sync',
        syncStatus: null,
        syncLoading: false,
        syncError: null,
        activeSyncJobId: null,
        syncApplying: false,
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
