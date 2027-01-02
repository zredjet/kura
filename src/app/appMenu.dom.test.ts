import type {
  CheckMenuItemOptions,
  MenuItemOptions,
  PredefinedMenuItemOptions,
  Submenu,
  SubmenuOptions,
} from '@tauri-apps/api/menu';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { applyPixelArtToSelection } from '../features/library/pixelArtMenu';
import { EMPTY_SELECTION } from '../features/library/selection';
import { createNew, openOther } from '../features/sidebar/LibrarySwitcher';
import { jaApp as jaA } from '../i18n/ja/app';
import { jaLibrary as jaL } from '../i18n/ja/library';
import { useImportStore } from '../stores/importStore';
import { useLibraryStore } from '../stores/libraryStore';
import { useSettingsStore } from '../stores/settingsStore';
import { useViewStore } from '../stores/viewStore';
import {
  HELP_MENU_ID,
  type MenuAction,
  WINDOW_MENU_ID,
  acceleratorOf,
  appMenuItems,
  audioFaceItemOptions,
  audioFaceSyncer,
  editorViewItemOptions,
  historyCommand,
  historyMenuState,
  historySyncer,
  imageEditorFileItems,
  imageLayerMenuItems,
  isImageLayerMenuActive,
  isTextTarget,
  libraryFileItems,
  libraryViewItems,
  pixelArtItemOptions,
  type PixelArtState,
  pixelArtSyncer,
  replayKey,
  runMenuAction,
  saveItemOptions,
  selectAllCommand,
  viewItemOptions,
} from './appMenu';
import { editorSelectAll } from '../features/editor/editorKeys';
import { useEditorStore } from '../features/editor/editorStore';
import { useImageStore } from '../features/editor/image/imageStore';
import { useNearDupStore } from '../features/nearDup/nearDupStore';
import { isReplayed } from '../lib/keys';

vi.mock('../features/library/pixelArtMenu', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../features/library/pixelArtMenu')>()),
  applyPixelArtToSelection: vi.fn(),
}));
vi.mock('../features/editor/editorKeys', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../features/editor/editorKeys')>()),
  editorSelectAll: vi.fn(() => false),
}));
vi.mock('../features/sidebar/LibrarySwitcher', () => ({
  openOther: vi.fn(),
  createNew: vi.fn(),
}));

type Item = MenuItemOptions | PredefinedMenuItemOptions | SubmenuOptions;

const STATE = { layout: 'justify', collapseUnits: false, sidebar: true } as const;
const PIXEL_ART = { enabled: true, current: null } as const;

function items(run: (action: MenuAction) => void = () => {}): Item[] {
  return appMenuItems(
    run,
    viewItemOptions(run, STATE, 'test'),
    pixelArtItemOptions(run, PIXEL_ART, 'test'),
  ) as Item[];
}

function submenu(text: string, run?: (action: MenuAction) => void): SubmenuOptions {
  const found = items(run).find((m) => 'text' in m && m.text === text);
  if (!found || !('items' in found)) {
    throw new Error(`メニュー「${text}」がない`);
  }
  return found as SubmenuOptions;
}

function entry(menu: SubmenuOptions, text: string): MenuItemOptions {
  const found = (menu.items as Item[]).find((i) => 'text' in i && i.text === text);
  if (!found) {
    throw new Error(`項目「${text}」がない`);
  }
  return found as MenuItemOptions;
}

describe('appMenuItems', () => {
  it('編集の「すべてを選択」は ⌘A の自前の項目で、押すと selectAll を呼ぶ', () => {
    const run = vi.fn();
    const selectAll = entry(submenu(jaA.appMenu.edit, run), jaA.appMenu.selectAll);

    expect(selectAll.accelerator).toBe('CmdOrCtrl+A');
    expect('item' in selectAll).toBe(false);
    selectAll.action?.('');
    expect(run).toHaveBeenCalledWith({ kind: 'selectAll' });
  });

  it('既定の「すべてを選択」（selectAll:）はどこにも置かない', () => {
    const all = items().flatMap((m) => ('items' in m ? ((m.items ?? []) as Item[]) : [m]));
    expect(all.some((i) => 'item' in i && i.item === 'SelectAll')).toBe(false);
    // 文字の編集に要る項目は既定のまま（取り消す・やり直すは M12 から自前）
    for (const kind of ['Cut', 'Copy', 'Paste'] as const) {
      expect(all.some((i) => 'item' in i && i.item === kind)).toBe(true);
    }
    for (const kind of ['Undo', 'Redo'] as const) {
      expect(all.some((i) => 'item' in i && i.item === kind)).toBe(false);
    }
  });

  it('編集の「取り消す」「やり直す」は ⌘Z・⇧⌘Z の自前の項目で、押すと history を呼ぶ（M12）', () => {
    const run = vi.fn();
    const edit = submenu(jaA.appMenu.edit, run);
    const undo = entry(edit, jaA.appMenu.undo);
    const redo = entry(edit, jaA.appMenu.redo);
    expect(undo.accelerator).toBe('CmdOrCtrl+Z');
    expect(redo.accelerator).toBe('CmdOrCtrl+Shift+Z');
    undo.action?.('');
    redo.action?.('');
    expect(run).toHaveBeenNthCalledWith(1, { kind: 'history', redo: false });
    expect(run).toHaveBeenNthCalledWith(2, { kind: 'history', redo: true });
    // 並びは既定のメニューと同じく編集の先頭
    expect((edit.items as Item[]).slice(0, 2)).toEqual([undo, redo]);
  });

  it('ファイルの「保存」「別名で保存…」は ⌘S・⌘⇧S で、作ったときは押せない（エディタを開くと押せる。M12）', () => {
    const run = vi.fn();
    const file = submenu(jaA.appMenu.file, run);
    const save = entry(file, jaA.appMenu.save);
    const saveAs = entry(file, jaA.appMenu.saveAs);
    expect([save.accelerator, saveAs.accelerator]).toEqual(['CmdOrCtrl+S', 'CmdOrCtrl+Shift+S']);
    expect([save.enabled, saveAs.enabled]).toEqual([false, false]);
    save.action?.('');
    saveAs.action?.('');
    expect(run).toHaveBeenNthCalledWith(1, {
      kind: 'key',
      spec: { key: 's', code: 'KeyS', meta: true },
    });
    expect(run).toHaveBeenNthCalledWith(2, {
      kind: 'key',
      spec: { key: 's', code: 'KeyS', meta: true, shift: true },
    });
  });

  it('項目の「編集…」は ⌘E で、押すと ⌘E を押したことにする（M12）', () => {
    const run = vi.fn();
    const edit = entry(submenu(jaA.appMenu.items, run), jaA.appMenu.editItem);
    expect(edit.accelerator).toBe('CmdOrCtrl+E');
    edit.action?.('');
    expect(run).toHaveBeenCalledWith({ kind: 'key', spec: { key: 'e', code: 'KeyE', meta: true } });
  });

  it('表示メニューは、エディタの間は ⌘0・⌘1・⌘+・⌘− と情報（M12）', () => {
    const run = vi.fn();
    const items = editorViewItemOptions(run, 'image') as Item[];
    const keyed = items.filter((i): i is MenuItemOptions => 'accelerator' in i);
    expect(keyed.map((i) => [i.text, i.accelerator])).toEqual([
      [jaA.appMenu.editorFit, 'CmdOrCtrl+0'],
      [jaA.appMenu.editorActualSize, 'CmdOrCtrl+1'],
      [jaA.appMenu.editorZoomIn, 'CmdOrCtrl+='],
      [jaA.appMenu.editorZoomOut, 'CmdOrCtrl+-'],
      [jaA.appMenu.editorInfo, 'CmdOrCtrl+I'],
    ]);
    keyed[1]?.action?.('');
    expect(run).toHaveBeenCalledWith({
      kind: 'key',
      spec: { key: '1', code: 'Digit1', meta: true },
    });
    expect(items.some((i) => 'item' in i && i.item === 'Fullscreen')).toBe(true);
  });

  it('表示メニューは、音声のエディタの間は ⌘0・⌘+・⌘− と情報（M13。100% はない）', () => {
    const run = vi.fn();
    const items = editorViewItemOptions(run, 'audio') as Item[];
    const keyed = items.filter((i): i is MenuItemOptions => 'accelerator' in i);
    expect(keyed.map((i) => [i.text, i.accelerator])).toEqual([
      [jaA.appMenu.editorFit, 'CmdOrCtrl+0'],
      [jaA.appMenu.editorZoomIn, 'CmdOrCtrl+='],
      [jaA.appMenu.editorZoomOut, 'CmdOrCtrl+-'],
      [jaA.appMenu.editorInfo, 'CmdOrCtrl+I'],
    ]);
    expect(items.some((i) => 'item' in i && i.item === 'Fullscreen')).toBe(true);
  });

  it('音声エディタの表示の面の切り替え（波形 ⌘1・スペクトル ⌘2・スペクトログラム ⌘3）はチェック項目で、押すとそのキー（M17 段 5・8）', () => {
    const run = vi.fn();
    const faces = audioFaceItemOptions(run, 'spectrum', 'test');
    expect([faces.wave.text, faces.wave.accelerator, faces.wave.checked]).toEqual([
      jaA.appMenu.editorWave,
      'CmdOrCtrl+1',
      false,
    ]);
    expect([faces.spectrum.accelerator, faces.spectrum.checked]).toEqual(['CmdOrCtrl+2', true]);
    faces.spectrum.action?.('');
    expect(run).toHaveBeenCalledWith({
      kind: 'key',
      spec: { key: '2', code: 'Digit2', meta: true },
    });
    expect([
      faces.spectrogram.text,
      faces.spectrogram.accelerator,
      faces.spectrogram.checked,
    ]).toEqual([jaA.appMenu.editorSpectrogram, 'CmdOrCtrl+3', false]);
    faces.spectrogram.action?.('');
    expect(run).toHaveBeenLastCalledWith({
      kind: 'key',
      spec: { key: '3', code: 'Digit3', meta: true },
    });
  });

  it('面の合わせ方：チェックを今の面に、全体・拡大・縮小はスペクトルのときだけ押せない。変わらなければ何もしない', () => {
    let face: 'wave' | 'spectrum' | 'spectrogram' = 'wave';
    const checked = { wave: vi.fn(), spectrum: vi.fn(), spectrogram: vi.fn() };
    const enabled = vi.fn();
    const sync = audioFaceSyncer(
      {
        faces: {
          wave: { setChecked: checked.wave },
          spectrum: { setChecked: checked.spectrum },
          spectrogram: { setChecked: checked.spectrogram },
        },
        zoomable: [{ setEnabled: enabled }, { setEnabled: enabled }],
      } as never,
      'wave',
      () => face,
    );
    sync(false);
    expect(checked.wave).not.toHaveBeenCalled();
    face = 'spectrum';
    sync(false);
    expect(checked.wave).toHaveBeenLastCalledWith(false);
    expect(checked.spectrum).toHaveBeenLastCalledWith(true);
    expect(enabled).toHaveBeenCalledTimes(2);
    expect(enabled).toHaveBeenLastCalledWith(false);
    // 押したあと（自分で反転する）は変わっていなくても合わせ直す
    sync(true);
    expect(checked.spectrum).toHaveBeenCalledTimes(2);
    // スペクトログラムは時間の表示範囲があるので、全体・拡大・縮小を押せる（M17 段 8）
    face = 'spectrogram';
    sync(false);
    expect(checked.spectrogram).toHaveBeenLastCalledWith(true);
    expect(checked.spectrum).toHaveBeenLastCalledWith(false);
    expect(enabled).toHaveBeenLastCalledWith(true);
  });

  it('表示メニューは、Submenu を渡せばそれを置き、渡さなければライブラリの内容', () => {
    const run = vi.fn();
    const view = viewItemOptions(run, STATE, 'test');
    const library = libraryViewItems(run, view) as Item[];
    const texts = (list: Item[]) =>
      list.map((i) => ('text' in i ? i.text : 'item' in i ? i.item : ''));
    expect(texts(submenu(jaA.appMenu.view).items as Item[])).toEqual(texts(library));
    expect(library[0]).toBe(view.layouts.justify);
    const swapped = { text: 'swapped' } as unknown as Submenu;
    const menus = appMenuItems(
      run,
      view,
      pixelArtItemOptions(run, PIXEL_ART, 'test'),
      undefined,
      swapped,
    );
    expect(menus).toContain(swapped);
  });

  it('ウインドウ・ヘルプのメニューは Tauri がそれと分かる ID を持つ', () => {
    expect(submenu(jaA.appMenu.window).id).toBe(WINDOW_MENU_ID);
    expect(submenu(jaA.appMenu.help).id).toBe(HELP_MENU_ID);
  });

  it('⌘ の付く操作はアクセラレータにし、押すとそのキーを押したことにする', () => {
    const run = vi.fn();
    const trash = entry(submenu(jaA.appMenu.items, run), jaA.appMenu.trash);
    expect(trash.accelerator).toBe('CmdOrCtrl+Backspace');
    trash.action?.('');
    expect(run).toHaveBeenCalledWith({
      kind: 'key',
      spec: { key: 'Backspace', code: 'Backspace', meta: true },
    });
  });

  it('1 文字のキーは表記だけ添えて、文字の入力を奪わない', () => {
    const tag = entry(submenu(jaA.appMenu.edit), `${jaA.appMenu.addTag}（T）`);
    expect(tag.accelerator).toBeUndefined();
  });

  it('項目の「ループを試聴（L）」は L を押したことにする（M11）', () => {
    const run = vi.fn();
    const audition = entry(submenu(jaA.appMenu.items, run), `${jaL.asset.menuAudition}（L）`);
    expect(audition.accelerator).toBeUndefined();
    audition.action?.('');
    expect(run).toHaveBeenCalledWith({ kind: 'key', spec: { key: 'l', code: 'KeyL' } });
  });

  it('項目の「ドット絵として表示 ▸」は評価の次にあり、自動・はい・いいえのチェック項目で、押すとその選択肢を適用する（M11）', () => {
    const run = vi.fn();
    const menu = submenu(jaA.appMenu.items, run).items as Item[];
    const at = menu.findIndex((i) => 'text' in i && i.text === jaL.mediaView.pixelArt);
    const before = menu[at - 1];
    expect(before && 'text' in before ? before.text : null).toBe(jaA.appMenu.rating);
    const pixel = menu[at] as SubmenuOptions;
    const choices = pixel.items as CheckMenuItemOptions[];
    expect(choices.map((c) => c.text)).toEqual([
      jaL.mediaView.pixelArtAuto,
      jaL.mediaView.pixelArtYes,
      jaL.mediaView.pixelArtNo,
    ]);
    expect(choices.every((c) => c.accelerator === undefined)).toBe(true);
    choices[1]?.action?.('');
    expect(run).toHaveBeenCalledWith({ kind: 'pixelArt', choice: 'yes' });
  });

  it('「ドット絵として表示 ▸」は画像を選んでいなければ無効、設定がそろっていればその値にチェック', () => {
    const off = pixelArtItemOptions(() => {}, { enabled: false, current: null }, 'test');
    expect(off.enabled).toBe(false);
    expect(off.items.map((c) => c.checked)).toEqual([false, false, false]);
    const on = pixelArtItemOptions(() => {}, { enabled: true, current: 'no' }, 'test');
    expect(on.enabled).toBe(true);
    expect(on.items.map((c) => c.checked)).toEqual([false, false, true]);
    // ID は読み込み直しても前のメニューの片付けと重ならないよう、呼ぶ側の接頭辞を付ける
    expect(on.id).toBe('test-pixel-art');
    expect(new Set(on.items.map((c) => c.id)).size).toBe(3);
  });

  it('「設定…」（⌘,）はライブラリを開いているときだけ設定のシートを開く（初回の画面ではシートがない）', () => {
    const run = vi.fn();
    const settings = entry(submenu(jaA.app.name, run), jaA.appMenu.settings);
    expect(settings.accelerator).toBe('CmdOrCtrl+,');
    settings.action?.('');
    expect(run).toHaveBeenCalledWith({ kind: 'command', id: 'settings' });
    // M11 の確認 F1：初回の画面で押すと、見えないまま開いたフラグが残り、次に開いたライブラリでいきなり出ていた
    useSettingsStore.setState({ open: false });
    useLibraryStore.setState({ status: 'none' });
    runMenuAction({ kind: 'command', id: 'settings' });
    expect(useSettingsStore.getState().open).toBe(false);
    useLibraryStore.setState({ status: 'open' });
    runMenuAction({ kind: 'command', id: 'settings' });
    expect(useSettingsStore.getState().open).toBe(true);
    useSettingsStore.setState({ open: false });
  });

  it('「ドット絵として表示 ▸」の選択肢は、一覧で選んでいる画像に適用する', () => {
    runMenuAction({ kind: 'pixelArt', choice: 'auto' });
    expect(applyPixelArtToSelection).toHaveBeenCalledWith('auto');
  });

  it('「ドット絵として表示 ▸」は選択が変わったら合わせ直し、押したあとは自分で反転したチェックを戻す', async () => {
    const setEnabled = vi.fn<(enabled: boolean) => Promise<void>>(async () => {});
    const checks = [0, 1, 2].map(() => vi.fn<(checked: boolean) => Promise<void>>(async () => {}));
    let state: PixelArtState = { enabled: false, current: null };
    const sync = pixelArtSyncer(
      { submenu: { setEnabled }, choices: checks.map((setChecked) => ({ setChecked })) },
      state,
      () => state,
    );
    sync(false);
    expect(setEnabled).not.toHaveBeenCalled();

    state = { enabled: true, current: 'yes' };
    sync(false);
    expect(setEnabled).toHaveBeenLastCalledWith(true);
    expect(checks.map((c) => c.mock.lastCall?.[0])).toEqual([false, true, false]);

    // 押したあと（設定はまだ届いていない）：変わっていなくても今の値に戻す
    checks.forEach((c) => c.mockClear());
    sync(false);
    expect(checks[1]).not.toHaveBeenCalled();
    sync(true);
    expect(checks.map((c) => c.mock.lastCall?.[0])).toEqual([false, true, false]);

    state = { enabled: false, current: null };
    sync(false);
    expect(setEnabled).toHaveBeenLastCalledWith(false);
    expect(checks.map((c) => c.mock.lastCall?.[0])).toEqual([false, false, false]);
  });

  it('表示形式は ⌘1〜⌘3 のチェック項目で、いまの形式にチェックが付く', () => {
    const view = viewItemOptions(() => {}, { ...STATE, layout: 'grid' }, 'test');
    expect(view.layouts.justify).toMatchObject({ accelerator: 'CmdOrCtrl+1', checked: false });
    expect(view.layouts.grid).toMatchObject({ accelerator: 'CmdOrCtrl+2', checked: true });
    expect(view.layouts.list).toMatchObject({ accelerator: 'CmdOrCtrl+3', checked: false });
    expect(view.sidebar).toMatchObject({
      text: jaA.appMenu.hideSidebar,
      accelerator: 'CmdOrCtrl+Alt+S',
    });
  });

  it('1 枚画像エディタ開中はファイルから ⇧⌘N を外し、項目をレイヤーメニュー（5 種ショートカット）へ切り替えてアクセラレータ重複ゼロ（M22 段 6）', () => {
    const run = vi.fn();
    const save = saveItemOptions(run);
    const libFile = libraryFileItems(run, save) as Item[];
    const imgFile = imageEditorFileItems(run, save) as Item[];
    expect(libFile.some((i) => 'text' in i && i.text === jaA.appMenu.newFolder)).toBe(true);
    expect(imgFile.some((i) => 'text' in i && i.text === jaA.appMenu.newFolder)).toBe(false);
    expect(imgFile.some((i) => 'accelerator' in i && i.accelerator === 'CmdOrCtrl+Shift+N')).toBe(
      false,
    );

    const layerItems = imageLayerMenuItems(run) as Item[];
    const keyed = layerItems.filter((i): i is MenuItemOptions => 'accelerator' in i);
    expect(keyed.map((i) => [i.text, i.accelerator])).toEqual([
      [jaA.appMenu.newPixelLayer, 'CmdOrCtrl+Shift+N'],
      [jaA.appMenu.duplicateLayer, 'CmdOrCtrl+J'],
      [jaA.appMenu.groupLayers, 'CmdOrCtrl+G'],
      [jaA.appMenu.ungroupLayer, 'CmdOrCtrl+Shift+G'],
      [jaA.appMenu.toggleClipLayer, 'CmdOrCtrl+Alt+G'],
      [jaA.appMenu.freeTransform, 'CmdOrCtrl+T'],
    ]);
    // 各項目が正しい修飾キーと code を送る
    keyed.forEach((k) => k.action?.(''));
    expect(run.mock.calls.map((c) => c[0])).toEqual([
      { kind: 'key', spec: { key: 'n', code: 'KeyN', meta: true, shift: true } },
      { kind: 'key', spec: { key: 'j', code: 'KeyJ', meta: true } },
      { kind: 'key', spec: { key: 'g', code: 'KeyG', meta: true } },
      { kind: 'key', spec: { key: 'g', code: 'KeyG', meta: true, shift: true } },
      { kind: 'key', spec: { key: 'g', code: 'KeyG', meta: true, alt: true } },
      { kind: 'key', spec: { key: 't', code: 'KeyT', meta: true } },
    ]);

    // 差し替え後のメニューバー全体でアクセラレータ重複が 0 件であることを確認
    const swappedFile = { text: jaA.appMenu.file, items: imgFile } as unknown as Submenu;
    const swappedView = {
      text: jaA.appMenu.view,
      items: editorViewItemOptions(run, 'image'),
    } as unknown as Submenu;
    const swappedLayer = { text: jaA.appMenu.layer, items: layerItems } as unknown as Submenu;
    const full = appMenuItems(
      run,
      viewItemOptions(run, STATE, 'test'),
      pixelArtItemOptions(run, PIXEL_ART, 'test'),
      undefined,
      swappedView,
      save,
      swappedFile,
      swappedLayer,
    ) as Item[];
    const accels: string[] = [];
    const collect = (list: Item[]) => {
      for (const it of list) {
        if ('accelerator' in it && it.accelerator) accels.push(it.accelerator);
        if ('items' in it && Array.isArray(it.items)) collect(it.items as Item[]);
      }
    };
    collect(full);
    expect(new Set(accels).size).toBe(accels.length);
  });

  it('isImageLayerMenuActive は 1 枚画像エディタ開完了後のみ true（閉・opening・音声・複数フレーム画像は false）', () => {
    expect(
      isImageLayerMenuActive({ phase: 'closed', kind: null, source: null }, { view: null }),
    ).toBe(false);
    expect(
      isImageLayerMenuActive({ phase: 'opening', kind: 'image', source: null }, { view: null }),
    ).toBe(false);
    expect(
      isImageLayerMenuActive({ phase: 'open', kind: 'audio', source: null }, { view: null }),
    ).toBe(false);
    expect(
      isImageLayerMenuActive(
        {
          phase: 'open',
          kind: 'image',
          source: {
            kind: 'image',
            width: 64,
            height: 64,
            frames: null,
            format: 'rgba8',
            audio: null,
          },
        },
        { view: null },
      ),
    ).toBe(true);
    expect(
      isImageLayerMenuActive(
        {
          phase: 'open',
          kind: 'image',
          source: {
            kind: 'frames',
            width: 64,
            height: 64,
            frames: 4,
            format: 'rgba8',
            audio: null,
          },
        },
        { view: null },
      ),
    ).toBe(false);
  });
});

describe('acceleratorOf', () => {
  it('修飾キーの順に並べ、修飾キーがなければ付けない', () => {
    expect(acceleratorOf({ key: 'g', code: 'KeyG', meta: true, shift: true })).toBe(
      'CmdOrCtrl+Shift+G',
    );
    expect(acceleratorOf({ key: 'Enter', code: 'Enter', meta: true })).toBe('CmdOrCtrl+Enter');
    expect(acceleratorOf({ key: '=', code: 'Equal', meta: true })).toBe('CmdOrCtrl+=');
    expect(acceleratorOf({ key: 't', code: 'KeyT' })).toBeUndefined();
  });
});

describe('replayKey', () => {
  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('フォーカスのある要素からキーのイベントを送り、window まで届く', () => {
    const button = document.createElement('button');
    document.body.append(button);
    button.focus();
    const seen: KeyboardEvent[] = [];
    const listener = (e: KeyboardEvent) => seen.push(e);
    window.addEventListener('keydown', listener);

    replayKey({ key: 's', code: 'KeyS', meta: true, alt: true });

    window.removeEventListener('keydown', listener);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({ key: 's', code: 'KeyS', metaKey: true, altKey: true });
    expect(seen[0]?.target).toBe(button);
    // メニューが送ったキーのフラグ（エディタの押している間だけのツールは、このキーでは替えない）
    expect(isReplayed(seen[0] as KeyboardEvent)).toBe(true);
  });
});

describe('selectAllCommand', () => {
  const ids = Uint32Array.from([10, 20, 30]);

  beforeEach(() => {
    useLibraryStore.setState({
      status: 'open',
      list: { ids, aspects: new Uint16Array(3), groups: [] },
    });
    useImportStore.setState({ phase: 'idle' });
    useViewStore.setState({ selection: EMPTY_SELECTION, playlist: null });
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('入力欄にフォーカスがあれば、その文字をすべて選び、一覧の選択は変えない', () => {
    const input = document.createElement('input');
    input.value = '旅行 鎌倉';
    document.body.append(input);
    input.focus();
    input.setSelectionRange(2, 2);

    selectAllCommand();

    expect(input.selectionStart).toBe(0);
    expect(input.selectionEnd).toBe(input.value.length);
    expect(useViewStore.getState().selection).toEqual(EMPTY_SELECTION);
  });

  it('複数行の入力欄でも文字をすべて選ぶ', () => {
    const area = document.createElement('textarea');
    area.value = '一行目\n二行目';
    document.body.append(area);
    area.focus();

    selectAllCommand();

    expect(area.selectionStart).toBe(0);
    expect(area.selectionEnd).toBe(area.value.length);
  });

  // M13：音声エディタを開いている間は、エディタの種類が全体を選ぶ（入力欄の文字が先）
  it('エディタの種類が受ければ、一覧は選ばない（入力欄の文字が先）', () => {
    vi.mocked(editorSelectAll).mockReturnValueOnce(true);
    selectAllCommand();
    expect(editorSelectAll).toHaveBeenCalled();
    expect(useViewStore.getState().selection).toEqual(EMPTY_SELECTION);
    vi.mocked(editorSelectAll).mockClear();
    const input = document.createElement('input');
    input.value = 'abc';
    document.body.append(input);
    input.focus();
    selectAllCommand();
    expect(editorSelectAll).not.toHaveBeenCalled();
  });

  it('入力欄の外なら一覧のすべてを選ぶ', () => {
    selectAllCommand();

    expect(useViewStore.getState().selection).toEqual({ ids: [10, 20, 30], anchor: 10, focus: 30 });
  });

  it('タイル（ボタン）にフォーカスがあっても一覧のすべてを選ぶ', () => {
    const tile = document.createElement('button');
    document.body.append(tile);
    tile.focus();

    selectAllCommand();

    expect(useViewStore.getState().selection.ids).toEqual([10, 20, 30]);
  });

  it('ダイアログ・メニュー・シアターが開いているあいだは何もしない', () => {
    for (const attr of ['data-sheet', 'data-theater']) {
      const el = document.createElement('div');
      el.setAttribute(attr, '');
      document.body.append(el);

      selectAllCommand();

      expect(useViewStore.getState().selection).toEqual(EMPTY_SELECTION);
      el.remove();
    }
    const menu = document.createElement('div');
    menu.setAttribute('role', 'menu');
    document.body.append(menu);
    selectAllCommand();
    expect(useViewStore.getState().selection).toEqual(EMPTY_SELECTION);
  });

  it('取り込みのシートを出しているあいだと、ライブラリを開いていないときは何もしない', () => {
    useImportStore.setState({ phase: 'sheet' });
    selectAllCommand();
    expect(useViewStore.getState().selection).toEqual(EMPTY_SELECTION);

    useImportStore.setState({ phase: 'idle' });
    useLibraryStore.setState({ status: 'none' });
    selectAllCommand();
    expect(useViewStore.getState().selection).toEqual(EMPTY_SELECTION);
  });

  it('プレイリストを開いているあいだは、見えていない一覧を選ばない', () => {
    useViewStore.setState({ playlist: 7 });

    selectAllCommand();

    expect(useViewStore.getState().selection).toEqual(EMPTY_SELECTION);
  });
});

describe('取り消す・やり直す（M12。エディタの中だけエディタへ）', () => {
  afterEach(() => {
    document.body.innerHTML = '';
    useEditorStore.setState({ phase: 'closed', kind: null, status: null });
    useImageStore.setState({ selection: null });
  });

  it('入力欄の中は文字の取り消し（execCommand）で、キーは送らない', () => {
    const input = document.createElement('input');
    document.body.append(input);
    input.focus();
    const exec = vi.fn(() => true);
    Object.defineProperty(document, 'execCommand', { value: exec, configurable: true });
    const seen: KeyboardEvent[] = [];
    const listener = (e: KeyboardEvent) => seen.push(e);
    window.addEventListener('keydown', listener);

    historyCommand(false);
    historyCommand(true);

    window.removeEventListener('keydown', listener);
    expect(exec.mock.calls).toEqual([['undo'], ['redo']]);
    expect(seen).toEqual([]);
  });

  it('入力欄の外は ⌘Z・⇧⌘Z を押したことにする（エディタのキーの処理が受ける）', () => {
    const button = document.createElement('button');
    document.body.append(button);
    button.focus();
    const seen: KeyboardEvent[] = [];
    const listener = (e: KeyboardEvent) => seen.push(e);
    window.addEventListener('keydown', listener, true);

    runMenuAction({ kind: 'history', redo: false });
    runMenuAction({ kind: 'history', redo: true });

    window.removeEventListener('keydown', listener, true);
    expect(seen.map((e) => [e.key, e.code, e.metaKey, e.shiftKey])).toEqual([
      ['z', 'KeyZ', true, false],
      ['z', 'KeyZ', true, true],
    ]);
  });

  it('押せるか：エディタの外と入力欄の中はいつも、エディタの中は取り消せる・やり直せるときだけ', () => {
    expect(historyMenuState(null)).toEqual({ undo: true, redo: true });
    useEditorStore.setState({
      phase: 'open',
      status: {
        rev: 3,
        head: 3,
        provisional: false,
        canUndo: true,
        canRedo: false,
        dirty: true,
        saving: null,
        needsReopen: false,
      },
    });
    expect(historyMenuState(null)).toEqual({ undo: true, redo: false });
    const input = document.createElement('input');
    document.body.append(input);
    expect(historyMenuState(input)).toEqual({ undo: true, redo: true });
    // 選択・スライダー・スイッチは文字を打たないので、エディタの取り消し
    const select = document.createElement('select');
    const range = document.createElement('input');
    range.type = 'range';
    const checkbox = document.createElement('input');
    checkbox.type = 'checkbox';
    for (const el of [select, range, checkbox]) {
      expect(historyMenuState(el)).toEqual({ undo: true, redo: false });
    }
    useEditorStore.setState({ status: null });
    expect(historyMenuState(document.body)).toEqual({ undo: false, redo: false });
  });

  it('画像エディタでは文書未編集（status.canUndo=false）でも選択範囲履歴があれば取り消す／やり直すを押せる（M21 段 5）', () => {
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      status: {
        rev: 0,
        head: 0,
        provisional: false,
        canUndo: false,
        canRedo: false,
        dirty: false,
        saving: null,
        needsReopen: false,
      },
    });
    useImageStore.setState({
      selection: {
        active: true,
        provisional: false,
        gen: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        width: 64,
        height: 32,
        tile: 256,
        bounds: { x: 0, y: 0, w: 16, h: 16 },
        tiles: [[0, 0]],
        empty: false,
        refine: { morph: 0, feather: null, invert: false },
        canUndo: true,
        canRedo: false,
        unifiedCanUndo: true,
        unifiedCanRedo: false,
      },
    });
    expect(historyMenuState(document.body)).toEqual({ undo: true, redo: false });

    // Redo のみある選択履歴
    useImageStore.setState({
      selection: {
        ...useImageStore.getState().selection!,
        active: false,
        empty: true,
        canUndo: false,
        canRedo: true,
        unifiedCanUndo: false,
        unifiedCanRedo: true,
      },
    });
    expect(historyMenuState(document.body)).toEqual({ undo: false, redo: true });

    // 音声エディタでは画像選択履歴を参照しない
    useEditorStore.setState({ kind: 'audio' });
    expect(historyMenuState(document.body)).toEqual({ undo: false, redo: false });
  });

  it('選択・スライダー・スイッチにフォーカスがあっても、取り消すはエディタへ（execCommand にしない）', () => {
    const exec = vi.fn(() => true);
    Object.defineProperty(document, 'execCommand', { value: exec, configurable: true });
    const seen: KeyboardEvent[] = [];
    const listener = (e: KeyboardEvent) => seen.push(e);
    window.addEventListener('keydown', listener, true);
    for (const make of [
      () => document.createElement('select'),
      () => Object.assign(document.createElement('input'), { type: 'range' }),
      () => Object.assign(document.createElement('input'), { type: 'checkbox' }),
    ]) {
      const el = make();
      document.body.append(el);
      historyCommand(false, el);
    }
    window.removeEventListener('keydown', listener, true);
    expect(exec).not.toHaveBeenCalled();
    expect(seen.map((e) => [e.key, e.metaKey])).toEqual([
      ['z', true],
      ['z', true],
      ['z', true],
    ]);
    expect(isTextTarget(Object.assign(document.createElement('input'), { type: 'search' }))).toBe(
      true,
    );
  });

  it('合わせる関数は、変わったときだけ項目を替える', () => {
    const undo = { setEnabled: vi.fn(async () => {}) };
    const redo = { setEnabled: vi.fn(async () => {}) };
    let state = { undo: true, redo: true };
    const sync = historySyncer({ undo, redo }, () => state);
    sync();
    sync();
    expect(undo.setEnabled).toHaveBeenCalledTimes(1);
    state = { undo: false, redo: true };
    sync();
    expect(undo.setEnabled).toHaveBeenLastCalledWith(false);
    expect(redo.setEnabled).toHaveBeenLastCalledWith(true);
  });

  it('トリアージ表示中は背景選択へのピクセルアート切替を抑止する（M28-1）', () => {
    vi.mocked(applyPixelArtToSelection).mockClear();
    const triage = document.createElement('div');
    triage.setAttribute('data-triage', 'true');
    document.body.append(triage);
    try {
      runMenuAction({ kind: 'pixelArt', choice: 'yes' });
      expect(applyPixelArtToSelection).not.toHaveBeenCalled();
    } finally {
      triage.remove();
    }
    runMenuAction({ kind: 'pixelArt', choice: 'yes' });
    expect(applyPixelArtToSelection).toHaveBeenCalledWith('yes');
  });

  it('フォント比較ビュー表示中は背景選択へのピクセルアート切替・折りたたみ切替・新規プレイリストを抑止する（M29-1）', () => {
    vi.mocked(applyPixelArtToSelection).mockClear();
    const beforeCollapse = useViewStore.getState().collapseUnits;
    const compare = document.createElement('div');
    compare.setAttribute('data-font-compare', 'true');
    document.body.append(compare);
    try {
      runMenuAction({ kind: 'pixelArt', choice: 'yes' });
      runMenuAction({ kind: 'command', id: 'collapseUnits' });
      expect(applyPixelArtToSelection).not.toHaveBeenCalled();
      expect(useViewStore.getState().collapseUnits).toBe(beforeCollapse);
    } finally {
      compare.remove();
    }
    runMenuAction({ kind: 'pixelArt', choice: 'yes' });
    expect(applyPixelArtToSelection).toHaveBeenCalledWith('yes');
  });

  it('ファイルメニューに「別のライブラリを開く…」「新しいライブラリを作る…」を置き、実行で切替ハンドラを呼ぶ（M28-2）', () => {
    vi.mocked(openOther).mockClear();
    vi.mocked(createNew).mockClear();
    const run = vi.fn();
    const save = saveItemOptions(run);
    for (const fileItems of [libraryFileItems(run, save), imageEditorFileItems(run, save)]) {
      const itemsList = fileItems as Item[];
      const openItem = itemsList.find((i) => 'text' in i && i.text === jaA.appMenu.openLibrary) as
        MenuItemOptions | undefined;
      const newItem = itemsList.find((i) => 'text' in i && i.text === jaA.appMenu.newLibrary) as
        MenuItemOptions | undefined;
      expect(openItem).toBeDefined();
      expect(newItem).toBeDefined();
      openItem?.action?.('');
      newItem?.action?.('');
    }
    expect(run).toHaveBeenCalledWith({ kind: 'command', id: 'openLibrary' });
    expect(run).toHaveBeenCalledWith({ kind: 'command', id: 'newLibrary' });

    runMenuAction({ kind: 'command', id: 'openLibrary' });
    runMenuAction({ kind: 'command', id: 'newLibrary' });
    expect(openOther).toHaveBeenCalledOnce();
    expect(createNew).toHaveBeenCalledOnce();

    // 類似画像整理の変更処理中はライブラリ切替を抑止する（M30）
    vi.mocked(openOther).mockClear();
    vi.mocked(createNew).mockClear();
    useNearDupStore.setState({ busyGroupKey: 'phash:1,2' });
    try {
      runMenuAction({ kind: 'command', id: 'openLibrary' });
      runMenuAction({ kind: 'command', id: 'newLibrary' });
      expect(openOther).not.toHaveBeenCalled();
      expect(createNew).not.toHaveBeenCalled();
    } finally {
      useNearDupStore.setState({ busyGroupKey: null });
    }
  });
});
