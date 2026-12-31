import { describe, expect, it } from 'vitest';

import {
  CURVE_MAX_POINTS,
  CURVE_MIN_POINTS,
  type CurvePoint,
  CurveSpline,
  insertCurvePoint,
  isCurveIdentity,
  moveCurvePoint,
  readCurvePoints,
  removeCurvePoint,
  updateCurvePointX,
  updateCurvePointY,
} from './curvesMath';

describe('curvesMath（Fritsch–Carlson 単調三次補間・M6 f64 保持）', () => {
  it('恒等カーブ [(0,0),(1,1)] は全域で y === x となる', () => {
    const pts: CurvePoint[] = [
      [0, 0],
      [1, 1],
    ];
    expect(isCurveIdentity(pts)).toBe(true);
    const spline = new CurveSpline(pts);
    for (const x of [0, 0.1, 0.25, 0.5, 0.75, 1]) {
      expect(spline.eval(x)).toBeCloseTo(x, 12);
    }
  });

  it('急峻な S 文字カーブでもオーバーシュートせず単調性を保ち、端点外は端点値でクランプする', () => {
    const pts: CurvePoint[] = [
      [0.1, 0.0],
      [0.45, 0.05],
      [0.55, 0.95],
      [0.9, 1.0],
    ];
    expect(isCurveIdentity(pts)).toBe(false);
    const spline = new CurveSpline(pts);
    expect(spline.eval(0)).toBe(0);
    expect(spline.eval(1)).toBe(1);
    let prev = -1;
    for (let i = 0; i <= 200; i++) {
      const y = spline.eval(i / 200);
      expect(y).toBeGreaterThanOrEqual(0);
      expect(y).toBeLessThanOrEqual(1);
      expect(y).toBeGreaterThanOrEqual(prev - 1e-12);
      prev = y;
    }
  });

  it('反転カーブ [(0,1),(1,0)] や平坦区間を正しく補間する', () => {
    const inv = new CurveSpline([
      [0, 1],
      [1, 0],
    ]);
    expect(inv.eval(0.25)).toBeCloseTo(0.75, 12);
    const flat = new CurveSpline([
      [0, 0.5],
      [0.5, 0.5],
      [1, 1],
    ]);
    expect(flat.eval(0.25)).toBeCloseTo(0.5, 12);
  });

  it('insertCurvePoint はソート位置に挿入し、最大 16 点制限と既存点の f64 値を保持する（M6）', () => {
    const exact: CurvePoint[] = [
      [0.0123456789, 0.0987654321],
      [0.987654321, 0.9123456789],
    ];
    const added = insertCurvePoint(exact, 0.5, 0.6);
    expect(added).not.toBeNull();
    expect(added!.index).toBe(1);
    expect(added!.points).toHaveLength(3);
    // 触っていない点の f64 値が 1/255 量子化されず完全一致で残る
    expect(added!.points[0]).toEqual(exact[0]);
    expect(added!.points[2]).toEqual(exact[1]);

    // 最大 16 点を超えない
    let pts: CurvePoint[] = [
      [0, 0],
      [1, 1],
    ];
    for (let i = 1; i <= 20; i++) {
      const res = insertCurvePoint(pts, i / 21, i / 21);
      if (res) pts = res.points;
    }
    expect(pts).toHaveLength(CURVE_MAX_POINTS);
    expect(insertCurvePoint(pts, 0.501, 0.5)).toBeNull();
  });

  it('moveCurvePoint / updateCurvePointX・Y は狭義単調増加を保ち、触っていない点の f64 値を再量子化しない（M6）', () => {
    const pts: CurvePoint[] = [
      [0.001234567, 0.002345678],
      [0.412345678, 0.512345678],
      [0.998765432, 0.987654321],
    ];
    // 中央点を右端より右へ動かそうとしても隣より手前にクランプされる
    const moved = moveCurvePoint(pts, 1, 1.0, 0.8);
    expect(moved[1]![0]).toBeLessThan(pts[2]![0]);
    expect(moved[1]![0]).toBeGreaterThan(pts[0]![0]);
    expect(moved[0]).toEqual(pts[0]);
    expect(moved[2]).toEqual(pts[2]);

    // 出力だけ変えても、同じ点の x の f64 値も他点の f64 値も壊さない
    const editedY = updateCurvePointY(pts, 1, 200 / 255);
    expect(editedY[1]![0]).toBe(pts[1]![0]);
    expect(editedY[1]![1]).toBe(200 / 255);
    expect(editedY[0]).toEqual(pts[0]);
    expect(editedY[2]).toEqual(pts[2]);

    // 入力だけ変えても、同じ点の y と他点の f64 値を保つ
    const editedX = updateCurvePointX(pts, 1, 128 / 255);
    expect(editedX[1]![0]).toBe(128 / 255);
    expect(editedX[1]![1]).toBe(pts[1]![1]);
    expect(editedX[0]).toEqual(pts[0]);
    expect(editedX[2]).toEqual(pts[2]);
  });

  it('removeCurvePoint は最低 2 点を下回らず、他点の f64 値を保持する', () => {
    const pts: CurvePoint[] = [
      [0.0111111, 0.0222222],
      [0.5, 0.6],
      [0.9888888, 0.9777777],
    ];
    const r = removeCurvePoint(pts, 1);
    expect(r).not.toBeNull();
    expect(r!.points).toHaveLength(CURVE_MIN_POINTS);
    expect(r!.points[0]).toEqual(pts[0]);
    expect(r!.points[1]).toEqual(pts[2]);
    // 2 点からは削除できない
    expect(removeCurvePoint(r!.points, 0)).toBeNull();
  });

  it('insertCurvePoint は右端 (1.0, 0.0)・左端 (0.0, 1.0) 付近クリックでも重複 x や非単調点列を生成しない（C2）', () => {
    const id: CurvePoint[] = [
      [0, 0],
      [1, 1],
    ];
    // 右端 (1.0, 0.0) クリックで [[0,0],[1,1],[1,0]] のような重複 x=1 を作らず null を返す
    expect(insertCurvePoint(id, 1.0, 0.0)).toBeNull();
    expect(insertCurvePoint(id, 1.05, 0.2)).toBeNull();

    // 右端直前 (0.9999, 0.2) や左端 (0.0, 1.0) は必ず狭義単調増加を保つ（入らなければ null）
    for (const [rx, ry] of [
      [0.9999, 0.2],
      [0.0, 1.0],
      [-0.1, 0.5],
    ] as const) {
      const res = insertCurvePoint(id, rx, ry);
      if (res) {
        for (let i = 1; i < res.points.length; i++) {
          expect(res.points[i]![0]).toBeGreaterThan(res.points[i - 1]![0]);
        }
        expect(res.points[0]![0]).toBeGreaterThanOrEqual(0);
        expect(res.points[res.points.length - 1]![0]).toBeLessThanOrEqual(1);
      }
    }

    // 隙間が minGap 未満の密な区間へのクリックも重複を作らず null を返す
    const tight: CurvePoint[] = [
      [0, 0],
      [1 / 4096, 0.1],
      [1, 1],
    ];
    expect(insertCurvePoint(tight, 0.0, 1.0)).toBeNull();
  });

  it('readCurvePoints は不正入力を既定の恒等 2 点へフォールバックする', () => {
    expect(readCurvePoints(null)).toEqual([
      [0, 0],
      [1, 1],
    ]);
    expect(readCurvePoints([[0.5, 0.5]])).toEqual([
      [0, 0],
      [1, 1],
    ]);
  });
});
