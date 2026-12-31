import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
import { useEditorStore } from './editorStore';
import { AddOpPopover } from './AddOpPopover';
import { SaveRecipeSheet } from '../recipes/SaveRecipeSheet';
import { requestAttachLut3d, requestExportLutCube } from './editorSave';
import { pickCubeExportLocation, pickCubeLutFile } from '../../ipc/dialogs';
import { checkEditLutExportable, exportEditLutCube } from '../../ipc/edit';
import { useNoticeStore } from '../../stores/noticeStore';
import type { EditNodeDto } from '../../ipc/edit';

vi.mock('./editorStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./editorStore')>();
  return {
    ...actual,
    editorSession: () => actual.useEditorStore.getState().session,
  };
});

vi.mock('../../ipc/dialogs', () => ({
  pickCubeLutFile: vi.fn(),
  pickCubeExportLocation: vi.fn(),
  pickPsdSaveLocation: vi.fn(),
}));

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
    useNoticeStore.getState().clear();
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      session: 'sess-lut',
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
    useEditorStore.setState({ phase: 'closed', session: null, recipe: null, sheet: null });
  });

  it('AddOpPopover の調整分類に「3D LUT (.cube) を読み込む…」を出し、レシピ見本モードでは無効化する', () => {
    const { rerender } = render(<AddOpPopover />);
    fireEvent.click(screen.getByRole('button', { name: ja.editor.addOp }));
    const item = screen.getByRole('menuitem', { name: ja.editor.lut.importMenu });
    expect(item).toBeEnabled();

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
    rerender(<AddOpPopover />);
    const disabledItem = screen.getByRole('menuitem', {
      name: new RegExp(ja.editor.lut.importMenu.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')),
    });
    expect(disabledItem).toBeDisabled();
    expect(disabledItem).toHaveAttribute('title', ja.editor.lut.importRecipeDisabled);
  });

  it('SaveRecipeSheet は通常・見本・プリセットの全モードで adjust.lut_3d を既定除外・無効表示する', () => {
    // 通常モード
    const { unmount } = render(<SaveRecipeSheet closeAfter={null} />);
    let checkboxes = screen.getAllByRole('checkbox') as HTMLInputElement[];
    expect(checkboxes[0]?.checked).toBe(true); // adjust.exposure
    expect(checkboxes[1]?.checked).toBe(false); // adjust.lut_3d
    expect(checkboxes[1]).toBeDisabled();
    expect(screen.getByText(ja.saveRecipe.unsupportedLutReason)).toBeInTheDocument();
    unmount();

    // プリセットモード
    const u2 = render(<SaveRecipeSheet closeAfter={null} presetDefaults />);
    checkboxes = screen.getAllByRole('checkbox') as HTMLInputElement[];
    expect(checkboxes[0]?.checked).toBe(true);
    expect(checkboxes[1]?.checked).toBe(false);
    expect(checkboxes[1]).toBeDisabled();
    u2.unmount();

    // レシピ見本モード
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

  it('requestExportLutCube は非許可操作を日本語名トーストで知らせ、許可済みなら書き出す', async () => {
    vi.mocked(checkEditLutExportable).mockResolvedValueOnce({
      exportable: false,
      blockingOps: ['filter.gaussian_blur'],
    });
    await requestExportLutCube();
    expect(pickCubeExportLocation).not.toHaveBeenCalled();
    expect(useNoticeStore.getState().message).toBe(
      ja.editor.lut.exportBlocked(ja.editor.ops['filter.gaussian_blur']!.name),
    );

    vi.mocked(checkEditLutExportable).mockResolvedValueOnce({
      exportable: true,
      blockingOps: [],
    });
    vi.mocked(pickCubeExportLocation).mockResolvedValueOnce('/tmp/out.cube');
    vi.mocked(exportEditLutCube).mockResolvedValueOnce({
      path: '/tmp/out.cube',
      sizeBytes: 1234,
      size: 33,
    });
    await requestExportLutCube();
    await waitFor(() => {
      expect(exportEditLutCube).toHaveBeenCalledWith('sess-lut', '/tmp/out.cube', 33, 'photo');
    });
    expect(useNoticeStore.getState().message).toBe(ja.editor.lut.exportDone);
  });

  it('requestAttachLut3d はダイアログキャンセル時に IPC を呼ばない', async () => {
    vi.mocked(pickCubeLutFile).mockResolvedValueOnce(null);
    await requestAttachLut3d();
    expect(pickCubeLutFile).toHaveBeenCalledTimes(1);
  });
});
