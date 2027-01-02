import {
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useId,
  useRef,
  useState,
} from 'react';

import { Button } from '../../../components/Button/Button';
import { Dialog } from '../../../components/Dialog/Dialog';
import { ImageIcon } from '../../../components/icons/ImageIcon';
import { SearchIcon } from '../../../components/icons/SearchIcon';
import { MediaImage } from '../../../components/MediaImage/MediaImage';
import { jaApp } from '../../../i18n/ja/app';
import { editor } from '../../../i18n/ja/editor';
import type { EditChainTargetDto } from '../../../ipc/edit';
import { getItems, isUnitEntry, type ItemSummaryDto, queryIds } from '../../../ipc/items';
import { formatCount } from '../../../lib/format';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './LayersPanel.module.css';
import { dismissSheet } from '../editorSave';
import { addImageLayerFromPicker } from './imageStore';

const t = editor;
/** 1 ページあたりの画像詳細取得件数（`items_get` 上限 200 以内）。 */
export const IMAGE_PICKER_PAGE_SIZE = 120;
const SEARCH_DEBOUNCE_MS = 150;

/**
 * SQL フィルタ `type:image` を前置した検索クエリを組み立てる（docs/search-query.md §2–3）。
 * 入力に OR 演算子 `|` が含まれていても優先順位が崩れないよう括弧で包む。
 */
export function buildImagePickerQuery(rawQuery: string): string {
  const trimmed = rawQuery.trim();
  return trimmed.length > 0 ? `type:image (${trimmed})` : 'type:image';
}

export interface AddImageLayerSheetProps {
  target?: EditChainTargetDto;
  at?: number | null;
}

/** 形式バッジの表記（`PNG` / `JPEG` 等）。 */
function formatBadge(ext: string): string {
  const lower = ext.toLowerCase();
  return t.formats[lower] ?? ext.toUpperCase();
}

/** `Error` や生 Tauri の `{ message }` オブジェクトから表示用メッセージを安全に取り出す。 */
function errorMessage(err: unknown): string {
  if (err instanceof Error) return err.message;
  if (typeof err === 'object' && err !== null && 'message' in err) {
    const msg = (err as { message?: unknown }).message;
    if (typeof msg === 'string' && msg.length > 0) return msg;
  }
  return String(err);
}

/**
 * ライブラリから画像レイヤーを追加するモーダルシート（M22 段 5）。
 *
 * - `EditorSheets` 経由で `Dialog` として表示するため、シート排他（`‹` / `⌘W` / 背後の `⌘S`/`⌘Z`/ツールキーのブロック、
 *   `Escape` でシートのみ閉じる）をすべて自動継承する。
 * - `queryIds({ kind: 'all' }, { query: buildImagePickerQuery(...) })` で SQLite 側で画像のみに絞り込み、
 *   1 回の `getItems` で初期ページを取得し、残件がある場合は「さらに読み込む」で段階的に追記する。
 * - 検索入力（`aria-activedescendant`）とリスト内 `<button role="option">` の単一タブストップ・フォーカス追従・
 *   `scrollIntoView` を備える。
 */
export function AddImageLayerSheet({ target, at }: AddImageLayerSheetProps) {
  const titleId = useId();
  const listId = useId();
  const [query, setQuery] = useState('');
  const [items, setItems] = useState<ItemSummaryDto[]>([]);
  const [totalCount, setTotalCount] = useState(0);
  const [loadedIdCount, setLoadedIdCount] = useState(0);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [submitting, setSubmitting] = useState(false);

  const searchRef = useRef<HTMLInputElement>(null);
  const optionRefs = useRef<Map<number, HTMLButtonElement>>(new Map());
  const allIdsRef = useRef<number[]>([]);
  const reqSeqRef = useRef(0);
  const loadingMoreRef = useRef(false);
  const submittingRef = useRef(false);
  const mountedRef = useRef(true);
  const initialRef = useRef(true);

  const optionIdOf = (id: number) => `${listId}-opt-${id}`;

  useEffect(() => {
    mountedRef.current = true;
    searchRef.current?.focus();
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadImages = useCallback(async (q: string) => {
    const seq = ++reqSeqRef.current;
    loadingMoreRef.current = false;
    setLoading(true);
    setLoadingMore(false);
    setError(null);
    allIdsRef.current = [];
    setTotalCount(0);
    setLoadedIdCount(0);
    try {
      const idList = await queryIds({ kind: 'all' }, { query: buildImagePickerQuery(q) });
      if (!mountedRef.current || seq !== reqSeqRef.current) return;

      const rawIds: number[] = [];
      for (let i = 0; i < idList.ids.length; i++) {
        const id = idList.ids[i];
        if (id !== undefined && !isUnitEntry(id)) rawIds.push(id);
      }
      allIdsRef.current = rawIds;
      setTotalCount(rawIds.length);

      const firstChunk = rawIds.slice(0, IMAGE_PICKER_PAGE_SIZE);
      const fetched = firstChunk.length > 0 ? await getItems(firstChunk) : [];
      if (!mountedRef.current || seq !== reqSeqRef.current) return;

      const images = fetched.filter((item) => item.kind === 'image');
      setLoadedIdCount(firstChunk.length);
      setItems(images);
      setSelectedId((prev) => {
        if (prev !== null && images.some((it) => it.id === prev)) return prev;
        return images[0]?.id ?? null;
      });
      setLoading(false);
    } catch (err: unknown) {
      if (!mountedRef.current || seq !== reqSeqRef.current) return;
      setItems([]);
      setSelectedId(null);
      setError(errorMessage(err));
      setLoading(false);
    }
  }, []);

  const loadMore = useCallback(async () => {
    if (loading || loadingMore || loadingMoreRef.current) return;
    const allIds = allIdsRef.current;
    if (loadedIdCount >= allIds.length) return;
    const seq = reqSeqRef.current;
    const nextChunk = allIds.slice(loadedIdCount, loadedIdCount + IMAGE_PICKER_PAGE_SIZE);
    if (nextChunk.length === 0) return;
    loadingMoreRef.current = true;
    setLoadingMore(true);
    try {
      const fetched = await getItems(nextChunk);
      if (!mountedRef.current || seq !== reqSeqRef.current) return;
      const moreImages = fetched.filter((item) => item.kind === 'image');
      setItems((prev) => {
        if (moreImages.length === 0) return prev;
        const seen = new Set(prev.map((it) => it.id));
        const added = moreImages.filter((it) => !seen.has(it.id));
        return added.length > 0 ? [...prev, ...added] : prev;
      });
      setLoadedIdCount((prev) => prev + nextChunk.length);
      loadingMoreRef.current = false;
      setLoadingMore(false);
    } catch (err: unknown) {
      if (!mountedRef.current || seq !== reqSeqRef.current) return;
      setError(errorMessage(err));
      loadingMoreRef.current = false;
      setLoadingMore(false);
    }
  }, [loading, loadingMore, loadedIdCount]);

  useEffect(() => {
    if (initialRef.current) {
      initialRef.current = false;
      void loadImages(query);
      return;
    }
    const timer = setTimeout(() => {
      void loadImages(query);
    }, SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [query, loadImages]);

  const submitItem = useCallback(
    (itemId: number | null) => {
      if (itemId === null || submittingRef.current) return;
      submittingRef.current = true;
      setSubmitting(true);
      const ok = addImageLayerFromPicker(itemId, { target, at });
      if (!ok && mountedRef.current) {
        submittingRef.current = false;
        setSubmitting(false);
      }
    },
    [target, at],
  );

  const selectAndReveal = useCallback((nextId: number, moveFocus: boolean) => {
    setSelectedId(nextId);
    const el = optionRefs.current.get(nextId);
    if (moveFocus) el?.focus();
    el?.scrollIntoView?.({ block: 'nearest' });
  }, []);

  const moveSelection = useCallback(
    (delta: number, moveFocus: boolean) => {
      if (items.length === 0) return;
      const curIdx = selectedId === null ? -1 : items.findIndex((it) => it.id === selectedId);
      const nextIdx =
        curIdx < 0
          ? delta > 0
            ? 0
            : items.length - 1
          : Math.max(0, Math.min(items.length - 1, curIdx + delta));
      const next = items[nextIdx];
      if (next) selectAndReveal(next.id, moveFocus);
    },
    [items, selectedId, selectAndReveal],
  );

  const onSearchKeyDown = (e: ReactKeyboardEvent<HTMLInputElement>) => {
    if (isImeKey(e)) return;
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      moveSelection(1, false);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      moveSelection(-1, false);
    } else if (e.key === 'Enter' && selectedId !== null && !submitting) {
      e.preventDefault();
      submitItem(selectedId);
    }
  };

  const onOptionKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    if (isImeKey(e)) return;
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      moveSelection(1, true);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      moveSelection(-1, true);
    } else if (e.key === 'Home' && items.length > 0) {
      e.preventDefault();
      selectAndReveal(items[0]!.id, true);
    } else if (e.key === 'End' && items.length > 0) {
      e.preventDefault();
      selectAndReveal(items[items.length - 1]!.id, true);
    } else if (e.key === 'Enter' && selectedId !== null && !submitting) {
      e.preventDefault();
      submitItem(selectedId);
    }
  };

  const trimmed = query.trim();
  const remaining = Math.max(0, totalCount - loadedIdCount);

  return (
    <Dialog labelledBy={titleId} onClose={dismissSheet} size="md">
      <div className={styles.imagePickerRoot}>
        <h2 id={titleId} className={editorStyles.sheetTitle}>
          {t.layers.addImageTitle}
        </h2>
        <div className={styles.imagePickerSearchWrap}>
          <SearchIcon size={14} />
          <input
            ref={searchRef}
            type="search"
            className={styles.imagePickerSearch}
            aria-label={t.layers.addImageSearchLabel}
            aria-controls={listId}
            aria-activedescendant={
              !loading && error === null && selectedId !== null ? optionIdOf(selectedId) : undefined
            }
            placeholder={t.layers.addImageSearchPlaceholder}
            value={query}
            autoComplete="off"
            spellCheck={false}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={onSearchKeyDown}
          />
        </div>
        <div className={styles.imagePickerBody}>
          {loading ? (
            <p className={styles.imagePickerState} role="status">
              {t.layers.addImageLoading}
            </p>
          ) : error !== null ? (
            <div className={styles.imagePickerError} role="alert">
              <p className={editorStyles.sheetMessage}>{t.layers.addImageLoadFailed(error)}</p>
              <Button size="sm" onClick={() => void loadImages(query)}>
                {t.layers.addImageRetry}
              </Button>
            </div>
          ) : items.length === 0 ? (
            <p className={styles.imagePickerState}>
              {trimmed.length > 0 ? t.layers.addImageNoMatch : t.layers.addImageEmpty}
            </p>
          ) : (
            <>
              <div
                id={listId}
                className={styles.imagePickerList}
                role="listbox"
                aria-label={t.layers.addImageListLabel}
              >
                {items.map((item) => {
                  const selected = item.id === selectedId;
                  const dims =
                    item.width && item.height
                      ? t.size(formatCount(item.width), formatCount(item.height))
                      : null;
                  return (
                    <button
                      key={item.id}
                      ref={(el) => {
                        if (el) optionRefs.current.set(item.id, el);
                        else optionRefs.current.delete(item.id);
                      }}
                      id={optionIdOf(item.id)}
                      type="button"
                      role="option"
                      aria-selected={selected}
                      tabIndex={selected ? 0 : -1}
                      className={styles.imagePickerRow}
                      data-selected={selected || undefined}
                      onClick={() => setSelectedId(item.id)}
                      onDoubleClick={() => submitItem(item.id)}
                      onKeyDown={onOptionKeyDown}
                    >
                      <span className={styles.imagePickerThumb} aria-hidden="true">
                        <MediaImage
                          source={item}
                          size="s"
                          fit="cover"
                          box={{ w: 36, h: 36 }}
                          className={styles.imagePickerThumbImg}
                          fallback={<ImageIcon size={16} />}
                        />
                      </span>
                      <span className={styles.imagePickerInfo}>
                        <span className={styles.imagePickerTitle}>{item.title}</span>
                        <span className={styles.imagePickerMeta}>
                          {dims && <span>{dims}</span>}
                        </span>
                      </span>
                      <span className={editorStyles.badge}>{formatBadge(item.ext)}</span>
                    </button>
                  );
                })}
              </div>
              {remaining > 0 && (
                <div className={styles.imagePickerMoreWrap}>
                  <Button size="sm" disabled={loadingMore} onClick={() => void loadMore()}>
                    {loadingMore
                      ? t.layers.addImageLoadingMore
                      : t.layers.addImageLoadMore(formatCount(remaining))}
                  </Button>
                </div>
              )}
            </>
          )}
        </div>
        <footer className={editorStyles.sheetActions}>
          <Button onClick={dismissSheet} disabled={submitting}>
            {jaApp.common.cancel}
          </Button>
          <Button
            variant="primary"
            disabled={selectedId === null || loading || submitting}
            onClick={() => submitItem(selectedId)}
          >
            {submitting ? t.layers.addImageSubmitting : t.layers.addImageSubmit}
          </Button>
        </footer>
      </div>
    </Dialog>
  );
}
