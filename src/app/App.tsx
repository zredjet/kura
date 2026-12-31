import { isTauri } from '@tauri-apps/api/core';
import { useEffect } from 'react';

import { Menu } from '../components/Menu/Menu';
import { Notice } from '../components/Notice/Notice';
import { Overlays } from '../components/Overlay/Overlays';
import { startLoginShotEvents } from '../features/downloads/captureShot';
import { DownloadsView } from '../features/downloads/DownloadsView';
import { useDownloadsShortcut } from '../features/downloads/useDownloadsShortcut';
import { DropOverlay } from '../features/import/DropOverlay';
import { ImportSheet } from '../features/import/ImportSheet';
import { Editor } from '../features/editor/Editor';
import { watchWindowClose } from '../features/editor/editorSave';
import { closeEditor } from '../features/editor/editorStore';
import { DragGhost } from '../features/library/DragGhost';
import { useDragOutEvents } from '../features/library/dragOut';
import { useFileDrop, useImportShortcut } from '../features/import/useFileDrop';
import { LibraryView } from '../features/library/LibraryView';
import { PlaylistView } from '../features/playlists/PlaylistView';
import { Sidebar } from '../features/sidebar/Sidebar';
import { SearchPalette } from '../features/search/SearchPalette';
import { SettingsSheet } from '../features/settings/SettingsSheet';
import { TagDialog } from '../features/tags/TagDialog';
import { TagsView } from '../features/tags/TagsView';
import { ApplySheet } from '../features/recipes/ApplySheet';
import { BatchResultSheet } from '../features/recipes/BatchResultSheet';
import { closeApply } from '../features/recipes/applyStore';
import { useBatchJobsStore } from '../features/recipes/batchJobsStore';
import { closeMerge } from '../features/recipes/mergeStore';
import { useRecipeStore } from '../features/recipes/recipeStore';
import { CreditsSheet } from '../features/credits/CreditsSheet';
import { closeCreditsSheet } from '../features/credits/creditsSheetStore';
import { ExportSheet } from '../features/export/ExportSheet';
import { closeExportSheet } from '../features/export/exportSheetStore';
import { PngSequenceExportDialog } from '../features/export/PngSequenceExportDialog';
import { closePngSequenceDialog } from '../features/export/pngSequenceStore';
import { PresetSheet } from '../features/projects/PresetSheet';
import { closePresetSheet } from '../features/projects/presetSheetStore';
import { ProjectSyncSheet } from '../features/projects/ProjectSyncSheet';
import { closeProjectSyncSheet } from '../features/projects/projectSyncStore';
import { useProjectStore } from '../features/projects/projectStore';
import { useLicenseStore } from '../features/credits/licenseStore';
import { bumpRevision } from '../stores/revisionStore';
import { closeResult } from '../features/recipes/resultStore';
import { MergeSheet } from '../features/recipes/MergeSheet';
import { RecipeView } from '../features/recipes/RecipeView';
import { StarterRecipesView } from '../features/recipes/StarterRecipesView';
import { LibraryUpgrade } from '../features/welcome/LibraryUpgrade';
import { Welcome } from '../features/welcome/Welcome';
import { closePlayer, loadPlayerPrefs, watchFullscreen } from '../features/player/playerActions';
import { reportPlaybackSupport } from '../features/player/support';
import { Theater } from '../features/player/Theater';
import { FontCompareOverlay } from '../features/fontCompare/FontCompareOverlay';
import { NearDupOverlay } from '../features/nearDup/NearDupOverlay';
import { TriageOverlay } from '../features/triage/TriageOverlay';
import { useDownloadsStore } from '../stores/downloadsStore';
import { onAnyJob, startJobEvents, useJobsStore } from '../stores/jobsStore';
import { useLibraryStore } from '../stores/libraryStore';
import { useSidebarStore } from '../stores/sidebarStore';
import { useViewStore } from '../stores/viewStore';
import { AppShell } from './AppShell';
import styles from './App.module.css';

export function App() {
  const status = useLibraryStore((s) => s.status);

  useEffect(() => {
    void useLibraryStore.getState().restore();
  }, []);

  useEffect(() => (isTauri() ? startJobEvents() : undefined), []);
  // 一括のジョブ（M14）はグリッドの下のカプセルに出す
  useEffect(() => onAnyJob((event) => useBatchJobsStore.getState().apply(event)), []);
  useEffect(() => (isTauri() ? startLoginShotEvents() : undefined), []);
  useEffect(() => (isTauri() ? watchFullscreen() : undefined), []);
  // 画像エディタに保存していない変更がある間は、ウインドウを閉じる操作を止めてシートを出す
  useEffect(() => (isTauri() ? watchWindowClose() : undefined), []);

  // 再生できる形式の表を Rust に渡す（プロキシの要否の判定に使う。docs/architecture.md §8）
  useEffect(() => {
    if (isTauri()) {
      reportPlaybackSupport().catch((error: unknown) =>
        console.warn('再生可否の表を渡せませんでした', error),
      );
    }
  }, []);

  return (
    <>
      {status === 'loading' ? (
        <div className={styles.loading} data-tauri-drag-region />
      ) : status === 'none' ? (
        <Welcome />
      ) : (
        <LibraryScreen />
      )}
      {/* 開くときに DB を新しいバージョンにするのが 300ms を超えたら、どの画面の上にも出す */}
      <LibraryUpgrade />
    </>
  );
}

/** ライブラリを開いているときの画面。 */
function LibraryScreen() {
  useFileDrop();
  useDragOutEvents();
  useImportShortcut();
  useDownloadsShortcut();
  useEffect(() => {
    void loadPlayerPrefs();
  }, []);
  const playlist = useViewStore((s) => s.playlist);
  const downloads = useViewStore((s) => s.downloads);
  const tags = useViewStore((s) => s.tags);
  const recipe = useViewStore((s) => s.recipe);
  const starterRecipes = useViewStore((s) => s.starterRecipes);
  const sidebarVisible = useViewStore((s) => s.sidebar);
  // ライブラリを替えたら再生をやめ、画像エディタを閉じる（Rust もライブラリを閉じる前にエディタを閉じる）
  const sessionSeq = useLibraryStore((s) => s.sessionSeq);
  const libraryPath = useLibraryStore((s) => s.info?.path);
  useEffect(() => closePlayer, [sessionSeq, libraryPath]);
  // ライブラリを開いた・替えた・同一パスを開き直したら、ジョブ・保存・ダウンロード・サイドバー・一括を読み直す
  // （リセット自体は libraryStore.ts の resetForLibrary() が切り替え確定直前に 1 回だけ行うため、切替直後の新イベントを消さない）
  useEffect(() => {
    if (!libraryPath) return;
    void useJobsStore.getState().load();
    void useJobsStore.getState().readSaves();
    void useDownloadsStore.getState().load();
    void useSidebarStore.getState().load();
    void useBatchJobsStore.getState().load();
  }, [sessionSeq, libraryPath]);
  useEffect(() => {
    // 前のライブラリのレシピ・一括のシートは閉じる
    closeApply();
    closeMerge();
    closeResult();
    // レシピの一覧はライブラリごとに読む（サイドバーを隠していても、項目のメニューの「レシピを適用する ▸」に出す）
    useRecipeStore.getState().clear();
    if (libraryPath) void useRecipeStore.getState().load();
    // プロジェクトと持ち出し先もライブラリごと（M15 段 6）。前のライブラリのシートは閉じる
    useProjectStore.getState().clear();
    useLicenseStore.getState().clear();
    closePresetSheet();
    closeProjectSyncSheet();
    closeCreditsSheet();
    closeExportSheet();
    closePngSequenceDialog();
    if (libraryPath) {
      void useProjectStore.getState().load();
      void useLicenseStore.getState().load();
    }
  }, [sessionSeq, libraryPath]);
  // 再照合が終わったら、プロジェクトの件数・見つからないマーク・照合した時刻を読み直す（使っている素材の一覧も）
  useEffect(
    () =>
      onAnyJob((event) => {
        if (event.kind !== 'project' || (event.state !== 'done' && event.state !== 'failed')) {
          return;
        }
        void useProjectStore.getState().load();
        // インスペクタの「使っているプロジェクト」も読み直す
        bumpRevision();
        if (useViewStore.getState().view.kind === 'project') {
          void useLibraryStore.getState().loadList();
        }
      }),
    [],
  );
  useEffect(() => () => void closeEditor(), [sessionSeq, libraryPath]);

  return (
    <>
      <AppShell sidebar={<Sidebar />} sidebarVisible={sidebarVisible}>
        {downloads ? (
          <DownloadsView />
        ) : tags ? (
          <TagsView />
        ) : starterRecipes ? (
          <StarterRecipesView />
        ) : recipe !== null ? (
          <RecipeView key={recipe} id={recipe} />
        ) : playlist !== null ? (
          <PlaylistView key={playlist} id={playlist} />
        ) : (
          <LibraryView />
        )}
      </AppShell>
      <Theater />
      <Editor />
      <TriageOverlay />
      <FontCompareOverlay />
      <NearDupOverlay />
      <ImportSheet />
      <ApplySheet />
      <MergeSheet />
      <BatchResultSheet />
      <ExportSheet />
      <PngSequenceExportDialog />
      <PresetSheet />
      <ProjectSyncSheet />
      <CreditsSheet />
      <DropOverlay />
      <TagDialog />
      <SearchPalette />
      <SettingsSheet />
      <Overlays />
      <Menu />
      <Notice />
      <DragGhost />
    </>
  );
}
