import { describe, expect, it, vi } from 'vitest';

import { recipeMenu as ja_recipeMenu } from '../../i18n/ja/workflows/recipes';
import type { RecipeSummaryDto } from '../../ipc/recipes';
import { isImagePresetRecipe } from '../editor/image/PresetPopover';
import { recipeMenu } from '../sidebar/RecipeList';

function summary(over: Partial<RecipeSummaryDto> = {}): RecipeSummaryDto {
  return {
    id: 1,
    name: 'テスト',
    description: '',
    kind: 'each',
    nodes: 1,
    ops: ['adjust.exposure'],
    bindings: 0,
    mlInputs: [],
    preSteps: [],
    createdAt: 1,
    updatedAt: 1,
    ...over,
  };
}

describe('M32a recipe guards', () => {
  it('isImagePresetRecipe は mlInputs / preSteps を持つレシピを除外する', () => {
    expect(isImagePresetRecipe(summary())).toBe(true);
    expect(
      isImagePresetRecipe(
        summary({
          mlInputs: [
            {
              slot: 'subject_mask',
              generator: 'vision.foreground/1',
              paramsJson: {},
              decode: {},
            },
          ],
        }),
      ),
    ).toBe(false);
    expect(
      isImagePresetRecipe(
        summary({
          preSteps: [
            {
              type: 'audioTrimSilence',
              thresholdDb: -60,
              minSilenceMs: 100,
              padMs: 10,
            },
          ],
        }),
      ),
    ).toBe(false);
  });

  it('recipeMenu は mlInputs を持つレシピの「見本で編集…」を無効化する', () => {
    const plain = recipeMenu(summary(), vi.fn());
    const plainEdit = plain.find(
      (e) =>
        typeof e === 'object' &&
        e !== null &&
        'label' in e &&
        e.label === ja_recipeMenu.editWithSample,
    );
    expect(
      plainEdit && typeof plainEdit === 'object' && 'disabled' in plainEdit && plainEdit.disabled,
    ).toBe(false);

    const ml = recipeMenu(
      summary({
        mlInputs: [
          {
            slot: 'subject_mask',
            generator: 'vision.foreground/1',
            paramsJson: {},
            decode: {},
          },
        ],
      }),
      vi.fn(),
    );
    const mlEdit = ml.find(
      (e) =>
        typeof e === 'object' &&
        e !== null &&
        'label' in e &&
        e.label === ja_recipeMenu.editWithSample,
    );
    expect(mlEdit && typeof mlEdit === 'object' && 'disabled' in mlEdit && mlEdit.disabled).toBe(
      true,
    );
  });
});
