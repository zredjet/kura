import { open, save } from '@tauri-apps/plugin-dialog';

/**
 * 取り込める拡張子（docs/architecture.md §6。kura-engine の形式の表 `FORMATS` と同じ。dialogs.test.ts で照合する）。
 * `.ase` は選べるが、Aseprite でない内容（Adobe の色見本）は取り込みで対象外になる。
 */
export const MEDIA_EXTENSIONS = [
  // 画像
  'png',
  'apng',
  'jpg',
  'jpeg',
  'gif',
  'webp',
  'aseprite',
  'ase',
  'psd',
  'psb',
  'svg',
  'heic',
  'heif',
  'avif',
  'tif',
  'tiff',
  'bmp',
  // 動画
  'mp4',
  'm4v',
  'mov',
  'webm',
  'mkv',
  'avi',
  // 音楽
  'wav',
  'aif',
  'aiff',
  'flac',
  'mp3',
  'm4a',
  'aac',
  'ogg',
  'opus',
  // フォント
  'ttf',
  'otf',
  'ttc',
  'woff',
  'woff2',
  // 3D
  'glb',
];

/** 新しいライブラリの場所を選ぶ（保存のダイアログ）。キャンセルなら null。 */
export function pickNewLibraryLocation(title: string, defaultPath: string): Promise<string | null> {
  return save({ title, defaultPath, canCreateDirectories: true });
}

/** 既存のライブラリ（`*.kuralib` フォルダ）を選ぶ。キャンセルなら null。 */
export function pickExistingLibrary(title: string): Promise<string | null> {
  return open({ title, directory: true, multiple: false });
}

/** 取り込むファイルを選ぶ。キャンセルなら空。 */
export async function pickImportFiles(title: string, filterName: string): Promise<string[]> {
  const picked = await open({
    title,
    multiple: true,
    directory: false,
    filters: [{ name: filterName, extensions: MEDIA_EXTENSIONS }],
  });
  return picked ?? [];
}

/** 外部ツールの実行ファイルを選ぶ。キャンセルなら null。 */
export function pickToolFile(title: string): Promise<string | null> {
  return open({ title, directory: false, multiple: false, defaultPath: '/opt/homebrew/bin' });
}

/** 書き出し先のフォルダを選ぶ（新しいフォルダも作れる）。キャンセルなら null。 */
export function pickExportFolder(title: string): Promise<string | null> {
  return open({ title, directory: true, multiple: false, canCreateDirectories: true });
}

/** レシピのファイルの拡張子（docs/editing.md §4.3）。 */
export const RECIPE_EXTENSION = 'kurarecipe';

/** 読み込む `.kurarecipe` を選ぶ。キャンセルなら null。 */
export async function pickRecipeFile(title: string, filterName: string): Promise<string | null> {
  const picked = await open({
    title,
    multiple: false,
    directory: false,
    filters: [{ name: filterName, extensions: [RECIPE_EXTENSION] }],
  });
  return typeof picked === 'string' ? picked : null;
}

/** `.kurarecipe` を書き出す場所を選ぶ（名前の既定は `defaultName`）。キャンセルなら null。 */
export function pickRecipeSaveLocation(
  title: string,
  defaultName: string,
  filterName: string,
): Promise<string | null> {
  return save({
    title,
    defaultPath: `${defaultName}.${RECIPE_EXTENSION}`,
    canCreateDirectories: true,
    filters: [{ name: filterName, extensions: [RECIPE_EXTENSION] }],
  });
}

/** 登録するプロジェクトのフォルダを選ぶ。キャンセルなら null（M15 段 6）。 */
export function pickProjectFolder(title: string): Promise<string | null> {
  return open({ title, directory: true, multiple: false });
}

/** ローカルの Core ML モデル（`.mlpackage` / `.mlmodelc` を含むフォルダ）を選ぶ。キャンセルなら null（M32b-1）。 */
export function pickModelFolder(title: string): Promise<string | null> {
  return open({ title, directory: true, multiple: false });
}

/** 3D LUT ファイルの拡張子（M33b。`MEDIA_EXTENSIONS` には含めない）。 */
export const CUBE_EXTENSION = 'cube';

/** リファレンス音声ファイルの拡張子（M34a）。 */
export const AUDIO_EXTENSIONS = ['wav', 'aif', 'aiff', 'flac', 'mp3', 'm4a', 'aac', 'ogg', 'opus'];

/** EQ マッチ用のリファレンス音声ファイルを選ぶ。キャンセルなら null（M34a）。 */
export async function pickAudioReferenceFile(
  title: string,
  filterName: string,
): Promise<string | null> {
  const picked = await open({
    title,
    multiple: false,
    directory: false,
    filters: [{ name: filterName, extensions: AUDIO_EXTENSIONS }],
  });
  return typeof picked === 'string' ? picked : null;
}

/** 文書に添付する `.cube` 3D LUT を選ぶ。キャンセルなら null（M33b）。 */
export async function pickCubeLutFile(title: string, filterName: string): Promise<string | null> {
  const picked = await open({
    title,
    multiple: false,
    directory: false,
    filters: [{ name: filterName, extensions: [CUBE_EXTENSION] }],
  });
  return typeof picked === 'string' ? picked : null;
}

/** `.cube` 3D LUT の書き出し先を選ぶ。キャンセルなら null（M33b）。 */
export function pickCubeExportLocation(
  title: string,
  defaultName: string,
  filterName: string,
): Promise<string | null> {
  return save({
    title,
    defaultPath: `${defaultName}.${CUBE_EXTENSION}`,
    canCreateDirectories: true,
    filters: [{ name: filterName, extensions: [CUBE_EXTENSION] }],
  });
}

/** クレジットの一覧の保存先を選ぶ（`defaultPath` はプロジェクトのフォルダの CREDITS.md など）。キャンセルなら null。 */
export function pickCreditsPath(
  title: string,
  defaultPath: string,
  filter: { name: string; ext: string },
): Promise<string | null> {
  return save({
    title,
    defaultPath,
    canCreateDirectories: true,
    filters: [{ name: filter.name, extensions: [filter.ext] }],
  });
}

/** レイヤー付き PSD を書き出す場所を選ぶ（名前の既定は `<defaultName>.psd`。M22 段 6）。キャンセルなら null。 */
export function pickPsdSaveLocation(
  title: string,
  defaultName: string,
  filterName: string,
): Promise<string | null> {
  return save({
    title,
    defaultPath: `${defaultName}.psd`,
    canCreateDirectories: true,
    filters: [{ name: filterName, extensions: ['psd'] }],
  });
}
