import {
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { editor } from '../../../i18n/ja/editor';
import type { LibraryFontDto, SystemFontDto } from '../../../ipc/fonts';
import { isImeKey } from '../../../lib/ime';
import { notify } from '../../../stores/noticeStore';
import editorStyles from '../Editor.module.css';
import styles from './VectorTextPanes.module.css';
import { useEditorStore } from '../editorStore';
import {
  ensureLibraryFonts,
  ensureSystemFonts,
  findLibraryFontById,
  fontErrorMessage,
  importMacFont,
  useFontCatalogStore,
} from './fontCatalog';
import { findMatchingLibraryFont, libraryFontDisplayName, libraryFontSubtitle } from './textParams';

const t = editor;

const EDGE_GAP = 8;
const POPOVER_GAP = 8;
const FONT_POP_W = 324;
const FONT_POP_EST_H = 396;
const MIN_POP_H = 160;
const MAX_INLINE_FACE_CHIPS = 12;

type FontSourceTab = 'library' | 'mac';

type PopoverPosition = {
  left: number;
  top?: number;
  bottom?: number;
  maxHeight: number;
};

function computePopoverPos(
  anchor: DOMRect,
  placement: 'above' | 'left',
  measuredH?: number,
): PopoverPosition {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const rawH = measuredH && measuredH > 0 ? measuredH : FONT_POP_EST_H;
  if (placement === 'left') {
    const maxHeight = Math.max(MIN_POP_H, vh - EDGE_GAP * 2);
    const renderedH = Math.min(rawH, maxHeight);
    const leftSide = anchor.left - FONT_POP_W - POPOVER_GAP;
    const left =
      leftSide >= EDGE_GAP
        ? leftSide
        : Math.max(EDGE_GAP, Math.min(anchor.right + POPOVER_GAP, vw - FONT_POP_W - EDGE_GAP));
    const top = Math.max(EDGE_GAP, Math.min(Math.floor(anchor.top), vh - EDGE_GAP - renderedH));
    return { left, top, maxHeight };
  }
  const maxBottom = Math.max(EDGE_GAP, vh - EDGE_GAP - MIN_POP_H);
  const bottom = Math.max(
    EDGE_GAP,
    Math.min(maxBottom, Math.round(vh - (anchor.top - POPOVER_GAP))),
  );
  const maxHeight = Math.max(MIN_POP_H, Math.floor(vh - bottom - EDGE_GAP));
  const left = Math.max(
    EDGE_GAP,
    Math.min(
      Math.round(anchor.left + anchor.width / 2 - FONT_POP_W / 2),
      vw - FONT_POP_W - EDGE_GAP,
    ),
  );
  return { left, bottom, maxHeight };
}

export interface FontPickerPopoverProps {
  selectedItemId: number | null;
  selectedFaceIndex?: number;
  /** トリガーボタンの表示名（未指定なら選択フォント名または「書体を選択」）。 */
  buttonLabel?: string;
  /** トリガーボタンの aria-label。 */
  ariaLabel?: string;
  /** トリガーボタンへ追加するクラス名。 */
  buttonClassName?: string;
  disabled?: boolean;
  placement?: 'above' | 'left';
  /** 選択完了後に自動で閉じるか（既定 false：TTC ウェイト切替を試せるように）。 */
  closeOnSelect?: boolean;
  /** 書体が選択・取り込みされたときの通知。 */
  onPick: (itemId: number, faceIndex: number, libraryFont: LibraryFontDto | null) => void;
}

/**
 * フォントピッカー 2 タブ「ライブラリ｜この Mac」（M25 段 5。docs/design.md §3.1・ImageTextShapes.html 準拠）。
 *
 * - WAI-ARIA 2 タブ（`ArrowLeft`/`ArrowRight`/`Home`/`End`・roving tabindex）＋ IME 保護検索欄。
 * - `ライブラリ` タブ：`fonts_list_library` 一覧・TTC 複数書体 `faceIndex` 選択・非対応書体の理由付き無効表示。
 * - `この Mac` タブ：タブを開いたときにのみ `fonts_list_system` を遅延取得・キャッシュ表示し、既取り込み書体へ
 *   `取り込み済み` バッジを表示。対応書体を選ぶと 1 ファイルのみ `fonts_import_system(path)` で同期取り込みして即適用する。
 */
export function FontPickerPopover({
  selectedItemId,
  selectedFaceIndex = 0,
  buttonLabel,
  ariaLabel,
  buttonClassName,
  disabled = false,
  placement = 'above',
  closeOnSelect = false,
  onPick,
}: FontPickerPopoverProps) {
  const openId = useEditorStore((s) => s.openId);
  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  const [tab, setTab] = useState<FontSourceTab>('library');
  const [queryInput, setQueryInput] = useState('');
  const [committedQuery, setCommittedQuery] = useState('');
  const [importError, setImportError] = useState<string | null>(null);
  const [pos, setPos] = useState<PopoverPosition>({
    left: EDGE_GAP,
    bottom: EDGE_GAP,
    maxHeight: FONT_POP_EST_H,
  });

  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && open) {
      setOpen(false);
      setImportError(null);
    }
  }

  const composingRef = useRef(false);
  const mountedRef = useRef(true);
  const openRef = useRef(false);
  const openIdRef = useRef(openId);
  const pickSeqRef = useRef(0);
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const libTabRef = useRef<HTMLButtonElement>(null);
  const macTabRef = useRef<HTMLButtonElement>(null);

  const tabsId = useId();
  const libTabId = `${tabsId}-lib`;
  const macTabId = `${tabsId}-mac`;
  const panelId = `${tabsId}-panel`;

  const libraryFonts = useFontCatalogStore((s) => s.libraryFonts);
  const libraryLoading = useFontCatalogStore((s) => s.libraryLoading);
  const libraryError = useFontCatalogStore((s) => s.libraryError);
  const systemFonts = useFontCatalogStore((s) => s.systemFonts);
  const systemLoading = useFontCatalogStore((s) => s.systemLoading);
  const systemError = useFontCatalogStore((s) => s.systemError);
  const importedPathRecord = useFontCatalogStore((s) => s.importedPathToItemId);
  const importingPath = useFontCatalogStore((s) => s.importingPath);

  const importedPathMap = useMemo(
    () => new Map(Object.entries(importedPathRecord)),
    [importedPathRecord],
  );

  const selectedLibFont = useMemo(
    () => findLibraryFontById(libraryFonts, selectedItemId),
    [libraryFonts, selectedItemId],
  );

  const shownLabel =
    buttonLabel ??
    (selectedLibFont ? libraryFontDisplayName(selectedLibFont) : t.text.fontUnselected);

  const closePopover = useCallback((restoreFocus: boolean) => {
    pickSeqRef.current++;
    setOpen(false);
    setImportError(null);
    if (restoreFocus) btnRef.current?.focus();
  }, []);

  // 無効化へ遷移したらポップオーバーを閉じる
  const effectiveOpen = open && !disabled;

  useLayoutEffect(() => {
    if (openRef.current && !effectiveOpen) {
      pickSeqRef.current++;
    }
    openRef.current = effectiveOpen;
    openIdRef.current = openId;
  });

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // ポップオーバーを開いたらライブラリフォント一覧を取得、「この Mac」タブを開いたら遅延取得
  useEffect(() => {
    if (!effectiveOpen) return;
    void ensureLibraryFonts();
    if (tab === 'mac') {
      void ensureSystemFonts();
    }
  }, [effectiveOpen, tab]);

  const measureAndPosition = useCallback(() => {
    if (!btnRef.current) return;
    const anchor = btnRef.current.getBoundingClientRect();
    const measuredH = popRef.current
      ? Math.max(popRef.current.scrollHeight, popRef.current.getBoundingClientRect().height)
      : undefined;
    setPos(computePopoverPos(anchor, placement, measuredH));
  }, [placement]);

  useLayoutEffect(() => {
    if (!effectiveOpen) return;
    measureAndPosition();
  }, [
    effectiveOpen,
    measureAndPosition,
    tab,
    libraryFonts.length,
    systemFonts.length,
    libraryLoading,
    systemLoading,
    importError,
    committedQuery,
  ]);

  useEffect(() => {
    if (!effectiveOpen) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      closePopover(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeKey(e)) return;
      if (e.key === 'Escape') {
        const popovers = document.querySelectorAll('[data-popover]');
        if (popovers.length > 1 && popovers[popovers.length - 1] !== popRef.current) return;
        e.preventDefault();
        e.stopPropagation();
        closePopover(true);
      }
    };
    const onResize = () => measureAndPosition();
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [effectiveOpen, measureAndPosition, closePopover]);

  const onTabKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    if (isImeKey(e)) return;
    let next: FontSourceTab | null = null;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      next = tab === 'library' ? 'mac' : 'library';
    } else if (e.key === 'Home') {
      next = 'library';
    } else if (e.key === 'End') {
      next = 'mac';
    }
    if (!next) return;
    e.preventDefault();
    e.stopPropagation();
    setTab(next);
    (next === 'library' ? libTabRef : macTabRef).current?.focus();
  };

  const q = committedQuery.trim().toLowerCase();

  const filteredLibrary = useMemo(() => {
    if (!q) return libraryFonts;
    return libraryFonts.filter((f) => {
      const hay =
        `${f.family ?? ''} ${f.fullName ?? ''} ${f.style ?? ''} ${f.title} ${f.postscriptName ?? ''}`.toLowerCase();
      return hay.includes(q);
    });
  }, [libraryFonts, q]);

  const filteredSystem = useMemo(() => {
    if (!q) return systemFonts;
    return systemFonts.filter((f) => {
      const hay = `${f.family} ${f.style} ${f.postscriptName}`.toLowerCase();
      return hay.includes(q);
    });
  }, [systemFonts, q]);

  const handlePickLibrary = (font: LibraryFontDto, faceIndex: number) => {
    if (!font.supported) return;
    pickSeqRef.current++;
    setImportError(null);
    onPick(font.itemId, faceIndex, font);
    if (closeOnSelect) closePopover(false);
  };

  const handlePickMac = async (entry: SystemFontDto) => {
    if (!entry.supported || importingPath !== null) return;
    const seq = ++pickSeqRef.current;
    const startOpenId = openIdRef.current;
    setImportError(null);
    try {
      const result = await importMacFont(entry);
      if (
        !result ||
        !mountedRef.current ||
        !openRef.current ||
        openIdRef.current !== startOpenId ||
        pickSeqRef.current !== seq
      ) {
        return;
      }
      const { imported, libraryFont } = result;
      if (!imported.alreadyExisted) {
        notify(t.text.fontImportedNotice(entry.family || entry.postscriptName));
      }
      onPick(imported.itemId, entry.faceIndex, libraryFont);
      if (closeOnSelect) closePopover(false);
    } catch (err) {
      if (
        !mountedRef.current ||
        !openRef.current ||
        openIdRef.current !== startOpenId ||
        pickSeqRef.current !== seq
      ) {
        return;
      }
      const msg = fontErrorMessage(err);
      setImportError(t.text.fontImportFailed(msg));
      notify(t.text.fontImportFailed(msg));
    }
  };

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={buttonClassName ?? `${editorStyles.capBtn} ${styles.capFontBtn}`}
        aria-label={ariaLabel ?? t.text.fontButtonLabel}
        title={shownLabel}
        aria-haspopup="dialog"
        aria-expanded={effectiveOpen}
        disabled={disabled}
        onClick={() => {
          if (effectiveOpen) {
            closePopover(false);
          } else {
            setImportError(null);
            setOpen(true);
          }
        }}
      >
        <span className={styles.capFontName}>{shownLabel}</span>
        <ChevronDownIcon size={10} strokeWidth={2.2} />
      </button>

      {effectiveOpen &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={`${styles.capPopover} ${styles.fontPopover}`}
            data-popover="true"
            data-key-owner="true"
            role="dialog"
            aria-label={t.text.fontPickerTitle}
            style={{
              left: pos.left,
              top: pos.top,
              bottom: pos.bottom,
              maxHeight: pos.maxHeight,
            }}
            onPointerDown={(e) => e.stopPropagation()}
          >
            <div className={styles.fontPopHead}>
              <span className={styles.fontPopTitle}>{t.text.fontPickerTitle}</span>
              <span className={styles.fontBadge}>{t.text.fontFixedBadge}</span>
            </div>

            <div
              className={editorStyles.segFull}
              role="tablist"
              aria-label={t.text.fontTabsLabel}
              data-key-owner="true"
            >
              <button
                ref={libTabRef}
                id={libTabId}
                type="button"
                role="tab"
                aria-selected={tab === 'library'}
                aria-controls={panelId}
                tabIndex={tab === 'library' ? 0 : -1}
                data-key-owner="true"
                onClick={() => setTab('library')}
                onKeyDown={onTabKeyDown}
              >
                {t.text.fontTabLibrary}
              </button>
              <button
                ref={macTabRef}
                id={macTabId}
                type="button"
                role="tab"
                aria-selected={tab === 'mac'}
                aria-controls={panelId}
                tabIndex={tab === 'mac' ? 0 : -1}
                data-key-owner="true"
                onClick={() => setTab('mac')}
                onKeyDown={onTabKeyDown}
              >
                {t.text.fontTabMac}
              </button>
            </div>

            <input
              type="search"
              className={styles.fontSearchInput}
              placeholder={t.text.fontSearchPlaceholder}
              aria-label={t.text.fontSearchLabel}
              value={queryInput}
              onCompositionStart={() => {
                composingRef.current = true;
              }}
              onCompositionEnd={(e) => {
                composingRef.current = false;
                const val = e.currentTarget.value;
                setQueryInput(val);
                setCommittedQuery(val);
              }}
              onChange={(e) => {
                const val = e.target.value;
                setQueryInput(val);
                if (!composingRef.current) setCommittedQuery(val);
              }}
              onKeyDown={(e) => {
                if (composingRef.current || isImeKey(e)) return;
                if (e.key !== 'Escape') e.stopPropagation();
              }}
            />

            {importError && (
              <div className={styles.fontAlert} role="alert">
                {importError}
              </div>
            )}

            <div
              id={panelId}
              role="tabpanel"
              aria-labelledby={tab === 'library' ? libTabId : macTabId}
              className={styles.fontList}
            >
              {tab === 'library' ? (
                libraryLoading && libraryFonts.length === 0 ? (
                  <p className={styles.fontStatusMsg}>{t.text.fontLoading}</p>
                ) : libraryError ? (
                  <p className={styles.fontAlert} role="alert">
                    {t.text.fontLoadFailed(libraryError)}
                  </p>
                ) : filteredLibrary.length === 0 ? (
                  <p className={styles.fontStatusMsg}>
                    {libraryFonts.length === 0 ? t.text.fontEmptyLibrary : t.text.fontNoMatch}
                  </p>
                ) : (
                  filteredLibrary.map((font) => {
                    const isSelected = font.itemId === selectedItemId;
                    const displayName = libraryFontDisplayName(font);
                    const faceCount = Math.max(1, font.faces);
                    const chipCount = Math.min(faceCount, MAX_INLINE_FACE_CHIPS);
                    return (
                      <div
                        key={font.itemId}
                        className={styles.fontRow}
                        data-font-row={`lib:${font.itemId}`}
                        data-selected={isSelected || undefined}
                        data-disabled={!font.supported || undefined}
                      >
                        <div className={styles.fontRowTop}>
                          <button
                            type="button"
                            className={styles.fontFamilyBtn}
                            disabled={!font.supported}
                            aria-pressed={isSelected}
                            onClick={() =>
                              handlePickLibrary(font, isSelected ? selectedFaceIndex : 0)
                            }
                          >
                            {displayName}
                          </button>
                          {!font.supported ? (
                            <span className={styles.fontBadge} data-tone="warn">
                              {t.text.fontUnsupportedBadge}
                            </span>
                          ) : (
                            <span className={styles.fontBadge} data-tone="ok">
                              {t.text.fontImportedBadge}
                            </span>
                          )}
                        </div>
                        <div className={styles.fontMetaRow}>
                          <span>{libraryFontSubtitle(font)}</span>
                          {!font.supported && font.unsupportedReason && (
                            <span className={styles.fontReason}>{font.unsupportedReason}</span>
                          )}
                        </div>
                        {font.supported && faceCount > 1 && (
                          <div
                            className={styles.ttcChips}
                            role="group"
                            aria-label={t.text.faceIndexLabel}
                          >
                            {Array.from({ length: chipCount }, (_, fi) => (
                              <button
                                key={fi}
                                type="button"
                                className={styles.ttcChip}
                                aria-pressed={isSelected && selectedFaceIndex === fi}
                                onClick={() => handlePickLibrary(font, fi)}
                              >
                                {t.text.faceChip(String(fi))}
                              </button>
                            ))}
                          </div>
                        )}
                      </div>
                    );
                  })
                )
              ) : systemLoading && systemFonts.length === 0 ? (
                <p className={styles.fontStatusMsg}>{t.text.fontLoading}</p>
              ) : systemError ? (
                <p className={styles.fontAlert} role="alert">
                  {t.text.fontLoadFailed(systemError)}
                </p>
              ) : filteredSystem.length === 0 ? (
                <p className={styles.fontStatusMsg}>
                  {systemFonts.length === 0 ? t.text.fontEmptyMac : t.text.fontNoMatch}
                </p>
              ) : (
                filteredSystem.map((entry, idx) => {
                  const matchedLib = findMatchingLibraryFont(entry, libraryFonts, importedPathMap);
                  const isSelected =
                    matchedLib !== null &&
                    matchedLib.itemId === selectedItemId &&
                    entry.faceIndex === selectedFaceIndex;
                  const isImporting = importingPath === entry.path;
                  const label = entry.style ? `${entry.family} ${entry.style}` : entry.family;
                  return (
                    <div
                      key={`${entry.path}#${entry.faceIndex}:${idx}`}
                      className={styles.fontRow}
                      data-font-row={`mac:${entry.postscriptName || idx}`}
                      data-selected={isSelected || undefined}
                      data-disabled={!entry.supported || undefined}
                    >
                      <div className={styles.fontRowTop}>
                        <button
                          type="button"
                          className={styles.fontFamilyBtn}
                          disabled={!entry.supported || importingPath !== null}
                          aria-pressed={isSelected}
                          onClick={() => void handlePickMac(entry)}
                        >
                          {label}
                        </button>
                        {!entry.supported ? (
                          <span className={styles.fontBadge} data-tone="warn">
                            {t.text.fontUnsupportedBadge}
                          </span>
                        ) : isImporting ? (
                          <span className={styles.fontBadge}>{t.text.fontImporting}</span>
                        ) : matchedLib ? (
                          <span className={styles.fontBadge} data-tone="ok">
                            {t.text.fontImportedBadge}
                          </span>
                        ) : (
                          <span className={styles.fontBadge}>{t.text.fontImportOnPickBadge}</span>
                        )}
                      </div>
                      <div className={styles.fontMetaRow}>
                        <span>
                          {entry.format.toUpperCase()}
                          {entry.style ? ` · ${entry.style}` : ''}
                        </span>
                        {!entry.supported && entry.unsupportedReason && (
                          <span className={styles.fontReason}>{entry.unsupportedReason}</span>
                        )}
                      </div>
                    </div>
                  );
                })
              )}
            </div>

            <p className={styles.fontFootnote}>{t.text.fontFootnote}</p>
          </div>,
          document.body,
        )}
    </>
  );
}
