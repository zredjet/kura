/**
 * フォント比較ビュー（M29-1）のストア。
 * - 開始時にユニット展開・フォント種別フィルタ・ゴミ箱除外を安全に行う。
 * - `ItemDetail` は同時実行数上限付きで遅延取得し、`openSeq` / `sessionSeq` で古い応答を破棄する。
 * - 評価更新は `sessionId` を明示して書き込み、ADR-117 の単発トースト「元に戻す」（現行値照合付き）を提供する。
 * - 閉じる／ライブラリ切替時には `fontFacePool.disposeAll()` を同期的に呼んで `document.fonts` を全解放する。
 */

import { create } from 'zustand';

import { ja } from '../../i18n/ja';
import {
  getItemDetail,
  getItems,
  type ItemDetailDto,
  type ItemSummaryDto,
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
import { FontFacePool } from './fontFacePool';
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

let nextUndoToken = 0;
let activeUndoToken: number | null = null;

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

export interface FontCompareState {
  open: boolean;
  phase: FontComparePhase;
  error: string | null;
  itemIds: number[];
  summaries: Record<number, ItemSummaryDto>;
  details: Record<number, ItemDetailDto>;
  detailLoading: Record<number, boolean>;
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
  sampleText: ja.fontCompare.presets.dialogue.text,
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
  detailLoading: {} as Record<number, boolean>,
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

/** 展開済み ID 列から `kind === 'font'` のアイテムだけを元順序・重複なしで取り出す。 */
async function resolveFontItems(
  entries: readonly number[],
  get: () => FontCompareState,
  openSeq: number,
  sessionSeq: number,
): Promise<{ fontIds: number[]; summaries: Record<number, ItemSummaryDto> } | null> {
  const expanded = await expandEntries(entries);
  if (!isActive(get, openSeq, sessionSeq)) {
    return null;
  }

  const summaryMap = new Map<number, ItemSummaryDto>();
  const uncached: number[] = [];
  for (const id of expanded) {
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
  for (const id of expanded) {
    const item = summaryMap.get(id);
    if (item && item.kind === 'font') {
      fontIds.push(id);
      summaries[id] = item;
    }
  }
  return { fontIds, summaries };
}

/** 比較対象の詳細情報を同時実行数上限付きで段階的に読み込む（ゴミ箱入りは除外）。 */
async function loadDetailsBatched(
  ids: readonly number[],
  get: () => FontCompareState,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
  openSeq: number,
  sessionSeq: number,
): Promise<void> {
  const queue = [...ids];
  const workerCount = Math.min(DETAIL_CONCURRENCY, queue.length);

  const worker = async () => {
    while (queue.length > 0) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      const id = queue.shift();
      if (id === undefined) {
        return;
      }
      if (!get().itemIds.includes(id)) {
        continue;
      }
      set((s) => ({
        detailLoading: { ...s.detailLoading, [id]: true },
      }));
      try {
        const detail = await getItemDetail(id);
        if (!isActive(get, openSeq, sessionSeq)) {
          return;
        }
        if (!get().itemIds.includes(id)) {
          continue;
        }
        if (detail.trashedAt !== null || detail.item.kind !== 'font') {
          fontFacePool.remove(id);
          set((s) => {
            const nextIds = s.itemIds.filter((itemId) => itemId !== id);
            const nextSummaries = { ...s.summaries };
            delete nextSummaries[id];
            const nextLoading = { ...s.detailLoading };
            delete nextLoading[id];
            return {
              itemIds: nextIds,
              summaries: nextSummaries,
              detailLoading: nextLoading,
              phase: nextIds.length === 0 ? 'empty' : s.phase,
            };
          });
          continue;
        }
        set((s) => {
          const nextLoading = { ...s.detailLoading };
          delete nextLoading[id];
          const nextErrors = { ...s.detailErrors };
          delete nextErrors[id];
          return {
            summaries: { ...s.summaries, [id]: detail.item },
            details: { ...s.details, [id]: detail },
            detailLoading: nextLoading,
            detailErrors: nextErrors,
          };
        });
      } catch (error: unknown) {
        if (!isActive(get, openSeq, sessionSeq)) {
          return;
        }
        set((s) => {
          const nextLoading = { ...s.detailLoading };
          delete nextLoading[id];
          return {
            detailLoading: nextLoading,
            detailErrors: { ...s.detailErrors, [id]: messageOf(error) },
          };
        });
      }
    }
  };

  await Promise.all(Array.from({ length: workerCount }, () => worker()));
}

async function runRatingUndo(
  get: () => FontCompareState,
  set: (
    partial: Partial<FontCompareState> | ((s: FontCompareState) => Partial<FontCompareState>),
  ) => void,
  opts: {
    sessionSeq: number;
    sessionId: number | null;
    openSeq: number;
    itemId: number;
    expectedRating: number;
    prevRating: number;
  },
): Promise<void> {
  if (activeUndoToken !== null || useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
    return;
  }
  const myToken = ++nextUndoToken;
  activeUndoToken = myToken;
  const sameOpen = () => isActive(get, opts.openSeq, opts.sessionSeq);
  if (sameOpen()) {
    set((s) => ({ ratingBusy: { ...s.ratingBusy, [opts.itemId]: true } }));
  }
  try {
    const latest = await getItemDetail(opts.itemId);
    if (useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
      return;
    }
    if (latest.item.rating !== opts.expectedRating) {
      notify(ja.fontCompare.noticeUndoSkipped);
      return;
    }
    await updateItems([opts.itemId], { rating: opts.prevRating }, opts.sessionId);
    if (useLibraryStore.getState().sessionSeq !== opts.sessionSeq) {
      return;
    }
    const active = sameOpen();
    syncAfterRating(opts.itemId, !get().open);
    if (active) {
      set((s) => {
        const curDetail = s.details[opts.itemId];
        const curSummary = s.summaries[opts.itemId];
        return {
          dirty: true,
          summaries: curSummary
            ? { ...s.summaries, [opts.itemId]: { ...curSummary, rating: opts.prevRating } }
            : s.summaries,
          details: curDetail
            ? {
                ...s.details,
                [opts.itemId]: {
                  ...curDetail,
                  item: { ...curDetail.item, rating: opts.prevRating },
                },
              }
            : s.details,
        };
      });
    }
    notify(ja.fontCompare.noticeRated(opts.prevRating));
  } catch (error: unknown) {
    if (useLibraryStore.getState().sessionSeq === opts.sessionSeq) {
      notify(ja.common.failed(messageOf(error)));
    }
  } finally {
    if (activeUndoToken === myToken) {
      activeUndoToken = null;
    }
    if (sameOpen()) {
      set((s) => {
        const nextBusy = { ...s.ratingBusy };
        delete nextBusy[opts.itemId];
        return { ratingBusy: nextBusy };
      });
    }
  }
}

export const useFontCompareStore = create<FontCompareState>((set, get) => ({
  ...INITIAL_SESSION,
  ...INITIAL_TYPOGRAPHY,

  openCompare: async (entries) => {
    const lib = useLibraryStore.getState();
    if (lib.switching) {
      return;
    }
    if (useEditorStore.getState().phase !== 'closed') {
      const closed = await requestCloseEditor();
      if (!closed || useLibraryStore.getState().switching) {
        return;
      }
    }
    const viewStore = useViewStore.getState();
    if (viewStore.view.kind === 'trash') {
      return;
    }
    if (viewStore.quickLook) {
      viewStore.setQuickLook(false);
    }

    const prev = get();
    const openSeq = prev.openSeq + 1;
    const sessionSeq = useLibraryStore.getState().sessionSeq;
    const sessionId = useLibraryStore.getState().info?.sessionId ?? null;
    fontFacePool.disposeAll();
    fontFacePool.setSession(sessionSeq);

    set({
      open: true,
      phase: 'loading',
      error: null,
      itemIds: [],
      summaries: {},
      details: {},
      detailLoading: {},
      detailErrors: {},
      ratingBusy: {},
      dirty: false,
      filterQuery: '',
      openSeq,
      sessionSeq,
      sessionId,
    });

    try {
      const resolved = await resolveFontItems(entries, get, openSeq, sessionSeq);
      if (resolved === null || !isActive(get, openSeq, sessionSeq)) {
        return;
      }
      if (resolved.fontIds.length === 0) {
        set({ phase: 'empty', itemIds: [], summaries: {} });
        return;
      }
      set({ phase: 'ready', itemIds: resolved.fontIds, summaries: resolved.summaries });
      void loadDetailsBatched(resolved.fontIds, get, set, openSeq, sessionSeq);
    } catch (error: unknown) {
      if (!isActive(get, openSeq, sessionSeq)) {
        return;
      }
      set({ phase: 'error', error: messageOf(error) });
    }
  },

  closeCompare: () => {
    const state = get();
    if (!state.open) {
      return;
    }
    const wasDirty = state.dirty;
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
    const nextLoading = { ...state.detailLoading };
    delete nextLoading[itemId];
    set({
      itemIds: nextIds,
      summaries: nextSummaries,
      details: nextDetails,
      detailErrors: nextErrors,
      detailLoading: nextLoading,
      phase: nextIds.length === 0 ? 'empty' : state.phase,
    });
  },

  setSampleText: (sampleText) => set({ sampleText, activePresetId: null }),
  applyPreset: (presetId) =>
    set({
      sampleText: ja.fontCompare.presets[presetId].text,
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
    if (!state.open || state.phase !== 'ready' || state.ratingBusy[itemId]) {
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
    const { openSeq, sessionSeq, sessionId } = state;
    set((s) => ({ ratingBusy: { ...s.ratingBusy, [itemId]: true } }));
    try {
      await updateItems([itemId], { rating }, sessionId);
      if (useLibraryStore.getState().sessionSeq !== sessionSeq) {
        return;
      }
      const active = isActive(get, openSeq, sessionSeq);
      syncAfterRating(itemId, !get().open);
      notify(ja.fontCompare.noticeRated(rating), {
        label: ja.fontCompare.undo,
        run: () => {
          void runRatingUndo(get, set, {
            sessionSeq,
            sessionId,
            openSeq,
            itemId,
            expectedRating: rating,
            prevRating,
          });
        },
      });
      if (!active) {
        return;
      }
      set((s) => {
        const curDetail = s.details[itemId];
        const curSummary = s.summaries[itemId];
        return {
          dirty: true,
          summaries: curSummary
            ? { ...s.summaries, [itemId]: { ...curSummary, rating } }
            : s.summaries,
          details: curDetail
            ? {
                ...s.details,
                [itemId]: { ...curDetail, item: { ...curDetail.item, rating } },
              }
            : s.details,
        };
      });
    } catch (error: unknown) {
      if (useLibraryStore.getState().sessionSeq === sessionSeq) {
        notify(ja.common.failed(messageOf(error)));
      }
    } finally {
      if (isActive(get, openSeq, sessionSeq)) {
        set((s) => {
          const nextBusy = { ...s.ratingBusy };
          delete nextBusy[itemId];
          return { ratingBusy: nextBusy };
        });
      }
    }
  },
}));

onLibraryReset(() => {
  useFontCompareStore.getState().resetForLibrary();
});
