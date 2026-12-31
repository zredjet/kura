/**
 * 音声エディタの圧縮量のレベルのタイル（M18 段 5。docs/editing.md §18.8、Rust は
 * `crates/kura-core/src/edit/editor/audio/dynamics.rs`）。
 *
 * - タイルは `/edit/{session}/dyn/{key}/{bin}/{tile}`（immutable。`src/ipc/media.ts` の `editDynUrl`）。並びは
 *   リトルエンディアンで `"kdy1"`・u16 幅（1 列の値の数 = 2 × 系列 ＋ 2）・u16 0・u32 bin・u32 tile・u32 列の数（1〜1,024）・
 *   u32 0・u64 frames（ノードの出力の長さ）・列の数 × 幅 × i16。1 列は系列ごとの［最も低い値, 最も高い値］（0.01 dB）と、
 *   入力・出力のチャンネルの最大の |サンプル| の dBFS（0.01 dB。無音は −32768）。共有のベクタ
 *   （`crates/kura-core/tests/vectors/edit/dyn_tile.json`）で Rust と照合する。
 * - 手元の表（`DynTileCache`）は (キー, bin, tile) → タイル。キーはノードの出力のポートの指紋なので内容は変わらない。上限を
 *   超えたら長く使っていないものから捨てる。
 * - レーンの割り当て（ADR-247）：系列がすべてチャンネル（L/R…）で、ノードの出力のチャンネルの数がレーンの数と同じなら、レーンごとに
 *   そのチャンネルの系列を描く。M/S のとき・数が違うときは、どのレーンにもすべての系列の最も深い量を描き、ラベルに添える。
 * - 尺：曲の全体の最も深い量で 12・24・48 dB を選ぶ（`grScale`）。
 */

import type { EditSeriesSlotDto, EditSourcePieceDto, EditSpecChannelDto } from '../../../ipc/edit';

/** タイルのヘッダの長さ。 */
export const DYN_TILE_HEADER = 32;
/** タイル 1 枚の列の数（Rust の `DYN_TILE_BINS`）。 */
export const DYN_TILE_BINS = 1_024;
/** レベルのビン（Rust の `DYN_BINS`。細かい順）。 */
export const DYN_BINS: readonly number[] = [256, 1_024, 4_096, 16_384, 65_536];
/** 無音の水準（Rust の `SILENT`）。 */
export const DYN_SILENT = -32_768;
/** 手元に持つタイルの上限（バイト）。 */
export const DYN_CACHE_BYTES = 8 * 1024 * 1024;
/** 重ねの尺（dB）。 */
export const GR_SCALES = [12, 24, 48] as const;
export type GrScale = (typeof GR_SCALES)[number];

const MAGIC = [0x6b, 0x64, 0x79, 0x31]; // "kdy1"
const SAFE = BigInt(Number.MAX_SAFE_INTEGER);
/** 1 列の値の数の上限（系列 1,024 まで。外から来たバイト列の確認）。 */
const MAX_WIDTH = 2 * 1_024 + 2;

/** 圧縮量のレベルのタイル 1 枚。 */
export interface DynTile {
  /** 1 列の値の数（2 × 系列 ＋ 2）。 */
  width: number;
  /** 1 列のフレーム数。 */
  bin: number;
  tile: number;
  /** 列の数（1〜`DYN_TILE_BINS`）。 */
  count: number;
  /** ノードの出力の長さ（フレーム）。 */
  frames: number;
  /** 列の順 → 値（0.01 dB）。 */
  data: Int16Array;
}

/**
 * タイルを読む。外から来たバイト列として、magic・予約の 0・幅・ビン・列の数・長さがちょうど・系列の低い値 ≤ 高い値・タイルが
 * レベルの中にあることを確認する。読めなければ null。
 */
export function parseEditDynTile(buf: ArrayBuffer, maxBins = DYN_TILE_BINS): DynTile | null {
  if (buf.byteLength < DYN_TILE_HEADER) return null;
  const bytes = new Uint8Array(buf);
  if (MAGIC.some((b, i) => bytes[i] !== b)) return null;
  const v = new DataView(buf);
  const width = v.getUint16(4, true);
  if (width < 2 || width % 2 !== 0 || width > MAX_WIDTH || v.getUint16(6, true) !== 0) return null;
  const bin = v.getUint32(8, true);
  const tile = v.getUint32(12, true);
  const count = v.getUint32(16, true);
  if (!DYN_BINS.includes(bin) || count < 1 || count > maxBins || v.getUint32(20, true) !== 0) {
    return null;
  }
  const framesBig = v.getBigUint64(24, true);
  if (framesBig > SAFE) return null;
  const frames = Number(framesBig);
  const len = count * width;
  if (buf.byteLength !== DYN_TILE_HEADER + len * 2) return null;
  const levelBins = Math.ceil(frames / bin);
  const first = tile * maxBins;
  if (first >= levelBins || first + count > levelBins) return null;
  if (count < maxBins && first + count !== levelBins) return null;
  const data = new Int16Array(len);
  for (let i = 0; i < len; i++) data[i] = v.getInt16(DYN_TILE_HEADER + i * 2, true);
  const series = (width - 2) / 2;
  for (let c = 0; c < count; c++) {
    for (let s = 0; s < series; s++) {
      if ((data[c * width + 2 * s] ?? 0) > (data[c * width + 2 * s + 1] ?? 0)) return null;
    }
  }
  return { width, bin, tile, count, frames, data };
}

/** 0.01 dB の水準を dB に（無音は −∞）。 */
export function levelDb(v: number): number {
  return v === DYN_SILENT ? Number.NEGATIVE_INFINITY : v / 100;
}

interface Entry {
  tile: DynTile;
  bytes: number;
}

/** 手元のタイルの表（(キー, bin, tile) → タイル。長く使っていないものから捨てる）。 */
export class DynTileCache {
  private readonly entries = new Map<string, Entry>();
  private used = 0;

  constructor(private readonly maxBytes = DYN_CACHE_BYTES) {}

  static id(key: string, bin: number, tile: number): string {
    return `${key}/${bin}/${tile}`;
  }

  /** 持っているバイト数。 */
  get bytes(): number {
    return this.used;
  }

  /** 持っているタイルの数。 */
  get size(): number {
    return this.entries.size;
  }

  /** 使ったマークを付けずに見る。 */
  peek(key: string, bin: number, tile: number): DynTile | undefined {
    return this.entries.get(DynTileCache.id(key, bin, tile))?.tile;
  }

  /** 使ったマークを付けて見る（後ろへ）。 */
  get(key: string, bin: number, tile: number): DynTile | undefined {
    const k = DynTileCache.id(key, bin, tile);
    const e = this.entries.get(k);
    if (!e) return undefined;
    this.entries.delete(k);
    this.entries.set(k, e);
    return e.tile;
  }

  /** 置く（同じキーは替える）。上限を超えたら古いものから捨てる。 */
  put(key: string, data: DynTile): void {
    const k = DynTileCache.id(key, data.bin, data.tile);
    const old = this.entries.get(k);
    if (old) {
      this.entries.delete(k);
      this.used -= old.bytes;
    }
    const bytes = data.data.byteLength + 64;
    this.entries.set(k, { tile: data, bytes });
    this.used += bytes;
    for (const [id, e] of this.entries) {
      if (this.used <= this.maxBytes || id === k) break;
      this.entries.delete(id);
      this.used -= e.bytes;
    }
  }

  clear(): void {
    this.entries.clear();
    this.used = 0;
  }
}

/** 出力のフレームをノードの出力のフレームに写像する（写像の区分の外は null）。 */
export function outToNode(map: readonly EditSourcePieceDto[], frame: number): number | null {
  for (const p of map) {
    if (frame < p.outStart || frame >= p.outEnd) continue;
    return p.inStart + (frame - p.outStart) * (p.inRate / Math.max(1, p.outRate));
  }
  return null;
}

/** 出力のフレームの区間 `[a, b)` をノードの出力のフレームの区間の列に写像する（写像の区分ごと）。 */
export function outSpanToNode(
  map: readonly EditSourcePieceDto[],
  a: number,
  b: number,
): [number, number][] {
  const out: [number, number][] = [];
  for (const p of map) {
    const s = Math.max(a, p.outStart);
    const e = Math.min(b, p.outEnd);
    if (s >= e) continue;
    const k = p.inRate / Math.max(1, p.outRate);
    out.push([p.inStart + (s - p.outStart) * k, p.inStart + (e - p.outStart) * k]);
  }
  return out;
}

/** ノードの出力のフレームの区間 `[a, b)` に掛かるレベル `bin` のタイルの番号の範囲 `[first, last)`（レベルの中に収める）。 */
export function dynTileRange(a: number, b: number, bin: number, frames: number): [number, number] {
  if (!(frames > 0)) return [0, 0];
  const n = Math.ceil(Math.ceil(frames / bin) / DYN_TILE_BINS);
  const per = bin * DYN_TILE_BINS;
  const first = Math.min(n, Math.max(0, Math.floor(Math.max(0, a) / per)));
  const last = Math.min(n, Math.max(first, Math.ceil(Math.min(b, frames) / per)));
  return [first, last];
}

/** 試すレベルの順：選んだレベル → 粗いレベル → 細かいレベル（手元にあるもので埋める）。 */
export function dynBinOrder(chosen: number): number[] {
  const at = DYN_BINS.indexOf(chosen);
  if (at < 0) return [...DYN_BINS].reverse();
  return [...DYN_BINS.slice(at), ...DYN_BINS.slice(0, at).reverse()];
}

/** ある位置の列（再生位置・カーソル。メーターと伝達の曲線の点、ダイナミック EQ の今の利得）。 */
export interface DynSample {
  /** 系列ごとの［最も低い値, 最も高い値］（dB）。 */
  series: number[];
  /** 入力・出力のチャンネルの最大の |サンプル| の dBFS（無音は −∞）。 */
  input: number;
  output: number;
  /** 読んだレベルのビン。 */
  bin: number;
}

/** ノードの出力のフレーム `frame` の列を、細かいレベルから手元にあるもので読む（なければ null）。 */
export function dynSampleAt(
  cache: DynTileCache,
  key: string,
  frames: number,
  frame: number,
): DynSample | null {
  if (!(frame >= 0) || frame >= frames) return null;
  for (const bin of DYN_BINS) {
    const col = Math.floor(frame / bin);
    const tile = cache.get(key, bin, Math.floor(col / DYN_TILE_BINS));
    if (!tile) continue;
    const local = col - tile.tile * DYN_TILE_BINS;
    if (local < 0 || local >= tile.count) continue;
    const w = tile.width;
    const at = local * w;
    const series: number[] = [];
    for (let i = 0; i < w - 2; i++) series.push((tile.data[at + i] ?? 0) / 100);
    return {
      series,
      input: levelDb(tile.data[at + w - 2] ?? DYN_SILENT),
      output: levelDb(tile.data[at + w - 1] ?? DYN_SILENT),
      bin,
    };
  }
  return null;
}

/** レーンの割り当て：レーンごとに描く系列の番号と、ラベルに添える言葉（チャンネルごとなら null）。 */
export interface GrLanes {
  lanes: number[][];
  merged: 'midSide' | 'channels' | null;
}

/** 列の 1 本の系列の値（最も低い値と最も高い値のうち 0 から遠いほう。dB）。 */
function seriesValue(sample: DynSample, i: number): number | null {
  const lo = sample.series[2 * i];
  const hi = sample.series[2 * i + 1];
  if (lo === undefined || hi === undefined) return null;
  return Math.abs(lo) >= Math.abs(hi) ? lo : hi;
}

/**
 * ダイナミック EQ のバンド `band` のいま動いている利得（適用している利得 − 引数の利得。dB。M18 段 5）：スペクトルの面の
 * チャンネル（L・R は番号、M・S）に合う信号の系列があればその値、和や合わないときは、そのバンドの掛かる信号のうち最も
 * 大きく動いた値。系列がなければ null。
 */
export function bandMotion(
  layout: readonly EditSeriesSlotDto[],
  sample: DynSample,
  band: number,
  channel: EditSpecChannelDto,
): number | null {
  let best: number | null = null;
  for (let i = 0; i < layout.length; i++) {
    const slot = layout[i];
    if (!slot || slot.band !== band || !slot.active) continue;
    const v = seriesValue(sample, i);
    if (v === null) continue;
    const sig = slot.signal;
    const same =
      (channel.type === 'index' && sig.type === 'channel' && sig.index === channel.index) ||
      (channel.type === 'mid' && sig.type === 'mid') ||
      (channel.type === 'side' && sig.type === 'side');
    if (same) return v;
    if (best === null || Math.abs(v) > Math.abs(best)) best = v;
  }
  return best;
}

/**
 * 系列の並び `layout` をレーン（`lanes` レーン）に割り当てる。系列がすべてチャンネルで、ノードの出力のチャンネルの数 `outChannels` が
 * レーンの数と同じで、どのレーンにもそのチャンネルの系列があればレーンごと。そうでなければ、どのレーンにもすべての系列（最も深い量）。
 */
export function grLanes(
  layout: readonly EditSeriesSlotDto[],
  outChannels: number,
  lanes: number,
): GrLanes {
  const n = Math.max(1, lanes);
  if (layout.length === 0) return { lanes: Array.from({ length: n }, () => []), merged: null };
  const perLane: number[][] = Array.from({ length: n }, () => []);
  let byChannel = outChannels === n;
  for (const [i, slot] of layout.entries()) {
    if (slot.signal.type !== 'channel' || slot.signal.index >= n) {
      byChannel = false;
      break;
    }
    perLane[slot.signal.index]?.push(i);
  }
  if (byChannel && perLane.every((l) => l.length > 0)) return { lanes: perLane, merged: null };
  const all = layout.map((_, i) => i);
  const midSide = layout.some((s) => s.signal.type === 'mid' || s.signal.type === 'side');
  return {
    lanes: Array.from({ length: n }, () => all),
    merged: midSide ? 'midSide' : 'channels',
  };
}

/** 全体の最も深い量（0.01 dB の低い値）の尺（12・24・48 dB）。 */
export function grScale(low: number | null): GrScale {
  const depth = low === null ? 0 : Math.max(0, -low / 100);
  return GR_SCALES.find((s) => depth <= s) ?? 48;
}

/** 列を埋める条件。 */
export interface GrColumnsInput {
  cache: DynTileCache;
  key: string;
  /** ノードの出力の長さ（フレーム）。 */
  frames: number;
  /** 出力のフレーム → ノードの出力のフレーム。 */
  map: readonly EditSourcePieceDto[];
  /** 試すレベル（`dynBinOrder`）。 */
  bins: readonly number[];
  /** レーンごとの系列の番号（`grLanes`）。 */
  lanes: readonly (readonly number[])[];
  /** 描く区間（出力の小数のフレーム）と列の数。 */
  start: number;
  span: number;
  columns: number;
}

/** 見えている範囲の最も深い箇所。 */
export interface GrDeepest {
  column: number;
  lane: number;
  /** dB（0 以下）。 */
  db: number;
  /** 出力のフレーム（列の中央）。 */
  frame: number;
}

/**
 * 列ごと・レーンごとの最も深い量（dB。0 以下）を `out`（列 → レーン。長さは列 × レーン）に、埋めたかを `has`（列ごと）に書く。写像の
 * 区分の外・手元にタイルのない列は埋めない。最も深い箇所を返す（深さ 0 だけなら null）。
 */
export function fillGrColumns(
  input: GrColumnsInput,
  out: Float32Array,
  has: Uint8Array,
): GrDeepest | null {
  const { cache, key, frames, map, bins, lanes, start, span, columns } = input;
  const n = Math.max(0, Math.floor(columns));
  const laneCount = lanes.length;
  out.fill(0, 0, n * laneCount);
  has.fill(0, 0, n);
  if (n === 0 || !(span > 0) || laneCount === 0 || !(frames > 0)) return null;
  let deepest: GrDeepest | null = null;
  const acc = new Float32Array(laneCount);
  for (let c = 0; c < n; c++) {
    const a = start + (c * span) / n;
    const b = start + ((c + 1) * span) / n;
    const spans = outSpanToNode(map, a, b);
    if (spans.length === 0) continue;
    for (const bin of bins) {
      acc.fill(0);
      let ok = true;
      let tile: DynTile | undefined;
      for (const [na, nb] of spans) {
        const lo = Math.max(0, Math.floor(na));
        const hi = Math.min(frames, Math.max(lo + 1, Math.ceil(nb)));
        const b0 = Math.floor(lo / bin);
        const b1 = Math.min(Math.ceil(frames / bin), Math.max(b0 + 1, Math.ceil(hi / bin)));
        for (let i = b0; i < b1 && ok; i++) {
          const t = Math.floor(i / DYN_TILE_BINS);
          if (!tile || tile.tile !== t) tile = cache.get(key, bin, t);
          const local = i - t * DYN_TILE_BINS;
          if (!tile || local < 0 || local >= tile.count) {
            ok = false;
            break;
          }
          const at = local * tile.width;
          for (let l = 0; l < laneCount; l++) {
            for (const s of lanes[l] ?? []) {
              const v = (tile.data[at + 2 * s] ?? 0) / 100;
              if (v < (acc[l] ?? 0)) acc[l] = v;
            }
          }
        }
        if (!ok) break;
      }
      if (!ok) continue;
      has[c] = 1;
      for (let l = 0; l < laneCount; l++) {
        const v = Math.min(0, acc[l] ?? 0);
        out[c * laneCount + l] = v;
        if (v < (deepest?.db ?? 0)) {
          deepest = { column: c, lane: l, db: v, frame: (a + b) / 2 };
        }
      }
      break;
    }
  }
  return deepest;
}
