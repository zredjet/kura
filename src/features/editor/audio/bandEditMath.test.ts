import { describe, expect, it } from 'vitest';

import { editorAudio } from '../../../i18n/ja/editor/audio';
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
  clampSpectroBandFreqs,
  defaultChannelForSpectroLane,
  lanesForBandChannel,
  parseBandRegionsExact,
  patchBandRegionField,
  projectBandRegions,
  readBandRegions,
  resolveBandChannelForChannels,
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

  it('レーンの上端・下端を超える y は [20 Hz, nyquist] にクランプされる', () => {
    const nyquist = 24_000;
    const bands = specBands(48_000).length;
    expect(yToSpectroFreq(0, 50, 200, bands, nyquist)).toBeCloseTo(nyquist, 6);
    expect(yToSpectroFreq(50, 50, 200, bands, nyquist)).toBeCloseTo(nyquist, 6);
    expect(yToSpectroFreq(250, 50, 200, bands, nyquist)).toBeCloseTo(20, 6);
    expect(yToSpectroFreq(999, 50, 200, bands, nyquist)).toBeCloseTo(20, 6);
    expect(yToSpectroFreq(100, 50, 0, bands, nyquist)).toBe(20);
  });

  it('スペクトログラムのレーンの表示モードとレーン番号から既定チャンネルが決まる', () => {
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

  it('lanesForBandChannel は対象チャンネルに対応するレーンのインデックスを返す', () => {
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
    expect(bandRegionDetail(parsed[0]!, 48_000, editorAudio.bandEdit.channels)).toContain('M');
  });

  it('parseBandRegionsExact と bandRegionsJson は既存領域の正確な浮動小数精度を丸めず・1 Hz 拡張せず保持する', () => {
    const precise = {
      startFrame: 12_345,
      endFrame: 23_456,
      lowHz: 1000.1,
      highHz: 1000.5,
      gainDb: -12.345,
      featherMs: 12.375,
      featherOct: 0.125,
      channel: 'left' as const,
    };
    const parsed = parseBandRegionsExact({ regions: [precise] });
    expect(parsed).toEqual([precise]);

    // 2 個目の領域を追記しても 1 個目がビット同一で残る
    const region2 = clampBandRegion({
      startFrame: 30_000,
      endFrame: 40_000,
      lowHz: 2_000,
      highHz: 4_000,
      gainDb: -24,
      featherMs: 10,
      featherOct: 0.15,
      channel: 'all',
    });
    const serialized = bandRegionsJson([...parsed, region2]) as Record<string, unknown>[];
    expect(serialized[0]).toEqual(precise);

    // 単一フィールドだけ編集しても未編集フィールドの精度は保たれる
    const patched = patchBandRegionField(parsed[0]!, { featherMs: 25 });
    expect(patched.lowHz).toBe(1000.1);
    expect(patched.highHz).toBe(1000.5);
    expect(patched.gainDb).toBe(-12.345);
    expect(patched.featherOct).toBe(0.125);
    expect(patched.featherMs).toBe(25);
  });

  it('clampSpectroBandFreqs は 96 kHz で 35–45 kHz を拒否し、20–40 kHz を 20–30 kHz へ収める', () => {
    // 全体が 30 kHz 超 -> null（29999..30000 Hz のゴミ領域を作らない）
    expect(clampSpectroBandFreqs(35_000, 45_000, 48_000, 48_000)).toBeNull();
    expect(clampSpectroBandFreqs(30_000, 48_000, 48_000, 48_000)).toBeNull();
    // 部分重なり 20–40 kHz -> 20–30 kHz にクランプ（clamped: true）
    expect(clampSpectroBandFreqs(20_000, 40_000, 48_000, 48_000)).toEqual({
      lowHz: 20_000,
      highHz: 30_000,
      clamped: true,
    });
    // 30 kHz 以下 -> 無クランプ（clamped: false）
    expect(clampSpectroBandFreqs(800, 2_400, 48_000, 48_000)).toEqual({
      lowHz: 800,
      highHz: 2_400,
      clamped: false,
    });
  });

  it('projectBandRegions は下流 audio.trim / audio.resample を通して領域を出力フレームへ順射影する', () => {
    const base = {
      startFrame: 48_000,
      endFrame: 96_000,
      lowHz: 400,
      highHz: 2_000,
      gainDb: -24,
      featherMs: 10,
      featherOct: 0.15,
      channel: 'all' as const,
    };
    const trimmedOut = { ...base, startFrame: 0, endFrame: 10_000 };
    // 先頭 24,000 フレームを削除した trim（48 kHz 120,000 -> 96,000）
    const trimMap = [
      { outStart: 0, outEnd: 96_000, inStart: 24_000, inRate: 48_000, outRate: 48_000 },
    ];
    const projected = projectBandRegions([base, trimmedOut], trimMap);
    expect(projected).toHaveLength(1);
    expect(projected[0]!.startFrame).toBe(24_000);
    expect(projected[0]!.endFrame).toBe(72_000);

    // 下流 resample（48 kHz -> 24 kHz）も比率反映
    const resampleMap = [
      { outStart: 0, outEnd: 48_000, inStart: 24_000, inRate: 48_000, outRate: 24_000 },
    ];
    const resampled = projectBandRegions([base], resampleMap);
    expect(resampled[0]!.startFrame).toBe(12_000);
    expect(resampled[0]!.endFrame).toBe(36_000);

    // 写像不能（null）は描画を抑止して空配列
    expect(projectBandRegions([base], null)).toEqual([]);
  });

  it('6 チャンネルの 3 レーン目クリックは全チャンネル（全 6 レーン）対象になり、モノラルは all のみになる', () => {
    expect(defaultChannelForSpectroLane({ type: 'split' }, 2, 6)).toBe('all');
    expect(lanesForBandChannel('all', { type: 'split' }, 6)).toEqual([0, 1, 2, 3, 4, 5]);
    expect(resolveBandChannelForChannels('left', 1)).toBe('all');
    expect(resolveBandChannelForChannels('mid', 1)).toBe('all');
    expect(resolveBandChannelForChannels('side', 2)).toBe('side');
  });
});
