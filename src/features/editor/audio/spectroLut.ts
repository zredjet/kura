/**
 * スペクトログラムの色の表と塗り（M17 段 8。docs/design.md「スペクトログラム」、ADR-240）。
 *
 * - 色はトークン `--spectro-0`〜`--spectro-4` の 5 レベル（無彩色の明るさのレベル。アクセントを含めない）。レベルの間は直線で補う。
 * - 強さ（タイルの u8。dB = q/2 − 120）は、下限（−60・−90・−120 dB。既定 −90）を `--spectro-0`、0 dB を `--spectro-4` に
 *   直線でコピーする。下限より下は `--spectro-0`、0 dB を超えたら `--spectro-4`。傾きの補正はかけない。
 * - 塗るのはフロント：256 レベルの表（`buildSpectroLut`）を作り、タイル 1 枚を幅 = 列・高さ = 帯域の画素にする（`paintSpecTile`。
 *   上の行が高い帯域）。下限・色を替えても Rust のタイルは作り直さない。
 */

import { type SpecTile, specDb } from './specTiles';

/** 色（0〜255 の R・G・B・A）。 */
export type Rgba = readonly [number, number, number, number];

/** 色のレベルのトークン（暗い順）。 */
export const SPECTRO_TOKENS = [
  '--spectro-0',
  '--spectro-1',
  '--spectro-2',
  '--spectro-3',
  '--spectro-4',
] as const;

/** 下限の選べる値（dB）と既定。 */
export const SPECTRO_FLOORS = [-60, -90, -120] as const;
export type SpectroFloor = (typeof SPECTRO_FLOORS)[number];
export const DEFAULT_SPECTRO_FLOOR: SpectroFloor = -90;

/**
 * 色を読めないとき（テスト）のレベル：黒から白へ等しく分けた無彩色（トークンの値はコピーしない。色の正本はトークン）。
 */
export const DEFAULT_SPECTRO_STOPS: readonly Rgba[] = [0, 0.25, 0.5, 0.75, 1].map((v): Rgba => {
  const c = Math.round(255 * v);
  return [c, c, c, 255];
});

const BLACK: Rgba = [0, 0, 0, 255];

/** u8 の値 `q` の、下限 `floor` から 0 dB への位置（0〜1）。 */
export function spectroLevel(q: number, floor: number): number {
  const lo = Math.min(-1, floor);
  return Math.min(1, Math.max(0, (specDb(q) - lo) / -lo));
}

/**
 * 256 レベルの色の表（u8 の値 → 色。`Uint32Array` の 1 要素が ImageData の 1 画素のバイトの並びのまま）。段 `stops` は暗い順で
 * 2 つ以上。
 */
export function buildSpectroLut(stops: readonly Rgba[], floor: number): Uint32Array {
  const bytes = new Uint8ClampedArray(256 * 4);
  const n = stops.length;
  for (let q = 0; q < 256; q++) {
    const pos = spectroLevel(q, floor) * (n - 1);
    const i = Math.min(Math.max(0, n - 2), Math.floor(pos));
    const u = pos - i;
    const a: Rgba = stops[i] ?? BLACK;
    const b: Rgba = stops[Math.min(n - 1, i + 1)] ?? a;
    for (let k = 0; k < 4; k++) {
      const x = a[k] ?? 0;
      const y = b[k] ?? 0;
      bytes[q * 4 + k] = Math.round(x + (y - x) * u);
    }
  }
  return new Uint32Array(bytes.buffer);
}

/** タイルを塗る：幅 = 列・高さ = 帯域の RGBA（上の行が高い帯域）。 */
export function paintSpecTile(
  tile: Pick<SpecTile, 'frames' | 'bands' | 'data'>,
  lut: Uint32Array,
): Uint8ClampedArray<ArrayBuffer> {
  const w = tile.frames;
  const h = tile.bands;
  const px = new Uint32Array(w * h);
  const data = tile.data;
  for (let c = 0; c < w; c++) {
    const base = c * h;
    for (let k = 0; k < h; k++) {
      px[(h - 1 - k) * w + c] = lut[data[base + k] ?? 0] ?? 0;
    }
  }
  return new Uint8ClampedArray(px.buffer);
}

/** 計算した色（`rgb(…)`・`rgba(…)`・`#rrggbb`）を読む。読めなければ null。 */
export function parseCssColor(value: string): Rgba | null {
  const s = value.trim();
  const hex = /^#([0-9a-f]{6})$/i.exec(s);
  if (hex?.[1]) {
    const v = Number.parseInt(hex[1], 16);
    return [(v >> 16) & 255, (v >> 8) & 255, v & 255, 255];
  }
  const fn = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)(?:\s*[,/]\s*([\d.]+%?))?\s*\)$/i.exec(
    s,
  );
  if (!fn) return null;
  const ch = (x: string | undefined) => Math.min(255, Math.max(0, Math.round(Number(x ?? 0))));
  let alpha = 255;
  const a = fn[4];
  if (a !== undefined) {
    const f = a.endsWith('%') ? Number(a.slice(0, -1)) / 100 : Number(a);
    alpha = Math.min(255, Math.max(0, Math.round(f * 255)));
  }
  return [ch(fn[1]), ch(fn[2]), ch(fn[3]), alpha];
}
