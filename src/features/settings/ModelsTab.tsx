import { homeDir } from '@tauri-apps/api/path';
import { useCallback, useEffect, useRef, useState } from 'react';

import { Button } from '../../components/Button/Button';
import { askConfirm } from '../../components/Overlay/overlayStore';
import { ja } from '../../i18n/ja';
import { pickModelFolder } from '../../ipc/dialogs';
import { revealPath } from '../../ipc/library';
import {
  cancelMlModel,
  deleteMlModel,
  downloadMlModel,
  importLocalMlModel,
  listMlModels,
  type MlModelEntryDto,
  type MlModelProgressEvent,
  type MlModelsSnapshotDto,
  onMlModelProgress,
} from '../../ipc/mlModels';
import { formatBytes, tildePath } from '../../lib/format';
import { notify } from '../../stores/noticeStore';
import styles from './ModelsTab.module.css';

const ts = ja.settings;
const tm = ja.settings.models;

type BusyAction = 'starting' | 'canceling' | 'importing' | 'deleting';

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function computePercent(done: number, total: number): number {
  if (total <= 0) {
    return 0;
  }
  return Math.max(0, Math.min(100, Math.round((done / total) * 100)));
}

/** 設定画面「AIモデル」タブ（M32b-1・ADR-288）。 */
export function ModelsTab() {
  const [snapshot, setSnapshot] = useState<MlModelsSnapshotDto | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [home, setHome] = useState<string | null>(null);
  const [progressById, setProgressById] = useState<Record<string, MlModelProgressEvent>>({});
  const [errorsById, setErrorsById] = useState<Record<string, string>>({});
  const [busyById, setBusyById] = useState<Record<string, BusyAction>>({});
  const namesRef = useRef<Record<string, string>>({});

  const reload = useCallback(async () => {
    try {
      const next = await listMlModels();
      const map: Record<string, string> = {};
      for (const m of next.models) {
        map[m.id] = m.displayName;
      }
      namesRef.current = map;
      setSnapshot(next);
      setLoadError(null);
    } catch (error) {
      setLoadError(errorMessage(error));
    }
  }, []);

  useEffect(() => {
    homeDir().then(setHome, () => undefined);
    void reload();
  }, [reload]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    onMlModelProgress((ev) => {
      if (!active) {
        return;
      }
      const name = namesRef.current[ev.modelId] ?? ev.modelId;
      if (ev.phase === 'downloading' || ev.phase === 'verifying' || ev.phase === 'compiling') {
        setProgressById((prev) => ({ ...prev, [ev.modelId]: ev }));
        setErrorsById((prev) => {
          if (!(ev.modelId in prev)) {
            return prev;
          }
          const copy = { ...prev };
          delete copy[ev.modelId];
          return copy;
        });
        return;
      }
      setProgressById((prev) => {
        if (!(ev.modelId in prev)) {
          return prev;
        }
        const copy = { ...prev };
        delete copy[ev.modelId];
        return copy;
      });
      setBusyById((prev) => {
        if (!(ev.modelId in prev)) {
          return prev;
        }
        const copy = { ...prev };
        delete copy[ev.modelId];
        return copy;
      });
      if (ev.phase === 'completed') {
        setErrorsById((prev) => {
          const copy = { ...prev };
          delete copy[ev.modelId];
          return copy;
        });
        notify(tm.downloadCompleted(name));
      } else if (ev.phase === 'canceled') {
        notify(tm.downloadCanceled(name));
      } else if (ev.phase === 'failed') {
        const msg = ev.message ?? ja.common.failed(name);
        setErrorsById((prev) => ({ ...prev, [ev.modelId]: msg }));
      }
      void reload();
    }).then(
      (fn) => {
        if (active) {
          unlisten = fn;
        } else {
          fn();
        }
      },
      () => undefined,
    );
    return () => {
      active = false;
      unlisten?.();
    };
  }, [reload]);

  const setBusy = (id: string, action: BusyAction | null) => {
    setBusyById((prev) => {
      if (action === null) {
        const copy = { ...prev };
        delete copy[id];
        return copy;
      }
      return { ...prev, [id]: action };
    });
  };

  const clearError = (id: string) => {
    setErrorsById((prev) => {
      if (!(id in prev)) {
        return prev;
      }
      const copy = { ...prev };
      delete copy[id];
      return copy;
    });
  };

  const handleDownload = async (model: MlModelEntryDto) => {
    clearError(model.id);
    setBusy(model.id, 'starting');
    try {
      await downloadMlModel(model.id);
      setProgressById((prev) => ({
        ...prev,
        [model.id]: prev[model.id] ?? {
          modelId: model.id,
          phase: 'downloading',
          bytesDownloaded: 0,
          totalBytes: model.downloadBytes,
          currentFile: null,
          message: null,
        },
      }));
    } catch (error) {
      setErrorsById((prev) => ({ ...prev, [model.id]: errorMessage(error) }));
    } finally {
      setBusy(model.id, null);
    }
  };

  const handleCancel = async (model: MlModelEntryDto) => {
    setBusy(model.id, 'canceling');
    try {
      await cancelMlModel(model.id);
    } catch (error) {
      setErrorsById((prev) => ({ ...prev, [model.id]: errorMessage(error) }));
    } finally {
      setBusy(model.id, null);
    }
  };

  const handleImportLocal = async (model: MlModelEntryDto) => {
    clearError(model.id);
    let picked: string | null;
    try {
      picked = await pickModelFolder(tm.importDialogTitle(model.displayName));
    } catch (error) {
      setErrorsById((prev) => ({ ...prev, [model.id]: errorMessage(error) }));
      return;
    }
    if (!picked) {
      return;
    }
    setBusy(model.id, 'importing');
    try {
      await importLocalMlModel(model.id, picked);
      notify(tm.imported(model.displayName));
      await reload();
    } catch (error) {
      setErrorsById((prev) => ({ ...prev, [model.id]: errorMessage(error) }));
    } finally {
      setBusy(model.id, null);
    }
  };

  const handleDelete = async (model: MlModelEntryDto) => {
    const ok = await askConfirm({
      title: tm.deleteTitle,
      message: tm.deleteMessage(model.displayName),
      confirm: tm.delete,
    });
    if (!ok) {
      return;
    }
    clearError(model.id);
    setBusy(model.id, 'deleting');
    try {
      await deleteMlModel(model.id);
      notify(tm.deleted(model.displayName));
      await reload();
    } catch (error) {
      setErrorsById((prev) => ({ ...prev, [model.id]: errorMessage(error) }));
    } finally {
      setBusy(model.id, null);
    }
  };

  const handleRevealModelsDir = (dir: string) => {
    revealPath(dir).catch((error) => notify(errorMessage(error)));
  };

  return (
    <div className={styles.root}>
      <section className={styles.banner} role="note" aria-label={tm.privacyTitle}>
        <h3 className={styles.bannerTitle}>{tm.privacyTitle}</h3>
        <p className={styles.bannerBody}>{tm.privacyBody}</p>
      </section>

      {loadError && (
        <div className={styles.errorBox} role="alert">
          <p className={styles.errorText}>
            {tm.loadFailed}: {loadError}
          </p>
          <Button size="sm" onClick={() => void reload()}>
            {tm.retry}
          </Button>
        </div>
      )}

      {!snapshot && !loadError && <p className={styles.statusText}>{tm.loading}</p>}

      {snapshot && (
        <>
          <section className={styles.section} aria-label={tm.builtinSection}>
            <h3 className={styles.sectionTitle}>{tm.builtinSection}</h3>
            <article className={styles.card}>
              <div className={styles.cardHead}>
                <div className={styles.cardTitleGroup}>
                  <h4 className={styles.cardTitle}>{snapshot.vision.displayName}</h4>
                  <span
                    className={
                      snapshot.vision.available
                        ? `${styles.badge} ${styles.badgeReady}`
                        : styles.badge
                    }
                  >
                    {snapshot.vision.available ? tm.visionReady : tm.visionUnavailable}
                  </span>
                </div>
                <span className={styles.metaRow}>{tm.visionSize}</span>
              </div>
              <p className={styles.summary}>{snapshot.vision.summary}</p>
            </article>
          </section>

          <section className={styles.section} aria-label={tm.coremlSection}>
            <h3 className={styles.sectionTitle}>{tm.coremlSection}</h3>
            {snapshot.models.map((model) => {
              const live = progressById[model.id];
              const error = errorsById[model.id];
              const busy = busyById[model.id];

              const isDownloading =
                live?.phase === 'downloading' || (!live && model.status.state === 'downloading');
              const isVerifying = live?.phase === 'verifying';
              const isCompiling =
                live?.phase === 'compiling' || (!live && model.status.state === 'compiling');
              const isActive = isDownloading || isVerifying || isCompiling;

              const doneBytes = live
                ? live.bytesDownloaded
                : model.status.state === 'downloading'
                  ? model.status.bytesDownloaded
                  : 0;
              const totalBytes = live
                ? live.totalBytes
                : model.status.state === 'downloading'
                  ? model.status.totalBytes
                  : model.downloadBytes;
              const percent = computePercent(doneBytes, totalBytes);

              const compileLabel =
                live?.phase === 'compiling' && live.message
                  ? live.message
                  : model.status.state === 'compiling'
                    ? model.status.step
                    : tm.compilingDefault;

              let statusText: string;
              let badgeClass = styles.badge;
              if (isDownloading) {
                statusText = tm.statusDownloading;
                badgeClass = `${styles.badge} ${styles.badgeActive}`;
              } else if (isVerifying) {
                statusText = tm.statusVerifying;
                badgeClass = `${styles.badge} ${styles.badgeActive}`;
              } else if (isCompiling) {
                statusText = tm.statusCompiling;
                badgeClass = `${styles.badge} ${styles.badgeActive}`;
              } else if (model.status.state === 'ready') {
                statusText = tm.statusReady;
                badgeClass = `${styles.badge} ${styles.badgeReady}`;
              } else if (model.status.state === 'corrupt') {
                statusText = tm.statusCorrupt;
                badgeClass = `${styles.badge} ${styles.badgeCorrupt}`;
              } else {
                statusText = tm.statusNotInstalled;
              }

              return (
                <article key={model.id} className={styles.card} aria-label={model.displayName}>
                  <div className={styles.cardHead}>
                    <div className={styles.cardTitleGroup}>
                      <h4 className={styles.cardTitle}>{model.displayName}</h4>
                      <span className={badgeClass}>{statusText}</span>
                      <span className={styles.licenseBadge}>{model.license}</span>
                    </div>
                  </div>
                  <p className={styles.summary}>{model.summary}</p>
                  <div className={styles.metaRow}>
                    <span>{tm.sizeDownload(formatBytes(model.downloadBytes))}</span>
                    <span>
                      {tm.sizeDisk(
                        formatBytes(
                          model.status.state === 'ready'
                            ? model.status.sizeBytes
                            : model.estimatedDiskBytes,
                        ),
                      )}
                    </span>
                    <span>{tm.licenseLabel(model.license)}</span>
                    {model.status.state === 'ready' && model.status.source === 'local_import' && (
                      <span>{tm.sourceLocal}</span>
                    )}
                  </div>

                  {model.licenseNotice && <p className={styles.notice}>{model.licenseNotice}</p>}

                  {model.status.state === 'corrupt' && !isActive && (
                    <div className={styles.errorBox} role="alert">
                      <p className={styles.errorText}>{model.status.reason}</p>
                    </div>
                  )}

                  {isActive && (
                    <div className={styles.progressWrap}>
                      <p className={styles.progressLabel}>
                        {isDownloading
                          ? tm.downloadingPercent(
                              percent,
                              formatBytes(doneBytes),
                              formatBytes(totalBytes),
                            )
                          : isVerifying
                            ? tm.verifyingLabel
                            : compileLabel}
                      </p>
                      <div
                        className={styles.progressTrack}
                        role="progressbar"
                        aria-label={model.displayName}
                        aria-valuemin={0}
                        aria-valuemax={100}
                        aria-valuenow={isDownloading ? percent : 100}
                      >
                        <div
                          className={styles.progressFill}
                          style={{ width: `${isDownloading ? percent : 100}%` }}
                        />
                      </div>
                    </div>
                  )}

                  {error && (
                    <div className={styles.errorBox} role="alert">
                      <p className={styles.errorText}>{error}</p>
                      <Button
                        size="sm"
                        disabled={isActive || busy !== undefined}
                        onClick={() => void handleDownload(model)}
                      >
                        {tm.retry}
                      </Button>
                    </div>
                  )}

                  <div className={styles.actions}>
                    {isActive ? (
                      <Button
                        size="sm"
                        disabled={busy === 'canceling'}
                        onClick={() => void handleCancel(model)}
                      >
                        {tm.cancel}
                      </Button>
                    ) : model.status.state === 'ready' ? (
                      <Button
                        size="sm"
                        disabled={busy !== undefined}
                        onClick={() => void handleDelete(model)}
                      >
                        {tm.delete}
                      </Button>
                    ) : (
                      <>
                        <Button
                          variant="primary"
                          size="sm"
                          disabled={busy !== undefined}
                          onClick={() => void handleDownload(model)}
                        >
                          {model.status.state === 'corrupt' ? tm.reinstall : tm.download}
                        </Button>
                        <Button
                          size="sm"
                          disabled={busy !== undefined}
                          onClick={() => void handleImportLocal(model)}
                        >
                          {busy === 'importing' ? tm.importing : tm.importLocal}
                        </Button>
                      </>
                    )}
                  </div>
                </article>
              );
            })}
          </section>

          <section className={styles.footer} aria-label={tm.storageTitle}>
            <div className={styles.footerRow}>
              <span className={styles.footerLabel}>
                {tm.totalInstalled(formatBytes(snapshot.totalInstalledBytes))}
              </span>
              <Button size="sm" onClick={() => handleRevealModelsDir(snapshot.modelsDir)}>
                {ts.reveal}
              </Button>
            </div>
            <p className={styles.path}>{tildePath(snapshot.modelsDir, home)}</p>
          </section>
        </>
      )}
    </div>
  );
}
