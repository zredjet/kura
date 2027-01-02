import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { handleLibraryKey } from '../../features/library/useLibraryKeys';
import { handlePlayerKey } from '../../features/player/usePlayerKeys';
import { usePlayerStore } from '../../features/player/playerStore';
import { jaApp } from '../../i18n/ja/app';
import { useLibraryStore } from '../../stores/libraryStore';
import { CANVAS_BG_OPTIONS, DEFAULT_CANVAS_BG, useThemeStore } from '../../stores/themeStore';
import { useViewStore } from '../../stores/viewStore';
import { CanvasBgPicker } from './CanvasBgPicker';

beforeEach(() => {
  localStorage.clear();
  delete document.documentElement.dataset.canvasBg;
  useThemeStore.setState({
    preference: 'dark',
    resolved: 'dark',
    canvasBg: DEFAULT_CANVAS_BG,
    themeRevision: 0,
  });
  usePlayerStore.setState({
    active: true,
    mode: 'theater',
    chromeHidden: false,
    fullscreen: false,
  });
  useLibraryStore.setState({
    status: 'open',
    switching: false,
    list: { ids: Uint32Array.from([1, 2]), aspects: new Uint16Array(2), groups: [] },
  });
  useViewStore.setState({
    selection: { ids: [1], anchor: 1, focus: 1 },
    quickLook: true,
  });
});

describe('CanvasBgPicker', () => {
  it('inline モードは 7 種のスウォッチを表示し、選択で store と data-canvas-bg を更新する', () => {
    render(<CanvasBgPicker variant="inline" />);
    const radios = screen.getAllByRole('radio');
    expect(radios).toHaveLength(CANVAS_BG_OPTIONS.length);
    expect(
      screen.getByRole('radio', { name: jaApp.appearance.canvasBgOptions['checker-dark'] }),
    ).toHaveAttribute('aria-checked', 'true');

    const whiteBtn = screen.getByRole('radio', { name: jaApp.appearance.canvasBgOptions.white });
    fireEvent.click(whiteBtn);

    expect(useThemeStore.getState().canvasBg).toBe('white');
    expect(document.documentElement.dataset.canvasBg).toBe('white');
    expect(whiteBtn).toHaveAttribute('aria-checked', 'true');
  });

  it('popover モードはボタンで開閉し、選択・Esc・外側クリック・フォーカス離脱で閉じる', () => {
    render(
      <div>
        <CanvasBgPicker variant="popover" surface="scrim" />
        <button type="button">outside</button>
      </div>,
    );
    const trigger = screen.getByRole('button', {
      name: `${jaApp.appearance.canvasBgLabel}（${jaApp.appearance.canvasBgOptions['checker-dark']}）`,
    });
    expect(trigger).toHaveAttribute('aria-expanded', 'false');

    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeInTheDocument();

    // スウォッチを選ぶと更新してポップオーバーを閉じる
    fireEvent.click(
      screen.getByRole('radio', { name: jaApp.appearance.canvasBgOptions['light-gray'] }),
    );
    expect(useThemeStore.getState().canvasBg).toBe('light-gray');
    expect(screen.queryByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeNull();

    // 再び開いて Escape で閉じる
    fireEvent.click(trigger);
    expect(screen.getByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeNull();

    // 再び開いて外側 pointerdown で閉じる
    fireEvent.click(trigger);
    expect(screen.getByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeInTheDocument();
    fireEvent.pointerDown(document.body);
    expect(screen.queryByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeNull();

    // 再び開いて外側要素へフォーカス離脱（Tab 離脱）で閉じる
    fireEvent.click(trigger);
    expect(screen.getByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeInTheDocument();
    fireEvent.focusIn(screen.getByRole('button', { name: 'outside' }));
    expect(screen.queryByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeNull();
  });

  it('暗面（data-surface="dark"）から開いたポータルは data-surface="dark" を引き継ぎ、表示中は Theater / QuickLook / Library の単一キーと Escape を遮断する', () => {
    const onPlayerKey = vi.fn((e: KeyboardEvent) => {
      if (handlePlayerKey(e)) e.preventDefault();
    });
    const onLibraryKey = vi.fn((e: KeyboardEvent) => {
      if (handleLibraryKey(e)) e.preventDefault();
    });
    window.addEventListener('keydown', onPlayerKey, true);
    window.addEventListener('keydown', onLibraryKey);

    try {
      render(
        <div data-surface="dark">
          <CanvasBgPicker variant="popover" surface="scrim" />
        </div>,
      );
      const trigger = screen.getByRole('button', {
        name: `${jaApp.appearance.canvasBgLabel}（${jaApp.appearance.canvasBgOptions['checker-dark']}）`,
      });
      fireEvent.click(trigger);

      const dialog = screen.getByRole('dialog', { name: jaApp.appearance.canvasBg });
      expect(dialog).toHaveAttribute('data-surface', 'dark');
      expect(dialog).toHaveAttribute('data-popover', 'true');

      // ポップオーバー表示中は Theater (h / Space / ArrowRight) や QuickLook (Space / ArrowRight / 3) へ漏れない
      fireEvent.keyDown(window, { key: 'h', cancelable: true });
      fireEvent.keyDown(window, { key: ' ', cancelable: true });
      fireEvent.keyDown(window, { key: 'ArrowRight', cancelable: true });
      fireEvent.keyDown(window, { key: '3', cancelable: true });
      expect(usePlayerStore.getState().chromeHidden).toBe(false);
      expect(usePlayerStore.getState().mode).toBe('theater');
      expect(useViewStore.getState().quickLook).toBe(true);
      expect(useViewStore.getState().selection.focus).toBe(1);

      // 最初の Escape はポップオーバーだけを閉じ、Theater も QuickLook も閉じない
      fireEvent.keyDown(window, { key: 'Escape', cancelable: true });
      expect(screen.queryByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeNull();
      expect(usePlayerStore.getState().mode).toBe('theater');
      expect(useViewStore.getState().quickLook).toBe(true);
    } finally {
      window.removeEventListener('keydown', onPlayerKey, true);
      window.removeEventListener('keydown', onLibraryKey);
    }
  });
});
