import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { CloseIcon } from '../../../components/icons/CloseIcon';
import { RulerIcon } from '../../../components/icons/RulerIcon';
import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { editor } from '../../../i18n/ja/editor';
import { formatCount } from '../../../lib/format';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import { NumberInput } from '../ParamFields';
import { clearGuides, useImageStore } from './imageStore';
import styles from './Overlays.module.css';
import type { SnapTargets } from './snap';
import {
  GRID_SIZE_MAX,
  GRID_SIZE_MIN,
  SNAP_THRESHOLD_MAX,
  SNAP_THRESHOLD_MIN,
  useToolStore,
} from './toolStore';

const t = editor;

const EDGE_GAP = 8;
const POPOVER_GAP = 8;
const POPOVER_W = 288;

function clampBelowAnchor(anchor: DOMRect): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(
    EDGE_GAP,
    Math.min(anchor.left + anchor.width / 2 - POPOVER_W / 2, vw - POPOVER_W - EDGE_GAP),
  );
  const top = Math.max(EDGE_GAP, Math.min(anchor.bottom + POPOVER_GAP, vh - 220));
  return { left: Math.round(left), top: Math.round(top) };
}

const TARGET_KEYS: readonly (keyof SnapTargets)[] = ['edges', 'center', 'grid', 'guides', 'layers'];

/**
 * 上部バーに置くコンパクトな「定規・ガイド・スナップ」設定トリガー＆ポップオーバー（M27-1）。
 */
export function GuidesSnapPopover({ disabled }: { disabled: boolean }) {
  const rulersVisible = useToolStore((s) => s.rulersVisible);
  const guidesVisible = useToolStore((s) => s.guidesVisible);
  const gridVisible = useToolStore((s) => s.gridVisible);
  const gridSize = useToolStore((s) => s.gridSize);
  const rulerUnit = useToolStore((s) => s.rulerUnit);
  const snapEnabled = useToolStore((s) => s.snapEnabled);
  const snapTargets = useToolStore((s) => s.snapTargets);
  const snapThresholdPx = useToolStore((s) => s.snapThresholdPx);
  const snapLayerBox = useToolStore((s) => s.snapLayerBox);
  const guideCount = useImageStore((s) => s.guides.length);

  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && open) setOpen(false);
  }
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 80, top: 56 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const thresholdId = useId();
  const gridInputId = useId();

  const close = useCallback((restoreFocus: boolean) => {
    setOpen(false);
    if (restoreFocus) btnRef.current?.focus();
  }, []);

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampBelowAnchor(btnRef.current.getBoundingClientRect()));
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const firstControl = popRef.current?.querySelector<HTMLElement>(
      'input:not(:disabled), [role="switch"]:not(:disabled), button:not(:disabled)',
    );
    firstControl?.focus({ preventScroll: true });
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
      if (btnRef.current) setPos(clampBelowAnchor(btnRef.current.getBoundingClientRect()));
    };
    window.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      window.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [open, close]);

  const tools = useToolStore.getState();
  const activeVisual = rulersVisible || gridVisible;

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={styles.guidesTrigger}
        data-key-owner="true"
        data-guides-trigger="true"
        data-active={activeVisual ? 'true' : undefined}
        aria-label={t.guides.buttonLabel}
        title={t.guides.buttonTitle}
        aria-haspopup="dialog"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
      >
        <RulerIcon size={15} />
        {activeVisual && <span className={styles.guidesTriggerDot} aria-hidden="true" />}
      </button>

      {open &&
        createPortal(
          <div
            ref={popRef}
            className={styles.guidesPop}
            data-popover="true"
            data-guides-popover="true"
            role="dialog"
            aria-label={t.guides.popoverTitle}
            style={{ left: pos.left, top: pos.top }}
          >
            <div className={editorStyles.detailHead}>
              <h3 className={editorStyles.popTitle}>{t.guides.popoverTitle}</h3>
              <button
                type="button"
                className={editorStyles.iconBtnSm}
                aria-label={t.guides.closePopover}
                onClick={() => close(true)}
              >
                <CloseIcon size={13} strokeWidth={2.2} />
              </button>
            </div>

            <div className={styles.guidesPopRow}>
              <span className={styles.guidesPopLabelGroup}>
                <span>{t.guides.rulers}</span>
                <span className={editorStyles.capKbd}>{t.guides.rulersKey}</span>
              </span>
              <Switch
                checked={rulersVisible}
                aria-label={t.guides.rulers}
                onChange={tools.setRulersVisible}
              />
            </div>

            <div className={styles.guidesPopRow}>
              <span className={styles.guidesPopLabelGroup}>
                <span>{t.guides.showGuides}</span>
                {guideCount > 0 && (
                  <span className={styles.guidesPopMeta}>
                    {t.guides.guideCount(formatCount(guideCount))}
                  </span>
                )}
              </span>
              <span className={styles.guidesPopLabelGroup}>
                <button
                  type="button"
                  className={editorStyles.smallBtn}
                  disabled={guideCount === 0}
                  onClick={() => clearGuides()}
                >
                  {t.guides.clearGuides}
                </button>
                <Switch
                  checked={guidesVisible}
                  aria-label={t.guides.showGuides}
                  onChange={tools.setGuidesVisible}
                />
              </span>
            </div>

            <div className={styles.guidesPopRow}>
              <span>{t.guides.showGrid}</span>
              <span className={styles.guidesPopLabelGroup}>
                {gridVisible && (
                  <span className={styles.guidesPopGridInput}>
                    <label htmlFor={gridInputId} className={styles.guidesPopMeta}>
                      {t.guides.gridSpacing}
                    </label>
                    <NumberInput
                      id={gridInputId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={gridSize}
                      min={GRID_SIZE_MIN}
                      max={GRID_SIZE_MAX}
                      onValue={tools.setGridSize}
                      onSeal={() => undefined}
                    />
                    <span className={editorStyles.capUnit}>px</span>
                  </span>
                )}
                <Switch
                  checked={gridVisible}
                  aria-label={t.guides.showGrid}
                  onChange={tools.setGridVisible}
                />
              </span>
            </div>

            <div className={styles.guidesPopRow}>
              <span className={editorStyles.paramLabel}>{t.guides.rulerUnit}</span>
              <Segmented
                label={t.guides.rulerUnit}
                value={rulerUnit}
                options={[
                  { value: 'px', label: t.guides.units.px },
                  { value: 'percent', label: t.guides.units.percent },
                ]}
                onChange={tools.setRulerUnit}
              />
            </div>

            <div className={styles.guidesPopSection}>
              <div className={styles.guidesPopRow}>
                <span>{t.guides.snap}</span>
                <Switch
                  checked={snapEnabled}
                  aria-label={t.guides.snap}
                  onChange={tools.setSnapEnabled}
                />
              </div>
              <p className={styles.guidesPopHint}>{t.guides.snapBypassHint}</p>

              <div
                className={styles.snapChipGrid}
                role="group"
                aria-label={t.guides.snapTargetsLabel}
              >
                {TARGET_KEYS.map((key) => (
                  <button
                    key={key}
                    type="button"
                    className={styles.snapChip}
                    aria-pressed={snapTargets[key]}
                    disabled={!snapEnabled}
                    onClick={() => tools.setSnapTarget(key, !snapTargets[key])}
                  >
                    {t.guides.targets[key]}
                  </button>
                ))}
              </div>

              <div className={styles.guidesPopSubRow}>
                <span className={editorStyles.paramLabel}>{t.guides.layerBoxLabel}</span>
                <Segmented
                  label={t.guides.layerBoxLabel}
                  value={snapLayerBox}
                  disabled={!snapEnabled}
                  options={[
                    { value: 'body', label: t.guides.layerBoxes.body },
                    { value: 'visual', label: t.guides.layerBoxes.visual },
                  ]}
                  onChange={tools.setSnapLayerBox}
                />
              </div>

              <div className={styles.detailSliderRow}>
                <label htmlFor={thresholdId} className={editorStyles.paramLabel}>
                  {t.guides.thresholdLabel}
                </label>
                <input
                  id={thresholdId}
                  type="range"
                  className={editorStyles.paramSlider}
                  min={SNAP_THRESHOLD_MIN}
                  max={SNAP_THRESHOLD_MAX}
                  step={1}
                  value={snapThresholdPx}
                  disabled={!snapEnabled}
                  onChange={(e) => {
                    const v = Number(e.target.value);
                    if (Number.isFinite(v)) tools.setSnapThresholdPx(v);
                  }}
                />
                <span className={styles.detailSliderVal}>{snapThresholdPx} px</span>
              </div>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
