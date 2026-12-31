/**
 * 画像エディタの選択範囲操作・ノードマスクオーバーレイ表示・マスクブラシモード。
 */

import {
  type EditFixedRectDto,
  type EditMaskViewDto,
  type EditSelectionCombineDto,
  type EditSelectionDto,
  type EditSelectionOpDto,
  maskViewEdit,
  sampleEdit,
  selectionOpEdit,
} from '../../../../ipc/edit';
import { isIpcError } from '../../../../ipc/result';
import { type Brush, packPoints, type Point } from '../../../../lib/paint';
import { notify } from '../../../../stores/noticeStore';
import { useEditorStore } from '../../editorStore';
import { defaultParams, opSpec } from '../../opsCatalog';
import { type SelectBrushMode, useToolStore } from '../toolStore';

import { imageLifecycle } from './lifecycle';
import {
  enqueueSerial,
  enqueueSerialRaw,
  indexedNow,
  isNodeMaskSeqCurrent,
  isSampleSeqCurrent,
  live,
  nextNodeMaskSeq,
  nextSampleSeq,
  opened,
  outputSize,
} from './runtime';
import {
  hasDownstreamGeometryForMaskNode,
  type ImageEditorState,
  isMultiFrameImage,
  type SelectionDraft,
  t,
  useImageStore,
} from './state';

// ===== 選択範囲（M21 段 5：セッション外 SelectionState との直列化同期・適用の編集操作） =====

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
  // H2: 外部の選択操作（⌘D・図形選択・反転・全選択・Undo 等）が走ったら SAM ピンを同期クリアする
  if (op.type !== 'view') {
    imageLifecycle().resetSamState(false);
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

/** 現在のビューポートのレベルに合わせて選択マスクタイルを取り直す。 */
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

/** 色域選択：クリック画素の色を取得してから色域選択を実行する。 */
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
  const n = nextSampleSeq();
  try {
    const got = await sampleEdit(session, useImageStore.getState().frame, p[0], p[1]);
    if (live() !== img || !isSampleSeqCurrent(n) || !got) return null;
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
    if (live() !== img || !isSampleSeqCurrent(n)) return null;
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

/** 選択ブラシ（ブラシで選ぶ）の 1 ストロークを確定する。 */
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

/** 選択範囲の「整える」を確定する（1 操作）。 */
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

/** 選択範囲へマスク付き調整・効果を 1 操作で適用する（`at: null` で末尾、数値指定でメインチェーン単位位置へ挿入・追加した調整ノードを選択）。 */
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

/** 選択範囲を現在の描画色で塗る（1 操作）。 */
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

/** 選択範囲を消す（1 操作。透明化・自動アルファ昇格）。 */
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

/** 選択範囲で切り抜く（1 操作。単一整数矩形は `image.crop` 1 ノード）。 */
export function applySelectionCrop(): boolean {
  const img = opened();
  const sel = useImageStore.getState().selection;
  if (!img || !sel?.active || sel.empty) return false;
  return img.ctx.push([{ step: { type: 'applySelectionCrop' } }], {
    selectCreated: true,
    selectCreatedOp: 'image.crop',
  });
}

// ===== 確定済みマスクのキャンバスオーバーレイ・選択範囲復元・ブラシで修正・マスクを外す（M21 段 6） =====

/** 確定済みマスク付き操作のマスクタイルを `edit_mask_view` で取得し、キャンバスオーバーレイ表示へ反映する。 */
export async function requestNodeMaskOverlay(repId: number): Promise<EditMaskViewDto | null> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return null;
  if (isMultiFrameImage(useImageStore.getState().view, useEditorStore.getState().source)) {
    return null;
  }
  const seq = nextNodeMaskSeq();
  const vp = img.controller.viewport();
  const mainView = useImageStore.getState().view;
  const reqRev = mainView?.rev ?? null;
  const reqLevel = mainView?.level ?? null;
  try {
    const res = await maskViewEdit(session, repId, vp);
    if (live() !== img || !isNodeMaskSeqCurrent(seq)) return null;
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
    if (live() !== img || !isNodeMaskSeqCurrent(seq)) return null;
    notify(t.selection.maskViewFailed(isIpcError(error) ? error.message : String(error)));
    return null;
  }
}

/** 確定済みマスク付き操作のキャンバスオーバーレイ表示を切り替える（`［キャンバスにオーバーレイを表示］`）。 */
export function toggleNodeMaskOverlay(repId: number): void {
  const s = useImageStore.getState();
  if (s.mlBusy !== null) return;
  const es = useEditorStore.getState();
  if (isMultiFrameImage(s.view, es.source)) return;
  if (s.nodeMaskOverlay?.node === repId) {
    if (s.maskPaintMode?.node === repId) return;
    nextNodeMaskSeq();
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

/** 確定済みマスクのキャンバスオーバーレイ表示を消す（別操作への切替等）。 */
export function clearNodeMaskOverlay(): void {
  if (useImageStore.getState().maskPaintMode) stopMaskPaintMode();
  if (!useImageStore.getState().nodeMaskOverlay) return;
  nextNodeMaskSeq();
  useImageStore.setState({ nodeMaskOverlay: null });
}

/** 確定済みマスクのブラシ編集モード（`［ブラシで修正］`）を開始する。自動でキャンバスオーバーレイ表示を ON にする。 */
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
  if (s.crop) imageLifecycle().cancelCrop();
  if (s.freeTransform) imageLifecycle().cancelFreeTransform();
  if (s.perspective) imageLifecycle().cancelPerspective();
  if (s.whiteBalancePick) imageLifecycle().cancelWhiteBalancePick();
  if (s.selectionDraft) useImageStore.setState({ selectionDraft: null });
  imageLifecycle().cancelLayerTransformDrag();
  imageLifecycle().sealLayerTransform();
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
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

/** 確定済みマスクのブラシ編集モードを終了する（`［完了］`・`Esc`・別ツール選択・別操作選択・ノード削除時）。 */
export function stopMaskPaintMode(): boolean {
  const mode = useImageStore.getState().maskPaintMode;
  if (!mode) return false;
  const s = useImageStore.getState();
  const patch: Partial<ImageEditorState> = { maskPaintMode: null };
  if (s.selectionDraft?.kind === 'brush') patch.selectionDraft = null;
  if (!mode.hadNodeOverlay && s.nodeMaskOverlay?.node === mode.node) {
    nextNodeMaskSeq();
    patch.nodeMaskOverlay = null;
  }
  useImageStore.setState(patch);
  return true;
}

/** 確定済みマスクのブラシ編集ストロークを `Step::PaintNodeMask` 1 操作として送信する。 */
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

/** マスク付き調整ダイヤモンドのマスクと `layer.blend` を外し、調整ノードをメインチェーンへ昇格する（`Step::RemoveNodeMask` 1 操作）。 */
export function removeNodeMask(blendId: number): boolean {
  const img = opened();
  if (!img) return false;
  const s = useImageStore.getState();
  if (s.maskPaintMode?.node === blendId) stopMaskPaintMode();
  if (s.nodeMaskOverlay?.node === blendId) {
    nextNodeMaskSeq();
    useImageStore.setState({ nodeMaskOverlay: null });
  }
  return img.ctx.push([{ step: { type: 'removeNodeMask', node: blendId } }], {
    selectCreated: true,
  });
}
