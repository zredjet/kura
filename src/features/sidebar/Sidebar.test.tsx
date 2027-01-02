import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { jaLibrary } from '../../i18n/ja/library';
import { nearDup } from '../../i18n/ja/workflows/nearDup';
import { useSidebarStore } from '../../stores/sidebarStore';
import { useViewStore } from '../../stores/viewStore';
import { ACTION_ATTR, Sidebar } from './Sidebar';

const mockOpenTriage = vi.fn(() => Promise.resolve());
const mockOpenNearDup = vi.fn(() => Promise.resolve());

vi.mock('../triage/triageStore', () => ({
  useTriageStore: {
    getState: () => ({ openTriage: mockOpenTriage }),
  },
}));

vi.mock('../nearDup/nearDupStore', () => ({
  useNearDupStore: {
    getState: () => ({ openNearDup: mockOpenNearDup }),
  },
}));

vi.mock('./FolderTree', () => ({ FolderTree: () => null }));
vi.mock('./LibrarySwitcher', () => ({ LibrarySwitcher: () => null }));
vi.mock('./PlaylistList', () => ({ PlaylistList: () => null }));
vi.mock('./ProjectList', () => ({ ProjectList: () => null }));
vi.mock('./RecipeList', () => ({ RecipeList: () => null }));
vi.mock('./SidebarFooter', () => ({ SidebarFooter: () => null }));
vi.mock('./SmartFolderList', () => ({ SmartFolderList: () => null }));

describe('Sidebar キーボード操作（M28-1）', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useSidebarStore.setState({ counts: null });
    useViewStore.setState({
      view: { kind: 'all' },
      parent: null,
      playlist: null,
      downloads: false,
      tags: false,
      recipe: null,
      starterRecipes: false,
      filter: [],
    });
  });

  it('↑↓ で「未整理を仕分ける」を通過しても即起動せずフォーカスだけ移る', () => {
    render(<Sidebar />);
    const tagsButton = screen.getByRole('button', { name: jaLibrary.sidebar.tags });
    const triageButton = screen.getByRole('button', { name: jaLibrary.triage.sidebarEntry });
    const nearDupButton = screen.getByRole('button', { name: nearDup.sidebarEntry });
    const randomButton = screen.getByRole('button', { name: jaLibrary.sidebar.random });

    expect(triageButton).toHaveAttribute(ACTION_ATTR, 'true');
    expect(nearDupButton).toHaveAttribute(ACTION_ATTR, 'true');

    tagsButton.focus();
    fireEvent.keyDown(tagsButton, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(triageButton);
    expect(mockOpenTriage).not.toHaveBeenCalled();

    // そのまま ↓ で「類似画像を整理」→ 次の行へ通過でき、どちらも自動起動しない
    fireEvent.keyDown(triageButton, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(nearDupButton);
    expect(mockOpenTriage).not.toHaveBeenCalled();
    expect(mockOpenNearDup).not.toHaveBeenCalled();

    fireEvent.keyDown(nearDupButton, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(randomButton);
    expect(mockOpenNearDup).not.toHaveBeenCalled();

    // ↑ で戻っても開かない
    fireEvent.keyDown(randomButton, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(nearDupButton);
    expect(mockOpenNearDup).not.toHaveBeenCalled();

    fireEvent.keyDown(nearDupButton, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(triageButton);
    expect(mockOpenTriage).not.toHaveBeenCalled();

    // クリック（Enter / Space 押下時と同じ）で起動する
    fireEvent.click(triageButton);
    expect(mockOpenTriage).toHaveBeenCalledWith('unsorted');
    fireEvent.click(nearDupButton);
    expect(mockOpenNearDup).toHaveBeenCalledTimes(1);
  });
});
