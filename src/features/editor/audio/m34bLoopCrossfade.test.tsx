import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const findLoopPointsMock = vi.fn();
const pushEditorStepsMock = vi.fn<(...args: unknown[]) => boolean>(() => true);
let resultListeners = new Set<(result: unknown, hadSteps: boolean) => void>();
let settleImpl: () => Promise<void> = () => Promise.resolve();

function emitStepResult(
  over: { rejected?: { index: number; problem: { message: string } } | null } = {},
) {
  const result = { rejected: over.rejected ?? null };
  for (const fn of resultListeners) {
    fn(result, true);
  }
}

vi.mock('../../../ipc/edit', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../../ipc/edit')>();
  return {
    ...actual,
    findLoopPointsEdit: (...args: unknown[]) => findLoopPointsMock(...args),
  };
});

vi.mock('../editorStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../editorStore')>();
  return {
    ...actual,
    pushEditorSteps: (...args: unknown[]) => pushEditorStepsMock(...args),
    onEditorResult: (fn: (result: unknown, hadSteps: boolean) => void) => {
      resultListeners.add(fn);
      return () => {
        resultListeners.delete(fn);
      };
    },
    whenEditorSettled: () => settleImpl(),
  };
});

import { ja } from '../../../i18n/ja';
import type { EditNodeDto, EditStatusDto } from '../../../ipc/edit';
import { useNoticeStore } from '../../../stores/noticeStore';
import { type EditorDoc, useEditorStore } from '../editorStore';
import { AudioCapsule } from './AudioCapsule';
import * as audioStore from './audioStore';
import { resetAudioDrag } from './audioTools';
import { reusableLoopCrossfadeNode, targetLoopNode } from './handles';

function makeStatus(over: Partial<EditStatusDto> = {}): EditStatusDto {
  return {
    head: 3,
    rev: 3,
    dirty: false,
    provisional: false,
    canUndo: true,
    canRedo: false,
    saving: null,
    needsReopen: false,
    ...over,
  };
}

function makeDoc(
  nodes: { id: number; op: string; enabled?: boolean; params?: Record<string, unknown> }[],
): EditorDoc {
  const map: EditorDoc['nodes'] = {};
  const order: number[] = [];
  for (const n of nodes) {
    order.push(n.id);
    map[n.id] = {
      id: n.id,
      op: n.op,
      v: 1,
      enabled: n.enabled ?? true,
      params: (n.params ?? {}) as EditNodeDto['params'],
      log: null,
      inputs: [],
    };
  }
  return { order, nodes: map, outputs: [] };
}

let openedSpy: ReturnType<typeof vi.spyOn>;

function setupLoopState(
  over: {
    loop?: { start: number; end: number } | null;
    selection?: { start: number; end: number } | null;
    doc?: EditorDoc;
    selected?: number | null;
    status?: Partial<EditStatusDto>;
    mlBusy?: boolean;
    lutBusy?: boolean;
    pendingSteps?: boolean;
    autoTrimBusy?: boolean;
    loopSnapBusy?: boolean;
    solving?: number | null;
    sourceRate?: number;
    viewNodes?: audioStore.AudioViewSummary['nodes'];
  } = {},
) {
  const doc = over.doc ?? makeDoc([]);
  useEditorStore.setState({
    phase: 'open',
    kind: 'audio',
    session: 'sess-1',
    doc,
    selected: over.selected ?? null,
    mlBusy: over.mlBusy ?? false,
    lutBusy: over.lutBusy ?? false,
    pendingSteps: over.pendingSteps ?? false,
    status: makeStatus(over.status),
  });
  audioStore.useAudioStore.setState({
    face: 'wave',
    tool: 'loop',
    autoTrimBusy: over.autoTrimBusy ?? false,
    loopSnapBusy: over.loopSnapBusy ?? false,
    loopCurveHint: null,
    selection: over.selection ?? null,
    local: null,
    source:
      over.sourceRate === undefined
        ? null
        : ({
            rate: over.sourceRate,
            channels: 2,
            frames: 96_000,
            bits: 16,
            float: false,
            format: 'wav',
          } as unknown as audioStore.AudioEditorState['source']),
    view: {
      rev: 3,
      rate: 48_000,
      channels: 2,
      frames: 96_000,
      loop: over.loop === undefined ? { start: 12_000, end: 60_000 } : over.loop,
      markers: [],
      samplesId: 'abcd',
      valid: [{ start: 0, end: 96_000 }],
      sourceMap: null,
      nodes: over.viewNodes ?? [],
      solving: over.solving ?? null,
      audition: null,
    },
  });
  openedSpy.mockReturnValue({
    ctx: {
      session: () => useEditorStore.getState().session,
      send: vi.fn(),
      push: vi.fn(() => true),
      setMlBusy: (b: boolean) => useEditorStore.setState({ mlBusy: b }),
      applyExternalResult: vi.fn(),
    },
  } as unknown as ReturnType<typeof audioStore.openedAudio>);
}

describe('M34b: ループ点探索・シームレスループ作成', () => {
  beforeEach(() => {
    findLoopPointsMock.mockReset();
    pushEditorStepsMock.mockReset();
    resultListeners = new Set();
    settleImpl = () => Promise.resolve();
    pushEditorStepsMock.mockImplementation(() => {
      emitStepResult();
      return true;
    });
    useNoticeStore.getState().clear();
    resetAudioDrag();
    openedSpy = vi.spyOn(audioStore, 'openedAudio');
  });

  afterEach(() => {
    resetAudioDrag();
    openedSpy.mockRestore();
    cleanup();
  });

  it('targetLoopNode と reusableLoopCrossfadeNode の優先規則が正しい', () => {
    const doc1 = makeDoc([
      { id: 1, op: 'audio.set_loop', enabled: true },
      { id: 2, op: 'audio.loop_crossfade', enabled: true },
    ]);
    expect(targetLoopNode(doc1, null)).toBe(2);
    // 上流の set_loop を選択していても、下流の有効な loop_crossfade を優先する
    expect(targetLoopNode(doc1, 1)).toBe(2);
    expect(reusableLoopCrossfadeNode(doc1)).toBe(2);

    // 無効な loop_crossfade を自動で対象にして再有効化しない
    const docDisabled = makeDoc([{ id: 1, op: 'audio.loop_crossfade', enabled: false }]);
    expect(targetLoopNode(docDisabled, null)).toBeNull();
    expect(targetLoopNode(docDisabled, 1)).toBeNull();

    const docDisabledAfterEnabled = makeDoc([
      { id: 1, op: 'audio.set_loop', enabled: true },
      { id: 2, op: 'audio.loop_crossfade', enabled: false },
    ]);
    expect(targetLoopNode(docDisabledAfterEnabled, 2)).toBe(1);

    const doc2 = makeDoc([
      { id: 1, op: 'audio.loop_crossfade', enabled: true },
      { id: 2, op: 'audio.set_loop', enabled: true },
    ]);
    expect(targetLoopNode(doc2, null)).toBe(2);
    expect(targetLoopNode(doc2, 2)).toBe(2);
    expect(reusableLoopCrossfadeNode(doc2)).toBeNull();

    const doc3 = makeDoc([
      { id: 1, op: 'audio.loop_crossfade', enabled: true },
      { id: 2, op: 'audio.trim', enabled: true, params: { start: 100, end: 500 } },
    ]);
    expect(reusableLoopCrossfadeNode(doc3)).toBeNull();

    // 恒等な audio.trim / audio.resample の下流では再利用可能
    const docIdentityTrim = makeDoc([
      { id: 1, op: 'audio.loop_crossfade', enabled: true },
      { id: 2, op: 'audio.trim', enabled: true, params: { start: 0, end: null } },
    ]);
    expect(reusableLoopCrossfadeNode(docIdentityTrim)).toBe(1);

    const docIdentityTrimFrames = makeDoc([
      { id: 1, op: 'audio.loop_crossfade', enabled: true },
      { id: 2, op: 'audio.trim', enabled: true, params: { start: 0, end: 96_000 } },
    ]);
    expect(
      reusableLoopCrossfadeNode(docIdentityTrimFrames, {
        rate: 48_000,
        frames: 96_000,
        nodes: [
          {
            id: 2,
            op: 'audio.trim',
            enabled: true,
            inRate: 48_000,
            inFrames: 96_000,
            inChannels: 2,
            marks: null,
          },
        ],
      }),
    ).toBe(1);

    const docIdentityResample = makeDoc([
      { id: 1, op: 'audio.loop_crossfade', enabled: true },
      { id: 2, op: 'audio.resample', enabled: true, params: { rate: 48_000 } },
    ]);
    expect(
      reusableLoopCrossfadeNode(docIdentityResample, {
        rate: 48_000,
        frames: 96_000,
        nodes: [
          {
            id: 2,
            op: 'audio.resample',
            enabled: true,
            inRate: 48_000,
            inFrames: 96_000,
            inChannels: 2,
            marks: null,
          },
        ],
      }),
    ).toBe(1);

    const docRealResample = makeDoc([
      { id: 1, op: 'audio.loop_crossfade', enabled: true },
      { id: 2, op: 'audio.resample', enabled: true, params: { rate: 44_100 } },
    ]);
    expect(
      reusableLoopCrossfadeNode(docRealResample, {
        rate: 44_100,
        frames: 88_200,
        nodes: [
          {
            id: 2,
            op: 'audio.resample',
            enabled: true,
            inRate: 48_000,
            inFrames: 96_000,
            inChannels: 2,
            marks: null,
          },
        ],
      }),
    ).toBeNull();

    // view.nodes が欠けている場合は出力 view.frames / view.rate を入力値と誤認せず null を返す
    expect(
      reusableLoopCrossfadeNode(docIdentityTrimFrames, {
        rate: 48_000,
        frames: 96_000,
        nodes: [],
      }),
    ).toBeNull();
    expect(
      reusableLoopCrossfadeNode(docIdentityResample, {
        rate: 48_000,
        frames: 96_000,
        nodes: [],
      }),
    ).toBeNull();
  });

  it('開始位置が 0・短イントロ・短ループ長の場合に日本語ヒントを表示する', () => {
    setupLoopState({ loop: { start: 0, end: 48_000 } });
    render(<AudioCapsule />);
    expect(screen.getByText(ja.editor.audio.loopCrossfade.hintStartZero)).toBeInTheDocument();

    cleanup();
    setupLoopState({ loop: { start: 500, end: 48_000 } });
    render(<AudioCapsule />);
    expect(screen.getByText(ja.editor.audio.loopCrossfade.hintShortIntro)).toBeInTheDocument();

    // start は十分長いが (end - start) / 2 < fadeFrames (2400 @ 50ms/48kHz)
    cleanup();
    setupLoopState({ loop: { start: 10_000, end: 13_000 } });
    render(<AudioCapsule />);
    expect(screen.getByText(ja.editor.audio.loopCrossfade.hintShortLoop)).toBeInTheDocument();
  });

  it('ビジー・保存中・開き直し待ち・仮値・pendingSteps・solving・範囲なしではボタンが無効化される', () => {
    for (const over of [
      { loop: null, selection: null },
      { status: { saving: 1 } },
      { status: { needsReopen: true } },
      { status: { provisional: true } },
      { mlBusy: true },
      { lutBusy: true },
      { pendingSteps: true },
      { solving: 0.5 },
      { autoTrimBusy: true },
    ]) {
      cleanup();
      setupLoopState(over);
      render(<AudioCapsule />);
      expect(screen.getByRole('button', { name: ja.editor.audio.loopSnap.button })).toBeDisabled();
      expect(
        screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.button }),
      ).toBeDisabled();
    }
  });

  it('最適ループ点を探すが headRev 一致時に 1 Undo 単位で適用し、高相関時は直線曲線を既定選択する', async () => {
    setupLoopState();
    findLoopPointsMock.mockResolvedValueOnce({
      start: 12_120,
      end: 60_120,
      correlation: 0.995,
      headRev: 3,
    });
    render(<AudioCapsule />);
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopSnap.button }));
    await waitFor(() => expect(pushEditorStepsMock).toHaveBeenCalledTimes(1));
    expect(findLoopPointsMock).toHaveBeenCalledWith('sess-1', 12_000, 60_000, null);
    expect(pushEditorStepsMock).toHaveBeenCalledWith(
      [
        {
          type: 'handle',
          handle: { type: 'loop', range: { start: 12_120, end: 60_120 } },
          node: null,
          mode: 'step',
        },
      ],
      { selectCreated: true },
    );
    await waitFor(() => expect(useNoticeStore.getState().message).toContain('100%'));
    // 相関 >= 0.85 で曲線既定が直線に切り替わり、利用者は等パワーへ戻せる
    expect(
      screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.linear }),
    ).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.equalPower }));
    expect(
      screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.equalPower }),
    ).toHaveAttribute('aria-pressed', 'true');

    // 陳腐化した headRev は適用しない
    pushEditorStepsMock.mockClear();
    useNoticeStore.getState().clear();
    findLoopPointsMock.mockResolvedValueOnce({
      start: 10_000,
      end: 50_000,
      correlation: 0.9,
      headRev: 2,
    });
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopSnap.button }));
    await waitFor(() =>
      expect(useNoticeStore.getState().message).toBe(ja.editor.audio.loopSnap.stale),
    );
    expect(pushEditorStepsMock).not.toHaveBeenCalled();

    // 位置が変わらない場合は冗長な Undo 単位を投入せず no-op 通知する
    pushEditorStepsMock.mockClear();
    useNoticeStore.getState().clear();
    findLoopPointsMock.mockResolvedValueOnce({
      start: 12_000,
      end: 60_000,
      correlation: 0.95,
      headRev: 3,
    });
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopSnap.button }));
    await waitFor(() =>
      expect(useNoticeStore.getState().message).toBe(ja.editor.audio.loopSnap.unchanged),
    );
    expect(pushEditorStepsMock).not.toHaveBeenCalled();
  });

  it('loop が null で選択区間が既に最適な場合も loop を作成する', async () => {
    setupLoopState({ loop: null, selection: { start: 0, end: 48_000 } });
    findLoopPointsMock.mockResolvedValueOnce({
      start: 0,
      end: 48_000,
      correlation: 1.0,
      headRev: 3,
    });
    render(<AudioCapsule />);
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopSnap.button }));
    await waitFor(() => expect(pushEditorStepsMock).toHaveBeenCalledTimes(1));
    expect(pushEditorStepsMock).toHaveBeenCalledWith(
      [
        {
          type: 'handle',
          handle: { type: 'loop', range: { start: 0, end: 48_000 } },
          node: null,
          mode: 'step',
        },
      ],
      { selectCreated: true },
    );
    await waitFor(() => expect(useNoticeStore.getState().message).toContain('100%'));
  });

  it('探索中に選択が変わった場合は応答を破棄し、拒否された編集操作では成功通知を出さない', async () => {
    setupLoopState({ loop: null, selection: { start: 10_000, end: 50_000 } });
    let resolveSnap!: (v: unknown) => void;
    findLoopPointsMock.mockReturnValueOnce(
      new Promise((resolve) => {
        resolveSnap = resolve;
      }),
    );
    render(<AudioCapsule />);
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopSnap.button }));
    act(() => {
      audioStore.setSelection({ start: 20_000, end: 60_000 });
    });
    await act(async () => {
      resolveSnap({ start: 10_100, end: 50_100, correlation: 0.95, headRev: 3 });
    });
    await waitFor(() =>
      expect(useNoticeStore.getState().message).toBe(ja.editor.audio.loopSnap.stale),
    );
    expect(pushEditorStepsMock).not.toHaveBeenCalled();

    // 拒否された編集操作では成功通知を出さない
    cleanup();
    setupLoopState();
    useNoticeStore.getState().clear();
    pushEditorStepsMock.mockImplementationOnce(() => {
      emitStepResult({ rejected: { index: 0, problem: { message: '拒否' } } });
      return true;
    });
    findLoopPointsMock.mockResolvedValueOnce({
      start: 12_240,
      end: 60_240,
      correlation: 0.98,
      headRev: 3,
    });
    render(<AudioCapsule />);
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopSnap.button }));
    await waitFor(() => expect(pushEditorStepsMock).toHaveBeenCalledTimes(1));
    await act(async () => {
      await Promise.resolve();
    });
    expect(useNoticeStore.getState().message).toBeNull();
  });

  it('シームレスループを作成が二重クリック・拒否手・既存ノード設定同期・空入力下書きを正しく扱う', async () => {
    setupLoopState();
    let resolveSettle!: () => void;
    settleImpl = () =>
      new Promise<void>((resolve) => {
        resolveSettle = resolve;
      });
    render(<AudioCapsule />);
    const fadeInput = screen.getByLabelText(
      ja.editor.audio.loopCrossfade.fadeMs,
    ) as HTMLInputElement;
    // Backspace で空にしたときに "0" へ飛ばず、作成ボタンが無効になり、blur で直前の有効値へ戻る
    fireEvent.change(fadeInput, { target: { value: '' } });
    expect(fadeInput.value).toBe('');
    expect(
      screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.button }),
    ).toBeDisabled();
    fireEvent.blur(fadeInput);
    expect(fadeInput.value).toBe('50');

    fireEvent.change(fadeInput, { target: { value: '80' } });
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.linear }));
    const createBtn = screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.button });
    // 高速二重クリックでも 1 操作しか投入しない
    fireEvent.click(createBtn);
    fireEvent.click(createBtn);
    expect(pushEditorStepsMock).toHaveBeenCalledTimes(1);
    expect(pushEditorStepsMock).toHaveBeenCalledWith(
      [
        {
          type: 'commit',
          edit: {
            type: 'addNode',
            at: 0,
            op: 'audio.loop_crossfade',
            v: 1,
            params: {
              loop: { start: 12_000, end: 60_000 },
              fadeMs: 80,
              curve: 'linear',
            },
            seed: null,
            extraInputs: [],
          },
          mode: 'step',
        },
      ],
      { selectCreated: true },
    );
    // ack 前に成功通知を出さない
    expect(useNoticeStore.getState().message).toBeNull();
    await act(async () => {
      resolveSettle();
    });
    await waitFor(() =>
      expect(useNoticeStore.getState().message).toBe(
        ja.editor.audio.loopCrossfade.applied(80, ja.editor.audio.loopCrossfade.linear),
      ),
    );

    // 拒否された場合は成功通知を出さない
    useNoticeStore.getState().clear();
    settleImpl = () => Promise.resolve();
    pushEditorStepsMock.mockImplementationOnce(() => {
      emitStepResult({ rejected: { index: 0, problem: { message: '拒否' } } });
      return true;
    });
    fireEvent.click(createBtn);
    await act(async () => {
      await Promise.resolve();
    });
    expect(useNoticeStore.getState().message).toBeNull();

    // 既存末尾の有効な audio.loop_crossfade（200 ms / linear）が設定へ同期され setParams で更新される
    cleanup();
    setupLoopState({
      doc: makeDoc([
        {
          id: 7,
          op: 'audio.loop_crossfade',
          enabled: true,
          params: { loop: { start: 100, end: 200 }, fadeMs: 200, curve: 'linear' },
        },
      ]),
    });
    pushEditorStepsMock.mockClear();
    render(<AudioCapsule />);
    expect(
      (screen.getByLabelText(ja.editor.audio.loopCrossfade.fadeMs) as HTMLInputElement).value,
    ).toBe('200');
    expect(
      screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.linear }),
    ).toHaveAttribute('aria-pressed', 'true');
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.button }));
    expect(pushEditorStepsMock).toHaveBeenCalledTimes(1);
    expect(pushEditorStepsMock).toHaveBeenCalledWith(
      [
        {
          type: 'commit',
          edit: {
            type: 'setParams',
            node: 7,
            params: {
              loop: { start: 12_000, end: 60_000 },
              fadeMs: 200,
              curve: 'linear',
            },
          },
          mode: 'step',
        },
      ],
      { selectCreated: false },
    );
  });
});
