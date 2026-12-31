import { useEffect, useLayoutEffect, useRef, useState } from 'react';

import styles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import { registerParamDrag, unregisterParamDrag } from '../paramSend';

export interface TextRangeSliderProps {
  ariaLabel: string;
  value: number;
  min: number;
  max: number;
  step: number;
  disabled?: boolean;
  /** 対象識別子（レイヤー ID または null）。変化時にドラッグを安全終了する。 */
  scopeKey: number | string | null;
  /** ドラッグ中のライブプレビュー送信。 */
  onPreview: (v: number) => void;
  /** ポインタ離上／blur 確定（送出した操作チケットを返す。インライン編集／既定値更新は null）。 */
  onCommit: (v: number) => number | null;
  /** キーボード操作による連続 `merge` 更新（操作チケットを返す。非レイヤー時は null）。 */
  onMerge: (v: number) => number | null;
  /** `Escape` / `pointercancel` / 強制中断時のキャンセル処理（ドラッグ開始時の値を渡す）。 */
  onCancel: (startValue: number) => void;
  /** キーボード `merge` 終了時の `seal`。 */
  onSeal: () => void;
  /** ドラッグ中／確定待ちの最新値を親へ通知する（横の数値表示・単位表示同期用）。 */
  onShownChange?: (shownValue: number | null) => void;
}

/**
 * 文字パラメータ共通レンジスライダー（M25 段 5。`LayerOpacityControl` 同型の堅牢なドラッグ制御）。
 *
 * - ポインタドラッグ中は `window` の `pointerup`/`pointercancel`/`blur` を capture 捕捉し、`registerParamDrag` で
 *   `Escape` キャンセルを優先受領する（親ポップオーバーや L4 編集パネルごと閉じない）。
 * - 実際に値が動いた（`sent === true`）ときのみ `onCommit` / `onCancel` を発火し、枠外離しやアンマウントでも
 *   未確定プレビュー・未封印 `merge` を残さない。
 */
export function TextRangeSlider({
  ariaLabel,
  value,
  min,
  max,
  step,
  disabled = false,
  scopeKey,
  onPreview,
  onCommit,
  onMerge,
  onCancel,
  onSeal,
  onShownChange,
}: TextRangeSliderProps) {
  const acked = useEditorStore((s) => s.acked);
  const clampedValue = Math.min(max, Math.max(min, value));

  const [pending, setPending] = useState<
    | { kind: 'dragging'; scope: number | string | null; val: number }
    | { kind: 'committing'; scope: number | string | null; val: number; ticket: number }
    | null
  >(null);

  if (
    pending &&
    (pending.scope !== scopeKey ||
      (pending.kind === 'committing' &&
        (Object.is(pending.val, clampedValue) || acked >= pending.ticket)))
  ) {
    setPending(null);
  }

  const shown = pending && pending.scope === scopeKey ? pending.val : clampedValue;

  const sliderRef = useRef<HTMLInputElement>(null);
  const drag = useRef<{
    pointerId: number;
    scope: number | string | null;
    startValue: number;
    sent: boolean;
    ended: false | 'cancel' | 'release';
    detach: () => void;
  } | null>(null);
  const dirty = useRef(false);
  const scopeRef = useRef(scopeKey);
  const committedRef = useRef(clampedValue);
  const shownRef = useRef(shown);
  const callbacksRef = useRef({
    onPreview,
    onCommit,
    onMerge,
    onCancel,
    onSeal,
    onShownChange,
  });
  const finishDragRef = useRef<(cancel: boolean, releasePointer: boolean) => void>(() => undefined);
  const cancelMine = useRef(() => finishDragRef.current(true, false));

  const finishDrag = (cancel: boolean, releasePointer: boolean) => {
    const d = drag.current;
    if (!d) return;
    unregisterParamDrag(cancelMine.current);
    if (!d.ended) {
      d.ended = cancel ? 'cancel' : 'release';
      if (d.sent) {
        if (cancel) {
          callbacksRef.current.onCancel(d.startValue);
          setPending(null);
          callbacksRef.current.onShownChange?.(null);
          if (sliderRef.current) sliderRef.current.value = String(d.startValue);
        } else {
          const nextVal = shownRef.current;
          const ticket = callbacksRef.current.onCommit(nextVal);
          setPending(
            ticket !== null ? { kind: 'committing', scope: d.scope, val: nextVal, ticket } : null,
          );
          if (ticket === null) callbacksRef.current.onShownChange?.(null);
        }
      } else {
        setPending(null);
        callbacksRef.current.onShownChange?.(null);
      }
    }
    if (releasePointer) {
      drag.current = null;
      d.detach();
    }
  };

  useLayoutEffect(() => {
    scopeRef.current = scopeKey;
    committedRef.current = clampedValue;
    shownRef.current = shown;
    callbacksRef.current = {
      onPreview,
      onCommit,
      onMerge,
      onCancel,
      onSeal,
      onShownChange,
    };
    finishDragRef.current = finishDrag;
  });

  useEffect(() => {
    onShownChange?.(pending && pending.scope === scopeKey ? pending.val : null);
  }, [pending, scopeKey, onShownChange]);

  useEffect(
    () => () => {
      finishDragRef.current(true, true);
      if (dirty.current) {
        dirty.current = false;
        callbacksRef.current.onSeal();
      }
    },
    [scopeKey, disabled],
  );

  return (
    <input
      ref={sliderRef}
      type="range"
      className={styles.paramSlider}
      aria-label={ariaLabel}
      min={min}
      max={max}
      step={step}
      value={shown}
      disabled={disabled}
      onPointerDown={(e) => {
        if (e.button !== 0 || e.ctrlKey || disabled) return;
        if (drag.current) {
          if (!drag.current.ended) return;
          finishDrag(false, true);
        }
        const pointerId = e.pointerId;
        const onUp = (ev: PointerEvent) => {
          if (ev.pointerId === pointerId) finishDragRef.current(false, true);
        };
        const onCancelEv = (ev: PointerEvent) => {
          if (ev.pointerId === pointerId) finishDragRef.current(true, true);
        };
        const onWindowBlur = () => finishDragRef.current(false, true);
        window.addEventListener('pointerup', onUp, true);
        window.addEventListener('pointercancel', onCancelEv, true);
        window.addEventListener('blur', onWindowBlur);
        const detach = () => {
          window.removeEventListener('pointerup', onUp, true);
          window.removeEventListener('pointercancel', onCancelEv, true);
          window.removeEventListener('blur', onWindowBlur);
        };
        drag.current = {
          pointerId,
          scope: scopeKey,
          startValue: committedRef.current,
          sent: false,
          ended: false,
          detach,
        };
        registerParamDrag(cancelMine.current);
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
          const fallback = d.ended === 'cancel' && d.sent ? d.startValue : shownRef.current;
          e.currentTarget.value = String(fallback);
          return;
        }
        const raw = Number(e.target.value);
        if (!Number.isFinite(raw)) return;
        const nextVal = Math.min(max, Math.max(min, raw));
        if (d) {
          if (d.scope !== scopeRef.current) {
            finishDrag(true, true);
            return;
          }
          if (dirty.current) {
            dirty.current = false;
            callbacksRef.current.onSeal();
          }
          d.sent = true;
          shownRef.current = nextVal;
          setPending({ kind: 'dragging', scope: scopeRef.current, val: nextVal });
          callbacksRef.current.onPreview(nextVal);
        } else {
          const ticket = callbacksRef.current.onMerge(nextVal);
          if (ticket !== null) {
            dirty.current = true;
            setPending({ kind: 'committing', scope: scopeRef.current, val: nextVal, ticket });
          }
        }
      }}
      onBlur={() => {
        if (dirty.current) {
          dirty.current = false;
          callbacksRef.current.onSeal();
        }
      }}
    />
  );
}
