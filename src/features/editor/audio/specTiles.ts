/**
 * 音声エディタのスペクトルのタイル（M17 段 4。docs/editing.md §18.4、Rust は `crates/kura-core/src/edit/editor/audio/spec.rs`、
 * 式は `crates/kura-engine/src/audio/spec.rs` の `kura-spec/1`）。画面（アナライザ・スペクトログラム）は段 5・8。
 *
 * - タイルは `/edit/{session}/spec/{key}/{channel}/{level}/{tile}`（immutable。`src/ipc/media.ts` の `editSpecUrl`）。並びは
 *   リトルエンディアンで `"kst1"`・u16 式の番号（1）・u16 チャンネルの符号（番号・M 0xFFFD・S 0xFFFE・和 0xFFFF）・u32 レート・
 *   u32 N・u32 hop・u16 帯域の数・u16 1 列のフレーム数・u64 最初のフレーム・u32 列の数・u32 0、続けて 列 × 帯域 の u8
 *   （列が外。dB = q/2 − 120）。共有のベクタ（`crates/kura-core/tests/vectors/edit/spec_tile.json`・
 *   `spec_tile_levels.json`）で Rust と照合する。
 * - 時間の縮小のレベル（M17 段 8）：レベル l の 1 列は f_l = min(4^l, 1 チャンクのフレーム数) フレームのパワーの平均。レベル l のタイル t は
 *   チャンク [t·f_l, (t+1)·f_l) の列をまとめたもの（列は 1 チャンクのフレーム数まで。チャンクごとに ⌈フレーム数 / f_l⌉ 列）。
 *   レベル 0 のタイルはチャンク 1 つ（アナライザ）。
 * - 手元の表（`SpecTileCache`）は (キー, チャンネル, チャンク) → タイル。キーはポートの指紋なので内容は変わらない。上限を
 *   超えたら長く使っていないものから捨てる。ストアから追い出されたタイルは 404 になるので、表示の要求（`spec`）を出し直す。
 */

import type { EditSpecChannelDto } from '../../../ipc/edit';

/** タイルのヘッダの長さ。 */
export const SPEC_TILE_HEADER = 40;
/** 式の番号（Rust の `SPEC_VERSION`）。 */
export const SPEC_VERSION = 1;
/** チャンクのフレーム数（Rust の `AUDIO_CHUNK`）。 */
export const SPEC_CHUNK_FRAMES = 65_536;
/** u8 の 0 の dB と刻み。 */
export const SPEC_DB_FLOOR = -120;
export const SPEC_DB_STEP = 0.5;
/** 手元に持つタイルの上限（バイト）。 */
export const SPEC_CACHE_BYTES = 32 * 1024 * 1024;

const MAGIC = [0x6b, 0x73, 0x74, 0x31]; // "kst1"
const SAFE = BigInt(Number.MAX_SAFE_INTEGER);
const MIN_N = 256;
const MAX_N = 16_384;

/** スペクトルのタイル 1 枚。 */
export interface SpecTile {
  channel: EditSpecChannelDto;
  rate: number;
  /** 窓の大きさ・hop（フレーム）。 */
  n: number;
  hop: number;
  bands: number;
  /** 時間の縮小のレベルと、1 列のフレームの数（f_l）。 */
  level: number;
  perColumn: number;
  /** タイルの番号（レベル 0 はチャンクの番号）と、最初のフレームの番号（中心 = フレーム × hop）。 */
  chunk: number;
  firstFrame: number;
  /** 列の数（最後のタイルは少ない。レベル 0 ではフレームの数）。 */
  frames: number;
  /** 列 × 帯域の u8（列が外）。 */
  data: Uint8Array;
}

/** チャンネルの符号を読む。 */
function channelOf(code: number): EditSpecChannelDto {
  switch (code) {
    case 0xfffd:
      return { type: 'mid' };
    case 0xfffe:
      return { type: 'side' };
    case 0xffff:
      return { type: 'sum' };
    default:
      return { type: 'index', index: code };
  }
}

/** u8 の値の dB。 */
export function specDb(q: number): number {
  return q * SPEC_DB_STEP + SPEC_DB_FLOOR;
}

/** 1 チャンクのフレームの数が `perChunk` のときの、レベル `level` の 1 列のフレームの数 min(4^l, perChunk)。レベルの外は null。 */
export function levelFrames(perChunk: number, level: number): number | null {
  if (!Number.isInteger(level) || level < 0) return null;
  let f = 1;
  for (let l = 0; l < level; l++) {
    if (f >= perChunk) return null;
    f = Math.min(f * 4, perChunk);
  }
  return f;
}

/** 1 チャンクのフレームの数が `perChunk` のときのレベルの数（レベル 0 を含む）。 */
export function levelCount(perChunk: number): number {
  let l = 0;
  while ((levelFrames(perChunk, l) ?? perChunk) < perChunk) l++;
  return l + 1;
}

/** 1 列のフレームの数 `perColumn` のレベル（どのレベルにも該当しなければ null）。 */
function levelOf(perChunk: number, perColumn: number): number | null {
  for (let l = 0; l < levelCount(perChunk); l++)
    if (levelFrames(perChunk, l) === perColumn) return l;
  return null;
}

/**
 * タイルを読む。外から来たバイト列として、magic・式の番号・予約の 0・N（2 の冪で 256〜16,384）・hop（N/4）・1 列のフレーム数
 * （どれかのレベルの f_l）・帯域の数・列の数（1〜チャンクのフレーム数）・最初のフレームがタイルの先頭（f_l チャンクの倍数）・長さが
 * ちょうどを確認する。読めなければ null。
 */
export function parseEditSpecTile(buf: ArrayBuffer): SpecTile | null {
  if (buf.byteLength < SPEC_TILE_HEADER) return null;
  const bytes = new Uint8Array(buf);
  if (MAGIC.some((b, i) => bytes[i] !== b)) return null;
  const v = new DataView(buf);
  if (v.getUint16(4, true) !== SPEC_VERSION) return null;
  const code = v.getUint16(6, true);
  const rate = v.getUint32(8, true);
  const n = v.getUint32(12, true);
  const hop = v.getUint32(16, true);
  const bands = v.getUint16(20, true);
  const perColumn = v.getUint16(22, true);
  const firstBig = v.getBigUint64(24, true);
  const frames = v.getUint32(32, true);
  if (v.getUint32(36, true) !== 0 || rate < 1 || bands < 1) return null;
  if (n < MIN_N || n > MAX_N || (n & (n - 1)) !== 0 || hop * 4 !== n) return null;
  const perChunk = SPEC_CHUNK_FRAMES / hop;
  const level = levelOf(perChunk, perColumn);
  if (level === null) return null;
  if (frames < 1 || frames > perChunk || firstBig > SAFE) return null;
  const firstFrame = Number(firstBig);
  const span = perChunk * perColumn;
  if (firstFrame % span !== 0) return null;
  if (buf.byteLength !== SPEC_TILE_HEADER + frames * bands) return null;
  return {
    channel: channelOf(code),
    rate,
    n,
    hop,
    bands,
    level,
    perColumn,
    chunk: firstFrame / span,
    firstFrame,
    frames,
    data: bytes.slice(SPEC_TILE_HEADER),
  };
}

/** フレーム j の中心（ポートのフレーム）。 */
export function frameCenter(tile: Pick<SpecTile, 'hop'>, frame: number): number {
  return frame * tile.hop;
}

/** ポートのフレームの区間 `[start, end)` に掛かるチャンクの番号の範囲 `[first, last)`（長さ `frames` の内）。 */
export function specChunkRange(start: number, end: number, frames: number): [number, number] {
  const total = Math.ceil(Math.max(0, frames) / SPEC_CHUNK_FRAMES);
  const a = Math.min(total, Math.max(0, Math.floor(Math.max(0, start) / SPEC_CHUNK_FRAMES)));
  const b = Math.min(total, Math.max(a, Math.ceil(Math.min(end, frames) / SPEC_CHUNK_FRAMES)));
  return [a, b];
}

/** ストアにあるチャンクの区間（表示の結果の `spec[].ready`）に、チャンク `c` が入るか。 */
export function isReady(ready: readonly { start: number; end: number }[], c: number): boolean {
  return ready.some((r) => r.start <= c && c < r.end);
}

interface Entry {
  tile: SpecTile;
  bytes: number;
}

function channelKey(c: EditSpecChannelDto): string {
  return c.type === 'index' ? String(c.index) : c.type;
}

/** 手元のタイルの表（(キー, チャンネル, チャンク) → タイル。長く使っていないものから捨てる）。 */
export class SpecTileCache {
  private readonly entries = new Map<string, Entry>();
  private used = 0;

  constructor(private readonly maxBytes = SPEC_CACHE_BYTES) {}

  private static key(key: string, channel: EditSpecChannelDto, chunk: number): string {
    return `${key}/${channelKey(channel)}/${chunk}`;
  }

  /** 持っているバイト数。 */
  get bytes(): number {
    return this.used;
  }

  /** 持っているタイルの数。 */
  get size(): number {
    return this.entries.size;
  }

  /** タイル（なければ undefined。使ったものを後ろへ）。 */
  get(key: string, channel: EditSpecChannelDto, chunk: number): SpecTile | undefined {
    const k = SpecTileCache.key(key, channel, chunk);
    const e = this.entries.get(k);
    if (!e) return undefined;
    this.entries.delete(k);
    this.entries.set(k, e);
    return e.tile;
  }

  /** 入れて、上限を超えたら古いものから捨てる。 */
  put(key: string, tile: SpecTile): void {
    const k = SpecTileCache.key(key, tile.channel, tile.chunk);
    const old = this.entries.get(k);
    if (old) {
      this.entries.delete(k);
      this.used -= old.bytes;
    }
    const bytes = tile.data.byteLength + SPEC_TILE_HEADER;
    this.entries.set(k, { tile, bytes });
    this.used += bytes;
    for (const [oldKey, e] of this.entries) {
      if (this.used <= this.maxBytes || oldKey === k) break;
      this.entries.delete(oldKey);
      this.used -= e.bytes;
    }
  }

  /** すべて捨てる（エディタを閉じたとき）。 */
  clear(): void {
    this.entries.clear();
    this.used = 0;
  }
}
