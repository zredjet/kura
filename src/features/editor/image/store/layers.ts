/**
 * 画像エディタのレイヤー選択・フローティング編集・合成モード／不透明度・ツリー操作・移動拡大縮小。
 */

import type {
  EditChainTargetDto,
  EditLayerInterpolationDto,
  EditLayerMaskInitDto,
  EditLayerModeDto,
  EditPointDto,
  EditStepDto,
} from '../../../../ipc/edit';
import { notify } from '../../../../stores/noticeStore';
import { useEditorStore } from '../../editorStore';
import { defaultParams, opSpec } from '../../opsCatalog';
import { ensureLibraryFonts } from '../fontCatalog';
import {
  bodyLocalToBlendOffset,
  findLayer,
  isLayerDocument,
  LAYER_DIM_MAX,
  LAYER_DIM_MIN,
  LAYER_OFFSET_MAX,
  LAYER_OFFSET_MIN,
  resolveLayerTransformTarget,
} from '../layerTransform';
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
} from '../layerTree';
import { isIndexed8UnsupportedTool, useToolStore } from '../toolStore';
import type { Rect } from '../viewMath';

import { imageLifecycle } from './lifecycle';
import { type ImageRuntime, live, opened, outputSize } from './runtime';
import {
  availableFloatingTabs,
  canUseEraser,
  defaultBrushFor,
  type FloatingEditorTab,
  type ImageRightTab,
  isGrayFormat,
  isMultiFrameImage,
  t,
  targetPixelFormat,
  type TransformDraftState,
  useImageStore,
} from './state';

// ===== レイヤー選択・移動／軸平行拡大縮小・画像レイヤー追加（M22 段 5） =====

/** 単一スロットの未送信 `SetLayerTransform(preview)` があれば 1 件だけ送る。 */
export function flushTransformPreview(img: ImageRuntime): void {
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
 * 案 L4 フローティング・ガラス編集パネルを自動で開く（design.md L180・S-M2）。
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
    // すでに選択中の調整レイヤー行を（× / Esc で閉じた後に）再クリックしたときは案 L4 編集パネルを再オープン
    if (canAutoOpenAdjust && s.floatingEditor === null) {
      openFloatingEditor(nextLayer.id, 'adjust');
    }
    return;
  }
  if (shouldCommitTextEdit && !imageLifecycle().commitTextEdit()) return;
  if (s.selectedGuideId !== null) useImageStore.setState({ selectedGuideId: null });
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
  imageLifecycle().cancelFreeTransform();
  imageLifecycle().cancelPerspective();
  if (s.textDragBox) useImageStore.setState({ textDragBox: null });
  cancelLayerTransformDrag();
  sealLayerTransform();
  cancelLayerBlend();
  sealLayerBlend();
  if (!useImageStore.getState().textEdit) {
    imageLifecycle().cancelLayerTextPreview();
    imageLifecycle().sealLayerText();
  }
  if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
  if (s.shapeHandleDraft) imageLifecycle().cancelShapeHandleDrag();
  if (s.penHandleDraft) imageLifecycle().cancelPenHandleDrag();
  if (shouldCommitPenDraft) imageLifecycle().commitPenCreateDraft();
  if (s.penSelection && s.penSelection.layerId !== id) {
    useImageStore.setState({ penSelection: null });
  }
  imageLifecycle().cancelLayerShapePreview();
  imageLifecycle().sealLayerShape();
  imageLifecycle().cancelLayerEffectsPreview();
  imageLifecycle().sealLayerEffects();
  const img = live();
  if (img) {
    img.transformCommitSeq++;
    img.transformCommitFlying = null;
  }
  // 案 L4 編集パネル：開いている間の追従・不可レイヤーでの自動閉鎖、および調整レイヤー選択時の自動オープン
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
    if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
    if (s.nodeMaskOverlay) imageLifecycle().clearNodeMaskOverlay();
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
  // 新しいターゲットの画素形式に合わないツール（不透明ターゲットの消しゴム・Indexed8 の M23 ツール・Gray* のスポンジ）なら安全な既定ブラシへ戻す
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
    if (shouldCommitTextEdit && !imageLifecycle().commitTextEdit()) return;
    if (s.textDragBox) useImageStore.setState({ textDragBox: null });
    if (!useImageStore.getState().textEdit) {
      imageLifecycle().cancelLayerTextPreview();
      imageLifecycle().sealLayerText();
    }
    if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
    if (s.shapeHandleDraft) imageLifecycle().cancelShapeHandleDrag();
    if (s.penHandleDraft) imageLifecycle().cancelPenHandleDrag();
    if (shouldCommitPenDraft) {
      imageLifecycle().commitPenCreateDraft();
    }
    if (s.penSelection && s.penSelection.layerId !== nextPrimary) {
      useImageStore.setState({ penSelection: null });
    }
    imageLifecycle().cancelLayerShapePreview();
    imageLifecycle().sealLayerShape();
    imageLifecycle().cancelLayerEffectsPreview();
    imageLifecycle().sealLayerEffects();
    imageLifecycle().strokeCancel();
    imageLifecycle().cancelGradientDrag();
    imageLifecycle().cancelRetouchStream();
    imageLifecycle().cancelFreeTransform();
    imageLifecycle().cancelPerspective();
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
      if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
      if (s.nodeMaskOverlay) imageLifecycle().clearNodeMaskOverlay();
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

/** 案 L4 フローティング・ガラス編集パネルを開く（文字／図形／調整／効果／マスク対応。M25 段 5）。 */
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
  if (
    s.textEdit &&
    (s.textEdit.isNew || s.textEdit.layerId !== layerId) &&
    !imageLifecycle().commitTextEdit()
  ) {
    return;
  }
  if (
    s.penCreateDraft &&
    (s.penCreateDraft.targetLayerId === null || s.penCreateDraft.targetLayerId !== layerId)
  ) {
    imageLifecycle().commitPenCreateDraft();
  }
  const switchingLayer = s.selectedLayerId !== layerId;
  const switchingFloating = s.floatingEditor !== null && s.floatingEditor.layerId !== layerId;
  if (switchingLayer) {
    if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
    if (s.shapeHandleDraft) imageLifecycle().cancelShapeHandleDrag();
    if (s.penHandleDraft) imageLifecycle().cancelPenHandleDrag();
    if (s.penSelection && s.penSelection.layerId !== layerId) {
      useImageStore.setState({ penSelection: null });
    }
  }
  if ((switchingLayer || switchingFloating) && !useImageStore.getState().textEdit) {
    imageLifecycle().cancelLayerTextPreview();
    imageLifecycle().sealLayerText();
  }
  if (
    (switchingLayer || switchingFloating) &&
    useImageStore.getState().shapeHandleDraft === null &&
    useImageStore.getState().penHandleDraft === null
  ) {
    imageLifecycle().cancelLayerShapePreview();
    imageLifecycle().sealLayerShape();
  }
  if (switchingLayer || switchingFloating) {
    imageLifecycle().cancelLayerEffectsPreview();
    imageLifecycle().sealLayerEffects();
  }
  const effectiveTab: FloatingEditorTab = tabs.includes(tab) ? tab : tabs[0]!;
  if (s.maskPaintMode && s.maskPaintMode.node !== layerId) imageLifecycle().stopMaskPaintMode();
  if (s.nodeMaskOverlay && s.nodeMaskOverlay.node !== layerId)
    imageLifecycle().clearNodeMaskOverlay();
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

/** 案 L4 フローティング編集パネルの内部タブを切り替える（M25 段 5 多タブ対応）。 */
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
    if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
    if (s.nodeMaskOverlay) imageLifecycle().clearNodeMaskOverlay();
  }
  if (cur.tab === 'text' && s.textEdit === null) {
    imageLifecycle().cancelLayerTextPreview();
    imageLifecycle().sealLayerText();
  }
  if (cur.tab === 'shape' && s.shapeHandleDraft === null && s.penHandleDraft === null) {
    imageLifecycle().cancelLayerShapePreview();
    imageLifecycle().sealLayerShape();
  }
  if (cur.tab === 'effects') {
    imageLifecycle().cancelLayerEffectsPreview();
    imageLifecycle().sealLayerEffects();
  }
  if (tab === 'adjust' && layer.opNode !== null) {
    useEditorStore.setState({ selected: layer.opNode, selectedBy: 'pointer' });
  }
  if (tab === 'text') {
    void ensureLibraryFonts();
  }
  useImageStore.setState({ floatingEditor: { layerId: cur.layerId, tab } });
}

/** 案 L4 フローティング・ガラス編集パネルを閉じ、連動するマスクブラシ編集・オーバーレイ表示・未確定文字プレビューも確実に終了する。 */
export function closeFloatingEditor(): boolean {
  const s = useImageStore.getState();
  if (s.floatingEditor === null || s.mlBusy !== null) return false;
  if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
  if (s.nodeMaskOverlay) imageLifecycle().clearNodeMaskOverlay();
  if (s.textEdit === null) {
    imageLifecycle().cancelLayerTextPreview();
  }
  imageLifecycle().sealLayerText();
  if (s.shapeHandleDraft === null && s.penHandleDraft === null) {
    imageLifecycle().cancelLayerShapePreview();
  }
  imageLifecycle().sealLayerShape();
  imageLifecycle().cancelLayerEffectsPreview();
  imageLifecycle().sealLayerEffects();
  useImageStore.setState({ floatingEditor: null });
  return true;
}

// ===== レイヤー合成モード・不透明度（単一スロット preview 合流）＆ 構造の編集操作（M22 段 6） =====

export function flushBlendPreview(img: ImageRuntime): void {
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

/** 不透明度スライダーを離して 1 操作確定する（完了待機用チケット番号を返す。M22 段 6 M3）。 */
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

/** 合成モードを 1 操作で変更する（グループは `passThrough` ⇔ 分離モード切替にも対応）。 */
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

/** 調整・効果レイヤーを選択レイヤー直上へ追加し、作成後に案 L4 編集パネルを開く（［+ 調整 ▾］）。 */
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

/** 空のグループレイヤーを選択レイヤー直上へ追加する（Clip チェーン内は自動で分離グループ）。 */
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

/** 選択レイヤー（複数または単一）を 1 操作でグループ化する（⌘G）。 */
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

/** 選択中のグループを解除して親チェーンへ展開する（⇧⌘G）。 */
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

/** レイヤーを別位置・別階層へ 1 操作で移動する（D&D・⌥⌘↑/↓）。 */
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

/** レイヤーマスクを追加し、完了後に案 L4 フローティング編集パネルの「マスク」タブを開く。 */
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
  if (s.maskPaintMode?.node === layerId) imageLifecycle().stopMaskPaintMode();
  if (s.nodeMaskOverlay?.node === layerId) imageLifecycle().clearNodeMaskOverlay();
  return img.ctx.push([{ step: { type: 'removeLayerMask', layer: layerId } }]);
}

/** 下のレイヤー（または背景）と 1 操作で結合する。 */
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

/** 選択レイヤーを所属チェーン内で 1 つ前面（`delta = -1`：↑）または 1 つ背面（`delta = 1`：↓）へ移動する（⌥⌘↑/⌥⌘↓）。 */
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
    useImageStore.setState({
      transformDraft: null,
      pendingTransformRect: null,
      activeSnapLines: [],
    });
    return;
  }
  img.transformPreviewGen++;
  img.pendingTransformPreview = null;
  img.transformPreviewInFlight = false;
  img.transformPreviewFlyingSeq = null;
  const hadPreview = img.transformHasPreviewed;
  img.transformHasPreviewed = false;
  if (finalStep === null) {
    useImageStore.setState({ transformDraft: null, activeSnapLines: [] });
    if (hadPreview) img.ctx.send([{ step: { type: 'cancelPreview' } }]);
    return;
  }
  img.transformMergePending = false;
  const commitSeq = ++img.transformCommitSeq;
  const layerId = finalStep.type === 'setLayerTransform' ? finalStep.layer : null;
  useImageStore.setState({
    transformDraft: null,
    activeSnapLines: [],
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
  if (hadDraft || useImageStore.getState().activeSnapLines.length > 0) {
    useImageStore.setState({ transformDraft: null, activeSnapLines: [] });
  }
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

/** 矢印キーや下部カプセルの `merge` 変形の編集操作を封印する（`seal`）。 */
export function sealLayerTransform(): void {
  const img = opened();
  if (!img || !img.transformMergePending) return;
  img.transformMergePending = false;
  img.ctx.send([{ step: { type: 'seal' } }]);
}

/** 矢印キーで選択レイヤーを 1px / ⇧10px 微調整する（`merge` で連続打鍵を 1 Undo 単位にまとめる）。 */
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

/** 下部カプセルの補間切替：設定を記憶し、既に `resizeNode` を持つ選択レイヤーなら即 1 操作更新する。 */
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
