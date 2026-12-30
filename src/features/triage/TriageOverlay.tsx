import { useEffect, useId, useRef } from 'react';

import { Button } from '../../components/Button/Button';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { FolderIcon } from '../../components/icons/FolderIcon';
import { StarIcon } from '../../components/icons/StarIcon';
import { TagIcon } from '../../components/icons/TagIcon';
import { TrashIcon } from '../../components/icons/TrashIcon';
import { RatingInput } from '../../components/RatingInput/RatingInput';
import { ja } from '../../i18n/ja';
import { formatCount } from '../../lib/format';
import { canEdit } from '../editor/editorKinds';
import { itemMeta } from '../library/describeItem';
import { TagChips } from '../tags/TagChips';
import { handleTriageKey } from './triageKeys';
import { TriageMedia } from './TriageMedia';
import styles from './TriageOverlay.module.css';
import { TriageFolderPopover, TriageTagPopover } from './TriagePopovers';
import { TRIAGE_PRESETS, useTriageStore } from './triageStore';

const t = ja.triage;

/**
 * 未整理アイテムを 1 件ずつキーボード中心で仕分ける全画面オーバーレイ（M28-1）。
 * - 開始時にスナップショットした `queue` を固定し、裏の一覧再読込で並べ替えない。
 * - `data-triage="true"` により裏のライブラリキー（`useLibraryKeys`）を完全に遮断する。
 * - ADR-117 に従い、⌘Z の複数手履歴は持たず、直前 1 操作のトースト「元に戻す」と `←` 戻りだけを持つ。
 */
export function TriageOverlay() {
  const open = useTriageStore((s) => s.open);
  const preset = useTriageStore((s) => s.preset);
  const phase = useTriageStore((s) => s.phase);
  const error = useTriageStore((s) => s.error);
  const queue = useTriageStore((s) => s.queue);
  const total = useTriageStore((s) => s.total);
  const truncated = useTriageStore((s) => s.truncated);
  const index = useTriageStore((s) => s.index);
  const reviewedIds = useTriageStore((s) => s.reviewedIds);
  const skippedIds = useTriageStore((s) => s.skippedIds);
  const trashedIds = useTriageStore((s) => s.trashedIds);
  const detail = useTriageStore((s) => s.detail);
  const detailStatus = useTriageStore((s) => s.detailStatus);
  const popover = useTriageStore((s) => s.popover);
  const busy = useTriageStore((s) => s.busy);
  const autoAdvanceOnRate = useTriageStore((s) => s.autoAdvanceOnRate);

  const switchPreset = useTriageStore((s) => s.switchPreset);
  const closeTriage = useTriageStore((s) => s.closeTriage);
  const setPopover = useTriageStore((s) => s.setPopover);
  const toggleAutoAdvance = useTriageStore((s) => s.toggleAutoAdvance);
  const retrySkipped = useTriageStore((s) => s.retrySkipped);
  const skipAndNext = useTriageStore((s) => s.skipAndNext);
  const stepBack = useTriageStore((s) => s.stepBack);
  const rateItem = useTriageStore((s) => s.rateItem);
  const toggleFavorite = useTriageStore((s) => s.toggleFavorite);
  const addTag = useTriageStore((s) => s.addTag);
  const removeTag = useTriageStore((s) => s.removeTag);
  const toggleFolder = useTriageStore((s) => s.toggleFolder);
  const createAndAssignFolder = useTriageStore((s) => s.createAndAssignFolder);
  const trashCurrent = useTriageStore((s) => s.trashCurrent);
  const openCurrentInEditor = useTriageStore((s) => s.openCurrentInEditor);

  const titleId = useId();
  const rootRef = useRef<HTMLDivElement>(null);
  const prevPopoverRef = useRef(popover);

  useEffect(() => {
    if (!open) {
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (handleTriageKey(e)) {
        e.preventDefault();
        e.stopPropagation();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [open]);

  // 開いたとき・ポップオーバーを閉じたときにルートへフォーカスを戻し、キー操作を継続できるようにする
  useEffect(() => {
    if (
      open &&
      (prevPopoverRef.current !== 'none' || !document.activeElement?.closest('[data-triage]'))
    ) {
      rootRef.current?.focus({ preventScroll: true });
    }
    prevPopoverRef.current = popover;
  }, [open, popover]);

  if (!open) {
    return null;
  }

  const isFavorite =
    detail?.tags.some((tag) => tag.namespace === '' && tag.name === t.favoriteTag) ?? false;
  const editable = Boolean(detail && detail.trashedAt === null && canEdit(detail.item));
  const positionText =
    queue.length > 0 && phase === 'ready'
      ? truncated
        ? t.positionTruncated(formatCount(index + 1), formatCount(queue.length), formatCount(total))
        : t.position(formatCount(index + 1), formatCount(queue.length))
      : '';
  const hasActivity = reviewedIds.length > 0 || skippedIds.length > 0 || trashedIds.length > 0;

  return (
    <div
      ref={rootRef}
      className={styles.overlay}
      data-triage="true"
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      tabIndex={-1}
    >
      <header className={styles.header}>
        <h2 id={titleId} className={styles.title}>
          {t.label}
        </h2>
        <div className={styles.presets} role="group" aria-label={t.presetsLabel}>
          {TRIAGE_PRESETS.map((p) => (
            <button
              key={p}
              type="button"
              className={styles.presetButton}
              aria-pressed={preset === p}
              disabled={busy}
              onClick={() => void switchPreset(p)}
            >
              {t.presets[p]}
            </button>
          ))}
        </div>
        <span className={styles.position}>{positionText}</span>
        <label className={styles.autoAdvance}>
          <input type="checkbox" checked={autoAdvanceOnRate} onChange={() => toggleAutoAdvance()} />
          <span>{t.autoAdvance}</span>
        </label>
        <button
          type="button"
          className={styles.closeButton}
          aria-label={t.close}
          title={`${t.close}（Esc）`}
          onClick={closeTriage}
        >
          <CloseIcon size={16} strokeWidth={2.2} />
        </button>
      </header>

      <div className={styles.body}>
        {phase === 'loading' && (
          <div className={styles.card}>
            <p className={styles.cardHint}>{t.loading}</p>
          </div>
        )}

        {phase === 'error' && (
          <div className={styles.card}>
            <h3 className={styles.cardTitle}>{t.errorTitle}</h3>
            {error && <p className={styles.cardHint}>{error}</p>}
            <div className={styles.cardActions}>
              <Button size="sm" onClick={closeTriage}>
                {t.close}
              </Button>
            </div>
          </div>
        )}

        {phase === 'done' && queue.length === 0 && (
          <div className={styles.card}>
            <h3 className={styles.cardTitle}>{t.emptyTitle}</h3>
            <p className={styles.cardHint}>{t.emptyHint}</p>
            <div className={styles.cardActions}>
              <Button size="sm" onClick={closeTriage}>
                {t.close}
              </Button>
            </div>
          </div>
        )}

        {phase === 'done' && queue.length > 0 && (
          <div className={styles.card}>
            <h3 className={styles.cardTitle}>{t.doneTitle}</h3>
            <p className={styles.cardHint}>{t.doneSubtitle(formatCount(queue.length))}</p>
            <dl className={styles.summary}>
              <div className={styles.summaryCell}>
                <dt>{t.summaryReviewed}</dt>
                <dd>{formatCount(reviewedIds.length)}</dd>
              </div>
              <div className={styles.summaryCell}>
                <dt>{t.summarySkipped}</dt>
                <dd>{formatCount(skippedIds.length)}</dd>
              </div>
              <div className={styles.summaryCell}>
                <dt>{t.summaryTrashed}</dt>
                <dd>{formatCount(trashedIds.length)}</dd>
              </div>
            </dl>
            <div className={styles.cardActions}>
              {skippedIds.length > 0 && (
                <Button variant="primary" size="sm" onClick={() => void retrySkipped()}>
                  {t.retrySkipped(formatCount(skippedIds.length))}
                </Button>
              )}
              {!hasActivity && (
                <Button size="sm" onClick={() => void stepBack()}>
                  {t.prev}
                </Button>
              )}
              <Button size="sm" onClick={closeTriage}>
                {t.close}
              </Button>
            </div>
          </div>
        )}

        {phase === 'ready' && (
          <>
            <div className={styles.stage}>
              {detailStatus === 'loading' && <p className={styles.cardHint}>{t.loading}</p>}
              {detailStatus === 'missing' && (
                <div className={styles.card}>
                  <h3 className={styles.cardTitle}>{t.missingTitle}</h3>
                  <p className={styles.cardHint}>{t.missingHint}</p>
                  <div className={styles.cardActions}>
                    <Button variant="primary" size="sm" onClick={() => void skipAndNext()}>
                      {t.skipToNext}
                    </Button>
                  </div>
                </div>
              )}
              {detailStatus === 'error' && (
                <div className={styles.card}>
                  <h3 className={styles.cardTitle}>{t.errorTitle}</h3>
                  {error && <p className={styles.cardHint}>{error}</p>}
                  <div className={styles.cardActions}>
                    <Button variant="primary" size="sm" onClick={() => void skipAndNext()}>
                      {t.skipToNext}
                    </Button>
                  </div>
                </div>
              )}
              {detailStatus === 'ready' && detail && <TriageMedia item={detail.item} />}
            </div>

            {detailStatus === 'ready' && detail && (
              <div className={styles.metaBar}>
                <div className={styles.metaInfo}>
                  <span className={styles.itemTitle}>{detail.item.title}</span>
                  <span className={styles.itemMeta}>{itemMeta(detail.item)}</span>
                </div>
                <div className={styles.metaChips}>
                  {detail.tags.length > 0 ? (
                    <TagChips tags={detail.tags} onRemove={(tag) => void removeTag(tag.id)} />
                  ) : (
                    <span className={styles.metaEmpty}>{t.noTags}</span>
                  )}
                  {detail.folders.length > 0 ? (
                    <ul className={styles.folderBadges}>
                      {detail.folders.map((folder) => (
                        <li key={folder.id} className={styles.folderBadge}>
                          <FolderIcon size={12} strokeWidth={1.8} />
                          <span>{folder.path.join(' / ')}</span>
                        </li>
                      ))}
                    </ul>
                  ) : (
                    <span className={styles.metaEmpty}>{t.noFoldersAssigned}</span>
                  )}
                </div>
              </div>
            )}

            {popover === 'tags' && detail && (
              <div className={styles.popoverAnchor}>
                <TriageTagPopover
                  detail={detail}
                  onAdd={(name) => void addTag(name)}
                  onRemove={(tagId) => void removeTag(tagId)}
                  onClose={() => setPopover('none')}
                />
              </div>
            )}

            {popover === 'folders' && detail && (
              <div className={styles.popoverAnchor}>
                <TriageFolderPopover
                  detail={detail}
                  onToggle={(folderId, currentlyIn, folderName) =>
                    void toggleFolder(folderId, currentlyIn, folderName)
                  }
                  onCreate={(name) => void createAndAssignFolder(name)}
                  onClose={() => setPopover('none')}
                />
              </div>
            )}
          </>
        )}
      </div>

      {phase === 'ready' && (
        <footer className={styles.footer}>
          <div className={styles.actionBar}>
            <div className={styles.ratingBox}>
              <RatingInput
                value={detail?.item.rating ?? 0}
                label={t.ratingGroup}
                starLabel={ja.inspector.setRating}
                onChange={(rating) => void rateItem(rating)}
              />
              <kbd className={styles.kbd}>0–5</kbd>
            </div>

            <span className={styles.divider} aria-hidden="true" />

            <button
              type="button"
              className={styles.actionButton}
              aria-pressed={isFavorite}
              title={isFavorite ? t.favoriteActiveTitle : t.favoriteTitle}
              disabled={!detail || busy}
              onClick={() => void toggleFavorite()}
            >
              <StarIcon size={14} strokeWidth={1.8} filled={isFavorite} />
              <span>{isFavorite ? t.favoriteActive : t.favoriteAdd}</span>
              <kbd className={styles.kbd}>F</kbd>
            </button>

            <button
              type="button"
              className={styles.actionButton}
              aria-expanded={popover === 'tags'}
              disabled={!detail || busy}
              onClick={() => setPopover(popover === 'tags' ? 'none' : 'tags')}
            >
              <TagIcon size={14} strokeWidth={1.8} />
              <span>{t.tags}</span>
              <kbd className={styles.kbd}>T</kbd>
            </button>

            <button
              type="button"
              className={styles.actionButton}
              aria-expanded={popover === 'folders'}
              disabled={!detail || busy}
              onClick={() => setPopover(popover === 'folders' ? 'none' : 'folders')}
            >
              <FolderIcon size={14} strokeWidth={1.8} />
              <span>{t.folders}</span>
              <kbd className={styles.kbd}>M</kbd>
            </button>

            {editable && (
              <button
                type="button"
                className={styles.actionButton}
                disabled={busy}
                onClick={openCurrentInEditor}
              >
                <span>{t.edit}</span>
                <kbd className={styles.kbd}>E</kbd>
              </button>
            )}

            <button
              type="button"
              className={`${styles.actionButton} ${styles.dangerButton}`}
              disabled={busy}
              onClick={() => void trashCurrent()}
            >
              <TrashIcon size={14} strokeWidth={1.8} />
              <span>{t.trash}</span>
              <kbd className={styles.kbd}>X</kbd>
            </button>

            <span className={styles.divider} aria-hidden="true" />

            <button
              type="button"
              className={styles.actionButton}
              disabled={index <= 0 || busy}
              onClick={() => void stepBack()}
            >
              <span>{t.prev}</span>
              <kbd className={styles.kbd}>←</kbd>
            </button>

            <button
              type="button"
              className={`${styles.actionButton} ${styles.skipButton}`}
              disabled={busy}
              onClick={() => void skipAndNext()}
            >
              <span>{t.skip}</span>
              <kbd className={styles.kbd}>S / →</kbd>
            </button>
          </div>
        </footer>
      )}
    </div>
  );
}
