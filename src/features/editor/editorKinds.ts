/**
 * 種類ごとのエディタの遅延ロード表と、アイテムを開く API（M13 段 6a・Phase 3.3 遅延ロード）。
 *
 * - 種類ごとのモジュール（`image/imageKind.ts`・`audio/audioKind.ts`）は初期チャンクに含めず、
 *   `openEditor` 時に動的 import する。
 * - `openEditor` は `await import(...)` 前に `reserveEditorOpen` で同期予約（前セッション終了・
 *   `openToken` 発行・`sessionSeq`／フォーカス記録・`phase: 'opening'`）を行い、ロード完了後に予約が
 *   まだ有効な場合だけ `openEditorAs` へ進む。
 */

import { type ComponentType, useSyncExternalStore } from 'react';

import type { EditWritableFormatDto } from '../../ipc/edit';
import type { ItemSummaryDto } from '../../ipc/items';
import { audioRuntime } from '../asset/audioRuntime';
import { stopAudition } from '../asset/auditionStore';
import type { EditorKindKeys } from './editorKeys';
import {
  type EditorAdapterFactory,
  failReservedEditorOpen,
  isEditorOpenReserved,
  openEditorAs,
  registerEditorReopenHandler,
  reserveEditorOpen,
} from './editorStore';
import { canEdit, type EditorKind, editorKindOf } from './kindTraits';

export { canEdit };

/** 種類ごとの画面の部品（シェルの決まった位置に置く。どれも引数を取らず、ストアから読む）。 */
export interface EditorKindUi {
  /** 表示の面（キャンバス・波形）。舞台の先頭。 */
  Stage: ComponentType;
  /** 左端の縦ツールレール（画像エディタ。M21 案 1C）。なければ出さない。 */
  Rail?: ComponentType;
  /** キャンバス右端（右パネル左隣）にドッキングするフローティング編集パネル（画像エディタ M22 案 L4）。 */
  Floating?: ComponentType;
  /** 上部のツールのカプセル（名前と「情報」の間）。 */
  Tools: ComponentType;
  /** 上部の名前の下の一行（「64 × 64 · PNG · 未保存」）。 */
  Meta: ComponentType;
  /** 下のガラスのカプセル（開いている間だけ）。 */
  Capsule: ComponentType;
  /** 左下・右下の表示（座標・倍率など）。 */
  Status: ComponentType;
  /** 右パネルの「操作」（コアの `OpsPanel` に、引数の欄の大きさ・出力の行を種類ごとに渡す）。 */
  Ops: ComponentType;
  /**
   * レイヤー付き PSD 書き出しメニュー項目を出せるか（画像エディタの 1 枚画像のみ。M22 段 6）。
   * `null` なら出さない（レシピ編集中・複数フレーム画像・音声）。`imageKind.ts` から `editorSave.ts` へ依存しないための薄い関数。
   */
  psdExportState?: () => { tooLarge: boolean; exporting: boolean } | null;
  /**
   * 3D LUT（`.cube`）書き出しメニュー項目を出せるか（画像エディタの通常編集のみ。M33b）。
   */
  lutExportState?: () => { exporting: boolean } | null;
  /**
   * 形式を選ぶシート（保存が書けない形式で拒否されたとき。`EditorSheets.tsx`）で、選んだ形式で失うもの（音声のループ点・
   * マーカー・非可逆など）。なければ出さない。
   */
  FormatLosses?: ComponentType<{ format: EditWritableFormatDto }>;
}

/** 種類ごとのエディタ。 */
export interface EditorKindModule {
  adapter: EditorAdapterFactory;
  ui: EditorKindUi;
  keys: EditorKindKeys;
}

const loadedModules = new Map<EditorKind, EditorKindModule>();
const loadingModules = new Map<EditorKind, Promise<EditorKindModule>>();
const listeners = new Set<() => void>();

function notifyLoaded(): void {
  for (const listener of listeners) listener();
}

function subscribeLoaded(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 種類ごとのモジュールを登録する（各 `imageKind.ts` / `audioKind.ts` ロード時に呼ぶ）。 */
export function registerEditorKind(kind: EditorKind, mod: EditorKindModule): void {
  if (loadedModules.get(kind) === mod) return;
  loadedModules.set(kind, mod);
  notifyLoaded();
}

type KindLoader = (kind: EditorKind) => Promise<EditorKindModule>;
const defaultKindLoader: KindLoader = (kind) =>
  kind === 'image'
    ? import('./image/imageKind').then((m) => m.IMAGE_EDITOR)
    : import('./audio/audioKind').then((m) => m.AUDIO_EDITOR);
let kindLoader: KindLoader = defaultKindLoader;

/** 種類ごとのモジュールを動的 import で読み込む（読み込み中は重複要求を共有、失敗時は次回再試行可）。 */
export function loadEditorKind(kind: EditorKind): Promise<EditorKindModule> {
  const existing = loadedModules.get(kind);
  if (existing) return Promise.resolve(existing);
  const inflight = loadingModules.get(kind);
  if (inflight) return inflight;
  const pending = kindLoader(kind)
    .then((mod) => {
      registerEditorKind(kind, mod);
      return mod;
    })
    .finally(() => {
      if (loadingModules.get(kind) === pending) loadingModules.delete(kind);
    });
  loadingModules.set(kind, pending);
  return pending;
}

/** ロード済みの種類のモジュール（未ロードまたは閉じていれば null）。 */
export function editorKindModule(kind: EditorKind | null): EditorKindModule | null {
  return kind === null ? null : (loadedModules.get(kind) ?? null);
}

/** 種類のモジュールをリアクティブに購読する（動的 import 完了時に `<Editor />` を即再描画する）。 */
export function useEditorKindModule(kind: EditorKind | null): EditorKindModule | null {
  return useSyncExternalStore(
    subscribeLoaded,
    () => editorKindModule(kind),
    () => editorKindModule(kind),
  );
}

/** ロード済みの種類のキー（未ロードまたは閉じていれば null）。 */
export function editorKindKeys(kind: EditorKind | null): EditorKindKeys | null {
  return editorKindModule(kind)?.keys ?? null;
}

/** ロード済みのすべての種類のキー（押している間だけのツールを戻すとき。未ロード種類は読み込まない）。 */
export function everyEditorKindKeys(): EditorKindKeys[] {
  return Array.from(loadedModules.values(), (m) => m.keys);
}

/** テスト用：ロード済み種類キャッシュとローダをリセットする。 */
export function _resetEditorKindsForTest(): void {
  loadedModules.clear();
  loadingModules.clear();
  kindLoader = defaultKindLoader;
  notifyLoaded();
}

/** テスト用：種類モジュールの遅延ローダを差し替える（null で既定へ戻す）。 */
export function _setKindLoaderForTest(loader: KindLoader | null): void {
  kindLoader = loader ?? defaultKindLoader;
}

/**
 * エディタを開く（開ける種類だけ。前のエディタは閉じる）。音声なら、開く前に素材の試聴と効果音を止める（プレーヤーは
 * 止めない。エディタで鳴らし始めたら一時停止する。シアター・⌘E からは呼び出し側が一時停止する。M13 の段 6 の G9）。
 */
export function openEditor(
  item: ItemSummaryDto,
  options: { fromDraft?: boolean; recipe?: number | null; flattenLayers?: boolean } = {},
): Promise<void> {
  const kind = editorKindOf(item);
  if (kind === null) return Promise.resolve();
  if (kind === 'audio') {
    stopAudition();
    audioRuntime().sfx.stop();
  }
  const reservation = reserveEditorOpen(kind, item, options.recipe ?? null);
  const existing = loadedModules.get(kind);
  if (existing) {
    return openEditorAs(existing.adapter, item, options, reservation);
  }
  return loadEditorKind(kind).then(
    (mod) => {
      if (!isEditorOpenReserved(reservation)) return;
      return openEditorAs(mod.adapter, item, options, reservation);
    },
    (error: unknown) => {
      failReservedEditorOpen(reservation, error);
    },
  );
}

registerEditorReopenHandler((item, options) => openEditor(item, options));
