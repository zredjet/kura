import {
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';

import { CloseIcon } from '../../../components/icons/CloseIcon';
import { editor } from '../../../i18n/ja/editor';
import type { EditColorSpaceDto } from '../../../ipc/edit';
import { formatCount } from '../../../lib/format';
import { isImeKey } from '../../../lib/ime';
import { type GradientStop, sampleGradientStop16 } from '../../../lib/paint';
import editorStyles from '../Editor.module.css';
import styles from './ToolCapsule.module.css';
import { NumberInput } from '../ParamFields';
import { cssColor } from './color';
import { isGrayFormat, targetPixelFormat, useImageStore } from './imageStore';
import { GRADIENT_MAX_STOPS, GRADIENT_MIN_STOPS, useToolStore } from './toolStore';

const t = editor;

const EDGE_GAP = 8;
const POPOVER_GAP = 8;
const GRAD_POP_W = 316;
const GRAD_POP_H = 304;

interface TrackedStop {
  id: number;
  pos: number;
  color: [number, number, number, number];
}

function clampInt(v: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, Math.round(Number.isFinite(v) ? v : lo)));
}

function rgbToHex6(rgba: readonly [number, number, number, number]): string {
  const h = (n: number) => clampInt(n, 0, 255).toString(16).padStart(2, '0');
  return `#${h(rgba[0])}${h(rgba[1])}${h(rgba[2])}`;
}

function parseHex6(hex: string): [number, number, number] | null {
  const m = hex.trim().match(/^#?([0-9a-f]{6})$/i);
  if (!m) return null;
  const s = m[1]!;
  return [parseInt(s.slice(0, 2), 16), parseInt(s.slice(2, 4), 16), parseInt(s.slice(4, 6), 16)];
}

/** グラデーションバーの CSS `linear-gradient(...)` を組む（Display P3 補間空間対応）。 */
export function gradientCssBar(
  stops: readonly GradientStop[],
  colorSpace: EditColorSpaceDto,
): string {
  const dir = colorSpace === 'display-p3' ? 'in display-p3 to right' : 'to right';
  const sorted = [...stops].sort((a, b) => a.pos - b.pos);
  const parts = sorted.map(
    (s) => `${cssColor(s.color, colorSpace)} ${((s.pos / 65_535) * 100).toFixed(2)}%`,
  );
  return `linear-gradient(${dir}, ${parts.join(', ')})`;
}

/** 既存ストップ列の中で最も広い区間の中点（0..=65535）を求める（キーボード追加用）。 */
function largestGapMidpoint(stops: readonly { pos: number }[]): number {
  if (stops.length < 2) return 32_768;
  const sorted = [...stops].sort((a, b) => a.pos - b.pos);
  let bestGap = -1;
  let bestMid = 32_768;
  for (let i = 0; i < sorted.length - 1; i++) {
    const a = sorted[i]!.pos;
    const b = sorted[i + 1]!.pos;
    const gap = b - a;
    if (gap > bestGap) {
      bestGap = gap;
      bestMid = Math.round((a + b) / 2);
    }
  }
  return clampInt(bestMid, 0, 65_535);
}

function clampAboveAnchor(anchor: DOMRect, w: number, h: number): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(
    EDGE_GAP,
    Math.min(anchor.left + anchor.width / 2 - w / 2, vw - w - EDGE_GAP),
  );
  const above = anchor.top - h - POPOVER_GAP;
  const top = above >= EDGE_GAP ? above : Math.min(vh - h - EDGE_GAP, anchor.bottom + POPOVER_GAP);
  return { left, top: Math.max(EDGE_GAP, top) };
}

/**
 * グラデーションのミニバーボタンとストップ編集ポップオーバー（M23 段 5）。
 *
 * - バーボタンクリック／キーボード追加（`2..=32` 点）、ピン横ドラッグ移動、削除（2 点未満不可）、
 *   反転、3 種プリセット（前景色→透明／前景色→白黒／虹）を備える。
 * - 各ストップに安定 `id` を振ることで、ピン横ドラッグや色／不透明度 `oninput` 中に
 *   DOM が再構築されて操作が途切れる事故を完全に防ぎ、`pointercancel`／`blur`／閉鎖／アンマウント時に
 *   `window` リスナを確実に解放する。
 */
export function GradientStopPopover() {
  const storeStops = useToolStore((s) => s.gradientStops);
  const fgColor = useToolStore((s) => s.color);
  const setGradientStops = useToolStore((s) => s.setGradientStops);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const colorSpace = view?.colorSpace ?? 'srgb';
  const grayTarget = isGrayFormat(targetPixelFormat(view, selectedLayerId));

  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const nextIdRef = useRef(1);
  const [tracked, setTracked] = useState<TrackedStop[]>([]);
  const trackedRef = useRef<TrackedStop[]>(tracked);
  const [selectedId, setSelectedId] = useState<number>(0);

  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const barRef = useRef<HTMLButtonElement>(null);
  const dragCleanupRef = useRef<(() => void) | null>(null);
  const colorInputId = useId();
  const posInputId = useId();
  const alphaInputId = useId();

  const stopPinDrag = useCallback(() => {
    if (dragCleanupRef.current) {
      dragCleanupRef.current();
      dragCleanupRef.current = null;
    }
  }, []);

  const syncToStore = useCallback(
    (list: readonly TrackedStop[]) => {
      const sorted: GradientStop[] = [...list]
        .sort((a, b) => a.pos - b.pos)
        .map((s) => ({ pos: s.pos, color: [s.color[0], s.color[1], s.color[2], s.color[3]] }));
      setGradientStops(sorted);
    },
    [setGradientStops],
  );

  const applyTracked = useCallback(
    (next: TrackedStop[], syncStore = true) => {
      trackedRef.current = next;
      setTracked(next);
      if (syncStore) syncToStore(next);
    },
    [syncToStore],
  );

  const hydrateFromStops = useCallback((stops: readonly GradientStop[], selectIndex = 0) => {
    const next: TrackedStop[] = stops.map((s) => ({
      id: nextIdRef.current++,
      pos: s.pos,
      color: [s.color[0], s.color[1], s.color[2], s.color[3]],
    }));
    trackedRef.current = next;
    setTracked(next);
    const chosen = next[Math.min(Math.max(0, selectIndex), next.length - 1)];
    setSelectedId(chosen?.id ?? 0);
  }, []);

  const closePopover = useCallback(
    (restoreFocus: boolean) => {
      stopPinDrag();
      setOpen(false);
      if (restoreFocus) btnRef.current?.focus();
    },
    [stopPinDrag],
  );

  useEffect(() => stopPinDrag, [stopPinDrag]);

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), GRAD_POP_W, GRAD_POP_H));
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
        setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), GRAD_POP_W, GRAD_POP_H));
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

  const toggleOpen = () => {
    if (open) {
      closePopover(false);
    } else {
      hydrateFromStops(useToolStore.getState().gradientStops, 0);
      setOpen(true);
    }
  };

  const addStopAt = (targetPos: number) => {
    const cur = trackedRef.current;
    if (cur.length >= GRADIENT_MAX_STOPS) return;
    const clampedPos = clampInt(targetPos, 0, 65_535);
    const sortedForSample: GradientStop[] = [...cur]
      .sort((a, b) => a.pos - b.pos)
      .map((s) => ({ pos: s.pos, color: s.color }));
    const c16 = sampleGradientStop16(sortedForSample, clampedPos);
    const sampled: [number, number, number, number] = [
      Math.floor((c16[0] + 128) / 257),
      Math.floor((c16[1] + 128) / 257),
      Math.floor((c16[2] + 128) / 257),
      Math.floor((c16[3] + 128) / 257),
    ];
    const created: TrackedStop = { id: nextIdRef.current++, pos: clampedPos, color: sampled };
    const next = [...cur, created];
    setSelectedId(created.id);
    applyTracked(next);
  };

  const onBarClick = (e: ReactMouseEvent<HTMLButtonElement>) => {
    if (tracked.length >= GRADIENT_MAX_STOPS) return;
    const rect = e.currentTarget.getBoundingClientRect();
    // キーボード（Enter/Space）による押下時は最も広い区間の中点へ追加
    if (e.detail === 0 || rect.width <= 0) {
      addStopAt(largestGapMidpoint(tracked));
      return;
    }
    const frac = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
    addStopAt(Math.round(frac * 65_535));
  };

  const startPinDrag = (stopId: number, e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0) return;
    stopPinDrag();
    setSelectedId(stopId);
    const bar = barRef.current;
    if (!bar) return;
    const rect = bar.getBoundingClientRect();
    if (rect.width <= 0) return;

    const onMove = (me: PointerEvent) => {
      const frac = Math.min(1, Math.max(0, (me.clientX - rect.left) / rect.width));
      const nextPos = clampInt(frac * 65_535, 0, 65_535);
      const next = trackedRef.current.map((s) => (s.id === stopId ? { ...s, pos: nextPos } : s));
      applyTracked(next);
    };
    const onEnd = () => {
      stopPinDrag();
    };
    dragCleanupRef.current = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onEnd);
      window.removeEventListener('pointercancel', onEnd);
      window.removeEventListener('blur', onEnd);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onEnd);
    window.addEventListener('pointercancel', onEnd);
    window.addEventListener('blur', onEnd);
  };

  const activeStop = tracked.find((s) => s.id === selectedId) ?? tracked[0] ?? null;

  const updateActiveColorHex = (hex: string) => {
    if (!activeStop) return;
    const rgb = parseHex6(hex);
    if (!rgb) return;
    const targetId = activeStop.id;
    const next = trackedRef.current.map((s) =>
      s.id === targetId
        ? { ...s, color: [rgb[0], rgb[1], rgb[2], s.color[3]] as [number, number, number, number] }
        : s,
    );
    applyTracked(next);
  };

  const updateActiveAlphaPct = (pct: number) => {
    if (!activeStop) return;
    const a = clampInt((clampInt(pct, 0, 100) / 100) * 255, 0, 255);
    const targetId = activeStop.id;
    const next = trackedRef.current.map((s) =>
      s.id === targetId
        ? {
            ...s,
            color: [s.color[0], s.color[1], s.color[2], a] as [number, number, number, number],
          }
        : s,
    );
    applyTracked(next);
  };

  const updateActivePosPct = (pct: number) => {
    if (!activeStop) return;
    const nextPos = clampInt((clampInt(pct, 0, 100) / 100) * 65_535, 0, 65_535);
    const targetId = activeStop.id;
    const next = trackedRef.current.map((s) => (s.id === targetId ? { ...s, pos: nextPos } : s));
    applyTracked(next);
  };

  const deleteActiveStop = () => {
    if (!activeStop || trackedRef.current.length <= GRADIENT_MIN_STOPS) return;
    stopPinDrag();
    const cur = trackedRef.current;
    const idx = cur.findIndex((s) => s.id === activeStop.id);
    const next = cur.filter((s) => s.id !== activeStop.id);
    const fallback = next[Math.max(0, idx - 1)] ?? next[0];
    setSelectedId(fallback?.id ?? 0);
    applyTracked(next);
  };

  const reverseStops = () => {
    stopPinDrag();
    // 順序も反転させることで、同位置ハードステップの左右並びも鏡像に保つ
    const next = [...trackedRef.current].reverse().map((s) => ({ ...s, pos: 65_535 - s.pos }));
    applyTracked(next);
  };

  const applyPreset = (kind: 'fgTrans' | 'fgBw' | 'rainbow') => {
    stopPinDrag();
    const [r, g, b] = fgColor.rgba;
    let nextStops: GradientStop[];
    if (kind === 'fgTrans') {
      nextStops = [
        { pos: 0, color: [r, g, b, 255] },
        { pos: 65_535, color: [r, g, b, 0] },
      ];
    } else if (kind === 'fgBw') {
      nextStops = [
        { pos: 0, color: [r, g, b, 255] },
        { pos: 32_768, color: [255, 255, 255, 255] },
        { pos: 65_535, color: [0, 0, 0, 255] },
      ];
    } else {
      nextStops = [
        { pos: 0, color: [232, 91, 91, 255] },
        { pos: 16_384, color: [240, 185, 84, 255] },
        { pos: 32_768, color: [88, 194, 125, 255] },
        { pos: 49_152, color: [90, 155, 255, 255] },
        { pos: 65_535, color: [196, 155, 255, 255] },
      ];
    }
    hydrateFromStops(nextStops, 0);
    setGradientStops(nextStops);
  };

  const barGradient = gradientCssBar(open ? tracked : storeStops, colorSpace);
  const activeAlphaPct = activeStop ? Math.round((activeStop.color[3] / 255) * 100) : 100;
  const activePosPct = activeStop ? Math.round((activeStop.pos / 65_535) * 100) : 0;
  const sortedForAria = [...tracked].sort((a, b) => a.pos - b.pos);

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={`${styles.gradMiniBtn} ${styles.checkerFill}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={t.brush.gradientBarLabel}
        title={t.brush.gradientBarLabel}
        onClick={toggleOpen}
      >
        <span className={styles.gradMiniFill} style={{ background: barGradient }} />
      </button>
      {open &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={styles.gradPopover}
            data-popover="true"
            role="dialog"
            aria-label={t.brush.gradientPopoverTitle(formatCount(tracked.length))}
            style={{ left: pos.left, top: pos.top }}
          >
            <div className={editorStyles.detailHead}>
              <h3 className={editorStyles.popTitle}>
                {t.brush.gradientPopoverTitle(formatCount(tracked.length))}
              </h3>
              <button
                type="button"
                className={editorStyles.iconBtnSm}
                aria-label={t.brush.gradientClose}
                onClick={() => closePopover(true)}
              >
                <CloseIcon size={13} strokeWidth={2} />
              </button>
            </div>
            <div className={styles.gradEditorBarWrap}>
              <button
                ref={barRef}
                type="button"
                className={`${styles.gradEditorBar} ${styles.checkerFill}`}
                aria-label={t.brush.gradientAddBarLabel}
                title={t.brush.gradientAddBarLabel}
                disabled={tracked.length >= GRADIENT_MAX_STOPS}
                onClick={onBarClick}
              >
                <span className={styles.gradEditorBarFill} style={{ background: barGradient }} />
              </button>
              <div className={styles.gradStopPins}>
                {tracked.map((st) => {
                  const pct = (st.pos / 65_535) * 100;
                  const orderIdx = sortedForAria.findIndex((x) => x.id === st.id) + 1;
                  return (
                    <button
                      key={st.id}
                      type="button"
                      className={styles.gradStopPin}
                      data-stop-id={st.id}
                      style={{
                        left: `${pct.toFixed(2)}%`,
                        background: cssColor(st.color, colorSpace),
                      }}
                      aria-label={t.brush.gradientStopLabel(
                        String(orderIdx),
                        String(Math.round(pct)),
                      )}
                      aria-pressed={activeStop?.id === st.id}
                      onClick={() => setSelectedId(st.id)}
                      onPointerDown={(e) => startPinDrag(st.id, e)}
                    />
                  );
                })}
              </div>
            </div>
            {activeStop && (
              <>
                <div className={styles.gradStopRow}>
                  <label htmlFor={colorInputId} className={editorStyles.paramLabel}>
                    {t.brush.gradientStopColor}
                  </label>
                  <input
                    id={colorInputId}
                    type="color"
                    className={styles.colorNative}
                    aria-label={t.brush.gradientStopColor}
                    value={rgbToHex6(activeStop.color)}
                    onChange={(e) => updateActiveColorHex(e.target.value)}
                  />
                  <label htmlFor={posInputId} className={editorStyles.paramLabel}>
                    {t.brush.gradientStopPos}
                  </label>
                  <NumberInput
                    id={posInputId}
                    className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                    value={activePosPct}
                    min={0}
                    max={100}
                    onValue={updateActivePosPct}
                    onSeal={() => undefined}
                  />
                  <span className={editorStyles.paramUnit}>%</span>
                  <button
                    type="button"
                    className={`${editorStyles.smallBtn} ${editorStyles.smallBtnDanger}`}
                    disabled={tracked.length <= GRADIENT_MIN_STOPS}
                    onClick={deleteActiveStop}
                  >
                    {t.brush.gradientDeleteStop}
                  </button>
                </div>
                <div className={editorStyles.paramRow}>
                  <label htmlFor={alphaInputId} className={editorStyles.paramLabel}>
                    {t.brush.gradientStopAlpha}
                  </label>
                  <div className={editorStyles.paramControls}>
                    <input
                      type="range"
                      className={editorStyles.paramSlider}
                      aria-label={t.brush.gradientStopAlpha}
                      min={0}
                      max={100}
                      step={1}
                      value={activeAlphaPct}
                      onChange={(e) => {
                        const v = Number(e.target.value);
                        if (Number.isFinite(v)) updateActiveAlphaPct(v);
                      }}
                    />
                    <NumberInput
                      id={alphaInputId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={activeAlphaPct}
                      min={0}
                      max={100}
                      onValue={updateActiveAlphaPct}
                      onSeal={() => undefined}
                    />
                    <span className={editorStyles.paramUnit}>%</span>
                  </div>
                </div>
              </>
            )}
            <div className={styles.gradPresetRow}>
              <button
                type="button"
                className={editorStyles.smallBtn}
                disabled={tracked.length >= GRADIENT_MAX_STOPS}
                onClick={() => addStopAt(largestGapMidpoint(tracked))}
              >
                {t.brush.gradientAddButton}
              </button>
              <button
                type="button"
                className={editorStyles.smallBtn}
                onClick={() => applyPreset('fgTrans')}
              >
                {t.brush.gradientPresets.fgTrans}
              </button>
              <button
                type="button"
                className={editorStyles.smallBtn}
                onClick={() => applyPreset('fgBw')}
              >
                {t.brush.gradientPresets.fgBw}
              </button>
              <button
                type="button"
                className={editorStyles.smallBtn}
                disabled={grayTarget}
                title={grayTarget ? t.brush.grayChromaticGradientUnavailable : undefined}
                onClick={() => applyPreset('rainbow')}
              >
                {t.brush.gradientPresets.rainbow}
              </button>
              <button type="button" className={editorStyles.smallBtn} onClick={reverseStops}>
                {t.brush.gradientReverse}
              </button>
            </div>
            <p className={editorStyles.note}>{t.brush.gradientHelp}</p>
          </div>,
          document.body,
        )}
    </>
  );
}
