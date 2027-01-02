/**
 * 音声のアダプタと状態（M13 の段 6）をダミーの IPC・ダミーの WebAudio・ダミーの取得で試す。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import {
  type EditAudioView,
  type EditStatusDto,
  type EditStepResultDto,
  measureEdit,
  openEdit,
  stepEdit,
  viewEdit,
} from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import { IpcError } from '../../../ipc/result';
import { editDynUrl, editInputPcmUrl, editPcmUrl } from '../../../ipc/media';
import { ContextPool } from '../../../lib/assetAudio';
import { useNoticeStore } from '../../../stores/noticeStore';
import { fakeFactory } from '../../../test/fakeAudio';
import { type AudioRuntime, setAudioRuntimeForTest } from '../../asset/audioRuntime';
import { playerController } from '../../player/playerActions';
import { usePlayerStore } from '../../player/playerStore';
import {
  closeEditor,
  editorUndo,
  openEditorAs,
  pushEditorSteps,
  selectAdjacent,
  selectNode,
  useEditorStore,
} from '../editorStore';
import {
  AUDIO_ADAPTER,
  audioController,
  dynamicsNode,
  editSidechain,
  endSidechainEdit,
  eqTargetParams,
  audioPlayer,
  type AudioViewSummary,
  MEASURE_RETRY_MS,
  overlayOf,
  setAudioDragging,
  setAudioFace,
  setAudioIoForTest,
  setAudioLocal,
  setCursor,
  setEqBand,
  setSelection,
  setSpectrumSettings,
  setSpectrogramSettings,
  setSpectroPort,
  loadSpectroSettings,
  spectrogramController,
  spectrumController,
  toggleBypass,
  toggleLoudnessMatch,
  toggleSolo,
  setSoloHeld,
  loadSpectrumSettings,
  usableChannel,
  subscribeDynamics,
  toggleAB,
  toggleLoopAudition,
  togglePlay,
  useAudioStore,
} from './audioStore';
import { ANCHOR_STEP } from './dynFeed';
import {
  clearLoop,
  selectAudioTool,
  selectionToLoop,
  setInOut,
  setLoop as setLoopFromField,
} from './audioTools';
import { CHUNK, FAIL_RETRY_MS } from './pcmChunks';
import type { EqBand } from './eqModel';
import { SPECTRUM_POINTER } from './spectrumPointer';
import { useMenuStore } from '../../../components/Menu/menuStore';
import { parseEditDynTile } from './dynTiles';
import {
  audioView,
  type AudioViewOver,
  dynamicsInfo,
  dynTileBytes,
  fakeFetch,
  pcmBytes,
} from './testAudioView';
import { WAVE_IDLE_MS } from './waveController';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  closeEdit: vi.fn(async () => null),
  discardEditDraft: vi.fn(async () => true),
  measureEdit: vi.fn(),
  snapEdit: vi.fn(),
}));
vi.mock('../../player/playerActions', () => ({ playerController: vi.fn() }));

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
  title: 'loop.wav',
  pixelArt: false,
} as unknown as ItemSummaryDto;

function status(over: Partial<EditStatusDto> = {}): EditStatusDto {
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

function view(over: AudioViewOver = {}): EditAudioView {
  return audioView({
    frames: TOTAL,
    valid: [{ start: 0, end: TOTAL }],
    changed: { type: 'spans', spans: [] },
    ...over,
    peaks: { frames: TOTAL, changed: { type: 'spans', spans: [] }, ...over.peaks },
  });
}

function result(v: EditAudioView, over: Partial<EditStepResultDto> = {}): EditStepResultDto {
  return {
    status: status({ rev: v.rev, head: v.rev }),
    created: [],
    rejected: null,
    doc: { base: 1, order: [], nodes: [], outputs: null },
    view: { type: 'shown', view: v },
    notices: [],
    selection: null,
    ...over,
  };
}

function opened(v: EditAudioView) {
  return {
    session: S,
    itemId: ITEM.id,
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
    result: { ...result(v), doc: { base: null, order: [], nodes: [], outputs: null } },
  } as unknown as Awaited<ReturnType<typeof openEdit>>;
}

let io: ReturnType<typeof fakeFetch>;
let factory: ReturnType<typeof fakeFactory>;
let runtime: {
  audition: { stop: ReturnType<typeof vi.fn>; playing: boolean };
  sfx: { stop: ReturnType<typeof vi.fn> };
  pool: ContextPool;
};
const pause = vi.fn();

async function flush(ms = 0): Promise<void> {
  await vi.advanceTimersByTimeAsync(ms);
}

async function open(first: EditAudioView = view(), again: EditAudioView = first): Promise<void> {
  vi.mocked(openEdit).mockResolvedValueOnce(opened(first));
  vi.mocked(viewEdit).mockImplementation(async () => result(again));
  await openEditorAs(AUDIO_ADAPTER, ITEM);
  await flush();
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.mocked(openEdit).mockReset();
  vi.mocked(stepEdit).mockReset();
  vi.mocked(viewEdit).mockReset();
  vi.mocked(measureEdit).mockReset();
  vi.mocked(measureEdit).mockImplementation(async () => ({ type: 'idle' }));
  pause.mockReset();
  vi.mocked(playerController).mockReturnValue({ pause } as never);
  io = fakeFetch();
  setAudioIoForTest({ fetch: io.fetch, draw: () => undefined });
  factory = fakeFactory();
  runtime = {
    pool: new ContextPool(factory.create, 3),
    audition: { stop: vi.fn(), playing: false },
    sfx: { stop: vi.fn() },
  };
  setAudioRuntimeForTest(runtime as unknown as AudioRuntime);
  usePlayerStore.setState({
    active: false,
    snapshot: { ...usePlayerStore.getState().snapshot, playing: false },
  });
  useNoticeStore.setState({ message: null });
  // 音量を合わせて聞くはアプリを開いている間保持する：テストごとに戻す
  useAudioStore.setState({ matchOn: false });
});

afterEach(async () => {
  await closeEditor();
  setAudioIoForTest({});
  setAudioRuntimeForTest(null);
  vi.useRealTimers();
});

describe('音声のアダプタ', () => {
  it('開く：空の spans で要求し、元の形・表示の要約を受け、開いたら見ている区間で再要求する', async () => {
    await open();
    expect(openEdit).toHaveBeenCalledWith(
      ITEM.id,
      { type: 'audio', visible: null, spans: [], interacting: false, focus: null, work: false },
      null,
    );
    const s = useAudioStore.getState();
    expect(s.source?.rate).toBe(48_000);
    expect(s.view?.frames).toBe(TOTAL);
    expect(audioController()?.total).toBe(TOTAL);
    expect(viewEdit).toHaveBeenCalledWith(
      S,
      expect.objectContaining({ type: 'audio', visible: { start: 0, end: TOTAL }, work: false }),
    );
  });

  it('編集操作の結果の changed に掛かる PCM を捨てる', async () => {
    await open();
    const c = audioController();
    if (!c) throw new Error('面がない');
    for (const i of [0, 1]) {
      c.pcm.put(i, { rev: 1, start: i * CHUNK, frames: 1, planes: [new Float32Array(1)] });
    }
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result(view({ rev: 2, changed: { type: 'spans', spans: [{ start: 0, end: 10 }] } })),
    );
    pushEditorSteps([{ type: 'undo' }]);
    await flush();
    expect(c.pcm.has(0)).toBe(false);
    expect(c.pcm.has(1)).toBe(true);
  });

  it('バックグラウンド処理が残っていれば、操作が止まって 150 ms で work: true を要求する（ドラッグの間は要求しない）', async () => {
    const busy = view({ work: true, peaks: { pending: true } });
    await open(busy, busy);
    vi.mocked(viewEdit).mockClear();
    setAudioDragging(true);
    await flush(WAVE_IDLE_MS * 3);
    expect(viewEdit).not.toHaveBeenCalled();
    setAudioDragging(false);
    await flush(WAVE_IDLE_MS);
    expect(viewEdit).toHaveBeenCalledWith(S, expect.objectContaining({ work: true }));
    // 処理が終われば再要求は止まる
    vi.mocked(viewEdit).mockImplementation(async () => result(view({ work: false })));
    await flush(WAVE_IDLE_MS);
    vi.mocked(viewEdit).mockClear();
    await flush(WAVE_IDLE_MS * 3);
    expect(viewEdit).not.toHaveBeenCalled();
  });

  describe('バックグラウンドの要求の連鎖', () => {
    const busy = () => view({ work: true, peaks: { pending: true } });

    /** 応答を後から返す edit_view（届いた順に `answer` で返す）。 */
    function deferredViews() {
      const waiting: ((r: EditStepResultDto) => void)[] = [];
      vi.mocked(viewEdit).mockImplementation(
        () => new Promise<EditStepResultDto>((resolve) => waiting.push(resolve)),
      );
      return {
        answer: async (v: EditAudioView) => {
          waiting.shift()?.(result(v));
          await flush();
        },
      };
    }

    it('処理が残っている間は、応答が届くたびに次を要求する（操作が止まって 150 ms の最初のあとは待たない）', async () => {
      await open(busy(), busy());
      vi.mocked(viewEdit).mockClear();
      let left = 3;
      vi.mocked(viewEdit).mockImplementation(async () => result(left-- > 0 ? busy() : view()));
      await flush(WAVE_IDLE_MS - 1);
      expect(viewEdit).not.toHaveBeenCalled();
      await flush(1);
      await flush(10);
      // 3 回の処理の応答のたびに続け、処理のない応答で止まる
      expect(viewEdit).toHaveBeenCalledTimes(4);
      for (const [, vp] of vi.mocked(viewEdit).mock.calls) {
        expect(vp).toMatchObject({ type: 'audio', work: true });
      }
      await flush(WAVE_IDLE_MS * 3);
      expect(viewEdit).toHaveBeenCalledTimes(4);
    });

    it('進まない応答（workStalled）では続けて要求せず、待ってから再要求する。進めば連鎖に戻る', async () => {
      const stuck = () => view({ work: true, workStalled: true, peaks: { pending: true } });
      await open(busy(), busy());
      vi.mocked(viewEdit).mockClear();
      const replies = [stuck(), stuck(), busy(), view()];
      vi.mocked(viewEdit).mockImplementation(async () => result(replies.shift() ?? view()));
      await flush(WAVE_IDLE_MS);
      await flush(WAVE_IDLE_MS - 1);
      expect(viewEdit).toHaveBeenCalledTimes(1);
      await flush(1);
      expect(viewEdit).toHaveBeenCalledTimes(2);
      await flush(FAIL_RETRY_MS - 1);
      expect(viewEdit).toHaveBeenCalledTimes(2);
      await flush(1);
      await flush(10);
      // 進んだ応答で連鎖に戻り、処理のない応答で止まる
      expect(viewEdit).toHaveBeenCalledTimes(4);
      await flush(FAIL_RETRY_MS * 3);
      expect(viewEdit).toHaveBeenCalledTimes(4);
    });

    it('同時に 2 本送らない：応答が届くまで次を要求しない', async () => {
      await open(busy(), busy());
      vi.mocked(viewEdit).mockClear();
      const io = deferredViews();
      await flush(WAVE_IDLE_MS);
      expect(viewEdit).toHaveBeenCalledTimes(1);
      await flush(WAVE_IDLE_MS * 5);
      expect(viewEdit).toHaveBeenCalledTimes(1);
      await io.answer(busy());
      await flush(5);
      expect(viewEdit).toHaveBeenCalledTimes(2);
      await flush(WAVE_IDLE_MS * 5);
      expect(viewEdit).toHaveBeenCalledTimes(2);
    });

    it('編集操作が来たらそちらを先に送って連鎖をやめ、操作が止まって 150 ms から始め直す', async () => {
      await open(busy(), busy());
      vi.mocked(viewEdit).mockClear();
      const io = deferredViews();
      await flush(WAVE_IDLE_MS);
      expect(viewEdit).toHaveBeenCalledTimes(1);
      // 要求の応答を待つ間に編集操作が来た（ためて、応答のあとに送る）
      vi.mocked(stepEdit).mockImplementation(async () => result(busy()));
      pushEditorSteps([{ type: 'undo' }]);
      expect(stepEdit).not.toHaveBeenCalled();
      await io.answer(busy());
      await flush(5);
      expect(stepEdit).toHaveBeenCalledTimes(1);
      expect(stepEdit).toHaveBeenCalledWith(
        S,
        [{ type: 'undo' }],
        expect.objectContaining({ work: false }),
      );
      expect(viewEdit).toHaveBeenCalledTimes(1);
      await flush(WAVE_IDLE_MS - 10);
      expect(viewEdit).toHaveBeenCalledTimes(1);
      await flush(10);
      expect(viewEdit).toHaveBeenCalledTimes(2);
      expect(viewEdit).toHaveBeenLastCalledWith(S, expect.objectContaining({ work: true }));
    });

    it('閉じたら止まる', async () => {
      await open(busy(), busy());
      vi.mocked(viewEdit).mockClear();
      await flush(WAVE_IDLE_MS + 5);
      const n = vi.mocked(viewEdit).mock.calls.length;
      expect(n).toBeGreaterThan(1);
      await closeEditor();
      await flush(WAVE_IDLE_MS * 3);
      expect(viewEdit).toHaveBeenCalledTimes(n);
    });
  });

  it('ストリーミング求解の間の表示（ヘッドより古い。M17 段 3）では、手元の値を捨てず・計測を要求しない。解き終えた表示で捨てる', async () => {
    vi.mocked(measureEdit).mockClear();
    await open();
    const asked = vi.mocked(measureEdit).mock.calls.length;
    setAudioLocal({ fadeIn: 1234 });
    const stale = view({ rev: 1, samplesId: 'ffeeddccbbaa9988', solving: 0.2, work: true });
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result(stale, { status: status({ rev: 2, head: 2 }) }),
    );
    pushEditorSteps([{ type: 'undo' }]);
    await flush();
    expect(useAudioStore.getState().local).toEqual({ fadeIn: 1234 });
    expect(useAudioStore.getState().view?.solving).toBe(0.2);
    expect(vi.mocked(measureEdit).mock.calls.length).toBe(asked);
    vi.mocked(stepEdit).mockResolvedValueOnce(result(view({ rev: 2, solving: null })));
    pushEditorSteps([{ type: 'redo' }]);
    await flush();
    expect(useAudioStore.getState().local).toBeNull();
    expect(useAudioStore.getState().view?.solving).toBeNull();
  });

  it('拒否された編集操作のあとは、ドラッグの手元の値をやめて文書の値を出す', async () => {
    await open();
    setAudioLocal({ fadeIn: 1234 });
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result(view(), {
        rejected: {
          index: 0,
          problem: { code: 'Invalid', message: '写像できません', issues: [] },
        },
      }),
    );
    pushEditorSteps([{ type: 'undo' }]);
    await flush();
    expect(useAudioStore.getState().local).toBeNull();
  });

  it('ラウドネス：仮でない結果で今の出力を計測していなければ 1 回だけ要求し、届いた値を出す（仮の結果では要求しない）', async () => {
    vi.mocked(measureEdit).mockImplementation(async () => ({
      type: 'ready',
      samplesId: '00112233aabbccdd',
      loudness: {
        loudness: -14.2,
        loudnessReason: null,
        loudnessRange: 6.1,
        truePeak: -1,
        samplePeak: -1.2,
      },
    }));
    await open();
    expect(measureEdit).toHaveBeenCalledTimes(1);
    expect(useAudioStore.getState()).toMatchObject({
      loudness: { type: 'ready' },
      loudnessFresh: true,
    });
    // 仮の結果（ドラッグの途中）：出力が変わっても要求しない
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result(view({ rev: 2, samplesId: 'ffff' }), {
        status: status({ rev: 2, provisional: true }),
      }),
    );
    pushEditorSteps([{ type: 'preview', edit: { type: 'setEnabled', node: 1, enabled: false } }]);
    await flush();
    expect(measureEdit).toHaveBeenCalledTimes(1);
    expect(useAudioStore.getState().loudnessFresh).toBe(false);
  });

  const READY = (samplesId: string, loudness = -14.2) =>
    ({
      type: 'ready',
      samplesId,
      loudness: {
        loudness,
        loudnessReason: null,
        loudnessRange: 6.1,
        truePeak: -1,
        samplePeak: -1.2,
      },
    }) as const;
  const ID = '00112233aabbccdd';

  it('音量を合わせて聞く（M17 段 6）：初めて押したら元を 1 回だけ計測し、大きいほう（編集後）を下げる。押した状態は閉じても保持する', async () => {
    vi.mocked(measureEdit).mockImplementation(async (_s, target) =>
      target === 'input' ? READY('aaaa000000000000', -20) : READY(ID, -14),
    );
    await open();
    expect(useAudioStore.getState().matchInfo).toBeNull();
    toggleLoudnessMatch();
    await flush();
    const asked = vi.mocked(measureEdit).mock.calls.filter((c) => c[1] === 'input');
    expect(asked).toHaveLength(1);
    expect(useAudioStore.getState().matchInfo).toEqual({
      source: 0,
      edited: -6,
      bypassing: false,
      pending: false,
      unmeasured: false,
    });
    // 次の表示が届いても元を再要求しない
    vi.mocked(stepEdit).mockResolvedValueOnce(result(view({ rev: 2 })));
    pushEditorSteps([{ type: 'seal' }]);
    await flush();
    expect(vi.mocked(measureEdit).mock.calls.filter((c) => c[1] === 'input')).toHaveLength(1);
    // やめると合わせない
    toggleLoudnessMatch();
    expect(useAudioStore.getState().matchInfo).toBeNull();
    toggleLoudnessMatch();
    await closeEditor();
    expect(useAudioStore.getState().matchOn).toBe(true);
  });

  it('ラウドネス：一時的なエラー（Busy）は確かな失敗として保持せず、あとで再要求する', async () => {
    vi.mocked(measureEdit).mockRejectedValue(
      new IpcError({ code: 'Busy', message: '一括が使っています' }),
    );
    await open();
    const c0 = vi.mocked(measureEdit).mock.calls.length;
    expect(c0).toBeGreaterThanOrEqual(1);
    expect(useAudioStore.getState().loudness.type).not.toBe('failed');
    expect(useAudioStore.getState().loudnessFresh).toBe(false);
    // 同じ出力の仮でない結果が届いたら再要求する
    vi.mocked(stepEdit).mockResolvedValueOnce(result(view()));
    pushEditorSteps([{ type: 'seal' }]);
    await flush();
    expect(measureEdit).toHaveBeenCalledTimes(c0 + 1);
    expect(useAudioStore.getState().loudness.type).not.toBe('failed');
    // 何も届かなくても、少し待って再要求する
    vi.mocked(measureEdit).mockImplementation(async () => READY(ID));
    await flush(MEASURE_RETRY_MS);
    expect(vi.mocked(measureEdit).mock.calls.length).toBeGreaterThanOrEqual(c0 + 2);
    expect(useAudioStore.getState()).toMatchObject({
      loudness: { type: 'ready' },
      loudnessFresh: true,
    });
    // 確かなエラーは失敗として出す
    vi.mocked(measureEdit).mockRejectedValueOnce(
      new IpcError({ code: 'TooLarge', message: '大きすぎます' }),
    );
    vi.mocked(stepEdit).mockResolvedValueOnce(result(view({ rev: 2, samplesId: 'eeee' })));
    pushEditorSteps([{ type: 'seal' }]);
    await flush();
    expect(useAudioStore.getState()).toMatchObject({
      loudness: { type: 'failed', samplesId: 'eeee' },
      loudnessFresh: true,
    });
  });

  it('ラウドネス：計測している間（Measuring）は前の値を残して「古い」フラグを付け、Ready が届いたら替える', async () => {
    vi.mocked(measureEdit).mockImplementation(async () => READY(ID));
    await open();
    expect(useAudioStore.getState().loudness).toEqual(READY(ID));
    // 出力が変わって計測し始めた
    vi.mocked(measureEdit).mockImplementation(async () => ({
      type: 'measuring',
      samplesId: 'ffff',
      progress: 0,
    }));
    vi.mocked(stepEdit).mockResolvedValueOnce(result(view({ rev: 2, samplesId: 'ffff' })));
    pushEditorSteps([{ type: 'seal' }]);
    await flush();
    expect(useAudioStore.getState().loudness).toEqual(READY(ID));
    expect(useAudioStore.getState().loudnessFresh).toBe(false);
    // 表示の結果の Measuring でも前の値のまま
    vi.mocked(viewEdit).mockImplementation(async () =>
      result(
        view({
          rev: 2,
          samplesId: 'ffff',
          loudness: { type: 'measuring', samplesId: 'ffff', progress: 0.5 },
        }),
      ),
    );
    await flush(WAVE_IDLE_MS);
    expect(useAudioStore.getState().loudness).toEqual(READY(ID));
    expect(useAudioStore.getState().loudnessFresh).toBe(false);
    // 計測し終えた
    vi.mocked(viewEdit).mockImplementation(async () =>
      result(view({ rev: 2, samplesId: 'ffff', loudness: READY('ffff', -20) })),
    );
    await flush(WAVE_IDLE_MS);
    expect(useAudioStore.getState().loudness).toEqual(READY('ffff', -20));
    expect(useAudioStore.getState().loudnessFresh).toBe(true);
  });

  it('ラウドネス：長い音声で計測し始めたら（Measuring）、表示の work が偽でも work: true で要求し続けて計測を進める', async () => {
    vi.mocked(measureEdit).mockImplementation(async () => ({
      type: 'measuring',
      samplesId: ID,
      progress: 0,
    }));
    // 範囲の小さい編集操作の応答：peaks.pending も work も偽、loudness は Idle
    await open();
    vi.mocked(viewEdit).mockClear();
    vi.mocked(viewEdit).mockImplementation(async () =>
      result(view({ loudness: { type: 'measuring', samplesId: ID, progress: 0.3 } })),
    );
    await flush(WAVE_IDLE_MS);
    expect(viewEdit).toHaveBeenCalledWith(S, expect.objectContaining({ work: true }));
    const n = vi.mocked(viewEdit).mock.calls.length;
    await flush(WAVE_IDLE_MS);
    expect(vi.mocked(viewEdit).mock.calls.length).toBeGreaterThan(n);
    // 計測し終えたら再要求は止まる
    vi.mocked(viewEdit).mockImplementation(async () => result(view({ loudness: READY(ID) })));
    await flush(WAVE_IDLE_MS);
    vi.mocked(viewEdit).mockClear();
    await flush(WAVE_IDLE_MS * 3);
    expect(viewEdit).not.toHaveBeenCalled();
    expect(useAudioStore.getState()).toMatchObject({ loudness: READY(ID), loudnessFresh: true });
  });

  it('ラウドネス：計測している途中に仮の編集操作が入り、戻った表示が計測していなければ（Idle）、再要求する', async () => {
    vi.mocked(measureEdit).mockImplementation(async () => ({
      type: 'measuring',
      samplesId: ID,
      progress: 0,
    }));
    await open();
    expect(measureEdit).toHaveBeenCalledTimes(1);
    // ドラッグの途中（仮の出力）
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result(view({ rev: 2, samplesId: 'ffff' }), {
        status: status({ rev: 2, provisional: true }),
      }),
    );
    pushEditorSteps([{ type: 'preview', edit: { type: 'setEnabled', node: 1, enabled: false } }]);
    await flush();
    // esc で戻った：A の表示は Idle（Rust が途中の計測を捨てた）
    vi.mocked(stepEdit).mockResolvedValueOnce(result(view({ rev: 1 })));
    pushEditorSteps([{ type: 'cancelPreview' }]);
    await flush();
    expect(measureEdit).toHaveBeenCalledTimes(2);
  });

  it('重ねるもの：ループ・カーソル・選択・ドラッグの手元のループを出す', async () => {
    await open(view({ loop: { start: 10, end: 20 } }));
    setSelection({ start: 100, end: 200 });
    const o = overlayOf(useAudioStore.getState());
    expect(o.loop).toEqual({ start: 10, end: 20 });
    expect(o.selection).toEqual({ start: 100, end: 200 });
    setAudioLocal({ loop: { start: 30, end: 40 } });
    expect(overlayOf(useAudioStore.getState()).loop).toEqual({ start: 30, end: 40 });
  });
});

describe('フェードの曲線', () => {
  const fade = (
    id: number,
    enabled: boolean,
    inEnd: number,
    more: { inStart?: number | null; outStart?: number | null; outEnd?: number | null } = {},
  ) => ({
    id,
    op: 'audio.fade',
    enabled,
    inRate: 48_000,
    inFrames: TOTAL,
    inChannels: 2,
    marks: {
      type: 'fade' as const,
      inStart: 0,
      inEnd,
      outStart: null,
      outEnd: null,
      ...more,
    },
  });
  const doc = (nodes: { id: number; enabled: boolean }[]) => ({
    order: nodes.map((n) => n.id),
    nodes: Object.fromEntries(
      nodes.map((n) => [
        n.id,
        {
          id: n.id,
          op: 'audio.fade',
          v: 1,
          enabled: n.enabled,
          inputs: [],
          params: {},
          log: null,
        },
      ]),
    ),
    outputs: [],
  });

  it('外したフェードの曲線は、フェードのツールでそのノードを修正しているときだけ描く（ほかは有効なノードの曲線）', async () => {
    await open(view({ nodes: [fade(1, true, 1000), fade(2, false, 2000)] }));
    useEditorStore.setState({
      doc: doc([
        { id: 1, enabled: true },
        { id: 2, enabled: false },
      ]),
      selected: null,
    });
    // 選択のツール：最後の（外した）フェードではなく、有効なフェードの曲線
    expect(overlayOf(useAudioStore.getState()).fade?.inEnd).toBe(1000);
    // 外したフェードだけ：曲線を描かない
    useEditorStore.setState({ doc: doc([{ id: 2, enabled: false }]) });
    useAudioStore.setState({
      view: {
        ...(useAudioStore.getState().view as AudioViewSummary),
        nodes: [fade(2, false, 2000)],
      },
    });
    expect(overlayOf(useAudioStore.getState()).fade).toBeNull();
    // フェードのツールでそのノードを修正している：出す（ハンドルも）
    useAudioStore.setState({ tool: 'fade' });
    expect(overlayOf(useAudioStore.getState()).fade).toMatchObject({ inEnd: 2000, handles: true });
  });

  it('曲線の見かけの始まり・終わりはマーカーのまま渡す（下流で切られると出力の外・写像できなければ null）。ノードがなければ 0 と出力の長さ', async () => {
    await open(
      view({
        nodes: [
          fade(1, true, 2000, { inStart: -1000, outStart: TOTAL - 500, outEnd: TOTAL + 700 }),
        ],
      }),
    );
    useEditorStore.setState({ doc: doc([{ id: 1, enabled: true }]), selected: null });
    expect(overlayOf(useAudioStore.getState()).fade).toMatchObject({
      inStart: -1000,
      inEnd: 2000,
      outStart: TOTAL - 500,
      outEnd: TOTAL + 700,
    });
    // 写像できない：null のまま（曲線を描かない）。三角の位置は今のまま
    useAudioStore.setState({
      view: {
        ...(useAudioStore.getState().view as AudioViewSummary),
        nodes: [fade(1, true, 2000, { inStart: null, outStart: TOTAL - 500, outEnd: null })],
      },
    });
    expect(overlayOf(useAudioStore.getState()).fade).toMatchObject({
      inStart: null,
      inEnd: 2000,
      outStart: TOTAL - 500,
      outEnd: null,
    });
    // フェードのノードがない（フェードのツールで足す）：末尾に足すので 0 と出力の長さ
    useEditorStore.setState({ doc: doc([]) });
    useAudioStore.setState({
      tool: 'fade',
      view: { ...(useAudioStore.getState().view as AudioViewSummary), nodes: [] },
    });
    setAudioLocal({ fadeIn: 3000 });
    expect(overlayOf(useAudioStore.getState()).fade).toMatchObject({
      inStart: 0,
      inEnd: 3000,
      outStart: TOTAL,
      outEnd: TOTAL,
    });
  });
});

describe('編集中の試聴と排他', () => {
  async function deliver(index: number): Promise<void> {
    const v = useAudioStore.getState().view;
    const url = editPcmUrl(S, v?.rev ?? 1, index * CHUNK, Math.min(TOTAL, (index + 1) * CHUNK));
    io.resolve(url, pcmBytes(index, TOTAL, 2, `kura-edit/1:${v?.samplesId}`));
    await flush();
  }

  it('Space：プレーヤーを一時停止・試聴と効果音を止め、出力の PCM を取って鳴らす（コンテキストに使用中のフラグ）', async () => {
    await open();
    usePlayerStore.setState({
      active: true,
      snapshot: { ...usePlayerStore.getState().snapshot, playing: true },
    });
    togglePlay();
    expect(pause).toHaveBeenCalled();
    expect(runtime.audition.stop).toHaveBeenCalled();
    expect(runtime.sfx.stop).toHaveBeenCalled();
    expect(useAudioStore.getState().play).toEqual({ status: 'playing', mode: 'cursor' });
    expect(runtime.pool.isHeld(48_000)).toBe(true);
    await deliver(0);
    const ctx = factory.contexts[0];
    expect(ctx?.sources.length).toBeGreaterThan(0);
    expect(ctx?.sources[0]?.buffer?.length).toBe(CHUNK);
    expect(ctx?.touched).toEqual([]);
  });

  it('プレーヤーが鳴り始めたら止め、止めた位置を新しいカーソルにする', async () => {
    await open();
    togglePlay();
    await deliver(0);
    const ctx = factory.contexts[0];
    if (!ctx) throw new Error('コンテキストがない');
    ctx.currentTime += 0.5;
    usePlayerStore.setState({
      active: true,
      snapshot: { ...usePlayerStore.getState().snapshot, playing: true },
    });
    expect(audioPlayer()?.playing).toBe(false);
    expect(useAudioStore.getState().play.status).toBe('idle');
    expect(useAudioStore.getState().cursor).toBeGreaterThan(0);
    expect(runtime.pool.isHeld(48_000)).toBe(false);
  });

  it('鳴らしている間にチャンネル数が変わったら（mono を足す・⌘Z で外す）、新しい形で始め直す', async () => {
    await open();
    togglePlay();
    await deliver(0);
    const ctx = factory.contexts[0];
    if (!ctx) throw new Error('コンテキストがない');
    ctx.currentTime += 0.2;
    // mono を足した結果：rate・frames は同じで channels だけ 1
    const mono = view({ rev: 2, channels: 1, samplesId: 'aaaa', changed: { type: 'all' } });
    vi.mocked(stepEdit).mockResolvedValueOnce(result(mono));
    pushEditorSteps([{ type: 'undo' }]);
    await flush();
    const before = ctx.sources.length;
    io.resolve(editPcmUrl(S, 2, 0, CHUNK), pcmBytes(0, TOTAL, 1, 'kura-edit/1:aaaa'));
    await flush();
    expect(ctx.sources.length).toBeGreaterThan(before);
    expect(ctx.buffers.at(-1)?.numberOfChannels).toBe(1);
    expect(audioPlayer()?.playing).toBe(true);
    // ⌘Z で外した結果：channels 2
    ctx.currentTime += 0.2;
    const stereo = view({ rev: 3, channels: 2, samplesId: 'bbbb', changed: { type: 'all' } });
    vi.mocked(stepEdit).mockResolvedValueOnce(result(stereo));
    editorUndo();
    await flush();
    const n = ctx.sources.length;
    io.resolve(editPcmUrl(S, 3, 0, CHUNK), pcmBytes(0, TOTAL, 2, 'kura-edit/1:bbbb'));
    await flush();
    expect(ctx.sources.length).toBeGreaterThan(n);
    expect(ctx.buffers.at(-1)?.numberOfChannels).toBe(2);
    // 鳴り終えたら止まる（無音のまま「再生中」で固まらない）
    io.resolve(editPcmUrl(S, 3, CHUNK, TOTAL), pcmBytes(1, TOTAL, 2, 'kura-edit/1:bbbb'));
    await flush();
    ctx.currentTime += 3;
    audioPlayer()?.tick();
    expect(audioPlayer()?.playing).toBe(false);
    expect(useAudioStore.getState().play.status).toBe('idle');
  });

  it('形が変わって始め直せない（3 kHz 未満・写像できない）ときは止めて通知し、先読みの区間を外す', async () => {
    await open();
    togglePlay();
    await deliver(0);
    const c = audioController();
    const ctx = factory.contexts[0];
    if (!c || !ctx) throw new Error('面・コンテキストがない');
    expect(c.viewport().spans.length).toBeGreaterThan(0);
    ctx.currentTime += 0.2;
    // 打っている途中の 2205 Hz の結果
    const low = view({
      rev: 2,
      rate: 2205,
      frames: 4410,
      valid: [{ start: 0, end: 4410 }],
      changed: { type: 'all' },
      sourceMap: [{ outStart: 0, outEnd: 4410, inStart: 0, inRate: 48_000, outRate: 2205 }],
    });
    vi.mocked(stepEdit).mockResolvedValueOnce(result(low));
    pushEditorSteps([{ type: 'undo' }]);
    await flush();
    expect(audioPlayer()?.playing).toBe(false);
    expect(useAudioStore.getState().play.status).toBe('idle');
    expect(useNoticeStore.getState().message).toBe(ja.editor.audio.rateUnsupported('2205'));
    expect(c.viewport().spans).toEqual([]);
    // Space で鳴らし始められる（止まった状態から）
    vi.mocked(stepEdit).mockResolvedValueOnce(result(view({ rev: 3, changed: { type: 'all' } })));
    pushEditorSteps([{ type: 'undo' }]);
    await flush();
    togglePlay();
    expect(audioPlayer()?.playing).toBe(true);
    // 先頭を切り詰めて今の位置を写像できない：止めて先読みの区間を外す
    await deliver(0);
    ctx.currentTime += 0.5;
    const cut = view({
      rev: 4,
      frames: 48_000,
      valid: [{ start: 0, end: 48_000 }],
      changed: { type: 'all' },
      sourceMap: [
        { outStart: 0, outEnd: 48_000, inStart: 48_000, inRate: 48_000, outRate: 48_000 },
      ],
    });
    vi.mocked(stepEdit).mockResolvedValueOnce(result(cut));
    pushEditorSteps([{ type: 'undo' }]);
    await flush();
    expect(audioPlayer()?.playing).toBe(false);
    expect(useAudioStore.getState().play.status).toBe('idle');
    expect(c.viewport().spans).toEqual([]);
  });

  it('ループの試聴は、欄・I/O・［選択をループにする］・⌘Z で替わったループ点に従い、消したら止まる', async () => {
    await open(view({ loop: { start: 1000, end: 2000 } }));
    toggleLoopAudition();
    const player = audioPlayer();
    expect(player?.loop).toEqual({ start: 1000, end: 2000 });
    expect(useAudioStore.getState().play).toEqual({ status: 'playing', mode: 'loop' });
    const answer = async (
      action: () => void,
      loop: { start: number; end: number } | null,
      rev: number,
    ) => {
      vi.mocked(stepEdit).mockResolvedValueOnce(result(view({ rev, loop })));
      action();
      await flush();
    };
    // 時刻の欄（merge）
    await answer(() => setLoopFromField({ start: 3000, end: 4000 }), { start: 3000, end: 4000 }, 2);
    expect(player?.loop).toEqual({ start: 3000, end: 4000 });
    // ⌘Z
    await answer(editorUndo, { start: 5000, end: 6000 }, 3);
    expect(player?.loop).toEqual({ start: 5000, end: 6000 });
    // ［選択をループにする］
    setSelection({ start: 7000, end: 9000 });
    await answer(selectionToLoop, { start: 7000, end: 9000 }, 4);
    expect(player?.loop).toEqual({ start: 7000, end: 9000 });
    // I/O（ループのツール）
    selectAudioTool('loop');
    await answer(() => setInOut('out'), { start: 7000, end: 8000 }, 5);
    expect(player?.loop).toEqual({ start: 7000, end: 8000 });
    expect(player?.playing).toBe(true);
    // ［ループ点を消す］：試聴を止める
    await answer(clearLoop, null, 6);
    expect(player?.playing).toBe(false);
    expect(useAudioStore.getState().play.status).toBe('idle');
  });

  it('ループの試聴：拒否された編集操作のあとは、ドラッグの手元の値をやめて文書のループ点で鳴らす', async () => {
    await open(view({ loop: { start: 1000, end: 2000 } }));
    toggleLoopAudition();
    const player = audioPlayer();
    setAudioLocal({ loop: { start: 1200, end: 1800 } });
    player?.setLoop({ start: 1200, end: 1800 });
    expect(player?.loop).toEqual({ start: 1200, end: 1800 });
    vi.mocked(stepEdit).mockResolvedValueOnce(
      result(view({ loop: { start: 1000, end: 2000 } }), {
        rejected: {
          index: 0,
          problem: { code: 'Invalid', message: '写像できません', issues: [] },
        },
      }),
    );
    pushEditorSteps([{ type: 'commitPreview', mode: 'step' }]);
    await flush();
    expect(player?.loop).toEqual({ start: 1000, end: 2000 });
  });

  it('聞き比べ：写像できない位置で B を押しても替わらない（表示も鳴る音も元のまま）。止まったら鳴らした音で写像する', async () => {
    // 出力は元の [0, 48000) に切り詰めたもの
    const cut = view({
      frames: 48_000,
      valid: [{ start: 0, end: 48_000 }],
      sourceMap: [{ outStart: 0, outEnd: 48_000, inStart: 0, inRate: 48_000, outRate: 48_000 }],
    });
    await open(cut);
    toggleAB();
    expect(useAudioStore.getState().ab).toBe('source');
    setCursor(40_000);
    togglePlay();
    expect(audioPlayer()?.source).toBe('source');
    io.resolve(editInputPcmUrl(S, 0, CHUNK), pcmBytes(0, TOTAL, 2, 'wav-kura-dec/1'));
    io.resolve(editInputPcmUrl(S, CHUNK, TOTAL), pcmBytes(1, TOTAL, 2, 'wav-kura-dec/1'));
    await flush();
    const ctx = factory.contexts[0];
    if (!ctx) throw new Error('コンテキストがない');
    // 元の 66,000 あたり（切り詰めの外）
    ctx.currentTime += 0.55;
    audioPlayer()?.tick();
    expect(audioPlayer()?.position()).toBeGreaterThan(48_000);
    toggleAB();
    expect(useAudioStore.getState().ab).toBe('source');
    expect(audioPlayer()?.source).toBe('source');
    expect(useNoticeStore.getState().message).toBe(ja.editor.audio.abUnavailable);
    // 元の終わりまで鳴ったら、元の位置は出力へ写像できないのでカーソルは動かさない
    ctx.currentTime += 2;
    audioPlayer()?.tick();
    expect(audioPlayer()?.playing).toBe(false);
    expect(useAudioStore.getState().cursor).toBeLessThanOrEqual(48_000);
  });

  it('PCM を取れなかったチャンクは時間をおいて取り直し、続けて 3 回取れなければ止めて通知する', async () => {
    await open();
    togglePlay();
    await deliver(0);
    const url = editPcmUrl(S, 1, CHUNK, TOTAL);
    for (const wait of [1000, 2000]) {
      io.reject(url, new Error('HTTP 503'));
      await flush(wait - 100);
      expect(io.pending()).not.toContain(url);
      await flush(100);
      expect(io.pending()).toContain(url);
      expect(audioPlayer()?.playing).toBe(true);
    }
    io.reject(url, new Error('HTTP 503'));
    await flush();
    expect(audioPlayer()?.playing).toBe(false);
    expect(useAudioStore.getState().play.status).toBe('idle');
    expect(useNoticeStore.getState().message).toBe(
      ja.editor.audio.playFailed(ja.editor.audio.pcmUnavailable),
    );
    expect(audioController()?.viewport().spans).toEqual([]);
  });

  it('選択があれば選択の始めから終わりまで鳴らす', async () => {
    await open();
    setSelection({ start: 1000, end: 2000 });
    togglePlay();
    expect(useAudioStore.getState().play.mode).toBe('selection');
    await deliver(0);
    expect(factory.contexts[0]?.sources[0]?.buffer?.length).toBe(1000);
    // 途中で止めたら止めた位置がカーソル
    togglePlay();
    expect(useAudioStore.getState().play.status).toBe('idle');
    expect(useAudioStore.getState().cursor).toBe(1000);
  });
});

describe('スペクトルの面（M17 段 5）', () => {
  const eqDoc = {
    order: [5, 6],
    nodes: {
      5: { id: 5, op: 'audio.eq', v: 1, enabled: true, params: { bands: [] } },
      6: { id: 6, op: 'audio.gain', v: 1, enabled: true, params: { db: 0 } },
    },
    outputs: [],
  } as never;

  it('スペクトルにすると細い波形のストリップになり、要求に spec（文書の出力の後）が載る。波形に戻すと載らない', async () => {
    await open();
    setAudioFace('spectrum');
    await flush(WAVE_IDLE_MS + 200);
    const last = vi.mocked(viewEdit).mock.calls.at(-1)?.[1];
    expect(last && last.type === 'audio' && last.spec?.map((r) => [r.node, r.side])).toEqual([
      [null, 'output'],
    ]);
    expect(audioController()?.stripMode).toBe(true);
    setAudioFace('wave');
    await flush(WAVE_IDLE_MS + 200);
    expect(audioController()?.stripMode).toBe(false);
    expect(audioController()?.viewport().spec).toBeUndefined();
  });

  it('イコライザをポインタで選んだら・足したらスペクトルへ替わり、↑↓ でたどって通っただけでは替わらない', async () => {
    await open();
    useEditorStore.setState({ doc: eqDoc });
    selectAdjacent(1);
    expect(useEditorStore.getState().selected).toBe(5);
    expect(useAudioStore.getState().face).toBe('wave');
    selectNode(6);
    selectNode(5);
    expect(useAudioStore.getState().face).toBe('spectrum');
    // 見るノードは選んだイコライザ
    expect(spectrumController()?.targetNode).toBe(5);
  });

  it('イコライザを足して選ばれたら（created）スペクトルへ替わる', async () => {
    await open();
    expect(useAudioStore.getState().face).toBe('wave');
    useEditorStore.setState({ doc: eqDoc, selected: 5, selectedBy: 'created' });
    expect(useAudioStore.getState().face).toBe('spectrum');
  });

  it('スペクトルのとき切り詰め・フェード・ループのツールを選ぶと波形に戻る。スペクトルへ替えるとツールは選択に戻る', async () => {
    await open();
    selectAudioTool('fade');
    setAudioFace('spectrum');
    expect(useAudioStore.getState().tool).toBe('select');
    selectAudioTool('loop');
    expect(useAudioStore.getState().face).toBe('wave');
    expect(useAudioStore.getState().tool).toBe('loop');
  });

  it('表示の設定は保持し、選べないチャンネルは和にする', () => {
    setSpectrumSettings({ fall: 40 });
    expect(loadSpectrumSettings().fall).toBe(40);
    setSpectrumSettings({ fall: 20 });
    expect(usableChannel({ type: 'mid' }, 1)).toEqual({ type: 'sum' });
    expect(usableChannel({ type: 'side' }, 2)).toEqual({ type: 'side' });
    expect(usableChannel({ type: 'index', index: 2 }, 2)).toEqual({ type: 'sum' });
  });
});

describe('スペクトログラムの面（M17 段 8）', () => {
  const nodes = [
    {
      id: 5,
      op: 'audio.eq',
      enabled: true,
      inRate: 48_000,
      inFrames: TOTAL,
      inChannels: 2,
      marks: null,
    },
  ];
  const spectro = (over: Partial<NonNullable<EditAudioView['spectro']>> = {}) => ({
    node: null,
    side: 'output' as const,
    portChannels: 2,
    channels: [
      { type: 'index' as const, index: 0 },
      { type: 'index' as const, index: 1 },
    ],
    key: '11'.repeat(16),
    rate: 48_000,
    frames: TOTAL,
    n: 4096,
    hop: 1024,
    bands: 491,
    map: [{ outStart: 0, outEnd: TOTAL, inStart: 0, inRate: 48_000, outRate: 48_000 }],
    level: 0,
    perColumn: 1,
    ready: [],
    pending: true,
    wanted: 4,
    built: 1,
    ...over,
  });
  const lastViewport = () => {
    const vp = vi.mocked(viewEdit).mock.calls.at(-1)?.[1];
    return vp && vp.type === 'audio' ? vp : null;
  };

  it('⌘3 の面にすると要求に spectro（出力・分ける・カーソルのチャンクから）が載り、レーンの内容を描かない。波形に戻すと載らない', async () => {
    await open();
    setCursor(1000);
    setAudioFace('spectrogram');
    await flush(WAVE_IDLE_MS + 200);
    expect(lastViewport()?.spectro).toMatchObject({
      node: null,
      side: 'output',
      channels: { type: 'split' },
      anchor: 0,
    });
    expect(audioController()?.spectrogramMode).toBe(true);
    expect(audioController()?.stripMode).toBe(false);
    expect(lastViewport()?.spec).toBeUndefined();
    setAudioFace('wave');
    await flush(WAVE_IDLE_MS + 200);
    expect(audioController()?.spectrogramMode).toBe(false);
    expect(audioController()?.viewport().spectro).toBeUndefined();
  });

  it('切り詰め・フェード・ループのツールを選ぶと波形に戻る。替えるとツールは選択に戻る。イコライザを選んでも替わらない', async () => {
    await open();
    selectAudioTool('fade');
    setAudioFace('spectrogram');
    expect(useAudioStore.getState().tool).toBe('select');
    // フェードの曲線は出さない
    expect(overlayOf(useAudioStore.getState()).fade).toBeNull();
    useEditorStore.setState({
      doc: {
        order: [5],
        nodes: { 5: { id: 5, op: 'audio.eq', v: 1, enabled: true, params: { bands: [] } } },
        outputs: [],
      } as never,
      selected: 5,
      selectedBy: 'created',
    });
    expect(useAudioStore.getState().face).toBe('spectrogram');
    selectAudioTool('trim');
    expect(useAudioStore.getState().face).toBe('wave');
  });

  it('応答からラベルと左下の様子を出す。見ていたノードが消えたら出力に戻す', async () => {
    const shown = view({ nodes, spectro: spectro() });
    await open(shown, shown);
    setAudioFace('spectrogram');
    await flush(WAVE_IDLE_MS + 200);
    expect(useAudioStore.getState().spectroState).toMatchObject({
      node: null,
      portChannels: 2,
      building: true,
      percent: 25,
    });
    setSpectroPort({ node: 5, side: 'input' });
    await flush(WAVE_IDLE_MS + 200);
    expect(lastViewport()?.spectro).toMatchObject({ node: 5, side: 'input' });
    // ノード 5 が消えた表示
    const gone = view({ rev: 2, nodes: [], spectro: spectro({ node: 5, side: 'input' }) });
    vi.mocked(viewEdit).mockImplementation(async () => result(gone));
    vi.mocked(stepEdit).mockResolvedValueOnce(result(gone));
    pushEditorSteps([{ type: 'undo' }]);
    await flush(WAVE_IDLE_MS + 200);
    expect(useAudioStore.getState().spectroPort).toEqual({ node: null, side: 'output' });
    expect(spectrogramController()?.currentPort).toEqual({ node: null, side: 'output' });
    expect(lastViewport()?.spectro).toMatchObject({ node: null, side: 'output' });
  });

  it('チャンネルと下限は保持し、表示対象は開き直すと出力に戻る。選べないチャンネルは分けるで要求する', async () => {
    setSpectrogramSettings({ channels: { type: 'one', channel: { type: 'mid' } }, floor: -60 });
    expect(loadSpectroSettings()).toEqual({
      channels: { type: 'one', channel: { type: 'mid' } },
      floor: -60,
    });
    const mono = view({ channels: 1, spectro: spectro({ portChannels: 1, channels: [] }) });
    await open(mono, mono);
    setAudioFace('spectrogram');
    await flush(WAVE_IDLE_MS + 200);
    // モノラルでは M を選べない：保持した設定は変えずに、分けるで要求する
    expect(lastViewport()?.spectro?.channels).toEqual({ type: 'split' });
    expect(useAudioStore.getState().spectrogram.channels).toEqual({
      type: 'one',
      channel: { type: 'mid' },
    });
    setSpectroPort({ node: 5, side: 'output' });
    await closeEditor();
    await open();
    expect(useAudioStore.getState().spectroPort).toEqual({ node: null, side: 'output' });
    expect(useAudioStore.getState().spectrogram.floor).toBe(-60);
    setSpectrogramSettings({ channels: { type: 'split' }, floor: -90 });
  });
});

describe('スペクトルの面の点の編集操作（M17 段 5）', () => {
  const band: EqBand = {
    type: 'bell',
    freq: 1_000,
    gainDb: 0,
    q: 1,
    slope: 12,
    channel: 'all',
    enabled: true,
  };
  const eqDoc = (bands: unknown[], extra: Record<number, unknown> = {}, order = [5]) =>
    ({
      order,
      nodes: {
        5: {
          id: 5,
          op: 'audio.eq',
          v: 1,
          enabled: true,
          params: { bands, phase: 'minimum', gainDb: 0 },
        },
        ...extra,
      },
      outputs: [],
    }) as never;

  async function openSpectrum(doc: never) {
    await open();
    useEditorStore.setState({ doc, selected: 5 });
    setAudioFace('spectrum');
    const c = spectrumController();
    if (!c) throw new Error('面がない');
    c.resize(800, 400, 1);
    c.setInsets({ top: 0, left: 0, right: 0, bottom: 0 });
    // 応答を返さない（送った編集操作は手元の値で土台にする）
    vi.mocked(stepEdit).mockImplementation(() => new Promise(() => undefined));
    return c;
  }

  it('点のドラッグ：動いてから preview（操作中）、手元の値で描き、離すと確定。esc でやめると手元の値を捨てる', async () => {
    const c = await openSpectrum(eqDoc([band]));
    const x = c.xOfFreq(1_000);
    const y = c.yOfEqDb(0);
    expect(SPECTRUM_POINTER.down({ altKey: false }, x, y)).toBe(true);
    expect(useAudioStore.getState().eqBand).toBe(0);
    SPECTRUM_POINTER.move({ altKey: false }, x + 1, y);
    await flush();
    expect(stepEdit).not.toHaveBeenCalled();
    SPECTRUM_POINTER.move({ altKey: false }, x + 100, y - 40);
    await flush();
    const steps = vi.mocked(stepEdit).mock.calls[0]?.[1];
    expect(steps?.[0]).toMatchObject({
      type: 'preview',
      edit: { type: 'setParam', node: 5, key: 'bands' },
    });
    expect(vi.mocked(stepEdit).mock.calls[0]?.[2]).toMatchObject({ interacting: true });
    const local = useAudioStore.getState().eqLocal;
    expect(local?.bands[0]?.freq).toBeGreaterThan(1_000);
    expect(local?.bands[0]?.gainDb).toBeGreaterThan(0);
    expect(SPECTRUM_POINTER.cancel()).toBe(true);
    expect(useAudioStore.getState().eqLocal).toBeNull();
  });

  it('ドラッグの間は面もツールも替えない。離したら編集操作の番号つきで手元の値を残し、ドラッグのフラグを下ろす', async () => {
    const c = await openSpectrum(eqDoc([band]));
    const x = c.xOfFreq(1_000);
    const y = c.yOfEqDb(0);
    SPECTRUM_POINTER.down({ altKey: false }, x, y);
    SPECTRUM_POINTER.move({ altKey: false }, x + 100, y - 40);
    await flush();
    setAudioFace('wave');
    expect(useAudioStore.getState().face).toBe('spectrum');
    selectAudioTool('fade');
    expect(useAudioStore.getState()).toMatchObject({ face: 'spectrum', tool: 'select' });
    SPECTRUM_POINTER.up(null, x + 100, y - 40, false);
    expect(SPECTRUM_POINTER.dragging).toBe(false);
    const local = useAudioStore.getState().eqLocal;
    expect(local?.ticket).not.toBeNull();
    expect(local?.bands[0]?.freq).toBeGreaterThan(1_000);
    // 離したあとは替えられる
    setAudioFace('wave');
    expect(useAudioStore.getState().face).toBe('wave');
  });

  it('見るイコライザが替わったら、選んだバンドを外す', async () => {
    await openSpectrum(
      eqDoc(
        [band, band],
        {
          6: {
            id: 6,
            op: 'audio.eq',
            v: 1,
            enabled: true,
            params: { bands: [band, band], phase: 'minimum', gainDb: 0 },
          },
        },
        [5, 6],
      ),
    );
    setEqBand(1);
    expect(useAudioStore.getState().eqBand).toBe(1);
    selectNode(6);
    expect(useAudioStore.getState().eqBand).toBeNull();
  });

  it('一時的に外して聞く（M17 段 6）：面のイコライザを外す要求をすぐ載せ、編集操作は送らない。もう一度・面を替えるとやめる', async () => {
    await openSpectrum(eqDoc([band]));
    // 表示の応答は文書を変えない（差分の並びを今のまま）
    vi.mocked(viewEdit).mockImplementation(async () =>
      result(view(), { doc: { base: 1, order: [5], nodes: [], outputs: null } }),
    );
    vi.mocked(viewEdit).mockClear();
    toggleBypass();
    expect(useAudioStore.getState().bypass).toBe(5);
    await flush();
    const asked = vi.mocked(viewEdit).mock.calls.at(-1)?.[1];
    expect(asked?.type === 'audio' && asked.audition).toEqual({ bypass: 5, spans: [] });
    expect(stepEdit).not.toHaveBeenCalled();
    toggleBypass();
    expect(useAudioStore.getState().bypass).toBeNull();
    await flush();
    const plain = vi.mocked(viewEdit).mock.calls.at(-1)?.[1];
    expect(plain?.type === 'audio' && plain.audition).toBeFalsy();
    toggleBypass();
    setAudioFace('wave');
    expect(useAudioStore.getState().bypass).toBeNull();
    // 波形のときは外せない
    toggleBypass();
    expect(useAudioStore.getState().bypass).toBeNull();
  });

  it('外して聞いているノードが外せない（Rust が unavailable を返した）ならやめて通知する。見るイコライザが替わってもやめる', async () => {
    await openSpectrum(
      eqDoc(
        [band],
        {
          6: {
            id: 6,
            op: 'audio.eq',
            v: 1,
            enabled: true,
            params: { bands: [band], phase: 'minimum', gainDb: 0 },
          },
        },
        [5, 6],
      ),
    );
    // 表示の応答は文書を変えない（差分の並びを今のまま）
    const keep = { doc: { base: 1, order: [5, 6], nodes: [], outputs: null } };
    vi.mocked(viewEdit).mockImplementation(async () => result(view(), keep));
    toggleBypass();
    expect(useAudioStore.getState().bypass).toBe(5);
    useAudioStore.setState({ eqBand: 0 });
    selectNode(6);
    // 外すのをやめ、選んだバンドも外す（ほかのイコライザのバンドを動かさない）
    expect(useAudioStore.getState().bypass).toBeNull();
    expect(useAudioStore.getState().eqBand).toBeNull();
    vi.mocked(viewEdit).mockImplementation(async () =>
      result(
        view({
          audition: {
            node: 6,
            phase: { type: 'unavailable' },
            valid: [],
            loudness: { type: 'idle' },
          },
        }),
        keep,
      ),
    );
    toggleBypass();
    expect(useAudioStore.getState().bypass).toBe(6);
    await flush(WAVE_IDLE_MS + 200);
    expect(useAudioStore.getState().bypass).toBeNull();
    expect(useNoticeStore.getState().message).toBe(ja.editor.audio.bypassUnavailable);
  });

  it('ソロ（M17 段 6）：押してある・Q の間、選んだバンドの帯域を再生に渡す（手元の値に付いて行く）。チルト・選びを外す・面を替えると切る', async () => {
    await openSpectrum(eqDoc([band, { ...band, type: 'lowShelf', freq: 200 }]));
    const player = audioPlayer();
    if (!player) throw new Error('再生がない');
    useAudioStore.setState({ eqBand: 0 });
    toggleSolo();
    expect(player.soloing).toEqual({ freq: 1_000, q: 1 });
    // 手元の値（ドラッグ）に付いて行く
    useAudioStore.setState({
      eqLocal: { node: 5, bands: [{ ...band, freq: 1_500 }, band], ticket: null },
    });
    expect(player.soloing?.freq).toBe(1_500);
    useAudioStore.setState({ eqLocal: null, eqBand: 1 });
    expect(player.soloing?.freq).toBe(200);
    // 選びを外すと［ソロで聞く］を切る
    useAudioStore.setState({ eqBand: null });
    expect(player.soloing).toBeNull();
    expect(useAudioStore.getState().soloOn).toBe(false);
    // Q を押している間だけ
    useAudioStore.setState({ eqBand: 0 });
    setSoloHeld(true);
    expect(player.soloing?.freq).toBe(1_000);
    setSoloHeld(false);
    expect(player.soloing).toBeNull();
    // チルトはソロなし（押してあっても切る）
    useAudioStore.setState({
      eqLocal: { node: 5, bands: [{ ...band, type: 'tilt' }], ticket: null },
    });
    toggleSolo();
    expect(player.soloing).toBeNull();
    expect(useAudioStore.getState().soloOn).toBe(false);
    // 面を替えると切る
    useAudioStore.setState({ eqLocal: null });
    toggleSolo();
    expect(player.soloing).not.toBeNull();
    setAudioFace('wave');
    expect(player.soloing).toBeNull();
    expect(useAudioStore.getState().soloOn).toBe(false);
  });

  it('選んだ点の上のホイールで Q（応答の前に続けても前の編集操作を土台にする）。点の外では編集操作にしない', async () => {
    const c = await openSpectrum(eqDoc([band]));
    useAudioStore.setState({ eqBand: 0 });
    const x = c.xOfFreq(1_000);
    const y = c.yOfEqDb(0);
    for (let i = 0; i < 3; i++) expect(SPECTRUM_POINTER.wheel(-100, x, y)).toBe(true);
    expect(useAudioStore.getState().eqLocal?.bands[0]?.q).toBeCloseTo(1.1 ** 3, 9);
    expect(SPECTRUM_POINTER.wheel(-100, x + 200, y)).toBe(false);
  });

  it('空きのダブルクリックでベルを足して選び、点のダブルクリックで消す', async () => {
    const c = await openSpectrum(eqDoc([band]));
    SPECTRUM_POINTER.doubleClick(c.xOfFreq(4_000), c.yOfEqDb(-6));
    const added = useAudioStore.getState().eqLocal?.bands;
    expect(added).toHaveLength(2);
    expect(added?.[1]?.freq).toBeCloseTo(4_000, 3);
    expect(added?.[1]?.gainDb).toBeCloseTo(-6, 6);
    expect(useAudioStore.getState().eqBand).toBe(1);
    SPECTRUM_POINTER.doubleClick(c.xOfFreq(1_000), c.yOfEqDb(0));
    expect(useAudioStore.getState().eqLocal?.bands).toHaveLength(1);
    expect(useAudioStore.getState().eqLocal?.bands[0]?.freq).toBeCloseTo(4_000, 3);
  });

  it('点の右クリックで型・チャンネル・オン／オフのメニュー', async () => {
    const c = await openSpectrum(eqDoc([band]));
    expect(SPECTRUM_POINTER.contextMenu(10, 10, c.xOfFreq(1_000), c.yOfEqDb(0))).toBe(true);
    const menu = useMenuStore.getState().menu;
    expect(menu?.label).toBe(ja.editor.audio.spectrum.bandMenu);
    const types = menu?.entries[0];
    if (!types || types === 'separator' || !('submenu' in types)) throw new Error('型の項目がない');
    types.submenu.find((e) => e.label === ja.editor.audio.spectrum.bandTypes.notch)?.onSelect();
    expect(useAudioStore.getState().eqLocal?.bands[0]?.type).toBe('notch');
    useMenuStore.getState().close();
    expect(SPECTRUM_POINTER.contextMenu(10, 10, 5, 5)).toBe(false);
  });

  it('イコライザがなければ、ダブルクリックで正規化の前にイコライザを 1 操作で足す（P5・P6）', async () => {
    await open();
    useEditorStore.setState({
      doc: {
        order: [6, 7],
        nodes: {
          6: { id: 6, op: 'audio.gain', v: 1, enabled: true, params: { db: 0 } },
          7: { id: 7, op: 'audio.normalize', v: 1, enabled: true, params: {} },
        },
        outputs: [],
      } as never,
      selected: null,
    });
    setAudioFace('spectrum');
    const c = spectrumController();
    if (!c) throw new Error('面がない');
    c.resize(800, 400, 1);
    c.setInsets({ top: 0, left: 0, right: 0, bottom: 0 });
    vi.mocked(stepEdit).mockImplementation(() => new Promise(() => undefined));
    SPECTRUM_POINTER.doubleClick(c.xOfFreq(500), c.yOfEqDb(3));
    await flush();
    const steps = vi.mocked(stepEdit).mock.calls[0]?.[1];
    expect(steps?.[0]).toMatchObject({
      type: 'commit',
      edit: { type: 'addNode', at: 1, op: 'audio.eq' },
    });
  });
});

describe('圧縮量のレベルを要求するノード（M18 段 5）', () => {
  const dynamic = { thresholdDb: -30, rangeDb: -6, attackMs: 10, releaseMs: 100, ratio: 2 };
  const bell = {
    type: 'bell',
    freq: 1_000,
    gainDb: 0,
    q: 1,
    slope: 12,
    channel: 'all',
    enabled: true,
  };
  const docOf = (bands: unknown[]) =>
    ({
      order: [4, 5],
      nodes: {
        4: { id: 4, op: 'audio.compress', v: 1, enabled: true, params: {} },
        5: {
          id: 5,
          op: 'audio.eq',
          v: 2,
          enabled: true,
          params: { bands, phase: 'minimum', gainDb: 0 },
        },
      },
      outputs: [],
    }) as never;

  it('コンプレッサーを選べば、そのノード（波形の面なら重ねる）。スペクトルの面の動くバンドのあるイコライザも要求する', async () => {
    await open();
    useEditorStore.setState({ doc: docOf([{ ...bell, dynamic }]), selected: 4 });
    expect(dynamicsNode()).toBe(4);
    expect(audioController()?.viewport().dynamics?.node).toBe(4);
    expect(audioController()?.grOverlayMode).toBe(true);
    // 波形の面でイコライザを選んでも要求しない
    useEditorStore.setState({ selected: 5, selectedBy: 'key' });
    expect(dynamicsNode()).toBeNull();
    expect(audioController()?.viewport().dynamics).toBeUndefined();
    setAudioFace('spectrum');
    expect(dynamicsNode()).toBe(5);
    expect(audioController()?.viewport().dynamics?.node).toBe(5);
    expect(audioController()?.grOverlayMode).toBe(false);
    // 動くバンドがなければ要求しない
    useEditorStore.setState({ doc: docOf([bell]) });
    expect(dynamicsNode()).toBeNull();
    expect(audioController()?.viewport().dynamics).toBeUndefined();
  });

  it('スペクトルの面の今の利得は、要求しているイコライザの列（止まっていればカーソル）から読む。ほかのノードのレベルは読まない', async () => {
    await open();
    useEditorStore.setState({ doc: docOf([{ ...bell, dynamic }]), selected: 5 });
    setAudioFace('spectrum');
    useAudioStore.setState({ eqBand: 0, cursor: 0 });
    const spec = spectrumController();
    const dyn = audioController()?.dyn;
    if (!spec || !dyn) throw new Error('面がない');
    spec.resize(800, 400, 1);
    spec.setInsets({ top: 0, left: 0, right: 0, bottom: 0 });
    const info = dynamicsInfo({
      node: 5,
      layout: [0, 1].map((index) => ({
        band: 0,
        signal: { type: 'channel' as const, index },
        active: true,
      })),
    });
    dyn.apply(info);
    const tile = parseEditDynTile(
      dynTileBytes(65_536, 0, info.frames, 2, (_, s) => (s === 0 ? -100 : -250)),
    );
    if (!tile) throw new Error('タイル');
    dyn.cache.put(info.key, tile);
    // 面のチャンネルは和：バンド 0 の信号で最も大きく動いた量（−2.5 dB）
    const now = () => spec.scene().eqLayer?.points[0]?.now ?? null;
    expect(now()).toBeCloseTo(spec.yOfEqDb(-2.5), 6);
    // 要求しているノードが面のイコライザでなければ読まない
    useEditorStore.setState({ selected: 4 });
    expect(dynamicsNode()).toBe(4);
    expect(now()).toBeNull();
  });
});

describe('サイドチェーンをスペクトルで直す（M18 段 5）', () => {
  const lowCut = {
    type: 'lowCut',
    freq: 120,
    gainDb: 0,
    q: 0.707,
    slope: 12,
    channel: 'all',
    enabled: true,
  };
  const doc = {
    order: [5, 6],
    nodes: {
      5: {
        id: 5,
        op: 'audio.compress',
        v: 1,
        enabled: true,
        params: { thresholdDb: -18, ratio: 4, sidechain: [lowCut] },
      },
      6: {
        id: 6,
        op: 'audio.eq',
        v: 2,
        enabled: true,
        params: { bands: [], phase: 'minimum', gainDb: 0 },
      },
    },
    outputs: [],
  } as never;

  async function openChain() {
    await open();
    useEditorStore.setState({ doc, selected: 5 });
    editSidechain(5);
    const c = spectrumController();
    if (!c) throw new Error('面がない');
    c.resize(800, 400, 1);
    c.setInsets({ top: 0, left: 0, right: 0, bottom: 0 });
    vi.mocked(stepEdit).mockImplementation(() => new Promise(() => undefined));
    return c;
  }

  it('［スペクトルで直す］：スペクトルの面に移り、要求の spec はコンプレッサーの入力だけ。面のバンドはサイドチェーン（最小位相・利得 0）', async () => {
    const c = await openChain();
    expect(useAudioStore.getState()).toMatchObject({ face: 'spectrum', sidechainEdit: 5 });
    expect(c.targetNode).toBe(5);
    expect(
      audioController()
        ?.viewport()
        .spec?.map((r) => [r.node, r.side]),
    ).toEqual([[5, 'input']]);
    expect(eqTargetParams()).toMatchObject({
      node: 5,
      param: 'sidechain',
      params: { phase: 'minimum', gainDb: 0, bands: [{ type: 'lowCut', freq: 120 }] },
    });
  });

  it('面の編集操作は引数 sidechain に送る。右クリックにチャンネルはなく、外して聞く・ソロはない', async () => {
    const c = await openChain();
    SPECTRUM_POINTER.doubleClick(c.xOfFreq(3_000), c.yOfEqDb(6));
    await flush();
    const steps = vi.mocked(stepEdit).mock.calls[0]?.[1];
    expect(steps?.[0]).toMatchObject({
      type: 'commit',
      edit: { type: 'setParam', node: 5, key: 'sidechain' },
    });
    expect(useAudioStore.getState().eqLocal?.bands).toHaveLength(2);
    expect(SPECTRUM_POINTER.contextMenu(10, 10, c.xOfFreq(3_000), c.yOfEqDb(6))).toBe(true);
    const labels = (useMenuStore.getState().menu?.entries ?? []).map((e) =>
      e === 'separator' ? '-' : e.label,
    );
    expect(labels).not.toContain(ja.editor.audio.spectrum.bandChannel);
    expect(labels).toContain(ja.editor.audio.spectrum.bandType);
    useMenuStore.getState().close();
    toggleBypass();
    expect(useAudioStore.getState().bypass).toBeNull();
    setEqBand(0);
    toggleSolo();
    await flush();
    expect(useAudioStore.getState().soloOn).toBe(false);
  });

  it('ほかのノードを選ぶ・波形に戻る・ノードが消えるとやめる（見るイコライザに戻る）。もう一度押してもやめる', async () => {
    const c = await openChain();
    selectNode(6);
    expect(useAudioStore.getState().sidechainEdit).toBeNull();
    expect(c.targetNode).toBe(6);
    selectNode(5);
    editSidechain(5);
    expect(useAudioStore.getState().sidechainEdit).toBe(5);
    setAudioFace('wave');
    expect(useAudioStore.getState().sidechainEdit).toBeNull();
    editSidechain(5);
    endSidechainEdit();
    expect(useAudioStore.getState()).toMatchObject({ sidechainEdit: null, face: 'spectrum' });
    expect(c.targetNode).toBe(6);
    editSidechain(5);
    useEditorStore.setState({
      doc: {
        order: [6],
        nodes: { 6: (doc as { nodes: Record<number, unknown> }).nodes[6] },
        outputs: [],
      } as never,
    });
    expect(useAudioStore.getState().sidechainEdit).toBeNull();
    // コンプレッサーでないノードは修正しない
    editSidechain(6);
    expect(useAudioStore.getState().sidechainEdit).toBeNull();
  });
});

describe('圧縮量のレベルの店のつなぎ（M18 段 6）', () => {
  const KEY = '0123456789abcdef0123456789abcdef';
  const compDoc = {
    order: [4],
    nodes: { 4: { id: 4, op: 'audio.compress', v: 1, enabled: true, params: {} } },
    outputs: [],
  } as never;
  const identity = (frames: number) => [
    { outStart: 0, outEnd: frames, inStart: 0, inRate: 48_000, outRate: 48_000 },
  ];

  it('レベルが届いた・替わったら受け手（右パネルのメーター）に通知し、スペクトルの面なら描き直す', async () => {
    await open();
    useEditorStore.setState({ doc: compDoc, selected: 4 });
    const heard = vi.fn();
    const off = subscribeDynamics(heard);
    const dyn = audioController()?.dyn;
    const spec = spectrumController();
    if (!dyn || !spec) throw new Error('面がない');
    const invalidate = vi.spyOn(spec, 'invalidate');
    dyn.apply(dynamicsInfo({ node: 4, frames: TOTAL, map: identity(TOTAL) }));
    expect(heard).toHaveBeenCalledTimes(1);
    // 波形の面ではスペクトルを描き直さない
    expect(invalidate).not.toHaveBeenCalled();
    setAudioFace('spectrum');
    invalidate.mockClear();
    heard.mockClear();
    // タイルが届いた
    dyn.apply(
      dynamicsInfo({ node: 4, frames: TOTAL, map: identity(TOTAL), fine: [{ start: 0, end: 1 }] }),
    );
    heard.mockClear();
    io.resolve(
      editDynUrl(S, KEY, 256, 0),
      dynTileBytes(256, 0, TOTAL, 2, () => -300),
    );
    await flush();
    expect(heard).toHaveBeenCalled();
    expect(invalidate).toHaveBeenCalled();
    expect(dyn.sampleAt(0)?.series[0]).toBe(-3);
    // 選びを外すとレベルも外れ、通知する
    heard.mockClear();
    useEditorStore.setState({ selected: null });
    expect(heard).toHaveBeenCalled();
    // 受け手を外したら受けない（同じ選び直しで）
    off();
    heard.mockClear();
    useEditorStore.setState({ selected: 4 });
    dyn.apply(dynamicsInfo({ node: 4, frames: TOTAL, map: identity(TOTAL) }));
    expect(heard).not.toHaveBeenCalled();
  });

  it('圧縮量のタイルがストアから追い出されていたら（404）、圧縮量を載せた表示を再要求する', async () => {
    await open();
    useEditorStore.setState({ doc: compDoc, selected: 4 });
    // 表示の結果は文書のノードを残し、圧縮量のレベルの状態を載せる
    const info = dynamicsInfo({
      node: 4,
      frames: TOTAL,
      map: identity(TOTAL),
      fine: [{ start: 0, end: 1 }],
    });
    const keep = { doc: { base: 1, order: [4], nodes: [], outputs: null } };
    vi.mocked(viewEdit).mockImplementation(async () => result(view({ dynamics: info }), keep));
    await flush(WAVE_IDLE_MS + 200);
    const url = editDynUrl(S, KEY, 256, 0);
    expect(io.pending()).toContain(url);
    vi.mocked(viewEdit).mockClear();
    await flush();
    expect(viewEdit).not.toHaveBeenCalled();
    io.reject(url, { status: 404 });
    await flush();
    expect(viewEdit).toHaveBeenCalled();
    const vp = vi.mocked(viewEdit).mock.calls.at(-1)?.[1];
    expect(vp?.type === 'audio' ? vp.dynamics?.node : null).toBe(4);
  });

  it('作り始め位置：止まっていればカーソル、鳴らしている間は再生位置。タイル 1 枚をまたいだときだけ替える', async () => {
    const LONG = ANCHOR_STEP * 3;
    const long = view({
      frames: LONG,
      valid: [{ start: 0, end: LONG }],
      peaks: { frames: LONG },
    });
    await open(long);
    useEditorStore.setState({ doc: compDoc, selected: 4 });
    // 表示の結果は文書のノードを残す
    const keep = { doc: { base: 1, order: [4], nodes: [], outputs: null } };
    vi.mocked(viewEdit).mockImplementation(async () => result(long, keep));
    const anchor = () => {
      const vp = audioController()?.viewport();
      return vp?.dynamics?.anchor;
    };
    expect(anchor()).toBe(0);
    setCursor(ANCHOR_STEP + 10);
    expect(anchor()).toBe(ANCHOR_STEP + 10);
    // 同じタイルの中では替えない
    setCursor(ANCHOR_STEP + 20_000);
    expect(anchor()).toBe(ANCHOR_STEP + 10);
    // タイルの境の 0.1 秒前から鳴らす（まだ同じタイル）
    const from = 2 * ANCHOR_STEP - 4_800;
    setCursor(from);
    expect(anchor()).toBe(ANCHOR_STEP + 10);
    togglePlay();
    const v = useAudioStore.getState().view;
    for (const index of [Math.floor(from / CHUNK), Math.floor(from / CHUNK) + 1]) {
      const a = index * CHUNK;
      io.resolve(
        editPcmUrl(S, v?.rev ?? 1, a, Math.min(LONG, a + CHUNK)),
        pcmBytes(index, LONG, 2, `kura-edit/1:${v?.samplesId}`),
      );
    }
    await flush();
    const ctx = factory.contexts[0];
    if (!ctx) throw new Error('コンテキストがない');
    // 鳴り始めはまだ同じタイル
    expect(anchor()).toBe(ANCHOR_STEP + 10);
    // 0.2 秒進めると再生位置は次のタイル：先読みの刻み（100 ms）で寄せる
    ctx.currentTime += 0.2;
    await flush(100);
    const now = anchor() ?? 0;
    expect(now).toBeGreaterThanOrEqual(2 * ANCHOR_STEP);
    expect(now).toBeLessThan(2 * ANCHOR_STEP + 9_600);
    expect(audioController()?.dyn.request(800)?.anchor).toBe(now);
  });
});
