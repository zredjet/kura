import { type KeyboardEvent, useEffect, useId, useRef, useState } from 'react';

import { jaLibrary } from '../../i18n/ja/library';
import { suggestTags, tagLabel, type TagRefDto, type TagSuggestionDto } from '../../ipc/tags';
import styles from './Tags.module.css';
import { isImeKey } from '../../lib/ime';

/** 候補を探すまでの待ち時間（ms）。 */
const DELAY = 60;

interface TagFieldProps {
  /** 確定したタグの名前（候補なら正式名、新しいタグなら入力したまま）と、候補から選んだならそのタグ。 */
  onAdd: (name: string, tag: TagRefDto | null) => void;
  placeholder: string;
  label: string;
  /** 候補から外すタグ（すでに付いているもの）。 */
  exclude?: ReadonlySet<number>;
  /** 既存のタグだけを選ばせる（親タグなど）。 */
  existingOnly?: boolean;
  /** T キーでここに移るための識別用の属性。 */
  focusKey?: string;
  /** マウント直後に入力欄へフォーカスを移す（トリアージのポップオーバー用）。 */
  focusOnMount?: boolean;
  /** Esc で閉じるコールバック（指定時は入力内容があっても即座に呼び出す）。 */
  onCancel?: () => void;
  /** 候補リストを開く向き（トリアージ下端では上向きに開く）。 */
  placement?: 'down' | 'up';
  /** 書き込み中の入力・確定を抑止する。 */
  disabled?: boolean;
}

/**
 * タグを入れる欄（候補付き）。前方一致 → 部分一致、よく使うものから出す。
 * ↑↓ で候補を選び、Return で付ける。読点・カンマでも確定する。
 */
export function TagField({
  onAdd,
  placeholder,
  label,
  exclude,
  existingOnly = false,
  focusKey,
  focusOnMount = false,
  onCancel,
  placement = 'down',
  disabled = false,
}: TagFieldProps) {
  const listId = useId();
  const inputRef = useRef<HTMLInputElement>(null);
  const [text, setText] = useState('');
  const [open, setOpen] = useState(false);
  const [suggestions, setSuggestions] = useState<TagSuggestionDto[]>([]);
  const [active, setActive] = useState(-1);

  useEffect(() => {
    if (focusOnMount) {
      inputRef.current?.focus();
    }
  }, [focusOnMount]);

  useEffect(() => {
    if (!open) {
      return;
    }
    let alive = true;
    const timer = setTimeout(() => {
      suggestTags(text, 8)
        .then((found) => {
          if (alive) {
            setSuggestions(found.filter((s) => !exclude?.has(s.tag.id)));
            setActive(text.trim() ? 0 : -1);
          }
        })
        .catch((error: unknown) => console.warn('タグの候補を探せませんでした', error));
    }, DELAY);
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [text, open, exclude]);

  const commit = (name: string, tag: TagRefDto | null) => {
    if (disabled) {
      return;
    }
    setText('');
    setActive(-1);
    if (name.trim()) {
      onAdd(name.trim(), tag);
    }
  };

  const typed = text.trim();
  const exact = suggestions.some((s) => tagLabel(s.tag) === typed);
  const showNew = !existingOnly && typed !== '' && !exact;
  const options = suggestions.length + (showNew ? 1 : 0);

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    e.stopPropagation();
    if (isImeKey(e)) {
      return;
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (disabled) {
        return;
      }
      setOpen(true);
      if (options > 0) {
        const step = e.key === 'ArrowDown' ? 1 : -1;
        setActive((i) => (i + step + options) % options);
      }
    } else if (e.key === 'Enter' || e.key === ',' || e.key === '、') {
      e.preventDefault();
      if (disabled) {
        return;
      }
      const chosen = suggestions[active];
      if (chosen) {
        commit(tagLabel(chosen.tag), chosen.tag);
      } else if (!existingOnly) {
        commit(typed, null);
      }
    } else if (e.key === 'Escape') {
      if (onCancel) {
        e.preventDefault();
        onCancel();
      } else if (text) {
        e.preventDefault();
        setText('');
      } else {
        e.currentTarget.blur();
      }
    }
  };

  const activeId = active >= 0 ? `${listId}-${active}` : undefined;
  return (
    <div className={styles.field}>
      <input
        ref={inputRef}
        className={styles.input}
        value={text}
        placeholder={placeholder}
        aria-label={label}
        role="combobox"
        aria-expanded={open && !disabled && options > 0}
        aria-controls={listId}
        aria-autocomplete="list"
        aria-activedescendant={open && !disabled ? activeId : undefined}
        data-focus-key={focusKey}
        readOnly={disabled}
        aria-disabled={disabled || undefined}
        onChange={(e) => {
          if (disabled) {
            return;
          }
          setText(e.target.value);
          setOpen(true);
        }}
        onFocus={() => setOpen(true)}
        onBlur={() => setOpen(false)}
        onKeyDown={onKeyDown}
      />
      {open && !disabled && options > 0 && (
        <ul
          id={listId}
          role="listbox"
          aria-label={label}
          data-placement={placement}
          className={
            placement === 'up'
              ? `${styles.suggestions} ${styles.suggestionsUp}`
              : styles.suggestions
          }
        >
          {suggestions.map((s, i) => (
            <li
              key={s.tag.id}
              id={`${listId}-${i}`}
              role="option"
              aria-selected={i === active}
              className={styles.suggestion}
              // 入力欄からフォーカスを外さずに選ぶ（キーボードでは ↑↓ と Return）
              onMouseDown={(e) => {
                e.preventDefault();
                commit(tagLabel(s.tag), s.tag);
              }}
            >
              <span className={styles.suggestionName}>
                {s.tag.namespace && <span className={styles.namespace}>{s.tag.namespace}</span>}
                {s.tag.name}
              </span>
              {s.alias && (
                <span className={styles.suggestionNote}>
                  {jaLibrary.inspector.aliasOf(s.alias)}
                </span>
              )}
              <span className={styles.suggestionCount}>{s.count}</span>
            </li>
          ))}
          {showNew && (
            <li
              id={`${listId}-${suggestions.length}`}
              role="option"
              aria-selected={active === suggestions.length}
              className={styles.suggestion}
              onMouseDown={(e) => {
                e.preventDefault();
                commit(typed, null);
              }}
            >
              <span className={styles.suggestionName}>{jaLibrary.inspector.newTag(typed)}</span>
            </li>
          )}
        </ul>
      )}
    </div>
  );
}
