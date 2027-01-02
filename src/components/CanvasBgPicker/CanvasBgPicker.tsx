import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { jaApp } from '../../i18n/ja/app';
import { isImeKey } from '../../lib/ime';
import { CANVAS_BG_OPTIONS, type CanvasBg, useThemeStore } from '../../stores/themeStore';
import { ChevronDownIcon } from '../icons/ChevronDownIcon';
import styles from './CanvasBgPicker.module.css';

const EDGE_GAP = 8;
const POPOVER_GAP = 8;
const POPOVER_W = 244;

function clampBelowAnchor(anchor: DOMRect): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(
    EDGE_GAP,
    Math.min(anchor.left + anchor.width / 2 - POPOVER_W / 2, vw - POPOVER_W - EDGE_GAP),
  );
  const top = Math.max(EDGE_GAP, Math.min(anchor.bottom + POPOVER_GAP, vh - 110));
  return { left: Math.round(left), top: Math.round(top) };
}

interface SwatchGroupProps {
  value: CanvasBg;
  disabled?: boolean;
  onSelect: (bg: CanvasBg) => void;
}

const SWATCH_CLASS: Record<CanvasBg, string | undefined> = {
  'checker-dark': styles.swatchCheckerDark,
  'checker-light': styles.swatchCheckerLight,
  dark: styles.swatchDark,
  gray: styles.swatchGray,
  'light-gray': styles.swatchLightGray,
  black: styles.swatchSolidDark,
  white: styles.swatchSolidLight,
};

function SwatchGroup({ value, disabled, onSelect }: SwatchGroupProps) {
  const t = jaApp.appearance;
  return (
    <div className={styles.swatches} role="radiogroup" aria-label={t.canvasBg}>
      {CANVAS_BG_OPTIONS.map((bg) => {
        const label = t.canvasBgOptions[bg];
        return (
          <button
            key={bg}
            type="button"
            role="radio"
            aria-checked={value === bg}
            aria-label={label}
            title={label}
            className={`${styles.swatch} ${SWATCH_CLASS[bg] ?? ''}`}
            data-swatch={bg}
            disabled={disabled}
            onClick={() => onSelect(bg)}
          />
        );
      })}
    </div>
  );
}

interface CanvasBgPickerProps {
  /** `inline` は設定画面向け横並び、`popover` はエディタ・クイックルック・シアター向けの 1 ボタン起動。 */
  variant: 'inline' | 'popover';
  /** `scrim` は明るい画像キャンバス上の暗幕トリガー、`default` は通常面。 */
  surface?: 'default' | 'scrim';
  /** クイックルックのヘッダー向け 32px 高さ。 */
  compact?: boolean;
  disabled?: boolean;
}

/**
 * 7 種のキャンバス背景スウォッチ選択部品（M28-2）。
 * 設定画面のインライン表示と、画像エディタ／クイックルック／シアター上のコンパクトポップオーバーを共通化する。
 */
export function CanvasBgPicker({
  variant,
  surface = 'default',
  compact = false,
  disabled = false,
}: CanvasBgPickerProps) {
  const canvasBg = useThemeStore((s) => s.canvasBg);
  const setCanvasBg = useThemeStore((s) => s.setCanvasBg);
  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && open) setOpen(false);
  }
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 80, top: 56 });
  const [darkPortal, setDarkPortal] = useState(false);
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);

  const close = useCallback((restoreFocus: boolean) => {
    setOpen(false);
    if (restoreFocus) btnRef.current?.focus();
  }, []);

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampBelowAnchor(btnRef.current.getBoundingClientRect()));
    setDarkPortal(btnRef.current.closest('[data-surface="dark"]') !== null);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    // ポップオーバーを開いたら選択中スウォッチへフォーカスを移す
    const pop = popRef.current;
    const focusTarget =
      pop?.querySelector<HTMLButtonElement>('[aria-checked="true"]') ??
      pop?.querySelector<HTMLButtonElement>('button');
    focusTarget?.focus({ preventScroll: true });

    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onFocusIn = (e: FocusEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || isImeKey(e)) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        close(true);
      }
    };
    const onResize = () => {
      if (btnRef.current) setPos(clampBelowAnchor(btnRef.current.getBoundingClientRect()));
    };
    window.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('focusin', onFocusIn, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('focusin', onFocusIn, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [open, close]);

  if (variant === 'inline') {
    return <SwatchGroup value={canvasBg} disabled={disabled} onSelect={setCanvasBg} />;
  }

  const t = jaApp.appearance;
  const currentLabel = t.canvasBgOptions[canvasBg];

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={styles.trigger}
        data-surface={surface === 'scrim' ? 'scrim' : undefined}
        data-compact={compact ? 'true' : undefined}
        data-key-owner="true"
        data-canvas-bg-trigger="true"
        aria-label={`${t.canvasBgLabel}（${currentLabel}）`}
        title={`${t.canvasBg}：${currentLabel}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        disabled={disabled}
        onClick={(e) => {
          e.stopPropagation();
          setOpen((v) => !v);
        }}
      >
        <span
          className={`${styles.preview} ${SWATCH_CLASS[canvasBg] ?? ''}`}
          data-swatch={canvasBg}
          aria-hidden="true"
        />
        <ChevronDownIcon size={12} strokeWidth={2} />
      </button>

      {open &&
        createPortal(
          <div
            ref={popRef}
            className={styles.popover}
            role="dialog"
            aria-label={t.canvasBg}
            data-popover="true"
            data-canvas-bg-popover="true"
            data-surface={darkPortal ? 'dark' : undefined}
            style={{ left: pos.left, top: pos.top }}
          >
            <div className={styles.popHead}>
              <span className={styles.popTitle}>{t.canvasBgTitle}</span>
              <span className={styles.popCurrent}>{currentLabel}</span>
            </div>
            <SwatchGroup
              value={canvasBg}
              onSelect={(bg) => {
                setCanvasBg(bg);
                close(true);
              }}
            />
          </div>,
          document.body,
        )}
    </>
  );
}
