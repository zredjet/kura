import { useVirtualizer } from '@tanstack/react-virtual';
import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useSyncExternalStore,
} from 'react';

import { Button } from '../../components/Button/Button';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { SearchIcon } from '../../components/icons/SearchIcon';
import { jaLibrary } from '../../i18n/ja/library';
import { formatCount } from '../../lib/format';
import { isImeKey } from '../../lib/ime';
import { isReplayed, isTextEntry } from '../../lib/keys';
import { getCached, useItemCacheVersion } from '../../stores/itemCache';
import { FontCompareCard } from './FontCompareCard';
import {
  FONT_PRESET_IDS,
  fontFacePool,
  type FontCompareSort,
  useFontCompareStore,
} from './fontCompareStore';
import { MAX_ACTIVE_FONT_FACES } from './fontFacePool';
import { type FontFeatures, parseFontMetadata } from './fontMetadata';
import styles from './FontCompareOverlay.module.css';

const t = jaLibrary.fontCompare;

const FOCUSABLE =
  'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

const FEATURE_KEYS: readonly (keyof FontFeatures)[] = ['liga', 'tnum', 'palt'];

const SORT_KEYS: readonly FontCompareSort[] = ['selected', 'name', 'rating', 'size'];

const ROW_GAP_PX = 12;
const FALLBACK_VISIBLE_ITEMS = 20;

const IDLE_FACE_STATE = Object.freeze({
  status: 'idle' as const,
  family: null,
  error: null,
});

function collectTabStops(root: HTMLElement): {
  inside: HTMLElement[];
  noticeButtons: HTMLElement[];
  all: HTMLElement[];
} {
  const inside = Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE));
  const noticeButtons = Array.from(
    document.querySelectorAll<HTMLElement>('[data-notice] button:not(:disabled)'),
  );
  return { inside, noticeButtons, all: [...inside, ...noticeButtons] };
}

/**
 * フォント比較ビュー（M29-1）。
 * - `data-font-compare="true"` / `z-index: 17`（Theater 15 / Editor 16 の上、Dialog 20 / Notice 30 / Menu 40 の下）。
 * - `@tanstack/react-virtual` でカード行（1 列／2 列）を仮想スクロール化し、可視行＋小さなオーバースキャンのみ
 *   DOM マウント・`getItemDetail` 取得・`FontFacePool` ロードを行う。
 * - `Escape` は検索欄クリア・入力欄 blur・上位オーバーレイ譲渡を正しく扱い、
 *   `Tab` / `Shift+Tab` は `[data-notice]` の「元に戻す」ボタンも含めて循環させる。
 */
export function FontCompareOverlay() {
  const open = useFontCompareStore((s) => s.open);
  const phase = useFontCompareStore((s) => s.phase);
  const error = useFontCompareStore((s) => s.error);
  const itemIds = useFontCompareStore((s) => s.itemIds);
  const summaries = useFontCompareStore((s) => s.summaries);
  const details = useFontCompareStore((s) => s.details);
  const ratingBusy = useFontCompareStore((s) => s.ratingBusy);
  const openSeq = useFontCompareStore((s) => s.openSeq);
  const sessionSeq = useFontCompareStore((s) => s.sessionSeq);

  const sampleText = useFontCompareStore((s) => s.sampleText);
  const activePresetId = useFontCompareStore((s) => s.activePresetId);
  const fontSize = useFontCompareStore((s) => s.fontSize);
  const fontWeight = useFontCompareStore((s) => s.fontWeight);
  const lineHeight = useFontCompareStore((s) => s.lineHeight);
  const letterSpacing = useFontCompareStore((s) => s.letterSpacing);
  const features = useFontCompareStore((s) => s.features);
  const cardSurface = useFontCompareStore((s) => s.cardSurface);
  const columns = useFontCompareStore((s) => s.columns);
  const sortBy = useFontCompareStore((s) => s.sortBy);
  const filterQuery = useFontCompareStore((s) => s.filterQuery);

  const closeCompare = useFontCompareStore((s) => s.closeCompare);
  const removeItem = useFontCompareStore((s) => s.removeItem);
  const requestDetails = useFontCompareStore((s) => s.requestDetails);
  const setSampleText = useFontCompareStore((s) => s.setSampleText);
  const applyPreset = useFontCompareStore((s) => s.applyPreset);
  const setFontSize = useFontCompareStore((s) => s.setFontSize);
  const setFontWeight = useFontCompareStore((s) => s.setFontWeight);
  const setLineHeight = useFontCompareStore((s) => s.setLineHeight);
  const setLetterSpacing = useFontCompareStore((s) => s.setLetterSpacing);
  const toggleFeature = useFontCompareStore((s) => s.toggleFeature);
  const setCardSurface = useFontCompareStore((s) => s.setCardSurface);
  const setColumns = useFontCompareStore((s) => s.setColumns);
  const setSortBy = useFontCompareStore((s) => s.setSortBy);
  const setFilterQuery = useFontCompareStore((s) => s.setFilterQuery);
  const rateItem = useFontCompareStore((s) => s.rateItem);

  useItemCacheVersion((s) => s.version);
  const faceSnapshot = useSyncExternalStore(
    fontFacePool.subscribe,
    fontFacePool.getSnapshot,
    fontFacePool.getSnapshot,
  );

  const titleId = useId();
  const rootRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLElement>(null);
  const openerRef = useRef<HTMLElement | null>(null);
  const wasOpenRef = useRef(false);
  const prevVisibleSetRef = useRef(new Set<number>());

  // 開いた時点のフォーカス元を記憶し、閉じたら返す（TriageOverlay / Dialog と同じ流儀）
  useEffect(() => {
    if (open && !wasOpenRef.current) {
      openerRef.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      rootRef.current?.focus({ preventScroll: true });
    } else if (!open && wasOpenRef.current) {
      const opener = openerRef.current;
      openerRef.current = null;
      if (opener && opener.isConnected) {
        opener.focus();
      }
    }
    wasOpenRef.current = open;
  }, [open]);

  // アンマウント時の安全解放（StrictMode 再マウント時に再フォーカスできるようフラグも戻す）
  useEffect(() => {
    return () => {
      fontFacePool.disposeAll();
      if (wasOpenRef.current) {
        wasOpenRef.current = false;
        const opener = openerRef.current;
        openerRef.current = null;
        if (opener && opener.isConnected) opener.focus();
      }
    };
  }, []);

  // キーボード制御：フォーカストラップ（通知 Undo 含む）＋入力保護付き Escape
  useEffect(() => {
    if (!open) {
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || isReplayed(e) || isImeKey(e)) {
        return;
      }
      const overlaid =
        document.querySelector(
          '[data-sheet], [role="menu"], [data-popover], [data-editor], [data-triage]',
        ) !== null;
      if (overlaid) {
        return;
      }
      if (e.key === 'Tab') {
        const root = rootRef.current;
        if (root) {
          const { inside, noticeButtons, all } = collectTabStops(root);
          const first = all[0];
          const last = all[all.length - 1];
          const lastInside = inside[inside.length - 1];
          const firstNotice = noticeButtons[0];
          if (first && last) {
            const active = document.activeElement;
            const insideAny = active instanceof Node && all.includes(active as HTMLElement);
            if (!insideAny && !root.contains(active)) {
              e.preventDefault();
              (e.shiftKey ? last : first).focus();
              return;
            }
            // オーバーレイ末尾 ⇔ 可視トースト「元に戻す」を確実に橋渡しする
            if (!e.shiftKey && firstNotice && active === lastInside) {
              e.preventDefault();
              firstNotice.focus();
              return;
            }
            if (e.shiftKey && firstNotice && lastInside && active === firstNotice) {
              e.preventDefault();
              lastInside.focus();
              return;
            }
            if (e.shiftKey && (active === first || active === root)) {
              e.preventDefault();
              last.focus();
              return;
            }
            if (!e.shiftKey && active === last) {
              e.preventDefault();
              first.focus();
              return;
            }
          }
        }
        return;
      }
      if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
        const target = e.target;
        if (target instanceof HTMLInputElement && target.type === 'search') {
          e.preventDefault();
          e.stopPropagation();
          if (useFontCompareStore.getState().filterQuery !== '') {
            useFontCompareStore.getState().setFilterQuery('');
          } else {
            target.blur();
            rootRef.current?.focus({ preventScroll: true });
          }
          return;
        }
        if (isTextEntry(target) || target instanceof HTMLSelectElement) {
          e.preventDefault();
          e.stopPropagation();
          if (target instanceof HTMLElement) {
            target.blur();
          }
          rootRef.current?.focus({ preventScroll: true });
          return;
        }
        e.preventDefault();
        e.stopPropagation();
        closeCompare();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open, closeCompare]);

  // 絞り込み・並び替えはサマリ情報ベースで O(N) 処理する（未取得 details の JSON パースを全件へ広げない）
  const displayedIds = useMemo(() => {
    const q = filterQuery.trim().toLowerCase();
    const orderIndex = new Map<number, number>();
    itemIds.forEach((id, idx) => orderIndex.set(id, idx));

    const filtered = !q
      ? itemIds
      : itemIds.filter((id) => {
          const detail = details[id];
          const item = detail?.item ?? summaries[id] ?? getCached(id);
          if (!item) return false;
          if (item.title.toLowerCase().includes(q) || item.ext.toLowerCase().includes(q)) {
            return true;
          }
          if (!detail) return false;
          const meta = parseFontMetadata(detail.codecInfo, item.ext);
          const haystack = [
            meta.family ?? '',
            meta.style ?? '',
            meta.fullName ?? '',
            meta.postscriptName ?? '',
          ]
            .join(' ')
            .toLowerCase();
          return haystack.includes(q);
        });

    if (sortBy === 'selected') {
      return filtered;
    }

    const sorted = [...filtered];
    sorted.sort((a, b) => {
      const ia = summaries[a] ?? details[a]?.item ?? getCached(a);
      const ib = summaries[b] ?? details[b]?.item ?? getCached(b);
      if (sortBy === 'name') {
        const cmp = (ia?.title ?? '').localeCompare(ib?.title ?? '', 'ja');
        return cmp !== 0 ? cmp : (orderIndex.get(a) ?? 0) - (orderIndex.get(b) ?? 0);
      }
      if (sortBy === 'rating') {
        const diff = (ib?.rating ?? 0) - (ia?.rating ?? 0);
        return diff !== 0 ? diff : (orderIndex.get(a) ?? 0) - (orderIndex.get(b) ?? 0);
      }
      const diff = (ib?.sizeBytes ?? 0) - (ia?.sizeBytes ?? 0);
      return diff !== 0 ? diff : (orderIndex.get(a) ?? 0) - (orderIndex.get(b) ?? 0);
    });
    return sorted;
  }, [itemIds, summaries, details, filterQuery, sortBy]);

  const rowCount = Math.ceil(displayedIds.length / columns);
  const estimateRowHeight = Math.max(180, Math.round(fontSize * lineHeight * 2 + 120)) + ROW_GAP_PX;

  // React Compiler は使っていないので、メモ化できない API の警告は当てはまらない
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    enabled: open,
    count: rowCount,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => estimateRowHeight,
    overscan: 2,
  });

  // 再オープン・検索・並び替え・列数切替時は先頭へ戻す
  useLayoutEffect(() => {
    if (!open) {
      return;
    }
    const scroller = scrollRef.current;
    if (scroller) {
      if (typeof scroller.scrollTo === 'function') {
        scroller.scrollTo({ top: 0 });
      } else {
        scroller.scrollTop = 0;
      }
    }
    virtualizer.scrollToOffset(0);
  }, [open, openSeq, filterQuery, sortBy, columns, virtualizer]);

  // 高さに影響する状態変化のたびに全行キャッシュを再計測し、マウント済み行の translateY 重なりを防ぐ
  useLayoutEffect(() => {
    if (!open) {
      return;
    }
    virtualizer.measure();
    // measure() 直後は旧 flat キャッシュが残り delta===0 で itemSizeCache が空のままになり得るため、
    // 先に getVirtualItems() で見積もりキャッシュを再構築してからマウント済み行を実測する
    virtualizer.getVirtualItems();
    const scroller = scrollRef.current;
    if (!scroller) {
      return;
    }
    for (const rowEl of scroller.querySelectorAll<HTMLElement>('[data-index]')) {
      virtualizer.measureElement(rowEl);
    }
  }, [
    open,
    openSeq,
    columns,
    fontSize,
    lineHeight,
    letterSpacing,
    fontWeight,
    features,
    sampleText,
    sortBy,
    displayedIds,
    virtualizer,
  ]);

  const virtualRows = virtualizer.getVirtualItems();

  // jsdom などスクロールコンテナの高さが 0 で virtualRows が空になる環境では先頭ウインドウのみ描画する
  const renderedRowIndices = useMemo(() => {
    if (virtualRows.length > 0) {
      return virtualRows.map((vr) => ({
        index: vr.index,
        start: vr.start,
        virtual: true,
      }));
    }
    const fallbackRows = Math.min(rowCount, Math.ceil(FALLBACK_VISIBLE_ITEMS / columns));
    return Array.from({ length: fallbackRows }, (_, index) => ({
      index,
      start: index * estimateRowHeight,
      virtual: false,
    }));
  }, [virtualRows, rowCount, columns, estimateRowHeight]);

  const visibleItemIds = useMemo(() => {
    const out: number[] = [];
    for (const row of renderedRowIndices) {
      const base = row.index * columns;
      for (let col = 0; col < columns; col += 1) {
        const id = displayedIds[base + col];
        if (id !== undefined) {
          out.push(id);
        }
      }
    }
    return out;
  }, [renderedRowIndices, columns, displayedIds]);

  // 可視範囲のみ ItemDetail を遅延取得し、FontFacePool の可視集合とロード要求を同期する
  useEffect(() => {
    if (!open || phase !== 'ready') {
      for (const prevId of prevVisibleSetRef.current) {
        fontFacePool.setVisible(prevId, false);
      }
      prevVisibleSetRef.current.clear();
      return;
    }

    const nextVisibleSet = new Set(visibleItemIds);
    for (const prevId of prevVisibleSetRef.current) {
      if (!nextVisibleSet.has(prevId)) {
        fontFacePool.setVisible(prevId, false);
      }
    }
    const state = useFontCompareStore.getState();
    for (const id of visibleItemIds) {
      fontFacePool.setVisible(id, true);
      const hash = state.summaries[id]?.hash ?? state.details[id]?.item.hash ?? getCached(id)?.hash;
      if (hash) {
        fontFacePool.request(id, hash, sessionSeq);
      }
    }
    prevVisibleSetRef.current = nextVisibleSet;
    requestDetails(visibleItemIds);
  }, [open, openSeq, phase, visibleItemIds, sessionSeq, requestDetails]);

  const handleRate = useCallback(
    (targetId: number, next: number) => {
      void rateItem(targetId, next);
    },
    [rateItem],
  );

  const handleRemove = useCallback(
    (targetId: number) => {
      removeItem(targetId);
    },
    [removeItem],
  );

  const handleRetry = useCallback((targetId: number) => {
    const state = useFontCompareStore.getState();
    const hash =
      state.summaries[targetId]?.hash ??
      state.details[targetId]?.item.hash ??
      getCached(targetId)?.hash;
    if (hash) {
      fontFacePool.retry(targetId, hash, state.sessionSeq);
    }
  }, []);

  if (!open) {
    return null;
  }

  const activeFaceCount = fontFacePool.getActiveCount();
  const countLabel =
    filterQuery.trim() !== ''
      ? t.countFiltered(formatCount(displayedIds.length), formatCount(itemIds.length))
      : t.count(formatCount(itemIds.length));

  const useAbsoluteVirtual = virtualRows.length > 0;
  const totalHeight = virtualizer.getTotalSize();

  return (
    <div
      ref={rootRef}
      className={styles.overlay}
      data-font-compare="true"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      tabIndex={-1}
    >
      <header className={styles.header}>
        <div className={styles.titleGroup}>
          <h2 id={titleId} className={styles.title}>
            {t.title}
          </h2>
          {phase === 'ready' && <span className={styles.countBadge}>{countLabel}</span>}
          {phase === 'ready' && itemIds.length > MAX_ACTIVE_FONT_FACES && (
            <span className={styles.poolBadge}>
              {t.activeFaces(formatCount(activeFaceCount), formatCount(MAX_ACTIVE_FONT_FACES))}
            </span>
          )}
        </div>

        <div className={styles.headerControls}>
          <label className={styles.searchWrap}>
            <SearchIcon size={14} strokeWidth={1.9} />
            <input
              type="search"
              className={styles.searchInput}
              value={filterQuery}
              placeholder={t.filterPlaceholder}
              aria-label={t.filterLabel}
              onChange={(e) => setFilterQuery(e.target.value)}
            />
          </label>

          <select
            className={styles.select}
            aria-label={t.sortLabel}
            value={sortBy}
            onChange={(e) => setSortBy(e.target.value as FontCompareSort)}
          >
            {SORT_KEYS.map((key) => (
              <option key={key} value={key}>
                {t.sorts[key]}
              </option>
            ))}
          </select>

          <div className={styles.segmented} role="group" aria-label={t.layoutLabel}>
            <button
              type="button"
              className={styles.segButton}
              aria-pressed={columns === 1}
              onClick={() => setColumns(1)}
            >
              {t.columnsOne}
            </button>
            <button
              type="button"
              className={styles.segButton}
              aria-pressed={columns === 2}
              onClick={() => setColumns(2)}
            >
              {t.columnsTwo}
            </button>
          </div>

          <div className={styles.segmented} role="group" aria-label={t.surfaceLabel}>
            <button
              type="button"
              className={styles.segButton}
              aria-pressed={cardSurface === 'dark'}
              onClick={() => setCardSurface('dark')}
            >
              {t.surfaceDark}
            </button>
            <button
              type="button"
              className={styles.segButton}
              aria-pressed={cardSurface === 'light'}
              onClick={() => setCardSurface('light')}
            >
              {t.surfaceLight}
            </button>
          </div>

          <button
            type="button"
            className={styles.closeButton}
            aria-label={t.close}
            title={`${t.close}（Esc）`}
            onClick={closeCompare}
          >
            <CloseIcon size={16} strokeWidth={2.2} />
          </button>
        </div>
      </header>

      <section className={styles.controlsBar} aria-label={t.controlsLabel}>
        <div className={styles.sampleRow}>
          <textarea
            className={styles.sampleInput}
            rows={2}
            value={sampleText}
            aria-label={t.sampleLabel}
            placeholder={t.samplePlaceholder}
            onChange={(e) => setSampleText(e.target.value)}
          />
          <div className={styles.presets} role="group" aria-label={t.presetsLabel}>
            {FONT_PRESET_IDS.map((presetId) => (
              <button
                key={presetId}
                type="button"
                className={styles.presetButton}
                aria-pressed={activePresetId === presetId}
                onClick={() => applyPreset(presetId)}
              >
                {t.presets[presetId].label}
              </button>
            ))}
          </div>
        </div>

        <div className={styles.typographyRow}>
          <label className={styles.sliderField}>
            <span className={styles.sliderLabel}>{t.sizeLabel}</span>
            <input
              type="range"
              className={styles.slider}
              min={12}
              max={96}
              step={1}
              value={fontSize}
              aria-label={t.sizeLabel}
              onChange={(e) => setFontSize(Number(e.target.value))}
            />
            <span className={styles.sliderValue}>{t.sizeValue(fontSize)}</span>
          </label>

          <label className={styles.sliderField}>
            <span className={styles.sliderLabel}>{t.weightLabel}</span>
            <input
              type="range"
              className={styles.slider}
              min={100}
              max={900}
              step={50}
              value={fontWeight}
              aria-label={t.weightLabel}
              onChange={(e) => setFontWeight(Number(e.target.value))}
            />
            <span className={styles.sliderValue}>{t.weightValue(fontWeight)}</span>
          </label>

          <label className={styles.sliderField}>
            <span className={styles.sliderLabel}>{t.lineHeightLabel}</span>
            <input
              type="range"
              className={styles.slider}
              min={1.0}
              max={2.4}
              step={0.05}
              value={lineHeight}
              aria-label={t.lineHeightLabel}
              onChange={(e) => setLineHeight(Number(e.target.value))}
            />
            <span className={styles.sliderValue}>{t.lineHeightValue(lineHeight.toFixed(2))}</span>
          </label>

          <label className={styles.sliderField}>
            <span className={styles.sliderLabel}>{t.letterSpacingLabel}</span>
            <input
              type="range"
              className={styles.slider}
              min={-0.1}
              max={0.4}
              step={0.01}
              value={letterSpacing}
              aria-label={t.letterSpacingLabel}
              onChange={(e) => setLetterSpacing(Number(e.target.value))}
            />
            <span className={styles.sliderValue}>
              {t.letterSpacingValue(letterSpacing.toFixed(2))}
            </span>
          </label>

          <div className={styles.featureGroup} role="group" aria-label={t.featuresLabel}>
            {FEATURE_KEYS.map((key) => (
              <button
                key={key}
                type="button"
                className={styles.featureToggle}
                aria-pressed={features[key]}
                onClick={() => toggleFeature(key)}
              >
                {t.features[key]}
              </button>
            ))}
          </div>
        </div>
      </section>

      <main ref={scrollRef} className={styles.main}>
        {phase === 'loading' && (
          <div className={styles.stateCard}>
            <p className={styles.stateHint}>{t.loading}</p>
          </div>
        )}

        {phase === 'error' && (
          <div className={styles.stateCard}>
            <h3 className={styles.stateTitle}>{t.emptyTitle}</h3>
            {error && <p className={styles.stateHint}>{error}</p>}
            <Button size="sm" onClick={closeCompare}>
              {t.close}
            </Button>
          </div>
        )}

        {phase === 'empty' && (
          <div className={styles.stateCard}>
            <h3 className={styles.stateTitle}>{t.emptyTitle}</h3>
            <p className={styles.stateHint}>{t.emptyHint}</p>
            <Button size="sm" onClick={closeCompare}>
              {t.close}
            </Button>
          </div>
        )}

        {phase === 'ready' && displayedIds.length === 0 && (
          <div className={styles.stateCard}>
            <h3 className={styles.stateTitle}>{t.filterEmptyTitle}</h3>
            <p className={styles.stateHint}>{t.filterEmptyHint}</p>
          </div>
        )}

        {phase === 'ready' && displayedIds.length > 0 && (
          <div
            className={useAbsoluteVirtual ? styles.virtualCanvas : styles.gridOne}
            style={useAbsoluteVirtual ? { height: `${totalHeight}px` } : undefined}
          >
            {renderedRowIndices.map((row) => {
              const base = row.index * columns;
              const rowIds: number[] = [];
              for (let col = 0; col < columns; col += 1) {
                const id = displayedIds[base + col];
                if (id !== undefined) {
                  rowIds.push(id);
                }
              }
              return (
                <div
                  key={row.index}
                  data-index={row.index}
                  ref={useAbsoluteVirtual ? virtualizer.measureElement : undefined}
                  className={useAbsoluteVirtual ? styles.virtualRow : undefined}
                  style={
                    useAbsoluteVirtual ? { transform: `translateY(${row.start}px)` } : undefined
                  }
                >
                  <div className={columns === 2 ? styles.gridTwo : styles.gridOne}>
                    {rowIds.map((id) => (
                      <FontCompareCard
                        key={id}
                        itemId={id}
                        summary={summaries[id] ?? getCached(id)}
                        detail={details[id]}
                        faceState={faceSnapshot[id] ?? IDLE_FACE_STATE}
                        sampleText={sampleText}
                        fontSize={fontSize}
                        fontWeight={fontWeight}
                        lineHeight={lineHeight}
                        letterSpacing={letterSpacing}
                        features={features}
                        cardSurface={cardSurface}
                        ratingBusy={Boolean(ratingBusy[id])}
                        onRate={handleRate}
                        onRemove={handleRemove}
                        onRetry={handleRetry}
                      />
                    ))}
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </main>
    </div>
  );
}
