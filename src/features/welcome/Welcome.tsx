import { homeDir, join, pictureDir } from '@tauri-apps/api/path';
import { useCallback, useEffect, useId, useRef, useState } from 'react';

import { Button } from '../../components/Button/Button';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { FolderIcon } from '../../components/icons/FolderIcon';
import { LibraryIcon } from '../../components/icons/LibraryIcon';
import { PinIcon } from '../../components/icons/PinIcon';
import { WarningIcon } from '../../components/icons/WarningIcon';
import { jaApp } from '../../i18n/ja/app';
import { pickExistingLibrary, pickNewLibraryLocation } from '../../ipc/dialogs';
import {
  checkLocation,
  listRecentLibraries,
  type LocationCheckDto,
  pinRecentLibrary,
  type RecentLibraryDto,
  removeRecentLibrary,
} from '../../ipc/library';
import { isIpcError } from '../../ipc/result';
import { tildePath } from '../../lib/format';
import { useLibraryStore } from '../../stores/libraryStore';
import { requestCloseEditor } from '../editor/editorSave';
import { runWithSwitchLock } from '../sidebar/LibrarySwitcher';
import { type OpenFailure, openFailure, openFailureOf } from './openFailure';
import styles from './Welcome.module.css';

const t = jaApp.welcome;

/** 開けなかった理由（見出しと説明。場所が分かれば場所も）。 */
function Failure({ failure, path }: { failure: OpenFailure; path?: string | null }) {
  return (
    <div className={styles.failure} role="alert">
      <p className={styles.failureTitle}>
        <WarningIcon size={14} strokeWidth={2} />
        {failure.title}
      </p>
      {failure.detail && <p className={styles.failureDetail}>{failure.detail}</p>}
      {path && <p className={styles.failurePath}>{jaApp.libraryOpen.place(path)}</p>}
    </div>
  );
}

/** ライブラリがまだないときの画面（初回起動）。新しく作るか、既存のものを開く。 */
export function Welcome() {
  const missingPath = useLibraryStore((s) => s.missingPath);
  const restoreError = useLibraryStore((s) => s.restoreError);
  const switching = useLibraryStore((s) => s.switching);
  const createLibrary = useLibraryStore((s) => s.create);
  const openLibrary = useLibraryStore((s) => s.open);
  const [home, setHome] = useState<string | null>(null);
  const [location, setLocation] = useState<LocationCheckDto | null>(null);
  const [recentLibraries, setRecentLibraries] = useState<RecentLibraryDto[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<OpenFailure | null>(null);
  const titleId = useId();
  const aliveRef = useRef(true);
  const reqSeqRef = useRef(0);
  const mutationChainRef = useRef<Promise<void>>(Promise.resolve());

  const loadRecents = useCallback(() => {
    const seq = ++reqSeqRef.current;
    void listRecentLibraries()
      .then((recents) => {
        if (!aliveRef.current || seq !== reqSeqRef.current) return;
        setRecentLibraries(recents);
      })
      .catch(() => {
        // 履歴の取得に失敗しても新規作成・手動選択は継続できる
      });
  }, []);

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
    };
  }, []);

  // 既定パスの決定は履歴取得と独立して実行（homeDir / pictureDir が失敗しても履歴は必ず表示する）
  useEffect(() => {
    let alive = true;
    (async () => {
      const [homePath, pictures] = await Promise.all([homeDir(), pictureDir()]);
      const checked = await checkLocation(await join(pictures, t.defaultName));
      if (alive) {
        setHome(homePath);
        setLocation(checked);
      }
    })().catch((err: unknown) => console.warn('既定の場所を決められませんでした', err));
    return () => {
      alive = false;
    };
  }, []);

  // 初回表示とウインドウ復帰時に最近使った一覧を再取得（外付けドライブ再接続時の exists 復帰を反映）
  useEffect(() => {
    loadRecents();
    const onFocus = () => loadRecents();
    window.addEventListener('focus', onFocus);
    return () => {
      window.removeEventListener('focus', onFocus);
    };
  }, [loadRecents]);

  const disabled = busy || switching;

  const changeLocation = async () => {
    const picked = await pickNewLibraryLocation(
      t.newLocationTitle,
      location?.path ?? t.defaultName,
    );
    if (picked) {
      setLocation(await checkLocation(picked));
    }
  };

  const run = async (action: () => Promise<void>, describe: (err: unknown) => OpenFailure) => {
    await runWithSwitchLock(async () => {
      setBusy(true);
      setError(null);
      try {
        if (!(await requestCloseEditor('library'))) {
          return;
        }
        await action();
      } catch (err) {
        setError(describe(err));
      } finally {
        if (aliveRef.current) {
          setBusy(false);
        }
      }
    });
  };

  const openRecent = (entry: RecentLibraryDto) => {
    if (!entry.exists) {
      // 不在表示でもドライブ再接続後に復帰していないか、pin/remove と直列化した最新状態で再確認する
      const seq = ++reqSeqRef.current;
      mutationChainRef.current = mutationChainRef.current
        .then(async () => {
          const latest = await listRecentLibraries();
          if (!aliveRef.current) return;
          if (seq === reqSeqRef.current) {
            setRecentLibraries(latest);
          }
          const refreshed = latest.find((r) => r.path === entry.path);
          if (refreshed?.exists) {
            void run(() => openLibrary(refreshed.path), openFailureOf);
          } else {
            setError({ title: t.missingNotice(entry.name), detail: '' });
          }
        })
        .catch(() => {
          if (aliveRef.current) {
            setError({ title: t.missingNotice(entry.name), detail: '' });
          }
        });
      return;
    }
    void run(() => openLibrary(entry.path), openFailureOf);
  };

  const enqueueRecentMutation = (task: () => Promise<RecentLibraryDto[]>) => {
    const seq = ++reqSeqRef.current;
    mutationChainRef.current = mutationChainRef.current
      .then(async () => {
        const updated = await task();
        if (!aliveRef.current || seq !== reqSeqRef.current) return;
        setRecentLibraries(updated);
      })
      .catch((err: unknown) => {
        if (aliveRef.current) {
          setError(openFailureOf(err));
        }
      });
  };

  const togglePinRecent = (entry: RecentLibraryDto) => {
    enqueueRecentMutation(() => pinRecentLibrary(entry.path, !entry.pinned));
  };

  const removeRecent = (entry: RecentLibraryDto) => {
    enqueueRecentMutation(() => removeRecentLibrary(entry.path));
  };

  const createOrOpen = () => {
    if (!location) {
      return;
    }
    void run(
      () =>
        location.status === 'existingLibrary'
          ? openLibrary(location.path)
          : createLibrary(location.path),
      openFailureOf,
    );
  };

  const openExisting = async () => {
    await runWithSwitchLock(async () => {
      setBusy(true);
      setError(null);
      try {
        const picked = await pickExistingLibrary(t.openTitle);
        if (!picked) {
          return;
        }
        if (!(await requestCloseEditor('library'))) {
          return;
        }
        await openLibrary(picked);
      } catch (err) {
        setError(
          isIpcError(err, 'NotFound') ? { title: t.notALibrary, detail: '' } : openFailureOf(err),
        );
      } finally {
        if (aliveRef.current) {
          setBusy(false);
        }
      }
    });
  };

  return (
    <div className={styles.welcome}>
      <div className={styles.dragRegion} data-tauri-drag-region />
      <section className={styles.card} aria-labelledby={titleId}>
        <span className={styles.logo}>
          <LibraryIcon size={26} strokeWidth={2} />
        </span>
        <div className={styles.heading}>
          <h1 id={titleId} className={styles.title}>
            {t.title}
          </h1>
          <p className={styles.lead}>{t.lead}</p>
        </div>

        {restoreError && (
          <Failure
            failure={openFailure(restoreError.error)}
            path={restoreError.path && tildePath(restoreError.path, home)}
          />
        )}
        {missingPath && (
          <p className={styles.notice} role="status">
            {t.missing(tildePath(missingPath, home))}
          </p>
        )}

        {recentLibraries.length > 0 && (
          <div className={styles.block}>
            <h2 className={styles.blockTitle}>{t.recentLibraries}</h2>
            <ul className={styles.recentList}>
              {recentLibraries.map((entry) => (
                <li
                  key={entry.path}
                  className={styles.recentRow}
                  data-missing={!entry.exists ? 'true' : undefined}
                >
                  <button
                    type="button"
                    className={styles.recentButton}
                    disabled={disabled}
                    onClick={() => openRecent(entry)}
                  >
                    <span className={styles.recentTop}>
                      <span className={styles.recentName}>{entry.name}</span>
                      {!entry.exists && (
                        <span className={styles.missingBadge}>{t.missingBadge}</span>
                      )}
                    </span>
                    <span className={styles.recentPath} title={entry.path}>
                      {tildePath(entry.path, home)}
                    </span>
                  </button>
                  <div className={styles.recentActions}>
                    <button
                      type="button"
                      className={styles.recentIconBtn}
                      data-pinned={entry.pinned ? 'true' : undefined}
                      aria-pressed={entry.pinned}
                      aria-label={entry.pinned ? t.unpin(entry.name) : t.pin(entry.name)}
                      title={entry.pinned ? t.unpin(entry.name) : t.pin(entry.name)}
                      disabled={disabled}
                      onClick={() => togglePinRecent(entry)}
                    >
                      <PinIcon size={13} strokeWidth={1.9} filled={entry.pinned} />
                    </button>
                    <button
                      type="button"
                      className={styles.recentIconBtn}
                      aria-label={t.removeRecent(entry.name)}
                      title={t.removeRecent(entry.name)}
                      disabled={disabled}
                      onClick={() => removeRecent(entry)}
                    >
                      <CloseIcon size={13} strokeWidth={2} />
                    </button>
                  </div>
                </li>
              ))}
            </ul>
          </div>
        )}

        <div className={styles.block}>
          <h2 className={styles.blockTitle}>{t.newLibrary}</h2>
          <div className={styles.location}>
            <span className={styles.folderIcon}>
              <FolderIcon size={16} strokeWidth={1.8} />
            </span>
            <span className={styles.path} title={location?.path}>
              {location ? tildePath(location.path, home) : '…'}
            </span>
            <Button size="sm" onClick={() => void changeLocation()} disabled={disabled}>
              {t.changeLocation}
            </Button>
          </div>
          {location?.syncService && (
            <p className={styles.warning} role="alert">
              <WarningIcon size={14} strokeWidth={2} />
              {t.syncWarning(location.syncService)}
            </p>
          )}
          {location?.status === 'existingLibrary' && (
            <p className={styles.hint}>{t.existingHere}</p>
          )}
          {location?.status === 'occupied' && (
            <p className={styles.warning} role="alert">
              <WarningIcon size={14} strokeWidth={2} />
              {t.occupied}
            </p>
          )}
          <Button
            variant="primary"
            className={styles.primary}
            onClick={createOrOpen}
            disabled={disabled || !location || location.status === 'occupied'}
          >
            {location?.status === 'existingLibrary' ? t.openThis : t.create}
          </Button>
        </div>

        <div className={styles.divider} />

        <Button onClick={() => void openExisting()} disabled={disabled}>
          {t.openExisting}
        </Button>

        {error && <Failure failure={error} />}
      </section>
    </div>
  );
}
