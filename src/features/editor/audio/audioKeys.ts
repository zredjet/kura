/**
 * 音声エディタのキー（design.md §6 の「音声エディタ」の列。M13 の段 6。種類によらないキーは `../editorKeys.ts`）。
 *
 * | キー | 動き |
 * |---|---|
 * | Space | 再生・止める（選択があれば選択だけ） |
 * | L | ループを試聴（もう一度で止める） |
 * | B | 聞き比べの元・編集後（すべての面） |
 * | E | スペクトログラム面で帯域選択（消しゴム）を切り替え |
 * | I・O | 今のツールの始め・終わりを再生位置（鳴っていなければカーソル）に |
 * | ← → | カーソルを 1 秒（⇧で 10 秒） |
 * | Home・End | カーソルを先頭・末尾へ |
 * | S・T・F・R | 選択・切り詰め・フェード・ループ |
 * | ↵ | 切り詰めを確定 |
 * | esc | フェード・ループのドラッグ中ならやめる → 切り詰めをやめる → 選択を外す →（カーネルが）閉じる |
 * | ⌘A | すべてを選択（編集メニューの項目も `selectAll` を通る） |
 * | ⌘0・⌘+・⌘− | 全体を表示・拡大・縮小（表示メニューの項目もこのキー。スペクトルの面のときは何もしない） |
 * | ⌘1・⌘2 | 表示を波形・スペクトルに（M17 段 5。表示メニューの項目もこのキー） |
 *
 * ↑↓・⌫・⌘Z・⌘S・⌘I はカーネルのまま。メニューが押したことにした文字のキー・Space（ライブラリ向けの T・F・L・Space の
 * 項目）は受けない。
 */

import { isReplayed } from '../../../lib/keys';
import type { EditorKindKeys } from '../editorKeys';
import { useEditorStore } from '../editorStore';
import {
  type AudioTool,
  audioFit,
  audioZoom,
  cancelTrim,
  clearBandSelection,
  clearSelection,
  cursorToEdge,
  nudgeCursor,
  selectAllAudio,
  setAudioFace,
  setSoloHeld,
  toggleAB,
  toggleLoopAudition,
  togglePlay,
  toggleSpectroTool,
  useAudioStore,
} from './audioStore';
import { cancelAudioDrag, confirmTrim, selectAudioTool, setInOut } from './audioTools';
import { spectrumKey, spectrumKeyUp } from './spectrumKeys';
import { cancelCurveDrag } from './DynamicsHeader';
import { SPECTRUM_POINTER } from './spectrumPointer';

const TOOL_KEYS: Record<string, AudioTool> = { s: 'select', t: 'trim', f: 'fade', r: 'loop' };

/** ⌘ の組み合わせ（表示・すべてを選択）。 */
function meta(e: KeyboardEvent, key: string): boolean {
  // ⌘ を押したら Q のソロをやめる（macOS の WebKit は ⌘ を押している間に離したキーの keyup を送らない。M17 段 6）
  if (useAudioStore.getState().soloHeld) setSoloHeld(false);
  if (key === '1' || e.code === 'Digit1') {
    setAudioFace('wave');
    return true;
  }
  if (key === '2' || e.code === 'Digit2') {
    setAudioFace('spectrum');
    return true;
  }
  if (key === '3' || e.code === 'Digit3') {
    setAudioFace('spectrogram');
    return true;
  }
  // スペクトルの面では波形の拡大の範囲を動かさない（押しても何もしない。スペクトログラムは波形と同じ窓で動く）
  const spectrum = useAudioStore.getState().face === 'spectrum';
  if (key === '0') {
    if (!spectrum) audioFit();
    return true;
  }
  if (key === '=' || key === '+' || key === ';') {
    if (!spectrum) audioZoom(1);
    return true;
  }
  if (key === '-') {
    if (!spectrum) audioZoom(-1);
    return true;
  }
  if ((key === 'a' || e.code === 'KeyA') && !e.shiftKey) {
    return selectAllAudio();
  }
  return false;
}

/** ⌘・⌃ のないキー。 */
function down(e: KeyboardEvent, key: string): boolean | null {
  if (useEditorStore.getState().mlBusy || useAudioStore.getState().autoTrimBusy) return true;
  // メニューが押したことにした文字のキー・Space（「タグを追加（T）」「クイックルック（Space）」など、ライブラリ向けの
  // 項目）はツール・再生に回さない（画像のエディタと同じく何も起きない。ライブラリのキーは [data-editor] で止まる）
  if (key.length === 1 && isReplayed(e)) return false;
  const s = useAudioStore.getState();
  if (key === 'Enter' && s.trim) {
    confirmTrim();
    return true;
  }
  // スペクトルの面・バンドの表の行のキー（⌥ で細かく、をカーネルへ回す前に取る。M17 段 5）
  const spectrum = spectrumKey(e, key);
  if (spectrum !== null) return spectrum;
  if (e.altKey) return null;
  if (key === ' ') {
    if (!e.repeat) togglePlay();
    return true;
  }
  const tool = TOOL_KEYS[key];
  if (tool && !e.shiftKey) {
    selectAudioTool(tool);
    return true;
  }
  switch (key) {
    case 'l':
      toggleLoopAudition();
      return true;
    case 'b':
      toggleAB();
      return true;
    case 'e':
      if (s.face === 'spectrogram' && !e.shiftKey) {
        toggleSpectroTool();
        return true;
      }
      return null;
    case 'i':
      setInOut('in');
      return true;
    case 'o':
      setInOut('out');
      return true;
    case 'ArrowLeft':
      nudgeCursor(e.shiftKey ? -10 : -1);
      return true;
    case 'ArrowRight':
      nudgeCursor(e.shiftKey ? 10 : 1);
      return true;
    case 'Home':
      cursorToEdge(false);
      return true;
    case 'End':
      cursorToEdge(true);
      return true;
    default:
      return null;
  }
}

/**
 * esc：伝達の曲線・スペクトルの面の点・フェード・ループのドラッグ中ならやめる（仮の値を捨てる）→ 切り詰めをやめる →
 * 選択を外す（どれもなければカーネルが閉じる）。
 */
function escape(): boolean {
  if (useEditorStore.getState().mlBusy || useAudioStore.getState().autoTrimBusy) return true;
  if (cancelCurveDrag()) return true;
  if (SPECTRUM_POINTER.cancel()) return true;
  if (cancelAudioDrag()) return true;
  if (useAudioStore.getState().trim) {
    cancelTrim();
    return true;
  }
  if (clearBandSelection()) return true;
  return clearSelection();
}

/** 音声エディタのキー。 */
export const AUDIO_KEYS: EditorKindKeys = {
  meta,
  down,
  escape,
  // Q を離した・窓を離れた：ソロをやめる（M17 段 6）
  up: spectrumKeyUp,
  reset: () => setSoloHeld(false),
  selectAll: selectAllAudio,
};
