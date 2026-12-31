import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import { pickAudioReferenceFile } from '../../../ipc/dialogs';
import { computeEqMatch, type EditEqMatchResultDto, type EditNodeDto } from '../../../ipc/edit';
import { getItems, type ItemSummaryDto, queryIds } from '../../../ipc/items';
import { useNoticeStore } from '../../../stores/noticeStore';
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
  warning: null,
};

function makeNode(id: number, op: string, params: Record<string, unknown>): EditNodeDto {
  return {
    id,
    op,
    v: op === 'audio.eq' ? 2 : 1,
    enabled: true,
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
    item: { id: 1, title: 'target.wav' } as unknown as ItemSummaryDto,
    selected: 1,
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
    eqMatchDialog: null,
    selection: null,
    trim: null,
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

  it('EqMatchDialog がライブラリ音声・外部ファイルを選択して computeEqMatch を呼び、適用で 1 Undo 手を送る', async () => {
    const openedSpy = vi.spyOn(audioStore, 'openedAudio').mockReturnValue({
      ctx: { session: () => 'sess-1', push: vi.fn(() => true), send: vi.fn() },
    } as unknown as ReturnType<typeof audioStore.openedAudio>);
    const sendSpy = vi.spyOn(audioStore, 'sendEqBands').mockReturnValue(1);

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

    expect(sendSpy).toHaveBeenCalledWith(
      1,
      expect.arrayContaining([expect.objectContaining({ type: 'bell', freq: 1000, gainDb: 5.5 })]),
      'set',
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

    openedSpy.mockRestore();
    sendSpy.mockRestore();
  });
});

describe('M34a スペクトログラム帯域選択・帯域消しゴム UI', () => {
  it('スペクトログラム面では B キーで帯域選択トグル、Esc で 2D 選択解除が動く', () => {
    act(() => {
      audioStore.useAudioStore.setState({ face: 'spectrogram', spectroTool: 'select' });
    });
    render(<AudioCapsule />);
    expect(screen.getByRole('button', { name: ja.editor.audio.bandEdit.toolBand })).toBeTruthy();

    const press = (key: string) => {
      const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
      document.body.dispatchEvent(e);
      return handleEditorKey(e);
    };

    expect(press('b')).toBe(true);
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

  it('BandEditRegionsField で領域の一覧・編集・削除ができる（上限 64 領域メッセージも表示）', () => {
    const regions = [
      {
        startFrame: 1_000,
        endFrame: 5_000,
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

    render(<BandEditRegionsField node={2} />);
    expect(
      screen.getByText(ja.editor.audio.bandEdit.regionCount(1, MAX_BAND_REGIONS)),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.bandEdit.removeRegion }));
    expect(sendParam).toHaveBeenCalledWith(2, 'regions', { kind: 'set', value: [] });
  });
});
