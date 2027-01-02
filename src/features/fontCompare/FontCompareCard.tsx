import { type CSSProperties, memo } from 'react';

import { CloseIcon } from '../../components/icons/CloseIcon';
import { RatingInput } from '../../components/RatingInput/RatingInput';
import { jaLibrary } from '../../i18n/ja/library';
import type { ItemDetailDto, ItemSummaryDto } from '../../ipc/items';
import { formatBytes, formatCount } from '../../lib/format';
import type { FontCardSurface } from './fontCompareStore';
import type { FontFaceEntryState } from './fontFacePool';
import {
  composeFontFeatureSettings,
  composeFontVariationSettings,
  fontFormatBadge,
  type FontFeatures,
  parseFontMetadata,
} from './fontMetadata';
import styles from './FontCompareOverlay.module.css';

const t = jaLibrary.fontCompare;

interface FontCompareCardProps {
  itemId: number;
  summary: ItemSummaryDto | undefined;
  detail: ItemDetailDto | undefined;
  faceState: FontFaceEntryState;
  sampleText: string;
  fontSize: number;
  fontWeight: number;
  lineHeight: number;
  letterSpacing: number;
  features: FontFeatures;
  cardSurface: FontCardSurface;
  ratingBusy: boolean;
  onRate: (itemId: number, rating: number) => void;
  onRemove: (itemId: number) => void;
  onRetry: (itemId: number) => void;
}

/**
 * フォント比較ビューの 1 カード（M29-1）。
 * - `React.memo` でラップし、関係ないカードの不要な再描画を避ける。
 * - `.ttc` / `.otc` コレクションには先頭書体表示バッジとツールチップを付与する。
 * - 読込失敗時は「再試行」ボタンで個別に再読込できる。
 */
export const FontCompareCard = memo(function FontCompareCard({
  itemId,
  summary,
  detail,
  faceState,
  sampleText,
  fontSize,
  fontWeight,
  lineHeight,
  letterSpacing,
  features,
  cardSurface,
  ratingBusy,
  onRate,
  onRemove,
  onRetry,
}: FontCompareCardProps) {
  const item = detail?.item ?? summary;
  const title = item?.title ?? `#${itemId}`;
  const ext = item?.ext ?? '';
  const meta = parseFontMetadata(detail?.codecInfo ?? null, ext);
  const formatBadge = fontFormatBadge(meta, ext);
  const rating = item?.rating ?? 0;
  const isTrashed = detail?.trashedAt != null;

  const previewStyle: CSSProperties = {
    fontFamily:
      faceState.status === 'ready' && faceState.family ? `"${faceState.family}"` : undefined,
    fontSize: `${fontSize}px`,
    fontWeight,
    fontVariationSettings: composeFontVariationSettings(fontWeight),
    lineHeight,
    letterSpacing: `${letterSpacing}em`,
    fontFeatureSettings: composeFontFeatureSettings(features),
  };

  const subtitleParts: string[] = [];
  if (meta.family) {
    subtitleParts.push(meta.style ? `${meta.family} ${meta.style}` : meta.family);
  }
  if (meta.glyphs !== null) {
    subtitleParts.push(t.glyphsCount(formatCount(meta.glyphs)));
  }
  if (item) {
    subtitleParts.push(formatBytes(item.sizeBytes));
  }

  return (
    <article className={styles.card} data-font-card={itemId} data-card-surface={cardSurface}>
      <div className={styles.cardHeader}>
        <div className={styles.cardMeta}>
          <div className={styles.cardTitleRow}>
            <h3 className={styles.cardTitle} title={title}>
              {title}
            </h3>
            <span className={styles.badge}>{formatBadge}</span>
            {meta.variable && <span className={styles.badgeAccent}>{t.variableBadge}</span>}
            {meta.isCollection && (
              <span className={styles.badgeWarning} title={t.ttcTooltip}>
                {t.collectionBadge(formatBadge)}
              </span>
            )}
          </div>
          {subtitleParts.length > 0 && (
            <p className={styles.cardSubtitle}>{subtitleParts.join(' · ')}</p>
          )}
        </div>

        <div className={styles.cardActions}>
          <RatingInput
            value={rating}
            label={t.ratingLabel(title)}
            starLabel={jaLibrary.inspector.setRating}
            disabled={ratingBusy || !item || isTrashed}
            onChange={(next) => onRate(itemId, next)}
          />
          <button
            type="button"
            className={styles.removeButton}
            aria-label={t.removeFont(title)}
            title={t.removeFont(title)}
            onClick={() => onRemove(itemId)}
          >
            <CloseIcon size={12} strokeWidth={2.4} />
          </button>
        </div>
      </div>

      <div className={styles.previewArea} data-card-surface={cardSurface}>
        {faceState.status === 'error' ? (
          <div className={styles.errorRow}>
            <p className={styles.previewState} data-error="true">
              {t.fontLoadFailed}
            </p>
            {item?.hash && (
              <button type="button" className={styles.retryButton} onClick={() => onRetry(itemId)}>
                {t.retry}
              </button>
            )}
          </div>
        ) : (
          <div
            className={styles.previewText}
            data-face-status={faceState.status}
            style={previewStyle}
          >
            {faceState.status === 'ready'
              ? sampleText || t.emptySampleFallback
              : sampleText || t.fontLoading}
          </div>
        )}
        {faceState.status === 'loading' && (
          <span className={styles.loadingPill}>{t.fontLoading}</span>
        )}
      </div>
    </article>
  );
});
