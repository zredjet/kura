import { useEffect } from 'react';

import { type MenuEntry, openMenuBelow } from '../../components/Menu/menuStore';
import { CheckIcon } from '../../components/icons/CheckIcon';
import { jaLibrary } from '../../i18n/ja/library';
import { projects as ja_projects } from '../../i18n/ja/workflows/projects';
import type { ItemSort, SortKey } from '../../ipc/items';
import { isUnitEntry } from '../../ipc/items';
import { dateTimeLabel } from '../../lib/dates';
import { formatCount } from '../../lib/format';
import { getCached, getCachedUnit, useItemCacheVersion } from '../../stores/itemCache';
import { useLibraryStore } from '../../stores/libraryStore';
import { useSearchStore } from '../../stores/searchStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { useSfxOnSelect } from '../asset/useSfxOnSelect';
import { useFontCompareStore } from '../fontCompare/fontCompareStore';
import { inspectFontSelection } from '../fontCompare/fontMetadata';
import { ImportProgress } from '../import/ImportProgress';
import { MiniPlayer, useMiniPlayerVisible } from '../player/MiniPlayer';
import { pickAndImport } from '../import/useFileDrop';
import { projectMenu, renameProjectWithPrompt } from '../projects/projectActions';
import { openProjectSyncSheet } from '../projects/projectSyncStore';
import { useProjectStore } from '../projects/projectStore';
import { joinClauses, singleKind } from '../search/clauses';
import { useTriageStore, type TriagePreset } from '../triage/triageStore';
import { emptyTrashWithConfirm } from './actions';
import { FilterBar } from './FilterBar';
import { Grid } from './Grid';
import { Inspector } from './inspector/Inspector';
import styles from './LibraryView.module.css';
import { QuickLook } from './QuickLook';
import { Toolbar } from './Toolbar';
import { useLibraryKeys } from './useLibraryKeys';
import { viewTitle } from './viewTitle';

/** 並び順の言い方（「追加日の新しい順」など）。 */
export function sortLabel(sort: ItemSort): string {
  return jaLibrary.sort.orders[sort.key][sort.desc ? 0 : 1];
}

const SORT_KEYS: readonly SortKey[] = [
  'imported',
  'captured',
  'name',
  'rating',
  'duration',
  'size',
];

/** 並び順のメニュー（基準と、大きい・新しい順か小さい・古い順か）。 */
function sortMenu(anchor: HTMLElement): void {
  const { sort, setSort } = useViewStore.getState();
  const check = (on: boolean) => (on ? <CheckIcon size={12} strokeWidth={2.4} /> : null);
  const entries: MenuEntry[] = SORT_KEYS.map((key) => ({
    label: jaLibrary.sort.keys[key],
    icon: check(sort.key === key),
    // 名前は小さい順（A→Z）、それ以外は大きい・新しい順から
    onSelect: () => setSort({ key, desc: key === sort.key ? sort.desc : key !== 'name' }),
  }));
  entries.push('separator');
  for (const desc of [true, false]) {
    entries.push({
      label: jaLibrary.sort.orders[sort.key][desc ? 0 : 1],
      icon: check(sort.desc === desc),
      onSelect: () => setSort({ ...sort, desc }),
    });
  }
  openMenuBelow(anchor, jaLibrary.sort.label, entries);
}

/** ライブラリ画面（Main.dc.html）。上にツールバーとフィルタバー、下にグリッドとインスペクタ。 */
export function LibraryView() {
  const list = useLibraryStore((s) => s.list);
  const miniPlayer = useMiniPlayerVisible();
  const itemCount = useLibraryStore((s) => s.info?.itemCount ?? 0);
  const folders = useSidebarStore((s) => s.folders);
  const smartFolders = useSidebarStore((s) => s.smartFolders);
  const projects = useProjectStore((s) => s.list);
  const filter = useViewStore((s) => s.filter);
  const setFilter = useViewStore((s) => s.setFilter);
  const sort = useViewStore((s) => s.sort);
  const openPalette = useSearchStore((s) => s.openPalette);
  const trashCount = useSidebarStore((s) => s.counts?.trash ?? 0);
  const view = useViewStore((s) => s.view);
  const parent = useViewStore((s) => s.parent);
  const back = useViewStore((s) => s.back);
  const inspector = useViewStore((s) => s.inspector);
  const toggleInspector = useViewStore((s) => s.toggleInspector);
  const collapseUnits = useViewStore((s) => s.collapseUnits);
  const toggleCollapseUnits = useViewStore((s) => s.toggleCollapseUnits);
  const layout = useViewStore((s) => s.layout);
  const setLayout = useViewStore((s) => s.setLayout);
  const selection = useViewStore((s) => s.selection);
  useItemCacheVersion((s) => s.version);
  useLibraryKeys();
  useSfxOnSelect();

  useEffect(() => {
    void useLibraryStore.getState().loadList();
  }, [view, collapseUnits, filter, sort]);

  // 「すべて」はライブラリの件数（まとめて表示・検索のときは一覧の件数＝ユニットを 1 件と数える）
  const count = formatCount(
    view.kind === 'all' && !collapseUnits && filter.length === 0
      ? itemCount
      : (list?.ids.length ?? 0),
  );
  const sortable = view.kind !== 'random' && view.kind !== 'trash' && view.kind !== 'unit';
  let subtitle = jaLibrary.library.subtitleSorted(count, sortLabel(sort));
  if (view.kind === 'random') {
    subtitle = jaLibrary.library.subtitleRandom(count);
  } else if (view.kind === 'trash') {
    subtitle = jaLibrary.library.subtitleTrash(count);
  } else if (view.kind === 'unit') {
    const kind = getCachedUnit(view.id)?.kind;
    subtitle = jaLibrary.library.subtitleUnit(
      count,
      kind === 'folder' ? jaLibrary.unitInspector.folder : jaLibrary.unitInspector.set,
    );
  } else if (view.kind === 'project') {
    const project = projects.find((p) => p.id === view.id);
    if (project) {
      const state = project.missing
        ? ja_projects.missing
        : project.scannedAt === null
          ? ja_projects.notScanned
          : ja_projects.scannedAt(dateTimeLabel(project.scannedAt));
      subtitle = ja_projects.subtitle(count, ja_projects.engines[project.engine], state);
    }
  }
  const viewProject = view.kind === 'project' ? projects.find((p) => p.id === view.id) : undefined;

  const startTriage = () => {
    const ids = list ? Array.from(list.ids) : [];
    let preset: TriagePreset = 'unsorted';
    if (filter.length > 0 || ['folder', 'smart', 'project', 'unit', 'recent'].includes(view.kind)) {
      preset = 'current';
    } else if (view.kind === 'untagged') {
      preset = 'untagged';
    } else if (view.kind === 'unsorted') {
      preset = 'unfoldered';
    }
    void useTriageStore.getState().openTriage(preset, ids);
  };

  const fontSelection = inspectFontSelection(selection.ids);
  const isFontFilter = singleKind(filter) === 'font';
  const hasViewItems = (list?.ids.length ?? 0) > 0;
  let allCachedFonts = false;
  if (list && list.ids.length >= 2 && !isFontFilter) {
    let sawFonts = 0;
    let valid = true;
    const limit = Math.min(list.ids.length, 50);
    for (let i = 0; i < limit; i += 1) {
      const id = list.ids[i];
      if (id === undefined || isUnitEntry(id)) {
        valid = false;
        break;
      }
      const item = getCached(id);
      if (!item || item.kind !== 'font') {
        valid = false;
        break;
      }
      sawFonts += 1;
    }
    allCachedFonts = valid && sawFonts >= 2;
  }
  const canCompareFonts =
    view.kind !== 'trash' &&
    (fontSelection.canCompareSelection || (isFontFilter && hasViewItems) || allCachedFonts);
  const compareFonts = () => {
    if (fontSelection.canCompareSelection) {
      void useFontCompareStore.getState().openCompare(selection.ids);
    } else {
      void useFontCompareStore.getState().openCompareCurrentView();
    }
  };

  return (
    <>
      <Toolbar
        title={viewTitle(view, folders, smartFolders, projects)}
        subtitle={subtitle}
        parentTitle={
          view.kind === 'unit'
            ? viewTitle(parent ?? { kind: 'all' }, folders, smartFolders, projects)
            : null
        }
        onBack={back}
        onImport={() => {
          pickAndImport().catch((error: unknown) =>
            console.warn('ファイルを選べませんでした', error),
          );
        }}
        inspectorVisible={inspector}
        onToggleInspector={toggleInspector}
        collapseUnits={collapseUnits}
        canCollapse={view.kind !== 'trash' && view.kind !== 'unit'}
        onToggleCollapse={toggleCollapseUnits}
        onEmptyTrash={
          view.kind === 'trash' && trashCount > 0 ? () => void emptyTrashWithConfirm() : null
        }
        query={joinClauses(filter)}
        onOpenSearch={() => openPalette()}
        onClearSearch={() => setFilter([])}
        sortLabel={sortable ? jaLibrary.sort.keys[sort.key] : null}
        onSortMenu={sortMenu}
        onStartTriage={view.kind !== 'trash' ? startTriage : null}
        onCompareFonts={canCompareFonts ? compareFonts : null}
        onOpenProjectSync={viewProject ? () => openProjectSyncSheet(viewProject.id) : null}
        layout={layout}
        onLayout={setLayout}
        viewMenu={
          viewProject
            ? {
                label: ja_projects.menuButton,
                open: (anchor) =>
                  openMenuBelow(
                    anchor,
                    ja_projects.label(viewProject.name),
                    projectMenu(viewProject, () => void renameProjectWithPrompt(viewProject)),
                  ),
              }
            : null
        }
      />
      <FilterBar />
      <div className={styles.content}>
        <div className={styles.gridColumn}>
          <Grid />
          <MiniPlayer />
          <ImportProgress raised={miniPlayer} />
        </div>
        {inspector && <Inspector />}
      </div>
      <QuickLook />
    </>
  );
}
