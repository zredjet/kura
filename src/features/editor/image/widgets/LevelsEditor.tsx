import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';

import { editorCore } from '../../../../i18n/ja/editor/core';
import type { EditNodeDto, JsonValue } from '../../../../ipc/edit';
import { useThemeStore } from '../../../../stores/themeStore';
import { autoAdjustNode, sendParam, useEditorStore } from '../../editorStore';
import { opName, paramsOf } from '../../opsCatalog';
import { NumberInput } from '../../ParamFields';
import { registerParamDrag, unregisterParamDrag } from '../../paramSend';
import { requestNodeHistogram, useImageStore } from '../imageStore';
import styles from './Widgets.module.css';
import { drawHistogramCanvas, useWidgetPending } from './widgetUtils';

const t = editorCore.levelsWidget;

type LevelsChannelKey = 'master' | 'red' | 'green' | 'blue';
const CHANNELS: readonly LevelsChannelKey[] = ['master', 'red', 'green', 'blue'];

export interface LevelsChannelValue {
  inBlack: number;
  inWhite: number;
  gamma: number;
  outBlack: number;
  outWhite: number;
}

const DEFAULT_CHANNEL: LevelsChannelValue = {
  inBlack: 0,
  inWhite: 1,
  gamma: 1,
  outBlack: 0,
  outWhite: 1,
};

/** 入力の黒と白の最小幅（8bit 1 階調 = 1/255。Rust の `MIN_INPUT_SPAN = 0.5/255` を余裕をもって満たす）。 */
const MIN_SPAN = 1 / 255;

export function readLevelsChannel(v: JsonValue | undefined): LevelsChannelValue {
  if (!v || typeof v !== 'object' || Array.isArray(v)) return { ...DEFAULT_CHANNEL };
  const num = (k: keyof LevelsChannelValue, fallback: number): number => {
    const x = v[k];
    return typeof x === 'number' && Number.isFinite(x) ? x : fallback;
  };
  return {
    inBlack: num('inBlack', 0),
    inWhite: num('inWhite', 1),
    gamma: num('gamma', 1),
    outBlack: num('outBlack', 0),
    outWhite: num('outWhite', 1),
  };
}

export function isLevelsChannelIdentity(c: LevelsChannelValue): boolean {
  return (
    c.inBlack === 0 && c.inWhite === 1 && c.gamma === 1 && c.outBlack === 0 && c.outWhite === 1
  );
}

function sameLevels(a: LevelsChannelValue, b: LevelsChannelValue): boolean {
  return (
    a.inBlack === b.inBlack &&
    a.inWhite === b.inWhite &&
    a.gamma === b.gamma &&
    a.outBlack === b.outBlack &&
    a.outWhite === b.outWhite
  );
}

/** ガンマつまみの横位置 `[0, 1]`：`inBlack + (inWhite - inBlack) * 0.5^gamma`。 */
export function gammaHandlePos(c: LevelsChannelValue): number {
  const u = Math.pow(0.5, c.gamma);
  return c.inBlack + (c.inWhite - c.inBlack) * u;
}

/** 横位置 `pos ∈ [0, 1]` からガンマ `[0.10, 10.00]` へ逆算する。 */
export function posToGamma(inBlack: number, inWhite: number, pos: number): number {
  const span = Math.max(MIN_SPAN, inWhite - inBlack);
  const uMin = Math.pow(0.5, 10);
  const uMax = Math.pow(0.5, 0.1);
  const u = Math.min(uMax, Math.max(uMin, (pos - inBlack) / span));
  const raw = Math.log(u) / Math.log(0.5);
  return Math.min(10, Math.max(0.1, Math.round(raw * 100) / 100));
}

/**
 * 1 項目だけを更新する純粋関数（触っていない他 4 項目の `f64` 値を一切再量子化しない：M6）。
 * 出力反転（`outBlack > outWhite`）は許容する。
 */
export function updateLevelsField(
  ch: LevelsChannelValue,
  field: keyof LevelsChannelValue,
  raw: number,
): LevelsChannelValue {
  if (!Number.isFinite(raw)) return ch;
  switch (field) {
    case 'inBlack': {
      const clamped = Math.min(Math.max(0, ch.inWhite - MIN_SPAN), Math.max(0, raw));
      return { ...ch, inBlack: clamped };
    }
    case 'inWhite': {
      const clamped = Math.max(Math.min(1, ch.inBlack + MIN_SPAN), Math.min(1, raw));
      return { ...ch, inWhite: clamped };
    }
    case 'gamma': {
      const clamped = Math.min(10, Math.max(0.1, raw));
      return { ...ch, gamma: clamped };
    }
    case 'outBlack':
      return { ...ch, outBlack: Math.min(1, Math.max(0, raw)) };
    case 'outWhite':
      return { ...ch, outWhite: Math.min(1, Math.max(0, raw)) };
  }
}

/** つまみの上向き三角形 SVG。 */
function HandleTriangle() {
  return (
    <svg width="12" height="14" viewBox="0 0 12 14" aria-hidden="true" focusable="false">
      <path
        d="M6 1L11 12H1L6 1Z"
        fill="currentColor"
        stroke="var(--stroke-kbd)"
        strokeWidth="1.2"
      />
    </svg>
  );
}

/**
 * レベル補正専用部品（`adjust.levels`、M19 段 7）：
 * - 全体／R／G／B タブ（非恒等ドットマーク）＋［自動］（1 枚画像時）
 * - 背景ノード入力ヒストグラム＋入力 3 つまみ（黒・ガンマ `u = 0.5^gamma`・白）＋出力 2 つまみ（反転許容）
 * - 入出力 0–255 整数欄（`inBlack <= inWhite - 1`）＋ガンマ 0.10–10.00 小数欄（他項目 `f64` 非再量子化：M6）
 */
export function LevelsEditor({ node }: { node: EditNodeDto }) {
  const [channel, setChannel] = useState<LevelsChannelKey>('master');
  const themeRevision = useThemeStore((s) => s.themeRevision);
  const open = useEditorStore((s) => s.phase === 'open');
  const sourceKind = useEditorStore((s) => s.source?.kind ?? null);
  const frameCount = useImageStore((s) => s.view?.frames.length ?? 0);
  const viewRev = useImageStore((s) => s.view?.rev);
  const frame = useImageStore((s) => s.frame);
  const nodeHist = useImageStore((s) =>
    s.nodeHistogram?.node === node.id ? s.nodeHistogram : null,
  );

  const params = paramsOf(node);
  const docCh = readLevelsChannel(params[channel]);
  const [shown, setPending] = useWidgetPending<LevelsChannelValue>(docCh, sameLevels);
  const [dragCh, setDragCh] = useState<LevelsChannelValue | null>(null);
  const current = dragCh ?? shown;

  const canvasRef = useRef<HTMLCanvasElement>(null);
  const inTrackRef = useRef<HTMLDivElement>(null);
  const outTrackRef = useRef<HTMLDivElement>(null);

  const inBId = useId();
  const gammaId = useId();
  const inWId = useId();
  const outBId = useId();
  const outWId = useId();

  useEffect(() => {
    if (viewRev !== undefined) void requestNodeHistogram(node.id);
  }, [node.id, viewRev, frame]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    drawHistogramCanvas(canvas, nodeHist, 'bg', channel);
  }, [nodeHist, channel, themeRevision]);

  // ===== つまみドラッグ管理（paramSend.ts の cancelParamDrag に統合） =====
  const dragRef = useRef<{
    pointerId: number;
    field: keyof LevelsChannelValue;
    base: LevelsChannelValue;
    channel: LevelsChannelKey;
    track: HTMLDivElement;
    sent: boolean;
    ended: false | 'cancel' | 'release';
    lastSent: LevelsChannelValue;
    detach: () => void;
  } | null>(null);
  const dirtyNudge = useRef(false);
  const nodeIdRef = useRef(node.id);
  const channelRef = useRef(channel);
  const finishDragRef = useRef<(cancel: boolean, releasePointer: boolean) => void>(() => undefined);
  const cancelMine = useRef(() => finishDragRef.current(true, false));

  const finishDrag = useCallback(
    (cancel: boolean, releasePointer: boolean) => {
      const d = dragRef.current;
      if (!d) return;
      unregisterParamDrag(cancelMine.current);
      if (!d.ended) {
        d.ended = cancel ? 'cancel' : 'release';
        setDragCh(null);
        if (d.sent) {
          if (cancel) {
            sendParam(nodeIdRef.current, d.channel, { kind: 'cancel' });
            setPending(null);
          } else {
            const ticket = sendParam(nodeIdRef.current, d.channel, { kind: 'release' });
            setPending(d.lastSent, ticket);
          }
        }
      }
      if (releasePointer) {
        dragRef.current = null;
        d.detach();
      }
    },
    [setPending],
  );

  useLayoutEffect(() => {
    nodeIdRef.current = node.id;
    channelRef.current = channel;
    finishDragRef.current = finishDrag;
  });

  useEffect(
    () => () => {
      finishDragRef.current(true, true);
      if (dirtyNudge.current) {
        dirtyNudge.current = false;
        sendParam(nodeIdRef.current, channelRef.current, { kind: 'seal' });
      }
    },
    [],
  );

  const flushNudgeSeal = () => {
    if (dirtyNudge.current) {
      dirtyNudge.current = false;
      sendParam(node.id, channel, { kind: 'seal' });
    }
  };

  const startHandleDrag = (
    e: ReactPointerEvent<HTMLElement>,
    field: keyof LevelsChannelValue,
    track: HTMLDivElement | null,
  ) => {
    if (e.button !== 0 || e.ctrlKey || !track) return;
    e.preventDefault();
    e.stopPropagation();
    if (dragRef.current) finishDrag(false, true);
    flushNudgeSeal();
    const pointerId = e.pointerId;
    const base = { ...current };
    const ch = channel;

    const onMove = (ev: PointerEvent) => {
      const d = dragRef.current;
      if (!d || d.ended || ev.pointerId !== d.pointerId) return;
      const r = d.track.getBoundingClientRect();
      if (r.width <= 0) return;
      const pos = Math.min(1, Math.max(0, (ev.clientX - r.left) / r.width));
      const next =
        d.field === 'gamma'
          ? updateLevelsField(d.base, 'gamma', posToGamma(d.base.inBlack, d.base.inWhite, pos))
          : updateLevelsField(d.base, d.field, pos);
      d.sent = true;
      d.lastSent = next;
      setDragCh(next);
      sendParam(nodeIdRef.current, d.channel, { kind: 'drag', value: { ...next } as JsonValue });
    };
    const onUp = (ev: PointerEvent) => {
      if (ev.pointerId === pointerId) finishDragRef.current(false, true);
    };
    const onCancel = (ev: PointerEvent) => {
      if (ev.pointerId === pointerId) finishDragRef.current(true, true);
    };
    const onBlur = () => finishDragRef.current(false, true);
    window.addEventListener('pointermove', onMove, true);
    window.addEventListener('pointerup', onUp, true);
    window.addEventListener('pointercancel', onCancel, true);
    window.addEventListener('blur', onBlur);
    const detach = () => {
      window.removeEventListener('pointermove', onMove, true);
      window.removeEventListener('pointerup', onUp, true);
      window.removeEventListener('pointercancel', onCancel, true);
      window.removeEventListener('blur', onBlur);
    };
    dragRef.current = {
      pointerId,
      field,
      base,
      channel: ch,
      track,
      sent: false,
      ended: false,
      lastSent: base,
      detach,
    };
    registerParamDrag(cancelMine.current);
  };

  const nudgeField = (field: keyof LevelsChannelValue, raw: number) => {
    const next = updateLevelsField(current, field, raw);
    if (sameLevels(next, current)) return;
    const ticket = sendParam(node.id, channel, {
      kind: 'nudge',
      value: { ...next } as JsonValue,
    });
    setPending(next, ticket);
  };

  const handleKeyDown = (e: ReactKeyboardEvent<HTMLElement>, field: keyof LevelsChannelValue) => {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
    e.preventDefault();
    e.stopPropagation();
    const dir = e.key === 'ArrowRight' ? 1 : -1;
    const mult = e.shiftKey ? 10 : 1;
    dirtyNudge.current = true;
    if (field === 'gamma') {
      // 右へ動かすと u が増えガンマは下がる（画面上の動きと一致させる）
      const nextGamma = Math.round((current.gamma - dir * 0.05 * mult) * 100) / 100;
      nudgeField('gamma', nextGamma);
    } else {
      nudgeField(field, current[field] + (dir * mult) / 255);
    }
  };

  const inB255 = Math.round(current.inBlack * 255);
  const inW255 = Math.round(current.inWhite * 255);
  const outB255 = Math.round(current.outBlack * 255);
  const outW255 = Math.round(current.outWhite * 255);
  const gammaPct = gammaHandlePos(current) * 100;
  const canAuto = sourceKind === 'image' && frameCount <= 1;

  return (
    <div className={styles.widget}>
      <div className={`${styles.seg} ${styles.segFull}`} role="group" aria-label={t.channel}>
        {CHANNELS.map((ch) => {
          const edited = !isLevelsChannelIdentity(readLevelsChannel(params[ch]));
          const swatch =
            ch === 'red'
              ? styles.chRed
              : ch === 'green'
                ? styles.chGreen
                : ch === 'blue'
                  ? styles.chBlue
                  : null;
          return (
            <button
              key={ch}
              type="button"
              className={styles.segBtn}
              aria-pressed={channel === ch}
              onClick={() => {
                if (ch === channel) return;
                if (dragRef.current) finishDrag(true, true);
                flushNudgeSeal();
                setPending(null);
                setDragCh(null);
                setChannel(ch);
              }}
            >
              {swatch && <span className={`${styles.chSwatch} ${swatch}`} aria-hidden="true" />}
              <span>{t.channels[ch]}</span>
              {edited && <span className={styles.editedDot} aria-hidden="true" />}
            </button>
          );
        })}
      </div>

      {canAuto && (
        <div className={styles.actionRow}>
          <button
            type="button"
            className={styles.smallBtn}
            disabled={!open}
            aria-label={editorCore.autoAdjustLabel(opName('adjust.levels'))}
            onClick={() => autoAdjustNode(node.id)}
          >
            {editorCore.autoAdjust}
          </button>
        </div>
      )}

      <div className={styles.levelsGraph}>
        <div className={styles.levelsHist}>
          <canvas
            ref={canvasRef}
            className={styles.histCanvas}
            width={560}
            height={160}
            aria-hidden="true"
          />
        </div>
        <div ref={inTrackRef} className={styles.levelsTrack} aria-label={t.inputRange}>
          <div
            role="slider"
            tabIndex={0}
            data-key-owner="true"
            className={`${styles.levelsHandle} ${styles.handleBlack}`}
            style={{ left: `${current.inBlack * 100}%` }}
            aria-label={t.inBlack}
            aria-valuemin={0}
            aria-valuemax={Math.max(0, inW255 - 1)}
            aria-valuenow={inB255}
            onPointerDown={(e) => startHandleDrag(e, 'inBlack', inTrackRef.current)}
            onKeyDown={(e) => handleKeyDown(e, 'inBlack')}
            onBlur={flushNudgeSeal}
          >
            <HandleTriangle />
          </div>
          <div
            role="slider"
            tabIndex={0}
            data-key-owner="true"
            className={`${styles.levelsHandle} ${styles.handleGamma}`}
            style={{ left: `${gammaPct}%` }}
            aria-label={t.gamma}
            aria-valuemin={0.1}
            aria-valuemax={10}
            aria-valuenow={Number(current.gamma.toFixed(2))}
            onPointerDown={(e) => startHandleDrag(e, 'gamma', inTrackRef.current)}
            onKeyDown={(e) => handleKeyDown(e, 'gamma')}
            onBlur={flushNudgeSeal}
          >
            <HandleTriangle />
          </div>
          <div
            role="slider"
            tabIndex={0}
            data-key-owner="true"
            className={`${styles.levelsHandle} ${styles.handleWhite}`}
            style={{ left: `${current.inWhite * 100}%` }}
            aria-label={t.inWhite}
            aria-valuemin={Math.min(255, inB255 + 1)}
            aria-valuemax={255}
            aria-valuenow={inW255}
            onPointerDown={(e) => startHandleDrag(e, 'inWhite', inTrackRef.current)}
            onKeyDown={(e) => handleKeyDown(e, 'inWhite')}
            onBlur={flushNudgeSeal}
          >
            <HandleTriangle />
          </div>
        </div>
      </div>

      <div className={styles.levelsNums3}>
        <div className={styles.miniField}>
          <label htmlFor={inBId} className={styles.miniLabel}>
            {t.inBlack}
          </label>
          <NumberInput
            key={`${node.id}:${channel}:inBlack`}
            id={inBId}
            className={styles.miniInput}
            value={inB255}
            min={0}
            max={Math.max(0, inW255 - 1)}
            step={1}
            integer={true}
            onValue={(v) => nudgeField('inBlack', v / 255)}
            onSeal={() => sendParam(node.id, channel, { kind: 'seal' })}
          />
        </div>
        <div className={styles.miniField}>
          <label htmlFor={gammaId} className={styles.miniLabel}>
            {t.gamma}
          </label>
          <NumberInput
            key={`${node.id}:${channel}:gamma`}
            id={gammaId}
            className={styles.miniInput}
            value={Number(current.gamma.toFixed(2))}
            min={0.1}
            max={10}
            step={0.01}
            integer={false}
            onValue={(v) => nudgeField('gamma', v)}
            onSeal={() => sendParam(node.id, channel, { kind: 'seal' })}
          />
        </div>
        <div className={styles.miniField}>
          <label htmlFor={inWId} className={styles.miniLabel}>
            {t.inWhite}
          </label>
          <NumberInput
            key={`${node.id}:${channel}:inWhite`}
            id={inWId}
            className={styles.miniInput}
            value={inW255}
            min={Math.min(255, inB255 + 1)}
            max={255}
            step={1}
            integer={true}
            onValue={(v) => nudgeField('inWhite', v / 255)}
            onSeal={() => sendParam(node.id, channel, { kind: 'seal' })}
          />
        </div>
      </div>

      <p className={styles.subLabel}>{t.outputRange}</p>
      <div className={styles.levelsGraph}>
        <div className={styles.levelsOutBar} aria-hidden="true" />
        <div ref={outTrackRef} className={styles.levelsTrack} aria-label={t.outputRange}>
          <div
            role="slider"
            tabIndex={0}
            data-key-owner="true"
            className={`${styles.levelsHandle} ${styles.handleBlack}`}
            style={{ left: `${current.outBlack * 100}%` }}
            aria-label={t.outBlack}
            aria-valuemin={0}
            aria-valuemax={255}
            aria-valuenow={outB255}
            onPointerDown={(e) => startHandleDrag(e, 'outBlack', outTrackRef.current)}
            onKeyDown={(e) => handleKeyDown(e, 'outBlack')}
            onBlur={flushNudgeSeal}
          >
            <HandleTriangle />
          </div>
          <div
            role="slider"
            tabIndex={0}
            data-key-owner="true"
            className={`${styles.levelsHandle} ${styles.handleWhite}`}
            style={{ left: `${current.outWhite * 100}%` }}
            aria-label={t.outWhite}
            aria-valuemin={0}
            aria-valuemax={255}
            aria-valuenow={outW255}
            onPointerDown={(e) => startHandleDrag(e, 'outWhite', outTrackRef.current)}
            onKeyDown={(e) => handleKeyDown(e, 'outWhite')}
            onBlur={flushNudgeSeal}
          >
            <HandleTriangle />
          </div>
        </div>
      </div>

      <div className={styles.levelsNums2}>
        <div className={styles.miniField}>
          <label htmlFor={outBId} className={styles.miniLabel}>
            {t.outBlack}
          </label>
          <NumberInput
            key={`${node.id}:${channel}:outBlack`}
            id={outBId}
            className={styles.miniInput}
            value={outB255}
            min={0}
            max={255}
            step={1}
            integer={true}
            onValue={(v) => nudgeField('outBlack', v / 255)}
            onSeal={() => sendParam(node.id, channel, { kind: 'seal' })}
          />
        </div>
        <div className={styles.miniField}>
          <label htmlFor={outWId} className={styles.miniLabel}>
            {t.outWhite}
          </label>
          <NumberInput
            key={`${node.id}:${channel}:outWhite`}
            id={outWId}
            className={styles.miniInput}
            value={outW255}
            min={0}
            max={255}
            step={1}
            integer={true}
            onValue={(v) => nudgeField('outWhite', v / 255)}
            onSeal={() => sendParam(node.id, channel, { kind: 'seal' })}
          />
        </div>
      </div>
    </div>
  );
}
