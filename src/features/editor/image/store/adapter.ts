/**
 * 画像エディタのコアアダプタ（IMAGE_ADAPTER）およびドメイン間ライフサイクル登録。
 */

import { getAsset } from '../../../../ipc/asset';
import { cancelMlEdit } from '../../../../ipc/edit';
import type { ItemSummaryDto } from '../../../../ipc/items';
import { notify } from '../../../../stores/noticeStore';
import {
  type EditorAdapter,
  type EditorAdapterContext,
  type EditorAdapterFactory,
  useEditorStore,
} from '../../editorStore';
import { defaultParams } from '../../opsCatalog';
import { CanvasController } from '../canvasController';
import { clampCrop } from '../crop';
import { drawScene } from '../drawScene';
import {
  findLayer,
  hasVectorCanvasTransform,
  isEffectivelyLocked,
  isLayerDocument,
  resolveSelectedLayerId,
} from '../layerTransform';
import { parseShapeRenderParams } from '../shapeParams';
import { isIndexed8UnsupportedTool, isMultiFrameUnsupportedTool, useToolStore } from '../toolStore';

import { cancelCrop, selectTool } from './cropAndTools';
import { cancelFreeTransform } from './freeTransform';
import { flushFreeTransformPreview } from './freeTransformHelpers';
import { cancelActiveGuideDrag } from './guides';
import {
  cancelLayerBlend,
  cancelLayerTransformDrag,
  closeFloatingEditor,
  flushBlendPreview,
  flushTransformPreview,
  sealLayerBlend,
  sealLayerTransform,
} from './layers';
import { registerImageLifecycle } from './lifecycle';
import { resetSamState } from './ml';
import {
  cancelGradientDrag,
  cancelRetouchStream,
  completeDeferredGateBatch,
  dropDeferredBatches,
  handleRetouchError,
  handleRetouchSettled,
  strokeCancel,
} from './paintAndRetouch';
import {
  cancelPerspective,
  clearPerspectivePreviewOnRust,
  flushPerspectivePreview,
} from './perspectiveAndLiquify';
import {
  clearCurrentRuntimeIf,
  clearNodeHistTimer,
  clearOutputHistTimer,
  dropPendingPreview,
  enqueueSerial,
  hasTileCheckHook,
  type ImageRuntime,
  type ImageStepTag,
  invokeTileCheckHook,
  isDraggingSelectionDraft,
  isRetouchGateActive,
  live,
  nextCompareSeq,
  nextNodeHistSeq,
  nextNodeMaskSeq,
  nextOutputHistSeq,
  outputSize,
  setCurrentRuntime,
  setInfo,
  setNodeHistInFlight,
} from './runtime';
import {
  clearNodeMaskOverlay,
  refreshSelectionView,
  requestNodeMaskOverlay,
  stopMaskPaintMode,
} from './selection';
import {
  cancelLayerEffectsPreview,
  cancelLayerShapePreview,
  cancelPenHandleDrag,
  cancelShapeHandleDrag,
  clearShapePreviewRuntime,
  commitPenCreateDraft,
  flushEffectsPreview,
  flushShapePreview,
  sealLayerEffects,
  sealLayerShape,
} from './shapesAndEffects';
import {
  activeMaskOwnerId,
  availableFloatingTabs,
  canUseEraser,
  defaultBrushFor,
  focusNode,
  guessViewport,
  hasDownstreamGeometryForMaskNode,
  initialState,
  isGrayFormat,
  isMultiFrameImage,
  nodeStillHasMask,
  summarizeView,
  t,
  targetPixelFormat,
  useImageStore,
} from './state';
import {
  bumpTextEditSessionToken,
  cancelLayerTextPreview,
  cancelTextEdit,
  commitTextEdit,
  flushTextPreview,
  sealLayerText,
} from './text';
import {
  cancelWhiteBalancePick,
  refreshCompareView,
  requestHistogram,
  requestNodeHistogram,
  stopCompare,
} from './viewAndCompare';

/** 画像のアダプタを作る。 */
function createImageAdapter(
  item: ItemSummaryDto,
  ctx: EditorAdapterContext<ImageStepTag>,
): EditorAdapter<ImageStepTag> {
  // パレットの番号は画像ごとに意味が違うので、開くたびに捨てる（スポイトで再取得する）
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
    wrapInFlight: null,
    wrapFlyingBySeq: new Map(),
    mlSeq: 0,
    mlCanceledSeq: 0,
    activeMlSession: null,
    samSessionActive: false,
    stageToastTimer: null,
  };
  setCurrentRuntime(img);
  // M2：右パネル切替（⌘I 情報パネル）・選択外れ・対象ノード消滅・下流幾何付与で L4 編集パネル／確定マスクブラシ編集／オーバーレイ表示を確実に解除する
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
  const unsubTool = useToolStore.subscribe((st, prev) => {
    if (live() !== img) return;
    if (st.selectionCombine !== prev.selectionCombine) {
      resetSamState(true);
    }
  });
  return {
    unifiedHistory: true,
    runSerialized: (fn, options) => enqueueSerial(img, fn, options?.supersedePreview ?? true),
    begin() {
      useImageStore.setState(initialState(item.pixelArt));
      // 開く前の大きさ（仮の画像を置く矩形を出す。開いたら元の大きさで置き直す）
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
      if (opened.recipe !== null && useToolStore.getState().tool === 'sam') {
        useToolStore
          .getState()
          .setTool(defaultBrushFor(opened.pixelArt, opened.source.format ?? null));
      }
      if (opened.layersUnfolded) {
        img.rightTabInitialized = true;
      }
      img.itemId = item.id;
    },
    viewport: () => controller.viewport(),
    sent(req) {
      // H2: Undo / Redo（unifiedUndo / unifiedRedo）や文書変更ステップが送信されたら SAM ピンを同期クリアする
      if (req.steps.length > 0) {
        resetSamState(false);
      }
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
        } else if (s.tag?.kind === 'wrapMaskedForEffects') {
          img.wrapFlyingBySeq.set(req.seq, { layerId: s.tag.layerId, tab: s.tag.tab });
          if (img.wrapInFlight?.layerId === s.tag.layerId) {
            img.wrapInFlight = { layerId: s.tag.layerId, reqSeq: req.seq };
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
      const wrapTag = img.wrapFlyingBySeq.get(seq);
      if (wrapTag) {
        img.wrapFlyingBySeq.delete(seq);
        if (img.wrapInFlight?.reqSeq === seq) {
          img.wrapInFlight = null;
        }
      }
      if (!isRetouchGateActive(img)) {
        img.openFloatingOnCreated = null;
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
      // 切り抜く前の画像を表示する仮の値「自身」が拒否されたときだけ切り抜きをやめる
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
          bumpTextEditSessionToken();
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
      // 確定した編集操作で false → true へ初遷移かつ素材設定／メタデータ消失があるときのみ 1 回通知する。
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
      // 案 L4 フローティング編集パネルの対象レイヤー同期（削除・マスク削除・新規調整／マスク／シルエット効果グループ作成直後の自動オープン）
      const wrapFloatTag = img.wrapFlyingBySeq.get(info.seq);
      const pendingFloat = wrapFloatTag ? wrapFloatTag.tab : img.openFloatingOnCreated;
      if (
        pendingFloat !== null &&
        img.finishingRetouch === null &&
        info.created &&
        info.created.length > 0 &&
        nextSelectedLayer !== null
      ) {
        if (!wrapFloatTag) {
          img.openFloatingOnCreated = null;
        }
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
      // レイヤーマスク削除／Undo により対象レイヤーの `hasMask` が消えた場合は即座にブラシ編集・オーバーレイを終了する（M2）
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
      // 前に選んだ消しゴム・選択・移動・M23 ツールが現在のターゲット画素形式／複数コマに合わなければ安全な既定ブラシへ戻す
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
      // ブラシで選ぶのまま開いたときはオーバーレイ表示を自動でオンにする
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
      if (!img.checked && session && hasTileCheckHook()) {
        img.checked = true;
        invokeTileCheckHook(controller, session);
      }
      // 操作停止後かつ確定済み表示のときだけ、バックグラウンドで表示用ヒストグラムを取り直す（M19 段 5）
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
      const wrapTagFailed = img.wrapFlyingBySeq.get(seq);
      if (wrapTagFailed) {
        img.wrapFlyingBySeq.delete(seq);
        if (img.wrapInFlight?.reqSeq === seq) {
          img.wrapInFlight = null;
        }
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
    onSuperseded(seq) {
      if (!isRetouchGateActive(img)) {
        img.openFloatingOnCreated = null;
      }
      const wrapTag = img.wrapFlyingBySeq.get(seq);
      if (wrapTag) {
        img.wrapFlyingBySeq.delete(seq);
        if (img.wrapInFlight?.reqSeq === seq) {
          img.wrapInFlight = null;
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
      if (img.wrapFlyingBySeq.size > 0) {
        for (const reqSeq of [...img.wrapFlyingBySeq.keys()]) {
          if (reqSeq <= img.lastResultSeq) {
            img.wrapFlyingBySeq.delete(reqSeq);
          }
        }
      }
      if (
        img.wrapInFlight &&
        img.wrapInFlight.reqSeq !== null &&
        img.lastResultSeq >= img.wrapInFlight.reqSeq
      ) {
        img.wrapInFlight = null;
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
      // ズームレベルが変わって選択マスクのレベルとずれていればバックグラウンドで選択マスクも最新のレベルへ追従する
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
      // 確定マスクブラシ編集モード・キャンバスオーバーレイ表示の対象ノード消失・下流幾何付与・バージョン更新・レベルの変化を追従する（M21 段 6・M22 段 6）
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
          nextNodeMaskSeq();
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
        // 編集操作の送信自体が現在のビューポートで新しい表示を要求するため、ここで二重に requestView しない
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
      if (useImageStore.getState().activeSnapLines.length > 0) {
        useImageStore.setState({ activeSnapLines: [] });
      }
      cancelActiveGuideDrag();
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
      unsubTool();
      unsubEditor();
      cancelActiveGuideDrag();
      nextCompareSeq();
      nextNodeMaskSeq();
      nextOutputHistSeq();
      nextNodeHistSeq();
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
      bumpTextEditSessionToken();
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
      img.wrapInFlight = null;
      img.wrapFlyingBySeq.clear();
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
      setNodeHistInFlight(null);
      if (img.stageToastTimer) {
        clearTimeout(img.stageToastTimer);
        img.stageToastTimer = null;
      }
      img.mlSeq++;
      img.samSessionActive = false;
      const activeMlSess = img.activeMlSession;
      img.activeMlSession = null;
      if (activeMlSess !== null) {
        void cancelMlEdit(activeMlSess).catch(() => undefined);
      }
      controller.dispose();
      clearCurrentRuntimeIf(img);
      if (!closing) return;
      // 切り抜き／自由変形・ワープ／遠近の補正の途中で閉じたら、ツールを戻す（確定モードツールは保存した設定から戻さない）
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

/** 画像のアダプタの作り方（`editorKinds.ts` が開く API に渡す）。 */
export const IMAGE_ADAPTER: EditorAdapterFactory<ImageStepTag> = {
  kind: 'image',
  create: createImageAdapter,
};

registerImageLifecycle({
  cancelCrop,
  cancelFreeTransform,
  cancelGradientDrag,
  cancelLayerEffectsPreview,
  cancelLayerShapePreview,
  cancelLayerTextPreview,
  cancelLayerTransformDrag,
  cancelPenHandleDrag,
  cancelPerspective,
  cancelRetouchStream,
  cancelShapeHandleDrag,
  cancelWhiteBalancePick,
  clearNodeMaskOverlay,
  commitPenCreateDraft,
  commitTextEdit,
  resetSamState,
  sealLayerBlend,
  sealLayerEffects,
  sealLayerShape,
  sealLayerText,
  sealLayerTransform,
  selectTool,
  stopCompare,
  stopMaskPaintMode,
  strokeCancel,
});
