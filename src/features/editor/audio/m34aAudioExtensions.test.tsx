import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import { pickAudioReferenceFile } from '../../../ipc/dialogs';
import {
  cancelEqMatch,
  computeEqMatch,
  type EditEqMatchResultDto,
  type EditNodeDto,
} from '../../../ipc/edit';
import { getItems, type ItemSummaryDto, queryIds } from '../../../ipc/items';
import { useNoticeStore } from '../../../stores/noticeStore';
import './audioKind';
import { handleEditorKey } from '../editorKeys';
import { sendParam, useEditorStore } from '../editorStore';
import { AudioCapsule } from './AudioCapsule';
import * as audioStore from './audioStore';
import { BandEditRegionsField } from './BandEditRegionsField';
import { MAX_BAND_REGIONS } from './bandEditMath';
import { EqBandsField } from './EqBandsField';
import { EqMatchDialog } from './EqMatchDialog';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  computeEqMatch: vi.fn(),
  cancelEqMatch: vi.fn(async () => true),
}));
vi.mock('../../../ipc/dialogs', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/dialogs')>()),
  pickAudioReferenceFile: vi.fn(),
}));
vi.mock('../../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/items')>()),
  queryIds: vi.fn(),
  getItems: vi.fn(),
}));
vi.mock('../editorStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../editorStore')>()),
  sendParam: vi.fn(() => 1),
}));

const MOCK_ITEMS: ItemSummaryDto[] = [
  {
    id: 101,
    hash: 'aa'.repeat(32),
    ext: 'wav',
    kind: 'audio',
    width: null,
    height: null,
    durationMs: 3_000,
    title: 'reference-master.wav',
    pixelArt: false,
  } as unknown as ItemSummaryDto,
];

const MOCK_RESULT: EditEqMatchResultDto = {
  bands: [
    {
      type: 'bell',
      freq: 1000,
      gainDb: 5.5,
      q: 1.2,
      slope: 12,
      channel: 'all',
      enabled: true,
    },
  ],
  freqsHz: [50, 200, 1000, 5000, 16000],
  diffDb: [-2, 0, 5.5, 1, -1],
  fittedDb: [-1.8, 0.1, 5.4, 0.9, -0.9],
  activeBandCount: 380,
  referenceRate: 44100,
  targetRate: 48000,
  headRev: 1,
  warning: null,
};

function makeNode(
  id: number,
  op: string,
  params: Record<string, unknown>,
  enabled = true,
): EditNodeDto {
  return {
    id,
    op,
    v: op === 'audio.eq' ? 2 : 1,
    enabled,
    params: params as EditNodeDto['params'],
    log: null,
    inputs: [],
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  useNoticeStore.getState().clear();
  vi.mocked(queryIds).mockResolvedValue({
    ids: new Uint32Array([101]),
    aspects: new Uint16Array([1000]),
    groups: [],
  });
  vi.mocked(getItems).mockResolvedValue(MOCK_ITEMS);
  vi.mocked(computeEqMatch).mockResolvedValue(MOCK_RESULT);
  vi.mocked(pickAudioReferenceFile).mockResolvedValue('/tmp/ref.flac');

  useEditorStore.setState({
    phase: 'open',
    kind: 'audio',
    session: 'sess-1',
    item: { id: 1, title: 'target.wav' } as unknown as ItemSummaryDto,
    selected: 1,
    mlBusy: false,
    acked: 0,
    status: {
      rev: 1,
      head: 1,
      provisional: false,
      dirty: false,
      canUndo: false,
      canRedo: false,
      saving: null,
      needsReopen: false,
    },
    doc: {
      order: [1],
      nodes: {
        1: makeNode(1, 'audio.eq', { bands: [], phase: 'minimum', gainDb: 0 }),
      },
      outputs: [],
    },
  });
  audioStore.useAudioStore.setState({
    face: 'wave',
    tool: 'select',
    spectroTool: 'select',
    bandSelection: null,
    bandRegionsLocal: {},
    bandChannelAuto: true,
    eqMatchDialog: null,
    selection: null,
    trim: null,
    ab: 'edited',
    autoTrimBusy: false,
    view: {
      rev: 1,
      rate: 48_000,
      channels: 2,
      frames: 48_000,
      loop: null,
      markers: [],
      samplesId: 'abc',
      valid: [],
      sourceMap: null,
      nodes: [],
      solving: null,
      audition: null,
    },
  });
});

afterEach(() => {
  audioStore.closeEqMatch();
  useEditorStore.setState({ phase: 'closed', kind: null });
});

describe('M34a EQ マッチ UI', () => {
  it('EqBandsField に「EQ マッチ…」ボタンが表示され、押すと対象ノードでダイアログが開く', () => {
    render(<EqBandsField node={1} />);
    const btn = screen.getByRole('button', { name: ja.editor.audio.eqMatch.button });
    fireEvent.click(btn);
    expect(audioStore.useAudioStore.getState().eqMatchDialog).toEqual({ node: 1 });
  });

  it('EqMatchDialog がライブラリ音声・外部ファイルを選択して computeEqMatch を呼び、適用で 1 Undo 単位（applyEqMatch）を送る', async () => {
    const openedSpy = vi.spyOn(audioStore, 'openedAudio').mockReturnValue({
      ctx: { session: () => 'sess-1', push: vi.fn(() => true), send: vi.fn() },
    } as unknown as ReturnType<typeof audioStore.openedAudio>);
    const applySpy = vi.spyOn(audioStore, 'applyEqMatchToNode').mockReturnValue(true);

    act(() => audioStore.openEqMatch(1));
    render(<EqMatchDialog />);

    const itemBtn = await screen.findByRole('option', { name: /reference-master\.wav/ });
    fireEvent.click(itemBtn);

    await waitFor(() => {
      expect(computeEqMatch).toHaveBeenCalledWith(
        'sess-1',
        expect.objectContaining({
          nodeId: 1,
          reference: { type: 'item', itemId: '101' },
          strength: 0.75,
          maxBands: 10,
        }),
      );
    });

    const applyBtn = await screen.findByRole('button', { name: ja.editor.audio.eqMatch.apply });
    await waitFor(() => expect(applyBtn).not.toBeDisabled());
    fireEvent.click(applyBtn);

    expect(applySpy).toHaveBeenCalledWith(
      1,
      expect.arrayContaining([expect.objectContaining({ type: 'bell', freq: 1000, gainDb: 5.5 })]),
    );
    expect(audioStore.useAudioStore.getState().eqMatchDialog).toBeNull();

    // 外部ファイルタブでの解析呼び出しも確認
    vi.mocked(computeEqMatch).mockClear();
    act(() => audioStore.openEqMatch(null));
    const fileTab = await screen.findByRole('button', { name: ja.editor.audio.eqMatch.tabFile });
    fireEvent.click(fileTab);
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.eqMatch.pickFile }));

    await waitFor(() => {
      expect(computeEqMatch).toHaveBeenCalledWith(
        'sess-1',
        expect.objectContaining({
          nodeId: null,
          reference: { type: 'file', path: '/tmp/ref.flac' },
        }),
      );
    });

    // 閉じると cancelEqMatch が呼ばれる
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.eqMatch.cancel }));
    expect(cancelEqMatch).toHaveBeenCalledWith('sess-1');

    openedSpy.mockRestore();
    applySpy.mockRestore();
  });

  it('古いセッション応答の破棄・適用失敗時の非クローズ・mlBusy/provisional 時のボタン無効化を保証する', async () => {
    // 1) provisional / mlBusy 時は EqBandsField と AudioCapsule の双方でボタンが無効になる
    useEditorStore.setState({
      status: {
        rev: 2,
        head: 1,
        provisional: true,
        dirty: false,
        canUndo: false,
        canRedo: false,
        saving: null,
        needsReopen: false,
      },
    });
    audioStore.useAudioStore.setState({ face: 'spectrum' });
    const { unmount } = render(
      <>
        <EqBandsField node={1} />
        <AudioCapsule />
      </>,
    );
    const buttons = screen.getAllByRole('button', { name: ja.editor.audio.eqMatch.button });
    expect(buttons.length).toBeGreaterThanOrEqual(2);
    for (const b of buttons) expect(b).toBeDisabled();
    unmount();

    // 2) セッション切替後の遅延応答は破棄される
    useEditorStore.setState({
      session: 'sess-A',
      status: {
        rev: 1,
        head: 1,
        provisional: false,
        dirty: false,
        canUndo: false,
        canRedo: false,
        saving: null,
        needsReopen: false,
      },
    });
    let resolveCompute!: (v: EditEqMatchResultDto) => void;
    vi.mocked(computeEqMatch).mockImplementation(
      () =>
        new Promise<EditEqMatchResultDto>((resolve) => {
          resolveCompute = resolve;
        }),
    );
    let currentSession = 'sess-A';
    const openedSpy = vi.spyOn(audioStore, 'openedAudio').mockImplementation(
      () =>
        ({
          ctx: { session: () => currentSession, push: vi.fn(() => true), send: vi.fn() },
        }) as unknown as ReturnType<typeof audioStore.openedAudio>,
    );
    act(() => audioStore.openEqMatch(1));
    const { unmount: unmountDlg } = render(<EqMatchDialog />);
    const itemBtn = await screen.findByRole('option', { name: /reference-master\.wav/ });
    fireEvent.click(itemBtn);
    await waitFor(() => expect(computeEqMatch).toHaveBeenCalledTimes(1));

    // 応答が届く前にセッション切替
    currentSession = 'sess-B';
    useEditorStore.setState({ session: 'sess-B' });
    await act(async () => {
      resolveCompute({ ...MOCK_RESULT, headRev: 1 });
    });
    const applyBtn = screen.getByRole('button', { name: ja.editor.audio.eqMatch.apply });
    expect(applyBtn).toBeDisabled();
    unmountDlg();

    // 3) 適用が false を返したときはダイアログを閉じず成功通知も出さない
    vi.mocked(computeEqMatch).mockResolvedValue({ ...MOCK_RESULT, headRev: 1 });
    const failApplySpy = vi.spyOn(audioStore, 'applyEqMatchToNode').mockReturnValue(false);
    useNoticeStore.getState().clear();
    act(() => audioStore.openEqMatch(1));
    render(<EqMatchDialog />);
    const itemBtn2 = await screen.findByRole('option', { name: /reference-master\.wav/ });
    fireEvent.click(itemBtn2);
    const applyBtn2 = await screen.findByRole('button', { name: ja.editor.audio.eqMatch.apply });
    await waitFor(() => expect(applyBtn2).not.toBeDisabled());
    fireEvent.click(applyBtn2);
    expect(failApplySpy).toHaveBeenCalled();
    expect(audioStore.useAudioStore.getState().eqMatchDialog).toEqual({ node: 1 });
    expect(useNoticeStore.getState().message).toBe(ja.editor.audio.eqMatch.applyFailed);

    openedSpy.mockRestore();
    failApplySpy.mockRestore();
  });

  it('無効な audio.eq への適用でも 1 Undo 単位の applyEqMatch ステップが送られる', async () => {
    const pushMock = vi.fn(() => true);
    const adapter = audioStore.AUDIO_ADAPTER.create(
      { id: 1, title: 'target.wav' } as unknown as ItemSummaryDto,
      {
        current: () => true,
        session: () => 'sess-1',
        push: pushMock,
        send: vi.fn(),
        requestView: vi.fn(),
        setMlBusy: vi.fn(),
        applyExternalResult: vi.fn(),
        pushedCount: () => 0,
        syncPending: vi.fn(),
      },
    );
    useEditorStore.setState({
      doc: {
        order: [1],
        nodes: {
          1: makeNode(1, 'audio.eq', { bands: [], phase: 'minimum', gainDb: 0 }, false),
        },
        outputs: [],
      },
    });
    const ok = audioStore.applyEqMatchToNode(1, [
      {
        type: 'bell',
        freq: 1000,
        gainDb: 5.5,
        q: 1.2,
        slope: 12,
        channel: 'all',
        enabled: true,
      },
    ]);
    expect(ok).toBe(true);
    expect(pushMock).toHaveBeenCalledWith(
      [
        {
          step: expect.objectContaining({
            type: 'applyEqMatch',
            node: 1,
          }),
        },
      ],
      {},
    );
    adapter.dispose(true);
  });
});

describe('M34a スペクトログラム帯域選択・帯域消しゴム UI', () => {
  it('スペクトログラム面では E キーで帯域選択トグル、B キーは A/B 比較のまま、Esc で 2D 選択解除が動く', () => {
    act(() => {
      audioStore.useAudioStore.setState({
        face: 'spectrogram',
        spectroTool: 'select',
        ab: 'edited',
      });
    });
    render(<AudioCapsule />);
    expect(screen.getByRole('button', { name: ja.editor.audio.bandEdit.toolBand })).toBeTruthy();

    const press = (key: string) => {
      const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
      document.body.dispatchEvent(e);
      return handleEditorKey(e);
    };

    // B キーはスペクトログラム面でも帯域ツールへ乗っ取られず A/B 比較に留まる
    expect(press('b')).toBe(true);
    expect(audioStore.useAudioStore.getState().spectroTool).toBe('select');

    // E キーで帯域選択（消しゴム）トグル
    expect(press('e')).toBe(true);
    expect(audioStore.useAudioStore.getState().spectroTool).toBe('band');

    act(() => {
      audioStore.setBandSelection({
        startFrame: 1_000,
        endFrame: 6_000,
        lowHz: 800,
        highHz: 2_400,
        lane: 0,
        channel: 'all',
      });
    });
    expect(screen.getByRole('button', { name: ja.editor.audio.bandEdit.apply })).not.toBeDisabled();

    expect(press('Escape')).toBe(true);
    expect(audioStore.useAudioStore.getState().bandSelection).toBeNull();
  });

  it('無効な audio.band_edit は追記スキップして新規ノード作成し、連続適用では手元バッファで先の編集を失わない', () => {
    const pushMock = vi.fn(() => true);
    const adapter = audioStore.AUDIO_ADAPTER.create(
      { id: 1, title: 'target.wav' } as unknown as ItemSummaryDto,
      {
        current: () => true,
        session: () => 'sess-1',
        push: pushMock,
        send: vi.fn(),
        requestView: vi.fn(),
        setMlBusy: vi.fn(),
        applyExternalResult: vi.fn(),
        pushedCount: () => 0,
        syncPending: vi.fn(),
      },
    );

    // 1) 無効な audio.band_edit ノードがあるときは追記せず新規ノード追加（pushMock）
    useEditorStore.setState({
      selected: 2,
      doc: {
        order: [2],
        nodes: {
          2: makeNode(2, 'audio.band_edit', { fftSize: 2048, regions: [] }, false),
        },
        outputs: [],
      },
    });
    audioStore.setBandSelection({
      startFrame: 1_000,
      endFrame: 5_000,
      lowHz: 500,
      highHz: 1_500,
      lane: 0,
      channel: 'all',
    });
    expect(audioStore.applyBandSelection()).toBe(true);
    expect(pushMock).toHaveBeenCalledTimes(1);
    expect(sendParam).not.toHaveBeenCalled();

    // 2) 有効な audio.band_edit ノードへの連続 2 回適用（IPC 未解決）で 1 回目が失われない
    let nextTicket = 10;
    vi.mocked(sendParam).mockImplementation(() => ++nextTicket);
    useEditorStore.setState({
      selected: 3,
      acked: 0,
      doc: {
        order: [3],
        nodes: {
          3: makeNode(3, 'audio.band_edit', { fftSize: 2048, regions: [] }, true),
        },
        outputs: [],
      },
    });
    audioStore.setBandSelection({
      startFrame: 1_000,
      endFrame: 4_000,
      lowHz: 400,
      highHz: 900,
      lane: 0,
      channel: 'all',
    });
    expect(audioStore.applyBandSelection()).toBe(true);
    audioStore.setBandSelection({
      startFrame: 6_000,
      endFrame: 9_000,
      lowHz: 1_200,
      highHz: 2_400,
      lane: 0,
      channel: 'all',
    });
    expect(audioStore.applyBandSelection()).toBe(true);

    expect(sendParam).toHaveBeenCalledTimes(2);
    const secondCall = vi.mocked(sendParam).mock.calls[1]!;
    expect(secondCall[0]).toBe(3);
    expect(secondCall[1]).toBe('regions');
    const sentRegions = (secondCall[2] as { value: unknown[] }).value;
    expect(sentRegions).toHaveLength(2);
    adapter.dispose(true);
  });

  it('BandEditRegionsField はノード固有 inRate を使い、モノラル時は all のみ選択可能、領域編集・削除が動く', () => {
    const regions = [
      {
        startFrame: 24_000,
        endFrame: 48_000,
        lowHz: 500,
        highHz: 2_000,
        gainDb: -48,
        featherMs: 10,
        featherOct: 0.15,
        channel: 'all',
      },
    ];
    useEditorStore.setState({
      doc: {
        order: [2],
        nodes: {
          2: makeNode(2, 'audio.band_edit', { fftSize: 2048, regions }),
        },
        outputs: [],
      },
    });
    // ノード入力レート 24 kHz・モノラル vs 出力レート 48 kHz（1.000s–2.000s と表示されるべき）
    audioStore.useAudioStore.setState({
      view: {
        rev: 1,
        rate: 48_000,
        channels: 1,
        frames: 96_000,
        loop: null,
        markers: [],
        samplesId: 'abc',
        valid: [],
        sourceMap: null,
        nodes: [
          {
            id: 2,
            op: 'audio.band_edit',
            enabled: true,
            inRate: 24_000,
            inFrames: 48_000,
            inChannels: 1,
            marks: {
              type: 'bandEdit',
              map: [{ outStart: 0, outEnd: 96_000, inStart: 0, inRate: 24_000, outRate: 48_000 }],
            },
          },
        ],
        solving: null,
        audition: null,
      },
    });

    render(<BandEditRegionsField node={2} />);
    expect(
      screen.getByText(ja.editor.audio.bandEdit.regionCount(1, MAX_BAND_REGIONS)),
    ).toBeTruthy();
    // 24,000 frame @ inRate 24,000 Hz = 0:01.000（出力 48,000 Hz だと 0:00.500 になるはず）
    expect(screen.getByText(/0:01\.000/)).toBeTruthy();

    // モノラル時は L/R/M/S オプションが無効化される
    const leftOpt = screen.getByRole('option', {
      name: ja.editor.audio.bandEdit.channels.left,
    }) as HTMLOptionElement;
    expect(leftOpt.disabled).toBe(true);

    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.bandEdit.removeRegion }));
    expect(sendParam).toHaveBeenCalledWith(2, 'regions', { kind: 'set', value: [] });
  });
});
