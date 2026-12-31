import { describe, expect, it } from 'vitest';

import type { EditLayerSummaryDto, EditLayerTreeDto } from '../../../ipc/edit';
import type { EditorDoc } from '../editorStore';
import { dragTransformResize, TRANSFORM_HANDLES } from './layerTransform';
import {
  collectLayerSnapRects,
  collectSnapCandidates,
  computeRulerTicks,
  formatGuideCoord,
  isGridDisplayable,
  snapCreateBox,
  snapPoint,
  snapRect,
  snapResizeRect,
  type SnapTargets,
  snapUniformScaleHandle,
} from './snap';

const ALL_TARGETS: SnapTargets = {
  edges: true,
  center: true,
  grid: true,
  guides: true,
  layers: true,
};

const NONE_TARGETS: SnapTargets = {
  edges: false,
  center: false,
  grid: false,
  guides: false,
  layers: false,
};

function makeLayer(id: number, overrides: Partial<EditLayerSummaryDto> = {}): EditLayerSummaryDto {
  return {
    id,
    kind: 'pixel',
    parent: null,
    chain: { type: 'root' },
    indexInChain: 0,
    clipped: false,
    clippedBase: false,
    depth: 0,
    name: `layer-${id}`,
    locked: false,
    visible: true,
    mode: 'normal',
    opacity: 1,
    offset: { x: 0, y: 0 },
    width: 100,
    height: 80,
    format: 'rgba8',
    opNode: null,
    opName: null,
    maskNode: null,
    hasMask: false,
    resizeNode: null,
    interpolation: null,
    transformNode: null,
    warpNode: null,
    liquifyNode: null,
    paintNode: null,
    fixedInput: null,
    standalone: false,
    effectsPad: null,
    hasDownstreamTransform: false,
    ...overrides,
  };
}

function makeTree(layers: EditLayerSummaryDto[], w = 800, h = 600): EditLayerTreeDto {
  return {
    rootInput: { from: 'input', id: 0 },
    rootPaintNode: null,
    rootTransformNode: null,
    rootWarpNode: null,
    rootLiquifyNode: null,
    rootHasAlpha: true,
    rootFormat: 'rgba8',
    canvasWidth: w,
    canvasHeight: h,
    layers,
  };
}

describe('collectLayerSnapRects（Codex M5 厳格除外と body / visual 基準）', () => {
  it('通常レイヤーの本体矩形と効果込み矩形（通常ブランチ・ClippedBase 双方）を正確に計算する', () => {
    // 非 ClippedBase（effectsPad=[10, 8, 12, 14]）：offset=(40, 32), w=122, h=82 → body=(50, 40, 100, 60)
    const normalFx = makeLayer(1, {
      offset: { x: 40, y: 32 },
      width: 122,
      height: 82,
      effectsPad: [10, 8, 12, 14],
    });
    // ClippedBase（effectsPad=[6, 4, 8, 10]）：offset=(200, 100), w=80, h=60 → visual=(194, 96, 94, 74)
    const clippedFx = makeLayer(2, {
      clippedBase: true,
      offset: { x: 200, y: 100 },
      width: 80,
      height: 60,
      effectsPad: [6, 4, 8, 10],
    });
    const tree = makeTree([normalFx, clippedFx]);

    expect(collectLayerSnapRects(tree, null, 'body')).toEqual([
      { x: 50, y: 40, w: 100, h: 60 },
      { x: 200, y: 100, w: 80, h: 60 },
    ]);
    expect(collectLayerSnapRects(tree, null, 'visual')).toEqual([
      { x: 40, y: 32, w: 122, h: 82 },
      { x: 194, y: 96, w: 94, h: 74 },
    ]);
  });

  it('非変形 IsolatedGroup 内子レイヤーは祖先本体オフセットを加算し、Clip 子は加算しない', () => {
    const group = makeLayer(10, {
      kind: 'isolatedGroup',
      clippedBase: true,
      offset: { x: 30, y: 20 },
      width: 200,
      height: 150,
    });
    const insideChild = makeLayer(11, {
      parent: 10,
      chain: { type: 'group', node: 10 },
      offset: { x: 15, y: 25 },
      width: 40,
      height: 30,
    });
    const clipChild = makeLayer(12, {
      parent: 10,
      chain: { type: 'clip', node: 10 },
      clipped: true,
      offset: { x: 5, y: 6 },
      width: 50,
      height: 40,
    });
    const tree = makeTree([group, insideChild, clipChild]);

    expect(collectLayerSnapRects(tree, 10, 'body')).toEqual([
      // 10 は除外、11 は 10 のグループ子孫なので除外、12 は 10 の外側クリップ子なのでキャンバス座標のまま残る
      { x: 5, y: 6, w: 50, h: 40 },
    ]);
    expect(collectLayerSnapRects(tree, null, 'body')).toEqual([
      { x: 30, y: 20, w: 200, h: 150 },
      { x: 45, y: 45, w: 40, h: 30 },
      { x: 5, y: 6, w: 50, h: 40 },
    ]);
  });

  it('自レイヤー・ドラッグ中グループ配下全子孫（ネスト・クリップ含む）を厳格除外する', () => {
    const pt = makeLayer(10, { kind: 'passThroughGroup', width: null, height: null });
    const nestedPt = makeLayer(11, {
      kind: 'passThroughGroup',
      parent: 10,
      chain: { type: 'group', node: 10 },
      width: null,
      height: null,
    });
    const childA = makeLayer(12, {
      parent: 11,
      chain: { type: 'group', node: 11 },
      clippedBase: true,
      offset: { x: 10, y: 10 },
      width: 50,
      height: 50,
    });
    const clipOfA = makeLayer(13, {
      parent: 12,
      chain: { type: 'clip', node: 12 },
      clipped: true,
      offset: { x: 12, y: 12 },
      width: 30,
      height: 30,
    });
    const sibling = makeLayer(20, { offset: { x: 300, y: 200 }, width: 60, height: 40 });
    const tree = makeTree([pt, nestedPt, childA, clipOfA, sibling]);

    // グループ 10 をドラッグ中：10, 11, 12, 13 すべて除外され、sibling(20) のみ残る
    expect(collectLayerSnapRects(tree, 10, 'body')).toEqual([{ x: 300, y: 200, w: 60, h: 40 }]);
    // sibling(20) をドラッグ中：20 除外、10/11 は passThroughGroup のため除外、12/13 は残る
    expect(collectLayerSnapRects(tree, 20, 'body')).toEqual([
      { x: 10, y: 10, w: 50, h: 50 },
      { x: 12, y: 12, w: 30, h: 30 },
    ]);
  });

  it('非表示・非表示祖先配下・調整・通過グループ・未確定寸法・下流変形／変形済み祖先をすべて除外する', () => {
    const valid = makeLayer(1, { offset: { x: 10, y: 20 }, width: 40, height: 30 });
    const hiddenSelf = makeLayer(2, { visible: false, offset: { x: 50, y: 50 } });
    const hiddenGroup = makeLayer(3, {
      kind: 'isolatedGroup',
      visible: false,
      offset: { x: 0, y: 0 },
      width: 100,
      height: 100,
    });
    const childOfHidden = makeLayer(4, {
      parent: 3,
      chain: { type: 'group', node: 3 },
      visible: true,
      offset: { x: 10, y: 10 },
      width: 40,
      height: 40,
    });
    const adj = makeLayer(5, {
      kind: 'adjustment',
      offset: { x: 0, y: 0 },
      width: 800,
      height: 600,
    });
    const pt = makeLayer(6, { kind: 'passThroughGroup', width: 100, height: 100 });
    const unresolvedW = makeLayer(7, { width: null, height: 50 });
    const unresolvedH = makeLayer(8, { width: 50, height: null });
    const standalone = makeLayer(9, { standalone: true, width: 50, height: 50 });
    const downstreamFlag = makeLayer(10, { hasDownstreamTransform: true });
    const warpNode = makeLayer(11, { warpNode: 99 });
    const resizedGroup = makeLayer(12, {
      kind: 'isolatedGroup',
      resizeNode: 88,
      hasDownstreamTransform: true,
      offset: { x: 0, y: 0 },
      width: 200,
      height: 200,
    });
    const childOfResized = makeLayer(13, {
      parent: 12,
      chain: { type: 'group', node: 12 },
      offset: { x: 10, y: 10 },
      width: 50,
      height: 50,
    });
    const transformedGroup = makeLayer(14, {
      kind: 'isolatedGroup',
      hasDownstreamTransform: true,
      offset: { x: 0, y: 0 },
      width: 200,
      height: 200,
    });
    const childOfTransformed = makeLayer(15, {
      parent: 14,
      chain: { type: 'group', node: 14 },
      offset: { x: 10, y: 10 },
      width: 50,
      height: 50,
    });

    const tree = makeTree([
      valid,
      hiddenSelf,
      hiddenGroup,
      childOfHidden,
      adj,
      pt,
      unresolvedW,
      unresolvedH,
      standalone,
      downstreamFlag,
      warpNode,
      resizedGroup,
      childOfResized,
      transformedGroup,
      childOfTransformed,
    ]);

    expect(collectLayerSnapRects(tree, null, 'body')).toEqual([{ x: 10, y: 20, w: 40, h: 30 }]);
  });
});

describe('snapRect / snapPoint / snapResizeRect', () => {
  it('キャンバス端・中心へ X/Y 独立にスナップし、範囲外は吸着しない', () => {
    const candidates = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      snapTargets: { ...NONE_TARGETS, edges: true, center: true },
    });

    // 左端が x=5（端 0 まで 5px <= 8px）、Y は 150..250（中心 300・端 0/600 から遠い）
    const r1 = snapRect({
      rect: { x: 5, y: 150, w: 100, h: 100 },
      candidates,
      thresholdImagePx: 8,
    });
    expect(r1.dx).toBe(-5);
    expect(r1.dy).toBe(0);
    expect(r1.lines).toEqual([{ axis: 'x', pos: 0, from: 0, to: 600, source: 'edge' }]);

    // 中央が (396, 304) → キャンバス中心 (400, 300) へ独立吸着
    const r2 = snapRect({
      rect: { x: 346, y: 254, w: 100, h: 100 },
      candidates,
      thresholdImagePx: 8,
    });
    expect(r2.dx).toBe(4);
    expect(r2.dy).toBe(-4);
    expect(r2.lines.map((l) => `${l.axis}:${l.pos}:${l.source}`)).toEqual([
      'x:400:center',
      'y:300:center',
    ]);

    // 範囲外（12px 離れている）→ スナップしない
    const r3 = snapRect({
      rect: { x: 12, y: 150, w: 100, h: 100 },
      candidates,
      thresholdImagePx: 8,
    });
    expect(r3).toEqual({ dx: 0, dy: 0, snappedX: false, snappedY: false, lines: [] });
  });

  it('ズーム倍率に応じたしきい値（snapThresholdPx / zoom）で判定する', () => {
    const candidates = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      guides: [{ id: 'g1', axis: 'x', pos: 200 }],
      guidesVisible: true,
      snapTargets: { ...NONE_TARGETS, guides: true },
    });

    // zoom=4 → 画面 8px = 画像 2px。距離 3px は吸着しない
    expect(
      snapRect({
        rect: { x: 203, y: 100, w: 40, h: 40 },
        candidates,
        thresholdImagePx: 8 / 4,
      }).dx,
    ).toBe(0);

    // zoom=0.5 → 画面 8px = 画像 16px。距離 14px でも吸着する
    expect(
      snapRect({
        rect: { x: 214, y: 100, w: 40, h: 40 },
        candidates,
        thresholdImagePx: 8 / 0.5,
      }).dx,
    ).toBe(-14);
  });

  it('ガイド非表示時はガイド候補を無視し、可視時は最優先でタイブレークする', () => {
    const hiddenCandidates = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      guides: [{ id: 'g1', axis: 'x', pos: 150 }],
      guidesVisible: false,
      snapTargets: { ...NONE_TARGETS, guides: true },
    });
    expect(
      snapRect({
        rect: { x: 148, y: 100, w: 40, h: 40 },
        candidates: hiddenCandidates,
        thresholdImagePx: 8,
      }).dx,
    ).toBe(0);

    // 同位置のガイド(150) vs グリッド(150) vs 他レイヤー(150)：距離 0 同率で guide が最優先
    const tieCandidates = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      guides: [{ id: 'g1', axis: 'x', pos: 150 }],
      guidesVisible: true,
      grid: { stepX: 50, stepY: 50 },
      layers: makeTree([makeLayer(2, { offset: { x: 150, y: 20 }, width: 60, height: 40 })]),
      snapTargets: ALL_TARGETS,
    });
    const snapped = snapRect({
      rect: { x: 148, y: 100, w: 40, h: 40 },
      candidates: tieCandidates,
      thresholdImagePx: 8,
    });
    expect(snapped.dx).toBe(2);
    expect(snapped.lines[0]?.source).toBe('guide');

    // より近い候補（151 が距離 1px、148 にあるガイドは距離 2px）は距離優先で優先される
    const closerCandidates = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      guides: [{ id: 'g1', axis: 'x', pos: 146 }],
      guidesVisible: true,
      layers: makeTree([makeLayer(2, { offset: { x: 151, y: 20 }, width: 60, height: 40 })]),
      snapTargets: { ...NONE_TARGETS, guides: true, layers: true },
    });
    const closer = snapRect({
      rect: { x: 150, y: 100, w: 40, h: 40 },
      candidates: closerCandidates,
      thresholdImagePx: 8,
    });
    expect(closer.dx).toBe(1);
    expect(closer.lines[0]?.source).toBe('layer');
  });

  it('O(1) グリッドスナップが 30,000px キャンバスおよびオフセット付きグリッドでも動作する', () => {
    const candidates = collectSnapCandidates({
      fullWidth: 30_000,
      fullHeight: 30_000,
      grid: { stepX: 32, stepY: 16, offsetX: 4, offsetY: 2 },
      snapTargets: { ...NONE_TARGETS, grid: true },
    });
    expect(candidates.x).toHaveLength(0);
    // x = 4 + 32*500 = 16004 に近い 16001 をスナップ
    const res = snapPoint({
      x: 16_001,
      y: 10_004,
      candidates,
      thresholdImagePx: 5,
    });
    expect(res.x).toBe(16_004);
    expect(res.y).toBe(10_002);
    expect(res.snappedX).toBe(true);
    expect(res.snappedY).toBe(true);
    expect(res.lines.map((l) => l.source)).toEqual(['grid', 'grid']);
  });

  it('他レイヤーの body / visual モード切替でスナップ先が変わる', () => {
    const fxLayer = makeLayer(2, {
      offset: { x: 90, y: 90 },
      width: 120,
      height: 120,
      effectsPad: [10, 10, 10, 10], // body = (100, 100, 100, 100), visual = (90, 90, 120, 120)
    });
    const tree = makeTree([fxLayer]);

    const bodyCands = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      layers: tree,
      snapTargets: { ...NONE_TARGETS, layers: true },
      snapLayerBox: 'body',
    });
    const visualCands = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      layers: tree,
      snapTargets: { ...NONE_TARGETS, layers: true },
      snapLayerBox: 'visual',
    });

    // 右端 92 の矩形をドラッグ：body(100) まで 8px（<=8）、visual(90) まで 2px
    const onBody = snapRect({
      rect: { x: 52, y: 100, w: 40, h: 40 },
      candidates: bodyCands,
      thresholdImagePx: 5,
    });
    expect(onBody.dx).toBe(0);

    const onVisual = snapRect({
      rect: { x: 52, y: 100, w: 40, h: 40 },
      candidates: visualCands,
      thresholdImagePx: 5,
    });
    expect(onVisual.dx).toBe(-2);
  });

  it('snapResizeRect は自由比・縦横比固定・中心基準のすべてでドラッグ辺を正確にスナップする', () => {
    const candidates = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      guides: [
        { id: 'gx', axis: 'x', pos: 250 },
        { id: 'gy', axis: 'y', pos: 180 },
      ],
      guidesVisible: true,
      snapTargets: { ...NONE_TARGETS, guides: true },
    });

    // 自由比 SE ハンドル：start (100, 50, 100, 100) → raw right=247, bottom=178 → 両辺スナップ
    const free = snapResizeRect({
      startRect: { x: 100, y: 50, w: 100, h: 100 },
      handle: 'se',
      dx: 47,
      dy: 28,
      lockAspect: false,
      fromCenter: false,
      candidates,
      thresholdImagePx: 8,
    });
    expect(free.rect).toEqual({ x: 100, y: 50, w: 150, h: 130 });
    expect(free.lines).toHaveLength(2);

    // 縦横比 2:1 固定 SE ハンドル：start (100, 50, 100, 50) → dx=48 → raw right=248 (guide 250 まで 2px)
    // → right=250 (w=150) に合わせつつ h=75 の 2:1 を維持
    const locked = snapResizeRect({
      startRect: { x: 100, y: 50, w: 100, h: 50 },
      handle: 'se',
      dx: 48,
      dy: 20,
      lockAspect: true,
      fromCenter: false,
      candidates,
      thresholdImagePx: 8,
    });
    expect(locked.rect).toEqual({ x: 100, y: 50, w: 150, h: 75 });
    expect(locked.lines).toHaveLength(1);
    expect(locked.lines[0]?.axis).toBe('x');

    // 中心基準 E ハンドル：start (100, 50, 100, 50)（右端 200）→ dx=48（右端 248 → 250 へスナップ → dx=50, w=200, x=50）
    const centered = snapResizeRect({
      startRect: { x: 100, y: 50, w: 100, h: 50 },
      handle: 'e',
      dx: 48,
      dy: 0,
      lockAspect: false,
      fromCenter: true,
      candidates,
      thresholdImagePx: 8,
    });
    expect(centered.rect).toEqual({ x: 50, y: 50, w: 200, h: 50 });
  });
});

describe('computeRulerTicks / formatGuideCoord', () => {
  it('px 単位と % 単位でズームに応じた目盛りとラベルを生成する', () => {
    const pxTicks = computeRulerTicks({
      offset: 20,
      zoom: 1,
      startScreen: 20,
      endScreen: 420,
      unit: 'px',
      imageDim: 400,
    });
    const majors = pxTicks.filter((tk) => tk.kind === 'major');
    expect(majors.length).toBeGreaterThanOrEqual(4);
    expect(majors[0]?.label).toBe('0');

    const pctTicks = computeRulerTicks({
      offset: 20,
      zoom: 1,
      startScreen: 20,
      endScreen: 420,
      unit: 'percent',
      imageDim: 400,
    });
    const pctMajors = pctTicks.filter((tk) => tk.kind === 'major');
    expect(pctMajors.some((tk) => tk.label === '0%')).toBe(true);
    expect(pctMajors.some((tk) => tk.label === '50%')).toBe(true);
    expect(pctMajors.some((tk) => tk.label === '100%')).toBe(true);

    expect(formatGuideCoord(120, 'px', 400)).toBe('120 px');
    expect(formatGuideCoord(-12, 'px', 400)).toBe('−12 px');
    expect(formatGuideCoord(200, 'percent', 400)).toBe('50%');
    expect(formatGuideCoord(101, 'percent', 400)).toBe('25.3%');
  });

  it('高ズーム時の % 定規は 0.1% / 0.01% の小数目盛りラベルを丸め潰さず生成する', () => {
    const hiZoomTicks = computeRulerTicks({
      offset: 0,
      zoom: 100,
      startScreen: 0,
      endScreen: 400,
      unit: 'percent',
      imageDim: 1000,
    });
    const majors = hiZoomTicks.filter((tk) => tk.kind === 'major').map((tk) => tk.label);
    expect(majors).toContain('0%');
    expect(majors).toContain('0.1%');
    expect(majors).toContain('0.2%');

    const ultraTicks = computeRulerTicks({
      offset: 0,
      zoom: 1000,
      startScreen: 0,
      endScreen: 400,
      unit: 'percent',
      imageDim: 1000,
    });
    const ultraMajors = ultraTicks.filter((tk) => tk.kind === 'major').map((tk) => tk.label);
    expect(ultraMajors).toContain('0%');
    expect(ultraMajors).toContain('0.01%');
    expect(ultraMajors).toContain('0.02%');
  });

  it('isGridDisplayable は最小画面ピッチ（4px）と軸上限（400本）で描画・スナップ可否を一致させる', () => {
    expect(isGridDisplayable(16, 1, 800, 600)).toBe(true);
    expect(isGridDisplayable(16, 0.25, 800, 600)).toBe(true); // 4px
    expect(isGridDisplayable(16, 0.2, 800, 600)).toBe(false); // 3.2px < 4px
    expect(isGridDisplayable(4, 1, 2000, 600)).toBe(false); // 500本 > 400本
    expect(isGridDisplayable(0, 1, 800, 600)).toBe(false);
  });
});

describe('tri-review 回帰：Codex H3 縦横比固定リサイズ・M3 下流幾何・M8 O(N)・Shift 作成/自由変形', () => {
  it('Codex H3：縦横比固定 snapResizeRect は全 8 ハンドル×fromCenter×極端アスペクト比で崩壊・閾値超過ジャンプしない', () => {
    const cases = [
      {
        name: '(100,0,1000,10) @ 50% (threshold=16)',
        startRect: { x: 100, y: 0, w: 1000, h: 10 },
        threshold: 16,
        guides: [
          { id: 'gx0', axis: 'x' as const, pos: 100 },
          { id: 'gx1', axis: 'x' as const, pos: 150 },
          { id: 'gx2', axis: 'x' as const, pos: 1110 },
          { id: 'gy0', axis: 'y' as const, pos: 0 },
          { id: 'gy1', axis: 'y' as const, pos: 15 },
        ],
        drags: [
          { dx: 0, dy: 0 },
          { dx: -990, dy: 0 },
          { dx: -950, dy: 0 },
          { dx: 8, dy: 2 },
        ],
      },
      {
        name: '(100,0,100,50) @ 10% (threshold=80)',
        startRect: { x: 100, y: 0, w: 100, h: 50 },
        threshold: 80,
        guides: [
          { id: 'gx0', axis: 'x' as const, pos: 150 },
          { id: 'gx1', axis: 'x' as const, pos: 200 },
          { id: 'gx2', axis: 'x' as const, pos: 220 },
          { id: 'gy0', axis: 'y' as const, pos: 50 },
        ],
        drags: [
          { dx: 95, dy: 0 },
          { dx: 45, dy: 20 },
          { dx: -5, dy: -5 },
        ],
      },
      {
        name: '(100,100,1000,10) @ 100% with guide y=115',
        startRect: { x: 100, y: 100, w: 1000, h: 10 },
        threshold: 8,
        guides: [{ id: 'gy', axis: 'y' as const, pos: 115 }],
        drags: [
          { dx: 0, dy: 0 },
          { dx: 5, dy: 0 },
          { dx: -5, dy: 1 },
        ],
      },
    ];

    for (const c of cases) {
      const candidates = collectSnapCandidates({
        fullWidth: 2000,
        fullHeight: 2000,
        guides: c.guides,
        guidesVisible: true,
        snapTargets: { ...NONE_TARGETS, guides: true },
      });
      for (const handle of TRANSFORM_HANDLES) {
        const hasW = handle.includes('w');
        const hasE = handle.includes('e');
        const hasN = handle.includes('n');
        const hasS = handle.includes('s');
        for (const fromCenter of [false, true]) {
          for (const d of c.drags) {
            const raw = dragTransformResize(c.startRect, handle, d.dx, d.dy, true, fromCenter);
            const res = snapResizeRect({
              startRect: c.startRect,
              handle,
              dx: d.dx,
              dy: d.dy,
              lockAspect: true,
              fromCenter,
              candidates,
              thresholdImagePx: c.threshold,
            });
            // 最小寸法（w>=1, h>=1）を常に満たす
            expect(res.rect.w).toBeGreaterThanOrEqual(1);
            expect(res.rect.h).toBeGreaterThanOrEqual(1);

            // ハンドル変位が閾値を超えない
            const rawX = hasW ? raw.x : raw.x + raw.w;
            const rawY = hasN ? raw.y : raw.y + raw.h;
            const resX = hasW ? res.rect.x : res.rect.x + res.rect.w;
            const resY = hasN ? res.rect.y : res.rect.y + res.rect.h;
            const disp = Math.hypot(hasW || hasE ? resX - rawX : 0, hasN || hasS ? resY - rawY : 0);
            expect(disp).toBeLessThanOrEqual(c.threshold + 1e-3);

            // 描画されるスナップ線はすべて最終確定矩形のドラッグ辺と 0px 一致する
            for (const line of res.lines) {
              if (line.axis === 'x') {
                expect(Math.abs(resX - line.pos)).toBeLessThanOrEqual(1e-3);
              } else {
                expect(Math.abs(resY - line.pos)).toBeLessThanOrEqual(1e-3);
              }
            }
          }
        }
      }
    }

    // 明示的ケース：(100,100,1000,10) @ 100%・SE ハンドル・y=115 ガイド → +500px ジャンプを必ず却下
    const extremeCand = collectSnapCandidates({
      fullWidth: 2000,
      fullHeight: 2000,
      guides: [{ id: 'gy', axis: 'y', pos: 115 }],
      guidesVisible: true,
      snapTargets: { ...NONE_TARGETS, guides: true },
    });
    const rejected = snapResizeRect({
      startRect: { x: 100, y: 100, w: 1000, h: 10 },
      handle: 'se',
      dx: 0,
      dy: 0,
      lockAspect: true,
      fromCenter: false,
      candidates: extremeCand,
      thresholdImagePx: 8,
    });
    expect(rejected.rect).toEqual({ x: 100, y: 100, w: 1000, h: 10 });
    expect(rejected.lines).toHaveLength(0);
  });

  it('snapCreateBox（Shift 正方形）と snapUniformScaleHandle は制約適用後の実辺とスナップ線を 0px 一致させる', () => {
    const candidates = collectSnapCandidates({
      fullWidth: 800,
      fullHeight: 600,
      guides: [
        { id: 'gx', axis: 'x', pos: 250 },
        { id: 'gy', axis: 'y', pos: 200 },
      ],
      guidesVisible: true,
      snapTargets: { ...NONE_TARGETS, guides: true },
    });

    // start (100, 100) → raw (247, 198) + Shift（正方形 rawSide=147 → rawEdge=(247, 247)）：
    // Y=200 は正方形の辺 247 から 47px 離れているため絶対に吸着・誤線描画しない。
    // X=250 は +3px（対角変位 3√2 ≈ 4.24 <= 8）なので正方形 150x150（右端 250, 下端 250）へスナップし X 線のみ出す。
    const sq = snapCreateBox({
      startX: 100,
      startY: 100,
      rawX: 247,
      rawY: 198,
      shift: true,
      alt: false,
      candidates,
      thresholdImagePx: 8,
    });
    expect(sq.box).toEqual({ x: 100, y: 100, w: 150, h: 150 });
    expect(sq.lines).toHaveLength(1);
    expect(sq.lines[0]).toMatchObject({ axis: 'x', pos: 250 });

    // snapUniformScaleHandle：scale <= 0 や極端ジャンプを却下し、有効な等倍候補のみ採用する
    const uRej = snapUniformScaleHandle({
      anchor: [100, 100],
      startHandle: [1100, 110],
      rawHandle: [1100, 110],
      minScale: 0.2,
      candidates: collectSnapCandidates({
        fullWidth: 2000,
        fullHeight: 2000,
        guides: [{ id: 'gy', axis: 'y', pos: 115 }],
        guidesVisible: true,
        snapTargets: { ...NONE_TARGETS, guides: true },
      }),
      thresholdImagePx: 8,
    });
    expect(uRej.scale).toBeNull();
    expect(uRej.handlePos).toEqual([1100, 110]);

    const uOk = snapUniformScaleHandle({
      anchor: [100, 100],
      startHandle: [200, 200],
      rawHandle: [247, 247],
      minScale: 0.02,
      candidates,
      thresholdImagePx: 8,
    });
    expect(uOk.scale).toBeCloseTo(1.5, 6);
    expect(uOk.handlePos[0]).toBeCloseTo(250, 6);
    expect(uOk.handlePos[1]).toBeCloseTo(250, 6);
  });

  it('文書レベル下流幾何（image.crop）の上流レイヤーおよび resizeNode ありレイヤーを除外し、1,000 レイヤーを O(N) で処理する', () => {
    const upstream = makeLayer(10, {
      indexInChain: 0,
      offset: { x: 10, y: 10 },
      width: 50,
      height: 50,
    });
    const cropOp = makeLayer(20, {
      kind: 'adjustment',
      indexInChain: 1,
      opNode: 20,
      opName: 'image.crop',
    });
    const downstream = makeLayer(30, {
      indexInChain: 2,
      offset: { x: 200, y: 100 },
      width: 80,
      height: 60,
    });
    const resizedSelf = makeLayer(40, {
      indexInChain: 3,
      offset: { x: 300, y: 100 },
      width: 90,
      height: 70,
      resizeNode: 41,
    });
    const tree = makeTree([upstream, cropOp, downstream, resizedSelf]);
    const docEnabled: EditorDoc = {
      order: [10, 20, 30, 40],
      nodes: {
        10: { id: 10, op: 'layer.blend', v: 1, enabled: true, inputs: [], params: {}, log: null },
        20: { id: 20, op: 'image.crop', v: 1, enabled: true, inputs: [], params: {}, log: null },
        30: { id: 30, op: 'layer.blend', v: 1, enabled: true, inputs: [], params: {}, log: null },
        40: { id: 40, op: 'layer.blend', v: 1, enabled: true, inputs: [], params: {}, log: null },
      },
      outputs: [],
    };
    const rects = collectLayerSnapRects(tree, null, 'body', docEnabled);
    // upstream(10) は crop 上流のため除外、cropOp(20) は調整レイヤーのため除外、resizedSelf(40) は resizeNode ありで除外 → downstream(30) のみ残る
    expect(rects).toEqual([{ x: 200, y: 100, w: 80, h: 60 }]);

    // crop が無効（enabled: false）なら upstream(10) も復活する
    const docDisabled: EditorDoc = {
      ...docEnabled,
      nodes: {
        ...docEnabled.nodes,
        20: { ...docEnabled.nodes[20]!, enabled: false },
      },
    };
    const rectsDisabled = collectLayerSnapRects(tree, null, 'body', docDisabled);
    expect(rectsDisabled).toEqual([
      { x: 10, y: 10, w: 50, h: 50 },
      { x: 200, y: 100, w: 80, h: 60 },
    ]);

    // 1,000 レイヤー（深いネスト含む）の O(N) 性能検証
    const many: EditLayerSummaryDto[] = [];
    for (let i = 1; i <= 1000; i++) {
      const parent = i > 1 && i % 5 === 0 ? i - 1 : null;
      many.push(
        makeLayer(i, {
          kind: i % 5 === 4 ? 'isolatedGroup' : 'pixel',
          parent,
          chain: parent !== null ? { type: 'group', node: parent } : { type: 'root' },
          indexInChain: i,
          offset: { x: (i % 50) * 10, y: Math.floor(i / 50) * 10 },
          width: 40,
          height: 30,
        }),
      );
    }
    const bigTree = makeTree(many, 4000, 4000);
    const t0 = performance.now();
    const bigRects = collectLayerSnapRects(bigTree, 4, 'body');
    const elapsed = performance.now() - t0;
    expect(bigRects.length).toBeGreaterThan(990);
    expect(elapsed).toBeLessThan(100);
  });
});
