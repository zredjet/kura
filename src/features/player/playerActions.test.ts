// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';

import type { PlayQueueDto } from '../../ipc/player';
import { playQueue } from '../../ipc/player';
import { useLibraryStore } from '../../stores/libraryStore';
import { playerController, rebuildQueue, startPlayback } from './playerActions';
import { usePlayerStore } from './playerStore';

vi.mock('../../ipc/items', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../ipc/items')>()),
  getItems: vi.fn(async () => []),
}));
vi.mock('../../ipc/player', () => ({
  playQueue: vi.fn(),
  reportPlayback: vi.fn(async () => true),
  requestProxies: vi.fn(async () => null),
  openExternal: vi.fn(),
  getPlayerPrefs: vi.fn(),
  setPlayerPrefs: vi.fn(),
}));
vi.mock('../../ipc/playlists', () => ({
  savePlayState: vi.fn(async () => null),
  updatePlaylist: vi.fn(async () => null),
}));

const QUEUE_A: PlayQueueDto = {
  itemIds: [1, 2],
  unitIds: [null, null],
  indexInUnit: [0, 0],
  unitLen: [1, 1],
  imageDurationMs: [5000, 5000],
  startMs: [null, null],
  endMs: [null, null],
  groups: [],
  groupIndex: [],
  seed: 'a1b2c3d4',
  granularity: 'file',
  startIndex: 0,
  startPositionMs: 0,
  totalMs: 10_000,
  playlist: null,
};

const QUEUE_NEXT: PlayQueueDto = {
  ...QUEUE_A,
  itemIds: [2, 1],
  seed: 'deadbeef',
};

beforeEach(() => {
  vi.clearAllMocks();
  useLibraryStore.setState({
    status: 'open',
    switching: false,
    info: {
      name: 'Alpha',
      path: '/Alpha.kuralib',
      itemCount: 2,
      integrity: null,
      sessionId: 101,
    },
  });
  playerController().resetForLibrary();
  usePlayerStore.getState().close();
});

describe('playerActions のライブラリ切替セッション防御（M28-2 再レビュー）', () => {
  it('rebuildQueue は同一セッション完了時に sessionId を明示渡しし、await 中にライブラリ切替が起きたら破棄する', async () => {
    vi.mocked(playQueue).mockResolvedValueOnce(QUEUE_A);
    const startSpy = vi.spyOn(playerController(), 'start');

    await startPlayback({ kind: 'selection', entries: [1, 2] }, 'Alpha');
    expect(startSpy).toHaveBeenLastCalledWith(QUEUE_A, 0, 0, 101);

    // 1. 同一セッション（101）の rebuildQueue は sessionId=101 を渡して再開する
    vi.mocked(playQueue).mockResolvedValueOnce(QUEUE_NEXT);
    await rebuildQueue({ shuffle: true });
    expect(startSpy).toHaveBeenLastCalledWith(QUEUE_NEXT, 0, 0, 101);
    expect(usePlayerStore.getState().queue?.seed).toBe('deadbeef');

    // 2. rebuildQueue の playQueue 待ち中にライブラリが sessionId=202 へ切り替わったら、遅着結果を破棄する
    let resolveStale!: (q: PlayQueueDto) => void;
    vi.mocked(playQueue).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveStale = resolve;
        }),
    );
    const callsBefore = startSpy.mock.calls.length;
    const pending = rebuildQueue({ reseed: true });

    // 切替発生を模擬
    useLibraryStore.setState({
      info: {
        name: 'Beta',
        path: '/Beta.kuralib',
        itemCount: 1,
        integrity: null,
        sessionId: 202,
      },
    });
    resolveStale({ ...QUEUE_A, seed: '99999999' });
    await pending;

    expect(startSpy).toHaveBeenCalledTimes(callsBefore);
    expect(usePlayerStore.getState().queue?.seed).toBe('deadbeef');
    startSpy.mockRestore();
  });
});
