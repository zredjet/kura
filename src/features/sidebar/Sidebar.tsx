import { Fragment, type KeyboardEvent, type ReactNode } from 'react';

import glass from '../../components/glass/glass.module.css';
import { AllItemsIcon } from '../../components/icons/AllItemsIcon';
import { CameraIcon } from '../../components/icons/CameraIcon';
import { ClockIcon } from '../../components/icons/ClockIcon';
import { DiceIcon } from '../../components/icons/DiceIcon';
import { DownloadIcon } from '../../components/icons/DownloadIcon';
import { TagIcon } from '../../components/icons/TagIcon';
import { TrashIcon } from '../../components/icons/TrashIcon';
import { UnsortedIcon } from '../../components/icons/UnsortedIcon';
import { UntaggedIcon } from '../../components/icons/UntaggedIcon';
import { jaLibrary } from '../../i18n/ja/library';
import { nearDup } from '../../i18n/ja/workflows/nearDup';
import type { ListView } from '../../ipc/items';
import { formatCount } from '../../lib/format';
import { selectActiveCount, useDownloadsStore } from '../../stores/downloadsStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { useNearDupStore } from '../nearDup/nearDupStore';
import { useTriageStore } from '../triage/triageStore';
import { FolderTree } from './FolderTree';
import { LibrarySwitcher } from './LibrarySwitcher';
import { SidebarFooter } from './SidebarFooter';
import { PlaylistList } from './PlaylistList';
import { ProjectList } from './ProjectList';
import { RecipeList } from './RecipeList';
import { SmartFolderList } from './SmartFolderList';
import styles from './Sidebar.module.css';

/** サイドバーの「キャプチャ」で開く絞り込み（キャプチャで取り込んだもの。docs/search-query.md）。 */
export const CAPTURE_FILTER = '取得元:capture';

/** 行のボタンに付ける識別用の属性（↑↓ でたどるため）。 */
export const ROW_ATTR = 'data-sidebar-row';
/** 移動するだけで即起動しないアクション行の識別用の属性（Enter / Space で起動）。 */
export const ACTION_ATTR = 'data-sidebar-action';

type LibraryKind = 'all' | 'recent' | 'unsorted' | 'untagged' | 'random' | 'trash';

const LIBRARY_ROWS: { kind: LibraryKind; label: string; icon: ReactNode }[] = [
  { kind: 'all', label: jaLibrary.sidebar.all, icon: <AllItemsIcon size={16} strokeWidth={1.8} /> },
  {
    kind: 'recent',
    label: jaLibrary.sidebar.recent,
    icon: <ClockIcon size={16} strokeWidth={1.8} />,
  },
  {
    kind: 'unsorted',
    label: jaLibrary.sidebar.unsorted,
    icon: <UnsortedIcon size={16} strokeWidth={1.8} />,
  },
  {
    kind: 'untagged',
    label: jaLibrary.sidebar.untagged,
    icon: <UntaggedIcon size={16} strokeWidth={1.8} />,
  },
  {
    kind: 'random',
    label: jaLibrary.sidebar.random,
    icon: <DiceIcon size={16} strokeWidth={1.8} />,
  },
  {
    kind: 'trash',
    label: jaLibrary.sidebar.trash,
    icon: <TrashIcon size={16} strokeWidth={1.8} />,
  },
];

function viewFor(kind: LibraryKind): ListView {
  // ランダムは開くたびに新しい並び（シードは時刻から）
  return kind === 'random' ? { kind, seed: Date.now() } : { kind };
}

/**
 * サイドバー（Sidebar.dc.html）。先頭の行にはネイティブの信号機が重なる。
 * ライブラリの切り替え・ライブラリの項目・スマートフォルダ・フォルダのツリー・プレイリスト。
 * 「タグなし」の下に「タグ」（タグの一覧の画面）、いちばん下に容量と設定（M9）。レシピの下にプロジェクト（M15 段 6）。
 */
export function Sidebar() {
  const counts = useSidebarStore((s) => s.counts);
  const view = useViewStore((s) => s.view);
  const parent = useViewStore((s) => s.parent);
  const setView = useViewStore((s) => s.setView);
  const playlistOpen = useViewStore((s) => s.playlist !== null);
  const downloadsOpen = useViewStore((s) => s.downloads);
  const tagsOpen = useViewStore((s) => s.tags);
  const recipeOpen = useViewStore((s) => s.recipe !== null);
  const starterRecipesOpen = useViewStore((s) => s.starterRecipes);
  const otherScreen = playlistOpen || downloadsOpen || tagsOpen || recipeOpen || starterRecipesOpen;
  const activeDownloads = useDownloadsStore(selectActiveCount);
  const filter = useViewStore((s) => s.filter);
  // 「キャプチャ」はすべての一覧をキャプチャで絞り込んだもの
  const capturesOpen =
    !otherScreen && view.kind === 'all' && filter.length === 1 && filter[0] === CAPTURE_FILTER;
  // プレイリスト・ダウンロードを開いているあいだは、ライブラリ・フォルダの行を選んでいる表示にしない
  const current = otherScreen ? null : view.kind === 'unit' ? parent : view;

  // ↑↓ で行をたどり、たどった先を開く（Finder のサイドバーと同じ）
  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.defaultPrevented || e.metaKey || e.altKey || e.ctrlKey) {
      return;
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      const rows = Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>(`[${ROW_ATTR}]`));
      const index = rows.indexOf(document.activeElement as HTMLButtonElement);
      const next = rows[index + (e.key === 'ArrowDown' ? 1 : -1)];
      if (next) {
        e.preventDefault();
        next.focus();
        if (!next.hasAttribute(ACTION_ATTR)) {
          next.click();
        }
      }
    }
    // サイドバーにいるあいだは、グリッドの 1 文字のキー操作（T・F・1〜5 など）に渡さない
    e.stopPropagation();
  };

  return (
    // 行のボタンのキー操作（↑↓ で行をたどる）をまとめて受ける。操作の対象は中のボタン
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
    <nav
      className={`${glass.panel} ${styles.sidebar}`}
      aria-label={jaLibrary.sidebar.label}
      onKeyDown={onKeyDown}
    >
      <div className={styles.titlebar} data-tauri-drag-region />
      <LibrarySwitcher />
      <div className={styles.scroll}>
        <section className={styles.section} aria-label={jaLibrary.sidebar.librarySection}>
          <h2 className={styles.sectionTitle}>{jaLibrary.sidebar.librarySection}</h2>
          {LIBRARY_ROWS.map((row) => {
            const selected = current?.kind === row.kind && !capturesOpen;
            const count = row.kind === 'random' ? null : (counts?.[row.kind] ?? null);
            return (
              <Fragment key={row.kind}>
                <button
                  type="button"
                  className={styles.row}
                  aria-current={selected ? 'page' : undefined}
                  {...{ [ROW_ATTR]: '' }}
                  onClick={(e) => {
                    e.currentTarget.focus();
                    if (!selected || row.kind === 'random' || otherScreen) {
                      setView(viewFor(row.kind));
                    }
                  }}
                >
                  <span className={styles.rowIcon}>{row.icon}</span>
                  <span className={styles.rowLabel}>{row.label}</span>
                  {count !== null && <span className={styles.count}>{formatCount(count)}</span>}
                </button>
                {/* タグの一覧（「タグなし」の下）と未整理の仕分けモード */}
                {row.kind === 'untagged' && (
                  <>
                    <button
                      type="button"
                      className={styles.row}
                      aria-current={tagsOpen ? 'page' : undefined}
                      {...{ [ROW_ATTR]: '' }}
                      onClick={(e) => {
                        e.currentTarget.focus();
                        useViewStore.getState().openTags();
                      }}
                    >
                      <span className={styles.rowIcon}>
                        <TagIcon size={16} strokeWidth={1.8} />
                      </span>
                      <span className={styles.rowLabel}>{jaLibrary.sidebar.tags}</span>
                    </button>
                    <button
                      type="button"
                      className={styles.row}
                      {...{ [ROW_ATTR]: '', [ACTION_ATTR]: 'true' }}
                      onClick={(e) => {
                        e.currentTarget.focus();
                        void useTriageStore.getState().openTriage('unsorted');
                      }}
                    >
                      <span className={styles.rowIcon}>
                        <UnsortedIcon size={16} strokeWidth={1.8} />
                      </span>
                      <span className={styles.rowLabel}>{jaLibrary.triage.sidebarEntry}</span>
                    </button>
                    <button
                      type="button"
                      className={styles.row}
                      {...{ [ROW_ATTR]: '', [ACTION_ATTR]: 'true' }}
                      onClick={(e) => {
                        e.currentTarget.focus();
                        void useNearDupStore.getState().openNearDup();
                      }}
                    >
                      <span className={styles.rowIcon}>
                        <AllItemsIcon size={16} strokeWidth={1.8} />
                      </span>
                      <span className={styles.rowLabel}>{nearDup.sidebarEntry}</span>
                    </button>
                  </>
                )}
              </Fragment>
            );
          })}
        </section>
        <SmartFolderList current={current} />
        <FolderTree current={current} />
        <PlaylistList />
        <RecipeList />
        <ProjectList current={current} />
        <section className={styles.section} aria-label={jaLibrary.sidebar.fetchSection}>
          <h2 className={styles.sectionTitle}>{jaLibrary.sidebar.fetchSection}</h2>
          <button
            type="button"
            className={styles.row}
            aria-current={downloadsOpen ? 'page' : undefined}
            {...{ [ROW_ATTR]: '' }}
            onClick={(e) => {
              e.currentTarget.focus();
              useViewStore.getState().openDownloads();
            }}
          >
            <span className={styles.rowIcon}>
              <DownloadIcon size={16} strokeWidth={1.8} />
            </span>
            <span className={styles.rowLabel}>{jaLibrary.sidebar.downloads}</span>
            {activeDownloads > 0 && (
              <span className={styles.count}>{formatCount(activeDownloads)}</span>
            )}
          </button>
          <button
            type="button"
            className={styles.row}
            aria-current={capturesOpen ? 'page' : undefined}
            {...{ [ROW_ATTR]: '' }}
            onClick={(e) => {
              e.currentTarget.focus();
              useViewStore.getState().setView({ kind: 'all' });
              useViewStore.getState().setFilter([CAPTURE_FILTER]);
            }}
          >
            <span className={styles.rowIcon}>
              <CameraIcon size={16} strokeWidth={1.8} />
            </span>
            <span className={styles.rowLabel}>{jaLibrary.sidebar.captures}</span>
            {counts && <span className={styles.count}>{formatCount(counts.captures)}</span>}
          </button>
        </section>
      </div>
      <SidebarFooter />
    </nav>
  );
}
