import { useVirtualizer } from '@tanstack/react-virtual';
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';

import { Button } from '../../components/Button/Button';
import { Dialog } from '../../components/Dialog/Dialog';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { MediaImage } from '../../components/MediaImage/MediaImage';
import { ja } from '../../i18n/ja';
import type { NearDupCreditDto, NearDupGroupDto, NearDupItemDto } from '../../ipc/nearDup';
import { formatBytes, formatCount } from '../../lib/format';
import { isImeKey } from '../../lib/ime';
import { isReplayed } from '../../lib/keys';
import { onAnyJob } from '../../stores/jobsStore';
import { useFontCompareStore } from '../fontCompare/fontCompareStore';
import { useTriageStore } from '../triage/triageStore';
import {
  NEAR_DUP_THRESHOLDS,
  type NearDupThreshold,
  registerNearDupPeerClosers,
  useNearDupStore,
} from './nearDupStore';
import styles from './NearDupOverlay.module.css';

const t = ja.nearDup;

const FOCUSABLE =
  'button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])';

const THRESHOLD_LABELS: Record<NearDupThreshold, string> = {
  4: t.thresholdStrict,
  6: t.thresholdStandard,
  8: t.thresholdWide,
};

// 循環依存なしで Triage / Font Compare と相互排他にする
registerNearDupPeerClosers(() => {
  useTriageStore.getState().closeTriage();
  useFontCompareStore.getState().closeCompare();
});

function collectTabStops(root: HTMLElement): {
  inside: HTMLElement[];
  noticeButtons: HTMLElement[];
  all: HTMLElement[];
} {
  const inside = Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE));
  const noticeButtons = Array.from(
    document.querySelectorAll<HTMLElement>('[data-notice] button:not(:disabled)'),
  );
  return { inside, noticeButtons, all: [...inside, ...noticeButtons] };
}

function formatCreditSummary(credit: NearDupCreditDto | null): string {
  if (!credit) {
    return t.cleanupCreditNone;
  }
  const parts = [credit.licenseName, credit.author, credit.work, credit.credit, credit.url].filter(
    (v): v is string => typeof v === 'string' && v.trim().length > 0,
  );
  return parts.length > 0 ? parts.join(' / ') : t.cleanupCreditNone;
}

function formatDims(item: NearDupItemDto): string {
  if (item.width !== null && item.height !== null && item.width > 0 && item.height > 0) {
    return `${formatCount(item.width)}×${formatCount(item.height)}`;
  }
  return t.sizeUnknown;
}

function formatSize(sizeBytes: number | null): string {
  return sizeBytes !== null ? formatBytes(sizeBytes) : t.sizeUnknown;
}

function sharesSingleUnit(group: NearDupGroupDto): boolean {
  if (group.items.length === 0) {
    return false;
  }
  const first = group.items[0]!;
  if (first.unitIds.length > 0) {
    return first.unitIds.some((uid) => group.items.every((item) => item.unitIds.includes(uid)));
  }
  return first.unitId !== null && group.items.every((item) => item.unitId === first.unitId);
}

interface CleanupDialogProps {
  group: NearDupGroupDto;
  busy: boolean;
  error: string | null;
  onCancel: () => void;
  onConfirm: (keepItemId: number, creditSourceItemId: number | null) => void;
}

function CleanupDialog({ group, busy, error, onCancel, onConfirm }: CleanupDialogProps) {
  const titleId = useId();
  const [keepItemId, setKeepItemId] = useState<number>(group.suggestedBest);
  const [creditSourceItemId, setCreditSourceItemId] = useState<number | null>(null);

  const projectLinkedTrash = useMemo(
    () => group.items.filter((item) => item.itemId !== keepItemId && item.projectLinkCount > 0),
    [group.items, keepItemId],
  );
  const unitLinkedTrash = useMemo(
    () => group.items.filter((item) => item.itemId !== keepItemId && item.unitIds.length > 0),
    [group.items, keepItemId],
  );
  const creditItems = useMemo(
    () => group.items.filter((item) => item.credit !== null),
    [group.items],
  );

  const canConfirm = !busy && (!group.hasCreditConflict || creditSourceItemId !== null);

  return (
    <Dialog
      labelledBy={titleId}
      onClose={() => {
        if (!busy) {
          onCancel();
        }
      }}
      size="md"
    >
      <h2 id={titleId} className={styles.dialogTitle}>
        {t.cleanupDialogTitle}
      </h2>
      <p className={styles.dialogHint}>{t.cleanupKeepHint}</p>

      <div className={styles.radioList} role="radiogroup" aria-label={t.cleanupKeepRadio}>
        {group.items.map((item) => {
          const isKeep = item.itemId === keepItemId;
          const radioId = `${titleId}-keep-${item.itemId}`;
          return (
            <div key={item.itemId} className={styles.radioRow}>
              <input
                id={radioId}
                type="radio"
                name="near-dup-keep"
                checked={isKeep}
                disabled={busy}
                onChange={() => setKeepItemId(item.itemId)}
              />
              <label htmlFor={radioId} className={styles.radioInfo}>
                <span className={styles.radioName}>
                  {item.title || item.originalName}
                  {item.itemId === group.suggestedBest ? ` · ${t.recommended}` : ''}
                </span>
                <span className={styles.radioMeta}>
                  {`${item.ext.toUpperCase()} · ${formatDims(item)} · ${formatSize(item.sizeBytes)}`}
                  {isKeep ? ` · ${t.cleanupKeepRadio}` : ` · ${t.cleanupTrashLabel}`}
                  {item.projectLinkCount > 0
                    ? ` · ${t.projectLinkedBadge(formatCount(item.projectLinkCount))}`
                    : ''}
                </span>
              </label>
            </div>
          );
        })}
      </div>

      {projectLinkedTrash.length > 0 && (
        <div className={styles.warningBox} role="alert">
          <p className={styles.warningTitle}>{t.cleanupProjectWarningTitle}</p>
          <p className={styles.warningBody}>
            {t.cleanupProjectWarningBody(formatCount(projectLinkedTrash.length))}
          </p>
          <ul className={styles.warningList}>
            {projectLinkedTrash.map((item) => (
              <li key={item.itemId}>
                {`${item.title || item.originalName}（${t.projectLinkedBadge(formatCount(item.projectLinkCount))}）`}
              </li>
            ))}
          </ul>
        </div>
      )}

      {unitLinkedTrash.length > 0 && (
        <div className={styles.warningBox} role="alert">
          <p className={styles.warningTitle}>{t.cleanupUnitWarningTitle}</p>
          <p className={styles.warningBody}>
            {t.cleanupUnitWarningBody(formatCount(unitLinkedTrash.length))}
          </p>
          <ul className={styles.warningList}>
            {unitLinkedTrash.map((item) => (
              <li key={item.itemId}>{item.title || item.originalName}</li>
            ))}
          </ul>
        </div>
      )}

      {group.hasCreditConflict && (
        <div className={styles.conflictBox} role="group" aria-label={t.cleanupCreditTitle}>
          <p className={styles.conflictTitle}>{t.cleanupCreditTitle}</p>
          <p className={styles.warningBody}>{t.cleanupCreditBody}</p>
          <div className={styles.radioList} role="radiogroup" aria-label={t.cleanupCreditTitle}>
            {creditItems.map((item) => {
              const radioId = `${titleId}-credit-${item.itemId}`;
              return (
                <div key={item.itemId} className={styles.radioRow}>
                  <input
                    id={radioId}
                    type="radio"
                    name="near-dup-credit"
                    checked={creditSourceItemId === item.itemId}
                    disabled={busy}
                    onChange={() => setCreditSourceItemId(item.itemId)}
                  />
                  <label htmlFor={radioId} className={styles.radioInfo}>
                    <span className={styles.radioName}>{item.title || item.originalName}</span>
                    <span className={styles.radioMeta}>{formatCreditSummary(item.credit)}</span>
                  </label>
                </div>
              );
            })}
          </div>
          {creditSourceItemId === null && (
            <p className={styles.warningBody}>{t.cleanupCreditRequired}</p>
          )}
        </div>
      )}

      {error !== null && (
        <div className={styles.dialogErrorBanner} role="alert">
          {error}
        </div>
      )}

      <div className={styles.dialogFooter}>
        <Button variant="secondary" onClick={onCancel} disabled={busy}>
          {t.cleanupCancel}
        </Button>
        <Button
          variant="primary"
          disabled={!canConfirm}
          onClick={() => onConfirm(keepItemId, group.hasCreditConflict ? creditSourceItemId : null)}
        >
          {busy ? t.cleanupBusy : t.cleanupConfirm}
        </Button>
      </div>
    </Dialog>
  );
}

/**
 * 類似画像整理オーバーレイ（M30。ADR-285）。
 * - `data-near-dup="true"` / `z-index: 17`（Theater 15 / Editor 16 の上、Dialog 20 / Notice 30 / Menu 40 の下）。
 * - `@tanstack/react-virtual` でグループ一覧を仮想化し、再オープン・フィルタ変更時はスクロールと計測をリセットする。
 */
export function NearDupOverlay() {
  const open = useNearDupStore((s) => s.open);
  const threshold = useNearDupStore((s) => s.threshold);
  const includeLowVar = useNearDupStore((s) => s.includeLowVar);
  const status = useNearDupStore((s) => s.status);
  const jobProgress = useNearDupStore((s) => s.jobProgress);
  const groups = useNearDupStore((s) => s.groups);
  const totalGroups = useNearDupStore((s) => s.totalGroups);
  const truncated = useNearDupStore((s) => s.truncated);
  const loading = useNearDupStore((s) => s.loading);
  const busyGroupKey = useNearDupStore((s) => s.busyGroupKey);
  const cleanupGroupSnapshot = useNearDupStore((s) => s.cleanupGroupSnapshot);
  const cleanupError = useNearDupStore((s) => s.cleanupError);
  const error = useNearDupStore((s) => s.error);
  const openSeq = useNearDupStore((s) => s.openSeq);

  const closeNearDup = useNearDupStore((s) => s.closeNearDup);
  const setThreshold = useNearDupStore((s) => s.setThreshold);
  const setIncludeLowVar = useNearDupStore((s) => s.setIncludeLowVar);
  const refreshStatus = useNearDupStore((s) => s.refreshStatus);
  const loadGroups = useNearDupStore((s) => s.loadGroups);
  const handlePhashJobEvent = useNearDupStore((s) => s.handlePhashJobEvent);
  const startBackfill = useNearDupStore((s) => s.startBackfill);
  const groupIntoSetUnit = useNearDupStore((s) => s.groupIntoSetUnit);
  const dismissGroup = useNearDupStore((s) => s.dismissGroup);
  const openCleanupDialog = useNearDupStore((s) => s.openCleanupDialog);
  const closeCleanupDialog = useNearDupStore((s) => s.closeCleanupDialog);
  const executeCleanup = useNearDupStore((s) => s.executeCleanup);

  const titleId = useId();
  const rootRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const openerRef = useRef<HTMLElement | null>(null);
  const wasOpenRef = useRef(false);
  const prevResetKeyRef = useRef<string | null>(null);

  const virtualizer = useVirtualizer({
    count: open ? groups.length : 0,
    enabled: open,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => 280,
    overscan: 3,
    getItemKey: (index) => groups[index]?.groupKey ?? index,
  });

  // 開いた時点のフォーカス元を記憶し、閉じたら返す
  useEffect(() => {
    if (open && !wasOpenRef.current) {
      openerRef.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      rootRef.current?.focus({ preventScroll: true });
    } else if (!open && wasOpenRef.current) {
      const opener = openerRef.current;
      openerRef.current = null;
      if (opener && opener.isConnected) {
        opener.focus();
      }
    }
    wasOpenRef.current = open;
  }, [open]);

  // アンマウント時のフォーカス復元
  useEffect(() => {
    return () => {
      if (wasOpenRef.current) {
        const opener = openerRef.current;
        openerRef.current = null;
        if (opener && opener.isConnected) {
          opener.focus();
        }
      }
    };
  }, []);

  // 再オープン・条件変更時にスクロール位置を戻し、行追加・高さ変化後も仮想計測をやり直す
  useLayoutEffect(() => {
    if (!open) {
      prevResetKeyRef.current = null;
      return;
    }
    const resetKey = `${openSeq}:${threshold}:${includeLowVar}`;
    if (prevResetKeyRef.current !== resetKey) {
      prevResetKeyRef.current = resetKey;
      if (scrollRef.current) {
        scrollRef.current.scrollTop = 0;
      }
      virtualizer.scrollToOffset(0);
    }
    virtualizer.measure();
    virtualizer.getVirtualItems();
    const root = scrollRef.current;
    if (root) {
      for (const el of root.querySelectorAll<HTMLElement>('[data-index]')) {
        virtualizer.measureElement(el);
      }
    }
  }, [open, openSeq, threshold, includeLowVar, groups, virtualizer]);

  // jobsStore の onAnyJob 経由で sessionId 隔離済みの phash 進捗を受ける（running 中は DB 全走査しない）
  useEffect(() => {
    if (!open) {
      return;
    }
    return onAnyJob((event) => {
      handlePhashJobEvent(event);
    });
  }, [open, handlePhashJobEvent]);

  // フォーカストラップ（通知 Undo 含む）＋上位オーバーレイに譲る Escape
  useEffect(() => {
    if (!open) {
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || isReplayed(e) || isImeKey(e)) {
        return;
      }
      const overlaid =
        document.querySelector(
          '[data-sheet], [role="menu"], [data-popover], [data-editor], [data-triage], [data-font-compare]',
        ) !== null;
      if (overlaid) {
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeNearDup();
        return;
      }
      if (e.key === 'Tab') {
        const root = rootRef.current;
        if (!root) {
          return;
        }
        const { inside, noticeButtons, all } = collectTabStops(root);
        const first = all[0];
        const last = all[all.length - 1];
        const lastInside = inside[inside.length - 1];
        const firstNotice = noticeButtons[0];
        if (!first || !last) {
          return;
        }
        const active = document.activeElement;
        const insideAny = active instanceof Node && all.includes(active as HTMLElement);
        if (!insideAny && !root.contains(active)) {
          e.preventDefault();
          (e.shiftKey ? last : first).focus();
        } else if (e.shiftKey && (active === first || active === root)) {
          e.preventDefault();
          last.focus();
        } else if (e.shiftKey && active === firstNotice && lastInside) {
          e.preventDefault();
          lastInside.focus();
        } else if (!e.shiftKey && active === last) {
          e.preventDefault();
          first.focus();
        } else if (!e.shiftKey && active === lastInside && firstNotice) {
          e.preventDefault();
          firstNotice.focus();
        }
      }
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [open, closeNearDup]);

  if (!open) {
    return null;
  }

  return (
    <div
      ref={rootRef}
      className={styles.overlay}
      data-near-dup="true"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      tabIndex={-1}
    >
      <header className={styles.header}>
        <div className={styles.headerLeft}>
          <h1 id={titleId} className={styles.title}>
            {t.title}
          </h1>
          {(status !== null || jobProgress !== null) && (
            <span className={styles.statusPill}>
              {status !== null
                ? `${t.statusProgress(formatCount(status.hashedCount), formatCount(status.totalEligible))}${status.staleCount > 0 ? t.statusStale(formatCount(status.staleCount)) : ''}`
                : ''}
              {status?.jobRunning || jobProgress !== null
                ? `${status !== null ? ' · ' : ''}${jobProgress?.message ? `${t.statusRunning} ${jobProgress.message}` : t.statusRunning}`
                : ''}
            </span>
          )}
        </div>
        <div className={styles.headerRight}>
          <Button
            variant="primary"
            disabled={status?.jobRunning === true || busyGroupKey !== null}
            onClick={() => void startBackfill()}
          >
            {t.startBackfill}
          </Button>
          <Button
            variant="secondary"
            disabled={busyGroupKey !== null}
            onClick={() => {
              void refreshStatus();
              void loadGroups();
            }}
          >
            {t.reload}
          </Button>
          <button
            type="button"
            className={styles.closeBtn}
            aria-label={t.close}
            onClick={closeNearDup}
          >
            <CloseIcon size={16} strokeWidth={1.8} />
          </button>
        </div>
      </header>

      <div className={styles.controls}>
        <div className={styles.controlGroup}>
          <span className={styles.controlLabel}>{t.thresholdLabel}</span>
          <div className={styles.segmented} role="group" aria-label={t.thresholdLabel}>
            {NEAR_DUP_THRESHOLDS.map((value) => (
              <button
                key={value}
                type="button"
                className={
                  threshold === value
                    ? `${styles.segmentBtn} ${styles.segmentBtnActive}`
                    : styles.segmentBtn
                }
                aria-pressed={threshold === value}
                disabled={busyGroupKey !== null}
                onClick={() => void setThreshold(value)}
              >
                {THRESHOLD_LABELS[value]}
              </button>
            ))}
          </div>
        </div>
        <label className={styles.checkboxLabel}>
          <input
            type="checkbox"
            checked={includeLowVar}
            disabled={busyGroupKey !== null}
            onChange={(e) => void setIncludeLowVar(e.target.checked)}
          />
          {t.includeLowVar}
        </label>
      </div>

      {truncated && (
        <div className={styles.truncatedBanner}>
          {t.truncatedNotice(formatCount(groups.length), formatCount(totalGroups))}
        </div>
      )}

      {error !== null && (
        <div className={styles.errorBanner} role="alert">
          {error}
        </div>
      )}

      <div ref={scrollRef} className={styles.scrollArea}>
        {loading && groups.length === 0 ? (
          <div className={styles.centerState}>
            <p className={styles.emptyTitle}>{t.loading}</p>
          </div>
        ) : groups.length === 0 ? (
          <div className={styles.centerState}>
            <p className={styles.emptyTitle}>{t.empty}</p>
            <p className={styles.emptyHint}>{t.emptyHint}</p>
          </div>
        ) : (
          <div className={styles.virtualList} style={{ height: `${virtualizer.getTotalSize()}px` }}>
            {virtualizer.getVirtualItems().map((vRow) => {
              const group = groups[vRow.index];
              if (!group) {
                return null;
              }
              return (
                <div
                  key={group.groupKey}
                  data-index={vRow.index}
                  ref={virtualizer.measureElement}
                  className={styles.virtualRow}
                  style={{ transform: `translateY(${vRow.start}px)` }}
                >
                  <section className={styles.groupCard} aria-label={group.groupKey}>
                    <div className={styles.groupHeader}>
                      <div className={styles.groupBadges}>
                        <span
                          className={
                            group.exactDuplicate
                              ? `${styles.badge} ${styles.badgeExact}`
                              : styles.badge
                          }
                        >
                          {group.exactDuplicate
                            ? t.exactDuplicate
                            : t.distanceBadge(formatCount(group.distance))}
                        </span>
                        {group.truncatedBlobs && (
                          <span className={`${styles.badge} ${styles.badgeWarn}`}>
                            {t.truncatedBlobsBadge(
                              formatCount(group.blobIds.length),
                              formatCount(group.totalBlobCount),
                            )}
                          </span>
                        )}
                        {group.hasCreditConflict && (
                          <span className={`${styles.badge} ${styles.badgeConflict}`}>
                            {t.creditConflictBadge}
                          </span>
                        )}
                      </div>
                      <div className={styles.groupActions}>
                        <Button
                          variant="primary"
                          disabled={busyGroupKey !== null || sharesSingleUnit(group)}
                          onClick={() => void groupIntoSetUnit(group.groupKey)}
                        >
                          {t.actionGroupUnit}
                        </Button>
                        <Button
                          variant="secondary"
                          disabled={busyGroupKey !== null}
                          onClick={() => openCleanupDialog(group.groupKey)}
                        >
                          {t.actionCleanup}
                        </Button>
                        <Button
                          variant="secondary"
                          disabled={
                            busyGroupKey !== null ||
                            group.blobIds.length < 2 ||
                            group.truncatedBlobs
                          }
                          onClick={() => void dismissGroup(group.groupKey)}
                        >
                          {t.actionDismiss}
                        </Button>
                      </div>
                    </div>

                    <div className={styles.itemsGrid}>
                      {group.items.map((item) => {
                        const isBest = item.itemId === group.suggestedBest;
                        return (
                          <article
                            key={item.itemId}
                            className={
                              isBest ? `${styles.itemCard} ${styles.itemCardBest}` : styles.itemCard
                            }
                          >
                            <div className={styles.thumbWrap}>
                              <MediaImage
                                source={{
                                  hash: item.hash,
                                  kind: 'image',
                                  thumbState: item.thumbState,
                                  thumbRev: item.thumbRev,
                                  alpha: item.alpha,
                                  pixelArt: item.pixelArt,
                                }}
                                size="s"
                                fit="contain"
                                className={styles.thumbImg}
                                loading="lazy"
                                fallback={<span>{item.ext.toUpperCase()}</span>}
                              />
                            </div>
                            <div className={styles.itemTitle}>
                              {item.title || item.originalName}
                            </div>
                            <div className={styles.itemMeta}>
                              {`${item.ext.toUpperCase()} · ${formatDims(item)} · ${formatSize(item.sizeBytes)} · ★${item.rating}`}
                            </div>
                            <div className={styles.itemBadges}>
                              {isBest && (
                                <span className={`${styles.badge} ${styles.badgeExact}`}>
                                  {t.recommended}
                                </span>
                              )}
                              {item.unitId !== null && (
                                <span className={styles.badge}>{t.inUnit}</span>
                              )}
                              {item.projectLinkCount > 0 && (
                                <span className={`${styles.badge} ${styles.badgeWarn}`}>
                                  {t.projectLinkedBadge(formatCount(item.projectLinkCount))}
                                </span>
                              )}
                              {item.credit !== null && (
                                <span className={styles.badge}>{t.creditPresent}</span>
                              )}
                            </div>
                          </article>
                        );
                      })}
                    </div>
                  </section>
                </div>
              );
            })}
          </div>
        )}
      </div>

      {cleanupGroupSnapshot && (
        <CleanupDialog
          key={`${cleanupGroupSnapshot.groupKey}-${openSeq}`}
          group={cleanupGroupSnapshot}
          busy={busyGroupKey === cleanupGroupSnapshot.groupKey}
          error={cleanupError}
          onCancel={closeCleanupDialog}
          onConfirm={(keepItemId, creditSourceItemId) => {
            void executeCleanup(cleanupGroupSnapshot.groupKey, keepItemId, creditSourceItemId);
          }}
        />
      )}
    </div>
  );
}
