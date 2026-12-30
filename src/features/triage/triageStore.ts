import { create } from 'zustand';

import { ja } from '../../i18n/ja';
import { createFolder, setItemFolders } from '../../ipc/folders';
import {
  getItemDetail,
  type ItemDetailDto,
  isUnitEntry,
  restoreItems,
  trashItems,
  triageSnapshot,
  type TriageScopeDto,
  updateEntries,
} from '../../ipc/items';
import { isIpcError } from '../../ipc/result';
import { tagLabel } from '../../ipc/tags';
import { invalidateItems, requestItems } from '../../stores/itemCache';
import { onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { canEdit, openEditor } from '../editor/editorKinds';

/** トリアージ（未整理の仕分け）の対象プリセット（M28-1）。 */
export type TriagePreset = TriageScopeDto | 'current';

export const TRIAGE_PRESETS: readonly TriagePreset[] = [
  'unsorted',
  'untagged',
  'unrated',
  'unfoldered',
  'current',
];

export type TriagePhase = 'idle' | 'loading' | 'ready' | 'done' | 'error';
export type TriageDetailStatus = 'idle' | 'loading' | 'ready' | 'missing' | 'error';
export type TriagePopover = 'none' | 'tags' | 'folders';

const AUTO_ADVANCE_STORAGE_KEY = 'kura.triage.autoAdvance';

function loadAutoAdvance(): boolean {
  try {
    return localStorage.getItem(AUTO_ADVANCE_STORAGE_KEY) === 'true';
  } catch {
    return false;
  }
}

function saveAutoAdvance(value: boolean): void {
  try {
    localStorage.setItem(AUTO_ADVANCE_STORAGE_KEY, String(value));
  } catch {
    // localStorage が使えなくてもセッション内では動作する
  }
}

function uniqueItemIds(ids: readonly number[]): number[] {
  const seen = new Set<number>();
  const out: number[] = [];
  for (const id of ids) {
    if (!isUnitEntry(id) && !seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  }
  return out;
}

function withoutId(ids: readonly number[], target: number): number[] {
  return ids.includes(target) ? ids.filter((id) => id !== target) : [...ids];
}

function withId(ids: readonly number[], target: number): number[] {
  return ids.includes(target) ? [...ids] : [...ids, target];
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

interface TriageState {
  open: boolean;
  preset: TriagePreset;
  phase: TriagePhase;
  error: string | null;
  /** 開始時に固定したスナップショット（裏の一覧の再読込で並べ替えない）。 */
  queue: number[];
  /** 「現在の表示」を選んだときに使う開始時点のアイテム ID 列。 */
  currentQueue: number[];
  total: number;
  truncated: boolean;
  index: number;
  reviewedIds: number[];
  skippedIds: number[];
  trashedIds: number[];
  detail: ItemDetailDto | null;
  detailStatus: TriageDetailStatus;
  popover: TriagePopover;
  busy: boolean;
  dirty: boolean;
  autoAdvanceOnRate: boolean;
  /** 開始・プリセット変更・終了・ライブラリ切替のたびに増える単調連番。 */
  openSeq: number;
  /** 詳細読込のたびに増える単調連番。 */
  detailSeq: number;
  /** 開始時点のライブラリ連番（切替後の遅延応答・古いトースト取り消しを抑止）。 */
  sessionSeq: number;

  openTriage: (preset?: TriagePreset, currentIds?: readonly number[]) => Promise<void>;
  switchPreset: (preset: TriagePreset) => Promise<void>;
  closeTriage: () => void;
  resetForLibrary: () => void;
  setPopover: (popover: TriagePopover) => void;
  toggleAutoAdvance: () => void;
  retrySkipped: () => Promise<void>;
  skipAndNext: () => Promise<void>;
  stepBack: () => Promise<void>;
  rateItem: (rating: number) => Promise<void>;
  toggleFavorite: () => Promise<void>;
  addTag: (name: string) => Promise<void>;
  removeTag: (tagId: number) => Promise<void>;
  toggleFolder: (folderId: number, currentlyIn: boolean, folderName: string) => Promise<void>;
  createAndAssignFolder: (name: string) => Promise<void>;
  trashCurrent: () => Promise<void>;
  openCurrentInEditor: () => void;
}

const INITIAL_STATE = {
  open: false,
  preset: 'unsorted' as TriagePreset,
  phase: 'idle' as TriagePhase,
  error: null as string | null,
  queue: [] as number[],
  currentQueue: [] as number[],
  total: 0,
  truncated: false,
  index: 0,
  reviewedIds: [] as number[],
  skippedIds: [] as number[],
  trashedIds: [] as number[],
  detail: null as ItemDetailDto | null,
  detailStatus: 'idle' as TriageDetailStatus,
  popover: 'none' as TriagePopover,
  busy: false,
  dirty: false,
  openSeq: 0,
  detailSeq: 0,
  sessionSeq: 0,
};

/** ライブラリ切替・プリセット変更・終了を経ていない有効なセッションか。 */
function isActive(
  get: () => TriageState,
  expectedOpenSeq: number,
  expectedSessionSeq: number,
): boolean {
  const s = get();
  return (
    s.open &&
    s.openSeq === expectedOpenSeq &&
    s.sessionSeq === expectedSessionSeq &&
    useLibraryStore.getState().sessionSeq === expectedSessionSeq
  );
}

/** 変更後のメタデータ・サイドバー件数を静かに更新する（`queue` は一切変更しない）。 */
function syncAfterMutation(itemId: number): void {
  invalidateItems([itemId]);
  bumpRevision();
  void useSidebarStore.getState().load();
  void useLibraryStore.getState().refresh();
}

/**
 * 取り消し（ADR-117：直前 1 操作だけの知らせ「元に戻す」）の共通処理。
 * ライブラリ切替後の古いトーストは何もしない。
 */
async function runUndo(
  get: () => TriageState,
  capturedSessionSeq: number,
  itemId: number,
  revert: () => Promise<void>,
  restoredMessage?: string,
  revealInQueue = false,
): Promise<void> {
  if (useLibraryStore.getState().sessionSeq !== capturedSessionSeq) {
    return;
  }
  try {
    await revert();
    if (useLibraryStore.getState().sessionSeq !== capturedSessionSeq) {
      return;
    }
    syncAfterMutation(itemId);
    if (restoredMessage) {
      notify(restoredMessage);
    }
    const state = get();
    if (!state.open) {
      void useLibraryStore.getState().loadList();
      return;
    }
    if (state.sessionSeq !== capturedSessionSeq) {
      return;
    }
    const queueIndex = state.queue.indexOf(itemId);
    if (revealInQueue && queueIndex >= 0) {
      useTriageStore.setState({
        trashedIds: withoutId(state.trashedIds, itemId),
        index: queueIndex,
        phase: 'ready',
        popover: 'none',
        dirty: true,
      });
      await loadDetailAt(get, queueIndex, state.openSeq, capturedSessionSeq);
      return;
    }
    if (state.queue[state.index] === itemId && state.phase === 'ready') {
      await loadDetailAt(get, state.index, state.openSeq, capturedSessionSeq);
    }
  } catch (error) {
    console.warn('操作を元に戻せませんでした', error);
    notify(ja.common.failed(messageOf(error)));
  }
}

async function loadDetailAt(
  get: () => TriageState,
  index: number,
  expectedOpenSeq: number,
  expectedSessionSeq: number,
): Promise<void> {
  const itemId = get().queue[index];
  if (itemId === undefined) {
    if (isActive(get, expectedOpenSeq, expectedSessionSeq)) {
      useTriageStore.setState({ phase: 'done', detail: null, detailStatus: 'idle' });
    }
    return;
  }
  const detailSeq = get().detailSeq + 1;
  useTriageStore.setState({
    detailSeq,
    detail: null,
    detailStatus: 'loading',
    error: null,
  });
  // 次の項目の概要を先読みする（queue は変えない）
  const nextId = get().queue[index + 1];
  if (nextId !== undefined) {
    requestItems([nextId]);
  }
  try {
    const detail = await getItemDetail(itemId);
    if (!isActive(get, expectedOpenSeq, expectedSessionSeq) || get().detailSeq !== detailSeq) {
      return;
    }
    useTriageStore.setState({ detail, detailStatus: 'ready', error: null });
  } catch (error) {
    if (!isActive(get, expectedOpenSeq, expectedSessionSeq) || get().detailSeq !== detailSeq) {
      return;
    }
    if (isIpcError(error, 'NotFound')) {
      useTriageStore.setState({ detail: null, detailStatus: 'missing', error: null });
    } else {
      console.warn('トリアージの項目を読めませんでした', error);
      useTriageStore.setState({
        detail: null,
        detailStatus: 'error',
        error: messageOf(error),
      });
    }
  }
}

async function loadPresetQueue(
  get: () => TriageState,
  preset: TriagePreset,
  openSeq: number,
  sessionSeq: number,
): Promise<void> {
  if (preset === 'current') {
    const queue = get().currentQueue;
    if (!isActive(get, openSeq, sessionSeq)) {
      return;
    }
    if (queue.length === 0) {
      useTriageStore.setState({
        queue: [],
        total: 0,
        truncated: false,
        index: 0,
        phase: 'done',
        detail: null,
        detailStatus: 'idle',
      });
      return;
    }
    useTriageStore.setState({
      queue,
      total: queue.length,
      truncated: false,
      index: 0,
      phase: 'ready',
    });
    await loadDetailAt(get, 0, openSeq, sessionSeq);
    return;
  }

  const sessionId = useLibraryStore.getState().info?.sessionId;
  if (sessionId === undefined) {
    if (isActive(get, openSeq, sessionSeq)) {
      useTriageStore.setState({ phase: 'error', error: ja.triage.errorTitle });
    }
    return;
  }
  try {
    const snapshot = await triageSnapshot(sessionId, preset);
    if (!isActive(get, openSeq, sessionSeq)) {
      return;
    }
    const queue = uniqueItemIds(snapshot.ids);
    if (queue.length === 0) {
      useTriageStore.setState({
        queue: [],
        total: snapshot.total,
        truncated: snapshot.truncated,
        index: 0,
        phase: 'done',
        detail: null,
        detailStatus: 'idle',
      });
      return;
    }
    useTriageStore.setState({
      queue,
      total: snapshot.total,
      truncated: snapshot.truncated,
      index: 0,
      phase: 'ready',
    });
    await loadDetailAt(get, 0, openSeq, sessionSeq);
  } catch (error) {
    if (!isActive(get, openSeq, sessionSeq)) {
      return;
    }
    console.warn('トリアージの一覧を取得できませんでした', error);
    useTriageStore.setState({
      phase: 'error',
      error: messageOf(error),
      queue: [],
      total: 0,
      truncated: false,
    });
  }
}

export const useTriageStore = create<TriageState>((set, get) => ({
  ...INITIAL_STATE,
  autoAdvanceOnRate: loadAutoAdvance(),

  openTriage: async (preset = 'unsorted', currentIds) => {
    useViewStore.getState().setQuickLook(false);
    const sessionSeq = useLibraryStore.getState().sessionSeq;
    const sourceIds = currentIds ?? Array.from(useLibraryStore.getState().list?.ids ?? []);
    const currentQueue = uniqueItemIds(sourceIds);
    const openSeq = get().openSeq + 1;
    set({
      ...INITIAL_STATE,
      open: true,
      preset,
      phase: 'loading',
      currentQueue,
      openSeq,
      sessionSeq,
      autoAdvanceOnRate: get().autoAdvanceOnRate,
    });
    await loadPresetQueue(get, preset, openSeq, sessionSeq);
  },

  switchPreset: async (preset) => {
    const state = get();
    if (!state.open || state.busy) {
      return;
    }
    const openSeq = state.openSeq + 1;
    const sessionSeq = state.sessionSeq;
    set({
      preset,
      phase: 'loading',
      error: null,
      queue: [],
      total: 0,
      truncated: false,
      index: 0,
      reviewedIds: [],
      skippedIds: [],
      trashedIds: [],
      detail: null,
      detailStatus: 'idle',
      popover: 'none',
      openSeq,
    });
    await loadPresetQueue(get, preset, openSeq, sessionSeq);
  },

  closeTriage: () => {
    const state = get();
    if (!state.open) {
      return;
    }
    const wasDirty = state.dirty;
    set({
      ...INITIAL_STATE,
      openSeq: state.openSeq + 1,
      autoAdvanceOnRate: state.autoAdvanceOnRate,
    });
    if (wasDirty) {
      void useSidebarStore.getState().load();
      void useLibraryStore.getState().loadList();
    }
  },

  resetForLibrary: () => {
    const state = get();
    set({
      ...INITIAL_STATE,
      openSeq: state.openSeq + 1,
      autoAdvanceOnRate: state.autoAdvanceOnRate,
    });
  },

  setPopover: (popover) => {
    if (get().open) {
      set({ popover });
    }
  },

  toggleAutoAdvance: () => {
    const next = !get().autoAdvanceOnRate;
    saveAutoAdvance(next);
    set({ autoAdvanceOnRate: next });
  },

  retrySkipped: async () => {
    const state = get();
    if (!state.open || state.busy || state.skippedIds.length === 0) {
      return;
    }
    const queue = [...state.skippedIds];
    const openSeq = state.openSeq + 1;
    const sessionSeq = state.sessionSeq;
    set({
      queue,
      total: queue.length,
      truncated: false,
      index: 0,
      phase: 'ready',
      error: null,
      reviewedIds: [],
      skippedIds: [],
      trashedIds: [],
      popover: 'none',
      openSeq,
    });
    await loadDetailAt(get, 0, openSeq, sessionSeq);
  },

  skipAndNext: async () => {
    const state = get();
    if (!state.open || state.phase !== 'ready' || state.busy) {
      return;
    }
    const itemId = state.queue[state.index];
    const skippedIds =
      itemId !== undefined &&
      !state.reviewedIds.includes(itemId) &&
      !state.trashedIds.includes(itemId)
        ? withId(state.skippedIds, itemId)
        : state.skippedIds;
    const nextIndex = state.index + 1;
    if (nextIndex >= state.queue.length) {
      set({ skippedIds, index: state.queue.length, phase: 'done', popover: 'none' });
      return;
    }
    set({ skippedIds, index: nextIndex, popover: 'none' });
    await loadDetailAt(get, nextIndex, state.openSeq, state.sessionSeq);
  },

  stepBack: async () => {
    const state = get();
    if (!state.open || state.busy || state.queue.length === 0) {
      return;
    }
    const prevIndex =
      state.phase === 'done' ? state.queue.length - 1 : state.index > 0 ? state.index - 1 : -1;
    if (prevIndex < 0) {
      return;
    }
    set({ index: prevIndex, phase: 'ready', popover: 'none' });
    await loadDetailAt(get, prevIndex, state.openSeq, state.sessionSeq);
  },

  rateItem: async (rating) => {
    const state = get();
    if (!state.open || state.phase !== 'ready' || state.busy || !state.detail) {
      return;
    }
    const itemId = state.detail.item.id;
    const prevRating = state.detail.item.rating;
    if (rating === prevRating) {
      if (state.autoAdvanceOnRate) {
        await get().skipAndNext();
      }
      return;
    }
    const { openSeq, sessionSeq, autoAdvanceOnRate } = state;
    set({ busy: true });
    try {
      await updateEntries([itemId], { rating });
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      syncAfterMutation(itemId);
      const cur = get();
      const reviewedIds = withId(cur.reviewedIds, itemId);
      const skippedIds = withoutId(cur.skippedIds, itemId);
      const updatedDetail =
        cur.detail && cur.detail.item.id === itemId
          ? { ...cur.detail, item: { ...cur.detail.item, rating } }
          : cur.detail;
      set({
        busy: false,
        dirty: true,
        reviewedIds,
        skippedIds,
        detail: updatedDetail,
      });
      notify(ja.triage.noticeRated(rating), {
        label: ja.triage.undo,
        run: () => {
          void runUndo(get, sessionSeq, itemId, async () => {
            await updateEntries([itemId], { rating: prevRating });
          });
        },
      });
      if (autoAdvanceOnRate && isActive(get, openSeq, sessionSeq)) {
        const nextIndex = get().index + 1;
        if (nextIndex >= get().queue.length) {
          set({ index: get().queue.length, phase: 'done', popover: 'none' });
        } else {
          set({ index: nextIndex, popover: 'none' });
          await loadDetailAt(get, nextIndex, openSeq, sessionSeq);
        }
      }
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
        notify(ja.common.failed(messageOf(error)));
      }
    }
  },

  toggleFavorite: async () => {
    const state = get();
    if (!state.open || state.phase !== 'ready' || state.busy || !state.detail) {
      return;
    }
    const favName = ja.triage.favoriteTag;
    const existing = state.detail.tags.find((tag) => tag.namespace === '' && tag.name === favName);
    if (existing) {
      await get().removeTag(existing.id);
    } else {
      await mutateAddTag(set, get, favName, true);
    }
  },

  addTag: async (name) => {
    const trimmed = name.trim();
    if (!trimmed) {
      return;
    }
    await mutateAddTag(set, get, trimmed, false);
  },

  removeTag: async (tagId) => {
    const state = get();
    if (!state.open || state.phase !== 'ready' || state.busy || !state.detail) {
      return;
    }
    const itemId = state.detail.item.id;
    const target = state.detail.tags.find((tag) => tag.id === tagId);
    if (!target) {
      return;
    }
    const label = tagLabel(target);
    const isFav = target.namespace === '' && target.name === ja.triage.favoriteTag;
    const { openSeq, sessionSeq } = state;
    set({ busy: true });
    try {
      await updateEntries([itemId], { removeTags: [tagId] });
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      syncAfterMutation(itemId);
      const nextDetail = await getItemDetail(itemId);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      const cur = get();
      set({
        busy: false,
        dirty: true,
        detail: nextDetail,
        detailStatus: 'ready',
        reviewedIds: withId(cur.reviewedIds, itemId),
        skippedIds: withoutId(cur.skippedIds, itemId),
      });
      notify(isFav ? ja.triage.noticeFavoriteRemoved : ja.triage.noticeTagRemoved(label), {
        label: ja.triage.undo,
        run: () => {
          void runUndo(get, sessionSeq, itemId, async () => {
            await updateEntries([itemId], { addTags: [label] });
          });
        },
      });
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
        notify(ja.common.failed(messageOf(error)));
      }
    }
  },

  toggleFolder: async (folderId, currentlyIn, folderName) => {
    const state = get();
    if (!state.open || state.phase !== 'ready' || state.busy || !state.detail) {
      return;
    }
    const itemId = state.detail.item.id;
    const { openSeq, sessionSeq } = state;
    set({ busy: true });
    try {
      await setItemFolders([itemId], currentlyIn ? [] : [folderId], currentlyIn ? [folderId] : []);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      syncAfterMutation(itemId);
      const nextDetail = await getItemDetail(itemId);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      const cur = get();
      set({
        busy: false,
        dirty: true,
        detail: nextDetail,
        detailStatus: 'ready',
        reviewedIds: withId(cur.reviewedIds, itemId),
        skippedIds: withoutId(cur.skippedIds, itemId),
      });
      notify(
        currentlyIn
          ? ja.triage.noticeFolderRemoved(folderName)
          : ja.triage.noticeFolderAdded(folderName),
        {
          label: ja.triage.undo,
          run: () => {
            void runUndo(get, sessionSeq, itemId, async () => {
              await setItemFolders(
                [itemId],
                currentlyIn ? [folderId] : [],
                currentlyIn ? [] : [folderId],
              );
            });
          },
        },
      );
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
        notify(ja.common.failed(messageOf(error)));
      }
    }
  },

  createAndAssignFolder: async (name) => {
    const trimmed = name.trim();
    const state = get();
    if (!trimmed || !state.open || state.phase !== 'ready' || state.busy || !state.detail) {
      return;
    }
    const itemId = state.detail.item.id;
    const { openSeq, sessionSeq } = state;
    set({ busy: true });
    try {
      const folderId = await createFolder(null, trimmed);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      await setItemFolders([itemId], [folderId], []);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      syncAfterMutation(itemId);
      const nextDetail = await getItemDetail(itemId);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      const cur = get();
      set({
        busy: false,
        dirty: true,
        detail: nextDetail,
        detailStatus: 'ready',
        reviewedIds: withId(cur.reviewedIds, itemId),
        skippedIds: withoutId(cur.skippedIds, itemId),
      });
      notify(ja.triage.noticeFolderAdded(trimmed), {
        label: ja.triage.undo,
        run: () => {
          void runUndo(get, sessionSeq, itemId, async () => {
            await setItemFolders([itemId], [], [folderId]);
          });
        },
      });
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
        notify(ja.common.failed(messageOf(error)));
      }
    }
  },

  trashCurrent: async () => {
    const state = get();
    if (!state.open || state.phase !== 'ready' || state.busy) {
      return;
    }
    const itemId = state.queue[state.index];
    if (itemId === undefined) {
      return;
    }
    const { openSeq, sessionSeq } = state;
    set({ busy: true, popover: 'none' });
    try {
      await trashItems([itemId]);
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      syncAfterMutation(itemId);
      const cur = get();
      const trashedIds = withId(cur.trashedIds, itemId);
      const reviewedIds = withoutId(cur.reviewedIds, itemId);
      const skippedIds = withoutId(cur.skippedIds, itemId);
      const nextIndex = cur.index + 1;
      notify(ja.triage.noticeTrashed, {
        label: ja.triage.undo,
        run: () => {
          void runUndo(
            get,
            sessionSeq,
            itemId,
            async () => {
              await restoreItems([itemId]);
            },
            ja.triage.noticeRestored,
            true,
          );
        },
      });
      if (nextIndex >= cur.queue.length) {
        set({
          busy: false,
          dirty: true,
          trashedIds,
          reviewedIds,
          skippedIds,
          index: cur.queue.length,
          phase: 'done',
          detail: null,
          detailStatus: 'idle',
        });
        return;
      }
      set({
        busy: false,
        dirty: true,
        trashedIds,
        reviewedIds,
        skippedIds,
        index: nextIndex,
      });
      await loadDetailAt(get, nextIndex, openSeq, sessionSeq);
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
        notify(ja.common.failed(messageOf(error)));
      }
    }
  },

  openCurrentInEditor: () => {
    const state = get();
    if (!state.open || state.phase !== 'ready' || !state.detail) {
      return;
    }
    if (state.detail.trashedAt !== null || !canEdit(state.detail.item)) {
      return;
    }
    const item = state.detail.item;
    get().closeTriage();
    void openEditor(item);
  },
}));

async function mutateAddTag(
  set: (partial: Partial<TriageState>) => void,
  get: () => TriageState,
  tagName: string,
  isFavorite: boolean,
): Promise<void> {
  const state = get();
  if (!state.open || state.phase !== 'ready' || state.busy || !state.detail) {
    return;
  }
  const itemId = state.detail.item.id;
  const prevTagIds = new Set(state.detail.tags.map((tag) => tag.id));
  const { openSeq, sessionSeq } = state;
  set({ busy: true });
  try {
    await updateEntries([itemId], { addTags: [tagName] });
    if (!isActive(get, openSeq, sessionSeq)) {
      return;
    }
    syncAfterMutation(itemId);
    const nextDetail = await getItemDetail(itemId);
    if (!isActive(get, openSeq, sessionSeq)) {
      return;
    }
    const added = nextDetail.tags.find((tag) => !prevTagIds.has(tag.id));
    const cur = get();
    set({
      busy: false,
      dirty: true,
      detail: nextDetail,
      detailStatus: 'ready',
      reviewedIds: withId(cur.reviewedIds, itemId),
      skippedIds: withoutId(cur.skippedIds, itemId),
    });
    if (added) {
      const addedId = added.id;
      const addedLabel = tagLabel(added);
      notify(isFavorite ? ja.triage.noticeFavoriteAdded : ja.triage.noticeTagAdded(addedLabel), {
        label: ja.triage.undo,
        run: () => {
          void runUndo(get, sessionSeq, itemId, async () => {
            await updateEntries([itemId], { removeTags: [addedId] });
          });
        },
      });
    }
  } catch (error) {
    if (isActive(get, openSeq, sessionSeq)) {
      set({ busy: false });
      notify(ja.common.failed(messageOf(error)));
    }
  }
}

onLibraryReset(() => {
  useTriageStore.getState().resetForLibrary();
});
