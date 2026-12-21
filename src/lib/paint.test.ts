import { describe, expect, it } from 'vitest';

import fixedInvalidText from '../../crates/kura-engine/tests/vectors/paint/fixed-points-invalid.json?raw';
import fixedValidText from '../../crates/kura-engine/tests/vectors/paint/fixed-points-valid.json?raw';
import overText from '../../crates/kura-engine/tests/vectors/paint/over.json?raw';
import invalidText from '../../crates/kura-engine/tests/vectors/paint/points-invalid.json?raw';
import validText from '../../crates/kura-engine/tests/vectors/paint/points-valid.json?raw';
import softDabsText from '../../crates/kura-engine/tests/vectors/paint/soft-dabs.json?raw';
import softStrokesText from '../../crates/kura-engine/tests/vectors/paint/soft-strokes.json?raw';
import strokesText from '../../crates/kura-engine/tests/vectors/paint/strokes.json?raw';

import {
  type BrushShape,
  FIXED_COORD_LIMIT,
  FIXED_SCALE,
  PulledStringStabilizer,
  type SoftBlendMode,
  type SoftBrush,
  type SoftTool,
  applySoftStrokeRgba8,
  dabCoverage,
  over8,
  packFixedPoints,
  packPoints,
  path,
  softBrushRadii,
  softBrushStep,
  softStrokeDabs,
  stabilizePulledString,
  strokePixels,
  unpackFixedPoints,
  unpackPoints,
} from './paint';

interface StrokeCase {
  name: string;
  width: number;
  height: number;
  brush: { shape: BrushShape; size: number };
  pixelPerfect: boolean;
  points: [number, number][];
  packed: string;
  path: [number, number][];
  pixels: [number, number][];
}

interface OverCase {
  fmt: string;
  dst: number[];
  src: number[];
  out: number[];
}

interface SoftCoverageCase {
  name: string;
  brush: SoftBrush;
  dx: number;
  dy: number;
  cov: number;
}

interface SoftDabCase {
  name: string;
  brush: SoftBrush;
  points: [number, number][];
  carryRem: number;
  skipFirst: boolean;
  step: number;
  dabs: [number, number][];
  rem: number;
}

interface SoftStrokeCase {
  name: string;
  width: number;
  height: number;
  tool: SoftTool;
  color: [number, number, number, number] | null;
  blend: SoftBlendMode;
  brush: SoftBrush;
  flow: number;
  opacity: number;
  points: [number, number][];
  beforeHex: string;
  afterHex: string;
}

function hexToBytes(hex: string): Uint8Array {
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

function bytesToHex(bytes: Uint8Array): string {
  let out = '';
  for (const b of bytes) {
    out += b.toString(16).padStart(2, '0');
  }
  return out;
}

const strokes = (JSON.parse(strokesText) as { cases: StrokeCase[] }).cases;
const overs = (JSON.parse(overText) as { cases: OverCase[] }).cases;
const invalid = (JSON.parse(invalidText) as { cases: { name: string; packed: string }[] }).cases;
const valid = (
  JSON.parse(validText) as {
    cases: { name: string; points: [number, number][]; packed: string }[];
  }
).cases;
const fixedValid = (
  JSON.parse(fixedValidText) as {
    cases: { name: string; points: [number, number][]; packed: string }[];
  }
).cases;
const fixedInvalid = (JSON.parse(fixedInvalidText) as { cases: { name: string; packed: string }[] })
  .cases;
const softDabs = JSON.parse(softDabsText) as {
  coverageCases: SoftCoverageCase[];
  dabCases: SoftDabCase[];
};
const softStrokes = (JSON.parse(softStrokesText) as { cases: SoftStrokeCase[] }).cases;

// エンジンが凍結したベクタと同じ結果になること（docs/editing.md §10、E21）
describe('描画の規則（エンジンと共有のベクタ）', () => {
  it('ベクタがある', () => {
    expect(strokes.length).toBeGreaterThan(10);
    expect(overs.length).toBeGreaterThan(5);
  });

  for (const c of strokes) {
    it(`ストローク：${c.name}`, () => {
      expect(packPoints(c.points)).toBe(c.packed);
      expect(unpackPoints(c.packed)).toEqual(c.points);
      expect(path(c.points, c.pixelPerfect)).toEqual(c.path);
      expect(strokePixels(c.points, c.brush, c.pixelPerfect, c.width, c.height)).toEqual(c.pixels);
    });
  }

  it('重ねる式', () => {
    for (const c of overs) {
      expect(over8(c.dst, c.src)).toEqual(c.out);
    }
  });

  for (const c of valid) {
    it(`読める点の列の境界：${c.name}`, () => {
      expect(packPoints(c.points)).toBe(c.packed);
      expect(unpackPoints(c.packed)).toEqual(c.points);
    });
  }

  for (const c of invalid) {
    it(`読めない点の列：${c.name}`, () => {
      expect(unpackPoints(c.packed)).toBeNull();
    });
  }

  it('正規でない点の列は読まない', () => {
    expect(unpackPoints('A')).toBeNull();
    expect(unpackPoints('AAB')).toBeNull();
    expect(unpackPoints('gA')).toBeNull();
    expect(unpackPoints('A*A')).toBeNull();
    expect(unpackPoints('')).toEqual([]);
  });
});

// M23 段 1：固定小数点点列・柔らかい筆のダブ・15 合成モード＆消しゴムの 1 ビット一致（docs/editing.md §23.2、E76）
describe('柔らかい筆の規則（エンジンと共有のベクタ）', () => {
  it('共有ベクタがある', () => {
    expect(fixedValid.length).toBeGreaterThanOrEqual(5);
    expect(fixedInvalid.length).toBeGreaterThanOrEqual(10);
    expect(softDabs.coverageCases.length).toBeGreaterThan(50);
    expect(softDabs.dabCases.length).toBeGreaterThanOrEqual(5);
    expect(softStrokes.length).toBeGreaterThanOrEqual(20);
  });

  for (const c of fixedValid) {
    it(`読める固定小数点点列：${c.name}`, () => {
      expect(packFixedPoints(c.points)).toBe(c.packed);
      expect(unpackFixedPoints(c.packed)).toEqual(c.points);
    });
  }

  for (const c of fixedInvalid) {
    it(`読めない固定小数点点列：${c.name}`, () => {
      expect(unpackFixedPoints(c.packed)).toBeNull();
    });
  }

  it('ダブのカバレッジ式（全サイズ・硬さ・丸四角）', () => {
    for (const c of softDabs.coverageCases) {
      const { rIn, rOut, span } = softBrushRadii(c.brush);
      expect(dabCoverage(c.brush.shape, c.dx, c.dy, rIn, rOut, span), c.name).toBe(c.cov);
    }
  });

  for (const c of softDabs.dabCases) {
    it(`ダブ列配置と carry_rem：${c.name}`, () => {
      expect(softBrushStep(c.brush)).toBe(c.step);
      const got = softStrokeDabs(c.points, c.brush, {
        carryRem: c.carryRem,
        skipFirst: c.skipFirst,
      });
      expect(got.dabs).toEqual(c.dabs);
      expect(got.rem).toBe(c.rem);
    });
  }

  for (const c of softStrokes) {
    it(`柔らかいストローク RGBA8：${c.name}`, () => {
      const buf = hexToBytes(c.beforeHex);
      applySoftStrokeRgba8(buf, c.width, c.height, {
        tool: c.tool,
        color: c.color,
        blend: c.blend,
        brush: c.brush,
        flow: c.flow,
        opacity: c.opacity,
        points: c.points,
      });
      expect(bytesToHex(buf)).toBe(c.afterHex);
    });
  }

  it('固定小数点境界値定数が仕様と一致する', () => {
    expect(FIXED_SCALE).toBe(256);
    expect(FIXED_COORD_LIMIT).toBe(2 ** 31 * 256);
  });
});

describe('手ぶれ補正 Pulled String（docs/editing.md §23.2）', () => {
  it('空列は空を返す', () => {
    expect(stabilizePulledString([], 10)).toEqual([]);
  });

  it('stabilizer = 0 は入力点列を無加工で通す', () => {
    const pts: [number, number][] = [
      [100, 200],
      [110, 205],
      [500, 900],
    ];
    expect(stabilizePulledString(pts, 0)).toEqual(pts);
  });

  it('単クリックや移動量 ≤ R_stab の微小ドラッグでも始点 1 点を必ず返す', () => {
    // stabilizer = 10 px -> R_stab = 2560
    expect(stabilizePulledString([[1024, 2048]], 10)).toEqual([[1024, 2048]]);
    expect(
      stabilizePulledString(
        [
          [1024, 2048],
          [1024 + 2560, 2048],
          [1024, 2048 - 2560],
        ],
        10,
      ),
    ).toEqual([[1024, 2048]]);
  });

  it('移動量 > R_stab でゼロ方向切り捨て除算により紐先が追従し、離した際に末尾へ飛びつかない', () => {
    // stabilizer = 4 px -> R_stab = 1024
    // P0 = (0, 0)
    // Q1 = (3072, 4096) -> dist = 5120, move = 5120 - 1024 = 4096
    // dx * move / dist = 3072 * 4096 / 5120 = 2457.6 -> trunc 2457
    // dy * move / dist = 4096 * 4096 / 5120 = 3276.8 -> trunc 3276
    // Q2 = (2600, 3400) -> dist = isqrt((2600-2457)^2 + (3400-3276)^2) = isqrt(20449 + 15376) = 189 <= 1024 (出ない)
    const got = stabilizePulledString(
      [
        [0, 0],
        [3072, 4096],
        [2600, 3400],
      ],
      4,
    );
    expect(got).toEqual([
      [0, 0],
      [2457, 3276],
    ]);
  });

  it('負方向移動でもゼロ方向切り捨て除算で対称に動く', () => {
    const got = stabilizePulledString(
      [
        [0, 0],
        [-3072, -4096],
      ],
      4,
    );
    expect(got).toEqual([
      [0, 0],
      [-2457, -3276],
    ]);
  });

  it('PulledStringStabilizer の逐次 push は一括 stabilizePulledString と完全一致する', () => {
    const raw: [number, number][] = [
      [128, 256],
      [500, 600],
      [3000, 1200],
      [3100, 1300],
      [7000, -4000],
    ];
    const stab = new PulledStringStabilizer(8);
    const streamed: [number, number][] = [];
    for (const p of raw) {
      const out = stab.push(p);
      if (out !== null) streamed.push([out[0], out[1]]);
    }
    expect(streamed).toEqual(stabilizePulledString(raw, 8));
  });
});
