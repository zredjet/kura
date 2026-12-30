import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../../i18n/ja';
import {
  autoTrimAudioSilenceEdit,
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
import { ContextPool } from '../../../lib/assetAudio';
import { useNoticeStore } from '../../../stores/noticeStore';
import { fakeFactory } from '../../../test/fakeAudio';
import { type AudioRuntime, setAudioRuntimeForTest } from '../../asset/audioRuntime';
import { closeEditor, openEditorAs, useEditorStore } from '../editorStore';
import { AudioCapsule } from './AudioCapsule';
import { AUDIO_ADAPTER, autoTrimSilence, setAudioIoForTest, useAudioStore } from './audioStore';
import { audioView, fakeFetch } from './testAudioView';

vi.mock('../../../ipc/edit', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/edit')>()),
  openEdit: vi.fn(),
  stepEdit: vi.fn(),
  viewEdit: vi.fn(),
  closeEdit: vi.fn(async () => null),
  discardEditDraft: vi.fn(async () => true),
  measureEdit: vi.fn(),
  snapEdit: vi.fn(),
  autoTrimAudioSilenceEdit: vi.fn(),
}));
vi.mock('../../player/playerActions', () => ({
  playerController: vi.fn(() => ({ pause: vi.fn() })),
}));

const a = ja.editor.audio;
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

async function openAudioEditor() {
  const initialView = makeAudioView(TOTAL, 1);
  vi.mocked(openEdit).mockResolvedValue({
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
  await openEditorAs(AUDIO_ADAPTER, ITEM);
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

    // 流し解き中（solving）は無効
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

    // Trim 道具でもボタンが出る（bounds が確定していれば有効）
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

    // 2. AllSilent: 文書を変えず日本語メッセージを出す
    vi.mocked(autoTrimAudioSilenceEdit).mockResolvedValueOnce({ type: 'allSilent' });
    await act(async () => {
      await autoTrimSilence();
    });
    expect(useNoticeStore.getState().message).toBe(a.autoTrimAllSilent);
    expect(useEditorStore.getState().doc.order).toEqual([1]);

    // 3. NoChange: 文書を変えず日本語メッセージを出す
    vi.mocked(autoTrimAudioSilenceEdit).mockResolvedValueOnce({ type: 'noChange' });
    await act(async () => {
      await autoTrimSilence();
    });
    expect(useNoticeStore.getState().message).toBe(a.autoTrimNoChange);

    // 4. IPC 失敗: 失敗メッセージを出して busy を解除
    vi.mocked(autoTrimAudioSilenceEdit).mockRejectedValueOnce(
      new IpcError({ code: 'Busy', message: '保存中です' }),
    );
    await act(async () => {
      await autoTrimSilence();
    });
    expect(useAudioStore.getState().autoTrimBusy).toBe(false);
    expect(useNoticeStore.getState().message).toBe(a.autoTrimFailed('保存中です'));
  });
});
