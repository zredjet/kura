/**
 * セッションローカルのガイド線・ライブスナップ補助線操作（M27-1）。
 *
 * - `store/state.ts` と純粋スナップ計算 `../snap.ts`・永続設定 `../toolStore.ts` のみに依存する
 *   末端ドメインモジュール（循環 import ゼロ）。
 */

import {
  collectSnapCandidates,
  type EditorGuide,
  type SnapAxis,
  type SnapCandidateSet,
  type SnapGrid,
  type SnapGuideLine,
  type SnapTargets,
} from '../snap';
import { useToolStore } from '../toolStore';

import { useImageStore } from './state';

export type { EditorGuide, SnapAxis, SnapGuideLine };

let nextGuideSeq = 1;

/** ドラッグ中にスナップを一時解除する修飾キー（⌘ または ⌃）が押されているか。 */
export function isSnapBypassed(e: { ctrlKey: boolean; metaKey: boolean }): boolean {
  return e.ctrlKey || e.metaKey;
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

/** 指定 ID のガイド線を削除する。 */
export function removeGuide(id: string): void {
  const prev = useImageStore.getState().guides;
  const next = prev.filter((g) => g.id !== id);
  if (next.length !== prev.length) {
    useImageStore.setState({ guides: next });
  }
}

/** すべてのガイド線を消去する。 */
export function clearGuides(): void {
  if (useImageStore.getState().guides.length > 0) {
    useImageStore.setState({ guides: [] });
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
  const grid: SnapGrid | null = tools.gridVisible
    ? { stepX: tools.gridSize, stepY: tools.gridSize }
    : null;
  const candidates = collectSnapCandidates({
    fullWidth,
    fullHeight,
    guides,
    guidesVisible: tools.guidesVisible,
    grid,
    layers: img.view?.layers ?? null,
    excludeLayerId: options.excludeLayerId ?? null,
    snapTargets,
    snapLayerBox: tools.snapLayerBox,
  });
  return { candidates, thresholdImagePx };
}
