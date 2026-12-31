/**
 * 切り抜きセッション・ツール切替／グループ巡回・マスクオーバーレイトーン・フォーカス同期。
 */

import type { EditStepDto } from '../../../../ipc/edit';
import { notify } from '../../../../stores/noticeStore';
import { parseBackboneUnits } from '../../backboneUnits';
import { useEditorStore } from '../../editorStore';
import { opSpec, paramsOf } from '../../opsCatalog';
import { addSteps, commitStep } from '../../paramSend';
import { clampCrop, isFullCrop, nudgeCrop, readRect, sameRect } from '../crop';
import { ensureLibraryFonts } from '../fontCatalog';
import {
  type EditorTool,
  groupOfSelectionTool,
  isRetouchTool,
  isSelectionTool,
  isShapeTool,
  isVectorTool,
  nextShapeTool,
  nextToolInGroup,
  RETOUCH_TEXTURE_TOOLS,
  RETOUCH_TONE_TOOLS,
  type SelectionToolGroup,
  useToolStore,
} from '../toolStore';
import type { Rect } from '../viewMath';

import { startFreeTransform } from './freeTransform';
import { imageLifecycle } from './lifecycle';
import { startPerspective } from './perspectiveAndLiquify';
import { live, opened, outputSize } from './runtime';
import {
  canUseEraser,
  defaultBrushFor,
  eraserUnavailableReason,
  hasDownstreamGeometryForNode,
  isGrayFormat,
  isMultiFrameImage,
  type MaskOverlayTone,
  t,
  targetPixelFormat,
  useImageStore,
} from './state';

// ===== 切り抜き =====

/**
 * 切り抜きのツールを選ぶ：選んだ切り抜き（なければ最後の切り抜き）を修正する。なければ末尾に足す枠。修正する切り抜きの後ろに有効な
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
  if (useImageStore.getState().freeTransform) imageLifecycle().cancelFreeTransform();
  if (useImageStore.getState().perspective) imageLifecycle().cancelPerspective();
  if (useImageStore.getState().maskPaintMode) imageLifecycle().stopMaskPaintMode();
  if (useImageStore.getState().selectionDraft) useImageStore.setState({ selectionDraft: null });
  imageLifecycle().cancelLayerTransformDrag();
  imageLifecycle().sealLayerTransform();
  if (useImageStore.getState().compare) imageLifecycle().stopCompare();
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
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

/** 切り抜きを終える（仮の値を捨て、ツールを戻す）。`steps` があれば続けて送る。 */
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

/** 切り抜きをやめる（esc・ほかのツール・ほかの編集操作）。 */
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

/** ツールを選ぶ（切り抜きは枠を出す。ほかのツールを選んだら切り抜き・WB スポイト・仮選択・変形・進行中描画／グラデをやめる）。 */
export function selectTool(tool: EditorTool): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) {
    if (s.mlBusy.kind === 'selectSam' && tool !== 'sam') {
      imageLifecycle().resetSamState(true);
    }
    return;
  }
  const es = useEditorStore.getState();
  const multiFrame = isMultiFrameImage(s.view, es.source);
  const targetFmt = targetPixelFormat(s.view, s.selectedLayerId);
  const indexed = targetFmt === 'indexed8';
  if (tool === 'sam' && es.recipe !== null) {
    notify(t.ml.samDisabledRecipeMode);
    return;
  }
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
  if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
  if (s.whiteBalancePick) imageLifecycle().cancelWhiteBalancePick();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (s.textDragBox) useImageStore.setState({ textDragBox: null });
  if (s.textEdit && tool !== 'text' && !imageLifecycle().commitTextEdit()) return;
  if (s.shapeCreateDraft) useImageStore.setState({ shapeCreateDraft: null });
  if (s.shapeHandleDraft) imageLifecycle().cancelShapeHandleDrag();
  if (s.penHandleDraft) imageLifecycle().cancelPenHandleDrag();
  if (s.penCreateDraft && tool !== 'vectorPen') imageLifecycle().commitPenCreateDraft();
  if (s.penSelection && tool !== 'vectorPen') useImageStore.setState({ penSelection: null });
  imageLifecycle().cancelLayerShapePreview();
  imageLifecycle().sealLayerShape();
  imageLifecycle().cancelLayerEffectsPreview();
  imageLifecycle().sealLayerEffects();
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
  imageLifecycle().cancelLayerTransformDrag();
  imageLifecycle().sealLayerTransform();
  if (useImageStore.getState().sourcePickMode) {
    useImageStore.setState({ sourcePickMode: false });
  }
  if (useImageStore.getState().activeSnapLines.length > 0) {
    useImageStore.setState({ activeSnapLines: [] });
  }
  if (useImageStore.getState().selectedGuideId !== null) {
    useImageStore.setState({ selectedGuideId: null });
  }
  if (tool !== 'sam') {
    imageLifecycle().resetSamState(true);
  }
  if (tool === 'freeTransform') {
    startFreeTransform('free');
    return;
  }
  if (tool === 'warp') {
    startFreeTransform('warp');
    return;
  }
  imageLifecycle().cancelFreeTransform();
  if (tool === 'perspective') {
    if (s.crop) cancelCrop();
    startPerspective();
    return;
  }
  imageLifecycle().cancelPerspective();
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
  // ブラシで選ぶへ入ったらオーバーレイ表示を自動 ON、別のツールへ出たら自動 ON 分だけ OFF へ戻す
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

/** 左ツールレールのブラシグループを選ぶ（`B` で直近、`⇧B` で 柔らかいブラシ ⇔ ペン切替）。 */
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

/** 左ツールレールの図形・パスグループの図形 7 種を選ぶ（`U` で直近図形、`⇧U` で 7 種巡回。M25 段 5）。 */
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

/** 左ツールレールの修正ブラシグループ（`R`/`⇧R`：質感 3 種、`O`/`⇧O`：明暗・彩度 3 種）を選ぶ。 */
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

/** 左ツールレールの選択グループを選ぶ（`cycle` が真なら組内の次のツールへ回す：⇧M・⇧L・⇧W）。 */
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
  let next = cycle
    ? nextToolInGroup(
        group,
        currentGroup === group ? (tools.tool as typeof remembered) : remembered,
      )
    : remembered;
  if (es.recipe !== null && next === 'sam') {
    next = cycle ? nextToolInGroup(group, next) : 'selectWand';
  }
  if (es.phase === 'open') selectTool(next);
  else tools.setTool(next);
}

/** オーバーレイ表示（Q）を切り替える（手動切替なので自動戻しフラグは外す）。 */
export function toggleMaskOverlay(): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) return;
  useImageStore.setState({ maskOverlay: !s.maskOverlay, maskOverlayAuto: false });
}

/** オーバーレイ表示の色調（半透明赤 `--mask-overlay` ⇔ 無彩色暗幕 `--mask-overlay-scrim`）を切り替える。 */
export function toggleMaskOverlayTone(): void {
  const s = useImageStore.getState();
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) return;
  useImageStore.setState({ maskOverlayTone: s.maskOverlayTone === 'red' ? 'scrim' : 'red' });
}

/** オーバーレイ表示の色調を設定する。 */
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
