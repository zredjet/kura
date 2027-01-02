import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { editorAudio } from '../../../i18n/ja/editor/audio';
import {
  autoTrimAudioSilenceEdit,
  type EditAudioAutoTrimSilenceOutcomeDto,
  type EditAudioView,
  type EditStatusDto,
  type EditStepResultDto,
  measureEdit,
  openEdit,
  saveEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { IpcError } from '../../../ipc/result';
import { ContextPool } from '../../../lib/assetAudio';
import { useNoticeStore } from '../../../stores/noticeStore';
import { fakeFactory } from '../../../test/fakeAudio';
import { type AudioRuntime, setAudioRuntimeForTest } from '../../asset/audioRuntime';
import { requestSave } from '../editorSave';
import {
  closeEditor,
  editorUndo,
  openEditorAs,
  pushEditorSteps,
  useEditorStore,
} from '../editorStore';
import { AudioCapsule } from './AudioCapsule';
import { AudioTopTools } from './AudioParts';
import {
  AUDIO_ADAPTER,
  addEqNode,
  autoTrimSilence,
  sendEqBands,
  setAudioDragging,
  setAudioFace,
  setAudioIoForTest,
  togglePlay,
  useAudioStore,
} from './audioStore';
import { selectAudioTool, selectionToLoop, selectionToTrim } from './audioTools';
import { SPECTRUM_POINTER } from './spectrumPointer';
import { audioView, fakeFetch } from './testAudioView';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  saveEdit: vi.fn(),
  closeEdit: vi.fn(async () => null),
  discardEditDraft: vi.fn(async () => true),
  measureEdit: vi.fn(),
  snapEdit: vi.fn(),
  autoTrimAudioSilenceEdit: vi.fn(),
}));
vi.mock('../../player/playerActions', () => ({
  playerController: vi.fn(() => ({ pause: vi.fn() })),
}));

const a = editorAudio;
const S = 'ab01';
const TOTAL = 96_000;

const ITEM = {
  id: 9,
  hash: 'cd'.repeat(32),
  ext: 'wav',
  kind: 'audio',
  width: null,
  height: null,
  durationMs: 2000,
  title: 'voice.wav',
  pixelArt: false,
} as unknown as ItemSummaryDto;

function makeStatus(over: Partial<EditStatusDto> = {}): EditStatusDto {
  return {
    rev: 1,
    head: 1,
    provisional: false,
    canUndo: false,
    canRedo: false,
    dirty: false,
    saving: null,
    needsReopen: false,
    ...over,
  };
}

function makeAudioView(frames = TOTAL, rev = 1): EditAudioView {
  return audioView({
    rev,
    rate: 48_000,
    frames,
    valid: [{ start: 0, end: frames }],
    changed: { type: 'spans', spans: [] },
    peaks: { frames, changed: { type: 'spans', spans: [] } },
  });
}

function makeStepResult(
  v: EditAudioView,
  over: Partial<EditStepResultDto> = {},
): EditStepResultDto {
  return {
    status: makeStatus({ rev: v.rev, head: v.rev, canUndo: v.rev > 1, dirty: v.rev > 1 }),
    created: [],
    rejected: null,
    doc: { base: v.rev, order: [], nodes: [], outputs: null },
    view: { type: 'shown', view: v },
    notices: [],
    selection: null,
    ...over,
  };
}

async function openAudioEditor(sessionId = S, item: ItemSummaryDto = ITEM) {
  const initialView = makeAudioView(TOTAL, 1);
  vi.mocked(openEdit).mockResolvedValue({
    session: sessionId,
    itemId: item.id,
    baseVersion: 0,
    source: {
      kind: 'audio',
      width: 0,
      height: 0,
      frames: null,
      format: null,
      audio: {
        rate: 48_000,
        channels: 2,
        frames: TOTAL,
        bits: 16,
        float: false,
        loop: null,
        decoder: 'wav-kura-dec/1',
        lazy: true,
      },
    },
    originalFormat: 'wav',
    pixelArt: false,
    draft: { exists: false, fresh: true, updatedAt: null, opened: false },
    result: {
      ...makeStepResult(initialView),
      doc: { base: null, order: [], nodes: [], outputs: null },
    },
    recipe: null,
    layersUnfolded: false,
    layerImportWarnings: [],
  });
  vi.mocked(measureEdit).mockResolvedValue({ type: 'idle' });
  vi.mocked(stepEdit).mockResolvedValue(makeStepResult(initialView));
  vi.mocked(viewEdit).mockResolvedValue(makeStepResult(initialView));
  await openEditorAs(AUDIO_ADAPTER, item);
}

describe('音声エディタの 1 クリック無音自動トリム', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useNoticeStore.setState({ message: null });
    const io = fakeFetch();
    setAudioIoForTest({ fetch: io.fetch, draw: vi.fn() });
    const factory = fakeFactory();
    const pool = new ContextPool(factory.create, 3);
    setAudioRuntimeForTest({
      pool,
      sfx: { stop: vi.fn() },
    } as unknown as AudioRuntime);
  });

  afterEach(async () => {
    await closeEditor();
    setAudioIoForTest({});
    setAudioRuntimeForTest(null);
    useNoticeStore.setState({ message: null });
  });

  it('ボタンは通常時有効で、保存中・処理中・解析中・音声なし時は無効になる', async () => {
    await openAudioEditor();
    render(<AudioCapsule />);

    const btn = screen.getByRole('button', { name: a.autoTrimSilence });
    expect(btn).toBeEnabled();

    // 保存中は無効
    act(() => {
      const cur = useEditorStore.getState().status!;
      useEditorStore.setState({ status: { ...cur, saving: 1 } });
    });
    expect(btn).toBeDisabled();

    // 通常状態へ戻すと有効
    act(() => {
      const cur = useEditorStore.getState().status!;
      useEditorStore.setState({ status: { ...cur, saving: null } });
    });
    expect(btn).toBeEnabled();

    // 実行中（autoTrimBusy）は無効かつ処理中ラベルになる
    act(() => {
      useAudioStore.setState({ autoTrimBusy: true });
    });
    const busyBtn = screen.getByRole('button', { name: a.autoTrimSilenceBusy });
    expect(busyBtn).toBeDisabled();

    // ストリーミング求解中（solving）は無効
    act(() => {
      const v = useAudioStore.getState().view!;
      useAudioStore.setState({ autoTrimBusy: false, view: { ...v, solving: 0.5 } });
    });
    expect(screen.getByRole('button', { name: a.autoTrimSilence })).toBeDisabled();

    // 音声なし（frames === 0）は無効
    act(() => {
      const v = useAudioStore.getState().view!;
      useAudioStore.setState({ view: { ...v, solving: null, frames: 0 } });
    });
    expect(screen.getByRole('button', { name: a.autoTrimSilence })).toBeDisabled();

    // Trim ツールでもボタンが出る（bounds が確定していれば有効）
    act(() => {
      const v = useAudioStore.getState().view!;
      useAudioStore.setState({
        view: { ...v, frames: TOTAL },
        tool: 'trim',
        trim: { node: null, start: 0, end: TOTAL, bounds: TOTAL, previewed: false },
      });
    });
    expect(screen.getByRole('button', { name: a.autoTrimSilence })).toBeEnabled();
  });

  it('Applied・AllSilent・NoChange・IPC エラーの各結果で適切に状態更新と通知を行う', async () => {
    await openAudioEditor();
    render(<AudioCapsule />);

    // 1. Applied: 96,000 -> 48,000 フレーム（1.00 秒削減）
    const trimmedView = makeAudioView(48_000, 2);
    vi.mocked(autoTrimAudioSilenceEdit).mockResolvedValueOnce({
      type: 'applied',
      start: 24_000,
      end: 72_000,
      originalFrames: 96_000,
      trimmedFrames: 48_000,
      rate: 48_000,
      result: makeStepResult(trimmedView, {
        created: [1],
        doc: {
          base: 2,
          order: [1],
          nodes: [
            {
              id: 1,
              op: 'audio.trim',
              v: 1,
              enabled: true,
              inputs: [],
              params: { start: 24_000, end: 72_000 },
              log: null,
            },
          ],
          outputs: null,
        },
      }),
    });

    fireEvent.click(screen.getByRole('button', { name: a.autoTrimSilence }));
    await waitFor(() => {
      expect(autoTrimAudioSilenceEdit).toHaveBeenCalledTimes(1);
      expect(useAudioStore.getState().view?.frames).toBe(48_000);
    });
    expect(useAudioStore.getState().autoTrimBusy).toBe(false);
    expect(useEditorStore.getState().doc.order).toEqual([1]);
    expect(useNoticeStore.getState().message).toBe(a.autoTrimApplied('1.00 秒'));

    // 2. AllSilent: 文書を変えず status・sync_save 通知と日本語メッセージを出す
    vi.mocked(autoTrimAudioSilenceEdit).mockResolvedValueOnce({
      type: 'allSilent',
      status: makeStatus({ rev: 2, head: 2, canUndo: true, dirty: false, saving: null }),
      notices: [],
    });
    await act(async () => {
      await autoTrimSilence();
    });
    expect(useNoticeStore.getState().message).toBe(a.autoTrimAllSilent);
    expect(useEditorStore.getState().doc.order).toEqual([1]);

    // 3. NoChange: 文書を変えず status・日本語メッセージを出す
    vi.mocked(autoTrimAudioSilenceEdit).mockResolvedValueOnce({
      type: 'noChange',
      status: makeStatus({ rev: 2, head: 2, canUndo: true, dirty: false, saving: null }),
      notices: [],
    });
    await act(async () => {
      await autoTrimSilence();
    });
    expect(useNoticeStore.getState().message).toBe(a.autoTrimNoChange);

    // 4. 1 ms 未満の微小トリムは i18n の「1 ms 未満」で表示する
    vi.mocked(autoTrimAudioSilenceEdit).mockResolvedValueOnce({
      type: 'applied',
      start: 10,
      end: 47_990,
      originalFrames: 48_000,
      trimmedFrames: 20,
      rate: 48_000,
      result: makeStepResult(makeAudioView(47_980, 3)),
    });
    await act(async () => {
      await autoTrimSilence();
    });
    expect(useNoticeStore.getState().message).toBe(a.autoTrimApplied(a.autoTrimLessThan1Ms));

    // 5. IPC 失敗: 失敗メッセージを出して busy・mlBusy を解除
    vi.mocked(autoTrimAudioSilenceEdit).mockRejectedValueOnce(
      new IpcError({ code: 'Busy', message: '保存中です' }),
    );
    await act(async () => {
      await autoTrimSilence();
    });
    expect(useAudioStore.getState().autoTrimBusy).toBe(false);
    expect(useEditorStore.getState().mlBusy).toBe(false);
    expect(useNoticeStore.getState().message).toBe(a.autoTrimFailed('保存中です'));
  });

  it('走査中は mlBusy ゲートで ⌘Z・ステップ・AudioCapsule 操作・保存をすべてブロックする', async () => {
    await openAudioEditor();
    act(() => {
      useAudioStore.setState({ selection: { start: 1_000, end: 5_000 } });
      useEditorStore.setState({
        status: makeStatus({ rev: 2, head: 2, canUndo: true, dirty: true }),
      });
    });
    render(<AudioCapsule />);

    let resolveScan!: (v: EditAudioAutoTrimSilenceOutcomeDto) => void;
    vi.mocked(autoTrimAudioSilenceEdit).mockReturnValueOnce(
      new Promise<EditAudioAutoTrimSilenceOutcomeDto>((resolve) => {
        resolveScan = resolve;
      }),
    );

    const trimBtn = screen.getByRole('button', { name: a.selectionToTrim });
    const loopBtn = screen.getByRole('button', { name: a.selectionToLoop });
    expect(trimBtn).toBeEnabled();
    expect(loopBtn).toBeEnabled();

    let promise!: Promise<EditAudioAutoTrimSilenceOutcomeDto | null>;
    act(() => {
      promise = autoTrimSilence();
    });
    await waitFor(() => {
      expect(autoTrimAudioSilenceEdit).toHaveBeenCalledTimes(1);
    });

    // 走査中：mlBusy と autoTrimBusy の双方が立ち、他操作はすべて無効・ブロックされる
    expect(useEditorStore.getState().mlBusy).toBe(true);
    expect(useAudioStore.getState().autoTrimBusy).toBe(true);
    expect(trimBtn).toBeDisabled();
    expect(loopBtn).toBeDisabled();

    vi.mocked(stepEdit).mockClear();
    vi.mocked(saveEdit).mockClear();
    editorUndo();
    expect(pushEditorSteps([{ type: 'undo' }])).toBe(false);
    selectionToTrim();
    selectionToLoop();
    selectAudioTool('trim');
    requestSave();
    expect(useAudioStore.getState().tool).toBe('select');
    expect(stepEdit).not.toHaveBeenCalled();
    expect(saveEdit).not.toHaveBeenCalled();

    // 走査完了後に排他ゲートが解除される
    await act(async () => {
      resolveScan({
        type: 'noChange',
        status: makeStatus({ rev: 2, head: 2, canUndo: true, dirty: true }),
        notices: [],
      });
      await promise;
    });
    expect(useEditorStore.getState().mlBusy).toBe(false);
    expect(useAudioStore.getState().autoTrimBusy).toBe(false);
    expect(trimBtn).toBeEnabled();
  });

  it('セッション切替後に旧セッションの autoTrimSilence が遅延完了しても新セッションのビジー状態を解除しない', async () => {
    await openAudioEditor('sess-A', ITEM);

    let resolveA!: (v: EditAudioAutoTrimSilenceOutcomeDto) => void;
    vi.mocked(autoTrimAudioSilenceEdit).mockReturnValueOnce(
      new Promise<EditAudioAutoTrimSilenceOutcomeDto>((resolve) => {
        resolveA = resolve;
      }),
    );

    const promiseA = autoTrimSilence();
    await waitFor(() => {
      expect(autoTrimAudioSilenceEdit).toHaveBeenCalledWith('sess-A', expect.anything(), null);
    });

    // Session A の走査中に Session B へ切り替え、Session B でも autoTrimSilence を開始
    const itemB = { ...ITEM, id: 10, title: 'voice2.wav' } as unknown as ItemSummaryDto;
    await openAudioEditor('sess-B', itemB);

    let resolveB!: (v: EditAudioAutoTrimSilenceOutcomeDto) => void;
    vi.mocked(autoTrimAudioSilenceEdit).mockReturnValueOnce(
      new Promise<EditAudioAutoTrimSilenceOutcomeDto>((resolve) => {
        resolveB = resolve;
      }),
    );
    const promiseB = autoTrimSilence();
    await waitFor(() => {
      expect(autoTrimAudioSilenceEdit).toHaveBeenCalledWith('sess-B', expect.anything(), null);
    });
    expect(useAudioStore.getState().autoTrimBusy).toBe(true);
    expect(useEditorStore.getState().mlBusy).toBe(true);

    // 旧 Session A が遅延解決しても Session B の autoTrimBusy / mlBusy を壊さず通知も出さない
    useNoticeStore.setState({ message: null });
    await act(async () => {
      resolveA({
        type: 'allSilent',
        status: makeStatus(),
        notices: ['古いセッションの通知'],
      });
      expect(await promiseA).toBeNull();
    });
    expect(useAudioStore.getState().autoTrimBusy).toBe(true);
    expect(useEditorStore.getState().mlBusy).toBe(true);
    expect(useNoticeStore.getState().message).toBeNull();

    // Session B が完了して初めて解除される
    await act(async () => {
      resolveB({
        type: 'noChange',
        status: makeStatus(),
        notices: [],
      });
      await promiseB;
    });
    expect(useAudioStore.getState().autoTrimBusy).toBe(false);
    expect(useEditorStore.getState().mlBusy).toBe(false);
  });

  it('NoChange / AllSilent で sync_save 由来の notices と更新済み status を反映する', async () => {
    await openAudioEditor();
    const seen: string[] = [];
    const unsub = useNoticeStore.subscribe((s) => {
      if (s.message) seen.push(s.message);
    });

    try {
      // 保存中だった status が sync_save で解消し、NoChange とともに返るケース
      act(() => {
        useEditorStore.setState({
          status: makeStatus({ rev: 2, head: 2, dirty: true, saving: null }),
        });
      });
      vi.mocked(autoTrimAudioSilenceEdit).mockResolvedValueOnce({
        type: 'noChange',
        status: makeStatus({ rev: 2, head: 2, dirty: false, saving: null }),
        notices: ['保存しました'],
      });
      await act(async () => {
        await autoTrimSilence();
      });
      expect(useEditorStore.getState().status?.dirty).toBe(false);
      expect(seen).toContain('保存しました');
      expect(seen).toContain(a.autoTrimNoChange);

      seen.length = 0;
      vi.mocked(autoTrimAudioSilenceEdit).mockResolvedValueOnce({
        type: 'allSilent',
        status: makeStatus({ rev: 3, head: 3, dirty: false, saving: null }),
        notices: ['保存を中止しました'],
      });
      await act(async () => {
        await autoTrimSilence();
      });
      expect(useEditorStore.getState().status?.rev).toBe(3);
      expect(seen).toContain('保存を中止しました');
      expect(seen).toContain(a.autoTrimAllSilent);
    } finally {
      unsub();
    }
  });

  it('走査中は AudioTopTools・Transport・setAudioFace・SPECTRUM_POINTER・EQ 操作をすべてブロックし eqLocal/eqBand を汚さない', async () => {
    await openAudioEditor();
    // テスト用に EQ ノードを doc に置いた状態を作る
    act(() => {
      const s = useEditorStore.getState();
      useEditorStore.setState({
        doc: {
          ...s.doc,
          order: [1],
          nodes: {
            1: {
              id: 1,
              op: 'audio.eq',
              v: 1,
              enabled: true,
              inputs: [],
              params: {
                bands: [
                  {
                    type: 'bell',
                    freq: 1000,
                    gainDb: 0,
                    q: 1,
                    slope: 12,
                    channel: 'all',
                    enabled: true,
                  },
                ],
                phase: 'minimum',
                gainDb: 0,
              },
              log: null,
            },
          },
        },
        selected: 1,
      });
      // EQ 選択による自動スペクトル切替から波形面へ戻した状態で無音自動トリムを開始する
      setAudioFace('wave');
    });
    expect(useAudioStore.getState().face).toBe('wave');

    render(
      <>
        <AudioTopTools />
        <AudioCapsule />
      </>,
    );

    let resolveScan!: (v: EditAudioAutoTrimSilenceOutcomeDto) => void;
    vi.mocked(autoTrimAudioSilenceEdit).mockReturnValueOnce(
      new Promise<EditAudioAutoTrimSilenceOutcomeDto>((resolve) => {
        resolveScan = resolve;
      }),
    );

    let promise!: Promise<EditAudioAutoTrimSilenceOutcomeDto | null>;
    act(() => {
      promise = autoTrimSilence();
    });
    await waitFor(() => {
      expect(autoTrimAudioSilenceEdit).toHaveBeenCalledTimes(1);
    });

    // AudioTopTools の面切替ボタンと Transport の再生系ボタンが無効化されている
    const spectrumBtn = screen.getByRole('button', { name: a.faceNames.spectrum });
    expect(spectrumBtn).toBeDisabled();
    const playBtn = screen.getByRole('button', { name: a.play });
    expect(playBtn).toBeDisabled();
    const toStartBtn = screen.getByRole('button', { name: a.toStart });
    expect(toStartBtn).toBeDisabled();

    // プログラムからの面切替・再生・SPECTRUM_POINTER・sendEqBands・addEqNode がすべてブロックされ eqLocal/eqBand を汚さない
    vi.mocked(stepEdit).mockClear();
    setAudioFace('spectrum');
    expect(useAudioStore.getState().face).toBe('wave');

    togglePlay();
    expect(useAudioStore.getState().play.status).toBe('idle');

    const dummyBands = [
      {
        type: 'bell' as const,
        freq: 2000,
        gainDb: 3,
        q: 1,
        slope: 12 as const,
        channel: 'all' as const,
        enabled: true,
      },
    ];
    expect(sendEqBands(1, dummyBands, 'set')).toBeNull();
    addEqNode(dummyBands);
    expect(SPECTRUM_POINTER.down({ altKey: false }, 100, 100)).toBe(false);
    SPECTRUM_POINTER.move({ altKey: false }, 120, 90);
    SPECTRUM_POINTER.up(null, 120, 90, false);
    SPECTRUM_POINTER.doubleClick(100, 100);
    expect(SPECTRUM_POINTER.wheel(-100, 100, 100)).toBe(false);
    expect(SPECTRUM_POINTER.contextMenu(100, 100, 100, 100)).toBe(false);

    expect(useAudioStore.getState().eqLocal).toBeNull();
    expect(useAudioStore.getState().eqBand).toBeNull();
    expect(stepEdit).not.toHaveBeenCalled();

    // 完了後に解除される
    await act(async () => {
      resolveScan({
        type: 'noChange',
        status: makeStatus(),
        notices: [],
      });
      await promise;
    });
    expect(spectrumBtn).toBeEnabled();
    expect(playBtn).toBeEnabled();

    // ドラッグ中（rt.dragging）は autoTrimSilence を開始しない
    vi.mocked(autoTrimAudioSilenceEdit).mockClear();
    setAudioDragging(true);
    try {
      expect(await autoTrimSilence()).toBeNull();
      expect(autoTrimAudioSilenceEdit).not.toHaveBeenCalled();
      expect(useEditorStore.getState().mlBusy).toBe(false);
    } finally {
      setAudioDragging(false);
    }
  });
});
