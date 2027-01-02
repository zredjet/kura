import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { editor } from '../../i18n/ja/editor';
import { saveRecipe } from '../../i18n/ja/workflows/recipes';
import { useEditorStore } from './editorStore';
import { AddOpPopover } from './AddOpPopover';
import { SaveRecipeSheet } from '../recipes/SaveRecipeSheet';
import { requestAttachLut3d, requestExportLutCube } from './editorSave';
import { parseBackboneUnits } from './backboneUnits';
import { IMAGE_EDITOR } from './image/imageKind';
import { pickCubeExportLocation, pickCubeLutFile } from '../../ipc/dialogs';
import { attachEditLut3d, checkEditLutExportable, exportEditLutCube } from '../../ipc/edit';
import { useNoticeStore } from '../../stores/noticeStore';
import type { EditNodeDto, EditStepResultDto, EditViewportDto } from '../../ipc/edit';

let mockViewport: EditViewportDto | null = {
  type: 'image',
  frame: 0,
  rect: null,
  scale: 1,
  interacting: false,
  focus: null,
};
let mockPushedCount = 0;
const mockApplyExternal = vi.fn();

vi.mock('./editorStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./editorStore')>();
  return {
    ...actual,
    editorSession: () => actual.useEditorStore.getState().session,
    currentEditorViewport: () => mockViewport,
    currentEditorPushedCount: () => mockPushedCount,
    applyEditorExternalResult: (...args: unknown[]) => mockApplyExternal(...args),
  };
});

vi.mock('../../ipc/dialogs', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../ipc/dialogs')>();
  return {
    ...actual,
    pickCubeLutFile: vi.fn(),
    pickCubeExportLocation: vi.fn(),
    pickPsdSaveLocation: vi.fn(),
  };
});

vi.mock('../../ipc/edit', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../ipc/edit')>();
  return {
    ...actual,
    attachEditLut3d: vi.fn(),
    checkEditLutExportable: vi.fn(),
    exportEditLutCube: vi.fn(),
  };
});

function makeNode(
  id: number,
  op: string,
  inputs: EditNodeDto['inputs'],
  enabled = true,
  params: EditNodeDto['params'] = {},
): EditNodeDto {
  return { id, op, v: 1, enabled, params, inputs, log: null } as unknown as EditNodeDto;
}

describe('M33b 3D LUT (.cube) UI', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockViewport = {
      type: 'image',
      frame: 0,
      rect: null,
      scale: 1,
      interacting: false,
      focus: null,
    };
    mockPushedCount = 0;
    useNoticeStore.getState().clear();
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: {
        id: 1,
        title: 'photo.png',
        kind: 'image',
        ext: 'png',
        mime: 'image/png',
        sizeBytes: 100,
        width: 100,
        height: 100,
        hash: 'aa',
      } as never,
      session: 'sess-lut',
      source: {
        kind: 'image',
        width: 100,
        height: 100,
        frames: null,
        format: 'rgb8',
        audio: null,
      },
      recipe: null,
      sheet: null,
      mlBusy: false,
      lutBusy: false,
      pendingSteps: false,
      layersUnfolded: false,
      doc: {
        order: [1, 2],
        nodes: {
          1: makeNode(1, 'adjust.exposure', [{ from: 'input', id: 0 }], true, { ev: 0.5 }),
          2: makeNode(
            2,
            'adjust.lut_3d',
            [
              { from: 'node', id: 1 },
              { from: 'input', id: 1 },
            ],
            true,
            { intensity: 80, colorSpace: 'working' },
          ),
        },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 2 },
            format: { type: 'keep' },
            quantize: null,
            expand: { type: 'one' },
          },
        ],
      },
    });
  });

  afterEach(() => {
    useEditorStore.setState({
      phase: 'closed',
      session: null,
      recipe: null,
      sheet: null,
      lutBusy: false,
    });
  });

  it('AddOpPopover の調整分類に「3D LUT (.cube) を読み込む…」を出し、レシピ見本モードでは無効化・非見本グレースケールでは RGB へ バッジを表示する', () => {
    const badgeFn = (opId: string) => (opId === 'adjust.lut_3d' ? editor.widenBadgeRgb : null);
    const { rerender } = render(<AddOpPopover opBadge={badgeFn} />);
    fireEvent.click(screen.getByRole('button', { name: editor.addOp }));
    const item = screen.getByRole('menuitem', {
      name: new RegExp(editor.lut.importMenu.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')),
    });
    expect(item).toBeEnabled();
    expect(screen.getByText(editor.widenBadgeRgb)).toBeInTheDocument();

    act(() => {
      useEditorStore.setState({
        recipe: {
          id: 9,
          name: 'Sample',
          description: '',
          bindings: [],
          preSteps: [],
          savedFormat: null,
          withFormat: false,
        } as never,
      });
    });
    rerender(<AddOpPopover opBadge={badgeFn} />);
    const disabledItem = screen.getByRole('menuitem', {
      name: new RegExp(editor.lut.importMenu.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')),
    });
    expect(disabledItem).toBeDisabled();
    expect(disabledItem).toHaveAttribute('title', editor.lut.importRecipeDisabled);
    expect(screen.queryByText(editor.widenBadgeRgb)).not.toBeInTheDocument();
  });

  it('SaveRecipeSheet は通常・見本・プリセットの全モードで単独・マスク付き adjust.lut_3d を既定除外・無効表示する', () => {
    // 単独 LUT
    const { unmount } = render(<SaveRecipeSheet closeAfter={null} />);
    let checkboxes = screen.getAllByRole('checkbox') as HTMLInputElement[];
    expect(checkboxes[0]?.checked).toBe(true);
    expect(checkboxes[1]?.checked).toBe(false);
    expect(checkboxes[1]).toBeDisabled();
    expect(screen.getByText(saveRecipe.unsupportedLutReason)).toBeInTheDocument();
    unmount();

    // マスク付き（layer.blend ラップ）LUT を parseBackboneUnits でも maskedAdjust として認識し、3 モード除外
    const wrappedDoc = {
      order: [1, 2, 3, 4],
      nodes: {
        1: makeNode(1, 'adjust.exposure', [{ from: 'input', id: 0 }], true, { ev: 0.2 }),
        2: makeNode(
          2,
          'adjust.lut_3d',
          [
            { from: 'node', id: 1 },
            { from: 'input', id: 1 },
          ],
          true,
          { intensity: 80, colorSpace: 'working' },
        ),
        3: makeNode(3, 'mask.solid', [], true, { width: 100, height: 100, value: 255 }),
        4: makeNode(
          4,
          'layer.blend',
          [
            { from: 'node', id: 1 },
            { from: 'node', id: 2 },
            { from: 'node', id: 3 },
          ],
          true,
          { mode: 'normal', opacity: 100, offset: { x: 0, y: 0 } },
        ),
      },
      outputs: [
        {
          id: 0,
          from: { from: 'node' as const, id: 4 },
          format: { type: 'keep' as const },
          quantize: null,
          expand: { type: 'one' as const },
        },
      ],
    };
    const units = parseBackboneUnits(wrappedDoc);
    expect(units[1]?.kind).toBe('maskedAdjust');
    expect(units[1]?.primaryId).toBe(2);

    act(() => {
      useEditorStore.setState({ doc: wrappedDoc });
    });

    // 通常
    const w1 = render(<SaveRecipeSheet closeAfter={null} />);
    checkboxes = screen.getAllByRole('checkbox') as HTMLInputElement[];
    expect(checkboxes[0]?.checked).toBe(true);
    expect(checkboxes[1]?.checked).toBe(false);
    expect(checkboxes[1]).toBeDisabled();
    expect(screen.getByText(saveRecipe.unsupportedLutReason)).toBeInTheDocument();
    w1.unmount();

    // プリセット
    const w2 = render(<SaveRecipeSheet closeAfter={null} presetDefaults />);
    checkboxes = screen.getAllByRole('checkbox') as HTMLInputElement[];
    expect(checkboxes[0]?.checked).toBe(true);
    expect(checkboxes[1]?.checked).toBe(false);
    expect(checkboxes[1]).toBeDisabled();
    w2.unmount();

    // レシピ見本
    act(() => {
      useEditorStore.setState({
        recipe: {
          id: 9,
          name: 'Sample',
          description: '',
          bindings: [],
          preSteps: [],
          savedFormat: null,
          withFormat: false,
        } as never,
      });
    });
    render(<SaveRecipeSheet closeAfter={null} />);
    checkboxes = screen.getAllByRole('checkbox') as HTMLInputElement[];
    expect(checkboxes[0]?.checked).toBe(true);
    expect(checkboxes[1]?.checked).toBe(false);
    expect(checkboxes[1]).toBeDisabled();
  });

  it('requestExportLutCube は非許可操作通知・photo.2024 語幹保持・二重実行抑止・lutBusy 公開を行う', async () => {
    vi.mocked(checkEditLutExportable).mockResolvedValueOnce({
      exportable: false,
      blockingOps: ['filter.gaussian_blur'],
    });
    await requestExportLutCube();
    expect(pickCubeExportLocation).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBe(
      editor.lut.exportBlocked(editor.ops['filter.gaussian_blur']!.name),
    );

    act(() => {
      useEditorStore.setState({
        item: {
          id: 1,
          title: 'photo.2024',
          kind: 'image',
          ext: 'png',
          mime: 'image/png',
          sizeBytes: 100,
          width: 100,
          height: 100,
          hash: 'aa',
        } as never,
      });
    });
    let resolveExport!: (v: { path: string; sizeBytes: number; size: number }) => void;
    vi.mocked(checkEditLutExportable).mockResolvedValueOnce({
      exportable: true,
      blockingOps: [],
    });
    vi.mocked(pickCubeExportLocation).mockResolvedValueOnce('/tmp/photo.2024.cube');
    vi.mocked(exportEditLutCube).mockReturnValueOnce(
      new Promise((r) => {
        resolveExport = r;
      }),
    );

    const p1 = requestExportLutCube();
    await waitFor(() => {
      expect(exportEditLutCube).toHaveBeenCalledTimes(1);
      expect(useEditorStore.getState().lutBusy).toBe(true);
      expect(IMAGE_EDITOR.ui.lutExportState?.()?.exporting).toBe(true);
    });
    // 二重クリックは 1 回に抑止
    await requestExportLutCube();
    expect(checkEditLutExportable).toHaveBeenCalledTimes(2);
    expect(exportEditLutCube).toHaveBeenCalledWith(
      'sess-lut',
      '/tmp/photo.2024.cube',
      33,
      'photo.2024',
    );
    resolveExport({ path: '/tmp/photo.2024.cube', sizeBytes: 1234, size: 33 });
    await p1;
    expect(useEditorStore.getState().lutBusy).toBe(false);
    expect(useNoticeStore.getState().message).toBe(editor.lut.exportDone);
  });

  it('requestAttachLut3d は事前 upto 捕捉・viewport 欠落通知・セッション切替時の通知抑止を行う', async () => {
    // キャンセル時は IPC を呼ばない
    vi.mocked(pickCubeLutFile).mockResolvedValueOnce(null);
    await requestAttachLut3d();
    expect(pickCubeLutFile).toHaveBeenCalledTimes(1);
    expect(attachEditLut3d).not.toHaveBeenCalled();

    // viewport null は無言終了せずエラー通知
    vi.mocked(pickCubeLutFile).mockResolvedValueOnce('/tmp/a.cube');
    mockViewport = null;
    await requestAttachLut3d();
    expect(useNoticeStore.getState().message).toBe(editor.lut.importFailed(editor.lut.noViewport));

    // 送信前に upto=3 を捕捉し、待機中に pushedCount が 7 へ進んでも upto=3 を渡す
    mockViewport = {
      type: 'image',
      frame: 0,
      rect: null,
      scale: 1,
      interacting: false,
      focus: null,
    };
    mockPushedCount = 3;
    let resolveAttach!: (v: EditStepResultDto) => void;
    vi.mocked(pickCubeLutFile).mockResolvedValueOnce('/tmp/b.cube');
    vi.mocked(attachEditLut3d).mockReturnValueOnce(
      new Promise((r) => {
        resolveAttach = r;
      }),
    );
    const p = requestAttachLut3d();
    await waitFor(() => expect(attachEditLut3d).toHaveBeenCalledTimes(1));
    mockPushedCount = 7;
    resolveAttach({} as EditStepResultDto);
    await p;
    expect(mockApplyExternal).toHaveBeenCalledWith(
      'sess-lut',
      {},
      mockViewport,
      expect.objectContaining({ upto: 3 }),
    );

    // 遅延応答中にセッションが切り替わったら適用も notify も走らない
    mockApplyExternal.mockClear();
    useNoticeStore.getState().clear();
    let resolveStale!: (v: EditStepResultDto) => void;
    vi.mocked(pickCubeLutFile).mockResolvedValueOnce('/tmp/c.cube');
    vi.mocked(attachEditLut3d).mockReturnValueOnce(
      new Promise((r) => {
        resolveStale = r;
      }),
    );
    const pStale = requestAttachLut3d();
    await waitFor(() => expect(attachEditLut3d).toHaveBeenCalledTimes(2));
    act(() => {
      useEditorStore.setState({ session: 'sess-other' });
    });
    resolveStale({} as EditStepResultDto);
    await pStale;
    expect(mockApplyExternal).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBeNull();
  });
});
