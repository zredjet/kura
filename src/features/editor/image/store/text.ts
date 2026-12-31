/**
 * 画像エディタのテキストインライン編集・プレビュー・フォント解決・適用。
 */

import type { EditLayerSummaryDto, EditPointDto, EditStepDto } from '../../../../ipc/edit';
import type { LibraryFontDto } from '../../../../ipc/fonts';
import { notify } from '../../../../stores/noticeStore';
import { useEditorStore } from '../../editorStore';
import { ensureLibraryFonts, findLibraryFontByHash, useFontCatalogStore } from '../fontCatalog';
import {
  ancestorIsolatedGroupInfo,
  findLayer,
  isEffectivelyLocked,
  isEffectivelyVisible,
  layerBodyDims,
  layerBodyOffset,
} from '../layerTransform';
import { insertTargetAboveLayer } from '../layerTree';
import {
  cloneTextRenderParams,
  DEFAULT_TEXT_BOX_EXTENT,
  parseTextRenderParams,
  sameTextRenderParams,
  serializeTextRenderParams,
  TEXT_BOX_EXTENT_MAX,
  TEXT_BOX_EXTENT_MIN,
  type TextRenderParams,
} from '../textParams';
import { useToolStore } from '../toolStore';

import { imageLifecycle } from './lifecycle';
import { type ImageRuntime, isRetouchGateActive, live, opened } from './runtime';
import {
  insertTargetGroupOffset,
  isMultiFrameImage,
  t,
  type TextDragBoxState,
  type TextEditSession,
  useImageStore,
} from './state';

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

export function flushTextPreview(img: ImageRuntime): void {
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
  if (box === null && useImageStore.getState().activeSnapLines.length > 0) {
    useImageStore.setState({ textDragBox: null, activeSnapLines: [] });
  } else {
    useImageStore.setState({ textDragBox: box });
  }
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
  if (s.crop) imageLifecycle().cancelCrop();
  if (s.freeTransform) imageLifecycle().cancelFreeTransform();
  if (s.perspective) imageLifecycle().cancelPerspective();
  if (s.maskPaintMode) imageLifecycle().stopMaskPaintMode();
  if (s.whiteBalancePick) imageLifecycle().cancelWhiteBalancePick();
  if (s.compare) imageLifecycle().stopCompare();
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
 * 未確定本文・書式とともに `commitTextEdit()` で 1 操作確定し、`Escape` でセッション全体を安全に巻き戻せる契約を守る。
 */
export function commitTextBoxDrag(): void {
  const cur = useImageStore.getState().textEdit;
  if (useImageStore.getState().activeSnapLines.length > 0) {
    useImageStore.setState({ activeSnapLines: [] });
  }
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
  useImageStore.setState({ textEdit: restored, activeSnapLines: [] });
  if (!restored.isNew && restored.layerId !== null) {
    dispatchInlineTextPreview(restored);
  }
  return true;
}

/** インライン文字編集を確定する（新規空文字はゴミレイヤーを作らず破棄、新規非空は 1 操作 `addTextLayer`、既存は変更時のみ 1 操作 `updateTextLayer(step)`）。 */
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
  useImageStore.setState({ textEdit: null, textDragBox: null, activeSnapLines: [] });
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
 * 送出した操作チケット（`acked` 照合用）を返す（インライン編集中や未送出時は `null`）。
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

export function bumpTextEditSessionToken(): void {
  textEditSessionToken++;
}
