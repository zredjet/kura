/** エディタのツールの設定（ツール・左レール直近記憶・ブラシ・グラデーション・修正・色。localStorage 永続化）。 */

import { create } from 'zustand';

import type {
  EditLayerInterpolationDto,
  EditLiquifyEdgeDto,
  EditSelectionCombineDto,
  EditSelectionConnectivityDto,
  EditWarpFilterDto,
} from '../../../ipc/edit';
import {
  type BrushShape,
  type GradientKind,
  type GradientStop,
  SOFT_BLEND_MODES,
  type SoftBlendMode,
} from '../../../lib/paint';
import { onLibraryReset } from '../../../stores/libraryReset';
import { registerImageRulersProvider } from '../editorMenuBridge';
import type { LiquifySubtool, LiquifyTwirlDir } from './liquifyStream';
import type { RulerUnit, SnapLayerBox, SnapTargets } from './snap';
import type { Blend, PaintColor } from './stroke';
import {
  normalizeDashArray,
  SHAPE_ARROW_HEAD_MAX,
  SHAPE_ARROW_HEAD_MIN,
  SHAPE_COORD_MAX,
  SHAPE_DASH_OFFSET_MAX,
  SHAPE_MITER_LIMIT_MAX,
  SHAPE_MITER_LIMIT_MIN,
  SHAPE_POLY_SIDES_MAX,
  SHAPE_POLY_SIDES_MIN,
  SHAPE_ROTATION_DEG_MAX,
  SHAPE_STAR_RATIO_MAX,
  SHAPE_STAR_RATIO_MIN,
  SHAPE_STROKE_WIDTH_MAX,
  SHAPE_STROKE_WIDTH_MIN,
  STROKE_ALIGNS,
  STROKE_CAPS,
  type StrokeAlign,
  type StrokeCap,
  VECTOR_FILL_RULES,
  type VectorFillRule,
} from './shapeParams';
import {
  DEFAULT_TEXT_PARAMS,
  TEXT_ALIGNS,
  TEXT_FACE_INDEX_MAX,
  TEXT_FONT_SIZE_MAX,
  TEXT_FONT_SIZE_MIN,
  TEXT_LAYOUT_MODES,
  TEXT_LETTER_SPACING_MAX,
  TEXT_LETTER_SPACING_MIN,
  TEXT_LINE_HEIGHT_MAX,
  TEXT_LINE_HEIGHT_MIN,
  TEXT_STROKE_WIDTH_MAX,
  TEXT_STROKE_WIDTH_MIN,
  TEXT_WRITING_MODES,
  type TextAlign,
  type TextLayoutMode,
  type TextWritingMode,
  VECTOR_FILL_KINDS,
  VECTOR_STROKE_JOINS,
  type VectorFillKind,
  type VectorStrokeJoin,
} from './textParams';

/** 選択範囲のツール（M21 段 5・M26 段 4）。 */
export type SelectionTool =
  | 'selectRect'
  | 'selectEllipse'
  | 'selectLasso'
  | 'selectPolygon'
  | 'selectWand'
  | 'selectColorRange'
  | 'selectBrush'
  | 'selectSubject'
  | 'sam';

export const SELECTION_TOOLS: readonly SelectionTool[] = [
  'selectRect',
  'selectEllipse',
  'selectLasso',
  'selectPolygon',
  'selectWand',
  'selectColorRange',
  'selectBrush',
  'selectSubject',
  'sam',
];

/** 左ツールレールの選択 3 組（案 1C）。 */
export type SelectionToolGroup = 'shape' | 'path' | 'colorBrush';

export const SELECTION_TOOL_GROUPS: Readonly<Record<SelectionToolGroup, readonly SelectionTool[]>> =
  {
    shape: ['selectRect', 'selectEllipse'],
    path: ['selectLasso', 'selectPolygon'],
    colorBrush: ['selectWand', 'selectColorRange', 'selectBrush', 'selectSubject', 'sam'],
  };

/** 移動・変形・ナビグループのツール（M25 案 R-A1：`手のひら (H)` を枠 1 へ統合）。 */
export type TransformGroupTool = 'move' | 'hand' | 'freeTransform' | 'warp' | 'liquify';
/** 切り抜き・遠近グループのツール（M24 段 5）。 */
export type CropPerspectiveGroupTool = 'crop' | 'perspective';
/** ブラシグループのツール（M23 段 5・M25 で `pen` は「ドットペン」へ名称統一）。 */
export type BrushGroupTool = 'softBrush' | 'pen';
/** 塗り・グラデーショングループのツール（M23 段 5）。 */
export type PaintFillGroupTool = 'fill' | 'gradient';
/** 修復・スタンプ亜群のツール（M25 案 R-A1 で修正・修復グループへ 3 群統合）。 */
export type HealStampGroupTool = 'spotHeal' | 'healBrush' | 'cloneStamp';
/** 質感・明暗修正亜群のツール。 */
export type RetouchGroupTool = 'smudge' | 'blur' | 'sharpen' | 'dodge' | 'burn' | 'sponge';
/** 修正・修復グループの全 9 ツール（修復 3・質感 3・明暗彩度 3）。 */
export type AnyRetouchTool = HealStampGroupTool | RetouchGroupTool;
/** 図形 7 種のツール（U / ⇧U。M25 段 5）。 */
export type ShapeTool =
  | 'shapeRect'
  | 'shapeRoundedRect'
  | 'shapeEllipse'
  | 'shapePolygon'
  | 'shapeStar'
  | 'shapeLine'
  | 'shapeArrow';
/** 図形・パスグループのツール（図形 7 種＋ベクターペン P。M25 段 5）。 */
export type VectorGroupTool = ShapeTool | 'vectorPen';

export const TRANSFORM_GROUP_TOOLS: readonly TransformGroupTool[] = [
  'move',
  'hand',
  'freeTransform',
  'warp',
  'liquify',
];
export const CROP_PERSPECTIVE_GROUP_TOOLS: readonly CropPerspectiveGroupTool[] = [
  'crop',
  'perspective',
];
export const BRUSH_GROUP_TOOLS: readonly BrushGroupTool[] = ['softBrush', 'pen'];
export const PAINT_FILL_GROUP_TOOLS: readonly PaintFillGroupTool[] = ['fill', 'gradient'];
export const HEAL_STAMP_GROUP_TOOLS: readonly HealStampGroupTool[] = [
  'spotHeal',
  'healBrush',
  'cloneStamp',
];
export const RETOUCH_TEXTURE_TOOLS: readonly RetouchGroupTool[] = ['smudge', 'blur', 'sharpen'];
export const RETOUCH_TONE_TOOLS: readonly RetouchGroupTool[] = ['dodge', 'burn', 'sponge'];
export const RETOUCH_GROUP_TOOLS: readonly RetouchGroupTool[] = [
  ...RETOUCH_TEXTURE_TOOLS,
  ...RETOUCH_TONE_TOOLS,
];
export const ALL_RETOUCH_TOOLS: readonly AnyRetouchTool[] = [
  ...HEAL_STAMP_GROUP_TOOLS,
  ...RETOUCH_GROUP_TOOLS,
];
export const SHAPE_TOOLS: readonly ShapeTool[] = [
  'shapeRect',
  'shapeRoundedRect',
  'shapeEllipse',
  'shapePolygon',
  'shapeStar',
  'shapeLine',
  'shapeArrow',
];
export const VECTOR_GROUP_TOOLS: readonly VectorGroupTool[] = [...SHAPE_TOOLS, 'vectorPen'];

/** 左ツールレールの全 9 組（案 R-A1：移動・変形・ナビ、切り抜き・遠近、選択 3 組、ブラシ、塗り・グラデ、修正・修復 3 群統合、図形・パス）。 */
export type ToolRailGroup =
  | 'transform'
  | 'cropPerspective'
  | SelectionToolGroup
  | 'brush'
  | 'paintFill'
  | 'retouch'
  | 'vector';

export const TOOL_RAIL_GROUPS: Readonly<Record<ToolRailGroup, readonly EditorTool[]>> = {
  transform: TRANSFORM_GROUP_TOOLS,
  cropPerspective: CROP_PERSPECTIVE_GROUP_TOOLS,
  shape: SELECTION_TOOL_GROUPS.shape,
  path: SELECTION_TOOL_GROUPS.path,
  colorBrush: SELECTION_TOOL_GROUPS.colorBrush,
  brush: BRUSH_GROUP_TOOLS,
  paintFill: PAINT_FILL_GROUP_TOOLS,
  retouch: ALL_RETOUCH_TOOLS,
  vector: VECTOR_GROUP_TOOLS,
};

/** ツール（切り抜き・自由変形・ワープ・遠近の補正は確定モードのため、保存した設定からは戻さない）。 */
export type EditorTool =
  | TransformGroupTool
  | CropPerspectiveGroupTool
  | SelectionTool
  | BrushGroupTool
  | 'eraser'
  | PaintFillGroupTool
  | AnyRetouchTool
  | 'text'
  | VectorGroupTool
  | 'eyedropper';

export const EDITOR_TOOLS: readonly EditorTool[] = [
  ...TRANSFORM_GROUP_TOOLS,
  ...CROP_PERSPECTIVE_GROUP_TOOLS,
  ...SELECTION_TOOLS,
  ...BRUSH_GROUP_TOOLS,
  'eraser',
  ...PAINT_FILL_GROUP_TOOLS,
  ...ALL_RETOUCH_TOOLS,
  'text',
  ...VECTOR_GROUP_TOOLS,
  'eyedropper',
];

/** 起動時に localStorage からそのまま復元しない確定モードツール（切り抜き・自由変形・ワープ・遠近の補正）。 */
export function isModalConfirmTool(tool: EditorTool): boolean {
  return tool === 'crop' || tool === 'freeTransform' || tool === 'warp' || tool === 'perspective';
}

/** ツールが選択ツールか。 */
export function isSelectionTool(tool: EditorTool): tool is SelectionTool {
  return (SELECTION_TOOLS as readonly string[]).includes(tool);
}

/** ツールが修復・スタンプ・修正ブラシの 9 ツールか。 */
export function isRetouchTool(tool: EditorTool): tool is AnyRetouchTool {
  return (ALL_RETOUCH_TOOLS as readonly string[]).includes(tool);
}

/** ツールが図形 7 種のいずれかか。 */
export function isShapeTool(tool: EditorTool): tool is ShapeTool {
  return (SHAPE_TOOLS as readonly string[]).includes(tool);
}

/** ツールが図形・ベクターパスグループ（図形 7 種またはベクターペン P）か。 */
export function isVectorTool(tool: EditorTool): tool is VectorGroupTool {
  return (VECTOR_GROUP_TOOLS as readonly string[]).includes(tool);
}

/** `Indexed8` 画像で使えないツール（柔らかいブラシ・グラデーション・修復／修正 9 種。移動・変形・文字・図形は自動昇格で有効）か。 */
export function isIndexed8UnsupportedTool(tool: EditorTool): boolean {
  return tool === 'softBrush' || tool === 'gradient' || isRetouchTool(tool);
}

/** 複数フレーム画像（`ValueKind::Frames`）で使えないツール（移動・変形 4 種・遠近の補正・選択 7 種・修復／修正 9 種・文字・図形／パス 8 種。手のひら・切り抜きは有効）か。 */
export function isMultiFrameUnsupportedTool(tool: EditorTool): boolean {
  return (
    tool === 'move' ||
    tool === 'freeTransform' ||
    tool === 'warp' ||
    tool === 'liquify' ||
    tool === 'perspective' ||
    isSelectionTool(tool) ||
    isRetouchTool(tool) ||
    tool === 'text' ||
    isVectorTool(tool)
  );
}

/** 選択ツールが属する組（選択ツールでなければ null）。 */
export function groupOfSelectionTool(tool: EditorTool): SelectionToolGroup | null {
  if (tool === 'selectRect' || tool === 'selectEllipse') return 'shape';
  if (tool === 'selectLasso' || tool === 'selectPolygon') return 'path';
  if (
    tool === 'selectWand' ||
    tool === 'selectColorRange' ||
    tool === 'selectBrush' ||
    tool === 'selectSubject' ||
    tool === 'sam'
  ) {
    return 'colorBrush';
  }
  return null;
}

/** ツールが属する左ツールレールの組（単体ボタンなら null）。 */
export function groupOfTool(tool: EditorTool): ToolRailGroup | null {
  if ((TRANSFORM_GROUP_TOOLS as readonly string[]).includes(tool)) return 'transform';
  if ((CROP_PERSPECTIVE_GROUP_TOOLS as readonly string[]).includes(tool)) return 'cropPerspective';
  const sel = groupOfSelectionTool(tool);
  if (sel) return sel;
  if (tool === 'softBrush' || tool === 'pen') return 'brush';
  if (tool === 'fill' || tool === 'gradient') return 'paintFill';
  if ((ALL_RETOUCH_TOOLS as readonly string[]).includes(tool)) return 'retouch';
  if ((VECTOR_GROUP_TOOLS as readonly string[]).includes(tool)) return 'vector';
  return null;
}

/** 図形 7 種の次のツールへ回す（⇧U）。 */
export function nextShapeTool(current: ShapeTool): ShapeTool {
  const i = SHAPE_TOOLS.indexOf(current);
  return SHAPE_TOOLS[(i + 1) % SHAPE_TOOLS.length] ?? SHAPE_TOOLS[0]!;
}

/** 組の中の次のツールへ回す（⇧M・⇧L・⇧W）。 */
export function nextToolInGroup(group: SelectionToolGroup, current: SelectionTool): SelectionTool {
  const list = SELECTION_TOOL_GROUPS[group];
  const i = list.indexOf(current);
  return list[(i + 1) % list.length] ?? list[0]!;
}

/** 消しゴムのモード（柔らかい／ドット絵）。 */
export type EraserMode = 'soft' | 'pixel';
/** 覆い焼き・焼き込みの輝度帯域。 */
export type ToneRange = 'shadows' | 'midtones' | 'highlights';
/** スポンジのモード。 */
export type SpongeMode = 'saturate' | 'desaturate';

export const GRADIENT_KINDS: readonly GradientKind[] = ['linear', 'radial', 'angular'];
export const TONE_RANGES: readonly ToneRange[] = ['shadows', 'midtones', 'highlights'];
export const SPONGE_MODES: readonly SpongeMode[] = ['saturate', 'desaturate'];

/** レイヤー拡大縮小の補間選択肢（M22 段 5）。 */
export const LAYER_INTERPOLATIONS: readonly EditLayerInterpolationDto[] = [
  'auto',
  'smooth',
  'nearest',
];

/** 自由変形・ワープ・遠近の補正の補間フィルタ選択肢（M24 段 5・段 6）。 */
export const WARP_FILTERS: readonly EditWarpFilterDto[] = ['lanczos3', 'bilinear', 'nearest'];

/** ゆがみの 5 ツール選択肢（M24 段 6）。 */
export const LIQUIFY_SUBTOOLS: readonly LiquifySubtool[] = [
  'push',
  'bloat',
  'pinch',
  'twirl',
  'reconstruct',
];
/** ゆがみの渦の向き選択肢（M24 段 6）。 */
export const LIQUIFY_TWIRL_DIRS: readonly LiquifyTwirlDir[] = ['cw', 'ccw'];
/** ゆがみの端の扱い選択肢（M24 段 6）。 */
export const LIQUIFY_EDGES: readonly EditLiquifyEdgeDto[] = ['clamp', 'transparent'];
/** ゆがみの補間選択肢（高精細／滑らか。M24 段 6）。 */
export const LIQUIFY_FILTERS: readonly ('lanczos3' | 'bilinear')[] = ['lanczos3', 'bilinear'];

/** ワープ制御格子の分割数選択肢（2×2 / 3×3［既定］ / 4×4。M24 段 5）。 */
export type WarpGridSize = 2 | 3 | 4;
export const WARP_GRID_SIZES: readonly WarpGridSize[] = [2, 3, 4];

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
/** ドット絵ペン／選択筆の大きさの範囲（エンジンの `Brush.size`）。 */
export const BRUSH_MIN = 1;
export const BRUSH_MAX = 255;
/** 柔らかいブラシ・修正ブラシの大きさの範囲（エンジンの `SoftBrush.size`）。 */
export const SOFT_BRUSH_MIN = 1;
export const SOFT_BRUSH_MAX = 512;
export const SOFT_HARDNESS_MIN = 0;
export const SOFT_HARDNESS_MAX = 100;
export const SOFT_SPACING_MIN = 1;
export const SOFT_SPACING_MAX = 500;
export const SOFT_FLOW_MIN = 1;
export const SOFT_FLOW_MAX = 100;
export const SOFT_OPACITY_MIN = 1;
export const SOFT_OPACITY_MAX = 100;
export const SOFT_STABILIZER_MIN = 0;
export const SOFT_STABILIZER_MAX = 100;
export const GRADIENT_MIN_STOPS = 2;
export const GRADIENT_MAX_STOPS = 32;

/** 定規の単位選択肢（M27-1）。 */
export const RULER_UNITS: readonly RulerUnit[] = ['px', 'percent'];
/** 他レイヤースナップの矩形基準選択肢（M27-1）。 */
export const SNAP_LAYER_BOXES: readonly SnapLayerBox[] = ['body', 'visual'];
export const SNAP_THRESHOLD_MIN = 2;
export const SNAP_THRESHOLD_MAX = 24;
export const SNAP_THRESHOLD_DEFAULT = 8;
export const GRID_SIZE_MIN = 2;
export const GRID_SIZE_MAX = 512;
export const GRID_SIZE_DEFAULT = 16;

export type { RulerUnit, SnapLayerBox, SnapTargets };

export const DEFAULT_SNAP_TARGETS: SnapTargets = {
  edges: true,
  center: true,
  grid: true,
  guides: true,
  layers: true,
};

const STORAGE_KEY = 'kura.editor.tools';

/**
 * M23 柔らかいブラシ・修正ブラシの適応サイズ刻み（docs/design.md §6・承認モック ImageBrushRetouch.html）：
 * `1..10: ±1, 10..30: ±2, 30..100: ±5, 100..250: ±10, 250..512: ±25`（`1..=512` クランプ）。
 */
export function adaptiveBrushStep(size: number, dir: -1 | 1): number {
  const s = clampInt(size, SOFT_BRUSH_MIN, SOFT_BRUSH_MAX);
  let step: number;
  if (dir > 0) {
    if (s < 10) step = 1;
    else if (s < 30) step = 2;
    else if (s < 100) step = 5;
    else if (s < 250) step = 10;
    else step = 25;
  } else {
    if (s <= 10) step = 1;
    else if (s <= 30) step = 2;
    else if (s <= 100) step = 5;
    else if (s <= 250) step = 10;
    else step = 25;
  }
  return clampInt(s + dir * step, SOFT_BRUSH_MIN, SOFT_BRUSH_MAX);
}

/** M23 柔らかいブラシ・柔らかい消しゴム・修復／スタンプ・修正 6 種か（`[`/`]` 適応刻み・`⇧[`/`⇧]` 硬さ ±10%）。 */
export function isM23SoftBrushTool(tool: EditorTool, eraserMode: EraserMode): boolean {
  return (
    tool === 'softBrush' || (tool === 'eraser' && eraserMode === 'soft') || isRetouchTool(tool)
  );
}

/** ドット絵ペン・ドット消しゴム・ブラシで選ぶか（`[`/`]` ±1・`⇧[`/`⇧]` ±10）。 */
export function isPixelBrushTool(tool: EditorTool, eraserMode: EraserMode): boolean {
  return tool === 'pen' || (tool === 'eraser' && eraserMode === 'pixel') || tool === 'selectBrush';
}

/** 実寸ブラシ輪郭カーソルを出すツールか（M23 ブラシ／修正＋M24 ゆがみ）。 */
export function isBrushCursorTool(tool: EditorTool, eraserMode: EraserMode): boolean {
  return (
    tool === 'liquify' || isM23SoftBrushTool(tool, eraserMode) || isPixelBrushTool(tool, eraserMode)
  );
}

export interface SelectionGroupMemory {
  shape: 'selectRect' | 'selectEllipse';
  path: 'selectLasso' | 'selectPolygon';
  colorBrush: 'selectWand' | 'selectColorRange' | 'selectBrush' | 'selectSubject' | 'sam';
}

/** 選択 3 組以外の左レール 6 組の直近記憶（案 R-A1）。 */
export interface ToolGroupMemory {
  transform: TransformGroupTool;
  cropPerspective: CropPerspectiveGroupTool;
  brush: BrushGroupTool;
  paintFill: PaintFillGroupTool;
  retouch: AnyRetouchTool;
  vector: VectorGroupTool;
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
  /** 左ツールレールの選択 3 組で最後に選んだツール。 */
  selectionGroups: SelectionGroupMemory;
  /** 左ツールレールの M23 4 組で最後に選んだツール。 */
  toolGroups: ToolGroupMemory;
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
  /** ブラシで選ぶの足し引き。 */
  selectBrushMode: SelectBrushMode;
  /** ブラシで選ぶの形。 */
  selectBrushShape: BrushShape;
  /** ブラシで選ぶの大きさ（1〜255）。 */
  selectBrushSize: number;
  /** 移動ツールの軸平行拡大縮小で縦横比を固定するか（既定 ON。ドラッグ中の ⇧ で一時反転）。 */
  transformAspectLock: boolean;
  /** 移動ツールの軸平行拡大縮小で使う既定の補間（自動／滑らか／最近傍）。 */
  transformInterpolation: EditLayerInterpolationDto;
  /** 自由変形・ワープの既定補間フィルタ（Lanczos3／双線形／最近傍。M24 段 5）。 */
  warpFilter: EditWarpFilterDto;
  /** ワープ制御格子の既定分割数（2 / 3 / 4。M24 段 5）。 */
  warpGridSize: WarpGridSize;
  /** ゆがみ（Y）の 5 ツール（押し出し／膨張／収縮／渦／復元。M24 段 6）。 */
  liquifySubtool: LiquifySubtool;
  /** ゆがみ（Y）の渦の向き（時計回り／反時計。M24 段 6）。 */
  liquifyTwirlDir: LiquifyTwirlDir;
  /** ゆがみ（Y）のブラシ直径（1〜512 px、既定 72。M24 段 6）。 */
  liquifySize: number;
  /** ゆがみ（Y）の強さ（1〜100%、既定 60。M24 段 6）。 */
  liquifyStrength: number;
  /** ゆがみ（Y）の硬さ（0〜100%、既定 50。M24 段 6）。 */
  liquifyHardness: number;
  /** ゆがみ（Y）の間隔（1〜500%、既定 15。M24 段 6）。 */
  liquifySpacing: number;
  /** ゆがみ（Y）の端の扱い（端を延ばす／透明にする。M24 段 6）。 */
  liquifyEdge: EditLiquifyEdgeDto;
  /** ゆがみ（Y）の補間フィルタ（滑らか高精細／滑らか。M24 段 6）。 */
  liquifyFilter: 'lanczos3' | 'bilinear';
  /** 消しゴムの種類（柔らかい／ドット。`Indexed8` では自動でドット扱い）。 */
  eraserMode: EraserMode;
  /** 柔らかいブラシ・修正ブラシの形（円／四角）。 */
  softShape: BrushShape;
  /** 柔らかいブラシ・修正ブラシの大きさ（1〜512 px）。 */
  softSize: number;
  /** 柔らかいブラシ・修正ブラシの硬さ（0〜100%）。 */
  softHardness: number;
  /** 柔らかいブラシ・修正ブラシの間隔（1〜500%）。 */
  softSpacing: number;
  /** 柔らかいブラシ・柔らかい消しゴムの流量（1〜100%）。 */
  softFlow: number;
  /** 柔らかいブラシ・柔らかい消しゴムの不透明度（1〜100%）。 */
  softOpacity: number;
  /** Pulled String 手ぶれ補正のひも長（0〜100 px）。 */
  softStabilizer: number;
  /** 柔らかいブラシの合成モード（整数 15 種）。 */
  softBlend: SoftBlendMode;
  /** グラデーションの種類（線形／円形／角度）。 */
  gradientKind: GradientKind;
  /** グラデーションのカラーストップ（2〜32 個、`pos: 0..=65535` 昇順）。 */
  gradientStops: GradientStop[];
  /** グラデーションの不透明度（1〜100%）。 */
  gradientOpacity: number;
  /** グラデーションの合成モード（整数 15 種）。 */
  gradientBlend: SoftBlendMode;
  /** グラデーションの 64×64 ブルーノイズディザ ON/OFF（既定 ON）。 */
  gradientDither: boolean;
  /** 指先・ぼかし・シャープの強さ（1〜100%）。 */
  retouchStrength: number;
  /** 覆い焼き・焼き込みの対象輝度帯域。 */
  dodgeBurnRange: ToneRange;
  /** 覆い焼き・焼き込みの露光量（1〜100%）。 */
  dodgeBurnExposure: number;
  /** スポンジのモード（彩度を上げる／下げる）。 */
  spongeMode: SpongeMode;
  /** スポンジの流量（1〜100%）。 */
  spongeFlow: number;
  /** コピースタンプの位置合わせ ON/OFF。 */
  cloneAligned: boolean;
  /** コピースタンプの流量（1〜100%）。 */
  cloneFlow: number;
  /** コピースタンプの合成モード（整数 15 種）。 */
  cloneBlend: SoftBlendMode;
  /** 図形 7 種の直近記憶（`U` キーで直前の図形種別へ戻る用。M25 段 5）。 */
  lastShapeTool: ShapeTool;
  /** 文字ツールの既定フォント（ライブラリ内アイテム ID。ライブラリ跨ぎの誤参照防止のため localStorage へは永続化しない）。 */
  textFontItemId: number | null;
  /** 文字ツールの既定 TTC face 番号（`0..=65535`）。 */
  textFaceIndex: number;
  /** 文字ツールの既定サイズ（`1..=2000` px）。 */
  textSize: number;
  /** 文字ツールの既定揃え。 */
  textAlign: TextAlign;
  /** 文字ツールの既定組み方向。 */
  textWritingMode: TextWritingMode;
  /** 文字ツールの既定枠の形。 */
  textLayout: TextLayoutMode;
  /** 文字ツールの既定行間倍率（`0.5..=4.0`）。 */
  textLineHeight: number;
  /** 文字ツールの既定字間（`-500..=500` px）。 */
  textLetterSpacing: number;
  /** 文字ツールの既定下線。 */
  textUnderline: boolean;
  /** 文字ツールの既定打消し線。 */
  textStrikethrough: boolean;
  /** 文字ツールの既定単色塗り（RGBA8）。 */
  textColor: [number, number, number, number];
  /** 文字ツールの既定縁取り幅（`0..=200` px、`0` はなし）。 */
  textStrokeWidth: number;
  /** 文字ツールの既定縁取り色（RGBA8）。 */
  textStrokeColor: [number, number, number, number];
  /** 文字ツールの既定縁取り角形状。 */
  textStrokeJoin: VectorStrokeJoin;
  /** 図形・ベクターペンの既定塗り種別（M25 段 6）。 */
  shapeFillKind: VectorFillKind;
  /** 図形・ベクターペンの既定塗り色（RGBA8）。 */
  shapeFillColor: [number, number, number, number];
  /** 図形・ベクターペンの既定線幅（`0..=500` px、`0` は線なし）。 */
  shapeStrokeWidth: number;
  /** 図形・ベクターペンの既定線色（RGBA8）。 */
  shapeStrokeColor: [number, number, number, number];
  /** 図形・ベクターペンの既定線配置。 */
  shapeStrokeAlign: StrokeAlign;
  /** 図形・ベクターペンの既定線先端。 */
  shapeStrokeCap: StrokeCap;
  /** 図形・ベクターペンの既定線角。 */
  shapeStrokeJoin: VectorStrokeJoin;
  /** 図形・ベクターペンの既定マイター限界（`1..=100`）。 */
  shapeStrokeMiterLimit: number;
  /** 図形・ベクターペンの既定破線パターン。 */
  shapeStrokeDash: number[];
  /** 図形・ベクターペンの既定破線オフセット（`-10000..=10000`）。 */
  shapeStrokeDashOffset: number;
  /** 角丸矩形の既定角丸半径（px）。 */
  shapeCornerRadius: number;
  /** 多角形の既定辺数（`3..=64`）。 */
  shapePolygonSides: number;
  /** 星の既定頂点数（`3..=64`）。 */
  shapeStarPoints: number;
  /** 星の既定内径比（`0.05..=0.95`）。 */
  shapeStarInnerRatio: number;
  /** 多角形・星の既定回転角（`-360..=360`°）。 */
  shapeRotationDeg: number;
  /** 矢印の既定矢じり長さ（`2..=500` px）。 */
  shapeArrowHeadLength: number;
  /** 矢印の既定矢じり幅（`2..=500` px）。 */
  shapeArrowHeadWidth: number;
  /** 矢印の始点矢じり有無。 */
  shapeArrowStartHead: boolean;
  /** 矢印の終点矢じり有無。 */
  shapeArrowEndHead: boolean;
  /** ベクターパスの既定塗り規則。 */
  shapeFillRule: VectorFillRule;
  /** 定規を表示するか（⌘R。既定 OFF。M27-1）。 */
  rulersVisible: boolean;
  /** ガイド線を表示するか（既定 ON。M27-1）。 */
  guidesVisible: boolean;
  /** キャンバスグリッドを表示するか（既定 OFF。M27-1）。 */
  gridVisible: boolean;
  /** キャンバスグリッド間隔（`2..=512` px、既定 16。M27-1）。 */
  gridSize: number;
  /** スナップを有効にするか（既定 ON。ドラッグ中の ⌘ で一時解除。M27-1）。 */
  snapEnabled: boolean;
  /** スナップ対象（端・中心・グリッド・ガイド・他レイヤー。既定すべて ON。M27-1）。 */
  snapTargets: SnapTargets;
  /** 定規の表示単位（`px` / `percent`、既定 `'px'`。M27-1）。 */
  rulerUnit: RulerUnit;
  /** スナップ吸着しきい値（画面 CSS px、`2..=24`、既定 8。M27-1）。 */
  snapThresholdPx: number;
  /** 他レイヤーのスナップ基準矩形（`body`: 本体 / `visual`: 効果込み、既定 `'body'`。M27-1）。 */
  snapLayerBox: SnapLayerBox;
}

interface ToolState extends ToolSettings {
  setTool: (tool: EditorTool) => void;
  /** 画像の種別（ドット絵判定・`Indexed8`）に応じてブラシグループの既定を切り替える。 */
  applyDefaultBrushForImage: (pixelArt: boolean, format: string | null) => void;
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
  setWarpFilter: (filter: EditWarpFilterDto) => void;
  setWarpGridSize: (size: WarpGridSize) => void;
  setLiquifySubtool: (subtool: LiquifySubtool) => void;
  setLiquifyTwirlDir: (dir: LiquifyTwirlDir) => void;
  setLiquifySize: (size: number) => void;
  stepLiquifySize: (dir: -1 | 1) => void;
  setLiquifyStrength: (strength: number) => void;
  setLiquifyHardness: (hardness: number) => void;
  stepLiquifyHardness: (delta: number) => void;
  setLiquifySpacing: (spacing: number) => void;
  setLiquifyEdge: (edge: EditLiquifyEdgeDto) => void;
  setLiquifyFilter: (filter: 'lanczos3' | 'bilinear') => void;
  setEraserMode: (mode: EraserMode) => void;
  setSoftShape: (shape: BrushShape) => void;
  setSoftSize: (size: number) => void;
  stepSoftSize: (dir: -1 | 1) => void;
  setSoftHardness: (hardness: number) => void;
  stepSoftHardness: (delta: number) => void;
  setSoftSpacing: (spacing: number) => void;
  setSoftFlow: (flow: number) => void;
  setSoftOpacity: (opacity: number) => void;
  setSoftStabilizer: (px: number) => void;
  setSoftBlend: (blend: SoftBlendMode) => void;
  setGradientKind: (kind: GradientKind) => void;
  setGradientStops: (stops: readonly GradientStop[]) => void;
  setGradientOpacity: (opacity: number) => void;
  setGradientBlend: (blend: SoftBlendMode) => void;
  setGradientDither: (on: boolean) => void;
  setRetouchStrength: (strength: number) => void;
  setDodgeBurnRange: (range: ToneRange) => void;
  setDodgeBurnExposure: (exposure: number) => void;
  setSpongeMode: (mode: SpongeMode) => void;
  setSpongeFlow: (flow: number) => void;
  setCloneAligned: (aligned: boolean) => void;
  setCloneFlow: (flow: number) => void;
  setCloneBlend: (blend: SoftBlendMode) => void;
  setTextFont: (itemId: number | null, faceIndex?: number) => void;
  setTextSize: (size: number) => void;
  setTextAlign: (align: TextAlign) => void;
  setTextWritingMode: (mode: TextWritingMode) => void;
  setTextLayout: (layout: TextLayoutMode) => void;
  setTextLineHeight: (lineHeight: number) => void;
  setTextLetterSpacing: (letterSpacing: number) => void;
  setTextUnderline: (underline: boolean) => void;
  setTextStrikethrough: (strikethrough: boolean) => void;
  setTextColor: (color: [number, number, number, number]) => void;
  setTextStrokeWidth: (width: number) => void;
  setTextStrokeColor: (color: [number, number, number, number]) => void;
  setTextStrokeJoin: (join: VectorStrokeJoin) => void;
  setShapeFillKind: (kind: VectorFillKind) => void;
  setShapeFillColor: (color: [number, number, number, number]) => void;
  setShapeStrokeWidth: (width: number) => void;
  setShapeStrokeColor: (color: [number, number, number, number]) => void;
  setShapeStrokeAlign: (align: StrokeAlign) => void;
  setShapeStrokeCap: (cap: StrokeCap) => void;
  setShapeStrokeJoin: (join: VectorStrokeJoin) => void;
  setShapeStrokeMiterLimit: (limit: number) => void;
  setShapeStrokeDash: (dash: number[]) => void;
  setShapeStrokeDashOffset: (offset: number) => void;
  setShapeCornerRadius: (radius: number) => void;
  setShapePolygonSides: (sides: number) => void;
  setShapeStarPoints: (points: number) => void;
  setShapeStarInnerRatio: (ratio: number) => void;
  setShapeRotationDeg: (deg: number) => void;
  setShapeArrowHeadLength: (len: number) => void;
  setShapeArrowHeadWidth: (w: number) => void;
  setShapeArrowStartHead: (on: boolean) => void;
  setShapeArrowEndHead: (on: boolean) => void;
  setShapeFillRule: (rule: VectorFillRule) => void;
  setRulersVisible: (visible: boolean) => void;
  toggleRulersVisible: () => void;
  setGuidesVisible: (visible: boolean) => void;
  setGridVisible: (visible: boolean) => void;
  setGridSize: (size: number) => void;
  setSnapEnabled: (enabled: boolean) => void;
  setSnapTarget: (key: keyof SnapTargets, enabled: boolean) => void;
  setSnapTargets: (patch: Partial<SnapTargets>) => void;
  setRulerUnit: (unit: RulerUnit) => void;
  setSnapThresholdPx: (px: number) => void;
  setSnapLayerBox: (box: SnapLayerBox) => void;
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

export const DEFAULT_TOOL_GROUPS: ToolGroupMemory = {
  transform: 'move',
  cropPerspective: 'crop',
  brush: 'softBrush',
  paintFill: 'fill',
  retouch: 'spotHeal',
  vector: 'shapeRect',
};

export function defaultGradientStops(
  fg: readonly [number, number, number, number] = [0, 0, 0, 255],
): GradientStop[] {
  return [
    { pos: 0, color: [fg[0], fg[1], fg[2], 255] },
    { pos: 65_535, color: [fg[0], fg[1], fg[2], 0] },
  ];
}

export const DEFAULT_TOOLS: ToolSettings = {
  tool: 'softBrush',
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
  toolGroups: { ...DEFAULT_TOOL_GROUPS },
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
  warpFilter: 'lanczos3',
  warpGridSize: 3,
  liquifySubtool: 'push',
  liquifyTwirlDir: 'cw',
  liquifySize: 72,
  liquifyStrength: 60,
  liquifyHardness: 50,
  liquifySpacing: 15,
  liquifyEdge: 'clamp',
  liquifyFilter: 'lanczos3',
  eraserMode: 'soft',
  softShape: 'circle',
  softSize: 24,
  softHardness: 80,
  softSpacing: 15,
  softFlow: 100,
  softOpacity: 100,
  softStabilizer: 0,
  softBlend: 'normal',
  gradientKind: 'linear',
  gradientStops: defaultGradientStops(),
  gradientOpacity: 100,
  gradientBlend: 'normal',
  gradientDither: true,
  retouchStrength: 50,
  dodgeBurnRange: 'midtones',
  dodgeBurnExposure: 50,
  spongeMode: 'saturate',
  spongeFlow: 50,
  cloneAligned: true,
  cloneFlow: 100,
  cloneBlend: 'normal',
  lastShapeTool: 'shapeRect',
  textFontItemId: null,
  textFaceIndex: 0,
  textSize: DEFAULT_TEXT_PARAMS.fontSize,
  textAlign: DEFAULT_TEXT_PARAMS.align,
  textWritingMode: DEFAULT_TEXT_PARAMS.writingMode,
  textLayout: DEFAULT_TEXT_PARAMS.layout,
  textLineHeight: DEFAULT_TEXT_PARAMS.lineHeight,
  textLetterSpacing: DEFAULT_TEXT_PARAMS.letterSpacing,
  textUnderline: DEFAULT_TEXT_PARAMS.underline,
  textStrikethrough: DEFAULT_TEXT_PARAMS.strikethrough,
  textColor: [255, 255, 255, 255],
  textStrokeWidth: 0,
  textStrokeColor: [0, 0, 0, 255],
  textStrokeJoin: 'round',
  shapeFillKind: 'solid',
  shapeFillColor: [255, 255, 255, 255],
  shapeStrokeWidth: 2,
  shapeStrokeColor: [0, 0, 0, 255],
  shapeStrokeAlign: 'center',
  shapeStrokeCap: 'round',
  shapeStrokeJoin: 'round',
  shapeStrokeMiterLimit: 4,
  shapeStrokeDash: [],
  shapeStrokeDashOffset: 0,
  shapeCornerRadius: 16,
  shapePolygonSides: 6,
  shapeStarPoints: 5,
  shapeStarInnerRatio: 0.45,
  shapeRotationDeg: 0,
  shapeArrowHeadLength: 18,
  shapeArrowHeadWidth: 14,
  shapeArrowStartHead: false,
  shapeArrowEndHead: true,
  shapeFillRule: 'nonZero',
  rulersVisible: false,
  guidesVisible: true,
  gridVisible: false,
  gridSize: GRID_SIZE_DEFAULT,
  snapEnabled: true,
  snapTargets: { ...DEFAULT_SNAP_TARGETS },
  rulerUnit: 'px',
  snapThresholdPx: SNAP_THRESHOLD_DEFAULT,
  snapLayerBox: 'body',
};

function clampInt(v: number, lo: number, hi: number): number {
  return Math.min(hi, Math.max(lo, Math.round(Number.isFinite(v) ? v : lo)));
}

function byte(v: unknown): number {
  return typeof v === 'number' ? clampInt(v, 0, 255) : 0;
}

/** 色を確認して修正する（読めなければ null）。 */
export function normalizeColor(value: unknown): PaintColor | null {
  if (!value || typeof value !== 'object') return null;
  const v = value as { rgba?: unknown; index?: unknown };
  if (!Array.isArray(v.rgba) || v.rgba.length !== 4) return null;
  const [r, g, b, a] = v.rgba.map(byte) as [number, number, number, number];
  const index = typeof v.index === 'number' ? clampInt(v.index, 0, 255) : null;
  return { rgba: [r, g, b, a], index };
}

/** グラデーションのストップ列を検証・整列する（2〜32 個、`pos: 0..=65535` 非減少順）。 */
export function normalizeGradientStops(value: unknown): GradientStop[] {
  if (!Array.isArray(value)) return defaultGradientStops();
  const parsed: GradientStop[] = [];
  for (const raw of value) {
    if (!raw || typeof raw !== 'object') continue;
    const item = raw as { pos?: unknown; color?: unknown };
    if (typeof item.pos !== 'number' || !Number.isFinite(item.pos)) continue;
    if (!Array.isArray(item.color) || item.color.length !== 4) continue;
    const [r, g, b, a] = item.color.map(byte) as [number, number, number, number];
    parsed.push({ pos: clampInt(item.pos, 0, 65_535), color: [r, g, b, a] });
    if (parsed.length >= GRADIENT_MAX_STOPS) break;
  }
  if (parsed.length < GRADIENT_MIN_STOPS) return defaultGradientStops();
  return parsed.sort((a, b) => a.pos - b.pos);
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
      r.colorBrush === 'selectBrush' ||
      r.colorBrush === 'selectSubject' ||
      r.colorBrush === 'sam'
        ? r.colorBrush
        : d.colorBrush,
  };
}

function parseToolGroups(raw: unknown): ToolGroupMemory {
  const d = DEFAULT_TOOL_GROUPS;
  if (!raw || typeof raw !== 'object') return { ...d };
  const r = raw as Partial<Record<keyof ToolGroupMemory | 'healStamp', unknown>>;
  const retouchCandidate = (ALL_RETOUCH_TOOLS as readonly string[]).includes(r.retouch as string)
    ? (r.retouch as AnyRetouchTool)
    : (HEAL_STAMP_GROUP_TOOLS as readonly string[]).includes(r.healStamp as string)
      ? (r.healStamp as HealStampGroupTool)
      : d.retouch;
  return {
    transform: TRANSFORM_GROUP_TOOLS.includes(r.transform as TransformGroupTool)
      ? (r.transform as TransformGroupTool)
      : d.transform,
    cropPerspective: CROP_PERSPECTIVE_GROUP_TOOLS.includes(
      r.cropPerspective as CropPerspectiveGroupTool,
    )
      ? (r.cropPerspective as CropPerspectiveGroupTool)
      : d.cropPerspective,
    brush: BRUSH_GROUP_TOOLS.includes(r.brush as BrushGroupTool)
      ? (r.brush as BrushGroupTool)
      : d.brush,
    paintFill: PAINT_FILL_GROUP_TOOLS.includes(r.paintFill as PaintFillGroupTool)
      ? (r.paintFill as PaintFillGroupTool)
      : d.paintFill,
    retouch: retouchCandidate,
    vector: VECTOR_GROUP_TOOLS.includes(r.vector as VectorGroupTool)
      ? (r.vector as VectorGroupTool)
      : d.vector,
  };
}

/** 選択 3 組の記憶を `tool` に合わせて更新する。 */
function rememberSelectionGroupTool(
  groups: SelectionGroupMemory,
  tool: EditorTool,
): SelectionGroupMemory {
  if (tool === 'selectRect' || tool === 'selectEllipse') {
    return groups.shape === tool ? groups : { ...groups, shape: tool };
  }
  if (tool === 'selectLasso' || tool === 'selectPolygon') {
    return groups.path === tool ? groups : { ...groups, path: tool };
  }
  if (
    tool === 'selectWand' ||
    tool === 'selectColorRange' ||
    tool === 'selectBrush' ||
    tool === 'selectSubject' ||
    tool === 'sam'
  ) {
    return groups.colorBrush === tool ? groups : { ...groups, colorBrush: tool };
  }
  return groups;
}

/** 選択 3 組以外の左レール 6 組の記憶を `tool` に合わせて更新する。 */
function rememberToolGroup(groups: ToolGroupMemory, tool: EditorTool): ToolGroupMemory {
  if ((TRANSFORM_GROUP_TOOLS as readonly string[]).includes(tool)) {
    const tt = tool as TransformGroupTool;
    return groups.transform === tt ? groups : { ...groups, transform: tt };
  }
  if ((CROP_PERSPECTIVE_GROUP_TOOLS as readonly string[]).includes(tool)) {
    const ct = tool as CropPerspectiveGroupTool;
    return groups.cropPerspective === ct ? groups : { ...groups, cropPerspective: ct };
  }
  if (tool === 'softBrush' || tool === 'pen') {
    return groups.brush === tool ? groups : { ...groups, brush: tool };
  }
  if (tool === 'fill' || tool === 'gradient') {
    return groups.paintFill === tool ? groups : { ...groups, paintFill: tool };
  }
  if ((ALL_RETOUCH_TOOLS as readonly string[]).includes(tool)) {
    const rt = tool as AnyRetouchTool;
    return groups.retouch === rt ? groups : { ...groups, retouch: rt };
  }
  if ((VECTOR_GROUP_TOOLS as readonly string[]).includes(tool)) {
    const vt = tool as VectorGroupTool;
    return groups.vector === vt ? groups : { ...groups, vector: vt };
  }
  return groups;
}

function isSoftBlendMode(v: unknown): v is SoftBlendMode {
  return SOFT_BLEND_MODES.includes(v as SoftBlendMode);
}

function parseSnapTargets(raw: unknown): SnapTargets {
  const d = DEFAULT_SNAP_TARGETS;
  if (!raw || typeof raw !== 'object') return { ...d };
  const r = raw as Partial<Record<keyof SnapTargets, unknown>>;
  return {
    edges: typeof r.edges === 'boolean' ? r.edges : d.edges,
    center: typeof r.center === 'boolean' ? r.center : d.center,
    grid: typeof r.grid === 'boolean' ? r.grid : d.grid,
    guides: typeof r.guides === 'boolean' ? r.guides : d.guides,
    layers: typeof r.layers === 'boolean' ? r.layers : d.layers,
  };
}

/** 保存した設定を読む（項目ごとに確認し、だめなものは既定）。 */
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
    EDITOR_TOOLS.includes(r.tool as EditorTool) && !isModalConfirmTool(r.tool as EditorTool)
      ? (r.tool as EditorTool)
      : d.tool;
  const selectionGroups = rememberSelectionGroupTool(parseSelectionGroups(r.selectionGroups), tool);
  const toolGroups = rememberToolGroup(parseToolGroups(r.toolGroups), tool);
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
    toolGroups,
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
    warpFilter: WARP_FILTERS.includes(r.warpFilter as EditWarpFilterDto)
      ? (r.warpFilter as EditWarpFilterDto)
      : d.warpFilter,
    warpGridSize: WARP_GRID_SIZES.includes(r.warpGridSize as WarpGridSize)
      ? (r.warpGridSize as WarpGridSize)
      : d.warpGridSize,
    eraserMode: r.eraserMode === 'soft' || r.eraserMode === 'pixel' ? r.eraserMode : d.eraserMode,
    softShape: r.softShape === 'circle' || r.softShape === 'square' ? r.softShape : d.softShape,
    softSize:
      typeof r.softSize === 'number'
        ? clampInt(r.softSize, SOFT_BRUSH_MIN, SOFT_BRUSH_MAX)
        : d.softSize,
    softHardness:
      typeof r.softHardness === 'number'
        ? clampInt(r.softHardness, SOFT_HARDNESS_MIN, SOFT_HARDNESS_MAX)
        : d.softHardness,
    softSpacing:
      typeof r.softSpacing === 'number'
        ? clampInt(r.softSpacing, SOFT_SPACING_MIN, SOFT_SPACING_MAX)
        : d.softSpacing,
    softFlow:
      typeof r.softFlow === 'number'
        ? clampInt(r.softFlow, SOFT_FLOW_MIN, SOFT_FLOW_MAX)
        : d.softFlow,
    softOpacity:
      typeof r.softOpacity === 'number'
        ? clampInt(r.softOpacity, SOFT_OPACITY_MIN, SOFT_OPACITY_MAX)
        : d.softOpacity,
    softStabilizer:
      typeof r.softStabilizer === 'number'
        ? clampInt(r.softStabilizer, SOFT_STABILIZER_MIN, SOFT_STABILIZER_MAX)
        : d.softStabilizer,
    softBlend: isSoftBlendMode(r.softBlend) ? r.softBlend : d.softBlend,
    gradientKind: GRADIENT_KINDS.includes(r.gradientKind as GradientKind)
      ? (r.gradientKind as GradientKind)
      : d.gradientKind,
    gradientStops:
      r.gradientStops !== undefined ? normalizeGradientStops(r.gradientStops) : d.gradientStops,
    gradientOpacity:
      typeof r.gradientOpacity === 'number'
        ? clampInt(r.gradientOpacity, SOFT_OPACITY_MIN, SOFT_OPACITY_MAX)
        : d.gradientOpacity,
    gradientBlend: isSoftBlendMode(r.gradientBlend) ? r.gradientBlend : d.gradientBlend,
    gradientDither: typeof r.gradientDither === 'boolean' ? r.gradientDither : d.gradientDither,
    retouchStrength:
      typeof r.retouchStrength === 'number'
        ? clampInt(r.retouchStrength, 1, 100)
        : d.retouchStrength,
    dodgeBurnRange: TONE_RANGES.includes(r.dodgeBurnRange as ToneRange)
      ? (r.dodgeBurnRange as ToneRange)
      : d.dodgeBurnRange,
    dodgeBurnExposure:
      typeof r.dodgeBurnExposure === 'number'
        ? clampInt(r.dodgeBurnExposure, 1, 100)
        : d.dodgeBurnExposure,
    spongeMode: SPONGE_MODES.includes(r.spongeMode as SpongeMode)
      ? (r.spongeMode as SpongeMode)
      : d.spongeMode,
    spongeFlow: typeof r.spongeFlow === 'number' ? clampInt(r.spongeFlow, 1, 100) : d.spongeFlow,
    cloneAligned: typeof r.cloneAligned === 'boolean' ? r.cloneAligned : d.cloneAligned,
    cloneFlow: typeof r.cloneFlow === 'number' ? clampInt(r.cloneFlow, 1, 100) : d.cloneFlow,
    cloneBlend: isSoftBlendMode(r.cloneBlend) ? r.cloneBlend : d.cloneBlend,
    liquifySubtool: LIQUIFY_SUBTOOLS.includes(r.liquifySubtool as LiquifySubtool)
      ? (r.liquifySubtool as LiquifySubtool)
      : d.liquifySubtool,
    liquifyTwirlDir: LIQUIFY_TWIRL_DIRS.includes(r.liquifyTwirlDir as LiquifyTwirlDir)
      ? (r.liquifyTwirlDir as LiquifyTwirlDir)
      : d.liquifyTwirlDir,
    liquifySize:
      typeof r.liquifySize === 'number'
        ? clampInt(r.liquifySize, SOFT_BRUSH_MIN, SOFT_BRUSH_MAX)
        : d.liquifySize,
    liquifyStrength:
      typeof r.liquifyStrength === 'number'
        ? clampInt(r.liquifyStrength, 1, 100)
        : d.liquifyStrength,
    liquifyHardness:
      typeof r.liquifyHardness === 'number'
        ? clampInt(r.liquifyHardness, SOFT_HARDNESS_MIN, SOFT_HARDNESS_MAX)
        : d.liquifyHardness,
    liquifySpacing:
      typeof r.liquifySpacing === 'number'
        ? clampInt(r.liquifySpacing, SOFT_SPACING_MIN, SOFT_SPACING_MAX)
        : d.liquifySpacing,
    liquifyEdge: LIQUIFY_EDGES.includes(r.liquifyEdge as EditLiquifyEdgeDto)
      ? (r.liquifyEdge as EditLiquifyEdgeDto)
      : d.liquifyEdge,
    liquifyFilter: LIQUIFY_FILTERS.includes(r.liquifyFilter as 'lanczos3' | 'bilinear')
      ? (r.liquifyFilter as 'lanczos3' | 'bilinear')
      : d.liquifyFilter,
    lastShapeTool: isShapeTool(tool)
      ? tool
      : SHAPE_TOOLS.includes(r.lastShapeTool as ShapeTool)
        ? (r.lastShapeTool as ShapeTool)
        : d.lastShapeTool,
    // ライブラリ内アイテム ID と対の faceIndex はライブラリごとに違うため保存・復元しない（M25 段 5）
    textFontItemId: null,
    textFaceIndex: 0,
    textSize:
      typeof r.textSize === 'number'
        ? clampInt(r.textSize, TEXT_FONT_SIZE_MIN, TEXT_FONT_SIZE_MAX)
        : d.textSize,
    textAlign: TEXT_ALIGNS.includes(r.textAlign as TextAlign)
      ? (r.textAlign as TextAlign)
      : d.textAlign,
    textWritingMode: TEXT_WRITING_MODES.includes(r.textWritingMode as TextWritingMode)
      ? (r.textWritingMode as TextWritingMode)
      : d.textWritingMode,
    textLayout: TEXT_LAYOUT_MODES.includes(r.textLayout as TextLayoutMode)
      ? (r.textLayout as TextLayoutMode)
      : d.textLayout,
    textLineHeight:
      typeof r.textLineHeight === 'number' && Number.isFinite(r.textLineHeight)
        ? Math.min(TEXT_LINE_HEIGHT_MAX, Math.max(TEXT_LINE_HEIGHT_MIN, r.textLineHeight))
        : d.textLineHeight,
    textLetterSpacing:
      typeof r.textLetterSpacing === 'number' && Number.isFinite(r.textLetterSpacing)
        ? Math.min(TEXT_LETTER_SPACING_MAX, Math.max(TEXT_LETTER_SPACING_MIN, r.textLetterSpacing))
        : d.textLetterSpacing,
    textUnderline: typeof r.textUnderline === 'boolean' ? r.textUnderline : d.textUnderline,
    textStrikethrough:
      typeof r.textStrikethrough === 'boolean' ? r.textStrikethrough : d.textStrikethrough,
    textColor:
      Array.isArray(r.textColor) && r.textColor.length === 4
        ? (r.textColor.map(byte) as [number, number, number, number])
        : [...d.textColor],
    textStrokeWidth:
      typeof r.textStrokeWidth === 'number' && Number.isFinite(r.textStrokeWidth)
        ? Math.min(TEXT_STROKE_WIDTH_MAX, Math.max(TEXT_STROKE_WIDTH_MIN, r.textStrokeWidth))
        : d.textStrokeWidth,
    textStrokeColor:
      Array.isArray(r.textStrokeColor) && r.textStrokeColor.length === 4
        ? (r.textStrokeColor.map(byte) as [number, number, number, number])
        : [...d.textStrokeColor],
    textStrokeJoin: VECTOR_STROKE_JOINS.includes(r.textStrokeJoin as VectorStrokeJoin)
      ? (r.textStrokeJoin as VectorStrokeJoin)
      : d.textStrokeJoin,
    shapeFillKind: VECTOR_FILL_KINDS.includes(r.shapeFillKind as VectorFillKind)
      ? (r.shapeFillKind as VectorFillKind)
      : d.shapeFillKind,
    shapeFillColor:
      Array.isArray(r.shapeFillColor) && r.shapeFillColor.length === 4
        ? (r.shapeFillColor.map(byte) as [number, number, number, number])
        : [...d.shapeFillColor],
    shapeStrokeWidth:
      typeof r.shapeStrokeWidth === 'number' && Number.isFinite(r.shapeStrokeWidth)
        ? Math.min(SHAPE_STROKE_WIDTH_MAX, Math.max(SHAPE_STROKE_WIDTH_MIN, r.shapeStrokeWidth))
        : d.shapeStrokeWidth,
    shapeStrokeColor:
      Array.isArray(r.shapeStrokeColor) && r.shapeStrokeColor.length === 4
        ? (r.shapeStrokeColor.map(byte) as [number, number, number, number])
        : [...d.shapeStrokeColor],
    shapeStrokeAlign: STROKE_ALIGNS.includes(r.shapeStrokeAlign as StrokeAlign)
      ? (r.shapeStrokeAlign as StrokeAlign)
      : d.shapeStrokeAlign,
    shapeStrokeCap: STROKE_CAPS.includes(r.shapeStrokeCap as StrokeCap)
      ? (r.shapeStrokeCap as StrokeCap)
      : d.shapeStrokeCap,
    shapeStrokeJoin: VECTOR_STROKE_JOINS.includes(r.shapeStrokeJoin as VectorStrokeJoin)
      ? (r.shapeStrokeJoin as VectorStrokeJoin)
      : d.shapeStrokeJoin,
    shapeStrokeMiterLimit:
      typeof r.shapeStrokeMiterLimit === 'number' && Number.isFinite(r.shapeStrokeMiterLimit)
        ? Math.min(SHAPE_MITER_LIMIT_MAX, Math.max(SHAPE_MITER_LIMIT_MIN, r.shapeStrokeMiterLimit))
        : d.shapeStrokeMiterLimit,
    shapeStrokeDash:
      r.shapeStrokeDash !== undefined
        ? normalizeDashArray(r.shapeStrokeDash)
        : [...d.shapeStrokeDash],
    shapeStrokeDashOffset:
      typeof r.shapeStrokeDashOffset === 'number' && Number.isFinite(r.shapeStrokeDashOffset)
        ? Math.min(SHAPE_DASH_OFFSET_MAX, Math.max(-SHAPE_DASH_OFFSET_MAX, r.shapeStrokeDashOffset))
        : d.shapeStrokeDashOffset,
    shapeCornerRadius:
      typeof r.shapeCornerRadius === 'number' && Number.isFinite(r.shapeCornerRadius)
        ? Math.min(SHAPE_COORD_MAX, Math.max(0, r.shapeCornerRadius))
        : d.shapeCornerRadius,
    shapePolygonSides:
      typeof r.shapePolygonSides === 'number'
        ? clampInt(r.shapePolygonSides, SHAPE_POLY_SIDES_MIN, SHAPE_POLY_SIDES_MAX)
        : d.shapePolygonSides,
    shapeStarPoints:
      typeof r.shapeStarPoints === 'number'
        ? clampInt(r.shapeStarPoints, SHAPE_POLY_SIDES_MIN, SHAPE_POLY_SIDES_MAX)
        : d.shapeStarPoints,
    shapeStarInnerRatio:
      typeof r.shapeStarInnerRatio === 'number' && Number.isFinite(r.shapeStarInnerRatio)
        ? Math.min(SHAPE_STAR_RATIO_MAX, Math.max(SHAPE_STAR_RATIO_MIN, r.shapeStarInnerRatio))
        : d.shapeStarInnerRatio,
    shapeRotationDeg:
      typeof r.shapeRotationDeg === 'number' && Number.isFinite(r.shapeRotationDeg)
        ? Math.min(SHAPE_ROTATION_DEG_MAX, Math.max(-SHAPE_ROTATION_DEG_MAX, r.shapeRotationDeg))
        : d.shapeRotationDeg,
    shapeArrowHeadLength:
      typeof r.shapeArrowHeadLength === 'number' && Number.isFinite(r.shapeArrowHeadLength)
        ? Math.min(SHAPE_ARROW_HEAD_MAX, Math.max(SHAPE_ARROW_HEAD_MIN, r.shapeArrowHeadLength))
        : d.shapeArrowHeadLength,
    shapeArrowHeadWidth:
      typeof r.shapeArrowHeadWidth === 'number' && Number.isFinite(r.shapeArrowHeadWidth)
        ? Math.min(SHAPE_ARROW_HEAD_MAX, Math.max(SHAPE_ARROW_HEAD_MIN, r.shapeArrowHeadWidth))
        : d.shapeArrowHeadWidth,
    shapeArrowStartHead:
      typeof r.shapeArrowStartHead === 'boolean' ? r.shapeArrowStartHead : d.shapeArrowStartHead,
    shapeArrowEndHead:
      typeof r.shapeArrowEndHead === 'boolean' ? r.shapeArrowEndHead : d.shapeArrowEndHead,
    shapeFillRule: VECTOR_FILL_RULES.includes(r.shapeFillRule as VectorFillRule)
      ? (r.shapeFillRule as VectorFillRule)
      : d.shapeFillRule,
    rulersVisible: typeof r.rulersVisible === 'boolean' ? r.rulersVisible : d.rulersVisible,
    guidesVisible: typeof r.guidesVisible === 'boolean' ? r.guidesVisible : d.guidesVisible,
    gridVisible: typeof r.gridVisible === 'boolean' ? r.gridVisible : d.gridVisible,
    gridSize:
      typeof r.gridSize === 'number'
        ? clampInt(r.gridSize, GRID_SIZE_MIN, GRID_SIZE_MAX)
        : d.gridSize,
    snapEnabled: typeof r.snapEnabled === 'boolean' ? r.snapEnabled : d.snapEnabled,
    snapTargets: parseSnapTargets(r.snapTargets),
    rulerUnit: RULER_UNITS.includes(r.rulerUnit as RulerUnit)
      ? (r.rulerUnit as RulerUnit)
      : d.rulerUnit,
    snapThresholdPx:
      typeof r.snapThresholdPx === 'number'
        ? clampInt(r.snapThresholdPx, SNAP_THRESHOLD_MIN, SNAP_THRESHOLD_MAX)
        : d.snapThresholdPx,
    snapLayerBox: SNAP_LAYER_BOXES.includes(r.snapLayerBox as SnapLayerBox)
      ? (r.snapLayerBox as SnapLayerBox)
      : d.snapLayerBox,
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
      toolGroups: { ...s.toolGroups },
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
      warpFilter: s.warpFilter,
      warpGridSize: s.warpGridSize,
      liquifySubtool: s.liquifySubtool,
      liquifyTwirlDir: s.liquifyTwirlDir,
      liquifySize: s.liquifySize,
      liquifyStrength: s.liquifyStrength,
      liquifyHardness: s.liquifyHardness,
      liquifySpacing: s.liquifySpacing,
      liquifyEdge: s.liquifyEdge,
      liquifyFilter: s.liquifyFilter,
      eraserMode: s.eraserMode,
      softShape: s.softShape,
      softSize: s.softSize,
      softHardness: s.softHardness,
      softSpacing: s.softSpacing,
      softFlow: s.softFlow,
      softOpacity: s.softOpacity,
      softStabilizer: s.softStabilizer,
      softBlend: s.softBlend,
      gradientKind: s.gradientKind,
      gradientStops: s.gradientStops.map((st) => ({
        pos: st.pos,
        color: [st.color[0], st.color[1], st.color[2], st.color[3]],
      })),
      gradientOpacity: s.gradientOpacity,
      gradientBlend: s.gradientBlend,
      gradientDither: s.gradientDither,
      retouchStrength: s.retouchStrength,
      dodgeBurnRange: s.dodgeBurnRange,
      dodgeBurnExposure: s.dodgeBurnExposure,
      spongeMode: s.spongeMode,
      spongeFlow: s.spongeFlow,
      cloneAligned: s.cloneAligned,
      cloneFlow: s.cloneFlow,
      cloneBlend: s.cloneBlend,
      lastShapeTool: s.lastShapeTool,
      // ライブラリ内アイテム ID と対の faceIndex はライブラリごとに違うので保存しない
      textFontItemId: null,
      textFaceIndex: 0,
      textSize: s.textSize,
      textAlign: s.textAlign,
      textWritingMode: s.textWritingMode,
      textLayout: s.textLayout,
      textLineHeight: s.textLineHeight,
      textLetterSpacing: s.textLetterSpacing,
      textUnderline: s.textUnderline,
      textStrikethrough: s.textStrikethrough,
      textColor: [...s.textColor],
      textStrokeWidth: s.textStrokeWidth,
      textStrokeColor: [...s.textStrokeColor],
      textStrokeJoin: s.textStrokeJoin,
      shapeFillKind: s.shapeFillKind,
      shapeFillColor: [...s.shapeFillColor],
      shapeStrokeWidth: s.shapeStrokeWidth,
      shapeStrokeColor: [...s.shapeStrokeColor],
      shapeStrokeAlign: s.shapeStrokeAlign,
      shapeStrokeCap: s.shapeStrokeCap,
      shapeStrokeJoin: s.shapeStrokeJoin,
      shapeStrokeMiterLimit: s.shapeStrokeMiterLimit,
      shapeStrokeDash: [...s.shapeStrokeDash],
      shapeStrokeDashOffset: s.shapeStrokeDashOffset,
      shapeCornerRadius: s.shapeCornerRadius,
      shapePolygonSides: s.shapePolygonSides,
      shapeStarPoints: s.shapeStarPoints,
      shapeStarInnerRatio: s.shapeStarInnerRatio,
      shapeRotationDeg: s.shapeRotationDeg,
      shapeArrowHeadLength: s.shapeArrowHeadLength,
      shapeArrowHeadWidth: s.shapeArrowHeadWidth,
      shapeArrowStartHead: s.shapeArrowStartHead,
      shapeArrowEndHead: s.shapeArrowEndHead,
      shapeFillRule: s.shapeFillRule,
      rulersVisible: s.rulersVisible,
      guidesVisible: s.guidesVisible,
      gridVisible: s.gridVisible,
      gridSize: s.gridSize,
      snapEnabled: s.snapEnabled,
      snapTargets: { ...s.snapTargets },
      rulerUnit: s.rulerUnit,
      snapThresholdPx: s.snapThresholdPx,
      snapLayerBox: s.snapLayerBox,
    };
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(out));
  } catch {
    // 書けなければ（プライベートな窓など）このセッションの間だけ保持する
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
        selectionGroups: rememberSelectionGroupTool(get().selectionGroups, tool),
        toolGroups: rememberToolGroup(get().toolGroups, tool),
        ...(isShapeTool(tool) ? { lastShapeTool: tool } : {}),
      }),
    applyDefaultBrushForImage: (pixelArt, format) => {
      const indexed = format === 'indexed8';
      const defaultBrush: BrushGroupTool = pixelArt || indexed ? 'pen' : 'softBrush';
      const cur = get();
      const nextToolGroups: ToolGroupMemory = {
        ...cur.toolGroups,
        brush: defaultBrush,
        ...(indexed && cur.toolGroups.paintFill === 'gradient' ? { paintFill: 'fill' } : {}),
      };
      let nextTool = cur.tool;
      if (indexed && isIndexed8UnsupportedTool(cur.tool)) {
        nextTool = 'pen';
      } else if (cur.tool === 'softBrush' || cur.tool === 'pen') {
        nextTool = defaultBrush;
      }
      update({ tool: nextTool, toolGroups: nextToolGroups });
    },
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
    setWarpFilter: (warpFilter) => update({ warpFilter }),
    setWarpGridSize: (warpGridSize) => update({ warpGridSize }),
    setLiquifySubtool: (liquifySubtool) => update({ liquifySubtool }),
    setLiquifyTwirlDir: (liquifyTwirlDir) => update({ liquifyTwirlDir }),
    setLiquifySize: (liquifySize) =>
      update({ liquifySize: clampInt(liquifySize, SOFT_BRUSH_MIN, SOFT_BRUSH_MAX) }),
    stepLiquifySize: (dir) => update({ liquifySize: adaptiveBrushStep(get().liquifySize, dir) }),
    setLiquifyStrength: (liquifyStrength) =>
      update({ liquifyStrength: clampInt(liquifyStrength, 1, 100) }),
    setLiquifyHardness: (liquifyHardness) =>
      update({
        liquifyHardness: clampInt(liquifyHardness, SOFT_HARDNESS_MIN, SOFT_HARDNESS_MAX),
      }),
    stepLiquifyHardness: (delta) =>
      update({
        liquifyHardness: clampInt(
          get().liquifyHardness + delta,
          SOFT_HARDNESS_MIN,
          SOFT_HARDNESS_MAX,
        ),
      }),
    setLiquifySpacing: (liquifySpacing) =>
      update({ liquifySpacing: clampInt(liquifySpacing, SOFT_SPACING_MIN, SOFT_SPACING_MAX) }),
    setLiquifyEdge: (liquifyEdge) => update({ liquifyEdge }),
    setLiquifyFilter: (liquifyFilter) => update({ liquifyFilter }),
    setEraserMode: (eraserMode) => update({ eraserMode }),
    setSoftShape: (softShape) => update({ softShape }),
    setSoftSize: (softSize) =>
      update({ softSize: clampInt(softSize, SOFT_BRUSH_MIN, SOFT_BRUSH_MAX) }),
    stepSoftSize: (dir) => update({ softSize: adaptiveBrushStep(get().softSize, dir) }),
    setSoftHardness: (softHardness) =>
      update({ softHardness: clampInt(softHardness, SOFT_HARDNESS_MIN, SOFT_HARDNESS_MAX) }),
    stepSoftHardness: (delta) =>
      update({
        softHardness: clampInt(get().softHardness + delta, SOFT_HARDNESS_MIN, SOFT_HARDNESS_MAX),
      }),
    setSoftSpacing: (softSpacing) =>
      update({ softSpacing: clampInt(softSpacing, SOFT_SPACING_MIN, SOFT_SPACING_MAX) }),
    setSoftFlow: (softFlow) =>
      update({ softFlow: clampInt(softFlow, SOFT_FLOW_MIN, SOFT_FLOW_MAX) }),
    setSoftOpacity: (softOpacity) =>
      update({ softOpacity: clampInt(softOpacity, SOFT_OPACITY_MIN, SOFT_OPACITY_MAX) }),
    setSoftStabilizer: (softStabilizer) =>
      update({
        softStabilizer: clampInt(softStabilizer, SOFT_STABILIZER_MIN, SOFT_STABILIZER_MAX),
      }),
    setSoftBlend: (softBlend) => update({ softBlend }),
    setGradientKind: (gradientKind) => update({ gradientKind }),
    setGradientStops: (stops) => update({ gradientStops: normalizeGradientStops(stops) }),
    setGradientOpacity: (gradientOpacity) =>
      update({ gradientOpacity: clampInt(gradientOpacity, SOFT_OPACITY_MIN, SOFT_OPACITY_MAX) }),
    setGradientBlend: (gradientBlend) => update({ gradientBlend }),
    setGradientDither: (gradientDither) => update({ gradientDither }),
    setRetouchStrength: (retouchStrength) =>
      update({ retouchStrength: clampInt(retouchStrength, 1, 100) }),
    setDodgeBurnRange: (dodgeBurnRange) => update({ dodgeBurnRange }),
    setDodgeBurnExposure: (dodgeBurnExposure) =>
      update({ dodgeBurnExposure: clampInt(dodgeBurnExposure, 1, 100) }),
    setSpongeMode: (spongeMode) => update({ spongeMode }),
    setSpongeFlow: (spongeFlow) => update({ spongeFlow: clampInt(spongeFlow, 1, 100) }),
    setCloneAligned: (cloneAligned) => update({ cloneAligned }),
    setCloneFlow: (cloneFlow) => update({ cloneFlow: clampInt(cloneFlow, 1, 100) }),
    setCloneBlend: (cloneBlend) => update({ cloneBlend }),
    setTextFont: (textFontItemId, faceIndex) =>
      update({
        textFontItemId,
        ...(faceIndex !== undefined
          ? { textFaceIndex: clampInt(faceIndex, 0, TEXT_FACE_INDEX_MAX) }
          : {}),
      }),
    setTextSize: (textSize) =>
      update({
        textSize: Number.isFinite(textSize)
          ? Math.min(TEXT_FONT_SIZE_MAX, Math.max(TEXT_FONT_SIZE_MIN, Math.round(textSize)))
          : DEFAULT_TEXT_PARAMS.fontSize,
      }),
    setTextAlign: (textAlign) => update({ textAlign }),
    setTextWritingMode: (textWritingMode) => update({ textWritingMode }),
    setTextLayout: (textLayout) => update({ textLayout }),
    setTextLineHeight: (textLineHeight) =>
      update({
        textLineHeight: Number.isFinite(textLineHeight)
          ? Math.min(TEXT_LINE_HEIGHT_MAX, Math.max(TEXT_LINE_HEIGHT_MIN, textLineHeight))
          : DEFAULT_TEXT_PARAMS.lineHeight,
      }),
    setTextLetterSpacing: (textLetterSpacing) =>
      update({
        textLetterSpacing: Number.isFinite(textLetterSpacing)
          ? Math.min(TEXT_LETTER_SPACING_MAX, Math.max(TEXT_LETTER_SPACING_MIN, textLetterSpacing))
          : 0,
      }),
    setTextUnderline: (textUnderline) => update({ textUnderline }),
    setTextStrikethrough: (textStrikethrough) => update({ textStrikethrough }),
    setTextColor: (textColor) => update({ textColor: [...textColor] }),
    setTextStrokeWidth: (textStrokeWidth) =>
      update({
        textStrokeWidth: Number.isFinite(textStrokeWidth)
          ? Math.min(TEXT_STROKE_WIDTH_MAX, Math.max(TEXT_STROKE_WIDTH_MIN, textStrokeWidth))
          : 0,
      }),
    setTextStrokeColor: (textStrokeColor) => update({ textStrokeColor: [...textStrokeColor] }),
    setTextStrokeJoin: (textStrokeJoin) => update({ textStrokeJoin }),
    setShapeFillKind: (shapeFillKind) => update({ shapeFillKind }),
    setShapeFillColor: (shapeFillColor) => update({ shapeFillColor: [...shapeFillColor] }),
    setShapeStrokeWidth: (shapeStrokeWidth) =>
      update({
        shapeStrokeWidth: Number.isFinite(shapeStrokeWidth)
          ? Math.min(SHAPE_STROKE_WIDTH_MAX, Math.max(SHAPE_STROKE_WIDTH_MIN, shapeStrokeWidth))
          : 0,
      }),
    setShapeStrokeColor: (shapeStrokeColor) => update({ shapeStrokeColor: [...shapeStrokeColor] }),
    setShapeStrokeAlign: (shapeStrokeAlign) => update({ shapeStrokeAlign }),
    setShapeStrokeCap: (shapeStrokeCap) => update({ shapeStrokeCap }),
    setShapeStrokeJoin: (shapeStrokeJoin) => update({ shapeStrokeJoin }),
    setShapeStrokeMiterLimit: (shapeStrokeMiterLimit) =>
      update({
        shapeStrokeMiterLimit: Number.isFinite(shapeStrokeMiterLimit)
          ? Math.min(SHAPE_MITER_LIMIT_MAX, Math.max(SHAPE_MITER_LIMIT_MIN, shapeStrokeMiterLimit))
          : 4,
      }),
    setShapeStrokeDash: (dash) => update({ shapeStrokeDash: normalizeDashArray(dash) }),
    setShapeStrokeDashOffset: (shapeStrokeDashOffset) =>
      update({
        shapeStrokeDashOffset: Number.isFinite(shapeStrokeDashOffset)
          ? Math.min(SHAPE_DASH_OFFSET_MAX, Math.max(-SHAPE_DASH_OFFSET_MAX, shapeStrokeDashOffset))
          : 0,
      }),
    setShapeCornerRadius: (shapeCornerRadius) =>
      update({
        shapeCornerRadius: Number.isFinite(shapeCornerRadius)
          ? Math.min(SHAPE_COORD_MAX, Math.max(0, shapeCornerRadius))
          : 16,
      }),
    setShapePolygonSides: (shapePolygonSides) =>
      update({
        shapePolygonSides: clampInt(shapePolygonSides, SHAPE_POLY_SIDES_MIN, SHAPE_POLY_SIDES_MAX),
      }),
    setShapeStarPoints: (shapeStarPoints) =>
      update({
        shapeStarPoints: clampInt(shapeStarPoints, SHAPE_POLY_SIDES_MIN, SHAPE_POLY_SIDES_MAX),
      }),
    setShapeStarInnerRatio: (shapeStarInnerRatio) =>
      update({
        shapeStarInnerRatio: Number.isFinite(shapeStarInnerRatio)
          ? Math.min(SHAPE_STAR_RATIO_MAX, Math.max(SHAPE_STAR_RATIO_MIN, shapeStarInnerRatio))
          : 0.45,
      }),
    setShapeRotationDeg: (shapeRotationDeg) =>
      update({
        shapeRotationDeg: Number.isFinite(shapeRotationDeg)
          ? Math.min(SHAPE_ROTATION_DEG_MAX, Math.max(-SHAPE_ROTATION_DEG_MAX, shapeRotationDeg))
          : 0,
      }),
    setShapeArrowHeadLength: (shapeArrowHeadLength) =>
      update({
        shapeArrowHeadLength: Number.isFinite(shapeArrowHeadLength)
          ? Math.min(SHAPE_ARROW_HEAD_MAX, Math.max(SHAPE_ARROW_HEAD_MIN, shapeArrowHeadLength))
          : 18,
      }),
    setShapeArrowHeadWidth: (shapeArrowHeadWidth) =>
      update({
        shapeArrowHeadWidth: Number.isFinite(shapeArrowHeadWidth)
          ? Math.min(SHAPE_ARROW_HEAD_MAX, Math.max(SHAPE_ARROW_HEAD_MIN, shapeArrowHeadWidth))
          : 14,
      }),
    setShapeArrowStartHead: (shapeArrowStartHead) => update({ shapeArrowStartHead }),
    setShapeArrowEndHead: (shapeArrowEndHead) => update({ shapeArrowEndHead }),
    setShapeFillRule: (shapeFillRule) => update({ shapeFillRule }),
    setRulersVisible: (rulersVisible) => update({ rulersVisible }),
    toggleRulersVisible: () => update({ rulersVisible: !get().rulersVisible }),
    setGuidesVisible: (guidesVisible) => update({ guidesVisible }),
    setGridVisible: (gridVisible) => update({ gridVisible }),
    setGridSize: (gridSize) =>
      update({ gridSize: clampInt(gridSize, GRID_SIZE_MIN, GRID_SIZE_MAX) }),
    setSnapEnabled: (snapEnabled) => update({ snapEnabled }),
    setSnapTarget: (key, enabled) =>
      update({ snapTargets: { ...get().snapTargets, [key]: enabled } }),
    setSnapTargets: (patch) => update({ snapTargets: { ...get().snapTargets, ...patch } }),
    setRulerUnit: (rulerUnit) => update({ rulerUnit }),
    setSnapThresholdPx: (px) =>
      update({ snapThresholdPx: clampInt(px, SNAP_THRESHOLD_MIN, SNAP_THRESHOLD_MAX) }),
    setSnapLayerBox: (snapLayerBox) => update({ snapLayerBox }),
    rememberColor: (color) => update({ recent: pushRecent(get().recent, color) }),
    forgetPaletteIndexes: () => {
      const { color, recent } = get();
      if (color.index === null && recent.every((c) => c.index === null)) return;
      update({ color: withoutIndex(color), recent: recentWithoutIndex(recent) });
    },
  };
});
onLibraryReset(() => useToolStore.getState().setTextFont(null, 0));
registerImageRulersProvider({
  getRulersVisible: () => useToolStore.getState().rulersVisible,
  subscribeRulersVisible: (cb) =>
    useToolStore.subscribe((n, b) => (n.rulersVisible !== b.rulersVisible ? cb() : undefined)),
});
