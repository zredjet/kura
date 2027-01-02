import { render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { recipes } from '../../i18n/ja/workflows/recipes';
import { getRecipe, type RecipeDto } from '../../ipc/recipes';
import { useRecipeStore } from './recipeStore';
import { RecipeView } from './RecipeView';

vi.mock('../../ipc/recipes', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/recipes')>()),
  getRecipe: vi.fn(),
}));

afterEach(() => {
  vi.clearAllMocks();
  useRecipeStore.setState({ list: [], renaming: null });
});

describe('RecipeView（M32a バッジと見本編集制限）', () => {
  it('ML レシピでは ML バッジと説明を表示し、［見本で編集…］を無効化する', async () => {
    vi.mocked(getRecipe).mockResolvedValue({
      id: 21,
      name: '被写体切り抜き',
      description: '',
      kind: 'each',
      graph: {
        schema: 6,
        rules: 1,
        inputs: [{ id: 0, role: 'primary', decode: {} }],
        nodes: [],
        outputs: [
          {
            id: 0,
            from: { input: 0, port: 0 },
            format: { type: 'to', format: 'png', options: {} },
          },
        ],
      },
      bindings: [],
      mlInputs: [
        {
          slot: 'subject_mask',
          generator: 'vision.foreground/1',
          paramsJson: {},
          decode: {},
        },
      ],
      preSteps: [],
      notes: [],
      problem: null,
      createdAt: 1,
      updatedAt: 1,
    } as unknown as RecipeDto);

    render(<RecipeView id={21} />);
    await screen.findByText('被写体切り抜き');
    expect(screen.getByText(recipes.mlBadge('vision.foreground/1'))).toBeInTheDocument();
    expect(screen.getByText(recipes.editWithSampleMlNote)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: recipes.editWithSample })).toBeDisabled();
  });

  it('音声の無音自動トリム事前解析レシピでは事前解析バッジを表示し、［見本で編集…］は有効のまま', async () => {
    vi.mocked(getRecipe).mockResolvedValue({
      id: 22,
      name: '無音トリム正規化',
      description: '',
      kind: 'each',
      graph: {
        schema: 6,
        rules: 1,
        inputs: [{ id: 0, role: 'primary', decode: {} }],
        nodes: [],
        outputs: [
          {
            id: 0,
            from: { input: 0, port: 0 },
            format: { type: 'to', format: 'ogg', options: { quality: 5 } },
          },
        ],
      },
      bindings: [],
      mlInputs: [],
      preSteps: [
        {
          type: 'audioTrimSilence',
          thresholdDb: -60,
          minSilenceMs: 100,
          padMs: 10,
        },
      ],
      notes: [],
      problem: null,
      createdAt: 1,
      updatedAt: 1,
    } as unknown as RecipeDto);

    render(<RecipeView id={22} />);
    await screen.findByText('無音トリム正規化');
    expect(screen.getByText(recipes.preStepSilenceBadge)).toBeInTheDocument();
    expect(screen.getByText(new RegExp(recipes.kindAudio))).toBeInTheDocument();
    expect(screen.getByRole('button', { name: recipes.editWithSample })).toBeEnabled();
  });
});
