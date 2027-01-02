import { beforeEach, describe, expect, it, vi } from 'vitest';

import indexHtml from '../../index.html?raw';
import { useThemeStore } from '../stores/themeStore';
import { applyAppearance, syncAppearance, watchAppearance } from './appearance';

function mockMatchMedia(initialDark: boolean) {
  let matches = initialDark;
  const listeners = new Set<(event: MediaQueryListEvent) => void>();
  const mq = {
    get matches() {
      return matches;
    },
    media: '(prefers-color-scheme: dark)',
    onchange: null,
    addEventListener: vi.fn((type: string, cb: (event: MediaQueryListEvent) => void) => {
      if (type === 'change') listeners.add(cb);
    }),
    removeEventListener: vi.fn((type: string, cb: (event: MediaQueryListEvent) => void) => {
      if (type === 'change') listeners.delete(cb);
    }),
    addListener: vi.fn(),
    removeListener: vi.fn(),
    dispatchEvent: vi.fn(),
  } as unknown as MediaQueryList;
  const original = Object.getOwnPropertyDescriptor(window, 'matchMedia');
  Object.defineProperty(window, 'matchMedia', {
    value: vi.fn(() => mq),
    configurable: true,
    writable: true,
  });
  return {
    mq,
    listenerCount: () => listeners.size,
    emit(nextDark: boolean) {
      matches = nextDark;
      const ev = { matches: nextDark, media: mq.media } as MediaQueryListEvent;
      for (const cb of [...listeners]) cb(ev);
    },
    restore: () => {
      if (original) {
        Object.defineProperty(window, 'matchMedia', original);
      } else {
        delete (window as unknown as Record<string, unknown>).matchMedia;
      }
    },
  };
}

beforeEach(() => {
  useThemeStore.setState({
    preference: 'dark',
    resolved: 'dark',
    canvasBg: 'checker-dark',
    themeRevision: 0,
  });
});

describe('applyAppearance', () => {
  it('「透明度を下げる」とテーマ設定をルート要素の data 属性へ反映する', () => {
    const mm = mockMatchMedia(false);
    try {
      const root = document.createElement('html');

      applyAppearance(root, { reduceTransparency: true, theme: 'light' });
      expect(root.getAttribute('data-reduce-transparency')).toBe('true');
      expect(root.dataset.theme).toBe('light');
      expect(root.dataset.canvasBg).toBe('checker-dark');

      applyAppearance(root, { reduceTransparency: false, theme: 'dark' });
      expect(root.hasAttribute('data-reduce-transparency')).toBe(false);
      expect(root.dataset.theme).toBe('dark');

      applyAppearance(root, { reduceTransparency: false, theme: 'system' });
      expect(root.dataset.theme).toBe('light');
    } finally {
      mm.restore();
    }
  });
});

describe('syncAppearance', () => {
  it('取得した設定を反映する', async () => {
    const root = document.createElement('html');
    await syncAppearance(root, () => Promise.resolve({ reduceTransparency: true, theme: 'light' }));
    expect(root.getAttribute('data-reduce-transparency')).toBe('true');
    expect(root.dataset.theme).toBe('light');
  });

  it('取得に失敗しても例外を投げず、属性を変えない', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const root = document.createElement('html');

    await expect(
      syncAppearance(root, () => Promise.reject(new Error('Tauri の外'))),
    ).resolves.toBeUndefined();
    expect(root.hasAttribute('data-reduce-transparency')).toBe(false);
    expect(warn).toHaveBeenCalledOnce();

    warn.mockRestore();
  });
});

describe('watchAppearance', () => {
  it('ウインドウが前面に戻ったら読み直し、システムテーマ変化にも追従し、やめたら解除する', async () => {
    const mm = mockMatchMedia(true);
    try {
      const root = document.createElement('html');
      let reduce = false;
      const fetch = vi.fn(() =>
        Promise.resolve({ reduceTransparency: reduce, theme: 'system' as const }),
      );
      const stop = watchAppearance(root, fetch);
      expect(mm.listenerCount()).toBe(1);

      reduce = true;
      window.dispatchEvent(new Event('focus'));
      await vi.waitFor(() => expect(root.getAttribute('data-reduce-transparency')).toBe('true'));
      expect(root.dataset.theme).toBe('dark');

      mm.emit(false);
      expect(root.dataset.theme).toBe('light');

      stop();
      expect(mm.listenerCount()).toBe(0);
      reduce = false;
      window.dispatchEvent(new Event('focus'));
      await Promise.resolve();
      expect(fetch).toHaveBeenCalledOnce();
    } finally {
      mm.restore();
    }
  });
});

describe('CSP（インラインスクリプト禁止）', () => {
  it('index.html に src なしのインライン <script> を含めない（初期テーマは Rust の initialization_script で適用）', () => {
    const scripts = Array.from(indexHtml.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi));
    expect(scripts.length).toBeGreaterThan(0);
    for (const [, attrs, body] of scripts) {
      expect(attrs).toMatch(/\bsrc=/i);
      expect((body ?? '').trim()).toBe('');
    }
  });
});
