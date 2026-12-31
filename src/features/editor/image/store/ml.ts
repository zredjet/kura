/**
 * 画像エディタの ML 操作（自動選択・背景削除・マスク再生成）およびキャンバストースト。
 */

import {
  cancelMlEdit,
  type EditLayerSummaryDto,
  type EditLayerTreeDto,
  type EditMlGeneratorDto,
  type EditMlRemoveBgTargetDto,
  type EditSamPointDto,
  type EditSelectionCombineDto,
  type EditSelectionDto,
  mlInpaintEdit,
  mlRegenerateMaskEdit,
  mlRegeneratePatchEdit,
  mlRemoveBackgroundEdit,
  mlSamEndEdit,
  mlSamSelectEdit,
  mlSelectEdit,
} from '../../../../ipc/edit';
import { isIpcError } from '../../../../ipc/result';
import { notify } from '../../../../stores/noticeStore';
import { useSettingsStore } from '../../../../stores/settingsStore';
import { type EditorDoc, useEditorStore, whenEditorSettled } from '../../editorStore';
import { findLayer, isEffectivelyLocked } from '../layerTransform';
import { useToolStore } from '../toolStore';

import { cancelLayerBlend } from './layers';
import { imageLifecycle } from './lifecycle';
import { cancelLiquifyStream } from './perspectiveAndLiquify';
import { enqueueSerial, type ImageRuntime, live, opened } from './runtime';
import { cancelSelectionRefine } from './selection';
import {
  isMultiFrameImage,
  type MlBusyKind,
  type RemoveBackgroundDecision,
  SAM_MAX_POINTS,
  type SamPoint,
  type StageToastAction,
  t,
  useImageStore,
} from './state';

// ===== M26 機械学習：被写体・人物選択、非破壊「背景を削除」、マスク作り直し（段 4） =====

let stageToastSeq = 0;

const STAGE_TOAST_MS = 4500;
const STAGE_TOAST_ACTION_MS = 10000;

/** キャンバス上の案内トーストを表示する（未検出・エラー等。L4・カプセル非重畳）。 */
export function showStageToast(
  message: string,
  tone: 'info' | 'warn' = 'info',
  action?: StageToastAction,
): void {
  const img = live();
  if (img?.stageToastTimer) {
    clearTimeout(img.stageToastTimer);
    img.stageToastTimer = null;
  }
  const id = ++stageToastSeq;
  useImageStore.setState({ stageToast: { id, message, tone, ...(action ? { action } : {}) } });
  if (img) {
    img.stageToastTimer = setTimeout(
      () => {
        img.stageToastTimer = null;
        if (useImageStore.getState().stageToast?.id === id) {
          useImageStore.setState({ stageToast: null });
        }
      },
      action ? STAGE_TOAST_ACTION_MS : STAGE_TOAST_MS,
    );
  }
}

function showMlProblemToast(code: string, message: string): void {
  if (code === 'ModelUnavailable') {
    showStageToast(message, 'warn', {
      label: t.ml.openModelsSettings,
      onClick: () => {
        dismissStageToast();
        useSettingsStore.getState().show('models');
      },
    });
    return;
  }
  showStageToast(message, 'warn');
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
  if (generator === 'coreml.birefnet/1') return t.ml.originBiRefNet;
  if (generator === 'coreml.sam2/1') return t.ml.originSam;
  return null;
}

/** ML 修復パッチ生成元の利用者向け日本語ラベル（該当外なら null）。 */
export function mlPatchOriginLabel(generator: string | null | undefined): string | null {
  if (generator === 'coreml.lama/1') return t.ml.originLama;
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
  generator?: EditMlGeneratorDto;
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
  const expectedGen = args.generator ?? 'vision.foreground/1';
  const applied = Boolean(layer.hasMask && layer.mlMaskGenerator === expectedGen);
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
function prepareForMlOperation(img: ImageRuntime, keepSamPoints = false): boolean {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return false;
  if (s.compare !== null && s.compare.source !== 'wbPick') return false;
  if (img.finishingRetouch !== null) return false;
  if (!keepSamPoints) {
    resetSamState(false);
  }
  if (s.textEdit !== null && !imageLifecycle().commitTextEdit()) return false;
  if (s.penCreateDraft !== null) imageLifecycle().commitPenCreateDraft();
  if (s.crop) imageLifecycle().cancelCrop();
  if (s.freeTransform) imageLifecycle().cancelFreeTransform();
  if (s.perspective) imageLifecycle().cancelPerspective();
  if (s.whiteBalancePick) imageLifecycle().cancelWhiteBalancePick();
  if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (s.textDragBox) useImageStore.setState({ textDragBox: null });
  if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
  if (s.shapeHandleDraft) imageLifecycle().cancelShapeHandleDrag();
  if (s.penHandleDraft) imageLifecycle().cancelPenHandleDrag();
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
  cancelLiquifyStream();
  imageLifecycle().cancelLayerTransformDrag();
  imageLifecycle().sealLayerTransform();
  cancelLayerBlend();
  imageLifecycle().sealLayerBlend();
  imageLifecycle().cancelLayerTextPreview();
  imageLifecycle().sealLayerText();
  imageLifecycle().cancelLayerShapePreview();
  imageLifecycle().sealLayerShape();
  imageLifecycle().cancelLayerEffectsPreview();
  imageLifecycle().sealLayerEffects();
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
  const kind: MlBusyKind =
    generator === 'vision.person/1'
      ? 'selectPerson'
      : generator === 'coreml.birefnet/1'
        ? 'selectBiRefNet'
        : 'selectForeground';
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
          const fallback =
            generator === 'vision.person/1'
              ? t.ml.emptyPerson
              : generator === 'coreml.birefnet/1'
                ? t.ml.emptyBiRefNet
                : t.ml.emptySubject;
          showStageToast(res.message || fallback, 'info');
          return null;
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return null;
        }
        showMlProblemToast(res.problem.code, res.problem.message);
        return null;
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      if (isIpcError(error, 'ModelUnavailable')) {
        showMlProblemToast(error.code, error.message);
      } else {
        showStageToast(t.ml.failed(isIpcError(error) ? error.message : String(error)), 'warn');
      }
    }
    return null;
  } finally {
    endMl(img, seq);
  }
}

/** 機械学習で背景を非破壊マスクとして 1 手で削除する（`edit_ml_remove_background`）。 */
export async function runMlRemoveBackground(
  explicitTarget?: EditMlRemoveBgTargetDto,
  generator: EditMlGeneratorDto = 'vision.foreground/1',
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
        generator,
      })
    : resolveCurrentRemoveBackgroundTarget();
  if (!decision.ok) {
    showStageToast(decision.reason, 'warn');
    return false;
  }
  const target = decision.target;
  if (!prepareForMlOperation(img)) return false;
  const busyKind: MlBusyKind =
    generator === 'coreml.birefnet/1' ? 'removeBackgroundBiRefNet' : 'removeBackground';
  const seq = beginMl(img, busyKind, session);
  try {
    await whenEditorSettled();
    if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
    return await enqueueSerial(
      img,
      async () => {
        if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
        const vp = img.controller.viewport();
        const res =
          generator === 'vision.foreground/1'
            ? await mlRemoveBackgroundEdit(session, target, vp)
            : await mlRemoveBackgroundEdit(session, target, vp, generator);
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
          showStageToast(
            res.message ||
              (generator === 'coreml.birefnet/1' ? t.ml.emptyBiRefNet : t.ml.emptySubject),
            'info',
          );
          return false;
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return false;
        }
        showMlProblemToast(res.problem.code, res.problem.message);
        return false;
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      if (isIpcError(error, 'ModelUnavailable')) {
        showMlProblemToast(error.code, error.message);
      } else {
        showStageToast(t.ml.failed(isIpcError(error) ? error.message : String(error)), 'warn');
      }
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
            layer.mlMaskGenerator === 'vision.person/1'
              ? t.ml.emptyPerson
              : layer.mlMaskGenerator === 'coreml.birefnet/1'
                ? t.ml.emptyBiRefNet
                : layer.mlMaskGenerator === 'coreml.sam2/1'
                  ? t.ml.emptySam
                  : t.ml.emptySubject;
          showStageToast(res.message || fallback, 'info');
          return false;
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return false;
        }
        showMlProblemToast(res.problem.code, res.problem.message);
        return false;
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      if (isIpcError(error, 'ModelUnavailable')) {
        showMlProblemToast(error.code, error.message);
      } else {
        showStageToast(t.ml.failed(isIpcError(error) ? error.message : String(error)), 'warn');
      }
    }
    return false;
  } finally {
    endMl(img, seq);
  }
}

type SamSelectRunResult = { ok: true; selection: EditSelectionDto } | { ok: false };

async function endSamSession(restoreBase: boolean): Promise<EditSelectionDto | null> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return null;
  img.samSessionActive = false;
  return enqueueSerial(
    img,
    async () => {
      if (live() !== img) return null;
      const vp = img.controller.viewport();
      try {
        const sel = await mlSamEndEdit(session, restoreBase, vp);
        if (live() !== img) return null;
        img.lastSelectionScale = vp.scale;
        useImageStore.setState({ selection: sel, colorRangeLive: false });
        return sel;
      } catch {
        return null;
      }
    },
    true,
  );
}

async function runMlSamSelectInternal(
  points: readonly SamPoint[],
  combineOverride?: EditSelectionCombineDto,
): Promise<SamSelectRunResult> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return { ok: false };
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return { ok: false };
  if (es.recipe !== null) {
    showStageToast(t.ml.samDisabledRecipeMode, 'info');
    return { ok: false };
  }
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.selection.framesUnavailable);
    return { ok: false };
  }
  if (points.length === 0) return { ok: false };
  if (points.length > SAM_MAX_POINTS) {
    showStageToast(t.ml.samMaxPointsHint, 'info');
    return { ok: false };
  }
  if (!prepareForMlOperation(img, true)) return { ok: false };
  const combine = combineOverride ?? useToolStore.getState().selectionCombine;
  const wirePoints: EditSamPointDto[] = points.map((p) => ({
    x: p.x,
    y: p.y,
    positive: p.positive,
  }));
  const seq = beginMl(img, 'selectSam', session);
  try {
    await whenEditorSettled();
    if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) {
      return { ok: false };
    }
    return await enqueueSerial(
      img,
      async (): Promise<SamSelectRunResult> => {
        if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) {
          return { ok: false };
        }
        const vp = img.controller.viewport();
        const res = await mlSamSelectEdit(session, wirePoints, combine, vp, seq);
        if (live() !== img || img.mlSeq !== seq) return { ok: false };
        if (res.type === 'applied') {
          img.samSessionActive = true;
          img.lastSelectionScale = vp.scale;
          useImageStore.setState({ selection: res.selection, colorRangeLive: false });
          return { ok: true, selection: res.selection };
        }
        if (res.type === 'empty') {
          showStageToast(res.message || t.ml.emptySam, 'info');
          return { ok: false };
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return { ok: false };
        }
        showMlProblemToast(res.problem.code, res.problem.message);
        return { ok: false };
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      if (isIpcError(error, 'ModelUnavailable')) {
        showMlProblemToast(error.code, error.message);
      } else {
        showStageToast(t.ml.samFailed(isIpcError(error) ? error.message : String(error)), 'warn');
      }
    }
    return { ok: false };
  } finally {
    endMl(img, seq);
  }
}

/** Core ML SAM 2.1 tiny で指定点群から選択範囲を生成する（`edit_ml_sam_select`。M32b-3）。 */
export async function runMlSamSelect(
  points: readonly SamPoint[],
  combineOverride?: EditSelectionCombineDto,
): Promise<EditSelectionDto | null> {
  const res = await runMlSamSelectInternal(points, combineOverride);
  return res.ok ? res.selection : null;
}

/** SAM 2.1 クリック選択へ正例（+）または負例（−）の 1 点を追加し、即座に推論を実行する（最大 14 点）。 */
export async function addSamPoint(
  x: number,
  y: number,
  positive: boolean,
): Promise<EditSelectionDto | null> {
  const img = opened();
  const es = useEditorStore.getState();
  const s = useImageStore.getState();
  if (!img || es.phase !== 'open') return null;
  if (s.mlBusy !== null || es.mlBusy) return null;
  if (es.recipe !== null) {
    showStageToast(t.ml.samDisabledRecipeMode, 'info');
    return null;
  }
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.selection.framesUnavailable);
    return null;
  }
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  const prevPoints = s.samPoints;
  if (prevPoints.length >= SAM_MAX_POINTS) {
    showStageToast(t.ml.samMaxPointsHint, 'info');
    return null;
  }
  const nextPoint: SamPoint = {
    x: Math.round(x * 10) / 10,
    y: Math.round(y * 10) / 10,
    positive,
  };
  const nextPoints = [...prevPoints, nextPoint];
  useImageStore.setState({ samPoints: nextPoints });
  const res = await runMlSamSelectInternal(nextPoints);
  // H2: 失敗・中止・追い越し・未検出・前処理中止など全非適用ケースで適用済みスナップショットへロールバック
  if (!res.ok && useImageStore.getState().samPoints === nextPoints) {
    useImageStore.setState({ samPoints: prevPoints });
  }
  return res.ok ? res.selection : null;
}

/** SAM 2.1 の既存指定点 `index` を削除し、残り点があれば再推論・0 点になれば基準選択 `S0` を復元する（H1/H2）。 */
export async function removeSamPoint(index: number): Promise<void> {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return;
  const prevPoints = s.samPoints;
  if (index < 0 || index >= prevPoints.length) return;
  const nextPoints = prevPoints.filter((_, i) => i !== index);
  useImageStore.setState({ samPoints: nextPoints });
  if (nextPoints.length > 0) {
    const res = await runMlSamSelectInternal(nextPoints);
    if (!res.ok && useImageStore.getState().samPoints === nextPoints) {
      useImageStore.setState({ samPoints: prevPoints });
    }
  } else {
    await endSamSession(true);
  }
}

/** SAM 2.1 の最後に追加した指定点を 1 点取り消す（`［1点戻す］`）。 */
export async function undoSamPoint(): Promise<void> {
  const pts = useImageStore.getState().samPoints;
  if (pts.length === 0) return;
  await removeSamPoint(pts.length - 1);
}

/** SAM 2.1 の指定点一覧をすべて消去し、開始前の基準選択 `S0` を復元する（`［点をクリア］`・`Esc`。H1）。 */
export function clearSamPoints(): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return;
  const hadPoints = s.samPoints.length > 0;
  if (hadPoints) {
    useImageStore.setState({ samPoints: [] });
  }
  const img = live();
  if (hadPoints || img?.samSessionActive) {
    void endSamSession(true);
  }
}

/** SAM 2.1 の選択範囲を確定し、一時ピンを消去して `sam` 道具から抜ける（マーチングアンツ選択はそのまま保持。H1）。 */
export function confirmSamSelection(): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return;
  if (s.samPoints.length > 0) {
    useImageStore.setState({ samPoints: [] });
  }
  const img = live();
  if (img?.samSessionActive) {
    void endSamSession(false);
  }
  if (useToolStore.getState().tool === 'sam') {
    imageLifecycle().selectTool('selectRect');
  }
}

/** SAM 2.1 の一時指定点と実行中推論を安全に掃除する（ツール切替・Undo/Redo・外部選択・セッション閉鎖向け。H1/H2）。 */
export function resetSamState(notifyBackend = true): void {
  const img = live();
  const s = useImageStore.getState();
  if (s.mlBusy?.kind === 'selectSam') {
    cancelMlOperation();
  }
  if (s.samPoints.length > 0) {
    useImageStore.setState({ samPoints: [] });
  }
  if (img?.samSessionActive) {
    if (notifyBackend) {
      void endSamSession(false);
    } else {
      img.samSessionActive = false;
    }
  }
}

/** 選択範囲を Core ML LaMa512 で内容に応じて修復し、非破壊パッチレイヤーを重ねる（`edit_ml_inpaint`）。 */
export async function runMlInpaint(): Promise<boolean> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return false;
  const es = useEditorStore.getState();
  const s = useImageStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return false;
  if (es.recipe !== null) {
    showStageToast(t.ml.inpaintDisabledRecipeMode, 'info');
    return false;
  }
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.ml.inpaintDisabledMultiFrame);
    return false;
  }
  if (!s.selection?.active) {
    showStageToast(t.ml.inpaintDisabledNoSelection, 'info');
    return false;
  }
  if (!prepareForMlOperation(img)) return false;
  const seq = beginMl(img, 'inpaint', session);
  try {
    await whenEditorSettled();
    if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
    return await enqueueSerial(
      img,
      async () => {
        if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
        const vp = img.controller.viewport();
        const res = await mlInpaintEdit(session, vp, seq);
        if (live() !== img || img.mlSeq !== seq) return false;
        if (res.type === 'applied') {
          useImageStore.setState({ rightTab: 'layers' });
          img.ctx.applyExternalResult(res.result, vp, { selectCreated: true });
          return true;
        }
        if (res.type === 'empty') {
          showStageToast(res.message || t.ml.emptyInpaint, 'info');
          return false;
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return false;
        }
        showMlProblemToast(res.problem.code, res.problem.message);
        return false;
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      if (isIpcError(error, 'ModelUnavailable')) {
        showMlProblemToast(error.code, error.message);
      } else {
        showStageToast(
          t.ml.inpaintFailed(isIpcError(error) ? error.message : String(error)),
          'warn',
        );
      }
    }
    return false;
  } finally {
    endMl(img, seq);
  }
}

/** 上流変更で古くなった Core ML LaMa512 修復パッチを 1 手で作り直す（`edit_ml_regenerate_patch`）。 */
export async function runMlRegeneratePatch(layerId: number): Promise<boolean> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return false;
  const es = useEditorStore.getState();
  const s = useImageStore.getState();
  if (s.mlBusy !== null || es.mlBusy) return false;
  if (es.recipe !== null) {
    showStageToast(t.ml.inpaintDisabledRecipeMode, 'info');
    return false;
  }
  if (isMultiFrameImage(s.view, es.source)) {
    notify(t.ml.inpaintDisabledMultiFrame);
    return false;
  }
  const layers = s.view?.layers;
  const layer = findLayer(layers, layerId);
  if (!layer || layer.mlPatchGenerator !== 'coreml.lama/1') return false;
  if (layer.locked || (layers && isEffectivelyLocked(layers, layer))) {
    showStageToast(t.ml.patchLocked, 'warn');
    return false;
  }
  if (!prepareForMlOperation(img)) return false;
  const seq = beginMl(img, 'regeneratePatch', session);
  try {
    await whenEditorSettled();
    if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
    return await enqueueSerial(
      img,
      async () => {
        if (live() !== img || img.mlSeq !== seq || img.mlCanceledSeq === seq) return false;
        const vp = img.controller.viewport();
        const res = await mlRegeneratePatchEdit(session, layerId, vp, seq);
        if (live() !== img || img.mlSeq !== seq) return false;
        if (res.type === 'applied') {
          img.ctx.applyExternalResult(res.result, vp);
          return true;
        }
        if (res.type === 'empty') {
          showStageToast(res.message || t.ml.emptyInpaint, 'info');
          return false;
        }
        if (res.type === 'canceled' || res.type === 'superseded') {
          return false;
        }
        showMlProblemToast(res.problem.code, res.problem.message);
        return false;
      },
      true,
    );
  } catch (error) {
    if (live() === img && img.mlSeq === seq) {
      if (isIpcError(error, 'ModelUnavailable')) {
        showMlProblemToast(error.code, error.message);
      } else {
        showStageToast(
          t.ml.regeneratePatchFailed(isIpcError(error) ? error.message : String(error)),
          'warn',
        );
      }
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
    if (busy.kind === 'inpaint' || busy.kind === 'regeneratePatch' || busy.kind === 'selectSam') {
      void cancelMlEdit(busy.session, busy.seq).catch(() => undefined);
    } else {
      void cancelMlEdit(busy.session).catch(() => undefined);
    }
  }
  return true;
}
