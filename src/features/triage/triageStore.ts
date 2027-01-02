import { create } from 'zustand';
import { jaApp as jaA } from '../../i18n/ja/app';
import { jaLibrary as jaL } from '../../i18n/ja/library';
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
import { resolveTag, tagLabel, type TagRefDto } from '../../ipc/tags';
import { invalidateItems, invalidateUnits, requestItems } from '../../stores/itemCache';
import { onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { audioRuntime } from '../asset/audioRuntime';
import { stopAudition } from '../asset/auditionStore';
import { canEdit, openEditor } from '../editor/editorKinds';
import { registerTriageCloser, useFontCompareStore } from '../fontCompare/fontCompareStore';
import { closeNearDupIfOpen, registerNearDupPeerClosers } from '../nearDup/nearDupStore';
import { expandEntries } from '../library/actions';
import { isLibraryListVisible } from '../library/useLibraryKeys';
import { playerController } from '../player/playerActions';
import { usePlayerStore } from '../player/playerStore';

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

/** ゴミ箱以外の通常ライブラリ一覧画面が表示されているか（「現在の表示」プリセットの有効条件）。 */
export function canUseCurrentPreset(): boolean {
  const view = useViewStore.getState();
  return isLibraryListVisible(view) && view.view.kind !== 'trash';
}

/** お気に入りタグ（エイリアス経由で解決した正規 ID を含む）が項目に付いていれば返す。 */
export function findFavoriteTag(
  detail: ItemDetailDto | null,
  favoriteTagId: number | null,
): TagRefDto | null {
  if (!detail) {
    return null;
  }
  if (favoriteTagId !== null) {
    const byId = detail.tags.find((tag) => tag.id === favoriteTagId);
    if (byId) {
      return byId;
    }
  }
  const favName = jaL.triage.favoriteTag;
  return detail.tags.find((tag) => tag.namespace === '' && tag.name === favName) ?? null;
}

async function resolveFavoriteTagId(sessionId: number | null): Promise<number | null> {
  try {
    return await resolveTag(jaL.triage.favoriteTag, sessionId);
  } catch {
    return null;
  }
}

interface PriorProgress {
  wasReviewed: boolean;
  wasSkipped: boolean;
  wasTrashed: boolean;
}

function captureProgress(state: TriageState, itemId: number): PriorProgress {
  return {
    wasReviewed: state.reviewedIds.includes(itemId),
    wasSkipped: state.skippedIds.includes(itemId),
    wasTrashed: state.trashedIds.includes(itemId),
  };
}

function restoreProgress(
  state: TriageState,
  itemId: number,
  prior: PriorProgress,
): Pick<TriageState, 'reviewedIds' | 'skippedIds' | 'trashedIds'> {
  return {
    reviewedIds: prior.wasReviewed
      ? withId(state.reviewedIds, itemId)
      : withoutId(state.reviewedIds, itemId),
    skippedIds: prior.wasSkipped
      ? withId(state.skippedIds, itemId)
      : withoutId(state.skippedIds, itemId),
    trashedIds: prior.wasTrashed
      ? withId(state.trashedIds, itemId)
      : withoutId(state.trashedIds, itemId),
  };
}

interface TriageState {
  open: boolean;
  preset: TriagePreset;
  phase: TriagePhase;
  error: string | null;
  /** 開始時に固定したスナップショット（バックグラウンドの一覧の再読込で並べ替えない）。 */
  queue: number[];
  /** 「現在の表示」の開始時点の元エントリ列（折りたたみユニット展開前）。 */
  currentSourceIds: number[];
  /** 展開済みの「現在の表示」キュー。 */
  currentQueue: number[] | null;
  /** ゴミ箱以外の通常ライブラリ一覧から開いたか。 */
  currentAvailable: boolean;
  /** 「お気に入り」またはそのエイリアスから解決した正規タグ ID。 */
  favoriteTagId: number | null;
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
  /** 開始時点の Rust 側セッション ID（クロスライブラリ書き込み防御）。 */
  sessionId: number | null;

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
  restoreCurrent: () => Promise<void>;
  openCurrentInEditor: () => void;
}

const INITIAL_STATE = {
  open: false,
  preset: 'unsorted' as TriagePreset,
  phase: 'idle' as TriagePhase,
  error: null as string | null,
  queue: [] as number[],
  currentSourceIds: [] as number[],
  currentQueue: null as number[] | null,
  currentAvailable: false,
  favoriteTagId: null as number | null,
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
  sessionId: null as number | null,
};

/** トリアージ外から押されたトースト Undo も含めて同時実行を防ぐ単調トークンロック。 */
let nextUndoToken = 0;
let activeUndoToken: number | null = null;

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

/** 変更後のメタデータ・ユニット概要キャッシュ・サイドバー件数を静かに更新する（`queue` は変えない）。 */
function syncAfterMutation(itemId: number, closedAfterWrite: boolean): void {
  invalidateItems([itemId]);
  invalidateUnits();
  bumpRevision();
  void useSidebarStore.getState().load();
  if (closedAfterWrite) {
    void useLibraryStore.getState().loadList();
  } else {
    void useLibraryStore.getState().refresh();
  }
}

/** 操作可能な通常アイテム（読込完了・ゴミ箱外）か。 */
function readyActiveDetail(state: TriageState): ItemDetailDto | null {
  if (
    !state.open ||
    state.phase !== 'ready' ||
    state.busy ||
    state.detailStatus !== 'ready' ||
    !state.detail ||
    state.detail.trashedAt !== null
  ) {
    return null;
  }
  return state.detail;
}

interface UndoOptions {
  sessionSeq: number;
  openSeq: number;
  itemId: number;
  prior: PriorProgress;
  matchesExpected: (current: ItemDetailDto) => boolean;
  revert: () => Promise<void>;
  restoredMessage?: string;
  revealInQueue?: boolean;
}

/**
 * 取り消し（ADR-117：直前 1 操作だけの通知「元に戻す」）の共通処理。
 * - `undoInFlight` と `busy` で直列化する。
 * - 実行前に最新詳細を取得し、別操作で上書きされていたら中止する。
 * - ライブラリ切替後の古いトーストは何もしない。
 */
async function runUndo(get: () => TriageState, opts: UndoOptions): Promise<void> {
  if (activeUndoToken !== null || useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
    return;
  }
  const before = get();
  const lockedOverlay =
    before.open && before.sessionSeq === opts.sessionSeq && before.openSeq === opts.openSeq;
  if (lockedOverlay && before.busy) {
    return;
  }
  const myToken = ++nextUndoToken;
  activeUndoToken = myToken;
  if (lockedOverlay) {
    useTriageStore.setState({ busy: true });
  }
  const releaseBusyIfSame = () => {
    const cur = get();
    if (
      lockedOverlay &&
      cur.open &&
      cur.sessionSeq === opts.sessionSeq &&
      cur.openSeq === opts.openSeq
    ) {
      useTriageStore.setState({ busy: false });
    }
  };
  try {
    const current = await getItemDetail(opts.itemId);
    if (useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
      releaseBusyIfSame();
      return;
    }
    if (!opts.matchesExpected(current)) {
      releaseBusyIfSame();
      notify(jaL.triage.noticeUndoSkipped);
      return;
    }
    await opts.revert();
    if (useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
      releaseBusyIfSame();
      return;
    }
    releaseBusyIfSame();
    syncAfterMutation(opts.itemId, !get().open);
    if (opts.restoredMessage) {
      notify(opts.restoredMessage);
    }
    const state = get();
    if (!state.open || state.sessionSeq !== opts.sessionSeq) {
      return;
    }
    if (state.openSeq !== opts.openSeq) {
      useTriageStore.setState({ dirty: true });
      if (state.queue[state.index] === opts.itemId && state.phase === 'ready') {
        await loadDetailAt(get, state.index, state.openSeq, opts.sessionSeq);
      }
      return;
    }
    const progress = restoreProgress(state, opts.itemId, opts.prior);
    const queueIndex = state.queue.indexOf(opts.itemId);
    if (opts.revealInQueue && queueIndex >= 0) {
      useTriageStore.setState({
        ...progress,
        index: queueIndex,
        phase: 'ready',
        popover: 'none',
        dirty: true,
      });
      await loadDetailAt(get, queueIndex, opts.openSeq, opts.sessionSeq);
      return;
    }
    useTriageStore.setState({ ...progress, dirty: true });
    if (state.queue[state.index] === opts.itemId && state.phase === 'ready') {
      await loadDetailAt(get, state.index, opts.openSeq, opts.sessionSeq);
    }
  } catch (error) {
    releaseBusyIfSame();
    if (useLibraryStore.getState().sessionSeq === opts.sessionSeq) {
      console.warn('操作を元に戻せませんでした', error);
      notify(jaA.common.failed(messageOf(error)));
    }
  } finally {
    if (activeUndoToken === myToken) {
      activeUndoToken = null;
    }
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
    const state = get();
    if (!state.currentAvailable) {
      if (isActive(get, openSeq, sessionSeq)) {
        useTriageStore.setState({
          queue: [],
          total: 0,
          truncated: false,
          index: 0,
          phase: 'done',
          detail: null,
          detailStatus: 'idle',
        });
      }
      return;
    }
    let queue = state.currentQueue;
    if (queue === null) {
      try {
        const expanded = state.currentSourceIds.some(isUnitEntry)
          ? await expandEntries(state.currentSourceIds)
          : state.currentSourceIds;
        if (!isActive(get, openSeq, sessionSeq)) {
          return;
        }
        queue = uniqueItemIds(expanded);
        useTriageStore.setState({ currentQueue: queue });
      } catch (error) {
        if (!isActive(get, openSeq, sessionSeq)) {
          return;
        }
        console.warn('ユニットを展開できませんでした', error);
        useTriageStore.setState({
          phase: 'error',
          error: messageOf(error),
          queue: [],
          total: 0,
          truncated: false,
        });
        return;
      }
    }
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

  const sessionId = get().sessionId;
  if (sessionId === null) {
    if (isActive(get, openSeq, sessionSeq)) {
      useTriageStore.setState({ phase: 'error', error: jaL.triage.errorTitle });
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

  openTriage: async (requestedPreset = 'unsorted', currentIds) => {
    useFontCompareStore.getState().closeCompare();
    closeNearDupIfOpen();
    useViewStore.getState().setQuickLook(false);
    // 背景の再生系（MiniPlayer・ループ試聴・効果音）を停止してから開く
    const player = usePlayerStore.getState();
    if (player.active && player.snapshot.playing) {
      playerController().pause();
    }
    stopAudition();
    audioRuntime().sfx.stop();

    const lib = useLibraryStore.getState();
    const sessionSeq = lib.sessionSeq;
    const sessionId = lib.info?.sessionId ?? null;
    const currentAvailable = canUseCurrentPreset();
    const preset: TriagePreset =
      requestedPreset === 'current' && !currentAvailable ? 'unsorted' : requestedPreset;
    const currentSourceIds = currentAvailable ? Array.from(currentIds ?? lib.list?.ids ?? []) : [];
    const openSeq = get().openSeq + 1;
    set({
      ...INITIAL_STATE,
      open: true,
      preset,
      phase: 'loading',
      currentSourceIds,
      currentQueue: currentAvailable ? null : [],
      currentAvailable,
      openSeq,
      sessionSeq,
      sessionId,
      autoAdvanceOnRate: get().autoAdvanceOnRate,
    });
    const favPromise = resolveFavoriteTagId(sessionId).then((id) => {
      if (isActive(get, openSeq, sessionSeq) && id !== null) {
        set({ favoriteTagId: id });
      }
    });
    await Promise.all([favPromise, loadPresetQueue(get, preset, openSeq, sessionSeq)]);
  },

  switchPreset: async (preset) => {
    const state = get();
    if (!state.open || state.busy) {
      return;
    }
    if (preset === 'current' && !state.currentAvailable) {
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
    activeUndoToken = null;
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
    const detail = readyActiveDetail(state);
    if (!detail) {
      return;
    }
    const itemId = detail.item.id;
    const prevRating = detail.item.rating;
    const { openSeq, sessionSeq, sessionId, autoAdvanceOnRate } = state;
    if (rating === prevRating) {
      if (autoAdvanceOnRate) {
        const cur = get();
        const itemIndex = cur.queue.indexOf(itemId);
        const nextIndex = (itemIndex >= 0 ? itemIndex : cur.index) + 1;
        const reviewedIds = withId(cur.reviewedIds, itemId);
        const skippedIds = withoutId(cur.skippedIds, itemId);
        if (nextIndex >= cur.queue.length) {
          set({
            reviewedIds,
            skippedIds,
            index: cur.queue.length,
            phase: 'done',
            popover: 'none',
          });
        } else {
          set({ reviewedIds, skippedIds, index: nextIndex, popover: 'none' });
          await loadDetailAt(get, nextIndex, openSeq, sessionSeq);
        }
      }
      return;
    }
    const prior = captureProgress(state, itemId);
    set({ busy: true });
    try {
      await updateEntries([itemId], { rating }, sessionId);
      if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
        return;
      }
      const active = isActive(get, openSeq, sessionSeq);
      syncAfterMutation(itemId, !get().open);
      notify(jaL.triage.noticeRated(rating), {
        label: jaL.triage.undo,
        run: () => {
          void runUndo(get, {
            sessionSeq,
            openSeq,
            itemId,
            prior,
            matchesExpected: (cur) => cur.item.rating === rating,
            revert: async () => {
              await updateEntries([itemId], { rating: prevRating }, sessionId);
            },
            restoredMessage: autoAdvanceOnRate ? jaL.triage.noticeRated(prevRating) : undefined,
            revealInQueue: autoAdvanceOnRate,
          });
        },
      });
      if (!active) {
        return;
      }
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
      if (autoAdvanceOnRate && isActive(get, openSeq, sessionSeq)) {
        const after = get();
        const itemIndex = after.queue.indexOf(itemId);
        const nextIndex = (itemIndex >= 0 ? itemIndex : after.index) + 1;
        if (nextIndex >= after.queue.length) {
          set({ index: after.queue.length, phase: 'done', popover: 'none' });
        } else {
          set({ index: nextIndex, popover: 'none' });
          await loadDetailAt(get, nextIndex, openSeq, sessionSeq);
        }
      }
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
        notify(jaA.common.failed(messageOf(error)));
      } else if (useLibraryStore.getState().sessionSeq === sessionSeq) {
        notify(jaA.common.failed(messageOf(error)));
      }
    }
  },

  toggleFavorite: async () => {
    const state = get();
    const detail = readyActiveDetail(state);
    if (!detail) {
      return;
    }
    const existing = findFavoriteTag(detail, state.favoriteTagId);
    if (existing) {
      await get().removeTag(existing.id);
    } else {
      await mutateAddTag(set, get, jaL.triage.favoriteTag, true);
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
    const detail = readyActiveDetail(state);
    if (!detail) {
      return;
    }
    const itemId = detail.item.id;
    const target = detail.tags.find((tag) => tag.id === tagId);
    if (!target) {
      return;
    }
    const label = tagLabel(target);
    const favTag = findFavoriteTag(detail, state.favoriteTagId);
    const isFav = favTag?.id === target.id;
    const { openSeq, sessionSeq, sessionId } = state;
    const prior = captureProgress(state, itemId);
    set({ busy: true });
    try {
      await updateEntries([itemId], { removeTags: [tagId] }, sessionId);
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
      }
      if (useLibraryStore.getState().sessionSeq === sessionSeq) {
        notify(jaA.common.failed(messageOf(error)));
      }
      return;
    }
    if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
      return;
    }
    const activeAfterWrite = isActive(get, openSeq, sessionSeq);
    syncAfterMutation(itemId, !get().open);
    notify(isFav ? jaL.triage.noticeFavoriteRemoved : jaL.triage.noticeTagRemoved(label), {
      label: jaL.triage.undo,
      run: () => {
        void runUndo(get, {
          sessionSeq,
          openSeq,
          itemId,
          prior,
          matchesExpected: (cur) => !cur.tags.some((tag) => tag.id === tagId),
          revert: async () => {
            await updateEntries([itemId], { addTags: [label] }, sessionId);
          },
        });
      },
    });
    if (!activeAfterWrite) {
      return;
    }
    await reloadAfterWrite(set, get, itemId, openSeq, sessionSeq);
  },

  toggleFolder: async (folderId, currentlyIn, folderName) => {
    const state = get();
    const detail = readyActiveDetail(state);
    if (!detail) {
      return;
    }
    const itemId = detail.item.id;
    const { openSeq, sessionSeq, sessionId } = state;
    const prior = captureProgress(state, itemId);
    set({ busy: true });
    try {
      await setItemFolders(
        [itemId],
        currentlyIn ? [] : [folderId],
        currentlyIn ? [folderId] : [],
        sessionId,
      );
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
      }
      if (useLibraryStore.getState().sessionSeq === sessionSeq) {
        notify(jaA.common.failed(messageOf(error)));
      }
      return;
    }
    if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
      return;
    }
    const activeAfterWrite = isActive(get, openSeq, sessionSeq);
    syncAfterMutation(itemId, !get().open);
    notify(
      currentlyIn
        ? jaL.triage.noticeFolderRemoved(folderName)
        : jaL.triage.noticeFolderAdded(folderName),
      {
        label: jaL.triage.undo,
        run: () => {
          void runUndo(get, {
            sessionSeq,
            openSeq,
            itemId,
            prior,
            matchesExpected: (cur) =>
              currentlyIn
                ? !cur.folders.some((f) => f.id === folderId)
                : cur.folders.some((f) => f.id === folderId),
            revert: async () => {
              await setItemFolders(
                [itemId],
                currentlyIn ? [folderId] : [],
                currentlyIn ? [] : [folderId],
                sessionId,
              );
            },
          });
        },
      },
    );
    if (!activeAfterWrite) {
      return;
    }
    await reloadAfterWrite(set, get, itemId, openSeq, sessionSeq);
  },

  createAndAssignFolder: async (name) => {
    const trimmed = name.trim();
    const state = get();
    const detail = readyActiveDetail(state);
    if (!trimmed || !detail) {
      return;
    }
    const itemId = detail.item.id;
    const { openSeq, sessionSeq, sessionId } = state;
    const prior = captureProgress(state, itemId);
    set({ busy: true });
    let folderId: number;
    try {
      folderId = await createFolder(null, trimmed, sessionId);
      if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
        return;
      }
      await setItemFolders([itemId], [folderId], [], sessionId);
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
      }
      if (useLibraryStore.getState().sessionSeq === sessionSeq) {
        void useSidebarStore.getState().load();
        notify(jaA.common.failed(messageOf(error)));
      }
      return;
    }
    if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
      return;
    }
    const activeAfterWrite = isActive(get, openSeq, sessionSeq);
    syncAfterMutation(itemId, !get().open);
    notify(jaL.triage.noticeFolderAdded(trimmed), {
      label: jaL.triage.undo,
      run: () => {
        void runUndo(get, {
          sessionSeq,
          openSeq,
          itemId,
          prior,
          matchesExpected: (cur) => cur.folders.some((f) => f.id === folderId),
          revert: async () => {
            await setItemFolders([itemId], [], [folderId], sessionId);
          },
        });
      },
    });
    if (!activeAfterWrite) {
      return;
    }
    await reloadAfterWrite(set, get, itemId, openSeq, sessionSeq);
  },

  trashCurrent: async () => {
    const state = get();
    const detail = readyActiveDetail(state);
    if (!detail) {
      return;
    }
    const itemId = state.queue[state.index];
    if (itemId === undefined || detail.item.id !== itemId) {
      return;
    }
    const { openSeq, sessionSeq, sessionId } = state;
    const prior = captureProgress(state, itemId);
    set({ busy: true, popover: 'none' });
    try {
      const count = await trashItems([itemId], sessionId);
      if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
        return;
      }
      const active = isActive(get, openSeq, sessionSeq);
      syncAfterMutation(itemId, !get().open);
      if (count !== 1) {
        if (active) {
          set({ busy: false, dirty: true });
          const cur = get();
          if (cur.queue[cur.index] === itemId && cur.phase === 'ready') {
            await loadDetailAt(get, cur.index, openSeq, sessionSeq);
          }
        }
        return;
      }
      notify(jaL.triage.noticeTrashed, {
        label: jaL.triage.undo,
        run: () => {
          void runUndo(get, {
            sessionSeq,
            openSeq,
            itemId,
            prior,
            matchesExpected: (cur) => cur.trashedAt !== null,
            revert: async () => {
              await restoreItems([itemId], sessionId);
            },
            restoredMessage: jaL.triage.noticeRestored,
            revealInQueue: true,
          });
        },
      });
      if (!active) {
        return;
      }
      const cur = get();
      const trashedIds = withId(cur.trashedIds, itemId);
      const reviewedIds = withoutId(cur.reviewedIds, itemId);
      const skippedIds = withoutId(cur.skippedIds, itemId);
      const itemIndex = cur.queue.indexOf(itemId);
      const nextIndex = (itemIndex >= 0 ? itemIndex : cur.index) + 1;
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
      }
      if (useLibraryStore.getState().sessionSeq === sessionSeq) {
        notify(jaA.common.failed(messageOf(error)));
      }
    }
  },

  restoreCurrent: async () => {
    const state = get();
    if (
      !state.open ||
      state.phase !== 'ready' ||
      state.busy ||
      state.detailStatus !== 'ready' ||
      !state.detail ||
      state.detail.trashedAt === null
    ) {
      return;
    }
    const itemId = state.detail.item.id;
    const { openSeq, sessionSeq, sessionId } = state;
    set({ busy: true });
    try {
      await restoreItems([itemId], sessionId);
      if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
        return;
      }
      const active = isActive(get, openSeq, sessionSeq);
      syncAfterMutation(itemId, !get().open);
      notify(jaL.triage.noticeRestored);
      if (!active) {
        return;
      }
      const cur = get();
      set({
        busy: false,
        dirty: true,
        trashedIds: withoutId(cur.trashedIds, itemId),
      });
      if (cur.queue[cur.index] === itemId && cur.phase === 'ready') {
        await loadDetailAt(get, cur.index, openSeq, sessionSeq);
      }
    } catch (error) {
      if (isActive(get, openSeq, sessionSeq)) {
        set({ busy: false });
      }
      if (useLibraryStore.getState().sessionSeq === sessionSeq) {
        notify(jaA.common.failed(messageOf(error)));
      }
    }
  },

  openCurrentInEditor: () => {
    const state = get();
    const detail = readyActiveDetail(state);
    if (!detail || !canEdit(detail.item)) {
      return;
    }
    const item = detail.item;
    get().closeTriage();
    void openEditor(item);
  },
}));

async function reloadAfterWrite(
  set: (partial: Partial<TriageState>) => void,
  get: () => TriageState,
  itemId: number,
  openSeq: number,
  sessionSeq: number,
): Promise<void> {
  try {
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
      popover: nextDetail.trashedAt !== null ? 'none' : cur.popover,
      reviewedIds: withId(cur.reviewedIds, itemId),
      skippedIds: withoutId(cur.skippedIds, itemId),
    });
  } catch (error) {
    if (!isActive(get, openSeq, sessionSeq)) {
      return;
    }
    const cur = get();
    set({
      busy: false,
      dirty: true,
      popover: 'none',
      detailStatus: isIpcError(error, 'NotFound') ? 'missing' : 'error',
      error: isIpcError(error, 'NotFound') ? null : messageOf(error),
      reviewedIds: withId(cur.reviewedIds, itemId),
      skippedIds: withoutId(cur.skippedIds, itemId),
    });
    notify(jaL.triage.noticeDetailReloadFailed(messageOf(error)));
  }
}

async function mutateAddTag(
  set: (partial: Partial<TriageState>) => void,
  get: () => TriageState,
  tagName: string,
  isFavorite: boolean,
): Promise<void> {
  const state = get();
  const detail = readyActiveDetail(state);
  if (!detail) {
    return;
  }
  const itemId = detail.item.id;
  const prevTagIds = new Set(detail.tags.map((tag) => tag.id));
  const { openSeq, sessionSeq, sessionId } = state;
  const prior = captureProgress(state, itemId);
  set({ busy: true });
  try {
    await updateEntries([itemId], { addTags: [tagName] }, sessionId);
  } catch (error) {
    if (isActive(get, openSeq, sessionSeq)) {
      set({ busy: false });
    }
    if (useLibraryStore.getState().sessionSeq === sessionSeq) {
      notify(jaA.common.failed(messageOf(error)));
    }
    return;
  }
  if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
    return;
  }
  const activeAfterWrite = isActive(get, openSeq, sessionSeq);
  syncAfterMutation(itemId, !get().open);
  let nextDetail: ItemDetailDto;
  try {
    nextDetail = await getItemDetail(itemId);
  } catch (error) {
    if (activeAfterWrite && isActive(get, openSeq, sessionSeq)) {
      const cur = get();
      set({
        busy: false,
        dirty: true,
        popover: 'none',
        detailStatus: isIpcError(error, 'NotFound') ? 'missing' : 'error',
        error: isIpcError(error, 'NotFound') ? null : messageOf(error),
        reviewedIds: withId(cur.reviewedIds, itemId),
        skippedIds: withoutId(cur.skippedIds, itemId),
      });
    }
    if (useLibraryStore.getState().sessionSeq === sessionSeq) {
      notify(jaL.triage.noticeDetailReloadFailed(messageOf(error)));
    }
    return;
  }
  if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
    return;
  }
  const added = nextDetail.tags.find((tag) => !prevTagIds.has(tag.id));
  if (added) {
    const addedId = added.id;
    const addedLabel = tagLabel(added);
    notify(isFavorite ? jaL.triage.noticeFavoriteAdded : jaL.triage.noticeTagAdded(addedLabel), {
      label: jaL.triage.undo,
      run: () => {
        void runUndo(get, {
          sessionSeq,
          openSeq,
          itemId,
          prior,
          matchesExpected: (cur) => cur.tags.some((tag) => tag.id === addedId),
          revert: async () => {
            await updateEntries([itemId], { removeTags: [addedId] }, sessionId);
          },
        });
      },
    });
  }
  if (!isActive(get, openSeq, sessionSeq)) {
    return;
  }
  let nextFavoriteTagId = get().favoriteTagId;
  if (isFavorite && added) {
    nextFavoriteTagId = added.id;
  } else if (tagName === jaL.triage.favoriteTag) {
    nextFavoriteTagId = added?.id ?? (await resolveFavoriteTagId(sessionId)) ?? nextFavoriteTagId;
    if (!isActive(get, openSeq, sessionSeq)) {
      return;
    }
  }
  const cur = get();
  set({
    busy: false,
    dirty: true,
    detail: nextDetail,
    detailStatus: 'ready',
    popover: nextDetail.trashedAt !== null ? 'none' : cur.popover,
    favoriteTagId: nextFavoriteTagId,
    reviewedIds: withId(cur.reviewedIds, itemId),
    skippedIds: withoutId(cur.skippedIds, itemId),
  });
}

registerTriageCloser(() => useTriageStore.getState().closeTriage());
registerNearDupPeerClosers(() => {
  useTriageStore.getState().closeTriage();
  useFontCompareStore.getState().closeCompare();
});
onLibraryReset(() => useTriageStore.getState().resetForLibrary());
