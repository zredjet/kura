import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { editor } from '../../../i18n/ja/editor';
import type { EditRotateCanvasDto, EditWarpFilterDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './Overlays.module.css';
import {
  resetPerspective,
  updatePerspectiveCanvas,
  updatePerspectiveFilter,
  updatePerspectiveSliders,
  useImageStore,
} from './imageStore';
import { WARP_FILTERS } from './toolStore';

const t = editor;
const POP_W = 296;
const POP_GAP = 8;
const EDGE_GAP = 8;
const CANVAS_MODES: readonly EditRotateCanvasDto[] = ['crop', 'keep', 'expand'];

function clampAboveAnchor(anchor: DOMRect, w: number, estH: number): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(
    EDGE_GAP,
    Math.min(anchor.left + anchor.width / 2 - w / 2, vw - w - EDGE_GAP),
  );
  const above = anchor.top - estH - POP_GAP;
  const top = above >= EDGE_GAP ? above : Math.max(EDGE_GAP, vh - estH - EDGE_GAP);
  return { left, top };
}

function formatSignedValue(v: number): string {
  const r = Math.round(v * 10) / 10;
  if (r > 0) return `+${r}`;
  if (r < 0) return `−${Math.abs(r)}`;
  return '0';
}

/**
 * 遠近の補正（⇧C）下部カプセルの `［詳細 ▾］` ガラスポップオーバー（M24 段 6。承認モック `ImageTransform.html` 準拠）。
 *
 * - `sliders` 方式：垂直・水平・縦横比スライダー・余白の扱い・補間・`［リセット］`
 * - `quad` 方式：補間・`［リセット］`
 */
export function PerspectiveDetailPopover() {
  const persp = useImageStore((s) => s.perspective);
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);

  const verticalId = useId();
  const horizontalId = useId();
  const aspectId = useId();
  const canvasId = useId();
  const filterId = useId();

  const mode = persp?.mode ?? 'sliders';
  const estH = mode === 'sliders' ? 286 : 148;

  const closePopover = useCallback((restoreFocus: boolean) => {
    setOpen(false);
    if (restoreFocus) btnRef.current?.focus();
  }, []);

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), POP_W, estH));
  }, [open, estH]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      closePopover(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || isImeKey(e)) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closePopover(true);
      }
    };
    const onResize = () => {
      if (btnRef.current) {
        setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), POP_W, estH));
      }
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('resize', onResize);
    };
  }, [open, estH, closePopover]);

  if (!persp) return null;

  const title = t.transform.perspDetailTitle;

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={`${editorStyles.capBtn} ${editorStyles.capBtnCompact}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={title}
        title={title}
        onClick={() => setOpen((v) => !v)}
      >
        <span>{t.transform.detailButton}</span>
        <ChevronDownIcon size={12} strokeWidth={2.2} />
      </button>
      {open &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={editorStyles.detailPopover}
            data-popover="true"
            role="dialog"
            aria-label={title}
            style={{ left: pos.left, top: pos.top }}
          >
            <div className={editorStyles.detailHead}>
              <h3 className={editorStyles.popTitle}>{title}</h3>
              <button
                type="button"
                className={editorStyles.iconBtnSm}
                aria-label={t.transform.closeDetail}
                title={t.transform.closeDetail}
                onClick={() => closePopover(true)}
              >
                <CloseIcon size={12} strokeWidth={2} />
              </button>
            </div>

            {persp.mode === 'sliders' && (
              <>
                <div className={styles.detailSliderRow}>
                  <label htmlFor={verticalId} className={editorStyles.paramLabel}>
                    {t.transform.perspVertical}
                  </label>
                  <input
                    id={verticalId}
                    type="range"
                    className={editorStyles.paramSlider}
                    min={-100}
                    max={100}
                    step={1}
                    value={persp.vertical}
                    onChange={(e) => updatePerspectiveSliders({ vertical: Number(e.target.value) })}
                  />
                  <span className={styles.detailSliderVal}>
                    {formatSignedValue(persp.vertical)}
                  </span>
                </div>

                <div className={styles.detailSliderRow}>
                  <label htmlFor={horizontalId} className={editorStyles.paramLabel}>
                    {t.transform.perspHorizontal}
                  </label>
                  <input
                    id={horizontalId}
                    type="range"
                    className={editorStyles.paramSlider}
                    min={-100}
                    max={100}
                    step={1}
                    value={persp.horizontal}
                    onChange={(e) =>
                      updatePerspectiveSliders({ horizontal: Number(e.target.value) })
                    }
                  />
                  <span className={styles.detailSliderVal}>
                    {formatSignedValue(persp.horizontal)}
                  </span>
                </div>

                <div className={styles.detailSliderRow}>
                  <label htmlFor={aspectId} className={editorStyles.paramLabel}>
                    {t.transform.perspAspect}
                  </label>
                  <input
                    id={aspectId}
                    type="range"
                    className={editorStyles.paramSlider}
                    min={-100}
                    max={100}
                    step={1}
                    value={persp.aspect}
                    onChange={(e) => updatePerspectiveSliders({ aspect: Number(e.target.value) })}
                  />
                  <span className={styles.detailSliderVal}>{formatSignedValue(persp.aspect)}</span>
                </div>

                <div className={editorStyles.paramRow}>
                  <label htmlFor={canvasId} className={editorStyles.paramLabel}>
                    {t.transform.perspCanvas}
                  </label>
                  <select
                    id={canvasId}
                    className={editorStyles.capSelect}
                    value={persp.canvas}
                    onChange={(e) => updatePerspectiveCanvas(e.target.value as EditRotateCanvasDto)}
                  >
                    {CANVAS_MODES.map((c) => (
                      <option key={c} value={c}>
                        {t.transform.perspCanvases[c]}
                      </option>
                    ))}
                  </select>
                </div>
              </>
            )}

            <div className={editorStyles.paramRow}>
              <label htmlFor={filterId} className={editorStyles.paramLabel}>
                {t.transform.perspFilterLabel}
              </label>
              <select
                id={filterId}
                className={editorStyles.capSelect}
                value={persp.filter}
                onChange={(e) => updatePerspectiveFilter(e.target.value as EditWarpFilterDto)}
              >
                {WARP_FILTERS.map((f) => (
                  <option key={f} value={f}>
                    {t.transform.perspFilters[f]}
                  </option>
                ))}
              </select>
            </div>

            <div className={styles.ftDetailFooter}>
              <button
                type="button"
                className={editorStyles.resetBtn}
                onClick={() => resetPerspective()}
              >
                {t.transform.perspResetLabel}
              </button>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
