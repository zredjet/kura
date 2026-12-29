import { describe, expect, it } from 'vitest';

import {
  DEFAULT_TOOLS,
  normalizeColor,
  parseSettings,
  pushRecent,
  RECENT_COLORS,
  useToolStore,
} from './toolStore';

const c = (r: number, index: number | null = null) => ({
  rgba: [r, 0, 0, 255] as [number, number, number, number],
  index,
});

describe('道具の設定', () => {
  it('最近の色は先頭に置き、同じ色は 1 つ、8 色まで', () => {
    let recent = [c(1), c(2)];
    recent = pushRecent(recent, c(2));
    expect(recent).toEqual([c(2), c(1)]);
    for (let i = 10; i < 20; i++) recent = pushRecent(recent, c(i));
    expect(recent).toHaveLength(RECENT_COLORS);
    expect(recent[0]).toEqual(c(19));
    // 番号が違えば別の色
    expect(pushRecent([c(5, 1)], c(5, 2))).toHaveLength(2);
  });

  it('保存した設定は項目ごとに確かめ、だめなものは既定にする', () => {
    expect(parseSettings(null)).toEqual(DEFAULT_TOOLS);
    expect(parseSettings('{')).toEqual(DEFAULT_TOOLS);
    const s = parseSettings(
      JSON.stringify({
        tool: 'fill',
        shape: 'triangle',
        size: 999,
        pixelPerfect: true,
        blend: 'replace',
        tolerance: -5,
        connectivity: 'eight',
        contiguous: false,
        color: { rgba: [300, -1, 10.6, 255], index: 3 },
        recent: [{ rgba: [1, 2, 3, 4] }, 'bad', { rgba: [1] }],
        selectionGroups: { shape: 'selectEllipse', path: 'bad', colorBrush: 'selectBrush' },
        selectionCombine: 'subtract',
        selectionAntialias: false,
        wandTolerance: 500,
        wandConnectivity: 'eight',
        wandContiguous: false,
        colorRangeTolerance: -10,
        colorRangeSoftness: 40,
        selectBrushMode: 'subtract',
        selectBrushShape: 'square',
        selectBrushSize: 0,
        transformAspectLock: false,
        transformInterpolation: 'nearest',
      }),
    );
    expect(s).toEqual({
      ...DEFAULT_TOOLS,
      tool: 'fill',
      shape: DEFAULT_TOOLS.shape,
      size: 255,
      pixelPerfect: true,
      blend: 'replace',
      tolerance: 0,
      connectivity: 'eight',
      contiguous: false,
      // パレットの番号は画像ごとなので、保存したものがあっても読まない
      color: { rgba: [255, 0, 11, 255], index: null },
      recent: [{ rgba: [1, 2, 3, 4], index: null }],
      selectionGroups: {
        shape: 'selectEllipse',
        path: 'selectLasso',
        colorBrush: 'selectBrush',
      },
      selectionCombine: 'subtract',
      selectionAntialias: false,
      wandTolerance: 255,
      wandConnectivity: 'eight',
      wandContiguous: false,
      colorRangeTolerance: 0,
      colorRangeSoftness: 40,
      selectBrushMode: 'subtract',
      selectBrushShape: 'square',
      selectBrushSize: 1,
      transformAspectLock: false,
      transformInterpolation: 'nearest',
    });
    expect(normalizeColor({ rgba: 'x' })).toBeNull();
    expect(normalizeColor({ rgba: [1, 2, 3, 4], index: 3 })).toEqual({
      rgba: [1, 2, 3, 4],
      index: 3,
    });
  });

  it('選択道具を選ぶとその組の直近記憶も更新し、選択筆の大きさを 1〜255 に収める', () => {
    useToolStore.setState({ ...DEFAULT_TOOLS });
    useToolStore.getState().setTool('selectPolygon');
    expect(useToolStore.getState().selectionGroups.path).toBe('selectPolygon');
    useToolStore.getState().stepSelectBrushSize(500);
    expect(useToolStore.getState().selectBrushSize).toBe(255);
    useToolStore.getState().stepSelectBrushSize(-999);
    expect(useToolStore.getState().selectBrushSize).toBe(1);
  });

  it('パレットの番号は localStorage に書かず、別の画像を開くときに捨てる', () => {
    useToolStore.setState({ ...DEFAULT_TOOLS });
    useToolStore.getState().setColor(c(200, 7));
    useToolStore.getState().rememberColor(c(200, 7));
    useToolStore.getState().rememberColor(c(200, 9));
    const saved = JSON.parse(window.localStorage.getItem('kura.editor.tools') ?? '{}') as {
      color: { index: number | null };
      recent: { index: number | null }[];
    };
    expect(saved.color.index).toBeNull();
    // 番号を捨てると同じ RGBA になる色は 1 つ
    expect(saved.recent).toEqual([c(200)]);
    // このセッションの間は番号を持つ（同じ画像で描く）
    expect(useToolStore.getState().color).toEqual(c(200, 7));
    useToolStore.getState().forgetPaletteIndexes();
    expect(useToolStore.getState().color).toEqual(c(200));
    expect(useToolStore.getState().recent).toEqual([c(200)]);
  });

  it('筆の大きさは 1〜255 に収める', () => {
    useToolStore.setState({ ...DEFAULT_TOOLS });
    useToolStore.getState().stepSize(-5);
    expect(useToolStore.getState().size).toBe(1);
    useToolStore.getState().setSize(1000);
    expect(useToolStore.getState().size).toBe(255);
    useToolStore.getState().rememberColor(c(9));
    expect(useToolStore.getState().recent).toEqual([c(9)]);
  });

  it('移動ツール（move）と変形設定（比率ロック・補間）を保存・復元できる', () => {
    expect(DEFAULT_TOOLS.transformAspectLock).toBe(true);
    expect(DEFAULT_TOOLS.transformInterpolation).toBe('auto');
    useToolStore.setState({ ...DEFAULT_TOOLS });
    useToolStore.getState().setTool('move');
    useToolStore.getState().setTransformAspectLock(false);
    useToolStore.getState().setTransformInterpolation('smooth');
    const saved = window.localStorage.getItem('kura.editor.tools');
    const parsed = parseSettings(saved);
    expect(parsed.tool).toBe('move');
    expect(parsed.transformAspectLock).toBe(false);
    expect(parsed.transformInterpolation).toBe('smooth');
    // 不正な補間値は既定 'auto' に戻る
    expect(
      parseSettings(JSON.stringify({ transformInterpolation: 'lanczos99' })).transformInterpolation,
    ).toBe('auto');
  });
});
