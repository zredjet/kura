import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';

import { ja } from '../../i18n/ja';
import { CANVAS_BG_OPTIONS, DEFAULT_CANVAS_BG, useThemeStore } from '../../stores/themeStore';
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
});

describe('CanvasBgPicker', () => {
  it('inline モードは 7 種のスウォッチを表示し、選択で store と data-canvas-bg を更新する', () => {
    render(<CanvasBgPicker variant="inline" />);
    const radios = screen.getAllByRole('radio');
    expect(radios).toHaveLength(CANVAS_BG_OPTIONS.length);
    expect(
      screen.getByRole('radio', { name: ja.appearance.canvasBgOptions['checker-dark'] }),
    ).toHaveAttribute('aria-checked', 'true');

    const whiteBtn = screen.getByRole('radio', { name: ja.appearance.canvasBgOptions.white });
    fireEvent.click(whiteBtn);

    expect(useThemeStore.getState().canvasBg).toBe('white');
    expect(document.documentElement.dataset.canvasBg).toBe('white');
    expect(whiteBtn).toHaveAttribute('aria-checked', 'true');
  });

  it('popover モードはボタンで開閉し、選択・Esc・外側クリックで閉じる', () => {
    render(<CanvasBgPicker variant="popover" surface="scrim" />);
    const trigger = screen.getByRole('button', {
      name: `${ja.appearance.canvasBgLabel}（${ja.appearance.canvasBgOptions['checker-dark']}）`,
    });
    expect(trigger).toHaveAttribute('aria-expanded', 'false');

    fireEvent.click(trigger);
    expect(trigger).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByRole('dialog', { name: ja.appearance.canvasBg })).toBeInTheDocument();

    // スウォッチを選ぶと更新してポップオーバーを閉じる
    fireEvent.click(
      screen.getByRole('radio', { name: ja.appearance.canvasBgOptions['light-gray'] }),
    );
    expect(useThemeStore.getState().canvasBg).toBe('light-gray');
    expect(screen.queryByRole('dialog', { name: ja.appearance.canvasBg })).toBeNull();

    // 再び開いて Escape で閉じる
    fireEvent.click(trigger);
    expect(screen.getByRole('dialog', { name: ja.appearance.canvasBg })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('dialog', { name: ja.appearance.canvasBg })).toBeNull();

    // 再び開いて外側 pointerdown で閉じる
    fireEvent.click(trigger);
    expect(screen.getByRole('dialog', { name: ja.appearance.canvasBg })).toBeInTheDocument();
    fireEvent.pointerDown(document.body);
    expect(screen.queryByRole('dialog', { name: ja.appearance.canvasBg })).toBeNull();
  });
});
