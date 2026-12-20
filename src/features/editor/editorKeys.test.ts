import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { markReplayed } from '../../lib/keys';
import { openSaveAs, requestCloseEditor, requestSave } from './editorSave';
import { handleEditorKey, handleEditorKeyUp } from './editorKeys';
import {
  editorRedo,
  editorUndo,
  moveSelected,
  removeSelected,
  selectAdjacent,
  toggleEditorInfo,
  useEditorStore,
} from './editorStore';
import {
  cancelCrop,
  cancelWhiteBalancePick,
  confirmCrop,
  editorActualSize,
  editorFit,
  editorZoom,
  nudgeCropRect,
  selectTool,
  startCompare,
  stepEditorFrame,
  stopCompare,
  strokeCancel,
  useImageStore,
} from './image/imageStore';
import { registerParamDrag, unregisterParamDrag } from './paramSend';
import { DEFAULT_TOOLS, type EditorTool, useToolStore } from './image/toolStore';

vi.mock('./editorSave', () => ({
  openSaveAs: vi.fn(),
  requestCloseEditor: vi.fn(async () => true),
  requestSave: vi.fn(),
}));

vi.mock('./editorStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./editorStore')>()),
  moveSelected: vi.fn(),
  removeSelected: vi.fn(),
  selectAdjacent: vi.fn(),
  editorRedo: vi.fn(),
  editorUndo: vi.fn(),
  toggleEditorInfo: vi.fn(),
}));

vi.mock('./image/imageStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./image/imageStore')>()),
  cancelCrop: vi.fn(),
  cancelWhiteBalancePick: vi.fn(() => {
    const active = useImageStore.getState().whiteBalancePick !== null;
    if (active) useImageStore.setState({ whiteBalancePick: null });
    return active;
  }),
  confirmCrop: vi.fn(),
  nudgeCropRect: vi.fn(() => true),
  selectTool: vi.fn((tool: EditorTool) => useToolStore.getState().setTool(tool)),
  startCompare: vi.fn(
    async (mode: 'original' | 'beforeOp', source: 'key' | 'pointer' | 'wbPick' = 'pointer') => {
      useImageStore.setState({ compare: { mode, node: null, source, opName: null } });
    },
  ),
  stopCompare: vi.fn(() => {
    useImageStore.setState({ compare: null });
  }),
  editorActualSize: vi.fn(),
  editorFit: vi.fn(),
  editorZoom: vi.fn(),
  stepEditorFrame: vi.fn(),
  strokeCancel: vi.fn(() => false),
}));

function press(key: string, init: KeyboardEventInit = {}, target?: EventTarget): boolean {
  const e = new KeyboardEvent('keydown', { key, cancelable: true, ...init });
  if (target) Object.defineProperty(e, 'target', { value: target });
  return handleEditorKey(e);
}

describe('エディタのキー', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useEditorStore.setState({ phase: 'open', kind: 'image' });
    useImageStore.setState({ temporary: null, view: null });
    useToolStore.setState({ ...DEFAULT_TOOLS });
  });

  afterEach(() => {
    document.body.innerHTML = '';
    useEditorStore.setState({ phase: 'closed' });
    useImageStore.setState({ crop: null });
  });

  it('B・E・G・I・H で道具を替える', () => {
    for (const [key, tool] of [
      ['g', 'fill'],
      ['i', 'eyedropper'],
      ['h', 'hand'],
      ['e', 'eraser'],
      ['b', 'pen'],
    ] as const) {
      expect(press(key)).toBe(true);
      expect(useToolStore.getState().tool).toBe(tool);
    }
  });

  it('透明を持てない形式では E で消しゴムにしない', () => {
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 1,
        fullHeight: 1,
        frames: [],
        format: 'rgb8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [],
      },
    });
    expect(press('e')).toBe(true);
    expect(useToolStore.getState().tool).toBe('pen');
  });

  it('[ ] で筆の大きさ（⇧ で 10 ずつ。1〜255）', () => {
    press(']', { code: 'BracketRight' });
    // ⇧ を押すと key は { } になる（US・JIS とも）
    expect(press('}', { shiftKey: true, code: 'BracketRight' })).toBe(true);
    expect(useToolStore.getState().size).toBe(12);
    press('{', { shiftKey: true, code: 'BracketLeft' });
    press('{', { shiftKey: true, code: 'BracketLeft' });
    expect(useToolStore.getState().size).toBe(1);
    // JIS の [ は US の ] の位置（code は BracketRight）なので、key で見る
    press(']', { code: 'Backslash' });
    press(']', { code: 'Backslash' });
    press('[', { code: 'BracketRight' });
    expect(useToolStore.getState().size).toBe(2);
  });

  it('⌘Z・⇧⌘Z・⌘0・⌘1・⌘+・⌘−・⌘I', () => {
    press('z', { metaKey: true, code: 'KeyZ' } as KeyboardEventInit);
    press('Z', { metaKey: true, shiftKey: true, code: 'KeyZ' } as KeyboardEventInit);
    press('0', { metaKey: true });
    press('1', { metaKey: true });
    press('=', { metaKey: true });
    press('-', { metaKey: true });
    press('i', { metaKey: true });
    expect(editorUndo).toHaveBeenCalledOnce();
    expect(editorRedo).toHaveBeenCalledOnce();
    expect(editorFit).toHaveBeenCalledOnce();
    expect(editorActualSize).toHaveBeenCalledOnce();
    expect(vi.mocked(editorZoom).mock.calls).toEqual([[1], [-1]]);
    expect(toggleEditorInfo).toHaveBeenCalledOnce();
    // ほかの ⌘ のキーは奪わない
    expect(press('w', { metaKey: true })).toBe(false);
  });

  it('esc は描いている途中なら取り消し、そうでなければ閉じる（未保存ならシート：requestCloseEditor）', () => {
    vi.mocked(strokeCancel).mockReturnValueOnce(true);
    press('Escape');
    expect(requestCloseEditor).not.toHaveBeenCalled();
    press('Escape');
    expect(requestCloseEditor).toHaveBeenCalledOnce();
  });

  it('C で切り抜き。切り抜きの間は矢印で枠を動かし（⇧ で 10px）、↵ で切り抜き、esc でやめる', () => {
    press('c');
    expect(selectTool).toHaveBeenCalledWith('crop');
    useImageStore.setState({
      crop: {
        node: null,
        rect: { x: 0, y: 0, w: 4, h: 4 },
        bounds: { w: 8, h: 8 },
        output: { w: 8, h: 8 },
        previewed: false,
        returnTool: 'pen',
      },
    });
    press('ArrowLeft');
    press('ArrowDown', { shiftKey: true });
    expect(vi.mocked(nudgeCropRect).mock.calls).toEqual([
      ['ArrowLeft', false],
      ['ArrowDown', true],
    ]);
    // 切り抜きの間は ← → でコマを替えない・↑↓ で操作を選ばない
    expect(stepEditorFrame).not.toHaveBeenCalled();
    expect(selectAdjacent).not.toHaveBeenCalled();
    press('Enter');
    expect(confirmCrop).toHaveBeenCalledOnce();
    press('Escape');
    expect(cancelCrop).toHaveBeenCalledOnce();
    expect(requestCloseEditor).not.toHaveBeenCalled();
  });

  it('↑↓ で操作を選び、⌫ で消し、⌥⌘↑↓ で並べ替える', () => {
    press('ArrowUp');
    press('ArrowDown');
    expect(vi.mocked(selectAdjacent).mock.calls).toEqual([[-1], [1]]);
    press('Backspace');
    press('Delete');
    expect(removeSelected).toHaveBeenCalledTimes(2);
    press('ArrowUp', { metaKey: true, altKey: true });
    press('ArrowDown', { metaKey: true, altKey: true });
    expect(vi.mocked(moveSelected).mock.calls).toEqual([[-1], [1]]);
  });

  it('⌘S で保存、⌘⇧S で別名で保存', () => {
    expect(press('s', { metaKey: true, code: 'KeyS' } as KeyboardEventInit)).toBe(true);
    expect(requestSave).toHaveBeenCalledOnce();
    press('S', { metaKey: true, shiftKey: true, code: 'KeyS' } as KeyboardEventInit);
    expect(openSaveAs).toHaveBeenCalledOnce();
  });

  it('← → でコマを替える', () => {
    press('ArrowLeft');
    press('ArrowRight');
    expect(vi.mocked(stepEditorFrame).mock.calls).toEqual([[-1], [1]]);
  });

  it('Space・⌥ は押している間だけ手のひら・スポイト（離したら戻す）', () => {
    press(' ');
    expect(useImageStore.getState().temporary).toBe('hand');
    handleEditorKeyUp(new KeyboardEvent('keyup', { key: ' ' }));
    expect(useImageStore.getState().temporary).toBeNull();
    press('Alt', { altKey: true });
    expect(useImageStore.getState().temporary).toBe('eyedropper');
    handleEditorKeyUp(new KeyboardEvent('keyup', { key: 'Alt' }));
    expect(useImageStore.getState().temporary).toBeNull();
    // 手のひらのときは ⌥ でスポイトにしない
    useToolStore.setState({ tool: 'hand' });
    press('Alt', { altKey: true });
    expect(useImageStore.getState().temporary).toBeNull();
  });

  it('メニューが送った Space・⌥ では押している間だけの道具にしない（離したキーが来ない）', () => {
    const space = new KeyboardEvent('keydown', { key: ' ', cancelable: true });
    markReplayed(space);
    expect(handleEditorKey(space)).toBe(false);
    expect(useImageStore.getState().temporary).toBeNull();
    const alt = new KeyboardEvent('keydown', { key: 'Alt', altKey: true, cancelable: true });
    markReplayed(alt);
    expect(handleEditorKey(alt)).toBe(false);
    expect(useImageStore.getState().temporary).toBeNull();
  });

  it('選択・スライダー・スイッチの上では ⌘ の組み合わせだけを受け、矢印・Space は部品に任せる', () => {
    const select = document.createElement('select');
    const range = document.createElement('input');
    range.type = 'range';
    const checkbox = document.createElement('input');
    checkbox.type = 'checkbox';
    expect(press('z', { metaKey: true, code: 'KeyZ' } as KeyboardEventInit, select)).toBe(true);
    expect(editorUndo).toHaveBeenCalledOnce();
    expect(press('s', { metaKey: true, code: 'KeyS' } as KeyboardEventInit, range)).toBe(true);
    expect(requestSave).toHaveBeenCalledOnce();
    expect(press('0', { metaKey: true }, checkbox)).toBe(true);
    expect(editorFit).toHaveBeenCalledOnce();
    expect(press('ArrowLeft', {}, range)).toBe(false);
    expect(press('ArrowDown', {}, select)).toBe(false);
    expect(press(' ', {}, checkbox)).toBe(false);
    expect(stepEditorFrame).not.toHaveBeenCalled();
    expect(useImageStore.getState().temporary).toBeNull();
    // 文字を打つ入力欄では ⌘Z も文字の取り消し（エディタは受けない）
    const text = document.createElement('input');
    expect(press('z', { metaKey: true, code: 'KeyZ' } as KeyboardEventInit, text)).toBe(false);
  });

  it('入力欄・日本語入力の変換中・シートやメニューの上・閉じているときは受けない', () => {
    const input = document.createElement('input');
    expect(press('b', {}, input)).toBe(false);
    expect(press('Escape', { isComposing: true })).toBe(false);
    const sheet = document.createElement('div');
    sheet.setAttribute('data-sheet', '');
    document.body.append(sheet);
    expect(press('Escape')).toBe(false);
    sheet.remove();
    useEditorStore.setState({ phase: 'closed' });
    expect(press('b')).toBe(false);
  });

  it('比較ホールドキー（\\・¥・⇧\\）は JIS の ] / } を巻き込まず、スライダー上でも効き、Shift 先離し・Esc で確実に解除する（C8）', () => {
    useEditorStore.setState({
      doc: {
        order: [1],
        nodes: {
          1: {
            id: 1,
            op: 'adjust.exposure',
            v: 1,
            enabled: true,
            inputs: [],
            params: {},
            log: null,
          },
        },
        outputs: [],
      },
      selected: 1,
    });

    // JIS キーボードで `code: 'Backslash'` + `key: ']'` / `'}'` は筆サイズ拡大であり、比較を発動しない！
    const prevSize = useToolStore.getState().size;
    expect(press(']', { code: 'Backslash' })).toBe(true);
    expect(startCompare).not.toHaveBeenCalled();
    expect(useToolStore.getState().size).toBe(prevSize + 1);
    expect(press('}', { code: 'Backslash', shiftKey: true })).toBe(true);
    expect(startCompare).not.toHaveBeenCalled();

    // スライダー（<input type="range">）にフォーカスがあっても `\` / `¥` / `IntlYen` で元比較が効く
    const range = document.createElement('input');
    range.type = 'range';
    expect(press('\\', { code: 'Backslash' }, range)).toBe(true);
    expect(startCompare).toHaveBeenLastCalledWith('original', 'key');
    handleEditorKeyUp(new KeyboardEvent('keyup', { key: '\\', code: 'Backslash' }));
    expect(stopCompare).toHaveBeenCalledTimes(1);

    // JIS の ¥（IntlYen）でも元比較が効く
    expect(press('¥', { code: 'IntlYen' }, range)).toBe(true);
    expect(startCompare).toHaveBeenLastCalledWith('original', 'key');
    handleEditorKeyUp(new KeyboardEvent('keyup', { key: '¥', code: 'IntlYen' }));
    expect(stopCompare).toHaveBeenCalledTimes(2);

    // ⇧\（US の `|`）で操作の前比較を開始し、Shift を先に離してから `\` を離しても無条件解除される
    expect(press('|', { shiftKey: true, code: 'Backslash' }, range)).toBe(true);
    expect(startCompare).toHaveBeenLastCalledWith('beforeOp', 'key');
    handleEditorKeyUp(new KeyboardEvent('keyup', { key: '\\', code: 'Backslash' }));
    expect(stopCompare).toHaveBeenCalledTimes(3);

    // 比較中の Escape はエディタを閉じずに比較解除だけ行う
    expect(press('\\', { code: 'Backslash' })).toBe(true);
    expect(press('Escape')).toBe(true);
    expect(stopCompare).toHaveBeenCalledTimes(4);
    expect(requestCloseEditor).not.toHaveBeenCalled();

    // テキスト入力欄・ポップオーバー・パラメータドラッグ中は比較キーを発動しない
    vi.mocked(startCompare).mockClear();
    const text = document.createElement('input');
    expect(press('\\', { code: 'Backslash' }, text)).toBe(false);
    expect(startCompare).not.toHaveBeenCalled();

    const pop = document.createElement('div');
    pop.setAttribute('data-popover', 'true');
    document.body.append(pop);
    expect(press('\\', { code: 'Backslash' })).toBe(false);
    pop.remove();
    expect(startCompare).not.toHaveBeenCalled();

    const cancel = vi.fn();
    registerParamDrag(cancel);
    expect(press('\\', { code: 'Backslash' })).toBe(false);
    unregisterParamDrag(cancel);
    expect(startCompare).not.toHaveBeenCalled();
  });

  it('data-key-owner="true" / role="slider" にフォーカス中は Backspace・矢印キーを横取りしない（C8）', () => {
    const owner = document.createElement('button');
    owner.dataset.keyOwner = 'true';
    expect(press('Backspace', {}, owner)).toBe(false);
    expect(press('Delete', {}, owner)).toBe(false);
    expect(press('ArrowUp', {}, owner)).toBe(false);
    expect(press('ArrowDown', {}, owner)).toBe(false);
    expect(press('ArrowLeft', {}, owner)).toBe(false);
    expect(press('ArrowRight', {}, owner)).toBe(false);
    expect(removeSelected).not.toHaveBeenCalled();
    expect(selectAdjacent).not.toHaveBeenCalled();
    expect(stepEditorFrame).not.toHaveBeenCalled();

    const slider = document.createElement('button');
    slider.setAttribute('role', 'slider');
    expect(press('Backspace', {}, slider)).toBe(false);
    expect(press('ArrowLeft', {}, slider)).toBe(false);
    expect(removeSelected).not.toHaveBeenCalled();
    expect(stepEditorFrame).not.toHaveBeenCalled();

    // WB スポイト待機中の Escape はエディタを閉じずにスポイトを終了する
    useImageStore.setState({ whiteBalancePick: { node: 1, inNodeSpace: false } });
    expect(press('Escape')).toBe(true);
    expect(cancelWhiteBalancePick).toHaveBeenCalledOnce();
    expect(requestCloseEditor).not.toHaveBeenCalled();
  });
});
