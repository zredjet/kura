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

import { TrashIcon } from '../../../../components/icons/TrashIcon';
import { editorCore } from '../../../../i18n/ja/editor/core';
import type { EditNodeDto, JsonValue } from '../../../../ipc/edit';
import { useThemeStore } from '../../../../stores/themeStore';
import { sendParam } from '../../editorStore';
import { paramsOf } from '../../opsCatalog';
import { NumberInput } from '../../ParamFields';
import { registerParamDrag, unregisterParamDrag } from '../../paramSend';
import { requestNodeHistogram, useImageStore } from '../imageStore';
import {
  CURVE_MAX_POINTS,
  CURVE_MIN_POINTS,
  type CurvePoint,
  CurveSpline,
  insertCurvePoint,
  isCurveIdentity,
  moveCurvePoint,
  readCurvePoints,
  removeCurvePoint,
  updateCurvePointX,
  updateCurvePointY,
} from './curvesMath';
import styles from './Widgets.module.css';
import { drawHistogramCanvas, readCssColor, useWidgetPending } from './widgetUtils';

const t = editorCore.curves;

type CurveChannel = 'master' | 'red' | 'green' | 'blue';
const CHANNELS: readonly CurveChannel[] = ['master', 'red', 'green', 'blue'];

/** カーブの点列が完全一致か。 */
function sameCurve(a: readonly CurvePoint[], b: readonly CurvePoint[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i]?.[0] !== b[i]?.[0] || a[i]?.[1] !== b[i]?.[1]) return false;
  }
  return true;
}

/** 枠外へドラッグして点削除とみなす距離（CSS px）。 */
const REMOVE_OUTSIDE_PX = 24;
/** 既存点のヒット半径（CSS px）。 */
const HIT_RADIUS_PX = 12;

/**
 * トーンカーブ専用部品（`adjust.curves`、M19 段 7）：
 * - 全体／R／G／B タブ（非恒等ドットマーク）
 * - 背景ノード入力ヒストグラム（独立シーケンス）
 * - `curves.rs` と完全一致の Fritsch–Carlson 単調 3 次補間曲線
 * - 点の追加（最大 16 点）・ドラッグ・削除（最低 2 点、`Delete`/`Backspace`・削除ボタン・枠外ドラッグ）
 * - 選択点の入力・出力 0–255 整数欄（触っていない他の点の `f64` 座標を再量子化しない：M6）
 */
export function CurvesEditor({ node }: { node: EditNodeDto }) {
  const [channel, setChannel] = useState<CurveChannel>('master');
  const [selectedIdx, setSelectedIdx] = useState(0);
  const themeRevision = useThemeStore((s) => s.themeRevision);
  const viewRev = useImageStore((s) => s.view?.rev);
  const frame = useImageStore((s) => s.frame);
  const nodeHist = useImageStore((s) =>
    s.nodeHistogram?.node === node.id ? s.nodeHistogram : null,
  );

  const params = paramsOf(node);
  const docPoints = readCurvePoints(params[channel]);
  const [shownPoints, setPending] = useWidgetPending<CurvePoint[]>(docPoints, sameCurve);
  const [dragPoints, setDragPoints] = useState<CurvePoint[] | null>(null);
  const points = dragPoints ?? shownPoints;
  const selIdx = Math.min(Math.max(0, selectedIdx), Math.max(0, points.length - 1));
  const selectedPoint = points[selIdx] ?? [0, 0];

  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const dotRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const pendingFocusIdx = useRef<number | null>(null);
  const inId = useId();
  const outId = useId();

  // ノード入力ヒストグラムを独立取得（M3）
  useEffect(() => {
    if (viewRev !== undefined) void requestNodeHistogram(node.id);
  }, [node.id, viewRev, frame]);

  // キャンバス描画（背景ヒストグラム＋4×4 グリッド＋対角基準線＋Fritsch–Carlson 曲線）
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    drawHistogramCanvas(canvas, nodeHist, 'bg', channel);
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    const w = canvas.width;
    const h = canvas.height;

    const gridColor = readCssColor(canvas, '--stroke-1');
    if (gridColor) {
      ctx.strokeStyle = gridColor;
      ctx.lineWidth = 1;
      for (const f of [0.25, 0.5, 0.75]) {
        const y = Math.round(h * f) + 0.5;
        ctx.beginPath();
        ctx.moveTo(0, y);
        ctx.lineTo(w, y);
        ctx.stroke();
      }
    }

    const diagColor = readCssColor(canvas, '--stroke-dashed');
    if (diagColor) {
      ctx.save();
      ctx.strokeStyle = diagColor;
      ctx.lineWidth = 1;
      ctx.setLineDash([4, 4]);
      ctx.beginPath();
      ctx.moveTo(0, h);
      ctx.lineTo(w, 0);
      ctx.stroke();
      ctx.restore();
    }

    const spline = new CurveSpline(points);
    const curveVar =
      channel === 'red'
        ? '--hist-r'
        : channel === 'green'
          ? '--hist-g'
          : channel === 'blue'
            ? '--hist-b'
            : '--text-primary';
    const curveColor = readCssColor(canvas, curveVar);
    ctx.beginPath();
    for (let i = 0; i <= 255; i++) {
      const vx = i / 255;
      const vy = spline.eval(vx);
      const px = vx * w;
      const py = (1 - vy) * h;
      if (i === 0) ctx.moveTo(px, py);
      else ctx.lineTo(px, py);
    }
    if (curveColor) ctx.strokeStyle = curveColor;
    ctx.lineWidth = 2;
    ctx.stroke();
  }, [points, nodeHist, channel, themeRevision]);

  // ===== ドラッグ状態（paramSend.ts の cancelParamDrag に統合） =====
  const dragRef = useRef<{
    pointerId: number;
    basePoints: CurvePoint[];
    index: number;
    channel: CurveChannel;
    sent: boolean;
    ended: false | 'cancel' | 'release';
    lastSent: CurvePoint[];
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
        setDragPoints(null);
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
    if (pendingFocusIdx.current !== null) {
      const idx = pendingFocusIdx.current;
      pendingFocusIdx.current = null;
      dotRefs.current[idx]?.focus({ preventScroll: true });
    }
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

  const stageCoords = (clientX: number, clientY: number) => {
    const el = stageRef.current;
    if (!el) return null;
    const r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0) return null;
    const px = clientX - r.left;
    const py = clientY - r.top;
    return {
      nx: px / r.width,
      ny: 1 - py / r.height,
      px,
      py,
      w: r.width,
      h: r.height,
    };
  };

  const beginPointDrag = (
    pointerId: number,
    basePoints: CurvePoint[],
    index: number,
    initialSent: boolean,
  ) => {
    if (dragRef.current) finishDrag(false, true);
    if (dirtyNudge.current) {
      dirtyNudge.current = false;
      sendParam(node.id, channel, { kind: 'seal' });
    }
    const ch = channel;
    const onMove = (ev: PointerEvent) => {
      const d = dragRef.current;
      if (!d || d.ended || ev.pointerId !== d.pointerId) return;
      const c = stageCoords(ev.clientX, ev.clientY);
      if (!c) return;
      const outside =
        c.px < -REMOVE_OUTSIDE_PX ||
        c.px > c.w + REMOVE_OUTSIDE_PX ||
        c.py < -REMOVE_OUTSIDE_PX ||
        c.py > c.h + REMOVE_OUTSIDE_PX;
      let nextPts: CurvePoint[];
      if (outside && d.basePoints.length > CURVE_MIN_POINTS) {
        const removed = removeCurvePoint(d.basePoints, d.index);
        nextPts = removed ? removed.points : d.basePoints;
      } else {
        nextPts = moveCurvePoint(d.basePoints, d.index, c.nx, c.ny);
      }
      d.sent = true;
      d.lastSent = nextPts;
      setDragPoints(nextPts);
      sendParam(nodeIdRef.current, d.channel, { kind: 'drag', value: nextPts as JsonValue });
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
      basePoints,
      index,
      channel: ch,
      sent: initialSent,
      ended: false,
      lastSent: basePoints,
      detach,
    };
    registerParamDrag(cancelMine.current);
    if (initialSent) {
      setDragPoints(basePoints);
      sendParam(node.id, ch, { kind: 'drag', value: basePoints as JsonValue });
    }
  };

  const onStagePointerDown = (e: ReactPointerEvent<HTMLCanvasElement>) => {
    if (e.button !== 0 || e.ctrlKey) return;
    e.preventDefault();
    const c = stageCoords(e.clientX, e.clientY);
    if (!c) return;
    // 既存点のヒット判定
    let hit = -1;
    let bestDist = HIT_RADIUS_PX;
    for (let i = 0; i < points.length; i++) {
      const p = points[i];
      if (!p) continue;
      const dx = p[0] * c.w - c.px;
      const dy = (1 - p[1]) * c.h - c.py;
      const dist = Math.hypot(dx, dy);
      if (dist <= bestDist) {
        bestDist = dist;
        hit = i;
      }
    }
    if (hit >= 0) {
      setSelectedIdx(hit);
      dotRefs.current[hit]?.focus({ preventScroll: true });
      beginPointDrag(e.pointerId, points, hit, false);
      return;
    }
    // 既存点から離れていれば新規点を追加してそのままドラッグ開始（追加した点ボタンへフォーカスを移し M5 の誤削除を防ぐ）
    const inserted = insertCurvePoint(points, c.nx, c.ny);
    if (!inserted) return;
    pendingFocusIdx.current = inserted.index;
    setSelectedIdx(inserted.index);
    beginPointDrag(e.pointerId, inserted.points, inserted.index, true);
  };

  const deleteSelectedPoint = () => {
    const removed = removeCurvePoint(points, selIdx);
    if (!removed) return;
    pendingFocusIdx.current = removed.nextSelected;
    setSelectedIdx(removed.nextSelected);
    const ticket = sendParam(node.id, channel, {
      kind: 'set',
      value: removed.points as JsonValue,
    });
    setPending(removed.points, ticket);
  };

  const onKeyDown = (e: ReactKeyboardEvent<HTMLElement>) => {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    if (e.key === 'Backspace' || e.key === 'Delete') {
      e.preventDefault();
      e.stopPropagation();
      deleteSelectedPoint();
      return;
    }
    const delta = (e.shiftKey ? 10 : 1) / 255;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      e.preventDefault();
      e.stopPropagation();
      const dir = e.key === 'ArrowRight' ? 1 : -1;
      const next = updateCurvePointX(points, selIdx, selectedPoint[0] + dir * delta);
      dirtyNudge.current = true;
      setPending(next, sendParam(node.id, channel, { kind: 'nudge', value: next as JsonValue }));
    } else if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
      e.preventDefault();
      e.stopPropagation();
      const dir = e.key === 'ArrowUp' ? 1 : -1;
      const next = updateCurvePointY(points, selIdx, selectedPoint[1] + dir * delta);
      dirtyNudge.current = true;
      setPending(next, sendParam(node.id, channel, { kind: 'nudge', value: next as JsonValue }));
    }
  };

  const flushNudgeSeal = () => {
    if (dirtyNudge.current) {
      dirtyNudge.current = false;
      sendParam(node.id, channel, { kind: 'seal' });
    }
  };

  const in255 = Math.round(selectedPoint[0] * 255);
  const out255 = Math.round(selectedPoint[1] * 255);

  return (
    <div className={styles.widget}>
      <div className={`${styles.seg} ${styles.segFull}`} role="group" aria-label={t.channel}>
        {CHANNELS.map((ch) => {
          const edited = !isCurveIdentity(readCurvePoints(params[ch]));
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
                setDragPoints(null);
                setChannel(ch);
                setSelectedIdx(0);
              }}
            >
              {swatch && <span className={`${styles.chSwatch} ${swatch}`} aria-hidden="true" />}
              <span>{t.channels[ch]}</span>
              {edited && <span className={styles.editedDot} aria-hidden="true" />}
            </button>
          );
        })}
      </div>

      <div ref={stageRef} className={styles.curveStage} role="group" aria-label={t.stageLabel}>
        <canvas
          ref={canvasRef}
          className={styles.curveCanvas}
          width={472}
          height={472}
          aria-hidden="true"
          onPointerDown={onStagePointerDown}
        />
        <div className={styles.curvePoints}>
          {points.map((pt, i) => (
            <button
              key={i}
              ref={(el) => {
                dotRefs.current[i] = el;
              }}
              type="button"
              className={styles.curveDot}
              style={{ left: `${pt[0] * 100}%`, top: `${(1 - pt[1]) * 100}%` }}
              data-selected={i === selIdx ? 'true' : undefined}
              data-key-owner="true"
              aria-label={t.pointLabel(i + 1, Math.round(pt[0] * 255), Math.round(pt[1] * 255))}
              onPointerDown={(e) => {
                if (e.button !== 0 || e.ctrlKey) return;
                e.preventDefault();
                e.stopPropagation();
                e.currentTarget.focus({ preventScroll: true });
                setSelectedIdx(i);
                beginPointDrag(e.pointerId, points, i, false);
              }}
              onFocus={() => setSelectedIdx(i)}
              onKeyDown={onKeyDown}
              onBlur={flushNudgeSeal}
            />
          ))}
        </div>
      </div>

      <div className={styles.curveCoords}>
        <div className={styles.miniField}>
          <label htmlFor={inId} className={styles.miniLabel}>
            {t.input}
          </label>
          <NumberInput
            key={`${node.id}:${channel}:${selIdx}:in`}
            id={inId}
            className={styles.miniInput}
            value={in255}
            min={0}
            max={255}
            step={1}
            integer={true}
            onValue={(v) => {
              const next = updateCurvePointX(points, selIdx, v / 255);
              setPending(
                next,
                sendParam(node.id, channel, { kind: 'nudge', value: next as JsonValue }),
              );
            }}
            onSeal={() => sendParam(node.id, channel, { kind: 'seal' })}
          />
        </div>
        <div className={styles.miniField}>
          <label htmlFor={outId} className={styles.miniLabel}>
            {t.output}
          </label>
          <NumberInput
            key={`${node.id}:${channel}:${selIdx}:out`}
            id={outId}
            className={styles.miniInput}
            value={out255}
            min={0}
            max={255}
            step={1}
            integer={true}
            onValue={(v) => {
              const next = updateCurvePointY(points, selIdx, v / 255);
              setPending(
                next,
                sendParam(node.id, channel, { kind: 'nudge', value: next as JsonValue }),
              );
            }}
            onSeal={() => sendParam(node.id, channel, { kind: 'seal' })}
          />
        </div>
        <button
          type="button"
          className={styles.smallBtn}
          aria-label={t.deletePoint}
          title={t.deletePoint}
          disabled={points.length <= CURVE_MIN_POINTS}
          onClick={deleteSelectedPoint}
        >
          <TrashIcon size={13} strokeWidth={2} />
        </button>
      </div>

      <div className={styles.curveMeta}>
        <span>{t.hint}</span>
        <span>{t.pointCountInfo(points.length, CURVE_MAX_POINTS)}</span>
      </div>
    </div>
  );
}
