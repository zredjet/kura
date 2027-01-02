import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { batch } from '../../i18n/ja/workflows/recipes';
import { startBatch } from '../../ipc/batch';
import { formatCount } from '../../lib/format';
import { useSettingsStore } from '../../stores/settingsStore';
import { closeApply, startApply, useApplyStore } from './applyStore';
import { ApplySheet } from './ApplySheet';

vi.mock('../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/items')>()),
  getItems: vi.fn(async () => []),
}));

vi.mock('../../ipc/batch', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/batch')>()),
  startBatch: vi.fn(async () => 99),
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
    expect(screen.getByText(batch.unchecked(formatCount(1)))).toBeInTheDocument();
  });

  it('precheck.modelUnavailable 時に警告と［AIモデル設定を開く］ボタンを表示し設定の models タブへ遷移する', () => {
    const showSpy = vi.spyOn(useSettingsStore.getState(), 'show');
    useApplyStore.setState({
      phase: 'ready',
      source: { type: 'recipe', id: 2 },
      recipeName: '高品質切り抜き（BiRefNet）',
      mlInputs: [
        { slot: 'subject_mask', generator: 'coreml.birefnet/1', paramsJson: {}, decode: {} },
      ],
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
        unchecked: [],
        outputs: [],
        losses: [],
        composed: [],
        disk: { newBytes: 0, replacedBytes: 0 },
        memoryPeak: 0,
        memoryBudget: 64 * 1024 * 1024,
        bound: [],
        notes: [],
        sheet: null,
        modelUnavailable: 'BiRefNet モデルが未導入です（設定 › AIモデル から導入してください）',
      },
    });

    render(<ApplySheet />);
    expect(
      screen.getByText('BiRefNet モデルが未導入です（設定 › AIモデル から導入してください）'),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: batch.openModelsSettings }));
    expect(showSpy).toHaveBeenCalledWith('models');
    expect(useApplyStore.getState().phase).toBe('closed');
    showSpy.mockRestore();
  });

  it('starting 中は設定誘導ボタンを無効化し、シート閉鎖後の古い startApply 完了を無視する', async () => {
    let resolveBatch!: (job: number) => void;
    vi.mocked(startBatch).mockImplementationOnce(
      () =>
        new Promise((res) => {
          resolveBatch = res;
        }),
    );
    useApplyStore.setState({
      phase: 'ready',
      source: { type: 'recipe', id: 2 },
      recipeName: '高品質切り抜き（BiRefNet）',
      mlInputs: [
        { slot: 'subject_mask', generator: 'coreml.birefnet/1', paramsJson: {}, decode: {} },
      ],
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
      starting: true,
      precheck: {
        total: 1,
        missing: [],
        apply: [10],
        skips: [],
        unchecked: [],
        outputs: [],
        losses: [],
        composed: [],
        disk: { newBytes: 0, replacedBytes: 0 },
        memoryPeak: 0,
        memoryBudget: 64 * 1024 * 1024,
        bound: [],
        notes: [],
        sheet: null,
        modelUnavailable: 'BiRefNet モデルが未導入です',
      },
    });

    render(<ApplySheet />);
    expect(screen.getByRole('button', { name: batch.openModelsSettings })).toBeDisabled();

    // startApply 実行中に閉じて開き直した場合、古い完了が新状態を上書きしないこと
    useApplyStore.setState({ starting: false });
    const run = startApply();
    expect(useApplyStore.getState().starting).toBe(true);
    closeApply();
    useApplyStore.setState({ phase: 'ready', starting: false, recipeName: '新しいレシピ' });
    resolveBatch(123);
    await run;
    expect(useApplyStore.getState().phase).toBe('ready');
    expect(useApplyStore.getState().recipeName).toBe('新しいレシピ');
  });
});
