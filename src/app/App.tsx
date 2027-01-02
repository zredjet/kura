import { isTauri } from '@tauri-apps/api/core';
import { useEffect } from 'react';

import { Menu } from '../components/Menu/Menu';
import { Notice } from '../components/Notice/Notice';
import { Overlays } from '../components/Overlay/Overlays';
import { closeCreditsSheet, useCreditsSheetStore } from '../features/credits/creditsSheetStore';
import { useLicenseStore } from '../features/credits/licenseStore';
import { startLoginShotEvents } from '../features/downloads/captureShot';
import { useDownloadsShortcut } from '../features/downloads/useDownloadsShortcut';
import { watchWindowClose } from '../features/editor/editorSave';
import { closeEditor, useEditorStore } from '../features/editor/editorStore';
import { closeExportSheet, useExportSheetStore } from '../features/export/exportSheetStore';
import { closePngSequenceDialog, usePngSequenceStore } from '../features/export/pngSequenceStore';
import { useFontCompareStore } from '../features/fontCompare/fontCompareStore';
import { DropOverlay } from '../features/import/DropOverlay';
import { useFileDrop, useImportShortcut } from '../features/import/useFileDrop';
import { DragGhost } from '../features/library/DragGhost';
import { useDragOutEvents } from '../features/library/dragOut';
import { LibraryView } from '../features/library/LibraryView';
import { useNearDupStore } from '../features/nearDup/nearDupStore';
import { closePlayer, loadPlayerPrefs, watchFullscreen } from '../features/player/playerActions';
import { usePlayerStore } from '../features/player/playerStore';
import { reportPlaybackSupport } from '../features/player/support';
import { TheaterLazy } from '../features/player/TheaterLazy';
import { closePresetSheet, usePresetSheetStore } from '../features/projects/presetSheetStore';
import { useProjectStore } from '../features/projects/projectStore';
import { closeProjectSyncSheet, useProjectSyncStore } from '../features/projects/projectSyncStore';
import { closeApply, useApplyStore } from '../features/recipes/applyStore';
import { useBatchJobsStore } from '../features/recipes/batchJobsStore';
import { closeMerge, useMergeStore } from '../features/recipes/mergeStore';
import { useRecipeStore } from '../features/recipes/recipeStore';
import { closeResult, useResultStore } from '../features/recipes/resultStore';
import { Sidebar } from '../features/sidebar/Sidebar';
import { closeTagDialog, useTagDialogStore } from '../features/tags/tagDialogStore';
import { useTriageStore } from '../features/triage/triageStore';
import { LibraryUpgrade } from '../features/welcome/LibraryUpgrade';
import { Welcome } from '../features/welcome/Welcome';
import { useDownloadsStore } from '../stores/downloadsStore';
import { useImportStore } from '../stores/importStore';
import { onAnyJob, startJobEvents, useJobsStore } from '../stores/jobsStore';
import { useLibraryStore } from '../stores/libraryStore';
import { bumpRevision } from '../stores/revisionStore';
import { useSearchStore } from '../stores/searchStore';
import { useSettingsStore } from '../stores/settingsStore';
import { useSidebarStore } from '../stores/sidebarStore';
import { useViewStore } from '../stores/viewStore';
import styles from './App.module.css';
import { AppShell } from './AppShell';
import { createCachedLazy, LazySlot, LoadingModalFallback } from './lazyComponent';

const DownloadsViewLazy = createCachedLazy(() =>
  import('../features/downloads/DownloadsView').then((m) => m.DownloadsView),
);
const TagsViewLazy = createCachedLazy(() =>
  import('../features/tags/TagsView').then((m) => m.TagsView),
);
const StarterRecipesViewLazy = createCachedLazy(() =>
  import('../features/recipes/StarterRecipesView').then((m) => m.StarterRecipesView),
);
const RecipeViewLazy = createCachedLazy(() =>
  import('../features/recipes/RecipeView').then((m) => m.RecipeView),
);
const PlaylistViewLazy = createCachedLazy(() =>
  import('../features/playlists/PlaylistView').then((m) => m.PlaylistView),
);
const EditorLazy = createCachedLazy(() =>
  import('../features/editor/Editor').then((m) => m.Editor),
);
const TriageOverlayLazy = createCachedLazy(() =>
  import('../features/triage/TriageOverlay').then((m) => m.TriageOverlay),
);
const FontCompareOverlayLazy = createCachedLazy(() =>
  import('../features/fontCompare/FontCompareOverlay').then((m) => m.FontCompareOverlay),
);
const NearDupOverlayLazy = createCachedLazy(() =>
  import('../features/nearDup/NearDupOverlay').then((m) => m.NearDupOverlay),
);
const ImportSheetLazy = createCachedLazy(() =>
  import('../features/import/ImportSheet').then((m) => m.ImportSheet),
);
const ApplySheetLazy = createCachedLazy(() =>
  import('../features/recipes/ApplySheet').then((m) => m.ApplySheet),
);
const MergeSheetLazy = createCachedLazy(() =>
  import('../features/recipes/MergeSheet').then((m) => m.MergeSheet),
);
const BatchResultSheetLazy = createCachedLazy(() =>
  import('../features/recipes/BatchResultSheet').then((m) => m.BatchResultSheet),
);
const ExportSheetLazy = createCachedLazy(() =>
  import('../features/export/ExportSheet').then((m) => m.ExportSheet),
);
const PngSequenceExportDialogLazy = createCachedLazy(() =>
  import('../features/export/PngSequenceExportDialog').then((m) => m.PngSequenceExportDialog),
);
const PresetSheetLazy = createCachedLazy(() =>
  import('../features/projects/PresetSheet').then((m) => m.PresetSheet),
);
const ProjectSyncSheetLazy = createCachedLazy(() =>
  import('../features/projects/ProjectSyncSheet').then((m) => m.ProjectSyncSheet),
);
const CreditsSheetLazy = createCachedLazy(() =>
  import('../features/credits/CreditsSheet').then((m) => m.CreditsSheet),
);
const TagDialogLazy = createCachedLazy(() =>
  import('../features/tags/TagDialog').then((m) => m.TagDialog),
);
const SearchPaletteLazy = createCachedLazy(() =>
  import('../features/search/SearchPalette').then((m) => m.SearchPalette),
);
const SettingsSheetLazy = createCachedLazy(() =>
  import('../features/settings/SettingsSheet').then((m) => m.SettingsSheet),
);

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
  // 遅延ロード対象の開閉状態（未オープン時はチャンクを読み込まない）
  const playerActive = usePlayerStore((s) => s.active);
  const playerTheater = usePlayerStore((s) => s.active && s.mode === 'theater');
  const editorOpen = useEditorStore((s) => s.phase !== 'closed');
  const triageOpen = useTriageStore((s) => s.open);
  const fontCompareOpen = useFontCompareStore((s) => s.open);
  const nearDupOpen = useNearDupStore((s) => s.open);
  const importOpen = useImportStore((s) => s.phase !== 'idle');
  const applyOpen = useApplyStore((s) => s.phase !== 'closed');
  const mergeOpen = useMergeStore((s) => s.phase !== 'closed');
  const resultOpen = useResultStore((s) => s.job !== null);
  const exportOpen = useExportSheetStore((s) => s.entries !== null);
  const pngSequenceOpen = usePngSequenceStore((s) => s.itemId !== null);
  const presetOpen = usePresetSheetStore((s) => s.project !== null);
  const projectSyncOpen = useProjectSyncStore((s) => s.projectId !== null);
  const creditsOpen = useCreditsSheetStore((s) => s.scope !== null);
  const tagDialogOpen = useTagDialogStore((s) => s.tagId !== null);
  const searchOpen = useSearchStore((s) => s.open);
  const settingsOpen = useSettingsStore((s) => s.open);

  // アイドル時に軽量なよく使うパレット／設定だけ先読みし同期キャッシュへ載せる（テストモードでは走らせない）
  useEffect(() => {
    if (import.meta.env.MODE === 'test') return;
    const warm = () => {
      void SearchPaletteLazy.preload();
      void SettingsSheetLazy.preload();
    };
    const w = window as Window & {
      requestIdleCallback?: (cb: () => void) => number;
      cancelIdleCallback?: (id: number) => void;
    };
    if (typeof w.requestIdleCallback === 'function') {
      const id = w.requestIdleCallback(warm);
      return () => w.cancelIdleCallback?.(id);
    }
    const timer = setTimeout(warm, 1500);
    return () => clearTimeout(timer);
  }, []);

  // ライブラリを替えたら再生をやめ、画像エディタを閉じる（Rust もライブラリを閉じる前にエディタを閉じる）
  const sessionSeq = useLibraryStore((s) => s.sessionSeq);
  const libraryPath = useLibraryStore((s) => s.info?.path);
  useEffect(() => closePlayer, [sessionSeq, libraryPath]);
  useEffect(() => {
    if (!libraryPath) return;
    void useJobsStore.getState().load();
    void useJobsStore.getState().readSaves();
    void useDownloadsStore.getState().load();
    void useSidebarStore.getState().load();
    void useBatchJobsStore.getState().load();
  }, [sessionSeq, libraryPath]);
  useEffect(() => {
    closeApply();
    closeMerge();
    closeResult();
    useRecipeStore.getState().clear();
    if (libraryPath) void useRecipeStore.getState().load();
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
  useEffect(
    () =>
      onAnyJob((event) => {
        if (event.kind !== 'project' || (event.state !== 'done' && event.state !== 'failed')) {
          return;
        }
        void useProjectStore.getState().load();
        bumpRevision();
        if (useViewStore.getState().view.kind === 'project') {
          void useLibraryStore.getState().loadList();
        }
      }),
    [],
  );
  useEffect(() => () => void closeEditor({ restoreFocus: false }), [sessionSeq, libraryPath]);

  const backToLibrary = () => useViewStore.getState().setView({ kind: 'all' });
  const closeImport = () => useImportStore.getState().close();
  const closeSearch = () => useSearchStore.getState().close();
  const closeSettings = () => useSettingsStore.getState().close();
  const closeTriage = () => useTriageStore.getState().closeTriage();
  const closeFontCompare = () => useFontCompareStore.getState().closeCompare();
  const closeNearDup = () => useNearDupStore.getState().closeNearDup();
  const closeEditorSlot = () => void closeEditor();
  const sheetFallback = (onCancel: () => void) => (
    <LoadingModalFallback dataAttr={{ 'data-sheet': '' }} onCancel={onCancel} />
  );

  return (
    <>
      <AppShell sidebar={<Sidebar />} sidebarVisible={sidebarVisible}>
        {downloads ? (
          <LazySlot fallback={null} onReset={DownloadsViewLazy.reset} onClose={backToLibrary}>
            <DownloadsViewLazy.Component />
          </LazySlot>
        ) : tags ? (
          <LazySlot fallback={null} onReset={TagsViewLazy.reset} onClose={backToLibrary}>
            <TagsViewLazy.Component />
          </LazySlot>
        ) : starterRecipes ? (
          <LazySlot fallback={null} onReset={StarterRecipesViewLazy.reset} onClose={backToLibrary}>
            <StarterRecipesViewLazy.Component />
          </LazySlot>
        ) : recipe !== null ? (
          <LazySlot fallback={null} onReset={RecipeViewLazy.reset} onClose={backToLibrary}>
            <RecipeViewLazy.Component key={recipe} id={recipe} />
          </LazySlot>
        ) : playlist !== null ? (
          <LazySlot fallback={null} onReset={PlaylistViewLazy.reset} onClose={backToLibrary}>
            <PlaylistViewLazy.Component key={playlist} id={playlist} />
          </LazySlot>
        ) : (
          <LibraryView />
        )}
      </AppShell>
      {playerActive && (
        <LazySlot
          fallback={
            playerTheater ? (
              <LoadingModalFallback dataAttr={{ 'data-theater': '' }} onCancel={closePlayer} />
            ) : (
              <div />
            )
          }
          onReset={TheaterLazy.reset}
          onClose={closePlayer}
          dataAttr={playerTheater ? { 'data-theater': '' } : undefined}
        >
          <TheaterLazy.Component />
        </LazySlot>
      )}
      {editorOpen && (
        <LazySlot
          fallback={
            <LoadingModalFallback dataAttr={{ 'data-editor': '' }} onCancel={closeEditorSlot} />
          }
          onReset={EditorLazy.reset}
          onClose={closeEditorSlot}
          dataAttr={{ 'data-editor': '' }}
        >
          <EditorLazy.Component />
        </LazySlot>
      )}
      {triageOpen && (
        <LazySlot
          fallback={
            <LoadingModalFallback dataAttr={{ 'data-triage': 'true' }} onCancel={closeTriage} />
          }
          onReset={TriageOverlayLazy.reset}
          onClose={closeTriage}
          dataAttr={{ 'data-triage': 'true' }}
        >
          <TriageOverlayLazy.Component />
        </LazySlot>
      )}
      {fontCompareOpen && (
        <LazySlot
          fallback={
            <LoadingModalFallback
              dataAttr={{ 'data-font-compare': 'true' }}
              onCancel={closeFontCompare}
            />
          }
          onReset={FontCompareOverlayLazy.reset}
          onClose={closeFontCompare}
          dataAttr={{ 'data-font-compare': 'true' }}
        >
          <FontCompareOverlayLazy.Component />
        </LazySlot>
      )}
      {nearDupOpen && (
        <LazySlot
          fallback={
            <LoadingModalFallback dataAttr={{ 'data-near-dup': 'true' }} onCancel={closeNearDup} />
          }
          onReset={NearDupOverlayLazy.reset}
          onClose={closeNearDup}
          dataAttr={{ 'data-near-dup': 'true' }}
        >
          <NearDupOverlayLazy.Component />
        </LazySlot>
      )}
      {importOpen && (
        <LazySlot
          fallback={sheetFallback(closeImport)}
          onReset={ImportSheetLazy.reset}
          onClose={closeImport}
          dataAttr={{ 'data-sheet': '' }}
        >
          <ImportSheetLazy.Component />
        </LazySlot>
      )}
      {applyOpen && (
        <LazySlot
          fallback={sheetFallback(closeApply)}
          onReset={ApplySheetLazy.reset}
          onClose={closeApply}
          dataAttr={{ 'data-sheet': '' }}
        >
          <ApplySheetLazy.Component />
        </LazySlot>
      )}
      {mergeOpen && (
        <LazySlot
          fallback={sheetFallback(closeMerge)}
          onReset={MergeSheetLazy.reset}
          onClose={closeMerge}
          dataAttr={{ 'data-sheet': '' }}
        >
          <MergeSheetLazy.Component />
        </LazySlot>
      )}
      {resultOpen && (
        <LazySlot
          fallback={sheetFallback(closeResult)}
          onReset={BatchResultSheetLazy.reset}
          onClose={closeResult}
          dataAttr={{ 'data-sheet': '' }}
        >
          <BatchResultSheetLazy.Component />
        </LazySlot>
      )}
      {exportOpen && (
        <LazySlot
          fallback={sheetFallback(closeExportSheet)}
          onReset={ExportSheetLazy.reset}
          onClose={closeExportSheet}
          dataAttr={{ 'data-sheet': '' }}
        >
          <ExportSheetLazy.Component />
        </LazySlot>
      )}
      {pngSequenceOpen && (
        <LazySlot
          fallback={sheetFallback(closePngSequenceDialog)}
          onReset={PngSequenceExportDialogLazy.reset}
          onClose={closePngSequenceDialog}
          dataAttr={{ 'data-sheet': '' }}
        >
          <PngSequenceExportDialogLazy.Component />
        </LazySlot>
      )}
      {presetOpen && (
        <LazySlot
          fallback={sheetFallback(closePresetSheet)}
          onReset={PresetSheetLazy.reset}
          onClose={closePresetSheet}
          dataAttr={{ 'data-sheet': '' }}
        >
          <PresetSheetLazy.Component />
        </LazySlot>
      )}
      {projectSyncOpen && (
        <LazySlot
          fallback={sheetFallback(closeProjectSyncSheet)}
          onReset={ProjectSyncSheetLazy.reset}
          onClose={closeProjectSyncSheet}
          dataAttr={{ 'data-sheet': '' }}
        >
          <ProjectSyncSheetLazy.Component />
        </LazySlot>
      )}
      {creditsOpen && (
        <LazySlot
          fallback={sheetFallback(closeCreditsSheet)}
          onReset={CreditsSheetLazy.reset}
          onClose={closeCreditsSheet}
          dataAttr={{ 'data-sheet': '' }}
        >
          <CreditsSheetLazy.Component />
        </LazySlot>
      )}
      <DropOverlay />
      {tagDialogOpen && (
        <LazySlot
          fallback={sheetFallback(closeTagDialog)}
          onReset={TagDialogLazy.reset}
          onClose={closeTagDialog}
          dataAttr={{ 'data-sheet': '' }}
        >
          <TagDialogLazy.Component />
        </LazySlot>
      )}
      {searchOpen && (
        <LazySlot
          fallback={sheetFallback(closeSearch)}
          onReset={SearchPaletteLazy.reset}
          onClose={closeSearch}
          dataAttr={{ 'data-sheet': '' }}
        >
          <SearchPaletteLazy.Component />
        </LazySlot>
      )}
      {settingsOpen && (
        <LazySlot
          fallback={sheetFallback(closeSettings)}
          onReset={SettingsSheetLazy.reset}
          onClose={closeSettings}
          dataAttr={{ 'data-sheet': '' }}
        >
          <SettingsSheetLazy.Component />
        </LazySlot>
      )}
      <Overlays />
      <Menu />
      <Notice />
      <DragGhost />
    </>
  );
}
