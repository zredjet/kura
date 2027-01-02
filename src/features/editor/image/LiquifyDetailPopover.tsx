import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { editor } from '../../../i18n/ja/editor';
import type { EditLiquifyEdgeDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import { NumberInput } from '../ParamFields';
import { liquifyTargetNodes, resetLiquifyForCurrentTarget, useImageStore } from './imageStore';
import { LIQUIFY_EDGES, LIQUIFY_FILTERS, LIQUIFY_TWIRL_DIRS, useToolStore } from './toolStore';

const t = editor;
const POP_W = 296;
const POP_GAP = 8;
const EDGE_GAP = 8;
const EST_H = 310;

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
 * ゆがみ（Y）下部カプセルの `［詳細 ▾］` ガラスポップオーバー（M24 段 6。承認モック `ImageTransform.html` 準拠）。
 *
 * 硬さ（0..100%）・間隔（1..500%）・渦の向き（時計回り｜反時計）・端の扱い（端を引き延ばす｜透明）・
 * 補間（なめらか｜標準）・区切り＋`［すべてリセット］`（現在対象の全 `image.liquify` ストロークを 1 回の Undo で消去）。
 */
export function LiquifyDetailPopover() {
  const hardness = useToolStore((s) => s.liquifyHardness);
  const spacing = useToolStore((s) => s.liquifySpacing);
  const twirlDir = useToolStore((s) => s.liquifyTwirlDir);
  const edge = useToolStore((s) => s.liquifyEdge);
  const filter = useToolStore((s) => s.liquifyFilter);
  const setHardness = useToolStore((s) => s.setLiquifyHardness);
  const setSpacing = useToolStore((s) => s.setLiquifySpacing);
  const setTwirlDir = useToolStore((s) => s.setLiquifyTwirlDir);
  const setEdge = useToolStore((s) => s.setLiquifyEdge);
  const setFilter = useToolStore((s) => s.setLiquifyFilter);

  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const doc = useEditorStore((s) => s.doc);

  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);

  const hardnessId = useId();
  const spacingId = useId();
  const edgeId = useId();
  const filterId = useId();

  const closePopover = useCallback((restoreFocus: boolean) => {
    setOpen(false);
    if (restoreFocus) btnRef.current?.focus();
  }, []);

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), POP_W, EST_H));
  }, [open]);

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
        setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), POP_W, EST_H));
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
  }, [open, closePopover]);

  const targetNodes = liquifyTargetNodes(view?.layers, doc, selectedLayerId);
  const canReset = targetNodes.length > 0;
  const title = t.transform.liquifyDetailTitle;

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

            <div className={styles.detailSliderRow}>
              <label htmlFor={hardnessId} className={editorStyles.paramLabel}>
                {t.transform.liquifyHardnessLabel}
              </label>
              <input
                id={hardnessId}
                type="range"
                className={editorStyles.paramSlider}
                min={0}
                max={100}
                step={1}
                value={hardness}
                onChange={(e) => setHardness(Number(e.target.value))}
              />
              <span className={styles.detailSliderVal}>{`${hardness}%`}</span>
            </div>

            <div className={editorStyles.paramRow}>
              <label htmlFor={spacingId} className={editorStyles.paramLabel}>
                {t.transform.liquifySpacing}
              </label>
              <div className={styles.ftDetailField}>
                <NumberInput
                  id={spacingId}
                  value={spacing}
                  min={1}
                  max={500}
                  step={1}
                  integer
                  onValue={setSpacing}
                  onSeal={() => undefined}
                />
                <span className={editorStyles.capUnit}>%</span>
              </div>
            </div>

            <div className={editorStyles.paramRow}>
              <span className={editorStyles.paramLabel}>{t.transform.liquifyTwirlDir}</span>
              <div
                className={editorStyles.segmented}
                role="group"
                aria-label={t.transform.liquifyTwirlDir}
              >
                {LIQUIFY_TWIRL_DIRS.map((dir) => (
                  <button
                    key={dir}
                    type="button"
                    className={editorStyles.segButton}
                    aria-pressed={twirlDir === dir}
                    onClick={() => setTwirlDir(dir)}
                  >
                    {dir === 'cw' ? t.transform.liquifyTwirlCw : t.transform.liquifyTwirlCcw}
                  </button>
                ))}
              </div>
            </div>

            <div className={editorStyles.paramRow}>
              <label htmlFor={edgeId} className={editorStyles.paramLabel}>
                {t.transform.liquifyEdge}
              </label>
              <select
                id={edgeId}
                className={editorStyles.capSelect}
                value={edge}
                onChange={(e) => setEdge(e.target.value as EditLiquifyEdgeDto)}
              >
                {LIQUIFY_EDGES.map((ed) => (
                  <option key={ed} value={ed}>
                    {t.transform.liquifyEdges[ed]}
                  </option>
                ))}
              </select>
            </div>

            <div className={editorStyles.paramRow}>
              <label htmlFor={filterId} className={editorStyles.paramLabel}>
                {t.transform.perspFilterLabel}
              </label>
              <select
                id={filterId}
                className={editorStyles.capSelect}
                value={filter}
                onChange={(e) => setFilter(e.target.value as 'lanczos3' | 'bilinear')}
              >
                {LIQUIFY_FILTERS.map((f) => (
                  <option key={f} value={f}>
                    {t.transform.perspFilters[f]}
                  </option>
                ))}
              </select>
            </div>

            <div className={styles.liquifyResetFooter}>
              <span className={editorStyles.paramLabel}>{t.transform.liquifyResetLabel}</span>
              <button
                type="button"
                className={editorStyles.resetBtn}
                disabled={!canReset}
                onClick={() => {
                  if (resetLiquifyForCurrentTarget()) {
                    closePopover(false);
                  }
                }}
              >
                {t.transform.liquifyResetAll}
              </button>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
