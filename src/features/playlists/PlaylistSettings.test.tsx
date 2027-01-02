import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { Menu } from '../../components/Menu/Menu';
import { useMenuStore } from '../../components/Menu/menuStore';
import { jaLibrary } from '../../i18n/ja/library';
import type { PlaylistDto } from '../../ipc/playlists';
import { updatePlaylistSettings } from './playlistActions';
import { PlaylistOptions } from './PlaylistSettings';

vi.mock('./playlistActions', () => ({
  updatePlaylistSettings: vi.fn(async () => true),
}));

const t = jaLibrary.playlist;

const BASE_PLAYLIST: PlaylistDto = {
  id: 1,
  name: 'テスト',
  kind: 'manual',
  granularity: 'file',
  shuffle: false,
  seed: null,
  seedLocked: false,
  regenerateOnPlay: false,
  weightByRating: false,
  maxSameKindRun: 2,
  dedupItems: true,
  imageDurationMs: 8000,
  bgmThroughImages: true,
  repeatMode: 'off',
  rule: null,
  limit: { kind: null, value: 0 },
  unitMatch: 'any',
  includeLooseItems: false,
  sort: { key: 'imported', desc: true },
  generatedAt: null,
  resume: null,
};

describe('PlaylistOptions（画像の表示時間。ADR-274）', () => {
  beforeEach(() => {
    vi.mocked(updatePlaylistSettings).mockClear();
    useMenuStore.getState().close();
  });

  it('30 秒以降を 10 秒刻みで 120 秒まで選べ、120 秒を保存できる', () => {
    render(
      <>
        <PlaylistOptions playlist={BASE_PLAYLIST} />
        <Menu />
      </>,
    );
    fireEvent.click(screen.getByRole('button', { name: `${t.imageDuration}：${t.seconds('8')}` }));
    const expected = [3, 5, 8, 10, 15, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120].map((n) =>
      t.seconds(String(n)),
    );
    const items = screen.getAllByRole('menuitem').map((el) => el.textContent);
    expect(items).toEqual(expected);

    fireEvent.click(screen.getByRole('menuitem', { name: t.seconds('120') }));
    expect(updatePlaylistSettings).toHaveBeenCalledWith(1, { imageDurationMs: 120_000 });
  });
});
