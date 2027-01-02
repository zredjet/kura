/**
 * フォント比較ビュー（M29-1）のストア。
 * - 選択比較（`openCompare`）はユニット展開・フォント種別フィルタを行い、
 *   現在ビュー全体比較（`openCompareCurrentView`）は現在の検索条件を維持した `collapseUnits: false`
 *   クエリでフィルタ外メンバーの混入を防ぐ。
 * - `ItemDetail` は可視範囲分だけ `requestDetails` で遅延取得し、同時実行数上限とバッチ反映で O(visible) に抑える。
 * - 評価更新・Undo は項目別ロックトークンで直列化し、`ratingVersions` で遅延 `getItemDetail` による
 *   古い評価の上書きを防止する。同一ライブラリ内（`sessionSeq` 一致）なら閉じて再オープン後でも状態を同期する。
 * - Triage との相互排他・`requestCloseEditor()` 前後の `status === 'open'` 検証・`onLibraryReset` 全解放を備える。
 */

import { create } from 'zustand';
import { jaApp as jaA } from '../../i18n/ja/app';
import { jaLibrary as jaL } from '../../i18n/ja/library';
import {
  getItemDetail,
  getItems,
  type ItemDetailDto,
  type ItemSummaryDto,
  queryIds,
  updateItems,
} from '../../ipc/items';
import { getCached, invalidateItems, invalidateUnits } from '../../stores/itemCache';
import { onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { requestCloseEditor } from '../editor/editorSave';
import { useEditorStore } from '../editor/editorStore';
import { expandEntries } from '../library/actions';
import { joinClauses } from '../search/clauses';
import { FontFacePool } from './fontFacePool';
import { closeNearDupIfOpen } from '../nearDup/nearDupStore';
import type { FontFeatures } from './fontMetadata';

export type FontComparePhase = 'idle' | 'loading' | 'ready' | 'empty' | 'error';
export type FontCompareSort = 'selected' | 'name' | 'rating' | 'size';
export type FontCardSurface = 'dark' | 'light';
export type FontPresetId = 'dialogue' | 'hud' | 'latinHeading' | 'symbolsKanji';

export const FONT_PRESET_IDS: readonly FontPresetId[] = [
  'dialogue',
  'hud',
  'latinHeading',
  'symbolsKanji',
];

const ITEMS_CHUNK = 200;
const DETAIL_CONCURRENCY = 6;

export const DEFAULT_FONT_FEATURES: FontFeatures = {
  liga: true,
  tnum: false,
  palt: false,
};

/** 共有 `FontFace` プール（閉じるとき・ライブラリ切替時に全解放する）。 */
export const fontFacePool = new FontFacePool();

let closeTriageCallback: (() => void) | null = null;

/** 循環依存を避けつつ Triage オーバーレイを閉じるコールバックを登録する。 */
export function registerTriageCloser(closer: () => void): void {
  closeTriageCallback = closer;
}

let nextUndoToken = 0;
let activeUndoToken: number | null = null;
let nextBusyToken = 0;
const itemBusyTokens = new Map<number, number>();
const ratingVersions = new Map<number, number>();

// 可視範囲のみ遅延取得するためのバッチ管理（ストア外に置き毎件 O(N) コピーを避ける）
const requestedDetailIds = new Set<number>();
const detailQueue: number[] = [];
let activeDetailWorkers = 0;
let pendingDetailFlush: Array<{ id: number; detail: ItemDetailDto; reqRatingVersion: number }> = [];
let pendingDetailErrorFlush: Array<{ id: number; error: string }> = [];
let pendingDetailTrashedIds: number[] = [];
let flushScheduled = false;
let detailContext: { openSeq: number; sessionSeq: number } = { openSeq: 0, sessionSeq: 0 };

function resetDetailScheduler(): void {
  requestedDetailIds.clear();
  detailQueue.length = 0;
  pendingDetailFlush = [];
  pendingDetailErrorFlush = [];
  pendingDetailTrashedIds = [];
  flushScheduled = false;
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function canOpenInCurrentLibrary(): boolean {
  const lib = useLibraryStore.getState();
  return lib.status === 'open' && !lib.switching;
}

export interface FontCompareState {
  open: boolean;
  phase: FontComparePhase;
  error: string | null;
  itemIds: number[];
  summaries: Record<number, ItemSummaryDto>;
  details: Record<number, ItemDetailDto>;
  detailErrors: Record<number, string>;
  ratingBusy: Record<number, boolean>;

  sampleText: string;
  activePresetId: FontPresetId | null;
  fontSize: number;
  fontWeight: number;
  lineHeight: number;
  letterSpacing: number;
  features: FontFeatures;
  cardSurface: FontCardSurface;
  columns: 1 | 2;
  sortBy: FontCompareSort;
  filterQuery: string;

  dirty: boolean;
  openSeq: number;
  sessionSeq: number;
  sessionId: number | null;

  openCompare: (entries: readonly number[]) => Promise<void>;
  openCompareCurrentView: () => Promise<void>;
  requestDetails: (ids: readonly number[]) => void;
  closeCompare: () => void;
  resetForLibrary: () => void;
  removeItem: (itemId: number) => void;
  setSampleText: (text: string) => void;
  applyPreset: (presetId: FontPresetId) => void;
  setFontSize: (size: number) => void;
  setFontWeight: (weight: number) => void;
  setLineHeight: (lineHeight: number) => void;
  setLetterSpacing: (letterSpacing: number) => void;
  toggleFeature: (feature: keyof FontFeatures) => void;
  setCardSurface: (surface: FontCardSurface) => void;
  setColumns: (columns: 1 | 2) => void;
  setSortBy: (sortBy: FontCompareSort) => void;
  setFilterQuery: (query: string) => void;
  rateItem: (itemId: number, rating: number) => Promise<void>;
}

const INITIAL_TYPOGRAPHY = {
  sampleText: jaL.fontCompare.presets.dialogue.text,
  activePresetId: 'dialogue' as FontPresetId | null,
  fontSize: 32,
  fontWeight: 400,
  lineHeight: 1.5,
  letterSpacing: 0,
  features: { ...DEFAULT_FONT_FEATURES },
  cardSurface: 'dark' as FontCardSurface,
  columns: 1 as 1 | 2,
  sortBy: 'selected' as FontCompareSort,
  filterQuery: '',
};

const INITIAL_SESSION = {
  open: false,
  phase: 'idle' as FontComparePhase,
  error: null as string | null,
  itemIds: [] as number[],
  summaries: {} as Record<number, ItemSummaryDto>,
  details: {} as Record<number, ItemDetailDto>,
  detailErrors: {} as Record<number, string>,
  ratingBusy: {} as Record<number, boolean>,
  dirty: false,
  openSeq: 0,
  sessionSeq: 0,
  sessionId: null as number | null,
};

function isActive(
  get: () => FontCompareState,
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

function acquireItemLock(
  itemId: number,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
  shouldSetUiBusy: boolean,
): number | null {
  if (itemBusyTokens.has(itemId)) {
    return null;
  }
  const token = ++nextBusyToken;
  itemBusyTokens.set(itemId, token);
  if (shouldSetUiBusy) {
    set((s) => ({ ratingBusy: { ...s.ratingBusy, [itemId]: true } }));
  }
  return token;
}

function releaseItemLock(
  itemId: number,
  token: number,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
): void {
  if (itemBusyTokens.get(itemId) !== token) {
    return;
  }
  itemBusyTokens.delete(itemId);
  set((s) => {
    if (!s.ratingBusy[itemId]) {
      return s;
    }
    const nextBusy = { ...s.ratingBusy };
    delete nextBusy[itemId];
    return { ratingBusy: nextBusy };
  });
}

function syncAfterRating(itemId: number, closedAfterWrite: boolean): void {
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

/** 同一ライブラリ内の比較ビュー（閉じて再オープン後も含む）に評価結果を反映し `dirty` を立てる。 */
function applyCommittedRating(
  get: () => FontCompareState,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
  sessionSeq: number,
  itemId: number,
  rating: number,
): void {
  const s = get();
  if (!s.open || s.sessionSeq !== sessionSeq) {
    return;
  }
  set((cur) => {
    if (!cur.open || cur.sessionSeq !== sessionSeq) {
      return cur;
    }
    const curDetail = cur.details[itemId];
    const curSummary = cur.summaries[itemId];
    return {
      dirty: true,
      summaries: curSummary
        ? { ...cur.summaries, [itemId]: { ...curSummary, rating } }
        : cur.summaries,
      details: curDetail
        ? {
            ...cur.details,
            [itemId]: { ...curDetail, item: { ...curDetail.item, rating } },
          }
        : cur.details,
    };
  });
}

/** 展開済み ID 列から `kind === 'font'` のアイテムだけを元順序・重複なしで取り出す。 */
async function resolveFontItemsFromIds(
  ids: readonly number[],
  get: () => FontCompareState,
  openSeq: number,
  sessionSeq: number,
): Promise<{ fontIds: number[]; summaries: Record<number, ItemSummaryDto> } | null> {
  const uniqueIds: number[] = [];
  const seen = new Set<number>();
  for (const id of ids) {
    if (!seen.has(id)) {
      seen.add(id);
      uniqueIds.push(id);
    }
  }

  const summaryMap = new Map<number, ItemSummaryDto>();
  const uncached: number[] = [];
  for (const id of uniqueIds) {
    const cached = getCached(id);
    if (cached) {
      summaryMap.set(id, cached);
    } else {
      uncached.push(id);
    }
  }

  for (let i = 0; i < uncached.length; i += ITEMS_CHUNK) {
    const chunk = uncached.slice(i, i + ITEMS_CHUNK);
    const rows = await getItems(chunk);
    if (!isActive(get, openSeq, sessionSeq)) {
      return null;
    }
    for (const row of rows) {
      summaryMap.set(row.id, row);
    }
  }

  const fontIds: number[] = [];
  const summaries: Record<number, ItemSummaryDto> = {};
  for (const id of uniqueIds) {
    const item = summaryMap.get(id);
    if (item && item.kind === 'font') {
      fontIds.push(id);
      summaries[id] = item;
    }
  }
  return { fontIds, summaries };
}

function scheduleDetailFlush(
  get: () => FontCompareState,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
  openSeq: number,
  sessionSeq: number,
): void {
  if (flushScheduled) {
    return;
  }
  flushScheduled = true;
  queueMicrotask(() => {
    flushScheduled = false;
    if (!isActive(get, openSeq, sessionSeq)) {
      if (detailContext.openSeq === openSeq && detailContext.sessionSeq === sessionSeq) {
        pendingDetailFlush = [];
        pendingDetailErrorFlush = [];
        pendingDetailTrashedIds = [];
      }
      return;
    }
    const readyBatch = pendingDetailFlush;
    const errorBatch = pendingDetailErrorFlush;
    const trashedBatch = pendingDetailTrashedIds;
    pendingDetailFlush = [];
    pendingDetailErrorFlush = [];
    pendingDetailTrashedIds = [];

    if (readyBatch.length === 0 && errorBatch.length === 0 && trashedBatch.length === 0) {
      return;
    }

    set((s) => {
      let nextIds = s.itemIds;
      let nextSummaries = s.summaries;
      let nextDetails = s.details;
      let nextErrors = s.detailErrors;

      if (trashedBatch.length > 0) {
        const trashedSet = new Set(trashedBatch);
        nextIds = s.itemIds.filter((id) => !trashedSet.has(id));
        nextSummaries = { ...s.summaries };
        for (const id of trashedBatch) {
          delete nextSummaries[id];
          fontFacePool.remove(id);
        }
      }

      if (readyBatch.length > 0) {
        nextDetails = { ...s.details };
        if (nextSummaries === s.summaries) {
          nextSummaries = { ...s.summaries };
        }
        let errorsCopied = false;
        for (const { id, detail, reqRatingVersion } of readyBatch) {
          if (!nextIds.includes(id)) continue;
          // flush 時点でも再検証し、同一ターン競合で確定済みの最新評価を巻き戻さない
          const safeDetail =
            (ratingVersions.get(id) ?? 0) !== reqRatingVersion
              ? (() => {
                  const latestRating =
                    s.details[id]?.item.rating ?? s.summaries[id]?.rating ?? detail.item.rating;
                  return { ...detail, item: { ...detail.item, rating: latestRating } };
                })()
              : detail;
          nextDetails[id] = safeDetail;
          nextSummaries[id] = safeDetail.item;
          if (nextErrors[id] !== undefined) {
            if (!errorsCopied) {
              nextErrors = { ...nextErrors };
              errorsCopied = true;
            }
            delete nextErrors[id];
          }
        }
      }

      if (errorBatch.length > 0) {
        if (nextErrors === s.detailErrors) {
          nextErrors = { ...s.detailErrors };
        }
        for (const { id, error } of errorBatch) {
          if (nextIds.includes(id)) {
            nextErrors[id] = error;
          }
        }
      }

      return {
        itemIds: nextIds,
        summaries: nextSummaries,
        details: nextDetails,
        detailErrors: nextErrors,
        phase: nextIds.length === 0 ? 'empty' : s.phase,
      };
    });
  });
}

function pumpDetailQueue(
  get: () => FontCompareState,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
): void {
  const { openSeq, sessionSeq } = detailContext;
  while (activeDetailWorkers < DETAIL_CONCURRENCY && detailQueue.length > 0) {
    if (!isActive(get, openSeq, sessionSeq)) {
      resetDetailScheduler();
      return;
    }
    const id = detailQueue.shift();
    if (id === undefined) {
      return;
    }
    if (!get().itemIds.includes(id)) {
      continue;
    }
    const reqOpenSeq = openSeq;
    const reqSessionSeq = sessionSeq;
    const reqRatingVersion = ratingVersions.get(id) ?? 0;
    activeDetailWorkers += 1;

    getItemDetail(id)
      .then((detail) => {
        if (
          !isActive(get, reqOpenSeq, reqSessionSeq) ||
          detailContext.openSeq !== reqOpenSeq ||
          detailContext.sessionSeq !== reqSessionSeq
        ) {
          return;
        }
        if (detail.trashedAt !== null || detail.item.kind !== 'font') {
          pendingDetailTrashedIds.push(id);
        } else {
          pendingDetailFlush.push({ id, detail, reqRatingVersion });
        }
        scheduleDetailFlush(get, set, reqOpenSeq, reqSessionSeq);
      })
      .catch((error: unknown) => {
        if (
          !isActive(get, reqOpenSeq, reqSessionSeq) ||
          detailContext.openSeq !== reqOpenSeq ||
          detailContext.sessionSeq !== reqSessionSeq
        ) {
          return;
        }
        pendingDetailErrorFlush.push({ id, error: messageOf(error) });
        scheduleDetailFlush(get, set, reqOpenSeq, reqSessionSeq);
      })
      .finally(() => {
        activeDetailWorkers = Math.max(0, activeDetailWorkers - 1);
        pumpDetailQueue(get, set);
      });
  }
}

async function runRatingUndo(
  get: () => FontCompareState,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
  opts: {
    sessionSeq: number;
    sessionId: number | null;
    itemId: number;
    expectedRating: number;
    prevRating: number;
  },
): Promise<void> {
  if (activeUndoToken !== null || useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
    return;
  }
  const sameSessionOpen = () => get().open && get().sessionSeq === opts.sessionSeq;
  const lockToken = acquireItemLock(opts.itemId, set, sameSessionOpen());
  if (lockToken === null) {
    return;
  }
  const myUndoToken = ++nextUndoToken;
  activeUndoToken = myUndoToken;
  try {
    const latest = await getItemDetail(opts.itemId);
    if (useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
      return;
    }
    if (latest.item.rating !== opts.expectedRating) {
      notify(jaL.fontCompare.noticeUndoSkipped);
      return;
    }
    await updateItems([opts.itemId], { rating: opts.prevRating }, opts.sessionId);
    if (useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
      return;
    }
    ratingVersions.set(opts.itemId, (ratingVersions.get(opts.itemId) ?? 0) + 1);
    applyCommittedRating(get, set, opts.sessionSeq, opts.itemId, opts.prevRating);
    syncAfterRating(opts.itemId, !get().open);
    notify(jaL.fontCompare.noticeRated(opts.prevRating));
  } catch (error: unknown) {
    if (useLibraryStore.getState().sessionSeq === opts.sessionSeq) {
      notify(jaA.common.failed(messageOf(error)));
    }
  } finally {
    if (activeUndoToken === myUndoToken) {
      activeUndoToken = null;
    }
    releaseItemLock(opts.itemId, lockToken, set);
  }
}

async function beginOpenSession(
  get: () => FontCompareState,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
  resolveIds: (openSeq: number, sessionSeq: number) => Promise<number[] | null>,
): Promise<void> {
  if (!canOpenInCurrentLibrary()) {
    return;
  }
  if (useEditorStore.getState().phase !== 'closed') {
    const closed = await requestCloseEditor();
    if (!closed || !canOpenInCurrentLibrary()) {
      return;
    }
  }
  const viewStore = useViewStore.getState();
  if (viewStore.view.kind === 'trash') {
    return;
  }
  // Triage・類似整理と相互排他にし、QuickLook も閉じる
  closeTriageCallback?.();
  closeNearDupIfOpen();
  if (viewStore.quickLook) {
    viewStore.setQuickLook(false);
  }

  const prev = get();
  const openSeq = prev.openSeq + 1;
  const sessionSeq = useLibraryStore.getState().sessionSeq;
  const sessionId = useLibraryStore.getState().info?.sessionId ?? null;
  resetDetailScheduler();
  detailContext = { openSeq, sessionSeq };
  fontFacePool.disposeAll();
  fontFacePool.setSession(sessionSeq);

  set({
    open: true,
    phase: 'loading',
    error: null,
    itemIds: [],
    summaries: {},
    details: {},
    detailErrors: {},
    ratingBusy: {},
    dirty: false,
    filterQuery: '',
    openSeq,
    sessionSeq,
    sessionId,
  });

  try {
    const ids = await resolveIds(openSeq, sessionSeq);
    if (ids === null || !isActive(get, openSeq, sessionSeq)) {
      return;
    }
    const resolved = await resolveFontItemsFromIds(ids, get, openSeq, sessionSeq);
    if (resolved === null || !isActive(get, openSeq, sessionSeq)) {
      return;
    }
    if (resolved.fontIds.length === 0) {
      set({ phase: 'empty', itemIds: [], summaries: {} });
      return;
    }
    set({ phase: 'ready', itemIds: resolved.fontIds, summaries: resolved.summaries });
  } catch (error: unknown) {
    if (!isActive(get, openSeq, sessionSeq)) {
      return;
    }
    set({ phase: 'error', error: messageOf(error) });
  }
}

export const useFontCompareStore = create<FontCompareState>((set, get) => ({
  ...INITIAL_SESSION,
  ...INITIAL_TYPOGRAPHY,

  openCompare: async (entries) => {
    await beginOpenSession(get, set, async (openSeq, sessionSeq) => {
      const expanded = await expandEntries(entries);
      return isActive(get, openSeq, sessionSeq) ? expanded : null;
    });
  },

  openCompareCurrentView: async () => {
    const { view, filter, sort } = useViewStore.getState();
    const query = joinClauses(filter);
    await beginOpenSession(get, set, async (openSeq, sessionSeq) => {
      // 折りたたみユニットがあっても現在の検索フィルタを厳守するため collapseUnits: false で再照会する
      const result = await queryIds(view, { collapseUnits: false, query, sort });
      return isActive(get, openSeq, sessionSeq) ? Array.from(result.ids) : null;
    });
  },

  requestDetails: (ids) => {
    const s = get();
    if (!s.open || s.phase !== 'ready') {
      return;
    }
    if (detailContext.openSeq !== s.openSeq || detailContext.sessionSeq !== s.sessionSeq) {
      return;
    }
    let enqueued = false;
    for (const id of ids) {
      if (s.details[id] !== undefined || requestedDetailIds.has(id)) {
        continue;
      }
      if (!s.itemIds.includes(id)) {
        continue;
      }
      requestedDetailIds.add(id);
      detailQueue.push(id);
      enqueued = true;
    }
    if (enqueued) {
      pumpDetailQueue(get, set);
    }
  },

  closeCompare: () => {
    const state = get();
    if (!state.open) {
      return;
    }
    const wasDirty = state.dirty;
    resetDetailScheduler();
    detailContext = { openSeq: state.openSeq + 1, sessionSeq: state.sessionSeq };
    fontFacePool.disposeAll();
    set({
      ...INITIAL_SESSION,
      openSeq: state.openSeq + 1,
      filterQuery: '',
    });
    if (wasDirty) {
      void useSidebarStore.getState().load();
      void useLibraryStore.getState().loadList();
    }
  },

  resetForLibrary: () => {
    const state = get();
    activeUndoToken = null;
    itemBusyTokens.clear();
    ratingVersions.clear();
    resetDetailScheduler();
    detailContext = { openSeq: state.openSeq + 1, sessionSeq: 0 };
    fontFacePool.disposeAll();
    set({
      ...INITIAL_SESSION,
      ...INITIAL_TYPOGRAPHY,
      openSeq: state.openSeq + 1,
    });
  },

  removeItem: (itemId) => {
    const state = get();
    if (!state.open || !state.itemIds.includes(itemId)) {
      return;
    }
    fontFacePool.remove(itemId);
    const nextIds = state.itemIds.filter((id) => id !== itemId);
    const nextSummaries = { ...state.summaries };
    delete nextSummaries[itemId];
    const nextDetails = { ...state.details };
    delete nextDetails[itemId];
    const nextErrors = { ...state.detailErrors };
    delete nextErrors[itemId];
    set({
      itemIds: nextIds,
      summaries: nextSummaries,
      details: nextDetails,
      detailErrors: nextErrors,
      phase: nextIds.length === 0 ? 'empty' : state.phase,
    });
  },

  setSampleText: (sampleText) => set({ sampleText, activePresetId: null }),
  applyPreset: (presetId) =>
    set({
      sampleText: jaL.fontCompare.presets[presetId].text,
      activePresetId: presetId,
    }),
  setFontSize: (fontSize) => set({ fontSize: clamp(Math.round(fontSize), 12, 96) }),
  setFontWeight: (fontWeight) =>
    set({ fontWeight: clamp(Math.round(fontWeight / 50) * 50, 100, 900) }),
  setLineHeight: (lineHeight) =>
    set({ lineHeight: clamp(Number(lineHeight.toFixed(2)), 1.0, 2.4) }),
  setLetterSpacing: (letterSpacing) =>
    set({ letterSpacing: clamp(Number(letterSpacing.toFixed(2)), -0.1, 0.4) }),
  toggleFeature: (feature) =>
    set((s) => ({
      features: { ...s.features, [feature]: !s.features[feature] },
    })),
  setCardSurface: (cardSurface) => set({ cardSurface }),
  setColumns: (columns) => set({ columns }),
  setSortBy: (sortBy) => set({ sortBy }),
  setFilterQuery: (filterQuery) => set({ filterQuery }),

  rateItem: async (itemId, rating) => {
    const state = get();
    if (!state.open || state.phase !== 'ready') {
      return;
    }
    const detail = state.details[itemId];
    const summary = state.summaries[itemId] ?? getCached(itemId);
    if (detail && detail.trashedAt !== null) {
      return;
    }
    const prevRating = detail?.item.rating ?? summary?.rating ?? 0;
    if (rating === prevRating) {
      return;
    }
    const lockToken = acquireItemLock(itemId, set, true);
    if (lockToken === null) {
      return;
    }
    const { sessionSeq, sessionId } = state;
    try {
      await updateItems([itemId], { rating }, sessionId);
      if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
        return;
      }
      ratingVersions.set(itemId, (ratingVersions.get(itemId) ?? 0) + 1);
      applyCommittedRating(get, set, sessionSeq, itemId, rating);
      syncAfterRating(itemId, !get().open);
      notify(jaL.fontCompare.noticeRated(rating), {
        label: jaL.fontCompare.undo,
        run: () => {
          void runRatingUndo(get, set, {
            sessionSeq,
            sessionId,
            itemId,
            expectedRating: rating,
            prevRating,
          });
        },
      });
    } catch (error: unknown) {
      if (useLibraryStore.getState().sessionSeq === sessionSeq) {
        notify(jaA.common.failed(messageOf(error)));
      }
    } finally {
      releaseItemLock(itemId, lockToken, set);
    }
  },
}));

onLibraryReset(() => {
  useFontCompareStore.getState().resetForLibrary();
});
