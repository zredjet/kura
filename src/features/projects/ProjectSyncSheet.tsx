import { useVirtualizer } from '@tanstack/react-virtual';
import { type ReactNode, useEffect, useId, useRef } from 'react';

import { Button } from '../../components/Button/Button';
import { Dialog } from '../../components/Dialog/Dialog';
import { askConfirm } from '../../components/Overlay/overlayStore';
import { Segmented } from '../../components/Segmented/Segmented';
import { WarningIcon } from '../../components/icons/WarningIcon';
import { ja } from '../../i18n/ja';
import { revealPath } from '../../ipc/library';
import type {
  ProjectSyncLinkStatusDto,
  ProjectSyncStatusDto,
  ProjectUnownedMatchDto,
  ProjectUnusedReportDto,
  SyncDriftStateDto,
} from '../../ipc/projects';
import { dateTimeLabel } from '../../lib/dates';
import { formatBytes, formatCount } from '../../lib/format';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import styles from './ProjectSyncSheet.module.css';
import { useProjectStore } from './projectStore';
import {
  closeProjectSyncSheet,
  type ProjectSyncTab,
  useProjectSyncStore,
} from './projectSyncStore';

const t = ja.projectSync;

const VIRTUAL_ROW_GAP = 8;
const VIRTUAL_MAX_HEIGHT = 320;
const VIRTUAL_LINK_ESTIMATE = 84;
const VIRTUAL_COMPACT_ESTIMATE = 64;
const VIRTUAL_WARNING_ESTIMATE = 78;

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
    notify(ja.common.failed(error instanceof Error ? error.message : String(error)));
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
 * プロジェクトの同期状況・未使用素材シート（M31a。読み取り専用）。
 * 同期リンクのドリフト確認・明示採用／リンク解除（DB のみ）と、オンデマンド未使用素材スキャンを提供する。
 */
export function ProjectSyncSheet() {
  const projectId = useProjectSyncStore((s) => s.projectId);
  if (projectId === null) return null;
  return <SheetContent key={projectId} projectId={projectId} />;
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
  const unusedReport = useProjectSyncStore((s) => s.unusedReport);
  const unusedLoading = useProjectSyncStore((s) => s.unusedLoading);
  const unusedError = useProjectSyncStore((s) => s.unusedError);
  const busyPath = useProjectSyncStore((s) => s.busyPath);
  const refreshSyncStatus = useProjectSyncStore((s) => s.refreshSyncStatus);
  const adopt = useProjectSyncStore((s) => s.adopt);
  const unlink = useProjectSyncStore((s) => s.unlink);
  const runUnusedScan = useProjectSyncStore((s) => s.runUnusedScan);

  const projectName = project?.name ?? ja.library.projectTitle;
  const projectRoot = syncStatus?.projectRoot ?? project?.root ?? '';
  const mutationBusy = busyPath !== null;

  useEffect(() => {
    if (bodyRef.current) {
      bodyRef.current.scrollTop = 0;
    }
  }, [tab]);

  const tabOptions: readonly { value: ProjectSyncTab; label: string }[] = [
    { value: 'sync', label: t.tabSync },
    { value: 'unused', label: t.tabUnused },
  ];

  const handleAdopt = async (item: ProjectUnownedMatchDto) => {
    if (useProjectSyncStore.getState().busyPath !== null) return;
    // 確認ダイアログ表示中のプロジェクト切替・ライブラリ切替を検知できるよう事前に控えを取る
    const startProjectId = useProjectSyncStore.getState().projectId;
    const startLib = useLibraryStore.getState();
    const startSessionSeq = startLib.sessionSeq;
    const startSessionId = startLib.info?.sessionId ?? null;
    const ok = await askConfirm({
      title: t.adoptConfirmTitle,
      message: t.adoptConfirmMessage(item.relPath, item.itemTitle),
      confirm: t.adoptConfirmButton,
    });
    if (!ok) return;
    const currentProjectId = useProjectSyncStore.getState().projectId;
    const currentLib = useLibraryStore.getState();
    if (
      currentProjectId !== startProjectId ||
      currentLib.sessionSeq !== startSessionSeq ||
      (currentLib.info?.sessionId ?? null) !== startSessionId
    ) {
      return;
    }
    await adopt(item.relPath, item.itemId);
  };

  return (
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
            <Button
              size="sm"
              disabled={syncLoading || mutationBusy}
              onClick={() => void refreshSyncStatus()}
            >
              {syncLoading ? t.refreshing : t.refresh}
            </Button>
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

      <div ref={bodyRef} className={styles.body}>
        {tab === 'sync' ? (
          <SyncStatusTab
            status={syncStatus}
            loading={syncLoading}
            error={syncError}
            mutationBusy={mutationBusy}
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
  );
}

function SyncStatusTab({
  status,
  loading,
  error,
  mutationBusy,
  onAdopt,
  onUnlink,
}: {
  status: ProjectSyncStatusDto | null;
  loading: boolean;
  error: string | null;
  mutationBusy: boolean;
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
          <span className={styles.alertTitle}>{ja.common.failed(error)}</span>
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

  return (
    <>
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
                  <span className={styles.relPath}>{match.relPath}</span>
                  <div className={styles.rowMeta}>
                    <span>{match.itemTitle}</span>
                    <span>{t.matchedKinds[match.matched] ?? match.matched}</span>
                    <span>{formatBytes(match.sizeBytes)}</span>
                  </div>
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
                    disabled={status.rootMissing || mutationBusy}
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

      <p className={styles.footerNote}>{t.readOnlyFooter}</p>
    </>
  );
}

function OwnedLinkRow({
  link,
  projectRoot,
  rootMissing,
  mutationBusy,
  onUnlink,
}: {
  link: ProjectSyncLinkStatusDto;
  projectRoot: string;
  rootMissing: boolean;
  mutationBusy: boolean;
  onUnlink: () => void;
}) {
  const canReveal = Boolean(projectRoot) && !rootMissing && link.state !== 'missingOnDisk';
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
          <span className={styles.alertTitle}>{ja.common.failed(error)}</span>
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
