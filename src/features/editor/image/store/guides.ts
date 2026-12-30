/**
 * セッションローカルのガイド線・ライブスナップ補助線・ガイドドラッグ制御（M27-1）。
 *
 * - `store/state.ts`・`store/runtime.ts`・`../../editorStore`・純粋スナップ計算 `../snap.ts`・
 *   永続設定 `../toolStore.ts` のみに依存する末端ドメインモジュール（循環 import ゼロ）。
 */

import { useEditorStore } from '../../editorStore';
import {
  collectSnapCandidates,
  type EditorGuide,
  isGridDisplayable,
  type SnapAxis,
  type SnapCandidateSet,
  type SnapGrid,
  type SnapGuideLine,
  type SnapTargets,
} from '../snap';
import { useToolStore } from '../toolStore';

import { live } from './runtime';
import { useImageStore } from './state';

export type { EditorGuide, SnapAxis, SnapGuideLine };

/** ドラッグ中のガイド作成／移動に対する Escape（ロールバック）・Delete（削除）フック。 */
export interface ActiveGuideDragHooks {
  cancel: () => void;
  remove?: () => void;
}

let nextGuideSeq = 1;
let activeGuideDrag: ActiveGuideDragHooks | null = null;

/** ドラッグ中にスナップを一時解除する修飾キー（⌘ または ⌃）が押されているか。 */
export function isSnapBypassed(e: { ctrlKey: boolean; metaKey: boolean }): boolean {
  return e.ctrlKey || e.metaKey;
}

/** 進行中のガイド作成／移動ドラッグのフックを登録し、解除関数を返す。 */
export function registerGuideDrag(hooks: ActiveGuideDragHooks): () => void {
  activeGuideDrag = hooks;
  return () => {
    if (activeGuideDrag === hooks) {
      activeGuideDrag = null;
    }
  };
}

/** ガイド作成または既存ガイド移動ドラッグが進行中か。 */
export function isGuideDragging(): boolean {
  return activeGuideDrag !== null;
}

/** 進行中のガイドドラッグをロールバック中止する（処理したら true）。 */
export function cancelActiveGuideDrag(): boolean {
  const hooks = activeGuideDrag;
  if (!hooks) return false;
  activeGuideDrag = null;
  hooks.cancel();
  return true;
}

/**
 * ガイドドラッグ中ならドラッグ対象ガイドを削除（新規作成中なら作成中止）し、
 * 非ドラッグ中で `selectedGuideId` が有効なら選択中ガイドのみを削除する（処理したら true）。
 */
export function deleteActiveGuideOrSelection(): boolean {
  const hooks = activeGuideDrag;
  if (hooks) {
    activeGuideDrag = null;
    if (hooks.remove) hooks.remove();
    else hooks.cancel();
    return true;
  }
  const selId = useImageStore.getState().selectedGuideId;
  if (selId === null) return false;
  const exists = useImageStore.getState().guides.some((g) => g.id === selId);
  if (!exists) {
    useImageStore.setState({ selectedGuideId: null });
    return false;
  }
  removeGuide(selId);
  return true;
}

/** 選択中ガイド ID を更新する（`null` で解除）。 */
export function selectGuide(id: string | null): void {
  if (useImageStore.getState().selectedGuideId !== id) {
    useImageStore.setState({ selectedGuideId: id });
  }
}

/** 新しいガイド線を追加し、採番した ID を返す。 */
export function addGuide(axis: SnapAxis, pos: number): string {
  const safePos = Number.isFinite(pos) ? pos : 0;
  const id = `guide-${nextGuideSeq++}`;
  const prev = useImageStore.getState().guides;
  useImageStore.setState({ guides: [...prev, { id, axis, pos: safePos }] });
  return id;
}

/** 指定 ID のガイド線位置（等倍画像座標）を更新する。 */
export function moveGuide(id: string, pos: number): void {
  if (!Number.isFinite(pos)) return;
  const prev = useImageStore.getState().guides;
  let changed = false;
  const next = prev.map((g) => {
    if (g.id !== id) return g;
    if (g.pos === pos) return g;
    changed = true;
    return { ...g, pos };
  });
  if (changed) useImageStore.setState({ guides: next });
}

/** 指定 ID のガイド線を削除する（選択中なら選択も解除）。 */
export function removeGuide(id: string): void {
  const st = useImageStore.getState();
  const next = st.guides.filter((g) => g.id !== id);
  const clearSel = st.selectedGuideId === id;
  if (next.length !== st.guides.length || clearSel) {
    useImageStore.setState({
      guides: next,
      selectedGuideId: clearSel ? null : st.selectedGuideId,
    });
  }
}

/** すべてのガイド線を消去する。 */
export function clearGuides(): void {
  const st = useImageStore.getState();
  if (st.guides.length > 0 || st.selectedGuideId !== null) {
    useImageStore.setState({ guides: [], selectedGuideId: null });
  }
}

/** ドラッグ中のライブスナップ補助線を更新する（内容が同一なら再描画を避ける）。 */
export function setActiveSnapLines(lines: readonly SnapGuideLine[]): void {
  const prev = useImageStore.getState().activeSnapLines;
  if (
    prev.length === lines.length &&
    prev.every((a, i) => {
      const b = lines[i];
      return (
        b !== undefined &&
        a.axis === b.axis &&
        a.pos === b.pos &&
        a.from === b.from &&
        a.to === b.to &&
        a.source === b.source
      );
    })
  ) {
    return;
  }
  useImageStore.setState({ activeSnapLines: [...lines] });
}

/** ドラッグ中のライブスナップ補助線を消去する。 */
export function clearActiveSnapLines(): void {
  if (useImageStore.getState().activeSnapLines.length > 0) {
    useImageStore.setState({ activeSnapLines: [] });
  }
}

/**
 * 現在のエディタ状態・ツール設定からスナップ候補集合と画像座標系しきい値を組み立てる。
 * スナップ無効・一時解除中・画像寸法未確定時は `null` を返す。
 */
export function resolveActiveSnapContext(options: {
  bypass: boolean;
  zoom: number;
  excludeLayerId?: number | null;
  excludeGuideId?: string | null;
  targetsOverride?: Partial<SnapTargets>;
  stageW?: number;
  stageH?: number;
}): { candidates: SnapCandidateSet; thresholdImagePx: number } | null {
  if (options.bypass) return null;
  const tools = useToolStore.getState();
  if (!tools.snapEnabled) return null;
  const img = useImageStore.getState();
  const fullWidth = img.view?.fullWidth ?? 0;
  const fullHeight = img.view?.fullHeight ?? 0;
  if (fullWidth <= 0 || fullHeight <= 0) return null;
  const safeZoom = Number.isFinite(options.zoom) && options.zoom > 0 ? options.zoom : 1;
  const thresholdImagePx = tools.snapThresholdPx / safeZoom;
  const snapTargets: SnapTargets = options.targetsOverride
    ? { ...tools.snapTargets, ...options.targetsOverride }
    : tools.snapTargets;
  const guides =
    options.excludeGuideId != null
      ? img.guides.filter((g) => g.id !== options.excludeGuideId)
      : img.guides;
  const ctrlStage = live()?.controller.stageSize;
  const stageW = options.stageW ?? ctrlStage?.w ?? 0;
  const stageH = options.stageH ?? ctrlStage?.h ?? 0;
  const grid: SnapGrid | null =
    tools.gridVisible && isGridDisplayable(tools.gridSize, safeZoom, stageW, stageH)
      ? { stepX: tools.gridSize, stepY: tools.gridSize }
      : null;
  const candidates = collectSnapCandidates({
    fullWidth,
    fullHeight,
    guides,
    guidesVisible: tools.guidesVisible,
    grid,
    layers: img.view?.layers ?? null,
    doc: useEditorStore.getState().doc,
    excludeLayerId: options.excludeLayerId ?? null,
    snapTargets,
    snapLayerBox: tools.snapLayerBox,
  });
  return { candidates, thresholdImagePx };
}
