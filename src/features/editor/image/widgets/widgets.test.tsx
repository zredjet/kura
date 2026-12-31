import { act, createEvent, fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../../i18n/ja';
import { detectHorizonEdit, type EditNodeDto } from '../../../../ipc/edit';
import { useNoticeStore } from '../../../../stores/noticeStore';
import { useEditorKeys } from '../../editorKeys';
import {
  autoAdjustNode,
  editorUndo,
  removeSelected,
  sendParam,
  useEditorStore,
} from '../../editorStore';
import { cancelParamDrag } from '../../paramSend';
import {
  HISTOGRAM_OPEN_KEY,
  setHistogramOpen,
  toggleWhiteBalancePick,
  useImageStore,
} from '../imageStore';
import { ChannelMixerEditor } from './ChannelMixerEditor';
import { ColorBalanceEditor } from './ColorBalanceEditor';
import { CurvesEditor } from './CurvesEditor';
import { HistogramBox } from './HistogramBox';
import { LevelsEditor } from './LevelsEditor';
import { RotateEditor } from './RotateEditor';
import { WhiteBalanceEditor } from './WhiteBalanceEditor';
import { readCssColor } from './widgetUtils';

vi.mock('../../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../../ipc/edit')>()),
  detectHorizonEdit: vi.fn(),
  histogramEdit: vi.fn(async () => null),
  compareViewEdit: vi.fn(async () => ({ type: 'failed', problem: { code: 'e', message: 'e' } })),
}));

vi.mock('../../editorStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../editorStore')>();
  return {
    ...actual,
    autoAdjustNode: vi.fn(() => true),
    editorUndo: vi.fn(),
    removeSelected: vi.fn(() => true),
    sendParam: vi.fn(() => 1),
  };
});

vi.mock('../imageStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../imageStore')>();
  return {
    ...actual,
    requestNodeHistogram: vi.fn(async () => undefined),
    toggleWhiteBalancePick: vi.fn(),
  };
});

function makeNode(id: number, op: string, params: Record<string, unknown> = {}): EditNodeDto {
  return { id, op, v: 1, enabled: true, params, log: null } as EditNodeDto;
}

function openImageState(nodes: EditNodeDto[], selected: number | null = nodes[0]?.id ?? null) {
  useEditorStore.setState({
    phase: 'open',
    kind: 'image',
    session: 'sess-1',
    source: { kind: 'image', width: 200, height: 100, frames: null, format: 'rgba8', audio: null },
    doc: {
      order: nodes.map((n) => n.id),
      nodes: Object.fromEntries(nodes.map((n) => [n.id, n])),
      outputs: [],
    },
    selected,
    acked: 0,
  });
  useImageStore.setState({
    view: {
      rev: 1,
      level: 0,
      fullWidth: 200,
      fullHeight: 100,
      frames: [{ index: 0, x: 0, y: 0, w: 200, h: 100, durationMs: null }],
      format: 'rgba8',
      colorSpace: 'srgb',
      unmanagedColorProfile: null,
      fallback: null,
      nodes: nodes.map((n) => ({
        id: n.id,
        inFormat: 'rgba8',
        outFormat: 'rgba8',
        mappableFromOutput: true,
      })),
    },
    frame: 0,
    histogramOpen: true,
    histogram: null,
    nodeHistogram: null,
    whiteBalancePick: null,
    rotateGuide: false,
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
});

afterEach(() => {
  cancelParamDrag();
  useEditorStore.setState({ phase: 'closed', session: null, selected: null });
  useImageStore.setState({
    view: null,
    histogram: null,
    nodeHistogram: null,
    whiteBalancePick: null,
    rotateGuide: false,
    histogramOpen: true,
  });
});

describe('HistogramBox', () => {
  it('展開・折りたたみを切り替え localStorage に保存し、黒つぶれ・白飛び % を表示する', () => {
    const r = Array.from({ length: 256 }, () => 0);
    const g = Array.from({ length: 256 }, () => 0);
    const b = Array.from({ length: 256 }, () => 0);
    const y = Array.from({ length: 256 }, () => 0);
    r[0] = 5;
    r[255] = 10;
    y[0] = 5;
    y[128] = 85;
    y[255] = 10;
    openImageState([]);
    useImageStore.setState({
      histogramOpen: true,
      histogram: { rev: 1, frame: 0, node: null, r, g, b, y, count: 100 },
    });

    render(<HistogramBox />);
    expect(screen.getByTitle(ja.editor.histogram.shadowClip('5.0%'))).toHaveTextContent('5.0%');
    expect(screen.getByTitle(ja.editor.histogram.highlightClip('10.0%'))).toHaveTextContent(
      '10.0%',
    );
    expect(screen.getByRole('button', { name: ja.editor.histogram.rgb })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    fireEvent.click(screen.getByRole('button', { name: ja.editor.histogram.luma }));
    expect(screen.getByRole('button', { name: ja.editor.histogram.luma })).toHaveAttribute(
      'aria-pressed',
      'true',
    );

    // 折りたたむと localStorage へ保持され、グラフ本体が非表示になる
    const toggle = screen.getByRole('button', { name: ja.editor.histogram.toggleLabel });
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    fireEvent.click(toggle);
    expect(localStorage.getItem(HISTOGRAM_OPEN_KEY)).toBe('false');
    expect(useImageStore.getState().histogramOpen).toBe(false);
    expect(screen.queryByRole('img', { name: ja.editor.histogram.canvasLabel })).toBeNull();

    // 展開に戻せる
    act(() => setHistogramOpen(true));
    expect(localStorage.getItem(HISTOGRAM_OPEN_KEY)).toBe('true');
  });

  it('readCssColor は probe span 経由で color-mix(var(...)) のブラウザ解決済み rgb/rgba を返し生文字列を渡さない（C1）', () => {
    const wrap = document.createElement('div');
    const canvas = document.createElement('canvas');
    wrap.appendChild(canvas);
    document.body.appendChild(wrap);
    const orig = window.getComputedStyle;
    const spy = vi.spyOn(window, 'getComputedStyle').mockImplementation((el: Element) => {
      if (el.tagName === 'SPAN' && (el as HTMLElement).style.color === 'var(--hist-y)') {
        return {
          color: 'rgba(194, 194, 202, 0.78)',
          getPropertyValue: () => '',
        } as unknown as CSSStyleDeclaration;
      }
      if (el === canvas) {
        return {
          color: '',
          getPropertyValue: (prop: string) =>
            prop === '--hist-y' ? 'color-mix(in srgb, var(--text-secondary) 78%, transparent)' : '',
        } as unknown as CSSStyleDeclaration;
      }
      return orig(el);
    });
    try {
      expect(readCssColor(canvas, '--hist-y')).toBe('rgba(194, 194, 202, 0.78)');
      expect(readCssColor(canvas, '--hist-unknown')).toBe('');
      expect(wrap.querySelector('span')).toBeNull();
    } finally {
      spy.mockRestore();
      wrap.remove();
    }
  });
});

describe('CurvesEditor（adjust.curves）', () => {
  it('点ボタンは data-key-owner を持ち、入力/出力 0–255 編集時に他点の f64 値を保持する（M6）', () => {
    const pts = [
      [0.012345, 0.023456],
      [0.456789, 0.56789],
      [0.987654, 0.976543],
    ];
    const n = makeNode(1, 'adjust.curves', { master: pts });
    openImageState([n], 1);
    render(<CurvesEditor node={n} />);

    // 3 点のボタンがすべて data-key-owner="true" を持つ（C8）
    const p2 = screen.getByRole('button', {
      name: ja.editor.curves.pointLabel(2, Math.round(0.456789 * 255), Math.round(0.56789 * 255)),
    });
    expect(p2).toHaveAttribute('data-key-owner', 'true');
    fireEvent.focus(p2);

    // 出力欄だけ 200 に変更 → 点 2 の x と点 1・3 の f64 座標が再量子化されない（M6）
    const outInput = screen.getByLabelText(ja.editor.curves.output);
    fireEvent.change(outInput, { target: { value: '200' } });
    expect(sendParam).toHaveBeenCalledWith(1, 'master', {
      kind: 'nudge',
      value: [
        [0.012345, 0.023456],
        [0.456789, 200 / 255],
        [0.987654, 0.976543],
      ],
    });

    // Backspace で選択点を削除（最低 2 点まで）
    vi.mocked(sendParam).mockClear();
    fireEvent.keyDown(p2, { key: 'Backspace' });
    expect(sendParam).toHaveBeenCalledWith(1, 'master', {
      kind: 'set',
      value: [
        [0.012345, 0.023456],
        [0.987654, 0.976543],
      ],
    });
  });

  it('ステージクリックで新規点追加直後に Backspace を押しても操作ノードを削除せず点だけ消す（M5）', () => {
    const n = makeNode(1, 'adjust.curves', {
      master: [
        [0, 0],
        [1, 1],
      ],
    });
    openImageState([n], 1);
    function Harness() {
      useEditorKeys(true);
      return <CurvesEditor node={n} />;
    }
    const { container } = render(<Harness />);
    const stage = screen.getByRole('group', { name: ja.editor.curves.stageLabel });
    const canvas = container.querySelector<HTMLCanvasElement>('canvas')!;
    vi.spyOn(stage, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      width: 200,
      height: 200,
      right: 200,
      bottom: 200,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });

    const stageDown = createEvent.pointerDown(canvas, {
      button: 0,
      pointerId: 1,
      clientX: 100,
      clientY: 100,
      cancelable: true,
    });
    fireEvent(canvas, stageDown);
    expect(stageDown.defaultPrevented).toBe(true);
    fireEvent.pointerUp(window, { pointerId: 1 });
    expect(document.activeElement).toHaveAttribute('data-key-owner', 'true');
    expect(document.activeElement?.tagName).toBe('BUTTON');

    // 既存 .curveDot の pointerDown も preventDefault され、WebKit 互換 mousedown でフォーカスが剥がれない（R2-M2）
    const activeDot = document.activeElement as HTMLButtonElement;
    const dotDown = createEvent.pointerDown(activeDot, {
      button: 0,
      pointerId: 2,
      cancelable: true,
    });
    fireEvent(activeDot, dotDown);
    expect(dotDown.defaultPrevented).toBe(true);
    fireEvent.pointerUp(window, { pointerId: 2 });

    vi.mocked(sendParam).mockClear();
    vi.mocked(removeSelected).mockClear();
    fireEvent.keyDown(document.activeElement!, { key: 'Backspace' });
    expect(removeSelected).not.toHaveBeenCalled();
    expect(sendParam).toHaveBeenCalledWith(1, 'master', {
      kind: 'set',
      value: [
        [0, 0],
        [1, 1],
      ],
    });
  });

  it('チャンネルタブ切替時に前チャンネルの未確定 pending 値を持ち越さない（M2）', () => {
    const n = makeNode(1, 'adjust.curves', {
      master: [
        [0, 0],
        [0.5, 0.5],
        [1, 1],
      ],
      red: [
        [0, 0],
        [1, 1],
      ],
    });
    openImageState([n], 1);
    render(<CurvesEditor node={n} />);

    const p2 = screen.getByRole('button', {
      name: ja.editor.curves.pointLabel(2, Math.round(0.5 * 255), Math.round(0.5 * 255)),
    });
    fireEvent.focus(p2);
    fireEvent.change(screen.getByLabelText(ja.editor.curves.output), { target: { value: '200' } });
    expect(screen.getByLabelText(ja.editor.curves.output)).toHaveValue(200);

    fireEvent.click(screen.getByRole('button', { name: ja.editor.curves.channels.red }));
    expect(screen.getByLabelText(ja.editor.curves.input)).toHaveValue(0);
    expect(screen.getByLabelText(ja.editor.curves.output)).toHaveValue(0);
  });
});

describe('LevelsEditor（adjust.levels）', () => {
  it('u = 0.5^gamma の位置計算・出力反転許容・M6 非再量子化・自動ボタンを備える', () => {
    const n = makeNode(2, 'adjust.levels', {
      master: { inBlack: 0.123456, inWhite: 0.876543, gamma: 2.0, outBlack: 0, outWhite: 1 },
    });
    openImageState([n], 2);
    render(<LevelsEditor node={n} />);

    // ガンマつまみの位置 u = 0.5^2.0 = 0.25 → inBlack + 0.25 * (inWhite - inBlack)
    const gammaSlider = screen.getByRole('slider', { name: ja.editor.levelsWidget.gamma });
    expect(gammaSlider).toHaveAttribute('data-key-owner', 'true');
    const expectedPct = (0.123456 + 0.25 * (0.876543 - 0.123456)) * 100;
    expect(gammaSlider.style.left).toBe(`${expectedPct}%`);

    // 出力の黒を 255・出力の白を 0 へ反転可能、かつ触っていない inBlack/inWhite/gamma の f64 値を保持（M6）
    const outBlackInput = screen.getByRole('spinbutton', {
      name: ja.editor.levelsWidget.outBlack,
    });
    fireEvent.change(outBlackInput, { target: { value: '255' } });
    expect(sendParam).toHaveBeenLastCalledWith(2, 'master', {
      kind: 'nudge',
      value: {
        inBlack: 0.123456,
        inWhite: 0.876543,
        gamma: 2.0,
        outBlack: 1,
        outWhite: 1,
      },
    });

    const outWhiteInput = screen.getByRole('spinbutton', {
      name: ja.editor.levelsWidget.outWhite,
    });
    fireEvent.change(outWhiteInput, { target: { value: '0' } });
    expect(sendParam).toHaveBeenLastCalledWith(2, 'master', {
      kind: 'nudge',
      value: {
        inBlack: 0.123456,
        inWhite: 0.876543,
        gamma: 2.0,
        outBlack: 1,
        outWhite: 0,
      },
    });

    // ［自動］ボタンで autoAdjustNode を呼ぶ
    fireEvent.click(screen.getByRole('button', { name: ja.editor.autoAdjustLabel('レベル補正') }));
    expect(autoAdjustNode).toHaveBeenCalledWith(2);
  });

  it('チャンネルタブ切替時に前チャンネルの未確定 pending 値を持ち越さない（M2）', () => {
    const n = makeNode(2, 'adjust.levels', {
      master: { inBlack: 0, inWhite: 1, gamma: 1, outBlack: 0, outWhite: 1 },
      red: { inBlack: 0, inWhite: 1, gamma: 1, outBlack: 0, outWhite: 1 },
    });
    openImageState([n], 2);
    render(<LevelsEditor node={n} />);

    const inBlackInput = screen.getByRole('spinbutton', { name: ja.editor.levelsWidget.inBlack });
    fireEvent.change(inBlackInput, { target: { value: '50' } });
    expect(inBlackInput).toHaveValue(50);

    fireEvent.click(screen.getByRole('button', { name: ja.editor.levelsWidget.channels.red }));
    expect(screen.getByRole('spinbutton', { name: ja.editor.levelsWidget.inBlack })).toHaveValue(0);
  });
});

describe('ColorBalanceEditor（adjust.color_balance）', () => {
  it('3 階調タブを切り替えて階調ごとのスライダーと「輝度を保つ」を編集できる', () => {
    const n = makeNode(3, 'adjust.color_balance', {
      shadowsCyanRed: 15,
      midtonesCyanRed: 0,
      preserveLuminosity: true,
    });
    openImageState([n], 3);
    render(<ColorBalanceEditor node={n} />);

    // 既定は中間調。シャドウへ切り替えてスライダーを操作
    fireEvent.click(screen.getByRole('button', { name: ja.editor.colorBalance.bands.shadows }));
    const cr = screen.getByRole('slider', { name: ja.editor.colorBalance.cyanRed });
    expect(cr).toHaveValue('15');
    fireEvent.pointerDown(cr);
    fireEvent.change(cr, { target: { value: '-25' } });
    expect(sendParam).toHaveBeenCalledWith(3, 'shadowsCyanRed', { kind: 'drag', value: -25 });
    fireEvent.pointerUp(cr);

    // 輝度を保つスイッチ
    fireEvent.click(
      screen.getByRole('switch', { name: ja.editor.colorBalance.preserveLuminosity }),
    );
    expect(sendParam).toHaveBeenCalledWith(3, 'preserveLuminosity', { kind: 'set', value: false });
  });
});

describe('ChannelMixerEditor（adjust.channel_mixer）', () => {
  it('カラー時は出力チャンネル切替と合計 % 警告、モノクロ時は gray 行へ切り替える', () => {
    const n = makeNode(4, 'adjust.channel_mixer', {
      mode: 'color',
      red: { r: 120, g: 0, b: 0, constant: 0 },
    });
    openImageState([n], 4);
    const { rerender } = render(<ChannelMixerEditor node={n} />);

    expect(screen.getByText(`120.0%（${ja.editor.channelMixer.totalWarn}）`)).toBeInTheDocument();
    expect(
      screen.getByRole('group', { name: ja.editor.channelMixer.outputChannel }),
    ).toBeInTheDocument();

    // モノクロ切替
    fireEvent.click(screen.getByRole('switch', { name: ja.editor.channelMixer.monochrome }));
    expect(sendParam).toHaveBeenCalledWith(4, 'mode', { kind: 'set', value: 'monochrome' });

    const mono = makeNode(4, 'adjust.channel_mixer', {
      mode: 'monochrome',
      gray: { r: 21.26, g: 71.52, b: 7.22, constant: 0 },
    });
    rerender(<ChannelMixerEditor node={mono} />);
    expect(screen.queryByRole('group', { name: ja.editor.channelMixer.outputChannel })).toBeNull();
    expect(screen.getByText('100.0%')).toBeInTheDocument();
  });

  it('ドラッグ中に合計 % がリアルタイム更新され、連続編集でも先の変更が巻き戻らない（M3）', () => {
    const n = makeNode(4, 'adjust.channel_mixer', {
      mode: 'color',
      red: { r: 100, g: 0, b: 0, constant: 0 },
    });
    openImageState([n], 4);
    render(<ChannelMixerEditor node={n} />);

    const rSlider = screen.getByRole('slider', { name: ja.editor.mixer.r });
    fireEvent.pointerDown(rSlider);
    fireEvent.change(rSlider, { target: { value: '60' } });
    expect(screen.getByText(`60.0%（${ja.editor.channelMixer.totalWarn}）`)).toBeInTheDocument();
    fireEvent.pointerUp(rSlider);

    const gInput = screen.getByRole('spinbutton', { name: ja.editor.mixer.g });
    fireEvent.change(gInput, { target: { value: '40' } });
    expect(sendParam).toHaveBeenLastCalledWith(4, 'red', {
      kind: 'nudge',
      value: { r: 60, g: 40, b: 0, constant: 0 },
    });
    expect(screen.getByText('100.0%')).toBeInTheDocument();
  });
});

describe('WhiteBalanceEditor（adjust.white_balance）', () => {
  it('グレー点スポイト・自動ボタン・0.1 刻みスライダーを提供する', () => {
    const n = makeNode(5, 'adjust.white_balance', { temperature: 12.3, tint: -4.7 });
    openImageState([n], 5);
    render(<WhiteBalanceEditor node={n} />);

    fireEvent.click(screen.getByRole('button', { name: ja.editor.whiteBalance.eyedropper }));
    expect(toggleWhiteBalancePick).toHaveBeenCalledWith(5);

    fireEvent.click(
      screen.getByRole('button', { name: ja.editor.autoAdjustLabel('ホワイトバランス') }),
    );
    expect(autoAdjustNode).toHaveBeenCalledWith(5);

    const tempSlider = screen.getByRole('slider', { name: '色温度' });
    expect(tempSlider).toHaveAttribute('step', '0.1');
    expect(tempSlider).toHaveValue('12.3');
  });
});

describe('RotateEditor（image.rotate）', () => {
  it('［水平を提案］の検出・適用・既水平・未検出と、角度ドラッグ中の水平ガイド表示を行う', async () => {
    const n = makeNode(6, 'image.rotate', { angle: 0, canvas: 'crop', filter: 'bilinear' });
    openImageState([n], 6);

    // 1. 検出成功（2.35° → 1 操作適用＋元に戻すボタン表示）
    vi.mocked(detectHorizonEdit).mockResolvedValueOnce({ angle: 2.35, confidence: 0.9 });
    const { rerender } = render(<RotateEditor node={n} />);
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: ja.editor.rotate.detectHorizon }));
    });
    expect(detectHorizonEdit).toHaveBeenCalledWith('sess-1', 6, 0);
    expect(sendParam).toHaveBeenCalledWith(6, 'angle', { kind: 'set', value: 2.35 });
    expect(screen.getByRole('status')).toHaveTextContent(ja.editor.rotate.horizonApplied('+2.4'));
    fireEvent.click(screen.getByRole('button', { name: ja.editor.undo }));
    expect(editorUndo).toHaveBeenCalledOnce();

    // 2. すでに水平（|差| < 0.05°）は sendParam を送らず案内のみ
    vi.mocked(sendParam).mockClear();
    vi.mocked(detectHorizonEdit).mockResolvedValueOnce({ angle: 0.02, confidence: 0.8 });
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: ja.editor.rotate.detectHorizon }));
    });
    expect(sendParam).not.toHaveBeenCalled();
    expect(screen.getByRole('status')).toHaveTextContent(ja.editor.rotate.horizonAlreadyLevel);

    // 3. 未検出（null）は静かに案内
    vi.mocked(detectHorizonEdit).mockResolvedValueOnce(null);
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: ja.editor.rotate.detectHorizon }));
    });
    expect(screen.getByRole('status')).toHaveTextContent(ja.editor.rotate.horizonNotFound);

    // 4. 角度ドラッグ開始で rotateGuide が true になり、離すと false になる
    const angleSlider = screen.getByRole('slider', { name: '角度' });
    fireEvent.pointerDown(angleSlider);
    expect(useImageStore.getState().rotateGuide).toBe(true);
    fireEvent.pointerUp(angleSlider);
    expect(useImageStore.getState().rotateGuide).toBe(false);

    // 5. キャンバス・補間の切替
    const canvasGroup = screen.getByRole('group', { name: 'キャンバス' });
    fireEvent.click(within(canvasGroup).getByRole('button', { name: '広げる' }));
    expect(sendParam).toHaveBeenCalledWith(6, 'canvas', { kind: 'set', value: 'expand' });
    rerender(<RotateEditor node={n} />);
  });

  it('［水平を提案］後に別の編集で status.head が進んだら Undo 導線を消し、古い通知コールバックも editorUndo を呼ばない（M1）', async () => {
    const n = makeNode(6, 'image.rotate', { angle: 0, canvas: 'crop', filter: 'bilinear' });
    openImageState([n], 6);
    useEditorStore.setState({
      status: {
        rev: 1,
        head: 10,
        provisional: false,
        canUndo: true,
        canRedo: false,
        dirty: false,
        saving: 0,
        needsReopen: false,
      },
    });
    vi.mocked(sendParam).mockReturnValueOnce(7);
    vi.mocked(detectHorizonEdit).mockResolvedValueOnce({ angle: 3.0, confidence: 0.9 });

    const { rerender } = render(<RotateEditor node={n} />);
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: ja.editor.rotate.detectHorizon }));
    });
    const toastAction = useNoticeStore.getState().action;
    expect(toastAction).not.toBeNull();
    expect(screen.getByRole('button', { name: ja.editor.undo })).toBeInTheDocument();

    const appliedNode = makeNode(6, 'image.rotate', {
      angle: 3.0,
      canvas: 'crop',
      filter: 'bilinear',
    });
    act(() => {
      useEditorStore.setState({
        acked: 7,
        doc: { order: [6], nodes: { 6: appliedNode }, outputs: [] },
        status: {
          rev: 2,
          head: 11,
          provisional: false,
          canUndo: true,
          canRedo: false,
          dirty: true,
          saving: 0,
          needsReopen: false,
        },
      });
    });
    rerender(<RotateEditor node={appliedNode} />);
    expect(screen.getByRole('button', { name: ja.editor.undo })).toBeInTheDocument();

    act(() => {
      useEditorStore.setState({
        status: {
          rev: 3,
          head: 12,
          provisional: false,
          canUndo: true,
          canRedo: false,
          dirty: true,
          saving: 0,
          needsReopen: false,
        },
      });
    });
    rerender(<RotateEditor node={appliedNode} />);
    expect(screen.queryByRole('button', { name: ja.editor.undo })).toBeNull();
    vi.mocked(editorUndo).mockClear();
    toastAction?.run();
    expect(editorUndo).not.toHaveBeenCalled();
  });
});
