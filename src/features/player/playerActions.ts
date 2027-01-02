import { jaLibrary } from '../../i18n/ja/library';
import { getItems } from '../../ipc/items';
import { playUrl } from '../../ipc/media';
import {
  getPlayerPrefs,
  openExternal,
  type PlayerPrefsDto,
  playQueue,
  type PlayRequestDto,
  type PlaySourceDto,
  reportPlayback,
  requestProxies,
  setPlayerPrefs,
} from '../../ipc/player';
import { savePlayState, updatePlaylist } from '../../ipc/playlists';
import { type FrameWatch, watchFrames } from '../../lib/frameProbe';
import { DEFAULT_FRAME_MS } from '../../lib/frameRate';
import type { SeekTarget } from '../../lib/seekKeys';
import { onBeforeLibrarySwitch, onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';
import { notify } from '../../stores/noticeStore';
import { bumpRevision } from '../../stores/revisionStore';
import { useSidebarStore } from '../../stores/sidebarStore';
import { PlaybackController } from './engine/PlaybackController';
import { type PlayerSnapshot, type Queue, realClock, type RepeatMode } from './engine/types';
import { TheaterLazy } from './TheaterLazy';
import { usePlayerStore } from './playerStore';
import { getCurrentWindow } from '@tauri-apps/api/window';

/** 設定（音量など）を保存するまで待つ時間。 */
const SAVE_DELAY_MS = 500;
/** 先に decode した画像を持っておく数。 */
const KEEP_IMAGES = 4;
/** 再開の位置を保存する間隔（再生中）。 */
const STATE_SAVE_MS = 5000;

let instance: PlaybackController | null = null;
let activeSessionId: number | null = null;
const decoded: HTMLImageElement[] = [];

/** 再生のコントローラ（アプリに 1 つ）。 */
export function playerController(): PlaybackController {
  if (instance) {
    return instance;
  }
  const controller = new PlaybackController({
    clock: realClock,
    createMedia: (kind) => document.createElement(kind),
    fetchItems: getItems,
    report: (report, sessionId) => reportPlayback(report, sessionId),
    requestProxies,
    // 作り直したプロキシは別の URL にして、前の失敗を読み直さないようにする
    playUrl: (hash, attempt) => (attempt > 0 ? `${playUrl(hash)}?a=${attempt}` : playUrl(hash)),
    preloadImage: (url) => {
      const img = new Image();
      img.src = url;
      img.decode().catch(() => undefined);
      decoded.push(img);
      decoded.splice(0, Math.max(0, decoded.length - KEEP_IMAGES));
    },
  });
  controller.subscribe((snapshot) => {
    usePlayerStore.setState({ snapshot });
    void keepPlayState(snapshot);
  });
  controller.onRecorded((itemId) => usePlayerStore.getState().addHistory(itemId));
  controller.onWrap(() => void wrapAround());
  applyPrefs(controller, usePlayerStore.getState().prefs);
  instance = controller;
  return controller;
}

let frames: { el: HTMLVideoElement; watch: FrameWatch } | null = null;

/**
 * シアターの `<video>` のコマを監視する（コマ送りのキーの 1 コマの長さ。ADR-230）。`Stage` が `<video>` を置いた・外した
 * ときに呼ぶ。シアターは 1 つの `<video>` を使い回すので、ファイルが替わったら集め直す（`watchFrames`）。
 */
export function watchTheaterFrames(el: HTMLVideoElement | null): void {
  if (frames?.el === el) {
    return;
  }
  frames?.watch.stop();
  frames = el ? { el, watch: watchFrames(el) } : null;
}

/**
 * シアターのシークのキーを適用する先（ADR-230）。位置は要素から読み、先は `applySeekAction` が収めて渡すので、
 * コントローラの余白は付けない。1 コマは動画のときだけ（分からなければ 1/30 秒）、ほかは 0.1 秒の送り。
 */
export function theaterSeekTarget(): SeekTarget {
  const controller = playerController();
  return {
    positionMs: () => controller.currentMs(),
    endMs: () => controller.endMs(),
    seek: (ms) => controller.seek(ms, 0),
    pause: () => controller.pause(),
    togglePlay: () => controller.togglePlay(),
    frameMs: () =>
      usePlayerStore.getState().snapshot.kind === 'video'
        ? (frames?.watch.frameMs() ?? DEFAULT_FRAME_MS)
        : null,
  };
}

/** 再生の設定を反映する。プレイリストを再生しているときは、画像の間の音楽はプレイリストの設定。 */
function applyPrefs(controller: PlaybackController, prefs: PlayerPrefsDto): void {
  const playlist = usePlayerStore.getState().queue?.playlist ?? null;
  controller.setVolume(prefs.volume / 100);
  controller.setPrefs({
    throughImages: playlist ? playlist.bgmThroughImages : prefs.bgmThroughImages,
    loop: prefs.bgmLoop,
    imageMs: prefs.imageDurationMs,
  });
}

function fail(error: unknown): void {
  notify(error instanceof Error ? error.message : String(error));
}

/** キューのシャッフル（プレイリストはその設定、その場のキューは今の状態）。 */
function isShuffled(queue: Queue | null): boolean {
  return queue?.playlist ? queue.playlist.shuffle : usePlayerStore.getState().shuffle;
}

/**
 * 再生を始める。`title` はシアターの見出し。
 * プレイリストはその設定どおり（`request.resume` なら続きから）、選択はそのまま、一覧はシャッフルして。
 */
export async function startPlayback(
  source: PlaySourceDto,
  title: string,
  request: Partial<PlayRequestDto> = {},
): Promise<void> {
  if (useLibraryStore.getState().switching) {
    return;
  }
  const sessionId = useLibraryStore.getState().info?.sessionId ?? null;
  // シアターを遅延ロードしている場合、キュー取得と並列にチャンクを先読みしておく
  void TheaterLazy.preload();
  try {
    const queue = await playQueue(source, request);
    if (
      useLibraryStore.getState().switching ||
      (sessionId !== null && useLibraryStore.getState().info?.sessionId !== sessionId)
    ) {
      return;
    }
    if (queue.itemIds.length === 0) {
      notify(jaLibrary.player.nothingToPlay);
      return;
    }
    const controller = playerController();
    const shuffle = request.shuffle ?? source.kind === 'view';
    activeSessionId = sessionId;
    usePlayerStore.getState().open(queue, queue.playlist?.name ?? title, source, shuffle);
    controller.resetImageOverride();
    controller.setRepeat((queue.playlist?.repeatMode as RepeatMode | undefined) ?? 'off');
    applyPrefs(controller, usePlayerStore.getState().prefs);
    controller.start(queue, queue.startIndex, queue.startPositionMs, sessionId);
    lastSaved = { index: -1, at: 0 };
  } catch (error) {
    fail(error);
  }
}

/** 選択（並び順のまま）を再生する。 */
export function playEntries(entries: number[], title: string): Promise<void> {
  if (entries.length === 0) {
    return Promise.resolve();
  }
  return startPlayback({ kind: 'selection', entries }, title);
}

/** 今のキューを作り直す：シャッフルの切り替え（S）・並べ直す。今のアイテム（のユニット）を先頭にする。 */
export async function rebuildQueue(change: { shuffle?: boolean; reseed?: boolean }): Promise<void> {
  if (useLibraryStore.getState().switching) {
    return;
  }
  const { source, queue, snapshot } = usePlayerStore.getState();
  if (!source || !queue || !instance) {
    return;
  }
  const sessionId = activeSessionId ?? useLibraryStore.getState().info?.sessionId ?? null;
  const shuffle = change.shuffle ?? isShuffled(queue);
  try {
    const next = await playQueue(source, {
      // その場のキューは毎回シャッフルを指定する（プレイリストは切り替えたときだけ）
      shuffle: queue.playlist ? (change.shuffle ?? null) : shuffle,
      reseed: change.reseed ?? false,
      startItem: snapshot.itemId,
    });
    if (
      useLibraryStore.getState().switching ||
      !instance ||
      !usePlayerStore.getState().active ||
      (sessionId !== null && useLibraryStore.getState().info?.sessionId !== sessionId)
    ) {
      return;
    }
    if (next.itemIds.length === 0) {
      return;
    }
    activeSessionId = sessionId;
    usePlayerStore.getState().replaceQueue(next, shuffle);
    instance.start(
      next,
      next.startIndex,
      change.shuffle === undefined ? 0 : snapshot.positionMs,
      sessionId,
    );
    if (next.playlist) {
      // プレイリストのシャッフル・シードが変わったので、開いている画面を読み直す
      bumpRevision();
    }
  } catch (error) {
    fail(error);
  }
}

/** 全体を繰り返すとき、キューの終わりで：シャッフルでシードを固定していなければ新しいシードで作り直す（§5.2）。 */
async function wrapAround(): Promise<void> {
  if (useLibraryStore.getState().switching) {
    return;
  }
  const { source, queue } = usePlayerStore.getState();
  if (!source || !queue || !instance) {
    return;
  }
  const sessionId = activeSessionId ?? useLibraryStore.getState().info?.sessionId ?? null;
  const reseed = isShuffled(queue) && !queue.playlist?.seedLocked;
  if (!reseed) {
    instance.start(queue, 0, 0, sessionId);
    return;
  }
  try {
    const next = await playQueue(source, {
      reseed: true,
      shuffle: queue.playlist ? null : true,
    });
    if (
      useLibraryStore.getState().switching ||
      !instance ||
      !usePlayerStore.getState().active ||
      (sessionId !== null && useLibraryStore.getState().info?.sessionId !== sessionId)
    ) {
      return;
    }
    activeSessionId = sessionId;
    usePlayerStore.getState().replaceQueue(next, true);
    instance.start(next, 0, 0, sessionId);
  } catch (error) {
    fail(error);
  }
}

/** シャッフルを切り替える（今のアイテムを先頭に作り直す。§6.3 の S）。 */
export function toggleShuffle(): Promise<void> {
  return rebuildQueue({ shuffle: !isShuffled(usePlayerStore.getState().queue) });
}

/** 繰り返しを次へ（オフ → 全体 → 1 曲）。プレイリストならその設定も変える。 */
export function cycleRepeat(): void {
  const { snapshot, queue } = usePlayerStore.getState();
  const order: RepeatMode[] = ['off', 'all', 'one'];
  const next = order[(order.indexOf(snapshot.repeat) + 1) % order.length] ?? 'off';
  instance?.setRepeat(next);
  if (queue?.playlist) {
    usePlayerStore
      .getState()
      .replaceQueue(
        { ...queue, playlist: { ...queue.playlist, repeatMode: next } },
        isShuffled(queue),
      );
    updatePlaylist(queue.playlist.id, { repeatMode: next }).then(bumpRevision, fail);
  }
}

/** 再生しているプレイリストの設定を変える（画像の間の音楽・同じ種類を続けない）。 */
export function updatePlayingPlaylist(patch: {
  bgmThroughImages?: boolean;
  maxSameKindRun?: number;
}): void {
  const queue = usePlayerStore.getState().queue;
  if (!queue?.playlist) {
    return;
  }
  const playlist = { ...queue.playlist, ...patch };
  usePlayerStore.getState().replaceQueue({ ...queue, playlist }, isShuffled(queue));
  if (instance) {
    applyPrefs(instance, usePlayerStore.getState().prefs);
  }
  updatePlaylist(queue.playlist.id, patch).then(bumpRevision, fail);
}

// ===== 再開の位置（docs/playlists.md §6.5） =====

let lastSaved = { index: -1, at: 0 };

/**
 * プレイリストを再生しているあいだ、スロットが変わったときと 5 秒ごとに位置を保存する。終わりまで再生したら消す。
 * `force` なら間隔に関係なく保存する（閉じるとき）。保存したときはその完了を返す。
 */
function keepPlayState(
  snapshot: PlayerSnapshot,
  force = false,
  sessionId: number | null = activeSessionId,
): Promise<unknown> | undefined {
  const queue = usePlayerStore.getState().queue;
  const playlistId = queue?.playlist?.id;
  if (!queue || playlistId === undefined || snapshot.itemId === null) {
    return undefined;
  }
  if (snapshot.phase === 'ended') {
    if (lastSaved.index === -2 && !force) {
      return undefined;
    }
    lastSaved = { index: -2, at: Date.now() };
    return savePlayState(playlistId, null, sessionId).catch(() => undefined);
  }
  const now = Date.now();
  const changed = snapshot.index !== lastSaved.index;
  if (!force && !changed && (!snapshot.playing || now - lastSaved.at < STATE_SAVE_MS)) {
    return undefined;
  }
  lastSaved = { index: snapshot.index, at: now };
  return savePlayState(
    playlistId,
    {
      seed: queue.seed,
      slotIndex: snapshot.index,
      itemId: snapshot.itemId,
      positionMs: Math.round(snapshot.positionMs),
    },
    sessionId,
  ).catch(() => undefined);
}

/** 再生を終える（プレイリストなら今の位置を保存しておく）。 */
export function closePlayer(): void {
  const sessionId = activeSessionId;
  const saved = instance ? keepPlayState(instance.snapshot(), true, sessionId) : undefined;
  instance?.close();
  activeSessionId = null;
  usePlayerStore.getState().close();
  // 保存が済んでから、サイドバーの件数・プレイリストの「続きから」を読み直す
  void Promise.resolve(saved).then(() => {
    if (sessionId !== null && useLibraryStore.getState().info?.sessionId !== sessionId) {
      return;
    }
    bumpRevision();
    void useSidebarStore.getState().load();
  });
}

// ライブラリ切替前（Rust が旧ライブラリのままの間）に旧ライブラリの再生位置・履歴をフラッシュして安全停止する
onBeforeLibrarySwitch(async () => {
  const sessionId = activeSessionId ?? useLibraryStore.getState().info?.sessionId ?? null;
  const tasks: Promise<unknown>[] = [];
  if (instance) {
    const saved = keepPlayState(instance.snapshot(), true, sessionId);
    if (saved) {
      tasks.push(saved);
    }
    tasks.push(instance.flushAndClose());
  }
  await Promise.all(tasks);
  instance?.resetForLibrary();
  decoded.length = 0;
  activeSessionId = null;
  lastSaved = { index: -1, at: 0 };
  usePlayerStore.getState().close();
});

// ライブラリ切替後・切替失敗フォールバック時は再生記録を送らず、セッション固有キャッシュを完全破棄して閉じる
onLibraryReset(() => {
  instance?.resetForLibrary();
  decoded.length = 0;
  activeSessionId = null;
  lastSaved = { index: -1, at: 0 };
  usePlayerStore.getState().close();
});

/** 今のアイテムを外部プレイヤーで開く。 */
export async function openCurrentExternally(): Promise<void> {
  const { itemId } = usePlayerStore.getState().snapshot;
  const item = itemId !== null ? instance?.item(itemId) : undefined;
  if (!item) {
    return;
  }
  try {
    instance?.pause();
    const app = await openExternal(item.hash);
    notify(
      jaLibrary.player.openedIn(app === 'mpv' ? jaLibrary.player.mpv : jaLibrary.player.quickTime),
    );
  } catch (error) {
    notify(error instanceof Error ? error.message : String(error));
  }
}

/** 保存してある再生の設定を読む。 */
export async function loadPlayerPrefs(): Promise<void> {
  try {
    const prefs = await getPlayerPrefs();
    usePlayerStore.getState().setPrefs(prefs);
    if (instance) {
      applyPrefs(instance, prefs);
    }
  } catch (error) {
    console.warn('再生の設定を読めませんでした', error);
  }
}

let saveTimer: ReturnType<typeof setTimeout> | null = null;

/** 再生の設定を変える（すぐ反映し、少し待ってから保存する）。 */
export function updatePlayerPrefs(patch: Partial<PlayerPrefsDto>): void {
  const prefs = { ...usePlayerStore.getState().prefs, ...patch };
  usePlayerStore.getState().setPrefs(prefs);
  if (instance) {
    applyPrefs(instance, prefs);
  }
  if (saveTimer !== null) {
    clearTimeout(saveTimer);
  }
  saveTimer = setTimeout(() => {
    saveTimer = null;
    setPlayerPrefs(usePlayerStore.getState().prefs).catch((error: unknown) =>
      console.warn('再生の設定を保存できませんでした', error),
    );
  }, SAVE_DELAY_MS);
}

/**
 * ウインドウのフルスクリーンを監視する（シアターのボタン・F・緑のボタン・メニューのどれで変えても）。
 * 入ったらシアターの右のパネルを閉じ、出たら戻す（ADR-128）。戻り値で止める。
 */
export function watchFullscreen(): () => void {
  const win = getCurrentWindow();
  let stopped = false;
  let unlisten: (() => void) | null = null;
  const sync = () => {
    win.isFullscreen().then(
      (on) => usePlayerStore.getState().setFullscreen(on),
      () => undefined,
    );
  };
  sync();
  win
    .onResized(sync)
    .then((stop) => {
      if (stopped) {
        stop();
      } else {
        unlisten = stop;
      }
    })
    .catch((error: unknown) => console.warn('ウインドウの大きさを監視できませんでした', error));
  return () => {
    stopped = true;
    unlisten?.();
  };
}

/** フルスクリーンを切り替える（シアターのボタン・F）。 */
export function toggleFullscreen(): void {
  const on = !usePlayerStore.getState().fullscreen;
  getCurrentWindow()
    .setFullscreen(on)
    .catch((error: unknown) => notify(error instanceof Error ? error.message : String(error)));
}
