import { create } from 'zustand';

import { ja } from '../../i18n/ja';
import {
  projectSyncAdopt,
  projectSyncStatus,
  projectSyncUnlink,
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

let syncReqSeq = 0;
let unusedReqSeq = 0;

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

/** プロジェクト同期状況・未使用素材シートの状態（M31a。全非同期応答を sessionId / sessionSeq / reqSeq で防護）。 */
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
    const prevProjectId = get().projectId;
    if (prevProjectId !== projectId) {
      syncReqSeq += 1;
      unusedReqSeq += 1;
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
    void get().refreshSyncStatus();
  },
  close: () => {
    syncReqSeq += 1;
    unusedReqSeq += 1;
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
    const projectId = get().projectId;
    if (projectId === null) return;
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
    const projectId = get().projectId;
    if (projectId === null) return false;
    const { sessionSeq, sessionId } = captureSession();
    const req = ++syncReqSeq;
    set({ busyPath: relPath });
    try {
      await projectSyncAdopt(projectId, relPath, itemId, sessionId);
      if (
        !isSameSession(sessionSeq, sessionId) ||
        get().projectId !== projectId ||
        syncReqSeq !== req
      ) {
        return false;
      }
      set({ busyPath: null });
      notify(ja.projectSync.adopted(relPath));
      await get().refreshSyncStatus();
      return true;
    } catch (error) {
      if (
        !isSameSession(sessionSeq, sessionId) ||
        get().projectId !== projectId ||
        syncReqSeq !== req
      ) {
        return false;
      }
      set({ busyPath: null });
      notify(ja.common.failed(messageOf(error)));
      return false;
    }
  },
  unlink: async (relPath) => {
    const projectId = get().projectId;
    if (projectId === null) return false;
    const { sessionSeq, sessionId } = captureSession();
    const req = ++syncReqSeq;
    set({ busyPath: relPath });
    try {
      await projectSyncUnlink(projectId, relPath, sessionId);
      if (
        !isSameSession(sessionSeq, sessionId) ||
        get().projectId !== projectId ||
        syncReqSeq !== req
      ) {
        return false;
      }
      set({ busyPath: null });
      notify(ja.projectSync.unlinked(relPath));
      await get().refreshSyncStatus();
      return true;
    } catch (error) {
      if (
        !isSameSession(sessionSeq, sessionId) ||
        get().projectId !== projectId ||
        syncReqSeq !== req
      ) {
        return false;
      }
      set({ busyPath: null });
      notify(ja.common.failed(messageOf(error)));
      return false;
    }
  },
  runUnusedScan: async () => {
    const projectId = get().projectId;
    if (projectId === null) return;
    const { sessionSeq, sessionId } = captureSession();
    const req = ++unusedReqSeq;
    set({ unusedLoading: true, unusedError: null });
    try {
      const report = await projectUnusedScan(projectId, sessionId);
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
    }
  },
  reset: () => {
    syncReqSeq += 1;
    unusedReqSeq += 1;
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
