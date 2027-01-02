import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { editor } from '../../../i18n/ja/editor';
import type { EditWarpFilterDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './Overlays.module.css';
import { NumberInput } from '../ParamFields';
import { decomposeCanvasQuad, quadToCanvas } from './freeTransformMath';
import {
  type FreeTransformMode,
  resetFreeTransform,
  setFreeTransformFilter,
  setFreeTransformWarpGridSize,
  updateFreeTransformField,
  useImageStore,
} from './imageStore';
import { WARP_FILTERS, WARP_GRID_SIZES } from './toolStore';

const t = editor;
const POP_W = 296;
const POP_GAP = 8;
const EDGE_GAP = 8;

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

/**
 * 自由変形・ワープの下部カプセル `［詳細 ▾］` ガラスポップオーバー（M24 段 5。承認モック `ImageTransform.html` 準拠）。
 *
 * - 自由変形：`X / Y / W / H`・`傾け X / Y`・`補間`・`［リセット］`
 * - ワープ：`格子 2×2 / 3×3 / 4×4`・`補間`・`［リセット］`
 */
export function TransformDetailPopover({ mode }: { mode: FreeTransformMode }) {
  const ft = useImageStore((s) => s.freeTransform);
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);

  const xId = useId();
  const yId = useId();
  const wId = useId();
  const hId = useId();
  const skewXId = useId();
  const skewYId = useId();
  const filterId = useId();

  const estH = mode === 'free' ? 284 : 186;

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

  if (!ft) return null;

  const title = mode === 'free' ? t.transform.detailTitleFree : t.transform.detailTitleWarp;
  const dec = mode === 'free' ? decomposeCanvasQuad(quadToCanvas(ft.corners, ft.boxRect)) : null;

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

            {mode === 'free' && dec && (
              <>
                <div className={editorStyles.detailFieldCol}>
                  <span className={editorStyles.paramLabel}>{t.transform.positionSize}</span>
                  <div className={styles.ftDetailGrid2}>
                    <div className={styles.ftDetailField}>
                      <label htmlFor={xId} className={editorStyles.paramCellLabel}>
                        {t.layers.axes.x}
                      </label>
                      <NumberInput
                        id={xId}
                        value={Math.round(dec.x)}
                        min={-30_000}
                        max={30_000}
                        step={1}
                        integer
                        onValue={(v) => updateFreeTransformField({ x: v })}
                        onSeal={() => undefined}
                      />
                    </div>
                    <div className={styles.ftDetailField}>
                      <label htmlFor={yId} className={editorStyles.paramCellLabel}>
                        {t.layers.axes.y}
                      </label>
                      <NumberInput
                        id={yId}
                        value={Math.round(dec.y)}
                        min={-30_000}
                        max={30_000}
                        step={1}
                        integer
                        onValue={(v) => updateFreeTransformField({ y: v })}
                        onSeal={() => undefined}
                      />
                    </div>
                    <div className={styles.ftDetailField}>
                      <label htmlFor={wId} className={editorStyles.paramCellLabel}>
                        {t.layers.axes.w}
                      </label>
                      <NumberInput
                        id={wId}
                        value={Math.round(dec.w)}
                        min={1}
                        max={30_000}
                        step={1}
                        integer
                        onValue={(v) => updateFreeTransformField({ w: v })}
                        onSeal={() => undefined}
                      />
                    </div>
                    <div className={styles.ftDetailField}>
                      <label htmlFor={hId} className={editorStyles.paramCellLabel}>
                        {t.layers.axes.h}
                      </label>
                      <NumberInput
                        id={hId}
                        value={Math.round(dec.h)}
                        min={1}
                        max={30_000}
                        step={1}
                        integer
                        onValue={(v) => updateFreeTransformField({ h: v })}
                        onSeal={() => undefined}
                      />
                    </div>
                  </div>
                </div>

                <div className={styles.ftDetailGrid2}>
                  <div className={styles.ftDetailField}>
                    <label htmlFor={skewXId} className={editorStyles.paramCellLabel}>
                      {t.transform.skewX}
                    </label>
                    <NumberInput
                      id={skewXId}
                      value={Math.round(dec.skewXDeg * 10) / 10}
                      min={-75}
                      max={75}
                      step={0.5}
                      integer={false}
                      onValue={(v) => updateFreeTransformField({ skewXDeg: v })}
                      onSeal={() => undefined}
                    />
                    <span className={editorStyles.capUnit}>°</span>
                  </div>
                  <div className={styles.ftDetailField}>
                    <label htmlFor={skewYId} className={editorStyles.paramCellLabel}>
                      {t.transform.skewY}
                    </label>
                    <NumberInput
                      id={skewYId}
                      value={Math.round(ft.skewYDeg * 10) / 10}
                      min={-75}
                      max={75}
                      step={0.5}
                      integer={false}
                      onValue={(v) => updateFreeTransformField({ skewYDeg: v })}
                      onSeal={() => undefined}
                    />
                    <span className={editorStyles.capUnit}>°</span>
                  </div>
                </div>
              </>
            )}

            {mode === 'warp' && (
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.transform.grid}</span>
                <div className={editorStyles.segmented} role="group" aria-label={t.transform.grid}>
                  {WARP_GRID_SIZES.map((sz) => {
                    const active = ft.warpCols === sz && ft.warpRows === sz;
                    return (
                      <button
                        key={sz}
                        type="button"
                        className={editorStyles.segButton}
                        aria-pressed={active}
                        onClick={() => setFreeTransformWarpGridSize(sz)}
                      >
                        {t.transform.gridSizes[String(sz) as '2' | '3' | '4']}
                      </button>
                    );
                  })}
                </div>
              </div>
            )}

            <div className={editorStyles.paramRow}>
              <label htmlFor={filterId} className={editorStyles.paramLabel}>
                {t.transform.filter}
              </label>
              <select
                id={filterId}
                className={editorStyles.capSelect}
                value={ft.filter}
                onChange={(e) => setFreeTransformFilter(e.target.value as EditWarpFilterDto)}
              >
                {WARP_FILTERS.map((f) => (
                  <option key={f} value={f}>
                    {t.transform.filters[f]}
                  </option>
                ))}
              </select>
            </div>

            <div className={styles.ftDetailFooter}>
              <button
                type="button"
                className={editorStyles.resetBtn}
                onClick={() => resetFreeTransform()}
              >
                {t.transform.reset}
              </button>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
