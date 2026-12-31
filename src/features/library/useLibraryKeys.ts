import { useEffect } from 'react';

import { openMenuBelow } from '../../components/Menu/menuStore';
import { ja } from '../../i18n/ja';
import { isUnitEntry, unitIdOf } from '../../ipc/items';
import { controlOwnsKey, isTextEntry } from '../../lib/keys';
import { applySeekAction, seekKeyAction } from '../../lib/seekKeys';
import { getCached } from '../../stores/itemCache';
import { useImportStore } from '../../stores/importStore';
import { useLibraryStore } from '../../stores/libraryStore';
import { useSearchStore } from '../../stores/searchStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { LAYOUT_MODES, useViewStore } from '../../stores/viewStore';
import { toggleAuditionKey } from '../asset/auditionStore';
import { canEdit, openEditor } from '../editor/editorKinds';
import { playSelection } from '../player/playSelection';
import { pickPlaylistFor } from '../playlists/playlistActions';
import { quickLookAnimTarget, quickLookSeekTarget } from './quickLookMedia';
import {
  dissolveUnits,
  groupEntries,
  moveWithinUnit,
  pickFolderFor,
  removeFromViewedFolder,
  removeFromViewedUnit,
  restoreEntries,
  setRating,
  trashEntries,
} from './actions';
import { exportEntries } from './exportActions';
import { pickRecipeAndApply } from '../recipes/recipeMenus';
import { TAG_FOCUS_KEY } from './inspector/ItemInspector';
import { itemMenu, viewedSetUnit } from './itemMenu';
import { verticalTarget } from './navigation';
import { extendBy, moveFocus, selectAll } from './selection';

/** 文字を入力している場所ではキー操作を奪わない。 */
function isTyping(target: EventTarget | null): boolean {
  return (
    target instanceof HTMLElement &&
    (target.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName))
  );
}

/** シート（ダイアログ）・メニュー・ポップオーバー・シアター・画像エディタ・トリアージ・フォント比較・類似整理が開いているか。 */
function isBlocked(): boolean {
  return (
    document.querySelector(
      '[data-sheet], [role="menu"], [data-theater], [data-editor], [data-triage], [data-font-compare], [data-near-dup], [data-popover]',
    ) !== null
  );
}

/**
 * ライブラリのキー操作を受け付けるか（取り込みのシート・ライブラリ切替中・入力欄・ダイアログ・メニュー・
 * ポップオーバー・シアター・画像エディタ・トリアージ・フォント比較の上では受け付けない）。クイックルックを開いている間は、
 * スライダー（シークバー・音量）の上でも、その部品が使うキー（矢印・Home・End）のほかは受ける（Space で閉じる・
 * esc・シークのキー。ADR-230）。
 */
function acceptsKeys(target: EventTarget | null, key?: string): boolean {
  const typing =
    key !== undefined && useViewStore.getState().quickLook
      ? isTextEntry(target) || controlOwnsKey(target, key)
      : isTyping(target);
  return (
    useImportStore.getState().phase === 'idle' &&
    !useLibraryStore.getState().switching &&
    !typing &&
    !isBlocked()
  );
}

/** ライブラリの一覧画面が表示されているか（プレイリスト・ダウンロード・タグ・レシピ・スターター集は除外）。 */
export function isLibraryListVisible(view: ReturnType<typeof useViewStore.getState>): boolean {
  return (
    view.playlist === null &&
    !view.downloads &&
    !view.tags &&
    view.recipe === null &&
    !view.starterRecipes
  );
}

/**
 * 一覧のすべてを選ぶ。メニューの「すべてを選択」（⌘A）から呼ぶ。
 * 一覧が出ていないとき（ライブラリを開いていない・プレイリストやダウンロード・タグ・レシピ・スターター集を開いている）や、
 * キー操作を受け付けないときは何もせず false。
 */
export function selectAllEntries(target: EventTarget | null): boolean {
  const { status, list } = useLibraryStore.getState();
  const view = useViewStore.getState();
  if (status !== 'open' || !isLibraryListVisible(view) || !acceptsKeys(target)) {
    return false;
  }
  view.setSelection(selectAll(list?.ids ?? new Uint32Array()));
  return true;
}

/** インスペクタのタグの入力欄に移る（T）。 */
function focusTagInput(): void {
  useViewStore.getState().showInspector();
  requestAnimationFrame(() => {
    document.querySelector<HTMLInputElement>(`[data-focus-key="${TAG_FOCUS_KEY}"]`)?.focus();
  });
}

/** ライブラリ画面のキー操作（design.md §6）。 */
export function handleLibraryKey(e: KeyboardEvent): boolean {
  if (e.defaultPrevented || !acceptsKeys(e.target, e.key)) {
    return false;
  }
  const view = useViewStore.getState();
  const ids = useLibraryStore.getState().list?.ids ?? new Uint32Array();
  const entries = view.selection.ids;
  const focus = view.selection.focus;
  const kind = view.view.kind;
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;

  if (e.metaKey) {
    const layout = LAYOUT_MODES[Number(key) - 1];
    if (/^[1-3]$/.test(key) && layout && !e.shiftKey && !e.altKey) {
      view.setLayout(layout);
    } else if (e.altKey && e.code === 'KeyS') {
      // ⌥ を押すと e.key は「ß」になるので、キーの位置で見る
      view.toggleSidebar();
    } else if ((key === 'k' || key === 'f') && !e.shiftKey) {
      useSearchStore.getState().openPalette();
    } else if (key === 'i') {
      view.toggleInspector();
    } else if (key === '+' || key === '=' || key === ';') {
      view.setThumbSize(view.thumbSize + 1);
    } else if (key === '-') {
      view.setThumbSize(view.thumbSize - 1);
    } else if (key === 'a' && !e.shiftKey) {
      // ふだんはメニューの「すべてを選択」が先に受ける（selectAllEntries）。ページに届いたときだけここ
      if (!isLibraryListVisible(view)) {
        return false;
      }
      view.setSelection(selectAll(ids));
    } else if (key === 'Enter' && entries.length > 0 && kind !== 'trash') {
      playSelection(entries);
    } else if (e.altKey && e.code === 'KeyE' && !e.shiftKey) {
      // レシピを適用する（M14。⌥ を押すと e.key が変わるので、キーの位置で見る）
      if (entries.length === 0 || kind === 'trash') {
        return false;
      }
      void pickRecipeAndApply(entries);
    } else if (key === 'e' && e.shiftKey) {
      // 書き出し：ゴミ箱の中では出さない（項目のメニューと同じ。M15 段 3 の検証後の修正）
      if (kind === 'trash') {
        return false;
      }
      void exportEntries(entries);
    } else if (key === 'e' && !e.altKey) {
      // 画像エディタ（M12）：画像 1 件のときだけ（ゴミ箱の中・ユニットでは開かない）
      const only = entries.length === 1 ? entries[0] : undefined;
      const item =
        only !== undefined && !isUnitEntry(only) && kind !== 'trash' ? getCached(only) : undefined;
      if (!item || !canEdit(item)) {
        return false;
      }
      void openEditor(item);
    } else if (key === 'g' && e.shiftKey) {
      void dissolveUnits(entries);
    } else if (key === 'g' && entries.length > 0 && kind !== 'trash') {
      void groupEntries(entries);
    } else if (key === 'Backspace' && entries.length > 0) {
      void (kind === 'trash' ? restoreEntries(entries) : trashEntries(entries));
    } else if (key === 'ArrowUp' && kind === 'unit') {
      view.back();
    } else if ((key === 'ArrowLeft' || key === 'ArrowRight') && e.altKey && kind === 'unit') {
      if (viewedSetUnit() !== null) {
        void moveWithinUnit(entries, key === 'ArrowLeft' ? -1 : 1);
      }
    } else if (key === 'n' && e.shiftKey) {
      // 新しいフォルダ：フォルダを開いていればその中、でなければいちばん上
      const parentId = view.view.kind === 'folder' ? view.view.id : null;
      if (parentId !== null) {
        useSidebarStore.getState().setExpanded(parentId, true);
      }
      useSidebarStore.getState().setEditing({ kind: 'create', parentId });
    } else {
      return false;
    }
    return true;
  }

  if (e.ctrlKey && key === 'Enter') {
    const target = document.querySelector<HTMLElement>(`[data-entry="${focus ?? -1}"]`);
    if (target && entries.length > 0) {
      openMenuBelow(target, ja.itemMenu.label, itemMenu(entries));
      return true;
    }
    return false;
  }
  if (e.ctrlKey || e.altKey) {
    return false;
  }

  // クイックルックの動画・音声のシーク（, . で 1 コマ、⇧, ⇧. で 1 秒、J・L で 5 秒、K で再生／一時停止。L の試聴より
  // 先。メニューが送った L は試聴のまま。ADR-230）。
  // アニメ画像・Aseprite・格子スプライト表示中は , / . で一時停止＋前後 1 コマ送り（M29-2）。
  if (view.quickLook) {
    const action = seekKeyAction(e);
    if (action !== null) {
      const target = quickLookSeekTarget();
      if (target !== null) {
        applySeekAction(action, target);
        return true;
      }
      if (action.kind === 'frame') {
        const animTarget = quickLookAnimTarget();
        if (animTarget !== null && animTarget.step(action.dir)) {
          return true;
        }
      }
    }
  }

  if (key === 'ArrowRight' || key === 'ArrowLeft') {
    if (ids.length === 0) {
      return false;
    }
    const delta = key === 'ArrowRight' ? 1 : -1;
    view.setSelection(
      e.shiftKey ? extendBy(view.selection, delta, ids) : moveFocus(view.selection, delta, ids),
    );
    return true;
  }
  if (key === 'ArrowDown' || key === 'ArrowUp') {
    if (ids.length === 0) {
      return false;
    }
    const dir = key === 'ArrowDown' ? 1 : -1;
    const current = focus === null ? -1 : ids.indexOf(focus);
    // 何も選んでいなければ先頭から
    const target = current < 0 ? 0 : verticalTarget(current, dir);
    if (target !== null) {
      const delta = target - Math.max(0, current);
      view.setSelection(
        e.shiftKey ? extendBy(view.selection, delta, ids) : moveFocus(view.selection, delta, ids),
      );
    }
    return true;
  }
  if (key === ' ') {
    if (focus === null || isUnitEntry(focus)) {
      return false;
    }
    view.setQuickLook(!view.quickLook);
    return true;
  }
  if (key === 'Enter' && focus !== null && isUnitEntry(focus)) {
    view.openUnit(unitIdOf(focus));
    return true;
  }
  if (key === 'Escape') {
    if (view.quickLook) {
      view.setQuickLook(false);
    } else {
      view.select(null);
    }
    return true;
  }
  if (key === 'l') {
    // ループを試聴（もう一度で止める。選んでいなくても、試聴していれば止める。M11）
    const item = focus !== null && !isUnitEntry(focus) ? getCached(focus) : undefined;
    return toggleAuditionKey(item ? item.id : null, item?.kind);
  }
  if (entries.length === 0 || kind === 'trash') {
    return false;
  }
  if (/^[0-5]$/.test(key)) {
    void setRating(entries, Number(key));
    return true;
  }
  if (key === 't') {
    focusTagInput();
    return true;
  }
  if (key === 'f') {
    void pickFolderFor(entries);
    return true;
  }
  if (key === 'p') {
    void pickPlaylistFor(entries);
    return true;
  }
  if (key === 'Backspace') {
    if (kind === 'folder') {
      void removeFromViewedFolder(entries);
      return true;
    }
    if (kind === 'unit' && viewedSetUnit() !== null) {
      void removeFromViewedUnit(entries);
      return true;
    }
  }
  return false;
}

/** キー操作を受け付ける。 */
export function useLibraryKeys(): void {
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (handleLibraryKey(e)) {
        e.preventDefault();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);
}
