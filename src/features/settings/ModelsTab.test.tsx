import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { askConfirm } from '../../components/Overlay/overlayStore';
import { jaApp } from '../../i18n/ja/app';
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
import { IpcError } from '../../ipc/result';
import { notify } from '../../stores/noticeStore';

vi.mock('@tauri-apps/api/path', () => ({ homeDir: async () => '/Users/me' }));
vi.mock('../../ipc/library', () => ({ revealPath: vi.fn(async () => null) }));
vi.mock('../../ipc/dialogs', () => ({ pickModelFolder: vi.fn(async () => null) }));
vi.mock('../../stores/noticeStore', () => ({ notify: vi.fn() }));
vi.mock('../../components/Overlay/overlayStore', () => ({
  askConfirm: vi.fn(async () => true),
}));
vi.mock('../../ipc/mlModels', () => ({
  listMlModels: vi.fn(),
  downloadMlModel: vi.fn(async () => 1),
  cancelMlModel: vi.fn(async () => true),
  importLocalMlModel: vi.fn(),
  deleteMlModel: vi.fn(async () => null),
  onMlModelProgress: vi.fn(),
}));

const tm = jaApp.settings.models;
const ts = jaApp.settings;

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
        lastError: null,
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
        lastError: null,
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
        lastError: null,
      },
    ],
    totalInstalledBytes: 79_500_000,
    modelsDir: '/Users/me/Library/Application Support/dev.kura.Kura/models',
    modelsDirExists: true,
    ...overrides,
  };
}

describe('ModelsTab', () => {
  let emitProgress: ((ev: MlModelProgressEvent) => void) | null = null;

  beforeEach(() => {
    vi.clearAllMocks();
    emitProgress = null;
    vi.mocked(listMlModels).mockResolvedValue(sampleSnapshot());
    vi.mocked(downloadMlModel).mockResolvedValue(10);
    vi.mocked(cancelMlModel).mockResolvedValue(true);
    vi.mocked(onMlModelProgress).mockImplementation(async (handler) => {
      emitProgress = handler;
      return () => {
        emitProgress = null;
      };
    });
  });

  it('プライバシーバナー・Apple Vision 行・3 モデルカード・BiRefNet 注記・破損時の削除ボタン・保存先を表示する', async () => {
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
    expect(within(birefCard).getByRole('button', { name: tm.delete })).toBeInTheDocument();
    expect(
      screen.getByText('~/Library/Application Support/dev.kura.Kura/models'),
    ).toBeInTheDocument();
  });

  it('modelsDirExists が false のとき「Finder で表示」を無効化する', async () => {
    vi.mocked(listMlModels).mockResolvedValueOnce(sampleSnapshot({ modelsDirExists: false }));
    render(<ModelsTab />);
    await screen.findByRole('article', { name: 'LaMa 修復' });
    expect(screen.getByRole('button', { name: ts.reveal })).toBeDisabled();
  });

  it('ダウンロード開始 → 進捗（確定→不定検証/コンパイルで aria-valuenow 省略→完了）でスナップショットを再取得する', async () => {
    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.download }));
    await waitFor(() => expect(downloadMlModel).toHaveBeenCalledWith('coreml.lama/1'));

    act(() => {
      emitProgress?.({
        runId: 10,
        action: 'download',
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
        runId: 10,
        action: 'download',
        modelId: 'coreml.lama/1',
        phase: 'verifying',
        bytesDownloaded: 100_000_000,
        totalBytes: 100_000_000,
        currentFile: 'LaMa512.mlpackage/Data/com.apple.CoreML/weights/weight.bin',
        message: null,
      });
    });
    // 不定進捗（verifying / compiling）では aria-valuenow を省略する
    expect(within(lamaCard).getByRole('progressbar')).not.toHaveAttribute('aria-valuenow');

    act(() => {
      emitProgress?.({
        runId: 10,
        action: 'download',
        modelId: 'coreml.lama/1',
        phase: 'compiling',
        bytesDownloaded: 100_000_000,
        totalBytes: 100_000_000,
        currentFile: 'LaMa512.mlmodelc',
        message: 'LaMa512.mlmodelc をコンパイル中…',
      });
    });
    expect(within(lamaCard).getByRole('progressbar')).not.toHaveAttribute('aria-valuenow');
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
        runId: 10,
        action: 'download',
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

  it('高速 failed イベントが downloadMlModel 解決より先着しても 0% 固着せずエラー表示になる', async () => {
    let resolveDownload!: (runId: number) => void;
    vi.mocked(downloadMlModel).mockImplementationOnce(
      () =>
        new Promise<number>((resolve) => {
          resolveDownload = resolve;
        }),
    );

    const failedSnap = sampleSnapshot();
    const failedLama = failedSnap.models[0];
    if (!failedLama) throw new Error('missing sample lama entry');
    failedLama.lastError = {
      runId: 25,
      action: 'download',
      message: 'ネットワーク到達不能',
    };
    vi.mocked(listMlModels)
      .mockResolvedValueOnce(sampleSnapshot())
      .mockResolvedValueOnce(failedSnap);

    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.download }));
    await waitFor(() => expect(downloadMlModel).toHaveBeenCalledTimes(1));

    // IPC の解決より先に同一 runId=25 の failed イベントが到着するレース
    act(() => {
      emitProgress?.({
        runId: 25,
        action: 'download',
        modelId: 'coreml.lama/1',
        phase: 'failed',
        bytesDownloaded: 0,
        totalBytes: 100,
        currentFile: null,
        message: 'ネットワーク到達不能',
      });
    });
    await act(async () => {
      resolveDownload(25);
    });

    expect(within(lamaCard).queryByRole('progressbar')).not.toBeInTheDocument();
    const alert = await within(lamaCard).findByRole('alert');
    expect(alert).toHaveTextContent('ネットワーク到達不能');
    expect(within(alert).getByRole('button', { name: tm.retryDownload })).toBeInTheDocument();
  });

  it('古い runId の進捗イベントと順序逆転した古い reload() 応答を無視する', async () => {
    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });

    // runId=20 が完了済みの状態を作る
    act(() => {
      emitProgress?.({
        runId: 20,
        action: 'download',
        modelId: 'coreml.lama/1',
        phase: 'completed',
        bytesDownloaded: 100,
        totalBytes: 100,
        currentFile: null,
        message: null,
      });
    });

    // 古い runId=19 の遅延 downloading イベントは無視される
    act(() => {
      emitProgress?.({
        runId: 19,
        action: 'download',
        modelId: 'coreml.lama/1',
        phase: 'downloading',
        bytesDownloaded: 10,
        totalBytes: 100,
        currentFile: 'stale.bin',
        message: null,
      });
    });
    expect(within(lamaCard).queryByRole('progressbar')).not.toBeInTheDocument();

    // 順序逆転した reload()（古い応答が後から返る）が最新状態を上書きしない
    let resolveOld!: (s: MlModelsSnapshotDto) => void;
    let resolveNew!: (s: MlModelsSnapshotDto) => void;
    vi.mocked(listMlModels)
      .mockImplementationOnce(
        () =>
          new Promise<MlModelsSnapshotDto>((r) => {
            resolveOld = r;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<MlModelsSnapshotDto>((r) => {
            resolveNew = r;
          }),
      );

    // 2 回連続の終端イベントで 2 つの reload を走らせる
    act(() => {
      emitProgress?.({
        runId: 21,
        action: 'download',
        modelId: 'coreml.lama/1',
        phase: 'completed',
        bytesDownloaded: 100,
        totalBytes: 100,
        currentFile: null,
        message: null,
      });
    });
    act(() => {
      emitProgress?.({
        runId: 22,
        action: 'download',
        modelId: 'coreml.lama/1',
        phase: 'completed',
        bytesDownloaded: 100,
        totalBytes: 100,
        currentFile: null,
        message: null,
      });
    });

    const newerSnap = sampleSnapshot();
    const newerLama = newerSnap.models[0];
    if (!newerLama) throw new Error('missing lama');
    newerLama.status = {
      state: 'ready',
      sizeBytes: 103_000_000,
      manifestDigest: 'newnew',
      installedAt: 1_700_000_009_000,
      source: 'download',
    };
    const olderSnap = sampleSnapshot(); // LaMa は notInstalled のまま

    await act(async () => {
      resolveNew(newerSnap);
    });
    await waitFor(() => expect(within(lamaCard).getByText(tm.statusReady)).toBeInTheDocument());

    await act(async () => {
      resolveOld(olderSnap);
    });
    // 古い応答で notInstalled に戻されないこと
    expect(within(lamaCard).getByText(tm.statusReady)).toBeInTheDocument();
  });

  it('ローカル読込・削除失敗後の再試行ボタンはオフライン操作のみ再実行し downloadMlModel を呼ばない', async () => {
    vi.mocked(pickModelFolder).mockResolvedValueOnce('/Users/me/bad_folder');
    vi.mocked(importLocalMlModel).mockRejectedValueOnce(new Error('SHA-256 が一致しません'));

    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.importLocal }));

    const importAlert = await within(lamaCard).findByRole('alert');
    expect(importAlert).toHaveTextContent('SHA-256 が一致しません');
    const retryImportBtn = within(importAlert).getByRole('button', { name: tm.retryImport });
    vi.mocked(pickModelFolder).mockResolvedValueOnce(null);
    fireEvent.click(retryImportBtn);
    await waitFor(() => expect(pickModelFolder).toHaveBeenCalledTimes(2));
    expect(downloadMlModel).not.toHaveBeenCalled();

    // 削除失敗時も再試行は削除のみ実行し、downloadMlModel を絶対に呼ばない
    const samCard = screen.getByRole('article', { name: 'SAM 2.1 クリック選択' });
    vi.mocked(deleteMlModel).mockRejectedValueOnce(new Error('推論で使用中です'));
    fireEvent.click(within(samCard).getByRole('button', { name: tm.delete }));

    const delAlert = await within(samCard).findByRole('alert');
    expect(delAlert).toHaveTextContent('推論で使用中です');
    const retryDelBtn = within(delAlert).getByRole('button', { name: tm.retryDelete });
    vi.mocked(askConfirm).mockResolvedValueOnce(false);
    fireEvent.click(retryDelBtn);
    await waitFor(() => expect(askConfirm).toHaveBeenCalledTimes(2));
    expect(downloadMlModel).not.toHaveBeenCalled();
  });

  it('タブ切替（アンマウント→再マウント）を跨ぐローカル読込完了イベントでコンパイル中固着が解消される', async () => {
    const compilingSnap = sampleSnapshot();
    const lamaEntry = compilingSnap.models[0];
    if (!lamaEntry) throw new Error('missing lama');
    lamaEntry.status = { state: 'compiling', runId: 50, step: 'ローカルモデルを検証中…' };
    vi.mocked(listMlModels).mockResolvedValueOnce(compilingSnap);

    const { unmount } = render(<ModelsTab />);
    const lamaCard1 = await screen.findByRole('article', { name: 'LaMa 修復' });
    expect(within(lamaCard1).getByText(tm.statusCompiling)).toBeInTheDocument();
    unmount();

    // 再マウント時もバックエンドはまだ compiling だが、直後に completed イベントが届いて Ready に遷移する
    vi.mocked(listMlModels).mockResolvedValueOnce(compilingSnap);
    render(<ModelsTab />);
    const lamaCard2 = await screen.findByRole('article', { name: 'LaMa 修復' });
    expect(within(lamaCard2).getByText(tm.statusCompiling)).toBeInTheDocument();

    const readySnap = sampleSnapshot();
    const readyLama = readySnap.models[0];
    if (!readyLama) throw new Error('missing lama');
    readyLama.status = {
      state: 'ready',
      sizeBytes: 99_000_000,
      manifestDigest: 'abcd',
      installedAt: 1_700_000_005_000,
      source: 'local_import',
    };
    vi.mocked(listMlModels).mockResolvedValueOnce(readySnap);

    act(() => {
      emitProgress?.({
        runId: 50,
        action: 'import',
        modelId: 'coreml.lama/1',
        phase: 'completed',
        bytesDownloaded: 100,
        totalBytes: 100,
        currentFile: null,
        message: null,
      });
    });

    await waitFor(() => expect(within(lamaCard2).getByText(tm.statusReady)).toBeInTheDocument());
    expect(within(lamaCard2).getByText(tm.sourceLocal)).toBeInTheDocument();
    expect(notify).toHaveBeenCalledWith(tm.imported('LaMa 修復'));
  });

  it('ローカル読込進行中のアンマウント→再マウント後に failed イベント＋lastError を受けても再ダウンロードを出さずローカル再読込を表示し、delete 完了でダウンロード完了文言を出さない', async () => {
    const compilingSnap = sampleSnapshot();
    const lamaCompiling = compilingSnap.models[0];
    if (!lamaCompiling) throw new Error('missing lama');
    lamaCompiling.status = { state: 'compiling', runId: 60, step: 'ローカルモデルを検証中…' };

    vi.mocked(listMlModels).mockResolvedValueOnce(compilingSnap);
    const { unmount } = render(<ModelsTab />);
    await screen.findByRole('article', { name: 'LaMa 修復' });
    unmount();

    // 再マウント後、ローカル読込失敗の failed イベント＋reload の lastError(action: 'import') を受信
    const failedSnap = sampleSnapshot();
    const lamaFailed = failedSnap.models[0];
    if (!lamaFailed) throw new Error('missing lama');
    lamaFailed.lastError = {
      runId: 60,
      action: 'import',
      message: 'ローカルファイルの SHA-256 が一致しません',
    };
    vi.mocked(listMlModels).mockResolvedValueOnce(compilingSnap).mockResolvedValueOnce(failedSnap);

    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });

    act(() => {
      emitProgress?.({
        runId: 60,
        action: 'import',
        modelId: 'coreml.lama/1',
        phase: 'failed',
        bytesDownloaded: 0,
        totalBytes: 100,
        currentFile: null,
        message: 'ローカルファイルの SHA-256 が一致しません',
      });
    });

    const alert = await within(lamaCard).findByRole('alert');
    expect(alert).toHaveTextContent('ローカルファイルの SHA-256 が一致しません');
    // オフライン操作失敗から「再ダウンロード」は一瞬たりとも表示されないこと
    expect(within(alert).queryByRole('button', { name: tm.retryDownload })).not.toBeInTheDocument();
    const retryImport = within(alert).getByRole('button', { name: tm.retryImport });
    vi.mocked(pickModelFolder).mockResolvedValueOnce(null);
    fireEvent.click(retryImport);
    await waitFor(() => expect(pickModelFolder).toHaveBeenCalledTimes(1));
    expect(downloadMlModel).not.toHaveBeenCalled();

    // バックエンドの delete 完了イベントで「導入が完了しました」ではなく「削除しました」を通知し、
    // reload() で lastError === null になれば古いエラー表示も消える
    vi.mocked(notify).mockClear();
    vi.mocked(listMlModels).mockResolvedValueOnce(sampleSnapshot());
    act(() => {
      emitProgress?.({
        runId: 61,
        action: 'delete',
        modelId: 'coreml.sam2/1',
        phase: 'completed',
        bytesDownloaded: 0,
        totalBytes: 0,
        currentFile: null,
        message: null,
      });
    });
    expect(notify).toHaveBeenCalledWith(tm.deleted('SAM 2.1 クリック選択'));
    expect(notify).not.toHaveBeenCalledWith(tm.downloadCompleted('SAM 2.1 クリック選択'));
    await waitFor(() => expect(within(lamaCard).queryByRole('alert')).not.toBeInTheDocument());
  });

  it('二重クリックでもフォルダピッカーおよびダウンロード開始は 1 回のみ呼ばれる', async () => {
    let resolvePick!: (p: string | null) => void;
    vi.mocked(pickModelFolder).mockImplementationOnce(
      () =>
        new Promise<string | null>((r) => {
          resolvePick = r;
        }),
    );

    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    const importBtn = within(lamaCard).getByRole('button', { name: tm.importLocal });
    fireEvent.click(importBtn);
    fireEvent.click(importBtn);
    expect(pickModelFolder).toHaveBeenCalledTimes(1);
    await act(async () => {
      resolvePick(null);
    });

    let resolveDl!: (runId: number) => void;
    vi.mocked(downloadMlModel).mockImplementationOnce(
      () =>
        new Promise<number>((r) => {
          resolveDl = r;
        }),
    );
    const dlBtn = within(lamaCard).getByRole('button', { name: tm.download });
    fireEvent.click(dlBtn);
    fireEvent.click(dlBtn);
    expect(downloadMlModel).toHaveBeenCalledTimes(1);
    await act(async () => {
      resolveDl(31);
    });
  });

  it('ダウンロード中にキャンセルを押すとキャンセル中表示を維持し、終端で解除される', async () => {
    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.download }));
    await waitFor(() => expect(downloadMlModel).toHaveBeenCalledWith('coreml.lama/1'));

    const cancelBtn = await within(lamaCard).findByRole('button', { name: tm.cancel });
    fireEvent.click(cancelBtn);
    await waitFor(() => expect(cancelMlModel).toHaveBeenCalledWith('coreml.lama/1'));
    expect(within(lamaCard).getByRole('button', { name: tm.canceling })).toBeDisabled();

    act(() => {
      emitProgress?.({
        runId: 10,
        action: 'download',
        modelId: 'coreml.lama/1',
        phase: 'canceled',
        bytesDownloaded: 0,
        totalBytes: 100,
        currentFile: null,
        message: 'キャンセルしました',
      });
    });
    await waitFor(() =>
      expect(within(lamaCard).getByRole('button', { name: tm.download })).toBeInTheDocument(),
    );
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

  it('削除およびローカル読込がキャンセルされたときはエラー枠や再試行ボタンを残さずクリアする', async () => {
    render(<ModelsTab />);
    const samCard = await screen.findByRole('article', { name: 'SAM 2.1 クリック選択' });
    const lamaCard = screen.getByRole('article', { name: 'LaMa 修復' });

    // 1. 削除が canceled イベント + Conflict IPC エラーで中断された場合、エラー枠を残さない
    vi.mocked(deleteMlModel).mockImplementationOnce(async () => {
      emitProgress?.({
        runId: 70,
        action: 'delete',
        modelId: 'coreml.sam2/1',
        phase: 'canceled',
        bytesDownloaded: 0,
        totalBytes: 0,
        currentFile: null,
        message: 'キャンセルしました',
      });
      throw new IpcError({
        code: 'Conflict',
        message: 'AI モデルの操作を中止しました',
      });
    });

    fireEvent.click(within(samCard).getByRole('button', { name: tm.delete }));
    await waitFor(() => expect(deleteMlModel).toHaveBeenCalledWith('coreml.sam2/1'));
    expect(within(samCard).queryByRole('alert')).not.toBeInTheDocument();
    expect(within(samCard).queryByRole('button', { name: tm.retryDelete })).not.toBeInTheDocument();

    // 2. ローカル読込が Conflict でキャンセルされた場合もエラー枠・ローカル再読込ボタンを残さない
    vi.mocked(pickModelFolder).mockResolvedValueOnce('/Users/me/Downloads/LaMa512.mlpackage');
    vi.mocked(importLocalMlModel).mockImplementationOnce(async () => {
      emitProgress?.({
        runId: 71,
        action: 'import',
        modelId: 'coreml.lama/1',
        phase: 'canceled',
        bytesDownloaded: 0,
        totalBytes: 100,
        currentFile: null,
        message: 'キャンセルしました',
      });
      throw new IpcError({
        code: 'Conflict',
        message: 'AI モデルの操作を中止しました',
      });
    });

    fireEvent.click(within(lamaCard).getByRole('button', { name: tm.importLocal }));
    await waitFor(() => expect(importLocalMlModel).toHaveBeenCalledTimes(1));
    expect(within(lamaCard).queryByRole('alert')).not.toBeInTheDocument();
    expect(
      within(lamaCard).queryByRole('button', { name: tm.retryImport }),
    ).not.toBeInTheDocument();
    expect(notify).toHaveBeenCalledWith(tm.importCanceled('LaMa 修復'));
  });

  it('別プロセス等でモデルが ready になったら古い download/import エラーと再試行ボタンを抑止し、delete エラーは保持する', async () => {
    const busySnap = sampleSnapshot();
    const lamaBusy = busySnap.models[0];
    if (!lamaBusy) throw new Error('missing sample lama entry');
    lamaBusy.lastError = {
      runId: 80,
      action: 'download',
      message: '別プロセスで処理中です',
    };

    const readyWithStaleErr = sampleSnapshot();
    const lamaReady = readyWithStaleErr.models[0];
    const samWithDelErr = readyWithStaleErr.models[1];
    if (!lamaReady || !samWithDelErr) throw new Error('missing sample model entry');
    lamaReady.status = {
      state: 'ready',
      sizeBytes: 103_000_000,
      manifestDigest: 'feedface',
      installedAt: 1_700_000_010_000,
      source: 'download',
    };
    lamaReady.lastError = {
      runId: 80,
      action: 'download',
      message: '別プロセスで処理中です',
    };
    samWithDelErr.lastError = {
      runId: 81,
      action: 'delete',
      message: '推論で使用中のため削除できません',
    };

    vi.mocked(listMlModels)
      .mockResolvedValueOnce(busySnap)
      .mockResolvedValueOnce(readyWithStaleErr);

    render(<ModelsTab />);
    const lamaCard = await screen.findByRole('article', { name: 'LaMa 修復' });
    const samCard = screen.getByRole('article', { name: 'SAM 2.1 クリック選択' });

    // 未導入時は download 失敗と再ダウンロードボタンが表示される
    const initialAlert = await within(lamaCard).findByRole('alert');
    expect(initialAlert).toHaveTextContent('別プロセスで処理中です');
    expect(
      within(initialAlert).getByRole('button', { name: tm.retryDownload }),
    ).toBeInTheDocument();

    // 終端イベントをきっかけに再取得して LaMa が ready になると、古い download エラーと再ダウンロードボタンは消える
    act(() => {
      emitProgress?.({
        runId: 82,
        action: 'delete',
        modelId: 'coreml.birefnet/1',
        phase: 'canceled',
        bytesDownloaded: 0,
        totalBytes: 0,
        currentFile: null,
        message: 'キャンセルしました',
      });
    });

    await waitFor(() => expect(within(lamaCard).getByText(tm.statusReady)).toBeInTheDocument());
    expect(within(lamaCard).queryByRole('alert')).not.toBeInTheDocument();
    expect(
      within(lamaCard).queryByRole('button', { name: tm.retryDownload }),
    ).not.toBeInTheDocument();

    // 一方、ready モデルの delete エラーと「もう一度削除」ボタンは正しく表示され続ける
    const samAlert = await within(samCard).findByRole('alert');
    expect(samAlert).toHaveTextContent('推論で使用中のため削除できません');
    expect(within(samAlert).getByRole('button', { name: tm.retryDelete })).toBeInTheDocument();
  });

  it('busy 状態は中立な「処理中…」表示・キャンセル非表示・再読込ボタン・2 秒自動ポーリングで ready 遷移後に停止し、アンマウント時も掃除する', async () => {
    vi.useFakeTimers();
    try {
      const busySnap = sampleSnapshot();
      const lamaBusy = busySnap.models[0];
      if (!lamaBusy) throw new Error('missing sample lama entry');
      lamaBusy.status = { state: 'busy', reason: '別プロセスで処理中…' };
      lamaBusy.lastError = {
        runId: 90,
        action: 'download',
        message: '別プロセスが処理中のため開始できませんでした',
      };

      const readySnap = sampleSnapshot();
      const lamaReady = readySnap.models[0];
      if (!lamaReady) throw new Error('missing sample lama entry');
      lamaReady.status = {
        state: 'ready',
        sizeBytes: 103_000_000,
        manifestDigest: 'deadbeef',
        installedAt: 1_700_000_020_000,
        source: 'download',
      };

      vi.mocked(listMlModels)
        .mockResolvedValueOnce(busySnap)
        .mockResolvedValueOnce(busySnap)
        .mockResolvedValueOnce(readySnap);

      const { unmount } = render(<ModelsTab />);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });

      const lamaCard = screen.getByRole('article', { name: 'LaMa 修復' });
      expect(within(lamaCard).getByText(tm.statusBusy)).toBeInTheDocument();
      expect(within(lamaCard).queryByText(tm.statusCompiling)).not.toBeInTheDocument();
      expect(within(lamaCard).getByText('別プロセスで処理中…')).toBeInTheDocument();
      expect(within(lamaCard).getByRole('progressbar')).not.toHaveAttribute('aria-valuenow');
      expect(within(lamaCard).queryByRole('button', { name: tm.cancel })).not.toBeInTheDocument();
      expect(within(lamaCard).queryByRole('button', { name: tm.download })).not.toBeInTheDocument();
      expect(
        within(lamaCard).queryByRole('button', { name: tm.importLocal }),
      ).not.toBeInTheDocument();
      expect(within(lamaCard).queryByRole('button', { name: tm.delete })).not.toBeInTheDocument();
      // エラー枠内の再試行ボタンも busy 中は無効化される
      expect(within(lamaCard).getByRole('button', { name: tm.retryDownload })).toBeDisabled();

      // 手動「再読込」ボタンで listMlModels が再実行される
      expect(listMlModels).toHaveBeenCalledTimes(1);
      fireEvent.click(within(lamaCard).getByRole('button', { name: tm.reloadBusy }));
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(listMlModels).toHaveBeenCalledTimes(2);
      expect(within(lamaCard).getByText(tm.statusBusy)).toBeInTheDocument();

      // 2 秒後の自動ポーリングで ready へ遷移し、以降はポーリングが停止する
      await act(async () => {
        await vi.advanceTimersByTimeAsync(2000);
      });
      expect(listMlModels).toHaveBeenCalledTimes(3);
      expect(within(lamaCard).getByText(tm.statusReady)).toBeInTheDocument();
      expect(
        within(lamaCard).queryByRole('button', { name: tm.reloadBusy }),
      ).not.toBeInTheDocument();

      await act(async () => {
        await vi.advanceTimersByTimeAsync(6000);
      });
      expect(listMlModels).toHaveBeenCalledTimes(3);
      unmount();

      // busy のままアンマウントしたときもインターバルが確実に掃除される
      vi.mocked(listMlModels).mockClear();
      vi.mocked(listMlModels).mockResolvedValue(busySnap);
      const second = render(<ModelsTab />);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(listMlModels).toHaveBeenCalledTimes(1);
      second.unmount();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(6000);
      });
      expect(listMlModels).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });
});
