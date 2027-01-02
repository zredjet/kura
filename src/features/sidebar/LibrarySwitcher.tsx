import { homeDir } from '@tauri-apps/api/path';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { CheckIcon } from '../../components/icons/CheckIcon';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { FolderIcon } from '../../components/icons/FolderIcon';
import { LibraryIcon } from '../../components/icons/LibraryIcon';
import { PinIcon } from '../../components/icons/PinIcon';
import { PlusIcon } from '../../components/icons/PlusIcon';
import { UpDownIcon } from '../../components/icons/UpDownIcon';
import { WarningIcon } from '../../components/icons/WarningIcon';
import { cancelOverlay, useOverlayStore } from '../../components/Overlay/overlayStore';
import { jaApp as jaA } from '../../i18n/ja/app';
import { jaLibrary as jaL } from '../../i18n/ja/library';
import { pickExistingLibrary, pickNewLibraryLocation } from '../../ipc/dialogs';
import {
  type AppError,
  checkLocation,
  listRecentLibraries,
  pinRecentLibrary,
  type RecentLibraryDto,
  removeRecentLibrary,
} from '../../ipc/library';
import { isIpcError } from '../../ipc/result';
import { tildePath } from '../../lib/format';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { useSearchStore } from '../../stores/searchStore';
import { useSettingsStore } from '../../stores/settingsStore';
import { requestCloseEditor } from '../editor/editorSave';
import { useEditorStore } from '../editor/editorStore';
import { usePlayerStore } from '../player/playerStore';
import { useFontCompareStore } from '../fontCompare/fontCompareStore';
import { useNearDupStore } from '../nearDup/nearDupStore';
import { useTriageStore } from '../triage/triageStore';
import popStyles from './LibrarySwitcher.module.css';
import styles from './Sidebar.module.css';
const EDGE_GAP = 8;
const POPOVER_GAP = 6;
const POPOVER_W = 300;

/** ライブラリ切替・作成・ダイアログ選択の多重起動を防ぐ進行中ロック（Welcome・Sidebar・設定・メニュー共有）。 */
let switchInFlight = false;

export async function runWithSwitchLock(task: () => Promise<void>): Promise<void> {
  if (switchInFlight || useLibraryStore.getState().switching) {
    return;
  }
  switchInFlight = true;
  try {
    await task();
  } finally {
    switchInFlight = false;
  }
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function toAppError(error: unknown, fallbackMessage?: string): AppError {
  if (fallbackMessage !== undefined) {
    return {
      code: isIpcError(error) ? error.code : 'Invalid',
      message: fallbackMessage,
    };
  }
  if (isIpcError(error)) {
    return { code: error.code, message: error.message };
  }
  return { code: 'Internal', message: messageOf(error) };
}

/**
 * 開く・作るのに失敗したことを通知する。
 * - ライブラリ画面から開始して前のライブラリが開いたままなら通知の一行（Notice）へ出す。
 * - ライブラリ画面から開始して前のライブラリも閉じた場合は `followFailedSwitch` が `restoreError` を設定済みなので重ねない。
 * - 初回画面（Welcome。`<Notice />` 未マウント）からメニュー経由で失敗した場合は `restoreError` へ反映してカード表示する。
 */
function reportSwitchFailure(
  startedOnWelcome: boolean,
  path: string | null,
  error: unknown,
  overrideMessage?: string,
): void {
  if (startedOnWelcome) {
    useLibraryStore.getState().setRestoreError({
      path,
      error: toAppError(error, overrideMessage),
    });
    return;
  }
  if (useLibraryStore.getState().status === 'open') {
    notify(overrideMessage ?? jaA.welcome.failed(messageOf(error)));
  }
}

/**
 * 指定パスのライブラリへ直接切り替える（最近開いたライブラリの一覧から）。
 * エディタに未保存の変更があれば必ず `requestCloseEditor('library')` で確認してから切り替える。
 */
export async function switchToLibrary(path: string): Promise<void> {
  await runWithSwitchLock(async () => {
    const startedOnWelcome = useLibraryStore.getState().status !== 'open';
    if (!(await requestCloseEditor('library'))) {
      return;
    }
    cancelOverlay();
    try {
      await useLibraryStore.getState().open(path);
    } catch (error) {
      const notFound = isIpcError(error, 'NotFound');
      reportSwitchFailure(
        startedOnWelcome,
        path,
        error,
        notFound ? jaA.welcome.notALibrary : undefined,
      );
    }
  });
}

/** 別のライブラリを選んで開く（サイドバーの切り替え・設定画面・メニューバー）。 */
export async function openOther(): Promise<void> {
  await runWithSwitchLock(async () => {
    const startedOnWelcome = useLibraryStore.getState().status !== 'open';
    const picked = await pickExistingLibrary(jaA.welcome.openTitle);
    if (!picked) {
      return;
    }
    // 画像エディタに保存していない変更があれば、先に聞く
    if (!(await requestCloseEditor('library'))) {
      return;
    }
    cancelOverlay();
    try {
      await useLibraryStore.getState().open(picked);
    } catch (error) {
      const notFound = isIpcError(error, 'NotFound');
      reportSwitchFailure(
        startedOnWelcome,
        picked,
        error,
        notFound ? jaA.welcome.notALibrary : undefined,
      );
    }
  });
}

/** 新しいライブラリを作って開く（サイドバーの切り替え・設定画面・メニューバー）。 */
export async function createNew(): Promise<void> {
  await runWithSwitchLock(async () => {
    const startedOnWelcome = useLibraryStore.getState().status !== 'open';
    const picked = await pickNewLibraryLocation(
      jaA.welcome.newLocationTitle,
      jaA.welcome.defaultName,
    );
    if (!picked) {
      return;
    }
    try {
      const location = await checkLocation(picked);
      if (location.status === 'occupied') {
        reportSwitchFailure(startedOnWelcome, location.path, null, jaA.welcome.occupied);
        return;
      }
      if (!(await requestCloseEditor('library'))) {
        return;
      }
      cancelOverlay();
      const store = useLibraryStore.getState();
      await (location.status === 'existingLibrary'
        ? store.open(location.path)
        : store.create(location.path));
    } catch (error) {
      reportSwitchFailure(startedOnWelcome, picked, error);
    }
  });
}

function positionBelow(anchor: DOMRect): { left: number; top: number; maxHeight: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(EDGE_GAP, Math.min(anchor.left, vw - POPOVER_W - EDGE_GAP));
  const top = Math.max(EDGE_GAP, Math.min(anchor.bottom + POPOVER_GAP, vh - 180));
  const maxHeight = Math.max(160, Math.floor(vh - top - EDGE_GAP));
  return { left: Math.round(left), top: Math.round(top), maxHeight };
}

/** サイドバー上のマルチライブラリ切り替え（FR-SYS-04。ピン留め・履歴・存在確認・作成／開く）。 */
export function LibrarySwitcher() {
  const name = useLibraryStore((s) => s.info?.name ?? '');
  const switching = useLibraryStore((s) => s.switching);
  const [open, setOpen] = useState(false);
  const [entries, setEntries] = useState<RecentLibraryDto[]>([]);
  const [home, setHome] = useState<string | null>(null);
  const [missingSelected, setMissingSelected] = useState<RecentLibraryDto | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number; maxHeight: number }>({
    left: 12,
    top: 80,
    maxHeight: 480,
  });
  const triggerRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const aliveRef = useRef(true);
  /** list / pin / remove 応答の順序逆転を防ぐ単調世代番号。 */
  const reqSeqRef = useRef(0);
  /** pin / remove の直列化キュー。 */
  const mutationChainRef = useRef<Promise<void>>(Promise.resolve());

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
    };
  }, []);
  const close = useCallback((restoreFocus: boolean) => {
    setOpen(false);
    setMissingSelected(null);
    if (restoreFocus) {
      triggerRef.current?.focus();
    }
  }, []);

  useLayoutEffect(() => {
    if (!open || !triggerRef.current) return;
    setPos(positionBelow(triggerRef.current.getBoundingClientRect()));
  }, [open]);

  // ⌘K・設定シート・モーダル確認・エディタ・トリアージ・シアターが開いたらポップオーバーを閉じる
  useEffect(() => {
    if (!open) return;
    const unsubs = [
      useSearchStore.subscribe((s) => {
        if (s.open) close(false);
      }),
      useSettingsStore.subscribe((s) => {
        if (s.open) close(false);
      }),
      useOverlayStore.subscribe((s) => {
        if (s.overlay !== null) close(false);
      }),
      useEditorStore.subscribe((s) => {
        if (s.phase !== 'closed') close(false);
      }),
      useTriageStore.subscribe((s) => {
        if (s.open) close(false);
      }),
      useFontCompareStore.subscribe((s) => {
        if (s.open) close(false);
      }),
      useNearDupStore.subscribe((s) => {
        if (s.open) close(false);
      }),
      usePlayerStore.subscribe((s) => {
        if (s.active && s.mode === 'theater') close(false);
      }),
    ];
    return () => unsubs.forEach((u) => u());
  }, [open, close]);

  useEffect(() => {
    if (!open) return;
    let effectAlive = true;
    const seq = ++reqSeqRef.current;
    listRecentLibraries()
      .catch(() => [] as RecentLibraryDto[])
      .then((list) => {
        if (!effectAlive || !aliveRef.current || seq !== reqSeqRef.current) return;
        setEntries(list);
      });
    homeDir()
      .catch(() => null)
      .then((homePath) => {
        if (!effectAlive || !aliveRef.current) return;
        setHome(homePath);
      });
    return () => {
      effectAlive = false;
    };
  }, [open]);

  useEffect(() => {
    if (!open) return;
    // ポップオーバーを開いたら内部へフォーカスを移す
    const pop = popRef.current;
    const firstItem = pop?.querySelector<HTMLButtonElement>('[data-switcher-item="true"]');
    (firstItem ?? pop)?.focus({ preventScroll: true });
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || triggerRef.current?.contains(target)) {
        return;
      }
      setOpen(false);
      setMissingSelected(null);
    };
    const onFocusIn = (e: FocusEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || triggerRef.current?.contains(target)) {
        return;
      }
      setOpen(false);
      setMissingSelected(null);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        close(true);
        return;
      }
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        const currentPop = popRef.current;
        if (!currentPop) return;
        const buttons = Array.from(
          currentPop.querySelectorAll<HTMLButtonElement>('[data-switcher-item="true"]'),
        );
        if (buttons.length === 0) return;
        const idx = buttons.indexOf(document.activeElement as HTMLButtonElement);
        const step = e.key === 'ArrowDown' ? 1 : -1;
        const next =
          idx === -1
            ? buttons[step > 0 ? 0 : buttons.length - 1]
            : buttons[(idx + step + buttons.length) % buttons.length];
        if (next) {
          e.preventDefault();
          next.focus();
        }
      }
    };
    const onResize = () => {
      if (triggerRef.current) {
        setPos(positionBelow(triggerRef.current.getBoundingClientRect()));
      }
    };
    window.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('focusin', onFocusIn, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('focusin', onFocusIn, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [open, close]);
  const enqueueMutation = (
    task: () => Promise<RecentLibraryDto[]>,
    onApplied?: (updated: RecentLibraryDto[]) => void,
  ) => {
    const seq = ++reqSeqRef.current;
    mutationChainRef.current = mutationChainRef.current
      .then(async () => {
        const updated = await task();
        if (!aliveRef.current || seq !== reqSeqRef.current) return;
        setEntries(updated);
        onApplied?.(updated);
      })
      .catch((err: unknown) => {
        if (aliveRef.current) {
          notify(jaA.common.failed(messageOf(err)));
        }
      });
  };

  const pinned = entries.filter((e) => e.pinned);
  const recent = entries.filter((e) => !e.pinned);

  const onSelectEntry = (entry: RecentLibraryDto) => {
    if (entry.active) {
      close(true);
      return;
    }
    if (!entry.exists) {
      // 外付けドライブ再接続などで復帰していないか、pin/remove と直列化した最新状態で再検証する
      const seq = ++reqSeqRef.current;
      mutationChainRef.current = mutationChainRef.current
        .then(async () => {
          const latest = await listRecentLibraries();
          if (!aliveRef.current) return;
          if (seq === reqSeqRef.current) {
            setEntries(latest);
          }
          const refreshed = latest.find((r) => r.path === entry.path);
          if (refreshed?.exists) {
            close(false);
            void switchToLibrary(refreshed.path);
          } else {
            setMissingSelected(refreshed ?? entry);
          }
        })
        .catch(() => {
          if (aliveRef.current) {
            setMissingSelected(entry);
          }
        });
      return;
    }
    close(false);
    void switchToLibrary(entry.path);
  };

  const onTogglePin = (entry: RecentLibraryDto) => {
    enqueueMutation(() => pinRecentLibrary(entry.path, !entry.pinned));
  };

  const onRemove = (entry: RecentLibraryDto) => {
    enqueueMutation(
      () => removeRecentLibrary(entry.path),
      () => {
        setMissingSelected((cur) => (cur?.path === entry.path ? null : cur));
      },
    );
  };

  const renderRows = (list: readonly RecentLibraryDto[]) =>
    list.map((entry) => (
      <div
        key={entry.path}
        className={popStyles.row}
        data-active={entry.active ? 'true' : undefined}
        data-missing={!entry.exists ? 'true' : undefined}
      >
        <button
          type="button"
          className={popStyles.rowButton}
          data-switcher-item="true"
          disabled={switching}
          onClick={() => onSelectEntry(entry)}
        >
          <span className={popStyles.checkSlot} aria-hidden="true">
            {entry.active && <CheckIcon size={14} strokeWidth={2.2} />}
          </span>
          <span className={popStyles.rowText}>
            <span className={popStyles.rowTop}>
              <span className={popStyles.rowName}>{entry.name}</span>
              {!entry.exists && (
                <span className={popStyles.missingBadge}>{jaL.sidebar.missingLibrary}</span>
              )}
            </span>
            <span className={popStyles.rowPath} title={entry.path}>
              {tildePath(entry.path, home)}
            </span>
          </span>
        </button>
        <div className={popStyles.rowActions}>
          <button
            type="button"
            className={popStyles.iconAction}
            data-pinned={entry.pinned ? 'true' : undefined}
            aria-pressed={entry.pinned}
            aria-label={
              entry.pinned
                ? jaL.sidebar.unpinLibrary(entry.name)
                : jaL.sidebar.pinLibrary(entry.name)
            }
            title={
              entry.pinned
                ? jaL.sidebar.unpinLibrary(entry.name)
                : jaL.sidebar.pinLibrary(entry.name)
            }
            onClick={() => onTogglePin(entry)}
          >
            <PinIcon size={13} strokeWidth={1.9} filled={entry.pinned} />
          </button>
          {(!entry.active || !entry.exists) && (
            <button
              type="button"
              className={popStyles.iconAction}
              aria-label={jaL.sidebar.removeRecentLibrary(entry.name)}
              title={jaL.sidebar.removeRecentLibrary(entry.name)}
              onClick={() => onRemove(entry)}
            >
              <CloseIcon size={13} strokeWidth={2} />
            </button>
          )}
        </div>
      </div>
    ));

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        className={styles.switcher}
        aria-label={jaL.sidebar.switchLibrary(name)}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <span className={styles.switcherBadge}>
          <LibraryIcon size={14} strokeWidth={2.2} />
        </span>
        <span className={styles.switcherName}>{name}</span>
        <span className={styles.switcherChevron}>
          <UpDownIcon size={14} strokeWidth={2} />
        </span>
      </button>

      {open &&
        createPortal(
          <div
            ref={popRef}
            tabIndex={-1}
            className={popStyles.popover}
            role="dialog"
            aria-label={jaL.sidebar.switchMenu}
            data-popover="true"
            style={{ left: pos.left, top: pos.top, maxHeight: pos.maxHeight }}
          >
            <div className={popStyles.listWrap}>
              {pinned.length > 0 && (
                <div className={popStyles.section}>
                  <span className={popStyles.sectionTitle}>{jaL.sidebar.pinnedLibraries}</span>
                  {renderRows(pinned)}
                </div>
              )}
              {recent.length > 0 && (
                <div className={popStyles.section}>
                  <span className={popStyles.sectionTitle}>{jaL.sidebar.recentLibraries}</span>
                  {renderRows(recent)}
                </div>
              )}
              {entries.length === 0 && <p className={popStyles.empty}>{jaL.sidebar.recentEmpty}</p>}
            </div>

            {missingSelected && (
              <div className={popStyles.missingNotice} role="status">
                <div className={popStyles.missingNoticeHead}>
                  <WarningIcon size={14} strokeWidth={2} />
                  <span>{jaL.sidebar.missingLibraryNotice(missingSelected.name)}</span>
                </div>
                <button
                  type="button"
                  className={popStyles.noticeRemove}
                  onClick={() => onRemove(missingSelected)}
                >
                  {jaL.sidebar.removeFromHistory}
                </button>
              </div>
            )}

            <div className={popStyles.divider} />

            <div className={popStyles.footer}>
              <button
                type="button"
                className={popStyles.footerButton}
                data-switcher-item="true"
                disabled={switching}
                onClick={() => {
                  close(false);
                  void openOther();
                }}
              >
                <FolderIcon size={14} strokeWidth={1.9} />
                <span>{jaL.sidebar.openOther}</span>
              </button>
              <button
                type="button"
                className={popStyles.footerButton}
                data-switcher-item="true"
                disabled={switching}
                onClick={() => {
                  close(false);
                  void createNew();
                }}
              >
                <PlusIcon size={14} strokeWidth={2} />
                <span>{jaL.sidebar.createNew}</span>
              </button>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
