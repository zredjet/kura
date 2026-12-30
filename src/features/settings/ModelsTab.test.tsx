import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { askConfirm } from '../../components/Overlay/overlayStore';
import { ja } from '../../i18n/ja';
import { pickModelFolder } from '../../ipc/dialogs';
import {
  cancelMlModel,
  deleteMlModel,
  downloadMlModel,
  importLocalMlModel,
  listMlModels,
  type MlModelProgressEvent,
  type MlModelsSnapshotDto,
  onMlModelProgress,
} from '../../ipc/mlModels';
import { ModelsTab } from './ModelsTab';

vi.mock('@tauri-apps/api/path', () => ({ homeDir: async () => '/Users/me' }));
vi.mock('../../ipc/library', () => ({ revealPath: vi.fn(async () => null) }));
vi.mock('../../ipc/dialogs', () => ({ pickModelFolder: vi.fn(async () => null) }));
vi.mock('../../components/Overlay/overlayStore', () => ({
  askConfirm: vi.fn(async () => true),
}));
vi.mock('../../ipc/mlModels', () => ({
  listMlModels: vi.fn(),
  downloadMlModel: vi.fn(async () => null),
  cancelMlModel: vi.fn(async () => null),
  importLocalMlModel: vi.fn(),
  deleteMlModel: vi.fn(async () => null),
  onMlModelProgress: vi.fn(),
}));

const tm = ja.settings.models;

function sampleSnapshot(overrides?: Partial<MlModelsSnapshotDto>): MlModelsSnapshotDto {
  return {
    vision: {
      available: true,
      displayName: 'Apple Vision（被写体・人物選択）',
      summary: 'OS 標準フレームワークを使用（追加ダウンロード不要・0 MB）',
    },
    models: [
      {
        id: 'coreml.lama/1',
        displayName: 'LaMa 修復',
        summary: '内容に応じた修復',
        license: 'Apache-2.0',
        licenseNotice: null,
        upstreamRepo: 'https://huggingface.co/heypatkay/solume-big-lama-coreml',
        commitSha: 'c4358e4356b4c576a7fbfaabf27b5ffd5d9d7758',
        downloadBytes: 103_392_693,
        estimatedDiskBytes: 103_809_024,
        status: { state: 'notInstalled' },
      },
      {
        id: 'coreml.sam2/1',
        displayName: 'SAM 2.1 クリック選択',
        summary: 'クリック選択モデル',
        license: 'Apache-2.0',
        licenseNotice: null,
        upstreamRepo: 'https://huggingface.co/apple/coreml-sam2.1-tiny',
        commitSha: '39ae0a8a83e5e6cd196e804bf7cccc5f8171f306',
        downloadBytes: 79_644_968,
        estimatedDiskBytes: 79_586_918,
        status: {
          state: 'ready',
          sizeBytes: 79_500_000,
          manifestDigest: 'abcdef0123456789',
          installedAt: 1_700_000_000_000,
          source: 'download',
        },
      },
      {
        id: 'coreml.birefnet/1',
        displayName: 'BiRefNet 高品質切り抜き',
        summary: '高品質背景削除',
        license: 'MIT',
        licenseNotice:
          '学習用データセットの一部に研究・非商用限定のものが含まれる旨が明記されています。',
        upstreamRepo: 'https://huggingface.co/Thuul/birefnet-lite-coreml',
        commitSha: '4b516d95f0034632196f7068caad47a8f8bc8e6a',
        downloadBytes: 99_048_178,
        estimatedDiskBytes: 99_048_178,
        status: { state: 'corrupt', reason: 'installed.json が見つかりません' },
      },
    ],
    totalInstalledBytes: 79_500_000,
    modelsDir: '/Users/me/Library/Application Support/dev.kura.Kura/models',
    ...overrides,
  };
}

describe('ModelsTab', () => {
  let emitProgress: ((ev: MlModelProgressEvent) => void) | null = null;

  beforeEach(() => {
    vi.clearAllMocks();
    emitProgress = null;
    vi.mocked(listMlModels).mockResolvedValue(sampleSnapshot());
    vi.mocked(onMlModelProgress).mockImplementation(async (handler) => {
      emitProgress = handler;
      return () => {
        emitProgress = null;
      };
    });
  });

  it('プライバシーバナー・Apple Vision 行・3 モデルカード・BiRefNet 注記・保存先を表示する', async () => {
    render(<ModelsTab />);
    expect(screen.getByRole('note', { name: tm.privacyTitle })).toBeInTheDocument();
    expect(await screen.findByText('Apple Vision（被写体・人物選択）')).toBeInTheDocument();
    expect(screen.getByText(tm.visionSize)).toBeInTheDocument();

    const lamaCard = screen.getByRole('article', { name: 'LaMa 修復' });
    expect(within(lamaCard).getByText(tm.statusNotInstalled)).toBeInTheDocument();
    expect(within(lamaCard).getByText('Apache-2.0')).toBeInTheDocument();

    const samCard = screen.getByRole('article', { name: 'SAM 2.1 クリック選択' });
    expect(within(samCard).getByText(tm.statusReady)).toBeInTheDocument();

    const birefCard = screen.getByRole('article', { name: 'BiRefNet 高品質切り抜き' });
    expect(within(birefCard).getByText('MIT')).toBeInTheDocument();
    expect(
      within(birefCard).getByText(/学習用データセットの一部に研究・非商用限定/),
    ).toBeInTheDocument();
    expect(within(birefCard).getByText('installed.json が見つかりません')).toBeInTheDocument();
    expect(within(birefCard).getByRole('button', { name: tm.reinstall })).toBeInTheDocument();
    expect(
      screen.getByText('~/Library/Application Support/dev.kura.Kura/models'),
    ).toBeInTheDocument();
  });

  it('ダウンロード開始 → 進捗イベント（ダウンロード中→コンパイル中→完了）でスナップショットを再取得する', async () => {
    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.download }));
    await waitFor(() => expect(downloadMlModel).toHaveBeenCalledWith('coreml.lama/1'));

    act(() => {
      emitProgress?.({
        modelId: 'coreml.lama/1',
        phase: 'downloading',
        bytesDownloaded: 50_000_000,
        totalBytes: 100_000_000,
        currentFile: 'LaMa512.mlpackage/Data/com.apple.CoreML/weights/weight.bin',
        message: null,
      });
    });
    expect(within(lamaCard).getByRole('progressbar')).toHaveAttribute('aria-valuenow', '50');
    expect(within(lamaCard).getByText(/ダウンロード中 50%/)).toBeInTheDocument();

    act(() => {
      emitProgress?.({
        modelId: 'coreml.lama/1',
        phase: 'compiling',
        bytesDownloaded: 100_000_000,
        totalBytes: 100_000_000,
        currentFile: 'LaMa512.mlmodelc',
        message: 'LaMa512.mlmodelc をコンパイル中…',
      });
    });
    expect(within(lamaCard).getByText('LaMa512.mlmodelc をコンパイル中…')).toBeInTheDocument();

    const updated = sampleSnapshot();
    const updatedLama = updated.models[0];
    if (!updatedLama) throw new Error('missing sample lama entry');
    updatedLama.status = {
      state: 'ready',
      sizeBytes: 99_000_000,
      manifestDigest: '11223344',
      installedAt: 1_700_000_001_000,
      source: 'download',
    };
    vi.mocked(listMlModels).mockResolvedValueOnce(updated);

    act(() => {
      emitProgress?.({
        modelId: 'coreml.lama/1',
        phase: 'completed',
        bytesDownloaded: 100_000_000,
        totalBytes: 100_000_000,
        currentFile: null,
        message: null,
      });
    });

    await waitFor(() => expect(within(lamaCard).getByText(tm.statusReady)).toBeInTheDocument());
  });

  it('ダウンロード中にキャンセルを押すと ml_models_cancel を呼ぶ', async () => {
    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.download }));
    await waitFor(() => expect(downloadMlModel).toHaveBeenCalledWith('coreml.lama/1'));

    const cancelBtn = await within(lamaCard).findByRole('button', { name: tm.cancel });
    fireEvent.click(cancelBtn);
    await waitFor(() => expect(cancelMlModel).toHaveBeenCalledWith('coreml.lama/1'));
  });

  it('ローカルから読み込みでフォルダを選び ml_models_import_local を呼ぶ', async () => {
    vi.mocked(pickModelFolder).mockResolvedValueOnce('/Users/me/Downloads/LaMa512.mlpackage');
    const baseLama = sampleSnapshot().models[0];
    if (!baseLama) throw new Error('missing sample lama entry');
    const readyEntry = {
      ...baseLama,
      status: {
        state: 'ready' as const,
        sizeBytes: 99_000_000,
        manifestDigest: 'abcd',
        installedAt: 1_700_000_002_000,
        source: 'local_import',
      },
    };
    vi.mocked(importLocalMlModel).mockResolvedValueOnce(readyEntry);
    const afterImport = sampleSnapshot();
    afterImport.models[0] = readyEntry;
    vi.mocked(listMlModels)
      .mockResolvedValueOnce(sampleSnapshot())
      .mockResolvedValueOnce(afterImport);

    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.importLocal }));

    await waitFor(() =>
      expect(importLocalMlModel).toHaveBeenCalledWith(
        'coreml.lama/1',
        '/Users/me/Downloads/LaMa512.mlpackage',
      ),
    );
    await waitFor(() => expect(within(lamaCard).getByText(tm.sourceLocal)).toBeInTheDocument());
  });

  it('削除は確認ダイアログ経由で実行され、キャンセル時は削除しない', async () => {
    vi.mocked(askConfirm).mockResolvedValueOnce(false);
    render(<ModelsTab />);
    const samCard = await screen.findByRole('article', { name: 'SAM 2.1 クリック選択' });
    fireEvent.click(within(samCard).getByRole('button', { name: tm.delete }));
    await waitFor(() => expect(askConfirm).toHaveBeenCalledTimes(1));
    expect(deleteMlModel).not.toHaveBeenCalled();

    vi.mocked(askConfirm).mockResolvedValueOnce(true);
    fireEvent.click(within(samCard).getByRole('button', { name: tm.delete }));
    await waitFor(() => expect(deleteMlModel).toHaveBeenCalledWith('coreml.sam2/1'));
  });

  it('ダウンロード失敗イベントでエラーバナーと再試行ボタンを表示する', async () => {
    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.download }));
    await waitFor(() => expect(downloadMlModel).toHaveBeenCalledTimes(1));

    act(() => {
      emitProgress?.({
        modelId: 'coreml.lama/1',
        phase: 'failed',
        bytesDownloaded: 0,
        totalBytes: 100,
        currentFile: null,
        message: 'SHA-256 が一致しません',
      });
    });

    const alert = await within(lamaCard).findByRole('alert');
    expect(alert).toHaveTextContent('SHA-256 が一致しません');
    fireEvent.click(within(alert).getByRole('button', { name: tm.retry }));
    await waitFor(() => expect(downloadMlModel).toHaveBeenCalledTimes(2));
  });
});
