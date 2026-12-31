import { describe, expect, it } from 'vitest';

import {
  DEFAULT_SPECTRO_STOPS,
  type Rgba,
  buildSpectroLut,
  paintSpecTile,
  parseCssColor,
  spectroLevel,
} from './spectroLut';

/** 表の 1 レベルを RGBA に。 */
function rgba(lut: Uint32Array, q: number): number[] {
  return [...new Uint8Array(lut.buffer, q * 4, 4)];
}

/** u8 の値（dB = q/2 − 120）。 */
const q = (db: number) => (db + 120) * 2;

describe('スペクトログラムの色の表', () => {
  it('無彩色のレベルなら、どの値も無彩色で、明るさは下限から 0 dB へ単調に増える', () => {
    for (const floor of [-60, -90, -120]) {
      const lut = buildSpectroLut(DEFAULT_SPECTRO_STOPS, floor);
      let last = -1;
      for (let v = 0; v < 256; v++) {
        const [r, g, b, a] = rgba(lut, v);
        expect(r).toBe(g);
        expect(g).toBe(b);
        expect(a).toBe(255);
        expect(r).toBeGreaterThanOrEqual(last);
        last = r ?? 0;
      }
    }
  });

  it('下限より下は最も暗いレベル、0 dB から上は最も明るいレベル。レベルの間は直線', () => {
    const stops: Rgba[] = [
      [0, 0, 0, 255],
      [40, 40, 40, 255],
      [80, 80, 80, 255],
      [120, 120, 120, 255],
      [200, 200, 200, 255],
    ];
    const lut = buildSpectroLut(stops, -90);
    expect(rgba(lut, 0)).toEqual([0, 0, 0, 255]);
    expect(rgba(lut, q(-90))).toEqual([0, 0, 0, 255]);
    expect(rgba(lut, q(0))).toEqual([200, 200, 200, 255]);
    expect(rgba(lut, 255)).toEqual([200, 200, 200, 255]);
    // −45 dB は中央（3 つ目）のレベル、−22.5 dB は 4 つ目のレベル、−11 dB は 4 つ目と 5 つ目の間
    expect(rgba(lut, q(-45))).toEqual([80, 80, 80, 255]);
    expect(rgba(lut, q(-22.5))).toEqual([120, 120, 120, 255]);
    const v = Math.round(120 + 80 * ((79 / 90) * 4 - 3));
    expect(rgba(lut, q(-11))).toEqual([v, v, v, 255]);
    // 下限が浅いほど、同じ dB が暗い（範囲が狭い）
    const shallow = buildSpectroLut(stops, -60);
    expect(rgba(shallow, q(-50))[0]).toBeLessThan(rgba(lut, q(-50))[0] ?? 0);
    expect(spectroLevel(q(-60), -60)).toBe(0);
    expect(spectroLevel(q(-30), -60)).toBe(0.5);
  });

  it('タイルを塗ると、幅は列・高さは帯域で、上の行が高い帯域', () => {
    const lut = buildSpectroLut(DEFAULT_SPECTRO_STOPS, -90);
    // 2 列 × 3 帯域：列 0 は帯域 0 だけ明るい、列 1 は帯域 2 だけ明るい
    const data = new Uint8Array([q(0), 0, 0, 0, 0, q(0)]);
    const px = paintSpecTile({ frames: 2, bands: 3, data }, lut);
    expect(px.length).toBe(2 * 3 * 4);
    const at = (x: number, y: number) => [...px.slice((y * 2 + x) * 4, (y * 2 + x) * 4 + 4)];
    const bright = rgba(lut, q(0));
    const dark = rgba(lut, 0);
    expect(at(0, 2)).toEqual(bright);
    expect(at(0, 0)).toEqual(dark);
    expect(at(1, 0)).toEqual(bright);
    expect(at(1, 2)).toEqual(dark);
  });

  it('計算した色を読む', () => {
    expect(parseCssColor('rgb(38, 38, 43)')).toEqual([38, 38, 43, 255]);
    expect(parseCssColor('rgba(10, 20, 30, 0.5)')).toEqual([10, 20, 30, 128]);
    expect(parseCssColor('rgb(1 2 3 / 50%)')).toEqual([1, 2, 3, 128]);
    expect(parseCssColor('#26262B')).toEqual([38, 38, 43, 255]);
    expect(parseCssColor('color(srgb 1 1 1)')).toBeNull();
    expect(parseCssColor('')).toBeNull();
  });
});
