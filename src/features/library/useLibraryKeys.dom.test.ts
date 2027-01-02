import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { ItemSummaryDto } from '../../ipc/items';
import { getCached } from '../../stores/itemCache';
import { useImportStore } from '../../stores/importStore';
import { useLibraryStore } from '../../stores/libraryStore';
import { useViewStore } from '../../stores/viewStore';
import { setVerticalNavigator } from './navigation';
import { EMPTY_SELECTION, selectOne } from './selection';
import { handleLibraryKey, selectAllEntries } from './useLibraryKeys';
import { toggleAuditionKey } from '../asset/auditionStore';
import { openEditor } from '../editor/editorKinds';
import { exportEntries } from './exportActions';
import { markReplayed } from '../../lib/keys';
import type { SeekTarget } from '../../lib/seekKeys';
import { registerQuickLookAnim, registerQuickLookMedia } from './quickLookMedia';

vi.mock('../asset/auditionStore', () => ({ toggleAuditionKey: vi.fn(() => true) }));
vi.mock('./exportActions', () => ({ exportEntries: vi.fn(async () => undefined) }));
vi.mock('../editor/editorKinds', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../editor/editorKinds')>()),
  openEditor: vi.fn(async () => undefined),
}));
vi.mock('../../stores/itemCache', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../stores/itemCache')>()),
  getCached: vi.fn(),
}));

function press(init: KeyboardEventInit): boolean {
  return handleLibraryKey(new KeyboardEvent('keydown', { cancelable: true, ...init }));
}

describe('handleLibraryKey（M9 で足したキー）', () => {
  beforeEach(() => {
    useLibraryStore.setState({
      status: 'open',
      list: { ids: Uint32Array.from([10, 20, 30, 40]), aspects: new Uint16Array(4), groups: [] },
    });
    useImportStore.setState({ phase: 'idle' });
    useViewStore.setState({
      selection: EMPTY_SELECTION,
      playlist: null,
      layout: 'justify',
      sidebar: true,
    });
  });

  afterEach(() => setVerticalNavigator(null));

  it('⌘1〜⌘3 で表示形式を変える', () => {
    expect(press({ key: '3', code: 'Digit3', metaKey: true })).toBe(true);
    expect(useViewStore.getState().layout).toBe('list');
    press({ key: '2', code: 'Digit2', metaKey: true });
    expect(useViewStore.getState().layout).toBe('grid');
    press({ key: '1', code: 'Digit1', metaKey: true });
    expect(useViewStore.getState().layout).toBe('justify');
  });

  it('⌘⌥S でサイドバーを切り替える（⌥ で文字が変わってもキーの位置で見る）', () => {
    expect(press({ key: 'ß', code: 'KeyS', metaKey: true, altKey: true })).toBe(true);
    expect(useViewStore.getState().sidebar).toBe(false);
    press({ key: 'ß', code: 'KeyS', metaKey: true, altKey: true });
    expect(useViewStore.getState().sidebar).toBe(true);
  });

  it('↑↓ は描いている側が決めた行へ移り、⇧ で範囲を広げる', () => {
    // 2 列のグリッドのつもり
    setVerticalNavigator((index, dir) => {
      const next = index + dir * 2;
      return next >= 0 && next < 4 ? next : null;
    });
    // 何も選んでいなければ先頭
    press({ key: 'ArrowDown' });
    expect(useViewStore.getState().selection.focus).toBe(10);
    press({ key: 'ArrowDown' });
    expect(useViewStore.getState().selection.ids).toEqual([30]);
    // いちばん下ではそのまま
    press({ key: 'ArrowDown' });
    expect(useViewStore.getState().selection.ids).toEqual([30]);
    useViewStore.setState({ selection: selectOne(40) });
    press({ key: 'ArrowUp', shiftKey: true });
    expect(useViewStore.getState().selection.ids).toEqual([40, 30, 20]);
  });
});

// design.md §6：L で選んでいる音声のループを試聴（もう一度で止める）
describe('handleLibraryKey（L：ループを試聴。M11）', () => {
  const toggle = vi.mocked(toggleAuditionKey);
  const cached = vi.mocked(getCached);

  beforeEach(() => {
    useLibraryStore.setState({
      status: 'open',
      list: { ids: Uint32Array.from([10, 20]), aspects: new Uint16Array(2), groups: [] },
    });
    useImportStore.setState({ phase: 'idle' });
    useViewStore.setState({ selection: selectOne(20), playlist: null, view: { kind: 'all' } });
    toggle.mockReset();
    toggle.mockReturnValue(true);
    cached.mockReset();
    cached.mockImplementation(
      (id) => ({ id, kind: id === 20 ? 'audio' : 'image' }) as ItemSummaryDto,
    );
  });

  it('選んでいるものとその種類を試聴の API に渡す（扱ったら true）', () => {
    expect(press({ key: 'l', code: 'KeyL' })).toBe(true);
    expect(toggle).toHaveBeenCalledWith(20, 'audio');
    // ⇧ を押していても大文字でも同じ
    useViewStore.setState({ selection: selectOne(10) });
    expect(press({ key: 'L', code: 'KeyL', shiftKey: true })).toBe(true);
    expect(toggle).toHaveBeenLastCalledWith(10, 'image');
  });

  it('何も選んでいなくても渡す（試聴していれば止める）。関数が扱わなければ false', () => {
    useViewStore.setState({ selection: EMPTY_SELECTION });
    toggle.mockReturnValue(false);
    expect(press({ key: 'l', code: 'KeyL' })).toBe(false);
    expect(toggle).toHaveBeenCalledWith(null, undefined);
  });

  it('⌘L・⌃L・⌥L と、文字を入力している箇所では受けない', () => {
    expect(press({ key: 'l', code: 'KeyL', metaKey: true })).toBe(false);
    expect(press({ key: 'l', code: 'KeyL', ctrlKey: true })).toBe(false);
    expect(press({ key: '¬', code: 'KeyL', altKey: true })).toBe(false);
    const input = document.createElement('input');
    document.body.append(input);
    expect(
      handleLibraryKey(
        Object.defineProperty(new KeyboardEvent('keydown', { key: 'l' }), 'target', {
          value: input,
        }),
      ),
    ).toBe(false);
    input.remove();
    expect(toggle).not.toHaveBeenCalled();
  });
});

// design.md §3.1：⌘E で画像エディタ（M12。画像 1 件のときだけ）
describe('handleLibraryKey（⌘E：編集…。M12）', () => {
  const cached = vi.mocked(getCached);
  const open = vi.mocked(openEditor);

  beforeEach(() => {
    useLibraryStore.setState({
      status: 'open',
      list: { ids: Uint32Array.from([10, 20]), aspects: new Uint16Array(2), groups: [] },
    });
    useImportStore.setState({ phase: 'idle' });
    useViewStore.setState({ selection: selectOne(10), playlist: null, view: { kind: 'all' } });
    open.mockClear();
    cached.mockReset();
    cached.mockImplementation(
      (id) => ({ id, kind: id === 20 ? 'video' : id === 30 ? 'audio' : 'image' }) as ItemSummaryDto,
    );
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('画像 1 件を選んでいれば開く', () => {
    expect(press({ key: 'e', code: 'KeyE', metaKey: true })).toBe(true);
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ id: 10 }));
  });

  it('音声 1 件でも開く（M13 の G9）', () => {
    useViewStore.setState({ selection: selectOne(30) });
    expect(press({ key: 'e', code: 'KeyE', metaKey: true })).toBe(true);
    expect(open).toHaveBeenCalledWith(expect.objectContaining({ id: 30, kind: 'audio' }));
  });

  it('開けない種類（動画）・複数・ゴミ箱の中では開かない', () => {
    useViewStore.setState({ selection: selectOne(20) });
    expect(press({ key: 'e', code: 'KeyE', metaKey: true })).toBe(false);
    useViewStore.setState({ selection: { ids: [10, 20], anchor: 10, focus: 20 } });
    expect(press({ key: 'e', code: 'KeyE', metaKey: true })).toBe(false);
    useViewStore.setState({ selection: selectOne(10), view: { kind: 'trash' } });
    expect(press({ key: 'e', code: 'KeyE', metaKey: true })).toBe(false);
    expect(open).not.toHaveBeenCalled();
  });

  it('画像エディタを開いている間は、ライブラリのキーを受けない', () => {
    const editor = document.createElement('div');
    editor.setAttribute('data-editor', '');
    document.body.append(editor);
    expect(press({ key: '1', code: 'Digit1', metaKey: true })).toBe(false);
    expect(press({ key: 'e', code: 'KeyE', metaKey: true })).toBe(false);
  });

  it('トリアージを開いている間は、背後のライブラリキー（⌘A・矢印・単一キー・Space）を受けない', () => {
    const triage = document.createElement('div');
    triage.setAttribute('data-triage', 'true');
    document.body.append(triage);
    expect(selectAllEntries(document.body)).toBe(false);
    expect(press({ key: 'a', code: 'KeyA', metaKey: true })).toBe(false);
    expect(press({ key: 'ArrowRight' })).toBe(false);
    expect(press({ key: ' ' })).toBe(false);
    expect(press({ key: '4', code: 'Digit4' })).toBe(false);
    expect(press({ key: 't', code: 'KeyT' })).toBe(false);
    expect(press({ key: 'f', code: 'KeyF' })).toBe(false);
    expect(press({ key: 'Escape' })).toBe(false);
  });
});

// ⌘⇧E：書き出す…（M9）。ゴミ箱の中では出さない（M15 段 3 の検証後の修正。項目のメニューと同じ）
describe('handleLibraryKey（⌘⇧E：書き出す…）', () => {
  const exporting = vi.mocked(exportEntries);

  beforeEach(() => {
    useLibraryStore.setState({
      status: 'open',
      list: { ids: Uint32Array.from([10, 20]), aspects: new Uint16Array(2), groups: [] },
    });
    useImportStore.setState({ phase: 'idle' });
    exporting.mockClear();
  });

  it('選んだものを書き出し、ゴミ箱の中では書き出さない', () => {
    useViewStore.setState({ selection: selectOne(10), playlist: null, view: { kind: 'all' } });
    expect(press({ key: 'E', code: 'KeyE', metaKey: true, shiftKey: true })).toBe(true);
    expect(exporting).toHaveBeenCalledTimes(1);
    useViewStore.setState({ selection: selectOne(10), view: { kind: 'trash' } });
    expect(press({ key: 'E', code: 'KeyE', metaKey: true, shiftKey: true })).toBe(false);
    expect(exporting).toHaveBeenCalledTimes(1);
  });
});

// ADR-230：クイックルックの動画・音声のシークのキー
describe('handleLibraryKey（クイックルックのシーク）', () => {
  const toggle = vi.mocked(toggleAuditionKey);
  let target: SeekTarget & {
    seek: ReturnType<typeof vi.fn<(ms: number) => void>>;
    togglePlay: ReturnType<typeof vi.fn<() => void>>;
  };
  let unregister: (() => void) | null = null;

  beforeEach(() => {
    useLibraryStore.setState({
      status: 'open',
      list: { ids: Uint32Array.from([10, 20]), aspects: new Uint16Array(2), groups: [] },
    });
    useImportStore.setState({ phase: 'idle' });
    useViewStore.setState({
      selection: selectOne(20),
      playlist: null,
      view: { kind: 'all' },
      quickLook: true,
    });
    toggle.mockReset();
    toggle.mockReturnValue(true);
    target = {
      positionMs: () => 10_000,
      endMs: () => 60_000,
      seek: vi.fn<(ms: number) => void>(),
      pause: vi.fn(),
      togglePlay: vi.fn<() => void>(),
      frameMs: () => null,
    };
    unregister = registerQuickLookMedia(target);
  });

  afterEach(() => {
    unregister?.();
    useViewStore.setState({ quickLook: false });
  });

  it('J・L・⇧, ⇧. は動かし、K は再生／一時停止、, . は 0.1 秒（コマが分からないとき）', () => {
    expect(press({ key: 'l', code: 'KeyL' })).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(15_000);
    expect(press({ key: 'j', code: 'KeyJ' })).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(5_000);
    expect(press({ key: '>', code: 'Period', shiftKey: true })).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(11_000);
    expect(press({ key: ',', code: 'Comma' })).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(9_900);
    expect(press({ key: 'k', code: 'KeyK' })).toBe(true);
    expect(target.togglePlay).toHaveBeenCalledOnce();
    // L はシークになり、試聴を始めない
    expect(toggle).not.toHaveBeenCalled();
  });

  it('メニューが送った L は今どおり試聴の API へ（シークしない）', () => {
    const e = new KeyboardEvent('keydown', { key: 'l', code: 'KeyL', cancelable: true });
    markReplayed(e);
    expect(handleLibraryKey(e)).toBe(true);
    expect(toggle).toHaveBeenCalled();
    expect(target.seek).not.toHaveBeenCalled();
  });

  it('動画・音声を出していなければ（操作対象がない）今どおり', () => {
    unregister?.();
    expect(press({ key: ',', code: 'Comma' })).toBe(false);
    expect(press({ key: 'l', code: 'KeyL' })).toBe(true);
    expect(toggle).toHaveBeenCalled();
  });

  it('クイックルックを閉じていれば L は試聴', () => {
    useViewStore.setState({ quickLook: false });
    expect(press({ key: 'l', code: 'KeyL' })).toBe(true);
    expect(toggle).toHaveBeenCalled();
    expect(target.seek).not.toHaveBeenCalled();
  });

  it('スライダーの上では矢印をスライダーに任せ、esc・シークのキーは受ける', () => {
    const range = document.createElement('input');
    range.type = 'range';
    document.body.append(range);
    const on = (init: KeyboardEventInit) =>
      handleLibraryKey(
        Object.defineProperty(new KeyboardEvent('keydown', init), 'target', { value: range }),
      );
    expect(on({ key: 'ArrowRight' })).toBe(false);
    expect(useViewStore.getState().selection.focus).toBe(20);
    expect(on({ key: 'l', code: 'KeyL' })).toBe(true);
    expect(target.seek).toHaveBeenCalled();
    expect(on({ key: 'Escape' })).toBe(true);
    expect(useViewStore.getState().quickLook).toBe(false);
    range.remove();
  });

  it('クイックルックでアニメ画像を表示中は , / . がアニメの 1 コマ送りへ届き、1 コマ時は消費せず、動画・音声のシークは壊さない（M29-2）', () => {
    unregister?.();
    const animStep = vi.fn(() => true);
    const unregisterAnim = registerQuickLookAnim({ step: animStep, togglePlay: vi.fn() });

    expect(press({ key: ',', code: 'Comma' })).toBe(true);
    expect(animStep).toHaveBeenLastCalledWith(-1);
    expect(press({ key: '.', code: 'Period' })).toBe(true);
    expect(animStep).toHaveBeenLastCalledWith(1);

    // 1 コマタグ等で step が false を返したらイベントを消費しない
    animStep.mockReturnValueOnce(false);
    expect(press({ key: '.', code: 'Period' })).toBe(false);

    // 動画・音声のターゲットが優先される（既存挙動を維持）
    const unregMedia = registerQuickLookMedia(target);
    expect(press({ key: '.', code: 'Period' })).toBe(true);
    expect(target.pause).toHaveBeenCalledTimes(1);
    expect(target.seek).toHaveBeenCalledTimes(1);
    expect(animStep).toHaveBeenCalledTimes(3);

    unregMedia();
    unregisterAnim();
  });
});

describe('⌘A / selectAllEntries の一覧以外画面ガード（M27 段 3 回帰）', () => {
  beforeEach(() => {
    useLibraryStore.setState({
      status: 'open',
      list: { ids: Uint32Array.from([10, 20, 30]), aspects: new Uint16Array(3), groups: [] },
    });
    useImportStore.setState({ phase: 'idle' });
    useViewStore.setState({
      selection: EMPTY_SELECTION,
      playlist: null,
      downloads: false,
      tags: false,
      recipe: null,
      starterRecipes: false,
      quickLook: false,
    });
  });

  afterEach(() => {
    useViewStore.setState({
      selection: EMPTY_SELECTION,
      playlist: null,
      downloads: false,
      tags: false,
      recipe: null,
      starterRecipes: false,
    });
  });

  it('スターター集・タグ・レシピ等の表示中は ⌘A と selectAllEntries がバックグラウンドの一覧を全選択しない', () => {
    const blockedViews = [
      { starterRecipes: true },
      { tags: true },
      { recipe: 5 },
      { playlist: 2 },
      { downloads: true },
    ];
    for (const patch of blockedViews) {
      useViewStore.setState({
        selection: EMPTY_SELECTION,
        playlist: null,
        downloads: false,
        tags: false,
        recipe: null,
        starterRecipes: false,
        ...patch,
      });
      expect(selectAllEntries(document.body)).toBe(false);
      expect(press({ key: 'a', code: 'KeyA', metaKey: true })).toBe(false);
      expect(useViewStore.getState().selection.ids).toEqual([]);
    }

    // 通常の一覧画面に戻れば全選択できる
    useViewStore.setState({
      selection: EMPTY_SELECTION,
      playlist: null,
      downloads: false,
      tags: false,
      recipe: null,
      starterRecipes: false,
    });
    expect(selectAllEntries(document.body)).toBe(true);
    expect(useViewStore.getState().selection.ids).toEqual([10, 20, 30]);
    useViewStore.setState({ selection: EMPTY_SELECTION });
    expect(press({ key: 'a', code: 'KeyA', metaKey: true })).toBe(true);
    expect(useViewStore.getState().selection.ids).toEqual([10, 20, 30]);
  });
});
