import { jaLibrary } from '../../i18n/ja/library';
import type { FolderNodeDto } from '../../ipc/folders';
import type { ListView } from '../../ipc/items';
import type { ProjectDto } from '../../ipc/projects';
import type { SmartFolderDto } from '../../ipc/search';
import { getCachedUnit } from '../../stores/itemCache';

/** 一覧の見出し（サイドバーの項目名・フォルダ名・ユニット名・スマートフォルダ名・プロジェクト名）。 */
export function viewTitle(
  view: ListView,
  folders: readonly FolderNodeDto[],
  smart: readonly SmartFolderDto[] = [],
  projects: readonly ProjectDto[] = [],
): string {
  switch (view.kind) {
    case 'all':
      return jaLibrary.sidebar.all;
    case 'recent':
      return jaLibrary.sidebar.recent;
    case 'unsorted':
      return jaLibrary.sidebar.unsorted;
    case 'untagged':
      return jaLibrary.sidebar.untagged;
    case 'random':
      return jaLibrary.sidebar.random;
    case 'trash':
      return jaLibrary.sidebar.trash;
    case 'folder':
      return folders.find((f) => f.id === view.id)?.name ?? jaLibrary.sidebar.folders;
    case 'unit':
      return getCachedUnit(view.id)?.name ?? jaLibrary.library.unitTitle;
    case 'smart':
      return smart.find((s) => s.id === view.id)?.name ?? jaLibrary.library.smartTitle;
    case 'project':
      return projects.find((p) => p.id === view.id)?.name ?? jaLibrary.library.projectTitle;
  }
}
