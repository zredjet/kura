/**
 * エディタの保存・閉じる・下書きの流れ（M12 の段 5b。種類によらないコア。docs/editing.md §12.12・§14、design.md §3.1
 * 「画像エディタ」）。
 *
 * - 保存（⌘S。上書き）：警告があるときだけ確認のシートに警告を並べる。保存のジョブを投入し（`edit_save`）、進捗はボタンの中、
 *   終わったら通知する。保存が待っている間に投入すると Busy。
 * - ▾：別名で保存…（⌘⇧S。名前のシート）・元に戻す…（確認のシート）・バージョンの一覧…（文字だけの一覧から途中のバージョンに戻す）。
 * - 保存のジョブのイベント（`job://progress` の `edit`）で進捗を出し、終わったら `edit_view` で状態を取り直す（Rust が結果の
 *   バージョン・内容で土台を更新して保存済みのフラグを付ける）。バージョンに戻したら `needsReopen` なので開き直す。結果は saved・unchanged・
 *   existing（同じ内容のアイテムを示し、そこへ移れる）、失敗は Conflict・Busy・Mismatch・TooLarge などの分かる言葉のシート。
 * - 保存が最初の段（予算の確保を含む）から進まないときは「エディタを閉じると進みます」（予算を待って待機している保存は、
 *   エディタの予約枠を外すと進む。Rust の Usage.parked は IPC に出ていないので、時間で見る）。
 * - 未保存で閉じるとき（‹・esc・ライブラリの切り替え・ウインドウを閉じる）は［保存しない］［キャンセル］［保存］のシート。応答の
 *   来ていない編集操作（送った・ためた編集操作）も未保存に数える。［保存しない］は下書きを捨て終えてから進む（ウインドウを壊す・ライブラリを
 *   切り替える）。［保存］は保存が終わってから閉じ、保存の間に描いた部分があればもう一度聞く。⌘Q（アプリの終了）は止め
 *   られないが、Rust が閉じるときに下書きを置くので、次に開くと下書きのシートで戻せる。
 * - 保存（上書き）は保存していない変更がないときは投入しない（元の形式に書けないときは投入する）。投入前に、応答の来ていない
 *   編集操作の結果を待つ（保存に入るのは Rust のヘッド）。
 * - 保存の途中でエディタを閉じても保存は続く。終わったら一覧・インスペクタ・サムネイルを読み直し、通知する（失敗も）。
 * - 上書き・バージョンに戻したあと、大きさが変わり、アイテムに素材の設定（格子・ピボット・ループ点）があれば「新しい大きさに
 *   合っているか確認してください」と通知する（設定は変えない。M12 の決定 11）。音声はフレームとレート（`edit_save` の
 *   `lengths`）で比べ、試聴のループがあるときだけ通知する（M13）。
 * - 保存（上書き・別名・閉じる前の保存）が `FormatUnavailable`（この環境では書けない形式。MP3 で ffmpeg がない、など）で
 *   拒否されたら、書ける形式の一覧（`edit_formats`）を読んで形式を選ぶシートを出す。既定は代わりの既定（音声は Ogg Vorbis、
 *   画像は PNG）。［保存］で選んだ形式を渡して同じ向きで再投入する。一覧を読めなければ今の「保存できませんでした」のシート。
 *   保存の応答を待つ間に閉じる要求が来ていたら（未保存のシート）、形式のシートが閉じる要求を引き継ぎ、失敗のシートに
 *   替えるときは閉じるのを待つ呼び出し側に「やめた」と応答する。
 * - 一時停止・再開・中止（ADR-189。▾ のメニュー。閉じたあとはグリッドの下のカプセル）：投入した保存を jobsStore の表にも載せる。
 *   再開は初めから書き直すので進捗も先頭から。一時停止の間も保存は待っている（次の保存は Busy）ので ⌘S・別名で保存…・閉じる前の
 *   保存は拒否し、再開か中止を促す。閉じる前の保存を一時停止したら、閉じるのをやめる（いつ終わるか分からない保存を待たせない）。
 *   中止は失敗にしない（シートを出さず、Rust の「保存を中止しました」。閉じたあとはカプセルが消えるだけ）。
 * - 前の保存が終わっていないアイテムを開いた（閉じて開き直した・アプリを開き直した。ADR-189）：Rust が `SavePending` で拒否するので
 *   開かず（`waiting`）、「前の保存が終わっていません」のシートでそのジョブの進捗と一時停止・再開・中止・閉じるだけを出す。終わる
 *   （成功・失敗）・中止すると開き直す（下書きは Rust の `fresh`・`exists` でいつものシート）。ジョブは jobsStore の表で見る。
 */

import { getCurrentWindow } from '@tauri-apps/api/window';
import { isTauri } from '@tauri-apps/api/core';
import { jaApp as jaA } from '../../i18n/ja/app';
import { editorCore } from '../../i18n/ja/editor/core';
import {
  MEDIA_EXTENSIONS,
  pickCubeExportLocation,
  pickCubeLutFile,
  pickPsdSaveLocation,
} from '../../ipc/dialogs';
import {
  attachEditLut3d,
  checkEditLutExportable,
  discardEditDraft,
  type EditAudioLengthDto,
  type EditFormatChoice,
  type EditSaveModeDto,
  type EditWritableFormatDto,
  exportEditLutCube,
  exportEditPsd,
  listEditFormats,
  listEditVersions,
  saveEdit,
} from '../../ipc/edit';
import { getAsset } from '../../ipc/asset';
import { getItems, type ItemSummaryDto } from '../../ipc/items';
import { revealPath } from '../../ipc/library';
import {
  cancelJob,
  listJobs,
  type JobProgress,
  pauseJob,
  progressFromJob,
  resumeJob,
} from '../../ipc/jobs';
import { hasDuration } from '../../ipc/kinds';
import { isIpcError } from '../../ipc/result';
import { invalidateItems } from '../../stores/itemCache';
import { nextSaveProgress, onAnyJob, selectItemSave, useJobsStore } from '../../stores/jobsStore';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { useViewStore } from '../../stores/viewStore';
import { selectOne } from '../library/selection';
import {
  type AfterClose,
  applyEditorExternalResult,
  applyEditorStatus,
  cancelPsdExport,
  canSaveEditor,
  closeEditor,
  currentEditorPushedCount,
  currentEditorViewport,
  editorSession,
  type EditorSave,
  type EditorState,
  type EditRecipeBinding,
  hasUnsavedChanges,
  type ItemSize,
  onEditorResult,
  originalFormatOf,
  refreshEditorView,
  reopenEditorWith,
  reopenFlattenedLayers,
  type SaveMode,
  useEditorStore,
  whenEditorSettled,
} from './editorStore';

export { cancelPsdExport, reopenFlattenedLayers };
import { type FormatTable, outputChoice } from './formats';
import { formatsFor } from './kindTraits';

const t = editorCore;
const loadEditorImageT = () => import('../../i18n/ja/editor/image').then((m) => m.editorImage);
type EditorImageT = Awaited<ReturnType<typeof loadEditorImageT>>;

/** 最初の段のまま、この時間（ms）進まなければ「エディタを閉じると進みます」。 */
export const SLOW_SAVE_MS = 3000;
/** 保存のジョブの最初の段の進み（「元の大きさを確認しています」。予算の確保はこのあと）。 */
export const FIRST_STAGE = 0.05;

/** 保存のジョブの結果（`jobs.result_json`。docs/editing.md §14「保存のジョブ」）。 */
export type SaveOutcome =
  | { outcome: 'saved' | 'unchanged'; itemId: number | null }
  | { outcome: 'existing'; itemId: number; role: string; trashed: boolean };

/** PSD v1 の最大辺長（px）。 */
export const PSD_MAX_SIDE = 30_000;

/** PSD 書き出しのダイアログ選択中〜実行中の重複起動ガード。 */
let psdExportBusy = false;

/** 結果の JSON を読む（読めなければ null）。 */
export function parseSaveResult(json: string | null): SaveOutcome | null {
  if (!json) return null;
  let raw: unknown;
  try {
    raw = JSON.parse(json);
  } catch {
    return null;
  }
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const itemId = typeof r.itemId === 'number' ? r.itemId : null;
  if (r.outcome === 'existing' && itemId !== null) {
    return {
      outcome: 'existing',
      itemId,
      role: typeof r.role === 'string' ? r.role : 'current',
      trashed: r.trashed === true,
    };
  }
  if (r.outcome === 'saved' || r.outcome === 'unchanged') return { outcome: r.outcome, itemId };
  return null;
}

/** 保存できなかった理由の言葉（code ごと。未知の code は Rust の言葉だけ）。 */
export function saveFailureText(
  mode: SaveMode,
  code: string | null,
  message: string,
): { lead: string | null; detail: string; hint: string | null } {
  const lead = code ? (t.saveFailures[code] ?? null) : null;
  const hint = mode === 'revert' && code === 'Conflict' ? t.revertConflictHint : null;
  return { lead, detail: message, hint };
}

/** 保存のジョブの終わりの通知（終わった保存と、Rust が取り直しを返したか）。 */
interface Finished {
  job: number;
  mode: SaveMode;
  title: string | null;
  outcome: SaveOutcome | null;
  before: ItemSize | null;
  after: ItemSize | null;
  spaceReset: boolean;
}

/** エディタを閉じたあとも続いている保存（終わったら一覧を読み直し、通知する）。 */
interface DetachedSave {
  mode: SaveMode;
  title: string | null;
  itemId: number | null;
  itemTitle: string;
  before: ItemSize | null;
  after: ItemSize | null;
  spaceReset: boolean;
  /** 投入時のライブラリ（ほかのライブラリに替えたあとは通知しない）。 */
  library: string | null;
}

/** 終わったが、まだ通知していない保存（Rust が取り直しで状態を返したら通知する）。 */
let finished: Finished | null = null;
/** 保存が終わったら閉じる（未保存で閉じるときのシートの「保存」）。 */
let closeAfterSave: AfterClose | null = null;
/** 閉じるのを待っている呼び出し側（閉じたら true、やめたら false）。 */
let pendingClose: ((closed: boolean) => void) | null = null;
let slowTimer: ReturnType<typeof setTimeout> | null = null;
let reopening = false;
/** 前の保存の開き直しで開こうとしている（また拒否されたら繰り返さない）。 */
let reopeningAfterWait = false;
/** 前の保存を Rust に聞き直せた、シートの開くたびの番号（これより前は、表にないことを「終わった」と読まない）。 */
let waitChecked: number | null = null;
/** 保存を投入している途中（応答の来ていない編集操作を待っている・`edit_save` の応答待ち）。 */
let starting = false;
/** エディタを閉じたあとも続いている保存（ジョブ ID ごと）。 */
const detached = new Map<number, DetachedSave>();
/** バージョンに戻す保存の前後の大きさ・`spaceReset`（投入時に保持する。戻し終えて開き直したあとに比べる）。 */
let revertSizes: Pick<EditorSave, 'before' | 'after' | 'spaceReset'> | null = null;

function setSave(patch: Partial<EditorSave> | null): void {
  const save = useEditorStore.getState().save;
  if (patch === null) {
    if (save) useEditorStore.setState({ save: null });
    return;
  }
  if (save) useEditorStore.setState({ save: { ...save, ...patch } });
}

function settleClose(closed: boolean): void {
  const resolve = pendingClose;
  pendingClose = null;
  closeAfterSave = null;
  resolve?.(closed);
}

/** 保存が待っている（このエディタの保存・投入している途中）か。 */
function saveIsBusy(s: EditorState): boolean {
  return starting || s.save !== null;
}

/** 前の保存を待つよう通知する（一時停止中なら、待っても進まないので再開か中止を促す）。 */
function notifyBusy(s: EditorState): void {
  notify(s.save?.state === 'paused' ? t.saveBusyPaused : t.saveBusy);
}

/** エディタを閉じ（`edit_close` と、`discardDraft` なら下書きを捨てるのを終えてから）、閉じるのを待つ呼び出し側に応答する。 */
function finishClose(options: { discardDraft?: boolean } = {}): void {
  closeAfterSave = null;
  void closeEditor(options).then(() => settleClose(true));
}

/** 今のライブラリ（閉じたあとの保存の通知を、替えたあとのライブラリで出さない）。 */
function currentLibrary(): string | null {
  return useLibraryStore.getState().info?.path ?? null;
}

/**
 * アイテムの概要から分かる大きさ（画像の幅と高さ。音声の概要の長さは ms に丸めてあるので使わない：`edit_save` の `lengths`）。
 */
function sizeOf(
  item: Pick<ItemSummaryDto, 'kind' | 'width' | 'height'> | null | undefined,
): ItemSize | null {
  if (!item || hasDuration(item.kind)) return null;
  return item.width && item.height ? { kind: 'image', w: item.width, h: item.height } : null;
}

/** 音声の長さ（Rust の `EditAudioLengthDto`）の大きさ。 */
function lengthSize(length: EditAudioLengthDto): ItemSize {
  return { kind: 'audio', frames: length.frames, rate: length.rate };
}

/** 大きさが同じか（種類が違えば比べられないので同じとみなす）。 */
function sameSize(a: ItemSize, b: ItemSize): boolean {
  if (a.kind === 'audio') {
    return b.kind !== 'audio' || (a.frames === b.frames && a.rate === b.rate);
  }
  return b.kind !== 'image' || (a.w === b.w && a.h === b.h);
}

function clearSlow(): void {
  if (slowTimer !== null) clearTimeout(slowTimer);
  slowTimer = null;
}

/** 最初の段から進まなければ「エディタを閉じると進みます」を出し、Rust に状態を聞く（待機ならキャッシュを空にする）。 */
function armSlow(job: number): void {
  clearSlow();
  slowTimer = setTimeout(() => {
    slowTimer = null;
    const save = useEditorStore.getState().save;
    if (!save || save.job !== job) return;
    if (
      (save.progress ?? 0) <= FIRST_STAGE &&
      (save.state === 'queued' || save.state === 'running')
    ) {
      setSave({ slow: true });
      refreshEditorView();
    }
  }, SLOW_SAVE_MS);
}

// ===== 保存を投入する =====

/** 出力の形式が「元と同じ」で元の形式に書けなければ、書ける形式を渡す（PSD・HEIC などを開いて保存するとき）。 */
function forcedFormat(): EditFormatChoice {
  const s = useEditorStore.getState();
  const formats = formatsFor(s.item);
  if (!formats) return null;
  const { format, forced } = formats.effectiveFormat(
    outputChoice(s.doc.outputs),
    originalFormatOf(s),
  );
  return forced ? { type: 'to', format } : null;
}

/**
 * 保存しようとした形式（渡した形式。なければ文書の出力の形式、「元と同じ」なら元の形式。分からなければ null）。書けない
 * 形式で拒否されたシートは Rust の解いた形式（`edit_formats` の `current`）を出し、これはその予備。
 */
function attemptedFormat(choice: EditFormatChoice): string | null {
  if (choice?.type === 'to') return choice.format;
  const s = useEditorStore.getState();
  const out = outputChoice(s.doc.outputs);
  if (out.type === 'to') return out.format;
  return originalFormatOf(s);
}

/**
 * 形式を選ぶシートの選択肢：種類の形式の表の書ける形式（表の順）のうち、Rust の一覧（`edit_formats`）にあるもの。書けるか
 * （`available`）と保存できるものは Rust の値。
 */
export function formatChoices(
  table: FormatTable | null,
  rows: readonly EditWritableFormatDto[],
): EditWritableFormatDto[] {
  if (!table) return [];
  return table.writable.flatMap((id) => rows.filter((r) => r.format === id));
}

/** 既定の選択：代わりの既定が書ければそれ、なければ最初の書ける形式（どれも書けなければ null）。 */
export function defaultFormatChoice(
  choices: readonly EditWritableFormatDto[],
  fallback: string | null,
): string | null {
  const usable = choices.filter((c) => c.available);
  return (usable.find((c) => c.format === fallback) ?? usable[0])?.format ?? null;
}

/**
 * 書けない形式で拒否された保存：書ける形式を読んで、形式を選ぶシートを出す（出せたら真）。書けなかった形式は Rust の解いた
 * 今の出力の形式（`current`。「元と同じ」は元の形式）で、`attempted`（フロントが投入するときに推した形式）は予備。保存の応答を
 * 待つ間に閉じる要求が来ていたら（未保存のシートが出ている）、形式のシートがそれを引き継ぐ（［保存］なら保存し終えてから
 * 閉じ、［キャンセル］なら閉じるのをやめる）。
 */
async function offerFormats(
  session: string,
  mode: EditSaveModeDto,
  closeAfter: AfterClose | null,
  attempted: string | null,
): Promise<boolean> {
  let list: Awaited<ReturnType<typeof listEditFormats>>;
  try {
    list = await listEditFormats(session);
  } catch (error) {
    console.warn('書ける形式を読めませんでした', error);
    return false;
  }
  if (editorSession() !== session || useEditorStore.getState().phase !== 'open') return false;
  const shown = useEditorStore.getState().sheet;
  useEditorStore.setState({
    // 出力の行も今の一覧で押せる形式を出す
    writableFormats: list.formats,
    sheet: {
      kind: 'format',
      mode,
      closeAfter: closeAfter ?? (shown?.kind === 'unsaved' ? shown.then : null),
      formats: list.formats,
      fallback: list.fallback,
      unavailable: list.current || attempted,
    },
  });
  return true;
}

/** 保存を投入した結果（投入した・保存するものがなかった・投入できなかった・形式を選ぶシートを出した）。 */
type StartResult = 'started' | 'nothing' | 'failed' | 'format';

/**
 * 保存のジョブを投入する。応答の来ていない編集操作（送った・ためた編集操作）の結果を待ってから投入する（保存に入るのは Rust のヘッド）。上書きで
 * 保存していない変更がなければ投入しない（'nothing'）。`format` を渡すとその形式で保存する（形式を選ぶシートから）。書けない
 * 形式で拒否されたら形式を選ぶシートを出す（'format'。閉じる前の保存なら、閉じるのはシートの結果を待つ）。
 */
async function startSave(
  mode: EditSaveModeDto,
  kind: SaveMode,
  title: string | null,
  closeAfter: AfterClose | null,
  format: EditFormatChoice = null,
): Promise<StartResult> {
  const session = editorSession();
  const current = useEditorStore.getState();
  if (!session || current.phase !== 'open') return 'failed';
  if (saveIsBusy(current)) {
    notifyBusy(current);
    return 'failed';
  }
  starting = true;
  let attempted: string | null = null;
  try {
    await whenEditorSettled();
    const s = useEditorStore.getState();
    if (editorSession() !== session || s.phase !== 'open') return 'failed';
    if (kind === 'overwrite' && !canSaveEditor(s)) return 'nothing';
    const imageSize = sizeOf(s.item);
    const choice = kind === 'revert' ? null : (format ?? forcedFormat());
    attempted = kind === 'revert' ? null : attemptedFormat(choice);
    const started = await saveEdit(session, mode, choice);
    if (editorSession() !== session) return 'failed';
    applyEditorStatus(started.status, started.doc);
    const before = started.lengths ? lengthSize(started.lengths.before) : imageSize;
    const after = started.lengths ? lengthSize(started.lengths.after) : null;
    const spaceReset = started.spaceReset === true;
    if (kind === 'revert') revertSizes = { before, after, spaceReset };
    useEditorStore.setState({
      save: {
        job: started.job,
        mode: kind,
        rev: started.status.head,
        state: 'queued',
        progress: null,
        slow: false,
        title,
        before,
        after,
        spaceReset,
      },
    });
    if (s.item) {
      useJobsStore.getState().trackSave({
        id: started.job,
        itemId: s.item.id,
        itemTitle: s.item.title,
        mode: kind,
        newTitle: title,
        state: 'queued',
        progress: null,
        message: null,
      });
    }
    closeAfterSave = closeAfter;
    finished = null;
    armSlow(started.job);
    return 'started';
  } catch (error) {
    if (editorSession() !== session) return 'failed';
    if (
      isIpcError(error, 'FormatUnavailable') &&
      kind !== 'revert' &&
      (await offerFormats(session, mode, closeAfter, attempted))
    ) {
      return 'format';
    }
    if (editorSession() !== session) return 'failed';
    if (isIpcError(error, 'Busy')) {
      notify(t.saveBusy);
      // 画面の知らない保存が待っている：読み直してカプセルに出す
      void useJobsStore.getState().readSaves();
    } else {
      const shown = useEditorStore.getState().sheet;
      useEditorStore.setState({
        sheet: {
          kind: 'saveFailed',
          mode: kind,
          code: isIpcError(error) ? error.code : null,
          message: error instanceof Error ? error.message : String(error),
        },
      });
      // 応答を待つ間に来た閉じる要求（未保存のシート）を失敗のシートで替えた：閉じるのを待つ呼び出し側に、やめたと応答する
      if (shown?.kind === 'unsaved') settleClose(false);
    }
    return 'failed';
  } finally {
    starting = false;
  }
}

/**
 * 保存を投入し、閉じるのを待つ呼び出し側に応答する（投入できなければやめる、保存するものがなければ閉じる。形式を選ぶシートを出したら、
 * シートの結果を待つ）。
 */
function startThenClose(
  mode: EditSaveModeDto,
  closeAfter: AfterClose | null,
  format: EditFormatChoice = null,
): void {
  const title = mode.type === 'saveAs' ? mode.title : null;
  void startSave(mode, mode.type, title, closeAfter, format).then((result) => {
    if (closeAfter === null) return;
    if (result === 'failed') settleClose(false);
    else if (result === 'nothing') finishClose();
  });
}

/** 上書きの保存を投入し、閉じるのを待つ呼び出し側に応答する。 */
function startOverwrite(closeAfter: AfterClose | null): void {
  startThenClose({ type: 'overwrite' }, closeAfter);
}

/** 形式を選ぶシートで「保存」：選んだ形式を渡して、拒否された保存と同じ向き（上書き・同じ名前の別名）で再投入する。 */
export function submitFormat(format: string): void {
  const sheet = useEditorStore.getState().sheet;
  if (sheet?.kind !== 'format') return;
  useEditorStore.setState({ sheet: null });
  startThenClose(sheet.mode, sheet.closeAfter, { type: 'to', format });
}

/**
 * 保存（⌘S・ファイル › 保存・ボタン。上書き）。保存していない変更がなければ何もしない（元の形式に書けないときは投入する）。
 * 警告があるときだけ確認のシートを出す。
 */
export function requestSave(closeAfter: AfterClose | null = null): void {
  const s = useEditorStore.getState();
  if (s.mlBusy || s.lutBusy) {
    if (closeAfter !== null) settleClose(false);
    return;
  }
  if (s.recipe) {
    // レシピの見本：アイテムには保存せず、レシピを保存のシート（M14 段 7）
    if (s.phase === 'open' && !s.sheet) {
      useEditorStore.setState({ sheet: { kind: 'saveRecipe', closeAfter } });
    } else if (closeAfter !== null) {
      settleClose(false);
    }
    return;
  }
  if (s.phase !== 'open' || s.sheet || saveIsBusy(s)) {
    if (saveIsBusy(s)) notifyBusy(s);
    if (closeAfter !== null) settleClose(false);
    return;
  }
  if (!canSaveEditor(s)) {
    if (closeAfter !== null) finishClose();
    return;
  }
  if (s.warnings.length > 0) {
    useEditorStore.setState({ sheet: { kind: 'saveWarnings', closeAfter } });
    return;
  }
  startOverwrite(closeAfter);
}

/** 警告の確認のシートで「保存」。 */
export function confirmWarnings(): void {
  const sheet = useEditorStore.getState().sheet;
  const closeAfter = sheet?.kind === 'saveWarnings' ? sheet.closeAfter : null;
  useEditorStore.setState({ sheet: null });
  startOverwrite(closeAfter);
}

/** 別名で保存…（⌘⇧S）：名前のシート。 */
export function openSaveAs(): void {
  const s = useEditorStore.getState();
  if (s.phase !== 'open' || s.sheet || s.recipe || s.mlBusy || s.lutBusy) return;
  if (s.save) {
    notifyBusy(s);
    return;
  }
  useEditorStore.setState({ sheet: { kind: 'saveAs' } });
}

/** 名前に使えるか（Rust と同じ：空でなく `/` を含まない）。 */
export function validSaveAsName(name: string): boolean {
  const n = name.trim();
  return n.length > 0 && !n.includes('/') && !n.includes('\0');
}

/** 別名で保存のシートで「保存」（名前は表示名と、元のファイル名の語幹の両方に使う）。 */
export function submitSaveAs(name: string): void {
  const n = name.trim();
  if (!validSaveAsName(n)) return;
  useEditorStore.setState({ sheet: null });
  void startSave({ type: 'saveAs', title: n, stem: n }, 'saveAs', n, null);
}

/** 元に戻す…：確認のシート。 */
export function openRevert(): void {
  const s = useEditorStore.getState();
  if (s.phase !== 'open' || s.sheet || s.recipe || s.mlBusy || s.lutBusy) return;
  useEditorStore.setState({ sheet: { kind: 'revert' } });
}

/** バージョンの一覧…。 */
export function openVersions(): void {
  const s = useEditorStore.getState();
  if (s.phase !== 'open' || s.sheet || s.recipe || s.mlBusy || s.lutBusy) return;
  useEditorStore.setState({ sheet: { kind: 'versions' } });
}

/** バージョンの一覧を読む（シートが呼ぶ）。 */
export function loadVersions(): ReturnType<typeof listEditVersions> {
  const item = useEditorStore.getState().item;
  return item ? listEditVersions(item.id) : Promise.resolve([]);
}

/** バージョンの一覧で「このバージョンに戻す」：確認のシート。 */
export function askRestore(version: number): void {
  useEditorStore.setState({ sheet: { kind: 'restore', version } });
}

/** バージョン `to` に戻す（0 は元。確認のシートで「元に戻す」）。 */
export function confirmRevert(to: number): void {
  useEditorStore.setState({ sheet: null });
  void startSave({ type: 'revert', to }, 'revert', null, null);
}

/** シートを閉じる（キャンセル・esc）。 */
export function dismissSheet(): void {
  const sheet = useEditorStore.getState().sheet;
  if (!sheet) return;
  if (sheet.kind === 'draft' || sheet.kind === 'pendingSave') {
    // 下書きのシートを esc で閉じたら、開くのをやめる（下書きは残る。開いただけでは下書きを替えない）。前の保存のシートの
    // ［閉じる］・esc も開くのをやめる（ジョブはそのまま。カプセルから続けられる）
    closeEditor();
    return;
  }
  useEditorStore.setState({ sheet: null });
  if (
    sheet.kind === 'unsaved' ||
    ((sheet.kind === 'saveWarnings' || sheet.kind === 'format' || sheet.kind === 'saveRecipe') &&
      sheet.closeAfter !== null)
  ) {
    settleClose(false);
  }
}

// ===== レシピ（M14 段 7） =====

/** レシピとして保存…（エディタの ▾。見本で編集では［レシピを保存］）。 */
export function openSaveRecipe(): void {
  const s = useEditorStore.getState();
  if (s.phase !== 'open' || s.sheet || s.mlBusy || s.lutBusy) return;
  useEditorStore.setState({ sheet: { kind: 'saveRecipe', closeAfter: null } });
}

/**
 * レシピを保存し終えた（シートが呼ぶ）：シートを閉じ、見本で編集なら今のヘッドを保存したことにする。閉じる前の保存なら閉じる。
 */
export function recipeSaved(
  closeAfter: AfterClose | null,
  saved: {
    bindings: EditRecipeBinding[];
    withFormat: boolean;
    format: string | null;
    preSteps?: EditorState['recipe'] extends infer R
      ? R extends { preSteps: infer P }
        ? P
        : never
      : never;
  },
  expectedSession?: string,
): void {
  const s = useEditorStore.getState();
  if (expectedSession !== undefined && s.session !== expectedSession) return;
  useEditorStore.setState({
    sheet: null,
    // 保存した結び付け・形式・事前解析の選びを保持する（次に開く保存のシートはここから始める）
    recipe: s.recipe
      ? {
          ...s.recipe,
          savedHead: s.status?.head ?? null,
          bindings: saved.bindings,
          withFormat: saved.withFormat,
          preSteps: saved.preSteps ?? s.recipe.preSteps,
          savedFormat: saved.format,
        }
      : null,
  });
  if (closeAfter !== null) finishClose();
}

// ===== 一時停止・再開・中止 =====

/** 開かずに待っている前の保存（`waiting` の間。jobsStore の表のジョブ）。 */
function waitedSave(s: EditorState): number | undefined {
  if (s.phase !== 'waiting' || !s.item) return undefined;
  return selectItemSave(useJobsStore.getState().saves, s.item.id)?.id;
}

/** 今のエディタの保存のジョブ、開かずに待っている前の保存を操作する（▾ のメニュー・前の保存のシート）。 */
function controlSave(call: (id: number) => Promise<unknown>): void {
  const s = useEditorStore.getState();
  const job = s.save?.job ?? waitedSave(s);
  if (job === undefined) return;
  call(job).catch((error: unknown) =>
    notify(jaA.common.failed(error instanceof Error ? error.message : String(error))),
  );
}

/** 保存を一時停止する（実行中なら区切りで止まる。止まったらジョブのイベントで分かる）。 */
export function pauseEditorSave(): void {
  controlSave(pauseJob);
}

/** 保存を再開する（初めから書き直す）。 */
export function resumeEditorSave(): void {
  controlSave(resumeJob);
}

/** 保存を中止する（編集は残る）。 */
export function cancelEditorSave(): void {
  controlSave(cancelJob);
}

// ===== 下書き =====

/** 下書きのシートの答え：捨てる・下書きから開く。 */
export function answerDraft(answer: 'discard' | 'open'): void {
  const s = useEditorStore.getState();
  const item = s.item;
  if (!item || s.sheet?.kind !== 'draft') return;
  useEditorStore.setState({ sheet: null });
  if (answer === 'open' && s.draft?.fresh) {
    void reopenEditorWith(item, { fromDraft: true });
    return;
  }
  discardEditDraft(item.id).then(
    () => {
      if (useEditorStore.getState().item?.id === item.id) {
        const draft = useEditorStore.getState().draft;
        if (draft) useEditorStore.setState({ draft: { ...draft, exists: false } });
      }
    },
    (error: unknown) =>
      notify(jaA.common.failed(error instanceof Error ? error.message : String(error))),
  );
}

// ===== 閉じる =====

/** シートが閉じる要求を止めているか（開いている間のシートと、前の保存のシート。ADR-181）。 */
function sheetHolds(s: Pick<EditorState, 'phase' | 'sheet'>): boolean {
  return (s.phase === 'open' || s.phase === 'waiting') && s.sheet !== null;
}

/**
 * エディタを閉じる（‹・esc・ライブラリの切り替え・ウインドウを閉じる）。保存していない変更があれば［保存しない］［キャンセル］
 * ［保存］のシートを出す。閉じたら true、やめたら false（開いていなければ true）。シートを出している間は受けずに false
 * （シート・閉じるのを待つ呼び出し側・閉じる前の保存の続きはそのまま。macOS のシートの付いた窓と同じく、先にシートに応答する）。
 */
export function requestCloseEditor(then: AfterClose = 'none'): Promise<boolean> {
  const s = useEditorStore.getState();
  if (s.phase === 'closed') return Promise.resolve(true);
  if (s.lutBusy || sheetHolds(s)) return Promise.resolve(false);
  if (s.phase !== 'open' || !hasUnsavedChanges(s)) {
    // `edit_close` を終えてから進む（ライブラリを切り替える前に閉じる）
    return closeEditor().then(() => true);
  }
  return new Promise((resolve) => {
    // 前に待っていた呼び出し側はやめたことにする
    settleClose(false);
    pendingClose = resolve;
    useEditorStore.setState({ sheet: { kind: 'unsaved', then } });
  });
}

/** 未保存で閉じるときのシートの結果。 */
export function answerUnsaved(answer: 'discard' | 'cancel' | 'save'): void {
  const s = useEditorStore.getState();
  const sheet = s.sheet;
  if (sheet?.kind !== 'unsaved') return;
  if (answer === 'cancel') {
    useEditorStore.setState({ sheet: null });
    settleClose(false);
    return;
  }
  if (answer === 'discard') {
    // 下書きを捨て終えてから進む（先にウインドウを壊す・ライブラリを替えると、捨てる編集操作が届かない・別のライブラリに届く）
    finishClose({ discardDraft: true });
    return;
  }
  if (s.mlBusy || s.lutBusy) return;
  useEditorStore.setState({ sheet: null });
  requestSave(sheet.then);
}

// ===== 保存のジョブ =====

function revealItem(itemId: number, trashed: boolean): void {
  void requestCloseEditor().then((closed) => {
    if (!closed) return;
    const view = useViewStore.getState();
    view.setView({ kind: trashed ? 'trash' : 'all' });
    useViewStore.getState().setSelection(selectOne(itemId));
  });
}

/** 一覧・概要を読み直す（保存で内容・拡張子・大きさが変わった、新しいアイテムができた）。 */
function refreshLibrary(itemIds: readonly number[]): void {
  if (itemIds.length > 0) invalidateItems(itemIds);
  void useLibraryStore.getState().loadList();
  void useLibraryStore.getState().refresh();
}

/**
 * 大きさが変わり（`before` と `after` が違う）、または出力寸法が変わらない非可逆変形（`spaceReset`）があり、
 * アイテムに素材の設定（格子・ピボット・ループ点）があれば確認するよう通知する（設定は変えない。M12 の決定 11・M24 段 4）。
 * 音声はフレームとレートで比べ、試聴のループ（`loopRange`）があるときだけ通知する（M13）。
 */
async function checkAssetFit(
  itemId: number,
  before: ItemSize | null,
  after: ItemSize | null,
  spaceReset = false,
): Promise<void> {
  const sizeChanged = before !== null && after !== null && !sameSize(before, after);
  if (!sizeChanged && !spaceReset) return;
  try {
    const st = (await getAsset(itemId)).settings;
    if (before?.kind === 'audio') {
      if (sizeChanged && st.loopRange) notify(t.assetSettingsCheckAudio);
    } else if (st.grid || st.pivot || st.loopRange) {
      notify(sizeChanged ? t.assetSettingsCheck : t.assetSettingsCheckTransform);
    }
  } catch (error) {
    console.warn('素材の設定を読めませんでした', error);
  }
}

/** 上書きのあと：エディタのアイテムの概要（大きさ・内容）を新しい今にし、素材の設定が合うかを確認する。 */
async function afterOverwrite(
  itemId: number,
  { before, after, spaceReset }: Pick<EditorSave, 'before' | 'after' | 'spaceReset'>,
  session: string | null,
): Promise<void> {
  try {
    const [fresh] = await getItems([itemId]);
    if (!fresh) return;
    if (session !== null && editorSession() === session) {
      if (useEditorStore.getState().item?.id === itemId) useEditorStore.setState({ item: fresh });
    }
    await checkAssetFit(itemId, before, after ?? sizeOf(fresh), spaceReset === true);
  } catch (error) {
    console.warn('保存したアイテムを読み直せませんでした', error);
  }
}

/** バージョンに戻したあと：下書きを捨てて、新しい今で開き直す。 */
async function reopenAfterRevert(): Promise<void> {
  const item = useEditorStore.getState().item;
  if (!item || reopening) return;
  reopening = true;
  const sizes = revertSizes;
  revertSizes = null;
  try {
    refreshLibrary([item.id]);
    const [fresh] = await getItems([item.id]);
    await closeEditor({ discardDraft: true });
    await reopenEditorWith(fresh ?? item);
    notify(t.reverted);
    await checkAssetFit(
      item.id,
      sizes?.before ?? null,
      sizes?.after ?? sizeOf(fresh),
      sizes?.spaceReset === true,
    );
  } catch (error) {
    notify(jaA.common.failed(error instanceof Error ? error.message : String(error)));
  } finally {
    reopening = false;
  }
}

/** 同じ内容のアイテムがあった（existing）・別名で保存したときの通知（一覧を読み直す）。通知したら true。 */
function announceOther(
  mode: SaveMode,
  title: string | null,
  o: SaveOutcome | null,
  itemId: number | null,
): boolean {
  if (o?.outcome === 'existing') {
    const self = o.itemId === itemId;
    const text = self
      ? t.existingSelf
      : `${t.existing(t.existingRoles[o.role] ?? o.role)}${o.trashed ? t.existingTrashed : ''}`;
    notify(
      text,
      self ? undefined : { label: t.showItem, run: () => revealItem(o.itemId, o.trashed) },
    );
    return true;
  }
  if (mode === 'saveAs') {
    const newId = o?.itemId ?? null;
    refreshLibrary([]);
    notify(
      t.savedAs(title ?? ''),
      newId !== null ? { label: t.showItem, run: () => revealItem(newId, false) } : undefined,
    );
    return true;
  }
  return false;
}

/** 終わった保存を通知する（Rust が取り直しの結果を返したあと：Rust の「保存しました」のあとに出す）。 */
function deliver(f: Finished): void {
  finished = null;
  clearSlow();
  setSave(null);
  const s = useEditorStore.getState();
  const itemId = s.item?.id ?? null;
  const o = f.outcome;
  if (!announceOther(f.mode, f.title, o, itemId) && f.mode === 'overwrite' && itemId !== null) {
    refreshLibrary([itemId]);
    if (o?.outcome === 'unchanged') notify(t.unchanged);
    else void afterOverwrite(itemId, f, editorSession());
  }
  if (closeAfterSave !== null) {
    const then = closeAfterSave;
    closeAfterSave = null;
    if (hasUnsavedChanges(useEditorStore.getState())) {
      // 保存の間に描いた部分がある：聞かずに閉じない（閉じるのを待つ呼び出し側はシートの結果を待つ）
      useEditorStore.setState({ sheet: { kind: 'unsaved', then } });
    } else {
      finishClose();
    }
  }
}

/** エディタを閉じたあとに終わった保存：一覧・インスペクタ・サムネイルを読み直し、通知する（失敗も）。 */
function onDetachedJob(event: JobProgress, d: DetachedSave): void {
  if (event.state !== 'done' && event.state !== 'failed' && event.state !== 'canceled') return;
  detached.delete(event.id);
  // ほかのライブラリに替えたあとは、前のライブラリのアイテムを読み直さない
  if (d.library !== currentLibrary()) return;
  if (event.state === 'failed') {
    notify(t.saveFailedClosed(d.itemTitle, event.message ?? ''));
    return;
  }
  if (event.state !== 'done') return;
  finishDetached(d, parseSaveResult(event.resultJson));
}

/** エディタを閉じたあとに終わった保存の通知（上書き・バージョンに戻すは、大きさが変わって素材の設定があればそれも）。 */
function finishDetached(d: DetachedSave, o: SaveOutcome | null): void {
  if (announceOther(d.mode, d.title, o, d.itemId) || d.itemId === null) return;
  refreshLibrary([d.itemId]);
  if (o?.outcome === 'unchanged') {
    notify(t.unchanged);
    return;
  }
  notify(d.mode === 'revert' ? t.reverted : t.savedClosed(d.itemTitle));
  void getItems([d.itemId]).then(
    ([fresh]) =>
      fresh ? checkAssetFit(fresh.id, d.before, d.after ?? sizeOf(fresh), d.spaceReset) : undefined,
    () => undefined,
  );
}

// エディタを閉じた（・別の画像を開いた）とき、続いている保存を保持する（終わったら一覧を読み直して通知する）
useEditorStore.subscribe((now, before) => {
  const save = before.save;
  if (!save || before.session === now.session) return;
  clearSlow();
  const d: DetachedSave = {
    mode: save.mode,
    title: save.title,
    itemId: before.item?.id ?? null,
    itemTitle: before.item?.title ?? '',
    before: save.before,
    after: save.after,
    spaceReset: save.spaceReset === true,
    library: currentLibrary(),
  };
  // 終わりを受けて、Rust の取り直しを待っていた保存は、ここで通知する
  if (finished?.job === save.job) {
    const f = finished;
    finished = null;
    finishDetached(d, f.outcome);
    return;
  }
  detached.set(save.job, d);
});

/**
 * jobsStore の表を見る：投入した記憶のない保存（アプリを開き直したあとに一覧で知った）は、終わったら通知できるよう保持する（大きさの
 * 前後は分からないので見ない）。開かずに待っている保存が表からなくなったら開き直す。
 */
function syncSaveJobs(): void {
  const s = useEditorStore.getState();
  const library = currentLibrary();
  for (const job of Object.values(useJobsStore.getState().saves)) {
    if (job.id === s.save?.job || detached.get(job.id)?.library === library) continue;
    // 別のライブラリの同じ番号のジョブのキャッシュは、今のライブラリのもので置き換える（ジョブの ID はライブラリの DB ごとの連番）
    detached.set(job.id, {
      mode: job.mode,
      title: job.newTitle,
      itemId: job.itemId,
      itemTitle: job.itemTitle ?? '',
      before: null,
      after: null,
      spaceReset: false,
      library,
    });
  }
  reopenIfSaveEnded();
}

/** 開かずに待っている保存が終わった（中止した）なら開き直す（Rust に聞き直せたあとだけ。読む前の表にないのは「終わった」ではない）。 */
function reopenIfSaveEnded(): void {
  const s = useEditorStore.getState();
  if (s.phase !== 'waiting' || !s.item || waitChecked !== s.openId || waitedSave(s) !== undefined) {
    return;
  }
  void reopenAfterWait(s.item, s.openId);
}

/** 前の保存が終わったあとに開き直す（アイテムの内容・大きさは変わっているので読み直す。下書きは Rust の結果でいつものシート）。 */
async function reopenAfterWait(item: ItemSummaryDto, openId: number): Promise<void> {
  if (reopening) return;
  reopening = true;
  reopeningAfterWait = true;
  try {
    const fresh = await getItems([item.id]).then(
      ([row]) => row,
      () => undefined,
    );
    const s = useEditorStore.getState();
    if (s.openId === openId && s.phase === 'waiting') await reopenEditorWith(fresh ?? item);
  } finally {
    reopening = false;
    reopeningAfterWait = false;
  }
}

/**
 * 開かずに止めたら、前の保存を Rust に聞き直す（アプリを開き直したあとは表がまだ空のことがある）。聞いたらもう終わっていれば開き
 * 修正する。開き直して拒否されたばかりで一覧にもなければ、繰り返さずに止まる（［閉じる］だけのシート）。
 */
async function checkWaitedSave(openId: number): Promise<void> {
  const retried = reopeningAfterWait;
  const read = await useJobsStore.getState().readSaves();
  const s = useEditorStore.getState();
  if (!read || s.openId !== openId || s.phase !== 'waiting') return;
  if (retried && waitedSave(s) === undefined) return;
  waitChecked = openId;
  reopenIfSaveEnded();
}

useJobsStore.subscribe(syncSaveJobs);
useEditorStore.subscribe((now, before) => {
  // 開くたびに Rust に聞き直す（カプセルの表を合わせる）
  if (now.openId !== before.openId) void useJobsStore.getState().readSaves();
  if (now.phase === 'waiting' && before.phase !== 'waiting') void checkWaitedSave(now.openId);
});

/** 失敗した保存の code と言葉をジョブの記録から読み、シートを出す。 */
async function showFailure(job: number, mode: SaveMode, fallback: string | null): Promise<void> {
  let code: string | null = null;
  let message = fallback ?? '';
  try {
    const jobs = await listJobs({ kinds: ['edit'], limit: 20 });
    const record = jobs.find((j) => j.id === job);
    code = record?.errorCode ?? null;
    message = record?.message ?? message;
  } catch (error) {
    console.warn('保存のジョブを読めませんでした', error);
  }
  if (useEditorStore.getState().phase !== 'closed') {
    const shown = useEditorStore.getState().sheet;
    useEditorStore.setState({ sheet: { kind: 'saveFailed', mode, code, message } });
    // 保存の間に来た閉じる要求（未保存のシート）を失敗のシートで替えた：閉じるのを待つ呼び出し側に、やめたと応答する
    if (shown?.kind === 'unsaved') settleClose(false);
  }
}

/** 保存のジョブのイベント（`job://progress`）。今のエディタの保存のジョブだけを見る。 */
export function onEditorJob(event: JobProgress): void {
  if (event.kind !== 'edit') return;
  const save = useEditorStore.getState().save;
  if (!save || event.id !== save.job) {
    // エディタを閉じたあとも続いている保存
    const d = detached.get(event.id);
    if (d) onDetachedJob(event, d);
    return;
  }
  const progress = nextSaveProgress(save, event);
  const early = (progress ?? 0) <= FIRST_STAGE;
  const paused = event.state === 'paused';
  setSave({ state: event.state, progress, slow: early && !paused ? save.slow : false });
  if (!early || paused) clearSlow();
  else if (event.state === 'running' && slowTimer === null && !save.slow) armSlow(save.job);
  // 閉じる前の保存を一時停止した：いつ終わるか分からないので閉じるのをやめる（再開して終わっても閉じない）
  if (paused && closeAfterSave !== null) settleClose(false);
  if (event.state === 'done') {
    finished = {
      job: save.job,
      mode: save.mode,
      title: save.title,
      outcome: parseSaveResult(event.resultJson),
      before: save.before,
      after: save.after,
      spaceReset: save.spaceReset === true,
    };
    // Rust がもう取り直していれば（ほかの要求で）すぐ通知する。でなければ取り直しを要求し、その結果のあとに通知する
    if (useEditorStore.getState().status?.saving !== save.job) deliver(finished);
    else refreshEditorView();
  } else if (event.state === 'failed' || event.state === 'canceled') {
    clearSlow();
    setSave(null);
    finished = null;
    refreshEditorView();
    if (closeAfterSave !== null) settleClose(false);
    if (event.state === 'failed') void showFailure(save.job, save.mode, event.message);
  }
}

/** 取り直しの結果：終わった保存を通知し、バージョンに戻したなら開き直す。保存のイベントを取りこぼしたら記録を読む。 */
onEditorResult((result) => {
  const s = useEditorStore.getState();
  const save = s.save;
  if (finished && result.status.saving !== finished.job) deliver(finished);
  else if (save && result.status.saving !== save.job && !finished) {
    // Rust はもう終わりを見た（イベントを取りこぼした）：記録から結果を読む
    void listJobs({ kinds: ['edit'], limit: 20 }).then(
      (jobs) => {
        const record = jobs.find((j) => j.id === save.job);
        if (record && useEditorStore.getState().save?.job === save.job) {
          const missed = progressFromJob(record);
          useJobsStore.getState().apply(missed);
          onEditorJob(missed);
        }
      },
      () => undefined,
    );
  }
  if (result.status.needsReopen) void reopenAfterRevert();
});

// 進捗イベントは jobsStore が受けて、ここへ回す（jobsStore からエディタを読み込まないための関数）
onAnyJob(onEditorJob);

/** 未保存確認シートで「開き直す」を選んだとき：下書きを捨てて合成済み 1 枚画像として開き直す。 */
export function confirmReopenFlattened(): void {
  const s = useEditorStore.getState();
  const item = s.item;
  if (!item || s.sheet?.kind !== 'reopenFlattened') return;
  const closingOpenId = s.openId;
  useEditorStore.setState({ sheet: null });
  void closeEditor({ discardDraft: true }).then(() => {
    const now = useEditorStore.getState();
    if (now.openId !== closingOpenId || now.phase !== 'closed') return;
    void reopenEditorWith(item, { flattenLayers: true });
  });
}

function canStartImageAuxAction(s: EditorState, session: string | null): session is string {
  return (
    Boolean(session) &&
    s.phase === 'open' &&
    s.kind === 'image' &&
    s.recipe === null &&
    s.sheet === null &&
    !s.mlBusy &&
    !s.lutBusy
  );
}

/**
 * エディタからレイヤー付き PSD を書き出す（`［保存 ▾］` → `［レイヤー付きで書き出す（PSD）…］`。M22 段 6）。
 * セッションの rev・dirty・履歴・下書きは一切変えず、完了時に Finder 表示アクション付き通知を出す。
 */
export async function requestExportPsd(): Promise<void> {
  const s0 = useEditorStore.getState();
  const session = editorSession();
  if (!canStartImageAuxAction(s0, session) || s0.psdExport?.running || psdExportBusy) {
    return;
  }
  const rawTitle = (s0.item?.title ?? 'image').replace(/[\\/\0]/g, '-').trim() || 'image';
  const defaultStem = rawTitle.replace(/\.psd$/i, '') || 'image';
  psdExportBusy = true;
  let layers: EditorImageT['layers'] | null = null;
  let picked: string | null;
  try {
    layers = (await loadEditorImageT()).layers;
    picked = await pickPsdSaveLocation(layers.exportPsdTitle, defaultStem, layers.exportPsdFilter);
  } catch (error) {
    psdExportBusy = false;
    const msg = error instanceof Error ? error.message : String(error);
    notify(layers ? layers.exportPsdFailed(msg) : jaA.common.failed(msg));
    return;
  }
  if (!picked || editorSession() !== session || useEditorStore.getState().phase !== 'open') {
    psdExportBusy = false;
    return;
  }
  try {
    await whenEditorSettled();
    if (editorSession() !== session || useEditorStore.getState().phase !== 'open') {
      return;
    }
    useEditorStore.setState({ psdExport: { running: true, path: picked, cancelRequested: false } });
    const exported = await exportEditPsd(session, picked);
    if (editorSession() === session) {
      useEditorStore.setState({ psdExport: null });
    }
    notify(layers.exportPsdDone, {
      label: layers.revealInFinder,
      run: () => {
        void revealPath(exported.path).catch(() => undefined);
      },
    });
  } catch (error) {
    const cancelRequested = Boolean(useEditorStore.getState().psdExport?.cancelRequested);
    if (editorSession() === session) {
      useEditorStore.setState({ psdExport: null });
    }
    if (cancelRequested || isIpcError(error, 'Conflict')) {
      notify(layers.exportPsdCanceled);
    } else {
      notify(layers.exportPsdFailed(error instanceof Error ? error.message : String(error)));
    }
  } finally {
    psdExportBusy = false;
  }
}

// ===== 3D LUT (.cube) 読込・書き出し（M33b） =====

/** 既知のメディア拡張子だけを取り除き、`photo.2024` のような語幹は保つ。 */
function stripMediaExtension(title: string): string {
  const dot = title.lastIndexOf('.');
  if (dot <= 0) return title;
  const ext = title.slice(dot + 1).toLowerCase();
  const known = MEDIA_EXTENSIONS.some((e) => e.toLowerCase() === ext);
  return known ? title.slice(0, dot) || title : title;
}

function isSameOpenEditor(session: string): boolean {
  const s = useEditorStore.getState();
  return editorSession() === session && s.phase === 'open';
}

function canContinueLut(session: string): boolean {
  const s = useEditorStore.getState();
  return editorSession() === session && s.phase === 'open' && s.sheet === null && !s.mlBusy;
}

/** `.cube` 3D LUT を文書に添付し、`adjust.lut_3d` ノードを 1 Undo 単位で追加する（M33b）。 */
export async function requestAttachLut3d(): Promise<void> {
  const s0 = useEditorStore.getState();
  const session = editorSession();
  if (!canStartImageAuxAction(s0, session)) return;
  useEditorStore.setState({ lutBusy: true });
  let lut: EditorImageT['lut'] | null = null;
  let picked: string | null;
  try {
    lut = (await loadEditorImageT()).lut;
    picked = await pickCubeLutFile(lut.importTitle, lut.importFilter);
  } catch (error) {
    if (editorSession() === session) {
      useEditorStore.setState({ lutBusy: false });
      if (isSameOpenEditor(session)) {
        const msg = error instanceof Error ? error.message : String(error);
        notify(lut ? lut.importFailed(msg) : jaA.common.failed(msg));
      }
    }
    return;
  }
  if (!picked || !canContinueLut(session)) {
    if (editorSession() === session) useEditorStore.setState({ lutBusy: false });
    return;
  }
  try {
    await whenEditorSettled();
    if (!canContinueLut(session)) return;
    const viewport = currentEditorViewport();
    if (!viewport) {
      if (isSameOpenEditor(session)) {
        notify(lut.importFailed(lut.noViewport));
      }
      return;
    }
    // 送信前に `pushedCount` を捕捉し、読込中に並行投入された編集操作を誤って確定扱いしない
    const upto = currentEditorPushedCount();
    const result = await attachEditLut3d(session, picked, 'working', viewport);
    if (!isSameOpenEditor(session)) return;
    applyEditorExternalResult(session, result, viewport, {
      selectCreated: true,
      selectCreatedOp: 'adjust.lut_3d',
      upto,
    });
    notify(lut.importDone);
  } catch (error) {
    if (isSameOpenEditor(session)) {
      notify(lut.importFailed(error instanceof Error ? error.message : String(error)));
    }
  } finally {
    if (editorSession() === session) {
      useEditorStore.setState({ lutBusy: false });
    }
  }
}

/** 現在の確定頭を `.cube` 3D LUT として書き出す（M33b）。非対応操作があればトーストで通知する。 */
export async function requestExportLutCube(): Promise<void> {
  const s0 = useEditorStore.getState();
  const session = editorSession();
  if (!canStartImageAuxAction(s0, session)) return;
  useEditorStore.setState({ lutBusy: true });
  let lut: EditorImageT['lut'] | null = null;
  try {
    const { lut: lutT, layers } = await loadEditorImageT();
    lut = lutT;
    await whenEditorSettled();
    if (!canContinueLut(session)) return;
    const check = await checkEditLutExportable(session);
    if (!canContinueLut(session)) return;
    if (!check.exportable) {
      const { ops } = (await import('../../i18n/ja/editor/ops')).editorOps;
      const names = check.blockingOps
        .map(
          (id) =>
            (ops as Record<string, { name: string } | undefined>)[id]?.name ??
            lutT.exportBlockedReasons[id] ??
            id,
        )
        .join('・');
      notify(lutT.exportBlocked(names));
      return;
    }
    const rawTitle = (s0.item?.title ?? 'lut').replace(/[\\/\0]/g, '-').trim() || 'lut';
    const defaultStem = stripMediaExtension(rawTitle) || 'lut';
    const picked = await pickCubeExportLocation(lutT.exportTitle, defaultStem, lutT.exportFilter);
    if (!picked || !canContinueLut(session)) return;
    await whenEditorSettled();
    if (!canContinueLut(session)) return;
    const exported = await exportEditLutCube(session, picked, 33, defaultStem);
    if (!isSameOpenEditor(session)) return;
    notify(lutT.exportDone, {
      label: layers.revealInFinder,
      run: () => {
        void revealPath(exported.path).catch(() => undefined);
      },
    });
  } catch (error) {
    if (isSameOpenEditor(session)) {
      const msg = error instanceof Error ? error.message : String(error);
      notify(lut ? lut.exportFailed(msg) : jaA.common.failed(msg));
    }
  } finally {
    if (editorSession() === session) {
      useEditorStore.setState({ lutBusy: false });
    }
  }
}

// ===== ウインドウを閉じる =====

let windowGuard: (() => void) | null = null;
let windowGuardPending = false;

/** ウインドウを閉じる操作を止めるか（保存していない変更がある・エディタのシートを出している）。 */
function guardsWindow(s: EditorState): boolean {
  return hasUnsavedChanges(s) || sheetHolds(s);
}

/**
 * 保存していない変更がある間（未保存のシートを出す）と、エディタのシートを出している間（受けずにシートを残す）だけ、
 * ウインドウを閉じる操作（⌘W・閉じるボタン）を止めて `requestCloseEditor` に回す。
 */
function syncWindowGuard(): void {
  const want = guardsWindow(useEditorStore.getState());
  if (want && !windowGuard && !windowGuardPending) {
    windowGuardPending = true;
    const win = getCurrentWindow();
    win
      .onCloseRequested((event) => {
        event.preventDefault();
        void requestCloseEditor('window').then((closed) => {
          if (!closed) return;
          // 閉じる操作のハンドラーがあると Rust はウインドウを閉じないので、ハンドラーを外して壊す（アプリはウインドウがなくなると終わる）
          windowGuard?.();
          windowGuard = null;
          win
            .destroy()
            .catch((error: unknown) => console.warn('ウインドウを閉じられませんでした', error));
        });
      })
      .then(
        (unlisten) => {
          windowGuardPending = false;
          windowGuard = unlisten;
          if (!guardsWindow(useEditorStore.getState())) syncWindowGuard();
        },
        (error: unknown) => {
          windowGuardPending = false;
          console.warn('ウインドウを閉じる操作を受けられません', error);
        },
      );
  } else if (!want && windowGuard) {
    windowGuard();
    windowGuard = null;
  }
}

/** ウインドウを閉じる操作の監視を始める（Tauri の中だけ。App が 1 回呼ぶ）。戻り値で止める。 */
export function watchWindowClose(): () => void {
  if (!isTauri()) return () => undefined;
  const stop = useEditorStore.subscribe((now, before) => {
    if (
      now.status !== before.status ||
      now.save !== before.save ||
      now.phase !== before.phase ||
      now.pendingSteps !== before.pendingSteps ||
      now.sheet !== before.sheet
    ) {
      syncWindowGuard();
    }
  });
  return () => {
    stop();
    windowGuard?.();
    windowGuard = null;
  };
}
