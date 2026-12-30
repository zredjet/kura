import { render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
import { formatCount } from '../../lib/format';
import { useApplyStore } from './applyStore';
import { ApplySheet } from './ApplySheet';

vi.mock('../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/items')>()),
  getItems: vi.fn(async () => []),
}));

describe('ApplySheet（L3 unchecked 重複除外）', () => {
  it('同一アイテムが複数 note 群に含まれても未確認件数を重複カウントしない', () => {
    useApplyStore.setState({
      phase: 'ready',
      source: { type: 'recipe', id: 1 },
      recipeName: '無音トリム＋終わりから',
      mlInputs: [],
      preSteps: [],
      retry: false,
      items: [10],
      hadUnits: false,
      mode: 'overwrite',
      nameTemplate: '{名前} のコピー',
      includeDrafts: false,
      draftCount: 0,
      done: 1,
      total: 1,
      error: null,
      starting: false,
      precheck: {
        total: 1,
        missing: [],
        apply: [10],
        skips: [],
        unchecked: [
          { state: 'pending', code: 'AudioTrimSilence', message: '無音範囲', items: [10] },
          { state: 'pending', code: 'NoLength', message: '長さ未確定', items: [10] },
        ],
        outputs: [],
        losses: [],
        composed: [],
        disk: { newBytes: 0, replacedBytes: 0 },
        memoryPeak: 0,
        memoryBudget: 64 * 1024 * 1024,
        bound: [],
        notes: [],
        sheet: null,
      },
    });

    render(<ApplySheet />);
    expect(screen.getByText(ja.batch.unchecked(formatCount(1)))).toBeInTheDocument();
  });
});
