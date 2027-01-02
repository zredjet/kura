import { Fragment, type PointerEvent, useEffect, useLayoutEffect, useRef, useState } from 'react';

import { editor } from '../../../i18n/ja/editor';
import type { JsonValue } from '../../../ipc/edit';
import { sendParam, sendParams, useEditorStore } from '../editorStore';
import { opSpec } from '../opsCatalog';
import styles from './Audio.module.css';
import {
  audioController,
  audioPlayhead,
  setAudioDragging,
  subscribeDynamics,
  useAudioStore,
} from './audioStore';
import {
  axisOf,
  clampStep,
  compressOut,
  CURVE_MIN_DB,
  curvePath,
  dbOfAxis,
  limitOut,
  ratioThrough,
  readCompress,
  readLimit,
} from './dynCurve';
import type { DynSample } from './dynTiles';

/*
 * 右パネルのダイナミクスの見出し（M18 段 5。design.md §3.1「ダイナミクス」、ADR-247）：コンプレッサー・リミッターの引数の
 * 欄の間（コンプレッサーはスタイルのセグメントの下）に、伝達の曲線（176px 角）とメーター（入力・出力・圧縮量）を並べる。
 *
 * - 曲線：軸は入力・出力とも −60〜0 dB。対角の点線・しきい値の縦の点線・曲線（--accent 2px）・再生位置（止まっていれば
 *   カーソル）の入力のピークの点。コンプレッサーはしきい値の点（左右→しきい値）・しきい値より上の線（上下→比）・ニーの両端の
 *   マーカー（左右→ニー）、リミッターは上限に届く点（左右→入力の利得、上下→上限）をドラッグする。⌥ で 1/10。途中は仮の値
 *   （preview）、離して確定、esc でやめる（音声エディタの esc の連鎖から `cancelCurveDrag`）。ドラッグの途中で曲線が外された
 *   （ほかのノードを選んだ・消した）ときもやめる。キーと読み上げは欄が経路で、曲線は `role="img"` と要約の読み。
 * - メーター：入力・出力はチャンネルの最大のピーク（dBFS、−60〜0。下から）、圧縮量は系列の最も深い量（0〜−24 dB。上から
 *   --accent）。値の文字を添え、レベルがまだなければ「—」。鳴らしている間は描く時刻ごとに圧縮量のレベル（`WaveController.dyn`）
 *   の列を読む（曲線とメーターで 1 本のループ。React を描き直さない）。止まっている間はループを止め、カーソル・レベルが
 *   替わったときだけ読む（M18 段 6）。
 */

const t = editor.audio.dynamics;

/** 曲線の大きさ（CSS px）と、左の「出力」・下の「入力（dB）」の余白。 */
const SIZE = 176;
const PAD_L = 22;
const PAD_B = 20;
/** 曲線の格子（dB）。 */
const GRID = [-48, -36, -24, -12];
/** 圧縮量のメーターの下端（dB）。 */
const GR_METER_DB = 24;

type Op = 'audio.compress' | 'audio.limit';

/** 曲線とメーターを出す操作か。 */
export function isDynamicsOp(op: string): op is Op {
  return op === 'audio.compress' || op === 'audio.limit';
}

/** 見出しを置く引数の欄（コンプレッサーはスタイルの下、ほかは欄の前）。 */
export function dynamicsHeaderAfter(op: string): string | null {
  return op === 'audio.compress' ? 'style' : null;
}

/** 右パネルの見出し（曲線とメーター。ほかの操作では出さない）。 */
export function DynamicsHeader({ node, op }: { node: number; op: string }) {
  if (!isDynamicsOp(op)) return null;
  return <DynamicsBody node={node} op={op} />;
}

function DynamicsBody({ node, op }: { node: number; op: Op }) {
  const sinks = useDynSamples(node);
  return (
    <div className={styles.dynHeader}>
      <TransferCurve node={node} op={op} sinks={sinks} />
      <DynMeters sinks={sinks} />
    </div>
  );
}

type Sink = (s: DynSample | null) => void;

/**
 * 自己点検（`VITE_KURA_CHECK`。`src/dev/waveCheck.ts` の `edit-dynamics`。M18 段 6）が測る API。点検の間だけ付く。
 * - `draw`：列が替わって曲線の点とメーターを描いた 1 回の時間（ms。列を読む箇所から）。
 * - `curve`：曲線のドラッグで、ポインタが動いてから曲線と点を DOM に入れ終えるまで（ms。React の描き直しを含み、画面に
 *   出すまでは含まない。次の描画に間に合ったかは点検が描く時刻で見る）。
 */
export const dynamicsProbe: {
  draw: ((ms: number) => void) | null;
  curve: ((ms: number) => void) | null;
} = { draw: null, curve: null };

/**
 * ノードの圧縮量のレベルの列（再生位置、止まっていればカーソル）を読み、変わったときだけ受け手に渡す（曲線とメーターで 1 本）。
 * 鳴らしている間は描く時刻ごとに読む。止まっている間はループを止め、カーソル・再生の状態・レベル（タイル・状態・要求するノード）が
 * 替わったときだけ次の描く時刻に 1 回読む（M18 段 6）。
 */
function useDynSamples(node: number): Set<Sink> {
  const [sinks] = useState(() => new Set<Sink>());
  useEffect(() => {
    let id = 0;
    let last: string | null = null;
    const step = () => {
      id = 0;
      const probe = dynamicsProbe.draw;
      const t0 = probe ? performance.now() : 0;
      const c = audioController();
      const st = useAudioStore.getState();
      const playing = st.play.status === 'playing';
      const frame = playing ? (audioPlayhead() ?? st.cursor) : st.cursor;
      const sample = c && c.dyn.target === node ? c.dyn.sampleAt(frame) : null;
      const key = sample ? `${sample.input}|${sample.output}|${sample.series.join(',')}` : '';
      if (key !== last) {
        last = key;
        for (const f of sinks) f(sample);
        if (probe) probe(performance.now() - t0);
      }
      // 受け手が店を変えて wake で再要求していれば、2 本目を要求しない
      if (playing && id === 0) id = requestAnimationFrame(step);
    };
    const wake = () => {
      if (id === 0) id = requestAnimationFrame(step);
    };
    wake();
    const offStore = useAudioStore.subscribe((s, prev) => {
      if (s.cursor !== prev.cursor || s.play.status !== prev.play.status) wake();
    });
    const offDyn = subscribeDynamics(wake);
    return () => {
      if (id !== 0) cancelAnimationFrame(id);
      offStore();
      offDyn();
    };
  }, [node, sinks]);
  return sinks;
}

/**
 * 受け手を足す（`apply` はいつも今の描きのもの。描き直しと同じ段階で替える：描いたあとに替えると、その間に回った描く時刻が
 * 前の曲線の形で点を置いてしまう）。
 */
function useDynSink(sinks: Set<Sink>, apply: Sink): void {
  const ref = useRef(apply);
  useLayoutEffect(() => {
    ref.current = apply;
  });
  useEffect(() => {
    const f: Sink = (s) => ref.current(s);
    sinks.add(f);
    return () => {
      sinks.delete(f);
    };
  }, [sinks]);
}

/** 伝達の曲線のドラッグのやめ方（ドラッグの間だけ）。 */
let cancelActive: (() => void) | null = null;

/** 伝達の曲線のドラッグの途中ならやめる（esc。仮の値を捨てる）。やめたら true（音声エディタの esc の連鎖が呼ぶ）。 */
export function cancelCurveDrag(): boolean {
  const f = cancelActive;
  if (!f) return false;
  f();
  return true;
}

/** 系列の最も深い量（dB。0 以下）。 */
export function deepestOf(sample: DynSample): number {
  let v = 0;
  for (let i = 0; i < sample.series.length; i += 2) v = Math.min(v, sample.series[i] ?? 0);
  return v;
}

/** 引数の範囲と刻み（操作の表から。なければ `fallback`）。 */
function rangeOf(
  op: Op,
  key: string,
  fallback: [number, number, number],
): [number, number, number] {
  const kind = opSpec(op)?.schema.params.find((p) => p.key === key)?.kind;
  if (kind && (kind.type === 'float' || kind.type === 'compressionRatio')) {
    return [kind.min ?? fallback[0], kind.max ?? fallback[1], kind.step ?? fallback[2]];
  }
  return fallback;
}

type Mode = 'threshold' | 'kneeLo' | 'kneeHi' | 'ratio' | 'limit';

interface Drag {
  mode: Mode;
  id: number;
  /** 押した位置（dB）と、そのときの引数。 */
  x: number;
  y: number;
  base: { [key: string]: number };
  /** 最後に送った値（離す・やめるときの編集操作を決める）。 */
  sent: boolean;
}

function TransferCurve({ node, op, sinks }: { node: number; op: Op; sinks: Set<Sink> }) {
  const params = useEditorStore((s) => s.doc.nodes[node]?.params);
  const [local, setLocal] = useState<{ [key: string]: JsonValue } | null>(null);
  const svgRef = useRef<SVGSVGElement>(null);
  const pointRef = useRef<SVGCircleElement>(null);
  const drag = useRef<Drag | null>(null);
  const lastSample = useRef<DynSample | null>(null);
  /** ポインタが動いた時刻（自己点検が付いている間だけ。曲線と点を描き終えるまでを測る）。 */
  const movedAt = useRef<number | null>(null);
  // 文書の引数が替わったら（確定した・取り消した）手元の値をやめる
  useEffect(() => {
    if (!drag.current) setLocal(null);
  }, [params]);
  const merged = local ? { ...((params ?? {}) as object), ...local } : params;
  const comp = op === 'audio.compress' ? readCompress(merged) : null;
  const lim = op === 'audio.limit' ? readLimit(merged) : null;
  const out = (x: number) => (comp ? compressOut(x, comp) : lim ? limitOut(x, lim) : x);
  const ax = (db: number) => axisOf(db, SIZE);
  const ay = (db: number) => SIZE - axisOf(db, SIZE);

  /** 曲線の点（入力のピークを今の曲線の上に）。 */
  const place = (sample: DynSample | null) => {
    const el = pointRef.current;
    if (!el) return;
    const x = sample?.input ?? Number.NEGATIVE_INFINITY;
    if (!Number.isFinite(x) || x < CURVE_MIN_DB) {
      el.setAttribute('visibility', 'hidden');
      return;
    }
    const cx = Math.min(0, x);
    el.setAttribute('cx', ax(cx).toFixed(2));
    el.setAttribute('cy', ay(Math.max(CURVE_MIN_DB, Math.min(0, out(cx)))).toFixed(2));
    el.setAttribute('visibility', 'visible');
  };
  useDynSink(sinks, (sample) => {
    lastSample.current = sample;
    place(sample);
  });
  // 曲線の形が替わったら（手元の値・確定した引数）、同じ列の点を置き直す（曲線と同じ描き直しの中で。描いたあとに回る
  // useEffect では、ドラッグの間の点が曲線より 1 描く時刻遅れることがある）
  useLayoutEffect(() => {
    place(lastSample.current);
    const t0 = movedAt.current;
    if (t0 === null) return;
    movedAt.current = null;
    dynamicsProbe.curve?.(performance.now() - t0);
  });

  const at = (e: { clientX: number; clientY: number }) => {
    const r = svgRef.current?.getBoundingClientRect();
    return {
      x: dbOfAxis(e.clientX - (r?.left ?? 0) - PAD_L, SIZE),
      y: dbOfAxis(SIZE - (e.clientY - (r?.top ?? 0)), SIZE),
    };
  };

  const send = (values: { [key: string]: JsonValue }, gesture: 'drag' | 'release' | 'cancel') => {
    if (op === 'audio.limit') {
      sendParams(node, gesture === 'drag' ? values : {}, gesture);
      return;
    }
    if (gesture === 'drag') {
      for (const [k, v] of Object.entries(values)) sendParam(node, k, { kind: 'drag', value: v });
    } else {
      // 離す・やめるは仮の値の全体に効く（引数を指さない）
      sendParam(node, '', gesture === 'release' ? { kind: 'release' } : { kind: 'cancel' });
    }
  };

  // esc の連鎖からやめる関数（ドラッグの間だけ `cancelActive` に置く）
  const finishRef = useRef<(cancel: boolean) => void>(() => undefined);
  const mine = useRef(() => finishRef.current(true));
  const finish = (cancel: boolean) => {
    const d = drag.current;
    drag.current = null;
    if (cancelActive === mine.current) cancelActive = null;
    setAudioDragging(false);
    if (!d?.sent) return;
    send({}, cancel ? 'cancel' : 'release');
    if (cancel) setLocal(null);
  };
  useEffect(() => {
    finishRef.current = finish;
  });
  // ドラッグの途中で外された（ほかのノードを選んだ・消した）：やめる（仮の値を捨て、ドラッグのフラグを戻す）
  useEffect(
    () => () => {
      if (drag.current) finishRef.current(true);
    },
    [],
  );

  const start = (mode: Mode, e: PointerEvent<SVGElement>) => {
    if (e.button !== 0) return;
    e.stopPropagation();
    e.preventDefault();
    try {
      svgRef.current?.setPointerCapture?.(e.pointerId);
    } catch (err) {
      // 押していない指（自己点検が送る合成のポインタ）は捕まえられない：捕まえずに続ける。本物のポインタは今までどおり
      if (e.nativeEvent.isTrusted) throw err;
    }
    const p = at(e);
    const base: { [key: string]: number } = comp
      ? {
          thresholdDb: comp.thresholdDb,
          kneeDb: comp.kneeDb,
          ratio: comp.ratio === 'inf' ? Number.POSITIVE_INFINITY : comp.ratio,
        }
      : lim
        ? { ceilingDb: lim.ceilingDb, inputGainDb: lim.inputGainDb }
        : {};
    drag.current = { mode, id: e.pointerId, x: p.x, y: p.y, base, sent: false };
    cancelActive = mine.current;
    setAudioDragging(true);
  };

  const move = (e: PointerEvent<SVGSVGElement>) => {
    const d = drag.current;
    if (!d || d.id !== e.pointerId) return;
    const p = at(e);
    const k = e.altKey ? 0.1 : 1;
    const dx = (p.x - d.x) * k;
    const dy = (p.y - d.y) * k;
    const b = d.base;
    let values: { [key: string]: JsonValue } | null = null;
    switch (d.mode) {
      case 'threshold': {
        const [min, max, step] = rangeOf(op, 'thresholdDb', [-60, 0, 0.1]);
        values = { thresholdDb: round(clampStep((b.thresholdDb ?? 0) + dx, min, max, step)) };
        break;
      }
      case 'kneeLo':
      case 'kneeHi': {
        const [min, max, step] = rangeOf(op, 'kneeDb', [0, 72, 0.1]);
        const w = (b.kneeDb ?? 0) + (d.mode === 'kneeHi' ? 2 : -2) * dx;
        values = { kneeDb: round(clampStep(w, min, max, step)) };
        break;
      }
      case 'ratio': {
        // 出力の利得を除いた箇所を曲線が通る比（混ぜる割合は見ない）
        const r = ratioThrough(
          d.x + dx,
          d.y + dy - (comp?.gainDb ?? 0),
          b.thresholdDb ?? 0,
          comp?.style,
        );
        if (r !== null) values = { ratio: r };
        break;
      }
      case 'limit': {
        const [cMin, cMax, cStep] = rangeOf(op, 'ceilingDb', [-30, 0, 0.1]);
        const [gMin, gMax, gStep] = rangeOf(op, 'inputGainDb', [0, 24, 0.1]);
        // 点（上限に届く入力 = 上限 − 入力の利得）がポインタに付いて行く
        values = {
          ceilingDb: round(clampStep((b.ceilingDb ?? 0) + dy, cMin, cMax, cStep)),
          inputGainDb: round(clampStep((b.inputGainDb ?? 0) + dy - dx, gMin, gMax, gStep)),
        };
        break;
      }
    }
    if (!values) return;
    d.sent = true;
    if (dynamicsProbe.curve) movedAt.current = performance.now();
    setLocal(values);
    send(values, 'drag');
  };

  const end = (e: PointerEvent<SVGSVGElement>, cancel: boolean) => {
    const d = drag.current;
    if (!d || d.id !== e.pointerId) return;
    finish(cancel);
  };

  let summary = '';
  let handles = null;
  if (comp) {
    const T = comp.thresholdDb;
    const W = Math.max(0, comp.kneeDb);
    const ratio =
      comp.ratio === 'inf'
        ? editor.compressionRatioInfinite
        : editor.compressionRatio(String(comp.ratio));
    summary = t.curveCompress(t.db(T), ratio, t.db(W));
    const lo = Math.max(CURVE_MIN_DB, T - W / 2);
    const hi = Math.min(0, T + W / 2);
    const above = Math.min(0, Math.max(hi, T));
    handles = (
      <>
        <line x1={ax(T)} y1={0} x2={ax(T)} y2={SIZE} className={styles.curveThreshold} />
        {above < 0 && (
          <path
            d={`M${ax(above).toFixed(2)},${ay(out(above)).toFixed(2)} L${ax(0)},${ay(out(0)).toFixed(2)}`}
            className={styles.curveHit}
            data-curve-handle="ratio"
            onPointerDown={(e) => start('ratio', e)}
          />
        )}
        {W > 0 && (
          <>
            <circle
              cx={ax(lo)}
              cy={ay(out(lo))}
              r={3.5}
              className={styles.curveKnee}
              data-curve-handle="kneeLo"
              onPointerDown={(e) => start('kneeLo', e)}
            />
            <circle
              cx={ax(hi)}
              cy={ay(out(hi))}
              r={3.5}
              className={styles.curveKnee}
              data-curve-handle="kneeHi"
              onPointerDown={(e) => start('kneeHi', e)}
            />
          </>
        )}
        <circle
          cx={ax(T)}
          cy={ay(out(T))}
          r={6}
          className={styles.curveHandle}
          data-curve-handle="threshold"
          onPointerDown={(e) => start('threshold', e)}
        />
      </>
    );
  } else if (lim) {
    summary = t.curveLimit(t.db(lim.ceilingDb), t.db(lim.inputGainDb));
    const x = lim.ceilingDb - lim.inputGainDb;
    handles = (
      <circle
        cx={ax(Math.max(CURVE_MIN_DB, x))}
        cy={ay(lim.ceilingDb)}
        r={6}
        className={`${styles.curveHandle} ${styles.curveHandleMove}`}
        data-curve-handle="limit"
        onPointerDown={(e) => start('limit', e)}
      />
    );
  }

  return (
    <svg
      ref={svgRef}
      className={styles.curve}
      width={SIZE + PAD_L}
      height={SIZE + PAD_B}
      role="img"
      aria-label={summary}
      data-curve-node={node}
      onPointerMove={move}
      onPointerUp={(e) => end(e, false)}
      onPointerCancel={(e) => end(e, true)}
    >
      <g transform={`translate(${PAD_L},0)`}>
        <rect x={0} y={0} width={SIZE} height={SIZE} className={styles.curveBox} />
        {GRID.map((g) => (
          <Fragment key={g}>
            <line x1={ax(g)} y1={0} x2={ax(g)} y2={SIZE} className={styles.curveGrid} />
            <line x1={0} y1={ay(g)} x2={SIZE} y2={ay(g)} className={styles.curveGrid} />
          </Fragment>
        ))}
        <line x1={0} y1={SIZE} x2={SIZE} y2={0} className={styles.curveDiagonal} />
        <path d={curvePath(out, SIZE)} className={styles.curveLine} />
        {handles}
        <circle
          ref={pointRef}
          r={4.5}
          className={styles.curvePoint}
          data-curve-point=""
          visibility="hidden"
        />
        <text className={styles.curveText} x={SIZE / 2} y={SIZE + 15} textAnchor="middle">
          {t.curveInput}
        </text>
        <text
          className={styles.curveText}
          x={-8}
          y={SIZE / 2}
          textAnchor="middle"
          transform={`rotate(-90 -8 ${SIZE / 2})`}
        >
          {t.curveOutput}
        </text>
      </g>
    </svg>
  );
}

/** 刻みに丸めた値の浮動小数の端数を落とす（0.1 刻みの −18.000000000000004 など）。 */
function round(v: number): number {
  return Math.round(v * 1_000) / 1_000;
}

/** メーター 1 本の高さの割合（入力・出力：−60〜0 dB を下から。圧縮量：0〜−24 dB を上から）。 */
export function meterFraction(db: number, gr: boolean): number {
  if (!Number.isFinite(db)) return 0;
  if (gr) return Math.min(1, Math.max(0, -db / GR_METER_DB));
  return Math.min(1, Math.max(0, (db - CURVE_MIN_DB) / -CURVE_MIN_DB));
}

function DynMeters({ sinks }: { sinks: Set<Sink> }) {
  const groupRef = useRef<HTMLDivElement>(null);
  useDynSink(sinks, (sample) => {
    const group = groupRef.current;
    if (!group) return;
    const values = sample
      ? { input: sample.input, output: sample.output, gr: deepestOf(sample) }
      : null;
    for (const k of ['input', 'output', 'gr'] as const) {
      const v = values?.[k];
      const bar = group.querySelector<HTMLElement>(`[data-meter="${k}"]`);
      const text = group.querySelector<HTMLElement>(`[data-meter-text="${k}"]`);
      if (bar) bar.style.height = `${(v === undefined ? 0 : meterFraction(v, k === 'gr')) * 100}%`;
      if (text) text.textContent = v === undefined ? t.meterNone : t.db(v);
    }
    group.setAttribute(
      'aria-label',
      values ? t.meterLabel(t.db(values.input), t.db(values.output), t.db(values.gr)) : t.meters,
    );
  });
  const meter = (k: 'input' | 'output' | 'gr', label: string) => (
    <div className={styles.meter}>
      <span className={styles.tube}>
        <span data-meter={k} className={k === 'gr' ? styles.meterGr : styles.meterLevel} />
      </span>
      <b data-meter-text={k}>{t.meterNone}</b>
      {label}
    </div>
  );
  return (
    <div ref={groupRef} className={styles.meters} role="group" aria-label={t.meters}>
      {meter('input', t.meterInput)}
      {meter('output', t.meterOutput)}
      {meter('gr', t.meterGr)}
    </div>
  );
}
