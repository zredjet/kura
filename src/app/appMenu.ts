import { isTauri } from '@tauri-apps/api/core';
import {
  CheckMenuItem,
  type CheckMenuItemOptions,
  Menu,
  MenuItem,
  type MenuItemOptions,
  type MenuOptions,
  PredefinedMenuItem,
  type PredefinedMenuItemOptions,
  Submenu,
  type SubmenuOptions,
} from '@tauri-apps/api/menu';

import { AUDIO_FACES, type AudioFace, useAudioStore } from '../features/editor/audio/audioStore';
import { editorSelectAll } from '../features/editor/editorKeys';
import { canSaveEditor, useEditorStore } from '../features/editor/editorStore';
import {
  isMultiFrameImage,
  resolveCurrentRemoveBackgroundTarget,
  runMlRemoveBackground,
  useImageStore,
} from '../features/editor/image/imageStore';
import { EDITOR_KINDS, type EditorKind } from '../features/editor/kindTraits';
import {
  applyPixelArtToSelection,
  PIXEL_ART_CHOICES,
  PIXEL_ART_LABELS,
  pixelArtMenuState,
} from '../features/library/pixelArtMenu';
import { selectAllEntries } from '../features/library/useLibraryKeys';
import { createPlaylistInteractive } from '../features/playlists/playlistActions';
import { createNew, openOther } from '../features/sidebar/LibrarySwitcher';
import { useFontCompareStore } from '../features/fontCompare/fontCompareStore';
import { useNearDupStore } from '../features/nearDup/nearDupStore';
import { useTriageStore } from '../features/triage/triageStore';
import { ja } from '../i18n/ja';
import type { AssetChoiceDto } from '../ipc/asset';
import { isTextEntry, markReplayed } from '../lib/keys';
import { useItemCacheVersion } from '../stores/itemCache';
import { useLibraryStore } from '../stores/libraryStore';
import { useSettingsStore } from '../stores/settingsStore';
import { type LayoutMode, useViewStore } from '../stores/viewStore';

/** Tauri が macOS の「ウインドウ」「ヘルプ」メニューとして扱う ID（`WINDOW_SUBMENU_ID`・`HELP_SUBMENU_ID`）。 */
export const WINDOW_MENU_ID = '__tauri_window_menu__';
export const HELP_MENU_ID = '__tauri_help_menu__';

type MenuItems = NonNullable<MenuOptions['items']>;

/** メニューの項目が押したことにするキー（design.md §6）。 */
export interface KeySpec {
  key: string;
  /** `KeyboardEvent.code`（⌥ を押すと `key` が変わるキーはこちらで見る）。 */
  code: string;
  meta?: boolean;
  shift?: boolean;
  alt?: boolean;
}

/** メニューから呼ぶ、キーではない操作。 */
export type MenuCommandId =
  'newPlaylist' | 'collapseUnits' | 'settings' | 'removeBackground' | 'openLibrary' | 'newLibrary';

/** メニューの項目を押したときにすること。 */
export type MenuAction =
  | { kind: 'selectAll' }
  /** 編集 › 取り消す・やり直す（M12。入力欄では文字の取り消し、ほかはエディタへ ⌘Z・⇧⌘Z を押したことにする）。 */
  | { kind: 'history'; redo: boolean }
  | { kind: 'key'; spec: KeySpec }
  | { kind: 'command'; id: MenuCommandId }
  /** 項目 › ドット絵として表示 ▸：一覧で選んでいる画像に適用する（キーがないので、キーを押したことにはしない）。 */
  | { kind: 'pixelArt'; choice: AssetChoiceDto };

export type RunMenuAction = (action: MenuAction) => void;

/** 表示メニューの、状態を持つ項目（チェックの付く表示形式・まとめて表示、文字の変わるサイドバー）。 */
export interface ViewItems {
  layouts: Record<LayoutMode, CheckMenuItemOptions | CheckMenuItem>;
  collapseUnits: CheckMenuItemOptions | CheckMenuItem;
  sidebar: MenuItemOptions | MenuItem;
}

/** 「ドット絵として表示 ▸」の状態：使えるか（一覧で画像を選んでいるか）と、チェックを付ける値（そろっていなければ null）。 */
export interface PixelArtState {
  enabled: boolean;
  current: AssetChoiceDto | null;
}

/** 「ドット絵として表示 ▸」の内容の型（選択肢は自動・はい・いいえのチェック項目）。 */
export type PixelArtOptions = Omit<SubmenuOptions, 'items'> & {
  id: string;
  items: CheckMenuItemOptions[];
};

/** 編集メニューの「取り消す」「やり直す」（自前の項目。押せるかは `historySyncer` が合わせる）。 */
export interface HistoryItems {
  undo: MenuItemOptions | MenuItem;
  redo: MenuItemOptions | MenuItem;
}

/** ファイルメニューの「保存」「別名で保存…」（画像エディタを開いている間だけ押せる。`installAppMenu` が合わせる）。 */
export interface SaveItems {
  save: MenuItemOptions | MenuItem;
  saveAs: MenuItemOptions | MenuItem;
}

/** ⌘ などの付いたキーを Tauri のアクセラレータの書き方にする。修飾キーがなければ undefined（文字の入力を奪わない）。 */
export function acceleratorOf(spec: KeySpec): string | undefined {
  if (!spec.meta) {
    return undefined;
  }
  const names: Record<string, string> = { Enter: 'Enter', Backspace: 'Backspace', ' ': 'Space' };
  const key = names[spec.key] ?? spec.key.toUpperCase();
  return ['CmdOrCtrl', spec.shift ? 'Shift' : '', spec.alt ? 'Alt' : '', key]
    .filter(Boolean)
    .join('+');
}

/** キーで動く項目。修飾キーのないキー（T・F・P・1〜5・Space）は表記だけ添えて、アクセラレータにしない。 */
function keyItem(run: RunMenuAction, text: string, spec: KeySpec, hint?: string): MenuItemOptions {
  const accelerator = acceleratorOf(spec);
  return {
    text: accelerator || !hint ? text : `${text}（${hint}）`,
    accelerator,
    action: () => run({ kind: 'key', spec }),
  };
}

const META = { meta: true } as const;

/** 表示メニューの、状態を持つ項目の内容（ID は読み込み直しても前のメニューの片付けと重ならないよう毎回変える）。 */
export function viewItemOptions(
  run: RunMenuAction,
  state: { layout: LayoutMode; collapseUnits: boolean; sidebar: boolean },
  idPrefix: string,
): {
  layouts: Record<LayoutMode, CheckMenuItemOptions>;
  collapseUnits: CheckMenuItemOptions;
  sidebar: MenuItemOptions;
} {
  const t = ja.appMenu;
  const layout = (mode: LayoutMode, digit: string): CheckMenuItemOptions => {
    const spec = { key: digit, code: `Digit${digit}`, ...META };
    return {
      id: `${idPrefix}-layout-${mode}`,
      text: ja.layouts[mode],
      checked: state.layout === mode,
      accelerator: acceleratorOf(spec),
      action: () => run({ kind: 'key', spec }),
    };
  };
  return {
    layouts: {
      justify: layout('justify', '1'),
      grid: layout('grid', '2'),
      list: layout('list', '3'),
    },
    collapseUnits: {
      id: `${idPrefix}-collapse-units`,
      text: ja.library.collapseUnits,
      checked: state.collapseUnits,
      action: () => run({ kind: 'command', id: 'collapseUnits' }),
    },
    sidebar: {
      id: `${idPrefix}-sidebar`,
      ...keyItem(run, state.sidebar ? t.hideSidebar : t.showSidebar, {
        key: 's',
        code: 'KeyS',
        meta: true,
        alt: true,
      }),
    },
  };
}

/**
 * 編集メニューの「取り消す」（⌘Z）・「やり直す」（⇧⌘Z）。既定の項目（undo:・redo:）は WebView の文字の取り消しにしか
 * 届かず画像エディタへ渡せないので、⌘A（ADR-76）と同じく自前の項目にする（M12。FR-EDIT-06）。
 */
export function historyItemOptions(run: RunMenuAction): {
  undo: MenuItemOptions;
  redo: MenuItemOptions;
} {
  const t = ja.appMenu;
  return {
    undo: {
      text: t.undo,
      accelerator: 'CmdOrCtrl+Z',
      action: () => run({ kind: 'history', redo: false }),
    },
    redo: {
      text: t.redo,
      accelerator: 'CmdOrCtrl+Shift+Z',
      action: () => run({ kind: 'history', redo: true }),
    },
  };
}

/**
 * ファイルメニューの「保存」（⌘S）・「別名で保存…」（⌘⇧S）（M12）。そのキーを押したことにする（エディタのキーの処理が
 * 受ける）。画像エディタを閉じている間は押せない（作ったときは押せない）。「保存」は保存していない変更がないときも
 * 押せない（`canSaveEditor`。元の形式に書けないときは押せる）。
 */
export function saveItemOptions(run: RunMenuAction): {
  save: MenuItemOptions;
  saveAs: MenuItemOptions;
} {
  const t = ja.appMenu;
  return {
    save: { ...keyItem(run, t.save, { key: 's', code: 'KeyS', ...META }), enabled: false },
    saveAs: {
      ...keyItem(run, t.saveAs, { key: 's', code: 'KeyS', meta: true, shift: true }),
      enabled: false,
    },
  };
}

/** 表示メニューの内容（ライブラリ）。 */
export function libraryViewItems(run: RunMenuAction, view: ViewItems): MenuItems {
  const t = ja.appMenu;
  return [
    view.layouts.justify,
    view.layouts.grid,
    view.layouts.list,
    { item: 'Separator' },
    keyItem(run, t.bigger, { key: '=', code: 'Equal', ...META }),
    keyItem(run, t.smaller, { key: '-', code: 'Minus', ...META }),
    { item: 'Separator' },
    view.collapseUnits,
    { item: 'Separator' },
    view.sidebar,
    keyItem(run, t.inspector, { key: 'i', code: 'KeyI', ...META }),
    { item: 'Separator' },
    { item: 'Fullscreen', text: t.fullscreen },
  ];
}

/** エディタの表示メニューの内容。 */
type EditorViewItems = (MenuItemOptions | PredefinedMenuItemOptions)[];

/**
 * 表示メニューの内容（エディタを開いている間。種類ごと。M12・M13）。どれもそのキーを押したことにする（エディタのキーの
 * 処理が受ける）。ライブラリの表示形式（⌘1〜⌘3）・サムネイルの大きさ（⌘+・⌘−）と重なるので、開いている間は差し替える。
 *
 * - 画像：⌘0 全体を表示・⌘1 実際のサイズ（100%）・⌘+ 拡大・⌘− 縮小・⌘I 情報。
 * - 音声：⌘0 全体を表示・⌘+ 拡大・⌘− 縮小・⌘I 情報（M13。⌘1 の 100% はない）。先頭に面の切り替え（波形 ⌘1・スペクトル
 *   ⌘2・スペクトログラム ⌘3）のチェック項目を足す（M17 段 5・8。チェック項目は実体で作るので `audioFaceItemOptions`）。
 */
const EDITOR_VIEW_ITEMS: Readonly<Record<EditorKind, (run: RunMenuAction) => EditorViewItems>> = {
  image: (run) => {
    const t = ja.appMenu;
    return [
      keyItem(run, t.editorFit, { key: '0', code: 'Digit0', ...META }),
      keyItem(run, t.editorActualSize, { key: '1', code: 'Digit1', ...META }),
      keyItem(run, t.editorZoomIn, { key: '=', code: 'Equal', ...META }),
      keyItem(run, t.editorZoomOut, { key: '-', code: 'Minus', ...META }),
      { item: 'Separator' },
      keyItem(run, t.editorInfo, { key: 'i', code: 'KeyI', ...META }),
      { item: 'Separator' },
      { item: 'Fullscreen', text: t.fullscreen },
    ];
  },
  audio: (run) => {
    const t = ja.appMenu;
    return [
      keyItem(run, t.editorFit, { key: '0', code: 'Digit0', ...META }),
      keyItem(run, t.editorZoomIn, { key: '=', code: 'Equal', ...META }),
      keyItem(run, t.editorZoomOut, { key: '-', code: 'Minus', ...META }),
      { item: 'Separator' },
      keyItem(run, t.editorInfo, { key: 'i', code: 'KeyI', ...META }),
      { item: 'Separator' },
      { item: 'Fullscreen', text: t.fullscreen },
    ];
  },
};

/** 表示メニューの内容（その種類のエディタを開いている間）。 */
export function editorViewItemOptions(run: RunMenuAction, kind: EditorKind): EditorViewItems {
  return EDITOR_VIEW_ITEMS[kind](run);
}

/** 音声エディタの表示の面の切り替え（波形 ⌘1・スペクトル ⌘2・スペクトログラム ⌘3。チェック項目。M17 段 5・8）。 */
export function audioFaceItemOptions(
  run: RunMenuAction,
  face: AudioFace,
  idPrefix: string,
): Record<AudioFace, CheckMenuItemOptions> {
  const item = (f: AudioFace, digit: string, text: string): CheckMenuItemOptions => {
    const spec = { key: digit, code: `Digit${digit}`, ...META };
    return {
      id: `${idPrefix}-audio-face-${f}`,
      text,
      checked: face === f,
      accelerator: acceleratorOf(spec),
      action: () => run({ kind: 'key', spec }),
    };
  };
  return {
    wave: item('wave', '1', ja.appMenu.editorWave),
    spectrum: item('spectrum', '2', ja.appMenu.editorSpectrum),
    spectrogram: item('spectrogram', '3', ja.appMenu.editorSpectrogram),
  };
}

/**
 * 音声エディタの表示メニューの、面で替わる部品（切り替えのチェックと、時間のウインドウのある面（波形・スペクトログラム）のときだけ
 * 押せる全体・拡大・縮小）。
 */
export interface AudioFaceMenuItems {
  faces: Record<AudioFace, Pick<CheckMenuItem, 'setChecked'>>;
  zoomable: readonly Pick<MenuItem, 'setEnabled'>[];
}

/**
 * 面の切り替えのチェックと、時間のウインドウのある面のときだけ押せる項目を今の面に合わせる関数（`force` は押したあと：自分で反転
 * するので）。
 */
export function audioFaceSyncer(
  items: AudioFaceMenuItems,
  shown: AudioFace,
  read: () => AudioFace = () => useAudioStore.getState().face,
): (force: boolean) => void {
  let last = shown;
  return (force) => {
    const face = read();
    if (!force && face === last) return;
    last = face;
    for (const f of AUDIO_FACES) void items.faces[f].setChecked(face === f);
    for (const item of items.zoomable) void item.setEnabled(face !== 'spectrum');
  };
}

/**
 * 項目メニューの「ドット絵として表示 ▸ 自動・はい・いいえ」の内容（design.md §3.1・§6。M11）。右クリックの同じ項目と同じく、
 * 一覧で選んでいる画像に適用する。画像を選んでいなければ ▸ ごと無効。ID は読み込み直しても前のメニューの片付けと
 * 重ならないよう毎回変える。
 */
export function pixelArtItemOptions(
  run: RunMenuAction,
  state: PixelArtState,
  idPrefix: string,
): PixelArtOptions {
  return {
    id: `${idPrefix}-pixel-art`,
    text: ja.mediaView.pixelArt,
    enabled: state.enabled,
    items: PIXEL_ART_CHOICES.map((choice) => ({
      id: `${idPrefix}-pixel-art-${choice}`,
      text: PIXEL_ART_LABELS[choice],
      checked: state.current === choice,
      action: () => run({ kind: 'pixelArt', choice }),
    })),
  };
}

/** ファイルメニューの内容（ライブラリ：⇧⌘N 新規フォルダを含む）。 */
export function libraryFileItems(run: RunMenuAction, save: SaveItems): MenuItems {
  const t = ja.appMenu;
  return [
    keyItem(run, t.import, { key: 'o', code: 'KeyO', ...META }),
    keyItem(run, t.newFolder, { key: 'n', code: 'KeyN', meta: true, shift: true }),
    { text: t.newPlaylist, action: () => run({ kind: 'command', id: 'newPlaylist' }) },
    { item: 'Separator' },
    save.save,
    save.saveAs,
    { item: 'Separator' },
    keyItem(run, t.export, { key: 'e', code: 'KeyE', meta: true, shift: true }),
    { item: 'Separator' },
    { text: t.openLibrary, action: () => run({ kind: 'command', id: 'openLibrary' }) },
    { text: t.newLibrary, action: () => run({ kind: 'command', id: 'newLibrary' }) },
    { item: 'Separator' },
    { item: 'CloseWindow', text: t.closeWindow },
  ];
}

/**
 * ファイルメニューの内容（1 枚画像エディタ開中。M22 段 6）：
 * ⇧⌘N は「レイヤー › 新規画素レイヤー」へ動的切替するため「新しいフォルダ」を外して重複アクセラレータを防ぐ。
 */
export function imageEditorFileItems(run: RunMenuAction, save: SaveItems): MenuItems {
  const t = ja.appMenu;
  return [
    keyItem(run, t.import, { key: 'o', code: 'KeyO', ...META }),
    { text: t.newPlaylist, action: () => run({ kind: 'command', id: 'newPlaylist' }) },
    { item: 'Separator' },
    save.save,
    save.saveAs,
    { item: 'Separator' },
    keyItem(run, t.export, { key: 'e', code: 'KeyE', meta: true, shift: true }),
    { item: 'Separator' },
    { text: t.openLibrary, action: () => run({ kind: 'command', id: 'openLibrary' }) },
    { text: t.newLibrary, action: () => run({ kind: 'command', id: 'newLibrary' }) },
    { item: 'Separator' },
    { item: 'CloseWindow', text: t.closeWindow },
  ];
}

/** 項目メニューの内容（ライブラリ）。 */
export function libraryItemsMenuItems(
  run: RunMenuAction,
  pixelArt: SubmenuOptions | Submenu,
): MenuItems {
  const t = ja.appMenu;
  return [
    keyItem(run, t.play, { key: 'Enter', code: 'Enter', ...META }),
    keyItem(run, t.quickLook, { key: ' ', code: 'Space' }, 'Space'),
    keyItem(run, t.editItem, { key: 'e', code: 'KeyE', ...META }),
    keyItem(run, t.applyRecipe, { key: 'e', code: 'KeyE', meta: true, alt: true }),
    keyItem(run, ja.asset.menuAudition, { key: 'l', code: 'KeyL' }, 'L'),
    { item: 'Separator' },
    keyItem(run, t.group, { key: 'g', code: 'KeyG', ...META }),
    keyItem(run, t.ungroup, { key: 'g', code: 'KeyG', meta: true, shift: true }),
    { item: 'Separator' },
    {
      text: t.rating,
      items: [0, 1, 2, 3, 4, 5].map((n) =>
        keyItem(
          run,
          n === 0 ? t.clearRating : t.stars(n),
          { key: String(n), code: `Digit${n}` },
          String(n),
        ),
      ),
    },
    pixelArt,
    { item: 'Separator' },
    keyItem(run, t.trash, { key: 'Backspace', code: 'Backspace', ...META }),
  ];
}

/**
 * レイヤーメニューの内容（1 枚画像エディタ開中。M22 段 6・M24 段 5）：
 * ライブラリの ⇧⌘N・⌘G・⇧⌘G 競合を解消し、レイヤー操作・自由変形（⌘T）の 6 種をネイティブメニューバーへ切り替える。
 */
export function imageLayerMenuItems(run: RunMenuAction): MenuItems {
  const t = ja.appMenu;
  return [
    keyItem(run, t.newPixelLayer, { key: 'n', code: 'KeyN', meta: true, shift: true }),
    keyItem(run, t.duplicateLayer, { key: 'j', code: 'KeyJ', ...META }),
    { item: 'Separator' },
    keyItem(run, t.groupLayers, { key: 'g', code: 'KeyG', ...META }),
    keyItem(run, t.ungroupLayer, { key: 'g', code: 'KeyG', meta: true, shift: true }),
    { item: 'Separator' },
    keyItem(run, t.toggleClipLayer, { key: 'g', code: 'KeyG', meta: true, alt: true }),
    { item: 'Separator' },
    keyItem(run, t.freeTransform, { key: 't', code: 'KeyT', ...META }),
    { item: 'Separator' },
    {
      text: t.removeBackground,
      action: () => run({ kind: 'command', id: 'removeBackground' }),
    },
  ];
}

/** ネイティブメニューをレイヤー操作モードへ切り替えるべきか（1 枚画像エディタ開完了後のみ true。m3）。 */
export function isImageLayerMenuActive(
  editor: Pick<
    ReturnType<typeof useEditorStore.getState>,
    'phase' | 'kind' | 'source'
  > = useEditorStore.getState(),
  image: Pick<ReturnType<typeof useImageStore.getState>, 'view'> = useImageStore.getState(),
): boolean {
  return (
    editor.phase === 'open' &&
    editor.kind === 'image' &&
    !isMultiFrameImage(image.view, editor.source)
  );
}

/**
 * メニューバーの内容。Tauri の既定のメニューと同じ項目を日本語で並べ、Kura の操作を足す（design.md §6）。
 * - 「すべてを選択」は既定の項目（`selectAll:`）をやめて自前の項目にする（ADR-76）。「取り消す」「やり直す」も自前
 *   （M12。`historyItemOptions`）。
 * - Kura の操作は、そのキーを押したことにする（`run` の `key`）。キーの処理と同じ場所で、同じ条件で動く。
 * - 表示・ファイル・項目（レイヤー）メニューは、エディタを開いている間だけ内容を差し替える。
 */
export function appMenuItems(
  run: RunMenuAction,
  view: ViewItems,
  pixelArt: SubmenuOptions | Submenu,
  history: HistoryItems = historyItemOptions(run),
  viewMenu?: Submenu,
  save: SaveItems = saveItemOptions(run),
  fileMenu?: Submenu,
  itemsMenu?: Submenu,
): MenuItems {
  const t = ja.appMenu;
  const app = ja.app.name;
  return [
    {
      text: app,
      items: [
        { item: { About: null }, text: t.about(app) },
        { item: 'Separator' },
        {
          text: t.settings,
          accelerator: 'CmdOrCtrl+,',
          action: () => run({ kind: 'command', id: 'settings' }),
        },
        { item: 'Separator' },
        { item: 'Services', text: t.services },
        { item: 'Separator' },
        { item: 'Hide', text: t.hide(app) },
        { item: 'HideOthers', text: t.hideOthers },
        { item: 'Separator' },
        { item: 'Quit', text: t.quit(app) },
      ],
    },
    fileMenu ?? { text: t.file, items: libraryFileItems(run, save) },
    {
      text: t.edit,
      items: [
        history.undo,
        history.redo,
        { item: 'Separator' },
        { item: 'Cut', text: t.cut },
        { item: 'Copy', text: t.copy },
        { item: 'Paste', text: t.paste },
        // ID は付けない（読み込み直したときに前のメニューの片付けでハンドラーが消されないように）
        {
          text: t.selectAll,
          accelerator: 'CmdOrCtrl+A',
          action: () => run({ kind: 'selectAll' }),
        },
        { item: 'Separator' },
        keyItem(run, t.addTag, { key: 't', code: 'KeyT' }, 'T'),
        keyItem(run, t.putInFolder, { key: 'f', code: 'KeyF' }, 'F'),
        keyItem(run, t.addToPlaylist, { key: 'p', code: 'KeyP' }, 'P'),
      ],
    },
    viewMenu ?? { text: t.view, items: libraryViewItems(run, view) },
    itemsMenu ?? { text: t.items, items: libraryItemsMenuItems(run, pixelArt) },
    {
      text: t.go,
      items: [
        keyItem(run, t.search, { key: 'k', code: 'KeyK', ...META }),
        keyItem(run, t.downloads, { key: 'd', code: 'KeyD', meta: true, shift: true }),
      ],
    },
    {
      id: WINDOW_MENU_ID,
      text: t.window,
      items: [
        { item: 'Minimize', text: t.minimize },
        { item: 'Maximize', text: t.zoom },
        { item: 'Separator' },
        { item: 'CloseWindow', text: t.closeWindow },
      ],
    },
    { id: HELP_MENU_ID, text: t.help, items: [] },
  ];
}

/** 入力欄の文字をすべて選ぶ。入力欄でなければ false。 */
export function selectAllText(target: Element | null): boolean {
  if (target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement) {
    target.select();
    return true;
  }
  if (target instanceof HTMLElement && target.isContentEditable) {
    window.getSelection()?.selectAllChildren(target);
    return true;
  }
  return false;
}

/**
 * 文字を編集する箇所（文字を打つ入力欄・テキストエリア・contenteditable）か。チェックボックス・スライダー・選択は含めない
 * （⌘Z はエディタへ。判定は画像エディタのキーと共有：`src/lib/keys.ts`）。
 */
export function isTextTarget(target: Element | null): boolean {
  return isTextEntry(target);
}

/**
 * 「取り消す」（⌘Z）・「やり直す」（⇧⌘Z）：入力欄にフォーカスがあれば文字の取り消し、なければ ⌘Z・⇧⌘Z を押したことに
 * する（画像エディタのキーの処理が受ける。エディタの外では何も受けない：ADR-117）。
 */
export function historyCommand(
  redo: boolean,
  target: Element | null = document.activeElement,
): void {
  if (isTextTarget(target)) {
    document.execCommand(redo ? 'redo' : 'undo');
    return;
  }
  replayKey({ key: 'z', code: 'KeyZ', meta: true, shift: redo }, target);
}

/** 「取り消す」「やり直す」を押せるか。 */
export interface HistoryState {
  undo: boolean;
  redo: boolean;
}

/**
 * 「取り消す」「やり直す」を押せるか：エディタの外・入力欄の中は押せる（文字の取り消し）。エディタの中は、取り消せる・
 * やり直せる編集操作があるときだけ（Rust の `status.canUndo`・`canRedo`、および画像エディタでは選択範囲履歴の
 * `selection.unifiedCanUndo` / `canUndo` も含む：M21 段 5）。
 */
export function historyMenuState(target: Element | null = document.activeElement): HistoryState {
  const s = useEditorStore.getState();
  if (s.phase === 'closed' || isTextTarget(target)) {
    return { undo: true, redo: true };
  }
  if (s.mlBusy) {
    return { undo: false, redo: false };
  }
  const sel = s.kind === 'image' ? useImageStore.getState().selection : null;
  return {
    undo: Boolean(s.status?.canUndo || sel?.unifiedCanUndo || sel?.canUndo),
    redo: Boolean(s.status?.canRedo || sel?.unifiedCanRedo || sel?.canRedo),
  };
}

/** 「取り消す」「やり直す」を今の状態に合わせる関数を作る（変わっていなければ何もしない）。 */
export function historySyncer(
  items: { undo: Pick<MenuItem, 'setEnabled'>; redo: Pick<MenuItem, 'setEnabled'> },
  read: () => HistoryState = historyMenuState,
): () => void {
  let last: HistoryState | null = null;
  return () => {
    const state = read();
    if (last && last.undo === state.undo && last.redo === state.redo) {
      return;
    }
    last = state;
    void items.undo.setEnabled(state.undo);
    void items.redo.setEnabled(state.redo);
  };
}

/**
 * 「すべてを選択」（⌘A）：入力欄にフォーカスがあればその文字を、なければ開いているエディタの種類（音声は全体を選ぶ。
 * M13）、受けなければ一覧のすべてを選ぶ（design.md §6）。
 */
export function selectAllCommand(target: Element | null = document.activeElement): void {
  if (!selectAllText(target) && !editorSelectAll()) {
    selectAllEntries(target);
  }
}

/**
 * キーを押したことにする：フォーカスのある要素（なければ body）にキーのイベントを送る。
 * ライブラリ・シアター・パレットなどのキーの処理が、ふだんと同じ条件で受け取る。
 */
export function replayKey(spec: KeySpec, target: Element | null = document.activeElement): void {
  const el = target instanceof HTMLElement ? target : document.body;
  const event = new KeyboardEvent('keydown', {
    key: spec.key,
    code: spec.code,
    metaKey: spec.meta ?? false,
    shiftKey: spec.shift ?? false,
    altKey: spec.alt ?? false,
    bubbles: true,
    cancelable: true,
  });
  // 離したキーは来ないので、押している間だけのツール（エディタの Space・⌥）には使わせない
  markReplayed(event);
  el.dispatchEvent(event);
}

/** メニューの項目を押したときの処理。 */
export function runMenuAction(action: MenuAction): void {
  const overlayOpen =
    typeof document !== 'undefined' &&
    document.querySelector('[data-triage], [data-font-compare], [data-near-dup]') !== null;
  const blockListMenus =
    typeof document !== 'undefined' &&
    document.querySelector('[data-font-compare], [data-near-dup]') !== null;
  if (action.kind === 'selectAll') {
    selectAllCommand();
  } else if (action.kind === 'history') {
    historyCommand(action.redo);
  } else if (action.kind === 'key') {
    replayKey(action.spec);
  } else if (action.kind === 'pixelArt') {
    if (!overlayOpen) {
      applyPixelArtToSelection(action.choice);
    }
  } else if (action.id === 'newPlaylist') {
    if (!blockListMenus) {
      void createPlaylistInteractive();
    }
  } else if (action.id === 'collapseUnits') {
    if (!blockListMenus) {
      useViewStore.getState().toggleCollapseUnits();
    }
  } else if (action.id === 'settings') {
    // 設定のシートは LibraryScreen の中にある。初回の画面で開いたマークを立てると、見えないまま残って次に開いた
    // ライブラリでいきなり出る（M11 の確認 F1）
    if (useLibraryStore.getState().status === 'open') {
      useSettingsStore.getState().show();
    }
  } else if (action.id === 'removeBackground') {
    if (isImageLayerMenuActive()) {
      void runMlRemoveBackground();
    }
  } else if (action.id === 'openLibrary') {
    if (useNearDupStore.getState().busyGroupKey === null) {
      void openOther();
    }
  } else if (action.id === 'newLibrary') {
    if (useNearDupStore.getState().busyGroupKey === null) {
      void createNew();
    }
  }
}

/** 選択・キャッシュが続けて変わっても、「ドット絵として表示 ▸」を合わせ直すのはこの間隔に 1 回（ms）。 */
const PIXEL_ART_SYNC_MS = 100;

/** 「ドット絵として表示 ▸」のメニューの部品（▸ の行と、選択肢の 3 つのチェック項目）。 */
export interface PixelArtMenuItems {
  submenu: Pick<Submenu, 'setEnabled'>;
  choices: readonly Pick<CheckMenuItem, 'setChecked'>[];
}

/**
 * 「ドット絵として表示 ▸」を今の選択に合わせる関数を作る（`shown` は作ったときの状態）。選んでいる画像がなければ
 * ▸ ごと無効、設定がそろっていればその値にチェック。変わっていなければ何もしない。チェック項目は押すと自分で
 * チェックを反転するので、押したあとは変わっていなくても合わせ直す（`force`）。
 */
export function pixelArtSyncer(
  items: PixelArtMenuItems,
  shown: PixelArtState,
  read: () => PixelArtState = pixelArtMenuState,
): (force: boolean) => void {
  let last = shown;
  return (force) => {
    const state = read();
    if (!force && last.enabled === state.enabled && last.current === state.current) {
      return;
    }
    last = state;
    void items.submenu.setEnabled(state.enabled);
    items.choices.forEach((item, i) => {
      void item.setChecked(state.current === PIXEL_ART_CHOICES[i]);
    });
  };
}

/** 出し入れする項目の実体。 */
type MenuObject = Submenu | MenuItem | PredefinedMenuItem | CheckMenuItem;

/** 項目の内容（オプション）を、Submenu に出し入れできる項目の実体にする（実体はそのまま）。 */
async function toMenuObjects(items: MenuItems): Promise<MenuObject[]> {
  const out: MenuObject[] = [];
  for (const item of items) {
    if (
      item instanceof MenuItem ||
      item instanceof CheckMenuItem ||
      item instanceof Submenu ||
      item instanceof PredefinedMenuItem
    ) {
      out.push(item);
    } else if ('item' in item) {
      out.push(await PredefinedMenuItem.new(item));
    } else if ('items' in item) {
      const sub = item as SubmenuOptions;
      out.push(
        await Submenu.new({
          ...sub,
          items: sub.items ? await toMenuObjects(sub.items) : [],
        }),
      );
    } else if (!('checked' in item) && !('icon' in item)) {
      out.push(await MenuItem.new(item as MenuItemOptions));
    }
  }
  return out;
}

/** メニューバーを差し替える。Tauri の外（ブラウザでの確認など）では何もしない。 */
export async function installAppMenu(): Promise<void> {
  if (!isTauri()) {
    return;
  }
  try {
    let view: {
      layouts: Record<LayoutMode, CheckMenuItem>;
      collapseUnits: CheckMenuItem;
      sidebar: MenuItem;
    } | null = null;
    let syncPixelArt: ((force: boolean) => void) | null = null;
    let pixelArtTimer: ReturnType<typeof setTimeout> | null = null;
    const schedulePixelArt = () => {
      pixelArtTimer ??= setTimeout(() => {
        pixelArtTimer = null;
        syncPixelArt?.(false);
      }, PIXEL_ART_SYNC_MS);
    };
    // チェックの付く項目は押すと自分でチェックを反転するので、押したあとと設定が変わったときに設定に合わせ直す
    const sync = () => {
      if (!view) {
        return;
      }
      const now = useViewStore.getState();
      for (const mode of ['justify', 'grid', 'list'] as const) {
        void view.layouts[mode].setChecked(now.layout === mode);
      }
      void view.collapseUnits.setChecked(now.collapseUnits);
      void view.sidebar.setText(now.sidebar ? ja.appMenu.hideSidebar : ja.appMenu.showSidebar);
    };
    const run: RunMenuAction = (action) => {
      runMenuAction(action);
      sync();
      if (action.kind === 'pixelArt') {
        syncPixelArt?.(true);
      }
    };
    const idPrefix = `view-${Date.now()}`;
    const options = viewItemOptions(run, useViewStore.getState(), idPrefix);
    view = {
      layouts: {
        justify: await CheckMenuItem.new(options.layouts.justify),
        grid: await CheckMenuItem.new(options.layouts.grid),
        list: await CheckMenuItem.new(options.layouts.list),
      },
      collapseUnits: await CheckMenuItem.new(options.collapseUnits),
      sidebar: await MenuItem.new(options.sidebar),
    };
    const pixelState = pixelArtMenuState();
    const pixelOptions = pixelArtItemOptions(run, pixelState, idPrefix);
    const choices = await Promise.all(pixelOptions.items.map((item) => CheckMenuItem.new(item)));
    const pixelArt = await Submenu.new({ ...pixelOptions, items: choices });
    syncPixelArt = pixelArtSyncer({ submenu: pixelArt, choices }, pixelState);
    const historyOptions = historyItemOptions(run);
    const history = {
      undo: await MenuItem.new(historyOptions.undo),
      redo: await MenuItem.new(historyOptions.redo),
    };
    const saveOptions = saveItemOptions(run);
    const save = {
      save: await MenuItem.new(saveOptions.save),
      saveAs: await MenuItem.new(saveOptions.saveAs),
    };
    const libraryView = await toMenuObjects(libraryViewItems(run, view));
    const editorViews = new Map<EditorKind, MenuObject[]>();
    let syncAudioFace: ((force: boolean) => void) | null = null;
    for (const kind of EDITOR_KINDS) {
      const objects = await toMenuObjects(editorViewItemOptions(run, kind));
      if (kind === 'audio') {
        // 面の切り替え（チェック項目の実体）を先頭に足し、全体・拡大・縮小（先頭の 3 つ）を面に合わせて押せなくする
        // （スペクトルの面には時間のウインドウがない）
        const face = useAudioStore.getState().face;
        const faceOptions = audioFaceItemOptions(
          (action) => {
            run(action);
            syncAudioFace?.(true);
          },
          face,
          idPrefix,
        );
        const faces = {
          wave: await CheckMenuItem.new(faceOptions.wave),
          spectrum: await CheckMenuItem.new(faceOptions.spectrum),
          spectrogram: await CheckMenuItem.new(faceOptions.spectrogram),
        };
        const zoomable = objects.slice(0, 3).filter((o): o is MenuItem => o instanceof MenuItem);
        syncAudioFace = audioFaceSyncer({ faces, zoomable }, face);
        const separator = await PredefinedMenuItem.new({ item: 'Separator' });
        editorViews.set(kind, [
          faces.wave,
          faces.spectrum,
          faces.spectrogram,
          separator,
          ...objects,
        ]);
      } else {
        editorViews.set(kind, objects);
      }
    }
    useAudioStore.subscribe((now, before) => {
      if (now.face !== before.face) syncAudioFace?.(false);
    });
    // ファイルメニューは「新しいフォルダ (⇧⌘N)」1 項目だけを remove / insert(1) で出し入れし、
    // `save.save` / `save.saveAs` の親付け替えや重複アクセラレータの一瞬の発生すら防ぐ
    const libraryFile = await toMenuObjects(libraryFileItems(run, save));
    const newFolderItem = libraryFile[1];
    const libraryItems = await toMenuObjects(libraryItemsMenuItems(run, pixelArt));
    const imageLayerItems = await toMenuObjects(imageLayerMenuItems(run));
    const removeBgItem = imageLayerItems[imageLayerItems.length - 1];
    const removeBgMenuItem = removeBgItem instanceof MenuItem ? removeBgItem : null;
    const otherLayerMenuItems = imageLayerItems
      .slice(0, -1)
      .filter((item): item is MenuItem => item instanceof MenuItem);
    let lastRemoveBgEnabled: boolean | null = null;
    let lastOtherLayerEnabled: boolean | null = null;
    const syncLayerMenuItems = () => {
      const active = isImageLayerMenuActive();
      const busy = useEditorStore.getState().mlBusy || useImageStore.getState().mlBusy !== null;
      const otherEnabled = active && !busy;
      if (otherEnabled !== lastOtherLayerEnabled) {
        lastOtherLayerEnabled = otherEnabled;
        for (const item of otherLayerMenuItems) {
          void item.setEnabled(otherEnabled);
        }
      }
      if (!removeBgMenuItem) return;
      const removeBgEnabled = active && resolveCurrentRemoveBackgroundTarget().ok;
      if (removeBgEnabled === lastRemoveBgEnabled) return;
      lastRemoveBgEnabled = removeBgEnabled;
      void removeBgMenuItem.setEnabled(removeBgEnabled);
    };
    const fileMenu = await Submenu.new({ text: ja.appMenu.file, items: libraryFile });
    const viewMenu = await Submenu.new({ text: ja.appMenu.view, items: libraryView });
    const itemsMenu = await Submenu.new({ text: ja.appMenu.items, items: libraryItems });
    const menu = await Menu.new({
      items: appMenuItems(run, view, pixelArt, history, viewMenu, save, fileMenu, itemsMenu),
    });
    await menu.setAsAppMenu();
    const syncHistory = historySyncer(history);
    syncHistory();
    syncLayerMenuItems();
    // エディタを開いている間は表示・ファイル・項目（レイヤー）メニューを動的に差し替える
    let shownKind: EditorKind | null = null;
    let shownLayerMenu = false;
    let newFolderAttached = Boolean(newFolderItem);
    let swapping = Promise.resolve();
    const swapView = (kind: EditorKind | null) => {
      if (kind === shownKind) {
        return;
      }
      shownKind = kind;
      swapping = swapping
        .then(async () => {
          for (const item of await viewMenu.items()) {
            await viewMenu.remove(item);
          }
          await viewMenu.append((kind && editorViews.get(kind)) || libraryView);
        })
        .catch((error: unknown) => console.warn('表示のメニューを替えられませんでした', error));
    };
    const swapLayerMenu = (active: boolean) => {
      if (active === shownLayerMenu) {
        return;
      }
      shownLayerMenu = active;
      swapping = swapping
        .then(async () => {
          if (active) {
            // 先にファイルメニューから ⇧⌘N を外してからレイヤーメニューへ ⇧⌘N・⌘G・⇧⌘G を移す
            if (newFolderItem && newFolderAttached) {
              await fileMenu.remove(newFolderItem);
              newFolderAttached = false;
            }
            for (const item of await itemsMenu.items()) {
              await itemsMenu.remove(item);
            }
            await itemsMenu.setText(ja.appMenu.layer);
            await itemsMenu.append(imageLayerItems);
          } else {
            // 先にレイヤーメニューを外してから項目メニュー・ファイルメニューの ⇧⌘N を戻す
            for (const item of await itemsMenu.items()) {
              await itemsMenu.remove(item);
            }
            await itemsMenu.setText(ja.appMenu.items);
            await itemsMenu.append(libraryItems);
            if (newFolderItem && !newFolderAttached) {
              await fileMenu.insert(newFolderItem, 1);
              newFolderAttached = true;
            }
          }
        })
        .catch((error: unknown) => console.warn('レイヤーのメニューを替えられませんでした', error));
    };
    const syncLayerMenu = () => {
      swapLayerMenu(isImageLayerMenuActive());
      syncLayerMenuItems();
    };
    /** 表示メニューに出す種類（閉じていればライブラリ）。 */
    const viewKind = (s: { phase: string; kind: EditorKind | null }) =>
      s.phase === 'closed' ? null : s.kind;
    // 「保存」は保存できるとき（保存していない変更がある・元の形式に書けない）だけ、「別名で保存…」は開いている間
    let canSave = false;
    useEditorStore.subscribe((now, before) => {
      if (viewKind(now) !== viewKind(before)) {
        swapView(viewKind(now));
      }
      if (
        now.phase !== before.phase ||
        now.kind !== before.kind ||
        now.source !== before.source ||
        now.doc !== before.doc ||
        now.mlBusy !== before.mlBusy
      ) {
        syncLayerMenu();
      }
      // 見本で編集（レシピのモード）では別名で保存を出さず、保存はレシピを保存のシート（M14 段 7）
      const saveAsOk = (st: typeof now) => st.phase === 'open' && !st.recipe && !st.mlBusy;
      if (saveAsOk(now) !== saveAsOk(before)) {
        void save.saveAs.setEnabled(saveAsOk(now));
      }
      const nowCanSave = now.recipe
        ? now.phase === 'open' && !now.sheet && !now.mlBusy
        : canSaveEditor(now);
      if (nowCanSave !== canSave) {
        canSave = nowCanSave;
        void save.save.setEnabled(nowCanSave);
      }
      if (
        now.phase !== before.phase ||
        now.status !== before.status ||
        now.mlBusy !== before.mlBusy
      ) {
        syncHistory();
      }
    });
    // 画像エディタ：選択範囲履歴同期・複数フレーム判定／対象レイヤー変化によるレイヤーメニュー同期
    useImageStore.subscribe((now, before) => {
      if (now.selection !== before.selection) {
        syncHistory();
      }
      if (
        now.view !== before.view ||
        now.selectedLayerId !== before.selectedLayerId ||
        now.compare !== before.compare ||
        now.mlBusy !== before.mlBusy
      ) {
        syncLayerMenu();
      }
    });
    // 入力欄に入った・出たら（入力欄の中は文字の取り消しなので押せる）
    document.addEventListener('focusin', syncHistory);
    document.addEventListener('focusout', () => setTimeout(syncHistory, 0));
    useViewStore.subscribe((now, before) => {
      if (
        now.layout !== before.layout ||
        now.collapseUnits !== before.collapseUnits ||
        now.sidebar !== before.sidebar
      ) {
        sync();
      }
      if (now.selection !== before.selection || now.view !== before.view) {
        schedulePixelArt();
      }
    });
    // 選んでいるものの概要が届いた・設定を変えて取り直したとき
    useItemCacheVersion.subscribe(schedulePixelArt);
    // トリアージ・フォント比較の開閉に合わせてドット絵サブメニューを有効／無効へ再同期する
    useTriageStore.subscribe((now, before) => {
      if (now.open !== before.open) {
        schedulePixelArt();
      }
    });
    useFontCompareStore.subscribe((now, before) => {
      if (now.open !== before.open) {
        schedulePixelArt();
      }
    });
    useNearDupStore.subscribe((now, before) => {
      if (now.open !== before.open) {
        schedulePixelArt();
      }
    });
  } catch (error) {
    console.warn('メニューを設定できませんでした', error);
  }
}
