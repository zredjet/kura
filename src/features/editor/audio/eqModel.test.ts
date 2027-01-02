import { describe, expect, it } from 'vitest';

import { EQ_LIMITS } from '../../../ipc/editConstants';
import {
  approxCompatible,
  bandPoint,
  bandsJson,
  bandsParamOf,
  bandwidthOct,
  canMove,
  clampDynamic,
  clampFreq,
  clampGain,
  clampQ,
  dbText,
  freqText,
  isMoving,
  newBell,
  newDynamic,
  qFromHandle,
  qHandles,
  qOfBandwidth,
  readEq,
  readEqOf,
  soloBandOf,
  withType,
} from './eqModel';

describe('イコライザの引数を画面で扱う', () => {
  it('引数を読む（足りない欄は EQ_LIMITS の既定）', () => {
    const p = readEq({
      bands: [
        { type: 'lowCut', freq: 80 },
        { type: 'x', freq: 'a' },
      ],
      phase: 'minimum',
    });
    expect(p.bands[0]).toEqual({
      type: 'lowCut',
      freq: 80,
      gainDb: 0,
      q: EQ_LIMITS.defaultQ,
      slope: EQ_LIMITS.defaultSlope,
      channel: 'all',
      enabled: true,
    });
    expect(p.bands[1]?.type).toBe('bell');
    expect(p.bands[1]?.freq).toBe(1_000);
    expect(p.gainDb).toBe(0);
    expect(readEq(undefined)).toEqual({ bands: [], phase: 'minimum', gainDb: 0 });
  });

  it('動き（M18 段 4）：ベル・シェルフの `dynamic` を読み書きで落とさず、動かせない型では読まない', () => {
    const d = { thresholdDb: -30, rangeDb: 6, attackMs: 2, releaseMs: 300, ratio: 8 };
    const p = readEq({
      bands: [
        { type: 'bell', freq: 1_000, dynamic: d },
        { type: 'lowShelf', freq: 100, dynamic: { rangeDb: -40 } },
        { type: 'lowCut', freq: 80, dynamic: d },
        { type: 'highShelf', freq: 8_000 },
      ],
    });
    expect(p.bands[0]?.dynamic).toEqual(d);
    // 足りない欄は既定、範囲の外は収める
    expect(p.bands[1]?.dynamic).toEqual({ ...newDynamic(), rangeDb: -EQ_LIMITS.dynamic.rangeMax });
    expect(p.bands[2]?.dynamic).toBeUndefined();
    expect(p.bands[3]?.dynamic).toBeUndefined();
    // 書き出し：動きのないバンドは `dynamic` を書かない（v1 と同じ正規の形）。往復で同じ
    const json = bandsJson(p.bands) as unknown as Record<string, unknown>[];
    expect(json[0]?.dynamic).toEqual(d);
    expect('dynamic' in (json[3] ?? {})).toBe(false);
    expect(readEq({ bands: bandsJson(p.bands) }).bands).toEqual(p.bands);
    // 既定は bindings の値
    expect(newDynamic()).toEqual({
      thresholdDb: EQ_LIMITS.dynamic.defaultThreshold,
      rangeDb: EQ_LIMITS.dynamic.defaultRange,
      attackMs: EQ_LIMITS.dynamic.defaultAttack,
      releaseMs: EQ_LIMITS.dynamic.defaultRelease,
      ratio: EQ_LIMITS.dynamic.defaultRatio,
    });
  });

  it('動き：型を替えるとき、動かせない型なら外し、ベル・シェルフの間なら残す', () => {
    const b = { ...newBell(1_000, 3, 10), dynamic: newDynamic() };
    expect(canMove('bell') && canMove('lowShelf') && canMove('highShelf')).toBe(true);
    expect(canMove('tilt') || canMove('notch') || canMove('lowCut')).toBe(false);
    const shelf = withType(b, 'highShelf');
    expect(shelf.dynamic).toEqual(b.dynamic);
    expect(shelf.q).toBe(EQ_LIMITS.shelfQMax);
    const notch = withType(b, 'notch');
    expect('dynamic' in notch).toBe(false);
    expect(notch.q).toBe(10);
    // 型だけ書き換えた（`dynamic` が残った）バンドでも、動かせない型なら `dynamic` を書き出さない（Rust は拒否する）
    const stale = bandsJson([{ ...b, type: 'lowCut' }]) as unknown as Record<string, unknown>[];
    expect('dynamic' in (stale[0] ?? {})).toBe(false);
  });

  it('動き：動くのはオンで動かせる型・動く幅が 0 でないバンドだけ', () => {
    const b = { ...newBell(1_000, 3), dynamic: newDynamic() };
    expect(isMoving(b)).toBe(true);
    expect(isMoving(newBell(1_000, 3))).toBe(false);
    expect(isMoving({ ...b, enabled: false })).toBe(false);
    expect(isMoving({ ...b, type: 'notch' })).toBe(false);
    expect(isMoving({ ...b, dynamic: { ...newDynamic(), rangeDb: 0 } })).toBe(false);
  });

  it('動き：欄の範囲に収める', () => {
    const l = EQ_LIMITS.dynamic;
    expect(clampDynamic('thresholdDb', -100)).toBe(l.thresholdMin);
    expect(clampDynamic('thresholdDb', 5)).toBe(l.thresholdMax);
    expect(clampDynamic('rangeDb', 50)).toBe(l.rangeMax);
    expect(clampDynamic('rangeDb', -50)).toBe(-l.rangeMax);
    expect(clampDynamic('attackMs', 0)).toBe(l.attackMin);
    expect(clampDynamic('releaseMs', 9_000)).toBe(l.releaseMax);
    expect(clampDynamic('ratio', 0.5)).toBe(l.ratioMin);
    expect(clampDynamic('ratio', 4)).toBe(4);
  });

  it('範囲に収める（周波数はレートの 0.49 まで・シェルフの Q は 4 まで）', () => {
    expect(clampFreq(5, 48_000)).toBe(EQ_LIMITS.freqMin);
    expect(clampFreq(30_000, 48_000)).toBeCloseTo(48_000 * 0.49, 9);
    expect(clampGain(50)).toBe(30);
    expect(clampGain(-50)).toBe(-30);
    expect(clampQ(10, 'lowShelf')).toBe(4);
    expect(clampQ(10, 'bell')).toBe(10);
    expect(clampQ(0.01, 'bell')).toBe(EQ_LIMITS.qMin);
  });

  it('点の位置：ベル・シェルフ・チルトは利得、カット・ノッチ・バンドパスは 0 dB の線', () => {
    expect(bandPoint(newBell(1_000, -5))).toEqual({ freq: 1_000, db: -5 });
    expect(bandPoint({ ...newBell(100, 6), type: 'lowCut' })).toEqual({ freq: 100, db: 0 });
    expect(bandPoint({ ...newBell(2_000, 3), type: 'tilt' })).toEqual({ freq: 2_000, db: 3 });
  });

  it('Q と帯域の幅は往復し、Q のマーカーを動かすと Q が変わる（Q を使わない型はマーカーなし）', () => {
    expect(qOfBandwidth(bandwidthOct(2))).toBeCloseTo(2, 9);
    const b = newBell(1_000, 0, 1.4);
    const h = qHandles(b);
    expect(h).not.toBeNull();
    expect(qFromHandle(b, h?.hi ?? 0)).toBeCloseTo(1.4, 6);
    expect(qFromHandle(b, 1_000 * Math.pow(2, 0.25))).toBeGreaterThan(1.4);
    expect(qHandles({ ...b, type: 'highCut' })).toBeNull();
  });

  it('「前 ＋ 曲線」で後を描けるのは、オンのバンドのチャンネルが表示と合うときだけ', () => {
    const all = newBell(1_000, 3);
    const mid = { ...newBell(1_000, 3), channel: 'mid' as const };
    expect(approxCompatible([all], { type: 'sum' })).toBe(true);
    expect(approxCompatible([all, mid], { type: 'sum' })).toBe(false);
    expect(approxCompatible([all, mid], { type: 'mid' })).toBe(true);
    expect(approxCompatible([{ ...mid, enabled: false }], { type: 'sum' })).toBe(true);
    expect(approxCompatible([{ ...all, channel: 'left' }], { type: 'index', index: 0 })).toBe(true);
    expect(approxCompatible([{ ...all, channel: 'left' }], { type: 'index', index: 1 })).toBe(
      false,
    );
    // 動くバンドがあれば、チャンネルが合っても描けない（利得が入力で変わる）
    const moving = { ...all, dynamic: newDynamic() };
    expect(approxCompatible([moving], { type: 'sum' })).toBe(false);
    expect(approxCompatible([{ ...moving, enabled: false }], { type: 'sum' })).toBe(true);
  });

  it('ソロの帯域（M17 段 6）：ベル・ノッチ・バンドパスは中心と Q、シェルフ・カットは境で 1 オクターブ、チルトはなし', () => {
    const bell = newBell(2_800, -5, 6);
    expect(soloBandOf(bell)).toEqual({ freq: 2_800, q: 6 });
    expect(soloBandOf({ ...bell, type: 'notch' })).toEqual({ freq: 2_800, q: 6 });
    expect(soloBandOf({ ...bell, type: 'bandPass' })).toEqual({ freq: 2_800, q: 6 });
    for (const type of ['lowShelf', 'highShelf', 'lowCut', 'highCut'] as const) {
      const solo = soloBandOf({ ...bell, type });
      expect(solo?.freq).toBe(2_800);
      expect(bandwidthOct(solo?.q ?? 0)).toBeCloseTo(1, 9);
    }
    expect(soloBandOf({ ...bell, type: 'tilt' })).toBeNull();
  });

  it('書き方：「2.80 kHz」「−5.0 dB」', () => {
    expect(freqText(2_800)).toBe('2.80 kHz');
    expect(dbText(-5)).toBe('−5.0 dB');
    expect(dbText(3.25)).toBe('3.3 dB');
    expect(dbText(-0.01)).toBe('0.0 dB');
  });
});

describe('サイドチェーンのフィルタを面で扱う（M18 段 5）', () => {
  it('コンプレッサーは sidechain を最小位相・利得 0 で読み、動きは落とす。ほかは bands', () => {
    expect(bandsParamOf('audio.compress')).toBe('sidechain');
    expect(bandsParamOf('audio.eq')).toBe('bands');
    expect(bandsParamOf(undefined)).toBe('bands');
    const dyn = { thresholdDb: -20, rangeDb: -6, attackMs: 10, releaseMs: 100, ratio: 2 };
    const p = readEqOf('audio.compress', {
      thresholdDb: -18,
      sidechain: [{ type: 'bell', freq: 200, gainDb: 3, dynamic: dyn }],
    });
    expect(p.phase).toBe('minimum');
    expect(p.gainDb).toBe(0);
    expect(p.bands).toHaveLength(1);
    expect(p.bands[0]).toMatchObject({ type: 'bell', freq: 200, gainDb: 3 });
    expect(p.bands[0]?.dynamic).toBeUndefined();
    expect(readEqOf('audio.compress', {}).bands).toEqual([]);
    expect(readEqOf('audio.compress', null).bands).toEqual([]);
    // イコライザは今までどおり
    expect(readEqOf('audio.eq', { bands: [], phase: 'linear', gainDb: 2 })).toEqual({
      bands: [],
      phase: 'linear',
      gainDb: 2,
    });
  });
});
