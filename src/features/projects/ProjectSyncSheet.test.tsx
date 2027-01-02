import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

import { askConfirm } from '../../components/Overlay/overlayStore';
import { projectSync } from '../../i18n/ja/workflows/projects';
import { revealPath } from '../../ipc/library';
import {
  projectSyncAdopt,
  projectSyncApply,
  projectSyncLastResult,
  projectSyncStatus,
  projectSyncUnlink,
  projectUnusedCancel,
  projectUnusedScan,
  type ProjectSyncApplySummaryDto,
  type ProjectSyncStatusDto,
  type ProjectUnusedReportDto,
} from '../../ipc/projects';
import { cancelJob, type JobProgress, resumeJob } from '../../ipc/jobs';
import { onAnyJob } from '../../stores/jobsStore';
import { notifyLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { useNoticeStore } from '../../stores/noticeStore';
import { ProjectSyncSheet } from './ProjectSyncSheet';
import { useProjectStore } from './projectStore';
import {
  closeProjectSyncSheet,
  openProjectSyncSheet,
  useProjectSyncStore,
} from './projectSyncStore';

vi.mock('../../components/Overlay/overlayStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../components/Overlay/overlayStore')>()),
  askConfirm: vi.fn(async () => true),
}));

vi.mock('../../ipc/library', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/library')>()),
  revealPath: vi.fn(async () => null),
}));

vi.mock('../../ipc/jobs', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/jobs')>()),
  resumeJob: vi.fn(async () => null),
  cancelJob: vi.fn(async () => null),
}));

const jobListeners = new Set<(event: JobProgress) => void>();

vi.mock('../../stores/jobsStore', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../stores/jobsStore')>()),
  onAnyJob: vi.fn((listener: (event: JobProgress) => void) => {
    jobListeners.add(listener);
    return () => {
      jobListeners.delete(listener);
    };
  }),
}));

function emitJobEvent(event: JobProgress): void {
  for (const listener of jobListeners) {
    listener(event);
  }
}

vi.mock('../../ipc/projects', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/projects')>()),
  projectSyncStatus: vi.fn(),
  projectSyncAdopt: vi.fn(),
  projectSyncUnlink: vi.fn(),
  projectSyncApply: vi.fn(),
  projectSyncLastResult: vi.fn(),
  projectUnusedScan: vi.fn(),
  projectUnusedCancel: vi.fn(),
}));

const t = projectSync;

const HASH_HERO = '1'.repeat(64);
const HASH_ENEMY = '2'.repeat(64);
const HASH_BOSS = '3'.repeat(64);
const HASH_TILE_EXT = '4'.repeat(64);

function sampleStatus(patch: Partial<ProjectSyncStatusDto> = {}): ProjectSyncStatusDto {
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
      unreadable: 1,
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
        diskHash: HASH_HERO,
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
        diskHash: HASH_ENEMY,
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
        diskHash: HASH_BOSS,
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
        diskHash: HASH_TILE_EXT,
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
        diskHash: null,
        destExt: 'png',
        convertSettingsJson: null,
        missingSince: 1_700_000_000_000,
        createdAt: 100,
        updatedAt: 200,
      },
      {
        id: 6,
        projectId: 7,
        relPath: 'sprites/locked.png',
        itemId: 15,
        itemTitle: 'Locked',
        itemExt: 'png',
        itemTrashed: false,
        ownership: 'export',
        state: 'unreadable',
        sourceChanged: false,
        diskHash: null,
        destExt: 'png',
        convertSettingsJson: null,
        missingSince: null,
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
        isImportSource: false,
      },
    ],
    ...patch,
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
    unresolvedAssets: [],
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
      unscannedReferences: 0,
      truncated: false,
      complete: true,
    },
    ...patch,
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  jobListeners.clear();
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
      {
        id: 8,
        name: 'Other Unity Game',
        root: '/Users/me/unity-game',
        engine: 'unity',
        missing: false,
        scannedAt: 100,
        files: 3,
        items: 2,
        createdAt: 2,
        updatedAt: 2,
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
  vi.mocked(projectSyncApply).mockResolvedValue({ jobId: 501, targetCount: 1 });
  vi.mocked(projectSyncLastResult).mockResolvedValue({
    jobId: 501,
    projectId: 7,
    state: 'done',
    total: 1,
    applied: 1,
    alreadyUpToDate: 0,
    skippedConflict: 0,
    skippedMissing: 0,
    skippedUnowned: 0,
    skippedOriginalSource: 0,
    failed: 0,
    message: '1 件を再同期しました',
    details: [{ relPath: 'sprites/enemy.png', outcome: 'applied', reason: null }],
  });
  vi.mocked(projectUnusedScan).mockResolvedValue(sampleUnusedReport());
  vi.mocked(projectUnusedCancel).mockResolvedValue(null);
});

describe('ProjectSyncSheet', () => {
  // jsdom は大きさを測れないので、@tanstack/react-virtual が可視行を描けるよう大きさを与える
  const origHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
  const origWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetWidth');
  beforeAll(() => {
    Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
      configurable: true,
      value: 320,
    });
    Object.defineProperty(HTMLElement.prototype, 'offsetWidth', {
      configurable: true,
      value: 680,
    });
  });
  afterAll(() => {
    if (origHeight) {
      Object.defineProperty(HTMLElement.prototype, 'offsetHeight', origHeight);
    }
    if (origWidth) {
      Object.defineProperty(HTMLElement.prototype, 'offsetWidth', origWidth);
    }
  });

  it('全ドリフト種別（Unreadable 含む）・未管理一致・明示採用・リンク解除・安全案内を表示し sessionId を渡す', async () => {
    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);

    expect(await screen.findByText(t.title('My Godot Game'))).toBeInTheDocument();
    expect(projectSyncStatus).toHaveBeenCalledWith(7, 42);
    // 開いただけでは未使用素材スキャンを自動起動しない（NFR-18）
    expect(projectUnusedScan).not.toHaveBeenCalled();

    // 7 種のサマリーピル（Unreadable 含む）・所有権バッジ・注記・安全フッター案内
    expect(screen.getAllByText(t.summary.upToDate).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.outdatedCopy).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.outdatedConvert).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.externalConflict).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.missingOnDisk).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.unreadable).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.summary.unownedMatches).length).toBeGreaterThanOrEqual(2);
    expect(screen.getAllByText(t.ownership.export).length).toBeGreaterThanOrEqual(1);
    expect(screen.getByText(t.ownership.adopted)).toBeInTheDocument();
    expect(screen.getByText(t.sourceAlsoChanged)).toBeInTheDocument();
    expect(screen.getByText(t.itemTrashed)).toBeInTheDocument();
    expect(screen.getByText(t.unownedHint)).toBeInTheDocument();
    expect(screen.getByText(t.safetyFooter)).toBeInTheDocument();
    // 未管理一致行には再同期ボタンが存在しない（採用・Finder のみ）
    const unownedList = screen.getByLabelText(t.unownedHeading);
    expect(unownedList.textContent).not.toContain(t.resync);
    expect(unownedList.textContent).not.toContain(t.overwriteResync);
    expect(unownedList.textContent).not.toContain(t.recreateResync);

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

  it('未使用素材タブはエンジン別見出し・判定不能バケット・unscannedReferences・Unity バイナリ中断を表示する', async () => {
    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText(t.title('My Godot Game'));

    // タブ切替だけでは自動スキャンしない
    fireEvent.click(screen.getByRole('button', { name: t.tabUnused }));
    expect(projectUnusedScan).not.toHaveBeenCalled();
    expect(screen.getByText(t.unused.idleHint)).toBeInTheDocument();

    // Godot スキャン：Godot 向け見出し（「アドオン・動的領域（addons）」）＋不完全網羅（unscannedReferences 含む）
    vi.mocked(projectUnusedScan).mockResolvedValueOnce(
      sampleUnusedReport({
        engine: 'godot',
        coverage: {
          scannedFiles: 14,
          unreadableFiles: 2,
          skippedLargeFiles: 1,
          unscannedReferences: 3,
          truncated: true,
          complete: false,
        },
      }),
    );
    fireEvent.click(screen.getByRole('button', { name: t.unused.scanButton }));
    await waitFor(() => expect(projectUnusedScan).toHaveBeenCalledWith(7, 42, expect.any(Number)));

    expect(await screen.findByText(t.unused.incompleteTitle)).toBeInTheDocument();
    expect(screen.getByText(t.unused.incompleteDetail('2', '1', '3', true))).toBeInTheDocument();
    expect(screen.getByText(`${t.unused.dynamicRootsHeadingGodot}（1）`)).toBeInTheDocument();
    expect(screen.getByText('sprites/orphan.png')).toBeInTheDocument();
    expect(screen.getByText('addons/plugin/logo.png')).toBeInTheDocument();
    expect(screen.getByText('scripts/loader.gd:12')).toBeInTheDocument();
    // 削除ボタンは一切存在しない（読み取り専用）
    expect(screen.queryByRole('button', { name: /削除/ })).toBeNull();

    // Unity Force Text スキャン：Unity 向け見出し＋unresolvedAssets（.meta 欠落）バケット表示
    vi.mocked(projectUnusedScan).mockResolvedValueOnce(
      sampleUnusedReport({
        engine: 'unity',
        serializationMode: 2,
        unresolvedAssets: [
          {
            relPath: 'Assets/Sprites/no_meta.png',
            itemId: null,
            itemTitle: null,
            sizeBytes: 512,
            reason: 'missing_meta',
          },
        ],
        dynamicRoots: [
          {
            relPath: 'Assets/Resources/ui.png',
            itemId: null,
            itemTitle: null,
            sizeBytes: 256,
            reason: 'Resources',
          },
        ],
      }),
    );
    fireEvent.click(screen.getByRole('button', { name: t.unused.rescanButton }));
    expect(
      await screen.findByText(`${t.unused.dynamicRootsHeadingUnity}（1）`),
    ).toBeInTheDocument();
    expect(screen.getByText(`${t.unused.unresolvedHeading}（1）`)).toBeInTheDocument();
    expect(screen.getByText('Assets/Sprites/no_meta.png')).toBeInTheDocument();
    expect(screen.getByText(t.unused.unresolvedReasons.missing_meta!)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /削除/ })).toBeNull();

    // Unity バイナリシリアライズ中断バナーの表示
    vi.mocked(projectUnusedScan).mockResolvedValueOnce(
      sampleUnusedReport({
        engine: 'unity',
        status: 'abortedBinarySerialization',
        serializationMode: 1,
        statusReason: 'Force Binary のため中止',
        unreferencedCandidates: [],
        unresolvedAssets: [],
        dynamicRoots: [],
        dynamicLoadWarnings: [],
      }),
    );
    fireEvent.click(screen.getByRole('button', { name: t.unused.rescanButton }));
    expect(await screen.findByText(t.unused.abortedBinaryTitle)).toBeInTheDocument();
    expect(screen.getByText(t.unused.abortedBinaryMode(1))).toBeInTheDocument();
    expect(screen.queryByText('Assets/Sprites/no_meta.png')).toBeNull();
  });

  it('大量行でも @tanstack/react-virtual により仮想スクロールされ全件 DOM 展開しない', async () => {
    const manyLinks = Array.from({ length: 80 }, (_, idx) => ({
      id: idx + 1,
      projectId: 7,
      relPath: `sprites/link_${String(idx).padStart(3, '0')}.png`,
      itemId: 100 + idx,
      itemTitle: `Link ${idx}`,
      itemExt: 'png',
      itemTrashed: false,
      ownership: 'export' as const,
      state: 'upToDate' as const,
      sourceChanged: false,
      diskHash: HASH_HERO,
      destExt: 'png',
      convertSettingsJson: null,
      missingSince: null,
      createdAt: 100,
      updatedAt: 100,
    }));
    vi.mocked(projectSyncStatus).mockResolvedValueOnce(
      sampleStatus({
        summary: {
          upToDate: 80,
          outdatedCopy: 0,
          outdatedConvert: 0,
          externalConflict: 0,
          missingOnDisk: 0,
          unreadable: 0,
          unownedMatches: 0,
        },
        links: manyLinks,
        unownedMatches: [],
      }),
    );

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);

    expect(await screen.findByText('sprites/link_000.png')).toBeInTheDocument();
    const listBox = screen.getByLabelText(t.linksHeading);
    const renderedItems = listBox.querySelectorAll('li[data-index]');
    // 80 件中、可視領域＋overscan のみ DOM に存在し全件展開されない
    expect(renderedItems.length).toBeGreaterThan(0);
    expect(renderedItems.length).toBeLessThan(40);
    expect(screen.queryByText('sprites/link_079.png')).toBeNull();
  });

  it('変更操作（unlink）進行中は再確認・全行の unlink/adopt を無効化し二重送信を防ぎ、失敗時も finally で解除する', async () => {
    let rejectUnlink!: (err: Error) => void;
    vi.mocked(projectSyncUnlink).mockImplementationOnce(
      () =>
        new Promise<boolean>((_resolve, reject) => {
          rejectUnlink = reject;
        }),
    );

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/hero.png');

    const unlinkButtons = screen.getAllByRole('button', { name: t.unlink });
    const adoptButton = screen.getByRole('button', { name: t.adopt });
    const refreshButton = screen.getByRole('button', { name: t.refresh });

    fireEvent.click(unlinkButtons[0]!);

    // 進行中：再確認ボタンおよび全行の unlink / adopt がすべて無効化される
    await waitFor(() => expect(refreshButton).toBeDisabled());
    for (const btn of screen.getAllByRole('button', { name: t.unlink })) {
      expect(btn).toBeDisabled();
    }
    expect(adoptButton).toBeDisabled();

    // 進行中にストア経由で二重 unlink しても IPC は 1 回しか呼ばれない
    const secondResult = await useProjectSyncStore.getState().unlink('sprites/enemy.png');
    expect(secondResult).toBe(false);
    expect(projectSyncUnlink).toHaveBeenCalledTimes(1);

    // 失敗で終了しても finally で必ず busyPath が解除されボタンが復帰する
    await act(async () => {
      rejectUnlink(new Error('network error'));
    });
    await waitFor(() => expect(useProjectSyncStore.getState().busyPath).toBeNull());
    expect(refreshButton).not.toBeDisabled();
    expect(adoptButton).not.toBeDisabled();
  });

  it('adopt 確認ダイアログ表示中にプロジェクトやライブラリが切り替わったら確定後でも adopt IPC を送らない', async () => {
    let resolveConfirm!: (ok: boolean) => void;
    vi.mocked(askConfirm).mockImplementationOnce(
      () =>
        new Promise<boolean>((resolve) => {
          resolveConfirm = resolve;
        }),
    );

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/imported.png');

    // 確認ダイアログを開く
    fireEvent.click(screen.getByRole('button', { name: t.adopt }));
    await waitFor(() => expect(askConfirm).toHaveBeenCalledTimes(1));

    // 確認待ちの間に別プロジェクト（ID: 8）へ切替
    act(() => {
      openProjectSyncSheet(8);
    });

    // 利用者が「採用」を押してもプロジェクト ID が変わったため送信されない
    await act(async () => {
      resolveConfirm(true);
    });
    expect(projectSyncAdopt).not.toHaveBeenCalled();

    // 同様に確認待ち中のライブラリ切替（sessionSeq 増加）でも送信されない
    vi.mocked(projectSyncStatus).mockResolvedValueOnce(sampleStatus({ projectId: 8 }));
    let resolveConfirm2!: (ok: boolean) => void;
    vi.mocked(askConfirm).mockImplementationOnce(
      () =>
        new Promise<boolean>((resolve) => {
          resolveConfirm2 = resolve;
        }),
    );
    openProjectSyncSheet(8);
    await screen.findByText('sprites/imported.png');
    fireEvent.click(screen.getByRole('button', { name: t.adopt }));
    await waitFor(() => expect(askConfirm).toHaveBeenCalledTimes(2));

    act(() => {
      useLibraryStore.setState((s) => ({
        ...s,
        sessionSeq: s.sessionSeq + 1,
        info: s.info ? { ...s.info, sessionId: 99 } : null,
      }));
    });
    await act(async () => {
      resolveConfirm2(true);
    });
    expect(projectSyncAdopt).not.toHaveBeenCalled();
  });

  it('シート閉鎖・プロジェクト切替・ライブラリ切替で進行中の未使用スキャンへ projectUnusedCancel を送り遅延応答を破棄する', async () => {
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

    // 1. ライブラリ切替（onLibraryReset）で旧セッションの (sessionId, scanToken) 付き projectUnusedCancel が呼ばれる
    const firstToken = vi.mocked(projectUnusedScan).mock.calls[0]?.[2];
    expect(typeof firstToken).toBe('number');
    act(() => {
      useLibraryStore.setState((s) => ({
        ...s,
        sessionSeq: s.sessionSeq + 1,
        info: s.info ? { ...s.info, sessionId: 99 } : null,
      }));
      notifyLibraryReset();
    });
    expect(projectUnusedCancel).toHaveBeenCalledTimes(1);
    expect(projectUnusedCancel).toHaveBeenNthCalledWith(1, 42, firstToken);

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

    // 2. シート閉鎖でも進行中の未使用スキャンの (sessionId, scanToken) へ projectUnusedCancel を送る
    vi.mocked(projectUnusedScan).mockImplementationOnce(() => new Promise(() => {}));
    openProjectSyncSheet(7);
    void useProjectSyncStore.getState().runUnusedScan();
    const secondToken = vi.mocked(projectUnusedScan).mock.calls[1]?.[2];
    closeProjectSyncSheet();
    expect(projectUnusedCancel).toHaveBeenCalledTimes(2);
    expect(projectUnusedCancel).toHaveBeenNthCalledWith(2, 99, secondToken);

    // 3. プロジェクト切替でも進行中の未使用スキャンの (sessionId, scanToken) へ projectUnusedCancel を送る
    vi.mocked(projectUnusedScan).mockImplementationOnce(() => new Promise(() => {}));
    openProjectSyncSheet(7);
    void useProjectSyncStore.getState().runUnusedScan();
    const thirdToken = vi.mocked(projectUnusedScan).mock.calls[2]?.[2];
    openProjectSyncSheet(8);
    expect(projectUnusedCancel).toHaveBeenCalledTimes(3);
    expect(projectUnusedCancel).toHaveBeenNthCalledWith(3, 99, thirdToken);
  });

  it('タブ切替で本文スクロールを先頭へ戻す', async () => {
    openProjectSyncSheet(7);
    const { container } = render(<ProjectSyncSheet />);
    await screen.findByText('sprites/hero.png');

    const body = container.querySelector('[class*="body"]') as HTMLElement;
    expect(body).not.toBeNull();
    body.scrollTop = 180;
    fireEvent.click(screen.getByRole('button', { name: t.tabUnused }));
    await waitFor(() => expect(body.scrollTop).toBe(0));
  });

  it('更新ありの一括再同期ダイアログ・進捗バナー・完了サマリー・自動再読込が連動する', async () => {
    const batchSummary: ProjectSyncApplySummaryDto = {
      jobId: 700,
      projectId: 7,
      state: 'done',
      total: 2,
      applied: 1,
      alreadyUpToDate: 0,
      skippedConflict: 1,
      skippedMissing: 0,
      skippedUnowned: 0,
      skippedOriginalSource: 0,
      failed: 0,
      message: '1 件を再同期しました（競合スキップ 1）',
      details: [
        { relPath: 'sprites/enemy.png', outcome: 'applied', reason: null },
        {
          relPath: 'sprites/boss.webp',
          outcome: 'skippedConflict',
          reason: 'ディスク上で外部変更されているためスキップしました',
        },
      ],
    };
    vi.mocked(projectSyncApply).mockResolvedValueOnce({ jobId: 700, targetCount: 2 });
    vi.mocked(projectSyncLastResult).mockResolvedValueOnce(batchSummary);

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/enemy.png');
    expect(onAnyJob).toHaveBeenCalled();

    // ヘッダの「更新ありを一括再同期（2 件）」を開く
    const batchBtn = screen.getByRole('button', { name: t.batchResyncButton('2') });
    expect(batchBtn).not.toBeDisabled();
    fireEvent.click(batchBtn);

    // 確認ダイアログに対象パスと安全確認メッセージが出る（UnownedMatch は含まない）
    expect(await screen.findByText(t.batchConfirmTitle)).toBeInTheDocument();
    expect(screen.getByText(t.batchConfirmSafety)).toBeInTheDocument();
    const confirmDialog = screen.getAllByRole('dialog')[1]!;
    expect(confirmDialog.textContent).toContain('sprites/enemy.png');
    expect(confirmDialog.textContent).toContain('sprites/boss.webp');
    expect(confirmDialog.textContent).not.toContain('sprites/imported.png');

    fireEvent.click(screen.getByRole('button', { name: t.batchConfirmButton('2') }));
    await waitFor(() =>
      expect(projectSyncApply).toHaveBeenCalledWith(
        {
          projectId: 7,
          targets: [
            {
              relPath: 'sprites/enemy.png',
              expectedLinkId: 2,
              expectedItemId: 11,
              expectedLinkUpdatedAt: 100,
              policy: { kind: 'expectedHash', expectedDiskHash: HASH_ENEMY },
            },
            {
              relPath: 'sprites/boss.webp',
              expectedLinkId: 3,
              expectedItemId: 12,
              expectedLinkUpdatedAt: 100,
              policy: { kind: 'expectedHash', expectedDiskHash: HASH_BOSS },
            },
          ],
        },
        42,
      ),
    );
    // 確定後にトリガーボタンが無効化されてもフォーカスが document.body へ落ちずシート内へ戻る
    await waitFor(() => {
      const outerDialog = screen.getByRole('dialog');
      expect(outerDialog.contains(document.activeElement)).toBe(true);
    });

    // 実行中進捗バナー表示＆別セッションのイベントは無視
    act(() => {
      emitJobEvent({
        id: 700,
        kind: 'project',
        state: 'running',
        progress: 0.5,
        message: '再同期中: 1 / 2 件',
        resultJson: null,
        sessionId: 42,
      });
    });
    expect(await screen.findByText('再同期中: 1 / 2 件')).toBeInTheDocument();
    expect(screen.getByText('50%')).toBeInTheDocument();

    // 別セッション ID (999) の done イベントは無視され完了扱いにならない
    act(() => {
      emitJobEvent({
        id: 700,
        kind: 'project',
        state: 'done',
        progress: 1.0,
        message: 'stale',
        resultJson: null,
        sessionId: 999,
      });
    });
    expect(projectSyncLastResult).not.toHaveBeenCalled();

    // 正しいセッション ID (42) の done イベントで結果取得＆サマリー表示＆状態再読込
    const statusCallsBefore = vi.mocked(projectSyncStatus).mock.calls.length;
    act(() => {
      emitJobEvent({
        id: 700,
        kind: 'project',
        state: 'done',
        progress: 1.0,
        message: batchSummary.message,
        resultJson: null,
        sessionId: 42,
      });
    });
    await waitFor(() => expect(projectSyncLastResult).toHaveBeenCalledWith(7, 700, 42));
    expect(await screen.findByText(t.resyncResultHeading)).toBeInTheDocument();
    expect(
      screen.getByText('ディスク上で外部変更されているためスキップしました'),
    ).toBeInTheDocument();
    await waitFor(() =>
      expect(vi.mocked(projectSyncStatus).mock.calls.length).toBeGreaterThan(statusCallsBefore),
    );
  });

  it('行ごとの単発再同期および ExternalConflict (ExpectedHash) / MissingOnDisk (CreateMissing) の警告確認を送信する', async () => {
    const base = sampleStatus();
    // MissingOnDisk の非ゴミ箱アイテムを用意して再作成ボタンが押せる状態にする
    const links = base.links.map((l) =>
      l.relPath === 'sprites/gone.png' ? { ...l, itemTrashed: false } : l,
    );
    vi.mocked(projectSyncStatus).mockResolvedValueOnce({ ...base, links });

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/enemy.png');

    // 1. OutdatedCopy 行の 1 クリック「再同期」（ExpectedHash + リンク世代固定）
    const resyncButtons = screen.getAllByRole('button', { name: t.resync });
    expect(resyncButtons.length).toBe(2); // enemy (OutdatedCopy) と boss (OutdatedConvert)
    fireEvent.click(resyncButtons[0]!);
    await waitFor(() =>
      expect(projectSyncApply).toHaveBeenCalledWith(
        {
          projectId: 7,
          targets: [
            {
              relPath: 'sprites/enemy.png',
              expectedLinkId: 2,
              expectedItemId: 11,
              expectedLinkUpdatedAt: 100,
              policy: { kind: 'expectedHash', expectedDiskHash: HASH_ENEMY },
            },
          ],
        },
        42,
      ),
    );
    // 完了させて操作ロックを解除
    act(() => {
      emitJobEvent({
        id: 501,
        kind: 'project',
        state: 'done',
        progress: 1,
        message: '1 件を再同期しました',
        resultJson: null,
        sessionId: 42,
      });
    });
    await waitFor(() => expect(useProjectSyncStore.getState().syncApplying).toBe(false));

    // 2. ExternalConflict 行の「上書き再同期…」→ 警告ダイアログ確認 → ExpectedHash(確認時点の diskHash)
    vi.mocked(projectSyncApply).mockResolvedValueOnce({ jobId: 502, targetCount: 1 });
    fireEvent.click(screen.getByRole('button', { name: t.overwriteResync }));
    expect(await screen.findByText(t.conflictConfirmTitle)).toBeInTheDocument();
    expect(screen.getByText(t.conflictConfirmSafety)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: t.conflictConfirmButton }));
    await waitFor(() =>
      expect(projectSyncApply).toHaveBeenCalledWith(
        {
          projectId: 7,
          targets: [
            {
              relPath: 'sprites/tile.png',
              expectedLinkId: 4,
              expectedItemId: 13,
              expectedLinkUpdatedAt: 100,
              policy: { kind: 'expectedHash', expectedDiskHash: HASH_TILE_EXT },
            },
          ],
        },
        42,
      ),
    );
    act(() => {
      emitJobEvent({
        id: 502,
        kind: 'project',
        state: 'done',
        progress: 1,
        message: '1 件を再同期しました',
        resultJson: null,
        sessionId: 42,
      });
    });
    await waitFor(() => expect(useProjectSyncStore.getState().syncApplying).toBe(false));

    // 3. MissingOnDisk 行の「再作成…」→ 警告ダイアログでキャンセルすると送信されない、確定すると CreateMissing
    vi.mocked(projectSyncApply).mockResolvedValueOnce({ jobId: 503, targetCount: 1 });
    const callsBeforeMissing = vi.mocked(projectSyncApply).mock.calls.length;
    // 再読込された sampleStatus() では gone.png が itemTrashed: true なので再作成は無効
    expect(screen.getByRole('button', { name: t.recreateResync })).toBeDisabled();

    // 非ゴミ箱状態にして再確認
    vi.mocked(projectSyncStatus).mockResolvedValueOnce({ ...base, links });
    await act(async () => {
      await useProjectSyncStore.getState().refreshSyncStatus();
    });
    const recreateBtn = screen.getByRole('button', { name: t.recreateResync });
    expect(recreateBtn).not.toBeDisabled();
    fireEvent.click(recreateBtn);
    expect(await screen.findByText(t.missingConfirmTitle)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: t.cancel }));
    expect(vi.mocked(projectSyncApply).mock.calls.length).toBe(callsBeforeMissing);

    fireEvent.click(recreateBtn);
    expect(await screen.findByText(t.missingConfirmTitle)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: t.missingConfirmButton }));
    await waitFor(() =>
      expect(projectSyncApply).toHaveBeenCalledWith(
        {
          projectId: 7,
          targets: [
            {
              relPath: 'sprites/gone.png',
              expectedLinkId: 5,
              expectedItemId: 14,
              expectedLinkUpdatedAt: 200,
              policy: { kind: 'createMissing' },
            },
          ],
        },
        42,
      ),
    );
  });

  it('onLibraryReset とプロジェクト切替で進行中の再同期状態・サマリーを破棄し、確認中のライブラリ切替では送信しない', async () => {
    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/enemy.png');

    // 一括確認ダイアログ表示中にセッション切替（sessionSeq / sessionId 変更）が起きたら確定しても送信しない
    fireEvent.click(screen.getByRole('button', { name: t.batchResyncButton('2') }));
    expect(await screen.findByText(t.batchConfirmTitle)).toBeInTheDocument();
    act(() => {
      useLibraryStore.setState((s) => ({
        ...s,
        sessionSeq: s.sessionSeq + 1,
        info: s.info ? { ...s.info, sessionId: 99 } : null,
      }));
    });
    fireEvent.click(screen.getByRole('button', { name: t.batchConfirmButton('2') }));
    expect(projectSyncApply).not.toHaveBeenCalled();

    // 進行中に onLibraryReset が起きたら全再同期状態をクリアし遅延応答を破棄する
    let resolveApply!: (v: { jobId: number; targetCount: number }) => void;
    vi.mocked(projectSyncApply).mockImplementationOnce(
      () =>
        new Promise((r) => {
          resolveApply = r;
        }),
    );
    const applyPromise = useProjectSyncStore.getState().applySync([
      {
        relPath: 'sprites/enemy.png',
        expectedLinkId: 2,
        expectedItemId: 11,
        expectedLinkUpdatedAt: 100,
        policy: { kind: 'expectedHash', expectedDiskHash: HASH_ENEMY },
      },
    ]);
    expect(useProjectSyncStore.getState().syncApplying).toBe(true);

    act(() => {
      notifyLibraryReset();
    });
    expect(useProjectSyncStore.getState().syncApplying).toBe(false);
    expect(useProjectSyncStore.getState().activeSyncJobId).toBeNull();
    expect(useProjectSyncStore.getState().lastSyncSummary).toBeNull();

    resolveApply({ jobId: 999, targetCount: 1 });
    expect(await applyPromise).toBe(false);
    expect(useProjectSyncStore.getState().activeSyncJobId).toBeNull();
  });

  it('入れ子確認ダイアログの Escape は内側だけを閉じ、外側シートを維持する', async () => {
    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/enemy.png');

    fireEvent.click(screen.getByRole('button', { name: t.batchResyncButton('2') }));
    expect(await screen.findByText(t.batchConfirmTitle)).toBeInTheDocument();
    expect(screen.getAllByRole('dialog')).toHaveLength(2);

    fireEvent.keyDown(document, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByText(t.batchConfirmTitle)).toBeNull());
    // 外側シートはまだ開いている
    expect(useProjectSyncStore.getState().projectId).toBe(7);
    expect(screen.getByText(t.title('My Godot Game'))).toBeInTheDocument();
  });

  it('進行中の SyncApply はシートを閉じて同じプロジェクトを開き直しても再接続し、paused 状態で固着せず再開・中止できる', async () => {
    vi.mocked(projectSyncApply).mockResolvedValueOnce({ jobId: 801, targetCount: 5 });
    vi.mocked(projectSyncLastResult).mockResolvedValue({
      jobId: 801,
      projectId: 7,
      state: 'running',
      total: 5,
      applied: 2,
      alreadyUpToDate: 0,
      skippedConflict: 0,
      skippedMissing: 0,
      skippedUnowned: 0,
      skippedOriginalSource: 0,
      failed: 0,
      message: '再同期中: 2 / 5 件',
      details: [],
    });

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/enemy.png');

    // 単発再同期を開始して進行中にする
    fireEvent.click(screen.getAllByRole('button', { name: t.resync })[0]!);
    await waitFor(() => expect(useProjectSyncStore.getState().activeSyncJobId).toBe(801));
    act(() => {
      emitJobEvent({
        id: 801,
        kind: 'project',
        state: 'running',
        progress: 0.4,
        message: '再同期中: 2 / 5 件',
        resultJson: null,
        sessionId: 42,
      });
    });
    expect(await screen.findByText('再同期中: 2 / 5 件')).toBeInTheDocument();

    // シートを閉じて同じプロジェクトを開き直す → 進行中ジョブへ自動再接続される
    act(() => {
      closeProjectSyncSheet();
    });
    expect(useProjectSyncStore.getState().projectId).toBeNull();

    act(() => {
      openProjectSyncSheet(7);
    });
    expect(useProjectSyncStore.getState().activeSyncJobId).toBe(801);
    expect(useProjectSyncStore.getState().syncApplying).toBe(true);
    expect(await screen.findByText('再同期中: 2 / 5 件')).toBeInTheDocument();

    // paused イベントが来たらロック固着せず一時停止バナーと「再開」「中止」ボタンを表示
    act(() => {
      emitJobEvent({
        id: 801,
        kind: 'project',
        state: 'paused',
        progress: 0.4,
        message: null,
        resultJson: null,
        sessionId: 42,
      });
    });
    expect(await screen.findByText(t.resyncPaused)).toBeInTheDocument();
    expect(screen.getByText(t.resyncPausedHint)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: t.resyncResume }));
    await waitFor(() => expect(resumeJob).toHaveBeenCalledWith(801));

    // 再び paused にして「中止」を押すと cancelJob が呼ばれる
    act(() => {
      emitJobEvent({
        id: 801,
        kind: 'project',
        state: 'paused',
        progress: 0.4,
        message: null,
        resultJson: null,
        sessionId: 42,
      });
    });
    fireEvent.click(await screen.findByRole('button', { name: t.resyncCancel }));
    await waitFor(() => expect(cancelJob).toHaveBeenCalledWith(801));

    // onLibraryReset が起きたらセッション記憶も完全に破棄される
    act(() => {
      notifyLibraryReset();
      openProjectSyncSheet(7);
    });
    expect(useProjectSyncStore.getState().activeSyncJobId).toBeNull();
    expect(useProjectSyncStore.getState().syncApplying).toBe(false);
  });

  it('4,096 件を超える一括再同期では先頭 4,096 件へ明示スライスして送信する', async () => {
    const total = 4100;
    const manyOutdated = Array.from({ length: total }, (_, idx) => ({
      id: idx + 1,
      projectId: 7,
      relPath: `sprites/out_${String(idx).padStart(4, '0')}.png`,
      itemId: 1000 + idx,
      itemTitle: `Out ${idx}`,
      itemExt: 'png',
      itemTrashed: false,
      ownership: 'export' as const,
      state: 'outdatedCopy' as const,
      sourceChanged: true,
      diskHash: HASH_ENEMY,
      destExt: 'png',
      convertSettingsJson: null,
      missingSince: null,
      createdAt: 100,
      updatedAt: 100,
    }));
    vi.mocked(projectSyncStatus).mockResolvedValueOnce(
      sampleStatus({
        summary: {
          upToDate: 0,
          outdatedCopy: total,
          outdatedConvert: 0,
          externalConflict: 0,
          missingOnDisk: 0,
          unreadable: 0,
          unownedMatches: 0,
        },
        links: manyOutdated,
        unownedMatches: [],
      }),
    );

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/out_0000.png');

    fireEvent.click(screen.getByRole('button', { name: t.batchResyncButton('4,100') }));
    expect(await screen.findByText(t.batchConfirmTruncated('4,096', '4'))).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: t.batchConfirmButton('4,096') }));
    await waitFor(() => expect(projectSyncApply).toHaveBeenCalledTimes(1));
    const sentReq = vi.mocked(projectSyncApply).mock.calls[0]![0];
    expect(sentReq.targets).toHaveLength(4096);
    expect(sentReq.targets[0]!.relPath).toBe('sprites/out_0000.png');
    expect(sentReq.targets[4095]!.relPath).toBe('sprites/out_4095.png');
  });

  it('取り込み元ファイル（isImportSource: true）には保護ラベルを表示し「同期対象に採用」を無効化する', async () => {
    vi.mocked(projectSyncStatus).mockResolvedValueOnce(
      sampleStatus({
        unownedMatches: [
          {
            relPath: 'sprites/original_import.png',
            itemId: 21,
            itemTitle: 'Original Source',
            itemExt: 'png',
            matched: 'original',
            sizeBytes: 2048,
            isImportSource: true,
          },
        ],
      }),
    );

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    expect(await screen.findByText('sprites/original_import.png')).toBeInTheDocument();
    expect(screen.getByText(t.importSourceBadge)).toBeInTheDocument();
    expect(screen.getByText(t.importSourceProtectedHint)).toBeInTheDocument();

    const adoptBtn = screen.getByRole('button', { name: t.adopt });
    expect(adoptBtn).toBeDisabled();
    fireEvent.click(adoptBtn);
    expect(askConfirm).not.toHaveBeenCalled();
    expect(projectSyncAdopt).not.toHaveBeenCalled();
  });

  it('再接続時にジョブ消滅（summary === null）または queued 中のキャンセル／一時停止でも固着せず復帰する', async () => {
    // 1. ジョブ消滅（NotFound → summary === null）で追跡解除・syncApplying: false へ復帰
    vi.mocked(projectSyncApply).mockResolvedValueOnce({ jobId: 901, targetCount: 1 });
    vi.mocked(projectSyncLastResult).mockResolvedValueOnce(null);

    openProjectSyncSheet(7);
    render(<ProjectSyncSheet />);
    await screen.findByText('sprites/enemy.png');

    fireEvent.click(screen.getAllByRole('button', { name: t.resync })[0]!);
    await waitFor(() => expect(useProjectSyncStore.getState().activeSyncJobId).toBe(901));

    act(() => {
      closeProjectSyncSheet();
    });
    act(() => {
      openProjectSyncSheet(7);
    });
    await waitFor(() => expect(projectSyncLastResult).toHaveBeenCalledWith(7, 901, 42));
    await waitFor(() => expect(useProjectSyncStore.getState().syncApplying).toBe(false));
    expect(useProjectSyncStore.getState().activeSyncJobId).toBeNull();

    // 2. queued 中にキャンセルされたジョブ（ゼロ件 canceled サマリー）の再接続でロック解除
    vi.mocked(projectSyncApply).mockResolvedValueOnce({ jobId: 902, targetCount: 1 });
    vi.mocked(projectSyncLastResult).mockResolvedValueOnce({
      jobId: 902,
      projectId: 7,
      state: 'canceled',
      total: 1,
      applied: 0,
      alreadyUpToDate: 0,
      skippedConflict: 0,
      skippedMissing: 0,
      skippedUnowned: 0,
      skippedOriginalSource: 0,
      failed: 0,
      message: null,
      details: [],
    });
    fireEvent.click(screen.getAllByRole('button', { name: t.resync })[0]!);
    await waitFor(() => expect(useProjectSyncStore.getState().activeSyncJobId).toBe(902));
    act(() => {
      closeProjectSyncSheet();
    });
    act(() => {
      openProjectSyncSheet(7);
    });
    await waitFor(() => expect(useProjectSyncStore.getState().syncApplying).toBe(false));
    expect(useProjectSyncStore.getState().activeSyncJobId).toBeNull();

    // 3. resumeSyncJob 待機中に既に running イベントが届いていた場合は queued へ巻き戻さない
    vi.mocked(projectSyncApply).mockResolvedValueOnce({ jobId: 903, targetCount: 1 });
    let resolveResume!: () => void;
    vi.mocked(resumeJob).mockImplementationOnce(
      () =>
        new Promise<null>((r) => {
          resolveResume = () => r(null);
        }),
    );
    fireEvent.click(screen.getAllByRole('button', { name: t.resync })[0]!);
    await waitFor(() => expect(useProjectSyncStore.getState().activeSyncJobId).toBe(903));
    act(() => {
      emitJobEvent({
        id: 903,
        kind: 'project',
        state: 'paused',
        progress: 0.2,
        message: null,
        resultJson: null,
        sessionId: 42,
      });
    });
    expect(useProjectSyncStore.getState().syncPaused).toBe(true);

    const resumePromise = useProjectSyncStore.getState().resumeSyncJob();
    // await 中に running イベントが先行到着
    act(() => {
      emitJobEvent({
        id: 903,
        kind: 'project',
        state: 'running',
        progress: 0.6,
        message: '再同期中: 3 / 5 件',
        resultJson: null,
        sessionId: 42,
      });
    });
    await act(async () => {
      resolveResume();
      await resumePromise;
    });
    expect(useProjectSyncStore.getState().syncPaused).toBe(false);
    expect(useProjectSyncStore.getState().syncJobProgress?.message).toBe('再同期中: 3 / 5 件');

    // 4. cancelSyncJob 失敗時でも別セッションへ切り替わっていれば古いセッションのエラーを通知しない
    useNoticeStore.getState().clear();
    let rejectCancel!: (err: Error) => void;
    vi.mocked(cancelJob).mockImplementationOnce(
      () =>
        new Promise<null>((_r, reject) => {
          rejectCancel = reject;
        }),
    );
    const cancelPromise = useProjectSyncStore.getState().cancelSyncJob();
    act(() => {
      useLibraryStore.setState((s) => ({
        ...s,
        sessionSeq: s.sessionSeq + 1,
        info: s.info ? { ...s.info, sessionId: 99 } : null,
      }));
    });
    await act(async () => {
      rejectCancel(new Error('stale session cancel error'));
      await cancelPromise;
    });
    expect(useNoticeStore.getState().message).toBeNull();
  });
});
