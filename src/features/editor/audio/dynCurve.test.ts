import { describe, expect, it } from 'vitest';

import {
  axisOf,
  clampStep,
  type CompressCurve,
  compressOut,
  CURVE_MIN_DB,
  curvePath,
  dbOfAxis,
  limitOut,
  punchReduction,
  RATIO_MAX,
  ratioThrough,
  readCompress,
  readLimit,
  staticReduction,
} from './dynCurve';

const base: CompressCurve = {
  style: 'clean',
  thresholdDb: -20,
  ratio: 4,
  kneeDb: 0,
  rangeDb: 60,
  mix: 100,
  gainDb: 0,
};

describe('伝達の曲線（M18 段 5）', () => {
  it('引数を読む：足りない値はエンジンの既定、比は数か ∞', () => {
    expect(readCompress({})).toEqual({
      style: 'clean',
      thresholdDb: -18,
      ratio: 4,
      kneeDb: 6,
      rangeDb: 60,
      mix: 100,
      gainDb: 0,
    });
    expect(readCompress({ style: 'punch', ratio: 'inf', thresholdDb: -30 })).toMatchObject({
      style: 'punch',
      ratio: 'inf',
      thresholdDb: -30,
    });
    expect(readCompress({ style: 'x', ratio: 'y' })).toMatchObject({ style: 'clean', ratio: 4 });
    expect(readLimit({ ceilingDb: -0.3 })).toEqual({ ceilingDb: -0.3, inputGainDb: 0 });
  });

  it('静的な曲線：しきい値より下は 0、上は (1 − 1/R)(x − T)、∞ はしきい値で平ら、range で止める', () => {
    expect(staticReduction(-30, base)).toBe(0);
    expect(staticReduction(-20, base)).toBe(0);
    expect(staticReduction(-8, base)).toBeCloseTo(9, 10);
    expect(staticReduction(-8, { ...base, ratio: 'inf' })).toBeCloseTo(12, 10);
    expect(staticReduction(-8, { ...base, rangeDb: 5 })).toBe(5);
    // 比 1 は何もしない
    expect(staticReduction(0, { ...base, ratio: 1 })).toBe(0);
  });

  it('滑らかなニー：幅の外は折れ線と同じ、中央は (1 − 1/R)(W/2)²/(2W)、端でつながる', () => {
    const c = { ...base, kneeDb: 12 };
    expect(staticReduction(-26, c)).toBe(0);
    expect(staticReduction(-14, c)).toBeCloseTo(0.75 * 6, 10);
    expect(staticReduction(-20, c)).toBeCloseTo((0.75 * 36) / 24, 10);
    expect(staticReduction(-14 - 1e-9, c)).toBeCloseTo(staticReduction(-14, c), 6);
  });

  it('パンチ（帰還）：定常の圧縮量 y = 曲線(x − y)。ニーの外では s(x − T)/(1 + s)、∞ は 2:1 と同じ', () => {
    const c = { ...base, style: 'punch' as const };
    const s = 0.75;
    expect(punchReduction(-8, c)).toBeCloseTo((s * 12) / (1 + s), 9);
    expect(punchReduction(-30, c)).toBe(0);
    expect(punchReduction(-8, { ...c, ratio: 'inf' })).toBeCloseTo(6, 9);
    // 出力は静的な曲線より浅い
    expect(compressOut(-8, c)).toBeGreaterThan(compressOut(-8, base));
  });

  it('出力：x − 圧縮量 + 利得。混ぜる割合は同じ位相の和', () => {
    expect(compressOut(-8, base)).toBeCloseTo(-17, 10);
    expect(compressOut(-8, { ...base, gainDb: 3 })).toBeCloseTo(-14, 10);
    const half = compressOut(-8, { ...base, mix: 50 });
    const g = 10 ** (-9 / 20);
    expect(half).toBeCloseTo(-8 + 20 * Math.log10(0.5 * g + 0.5), 10);
    expect(compressOut(-8, { ...base, mix: 0 })).toBeCloseTo(-8, 10);
  });

  it('リミッター：入力の利得だけ上げ、上限で平ら', () => {
    const c = { ceilingDb: -1, inputGainDb: 6 };
    expect(limitOut(-30, c)).toBe(-24);
    expect(limitOut(-7, c)).toBe(-1);
    expect(limitOut(0, c)).toBe(-1);
  });

  it('比のドラッグ：点を通る比（クリーンは (x − T)/(y − T)、パンチは帰還を解く）。範囲に収めて 0.1 に丸める', () => {
    expect(ratioThrough(-8, -17, -20)).toBe(4);
    expect(ratioThrough(-8, -8, -20)).toBe(1);
    expect(ratioThrough(-8, -2, -20)).toBe(1);
    expect(ratioThrough(-8, -20, -20)).toBe(RATIO_MAX);
    expect(ratioThrough(-25, -30, -20)).toBeNull();
    // パンチ：求めた比で描いた出力が点を通る
    const punch = { ...base, style: 'punch' as const };
    const y = compressOut(-8, punch);
    expect(ratioThrough(-8, y, -20, 'punch')).toBe(4);
    // 圧縮量が (x − T)/2 以上は ∞ でも届かない：上限
    expect(ratioThrough(-8, -14.5, -20, 'punch')).toBe(RATIO_MAX);
  });

  it('軸：−60〜0 dB を 0〜size に（範囲の外もコピーする）。曲線の path は M から始まり steps + 1 点', () => {
    expect(axisOf(CURVE_MIN_DB, 176)).toBe(0);
    expect(axisOf(0, 176)).toBe(176);
    expect(axisOf(-30, 176)).toBe(88);
    expect(dbOfAxis(88, 176)).toBe(-30);
    expect(dbOfAxis(axisOf(-12.5, 200), 200)).toBeCloseTo(-12.5, 10);
    const d = curvePath((x) => x, 100, 4);
    expect(d).toBe('M0.00,100.00 L25.00,75.00 L50.00,50.00 L75.00,25.00 L100.00,0.00');
    // 出力が −∞（混ぜる割合 0 で利得 −∞ のような）なら下の外
    expect(curvePath(() => Number.NEGATIVE_INFINITY, 10, 1)).toBe('M0.00,20.00 L10.00,20.00');
  });

  it('刻みに丸める', () => {
    expect(clampStep(-61, -60, 0, 0.1)).toBe(-60);
    expect(clampStep(-12.34, -60, 0, 0.1)).toBeCloseTo(-12.3, 10);
    expect(clampStep(3, -60, 0, 0.1)).toBe(0);
  });
});
