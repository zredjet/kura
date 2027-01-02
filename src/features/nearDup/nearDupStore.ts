/** 類似画像整理オーバーレイ（M30・ADR-285）のストア。 */

import { create } from 'zustand';

import { ja } from '../../i18n/ja';
import type { JobProgress } from '../../ipc/jobs';
import {
  dismissNearDupGroup,
  getNearDupGroups,
  getNearDupStatus,
  keepBestTrashRest,
  type NearDupGroupDto,
  type NearDupStatusDto,
  startNearDupBackfill,
} from '../../ipc/nearDup';
import { createSetUnit } from '../../ipc/units';
import { formatCount } from '../../lib/format';
import { invalidateItems, invalidateUnits } from '../../stores/itemCache';
import { onAnyJob } from '../../stores/jobsStore';
import { onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';

export type NearDupThreshold = 4 | 6 | 8;

export const NEAR_DUP_THRESHOLDS: readonly NearDupThreshold[] = [4, 6, 8];
export const DEFAULT_GROUP_LIMIT = 100;

let closeOthersCallback: (() => void) | null = null;

/** 循環依存を避けつつ Triage / Font Compare を閉じるコールバックを登録する。 */
export function registerNearDupPeerClosers(closer: () => void): void {
  closeOthersCallback = closer;
}

/** 循環依存を避けつつ他オーバーレイから類似整理を閉じるための登録フック。 */
let closeNearDupCallback: (() => void) | null = null;
export function registerNearDupCloser(closer: () => void): void {
  closeNearDupCallback = closer;
}
export function closeNearDupIfOpen(): void {
  closeNearDupCallback?.();
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function sharesSingleUnit(group: NearDupGroupDto): boolean {
  if (group.items.length === 0) return false;
  const first = group.items[0]!;
  if (first.unitIds.length > 0) {
    return first.unitIds.some((uid) => group.items.every((item) => item.unitIds.includes(uid)));
  }
  return first.unitId !== null && group.items.every((item) => item.unitId === first.unitId);
}

interface NearDupJobProgress {
  progress: number | null;
  message: string | null;
}

interface NearDupState {
  open: boolean;
  threshold: NearDupThreshold;
  includeLowVar: boolean;
  status: NearDupStatusDto | null;
  jobProgress: NearDupJobProgress | null;
  pendingDoneReload: boolean;
  groups: NearDupGroupDto[];
  totalGroups: number;
  truncated: boolean;
  loading: boolean;
  busyGroupKey: string | null;
  cleanupGroupKey: string | null;
  cleanupGroupSnapshot: NearDupGroupDto | null;
  cleanupError: string | null;
  error: string | null;
  dirty: boolean;
  openSeq: number;
  statusReqSeq: number;
  groupsReqSeq: number;
  sessionSeq: number;
  sessionId: number | null;

  openNearDup: () => Promise<void>;
  closeNearDup: () => void;
  resetForLibrary: () => void;
  setThreshold: (threshold: NearDupThreshold) => Promise<void>;
  setIncludeLowVar: (includeLowVar: boolean) => Promise<void>;
  refreshStatus: () => Promise<void>;
  loadGroups: () => Promise<void>;
  handlePhashJobEvent: (event: JobProgress) => void;
  startBackfill: () => Promise<void>;
  groupIntoSetUnit: (groupKey: string) => Promise<void>;
  dismissGroup: (groupKey: string) => Promise<void>;
  openCleanupDialog: (groupKey: string) => void;
  closeCleanupDialog: () => void;
  executeCleanup: (
    groupKey: string,
    keepItemId: number,
    creditSourceItemId: number | null,
  ) => Promise<boolean>;
}

const INITIAL_STATE = {
  open: false,
  threshold: 6 as NearDupThreshold,
  includeLowVar: false,
  status: null as NearDupStatusDto | null,
  jobProgress: null as NearDupJobProgress | null,
  pendingDoneReload: false,
  groups: [] as NearDupGroupDto[],
  totalGroups: 0,
  truncated: false,
  loading: false,
  busyGroupKey: null as string | null,
  cleanupGroupKey: null as string | null,
  cleanupGroupSnapshot: null as NearDupGroupDto | null,
  cleanupError: null as string | null,
  error: null as string | null,
  dirty: false,
  openSeq: 0,
  statusReqSeq: 0,
  groupsReqSeq: 0,
  sessionSeq: 0,
  sessionId: null as number | null,
};

function flushPendingReload(
  get: () => NearDupState,
  set: (partial: Partial<NearDupState>) => void,
) {
  const s = get();
  if (
    !s.open ||
    !s.pendingDoneReload ||
    s.busyGroupKey !== null ||
    s.cleanupGroupSnapshot !== null
  ) {
    return;
  }
  set({ pendingDoneReload: false });
  void get().refreshStatus();
  void get().loadGroups();
}

function invalidateAfterMutation(itemIds: number[], shouldReloadClosedView: boolean): void {
  invalidateItems(itemIds);
  // 複数ユニット（set / folder）所属の取りこぼしを避けるためユニット要約キャッシュは全体無効化する
  invalidateUnits();
  bumpRevision();
  void useSidebarStore.getState().load();
  if (shouldReloadClosedView) {
    void useLibraryStore.getState().loadList();
    void useLibraryStore.getState().refresh();
  }
}

function isActive(
  get: () => NearDupState,
  expectedOpenSeq: number,
  expectedSessionSeq: number,
): boolean {
  const s = get();
  return (
    s.open &&
    s.openSeq === expectedOpenSeq &&
    useLibraryStore.getState().sessionSeq === expectedSessionSeq
  );
}

export const useNearDupStore = create<NearDupState>((set, get) => ({
  ...INITIAL_STATE,

  openNearDup: async () => {
    closeOthersCallback?.();
    useViewStore.getState().setQuickLook(false);

    const lib = useLibraryStore.getState();
    const sessionSeq = lib.sessionSeq;
    const sessionId = lib.info?.sessionId ?? null;
    const openSeq = get().openSeq + 1;
    set({
      open: true,
      status: null,
      jobProgress: null,
      pendingDoneReload: false,
      groups: [],
      totalGroups: 0,
      truncated: false,
      loading: true,
      busyGroupKey: null,
      cleanupGroupKey: null,
      cleanupGroupSnapshot: null,
      cleanupError: null,
      error: null,
      dirty: false,
      openSeq,
      sessionSeq,
      sessionId,
    });
    await Promise.all([get().refreshStatus(), get().loadGroups()]);
  },

  closeNearDup: () => {
    const s = get();
    if (!s.open) {
      return;
    }
    const shouldReload = s.dirty && useLibraryStore.getState().sessionSeq === s.sessionSeq;
    set({
      open: false,
      jobProgress: null,
      pendingDoneReload: false,
      cleanupGroupKey: null,
      cleanupGroupSnapshot: null,
      cleanupError: null,
      busyGroupKey: null,
      error: null,
      loading: false,
      dirty: false,
      openSeq: s.openSeq + 1,
    });
    if (shouldReload) {
      void useLibraryStore.getState().loadList();
      void useLibraryStore.getState().refresh();
      void useSidebarStore.getState().load();
    }
  },

  resetForLibrary: () => {
    const prev = get();
    set({
      ...INITIAL_STATE,
      openSeq: prev.openSeq + 1,
      statusReqSeq: prev.statusReqSeq + 1,
      groupsReqSeq: prev.groupsReqSeq + 1,
    });
  },

  setThreshold: async (threshold) => {
    const s = get();
    if (s.busyGroupKey !== null) {
      return;
    }
    if (s.threshold === threshold && s.groups.length > 0) {
      return;
    }
    set({
      threshold,
      cleanupGroupKey: null,
      cleanupGroupSnapshot: null,
      cleanupError: null,
    });
    if (get().open) {
      await get().loadGroups();
    }
  },

  setIncludeLowVar: async (includeLowVar) => {
    if (get().busyGroupKey !== null) {
      return;
    }
    set({
      includeLowVar,
      cleanupGroupKey: null,
      cleanupGroupSnapshot: null,
      cleanupError: null,
    });
    if (get().open) {
      await get().loadGroups();
    }
  },

  refreshStatus: async () => {
    const s = get();
    if (!s.open) {
      return;
    }
    const reqSeq = s.statusReqSeq + 1;
    const { openSeq, sessionSeq, sessionId } = s;
    set({ statusReqSeq: reqSeq });
    try {
      const status = await getNearDupStatus(sessionId);
      if (!isActive(get, openSeq, sessionSeq) || get().statusReqSeq !== reqSeq) {
        return;
      }
      set({ status });
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq) || get().statusReqSeq !== reqSeq) {
        return;
      }
      set({ error: messageOf(error) });
    }
  },

  loadGroups: async () => {
    const s = get();
    if (!s.open || s.busyGroupKey !== null) {
      return;
    }
    const reqSeq = s.groupsReqSeq + 1;
    const { openSeq, sessionSeq, sessionId, threshold, includeLowVar } = s;
    set({ groupsReqSeq: reqSeq, loading: true, error: null });
    try {
      const res = await getNearDupGroups(threshold, includeLowVar, DEFAULT_GROUP_LIMIT, sessionId);
      if (!isActive(get, openSeq, sessionSeq) || get().groupsReqSeq !== reqSeq) {
        return;
      }
      set({
        groups: res.groups,
        totalGroups: res.totalGroups,
        truncated: res.truncated,
        loading: false,
      });
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq) || get().groupsReqSeq !== reqSeq) {
        return;
      }
      set({ loading: false, error: messageOf(error) });
    }
  },

  handlePhashJobEvent: (event) => {
    const s = get();
    if (!s.open || event.kind !== 'phash') {
      return;
    }
    if (s.sessionId !== null && event.sessionId !== 0 && event.sessionId !== s.sessionId) {
      return;
    }
    if (event.state === 'running') {
      const wasRunning = s.status?.jobRunning === true || s.jobProgress !== null;
      set({
        jobProgress: { progress: event.progress, message: event.message },
        status: s.status ? { ...s.status, jobRunning: true } : s.status,
      });
      // running 進捗中は DB 全走査を繰り返さず、実行状態へ遷移した初回のみ再取得する
      if (!wasRunning) {
        void get().refreshStatus();
      }
    } else if (event.state === 'done') {
      set({ jobProgress: null });
      if (s.busyGroupKey !== null || s.cleanupGroupSnapshot !== null) {
        set({ pendingDoneReload: true });
      } else {
        void get().refreshStatus();
        void get().loadGroups();
      }
    } else if (
      event.state === 'queued' ||
      event.state === 'paused' ||
      event.state === 'failed' ||
      event.state === 'canceled'
    ) {
      set({ jobProgress: null });
      void get().refreshStatus();
    }
  },

  startBackfill: async () => {
    const s = get();
    if (!s.open) {
      return;
    }
    const { openSeq, sessionSeq, sessionId } = s;
    try {
      const started = await startNearDupBackfill(sessionId);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      notify(started ? ja.nearDup.backfillStarted : ja.nearDup.backfillAlreadyRunning);
      await get().refreshStatus();
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      set({ error: messageOf(error) });
    }
  },

  groupIntoSetUnit: async (groupKey) => {
    const s = get();
    const group = s.groups.find((g) => g.groupKey === groupKey);
    if (!group || s.busyGroupKey !== null || sharesSingleUnit(group)) {
      if (!group) {
        set({ error: ja.nearDup.noItemsError });
      }
      return;
    }
    const { openSeq, sessionSeq, sessionId } = s;
    const itemIds = group.items.map((item) => item.itemId);
    const first = group.items[0];
    const unitName = ja.nearDup.defaultUnitName(first?.title || first?.originalName || '');
    // 開始時に groupsReqSeq を進めて、先行していた遅延 loadGroups 応答による上書きを遮断する
    set((prev) => ({
      busyGroupKey: groupKey,
      error: null,
      loading: false,
      groupsReqSeq: prev.groupsReqSeq + 1,
    }));
    try {
      const unitId = await createSetUnit(unitName, itemIds, sessionId);
      if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
        return;
      }
      const active = isActive(get, openSeq, sessionSeq);
      // オーバーレイ閉鎖後に完了した場合でも、必ずキャッシュ無効化とバックグラウンドの一覧更新を行う
      invalidateAfterMutation(itemIds, !active);
      if (!active) {
        return;
      }
      set((prev) => ({
        busyGroupKey: null,
        dirty: true,
        groupsReqSeq: prev.groupsReqSeq + 1,
        groups: prev.groups.map((g) =>
          g.groupKey === groupKey
            ? {
                ...g,
                items: g.items.map((item) => ({
                  ...item,
                  unitId,
                  unitIds: item.unitIds.includes(unitId) ? item.unitIds : [...item.unitIds, unitId],
                })),
              }
            : g,
        ),
      }));
      notify(ja.nearDup.unitCreatedToast(formatCount(itemIds.length)));
      flushPendingReload(get, set);
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      const msg = messageOf(error);
      set({ busyGroupKey: null, error: ja.nearDup.operationFailed(msg) });
      flushPendingReload(get, set);
    }
  },

  dismissGroup: async (groupKey) => {
    const s = get();
    const group = s.groups.find((g) => g.groupKey === groupKey);
    if (!group || s.busyGroupKey !== null || group.truncatedBlobs || group.blobIds.length < 2) {
      return;
    }
    const { openSeq, sessionSeq, sessionId } = s;
    set((prev) => ({
      busyGroupKey: groupKey,
      error: null,
      loading: false,
      groupsReqSeq: prev.groupsReqSeq + 1,
    }));
    try {
      await dismissNearDupGroup(group.blobIds, sessionId);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      set((prev) => ({
        busyGroupKey: null,
        groupsReqSeq: prev.groupsReqSeq + 1,
        groups: prev.groups.filter((g) => g.groupKey !== groupKey),
        totalGroups: Math.max(0, prev.totalGroups - 1),
      }));
      notify(ja.nearDup.dismissedToast);
      flushPendingReload(get, set);
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      set({ busyGroupKey: null, error: ja.nearDup.operationFailed(messageOf(error)) });
      flushPendingReload(get, set);
    }
  },

  openCleanupDialog: (groupKey) => {
    const s = get();
    const group = s.groups.find((g) => g.groupKey === groupKey) ?? null;
    if (!group || s.busyGroupKey !== null) {
      return;
    }
    set({
      cleanupGroupKey: groupKey,
      cleanupGroupSnapshot: group,
      cleanupError: null,
      error: null,
    });
  },

  closeCleanupDialog: () => {
    const s = get();
    if (s.busyGroupKey !== null && s.busyGroupKey === s.cleanupGroupKey) {
      return;
    }
    set({
      cleanupGroupKey: null,
      cleanupGroupSnapshot: null,
      cleanupError: null,
    });
    flushPendingReload(get, set);
  },

  executeCleanup: async (groupKey, keepItemId, creditSourceItemId) => {
    const s = get();
    const group =
      (s.cleanupGroupSnapshot?.groupKey === groupKey ? s.cleanupGroupSnapshot : null) ??
      s.groups.find((g) => g.groupKey === groupKey);
    if (!group || s.busyGroupKey !== null) {
      return false;
    }
    const trashItemIds = group.items.map((item) => item.itemId).filter((id) => id !== keepItemId);
    const expectedBlobs = group.items.map((item) => ({
      itemId: item.itemId,
      blobId: item.blobId,
    }));
    const { openSeq, sessionSeq, sessionId } = s;
    set((prev) => ({
      busyGroupKey: groupKey,
      cleanupError: null,
      error: null,
      loading: false,
      groupsReqSeq: prev.groupsReqSeq + 1,
    }));
    try {
      const res = await keepBestTrashRest(
        keepItemId,
        trashItemIds,
        expectedBlobs,
        creditSourceItemId,
        sessionId,
      );
      if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
        return false;
      }
      const active = isActive(get, openSeq, sessionSeq);
      invalidateAfterMutation([keepItemId, ...res.trashedIds], !active);
      if (!active) {
        return false;
      }
      set((prev) => ({
        busyGroupKey: null,
        cleanupGroupKey: null,
        cleanupGroupSnapshot: null,
        cleanupError: null,
        dirty: true,
        groupsReqSeq: prev.groupsReqSeq + 1,
        groups: prev.groups.filter((g) => g.groupKey !== groupKey),
        totalGroups: Math.max(0, prev.totalGroups - 1),
      }));
      notify(
        ja.nearDup.cleanupDoneToast(
          formatCount(res.trashedIds.length),
          formatCount(res.mergedTags),
          formatCount(res.mergedFolders),
        ),
      );
      flushPendingReload(get, set);
      return true;
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return false;
      }
      const msg = ja.nearDup.operationFailed(messageOf(error));
      set((prev) => ({
        busyGroupKey: null,
        cleanupError: prev.cleanupGroupSnapshot !== null ? msg : null,
        error: prev.cleanupGroupSnapshot !== null ? null : msg,
      }));
      flushPendingReload(get, set);
      return false;
    }
  },
}));

registerNearDupCloser(() => useNearDupStore.getState().closeNearDup());
onLibraryReset(() => useNearDupStore.getState().resetForLibrary());
// open 中（遅延ロード待機中を含む）は即座に onAnyJob を購読し、マウント前の phash 完了取りこぼしを防ぐ
let unsubPhashJobs: (() => void) | null = null;
useNearDupStore.subscribe((now, prev) => {
  if (now.open === prev.open) return;
  if (now.open && !unsubPhashJobs) {
    unsubPhashJobs = onAnyJob((ev) => useNearDupStore.getState().handlePhashJobEvent(ev));
  } else if (!now.open && unsubPhashJobs) {
    unsubPhashJobs();
    unsubPhashJobs = null;
  }
});
