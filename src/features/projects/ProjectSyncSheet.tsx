import { useVirtualizer } from '@tanstack/react-virtual';
import { type ReactNode, useEffect, useId, useMemo, useRef, useState } from 'react';
import { Button } from '../../components/Button/Button';
import { Dialog } from '../../components/Dialog/Dialog';
import { askConfirm } from '../../components/Overlay/overlayStore';
import { Segmented } from '../../components/Segmented/Segmented';
import { WarningIcon } from '../../components/icons/WarningIcon';
import { jaApp as jaA } from '../../i18n/ja/app';
import { jaLibrary as jaL } from '../../i18n/ja/library';
import { projectSync } from '../../i18n/ja/workflows/projects';
import { revealPath } from '../../ipc/library';
import type {
  ProjectSyncApplySummaryDto,
  ProjectSyncApplyTargetDto,
  ProjectSyncLinkStatusDto,
  ProjectSyncStatusDto,
  ProjectUnownedMatchDto,
  ProjectUnusedReportDto,
  SyncDriftStateDto,
} from '../../ipc/projects';
import { dateTimeLabel } from '../../lib/dates';
import { formatBytes, formatCount } from '../../lib/format';
import { onAnyJob } from '../../stores/jobsStore';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import styles from './ProjectSyncSheet.module.css';
import { useProjectStore } from './projectStore';
import {
  closeProjectSyncSheet,
  formatSyncSummaryBreakdown,
  MAX_SYNC_TARGETS,
  type ProjectSyncTab,
  type SyncJobProgressState,
  useProjectSyncStore,
} from './projectSyncStore';
const t = projectSync;

const VIRTUAL_ROW_GAP = 8;
const VIRTUAL_MAX_HEIGHT = 320;
const VIRTUAL_LINK_ESTIMATE = 84;
const VIRTUAL_COMPACT_ESTIMATE = 64;
const VIRTUAL_WARNING_ESTIMATE = 78;
const MAX_CONFIRM_PATHS = 50;

interface ConfirmScope {
  projectId: number;
  sessionSeq: number;
  sessionId: number | null;
}

function captureConfirmScope(projectId: number): ConfirmScope {
  const lib = useLibraryStore.getState();
  return {
    projectId,
    sessionSeq: lib.sessionSeq,
    sessionId: lib.info?.sessionId ?? null,
  };
}

function isSameConfirmScope(scope: ConfirmScope): boolean {
  const currentProjectId = useProjectSyncStore.getState().projectId;
  const lib = useLibraryStore.getState();
  return (
    currentProjectId === scope.projectId &&
    lib.sessionSeq === scope.sessionSeq &&
    (lib.info?.sessionId ?? null) === scope.sessionId
  );
}

function isValidProjectRelPath(relPath: string): boolean {
  if (!relPath || relPath.startsWith('/') || relPath.endsWith('/')) return false;
  if (relPath.includes('\\') || relPath.includes('\0')) return false;
  return relPath.split('/').every((seg) => seg !== '' && seg !== '.' && seg !== '..');
}

function joinProjectPath(root: string, relPath: string): string {
  const base = root.endsWith('/') ? root.slice(0, -1) : root;
  return `${base}/${relPath}`;
}

function revealProjectFile(root: string, relPath: string): void {
  if (!root || !isValidProjectRelPath(relPath)) return;
  revealPath(joinProjectPath(root, relPath)).catch((error: unknown) => {
    notify(jaA.common.failed(error instanceof Error ? error.message : String(error)));
  });
}

function stateLabel(state: SyncDriftStateDto): string {
  return t.summary[state];
}

/** プロジェクト同期・未使用一覧向けの仮想スクロールリスト（@tanstack/react-virtual）。 */
function VirtualRowList<T>({
  items,
  estimateSize,
  getItemKey,
  renderItem,
  ariaLabel,
  resetKey,
}: {
  items: readonly T[];
  estimateSize: number;
  getItemKey: (item: T, index: number) => string | number;
  renderItem: (item: T, index: number) => ReactNode;
  ariaLabel: string;
  resetKey: unknown;
}) {
  const scrollRef = useRef<HTMLDivElement>(null);
  // React Compiler は使っていないので、メモ化できない API の警告は当てはまらない
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => estimateSize,
    getItemKey: (index) => {
      const item = items[index];
      return item === undefined ? index : getItemKey(item, index);
    },
    measureElement: (el) => {
      const height = el.getBoundingClientRect().height;
      return height > 0 ? height : estimateSize;
    },
    overscan: 8,
    gap: VIRTUAL_ROW_GAP,
    initialRect: { width: 680, height: VIRTUAL_MAX_HEIGHT },
  });

  useEffect(() => {
    if (scrollRef.current) {
      scrollRef.current.scrollTop = 0;
    }
    virtualizer.scrollToOffset(0);
  }, [resetKey, virtualizer]);

  useEffect(() => {
    virtualizer.measure();
  }, [items, virtualizer]);

  const totalHeight = virtualizer.getTotalSize();
  const boxHeight = Math.min(Math.max(totalHeight, estimateSize), VIRTUAL_MAX_HEIGHT);

  return (
    <div
      ref={scrollRef}
      className={styles.virtualScroll}
      style={{ height: boxHeight }}
      aria-label={ariaLabel}
    >
      <ul className={styles.virtualList} style={{ height: totalHeight }}>
        {virtualizer.getVirtualItems().map((vItem) => {
          const item = items[vItem.index];
          if (item === undefined) return null;
          return (
            <li
              key={vItem.key}
              data-index={vItem.index}
              ref={virtualizer.measureElement}
              className={styles.virtualItem}
              style={{ transform: `translateY(${vItem.start}px)` }}
            >
              {renderItem(item, vItem.index)}
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/**
 * プロジェクトの同期状況・未使用素材シート（M31a / M31b）。
 * 所有済み同期リンクの差分確認・原子的 1 クリック再同期・明示採用／リンク解除と、
 * オンデマンド未使用素材参照スキャンを提供する。
 */
export function ProjectSyncSheet() {
  const projectId = useProjectSyncStore((s) => s.projectId);
  if (projectId === null) return null;
  return <SheetContent key={projectId} projectId={projectId} />;
}

interface BatchConfirmState {
  scope: ConfirmScope;
  links: ProjectSyncLinkStatusDto[];
  totalOutdated: number;
}

interface ConflictConfirmState {
  scope: ConfirmScope;
  link: ProjectSyncLinkStatusDto;
}

function buildExpectedHashTarget(link: ProjectSyncLinkStatusDto): ProjectSyncApplyTargetDto | null {
  if (link.diskHash === null) return null;
  return {
    relPath: link.relPath,
    expectedLinkId: link.id,
    expectedItemId: link.itemId,
    expectedLinkUpdatedAt: link.updatedAt,
    policy: { kind: 'expectedHash', expectedDiskHash: link.diskHash },
  };
}

function buildCreateMissingTarget(link: ProjectSyncLinkStatusDto): ProjectSyncApplyTargetDto {
  return {
    relPath: link.relPath,
    expectedLinkId: link.id,
    expectedItemId: link.itemId,
    expectedLinkUpdatedAt: link.updatedAt,
    policy: { kind: 'createMissing' },
  };
}

function SheetContent({ projectId }: { projectId: number }) {
  const titleId = useId();
  const bodyRef = useRef<HTMLDivElement>(null);
  const project = useProjectStore((s) => s.list.find((p) => p.id === projectId));
  const tab = useProjectSyncStore((s) => s.tab);
  const setTab = useProjectSyncStore((s) => s.setTab);
  const syncStatus = useProjectSyncStore((s) => s.syncStatus);
  const syncLoading = useProjectSyncStore((s) => s.syncLoading);
  const syncError = useProjectSyncStore((s) => s.syncError);
  const syncApplying = useProjectSyncStore((s) => s.syncApplying);
  const syncPaused = useProjectSyncStore((s) => s.syncPaused);
  const syncJobProgress = useProjectSyncStore((s) => s.syncJobProgress);
  const lastSyncSummary = useProjectSyncStore((s) => s.lastSyncSummary);
  const unusedReport = useProjectSyncStore((s) => s.unusedReport);
  const unusedLoading = useProjectSyncStore((s) => s.unusedLoading);
  const unusedError = useProjectSyncStore((s) => s.unusedError);
  const busyPath = useProjectSyncStore((s) => s.busyPath);
  const refreshSyncStatus = useProjectSyncStore((s) => s.refreshSyncStatus);
  const adopt = useProjectSyncStore((s) => s.adopt);
  const unlink = useProjectSyncStore((s) => s.unlink);
  const applySync = useProjectSyncStore((s) => s.applySync);
  const resumeSyncJob = useProjectSyncStore((s) => s.resumeSyncJob);
  const cancelSyncJob = useProjectSyncStore((s) => s.cancelSyncJob);
  const handleProjectJobEvent = useProjectSyncStore((s) => s.handleProjectJobEvent);
  const dismissSyncSummary = useProjectSyncStore((s) => s.dismissSyncSummary);
  const runUnusedScan = useProjectSyncStore((s) => s.runUnusedScan);

  const [batchConfirm, setBatchConfirm] = useState<BatchConfirmState | null>(null);
  const [conflictConfirm, setConflictConfirm] = useState<ConflictConfirmState | null>(null);

  const projectName = project?.name ?? jaL.library.projectTitle;
  const projectRoot = syncStatus?.projectRoot ?? project?.root ?? '';
  const mutationBusy = busyPath !== null || syncApplying;

  const outdatedLinks = useMemo(
    () =>
      syncStatus?.links.filter(
        (l) =>
          !l.itemTrashed &&
          l.diskHash !== null &&
          (l.state === 'outdatedCopy' || l.state === 'outdatedConvert'),
      ) ?? [],
    [syncStatus],
  );
  const outdatedCount = outdatedLinks.length;

  useEffect(() => {
    if (bodyRef.current) {
      bodyRef.current.scrollTop = 0;
    }
  }, [tab]);

  useEffect(() => {
    return onAnyJob((event) => {
      handleProjectJobEvent(event);
    });
  }, [handleProjectJobEvent]);

  const restoreFocusToSheet = () => {
    queueMicrotask(() => {
      const sheetBody = bodyRef.current;
      if (!sheetBody) return;
      const active = document.activeElement;
      if (
        !active ||
        active === document.body ||
        !sheetBody.closest('[role="dialog"]')?.contains(active)
      ) {
        sheetBody.focus();
      }
    });
  };

  const tabOptions: readonly { value: ProjectSyncTab; label: string }[] = [
    { value: 'sync', label: t.tabSync },
    { value: 'unused', label: t.tabUnused },
  ];

  const handleAdopt = async (item: ProjectUnownedMatchDto) => {
    if (item.isImportSource) return;
    const st = useProjectSyncStore.getState();
    if (st.busyPath !== null || st.syncApplying) return;
    // 確認ダイアログ表示中のプロジェクト切替・ライブラリ切替を検知できるよう事前に記録する
    const scope = captureConfirmScope(projectId);
    const ok = await askConfirm({
      title: t.adoptConfirmTitle,
      message: t.adoptConfirmMessage(item.relPath, item.itemTitle),
      confirm: t.adoptConfirmButton,
    });
    if (!ok || !isSameConfirmScope(scope)) return;
    await adopt(item.relPath, item.itemId);
  };

  const openBatchConfirm = () => {
    if (outdatedCount === 0 || mutationBusy || syncLoading || syncStatus?.rootMissing) return;
    setBatchConfirm({
      scope: captureConfirmScope(projectId),
      links: outdatedLinks.slice(0, MAX_SYNC_TARGETS),
      totalOutdated: outdatedLinks.length,
    });
  };

  const confirmBatchResync = () => {
    if (!batchConfirm) return;
    const { scope, links } = batchConfirm;
    setBatchConfirm(null);
    if (!isSameConfirmScope(scope)) return;
    const targets = links
      .map(buildExpectedHashTarget)
      .filter((item): item is ProjectSyncApplyTargetDto => item !== null);
    if (targets.length === 0) return;
    void applySync(targets);
    restoreFocusToSheet();
  };

  const handleSingleResync = (link: ProjectSyncLinkStatusDto) => {
    if (mutationBusy || syncStatus?.rootMissing || link.itemTrashed) return;
    const target = buildExpectedHashTarget(link);
    if (!target) return;
    void applySync([target]);
  };

  const openConflictConfirm = (link: ProjectSyncLinkStatusDto) => {
    if (mutationBusy || syncStatus?.rootMissing || link.itemTrashed) return;
    if (link.state === 'externalConflict' && link.diskHash === null) return;
    setConflictConfirm({
      scope: captureConfirmScope(projectId),
      link,
    });
  };

  const confirmConflictOverwrite = () => {
    if (!conflictConfirm) return;
    const { scope, link } = conflictConfirm;
    setConflictConfirm(null);
    if (!isSameConfirmScope(scope)) return;
    const target =
      link.state === 'missingOnDisk'
        ? buildCreateMissingTarget(link)
        : buildExpectedHashTarget(link);
    if (!target) return;
    void applySync([target]);
    restoreFocusToSheet();
  };

  return (
    <>
      <Dialog size="lg" labelledBy={titleId} onClose={closeProjectSyncSheet}>
        <div className={styles.head}>
          <div className={styles.headTop}>
            <div className={styles.titleGroup}>
              <h2 id={titleId} className={styles.title}>
                {t.title(projectName)}
              </h2>
              {projectRoot && <p className={styles.sub}>{projectRoot}</p>}
            </div>
          </div>
          <div className={styles.tabs}>
            <Segmented label={t.tabLabel} value={tab} options={tabOptions} onChange={setTab} />
            {tab === 'sync' ? (
              <div className={styles.toolbarActions}>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={
                    outdatedCount === 0 ||
                    Boolean(syncStatus?.rootMissing) ||
                    syncLoading ||
                    mutationBusy
                  }
                  onClick={openBatchConfirm}
                >
                  {t.batchResyncButton(formatCount(outdatedCount))}
                </Button>
                <Button
                  size="sm"
                  disabled={syncLoading || busyPath !== null || (syncApplying && !syncPaused)}
                  onClick={() => void refreshSyncStatus()}
                >
                  {syncLoading ? t.refreshing : t.refresh}
                </Button>
              </div>
            ) : (
              <Button
                size="sm"
                variant="primary"
                disabled={unusedLoading}
                onClick={() => void runUnusedScan()}
              >
                {unusedLoading
                  ? t.unused.scanning
                  : unusedReport
                    ? t.unused.rescanButton
                    : t.unused.scanButton}
              </Button>
            )}
          </div>
        </div>

        <div ref={bodyRef} tabIndex={-1} className={styles.body}>
          {tab === 'sync' ? (
            <SyncStatusTab
              status={syncStatus}
              loading={syncLoading}
              error={syncError}
              mutationBusy={mutationBusy}
              syncApplying={syncApplying}
              syncPaused={syncPaused}
              syncJobProgress={syncJobProgress}
              lastSyncSummary={lastSyncSummary}
              onResumeSync={() => void resumeSyncJob()}
              onCancelSync={() => void cancelSyncJob()}
              onDismissSummary={dismissSyncSummary}
              onResyncOne={handleSingleResync}
              onRequestOverwrite={openConflictConfirm}
              onAdopt={(item) => void handleAdopt(item)}
              onUnlink={(relPath) => void unlink(relPath)}
            />
          ) : (
            <UnusedScanTab
              report={unusedReport}
              loading={unusedLoading}
              error={unusedError}
              projectRoot={projectRoot}
            />
          )}
        </div>

        <div className={styles.actions}>
          <Button onClick={closeProjectSyncSheet}>{t.close}</Button>
        </div>
      </Dialog>

      {batchConfirm !== null && (
        <BatchResyncDialog
          paths={batchConfirm.links.map((l) => l.relPath)}
          totalOutdated={batchConfirm.totalOutdated}
          onCancel={() => setBatchConfirm(null)}
          onConfirm={confirmBatchResync}
        />
      )}

      {conflictConfirm !== null && (
        <ConflictOverwriteDialog
          link={conflictConfirm.link}
          onCancel={() => setConflictConfirm(null)}
          onConfirm={confirmConflictOverwrite}
        />
      )}
    </>
  );
}

function BatchResyncDialog({
  paths,
  totalOutdated,
  onCancel,
  onConfirm,
}: {
  paths: readonly string[];
  totalOutdated: number;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const titleId = useId();
  const shown = paths.slice(0, MAX_CONFIRM_PATHS);
  const hiddenCount = paths.length - shown.length;
  const remainingAfterLimit = Math.max(0, totalOutdated - paths.length);

  return (
    <Dialog size="md" labelledBy={titleId} onClose={onCancel}>
      <div className={styles.confirmContent}>
        <h2 id={titleId} className={styles.confirmTitle}>
          {t.batchConfirmTitle}
        </h2>
        <p className={styles.confirmBody}>{t.batchConfirmBody(formatCount(paths.length))}</p>
        {remainingAfterLimit > 0 && (
          <div className={styles.alert} role="status">
            <span className={styles.alertIcon} aria-hidden="true">
              <WarningIcon size={16} strokeWidth={2} />
            </span>
            <div className={styles.alertBody}>
              <span className={styles.alertTitle}>
                {t.batchConfirmTruncated(
                  formatCount(MAX_SYNC_TARGETS),
                  formatCount(remainingAfterLimit),
                )}
              </span>
            </div>
          </div>
        )}
        <p className={styles.confirmSafety}>{t.batchConfirmSafety}</p>
        <ul className={styles.confirmPathList}>
          {shown.map((relPath) => (
            <li key={relPath} className={styles.confirmPathItem}>
              {relPath}
            </li>
          ))}
          {hiddenCount > 0 && (
            <li className={styles.confirmPathMore}>
              {t.batchConfirmMore(formatCount(hiddenCount))}
            </li>
          )}
        </ul>
      </div>
      <div className={styles.actions}>
        <Button onClick={onCancel}>{t.cancel}</Button>
        <Button variant="primary" onClick={onConfirm}>
          {t.batchConfirmButton(formatCount(paths.length))}
        </Button>
      </div>
    </Dialog>
  );
}

function ConflictOverwriteDialog({
  link,
  onCancel,
  onConfirm,
}: {
  link: ProjectSyncLinkStatusDto;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const titleId = useId();
  const isMissing = link.state === 'missingOnDisk';

  return (
    <Dialog size="md" labelledBy={titleId} onClose={onCancel}>
      <div className={styles.confirmContent}>
        <div className={styles.alert} data-severity={isMissing ? 'warn' : 'danger'} role="alert">
          <span className={styles.alertIcon} aria-hidden="true">
            <WarningIcon size={16} strokeWidth={2} />
          </span>
          <div className={styles.alertBody}>
            <h2 id={titleId} className={styles.confirmTitle}>
              {isMissing ? t.missingConfirmTitle : t.conflictConfirmTitle}
            </h2>
            <p className={styles.confirmBody}>
              {isMissing
                ? t.missingConfirmBody(link.relPath, link.itemTitle)
                : t.conflictConfirmBody(link.relPath, link.itemTitle)}
            </p>
            {!isMissing && link.sourceChanged && (
              <p className={styles.confirmBody}>{t.conflictConfirmSourceChanged}</p>
            )}
          </div>
        </div>
        <p className={styles.confirmSafety}>
          {isMissing ? t.missingConfirmSafety : t.conflictConfirmSafety}
        </p>
      </div>
      <div className={styles.actions}>
        <Button onClick={onCancel}>{t.cancel}</Button>
        <Button variant="primary" onClick={onConfirm}>
          {isMissing ? t.missingConfirmButton : t.conflictConfirmButton}
        </Button>
      </div>
    </Dialog>
  );
}

function SyncStatusTab({
  status,
  loading,
  error,
  mutationBusy,
  syncApplying,
  syncPaused,
  syncJobProgress,
  lastSyncSummary,
  onResumeSync,
  onCancelSync,
  onDismissSummary,
  onResyncOne,
  onRequestOverwrite,
  onAdopt,
  onUnlink,
}: {
  status: ProjectSyncStatusDto | null;
  loading: boolean;
  error: string | null;
  mutationBusy: boolean;
  syncApplying: boolean;
  syncPaused: boolean;
  syncJobProgress: SyncJobProgressState | null;
  lastSyncSummary: ProjectSyncApplySummaryDto | null;
  onResumeSync: () => void;
  onCancelSync: () => void;
  onDismissSummary: () => void;
  onResyncOne: (link: ProjectSyncLinkStatusDto) => void;
  onRequestOverwrite: (link: ProjectSyncLinkStatusDto) => void;
  onAdopt: (item: ProjectUnownedMatchDto) => void;
  onUnlink: (relPath: string) => void;
}) {
  if (error) {
    return (
      <div className={styles.alert} data-severity="danger" role="alert">
        <span className={styles.alertIcon} aria-hidden="true">
          <WarningIcon size={16} strokeWidth={2} />
        </span>
        <div className={styles.alertBody}>
          <span className={styles.alertTitle}>{jaA.common.failed(error)}</span>
        </div>
      </div>
    );
  }

  if (!status && loading) {
    return <p className={styles.metaText}>{t.refreshing}</p>;
  }

  if (!status) {
    return null;
  }

  const summary = status.summary;
  const pills: { key: string; label: string; count: number; tone?: string }[] = [
    { key: 'upToDate', label: t.summary.upToDate, count: summary.upToDate, tone: 'ok' },
    {
      key: 'outdatedCopy',
      label: t.summary.outdatedCopy,
      count: summary.outdatedCopy,
      tone: summary.outdatedCopy > 0 ? 'accent' : undefined,
    },
    {
      key: 'outdatedConvert',
      label: t.summary.outdatedConvert,
      count: summary.outdatedConvert,
      tone: summary.outdatedConvert > 0 ? 'accent' : undefined,
    },
    {
      key: 'externalConflict',
      label: t.summary.externalConflict,
      count: summary.externalConflict,
      tone: summary.externalConflict > 0 ? 'warn' : undefined,
    },
    {
      key: 'missingOnDisk',
      label: t.summary.missingOnDisk,
      count: summary.missingOnDisk,
      tone: summary.missingOnDisk > 0 ? 'danger' : undefined,
    },
    {
      key: 'unreadable',
      label: t.summary.unreadable,
      count: summary.unreadable,
      tone: summary.unreadable > 0 ? 'warn' : undefined,
    },
    {
      key: 'unownedMatches',
      label: t.summary.unownedMatches,
      count: summary.unownedMatches,
    },
  ];

  const notableDetails =
    lastSyncSummary?.details.filter(
      (d) => d.outcome !== 'applied' && d.outcome !== 'alreadyUpToDate',
    ) ?? [];
  const summarySeverity =
    lastSyncSummary && (lastSyncSummary.failed > 0 || lastSyncSummary.state === 'failed')
      ? 'danger'
      : lastSyncSummary &&
          (lastSyncSummary.skippedConflict > 0 ||
            lastSyncSummary.skippedMissing > 0 ||
            lastSyncSummary.skippedUnowned > 0 ||
            lastSyncSummary.skippedOriginalSource > 0 ||
            lastSyncSummary.state === 'canceled')
        ? 'warn'
        : 'ok';

  return (
    <>
      {syncApplying && syncPaused && (
        <div className={styles.pausedBanner} role="status" aria-live="polite">
          <div className={styles.pausedHead}>
            <div className={styles.alertBody}>
              <span className={styles.alertTitle}>
                {syncJobProgress?.message ?? t.resyncPaused}
              </span>
              <span className={styles.alertDetail}>{t.resyncPausedHint}</span>
            </div>
            <div className={styles.pausedActions}>
              <Button size="sm" variant="primary" onClick={onResumeSync}>
                {t.resyncResume}
              </Button>
              <Button size="sm" onClick={onCancelSync}>
                {t.resyncCancel}
              </Button>
            </div>
          </div>
        </div>
      )}

      {syncApplying && !syncPaused && (
        <div className={styles.progressBanner} role="status" aria-live="polite">
          <div className={styles.progressHead}>
            <span className={styles.progressText}>
              {syncJobProgress?.message ?? t.resyncRunning}
            </span>
            {syncJobProgress?.progress !== null && syncJobProgress !== null && (
              <span className={styles.progressPct}>
                {Math.round(Math.max(0, Math.min(1, syncJobProgress.progress)) * 100)}%
              </span>
            )}
          </div>
          {syncJobProgress?.progress !== null && syncJobProgress !== null && (
            <div className={styles.progressTrack} aria-hidden="true">
              <div
                className={styles.progressFill}
                style={{
                  width: `${Math.round(Math.max(0, Math.min(1, syncJobProgress.progress)) * 100)}%`,
                }}
              />
            </div>
          )}
        </div>
      )}

      {lastSyncSummary !== null && !syncApplying && (
        <div className={styles.resultBanner} data-severity={summarySeverity} role="status">
          <div className={styles.resultHead}>
            <div className={styles.alertBody}>
              <span className={styles.alertTitle}>{t.resyncResultHeading}</span>
              <span className={styles.resultSummary}>
                {formatSyncSummaryBreakdown(lastSyncSummary)}
              </span>
              {lastSyncSummary.message && lastSyncSummary.state === 'failed' && (
                <span className={styles.alertDetail}>{lastSyncSummary.message}</span>
              )}
            </div>
            <Button size="sm" onClick={onDismissSummary}>
              {t.dismissSummary}
            </Button>
          </div>
          {notableDetails.length > 0 && (
            <ul className={styles.resultDetailList}>
              {notableDetails.map((d) => (
                <li key={d.relPath} className={styles.resultDetailRow}>
                  <span className={styles.ownerBadge}>
                    {t.outcomeLabels[d.outcome] ?? d.outcome}
                  </span>
                  <span className={styles.relPath}>{d.relPath}</span>
                  {d.reason && <span className={styles.alertDetail}>{d.reason}</span>}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}

      {status.rootMissing && (
        <div className={styles.alert} data-severity="danger" role="alert">
          <span className={styles.alertIcon} aria-hidden="true">
            <WarningIcon size={16} strokeWidth={2} />
          </span>
          <div className={styles.alertBody}>
            <span className={styles.alertTitle}>{t.rootMissing}</span>
          </div>
        </div>
      )}

      <div className={styles.pills}>
        {pills.map((pill) => (
          <span key={pill.key} className={styles.pill} data-tone={pill.tone}>
            <span>{pill.label}</span>
            <span className={styles.pillCount}>{formatCount(pill.count)}</span>
          </span>
        ))}
      </div>

      <section className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3 className={styles.sectionTitle}>{t.linksHeading}</h3>
        </div>
        {status.links.length === 0 ? (
          <div className={styles.empty}>{t.linksEmpty}</div>
        ) : (
          <VirtualRowList
            items={status.links}
            estimateSize={VIRTUAL_LINK_ESTIMATE}
            getItemKey={(link) => link.id}
            ariaLabel={t.linksHeading}
            resetKey={status.projectId}
            renderItem={(link) => (
              <OwnedLinkRow
                link={link}
                projectRoot={status.projectRoot}
                rootMissing={status.rootMissing}
                mutationBusy={mutationBusy}
                onResync={() => onResyncOne(link)}
                onRequestOverwrite={() => onRequestOverwrite(link)}
                onUnlink={() => onUnlink(link.relPath)}
              />
            )}
          />
        )}
      </section>

      <section className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3 className={styles.sectionTitle}>{t.unownedHeading}</h3>
        </div>
        <p className={styles.sectionHint}>{t.unownedHint}</p>
        {status.unownedMatches.length === 0 ? (
          <div className={styles.empty}>{t.unownedEmpty}</div>
        ) : (
          <VirtualRowList
            items={status.unownedMatches}
            estimateSize={VIRTUAL_COMPACT_ESTIMATE}
            getItemKey={(match) => match.relPath}
            ariaLabel={t.unownedHeading}
            resetKey={status.projectId}
            renderItem={(match) => (
              <div className={styles.row}>
                <div className={styles.rowMain}>
                  {match.isImportSource && (
                    <div className={styles.rowTop}>
                      <span className={styles.importSourceBadge}>{t.importSourceBadge}</span>
                    </div>
                  )}
                  <span className={styles.relPath}>{match.relPath}</span>
                  <div className={styles.rowMeta}>
                    <span>{match.itemTitle}</span>
                    <span>{t.matchedKinds[match.matched] ?? match.matched}</span>
                    <span>{formatBytes(match.sizeBytes)}</span>
                  </div>
                  {match.isImportSource && (
                    <span className={styles.rowNote}>{t.importSourceProtectedHint}</span>
                  )}
                </div>
                <div className={styles.rowActions}>
                  <Button
                    size="sm"
                    disabled={status.rootMissing || !status.projectRoot}
                    onClick={() => revealProjectFile(status.projectRoot, match.relPath)}
                  >
                    {t.reveal}
                  </Button>
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={status.rootMissing || mutationBusy || match.isImportSource}
                    title={match.isImportSource ? t.importSourceProtectedHint : undefined}
                    onClick={() => onAdopt(match)}
                  >
                    {t.adopt}
                  </Button>
                </div>
              </div>
            )}
          />
        )}
      </section>

      <p className={styles.footerNote}>{t.safetyFooter}</p>
    </>
  );
}

function OwnedLinkRow({
  link,
  projectRoot,
  rootMissing,
  mutationBusy,
  onResync,
  onRequestOverwrite,
  onUnlink,
}: {
  link: ProjectSyncLinkStatusDto;
  projectRoot: string;
  rootMissing: boolean;
  mutationBusy: boolean;
  onResync: () => void;
  onRequestOverwrite: () => void;
  onUnlink: () => void;
}) {
  const canReveal = Boolean(projectRoot) && !rootMissing && link.state !== 'missingOnDisk';
  const isOutdated = link.state === 'outdatedCopy' || link.state === 'outdatedConvert';
  const isConflictOrMissing = link.state === 'externalConflict' || link.state === 'missingOnDisk';
  const syncDisabled =
    rootMissing ||
    mutationBusy ||
    link.itemTrashed ||
    (link.state !== 'missingOnDisk' && link.diskHash === null);

  return (
    <div className={styles.row}>
      <div className={styles.rowMain}>
        <div className={styles.rowTop}>
          <span className={styles.badge} data-state={link.state}>
            {stateLabel(link.state)}
          </span>
          <span className={styles.ownerBadge}>{t.ownership[link.ownership]}</span>
          {link.itemTrashed && <span className={styles.ownerBadge}>{t.itemTrashed}</span>}
        </div>
        <span className={styles.relPath}>{link.relPath}</span>
        <div className={styles.rowMeta}>
          <span>{link.itemTitle}</span>
        </div>
        {link.state === 'externalConflict' && link.sourceChanged && (
          <span className={styles.rowNote}>{t.sourceAlsoChanged}</span>
        )}
        {link.state === 'missingOnDisk' && link.missingSince !== null && (
          <span className={styles.rowNote}>{t.missingSince(dateTimeLabel(link.missingSince))}</span>
        )}
      </div>
      <div className={styles.rowActions}>
        {isOutdated && (
          <Button
            size="sm"
            variant="primary"
            disabled={syncDisabled}
            title={link.itemTrashed ? t.trashedCannotSync : undefined}
            onClick={onResync}
          >
            {t.resync}
          </Button>
        )}
        {isConflictOrMissing && (
          <Button
            size="sm"
            disabled={syncDisabled}
            title={link.itemTrashed ? t.trashedCannotSync : undefined}
            onClick={onRequestOverwrite}
          >
            {link.state === 'missingOnDisk' ? t.recreateResync : t.overwriteResync}
          </Button>
        )}
        <Button
          size="sm"
          disabled={!canReveal}
          onClick={() => revealProjectFile(projectRoot, link.relPath)}
        >
          {t.reveal}
        </Button>
        <Button size="sm" disabled={mutationBusy} onClick={onUnlink}>
          {t.unlink}
        </Button>
      </div>
    </div>
  );
}

function UnusedScanTab({
  report,
  loading,
  error,
  projectRoot,
}: {
  report: ProjectUnusedReportDto | null;
  loading: boolean;
  error: string | null;
  projectRoot: string;
}) {
  const u = t.unused;

  if (error) {
    return (
      <div className={styles.alert} data-severity="danger" role="alert">
        <span className={styles.alertIcon} aria-hidden="true">
          <WarningIcon size={16} strokeWidth={2} />
        </span>
        <div className={styles.alertBody}>
          <span className={styles.alertTitle}>{jaA.common.failed(error)}</span>
        </div>
      </div>
    );
  }

  if (loading && !report) {
    return <p className={styles.metaText}>{u.scanning}</p>;
  }

  if (!report) {
    return <div className={styles.empty}>{u.idleHint}</div>;
  }

  const root = report.projectRoot || projectRoot;

  if (report.status === 'abortedBinarySerialization') {
    return (
      <div className={styles.alert} data-severity="danger" role="alert">
        <span className={styles.alertIcon} aria-hidden="true">
          <WarningIcon size={16} strokeWidth={2} />
        </span>
        <div className={styles.alertBody}>
          <span className={styles.alertTitle}>{u.abortedBinaryTitle}</span>
          {report.serializationMode !== null && (
            <span className={styles.alertDetail}>
              {u.abortedBinaryMode(report.serializationMode)}
            </span>
          )}
          {report.statusReason && <span className={styles.alertDetail}>{report.statusReason}</span>}
        </div>
      </div>
    );
  }

  if (report.status === 'unsupportedEngine' || report.status === 'rootMissing') {
    return (
      <div className={styles.alert} role="alert">
        <span className={styles.alertIcon} aria-hidden="true">
          <WarningIcon size={16} strokeWidth={2} />
        </span>
        <div className={styles.alertBody}>
          <span className={styles.alertTitle}>
            {report.status === 'rootMissing' ? t.rootMissing : u.unsupportedEngineTitle}
          </span>
          {report.statusReason && <span className={styles.alertDetail}>{report.statusReason}</span>}
        </div>
      </div>
    );
  }

  const dynamicRootsHeading =
    report.engine === 'unity' ? u.dynamicRootsHeadingUnity : u.dynamicRootsHeadingGodot;

  return (
    <>
      <div className={styles.actionRow}>
        <span className={styles.metaText}>
          {u.coverageSummary(formatCount(report.coverage.scannedFiles))}
        </span>
      </div>

      {!report.coverage.complete && (
        <div className={styles.alert} role="alert">
          <span className={styles.alertIcon} aria-hidden="true">
            <WarningIcon size={16} strokeWidth={2} />
          </span>
          <div className={styles.alertBody}>
            <span className={styles.alertTitle}>{u.incompleteTitle}</span>
            <span className={styles.alertDetail}>
              {u.incompleteDetail(
                formatCount(report.coverage.unreadableFiles),
                formatCount(report.coverage.skippedLargeFiles),
                formatCount(report.coverage.unscannedReferences),
                report.coverage.truncated,
              )}
            </span>
          </div>
        </div>
      )}

      <section className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3 className={styles.sectionTitle}>
            {u.unreferencedHeading}（{formatCount(report.unreferencedCandidates.length)}）
          </h3>
        </div>
        <p className={styles.sectionHint}>{u.unreferencedDisclaimer}</p>
        {report.unreferencedCandidates.length === 0 ? (
          <div className={styles.empty}>{u.unreferencedEmpty}</div>
        ) : (
          <VirtualRowList
            items={report.unreferencedCandidates}
            estimateSize={VIRTUAL_COMPACT_ESTIMATE}
            getItemKey={(cand) => cand.relPath}
            ariaLabel={u.unreferencedHeading}
            resetKey={report}
            renderItem={(cand) => (
              <div className={styles.row}>
                <div className={styles.rowMain}>
                  <span className={styles.relPath}>{cand.relPath}</span>
                  <div className={styles.rowMeta}>
                    <span>{cand.itemTitle ?? u.unlinkedItem}</span>
                    <span>{formatBytes(cand.sizeBytes)}</span>
                  </div>
                </div>
                <div className={styles.rowActions}>
                  <Button
                    size="sm"
                    disabled={!root}
                    onClick={() => revealProjectFile(root, cand.relPath)}
                  >
                    {t.reveal}
                  </Button>
                </div>
              </div>
            )}
          />
        )}
      </section>

      {report.unresolvedAssets.length > 0 && (
        <section className={styles.section}>
          <div className={styles.sectionHeader}>
            <h3 className={styles.sectionTitle}>
              {u.unresolvedHeading}（{formatCount(report.unresolvedAssets.length)}）
            </h3>
          </div>
          <p className={styles.sectionHint}>{u.unresolvedHint}</p>
          <VirtualRowList
            items={report.unresolvedAssets}
            estimateSize={VIRTUAL_LINK_ESTIMATE}
            getItemKey={(asset) => asset.relPath}
            ariaLabel={u.unresolvedHeading}
            resetKey={report}
            renderItem={(asset) => (
              <div className={styles.row}>
                <div className={styles.rowMain}>
                  <div className={styles.rowTop}>
                    <span className={styles.ownerBadge}>
                      {u.unresolvedReasons[asset.reason] ?? asset.reason}
                    </span>
                  </div>
                  <span className={styles.relPath}>{asset.relPath}</span>
                  <div className={styles.rowMeta}>
                    <span>{asset.itemTitle ?? u.unlinkedItem}</span>
                    <span>{formatBytes(asset.sizeBytes)}</span>
                  </div>
                </div>
                <div className={styles.rowActions}>
                  <Button
                    size="sm"
                    disabled={!root}
                    onClick={() => revealProjectFile(root, asset.relPath)}
                  >
                    {t.reveal}
                  </Button>
                </div>
              </div>
            )}
          />
        </section>
      )}

      <section className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3 className={styles.sectionTitle}>
            {dynamicRootsHeading}（{formatCount(report.dynamicRoots.length)}）
          </h3>
        </div>
        {report.dynamicRoots.length === 0 ? (
          <div className={styles.empty}>{u.dynamicRootsEmpty}</div>
        ) : (
          <VirtualRowList
            items={report.dynamicRoots}
            estimateSize={VIRTUAL_LINK_ESTIMATE}
            getItemKey={(asset) => asset.relPath}
            ariaLabel={dynamicRootsHeading}
            resetKey={report}
            renderItem={(asset) => (
              <div className={styles.row}>
                <div className={styles.rowMain}>
                  <div className={styles.rowTop}>
                    <span className={styles.ownerBadge}>{asset.reason}</span>
                  </div>
                  <span className={styles.relPath}>{asset.relPath}</span>
                  <div className={styles.rowMeta}>
                    <span>{asset.itemTitle ?? u.unlinkedItem}</span>
                    <span>{formatBytes(asset.sizeBytes)}</span>
                  </div>
                </div>
                <div className={styles.rowActions}>
                  <Button
                    size="sm"
                    disabled={!root}
                    onClick={() => revealProjectFile(root, asset.relPath)}
                  >
                    {t.reveal}
                  </Button>
                </div>
              </div>
            )}
          />
        )}
      </section>

      <section className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3 className={styles.sectionTitle}>
            {u.dynamicWarningsHeading}（{formatCount(report.dynamicLoadWarnings.length)}）
          </h3>
        </div>
        {report.dynamicLoadWarningsTruncated && (
          <p className={styles.sectionHint}>{u.dynamicWarningsTruncated}</p>
        )}
        {report.dynamicLoadWarnings.length === 0 ? (
          <div className={styles.empty}>{u.dynamicWarningsEmpty}</div>
        ) : (
          <VirtualRowList
            items={report.dynamicLoadWarnings}
            estimateSize={VIRTUAL_WARNING_ESTIMATE}
            getItemKey={(warn, idx) => `${warn.relPath}:${warn.line}:${idx}`}
            ariaLabel={u.dynamicWarningsHeading}
            resetKey={report}
            renderItem={(warn) => (
              <div className={styles.row}>
                <div className={styles.rowMain}>
                  <div className={styles.rowTop}>
                    <span className={styles.ownerBadge}>{warn.kind}</span>
                    <span className={styles.relPath}>
                      {warn.relPath}:{warn.line}
                    </span>
                  </div>
                  <code className={styles.snippet}>{warn.snippet}</code>
                </div>
              </div>
            )}
          />
        )}
      </section>
    </>
  );
}
