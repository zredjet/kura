import { homeDir } from '@tauri-apps/api/path';
import { useCallback, useEffect, useRef, useState } from 'react';

import { Button } from '../../components/Button/Button';
import { askConfirm } from '../../components/Overlay/overlayStore';
import { jaApp } from '../../i18n/ja/app';
import { pickModelFolder } from '../../ipc/dialogs';
import { revealPath } from '../../ipc/library';
import {
  cancelMlModel,
  deleteMlModel,
  downloadMlModel,
  importLocalMlModel,
  listMlModels,
  type MlModelActionKindDto,
  type MlModelEntryDto,
  type MlModelProgressEvent,
  type MlModelsSnapshotDto,
  onMlModelProgress,
} from '../../ipc/mlModels';
import { isIpcError } from '../../ipc/result';
import { formatBytes, tildePath } from '../../lib/format';
import { notify } from '../../stores/noticeStore';
import styles from './ModelsTab.module.css';

const ts = jaApp.settings;
const tm = jaApp.settings.models;

type BusyAction = 'starting' | 'canceling' | 'importing' | 'deleting';
type UiErrorAction = MlModelActionKindDto | 'cancel';
type UiError = {
  action: UiErrorAction;
  message: string;
  runId?: number;
};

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
  const [errorsById, setErrorsById] = useState<Record<string, UiError>>({});
  const [busyById, setBusyById] = useState<Record<string, BusyAction>>({});

  const mountedRef = useRef(true);
  const reloadSeqRef = useRef(0);
  const namesRef = useRef<Record<string, string>>({});
  /** モデルごとの現在追跡中 runId（古い runId の進捗イベントを破棄する）。 */
  const activeRunIdRef = useRef<Record<string, number>>({});
  /** モデルごとの終端到達済み最大 runId（高速失敗/完了の先着後に 0% 仮状態を入れない）。 */
  const terminalRunIdRef = useRef<Record<string, number>>({});
  /** 同期二重クリック防止ロック（ダイアログ・IPC の多重起動を即時遮断）。 */
  const inFlightRef = useRef<Set<string>>(new Set());
  /** キャンセル要求の多重送信防止ロック。 */
  const cancelInFlightRef = useRef<Set<string>>(new Set());
  /** 当該コンポーネント内で直接 await 中のオフライン操作（完了トースト重複防止）。 */
  const localAwaitActionRef = useRef<Record<string, 'import' | 'delete'>>({});
  /** 直接 await 中にキャンセルイベントを受信したモデル ID（catch でエラー枠を残さない）。 */
  const localCanceledRef = useRef<Set<string>>(new Set());
  /** ボタン置換時のフォーカス維持用カード参照。 */
  const cardRefs = useRef<Record<string, HTMLElement | null>>({});

  const restoreFocusIfLost = useCallback((modelId: string) => {
    queueMicrotask(() => {
      if (!mountedRef.current) {
        return;
      }
      const active = document.activeElement;
      if (active && active !== document.body && active !== document.documentElement) {
        return;
      }
      const card = cardRefs.current[modelId];
      if (!card) {
        return;
      }
      const btn = card.querySelector<HTMLButtonElement>('button:not(:disabled)');
      if (btn) {
        btn.focus();
      } else {
        card.focus();
      }
    });
  }, []);

  const reload = useCallback(async () => {
    const seq = ++reloadSeqRef.current;
    try {
      const next = await listMlModels();
      if (!mountedRef.current || seq !== reloadSeqRef.current) {
        return;
      }
      const map: Record<string, string> = {};
      for (const m of next.models) {
        map[m.id] = m.displayName;
        if (
          m.status.state === 'downloading' ||
          m.status.state === 'verifying' ||
          m.status.state === 'compiling'
        ) {
          activeRunIdRef.current[m.id] = Math.max(
            activeRunIdRef.current[m.id] ?? 0,
            m.status.runId,
          );
        }
      }
      namesRef.current = map;
      setSnapshot(next);
      setLoadError(null);
      setProgressById((prev) => {
        let changed = false;
        const copy = { ...prev };
        for (const m of next.models) {
          const isBackendActive =
            m.status.state === 'downloading' ||
            m.status.state === 'verifying' ||
            m.status.state === 'compiling';
          const live = copy[m.id];
          if (!isBackendActive && live && (terminalRunIdRef.current[m.id] ?? 0) >= live.runId) {
            delete copy[m.id];
            changed = true;
          }
        }
        return changed ? copy : prev;
      });
      setErrorsById((prev) => {
        let changed = false;
        const copy = { ...prev };
        for (const m of next.models) {
          const cur = copy[m.id];
          const term = terminalRunIdRef.current[m.id] ?? 0;
          const isStaleInstallError =
            m.status.state === 'ready' &&
            m.lastError !== null &&
            (m.lastError.action === 'download' || m.lastError.action === 'import');
          if (m.lastError && !isStaleInstallError) {
            const shouldAdopt =
              !cur ||
              (cur.runId ?? 0) < m.lastError.runId ||
              (cur.runId === m.lastError.runId && cur.action !== m.lastError.action);
            if (shouldAdopt && m.lastError.runId >= term) {
              copy[m.id] = {
                action: m.lastError.action,
                message: m.lastError.message,
                runId: m.lastError.runId,
              };
              changed = true;
            }
          } else if (
            cur &&
            (cur.runId !== undefined ||
              (m.status.state === 'ready' &&
                (cur.action === 'download' || cur.action === 'import')))
          ) {
            // バックエンド側で直近エラーが解消済み（lastError === null）または別プロセス等で導入完了（ready）なら古いエラーを消す
            delete copy[m.id];
            changed = true;
          }
        }
        return changed ? copy : prev;
      });
    } catch (error) {
      if (!mountedRef.current || seq !== reloadSeqRef.current) {
        return;
      }
      setLoadError(errorMessage(error));
    }
  }, []);

  useEffect(() => {
    mountedRef.current = true;
    homeDir().then(
      (dir) => {
        if (mountedRef.current) {
          setHome(dir);
        }
      },
      () => undefined,
    );

    let active = true;
    let unlisten: (() => void) | null = null;
    // イベント購読を先に確立してから初回一覧を取得し、起動隙間の完了取りこぼしを防ぐ（Claude M2）
    onMlModelProgress((ev) => {
      if (!active || !mountedRef.current) {
        return;
      }
      const prevTerminal = terminalRunIdRef.current[ev.modelId] ?? 0;
      if (ev.runId <= prevTerminal) {
        return;
      }
      const prevActive = activeRunIdRef.current[ev.modelId] ?? 0;
      if (ev.runId < prevActive) {
        return;
      }

      const name = namesRef.current[ev.modelId] ?? ev.modelId;
      if (ev.phase === 'downloading' || ev.phase === 'verifying' || ev.phase === 'compiling') {
        activeRunIdRef.current[ev.modelId] = ev.runId;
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

      terminalRunIdRef.current[ev.modelId] = Math.max(prevTerminal, ev.runId);
      if ((activeRunIdRef.current[ev.modelId] ?? 0) <= ev.runId) {
        delete activeRunIdRef.current[ev.modelId];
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

      const localAction = localAwaitActionRef.current[ev.modelId];
      if (ev.phase === 'completed') {
        setErrorsById((prev) => {
          if (!(ev.modelId in prev)) {
            return prev;
          }
          const copy = { ...prev };
          delete copy[ev.modelId];
          return copy;
        });
        if (!localAction) {
          if (ev.action === 'download') {
            notify(tm.downloadCompleted(name));
          } else if (ev.action === 'import') {
            notify(tm.imported(name));
          } else if (ev.action === 'delete') {
            notify(tm.deleted(name));
          }
        }
      } else if (ev.phase === 'canceled') {
        if (localAction) {
          localCanceledRef.current.add(ev.modelId);
        }
        setErrorsById((prev) => {
          if (!(ev.modelId in prev)) {
            return prev;
          }
          const copy = { ...prev };
          delete copy[ev.modelId];
          return copy;
        });
        if (ev.action === 'import') {
          notify(tm.importCanceled(name));
        } else if (ev.action === 'download') {
          notify(tm.downloadCanceled(name));
        }
      } else if (ev.phase === 'failed') {
        const msg = ev.message ?? jaApp.common.failed(name);
        setErrorsById((prev) => ({
          ...prev,
          [ev.modelId]: {
            action: ev.action,
            message: msg,
            runId: ev.runId,
          },
        }));
      }
      restoreFocusIfLost(ev.modelId);
      void reload();
    }).then(
      (fn) => {
        if (active) {
          unlisten = fn;
          void reload();
        } else {
          fn();
        }
      },
      () => {
        if (active) {
          void reload();
        }
      },
    );

    return () => {
      active = false;
      mountedRef.current = false;
      unlisten?.();
    };
  }, [reload, restoreFocusIfLost]);

  const hasBusyModel = snapshot?.models.some((m) => m.status.state === 'busy') ?? false;

  useEffect(() => {
    if (!hasBusyModel) {
      return;
    }
    const timer = window.setInterval(() => {
      void reload();
    }, 2000);
    return () => {
      window.clearInterval(timer);
    };
  }, [hasBusyModel, reload]);

  const setBusy = (id: string, action: BusyAction | null) => {
    setBusyById((prev) => {
      if (action === null) {
        if (!(id in prev)) {
          return prev;
        }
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
    if (inFlightRef.current.has(model.id)) {
      return;
    }
    inFlightRef.current.add(model.id);
    clearError(model.id);
    setBusy(model.id, 'starting');
    try {
      const runId = await downloadMlModel(model.id);
      if (!mountedRef.current) {
        return;
      }
      // すでに同一または後続 runId の終端イベントが先着していれば 0% 仮状態を入れない（Gemini H2 / Codex M2）
      if ((terminalRunIdRef.current[model.id] ?? 0) >= runId) {
        return;
      }
      activeRunIdRef.current[model.id] = Math.max(activeRunIdRef.current[model.id] ?? 0, runId);
      setProgressById((prev) => {
        const existing = prev[model.id];
        if (existing && existing.runId >= runId) {
          return prev;
        }
        return {
          ...prev,
          [model.id]: {
            runId,
            action: 'download',
            modelId: model.id,
            phase: 'downloading',
            bytesDownloaded: 0,
            totalBytes: model.downloadBytes,
            currentFile: null,
            message: null,
          },
        };
      });
      restoreFocusIfLost(model.id);
    } catch (error) {
      if (!mountedRef.current) {
        return;
      }
      setErrorsById((prev) => ({
        ...prev,
        [model.id]: { action: 'download', message: errorMessage(error) },
      }));
    } finally {
      inFlightRef.current.delete(model.id);
      if (mountedRef.current) {
        setBusy(model.id, null);
      }
    }
  };

  const handleCancel = async (model: MlModelEntryDto) => {
    if (cancelInFlightRef.current.has(model.id)) {
      return;
    }
    cancelInFlightRef.current.add(model.id);
    setBusy(model.id, 'canceling');
    try {
      const canceled = await cancelMlModel(model.id);
      if (!mountedRef.current) {
        return;
      }
      if (!canceled) {
        // バックエンド側ですでに終了済みだった場合は即クリアして最新状態へ同期する
        setProgressById((prev) => {
          if (!(model.id in prev)) {
            return prev;
          }
          const copy = { ...prev };
          delete copy[model.id];
          return copy;
        });
        setBusy(model.id, null);
        restoreFocusIfLost(model.id);
        void reload();
      }
      // canceled === true のときは終端イベント到着まで 'canceling' 表示を維持する
    } catch (error) {
      if (!mountedRef.current) {
        return;
      }
      setErrorsById((prev) => ({
        ...prev,
        [model.id]: { action: 'cancel', message: errorMessage(error) },
      }));
      setBusy(model.id, null);
    } finally {
      cancelInFlightRef.current.delete(model.id);
    }
  };

  const handleImportLocal = async (model: MlModelEntryDto) => {
    if (inFlightRef.current.has(model.id)) {
      return;
    }
    inFlightRef.current.add(model.id);
    clearError(model.id);
    try {
      let picked: string | null;
      try {
        picked = await pickModelFolder(tm.importDialogTitle(model.displayName));
      } catch (error) {
        if (mountedRef.current) {
          setErrorsById((prev) => ({
            ...prev,
            [model.id]: { action: 'import', message: errorMessage(error) },
          }));
        }
        return;
      }
      if (!picked || !mountedRef.current) {
        return;
      }
      localAwaitActionRef.current[model.id] = 'import';
      localCanceledRef.current.delete(model.id);
      setBusy(model.id, 'importing');
      try {
        await importLocalMlModel(model.id, picked);
        if (!mountedRef.current) {
          return;
        }
        notify(tm.imported(model.displayName));
        restoreFocusIfLost(model.id);
        await reload();
      } catch (error) {
        if (!mountedRef.current) {
          return;
        }
        if (isIpcError(error, 'Conflict') || localCanceledRef.current.has(model.id)) {
          clearError(model.id);
          restoreFocusIfLost(model.id);
          void reload();
          return;
        }
        const msg = errorMessage(error);
        setErrorsById((prev) => {
          const cur = prev[model.id];
          if (cur && cur.action === 'import' && cur.runId !== undefined) {
            return prev;
          }
          return {
            ...prev,
            [model.id]: { action: 'import', message: msg },
          };
        });
      } finally {
        delete localAwaitActionRef.current[model.id];
        localCanceledRef.current.delete(model.id);
        if (mountedRef.current) {
          setBusy(model.id, null);
        }
      }
    } finally {
      inFlightRef.current.delete(model.id);
    }
  };

  const handleDelete = async (model: MlModelEntryDto) => {
    if (inFlightRef.current.has(model.id)) {
      return;
    }
    inFlightRef.current.add(model.id);
    try {
      const ok = await askConfirm({
        title: tm.deleteTitle,
        message: tm.deleteMessage(model.displayName),
        confirm: tm.delete,
      });
      if (!ok || !mountedRef.current) {
        return;
      }
      clearError(model.id);
      localAwaitActionRef.current[model.id] = 'delete';
      localCanceledRef.current.delete(model.id);
      setBusy(model.id, 'deleting');
      try {
        await deleteMlModel(model.id);
        if (!mountedRef.current) {
          return;
        }
        notify(tm.deleted(model.displayName));
        restoreFocusIfLost(model.id);
        await reload();
      } catch (error) {
        if (!mountedRef.current) {
          return;
        }
        if (isIpcError(error, 'Conflict') || localCanceledRef.current.has(model.id)) {
          clearError(model.id);
          restoreFocusIfLost(model.id);
          void reload();
          return;
        }
        const msg = errorMessage(error);
        setErrorsById((prev) => {
          const cur = prev[model.id];
          if (cur && cur.action === 'delete' && cur.runId !== undefined) {
            return prev;
          }
          return {
            ...prev,
            [model.id]: { action: 'delete', message: msg },
          };
        });
      } finally {
        delete localAwaitActionRef.current[model.id];
        localCanceledRef.current.delete(model.id);
        if (mountedRef.current) {
          setBusy(model.id, null);
        }
      }
    } finally {
      inFlightRef.current.delete(model.id);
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
              const visibleError =
                error &&
                !(
                  model.status.state === 'ready' &&
                  (error.action === 'download' || error.action === 'import')
                )
                  ? error
                  : undefined;
              const busy = busyById[model.id];

              const isDownloading =
                live?.phase === 'downloading' || (!live && model.status.state === 'downloading');
              const isVerifying =
                live?.phase === 'verifying' || (!live && model.status.state === 'verifying');
              const isCompiling =
                live?.phase === 'compiling' || (!live && model.status.state === 'compiling');
              const isExternalBusy = !live && model.status.state === 'busy';
              const isActive = isDownloading || isVerifying || isCompiling;

              const doneBytes = live
                ? live.bytesDownloaded
                : model.status.state === 'downloading' || model.status.state === 'verifying'
                  ? model.status.bytesDownloaded
                  : 0;
              const totalBytes = live
                ? live.totalBytes
                : model.status.state === 'downloading' || model.status.state === 'verifying'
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
              } else if (isExternalBusy) {
                statusText = tm.statusBusy;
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
                <article
                  key={model.id}
                  ref={(el) => {
                    cardRefs.current[model.id] = el;
                  }}
                  tabIndex={-1}
                  className={styles.card}
                  aria-label={model.displayName}
                >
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

                  {(isActive || isExternalBusy) && (
                    <div className={styles.progressWrap}>
                      <p className={styles.progressLabel} aria-live="polite">
                        {isDownloading
                          ? tm.downloadingPercent(
                              percent,
                              formatBytes(doneBytes),
                              formatBytes(totalBytes),
                            )
                          : isVerifying
                            ? tm.verifyingLabel
                            : isCompiling
                              ? compileLabel
                              : model.status.state === 'busy'
                                ? model.status.reason
                                : tm.statusBusy}
                      </p>
                      <div
                        className={styles.progressTrack}
                        role="progressbar"
                        aria-label={model.displayName}
                        aria-valuemin={0}
                        aria-valuemax={100}
                        {...(isDownloading ? { 'aria-valuenow': percent } : {})}
                      >
                        <div
                          className={styles.progressFill}
                          style={{ width: `${isDownloading ? percent : 100}%` }}
                        />
                      </div>
                    </div>
                  )}

                  {visibleError && (
                    <div className={styles.errorBox} role="alert">
                      <p className={styles.errorText}>{visibleError.message}</p>
                      {visibleError.action === 'download' && (
                        <Button
                          size="sm"
                          disabled={isActive || isExternalBusy || busy !== undefined}
                          onClick={() => void handleDownload(model)}
                        >
                          {tm.retryDownload}
                        </Button>
                      )}
                      {visibleError.action === 'import' && (
                        <Button
                          size="sm"
                          disabled={isActive || isExternalBusy || busy !== undefined}
                          onClick={() => void handleImportLocal(model)}
                        >
                          {tm.retryImport}
                        </Button>
                      )}
                      {visibleError.action === 'delete' && (
                        <Button
                          size="sm"
                          disabled={isActive || isExternalBusy || busy !== undefined}
                          onClick={() => void handleDelete(model)}
                        >
                          {tm.retryDelete}
                        </Button>
                      )}
                    </div>
                  )}

                  <div className={styles.actions}>
                    {isActive ? (
                      <Button
                        size="sm"
                        disabled={busy === 'canceling'}
                        onClick={() => void handleCancel(model)}
                      >
                        {busy === 'canceling' ? tm.canceling : tm.cancel}
                      </Button>
                    ) : isExternalBusy ? (
                      <Button size="sm" onClick={() => void reload()}>
                        {tm.reloadBusy}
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
                        {model.status.state === 'corrupt' && (
                          <Button
                            size="sm"
                            disabled={busy !== undefined}
                            onClick={() => void handleDelete(model)}
                          >
                            {tm.delete}
                          </Button>
                        )}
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
              <Button
                size="sm"
                disabled={!snapshot.modelsDirExists}
                onClick={() => handleRevealModelsDir(snapshot.modelsDir)}
              >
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
