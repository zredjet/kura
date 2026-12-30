import { getAppearance, type Appearance } from '../ipc/appearance';
import {
  isThemeSaveInFlight,
  themeMutationEpoch,
  useThemeStore,
  watchSystemTheme,
} from '../stores/themeStore';

/** 表示設定を `<html>` の属性に反映する。tokens.css が属性を見てガラスやテーマを切り替える。 */
export function applyAppearance(
  root: HTMLElement,
  appearance: Appearance,
  options?: { skipTheme?: boolean },
): void {
  if (appearance.reduceTransparency) {
    root.dataset.reduceTransparency = 'true';
  } else {
    delete root.dataset.reduceTransparency;
  }
  if (!options?.skipTheme && appearance.theme) {
    useThemeStore.getState().hydrateFromAppearance(appearance.theme, root);
  }
}

/**
 * OS の表示設定を取得して反映する。Tauri の外（ブラウザでの確認など）では失敗を記録するだけ。
 * 取得中にユーザーが `setTheme` を実行したか保存が進行中の場合は、遅延応答によるテーマ巻き戻しを防ぐため
 * テーマのハイドレートをスキップする（`reduceTransparency` は常に反映）。
 */
export async function syncAppearance(
  root: HTMLElement = document.documentElement,
  fetchAppearance: () => Promise<Appearance> = getAppearance,
): Promise<void> {
  const epochBefore = themeMutationEpoch();
  try {
    const appearance = await fetchAppearance();
    const skipTheme = isThemeSaveInFlight() || themeMutationEpoch() !== epochBefore;
    applyAppearance(root, appearance, { skipTheme });
  } catch (error) {
    console.warn('表示設定を取得できませんでした', error);
  }
}

/**
 * OS の表示設定の変更に追いつく。設定はシステム設定（別のアプリ）で変えるので、
 * ウィンドウが前面に戻ったとき・見えるようになったときに読み直し、さらに
 * `prefers-color-scheme` の変化もリアルタイムで監視する。戻り値でやめる。
 */
export function watchAppearance(
  root: HTMLElement = document.documentElement,
  fetchAppearance: () => Promise<Appearance> = getAppearance,
): () => void {
  const sync = () => void syncAppearance(root, fetchAppearance);
  const onVisible = () => {
    if (document.visibilityState === 'visible') {
      sync();
    }
  };
  const stopSystemTheme = watchSystemTheme(root);
  window.addEventListener('focus', sync);
  document.addEventListener('visibilitychange', onVisible);
  return () => {
    stopSystemTheme();
    window.removeEventListener('focus', sync);
    document.removeEventListener('visibilitychange', onVisible);
  };
}
