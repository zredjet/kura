/**
 * イコライザ（`audio.eq` v2）の引数を画面で扱う（M17 段 5・M18 段 4。純粋な関数。式は Rust にだけあり、ここは引数の読み書きと点の
 * 置き方・範囲の収め方。範囲と既定は bindings の `EQ_LIMITS` を読む：手動でコピーしない）。
 */

import type { EditSpecChannelDto, JsonValue } from '../../../ipc/edit';
import { EQ_LIMITS } from '../../../ipc/editConstants';
import { freqParts } from './spectrumMath';

export type BandType =
  'bell' | 'lowShelf' | 'highShelf' | 'lowCut' | 'highCut' | 'notch' | 'bandPass' | 'tilt';
export type BandChannel = 'all' | 'left' | 'right' | 'mid' | 'side';

export const BAND_TYPES: readonly BandType[] = [
  'bell',
  'lowShelf',
  'highShelf',
  'lowCut',
  'highCut',
  'notch',
  'bandPass',
  'tilt',
];
export const BAND_CHANNELS: readonly BandChannel[] = ['all', 'left', 'right', 'mid', 'side'];

/** バンドの動き（ダイナミック EQ。M18 段 4。ベル・シェルフだけ。引数の JSON と同じ名前）。 */
export interface EqDynamic {
  thresholdDb: number;
  rangeDb: number;
  attackMs: number;
  releaseMs: number;
  ratio: number;
}

/** バンド 1 つ（引数の JSON と同じ名前）。`dynamic` は動くバンドだけ（書かなければ動きなし）。 */
export interface EqBand {
  type: BandType;
  freq: number;
  gainDb: number;
  q: number;
  slope: number;
  channel: BandChannel;
  enabled: boolean;
  dynamic?: EqDynamic;
}

/** イコライザの引数。 */
export interface EqParams {
  bands: EqBand[];
  phase: 'minimum' | 'linear';
  gainDb: number;
}

/** 利得を使う型（ベル・シェルフ・チルト）。 */
export function hasGain(t: BandType): boolean {
  return t === 'bell' || t === 'lowShelf' || t === 'highShelf' || t === 'tilt';
}

/** Q を使う型（ベル・ノッチ・バンドパス。シェルフは肩の形）。 */
export function hasQ(t: BandType): boolean {
  return t !== 'lowCut' && t !== 'highCut' && t !== 'tilt';
}

/** 傾きを使う型（カット）。 */
export function hasSlope(t: BandType): boolean {
  return t === 'lowCut' || t === 'highCut';
}

/** 動かせる型（ベル・シェルフ。M18 段 4）。 */
export function canMove(t: BandType): boolean {
  return t === 'bell' || t === 'lowShelf' || t === 'highShelf';
}

const num = (v: unknown, d: number): number =>
  typeof v === 'number' && Number.isFinite(v) ? v : d;

const DYN = EQ_LIMITS.dynamic;

/** 動きの既定（bindings の `EQ_LIMITS.dynamic`）。 */
export function newDynamic(): EqDynamic {
  return {
    thresholdDb: DYN.defaultThreshold,
    rangeDb: DYN.defaultRange,
    attackMs: DYN.defaultAttack,
    releaseMs: DYN.defaultRelease,
    ratio: DYN.defaultRatio,
  };
}

/** 動きの欄の範囲（下限・上限）。 */
export const DYNAMIC_RANGES: Readonly<Record<keyof EqDynamic, readonly [number, number]>> = {
  thresholdDb: [DYN.thresholdMin, DYN.thresholdMax],
  rangeDb: [-DYN.rangeMax, DYN.rangeMax],
  attackMs: [DYN.attackMin, DYN.attackMax],
  releaseMs: [DYN.releaseMin, DYN.releaseMax],
  ratio: [DYN.ratioMin, DYN.ratioMax],
};

/** 動きの 1 つの欄を範囲に収める。 */
export function clampDynamic(key: keyof EqDynamic, v: number): number {
  const [lo, hi] = DYNAMIC_RANGES[key];
  return Math.min(hi, Math.max(lo, v));
}

/** 動き（JSON）を読む（足りない欄は既定。範囲に収める）。 */
function readDynamic(raw: unknown): EqDynamic | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const d = raw as Record<string, unknown>;
  const base = newDynamic();
  return {
    thresholdDb: clampDynamic('thresholdDb', num(d.thresholdDb, base.thresholdDb)),
    rangeDb: clampDynamic('rangeDb', num(d.rangeDb, base.rangeDb)),
    attackMs: clampDynamic('attackMs', num(d.attackMs, base.attackMs)),
    releaseMs: clampDynamic('releaseMs', num(d.releaseMs, base.releaseMs)),
    ratio: clampDynamic('ratio', num(d.ratio, base.ratio)),
  };
}

/** 型を替えたバンド（Q をその型の範囲に収め、動かせない型なら動きを外す）。 */
export function withType(b: EqBand, type: BandType): EqBand {
  const { dynamic, ...rest } = b;
  const next: EqBand = { ...rest, type, q: clampQ(b.q, type) };
  return dynamic && canMove(type) ? { ...next, dynamic } : next;
}

/** 引数（JSON）を読む（足りない欄は既定）。 */
export function readEq(params: JsonValue | undefined): EqParams {
  const p = (
    params && typeof params === 'object' && !Array.isArray(params) ? params : {}
  ) as Record<string, unknown>;
  const list = Array.isArray(p.bands) ? p.bands : [];
  const bands = list.map((raw): EqBand => {
    const b = (raw && typeof raw === 'object' ? raw : {}) as Record<string, unknown>;
    const type = BAND_TYPES.includes(b.type as BandType) ? (b.type as BandType) : 'bell';
    const channel = BAND_CHANNELS.includes(b.channel as BandChannel)
      ? (b.channel as BandChannel)
      : 'all';
    const band: EqBand = {
      type,
      freq: num(b.freq, 1_000),
      gainDb: num(b.gainDb, 0),
      q: num(b.q, EQ_LIMITS.defaultQ),
      slope: num(b.slope, EQ_LIMITS.defaultSlope),
      channel,
      enabled: typeof b.enabled === 'boolean' ? b.enabled : true,
    };
    // 動き（M18 段 4）は落とさない（動かせない型のものは読まない：Rust も範囲の外として拒否する）
    const dynamic = canMove(type) ? readDynamic(b.dynamic) : undefined;
    return dynamic ? { ...band, dynamic } : band;
  });
  return {
    bands,
    phase: p.phase === 'linear' ? 'linear' : 'minimum',
    gainDb: num(p.gainDb, 0),
  };
}

/** バンドの列を持つ引数（イコライザは `bands`、コンプレッサーはサイドチェーンのフィルタ `sidechain`。M18 段 5）。 */
export type BandsParam = 'bands' | 'sidechain';

/** 操作のバンドの列の引数（コンプレッサーなら `sidechain`）。 */
export function bandsParamOf(op: string | undefined): BandsParam {
  return op === 'audio.compress' ? 'sidechain' : 'bands';
}

/**
 * 操作の引数から面が修正するバンドの列を読む（M18 段 5）：コンプレッサーはサイドチェーンのフィルタ（最小位相・利得 0。
 * チャンネルの指定と動きは見ない：エンジンは 1 チャンネルとして適用し、動きは拒否する）。ほかは `readEq`。
 */
export function readEqOf(op: string | undefined, params: JsonValue | undefined): EqParams {
  if (op !== 'audio.compress') return readEq(params);
  const p = (
    params && typeof params === 'object' && !Array.isArray(params) ? params : {}
  ) as Record<string, JsonValue>;
  const bands = readEq({ bands: p.sidechain ?? [] }).bands.map((b): EqBand => {
    const next = { ...b };
    delete next.dynamic;
    return next;
  });
  return { bands, phase: 'minimum', gainDb: 0 };
}

/**
 * バンドの列を引数の `bands` の JSON に（動きのないバンドは `dynamic` を書かない：v1 と同じ正規の形。動かせない型の
 * `dynamic` も書かない：Rust は範囲の外として拒否する）。
 */
export function bandsJson(bands: readonly EqBand[]): JsonValue {
  return bands.map((b) => {
    const { dynamic, ...rest } = b;
    return dynamic && canMove(b.type) ? { ...rest, dynamic: { ...dynamic } } : rest;
  }) as unknown as JsonValue;
}

/** バンドが動くか（オンで、動かせる型で、動く幅が 0 でない。Rust の「有効な動き」と同じ）。 */
export function isMoving(b: EqBand): boolean {
  return b.enabled && canMove(b.type) && b.dynamic !== undefined && b.dynamic.rangeDb !== 0;
}

/** 引数全体の JSON（曲線を求める関数に渡す）。 */
export function eqJson(p: EqParams): JsonValue {
  return { bands: bandsJson(p.bands), phase: p.phase, gainDb: p.gainDb } as unknown as JsonValue;
}

/** 周波数をレートで使える範囲に収める。 */
export function clampFreq(f: number, rate: number): number {
  const hi = Math.min(
    EQ_LIMITS.freqMax,
    rate > 0 ? rate * EQ_LIMITS.nyquistGuard : EQ_LIMITS.freqMax,
  );
  return Math.min(hi, Math.max(EQ_LIMITS.freqMin, f));
}

export function clampGain(g: number): number {
  return Math.min(EQ_LIMITS.gainMax, Math.max(-EQ_LIMITS.gainMax, g));
}

export function clampQ(q: number, t: BandType): number {
  const hi = t === 'lowShelf' || t === 'highShelf' ? EQ_LIMITS.shelfQMax : EQ_LIMITS.qMax;
  return Math.min(hi, Math.max(EQ_LIMITS.qMin, q));
}

/** 傾きを選べる値の最も近いものに。 */
export function nearestSlope(s: number): number {
  let best: number = EQ_LIMITS.slopes[0] ?? 12;
  for (const v of EQ_LIMITS.slopes) if (Math.abs(v - s) < Math.abs(best - s)) best = v;
  return best;
}

/** 点の位置（周波数と ±dB。ベル・シェルフ・チルトは利得、カット・ノッチ・バンドパスは 0 dB の線。P7）。 */
export function bandPoint(b: EqBand): { freq: number; db: number } {
  return { freq: b.freq, db: hasGain(b.type) ? b.gainDb : 0 };
}

/** 新しいベル。 */
export function newBell(freq: number, gainDb: number, q: number = EQ_LIMITS.defaultQ): EqBand {
  return {
    type: 'bell',
    freq,
    gainDb,
    q,
    slope: EQ_LIMITS.defaultSlope,
    channel: 'all',
    enabled: true,
  };
}

/** Q の帯域の幅（オクターブ）。 */
export function bandwidthOct(q: number): number {
  return (2 / Math.LN2) * Math.asinh(1 / (2 * Math.max(q, 1e-6)));
}

/** 帯域の幅（オクターブ）の Q。 */
export function qOfBandwidth(oct: number): number {
  return 1 / (2 * Math.sinh((Math.LN2 / 2) * Math.max(oct, 1e-6)));
}

/**
 * ソロで鳴らす帯域（M17 段 6）：ベル・ノッチ・バンドパスは中心と Q、シェルフ・カットは境の周波数を中心に 1 オクターブ、
 * チルトはソロなし（null）。
 */
export function soloBandOf(b: EqBand): { freq: number; q: number } | null {
  switch (b.type) {
    case 'bell':
    case 'notch':
    case 'bandPass':
      return { freq: b.freq, q: b.q };
    case 'lowShelf':
    case 'highShelf':
    case 'lowCut':
    case 'highCut':
      return { freq: b.freq, q: qOfBandwidth(1) };
    case 'tilt':
      return null;
  }
}

/** 選んだ点の左右の Q のマーカーの周波数（Q を使わない型は null）。 */
export function qHandles(b: EqBand): { lo: number; hi: number } | null {
  if (!hasQ(b.type)) return null;
  const half = bandwidthOct(b.q) / 2;
  return { lo: b.freq / Math.pow(2, half), hi: b.freq * Math.pow(2, half) };
}

/** Q のマーカーを周波数 `f` へ動かしたときの Q（中心からの距離の 2 倍が帯域の幅）。 */
export function qFromHandle(b: EqBand, f: number): number {
  const oct = 2 * Math.abs(Math.log2(Math.max(f, 1e-9) / b.freq));
  return clampQ(qOfBandwidth(oct), b.type);
}

/**
 * 表示のチャンネルとバンドのチャンネルが合うか（「前 ＋ 曲線」で後を描けるか。P9）。動くバンドがあれば合わない
 * （利得が入力で変わるので、静的な曲線を足した形は後ではない）。
 */
export function approxCompatible(bands: readonly EqBand[], channel: EditSpecChannelDto): boolean {
  if (bands.some(isMoving)) return false;
  const want: BandChannel | null =
    channel.type === 'mid'
      ? 'mid'
      : channel.type === 'side'
        ? 'side'
        : channel.type === 'index'
          ? channel.index === 0
            ? 'left'
            : channel.index === 1
              ? 'right'
              : null
          : null;
  return bands
    .filter((b) => b.enabled)
    .every((b) => b.channel === 'all' || (want !== null && b.channel === want));
}

/** 周波数の短い書き方（「2.80 kHz」）。 */
export function freqText(f: number): string {
  const p = freqParts(f);
  return `${p.value} ${p.unit}`;
}

/** dB の書き方（負は「−」。「−5.0 dB」）。 */
export function dbText(db: number): string {
  const v = Math.abs(db).toFixed(1);
  return `${db < 0 && v !== '0.0' ? '−' : ''}${v} dB`;
}
