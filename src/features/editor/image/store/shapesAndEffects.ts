/**
 * 図形・ベクターペン・レイヤー効果のプレビューおよび編集操作。
 */

import type { EditPointDto, EditStepDto } from '../../../../ipc/edit';
import { notify } from '../../../../stores/noticeStore';
import { useEditorStore } from '../../editorStore';
import { type LayerEffectsParams, serializeLayerEffectsParams } from '../effectsParams';
import { findLayer, hasVectorCanvasTransform, isEffectivelyLocked } from '../layerTransform';
import { insertTargetAboveLayer, maskedSilhouetteEffectsState } from '../layerTree';
import {
  cloneShapeRenderParams,
  parseShapeRenderParams,
  serializeShapeRenderParams,
  shapeCanvasAnchor,
  type ShapeKindParam,
  type ShapeRenderParams,
  type VectorPathParam,
} from '../shapeParams';
import { defaultVectorGradientStops, type VectorFillParams } from '../textParams';
import { useToolStore } from '../toolStore';

import { closeFloatingEditor, openFloatingEditor } from './layers';
import { imageLifecycle } from './lifecycle';
import { type ImageRuntime, isRetouchGateActive, live, opened } from './runtime';
import {
  insertTargetGroupOffset,
  isMultiFrameImage,
  type ShapeCreateDraft,
  type ShapeHandleDraft,
  t,
  useImageStore,
  type VectorPenCreateDraft,
  type VectorPenHandleDraft,
  type VectorPenSelection,
} from './state';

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

export function flushShapePreview(img: ImageRuntime): void {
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

export function clearShapePreviewRuntime(img: ImageRuntime, sendCancelIfNeeded: boolean): void {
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

export function flushEffectsPreview(img: ImageRuntime): void {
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
  useImageStore.setState({ shapeCreateDraft: null, activeSnapLines: [] });
  return true;
}

/** 図形ドラッグ完了時に `Step::AddShapeLayer` を 1 Undo 単位で追加し、L4 `図形` タブを自動オープンする。 */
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
  useImageStore.setState({ shapeCreateDraft: null, activeSnapLines: [] });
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
  useImageStore.setState({ shapeHandleDraft: null, activeSnapLines: [] });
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

/** 選択中または指定の図形レイヤーを 1 Undo 単位で 3 次ベジェパスへ変換する（`Step::ConvertShapeToPath`）。 */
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
    imageLifecycle().selectTool('vectorPen');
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

/** 選択レイヤーの `layer.effects` ノードを 1 回の Undo で撤去する（`Step::RemoveLayerEffects`）。 */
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

/**
 * マスク付きレイヤーを 1 回の Undo で分離グループへ包み、作成された外殻グループを選択して
 * 効果タブのフォーカスを維持する（`Step::WrapMaskedLayerForEffects`）。
 */
export function wrapMaskedLayerForEffects(layerId: number): boolean {
  const img = opened();
  const es = useEditorStore.getState();
  if (!img || es.phase !== 'open') return false;
  let s = useImageStore.getState();
  if (s.mlBusy !== null || isMultiFrameImage(s.view, es.source)) return false;
  if (img.wrapInFlight?.layerId === layerId) return false;
  if (s.textEdit && !imageLifecycle().commitTextEdit()) return false;
  if (s.penCreateDraft) imageLifecycle().commitPenCreateDraft();
  s = useImageStore.getState();
  const layer = findLayer(s.view?.layers, layerId);
  if (!layer) return false;
  if (s.view?.layers && isEffectivelyLocked(s.view.layers, layer)) {
    notify(t.effects.lockedBlocked);
    return false;
  }
  const state = maskedSilhouetteEffectsState(s.view?.layers, layer);
  if (state?.kind !== 'eligible') return false;
  if (s.maskPaintMode?.node === layer.id) imageLifecycle().stopMaskPaintMode();
  if (s.nodeMaskOverlay?.node === layer.id) imageLifecycle().clearNodeMaskOverlay();
  cancelLayerEffectsPreview();
  sealLayerEffects();
  img.wrapInFlight = { layerId: layer.id, reqSeq: null };
  const ok = img.ctx.push(
    [
      {
        step: { type: 'wrapMaskedLayerForEffects', layer: layer.id },
        tag: { kind: 'wrapMaskedForEffects', layerId: layer.id, tab: 'effects' },
      },
    ],
    { selectCreated: true },
  );
  if (!ok) {
    img.wrapInFlight = null;
  }
  return ok;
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
