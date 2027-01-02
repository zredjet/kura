/**
 * エディタセッションのライフサイクル・保存・書き出し・LUT・バージョン・下書き IPC ラッパー。
 */

import { commands } from '../generated/edit';
import { unwrap } from '../result';
import type {
  EditFormatChoice,
  EditFormatsDto,
  EditLutExportCheckDto,
  EditLutExportedDto,
  EditOpenedDto,
  EditPendingSaveDto,
  EditPsdExportedDto,
  EditSaveModeDto,
  EditSaveStartedDto,
  EditStepDto,
  EditStepResultDto,
  EditVersionDto,
  EditViewportDto,
} from './types';

/**
 * エディタを開く（前のエディタは閉じる）。`fromDraft` が真で下書きがあれば下書きの文書で開く。
 * `flattenLayers` が真なら PSD / 1 コマ Aseprite をレイヤー展開せず合成済み 1 枚画像として開く（M22 段 3）。
 */
export function openEdit(
  itemId: number,
  viewport: EditViewportDto,
  fromDraft: boolean | null = null,
  flattenLayers: boolean | null = null,
): Promise<EditOpenedDto> {
  return unwrap(commands.editOpen(itemId, viewport, fromDraft, flattenLayers));
}

/**
 * レシピ `recipe` の見本のモードでアイテムを開く（M14 段 7）：見本の元にレシピを末尾に連結して開き、下書きは置かず、アイテムには
 * 保存しない（内容は `replaceRecipe` でレシピへ）。
 */
export function openEditRecipe(
  itemId: number,
  viewport: EditViewportDto,
  recipe: number,
): Promise<EditOpenedDto> {
  return unwrap(commands.editOpenRecipe(itemId, viewport, recipe));
}

/** 編集操作をまとめて適用して表示する（描くのは最後に 1 回）。 */
export function stepEdit(
  session: string,
  steps: EditStepDto[],
  viewport: EditViewportDto,
): Promise<EditStepResultDto> {
  return unwrap(commands.editStep(session, steps, viewport));
}

/** 表示だけ（パン・ズーム・フレームの切り替え。保存のジョブのあとの状態の取り直し）。 */
export function viewEdit(session: string, viewport: EditViewportDto): Promise<EditStepResultDto> {
  return unwrap(commands.editView(session, viewport));
}

/** エディタを閉じる（キャッシュ・予算の予約枠を外す）。今のセッションでなければ Rust は何もしない。 */
export function closeEdit(session: string): Promise<null> {
  return unwrap(commands.editClose(session));
}

/**
 * 開く途中のエディタを止める（`openEdit` が返る前に閉じたとき。セッションはまだ分からないのでアイテムで指す）。止められた
 * `openEdit` は `Conflict` で返る。開き終えたエディタ・別のアイテムには何もしない。
 */
export function cancelOpenEdit(itemId: number): Promise<null> {
  return unwrap(commands.editCancelOpen(itemId));
}

/** 保存のジョブを投入する（保存が待っている間は Busy）。 */
export function saveEdit(
  session: string,
  mode: EditSaveModeDto,
  format: EditFormatChoice = null,
): Promise<EditSaveStartedDto> {
  return unwrap(commands.editSave(session, mode, format));
}

/**
 * 開いているエディタの確定頭（未保存編集含む）をレイヤー付き PSD として `path` へ書き出す（M22 段 4）。
 * セッションの rev・dirty・履歴・下書きは変更しない。ライブラリ内部へのパスは Invalid で拒否される。
 */
export function exportEditPsd(session: string, path: string): Promise<EditPsdExportedDto> {
  return unwrap(commands.editExportPsd(session, path));
}

/** 実行中のエディタ PSD 書き出しを中止する（実行中でなければ false）。 */
export function cancelExportEditPsd(session: string): Promise<boolean> {
  return unwrap(commands.editCancelExportPsd(session));
}

/** `.cube` 3D LUT を文書添付の一時固定資源として読み込み、`adjust.lut_3d` を 1 Undo 単位で追加する（M33b）。 */
export function attachEditLut3d(
  session: string,
  path: string,
  colorSpace: string | null,
  viewport: EditViewportDto,
): Promise<EditStepResultDto> {
  return unwrap(commands.editAttachLut3d(session, path, colorSpace, viewport));
}

/** 現在の確定頭を `.cube` 3D LUT として書き出せるか検査する（M33b）。 */
export function checkEditLutExportable(session: string): Promise<EditLutExportCheckDto> {
  return unwrap(commands.editCheckLutExportable(session));
}

/** 現在の確定頭を `.cube` 3D LUT ファイルへ書き出す（M33b）。 */
export function exportEditLutCube(
  session: string,
  path: string,
  size: number,
  title: string | null,
): Promise<EditLutExportedDto> {
  return unwrap(commands.editExportLutCube(session, path, size, title));
}

/**
 * 書ける形式の一覧（M13）：確定したヘッドの出力の形を、保存のジョブと同じ今のコーデックセットで書けるか（形式の表の順で、
 * アイテムの種類の行すべて）と、今の出力の形式に書けないときの代わり（`fallback`）。保存が `FormatUnavailable` で
 * 拒否されたときの形式を選ぶシートに使う。
 */
export function listEditFormats(session: string): Promise<EditFormatsDto> {
  return unwrap(commands.editFormats(session));
}

/** アイテムのバージョンの一覧（まだ保存していなければ空）。 */
export function listEditVersions(itemId: number): Promise<EditVersionDto[]> {
  return unwrap(commands.editVersions(itemId));
}

/**
 * 終わっていない保存のジョブ（古い順。エディタを閉じたあとのカプセル・開き直したエディタの保存のボタン・アプリを開き直した
 * あとの再開が読む）。
 */
export function listPendingSaves(): Promise<EditPendingSaveDto[]> {
  return unwrap(commands.editPendingSaves());
}

/** アイテムの下書きを捨てる（あったら真）。 */
export function discardEditDraft(itemId: number): Promise<boolean> {
  return unwrap(commands.editDraftDiscard(itemId));
}
