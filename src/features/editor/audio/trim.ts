/**
 * 切り詰めのツールの流れの純粋な部分（M13 の段 6。設計 §2.6。画像の切り抜き `image/imageStore.ts` と同じ形）。
 *
 * - 対象：選んだ切り詰めか、最後の切り詰めか、なければ新しく足す枠。
 * - 有効なノードなら、そのノードを仮に無効にして（`preview setEnabled false`）入力を表示し、その表示の
 *   `nodes[].marks.trim`（このノードを外して入力を出しているときの位置）に枠を出す（アダプタが仮の結果で読む）。外す前の
 *   マーカーでは決めない（後ろに end: null の切り詰めがあると、外す前の計画では写像できず、外した計画では写像できることがある。Rust の
 *   切り詰めの下流の写像も対象を外した計画の連鎖）。外した表示のマーカーが null（後ろの操作で写像できない）なら、枠は出さずに
 *   引数パネルで直すよう通知する。外してあるノードは今の表示のマーカーで決める。
 * - ↵ で `[cancelPreview, handle{trim, node, step}]`（仮の値を捨ててから 1 操作）、esc・ほかのツール・ほかの編集操作でやめる。
 *   新しく足す枠が全体のままなら何も足さない。
 */

import type { EditAudioNodeDto, EditStepDto } from '../../../ipc/edit';
import type { EditorDoc } from '../editorStore';
import type { AudioTrim } from './audioStore';
import { handleStep, targetNode, trimHandle, viewNode } from './handles';

/** 切り詰めを始めるときの決め方。 */
export type TrimStart =
  /** 枠を出す（`preview` なら、そのノードを仮に無効にする編集操作を先に送る）。 */
  | { kind: 'frame'; trim: AudioTrim; preview: EditStepDto | null }
  /** 後ろの操作で時間が写像できない：このノードを選んで引数パネルで直す。 */
  | { kind: 'params'; node: number };

/** 切り詰めを始める（純粋な関数）。`frames` は今の出力の長さ。 */
export function beginTrim(
  doc: EditorDoc,
  selected: number | null,
  nodes: readonly EditAudioNodeDto[],
  frames: number,
): TrimStart {
  const node = targetNode(doc, selected, 'audio.trim');
  if (node === null) {
    return {
      kind: 'frame',
      trim: { node: null, start: 0, end: frames, bounds: frames, previewed: false },
      preview: null,
    };
  }
  if (doc.nodes[node]?.enabled ?? false) {
    // 有効なノードは、仮に無効にした結果（入力）が届いてから、その表示のマーカーで枠と長さを決める（`trimFrameOf`）
    return {
      kind: 'frame',
      trim: { node, start: 0, end: frames, bounds: null, previewed: true },
      preview: { type: 'preview', edit: { type: 'setEnabled', node, enabled: false } },
    };
  }
  const marks = viewNode(nodes, node)?.marks;
  if (!marks || marks.type !== 'trim') return { kind: 'params', node };
  return {
    kind: 'frame',
    trim: { node, start: marks.start, end: marks.end, bounds: frames, previewed: false },
    preview: null,
  };
}

/**
 * 仮に無効にした表示（入力）が届いたときの枠（純粋な関数）：その表示のマーカーの位置で、長さ `frames` に収める。マーカーが null
 * （後ろの操作で写像できない）なら null。
 */
export function trimFrameOf(
  trim: AudioTrim,
  nodes: readonly EditAudioNodeDto[],
  frames: number,
): AudioTrim | null {
  const marks = trim.node === null ? null : viewNode(nodes, trim.node)?.marks;
  const base = trim.node === null ? trim : marks?.type === 'trim' ? marks : null;
  if (!base) return null;
  const start = Math.min(Math.max(0, base.start), Math.max(0, frames - 1));
  const end = Math.min(frames, Math.max(start + 1, base.end));
  return { ...trim, bounds: frames, start, end };
}

/** 枠を収める（`[0, bounds]` の中で、長さ 1 以上の整数）。 */
export function clampTrim(
  start: number,
  end: number,
  bounds: number,
): { start: number; end: number } {
  const b = Math.max(1, Math.round(bounds));
  const s = Math.min(b - 1, Math.max(0, Math.round(start)));
  const e = Math.min(b, Math.max(s + 1, Math.round(end)));
  return { start: s, end: e };
}

/**
 * ↵ で送る編集操作（仮の値を捨てる `cancelPreview` は呼び出し側が先に付ける）。新しく足す枠が全体のままなら空。`create` は足すか。
 */
export function confirmTrimSteps(trim: AudioTrim): { steps: EditStepDto[]; create: boolean } {
  if (trim.bounds === null) return { steps: [], create: false };
  if (trim.node === null && trim.start === 0 && trim.end === trim.bounds) {
    return { steps: [], create: false };
  }
  return {
    steps: [handleStep(trimHandle({ start: trim.start, end: trim.end }), trim.node, 'step')],
    create: trim.node === null,
  };
}
