import { useId } from 'react';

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
import { notify } from '../../stores/noticeStore';
import styles from './ProjectSyncSheet.module.css';
import { useProjectStore } from './projectStore';
import {
  closeProjectSyncSheet,
  type ProjectSyncTab,
  useProjectSyncStore,
} from './projectSyncStore';

const t = ja.projectSync;

function joinProjectPath(root: string, relPath: string): string {
  const base = root.endsWith('/') ? root.slice(0, -1) : root;
  return `${base}/${relPath}`;
}

function revealProjectFile(root: string, relPath: string): void {
  revealPath(joinProjectPath(root, relPath)).catch((error: unknown) => {
    notify(ja.common.failed(error instanceof Error ? error.message : String(error)));
  });
}

function stateLabel(state: SyncDriftStateDto): string {
  return t.summary[state];
}

/**
 * プロジェクトの同期状況・未使用素材シート（M31a。読み取り専用）。
 * 同期リンクのドリフト確認・明示採用／リンク解除（DB のみ）と、オンデマンド未使用素材スキャンを提供する。
 */
export function ProjectSyncSheet() {
  const projectId = useProjectSyncStore((s) => s.projectId);
  if (projectId === null) return null;
  return <SheetContent projectId={projectId} />;
}

function SheetContent({ projectId }: { projectId: number }) {
  const titleId = useId();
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

  const tabOptions: readonly { value: ProjectSyncTab; label: string }[] = [
    { value: 'sync', label: t.tabSync },
    { value: 'unused', label: t.tabUnused },
  ];

  const handleAdopt = async (item: ProjectUnownedMatchDto) => {
    const ok = await askConfirm({
      title: t.adoptConfirmTitle,
      message: t.adoptConfirmMessage(item.relPath, item.itemTitle),
      confirm: t.adoptConfirmButton,
    });
    if (!ok) return;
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
            <Button size="sm" disabled={syncLoading} onClick={() => void refreshSyncStatus()}>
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

      <div className={styles.body}>
        {tab === 'sync' ? (
          <SyncStatusTab
            status={syncStatus}
            loading={syncLoading}
            error={syncError}
            busyPath={busyPath}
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
  busyPath,
  onAdopt,
  onUnlink,
}: {
  status: ProjectSyncStatusDto | null;
  loading: boolean;
  error: string | null;
  busyPath: string | null;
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
          <ul className={styles.list}>
            {status.links.map((link) => (
              <OwnedLinkRow
                key={link.id}
                link={link}
                projectRoot={status.projectRoot}
                rootMissing={status.rootMissing}
                busy={busyPath === link.relPath}
                onUnlink={() => onUnlink(link.relPath)}
              />
            ))}
          </ul>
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
          <ul className={styles.list}>
            {status.unownedMatches.map((match) => (
              <li key={match.relPath} className={styles.row}>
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
                    disabled={status.rootMissing}
                    onClick={() => revealProjectFile(status.projectRoot, match.relPath)}
                  >
                    {t.reveal}
                  </Button>
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={status.rootMissing || busyPath !== null}
                    onClick={() => onAdopt(match)}
                  >
                    {t.adopt}
                  </Button>
                </div>
              </li>
            ))}
          </ul>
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
  busy,
  onUnlink,
}: {
  link: ProjectSyncLinkStatusDto;
  projectRoot: string;
  rootMissing: boolean;
  busy: boolean;
  onUnlink: () => void;
}) {
  const canReveal = !rootMissing && link.state !== 'missingOnDisk';
  return (
    <li className={styles.row}>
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
        <Button size="sm" disabled={busy} onClick={onUnlink}>
          {t.unlink}
        </Button>
      </div>
    </li>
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
          <ul className={styles.list}>
            {report.unreferencedCandidates.map((cand) => (
              <li key={cand.relPath} className={styles.row}>
                <div className={styles.rowMain}>
                  <span className={styles.relPath}>{cand.relPath}</span>
                  <div className={styles.rowMeta}>
                    <span>{cand.itemTitle ?? u.unlinkedItem}</span>
                    <span>{formatBytes(cand.sizeBytes)}</span>
                  </div>
                </div>
                <div className={styles.rowActions}>
                  <Button size="sm" onClick={() => revealProjectFile(root, cand.relPath)}>
                    {t.reveal}
                  </Button>
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>

      <section className={styles.section}>
        <div className={styles.sectionHeader}>
          <h3 className={styles.sectionTitle}>
            {u.dynamicRootsHeading}（{formatCount(report.dynamicRoots.length)}）
          </h3>
        </div>
        {report.dynamicRoots.length === 0 ? (
          <div className={styles.empty}>{u.dynamicRootsEmpty}</div>
        ) : (
          <ul className={styles.list}>
            {report.dynamicRoots.map((asset) => (
              <li key={asset.relPath} className={styles.row}>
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
                  <Button size="sm" onClick={() => revealProjectFile(root, asset.relPath)}>
                    {t.reveal}
                  </Button>
                </div>
              </li>
            ))}
          </ul>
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
          <ul className={styles.list}>
            {report.dynamicLoadWarnings.map((warn, idx) => (
              <li key={`${warn.relPath}:${warn.line}:${idx}`} className={styles.row}>
                <div className={styles.rowMain}>
                  <div className={styles.rowTop}>
                    <span className={styles.ownerBadge}>{warn.kind}</span>
                    <span className={styles.relPath}>
                      {warn.relPath}:{warn.line}
                    </span>
                  </div>
                  <code className={styles.snippet}>{warn.snippet}</code>
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>
    </>
  );
}
