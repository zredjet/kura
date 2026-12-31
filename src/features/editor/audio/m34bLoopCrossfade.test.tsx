import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const findLoopPointsMock = vi.fn();
const pushEditorStepsMock = vi.fn<(...args: unknown[]) => boolean>(() => true);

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
    status?: Partial<EditStatusDto>;
    mlBusy?: boolean;
    autoTrimBusy?: boolean;
  } = {},
) {
  const doc = over.doc ?? makeDoc([]);
  useEditorStore.setState({
    phase: 'open',
    kind: 'audio',
    session: 'sess-1',
    doc,
    selected: null,
    mlBusy: over.mlBusy ?? false,
    status: makeStatus(over.status),
  });
  audioStore.useAudioStore.setState({
    face: 'wave',
    tool: 'loop',
    autoTrimBusy: over.autoTrimBusy ?? false,
    loopSnapBusy: false,
    selection: over.selection ?? null,
    local: null,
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
      nodes: [],
      solving: null,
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
    pushEditorStepsMock.mockReturnValue(true);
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
    expect(targetLoopNode(doc1, 1)).toBe(1);
    expect(reusableLoopCrossfadeNode(doc1)).toBe(2);

    const doc2 = makeDoc([
      { id: 1, op: 'audio.loop_crossfade', enabled: true },
      { id: 2, op: 'audio.set_loop', enabled: true },
    ]);
    expect(targetLoopNode(doc2, null)).toBe(2);
    expect(reusableLoopCrossfadeNode(doc2)).toBeNull();

    const doc3 = makeDoc([
      { id: 1, op: 'audio.loop_crossfade', enabled: true },
      { id: 2, op: 'audio.trim', enabled: true },
    ]);
    expect(reusableLoopCrossfadeNode(doc3)).toBeNull();
  });

  it('開始位置が 0 またはフェード長より短い場合は日本語ヒントを表示する', () => {
    setupLoopState({ loop: { start: 0, end: 48_000 } });
    render(<AudioCapsule />);
    expect(screen.getByText(ja.editor.audio.loopCrossfade.hintStartZero)).toBeInTheDocument();

    cleanup();
    setupLoopState({ loop: { start: 500, end: 48_000 } });
    render(<AudioCapsule />);
    expect(screen.getByText(ja.editor.audio.loopCrossfade.hintShortIntro)).toBeInTheDocument();
  });

  it('ビジー・保存中・開き直し待ち・仮値・範囲なしではボタンが無効化される', () => {
    for (const over of [
      { loop: null, selection: null },
      { status: { saving: 1 } },
      { status: { needsReopen: true } },
      { status: { provisional: true } },
      { mlBusy: true },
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

  it('最適ループ点を探すが headRev 一致時に 1 Undo 手で適用し、陳腐化した応答は拒否する', async () => {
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
    expect(useNoticeStore.getState().message).toContain('100%');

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
  });

  it('シームレスループを作成が新規追加および既存末尾ノード更新を 1 Undo 手で行う', () => {
    setupLoopState();
    render(<AudioCapsule />);
    fireEvent.change(screen.getByLabelText(ja.editor.audio.loopCrossfade.fadeMs), {
      target: { value: '80' },
    });
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.linear }));
    fireEvent.click(screen.getByRole('button', { name: ja.editor.audio.loopCrossfade.button }));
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

    // 既存末尾の有効な audio.loop_crossfade があれば setParams で更新
    pushEditorStepsMock.mockClear();
    act(() => {
      useEditorStore.setState({
        doc: makeDoc([
          {
            id: 7,
            op: 'audio.loop_crossfade',
            enabled: true,
            params: { loop: { start: 100, end: 200 }, fadeMs: 50, curve: 'equalPower' },
          },
        ]),
      });
    });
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
              fadeMs: 80,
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
