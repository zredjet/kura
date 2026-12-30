import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
import type { EditNodeDto } from '../../ipc/edit';
import { createRecipe, listRecipes, replaceRecipe } from '../../ipc/recipes';
import { useAudioStore } from '../editor/audio/audioStore';
import { useEditorStore } from '../editor/editorStore';
import { useImageStore } from '../editor/image/imageStore';
import { DEFAULT_AUDIO_TRIM_PRE_STEP } from './recipeModel';
import { SaveRecipeSheet } from './SaveRecipeSheet';

vi.mock('../../ipc/recipes', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/recipes')>()),
  createRecipe: vi.fn(async () => 101),
  replaceRecipe: vi.fn(async () => null),
  listRecipes: vi.fn(async () => []),
}));

describe('SaveRecipeSheet（M32a ML・無音自動トリム）', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    vi.mocked(listRecipes).mockResolvedValue([]);
  });

  afterEach(() => {
    useEditorStore.setState({
      phase: 'closed',
      session: null,
      kind: null,
      item: null,
      source: null,
      doc: { order: [], nodes: {}, outputs: [] },
      recipe: null,
      sheet: null,
      pendingSteps: false,
      layersUnfolded: false,
    });
    useImageStore.setState({ view: null });
    useAudioStore.setState({ view: null });
  });

  it('Vision ML マスクを持つレイヤーを含めると ML バッジを表示し、既定でチェック対象にする', () => {
    const blank: EditNodeDto = {
      id: 1,
      op: 'image.blank',
      v: 1,
      enabled: true,
      inputs: [],
      params: { width: 64, height: 64, color: [0, 0, 0, 0] },
      log: null,
    } as EditNodeDto;
    const blend: EditNodeDto = {
      id: 2,
      op: 'layer.blend',
      v: 1,
      enabled: true,
      inputs: [
        { from: 'node', id: 1 },
        { from: 'input', id: 0 },
        { from: 'input', id: 1 },
      ],
      params: { mode: 'normal', composite: 'over', opacity: 1, offset: { x: 0, y: 0 } },
      log: null,
    } as unknown as EditNodeDto;

    useEditorStore.setState({
      phase: 'open',
      session: 'sess-ml',
      kind: 'image',
      source: { kind: 'image', width: 64, height: 64, frames: null, format: 'rgba8', audio: null },
      doc: {
        order: [1, 2],
        nodes: { 1: blank, 2: blend },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 2 },
            format: { type: 'to', format: 'png', options: {} },
            expand: { type: 'one' },
          },
        ],
      },
      recipe: null,
      pendingSteps: false,
      layersUnfolded: false,
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 64,
        frames: [],
        format: 'rgba8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [],
        layers: {
          layers: [
            {
              id: 2,
              name: '背景',
              kind: 'image',
              visible: true,
              opacity: 1,
              mode: 'normal',
              composite: 'over',
              offset: { x: 0, y: 0 },
              locked: false,
              effectivelyLocked: false,
              parentId: null,
              depth: 0,
              hasMask: true,
              maskRef: { node: 2, port: 2 },
              mlMaskGenerator: 'vision.foreground/1',
              fixedInput: 1,
              effectsCount: 0,
              text: null,
              shape: null,
              adjustOp: null,
              blendClipped: false,
              hasSelection: false,
              isolated: false,
              expanded: true,
              childCount: 0,
            },
          ],
          canvas: { width: 64, height: 64 },
        },
      } as unknown as NonNullable<ReturnType<typeof useImageStore.getState>['view']>,
    });

    render(<SaveRecipeSheet closeAfter={null} />);
    expect(screen.getByText(ja.saveRecipe.mlIncludedBadge)).toBeInTheDocument();
    expect(screen.getByText(ja.recipes.mlBadge('vision.foreground/1'))).toBeInTheDocument();
  });

  it('音声ドキュメントでは無音自動トリムのチェックを出して preSteps を保存し、操作 0 件＋形式指定でも保存できる', async () => {
    useEditorStore.setState({
      phase: 'open',
      session: 'sess-audio',
      kind: 'audio',
      source: {
        kind: 'audio',
        width: 0,
        height: 0,
        frames: null,
        format: 'wav',
        audio: {
          rate: 48_000,
          channels: 2,
          frames: 48_000,
          bits: 32,
          float: true,
          loop: null,
          decoder: 'wav-kura-dec/1',
          lazy: true,
        },
      },
      doc: {
        order: [],
        nodes: {},
        outputs: [
          {
            id: 0,
            from: { from: 'input', id: 0 },
            format: { type: 'to', format: 'ogg', options: { quality: 5 } },
            expand: { type: 'one' },
          },
        ],
      },
      recipe: null,
      pendingSteps: false,
      layersUnfolded: false,
    });

    render(<SaveRecipeSheet closeAfter={null} />);
    const checkbox = screen.getByRole('checkbox', {
      name: new RegExp(ja.saveRecipe.audioTrimSilence),
    });
    fireEvent.click(checkbox);
    const nameInput = screen.getByLabelText(ja.saveRecipe.name);
    fireEvent.change(nameInput, { target: { value: '無音トリム Ogg' } });
    fireEvent.click(screen.getByRole('button', { name: ja.saveRecipe.save }));

    await waitFor(() => {
      expect(createRecipe).toHaveBeenCalledWith(
        '無音トリム Ogg',
        '',
        expect.objectContaining({
          session: 'sess-audio',
          keep: [],
          withFormat: true,
          preSteps: [DEFAULT_AUDIO_TRIM_PRE_STEP],
        }),
      );
    });
    expect(replaceRecipe).not.toHaveBeenCalled();
  });
});
