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
import { ja } from '../../i18n/ja';
import { pickExistingLibrary, pickNewLibraryLocation } from '../../ipc/dialogs';
import {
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
import { requestCloseEditor } from '../editor/editorSave';
import popStyles from './LibrarySwitcher.module.css';
import styles from './Sidebar.module.css';

const EDGE_GAP = 8;
const POPOVER_GAP = 6;
const POPOVER_W = 300;

/** ライブラリ切替・作成・ダイアログ選択の多重起動を防ぐ進行中ロック。 */
let switchInFlight = false;

async function runWithSwitchLock(task: () => Promise<void>): Promise<void> {
  if (switchInFlight) {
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

/**
 * 開く・作るのに失敗したことを知らせる。前のライブラリも閉じて初回の画面に戻ったときは、画面のカードが理由と場所を
 * 出すので知らせない（知らせの一行はライブラリの画面にしかない）。
 */
function notifyUnlessClosed(message: string): void {
  if (useLibraryStore.getState().status === 'open') {
    notify(message);
  }
}

/**
 * 指定パスのライブラリへ直接切り替える（最近開いたライブラリの一覧から）。
 * エディタに未保存の変更があれば必ず `requestCloseEditor('library')` で確認してから切り替える。
 */
export async function switchToLibrary(path: string): Promise<void> {
  await runWithSwitchLock(async () => {
    if (!(await requestCloseEditor('library'))) {
      return;
    }
    try {
      await useLibraryStore.getState().open(path);
    } catch (error) {
      notifyUnlessClosed(
        isIpcError(error, 'NotFound')
          ? ja.welcome.notALibrary
          : ja.welcome.failed(messageOf(error)),
      );
    }
  });
}

/** 別のライブラリを選んで開く（サイドバーの切り替え・設定画面・メニューバー）。 */
export async function openOther(): Promise<void> {
  await runWithSwitchLock(async () => {
    const picked = await pickExistingLibrary(ja.welcome.openTitle);
    if (!picked) {
      return;
    }
    // 画像エディタに保存していない変更があれば、先に聞く
    if (!(await requestCloseEditor('library'))) {
      return;
    }
    try {
      await useLibraryStore.getState().open(picked);
    } catch (error) {
      notifyUnlessClosed(
        isIpcError(error, 'NotFound')
          ? ja.welcome.notALibrary
          : ja.welcome.failed(messageOf(error)),
      );
    }
  });
}

/** 新しいライブラリを作って開く（サイドバーの切り替え・設定画面・メニューバー）。 */
export async function createNew(): Promise<void> {
  await runWithSwitchLock(async () => {
    const picked = await pickNewLibraryLocation(
      ja.welcome.newLocationTitle,
      ja.welcome.defaultName,
    );
    if (!picked) {
      return;
    }
    try {
      const location = await checkLocation(picked);
      if (location.status === 'occupied') {
        notify(ja.welcome.occupied);
        return;
      }
      if (!(await requestCloseEditor('library'))) {
        return;
      }
      const store = useLibraryStore.getState();
      await (location.status === 'existingLibrary'
        ? store.open(location.path)
        : store.create(location.path));
    } catch (error) {
      notifyUnlessClosed(ja.welcome.failed(messageOf(error)));
    }
  });
}

function positionBelow(anchor: DOMRect): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(EDGE_GAP, Math.min(anchor.left, vw - POPOVER_W - EDGE_GAP));
  const top = Math.max(EDGE_GAP, Math.min(anchor.bottom + POPOVER_GAP, vh - 200));
  return { left: Math.round(left), top: Math.round(top) };
}

/** サイドバー上のマルチライブラリ切り替え（FR-SYS-04。ピン留め・履歴・存在確認・作成／開く）。 */
export function LibrarySwitcher() {
  const name = useLibraryStore((s) => s.info?.name ?? '');
  const switching = useLibraryStore((s) => s.switching);
  const [open, setOpen] = useState(false);
  const [entries, setEntries] = useState<RecentLibraryDto[]>([]);
  const [home, setHome] = useState<string | null>(null);
  const [missingSelected, setMissingSelected] = useState<RecentLibraryDto | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 12, top: 80 });
  const triggerRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);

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

  useEffect(() => {
    if (!open) return;
    let alive = true;
    Promise.all([
      listRecentLibraries().catch(() => [] as RecentLibraryDto[]),
      homeDir().catch(() => null),
    ]).then(([list, homePath]) => {
      if (!alive) return;
      setEntries(list);
      setHome(homePath);
    });
    return () => {
      alive = false;
    };
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || triggerRef.current?.contains(target)) {
        return;
      }
      setOpen(false);
      setMissingSelected(null);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        close(true);
        return;
      }
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        const pop = popRef.current;
        if (!pop) return;
        const buttons = Array.from(
          pop.querySelectorAll<HTMLButtonElement>('[data-switcher-item="true"]'),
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
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [open, close]);

  const pinned = entries.filter((e) => e.pinned);
  const recent = entries.filter((e) => !e.pinned);

  const onSelectEntry = (entry: RecentLibraryDto) => {
    if (entry.active) {
      close(true);
      return;
    }
    if (!entry.exists) {
      setMissingSelected(entry);
      return;
    }
    close(false);
    void switchToLibrary(entry.path);
  };

  const onTogglePin = (entry: RecentLibraryDto) => {
    pinRecentLibrary(entry.path, !entry.pinned)
      .then((updated) => {
        setEntries(updated);
      })
      .catch((err: unknown) => notify(ja.common.failed(messageOf(err))));
  };

  const onRemove = (entry: RecentLibraryDto) => {
    removeRecentLibrary(entry.path)
      .then((updated) => {
        setEntries(updated);
        if (missingSelected?.path === entry.path) {
          setMissingSelected(null);
        }
      })
      .catch((err: unknown) => notify(ja.common.failed(messageOf(err))));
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
                <span className={popStyles.missingBadge}>{ja.sidebar.missingLibrary}</span>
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
              entry.pinned ? ja.sidebar.unpinLibrary(entry.name) : ja.sidebar.pinLibrary(entry.name)
            }
            title={
              entry.pinned ? ja.sidebar.unpinLibrary(entry.name) : ja.sidebar.pinLibrary(entry.name)
            }
            onClick={() => onTogglePin(entry)}
          >
            <PinIcon size={13} strokeWidth={1.9} filled={entry.pinned} />
          </button>
          {(!entry.active || !entry.exists) && (
            <button
              type="button"
              className={popStyles.iconAction}
              aria-label={ja.sidebar.removeRecentLibrary(entry.name)}
              title={ja.sidebar.removeRecentLibrary(entry.name)}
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
        aria-label={ja.sidebar.switchLibrary(name)}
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
            className={popStyles.popover}
            role="dialog"
            aria-label={ja.sidebar.switchMenu}
            data-popover="true"
            style={{ left: pos.left, top: pos.top }}
          >
            <div className={popStyles.listWrap}>
              {pinned.length > 0 && (
                <div className={popStyles.section}>
                  <span className={popStyles.sectionTitle}>{ja.sidebar.pinnedLibraries}</span>
                  {renderRows(pinned)}
                </div>
              )}
              {recent.length > 0 && (
                <div className={popStyles.section}>
                  <span className={popStyles.sectionTitle}>{ja.sidebar.recentLibraries}</span>
                  {renderRows(recent)}
                </div>
              )}
              {entries.length === 0 && <p className={popStyles.empty}>{ja.sidebar.recentEmpty}</p>}
            </div>

            {missingSelected && (
              <div className={popStyles.missingNotice} role="status">
                <div className={popStyles.missingNoticeHead}>
                  <WarningIcon size={14} strokeWidth={2} />
                  <span>{ja.sidebar.missingLibraryNotice(missingSelected.name)}</span>
                </div>
                <button
                  type="button"
                  className={popStyles.noticeRemove}
                  onClick={() => onRemove(missingSelected)}
                >
                  {ja.sidebar.removeFromHistory}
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
                <span>{ja.sidebar.openOther}</span>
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
                <span>{ja.sidebar.createNew}</span>
              </button>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
