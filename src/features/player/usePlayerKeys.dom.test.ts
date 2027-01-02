import { beforeEach, describe, expect, it, vi } from 'vitest';

import { markReplayed } from '../../lib/keys';

import type { ItemSummaryDto } from '../../ipc/items';
import { setRating } from '../library/actions';
import { openEditor } from '../editor/editorKinds';
import { cycleRepeat, toggleFullscreen, toggleShuffle } from './playerActions';
import { usePlayerStore } from './playerStore';
import { handlePlayerKey } from './usePlayerKeys';

const controller = vi.hoisted(() => ({
  pause: vi.fn(),
  togglePlay: vi.fn(),
  next: vi.fn(),
  prev: vi.fn(),
  nextUnit: vi.fn(),
  prevUnit: vi.fn(),
  stepImage: vi.fn(),
  item: vi.fn<(id: number) => Pick<ItemSummaryDto, 'id' | 'kind'> | undefined>(),
}));

const target = vi.hoisted(() => ({
  positionMs: vi.fn(() => 10_000),
  endMs: vi.fn<() => number | null>(() => 60_000),
  seek: vi.fn(),
  pause: vi.fn(),
  togglePlay: vi.fn(),
  frameMs: vi.fn<() => number | null>(() => null),
}));

vi.mock('./playerActions', () => ({
  cycleRepeat: vi.fn(),
  playerController: () => controller,
  theaterSeekTarget: () => target,
  toggleFullscreen: vi.fn(),
  toggleShuffle: vi.fn(),
}));
vi.mock('../editor/editorKinds', async () => ({
  canEdit: (await import('../editor/kindTraits')).canEdit,
  openEditor: vi.fn(async () => {}),
}));
vi.mock('../library/actions', () => ({
  setRating: vi.fn(async () => {}),
}));

const press = (key: string) =>
  handlePlayerKey(new KeyboardEvent('keydown', { key, cancelable: true }));

describe('handlePlayerKey（画像エディタ。M12）', () => {
  it('画像エディタを開いている間はシアターのキーを受けない（エディタが先に受ける）', () => {
    usePlayerStore.setState({ mode: 'theater', fullscreen: false });
    const editor = document.createElement('div');
    editor.setAttribute('data-editor', '');
    document.body.append(editor);
    expect(press('f')).toBe(false);
    expect(press('Escape')).toBe(false);
    editor.remove();
    expect(usePlayerStore.getState().mode).toBe('theater');
  });

  it('⌘E は今の項目がなければ扱わない', () => {
    usePlayerStore.setState({ snapshot: { ...usePlayerStore.getState().snapshot, itemId: null } });
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: 'e', metaKey: true }))).toBe(false);
  });

  it('⌘E は今の音声もエディタで開き、再生を一時停止する（動画は開かない。M13 の G9）', () => {
    const cmdE = () => handlePlayerKey(new KeyboardEvent('keydown', { key: 'e', metaKey: true }));
    usePlayerStore.setState({ snapshot: { ...usePlayerStore.getState().snapshot, itemId: 7 } });
    controller.item.mockReturnValue({ id: 7, kind: 'audio' });
    expect(cmdE()).toBe(true);
    expect(controller.pause).toHaveBeenCalledOnce();
    expect(openEditor).toHaveBeenCalledWith(expect.objectContaining({ id: 7, kind: 'audio' }));
    vi.mocked(openEditor).mockClear();
    controller.pause.mockClear();
    controller.item.mockReturnValue({ id: 7, kind: 'video' });
    expect(cmdE()).toBe(false);
    expect(controller.pause).not.toHaveBeenCalled();
    expect(openEditor).not.toHaveBeenCalled();
  });
});

describe('handlePlayerKey（フルスクリーン。ADR-128）', () => {
  beforeEach(() => {
    vi.mocked(toggleFullscreen).mockClear();
    usePlayerStore.setState({ mode: 'theater', fullscreen: false });
  });

  it('F でフルスクリーンを切り替える', () => {
    expect(press('f')).toBe(true);
    expect(toggleFullscreen).toHaveBeenCalledOnce();
  });

  it('esc はフルスクリーンならまず抜け、そうでなければライブラリへ戻る', () => {
    usePlayerStore.setState({ fullscreen: true });
    press('Escape');
    expect(toggleFullscreen).toHaveBeenCalledOnce();
    expect(usePlayerStore.getState().mode).toBe('theater');

    usePlayerStore.setState({ fullscreen: false });
    press('Escape');
    expect(usePlayerStore.getState().mode).toBe('mini');
  });
});

describe('handlePlayerKey（シーク。ADR-230）', () => {
  const keyOn = (init: KeyboardEventInit, el?: HTMLElement) => {
    const e = new KeyboardEvent('keydown', { ...init, cancelable: true, bubbles: true });
    if (el) {
      Object.defineProperty(e, 'target', { value: el });
    }
    return e;
  };

  beforeEach(() => {
    Object.values(target).forEach((fn) => fn.mockClear());
    controller.togglePlay.mockClear();
    controller.next.mockClear();
    usePlayerStore.setState({
      mode: 'theater',
      fullscreen: false,
      snapshot: { ...usePlayerStore.getState().snapshot, itemId: 3 },
    });
  });

  it('J・L は 5 秒、⇧, ⇧. は 1 秒、終わりの手前で止める', () => {
    expect(handlePlayerKey(keyOn({ key: 'l', code: 'KeyL' }))).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(15_000);
    expect(handlePlayerKey(keyOn({ key: 'j', code: 'KeyJ' }))).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(5_000);
    expect(handlePlayerKey(keyOn({ key: '<', code: 'Comma', shiftKey: true }))).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(9_000);
    target.positionMs.mockReturnValueOnce(59_500);
    expect(handlePlayerKey(keyOn({ key: '>', code: 'Period', shiftKey: true }))).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(59_900);
  });

  it(', . は止めて 1 コマ（分からなければ 0.1 秒）', () => {
    target.frameMs.mockReturnValueOnce(40);
    expect(handlePlayerKey(keyOn({ key: '.', code: 'Period' }))).toBe(true);
    expect(target.pause).toHaveBeenCalled();
    expect(target.seek).toHaveBeenLastCalledWith(10_060);
    expect(handlePlayerKey(keyOn({ key: ',', code: 'Comma' }))).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(9_900);
  });

  it('K は再生／一時停止', () => {
    expect(handlePlayerKey(keyOn({ key: 'k', code: 'KeyK' }))).toBe(true);
    expect(target.togglePlay).toHaveBeenCalledOnce();
  });

  it('メニューが送った L はシークにしない', () => {
    const e = keyOn({ key: 'l', code: 'KeyL' });
    markReplayed(e);
    expect(handlePlayerKey(e)).toBe(false);
    expect(target.seek).not.toHaveBeenCalled();
  });

  it('文字を打つ欄の上では受けず、スライダーの上では矢印だけを任せる', () => {
    const text = document.createElement('input');
    expect(handlePlayerKey(keyOn({ key: 'l', code: 'KeyL' }, text))).toBe(false);
    const range = document.createElement('input');
    range.type = 'range';
    expect(handlePlayerKey(keyOn({ key: 'ArrowRight' }, range))).toBe(false);
    expect(controller.next).not.toHaveBeenCalled();
    expect(handlePlayerKey(keyOn({ key: ' ' }, range))).toBe(true);
    expect(controller.togglePlay).toHaveBeenCalledOnce();
    expect(handlePlayerKey(keyOn({ key: 'l', code: 'KeyL' }, range))).toBe(true);
    expect(target.seek).toHaveBeenLastCalledWith(15_000);
  });

  it('今のアイテムがなければシークしない', () => {
    usePlayerStore.setState({
      snapshot: { ...usePlayerStore.getState().snapshot, itemId: null },
    });
    expect(handlePlayerKey(keyOn({ key: 'l', code: 'KeyL' }))).toBe(false);
  });
});

describe('setFullscreen', () => {
  it('入ると右のパネルを閉じ、出ると戻す', () => {
    usePlayerStore.setState({
      fullscreen: false,
      chromeHidden: false,
      panel: 'queue',
      panelBeforeFullscreen: undefined,
      panelBeforeChromeHidden: undefined,
    });
    usePlayerStore.getState().setFullscreen(true);
    expect(usePlayerStore.getState().panel).toBeNull();
    usePlayerStore.getState().setFullscreen(false);
    expect(usePlayerStore.getState().panel).toBe('queue');
  });
});

describe('handlePlayerKey（画像の表示時間 [ / ]・⇧[ / ⇧]。ADR-274）', () => {
  beforeEach(() => {
    controller.stepImage.mockClear();
    usePlayerStore.setState({ mode: 'theater', fullscreen: false, chromeHidden: false });
  });

  it('US 配列の [ / ] で ±1 秒、⇧[ / ⇧]（{ / }）で ±10 秒', () => {
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: '[', code: 'BracketLeft' }))).toBe(
      true,
    );
    expect(controller.stepImage).toHaveBeenLastCalledWith(-1000);
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: ']', code: 'BracketRight' }))).toBe(
      true,
    );
    expect(controller.stepImage).toHaveBeenLastCalledWith(1000);
    expect(
      handlePlayerKey(
        new KeyboardEvent('keydown', { key: '{', code: 'BracketLeft', shiftKey: true }),
      ),
    ).toBe(true);
    expect(controller.stepImage).toHaveBeenLastCalledWith(-10_000);
    expect(
      handlePlayerKey(
        new KeyboardEvent('keydown', { key: '}', code: 'BracketRight', shiftKey: true }),
      ),
    ).toBe(true);
    expect(controller.stepImage).toHaveBeenLastCalledWith(10_000);
  });

  it('macOS JIS 配列の [ / ] / { / } を正しく受け、@ / ` / \\ / | / ¥ や全角・かなキー、修飾キー付きでは誤爆しない', () => {
    // JIS: [ は BracketRight、] は Backslash
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: '[', code: 'BracketRight' }))).toBe(
      true,
    );
    expect(controller.stepImage).toHaveBeenLastCalledWith(-1000);
    expect(
      handlePlayerKey(
        new KeyboardEvent('keydown', { key: '{', code: 'BracketRight', shiftKey: true }),
      ),
    ).toBe(true);
    expect(controller.stepImage).toHaveBeenLastCalledWith(-10_000);
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: ']', code: 'Backslash' }))).toBe(
      true,
    );
    expect(controller.stepImage).toHaveBeenLastCalledWith(1000);
    expect(
      handlePlayerKey(
        new KeyboardEvent('keydown', { key: '}', code: 'Backslash', shiftKey: true }),
      ),
    ).toBe(true);
    expect(controller.stepImage).toHaveBeenLastCalledWith(10_000);

    controller.stepImage.mockClear();
    // 誤爆禁止：JIS の @ / ` / ゛ / ＠（code: BracketLeft）、全角「（code: BracketRight）、¥ / |（IntlYen）、\ / |（Backslash）、修飾キー付き
    const ignored: KeyboardEventInit[] = [
      { key: '@', code: 'BracketLeft' },
      { key: '`', code: 'BracketLeft', shiftKey: true },
      { key: '゛', code: 'BracketLeft' },
      { key: '＠', code: 'BracketLeft' },
      { key: '「', code: 'BracketRight' },
      { key: '¥', code: 'IntlYen' },
      { key: '|', code: 'IntlYen', shiftKey: true },
      { key: '\\', code: 'Backslash' },
      { key: '|', code: 'Backslash', shiftKey: true },
      { key: '[', code: 'BracketLeft', metaKey: true },
      { key: ']', code: 'BracketRight', ctrlKey: true },
      { key: '[', code: 'BracketLeft', altKey: true },
    ];
    for (const init of ignored) {
      expect(handlePlayerKey(new KeyboardEvent('keydown', init))).toBe(false);
    }
    expect(controller.stepImage).not.toHaveBeenCalled();
  });
});

describe('handlePlayerKey（操作非表示モード H・Esc 3 段階・キー維持。ADR-274）', () => {
  const keyOn = (init: KeyboardEventInit, el?: HTMLElement) => {
    const e = new KeyboardEvent('keydown', { ...init, cancelable: true, bubbles: true });
    if (el) {
      Object.defineProperty(e, 'target', { value: el });
    }
    return e;
  };

  beforeEach(() => {
    Object.values(controller).forEach((fn) => fn.mockClear());
    Object.values(target).forEach((fn) => fn.mockClear());
    vi.mocked(toggleFullscreen).mockClear();
    vi.mocked(toggleShuffle).mockClear();
    vi.mocked(cycleRepeat).mockClear();
    vi.mocked(setRating).mockClear();
    vi.mocked(openEditor).mockClear();
    usePlayerStore.setState({
      mode: 'theater',
      fullscreen: false,
      chromeHidden: false,
      panel: 'queue',
      panelBeforeFullscreen: undefined,
      panelBeforeChromeHidden: undefined,
      snapshot: { ...usePlayerStore.getState().snapshot, itemId: 7, playing: false },
    });
  });

  it('H で操作非表示を切り替え、右パネルを退避・復元する（長押し repeat はちらつかせない）', () => {
    expect(handlePlayerKey(keyOn({ key: 'h', code: 'KeyH' }))).toBe(true);
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(usePlayerStore.getState().panel).toBeNull();

    // 押しっぱなしの repeat は消費するが再反転しない
    expect(handlePlayerKey(keyOn({ key: 'h', code: 'KeyH', repeat: true }))).toBe(true);
    expect(usePlayerStore.getState().chromeHidden).toBe(true);

    expect(handlePlayerKey(keyOn({ key: 'h', code: 'KeyH' }))).toBe(true);
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(usePlayerStore.getState().panel).toBe('queue');
  });

  it('H は修飾キー付き・Shift+H・IME 変換中・メニュー再送・入力欄内では受けない', () => {
    expect(handlePlayerKey(keyOn({ key: 'H', code: 'KeyH', shiftKey: true }))).toBe(false);
    expect(handlePlayerKey(keyOn({ key: 'h', code: 'KeyH', metaKey: true }))).toBe(false);
    expect(handlePlayerKey(keyOn({ key: 'h', code: 'KeyH', ctrlKey: true }))).toBe(false);
    expect(handlePlayerKey(keyOn({ key: 'h', code: 'KeyH', altKey: true }))).toBe(false);
    expect(handlePlayerKey(keyOn({ key: 'h', code: 'KeyH', isComposing: true }))).toBe(false);
    const ime229 = keyOn({ key: 'h', code: 'KeyH' });
    Object.defineProperty(ime229, 'keyCode', { value: 229 });
    expect(handlePlayerKey(ime229)).toBe(false);
    const replayed = keyOn({ key: 'h', code: 'KeyH' });
    markReplayed(replayed);
    expect(handlePlayerKey(replayed)).toBe(false);
    const input = document.createElement('input');
    expect(handlePlayerKey(keyOn({ key: 'h', code: 'KeyH' }, input))).toBe(false);
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
  });

  it('操作非表示中の移動・再生・シーク・時間変更・評価・F では非表示を解除しない', () => {
    usePlayerStore.getState().setChromeHidden(true);
    const keys: KeyboardEventInit[] = [
      { key: 'ArrowRight' },
      { key: 'ArrowLeft' },
      { key: 'ArrowRight', shiftKey: true },
      { key: 'ArrowLeft', shiftKey: true },
      { key: ' ' },
      { key: 'k', code: 'KeyK' },
      { key: ',', code: 'Comma' },
      { key: '.', code: 'Period' },
      { key: '<', code: 'Comma', shiftKey: true },
      { key: '>', code: 'Period', shiftKey: true },
      { key: 'j', code: 'KeyJ' },
      { key: 'l', code: 'KeyL' },
      { key: '[', code: 'BracketLeft' },
      { key: ']', code: 'BracketRight' },
      { key: '{', code: 'BracketLeft', shiftKey: true },
      { key: '}', code: 'BracketRight', shiftKey: true },
      { key: 's', code: 'KeyS' },
      { key: 'r', code: 'KeyR' },
      { key: '4', code: 'Digit4' },
      { key: 'f', code: 'KeyF' },
    ];
    for (const init of keys) {
      expect(handlePlayerKey(keyOn(init))).toBe(true);
      expect(usePlayerStore.getState().chromeHidden).toBe(true);
    }
    expect(controller.next).toHaveBeenCalledOnce();
    expect(controller.prev).toHaveBeenCalledOnce();
    expect(controller.nextUnit).toHaveBeenCalledOnce();
    expect(controller.prevUnit).toHaveBeenCalledOnce();
    expect(controller.togglePlay).toHaveBeenCalledOnce();
    expect(controller.stepImage).toHaveBeenCalledTimes(4);
    expect(toggleShuffle).toHaveBeenCalledOnce();
    expect(cycleRepeat).toHaveBeenCalledOnce();
    expect(setRating).toHaveBeenCalledWith([7], 4);
    expect(toggleFullscreen).toHaveBeenCalledOnce();
  });

  it('操作非表示中でも ⌘I・T・⌘E（編集可能な項目）は非表示を解除して対象 UI を開く', () => {
    usePlayerStore.getState().setChromeHidden(true);
    expect(handlePlayerKey(keyOn({ key: 'i', code: 'KeyI', metaKey: true }))).toBe(true);
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(usePlayerStore.getState().panel).toBe('info');

    usePlayerStore.getState().setChromeHidden(true);
    expect(handlePlayerKey(keyOn({ key: 't', code: 'KeyT' }))).toBe(true);
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(usePlayerStore.getState().panel).toBe('info');

    usePlayerStore.getState().setChromeHidden(true);
    controller.item.mockReturnValue({ id: 7, kind: 'video' });
    expect(handlePlayerKey(keyOn({ key: 'e', code: 'KeyE', metaKey: true }))).toBe(false);
    expect(usePlayerStore.getState().chromeHidden).toBe(true);

    controller.item.mockReturnValue({ id: 7, kind: 'image' });
    expect(handlePlayerKey(keyOn({ key: 'e', code: 'KeyE', metaKey: true }))).toBe(true);
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(openEditor).toHaveBeenCalledOnce();
  });

  it('Esc は「操作非表示解除 → フルスクリーン解除 → ライブラリへ戻る」の 3 段階で抜ける', () => {
    usePlayerStore.getState().setFullscreen(true);
    usePlayerStore.getState().setChromeHidden(true);

    // 1 回目：操作非表示のみ解除（フルスクリーン維持）
    expect(press('Escape')).toBe(true);
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(toggleFullscreen).not.toHaveBeenCalled();
    expect(usePlayerStore.getState().mode).toBe('theater');

    // 2 回目：フルスクリーン解除
    expect(press('Escape')).toBe(true);
    expect(toggleFullscreen).toHaveBeenCalledOnce();
    expect(usePlayerStore.getState().mode).toBe('theater');

    // 3 回目：ライブラリ（ミニプレーヤー）へ戻る
    usePlayerStore.getState().setFullscreen(false);
    expect(press('Escape')).toBe(true);
    expect(usePlayerStore.getState().mode).toBe('mini');
  });
});
