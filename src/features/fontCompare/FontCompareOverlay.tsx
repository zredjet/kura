import { useCallback, useEffect, useId, useMemo, useRef, useSyncExternalStore } from 'react';

import { Button } from '../../components/Button/Button';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { SearchIcon } from '../../components/icons/SearchIcon';
import { ja } from '../../i18n/ja';
import { formatCount } from '../../lib/format';
import { isImeKey } from '../../lib/ime';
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

const t = ja.fontCompare;

const FOCUSABLE =
  'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

const FEATURE_KEYS: readonly (keyof FontFeatures)[] = ['liga', 'tnum', 'palt'];

const SORT_KEYS: readonly FontCompareSort[] = ['selected', 'name', 'rating', 'size'];

/**
 * フォント比較ビュー（M29-1）。
 * - `data-font-compare="true"` / `z-index: 17`（Theater 15 / Editor 16 の上、Dialog 20 / Notice 30 / Menu 40 の下）。
 * - `FontFace` は `fontFacePool` で最大 40 件 LRU 仮想化し、閉鎖・切替・アンマウント時に全件解放する。
 * - `Escape` は上位シート・メニュー・ポップオーバー表示中は奪わず、`Tab` / `Shift+Tab` は内側で循環させる。
 */
export function FontCompareOverlay() {
  const open = useFontCompareStore((s) => s.open);
  const phase = useFontCompareStore((s) => s.phase);
  const error = useFontCompareStore((s) => s.error);
  const itemIds = useFontCompareStore((s) => s.itemIds);
  const summaries = useFontCompareStore((s) => s.summaries);
  const details = useFontCompareStore((s) => s.details);
  const ratingBusy = useFontCompareStore((s) => s.ratingBusy);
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
  const cardElementsRef = useRef(new Map<number, HTMLElement>());
  const observerRef = useRef<IntersectionObserver | null>(null);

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

  // アンマウント時の安全解放（ライブラリ切替で親ツリーが降りても FontFace を残さない）
  useEffect(() => {
    return () => {
      fontFacePool.disposeAll();
      if (wasOpenRef.current) {
        const opener = openerRef.current;
        openerRef.current = null;
        if (opener && opener.isConnected) {
          opener.focus();
        }
      }
    };
  }, []);

  // キーボード制御：フォーカストラップ＋Escape（上位ダイアログ・メニュー・ポップオーバー優先）
  useEffect(() => {
    if (!open) {
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      const overlaid =
        document.querySelector('[data-sheet], [role="menu"], [data-popover]') !== null;
      if (overlaid) {
        return;
      }
      if (e.key === 'Tab') {
        const root = rootRef.current;
        if (root) {
          const items = Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE));
          const first = items[0];
          const last = items[items.length - 1];
          if (first && last) {
            const active = document.activeElement;
            if (!root.contains(active)) {
              e.preventDefault();
              (e.shiftKey ? last : first).focus();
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
      if (e.key === 'Escape' && !isImeKey(e)) {
        e.preventDefault();
        e.stopPropagation();
        closeCompare();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open, closeCompare]);

  const hashByIdRef = useRef(new Map<number, string>());
  const sessionSeqRef = useRef(sessionSeq);
  useEffect(() => {
    sessionSeqRef.current = sessionSeq;
  }, [sessionSeq]);

  const displayedIds = useMemo(() => {
    const q = filterQuery.trim().toLowerCase();
    const orderIndex = new Map<number, number>();
    itemIds.forEach((id, idx) => orderIndex.set(id, idx));

    const filtered = itemIds.filter((id) => {
      if (!q) return true;
      const detail = details[id];
      const item = detail?.item ?? summaries[id] ?? getCached(id);
      if (!item) return false;
      const meta = parseFontMetadata(detail?.codecInfo ?? null, item.ext);
      const haystack = [
        item.title,
        item.ext,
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
      const ia = details[a]?.item ?? summaries[a] ?? getCached(a);
      const ib = details[b]?.item ?? summaries[b] ?? getCached(b);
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

  useEffect(() => {
    const next = new Map<number, string>();
    for (const id of itemIds) {
      const hash = details[id]?.item.hash ?? summaries[id]?.hash ?? getCached(id)?.hash;
      if (hash) {
        next.set(id, hash);
      }
    }
    hashByIdRef.current = next;
  }, [itemIds, summaries, details]);

  // IntersectionObserver で可視範囲付近のフォントだけロード（非対応環境は先頭 40 件へフォールバック）
  useEffect(() => {
    if (!open || phase !== 'ready') {
      observerRef.current?.disconnect();
      observerRef.current = null;
      return;
    }

    if (typeof IntersectionObserver === 'undefined') {
      const windowIds = displayedIds.slice(0, MAX_ACTIVE_FONT_FACES);
      const windowSet = new Set(windowIds);
      for (const id of itemIds) {
        fontFacePool.setVisible(id, windowSet.has(id));
      }
      for (const id of windowIds) {
        const hash = hashByIdRef.current.get(id);
        if (hash) {
          fontFacePool.request(id, hash, sessionSeqRef.current);
        }
      }
      return;
    }

    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          const raw = (entry.target as HTMLElement).dataset.fontCard;
          const id = raw ? Number(raw) : Number.NaN;
          if (!Number.isFinite(id)) continue;
          fontFacePool.setVisible(id, entry.isIntersecting);
          if (entry.isIntersecting) {
            const hash = hashByIdRef.current.get(id);
            if (hash) {
              fontFacePool.request(id, hash, sessionSeqRef.current);
            }
          }
        }
      },
      {
        root: scrollRef.current,
        rootMargin: '200px 0px',
        threshold: 0.01,
      },
    );
    observerRef.current = observer;

    for (const el of cardElementsRef.current.values()) {
      observer.observe(el);
    }

    return () => {
      observer.disconnect();
      if (observerRef.current === observer) {
        observerRef.current = null;
      }
    };
  }, [open, phase, displayedIds, itemIds]);

  const observeCard = useCallback((itemId: number, el: HTMLElement | null) => {
    const prev = cardElementsRef.current.get(itemId);
    if (prev && observerRef.current) {
      observerRef.current.unobserve(prev);
    }
    if (el) {
      cardElementsRef.current.set(itemId, el);
      observerRef.current?.observe(el);
    } else {
      cardElementsRef.current.delete(itemId);
      fontFacePool.setVisible(itemId, false);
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
          <div className={columns === 2 ? styles.gridTwo : styles.gridOne}>
            {displayedIds.map((id) => (
              <FontCompareCard
                key={id}
                itemId={id}
                summary={summaries[id] ?? getCached(id)}
                detail={details[id]}
                faceState={faceSnapshot[id] ?? { status: 'idle', family: null, error: null }}
                sampleText={sampleText}
                fontSize={fontSize}
                fontWeight={fontWeight}
                lineHeight={lineHeight}
                letterSpacing={letterSpacing}
                features={features}
                cardSurface={cardSurface}
                ratingBusy={Boolean(ratingBusy[id])}
                onRate={(targetId, next) => void rateItem(targetId, next)}
                onRemove={removeItem}
                observeCard={observeCard}
              />
            ))}
          </div>
        )}
      </main>
    </div>
  );
}
