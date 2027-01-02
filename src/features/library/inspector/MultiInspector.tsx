import { useEffect, useMemo, useState } from 'react';

import { Button } from '../../../components/Button/Button';
import { MediaImage, type MediaSource } from '../../../components/MediaImage/MediaImage';
import { openMenuBelow } from '../../../components/Menu/menuStore';
import { RatingInput } from '../../../components/RatingInput/RatingInput';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { FolderIcon } from '../../../components/icons/FolderIcon';
import { MoreIcon } from '../../../components/icons/MoreIcon';
import { jaLibrary } from '../../../i18n/ja/library';
import { isUnitEntry, selectionInfo, unitIdOf } from '../../../ipc/items';
import { tagLabel } from '../../../ipc/tags';
import { formatCount } from '../../../lib/format';
import { getCached, getCachedUnit } from '../../../stores/itemCache';
import { useViewStore } from '../../../stores/viewStore';
import { CreditSection } from '../../credits/CreditSection';
import { useFontCompareStore } from '../../fontCompare/fontCompareStore';
import { inspectFontSelection, probeHasTwoFonts } from '../../fontCompare/fontMetadata';
import { TagChips } from '../../tags/TagChips';
import { TagField } from '../../tags/TagField';
import { splitTags } from '../../tags/splitTags';
import {
  changeTags,
  expandEntries,
  pickFolderFor,
  removeFromFolder,
  setNote,
  setRating,
} from '../actions';
import { itemMenu } from '../itemMenu';
import styles from './Inspector.module.css';
import { TAG_FOCUS_KEY } from './ItemInspector';
import { NoteField } from './NoteField';
import { useLoaded } from './useLoaded';

const t = jaLibrary.inspector;

/** 重ねて見せるカードの大きさ（Inspector.module.css の `.stackCard`）。 */
const STACK_CARD = { w: 120, h: 120 };

/** 重ねて見せるサムネイルの元（最初の 3 件。ユニットは表紙）。 */
function thumbOf(entry: number): MediaSource | null {
  if (isUnitEntry(entry)) {
    return getCachedUnit(unitIdOf(entry))?.cover ?? null;
  }
  return getCached(entry) ?? null;
}

/**
 * 複数選択のインスペクタ。評価・タグ・フォルダ・メモをまとめて変える（タイトルは 1 件ずつ）。
 * ユニットのタイルは、ユニット自体とメンバー全員に付ける（docs/playlists.md §2.1）。
 */
export function MultiInspector({ entries }: { entries: number[] }) {
  const key = useMemo(() => entries.join(','), [entries]);
  const trash = useViewStore((s) => s.view.kind === 'trash');
  const data = useLoaded(`multi-${key}`, async () => {
    const ids = await expandEntries(entries);
    return { ids, info: await selectionInfo(ids) };
  });
  const syncCanCompare = useMemo(
    () => !trash && inspectFontSelection(entries).canCompareSelection,
    [trash, entries],
  );
  const [probedCompare, setProbedCompare] = useState<{ key: string; value: boolean } | null>(null);
  useEffect(() => {
    if (trash || syncCanCompare) {
      return;
    }
    const signal = { cancelled: false };
    void probeHasTwoFonts(entries, signal)
      .then((value) => {
        if (!signal.cancelled) {
          setProbedCompare({ key, value });
        }
      })
      .catch(() => {
        if (!signal.cancelled) {
          setProbedCompare({ key, value: false });
        }
      });
    return () => {
      signal.cancelled = true;
    };
  }, [key, entries, trash, syncCanCompare]);
  const canCompareFonts =
    !trash && (syncCanCompare || (probedCompare?.key === key && probedCompare.value));
  const { full, partial } = useMemo(
    () => (data ? splitTags(data.info.tags, data.info.count) : { full: [], partial: [] }),
    [data],
  );
  const tagIds = useMemo(() => new Set(full.map((tag) => tag.id)), [full]);

  const thumbs = entries.slice(0, 3).map(thumbOf);
  return (
    <>
      <div className={styles.stack} aria-hidden="true">
        {thumbs.map((source, i) => (
          <span key={i} className={styles.stackCard} data-index={i}>
            {source && (
              <MediaImage
                source={source}
                size="s"
                fit="cover"
                box={STACK_CARD}
                className={styles.stackImage}
              />
            )}
          </span>
        ))}
      </div>

      <div className={styles.head}>
        <h2 className={styles.title}>{t.selected(formatCount(entries.length))}</h2>
        {data && data.info.count !== entries.length && (
          <p className={styles.meta}>{jaLibrary.library.itemCount(formatCount(data.info.count))}</p>
        )}
        {data && !trash && (
          <RatingInput
            value={data.info.rating}
            label={t.ratingGroup}
            starLabel={t.setRating}
            onChange={(rating) => void setRating(entries, rating)}
          />
        )}
        {data && data.info.rating === null && <p className={styles.sub}>{t.mixed}</p>}
        {!trash && canCompareFonts && (
          <Button
            size="sm"
            onClick={() => void useFontCompareStore.getState().openCompare(entries)}
          >
            {jaLibrary.fontCompare.entryLabel}
          </Button>
        )}
      </div>

      {data && (
        <>
          <section className={styles.section}>
            <div className={styles.sectionHead}>
              <h3 className={styles.label}>{t.tags}</h3>
              <kbd className={styles.kbd}>T</kbd>
            </div>
            <TagChips
              tags={full}
              partial={partial}
              total={data.info.count}
              onRemove={(tag) => void changeTags(entries, [], [tag.id])}
              onApplyAll={(tag) => void changeTags(entries, [tagLabel(tag)], [])}
            />
            <TagField
              placeholder={t.addTag}
              label={t.addTagLabel}
              exclude={tagIds}
              focusKey={TAG_FOCUS_KEY}
              onAdd={(name) => void changeTags(entries, [name], [])}
            />
          </section>

          <section className={styles.section}>
            <div className={styles.sectionHead}>
              <h3 className={styles.label}>{t.folders}</h3>
              <kbd className={styles.kbd}>F</kbd>
            </div>
            {data.info.folders.length > 0 && (
              <ul className={styles.list}>
                {data.info.folders.map(({ folder, count }) => {
                  const path = folder.path.join(' / ');
                  return (
                    <li key={folder.id} className={styles.folder}>
                      <FolderIcon size={14} strokeWidth={1.8} />
                      <span className={styles.folderPath}>{path}</span>
                      {count < data.info.count && (
                        <span className={styles.partialCount}>
                          {count}/{data.info.count}
                        </span>
                      )}
                      <button
                        type="button"
                        className={styles.remove}
                        aria-label={t.removeFolder(path)}
                        onClick={() => void removeFromFolder(data.ids, folder.id)}
                      >
                        <CloseIcon size={9} strokeWidth={3} />
                      </button>
                    </li>
                  );
                })}
              </ul>
            )}
            <button
              type="button"
              className={styles.addLink}
              onClick={() => void pickFolderFor(data.ids)}
            >
              {t.addFolder}
            </button>
          </section>

          {!trash && (
            <CreditSection
              itemIds={entries.filter((e) => !isUnitEntry(e))}
              unitIds={entries.filter(isUnitEntry).map(unitIdOf)}
            />
          )}

          <NoteField
            key={`${key}-${data.info.sameNote ? (data.info.note ?? '') : '*'}`}
            initial={data.info.sameNote ? (data.info.note ?? '') : ''}
            placeholder={data.info.sameNote ? t.notePlaceholder : t.mixed}
            onSave={(note) => void setNote(entries, note)}
          />
        </>
      )}

      <div className={styles.actions}>
        <button
          type="button"
          className={styles.moreButton}
          aria-label={t.more}
          aria-haspopup="menu"
          onClick={(e) =>
            openMenuBelow(e.currentTarget, jaLibrary.itemMenu.label, itemMenu(entries))
          }
        >
          <MoreIcon size={16} />
        </button>
      </div>
    </>
  );
}
