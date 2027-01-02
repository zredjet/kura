import {
  commands,
  type Appearance,
  type AppearanceTheme,
  type ThemePreference,
} from './generated/appearance';
import { unwrap } from './result';

export type { Appearance, AppearanceTheme, ThemePreference };

/** OS の表示設定（「透明度を下げる」など）とアプリのテーマ設定を取得する。 */
export function getAppearance(): Promise<Appearance> {
  return unwrap(commands.appearanceGet());
}

/** アプリのテーマ設定を保存し、ネイティブウインドウのテーマと背景色を反映する。 */
export function setAppearanceTheme(theme: ThemePreference): Promise<AppearanceTheme> {
  return unwrap(commands.appearanceSetTheme(theme));
}
