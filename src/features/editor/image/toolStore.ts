/**
 * エディタの道具の設定（道具・選択道具の組記憶・筆・色・最近の 8 色。M12 決定 5・M21 段 5）。
 *
 * 見た目の設定なので localStorage に置く（読めない・書けないときは既定のまま。ライブラリのデータは置かない）。
 * パレットの番号（スポイトで拾った `index`）は画像ごとに意味が違うので、localStorage には置かず（RGBA だけ）、エディタを
 * 開くたびに捨てる（`forgetPaletteIndexes`）。
 */

import { create } from 'zustand';

import type {
  EditLayerInterpolationDto,
  EditSelectionCombineDto,
  EditSelectionConnectivityDto,
} from '../../../ipc/edit';
import type { BrushShape } from '../../../lib/paint';
import type { Blend, PaintColor } from './stroke';

/** 選択範囲の道具（M21 段 5）。 */
export type SelectionTool =
  | 'selectRect'
  | 'selectEllipse'
  | 'selectLasso'
  | 'selectPolygon'
  | 'selectWand'
  | 'selectColorRange'
  | 'selectBrush';

export const SELECTION_TOOLS: readonly SelectionTool[] = [
  'selectRect',
  'selectEllipse',
  'selectLasso',
  'selectPolygon',
  'selectWand',
  'selectColorRange',
  'selectBrush',
];

/** 左ツールレールの選択 3 組（案 1C）。 */
export type SelectionToolGroup = 'shape' | 'path' | 'colorBrush';

export const SELECTION_TOOL_GROUPS: Readonly<Record<SelectionToolGroup, readonly SelectionTool[]>> =
  {
    shape: ['selectRect', 'selectEllipse'],
    path: ['selectLasso', 'selectPolygon'],
    colorBrush: ['selectWand', 'selectColorRange', 'selectBrush'],
  };

/** 道具が選択道具か。 */
export function isSelectionTool(tool: EditorTool): tool is SelectionTool {
  return (SELECTION_TOOLS as readonly string[]).includes(tool);
}

/** 選択道具が属する組（選択道具でなければ null）。 */
export function groupOfSelectionTool(tool: EditorTool): SelectionToolGroup | null {
  if (tool === 'selectRect' || tool === 'selectEllipse') return 'shape';
  if (tool === 'selectLasso' || tool === 'selectPolygon') return 'path';
  if (tool === 'selectWand' || tool === 'selectColorRange' || tool === 'selectBrush') {
    return 'colorBrush';
  }
  return null;
}

/** 組の中の次の道具へ回す（⇧M・⇧L・⇧W）。 */
export function nextToolInGroup(group: SelectionToolGroup, current: SelectionTool): SelectionTool {
  const list = SELECTION_TOOL_GROUPS[group];
  const i = list.indexOf(current);
  return list[(i + 1) % list.length] ?? list[0]!;
}

/** 道具（切り抜きは段 5b。切り抜きの枠は開き直したら戻らないので、保存した設定からは戻さない）。 */
export type EditorTool =
  'move' | 'hand' | 'crop' | SelectionTool | 'pen' | 'eraser' | 'fill' | 'eyedropper';

export const EDITOR_TOOLS: readonly EditorTool[] = [
  'move',
  'hand',
  'crop',
  ...SELECTION_TOOLS,
  'pen',
  'eraser',
  'fill',
  'eyedropper',
];

/** レイヤー拡大縮小の補間選択肢（M22 段 5）。 */
export const LAYER_INTERPOLATIONS: readonly EditLayerInterpolationDto[] = [
  'auto',
  'smooth',
  'nearest',
];

/** 選択範囲の組み合わせモード（4 択）。 */
export const SELECTION_COMBINE_MODES: readonly EditSelectionCombineDto[] = [
  'replace',
  'add',
  'subtract',
  'intersect',
];

/** 選択筆のモード（足す／引く）。 */
export type SelectBrushMode = 'add' | 'subtract';

/** 最近の色の数。 */
export const RECENT_COLORS = 8;
/** 筆の大きさの範囲（エンジンの `Brush.size`）。 */
export const BRUSH_MIN = 1;
export const BRUSH_MAX = 255;

const STORAGE_KEY = 'kura.editor.tools';

export interface SelectionGroupMemory {
  shape: 'selectRect' | 'selectEllipse';
  path: 'selectLasso' | 'selectPolygon';
  colorBrush: 'selectWand' | 'selectColorRange' | 'selectBrush';
}

export interface ToolSettings {
  tool: EditorTool;
  shape: BrushShape;
  size: number;
  pixelPerfect: boolean;
  blend: Blend;
  /** 塗りつぶしの許容差（0〜255）。 */
  tolerance: number;
  connectivity: 'four' | 'eight';
  /** つながった範囲だけを塗る（偽なら画像全体の同じ色）。 */
  contiguous: boolean;
  color: PaintColor;
  recent: PaintColor[];
  /** 左ツールレールの各組で最後に選んだ選択道具。 */
  selectionGroups: SelectionGroupMemory;
  /** 選択範囲の組み合わせモード（既定：新規選択）。 */
  selectionCombine: EditSelectionCombineDto;
  /** 図形・パス選択のアンチエイリアス。 */
  selectionAntialias: boolean;
  /** 自動選択の許容差（0〜255）。 */
  wandTolerance: number;
  /** 自動選択の連結種別（4 / 8 方向）。 */
  wandConnectivity: EditSelectionConnectivityDto;
  /** 自動選択で隣接画素のみ選ぶか。 */
  wandContiguous: boolean;
  /** 色域選択の許容差（0〜255）。 */
  colorRangeTolerance: number;
  /** 色域選択の滑らかさ（0〜255）。 */
  colorRangeSoftness: number;
  /** 筆で選ぶの足し引き。 */
  selectBrushMode: SelectBrushMode;
  /** 筆で選ぶの形。 */
  selectBrushShape: BrushShape;
  /** 筆で選ぶの大きさ（1〜255）。 */
  selectBrushSize: number;
  /** 移動ツールの軸平行拡大縮小で縦横比を固定するか（既定 ON。ドラッグ中の ⇧ で一時反転）。 */
  transformAspectLock: boolean;
  /** 移動ツールの軸平行拡大縮小で使う既定の補間（自動／滑らか／最近傍）。 */
  transformInterpolation: EditLayerInterpolationDto;
}

interface ToolState extends ToolSettings {
  setTool: (tool: EditorTool) => void;
  setShape: (shape: BrushShape) => void;
  setSize: (size: number) => void;
  stepSize: (delta: number) => void;
  setPixelPerfect: (on: boolean) => void;
  setBlend: (blend: Blend) => void;
  setTolerance: (tolerance: number) => void;
  setConnectivity: (c: 'four' | 'eight') => void;
  setContiguous: (on: boolean) => void;
  setColor: (color: PaintColor) => void;
  setSelectionCombine: (mode: EditSelectionCombineDto) => void;
  setSelectionAntialias: (on: boolean) => void;
  setWandTolerance: (tolerance: number) => void;
  setWandConnectivity: (c: EditSelectionConnectivityDto) => void;
  setWandContiguous: (on: boolean) => void;
  setColorRangeTolerance: (tolerance: number) => void;
  setColorRangeSoftness: (softness: number) => void;
  setSelectBrushMode: (mode: SelectBrushMode) => void;
  setSelectBrushShape: (shape: BrushShape) => void;
  setSelectBrushSize: (size: number) => void;
  stepSelectBrushSize: (delta: number) => void;
  setTransformAspectLock: (on: boolean) => void;
  setTransformInterpolation: (interpolation: EditLayerInterpolationDto) => void;
  /** 描いた色を最近の色の先頭に置く（同じ色は 1 つ）。 */
  rememberColor: (color: PaintColor) => void;
  /** 色と最近の色からパレットの番号を捨てる（別の画像を開くとき）。 */
  forgetPaletteIndexes: () => void;
}

export const DEFAULT_SELECTION_GROUPS: SelectionGroupMemory = {
  shape: 'selectRect',
  path: 'selectLasso',
  colorBrush: 'selectWand',
};

export const DEFAULT_TOOLS: ToolSettings = {
  tool: 'pen',
  shape: 'square',
  size: 1,
  pixelPerfect: false,
  blend: 'over',
  tolerance: 0,
  connectivity: 'four',
  contiguous: true,
  color: { rgba: [0, 0, 0, 255], index: null },
  recent: [],
  selectionGroups: { ...DEFAULT_SELECTION_GROUPS },
  selectionCombine: 'replace',
  selectionAntialias: true,
  wandTolerance: 32,
  wandConnectivity: 'four',
  wandContiguous: true,
  colorRangeTolerance: 32,
  colorRangeSoftness: 16,
  selectBrushMode: 'add',
  selectBrushShape: 'circle',
  selectBrushSize: 24,
  transformAspectLock: true,
  transformInterpolation: 'auto',
};

function clampInt(v: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, Math.round(Number.isFinite(v) ? v : lo)));
}

function byte(v: unknown): number {
  return typeof v === 'number' ? clampInt(v, 0, 255) : 0;
}

/** 色を確かめて直す（読めなければ null）。 */
export function normalizeColor(value: unknown): PaintColor | null {
  if (!value || typeof value !== 'object') return null;
  const v = value as { rgba?: unknown; index?: unknown };
  if (!Array.isArray(v.rgba) || v.rgba.length !== 4) return null;
  const [r, g, b, a] = v.rgba.map(byte) as [number, number, number, number];
  const index = typeof v.index === 'number' ? clampInt(v.index, 0, 255) : null;
  return { rgba: [r, g, b, a], index };
}

/** 同じ色か（RGBA と番号）。 */
export function sameColor(a: PaintColor, b: PaintColor): boolean {
  return a.index === b.index && a.rgba.every((v, i) => v === b.rgba[i]);
}

/** 最近の色の先頭に置く（同じ色は 1 つ。8 色まで）。 */
export function pushRecent(recent: readonly PaintColor[], color: PaintColor): PaintColor[] {
  return [color, ...recent.filter((c) => !sameColor(c, color))].slice(0, RECENT_COLORS);
}

/** パレットの番号を捨てた色（RGBA だけ）。 */
export function withoutIndex(color: PaintColor): PaintColor {
  return color.index === null ? color : { rgba: color.rgba, index: null };
}

/** 最近の色からパレットの番号を捨てる（同じ RGBA になった色は 1 つ）。 */
export function recentWithoutIndex(recent: readonly PaintColor[]): PaintColor[] {
  const out: PaintColor[] = [];
  for (const c of recent) {
    const plain = withoutIndex(c);
    if (!out.some((o) => sameColor(o, plain))) out.push(plain);
  }
  return out;
}

function parseSelectionGroups(raw: unknown): SelectionGroupMemory {
  const d = DEFAULT_SELECTION_GROUPS;
  if (!raw || typeof raw !== 'object') return { ...d };
  const r = raw as Partial<Record<SelectionToolGroup, unknown>>;
  return {
    shape: r.shape === 'selectRect' || r.shape === 'selectEllipse' ? r.shape : d.shape,
    path: r.path === 'selectLasso' || r.path === 'selectPolygon' ? r.path : d.path,
    colorBrush:
      r.colorBrush === 'selectWand' ||
      r.colorBrush === 'selectColorRange' ||
      r.colorBrush === 'selectBrush'
        ? r.colorBrush
        : d.colorBrush,
  };
}

/** 組記憶を `tool` に合わせて更新する。 */
function rememberGroupTool(groups: SelectionGroupMemory, tool: EditorTool): SelectionGroupMemory {
  if (tool === 'selectRect' || tool === 'selectEllipse') {
    return groups.shape === tool ? groups : { ...groups, shape: tool };
  }
  if (tool === 'selectLasso' || tool === 'selectPolygon') {
    return groups.path === tool ? groups : { ...groups, path: tool };
  }
  if (tool === 'selectWand' || tool === 'selectColorRange' || tool === 'selectBrush') {
    return groups.colorBrush === tool ? groups : { ...groups, colorBrush: tool };
  }
  return groups;
}

/** 保存した設定を読む（項目ごとに確かめ、だめなものは既定）。 */
export function parseSettings(text: string | null): ToolSettings {
  if (!text) return DEFAULT_TOOLS;
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    return DEFAULT_TOOLS;
  }
  if (!raw || typeof raw !== 'object') return DEFAULT_TOOLS;
  const r = raw as Partial<Record<keyof ToolSettings, unknown>>;
  const d = DEFAULT_TOOLS;
  const tool: EditorTool =
    EDITOR_TOOLS.includes(r.tool as EditorTool) && r.tool !== 'crop'
      ? (r.tool as EditorTool)
      : d.tool;
  const selectionGroups = rememberGroupTool(parseSelectionGroups(r.selectionGroups), tool);
  return {
    tool,
    shape: r.shape === 'circle' || r.shape === 'square' ? r.shape : d.shape,
    size: typeof r.size === 'number' ? clampInt(r.size, BRUSH_MIN, BRUSH_MAX) : d.size,
    pixelPerfect: typeof r.pixelPerfect === 'boolean' ? r.pixelPerfect : d.pixelPerfect,
    blend: r.blend === 'replace' || r.blend === 'over' ? r.blend : d.blend,
    tolerance: typeof r.tolerance === 'number' ? clampInt(r.tolerance, 0, 255) : d.tolerance,
    connectivity:
      r.connectivity === 'eight' || r.connectivity === 'four' ? r.connectivity : d.connectivity,
    contiguous: typeof r.contiguous === 'boolean' ? r.contiguous : d.contiguous,
    // パレットの番号は画像ごとなので、保存したものがあっても読まない
    color: withoutIndex(normalizeColor(r.color) ?? d.color),
    recent: Array.isArray(r.recent)
      ? recentWithoutIndex(
          r.recent.map(normalizeColor).filter((c): c is PaintColor => c !== null),
        ).slice(0, RECENT_COLORS)
      : d.recent,
    selectionGroups,
    selectionCombine: SELECTION_COMBINE_MODES.includes(
      r.selectionCombine as EditSelectionCombineDto,
    )
      ? (r.selectionCombine as EditSelectionCombineDto)
      : d.selectionCombine,
    selectionAntialias:
      typeof r.selectionAntialias === 'boolean' ? r.selectionAntialias : d.selectionAntialias,
    wandTolerance:
      typeof r.wandTolerance === 'number' ? clampInt(r.wandTolerance, 0, 255) : d.wandTolerance,
    wandConnectivity:
      r.wandConnectivity === 'eight' || r.wandConnectivity === 'four'
        ? r.wandConnectivity
        : d.wandConnectivity,
    wandContiguous: typeof r.wandContiguous === 'boolean' ? r.wandContiguous : d.wandContiguous,
    colorRangeTolerance:
      typeof r.colorRangeTolerance === 'number'
        ? clampInt(r.colorRangeTolerance, 0, 255)
        : d.colorRangeTolerance,
    colorRangeSoftness:
      typeof r.colorRangeSoftness === 'number'
        ? clampInt(r.colorRangeSoftness, 0, 255)
        : d.colorRangeSoftness,
    selectBrushMode:
      r.selectBrushMode === 'add' || r.selectBrushMode === 'subtract'
        ? r.selectBrushMode
        : d.selectBrushMode,
    selectBrushShape:
      r.selectBrushShape === 'circle' || r.selectBrushShape === 'square'
        ? r.selectBrushShape
        : d.selectBrushShape,
    selectBrushSize:
      typeof r.selectBrushSize === 'number'
        ? clampInt(r.selectBrushSize, BRUSH_MIN, BRUSH_MAX)
        : d.selectBrushSize,
    transformAspectLock:
      typeof r.transformAspectLock === 'boolean' ? r.transformAspectLock : d.transformAspectLock,
    transformInterpolation: LAYER_INTERPOLATIONS.includes(
      r.transformInterpolation as EditLayerInterpolationDto,
    )
      ? (r.transformInterpolation as EditLayerInterpolationDto)
      : d.transformInterpolation,
  };
}

function load(): ToolSettings {
  try {
    return parseSettings(window.localStorage.getItem(STORAGE_KEY));
  } catch {
    return DEFAULT_TOOLS;
  }
}

function save(s: ToolSettings): void {
  try {
    const out: ToolSettings = {
      tool: s.tool,
      shape: s.shape,
      size: s.size,
      pixelPerfect: s.pixelPerfect,
      blend: s.blend,
      tolerance: s.tolerance,
      connectivity: s.connectivity,
      contiguous: s.contiguous,
      // パレットの番号は書かない（画像ごとに意味が違う。RGBA だけ）
      color: withoutIndex(s.color),
      recent: recentWithoutIndex(s.recent),
      selectionGroups: { ...s.selectionGroups },
      selectionCombine: s.selectionCombine,
      selectionAntialias: s.selectionAntialias,
      wandTolerance: s.wandTolerance,
      wandConnectivity: s.wandConnectivity,
      wandContiguous: s.wandContiguous,
      colorRangeTolerance: s.colorRangeTolerance,
      colorRangeSoftness: s.colorRangeSoftness,
      selectBrushMode: s.selectBrushMode,
      selectBrushShape: s.selectBrushShape,
      selectBrushSize: s.selectBrushSize,
      transformAspectLock: s.transformAspectLock,
      transformInterpolation: s.transformInterpolation,
    };
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(out));
  } catch {
    // 書けなければ（プライベートな窓など）このセッションの間だけ覚える
  }
}

export const useToolStore = create<ToolState>((set, get) => {
  const update = (patch: Partial<ToolSettings>) => {
    set(patch);
    save(get());
  };
  return {
    ...load(),
    setTool: (tool) =>
      update({
        tool,
        selectionGroups: rememberGroupTool(get().selectionGroups, tool),
      }),
    setShape: (shape) => update({ shape }),
    setSize: (size) => update({ size: clampInt(size, BRUSH_MIN, BRUSH_MAX) }),
    stepSize: (delta) => update({ size: clampInt(get().size + delta, BRUSH_MIN, BRUSH_MAX) }),
    setPixelPerfect: (pixelPerfect) => update({ pixelPerfect }),
    setBlend: (blend) => update({ blend }),
    setTolerance: (tolerance) => update({ tolerance: clampInt(tolerance, 0, 255) }),
    setConnectivity: (connectivity) => update({ connectivity }),
    setContiguous: (contiguous) => update({ contiguous }),
    setColor: (color) => update({ color }),
    setSelectionCombine: (selectionCombine) => update({ selectionCombine }),
    setSelectionAntialias: (selectionAntialias) => update({ selectionAntialias }),
    setWandTolerance: (wandTolerance) => update({ wandTolerance: clampInt(wandTolerance, 0, 255) }),
    setWandConnectivity: (wandConnectivity) => update({ wandConnectivity }),
    setWandContiguous: (wandContiguous) => update({ wandContiguous }),
    setColorRangeTolerance: (colorRangeTolerance) =>
      update({ colorRangeTolerance: clampInt(colorRangeTolerance, 0, 255) }),
    setColorRangeSoftness: (colorRangeSoftness) =>
      update({ colorRangeSoftness: clampInt(colorRangeSoftness, 0, 255) }),
    setSelectBrushMode: (selectBrushMode) => update({ selectBrushMode }),
    setSelectBrushShape: (selectBrushShape) => update({ selectBrushShape }),
    setSelectBrushSize: (selectBrushSize) =>
      update({ selectBrushSize: clampInt(selectBrushSize, BRUSH_MIN, BRUSH_MAX) }),
    stepSelectBrushSize: (delta) =>
      update({ selectBrushSize: clampInt(get().selectBrushSize + delta, BRUSH_MIN, BRUSH_MAX) }),
    setTransformAspectLock: (transformAspectLock) => update({ transformAspectLock }),
    setTransformInterpolation: (transformInterpolation) => update({ transformInterpolation }),
    rememberColor: (color) => update({ recent: pushRecent(get().recent, color) }),
    forgetPaletteIndexes: () => {
      const { color, recent } = get();
      if (color.index === null && recent.every((c) => c.index === null)) return;
      update({ color: withoutIndex(color), recent: recentWithoutIndex(recent) });
    },
  };
});
