/**
 * 画像エディタの表示と道具の状態・操作（M12 の段 5。M13 の段 6a で核の `editorStore.ts` から分けた。docs/editing.md
 * §12.8・§12.12、design.md §3.1「画像エディタ」）。
 *
 * - 核の `EditorAdapter` を画像で作る（`IMAGE_ADAPTER`）。キャンバス（タイル・ズーム・パン・仮の筆）は React の外の
 *   `CanvasController`。開くたびに作り、閉じたら捨てる（ImageBitmap は close）。
 * - 画面に出すもの（表示の段と大きさ・フレーム・倍率・ポインタ・押している間だけの道具・切り抜きの枠）は Zustand
 *   （`useImageStore`）。文書・状態・保存は核のストア。
 * - 結果 1 つ分の変更はためて、`settle` で 1 回で当てる（切り抜きの判断は結果の前の状態で行う。分ける前と同じ）。
 * - 切り抜きの枠（C）：その操作の入力を表示して（操作を仮に無効にする preview）枠を重ね、↵ で確定する。後ろに有効な
 *   幾何の操作（大きさ・向き・並びを変える）があれば、仮に無効にしても入力にならないので、枠は出さずに引数パネルで直す。
 * - 描画の道具：筆は描いている間フロントで仮に重ね、離したら `paint{actions:[筆]}`（描く先は Rust が決める）。
 *   塗りつぶしは仮描きせずに送る。スポイトはクリックのときだけ `edit_sample`。
 */

import { create } from 'zustand';

import { ja } from '../../../i18n/ja';
import { getAsset } from '../../../ipc/asset';
import {
  cancelMlEdit,
  compareViewEdit,
  type EditChainTargetDto,
  type EditColorSpaceDto,
  type EditFixedRectDto,
  type EditFrameDto,
  type EditHistogramDto,
  type EditImageNodeInfoDto,
  type EditImageView,
  type EditImageViewport,
  type EditLayerInterpolationDto,
  type EditLayerMaskInitDto,
  type EditLayerModeDto,
  type EditLayerSummaryDto,
  type EditLayerTreeDto,
  type EditLiquifyEdgeDto,
  type EditMaskViewDto,
  type EditMlGeneratorDto,
  type EditMlRemoveBgTargetDto,
  type EditOutsideFillDto,
  type EditPaintTargetDto,
  type EditPerspectiveModeDto,
  type EditPointDto,
  type EditRotateCanvasDto,
  type EditSelectionCombineDto,
  type EditSelectionDto,
  type EditSelectionOpDto,
  type EditSourceDto,
  type EditStepDto,
  type EditTransformCanvasDto,
  type EditUnmanagedColorProfileDto,
  type EditWarpFilterDto,
  histogramEdit,
  maskViewEdit,
  mlRegenerateMaskEdit,
  mlRemoveBackgroundEdit,
  mlSelectEdit,
  sampleEdit,
  selectionOpEdit,
} from '../../../ipc/edit';
import type { LibraryFontDto } from '../../../ipc/fonts';
import type { ItemSummaryDto } from '../../../ipc/items';
import { isIpcError } from '../../../ipc/result';
import { formatCount } from '../../../lib/format';
import { type Brush, type GradientKind, packPoints, type Point } from '../../../lib/paint';
import { notify } from '../../../stores/noticeStore';
import {
  findUnitForNode,
  hasDownstreamGeometry,
  parseBackboneUnits,
  unitDisplayName,
} from '../backboneUnits';
import {
  applyWhiteBalancePick,
  type EditorAdapter,
  type EditorAdapterContext,
  type EditorAdapterFactory,
  type EditorDoc,
  useEditorStore,
  whenEditorSettled,
} from '../editorStore';
import { defaultParams, opName, opSpec, paramsOf } from '../opsCatalog';
import { addSteps, commitStep } from '../paramSend';
import type { QueuedStep } from '../requestQueue';
import { CanvasController, type ControllerInfo } from './canvasController';
import { type Bounds, clampCrop, isFullCrop, nudgeCrop, readRect, sameRect } from './crop';
import { drawScene } from './drawScene';
import { type LayerEffectsParams, serializeLayerEffectsParams } from './effectsParams';
import {
  canvasToQuad,
  clampPerspectiveQuadTransition,
  clampQuadTransition,
  decomposeCanvasQuad,
  isIdentityQuad,
  isIdentityWarp,
  isValidPerspectiveQuad,
  projectBoxCornersToRef,
  type Quad,
  quadCenter,
  quadToCanvas,
  resampleWarpGrid,
  rotateCanvasQuad,
  sameQuad,
  scaleCanvasQuadInBasis,
  shearCanvasQuadX,
  shearCanvasQuadY,
  TRANSFORM_COORD_MAX,
  TRANSFORM_COORD_MIN,
  transformOutputBoundsExact,
  translateCanvasQuad,
  uniformWarpGrid,
  UNIT_QUAD,
  type Vec2,
  verticalSkewTanOf,
  warpGridFromQuad,
  warpOutputBoundsExact,
  warpPresetGrid,
  type WarpPresetId,
} from './freeTransformMath';
import {
  ancestorIsolatedGroupInfo,
  bodyLocalToBlendOffset,
  findLayer,
  hasDownstreamGeometryForBackground,
  hasDownstreamGeometryForLayer,
  hasVectorCanvasTransform,
  isEffectivelyLocked,
  isEffectivelyVisible,
  isLayerDocument,
  LAYER_DIM_MAX,
  LAYER_DIM_MIN,
  LAYER_OFFSET_MAX,
  LAYER_OFFSET_MIN,
  layerBodyDims,
  layerBodyOffset,
  pixelLayerPaintBounds,
  resolveLayerTransformTarget,
  resolvePaintTarget,
  resolveSelectedLayerId,
} from './layerTransform';
import {
  buildVisibleLayerRows,
  canFlattenLayers,
  canGroupLayers,
  canMergeDown,
  canMergeLayers,
  canMoveLayer,
  canRemoveLayer,
  canToggleClip,
  canUngroupLayer,
  chainItemsOf,
  insertTargetAboveLayer,
} from './layerTree';
import { LiquifyStreamBuilder, resolveLiquifyEngineTool } from './liquifyStream';
import {
  type HealStrokeSpec,
  RetouchStreamBuilder,
  type RetouchStreamSpec,
  type StreamingRetouchTool,
} from './retouchStream';
import {
  fillAction,
  type GradientSpec,
  type PendingStroke,
  type SoftStrokeSpec,
  snapGradientEnd,
  type StrokeSpec,
} from './stroke';
import {
  type BrushGroupTool,
  type EditorTool,
  groupOfSelectionTool,
  isIndexed8UnsupportedTool,
  isMultiFrameUnsupportedTool,
  isRetouchTool,
  isSelectionTool,
  isShapeTool,
  isVectorTool,
  nextShapeTool,
  nextToolInGroup,
  RETOUCH_TEXTURE_TOOLS,
  RETOUCH_TONE_TOOLS,
  type SelectBrushMode,
  type SelectionToolGroup,
  type ShapeTool,
  useToolStore,
  type WarpGridSize,
} from './toolStore';
import { ensureLibraryFonts, findLibraryFontByHash, useFontCatalogStore } from './fontCatalog';
import {
  cloneShapeRenderParams,
  parseShapeRenderParams,
  serializeShapeRenderParams,
  shapeCanvasAnchor,
  type ShapeKindParam,
  type ShapeRenderParams,
  type VectorPathParam,
} from './shapeParams';
import {
  cloneTextRenderParams,
  DEFAULT_TEXT_BOX_EXTENT,
  defaultVectorGradientStops,
  parseTextRenderParams,
  sameTextRenderParams,
  serializeTextRenderParams,
  TEXT_BOX_EXTENT_MAX,
  TEXT_BOX_EXTENT_MIN,
  type TextRenderParams,
  type VectorFillParams,
} from './textParams';
import { fitZoom, formatCanBeTransparent, type Rect } from './viewMath';

const t = ja.editor;

/** 自由変形・ワープの確定モード種別（M24 段 5）。 */
export type FreeTransformMode = 'free' | 'warp';

/** 自由変形・ワープの対象（レイヤー／背景／背骨・選択画素・選択マスク・確定ノードマスク）。 */
export type FreeTransformTarget =
  | {
      kind: 'layer';
      paintTarget: EditPaintTargetDto;
      canvas: EditTransformCanvasDto;
      outside: EditOutsideFillDto;
      existingTransformNode: number | null;
      existingWarpNode: number | null;
    }
  | {
      kind: 'selectionPixels';
      paintTarget: EditPaintTargetDto;
    }
  | {
      kind: 'selectionMask';
      /** セッション開始時（プレビュー適用前）の不変基準枠（`free → warp → free` 往復時の二重移動防止）。 */
      initialBoxRect: Rect;
    }
  | {
      kind: 'nodeMask';
      node: number;
      hadNodeOverlay: boolean;
      existingTransformNode: number | null;
      existingWarpNode: number | null;
    };

/** 自由変形（⌘T）・ワープ（制御格子）の確定セッション状態（M24 段 5）。 */
export interface FreeTransformSession {
  mode: FreeTransformMode;
  target: FreeTransformTarget;
  /** エンジン引数（`corners`/`points`）が正規化される基準矩形（キャンバス座標、0px ドリフト基準）。 */
  refRect: Rect;
  /** 自由変形ハンドル枠の基準矩形（通常 `refRect` 同一、選択範囲サブボックス時は選択矩形）。 */
  boxRect: Rect;
  /** 現在の自由変形四隅（`boxRect` 正規化 `[TL, TR, BR, BL]`）。 */
  corners: Quad;
  /** 回転中心ピボット（キャンバスピクセル座標）。 */
  pivotCanvas: Vec2;
  /** セッション開始時の自由変形四隅（未変更確定時の 0 手判定用）。 */
  initialCorners: Quad;
  /** セッション開始時のワープ制御点（未変更確定時の 0 手判定用）。 */
  initialWarp: { cols: number; rows: number; points: [number, number][] } | null;
  /** ワープ制御格子の列数（既定 3）。 */
  warpCols: number;
  /** ワープ制御格子の行数（既定 3）。 */
  warpRows: number;
  /** ワープ制御点列（`refRect` 正規化座標、長さ `(warpCols+1)*(warpRows+1)`）。 */
  warpPoints: [number, number][];
  /** 選択中ワーププリセット。 */
  warpPreset: WarpPresetId;
  /** 補間フィルタ。 */
  filter: EditWarpFilterDto;
  /** セッション開始時の補間フィルタ。 */
  initialFilter: EditWarpFilterDto;
  /** `［詳細 ▾］` 傾け Y のセッション内表示値。 */
  skewYDeg: number;
  /** 終了時に戻す道具。 */
  returnTool: EditorTool;
  /** ドラッグ開始時スナップショット（ドラッグ中 `esc` の 1 ドラッグロールバック用）。 */
  dragSnapshot: {
    corners: Quad;
    pivotCanvas: Vec2;
    warpPoints: [number, number][];
    warpPreset: WarpPresetId;
    skewYDeg: number;
  } | null;
  /** ドラッグ中のライブ補助数値バッジ。 */
  liveBadge: string | null;
}

/** 遠近の補正（⇧C、`image.perspective` v1）の確定セッション状態（M24 段 6）。 */
export interface PerspectiveSession {
  /** 再編集中の既存 `image.perspective` ノード ID（末尾新規追加時は null）。 */
  node: number | null;
  /** 入力方式（`sliders`：垂直・水平・縦横比／`quad`：元画像上 4 点正面化）。 */
  mode: EditPerspectiveModeDto;
  vertical: number;
  horizontal: number;
  aspect: number;
  /** 4 点正面化モードの元画像 `[0, 1]²` 基準 4 隅（許容 `[-1.0, 2.0]` 厳密凸四角形）。 */
  quad: Quad;
  /**
   * `quad` 方式で未変形入力画像の寸法が確定したときの基準サイズ（px）。
   * 未変形表示リクエスト（既存有効ノードの恒等仮更新／`sliders` 仮更新後の `cancelPreview`）の応答待ち中は `null` とし、
   * オーバーレイ描画と矢印キー微調整を抑止して応答到着時に正確な未変形寸法で確定する（C1）。
   */
  quadBounds: Bounds | null;
  canvas: EditRotateCanvasDto;
  filter: EditWarpFilterDto;
  /** 4 点モードで選択中のピン（`0..=3`、未選択は 4 点全体移動）。 */
  selectedPin: number | null;
  /** セッション開始時の初期値（未変更確定時の 0 手判定用）。 */
  initial: {
    mode: EditPerspectiveModeDto;
    vertical: number;
    horizontal: number;
    aspect: number;
    quad: Quad;
    canvas: EditRotateCanvasDto;
    filter: EditWarpFilterDto;
  };
  /** 終了時に戻す道具。 */
  returnTool: EditorTool;
  /** 4 点ピン／全体ドラッグ開始時スナップショット（`esc`/`pointercancel`/`blur` ロールバック用）。 */
  dragSnapshot: {
    quad: Quad;
  } | null;
  /** ドラッグ中のライブ補助数値バッジ。 */
  liveBadge: string | null;
}

/** 切り抜きの枠（C）。 */
export interface EditorCrop {
  /** 直す切り抜きのノード（null は末尾に足す）。 */
  node: number | null;
  rect: Rect;
  /** 切り抜く前の画像の大きさ（その操作の入力を表示し終えるまで null）。 */
  bounds: Bounds | null;
  /** 切り抜きを始める前の文書の出力の大きさ（枠を出している間に足す操作の既定値に使う）。 */
  output: Bounds | null;
  /** その操作を仮に無効にして入力を表示している（やめる・確定するときに仮の値を捨てる）。 */
  previewed: boolean;
  /** 切り抜きを終えたら戻す道具。 */
  returnTool: EditorTool;
}

/** 比較表示の状態（M19 段 7。通常表示・`RequestQueue` とは独立）。 */
export interface ImageCompareState {
  mode: 'original' | 'beforeOp';
  /** `beforeOp` の対象ノード ID（`original` は null）。 */
  node: number | null;
  /** 開始元（キー／ポインタのホールド、または WB スポイトの入力表示）。 */
  source: 'key' | 'pointer' | 'wbPick';
  /** 比較対象の操作名（`beforeOp` バナー表示用）。 */
  opName: string | null;
}

/** ホワイトバランス［グレー点スポイト］の待機状態（M19 段 7）。 */
export interface WhiteBalancePickState {
  node: number;
  /** 下流が逆写像不能なためノード入力の比較表示から直接座標を拾っているか。 */
  inNodeSpace: boolean;
}

/** ドラッグ・作成中の仮選択範囲（M21 段 5。スクリーン描画用の即時プレビュー）。 */
export type SelectionDraft =
  | {
      kind: 'rect' | 'ellipse';
      startX: number;
      startY: number;
      curX: number;
      curY: number;
      lockSquare: boolean;
      fromCenter: boolean;
      combine: EditSelectionCombineDto;
    }
  | {
      kind: 'lasso';
      points: [number, number][];
      combine: EditSelectionCombineDto;
    }
  | {
      kind: 'polygon';
      points: [number, number][];
      cursor: [number, number] | null;
      combine: EditSelectionCombineDto;
    }
  | {
      kind: 'brush';
      mode: SelectBrushMode;
      brush: Brush;
      points: Point[];
    };

/** 覆い表示の色調（半透明赤 `--mask-overlay` または無彩色暗幕 `--mask-overlay-scrim`）。 */
export type MaskOverlayTone = 'red' | 'scrim';

/** 確定済みマスク付き操作のキャンバス覆い表示（M21 段 6。`［キャンバスに覆いを表示］`・`［筆で直す］`）。 */
export interface NodeMaskOverlayState {
  /** 対象背骨代表ノード ID（`layer.blend` / `mask.fill` / `mask.erase`）。 */
  node: number;
  /** `edit_mask_view` が返した最新のマスクタイル情報（取得中は null）。 */
  view: EditMaskViewDto | null;
  /** 取得したときのメイン表示の rev（版・段ズレによる無駄な再取得を防ぐ）。 */
  forViewRev: number | null;
  /** 取得したときのメイン表示の level。 */
  forViewLevel: number | null;
}

/** 確定済みマスクの筆編集モード（M21 段 6。`［筆で直す］`）。 */
export interface MaskPaintModeState {
  /** 対象背骨代表ノード ID（`layer.blend` / `mask.fill` / `mask.erase`）。 */
  node: number;
  /** 筆編集モードへ入る前からこのノードのキャンバス覆い表示が ON だったか（終了時に復元する）。 */
  hadNodeOverlay: boolean;
}

/** 移動・拡大縮小ドラッグ中の仮状態（M22 段 5。バウンディングボックスと吹き出しの 60fps 即時追従用）。 */
export interface TransformDraftState {
  layerId: number;
  kind: 'move' | 'resize';
  /** キャンバス座標系での仮外接矩形。 */
  rect: Rect;
}

/** グラデーションドラッグ中の仮状態（M23 段 5。始点—終点ライン＆ストップハンドル表示用）。 */
export interface GradientDraftState {
  kind: GradientKind;
  /** 始点座標（`1/256 px` 固定小数点）。 */
  start: Point;
  /** 終点座標（`1/256 px` 固定小数点）。 */
  end: Point;
}

/** コピースタンプ／修復ブラシの `⌥+クリック` 指定済みコピー元（M23 段 6）。 */
export interface RetouchSourceState {
  /** `⌥+クリック` で指定したキャンバス基準座標（`1/256 px` 固定小数点）。 */
  point: Point;
  /** ドラッグ中、または `aligned` ON 確定後に維持する相対ベクトル `S - D`（`1/256 px`）。未確定は null。 */
  delta: Point | null;
}

/** グレースケール画素形式か（スポンジ無効判定用）。 */
export function isGrayFormat(format: string | null | undefined): boolean {
  return format === 'gray8' || format === 'gray16' || format === 'graya8' || format === 'graya16';
}

/** 画像種別（ドット絵判定・`Indexed8`）に対する既定のブラシ道具。 */
export function defaultBrushFor(pixelArt: boolean, format: string | null): BrushGroupTool {
  return pixelArt || format === 'indexed8' ? 'pen' : 'softBrush';
}

/** 複数フレーム画像（`ValueKind::Frames`）か。選択範囲・マスク操作は 1 枚画像専用。 */
export function isMultiFrameImage(
  view: Pick<EditorView, 'frames'> | null,
  source: Pick<EditSourceDto, 'kind'> | null,
): boolean {
  return source?.kind === 'frames' || (view !== null && view.frames.length > 1);
}

/** 矩形・楕円ドラッグの仮矩形を等倍画像座標で求める（`lockSquare` で 1:1、`fromCenter` で中心展開）。 */
export function draftShapeRect(
  draft: Pick<
    Extract<SelectionDraft, { kind: 'rect' | 'ellipse' }>,
    'startX' | 'startY' | 'curX' | 'curY' | 'lockSquare' | 'fromCenter'
  >,
): Rect {
  let dx = draft.curX - draft.startX;
  let dy = draft.curY - draft.startY;
  if (draft.lockSquare) {
    const side = Math.max(Math.abs(dx), Math.abs(dy));
    dx = dx < 0 ? -side : side;
    dy = dy < 0 ? -side : side;
  }
  if (draft.fromCenter) {
    const hw = Math.abs(dx);
    const hh = Math.abs(dy);
    return { x: draft.startX - hw, y: draft.startY - hh, w: hw * 2, h: hh * 2 };
  }
  const x0 = Math.min(draft.startX, draft.startX + dx);
  const y0 = Math.min(draft.startY, draft.startY + dy);
  return { x: x0, y: y0, w: Math.abs(dx), h: Math.abs(dy) };
}

/** 表示の要約（段・大きさ・フレーム・画素の形式・色空間・ノード形式情報）。 */
export interface EditorView {
  rev: number;
  level: number;
  fullWidth: number;
  fullHeight: number;
  frames: EditFrameDto[];
  format: string | null;
  colorSpace: EditColorSpaceDto;
  unmanagedColorProfile: EditUnmanagedColorProfileDto | null;
  fallback: string | null;
  nodes: EditImageNodeInfoDto[];
  /** 1 枚画像のレイヤー階層ツリー（M22 段 2・段 5）。 */
  layers?: EditLayerTreeDto | null;
  /** 親背骨の空間写像連鎖上に有効な `SpaceMap::Reset` が含まれるか（M24 段 4・段 6）。 */
  spaceReset?: boolean;
}

/** ヒストグラムの開閉設定を保持する localStorage キー（M19 段 7）。 */
export const HISTOGRAM_OPEN_KEY = 'kura.editor.histogramOpen';

function readHistogramOpen(): boolean {
  try {
    const raw =
      typeof localStorage !== 'undefined' ? localStorage.getItem(HISTOGRAM_OPEN_KEY) : null;
    if (raw === 'false') return false;
  } catch {
    // ストレージ不可環境では既定の展開状態
  }
  return true;
}

/** 右パネルのタブ（1 枚画像エディタ：レイヤー一覧 ⇔ 操作スタック。M22 段 6）。 */
export type ImageRightTab = 'layers' | 'ops';

/** 案 L4 フローティング・ガラス編集面の内部タブ種別（M25 段 5 で多タブ拡張）。 */
export type FloatingEditorTab = 'text' | 'shape' | 'adjust' | 'effects' | 'mask';

/** 案 L4 フローティング・ガラス編集面の状態（右パネル左隣にドッキング表示。M22 段 6・M25 段 5）。 */
export interface FloatingEditorState {
  layerId: number;
  tab: FloatingEditorTab;
}

/** キャンバス上のインライン文字編集セッション状態（M25 段 5）。 */
export interface TextEditSession {
  /** 既存文字レイヤー再編集時はその代表ノード ID、新規作成時は確定前 `null`。 */
  layerId: number | null;
  /** 新規文字レイヤー作成セッションか。 */
  isNew: boolean;
  /** 新規作成時の配置アンカー（キャンバス座標）。 */
  anchor: EditPointDto;
  /** 新規作成時の挿入先鎖。 */
  insertTarget: EditChainTargetDto;
  insertAt: number | null;
  /** 現在のローカル `text.render` 引数（0ms 追従）。 */
  params: TextRenderParams;
  /** 現在のフォント項目 ID 列 `[主フォント, 補助1..=7]`（既存再編集時に未解決なら空配列可）。 */
  fontItemIds: number[];
  /** `[主フォント, 補助1..=7]` の元スロット対応配列（未解決スロットを `null` 保持し `fallbackFaceIndices[i - 1]` と 1:1 対応させる）。 */
  fontSlots: (number | null)[];
  /** セッション中にフォント項目 ID 列を明示変更したか（Rust `update_text_layer` の `fontItemIds` 送信判定）。 */
  fontChanged: boolean;
  /** セッション開始時の引数スナップショット（未変更 0 手確定・Esc 復元用）。 */
  initialParams: TextRenderParams;
  /** セッション開始時のフォント項目 ID 列スナップショット。 */
  initialFontItemIds: number[];
  /** セッション開始時のフォントスロット配列スナップショット。 */
  initialFontSlots: (number | null)[];
  /** ボックス幅／高さハンドルドラッグ中のロールバック用スナップショット。 */
  boxDragSnapshot: { boxExtent: number } | null;
}

/** `T` ツールでボックス文字をドラッグ作成中の仮矩形（キャンバス座標）。 */
export interface TextDragBoxState {
  startX: number;
  startY: number;
  curX: number;
  curY: number;
}

/** 図形 7 種ツールでキャンバスドラッグ作成中の仮図形（キャンバス座標。M25 段 6）。 */
export interface ShapeCreateDraft {
  tool: ShapeTool;
  startX: number;
  startY: number;
  curX: number;
  curY: number;
  shift: boolean;
  alt: boolean;
}

/** 既存図形レイヤーのキャンバス上ハンドルドラッグ中の仮状態（60fps 即時追従。M25 段 6）。 */
export interface ShapeHandleDraft {
  layerId: number;
  /** ドラッグ開始時点の図形本体キャンバス原点（プレビュー応答の `layer.offset` 反映による二重加算防止）。 */
  startAnchor: EditPointDto;
  params: ShapeRenderParams;
  anchorDelta: EditPointDto;
}

/** ベクターペン（`P`）で選択中のアンカー点（`⌫` アンカー削除・詳細ポップオーバー連動用。M25 段 6）。 */
export interface VectorPenSelection {
  /** 既存 `path` レイヤー選択時はその代表ノード ID、新規作成ドラフト中は `null`。 */
  layerId: number | null;
  subpathIndex: number;
  nodeIndex: number;
}

/** ベクターペン（`P`）で新規パスまたは既存パスへの新規サブパスを描画中の仮状態（M25 段 6）。 */
export interface VectorPenCreateDraft {
  /** 新規パスレイヤー作成時は `null`、既存 `path` レイヤーへの新規サブパス追加時はその代表ノード ID。 */
  targetLayerId: number | null;
  /** パスのローカル原点（キャンバス座標）。 */
  anchor: EditPointDto;
  /** 新規レイヤー作成時の挿入先鎖。 */
  insertTarget: EditChainTargetDto;
  insertAt: number | null;
  /** 現在のローカル `shape.render` 引数（`shape.kind === 'path'`）。 */
  params: ShapeRenderParams;
  /** 現在点を追加中のサブパス添字。 */
  activeSubpath: number;
  /** 現在選択中のアンカー点添字（`activeSubpath` 内）。 */
  selectedNode: number | null;
}

/** 既存 `path` レイヤーのアンカー／接線ハンドルドラッグ中の仮状態（M25 段 6）。 */
export interface VectorPenHandleDraft {
  layerId: number;
  initialParams: ShapeRenderParams;
  params: ShapeRenderParams;
  subpathIndex: number;
  nodeIndex: number;
  part: 'anchor' | 'handleIn' | 'handleOut';
}

/** 機械学習推論中の処理種別（M26 段 4）。 */
export type MlBusyKind =
  'selectForeground' | 'selectPerson' | 'removeBackground' | 'regenerateMask';

/** 機械学習推論中の状態（進捗ピル表示・`Esc` 中止・競合操作抑止に使う。M26 段 4）。 */
export interface MlBusyState {
  kind: MlBusyKind;
  seq: number;
  session: string;
  canceling: boolean;
}

/** キャンバス上の控えめな案内トースト（未検出・エラー等。L4 編集面・カプセル非重畳。M26 段 4）。 */
export interface StageToastState {
  id: number;
  message: string;
  tone: 'info' | 'warn';
}

/** 非破壊「背景を削除」の対象解決と無効理由（Rust `ml_remove_background` と 1:1 一致）。 */
export type RemoveBackgroundDecision =
  { ok: true; target: EditMlRemoveBgTargetDto; applied: boolean } | { ok: false; reason: string };

/** レイヤー種別と状態に応じて案 L4 編集面で利用できるタブ一覧を返す（M25 段 5）。 */
export function availableFloatingTabs(layer: EditLayerSummaryDto): FloatingEditorTab[] {
  if (layer.kind === 'text') {
    return ['text', 'effects', 'mask'];
  }
  if (layer.kind === 'shape') {
    return ['shape', 'effects', 'mask'];
  }
  if (layer.kind === 'adjustment') {
    const tabs: FloatingEditorTab[] = [];
    if (layer.opNode !== null) tabs.push('adjust');
    if (layer.hasMask) tabs.push('mask');
    return tabs;
  }
  if (layer.kind === 'passThroughGroup') {
    return layer.hasMask ? ['mask'] : [];
  }
  // pixel / image / isolatedGroup：効果対象（段 6 で効果 UI 本実装）＋マスク
  const tabs: FloatingEditorTab[] = ['effects'];
  if (layer.hasMask) tabs.push('mask');
  return tabs;
}

export interface ImageEditorState {
  pixelArt: boolean;
  view: EditorView | null;
  frame: number;
  /** 倍率（CanvasController が間引いて送る）。 */
  zoom: number;
  /** 見えているタイルの絵が出そろった（開いた直後の仮の絵を外す）。 */
  ready: boolean;
  imageRect: Rect | null;
  /** ポインタの下の画素（画像の外は null）。 */
  pointer: Point | null;
  /** 押している間だけの道具（Space の手のひら・⌥ のスポイト）。 */
  temporary: 'hand' | 'eyedropper' | null;
  /** コピースタンプ／修復ブラシで `⌥` を押している間のソース指定モードか（M23 段 6）。 */
  sourcePickMode: boolean;
  drawing: boolean;
  /** 修正ブラシ 5 種の `Step::PaintStream` ストリーミングドラッグ中か（M23 段 6）。 */
  retouchStreaming: boolean;
  /** ゆがみ（Y）の `Step::LiquifyStream` ストリーミングドラッグ中か（M24 段 6）。 */
  liquifyStreaming: boolean;
  /** コピースタンプ（S）のコピー元座標と相対ベクトル（M23 段 6）。 */
  cloneSource: RetouchSourceState | null;
  /** 修復ブラシ（⇧J）のコピー元座標とドラッグ中相対ベクトル（M23 段 6）。 */
  healSource: RetouchSourceState | null;
  /** 右パネル最下部の「背景」ターゲット行を明示選択中か（`applyView` で最前面へ戻さない。M23 段 6）。 */
  backgroundSelected: boolean;
  crop: EditorCrop | null;
  /** 比較表示中（通常表示 `view` / `RequestQueue` とは独立）。 */
  compare: ImageCompareState | null;
  /** ホワイトバランス［グレー点スポイト］待機中。 */
  whiteBalancePick: WhiteBalancePickState | null;
  /** 回転角ドラッグ中の 3×3 水平確認グリッド表示。 */
  rotateGuide: boolean;
  /** 出力ヒストグラムの展開状態（localStorage 保持）。折りたたみ中は `histogramEdit` を呼ばない。 */
  histogramOpen: boolean;
  /** 出力用ヒストグラム（操作停止後に裏で取得。最新の rev・frame に一致するものだけ保持）。 */
  histogram: EditHistogramDto | null;
  /** ノード入力用ヒストグラム（トーンカーブ・レベル補正の背景用。出力用とは完全に独立。M3）。 */
  nodeHistogram: EditHistogramDto | null;
  /** セッション外の画面選択範囲（M21 段 4・段 5）。 */
  selection: EditSelectionDto | null;
  /** 覆い表示（Q トグル。筆で選ぶ使用時は自動 ON）。 */
  maskOverlay: boolean;
  /** 覆い表示の色調（半透明赤または無彩色暗幕）。 */
  maskOverlayTone: MaskOverlayTone;
  /** 筆で選ぶへ切り替えたことで自動 ON にしたか（他道具へ戻すと自動で OFF へ戻す）。 */
  maskOverlayAuto: boolean;
  /** 色域選択で最後にクリック取得した基準色（RGB8）。 */
  colorRangeColor: [number, number, number] | null;
  /** 色域選択の許容差・滑らかさスライダー操作でライブ更新できるか（新規選択の直後のみ）。 */
  colorRangeLive: boolean;
  /** キャンバスで作成中の仮選択範囲（矩形・楕円・投げ縄・多角形・筆）。 */
  selectionDraft: SelectionDraft | null;
  /** 確定済みマスク付き操作のキャンバス覆い表示（M21 段 6）。 */
  nodeMaskOverlay: NodeMaskOverlayState | null;
  /** 確定済みマスクの筆編集モード（M21 段 6。`［筆で直す］`）。 */
  maskPaintMode: MaskPaintModeState | null;
  /** 選択中レイヤーの代表ノード ID（M22 段 5・段 6。`view.layers` と自動同期）。 */
  selectedLayerId: number | null;
  /** 複数選択中のレイヤー ID 群（⌘ クリック／⇧ 範囲選択。グループ化・選択レイヤー結合に使用。M22 段 6）。 */
  selectedLayerIds: number[];
  /** 折りたたんでいるグループの代表ノード ID 群（セッションローカル状態。M22 段 6）。 */
  collapsedLayerGroups: number[];
  /** 右パネルの現在のタブ（`layers` | `ops`。PSD 展開・レイヤー文書では自動で `layers`。M22 段 6）。 */
  rightTab: ImageRightTab;
  /** 案 L4 フローティング・ガラス編集面（調整レイヤーまたはレイヤーマスク編集時のみ開く。M22 段 6）。 */
  floatingEditor: FloatingEditorState | null;
  /** 移動・拡大縮小ドラッグ中の仮矩形（60fps 即時追従用）。 */
  transformDraft: TransformDraftState | null;
  /** 確定／merge 変形手の応答待ち楽観矩形（スナップバック・他軸巻き戻り・二重 delta 防止）。 */
  pendingTransformRect: { layerId: number; seq: number; rect: Rect } | null;
  /** 自由変形（⌘T）・ワープの確定モード状態（M24 段 5）。 */
  freeTransform: FreeTransformSession | null;
  /** 遠近の補正（⇧C）の確定モード状態（M24 段 6）。 */
  perspective: PerspectiveSession | null;
  /** 開いているアイテムの DB 素材設定（格子・ピボット・ループ点）の有無（未取得は null。M24 段 6）。 */
  hasAssetSettings: boolean | null;
  /** グラデーションドラッグ中の仮始点・終点（M23 段 5）。 */
  gradientDraft: GradientDraftState | null;
  /** キャンバス上インライン文字編集セッション（M25 段 5）。 */
  textEdit: TextEditSession | null;
  /** `T` ツールのボックス文字ドラッグ作成中プレビュー枠（M25 段 5）。 */
  textDragBox: TextDragBoxState | null;
  /** 図形 7 種ツールのドラッグ作成中プレビュー（M25 段 6）。 */
  shapeCreateDraft: ShapeCreateDraft | null;
  /** 既存図形レイヤーのキャンバス上ハンドルドラッグ中仮状態（M25 段 6）。 */
  shapeHandleDraft: ShapeHandleDraft | null;
  /** ベクターペン（`P`）の新規パス／新規サブパス描画中ドラフト（M25 段 6）。 */
  penCreateDraft: VectorPenCreateDraft | null;
  /** ベクターペン（`P`）の既存パスアンカー／接線ハンドルドラッグ中仮状態（M25 段 6）。 */
  penHandleDraft: VectorPenHandleDraft | null;
  /** ベクターペン（`P`）で選択中のアンカー点（M25 段 6）。 */
  penSelection: VectorPenSelection | null;
  /** 機械学習の選択・背景削除・マスク作り直し実行中状態（M26 段 4）。 */
  mlBusy: MlBusyState | null;
  /** キャンバス上の案内トースト（未検出・エラー等。L4・カプセル非重畳。M26 段 4）。 */
  stageToast: StageToastState | null;
}

function initialState(pixelArt: boolean): ImageEditorState {
  return {
    pixelArt,
    view: null,
    frame: 0,
    zoom: 1,
    ready: false,
    imageRect: null,
    pointer: null,
    temporary: null,
    sourcePickMode: false,
    drawing: false,
    retouchStreaming: false,
    liquifyStreaming: false,
    cloneSource: null,
    healSource: null,
    backgroundSelected: false,
    crop: null,
    compare: null,
    whiteBalancePick: null,
    rotateGuide: false,
    histogramOpen: readHistogramOpen(),
    histogram: null,
    nodeHistogram: null,
    selection: null,
    maskOverlay: false,
    maskOverlayTone: 'red',
    maskOverlayAuto: false,
    colorRangeColor: null,
    colorRangeLive: false,
    selectionDraft: null,
    nodeMaskOverlay: null,
    maskPaintMode: null,
    selectedLayerId: null,
    selectedLayerIds: [],
    collapsedLayerGroups: [],
    rightTab: 'ops',
    floatingEditor: null,
    transformDraft: null,
    pendingTransformRect: null,
    freeTransform: null,
    perspective: null,
    hasAssetSettings: null,
    gradientDraft: null,
    textEdit: null,
    textDragBox: null,
    shapeCreateDraft: null,
    shapeHandleDraft: null,
    penCreateDraft: null,
    penHandleDraft: null,
    penSelection: null,
    mlBusy: null,
    stageToast: null,
  };
}

export const useImageStore = create<ImageEditorState>(() => initialState(false));

// ===== 純粋な関数 =====

/** 編集中のノード（背骨末尾が有効な描画なら、その ID。Rust のキャッシュに入力を固定する。M21 段 6 C2）。 */
export function focusNode(doc: EditorDoc): number | null {
  const units = parseBackboneUnits(doc);
  const lastRep = units[units.length - 1]?.repId;
  const node = lastRep === undefined ? undefined : doc.nodes[lastRep];
  return node && node.op === 'paint.actions' && node.enabled ? node.id : null;
}

/** 指定ノードより後ろの背骨に有効な幾何・スプライト操作（座標系変換）があるか。 */
export function hasDownstreamGeometryForNode(doc: EditorDoc, nodeId: number): boolean {
  const units = parseBackboneUnits(doc);
  const unit = findUnitForNode(units, nodeId);
  return unit !== null && hasDownstreamGeometry(units, doc, unit.index + 1);
}

/** マスク対象ノード（背骨単位または階層内レイヤー）に対して下流に座標系変換があるか。 */
export function hasDownstreamGeometryForMaskNode(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  nodeId: number,
): boolean {
  const layer = layers ? findLayer(layers, nodeId) : null;
  if (layers && layer) {
    return hasDownstreamGeometryForLayer(layers, doc, layer);
  }
  return hasDownstreamGeometryForNode(doc, nodeId);
}

/** 現在の UI コンテキスト（レイヤー L4 編集面 vs 操作タブ）でマスクを所有している代表ノード ID。 */
function activeMaskOwnerId(imgSt: ImageEditorState, doc: EditorDoc): number | null {
  if (imgSt.rightTab === 'layers' && imgSt.floatingEditor !== null) {
    return imgSt.floatingEditor.layerId;
  }
  const units = parseBackboneUnits(doc);
  return findUnitForNode(units, useEditorStore.getState().selected)?.repId ?? null;
}

/**
 * 指定ノードが現在もマスクポート（またはレイヤーマスク）を保持しているか（M22 段 6 M2）。
 * `doc` 更新直後（`applyView` 前）でも正確に検知できるよう `doc.nodes[nodeId].inputs` のポート数も併せて検証する。
 */
function nodeStillHasMask(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  nodeId: number,
): boolean {
  const node = doc.nodes[nodeId];
  if (!node) return false;
  if (node.op === 'layer.blend' && (node.inputs?.length ?? 0) < 3) return false;
  if ((node.op === 'mask.fill' || node.op === 'mask.erase') && (node.inputs?.length ?? 0) < 2) {
    return false;
  }
  const layer = findLayer(layers, nodeId);
  if (layer) return layer.hasMask;
  if (node.op === 'layer.blend') return (node.inputs?.length ?? 0) >= 3;
  if (node.op === 'mask.fill' || node.op === 'mask.erase') return (node.inputs?.length ?? 0) >= 2;
  return false;
}

/**
 * 現在の描画ターゲット（非レイヤー文書は `view.format`、レイヤー文書で背景は `layers.rootFormat`、
 * 選択中レイヤーは `layer.format`）の実効画素形式を返す（M23 段 5 M3/M4）。
 */
export function targetPixelFormat(
  view: Pick<EditorView, 'format' | 'layers'> | null,
  selectedLayerId: number | null,
): string | null {
  if (!view) return null;
  if (!isLayerDocument(view.layers)) {
    return view.format;
  }
  const tree = view.layers!;
  if (selectedLayerId === null) {
    if (tree.rootFormat) return tree.rootFormat;
    return tree.rootHasAlpha ? view.format : 'rgb8';
  }
  const sel = tree.layers.find((l) => l.id === selectedLayerId);
  if (sel && (sel.kind === 'pixel' || sel.kind === 'image')) {
    return sel.format ?? (sel.kind === 'pixel' ? 'rgba8' : view.format);
  }
  return view.format;
}

/** RGBA 色が有彩色（`R !== G || G !== B`）か（グレースケール対象への描画・グラデ事前検査用）。 */
export function isChromaticRgba(rgba: readonly [number, number, number, number]): boolean {
  return rgba[0] !== rgba[1] || rgba[1] !== rgba[2];
}

/**
 * 消しゴム道具を使えるか（M23 段 5：`rootHasAlpha === false` の不透明背景および不透明 `Image` レイヤーも厳密判定）：
 * - 非レイヤー文書：出力形式がアルファを持てるか（`Rgb*`/`Gray*` は不可）
 * - レイヤー文書で背景ターゲット（`selectedLayerId === null`）：`layers.rootHasAlpha` が真か
 * - レイヤー文書で画素／画像レイヤー選択中：枝出力の画素形式がアルファを持てるか（JPEG `rgb8` 等の不透明画像レイヤーは不可）
 */
export function canUseEraser(
  view: Pick<EditorView, 'format' | 'layers'> | null,
  selectedLayerId: number | null,
): boolean {
  if (!view || view.format === null) return true;
  if (!isLayerDocument(view.layers)) {
    return formatCanBeTransparent(view.format);
  }
  const tree = view.layers!;
  if (selectedLayerId === null) {
    return tree.rootHasAlpha;
  }
  const sel = tree.layers.find((l) => l.id === selectedLayerId);
  if (sel && (sel.kind === 'pixel' || sel.kind === 'image')) {
    const fmt = sel.format ?? (sel.kind === 'pixel' ? 'rgba8' : null);
    return fmt === null ? true : formatCanBeTransparent(fmt);
  }
  if (formatCanBeTransparent(view.format)) return true;
  return tree.layers.some((l) => l.kind === 'pixel' && !l.standalone);
}

/** 消しゴムを使えない理由の日本語案内（使えるなら null）。 */
export function eraserUnavailableReason(
  view: Pick<EditorView, 'format' | 'layers'> | null,
  selectedLayerId: number | null,
): string | null {
  if (canUseEraser(view, selectedLayerId)) return null;
  if (isLayerDocument(view?.layers) && view?.layers) {
    if (selectedLayerId === null && !view.layers.rootHasAlpha) {
      return t.brush.opaqueBackgroundEraserUnavailable;
    }
    if (selectedLayerId !== null) {
      return t.brush.opaqueLayerEraserUnavailable;
    }
  }
  return t.eraserUnavailable;
}

/** 表示の結果の要約。 */
export function summarizeView(view: EditImageView): EditorView {
  return {
    rev: view.rev,
    level: view.level,
    fullWidth: view.fullWidth,
    fullHeight: view.fullHeight,
    frames: view.frames,
    format: view.format,
    colorSpace: view.colorSpace,
    unmanagedColorProfile: view.unmanagedColorProfile,
    fallback: view.fallback,
    nodes: view.nodes,
    layers: view.layers ?? null,
    spaceReset: view.spaceReset === true,
  };
}

/** 開く前の見積もりの要求：窓の大きさから「全体を表示」の倍率を見積もる（段を Rust が決めるのに使う）。 */
export function guessViewport(
  item: Pick<ItemSummaryDto, 'width' | 'height' | 'pixelArt'>,
): EditImageViewport {
  const dpr =
    typeof window !== 'undefined' && window.devicePixelRatio > 0 ? window.devicePixelRatio : 1;
  const w = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const h = typeof window !== 'undefined' ? window.innerHeight : 800;
  // 右パネル（340px）・余白・上部と下のカプセルを除いた大きさ
  const area = { w: Math.max(200, w - 340 - 80), h: Math.max(200, h - 180) };
  const zoom =
    item.width && item.height ? fitZoom(item.width, item.height, area, dpr, item.pixelArt) : 1;
  return {
    type: 'image',
    frame: 0,
    rect: null,
    scale: zoom * dpr,
    interacting: false,
    focus: null,
  };
}

// ===== React の外の持ち物 =====

interface PendingPreviewSlot {
  op: EditSelectionOpDto;
  seq: number;
  resolve: (value: EditSelectionDto | null) => void;
}

/** 画像エディタが `RequestQueue` の各ステップに付ける識別タグ（仮描画オーバーレイ／ストリーミング世代／切り抜き仮プレビュー／自由変形・ワープ・遠近の補正仮プレビュー／保留 FIFO ゲート）。 */
export type ImageStepTag =
  | { kind: 'overlay'; pending: PendingStroke; gateId?: number }
  | { kind: 'retouchStream'; gen: number; phase: 'chunk' | 'finish' }
  | { kind: 'cropPreview'; gen: number; gateId?: number }
  | { kind: 'freeTransformPreview'; gen: number; gateId?: number }
  | { kind: 'perspectivePreview'; gen: number; unwarpedGen?: number; gateId?: number }
  | { kind: 'textPreview'; gen: number; gateId?: number }
  | { kind: 'shapePreview'; gen: number; gateId?: number }
  | { kind: 'effectsPreview'; gen: number; gateId?: number }
  | { kind: 'deferredGate'; gateId: number };

interface DeferredStepBatch {
  steps: QueuedStep<ImageStepTag>[];
  options: { selectCreated?: boolean; selectCreatedOp?: string | null };
}

type RetouchStreamEntry =
  | {
      kind: 'retouch';
      tool: StreamingRetouchTool;
      builder: RetouchStreamBuilder;
      target: EditPaintTargetDto;
      gen: number;
      /** このストリームのチャンクまたは確定要求が飛行中（あるいは送信待ち）か。 */
      inFlight: boolean;
      /** Rust 側へ 1 回以上 `paintStream` をキュー投入したか（失敗・取消時の `cancelPreview` 掃除判定）。 */
      provisionalDirty: boolean;
      /** 正常完了（`settle`）済みの `paintStream` チャンク数（`onRejected` 時の `cancelPreview` 判定）。 */
      completedChunks: number;
      /** `pointerup` 到着済みで先行チャンク完了を待っている（または最終 `finish` 完了待ち）か。 */
      finishing: boolean;
      /** 最終 `[tail?, commitPreview(step)]` をキューへ送出済みか。 */
      finishSent: boolean;
      /** `cloneStamp` キャンセル／失敗時に初回確定前の `cloneSource.delta` を復元するための退避値。 */
      prevCloneDelta: Point | null;
      cloneSourcePoint: Point | null;
    }
  | {
      kind: 'liquify';
      builder: LiquifyStreamBuilder;
      target: EditPaintTargetDto;
      filter: EditWarpFilterDto;
      edge: EditLiquifyEdgeDto;
      gen: number;
      inFlight: boolean;
      provisionalDirty: boolean;
      completedChunks: number;
      finishing: boolean;
      finishSent: boolean;
    };

interface ImageRuntime {
  ctx: EditorAdapterContext<ImageStepTag>;
  controller: CanvasController;
  /** 自己点検（VITE_KURA_CHECK）にタイルを渡したか。 */
  checked: boolean;
  /** 結果 1 つ分の変更（`settle` で当てる）。 */
  patch: Partial<ImageEditorState>;
  /** この結果の確定後に表示用ヒストグラムを裏で取り直すか。 */
  wantHistogram: boolean;
  /** 比較表示中にパン・ズーム・コマ送りが起きて通常表示の再取得が必要か（C3）。 */
  compareDirtyMainView: boolean;
  /**
   * 選択操作（プレビュー含む）と文書の手（`edit_step` / `edit_view`）を厳密に FIFO 直列化するチェーン。
   * 待機中（null）なら同期発火して余分なマイクロタスク遅延を入れず、実行中のみ FIFO で連結する（M21 段 5）。
   */
  serialTail: Promise<void> | null;
  /** 単一スロット最新合流の未送信プレビュー選択操作（C3：新しいプレビュー／確定操作で古い未送信分を即破棄）。 */
  pendingPreview: PendingPreviewSlot | null;
  /** `pendingPreview` を消化するタスクが `serialTail` に予約済みか。 */
  previewScheduled: boolean;
  /** `dropPendingPreview` ごとに進めるランナー世代（古いランナーが後続プレビューを追い越すのを防ぐ。R2-M2）。 */
  previewRunnerGen: number;
  /** 選択範囲応答の単調世代（古いプレビューや `view` が新しい確定選択を上書きするのを防ぐ）。 */
  selectionSeq: number;
  /** 直近に選択マスクを評価した表示スケール（段変更時のみ `view` 再評価するための記録）。 */
  lastSelectionScale: number | null;
  /** 筆開始時に検証・確定した送信先ターゲット（M23 段 5）。 */
  pendingPaintTarget: EditPaintTargetDto | null;
  /** グラデーション開始時に検証・確定した送信先ターゲット（M23 段 5）。 */
  pendingGradientTarget: EditPaintTargetDto | null;
  /** 現在ポインタドラッグ中の修正ストリーミング（`!finishing`。M23 段 6）。 */
  activeRetouch: RetouchStreamEntry | null;
  /** `pointerup` 済みで先行チャンク完了または最終 `[tail?, commitPreview]` 完了を待つ修正ストリーミング（C1/C2）。 */
  finishingRetouch: RetouchStreamEntry | null;
  /** `finishingRetouch` 完了待ち・排出中に到着した全後続要求の単一 FIFO 保留キュー（各要求を別バッチで保持し混載しない。R2-C1/R2-M1）。 */
  deferredBatches: DeferredStepBatch[];
  /** 保留 FIFO バッチを 1 件ずつ排出中で応答待ちか。 */
  deferredInFlight: boolean;
  /** 現在排出飛行中の保留 FIFO バッチ ID。 */
  deferredActiveGateId: number | null;
  /** 保留 FIFO バッチの単調通し番号。 */
  deferredGateSeq: number;
  /** `sent(req)` で記録した排出飛行中の保留 FIFO バッチ ID（`req.seq -> gateId`）。 */
  deferredFlyingBySeq: Map<number, number>;
  /** `sent(req)` で記録した飛行中リタッチ要求タグ（`req.seq -> [{ gen, phase }]`。厳密タグ照合用）。 */
  retouchFlyingBySeq: Map<number, { gen: number; phase: 'chunk' | 'finish' }[]>;
  /** ストリーミング世代番号（単調増加）。 */
  retouchStreamGen: number;
  /** `startCrop()` で送出する仮プレビューの世代番号（R3-C1）。 */
  cropPreviewGen: number;
  /** 応答待機中の現世代 `cropPreview`（`cancelCrop`／`confirmCrop`／応答完了で null）。 */
  activeCropPreviewGen: number | null;
  /** `superseded` 応答後に後続 `edit_view` で枠確定を許可する確認済み `cropPreview` 世代。 */
  cropPreviewConfirmedGen: number | null;
  /** `sent(req)` で記録した飛行中 `cropPreview` 世代（`req.seq -> gen`）。 */
  cropPreviewFlyingBySeq: Map<number, number>;
  /** 最新の `applyResult` 通し番号（変形プレビュー飛行完了判定に使う）。 */
  lastResultSeq: number;
  /** 未送信の最新 `SetLayerTransform(preview)` 単一スロット（IPC 氾濫・順序逆転防止）。 */
  pendingTransformPreview: { step: EditStepDto; gen: number } | null;
  /** 変形プレビューを含む要求が飛行中か。 */
  transformPreviewInFlight: boolean;
  /** 飛行中の変形プレビュー要求の通し番号。 */
  transformPreviewFlyingSeq: number | null;
  /** 変形プレビュー世代（確定・キャンセル・別手で進める）。 */
  transformPreviewGen: number;
  /** 進行中ドラッグで 1 回以上 `SetLayerTransform(preview)` を送ったか。 */
  transformHasPreviewed: boolean;
  /** 矢印キー・数値欄の `merge` 変形手が未封印か。 */
  transformMergePending: boolean;
  /** 確定／merge 変形手の送信世代番号（最新送信の応答完了時のみ `pendingTransformRect` を解放する）。 */
  transformCommitSeq: number;
  /** 飛行中の確定／merge 変形手を含む要求の `(req.seq, commitSeq)`。 */
  transformCommitFlying: { reqSeq: number; commitSeq: number } | null;
  /** 未送信の最新自由変形／ワープ仮更新（単一スロット最新合流。M24 段 5）。 */
  pendingFreeTransformPreview: { step: EditStepDto; gen: number } | null;
  /** 自由変形／ワープ仮更新を含む要求が飛行中か。 */
  freeTransformPreviewInFlight: boolean;
  /** 飛行中の自由変形／ワープ仮更新要求の通し番号。 */
  freeTransformPreviewFlyingSeq: number | null;
  /** 自由変形／ワープ仮更新の世代番号（確定・取消・切替・別手で単調増加）。 */
  freeTransformPreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ自由変形／ワープ仮更新を送ったか。 */
  freeTransformHasPreviewed: boolean;
  /** 現セッションの自由変形／ワープ仮更新が 1 回以上 `RequestQueue` へ直接投入（または保留 FIFO から送出）されたか。 */
  freeTransformQueuedDirect: boolean;
  /** 未送信の最新遠近の補正仮更新（単一スロット最新合流。M24 段 6）。 */
  pendingPerspectivePreview: { step: EditStepDto; gen: number; unwarpedGen?: number } | null;
  /** 遠近の補正仮更新を含む要求が飛行中か。 */
  perspectivePreviewInFlight: boolean;
  /** 飛行中の遠近の補正仮更新要求の通し番号。 */
  perspectivePreviewFlyingSeq: number | null;
  /** 遠近の補正仮更新の世代番号（確定・取消・切替・別手で単調増加）。 */
  perspectivePreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ遠近の補正仮更新を送ったか。 */
  perspectiveHasPreviewed: boolean;
  /** 現セッションの遠近の補正仮更新が 1 回以上 `RequestQueue` へ直接投入（または保留 FIFO から送出）されたか。 */
  perspectiveQueuedDirect: boolean;
  /** `quad` 方式の未変形入力表示リクエスト世代番号（単調増加。C1）。 */
  perspectiveUnwarpedGen: number;
  /** 応答待機中の未変形入力表示リクエスト世代（完了・取消で null。C1）。 */
  activePerspectiveUnwarped: { gen: number; expectProvisional: boolean } | null;
  /** `superseded` 応答後に後続 `edit_view` で `quadBounds` 確定を許可する確認済み世代（C1）。 */
  perspectiveUnwarpedConfirmed: { gen: number; expectProvisional: boolean } | null;
  /** `sent(req)` で記録した飛行中の未変形入力表示世代（`req.seq -> unwarpedGen`。C1）。 */
  perspectiveUnwarpedFlyingBySeq: Map<number, number>;
  /** 直前の確定応答での `view.spaceReset`（`false → true` 初回確定トースト判定用。M24 段 6）。 */
  prevCommittedSpaceReset: boolean;
  /** この編集セッション内で `SpaceMap::Reset` 初回確定トーストをすでに 1 回表示したか。 */
  spaceResetToastShown: boolean;
  /** 開いている画像アイテム ID（初回 `spaceReset: true` 時の遅延 `getAsset` 取得用。M24 段 6）。 */
  itemId: number | null;
  /** DB 素材設定（格子・ピボット）の遅延取得プロミス（`spaceReset: true` 初回観測時のみ 1 回呼ぶ）。 */
  assetSettingsPromise: Promise<boolean> | null;
  /** 未送信の最新 `SetLayerBlend(preview)` 単一スロット（不透明度スライダーの IPC 氾濫防止。M22 段 6）。 */
  pendingBlendPreview: { step: EditStepDto; gen: number } | null;
  /** 不透明度プレビューを含む要求が飛行中か。 */
  blendPreviewInFlight: boolean;
  /** 飛行中の不透明度プレビュー要求の通し番号。 */
  blendPreviewFlyingSeq: number | null;
  /** 不透明度プレビュー世代。 */
  blendPreviewGen: number;
  /** 進行中ドラッグで 1 回以上 `SetLayerBlend(preview)` を送ったか。 */
  blendHasPreviewed: boolean;
  /** 不透明度数値欄・キーボード操作で未封印の `merge` があるか（M22 段 6 M3）。 */
  blendMergePending: boolean;
  /** 次の初回 `applyView` で `rightTab` を文書構造に合わせて自動決定済みか。 */
  rightTabInitialized: boolean;
  /** 次に作成されたレイヤーで案 L4 フローティング編集面を自動オープンする指定（調整・文字・マスク追加直後）。 */
  openFloatingOnCreated: FloatingEditorTab | null;
  /** 未送信の最新 `UpdateTextLayer(preview)` 単一スロット（インライン文字編集・L4 文字スライダー用。M25 段 5）。 */
  pendingTextPreview: { step: EditStepDto; gen: number } | null;
  /** 文字仮更新を含む要求が飛行中か。 */
  textPreviewInFlight: boolean;
  /** 飛行中の文字仮更新要求の通し番号。 */
  textPreviewFlyingSeq: number | null;
  /** 文字仮更新世代（確定・取消・別手で単調増加）。 */
  textPreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ文字仮更新を送ったか。 */
  textHasPreviewed: boolean;
  /** 文字仮更新が 1 回以上 `RequestQueue` へ直接投入されたか。 */
  textQueuedDirect: boolean;
  /** L4 文字欄で未封印の `merge` があるか。 */
  textMergePending: boolean;
  /** 未送信の最新 `UpdateShapeLayer(preview)` 単一スロット（図形ハンドル・ベクターペン・L4 図形スライダー用。M25 段 6）。 */
  pendingShapePreview: { step: EditStepDto; gen: number } | null;
  /** 図形仮更新を含む要求が飛行中か。 */
  shapePreviewInFlight: boolean;
  /** 飛行中の図形仮更新要求の通し番号。 */
  shapePreviewFlyingSeq: number | null;
  /** 図形仮更新世代（確定・取消・別手で単調増加）。 */
  shapePreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ図形仮更新を送ったか。 */
  shapeHasPreviewed: boolean;
  /** 図形仮更新が 1 回以上 `RequestQueue` へ直接投入されたか。 */
  shapeQueuedDirect: boolean;
  /** L4 図形・カプセル欄で未封印の `merge` があるか。 */
  shapeMergePending: boolean;
  /** 未送信の最新 `SetLayerEffects(preview)` 単一スロット（L4 効果スライダー用。M25 段 6）。 */
  pendingEffectsPreview: { step: EditStepDto; gen: number } | null;
  /** 効果仮更新を含む要求が飛行中か。 */
  effectsPreviewInFlight: boolean;
  /** 飛行中の効果仮更新要求の通し番号。 */
  effectsPreviewFlyingSeq: number | null;
  /** 効果仮更新世代（確定・取消・別手で単調増加）。 */
  effectsPreviewGen: number;
  /** 現セッションで 1 回以上 Rust へ効果仮更新を送ったか。 */
  effectsHasPreviewed: boolean;
  /** 効果仮更新が 1 回以上 `RequestQueue` へ直接投入されたか。 */
  effectsQueuedDirect: boolean;
  /** L4 効果欄で未封印の `merge` があるか。 */
  effectsMergePending: boolean;
  /** 機械学習推論の単調通し番号（遅延応答・再オープン後の旧応答破棄用。M26 段 4）。 */
  mlSeq: number;
  /** 利用者が明示キャンセルした ML 推論の通し番号。 */
  mlCanceledSeq: number;
  /** 現在実行中の ML 推論が紐づくセッション（閉鎖・切替時の `edit_cancel_ml` 用）。 */
  activeMlSession: string | null;
  /** ステージトーストの自動消去タイマー。 */
  stageToastTimer: ReturnType<typeof setTimeout> | null;
}

/** 未送信の待機プレビューを破棄し、予約済み旧ランナーを世代無効化する（C3・R2-M2）。 */
function dropPendingPreview(img: ImageRuntime): void {
  img.previewRunnerGen++;
  img.previewScheduled = false;
  if (!img.pendingPreview) return;
  const dropped = img.pendingPreview;
  img.pendingPreview = null;
  dropped.resolve(null);
}

/** 内部直列化キューへ積む（待機プレビューの破棄や世代更新は呼び出し側で制御する）。 */
function enqueueSerialRaw<R>(img: ImageRuntime, fn: () => Promise<R>): Promise<R> {
  const prev = img.serialTail;
  const next = prev ? prev.then(fn, fn) : fn();
  const done = next.then(
    () => {
      if (img.serialTail === done) img.serialTail = null;
    },
    () => {
      if (img.serialTail === done) img.serialTail = null;
    },
  );
  img.serialTail = done;
  return next;
}

/**
 * 確定選択操作と `RequestQueue` の IPC を単一 FIFO チェーンへ直列化する（空なら同期発火）。
 * `supersedePreview` が真のときは未送信の待機プレビューを即破棄し世代を進めて、
 * 送信済み in-flight プレビューの完了後に確定操作を送ることで Rust への到達順逆転を防ぐ（C3）。
 */
function enqueueSerial<R>(
  img: ImageRuntime,
  fn: () => Promise<R>,
  supersedePreview = true,
): Promise<R> {
  if (supersedePreview) {
    img.selectionSeq++;
    dropPendingPreview(img);
  }
  return enqueueSerialRaw(img, fn);
}

/** ポインタドラッグ中の選択仮描画か（多角形のクリック待ちは含まない）。 */
export function isDraggingSelectionDraft(draft: SelectionDraft | null): boolean {
  return draft !== null && draft.kind !== 'polygon';
}

let current: ImageRuntime | null = null;
/** スポイトの問い合わせの番号（最後にクリックした画素の応えだけを使う）。 */
let sampleSeq = 0;
/** 出力ヒストグラムの問い合わせの番号（ノード入力用とは完全に独立。M3）。 */
let outputHistSeq = 0;
/** ノード入力ヒストグラムの問い合わせの番号（出力用とは完全に独立。M3）。 */
let nodeHistSeq = 0;
/** 比較表示の問い合わせの番号（`RequestQueue` とは完全に独立。C1/C2）。 */
let compareSeq = 0;
/** 確定済みマスクのキャンバス覆い表示問い合わせ番号（M21 段 6）。 */
let nodeMaskSeq = 0;
/** supersede (`null`) 時の短い自動再試行タイマー（最大 3 回）。 */
let outputHistTimer: ReturnType<typeof setTimeout> | null = null;
let nodeHistTimer: ReturnType<typeof setTimeout> | null = null;
/** 同一 (rev, frame, node) の重複送信防止。 */
let nodeHistInFlight: { rev: number; frame: number; node: number } | null = null;

const HIST_RETRY_MAX = 3;
const HIST_RETRY_MS = 120;

function clearOutputHistTimer(): void {
  if (outputHistTimer !== null) {
    clearTimeout(outputHistTimer);
    outputHistTimer = null;
  }
}

function clearNodeHistTimer(): void {
  if (nodeHistTimer !== null) {
    clearTimeout(nodeHistTimer);
    nodeHistTimer = null;
  }
}

/** タイルの形式の自己点検（dev。VITE_KURA_CHECK=1 のときだけ読み込む）。 */
let tileCheckHook: ((controller: CanvasController, session: string) => void) | null = null;

// 通常のビルドでは import.meta.env.VITE_KURA_CHECK が undefined に置き換わり、この枝ごと消える
if (import.meta.env.VITE_KURA_CHECK === '1') {
  void import('../../../dev/tileCheck').then(
    (m) => {
      tileCheckHook = m.checkTiles;
    },
    () => undefined,
  );
}

/** 今のキャンバスの制御（開いていなければ null）。 */
export function editorController(): CanvasController | null {
  return current?.controller ?? null;
}

/** 今のエディタの画像の持ち物（核が閉じた・開き直したあとは null）。 */
function live(): ImageRuntime | null {
  return current?.ctx.current() ? current : null;
}

/** 開いていて手を送れる画像の持ち物（セッションがまだなら null）。 */
function opened(): ImageRuntime | null {
  const img = live();
  return img?.ctx.session() ? img : null;
}

function setInfo(info: ControllerInfo): void {
  useImageStore.setState({
    zoom: info.zoom,
    ready: info.ready,
    // 仮の絵を置く矩形は、絵が出そろうまでだけ要る
    imageRect: info.ready ? null : info.imageRect,
  });
}

/** 今の出力の大きさ（足す操作の既定値に使う）。 */
function outputSize(): Bounds | null {
  const v = useImageStore.getState().view;
  return v ? { w: v.fullWidth, h: v.fullHeight } : null;
}

/** 画像のアダプタを作る。 */
function createImageAdapter(
  item: ItemSummaryDto,
  ctx: EditorAdapterContext<ImageStepTag>,
): EditorAdapter<ImageStepTag> {
  // パレットの番号は画像ごとに意味が違うので、開くたびに捨てる（スポイトで拾い直す）
  useToolStore.getState().forgetPaletteIndexes();
  const controller = new CanvasController({
    draw: drawScene,
    onInfo: (info) => {
      if (ctx.current()) setInfo(info);
    },
    onIdle: (viewport) => {
      if (!ctx.current()) return;
      if (useImageStore.getState().compare) {
        img.compareDirtyMainView = true;
        void refreshCompareView();
      } else {
        ctx.requestView(viewport);
      }
    },
  });
  const img: ImageRuntime = {
    ctx,
    controller,
    checked: false,
    patch: {},
    wantHistogram: false,
    compareDirtyMainView: false,
    serialTail: null,
    pendingPreview: null,
    previewScheduled: false,
    previewRunnerGen: 0,
    selectionSeq: 0,
    lastSelectionScale: null,
    pendingPaintTarget: null,
    pendingGradientTarget: null,
    activeRetouch: null,
    finishingRetouch: null,
    deferredBatches: [],
    deferredInFlight: false,
    deferredActiveGateId: null,
    deferredGateSeq: 0,
    deferredFlyingBySeq: new Map(),
    retouchFlyingBySeq: new Map(),
    retouchStreamGen: 0,
    cropPreviewGen: 0,
    activeCropPreviewGen: null,
    cropPreviewConfirmedGen: null,
    cropPreviewFlyingBySeq: new Map(),
    lastResultSeq: 0,
    pendingTransformPreview: null,
    transformPreviewInFlight: false,
    transformPreviewFlyingSeq: null,
    transformPreviewGen: 0,
    transformHasPreviewed: false,
    transformMergePending: false,
    transformCommitSeq: 0,
    transformCommitFlying: null,
    pendingFreeTransformPreview: null,
    freeTransformPreviewInFlight: false,
    freeTransformPreviewFlyingSeq: null,
    freeTransformPreviewGen: 0,
    freeTransformHasPreviewed: false,
    freeTransformQueuedDirect: false,
    pendingPerspectivePreview: null,
    perspectivePreviewInFlight: false,
    perspectivePreviewFlyingSeq: null,
    perspectivePreviewGen: 0,
    perspectiveHasPreviewed: false,
    perspectiveQueuedDirect: false,
    perspectiveUnwarpedGen: 0,
    activePerspectiveUnwarped: null,
    perspectiveUnwarpedConfirmed: null,
    perspectiveUnwarpedFlyingBySeq: new Map(),
    prevCommittedSpaceReset: false,
    spaceResetToastShown: false,
    itemId: null,
    assetSettingsPromise: null,
    pendingBlendPreview: null,
    blendPreviewInFlight: false,
    blendPreviewFlyingSeq: null,
    blendPreviewGen: 0,
    blendHasPreviewed: false,
    blendMergePending: false,
    rightTabInitialized: false,
    openFloatingOnCreated: null,
    pendingTextPreview: null,
    textPreviewInFlight: false,
    textPreviewFlyingSeq: null,
    textPreviewGen: 0,
    textHasPreviewed: false,
    textQueuedDirect: false,
    textMergePending: false,
    pendingShapePreview: null,
    shapePreviewInFlight: false,
    shapePreviewFlyingSeq: null,
    shapePreviewGen: 0,
    shapeHasPreviewed: false,
    shapeQueuedDirect: false,
    shapeMergePending: false,
    pendingEffectsPreview: null,
    effectsPreviewInFlight: false,
    effectsPreviewFlyingSeq: null,
    effectsPreviewGen: 0,
    effectsHasPreviewed: false,
    effectsQueuedDirect: false,
    effectsMergePending: false,
    mlSeq: 0,
    mlCanceledSeq: 0,
    activeMlSession: null,
    stageToastTimer: null,
  };
  current = img;
  // M2：右パネル切替（⌘I 情報パネル）・選択外れ・対象ノード消滅・下流幾何付与で L4 編集面／確定マスク筆編集／覆い表示を確実に解除する
  const unsubEditor = useEditorStore.subscribe((st, prev) => {
    if (live() !== img) return;
    if (st.panel !== 'ops') {
      if (useImageStore.getState().floatingEditor) closeFloatingEditor();
      if (useImageStore.getState().maskPaintMode) stopMaskPaintMode();
      if (useImageStore.getState().nodeMaskOverlay) clearNodeMaskOverlay();
      return;
    }
    if (st.selected === prev.selected && st.doc === prev.doc) return;
    const imgSt = useImageStore.getState();
    if (!imgSt.maskPaintMode && !imgSt.nodeMaskOverlay) return;
    const owner = activeMaskOwnerId(imgSt, st.doc);
    if (
      imgSt.maskPaintMode &&
      (imgSt.maskPaintMode.node !== owner ||
        !nodeStillHasMask(imgSt.view?.layers, st.doc, imgSt.maskPaintMode.node) ||
        hasDownstreamGeometryForMaskNode(imgSt.view?.layers, st.doc, imgSt.maskPaintMode.node))
    ) {
      stopMaskPaintMode();
    }
    const after = useImageStore.getState();
    if (
      after.nodeMaskOverlay &&
      (after.nodeMaskOverlay.node !== owner ||
        !nodeStillHasMask(after.view?.layers, st.doc, after.nodeMaskOverlay.node) ||
        hasDownstreamGeometryForMaskNode(after.view?.layers, st.doc, after.nodeMaskOverlay.node))
    ) {
      clearNodeMaskOverlay();
    }
  });
  return {
    unifiedHistory: true,
    runSerialized: (fn, options) => enqueueSerial(img, fn, options?.supersedePreview ?? true),
    begin() {
      useImageStore.setState(initialState(item.pixelArt));
      // 開く前の大きさ（仮の絵を置く矩形を出す。開いたら元の大きさで置き直す）
      if (item.width && item.height) {
        controller.setImage({ w: item.width, h: item.height, pixelArt: item.pixelArt });
      }
    },
    initialViewport: () => guessViewport(item),
    opened(opened) {
      controller.setSession(opened.session);
      controller.setImage({
        w: opened.source.width,
        h: opened.source.height,
        pixelArt: opened.pixelArt,
      });
      useImageStore.setState({
        pixelArt: opened.pixelArt,
        rightTab: opened.layersUnfolded ? 'layers' : 'ops',
      });
      useToolStore
        .getState()
        .applyDefaultBrushForImage(opened.pixelArt, opened.source.format ?? null);
      if (opened.layersUnfolded) {
        img.rightTabInitialized = true;
      }
      img.itemId = item.id;
    },
    viewport: () => controller.viewport(),
    sent(req) {
      const retouchTags: { gen: number; phase: 'chunk' | 'finish' }[] = [];
      let gateId: number | null = null;
      req.steps.forEach((s, i) => {
        if (s.tag?.kind === 'overlay') {
          controller.strokeSent(s.tag.pending, req.seq, i);
          if (s.tag.gateId !== undefined) gateId = s.tag.gateId;
        } else if (s.tag?.kind === 'retouchStream') {
          const { gen, phase } = s.tag;
          if (!retouchTags.some((t) => t.gen === gen && t.phase === phase)) {
            retouchTags.push({ gen, phase });
          }
        } else if (s.tag?.kind === 'cropPreview') {
          img.cropPreviewFlyingBySeq.set(req.seq, s.tag.gen);
          if (s.tag.gateId !== undefined) gateId = s.tag.gateId;
        } else if (s.tag?.kind === 'freeTransformPreview') {
          if (s.tag.gen === img.freeTransformPreviewGen) {
            img.freeTransformPreviewInFlight = true;
            img.freeTransformPreviewFlyingSeq = req.seq;
            img.freeTransformQueuedDirect = true;
          }
          if (s.tag.gateId !== undefined) gateId = s.tag.gateId;
        } else if (s.tag?.kind === 'perspectivePreview') {
          if (s.tag.unwarpedGen !== undefined) {
            img.perspectiveUnwarpedFlyingBySeq.set(req.seq, s.tag.unwarpedGen);
          }
          if (s.tag.gen === img.perspectivePreviewGen && s.step.type !== 'cancelPreview') {
            img.perspectivePreviewInFlight = true;
            img.perspectivePreviewFlyingSeq = req.seq;
            img.perspectiveQueuedDirect = true;
          }
          if (s.tag.gateId !== undefined) gateId = s.tag.gateId;
        } else if (s.tag?.kind === 'textPreview') {
          if (s.tag.gen === img.textPreviewGen) {
            img.textPreviewInFlight = true;
            img.textPreviewFlyingSeq = req.seq;
            img.textQueuedDirect = true;
          }
          if (s.tag.gateId !== undefined) gateId = s.tag.gateId;
        } else if (s.tag?.kind === 'shapePreview') {
          if (s.tag.gen === img.shapePreviewGen) {
            img.shapePreviewInFlight = true;
            img.shapePreviewFlyingSeq = req.seq;
            img.shapeQueuedDirect = true;
          }
          if (s.tag.gateId !== undefined) gateId = s.tag.gateId;
        } else if (s.tag?.kind === 'effectsPreview') {
          if (s.tag.gen === img.effectsPreviewGen) {
            img.effectsPreviewInFlight = true;
            img.effectsPreviewFlyingSeq = req.seq;
            img.effectsQueuedDirect = true;
          }
          if (s.tag.gateId !== undefined) gateId = s.tag.gateId;
        } else if (s.tag?.kind === 'deferredGate') {
          gateId = s.tag.gateId;
        }
      });
      if (retouchTags.length > 0) {
        img.retouchFlyingBySeq.set(req.seq, retouchTags);
      }
      if (gateId !== null) {
        img.deferredFlyingBySeq.set(req.seq, gateId);
      }
      if (
        req.steps.some(
          (s) => s.step.type === 'setLayerTransform' && s.step.commitMode === 'preview',
        )
      ) {
        img.transformPreviewInFlight = true;
        img.transformPreviewFlyingSeq = req.seq;
      }
      if (
        req.steps.some(
          (s) => s.step.type === 'setLayerTransform' && s.step.commitMode !== 'preview',
        )
      ) {
        img.transformCommitFlying = { reqSeq: req.seq, commitSeq: img.transformCommitSeq };
      }
      if (
        req.steps.some((s) => s.step.type === 'setLayerBlend' && s.step.commitMode === 'preview')
      ) {
        img.blendPreviewInFlight = true;
        img.blendPreviewFlyingSeq = req.seq;
      }
    },
    onRejected(seq, index) {
      controller.onRejected(seq, index);
      const retouchTags = img.retouchFlyingBySeq.get(seq);
      if (retouchTags) {
        img.retouchFlyingBySeq.delete(seq);
        for (const tag of retouchTags) {
          handleRetouchError(img, tag, 'rejected');
        }
      }
      const gateId = img.deferredFlyingBySeq.get(seq);
      if (gateId !== undefined) {
        img.deferredFlyingBySeq.delete(seq);
        completeDeferredGateBatch(img, gateId);
      }
      if (img.freeTransformPreviewFlyingSeq !== null && seq >= img.freeTransformPreviewFlyingSeq) {
        img.freeTransformPreviewInFlight = false;
        img.freeTransformPreviewFlyingSeq = null;
        flushFreeTransformPreview(img);
      }
      if (img.perspectivePreviewFlyingSeq !== null && seq >= img.perspectivePreviewFlyingSeq) {
        img.perspectivePreviewInFlight = false;
        img.perspectivePreviewFlyingSeq = null;
        flushPerspectivePreview(img);
      }
      if (img.textPreviewFlyingSeq !== null && seq >= img.textPreviewFlyingSeq) {
        img.textPreviewInFlight = false;
        img.textPreviewFlyingSeq = null;
        flushTextPreview(img);
      }
      if (img.shapePreviewFlyingSeq !== null && seq >= img.shapePreviewFlyingSeq) {
        img.shapePreviewInFlight = false;
        img.shapePreviewFlyingSeq = null;
        flushShapePreview(img);
      }
      if (img.effectsPreviewFlyingSeq !== null && seq >= img.effectsPreviewFlyingSeq) {
        img.effectsPreviewInFlight = false;
        img.effectsPreviewFlyingSeq = null;
        flushEffectsPreview(img);
      }
      const perspUGen = img.perspectiveUnwarpedFlyingBySeq.get(seq);
      if (perspUGen !== undefined) {
        img.perspectiveUnwarpedFlyingBySeq.delete(seq);
        if (img.activePerspectiveUnwarped?.gen === perspUGen) {
          img.activePerspectiveUnwarped = null;
          img.perspectiveUnwarpedConfirmed = null;
          const persp = useImageStore.getState().perspective;
          if (persp?.mode === 'quad' && persp.quadBounds === null) {
            img.patch.perspective = null;
            const tools = useToolStore.getState();
            if (tools.tool === 'perspective') tools.setTool(persp.returnTool);
            clearPerspectivePreviewOnRust(img);
          }
        }
      }
      if (img.transformCommitFlying && seq >= img.transformCommitFlying.reqSeq) {
        const finished = img.transformCommitFlying;
        img.transformCommitFlying = null;
        if (finished.commitSeq === img.transformCommitSeq) {
          img.patch.pendingTransformRect = null;
        }
      }
      // 切り抜く前の画像を表示する仮の値「自身」が断られたときだけ切り抜きをやめる
      // （先行バッチや保留前段の reject で保留中 startCrop を誤破棄して Rust provisional を孤立させない。R3-C1）
      const cropGen = img.cropPreviewFlyingBySeq.get(seq);
      if (cropGen !== undefined) {
        img.cropPreviewFlyingBySeq.delete(seq);
        if (cropGen === img.activeCropPreviewGen) {
          img.activeCropPreviewGen = null;
          img.cropPreviewConfirmedGen = null;
          const crop = useImageStore.getState().crop;
          if (crop?.previewed && crop.bounds === null) {
            img.patch.crop = null;
            const tools = useToolStore.getState();
            if (tools.tool === 'crop') tools.setTool(crop.returnTool);
          }
        }
      }
    },
    applyView(view, info) {
      if (view.type !== 'image') return;
      const requested = info.viewport.type === 'image' ? info.viewport : controller.viewport();
      controller.applyView(view, info.seq, requested);
      if (!useImageStore.getState().compare) img.compareDirtyMainView = false;
      const s = useImageStore.getState();
      const summary = summarizeView(view);
      img.patch.view = summary;
      const nextSelectedLayer = resolveSelectedLayerId(
        summary.layers,
        s.selectedLayerId,
        info.created,
        s.backgroundSelected,
      );
      const validIds = new Set(summary.layers?.layers.map((l) => l.id) ?? []);
      if (
        s.backgroundSelected &&
        (nextSelectedLayer !== null || !isLayerDocument(summary.layers))
      ) {
        img.patch.backgroundSelected = false;
      }
      // 初回表示：PSD 展開または既に非 standalone のレイヤー構造を持つ文書は自動で「レイヤー」タブから始める（design.md L179）
      if (!img.rightTabInitialized) {
        img.rightTabInitialized = true;
        if (
          !isMultiFrameImage(summary, useEditorStore.getState().source) &&
          (useEditorStore.getState().layersUnfolded || isLayerDocument(summary.layers))
        ) {
          img.patch.rightTab = 'layers';
        }
      }
      if (isMultiFrameImage(summary, useEditorStore.getState().source)) {
        if (s.rightTab !== 'ops') img.patch.rightTab = 'ops';
        if (s.floatingEditor !== null) img.patch.floatingEditor = null;
        if (s.freeTransform !== null) cancelFreeTransform();
        if (s.perspective !== null) cancelPerspective();
        if (s.textEdit !== null) cancelTextEdit();
        if (s.textDragBox !== null) img.patch.textDragBox = null;
        if (s.shapeCreateDraft !== null) img.patch.shapeCreateDraft = null;
        if (s.shapeHandleDraft !== null) {
          clearShapePreviewRuntime(img, true);
          img.patch.shapeHandleDraft = null;
        }
        if (s.penCreateDraft !== null) img.patch.penCreateDraft = null;
        if (s.penHandleDraft !== null) {
          clearShapePreviewRuntime(img, true);
          img.patch.penHandleDraft = null;
        }
        if (s.penSelection !== null) img.patch.penSelection = null;
      }
      if (s.shapeHandleDraft) {
        const editedShape = findLayer(summary.layers, s.shapeHandleDraft.layerId);
        if (
          !editedShape ||
          editedShape.kind !== 'shape' ||
          hasVectorCanvasTransform(summary.layers, editedShape) ||
          (summary.layers && isEffectivelyLocked(summary.layers, editedShape))
        ) {
          clearShapePreviewRuntime(img, false);
          img.patch.shapeHandleDraft = null;
        }
      }
      if (s.penHandleDraft) {
        const editedPen = findLayer(summary.layers, s.penHandleDraft.layerId);
        if (
          !editedPen ||
          editedPen.kind !== 'shape' ||
          hasVectorCanvasTransform(summary.layers, editedPen) ||
          (summary.layers && isEffectivelyLocked(summary.layers, editedPen))
        ) {
          clearShapePreviewRuntime(img, false);
          img.patch.penHandleDraft = null;
        }
      }
      if (s.penCreateDraft?.targetLayerId != null) {
        const targetPen = findLayer(summary.layers, s.penCreateDraft.targetLayerId);
        if (
          !targetPen ||
          targetPen.kind !== 'shape' ||
          hasVectorCanvasTransform(summary.layers, targetPen) ||
          (summary.layers && isEffectivelyLocked(summary.layers, targetPen))
        ) {
          img.patch.penCreateDraft = null;
        }
      }
      if (s.penSelection && s.penSelection.layerId !== null) {
        const selPen = findLayer(summary.layers, s.penSelection.layerId);
        if (
          !selPen ||
          selPen.kind !== 'shape' ||
          selPen.shapeNode == null ||
          hasVectorCanvasTransform(summary.layers, selPen) ||
          (summary.layers && isEffectivelyLocked(summary.layers, selPen))
        ) {
          img.patch.penSelection = null;
        }
      }
      if (s.textEdit && s.textEdit.layerId !== null) {
        const editedLayer = findLayer(summary.layers, s.textEdit.layerId);
        if (
          !editedLayer ||
          !validIds.has(s.textEdit.layerId) ||
          (summary.layers && isEffectivelyLocked(summary.layers, editedLayer))
        ) {
          textEditSessionToken++;
          img.textPreviewGen++;
          img.pendingTextPreview = null;
          img.textPreviewInFlight = false;
          img.textPreviewFlyingSeq = null;
          img.textHasPreviewed = false;
          img.textQueuedDirect = false;
          img.patch.textEdit = null;
        }
      }
      // SpaceMap::Reset 2 層通知（M24 段 6）：
      // 通常画像・非 reset 編集では不要な getAsset IPC を一切発火させず、初めて spaceReset === true になった時点で
      // 1 回だけ DB 素材設定（格子・ピボット）を遅延取得する。トーストはプレビュー中・起動直後既存下書きでは出さず、
      // 確定手で false → true へ初遷移かつ素材設定／メタデータ消失があるときのみ 1 回通知する。
      const isReset = Boolean(summary.spaceReset);
      if (isReset && !img.assetSettingsPromise && img.itemId !== null) {
        const targetId = img.itemId;
        img.assetSettingsPromise = Promise.resolve()
          .then(() => getAsset(targetId))
          .then((res) => {
            const has = Boolean(res.settings.grid || res.settings.pivot);
            if (live() === img) useImageStore.setState({ hasAssetSettings: has });
            return has;
          })
          .catch(() => {
            if (live() === img) useImageStore.setState({ hasAssetSettings: false });
            return false;
          });
      }
      if (info.seq === 0) {
        img.prevCommittedSpaceReset = isReset;
      } else if (!info.provisional) {
        if (isReset && !img.prevCommittedSpaceReset && !img.spaceResetToastShown) {
          const hasMetaDrop = view.warnings.some((w) => w.code === 'metadataDropped');
          const hasDb = s.hasAssetSettings;
          if (hasMetaDrop || hasDb === true) {
            img.spaceResetToastShown = true;
            notify(t.transform.spaceResetToast);
          } else if (hasDb === null && img.assetSettingsPromise) {
            void img.assetSettingsPromise.then((has) => {
              if (
                live() === img &&
                has &&
                !img.spaceResetToastShown &&
                img.prevCommittedSpaceReset
              ) {
                img.spaceResetToastShown = true;
                notify(t.transform.spaceResetToast);
              }
            });
          }
        }
        img.prevCommittedSpaceReset = isReset;
      }
      if (nextSelectedLayer !== s.selectedLayerId) {
        img.patch.selectedLayerId = nextSelectedLayer;
        img.patch.selectedLayerIds = nextSelectedLayer !== null ? [nextSelectedLayer] : [];
        img.patch.pendingTransformRect = null;
      } else {
        const pruned = s.selectedLayerIds.filter((id) => validIds.has(id));
        if (nextSelectedLayer !== null && !pruned.includes(nextSelectedLayer)) {
          pruned.push(nextSelectedLayer);
        }
        if (
          pruned.length !== s.selectedLayerIds.length ||
          pruned.some((id, i) => id !== s.selectedLayerIds[i])
        ) {
          img.patch.selectedLayerIds = pruned;
        }
      }
      const prunedCollapsed = s.collapsedLayerGroups.filter((id) => validIds.has(id));
      if (prunedCollapsed.length !== s.collapsedLayerGroups.length) {
        img.patch.collapsedLayerGroups = prunedCollapsed;
      }
      // 案 L4 フローティング編集面の対象レイヤー同期（削除・マスク削除・新規調整／マスク作成直後の自動オープン）
      const pendingFloat = img.openFloatingOnCreated;
      if (
        pendingFloat !== null &&
        img.finishingRetouch === null &&
        info.created &&
        info.created.length > 0 &&
        nextSelectedLayer !== null
      ) {
        img.openFloatingOnCreated = null;
        const createdLayer = findLayer(summary.layers, nextSelectedLayer);
        if (createdLayer) {
          const tabs = availableFloatingTabs(createdLayer);
          const wantTab = tabs.includes(pendingFloat) ? pendingFloat : (tabs[0] ?? null);
          if (wantTab !== null) {
            img.patch.floatingEditor = { layerId: createdLayer.id, tab: wantTab };
            if (wantTab === 'adjust' && createdLayer.opNode !== null) {
              useEditorStore.setState({ selected: createdLayer.opNode, selectedBy: 'created' });
            }
          }
        }
      } else if (s.floatingEditor !== null) {
        const targetLayer = findLayer(summary.layers, s.floatingEditor.layerId);
        if (!targetLayer) {
          img.patch.floatingEditor = null;
        } else {
          const tabs = availableFloatingTabs(targetLayer);
          if (!tabs.includes(s.floatingEditor.tab)) {
            const fallback =
              targetLayer.kind === 'adjustment' && tabs.includes('adjust')
                ? 'adjust'
                : targetLayer.kind === 'text' && tabs.includes('text')
                  ? 'text'
                  : targetLayer.kind === 'shape' && tabs.includes('shape')
                    ? 'shape'
                    : targetLayer.hasMask && tabs.includes('mask')
                      ? 'mask'
                      : null;
            img.patch.floatingEditor = fallback ? { layerId: targetLayer.id, tab: fallback } : null;
          }
        }
      }
      // レイヤーマスク削除／Undo により対象レイヤーの `hasMask` が消えた場合は即座に筆編集・覆いを終了する（M2）
      const docNow = useEditorStore.getState().doc;
      if (s.maskPaintMode && !nodeStillHasMask(summary.layers, docNow, s.maskPaintMode.node)) {
        stopMaskPaintMode();
      }
      if (s.nodeMaskOverlay && !nodeStillHasMask(summary.layers, docNow, s.nodeMaskOverlay.node)) {
        clearNodeMaskOverlay();
      }
      if (summary.frames.length > 0 && s.frame >= summary.frames.length) {
        img.patch.frame = 0;
        controller.setFrame(0);
      }
      // 前に選んだ消しゴム・選択・移動・M23 道具が現在のターゲット画素形式／複数コマに合わなければ安全な既定ブラシへ戻す
      const tools = useToolStore.getState();
      const targetFmt = targetPixelFormat(summary, nextSelectedLayer);
      const fallbackBrush = defaultBrushFor(s.pixelArt, targetFmt);
      if (tools.tool === 'eraser' && !canUseEraser(summary, nextSelectedLayer)) {
        tools.setTool(fallbackBrush);
      } else if (
        isMultiFrameUnsupportedTool(tools.tool) &&
        isMultiFrameImage(summary, useEditorStore.getState().source)
      ) {
        tools.setTool(fallbackBrush);
      } else if (targetFmt === 'indexed8' && isIndexed8UnsupportedTool(tools.tool)) {
        tools.setTool('pen');
      } else if (isGrayFormat(targetFmt) && tools.tool === 'sponge') {
        tools.setTool(fallbackBrush);
      }
      // 筆で選ぶのまま開いたときは覆い表示を自動でオンにする
      if (
        useToolStore.getState().tool === 'selectBrush' &&
        !s.maskOverlay &&
        !isMultiFrameImage(summary, useEditorStore.getState().source)
      ) {
        img.patch.maskOverlay = true;
        img.patch.maskOverlayAuto = true;
      }
      // 切り抜きの枠：その操作の入力（仮に無効にした結果）を表示し終えたら、その大きさで枠を置く
      // （`previewed` 時は `startCrop` 自身の `cropPreview` タグ応答またはその `superseded` 後続 `view` でのみ確定する。R3-C1）
      const crop = s.crop;
      if (crop && crop.bounds === null) {
        const cropMatchesOwnPreview =
          info.provisional &&
          img.activeCropPreviewGen !== null &&
          (img.cropPreviewFlyingBySeq.get(info.seq) === img.activeCropPreviewGen ||
            img.cropPreviewConfirmedGen === img.activeCropPreviewGen);
        if (!crop.previewed || cropMatchesOwnPreview) {
          const bounds = { w: summary.fullWidth, h: summary.fullHeight };
          img.patch.crop = { ...crop, bounds, rect: clampCrop(crop.rect, bounds) };
          if (cropMatchesOwnPreview) {
            img.activeCropPreviewGen = null;
            img.cropPreviewConfirmedGen = null;
          }
        }
      }
      // 遠近の補正（`quad`）：未変形入力表示リクエストの応答が届いた時点で正確な未変形寸法を確定する（C1）
      const persp = s.perspective;
      if (persp && persp.mode === 'quad' && persp.quadBounds === null) {
        const activeU = img.activePerspectiveUnwarped;
        const flyingUGen = img.perspectiveUnwarpedFlyingBySeq.get(info.seq);
        const confirmedU = img.perspectiveUnwarpedConfirmed;
        const matchedU =
          activeU !== null &&
          info.provisional === activeU.expectProvisional &&
          (flyingUGen === activeU.gen || confirmedU?.gen === activeU.gen);
        if (matchedU) {
          img.patch.perspective = {
            ...persp,
            quadBounds: { w: summary.fullWidth, h: summary.fullHeight },
          };
          img.activePerspectiveUnwarped = null;
          img.perspectiveUnwarpedConfirmed = null;
        }
      }
      const session = ctx.session();
      if (!img.checked && session && tileCheckHook) {
        img.checked = true;
        tileCheckHook(controller, session);
      }
      // 操作停止後かつ確定済み表示のときだけ、裏で表示用ヒストグラムを取り直す（M19 段 5）
      img.wantHistogram = !requested.interacting && !info.provisional;
    },
    applySelection(selection, info) {
      img.lastResultSeq = Math.max(img.lastResultSeq, info.seq);
      // `stepEdit` / `viewEdit` は `serialTail` で直列化済みのため応答の `selection` を同期する
      // （先行プレビューの破棄は `stepEdit` 登録時の `enqueueSerial(..., true)` で完了済み。R2-M1）
      img.patch.selection = selection;
      if (!selection?.active) {
        img.patch.colorRangeLive = false;
      }
    },
    onFailed(seq) {
      controller.onFailed(seq);
      img.lastResultSeq = Math.max(img.lastResultSeq, seq);
      if (img.transformPreviewFlyingSeq !== null && seq >= img.transformPreviewFlyingSeq) {
        img.transformPreviewInFlight = false;
        img.transformPreviewFlyingSeq = null;
        flushTransformPreview(img);
      }
      if (img.blendPreviewFlyingSeq !== null && seq >= img.blendPreviewFlyingSeq) {
        img.blendPreviewInFlight = false;
        img.blendPreviewFlyingSeq = null;
        flushBlendPreview(img);
      }
      const retouchTags = img.retouchFlyingBySeq.get(seq);
      if (retouchTags) {
        img.retouchFlyingBySeq.delete(seq);
        for (const tag of retouchTags) {
          handleRetouchError(img, tag, 'failed');
        }
      }
      const cropGen = img.cropPreviewFlyingBySeq.get(seq);
      if (cropGen !== undefined) {
        img.cropPreviewFlyingBySeq.delete(seq);
        if (cropGen === img.activeCropPreviewGen) {
          img.activeCropPreviewGen = null;
          img.cropPreviewConfirmedGen = null;
        }
      }
      const gateId = img.deferredFlyingBySeq.get(seq);
      if (gateId !== undefined) {
        img.deferredFlyingBySeq.delete(seq);
        completeDeferredGateBatch(img, gateId);
      }
      if (img.freeTransformPreviewFlyingSeq !== null && seq >= img.freeTransformPreviewFlyingSeq) {
        img.freeTransformPreviewInFlight = false;
        img.freeTransformPreviewFlyingSeq = null;
        flushFreeTransformPreview(img);
      }
      if (img.perspectivePreviewFlyingSeq !== null && seq >= img.perspectivePreviewFlyingSeq) {
        img.perspectivePreviewInFlight = false;
        img.perspectivePreviewFlyingSeq = null;
        flushPerspectivePreview(img);
      }
      if (img.textPreviewFlyingSeq !== null && seq >= img.textPreviewFlyingSeq) {
        img.textPreviewInFlight = false;
        img.textPreviewFlyingSeq = null;
        flushTextPreview(img);
      }
      if (img.shapePreviewFlyingSeq !== null && seq >= img.shapePreviewFlyingSeq) {
        img.shapePreviewInFlight = false;
        img.shapePreviewFlyingSeq = null;
        flushShapePreview(img);
      }
      if (img.effectsPreviewFlyingSeq !== null && seq >= img.effectsPreviewFlyingSeq) {
        img.effectsPreviewInFlight = false;
        img.effectsPreviewFlyingSeq = null;
        flushEffectsPreview(img);
      }
      const perspUGen = img.perspectiveUnwarpedFlyingBySeq.get(seq);
      if (perspUGen !== undefined) {
        img.perspectiveUnwarpedFlyingBySeq.delete(seq);
        if (img.activePerspectiveUnwarped?.gen === perspUGen) {
          img.activePerspectiveUnwarped = null;
          img.perspectiveUnwarpedConfirmed = null;
          const persp = useImageStore.getState().perspective;
          if (persp?.mode === 'quad' && persp.quadBounds === null) {
            useImageStore.setState({ perspective: null });
            const tools = useToolStore.getState();
            if (tools.tool === 'perspective') tools.setTool(persp.returnTool);
            clearPerspectivePreviewOnRust(img);
          }
        }
      }
      if (!isRetouchGateActive(img)) {
        img.openFloatingOnCreated = null;
      }
      if (img.transformCommitFlying && seq >= img.transformCommitFlying.reqSeq) {
        const finished = img.transformCommitFlying;
        img.transformCommitFlying = null;
        const curPending = useImageStore.getState().pendingTransformRect;
        if (curPending && finished.commitSeq === img.transformCommitSeq) {
          useImageStore.setState({ pendingTransformRect: null });
        }
      }
    },
    settle(doc) {
      controller.focus = focusNode(doc);
      const patch = img.patch;
      const wantHist = img.wantHistogram;
      img.patch = {};
      img.wantHistogram = false;
      if (
        patch.view !== undefined &&
        img.transformCommitFlying &&
        img.lastResultSeq >= img.transformCommitFlying.reqSeq
      ) {
        const finished = img.transformCommitFlying;
        img.transformCommitFlying = null;
        const curPending = useImageStore.getState().pendingTransformRect;
        if (
          curPending &&
          finished.commitSeq === img.transformCommitSeq &&
          curPending.seq === img.transformCommitSeq
        ) {
          patch.pendingTransformRect = null;
        }
      }
      if (Object.keys(patch).length > 0) useImageStore.setState(patch);
      if (
        img.transformPreviewFlyingSeq !== null &&
        img.lastResultSeq >= img.transformPreviewFlyingSeq
      ) {
        img.transformPreviewInFlight = false;
        img.transformPreviewFlyingSeq = null;
        flushTransformPreview(img);
      }
      if (
        img.freeTransformPreviewFlyingSeq !== null &&
        img.lastResultSeq >= img.freeTransformPreviewFlyingSeq
      ) {
        img.freeTransformPreviewInFlight = false;
        img.freeTransformPreviewFlyingSeq = null;
        flushFreeTransformPreview(img);
      }
      if (
        img.perspectivePreviewFlyingSeq !== null &&
        img.lastResultSeq >= img.perspectivePreviewFlyingSeq
      ) {
        img.perspectivePreviewInFlight = false;
        img.perspectivePreviewFlyingSeq = null;
        flushPerspectivePreview(img);
      }
      if (img.blendPreviewFlyingSeq !== null && img.lastResultSeq >= img.blendPreviewFlyingSeq) {
        img.blendPreviewInFlight = false;
        img.blendPreviewFlyingSeq = null;
        flushBlendPreview(img);
      }
      if (img.textPreviewFlyingSeq !== null && img.lastResultSeq >= img.textPreviewFlyingSeq) {
        img.textPreviewInFlight = false;
        img.textPreviewFlyingSeq = null;
        flushTextPreview(img);
      }
      if (img.shapePreviewFlyingSeq !== null && img.lastResultSeq >= img.shapePreviewFlyingSeq) {
        img.shapePreviewInFlight = false;
        img.shapePreviewFlyingSeq = null;
        flushShapePreview(img);
      }
      if (
        img.effectsPreviewFlyingSeq !== null &&
        img.lastResultSeq >= img.effectsPreviewFlyingSeq
      ) {
        img.effectsPreviewInFlight = false;
        img.effectsPreviewFlyingSeq = null;
        flushEffectsPreview(img);
      }
      if (img.retouchFlyingBySeq.size > 0) {
        const doneSeqs: number[] = [];
        const doneTags: { gen: number; phase: 'chunk' | 'finish' }[] = [];
        for (const [reqSeq, tags] of img.retouchFlyingBySeq) {
          if (reqSeq <= img.lastResultSeq) {
            doneSeqs.push(reqSeq);
            for (const tag of tags) doneTags.push(tag);
          }
        }
        for (const reqSeq of doneSeqs) img.retouchFlyingBySeq.delete(reqSeq);
        for (const tag of doneTags) handleRetouchSettled(img, tag);
      }
      if (img.cropPreviewFlyingBySeq.size > 0) {
        for (const [reqSeq, cropGen] of [...img.cropPreviewFlyingBySeq.entries()]) {
          if (reqSeq <= img.lastResultSeq) {
            img.cropPreviewFlyingBySeq.delete(reqSeq);
            if (cropGen === img.activeCropPreviewGen) {
              img.cropPreviewConfirmedGen = cropGen;
            }
          }
        }
      }
      if (img.perspectiveUnwarpedFlyingBySeq.size > 0) {
        for (const [reqSeq, uGen] of [...img.perspectiveUnwarpedFlyingBySeq.entries()]) {
          if (reqSeq <= img.lastResultSeq) {
            img.perspectiveUnwarpedFlyingBySeq.delete(reqSeq);
            if (img.activePerspectiveUnwarped?.gen === uGen) {
              img.perspectiveUnwarpedConfirmed = img.activePerspectiveUnwarped;
            }
          }
        }
      }
      if (img.deferredFlyingBySeq.size > 0) {
        const doneGateSeqs: number[] = [];
        const doneGateIds: number[] = [];
        for (const [reqSeq, gateId] of img.deferredFlyingBySeq) {
          if (reqSeq <= img.lastResultSeq) {
            doneGateSeqs.push(reqSeq);
            doneGateIds.push(gateId);
          }
        }
        for (const reqSeq of doneGateSeqs) img.deferredFlyingBySeq.delete(reqSeq);
        for (const gateId of doneGateIds) completeDeferredGateBatch(img, gateId);
      }
      // ズーム段が変わって選択マスクの段とずれていれば裏で選択マスクも最新段へ追従する
      const after = useImageStore.getState();
      if (
        after.selection?.active &&
        !after.selection.empty &&
        after.view !== null &&
        after.view.level !== after.selection.level
      ) {
        const vp = controller.viewport();
        if (img.lastSelectionScale !== vp.scale) {
          void refreshSelectionView();
        }
      }
      if (wantHist) {
        const s = useImageStore.getState();
        const rev = s.view?.rev;
        const frame = s.frame;
        const alreadyHave = s.histogram?.rev === rev && s.histogram?.frame === frame;
        if (s.histogramOpen && rev !== undefined && !alreadyHave) {
          void requestHistogram();
        }
        // トーンカーブ・レベル補正を選択中なら、ノード入力ヒストグラムも独立に更新する（M3）
        const selected = useEditorStore.getState().selected;
        const selOp = selected !== null ? doc.nodes[selected]?.op : null;
        if (
          selected !== null &&
          (selOp === 'adjust.curves' || selOp === 'adjust.levels') &&
          rev !== undefined
        ) {
          const haveNode =
            s.nodeHistogram?.rev === rev &&
            s.nodeHistogram?.frame === frame &&
            s.nodeHistogram?.node === selected;
          if (!haveNode) void requestNodeHistogram(selected);
        }
      }
      // 待機中の WB スポイト対象ノードが消えていたら解除する
      const wb = useImageStore.getState().whiteBalancePick;
      if (wb && !doc.order.includes(wb.node)) cancelWhiteBalancePick();
      // 確定マスク筆編集モード・キャンバス覆い表示の対象ノード消失・下流幾何付与・版更新・段変化を追従する（M21 段 6・M22 段 6）
      const stAfter = useImageStore.getState();
      // Undo 等で doc.nodes のサブパス／ノード数や種別が変わったときに範囲外 penSelection を即時掃除（M25 段 6 M1）
      if (stAfter.penSelection && stAfter.penSelection.layerId !== null) {
        const selPen = findLayer(stAfter.view?.layers, stAfter.penSelection.layerId);
        let penSelValid = false;
        if (
          selPen &&
          selPen.kind === 'shape' &&
          selPen.shapeNode != null &&
          !hasVectorCanvasTransform(stAfter.view?.layers, selPen) &&
          !(stAfter.view?.layers && isEffectivelyLocked(stAfter.view.layers, selPen))
        ) {
          const parsed = parseShapeRenderParams(doc.nodes[selPen.shapeNode]?.params);
          if (parsed.shape.kind === 'path') {
            const sp = parsed.shape.path.subpaths[stAfter.penSelection.subpathIndex];
            if (
              sp &&
              stAfter.penSelection.nodeIndex >= 0 &&
              stAfter.penSelection.nodeIndex < sp.nodes.length
            ) {
              penSelValid = true;
            }
          }
        }
        if (!penSelValid) {
          useImageStore.setState({ penSelection: null });
        }
      }
      if (
        stAfter.maskPaintMode &&
        (!nodeStillHasMask(stAfter.view?.layers, doc, stAfter.maskPaintMode.node) ||
          hasDownstreamGeometryForMaskNode(stAfter.view?.layers, doc, stAfter.maskPaintMode.node))
      ) {
        stopMaskPaintMode();
      }
      const nmo = useImageStore.getState().nodeMaskOverlay;
      if (nmo) {
        if (
          !nodeStillHasMask(stAfter.view?.layers, doc, nmo.node) ||
          hasDownstreamGeometryForMaskNode(stAfter.view?.layers, doc, nmo.node)
        ) {
          ++nodeMaskSeq;
          useImageStore.setState({ nodeMaskOverlay: null });
        } else if (
          stAfter.view !== null &&
          (nmo.view === null ||
            nmo.forViewRev !== stAfter.view.rev ||
            nmo.forViewLevel !== stAfter.view.level)
        ) {
          void requestNodeMaskOverlay(nmo.node);
        }
      }
    },
    beforeSteps() {
      if (useImageStore.getState().crop) cancelCrop();
      if (
        useImageStore.getState().freeTransform !== null ||
        img.freeTransformHasPreviewed ||
        img.pendingFreeTransformPreview !== null
      ) {
        cancelFreeTransform();
      }
      if (
        useImageStore.getState().perspective !== null ||
        img.perspectiveHasPreviewed ||
        img.pendingPerspectivePreview !== null
      ) {
        cancelPerspective();
      }
      if (
        useImageStore.getState().transformDraft !== null ||
        img.transformHasPreviewed ||
        img.pendingTransformPreview !== null
      ) {
        cancelLayerTransformDrag();
      }
      if (img.blendHasPreviewed || img.pendingBlendPreview !== null) {
        cancelLayerBlend();
      }
      if (
        useImageStore.getState().textEdit !== null ||
        img.textHasPreviewed ||
        img.pendingTextPreview !== null
      ) {
        cancelTextEdit();
      }
      if (useImageStore.getState().textDragBox !== null) {
        useImageStore.setState({ textDragBox: null });
      }
      if (useImageStore.getState().shapeCreateDraft !== null) {
        useImageStore.setState({ shapeCreateDraft: null });
      }
      if (
        useImageStore.getState().shapeHandleDraft !== null ||
        img.shapeHasPreviewed ||
        img.pendingShapePreview !== null
      ) {
        cancelShapeHandleDrag();
        cancelLayerShapePreview();
      }
      if (useImageStore.getState().penHandleDraft !== null) {
        cancelPenHandleDrag();
      }
      if (useImageStore.getState().penCreateDraft !== null) {
        useImageStore.setState({ penCreateDraft: null });
      }
      if (img.effectsHasPreviewed || img.pendingEffectsPreview !== null) {
        cancelLayerEffectsPreview();
      }
      img.textMergePending = false;
      img.shapeMergePending = false;
      img.effectsMergePending = false;
      img.blendMergePending = false;
      img.transformMergePending = false;
      img.transformCommitSeq++;
      img.transformCommitFlying = null;
      if (useImageStore.getState().pendingTransformRect !== null) {
        useImageStore.setState({ pendingTransformRect: null });
      }
      if (useImageStore.getState().compare) {
        // 手の送信自体が現在のビューポートで新しい表示を要求するため、ここで二重に requestView しない
        img.compareDirtyMainView = false;
        stopCompare();
      }
      if (useImageStore.getState().whiteBalancePick) {
        useImageStore.setState({ whiteBalancePick: null });
      }
      if (useImageStore.getState().selectionDraft) {
        useImageStore.setState({ selectionDraft: null });
      }
      if (useImageStore.getState().gradientDraft !== null) {
        cancelGradientDrag();
      }
      // 未完了のアクティブドラッグのみ破棄する（既に pointerup 済みの finishingRetouch は FIFO 保留ゲートで順序確定させる。R2-M1）
      if (img.activeRetouch !== null) {
        cancelRetouchStream();
      }
    },
    deferSteps(steps, options) {
      if (!isRetouchGateActive(img)) return false;
      img.deferredBatches.push({
        steps: [...steps],
        options: {
          selectCreated: options?.selectCreated,
          selectCreatedOp: options?.selectCreatedOp,
        },
      });
      return true;
    },
    hasDeferredSteps(pred) {
      // pointerup 直後でまだ commitPreview(step) を送出していない finishingRetouch も未確定の文書手として計上する（R3-M2）
      if (
        img.finishingRetouch !== null &&
        !img.finishingRetouch.finishSent &&
        (!pred || pred({ type: 'commitPreview', mode: 'step' }))
      ) {
        return true;
      }
      if (!pred) return img.deferredBatches.length > 0;
      return img.deferredBatches.some((b) => b.steps.some((s) => pred(s.step)));
    },
    deferredPushCount() {
      // `cancelCrop` / `cancelFreeTransform` / `cancelPerspective` で未送出除去されうる単独プレビューバッチは除外し、確実に `RequestQueue.push` される下界のみ返す（R3-m1）
      let count = 0;
      for (const batch of img.deferredBatches) {
        if (
          !batch.steps.some(
            (s) =>
              s.tag?.kind === 'cropPreview' ||
              s.tag?.kind === 'freeTransformPreview' ||
              s.tag?.kind === 'textPreview' ||
              s.tag?.kind === 'shapePreview' ||
              s.tag?.kind === 'effectsPreview' ||
              (s.tag?.kind === 'perspectivePreview' && s.step.type !== 'cancelPreview'),
          )
        ) {
          count++;
        }
      }
      return count;
    },
    busy: () =>
      useImageStore.getState().mlBusy !== null ||
      controller.drawing ||
      useImageStore.getState().gradientDraft !== null ||
      img.activeRetouch !== null ||
      img.finishingRetouch !== null ||
      isDraggingSelectionDraft(useImageStore.getState().selectionDraft) ||
      useImageStore.getState().transformDraft !== null ||
      useImageStore.getState().freeTransform?.dragSnapshot != null ||
      useImageStore.getState().perspective?.dragSnapshot != null ||
      useImageStore.getState().textEdit?.boxDragSnapshot != null ||
      useImageStore.getState().shapeCreateDraft !== null ||
      useImageStore.getState().shapeHandleDraft !== null ||
      useImageStore.getState().penHandleDraft !== null,
    newParams(desc, atEnd) {
      // 末尾に足すときだけ、今の出力の大きさを既定にする（途中の入力の大きさはフロントでは分からない）。切り抜きの枠を
      // 出している間の表示は切り抜く前の画像なので、切り抜きを始める前の出力の大きさを使う（足すと切り抜きはやめる）
      const crop = useImageStore.getState().crop;
      return defaultParams(desc, atEnd ? (crop ? crop.output : outputSize()) : null);
    },
    dispose(closing) {
      unsubEditor();
      ++compareSeq;
      ++nodeMaskSeq;
      ++outputHistSeq;
      ++nodeHistSeq;
      img.selectionSeq++;
      dropPendingPreview(img);
      img.transformPreviewGen++;
      img.pendingTransformPreview = null;
      img.transformPreviewInFlight = false;
      img.transformPreviewFlyingSeq = null;
      img.transformHasPreviewed = false;
      img.transformMergePending = false;
      img.transformCommitSeq++;
      img.transformCommitFlying = null;
      img.freeTransformPreviewGen++;
      img.pendingFreeTransformPreview = null;
      img.freeTransformPreviewInFlight = false;
      img.freeTransformPreviewFlyingSeq = null;
      img.freeTransformHasPreviewed = false;
      img.freeTransformQueuedDirect = false;
      img.perspectivePreviewGen++;
      img.pendingPerspectivePreview = null;
      img.perspectivePreviewInFlight = false;
      img.perspectivePreviewFlyingSeq = null;
      img.perspectiveHasPreviewed = false;
      img.perspectiveQueuedDirect = false;
      img.activePerspectiveUnwarped = null;
      img.perspectiveUnwarpedConfirmed = null;
      img.perspectiveUnwarpedFlyingBySeq.clear();
      img.prevCommittedSpaceReset = false;
      img.spaceResetToastShown = false;
      img.itemId = null;
      img.assetSettingsPromise = null;
      img.blendPreviewGen++;
      img.pendingBlendPreview = null;
      img.blendPreviewInFlight = false;
      img.blendPreviewFlyingSeq = null;
      img.blendHasPreviewed = false;
      img.blendMergePending = false;
      textEditSessionToken++;
      img.textPreviewGen++;
      img.pendingTextPreview = null;
      img.textPreviewInFlight = false;
      img.textPreviewFlyingSeq = null;
      img.textHasPreviewed = false;
      img.textQueuedDirect = false;
      img.textMergePending = false;
      img.shapePreviewGen++;
      img.pendingShapePreview = null;
      img.shapePreviewInFlight = false;
      img.shapePreviewFlyingSeq = null;
      img.shapeHasPreviewed = false;
      img.shapeQueuedDirect = false;
      img.shapeMergePending = false;
      img.effectsPreviewGen++;
      img.pendingEffectsPreview = null;
      img.effectsPreviewInFlight = false;
      img.effectsPreviewFlyingSeq = null;
      img.effectsHasPreviewed = false;
      img.effectsQueuedDirect = false;
      img.effectsMergePending = false;
      img.openFloatingOnCreated = null;
      img.pendingPaintTarget = null;
      img.pendingGradientTarget = null;
      img.retouchStreamGen++;
      img.activeRetouch = null;
      img.finishingRetouch = null;
      img.activeCropPreviewGen = null;
      img.cropPreviewConfirmedGen = null;
      img.cropPreviewFlyingBySeq.clear();
      dropDeferredBatches(img);
      img.retouchFlyingBySeq.clear();
      clearOutputHistTimer();
      clearNodeHistTimer();
      nodeHistInFlight = null;
      if (img.stageToastTimer) {
        clearTimeout(img.stageToastTimer);
        img.stageToastTimer = null;
      }
      img.mlSeq++;
      const activeMlSess = img.activeMlSession;
      img.activeMlSession = null;
      if (activeMlSess !== null) {
        void cancelMlEdit(activeMlSess).catch(() => undefined);
      }
      controller.dispose();
      if (current === img) current = null;
      if (!closing) return;
      // 切り抜き／自由変形・ワープ／遠近の補正の途中で閉じたら、道具を戻す（確定モード道具は保存した設定から戻さない）
      const crop = useImageStore.getState().crop;
      if (crop) useToolStore.getState().setTool(crop.returnTool);
      const ft = useImageStore.getState().freeTransform;
      if (ft) useToolStore.getState().setTool(ft.returnTool);
      const persp = useImageStore.getState().perspective;
      if (persp) useToolStore.getState().setTool(persp.returnTool);
      useImageStore.setState(initialState(false));
    },
  };
}

/** 画像のアダプタの作り方（`editorKinds.ts` が開く口に渡す）。 */
export const IMAGE_ADAPTER: EditorAdapterFactory<ImageStepTag> = {
  kind: 'image',
  create: createImageAdapter,
};

// ===== 切り抜き =====

/**
 * 切り抜きの道具を選ぶ：選んだ切り抜き（なければ最後の切り抜き）を直す。なければ末尾に足す枠。直す切り抜きの後ろに有効な
 * 幾何の操作があれば、枠は出さずにその切り抜きを選んで引数パネルで直す（仮に無効にしても表示がその入力にならない）。
 */
export function startCrop(): void {
  const img = opened();
  const s = useEditorStore.getState();
  if (
    !img ||
    s.phase !== 'open' ||
    useImageStore.getState().crop ||
    useImageStore.getState().mlBusy
  ) {
    return;
  }
  if (useImageStore.getState().freeTransform) cancelFreeTransform();
  if (useImageStore.getState().perspective) cancelPerspective();
  if (useImageStore.getState().maskPaintMode) stopMaskPaintMode();
  if (useImageStore.getState().selectionDraft) useImageStore.setState({ selectionDraft: null });
  cancelLayerTransformDrag();
  sealLayerTransform();
  if (useImageStore.getState().compare) stopCompare();
  strokeCancel();
  cancelGradientDrag();
  cancelRetouchStream();
  if (useImageStore.getState().sourcePickMode) useImageStore.setState({ sourcePickMode: false });
  const tools = useToolStore.getState();
  const returnTool: EditorTool =
    tools.tool === 'crop'
      ? defaultBrushFor(
          useImageStore.getState().pixelArt,
          useImageStore.getState().view?.format ?? null,
        )
      : tools.tool;
  const pick = (id: number | null | undefined) =>
    id != null && s.doc.nodes[id]?.op === 'image.crop' ? id : null;
  const node =
    pick(s.selected) ??
    [...s.doc.order].reverse().find((id) => s.doc.nodes[id]?.op === 'image.crop') ??
    null;
  if (node !== null && hasDownstreamGeometryForNode(s.doc, node)) {
    useEditorStore.setState({ selected: node, panel: 'ops' });
    notify(t.cropUseParams);
    return;
  }
  tools.setTool('crop');
  const output = outputSize();
  if (node === null) {
    useImageStore.setState({
      crop: {
        node: null,
        rect: output ? { x: 0, y: 0, w: output.w, h: output.h } : { x: 0, y: 0, w: 1, h: 1 },
        bounds: output,
        output,
        previewed: false,
        returnTool,
      },
    });
    return;
  }
  const n = s.doc.nodes[node];
  const rect = readRect(n ? paramsOf(n).rect : null) ?? { x: 0, y: 0, w: 1, h: 1 };
  const previewed = n?.enabled ?? false;
  useEditorStore.setState({ selected: node });
  useImageStore.setState({
    crop: { node, rect, bounds: previewed ? null : output, output, previewed, returnTool },
  });
  // その操作の入力を表示する（仮に無効にする。履歴に入らない。後ろに幾何の操作はないので、出力がその入力になる）
  if (previewed) {
    const cropGen = ++img.cropPreviewGen;
    img.activeCropPreviewGen = cropGen;
    img.cropPreviewConfirmedGen = null;
    const sent = img.ctx.send([
      {
        step: { type: 'preview', edit: { type: 'setEnabled', node, enabled: false } },
        tag: { kind: 'cropPreview', gen: cropGen },
      },
    ]);
    if (!sent) {
      img.activeCropPreviewGen = null;
    }
  }
}

/** 切り抜きを終える（仮の値を捨て、道具を戻す）。`steps` があれば続けて送る。 */
function endCrop(steps: EditStepDto[] = [], selectCreated = false): void {
  const crop = useImageStore.getState().crop;
  if (!crop) return;
  useImageStore.setState({ crop: null });
  const tools = useToolStore.getState();
  if (tools.tool === 'crop') tools.setTool(crop.returnTool);
  const img = live();
  let elidedUnsentPreview = false;
  if (img) {
    const prevCropGen = img.activeCropPreviewGen;
    img.activeCropPreviewGen = null;
    img.cropPreviewConfirmedGen = null;
    // `startCrop` の `preview(setEnabled: false)` が保留 FIFO に未送出のまま残っていれば直接取り除き、冗長な `cancelPreview` も省略する（R3-C1）
    if (crop.previewed && prevCropGen !== null && img.deferredBatches.length > 0) {
      const idx = img.deferredBatches.findIndex((b) =>
        b.steps.some((s) => s.tag?.kind === 'cropPreview' && s.tag.gen === prevCropGen),
      );
      if (idx >= 0) {
        img.deferredBatches.splice(idx, 1);
        elidedUnsentPreview = true;
      }
    }
  }
  const all: EditStepDto[] = [
    ...(crop.previewed && !elidedUnsentPreview ? [{ type: 'cancelPreview' as const }] : []),
    ...steps,
  ];
  img?.ctx.send(
    all.map((step) => ({ step })),
    { selectCreated },
  );
  img?.ctx.syncPending();
}

/** 切り抜きをやめる（esc・ほかの道具・ほかの手）。 */
export function cancelCrop(): void {
  endCrop();
}

/** 切り抜きを確定する（↵）。枠が変わっていなければ何も足さない。 */
export function confirmCrop(): void {
  const s = useEditorStore.getState();
  const crop = useImageStore.getState().crop;
  if (!crop?.bounds) return;
  const steps: EditStepDto[] = [];
  let selectCreated = false;
  if (crop.node !== null) {
    const node = s.doc.nodes[crop.node];
    if (!sameRect(readRect(node ? paramsOf(node).rect : null), crop.rect)) {
      steps.push(
        commitStep({ type: 'setParam', node: crop.node, key: 'rect', value: { ...crop.rect } }),
      );
    }
    if (node && !node.enabled) {
      steps.push(commitStep({ type: 'setEnabled', node: crop.node, enabled: true }));
    }
  } else if (!isFullCrop(crop.rect, crop.bounds)) {
    const desc = opSpec('image.crop');
    if (desc) {
      steps.push(
        ...addSteps(parseBackboneUnits(s.doc).length, desc.id, desc.version, {
          rect: { ...crop.rect },
        }),
      );
      selectCreated = true;
    }
  }
  endCrop(steps, selectCreated);
}

/** 枠を替える（ドラッグ・数の欄。画像の中の整数に収める）。 */
export function setCropRect(rect: Rect): void {
  const crop = useImageStore.getState().crop;
  if (!crop?.bounds) return;
  const next = clampCrop(rect, crop.bounds);
  if (!sameRect(next, crop.rect)) useImageStore.setState({ crop: { ...crop, rect: next } });
}

/** 矢印で枠を動かす（1px・⇧で 10px）。動かせたら true。 */
export function nudgeCropRect(key: string, shift: boolean): boolean {
  const crop = useImageStore.getState().crop;
  if (!crop?.bounds) return false;
  const next = nudgeCrop(crop.rect, key, shift, crop.bounds);
  if (!next) return false;
  setCropRect(next);
  return true;
}

/** 道具を選ぶ（切り抜きは枠を出す。ほかの道具を選んだら切り抜き・WB スポイト・仮選択・変形・進行中描画／グラデをやめる）。 */
export function selectTool(tool: EditorTool): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const es = useEditorStore.getState();
  const multiFrame = isMultiFrameImage(s.view, es.source);
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  const indexed = targetFmt === 'indexed8';
  if (isSelectionTool(tool) && multiFrame) {
    notify(t.selection.framesUnavailable);
    return;
  }
  if (tool === 'move' && multiFrame) {
    notify(t.layers.framesMoveUnavailable);
    return;
  }
  if ((tool === 'freeTransform' || tool === 'warp' || tool === 'liquify') && multiFrame) {
    notify(t.transform.framesUnavailable);
    return;
  }
  if (tool === 'perspective' && multiFrame) {
    notify(t.transform.perspectiveFramesUnavailable);
    return;
  }
  if (isRetouchTool(tool) && multiFrame) {
    notify(t.brush.framesRetouchUnavailable);
    return;
  }
  if (tool === 'text' && multiFrame) {
    notify(t.text.framesUnavailable);
    return;
  }
  if (isVectorTool(tool) && multiFrame) {
    notify(t.text.vectorFramesUnavailable);
    return;
  }
  if (indexed && tool === 'softBrush') {
    notify(t.brush.indexedSoftBrushUnavailable);
    return;
  }
  if (indexed && tool === 'gradient') {
    notify(t.brush.indexedGradientUnavailable);
    return;
  }
  if (indexed && isRetouchTool(tool)) {
    notify(t.brush.indexedRetouchUnavailable);
    return;
  }
  if (tool === 'sponge' && isGrayFormat(targetFmt)) {
    notify(t.brush.graySpongeUnavailable);
    return;
  }
  if (tool === 'eraser' && s.view && !canUseEraser(s.view, s.selectedLayerId)) {
    notify(eraserUnavailableReason(s.view, s.selectedLayerId) ?? t.eraserUnavailable);
    return;
  }
  if (s.maskPaintMode) stopMaskPaintMode();
  if (s.whiteBalancePick) cancelWhiteBalancePick();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (s.textDragBox) useImageStore.setState({ textDragBox: null });
  if (s.textEdit && tool !== 'text' && !commitTextEdit()) return;
  if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
  if (s.shapeHandleDraft) cancelShapeHandleDrag();
  if (s.penHandleDraft) cancelPenHandleDrag();
  if (s.penCreateDraft && tool !== 'vectorPen') commitPenCreateDraft();
  if (s.penSelection && tool !== 'vectorPen') useImageStore.setState({ penSelection: null });
  cancelLayerShapePreview();
  sealLayerShape();
  cancelLayerEffectsPreview();
  sealLayerEffects();
  strokeCancel();
  cancelGradientDrag();
  cancelRetouchStream();
  cancelLayerTransformDrag();
  sealLayerTransform();
  if (useImageStore.getState().sourcePickMode) {
    useImageStore.setState({ sourcePickMode: false });
  }
  if (tool === 'freeTransform') {
    startFreeTransform('free');
    return;
  }
  if (tool === 'warp') {
    startFreeTransform('warp');
    return;
  }
  cancelFreeTransform();
  if (tool === 'perspective') {
    if (s.crop) cancelCrop();
    startPerspective();
    return;
  }
  cancelPerspective();
  if (tool === 'crop') {
    startCrop();
    return;
  }
  if (s.crop) cancelCrop();
  const prev = useToolStore.getState().tool;
  useToolStore.getState().setTool(tool);
  if (tool === 'text') {
    void ensureLibraryFonts();
  }
  // 筆で選ぶへ入ったら覆い表示を自動 ON、別の道具へ出たら自動 ON 分だけ OFF へ戻す
  if (tool === 'selectBrush' && prev !== 'selectBrush') {
    if (!useImageStore.getState().maskOverlay) {
      useImageStore.setState({ maskOverlay: true, maskOverlayAuto: true });
    }
  } else if (prev === 'selectBrush' && tool !== 'selectBrush') {
    if (useImageStore.getState().maskOverlayAuto) {
      useImageStore.setState({ maskOverlay: false, maskOverlayAuto: false });
    }
  }
}

/** 左ツールレールのブラシ組を選ぶ（`B` で直近、`⇧B` で 柔らかい筆 ⇔ ペン切替）。 */
export function activateBrushGroup(cycle: boolean): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const tools = useToolStore.getState();
  const indexed = targetPixelFormat(s.view, s.selectedLayerId) === 'indexed8';
  let next: EditorTool;
  if (cycle) {
    next = tools.tool === 'pen' ? 'softBrush' : 'pen';
  } else {
    next = indexed ? 'pen' : tools.toolGroups.brush;
  }
  if (indexed && next === 'softBrush') {
    notify(t.brush.indexedSoftBrushUnavailable);
    if (tools.tool !== 'pen') {
      if (es.phase === 'open') selectTool('pen');
      else tools.setTool('pen');
    }
    return;
  }
  if (es.phase === 'open') selectTool(next);
  else tools.setTool(next);
}

/** 左ツールレールの塗り・グラデーション組を選ぶ（`G` で直近［既定：塗りつぶし］、`⇧G` で切替）。 */
export function activatePaintFillGroup(cycle: boolean): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const tools = useToolStore.getState();
  const indexed = targetPixelFormat(s.view, s.selectedLayerId) === 'indexed8';
  const next: EditorTool = cycle
    ? tools.tool === 'gradient'
      ? 'fill'
      : 'gradient'
    : indexed
      ? 'fill'
      : tools.toolGroups.paintFill;
  if (indexed && next === 'gradient') {
    notify(t.brush.indexedGradientUnavailable);
    return;
  }
  if (es.phase === 'open') selectTool(next);
  else tools.setTool(next);
}

/** 左ツールレールの修復（スポット修復 `J` / 修復ブラシ `⇧J`）を選ぶ。 */
export function activateHealGroup(cycle: boolean): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return;
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.brush.framesRetouchUnavailable);
    return;
  }
  if (targetPixelFormat(s.view, s.selectedLayerId) === 'indexed8') {
    notify(t.brush.indexedRetouchUnavailable);
    return;
  }
  const tools = useToolStore.getState();
  const next: EditorTool = cycle
    ? tools.tool === 'healBrush'
      ? 'spotHeal'
      : 'healBrush'
    : tools.toolGroups.retouch === 'healBrush'
      ? 'healBrush'
      : 'spotHeal';
  if (es.phase === 'open') selectTool(next);
  else tools.setTool(next);
}

/** 左ツールレールの図形・パス組の図形 7 種を選ぶ（`U` で直近図形、`⇧U` で 7 種巡回。M25 段 5）。 */
export function activateVectorShapeTool(cycle: boolean): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return;
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.text.vectorFramesUnavailable);
    return;
  }
  const tools = useToolStore.getState();
  const next: EditorTool = cycle
    ? nextShapeTool(isShapeTool(tools.tool) ? tools.tool : tools.lastShapeTool)
    : tools.lastShapeTool;
  if (es.phase === 'open') selectTool(next);
  else tools.setTool(next);
}

/** 左ツールレールの修正ブラシ組（`R`/`⇧R`：質感 3 種、`O`/`⇧O`：明暗・彩度 3 種）を選ぶ。 */
export function activateRetouchSubgroup(subgroup: 'texture' | 'tone', cycle: boolean): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return;
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.brush.framesRetouchUnavailable);
    return;
  }
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(t.brush.indexedRetouchUnavailable);
    return;
  }
  const gray = isGrayFormat(targetFmt);
  const rawSeq = subgroup === 'texture' ? RETOUCH_TEXTURE_TOOLS : RETOUCH_TONE_TOOLS;
  const seq = gray ? rawSeq.filter((id) => id !== 'sponge') : rawSeq;
  const tools = useToolStore.getState();
  let next: EditorTool;
  if (cycle) {
    const idx = seq.indexOf(tools.tool as (typeof seq)[number]);
    next = idx >= 0 ? (seq[(idx + 1) % seq.length] ?? seq[0]!) : (seq[1] ?? seq[0]!);
  } else {
    next = (seq as readonly string[]).includes(tools.toolGroups.retouch)
      ? tools.toolGroups.retouch
      : seq[0]!;
  }
  if (es.phase === 'open') selectTool(next);
  else tools.setTool(next);
}

/** 左ツールレールの選択組を選ぶ（`cycle` が真なら組内の次の道具へ回す：⇧M・⇧L・⇧W）。 */
export function activateSelectionToolGroup(group: SelectionToolGroup, cycle: boolean): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.selection.framesUnavailable);
    return;
  }
  const tools = useToolStore.getState();
  const remembered = tools.selectionGroups[group];
  const currentGroup = groupOfSelectionTool(tools.tool);
  const next = cycle
    ? nextToolInGroup(
        group,
        currentGroup === group ? (tools.tool as typeof remembered) : remembered,
      )
    : remembered;
  if (es.phase === 'open') selectTool(next);
  else tools.setTool(next);
}

/** 覆い表示（Q）を切り替える（手動切替なので自動戻し印は外す）。 */
export function toggleMaskOverlay(): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) return;
  useImageStore.setState({ maskOverlay: !s.maskOverlay, maskOverlayAuto: false });
}

/** 覆い表示の色調（半透明赤 `--mask-overlay` ⇔ 無彩色暗幕 `--mask-overlay-scrim`）を切り替える。 */
export function toggleMaskOverlayTone(): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) return;
  useImageStore.setState({ maskOverlayTone: s.maskOverlayTone === 'red' ? 'scrim' : 'red' });
}

/** 覆い表示の色調を設定する。 */
export function setMaskOverlayTone(tone: MaskOverlayTone): void {
  if (useImageStore.getState().maskOverlayTone !== tone) {
    useImageStore.setState({ maskOverlayTone: tone });
  }
}

/**
 * macOS WebKit は `<button>` クリックでフォーカスを移さないため、
 * 右パネル内にフォーカスが残ったまま左レール・下部カプセルを操作した際に舞台へ戻す（⌫ 優先順位⑤）。
 */
export function syncStageFocus(el: HTMLElement | null): void {
  if (typeof document === 'undefined') return;
  const active = document.activeElement;
  if (
    active instanceof Element &&
    active.closest('[data-editor-panel], [data-editor-floating]') !== null
  ) {
    const stage =
      el?.closest<HTMLElement>('[data-editor-stage]') ??
      document.querySelector<HTMLElement>('[data-editor-stage]');
    stage?.focus({ preventScroll: true });
  }
}

// ===== 選択範囲（M21 段 5：セッション外 SelectionState との直列化同期・適用手） =====

function isPreviewSelectionOp(op: EditSelectionOpDto): boolean {
  if (op.type === 'view') return true;
  return 'preview' in op && op.preview === true;
}

/**
 * `edit_selection_op` を送る（C3）：
 * - 確定操作（`preview !== true`）は未送信プレビューを即破棄し、送信済み in-flight プレビュー完了後に
 *   `serialTail` 上で厳密に直列実行する（Rust 側で古いプレビューが後から `provisional` を再書き込みする競合を根絶）。
 * - プレビュー／表示更新（`preview: true` / `view`）も `serialTail` へ単一スロット最新合流で直列化し、
 *   待機中に次のプレビューが来たら中間を捨てて最新 1 件だけを送信する。
 */
export async function runSelectionOp(op: EditSelectionOpDto): Promise<EditSelectionDto | null> {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return null;
  if (isMultiFrameImage(useImageStore.getState().view, useEditorStore.getState().source)) {
    return null;
  }
  const preview = isPreviewSelectionOp(op);

  const execOp = async (
    targetOp: EditSelectionOpDto,
    targetSeq: number,
    targetPreview: boolean,
  ): Promise<EditSelectionDto | null> => {
    if (live() !== img) return null;
    if (targetPreview && targetSeq !== img.selectionSeq) return null;
    const session = img.ctx.session();
    if (!session) return null;
    const vp = img.controller.viewport();
    try {
      const res = await selectionOpEdit(session, targetOp, vp);
      if (live() !== img) return null;
      if (targetPreview && targetSeq !== img.selectionSeq) return null;
      if (res.type === 'shown') {
        img.lastSelectionScale = vp.scale;
        useImageStore.setState({
          selection: res.selection,
          ...(targetOp.type !== 'colorRange' && targetOp.type !== 'view'
            ? { colorRangeLive: false }
            : {}),
        });
        return res.selection;
      }
      if (res.type === 'failed' && targetOp.type !== 'view') {
        notify(res.problem.message);
      }
      return null;
    } catch (error) {
      if (live() !== img) return null;
      if (targetPreview && targetSeq !== img.selectionSeq) return null;
      if (targetOp.type !== 'view') {
        notify(t.selection.failed(isIpcError(error) ? error.message : String(error)));
      }
      return null;
    }
  };

  if (!preview) {
    // enqueueSerial が selectionSeq++ と dropPendingPreview を行ったうえで FIFO 実行する
    return enqueueSerial(img, () => execOp(op, img.selectionSeq, false), true);
  }

  const seq = ++img.selectionSeq;
  return new Promise<EditSelectionDto | null>((resolve) => {
    if (img.pendingPreview) {
      img.pendingPreview.resolve(null);
    }
    img.pendingPreview = { op, seq, resolve };
    if (img.previewScheduled) return;
    img.previewScheduled = true;
    const myGen = img.previewRunnerGen;
    void enqueueSerialRaw(img, async () => {
      if (img.previewRunnerGen !== myGen) return;
      const slot = img.pendingPreview;
      img.pendingPreview = null;
      img.previewScheduled = false;
      if (!slot) return;
      const res = await execOp(slot.op, slot.seq, true);
      slot.resolve(res);
    });
  });
}

/** 現在のビューポート段に合わせて選択マスクタイルを取り直す。 */
export function refreshSelectionView(): Promise<EditSelectionDto | null> {
  return runSelectionOp({ type: 'view' });
}

/** 作成中の仮選択範囲を更新する。 */
export function setSelectionDraft(draft: SelectionDraft | null): void {
  useImageStore.setState({ selectionDraft: draft });
}

/** 作成中の仮選択範囲を取り消す（Esc）。取り消したら true。 */
export function cancelSelectionDraft(): boolean {
  if (!useImageStore.getState().selectionDraft) return false;
  useImageStore.setState({ selectionDraft: null });
  return true;
}

/** 多角形選択の直前の 1 頂点を戻す（⌫ 優先順位②）。戻せたら true。 */
export function popSelectionPolygonPoint(): boolean {
  const draft = useImageStore.getState().selectionDraft;
  if (!draft || draft.kind !== 'polygon') return false;
  if (draft.points.length <= 1) {
    useImageStore.setState({ selectionDraft: null });
  } else {
    useImageStore.setState({
      selectionDraft: { ...draft, points: draft.points.slice(0, -1) },
    });
  }
  return true;
}

/** 多角形選択を確定する（ダブルクリック・始点クリック・↵）。3 点未満なら取り消す。 */
export function commitSelectionPolygon(): boolean {
  const draft = useImageStore.getState().selectionDraft;
  if (!draft || draft.kind !== 'polygon') return false;
  useImageStore.setState({ selectionDraft: null });
  if (draft.points.length >= 3) {
    void commitSelectionPath(draft.points, draft.combine);
  }
  return true;
}

/** 矩形選択を確定する（1/256 px 固定小数点）。 */
export function commitSelectionRect(
  rect: EditFixedRectDto,
  combine: EditSelectionCombineDto,
): Promise<EditSelectionDto | null> {
  const antialias = useToolStore.getState().selectionAntialias;
  return runSelectionOp({
    type: 'shape',
    kind: 'rect',
    rect,
    antialias,
    combine,
    preview: false,
  });
}

/** 楕円選択を確定する（1/256 px 固定小数点）。 */
export function commitSelectionEllipse(
  rect: EditFixedRectDto,
  combine: EditSelectionCombineDto,
): Promise<EditSelectionDto | null> {
  const antialias = useToolStore.getState().selectionAntialias;
  return runSelectionOp({
    type: 'shape',
    kind: 'ellipse',
    rect,
    antialias,
    combine,
    preview: false,
  });
}

/** パス選択（投げ縄・多角形）を確定する（各点を 1/256 px 固定小数点へ変換）。 */
export function commitSelectionPath(
  points: readonly [number, number][],
  combine: EditSelectionCombineDto,
): Promise<EditSelectionDto | null> {
  if (points.length < 3) return Promise.resolve(null);
  const antialias = useToolStore.getState().selectionAntialias;
  const fixed: [number, number][] = points.map(([x, y]) => [
    Math.round(x * 256),
    Math.round(y * 256),
  ]);
  return runSelectionOp({
    type: 'shape',
    kind: 'path',
    path: [fixed],
    fillRule: 'nonzero',
    antialias,
    combine,
    preview: false,
  });
}

/** 自動選択（魔法の杖）を実行する（パレット画像は許容差 0 固定）。 */
export function runSelectionWand(
  at: Point,
  combine: EditSelectionCombineDto,
): Promise<EditSelectionDto | null> {
  const tools = useToolStore.getState();
  const tolerance = indexedNow() ? 0 : tools.wandTolerance;
  return runSelectionOp({
    type: 'wand',
    at: { x: at[0], y: at[1] },
    tolerance,
    connectivity: tools.wandConnectivity,
    contiguous: tools.wandContiguous,
    combine,
    preview: false,
  });
}

/** 色域選択：クリック画素の色を拾ってから色域選択を実行する。 */
export async function pickColorRangeAt(
  p: Point,
  combine: EditSelectionCombineDto,
): Promise<EditSelectionDto | null> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session || !img.controller.contains(p)) return null;
  if (isMultiFrameImage(useImageStore.getState().view, useEditorStore.getState().source)) {
    return null;
  }
  const n = ++sampleSeq;
  try {
    const got = await sampleEdit(session, useImageStore.getState().frame, p[0], p[1]);
    if (live() !== img || n !== sampleSeq || !got) return null;
    const color: [number, number, number] = [got.rgba[0], got.rgba[1], got.rgba[2]];
    useImageStore.setState({ colorRangeColor: color, colorRangeLive: combine === 'replace' });
    const tools = useToolStore.getState();
    return runSelectionOp({
      type: 'colorRange',
      color,
      tolerance: tools.colorRangeTolerance,
      softness: tools.colorRangeSoftness,
      combine,
      preview: false,
    });
  } catch (error) {
    if (live() !== img || n !== sampleSeq) return null;
    notify(t.sampleFailed(isIpcError(error) ? error.message : String(error)));
    return null;
  }
}

/** 色域選択の許容差・滑らかさ変更をライブ反映する（直近が新規色域選択のとき）。 */
export function updateColorRangeSliders(
  tolerance: number,
  softness: number,
  preview: boolean,
): Promise<EditSelectionDto | null> {
  const s = useImageStore.getState();
  if (!s.colorRangeLive || !s.colorRangeColor) return Promise.resolve(null);
  return runSelectionOp({
    type: 'colorRange',
    color: s.colorRangeColor,
    tolerance,
    softness,
    combine: 'replace',
    preview,
  });
}

/** 選択ブラシ（筆で選ぶ）の 1 ストロークを確定する。 */
export function commitSelectionBrush(
  mode: SelectBrushMode,
  brush: Brush,
  points: readonly Point[],
): Promise<EditSelectionDto | null> {
  if (points.length === 0) return Promise.resolve(null);
  return runSelectionOp({
    type: 'paint',
    actions: [
      {
        mode,
        value: 255,
        brush: { shape: brush.shape, size: brush.size },
        points: packPoints(points),
      },
    ],
  });
}

/** 選択範囲の「整える」をライブプレビューする（履歴は汚さない）。 */
export function previewSelectionRefine(
  morph: number,
  feather: number,
  invert: boolean,
): Promise<EditSelectionDto | null> {
  return runSelectionOp({
    type: 'refine',
    morph: Math.round(morph),
    feather: feather > 0 ? feather : 0,
    invert,
    preview: true,
  });
}

/** 選択範囲の「整える」を確定する（1 手）。 */
export function applySelectionRefine(
  morph: number,
  feather: number,
  invert: boolean,
): Promise<EditSelectionDto | null> {
  return runSelectionOp({
    type: 'refine',
    morph: Math.round(morph),
    feather: feather > 0 ? feather : 0,
    invert,
    preview: false,
  });
}

/** 選択範囲の「整える」プレビューを破棄して元へ戻す。 */
export function cancelSelectionRefine(): Promise<EditSelectionDto | null> {
  return runSelectionOp({ type: 'cancelPreview' });
}

/** すべてを選択（⌘A）。画像エディタが開いていれば常に true を返して背後の一覧選択を止める。 */
export function selectAllImage(): boolean {
  const es = useEditorStore.getState();
  if (es.phase !== 'open') return false;
  if (useImageStore.getState().mlBusy !== null) return true;
  if (useImageStore.getState().textEdit !== null) {
    const input =
      typeof document !== 'undefined'
        ? document.querySelector<HTMLTextAreaElement>('[data-inline-text-input="true"]')
        : null;
    if (input) {
      input.focus({ preventScroll: true });
      input.select();
    }
    return true;
  }
  if (isMultiFrameImage(useImageStore.getState().view, es.source)) {
    notify(t.selection.framesUnavailable);
    return true;
  }
  useImageStore.setState({ selectionDraft: null });
  void runSelectionOp({ type: 'selectAll' });
  return true;
}

/** 選択範囲を反転する（⇧⌘I）。 */
export function invertSelection(): void {
  const es = useEditorStore.getState();
  if (es.phase !== 'open' || useImageStore.getState().mlBusy !== null) return;
  if (isMultiFrameImage(useImageStore.getState().view, es.source)) return;
  useImageStore.setState({ selectionDraft: null });
  void runSelectionOp({ type: 'invert' });
}

/** 選択範囲を解除する（⌘D・Esc）。 */
export function clearSelection(): void {
  if (useImageStore.getState().mlBusy !== null) return;
  useImageStore.setState({ selectionDraft: null, colorRangeLive: false });
  if (!useImageStore.getState().selection?.active) return;
  void runSelectionOp({ type: 'clear' });
}

/** 選択範囲へマスク付き調整・効果を 1 手で適用する（`at: null` で末尾、数値指定で背骨単位位置へ挿入・追加した調整ノードを選択）。 */
export function applySelectionAdjust(opId: string, at: number | null = null): boolean {
  const img = opened();
  const desc = opSpec(opId);
  const sel = useImageStore.getState().selection;
  if (!img || !desc || !sel?.active || sel.empty) return false;
  const params = defaultParams(desc, outputSize());
  return img.ctx.push(
    [
      {
        step: {
          type: 'applySelectionAdjust',
          op: desc.id,
          v: desc.version,
          params,
          at,
        },
      },
    ],
    { selectCreated: true, selectCreatedOp: desc.id },
  );
}

/** 選択範囲を現在の描画色で塗る（1 手）。 */
export function applySelectionFill(): boolean {
  const img = opened();
  const sel = useImageStore.getState().selection;
  if (!img || !sel?.active || sel.empty) return false;
  const tools = useToolStore.getState();
  const ok = img.ctx.push(
    [
      {
        step: {
          type: 'applySelectionFill',
          color: [...tools.color.rgba],
          opacity: 1,
          blend: tools.blend,
          at: null,
        },
      },
    ],
    { selectCreated: true, selectCreatedOp: 'mask.fill' },
  );
  if (ok) tools.rememberColor(tools.color);
  return ok;
}

/** 選択範囲を消す（1 手。透明化・自動アルファ昇格）。 */
export function applySelectionErase(): boolean {
  const img = opened();
  const sel = useImageStore.getState().selection;
  if (!img || !sel?.active || sel.empty) return false;
  return img.ctx.push(
    [
      {
        step: {
          type: 'applySelectionErase',
          opacity: 1,
          at: null,
        },
      },
    ],
    { selectCreated: true, selectCreatedOp: 'mask.erase' },
  );
}

/** 選択範囲で切り抜く（1 手。単一整数矩形は `image.crop` 1 ノード）。 */
export function applySelectionCrop(): boolean {
  const img = opened();
  const sel = useImageStore.getState().selection;
  if (!img || !sel?.active || sel.empty) return false;
  return img.ctx.push([{ step: { type: 'applySelectionCrop' } }], {
    selectCreated: true,
    selectCreatedOp: 'image.crop',
  });
}

// ===== 確定済みマスクのキャンバス覆い・選択範囲復元・筆で直す・マスクを外す（M21 段 6） =====

/** 確定済みマスク付き操作のマスクタイルを `edit_mask_view` で取得し、キャンバス覆い表示へ反映する。 */
export async function requestNodeMaskOverlay(repId: number): Promise<EditMaskViewDto | null> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return null;
  if (isMultiFrameImage(useImageStore.getState().view, useEditorStore.getState().source)) {
    return null;
  }
  const seq = ++nodeMaskSeq;
  const vp = img.controller.viewport();
  const mainView = useImageStore.getState().view;
  const reqRev = mainView?.rev ?? null;
  const reqLevel = mainView?.level ?? null;
  try {
    const res = await maskViewEdit(session, repId, vp);
    if (live() !== img || seq !== nodeMaskSeq) return null;
    const cur = useImageStore.getState().nodeMaskOverlay;
    if (!cur || cur.node !== repId) return null;
    if (res.type === 'shown') {
      useImageStore.setState({
        nodeMaskOverlay: {
          node: repId,
          view: res.view,
          forViewRev: reqRev ?? res.view.rev,
          forViewLevel: reqLevel ?? res.view.level,
        },
      });
      return res.view;
    }
    if (res.type === 'failed') {
      notify(res.problem.message);
      useImageStore.setState({ nodeMaskOverlay: null });
    }
    return null;
  } catch (error) {
    if (live() !== img || seq !== nodeMaskSeq) return null;
    notify(t.selection.maskViewFailed(isIpcError(error) ? error.message : String(error)));
    return null;
  }
}

/** 確定済みマスク付き操作のキャンバス覆い表示を切り替える（`［キャンバスに覆いを表示］`）。 */
export function toggleNodeMaskOverlay(repId: number): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) return;
  if (s.nodeMaskOverlay?.node === repId) {
    if (s.maskPaintMode?.node === repId) return;
    ++nodeMaskSeq;
    useImageStore.setState({ nodeMaskOverlay: null });
    return;
  }
  if (!es.doc.nodes[repId] || hasDownstreamGeometryForMaskNode(s.view?.layers, es.doc, repId)) {
    return;
  }
  useImageStore.setState({
    nodeMaskOverlay: { node: repId, view: null, forViewRev: null, forViewLevel: null },
  });
  void requestNodeMaskOverlay(repId);
}

/** 確定済みマスクのキャンバス覆い表示を消す（別操作への切替等）。 */
export function clearNodeMaskOverlay(): void {
  if (useImageStore.getState().maskPaintMode) stopMaskPaintMode();
  if (!useImageStore.getState().nodeMaskOverlay) return;
  ++nodeMaskSeq;
  useImageStore.setState({ nodeMaskOverlay: null });
}

/** 確定済みマスクの筆編集モード（`［筆で直す］`）を開始する。自動でキャンバス覆い表示を ON にする。 */
export function startMaskPaintMode(repId: number): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.selection.framesUnavailable);
    return;
  }
  if (!es.doc.nodes[repId] || hasDownstreamGeometryForMaskNode(s.view?.layers, es.doc, repId)) {
    return;
  }
  if (s.crop) cancelCrop();
  if (s.freeTransform) cancelFreeTransform();
  if (s.perspective) cancelPerspective();
  if (s.whiteBalancePick) cancelWhiteBalancePick();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  cancelLayerTransformDrag();
  sealLayerTransform();
  strokeCancel();
  cancelGradientDrag();
  cancelRetouchStream();
  if (useImageStore.getState().sourcePickMode) useImageStore.setState({ sourcePickMode: false });
  const hadNodeOverlay =
    s.maskPaintMode?.node === repId
      ? s.maskPaintMode.hadNodeOverlay
      : s.nodeMaskOverlay?.node === repId;
  useImageStore.setState({
    maskPaintMode: { node: repId, hadNodeOverlay },
    nodeMaskOverlay:
      s.nodeMaskOverlay?.node === repId
        ? s.nodeMaskOverlay
        : { node: repId, view: null, forViewRev: null, forViewLevel: null },
  });
  void requestNodeMaskOverlay(repId);
}

/** 確定済みマスクの筆編集モードを終了する（`［完了］`・`Esc`・別道具選択・別操作選択・ノード削除時）。 */
export function stopMaskPaintMode(): boolean {
  const mode = useImageStore.getState().maskPaintMode;
  if (!mode) return false;
  const s = useImageStore.getState();
  const patch: Partial<ImageEditorState> = { maskPaintMode: null };
  if (s.selectionDraft?.kind === 'brush') patch.selectionDraft = null;
  if (!mode.hadNodeOverlay && s.nodeMaskOverlay?.node === mode.node) {
    ++nodeMaskSeq;
    patch.nodeMaskOverlay = null;
  }
  useImageStore.setState(patch);
  return true;
}

/** 確定済みマスクの筆編集ストロークを `Step::PaintNodeMask` 1 手として送信する。 */
export function commitNodeMaskBrush(
  repId: number,
  mode: SelectBrushMode,
  brush: Brush,
  points: readonly Point[],
): boolean {
  const img = opened();
  if (!img || points.length === 0) return false;
  return img.ctx.push([
    {
      step: {
        type: 'paintNodeMask',
        node: repId,
        actions: [
          {
            mode,
            value: 255,
            brush: { shape: brush.shape, size: brush.size },
            points: packPoints(points),
          },
        ],
      },
    },
  ]);
}

/** 確定済みマスクを画面の選択範囲へ戻す（`SelectionOp::LoadFromNode`、`serialTail` 直列化）。 */
export function loadSelectionFromNode(repId: number): Promise<EditSelectionDto | null> {
  if (useImageStore.getState().maskPaintMode) stopMaskPaintMode();
  return runSelectionOp({ type: 'loadFromNode', node: repId, combine: 'replace' });
}

/** マスク付き調整ダイヤモンドのマスクと `layer.blend` を外し、調整ノードを背骨へ昇格する（`Step::RemoveNodeMask` 1 手）。 */
export function removeNodeMask(blendId: number): boolean {
  const img = opened();
  if (!img) return false;
  const s = useImageStore.getState();
  if (s.maskPaintMode?.node === blendId) stopMaskPaintMode();
  if (s.nodeMaskOverlay?.node === blendId) {
    ++nodeMaskSeq;
    useImageStore.setState({ nodeMaskOverlay: null });
  }
  return img.ctx.push([{ step: { type: 'removeNodeMask', node: blendId } }], {
    selectCreated: true,
  });
}

// ===== 比較表示（M19 段 7。C1/C2/M2：通常表示・RequestQueue とは完全に独立） =====

/**
 * 元の画像または選んだ操作の直前（ノード入力）を比較表示する。
 * `RequestQueue`・`useImageStore.view`・`useEditorStore.warnings`・`<canvas key>`・メイン `TileTable` には一切触れない。
 */
export async function startCompare(
  mode: 'original' | 'beforeOp',
  source: ImageCompareState['source'] = 'pointer',
  explicitNode?: number,
): Promise<void> {
  if (useImageStore.getState().mlBusy !== null) return;
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return;
  const es = useEditorStore.getState();
  let nodeId: number | null = null;
  let targetOpName: string | null = null;
  if (mode === 'original') {
    if (es.doc.order.length === 0) return;
  } else {
    nodeId = explicitNode ?? es.selected;
    if (nodeId === null) return;
    const node = es.doc.nodes[nodeId];
    if (!node) return;
    const unit = findUnitForNode(parseBackboneUnits(es.doc), nodeId);
    targetOpName = unit ? unitDisplayName(unit, es.doc) : opName(node.op);
  }
  useImageStore.setState({
    compare: { mode, node: nodeId, source, opName: targetOpName },
  });
  await fetchCompare(img, session, mode, nodeId);
}

async function fetchCompare(
  img: ImageRuntime,
  session: string,
  mode: 'original' | 'beforeOp',
  nodeId: number | null,
): Promise<void> {
  const seq = ++compareSeq;
  const vp = img.controller.viewport();
  const target =
    mode === 'original'
      ? ({ type: 'original' } as const)
      : ({ type: 'nodeInput', node: nodeId ?? 0 } as const);
  try {
    const res = await compareViewEdit(session, vp, target);
    if (live() !== img || seq !== compareSeq) return;
    if (res.type === 'shown') {
      img.controller.setCompareView(res.view, vp);
    } else if (res.type === 'failed') {
      notify(res.problem.message);
      stopCompare();
    }
  } catch (error) {
    if (live() !== img || seq !== compareSeq) return;
    notify(isIpcError(error) ? error.message : String(error));
    stopCompare();
  }
}

/** 比較表示中のパン・ズーム停止後に比較タイルを再取得する（通常表示の `RequestQueue` は触らない）。 */
export async function refreshCompareView(): Promise<void> {
  const img = opened();
  const session = img?.ctx.session();
  const cmp = useImageStore.getState().compare;
  if (!img || !session || !cmp) return;
  await fetchCompare(img, session, cmp.mode, cmp.node);
}

/**
 * 比較表示を解除する（`++compareSeq` と `compareTiles.clear()` で無傷のメイン `TileTable` から 0 ms で復元）。
 * - C3: 比較中にパン・ズーム・コマ送りで通常表示の追従を見送っていた場合のみ通常ビューポートを再取得する。
 * - C4: ノード入力比較に依存する WB スポイト（`inNodeSpace: true`）が立っていれば合わせて解除する。
 */
export function stopCompare(): void {
  ++compareSeq;
  const img = live();
  img?.controller.clearCompare();
  const s = useImageStore.getState();
  const patch: Partial<ImageEditorState> = {};
  if (s.compare !== null) patch.compare = null;
  if (s.whiteBalancePick?.inNodeSpace) patch.whiteBalancePick = null;
  if (Object.keys(patch).length > 0) useImageStore.setState(patch);
  if (img?.compareDirtyMainView) {
    img.compareDirtyMainView = false;
    img.ctx.requestView(img.controller.viewport(), true);
  }
}

// ===== ホワイトバランス［グレー点スポイト］（M19 段 7） =====

/** グレー点スポイトを切り替える。下流が逆写像不能なときは自動でノード入力の比較表示を開く。 */
export function toggleWhiteBalancePick(nodeId: number): void {
  if (useImageStore.getState().mlBusy !== null) return;
  const currentPick = useImageStore.getState().whiteBalancePick;
  if (currentPick?.node === nodeId) {
    cancelWhiteBalancePick();
    return;
  }
  const img = opened();
  if (!img) return;
  if (useImageStore.getState().maskPaintMode) stopMaskPaintMode();
  if (useImageStore.getState().selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (useImageStore.getState().crop) cancelCrop();
  cancelLayerTransformDrag();
  sealLayerTransform();
  strokeCancel();
  cancelGradientDrag();
  cancelRetouchStream();
  if (useImageStore.getState().sourcePickMode) useImageStore.setState({ sourcePickMode: false });
  const info = useImageStore.getState().view?.nodes.find((n) => n.id === nodeId);
  const inNodeSpace = info ? !info.mappableFromOutput : false;
  useImageStore.setState({ whiteBalancePick: { node: nodeId, inNodeSpace } });
  if (inNodeSpace) {
    void startCompare('beforeOp', 'wbPick', nodeId);
  } else if (useImageStore.getState().compare) {
    stopCompare();
  }
}

/** グレー点スポイトを終了する（入力比較表示も合わせて閉じる）。 */
export function cancelWhiteBalancePick(): boolean {
  const pick = useImageStore.getState().whiteBalancePick;
  if (!pick) return false;
  useImageStore.setState({ whiteBalancePick: null });
  if (useImageStore.getState().compare?.source === 'wbPick') {
    stopCompare();
  }
  return true;
}

/** キャンバス上のクリック画素でグレー点スポイトを確定する（1 手）。 */
export function pickWhiteBalanceAt(p: Point): void {
  const pick = useImageStore.getState().whiteBalancePick;
  if (!pick) return;
  const frame = useImageStore.getState().frame;
  const { node, inNodeSpace } = pick;
  const img = live();
  if (img) img.compareDirtyMainView = false;
  cancelWhiteBalancePick();
  applyWhiteBalancePick(node, frame, p[0], p[1], inNodeSpace);
}

/** 回転角ドラッグ中の 3×3 水平確認グリッドを切り替える。 */
export function setRotateGuide(visible: boolean): void {
  if (useImageStore.getState().rotateGuide !== visible) {
    useImageStore.setState({ rotateGuide: visible });
  }
}

/** 出力ヒストグラムの開閉を切り替えて `localStorage` に保存する。開いた瞬間に未取得なら取り直す。 */
export function setHistogramOpen(open: boolean): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(HISTOGRAM_OPEN_KEY, open ? 'true' : 'false');
    }
  } catch {
    // 無視
  }
  useImageStore.setState({ histogramOpen: open });
  if (!open) {
    clearOutputHistTimer();
    return;
  }
  const s = useImageStore.getState();
  const rev = s.view?.rev;
  if (rev !== undefined && (s.histogram?.rev !== rev || s.histogram?.frame !== s.frame)) {
    void requestHistogram();
  }
}

// ===== 表示 =====

export function editorFit(): void {
  live()?.controller.fit();
}

export function editorActualSize(): void {
  live()?.controller.actualSize();
}

export function editorZoom(dir: number): void {
  live()?.controller.zoomStep(dir);
}

/** 表示するコマ（アニメの画像）。 */
export function setEditorFrame(frame: number): void {
  const s = useImageStore.getState();
  const count = s.view?.frames.length ?? 1;
  if (count <= 1 || frame < 0 || frame >= count || frame === s.frame) return;
  live()?.controller.cancelStroke();
  cancelGradientDrag();
  cancelRetouchStream();
  useImageStore.setState({ frame, drawing: false });
  live()?.controller.setFrame(frame);
}

/** 前・次のコマ（端で回る）。 */
export function stepEditorFrame(delta: number): void {
  const s = useImageStore.getState();
  const count = s.view?.frames.length ?? 1;
  if (count <= 1) return;
  setEditorFrame((((s.frame + delta) % count) + count) % count);
}

/** 押している間だけの道具。 */
export function setTemporaryTool(tool: 'hand' | 'eyedropper' | null): void {
  if (useImageStore.getState().temporary !== tool) useImageStore.setState({ temporary: tool });
}

/** コピースタンプ／修復ブラシの `⌥` 押下中ソース指定モードを切り替える（M23 段 6）。 */
export function setSourcePickMode(active: boolean): void {
  if (useImageStore.getState().sourcePickMode !== active) {
    useImageStore.setState({ sourcePickMode: active });
  }
}

/** ポインタの下の画素（画像の外は null）。 */
export function setEditorPointer(p: Point | null): void {
  const now = useImageStore.getState().pointer;
  if (now === p || (now && p && now[0] === p[0] && now[1] === p[1])) return;
  useImageStore.setState({ pointer: p });
}

// ===== 描画の道具 =====

/** 現在の描画ターゲットがパレット画像か。 */
function indexedNow(): boolean {
  const s = useImageStore.getState();
  return targetPixelFormat(s.view, s.selectedLayerId) === 'indexed8';
}

/** 描く色を使えるか：パレットの画像は、この画像でスポイトで拾った番号の色だけで描く（なければ拾うよう知らせる）。 */
function paletteColorReady(): boolean {
  if (!indexedNow() || useToolStore.getState().color.index !== null) return true;
  notify(t.indexedPick);
  return false;
}

/** 筆の条件（道具・筆・色・フレーム）。描けなければ null。 */
function strokeSpec(
  img: ImageRuntime,
  tool: 'pen' | 'eraser',
  boundsOverride: Rect | null = null,
  layered = false,
): StrokeSpec | null {
  const bounds = boundsOverride ?? img.controller.frameBounds();
  if (!bounds) return null;
  const tools = useToolStore.getState();
  return {
    tool,
    color: tool === 'pen' ? tools.color : null,
    blend: tools.blend,
    brush: { shape: tools.shape, size: tools.size },
    pixelPerfect: tools.pixelPerfect,
    frame: useImageStore.getState().frame,
    bounds,
    indexed: indexedNow(),
    layered,
  };
}

/** 筆を描き始める（⇧ なら、最後に描いた筆の終わりからの直線）。 */
export function strokeStart(p: Point, shift: boolean): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const tool = useToolStore.getState().tool === 'eraser' ? 'eraser' : 'pen';
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  if (tool === 'eraser' && !canUseEraser(s.view, s.selectedLayerId)) {
    notify(eraserUnavailableReason(s.view, s.selectedLayerId) ?? t.eraserUnavailable);
    return false;
  }
  if (tool === 'pen' && !paletteColorReady()) return false;
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  let paintBounds = canvasBounds;
  const layered = isLayerDocument(s.view?.layers);
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
    paintBounds = clipped;
  }
  const spec = strokeSpec(img, tool, paintBounds, layered);
  if (!spec) return false;
  img.pendingPaintTarget = decision.target;
  const start = shift ? img.controller.lineStart(spec.frame) : null;
  img.controller.beginStroke(spec, start ?? p);
  if (start) img.controller.extendStroke([p]);
  useImageStore.setState({ drawing: true });
  return true;
}

/** 点を足す。 */
export function strokeMove(points: readonly Point[]): void {
  live()?.controller.extendStroke(points);
}

/** 描き終えて送る（1 手。レイヤー文書では選択中レイヤー／背景へルーティングする）。 */
export function strokeEnd(): void {
  const img = live();
  if (!img) return;
  const target = img.pendingPaintTarget;
  img.pendingPaintTarget = null;
  if (img.controller.drawingHeal) {
    const curHeal = useImageStore.getState().healSource;
    const done = img.controller.endHealStroke();
    useImageStore.setState({
      drawing: false,
      ...(curHeal && curHeal.delta !== null
        ? { healSource: { point: curHeal.point, delta: null } }
        : {}),
    });
    if (!done) return;
    const step: EditStepDto = {
      type: 'paint',
      actions: [done.action],
      target: target ?? { type: 'backboneTail' },
    };
    const pushed = img.ctx.push([{ step, tag: { kind: 'overlay', pending: done.pending } }]);
    if (!pushed) {
      img.controller.dropPendingOverlay(done.pending);
    }
    return;
  }
  if (img.controller.drawingSoft) {
    const done = img.controller.endSoftStroke();
    useImageStore.setState({ drawing: false });
    if (!done) return;
    const step: EditStepDto = {
      type: 'paint',
      actions: [done.action],
      target: target ?? { type: 'backboneTail' },
    };
    const pushed = img.ctx.push([{ step, tag: { kind: 'overlay', pending: done.pending } }]);
    if (!pushed) {
      img.controller.dropPendingOverlay(done.pending);
      return;
    }
    if (done.action.tool === 'brush') {
      const tools = useToolStore.getState();
      tools.rememberColor(tools.color);
    }
    return;
  }
  const done = img.controller.endStroke();
  useImageStore.setState({ drawing: false });
  if (!done) return;
  const step: EditStepDto =
    target?.type === 'layer'
      ? { type: 'paint', actions: [done.action], targetLayer: target.node }
      : target?.type === 'background'
        ? { type: 'paint', actions: [done.action], target }
        : { type: 'paint', actions: [done.action] };
  const pushed = img.ctx.push([{ step, tag: { kind: 'overlay', pending: done.pending } }]);
  if (!pushed) {
    img.controller.dropPendingOverlay(done.pending);
    return;
  }
  if (done.action.tool === 'pen') {
    const tools = useToolStore.getState();
    tools.rememberColor(tools.color);
  }
}

/**
 * 柔らかい筆・柔らかい消しゴムを描き始める（M23 段 5。`fixedPt` は `1/256 px` 固定小数点）。
 * - `PulledStringStabilizer`（0..=100px）＋共有整数カーネルで 60fps 仮描画する。
 * - `pointerup`（`strokeEnd`）で `PaintAction::SoftStroke` を `EditPaintTargetDto` へ確定する。
 */
export function softStrokeStart(fixedPt: Point, shift: boolean): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const tools = useToolStore.getState();
  const isEraser = tools.tool === 'eraser';
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(isEraser ? t.brush.indexedSoftEraserUnavailable : t.brush.indexedSoftBrushUnavailable);
    return false;
  }
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  if (isEraser && !canUseEraser(s.view, s.selectedLayerId)) {
    notify(eraserUnavailableReason(s.view, s.selectedLayerId) ?? t.eraserUnavailable);
    return false;
  }
  if (!isEraser && isGrayFormat(targetFmt) && isChromaticRgba(tools.color.rgba)) {
    notify(t.brush.grayChromaticColorUnavailable);
    return false;
  }
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  let paintBounds = canvasBounds;
  const layered = isLayerDocument(s.view?.layers);
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
    paintBounds = clipped;
  }
  const spec: SoftStrokeSpec = {
    tool: isEraser ? 'eraser' : 'brush',
    color: isEraser ? null : tools.color,
    blend: isEraser ? 'normal' : tools.softBlend,
    brush: {
      shape: tools.softShape,
      size: tools.softSize,
      hardness: tools.softHardness,
      spacing: tools.softSpacing,
    },
    flow: tools.softFlow,
    opacity: tools.softOpacity,
    stabilizerPx: tools.softStabilizer,
    frame: s.frame,
    bounds: paintBounds,
    layered,
  };
  img.pendingPaintTarget = decision.target;
  const shiftFrom = shift ? img.controller.fixedLineStart(spec.frame) : null;
  img.controller.beginSoftStroke(spec, fixedPt, shiftFrom);
  useImageStore.setState({ drawing: true });
  return true;
}

/** 柔らかい筆・柔らかい消しゴムに `1/256 px` 座標列を足す。 */
export function softStrokeMove(fixedPoints: readonly Point[]): void {
  live()?.controller.extendSoftStroke(fixedPoints);
}

/** 描いている筆（ハード／柔らかい／修復マスク）をやめる（esc・pointercancel。送らない）。やめたら true。 */
export function strokeCancel(): boolean {
  const img = live();
  const wasHeal = img?.controller.drawingHeal ?? false;
  if (img) img.pendingPaintTarget = null;
  const canceled = img?.controller.cancelStroke() ?? false;
  if (canceled) {
    const curHeal = wasHeal ? useImageStore.getState().healSource : null;
    useImageStore.setState({
      drawing: false,
      ...(curHeal && curHeal.delta !== null
        ? { healSource: { point: curHeal.point, delta: null } }
        : {}),
    });
  }
  return canceled;
}

// ===== 修正 6 種ストリーミング・⌥+クリック ソース指定・修復赤マスク仮描画（M23 段 6） =====

/** `⌥+クリック` でコピースタンプ／修復ブラシのコピー元座標（`1/256 px`）を指定する。 */
export function setRetouchSource(tool: 'cloneStamp' | 'healBrush', fixedPt: Point): void {
  const pt: Point = [Math.round(fixedPt[0]), Math.round(fixedPt[1])];
  const next: RetouchSourceState = { point: pt, delta: null };
  if (tool === 'cloneStamp') {
    useImageStore.setState({ cloneSource: next });
  } else {
    useImageStore.setState({ healSource: next });
  }
  notify(
    t.brush.sourcePicked(
      formatCount(Math.round(pt[0] / 256)),
      formatCount(Math.round(pt[1] / 256)),
    ),
  );
}

/** コピースタンプの位置合わせ（aligned）を切り替え、OFF 時はロック済み `delta` を解除する。 */
export function setCloneAlignedOption(aligned: boolean): void {
  useToolStore.getState().setCloneAligned(aligned);
  if (!aligned) {
    const cur = useImageStore.getState().cloneSource;
    if (cur && cur.delta !== null) {
      useImageStore.setState({ cloneSource: { point: cur.point, delta: null } });
    }
  }
}

/** ストリーミング修正中の安定化済みペン先（`1/256 px`。Pulled String ガイド＆ソース十字追従用）。 */
export function activeRetouchAnchor(): Point | null {
  return live()?.activeRetouch?.builder.anchorPoint ?? null;
}

/** コピースタンプの中断・失敗時に、他ストロークが引き継いでいなければ元の `cloneSource.delta` を復元する。 */
function restoreCloneDeltaIfNeeded(img: ImageRuntime, stream: RetouchStreamEntry): void {
  if (stream.kind !== 'retouch' || stream.tool !== 'cloneStamp' || !stream.cloneSourcePoint) {
    return;
  }
  if (img.activeRetouch?.kind === 'retouch' && img.activeRetouch.tool === 'cloneStamp') return;
  const cur = useImageStore.getState().cloneSource;
  if (
    cur &&
    cur.point[0] === stream.cloneSourcePoint[0] &&
    cur.point[1] === stream.cloneSourcePoint[1]
  ) {
    useImageStore.setState({ cloneSource: { point: cur.point, delta: stream.prevCloneDelta } });
  }
}

/** アクティブな修正／ゆがみストリーミングを安全打切りし、必要なら `cancelPreview` で Rust 仮値を掃除する。 */
function abortActiveRetouch(img: ImageRuntime, sendCancel: boolean): void {
  const stream = img.activeRetouch;
  img.activeRetouch = null;
  img.retouchStreamGen++;
  const patch: Partial<ImageEditorState> = { retouchStreaming: false, liquifyStreaming: false };
  if (stream?.kind === 'retouch' && stream.tool === 'cloneStamp' && stream.cloneSourcePoint) {
    const cur = useImageStore.getState().cloneSource;
    if (
      cur &&
      cur.point[0] === stream.cloneSourcePoint[0] &&
      cur.point[1] === stream.cloneSourcePoint[1]
    ) {
      patch.cloneSource = { point: cur.point, delta: stream.prevCloneDelta };
    }
  }
  useImageStore.setState(patch);
  if (sendCancel) {
    img.ctx.send([{ step: { type: 'cancelPreview' } }], { bypassGate: true });
  }
}

/** `finishingRetouch` または保留 FIFO 排出が進行中で、後続要求を単一 FIFO へ保留すべきか（R2-C1/R2-M1）。 */
function isRetouchGateActive(img: ImageRuntime): boolean {
  return img.finishingRetouch !== null || img.deferredBatches.length > 0 || img.deferredInFlight;
}

/** 保留中 FIFO バッチを全破棄し、未送信の `overlay` 仮描画があれば `dropPendingOverlay` で綺麗に解放する。 */
function dropDeferredBatches(img: ImageRuntime): void {
  const batches = img.deferredBatches;
  img.deferredBatches = [];
  img.deferredInFlight = false;
  img.deferredActiveGateId = null;
  img.deferredFlyingBySeq.clear();
  for (const batch of batches) {
    for (const s of batch.steps) {
      if (s.tag?.kind === 'overlay') {
        img.controller.dropPendingOverlay(s.tag.pending);
      }
    }
  }
}

/** 保留 FIFO の先頭バッチ 1 件を独立要求として送出する。空なら待機中の `activeRetouch` 初回チャンクを流す。 */
function pumpDeferredBatches(img: ImageRuntime): void {
  if (img.finishingRetouch !== null || img.deferredInFlight) return;
  const next = img.deferredBatches.shift();
  if (!next) {
    if (img.activeRetouch !== null) {
      flushRetouchStream(img);
    }
    return;
  }
  const gateId = ++img.deferredGateSeq;
  const taggedSteps: QueuedStep<ImageStepTag>[] = next.steps.map((s) =>
    s.tag?.kind === 'overlay'
      ? { step: s.step, tag: { kind: 'overlay', pending: s.tag.pending, gateId } }
      : s.tag?.kind === 'cropPreview'
        ? { step: s.step, tag: { kind: 'cropPreview', gen: s.tag.gen, gateId } }
        : s.tag?.kind === 'freeTransformPreview'
          ? { step: s.step, tag: { kind: 'freeTransformPreview', gen: s.tag.gen, gateId } }
          : s.tag?.kind === 'perspectivePreview'
            ? {
                step: s.step,
                tag: {
                  kind: 'perspectivePreview',
                  gen: s.tag.gen,
                  unwarpedGen: s.tag.unwarpedGen,
                  gateId,
                },
              }
            : s.tag?.kind === 'textPreview'
              ? { step: s.step, tag: { kind: 'textPreview', gen: s.tag.gen, gateId } }
              : s.tag?.kind === 'shapePreview'
                ? { step: s.step, tag: { kind: 'shapePreview', gen: s.tag.gen, gateId } }
                : s.tag?.kind === 'effectsPreview'
                  ? { step: s.step, tag: { kind: 'effectsPreview', gen: s.tag.gen, gateId } }
                  : { step: s.step, tag: s.tag ?? { kind: 'deferredGate', gateId } },
  );
  img.deferredInFlight = true;
  img.deferredActiveGateId = gateId;
  const ok = img.ctx.send(taggedSteps, {
    selectCreated: next.options.selectCreated,
    selectCreatedOp: next.options.selectCreatedOp,
    bypassGate: true,
  });
  const hasCurrentFreeTransformPreview = taggedSteps.some(
    (s) => s.tag?.kind === 'freeTransformPreview' && s.tag.gen === img.freeTransformPreviewGen,
  );
  const hasCurrentPerspectivePreview = taggedSteps.some(
    (s) =>
      s.tag?.kind === 'perspectivePreview' &&
      s.tag.gen === img.perspectivePreviewGen &&
      s.step.type !== 'cancelPreview',
  );
  const hasCurrentTextPreview = taggedSteps.some(
    (s) =>
      s.tag?.kind === 'textPreview' &&
      s.tag.gen === img.textPreviewGen &&
      s.step.type !== 'cancelPreview',
  );
  const hasCurrentShapePreview = taggedSteps.some(
    (s) =>
      s.tag?.kind === 'shapePreview' &&
      s.tag.gen === img.shapePreviewGen &&
      s.step.type !== 'cancelPreview',
  );
  const hasCurrentEffectsPreview = taggedSteps.some(
    (s) =>
      s.tag?.kind === 'effectsPreview' &&
      s.tag.gen === img.effectsPreviewGen &&
      s.step.type !== 'cancelPreview',
  );
  if (ok) {
    if (hasCurrentFreeTransformPreview) {
      img.freeTransformQueuedDirect = true;
    }
    if (hasCurrentPerspectivePreview) {
      img.perspectiveQueuedDirect = true;
    }
    if (hasCurrentTextPreview) {
      img.textQueuedDirect = true;
    }
    if (hasCurrentShapePreview) {
      img.shapeQueuedDirect = true;
    }
    if (hasCurrentEffectsPreview) {
      img.effectsQueuedDirect = true;
    }
  } else {
    if (hasCurrentFreeTransformPreview) {
      img.freeTransformPreviewInFlight = false;
      img.freeTransformPreviewFlyingSeq = null;
    }
    if (hasCurrentPerspectivePreview) {
      img.perspectivePreviewInFlight = false;
      img.perspectivePreviewFlyingSeq = null;
    }
    if (hasCurrentTextPreview) {
      img.textPreviewInFlight = false;
      img.textPreviewFlyingSeq = null;
    }
    if (hasCurrentShapePreview) {
      img.shapePreviewInFlight = false;
      img.shapePreviewFlyingSeq = null;
    }
    if (hasCurrentEffectsPreview) {
      img.effectsPreviewInFlight = false;
      img.effectsPreviewFlyingSeq = null;
    }
    for (const s of next.steps) {
      if (s.tag?.kind === 'overlay') {
        img.controller.dropPendingOverlay(s.tag.pending);
      }
    }
    dropDeferredBatches(img);
    if (img.activeRetouch !== null) abortActiveRetouch(img, false);
  }
}

/** 飛行中だった保留 FIFO バッチ 1 件の完了（正常／拒否／失敗）を受けて次バッチを送り出す。 */
function completeDeferredGateBatch(img: ImageRuntime, gateId: number): void {
  if (img.deferredActiveGateId === gateId) {
    img.deferredInFlight = false;
    img.deferredActiveGateId = null;
  }
  pumpDeferredBatches(img);
}

/** ストリーミング修正／ゆがみの未送出バッファを 1 チャンクへ合流して単一 in-flight 送信する。 */
function flushRetouchStream(img: ImageRuntime): void {
  if (isRetouchGateActive(img)) return;
  const stream = img.activeRetouch;
  if (!stream || stream.inFlight) return;
  const step: EditStepDto | null =
    stream.kind === 'retouch'
      ? (() => {
          const chunk = stream.builder.takeChunk();
          return chunk ? { type: 'paintStream', actions: [chunk], target: stream.target } : null;
        })()
      : (() => {
          const chunk = stream.builder.takeChunk();
          return chunk
            ? {
                type: 'liquifyStream',
                target: stream.target,
                strokes: [chunk],
                filter: stream.filter,
                edge: stream.edge,
                stream: true,
              }
            : null;
        })();
  if (!step) return;
  const ok = img.ctx.send(
    [
      {
        step,
        tag: { kind: 'retouchStream', gen: stream.gen, phase: 'chunk' },
      },
    ],
    { bypassGate: true },
  );
  if (!ok) {
    // `ctx.send` がキュー無効等で false を返した場合は inFlight を立てず安全破棄する（C2-2）
    abortActiveRetouch(img, false);
    return;
  }
  stream.inFlight = true;
  stream.provisionalDirty = true;
}

/** 終了待機中ストリーム（修正／ゆがみ共通）の残余点と `commitPreview(step)` を単独 1 要求で送出する（C1-1 / R2-C1）。 */
function sendStreamFinish(img: ImageRuntime, stream: RetouchStreamEntry): void {
  const finishTag: ImageStepTag = { kind: 'retouchStream', gen: stream.gen, phase: 'finish' };
  const steps: QueuedStep<ImageStepTag>[] = [];
  if (stream.kind === 'retouch') {
    const tail = stream.builder.takeChunk();
    if (tail) {
      steps.push({
        step: { type: 'paintStream', actions: [tail], target: stream.target },
        tag: finishTag,
      });
    }
  } else {
    const tail = stream.builder.takeChunk();
    if (tail) {
      steps.push({
        step: {
          type: 'liquifyStream',
          target: stream.target,
          strokes: [tail],
          filter: stream.filter,
          edge: stream.edge,
          stream: true,
        },
        tag: finishTag,
      });
    }
  }
  steps.push({ step: { type: 'commitPreview', mode: 'step' }, tag: finishTag });
  const ok = img.ctx.send(steps, { bypassGate: true });
  if (!ok) {
    if (img.finishingRetouch?.gen === stream.gen) {
      img.finishingRetouch = null;
    }
    restoreCloneDeltaIfNeeded(img, stream);
    dropDeferredBatches(img);
    if (img.activeRetouch !== null) abortActiveRetouch(img, false);
    img.ctx.syncPending();
    return;
  }
  stream.finishSent = true;
  stream.inFlight = true;
  img.finishingRetouch = stream;
  img.ctx.syncPending();
}

/** 飛行中リタッチ要求の正常完了（`settle`）を `(gen, phase)` タグで厳密処理する（C1-1 / C2-1）。 */
function handleRetouchSettled(
  img: ImageRuntime,
  tag: { gen: number; phase: 'chunk' | 'finish' },
): void {
  if (img.activeRetouch && img.activeRetouch.gen === tag.gen) {
    const stream = img.activeRetouch;
    stream.inFlight = false;
    if (tag.phase === 'chunk') {
      stream.completedChunks++;
      flushRetouchStream(img);
    }
    return;
  }
  if (img.finishingRetouch && img.finishingRetouch.gen === tag.gen) {
    const stream = img.finishingRetouch;
    stream.inFlight = false;
    if (tag.phase === 'chunk') {
      stream.completedChunks++;
      sendStreamFinish(img, stream);
    } else {
      img.finishingRetouch = null;
      pumpDeferredBatches(img);
    }
  }
}

/**
 * 飛行中リタッチ要求の拒否（`onRejected`）／失敗（`onFailed`）を `(gen, phase)` タグで厳密処理する（C1-1〜C1-3 / R2-M1）。
 * - `finishing` 待機中に先行チャンクが失敗した場合は `tail`・`commitPreview` を即座に破棄する。
 * - 末尾 `finish` 失敗時・`onFailed` 時・既に成功チャンクがある `onRejected` 時は、保留 FIFO の**先頭**へ `cancelPreview` を差し込み、
 *   すべての後続保留バッチより先に Rust 側 `provisional` を 100% 掃除する。
 */
function handleRetouchError(
  img: ImageRuntime,
  tag: { gen: number; phase: 'chunk' | 'finish' },
  kind: 'rejected' | 'failed',
): void {
  if (img.activeRetouch && img.activeRetouch.gen === tag.gen) {
    const stream = img.activeRetouch;
    const sendCancel =
      kind === 'failed'
        ? stream.provisionalDirty
        : tag.phase === 'finish'
          ? stream.provisionalDirty
          : stream.completedChunks > 0;
    abortActiveRetouch(img, sendCancel);
    return;
  }
  if (img.finishingRetouch && img.finishingRetouch.gen === tag.gen) {
    const stream = img.finishingRetouch;
    const sendCancel =
      kind === 'failed'
        ? stream.provisionalDirty
        : tag.phase === 'finish'
          ? stream.provisionalDirty
          : stream.completedChunks > 0;
    img.finishingRetouch = null;
    restoreCloneDeltaIfNeeded(img, stream);
    if (sendCancel) {
      img.deferredBatches.unshift({
        steps: [{ step: { type: 'cancelPreview' } }],
        options: {},
      });
    }
    pumpDeferredBatches(img);
    img.ctx.syncPending();
  }
}

/** 修正ブラシ 5 種（7 UI 道具）のストリーミングドラッグを開始し、初回チャンク（`skipFirst: false`）を送る。 */
export function retouchStreamStart(tool: StreamingRetouchTool, fixedPt: Point): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.brush.framesRetouchUnavailable);
    return false;
  }
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(t.brush.indexedRetouchUnavailable);
    return false;
  }
  if (tool === 'sponge' && isGrayFormat(targetFmt)) {
    notify(t.brush.graySpongeUnavailable);
    return false;
  }
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
  }

  const tools = useToolStore.getState();
  const startPt: Point = [Math.round(fixedPt[0]), Math.round(fixedPt[1])];
  let kind: RetouchStreamSpec['kind'];
  let prevCloneDelta: Point | null = null;
  let cloneSourcePoint: Point | null = null;
  let nextCloneSource: RetouchSourceState | null = null;

  if (tool === 'cloneStamp') {
    const src = s.cloneSource;
    if (!src) {
      notify(t.brush.sourceRequired);
      return false;
    }
    prevCloneDelta = src.delta;
    cloneSourcePoint = src.point;
    const delta: Point =
      tools.cloneAligned && src.delta !== null
        ? src.delta
        : [src.point[0] - startPt[0], src.point[1] - startPt[1]];
    nextCloneSource = { point: src.point, delta };
    kind = {
      tool: 'clone',
      delta: { x: delta[0], y: delta[1] },
      flow: tools.cloneFlow,
      blend: tools.cloneBlend,
    };
  } else if (tool === 'smudge') {
    kind = { tool: 'smudge', strength: tools.retouchStrength };
  } else if (tool === 'dodge' || tool === 'burn') {
    kind = {
      tool: 'dodgeBurn',
      kind: tool,
      range: tools.dodgeBurnRange,
      exposure: tools.dodgeBurnExposure,
    };
  } else if (tool === 'sponge') {
    kind = { tool: 'sponge', mode: tools.spongeMode, flow: tools.spongeFlow };
  } else {
    kind = { tool: 'blurSharpen', kind: tool, strength: tools.retouchStrength };
  }

  // アクティブな旧ドラッグのみ取り消す（既に pointerup 済みの finishingRetouch は完了を待つ）
  if (img.activeRetouch !== null) {
    cancelRetouchStream();
  }
  strokeCancel();
  cancelGradientDrag();
  sealLayerTransform();
  sealLayerBlend();

  const spec: RetouchStreamSpec = {
    kind,
    brush: {
      shape: tools.softShape,
      size: tools.softSize,
      hardness: tools.softHardness,
      spacing: tools.softSpacing,
    },
    stabilizerPx: tools.softStabilizer,
    frame: s.frame,
  };
  const builder = new RetouchStreamBuilder(spec);
  builder.start(startPt);
  const gen = ++img.retouchStreamGen;
  img.activeRetouch = {
    kind: 'retouch',
    tool,
    builder,
    target: decision.target,
    gen,
    inFlight: false,
    provisionalDirty: false,
    completedChunks: 0,
    finishing: false,
    finishSent: false,
    prevCloneDelta,
    cloneSourcePoint,
  };

  useImageStore.setState({
    retouchStreaming: true,
    ...(nextCloneSource ? { cloneSource: nextCloneSource } : {}),
  });
  flushRetouchStream(img);
  return img.activeRetouch?.gen === gen;
}

/** ストリーミング修正ドラッグ中の `1/256 px` 座標列をバッファへ積み、待機中でなければ即 1 チャンクへ合流送信する。 */
export function retouchStreamMove(fixedPoints: readonly Point[]): void {
  const img = live();
  const stream = img?.activeRetouch;
  if (!img || !stream || stream.kind !== 'retouch') return;
  let added = false;
  for (const p of fixedPoints) {
    if (stream.builder.add(p)) added = true;
  }
  if (added) {
    flushRetouchStream(img);
  }
}

/**
 * ストリーミング修正ドラッグを終了して 1 手確定する（`pointerup`）。
 * - 先行チャンクが飛行中なら `finishing = true` で保持し、先行チャンク正常 `settle` 後にのみ `[tail?, commitPreview(step)]` を送出する（C1-1）。
 * - 先行チャンク完了済みなら即座に `[tail?, commitPreview(step)]` を送出する。
 * - まだ 1 チャンクも送っていなければ単一 `paint` 1 手として確定する（`finishingRetouch` 待機中なら完了直後へ遅延積載）。
 */
export function retouchStreamEnd(): void {
  const img = live();
  const stream = img?.activeRetouch;
  if (!img || !stream || stream.kind !== 'retouch') return;
  img.activeRetouch = null;
  const isClone = stream.tool === 'cloneStamp';

  const patch: Partial<ImageEditorState> = { retouchStreaming: false };
  if (isClone && !useToolStore.getState().cloneAligned) {
    const cur = useImageStore.getState().cloneSource;
    if (cur && cur.delta !== null) {
      patch.cloneSource = { point: cur.point, delta: null };
    }
  }
  useImageStore.setState(patch);

  if (!stream.provisionalDirty) {
    const tail = stream.builder.takeChunk();
    if (!tail) return;
    img.ctx.push([{ step: { type: 'paint', actions: [tail], target: stream.target } }]);
    return;
  }

  stream.finishing = true;
  img.finishingRetouch = stream;
  if (!stream.inFlight) {
    sendStreamFinish(img, stream);
  } else {
    // 先行チャンク完了前に `pendingSteps = true` へ即時同期し、未保存確認なしの誤閉鎖を防ぐ（R3-M2）
    img.ctx.syncPending();
  }
}

/**
 * 進行中のアクティブ修正／ゆがみドラッグを即座に打ち切り（`streamGen++`）、仮送信済みがあれば `cancelPreview` で 0 汚染破棄する。
 * `Escape`・`pointercancel`・ツール切替・レイヤー切替・`beforeSteps` から呼ばれる。
 */
export function cancelRetouchStream(): boolean {
  const img = live();
  const st = useImageStore.getState();
  const hadStore = st.retouchStreaming || st.liquifyStreaming;
  if (!img) {
    if (hadStore) useImageStore.setState({ retouchStreaming: false, liquifyStreaming: false });
    return hadStore;
  }
  const stream = img.activeRetouch;
  if (!stream && !hadStore) return false;
  abortActiveRetouch(img, stream?.provisionalDirty ?? false);
  return true;
}

/** 修復ブラシ（スポット修復 `J`／修復ブラシ `⇧J`）の 60fps 赤マスク仮描画を開始する（非ストリーミング単一確定）。 */
export function healStrokeStart(fixedPt: Point): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const tools = useToolStore.getState();
  const isSourceMode = tools.tool === 'healBrush';
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.brush.framesRetouchUnavailable);
    return false;
  }
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(t.brush.indexedRetouchUnavailable);
    return false;
  }
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  let paintBounds = canvasBounds;
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
    paintBounds = clipped;
  }

  const startPt: Point = [Math.round(fixedPt[0]), Math.round(fixedPt[1])];
  let mode: HealStrokeSpec['mode'] = { mode: 'spot' };
  let nextHealSource: RetouchSourceState | null = null;
  if (isSourceMode) {
    const src = s.healSource;
    if (!src) {
      notify(t.brush.sourceRequired);
      return false;
    }
    const delta: Point = [src.point[0] - startPt[0], src.point[1] - startPt[1]];
    mode = { mode: 'source', delta: { x: delta[0], y: delta[1] } };
    nextHealSource = { point: src.point, delta };
  }

  const spec: HealStrokeSpec = {
    mode,
    brush: {
      shape: tools.softShape,
      size: tools.softSize,
      hardness: tools.softHardness,
      spacing: tools.softSpacing,
    },
    stabilizerPx: tools.softStabilizer,
    frame: s.frame,
    bounds: paintBounds,
  };
  cancelRetouchStream();
  img.pendingPaintTarget = decision.target;
  img.controller.beginHealStroke(spec, startPt);
  useImageStore.setState({
    drawing: true,
    ...(nextHealSource ? { healSource: nextHealSource } : {}),
  });
  return true;
}

/** 修復ブラシの赤マスク仮描画へ `1/256 px` 座標列を足す。 */
export function healStrokeMove(fixedPoints: readonly Point[]): void {
  live()?.controller.extendHealStroke(fixedPoints);
}

/** グラデーションのドラッグ仮描画を始める（`startFixed` は `1/256 px` 固定小数点。M23 段 5）。 */
export function gradientStart(startFixed: Point): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  if (targetFmt === 'indexed8') {
    notify(t.brush.indexedGradientUnavailable);
    return false;
  }
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return false;
  }
  const tools = useToolStore.getState();
  if (isGrayFormat(targetFmt) && tools.gradientStops.some((st) => isChromaticRgba(st.color))) {
    notify(t.brush.grayChromaticGradientUnavailable);
    return false;
  }
  const canvasBounds = img.controller.frameBounds();
  if (!canvasBounds) return false;
  let paintBounds = canvasBounds;
  if (decision.target.type === 'layer') {
    const clipped = pixelLayerPaintBounds(s.view?.layers, decision.target.node, canvasBounds);
    if (!clipped) {
      notify(t.layers.paintBlocked.outsideCanvas);
      return false;
    }
    paintBounds = clipped;
  }
  const start: Point = [Math.round(startFixed[0]), Math.round(startFixed[1])];
  const spec: GradientSpec = {
    kind: tools.gradientKind,
    start,
    end: [start[0], start[1]],
    stops: tools.gradientStops,
    opacity: tools.gradientOpacity,
    blend: tools.gradientBlend,
    dither: tools.gradientDither,
    frame: s.frame,
    bounds: paintBounds,
  };
  img.pendingGradientTarget = decision.target;
  img.controller.beginGradient(spec);
  useImageStore.setState({
    gradientDraft: { kind: spec.kind, start, end: [start[0], start[1]] },
  });
  return true;
}

/** グラデーションドラッグの終点を更新する（`⇧` で 45° 刻みスナップ）。 */
export function gradientMove(rawFixed: Point, shift: boolean): void {
  const img = live();
  const draft = useImageStore.getState().gradientDraft;
  if (!img || !draft) return;
  const end = snapGradientEnd(draft.start, rawFixed, shift);
  img.controller.updateGradientEnd(end);
  if (end[0] !== draft.end[0] || end[1] !== draft.end[1]) {
    useImageStore.setState({ gradientDraft: { ...draft, end } });
  }
}

/** グラデーションドラッグを確定して `PaintAction::Gradient` を 1 手送信する。 */
export function gradientEnd(): void {
  const img = live();
  if (!img) return;
  const target = img.pendingGradientTarget;
  img.pendingGradientTarget = null;
  if (useImageStore.getState().gradientDraft !== null) {
    useImageStore.setState({ gradientDraft: null });
  }
  const done = img.controller.endGradient();
  if (!done) return;
  const step: EditStepDto = {
    type: 'paint',
    actions: [done.action],
    target: target ?? { type: 'backboneTail' },
  };
  const pushed = img.ctx.push([{ step, tag: { kind: 'overlay', pending: done.pending } }]);
  if (!pushed) {
    img.controller.dropPendingOverlay(done.pending);
  }
}

/** 進行中のグラデーションドラッグを取り消す（Esc・pointercancel・ツール切替）。取り消したら true。 */
export function cancelGradientDrag(): boolean {
  const img = live();
  if (img) img.pendingGradientTarget = null;
  const hadDraft = useImageStore.getState().gradientDraft !== null;
  const canceled = img?.controller.cancelGradient() ?? false;
  if (hadDraft) useImageStore.setState({ gradientDraft: null });
  return hadDraft || canceled;
}

/** 塗りつぶす（仮描きしない。画像の外は何もしない）。 */
export function fillAt(p: Point): void {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null || !img.controller.contains(p)) return;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const decision = resolvePaintTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(t.layers.paintBlocked[decision.reason]);
    return;
  }
  if (!paletteColorReady()) return;
  const tools = useToolStore.getState();
  const action = fillAction(
    {
      color: tools.color,
      tolerance: tools.tolerance,
      connectivity: tools.connectivity,
      contiguous: tools.contiguous,
      frame: s.frame,
      indexed: indexedNow(),
    },
    p,
  );
  const step: EditStepDto =
    decision.target.type === 'layer'
      ? { type: 'paint', actions: [action], targetLayer: decision.target.node }
      : decision.target.type === 'background'
        ? { type: 'paint', actions: [action], target: decision.target }
        : { type: 'paint', actions: [action] };
  if (img.ctx.push([{ step }])) {
    tools.rememberColor(tools.color);
  }
}

/**
 * 出力ヒストグラムを裏で取り直す（M19 段 5・段 7 M3）。
 * 折りたたみ中は呼ばない。古い rev や別フレームの応答は捨て、supersede (`null`) 時は取得済みにせず自動再試行する。
 */
export async function requestHistogram(attempt = 0): Promise<void> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return;
  if (!useImageStore.getState().histogramOpen) return;
  clearOutputHistTimer();
  const frame = useImageStore.getState().frame;
  const n = ++outputHistSeq;
  try {
    const got = await histogramEdit(session, frame);
    if (live() !== img || n !== outputHistSeq) return;
    if (!got) {
      if (attempt < HIST_RETRY_MAX && useImageStore.getState().histogramOpen) {
        outputHistTimer = setTimeout(() => {
          outputHistTimer = null;
          const now = useImageStore.getState();
          const rev = now.view?.rev;
          if (
            live() === img &&
            now.histogramOpen &&
            rev !== undefined &&
            (now.histogram?.rev !== rev || now.histogram?.frame !== now.frame)
          ) {
            void requestHistogram(attempt + 1);
          }
        }, HIST_RETRY_MS);
      }
      return;
    }
    const now = useImageStore.getState();
    if (now.view?.rev !== got.rev || now.frame !== got.frame) return;
    useImageStore.setState({ histogram: got });
  } catch {
    // 編集を邪魔しない（次の確定表示で取り直す）
  }
}

/**
 * ノード入力ヒストグラム（トーンカーブ・レベル補正の背景用）を独立シーケンスで取り直す（M19 段 7 M3）。
 * `histogramEdit` が `null`（並走する `edit_view` に supersede）を返しても取得済みにせず自動再試行する。
 */
export async function requestNodeHistogram(node: number, attempt = 0): Promise<void> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return;
  const s0 = useImageStore.getState();
  const rev0 = s0.view?.rev;
  const frame0 = s0.frame;
  if (rev0 === undefined) return;
  if (
    s0.nodeHistogram?.rev === rev0 &&
    s0.nodeHistogram?.frame === frame0 &&
    s0.nodeHistogram?.node === node
  ) {
    return;
  }
  if (
    attempt === 0 &&
    nodeHistInFlight &&
    nodeHistInFlight.rev === rev0 &&
    nodeHistInFlight.frame === frame0 &&
    nodeHistInFlight.node === node
  ) {
    return;
  }
  clearNodeHistTimer();
  const n = ++nodeHistSeq;
  nodeHistInFlight = { rev: rev0, frame: frame0, node };
  try {
    const got = await histogramEdit(session, frame0, { type: 'nodeInput', node });
    if (live() !== img || n !== nodeHistSeq) return;
    nodeHistInFlight = null;
    if (!got) {
      if (attempt < HIST_RETRY_MAX) {
        nodeHistTimer = setTimeout(() => {
          nodeHistTimer = null;
          if (live() !== img) return;
          if (useEditorStore.getState().selected !== node) return;
          void requestNodeHistogram(node, attempt + 1);
        }, HIST_RETRY_MS);
      }
      return;
    }
    const now = useImageStore.getState();
    if (now.view?.rev !== got.rev || now.frame !== got.frame || got.node !== node) return;
    useImageStore.setState({ nodeHistogram: got });
  } catch {
    if (n === nodeHistSeq) nodeHistInFlight = null;
  }
}

/**
 * スポイト：等倍の今の値の 1 画素を色にする（クリックのときだけ。画像の外は何もしない）。応えの順は約束されないので、
 * 最後にクリックした画素の応えだけを使う。
 */
export async function sampleAt(p: Point): Promise<void> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session || !img.controller.contains(p)) return;
  const n = ++sampleSeq;
  try {
    const got = await sampleEdit(session, useImageStore.getState().frame, p[0], p[1]);
    if (live() !== img || n !== sampleSeq || !got) return;
    useToolStore.getState().setColor({ rgba: [...got.rgba], index: got.index });
  } catch (error) {
    if (live() !== img || n !== sampleSeq) return;
    notify(t.sampleFailed(isIpcError(error) ? error.message : String(error)));
  }
}

// ===== レイヤー選択・移動／軸平行拡大縮小・画像レイヤー追加（M22 段 5） =====

/** 単一スロットの未送信 `SetLayerTransform(preview)` があれば 1 件だけ送る。 */
function flushTransformPreview(img: ImageRuntime): void {
  if (img.transformPreviewInFlight) return;
  const slot = img.pendingTransformPreview;
  if (!slot || slot.gen !== img.transformPreviewGen) {
    img.pendingTransformPreview = null;
    return;
  }
  img.pendingTransformPreview = null;
  img.transformHasPreviewed = true;
  img.transformPreviewInFlight = true;
  img.ctx.send([{ step: slot.step }]);
}

/**
 * 選択中レイヤーを切り替える（段 6 の右パネル `［レイヤー｜操作］` からも直接呼ぶ公開 API）。
 * `openAdjust = true`（既定）かつレイヤータブ表示中に調整レイヤーを選ぶ（または閉じた後に再クリックする）と
 * 案 L4 フローティング・ガラス編集面を自動で開く（design.md L180・S-M2）。
 */
export function selectLayer(id: number | null, options: { openAdjust?: boolean } = {}): void {
  const openAdjust = options.openAdjust ?? true;
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const prev = s.selectedLayerId;
  const nextIds = id !== null ? [id] : [];
  const sameMulti =
    s.selectedLayerIds.length === nextIds.length &&
    s.selectedLayerIds.every((v, i) => v === nextIds[i]);
  const nextLayer = findLayer(s.view?.layers, id);
  const canAutoOpenAdjust =
    openAdjust &&
    s.rightTab === 'layers' &&
    nextLayer !== null &&
    nextLayer.kind === 'adjustment' &&
    nextLayer.opNode !== null;

  const shouldCommitTextEdit = Boolean(
    s.textEdit && (s.textEdit.isNew || s.textEdit.layerId !== id),
  );
  const shouldCommitPenDraft = Boolean(
    s.penCreateDraft &&
    (s.penCreateDraft.targetLayerId === null || s.penCreateDraft.targetLayerId !== id),
  );

  if (
    prev === id &&
    sameMulti &&
    (id !== null || s.backgroundSelected === isLayerDocument(s.view?.layers)) &&
    !shouldCommitTextEdit &&
    !shouldCommitPenDraft
  ) {
    // すでに選択中の調整レイヤー行を（× / Esc で閉じた後に）再クリックしたときは案 L4 編集面を再オープン
    if (canAutoOpenAdjust && s.floatingEditor === null) {
      openFloatingEditor(nextLayer.id, 'adjust');
    }
    return;
  }
  if (shouldCommitTextEdit && !commitTextEdit()) return;
  strokeCancel();
  cancelGradientDrag();
  cancelRetouchStream();
  cancelFreeTransform();
  cancelPerspective();
  if (s.textDragBox) useImageStore.setState({ textDragBox: null });
  cancelLayerTransformDrag();
  sealLayerTransform();
  cancelLayerBlend();
  sealLayerBlend();
  if (!useImageStore.getState().textEdit) {
    cancelLayerTextPreview();
    sealLayerText();
  }
  if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
  if (s.shapeHandleDraft) cancelShapeHandleDrag();
  if (s.penHandleDraft) cancelPenHandleDrag();
  if (shouldCommitPenDraft) commitPenCreateDraft();
  if (s.penSelection && s.penSelection.layerId !== id) {
    useImageStore.setState({ penSelection: null });
  }
  cancelLayerShapePreview();
  sealLayerShape();
  cancelLayerEffectsPreview();
  sealLayerEffects();
  const img = live();
  if (img) {
    img.transformCommitSeq++;
    img.transformCommitFlying = null;
  }
  // 案 L4 編集面：開いている間の追従・不可レイヤーでの自動閉鎖、および調整レイヤー選択時の自動オープン
  let nextFloating = s.floatingEditor;
  if (nextFloating !== null && nextFloating.layerId !== id) {
    if (nextLayer) {
      const tabs = availableFloatingTabs(nextLayer);
      if (nextFloating.tab === 'mask' && tabs.includes('mask')) {
        nextFloating = { layerId: nextLayer.id, tab: 'mask' };
      } else if (nextFloating.tab === 'effects' && tabs.includes('effects')) {
        nextFloating = { layerId: nextLayer.id, tab: 'effects' };
      } else if (nextLayer.kind === 'adjustment' && tabs.includes('adjust')) {
        nextFloating = { layerId: nextLayer.id, tab: 'adjust' };
        if (nextLayer.opNode !== null) {
          useEditorStore.setState({ selected: nextLayer.opNode, selectedBy: 'pointer' });
        }
      } else if (nextLayer.kind === 'text' && tabs.includes('text')) {
        nextFloating = { layerId: nextLayer.id, tab: 'text' };
      } else if (nextLayer.kind === 'shape' && tabs.includes('shape')) {
        nextFloating = { layerId: nextLayer.id, tab: 'shape' };
      } else if (nextLayer.hasMask && tabs.includes('mask')) {
        nextFloating = { layerId: nextLayer.id, tab: 'mask' };
      } else {
        nextFloating = null;
      }
    } else {
      nextFloating = null;
    }
    if (s.maskPaintMode) stopMaskPaintMode();
    if (s.nodeMaskOverlay) clearNodeMaskOverlay();
  } else if (nextFloating === null && canAutoOpenAdjust) {
    nextFloating = { layerId: nextLayer.id, tab: 'adjust' };
    useEditorStore.setState({ selected: nextLayer.opNode!, selectedBy: 'pointer' });
  }
  useImageStore.setState({
    selectedLayerId: id,
    selectedLayerIds: nextIds,
    backgroundSelected: id === null && isLayerDocument(s.view?.layers),
    pendingTransformRect: null,
    floatingEditor: nextFloating,
  });
  // 新しいターゲットの画素形式に合わない道具（不透明ターゲットの消しゴム・Indexed8 の M23 道具・Gray* のスポンジ）なら安全な既定ブラシへ戻す
  const tools = useToolStore.getState();
  const targetFmt = targetPixelFormat(s.view, id);
  const fallbackBrush = defaultBrushFor(s.pixelArt, targetFmt);
  if (tools.tool === 'eraser' && s.view && !canUseEraser(s.view, id)) {
    tools.setTool(fallbackBrush);
  } else if (targetFmt === 'indexed8' && isIndexed8UnsupportedTool(tools.tool)) {
    tools.setTool('pen');
  } else if (isGrayFormat(targetFmt) && tools.tool === 'sponge') {
    tools.setTool(fallbackBrush);
  }
}

/** 複数選択（⌘ クリックでトグル、⇧ クリックで表示行順の範囲選択）。 */
export function selectLayerWithModifiers(
  id: number,
  mods: { meta?: boolean; shift?: boolean },
): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const es = useEditorStore.getState();
  let nextPrimary: number | null = null;
  let nextIds: number[] | null = null;

  if (mods.shift && s.selectedLayerId !== null) {
    const rows = buildVisibleLayerRows(s.view?.layers, new Set(s.collapsedLayerGroups), es.doc);
    const a = rows.findIndex((r) => r.layer.id === s.selectedLayerId);
    const b = rows.findIndex((r) => r.layer.id === id);
    if (a >= 0 && b >= 0) {
      const lo = Math.min(a, b);
      const hi = Math.max(a, b);
      nextPrimary = id;
      nextIds = rows.slice(lo, hi + 1).map((r) => r.layer.id);
    }
  }
  if (nextIds === null && mods.meta) {
    const exists = s.selectedLayerIds.includes(id);
    if (exists) {
      const next = s.selectedLayerIds.filter((v) => v !== id);
      if (next.length === 0) {
        nextPrimary = id;
        nextIds = [id];
      } else {
        nextPrimary =
          s.selectedLayerId === id ? (next[next.length - 1] ?? null) : s.selectedLayerId;
        nextIds = next;
      }
    } else {
      nextPrimary = id;
      nextIds = [...s.selectedLayerIds, id];
    }
  }

  if (nextIds !== null) {
    const shouldCommitTextEdit = Boolean(
      s.textEdit && (s.textEdit.isNew || s.textEdit.layerId !== nextPrimary),
    );
    const shouldCommitPenDraft = Boolean(
      s.penCreateDraft &&
      (s.penCreateDraft.targetLayerId === null || s.penCreateDraft.targetLayerId !== nextPrimary),
    );
    const unchanged =
      !s.backgroundSelected &&
      s.selectedLayerId === nextPrimary &&
      s.selectedLayerIds.length === nextIds.length &&
      s.selectedLayerIds.every((v, i) => v === nextIds[i]);
    if (unchanged && !shouldCommitTextEdit && !shouldCommitPenDraft) return;
    if (shouldCommitTextEdit && !commitTextEdit()) return;
    if (s.textDragBox) useImageStore.setState({ textDragBox: null });
    if (!useImageStore.getState().textEdit) {
      cancelLayerTextPreview();
      sealLayerText();
    }
    if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
    if (s.shapeHandleDraft) cancelShapeHandleDrag();
    if (s.penHandleDraft) cancelPenHandleDrag();
    if (shouldCommitPenDraft) {
      commitPenCreateDraft();
    }
    if (s.penSelection && s.penSelection.layerId !== nextPrimary) {
      useImageStore.setState({ penSelection: null });
    }
    cancelLayerShapePreview();
    sealLayerShape();
    cancelLayerEffectsPreview();
    sealLayerEffects();
    strokeCancel();
    cancelGradientDrag();
    cancelRetouchStream();
    cancelFreeTransform();
    cancelPerspective();
    useImageStore.setState({
      selectedLayerId: nextPrimary,
      selectedLayerIds: nextIds,
      backgroundSelected: false,
    });
    return;
  }
  selectLayer(id);
}

/** 右パネルの `［レイヤー｜操作］` タブを切り替える（M22 段 6）。 */
export function setImageRightTab(tab: ImageRightTab): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  if (tab === 'layers' && isMultiFrameImage(s.view, useEditorStore.getState().source)) return;
  if (s.rightTab === tab) return;
  if (tab === 'ops') {
    if (s.floatingEditor) closeFloatingEditor();
    else {
      if (s.maskPaintMode) stopMaskPaintMode();
      if (s.nodeMaskOverlay) clearNodeMaskOverlay();
    }
  }
  useImageStore.setState({ rightTab: tab });
}

/** グループの折りたたみ状態を切り替える（セッションローカル）。 */
export function toggleLayerGroupCollapsed(groupId: number): void {
  const prev = useImageStore.getState().collapsedLayerGroups;
  const next = prev.includes(groupId) ? prev.filter((id) => id !== groupId) : [...prev, groupId];
  useImageStore.setState({ collapsedLayerGroups: next });
}

/** 案 L4 フローティング・ガラス編集面を開く（文字／図形／調整／効果／マスク対応。M25 段 5）。 */
export function openFloatingEditor(layerId: number, tab: FloatingEditorTab): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) return;
  const layer = findLayer(s.view?.layers, layerId);
  if (!layer) return;
  if (tab === 'effects' && (layer.kind === 'adjustment' || layer.kind === 'passThroughGroup')) {
    notify(t.text.effectsUnsupportedNotice);
    return;
  }
  const tabs = availableFloatingTabs(layer);
  if (tabs.length === 0) return;
  if (s.textEdit && (s.textEdit.isNew || s.textEdit.layerId !== layerId) && !commitTextEdit()) {
    return;
  }
  if (
    s.penCreateDraft &&
    (s.penCreateDraft.targetLayerId === null || s.penCreateDraft.targetLayerId !== layerId)
  ) {
    commitPenCreateDraft();
  }
  const switchingLayer = s.selectedLayerId !== layerId;
  const switchingFloating = s.floatingEditor !== null && s.floatingEditor.layerId !== layerId;
  if (switchingLayer) {
    if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
    if (s.shapeHandleDraft) cancelShapeHandleDrag();
    if (s.penHandleDraft) cancelPenHandleDrag();
    if (s.penSelection && s.penSelection.layerId !== layerId) {
      useImageStore.setState({ penSelection: null });
    }
  }
  if ((switchingLayer || switchingFloating) && !useImageStore.getState().textEdit) {
    cancelLayerTextPreview();
    sealLayerText();
  }
  if (
    (switchingLayer || switchingFloating) &&
    useImageStore.getState().shapeHandleDraft === null &&
    useImageStore.getState().penHandleDraft === null
  ) {
    cancelLayerShapePreview();
    sealLayerShape();
  }
  if (switchingLayer || switchingFloating) {
    cancelLayerEffectsPreview();
    sealLayerEffects();
  }
  const effectiveTab: FloatingEditorTab = tabs.includes(tab) ? tab : tabs[0]!;
  if (s.maskPaintMode && s.maskPaintMode.node !== layerId) stopMaskPaintMode();
  if (s.nodeMaskOverlay && s.nodeMaskOverlay.node !== layerId) clearNodeMaskOverlay();
  if (effectiveTab === 'adjust' && layer.opNode !== null) {
    useEditorStore.setState({ selected: layer.opNode, selectedBy: 'pointer' });
  }
  if (effectiveTab === 'text') {
    void ensureLibraryFonts();
  }
  useImageStore.setState({
    rightTab: 'layers',
    selectedLayerId: layerId,
    selectedLayerIds: [layerId],
    backgroundSelected: false,
    floatingEditor: { layerId, tab: effectiveTab },
  });
}

/** 案 L4 フローティング編集面の内部タブを切り替える（M25 段 5 多タブ対応）。 */
export function setFloatingEditorTab(tab: FloatingEditorTab): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const cur = s.floatingEditor;
  if (!cur || cur.tab === tab) return;
  const layer = findLayer(s.view?.layers, cur.layerId);
  if (!layer) return;
  const tabs = availableFloatingTabs(layer);
  if (!tabs.includes(tab)) return;
  if (tab !== 'mask') {
    if (s.maskPaintMode) stopMaskPaintMode();
    if (s.nodeMaskOverlay) clearNodeMaskOverlay();
  }
  if (cur.tab === 'text' && s.textEdit === null) {
    cancelLayerTextPreview();
    sealLayerText();
  }
  if (cur.tab === 'shape' && s.shapeHandleDraft === null && s.penHandleDraft === null) {
    cancelLayerShapePreview();
    sealLayerShape();
  }
  if (cur.tab === 'effects') {
    cancelLayerEffectsPreview();
    sealLayerEffects();
  }
  if (tab === 'adjust' && layer.opNode !== null) {
    useEditorStore.setState({ selected: layer.opNode, selectedBy: 'pointer' });
  }
  if (tab === 'text') {
    void ensureLibraryFonts();
  }
  useImageStore.setState({ floatingEditor: { layerId: cur.layerId, tab } });
}

/** 案 L4 フローティング・ガラス編集面を閉じ、連動するマスク筆編集・覆い表示・未確定文字プレビューも確実に終了する。 */
export function closeFloatingEditor(): boolean {
  const s = useImageStore.getState();
  if (s.floatingEditor === null || s.mlBusy !== null) return false;
  if (s.maskPaintMode) stopMaskPaintMode();
  if (s.nodeMaskOverlay) clearNodeMaskOverlay();
  if (s.textEdit === null) {
    cancelLayerTextPreview();
  }
  sealLayerText();
  if (s.shapeHandleDraft === null && s.penHandleDraft === null) {
    cancelLayerShapePreview();
  }
  sealLayerShape();
  cancelLayerEffectsPreview();
  sealLayerEffects();
  useImageStore.setState({ floatingEditor: null });
  return true;
}

// ===== レイヤー合成モード・不透明度（単一スロット preview 合流）＆ 構造編集手（M22 段 6） =====

function flushBlendPreview(img: ImageRuntime): void {
  if (img.blendPreviewInFlight) return;
  const slot = img.pendingBlendPreview;
  if (!slot || slot.gen !== img.blendPreviewGen) {
    img.pendingBlendPreview = null;
    return;
  }
  img.pendingBlendPreview = null;
  img.blendHasPreviewed = true;
  img.blendPreviewInFlight = true;
  img.ctx.send([{ step: slot.step }]);
}

/** 不透明度スライダードラッグ中の仮更新（単一スロット最新合流）。 */
export function previewLayerBlend(layerId: number, opacity: number): void {
  const img = opened();
  if (!img) return;
  const clamped = Math.min(1, Math.max(0, opacity));
  img.pendingBlendPreview = {
    step: { type: 'setLayerBlend', layer: layerId, opacity: clamped, commitMode: 'preview' },
    gen: img.blendPreviewGen,
  };
  flushBlendPreview(img);
}

/** 不透明度スライダーを離して 1 手確定する（完了待機用チケット番号を返す。M22 段 6 M3）。 */
export function commitLayerBlend(layerId: number, opacity: number): number | null {
  const img = live();
  if (!img) return null;
  img.blendPreviewGen++;
  img.pendingBlendPreview = null;
  img.blendPreviewInFlight = false;
  img.blendPreviewFlyingSeq = null;
  img.blendHasPreviewed = false;
  img.blendMergePending = false;
  const clamped = Math.min(1, Math.max(0, opacity));
  const ok = img.ctx.send([
    { step: { type: 'setLayerBlend', layer: layerId, opacity: clamped, commitMode: 'step' } },
  ]);
  if (!ok) return null;
  return img.ctx.pushedCount();
}

/** 進行中の不透明度スライダードラッグを中止する（`Escape`・`pointercancel`・アンマウント）。 */
export function cancelLayerBlend(): boolean {
  const img = live();
  if (!img) return false;
  const had = img.blendHasPreviewed || img.pendingBlendPreview !== null;
  if (!had) return false;
  img.blendPreviewGen++;
  img.pendingBlendPreview = null;
  img.blendPreviewInFlight = false;
  img.blendPreviewFlyingSeq = null;
  const sendCancel = img.blendHasPreviewed;
  img.blendHasPreviewed = false;
  if (sendCancel) img.ctx.send([{ step: { type: 'cancelPreview' } }]);
  return true;
}

/** 合成モードを 1 手で変更する（グループは `passThrough` ⇔ 分離モード切替にも対応）。 */
export function setLayerBlendMode(layerId: number, mode: EditLayerModeDto): boolean {
  const img = opened();
  if (!img) return false;
  img.blendMergePending = false;
  return img.ctx.push(
    [{ step: { type: 'setLayerBlend', layer: layerId, mode, commitMode: 'step' } }],
    { selectCreated: true },
  );
}

/** 不透明度数値欄の `merge` / `step` 更新（完了待機用チケット番号を返す）。 */
export function setLayerOpacityField(
  layerId: number,
  opacity: number,
  commitMode: 'merge' | 'step' = 'merge',
): number | null {
  const img = opened();
  if (!img) return null;
  const clamped = Math.min(1, Math.max(0, opacity));
  const ok = img.ctx.push(
    [{ step: { type: 'setLayerBlend', layer: layerId, opacity: clamped, commitMode } }],
    { selectCreated: true },
  );
  if (!ok) return null;
  img.blendMergePending = commitMode === 'merge';
  return img.ctx.pushedCount();
}

/** 不透明度数値欄の `merge` まとめを閉じる（未封印の `merge` があるときだけ送る）。 */
export function sealLayerBlend(): void {
  const img = opened();
  if (!img || !img.blendMergePending) return;
  img.blendMergePending = false;
  img.ctx.send([{ step: { type: 'seal' } }]);
}

/** 新規画素レイヤーを選択レイヤー直上（または指定先）へ追加する（⇧⌘N・［+ 画素］）。 */
export function addPixelLayer(options?: {
  target?: EditChainTargetDto;
  at?: number | null;
  name?: string | null;
}): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const ins = options?.target
    ? { target: options.target, at: options.at ?? null }
    : insertTargetAboveLayer(s.view?.layers, s.selectedLayerId, s.backgroundSelected);
  useImageStore.setState({ rightTab: 'layers' });
  return img.ctx.push(
    [
      {
        step: {
          type: 'addPixelLayer',
          target: ins.target,
          at: ins.at,
          name: options?.name ?? null,
        },
      },
    ],
    { selectCreated: true },
  );
}

/** 調整・効果レイヤーを選択レイヤー直上へ追加し、作成後に案 L4 編集面を開く（［+ 調整 ▾］）。 */
export function addAdjustmentLayer(
  opId: string,
  options?: {
    target?: EditChainTargetDto;
    at?: number | null;
    name?: string | null;
    attachSelection?: boolean;
  },
): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const desc = opSpec(opId);
  if (!desc) return false;
  const ins = options?.target
    ? { target: options.target, at: options.at ?? null }
    : insertTargetAboveLayer(s.view?.layers, s.selectedLayerId, s.backgroundSelected);
  const params = defaultParams(desc, outputSize());
  useImageStore.setState({ rightTab: 'layers' });
  img.openFloatingOnCreated = 'adjust';
  const ok = img.ctx.push(
    [
      {
        step: {
          type: 'addAdjustmentLayer',
          op: desc.id,
          v: desc.version,
          params,
          target: ins.target,
          at: ins.at,
          name: options?.name ?? null,
          attachSelection: options?.attachSelection ?? false,
        },
      },
    ],
    { selectCreated: true },
  );
  if (!ok) img.openFloatingOnCreated = null;
  return ok;
}

/** 空のグループレイヤーを選択レイヤー直上へ追加する（Clip 鎖内は自動で分離グループ）。 */
export function addGroupLayer(options?: {
  target?: EditChainTargetDto;
  at?: number | null;
  passThrough?: boolean;
  name?: string | null;
}): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const ins = options?.target
    ? { target: options.target, at: options.at ?? null }
    : insertTargetAboveLayer(s.view?.layers, s.selectedLayerId, s.backgroundSelected);
  const passThrough = ins.target.type === 'clip' ? false : (options?.passThrough ?? true);
  useImageStore.setState({ rightTab: 'layers' });
  return img.ctx.push(
    [
      {
        step: {
          type: 'addGroupLayer',
          target: ins.target,
          at: ins.at,
          passThrough,
          name: options?.name ?? null,
        },
      },
    ],
    { selectCreated: true },
  );
}

/** 選択レイヤー（複数または単一）を 1 手でグループ化する（⌘G）。 */
export function groupSelectedLayers(ids?: readonly number[], passThrough?: boolean): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const targetIds =
    ids && ids.length > 0
      ? [...ids]
      : s.selectedLayerIds.length > 0
        ? [...s.selectedLayerIds]
        : s.selectedLayerId !== null
          ? [s.selectedLayerId]
          : [];
  if (!canGroupLayers(s.view?.layers, targetIds)) return false;
  const first = findLayer(s.view?.layers, targetIds[0] ?? null);
  const effectivePassThrough = first?.chain.type === 'clip' ? false : (passThrough ?? true);
  useImageStore.setState({ rightTab: 'layers' });
  return img.ctx.push(
    [
      {
        step: {
          type: 'groupLayers',
          layers: targetIds,
          passThrough: effectivePassThrough,
          name: null,
        },
      },
    ],
    { selectCreated: true },
  );
}

/** 選択中のグループを解除して親鎖へ展開する（⇧⌘G）。 */
export function ungroupSelectedLayer(layerId?: number): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const id = layerId ?? s.selectedLayerId;
  const layer = findLayer(s.view?.layers, id);
  if (!layer || !canUngroupLayer(s.view?.layers, layer)) return false;
  return img.ctx.push([{ step: { type: 'ungroupLayer', layer: layer.id } }]);
}

/** 選択レイヤーを直上へ複製する（⌘J）。 */
export function duplicateSelectedLayer(layerId?: number): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const id = layerId ?? s.selectedLayerId;
  const layer = findLayer(s.view?.layers, id);
  if (!layer) return false;
  return img.ctx.push([{ step: { type: 'duplicateLayer', layer: layer.id } }], {
    selectCreated: true,
  });
}

/** 選択レイヤーを削除する（⌫・右クリック「削除」）。 */
export function removeSelectedLayer(layerId?: number): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const id = layerId ?? s.selectedLayerId;
  const layer = findLayer(s.view?.layers, id);
  if (!layer || !canRemoveLayer(s.view?.layers, layer)) return false;
  return img.ctx.push([{ step: { type: 'removeLayer', layer: layer.id } }]);
}

/** レイヤーを別位置・別階層へ 1 手で移動する（D&D・⌥⌘↑/↓）。 */
export function moveLayerStep(layerId: number, target: EditChainTargetDto, at: number): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  if (!canMoveLayer(s.view?.layers, layerId, target, at)) return false;
  return img.ctx.push([{ step: { type: 'moveLayer', layer: layerId, target, at } }]);
}

/** レイヤーの可視状態を切り替える。 */
export function setLayerVisible(layerId: number, visible: boolean): boolean {
  const img = opened();
  if (!img) return false;
  return img.ctx.push([{ step: { type: 'setLayerVisible', layer: layerId, visible } }]);
}

/** レイヤー名またはロック状態を 0 タイル再描画で更新する（`Step::SetLayerMeta`）。 */
export function setLayerMeta(
  layerId: number,
  patch: { name?: string | null; clearName?: boolean; locked?: boolean | null },
): boolean {
  const img = opened();
  if (!img) return false;
  return img.ctx.push([
    {
      step: {
        type: 'setLayerMeta',
        layer: layerId,
        name: patch.name ?? null,
        clearName: patch.clearName ?? false,
        locked: patch.locked ?? null,
      },
    },
  ]);
}

/** クリッピングマスクを作成／解除する（⌥⌘G）。 */
export function toggleLayerClipped(layerId?: number): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const id = layerId ?? s.selectedLayerId;
  const layer = findLayer(s.view?.layers, id);
  if (!layer || !canToggleClip(s.view?.layers, layer)) return false;
  return img.ctx.push([
    { step: { type: 'setLayerClipped', layer: layer.id, clipped: !layer.clipped } },
  ]);
}

/** レイヤーマスクを追加し、完了後に案 L4 フローティング編集面の「マスク」タブを開く。 */
export function addLayerMask(layerId: number, init: EditLayerMaskInitDto): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const layer = findLayer(s.view?.layers, layerId);
  if (!layer || layer.locked) return false;
  img.openFloatingOnCreated = 'mask';
  const ok = img.ctx.push([{ step: { type: 'addLayerMask', layer: layerId, init } }], {
    selectCreated: true,
  });
  if (!ok) img.openFloatingOnCreated = null;
  return ok;
}

/** レイヤー本体を残したままレイヤーマスクのみを削除する（`Step::RemoveLayerMask`）。 */
export function removeLayerMask(layerId: number): boolean {
  const img = opened();
  const s = useImageStore.getState();
  if (!img) return false;
  const layer = findLayer(s.view?.layers, layerId);
  if (!layer || layer.locked || !layer.hasMask) return false;
  if (s.maskPaintMode?.node === layerId) stopMaskPaintMode();
  if (s.nodeMaskOverlay?.node === layerId) clearNodeMaskOverlay();
  return img.ctx.push([{ step: { type: 'removeLayerMask', layer: layerId } }]);
}

/** 下のレイヤー（または背景）と 1 手で結合する。 */
export function mergeDownLayer(layerId?: number): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const id = layerId ?? s.selectedLayerId;
  const layer = findLayer(s.view?.layers, id);
  if (!layer || !canMergeDown(s.view?.layers, layer, es.recipe !== null)) return false;
  return img.ctx.push([{ step: { type: 'mergeDown', layer: layer.id } }], { selectCreated: true });
}

/** 複数選択中のレイヤーを 1 枚の画素レイヤーへ結合する。 */
export function mergeSelectedLayers(ids?: readonly number[]): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  const targetIds = ids && ids.length > 0 ? [...ids] : [...s.selectedLayerIds];
  if (!canMergeLayers(s.view?.layers, targetIds, es.recipe !== null)) return false;
  return img.ctx.push([{ step: { type: 'mergeLayers', layers: targetIds } }], {
    selectCreated: true,
  });
}

/** 画像全体を 1 枚に統合（平坦化）する。 */
export function flattenAllLayers(): boolean {
  const img = opened();
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (!img || isMultiFrameImage(s.view, es.source)) return false;
  if (!canFlattenLayers(s.view?.layers, es.recipe !== null)) return false;
  return img.ctx.push([{ step: { type: 'flattenLayers' } }]);
}

/**
 * 表示中のレイヤー一覧（上＝前面・下＝背面、折りたたみ子孫除外）に沿って上下に選択移動する（↑/↓）。
 * レイヤー文書時は最下部の「背景」ターゲット行（`null`）も遷移列末尾に含める（最背面 → ↓ で背景、背景 → ↑ で最背面、背景 → ↓ は停止）。
 */
export function selectAdjacentLayer(delta: -1 | 1): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const layers = s.view?.layers;
  const rows = buildVisibleLayerRows(layers, new Set(s.collapsedLayerGroups), es.doc);
  if (rows.length === 0) return false;
  const hasBackground = isLayerDocument(layers);
  const slots: (number | null)[] = hasBackground
    ? [...rows.map((r) => r.layer.id), null]
    : rows.map((r) => r.layer.id);
  const cur =
    s.selectedLayerId !== null
      ? slots.indexOf(s.selectedLayerId)
      : hasBackground
        ? slots.length - 1
        : -1;
  const nextIdx =
    cur < 0
      ? delta > 0
        ? 0
        : slots.length - 1
      : Math.max(0, Math.min(slots.length - 1, cur + delta));
  if (nextIdx === cur) return false;
  const nextId = slots[nextIdx];
  if (nextId === undefined) return false;
  selectLayer(nextId);
  return true;
}

/** 選択レイヤーを所属鎖内で 1 つ前面（`delta = -1`：↑）または 1 つ背面（`delta = 1`：↓）へ移動する（⌥⌘↑/⌥⌘↓）。 */
export function moveSelectedLayerInChain(delta: -1 | 1): boolean {
  const s = useImageStore.getState();
  const layer = findLayer(s.view?.layers, s.selectedLayerId);
  if (!layer || !s.view?.layers) return false;
  const items = chainItemsOf(s.view.layers, layer.chain);
  // 視覚上（delta = -1）は indexInChain + 1（前面）、視覚下（delta = +1）は indexInChain - 1（背面）
  const nextAt = layer.indexInChain + (delta < 0 ? 1 : -1);
  if (nextAt < 0 || nextAt >= items.length) return false;
  return moveLayerStep(layer.id, layer.chain, nextAt);
}

/** 対象レイヤーの現在表示・計算基準矩形（ドラッグ中仮矩形 → 応答待ち楽観矩形 → `view.layers` 矩形）。 */
export function effectiveTransformRectFor(layerId: number, fallbackRect: Rect): Rect {
  const s = useImageStore.getState();
  if (s.transformDraft && s.transformDraft.layerId === layerId) return s.transformDraft.rect;
  if (s.pendingTransformRect && s.pendingTransformRect.layerId === layerId) {
    return s.pendingTransformRect.rect;
  }
  return fallbackRect;
}

/** 移動・拡大縮小ドラッグを開始し、バウンディングボックスの即時仮矩形を置く。 */
export function beginLayerTransformDrag(
  layerId: number,
  kind: 'move' | 'resize',
  rect: Rect,
): void {
  sealLayerTransform();
  useImageStore.setState({ transformDraft: { layerId, kind, rect } });
}

/**
 * 移動・拡大縮小ドラッグ中の更新：
 * - 手元の `transformDraft` を 60fps で即時追従させつつ、
 * - Rust への `SetLayerTransform(preview)` は単一スロット最新合流で送り IPC 氾濫・順序逆転を防ぐ。
 */
export function previewLayerTransformDrag(draft: TransformDraftState, step: EditStepDto): void {
  useImageStore.setState({ transformDraft: draft });
  const img = opened();
  if (!img) return;
  img.pendingTransformPreview = { step, gen: img.transformPreviewGen };
  flushTransformPreview(img);
}

/**
 * 移動・拡大縮小ドラッグを終了して確定する（`finalStep === null` は変化なし：プレビュー済みなら `cancelPreview` のみ送り履歴を汚さない）。
 * `finalRect` が渡された場合は確定応答到着まで楽観的に `pendingTransformRect` を保持してスナップバックを防ぐ。
 */
export function commitLayerTransformDrag(
  finalStep: EditStepDto | null,
  finalRect: Rect | null = null,
): void {
  const img = live();
  if (!img) {
    useImageStore.setState({ transformDraft: null, pendingTransformRect: null });
    return;
  }
  img.transformPreviewGen++;
  img.pendingTransformPreview = null;
  img.transformPreviewInFlight = false;
  img.transformPreviewFlyingSeq = null;
  const hadPreview = img.transformHasPreviewed;
  img.transformHasPreviewed = false;
  if (finalStep === null) {
    useImageStore.setState({ transformDraft: null });
    if (hadPreview) img.ctx.send([{ step: { type: 'cancelPreview' } }]);
    return;
  }
  img.transformMergePending = false;
  const commitSeq = ++img.transformCommitSeq;
  const layerId = finalStep.type === 'setLayerTransform' ? finalStep.layer : null;
  useImageStore.setState({
    transformDraft: null,
    pendingTransformRect:
      layerId !== null && finalRect !== null
        ? { layerId, seq: commitSeq, rect: { ...finalRect } }
        : null,
  });
  img.ctx.send([{ step: finalStep }]);
}

/**
 * 進行中の移動・拡大縮小ドラッグを中止し、送信済みプレビューがあれば `cancelPreview` のみを送る（`Escape`・`pointercancel`・ツール切替）。
 * 中止したら true。
 */
export function cancelLayerTransformDrag(): boolean {
  const img = live();
  const hadDraft = useImageStore.getState().transformDraft !== null;
  const hadPreview = img
    ? img.transformHasPreviewed || img.pendingTransformPreview !== null
    : false;
  if (!hadDraft && !hadPreview) return false;
  if (hadDraft) useImageStore.setState({ transformDraft: null });
  if (img) {
    img.transformPreviewGen++;
    img.pendingTransformPreview = null;
    img.transformPreviewInFlight = false;
    img.transformPreviewFlyingSeq = null;
    const sendCancel = img.transformHasPreviewed;
    img.transformHasPreviewed = false;
    if (sendCancel) img.ctx.send([{ step: { type: 'cancelPreview' } }]);
  }
  return true;
}

/** 矢印キーや下部カプセルの `merge` 変形手を封印する（`seal`）。 */
export function sealLayerTransform(): void {
  const img = opened();
  if (!img || !img.transformMergePending) return;
  img.transformMergePending = false;
  img.ctx.send([{ step: { type: 'seal' } }]);
}

/** 矢印キーで選択レイヤーを 1px / ⇧10px 微調整する（`merge` で連続打鍵を 1 Undo 手にまとめる）。 */
export function nudgeSelectedLayer(dx: number, dy: number): boolean {
  const img = opened();
  if (!img || (dx === 0 && dy === 0)) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const target = resolveLayerTransformTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (target.mode === 'disabled') return false;
  cancelLayerTransformDrag();
  const baseRect = effectiveTransformRectFor(target.layer.id, target.rect);
  const nextRect: Rect = { ...baseRect, x: baseRect.x + dx, y: baseRect.y + dy };
  const commitSeq = ++img.transformCommitSeq;
  img.transformMergePending = true;
  useImageStore.setState({
    pendingTransformRect: { layerId: target.layer.id, seq: commitSeq, rect: nextRect },
  });
  img.ctx.send([
    {
      step: {
        type: 'setLayerTransform',
        layer: target.layer.id,
        delta: { x: dx, y: dy },
        commitMode: 'merge',
      },
    },
  ]);
  return true;
}

/** 下部カプセルの `X / Y / W / H`・補間から選択レイヤーの変形を送る。 */
export function applyLayerTransformFields(patch: {
  x?: number;
  y?: number;
  width?: number;
  height?: number;
  interpolation?: EditLayerInterpolationDto;
  commitMode?: 'merge' | 'step';
}): boolean {
  const img = opened();
  if (!img) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const target = resolveLayerTransformTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (target.mode === 'disabled') return false;
  cancelLayerTransformDrag();
  const commitMode = patch.commitMode ?? 'merge';
  const baseRect = effectiveTransformRectFor(target.layer.id, target.rect);

  if (target.mode === 'moveOnly') {
    if (patch.x === undefined && patch.y === undefined) return false;
    const nextX =
      patch.x !== undefined
        ? Math.min(LAYER_OFFSET_MAX, Math.max(LAYER_OFFSET_MIN, Math.round(patch.x)))
        : baseRect.x;
    const nextY =
      patch.y !== undefined
        ? Math.min(LAYER_OFFSET_MAX, Math.max(LAYER_OFFSET_MIN, Math.round(patch.y)))
        : baseRect.y;
    const dx = nextX - baseRect.x;
    const dy = nextY - baseRect.y;
    if (dx === 0 && dy === 0) return false;
    const commitSeq = ++img.transformCommitSeq;
    const nextRect: Rect = { ...baseRect, x: nextX, y: nextY };
    img.transformMergePending = commitMode === 'merge';
    useImageStore.setState({
      pendingTransformRect: { layerId: target.layer.id, seq: commitSeq, rect: nextRect },
    });
    img.ctx.send([
      {
        step: {
          type: 'setLayerTransform',
          layer: target.layer.id,
          delta: { x: dx, y: dy },
          commitMode,
        },
      },
    ]);
    return true;
  }

  const nextCanvasX =
    patch.x !== undefined
      ? Math.min(LAYER_OFFSET_MAX, Math.max(LAYER_OFFSET_MIN, Math.round(patch.x)))
      : baseRect.x;
  const nextCanvasY =
    patch.y !== undefined
      ? Math.min(LAYER_OFFSET_MAX, Math.max(LAYER_OFFSET_MIN, Math.round(patch.y)))
      : baseRect.y;
  const offset: EditPointDto = bodyLocalToBlendOffset(target.layer, {
    x: nextCanvasX - target.ancestorOffset.x,
    y: nextCanvasY - target.ancestorOffset.y,
  });
  const hasResize =
    patch.width !== undefined || patch.height !== undefined || patch.interpolation !== undefined;
  const nextW =
    patch.width !== undefined
      ? Math.min(LAYER_DIM_MAX, Math.max(LAYER_DIM_MIN, Math.round(patch.width)))
      : baseRect.w;
  const nextH =
    patch.height !== undefined
      ? Math.min(LAYER_DIM_MAX, Math.max(LAYER_DIM_MIN, Math.round(patch.height)))
      : baseRect.h;
  const interp =
    patch.interpolation ??
    target.layer.interpolation ??
    useToolStore.getState().transformInterpolation;

  const samePos = nextCanvasX === baseRect.x && nextCanvasY === baseRect.y;
  const sameSize = nextW === baseRect.w && nextH === baseRect.h;
  const sameInterp = target.layer.interpolation === interp;
  if (samePos && (!hasResize || (sameSize && (target.layer.resizeNode === null || sameInterp)))) {
    return false;
  }

  const commitSeq = ++img.transformCommitSeq;
  const nextRect: Rect = { x: nextCanvasX, y: nextCanvasY, w: nextW, h: nextH };
  img.transformMergePending = commitMode === 'merge';
  useImageStore.setState({
    pendingTransformRect: { layerId: target.layer.id, seq: commitSeq, rect: nextRect },
  });
  const step: EditStepDto = hasResize
    ? {
        type: 'setLayerTransform',
        layer: target.layer.id,
        offset,
        resize: { width: nextW, height: nextH, interpolation: interp },
        commitMode,
      }
    : {
        type: 'setLayerTransform',
        layer: target.layer.id,
        offset,
        commitMode,
      };
  img.ctx.send([{ step }]);
  return true;
}

/** 下部カプセルの補間切替：設定を記憶し、既に `resizeNode` を持つ選択レイヤーなら即 1 手更新する。 */
export function setLayerInterpolation(interpolation: EditLayerInterpolationDto): void {
  useToolStore.getState().setTransformInterpolation(interpolation);
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const target = resolveLayerTransformTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (
    target.mode === 'full' &&
    target.layer.resizeNode !== null &&
    target.layer.interpolation !== interpolation
  ) {
    applyLayerTransformFields({ interpolation, commitMode: 'step' });
  }
}

/** ライブラリから画像レイヤーを追加するピッカーシートを開く（段 6 右パネルからもそのまま呼べる公開 API）。 */
export function openAddImageLayerPicker(options?: {
  target?: EditChainTargetDto;
  at?: number | null;
}): void {
  const es = useEditorStore.getState();
  if (es.phase !== 'open' || es.sheet !== null) return;
  if (isMultiFrameImage(useImageStore.getState().view, es.source)) {
    notify(t.layers.framesMoveUnavailable);
    return;
  }
  cancelLayerTransformDrag();
  sealLayerTransform();
  useEditorStore.setState({
    sheet: {
      kind: 'addImageLayer',
      target: options?.target,
      at: options?.at ?? null,
    },
  });
}

/** ピッカーで選んだライブラリ画像を `Step::AddImageLayer` で追加し、シートを閉じる。 */
export function addImageLayerFromPicker(
  itemId: number,
  options?: { target?: EditChainTargetDto; at?: number | null },
): boolean {
  const img = opened();
  if (!img) return false;
  const step: EditStepDto = {
    type: 'addImageLayer',
    itemId,
    target: options?.target ?? { type: 'root' },
    at: options?.at ?? null,
    name: null,
  };
  const ok = img.ctx.push([{ step }], { selectCreated: true });
  if (ok) {
    useImageStore.setState({ rightTab: 'layers' });
    if (useEditorStore.getState().sheet?.kind === 'addImageLayer') {
      useEditorStore.setState({ sheet: null });
    }
  }
  return ok;
}

// ===== 自由変形（⌘T）・ワープ（制御格子）確定セッション（M24 段 5） =====

function parseQuadParam(raw: unknown): Quad | null {
  if (!Array.isArray(raw) || raw.length !== 4) return null;
  const pts: [number, number][] = [];
  for (const item of raw) {
    if (!Array.isArray(item) || item.length !== 2) return null;
    const x = item[0];
    const y = item[1];
    if (
      typeof x !== 'number' ||
      typeof y !== 'number' ||
      !Number.isFinite(x) ||
      !Number.isFinite(y)
    ) {
      return null;
    }
    pts.push([x, y]);
  }
  return [pts[0]!, pts[1]!, pts[2]!, pts[3]!];
}

function parseWarpParams(raw: Record<string, unknown>): {
  cols: number;
  rows: number;
  points: [number, number][];
  canvas: EditTransformCanvasDto;
  outside: EditOutsideFillDto;
  filter: EditWarpFilterDto;
} | null {
  const cols = typeof raw.cols === 'number' && Number.isInteger(raw.cols) ? raw.cols : 3;
  const rows = typeof raw.rows === 'number' && Number.isInteger(raw.rows) ? raw.rows : 3;
  if (cols < 1 || cols > 8 || rows < 1 || rows > 8) return null;
  if (!Array.isArray(raw.points) || raw.points.length !== (cols + 1) * (rows + 1)) return null;
  const points: [number, number][] = [];
  for (const item of raw.points) {
    if (!Array.isArray(item) || item.length !== 2) return null;
    const x = item[0];
    const y = item[1];
    if (
      typeof x !== 'number' ||
      typeof y !== 'number' ||
      !Number.isFinite(x) ||
      !Number.isFinite(y)
    ) {
      return null;
    }
    points.push([x, y]);
  }
  const canvas: EditTransformCanvasDto = raw.canvas === 'expand' ? 'expand' : 'keep';
  const outside: EditOutsideFillDto =
    raw.outside === 'clamp' ? 'clamp' : raw.outside === 'mask' ? 'mask' : 'transparent';
  const filter: EditWarpFilterDto =
    raw.filter === 'nearest' ? 'nearest' : raw.filter === 'bilinear' ? 'bilinear' : 'lanczos3';
  return { cols, rows, points, canvas, outside, filter };
}

function parseTransformParams(
  raw: Record<string, unknown>,
  defaultCanvas: EditTransformCanvasDto,
): {
  corners: Quad;
  canvas: EditTransformCanvasDto;
  outside: EditOutsideFillDto;
  filter: EditWarpFilterDto;
} | null {
  const corners = parseQuadParam(raw.corners);
  if (!corners) return null;
  const canvas: EditTransformCanvasDto =
    raw.canvas === 'expand' ? 'expand' : raw.canvas === 'keep' ? 'keep' : defaultCanvas;
  const outside: EditOutsideFillDto =
    raw.outside === 'clamp' ? 'clamp' : raw.outside === 'mask' ? 'mask' : 'transparent';
  const filter: EditWarpFilterDto =
    raw.filter === 'nearest' ? 'nearest' : raw.filter === 'bilinear' ? 'bilinear' : 'lanczos3';
  return { corners, canvas, outside, filter };
}

/** 既存 `image.transform` / `image.warp` ノード入力 0 の等倍寸法を復元する（Rust 申告値優先・テスト用フォールバック付き）。 */
function resolveTransformInputDims(
  nodeId: number,
  doc: EditorDoc,
  view: EditorView | null,
  source: EditSourceDto | null,
  layerHint: {
    transformBaseWidth?: number | null;
    transformBaseHeight?: number | null;
    width?: number | null;
    height?: number | null;
    clippedBase?: boolean;
    effectsPad?: [number, number, number, number] | null;
  } | null,
): { w: number; h: number } | null {
  if (
    layerHint?.transformBaseWidth != null &&
    layerHint.transformBaseHeight != null &&
    layerHint.transformBaseWidth > 0 &&
    layerHint.transformBaseHeight > 0
  ) {
    return { w: layerHint.transformBaseWidth, h: layerHint.transformBaseHeight };
  }
  const nodeInfo = view?.nodes.find((n) => n.id === nodeId);
  if (
    nodeInfo?.inWidth != null &&
    nodeInfo.inHeight != null &&
    nodeInfo.inWidth > 0 &&
    nodeInfo.inHeight > 0
  ) {
    return { w: nodeInfo.inWidth, h: nodeInfo.inHeight };
  }
  // テスト用モック等でのグラフフォールバック
  const node = doc.nodes[nodeId];
  const in0 = node?.inputs?.[0];
  if (in0) {
    if (in0.from === 'input' && in0.id === 0 && source?.kind === 'image') {
      return { w: source.width, h: source.height };
    }
    if (in0.from === 'node') {
      const up = doc.nodes[in0.id];
      if (up) {
        const upParams = paramsOf(up);
        if (
          (up.op === 'image.blank' || up.op === 'image.resize') &&
          typeof upParams.width === 'number' &&
          typeof upParams.height === 'number'
        ) {
          return { w: upParams.width, h: upParams.height };
        }
        if (up.op === 'image.crop') {
          const r = readRect(upParams.rect);
          if (r) return { w: r.w, h: r.h };
        }
      }
    }
  }
  if (layerHint) {
    const bodyDims = layerBodyDims({
      clippedBase: layerHint.clippedBase ?? false,
      effectsPad: layerHint.effectsPad ?? null,
      width: layerHint.width ?? null,
      height: layerHint.height ?? null,
    });
    if (bodyDims) return bodyDims;
  }
  if (view) return { w: view.fullWidth, h: view.fullHeight };
  return null;
}

/** 平坦背骨（非レイヤー文書）末尾の単一消費・有効な `image.transform` または `image.warp` ID を探す。 */
function trailingBackboneOpNode(
  doc: EditorDoc,
  op: 'image.transform' | 'image.warp',
): number | null {
  const units = parseBackboneUnits(doc);
  const last = units[units.length - 1];
  if (!last) return null;
  const node = doc.nodes[last.repId];
  if (!node || node.op !== op || !node.enabled) return null;
  let consumers = 0;
  for (const id of doc.order) {
    const n = doc.nodes[id];
    if (!n?.inputs) continue;
    for (const inp of n.inputs) {
      if (inp.from === 'node' && inp.id === last.repId) consumers++;
    }
  }
  if (consumers > 0) return null;
  return last.repId;
}

/** 確定ノードマスク枝の末尾が単一消費・有効な `image.transform` / `image.warp` なら ID を返す。 */
function trailingNodeMaskOpNode(
  doc: EditorDoc,
  ownerId: number,
  op: 'image.transform' | 'image.warp',
): number | null {
  const owner = doc.nodes[ownerId];
  if (!owner?.inputs) return null;
  const maskPort =
    owner.op === 'layer.blend'
      ? owner.inputs[2]
      : owner.op === 'mask.fill' || owner.op === 'mask.erase'
        ? owner.inputs[1]
        : undefined;
  if (!maskPort || maskPort.from !== 'node') return null;
  const mn = doc.nodes[maskPort.id];
  if (!mn || mn.op !== op || !mn.enabled) return null;
  let consumers = 0;
  for (const id of doc.order) {
    const n = doc.nodes[id];
    if (!n?.inputs) continue;
    for (const inp of n.inputs) {
      if (inp.from === 'node' && inp.id === maskPort.id) consumers++;
    }
  }
  return consumers === 1 ? maskPort.id : null;
}

function sameWarpPoints(a: readonly Vec2[], b: readonly Vec2[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (Math.abs(a[i]![0] - b[i]![0]) > 1e-12 || Math.abs(a[i]![1] - b[i]![1]) > 1e-12) {
      return false;
    }
  }
  return true;
}

/** 現在の自由変形／ワープセッションから送信すべきステップ／選択操作を組み立てる。 */
function buildFreeTransformPayload(
  ft: FreeTransformSession,
  commitMode: 'preview' | 'step',
): { kind: 'doc'; step: EditStepDto } | { kind: 'selection'; op: EditSelectionOpDto } | null {
  const cornersDto: [[number, number], [number, number], [number, number], [number, number]] = [
    [ft.corners[0][0], ft.corners[0][1]],
    [ft.corners[1][0], ft.corners[1][1]],
    [ft.corners[2][0], ft.corners[2][1]],
    [ft.corners[3][0], ft.corners[3][1]],
  ];
  const pointsDto: [number, number][] = ft.warpPoints.map(([x, y]) => [x, y]);

  if (ft.target.kind === 'layer') {
    if (ft.mode === 'free') {
      return {
        kind: 'doc',
        step: {
          type: 'setLayerFreeTransform',
          target: ft.target.paintTarget,
          corners: cornersDto,
          canvas: ft.target.canvas,
          outside: ft.target.outside,
          filter: ft.filter,
          commitMode,
        },
      };
    }
    return {
      kind: 'doc',
      step: {
        type: 'setLayerWarp',
        target: ft.target.paintTarget,
        cols: ft.warpCols,
        rows: ft.warpRows,
        points: pointsDto,
        canvas: ft.target.canvas,
        outside: ft.target.outside,
        filter: ft.filter,
        commitMode,
      },
    };
  }
  if (ft.target.kind === 'selectionPixels') {
    const projected = projectBoxCornersToRef(ft.corners, ft.boxRect, ft.refRect);
    if (!projected) return null;
    return {
      kind: 'doc',
      step: {
        type: 'transformSelectedPixels',
        target: ft.target.paintTarget,
        corners: [
          [projected[0][0], projected[0][1]],
          [projected[1][0], projected[1][1]],
          [projected[2][0], projected[2][1]],
          [projected[3][0], projected[3][1]],
        ],
        filter: ft.filter,
        commitMode,
      },
    };
  }
  if (ft.target.kind === 'selectionMask') {
    if (ft.mode === 'free') {
      const projected = projectBoxCornersToRef(ft.corners, ft.boxRect, ft.refRect);
      if (!projected) return null;
      return {
        kind: 'selection',
        op: {
          type: 'transform',
          corners: [
            [projected[0][0], projected[0][1]],
            [projected[1][0], projected[1][1]],
            [projected[2][0], projected[2][1]],
            [projected[3][0], projected[3][1]],
          ],
          filter: ft.filter,
          preview: commitMode === 'preview',
        },
      };
    }
    return {
      kind: 'selection',
      op: {
        type: 'warp',
        cols: ft.warpCols,
        rows: ft.warpRows,
        points: pointsDto,
        filter: ft.filter,
        preview: commitMode === 'preview',
      },
    };
  }
  // nodeMask
  if (ft.mode === 'free') {
    return {
      kind: 'doc',
      step: {
        type: 'transformNodeMask',
        node: ft.target.node,
        corners: cornersDto,
        filter: ft.filter,
        commitMode,
      },
    };
  }
  return {
    kind: 'doc',
    step: {
      type: 'warpNodeMask',
      node: ft.target.node,
      cols: ft.warpCols,
      rows: ft.warpRows,
      points: pointsDto,
      filter: ft.filter,
      commitMode,
    },
  };
}

/** 自由変形／ワープの現在値が開始時の状態と未変更か（未変更確定時は Undo を汚さない）。 */
function isFreeTransformUnchanged(ft: FreeTransformSession): boolean {
  if (ft.filter !== ft.initialFilter) return false;
  if (ft.mode === 'free') {
    return sameQuad(ft.corners, ft.initialCorners);
  }
  if (ft.initialWarp) {
    return (
      ft.warpCols === ft.initialWarp.cols &&
      ft.warpRows === ft.initialWarp.rows &&
      sameWarpPoints(ft.warpPoints, ft.initialWarp.points)
    );
  }
  return isIdentityWarp(ft.warpCols, ft.warpRows, ft.warpPoints);
}

/** 単一スロットの未送信自由変形／ワープ仮更新があれば 1 件だけ送る。 */
function flushFreeTransformPreview(img: ImageRuntime): void {
  if (img.freeTransformPreviewInFlight) return;
  const slot = img.pendingFreeTransformPreview;
  if (!slot || slot.gen !== img.freeTransformPreviewGen) {
    img.pendingFreeTransformPreview = null;
    return;
  }
  img.pendingFreeTransformPreview = null;
  const wasDeferred = isRetouchGateActive(img);
  const ok = img.ctx.send([
    {
      step: slot.step,
      tag: { kind: 'freeTransformPreview', gen: slot.gen },
    },
  ]);
  if (ok) {
    img.freeTransformHasPreviewed = true;
    img.freeTransformPreviewInFlight = true;
    if (!wasDeferred) {
      img.freeTransformQueuedDirect = true;
    }
  }
}

/** 保留 FIFO に未送出のまま残っている自由変形／ワープ仮更新バッチを除去する。 */
function removeDeferredFreeTransformPreviews(img: ImageRuntime, gen?: number): void {
  if (img.deferredBatches.length === 0) return;
  img.deferredBatches = img.deferredBatches.filter(
    (b) =>
      !b.steps.some(
        (s) => s.tag?.kind === 'freeTransformPreview' && (gen === undefined || s.tag.gen === gen),
      ),
  );
}

/** 自由変形／ワープのライブ仮更新を単一スロット合流で送る（開始時と同一なら `cancelPreview` のみ）。 */
function dispatchFreeTransformPreview(ft: FreeTransformSession): void {
  const img = opened();
  if (!img) return;
  if (ft.target.kind === 'selectionMask') {
    if (isFreeTransformUnchanged(ft)) {
      if (img.freeTransformHasPreviewed) {
        img.freeTransformHasPreviewed = false;
        void runSelectionOp({ type: 'cancelPreview' });
      }
      return;
    }
    const payload = buildFreeTransformPayload(ft, 'preview');
    if (payload?.kind === 'selection') {
      img.freeTransformHasPreviewed = true;
      void runSelectionOp(payload.op);
    }
    return;
  }

  // 文書ベース（layer / selectionPixels / nodeMask）
  if (isFreeTransformUnchanged(ft)) {
    const prevGen = img.freeTransformPreviewGen;
    img.freeTransformPreviewGen++;
    img.pendingFreeTransformPreview = null;
    img.freeTransformPreviewInFlight = false;
    img.freeTransformPreviewFlyingSeq = null;
    removeDeferredFreeTransformPreviews(img, prevGen);
    const shouldCancel = img.freeTransformQueuedDirect;
    img.freeTransformHasPreviewed = false;
    img.freeTransformQueuedDirect = false;
    if (shouldCancel) {
      img.ctx.send([{ step: { type: 'cancelPreview' } }]);
    }
    img.ctx.syncPending();
    return;
  }
  const payload = buildFreeTransformPayload(ft, 'preview');
  if (!payload || payload.kind !== 'doc') return;
  img.pendingFreeTransformPreview = { step: payload.step, gen: img.freeTransformPreviewGen };
  flushFreeTransformPreview(img);
}

/** 自由変形／ワープ起動前の共通クリーンアップと戻り先道具の決定。 */
function prepareFreeTransformStart(): {
  img: ImageRuntime;
  returnTool: EditorTool;
} | null {
  const img = opened();
  const es = useEditorStore.getState();
  if (!img || es.phase !== 'open') return null;
  const s = useImageStore.getState();
  if (s.crop) cancelCrop();
  if (s.perspective) cancelPerspective();
  if (s.maskPaintMode) stopMaskPaintMode();
  if (s.whiteBalancePick) cancelWhiteBalancePick();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (s.compare) stopCompare();
  strokeCancel();
  cancelGradientDrag();
  cancelRetouchStream();
  cancelLayerTransformDrag();
  sealLayerTransform();
  cancelLayerBlend();
  sealLayerBlend();
  if (useImageStore.getState().sourcePickMode) {
    useImageStore.setState({ sourcePickMode: false });
  }
  const tools = useToolStore.getState();
  const prevFt = useImageStore.getState().freeTransform;
  const fallback = defaultBrushFor(
    useImageStore.getState().pixelArt,
    targetPixelFormat(useImageStore.getState().view, useImageStore.getState().selectedLayerId),
  );
  const returnTool: EditorTool = prevFt
    ? prevFt.returnTool
    : tools.tool === 'freeTransform' ||
        tools.tool === 'warp' ||
        tools.tool === 'crop' ||
        tools.tool === 'perspective'
      ? fallback
      : tools.tool;
  return { img, returnTool };
}

/** レイヤー／背景／平坦背骨を対象とする自由変形セッションを構築する（拒否時は案内を出して null）。 */
function buildLayerFreeTransformSession(
  mode: FreeTransformMode,
  returnTool: EditorTool,
): FreeTransformSession | null {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const view = s.view;
  if (!view) {
    notify(t.transform.noBoundsBlocked);
    return null;
  }
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.framesUnavailable);
    return null;
  }
  const tools = useToolStore.getState();
  const defaultFilter = tools.warpFilter;
  const defaultGrid = tools.warpGridSize;

  // 1) 非レイヤー文書（平坦背骨末尾）
  if (!isLayerDocument(view.layers)) {
    const existingT = mode === 'free' ? trailingBackboneOpNode(es.doc, 'image.transform') : null;
    const existingW = mode === 'warp' ? trailingBackboneOpNode(es.doc, 'image.warp') : null;
    let refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
    let corners: Quad = UNIT_QUAD;
    let warpCols: number = defaultGrid;
    let warpRows: number = defaultGrid;
    let warpPoints = uniformWarpGrid(warpCols, warpRows);
    let canvas: EditTransformCanvasDto = 'keep';
    let outside: EditOutsideFillDto = 'transparent';
    let filter: EditWarpFilterDto = defaultFilter;
    let initialWarp: FreeTransformSession['initialWarp'] = null;

    if (existingT !== null) {
      const node = es.doc.nodes[existingT];
      const parsed = node ? parseTransformParams(paramsOf(node), 'keep') : null;
      const inDims = resolveTransformInputDims(existingT, es.doc, view, es.source, null);
      if (parsed && inDims) {
        corners = parsed.corners;
        canvas = parsed.canvas;
        outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
        filter = parsed.filter;
        const { x0, y0 } = transformOutputBoundsExact(corners, inDims.w, inDims.h, canvas);
        refRect = { x: -x0, y: -y0, w: inDims.w, h: inDims.h };
      }
    } else if (existingW !== null) {
      const node = es.doc.nodes[existingW];
      const parsed = node ? parseWarpParams(paramsOf(node)) : null;
      const inDims = resolveTransformInputDims(existingW, es.doc, view, es.source, null);
      if (parsed && inDims) {
        warpCols = parsed.cols;
        warpRows = parsed.rows;
        warpPoints = parsed.points;
        canvas = parsed.canvas;
        outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
        filter = parsed.filter;
        initialWarp = {
          cols: parsed.cols,
          rows: parsed.rows,
          points: parsed.points.map(([x, y]) => [x, y]),
        };
        const { x0, y0 } = warpOutputBoundsExact(
          warpCols,
          warpRows,
          warpPoints,
          inDims.w,
          inDims.h,
          canvas,
        );
        refRect = { x: -x0, y: -y0, w: inDims.w, h: inDims.h };
      }
    }

    const cq = quadToCanvas(corners, refRect);
    return {
      mode,
      target: {
        kind: 'layer',
        paintTarget: { type: 'backboneTail' },
        canvas,
        outside,
        existingTransformNode: existingT,
        existingWarpNode: existingW,
      },
      refRect,
      boxRect: refRect,
      corners,
      pivotCanvas: quadCenter(cq),
      initialCorners: corners,
      initialWarp,
      warpCols,
      warpRows,
      warpPoints,
      warpPreset: 'none',
      filter,
      initialFilter: filter,
      skewYDeg: 0,
      returnTool,
      dragSnapshot: null,
      liveBadge: null,
    };
  }

  const layers = view.layers!;

  // 2) レイヤー文書・背景選択中
  if (s.selectedLayerId === null) {
    if (hasDownstreamGeometryForBackground(layers, es.doc)) {
      notify(t.transform.downstreamGeometryBlocked);
      return null;
    }
    const existingT = mode === 'free' ? layers.rootTransformNode : null;
    const existingW = mode === 'warp' ? layers.rootWarpNode : null;
    const refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
    let corners: Quad = UNIT_QUAD;
    let warpCols: number = defaultGrid;
    let warpRows: number = defaultGrid;
    let warpPoints = uniformWarpGrid(warpCols, warpRows);
    let outside: EditOutsideFillDto = 'transparent';
    let filter: EditWarpFilterDto = defaultFilter;
    let initialWarp: FreeTransformSession['initialWarp'] = null;

    if (existingT !== null) {
      const node = es.doc.nodes[existingT];
      const parsed = node ? parseTransformParams(paramsOf(node), 'keep') : null;
      if (parsed) {
        corners = parsed.corners;
        outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
        filter = parsed.filter;
      }
    } else if (existingW !== null) {
      const node = es.doc.nodes[existingW];
      const parsed = node ? parseWarpParams(paramsOf(node)) : null;
      if (parsed) {
        warpCols = parsed.cols;
        warpRows = parsed.rows;
        warpPoints = parsed.points;
        outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
        filter = parsed.filter;
        initialWarp = {
          cols: parsed.cols,
          rows: parsed.rows,
          points: parsed.points.map(([x, y]) => [x, y]),
        };
      }
    }

    const cq = quadToCanvas(corners, refRect);
    return {
      mode,
      target: {
        kind: 'layer',
        paintTarget: { type: 'background' },
        canvas: 'keep',
        outside,
        existingTransformNode: existingT,
        existingWarpNode: existingW,
      },
      refRect,
      boxRect: refRect,
      corners,
      pivotCanvas: quadCenter(cq),
      initialCorners: corners,
      initialWarp,
      warpCols,
      warpRows,
      warpPoints,
      warpPreset: 'none',
      filter,
      initialFilter: filter,
      skewYDeg: 0,
      returnTool,
      dragSnapshot: null,
      liveBadge: null,
    };
  }

  // 3) レイヤー文書・通常レイヤー選択中
  const layer = findLayer(layers, s.selectedLayerId);
  if (!layer) {
    notify(t.transform.noBoundsBlocked);
    return null;
  }
  if (isEffectivelyLocked(layers, layer)) {
    notify(t.transform.lockedBlocked);
    return null;
  }
  if (layer.kind === 'passThroughGroup') {
    notify(t.transform.passThroughBlocked);
    return null;
  }
  if (layer.kind === 'adjustment') {
    notify(t.transform.adjustmentBlocked);
    return null;
  }
  if (hasDownstreamGeometryForLayer(layers, es.doc, layer)) {
    notify(t.transform.downstreamGeometryBlocked);
    return null;
  }
  const anc = ancestorIsolatedGroupInfo(layers, layer);
  if (anc.hasResizedAncestor) {
    notify(t.transform.resizedGroupAncestorBlocked);
    return null;
  }

  const existingT = mode === 'free' ? layer.transformNode : null;
  const existingW = mode === 'warp' ? layer.warpNode : null;
  let refRect: Rect;
  let corners: Quad = UNIT_QUAD;
  let warpCols: number = defaultGrid;
  let warpRows: number = defaultGrid;
  let warpPoints = uniformWarpGrid(warpCols, warpRows);
  let canvas: EditTransformCanvasDto = 'expand';
  let outside: EditOutsideFillDto = 'transparent';
  let filter: EditWarpFilterDto = defaultFilter;
  let initialWarp: FreeTransformSession['initialWarp'] = null;

  const bodyOff = layerBodyOffset(layer);
  if (existingT !== null) {
    const node = es.doc.nodes[existingT];
    const parsed = node ? parseTransformParams(paramsOf(node), 'expand') : null;
    const inDims = resolveTransformInputDims(existingT, es.doc, view, es.source, layer);
    if (!inDims) {
      notify(t.transform.noBoundsBlocked);
      return null;
    }
    if (parsed) {
      corners = parsed.corners;
      canvas = parsed.canvas;
      outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
      filter = parsed.filter;
    }
    const { x0: prevX0, y0: prevY0 } = transformOutputBoundsExact(
      corners,
      inDims.w,
      inDims.h,
      canvas,
    );
    refRect = {
      x: anc.offsetX + bodyOff.x - prevX0,
      y: anc.offsetY + bodyOff.y - prevY0,
      w: inDims.w,
      h: inDims.h,
    };
  } else if (existingW !== null) {
    const node = es.doc.nodes[existingW];
    const parsed = node ? parseWarpParams(paramsOf(node)) : null;
    const inDims = resolveTransformInputDims(existingW, es.doc, view, es.source, layer);
    if (!inDims) {
      notify(t.transform.noBoundsBlocked);
      return null;
    }
    if (parsed) {
      warpCols = parsed.cols;
      warpRows = parsed.rows;
      warpPoints = parsed.points;
      canvas = parsed.canvas;
      outside = parsed.outside === 'mask' ? 'transparent' : parsed.outside;
      filter = parsed.filter;
      initialWarp = {
        cols: parsed.cols,
        rows: parsed.rows,
        points: parsed.points.map(([x, y]) => [x, y]),
      };
    }
    const { x0: prevX0, y0: prevY0 } = warpOutputBoundsExact(
      warpCols,
      warpRows,
      warpPoints,
      inDims.w,
      inDims.h,
      canvas,
    );
    refRect = {
      x: anc.offsetX + bodyOff.x - prevX0,
      y: anc.offsetY + bodyOff.y - prevY0,
      w: inDims.w,
      h: inDims.h,
    };
  } else {
    const bodyDims = layerBodyDims(layer);
    if (!bodyDims) {
      notify(t.transform.noBoundsBlocked);
      return null;
    }
    refRect = {
      x: anc.offsetX + bodyOff.x,
      y: anc.offsetY + bodyOff.y,
      w: bodyDims.w,
      h: bodyDims.h,
    };
  }

  const cq = quadToCanvas(corners, refRect);
  return {
    mode,
    target: {
      kind: 'layer',
      paintTarget: { type: 'layer', node: layer.id },
      canvas,
      outside,
      existingTransformNode: existingT,
      existingWarpNode: existingW,
    },
    refRect,
    boxRect: refRect,
    corners,
    pivotCanvas: quadCenter(cq),
    initialCorners: corners,
    initialWarp,
    warpCols,
    warpRows,
    warpPoints,
    warpPreset: 'none',
    filter,
    initialFilter: filter,
    skewYDeg: 0,
    returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };
}

/** 自由変形（`mode = 'free'`）またはワープ（`mode = 'warp'`）を現在の選択レイヤー／背景／背骨で開始する。 */
export function startFreeTransform(mode: FreeTransformMode = 'free'): boolean {
  if (useImageStore.getState().mlBusy !== null) return false;
  const cur = useImageStore.getState().freeTransform;
  if (cur && cur.target.kind === 'layer') {
    if (cur.mode === mode) return true;
    return switchFreeTransformMode(mode);
  }
  if (cur) {
    cancelFreeTransform();
  }
  const prep = prepareFreeTransformStart();
  if (!prep) return false;
  const session = buildLayerFreeTransformSession(mode, prep.returnTool);
  if (!session) return false;
  prep.img.freeTransformPreviewGen++;
  prep.img.pendingFreeTransformPreview = null;
  prep.img.freeTransformPreviewInFlight = false;
  prep.img.freeTransformPreviewFlyingSeq = null;
  prep.img.freeTransformHasPreviewed = false;
  prep.img.freeTransformQueuedDirect = false;
  useToolStore.getState().setTool(mode === 'free' ? 'freeTransform' : 'warp');
  useImageStore.setState({ freeTransform: session });
  return true;
}

/** `⌘T` ショートカット／メニュー「自由変形」：選択範囲があれば選択画素変形、なければレイヤー／背景／背骨の自由変形を開く。 */
export function startFreeTransformFromShortcut(): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (es.phase !== 'open') return false;
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  if (s.freeTransform) {
    return s.freeTransform.mode === 'free' ? true : switchFreeTransformMode('free');
  }
  if (s.maskPaintMode) {
    return startNodeMaskTransform(s.maskPaintMode.node, 'free');
  }
  if (s.selection?.active && !s.selection.empty) {
    return startSelectionPixelsTransform();
  }
  return startFreeTransform('free');
}

/** 選択範囲の中身を自由変形する（選択アクション帯 `［変形］`・`Step::TransformSelectedPixels`）。 */
export function startSelectionPixelsTransform(): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const view = s.view;
  if (!view || es.phase !== 'open') return false;
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  if (!s.selection?.active || s.selection.empty) {
    notify(t.transform.noSelectionBlocked);
    return false;
  }
  const decision = resolvePaintTarget(view.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    const reasonMap: Record<typeof decision.reason, string> = {
      notPixel: t.layers.paintBlocked.notPixel,
      locked: t.transform.lockedBlocked,
      hidden: t.transform.hiddenBlocked,
      downstreamGeometry: t.transform.downstreamGeometryBlocked,
      resizedGroupAncestor: t.transform.resizedGroupAncestorBlocked,
      backgroundPaintDisabled: t.layers.paintBlocked.backgroundPaintDisabled,
    };
    const selLayer = findLayer(view.layers, s.selectedLayerId);
    if (selLayer?.kind === 'passThroughGroup') {
      notify(t.transform.passThroughBlocked);
    } else if (selLayer?.kind === 'adjustment') {
      notify(t.transform.adjustmentBlocked);
    } else {
      notify(reasonMap[decision.reason]);
    }
    return false;
  }

  let refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
  if (decision.target.type === 'layer' && view.layers) {
    const layer = findLayer(view.layers, decision.target.node);
    const bodyDims = layer ? layerBodyDims(layer) : null;
    if (!layer || !bodyDims) {
      notify(t.transform.noBoundsBlocked);
      return false;
    }
    const anc = ancestorIsolatedGroupInfo(view.layers, layer);
    const bodyOff = layerBodyOffset(layer);
    refRect = {
      x: anc.offsetX + bodyOff.x,
      y: anc.offsetY + bodyOff.y,
      w: bodyDims.w,
      h: bodyDims.h,
    };
  }

  const sb = s.selection.bounds;
  const boxRect: Rect =
    sb && sb.w >= 1 && sb.h >= 1 ? { x: sb.x, y: sb.y, w: sb.w, h: sb.h } : refRect;

  if (s.freeTransform) cancelFreeTransform();
  const prep = prepareFreeTransformStart();
  if (!prep) return false;
  const tools = useToolStore.getState();
  const filter = tools.warpFilter;
  const grid = tools.warpGridSize;
  const cq = quadToCanvas(UNIT_QUAD, boxRect);
  const session: FreeTransformSession = {
    mode: 'free',
    target: { kind: 'selectionPixels', paintTarget: decision.target },
    refRect,
    boxRect,
    corners: UNIT_QUAD,
    pivotCanvas: quadCenter(cq),
    initialCorners: UNIT_QUAD,
    initialWarp: null,
    warpCols: grid,
    warpRows: grid,
    warpPoints: uniformWarpGrid(grid, grid),
    warpPreset: 'none',
    filter,
    initialFilter: filter,
    skewYDeg: 0,
    returnTool: prep.returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };
  prep.img.freeTransformPreviewGen++;
  prep.img.pendingFreeTransformPreview = null;
  prep.img.freeTransformPreviewInFlight = false;
  prep.img.freeTransformPreviewFlyingSeq = null;
  prep.img.freeTransformHasPreviewed = false;
  prep.img.freeTransformQueuedDirect = false;
  useToolStore.getState().setTool('freeTransform');
  useImageStore.setState({ freeTransform: session });
  return true;
}

/** 選択範囲の輪郭（マスク）を自由変形／ワープする（`［整える ▾］→［選択範囲を変形］`・`SelectionOp::{Transform, Warp}`）。 */
export function startSelectionMaskTransform(mode: FreeTransformMode = 'free'): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const view = s.view;
  if (!view || es.phase !== 'open') return false;
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  if (s.maskPaintMode) {
    return startNodeMaskTransform(s.maskPaintMode.node, mode);
  }
  if (!s.selection?.active || s.selection.empty) {
    notify(t.transform.noSelectionBlocked);
    return false;
  }
  if (s.freeTransform) cancelFreeTransform();
  const prep = prepareFreeTransformStart();
  if (!prep) return false;
  const tools = useToolStore.getState();
  const filter = tools.warpFilter;
  const grid = tools.warpGridSize;
  const refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
  const sb = s.selection.bounds;
  const initialBoxRect: Rect =
    sb && sb.w >= 1 && sb.h >= 1 ? { x: sb.x, y: sb.y, w: sb.w, h: sb.h } : refRect;
  const boxRect: Rect = mode === 'free' ? initialBoxRect : refRect;
  const cq = quadToCanvas(UNIT_QUAD, boxRect);
  const session: FreeTransformSession = {
    mode,
    target: { kind: 'selectionMask', initialBoxRect },
    refRect,
    boxRect,
    corners: UNIT_QUAD,
    pivotCanvas: quadCenter(cq),
    initialCorners: UNIT_QUAD,
    initialWarp: null,
    warpCols: grid,
    warpRows: grid,
    warpPoints: uniformWarpGrid(grid, grid),
    warpPreset: 'none',
    filter,
    initialFilter: filter,
    skewYDeg: 0,
    returnTool: prep.returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };
  prep.img.freeTransformPreviewGen++;
  prep.img.pendingFreeTransformPreview = null;
  prep.img.freeTransformPreviewInFlight = false;
  prep.img.freeTransformPreviewFlyingSeq = null;
  prep.img.freeTransformHasPreviewed = false;
  prep.img.freeTransformQueuedDirect = false;
  useToolStore.getState().setTool(mode === 'free' ? 'freeTransform' : 'warp');
  useImageStore.setState({ freeTransform: session });
  return true;
}

/** 確定済みノードマスク／レイヤーマスクを自由変形／ワープする（`Step::{TransformNodeMask, WarpNodeMask}`）。 */
export function startNodeMaskTransform(nodeId: number, mode: FreeTransformMode = 'free'): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const view = s.view;
  if (!view || es.phase !== 'open') return false;
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  if (!nodeStillHasMask(view.layers, es.doc, nodeId)) {
    notify(t.transform.noMaskBlocked);
    return false;
  }
  if (hasDownstreamGeometryForMaskNode(view.layers, es.doc, nodeId)) {
    notify(t.transform.downstreamGeometryBlocked);
    return false;
  }
  const layer = findLayer(view.layers, nodeId);
  if (layer && view.layers && isEffectivelyLocked(view.layers, layer)) {
    notify(t.transform.lockedBlocked);
    return false;
  }
  const hadNodeOverlay =
    s.freeTransform?.target.kind === 'nodeMask' && s.freeTransform.target.node === nodeId
      ? s.freeTransform.target.hadNodeOverlay
      : s.maskPaintMode?.node === nodeId
        ? s.maskPaintMode.hadNodeOverlay
        : s.nodeMaskOverlay?.node === nodeId;
  if (s.freeTransform) cancelFreeTransform();
  const prep = prepareFreeTransformStart();
  if (!prep) return false;

  const tools = useToolStore.getState();
  const refRect: Rect = { x: 0, y: 0, w: view.fullWidth, h: view.fullHeight };
  const existingT =
    mode === 'free' ? trailingNodeMaskOpNode(es.doc, nodeId, 'image.transform') : null;
  const existingW = mode === 'warp' ? trailingNodeMaskOpNode(es.doc, nodeId, 'image.warp') : null;
  let corners: Quad = UNIT_QUAD;
  let warpCols: number = tools.warpGridSize;
  let warpRows: number = tools.warpGridSize;
  let warpPoints = uniformWarpGrid(warpCols, warpRows);
  let filter: EditWarpFilterDto = tools.warpFilter;
  let initialWarp: FreeTransformSession['initialWarp'] = null;

  if (existingT !== null) {
    const mn = es.doc.nodes[existingT];
    const parsed = mn ? parseTransformParams(paramsOf(mn), 'keep') : null;
    if (parsed) {
      corners = parsed.corners;
      filter = parsed.filter;
    }
  } else if (existingW !== null) {
    const mn = es.doc.nodes[existingW];
    const parsed = mn ? parseWarpParams(paramsOf(mn)) : null;
    if (parsed) {
      warpCols = parsed.cols;
      warpRows = parsed.rows;
      warpPoints = parsed.points;
      filter = parsed.filter;
      initialWarp = {
        cols: parsed.cols,
        rows: parsed.rows,
        points: parsed.points.map(([x, y]) => [x, y]),
      };
    }
  }

  const cq = quadToCanvas(corners, refRect);
  const session: FreeTransformSession = {
    mode,
    target: {
      kind: 'nodeMask',
      node: nodeId,
      hadNodeOverlay,
      existingTransformNode: existingT,
      existingWarpNode: existingW,
    },
    refRect,
    boxRect: refRect,
    corners,
    pivotCanvas: quadCenter(cq),
    initialCorners: corners,
    initialWarp,
    warpCols,
    warpRows,
    warpPoints,
    warpPreset: 'none',
    filter,
    initialFilter: filter,
    skewYDeg: 0,
    returnTool: prep.returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };
  prep.img.freeTransformPreviewGen++;
  prep.img.pendingFreeTransformPreview = null;
  prep.img.freeTransformPreviewInFlight = false;
  prep.img.freeTransformPreviewFlyingSeq = null;
  prep.img.freeTransformHasPreviewed = false;
  prep.img.freeTransformQueuedDirect = false;
  useToolStore.getState().setTool(mode === 'free' ? 'freeTransform' : 'warp');
  useImageStore.setState({
    freeTransform: session,
    nodeMaskOverlay:
      useImageStore.getState().nodeMaskOverlay?.node === nodeId
        ? useImageStore.getState().nodeMaskOverlay
        : { node: nodeId, view: null, forViewRev: null, forViewLevel: null },
  });
  void requestNodeMaskOverlay(nodeId);
  return true;
}

/** 下部カプセルの `［自由変形｜ワープ］` タブを切り替える。 */
export function switchFreeTransformMode(nextMode: FreeTransformMode): boolean {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return startFreeTransform(nextMode);
  if (ft.mode === nextMode) return true;
  if (ft.target.kind === 'selectionPixels' && nextMode === 'warp') {
    notify(t.transform.warpDisabledSelectionPixels);
    return false;
  }
  const img = live();
  // 既存ノード再編集セッションから別種別へ切り替える場合は座標整合のため一度プレビューを掃除して再初期化
  if (
    (ft.target.kind === 'layer' &&
      (ft.target.existingTransformNode !== null || ft.target.existingWarpNode !== null)) ||
    (ft.target.kind === 'nodeMask' &&
      (ft.target.existingTransformNode !== null || ft.target.existingWarpNode !== null))
  ) {
    const returnTool = ft.returnTool;
    const targetKind = ft.target.kind;
    const maskNode = ft.target.kind === 'nodeMask' ? ft.target.node : null;
    const hadOverlay = ft.target.kind === 'nodeMask' ? ft.target.hadNodeOverlay : false;
    cancelFreeTransform();
    if (targetKind === 'nodeMask' && maskNode !== null) {
      const ok = startNodeMaskTransform(maskNode, nextMode);
      const cur = useImageStore.getState().freeTransform;
      if (ok && cur && cur.target.kind === 'nodeMask') {
        useImageStore.setState({
          freeTransform: {
            ...cur,
            returnTool,
            target: { ...cur.target, hadNodeOverlay: hadOverlay },
          },
        });
      }
      return ok;
    }
    const ok = startFreeTransform(nextMode);
    const cur = useImageStore.getState().freeTransform;
    if (ok && cur) {
      useImageStore.setState({ freeTransform: { ...cur, returnTool } });
    }
    return ok;
  }

  // 新規セッション同士のスムーズ切替（free → warp は現在の四隅を格子へ引き継ぎ可能）
  let nextSession: FreeTransformSession;
  if (nextMode === 'warp') {
    const projected = projectBoxCornersToRef(ft.corners, ft.boxRect, ft.refRect);
    const carryPoints =
      projected && !isIdentityQuad(projected)
        ? warpGridFromQuad(projected, ft.warpCols, ft.warpRows)
        : ft.warpPoints;
    nextSession = {
      ...ft,
      mode: 'warp',
      boxRect: ft.refRect,
      warpPoints: carryPoints,
      warpPreset: 'none',
      dragSnapshot: null,
      liveBadge: null,
    };
  } else {
    const boxRect = ft.target.kind === 'selectionMask' ? ft.target.initialBoxRect : ft.refRect;
    nextSession = {
      ...ft,
      mode: 'free',
      boxRect,
      pivotCanvas: quadCenter(quadToCanvas(ft.corners, boxRect)),
      dragSnapshot: null,
      liveBadge: null,
    };
  }
  if (img) {
    img.freeTransformPreviewGen++;
    img.pendingFreeTransformPreview = null;
    img.freeTransformPreviewInFlight = false;
    img.freeTransformPreviewFlyingSeq = null;
    removeDeferredFreeTransformPreviews(img);
  }
  useToolStore.getState().setTool(nextMode === 'free' ? 'freeTransform' : 'warp');
  useImageStore.setState({ freeTransform: nextSession });
  dispatchFreeTransformPreview(nextSession);
  return true;
}

/** ハンドル／制御点ドラッグ開始時のロールバック用スナップショットを保存する。 */
export function beginFreeTransformDrag(): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return;
  useImageStore.setState({
    freeTransform: {
      ...ft,
      dragSnapshot: {
        corners: [
          [ft.corners[0][0], ft.corners[0][1]],
          [ft.corners[1][0], ft.corners[1][1]],
          [ft.corners[2][0], ft.corners[2][1]],
          [ft.corners[3][0], ft.corners[3][1]],
        ],
        pivotCanvas: [ft.pivotCanvas[0], ft.pivotCanvas[1]],
        warpPoints: ft.warpPoints.map(([x, y]) => [x, y]),
        warpPreset: ft.warpPreset,
        skewYDeg: ft.skewYDeg,
      },
    },
  });
}

/** ハンドル／制御点ドラッグ終了（確定モード自体は維持し、ライブバッジのみ消す）。 */
export function endFreeTransformDrag(): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return;
  if (ft.dragSnapshot === null && ft.liveBadge === null) return;
  useImageStore.setState({
    freeTransform: { ...ft, dragSnapshot: null, liveBadge: null },
  });
}

/** ドラッグ中の `Escape`：進行中の 1 ドラッグだけ巻き戻し、変形セッション自体は継続する。 */
export function cancelFreeTransformDrag(): boolean {
  const ft = useImageStore.getState().freeTransform;
  if (!ft?.dragSnapshot) return false;
  const snap = ft.dragSnapshot;
  const restored: FreeTransformSession = {
    ...ft,
    corners: snap.corners,
    pivotCanvas: snap.pivotCanvas,
    warpPoints: snap.warpPoints,
    warpPreset: snap.warpPreset,
    skewYDeg: snap.skewYDeg,
    dragSnapshot: null,
    liveBadge: null,
  };
  useImageStore.setState({ freeTransform: restored });
  dispatchFreeTransformPreview(restored);
  return true;
}

/** 自由変形の四隅（および任意でピボット・バッジ）を更新しライブ仮更新を送る。 */
export function updateFreeTransformCorners(
  candidateCorners: Quad,
  options?: {
    pivotCanvas?: Vec2;
    liveBadge?: string | null;
    skewYDeg?: number;
    preserveOrientation?: boolean;
  },
): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'free') return;
  const clamped = clampQuadTransition(
    ft.corners,
    candidateCorners,
    ft.boxRect,
    ft.refRect,
    options?.preserveOrientation ?? true,
  );
  const next: FreeTransformSession = {
    ...ft,
    corners: clamped,
    pivotCanvas: options?.pivotCanvas ?? ft.pivotCanvas,
    liveBadge: options?.liveBadge !== undefined ? options.liveBadge : ft.liveBadge,
    skewYDeg: options?.skewYDeg !== undefined ? options.skewYDeg : ft.skewYDeg,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** 回転中心ピボット（キャンバスピクセル座標）を更新する。 */
export function updateFreeTransformPivot(pivotCanvas: Vec2, liveBadge?: string | null): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'free') return;
  if (!Number.isFinite(pivotCanvas[0]) || !Number.isFinite(pivotCanvas[1])) return;
  useImageStore.setState({
    freeTransform: {
      ...ft,
      pivotCanvas,
      liveBadge: liveBadge !== undefined ? liveBadge : ft.liveBadge,
    },
  });
}

/** 下部カプセル `回転°`・`［詳細 ▾］`（`X / Y / W / H / 傾け X / 傾け Y`）の数値入力を反映する。 */
export function updateFreeTransformField(patch: {
  x?: number;
  y?: number;
  w?: number;
  h?: number;
  angleDeg?: number;
  skewXDeg?: number;
  skewYDeg?: number;
}): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'free') return;
  const prevSkewY = ft.skewYDeg;
  let cq = quadToCanvas(ft.corners, ft.boxRect);
  let pivot = ft.pivotCanvas;
  let skewY = prevSkewY;
  let beforeSkewYCq: Quad | null = null;
  let targetSkewY: number | null = null;
  const cur = decomposeCanvasQuad(cq);

  if (patch.x !== undefined && Number.isFinite(patch.x)) {
    const dx = patch.x - cur.x;
    cq = translateCanvasQuad(cq, dx, 0);
    pivot = [pivot[0] + dx, pivot[1]];
  }
  if (patch.y !== undefined && Number.isFinite(patch.y)) {
    const dy = patch.y - cur.y;
    cq = translateCanvasQuad(cq, 0, dy);
    pivot = [pivot[0], pivot[1] + dy];
  }
  if (
    (patch.w !== undefined && Number.isFinite(patch.w)) ||
    (patch.h !== undefined && Number.isFinite(patch.h))
  ) {
    const targetW = patch.w !== undefined ? Math.max(1, patch.w) : cur.w;
    const targetH = patch.h !== undefined ? Math.max(1, patch.h) : cur.h;
    const sx = targetW / Math.max(1e-6, cur.w);
    const sy = targetH / Math.max(1e-6, cur.h);
    cq = scaleCanvasQuadInBasis(cq, quadCenter(cq), sx, sy);
  }
  if (patch.angleDeg !== undefined && Number.isFinite(patch.angleDeg)) {
    const deltaRad = ((patch.angleDeg - cur.angleDeg) * Math.PI) / 180;
    cq = rotateCanvasQuad(cq, pivot, deltaRad);
  }
  if (patch.skewXDeg !== undefined && Number.isFinite(patch.skewXDeg)) {
    const clampedSkewX = Math.max(-75, Math.min(75, patch.skewXDeg));
    const curSkewX = decomposeCanvasQuad(cq).skewXDeg;
    cq = shearCanvasQuadX(cq, curSkewX, clampedSkewX);
  }
  if (patch.skewYDeg !== undefined && Number.isFinite(patch.skewYDeg)) {
    const clampedSkewY = Math.max(-75, Math.min(75, patch.skewYDeg));
    beforeSkewYCq = cq;
    targetSkewY = clampedSkewY;
    cq = shearCanvasQuadY(cq, prevSkewY, clampedSkewY);
  }

  const nextQuad = canvasToQuad(cq, ft.boxRect);
  const clampedQuad = clampQuadTransition(ft.corners, nextQuad, ft.boxRect, ft.refRect, true);
  if (beforeSkewYCq !== null && targetSkewY !== null) {
    if (sameQuad(clampedQuad, nextQuad)) {
      skewY = targetSkewY;
    } else {
      const clampedCq = quadToCanvas(clampedQuad, ft.boxRect);
      const actualDeltaTanY = verticalSkewTanOf(clampedCq) - verticalSkewTanOf(beforeSkewYCq);
      const prevTanY = Math.tan((Math.max(-75, Math.min(75, prevSkewY)) * Math.PI) / 180);
      const rawY = (Math.atan(prevTanY + actualDeltaTanY) * 180) / Math.PI;
      const clampedY = Math.max(-75, Math.min(75, rawY));
      skewY = Object.is(clampedY, -0) ? 0 : clampedY;
    }
  }
  updateFreeTransformCorners(clampedQuad, { pivotCanvas: pivot, skewYDeg: skewY });
}

/** ワープ制御点 1 点を移動しライブ仮更新を送る。 */
export function updateWarpPoint(index: number, nextNormPt: Vec2, liveBadge?: string | null): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'warp') return;
  if (index < 0 || index >= ft.warpPoints.length) return;
  const cx = Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, nextNormPt[0]));
  const cy = Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, nextNormPt[1]));
  if (!Number.isFinite(cx) || !Number.isFinite(cy)) return;
  const nextPts = ft.warpPoints.map((p, i): [number, number] =>
    i === index ? [cx, cy] : [p[0], p[1]],
  );
  const next: FreeTransformSession = {
    ...ft,
    warpPoints: nextPts,
    warpPreset: 'none',
    liveBadge: liveBadge !== undefined ? liveBadge : ft.liveBadge,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** ワープの形プリセット（`なし`/`アーチ`/`旗`/`膨らみ`/`魚眼`/`波`）を適用する。 */
export function setFreeTransformWarpPreset(preset: WarpPresetId): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'warp') return;
  const nextPts = warpPresetGrid(preset, ft.warpCols, ft.warpRows, 0.5);
  const next: FreeTransformSession = {
    ...ft,
    warpPreset: preset,
    warpPoints: nextPts,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** ワープの格子分割数（`2×2` / `3×3` / `4×4`）を変更する。 */
export function setFreeTransformWarpGridSize(size: WarpGridSize): void {
  useToolStore.getState().setWarpGridSize(size);
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.mode !== 'warp') return;
  if (ft.warpCols === size && ft.warpRows === size) return;
  const nextPts =
    ft.warpPreset !== 'none'
      ? warpPresetGrid(ft.warpPreset, size, size, 0.5)
      : resampleWarpGrid(ft.warpCols, ft.warpRows, ft.warpPoints, size, size);
  const next: FreeTransformSession = {
    ...ft,
    warpCols: size,
    warpRows: size,
    warpPoints: nextPts,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** 自由変形／ワープの補間フィルタを変更する（設定記憶＋ライブ仮更新）。 */
export function setFreeTransformFilter(filter: EditWarpFilterDto): void {
  useToolStore.getState().setWarpFilter(filter);
  const ft = useImageStore.getState().freeTransform;
  if (!ft || ft.filter === filter) return;
  const next: FreeTransformSession = { ...ft, filter };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** 自由変形／ワープの現在の変形を恒等へリセットする。 */
export function resetFreeTransform(): void {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return;
  if (ft.mode === 'free') {
    const cq = quadToCanvas(UNIT_QUAD, ft.boxRect);
    const next: FreeTransformSession = {
      ...ft,
      corners: UNIT_QUAD,
      pivotCanvas: quadCenter(cq),
      skewYDeg: 0,
      dragSnapshot: null,
      liveBadge: null,
    };
    useImageStore.setState({ freeTransform: next });
    dispatchFreeTransformPreview(next);
    return;
  }
  const next: FreeTransformSession = {
    ...ft,
    warpPoints: uniformWarpGrid(ft.warpCols, ft.warpRows),
    warpPreset: 'none',
    dragSnapshot: null,
    liveBadge: null,
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
}

/** 矢印キーで自由変形四隅またはワープ全制御点を 1px（⇧ で 10px）移動する。 */
export function nudgeFreeTransform(key: string, shift: boolean): boolean {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return false;
  const step = shift ? 10 : 1;
  let dx = 0;
  let dy = 0;
  if (key === 'ArrowLeft') dx = -step;
  else if (key === 'ArrowRight') dx = step;
  else if (key === 'ArrowUp') dy = -step;
  else if (key === 'ArrowDown') dy = step;
  else return false;

  if (ft.mode === 'free') {
    const cq = translateCanvasQuad(quadToCanvas(ft.corners, ft.boxRect), dx, dy);
    const nextQuad = canvasToQuad(cq, ft.boxRect);
    const clamped = clampQuadTransition(ft.corners, nextQuad, ft.boxRect, ft.refRect, true);
    if (sameQuad(clamped, ft.corners)) return true;
    const actualCanvas = quadToCanvas(clamped, ft.boxRect);
    const prevCanvas = quadToCanvas(ft.corners, ft.boxRect);
    const adx = actualCanvas[0][0] - prevCanvas[0][0];
    const ady = actualCanvas[0][1] - prevCanvas[0][1];
    updateFreeTransformCorners(clamped, {
      pivotCanvas: [ft.pivotCanvas[0] + adx, ft.pivotCanvas[1] + ady],
    });
    return true;
  }

  const du = dx / Math.max(1e-9, ft.refRect.w);
  const dv = dy / Math.max(1e-9, ft.refRect.h);
  const nextPts = ft.warpPoints.map(([x, y]): [number, number] => [
    Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, x + du)),
    Math.min(TRANSFORM_COORD_MAX, Math.max(TRANSFORM_COORD_MIN, y + dv)),
  ]);
  const next: FreeTransformSession = {
    ...ft,
    warpPoints: nextPts,
    warpPreset: 'none',
  };
  useImageStore.setState({ freeTransform: next });
  dispatchFreeTransformPreview(next);
  return true;
}

/** 自由変形／ワープを 1 手 Undo で確定する（`［適用］`・`↵`）。未変更なら 0 手で静かに閉じる。 */
export function confirmFreeTransform(): boolean {
  const ft = useImageStore.getState().freeTransform;
  if (!ft) return false;
  if (isFreeTransformUnchanged(ft)) {
    cancelFreeTransform();
    return true;
  }
  const img = live();
  const payload = buildFreeTransformPayload(ft, 'step');
  if (!payload) {
    cancelFreeTransform();
    return false;
  }

  // セッション終了（覆い復元・道具復帰・プレビュー世代更新）
  const patch: Partial<ImageEditorState> = { freeTransform: null };
  if (
    ft.target.kind === 'nodeMask' &&
    !ft.target.hadNodeOverlay &&
    useImageStore.getState().nodeMaskOverlay?.node === ft.target.node
  ) {
    ++nodeMaskSeq;
    patch.nodeMaskOverlay = null;
  }
  useImageStore.setState(patch);
  const tools = useToolStore.getState();
  if (tools.tool === 'freeTransform' || tools.tool === 'warp') {
    tools.setTool(ft.returnTool);
  }
  if (!img) return false;

  const prevGen = img.freeTransformPreviewGen;
  img.freeTransformPreviewGen++;
  img.pendingFreeTransformPreview = null;
  img.freeTransformPreviewInFlight = false;
  img.freeTransformPreviewFlyingSeq = null;
  img.freeTransformHasPreviewed = false;
  img.freeTransformQueuedDirect = false;
  removeDeferredFreeTransformPreviews(img, prevGen);

  if (payload.kind === 'selection') {
    void runSelectionOp(payload.op);
    img.ctx.syncPending();
    return true;
  }
  img.ctx.send([{ step: payload.step }]);
  img.ctx.syncPending();
  return true;
}

/** 自由変形／ワープを中止し、送信済み仮更新があれば `cancelPreview` で 0 汚染破棄する（`［やめる］`・`esc`・道具切替・レイヤー切替・`beforeSteps`）。 */
export function cancelFreeTransform(): boolean {
  const ft = useImageStore.getState().freeTransform;
  const img = live();
  const hadRuntime = img
    ? img.freeTransformHasPreviewed ||
      img.freeTransformQueuedDirect ||
      img.pendingFreeTransformPreview !== null
    : false;
  if (!ft && !hadRuntime) return false;

  const patch: Partial<ImageEditorState> = { freeTransform: null };
  if (
    ft &&
    ft.target.kind === 'nodeMask' &&
    !ft.target.hadNodeOverlay &&
    useImageStore.getState().nodeMaskOverlay?.node === ft.target.node
  ) {
    ++nodeMaskSeq;
    patch.nodeMaskOverlay = null;
  }
  if (ft) useImageStore.setState(patch);

  if (ft) {
    const tools = useToolStore.getState();
    if (tools.tool === 'freeTransform' || tools.tool === 'warp') {
      tools.setTool(ft.returnTool);
    }
  }

  if (img) {
    const prevGen = img.freeTransformPreviewGen;
    img.freeTransformPreviewGen++;
    img.pendingFreeTransformPreview = null;
    img.freeTransformPreviewInFlight = false;
    img.freeTransformPreviewFlyingSeq = null;
    removeDeferredFreeTransformPreviews(img, prevGen);
    const shouldCancelDoc = img.freeTransformQueuedDirect;
    const shouldCancelSel = ft?.target.kind === 'selectionMask' && img.freeTransformHasPreviewed;
    img.freeTransformHasPreviewed = false;
    img.freeTransformQueuedDirect = false;
    if (shouldCancelSel) {
      void runSelectionOp({ type: 'cancelPreview' });
    } else if (shouldCancelDoc) {
      img.ctx.send([{ step: { type: 'cancelPreview' } }]);
    }
    img.ctx.syncPending();
  }
  return true;
}

// ===== 遠近の補正（⇧C、`image.perspective` v1。M24 段 6） =====

function parsePerspectiveParams(raw: Record<string, unknown>): {
  mode: EditPerspectiveModeDto;
  vertical: number;
  horizontal: number;
  aspect: number;
  quad: Quad;
  canvas: EditRotateCanvasDto;
  filter: EditWarpFilterDto;
} {
  const mode: EditPerspectiveModeDto = raw.mode === 'quad' ? 'quad' : 'sliders';
  const clamp100 = (v: unknown) =>
    typeof v === 'number' && Number.isFinite(v) ? Math.max(-100, Math.min(100, v)) : 0;
  const vertical = clamp100(raw.vertical);
  const horizontal = clamp100(raw.horizontal);
  const aspect = clamp100(raw.aspect);
  let quad: Quad = UNIT_QUAD;
  if (Array.isArray(raw.quad) && raw.quad.length === 4) {
    const pts: [number, number][] = [];
    for (const p of raw.quad) {
      if (
        Array.isArray(p) &&
        p.length >= 2 &&
        typeof p[0] === 'number' &&
        typeof p[1] === 'number' &&
        Number.isFinite(p[0]) &&
        Number.isFinite(p[1])
      ) {
        pts.push([p[0], p[1]]);
      }
    }
    if (pts.length === 4) {
      const cand: Quad = [pts[0]!, pts[1]!, pts[2]!, pts[3]!];
      if (isValidPerspectiveQuad(cand)) quad = cand;
    }
  }
  const canvas: EditRotateCanvasDto =
    raw.canvas === 'keep' || raw.canvas === 'expand' || raw.canvas === 'crop' ? raw.canvas : 'crop';
  const filter: EditWarpFilterDto =
    raw.filter === 'nearest' || raw.filter === 'bilinear' || raw.filter === 'lanczos3'
      ? raw.filter
      : 'lanczos3';
  return { mode, vertical, horizontal, aspect, quad, canvas, filter };
}

function isPerspectiveIdentityState(
  p: Pick<PerspectiveSession, 'mode' | 'vertical' | 'horizontal' | 'aspect' | 'quad'>,
): boolean {
  if (p.mode === 'sliders') {
    return p.vertical === 0 && p.horizontal === 0 && p.aspect === 0;
  }
  return sameQuad(p.quad, UNIT_QUAD);
}

function isPerspectiveUnchanged(p: PerspectiveSession): boolean {
  const ini = p.initial;
  if (p.node === null) {
    return isPerspectiveIdentityState(p);
  }
  if (p.mode !== ini.mode || p.filter !== ini.filter) return false;
  if (p.mode === 'sliders') {
    return (
      Math.abs(p.vertical - ini.vertical) < 1e-9 &&
      Math.abs(p.horizontal - ini.horizontal) < 1e-9 &&
      Math.abs(p.aspect - ini.aspect) < 1e-9 &&
      p.canvas === ini.canvas
    );
  }
  return sameQuad(p.quad, ini.quad);
}

function buildPerspectiveStep(
  p: PerspectiveSession,
  commitMode: 'preview' | 'step',
  overrideQuadIdentity = false,
): EditStepDto {
  const quad: [[number, number], [number, number], [number, number], [number, number]] =
    overrideQuadIdentity
      ? [
          [0, 0],
          [1, 0],
          [1, 1],
          [0, 1],
        ]
      : [
          [p.quad[0][0], p.quad[0][1]],
          [p.quad[1][0], p.quad[1][1]],
          [p.quad[2][0], p.quad[2][1]],
          [p.quad[3][0], p.quad[3][1]],
        ];
  return {
    type: 'applyPerspective',
    mode: overrideQuadIdentity ? 'quad' : p.mode,
    vertical: overrideQuadIdentity ? 0 : p.vertical,
    horizontal: overrideQuadIdentity ? 0 : p.horizontal,
    aspect: overrideQuadIdentity ? 0 : p.aspect,
    quad,
    canvas: p.canvas,
    filter: p.filter,
    node: p.node,
    commitMode,
  };
}

function removeDeferredPerspectivePreviews(img: ImageRuntime, gen?: number): void {
  if (img.deferredBatches.length === 0) return;
  img.deferredBatches = img.deferredBatches.filter(
    (b) =>
      !b.steps.some(
        (s) =>
          s.tag?.kind === 'perspectivePreview' &&
          s.step.type !== 'cancelPreview' &&
          (gen === undefined || s.tag.gen === gen),
      ),
  );
}

function flushPerspectivePreview(img: ImageRuntime): void {
  if (img.perspectivePreviewInFlight) return;
  const slot = img.pendingPerspectivePreview;
  if (!slot || slot.gen !== img.perspectivePreviewGen) {
    img.pendingPerspectivePreview = null;
    return;
  }
  img.pendingPerspectivePreview = null;
  const wasDeferred = isRetouchGateActive(img);
  const ok = img.ctx.send([
    {
      step: slot.step,
      tag: {
        kind: 'perspectivePreview',
        gen: slot.gen,
        unwarpedGen: slot.unwarpedGen,
      },
    },
  ]);
  if (ok) {
    img.perspectiveHasPreviewed = true;
    img.perspectivePreviewInFlight = true;
    if (!wasDeferred) {
      img.perspectiveQueuedDirect = true;
    }
  } else if (
    slot.unwarpedGen !== undefined &&
    img.activePerspectiveUnwarped?.gen === slot.unwarpedGen
  ) {
    img.activePerspectiveUnwarped = null;
    img.perspectiveUnwarpedConfirmed = null;
  }
}

function clearPerspectivePreviewOnRust(img: ImageRuntime, unwarpedGen?: number): boolean {
  const prevGen = img.perspectivePreviewGen;
  const nextGen = ++img.perspectivePreviewGen;
  img.pendingPerspectivePreview = null;
  img.perspectivePreviewInFlight = false;
  img.perspectivePreviewFlyingSeq = null;
  removeDeferredPerspectivePreviews(img, prevGen);
  if (unwarpedGen === undefined) {
    img.activePerspectiveUnwarped = null;
    img.perspectiveUnwarpedConfirmed = null;
  }
  const shouldCancel = img.perspectiveQueuedDirect;
  img.perspectiveHasPreviewed = false;
  img.perspectiveQueuedDirect = false;
  let sentCancel = false;
  if (shouldCancel) {
    sentCancel = img.ctx.send([
      {
        step: { type: 'cancelPreview' },
        tag:
          unwarpedGen !== undefined
            ? { kind: 'perspectivePreview', gen: nextGen, unwarpedGen }
            : undefined,
      },
    ]);
    if (
      !sentCancel &&
      unwarpedGen !== undefined &&
      img.activePerspectiveUnwarped?.gen === unwarpedGen
    ) {
      img.activePerspectiveUnwarped = null;
      img.perspectiveUnwarpedConfirmed = null;
    }
  }
  img.ctx.syncPending();
  return sentCancel;
}

/**
 * 遠近の補正（`sliders` 方式、または `quad` 方式の未変形入力表示）の仮更新を送る。
 * - `quad` 方式で既存有効ノードを扱う場合は `quad = UNIT_QUAD` 恒等仮更新を送り、応答到着時に `quadBounds` を確定する（C1）。
 * - 新規追加（または無効ノード）の `quad` 方式で `sliders` 仮更新送信済みだった場合は `cancelPreview` の応答到着時に `quadBounds` を確定する（C1）。
 */
function dispatchPerspectivePreview(p: PerspectiveSession, forceQuadUnwarped = false): void {
  const img = opened();
  if (!img) return;
  if (p.mode === 'quad') {
    const existingEnabled =
      p.node !== null && Boolean(useEditorStore.getState().doc.nodes[p.node]?.enabled);
    if (!existingEnabled) {
      if (!forceQuadUnwarped) return;
      if (img.perspectiveQueuedDirect) {
        const uGen = ++img.perspectiveUnwarpedGen;
        img.activePerspectiveUnwarped = { gen: uGen, expectProvisional: false };
        img.perspectiveUnwarpedConfirmed = null;
        clearPerspectivePreviewOnRust(img, uGen);
      } else {
        clearPerspectivePreviewOnRust(img);
      }
      return;
    }
    if (!forceQuadUnwarped) return;
    const prevGen = img.perspectivePreviewGen;
    const nextGen = ++img.perspectivePreviewGen;
    img.pendingPerspectivePreview = null;
    img.perspectivePreviewInFlight = false;
    img.perspectivePreviewFlyingSeq = null;
    removeDeferredPerspectivePreviews(img, prevGen);
    const uGen = ++img.perspectiveUnwarpedGen;
    img.activePerspectiveUnwarped = { gen: uGen, expectProvisional: true };
    img.perspectiveUnwarpedConfirmed = null;
    const step = buildPerspectiveStep(p, 'preview', true);
    img.pendingPerspectivePreview = { step, gen: nextGen, unwarpedGen: uGen };
    flushPerspectivePreview(img);
    return;
  }
  // sliders 方式
  img.activePerspectiveUnwarped = null;
  img.perspectiveUnwarpedConfirmed = null;
  if (isPerspectiveUnchanged(p)) {
    clearPerspectivePreviewOnRust(img);
    return;
  }
  const step = buildPerspectiveStep(p, 'preview', false);
  img.pendingPerspectivePreview = { step, gen: img.perspectivePreviewGen };
  flushPerspectivePreview(img);
}

/** 遠近の補正（⇧C）を開始する（左レール再クリック時は進行中セッションを維持）。 */
export function startPerspective(explicitNodeId?: number): boolean {
  const img = opened();
  const es = useEditorStore.getState();
  const s = useImageStore.getState();
  const view = s.view;
  if (!img || es.phase !== 'open' || !view || s.mlBusy !== null) return false;
  if (isMultiFrameImage(view, es.source)) {
    notify(t.transform.perspectiveFramesUnavailable);
    return false;
  }
  if (s.perspective !== null) {
    if (explicitNodeId === undefined || s.perspective.node === explicitNodeId) {
      return true;
    }
    cancelPerspective();
  }

  // 対象ノードの決定：明示指定 → 選択中 → 最後の有効な image.perspective（なければ末尾新規追加）
  const pickPerspective = (
    id: number | null | undefined,
    requireEnabled: boolean,
  ): number | null => {
    if (id == null) return null;
    const n = es.doc.nodes[id];
    if (!n || n.op !== 'image.perspective') return null;
    if (requireEnabled && !n.enabled) return null;
    return id;
  };
  const node =
    explicitNodeId !== undefined
      ? pickPerspective(explicitNodeId, false)
      : (pickPerspective(es.selected, true) ??
        [...es.doc.order]
          .reverse()
          .find(
            (id) => es.doc.nodes[id]?.op === 'image.perspective' && es.doc.nodes[id]?.enabled,
          ) ??
        null);

  if (node !== null && hasDownstreamGeometryForNode(es.doc, node)) {
    useEditorStore.setState({ selected: node, panel: 'ops' });
    notify(t.transform.perspUseParams);
    return false;
  }
  if (node !== null) {
    const directLocked = Boolean(es.doc.nodes[node]?.meta?.locked);
    const layer = view.layers ? findLayer(view.layers, node) : null;
    if (directLocked || (layer && view.layers && isEffectivelyLocked(view.layers, layer))) {
      notify(t.transform.perspLockedBlocked);
      return false;
    }
  }

  if (s.crop) cancelCrop();
  if (s.freeTransform) cancelFreeTransform();
  if (s.maskPaintMode) stopMaskPaintMode();
  if (s.whiteBalancePick) cancelWhiteBalancePick();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (s.compare) stopCompare();
  strokeCancel();
  cancelGradientDrag();
  cancelRetouchStream();
  cancelLayerTransformDrag();
  sealLayerTransform();
  cancelLayerBlend();
  sealLayerBlend();
  if (useImageStore.getState().sourcePickMode) {
    useImageStore.setState({ sourcePickMode: false });
  }

  const tools = useToolStore.getState();
  const fallback = defaultBrushFor(s.pixelArt, targetPixelFormat(view, s.selectedLayerId));
  const returnTool: EditorTool =
    tools.tool === 'perspective' ||
    tools.tool === 'crop' ||
    tools.tool === 'freeTransform' ||
    tools.tool === 'warp'
      ? fallback
      : tools.tool;

  const parsed =
    node !== null && es.doc.nodes[node]
      ? parsePerspectiveParams(paramsOf(es.doc.nodes[node]!))
      : {
          mode: 'sliders' as EditPerspectiveModeDto,
          vertical: 0,
          horizontal: 0,
          aspect: 0,
          quad: UNIT_QUAD,
          canvas: 'crop' as EditRotateCanvasDto,
          filter: tools.warpFilter,
        };

  const existingEnabled = node !== null && Boolean(es.doc.nodes[node]?.enabled);
  const quadBounds: Bounds | null =
    parsed.mode === 'quad'
      ? existingEnabled
        ? null
        : { w: view.fullWidth, h: view.fullHeight }
      : null;

  const session: PerspectiveSession = {
    node,
    mode: parsed.mode,
    vertical: parsed.vertical,
    horizontal: parsed.horizontal,
    aspect: parsed.aspect,
    quad: parsed.quad,
    quadBounds,
    canvas: parsed.canvas,
    filter: parsed.filter,
    selectedPin: null,
    initial: {
      mode: parsed.mode,
      vertical: parsed.vertical,
      horizontal: parsed.horizontal,
      aspect: parsed.aspect,
      quad: [
        [parsed.quad[0][0], parsed.quad[0][1]],
        [parsed.quad[1][0], parsed.quad[1][1]],
        [parsed.quad[2][0], parsed.quad[2][1]],
        [parsed.quad[3][0], parsed.quad[3][1]],
      ],
      canvas: parsed.canvas,
      filter: parsed.filter,
    },
    returnTool,
    dragSnapshot: null,
    liveBadge: null,
  };

  img.perspectivePreviewGen++;
  img.pendingPerspectivePreview = null;
  img.perspectivePreviewInFlight = false;
  img.perspectivePreviewFlyingSeq = null;
  img.perspectiveHasPreviewed = false;
  img.perspectiveQueuedDirect = false;
  img.activePerspectiveUnwarped = null;
  img.perspectiveUnwarpedConfirmed = null;

  if (node !== null) {
    useEditorStore.setState({ selected: node });
  }
  tools.setTool('perspective');
  useImageStore.setState({ perspective: session });
  // 既存有効ノードの quad 方式を開いた直後は未変形入力画像を表示するため恒等仮更新を送り、応答到着まで quadBounds を待機する（C1）
  if (session.mode === 'quad' && existingEnabled) {
    dispatchPerspectivePreview(session, true);
  }
  return true;
}

/** 遠近の補正の方式（`sliders`｜`quad`）を切り替える。 */
export function switchPerspectiveMode(nextMode: EditPerspectiveModeDto): void {
  const s = useImageStore.getState();
  const p = s.perspective;
  if (!p || p.mode === nextMode) return;
  const img = opened();
  const existingEnabled =
    p.node !== null && Boolean(useEditorStore.getState().doc.nodes[p.node]?.enabled);
  const needsAsyncUnwarped =
    nextMode === 'quad' && (existingEnabled || Boolean(img?.perspectiveQueuedDirect));
  const quadBounds: Bounds | null =
    nextMode === 'quad'
      ? needsAsyncUnwarped
        ? null
        : s.view
          ? { w: s.view.fullWidth, h: s.view.fullHeight }
          : null
      : null;
  const next: PerspectiveSession = {
    ...p,
    mode: nextMode,
    quadBounds,
    selectedPin: null,
    dragSnapshot: null,
    liveBadge: null,
  };
  useImageStore.setState({ perspective: next });
  dispatchPerspectivePreview(next, nextMode === 'quad');
}

/** 遠近の補正のスライダー値（垂直・水平・縦横比）を更新しライブ仮更新を送る。 */
export function updatePerspectiveSliders(patch: {
  vertical?: number;
  horizontal?: number;
  aspect?: number;
}): void {
  const p = useImageStore.getState().perspective;
  if (!p) return;
  const clamp100 = (v: number) => Math.max(-100, Math.min(100, Math.round(v * 10) / 10));
  const vertical =
    patch.vertical !== undefined && Number.isFinite(patch.vertical)
      ? clamp100(patch.vertical)
      : p.vertical;
  const horizontal =
    patch.horizontal !== undefined && Number.isFinite(patch.horizontal)
      ? clamp100(patch.horizontal)
      : p.horizontal;
  const aspect =
    patch.aspect !== undefined && Number.isFinite(patch.aspect) ? clamp100(patch.aspect) : p.aspect;
  if (vertical === p.vertical && horizontal === p.horizontal && aspect === p.aspect) return;
  const next: PerspectiveSession = { ...p, vertical, horizontal, aspect };
  useImageStore.setState({ perspective: next });
  if (next.mode === 'sliders') {
    dispatchPerspectivePreview(next);
  }
}

/** 遠近の補正の余白の扱い（`crop`｜`keep`｜`expand`）を変更する。 */
export function updatePerspectiveCanvas(canvas: EditRotateCanvasDto): void {
  const p = useImageStore.getState().perspective;
  if (!p || p.canvas === canvas) return;
  const next: PerspectiveSession = { ...p, canvas };
  useImageStore.setState({ perspective: next });
  if (next.mode === 'sliders') {
    dispatchPerspectivePreview(next);
  }
}

/** 遠近の補正の補間フィルタを変更する（設定記憶＋`sliders` 時ライブ仮更新）。 */
export function updatePerspectiveFilter(filter: EditWarpFilterDto): void {
  useToolStore.getState().setWarpFilter(filter);
  const p = useImageStore.getState().perspective;
  if (!p || p.filter === filter) return;
  const next: PerspectiveSession = { ...p, filter };
  useImageStore.setState({ perspective: next });
  if (next.mode === 'sliders') {
    dispatchPerspectivePreview(next);
  }
}

/** 遠近の補正 4 点ピンの選択インデックスを更新する（矢印キー微調整用）。 */
export function selectPerspectivePin(pin: number | null): void {
  const p = useImageStore.getState().perspective;
  if (!p || p.mode !== 'quad') return;
  if (p.selectedPin === pin) return;
  useImageStore.setState({ perspective: { ...p, selectedPin: pin } });
}

/** 遠近の補正 4 点ピンドラッグ開始時のロールバック用スナップショットを保存する。 */
export function beginPerspectiveDrag(): void {
  const p = useImageStore.getState().perspective;
  if (!p || p.mode !== 'quad') return;
  useImageStore.setState({
    perspective: {
      ...p,
      dragSnapshot: {
        quad: [
          [p.quad[0][0], p.quad[0][1]],
          [p.quad[1][0], p.quad[1][1]],
          [p.quad[2][0], p.quad[2][1]],
          [p.quad[3][0], p.quad[3][1]],
        ],
      },
    },
  });
}

/** 遠近の補正 4 点ピンドラッグ終了（ライブバッジのみ消す）。 */
export function endPerspectiveDrag(): void {
  const p = useImageStore.getState().perspective;
  if (!p) return;
  if (p.dragSnapshot === null && p.liveBadge === null) return;
  useImageStore.setState({ perspective: { ...p, dragSnapshot: null, liveBadge: null } });
}

/** ドラッグ中の `Escape` / `pointercancel` / `window blur`：1 ドラッグのみ巻き戻しセッション継続。 */
export function cancelPerspectiveDrag(): boolean {
  const p = useImageStore.getState().perspective;
  if (!p?.dragSnapshot) return false;
  useImageStore.setState({
    perspective: {
      ...p,
      quad: p.dragSnapshot.quad,
      dragSnapshot: null,
      liveBadge: null,
    },
  });
  return true;
}

/** 遠近の補正 4 点ピン座標を更新する（`[-1.0, 2.0]` 厳密凸クランプ。未変形入力を維持するためプレビュー再送はしない）。 */
export function updatePerspectiveQuad(
  candidateQuad: Quad,
  options?: { liveBadge?: string | null; selectedPin?: number | null },
): void {
  const p = useImageStore.getState().perspective;
  if (!p || p.mode !== 'quad') return;
  const clamped = clampPerspectiveQuadTransition(p.quad, candidateQuad);
  useImageStore.setState({
    perspective: {
      ...p,
      quad: clamped,
      selectedPin: options?.selectedPin !== undefined ? options.selectedPin : p.selectedPin,
      liveBadge: options?.liveBadge !== undefined ? options.liveBadge : p.liveBadge,
    },
  });
}

/** 矢印キーによる遠近の補正微調整（`quad`：選択ピン／全体 1px・⇧10px、`sliders`：垂直・水平 ±1・⇧±10）。 */
export function nudgePerspective(key: string, shift: boolean): boolean {
  const p = useImageStore.getState().perspective;
  const view = useImageStore.getState().view;
  if (!p || !view) return false;
  const step = shift ? 10 : 1;
  if (p.mode === 'sliders') {
    if (key === 'ArrowUp') {
      updatePerspectiveSliders({ vertical: p.vertical + step });
      return true;
    }
    if (key === 'ArrowDown') {
      updatePerspectiveSliders({ vertical: p.vertical - step });
      return true;
    }
    if (key === 'ArrowRight') {
      updatePerspectiveSliders({ horizontal: p.horizontal + step });
      return true;
    }
    if (key === 'ArrowLeft') {
      updatePerspectiveSliders({ horizontal: p.horizontal - step });
      return true;
    }
    return false;
  }
  if (!p.quadBounds) return false;
  let dx = 0;
  let dy = 0;
  if (key === 'ArrowLeft') dx = -step;
  else if (key === 'ArrowRight') dx = step;
  else if (key === 'ArrowUp') dy = -step;
  else if (key === 'ArrowDown') dy = step;
  else return false;
  const du = dx / Math.max(1, p.quadBounds.w);
  const dv = dy / Math.max(1, p.quadBounds.h);
  const cand: [Vec2, Vec2, Vec2, Vec2] = [p.quad[0], p.quad[1], p.quad[2], p.quad[3]];
  if (p.selectedPin !== null && p.selectedPin >= 0 && p.selectedPin < 4) {
    const pt = cand[p.selectedPin]!;
    cand[p.selectedPin] = [pt[0] + du, pt[1] + dv];
  } else {
    for (let i = 0; i < 4; i++) {
      cand[i] = [cand[i]![0] + du, cand[i]![1] + dv];
    }
  }
  updatePerspectiveQuad(cand);
  return true;
}

/** 遠近の補正を現在の方式の初期値（スライダー 0 または 4 隅恒等）へリセットする。 */
export function resetPerspective(): void {
  const p = useImageStore.getState().perspective;
  if (!p) return;
  const next: PerspectiveSession =
    p.mode === 'sliders'
      ? {
          ...p,
          vertical: 0,
          horizontal: 0,
          aspect: 0,
          canvas: 'crop',
          dragSnapshot: null,
          liveBadge: null,
        }
      : {
          ...p,
          quad: UNIT_QUAD,
          selectedPin: null,
          dragSnapshot: null,
          liveBadge: null,
        };
  useImageStore.setState({ perspective: next });
  if (next.mode === 'sliders') {
    dispatchPerspectivePreview(next);
  }
}

/** 遠近の補正を 1 手 Undo で確定する（`［適用］`・`↵`）。未変更なら 0 手で静かに閉じる。 */
export function confirmPerspective(): boolean {
  const p = useImageStore.getState().perspective;
  if (!p) return false;
  if (isPerspectiveUnchanged(p)) {
    cancelPerspective();
    return true;
  }
  const img = live();
  useImageStore.setState({ perspective: null });
  const tools = useToolStore.getState();
  if (tools.tool === 'perspective') {
    tools.setTool(p.returnTool);
  }
  if (!img) return false;

  const prevGen = img.perspectivePreviewGen;
  img.perspectivePreviewGen++;
  img.pendingPerspectivePreview = null;
  img.perspectivePreviewInFlight = false;
  img.perspectivePreviewFlyingSeq = null;
  img.perspectiveHasPreviewed = false;
  img.perspectiveQueuedDirect = false;
  img.activePerspectiveUnwarped = null;
  img.perspectiveUnwarpedConfirmed = null;
  removeDeferredPerspectivePreviews(img, prevGen);

  const step = buildPerspectiveStep(p, 'step', false);
  img.ctx.send([{ step }], {
    selectCreated: p.node === null,
    selectCreatedOp: 'image.perspective',
  });
  img.ctx.syncPending();
  return true;
}

/** 遠近の補正を中止し、送信済み仮更新があれば `cancelPreview` で 0 汚染破棄する（`［やめる］`・`esc`）。 */
export function cancelPerspective(): boolean {
  const p = useImageStore.getState().perspective;
  const img = live();
  const hadRuntime = img
    ? img.perspectiveHasPreviewed ||
      img.perspectiveQueuedDirect ||
      img.pendingPerspectivePreview !== null
    : false;
  if (!p && !hadRuntime) return false;

  if (p) {
    useImageStore.setState({ perspective: null });
    const tools = useToolStore.getState();
    if (tools.tool === 'perspective') {
      tools.setTool(p.returnTool);
    }
  }
  if (img) {
    clearPerspectivePreviewOnRust(img);
  }
  return true;
}

// ===== ゆがみ（Y、`image.liquify` v1、`Step::LiquifyStream`。M24 段 6） =====

export type LiquifyTargetBlockReason =
  'hidden' | 'locked' | 'adjustment' | 'passThrough' | 'resizedGroup' | 'downstreamGeometry';

/** ゆがみ（Y）の現在対象を判定する（平坦背骨・背景・画素／画像／分離グループを許可）。 */
export function resolveLiquifyTarget(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  selectedLayerId: number | null,
): { ok: true; target: EditPaintTargetDto } | { ok: false; reason: LiquifyTargetBlockReason } {
  if (!isLayerDocument(layers) || !layers) {
    return { ok: true, target: { type: 'backboneTail' } };
  }
  if (selectedLayerId === null) {
    if (hasDownstreamGeometryForBackground(layers, doc)) {
      return { ok: false, reason: 'downstreamGeometry' };
    }
    return { ok: true, target: { type: 'background' } };
  }
  const layer = findLayer(layers, selectedLayerId);
  if (!layer) {
    return { ok: true, target: { type: 'background' } };
  }
  if (isEffectivelyLocked(layers, layer)) {
    return { ok: false, reason: 'locked' };
  }
  if (!isEffectivelyVisible(layers, layer)) {
    return { ok: false, reason: 'hidden' };
  }
  if (layer.kind === 'passThroughGroup') {
    return { ok: false, reason: 'passThrough' };
  }
  if (layer.kind === 'adjustment') {
    return { ok: false, reason: 'adjustment' };
  }
  if (hasDownstreamGeometryForLayer(layers, doc, layer)) {
    return { ok: false, reason: 'downstreamGeometry' };
  }
  const anc = ancestorIsolatedGroupInfo(layers, layer);
  if (anc.hasResizedAncestor) {
    return { ok: false, reason: 'resizedGroup' };
  }
  return { ok: true, target: { type: 'layer', node: layer.id } };
}

function liquifyNodeHasStrokes(doc: EditorDoc, nodeId: number): boolean {
  const node = doc.nodes[nodeId];
  if (!node || node.op !== 'image.liquify' || !node.enabled || node.meta?.locked) return false;
  if (node.log?.field === 'strokes') return node.log.count > 0;
  const raw = paramsOf(node).strokes;
  return Array.isArray(raw) && raw.length > 0;
}

/** 現在の対象が持つ有効・非ロックかつ非空の `image.liquify` ノード ID 列（`［すべてリセット］` 用。M2）。 */
export function liquifyTargetNodes(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  selectedLayerId: number | null,
): number[] {
  const isBranchStepOp = (n: NonNullable<EditorDoc['nodes'][number]>): boolean =>
    n.op === 'image.liquify' ||
    n.op === 'image.transform' ||
    n.op === 'image.warp' ||
    n.op === 'image.resize' ||
    n.op === 'paint.actions' ||
    (n.op === 'layer.blend' && n.meta?.role === 'selectionTransform');

  const collectChain = (
    tailId: number | null | undefined,
    stopNodeId: number | null = null,
  ): number[] => {
    const out: number[] = [];
    const seen = new Set<number>();
    let cur: number | null | undefined = tailId;
    while (cur != null && cur !== stopNodeId && !seen.has(cur)) {
      seen.add(cur);
      const n = doc.nodes[cur];
      if (!n || !isBranchStepOp(n)) break;
      if (n.op === 'image.liquify' && liquifyNodeHasStrokes(doc, cur)) {
        out.push(cur);
      }
      const inp = n.inputs[0];
      cur = inp && inp.from === 'node' ? inp.id : null;
    }
    return out;
  };
  if (!isLayerDocument(layers) || !layers) {
    return doc.order.filter((id) => liquifyNodeHasStrokes(doc, id));
  }
  if (selectedLayerId === null) {
    // 背景プリアンブル：先頭ルートレイヤーの inputs[0] から rootInput まで遡り、SelectionTransform や無効化変形越しでも全収集（M2）
    const stopId = layers.rootInput.from === 'node' ? layers.rootInput.id : null;
    const firstRoot = layers.layers.find((l) => l.chain.type === 'root' && l.indexInChain === 0);
    const firstRootIn0 = firstRoot ? doc.nodes[firstRoot.id]?.inputs[0] : undefined;
    const tail =
      firstRootIn0 && firstRootIn0.from === 'node'
        ? firstRootIn0.id
        : (layers.rootLiquifyNode ??
          layers.rootWarpNode ??
          layers.rootTransformNode ??
          layers.rootPaintNode);
    return collectChain(tail, stopId);
  }
  const layer = findLayer(layers, selectedLayerId);
  if (!layer) return [];
  if (
    isEffectivelyLocked(layers, layer) ||
    layer.kind === 'passThroughGroup' ||
    layer.kind === 'adjustment'
  ) {
    return [];
  }
  const blendNode = doc.nodes[layer.id];
  let branchIn = blendNode?.inputs[1];
  // ClippedBase：外側 layer.blend.inputs[1] から atop 連鎖を inputs[0] へ遡って内側 L0_place.inputs[1] を得る（M2）
  if (layer.clippedBase && branchIn && branchIn.from === 'node') {
    const seenClip = new Set<number>();
    let curId: number | null = branchIn.id;
    while (curId !== null && !seenClip.has(curId)) {
      seenClip.add(curId);
      const cn: EditorDoc['nodes'][number] | undefined = doc.nodes[curId];
      if (!cn || cn.op !== 'layer.blend') break;
      if (paramsOf(cn).composite === 'atop') {
        const prevIn: (typeof cn.inputs)[number] | undefined = cn.inputs[0];
        curId = prevIn && prevIn.from === 'node' ? prevIn.id : null;
        continue;
      }
      branchIn = cn.inputs[1];
      break;
    }
  }
  const tail =
    branchIn && branchIn.from === 'node'
      ? branchIn.id
      : (layer.liquifyNode ??
        layer.warpNode ??
        layer.transformNode ??
        layer.resizeNode ??
        layer.paintNode);
  return collectChain(tail);
}

/** ゆがみ（Y）のブロック理由に対応する自然な日本語メッセージを返す。 */
function liquifyBlockMessage(reason: LiquifyTargetBlockReason): string {
  switch (reason) {
    case 'hidden':
      return t.transform.liquifyHiddenBlocked;
    case 'locked':
      return t.transform.liquifyLockedBlocked;
    case 'adjustment':
      return t.transform.liquifyAdjustmentBlocked;
    case 'passThrough':
      return t.transform.passThroughBlocked;
    case 'resizedGroup':
      return t.transform.liquifyResizedGroupBlocked;
    case 'downstreamGeometry':
      return t.transform.liquifyDownstreamGeometryBlocked;
  }
}

/** ゆがみ（Y）のストリーミングドラッグを開始し、初回チャンク（`skipFirst: false`）を送出する。 */
export function liquifyStreamStart(fixedPt: Point): boolean {
  const img = opened();
  if (!img || useImageStore.getState().mlBusy !== null) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.transform.framesUnavailable);
    return false;
  }
  const decision = resolveLiquifyTarget(s.view?.layers, es.doc, s.selectedLayerId);
  if (!decision.ok) {
    notify(liquifyBlockMessage(decision.reason));
    return false;
  }
  const tools = useToolStore.getState();
  const startPt: Point = [Math.round(fixedPt[0]), Math.round(fixedPt[1])];

  if (img.activeRetouch !== null) {
    cancelRetouchStream();
  }
  if (s.perspective) cancelPerspective();
  if (s.freeTransform) cancelFreeTransform();
  strokeCancel();
  cancelGradientDrag();
  sealLayerTransform();
  sealLayerBlend();

  const builder = new LiquifyStreamBuilder({
    tool: resolveLiquifyEngineTool(tools.liquifySubtool, tools.liquifyTwirlDir),
    size: tools.liquifySize,
    hardness: tools.liquifyHardness,
    strength: tools.liquifyStrength,
    spacing: tools.liquifySpacing,
  });
  builder.start(startPt);
  const gen = ++img.retouchStreamGen;
  img.activeRetouch = {
    kind: 'liquify',
    builder,
    target: decision.target,
    filter: tools.liquifyFilter,
    edge: tools.liquifyEdge,
    gen,
    inFlight: false,
    provisionalDirty: false,
    completedChunks: 0,
    finishing: false,
    finishSent: false,
  };
  useImageStore.setState({ liquifyStreaming: true });
  flushRetouchStream(img);
  return img.activeRetouch?.gen === gen;
}

/** ゆがみドラッグ中の `1/256 px` キャンバス座標列をバッファへ積み、単一 in-flight で合流送出する。 */
export function liquifyStreamMove(fixedPoints: readonly Point[]): void {
  const img = live();
  const stream = img?.activeRetouch;
  if (!img || !stream || stream.kind !== 'liquify') return;
  let added = false;
  for (const p of fixedPoints) {
    if (stream.builder.add(p)) added = true;
  }
  if (added) {
    flushRetouchStream(img);
  }
}

/** ゆがみドラッグを終了して 1 手確定する（`pointerup`・FIFO 終了ゲート経由）。 */
export function liquifyStreamEnd(): void {
  const img = live();
  const stream = img?.activeRetouch;
  if (!img || !stream || stream.kind !== 'liquify') return;
  img.activeRetouch = null;
  useImageStore.setState({ liquifyStreaming: false });

  if (!stream.provisionalDirty) {
    const tail = stream.builder.takeChunk();
    if (!tail) return;
    img.ctx.push([
      {
        step: {
          type: 'liquifyStream',
          target: stream.target,
          strokes: [tail],
          filter: stream.filter,
          edge: stream.edge,
          stream: false,
        },
      },
    ]);
    return;
  }

  stream.finishing = true;
  img.finishingRetouch = stream;
  if (!stream.inFlight) {
    sendStreamFinish(img, stream);
  } else {
    img.ctx.syncPending();
  }
}

/** 進行中のゆがみストリーミングドラッグを即座に打ち切り（0 汚染 `cancelPreview`）。 */
export function cancelLiquifyStream(): boolean {
  const img = live();
  if (img?.activeRetouch?.kind === 'liquify' || useImageStore.getState().liquifyStreaming) {
    return cancelRetouchStream();
  }
  return false;
}

/** 現在の対象に適用されている `image.liquify` ノードのストロークを 1 手 Undo で全消去する（`［すべてリセット］`）。 */
export function resetLiquifyForCurrentTarget(): boolean {
  const img = opened();
  if (!img) return false;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const nodes = liquifyTargetNodes(s.view?.layers, es.doc, s.selectedLayerId);
  if (nodes.length === 0) return false;
  cancelLiquifyStream();
  const step: EditStepDto =
    nodes.length === 1
      ? {
          type: 'commit',
          mode: 'step',
          edit: { type: 'setParam', node: nodes[0]!, key: 'strokes', value: [] },
        }
      : {
          type: 'commit',
          mode: 'step',
          edit: {
            type: 'setMultiParams',
            updates: nodes.map((node) => ({ node, key: 'strokes', value: [] })),
          },
        };
  return img.ctx.push([{ step }]);
}

// ===== M25 段 5：インライン文字編集・単一スロット仮更新・フォント適用 =====

function removeDeferredTextPreviews(img: ImageRuntime, gen?: number): void {
  if (img.deferredBatches.length === 0) return;
  img.deferredBatches = img.deferredBatches.filter(
    (b) =>
      !b.steps.some(
        (s) => s.tag?.kind === 'textPreview' && (gen === undefined || s.tag.gen === gen),
      ),
  );
}

function flushTextPreview(img: ImageRuntime): void {
  if (img.textPreviewInFlight) return;
  const slot = img.pendingTextPreview;
  if (!slot || slot.gen !== img.textPreviewGen) {
    img.pendingTextPreview = null;
    return;
  }
  img.pendingTextPreview = null;
  const wasDeferred = isRetouchGateActive(img);
  img.textHasPreviewed = true;
  if (!wasDeferred) {
    img.textPreviewInFlight = true;
  }
  const ok = img.ctx.send([{ step: slot.step, tag: { kind: 'textPreview', gen: slot.gen } }]);
  if (!ok) {
    img.textPreviewInFlight = false;
  } else if (!wasDeferred) {
    img.textQueuedDirect = true;
  }
}

function clearTextPreviewRuntime(img: ImageRuntime, sendCancelIfNeeded: boolean): void {
  const prevGen = img.textPreviewGen;
  img.textPreviewGen++;
  img.pendingTextPreview = null;
  img.textPreviewInFlight = false;
  img.textPreviewFlyingSeq = null;
  removeDeferredTextPreviews(img, prevGen);
  const shouldCancel = sendCancelIfNeeded && img.textQueuedDirect;
  img.textHasPreviewed = false;
  img.textQueuedDirect = false;
  if (shouldCancel) {
    img.ctx.send([{ step: { type: 'cancelPreview' } }]);
  }
}

let textEditSessionToken = 0;

/**
 * レイヤー要約 `textFontHashes` と `libraryFonts` から各スロット（`[主, 補助1..=7]`）の `itemId | null` を解決する。
 * 1 スロットでもライブラリ未一致があっても他スロットを潰さず保持する（M25 段 5）。
 */
export function resolveTextLayerFontSlots(
  layer: EditLayerSummaryDto | null,
  libFonts: readonly LibraryFontDto[] = useFontCatalogStore.getState().libraryFonts,
): (number | null)[] {
  if (!layer?.textFontHashes || layer.textFontHashes.length === 0) return [];
  return layer.textFontHashes.map((hash) => findLibraryFontByHash(libFonts, hash)?.itemId ?? null);
}

/**
 * レイヤー要約 `textFontHashes` から解決済み `[主, 補助...]` itemId 列を返す。
 * 先頭（主書体）が未解決なら空配列、補助の一部に未解決がある場合は解決済みスロットのみ抽出する。
 */
export function resolveTextLayerFontItemIds(
  layer: EditLayerSummaryDto | null,
  libFonts: readonly LibraryFontDto[] = useFontCatalogStore.getState().libraryFonts,
): number[] {
  const slots = resolveTextLayerFontSlots(layer, libFonts);
  const first = slots[0];
  if (first == null) return [];
  const out: number[] = [first];
  for (let i = 1; i < slots.length; i++) {
    const id = slots[i];
    if (id != null) out.push(id);
  }
  return out;
}

/** 現在の文字ツール既定フォント（またはライブラリ先頭対応フォント）の `LibraryFontDto` を返す。 */
function resolveDefaultTextFont(
  libFonts: readonly LibraryFontDto[] = useFontCatalogStore.getState().libraryFonts,
): LibraryFontDto | null {
  const preferred = useToolStore.getState().textFontItemId;
  if (preferred !== null) {
    const found = libFonts.find((f) => f.itemId === preferred && f.supported);
    if (found) return found;
  }
  return libFonts.find((f) => f.supported) ?? null;
}

/**
 * キャンバス座標 `(x, y)` に含まれる最前面の可視文字レイヤーを返す（`T` クリック再編集用）。
 * ロック状態の判定と案内通知は呼び出し側の `startInlineTextEditForLayer` が行う。
 */
export function hitTestTextLayer(x: number, y: number): EditLayerSummaryDto | null {
  const s = useImageStore.getState();
  const layers = s.view?.layers;
  if (!layers) return null;
  for (let i = layers.layers.length - 1; i >= 0; i--) {
    const layer = layers.layers[i];
    if (!layer || layer.kind !== 'text') continue;
    if (!isEffectivelyVisible(layers, layer)) continue;
    const dims = layerBodyDims(layer);
    if (!dims) continue;
    const anc = ancestorIsolatedGroupInfo(layers, layer);
    const bodyOff = layerBodyOffset(layer);
    const left = bodyOff.x + anc.offsetX;
    const top = bodyOff.y + anc.offsetY;
    if (x >= left && x <= left + dims.w && y >= top && y <= top + dims.h) {
      return layer;
    }
  }
  return null;
}

/** `T` ツールでボックス文字をドラッグ作成中の仮矩形を更新する。 */
export function setTextDragBox(box: TextDragBoxState | null): void {
  useImageStore.setState({ textDragBox: box });
}

/** 新規インライン文字編集セッションを開始する（クリック＝`point`、4px 以上ドラッグ＝`box`）。 */
export function startNewInlineTextEdit(
  anchor: EditPointDto,
  layout: 'point' | 'box',
  boxExtent?: number,
): boolean {
  const img = opened();
  const es = useEditorStore.getState();
  if (!img || es.phase !== 'open') return false;
  const s = useImageStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.text.framesUnavailable);
    return false;
  }
  if (s.compare && s.compare.source !== 'wbPick') return false;
  if (s.crop || s.freeTransform || s.perspective || s.whiteBalancePick || s.maskPaintMode) {
    return false;
  }
  if (s.textEdit && !commitTextEdit()) {
    return false;
  }
  const token = ++textEditSessionToken;
  const startOpenId = es.openId;
  void ensureLibraryFonts().then((fonts) => {
    if (token !== textEditSessionToken || useEditorStore.getState().openId !== startOpenId) return;
    const cur = useImageStore.getState().textEdit;
    if (!cur || !cur.isNew || cur.fontItemIds.length > 0) return;
    const preferred = useToolStore.getState().textFontItemId;
    const picked =
      (preferred !== null ? fonts.find((f) => f.itemId === preferred && f.supported) : null) ??
      fonts.find((f) => f.supported) ??
      null;
    if (picked) {
      useToolStore.getState().setTextFont(picked.itemId, 0);
      useImageStore.setState({
        textEdit: {
          ...cur,
          params: { ...cur.params, faceIndex: 0 },
          initialParams: { ...cur.initialParams, faceIndex: 0 },
          fontItemIds: [picked.itemId],
          fontSlots: [picked.itemId],
          initialFontItemIds: [picked.itemId],
          initialFontSlots: [picked.itemId],
        },
      });
    }
  });
  const tools = useToolStore.getState();
  const defaultFont = resolveDefaultTextFont();
  const maxFace = defaultFont ? Math.max(0, defaultFont.faces - 1) : 0;
  const clampedFace = Math.min(maxFace, Math.max(0, tools.textFaceIndex));
  const effectiveExtent =
    layout === 'box'
      ? Math.min(
          TEXT_BOX_EXTENT_MAX,
          Math.max(TEXT_BOX_EXTENT_MIN, Math.round(boxExtent ?? DEFAULT_TEXT_BOX_EXTENT)),
        )
      : null;
  const params: TextRenderParams = {
    text: '',
    faceIndex: clampedFace,
    fallbackFaceIndices: [],
    fontSize: tools.textSize,
    writingMode: tools.textWritingMode,
    layout,
    boxExtent: effectiveExtent,
    align: tools.textAlign,
    lineHeight: tools.textLineHeight,
    letterSpacing: tools.textLetterSpacing,
    underline: tools.textUnderline,
    strikethrough: tools.textStrikethrough,
    variations: [],
    fill: { kind: 'solid', color: [...tools.textColor] },
    stroke:
      tools.textStrokeWidth > 0
        ? {
            color: [...tools.textStrokeColor],
            width: tools.textStrokeWidth,
            join: tools.textStrokeJoin,
          }
        : null,
  };
  const fontIds = defaultFont !== null ? [defaultFont.itemId] : [];
  const ins = insertTargetAboveLayer(s.view?.layers, s.selectedLayerId, s.backgroundSelected);
  useImageStore.setState({
    textDragBox: null,
    textEdit: {
      layerId: null,
      isNew: true,
      anchor: { x: Math.round(anchor.x), y: Math.round(anchor.y) },
      insertTarget: ins.target,
      insertAt: ins.at,
      params,
      fontItemIds: fontIds,
      fontSlots: [...fontIds],
      fontChanged: false,
      initialParams: cloneTextRenderParams(params),
      initialFontItemIds: [...fontIds],
      initialFontSlots: [...fontIds],
      boxDragSnapshot: null,
    },
  });
  return true;
}

/** 既存文字レイヤーのインライン再編集を開始する（`T` クリック・`V` ダブルクリック・レイヤー行ダブルクリック）。 */
export function startInlineTextEditForLayer(layerId: number): boolean {
  const img = opened();
  const es = useEditorStore.getState();
  if (!img || es.phase !== 'open') return false;
  const s = useImageStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.text.framesUnavailable);
    return false;
  }
  const layers = s.view?.layers;
  const layer = findLayer(layers, layerId);
  if (!layer || layer.kind !== 'text' || layer.textNode == null) return false;
  if (layers && isEffectivelyLocked(layers, layer)) {
    notify(t.text.lockedBlocked);
    return false;
  }
  if (s.textEdit?.layerId === layerId) return true;
  if (s.textEdit && !commitTextEdit()) return false;
  if (s.crop) cancelCrop();
  if (s.freeTransform) cancelFreeTransform();
  if (s.perspective) cancelPerspective();
  if (s.maskPaintMode) stopMaskPaintMode();
  if (s.whiteBalancePick) cancelWhiteBalancePick();
  if (s.compare) stopCompare();
  cancelLayerTextPreview();
  sealLayerText();

  const token = ++textEditSessionToken;
  const startOpenId = es.openId;
  const textNode = es.doc.nodes[layer.textNode];
  const params = parseTextRenderParams(textNode?.params);
  const resolvedSlots = resolveTextLayerFontSlots(layer);
  const resolvedFonts = resolveTextLayerFontItemIds(layer);
  void ensureLibraryFonts().then((fonts) => {
    if (token !== textEditSessionToken || useEditorStore.getState().openId !== startOpenId) return;
    const cur = useImageStore.getState().textEdit;
    if (!cur || cur.layerId !== layerId || cur.fontChanged) return;
    const latestLayer = findLayer(useImageStore.getState().view?.layers, layerId);
    const lateSlots = resolveTextLayerFontSlots(latestLayer, fonts);
    const lateIds = resolveTextLayerFontItemIds(latestLayer, fonts);
    const lateResolvedCount = lateSlots.filter((id) => id !== null).length;
    const curResolvedCount = cur.fontSlots.filter((id) => id !== null).length;
    if (lateResolvedCount > curResolvedCount || lateSlots.length > cur.fontSlots.length) {
      useImageStore.setState({
        textEdit: {
          ...cur,
          fontItemIds: lateIds,
          fontSlots: lateSlots,
          initialFontItemIds: [...lateIds],
          initialFontSlots: [...lateSlots],
        },
      });
    }
  });
  const bodyOff = layerBodyOffset(layer);
  const anc = layers ? ancestorIsolatedGroupInfo(layers, layer) : { offsetX: 0, offsetY: 0 };
  const originX = layer.textOrigin?.[0] ?? 0;
  const originY = layer.textOrigin?.[1] ?? 0;
  useImageStore.setState({
    selectedLayerId: layerId,
    selectedLayerIds: [layerId],
    backgroundSelected: false,
    textDragBox: null,
    textEdit: {
      layerId,
      isNew: false,
      anchor: {
        x: bodyOff.x + anc.offsetX - originX,
        y: bodyOff.y + anc.offsetY - originY,
      },
      insertTarget: layer.chain,
      insertAt: layer.indexInChain,
      params,
      fontItemIds: resolvedFonts,
      fontSlots: resolvedSlots,
      fontChanged: false,
      initialParams: cloneTextRenderParams(params),
      initialFontItemIds: [...resolvedFonts],
      initialFontSlots: [...resolvedSlots],
      boxDragSnapshot: null,
    },
  });
  if (useToolStore.getState().tool !== 'text') {
    useToolStore.getState().setTool('text');
  }
  return true;
}

function sameFontSlots(a: readonly (number | null)[], b: readonly (number | null)[]): boolean {
  return a.length === b.length && a.every((v, i) => v === b[i]);
}

function dispatchInlineTextPreview(session: TextEditSession): void {
  const img = opened();
  if (!img || session.layerId === null) return;
  const unchanged =
    !session.fontChanged && sameTextRenderParams(session.params, session.initialParams);
  if (unchanged) {
    clearTextPreviewRuntime(img, true);
    img.ctx.syncPending();
    return;
  }
  const step: EditStepDto = {
    type: 'updateTextLayer',
    layer: session.layerId,
    params: serializeTextRenderParams(session.params),
    fontItemIds: session.fontChanged && session.fontItemIds.length > 0 ? session.fontItemIds : null,
    commitMode: 'preview',
  };
  img.pendingTextPreview = { step, gen: img.textPreviewGen };
  flushTextPreview(img);
}

/** 進行中インライン文字編集の引数・フォントを更新する（既存レイヤーは単一スロット preview 合流）。 */
export function updateInlineTextParams(
  updater: Partial<TextRenderParams> | ((prev: TextRenderParams) => TextRenderParams),
  opts?: { fontItemIds?: number[] },
): void {
  const s = useImageStore.getState();
  const cur = s.textEdit;
  if (!cur) return;
  const nextRaw =
    typeof updater === 'function' ? updater(cur.params) : { ...cur.params, ...updater };
  const nextParams = parseTextRenderParams(nextRaw);
  const nextFonts = opts?.fontItemIds ? [...opts.fontItemIds] : cur.fontItemIds;
  const nextSlots: (number | null)[] = opts?.fontItemIds ? [...opts.fontItemIds] : cur.fontSlots;
  const fontChanged =
    cur.fontChanged ||
    (opts?.fontItemIds !== undefined && !sameFontSlots(nextSlots, cur.initialFontSlots));
  const nextSession: TextEditSession = {
    ...cur,
    params: nextParams,
    fontItemIds: nextFonts,
    fontSlots: nextSlots,
    fontChanged,
  };
  useImageStore.setState({ textEdit: nextSession });
  if (!nextSession.isNew && nextSession.layerId !== null) {
    dispatchInlineTextPreview(nextSession);
  }
}

/** ボックス文字の幅／高さハンドルドラッグ開始（ドラッグ中 Esc ロールバック用スナップショット退避）。 */
export function beginTextBoxDrag(): void {
  const cur = useImageStore.getState().textEdit;
  if (!cur || cur.params.layout !== 'box') return;
  const extent = cur.params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT;
  useImageStore.setState({
    textEdit: { ...cur, boxDragSnapshot: { boxExtent: extent } },
  });
}

/** ボックス文字の幅／高さハンドルドラッグ中のライブ更新。 */
export function previewTextBoxDrag(nextExtent: number): void {
  const cur = useImageStore.getState().textEdit;
  if (!cur || cur.params.layout !== 'box') return;
  const clamped = Math.min(
    TEXT_BOX_EXTENT_MAX,
    Math.max(TEXT_BOX_EXTENT_MIN, Math.round(nextExtent)),
  );
  if (cur.params.boxExtent === clamped) return;
  updateInlineTextParams({ boxExtent: clamped });
}

/**
 * ボックス文字の幅／高さハンドルドラッグ完了（`boxDragSnapshot` を閉じ、ライブ `preview` を維持）。
 * 未確定本文・書式とともに `commitTextEdit()` で 1 手確定し、`Escape` でセッション全体を安全に巻き戻せる契約を守る。
 */
export function commitTextBoxDrag(): void {
  const cur = useImageStore.getState().textEdit;
  if (!cur?.boxDragSnapshot) return;
  useImageStore.setState({
    textEdit: { ...cur, boxDragSnapshot: null },
  });
}

/** ボックス文字の幅／高さハンドルドラッグをキャンセルしドラッグ開始前の幅へ巻き戻す（Esc / pointercancel / blur）。 */
export function cancelTextBoxDrag(): boolean {
  const cur = useImageStore.getState().textEdit;
  if (!cur?.boxDragSnapshot) return false;
  const prevExtent = cur.boxDragSnapshot.boxExtent;
  const restored: TextEditSession = {
    ...cur,
    params: { ...cur.params, boxExtent: prevExtent },
    boxDragSnapshot: null,
  };
  useImageStore.setState({ textEdit: restored });
  if (!restored.isNew && restored.layerId !== null) {
    dispatchInlineTextPreview(restored);
  }
  return true;
}

/** インライン文字編集を確定する（新規空文字はゴミレイヤーを作らず破棄、新規非空は 1 手 `addTextLayer`、既存は変更時のみ 1 手 `updateTextLayer(step)`）。 */
export function commitTextEdit(): boolean {
  const s = useImageStore.getState();
  const cur = s.textEdit;
  if (!cur) return false;
  const img = live();

  if (cur.isNew) {
    // 新規作成で 1 文字も入力していない（空白のみ含む）場合は空のゴミレイヤーを残さず破棄
    if (cur.params.text.trim().length === 0) {
      textEditSessionToken++;
      useImageStore.setState({ textEdit: null, textDragBox: null });
      return true;
    }
    const defaultFont = resolveDefaultTextFont();
    const primaryFontId = cur.fontItemIds[0] ?? defaultFont?.itemId ?? null;
    if (primaryFontId === null) {
      notify(t.text.fontRequired);
      return false;
    }
    if (!img || !img.ctx.session()) {
      textEditSessionToken++;
      useImageStore.setState({ textEdit: null, textDragBox: null });
      return true;
    }
    const fallbackIds = cur.fontItemIds.slice(1);
    const groupOff = insertTargetGroupOffset(
      useImageStore.getState().view?.layers,
      cur.insertTarget,
    );
    const step: EditStepDto = {
      type: 'addTextLayer',
      fontItemId: primaryFontId,
      fallbackFontItemIds: fallbackIds,
      params: serializeTextRenderParams(cur.params),
      anchor: {
        x: Math.round(cur.anchor.x) - groupOff.x,
        y: Math.round(cur.anchor.y) - groupOff.y,
      },
      target: cur.insertTarget,
      at: cur.insertAt,
      name: null,
    };
    textEditSessionToken++;
    useImageStore.setState({ textEdit: null, textDragBox: null });
    img.openFloatingOnCreated = 'text';
    img.ctx.push([{ step }], { selectCreated: true });
    return true;
  }

  // 既存文字レイヤーの再編集
  const unchanged = !cur.fontChanged && sameTextRenderParams(cur.params, cur.initialParams);
  textEditSessionToken++;
  useImageStore.setState({ textEdit: null, textDragBox: null });
  if (!img || !img.ctx.session() || cur.layerId === null) return true;
  if (unchanged) {
    clearTextPreviewRuntime(img, true);
    img.ctx.syncPending();
    return true;
  }
  clearTextPreviewRuntime(img, false);
  const step: EditStepDto = {
    type: 'updateTextLayer',
    layer: cur.layerId,
    params: serializeTextRenderParams(cur.params),
    fontItemIds: cur.fontChanged && cur.fontItemIds.length > 0 ? cur.fontItemIds : null,
    commitMode: 'step',
  };
  img.ctx.push([{ step }], { selectCreated: true });
  return true;
}

/** インライン文字編集を中止・ロールバックする（新規は 0 IPC 破棄、既存は `cancelPreview` で元へ戻す）。 */
export function cancelTextEdit(): boolean {
  const cur = useImageStore.getState().textEdit;
  const img = live();
  if (!cur) {
    if (img && (img.textHasPreviewed || img.pendingTextPreview !== null)) {
      clearTextPreviewRuntime(img, true);
      img.ctx.syncPending();
      return true;
    }
    return false;
  }
  textEditSessionToken++;
  useImageStore.setState({ textEdit: null, textDragBox: null });
  if (img && !cur.isNew) {
    clearTextPreviewRuntime(img, true);
    img.ctx.syncPending();
  }
  return true;
}

/** L4「文字」タブのスライダードラッグ中など、インライン編集中でなくても単一スロット仮更新を送る。 */
export function previewLayerText(
  layerId: number,
  params: TextRenderParams,
  fontItemIds: number[] | null = null,
): void {
  const cur = useImageStore.getState().textEdit;
  if (cur && cur.layerId === layerId) {
    updateInlineTextParams(params, fontItemIds ? { fontItemIds } : undefined);
    return;
  }
  const img = opened();
  if (!img) return;
  const step: EditStepDto = {
    type: 'updateTextLayer',
    layer: layerId,
    params: serializeTextRenderParams(params),
    fontItemIds,
    commitMode: 'preview',
  };
  img.pendingTextPreview = { step, gen: img.textPreviewGen };
  flushTextPreview(img);
}

/**
 * L4「文字」タブまたは下部カプセルから既存文字レイヤーへ `merge` / `step` 確定更新を送る。
 * 送出した手チケット（`acked` 照合用）を返す（インライン編集中や未送出時は `null`）。
 */
export function commitLayerText(
  layerId: number,
  params: TextRenderParams,
  fontItemIds: number[] | null = null,
  commitMode: 'merge' | 'step' = 'step',
): number | null {
  const cur = useImageStore.getState().textEdit;
  if (cur && cur.layerId === layerId) {
    updateInlineTextParams(params, fontItemIds ? { fontItemIds } : undefined);
    return null;
  }
  const img = opened();
  if (!img) return null;
  clearTextPreviewRuntime(img, false);
  const ok = img.ctx.push(
    [
      {
        step: {
          type: 'updateTextLayer',
          layer: layerId,
          params: serializeTextRenderParams(params),
          fontItemIds,
          commitMode,
        },
      },
    ],
    { selectCreated: true },
  );
  img.textMergePending = ok && commitMode === 'merge';
  return ok ? img.ctx.pushedCount() : null;
}

/** L4「文字」タブの未確定仮更新を中止する。 */
export function cancelLayerTextPreview(): boolean {
  const img = live();
  if (!img) return false;
  if (!img.textHasPreviewed && img.pendingTextPreview === null) return false;
  clearTextPreviewRuntime(img, true);
  img.ctx.syncPending();
  return true;
}

/** L4「文字」タブの未封印 `merge` まとめを閉じる。 */
export function sealLayerText(): void {
  const img = opened();
  if (!img || !img.textMergePending) return;
  img.textMergePending = false;
  img.ctx.send([{ step: { type: 'seal' } }]);
}

/** 補助フォント列から主書体と `(itemId, faceIndex)` 組が完全一致するもののみ除外し、解決済み補助を残す。 */
function filterFallbacksForPrimary(
  fallbackSlots: readonly (number | null)[],
  fallbackFaceIndices: readonly number[],
  primaryItemId: number,
  primaryFaceIndex: number,
): { ids: number[]; faces: number[] } {
  const ids: number[] = [];
  const faces: number[] = [];
  for (let i = 0; i < fallbackSlots.length; i++) {
    const fid = fallbackSlots[i];
    if (fid == null) continue;
    const fface = fallbackFaceIndices[i] ?? 0;
    if (fid === primaryItemId && fface === primaryFaceIndex) continue;
    ids.push(fid);
    faces.push(fface);
  }
  return { ids, faces };
}

/**
 * フォントピッカーで書体を選んだときの共通適用：
 * 1. 文字ツールの既定フォント（`toolStore`）を更新
 * 2. インライン文字編集中ならセッションへ即反映（同一 `.ttc` の別 `faceIndex` 補助も維持）
 * 3. 非編集中で選択中レイヤーが非ロックの文字レイヤーなら `updateTextLayer(step)` で即適用（補助フォント維持）
 */
export function applyFontSelection(
  itemId: number,
  faceIndex = 0,
  targetLayerId?: number | null,
): void {
  useToolStore.getState().setTextFont(itemId, faceIndex);
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const cur = s.textEdit;
  if (cur && (targetLayerId === undefined || cur.layerId === targetLayerId)) {
    const kept = filterFallbacksForPrimary(
      cur.fontSlots.slice(1),
      cur.params.fallbackFaceIndices,
      itemId,
      faceIndex,
    );
    updateInlineTextParams(
      { faceIndex, fallbackFaceIndices: kept.faces },
      { fontItemIds: [itemId, ...kept.ids] },
    );
    return;
  }
  const lid = targetLayerId !== undefined ? targetLayerId : s.selectedLayerId;
  const applyToLayer = (libFonts: readonly LibraryFontDto[]) => {
    const imgNow = useImageStore.getState();
    const esNow = useEditorStore.getState();
    const layers = imgNow.view?.layers;
    const layer = findLayer(layers, lid);
    if (!layer || layer.kind !== 'text' || layer.textNode == null) return;
    if (layers && isEffectivelyLocked(layers, layer)) {
      notify(t.text.lockedBlocked);
      return;
    }
    const existing = parseTextRenderParams(esNow.doc.nodes[layer.textNode]?.params);
    const slots = resolveTextLayerFontSlots(layer, libFonts);
    const kept = filterFallbacksForPrimary(
      slots.slice(1),
      existing.fallbackFaceIndices,
      itemId,
      faceIndex,
    );
    commitLayerText(
      layer.id,
      { ...existing, faceIndex, fallbackFaceIndices: kept.faces },
      [itemId, ...kept.ids],
      'step',
    );
  };
  const layerNow = findLayer(s.view?.layers, lid);
  if (
    !useFontCatalogStore.getState().libraryLoaded &&
    (layerNow?.textFontHashes?.length ?? 0) > 1
  ) {
    const startOpenId = es.openId;
    void ensureLibraryFonts().then((fonts) => {
      if (useEditorStore.getState().openId !== startOpenId) return;
      applyToLayer(fonts);
    });
    return;
  }
  applyToLayer(useFontCatalogStore.getState().libraryFonts);
}

// ===== M25 段 6：図形 7 種・ベクターペン（3 次ベジェパス）・レイヤー効果単一スロット仮更新 =====

function removeDeferredShapePreviews(img: ImageRuntime, gen?: number): void {
  if (img.deferredBatches.length === 0) return;
  img.deferredBatches = img.deferredBatches.filter(
    (b) =>
      !b.steps.some(
        (s) => s.tag?.kind === 'shapePreview' && (gen === undefined || s.tag.gen === gen),
      ),
  );
}

function flushShapePreview(img: ImageRuntime): void {
  if (img.shapePreviewInFlight) return;
  const slot = img.pendingShapePreview;
  if (!slot || slot.gen !== img.shapePreviewGen) {
    img.pendingShapePreview = null;
    return;
  }
  img.pendingShapePreview = null;
  const wasDeferred = isRetouchGateActive(img);
  img.shapeHasPreviewed = true;
  if (!wasDeferred) {
    img.shapePreviewInFlight = true;
  }
  const ok = img.ctx.send([{ step: slot.step, tag: { kind: 'shapePreview', gen: slot.gen } }]);
  if (!ok) {
    img.shapePreviewInFlight = false;
  } else if (!wasDeferred) {
    img.shapeQueuedDirect = true;
  }
}

function clearShapePreviewRuntime(img: ImageRuntime, sendCancelIfNeeded: boolean): void {
  const prevGen = img.shapePreviewGen;
  img.shapePreviewGen++;
  img.pendingShapePreview = null;
  img.shapePreviewInFlight = false;
  img.shapePreviewFlyingSeq = null;
  removeDeferredShapePreviews(img, prevGen);
  const shouldCancel = sendCancelIfNeeded && img.shapeQueuedDirect;
  img.shapeHasPreviewed = false;
  img.shapeQueuedDirect = false;
  if (shouldCancel) {
    img.ctx.send([{ step: { type: 'cancelPreview' } }]);
  }
}

function removeDeferredEffectsPreviews(img: ImageRuntime, gen?: number): void {
  if (img.deferredBatches.length === 0) return;
  img.deferredBatches = img.deferredBatches.filter(
    (b) =>
      !b.steps.some(
        (s) => s.tag?.kind === 'effectsPreview' && (gen === undefined || s.tag.gen === gen),
      ),
  );
}

function flushEffectsPreview(img: ImageRuntime): void {
  if (img.effectsPreviewInFlight) return;
  const slot = img.pendingEffectsPreview;
  if (!slot || slot.gen !== img.effectsPreviewGen) {
    img.pendingEffectsPreview = null;
    return;
  }
  img.pendingEffectsPreview = null;
  const wasDeferred = isRetouchGateActive(img);
  img.effectsHasPreviewed = true;
  if (!wasDeferred) {
    img.effectsPreviewInFlight = true;
  }
  const ok = img.ctx.send([{ step: slot.step, tag: { kind: 'effectsPreview', gen: slot.gen } }]);
  if (!ok) {
    img.effectsPreviewInFlight = false;
  } else if (!wasDeferred) {
    img.effectsQueuedDirect = true;
  }
}

function clearEffectsPreviewRuntime(img: ImageRuntime, sendCancelIfNeeded: boolean): void {
  const prevGen = img.effectsPreviewGen;
  img.effectsPreviewGen++;
  img.pendingEffectsPreview = null;
  img.effectsPreviewInFlight = false;
  img.effectsPreviewFlyingSeq = null;
  removeDeferredEffectsPreviews(img, prevGen);
  const shouldCancel = sendCancelIfNeeded && img.effectsQueuedDirect;
  img.effectsHasPreviewed = false;
  img.effectsQueuedDirect = false;
  if (shouldCancel) {
    img.ctx.send([{ step: { type: 'cancelPreview' } }]);
  }
}

/** `buildDefaultShapeParams` へ渡せる図形ツール既定値の抜粋型。 */
export interface ShapeToolDefaults {
  shapeFillKind: 'none' | 'solid' | 'linearGradient' | 'radialGradient';
  shapeFillColor: readonly [number, number, number, number];
  shapeStrokeWidth: number;
  shapeStrokeColor: readonly [number, number, number, number];
  shapeStrokeAlign: 'center' | 'inside' | 'outside';
  shapeStrokeCap: 'butt' | 'round' | 'square';
  shapeStrokeJoin: 'miter' | 'round' | 'bevel';
  shapeStrokeMiterLimit: number;
  shapeStrokeDash: readonly number[];
  shapeStrokeDashOffset: number;
}

/** 現在の `toolStore`（または明示既定値）から新規 `ShapeRenderParams` を組み立てる。 */
export function buildDefaultShapeParams(
  shape: ShapeKindParam,
  opts?: { forceVisibleStroke?: boolean },
  defaults?: ShapeToolDefaults,
): ShapeRenderParams {
  const tools = defaults ?? useToolStore.getState();
  const baseColor: [number, number, number, number] = [...tools.shapeFillColor];
  let fill: VectorFillParams;
  if (shape.kind === 'line') {
    fill = { kind: 'none' };
  } else if (tools.shapeFillKind === 'none') {
    fill = { kind: 'none' };
  } else if (tools.shapeFillKind === 'linearGradient') {
    fill = {
      kind: 'linearGradient',
      start: [0, 0],
      end: [1, 1],
      stops: defaultVectorGradientStops(baseColor),
    };
  } else if (tools.shapeFillKind === 'radialGradient') {
    fill = {
      kind: 'radialGradient',
      center: [0.5, 0.5],
      edge: [1, 0.5],
      stops: defaultVectorGradientStops(baseColor),
    };
  } else {
    fill = { kind: 'solid', color: baseColor };
  }
  const effectiveStrokeWidth =
    opts?.forceVisibleStroke && tools.shapeStrokeWidth <= 0 ? 2 : tools.shapeStrokeWidth;
  const stroke =
    effectiveStrokeWidth > 0
      ? {
          color: [...tools.shapeStrokeColor] as [number, number, number, number],
          width: effectiveStrokeWidth,
          align: tools.shapeStrokeAlign,
          cap: tools.shapeStrokeCap,
          join: tools.shapeStrokeJoin,
          miterLimit: tools.shapeStrokeMiterLimit,
          dash: [...tools.shapeStrokeDash],
          dashOffset: tools.shapeStrokeDashOffset,
        }
      : null;
  return { shape, fill, stroke };
}

/** 図形 7 種ツールのドラッグ作成プレビュー状態を更新する。 */
export function setShapeCreateDraft(draft: ShapeCreateDraft | null): void {
  useImageStore.setState({ shapeCreateDraft: draft });
}

/** 図形 7 種ツールのドラッグ作成プレビューをキャンセルする。 */
export function cancelShapeCreateDraft(): boolean {
  if (useImageStore.getState().shapeCreateDraft === null) return false;
  useImageStore.setState({ shapeCreateDraft: null });
  return true;
}

/**
 * 挿入先鎖が移動済み `IsolatedGroup`（またはその配下の通過グループ・クリッピング鎖）のとき、
 * Rust `add_shape_layer` のローカル座標系へ変換するためにキャンバス座標から減算すべき累積本体オフセットを返す（M25 段 6 C2）。
 */
function insertTargetGroupOffset(
  layers: EditLayerTreeDto | null | undefined,
  target: EditChainTargetDto,
): EditPointDto {
  if (!layers || target.type === 'root') return { x: 0, y: 0 };
  if (target.type === 'group') {
    const group = findLayer(layers, target.node);
    if (!group) return { x: 0, y: 0 };
    const anc = ancestorIsolatedGroupInfo(layers, group);
    if (group.kind === 'isolatedGroup') {
      const body = layerBodyOffset(group);
      return { x: body.x + anc.offsetX, y: body.y + anc.offsetY };
    }
    return { x: anc.offsetX, y: anc.offsetY };
  }
  const base = findLayer(layers, target.node);
  if (!base) return { x: 0, y: 0 };
  const anc = ancestorIsolatedGroupInfo(layers, base);
  return { x: anc.offsetX, y: anc.offsetY };
}

/** 図形ドラッグ完了時に `Step::AddShapeLayer` を 1 Undo 手で追加し、L4 `図形` タブを自動オープンする。 */
export function addShapeLayerFromDrag(params: ShapeRenderParams, anchor: EditPointDto): boolean {
  const img = opened();
  const es = useEditorStore.getState();
  if (!img || es.phase !== 'open') return false;
  const s = useImageStore.getState();
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.text.vectorFramesUnavailable);
    return false;
  }
  const ins = insertTargetAboveLayer(s.view?.layers, s.selectedLayerId, s.backgroundSelected);
  const groupOff = insertTargetGroupOffset(s.view?.layers, ins.target);
  const step: EditStepDto = {
    type: 'addShapeLayer',
    params: serializeShapeRenderParams(params),
    anchor: {
      x: Math.round(anchor.x) - groupOff.x,
      y: Math.round(anchor.y) - groupOff.y,
    },
    target: ins.target,
    at: ins.at,
    name: null,
  };
  useImageStore.setState({ shapeCreateDraft: null });
  img.openFloatingOnCreated = 'shape';
  return img.ctx.push([{ step }], { selectCreated: true });
}

/** 既存図形レイヤーのキャンバス上ハンドルドラッグ中のローカル仮状態を更新する。 */
export function setShapeHandleDraft(draft: ShapeHandleDraft | null): void {
  useImageStore.setState({ shapeHandleDraft: draft });
}

/** 既存図形レイヤーのキャンバス上ハンドルドラッグをロールバックし `cancelPreview` する。 */
export function cancelShapeHandleDrag(): boolean {
  if (useImageStore.getState().shapeHandleDraft === null) return false;
  useImageStore.setState({ shapeHandleDraft: null });
  cancelLayerShapePreview();
  return true;
}

/** 図形レイヤーの単一スロット仮更新（`UpdateShapeLayer(preview)`）を送出する。 */
export function previewLayerShape(
  layerId: number,
  params: ShapeRenderParams,
  anchorDelta: EditPointDto | null = null,
): void {
  const img = opened();
  if (!img) return;
  const step: EditStepDto = {
    type: 'updateShapeLayer',
    layer: layerId,
    params: serializeShapeRenderParams(params),
    ...(anchorDelta && (anchorDelta.x !== 0 || anchorDelta.y !== 0)
      ? { anchorDelta: { x: Math.round(anchorDelta.x), y: Math.round(anchorDelta.y) } }
      : {}),
    commitMode: 'preview',
  };
  img.pendingShapePreview = { step, gen: img.shapePreviewGen };
  flushShapePreview(img);
}

/** 図形レイヤーの確定／`merge` 更新（`UpdateShapeLayer`）を送出し、投入 ticket を返す。 */
export function commitLayerShape(
  layerId: number,
  params: ShapeRenderParams,
  anchorDelta: EditPointDto | null = null,
  commitMode: 'merge' | 'step' = 'step',
): number | null {
  const img = opened();
  if (!img) return null;
  clearShapePreviewRuntime(img, false);
  const step: EditStepDto = {
    type: 'updateShapeLayer',
    layer: layerId,
    params: serializeShapeRenderParams(params),
    ...(anchorDelta && (anchorDelta.x !== 0 || anchorDelta.y !== 0)
      ? { anchorDelta: { x: Math.round(anchorDelta.x), y: Math.round(anchorDelta.y) } }
      : {}),
    commitMode,
  };
  const ok = img.ctx.push([{ step }]);
  img.shapeMergePending = ok && commitMode === 'merge';
  return ok ? img.ctx.pushedCount() : null;
}

/** 図形レイヤーの未確定仮更新を中止する。 */
export function cancelLayerShapePreview(): boolean {
  const img = live();
  if (!img) return false;
  if (!img.shapeHasPreviewed && img.pendingShapePreview === null) return false;
  clearShapePreviewRuntime(img, true);
  img.ctx.syncPending();
  return true;
}

/** 図形レイヤーの未封印 `merge` まとめを閉じる。 */
export function sealLayerShape(): void {
  const img = opened();
  if (!img || !img.shapeMergePending) return;
  img.shapeMergePending = false;
  img.ctx.send([{ step: { type: 'seal' } }]);
}

/** 選択中または指定の図形レイヤーを 1 Undo 手で 3 次ベジェパスへ変換する（`Step::ConvertShapeToPath`）。 */
export function convertSelectedShapeToPath(targetLayerId?: number): boolean {
  const img = opened();
  const es = useEditorStore.getState();
  if (!img || es.phase !== 'open') return false;
  const s = useImageStore.getState();
  const lid = targetLayerId ?? s.selectedLayerId;
  const layer = findLayer(s.view?.layers, lid);
  if (!layer || layer.kind !== 'shape' || layer.shapeNode == null) return false;
  if (s.view?.layers && isEffectivelyLocked(s.view.layers, layer)) {
    notify(t.vectorShape.lockedBlocked);
    return false;
  }
  const currentParams = parseShapeRenderParams(es.doc.nodes[layer.shapeNode]?.params);
  if (currentParams.shape.kind === 'path') return false;
  if (s.shapeHandleDraft) useImageStore.setState({ shapeHandleDraft: null });
  clearShapePreviewRuntime(img, false);
  sealLayerShape();
  const ok = img.ctx.push([{ step: { type: 'convertShapeToPath', layer: layer.id } }]);
  if (ok) {
    notify(t.vectorShape.convertedToPathNotice);
  }
  return ok;
}

/** ベクターペンの選択中アンカー点を設定する。 */
export function setPenSelection(selection: VectorPenSelection | null): void {
  useImageStore.setState({ penSelection: selection });
}

/** ベクターペンの新規パス作成（または既存パスへの新規サブパス追加）ドラフトを開始する。 */
export function startPenCreateDraft(draft: VectorPenCreateDraft): void {
  useImageStore.setState({
    penCreateDraft: draft,
    penSelection:
      draft.selectedNode !== null
        ? {
            layerId: draft.targetLayerId,
            subpathIndex: draft.activeSubpath,
            nodeIndex: draft.selectedNode,
          }
        : null,
  });
}

/** ベクターペン作成ドラフトを更新する。 */
export function updatePenCreateDraft(
  updater: (prev: VectorPenCreateDraft) => VectorPenCreateDraft | null,
): void {
  const cur = useImageStore.getState().penCreateDraft;
  if (!cur) return;
  const next = updater(cur);
  useImageStore.setState({
    penCreateDraft: next,
    penSelection:
      next && next.selectedNode !== null
        ? {
            layerId: next.targetLayerId,
            subpathIndex: next.activeSubpath,
            nodeIndex: next.selectedNode,
          }
        : null,
  });
}

/** ベクターペン作成ドラフトを確定する（2 点未満の未成立時はゴミを残さずクリーン破棄）。 */
export function commitPenCreateDraft(): boolean {
  const s = useImageStore.getState();
  const draft = s.penCreateDraft;
  if (!draft) return false;
  const img = opened();
  const es = useEditorStore.getState();
  useImageStore.setState({ penCreateDraft: null, penSelection: null });
  if (!img || es.phase !== 'open' || draft.params.shape.kind !== 'path') return true;

  if (draft.targetLayerId === null) {
    const nonEmpty = draft.params.shape.path.subpaths.filter((sp) => sp.nodes.length >= 2);
    if (nonEmpty.length === 0) return true;
    const finalParams: ShapeRenderParams = {
      ...cloneShapeRenderParams(draft.params),
      shape: {
        kind: 'path',
        path: { fillRule: draft.params.shape.path.fillRule, subpaths: nonEmpty },
      },
    };
    const groupOff = insertTargetGroupOffset(s.view?.layers, draft.insertTarget);
    const step: EditStepDto = {
      type: 'addShapeLayer',
      params: serializeShapeRenderParams(finalParams),
      anchor: {
        x: Math.round(draft.anchor.x) - groupOff.x,
        y: Math.round(draft.anchor.y) - groupOff.y,
      },
      target: draft.insertTarget,
      at: draft.insertAt,
      name: null,
    };
    img.openFloatingOnCreated = 'shape';
    return img.ctx.push([{ step }], { selectCreated: true });
  }

  // 既存 path レイヤーへ新規サブパスを追加
  const layer = findLayer(s.view?.layers, draft.targetLayerId);
  if (!layer || layer.kind !== 'shape' || layer.shapeNode == null) return true;
  if (s.view?.layers && isEffectivelyLocked(s.view.layers, layer)) return true;
  const addedSp = draft.params.shape.path.subpaths[draft.activeSubpath];
  if (!addedSp || addedSp.nodes.length < 2) return true;
  const existing = parseShapeRenderParams(es.doc.nodes[layer.shapeNode]?.params);
  if (existing.shape.kind !== 'path') return true;
  const nextParams: ShapeRenderParams = {
    ...cloneShapeRenderParams(draft.params),
    shape: {
      kind: 'path',
      path: {
        fillRule: draft.params.shape.path.fillRule,
        subpaths: [...existing.shape.path.subpaths, addedSp],
      },
    },
  };
  return commitLayerShape(layer.id, nextParams, null, 'step') !== null;
}

/** ベクターペン作成ドラフトを 0 IPC で破棄する。 */
export function cancelPenCreateDraft(): boolean {
  if (useImageStore.getState().penCreateDraft === null) return false;
  useImageStore.setState({ penCreateDraft: null, penSelection: null });
  return true;
}

/** 既存 `path` レイヤーのアンカー／接線ハンドルドラッグ中の仮状態を更新する。 */
export function setPenHandleDraft(draft: VectorPenHandleDraft | null): void {
  useImageStore.setState({ penHandleDraft: draft });
}

/** 既存 `path` レイヤーのアンカー／接線ハンドルドラッグを中止し `cancelPreview` する。 */
export function cancelPenHandleDrag(): boolean {
  if (useImageStore.getState().penHandleDraft === null) return false;
  useImageStore.setState({ penHandleDraft: null });
  cancelLayerShapePreview();
  return true;
}

/** 既存 `path` レイヤーへ新しいサブパスを描き始める。 */
export function startPenNewSubpathOnLayer(layerId: number): boolean {
  const s = useImageStore.getState();
  if (s.penCreateDraft?.targetLayerId === layerId) {
    if (useToolStore.getState().tool !== 'vectorPen') {
      useToolStore.getState().setTool('vectorPen');
    }
    return true;
  }
  if (s.penCreateDraft !== null) {
    commitPenCreateDraft();
  }
  const sNow = useImageStore.getState();
  const es = useEditorStore.getState();
  const layers = sNow.view?.layers;
  const layer = findLayer(layers, layerId);
  if (!layer || layer.kind !== 'shape' || layer.shapeNode == null) return false;
  if (hasVectorCanvasTransform(layers, layer)) return false;
  if (layers && isEffectivelyLocked(layers, layer)) {
    notify(t.vectorShape.lockedBlocked);
    return false;
  }
  const existing = parseShapeRenderParams(es.doc.nodes[layer.shapeNode]?.params);
  if (existing.shape.kind !== 'path') return false;
  const anchor = shapeCanvasAnchor(layers, layer);
  const nextSubpaths = [...existing.shape.path.subpaths, { closed: false, nodes: [] }];
  const draftParams: ShapeRenderParams = {
    ...cloneShapeRenderParams(existing),
    shape: {
      kind: 'path',
      path: { fillRule: existing.shape.path.fillRule, subpaths: nextSubpaths },
    },
  };
  if (useToolStore.getState().tool !== 'vectorPen') {
    selectTool('vectorPen');
  }
  startPenCreateDraft({
    targetLayerId: layer.id,
    anchor,
    insertTarget: layer.chain,
    insertAt: layer.indexInChain,
    params: draftParams,
    activeSubpath: nextSubpaths.length - 1,
    selectedNode: null,
  });
  return true;
}

/**
 * ベクターペン（`P`）で選択中のアンカー点を削除する（`⌫` キーおよび詳細ポップオーバー共用）。
 * 対象がある間は常に `true` を返し、レイヤー削除へ誤爆させない。
 */
export function deleteSelectedPenAnchor(): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.penHandleDraft !== null) {
    cancelPenHandleDrag();
    return true;
  }
  const draft = s.penCreateDraft;
  if (draft && draft.params.shape.kind === 'path') {
    const sp = draft.params.shape.path.subpaths[draft.activeSubpath];
    if (!sp || sp.nodes.length === 0) {
      cancelPenCreateDraft();
      return true;
    }
    const idx =
      draft.selectedNode !== null && draft.selectedNode >= 0 && draft.selectedNode < sp.nodes.length
        ? draft.selectedNode
        : sp.nodes.length - 1;
    const nextNodes = sp.nodes.filter((_, i) => i !== idx);
    if (nextNodes.length === 0) {
      cancelPenCreateDraft();
      return true;
    }
    const nextSubpaths = draft.params.shape.path.subpaths.map((sub, si) =>
      si === draft.activeSubpath ? { ...sub, nodes: nextNodes } : sub,
    );
    const nextSel = Math.min(idx, nextNodes.length - 1);
    startPenCreateDraft({
      ...draft,
      params: {
        ...draft.params,
        shape: {
          kind: 'path',
          path: { ...draft.params.shape.path, subpaths: nextSubpaths },
        },
      },
      selectedNode: nextSel,
    });
    return true;
  }

  const sel = s.penSelection;
  if (!sel || sel.layerId === null) return false;
  const layers = s.view?.layers;
  const layer = findLayer(layers, sel.layerId);
  if (
    !layer ||
    layer.id !== s.selectedLayerId ||
    layer.kind !== 'shape' ||
    layer.shapeNode == null ||
    hasVectorCanvasTransform(layers, layer)
  ) {
    return false;
  }
  if (layers && isEffectivelyLocked(layers, layer)) {
    notify(t.vectorShape.lockedBlocked);
    return true;
  }
  const existing = parseShapeRenderParams(es.doc.nodes[layer.shapeNode]?.params);
  if (existing.shape.kind !== 'path') {
    useImageStore.setState({ penSelection: null });
    return false;
  }
  const curPath = existing.shape.path;
  const sp = curPath.subpaths[sel.subpathIndex];
  if (!sp || sel.nodeIndex < 0 || sel.nodeIndex >= sp.nodes.length) {
    useImageStore.setState({ penSelection: null });
    return true;
  }

  // 1 点孤立サブパスを作らないよう nodes.length >= 2 のサブパスのみ残す（M25 段 6 M1）
  const nextSubpaths = curPath.subpaths
    .map((sub, si) =>
      si === sel.subpathIndex
        ? { ...sub, nodes: sub.nodes.filter((_, ni) => ni !== sel.nodeIndex) }
        : sub,
    )
    .filter((sub) => sub.nodes.length >= 2);
  if (nextSubpaths.length === 0) {
    notify(t.vectorShape.deleteAnchorMinNotice);
    return true;
  }
  const nextPath: VectorPathParam = { fillRule: curPath.fillRule, subpaths: nextSubpaths };

  const nextSubIdx = Math.min(sel.subpathIndex, nextSubpaths.length - 1);
  const nextSp = nextSubpaths[nextSubIdx];
  const nextNodeIdx = nextSp ? Math.min(sel.nodeIndex, nextSp.nodes.length - 1) : 0;
  useImageStore.setState({
    penSelection: nextSp
      ? { layerId: layer.id, subpathIndex: nextSubIdx, nodeIndex: nextNodeIdx }
      : null,
  });
  const nextParams: ShapeRenderParams = {
    ...cloneShapeRenderParams(existing),
    shape: { kind: 'path', path: nextPath },
  };
  commitLayerShape(layer.id, nextParams, null, 'step');
  return true;
}

/** アクティブなベクターパスの開閉状態（`closed`）を切り替える（新規ドラフトまたは選択中既存 `path` レイヤー）。 */
export function togglePenSubpathClosed(): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  const draft = s.penCreateDraft;
  if (draft && draft.params.shape.kind === 'path') {
    const sp = draft.params.shape.path.subpaths[draft.activeSubpath];
    if (!sp || sp.nodes.length < 2) return false;
    const nextClosed = !sp.closed;
    const nextSubpaths = draft.params.shape.path.subpaths.map((sub, si) =>
      si === draft.activeSubpath ? { ...sub, closed: nextClosed } : sub,
    );
    startPenCreateDraft({
      ...draft,
      params: {
        ...draft.params,
        shape: {
          kind: 'path',
          path: { ...draft.params.shape.path, subpaths: nextSubpaths },
        },
      },
    });
    if (nextClosed) {
      return commitPenCreateDraft();
    }
    return true;
  }

  const layers = s.view?.layers;
  const layer = findLayer(layers, s.selectedLayerId);
  if (!layer || layer.kind !== 'shape' || layer.shapeNode == null) return false;
  if (layers && isEffectivelyLocked(layers, layer)) {
    notify(t.vectorShape.lockedBlocked);
    return false;
  }
  const existing = parseShapeRenderParams(es.doc.nodes[layer.shapeNode]?.params);
  if (existing.shape.kind !== 'path' || existing.shape.path.subpaths.length === 0) return false;
  const subIdx =
    s.penSelection &&
    s.penSelection.layerId === layer.id &&
    s.penSelection.subpathIndex < existing.shape.path.subpaths.length
      ? s.penSelection.subpathIndex
      : 0;
  const sp = existing.shape.path.subpaths[subIdx];
  if (!sp || sp.nodes.length < 2) return false;
  const nextSubpaths = existing.shape.path.subpaths.map((sub, si) =>
    si === subIdx ? { ...sub, closed: !sub.closed } : sub,
  );
  const nextParams: ShapeRenderParams = {
    ...cloneShapeRenderParams(existing),
    shape: {
      kind: 'path',
      path: { ...existing.shape.path, subpaths: nextSubpaths },
    },
  };
  return commitLayerShape(layer.id, nextParams, null, 'step') !== null;
}

/** レイヤー効果の単一スロット仮更新（`SetLayerEffects(preview)`）を送出する。 */
export function previewLayerEffects(layerId: number, params: LayerEffectsParams): void {
  const img = opened();
  if (!img) return;
  const step: EditStepDto = {
    type: 'setLayerEffects',
    layer: layerId,
    params: serializeLayerEffectsParams(params),
    commitMode: 'preview',
  };
  img.pendingEffectsPreview = { step, gen: img.effectsPreviewGen };
  flushEffectsPreview(img);
}

/** レイヤー効果の確定／`merge` 更新（`SetLayerEffects`）を送出し、投入 ticket を返す。 */
export function commitLayerEffects(
  layerId: number,
  params: LayerEffectsParams,
  commitMode: 'merge' | 'step' = 'step',
): number | null {
  const img = opened();
  if (!img) return null;
  clearEffectsPreviewRuntime(img, false);
  const step: EditStepDto = {
    type: 'setLayerEffects',
    layer: layerId,
    params: serializeLayerEffectsParams(params),
    commitMode,
  };
  const ok = img.ctx.push([{ step }]);
  img.effectsMergePending = ok && commitMode === 'merge';
  return ok ? img.ctx.pushedCount() : null;
}

/** レイヤー効果の未確定仮更新を中止する。 */
export function cancelLayerEffectsPreview(): boolean {
  const img = live();
  if (!img) return false;
  if (!img.effectsHasPreviewed && img.pendingEffectsPreview === null) return false;
  clearEffectsPreviewRuntime(img, true);
  img.ctx.syncPending();
  return true;
}

/** レイヤー効果の未封印 `merge` まとめを閉じる。 */
export function sealLayerEffects(): void {
  const img = opened();
  if (!img || !img.effectsMergePending) return;
  img.effectsMergePending = false;
  img.ctx.send([{ step: { type: 'seal' } }]);
}

/** 選択レイヤーの `layer.effects` ノードを 1 手 Undo で撤去する（`Step::RemoveLayerEffects`）。 */
export function removeLayerEffectsFromLayer(layerId: number): boolean {
  const img = opened();
  const es = useEditorStore.getState();
  if (!img || es.phase !== 'open') return false;
  const s = useImageStore.getState();
  const layer = findLayer(s.view?.layers, layerId);
  if (!layer || layer.effectsNode == null) return false;
  if (s.view?.layers && isEffectivelyLocked(s.view.layers, layer)) {
    notify(t.effects.lockedBlocked);
    return false;
  }
  clearEffectsPreviewRuntime(img, false);
  sealLayerEffects();
  return img.ctx.push([{ step: { type: 'removeLayerEffects', layer: layer.id } }]);
}

/** レイヤーパネル下部 `.addBar` の `［fx］` ボタン押下時のハンドラ（対象外種別は案内トースト表示）。 */
export function openLayerEffectsForSelected(): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) return;
  const layer = findLayer(s.view?.layers, s.selectedLayerId);
  if (!layer || layer.kind === 'adjustment' || layer.kind === 'passThroughGroup') {
    notify(t.text.effectsUnsupportedNotice);
    return;
  }
  if (s.floatingEditor?.layerId === layer.id && s.floatingEditor.tab === 'effects') {
    closeFloatingEditor();
    return;
  }
  openFloatingEditor(layer.id, 'effects');
}

// ===== M26 機械学習：被写体・人物選択、非破壊「背景を削除」、マスク作り直し（段 4） =====

let stageToastSeq = 0;
const STAGE_TOAST_MS = 4500;

/** キャンバス上の案内トーストを表示する（未検出・エラー等。L4・カプセル非重畳）。 */
export function showStageToast(message: string, tone: 'info' | 'warn' = 'info'): void {
  const img = live();
  if (img?.stageToastTimer) {
    clearTimeout(img.stageToastTimer);
    img.stageToastTimer = null;
  }
  const id = ++stageToastSeq;
  useImageStore.setState({ stageToast: { id, message, tone } });
  if (img) {
    img.stageToastTimer = setTimeout(() => {
      img.stageToastTimer = null;
      if (useImageStore.getState().stageToast?.id === id) {
        useImageStore.setState({ stageToast: null });
      }
    }, STAGE_TOAST_MS);
  }
}

/** キャンバス上の案内トーストを閉じる。 */
export function dismissStageToast(): void {
  const img = live();
  if (img?.stageToastTimer) {
    clearTimeout(img.stageToastTimer);
    img.stageToastTimer = null;
  }
  if (useImageStore.getState().stageToast !== null) {
    useImageStore.setState({ stageToast: null });
  }
}

/** ルート入力がすでに透明 `image.blank` へ昇格済み（または PSD 透明土台）か。 */
export function isBlankRootDocument(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
): boolean {
  const root = layers?.rootInput;
  if (!root || root.from !== 'node') return false;
  return doc.nodes[root.id]?.op === 'image.blank';
}

/** ML マスク生成元の利用者向け日本語ラベル（該当外なら null）。 */
export function mlMaskOriginLabel(generator: string | null | undefined): string | null {
  if (generator === 'vision.foreground/1') return t.ml.originForeground;
  if (generator === 'vision.person/1') return t.ml.originPerson;
  return null;
}

/** 非破壊「背景を削除」の実行対象と無効理由を Rust `ml_remove_background` と 1:1 で判定する。 */
export function resolveRemoveBackgroundTarget(args: {
  open: boolean;
  mlBusy: boolean;
  compareHold: boolean;
  multiFrame: boolean;
  layers: EditLayerTreeDto | null | undefined;
  doc: EditorDoc;
  selectedLayer: EditLayerSummaryDto | null;
}): RemoveBackgroundDecision {
  const r = t.ml.disabledReasons;
  if (!args.open) return { ok: false, reason: r.notOpen };
  if (args.mlBusy) return { ok: false, reason: r.busy };
  if (args.compareHold) return { ok: false, reason: r.compare };
  if (args.multiFrame) return { ok: false, reason: r.multiFrame };
  const layer = args.selectedLayer;
  if (!layer) {
    if (isBlankRootDocument(args.layers, args.doc)) {
      return { ok: false, reason: r.blankRoot };
    }
    return { ok: true, target: { type: 'background' }, applied: false };
  }
  if (args.layers && isEffectivelyLocked(args.layers, layer)) {
    return { ok: false, reason: r.locked };
  }
  if (layer.locked) return { ok: false, reason: r.locked };
  if (args.doc.nodes[layer.id]?.meta?.role === 'selectionTransform') {
    return { ok: false, reason: r.selectionTransform };
  }
  if (layer.kind === 'adjustment') return { ok: false, reason: r.adjustment };
  if (layer.kind === 'passThroughGroup') return { ok: false, reason: r.passThroughGroup };
  if (layer.kind === 'text') return { ok: false, reason: r.text };
  if (layer.kind === 'shape') return { ok: false, reason: r.shape };
  const applied = Boolean(layer.hasMask && layer.mlMaskGenerator === 'vision.foreground/1');
  return { ok: true, target: { type: 'layer', node: layer.id }, applied };
}

/** 現在のエディタ状態から非破壊「背景を削除」の対象可否を解決する。 */
export function resolveCurrentRemoveBackgroundTarget(): RemoveBackgroundDecision {
  const es = useEditorStore.getState();
  const s = useImageStore.getState();
  const layers = s.view?.layers;
  const selectedLayer = findLayer(layers, s.selectedLayerId);
  return resolveRemoveBackgroundTarget({
    open: es.phase === 'open',
    mlBusy: s.mlBusy !== null || es.mlBusy,
    compareHold: s.compare !== null && s.compare.source !== 'wbPick',
    multiFrame: isMultiFrameImage(s.view, es.source),
    layers,
    doc: es.doc,
    selectedLayer,
  });
}

/** ML 推論開始前の未確定ドラフト確定・仮プレビュー掃除（失敗・競合時は false）。 */
function prepareForMlOperation(img: ImageRuntime): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return false;
  if (s.compare !== null && s.compare.source !== 'wbPick') return false;
  if (img.finishingRetouch !== null) return false;
  if (s.textEdit !== null && !commitTextEdit()) return false;
  if (s.penCreateDraft !== null) commitPenCreateDraft();
  if (s.crop) cancelCrop();
  if (s.freeTransform) cancelFreeTransform();
  if (s.perspective) cancelPerspective();
  if (s.whiteBalancePick) cancelWhiteBalancePick();
  if (s.maskPaintMode) stopMaskPaintMode();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (s.textDragBox) useImageStore.setState({ textDragBox: null });
  if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
  if (s.shapeHandleDraft) cancelShapeHandleDrag();
  if (s.penHandleDraft) cancelPenHandleDrag();
  strokeCancel();
  cancelGradientDrag();
  cancelRetouchStream();
  cancelLiquifyStream();
  cancelLayerTransformDrag();
  sealLayerTransform();
  cancelLayerBlend();
  sealLayerBlend();
  cancelLayerTextPreview();
  sealLayerText();
  cancelLayerShapePreview();
  sealLayerShape();
  cancelLayerEffectsPreview();
  sealLayerEffects();
  if (s.selection?.provisional || s.colorRangeLive) {
    if (s.colorRangeLive) useImageStore.setState({ colorRangeLive: false });
    void cancelSelectionRefine();
  }
  dismissStageToast();
  return true;
}

function beginMl(img: ImageRuntime, kind: MlBusyKind, session: string): number {
  const seq = ++img.mlSeq;
  img.activeMlSession = session;
  useImageStore.setState({ mlBusy: { kind, seq, session, canceling: false } });
  img.ctx.setMlBusy(true);
  return seq;
}

function endMl(img: ImageRuntime, seq: number): void {
  if (img.mlSeq !== seq) return;
  img.activeMlSession = null;
  if (useImageStore.getState().mlBusy?.seq === seq) {
    useImageStore.setState({ mlBusy: null });
  }
  img.ctx.setMlBusy(false);
}

/** 機械学習で被写体または人物を選択範囲として生成する（`edit_ml_select`）。 */
export async function runMlSelect(
  generator: EditMlGeneratorDto,
  combineOverride?: EditSelectionCombineDto,
): Promise<EditSelectionDto | null> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return null;
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return null;
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.selection.framesUnavailable);
    return null;
  }
  if (!prepareForMlOperation(img)) return null;
  const combine = combineOverride ?? useToolStore.getState().selectionCombine;
  const kind: MlBusyKind = generator === 'vision.person/1' ? 'selectPerson' : 'selectForeground';
  const seq = beginMl(img, kind, session);
  try {
    await whenEditorSettled();
    if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return null;
    return await enqueueSerial(
      img,
      async () => {
        if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return null;
        const vp = img.controller.viewport();
        const res = await mlSelectEdit(session, generator, combine, vp);
        if (live() !== img || img.mlSeq !== seq) return null;
        if (res.type === 'applied') {
          img.lastSelectionScale = vp.scale;
          useImageStore.setState({ selection: res.selection, colorRangeLive: false });
          return res.selection;
        }
        if (res.type === 'empty') {
          const fallback = generator === 'vision.person/1' ? t.ml.emptyPerson : t.ml.emptySubject;
          showStageToast(res.message || fallback, 'info');
          return null;
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return null;
        }
        showStageToast(res.problem.message, 'warn');
        return null;
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      showStageToast(t.ml.failed(isIpcError(error) ? error.message : String(error)), 'warn');
    }
    return null;
  } finally {
    endMl(img, seq);
  }
}

/** 機械学習で背景を非破壊マスクとして 1 手で削除する（`edit_ml_remove_background`）。 */
export async function runMlRemoveBackground(
  explicitTarget?: EditMlRemoveBgTargetDto,
): Promise<boolean> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return false;
  const es = useEditorStore.getState();
  const s = useImageStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return false;
  const layers = s.view?.layers;
  if (explicitTarget?.type === 'layer' && findLayer(layers, explicitTarget.node) === null) {
    return false;
  }
  const decision = explicitTarget
    ? resolveRemoveBackgroundTarget({
        open: es.phase === 'open',
        mlBusy: s.mlBusy !== null || es.mlBusy,
        compareHold: s.compare !== null && s.compare.source !== 'wbPick',
        multiFrame: isMultiFrameImage(s.view, es.source),
        layers,
        doc: es.doc,
        selectedLayer:
          explicitTarget.type === 'layer' ? findLayer(layers, explicitTarget.node) : null,
      })
    : resolveCurrentRemoveBackgroundTarget();
  if (!decision.ok) {
    showStageToast(decision.reason, 'warn');
    return false;
  }
  const target = decision.target;
  if (!prepareForMlOperation(img)) return false;
  const seq = beginMl(img, 'removeBackground', session);
  try {
    await whenEditorSettled();
    if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
    return await enqueueSerial(
      img,
      async () => {
        if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
        const vp = img.controller.viewport();
        const res = await mlRemoveBackgroundEdit(session, target, vp);
        if (live() !== img || img.mlSeq !== seq) return false;
        if (res.type === 'applied') {
          if (target.type === 'layer') {
            useImageStore.setState({
              rightTab: 'layers',
              selectedLayerId: target.node,
              selectedLayerIds: [target.node],
              backgroundSelected: false,
            });
            img.ctx.applyExternalResult(res.result, vp);
          } else {
            useImageStore.setState({ rightTab: 'layers' });
            img.ctx.applyExternalResult(res.result, vp, { selectCreated: true });
          }
          return true;
        }
        if (res.type === 'empty') {
          showStageToast(res.message || t.ml.emptySubject, 'info');
          return false;
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return false;
        }
        showStageToast(res.problem.message, 'warn');
        return false;
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      showStageToast(t.ml.failed(isIpcError(error) ? error.message : String(error)), 'warn');
    }
    return false;
  } finally {
    endMl(img, seq);
  }
}

/** 上流変更で古くなった ML マスクを同じ生成器で 1 手で作り直す（`edit_ml_regenerate_mask`）。 */
export async function runMlRegenerateMask(layerId: number): Promise<boolean> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return false;
  const es = useEditorStore.getState();
  const s = useImageStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return false;
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.selection.framesUnavailable);
    return false;
  }
  const layers = s.view?.layers;
  const layer = findLayer(layers, layerId);
  if (!layer || !layer.hasMask) return false;
  if (layer.locked || (layers && isEffectivelyLocked(layers, layer))) {
    showStageToast(t.ml.disabledReasons.locked, 'warn');
    return false;
  }
  if (!prepareForMlOperation(img)) return false;
  const seq = beginMl(img, 'regenerateMask', session);
  try {
    await whenEditorSettled();
    if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
    return await enqueueSerial(
      img,
      async () => {
        if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
        const vp = img.controller.viewport();
        const res = await mlRegenerateMaskEdit(session, layerId, vp);
        if (live() !== img || img.mlSeq !== seq) return false;
        if (res.type === 'applied') {
          img.ctx.applyExternalResult(res.result, vp);
          return true;
        }
        if (res.type === 'empty') {
          const fallback =
            layer.mlMaskGenerator === 'vision.person/1' ? t.ml.emptyPerson : t.ml.emptySubject;
          showStageToast(res.message || fallback, 'info');
          return false;
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return false;
        }
        showStageToast(res.problem.message, 'warn');
        return false;
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      showStageToast(t.ml.failed(isIpcError(error) ? error.message : String(error)), 'warn');
    }
    return false;
  } finally {
    endMl(img, seq);
  }
}

/** 実行中の ML 推論を中止する（`［中止］` ボタン・`Esc` キー）。実行中でなければ false。 */
export function cancelMlOperation(): boolean {
  const busy = useImageStore.getState().mlBusy;
  if (!busy) return false;
  const img = live();
  if (img) {
    img.mlCanceledSeq = busy.seq;
  }
  if (!busy.canceling) {
    useImageStore.setState({ mlBusy: { ...busy, canceling: true } });
    void cancelMlEdit(busy.session).catch(() => undefined);
  }
  return true;
}
