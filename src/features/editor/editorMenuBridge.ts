/**
 * ネイティブメニュー（`src/app/appMenu.ts`）およびエディタシェル（`Editor.tsx`）から
 * 画像・音声エディタストア（`imageStore`・`audioStore`・`toolStore`）への静的 import を切る同期登録ブリッジ。
 *
 * - 各エディタ種類のモジュールがロードされた瞬間にプロバイダを登録し、待機中の購読者へ即座に同期通知する。
 * - 未ロード時は安全な既定値（音声面 `'wave'`、画像選択履歴なし、ML 非実行中、定規非表示）を返す。
 */

import { useSyncExternalStore } from 'react';

import type { EditSourceDto } from '../../ipc/edit';

/** 音声エディタの舞台の面（文書に入らない。開くと毎回波形から。M17 段 5・8）。 */
export const AUDIO_FACES = ['wave', 'spectrum', 'spectrogram'] as const;
export type AudioFace = (typeof AUDIO_FACES)[number];

export interface AudioMenuProvider {
  getFace: () => AudioFace;
  subscribeFace: (listener: () => void) => () => void;
}

export interface ImageSelectionHistory {
  canUndo: boolean;
  canRedo: boolean;
  unifiedCanUndo: boolean;
  unifiedCanRedo: boolean;
}

export interface ImageMenuProvider {
  isMultiFrame: (source: Pick<EditSourceDto, 'kind'> | null) => boolean;
  getSelectionHistory: () => ImageSelectionHistory | null;
  isMlBusy: () => boolean;
  canRemoveBackground: () => boolean;
  runRemoveBackground: () => Promise<void>;
  subscribeSelection: (listener: () => void) => () => void;
  subscribeLayerMenu: (listener: () => void) => () => void;
}

export interface ImageRulersProvider {
  getRulersVisible: () => boolean;
  subscribeRulersVisible: (listener: () => void) => () => void;
}

let audioProvider: AudioMenuProvider | null = null;
let audioProviderUnsub: (() => void) | null = null;
const audioFaceListeners = new Set<() => void>();

let imageProvider: ImageMenuProvider | null = null;
let imageSelectionUnsub: (() => void) | null = null;
let imageLayerMenuUnsub: (() => void) | null = null;
const imageSelectionListeners = new Set<() => void>();
const imageLayerMenuListeners = new Set<() => void>();

let rulersProvider: ImageRulersProvider | null = null;
let rulersUnsub: (() => void) | null = null;
const rulersListeners = new Set<() => void>();

/** 音声エディタストアのメニュー連携を登録する（`audioStore.ts` ロード時に呼ぶ）。 */
export function registerAudioMenuProvider(next: AudioMenuProvider): void {
  audioProviderUnsub?.();
  audioProvider = next;
  audioProviderUnsub = next.subscribeFace(() => {
    for (const listener of audioFaceListeners) listener();
  });
  for (const listener of audioFaceListeners) listener();
}

/** 現在の音声エディタの面（未ロード時は `'wave'`）。 */
export function getAudioFace(): AudioFace {
  return audioProvider ? audioProvider.getFace() : 'wave';
}

/** 音声エディタの面変化を購読する（プロバイダ未登録でも受け付け、登録後に自動接続する）。 */
export function subscribeAudioFace(listener: () => void): () => void {
  audioFaceListeners.add(listener);
  return () => {
    audioFaceListeners.delete(listener);
  };
}

/** 画像エディタストアのメニュー連携を登録する（`imageStore.ts` ロード時に呼ぶ）。 */
export function registerImageMenuProvider(next: ImageMenuProvider): void {
  imageSelectionUnsub?.();
  imageLayerMenuUnsub?.();
  imageProvider = next;
  imageSelectionUnsub = next.subscribeSelection(() => {
    for (const listener of imageSelectionListeners) listener();
  });
  imageLayerMenuUnsub = next.subscribeLayerMenu(() => {
    for (const listener of imageLayerMenuListeners) listener();
  });
  for (const listener of imageSelectionListeners) listener();
  for (const listener of imageLayerMenuListeners) listener();
}

/** 複数フレーム画像か（未ロード時は `source.kind === 'frames'` で判定）。 */
export function isImageMultiFrame(source: Pick<EditSourceDto, 'kind'> | null): boolean {
  if (imageProvider) return imageProvider.isMultiFrame(source);
  return source?.kind === 'frames';
}

/** 画像エディタの選択範囲履歴状態（未ロード時は null）。 */
export function getImageSelectionHistory(): ImageSelectionHistory | null {
  return imageProvider ? imageProvider.getSelectionHistory() : null;
}

/** 画像エディタ側の ML 処理が実行中か。 */
export function isImageMlBusy(): boolean {
  return imageProvider ? imageProvider.isMlBusy() : false;
}

/** 現在の対象レイヤーに対して ML 背景削除を実行できるか。 */
export function canRemoveImageBackground(): boolean {
  return imageProvider ? imageProvider.canRemoveBackground() : false;
}

/** 現在の対象レイヤーに対して ML 背景削除を実行する。 */
export function runImageRemoveBackground(): Promise<void> {
  return imageProvider ? imageProvider.runRemoveBackground() : Promise.resolve();
}

/** 画像選択範囲履歴の変化を購読する。 */
export function subscribeImageSelection(listener: () => void): () => void {
  imageSelectionListeners.add(listener);
  return () => {
    imageSelectionListeners.delete(listener);
  };
}

/** 画像レイヤーメニュー状態の変動を購読する。 */
export function subscribeImageLayerMenu(listener: () => void): () => void {
  imageLayerMenuListeners.add(listener);
  return () => {
    imageLayerMenuListeners.delete(listener);
  };
}

/** 画像エディタの定規表示状態プロバイダを登録する（`toolStore.ts` ロード時に呼ぶ）。 */
export function registerImageRulersProvider(next: ImageRulersProvider): void {
  rulersUnsub?.();
  rulersProvider = next;
  rulersUnsub = next.subscribeRulersVisible(() => {
    for (const listener of rulersListeners) listener();
  });
  for (const listener of rulersListeners) listener();
}

function subscribeRulers(listener: () => void): () => void {
  rulersListeners.add(listener);
  return () => {
    rulersListeners.delete(listener);
  };
}

function readRulersVisible(): boolean {
  return rulersProvider ? rulersProvider.getRulersVisible() : false;
}

/** 画像エディタの定規表示状態（未ロード時は false、`toolStore` ロード後は即追従）。 */
export function useImageRulersVisible(): boolean {
  return useSyncExternalStore(subscribeRulers, readRulersVisible, readRulersVisible);
}
