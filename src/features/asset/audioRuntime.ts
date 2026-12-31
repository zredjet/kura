/**
 * 素材の音の関数（アプリに 1 つ）：ループの試聴（Audition）と効果音の即再生（SfxPlayer）が、元のレートごとのコンテキスト
 * （ContextPool）を分け合う。コンテキストは使うときに作り、ライブラリの画面を離れるときに `closeAudio` で閉じる。
 * エディタの再生（M13）も同じコンテキストを使い、鳴らしている間は `holdAudio` で使い終えたときの片付けを止める（コンテキストごとの
 * 使用中のマークは `ContextPool.hold`）。
 */

import { pcmUrl, playUrl } from '../../ipc/media';
import { readPcmWav } from '../../lib/asset/wav';
import {
  Audition,
  browserContext,
  ContextPool,
  type ScheduledAudition,
  SfxPlayer,
} from '../../lib/assetAudio';
import { usePlayerStore } from '../player/playerStore';

/** kura:// の応答が 2xx でなかった（/pcm の 503 は混んでいる、416 は範囲の外）。 */
export class MediaHttpError extends Error {
  constructor(readonly status: number) {
    super(`HTTP ${status}`);
    this.name = 'MediaHttpError';
  }
}

async function fetchBytes(url: string): Promise<ArrayBuffer> {
  const res = await fetch(url);
  if (!res.ok) {
    throw new MediaHttpError(res.status);
  }
  return res.arrayBuffer();
}

/**
 * 試聴と同じ読み取りの長さ（フレーム）：/pcm の先頭の 1 フレームの応答の kura チャンクの total（試聴のループのシートが
 * 区間を確認するのに使う。試聴の `Audition.startProbed` と同じ取り方）。応答を読めなければ null、取れなければ失敗。
 */
export async function probeFrames(hash: string): Promise<number | null> {
  return readPcmWav(await fetchBytes(pcmUrl(hash, 0, 1)))?.info.total ?? null;
}

/** 試聴を始めたときに呼ぶもの（dev の継ぎ目の自己点検。VITE_KURA_CHECK=1 のときだけ読み込む）。 */
let seamHook: ((scheduled: ScheduledAudition) => void) | null = null;

// 通常のビルドでは import.meta.env.VITE_KURA_CHECK が undefined に置き換わり、このブランチごと消える
if (import.meta.env.VITE_KURA_CHECK === '1') {
  void import('../../dev/seamCheck').then(
    (m) => {
      seamHook = m.checkSeam;
    },
    () => undefined,
  );
}

export interface AudioRuntime {
  pool: ContextPool;
  audition: Audition;
  sfx: SfxPlayer;
}

let runtime: AudioRuntime | null = null;
let auditionStopped: () => void = () => undefined;

/** 再生の設定の音量（0〜1）。 */
function volume(): number {
  return usePlayerStore.getState().prefs.volume / 100;
}

/** 音の関数（初めて使うときに作る。コンテキストはまだ作らない）。 */
export function audioRuntime(): AudioRuntime {
  if (runtime) {
    return runtime;
  }
  const pool = new ContextPool(browserContext, 3);
  runtime = {
    pool,
    audition: new Audition({
      pool,
      fetchPcm: (hash, from, to) => fetchBytes(pcmUrl(hash, from, to)),
      volume,
      onStop: () => auditionStopped(),
      onScheduled: (scheduled) => seamHook?.(scheduled),
    }),
    sfx: new SfxPlayer({ pool, fetchAudio: (hash) => fetchBytes(playUrl(hash)), volume }),
  };
  return runtime;
}

/** 試聴が止まったとき（止めた・継ぎ目だけの試聴が終わった）に呼ぶものを決める（試聴の状態の持ち主）。 */
export function onAuditionStopped(listener: () => void): void {
  auditionStopped = listener;
}

/** 最後に鳴らしてから、使っていないコンテキストを閉じるまでの時間（効果音は 10 秒以下なので鳴り終えている）。 */
export const IDLE_CLOSE_MS = 15_000;
let idleTimer: ReturnType<typeof setTimeout> | null = null;
/** コンテキストを使っている持ち主の数（エディタの再生。`holdAudio`）。 */
let holders = 0;

/**
 * 鳴らしたことを通知する（試聴を始めた・効果音を鳴らした）。そのあと IDLE_CLOSE_MS のあいだ何も鳴らさず、試聴も
 * していなければ、コンテキストをすべて閉じる（使い終えたら閉じる。次に鳴らすときにまた作る）。`holdAudio` のマークがある間も
 * 閉じない。
 */
export function touchAudio(): void {
  if (idleTimer !== null) {
    clearTimeout(idleTimer);
  }
  idleTimer = setTimeout(() => {
    idleTimer = null;
    if (!runtime) {
      return;
    }
    if (runtime.audition.playing || holders > 0) {
      touchAudio();
      return;
    }
    runtime.pool.closeAll();
  }, IDLE_CLOSE_MS);
}

/**
 * コンテキストを使っているマークを立てる（エディタの再生が鳴らし始めたとき。戻り値で外す。外したら、そこから IDLE_CLOSE_MS で
 * 使い終えたときの片付けをする）。2 回呼んでも 1 回だけ外す。
 */
export function holdAudio(): () => void {
  holders++;
  touchAudio();
  let released = false;
  return () => {
    if (released) {
      return;
    }
    released = true;
    holders = Math.max(0, holders - 1);
    touchAudio();
  };
}

/** 音を止め、コンテキストをすべて閉じる（ライブラリの画面を離れるとき）。 */
export function closeAudio(): void {
  if (idleTimer !== null) {
    clearTimeout(idleTimer);
    idleTimer = null;
  }
  if (!runtime) {
    return;
  }
  runtime.audition.stop();
  runtime.sfx.stop();
  runtime.pool.closeAll();
}

/** テストでダミーの関数に差し替える（null で元に戻す）。 */
export function setAudioRuntimeForTest(next: AudioRuntime | null): void {
  runtime = next;
}
