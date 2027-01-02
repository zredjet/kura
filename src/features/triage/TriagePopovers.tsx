import { type KeyboardEvent, useEffect, useMemo, useRef, useState } from 'react';

import { CheckIcon } from '../../components/icons/CheckIcon';
import { CloseIcon } from '../../components/icons/CloseIcon';
import { FolderIcon } from '../../components/icons/FolderIcon';
import { jaLibrary } from '../../i18n/ja/library';
import type { ItemDetailDto } from '../../ipc/items';
import { isImeKey } from '../../lib/ime';
import { useSidebarStore } from '../../stores/sidebarStore';
import { folderOptions } from '../library/actions';
import { TagChips } from '../tags/TagChips';
import { TagField } from '../tags/TagField';
import styles from './TriageOverlay.module.css';

const t = jaLibrary.triage;

/** タグを付ける・外すインラインポップオーバー（`T` で開き、入力欄へ自動フォーカス）。 */
export function TriageTagPopover({
  detail,
  busy = false,
  onAdd,
  onRemove,
  onClose,
}: {
  detail: ItemDetailDto;
  busy?: boolean;
  onAdd: (name: string) => void;
  onRemove: (tagId: number) => void;
  onClose: () => void;
}) {
  const tagIds = useMemo(() => new Set(detail.tags.map((tag) => tag.id)), [detail.tags]);
  return (
    <div
      className={styles.popover}
      role="dialog"
      aria-label={t.tagPopoverTitle}
      data-triage-popover="tags"
    >
      <div className={styles.popoverHead}>
        <h3 className={styles.popoverTitle}>{t.tagPopoverTitle}</h3>
        <button
          type="button"
          className={styles.popoverClose}
          aria-label={t.closePopover}
          onClick={onClose}
        >
          <CloseIcon size={12} strokeWidth={2.4} />
        </button>
      </div>
      <TagChips
        tags={detail.tags}
        onRemove={(tag) => {
          if (!busy) {
            onRemove(tag.id);
          }
        }}
      />
      <TagField
        placeholder={t.tagPlaceholder}
        label={t.tagPopoverTitle}
        exclude={tagIds}
        focusOnMount
        placement="up"
        disabled={busy}
        onCancel={onClose}
        onAdd={(name) => onAdd(name)}
      />
    </div>
  );
}

/** フォルダを付け外し・新規作成するインラインポップオーバー（`M` で開き、検索欄へ自動フォーカス）。 */
export function TriageFolderPopover({
  detail,
  busy = false,
  onToggle,
  onCreate,
  onClose,
}: {
  detail: ItemDetailDto;
  busy?: boolean;
  onToggle: (folderId: number, currentlyIn: boolean, folderName: string) => void;
  onCreate: (name: string) => void;
  onClose: () => void;
}) {
  const folders = useSidebarStore((s) => s.folders);
  const [query, setQuery] = useState('');
  const [active, setActive] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const assigned = useMemo(() => new Set(detail.folders.map((f) => f.id)), [detail.folders]);
  const options = useMemo(() => folderOptions(folders, query, { create: true }), [folders, query]);
  const clampedActive = options.length > 0 ? Math.min(active, options.length - 1) : -1;

  const choose = (index: number) => {
    if (busy) {
      return;
    }
    const option = options[index];
    if (!option) {
      return;
    }
    if (typeof option.value === 'number') {
      onToggle(option.value, assigned.has(option.value), option.label);
    } else {
      onCreate(option.value);
      setQuery('');
    }
  };

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    e.stopPropagation();
    if (isImeKey(e)) {
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      onClose();
    } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!busy && options.length > 0) {
        const step = e.key === 'ArrowDown' ? 1 : -1;
        setActive((i) => (i + step + options.length) % options.length);
      }
    } else if (e.key === 'Enter' && clampedActive >= 0) {
      e.preventDefault();
      if (!busy) {
        choose(clampedActive);
      }
    }
  };

  return (
    <div
      className={styles.popover}
      role="dialog"
      aria-label={t.folderPopoverTitle}
      data-triage-popover="folders"
    >
      <div className={styles.popoverHead}>
        <h3 className={styles.popoverTitle}>{t.folderPopoverTitle}</h3>
        <button
          type="button"
          className={styles.popoverClose}
          aria-label={t.closePopover}
          onClick={onClose}
        >
          <CloseIcon size={12} strokeWidth={2.4} />
        </button>
      </div>
      <input
        ref={inputRef}
        type="text"
        className={styles.popoverInput}
        value={query}
        readOnly={busy}
        aria-disabled={busy || undefined}
        placeholder={t.folderPlaceholder}
        aria-label={t.folderPopoverTitle}
        onChange={(e) => {
          if (busy) {
            return;
          }
          setQuery(e.target.value);
          setActive(0);
        }}
        onKeyDown={onKeyDown}
      />
      {options.length === 0 ? (
        <p className={styles.popoverEmpty}>{t.noFolders}</p>
      ) : (
        <ul className={styles.folderList} role="listbox" aria-label={t.folderPopoverTitle}>
          {options.map((option, i) => {
            const isFolder = typeof option.value === 'number';
            const inFolder = isFolder && assigned.has(option.value as number);
            return (
              <li key={option.key} role="option" aria-selected={i === clampedActive}>
                <button
                  type="button"
                  className={styles.folderOption}
                  data-active={i === clampedActive || undefined}
                  disabled={busy}
                  onMouseEnter={() => setActive(i)}
                  onClick={() => choose(i)}
                >
                  <span className={styles.folderOptionIcon}>
                    {inFolder ? (
                      <CheckIcon size={13} strokeWidth={2.4} />
                    ) : (
                      <FolderIcon size={14} strokeWidth={1.8} />
                    )}
                  </span>
                  <span className={styles.folderOptionBody}>
                    <span className={styles.folderOptionName}>
                      {isFolder ? option.label : t.createFolder(option.value as string)}
                    </span>
                    {option.detail && (
                      <span className={styles.folderOptionDetail}>{option.detail}</span>
                    )}
                  </span>
                  {inFolder && <span className={styles.folderAssigned}>{t.folderAssigned}</span>}
                </button>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
