/**
 * フォント一覧キャッシュ（ライブラリ内フォント + 遅延取得の macOS システムフォント + 取り込み済みパス対応表。M25 段 5）。
 *
 * - `library`：開いているライブラリのフォント一覧（`fonts_list_library`）。オンデマンド取り込み後は即再取得して更新する。
 * - `system`：「この Mac」タブを開いたときにのみ遅延取得（`fonts_list_system`）し、メモリキャッシュする。
 * - `importMacFont`：選択された 1 ファイルのみを `fonts_import_system(path)` で同期取り込み（重複排除）し、
 *   ライブラリ一覧を再同期して `(imported, libraryFont)` を返す。
 */

import { create } from 'zustand';

import { editor } from '../../../i18n/ja/editor';
import {
  type ImportedFontDto,
  importSystemFont,
  type LibraryFontDto,
  listLibraryFonts,
  listSystemFonts,
  type SystemFontDto,
} from '../../../ipc/fonts';
import { onLibraryReset } from '../../../stores/libraryReset';

export function fontErrorMessage(err: unknown): string {
  if (err instanceof Error && err.message) return err.message;
  if (
    err &&
    typeof err === 'object' &&
    'message' in err &&
    typeof (err as { message?: unknown }).message === 'string' &&
    (err as { message: string }).message
  ) {
    return (err as { message: string }).message;
  }
  return typeof err === 'string' && err ? err : editor.text.fontUnknownError;
}

interface FontCatalogState {
  libraryFonts: LibraryFontDto[];
  libraryLoaded: boolean;
  libraryLoading: boolean;
  libraryError: string | null;

  systemFonts: SystemFontDto[];
  systemLoaded: boolean;
  systemLoading: boolean;
  systemError: string | null;

  /** セッション中に `importSystemFont(path)` で取り込んだ `path -> itemId` 記録。 */
  importedPathToItemId: Record<string, number>;
  importingPath: string | null;
}

const INITIAL_STATE: FontCatalogState = {
  libraryFonts: [],
  libraryLoaded: false,
  libraryLoading: false,
  libraryError: null,
  systemFonts: [],
  systemLoaded: false,
  systemLoading: false,
  systemError: null,
  importedPathToItemId: {},
  importingPath: null,
};

export const useFontCatalogStore = create<FontCatalogState>(() => ({ ...INITIAL_STATE }));

let libraryInFlight: Promise<LibraryFontDto[]> | null = null;
let systemInFlight: Promise<SystemFontDto[]> | null = null;
let catalogEpoch = 0;

/** テスト・ライブラリ切替時にメモリキャッシュを初期化する。 */
export function resetFontCatalog(): void {
  catalogEpoch++;
  libraryInFlight = null;
  systemInFlight = null;
  useFontCatalogStore.setState({ ...INITIAL_STATE });
}

onLibraryReset(resetFontCatalog);

/** ライブラリ内フォント一覧を取得する（`force` 偽かつ取得済みならキャッシュを即返す）。 */
export function ensureLibraryFonts(force = false): Promise<LibraryFontDto[]> {
  const st = useFontCatalogStore.getState();
  if (!force && st.libraryLoaded) return Promise.resolve(st.libraryFonts);
  if (!force && libraryInFlight) return libraryInFlight;
  const epoch = catalogEpoch;
  useFontCatalogStore.setState({ libraryLoading: true, libraryError: null });
  const req = listLibraryFonts()
    .then((fonts) => {
      if (epoch === catalogEpoch) {
        useFontCatalogStore.setState({
          libraryFonts: fonts,
          libraryLoaded: true,
          libraryLoading: false,
          libraryError: null,
        });
      }
      return fonts;
    })
    .catch((err: unknown) => {
      if (epoch === catalogEpoch) {
        useFontCatalogStore.setState({
          libraryLoading: false,
          libraryError: fontErrorMessage(err),
        });
      }
      return useFontCatalogStore.getState().libraryFonts;
    })
    .finally(() => {
      if (libraryInFlight === req) libraryInFlight = null;
    });
  libraryInFlight = req;
  return req;
}

/** OS システムフォント一覧を遅延取得する（「この Mac」タブを開いたときにのみ呼ぶ）。 */
export function ensureSystemFonts(force = false): Promise<SystemFontDto[]> {
  const st = useFontCatalogStore.getState();
  if (!force && st.systemLoaded) return Promise.resolve(st.systemFonts);
  if (!force && systemInFlight) return systemInFlight;
  const epoch = catalogEpoch;
  useFontCatalogStore.setState({ systemLoading: true, systemError: null });
  const req = listSystemFonts()
    .then((fonts) => {
      if (epoch === catalogEpoch) {
        useFontCatalogStore.setState({
          systemFonts: fonts,
          systemLoaded: true,
          systemLoading: false,
          systemError: null,
        });
      }
      return fonts;
    })
    .catch((err: unknown) => {
      if (epoch === catalogEpoch) {
        useFontCatalogStore.setState({
          systemLoading: false,
          systemError: fontErrorMessage(err),
        });
      }
      return useFontCatalogStore.getState().systemFonts;
    })
    .finally(() => {
      if (systemInFlight === req) systemInFlight = null;
    });
  systemInFlight = req;
  return req;
}

/**
 * OS フォント 1 ファイルをオンデマンド同期取り込みし、ライブラリ一覧を最新化して返す。
 * 失敗時は呼び出し元で通知できるよう例外をそのまま伝播させる。
 */
export async function importMacFont(
  entry: SystemFontDto,
): Promise<{ imported: ImportedFontDto; libraryFont: LibraryFontDto | null } | null> {
  const epoch = catalogEpoch;
  useFontCatalogStore.setState({ importingPath: entry.path });
  try {
    const imported = await importSystemFont(entry.path);
    if (epoch !== catalogEpoch) return null;
    useFontCatalogStore.setState((prev) => ({
      importedPathToItemId: { ...prev.importedPathToItemId, [entry.path]: imported.itemId },
    }));
    const libFonts = await ensureLibraryFonts(true);
    if (epoch !== catalogEpoch) return null;
    const libraryFont =
      libFonts.find((f) => f.itemId === imported.itemId || f.hash === imported.hash) ?? null;
    return { imported, libraryFont };
  } finally {
    if (epoch === catalogEpoch && useFontCatalogStore.getState().importingPath === entry.path) {
      useFontCatalogStore.setState({ importingPath: null });
    }
  }
}

/** `LibraryFontDto` を `itemId` で引く。 */
export function findLibraryFontById(
  fonts: readonly LibraryFontDto[],
  itemId: number | null | undefined,
): LibraryFontDto | null {
  if (itemId == null) return null;
  return fonts.find((f) => f.itemId === itemId) ?? null;
}

/** `LibraryFontDto` を BLAKE3 ハッシュで引く。 */
export function findLibraryFontByHash(
  fonts: readonly LibraryFontDto[],
  hash: string | null | undefined,
): LibraryFontDto | null {
  if (!hash) return null;
  return fonts.find((f) => f.hash === hash) ?? null;
}
