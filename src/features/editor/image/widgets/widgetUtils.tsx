import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';

import type { EditHistogramDto } from '../../../../ipc/edit';
import editorStyles from '../../Editor.module.css';
import { useEditorStore } from '../../editorStore';
import { NumberInput } from '../../ParamFields';
import { type ParamGesture, registerParamDrag, unregisterParamDrag } from '../../paramSend';
import styles from './Widgets.module.css';

/**
 * CSS カスタムプロパティから Canvas 2D で描画可能な色文字列へ解決するリーダーを作る。
 * `color-mix(..., var(...))` 等の式を Canvas 2D へそのまま渡すと黒にフォールバックするため、
 * `WaveStage.tsx` と同じく非表示の probe `<span>` に `color: var(--token)` を適用して
 * ブラウザ解決済みの `rgb(...)` / `rgba(...)` を読む（JSDOM 等で未解決時のみ `getPropertyValue` へフォールバック）。
 */
function createColorResolver(el: Element): { read: (name: string) => string; dispose: () => void } {
  const doc = el.ownerDocument;
  const host = el.parentElement ?? doc?.body ?? null;
  let probe: HTMLSpanElement | null = null;
  if (doc && host) {
    probe = doc.createElement('span');
    probe.style.display = 'none';
    host.appendChild(probe);
  }
  const read = (name: string): string => {
    if (probe) {
      probe.style.color = '';
      probe.style.color = `var(${name})`;
      if (probe.style.color) {
        const resolved = getComputedStyle(probe).color.trim();
        if (resolved && !resolved.includes('var(') && !resolved.includes('color-mix(')) {
          return resolved;
        }
      }
    }
    const raw = getComputedStyle(el).getPropertyValue(name).trim();
    if (raw && !raw.includes('var(') && !raw.includes('color-mix(')) return raw;
    return '';
  };
  const dispose = () => {
    probe?.remove();
    probe = null;
  };
  return { read, dispose };
}

/**
 * CSS カスタムプロパティから Canvas 2D 用の描画色を解決する（ハードコード色禁止の規則に準拠。C1）。
 */
export function readCssColor(el: Element, name: string): string {
  const resolver = createColorResolver(el);
  try {
    return resolver.read(name);
  } finally {
    resolver.dispose();
  }
}

export type HistogramDrawMode = 'rgb' | 'luma' | 'bg';
export type HistogramChannel = 'master' | 'red' | 'green' | 'blue';

/**
 * 256 ビンのヒストグラムを Canvas 2D へ描く（端スパイクによる押し潰し防止で 1..254 の最大値基準、
 * 内部ビンがすべて 0 のときは 0..255 にフォールバック）。すべての色は CSS 変数から解決する。
 */
export function drawHistogramCanvas(
  canvas: HTMLCanvasElement,
  hist: EditHistogramDto | null,
  mode: HistogramDrawMode,
  channel: HistogramChannel = 'master',
): void {
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);

  const resolver = createColorResolver(canvas);
  try {
    // 25% 刻みの薄い補助線
    const gridColor = resolver.read('--stroke-1');
    if (gridColor) {
      ctx.strokeStyle = gridColor;
      ctx.lineWidth = 1;
      for (const f of [0.25, 0.5, 0.75]) {
        const x = Math.round(w * f) + 0.5;
        ctx.beginPath();
        ctx.moveTo(x, 0);
        ctx.lineTo(x, h);
        ctx.stroke();
      }
    }

    if (!hist || hist.count <= 0) return;

    const scanBins =
      mode === 'luma'
        ? [hist.y]
        : mode === 'bg'
          ? [
              channel === 'red'
                ? hist.r
                : channel === 'green'
                  ? hist.g
                  : channel === 'blue'
                    ? hist.b
                    : hist.y,
            ]
          : [hist.r, hist.g, hist.b];

    let peak = 0;
    for (const arr of scanBins) {
      for (let i = 1; i < 255; i++) {
        const v = arr[i] ?? 0;
        if (v > peak) peak = v;
      }
    }
    if (peak <= 0) {
      for (const arr of scanBins) {
        for (let i = 0; i < 256; i++) {
          const v = arr[i] ?? 0;
          if (v > peak) peak = v;
        }
      }
    }
    if (peak <= 0) return;
    peak *= 1.08;

    const plot = (arr: readonly number[], fillVar: string, strokeVar?: string) => {
      const fill = resolver.read(fillVar);
      const stroke = strokeVar ? resolver.read(strokeVar) : '';
      ctx.beginPath();
      ctx.moveTo(0, h);
      for (let i = 0; i < 256; i++) {
        const x = (i / 255) * w;
        const frac = Math.min(1, Math.max(0, (arr[i] ?? 0) / peak));
        const y = h - frac * (h - 4);
        ctx.lineTo(x, y);
      }
      ctx.lineTo(w, h);
      ctx.closePath();
      if (fill) {
        ctx.fillStyle = fill;
        ctx.fill();
      }
      if (stroke) {
        ctx.beginPath();
        for (let i = 0; i < 256; i++) {
          const x = (i / 255) * w;
          const frac = Math.min(1, Math.max(0, (arr[i] ?? 0) / peak));
          const y = h - frac * (h - 4);
          if (i === 0) ctx.moveTo(x, y);
          else ctx.lineTo(x, y);
        }
        ctx.strokeStyle = stroke;
        ctx.lineWidth = 1.25;
        ctx.stroke();
      }
    };

    if (mode === 'luma') {
      plot(hist.y, '--hist-y-fill', '--hist-y');
    } else if (mode === 'bg') {
      const arr =
        channel === 'red'
          ? hist.r
          : channel === 'green'
            ? hist.g
            : channel === 'blue'
              ? hist.b
              : hist.y;
      const fillVar =
        channel === 'red'
          ? '--hist-r-fill'
          : channel === 'green'
            ? '--hist-g-fill'
            : channel === 'blue'
              ? '--hist-b-fill'
              : '--hist-bg';
      plot(arr, fillVar);
    } else {
      plot(hist.r, '--hist-r-fill', '--hist-r');
      plot(hist.g, '--hist-g-fill', '--hist-g');
      plot(hist.b, '--hist-b-fill', '--hist-b');
    }
  } finally {
    resolver.dispose();
  }
}

/**
 * 応答待ちの間だけローカル値を保持し、文書の値が追いつくか `acked >= ticket` になったら手放すフック。
 */
export function useWidgetPending<T>(
  current: T,
  same: (a: T, b: T) => boolean = Object.is,
): [T, (v: T | null, ticket?: number | null) => void] {
  const acked = useEditorStore((s) => s.acked);
  const [pending, setPending] = useState<{ v: T; ticket: number | null } | null>(null);
  if (
    pending &&
    (same(pending.v, current) || (pending.ticket !== null && acked >= pending.ticket))
  ) {
    setPending(null);
  }
  const set = useCallback(
    (v: T | null, ticket: number | null = null) =>
      setPending(v === null ? null : { v, ticket: ticket ?? null }),
    [],
  );
  return [pending ? pending.v : current, set];
}

export type WidgetSend = (gesture: ParamGesture) => number | null;

/**
 * 専用調整部品共通のスライダー＋数値入力（色付きトラック対応・`cancelParamDrag` 統合済み）。
 * ドラッグ中 `preview` → 離し `release`、Escape / pointercancel / アンマウントで `cancel` のみ送信し
 * 後続の `release` / `seal` を一切送らない。
 */
export function GradientSliderRow({
  label,
  leftLabel,
  rightLabel,
  value,
  min,
  max,
  step = 1,
  integer = false,
  unit,
  trackClass,
  centerTick = false,
  send,
  onDragChange,
}: {
  label: string;
  leftLabel?: string;
  rightLabel?: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  integer?: boolean;
  unit?: string;
  trackClass?: string;
  centerTick?: boolean;
  send: WidgetSend;
  onDragChange?: (dragging: boolean) => void;
}) {
  const id = useId();
  const [shown, setPending] = useWidgetPending<number>(value);
  const sliderRef = useRef<HTMLInputElement>(null);
  const drag = useRef<{
    pointerId: number;
    sent: boolean;
    ended: false | 'cancel' | 'release';
    detach: () => void;
  } | null>(null);
  const dirty = useRef(false);
  const sendRef = useRef(send);
  const valueRef = useRef(value);
  const shownRef = useRef(shown);
  const onDragRef = useRef(onDragChange);
  const finishDragRef = useRef<(cancel: boolean, releasePointer: boolean) => void>(() => undefined);
  const cancelMine = useRef(() => finishDragRef.current(true, false));

  const finishDrag = useCallback(
    (cancel: boolean, releasePointer: boolean) => {
      const d = drag.current;
      if (!d) return;
      unregisterParamDrag(cancelMine.current);
      if (!d.ended) {
        d.ended = cancel ? 'cancel' : 'release';
        onDragRef.current?.(false);
        if (d.sent) {
          sendRef.current(cancel ? { kind: 'cancel' } : { kind: 'release' });
          if (cancel) {
            setPending(null);
            if (sliderRef.current) sliderRef.current.value = String(valueRef.current);
          }
        }
      }
      if (releasePointer) {
        drag.current = null;
        d.detach();
      }
    },
    [setPending],
  );

  useLayoutEffect(() => {
    sendRef.current = send;
    valueRef.current = value;
    shownRef.current = shown;
    onDragRef.current = onDragChange;
    finishDragRef.current = finishDrag;
  });

  useEffect(
    () => () => {
      finishDragRef.current(true, true);
      if (dirty.current) {
        dirty.current = false;
        sendRef.current({ kind: 'seal' });
      }
    },
    [],
  );

  const clampVal = (v: number): number => {
    const out = integer ? Math.round(v) : v;
    return Math.min(max, Math.max(min, out));
  };

  return (
    <div className={styles.sliderBlock}>
      <div className={styles.sliderHead}>
        {leftLabel && rightLabel ? (
          <>
            <span>{leftLabel}</span>
            <label htmlFor={id} className={styles.sliderHeadLabel}>
              {label}
            </label>
            <span>{rightLabel}</span>
          </>
        ) : (
          <label htmlFor={id} className={styles.sliderHeadLabel}>
            {label}
          </label>
        )}
      </div>
      <div className={styles.sliderRow}>
        <div className={styles.trackWrap}>
          <span
            className={trackClass ? `${styles.trackBar} ${trackClass}` : styles.trackBar}
            aria-hidden="true"
          />
          {centerTick && <span className={styles.trackCenter} aria-hidden="true" />}
          <input
            ref={sliderRef}
            type="range"
            className={styles.trackRange}
            aria-label={label}
            min={min}
            max={max}
            step={step}
            value={shown}
            onPointerDown={(e) => {
              if (e.button !== 0 || e.ctrlKey) return;
              if (drag.current) {
                if (!drag.current.ended) return;
                finishDrag(false, true);
              }
              const pointerId = e.pointerId;
              const onUp = (ev: PointerEvent) => {
                if (ev.pointerId === pointerId) finishDragRef.current(false, true);
              };
              const onCancel = (ev: PointerEvent) => {
                if (ev.pointerId === pointerId) finishDragRef.current(true, true);
              };
              const onWindowBlur = () => finishDragRef.current(false, true);
              window.addEventListener('pointerup', onUp, true);
              window.addEventListener('pointercancel', onCancel, true);
              window.addEventListener('blur', onWindowBlur);
              const detach = () => {
                window.removeEventListener('pointerup', onUp, true);
                window.removeEventListener('pointercancel', onCancel, true);
                window.removeEventListener('blur', onWindowBlur);
              };
              drag.current = { pointerId, sent: false, ended: false, detach };
              registerParamDrag(cancelMine.current);
              onDragRef.current?.(true);
            }}
            onFocus={() => {
              if (drag.current?.ended) finishDrag(false, true);
            }}
            onKeyDown={(e) => {
              if (drag.current?.ended && e.key !== 'Escape') finishDrag(false, true);
            }}
            onChange={(e) => {
              const d = drag.current;
              if (d?.ended) {
                const fallback =
                  d.ended === 'cancel' && d.sent ? valueRef.current : shownRef.current;
                e.currentTarget.value = String(fallback);
                return;
              }
              const raw = Number(e.target.value);
              if (!Number.isFinite(raw)) return;
              const v = clampVal(raw);
              if (d) {
                if (dirty.current) {
                  dirty.current = false;
                  send({ kind: 'seal' });
                }
                d.sent = true;
                setPending(v, send({ kind: 'drag', value: v }));
              } else {
                dirty.current = true;
                setPending(v, send({ kind: 'nudge', value: v }));
              }
            }}
            onBlur={() => {
              finishDrag(false, false);
              if (dirty.current) {
                dirty.current = false;
                send({ kind: 'seal' });
              }
            }}
          />
        </div>
        <NumberInput
          id={id}
          className={editorStyles.paramNumber}
          value={shown}
          min={min}
          max={max}
          step={step}
          integer={integer}
          onValue={(v) => setPending(v, send({ kind: 'nudge', value: v }))}
          onSeal={() => send({ kind: 'seal' })}
        />
        {unit && <span className={styles.unitLabel}>{unit}</span>}
      </div>
    </div>
  );
}
