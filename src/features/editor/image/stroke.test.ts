import { describe, expect, it } from 'vitest';

import strokesText from '../../../../crates/kura-engine/tests/vectors/paint/strokes.json?raw';

import {
  applySoftStrokeRgba8,
  type BrushShape,
  type Point,
  softStrokeDabs,
  strokePixels,
  unpackFixedPoints,
  unpackPoints,
} from '../../../lib/paint';
import {
  createHealMaskOverlay,
  HealStrokeBuilder,
  resolveHealMaskRgba,
  RetouchStreamBuilder,
} from './retouchStream';
import {
  fillAction,
  GradientOverlay,
  type GradientSpec,
  gradientAction,
  OverlayTracker,
  overlayMode,
  SoftStrokeBuilder,
  type SoftStrokeSpec,
  StrokeBuilder,
  StrokeOverlay,
  type StrokeSpec,
  snapGradientEnd,
  softOverlayMode,
  softStrokeAction,
  strokeAction,
} from './stroke';

interface StrokeCase {
  name: string;
  width: number;
  height: number;
  brush: { shape: BrushShape; size: number };
  pixelPerfect: boolean;
  points: [number, number][];
}

const vectors = (JSON.parse(strokesText) as { cases: StrokeCase[] }).cases;

function spec(over: Partial<StrokeSpec> = {}): StrokeSpec {
  return {
    tool: 'pen',
    color: { rgba: [255, 0, 0, 255], index: null },
    blend: 'over',
    brush: { shape: 'square', size: 1 },
    pixelPerfect: false,
    frame: 0,
    bounds: { x: 0, y: 0, w: 64, h: 64 },
    indexed: false,
    ...over,
  };
}

/** 点を 1 つずつ足して置いた画素（範囲の中だけ。行の順）。 */
function incremental(s: StrokeSpec, points: readonly Point[]): Point[] {
  const overlay = new StrokeOverlay(s.frame, s.bounds, 'over', [0, 0, 0, 255]);
  const placed = new Set<string>();
  const b = new StrokeBuilder(s, (x, y) => {
    if (overlay.plot(x, y)) placed.add(`${x},${y}`);
  });
  for (const p of points) b.add(p);
  b.finish();
  return [...placed]
    .map((k) => k.split(',').map(Number) as unknown as Point)
    .sort((a, c) => a[1] - c[1] || a[0] - c[0]);
}

/** 決まったシードの擬似乱数（テストを毎回同じにする）。 */
function rng(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0;
    return s / 2 ** 32;
  };
}

describe('仮のストローク（StrokeBuilder）', () => {
  it.each(vectors)('共有のベクタ「$name」：点を 1 つずつ足して置いた画素がエンジンと同じ', (c) => {
    const s = spec({
      brush: c.brush,
      pixelPerfect: c.pixelPerfect,
      bounds: { x: 0, y: 0, w: c.width, h: c.height },
    });
    expect(incremental(s, c.points)).toEqual(
      strokePixels(c.points, c.brush, c.pixelPerfect, c.width, c.height),
    );
  });

  it('乱数の点の列でも、足しながら置いた画素は全体で求めたものと同じ', () => {
    const next = rng(7);
    for (let trial = 0; trial < 60; trial++) {
      const n = 2 + Math.floor(next() * 12);
      const points: Point[] = [];
      for (let i = 0; i < n; i++) {
        points.push([Math.floor(next() * 40) - 4, Math.floor(next() * 40) - 4]);
      }
      const brush = {
        shape: next() < 0.5 ? 'square' : 'circle',
        size: 1 + Math.floor(next() * 5),
      } as const;
      const pixelPerfect = next() < 0.5;
      const s = spec({ brush, pixelPerfect, bounds: { x: 0, y: 0, w: 32, h: 32 } });
      expect(incremental(s, points)).toEqual(strokePixels(points, brush, pixelPerfect, 32, 32));
    }
  });

  it('ピクセルパーフェクトでは最後の点は次の点か描き終えるまで置かない（L 文字の角は置かない）', () => {
    const placed: string[] = [];
    const b = new StrokeBuilder(spec({ pixelPerfect: true }), (x, y) => placed.push(`${x},${y}`));
    b.add([0, 0]);
    expect(placed).toEqual([]);
    b.add([1, 0]);
    expect(placed).toEqual(['0,0']);
    b.add([1, 1]); // (1,0) は L 文字の角なので除かれる
    expect(placed).toEqual(['0,0']);
    b.finish();
    expect(placed).toEqual(['0,0', '1,1']);
  });

  it('同じ点が続いても数えない', () => {
    const b = new StrokeBuilder(spec(), () => undefined);
    b.add([3, 3]);
    expect(b.add([3, 3])).toBe(0);
    expect(b.points).toEqual([[3, 3]]);
  });
});

describe('仮の画素（StrokeOverlay）', () => {
  it('範囲の外と置いた画素は置かない。区画ごとに色とオーバーレイを持つ', () => {
    const o = new StrokeOverlay(0, { x: 0, y: 0, w: 300, h: 10 }, 'replace', [1, 2, 3, 128]);
    expect(o.plot(-1, 0)).toBe(false);
    expect(o.plot(300, 0)).toBe(false);
    expect(o.plot(5, 5)).toBe(true);
    expect(o.plot(5, 5)).toBe(false);
    expect(o.plot(260, 0)).toBe(true);
    expect([...o.chunks.keys()].sort()).toEqual(['0,0', '1,0']);
    const c = o.chunks.get('0,0');
    const i = (5 * 256 + 5) * 4;
    expect([...(c?.color.slice(i, i + 4) ?? [])]).toEqual([1, 2, 3, 128]);
    expect(c?.mask[i + 3]).toBe(255);
    expect(o.pixelCount).toBe(2);
  });

  it('描き方：消しゴムは抜く、置き換え（とパレットの画像）は抜いてから色、重ねるは色だけ', () => {
    expect(overlayMode({ tool: 'eraser', blend: 'over', indexed: false })).toBe('erase');
    expect(overlayMode({ tool: 'pen', blend: 'replace', indexed: false })).toBe('replace');
    expect(overlayMode({ tool: 'pen', blend: 'over', indexed: true })).toBe('replace');
    expect(overlayMode({ tool: 'pen', blend: 'over', indexed: false })).toBe('over');
  });
});

describe('仮のストロークの寿命（OverlayTracker）', () => {
  const overlay = () => new StrokeOverlay(0, { x: 0, y: 0, w: 8, h: 8 }, 'over', [0, 0, 0, 255]);

  it('送った要求以降の表示が届き、見えている変わったタイルをその rev で解き終えたら外す', () => {
    const tr = new OverlayTracker();
    tr.begin(overlay());
    const p = tr.commit();
    expect(p).not.toBeNull();
    if (!p) return;
    expect(tr.overlays()).toHaveLength(1);
    tr.sent(p, 4, 0);
    // 前の要求の表示では外さない
    tr.shown(3, new Map());
    expect(tr.pending).toHaveLength(1);
    tr.shown(
      4,
      new Map([
        ['0/0/0/0', 4],
        ['0/0/1/0', 4],
      ]),
    );
    expect(tr.pending).toHaveLength(1);
    tr.tileReady('0/0/0/0', 4);
    expect(tr.pending).toHaveLength(1);
    expect(tr.tileReady('0/0/1/0', 4)).toBe(true);
    expect(tr.overlays()).toHaveLength(0);
  });

  it('古い rev の画像が届いても外さない。次の表示が届いたら、待つ rev をその表示のものに替える', () => {
    const tr = new OverlayTracker();
    const [a, b] = [overlay(), overlay()].map((o) => {
      tr.begin(o);
      const p = tr.commit();
      if (!p) throw new Error('ブラシがない');
      return p;
    });
    if (!a || !b) throw new Error('ブラシがない');
    tr.sent(a, 5, 0);
    tr.shown(5, new Map([['0/0/0/0', 6]]));
    tr.sent(b, 6, 0);
    // ブラシ 2 の表示（rev 7）：ブラシ 1 も rev 7 を待つ（rev 6 の画像にはブラシ 2 がない）
    tr.shown(6, new Map([['0/0/0/0', 7]]));
    expect(tr.tileReady('0/0/0/0', 6)).toBe(false);
    expect(tr.pending).toEqual([a, b]);
    expect(tr.tileReady('0/0/0/0', 7)).toBe(true);
    expect(tr.pending).toEqual([]);
  });

  it('待つタイルがなければすぐ外す。新しい要求に取って代わられたら次の表示を待つ', () => {
    const tr = new OverlayTracker();
    tr.begin(overlay());
    const p = tr.commit();
    if (!p) throw new Error('ブラシがない');
    tr.sent(p, 2, 0);
    // superseded：何も呼ばない（次の表示を待つ）
    expect(tr.pending).toHaveLength(1);
    expect(tr.shown(3, new Map())).toBe(true);
    expect(tr.pending).toHaveLength(0);
  });

  it('拒否された編集操作より後のブラシと、失敗した要求のブラシはすぐ外す。まだ送っていないブラシは残す', () => {
    const tr = new OverlayTracker();
    const ps = [overlay(), overlay(), overlay(), overlay()].map((o) => {
      tr.begin(o);
      const p = tr.commit();
      if (!p) throw new Error('ブラシがない');
      return p;
    });
    const [a, b, c] = ps;
    if (!a || !b || !c) throw new Error('ブラシがない');
    tr.sent(a, 5, 0);
    tr.sent(b, 5, 1);
    tr.sent(c, 6, 0);
    tr.rejected(5, 1);
    expect(tr.pending).toEqual([a, c, ps[3]]);
    tr.failed(6);
    expect(tr.pending).toEqual([ps[3]]);
  });

  it('描いているブラシはやめられる（送らない）', () => {
    const tr = new OverlayTracker();
    tr.begin(overlay());
    expect(tr.cancel()).toBe(true);
    expect(tr.commit()).toBeNull();
    expect(tr.overlays()).toEqual([]);
  });
});

describe('描画の動作の JSON（docs/editing.md §10）', () => {
  it('ペン：色・重ね方・ブラシ・ピクセルパーフェクト・フレーム・詰めた点', () => {
    const a = strokeAction(spec({ blend: 'replace', frame: 2 }), [
      [1, 1],
      [3, 2],
    ]);
    expect(a).toEqual({
      type: 'stroke',
      tool: 'pen',
      color: { rgba: [255, 0, 0, 255] },
      blend: 'replace',
      brush: { shape: 'square', size: 1 },
      pixelPerfect: false,
      frame: 2,
      points: a.points,
    });
    expect(unpackPoints(a.points)).toEqual([
      [1, 1],
      [3, 2],
    ]);
  });

  it('消しゴムは色なし・置き換え。パレットの画像はスポイトの番号で置き換え', () => {
    expect(strokeAction(spec({ tool: 'eraser', color: null }), [[0, 0]])).toMatchObject({
      tool: 'eraser',
      color: null,
      blend: 'replace',
    });
    const indexed = strokeAction(
      spec({ indexed: true, color: { rgba: [9, 9, 9, 255], index: 4 } }),
      [[0, 0]],
    );
    expect(indexed).toMatchObject({ color: { index: 4 }, blend: 'replace' });
  });

  it('塗りつぶし：起点・色・許容差（パレットは 0）・つながり方・つながった範囲だけ', () => {
    const fill = {
      color: { rgba: [0, 0, 255, 255] as [number, number, number, number], index: null },
      tolerance: 12,
      connectivity: 'eight' as const,
      contiguous: false,
      frame: 0,
      indexed: false,
    };
    expect(fillAction(fill, [4, 5])).toEqual({
      type: 'fill',
      at: { x: 4, y: 5 },
      color: { rgba: [0, 0, 255, 255] },
      tolerance: 12,
      connectivity: 'eight',
      contiguous: false,
      frame: 0,
    });
    expect(
      fillAction({ ...fill, indexed: true, color: { ...fill.color, index: 2 } }, [0, 0]),
    ).toMatchObject({ color: { index: 2 }, tolerance: 0 });
  });
});

describe('M23 段 5：柔らかいブラシビルダー・疎な 256×256 u16 仮描画・グラデーション（stroke.ts）', () => {
  const softSpec = (over: Partial<SoftStrokeSpec> = {}): SoftStrokeSpec => ({
    tool: 'brush',
    color: { rgba: [220, 80, 40, 200], index: null },
    blend: 'normal',
    brush: { shape: 'circle', size: 12, hardness: 50, spacing: 25 },
    flow: 60,
    opacity: 80,
    stabilizerPx: 0,
    frame: 0,
    bounds: { x: 0, y: 0, w: 64, h: 64 },
    layered: false,
    ...over,
  });

  it('SoftStrokeBuilder の増分ダブ仮描画は applySoftStrokeRgba8 と 1 ビット完全一致する', () => {
    const s = softSpec();
    const rawPts: Point[] = [
      [10 * 256 + 64, 12 * 256 + 128],
      [20 * 256 + 32, 16 * 256 + 16],
      [34 * 256 + 192, 28 * 256 + 96],
      [42 * 256, 22 * 256 + 48],
    ];
    const overlay = new StrokeOverlay(0, s.bounds, softOverlayMode(s), s.color!.rgba, s.blend);
    const builder = new SoftStrokeBuilder(s, overlay);
    builder.start(rawPts[0]!);
    for (let i = 1; i < rawPts.length; i++) builder.add(rawPts[i]!);
    const committed = builder.finish();
    expect(committed).toEqual(rawPts);

    // 共有エンジン等価関数 applySoftStrokeRgba8 で空キャンバスに描画した結果と全画素 1 ビット照合
    const ref = new Uint8ClampedArray(64 * 64 * 4);
    applySoftStrokeRgba8(ref, 64, 64, {
      tool: 'brush',
      color: s.color!.rgba,
      blend: 'normal',
      brush: s.brush,
      flow: s.flow,
      opacity: s.opacity,
      points: committed,
    });
    const chunk = overlay.chunks.get('0,0')!;
    expect(chunk).toBeDefined();
    for (let y = 0; y < 64; y++) {
      for (let x = 0; x < 64; x++) {
        const ro = (y * 64 + x) * 4;
        const co = (y * 256 + x) * 4;
        const aRef = ref[ro + 3] ?? 0;
        const aGot = chunk.color[co + 3] ?? 0;
        expect(aGot).toBe(aRef);
        if (aRef > 0) {
          expect(chunk.color[co]).toBe(ref[ro]);
          expect(chunk.color[co + 1]).toBe(ref[ro + 1]);
          expect(chunk.color[co + 2]).toBe(ref[ro + 2]);
        }
      }
    }
  });

  it('Pulled String 手ぶれ補正：ひも長 40px で単クリック／40px 未満の微小移動でも始点 [P_0] 1 ダブを必ず保証する', () => {
    const s = softSpec({ stabilizerPx: 40 });
    const overlay = new StrokeOverlay(0, s.bounds, 'over', s.color!.rgba, 'normal');
    const builder = new SoftStrokeBuilder(s, overlay);
    const p0: Point = [20 * 256, 20 * 256];
    expect(builder.start(p0)).toBe(1);
    // 10px 移動（<= 40px）ではアンカーは動かず追加ダブなし
    expect(builder.add([30 * 256, 20 * 256])).toBe(0);
    const pts = builder.finish();
    expect(pts).toEqual([p0]);
    expect(builder.totalDabs).toBe(1);
    expect(overlay.pixelCount).toBeGreaterThan(0);

    // 40px 超の移動でアンカーが追従し複数点になる
    const overlay2 = new StrokeOverlay(0, s.bounds, 'over', s.color!.rgba, 'normal');
    const builder2 = new SoftStrokeBuilder(s, overlay2);
    builder2.start(p0);
    expect(builder2.add([70 * 256, 20 * 256])).toBeGreaterThan(0);
    const pts2 = builder2.finish();
    expect(pts2.length).toBe(2);
    expect(pts2[0]).toEqual(p0);
    // 2 点目は 70 - 40 = 30px
    expect(pts2[1]).toEqual([30 * 256, 20 * 256]);
  });

  it('M1 回帰：⇧+クリック直線（addDirect）＋手ぶれ補正（stabilizerPx > 0）後の継続ドラッグで旧始点へ逆戻りしない', () => {
    const s = softSpec({ stabilizerPx: 40, bounds: { x: 0, y: 0, w: 200, h: 64 } });
    const overlay = new StrokeOverlay(0, s.bounds, 'over', s.color!.rgba, 'normal');
    const builder = new SoftStrokeBuilder(s, overlay);
    const shiftFrom: Point = [10 * 256, 20 * 256];
    const atFixed: Point = [100 * 256, 20 * 256];
    builder.start(shiftFrom);
    builder.addDirect(atFixed);
    // atFixed から 20px 先（<= 40px）はアンカーが同期済みのため動かない（旧 shiftFrom 側へ引っ張られない！）
    expect(builder.add([120 * 256, 20 * 256])).toBe(0);
    // atFixed から 50px 先（> 40px）へドラッグすると、atFixed + (50 - 40) = 110px へ前進する
    expect(builder.add([150 * 256, 20 * 256])).toBeGreaterThan(0);
    const pts = builder.finish();
    expect(pts).toEqual([shiftFrom, atFixed, [110 * 256, 20 * 256]]);
  });

  it('M2 回帰：OverlayTracker.dropPending は未送信の seq=null 仮描画だけを即座に外す', () => {
    const tr = new OverlayTracker();
    const o1 = new StrokeOverlay(0, { x: 0, y: 0, w: 8, h: 8 }, 'over', [0, 0, 0, 255]);
    const o2 = new StrokeOverlay(0, { x: 0, y: 0, w: 8, h: 8 }, 'over', [255, 0, 0, 255]);
    tr.begin(o1);
    const p1 = tr.commit()!;
    tr.sent(p1, 1, 0);
    tr.begin(o2);
    const p2 = tr.commit()!;
    expect(tr.pending).toHaveLength(2);
    expect(tr.dropPending(p2)).toBe(true);
    expect(tr.pending).toEqual([p1]);
    expect(tr.dropPending(p2)).toBe(false);
  });

  it('柔らかい消しゴムのモード：非レイヤーは erase（mask 書込）、レイヤー文書は eraseGuide（非破壊白半透明）', () => {
    expect(softOverlayMode({ tool: 'eraser', layered: false })).toBe('erase');
    expect(softOverlayMode({ tool: 'eraser', layered: true })).toBe('eraseGuide');
    const s = softSpec({ tool: 'eraser', color: null, layered: true });
    const overlay = new StrokeOverlay(0, s.bounds, softOverlayMode(s), [0, 0, 0, 0], 'normal');
    const b = new SoftStrokeBuilder(s, overlay);
    b.start([16 * 256, 16 * 256]);
    const c = overlay.chunks.get('0,0')!;
    const idx = (16 * 256 + 16) * 4;
    expect(c.color[idx]).toBe(255);
    expect(c.color[idx + 1]).toBe(255);
    expect(c.color[idx + 2]).toBe(255);
    expect(c.color[idx + 3]).toBeGreaterThan(0);
    expect(c.color[idx + 3]).toBeLessThanOrEqual(112);
    expect(c.mask[idx + 3]).toBe(0);
  });

  it('snapGradientEnd は ⇧ 押下時に 45° 刻みへ吸着し、非押下時は丸めのみ行う', () => {
    const start: Point = [1000, 1000];
    // 10° 付近 → 0°（水平右）
    expect(snapGradientEnd(start, [2000, 1170], true)).toEqual([2014, 1000]);
    // 40° 付近 → 45°（右下対角）
    const diag = snapGradientEnd(start, [1900, 1750], true);
    expect(Math.abs(diag[0] - start[0] - (diag[1] - start[1]))).toBeLessThanOrEqual(1);
    // ⇧ なしはそのまま
    expect(snapGradientEnd(start, [2000, 1170], false)).toEqual([2000, 1170]);
  });

  it('softStrokeAction・gradientAction は paint.actions v2 仕様どおりの JSON を出力し、GradientOverlay が OverlayTracker で寿命管理される', () => {
    const ss = softSpec({ blend: 'multiply', flow: 45, opacity: 80, frame: 1 });
    const act = softStrokeAction(ss, [
      [512, 768],
      [1024, 1280],
    ]);
    expect(act).toMatchObject({
      type: 'softStroke',
      tool: 'brush',
      color: { rgba: [220, 80, 40, 200] },
      blend: 'multiply',
      brush: { shape: 'circle', size: 12, hardness: 50, spacing: 25 },
      flow: 45,
      opacity: 80,
      frame: 1,
    });
    expect(unpackFixedPoints(act.points)).toEqual([
      [512, 768],
      [1024, 1280],
    ]);

    const gs: GradientSpec = {
      kind: 'angular',
      start: [256, 512],
      end: [2560, 512],
      stops: [
        { pos: 0, color: [255, 0, 0, 255] },
        { pos: 65_535, color: [0, 0, 255, 0] },
      ],
      opacity: 90,
      blend: 'linearBurn',
      dither: true,
      frame: 0,
      bounds: { x: 0, y: 0, w: 64, h: 64 },
    };
    expect(gradientAction(gs)).toEqual({
      type: 'gradient',
      kind: 'angular',
      start: { x: 256, y: 512 },
      end: { x: 2560, y: 512 },
      stops: [
        { pos: 0, color: [255, 0, 0, 255] },
        { pos: 65_535, color: [0, 0, 255, 0] },
      ],
      opacity: 90,
      blend: 'linearBurn',
      dither: true,
      frame: 0,
    });

    const tr = new OverlayTracker();
    const go = new GradientOverlay(gs);
    tr.begin(go);
    expect(go.updateEnd([3000, 512])).toBe(true);
    expect(go.version).toBe(1);
    const pending = tr.commit();
    expect(pending?.overlay.kind).toBe('gradient');
    tr.sent(pending!, 9, 0);
    expect(tr.shown(9, new Map([['0/0/0/0', 9]]))).toBe(false);
    expect(tr.tileReady('0/0/0/0', 9)).toBe(true);
    expect(tr.overlays()).toHaveLength(0);
  });
});

describe('M23 段 6：RetouchStreamBuilder（E21 チャンク境界厳密一致）と HealStrokeBuilder', () => {
  it('Smudge チャンク分割で 0 ダブ微小区間を挟んでも carryRem・prevDab・全ダブ列が単一ストロークと 1 ビット完全一致する', () => {
    const brush = { shape: 'circle' as const, size: 40, hardness: 50, spacing: 100 };
    // step = 40 * 256 = 10240
    const b = new RetouchStreamBuilder({
      kind: { tool: 'smudge', strength: 60 },
      brush,
      stabilizerPx: 0,
      frame: 0,
    });

    // チャンク 1: [0, 0] -> [15360, 0]（ダブ [0, 0], [10240, 0] 発火、rem = 5120）
    b.start([0, 0]);
    b.add([15360, 0]);
    const c1 = b.takeChunk()!;
    expect(c1.skipFirst).toBe(false);
    expect(c1.carryRem).toBe(0);
    expect('prevDab' in c1).toBe(false);
    expect(unpackFixedPoints(c1.points)).toEqual([
      [0, 0],
      [15360, 0],
    ]);

    // チャンク 2（0 ダブ微小区間: [15360, 0] -> [17920, 0]、距離 2560、5120+2560=7680 < 10240 → 0 ダブ）
    b.add([17920, 0]);
    const c2 = b.takeChunk()!;
    expect(c2.skipFirst).toBe(true);
    expect(c2.carryRem).toBe(5120);
    expect(c2.prevDab).toEqual({ x: 10240, y: 0 });
    expect(unpackFixedPoints(c2.points)).toEqual([
      [15360, 0],
      [17920, 0],
    ]);

    // チャンク 3（[17920, 0] -> [25600, 0]）：チャンク 2 が 0 ダブでも直前ダブ { x: 10240, y: 0 } を維持！
    b.add([25600, 0]);
    const c3 = b.takeChunk()!;
    expect(c3.skipFirst).toBe(true);
    expect(c3.carryRem).toBe(7680);
    expect(c3.prevDab).toEqual({ x: 10240, y: 0 });
    expect(unpackFixedPoints(c3.points)).toEqual([
      [17920, 0],
      [25600, 0],
    ]);

    // チャンク 4（[25600, 0] -> [35840, 0]）：チャンク 3 で発火した [20480, 0] へ更新される
    b.add([35840, 0]);
    const c4 = b.takeChunk()!;
    expect(c4.skipFirst).toBe(true);
    expect(c4.prevDab).toEqual({ x: 20480, y: 0 });

    // 分割チャンクのダブ連結が単一ストロークと 1 ビット完全一致
    const single = softStrokeDabs(
      [
        [0, 0],
        [15360, 0],
        [17920, 0],
        [25600, 0],
        [35840, 0],
      ],
      brush,
    ).dabs;
    const chunked = [c1, c2, c3, c4].flatMap(
      (c) =>
        softStrokeDabs(unpackFixedPoints(c.points)!, brush, {
          carryRem: c.carryRem,
          skipFirst: c.skipFirst,
        }).dabs,
    );
    expect(chunked).toEqual(single);
  });

  it('非 Smudge ストリーミングシード（Clone / DodgeBurn / Sponge / BlurSharpen）の継続チャンクに prevDab を含めない', () => {
    const brush = { shape: 'circle' as const, size: 16, hardness: 50, spacing: 25 };
    const kinds = [
      { tool: 'clone' as const, delta: { x: -2560, y: 1280 }, flow: 80, blend: 'normal' as const },
      {
        tool: 'dodgeBurn' as const,
        kind: 'dodge' as const,
        range: 'midtones' as const,
        exposure: 50,
      },
      { tool: 'sponge' as const, mode: 'saturate' as const, flow: 60 },
      { tool: 'blurSharpen' as const, kind: 'blur' as const, strength: 70 },
    ];
    for (const kind of kinds) {
      const b = new RetouchStreamBuilder({ kind, brush, stabilizerPx: 0, frame: 0 });
      b.start([2560, 2560]);
      const c1 = b.takeChunk()!;
      expect(c1.skipFirst).toBe(false);
      expect('prevDab' in c1).toBe(false);
      b.add([5120, 2560]);
      const c2 = b.takeChunk()!;
      expect(c2.skipFirst).toBe(true);
      expect('prevDab' in c2).toBe(false);
    }
  });

  it('resolveHealMaskRgba は --mask-overlay を実行時解決し、HealStrokeBuilder は赤マスク仮描画を bounds クリップ＋単一動作で返す', () => {
    const probeHost = document.createElement('div');
    document.body.appendChild(probeHost);
    try {
      // 未設定時は null（ハードコード色へ落ちない）
      expect(resolveHealMaskRgba(probeHost)).toBeNull();
      probeHost.style.setProperty('--mask-overlay', 'rgba(232, 76, 76, 0.42)');
      const resolved = resolveHealMaskRgba(probeHost);
      expect(resolved).toEqual([232, 76, 76, 107]);

      const spec = {
        mode: { mode: 'source' as const, delta: { x: -5120, y: -2560 } },
        brush: { shape: 'circle' as const, size: 16, hardness: 100, spacing: 25 },
        stabilizerPx: 0,
        frame: 0,
        bounds: { x: 10, y: 10, w: 20, h: 20 },
      };
      const overlay = createHealMaskOverlay(spec, resolved);
      const b = new HealStrokeBuilder(spec, overlay, resolved);
      b.start([12 * 256, 12 * 256]);
      b.add([24 * 256, 20 * 256]);
      const chunk = overlay.chunks.get('0,0')!;
      // bounds 内 (12, 12) は実行時解決した --mask-overlay RGBA で塗られる
      const inside = (12 * 256 + 12) * 4;
      expect(chunk.color[inside]).toBe(resolved![0]);
      expect(chunk.color[inside + 1]).toBe(resolved![1]);
      expect(chunk.color[inside + 2]).toBe(resolved![2]);
      expect(chunk.color[inside + 3]).toBeGreaterThan(0);
      expect(chunk.color[inside + 3]).toBeLessThanOrEqual(resolved![3]);
      // bounds 外 (8, 12) はクリップされて 0 のまま
      const outside = (12 * 256 + 8) * 4;
      expect(chunk.color[outside + 3]).toBe(0);

      const act = b.finish();
      expect(act.type).toBe('retouch');
      expect(act.kind).toEqual({
        tool: 'heal',
        mode: { mode: 'source', delta: { x: -5120, y: -2560 } },
      });
      expect(act.skipFirst).toBe(false);
      expect(act.carryRem).toBe(0);
      expect('prevDab' in act).toBe(false);
      expect(unpackFixedPoints(act.points)).toEqual([
        [12 * 256, 12 * 256],
        [24 * 256, 20 * 256],
      ]);
    } finally {
      probeHost.remove();
    }
  });
});
