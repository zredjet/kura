import {
  commands,
  type ImportedFontDto,
  type LibraryFontDto,
  type SystemFontDto,
} from './generated/fonts';
import { unwrap } from './result';

export type { ImportedFontDto, LibraryFontDto, SystemFontDto };

/** CoreText で利用可能な OS システムフォント一覧を決定的な順で返す（M25 段 4）。 */
export function listSystemFonts(): Promise<SystemFontDto[]> {
  return unwrap(commands.fontsListSystem());
}

/** OS フォント 1 ファイルを検証・重複排除してライブラリへ同期取り込みする（M25 段 4）。 */
export function importSystemFont(path: string): Promise<ImportedFontDto> {
  return unwrap(commands.fontsImportSystem(path));
}

/** 開いているライブラリ内のフォントアイテム一覧と文字レイヤー対応可否を返す（M25 段 4）。 */
export function listLibraryFonts(): Promise<LibraryFontDto[]> {
  return unwrap(commands.fontsListLibrary());
}
