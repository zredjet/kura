import { beforeEach, describe, expect, it, vi } from 'vitest';

import { askText } from '../../components/Overlay/overlayStore';
import { queryIds, unitEntry } from '../../ipc/items';
import { createSetUnit } from '../../ipc/units';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { groupEntries } from './actions';

vi.mock('../../components/Overlay/overlayStore', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../components/Overlay/overlayStore')>();
  return {
    ...actual,
    askText: vi.fn(),
  };
});

vi.mock('../../ipc/items', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../ipc/items')>();
  return {
    ...actual,
    queryIds: vi.fn(),
  };
});

vi.mock('../../ipc/units', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../ipc/units')>();
  return {
    ...actual,
    createSetUnit: vi.fn(),
  };
});

vi.mock('../../stores/noticeStore', () => ({
  notify: vi.fn(),
}));

describe('groupEntries（sessionId 先取りと stale ガード）', () => {
  const loadList = vi.fn(() => Promise.resolve());
  const refresh = vi.fn(() => Promise.resolve());
  const sidebarLoad = vi.fn(() => Promise.resolve());

  beforeEach(() => {
    vi.clearAllMocks();
    useLibraryStore.setState({
      status: 'open',
      switching: false,
      info: {
        name: 'A',
        path: '/tmp/a.kuralib',
        itemCount: 2,
        integrity: null,
        sessionId: 10,
      },
      loadList,
      refresh,
    });
    useSidebarStore.setState({ load: sidebarLoad });
    useViewStore.setState({ collapseUnits: true, view: { kind: 'all' } });
  });

  it('askText 待機中にライブラリが切り替わったら createSetUnit を呼ばず中断する', async () => {
    vi.mocked(askText).mockImplementationOnce(async () => {
      useLibraryStore.setState({
        info: {
          name: 'B',
          path: '/tmp/b.kuralib',
          itemCount: 1,
          integrity: null,
          sessionId: 20,
        },
      });
      return '新ユニット';
    });

    await groupEntries([1, 2]);
    expect(createSetUnit).not.toHaveBeenCalled();
    expect(notify).not.toHaveBeenCalled();
    expect(loadList).not.toHaveBeenCalled();
  });

  it('expandEntries 待機中にライブラリが切り替わったら askText 以降へ進まない', async () => {
    vi.mocked(queryIds).mockImplementationOnce(async () => {
      useLibraryStore.setState({
        info: {
          name: 'B',
          path: '/tmp/b.kuralib',
          itemCount: 1,
          integrity: null,
          sessionId: 20,
        },
      });
      return {
        ids: new Uint32Array([1, 2]),
        aspects: new Uint16Array([1000, 1000]),
        groups: [],
      };
    });

    await groupEntries([unitEntry(1)]);
    expect(queryIds).toHaveBeenCalledWith({ kind: 'unit', id: 1 });
    expect(askText).not.toHaveBeenCalled();
    expect(createSetUnit).not.toHaveBeenCalled();
  });

  it('createSetUnit 待機中にライブラリが切り替わったら通知・一覧更新・選択変更を行わない', async () => {
    vi.mocked(askText).mockResolvedValueOnce('新ユニット');
    vi.mocked(createSetUnit).mockImplementationOnce(async () => {
      useLibraryStore.setState({
        info: {
          name: 'B',
          path: '/tmp/b.kuralib',
          itemCount: 1,
          integrity: null,
          sessionId: 20,
        },
      });
      return 77;
    });

    await groupEntries([1, 2]);
    expect(createSetUnit).toHaveBeenCalledWith('新ユニット', [1, 2], 10);
    expect(notify).not.toHaveBeenCalled();
    expect(loadList).not.toHaveBeenCalled();
    expect(sidebarLoad).not.toHaveBeenCalled();
  });
});
