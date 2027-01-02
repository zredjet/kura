import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { markReplayed } from '../../lib/keys';
import { openSaveAs, requestCloseEditor, requestSave } from './editorSave';
import './image/imageKind';
import { handleEditorKey, handleEditorKeyUp, editorSelectAll } from './editorKeys';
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
  activateSelectionToolGroup,
  addPixelLayer,
  applySelectionErase,
  cancelCrop,
  cancelSelectionDraft,
  cancelWhiteBalancePick,
  clearSelection,
  closeFloatingEditor,
  commitSelectionPolygon,
  confirmCrop,
  duplicateSelectedLayer,
  editorActualSize,
  editorFit,
  editorZoom,
  groupSelectedLayers,
  invertSelection,
  moveSelectedLayerInChain,
  nudgeCropRect,
  popSelectionPolygonPoint,
  removeSelectedLayer,
  selectAdjacentLayer,
  selectAllImage,
  selectTool,
  startCompare,
  stepEditorFrame,
  stopCompare,
  strokeCancel,
  toggleLayerClipped,
  ungroupSelectedLayer,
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

vi.mock('./image/imageStore', async (importOriginal) => {
  const orig = await importOriginal<typeof import('./image/imageStore')>();
  return {
    ...orig,
    activateSelectionToolGroup: vi.fn(orig.activateSelectionToolGroup),
    addPixelLayer: vi.fn(),
    applySelectionErase: vi.fn(() => true),
    cancelCrop: vi.fn(),
    cancelSelectionDraft: vi.fn(orig.cancelSelectionDraft),
    cancelWhiteBalancePick: vi.fn(() => {
      const active = useImageStore.getState().whiteBalancePick !== null;
      if (active) useImageStore.setState({ whiteBalancePick: null });
      return active;
    }),
    clearSelection: vi.fn(() => {
      useImageStore.setState({ selection: null, selectionDraft: null });
    }),
    closeFloatingEditor: vi.fn(orig.closeFloatingEditor),
    commitSelectionPolygon: vi.fn(() => {
      useImageStore.setState({ selectionDraft: null });
      return true;
    }),
    confirmCrop: vi.fn(),
    duplicateSelectedLayer: vi.fn(),
    groupSelectedLayers: vi.fn(),
    invertSelection: vi.fn(),
    moveSelectedLayerInChain: vi.fn(),
    nudgeCropRect: vi.fn(() => true),
    popSelectionPolygonPoint: vi.fn(orig.popSelectionPolygonPoint),
    removeSelectedLayer: vi.fn(),
    selectAdjacentLayer: vi.fn(),
    selectAllImage: vi.fn(() => true),
    selectTool: vi.fn((tool: EditorTool) => {
      if (tool === 'crop') return;
      orig.selectTool(tool);
    }),
    startCompare: vi.fn(
      async (mode: 'original' | 'beforeOp', source: 'key' | 'pointer' | 'wbPick' = 'pointer') => {
        useImageStore.setState({ compare: { mode, node: null, source, opName: null } });
      },
    ),
    stopCompare: vi.fn(() => {
      useImageStore.setState({ compare: null });
    }),
    toggleLayerClipped: vi.fn(),
    toggleMaskOverlay: vi.fn(orig.toggleMaskOverlay),
    ungroupSelectedLayer: vi.fn(),
    editorActualSize: vi.fn(),
    editorFit: vi.fn(),
    editorZoom: vi.fn(),
    stepEditorFrame: vi.fn(),
    strokeCancel: vi.fn(() => false),
  };
});

function press(key: string, init: KeyboardEventInit = {}, target?: EventTarget): boolean {
  const e = new KeyboardEvent('keydown', { key, cancelable: true, ...init });
  if (target) Object.defineProperty(e, 'target', { value: target });
  return handleEditorKey(e);
}

describe('エディタのキー', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useEditorStore.setState({ phase: 'open', kind: 'image', panel: 'ops', source: null });
    useImageStore.setState({
      temporary: null,
      view: null,
      rightTab: 'ops',
      floatingEditor: null,
    });
    useToolStore.setState({ ...DEFAULT_TOOLS });
  });

  afterEach(() => {
    document.body.innerHTML = '';
    useEditorStore.setState({ phase: 'closed', source: null });
    useImageStore.setState({
      crop: null,
      compare: null,
      whiteBalancePick: null,
      selection: null,
      selectionDraft: null,
      maskOverlay: false,
      maskOverlayAuto: false,
    });
  });

  it('B/⇧B・E・G/⇧G・J/⇧J・S・R/⇧R・O/⇧O・I・H でツールを替える', () => {
    for (const [key, init, tool] of [
      ['g', {}, 'fill'],
      ['G', { shiftKey: true }, 'gradient'],
      ['i', {}, 'eyedropper'],
      ['h', {}, 'hand'],
      ['e', {}, 'eraser'],
      ['b', {}, 'softBrush'],
      ['B', { shiftKey: true }, 'pen'],
      ['j', {}, 'spotHeal'],
      ['J', { shiftKey: true }, 'healBrush'],
      ['s', {}, 'cloneStamp'],
      ['r', {}, 'smudge'],
      ['R', { shiftKey: true }, 'blur'],
      ['R', { shiftKey: true }, 'sharpen'],
      ['o', {}, 'dodge'],
      ['O', { shiftKey: true }, 'burn'],
      ['O', { shiftKey: true }, 'sponge'],
    ] as const) {
      expect(press(key, init)).toBe(true);
      expect(useToolStore.getState().tool).toBe(tool);
    }
  });

  it('透明を持てない形式では E で消しゴムにしない', () => {
    useToolStore.setState({ tool: 'pen' });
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

  it('[ ] でドット絵ペンの大きさ（⇧ で 10 ずつ。1〜255）', () => {
    useToolStore.setState({ tool: 'pen', size: 1 });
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

  it('メニューが送った Space・⌥ では押している間だけのツールにしない（離したキーが来ない）', () => {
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

    // JIS キーボードで `code: 'Backslash'` + `key: ']'` / `'}'` はブラシサイズ拡大であり、比較を発動しない！
    useToolStore.setState({ tool: 'pen', size: 1 });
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

  it('M/⇧M・L/⇧L（メニュー再送除外）・W/⇧W・Q・[ ]（ブラシで選ぶ）・⌘A・⌘D・⇧⌘I（⌘I と非衝突）', () => {
    // M / ⇧M（図形選択：矩形 ⇔ 楕円）
    expect(press('m')).toBe(true);
    expect(useToolStore.getState().tool).toBe('selectRect');
    expect(press('M', { shiftKey: true })).toBe(true);
    expect(useToolStore.getState().tool).toBe('selectEllipse');
    expect(press('M', { shiftKey: true })).toBe(true);
    expect(useToolStore.getState().tool).toBe('selectRect');

    // L のメニュー再送（「ループを試聴（L）」）は投げ縄を起動しない！
    useToolStore.setState({ tool: 'pen' });
    const replayedL = new KeyboardEvent('keydown', { key: 'l', code: 'KeyL', cancelable: true });
    markReplayed(replayedL);
    expect(handleEditorKey(replayedL)).toBe(false);
    expect(useToolStore.getState().tool).toBe('pen');
    expect(activateSelectionToolGroup).not.toHaveBeenCalledWith('path', false);

    // 通常の L / ⇧L は投げ縄 ⇔ 多角形を切り替える
    expect(press('l')).toBe(true);
    expect(useToolStore.getState().tool).toBe('selectLasso');
    expect(press('L', { shiftKey: true })).toBe(true);
    expect(useToolStore.getState().tool).toBe('selectPolygon');

    // W / ⇧W は自動選択 → 色域選択 → ブラシで選ぶ → 自動選択を循環する
    expect(press('w')).toBe(true);
    expect(useToolStore.getState().tool).toBe('selectWand');
    expect(press('W', { shiftKey: true })).toBe(true);
    expect(useToolStore.getState().tool).toBe('selectColorRange');
    expect(press('W', { shiftKey: true })).toBe(true);
    expect(useToolStore.getState().tool).toBe('selectBrush');

    // ブラシで選ぶ中は [ ] が selectBrushSize を変える（pen の size は変えない）
    const penBefore = useToolStore.getState().size;
    const brushBefore = useToolStore.getState().selectBrushSize;
    expect(press(']', { code: 'BracketRight' })).toBe(true);
    expect(press('}', { shiftKey: true, code: 'BracketRight' })).toBe(true);
    expect(useToolStore.getState().selectBrushSize).toBe(brushBefore + 11);
    expect(useToolStore.getState().size).toBe(penBefore);

    // 選択ツール中は ⌥ で一時スポイトにしない（引くを優先）
    expect(press('Alt', { altKey: true })).toBe(true);
    expect(useImageStore.getState().temporary).toBeNull();

    // Q でオーバーレイ表示を切り替え（再送は無視）
    useImageStore.setState({ maskOverlay: false });
    const replayedQ = new KeyboardEvent('keydown', { key: 'q', code: 'KeyQ', cancelable: true });
    markReplayed(replayedQ);
    expect(handleEditorKey(replayedQ)).toBe(false);
    expect(useImageStore.getState().maskOverlay).toBe(false);
    expect(press('q')).toBe(true);
    expect(useImageStore.getState().maskOverlay).toBe(true);

    // ⌘A・⌘D（!shiftKey）・⇧⌘I（⌘I の情報パネルと非衝突）
    expect(press('a', { metaKey: true, code: 'KeyA' })).toBe(true);
    expect(editorSelectAll()).toBe(true);
    expect(selectAllImage).toHaveBeenCalledTimes(2);

    expect(press('d', { metaKey: true, code: 'KeyD' })).toBe(true);
    expect(clearSelection).toHaveBeenCalledOnce();
    // ⌘⇧D は選択解除にしない
    expect(press('D', { metaKey: true, shiftKey: true, code: 'KeyD' })).toBe(false);
    expect(clearSelection).toHaveBeenCalledOnce();

    expect(press('I', { metaKey: true, shiftKey: true, code: 'KeyI' })).toBe(true);
    expect(invertSelection).toHaveBeenCalledOnce();
    expect(toggleEditorInfo).not.toHaveBeenCalled();
    expect(press('i', { metaKey: true, code: 'KeyI' })).toBe(true);
    expect(toggleEditorInfo).toHaveBeenCalledOnce();
  });

  it('⌫ の 5 段階優先順位（①テキスト → ②多角形 1 点戻し → ③data-key-owner → ④右パネル操作削除 → ⑤キャンバス選択消し）', () => {
    const activeSelection = {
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
      tiles: [[0, 0]] as [number, number][],
      empty: false,
      refine: { morph: 0, feather: null, invert: false },
      canUndo: true,
      canRedo: false,
      unifiedCanUndo: true,
      unifiedCanRedo: false,
    };
    useImageStore.setState({ selection: activeSelection });

    // ① テキスト入力欄は横取りしない
    const textInput = document.createElement('input');
    expect(press('Backspace', {}, textInput)).toBe(false);
    expect(applySelectionErase).not.toHaveBeenCalled();
    expect(removeSelected).not.toHaveBeenCalled();

    // ② 多角形選択の入力中は data-key-owner（優先順位③）の上でも直前 1 頂点戻し・Enter 確定を優先する
    const ownerDuringPoly = document.createElement('button');
    ownerDuringPoly.dataset.keyOwner = 'true';
    useImageStore.setState({
      selectionDraft: {
        kind: 'polygon',
        points: [
          [1, 1],
          [10, 1],
          [10, 10],
        ],
        cursor: [10, 10],
        combine: 'replace',
      },
    });
    expect(press('Backspace', {}, ownerDuringPoly)).toBe(true);
    expect(popSelectionPolygonPoint).toHaveBeenCalledOnce();
    expect(useImageStore.getState().selectionDraft).toMatchObject({
      kind: 'polygon',
      points: [
        [1, 1],
        [10, 1],
      ],
    });
    expect(applySelectionErase).not.toHaveBeenCalled();
    expect(removeSelected).not.toHaveBeenCalled();
    expect(press('Enter', {}, ownerDuringPoly)).toBe(true);
    expect(commitSelectionPolygon).toHaveBeenCalledOnce();
    useImageStore.setState({ selectionDraft: null });

    // ③ data-key-owner="true"（トーンカーブ制御点・ツールレールグループボタン等）は部品に任せる
    const owner = document.createElement('button');
    owner.dataset.keyOwner = 'true';
    expect(press('Backspace', {}, owner)).toBe(false);
    expect(applySelectionErase).not.toHaveBeenCalled();
    expect(removeSelected).not.toHaveBeenCalled();

    // ④ 右パネル（[data-editor-panel]）内にフォーカスがあるときは、選択範囲があっても操作削除を優先する
    const panel = document.createElement('aside');
    panel.setAttribute('data-editor-panel', '');
    const rowBtn = document.createElement('button');
    panel.append(rowBtn);
    document.body.append(panel);
    rowBtn.focus();
    expect(press('Backspace', {}, rowBtn)).toBe(true);
    expect(removeSelected).toHaveBeenCalledTimes(1);
    expect(applySelectionErase).not.toHaveBeenCalled();

    // ⑤ キャンバス側（舞台）にフォーカス＋選択範囲あり時は選択範囲を消す
    const stage = document.createElement('section');
    stage.setAttribute('data-editor-stage', '');
    stage.tabIndex = -1;
    document.body.append(stage);
    stage.focus();
    expect(press('Backspace', {}, stage)).toBe(true);
    expect(applySelectionErase).toHaveBeenCalledTimes(1);
    expect(removeSelected).toHaveBeenCalledTimes(1);

    // キャンバス側でも選択範囲がなければ操作削除へフォールバック
    useImageStore.setState({ selection: null });
    expect(press('Backspace', {}, stage)).toBe(true);
    expect(removeSelected).toHaveBeenCalledTimes(2);
  });

  it('Esc 連鎖（比較解除 → 作成中パス中止 → WB → 切り抜き → 描画 → 選択範囲解除 → 閉じる）', () => {
    const activeSelection = {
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
      tiles: [[0, 0]] as [number, number][],
      empty: false,
      refine: { morph: 0, feather: null, invert: false },
      canUndo: true,
      canRedo: false,
      unifiedCanUndo: true,
      unifiedCanRedo: false,
    };

    // 1. 多角形入力中に比較中なら比較を先に解除し、多角形の頂点は失わない（design.md §6）
    useImageStore.setState({
      compare: { mode: 'original', node: null, source: 'key', opName: null },
      selectionDraft: { kind: 'polygon', points: [[0, 0]], cursor: [5, 5], combine: 'replace' },
      selection: activeSelection,
    });
    expect(press('Escape')).toBe(true);
    expect(stopCompare).toHaveBeenCalledOnce();
    expect(cancelSelectionDraft).not.toHaveBeenCalled();
    expect(useImageStore.getState().selectionDraft).not.toBeNull();
    useImageStore.setState({ compare: null });

    // 2. 比較が消えたら次の Esc で作成中パスを中止
    expect(press('Escape')).toBe(true);
    expect(cancelSelectionDraft).toHaveBeenCalledOnce();
    expect(clearSelection).not.toHaveBeenCalled();
    expect(requestCloseEditor).not.toHaveBeenCalled();

    // 3. 選択範囲があれば解除してエディタは閉じない
    expect(press('Escape')).toBe(true);
    expect(clearSelection).toHaveBeenCalledOnce();
    expect(requestCloseEditor).not.toHaveBeenCalled();

    // 4. 選択範囲も消えたら次の Esc でエディタを閉じる
    expect(press('Escape')).toBe(true);
    expect(requestCloseEditor).toHaveBeenCalledOnce();
  });

  it('M22 段 6：レイヤーショートカット 5 種（⌘J・⌘G・⇧⌘G・⌥⌘G macOS 化け文字対応・⇧⌘N）と複数フレーム時の非漏洩', () => {
    expect(press('j', { metaKey: true, code: 'KeyJ' })).toBe(true);
    expect(duplicateSelectedLayer).toHaveBeenCalledOnce();

    expect(press('g', { metaKey: true, code: 'KeyG' })).toBe(true);
    expect(groupSelectedLayers).toHaveBeenCalledOnce();

    expect(press('G', { metaKey: true, shiftKey: true, code: 'KeyG' })).toBe(true);
    expect(ungroupSelectedLayer).toHaveBeenCalledOnce();

    // macOS では ⌥⌘G で e.key が '©' に化けるため e.code === 'KeyG' で確実に捕捉する
    expect(press('©', { metaKey: true, altKey: true, code: 'KeyG' })).toBe(true);
    expect(toggleLayerClipped).toHaveBeenCalledOnce();

    expect(press('N', { metaKey: true, shiftKey: true, code: 'KeyN' })).toBe(true);
    expect(addPixelLayer).toHaveBeenCalledOnce();

    // 複数フレーム画像ではレイヤー操作を実行せず、かつ true を返して背後ライブラリへ漏らさない
    vi.clearAllMocks();
    useEditorStore.setState({
      source: { kind: 'frames', width: 32, height: 32, frames: 4, format: 'rgba8', audio: null },
    });
    expect(press('j', { metaKey: true, code: 'KeyJ' })).toBe(true);
    expect(press('g', { metaKey: true, code: 'KeyG' })).toBe(true);
    expect(press('G', { metaKey: true, shiftKey: true, code: 'KeyG' })).toBe(true);
    expect(press('©', { metaKey: true, altKey: true, code: 'KeyG' })).toBe(true);
    expect(press('N', { metaKey: true, shiftKey: true, code: 'KeyN' })).toBe(true);
    expect(duplicateSelectedLayer).not.toHaveBeenCalled();
    expect(groupSelectedLayers).not.toHaveBeenCalled();
    expect(ungroupSelectedLayer).not.toHaveBeenCalled();
    expect(toggleLayerClipped).not.toHaveBeenCalled();
    expect(addPixelLayer).not.toHaveBeenCalled();
  });

  it('M22 段 6：レイヤータブ表示中は ↑↓・⌥⌘↑↓・⌫ がレイヤー操作へ切り替わり、Esc は案 L4 フローティング編集パネルを先に閉じる', () => {
    useImageStore.setState({ rightTab: 'layers' });
    expect(press('ArrowUp')).toBe(true);
    expect(press('ArrowDown')).toBe(true);
    expect(vi.mocked(selectAdjacentLayer).mock.calls).toEqual([[-1], [1]]);
    expect(selectAdjacent).not.toHaveBeenCalled();

    expect(press('ArrowUp', { metaKey: true, altKey: true })).toBe(true);
    expect(press('ArrowDown', { metaKey: true, altKey: true })).toBe(true);
    expect(vi.mocked(moveSelectedLayerInChain).mock.calls).toEqual([[-1], [1]]);
    expect(moveSelected).not.toHaveBeenCalled();

    // 選択範囲なし時の ⌫ は選択レイヤー削除
    expect(press('Backspace')).toBe(true);
    expect(removeSelectedLayer).toHaveBeenCalledOnce();
    expect(removeSelected).not.toHaveBeenCalled();

    // 案 L4 フローティング編集パネルが開いているとき、スライダー等の isKeyControl 上からも Escape で閉じる
    useImageStore.setState({
      floatingEditor: { layerId: 10, tab: 'adjust' },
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
    const range = document.createElement('input');
    range.type = 'range';
    expect(press('Escape', {}, range)).toBe(true);
    expect(closeFloatingEditor).toHaveBeenCalledOnce();
    expect(useImageStore.getState().floatingEditor).toBeNull();
    expect(clearSelection).not.toHaveBeenCalled();
    expect(requestCloseEditor).not.toHaveBeenCalled();

    // 案 L4 フローティング編集パネル（[data-editor-floating]）内にフォーカスがあるときの ⌫ は選択範囲消去へ誤爆させない（S-M1）
    const floating = document.createElement('aside');
    floating.setAttribute('data-editor-floating', '');
    const floatBtn = document.createElement('button');
    floating.append(floatBtn);
    document.body.append(floating);
    floatBtn.focus();
    vi.mocked(applySelectionErase).mockClear();
    vi.mocked(removeSelectedLayer).mockClear();
    expect(press('Backspace', {}, floatBtn)).toBe(true);
    expect(applySelectionErase).not.toHaveBeenCalled();
    expect(removeSelectedLayer).toHaveBeenCalledOnce();
    floating.remove();

    // 情報パネル（panel: 'info'）や操作タブでは従来の操作リスト挙動へ戻る
    useEditorStore.setState({ panel: 'info' });
    expect(press('ArrowDown')).toBe(true);
    expect(selectAdjacent).toHaveBeenCalledWith(1);
  });
});
