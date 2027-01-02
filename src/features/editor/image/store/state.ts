/**
 * 画像エディタの状態型・初期状態・Zustand ストアおよび純粋ヘルパー。
 */

import { editor } from '../../../../i18n/ja/editor';
import type {
  EditChainTargetDto,
  EditColorSpaceDto,
  EditFrameDto,
  EditHistogramDto,
  EditImageNodeInfoDto,
  EditImageView,
  EditImageViewport,
  EditLayerSummaryDto,
  EditLayerTreeDto,
  EditMaskViewDto,
  EditMlRemoveBgTargetDto,
  EditOutsideFillDto,
  EditPaintTargetDto,
  EditPerspectiveModeDto,
  EditPointDto,
  EditRotateCanvasDto,
  EditSelectionCombineDto,
  EditSelectionDto,
  EditSourceDto,
  EditTransformCanvasDto,
  EditUnmanagedColorProfileDto,
  EditWarpFilterDto,
} from '../../../../ipc/edit';
import type { ItemSummaryDto } from '../../../../ipc/items';
import type { Brush, GradientKind, Point } from '../../../../lib/paint';
import { findUnitForNode, hasDownstreamGeometry, parseBackboneUnits } from '../../backboneUnits';
import { type EditorDoc, useEditorStore } from '../../editorStore';
import type { Bounds } from '../crop';
import type { Quad, Vec2, WarpPresetId } from '../freeTransformMath';
import {
  ancestorIsolatedGroupInfo,
  findLayer,
  hasDownstreamGeometryForLayer,
  isLayerDocument,
  layerBodyOffset,
} from '../layerTransform';
import type { ShapeRenderParams } from '../shapeParams';
import type { EditorGuide, SnapGuideLine } from '../snap';
import type { TextRenderParams } from '../textParams';
import type { BrushGroupTool, EditorTool, SelectBrushMode, ShapeTool } from '../toolStore';
import { fitZoom, formatCanBeTransparent, type Rect } from '../viewMath';
import { create } from 'zustand';

export const t = editor;

/** 自由変形・ワープの確定モード種別（M24 段 5）。 */
export type FreeTransformMode = 'free' | 'warp';

/** 自由変形・ワープの対象（レイヤー／背景／メインチェーン・選択画素・選択マスク・確定ノードマスク）。 */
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
  /** セッション開始時の自由変形四隅（未変更確定時の 0 操作の判定用）。 */
  initialCorners: Quad;
  /** セッション開始時のワープ制御点（未変更確定時の 0 操作の判定用）。 */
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
  /** 終了時に戻すツール。 */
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
  /** セッション開始時の初期値（未変更確定時の 0 操作の判定用）。 */
  initial: {
    mode: EditPerspectiveModeDto;
    vertical: number;
    horizontal: number;
    aspect: number;
    quad: Quad;
    canvas: EditRotateCanvasDto;
    filter: EditWarpFilterDto;
  };
  /** 終了時に戻すツール。 */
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
  /** 修正する切り抜きのノード（null は末尾に足す）。 */
  node: number | null;
  rect: Rect;
  /** 切り抜く前の画像の大きさ（その操作の入力を表示し終えるまで null）。 */
  bounds: Bounds | null;
  /** 切り抜きを始める前の文書の出力の大きさ（枠を出している間に足す操作の既定値に使う）。 */
  output: Bounds | null;
  /** その操作を仮に無効にして入力を表示している（やめる・確定するときに仮の値を捨てる）。 */
  previewed: boolean;
  /** 切り抜きを終えたら戻すツール。 */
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
  /** 下流が逆写像不能なためノード入力の比較表示から直接座標を取得しているか。 */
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

/** オーバーレイ表示の色調（半透明赤 `--mask-overlay` または無彩色暗幕 `--mask-overlay-scrim`）。 */
export type MaskOverlayTone = 'red' | 'scrim';

/** 確定済みマスク付き操作のキャンバスオーバーレイ表示（M21 段 6。`［キャンバスにオーバーレイを表示］`・`［ブラシで修正］`）。 */
export interface NodeMaskOverlayState {
  /** 対象メインチェーン代表ノード ID（`layer.blend` / `mask.fill` / `mask.erase`）。 */
  node: number;
  /** `edit_mask_view` が返した最新のマスクタイル情報（取得中は null）。 */
  view: EditMaskViewDto | null;
  /** 取得したときのメイン表示の rev（バージョン・レベルの違いによる無駄な再取得を防ぐ）。 */
  forViewRev: number | null;
  /** 取得したときのメイン表示の level。 */
  forViewLevel: number | null;
}

/** 確定済みマスクのブラシ編集モード（M21 段 6。`［ブラシで修正］`）。 */
export interface MaskPaintModeState {
  /** 対象メインチェーン代表ノード ID（`layer.blend` / `mask.fill` / `mask.erase`）。 */
  node: number;
  /** ブラシ編集モードへ入る前からこのノードのキャンバスオーバーレイ表示が ON だったか（終了時に復元する）。 */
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

/** 画像種別（ドット絵判定・`Indexed8`）に対する既定のブラシツール。 */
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

/** 表示の要約（レベル・大きさ・フレーム・画素の形式・色空間・ノード形式情報）。 */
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
  /** 親メインチェーンの空間写像連鎖上に有効な `SpaceMap::Reset` が含まれるか（M24 段 4・段 6）。 */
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

/** 案 L4 フローティング・ガラス編集パネルの内部タブ種別（M25 段 5 で多タブ拡張）。 */
export type FloatingEditorTab = 'text' | 'shape' | 'adjust' | 'effects' | 'mask';

/** 案 L4 フローティング・ガラス編集パネルの状態（右パネル左隣にドッキング表示。M22 段 6・M25 段 5）。 */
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
  /** 新規作成時の挿入先チェーン。 */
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
  /** セッション開始時の引数スナップショット（未変更 0 操作確定・Esc 復元用）。 */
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
  /** 新規レイヤー作成時の挿入先チェーン。 */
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

/** SAM 2.1 クリック選択の最大指定点数（MaskDecoder.sparse_embedding 上限 15 トークン = 14 点 + 1 padding）。 */
export const SAM_MAX_POINTS = 14;

/** SAM 2.1 クリック選択の指定点 1 件（キャンバス座標・正例／負例。M32b-3）。 */
export interface SamPoint {
  x: number;
  y: number;
  positive: boolean;
}

/** 機械学習推論中の処理種別（M26 段 4・M32b-2・M32b-3）。 */
export type MlBusyKind =
  | 'selectForeground'
  | 'selectPerson'
  | 'selectBiRefNet'
  | 'selectSam'
  | 'removeBackground'
  | 'removeBackgroundBiRefNet'
  | 'regenerateMask'
  | 'inpaint'
  | 'regeneratePatch';

/** 機械学習推論中の状態（進捗ピル表示・`Esc` 中止・競合操作抑止に使う。M26 段 4）。 */
export interface MlBusyState {
  kind: MlBusyKind;
  seq: number;
  session: string;
  canceling: boolean;
}

/** キャンバストースト内の補助アクションボタン。 */
export interface StageToastAction {
  label: string;
  onClick: () => void;
}

/** キャンバス上の控えめな案内トースト（未検出・エラー等。L4 編集パネル・カプセル非重畳。M26 段 4・M32b-2）。 */
export interface StageToastState {
  id: number;
  message: string;
  tone: 'info' | 'warn';
  action?: StageToastAction;
}

/** 非破壊「背景を削除」の対象解決と無効理由（Rust `ml_remove_background` と 1:1 一致）。 */
export type RemoveBackgroundDecision =
  { ok: true; target: EditMlRemoveBgTargetDto; applied: boolean } | { ok: false; reason: string };

/** レイヤー種別と状態に応じて案 L4 編集パネルで利用できるタブ一覧を返す（M25 段 5）。 */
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
  /** 見えているタイルの画像が出そろった（開いた直後の仮の画像を外す）。 */
  ready: boolean;
  imageRect: Rect | null;
  /** ポインタの下の画素（画像の外は null）。 */
  pointer: Point | null;
  /** 押している間だけのツール（Space の手のひら・⌥ のスポイト）。 */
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
  /** 出力用ヒストグラム（操作停止後にバックグラウンドで取得。最新の rev・frame に一致するものだけ保持）。 */
  histogram: EditHistogramDto | null;
  /** ノード入力用ヒストグラム（トーンカーブ・レベル補正の背景用。出力用とは完全に独立。M3）。 */
  nodeHistogram: EditHistogramDto | null;
  /** セッション外の画面選択範囲（M21 段 4・段 5）。 */
  selection: EditSelectionDto | null;
  /** オーバーレイ表示（Q トグル。ブラシで選ぶ使用時は自動 ON）。 */
  maskOverlay: boolean;
  /** オーバーレイ表示の色調（半透明赤または無彩色暗幕）。 */
  maskOverlayTone: MaskOverlayTone;
  /** ブラシで選ぶへ切り替えたことで自動 ON にしたか（他ツールへ戻すと自動で OFF へ戻す）。 */
  maskOverlayAuto: boolean;
  /** 色域選択で最後にクリック取得した基準色（RGB8）。 */
  colorRangeColor: [number, number, number] | null;
  /** 色域選択の許容差・滑らかさスライダー操作でライブ更新できるか（新規選択の直後のみ）。 */
  colorRangeLive: boolean;
  /** キャンバスで作成中の仮選択範囲（矩形・楕円・投げ縄・多角形・ブラシ）。 */
  selectionDraft: SelectionDraft | null;
  /** 確定済みマスク付き操作のキャンバスオーバーレイ表示（M21 段 6）。 */
  nodeMaskOverlay: NodeMaskOverlayState | null;
  /** 確定済みマスクのブラシ編集モード（M21 段 6。`［ブラシで修正］`）。 */
  maskPaintMode: MaskPaintModeState | null;
  /** 選択中レイヤーの代表ノード ID（M22 段 5・段 6。`view.layers` と自動同期）。 */
  selectedLayerId: number | null;
  /** 複数選択中のレイヤー ID 群（⌘ クリック／⇧ 範囲選択。グループ化・選択レイヤー結合に使用。M22 段 6）。 */
  selectedLayerIds: number[];
  /** 折りたたんでいるグループの代表ノード ID 群（セッションローカル状態。M22 段 6）。 */
  collapsedLayerGroups: number[];
  /** 右パネルの現在のタブ（`layers` | `ops`。PSD 展開・レイヤー文書では自動で `layers`。M22 段 6）。 */
  rightTab: ImageRightTab;
  /** 案 L4 フローティング・ガラス編集パネル（調整レイヤーまたはレイヤーマスク編集時のみ開く。M22 段 6）。 */
  floatingEditor: FloatingEditorState | null;
  /** 移動・拡大縮小ドラッグ中の仮矩形（60fps 即時追従用）。 */
  transformDraft: TransformDraftState | null;
  /** 確定／merge 変形操作の応答待ち楽観矩形（スナップバック・他軸巻き戻り・二重 delta 防止）。 */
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
  /** SAM 2.1 クリック選択の一時指定点一覧（最大 14 点。確定・切替・セッション閉鎖でクリア。M32b-3）。 */
  samPoints: SamPoint[];
  /** キャンバス上の案内トースト（未検出・エラー等。L4・カプセル非重畳。M26 段 4）。 */
  stageToast: StageToastState | null;
  /** セッションローカルのガイド線一覧（開く・閉じるで初期化。M27-1）。 */
  guides: EditorGuide[];
  /** 選択中のガイド線 ID（セッションローカル。`Delete`/`Backspace` 優先削除用。M27-1）。 */
  selectedGuideId: string | null;
  /** ドラッグ中のライブスナップ補助線（ポインタ離し／中止／ツール切替で即消去。M27-1）。 */
  activeSnapLines: SnapGuideLine[];
}

export function initialState(pixelArt: boolean): ImageEditorState {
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
    samPoints: [],
    stageToast: null,
    guides: [],
    selectedGuideId: null,
    activeSnapLines: [],
  };
}

export const useImageStore = create<ImageEditorState>(() => initialState(false));

// ===== 純粋な関数 =====

/** 編集中のノード（メインチェーン末尾が有効な描画なら、その ID。Rust のキャッシュに入力を固定する。M21 段 6 C2）。 */
export function focusNode(doc: EditorDoc): number | null {
  const units = parseBackboneUnits(doc);
  const lastRep = units[units.length - 1]?.repId;
  const node = lastRep === undefined ? undefined : doc.nodes[lastRep];
  return node && node.op === 'paint.actions' && node.enabled ? node.id : null;
}

/** 指定ノードより後ろのメインチェーンに有効な幾何・スプライト操作（座標系変換）があるか。 */
export function hasDownstreamGeometryForNode(doc: EditorDoc, nodeId: number): boolean {
  const units = parseBackboneUnits(doc);
  const unit = findUnitForNode(units, nodeId);
  return unit !== null && hasDownstreamGeometry(units, doc, unit.index + 1);
}

/** マスク対象ノード（メインチェーン単位または階層内レイヤー）に対して下流に座標系変換があるか。 */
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

/** 現在の UI コンテキスト（レイヤー L4 編集パネル vs 操作タブ）でマスクを所有している代表ノード ID。 */
export function activeMaskOwnerId(imgSt: ImageEditorState, doc: EditorDoc): number | null {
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
export function nodeStillHasMask(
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
 * 消しゴムツールを使えるか（M23 段 5：`rootHasAlpha === false` の不透明背景および不透明 `Image` レイヤーも厳密判定）：
 * - 非レイヤー文書：出力形式がアルファを持てるか（`Rgb*`/`Gray*` は不可）
 * - レイヤー文書で背景ターゲット（`selectedLayerId === null`）：`layers.rootHasAlpha` が真か
 * - レイヤー文書で画素／画像レイヤー選択中：ブランチ出力の画素形式がアルファを持てるか（JPEG `rgb8` 等の不透明画像レイヤーは不可）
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

/** 開く前の見積もりの要求：ウインドウの大きさから「全体を表示」の倍率を見積もる（レベルを Rust が決めるのに使う）。 */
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

/**
 * 挿入先チェーンが移動済み `IsolatedGroup`（またはその配下の通過グループ・クリッピングチェーン）のとき、
 * Rust `add_shape_layer` のローカル座標系へ変換するためにキャンバス座標から減算すべき累積本体オフセットを返す（M25 段 6 C2）。
 */
export function insertTargetGroupOffset(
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
