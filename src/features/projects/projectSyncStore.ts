import { create } from 'zustand';

import { ja } from '../../i18n/ja';
import {
  projectSyncAdopt,
  projectSyncStatus,
  projectSyncUnlink,
  projectUnusedCancel,
  projectUnusedScan,
  type ProjectSyncStatusDto,
  type ProjectUnusedReportDto,
} from '../../ipc/projects';
import { onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';

export type ProjectSyncTab = 'sync' | 'unused';

interface ProjectSyncState {
  projectId: number | null;
  tab: ProjectSyncTab;
  syncStatus: ProjectSyncStatusDto | null;
  syncLoading: boolean;
  syncError: string | null;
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
  runUnusedScan: () => Promise<void>;
  reset: () => void;
}

/** 読み取り確認用シーケンス（変更操作用と分離し、互いの競合・ボタン固着を防ぐ）。 */
let syncReqSeq = 0;
/** 変更操作（adopt / unlink）の直列化シーケンスと実行中トークン。 */
let mutationSeq = 0;
let activeMutationToken: number | null = null;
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

/** プロジェクト同期状況・未使用素材シートの状態（M31a。全非同期応答を sessionId / sessionSeq / 系統別 reqSeq で防護）。 */
export const useProjectSyncStore = create<ProjectSyncState>((set, get) => ({
  projectId: null,
  tab: 'sync',
  syncStatus: null,
  syncLoading: false,
  syncError: null,
  unusedReport: null,
  unusedLoading: false,
  unusedError: null,
  busyPath: null,
  open: (projectId, tab = 'sync') => {
    const prev = get();
    if (prev.projectId !== projectId) {
      const wasUnusedLoading = prev.unusedLoading;
      syncReqSeq += 1;
      mutationSeq += 1;
      activeMutationToken = null;
      unusedReqSeq += 1;
      cancelRunningUnusedScan(wasUnusedLoading);
      set({
        projectId,
        tab,
        syncStatus: null,
        syncLoading: false,
        syncError: null,
        unusedReport: null,
        unusedLoading: false,
        unusedError: null,
        busyPath: null,
      });
    } else {
      set({ projectId, tab });
    }
    if (get().busyPath === null) {
      void get().refreshSyncStatus();
    }
  },
  close: () => {
    const wasUnusedLoading = get().unusedLoading;
    syncReqSeq += 1;
    mutationSeq += 1;
    activeMutationToken = null;
    unusedReqSeq += 1;
    cancelRunningUnusedScan(wasUnusedLoading);
    set({
      projectId: null,
      tab: 'sync',
      syncStatus: null,
      syncLoading: false,
      syncError: null,
      unusedReport: null,
      unusedLoading: false,
      unusedError: null,
      busyPath: null,
    });
  },
  setTab: (tab) => set({ tab }),
  refreshSyncStatus: async () => {
    const { projectId, busyPath } = get();
    if (projectId === null || busyPath !== null) return;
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
    const { projectId, busyPath } = get();
    if (projectId === null || busyPath !== null) return false;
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
    const { projectId, busyPath } = get();
    if (projectId === null || busyPath !== null) return false;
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
    syncReqSeq += 1;
    mutationSeq += 1;
    activeMutationToken = null;
    unusedReqSeq += 1;
    cancelRunningUnusedScan(wasUnusedLoading);
    set({
      projectId: null,
      tab: 'sync',
      syncStatus: null,
      syncLoading: false,
      syncError: null,
      unusedReport: null,
      unusedLoading: false,
      unusedError: null,
      busyPath: null,
    });
  },
}));

onLibraryReset(() => {
  useProjectSyncStore.getState().reset();
});

export function openProjectSyncSheet(projectId: number, tab: ProjectSyncTab = 'sync'): void {
  useProjectSyncStore.getState().open(projectId, tab);
}

export function closeProjectSyncSheet(): void {
  useProjectSyncStore.getState().close();
}
