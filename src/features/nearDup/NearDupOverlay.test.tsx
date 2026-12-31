import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ja } from '../../i18n/ja';
import type { JobProgress } from '../../ipc/jobs';
import type { NearDupGroupDto, NearDupStatusDto } from '../../ipc/nearDup';
import { invalidateItems, invalidateUnits } from '../../stores/itemCache';
import { notifyLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { useSidebarStore } from '../../stores/sidebarStore';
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
const mockSidebarLoad = vi.fn(() => Promise.resolve());
const mockLoadList = vi.fn(() => Promise.resolve());
const mockRefresh = vi.fn(() => Promise.resolve());

const jobListeners = vi.hoisted(() => new Set<(event: JobProgress) => void>());

function emitJob(event: JobProgress): void {
  for (const listener of jobListeners) {
    listener(event);
  }
}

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

vi.mock('../../stores/jobsStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../stores/jobsStore')>();
  return {
    ...actual,
    onAnyJob: (listener: (event: JobProgress) => void) => {
      jobListeners.add(listener);
      return () => {
        jobListeners.delete(listener);
      };
    },
  };
});

vi.mock('../../stores/itemCache', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../stores/itemCache')>();
  return {
    ...actual,
    invalidateItems: vi.fn(),
    invalidateUnits: vi.fn(),
  };
});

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
    totalBlobCount: 2,
    truncatedBlobs: false,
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
        thumbState: 'ready',
        thumbRev: 3,
        alpha: 'partial',
        pixelArt: true,
        importedAt: 1000,
        unitId: null,
        unitIds: [],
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
        thumbState: 'missing',
        thumbRev: 1,
        alpha: null,
        pixelArt: false,
        importedAt: 2000,
        unitId: 99,
        unitIds: [99],
        projectLinkCount: 2,
        credit: {
          licenseId: 10,
          licenseName: 'MIT',
          author: 'Bob',
          work: 'Pack B',
          url: 'https://example.com/bob',
          credit: null,
        },
      },
    ],
    ...overrides,
  };
}

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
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
  const originalClientWidth = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientWidth');
  const originalGetBoundingClientRect = HTMLElement.prototype.getBoundingClientRect;

  beforeEach(() => {
    vi.clearAllMocks();
    Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
      configurable: true,
      get(this: HTMLElement) {
        if (this.hasAttribute('data-index')) {
          return Number(this.getAttribute('data-index')) % 2 === 0 ? 340 : 220;
        }
        return 600;
      },
    });
    Object.defineProperty(HTMLElement.prototype, 'clientHeight', {
      configurable: true,
      get() {
        return 600;
      },
    });
    Object.defineProperty(HTMLElement.prototype, 'clientWidth', {
      configurable: true,
      get() {
        return 200;
      },
    });
    HTMLElement.prototype.getBoundingClientRect = function (this: HTMLElement): DOMRect {
      const h = this.hasAttribute('data-index')
        ? Number(this.getAttribute('data-index')) % 2 === 0
          ? 340
          : 220
        : 600;
      return {
        x: 0,
        y: 0,
        top: 0,
        left: 0,
        right: 200,
        bottom: h,
        width: 200,
        height: h,
        toJSON: () => ({}),
      };
    };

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
      loadList: mockLoadList,
      refresh: mockRefresh,
    });
    useSidebarStore.setState({ load: mockSidebarLoad });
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
    HTMLElement.prototype.getBoundingClientRect = originalGetBoundingClientRect;
    if (originalOffsetHeight) {
      Object.defineProperty(HTMLElement.prototype, 'offsetHeight', originalOffsetHeight);
    }
    if (originalClientHeight) {
      Object.defineProperty(HTMLElement.prototype, 'clientHeight', originalClientHeight);
    }
    if (originalClientWidth) {
      Object.defineProperty(HTMLElement.prototype, 'clientWidth', originalClientWidth);
    }
  });

  it('オーバーレイ表示・MediaImage 実メタデータ・閾値切替・バックフィル起動・ユニットまとめが動く', async () => {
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

    // MediaImage に thumbState / thumbRev / alpha / pixelArt と fallback が実伝搬する
    const img = overlay.querySelector('img') as HTMLImageElement;
    expect(img).not.toBeNull();
    expect(img.getAttribute('src')).toContain('?r=3');
    Object.defineProperty(img, 'naturalWidth', { configurable: true, value: 32 });
    Object.defineProperty(img, 'naturalHeight', { configurable: true, value: 32 });
    fireEvent.load(img);
    await waitFor(() => {
      expect(img.getAttribute('data-checker')).toBe('true');
      expect(img.getAttribute('data-render')).toBe('pixelated');
    });
    expect(screen.getByText('JPG')).toBeInTheDocument();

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
    const unitBtn = screen.getByRole('button', { name: ja.nearDup.actionGroupUnit });
    fireEvent.click(unitBtn);
    await waitFor(() =>
      expect(mockCreateSetUnit).toHaveBeenCalledWith(
        ja.nearDup.defaultUnitName('アイコン高解像度'),
        [101, 102],
        42,
      ),
    );
    expect(invalidateUnits).toHaveBeenCalledWith();
    expect(mockSidebarLoad).toHaveBeenCalled();
    expect(useNearDupStore.getState().dirty).toBe(true);
    // 全項目が同一ユニットに入ったらボタンは無効化される
    await waitFor(() => expect(unitBtn).toBeDisabled());
  });

  it('最良を残してゴミ箱へ：M31a/ユニット警告・空クレジット除外・内部エラー表示・busy 中 Escape 抑止・スナップショット固定', async () => {
    const base = makeGroup();
    const withEmptyCredit = makeGroup({
      items: [
        ...base.items,
        {
          ...base.items[0]!,
          itemId: 103,
          blobId: 3,
          hash: 'cc'.repeat(32),
          title: 'クレジット無しバージョン',
          credit: null,
        },
      ],
      blobIds: [1, 2, 3],
      totalBlobCount: 3,
    });
    mockGetNearDupGroups.mockResolvedValue({
      threshold: 6,
      includeLowVar: false,
      totalGroups: 1,
      truncated: false,
      groups: [withEmptyCredit],
    });

    const cleanupDef = deferred<{
      keptItemId: number;
      trashedIds: number[];
      mergedTags: number;
      mergedFolders: number;
      projectLinkedTrashedCount: number;
    }>();
    mockKeepBestTrashRest.mockImplementationOnce(() => cleanupDef.promise);

    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });

    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.actionCleanup }));
    // プロジェクト連携警告とユニット所属警告の両方が表示される
    const alerts = screen.getAllByRole('alert');
    expect(alerts.some((a) => a.textContent?.includes(ja.nearDup.cleanupProjectWarningTitle))).toBe(
      true,
    );
    expect(alerts.some((a) => a.textContent?.includes(ja.nearDup.cleanupUnitWarningTitle))).toBe(
      true,
    );

    // クレジット選択肢から空クレジットのアイテム（103）が除外されている
    const creditGroup = screen.getByRole('radiogroup', { name: ja.nearDup.cleanupCreditTitle });
    const creditRadios = creditGroup.querySelectorAll<HTMLInputElement>('input[type="radio"]');
    expect(creditRadios).toHaveLength(2);
    expect(creditGroup.textContent).not.toContain('クレジット無しバージョン');

    // バックグラウンドで groups が変わってもダイアログ表示中のスナップショットは固定される
    act(() => {
      useNearDupStore.setState({ groups: [] });
    });
    expect(screen.getByText(ja.nearDup.cleanupDialogTitle)).toBeInTheDocument();

    // クレジット未選択のうちは確定ボタン無効
    const confirmBtn = screen.getByRole('button', { name: ja.nearDup.cleanupConfirm });
    expect(confirmBtn).toBeDisabled();

    fireEvent.click(creditRadios[1]!);
    expect(confirmBtn).not.toBeDisabled();

    // 実行中に Escape を押してもダイアログは閉じない
    fireEvent.click(confirmBtn);
    await waitFor(() => expect(useNearDupStore.getState().busyGroupKey).toBe('phash:1,2'));
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.getByText(ja.nearDup.cleanupDialogTitle)).toBeInTheDocument();

    // 失敗時はエラーがダイアログ内部に表示される
    await act(async () => {
      cleanupDef.reject(new Error('競合しました'));
      await cleanupDef.promise.catch(() => {});
    });
    const dialog = screen.getByRole('dialog', { name: ja.nearDup.cleanupDialogTitle });
    expect(dialog.textContent).toContain('競合しました');

    // 再実行して expectedBlobs 付きで成功する
    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.cleanupConfirm }));
    await waitFor(() =>
      expect(mockKeepBestTrashRest).toHaveBeenLastCalledWith(
        101,
        [102, 103],
        [
          { itemId: 101, blobId: 1 },
          { itemId: 102, blobId: 2 },
          { itemId: 103, blobId: 3 },
        ],
        102,
        42,
      ),
    );
    expect(invalidateItems).toHaveBeenCalledWith([101, 102]);
    expect(invalidateUnits).toHaveBeenCalledWith();
    await waitFor(() => expect(screen.getByText(ja.nearDup.empty)).toBeInTheDocument());
  });

  it('truncatedBlobs は一括却下を無効化し、遅延 loadGroups が却下済みグループを復活させない', async () => {
    const truncated = makeGroup({
      groupKey: 'phash:10,11',
      blobIds: [10, 11],
      totalBlobCount: 60,
      truncatedBlobs: true,
      hasCreditConflict: false,
    });
    const normal = makeGroup({
      groupKey: 'phash:1,2',
      blobIds: [1, 2],
      totalBlobCount: 2,
      truncatedBlobs: false,
      hasCreditConflict: false,
    });
    mockGetNearDupGroups.mockResolvedValue({
      threshold: 6,
      includeLowVar: false,
      totalGroups: 2,
      truncated: false,
      groups: [truncated, normal],
    });

    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });

    expect(screen.getByText(ja.nearDup.truncatedBlobsBadge('2', '60'))).toBeInTheDocument();
    const dismissButtons = screen.getAllByRole('button', { name: ja.nearDup.actionDismiss });
    expect(dismissButtons[0]).toBeDisabled();
    expect(dismissButtons[1]).not.toBeDisabled();

    // 遅延する loadGroups を開始した直後に dismiss を成功させても復活しない
    const staleLoad = deferred<{
      threshold: number;
      includeLowVar: boolean;
      totalGroups: number;
      truncated: boolean;
      groups: NearDupGroupDto[];
    }>();
    mockGetNearDupGroups.mockImplementationOnce(() => staleLoad.promise);
    const loadPromise = useNearDupStore.getState().loadGroups();

    fireEvent.click(dismissButtons[1]!);
    await waitFor(() => expect(mockDismissNearDupGroup).toHaveBeenCalledWith([1, 2], 42));

    await act(async () => {
      staleLoad.resolve({
        threshold: 6,
        includeLowVar: false,
        totalGroups: 2,
        truncated: false,
        groups: [truncated, normal],
      });
      await loadPromise;
    });
    expect(useNearDupStore.getState().groups.map((g) => g.groupKey)).toEqual(['phash:10,11']);
  });

  it('閉鎖後に完了した変更操作もキャッシュ無効化とバックグラウンドの一覧更新を実行する', async () => {
    const unitDef = deferred<number>();
    mockCreateSetUnit.mockImplementationOnce(() => unitDef.promise);

    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });

    const p = useNearDupStore.getState().groupIntoSetUnit('phash:1,2');
    act(() => {
      useNearDupStore.getState().closeNearDup();
    });
    expect(useNearDupStore.getState().open).toBe(false);

    await act(async () => {
      unitDef.resolve(77);
      await p;
    });

    expect(invalidateItems).toHaveBeenCalledWith([101, 102]);
    expect(invalidateUnits).toHaveBeenCalledWith();
    expect(mockSidebarLoad).toHaveBeenCalled();
    expect(mockLoadList).toHaveBeenCalled();
    expect(mockRefresh).toHaveBeenCalled();
  });

  it('onAnyJob の running 連続通知では DB ステータス再取得を繰り返さず、ダイアログ中の done を保留して閉鎖後に反映する', async () => {
    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });
    expect(jobListeners.size).toBeGreaterThan(0);
    mockGetNearDupStatus.mockClear();
    mockGetNearDupGroups.mockClear();

    // 初回 running（状態遷移）は 1 回だけ status 再取得、続く running は進捗文言更新のみ
    act(() => {
      emitJob({
        id: 1,
        sessionId: 42,
        kind: 'phash',
        state: 'running',
        progress: 0.2,
        message: '2 / 10 件',
        resultJson: null,
      });
      emitJob({
        id: 1,
        sessionId: 42,
        kind: 'phash',
        state: 'running',
        progress: 0.5,
        message: '5 / 10 件',
        resultJson: null,
      });
      emitJob({
        id: 1,
        sessionId: 42,
        kind: 'phash',
        state: 'running',
        progress: 0.8,
        message: '8 / 10 件',
        resultJson: null,
      });
    });
    expect(mockGetNearDupStatus).toHaveBeenCalledTimes(1);
    expect(screen.getByText(/8 \/ 10 件/)).toBeInTheDocument();

    // CleanupDialog 表示中に done が来ても再読込を保留する
    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.actionCleanup }));
    act(() => {
      emitJob({
        id: 1,
        sessionId: 42,
        kind: 'phash',
        state: 'done',
        progress: 1,
        message: '解析完了',
        resultJson: '{}',
      });
    });
    expect(mockGetNearDupGroups).not.toHaveBeenCalled();
    expect(useNearDupStore.getState().pendingDoneReload).toBe(true);

    // ダイアログを閉じたら保留していた再読込を実行する
    fireEvent.click(screen.getByRole('button', { name: ja.nearDup.cleanupCancel }));
    await waitFor(() => expect(mockGetNearDupGroups).toHaveBeenCalledTimes(1));
    expect(useNearDupStore.getState().pendingDoneReload).toBe(false);
  });

  it('Shift+Tab フォーカストラップが通知ボタンからオーバーレイ末尾要素へ戻り、Escape 譲渡・onLibraryReset が機能する', async () => {
    const notice = document.createElement('div');
    notice.setAttribute('data-notice', '');
    const noticeBtn = document.createElement('button');
    noticeBtn.textContent = '元に戻す';
    notice.appendChild(noticeBtn);
    document.body.appendChild(notice);

    render(<NearDupOverlay />);
    await act(async () => {
      await useNearDupStore.getState().openNearDup();
    });

    const overlay = document.querySelector('[data-near-dup="true"]') as HTMLElement;
    const insideButtons = Array.from(
      overlay.querySelectorAll<HTMLElement>('button:not(:disabled)'),
    );
    const lastInside = insideButtons[insideButtons.length - 1]!;

    // 通知ボタンから Shift+Tab でオーバーレイ内最後のボタンへ戻る
    noticeBtn.focus();
    fireEvent.keyDown(document, { key: 'Tab', shiftKey: true });
    expect(document.activeElement).toBe(lastInside);

    // 上位ダイアログ表示中は Escape を譲る
    const fakeSheet = document.createElement('div');
    fakeSheet.setAttribute('data-sheet', '');
    document.body.appendChild(fakeSheet);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(useNearDupStore.getState().open).toBe(true);
    fakeSheet.remove();

    act(() => {
      notifyLibraryReset();
    });
    expect(useNearDupStore.getState().open).toBe(false);
    expect(useNearDupStore.getState().groups).toEqual([]);
    notice.remove();
  });

  it('仮想スクロールが offsetHeight モックで非重複 translateY を配置し、再オープンで計測をリセットする', async () => {
    const many = Array.from({ length: 12 }, (_, i) =>
      makeGroup({
        groupKey: `phash:${i * 2 + 1},${i * 2 + 2}`,
        blobIds: [i * 2 + 1, i * 2 + 2],
        totalBlobCount: 2,
        truncatedBlobs: false,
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

    const rows = Array.from(document.querySelectorAll<HTMLElement>('[data-index]'));
    expect(rows.length).toBeGreaterThanOrEqual(2);
    const starts = rows.map((el) => {
      const m = /translateY\((-?\d+(?:\.\d+)?)px\)/.exec(el.style.transform);
      return m ? Number(m[1]) : NaN;
    });
    for (let i = 1; i < starts.length; i++) {
      const prevIdx = Number(rows[i - 1]!.getAttribute('data-index'));
      const expectedMin = starts[i - 1]! + (prevIdx % 2 === 0 ? 340 : 220);
      expect(starts[i]!).toBeGreaterThanOrEqual(expectedMin);
    }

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
