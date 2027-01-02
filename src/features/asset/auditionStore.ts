/**
 * ループの試聴の状態と操作（design.md §3.1「ループの試聴」・§6 の L）。素材の欄のボタン・L のキー・メニューの
 * 「ループを試聴」が同じ関数を通す。一度に 1 つだけで、始めるとプレーヤーを一時停止し、効果音を止める。
 * クイックルック中は始めない（クイックルックは自分の `<audio>` で鳴らす。効果音の即再生と同じ条件。決定 13）。
 * 逆に、プレーヤーが鳴り始めたら（シアターの再生ボタンなど）試聴を止める（重ねない）。素材の欄が消えたら、その欄の
 * アイテムの試聴を止める（AssetSection。シアターの情報のパネルにも出るので、止める操作が画面に残らないように）。
 * 鳴らし方（本体だけのバッファを loop で回す。loopStart・loopEnd を使わない）は src/lib/assetAudio.ts の Audition。
 */

import { create } from 'zustand';

import { jaLibrary } from '../../i18n/ja/library';
import type { AssetDto } from '../../ipc/asset';
import { getAsset } from '../../ipc/asset';
import { isIpcError } from '../../ipc/result';
import { MAX_RATE, MIN_RATE } from '../../lib/asset/wav';
import { notify } from '../../stores/noticeStore';
import { useViewStore } from '../../stores/viewStore';
import { playerController } from '../player/playerActions';
import { usePlayerStore } from '../player/playerStore';
import { audioRuntime, MediaHttpError, onAuditionStopped, touchAudio } from './audioRuntime';
import { type LoopRange, settingLoopOf } from './useLoopRange';

const t = jaLibrary.asset;

export type AuditionStatus = 'idle' | 'loading' | 'playing';

interface AuditionState {
  /** 試聴しているアイテム（していなければ null）。 */
  itemId: number | null;
  status: AuditionStatus;
  /** 鳴らし方（本体を回す・継ぎ目の前後だけ）。鳴り始めるまでは null。 */
  mode: 'loop' | 'seam' | null;
  /** ［はじめから］で始めたか。 */
  fromStart: boolean;
}

const IDLE: AuditionState = { itemId: null, status: 'idle', mode: null, fromStart: false };

export const useAuditionStore = create<AuditionState>(() => IDLE);

onAuditionStopped(() => useAuditionStore.setState(IDLE));

// プレーヤーが鳴り始めたら試聴を止める（試聴を始めるときにプレーヤーを一時停止するのと対にする）
usePlayerStore.subscribe((now, before) => {
  const playing = now.active && now.snapshot.playing;
  const was = before.active && before.snapshot.playing;
  if (playing && !was && useAuditionStore.getState().status !== 'idle') {
    stopAudition();
  }
});

/** 試聴に要るもの（解析の事実と、素材の設定の試聴のループ）。 */
export interface AuditionTarget {
  itemId: number;
  hash: string;
  rate: number;
  channels: number;
  /**
   * 試聴の設定の区間（素材の設定 `loopRange`。M13）。/pcm の応答の長さに収まればファイルのループ点の代わりに回し、超えれば
   * ファイルのループ点（`Audition.startProbed`）。なければ null。
   */
  loop: LoopRange | null;
}

/**
 * 試聴できない理由（できるなら null）。音声でないもの・解析の事実（レート・チャンネル）がないもの・作れない
 * レート（3〜384kHz の外。コンテキストを元のレートで作れないので補間になる）。
 */
export function auditionBlocker(asset: AssetDto): string | null {
  if (asset.kind !== 'audio') {
    return t.auditionUnsupported;
  }
  const audio = asset.facts?.ok ? asset.facts.audio : null;
  if (!audio?.sampleRate || !audio.channels) {
    return asset.analysisState === 'failed' ? t.auditionUnsupported : t.auditionNoFacts;
  }
  if (audio.sampleRate < MIN_RATE || audio.sampleRate > MAX_RATE) {
    return t.auditionRate;
  }
  return null;
}

/** 試聴の対象（試聴できなければ null）。 */
export function auditionTarget(asset: AssetDto): AuditionTarget | null {
  const audio = asset.facts?.audio;
  if (auditionBlocker(asset) !== null || !audio?.sampleRate || !audio.channels) {
    return null;
  }
  return {
    itemId: asset.itemId,
    hash: asset.hash,
    rate: audio.sampleRate,
    channels: audio.channels,
    loop: settingLoopOf(asset),
  };
}

/** 読んだ素材の欄（L のキーで、インスペクタが読んだものをすぐ使うため。新しいものを後ろへ、16 件まで）。 */
const recent = new Map<number, AssetDto>();
const RECENT_MAX = 16;

/** 読んだ素材の欄を保持する（useAssetData が呼ぶ）。 */
export function rememberAsset(asset: AssetDto): void {
  recent.delete(asset.itemId);
  recent.set(asset.itemId, asset);
  while (recent.size > RECENT_MAX) {
    const oldest = recent.keys().next();
    if (oldest.done) break;
    recent.delete(oldest.value);
  }
}

/** 保持している素材の欄。 */
export function recentAsset(itemId: number): AssetDto | undefined {
  return recent.get(itemId);
}

/** 再生中のプレーヤーを一時停止する（試聴は明示の操作なので、ほかの音より先に立てる）。 */
function pausePlayer(): void {
  const player = usePlayerStore.getState();
  if (player.active && player.snapshot.playing) {
    playerController().pause();
  }
}

/** クイックルックを開いているか（自分の `<audio>` で鳴らしているので、試聴を重ねない）。 */
function quickLookOpen(): boolean {
  return useViewStore.getState().quickLook;
}

/**
 * 試聴できなかった理由の通知。混んでいる（/pcm の 503・Busy）・Rust の失敗（日本語の message）のほかは、HTTP の番号や
 * WebKit の英語の message を出さずに分かる言葉にする（/pcm の 404 はファイルがない、416 は範囲の外、507 は空き不足）。
 */
function failureText(error: unknown): string {
  if ((error instanceof MediaHttpError && error.status === 503) || isIpcError(error, 'Busy')) {
    return t.auditionBusy;
  }
  if (isIpcError(error)) {
    return t.auditionFailed(error.message);
  }
  if (error instanceof MediaHttpError && error.status === 404) {
    return t.auditionFailed(t.auditionMissing);
  }
  if (error instanceof MediaHttpError && error.status === 416) {
    return t.auditionFailed(t.auditionRange);
  }
  if (error instanceof MediaHttpError && error.status === 507) {
    return t.auditionFailed(t.auditionNoSpace);
  }
  console.warn('試聴できませんでした', error);
  return t.auditionFailed(t.auditionUnreadable);
}

/**
 * 試聴を始める。キー・クリックの処理の中から呼ぶ（コンテキストの resume を、取る前に呼ぶため）。
 * 長さ・ループ点は /pcm の応答（同じ読み取り）で決める（試聴の設定が長さに収まればそれ、なければファイルのループ点、
 * それもなければ全体を回す）。
 * クイックルック中は何もしない（素材の欄を読んでいる間にクイックルックを開いたときも）。
 */
export function startAudition(target: AuditionTarget, fromStart = false): void {
  if (quickLookOpen()) {
    return;
  }
  const { audition, sfx } = audioRuntime();
  audition.stop();
  sfx.stop();
  pausePlayer();
  useAuditionStore.setState({ itemId: target.itemId, status: 'loading', mode: null, fromStart });
  touchAudio();
  const isCurrent = () => {
    const s = useAuditionStore.getState();
    return s.itemId === target.itemId && s.fromStart === fromStart && s.status === 'loading';
  };
  void audition
    .startProbed(
      target.hash,
      { rate: target.rate, channels: target.channels, loop: target.loop },
      { fromStart },
    )
    .then((out) => {
      if (out.status === 'superseded' || !isCurrent()) {
        return;
      }
      if (out.status === 'playing') {
        useAuditionStore.setState({ status: 'playing', mode: out.plan.mode });
        return;
      }
      useAuditionStore.setState(IDLE);
      // ライブラリを閉じた・切り替えた中止（/pcm の 409。ADR-185）は読めなかったのではないので通知しない
      if (
        out.status === 'failed' &&
        out.error instanceof MediaHttpError &&
        out.error.status === 409
      ) {
        return;
      }
      notify(out.status === 'failed' ? failureText(out.error) : t.auditionUnsupported);
    });
}

/** 試聴を止める（していなければ何もしない）。 */
export function stopAudition(): void {
  audioRuntime().audition.stop();
  useAuditionStore.setState(IDLE);
}

/**
 * 試聴のループの設定を保存したあと（試聴のループのシート。design.md §3.1）：そのアイテムを試聴中なら、読み直した素材の欄の
 * 区間で鳴らし直す（ファイルのループ点に戻したならファイルのループ点か全体）。鳴らし方は読み終えたときのもの（継ぎ目の手前
 * から・［はじめから］）。試聴していなければ何もしない。読み終える前に止めた・ほかのアイテムへ移ったら鳴らさない。読み直せ
 * なければ、前の区間を鳴らし続けずに止める。試聴中のコンテキストは動いているので、クリックの処理の外（読み直しの応答）から始めてよい。
 */
export function restartAudition(itemId: number): void {
  const isAuditioning = () => {
    const s = useAuditionStore.getState();
    return s.status !== 'idle' && s.itemId === itemId;
  };
  if (!isAuditioning()) {
    return;
  }
  getAsset(itemId).then(
    (asset) => {
      rememberAsset(asset);
      if (!isAuditioning()) {
        return;
      }
      const target = auditionTarget(asset);
      if (target) {
        startAudition(target, useAuditionStore.getState().fromStart);
      } else {
        stopAudition();
        notify(auditionBlocker(asset) ?? t.auditionUnsupported);
      }
    },
    (error: unknown) => {
      if (isAuditioning()) {
        stopAudition();
        notify(failureText(error));
      }
    },
  );
}

/**
 * ボタン：同じアイテムを同じ鳴らし方で試聴していれば止め、そうでなければ始める（［ループを試聴］と［はじめから］）。
 */
export function toggleAudition(target: AuditionTarget, fromStart = false): void {
  const s = useAuditionStore.getState();
  if (s.status !== 'idle' && s.itemId === target.itemId && s.fromStart === fromStart) {
    stopAudition();
  } else {
    startAudition(target, fromStart);
  }
}

/**
 * L のキー・メニュー：試聴していれば止める。していなければ、選んでいる音声を継ぎ目の手前から試聴する。
 * インスペクタが読んだ素材の欄があればすぐ始め、なければ読んでから始める。扱ったら true。
 * クイックルック中は始めない（扱わない）。
 */
export function toggleAuditionKey(itemId: number | null, kind: string | undefined): boolean {
  if (useAuditionStore.getState().status !== 'idle') {
    stopAudition();
    return true;
  }
  if (itemId === null || kind !== 'audio' || quickLookOpen()) {
    return false;
  }
  const begin = (asset: AssetDto) => {
    const target = auditionTarget(asset);
    if (target) {
      startAudition(target);
    } else {
      notify(auditionBlocker(asset) ?? t.auditionUnsupported);
    }
  };
  const known = recentAsset(itemId);
  if (known) {
    begin(known);
  } else {
    getAsset(itemId).then(
      (asset) => {
        rememberAsset(asset);
        begin(asset);
      },
      (error: unknown) => notify(failureText(error)),
    );
  }
  return true;
}
