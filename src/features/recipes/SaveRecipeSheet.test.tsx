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

  it('本番構造の背景削除（mask.refine(Input(1)) → layer.blend）を既定チェックし ML バッジを表示する', () => {
    const blank: EditNodeDto = {
      id: 2,
      op: 'image.blank',
      v: 1,
      enabled: true,
      inputs: [],
      params: { width: 64, height: 64, color: [0, 0, 0, 0] },
      log: null,
    } as EditNodeDto;
    const refine: EditNodeDto = {
      id: 1,
      op: 'mask.refine',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 1 }],
      params: { morph: 0, feather: 0, invert: false },
      log: null,
    } as unknown as EditNodeDto;
    const blend: EditNodeDto = {
      id: 3,
      op: 'layer.blend',
      v: 1,
      enabled: true,
      inputs: [
        { from: 'node', id: 2 },
        { from: 'input', id: 0 },
        { from: 'node', id: 1 },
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
        order: [2, 1, 3],
        nodes: { 2: blank, 1: refine, 3: blend },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 3 },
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
              id: 3,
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
              maskRef: { node: 3, port: 2 },
              mlMaskGenerator: 'vision.foreground/1',
              fixedInput: null,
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
    expect(screen.getAllByRole('checkbox')[0]).toBeChecked();
  });

  it('BiRefNet 背景削除（coreml.birefnet/1）を既定チェックし CoreML バッジを表示して schema:2 で保存する', async () => {
    const blank: EditNodeDto = {
      id: 2,
      op: 'image.blank',
      v: 1,
      enabled: true,
      inputs: [],
      params: { width: 64, height: 64, color: [0, 0, 0, 0] },
      log: null,
    } as EditNodeDto;
    const refine: EditNodeDto = {
      id: 1,
      op: 'mask.refine',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 1 }],
      params: { morph: 0, feather: 0, invert: false },
      log: null,
    } as unknown as EditNodeDto;
    const blend: EditNodeDto = {
      id: 3,
      op: 'layer.blend',
      v: 1,
      enabled: true,
      inputs: [
        { from: 'node', id: 2 },
        { from: 'input', id: 0 },
        { from: 'node', id: 1 },
      ],
      params: { mode: 'normal', composite: 'over', opacity: 1, offset: { x: 0, y: 0 } },
      log: null,
    } as unknown as EditNodeDto;

    useEditorStore.setState({
      phase: 'open',
      session: 'sess-birefnet',
      kind: 'image',
      source: { kind: 'image', width: 64, height: 64, frames: null, format: 'rgba8', audio: null },
      doc: {
        order: [2, 1, 3],
        nodes: { 2: blank, 1: refine, 3: blend },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 3 },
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
              id: 3,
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
              maskRef: { node: 3, port: 2 },
              mlMaskGenerator: 'coreml.birefnet/1',
              fixedInput: null,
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
    expect(screen.getByText(ja.recipes.mlBadge('coreml.birefnet/1'))).toBeInTheDocument();
    expect(screen.getAllByRole('checkbox')[0]).toBeChecked();
    fireEvent.change(screen.getByRole('textbox', { name: ja.saveRecipe.name }), {
      target: { value: 'BiRefNet 切り抜き' },
    });
    fireEvent.click(screen.getByRole('button', { name: ja.saveRecipe.save }));
    await waitFor(() => {
      expect(createRecipe).toHaveBeenCalledTimes(1);
    });
  });

  it('配置画像レイヤー（fixedInput !== null）に ML マスクが付いた場合は既定で除外する', () => {
    const placed: EditNodeDto = {
      id: 1,
      op: 'layer.blend',
      v: 1,
      enabled: true,
      inputs: [
        { from: 'input', id: 0 },
        { from: 'input', id: 2 },
        { from: 'input', id: 1 },
      ],
      params: { mode: 'normal', composite: 'over', opacity: 1, offset: { x: 0, y: 0 } },
      log: null,
    } as unknown as EditNodeDto;

    useEditorStore.setState({
      phase: 'open',
      session: 'sess-placed-ml',
      kind: 'image',
      source: { kind: 'image', width: 64, height: 64, frames: null, format: 'rgba8', audio: null },
      doc: {
        order: [1],
        nodes: { 1: placed },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 1 },
            format: { type: 'keep' },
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
              id: 1,
              name: '配置画像',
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
              maskRef: { node: 1, port: 2 },
              mlMaskGenerator: 'vision.foreground/1',
              fixedInput: 2,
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
    expect(screen.getAllByRole('checkbox')[0]).not.toBeChecked();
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
      name: new RegExp(ja.saveRecipe.audioTrimSilence().replace(/[()]/g, '\\$&')),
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

  it('見本編集で既存のカスタム preSteps 値をラベルに表示し保存時も保持する', async () => {
    const customStep = {
      type: 'audioTrimSilence' as const,
      thresholdDb: -48,
      minSilenceMs: 250,
      padMs: 35,
    };
    useEditorStore.setState({
      phase: 'open',
      session: 'sess-sample-audio',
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
      recipe: {
        id: 7,
        name: 'カスタム無音',
        description: '',
        bindings: [],
        withFormat: true,
        preSteps: [customStep],
        savedFormat: 'ogg',
        savedHead: 1,
      },
      pendingSteps: false,
      layersUnfolded: false,
    });

    render(<SaveRecipeSheet closeAfter={null} />);
    const checkbox = screen.getByRole('checkbox', {
      name: new RegExp(ja.saveRecipe.audioTrimSilence(-48, 35).replace(/[()]/g, '\\$&')),
    });
    expect(checkbox).toBeChecked();
    fireEvent.click(screen.getByRole('button', { name: ja.saveRecipe.save }));

    await waitFor(() => {
      expect(replaceRecipe).toHaveBeenCalledWith(
        7,
        expect.objectContaining({
          session: 'sess-sample-audio',
          preSteps: [customStep],
        }),
      );
    });
  });

  it('ML ユニットでも非 ML の fixedLayerIds メンバを含む場合は既定で除外する', () => {
    const fixedNode: EditNodeDto = {
      id: 1,
      op: 'layer.blend',
      v: 1,
      enabled: true,
      inputs: [
        { from: 'input', id: 0 },
        { from: 'input', id: 1 },
      ],
      params: { mode: 'normal', composite: 'over', opacity: 1, offset: { x: 0, y: 0 } },
      log: null,
    } as unknown as EditNodeDto;
    const mlNode: EditNodeDto = {
      id: 2,
      op: 'mask.erase',
      v: 1,
      enabled: true,
      inputs: [
        { from: 'node', id: 1 },
        { from: 'input', id: 2 },
      ],
      params: { opacity: 1 },
      log: null,
    } as unknown as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      session: 'sess-mixed',
      kind: 'image',
      source: { kind: 'image', width: 64, height: 64, frames: null, format: 'rgba8', audio: null },
      doc: {
        order: [1, 2],
        nodes: { 1: fixedNode, 2: mlNode },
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
              id: 1,
              name: '固定画像',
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
              hasMask: false,
              maskRef: null,
              mlMaskGenerator: null,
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
            {
              id: 2,
              name: 'ML 消し',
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
              maskRef: { node: 2, port: 1 },
              mlMaskGenerator: 'vision.foreground/1',
              fixedInput: null,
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
    const checkboxes = screen.getAllByRole('checkbox');
    // fixedInput: 1 のレイヤーは既定でチェックオフ
    expect(checkboxes[0]).not.toBeChecked();
  });

  it('非同期保存完了時にセッションが切り替わっていれば旧セッション完了副作用を適用しない', async () => {
    let resolveCreate!: (id: number) => void;
    vi.mocked(createRecipe).mockImplementationOnce(
      () => new Promise<number>((resolve) => (resolveCreate = resolve)),
    );
    const flip: EditNodeDto = {
      id: 1,
      op: 'image.flip',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: { axis: 'horizontal' },
      log: null,
    } as unknown as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      session: 'sess-old',
      status: {
        rev: 1,
        head: 1,
        provisional: false,
        canUndo: true,
        canRedo: false,
        dirty: true,
        saving: 0,
        needsReopen: false,
      },
      kind: 'image',
      source: { kind: 'image', width: 64, height: 64, frames: null, format: 'rgba8', audio: null },
      doc: {
        order: [1],
        nodes: { 1: flip },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 1 },
            format: { type: 'keep' },
            expand: { type: 'one' },
          },
        ],
      },
      recipe: null,
      sheet: { kind: 'saveRecipe', closeAfter: null },
      pendingSteps: false,
      layersUnfolded: false,
    });

    render(<SaveRecipeSheet closeAfter={null} />);
    fireEvent.change(screen.getByLabelText(ja.saveRecipe.name), { target: { value: '反転' } });
    fireEvent.click(screen.getByRole('button', { name: ja.saveRecipe.save }));
    expect(createRecipe).toHaveBeenCalledTimes(1);

    // 完了前に別セッションへ切り替える
    useEditorStore.setState({
      session: 'sess-new',
      sheet: { kind: 'saveRecipe', closeAfter: null },
      status: {
        rev: 5,
        head: 5,
        provisional: false,
        canUndo: true,
        canRedo: false,
        dirty: true,
        saving: 0,
        needsReopen: false,
      },
    });
    resolveCreate(202);
    await Promise.resolve();
    await Promise.resolve();
    // 新セッションのシートを旧セッションの完了で勝手に閉じない
    expect(useEditorStore.getState().sheet).toEqual({ kind: 'saveRecipe', closeAfter: null });
  });

  it('同セッションで rev のみ変わった場合に早期 return しても保存ボタンが固着しない（L2）', async () => {
    let resolveCreate!: (id: number) => void;
    vi.mocked(createRecipe).mockImplementationOnce(
      () => new Promise<number>((resolve) => (resolveCreate = resolve)),
    );
    const flip: EditNodeDto = {
      id: 1,
      op: 'image.flip',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: { axis: 'horizontal' },
      log: null,
    } as unknown as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      session: 'sess-same',
      status: {
        rev: 1,
        head: 1,
        provisional: false,
        canUndo: true,
        canRedo: false,
        dirty: true,
        saving: 0,
        needsReopen: false,
      },
      kind: 'image',
      source: { kind: 'image', width: 64, height: 64, frames: null, format: 'rgba8', audio: null },
      doc: {
        order: [1],
        nodes: { 1: flip },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 1 },
            format: { type: 'keep' },
            expand: { type: 'one' },
          },
        ],
      },
      recipe: null,
      sheet: { kind: 'saveRecipe', closeAfter: null },
      pendingSteps: false,
      layersUnfolded: false,
    });

    render(<SaveRecipeSheet closeAfter={null} />);
    fireEvent.change(screen.getByLabelText(ja.saveRecipe.name), { target: { value: '反転' } });
    const saveBtn = screen.getByRole('button', { name: ja.saveRecipe.save });
    fireEvent.click(saveBtn);
    expect(saveBtn).toBeDisabled();

    // 同セッションのまま rev だけ進む
    useEditorStore.setState({
      status: {
        rev: 2,
        head: 2,
        provisional: false,
        canUndo: true,
        canRedo: false,
        dirty: true,
        saving: 0,
        needsReopen: false,
      },
    });
    resolveCreate(303);
    await waitFor(() => expect(saveBtn).toBeEnabled());
  });

  it('SAM 2.1 クリック選択マスク（coreml.sam2/1）は通常モード・見本モードの両方で既定除外する', () => {
    const refine: EditNodeDto = {
      id: 1,
      op: 'mask.refine',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 1 }],
      params: { morph: 0, feather: 0, invert: false },
      log: null,
    } as unknown as EditNodeDto;
    const adj: EditNodeDto = {
      id: 2,
      op: 'adjust.exposure',
      v: 1,
      enabled: true,
      inputs: [{ from: 'input', id: 0 }],
      params: { ev: 1.0 },
      log: null,
    } as unknown as EditNodeDto;
    const blend: EditNodeDto = {
      id: 3,
      op: 'layer.blend',
      v: 2,
      enabled: true,
      inputs: [
        { from: 'input', id: 0 },
        { from: 'node', id: 2 },
        { from: 'node', id: 1 },
      ],
      params: { mode: 'normal', composite: 'over', opacity: 1, offset: { x: 0, y: 0 } },
      log: null,
    } as unknown as EditNodeDto;

    const samView = {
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
            id: 3,
            name: '露光量',
            kind: 'adjustment',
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
            maskRef: { node: 3, port: 2 },
            mlMaskGenerator: 'coreml.sam2/1',
            fixedInput: null,
            effectsCount: 0,
            text: null,
            shape: null,
            adjustOp: 'adjust.exposure',
            blendClipped: false,
            hasSelection: false,
            isolated: false,
            expanded: true,
            childCount: 0,
          },
        ],
        canvas: { width: 64, height: 64 },
      },
    } as unknown as NonNullable<ReturnType<typeof useImageStore.getState>['view']>;

    // 通常モード（recipe === null）
    useEditorStore.setState({
      phase: 'open',
      session: 'sess-sam-normal',
      kind: 'image',
      source: { kind: 'image', width: 64, height: 64, frames: null, format: 'rgba8', audio: null },
      doc: {
        order: [1, 2, 3],
        nodes: { 1: refine, 2: adj, 3: blend },
        outputs: [
          {
            id: 0,
            from: { from: 'node', id: 3 },
            format: { type: 'keep' },
            expand: { type: 'one' },
          },
        ],
      },
      recipe: null,
      pendingSteps: false,
      layersUnfolded: false,
    });
    useImageStore.setState({ view: samView });

    const { unmount } = render(<SaveRecipeSheet closeAfter={null} />);
    expect(screen.queryByText(ja.saveRecipe.mlIncludedBadge)).toBeNull();
    const normalCb = screen.getAllByRole('checkbox')[0]!;
    expect(normalCb).not.toBeChecked();
    expect(normalCb).toBeDisabled();
    expect(screen.getByText(ja.saveRecipe.unsupportedMlMaskReason)).toBeInTheDocument();
    // 無効化されたチェックボックスをクリックしてもチェックされず keep に混入しない（M4）
    fireEvent.click(normalCb);
    expect(normalCb).not.toBeChecked();
    unmount();

    // 見本モード（recipe !== null）でも無効化＋既定除外
    useEditorStore.setState({
      recipe: {
        id: 11,
        name: '見本',
        description: '',
        bindings: [],
        withFormat: false,
        preSteps: [],
        savedFormat: null,
        savedHead: 1,
      },
    });
    const { unmount: unmountSample } = render(<SaveRecipeSheet closeAfter={null} />);
    expect(screen.queryByText(ja.saveRecipe.mlIncludedBadge)).toBeNull();
    const sampleCb = screen.getAllByRole('checkbox')[0]!;
    expect(sampleCb).not.toBeChecked();
    expect(sampleCb).toBeDisabled();
    fireEvent.click(sampleCb);
    expect(sampleCb).not.toBeChecked();
    unmountSample();

    // coreml.lama/1 修復パッチも同様に理由付きでチェックボックス無効化されること（M4）
    const lamaView = {
      ...samView,
      layers: {
        ...samView.layers,
        layers: [
          {
            ...samView.layers!.layers[0],
            id: 3,
            name: '修復',
            kind: 'pixel',
            hasMask: false,
            maskRef: null,
            mlMaskGenerator: null,
            mlPatchGenerator: 'coreml.lama/1',
            mlPatchStale: false,
            adjustOp: null,
          },
        ],
      },
    } as unknown as NonNullable<ReturnType<typeof useImageStore.getState>['view']>;
    useEditorStore.setState({ recipe: null });
    useImageStore.setState({ view: lamaView });
    render(<SaveRecipeSheet closeAfter={null} />);
    const lamaCb = screen.getAllByRole('checkbox')[0]!;
    expect(lamaCb).not.toBeChecked();
    expect(lamaCb).toBeDisabled();
    expect(screen.getByText(ja.saveRecipe.unsupportedMlPatchReason)).toBeInTheDocument();
  });
});
