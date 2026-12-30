// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { syncAppearance } from '../app/appearance';
import { ja } from '../i18n/ja';
import { useNoticeStore } from './noticeStore';
import {
  CANVAS_BG_OPTIONS,
  CANVAS_BG_STORAGE_KEY,
  DEFAULT_CANVAS_BG,
  isCanvasBg,
  isThemePreference,
  loadCanvasBg,
  readInitialThemePreference,
  resetThemeTrackingForTest,
  resolveTheme,
  useThemeStore,
  watchSystemTheme,
} from './themeStore';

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
  localStorage.clear();
  delete document.documentElement.dataset.theme;
  delete document.documentElement.dataset.themePref;
  delete document.documentElement.dataset.canvasBg;
  useNoticeStore.setState({ message: null, action: null });
  resetThemeTrackingForTest('dark');
  useThemeStore.setState({
    preference: 'dark',
    resolved: 'dark',
    canvasBg: DEFAULT_CANVAS_BG,
    themeRevision: 0,
  });
});

describe('themeStore ヘルパー', () => {
  it('resolveTheme / isThemePreference / isCanvasBg が正しく判定する', () => {
    expect(resolveTheme('dark', false)).toBe('dark');
    expect(resolveTheme('light', true)).toBe('light');
    expect(resolveTheme('system', true)).toBe('dark');
    expect(resolveTheme('system', false)).toBe('light');

    expect(isThemePreference('system')).toBe(true);
    expect(isThemePreference('dark')).toBe(true);
    expect(isThemePreference('light')).toBe(true);
    expect(isThemePreference('sepia')).toBe(false);

    for (const bg of CANVAS_BG_OPTIONS) {
      expect(isCanvasBg(bg)).toBe(true);
    }
    expect(CANVAS_BG_OPTIONS).toHaveLength(7);
    expect(isCanvasBg('neon-pink')).toBe(false);
    expect(isCanvasBg('constructor')).toBe(false);
    expect(isCanvasBg('__proto__')).toBe(false);
    expect(isCanvasBg(null)).toBe(false);
  });

  it('readInitialThemePreference は data-theme-pref="system" を優先し、ライト OS でも明示 light と誤認しない', () => {
    const root = document.createElement('html');
    root.dataset.themePref = 'system';
    root.dataset.theme = 'light';
    expect(readInitialThemePreference(root)).toBe('system');

    delete root.dataset.themePref;
    expect(readInitialThemePreference(root)).toBe('light');
  });

  it('loadCanvasBg は localStorage の有効値を読み込み、不正値・未設定なら既定値へ戻す', () => {
    expect(loadCanvasBg()).toBe(DEFAULT_CANVAS_BG);
    localStorage.setItem(CANVAS_BG_STORAGE_KEY, 'light-gray');
    expect(loadCanvasBg()).toBe('light-gray');
    localStorage.setItem(CANVAS_BG_STORAGE_KEY, 'constructor');
    expect(loadCanvasBg()).toBe(DEFAULT_CANVAS_BG);
    localStorage.setItem(CANVAS_BG_STORAGE_KEY, 'invalid-key');
    expect(loadCanvasBg()).toBe(DEFAULT_CANVAS_BG);
  });
});

describe('useThemeStore.setTheme とシステムテーマ監視・競合防御', () => {
  it('dark / light / system を切り替えると data-theme・data-theme-pref・themeRevision・永続化が整合する', async () => {
    const mm = mockMatchMedia(false);
    try {
      const root = document.createElement('html');
      const persist = vi.fn(async () => ({ theme: 'light' }));

      await useThemeStore.getState().setTheme('light', { root, persist });
      expect(useThemeStore.getState()).toMatchObject({
        preference: 'light',
        resolved: 'light',
        themeRevision: 1,
      });
      expect(root.dataset.theme).toBe('light');
      expect(root.dataset.themePref).toBe('light');
      expect(persist).toHaveBeenCalledWith('light');

      // 同じ解決値（system + OS ライト = light）なら themeRevision は二重に増えない
      await useThemeStore.getState().setTheme('system', { root, persist });
      expect(useThemeStore.getState()).toMatchObject({
        preference: 'system',
        resolved: 'light',
        themeRevision: 1,
      });
      expect(root.dataset.themePref).toBe('system');
      expect(persist).toHaveBeenLastCalledWith('system');

      // dark へ戻すと resolved が変わるので themeRevision が単調増加する
      await useThemeStore.getState().setTheme('dark', { root, persist });
      expect(useThemeStore.getState()).toMatchObject({
        preference: 'dark',
        resolved: 'dark',
        themeRevision: 2,
      });
      expect(root.dataset.theme).toBe('dark');
    } finally {
      mm.restore();
    }
  });

  it('永続化に失敗したら直前の確定状態へロールバックし themeRevision 更新と notify 通知を行う', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const root = document.createElement('html');
    root.dataset.theme = 'dark';
    root.dataset.themePref = 'dark';

    await expect(
      useThemeStore.getState().setTheme('light', {
        root,
        persist: () => Promise.reject(new Error('disk error')),
      }),
    ).resolves.toBeUndefined();

    expect(useThemeStore.getState()).toMatchObject({
      preference: 'dark',
      resolved: 'dark',
      themeRevision: 2, // dark→light (+1) → rollback dark (+1)
    });
    expect(root.dataset.theme).toBe('dark');
    expect(root.dataset.themePref).toBe('dark');
    expect(useNoticeStore.getState().message).toBe(ja.common.failed('disk error'));
    expect(warn).toHaveBeenCalledOnce();
    warn.mockRestore();
  });

  it('連続 setTheme は直列化され、1 件目成功→2 件目失敗時は 1 件目の確定値（最新 committedPreference）へロールバックする', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const mm = mockMatchMedia(true);
    try {
      const root = document.createElement('html');
      const order: string[] = [];
      let releaseFirst!: () => void;

      const p1 = useThemeStore.getState().setTheme('light', {
        root,
        persist: (pref) => {
          order.push(`start:${pref}`);
          return new Promise<void>((resolve) => {
            releaseFirst = () => {
              order.push(`done:${pref}`);
              resolve();
            };
          });
        },
      });
      const p2 = useThemeStore.getState().setTheme('system', {
        root,
        persist: async (pref) => {
          order.push(`start:${pref}`);
          throw new Error('second failed');
        },
      });

      // 1 件目が終わるまで 2 件目の persist は開始しない（直列化）
      await Promise.resolve();
      expect(order).toEqual(['start:light']);

      releaseFirst();
      await Promise.all([p1, p2]);

      expect(order).toEqual(['start:light', 'done:light', 'start:system']);
      // 2 件目失敗時は最初の dark ではなく 1 件目の確定値 light へ戻る
      expect(useThemeStore.getState()).toMatchObject({
        preference: 'light',
        resolved: 'light',
      });
      expect(root.dataset.theme).toBe('light');
      expect(root.dataset.themePref).toBe('light');
      expect(useNoticeStore.getState().message).toBe(ja.common.failed('second failed'));
    } finally {
      mm.restore();
      warn.mockRestore();
    }
  });

  it('遅延した syncAppearance() 応答は、取得中に行われた新しい setTheme() や保存中状態を上書きしない', async () => {
    const root = document.createElement('html');
    let resolveFetch!: (v: {
      reduceTransparency: boolean;
      theme: 'dark' | 'light' | 'system';
    }) => void;
    const delayedSync = syncAppearance(
      root,
      () =>
        new Promise((resolve) => {
          resolveFetch = resolve;
        }),
    );

    // appearance_get 待ちの間にユーザーがライトへ切り替える
    let resolveSave!: () => void;
    const savePromise = useThemeStore.getState().setTheme('light', {
      root,
      persist: () =>
        new Promise<void>((resolve) => {
          resolveSave = resolve;
        }),
    });
    expect(root.dataset.theme).toBe('light');

    // 古い appearance_get（dark）が後から到着してもテーマは巻き戻らず、reduceTransparency のみ適用される
    resolveFetch({ reduceTransparency: true, theme: 'dark' });
    await delayedSync;
    expect(root.dataset.reduceTransparency).toBe('true');
    expect(useThemeStore.getState().preference).toBe('light');
    expect(root.dataset.theme).toBe('light');

    // 保存進行中に別発の syncAppearance が返っても上書きしない
    await syncAppearance(root, () => Promise.resolve({ reduceTransparency: false, theme: 'dark' }));
    expect(root.hasAttribute('data-reduce-transparency')).toBe(false);
    expect(useThemeStore.getState().preference).toBe('light');
    expect(root.dataset.theme).toBe('light');

    resolveSave();
    await savePromise;
  });

  it('watchSystemTheme は preference=system のときだけ matchMedia 変化に追従して themeRevision を進める', async () => {
    const mm = mockMatchMedia(true);
    try {
      const root = document.createElement('html');
      const stop = watchSystemTheme(root);
      expect(mm.listenerCount()).toBe(1);

      // dark 固定のときは OS 変化を無視
      mm.emit(false);
      expect(useThemeStore.getState()).toMatchObject({
        preference: 'dark',
        resolved: 'dark',
        themeRevision: 0,
      });
      expect(root.dataset.theme).toBe('dark');

      // system へ切り替え（この時点で OS=light なので resolved=light、rev=1）
      await useThemeStore.getState().setTheme('system', { root, persist: vi.fn(async () => {}) });
      expect(useThemeStore.getState()).toMatchObject({
        preference: 'system',
        resolved: 'light',
        themeRevision: 1,
      });
      expect(root.dataset.theme).toBe('light');

      // OS がダークへ切り替わると即時追従して rev=2
      mm.emit(true);
      expect(useThemeStore.getState()).toMatchObject({
        preference: 'system',
        resolved: 'dark',
        themeRevision: 2,
      });
      expect(root.dataset.theme).toBe('dark');

      // 再び OS がライトへ切り替わると rev=3
      mm.emit(false);
      expect(useThemeStore.getState()).toMatchObject({
        preference: 'system',
        resolved: 'light',
        themeRevision: 3,
      });
      expect(root.dataset.theme).toBe('light');

      // 解除後は追従しない
      stop();
      expect(mm.listenerCount()).toBe(0);
      mm.emit(true);
      expect(useThemeStore.getState().resolved).toBe('light');
    } finally {
      mm.restore();
    }
  });
});

describe('useThemeStore.setCanvasBg（7 種スウォッチ）', () => {
  it('7 種すべてで data-canvas-bg・localStorage・themeRevision を更新し、不正値は無視する', () => {
    const root = document.createElement('html');
    let expectedRev = 0;

    for (const bg of CANVAS_BG_OPTIONS) {
      const changed = useThemeStore.getState().canvasBg !== bg;
      useThemeStore.getState().setCanvasBg(bg, root);
      if (changed) expectedRev += 1;
      expect(useThemeStore.getState().canvasBg).toBe(bg);
      expect(useThemeStore.getState().themeRevision).toBe(expectedRev);
      expect(root.dataset.canvasBg).toBe(bg);
      expect(localStorage.getItem(CANVAS_BG_STORAGE_KEY)).toBe(bg);
    }

    // 不正キーは無視して直前の値を保つ
    useThemeStore.getState().setCanvasBg('unknown' as never, root);
    expect(useThemeStore.getState().canvasBg).toBe('white');
    expect(useThemeStore.getState().themeRevision).toBe(expectedRev);
  });
});
