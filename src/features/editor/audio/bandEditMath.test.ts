import { describe, expect, it } from 'vitest';

import { ja } from '../../../i18n/ja';
import {
  BAND_EDIT_DEFAULT_FEATHER_MS,
  BAND_EDIT_DEFAULT_FEATHER_OCT,
  BAND_EDIT_FEATHER_MS_MAX,
  BAND_EDIT_FEATHER_OCT_MAX,
  BAND_EDIT_GAIN_MAX,
  BAND_EDIT_GAIN_MIN,
  MAX_BAND_REGIONS,
  bandRegionBadge,
  bandRegionDetail,
  bandRegionsJson,
  clampBandRegion,
  defaultChannelForSpectroLane,
  lanesForBandChannel,
  readBandRegions,
  spectroFreqToY,
  yToSpectroFreq,
} from './bandEditMath';
import { spectroFreqTicks } from './spectrogramModel';
import { specBands } from './spectrumMath';

describe('bandEditMath (スペクトログラム 1/48 オクターブ逆変換と帯域領域モデル)', () => {
  it('spectroFreqTicks の目盛り位置と yToSpectroFreq / spectroFreqToY が厳密に往復一致する（48 kHz & 44.1 kHz）', () => {
    for (const rate of [48_000, 44_100, 96_000]) {
      const nyquist = rate / 2;
      const bands = specBands(rate).length;
      const laneTop = 64;
      const laneH = 240;

      const tickFreqs = [100, 1_000, 10_000].filter((f) => f < nyquist);
      const ticks = spectroFreqTicks(bands, nyquist);
      expect(ticks).toHaveLength(tickFreqs.length);
      for (let i = 0; i < ticks.length; i++) {
        const tick = ticks[i]!;
        const freq = tickFreqs[i]!;
        const yFromTick = laneTop + (1 - tick.at) * laneH;
        const yForward = spectroFreqToY(freq, laneTop, laneH, bands, nyquist);
        expect(yForward).toBeCloseTo(yFromTick, 8);
        const fBack = yToSpectroFreq(yForward, laneTop, laneH, bands, nyquist);
        expect(fBack).toBeCloseTo(freq, 6);
      }

      for (const f of [20, 55, 250, 440, 1_000, 3_200, 12_500, nyquist]) {
        const y = spectroFreqToY(f, laneTop, laneH, bands, nyquist);
        const f2 = yToSpectroFreq(y, laneTop, laneH, bands, nyquist);
        expect(f2).toBeCloseTo(f, 6);
      }
    }
  });

  it('段の上端・下端を超える y は [20 Hz, nyquist] にクランプされる', () => {
    const nyquist = 24_000;
    const bands = specBands(48_000).length;
    expect(yToSpectroFreq(0, 50, 200, bands, nyquist)).toBeCloseTo(nyquist, 6);
    expect(yToSpectroFreq(50, 50, 200, bands, nyquist)).toBeCloseTo(nyquist, 6);
    expect(yToSpectroFreq(250, 50, 200, bands, nyquist)).toBeCloseTo(20, 6);
    expect(yToSpectroFreq(999, 50, 200, bands, nyquist)).toBeCloseTo(20, 6);
    expect(yToSpectroFreq(100, 50, 0, bands, nyquist)).toBe(20);
  });

  it('スペクトログラム段の表示モードとレーン番号から既定チャンネルが決まる', () => {
    expect(defaultChannelForSpectroLane({ type: 'split' }, 0, 2)).toBe('left');
    expect(defaultChannelForSpectroLane({ type: 'split' }, 1, 2)).toBe('right');
    expect(defaultChannelForSpectroLane({ type: 'one', channel: { type: 'mid' } }, 0, 2)).toBe(
      'mid',
    );
    expect(defaultChannelForSpectroLane({ type: 'one', channel: { type: 'side' } }, 0, 2)).toBe(
      'side',
    );
    expect(defaultChannelForSpectroLane({ type: 'one', channel: { type: 'sum' } }, 0, 2)).toBe(
      'all',
    );
    expect(
      defaultChannelForSpectroLane({ type: 'one', channel: { type: 'index', index: 1 } }, 0, 2),
    ).toBe('right');
    expect(defaultChannelForSpectroLane({ type: 'split' }, 0, 1)).toBe('all');
  });

  it('lanesForBandChannel は対象チャンネルに対応する段インデックスを返す', () => {
    expect(lanesForBandChannel('left', { type: 'split' }, 2)).toEqual([0]);
    expect(lanesForBandChannel('right', { type: 'split' }, 2)).toEqual([1]);
    expect(lanesForBandChannel('all', { type: 'split' }, 2)).toEqual([0, 1]);
    expect(lanesForBandChannel('left', { type: 'one', channel: { type: 'sum' } }, 1)).toEqual([0]);
  });

  it('clampBandRegion / readBandRegions / bandRegionsJson が契約範囲を守って往復する', () => {
    expect(MAX_BAND_REGIONS).toBe(64);
    const clamped = clampBandRegion({
      startFrame: -50,
      endFrame: -10,
      lowHz: -5,
      highHz: 50_000,
      gainDb: -999,
      featherMs: 999,
      featherOct: 99,
      channel: 'side',
    });
    expect(clamped).toEqual({
      startFrame: 0,
      endFrame: 1,
      lowHz: 0,
      highHz: 30_000,
      gainDb: BAND_EDIT_GAIN_MIN,
      featherMs: BAND_EDIT_FEATHER_MS_MAX,
      featherOct: BAND_EDIT_FEATHER_OCT_MAX,
      channel: 'side',
    });

    const json = bandRegionsJson([
      {
        startFrame: 1_000,
        endFrame: 4_000,
        lowHz: 800,
        highHz: 2_400,
        gainDb: BAND_EDIT_GAIN_MAX,
        featherMs: BAND_EDIT_DEFAULT_FEATHER_MS,
        featherOct: BAND_EDIT_DEFAULT_FEATHER_OCT,
        channel: 'mid',
      },
    ]);
    const parsed = readBandRegions({ regions: json });
    expect(parsed).toHaveLength(1);
    expect(parsed[0]).toEqual({
      startFrame: 1_000,
      endFrame: 4_000,
      lowHz: 800,
      highHz: 2_400,
      gainDb: 24,
      featherMs: 10,
      featherOct: 0.15,
      channel: 'mid',
    });

    expect(bandRegionBadge(parsed[0]!, 48_000)).toContain('800');
    expect(bandRegionDetail(parsed[0]!, 48_000, ja.editor.audio.bandEdit.channels)).toContain('M');
  });
});
