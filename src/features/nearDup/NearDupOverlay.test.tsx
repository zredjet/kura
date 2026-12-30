import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
import type { NearDupGroupDto, NearDupStatusDto } from '../../ipc/nearDup';
import { notifyLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { useViewStore } from '../../stores/viewStore';
import { handleLibraryKey } from '../library/useLibraryKeys';
import { handlePlayerKey } from '../player/usePlayerKeys';
import { handleTriageKey } from '../triage/triageKeys';
import { useTriageStore } from '../triage/triageStore';
import { NearDupOverlay } from './NearDupOverlay';
import { useNearDupStore } from './nearDupStore';

const mockGetNearDupStatus = vi.fn();
const mockStartNearDupBackfill = vi.fn();
const mockGetNearDupGroups = vi.fn();
const mockDismissNearDupGroup = vi.fn();
const mockKeepBestTrashRest = vi.fn();
const mockCreateSetUnit = vi.fn();
const mockNotify = vi.fn();

vi.mock('../../ipc/nearDup', () => ({
  getNearDupStatus: (...args: unknown[]) => mockGetNearDupStatus(...args),
  startNearDupBackfill: (...args: unknown[]) => mockStartNearDupBackfill(...args),
  getNearDupGroups: (...args: unknown[]) => mockGetNearDupGroups(...args),
  dismissNearDupGroup: (...args: unknown[]) => mockDismissNearDupGroup(...args),
  keepBestTrashRest: (...args: unknown[]) => mockKeepBestTrashRest(...args),
}));

vi.mock('../../ipc/units', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../ipc/units')>();
  return {
    ...actual,
    createSetUnit: (...args: unknown[]) => mockCreateSetUnit(...args),
  };
});

vi.mock('../../stores/noticeStore', () => ({
  notify: (...args: unknown[]) => mockNotify(...args),
}));

const SAMPLE_STATUS: NearDupStatusDto = {
  totalEligible: 10,
  hashedCount: 8,
  staleCount: 1,
  pendingCount: 2,
  jobRunning: false,
};

function makeGroup(overrides: Partial<NearDupGroupDto> = {}): NearDupGroupDto {
  return {
    groupKey: 'phash:1,2',
    blobIds: [1, 2],
    distance: 2,
    exactDuplicate: false,
    suggestedBest: 101,
    hasCreditConflict: true,
    items: [
      {
        itemId: 101,
        blobId: 1,
        hash: 'aa'.repeat(32),
        title: 'アイコン高解像度',
        originalName: 'icon_hd.png',
        ext: 'png',
        width: 1024,
        height: 1024,
        sizeBytes: 12000,
        rating: 4,
        thumbRev: 1,
        importedAt: 1000,
        unitId: null,
        projectLinkCount: 0,
        credit: {
          licenseId: 2,
          licenseName: 'CC BY 4.0',
          author: 'Alice',
          work: 'Pack A',
          url: null,
          credit: null,
        },
      },
      {
        itemId: 102,
        blobId: 2,
        hash: 'bb'.repeat(32),
        title: 'アイコン圧縮版',
        originalName: 'icon_low.jpg',
        ext: 'jpg',
        width: 512,
        height: 512,
        sizeBytes: 3000,
        rating: 2,
        thumbRev: 1,
        importedAt: 2000,
        unitId: null,
        projectLinkCount: 2,
        credit: {
          licenseId: 10,
          licenseName: 'MIT',
          author: 'Bob',
          work: 'Pack B',
          url: null,
          credit: null,
        },
      },
    ],
    ...overrides,
  };
}

describe('NearDupOverlay（M30）', () => {
  const originalOffsetHeight = Object.getOwnPropertyDescriptor(
    HTMLElement.prototype,
    'offsetHeight',
  );
  const originalClientHeight = Object.getOwnPropertyDescriptor(
    HTMLElement.prototype,
    'clientHeight',
  );

  beforeEach(() => {
    vi.clearAllMocks();
    Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
      configurable: true,
      get: () => 600,
    });
    Object.defineProperty(HTMLElement.prototype, 'clientHeight', {
      configurable: true,
      get: () => 600,
    });
    useLibraryStore.setState({
      status: 'open',
      sessionSeq: 7,
      info: {
        name: 'Test',
        path: '/tmp/test.kuralib',
        itemCount: 10,
        integrity: null,
        sessionId: 42,
      },
      loadList: vi.fn(() => Promise.resolve()),
      refresh: vi.fn(() => Promise.resolve()),
    });
    useViewStore.setState({ quickLook: false });
    useNearDupStore.getState().resetForLibrary();

    mockGetNearDupStatus.mockResolvedValue(SAMPLE_STATUS);
    mockStartNearDupBackfill.mockResolvedValue(true);
    mockGetNearDupGroups.mockResolvedValue({
      threshold: 6,
      includeLowVar: false,
      totalGroups: 1,
      truncated: false,
      groups: [makeGroup()],
    });
    mockCreateSetUnit.mockResolvedValue(55);
    mockDismissNearDupGroup.mockResolvedValue(1);
    mockKeepBestTrashRest.mockResolvedValue({
      keptItemId: 101,
      trashedIds: [102],
      mergedTags: 1,
      mergedFolders: 2,
      projectLinkedTrashedCount: 1,
    });
  });

  afterEach(() => {
    useNearDupStore.getState().resetForLibrary();
    if (originalOffsetHeight) {
      Object.defineProperty(HTMLElement.prototype, 'offsetHeight', originalOffsetHeight);
    }
    if (originalClientHeight) {
      Object.defineProperty(HTMLElement.prototype, 'clientHeight', originalClientHeight);
    }
  });

  it('オーバーレイ表示・閾値切替・バックフィル起動・ユニットまとめ（sessionId 渡し）が動く', async () => {
    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });

    const overlay = document.querySelector('[data-near-dup="true"]') as HTMLElement;
    expect(overlay).not.toBeNull();
    expect(screen.getByText(/8 \/ 10 解析済み/)).toBeInTheDocument();
    expect(screen.getByText('アイコン高解像度')).toBeInTheDocument();
    expect(screen.getByText('プロジェクト連携中（2 件）')).toBeInTheDocument();
    expect(mockGetNearDupStatus).toHaveBeenCalledWith(42);
    expect(mockGetNearDupGroups).toHaveBeenCalledWith(6, false, 100, 42);

    // 裏のキー操作（ライブラリ・シアター・トリアージ）が遮断される
    useTriageStore.setState({ open: true });
    expect(handleLibraryKey(new KeyboardEvent('keydown', { key: 'a' }))).toBe(false);
    expect(handlePlayerKey(new KeyboardEvent('keydown', { key: ' ' }))).toBe(false);
    expect(handleTriageKey(new KeyboardEvent('keydown', { key: 's' }))).toBe(false);
    useTriageStore.setState({ open: false });

    // バックフィル起動
    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.startBackfill }));
    await waitFor(() => expect(mockStartNearDupBackfill).toHaveBeenCalledWith(42));

    // しきい値切替（厳密 ≤4）
    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.thresholdStrict }));
    await waitFor(() => expect(mockGetNearDupGroups).toHaveBeenCalledWith(4, false, 100, 42));

    // 主導線「ユニットにまとめる」
    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.actionGroupUnit }));
    await waitFor(() =>
      expect(mockCreateSetUnit).toHaveBeenCalledWith(
        ja.nearDup.defaultUnitName('アイコン高解像度'),
        [101, 102],
        42,
      ),
    );
    expect(useNearDupStore.getState().dirty).toBe(true);
  });

  it('最良を残してゴミ箱へ：M31a 連携警告とクレジット競合の明示選択を強制する', async () => {
    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });

    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.actionCleanup }));
    expect(screen.getByRole('alert')).toHaveTextContent(ja.nearDup.cleanupProjectWarningTitle);
    expect(screen.getByText(ja.nearDup.cleanupCreditTitle)).toBeInTheDocument();

    // クレジット未選択のうちは確定ボタンが無効
    const confirmBtn = screen.getByRole('button', { name: ja.nearDup.cleanupConfirm });
    expect(confirmBtn).toBeDisabled();

    // クレジット元（Bob / MIT）を明示選択
    const creditRadios = screen
      .getByRole('radiogroup', { name: ja.nearDup.cleanupCreditTitle })
      .querySelectorAll<HTMLInputElement>('input[type="radio"]');
    fireEvent.click(creditRadios[1]!);
    expect(confirmBtn).not.toBeDisabled();

    fireEvent.click(confirmBtn);
    await waitFor(() => expect(mockKeepBestTrashRest).toHaveBeenCalledWith(101, [102], 102, 42));
    await waitFor(() => expect(screen.getByText(ja.nearDup.empty)).toBeInTheDocument());
  });

  it('類似ではない操作・Escape 譲渡・onLibraryReset クローズが安全に動く', async () => {
    const opener = document.createElement('button');
    document.body.appendChild(opener);
    opener.focus();

    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });

    // 却下
    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.actionDismiss }));
    await waitFor(() => expect(mockDismissNearDupGroup).toHaveBeenCalledWith([1, 2], 42));

    // 上位ダイアログ表示中は Escape を譲る
    const fakeSheet = document.createElement('div');
    fakeSheet.setAttribute('data-sheet', '');
    document.body.appendChild(fakeSheet);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(useNearDupStore.getState().open).toBe(true);
    fakeSheet.remove();

    // ライブラリ切替リセットで即クローズ・状態破棄
    act(() => {
      notifyLibraryReset();
    });
    expect(useNearDupStore.getState().open).toBe(false);
    expect(useNearDupStore.getState().groups).toEqual([]);
    opener.remove();
  });

  it('単色画像トグルと多数グループの再オープンリセットが動く', async () => {
    const many = Array.from({ length: 12 }, (_, i) =>
      makeGroup({
        groupKey: `phash:${i * 2 + 1},${i * 2 + 2}`,
        blobIds: [i * 2 + 1, i * 2 + 2],
        hasCreditConflict: false,
      }),
    );
    mockGetNearDupGroups.mockResolvedValue({
      threshold: 6,
      includeLowVar: false,
      totalGroups: many.length,
      truncated: false,
      groups: many,
    });

    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });

    fireEvent.click(screen.getByLabelText(ja.nearDup.includeLowVar));
    await waitFor(() => expect(mockGetNearDupGroups).toHaveBeenCalledWith(6, true, 100, 42));

    act(() => {
      useNearDupStore.getState().closeNearDup();
    });
    expect(document.querySelector('[data-near-dup="true"]')).toBeNull();

    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });
    expect(document.querySelector('[data-near-dup="true"]')).not.toBeNull();
  });
});
