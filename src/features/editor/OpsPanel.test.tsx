import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { useMenuStore } from '../../components/Menu/menuStore';
import { editor } from '../../i18n/ja/editor';
import type { EditNodeDto, EditWritableFormatDto, OutputSpec } from '../../ipc/edit';
import type { ItemSummaryDto } from '../../ipc/items';
import { useEditorKeys } from './editorKeys';
import { requestCloseEditor } from './editorSave';
import {
  addOp,
  moveNode,
  moveNodeTo,
  removeNode,
  resetNodeParams,
  selectNode,
  sendParam,
  setNodeEnabled,
  setOutputFormat,
  useEditorStore,
} from './editorStore';
import { OpsPanel } from './OpsPanel';
import { cancelParamDrag } from './ParamFields';
import { isParamDragging } from './paramSend';

vi.mock('./editorSave', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./editorSave')>()),
  requestCloseEditor: vi.fn(async () => true),
}));

vi.mock('./editorStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./editorStore')>();
  return {
    ...actual,
    addOp: vi.fn(),
    moveNode: vi.fn(),
    moveNodeTo: vi.fn(),
    removeNode: vi.fn(),
    resetNodeParams: vi.fn(() => true),
    selectNode: vi.fn((id: number | null, by: 'pointer' | 'key' | 'created' = 'pointer') =>
      actual.useEditorStore.setState({ selected: id, selectedBy: by }),
    ),
    sendParam: vi.fn(),
    setNodeEnabled: vi.fn(),
    setOutputFormat: vi.fn(),
  };
});

vi.mock('../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/items')>()),
  getItemDetail: vi.fn(async () => ({ originalName: 'hero.png' })),
}));

function OpsPanelWithKeys() {
  useEditorKeys(true);
  return <OpsPanel />;
}

const t = editor;

function node(
  id: number,
  op: string,
  params: Record<string, unknown>,
  over: Partial<EditNodeDto> = {},
) {
  return { id, op, v: 1, enabled: true, params, log: null, ...over } as EditNodeDto;
}

const OUTPUT_KEEP = [
  { id: 0, from: { from: 'input', id: 0 }, format: { type: 'keep' }, expand: { type: 'one' } },
] as unknown as OutputSpec[];

function setDoc(nodes: EditNodeDto[], selected: number | null = null, outputs = OUTPUT_KEEP) {
  useEditorStore.setState({
    phase: 'open',
    kind: 'image',
    item: { id: 7, title: 'hero', ext: 'png', kind: 'image' } as ItemSummaryDto,
    source: { kind: 'image', width: 64, height: 32, frames: null, format: 'png', audio: null },
    status: {
      rev: 2,
      head: 2,
      provisional: false,
      canUndo: true,
      canRedo: false,
      dirty: true,
      saving: null,
      needsReopen: false,
    },
    doc: {
      order: nodes.map((n) => n.id),
      nodes: Object.fromEntries(nodes.map((n) => [n.id, n])),
      outputs,
    },
    selected,
    issues: [],
    warnings: [],
    acked: 0,
  });
}

beforeEach(() => {
  vi.clearAllMocks();
});

afterEach(() => {
  useEditorStore.setState({
    phase: 'closed',
    selected: null,
    item: null,
    originalFormat: null,
    writableFormats: null,
  });
  useMenuStore.setState({ menu: null });
});

describe('操作の並び', () => {
  it('1 行に名前・要約・有効のスイッチ・並べ替え・消す', () => {
    setDoc([
      node(1, 'image.crop', { rect: { x: 0, y: 0, w: 32, h: 16 } }),
      node(2, 'image.flip', { axis: 'vertical' }, { enabled: false }),
    ]);
    render(<OpsPanel />);
    const rows = within(screen.getByRole('list', { name: t.stack })).getAllByRole('listitem');
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveTextContent(`切り抜き${t.size('32', '16')}`);
    expect(screen.getByRole('switch', { name: t.enableOp('反転') })).not.toBeChecked();
    // 先頭は上へ動かせない
    expect(within(rows[0] as HTMLElement).getByRole('button', { name: t.moveUp })).toBeDisabled();
    fireEvent.click(within(rows[0] as HTMLElement).getByRole('button', { name: t.moveDown }));
    expect(moveNode).toHaveBeenCalledWith(1, 1);
    fireEvent.click(screen.getByRole('switch', { name: t.enableOp('反転') }));
    expect(setNodeEnabled).toHaveBeenCalledWith(2, true);
    fireEvent.click(screen.getByRole('button', { name: t.removeOp('切り抜き') }));
    expect(removeNode).toHaveBeenCalledWith(1);
    fireEvent.click(screen.getByRole('button', { name: t.selectOp('反転') }));
    expect(selectNode).toHaveBeenCalledWith(2);
  });

  it('点線の「操作を追加」は分類ごとのポップオーバー（調整・効果が先頭、描画・音声は出さない）', () => {
    setDoc([]);
    render(<OpsPanel />);
    expect(screen.getByText(t.opsEmpty)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: t.addOp }));
    const pop = screen.getByRole('dialog', { name: t.addOpMenu });
    const tabs = within(pop).getAllByRole('tab');
    expect(tabs.map((el) => el.textContent)).toEqual([
      t.opCategories.adjust,
      t.opCategories.filter,
      t.opCategories.geometry,
      t.opCategories.convert,
      t.opCategories.sprite,
      t.opCategories.meta,
    ]);
    fireEvent.click(within(pop).getByRole('tab', { name: t.opCategories.geometry }));
    fireEvent.click(within(pop).getByRole('menuitem', { name: '切り抜き' }));
    expect(addOp).toHaveBeenCalledWith('image.crop');
  });

  it('静止画では局所トーンとかすみの除去の両方が出て、アニメーション（Frames）ではかすみの除去が除外される（M33a）', () => {
    setDoc([]);
    const { unmount } = render(<OpsPanel />);
    fireEvent.click(screen.getByRole('button', { name: t.addOp }));
    const stillPop = screen.getByRole('dialog', { name: t.addOpMenu });
    expect(within(stillPop).getByRole('menuitem', { name: '局所トーン' })).toBeInTheDocument();
    expect(within(stillPop).getByRole('menuitem', { name: 'かすみの除去' })).toBeInTheDocument();
    unmount();

    useEditorStore.setState({
      source: { kind: 'frames', width: 64, height: 32, frames: 4, format: 'rgba8', audio: null },
    });
    render(<OpsPanel />);
    fireEvent.click(screen.getByRole('button', { name: t.addOp }));
    const framesPop = screen.getByRole('dialog', { name: t.addOpMenu });
    expect(within(framesPop).getByRole('menuitem', { name: '局所トーン' })).toBeInTheDocument();
    expect(
      within(framesPop).queryByRole('menuitem', { name: 'かすみの除去' }),
    ).not.toBeInTheDocument();
    expect(
      within(framesPop).queryByRole('menuitem', { name: '自動レベル補正' }),
    ).not.toBeInTheDocument();
  });
});

describe('引数パネル', () => {
  it('選んでいなければ案内、選べば ParamSchema から欄を組む（表示の条件に従う）', () => {
    const convert = node(3, 'image.convert', {
      format: 'rgba8',
      colors: 256,
      dither: 'none',
      matte: [255, 255, 255],
    });
    setDoc([convert]);
    const { rerender } = render(<OpsPanel />);
    expect(screen.getByText(t.opsHint)).toBeInTheDocument();

    setDoc([convert], 3);
    rerender(<OpsPanel />);
    // 案 A：重複 <h3> を置かず、行直下のインライン本体を展開する
    expect(screen.getByRole('button', { name: t.selectOp('画素の形式') })).toHaveAttribute(
      'aria-expanded',
      'true',
    );
    expect(screen.queryByRole('heading', { name: '画素の形式' })).toBeNull();
    // 列挙が 5 個以上なので選択
    expect(screen.getByRole('combobox', { name: '形式' })).toHaveValue('rgba8');
    expect(screen.queryByText('色の数')).toBeNull();
    expect(screen.queryByText('ディザ')).toBeNull();

    // パレットにすると色の数（数の欄とスライダー）・ディザ（3 個なのでセグメント）が出る
    setDoc([{ ...convert, params: { ...(convert.params as object), format: 'indexed8' } }], 3);
    rerender(<OpsPanel />);
    expect(screen.getByRole('slider', { name: '色の数' })).toHaveValue('256');
    expect(screen.getByRole('spinbutton', { name: '色の数' })).toHaveValue(256);
    expect(screen.getByRole('group', { name: 'ディザ' })).toBeInTheDocument();
    fireEvent.change(screen.getByRole('combobox', { name: '形式' }), { target: { value: 'rgb8' } });
    expect(sendParam).toHaveBeenCalledWith(3, 'format', { kind: 'set', value: 'rgb8' });
  });

  it('レベルのチャンネルは 5 つの小数の欄で、ない項目を既定値で埋めたチャンネル全体を送る（M19 段 1）', () => {
    setDoc([node(6, 'adjust.levels', { red: { inWhite: 0.8 } })], 6);
    render(<OpsPanel />);
    const red = within(screen.getByRole('group', { name: 'レッド' }));
    expect(red.getByRole('spinbutton', { name: t.levels.inWhite })).toHaveValue(0.8);
    expect(red.getByRole('spinbutton', { name: t.levels.gamma })).toHaveValue(1);
    fireEvent.change(red.getByRole('spinbutton', { name: t.levels.gamma }), {
      target: { value: '1.25' },
    });
    expect(sendParam).toHaveBeenLastCalledWith(6, 'red', {
      kind: 'nudge',
      value: { inBlack: 0, inWhite: 0.8, gamma: 1.25, outBlack: 0, outWhite: 1 },
    });
  });

  it('チャンネルミキサーの行は 4 つの % の欄で、行全体を送る。モノクロではグレーの行だけを出す（M19 段 2）', () => {
    const mixer = node(7, 'adjust.channel_mixer', { blue: { r: 0, g: 10, b: 90, constant: 0 } });
    setDoc([mixer], 7);
    const { rerender } = render(<OpsPanel />);
    const blue = within(screen.getByRole('group', { name: 'ブルーの出力' }));
    const gInput = blue.getByRole('spinbutton', { name: t.mixer.g });
    expect(gInput).toHaveValue(10);
    expect(blue.getAllByText('%')).toHaveLength(4);
    // 入力欄と % はラベルと分けた 1 つのチャンクに置き、行ごとの位置が揃う
    expect(gInput.previousElementSibling).toBeNull();
    expect(gInput.nextElementSibling).toHaveTextContent('%');
    fireEvent.change(blue.getByRole('spinbutton', { name: t.mixer.constant }), {
      target: { value: '-20' },
    });
    expect(sendParam).toHaveBeenLastCalledWith(7, 'blue', {
      kind: 'nudge',
      value: { r: 0, g: 10, b: 90, constant: -20 },
    });
    expect(screen.queryByRole('group', { name: 'グレーの出力' })).toBeNull();
    setDoc([{ ...mixer, params: { mode: 'monochrome' } }], 7);
    rerender(<OpsPanel />);
    const gray = within(screen.getByRole('group', { name: 'グレーの出力' }));
    const grayR = gray.getByRole('spinbutton', { name: t.mixer.r }) as HTMLInputElement;
    expect(grayR).toHaveValue(21.26);
    // モノクロの既定は小数だが、1% 刻みの増減も小数の手打ちも通る
    grayR.stepUp();
    expect(grayR.value).toBe('22');
    fireEvent.change(grayR, { target: { value: '21.5' } });
    expect(sendParam).toHaveBeenLastCalledWith(7, 'gray', {
      kind: 'nudge',
      value: { r: 21.5, g: 71.52, b: 7.22, constant: 0 },
    });
    expect(screen.queryByRole('group', { name: 'ブルーの出力' })).toBeNull();
  });

  it('コンプレッサーの比は数の欄と［∞］のスイッチ（∞ のあいだは「∞:1」、切ると最後の数）。パンチは先読みを出さない', () => {
    const comp = node(4, 'audio.compress', { style: 'clean', ratio: 3 });
    setDoc([comp], 4);
    const { rerender } = render(<OpsPanel />);
    expect(screen.getByRole('spinbutton', { name: '比' })).toHaveValue(3);
    expect(screen.getByText(':1')).toBeInTheDocument();
    expect(screen.getByRole('spinbutton', { name: '先読み' })).toBeInTheDocument();
    const inf = screen.getByRole('switch', { name: t.compressionRatioInfiniteSwitch });
    expect(inf).not.toBeChecked();
    fireEvent.click(inf);
    expect(sendParam).toHaveBeenLastCalledWith(4, 'ratio', { kind: 'set', value: 'inf' });

    setDoc([{ ...comp, params: { style: 'punch', ratio: 'inf' } }], 4);
    rerender(<OpsPanel />);
    expect(screen.queryByRole('spinbutton', { name: '比' })).toBeNull();
    expect(screen.getByText(t.compressionRatioInfinite)).toBeInTheDocument();
    expect(screen.queryByRole('spinbutton', { name: '先読み' })).toBeNull();
    fireEvent.click(screen.getByRole('switch', { name: t.compressionRatioInfiniteSwitch }));
    expect(sendParam).toHaveBeenLastCalledWith(4, 'ratio', { kind: 'set', value: 3 });
  });

  it('イコライザのバンドの欄の差し込みは audio.eq の bands だけ（コンプのサイドチェーンは数）', () => {
    const Bands = ({ node: id }: { node: number }) => <p>{`バンドの欄 ${id}`}</p>;
    setDoc(
      [
        node(4, 'audio.compress', { sidechain: [] }),
        node(5, 'audio.eq', { bands: [], phase: 'minimum', gainDb: 0 }),
      ],
      4,
    );
    const { rerender } = render(<OpsPanel fields={{ eqBands: Bands }} />);
    expect(screen.queryByText(/バンドの欄/)).toBeNull();
    expect(screen.getByText('サイドチェーンのフィルタ')).toBeInTheDocument();
    act(() => useEditorStore.setState({ selected: 5 }));
    rerender(<OpsPanel fields={{ eqBands: Bands }} />);
    expect(screen.getByText('バンドの欄 5')).toBeInTheDocument();
  });

  it('送り方：ドラッグ中は preview、離したら確定、矢印・数の入力は merge、Enter・離れたら seal', () => {
    setDoc(
      [
        node(3, 'image.convert', {
          format: 'indexed8',
          colors: 256,
          dither: 'none',
          matte: [0, 0, 0],
        }),
      ],
      3,
    );
    render(<OpsPanel />);
    const slider = screen.getByRole('slider', { name: '色の数' });
    fireEvent.pointerDown(slider);
    fireEvent.change(slider, { target: { value: '16' } });
    fireEvent.pointerUp(slider);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 16 }],
      [3, 'colors', { kind: 'release' }],
    ]);
    vi.mocked(sendParam).mockClear();
    // キーボード（ドラッグでない）の変更は merge
    fireEvent.change(slider, { target: { value: '15' } });
    expect(sendParam).toHaveBeenLastCalledWith(3, 'colors', { kind: 'nudge', value: 15 });
    vi.mocked(sendParam).mockClear();
    const number = screen.getByRole('spinbutton', { name: '色の数' });
    fireEvent.change(number, { target: { value: '12' } });
    fireEvent.keyDown(number, { key: 'Enter' });
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 12 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();
    // 範囲の外は打っている間は送らず、Enter で収めて送る
    fireEvent.change(number, { target: { value: '999' } });
    expect(sendParam).not.toHaveBeenCalled();
    fireEvent.blur(number);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 256 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
  });

  it('スライダー：動かさずに押して離す・未変更の focus→blur では何も送らず、drag→release 後の blur も seal を送らない', () => {
    setDoc(
      [
        node(3, 'image.convert', {
          format: 'indexed8',
          colors: 128,
          dither: 'none',
          matte: [0, 0, 0],
        }),
      ],
      3,
    );
    const { unmount } = render(<OpsPanelWithKeys />);
    const slider = screen.getByRole('slider', { name: '色の数' });

    // 押して動かさずに離す・blur
    fireEvent.pointerDown(slider, { button: 0, pointerId: 1 });
    fireEvent.pointerUp(window, { pointerId: 1 });
    fireEvent.blur(slider);
    expect(sendParam).not.toHaveBeenCalled();

    // 押して動かさずに pointerCancel / Escape
    fireEvent.pointerDown(slider, { button: 0, pointerId: 2 });
    fireEvent.pointerCancel(window, { pointerId: 2 });
    fireEvent.pointerDown(slider, { button: 0, pointerId: 3 });
    fireEvent.keyDown(document.body, { key: 'Escape' });
    fireEvent.pointerUp(window, { pointerId: 3 });
    fireEvent.blur(slider);
    expect(sendParam).not.toHaveBeenCalled();
    expect(requestCloseEditor).not.toHaveBeenCalled();

    // drag → release 確定直後の blur では余計な seal を送らない
    fireEvent.pointerDown(slider, { button: 0, pointerId: 5 });
    fireEvent.change(slider, { target: { value: '64' } });
    fireEvent.pointerUp(window, { pointerId: 5 });
    fireEvent.blur(slider);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 64 }],
      [3, 'colors', { kind: 'release' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // drag 中に Escape でキャンセルすると cancel を送り、続く pointerUp / blur では何も送らない
    fireEvent.pointerDown(slider, { button: 0, pointerId: 6 });
    fireEvent.change(slider, { target: { value: '32' } });
    fireEvent.keyDown(document.body, { key: 'Escape' });
    fireEvent.pointerUp(window, { pointerId: 6 });
    fireEvent.blur(slider);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 32 }],
      [3, 'colors', { kind: 'cancel' }],
    ]);
    expect(requestCloseEditor).not.toHaveBeenCalled();
    vi.mocked(sendParam).mockClear();

    // drag 中に pointerCancel すると cancel を送り、続く blur では何も送らない
    fireEvent.pointerDown(slider, { button: 0, pointerId: 7 });
    fireEvent.change(slider, { target: { value: '48' } });
    fireEvent.pointerCancel(window, { pointerId: 7 });
    fireEvent.blur(slider);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 48 }],
      [3, 'colors', { kind: 'cancel' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // 非ドラッグで未変更のまま focus → blur しても何も送らない
    fireEvent.focus(slider);
    fireEvent.blur(slider);
    expect(sendParam).not.toHaveBeenCalled();

    // キーボード等の非ドラッグ変更は nudge → blur で seal を 1 回だけ送り、再度の focus → blur では送らない
    fireEvent.focus(slider);
    fireEvent.change(slider, { target: { value: '24' } });
    fireEvent.blur(slider);
    fireEvent.focus(slider);
    fireEvent.blur(slider);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 24 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // drag したまま pointerUp なしで blur したら release のみ（余計な seal なし。後続 change も nudge にならない）
    fireEvent.pointerDown(slider, { button: 0, pointerId: 9 });
    fireEvent.change(slider, { target: { value: '20' } });
    fireEvent.blur(slider);
    fireEvent.change(slider, { target: { value: '25' } });
    fireEvent.pointerUp(window, { pointerId: 9 });
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 20 }],
      [3, 'colors', { kind: 'release' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // drag したままアンマウントされたら cancel を送る
    fireEvent.pointerDown(slider, { button: 0, pointerId: 10 });
    fireEvent.change(slider, { target: { value: '18' } });
    unmount();
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 18 }],
      [3, 'colors', { kind: 'cancel' }],
    ]);
  });

  it('スライダー：useEditorKeys との Escape 統合・Escape 後の後続 change 無視・Ctrl+左クリック除外・未 seal nudge 整合', () => {
    setDoc(
      [
        node(3, 'image.convert', {
          format: 'indexed8',
          colors: 128,
          dither: 'none',
          matte: [0, 0, 0],
        }),
      ],
      3,
    );
    const { unmount } = render(<OpsPanelWithKeys />);
    const slider = screen.getByRole('slider', { name: '色の数' });

    // フォーカスが <input> 外（document.body：macOS WKWebView の挙動）でも Escape でエディタを閉じずドラッグだけキャンセルし表示値も戻る
    fireEvent.pointerDown(slider, { button: 0, pointerId: 1 });
    fireEvent.change(slider, { target: { value: '32' } });
    expect(slider).toHaveValue('32');
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(requestCloseEditor).not.toHaveBeenCalled();
    expect(slider).toHaveValue('128');
    expect(cancelParamDrag()).toBe(false);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 32 }],
      [3, 'colors', { kind: 'cancel' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // Escape 後、pointerUp 前に後続の change が来ても nudge は送られず表示値も確定値のまま
    fireEvent.change(slider, { target: { value: '50' } });
    expect(sendParam).not.toHaveBeenCalled();
    expect(slider).toHaveValue('128');

    // pointerUp 後に通常操作（ドラッグ・キーボード）へ復帰できる
    fireEvent.pointerUp(window, { pointerId: 1 });
    expect(sendParam).not.toHaveBeenCalled();
    fireEvent.pointerDown(slider, { button: 0, pointerId: 2 });
    fireEvent.change(slider, { target: { value: '64' } });
    fireEvent.pointerUp(window, { pointerId: 2 });
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 64 }],
      [3, 'colors', { kind: 'release' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // スライダー自身にフォーカスがある状態（isKeyControl）でも Escape でドラッグをキャンセルしエディタは閉じない
    // その後 pointerUp 未到達のまま矢印キーを押しても即復帰して nudge できる
    fireEvent.focus(slider);
    fireEvent.pointerDown(slider, { button: 0, pointerId: 3 });
    fireEvent.change(slider, { target: { value: '40' } });
    fireEvent.keyDown(slider, { key: 'Escape' });
    expect(requestCloseEditor).not.toHaveBeenCalled();
    expect(slider).toHaveValue('128');
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 40 }],
      [3, 'colors', { kind: 'cancel' }],
    ]);
    vi.mocked(sendParam).mockClear();
    fireEvent.keyDown(slider, { key: 'ArrowRight' });
    fireEvent.change(slider, { target: { value: '129' } });
    fireEvent.blur(slider);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 129 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // ドラッグ中に window blur したら release してドラッグ状態・リスナーを即クリアする
    fireEvent.pointerDown(slider, { button: 0, pointerId: 11 });
    fireEvent.change(slider, { target: { value: '70' } });
    fireEvent.blur(window);
    fireEvent.change(slider, { target: { value: '72' } });
    fireEvent.blur(slider);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'drag', value: 70 }],
      [3, 'colors', { kind: 'release' }],
      [3, 'colors', { kind: 'nudge', value: 72 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // 非ドラッグ時の Escape（フォーカス外）は今までどおり requestCloseEditor を呼ぶ
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(requestCloseEditor).toHaveBeenCalledTimes(1);
    vi.mocked(requestCloseEditor).mockClear();

    // macOS の Ctrl+左クリックではドラッグ状態に入らない
    fireEvent.pointerDown(slider, { button: 0, ctrlKey: true, pointerId: 4 });
    expect(cancelParamDrag()).toBe(false);
    fireEvent.pointerUp(window, { pointerId: 4 });
    expect(sendParam).not.toHaveBeenCalled();

    // キーボード nudge（未 seal）の直後にマウスドラッグを始めると、drag の前に seal して open_merge を閉じる
    fireEvent.focus(slider);
    fireEvent.change(slider, { target: { value: '24' } });
    fireEvent.pointerDown(slider, { button: 0, pointerId: 5 });
    fireEvent.change(slider, { target: { value: '60' } });
    fireEvent.pointerUp(window, { pointerId: 5 });
    fireEvent.blur(slider);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 24 }],
      [3, 'colors', { kind: 'seal' }],
      [3, 'colors', { kind: 'drag', value: 60 }],
      [3, 'colors', { kind: 'release' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // キーボード nudge（未 seal）のままアンマウントされても seal が漏れない
    fireEvent.focus(slider);
    fireEvent.change(slider, { target: { value: '22' } });
    unmount();
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 22 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
  });

  it('NumberInput：範囲内入力途中の Escape → blur とアンマウントで seal を 1 回だけ送り、未入力の Escape → blur では送らない', () => {
    setDoc(
      [
        node(3, 'image.convert', {
          format: 'indexed8',
          colors: 256,
          dither: 'none',
          matte: [0, 0, 0],
        }),
      ],
      3,
    );
    const { unmount } = render(<OpsPanel />);
    const number = screen.getByRole('spinbutton', { name: '色の数' });

    // 未入力のまま Escape → blur では何も送らない
    fireEvent.focus(number);
    fireEvent.keyDown(number, { key: 'Escape' });
    fireEvent.blur(number);
    // 範囲外入力で onValue を 1 度も送らず Escape → blur しても何も送らない
    fireEvent.change(number, { target: { value: '999' } });
    fireEvent.keyDown(number, { key: 'Escape' });
    fireEvent.blur(number);
    expect(sendParam).not.toHaveBeenCalled();

    // 範囲内の値をタイプ（即時 nudge 送信）→ Escape → blur で必ず seal が 1 回だけ送られる
    fireEvent.change(number, { target: { value: '12' } });
    fireEvent.keyDown(number, { key: 'Escape' });
    fireEvent.blur(number);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 12 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // 範囲内タイプ後に未送信の範囲外入力をして Escape → blur しても seal が 1 回だけ送られる
    fireEvent.change(number, { target: { value: '16' } });
    fireEvent.change(number, { target: { value: '999' } });
    fireEvent.keyDown(number, { key: 'Escape' });
    fireEvent.blur(number);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 16 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // 範囲内タイプ後に未 seal のままアンマウントされても seal が 1 回送られる
    fireEvent.change(number, { target: { value: '24' } });
    unmount();
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 24 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
  });

  it('ColorParam：hex 編集後の外クリック（pointerDown + blur）で nudge → seal を順に送り、再オープン未変更・同 RGBA では送らない', () => {
    setDoc(
      [
        node(8, 'image.canvas', { rect: { x: 0, y: 0, w: 64, h: 32 }, fill: [255, 0, 0, 255] }),
        node(9, 'image.canvas', { rect: { x: 0, y: 0, w: 64, h: 32 }, fill: [0, 0, 0, 255] }),
      ],
      8,
    );
    const { rerender } = render(<OpsPanel />);
    const swatch = (hex: string) =>
      screen.getByRole('button', { name: t.paramColor('広げた部分の色', hex) });

    // hex を編集して Enter せずポップオーバー外を pointerDown（＋ blur）して閉じると nudge → seal の順に送られる
    fireEvent.click(swatch('#FF0000'));
    const hex = screen.getByRole('textbox', { name: t.hex });
    fireEvent.focus(hex);
    fireEvent.change(hex, { target: { value: '#00FF00' } });
    act(() => {
      fireEvent.pointerDown(document.body);
      fireEvent.blur(hex);
    });
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [8, 'fill', { kind: 'nudge', value: [0, 255, 0, 255] }],
      [8, 'fill', { kind: 'seal' }],
    ]);
    expect(screen.queryByRole('textbox', { name: t.hex })).toBeNull();
    vi.mocked(sendParam).mockClear();

    // 次回、未変更のまま開いて閉じても余計な seal は飛ばない
    fireEvent.click(swatch('#00FF00'));
    fireEvent.pointerDown(document.body);
    expect(screen.queryByRole('textbox', { name: t.hex })).toBeNull();
    expect(sendParam).not.toHaveBeenCalled();

    // hex を編集して Enter せず見本を押しても（pointerDown → blur → click）nudge → seal が順に送られる
    fireEvent.click(swatch('#00FF00'));
    const hex2 = screen.getByRole('textbox', { name: t.hex });
    fireEvent.change(hex2, { target: { value: '#0000FF' } });
    act(() => {
      const btn = swatch('#00FF00');
      fireEvent.pointerDown(btn);
      fireEvent.blur(hex2);
      fireEvent.click(btn);
    });
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [8, 'fill', { kind: 'nudge', value: [0, 0, 255, 255] }],
      [8, 'fill', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // hex 編集途中の Escape では未確定テキストを破棄して閉じ、trailing blur でも送らない
    fireEvent.click(swatch('#0000FF'));
    const hex3 = screen.getByRole('textbox', { name: t.hex });
    fireEvent.change(hex3, { target: { value: '#123456' } });
    act(() => {
      fireEvent.keyDown(window, { key: 'Escape' });
      fireEvent.blur(hex3);
    });
    expect(screen.queryByRole('textbox', { name: t.hex })).toBeNull();
    expect(sendParam).not.toHaveBeenCalled();

    // 同じ RGBA になる操作（黒の色相・彩度変更）では nudge も seal も送らない
    act(() => useEditorStore.setState({ selected: 9 }));
    rerender(<OpsPanel />);
    fireEvent.click(swatch('#000000'));
    fireEvent.change(screen.getByRole('slider', { name: t.hue }), { target: { value: '180' } });
    fireEvent.change(screen.getByRole('slider', { name: t.saturation }), {
      target: { value: '50' },
    });
    fireEvent.pointerDown(document.body);
    expect(sendParam).not.toHaveBeenCalled();
  });

  it('NumberInput・TimeField・ColorParam：未変更の blur やクローズでは seal を送らない', () => {
    setDoc(
      [
        node(3, 'image.convert', {
          format: 'indexed8',
          colors: 256,
          dither: 'none',
          matte: [0, 0, 0],
        }),
        node(7, 'adjust.channel_mixer', { blue: { r: 0, g: 10, b: 90, constant: 0 } }),
        node(8, 'image.canvas', { rect: { x: 0, y: 0, w: 64, h: 32 }, fill: [255, 0, 0, 255] }),
        node(9, 'audio.trim', { start: 0, end: null }),
      ],
      3,
    );
    const { rerender } = render(<OpsPanel />);
    const number = screen.getByRole('spinbutton', { name: '色の数' });

    // 未変更のまま focus → blur / Enter
    fireEvent.focus(number);
    fireEvent.blur(number);
    fireEvent.focus(number);
    fireEvent.keyDown(number, { key: 'Enter' });
    // すでに上限（256）のとき範囲外（999）を入れて blur しても値は変わらないので送らない
    fireEvent.change(number, { target: { value: '999' } });
    fireEvent.blur(number);
    expect(sendParam).not.toHaveBeenCalled();

    // 変更して Enter すれば nudge → seal、そのまま未変更で blur しても 2 回目の seal は送らない
    fireEvent.change(number, { target: { value: '12' } });
    fireEvent.keyDown(number, { key: 'Enter' });
    fireEvent.blur(number);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 12 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // 変更して blur すれば nudge → seal
    fireEvent.change(number, { target: { value: '20' } });
    fireEvent.blur(number);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [3, 'colors', { kind: 'nudge', value: 20 }],
      [3, 'colors', { kind: 'seal' }],
    ]);
    vi.mocked(sendParam).mockClear();

    // ミキサー欄：未変更の focus → blur では seal を送らない
    act(() => useEditorStore.setState({ selected: 7 }));
    rerender(<OpsPanel />);
    const gInput = within(screen.getByRole('group', { name: 'ブルーの出力' })).getByRole(
      'spinbutton',
      { name: t.mixer.g },
    );
    fireEvent.focus(gInput);
    fireEvent.blur(gInput);
    expect(sendParam).not.toHaveBeenCalled();

    // ColorParam：開いて何も変えずに閉じても（hex 欄の未変更 blur を含む）seal を送らない
    act(() => useEditorStore.setState({ selected: 8 }));
    rerender(<OpsPanel />);
    const swatch = screen.getByRole('button', { name: t.paramColor('広げた部分の色', '#FF0000') });
    fireEvent.click(swatch);
    const hex = screen.getByRole('textbox', { name: t.hex });
    fireEvent.focus(hex);
    fireEvent.blur(hex);
    fireEvent.click(swatch);
    expect(sendParam).not.toHaveBeenCalled();

    // TimeField（SamplesParam）：未変更の focus → blur では送らず、変更後 blur なら nudge → seal
    act(() => useEditorStore.setState({ selected: 9 }));
    rerender(<OpsPanel time={{ rate: () => 48_000, frames: () => 96_000 }} />);
    const start = screen.getByRole('textbox', { name: '開始' });
    fireEvent.focus(start);
    fireEvent.blur(start);
    expect(sendParam).not.toHaveBeenCalled();
    fireEvent.change(start, { target: { value: '0:01.000' } });
    fireEvent.blur(start);
    expect(vi.mocked(sendParam).mock.calls).toEqual([
      [9, 'start', { kind: 'nudge', value: 48_000 }],
      [9, 'start', { kind: 'seal' }],
    ]);
  });

  it('矩形は X・Y・幅・高さ、長さは px｜%｜自動。指摘はその欄の下に role="alert"', () => {
    setDoc(
      [
        node(4, 'image.crop', { rect: { x: 1, y: 2, w: 30, h: 20 } }),
        node(5, 'image.resize', { width: { px: 32 }, height: 'auto', filter: 'nearest' }),
      ],
      4,
    );
    useEditorStore.setState({
      issues: [
        { node: 4, param: 'rect', code: 'outOfRange', severity: 'error', message: '入力の外です' },
      ],
    });
    const { rerender } = render(<OpsPanel />);
    const rect = screen.getByRole('group', { name: '範囲' });
    fireEvent.change(within(rect).getByLabelText(t.rect.w), { target: { value: '31' } });
    expect(sendParam).toHaveBeenLastCalledWith(4, 'rect', {
      kind: 'nudge',
      value: { x: 1, y: 2, w: 31, h: 20 },
    });
    expect(screen.getByRole('alert')).toHaveTextContent(`${t.issues.outOfRange}（入力の外です）`);

    useEditorStore.setState({ selected: 5, issues: [] });
    rerender(<OpsPanel />);
    const width = screen.getByRole('group', { name: t.lengthMode('幅') });
    expect(within(width).getByRole('button', { name: 'px' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    fireEvent.click(within(width).getByRole('button', { name: '%' }));
    expect(sendParam).toHaveBeenLastCalledWith(5, 'width', {
      kind: 'set',
      value: { scale: { num: 100, den: 100 } },
    });
    const height = screen.getByRole('group', { name: t.lengthMode('高さ') });
    expect(within(height).getByRole('button', { name: t.lengthModes.auto })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
  });

  it('任意の角度の回転（M19 段 4）：hidden な size は画面に出さず、size への検証指摘はノードの alert に出す', () => {
    setDoc(
      [
        node(9, 'image.rotate', {
          angle: 12.5,
          canvas: 'crop',
          filter: 'lanczos3',
          size: { w: 0, h: 100 },
        }),
      ],
      9,
    );
    useEditorStore.setState({
      issues: [
        {
          node: 9,
          param: 'size',
          code: 'outOfRange',
          severity: 'error',
          message: '大きさは 1 px 以上にしてください',
        },
      ],
    });
    render(<OpsPanel />);
    expect(screen.getByRole('button', { name: t.selectOp('傾き・回転') })).toHaveAttribute(
      'aria-expanded',
      'true',
    );
    expect(screen.queryByRole('heading', { name: '傾き・回転' })).toBeNull();
    expect(screen.getByRole('slider', { name: '角度' })).toHaveValue('12.5');
    expect(screen.getByRole('group', { name: 'キャンバス' })).toBeInTheDocument();
    expect(screen.getByRole('group', { name: '補間' })).toBeInTheDocument();
    // hidden な size は欄にも「詳細」アコーディオンにも出ない
    expect(screen.queryByText('大きさ')).toBeNull();
    expect(screen.queryByText(t.advanced)).toBeNull();
    // それでも size への検証エラーは消さずにノードの alert として出す
    expect(screen.getByRole('alert')).toHaveTextContent(
      `${t.issues.outOfRange}（大きさは 1 px 以上にしてください）`,
    );
  });

  it('前の操作を選んで後ろに描画があれば「後ろの描画の位置はそのままです」', () => {
    setDoc(
      [
        node(4, 'image.crop', { rect: { x: 0, y: 0, w: 8, h: 8 } }),
        node(6, 'paint.actions', { actions: [] }, { log: { field: 'actions', count: 2 } }),
      ],
      4,
    );
    const { rerender } = render(<OpsPanel />);
    expect(screen.getByText(t.laterPaint)).toBeInTheDocument();
    // 描画は描いたものの数（引数の値は [] で届き、数はノードの log）
    useEditorStore.setState({ selected: 6 });
    rerender(<OpsPanel />);
    expect(screen.getByText('描いたもの').nextSibling).toHaveTextContent('2');
    expect(screen.queryByText(t.laterPaint)).toBeNull();
  });

  it('既定値が null の引数は「指定する」のスイッチ（キャンバスの広げた部分の色）', () => {
    setDoc([node(7, 'image.canvas', { rect: { x: 0, y: 0, w: 64, h: 32 }, fill: null })], 7);
    render(<OpsPanel />);
    const toggle = screen.getByRole('switch', { name: t.specifyParam('広げた部分の色') });
    expect(toggle).not.toBeChecked();
    fireEvent.click(toggle);
    expect(sendParam).toHaveBeenLastCalledWith(7, 'fill', { kind: 'set', value: [0, 0, 0, 255] });
  });
});

describe('引数の欄の手元の値', () => {
  it('別の操作を選ぶと欄を作り直し、前の操作の手元の値を持ち越さない（送るのも新しい操作の値）', () => {
    setDoc(
      [
        node(1, 'image.crop', { rect: { x: 0, y: 0, w: 15, h: 80 } }),
        node(2, 'image.canvas', { rect: { x: 0, y: 0, w: 64, h: 32 }, fill: null }),
      ],
      1,
    );
    const { rerender } = render(<OpsPanel />);
    const crop = screen.getByRole('group', { name: '範囲' });
    const w = within(crop).getByLabelText(t.rect.w);
    fireEvent.change(w, { target: { value: '150' } });
    fireEvent.blur(w);
    // 応答がまだなので、手元の値のまま
    expect(w).toHaveValue(150);

    act(() => useEditorStore.setState({ selected: 2 }));
    rerender(<OpsPanel />);
    const canvas = screen.getByRole('group', { name: '新しいキャンバス' });
    expect(within(canvas).getByLabelText(t.rect.w)).toHaveValue(64);
    vi.mocked(sendParam).mockClear();
    fireEvent.change(within(canvas).getByLabelText(t.rect.x), { target: { value: '5' } });
    expect(sendParam).toHaveBeenLastCalledWith(2, 'rect', {
      kind: 'nudge',
      value: { x: 5, y: 0, w: 64, h: 32 },
    });
  });

  it('拒否された値は欄に残さず、隣の欄を変えても送り直さない', () => {
    vi.mocked(sendParam).mockReturnValue(1);
    setDoc([node(1, 'image.crop', { rect: { x: 0, y: 0, w: 15, h: 80 } })], 1);
    render(<OpsPanel />);
    const group = screen.getByRole('group', { name: '範囲' });
    const w = within(group).getByLabelText(t.rect.w);
    fireEvent.change(w, { target: { value: '150' } });
    expect(sendParam).toHaveBeenLastCalledWith(1, 'rect', {
      kind: 'nudge',
      value: { x: 0, y: 0, w: 150, h: 80 },
    });
    // 拒否された（文書は w=15 のまま）：送った編集操作の結果が確定
    act(() => useEditorStore.setState({ acked: 1 }));
    fireEvent.blur(w);
    expect(w).toHaveValue(15);
    expect(sendParam).toHaveBeenLastCalledWith(1, 'rect', { kind: 'seal' });
    fireEvent.change(within(group).getByLabelText(t.rect.x), { target: { value: '5' } });
    expect(sendParam).toHaveBeenLastCalledWith(1, 'rect', {
      kind: 'nudge',
      value: { x: 5, y: 0, w: 15, h: 80 },
    });
  });

  it('色の引数：応答の前に続けて変えても前の変更を土台にし、見本を押して閉じたら seal', () => {
    vi.mocked(sendParam).mockReturnValue(1);
    setDoc(
      [node(7, 'image.canvas', { rect: { x: 0, y: 0, w: 64, h: 32 }, fill: [255, 0, 0, 255] })],
      7,
    );
    render(<OpsPanel />);
    const swatch = screen.getByRole('button', { name: t.paramColor('広げた部分の色', '#FF0000') });
    fireEvent.click(swatch);
    fireEvent.change(screen.getByRole('slider', { name: t.hue }), { target: { value: '240' } });
    expect(sendParam).toHaveBeenLastCalledWith(7, 'fill', {
      kind: 'nudge',
      value: [0, 0, 255, 255],
    });
    // 応答の前に不透明度を変えても、色相の変更が残る
    fireEvent.change(screen.getByRole('slider', { name: t.opacity }), { target: { value: '128' } });
    expect(sendParam).toHaveBeenLastCalledWith(7, 'fill', {
      kind: 'nudge',
      value: [0, 0, 255, 128],
    });
    fireEvent.click(
      screen.getByRole('button', { name: t.paramColor('広げた部分の色', '#0000FF80') }),
    );
    expect(sendParam).toHaveBeenLastCalledWith(7, 'fill', { kind: 'seal' });
    expect(screen.queryByRole('slider', { name: t.hue })).toBeNull();
  });

  it('長さの % は整数から刻む（下限 0.01 を刻みの起点にしない）', () => {
    setDoc(
      [
        node(5, 'image.resize', {
          width: { scale: { num: 100, den: 100 } },
          height: 'auto',
          filter: 'nearest',
        }),
      ],
      5,
    );
    render(<OpsPanel />);
    const input = screen.getByRole('spinbutton', { name: '幅' }) as HTMLInputElement;
    expect(input).toHaveValue(100);
    input.stepUp();
    expect(input.value).toBe('101');
    expect(input.validity.stepMismatch).toBe(false);
  });
});

describe('出力の形式', () => {
  it('形式を変えると「書き出すときの名前：hero.webp」', async () => {
    setDoc([], null, [
      {
        id: 0,
        from: { from: 'input', id: 0 },
        format: { type: 'to', format: 'webp' },
        expand: { type: 'one' },
      },
    ] as unknown as OutputSpec[]);
    render(<OpsPanel />);
    expect(await screen.findByText(t.exportName('hero.webp'))).toBeInTheDocument();
    const select = screen.getByRole('combobox', { name: t.output });
    expect(select).toHaveValue('webp');
    fireEvent.change(select, { target: { value: 'keep' } });
    expect(setOutputFormat).toHaveBeenCalledWith({ type: 'keep' });
  });

  it('元の形式に書けなければ（PSD）「元と同じ」を出さず、PNG で保存すると添える', async () => {
    setDoc([]);
    useEditorStore.setState({
      source: { kind: 'image', width: 64, height: 32, frames: null, format: 'psd', audio: null },
      item: { id: 7, title: 'hero', ext: 'psd', kind: 'image' } as ItemSummaryDto,
    });
    render(<OpsPanel />);
    const select = screen.getByRole('combobox', { name: t.output });
    expect(select).toHaveValue('png');
    expect(within(select).queryByText(t.outputKeep('PSD'))).toBeNull();
    expect(screen.getByText(t.outputUnwritable('PSD', 'PNG'))).toBeInTheDocument();
  });

  it('「元と同じ」は元のファイルの形式（Rust の originalFormat）で決める（元と違う形式で保存したあとの今の拡張子ではない）', () => {
    // JPEG の元を PNG で保存したあと
    setDoc([]);
    useEditorStore.setState({ originalFormat: 'jpeg' });
    const { unmount } = render(<OpsPanel />);
    const select = screen.getByRole('combobox', { name: t.output });
    expect(select).toHaveValue('keep');
    expect(within(select).getByText(t.outputKeep('JPEG'))).toBeInTheDocument();
    expect(within(select).queryByText(t.outputKeep('PNG'))).toBeNull();
    unmount();

    // HEIC の元を PNG で保存したあと：元の形式に書けないので「元と同じ」を出さず、PNG で保存すると添える
    useEditorStore.setState({ originalFormat: 'heic' });
    render(<OpsPanel />);
    const again = screen.getByRole('combobox', { name: t.output });
    expect(again).toHaveValue('png');
    expect(within(again).queryByText(t.outputKeep('PNG'))).toBeNull();
    expect(screen.getByText(t.outputUnwritable('HEIC', 'PNG'))).toBeInTheDocument();
  });
});

describe('出力の形式：この環境で書けない形式（edit_formats）', () => {
  /** 形式の表の行（Rust の `EditWritableFormatDto`）。 */
  function formatRow(
    format: string,
    available: boolean,
    missingTool: string | null = null,
  ): EditWritableFormatDto {
    return {
      format,
      ext: format,
      available,
      missingTool,
      lossless: false,
      loopPoints: false,
      markers: false,
      highBitDepth: false,
    };
  }

  /** ffmpeg のない組の音声（MP3 だけ書けない）。 */
  const NO_FFMPEG = ['wav', 'aiff', 'flac', 'ogg', 'm4a', 'aac', 'opus']
    .map((f) => formatRow(f, f !== 'aac' && f !== 'opus'))
    .concat(formatRow('mp3', false, 'ffmpeg'));

  const outputTo = (format: string) =>
    [
      {
        id: 0,
        from: { from: 'input', id: 0 },
        format: { type: 'to', format },
        expand: { type: 'one' },
      },
    ] as unknown as OutputSpec[];

  /** MP3 のアイテム（元も MP3）を開いている。 */
  function setMp3(writableFormats: EditWritableFormatDto[] | null, outputs = OUTPUT_KEEP) {
    setDoc([], null, outputs);
    useEditorStore.setState({
      kind: 'audio',
      item: { id: 7, title: 'loop', ext: 'mp3', kind: 'audio' } as ItemSummaryDto,
      source: { kind: 'audio', width: 0, height: 0, frames: null, format: null, audio: null },
      originalFormat: 'mp3',
      writableFormats,
    });
  }

  it('MP3 を書けなければ、行の MP3 と「元と同じ（MP3）」は押せず（ffmpeg が要ります）、今の形式が MP3 なので一言を出す', () => {
    setMp3(NO_FFMPEG);
    render(<OpsPanel />);
    const select = screen.getByRole('combobox', { name: t.output });
    expect(select).toHaveValue('keep');
    expect(
      within(select).getByRole('option', { name: t.outputOptionUnavailable('MP3', t.needsFfmpeg) }),
    ).toBeDisabled();
    expect(
      within(select).getByRole('option', { name: t.outputKeepUnavailable('MP3', t.needsFfmpeg) }),
    ).toBeDisabled();
    for (const name of ['WAV', 'AIFF', 'FLAC', 'Ogg Vorbis', 'M4A']) {
      expect(within(select).getByRole('option', { name })).toBeEnabled();
    }
    // 形式を選ぶシートの本文と同じ文
    expect(screen.getByText(t.formatUnavailableBody('MP3'))).toBeInTheDocument();
  });

  it('今の形式が書ければ一言は出さない（書けない MP3 は押せないまま）', () => {
    setMp3(NO_FFMPEG, outputTo('wav'));
    render(<OpsPanel />);
    const select = screen.getByRole('combobox', { name: t.output });
    expect(select).toHaveValue('wav');
    expect(
      within(select).getByRole('option', { name: t.outputOptionUnavailable('MP3', t.needsFfmpeg) }),
    ).toBeDisabled();
    expect(screen.queryByText(t.formatUnavailableBody('MP3'))).toBeNull();
  });

  it('ツールはあるが今の出力の形を書けない（96 kHz の MP3 など）なら、「この環境では書けません」と形の一言', () => {
    setMp3(NO_FFMPEG.map((r) => (r.format === 'mp3' ? { ...r, missingTool: null } : r)));
    render(<OpsPanel />);
    const select = screen.getByRole('combobox', { name: t.output });
    expect(
      within(select).getByRole('option', {
        name: t.outputOptionUnavailable('MP3', t.formatNotWritable),
      }),
    ).toBeDisabled();
    expect(screen.getByText(t.formatUnavailableBodyShape('MP3'))).toBeInTheDocument();
  });

  it('読めなければ（null）今どおり形式の表だけ（どれも押せ、一言はない）', () => {
    setMp3(null);
    render(<OpsPanel />);
    const select = screen.getByRole('combobox', { name: t.output });
    expect(within(select).getByRole('option', { name: 'MP3' })).toBeEnabled();
    expect(within(select).getByRole('option', { name: t.outputKeep('MP3') })).toBeEnabled();
    expect(screen.queryByText(t.formatUnavailableBody('MP3'))).toBeNull();
  });

  it('画像も同じ：書けない WebP は「この環境では書けません」、今の形式なら一言', () => {
    setDoc([], null, outputTo('webp'));
    useEditorStore.setState({
      writableFormats: ['png', 'jpeg', 'gif', 'heic']
        .map((f) => formatRow(f, f !== 'heic'))
        .concat(formatRow('webp', false)),
    });
    render(<OpsPanel />);
    const select = screen.getByRole('combobox', { name: t.output });
    expect(
      within(select).getByRole('option', {
        name: t.outputOptionUnavailable('WebP', t.formatNotWritable),
      }),
    ).toBeDisabled();
    expect(within(select).getByRole('option', { name: 'PNG' })).toBeEnabled();
    expect(screen.getByText(t.formatUnavailableBodyOther('WebP'))).toBeInTheDocument();
  });
});

describe('案 A アコーディオン・リセット・ドラッグ並べ替え・フォーカス保持（M19 段 7）', () => {
  it('［すべて畳む］で展開中の操作を閉じ、［リセット］は既定値から変化した操作だけに出て 1 操作で戻す', () => {
    setDoc(
      [
        node(1, 'adjust.exposure', { ev: 1.5 }),
        node(2, 'adjust.exposure', { ev: 0 }),
        node(3, 'image.crop', { rect: { x: 1, y: 1, w: 10, h: 10 } }),
      ],
      1,
    );
    const { rerender } = render(<OpsPanel />);
    // 既定値から変化しているので［リセット］が出る
    fireEvent.click(screen.getByRole('button', { name: t.resetOpLabel('露出') }));
    expect(resetNodeParams).toHaveBeenCalledWith(1);

    // 既定値のままの操作には［リセット］を出さない
    useEditorStore.setState({ selected: 2 });
    rerender(<OpsPanel />);
    expect(screen.queryByRole('button', { name: t.resetOpLabel('露出') })).toBeNull();

    // 切り抜きには［リセット］を出さない
    useEditorStore.setState({ selected: 3 });
    rerender(<OpsPanel />);
    expect(screen.queryByRole('button', { name: t.resetOpLabel('切り抜き') })).toBeNull();

    // ［すべて畳む］で selectNode(null)
    fireEvent.click(screen.getByRole('button', { name: t.collapseAll }));
    expect(selectNode).toHaveBeenCalledWith(null);
  });

  it('ポインタドラッグ並べ替えはドロップ時に moveNodeTo を 1 回だけ送り、Escape で中止できる（M7）', () => {
    setDoc(
      [
        node(1, 'adjust.exposure', { ev: 0 }),
        node(2, 'adjust.invert', {}),
        node(3, 'image.flip', { axis: 'horizontal' }),
      ],
      1,
    );
    const { container } = render(<OpsPanel />);
    const items = Array.from(container.querySelectorAll<HTMLElement>('[data-op-item]'));
    // 各項目の画面位置をモック（高さ 36px ずつ）
    items.forEach((el, idx) => {
      vi.spyOn(el, 'getBoundingClientRect').mockReturnValue({
        top: idx * 36,
        bottom: (idx + 1) * 36,
        left: 0,
        right: 300,
        width: 300,
        height: 36,
        x: 0,
        y: idx * 36,
        toJSON: () => ({}),
      });
    });

    const row1Btn = screen.getByRole('button', { name: t.selectOp('露出') });
    const bodyBeforeDrag = container.querySelector('[data-op-body]');
    expect(bodyBeforeDrag).not.toBeNull();
    expect(bodyBeforeDrag).not.toHaveAttribute('hidden');
    fireEvent.pointerDown(row1Btn, { button: 0, pointerId: 1, clientY: 10 });
    // ドラッグ開始（4px 以上移動）→ 展開ボディはアンマウントせず hidden で隠れ（M6）、moveNodeTo はまだ呼ばれない
    fireEvent.pointerMove(window, { pointerId: 1, clientY: 120 });
    expect(container.querySelector('[data-op-body]')).toBe(bodyBeforeDrag);
    expect(bodyBeforeDrag).toHaveAttribute('hidden');
    expect(moveNodeTo).not.toHaveBeenCalled();

    // ドロップで 1 回だけ moveNodeTo(1, 2) を送り、ボディが再表示される
    fireEvent.pointerUp(window, { pointerId: 1, clientY: 120 });
    expect(moveNodeTo).toHaveBeenCalledTimes(1);
    expect(moveNodeTo).toHaveBeenCalledWith(1, 2);
    expect(bodyBeforeDrag).not.toHaveAttribute('hidden');

    // Escape 中止では moveNodeTo を送らず、後続クリックによる開閉も抑止する（M6）
    vi.mocked(moveNodeTo).mockClear();
    vi.mocked(selectNode).mockClear();
    fireEvent.pointerDown(row1Btn, { button: 0, pointerId: 2, clientY: 10 });
    fireEvent.pointerMove(window, { pointerId: 2, clientY: 90 });
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.pointerUp(window, { pointerId: 2, clientY: 90 });
    fireEvent.click(row1Btn);
    expect(moveNodeTo).not.toHaveBeenCalled();
    expect(selectNode).not.toHaveBeenCalled();

    // window.blur でもドラッグを安全に解除し、ボディが戻る（M6）
    fireEvent.pointerDown(row1Btn, { button: 0, pointerId: 3, clientY: 10 });
    fireEvent.pointerMove(window, { pointerId: 3, clientY: 90 });
    expect(bodyBeforeDrag).toHaveAttribute('hidden');
    fireEvent.blur(window);
    expect(bodyBeforeDrag).not.toHaveAttribute('hidden');
    fireEvent.pointerUp(window, { pointerId: 3, clientY: 90 });
    expect(moveNodeTo).not.toHaveBeenCalled();
  });

  it('useEditorKeys 同時マウント時の操作行ドラッグ中：\\ 比較は無視され、Escape でエディタを閉じずドラッグだけ中止する（R2-M1）', () => {
    setDoc(
      [
        node(1, 'adjust.exposure', { ev: 0 }),
        node(2, 'adjust.invert', {}),
        node(3, 'image.flip', { axis: 'horizontal' }),
      ],
      1,
    );
    vi.mocked(requestCloseEditor).mockClear();
    vi.mocked(moveNodeTo).mockClear();
    vi.mocked(selectNode).mockClear();

    const { container } = render(<OpsPanelWithKeys />);
    const row1Btn = screen.getByRole('button', { name: t.selectOp('露出') });
    const body = container.querySelector('[data-op-body]')!;
    expect(body).not.toHaveAttribute('hidden');

    fireEvent.pointerDown(row1Btn, { button: 0, pointerId: 10, clientY: 10 });
    fireEvent.pointerMove(window, { pointerId: 10, clientY: 90 });
    expect(isParamDragging()).toBe(true);
    expect(body).toHaveAttribute('hidden');

    // ドラッグ中の \ キーは比較ホールドとして割り込まない
    const cmpEv = new KeyboardEvent('keydown', { key: '\\', cancelable: true, bubbles: true });
    act(() => {
      window.dispatchEvent(cmpEv);
    });
    expect(cmpEv.defaultPrevented).toBe(false);

    // ドラッグ中の Escape は editorKeys 経由の cancelParamDrag() でドラッグだけを中止し、エディタは閉じない
    const escEv = new KeyboardEvent('keydown', { key: 'Escape', cancelable: true, bubbles: true });
    act(() => {
      window.dispatchEvent(escEv);
    });
    expect(escEv.defaultPrevented).toBe(true);
    expect(requestCloseEditor).not.toHaveBeenCalled();
    expect(useEditorStore.getState().phase).toBe('open');
    expect(isParamDragging()).toBe(false);
    expect(body).not.toHaveAttribute('hidden');

    // Escape 後のポインタ離し・クリックで並べ替えや開閉が走らない
    fireEvent.pointerUp(window, { pointerId: 10, clientY: 90 });
    fireEvent.click(row1Btn);
    expect(moveNodeTo).not.toHaveBeenCalled();
    expect(selectNode).not.toHaveBeenCalled();
  });

  it('展開ボディ内の入力操作中にフォーカスを操作行へ奪わない（selectedBy === key のときのみ移動。M7）', () => {
    setDoc([node(1, 'adjust.exposure', { ev: 0 }), node(2, 'adjust.threshold', { level: 128 })], 1);
    const { rerender } = render(<OpsPanel />);
    const input = screen.getByRole('spinbutton', { name: '露出' });
    input.focus();
    expect(document.activeElement).toBe(input);

    // pointer / created 扱いで再描画されてもフォーカスを奪わない
    act(() => useEditorStore.setState({ selected: 1, selectedBy: 'pointer' }));
    rerender(<OpsPanel />);
    expect(document.activeElement).toBe(input);

    // 操作行にフォーカスがある状態でキー（↑↓）移動時（selectedBy === 'key'）だけは対象の操作行へフォーカスを移す
    screen.getByRole('button', { name: t.selectOp('露出') }).focus();
    act(() => useEditorStore.setState({ selected: 2, selectedBy: 'key' }));
    rerender(<OpsPanel />);
    expect(document.activeElement).toBe(screen.getByRole('button', { name: t.selectOp('2 値化') }));
  });
});
