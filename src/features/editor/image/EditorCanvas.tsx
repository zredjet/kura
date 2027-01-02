import { type PointerEvent, useEffect, useLayoutEffect, useReducer, useRef, useState } from 'react';

import { CloseIcon } from '../../../components/icons/CloseIcon';
import { InfoIcon } from '../../../components/icons/InfoIcon';
import { WarningIcon } from '../../../components/icons/WarningIcon';
import { MediaImage } from '../../../components/MediaImage/MediaImage';
import { editor } from '../../../i18n/ja/editor';
import type { EditSelectionCombineDto } from '../../../ipc/edit';
import { formatCount } from '../../../lib/format';
import type { Point } from '../../../lib/paint';
import { findUnitForNode, parseBackboneUnits, unitDisplayName } from '../backboneUnits';
import editorStyles from '../Editor.module.css';
import styles from './Overlays.module.css';
import {
  cancelPsdExport,
  dismissLayerImportWarnings,
  reopenFlattenedLayers,
  useEditorStore,
} from '../editorStore';
import { BrushCursorOverlay } from './BrushCursorOverlay';
import { CropOverlay } from './CropOverlay';
import { FreeTransformOverlay } from './FreeTransformOverlay';
import { GradientOverlay } from './GradientOverlay';
import { GuidesOverlay } from './GuidesOverlay';
import { PerspectiveOverlay } from './PerspectiveOverlay';
import { RULER_SIZE, RulersOverlay } from './RulersOverlay';
import { findLayer } from './layerTransform';
import { insertTargetAboveLayer, layerDisplayName } from './layerTree';
import {
  addSamPoint,
  addShapeLayerFromDrag,
  buildDefaultShapeParams,
  cancelGradientDrag,
  cancelLiquifyStream,
  cancelMlOperation,
  cancelPenCreateDraft,
  cancelRetouchStream,
  cancelShapeCreateDraft,
  canUseEraser,
  clearActiveSnapLines,
  clearSelection,
  commitNodeMaskBrush,
  commitPenCreateDraft,
  commitSelectionBrush,
  commitSelectionEllipse,
  commitSelectionPath,
  commitSelectionPolygon,
  commitSelectionRect,
  commitTextEdit,
  dismissStageToast,
  draftShapeRect,
  editorController,
  fillAt,
  gradientEnd,
  gradientMove,
  gradientStart,
  healStrokeMove,
  healStrokeStart,
  hitTestTextLayer,
  isMultiFrameImage,
  isSnapBypassed,
  liquifyStreamEnd,
  liquifyStreamMove,
  liquifyStreamStart,
  pickColorRangeAt,
  pickWhiteBalanceAt,
  resolveActiveSnapContext,
  retouchStreamEnd,
  retouchStreamMove,
  retouchStreamStart,
  runSelectionWand,
  sampleAt,
  selectGuide,
  setActiveSnapLines,
  setEditorPointer,
  setRetouchSource,
  setSelectionDraft,
  setShapeCreateDraft,
  setTextDragBox,
  showStageToast,
  softStrokeMove,
  softStrokeStart,
  startInlineTextEditForLayer,
  startNewInlineTextEdit,
  startPenCreateDraft,
  stopMaskPaintMode,
  strokeCancel,
  strokeEnd,
  strokeMove,
  strokeStart,
  targetPixelFormat,
  updatePenCreateDraft,
  useImageStore,
} from './imageStore';
import { isStreamingRetouchTool } from './retouchStream';
import { POLYGON_CLOSE_RADIUS_PX } from './selectionDraw';
import { SamOverlay } from './SamOverlay';
import { SelectionOverlay } from './SelectionOverlay';
import { ShapeOverlay } from './ShapeOverlay';
import {
  computeCreateBox,
  SHAPE_COORD_MAX,
  type ShapeKindParam,
  shapeToolToKind,
  snapAngle45,
} from './shapeParams';
import { snapCreateBox, snapPoint } from './snap';
import { TextInlineOverlay } from './TextInlineOverlay';
import { TransformOverlay } from './TransformOverlay';
import {
  type EditorTool,
  isBrushCursorTool,
  isSelectionTool,
  isShapeTool,
  type ShapeTool,
  useToolStore,
} from './toolStore';
import { VectorPenOverlay } from './VectorPenOverlay';
import { type Insets, screenToImage, toScreen, wheelPixels, wheelZoomFactor } from './viewMath';

const t = editor;

/** 「全体を表示」で上部・下のカプセルからさらにあける量（CSS px）。 */
const FIT_GAP = 12;
/** 上部・下のカプセルが測れないときの量。 */
const DEFAULT_INSETS: Insets = { top: 64, right: 24, bottom: 96, left: 24 };

/** 上部（`data-editor-top`）・左ツールレール（`data-editor-rail`）・下のカプセル（`data-editor-capsule`）・定規（`rulersVisible`）を除いた余白。 */
function measureInsets(host: HTMLElement, rulersVisible: boolean): Insets {
  const stage = host.parentElement;
  const box = host.getBoundingClientRect();
  const top = stage?.querySelector('[data-editor-top]')?.getBoundingClientRect();
  const capsule = stage?.querySelector('[data-editor-capsule]')?.getBoundingClientRect();
  const rail = stage?.querySelector('[data-editor-rail]')?.getBoundingClientRect();
  const rulerPad = rulersVisible ? RULER_SIZE : 0;
  return {
    top:
      top && top.height > 0
        ? Math.max(rulerPad + FIT_GAP, top.bottom - box.top + FIT_GAP)
        : DEFAULT_INSETS.top + rulerPad,
    right: DEFAULT_INSETS.right,
    bottom:
      capsule && capsule.height > 0
        ? Math.max(0, box.bottom - capsule.top + FIT_GAP)
        : DEFAULT_INSETS.bottom,
    left:
      rail && rail.width > 0
        ? Math.max(DEFAULT_INSETS.left + rulerPad, rail.right - box.left + FIT_GAP)
        : DEFAULT_INSETS.left + rulerPad,
  };
}

/** `pointerdown` 時の修飾キーから選択範囲の組み合わせモードを決める（⇧ 足す・⌥ 引く・⇧⌥ 重なり）。 */
function combineOnPointerDown(e: { shiftKey: boolean; altKey: boolean }): EditSelectionCombineDto {
  if (e.shiftKey && e.altKey) return 'intersect';
  if (e.shiftKey) return 'add';
  if (e.altKey) return 'subtract';
  return useToolStore.getState().selectionCombine;
}

/** 装置の画素の比（測れなければ 1）。 */
function dpr(): number {
  const d = window.devicePixelRatio;
  return Number.isFinite(d) && d > 0 ? d : 1;
}

/** Safari のピンチ（GestureEvent）の要るところ。 */
interface GestureLike extends Event {
  scale: number;
  clientX: number;
  clientY: number;
}

/** 今のツール（押している間だけのツールを優先。⌥ を押していれば柔らかいブラシ・ペン・消しゴム・塗りつぶし・グラデーションはスポイト）。 */
function effectiveTool(altKey: boolean): EditorTool {
  const temporary = useImageStore.getState().temporary;
  if (temporary) return temporary;
  const tool = useToolStore.getState().tool;
  if (
    altKey &&
    (tool === 'softBrush' ||
      tool === 'pen' ||
      tool === 'eraser' ||
      tool === 'fill' ||
      tool === 'gradient')
  ) {
    return 'eyedropper';
  }
  return tool;
}

/** 回転角ドラッグ中に画像上へ重ねる 3×3 水平確認グリッド（M19 段 7）。 */
function RotateGuideOverlay() {
  const active = useImageStore((s) => s.rotateGuide);
  const openId = useEditorStore((s) => s.openId);
  const [, redraw] = useReducer((n: number) => n + 1, 0);

  useEffect(() => (active ? editorController()?.subscribe(redraw) : undefined), [openId, active]);

  if (!active) return null;
  const controller = editorController();
  const img = controller?.imageModel;
  if (!controller || !img || img.w <= 0 || img.h <= 0) return null;
  const box = toScreen(controller.transform, { x: 0, y: 0, w: img.w, h: img.h });
  if (box.w <= 0 || box.h <= 0) return null;

  return (
    <svg
      className={styles.rotateGuide}
      style={{ left: box.x, top: box.y, width: box.w, height: box.h }}
      viewBox="0 0 100 100"
      preserveAspectRatio="none"
      aria-label={t.rotate.guideLabel}
      aria-hidden="true"
    >
      <line
        x1={0}
        y1={33.333}
        x2={100}
        y2={33.333}
        stroke="var(--guide-line)"
        strokeWidth={1}
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={0}
        y1={66.667}
        x2={100}
        y2={66.667}
        stroke="var(--guide-line)"
        strokeWidth={1}
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={33.333}
        y1={0}
        x2={33.333}
        y2={100}
        stroke="var(--guide-line)"
        strokeWidth={1}
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={66.667}
        y1={0}
        x2={66.667}
        y2={100}
        stroke="var(--guide-line)"
        strokeWidth={1}
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={0}
        y1={50}
        x2={100}
        y2={50}
        stroke="var(--guide-line-subtle)"
        strokeWidth={1}
        strokeDasharray="4 4"
        vectorEffect="non-scaling-stroke"
      />
      <line
        x1={50}
        y1={0}
        x2={50}
        y2={100}
        stroke="var(--guide-line-subtle)"
        strokeWidth={1}
        strokeDasharray="4 4"
        vectorEffect="non-scaling-stroke"
      />
    </svg>
  );
}

/**
 * キャンバス（1 枚の canvas と、その下の市松模様）。描くのは `CanvasController`。ポインタはツールに振り分ける：
 * 手のひら（Space・中ボタンも）はドラッグで動かし、ペン・消しゴムは描き、塗りつぶし・スポイトはクリック。
 * ホイールは動かし、⌃ホイール・ピンチは拡大縮小。開いた直後は、画像が出そろうまで大きいサムネイルを置く。
 * M19 段 7：比較バナー・ホワイトバランス［グレー点スポイト］クリック取得・回転 3×3 水平確認グリッドを重ねる。
 */
export function EditorCanvas() {
  const hostRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const checkerRef = useRef<HTMLDivElement>(null);
  const bannerStackRef = useRef<HTMLDivElement>(null);
  const openId = useEditorStore((s) => s.openId);
  const item = useEditorStore((s) => s.item);
  const ready = useImageStore((s) => s.ready);
  const imageRect = useImageStore((s) => s.imageRect);
  const temporary = useImageStore((s) => s.temporary);
  const sourcePickMode = useImageStore((s) => s.sourcePickMode);
  const drawing = useImageStore((s) => s.drawing);
  const retouchStreaming = useImageStore((s) => s.retouchStreaming);
  const liquifyStreaming = useImageStore((s) => s.liquifyStreaming);
  const compare = useImageStore((s) => s.compare);
  const mlBusy = useImageStore((s) => s.mlBusy);
  const stageToast = useImageStore((s) => s.stageToast);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const colorSpace = useImageStore((s) => s.view?.colorSpace ?? 'srgb');
  const view = useImageStore((s) => s.view);
  const rightTab = useImageStore((s) => s.rightTab);
  const floatingEditor = useImageStore((s) => s.floatingEditor);
  const phase = useEditorStore((s) => s.phase);
  const panel = useEditorStore((s) => s.panel);
  const source = useEditorStore((s) => s.source);
  const doc = useEditorStore((s) => s.doc);
  const layerImportWarnings = useEditorStore((s) => s.layerImportWarnings);
  const psdExport = useEditorStore((s) => s.psdExport);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const crop = useImageStore((s) => s.crop);
  const freeTransform = useImageStore((s) => s.freeTransform);
  const perspective = useImageStore((s) => s.perspective);
  const tool = useToolStore((s) => s.tool);
  const eraserMode = useToolStore((s) => s.eraserMode);
  const rulersVisible = useToolStore((s) => s.rulersVisible);
  const pan = useRef<{ x: number; y: number; id: number } | null>(null);
  const selDrag = useRef<{ pointerId: number } | null>(null);
  const gradDrag = useRef<{ pointerId: number } | null>(null);
  const retouchDrag = useRef<{ pointerId: number } | null>(null);
  const liquifyDrag = useRef<{ pointerId: number } | null>(null);
  const textPress = useRef<{
    pointerId: number;
    startScreenX: number;
    startScreenY: number;
    startImgX: number;
    startImgY: number;
    dragged: boolean;
  } | null>(null);
  const shapeCreate = useRef<{
    pointerId: number;
    tool: ShapeTool;
    startScreenX: number;
    startScreenY: number;
    startImgX: number;
    startImgY: number;
    dragged: boolean;
  } | null>(null);
  const penPointDrag = useRef<{
    pointerId: number;
    startScreenX: number;
    startScreenY: number;
    subpathIndex: number;
    nodeIndex: number;
    dragged: boolean;
  } | null>(null);
  const streamBlurCleanup = useRef<(() => void) | null>(null);
  const [panning, setPanning] = useState(false);
  const [cursorPos, setCursorPos] = useState<{ x: number; y: number } | null>(null);
  const [warningsExpanded, setWarningsExpanded] = useState(false);
  const [narrowStage, setNarrowStage] = useState(() =>
    typeof window !== 'undefined' ? window.innerWidth <= 1120 : false,
  );

  useEffect(() => {
    if (typeof window === 'undefined') return;
    const sync = () => setNarrowStage(window.innerWidth <= 1120);
    sync();
    window.addEventListener('resize', sync);
    return () => window.removeEventListener('resize', sync);
  }, []);

  const detachStreamBlur = () => {
    streamBlurCleanup.current?.();
    streamBlurCleanup.current = null;
  };

  const attachStreamBlur = () => {
    if (streamBlurCleanup.current) return;
    const onBlur = () => {
      detachStreamBlur();
      if (liquifyDrag.current !== null) {
        liquifyDrag.current = null;
        cancelLiquifyStream();
      }
      if (textPress.current !== null) {
        textPress.current = null;
        setTextDragBox(null);
        clearActiveSnapLines();
      }
      if (shapeCreate.current !== null) {
        shapeCreate.current = null;
        cancelShapeCreateDraft();
        clearActiveSnapLines();
      }
      if (penPointDrag.current !== null) {
        penPointDrag.current = null;
      }
      if (retouchDrag.current !== null) {
        retouchDrag.current = null;
        cancelRetouchStream();
      }
    };
    window.addEventListener('blur', onBlur);
    streamBlurCleanup.current = () => {
      window.removeEventListener('blur', onBlur);
    };
  };

  // 描く先をつなぐ（開くたびに制御が替わる）。下のカプセルは開いてから出るので、段階が替わったら再計測する
  useLayoutEffect(() => {
    const controller = editorController();
    const canvas = canvasRef.current;
    const host = hostRef.current;
    if (!controller || !canvas || !host) return;
    controller.attach({ canvas, checker: checkerRef.current });
    const measure = () => {
      const r = host.getBoundingClientRect();
      controller.setInsets(measureInsets(host, useToolStore.getState().rulersVisible));
      controller.resize(r.width, r.height, dpr());
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    const capsuleEl = host.parentElement?.querySelector('[data-editor-capsule]');
    if (capsuleEl) observer.observe(capsuleEl);
    window.addEventListener('resize', measure);
    // 倍率の違う画面へウインドウを動かしても pt の大きさは変わらず resize は来ないので、装置の画素の比の変化を監視する
    // （問い合わせは今の比に合うかだけなので、変わるたびに今の比で張り直す）
    let ratio: MediaQueryList | null = null;
    const onRatio = () => {
      watchRatio();
      measure();
    };
    const watchRatio = () => {
      ratio?.removeEventListener('change', onRatio);
      ratio =
        typeof window.matchMedia === 'function'
          ? window.matchMedia(`(resolution: ${dpr()}dppx)`)
          : null;
      ratio?.addEventListener('change', onRatio);
    };
    watchRatio();
    return () => {
      observer.disconnect();
      window.removeEventListener('resize', measure);
      ratio?.removeEventListener('change', onRatio);
      // 色空間切替による <canvas> 再マウント等でポインタ捕捉が途切れても操作不能にならないよう安全に解除する
      if (pan.current !== null) {
        pan.current = null;
        setPanning(false);
      }
      if (selDrag.current !== null) {
        selDrag.current = null;
        setSelectionDraft(null);
      }
      if (gradDrag.current !== null) {
        gradDrag.current = null;
        cancelGradientDrag();
      }
      if (retouchDrag.current !== null) {
        retouchDrag.current = null;
        cancelRetouchStream();
      }
      if (liquifyDrag.current !== null) {
        liquifyDrag.current = null;
        cancelLiquifyStream();
      }
      if (textPress.current !== null) {
        textPress.current = null;
        setTextDragBox(null);
        clearActiveSnapLines();
      }
      if (shapeCreate.current !== null) {
        shapeCreate.current = null;
        setShapeCreateDraft(null);
        clearActiveSnapLines();
      }
      if (penPointDrag.current !== null) {
        penPointDrag.current = null;
      }
      streamBlurCleanup.current?.();
      streamBlurCleanup.current = null;
      if (controller.drawing) strokeCancel();
      controller.detach(canvas);
    };
  }, [openId, phase, colorSpace]);

  // 定規の表示切替時は <canvas> を再マウントせずフィット余白（insets）のみ即時更新する
  useLayoutEffect(() => {
    const controller = editorController();
    const host = hostRef.current;
    if (!controller || !host) return;
    controller.setInsets(measureInsets(host, rulersVisible));
  }, [openId, phase, rulersVisible]);

  // ホイール（動かす・⌃で拡大縮小）とピンチ。ページの拡大・戻るの身ぶりを止めるため passive にしない
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    let gesture: { start: number } | null = null;
    const local = (e: { clientX: number; clientY: number }) => {
      const r = host.getBoundingClientRect();
      return { x: e.clientX - r.left, y: e.clientY - r.top, w: r.width, h: r.height };
    };
    const onWheel = (e: WheelEvent) => {
      const controller = editorController();
      if (!controller) return;
      e.preventDefault();
      const p = local(e);
      const dx = wheelPixels(e.deltaX, e.deltaMode, p.w);
      const dy = wheelPixels(e.deltaY, e.deltaMode, p.h);
      if (e.ctrlKey || e.metaKey) {
        // ピンチを GestureEvent で受けている間は、同じ動きの ⌃ホイールを数えない
        if (!gesture) controller.zoomAt(wheelZoomFactor(dy), p.x, p.y);
      } else {
        controller.panBy(-dx, -dy);
      }
    };
    const onGestureStart = (e: Event) => {
      e.preventDefault();
      gesture = { start: editorController()?.zoom ?? 1 };
    };
    const onGestureChange = (e: Event) => {
      e.preventDefault();
      const g = e as GestureLike;
      const controller = editorController();
      if (!controller || !gesture) return;
      const p = local(g);
      controller.zoomGesture(gesture.start, g.scale, p.x, p.y);
    };
    const onGestureEnd = (e: Event) => {
      e.preventDefault();
      gesture = null;
    };
    host.addEventListener('wheel', onWheel, { passive: false });
    host.addEventListener('gesturestart', onGestureStart);
    host.addEventListener('gesturechange', onGestureChange);
    host.addEventListener('gestureend', onGestureEnd);
    return () => {
      host.removeEventListener('wheel', onWheel);
      host.removeEventListener('gesturestart', onGestureStart);
      host.removeEventListener('gesturechange', onGestureChange);
      host.removeEventListener('gestureend', onGestureEnd);
    };
  }, []);

  const pointOf = (e: { clientX: number; clientY: number }): Point | null => {
    const controller = editorController();
    const host = hostRef.current;
    if (!controller || !host) return null;
    const r = host.getBoundingClientRect();
    return controller.imagePoint(e.clientX - r.left, e.clientY - r.top);
  };

  const imageFloatOf = (e: { clientX: number; clientY: number }): [number, number] | null => {
    const controller = editorController();
    const host = hostRef.current;
    if (!controller || !host) return null;
    const r = host.getBoundingClientRect();
    const pt = screenToImage(controller.transform, e.clientX - r.left, e.clientY - r.top);
    return [pt.x, pt.y];
  };

  /** サブピクセル（`1/256 px` 固定小数点）のキャンバス座標。 */
  const fixedPointOf = (e: { clientX: number; clientY: number }): Point | null => {
    const pt = imageFloatOf(e);
    return pt ? [Math.round(pt[0] * 256), Math.round(pt[1] * 256)] : null;
  };

  const hostLocalOf = (e: {
    clientX: number;
    clientY: number;
  }): { x: number; y: number } | null => {
    const host = hostRef.current;
    if (!host) return null;
    const r = host.getBoundingClientRect();
    return { x: e.clientX - r.left, y: e.clientY - r.top };
  };

  const onPointerDown = (e: PointerEvent<HTMLCanvasElement>) => {
    // macOS WebKit は <canvas> クリックで右パネルからフォーカスを戻さないため、⌫ 優先順位⑤用に舞台へ同期する
    hostRef.current?.closest<HTMLElement>('[data-editor-stage]')?.focus({ preventScroll: true });
    const imgState = useImageStore.getState();
    if (imgState.mlBusy !== null) return;
    const activeWbPick = imgState.whiteBalancePick;
    const activeMaskPaint = imgState.maskPaintMode;
    const activeCompare = imgState.compare;
    const isTempHand = imgState.temporary === 'hand';
    const now = effectiveTool(e.altKey);
    // M4: 通常比較中はペン・消しゴム・塗りつぶし・通常スポイト・選択ツールを無効化し、パンのみ許可する
    const comparePanOnly = activeCompare !== null && !activeWbPick;
    if (
      e.button === 1 ||
      (e.button === 0 &&
        (isTempHand || comparePanOnly || (!activeWbPick && !activeMaskPaint && now === 'hand')))
    ) {
      e.preventDefault();
      e.currentTarget.setPointerCapture(e.pointerId);
      pan.current = { x: e.clientX, y: e.clientY, id: e.pointerId };
      setPanning(true);
      return;
    }
    if (
      now === 'sam' &&
      (e.button === 0 || e.button === 2) &&
      !comparePanOnly &&
      !activeWbPick &&
      !activeMaskPaint &&
      imgState.freeTransform === null &&
      imgState.perspective === null
    ) {
      if (e.button === 2) e.preventDefault();
      selectGuide(null);
      if (imgState.textEdit !== null) {
        commitTextEdit();
        return;
      }
      const es = useEditorStore.getState();
      if (isMultiFrameImage(imgState.view, es.source)) return;
      if (es.recipe !== null) {
        showStageToast(t.ml.samDisabledRecipeMode, 'info');
        return;
      }
      const pt = imageFloatOf(e);
      const p = pointOf(e);
      if (pt && p && editorController()?.contains(p)) {
        const positive = e.button === 0 && !e.altKey && !e.ctrlKey;
        void addSamPoint(pt[0], pt[1], positive);
      }
      return;
    }
    if (e.button !== 0 || comparePanOnly) return;
    selectGuide(null);
    if (imgState.freeTransform !== null || imgState.perspective !== null) return;
    // インライン文字編集中に枠外キャンバスをクリックしたら確定して終了する（誤って新規ボックスを連続生成しない）
    if (imgState.textEdit !== null) {
      commitTextEdit();
      return;
    }
    if (activeWbPick) {
      const controller = editorController();
      const host = hostRef.current;
      if (!controller || !host) return;
      const r = host.getBoundingClientRect();
      const lx = e.clientX - r.left;
      const ly = e.clientY - r.top;
      const p = activeWbPick.inNodeSpace
        ? controller.compareImagePoint(lx, ly)
        : controller.imagePoint(lx, ly);
      if (p && (activeWbPick.inNodeSpace || controller.contains(p))) {
        pickWhiteBalanceAt(p);
      }
      return;
    }
    const p = pointOf(e);
    if (!p) return;
    if (activeMaskPaint) {
      if (isMultiFrameImage(imgState.view, useEditorStore.getState().source)) return;
      const tools = useToolStore.getState();
      const mode = e.altKey ? 'subtract' : e.shiftKey ? 'add' : tools.selectBrushMode;
      e.currentTarget.setPointerCapture(e.pointerId);
      selDrag.current = { pointerId: e.pointerId };
      setSelectionDraft({
        kind: 'brush',
        mode,
        brush: { shape: tools.selectBrushShape, size: tools.selectBrushSize },
        points: [p],
      });
      return;
    }
    if (isSelectionTool(now)) {
      if (isMultiFrameImage(imgState.view, useEditorStore.getState().source)) return;
      const combine = combineOnPointerDown(e);
      if (now === 'selectRect' || now === 'selectEllipse') {
        const pt = imageFloatOf(e);
        if (!pt) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        selDrag.current = { pointerId: e.pointerId };
        setSelectionDraft({
          kind: now === 'selectRect' ? 'rect' : 'ellipse',
          startX: pt[0],
          startY: pt[1],
          curX: pt[0],
          curY: pt[1],
          lockSquare: false,
          fromCenter: false,
          combine,
        });
      } else if (now === 'selectLasso') {
        const pt = imageFloatOf(e);
        if (!pt) return;
        e.currentTarget.setPointerCapture(e.pointerId);
        selDrag.current = { pointerId: e.pointerId };
        setSelectionDraft({ kind: 'lasso', points: [pt], combine });
      } else if (now === 'selectPolygon') {
        const pt = imageFloatOf(e);
        const controller = editorController();
        if (!pt || !controller) return;
        const curDraft = useImageStore.getState().selectionDraft;
        if (!curDraft || curDraft.kind !== 'polygon') {
          setSelectionDraft({ kind: 'polygon', points: [pt], cursor: pt, combine });
        } else {
          const first = curDraft.points[0];
          const closeToStart =
            first !== undefined &&
            curDraft.points.length >= 3 &&
            Math.hypot(
              (pt[0] - first[0]) * controller.transform.zoom,
              (pt[1] - first[1]) * controller.transform.zoom,
            ) <= POLYGON_CLOSE_RADIUS_PX;
          if (e.detail >= 2 || closeToStart) {
            commitSelectionPolygon();
          } else {
            const last = curDraft.points[curDraft.points.length - 1];
            const dup =
              last !== undefined &&
              Math.hypot(
                (pt[0] - last[0]) * controller.transform.zoom,
                (pt[1] - last[1]) * controller.transform.zoom,
              ) <= 2;
            if (!dup) {
              setSelectionDraft({
                ...curDraft,
                points: [...curDraft.points, pt],
                cursor: pt,
              });
            }
          }
        }
      } else if (now === 'selectWand') {
        if (editorController()?.contains(p)) void runSelectionWand(p, combine);
      } else if (now === 'selectColorRange') {
        if (editorController()?.contains(p)) void pickColorRangeAt(p, combine);
      } else if (now === 'selectBrush') {
        const tools = useToolStore.getState();
        const mode = e.altKey ? 'subtract' : e.shiftKey ? 'add' : tools.selectBrushMode;
        e.currentTarget.setPointerCapture(e.pointerId);
        selDrag.current = { pointerId: e.pointerId };
        setSelectionDraft({
          kind: 'brush',
          mode,
          brush: { shape: tools.selectBrushShape, size: tools.selectBrushSize },
          points: [p],
        });
      }
      return;
    }
    const localPos = hostLocalOf(e);
    if (localPos) setCursorPos(localPos);
    // ⌥+クリック：コピースタンプ／修復ブラシのコピー元指定（一時スポイトへ誤爆しない）
    if (e.altKey && (now === 'cloneStamp' || now === 'healBrush')) {
      const fp = fixedPointOf(e);
      if (fp && editorController()?.contains(p)) {
        setRetouchSource(now, fp);
      }
      return;
    }
    const targetFmt = targetPixelFormat(imgState.view, imgState.selectedLayerId);
    const effectiveEraserMode =
      targetFmt === 'indexed8' ? 'pixel' : useToolStore.getState().eraserMode;
    if (now === 'softBrush' || (now === 'eraser' && effectiveEraserMode === 'soft')) {
      const fp = fixedPointOf(e);
      if (fp && softStrokeStart(fp, e.shiftKey)) {
        e.currentTarget.setPointerCapture(e.pointerId);
      }
    } else if (now === 'pen' || (now === 'eraser' && effectiveEraserMode === 'pixel')) {
      if (strokeStart(p, e.shiftKey)) e.currentTarget.setPointerCapture(e.pointerId);
    } else if (now === 'spotHeal' || now === 'healBrush') {
      const fp = fixedPointOf(e);
      if (fp && healStrokeStart(fp)) {
        e.currentTarget.setPointerCapture(e.pointerId);
      }
    } else if (isStreamingRetouchTool(now)) {
      const fp = fixedPointOf(e);
      if (fp && retouchStreamStart(now, fp)) {
        retouchDrag.current = { pointerId: e.pointerId };
        attachStreamBlur();
        try {
          e.currentTarget.setPointerCapture(e.pointerId);
        } catch {
          // jsdom 許容
        }
      }
    } else if (now === 'liquify') {
      const fp = fixedPointOf(e);
      if (fp && liquifyStreamStart(fp)) {
        liquifyDrag.current = { pointerId: e.pointerId };
        attachStreamBlur();
        try {
          e.currentTarget.setPointerCapture(e.pointerId);
        } catch {
          // jsdom 許容
        }
      }
    } else if (now === 'gradient') {
      const fp = fixedPointOf(e);
      if (fp && gradientStart(fp)) {
        gradDrag.current = { pointerId: e.pointerId };
        e.currentTarget.setPointerCapture(e.pointerId);
      }
    } else if (now === 'text') {
      if (isMultiFrameImage(imgState.view, useEditorStore.getState().source)) return;
      const pt = imageFloatOf(e);
      if (!pt) return;
      textPress.current = {
        pointerId: e.pointerId,
        startScreenX: e.clientX,
        startScreenY: e.clientY,
        startImgX: pt[0],
        startImgY: pt[1],
        dragged: false,
      };
      attachStreamBlur();
      try {
        e.currentTarget.setPointerCapture(e.pointerId);
      } catch {
        // jsdom 許容
      }
    } else if (isShapeTool(now)) {
      if (isMultiFrameImage(imgState.view, useEditorStore.getState().source)) return;
      const pt = imageFloatOf(e);
      if (!pt) return;
      const zoomNow = editorController()?.transform.zoom ?? 1;
      const startCtx = resolveActiveSnapContext({
        bypass: isSnapBypassed(e),
        zoom: zoomNow,
      });
      const snappedStart = startCtx
        ? snapPoint({
            x: pt[0],
            y: pt[1],
            candidates: startCtx.candidates,
            thresholdImagePx: startCtx.thresholdImagePx,
          })
        : null;
      shapeCreate.current = {
        pointerId: e.pointerId,
        tool: now,
        startScreenX: e.clientX,
        startScreenY: e.clientY,
        startImgX: snappedStart ? snappedStart.x : pt[0],
        startImgY: snappedStart ? snappedStart.y : pt[1],
        dragged: false,
      };
      attachStreamBlur();
      try {
        e.currentTarget.setPointerCapture(e.pointerId);
      } catch {
        // jsdom 許容
      }
    } else if (now === 'vectorPen') {
      if (isMultiFrameImage(imgState.view, useEditorStore.getState().source)) return;
      const pt = imageFloatOf(e);
      if (!pt) return;
      const controllerNow = editorController();
      const zoom = controllerNow?.transform.zoom ?? 1;
      const curDraft = imgState.penCreateDraft;
      if (curDraft && curDraft.params.shape.kind === 'path') {
        const sp = curDraft.params.shape.path.subpaths[curDraft.activeSubpath];
        if (sp && !sp.closed && sp.nodes.length >= 2) {
          const first = sp.nodes[0]!;
          const firstCanvasX = curDraft.anchor.x + first.anchor[0];
          const firstCanvasY = curDraft.anchor.y + first.anchor[1];
          const screenDist = Math.hypot(
            (pt[0] - firstCanvasX) * zoom,
            (pt[1] - firstCanvasY) * zoom,
          );
          if (screenDist <= 8) {
            updatePenCreateDraft((prev) => {
              if (prev.params.shape.kind !== 'path') return prev;
              const nextSubpaths = prev.params.shape.path.subpaths.map((sub, si) =>
                si === prev.activeSubpath ? { ...sub, closed: true } : sub,
              );
              return {
                ...prev,
                params: {
                  ...prev.params,
                  shape: {
                    kind: 'path',
                    path: { ...prev.params.shape.path, subpaths: nextSubpaths },
                  },
                },
              };
            });
            commitPenCreateDraft();
            return;
          }
        }
        const lx = Math.min(
          SHAPE_COORD_MAX,
          Math.max(-SHAPE_COORD_MAX, Math.round((pt[0] - curDraft.anchor.x) * 100) / 100),
        );
        const ly = Math.min(
          SHAPE_COORD_MAX,
          Math.max(-SHAPE_COORD_MAX, Math.round((pt[1] - curDraft.anchor.y) * 100) / 100),
        );
        const nextNodeIndex = sp ? sp.nodes.length : 0;
        updatePenCreateDraft((prev) => {
          if (prev.params.shape.kind !== 'path') return prev;
          const nextSubpaths = prev.params.shape.path.subpaths.map((sub, si) =>
            si === prev.activeSubpath
              ? {
                  ...sub,
                  nodes: [
                    ...sub.nodes,
                    { anchor: [lx, ly] as [number, number], handleIn: null, handleOut: null },
                  ],
                }
              : sub,
          );
          return {
            ...prev,
            params: {
              ...prev.params,
              shape: {
                kind: 'path',
                path: { ...prev.params.shape.path, subpaths: nextSubpaths },
              },
            },
            selectedNode: nextNodeIndex,
          };
        });
        penPointDrag.current = {
          pointerId: e.pointerId,
          startScreenX: e.clientX,
          startScreenY: e.clientY,
          subpathIndex: curDraft.activeSubpath,
          nodeIndex: nextNodeIndex,
          dragged: false,
        };
      } else {
        const anchor = { x: Math.round(pt[0]), y: Math.round(pt[1]) };
        const ins = insertTargetAboveLayer(
          imgState.view?.layers,
          imgState.selectedLayerId,
          imgState.backgroundSelected,
        );
        const tools = useToolStore.getState();
        const params = buildDefaultShapeParams(
          {
            kind: 'path',
            path: {
              fillRule: tools.shapeFillRule,
              subpaths: [
                {
                  closed: false,
                  nodes: [{ anchor: [0, 0], handleIn: null, handleOut: null }],
                },
              ],
            },
          },
          { forceVisibleStroke: true },
        );
        startPenCreateDraft({
          targetLayerId: null,
          anchor,
          insertTarget: ins.target,
          insertAt: ins.at,
          params,
          activeSubpath: 0,
          selectedNode: 0,
        });
        penPointDrag.current = {
          pointerId: e.pointerId,
          startScreenX: e.clientX,
          startScreenY: e.clientY,
          subpathIndex: 0,
          nodeIndex: 0,
          dragged: false,
        };
      }
      attachStreamBlur();
      try {
        e.currentTarget.setPointerCapture(e.pointerId);
      } catch {
        // jsdom 許容
      }
    } else if (now === 'fill') {
      fillAt(p);
    } else if (now === 'eyedropper') {
      void sampleAt(p);
    }
  };

  const onPointerMove = (e: PointerEvent<HTMLCanvasElement>) => {
    const controller = editorController();
    if (!controller) return;
    const localPos = hostLocalOf(e);
    if (localPos) setCursorPos(localPos);
    const drag = pan.current;
    if (drag && drag.id === e.pointerId) {
      controller.panBy(e.clientX - drag.x, e.clientY - drag.y);
      drag.x = e.clientX;
      drag.y = e.clientY;
      return;
    }
    const activeWbPick = useImageStore.getState().whiteBalancePick;
    if (activeWbPick?.inNodeSpace) {
      const host = hostRef.current;
      if (host) {
        const r = host.getBoundingClientRect();
        setEditorPointer(controller.compareImagePoint(e.clientX - r.left, e.clientY - r.top));
      }
    } else {
      const p = pointOf(e);
      setEditorPointer(p && controller.contains(p) ? p : null);
    }
    const draft = useImageStore.getState().selectionDraft;
    if (draft?.kind === 'polygon') {
      const pt = imageFloatOf(e);
      if (pt) setSelectionDraft({ ...draft, cursor: pt });
    } else if (selDrag.current && selDrag.current.pointerId === e.pointerId && draft) {
      if (draft.kind === 'rect' || draft.kind === 'ellipse') {
        const pt = imageFloatOf(e);
        if (pt) {
          setSelectionDraft({
            ...draft,
            curX: pt[0],
            curY: pt[1],
            lockSquare: e.shiftKey,
            fromCenter: e.altKey,
          });
        }
      } else if (draft.kind === 'lasso') {
        const pt = imageFloatOf(e);
        if (pt) {
          const last = draft.points[draft.points.length - 1];
          if (!last || Math.hypot(pt[0] - last[0], pt[1] - last[1]) >= 0.5) {
            setSelectionDraft({ ...draft, points: [...draft.points, pt] });
          }
        }
      } else if (draft.kind === 'brush') {
        const events = e.nativeEvent.getCoalescedEvents?.() ?? [];
        const pts = (events.length > 0 ? events : [e.nativeEvent])
          .map(pointOf)
          .filter((q): q is Point => q !== null);
        if (pts.length > 0) {
          const next = [...draft.points];
          for (const q of pts) {
            const last = next[next.length - 1];
            if (!last || last[0] !== q[0] || last[1] !== q[1]) next.push(q);
          }
          if (next.length !== draft.points.length) {
            setSelectionDraft({ ...draft, points: next });
          }
        }
      }
      return;
    }
    if (gradDrag.current && gradDrag.current.pointerId === e.pointerId) {
      if (!useImageStore.getState().gradientDraft) {
        gradDrag.current = null;
        return;
      }
      const fp = fixedPointOf(e);
      if (fp) gradientMove(fp, e.shiftKey);
      return;
    }
    if (textPress.current && textPress.current.pointerId === e.pointerId) {
      const tp = textPress.current;
      if (tp.dragged && useImageStore.getState().textDragBox === null) {
        textPress.current = null;
        detachStreamBlur();
        clearActiveSnapLines();
        return;
      }
      const dist = Math.hypot(e.clientX - tp.startScreenX, e.clientY - tp.startScreenY);
      if (!tp.dragged && dist >= 4) {
        tp.dragged = true;
      }
      if (tp.dragged) {
        const pt = imageFloatOf(e);
        if (pt) {
          const snapCtx = resolveActiveSnapContext({
            bypass: isSnapBypassed(e),
            zoom: controller.transform.zoom,
          });
          let curX = pt[0];
          let curY = pt[1];
          if (snapCtx) {
            const res = snapPoint({
              x: pt[0],
              y: pt[1],
              candidates: snapCtx.candidates,
              thresholdImagePx: snapCtx.thresholdImagePx,
              spanRect: {
                x: Math.min(tp.startImgX, pt[0]),
                y: Math.min(tp.startImgY, pt[1]),
                w: Math.abs(pt[0] - tp.startImgX),
                h: Math.abs(pt[1] - tp.startImgY),
              },
            });
            curX = res.x;
            curY = res.y;
            setActiveSnapLines(res.lines);
          } else {
            clearActiveSnapLines();
          }
          setTextDragBox({
            startX: tp.startImgX,
            startY: tp.startImgY,
            curX,
            curY,
          });
        }
      }
      return;
    }
    if (shapeCreate.current && shapeCreate.current.pointerId === e.pointerId) {
      const sc = shapeCreate.current;
      if (sc.dragged && useImageStore.getState().shapeCreateDraft === null) {
        shapeCreate.current = null;
        detachStreamBlur();
        clearActiveSnapLines();
        return;
      }
      const dist = Math.hypot(e.clientX - sc.startScreenX, e.clientY - sc.startScreenY);
      if (!sc.dragged && dist >= 4) {
        sc.dragged = true;
      }
      if (sc.dragged) {
        const pt = imageFloatOf(e);
        if (pt) {
          const kind = shapeToolToKind(sc.tool);
          const isLineAngleLock = (kind === 'line' || kind === 'arrow') && e.shiftKey;
          const snapCtx = isLineAngleLock
            ? null
            : resolveActiveSnapContext({
                bypass: isSnapBypassed(e),
                zoom: controller.transform.zoom,
              });
          let curX = pt[0];
          let curY = pt[1];
          if (snapCtx) {
            if (kind === 'line' || kind === 'arrow') {
              const res = snapPoint({
                x: pt[0],
                y: pt[1],
                candidates: snapCtx.candidates,
                thresholdImagePx: snapCtx.thresholdImagePx,
                spanRect: {
                  x: Math.min(sc.startImgX, pt[0]),
                  y: Math.min(sc.startImgY, pt[1]),
                  w: Math.abs(pt[0] - sc.startImgX),
                  h: Math.abs(pt[1] - sc.startImgY),
                },
              });
              curX = res.x;
              curY = res.y;
              setActiveSnapLines(res.lines);
            } else {
              const res = snapCreateBox({
                startX: sc.startImgX,
                startY: sc.startImgY,
                rawX: pt[0],
                rawY: pt[1],
                shift: e.shiftKey,
                alt: e.altKey,
                candidates: snapCtx.candidates,
                thresholdImagePx: snapCtx.thresholdImagePx,
              });
              curX = res.curX;
              curY = res.curY;
              setActiveSnapLines(res.lines);
            }
          } else {
            clearActiveSnapLines();
          }
          setShapeCreateDraft({
            tool: sc.tool,
            startX: sc.startImgX,
            startY: sc.startImgY,
            curX,
            curY,
            shift: e.shiftKey,
            alt: e.altKey,
          });
        }
      }
      return;
    }
    if (penPointDrag.current && penPointDrag.current.pointerId === e.pointerId) {
      const pd = penPointDrag.current;
      if (useImageStore.getState().penCreateDraft === null) {
        penPointDrag.current = null;
        detachStreamBlur();
        return;
      }
      const dist = Math.hypot(e.clientX - pd.startScreenX, e.clientY - pd.startScreenY);
      if (!pd.dragged && dist >= 3) {
        pd.dragged = true;
      }
      if (pd.dragged) {
        const pt = imageFloatOf(e);
        if (pt) {
          updatePenCreateDraft((prev) => {
            if (prev.params.shape.kind !== 'path') return prev;
            const sp = prev.params.shape.path.subpaths[pd.subpathIndex];
            const targetNode = sp?.nodes[pd.nodeIndex];
            if (!sp || !targetNode) return prev;
            const rawLocalX = pt[0] - prev.anchor.x;
            const rawLocalY = pt[1] - prev.anchor.y;
            const snapped = e.shiftKey
              ? snapAngle45(targetNode.anchor[0], targetNode.anchor[1], rawLocalX, rawLocalY)
              : { x: rawLocalX, y: rawLocalY };
            const dx = Math.min(
              SHAPE_COORD_MAX,
              Math.max(
                -SHAPE_COORD_MAX,
                Math.round((snapped.x - targetNode.anchor[0]) * 100) / 100,
              ),
            );
            const dy = Math.min(
              SHAPE_COORD_MAX,
              Math.max(
                -SHAPE_COORD_MAX,
                Math.round((snapped.y - targetNode.anchor[1]) * 100) / 100,
              ),
            );
            const nextSubpaths = prev.params.shape.path.subpaths.map((sub, si) =>
              si === pd.subpathIndex
                ? {
                    ...sub,
                    nodes: sub.nodes.map((n, ni) =>
                      ni === pd.nodeIndex
                        ? {
                            ...n,
                            handleOut: [dx, dy] as [number, number],
                            // 通常ドラッグは対称接線、⌥ ドラッグは片側独立折れ角（handleIn を変えない）
                            handleIn: e.altKey ? n.handleIn : ([-dx, -dy] as [number, number]),
                          }
                        : n,
                    ),
                  }
                : sub,
            );
            return {
              ...prev,
              params: {
                ...prev.params,
                shape: {
                  kind: 'path',
                  path: { ...prev.params.shape.path, subpaths: nextSubpaths },
                },
              },
            };
          });
        }
      }
      return;
    }
    if (retouchDrag.current && retouchDrag.current.pointerId === e.pointerId) {
      if (!useImageStore.getState().retouchStreaming) {
        retouchDrag.current = null;
        if (liquifyDrag.current === null) detachStreamBlur();
        return;
      }
      const events = e.nativeEvent.getCoalescedEvents?.() ?? [];
      const src = events.length > 0 ? events : [e.nativeEvent];
      const points = src.map(fixedPointOf).filter((q): q is Point => q !== null);
      retouchStreamMove(points);
      return;
    }
    if (liquifyDrag.current && liquifyDrag.current.pointerId === e.pointerId) {
      if (!useImageStore.getState().liquifyStreaming) {
        liquifyDrag.current = null;
        if (retouchDrag.current === null) detachStreamBlur();
        return;
      }
      const events = e.nativeEvent.getCoalescedEvents?.() ?? [];
      const src = events.length > 0 ? events : [e.nativeEvent];
      const points = src.map(fixedPointOf).filter((q): q is Point => q !== null);
      liquifyStreamMove(points);
      return;
    }
    if (controller.drawing) {
      const events = e.nativeEvent.getCoalescedEvents?.() ?? [];
      const src = events.length > 0 ? events : [e.nativeEvent];
      if (controller.drawingHeal) {
        const points = src.map(fixedPointOf).filter((q): q is Point => q !== null);
        healStrokeMove(points);
      } else if (controller.drawingSoft) {
        const points = src.map(fixedPointOf).filter((q): q is Point => q !== null);
        softStrokeMove(points);
      } else {
        const points = src.map(pointOf).filter((q): q is Point => q !== null);
        strokeMove(points);
      }
    }
  };

  const finish = (e: PointerEvent<HTMLCanvasElement>, canceled: boolean) => {
    if (pan.current?.id === e.pointerId) {
      pan.current = null;
      setPanning(false);
      return;
    }
    if (selDrag.current?.pointerId === e.pointerId) {
      selDrag.current = null;
      const draft = useImageStore.getState().selectionDraft;
      setSelectionDraft(null);
      if (canceled || !draft) return;
      if (draft.kind === 'rect' || draft.kind === 'ellipse') {
        const pt = imageFloatOf(e);
        const finalDraft = pt
          ? {
              ...draft,
              curX: pt[0],
              curY: pt[1],
              lockSquare: e.shiftKey,
              fromCenter: e.altKey,
            }
          : draft;
        const r = draftShapeRect(finalDraft);
        const x0 = Math.round(r.x);
        const y0 = Math.round(r.y);
        const x1 = Math.round(r.x + r.w);
        const y1 = Math.round(r.y + r.h);
        if (x1 > x0 && y1 > y0) {
          const fixed = {
            x: x0 * 256,
            y: y0 * 256,
            w: (x1 - x0) * 256,
            h: (y1 - y0) * 256,
          };
          if (draft.kind === 'rect') void commitSelectionRect(fixed, draft.combine);
          else void commitSelectionEllipse(fixed, draft.combine);
        } else if (draft.combine === 'replace' && useImageStore.getState().selection?.active) {
          clearSelection();
        }
      } else if (draft.kind === 'lasso') {
        if (draft.points.length >= 3) {
          void commitSelectionPath(draft.points, draft.combine);
        } else if (draft.combine === 'replace' && useImageStore.getState().selection?.active) {
          clearSelection();
        }
      } else if (draft.kind === 'brush') {
        if (draft.points.length > 0) {
          const paintTarget = useImageStore.getState().maskPaintMode;
          if (paintTarget) {
            commitNodeMaskBrush(paintTarget.node, draft.mode, draft.brush, draft.points);
          } else {
            void commitSelectionBrush(draft.mode, draft.brush, draft.points);
          }
        }
      }
      return;
    }
    if (textPress.current?.pointerId === e.pointerId) {
      const tp = textPress.current;
      textPress.current = null;
      detachStreamBlur();
      const activeTextBox = useImageStore.getState().textDragBox;
      setTextDragBox(null);
      clearActiveSnapLines();
      if (canceled || (tp.dragged && activeTextBox === null)) return;
      const zoomNow = editorController()?.transform.zoom ?? 1;
      if (tp.dragged) {
        const rawPt = imageFloatOf(e) ?? [tp.startImgX, tp.startImgY];
        const snapCtx = resolveActiveSnapContext({
          bypass: isSnapBypassed(e),
          zoom: zoomNow,
        });
        const snappedEnd = snapCtx
          ? snapPoint({
              x: rawPt[0],
              y: rawPt[1],
              candidates: snapCtx.candidates,
              thresholdImagePx: snapCtx.thresholdImagePx,
            })
          : null;
        const endX = snappedEnd ? snappedEnd.x : rawPt[0];
        const endY = snappedEnd ? snappedEnd.y : rawPt[1];
        const writingMode = useToolStore.getState().textWritingMode;
        const x0 = Math.min(tp.startImgX, endX);
        const y0 = Math.min(tp.startImgY, endY);
        const rawExtent =
          writingMode === 'vertical'
            ? Math.abs(endY - tp.startImgY)
            : Math.abs(endX - tp.startImgX);
        startNewInlineTextEdit(
          { x: Math.round(x0), y: Math.round(y0) },
          'box',
          Math.max(24, Math.round(rawExtent)),
        );
      } else {
        const hit = hitTestTextLayer(tp.startImgX, tp.startImgY);
        if (hit) {
          startInlineTextEditForLayer(hit.id);
        } else {
          const snapCtx = resolveActiveSnapContext({
            bypass: isSnapBypassed(e),
            zoom: zoomNow,
          });
          const snappedPt = snapCtx
            ? snapPoint({
                x: tp.startImgX,
                y: tp.startImgY,
                candidates: snapCtx.candidates,
                thresholdImagePx: snapCtx.thresholdImagePx,
              })
            : null;
          startNewInlineTextEdit(
            {
              x: Math.round(snappedPt ? snappedPt.x : tp.startImgX),
              y: Math.round(snappedPt ? snappedPt.y : tp.startImgY),
            },
            'point',
          );
        }
      }
      return;
    }
    if (shapeCreate.current?.pointerId === e.pointerId) {
      const sc = shapeCreate.current;
      shapeCreate.current = null;
      detachStreamBlur();
      const activeDraft = useImageStore.getState().shapeCreateDraft;
      setShapeCreateDraft(null);
      clearActiveSnapLines();
      if (canceled || !sc.dragged || activeDraft === null) return;
      const rawPt = imageFloatOf(e) ?? [sc.startImgX, sc.startImgY];
      const kind = shapeToolToKind(sc.tool);
      const isLineAngleLock = (kind === 'line' || kind === 'arrow') && e.shiftKey;
      const snapCtx = isLineAngleLock
        ? null
        : resolveActiveSnapContext({
            bypass: isSnapBypassed(e),
            zoom: editorController()?.transform.zoom ?? 1,
          });
      const tools = useToolStore.getState();
      if (kind === 'line' || kind === 'arrow') {
        const snappedEnd = snapCtx
          ? snapPoint({
              x: rawPt[0],
              y: rawPt[1],
              candidates: snapCtx.candidates,
              thresholdImagePx: snapCtx.thresholdImagePx,
            })
          : null;
        const pt: [number, number] = snappedEnd ? [snappedEnd.x, snappedEnd.y] : rawPt;
        const end = e.shiftKey
          ? snapAngle45(sc.startImgX, sc.startImgY, pt[0], pt[1])
          : { x: pt[0], y: pt[1] };
        const anchor = { x: Math.round(sc.startImgX), y: Math.round(sc.startImgY) };
        const x2 = Math.min(
          SHAPE_COORD_MAX,
          Math.max(-SHAPE_COORD_MAX, Math.round((end.x - anchor.x) * 100) / 100),
        );
        const y2 = Math.min(
          SHAPE_COORD_MAX,
          Math.max(-SHAPE_COORD_MAX, Math.round((end.y - anchor.y) * 100) / 100),
        );
        if (Math.hypot(x2, y2) < 0.5) return;
        const shapeSpec: ShapeKindParam =
          kind === 'line'
            ? { kind: 'line', x1: 0, y1: 0, x2, y2 }
            : {
                kind: 'arrow',
                x1: 0,
                y1: 0,
                x2,
                y2,
                headLength: tools.shapeArrowHeadLength,
                headWidth: tools.shapeArrowHeadWidth,
                startHead: tools.shapeArrowStartHead,
                endHead: tools.shapeArrowEndHead,
              };
        addShapeLayerFromDrag(
          buildDefaultShapeParams(shapeSpec, { forceVisibleStroke: true }),
          anchor,
        );
      } else {
        const box = snapCtx
          ? snapCreateBox({
              startX: sc.startImgX,
              startY: sc.startImgY,
              rawX: rawPt[0],
              rawY: rawPt[1],
              shift: e.shiftKey,
              alt: e.altKey,
              candidates: snapCtx.candidates,
              thresholdImagePx: snapCtx.thresholdImagePx,
            }).box
          : computeCreateBox(sc.startImgX, sc.startImgY, rawPt[0], rawPt[1], e.shiftKey, e.altKey);
        const anchor = { x: box.x, y: box.y };
        let shapeSpec: ShapeKindParam;
        if (kind === 'rect') {
          shapeSpec = { kind: 'rect', width: box.w, height: box.h };
        } else if (kind === 'roundedRect') {
          shapeSpec = {
            kind: 'roundedRect',
            width: box.w,
            height: box.h,
            radius: Math.min(tools.shapeCornerRadius, Math.floor(Math.min(box.w, box.h) / 2)),
          };
        } else if (kind === 'ellipse') {
          shapeSpec = { kind: 'ellipse', width: box.w, height: box.h };
        } else if (kind === 'polygon') {
          shapeSpec = {
            kind: 'polygon',
            width: box.w,
            height: box.h,
            sides: tools.shapePolygonSides,
            rotationDeg: tools.shapeRotationDeg,
          };
        } else {
          shapeSpec = {
            kind: 'star',
            width: box.w,
            height: box.h,
            points: tools.shapeStarPoints,
            innerRatio: tools.shapeStarInnerRatio,
            rotationDeg: tools.shapeRotationDeg,
          };
        }
        addShapeLayerFromDrag(buildDefaultShapeParams(shapeSpec), anchor);
      }
      return;
    }
    if (penPointDrag.current?.pointerId === e.pointerId) {
      penPointDrag.current = null;
      detachStreamBlur();
      if (canceled) {
        const curDraft = useImageStore.getState().penCreateDraft;
        if (
          curDraft &&
          curDraft.targetLayerId === null &&
          curDraft.params.shape.kind === 'path' &&
          curDraft.params.shape.path.subpaths.every((sp) => sp.nodes.length <= 1)
        ) {
          cancelPenCreateDraft();
        }
      }
      return;
    }
    if (gradDrag.current?.pointerId === e.pointerId) {
      gradDrag.current = null;
      if (!useImageStore.getState().gradientDraft) return;
      if (canceled) {
        cancelGradientDrag();
      } else {
        const fp = fixedPointOf(e);
        if (fp) gradientMove(fp, e.shiftKey);
        gradientEnd();
      }
      return;
    }
    if (retouchDrag.current?.pointerId === e.pointerId) {
      retouchDrag.current = null;
      if (liquifyDrag.current === null) detachStreamBlur();
      if (!useImageStore.getState().retouchStreaming) return;
      if (canceled) {
        cancelRetouchStream();
      } else {
        const fp = fixedPointOf(e);
        if (fp) retouchStreamMove([fp]);
        retouchStreamEnd();
      }
      return;
    }
    if (liquifyDrag.current?.pointerId === e.pointerId) {
      liquifyDrag.current = null;
      if (retouchDrag.current === null) detachStreamBlur();
      if (!useImageStore.getState().liquifyStreaming) return;
      if (canceled) {
        cancelLiquifyStream();
      } else {
        const fp = fixedPointOf(e);
        if (fp) liquifyStreamMove([fp]);
        liquifyStreamEnd();
      }
      return;
    }
    if (editorController()?.drawing) {
      if (canceled) strokeCancel();
      else strokeEnd();
    }
  };

  const shown = temporary ?? tool;
  const targetFmt = targetPixelFormat(view, selectedLayerId);
  const effectiveEraserMode = targetFmt === 'indexed8' ? 'pixel' : eraserMode;
  const brushRingActive =
    cursorPos !== null &&
    !panning &&
    compare === null &&
    crop === null &&
    freeTransform === null &&
    perspective === null &&
    wbPick === null &&
    temporary === null &&
    (maskPaintMode !== null ||
      (isBrushCursorTool(shown, effectiveEraserMode) &&
        (shown !== 'eraser' || canUseEraser(view, selectedLayerId))));
  const cursor = mlBusy
    ? 'progress'
    : panning
      ? 'grabbing'
      : temporary === 'hand' || (compare !== null && !wbPick)
        ? 'hand'
        : wbPick
          ? 'eyedropper'
          : brushRingActive
            ? 'brush'
            : maskPaintMode
              ? 'selectBrush'
              : shown;

  const bannerText = wbPick
    ? wbPick.inNodeSpace
      ? t.whiteBalance.pickingNodeInput
      : t.whiteBalance.picking
    : compare && compare.source !== 'wbPick'
      ? compare.mode === 'original'
        ? t.compare.showingOriginal
        : t.compare.showingBeforeOp(compare.opName ?? '')
      : sourcePickMode
        ? t.brush.pickSourceBanner
        : null;

  const maskPaintTargetName = maskPaintMode
    ? (() => {
        const layer = findLayer(view?.layers, maskPaintMode.node);
        if (layer) return layerDisplayName(layer, doc);
        const unit = findUnitForNode(parseBackboneUnits(doc), maskPaintMode.node);
        return unit ? unitDisplayName(unit, doc) : '';
      })()
    : null;

  const floatingOpen =
    floatingEditor !== null &&
    panel === 'ops' &&
    rightTab === 'layers' &&
    !isMultiFrameImage(view, source) &&
    findLayer(view?.layers, floatingEditor.layerId) !== null;

  const topPlacedToast = stageToast !== null && narrowStage && floatingOpen;
  const hasAnyBanner =
    mlBusy !== null ||
    topPlacedToast ||
    bannerText !== null ||
    maskPaintMode !== null ||
    Boolean(psdExport?.running) ||
    layerImportWarnings.length > 0;

  // 狭窓（≤ 1120px）で上部バナー／進捗ピル／トーストと L4 フローティング編集パネルが共存するとき、
  // `--floating-top-dodge` で L4 の上端を押し下げて物理非衝突を保つ（.floatingEditor 子孫セレクタ 0 件）。
  useLayoutEffect(() => {
    const stage = hostRef.current?.closest<HTMLElement>('[data-editor-stage]');
    const stack = bannerStackRef.current;
    if (!stage) return;
    if (!narrowStage || !floatingOpen || !hasAnyBanner || !stack) {
      stage.style.removeProperty('--floating-top-dodge');
      return;
    }
    const syncTopDodge = () => {
      const sRect = stage.getBoundingClientRect();
      const bRect = stack.getBoundingClientRect();
      if (sRect.height <= 0 || bRect.height <= 0) {
        stage.style.setProperty('--floating-top-dodge', '100px');
        return;
      }
      const dodgeTop = Math.max(56, Math.ceil(bRect.bottom - sRect.top + 8));
      stage.style.setProperty('--floating-top-dodge', `${dodgeTop}px`);
    };
    syncTopDodge();
    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(syncTopDodge) : null;
    ro?.observe(stack);
    ro?.observe(stage);
    window.addEventListener('resize', syncTopDodge);
    return () => {
      ro?.disconnect();
      window.removeEventListener('resize', syncTopDodge);
      stage.style.removeProperty('--floating-top-dodge');
    };
  }, [narrowStage, floatingOpen, hasAnyBanner, mlBusy, stageToast, warningsExpanded]);

  const toastCard = stageToast ? (
    <div
      className={styles.stageToast}
      data-stage-toast="true"
      data-tone={stageToast.tone}
      data-placement={topPlacedToast ? 'top' : 'bottom'}
      data-floating-open={floatingOpen ? 'true' : undefined}
      role={stageToast.tone === 'warn' ? 'alert' : 'status'}
      aria-live={stageToast.tone === 'warn' ? 'assertive' : 'polite'}
    >
      <span className={styles.stageToastIcon} aria-hidden="true">
        {stageToast.tone === 'warn' ? <WarningIcon size={14} /> : <InfoIcon size={14} />}
      </span>
      <span className={styles.stageToastText}>{stageToast.message}</span>
      {stageToast.action && (
        <button
          type="button"
          className={styles.stageToastActionBtn}
          data-stage-toast-action="true"
          onClick={() => stageToast.action?.onClick()}
        >
          {stageToast.action.label}
        </button>
      )}
      <button
        type="button"
        className={styles.bannerCloseBtn}
        aria-label={t.ml.dismissToast}
        onClick={() => dismissStageToast()}
      >
        <CloseIcon size={12} strokeWidth={2.2} />
      </button>
    </div>
  ) : null;

  return (
    <div
      ref={hostRef}
      className={editorStyles.canvasHost}
      data-cursor={cursor}
      onPointerMoveCapture={(e) => {
        const p = hostLocalOf(e);
        if (p) setCursorPos(p);
      }}
      onPointerLeave={() => {
        setCursorPos(null);
      }}
    >
      <div ref={checkerRef} className={editorStyles.checker} hidden aria-hidden="true" />
      <canvas
        key={`${openId}:${colorSpace}`}
        ref={canvasRef}
        className={editorStyles.canvas}
        role="img"
        aria-label={item ? t.canvasOf(item.title) : t.canvas}
        data-drawing={drawing || retouchStreaming || liquifyStreaming || undefined}
        onPointerDown={onPointerDown}
        onDoubleClick={() => {
          if (useImageStore.getState().mlBusy !== null) return;
          const curTool = useToolStore.getState().tool;
          if (
            curTool === 'selectPolygon' &&
            useImageStore.getState().selectionDraft?.kind === 'polygon'
          ) {
            commitSelectionPolygon();
          } else if (curTool === 'vectorPen' && useImageStore.getState().penCreateDraft !== null) {
            // ダブルクリックの 2 打目で末尾に重複追加された 0 長アンカーを除去してから確定する
            updatePenCreateDraft((prev) => {
              if (prev.params.shape.kind !== 'path') return prev;
              const sp = prev.params.shape.path.subpaths[prev.activeSubpath];
              if (!sp || sp.nodes.length < 2) return prev;
              const last = sp.nodes[sp.nodes.length - 1]!;
              const prevNode = sp.nodes[sp.nodes.length - 2]!;
              if (
                last.handleIn === null &&
                last.handleOut === null &&
                Math.hypot(
                  last.anchor[0] - prevNode.anchor[0],
                  last.anchor[1] - prevNode.anchor[1],
                ) < 1
              ) {
                const nextSubpaths = prev.params.shape.path.subpaths.map((sub, si) =>
                  si === prev.activeSubpath ? { ...sub, nodes: sub.nodes.slice(0, -1) } : sub,
                );
                return {
                  ...prev,
                  params: {
                    ...prev.params,
                    shape: {
                      kind: 'path',
                      path: { ...prev.params.shape.path, subpaths: nextSubpaths },
                    },
                  },
                };
              }
              return prev;
            });
            commitPenCreateDraft();
          }
        }}
        onPointerEnter={(e) => {
          const p = hostLocalOf(e);
          if (p) setCursorPos(p);
        }}
        onPointerMove={onPointerMove}
        onPointerUp={(e) => finish(e, false)}
        onPointerCancel={(e) => finish(e, true)}
        onPointerLeave={() => {
          setEditorPointer(null);
          setCursorPos(null);
        }}
        onContextMenu={(e) => e.preventDefault()}
      />
      {item && !ready && imageRect && imageRect.w > 0 && imageRect.h > 0 && (
        <div
          className={editorStyles.placeholder}
          style={{
            left: imageRect.x,
            top: imageRect.y,
            width: imageRect.w,
            height: imageRect.h,
          }}
          aria-hidden="true"
        >
          <MediaImage
            source={item}
            size="l"
            fit="contain"
            box={{ w: imageRect.w, h: imageRect.h }}
            className={editorStyles.placeholderImage}
          />
        </div>
      )}
      <SelectionOverlay />
      <SamOverlay />
      <GuidesOverlay />
      <TransformOverlay />
      <TextInlineOverlay />
      <ShapeOverlay />
      <VectorPenOverlay />
      <GradientOverlay />
      <BrushCursorOverlay pointer={cursorPos} panning={panning} />
      <RotateGuideOverlay />
      <RulersOverlay pointer={cursorPos} />
      {hasAnyBanner && (
        <div
          ref={bannerStackRef}
          className={styles.stageBannerStack}
          data-floating-open={floatingOpen ? 'true' : undefined}
          data-rulers-visible={rulersVisible ? 'true' : undefined}
        >
          {mlBusy && (
            <div
              className={styles.progressPill}
              data-ml-progress="true"
              role="status"
              aria-live="polite"
            >
              <svg
                className={styles.mlSpinner}
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                strokeWidth={2}
                strokeLinecap="round"
                aria-hidden="true"
              >
                <circle cx={8} cy={8} r={5.5} opacity={0.24} />
                <path d="M8 2.5A5.5 5.5 0 0 1 13.5 8" />
              </svg>
              <span className={styles.progressText}>{t.ml.running[mlBusy.kind]}</span>
              <button
                type="button"
                className={styles.progressCancelBtn}
                aria-label={t.ml.cancelLabel}
                disabled={mlBusy.canceling}
                onClick={() => cancelMlOperation()}
              >
                <span>{t.ml.cancelBtn}</span>
                <span className={editorStyles.capKbd} aria-hidden="true">
                  {t.ml.cancelKey}
                </span>
              </button>
            </div>
          )}
          {topPlacedToast && toastCard}
          {bannerText ? (
            <p className={styles.compareBanner} role="status">
              {bannerText}
            </p>
          ) : (
            maskPaintMode && (
              <div className={styles.maskPaintBanner} role="status">
                <span>{t.selection.paintMaskBanner(maskPaintTargetName ?? '')}</span>
                <button
                  type="button"
                  className={styles.maskPaintDoneBtn}
                  onClick={() => stopMaskPaintMode()}
                >
                  {t.selection.paintMaskDone}
                </button>
              </div>
            )
          )}
          {psdExport?.running && (
            <div className={styles.psdExportBanner} role="status">
              <span>{t.layers.exportPsdRunning}</span>
              <button type="button" className={styles.bannerBtn} onClick={() => cancelPsdExport()}>
                {t.layers.exportPsdCancel}
              </button>
            </div>
          )}
          {layerImportWarnings.length > 0 && (
            <div className={styles.psdWarningBanner} role="status">
              <div className={styles.psdWarningRow}>
                <span className={styles.psdWarningIcon} aria-hidden="true">
                  <WarningIcon size={14} />
                </span>
                <span className={styles.psdWarningText}>
                  {t.layers.importWarningsTitle(formatCount(layerImportWarnings.length))}
                </span>
                <button
                  type="button"
                  className={styles.bannerBtn}
                  aria-expanded={warningsExpanded}
                  onClick={() => setWarningsExpanded((v) => !v)}
                >
                  {warningsExpanded
                    ? t.layers.importWarningsHideDetails
                    : t.layers.importWarningsDetails}
                </button>
                <button
                  type="button"
                  className={styles.bannerBtnAccent}
                  onClick={() => reopenFlattenedLayers()}
                >
                  {t.layers.reopenFlattened}
                </button>
                <button
                  type="button"
                  className={styles.bannerCloseBtn}
                  aria-label={t.layers.dismissWarnings}
                  onClick={() => {
                    setWarningsExpanded(false);
                    dismissLayerImportWarnings();
                  }}
                >
                  <CloseIcon size={12} strokeWidth={2.2} />
                </button>
              </div>
              {warningsExpanded && (
                <ul className={styles.psdWarningList}>
                  {layerImportWarnings.map((w, i) => (
                    <li key={i}>{t.layers.importWarningItem(w.layerName, w.message)}</li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </div>
      )}
      {stageToast && !topPlacedToast && (
        <div
          className={styles.stageToastWrap}
          data-floating-open={floatingOpen ? 'true' : undefined}
        >
          {toastCard}
        </div>
      )}
      {/* 自由変形・ワープのハンドル／制御格子オーバーレイ（M24 段 5） */}
      <FreeTransformOverlay />
      {/* 遠近の補正（⇧C）の 3×3 ガイド／4 点ピンオーバーレイ（M24 段 6） */}
      <PerspectiveOverlay />
      {/* 切り抜きの枠（ホイール・ピンチはこの面が受けるので、枠の上でも動かせる） */}
      <CropOverlay />
    </div>
  );
}
