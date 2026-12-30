/**
 * 類似画像整理オーバーレイ（M30。ADR-285）のストア。
 * - `sessionId` / `sessionSeq` / `openSeq` / 系統別 `reqSeq` でクロスライブラリ誤操作と遅延応答上書きを防ぐ。
 * - Triage / Font Compare と相互排他で開き、`onLibraryReset` で全状態を破棄する。
 * - `createSetUnit` / `keepBestTrashRest` 後は `itemCache` 無効化・`bumpRevision()`・`dirty = true` を設定し、
 *   閉じるときに裏のライブラリ一覧・サイドバー件数を再読込する。
 */

import { create } from 'zustand';

import { ja } from '../../i18n/ja';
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

interface NearDupState {
  open: boolean;
  threshold: NearDupThreshold;
  includeLowVar: boolean;
  status: NearDupStatusDto | null;
  groups: NearDupGroupDto[];
  totalGroups: number;
  truncated: boolean;
  loading: boolean;
  busyGroupKey: string | null;
  cleanupGroupKey: string | null;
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
  groups: [] as NearDupGroupDto[],
  totalGroups: 0,
  truncated: false,
  loading: false,
  busyGroupKey: null as string | null,
  cleanupGroupKey: null as string | null,
  error: null as string | null,
  dirty: false,
  openSeq: 0,
  statusReqSeq: 0,
  groupsReqSeq: 0,
  sessionSeq: 0,
  sessionId: null as number | null,
};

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
      groups: [],
      totalGroups: 0,
      truncated: false,
      loading: true,
      busyGroupKey: null,
      cleanupGroupKey: null,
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
      cleanupGroupKey: null,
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
    if (get().threshold === threshold && get().groups.length > 0) {
      return;
    }
    set({ threshold, cleanupGroupKey: null });
    if (get().open) {
      await get().loadGroups();
    }
  },

  setIncludeLowVar: async (includeLowVar) => {
    set({ includeLowVar, cleanupGroupKey: null });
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
    if (!s.open) {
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
    if (!group || s.busyGroupKey !== null) {
      if (!group) {
        set({ error: ja.nearDup.noItemsError });
      }
      return;
    }
    const { openSeq, sessionSeq, sessionId } = s;
    const itemIds = group.items.map((item) => item.itemId);
    const first = group.items[0];
    const unitName = ja.nearDup.defaultUnitName(first?.title || first?.originalName || '');
    set({ busyGroupKey: groupKey, error: null });
    try {
      const unitId = await createSetUnit(unitName, itemIds, sessionId);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      invalidateItems(itemIds);
      invalidateUnits([unitId]);
      bumpRevision();
      set((prev) => ({
        busyGroupKey: null,
        dirty: true,
        groups: prev.groups.map((g) =>
          g.groupKey === groupKey
            ? {
                ...g,
                items: g.items.map((item) => ({ ...item, unitId })),
              }
            : g,
        ),
      }));
      notify(ja.nearDup.unitCreatedToast(formatCount(itemIds.length)));
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      const msg = messageOf(error);
      set({ busyGroupKey: null, error: ja.nearDup.operationFailed(msg) });
    }
  },

  dismissGroup: async (groupKey) => {
    const s = get();
    const group = s.groups.find((g) => g.groupKey === groupKey);
    if (!group || s.busyGroupKey !== null) {
      return;
    }
    const { openSeq, sessionSeq, sessionId } = s;
    set({ busyGroupKey: groupKey, error: null });
    try {
      await dismissNearDupGroup(group.blobIds, sessionId);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      set((prev) => ({
        busyGroupKey: null,
        groups: prev.groups.filter((g) => g.groupKey !== groupKey),
        totalGroups: Math.max(0, prev.totalGroups - 1),
      }));
      notify(ja.nearDup.dismissedToast);
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      set({ busyGroupKey: null, error: ja.nearDup.operationFailed(messageOf(error)) });
    }
  },

  openCleanupDialog: (groupKey) => {
    set({ cleanupGroupKey: groupKey, error: null });
  },

  closeCleanupDialog: () => {
    set({ cleanupGroupKey: null });
  },

  executeCleanup: async (groupKey, keepItemId, creditSourceItemId) => {
    const s = get();
    const group = s.groups.find((g) => g.groupKey === groupKey);
    if (!group || s.busyGroupKey !== null) {
      return false;
    }
    const trashItemIds = group.items.map((item) => item.itemId).filter((id) => id !== keepItemId);
    const { openSeq, sessionSeq, sessionId } = s;
    set({ busyGroupKey: groupKey, error: null });
    try {
      const res = await keepBestTrashRest(keepItemId, trashItemIds, creditSourceItemId, sessionId);
      if (!isActive(get, openSeq, sessionSeq)) {
        return false;
      }
      invalidateItems([keepItemId, ...res.trashedIds]);
      const affectedUnits = Array.from(
        new Set(group.items.map((item) => item.unitId).filter((u): u is number => u !== null)),
      );
      if (affectedUnits.length > 0) {
        invalidateUnits(affectedUnits);
      }
      bumpRevision();
      set((prev) => ({
        busyGroupKey: null,
        cleanupGroupKey: null,
        dirty: true,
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
      return true;
    } catch (error) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return false;
      }
      set({ busyGroupKey: null, error: ja.nearDup.operationFailed(messageOf(error)) });
      return false;
    }
  },
}));

registerNearDupCloser(() => {
  useNearDupStore.getState().closeNearDup();
});

onLibraryReset(() => {
  useNearDupStore.getState().resetForLibrary();
});
