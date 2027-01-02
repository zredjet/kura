/**
 * モーダルシート・オーバーレイ・エディタ・シアターの開閉判定（ストア状態＋DOM の二重ガード）。
 *
 * 遅延ロード（`<Suspense>`）や React コミット前の瞬間でも背後へのキー・メニュー・ドラッグ漏洩を防ぐため、
 * `useLibraryKeys`・`usePlayerKeys`・`useDownloadsShortcut`・`useFileDrop`・`appMenu` で共有する。
 */

import { useCreditsSheetStore } from '../features/credits/creditsSheetStore';
import { useEditorStore } from '../features/editor/editorStore';
import { useExportSheetStore } from '../features/export/exportSheetStore';
import { usePngSequenceStore } from '../features/export/pngSequenceStore';
import { useFontCompareStore } from '../features/fontCompare/fontCompareStore';
import { useNearDupStore } from '../features/nearDup/nearDupStore';
import { usePlayerStore } from '../features/player/playerStore';
import { usePresetSheetStore } from '../features/projects/presetSheetStore';
import { useProjectSyncStore } from '../features/projects/projectSyncStore';
import { useApplyStore } from '../features/recipes/applyStore';
import { useMergeStore } from '../features/recipes/mergeStore';
import { useResultStore } from '../features/recipes/resultStore';
import { useTagDialogStore } from '../features/tags/tagDialogStore';
import { useTriageStore } from '../features/triage/triageStore';
import { useImportStore } from '../stores/importStore';
import { useSearchStore } from '../stores/searchStore';
import { useSettingsStore } from '../stores/settingsStore';

function hasDom(selector: string): boolean {
  return typeof document !== 'undefined' && document.querySelector(selector) !== null;
}

/** いずれかのモーダルシート・パレット・ダイアログが開いているか（遅延ロード中含む）。 */
export function isModalSheetOpen(): boolean {
  return (
    useSearchStore.getState().open ||
    useSettingsStore.getState().open ||
    useImportStore.getState().phase !== 'idle' ||
    useApplyStore.getState().phase !== 'closed' ||
    useMergeStore.getState().phase !== 'closed' ||
    useResultStore.getState().job !== null ||
    useExportSheetStore.getState().entries !== null ||
    usePngSequenceStore.getState().itemId !== null ||
    usePresetSheetStore.getState().project !== null ||
    useProjectSyncStore.getState().projectId !== null ||
    useCreditsSheetStore.getState().scope !== null ||
    useTagDialogStore.getState().tagId !== null ||
    hasDom('[data-sheet]')
  );
}

/** トリアージ・フォント比較・類似整理のいずれかが開いているか（遅延ロード中含む）。 */
export function isTopOverlayOpen(): boolean {
  return (
    useTriageStore.getState().open ||
    useFontCompareStore.getState().open ||
    useNearDupStore.getState().open ||
    hasDom('[data-triage], [data-font-compare], [data-near-dup]')
  );
}

/** フォント比較または類似整理が開いているか（一覧メニューやドラッグ取り込みの遮断用）。 */
export function isNearDupOrFontCompareOpen(): boolean {
  return (
    useFontCompareStore.getState().open ||
    useNearDupStore.getState().open ||
    hasDom('[data-font-compare], [data-near-dup]')
  );
}

/** エディタが開いているか（opening / waiting / error 含む）。 */
export function isEditorOpen(): boolean {
  return useEditorStore.getState().phase !== 'closed' || hasDom('[data-editor]');
}

/** シアターが開いているか（ミニバーは除外）。 */
export function isTheaterOpen(): boolean {
  const player = usePlayerStore.getState();
  return (player.active && player.mode === 'theater') || hasDom('[data-theater]');
}

/** ライブラリ画面のキーボード操作を抑止すべき上位層があるか。 */
export function isLibraryKeysBlocked(): boolean {
  return (
    isEditorOpen() ||
    isTopOverlayOpen() ||
    isTheaterOpen() ||
    isModalSheetOpen() ||
    hasDom('[role="menu"], [data-popover]')
  );
}

/** シアターのキーボード操作を抑止すべき上位層があるか。 */
export function isPlayerKeysBlocked(): boolean {
  return (
    isEditorOpen() ||
    isTopOverlayOpen() ||
    isModalSheetOpen() ||
    hasDom('[role="menu"], [data-popover]')
  );
}

/** ⌘⇧D ダウンロードショートカットを抑止すべき上位層があるか。 */
export function isDownloadsShortcutBlocked(): boolean {
  return (
    isModalSheetOpen() ||
    isTheaterOpen() ||
    isEditorOpen() ||
    isTopOverlayOpen() ||
    hasDom('[role="menu"]')
  );
}

/** `target` がモーダル・オーバーレイ・エディタ・シアター内部の要素か。 */
export function isTargetInsideModalLayer(target: Element | null): boolean {
  if (!(target instanceof Element)) return false;
  return (
    target.closest(
      '[data-sheet], [data-triage], [data-font-compare], [data-near-dup], [data-editor], [data-theater], [role="dialog"], [role="alertdialog"]',
    ) !== null
  );
}
