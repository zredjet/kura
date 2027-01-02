import { fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { editorCore } from '../../../i18n/ja/editor/core';
import { saveRecipe } from '../../../i18n/ja/workflows/recipes';
import type { EditNodeDto } from '../../../ipc/edit';
import type { ItemSummaryDto } from '../../../ipc/items';
import type { RecipeSummaryDto } from '../../../ipc/recipes';
import { useRecipeStore } from '../../recipes/recipeStore';
import { SaveRecipeSheet } from '../../recipes/SaveRecipeSheet';
import { applyPreset, autoAdjustNode, sendParam, useEditorStore } from '../editorStore';
import { ImageMeta, ImageOps, ImageTools } from './ImageParts';
import { startCompare, stopCompare, useImageStore } from './imageStore';

vi.mock('../editorStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../editorStore')>()),
  applyPreset: vi.fn(() => true),
  autoAdjustNode: vi.fn(),
  sendParam: vi.fn(),
}));

vi.mock('./imageStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./imageStore')>()),
  startCompare: vi.fn(async () => undefined),
  stopCompare: vi.fn(),
}));

vi.mock('../../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../../ipc/items')>()),
  getItemDetail: vi.fn(async () => ({ originalName: 'hero.png' })),
}));

const t = editorCore;

afterEach(() => {
  vi.clearAllMocks();
  useEditorStore.setState({
    phase: 'closed',
    kind: null,
    item: null,
    source: null,
    selected: null,
    recipe: null,
    sheet: null,
  });
  useImageStore.setState({ view: null, compare: null });
  useRecipeStore.setState({ list: [] });
});

describe('画像の右パネル（ImageOps）', () => {
  it('引数の欄の既定値は今の出力の大きさ（点を「指定する」にすると中央）', () => {
    const pivot = {
      id: 4,
      op: 'meta.set_pivot',
      v: 1,
      enabled: true,
      inputs: [],
      params: { pivot: null },
      log: null,
    } as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 7, title: 'hero', ext: 'png', kind: 'image' } as ItemSummaryDto,
      doc: { order: [4], nodes: { 4: pivot }, outputs: [] },
      selected: 4,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgba8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [],
      },
    });
    render(<ImageOps />);
    fireEvent.click(screen.getByRole('switch', { name: t.specifyParam('ピボット') }));
    expect(sendParam).toHaveBeenLastCalledWith(4, 'pivot', {
      kind: 'set',
      value: { x: 32, y: 16 },
    });
    // 出力の行は画像の形式の表から組む
    expect(screen.getByRole('combobox', { name: t.output })).toHaveValue('keep');
  });

  it('レベル補正・ホワイトバランスでは 1 枚画像のときだけ［自動］を出し、押下で autoAdjustNode を呼ぶ', () => {
    const levels = {
      id: 10,
      op: 'adjust.levels',
      v: 1,
      enabled: true,
      inputs: [],
      params: {},
      log: null,
    } as EditNodeDto;
    const wb = {
      id: 11,
      op: 'adjust.white_balance',
      v: 1,
      enabled: true,
      inputs: [],
      params: {},
      log: null,
    } as EditNodeDto;
    const exp = {
      id: 12,
      op: 'adjust.exposure',
      v: 1,
      enabled: true,
      inputs: [],
      params: { ev: 0 },
      log: null,
    } as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 7, title: 'hero', ext: 'png', kind: 'image' } as ItemSummaryDto,
      source: { kind: 'image', width: 64, height: 32, frames: null, format: 'rgba8', audio: null },
      doc: { order: [10, 11, 12], nodes: { 10: levels, 11: wb, 12: exp }, outputs: [] },
      selected: 10,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [{ index: 0, x: 0, y: 0, w: 64, h: 32, durationMs: null }],
        format: 'rgba8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [],
      },
    });
    const { rerender } = render(<ImageOps />);
    const levelsBtn = screen.getByRole('button', { name: t.autoAdjustLabel('レベル補正') });
    fireEvent.click(levelsBtn);
    expect(autoAdjustNode).toHaveBeenCalledWith(10);

    // ホワイトバランスでも表示・押下できる
    useEditorStore.setState({ selected: 11 });
    rerender(<ImageOps />);
    const wbBtn = screen.getByRole('button', { name: t.autoAdjustLabel('ホワイトバランス') });
    fireEvent.click(wbBtn);
    expect(autoAdjustNode).toHaveBeenCalledWith(11);

    // 対応外の操作（露出）には出さない
    useEditorStore.setState({ selected: 12 });
    rerender(<ImageOps />);
    expect(screen.queryByRole('button', { name: /自動補正/ })).toBeNull();

    // フレームの列（source.kind === 'frames' や複数フレーム）では出さない
    useEditorStore.setState({
      selected: 10,
      source: { kind: 'frames', width: 64, height: 32, frames: 3, format: 'rgba8', audio: null },
    });
    rerender(<ImageOps />);
    expect(screen.queryByRole('button', { name: /自動補正/ })).toBeNull();
  });

  it('Display P3 のときメタ行に Display P3 を出し、色の引数の見本とグラデーションも display-p3 になる', () => {
    const canvasOp = {
      id: 20,
      op: 'image.canvas',
      v: 1,
      enabled: true,
      inputs: [],
      params: { rect: { x: 0, y: 0, w: 64, h: 32 }, fill: [255, 0, 0, 255] },
      log: null,
    } as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 7, title: 'p3', ext: 'png', kind: 'image' } as ItemSummaryDto,
      doc: { order: [20], nodes: { 20: canvasOp }, outputs: [] },
      selected: 20,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgba8',
        colorSpace: 'display-p3',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [],
      },
    });
    const { container } = render(
      <>
        <ImageMeta />
        <ImageOps />
      </>,
    );
    expect(screen.getByText(/Display P3/)).toBeInTheDocument();
    const swatchBtn = screen.getByRole('button', { name: /広げた部分の色/ });
    const swatchFill = swatchBtn.querySelector('span');
    expect(swatchFill?.getAttribute('style')).toContain('color(display-p3 1 0 0)');
    // ピッカーを開くと色相・彩度などのグラデーションが in display-p3 to right で描かれる
    fireEvent.click(swatchBtn);
    const gradients = Array.from(container.querySelectorAll('span[style*="linear-gradient"]')).map(
      (el) => el.getAttribute('style') ?? '',
    );
    expect(gradients.length).toBeGreaterThanOrEqual(3);
    expect(gradients.every((g) => g.includes('linear-gradient(in display-p3 to right,'))).toBe(
      true,
    );
  });

  it('非対応 ICC プロファイル（名前あり・無名とも）は保存警告に混ぜずに警告欄へ出す', () => {
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 8, title: 'adobe', ext: 'png', kind: 'image' } as ItemSummaryDto,
      doc: { order: [], nodes: {}, outputs: [] },
      selected: null,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgb8',
        colorSpace: 'srgb',
        unmanagedColorProfile: { name: 'Adobe RGB (1998)' },
        fallback: null,
        nodes: [],
      },
    });
    const { rerender } = render(<ImageOps />);
    expect(screen.getByText(t.unmanagedColorProfile('Adobe RGB (1998)'))).toBeInTheDocument();
    expect(useEditorStore.getState().warnings).toEqual([]);

    // 破損・無名 ICC（name: null）でも警告が消えない
    useImageStore.setState({
      view: {
        ...useImageStore.getState().view!,
        unmanagedColorProfile: { name: null },
      },
    });
    rerender(<ImageOps />);
    expect(screen.getByText(t.unmanagedColorProfile(null))).toBeInTheDocument();
  });

  it('プリセットは通常モードで画像 each レシピのみ抽出・挿入でき、レシピ見本モードでは非表示（C7）', () => {
    const recipes: RecipeSummaryDto[] = [
      {
        id: 1,
        name: 'フィルム調',
        description: '暖色カーブ',
        kind: 'each',
        nodes: 2,
        ops: ['adjust.white_balance', 'adjust.curves'],
        bindings: 0,
        mlInputs: [],
        preSteps: [],
        createdAt: 0,
        updatedAt: 0,
      },
      {
        id: 2,
        name: '音声マスタリング',
        description: '',
        kind: 'each',
        nodes: 1,
        ops: ['audio.normalize'],
        bindings: 0,
        mlInputs: [],
        preSteps: [],
        createdAt: 0,
        updatedAt: 0,
      },
      {
        id: 3,
        name: 'スプライト結合',
        description: '',
        kind: 'merge',
        nodes: 1,
        ops: ['sprite.pack_grid'],
        bindings: 0,
        mlInputs: [],
        preSteps: [],
        createdAt: 0,
        updatedAt: 0,
      },
    ];
    useRecipeStore.setState({ list: recipes });
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 7, title: 'photo', ext: 'png', kind: 'image' } as ItemSummaryDto,
      doc: {
        order: [1],
        nodes: {
          1: {
            id: 1,
            op: 'adjust.exposure',
            v: 1,
            enabled: true,
            inputs: [],
            params: { ev: 0 },
            log: null,
          },
        },
        outputs: [],
      },
      selected: 1,
      recipe: null,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgba8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [],
      },
    });

    const { rerender } = render(<ImageOps />);
    const presetBtn = screen.getByRole('button', { name: t.preset.button });
    fireEvent.click(presetBtn);
    const pop = screen.getByRole('dialog', { name: t.preset.title });
    // 画像 each レシピのみ出る（音声・merge は除外）
    expect(within(pop).getByText('フィルム調')).toBeInTheDocument();
    expect(within(pop).getByText('ホワイトバランス → トーンカーブ')).toBeInTheDocument();
    expect(within(pop).queryByText('音声マスタリング')).toBeNull();
    expect(within(pop).queryByText('スプライト結合')).toBeNull();

    // クリックで applyPreset(1)
    fireEvent.click(within(pop).getByRole('button', { name: /フィルム調/ }));
    expect(applyPreset).toHaveBeenCalledWith(1);

    // レシピ見本モード（recipe !== null）では［プリセット］ボタン自体を出さない（C7）
    useEditorStore.setState({
      recipe: {
        id: 99,
        name: '見本',
        description: '',
        bindings: [],
        withFormat: false,
        preSteps: [],
        savedHead: 1,
        savedFormat: null,
      },
    });
    rerender(<ImageOps />);
    expect(screen.queryByRole('button', { name: t.preset.button })).toBeNull();
  });

  it('形式拡張バッジ（RGB へ）と理由注記は最初に拡張する 1 ノードだけに出し、操作を追加でも事前バッジを出す', () => {
    const exp = {
      id: 1,
      op: 'adjust.exposure',
      v: 1,
      enabled: true,
      inputs: [],
      params: { ev: 0 },
      log: null,
    } as EditNodeDto;
    const wb = {
      id: 2,
      op: 'adjust.white_balance',
      v: 1,
      enabled: true,
      inputs: [],
      params: {},
      log: null,
    } as EditNodeDto;
    const cb = {
      id: 3,
      op: 'adjust.color_balance',
      v: 1,
      enabled: true,
      inputs: [],
      params: {},
      log: null,
    } as EditNodeDto;
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      item: { id: 7, title: 'gray', ext: 'png', kind: 'image' } as ItemSummaryDto,
      doc: { order: [1, 2, 3], nodes: { 1: exp, 2: wb, 3: cb }, outputs: [] },
      selected: 2,
      issues: [],
      warnings: [],
    });
    useImageStore.setState({
      view: {
        rev: 1,
        level: 0,
        fullWidth: 64,
        fullHeight: 32,
        frames: [],
        format: 'rgb8',
        colorSpace: 'srgb',
        unmanagedColorProfile: null,
        fallback: null,
        nodes: [
          { id: 1, inFormat: 'gray8', outFormat: 'gray8', mappableFromOutput: true },
          { id: 2, inFormat: 'gray8', outFormat: 'rgb8', mappableFromOutput: true },
          { id: 3, inFormat: 'rgb8', outFormat: 'rgb8', mappableFromOutput: true },
        ],
      },
    });

    const { rerender } = render(<ImageOps />);
    // スタック上で RGB へ バッジが付くのはノード 2 の 1 件だけ、かつ展開ボディ内に理由注記がある
    expect(screen.getAllByText(t.widenBadgeRgb)).toHaveLength(1);
    expect(
      screen.getByText(t.widenNoteGrayToRgb('グレー 8 ビット', 'RGB 8 ビット')),
    ).toBeInTheDocument();

    // ノード 1（出力 gray8）を選択した状態で「操作を追加」を開くと、RGB へ 事前バッジが付く
    useEditorStore.setState({ selected: 1 });
    rerender(<ImageOps />);
    fireEvent.click(screen.getByRole('button', { name: t.addOp }));
    const pop = screen.getByRole('dialog', { name: t.addOpMenu });
    const wbAddBtn = within(pop).getByRole('menuitem', { name: /^ホワイトバランス/ });
    expect(wbAddBtn).toHaveTextContent(t.widenBadgeRgb);
  });

  it('上部ツールバーの比較ホールドボタン（元・操作の前）が動作し、分割ワイプボタンは存在しない', () => {
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      doc: {
        order: [1],
        nodes: {
          1: {
            id: 1,
            op: 'adjust.exposure',
            v: 1,
            enabled: true,
            inputs: [],
            params: {},
            log: null,
          },
        },
        outputs: [],
      },
      selected: 1,
    });
    useImageStore.setState({ compare: null, crop: null });

    render(<ImageTools />);
    const orig = screen.getByRole('button', { name: t.compare.originalLabel });
    const before = screen.getByRole('button', { name: t.compare.beforeOpLabel });
    expect(orig).toBeEnabled();
    expect(before).toBeEnabled();
    // M7: Space キーが画像エディタの一時手のひらに横取りされないよう data-key-owner を持つ
    expect(orig).toHaveAttribute('data-key-owner', 'true');
    expect(before).toHaveAttribute('data-key-owner', 'true');
    // 分割ワイプボタンは置かない
    expect(screen.queryByRole('button', { name: /分割|ワイプ/ })).toBeNull();

    fireEvent.pointerDown(orig, { button: 0, pointerId: 1 });
    expect(startCompare).toHaveBeenCalledWith('original', 'pointer');
    useImageStore.setState({
      compare: { mode: 'original', node: null, source: 'pointer', opName: null },
    });
    fireEvent.pointerUp(orig, { pointerId: 1 });
    expect(stopCompare).toHaveBeenCalledOnce();
  });

  it('WB スポイト待機中は比較ボタンが無効になり、ホールド中に無効化へ遷移すると自動解除される（C4・M7）', () => {
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      doc: {
        order: [1],
        nodes: {
          1: {
            id: 1,
            op: 'adjust.white_balance',
            v: 1,
            enabled: true,
            inputs: [],
            params: {},
            log: null,
          },
        },
        outputs: [],
      },
      selected: 1,
    });
    useImageStore.setState({
      compare: { mode: 'original', node: null, source: 'pointer', opName: null },
      crop: null,
      whiteBalancePick: null,
    });
    const { rerender } = render(<ImageTools />);
    expect(screen.getByRole('button', { name: t.compare.originalLabel })).toBeEnabled();

    // WB スポイト開始 → 比較ボタンは無効化され、ポインタ比較中なら自動解除される
    useImageStore.setState({ whiteBalancePick: { node: 1, inNodeSpace: true } });
    rerender(<ImageTools />);
    expect(screen.getByRole('button', { name: t.compare.originalLabel })).toBeDisabled();
    expect(screen.getByRole('button', { name: t.compare.beforeOpLabel })).toBeDisabled();
    expect(stopCompare).toHaveBeenCalledOnce();
    useImageStore.setState({ whiteBalancePick: null, compare: null });
  });

  it('SaveRecipeSheet の presetDefaults では有効な調整・効果のみを既定チェックし出力形式はオフにする', () => {
    useEditorStore.setState({
      phase: 'open',
      kind: 'image',
      session: 'sess-1',
      recipe: null,
      doc: {
        order: [1, 2, 3],
        nodes: {
          1: { id: 1, op: 'image.crop', v: 1, enabled: true, inputs: [], params: {}, log: null },
          2: {
            id: 2,
            op: 'adjust.exposure',
            v: 1,
            enabled: true,
            inputs: [],
            params: { ev: 1 },
            log: null,
          },
          3: {
            id: 3,
            op: 'filter.vignette',
            v: 1,
            enabled: true,
            inputs: [],
            params: {},
            log: null,
          },
        },
        outputs: [
          {
            id: 0,
            from: { from: 'input', id: 0 },
            format: { type: 'to', format: 'webp' },
            expand: { type: 'one' },
          },
        ] as never,
      },
      pendingSteps: false,
    });

    render(<SaveRecipeSheet closeAfter={null} presetDefaults />);
    expect(screen.getByRole('heading', { name: saveRecipe.presetTitle })).toBeInTheDocument();
    const checkboxes = screen.getAllByRole('checkbox');
    // 1: 切り抜き（幾何）はオフ、2: 露出・3: ビネットはオン
    expect(checkboxes[0]).not.toBeChecked();
    expect(checkboxes[1]).toBeChecked();
    expect(checkboxes[2]).toBeChecked();
    // 出力の形式スイッチはオフが既定
    expect(screen.getByRole('switch')).not.toBeChecked();
  });
});
