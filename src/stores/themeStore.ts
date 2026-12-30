import { isTauri } from '@tauri-apps/api/core';
import { create } from 'zustand';

import { setAppearanceTheme, type ThemePreference } from '../ipc/appearance';

export type { ThemePreference };

/** 実際に適用された解決済みテーマ。 */
export type ResolvedTheme = 'dark' | 'light';

/** 7 種のキャンバス背景スウォッチ（M28-2）。 */
export const CANVAS_BG_OPTIONS = [
  'checker-dark',
  'checker-light',
  'dark',
  'gray',
  'light-gray',
  'black',
  'white',
] as const;

export type CanvasBg = (typeof CANVAS_BG_OPTIONS)[number];

export const DEFAULT_CANVAS_BG: CanvasBg = 'checker-dark';
export const CANVAS_BG_STORAGE_KEY = 'kura.canvasBg';

const CANVAS_BG_SET = new Set<string>(CANVAS_BG_OPTIONS);

/** 値が 7 種の有効なキャンバス背景キーか判定する。 */
export function isCanvasBg(value: unknown): value is CanvasBg {
  return typeof value === 'string' && CANVAS_BG_SET.has(value);
}

/** 値が有効なテーマ設定か判定する。 */
export function isThemePreference(value: unknown): value is ThemePreference {
  return value === 'system' || value === 'dark' || value === 'light';
}

/** OS のカラースキームがダークかどうかを判定する。 */
export function readSystemDark(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return true;
  }
  return window.matchMedia('(prefers-color-scheme: dark)').matches;
}

/** 設定値と OS 状態から実際のテーマを解決する。 */
export function resolveTheme(preference: ThemePreference, systemDark: boolean): ResolvedTheme {
  if (preference === 'light') return 'light';
  if (preference === 'dark') return 'dark';
  return systemDark ? 'dark' : 'light';
}

/** `localStorage` からキャンバス背景キーを読み込む（不正値・未設定は既定値）。 */
export function loadCanvasBg(): CanvasBg {
  try {
    const raw =
      typeof localStorage !== 'undefined' ? localStorage.getItem(CANVAS_BG_STORAGE_KEY) : null;
    return isCanvasBg(raw) ? raw : DEFAULT_CANVAS_BG;
  } catch {
    return DEFAULT_CANVAS_BG;
  }
}

function saveCanvasBg(bg: CanvasBg): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(CANVAS_BG_STORAGE_KEY, bg);
    }
  } catch {
    // ストレージ書き込み失敗時も表示は継続する
  }
}

function applyThemeToRoot(root: HTMLElement | null, resolved: ResolvedTheme): void {
  if (root) {
    root.dataset.theme = resolved;
  }
}

function applyCanvasBgToRoot(root: HTMLElement | null, bg: CanvasBg): void {
  if (root) {
    root.dataset.canvasBg = bg;
  }
}

function defaultRoot(): HTMLElement | null {
  return typeof document !== 'undefined' ? document.documentElement : null;
}

/** 初期化スクリプトが先に入れた `data-theme` があればそれに合わせて初期状態を揃える。 */
function initialResolved(): ResolvedTheme {
  const attr = defaultRoot()?.dataset.theme;
  if (attr === 'light' || attr === 'dark') return attr;
  return 'dark';
}

function initialPreference(): ThemePreference {
  const attr = defaultRoot()?.dataset.theme;
  if (attr === 'light') return 'light';
  return 'dark';
}

export interface ThemeState {
  preference: ThemePreference;
  resolved: ResolvedTheme;
  canvasBg: CanvasBg;
  /** `resolved` または `canvasBg` が変わるたびに単調増加する（Canvas2D 再描画の購読キー）。 */
  themeRevision: number;
  /** Rust (`appearance_get`) から取得した設定を反映する。 */
  hydrateFromAppearance: (preference: ThemePreference, root?: HTMLElement | null) => void;
  /** テーマを変更し、即時 DOM 反映と Rust 永続化・ネイティブ窓同期を行う。 */
  setTheme: (
    preference: ThemePreference,
    options?: {
      root?: HTMLElement | null;
      persist?: (pref: ThemePreference) => Promise<unknown>;
    },
  ) => Promise<void>;
  /** 7 種キャンバス背景を変更して `localStorage` と `data-canvas-bg` を更新する。 */
  setCanvasBg: (bg: CanvasBg, root?: HTMLElement | null) => void;
  /** OS のダーク／ライト切替イベントを反映する（`preference === 'system'` 時のみ適用）。 */
  syncSystemTheme: (systemDark: boolean, root?: HTMLElement | null) => void;
}

/** テーマ保存 IPC の古い応答による巻き戻しを防ぐ連番。 */
let setThemeSeq = 0;

export const useThemeStore = create<ThemeState>((set, get) => ({
  preference: initialPreference(),
  resolved: initialResolved(),
  canvasBg: loadCanvasBg(),
  themeRevision: 0,
  hydrateFromAppearance: (preference, root = defaultRoot()) => {
    const validPref: ThemePreference = isThemePreference(preference) ? preference : 'dark';
    const nextResolved = resolveTheme(validPref, readSystemDark());
    applyThemeToRoot(root, nextResolved);
    applyCanvasBgToRoot(root, get().canvasBg);
    set((s) => ({
      preference: validPref,
      resolved: nextResolved,
      themeRevision: s.resolved !== nextResolved ? s.themeRevision + 1 : s.themeRevision,
    }));
  },
  setTheme: async (preference, options) => {
    const validPref: ThemePreference = isThemePreference(preference) ? preference : 'dark';
    const root = options?.root !== undefined ? options.root : defaultRoot();
    const nextResolved = resolveTheme(validPref, readSystemDark());
    const seq = ++setThemeSeq;
    applyThemeToRoot(root, nextResolved);
    set((s) => ({
      preference: validPref,
      resolved: nextResolved,
      themeRevision: s.resolved !== nextResolved ? s.themeRevision + 1 : s.themeRevision,
    }));
    const persist = options?.persist ?? (isTauri() ? setAppearanceTheme : undefined);
    if (!persist) {
      return;
    }
    try {
      await persist(validPref);
    } catch (error) {
      if (seq === setThemeSeq) {
        console.warn('テーマ設定を保存できませんでした', error);
      }
    }
  },
  setCanvasBg: (bg, root = defaultRoot()) => {
    if (!isCanvasBg(bg)) return;
    saveCanvasBg(bg);
    applyCanvasBgToRoot(root, bg);
    set((s) => ({
      canvasBg: bg,
      themeRevision: s.canvasBg !== bg ? s.themeRevision + 1 : s.themeRevision,
    }));
  },
  syncSystemTheme: (systemDark, root = defaultRoot()) => {
    const state = get();
    if (state.preference !== 'system') return;
    const nextResolved = resolveTheme('system', systemDark);
    applyThemeToRoot(root, nextResolved);
    if (state.resolved !== nextResolved) {
      set((s) => ({
        resolved: nextResolved,
        themeRevision: s.themeRevision + 1,
      }));
    }
  },
}));

/**
 * OS のカラースキーム変化（`prefers-color-scheme: dark`）を監視し、
 * `preference === 'system'` のとき `data-theme` と `themeRevision` を即座に追従させる。
 */
export function watchSystemTheme(root: HTMLElement | null = defaultRoot()): () => void {
  const st = useThemeStore.getState();
  applyThemeToRoot(root, st.resolved);
  applyCanvasBgToRoot(root, st.canvasBg);
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return () => undefined;
  }
  const mq = window.matchMedia('(prefers-color-scheme: dark)');
  const onChange = (event: MediaQueryListEvent) => {
    useThemeStore.getState().syncSystemTheme(event.matches, root);
  };
  if (typeof mq.addEventListener === 'function') {
    mq.addEventListener('change', onChange);
    return () => mq.removeEventListener('change', onChange);
  }
  mq.addListener(onChange);
  return () => mq.removeListener(onChange);
}
