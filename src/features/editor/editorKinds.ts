/**
 * 種類ごとのエディタの表と、アイテムを開く API（M13 の段 6a）。
 *
 * - 種類ごとのモジュール（画像は `image/imageKind.ts`）は、カーネルのアダプタの作り方・画面の部品・キーをまとめて持つ。カーネル
 *   （`editorStore.ts`）はここを読まない（種類のモジュールがカーネルを読むので、輪にしない）。画面のシェル（`Editor.tsx`）とキー
 *   （`editorKeys.ts`）は、開いている種類（`useEditorStore` の `kind`）でここから部品を引く。
 * - 種類を足すときは `kindTraits.ts` の `EditorKind`・性質と、ここの表に 1 行足す（音声は M13 の段 6。開けるのは
 *   `kindTraits.ts` の `OPENABLE` にある種類だけ）。
 */

import type { ComponentType } from 'react';

import type { EditWritableFormatDto } from '../../ipc/edit';
import type { ItemSummaryDto } from '../../ipc/items';
import { audioRuntime } from '../asset/audioRuntime';
import { stopAudition } from '../asset/auditionStore';
import { AUDIO_EDITOR } from './audio/audioKind';
import type { EditorKindKeys } from './editorKeys';
import { type EditorAdapterFactory, openEditorAs } from './editorStore';
import { IMAGE_EDITOR } from './image/imageKind';
import { canEdit, EDITOR_KINDS, type EditorKind, editorKindOf } from './kindTraits';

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
  /** 右パネルの「操作」（カーネルの `OpsPanel` に、引数の欄の大きさ・出力の行を種類ごとに渡す）。 */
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

const MODULES: Readonly<Record<EditorKind, EditorKindModule>> = {
  image: IMAGE_EDITOR,
  audio: AUDIO_EDITOR,
};

/** 種類のモジュール（閉じていれば null）。 */
export function editorKindModule(kind: EditorKind | null): EditorKindModule | null {
  return kind === null ? null : MODULES[kind];
}

/** 種類のキー（閉じていれば null）。 */
export function editorKindKeys(kind: EditorKind | null): EditorKindKeys | null {
  return editorKindModule(kind)?.keys ?? null;
}

/** すべての種類のキー（押している間だけのツールを戻すとき）。 */
export function everyEditorKindKeys(): EditorKindKeys[] {
  return EDITOR_KINDS.map((kind) => MODULES[kind].keys);
}

/**
 * エディタを開く（開ける種類だけ。前のエディタは閉じる）。音声なら、開く前に素材の試聴と効果音を止める（プレーヤーは
 * 止めない。エディタで鳴らし始めたら一時停止する。シアター・⌘E からは呼び出し側が一時停止する。M13 の段 6 の G9）。
 */
export function openEditor(
  item: ItemSummaryDto,
  options: { fromDraft?: boolean; recipe?: number | null } = {},
): Promise<void> {
  const kind = editorKindOf(item);
  if (kind === null) return Promise.resolve();
  if (kind === 'audio') {
    stopAudition();
    audioRuntime().sfx.stop();
  }
  return openEditorAs(MODULES[kind].adapter, item, options);
}
