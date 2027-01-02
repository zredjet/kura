import {
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { PersonIcon } from '../../../components/icons/PersonIcon';
import { RemoveBgIcon } from '../../../components/icons/RemoveBgIcon';
import { SelectSubjectIcon } from '../../../components/icons/SelectSubjectIcon';
import { editor } from '../../../i18n/ja/editor';
import type { EditSelectionCombineDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import { useSettingsStore } from '../../../stores/settingsStore';
import editorStyles from '../Editor.module.css';
import styles from './ToolCapsule.module.css';
import { useEditorStore } from '../editorStore';
import {
  isMultiFrameImage,
  resolveRemoveBackgroundTarget,
  runMlRemoveBackground,
  runMlSelect,
  useImageStore,
} from './imageStore';
import { findLayer } from './layerTransform';

const t = editor;

const EDGE_GAP = 8;
const POPOVER_GAP = 8;
const POPOVER_W = 240;

interface PopoverPos {
  left: number;
  bottom: number;
  maxHeight: number;
}

function computeMlQuickPos(anchor: DOMRect): PopoverPos {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const topBar =
    typeof document !== 'undefined'
      ? document.querySelector<HTMLElement>('[data-editor-top]')?.getBoundingClientRect()
      : null;
  const rail =
    typeof document !== 'undefined'
      ? document.querySelector<HTMLElement>('[data-editor-rail]')?.getBoundingClientRect()
      : null;
  const floating =
    typeof document !== 'undefined'
      ? document.querySelector<HTMLElement>('[data-editor-floating]')?.getBoundingClientRect()
      : null;

  const minTop = Math.max(
    EDGE_GAP,
    topBar && topBar.height > 0 ? Math.ceil(topBar.bottom) + 8 : 56,
  );
  const minLeft = Math.max(EDGE_GAP, rail && rail.width > 0 ? Math.ceil(rail.right) + 8 : EDGE_GAP);
  const rightBoundary =
    vw > 1120 && floating && floating.width > 0 ? Math.floor(floating.left) - 8 : vw - EDGE_GAP;
  const maxLeft = Math.max(minLeft, rightBoundary - POPOVER_W);
  const desiredLeft = Math.round(anchor.left + anchor.width / 2 - POPOVER_W / 2);
  const left = Math.max(minLeft, Math.min(maxLeft, desiredLeft));
  const bottom = Math.max(EDGE_GAP, Math.round(vh - anchor.top + POPOVER_GAP));
  const maxHeight = Math.max(140, Math.floor(anchor.top - POPOVER_GAP - minTop));
  return { left, bottom, maxHeight };
}

function combineOverrideFromEvent(e: {
  shiftKey: boolean;
  altKey: boolean;
}): EditSelectionCombineDto | undefined {
  if (e.shiftKey && e.altKey) return 'intersect';
  if (e.shiftKey) return 'add';
  if (e.altKey) return 'subtract';
  return undefined;
}

/**
 * 図形選択・パス選択の下部カプセルに置くコンパクトな `［被写体 ▾］` ポップオーバー（M26 段 4）。
 *
 * - 1 クリックで「被写体を選択」「人物を選択」「背景を削除（非破壊マスク）」を起動できる。
 * - `bottom` 基準＋動的 `maxHeight` クランプで `960×600` 狭窓でも上端・左レール・L4 編集パネルと非衝突。
 * - WAI-ARIA `role="menu"` キーボード移動・ネスト `Escape` 優先（トリガーへフォーカス復帰）・
 *   `disabled` / `mlBusy` / `compareHold` 遷移時の自動閉鎖を備える。
 */
export function MlQuickPopover({ disabled }: { disabled: boolean }) {
  const openEditor = useEditorStore((s) => s.phase === 'open');
  const doc = useEditorStore((s) => s.doc);
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const compare = useImageStore((s) => s.compare);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);
  const settingsOpen = useSettingsStore((s) => s.open);

  const compareHold = compare !== null && compare.source !== 'wbPick';
  const multiFrame = isMultiFrameImage(view, source);
  const effectiveDisabled =
    disabled || !openEditor || mlBusy || compareHold || multiFrame || settingsOpen;

  const layers = view?.layers;
  const selectedLayer = findLayer(layers, selectedLayerId);
  const removeBg = resolveRemoveBackgroundTarget({
    open: openEditor,
    mlBusy,
    compareHold,
    multiFrame,
    layers,
    doc,
    selectedLayer,
  });

  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(effectiveDisabled);
  if (effectiveDisabled !== prevDisabled) {
    setPrevDisabled(effectiveDisabled);
    if (effectiveDisabled && open) setOpen(false);
  }
  const [pos, setPos] = useState<PopoverPos>({ left: 64, bottom: 74, maxHeight: 320 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const focusFirstOnOpen = useRef(false);

  const close = useCallback((restoreFocus: boolean) => {
    setOpen(false);
    if (restoreFocus) btnRef.current?.focus();
  }, []);

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(computeMlQuickPos(btnRef.current.getBoundingClientRect()));
  }, [open]);

  useEffect(() => {
    if (!open) return;
    if (focusFirstOnOpen.current) {
      focusFirstOnOpen.current = false;
      const first = popRef.current?.querySelector<HTMLButtonElement>(
        '[role="menuitem"]:not(:disabled)',
      );
      first?.focus();
    }
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeKey(e)) return;
      if (document.querySelector('[data-sheet]') !== null) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        close(true);
      }
    };
    const onResize = () => {
      if (btnRef.current) {
        setPos(computeMlQuickPos(btnRef.current.getBoundingClientRect()));
      }
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [open, close]);

  const onTriggerKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    if (effectiveDisabled || isImeKey(e)) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      e.stopPropagation();
      focusFirstOnOpen.current = true;
      setOpen(true);
    }
  };

  const onMenuKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (isImeKey(e) || !popRef.current) return;
    const items = Array.from(
      popRef.current.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not(:disabled)'),
    );
    if (items.length === 0) return;
    const idx = items.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      items[(idx + 1 + items.length) % items.length]?.focus();
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      items[idx < 0 ? items.length - 1 : (idx - 1 + items.length) % items.length]?.focus();
    } else if (e.key === 'Home') {
      e.preventDefault();
      items[0]?.focus();
    } else if (e.key === 'End') {
      e.preventDefault();
      items[items.length - 1]?.focus();
    }
  };

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={editorStyles.capBtn}
        data-ml-quick-trigger="true"
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={effectiveDisabled}
        title={t.ml.quickMenuTitle}
        onClick={() => {
          if (effectiveDisabled) return;
          focusFirstOnOpen.current = false;
          setOpen((v) => !v);
        }}
        onKeyDown={onTriggerKeyDown}
      >
        <span>{t.ml.quickTrigger}</span>
        <ChevronDownIcon size={12} strokeWidth={2.2} />
      </button>
      {open &&
        !effectiveDisabled &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={styles.mlQuickPopover}
            data-popover="true"
            data-ml-quick-popover="true"
            role="menu"
            tabIndex={-1}
            aria-label={t.ml.quickMenuLabel}
            style={{ left: pos.left, bottom: pos.bottom, maxHeight: pos.maxHeight }}
            onKeyDown={onMenuKeyDown}
          >
            <p className={styles.mlQuickTitle}>{t.ml.quickMenuTitle}</p>
            <button
              type="button"
              role="menuitem"
              className={styles.mlQuickItem}
              onClick={(e) => {
                setOpen(false);
                void runMlSelect('vision.foreground/1', combineOverrideFromEvent(e));
              }}
            >
              <SelectSubjectIcon size={14} strokeWidth={1.9} />
              <span>{t.ml.selectSubjectBtn}</span>
            </button>
            <button
              type="button"
              role="menuitem"
              className={styles.mlQuickItem}
              onClick={(e) => {
                setOpen(false);
                void runMlSelect('vision.person/1', combineOverrideFromEvent(e));
              }}
            >
              <PersonIcon size={14} strokeWidth={1.9} />
              <span>{t.ml.selectPersonBtn}</span>
            </button>
            <button
              type="button"
              role="menuitem"
              className={styles.mlQuickItem}
              onClick={(e) => {
                setOpen(false);
                void runMlSelect('coreml.birefnet/1', combineOverrideFromEvent(e));
              }}
            >
              <SelectSubjectIcon size={14} strokeWidth={1.9} />
              <span>{t.ml.selectBiRefNetBtn}</span>
            </button>
            <div className={styles.popSep} role="separator" />
            <button
              type="button"
              role="menuitem"
              className={styles.mlQuickItem}
              disabled={!removeBg.ok}
              title={removeBg.ok ? t.ml.removeBgMenuItem : removeBg.reason}
              onClick={() => {
                if (!removeBg.ok) return;
                setOpen(false);
                void runMlRemoveBackground(removeBg.target);
              }}
            >
              <RemoveBgIcon size={14} strokeWidth={1.9} />
              <span>{t.ml.removeBgMenuItem}</span>
            </button>
            <button
              type="button"
              role="menuitem"
              className={styles.mlQuickItem}
              disabled={!removeBg.ok}
              title={removeBg.ok ? t.ml.removeBgBiRefNetMenuItem : removeBg.reason}
              onClick={() => {
                if (!removeBg.ok) return;
                setOpen(false);
                void runMlRemoveBackground(removeBg.target, 'coreml.birefnet/1');
              }}
            >
              <RemoveBgIcon size={14} strokeWidth={1.9} />
              <span>{t.ml.removeBgBiRefNetMenuItem}</span>
            </button>
          </div>,
          document.body,
        )}
    </>
  );
}
