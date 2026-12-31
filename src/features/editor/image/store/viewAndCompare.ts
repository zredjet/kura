/**
 * 画像エディタの比較表示・WB スポイト・ヒストグラム・スポイト・ビューポート操作。
 */

import { compareViewEdit, histogramEdit, sampleEdit } from '../../../../ipc/edit';
import { isIpcError } from '../../../../ipc/result';
import type { Point } from '../../../../lib/paint';
import { notify } from '../../../../stores/noticeStore';
import { findUnitForNode, parseBackboneUnits, unitDisplayName } from '../../backboneUnits';
import { applyWhiteBalancePick, useEditorStore } from '../../editorStore';
import { opName } from '../../opsCatalog';
import { useToolStore } from '../toolStore';

import { imageLifecycle } from './lifecycle';
import {
  clearNodeHistTimer,
  clearOutputHistTimer,
  getNodeHistInFlight,
  HIST_RETRY_MAX,
  HIST_RETRY_MS,
  type ImageRuntime,
  isCompareSeqCurrent,
  isNodeHistSeqCurrent,
  isOutputHistSeqCurrent,
  isSampleSeqCurrent,
  live,
  nextCompareSeq,
  nextNodeHistSeq,
  nextOutputHistSeq,
  nextSampleSeq,
  opened,
  setNodeHistInFlight,
  setNodeHistTimer,
  setOutputHistTimer,
} from './runtime';
import {
  HISTOGRAM_OPEN_KEY,
  type ImageCompareState,
  type ImageEditorState,
  t,
  useImageStore,
} from './state';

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
  const seq = nextCompareSeq();
  const vp = img.controller.viewport();
  const target =
    mode === 'original'
      ? ({ type: 'original' } as const)
      : ({ type: 'nodeInput', node: nodeId ?? 0 } as const);
  try {
    const res = await compareViewEdit(session, vp, target);
    if (live() !== img || !isCompareSeqCurrent(seq)) return;
    if (res.type === 'shown') {
      img.controller.setCompareView(res.view, vp);
    } else if (res.type === 'failed') {
      notify(res.problem.message);
      stopCompare();
    }
  } catch (error) {
    if (live() !== img || !isCompareSeqCurrent(seq)) return;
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
  nextCompareSeq();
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
  if (useImageStore.getState().maskPaintMode) imageLifecycle().stopMaskPaintMode();
  if (useImageStore.getState().selectionDraft) useImageStore.setState({ selectionDraft: null });
  if (useImageStore.getState().crop) imageLifecycle().cancelCrop();
  imageLifecycle().cancelLayerTransformDrag();
  imageLifecycle().sealLayerTransform();
  imageLifecycle().strokeCancel();
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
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

/** キャンバス上のクリック画素でグレー点スポイトを確定する（1 操作）。 */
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
  imageLifecycle().cancelGradientDrag();
  imageLifecycle().cancelRetouchStream();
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

/** 押している間だけのツール。 */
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

/**
 * 出力ヒストグラムをバックグラウンドで取り直す（M19 段 5・段 7 M3）。
 * 折りたたみ中は呼ばない。古い rev や別フレームの応答は捨て、supersede (`null`) 時は取得済みにせず自動再試行する。
 */
export async function requestHistogram(attempt = 0): Promise<void> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session) return;
  if (!useImageStore.getState().histogramOpen) return;
  clearOutputHistTimer();
  const frame = useImageStore.getState().frame;
  const n = nextOutputHistSeq();
  try {
    const got = await histogramEdit(session, frame);
    if (live() !== img || !isOutputHistSeqCurrent(n)) return;
    if (!got) {
      if (attempt < HIST_RETRY_MAX && useImageStore.getState().histogramOpen) {
        setOutputHistTimer(
          setTimeout(() => {
            setOutputHistTimer(null);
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
          }, HIST_RETRY_MS),
        );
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
  const inFlight = getNodeHistInFlight();
  if (
    attempt === 0 &&
    inFlight &&
    inFlight.rev === rev0 &&
    inFlight.frame === frame0 &&
    inFlight.node === node
  ) {
    return;
  }
  clearNodeHistTimer();
  const n = nextNodeHistSeq();
  setNodeHistInFlight({ rev: rev0, frame: frame0, node });
  try {
    const got = await histogramEdit(session, frame0, { type: 'nodeInput', node });
    if (live() !== img || !isNodeHistSeqCurrent(n)) return;
    setNodeHistInFlight(null);
    if (!got) {
      if (attempt < HIST_RETRY_MAX) {
        setNodeHistTimer(
          setTimeout(() => {
            setNodeHistTimer(null);
            if (live() !== img) return;
            if (useEditorStore.getState().selected !== node) return;
            void requestNodeHistogram(node, attempt + 1);
          }, HIST_RETRY_MS),
        );
      }
      return;
    }
    const now = useImageStore.getState();
    if (now.view?.rev !== got.rev || now.frame !== got.frame || got.node !== node) return;
    useImageStore.setState({ nodeHistogram: got });
  } catch {
    if (isNodeHistSeqCurrent(n)) setNodeHistInFlight(null);
  }
}

/**
 * スポイト：等倍の今の値の 1 画素を色にする（クリックのときだけ。画像の外は何もしない）。応答の順は保証されないので、
 * 最後にクリックした画素の応答だけを使う。
 */
export async function sampleAt(p: Point): Promise<void> {
  const img = opened();
  const session = img?.ctx.session();
  if (!img || !session || !img.controller.contains(p)) return;
  const n = nextSampleSeq();
  try {
    const got = await sampleEdit(session, useImageStore.getState().frame, p[0], p[1]);
    if (live() !== img || !isSampleSeqCurrent(n) || !got) return;
    useToolStore.getState().setColor({ rgba: [...got.rgba], index: got.index });
  } catch (error) {
    if (live() !== img || !isSampleSeqCurrent(n)) return;
    notify(t.sampleFailed(isIpcError(error) ? error.message : String(error)));
  }
}
