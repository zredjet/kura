import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { askConfirm } from '../../components/Overlay/overlayStore';
import { ja } from '../../i18n/ja';
import { revealPath } from '../../ipc/library';
import {
  projectSyncAdopt,
  projectSyncStatus,
  projectSyncUnlink,
  projectUnusedScan,
  type ProjectSyncStatusDto,
  type ProjectUnusedReportDto,
} from '../../ipc/projects';
import { notifyLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { ProjectSyncSheet } from './ProjectSyncSheet';
import { useProjectStore } from './projectStore';
import { openProjectSyncSheet, useProjectSyncStore } from './projectSyncStore';

vi.mock('../../components/Overlay/overlayStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../components/Overlay/overlayStore')>()),
  askConfirm: vi.fn(async () => true),
}));

vi.mock('../../ipc/library', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/library')>()),
  revealPath: vi.fn(async () => null),
}));

vi.mock('../../ipc/projects', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/projects')>()),
  projectSyncStatus: vi.fn(),
  projectSyncAdopt: vi.fn(),
  projectSyncUnlink: vi.fn(),
  projectUnusedScan: vi.fn(),
}));

const t = ja.projectSync;

function sampleStatus(): ProjectSyncStatusDto {
  return {
    projectId: 7,
    projectRoot: '/Users/me/godot-game',
    rootMissing: false,
    summary: {
      upToDate: 1,
      outdatedCopy: 1,
      outdatedConvert: 1,
      externalConflict: 1,
      missingOnDisk: 1,
      unownedMatches: 1,
    },
    links: [
      {
        id: 1,
        projectId: 7,
        relPath: 'sprites/hero.png',
        itemId: 10,
        itemTitle: 'Hero',
        itemExt: 'png',
        itemTrashed: false,
        ownership: 'export',
        state: 'upToDate',
        sourceChanged: false,
        destExt: 'png',
        convertSettingsJson: null,
        missingSince: null,
        createdAt: 100,
        updatedAt: 100,
      },
      {
        id: 2,
        projectId: 7,
        relPath: 'sprites/enemy.png',
        itemId: 11,
        itemTitle: 'Enemy',
        itemExt: 'png',
        itemTrashed: false,
        ownership: 'adopted',
        state: 'outdatedCopy',
        sourceChanged: true,
        destExt: 'png',
        convertSettingsJson: null,
        missingSince: null,
        createdAt: 100,
        updatedAt: 100,
      },
      {
        id: 3,
        projectId: 7,
        relPath: 'sprites/boss.webp',
        itemId: 12,
        itemTitle: 'Boss',
        itemExt: 'psd',
        itemTrashed: false,
        ownership: 'export',
        state: 'outdatedConvert',
        sourceChanged: true,
        destExt: 'webp',
        convertSettingsJson: '{"format":"webp","options":{}}',
        missingSince: null,
        createdAt: 100,
        updatedAt: 100,
      },
      {
        id: 4,
        projectId: 7,
        relPath: 'sprites/tile.png',
        itemId: 13,
        itemTitle: 'Tile',
        itemExt: 'png',
        itemTrashed: false,
        ownership: 'export',
        state: 'externalConflict',
        sourceChanged: true,
        destExt: 'png',
        convertSettingsJson: null,
        missingSince: null,
        createdAt: 100,
        updatedAt: 100,
      },
      {
        id: 5,
        projectId: 7,
        relPath: 'sprites/gone.png',
        itemId: 14,
        itemTitle: 'Gone',
        itemExt: 'png',
        itemTrashed: true,
        ownership: 'export',
        state: 'missingOnDisk',
        sourceChanged: false,
        destExt: 'png',
        convertSettingsJson: null,
        missingSince: 1_700_000_000_000,
        createdAt: 100,
        updatedAt: 200,
      },
    ],
    unownedMatches: [
      {
        relPath: 'sprites/imported.png',
        itemId: 20,
        itemTitle: 'Imported Sprite',
        itemExt: 'png',
        matched: 'current',
        sizeBytes: 4096,
      },
    ],
  };
}

function sampleUnusedReport(patch: Partial<ProjectUnusedReportDto> = {}): ProjectUnusedReportDto {
  return {
    projectId: 7,
    projectRoot: '/Users/me/godot-game',
    engine: 'godot',
    status: 'completed',
    serializationMode: null,
    statusReason: null,
    unreferencedCandidates: [
      {
        relPath: 'sprites/orphan.png',
        itemId: 30,
        itemTitle: 'Orphan',
        sizeBytes: 2048,
      },
    ],
    dynamicRoots: [
      {
        relPath: 'addons/plugin/logo.png',
        itemId: null,
        itemTitle: null,
        sizeBytes: 1024,
        reason: 'addons',
      },
    ],
    dynamicLoadWarnings: [
      {
        relPath: 'scripts/loader.gd',
        line: 12,
        kind: 'load',
        snippet: 'var tex = load("res://levels/" + name + ".png")',
      },
    ],
    dynamicLoadWarningsTruncated: false,
    coverage: {
      scannedFiles: 14,
      unreadableFiles: 0,
      skippedLargeFiles: 0,
      truncated: false,
      complete: true,
    },
    ...patch,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  useProjectSyncStore.getState().reset();
  useLibraryStore.setState({
    status: 'open',
    sessionSeq: 5,
    info: {
      path: '/tmp/test.kuralib',
      name: 'Test',
      itemCount: 10,
      sessionId: 42,
      integrity: null,
    },
  });
  useProjectStore.setState({
    list: [
      {
        id: 7,
        name: 'My Godot Game',
        root: '/Users/me/godot-game',
        engine: 'godot',
        missing: false,
        scannedAt: 100,
        files: 6,
        items: 5,
        createdAt: 1,
        updatedAt: 1,
      },
    ],
    target: null,
    renaming: null,
  });
  vi.mocked(projectSyncStatus).mockResolvedValue(sampleStatus());
  vi.mocked(projectSyncAdopt).mockResolvedValue({
    id: 99,
    projectId: 7,
    relPath: 'sprites/imported.png',
    itemId: 20,
    itemTitle: 'Imported Sprite',
    itemExt: 'png',
    itemTrashed: false,
    ownership: 'adopted',
    destExt: 'png',
    convertSettingsJson: null,
    missingSince: null,
    createdAt: 300,
    updatedAt: 300,
  });
  vi.mocked(projectSyncUnlink).mockResolvedValue(true);
  vi.mocked(projectUnusedScan).mockResolvedValue(sampleUnusedReport());
});

describe('ProjectSyncSheet', () => {
  it('全ドリフト種別・未管理一致・明示採用・リンク解除・M31b 案内を表示し sessionId を渡す', async () => {
    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);

    expect(await screen.findByText(t.title('My Godot Game'))).toBeInTheDocument();
    expect(projectSyncStatus).toHaveBeenCalledWith(7, 42);
    // 開いただけでは未使用素材スキャンを自動起動しない（NFR-18）
    expect(projectUnusedScan).not.toHaveBeenCalled();

    // 6 種のサマリーピル・所有権バッジ・注記・フッター案内
    expect(screen.getAllByText(t.summary.upToDate).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.outdatedCopy).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.outdatedConvert).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.externalConflict).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.missingOnDisk).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.unownedMatches).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.ownership.export).length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText(t.ownership.adopted)).toBeInTheDocument();
    expect(screen.getByText(t.sourceAlsoChanged)).toBeInTheDocument();
    expect(screen.getByText(t.itemTrashed)).toBeInTheDocument();
    expect(screen.getByText(t.unownedHint)).toBeInTheDocument();
    expect(screen.getByText(t.readOnlyFooter)).toBeInTheDocument();

    // Finder で表示が絶対パスで呼ばれる
    const revealButtons = screen.getAllByRole('button', { name: t.reveal });
    fireEvent.click(revealButtons[0]!);
    expect(revealPath).toHaveBeenCalledWith('/Users/me/godot-game/sprites/hero.png');

    // 未管理一致の「同期対象に採用」で確認ダイアログ経由 → sessionId 付きで IPC 呼出
    fireEvent.click(screen.getByRole('button', { name: t.adopt }));
    await waitFor(() => expect(askConfirm).toHaveBeenCalledTimes(1));
    await waitFor(() =>
      expect(projectSyncAdopt).toHaveBeenCalledWith(7, 'sprites/imported.png', 20, 42),
    );

    // 「リンク解除」が sessionId 付きで IPC 呼出
    const unlinkButtons = screen.getAllByRole('button', { name: t.unlink });
    fireEvent.click(unlinkButtons[0]!);
    await waitFor(() => expect(projectSyncUnlink).toHaveBeenCalledWith(7, 'sprites/hero.png', 42));
  });

  it('未使用素材タブはオンデマンド実行し、未参照候補（削除ボタンなし）・動的領域・警告・不完全網羅・Unity バイナリ中断を表示する', async () => {
    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText(t.title('My Godot Game'));

    // タブ切替だけでは自動スキャンしない
    fireEvent.click(screen.getByRole('button', { name: t.tabUnused }));
    expect(projectUnusedScan).not.toHaveBeenCalled();
    expect(screen.getByText(t.unused.idleHint)).toBeInTheDocument();

    // 明示ボタン押下で初めてスキャン実行（不完全網羅 + 候補 + 動的領域 + 警告）
    vi.mocked(projectUnusedScan).mockResolvedValueOnce(
      sampleUnusedReport({
        coverage: {
          scannedFiles: 14,
          unreadableFiles: 2,
          skippedLargeFiles: 1,
          truncated: true,
          complete: false,
        },
      }),
    );
    fireEvent.click(screen.getByRole('button', { name: t.unused.scanButton }));
    await waitFor(() => expect(projectUnusedScan).toHaveBeenCalledWith(7, 42));

    expect(await screen.findByText(t.unused.incompleteTitle)).toBeInTheDocument();
    expect(screen.getByText(t.unused.incompleteDetail('2', '1', true))).toBeInTheDocument();
    expect(screen.getByText('sprites/orphan.png')).toBeInTheDocument();
    expect(screen.getByText('addons/plugin/logo.png')).toBeInTheDocument();
    expect(screen.getByText('scripts/loader.gd:12')).toBeInTheDocument();
    // 削除ボタンは一切存在しない（読み取り専用）
    expect(screen.queryByRole('button', { name: /削除/ })).toBeNull();

    // Unity バイナリシリアライズ中断バナーの表示
    vi.mocked(projectUnusedScan).mockResolvedValueOnce(
      sampleUnusedReport({
        engine: 'unity',
        status: 'abortedBinarySerialization',
        serializationMode: 1,
        statusReason: 'Force Binary のため中止',
        unreferencedCandidates: [],
        dynamicRoots: [],
        dynamicLoadWarnings: [],
      }),
    );
    fireEvent.click(screen.getByRole('button', { name: t.unused.rescanButton }));
    expect(await screen.findByText(t.unused.abortedBinaryTitle)).toBeInTheDocument();
    expect(screen.getByText(t.unused.abortedBinaryMode(1))).toBeInTheDocument();
    expect(screen.queryByText('sprites/orphan.png')).toBeNull();
  });

  it('ライブラリ切替（onLibraryReset / sessionSeq 変更）で進行中の同期・未使用スキャン応答を破棄して閉じる', async () => {
    let resolveStatus!: (v: ProjectSyncStatusDto) => void;
    vi.mocked(projectSyncStatus).mockImplementationOnce(
      () =>
        new Promise<ProjectSyncStatusDto>((r) => {
          resolveStatus = r;
        }),
    );
    let resolveUnused!: (v: ProjectUnusedReportDto) => void;
    vi.mocked(projectUnusedScan).mockImplementationOnce(
      () =>
        new Promise<ProjectUnusedReportDto>((r) => {
          resolveUnused = r;
        }),
    );

    openProjectSyncSheet(7);
    const unusedPromise = useProjectSyncStore.getState().runUnusedScan();
    expect(useProjectSyncStore.getState().syncLoading).toBe(true);
    expect(useProjectSyncStore.getState().unusedLoading).toBe(true);

    // ライブラリ切替（sessionSeq 増加 + onLibraryReset 発火）
    act(() => {
      useLibraryStore.setState((s) => ({
        ...s,
        sessionSeq: s.sessionSeq + 1,
        info: s.info ? { ...s.info, sessionId: 99 } : null,
      }));
      notifyLibraryReset();
    });

    // 遅延して旧ライブラリの応答が返ってもすべて破棄され、状態が汚染されない
    resolveStatus(sampleStatus());
    resolveUnused(sampleUnusedReport());
    await unusedPromise;

    const st = useProjectSyncStore.getState();
    expect(st.projectId).toBeNull();
    expect(st.syncStatus).toBeNull();
    expect(st.unusedReport).toBeNull();
    expect(st.syncLoading).toBe(false);
    expect(st.unusedLoading).toBe(false);
  });
});
