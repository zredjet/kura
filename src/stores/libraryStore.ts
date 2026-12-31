import { create } from 'zustand';

import { cancelOverlay } from '../components/Overlay/overlayStore';
import { resetFontCatalog } from '../features/editor/image/fontCatalog';
import { useToolStore } from '../features/editor/image/toolStore';
import { prune } from '../features/library/selection';
import { joinClauses } from '../features/search/clauses';
import { type IdList, queryIds } from '../ipc/items';
import {
  type AppError,
  createLibrary,
  libraryInfo,
  type LibraryInfoDto,
  openLibrary,
  restoreLibrary,
} from '../ipc/library';
import { isIpcError } from '../ipc/result';
import { clearItems } from './itemCache';
import { notifyBeforeLibrarySwitch, notifyLibraryReset } from './libraryReset';
import { notify } from './noticeStore';
import { useSettingsStore } from './settingsStore';
import { useSidebarStore } from './sidebarStore';
import { settleUpgrade, watchUpgrades } from './upgradeStore';
import { useViewStore } from './viewStore';

type Status = 'loading' | 'none' | 'open';

interface LibraryState {
  status: Status;
  info: LibraryInfoDto | null;
  /**
   * ライブラリをコミット（restore / open / create）するたびに単調増加する連番。
   * 同一パスの開き直しでも必ず増えるため、`libraryPath` だけでは検知できない再オープンを捕捉できる。
   */
  sessionSeq: number;
  /** 前回のライブラリが見つからなかったときの場所。 */
  missingPath: string | null;
  /**
   * 前回のライブラリ（か `KURA_LIBRARY`）を開けなかった理由と場所（新しいバージョンの Kura のライブラリ・空き容量・
   * バックアップの失敗・新しいバージョンにできない、など。M11）。
   */
  restoreError: { path: string | null; error: AppError } | null;
  /** ライブラリの開く／作成／切り替え処理が進行中か（二重起動防止）。 */
  switching: boolean;
  /** 一覧（ID・縦横比・日付のグループ）。 */
  list: IdList | null;
  /** 一覧を読み直す。 */
  loadList: () => Promise<void>;
  /** 起動時に前回のライブラリを開く（起動の間に 1 回だけ。続けて呼ばれたら同じ 1 回を待つ）。 */
  restore: () => Promise<void>;
  /**
   * 新しいライブラリを作って開く（失敗は呼び出し側へ）。開いていたライブラリから作るのに失敗して、前のライブラリも
   * 閉じていたら、初回の画面に戻して理由と場所を `restoreError` に持つ（`followFailedSwitch`）。
   */
  create: (path: string) => Promise<void>;
  /** 既存のライブラリを開く（失敗は呼び出し側へ。開いていたライブラリから開くのに失敗したときは `create` と同じ）。 */
  open: (path: string) => Promise<void>;
  /** Welcome 画面上でメニューバー等からの切替失敗を表示するためのエラー設定。 */
  setRestoreError: (error: { path: string | null; error: AppError } | null) => void;
  /** 件数などを読み直す。 */
  refresh: () => Promise<void>;
}

/** 開いている途中の「前回のライブラリを開く」。 */
let restoring: Promise<void> | null = null;

export const useLibraryStore = create<LibraryState>((set, get) => ({
  status: 'loading',
  info: null,
  sessionSeq: 0,
  missingPath: null,
  restoreError: null,
  switching: false,
  list: null,
  loadList: async () => {
    const seq = get().sessionSeq;
    const { view, collapseUnits, filter, sort } = useViewStore.getState();
    try {
      const list = await queryIds(view, { collapseUnits, query: joinClauses(filter), sort });
      // 読んでいるあいだにライブラリを替えたか、一覧・条件・並び順を変えていたら捨てる
      if (get().sessionSeq !== seq || get().status !== 'open') {
        return;
      }
      const now = useViewStore.getState();
      if (
        now.view !== view ||
        now.collapseUnits !== collapseUnits ||
        now.filter !== filter ||
        now.sort !== sort
      ) {
        return;
      }
      set({ list });
      now.setSelection(prune(now.selection, list.ids));
    } catch (error) {
      if (get().sessionSeq !== seq || get().status !== 'open') {
        return;
      }
      if (isIpcError(error, 'NotFound')) {
        // 開いていたフォルダ・ユニット・スマートフォルダがなくなったら「すべて」に戻る
        useViewStore.getState().setView({ kind: 'all' });
        return;
      }
      if (isIpcError(error, 'Invalid') || isIpcError(error, 'InvalidQuery')) {
        // スマートフォルダの条件が壊れているときなど
        notify(error.message);
        set({ list: { ids: new Uint32Array(), aspects: new Uint16Array(), groups: [] } });
        return;
      }
      console.warn('一覧を取得できませんでした', error);
    }
  },
  restore: () => {
    // 開発時は StrictMode で effect が 2 回走る。同じライブラリを並べて 2 回開くと、DB を新しいバージョンにする前の
    // バックアップがぶつかって両方失敗する（実測）ので、開いている途中ならそれを待ち、開き終えたら何もしない
    if (restoring) {
      return restoring;
    }
    if (get().status !== 'loading') {
      return Promise.resolve();
    }
    restoring = restoreOnce(set).finally(() => {
      restoring = null;
    });
    return restoring;
  },
  create: async (path) => {
    if (get().switching) {
      return;
    }
    const switchingFromOpen = get().status === 'open';
    set({ switching: true });
    try {
      cancelOverlay();
      if (switchingFromOpen) {
        await notifyBeforeLibrarySwitch();
      }
      const info = await createLibrary(path);
      resetForLibrary();
      set((s) => ({
        status: 'open',
        info,
        sessionSeq: s.sessionSeq + 1,
        missingPath: null,
        restoreError: null,
        list: null,
      }));
    } catch (error) {
      if (switchingFromOpen) {
        await followFailedSwitch(set, path, error);
      }
      throw error;
    } finally {
      set({ switching: false });
    }
  },
  open: async (path) => {
    if (get().switching) {
      return;
    }
    const switchingFromOpen = get().status === 'open';
    set({ switching: true });
    await watchUpgrades();
    try {
      cancelOverlay();
      if (switchingFromOpen) {
        await notifyBeforeLibrarySwitch();
      }
      const info = await openLibrary(path);
      resetForLibrary();
      set((s) => ({
        status: 'open',
        info,
        sessionSeq: s.sessionSeq + 1,
        missingPath: null,
        restoreError: null,
        list: null,
      }));
    } catch (error) {
      if (switchingFromOpen) {
        await followFailedSwitch(set, path, error);
      }
      throw error;
    } finally {
      settleUpgrade();
      set({ switching: false });
    }
  },
  setRestoreError: (restoreError) => set({ restoreError }),
  refresh: async () => {
    const start = get();
    if (start.status === 'none') {
      return;
    }
    const seq = start.sessionSeq;
    const expectedPath = start.info?.path;
    const expectedSessionId = start.info?.sessionId;
    try {
      const next = await libraryInfo();
      const now = get();
      if (
        now.status === 'none' ||
        now.sessionSeq !== seq ||
        (expectedPath !== undefined &&
          (now.info?.path !== expectedPath || next.path !== expectedPath)) ||
        (expectedSessionId !== undefined && next.sessionId !== expectedSessionId)
      ) {
        return;
      }
      set({ info: next });
    } catch (error) {
      const now = get();
      if (now.status === 'none' || now.sessionSeq !== seq) {
        return;
      }
      console.warn('ライブラリの概要を読めませんでした', error);
    }
  },
}));

/** 前回のライブラリを開く（`restore` の内容）。 */
async function restoreOnce(
  set: (partial: Partial<LibraryState> | ((state: LibraryState) => Partial<LibraryState>)) => void,
): Promise<void> {
  // 開く途中で DB を新しいバージョンにするときの通知を落とさないよう、受け取りを始めてから開く
  await watchUpgrades();
  try {
    const result = await restoreLibrary();
    if (result.info) {
      const info = result.info;
      set((s) => ({
        status: 'open',
        info,
        sessionSeq: s.sessionSeq + 1,
        missingPath: null,
        restoreError: null,
      }));
    } else if (result.error) {
      set({
        status: 'none',
        info: null,
        missingPath: null,
        restoreError: { path: result.lastPath, error: result.error },
      });
    } else {
      set({ status: 'none', info: null, missingPath: result.lastPath, restoreError: null });
    }
  } catch (error) {
    console.warn('前回のライブラリを開けませんでした', error);
    set({ status: 'none', info: null, missingPath: null, restoreError: null });
  } finally {
    settleUpgrade();
  }
}

/**
 * 開いていたライブラリから別のライブラリを開く・作るのに失敗したあと、画面を Rust に合わせる。既存のライブラリへは、
 * Rust が開く先のロックを先に取り、取れなければ（ほかのアプリが開いている。`LibraryInUse`）前のライブラリを開いたまま
 * 返す。それ以外の失敗・作るときは前のライブラリを閉じてから開く（src-tauri の `AppState::replace_session`。ADR-168）
 * ので、前のライブラリも閉じている。どれも開いていなければ（`library_info` が NotFound）初回の画面に戻し、開けなかった
 * 理由と場所を出す（`restoreError` と同じカード。design.md §3.1「ライブラリの更新」）。まだ開いていればそのまま。
 */
async function followFailedSwitch(
  set: (state: Partial<LibraryState>) => void,
  path: string,
  error: unknown,
): Promise<void> {
  try {
    await libraryInfo();
    return;
  } catch (probe) {
    if (!isIpcError(probe, 'NotFound')) {
      console.warn('ライブラリが開いているかを確認できませんでした', probe);
      return;
    }
  }
  resetForLibrary();
  // 設定のシートは LibraryScreen の中にあり、初回の画面ではシートごと外れる。開いたマークを残すと、次に開いたライブラリで
  // いきなり出る（M11 の確認 F1。シートのライブラリのタブから切り替えたとき）
  useSettingsStore.getState().close();
  set({
    status: 'none',
    info: null,
    list: null,
    missingPath: null,
    restoreError: { path, error: appErrorOf(error) },
  });
}

/** 開く操作の例外を AppError の形にする（IpcError でなければ Internal）。 */
function appErrorOf(error: unknown): AppError {
  if (isIpcError(error)) {
    return { code: error.code, message: error.message };
  }
  return { code: 'Internal', message: error instanceof Error ? error.message : String(error) };
}

/** ライブラリを切り替えたときに、前のライブラリの表示・確認ダイアログ・設定シート・フォントキャッシュ・ジョブ状態を捨てる。 */
function resetForLibrary(): void {
  cancelOverlay();
  useSettingsStore.getState().close();
  clearItems();
  resetFontCatalog();
  useToolStore.getState().setTextFont(null, 0);
  useSidebarStore.getState().clear();
  notifyLibraryReset();
  useViewStore.getState().setView({ kind: 'all' });
}
