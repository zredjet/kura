/**
 * 右パネルの操作を Rust へ送る編集操作に振り分ける（純粋な関数。docs/editing.md §12.12「まとめ方に時刻を使わない」）。
 *
 * | 操作 | 編集操作 |
 * |---|---|
 * | スライダー・ハンドルのドラッグの途中 | `preview`（履歴に入らない。前の仮の値は捨てる） |
 * | ドラッグを離した | `commitPreview{step}` |
 * | ドラッグを esc でやめた | `cancelPreview` |
 * | キーボードの矢印・数の入力・色を選ぶ部品のつまみと 16 進 | `commit{merge}`（同じ引数を続けて変える編集操作を 1 操作にまとめる） |
 * | Enter・欄を離れた・色を選ぶ部品を閉じた | `seal`（まとめを閉じる） |
 * | スイッチ・セグメント・選択・「指定する」 | `commit{step}` |
 */

import type { EditDto, EditStepDto, FormatChoice, JsonValue, OutputSpec } from '../../ipc/edit';

/** 引数の欄での操作。 */
export type ParamGesture =
  | { kind: 'drag'; value: JsonValue }
  | { kind: 'release' }
  | { kind: 'cancel' }
  | { kind: 'nudge'; value: JsonValue }
  | { kind: 'set'; value: JsonValue }
  | { kind: 'seal' };

/** 引数 1 つを替える編集操作。 */
export function setParamEdit(node: number, key: string, value: JsonValue): EditDto {
  return { type: 'setParam', node, key, value };
}

/** 引数の欄の操作を編集操作にする。 */
export function paramSteps(node: number, key: string, g: ParamGesture): EditStepDto[] {
  switch (g.kind) {
    case 'drag':
      return [{ type: 'preview', edit: setParamEdit(node, key, g.value) }];
    case 'release':
      return [{ type: 'commitPreview', mode: 'step' }];
    case 'cancel':
      return [{ type: 'cancelPreview' }];
    case 'nudge':
      return [{ type: 'commit', edit: setParamEdit(node, key, g.value), mode: 'merge' }];
    case 'set':
      return [{ type: 'commit', edit: setParamEdit(node, key, g.value), mode: 'step' }];
    case 'seal':
      return [{ type: 'seal' }];
  }
}

/**
 * 引数のいくつかを同時に替える操作（伝達の曲線の点のドラッグ。M18 段 5）：`values` を今の引数 `params` に重ねた引数の全体を
 * `setParams` で送る（送り方は `paramSteps` と同じ）。
 */
export function paramsSteps(
  node: number,
  params: { [key: string]: JsonValue },
  g: ParamGesture,
): EditStepDto[] {
  const edit = (value: JsonValue): EditDto => ({
    type: 'setParams',
    node,
    params: { ...params, ...(value as { [key: string]: JsonValue }) },
  });
  switch (g.kind) {
    case 'drag':
      return [{ type: 'preview', edit: edit(g.value) }];
    case 'nudge':
      return [{ type: 'commit', edit: edit(g.value), mode: 'merge' }];
    case 'set':
      return [{ type: 'commit', edit: edit(g.value), mode: 'step' }];
    default:
      return paramSteps(node, '', g);
  }
}

/** 1 操作で確定する。 */
export function commitStep(edit: EditDto): EditStepDto {
  return { type: 'commit', edit, mode: 'step' };
}

/** 有効・無効を替える。 */
export function enableSteps(node: number, enabled: boolean): EditStepDto[] {
  return [commitStep({ type: 'setEnabled', node, enabled })];
}

/** ノードを消す。 */
export function removeSteps(node: number): EditStepDto[] {
  return [commitStep({ type: 'removeNode', node })];
}

/** ノードを `to` 番目へ動かす（範囲の外なら編集操作はない）。 */
export function moveSteps(order: readonly number[], node: number, delta: number): EditStepDto[] {
  const from = order.indexOf(node);
  const to = from + delta;
  if (from < 0 || to < 0 || to >= order.length || to === from) return [];
  return [commitStep({ type: 'moveNode', node, to })];
}

/** ノードを指定インデックス `to` へ 1 操作で動かす（ドラッグ並べ替え用。M7）。 */
export function moveToSteps(order: readonly number[], node: number, to: number): EditStepDto[] {
  const from = order.indexOf(node);
  if (from < 0 || to < 0 || to >= order.length || to === from) return [];
  return [commitStep({ type: 'moveNode', node, to })];
}

/** ノードの引数を既定値へ 1 操作で戻す（M19 段 7）。 */
export function resetNodeSteps(node: number, params: Record<string, JsonValue>): EditStepDto[] {
  return [commitStep({ type: 'setParams', node, params })];
}

/** プリセット（レシピ）を指定位置 `at` へ 1 操作で足す（M19 段 7）。 */
export function applyPresetSteps(recipeId: number, at: number): EditStepDto[] {
  return [{ type: 'applyPreset', recipeId, at }];
}

/** ホワイトバランスのグレー点スポイトを 1 操作で送る（M19 段 7）。 */
export function whiteBalancePickSteps(
  node: number,
  frame: number,
  x: number,
  y: number,
  inNodeSpace: boolean,
): EditStepDto[] {
  return [{ type: 'whiteBalancePick', node, frame, x, y, inNodeSpace }];
}

// ===== 進行中のパラメータドラッグの統一キャンセル関数（M19 段 7） =====

/** スライダー・カーブ・レベル等の進行中ドラッグを中断する関数。 */
let activeDragCancel: (() => void) | null = null;

/** 進行中のパラメータドラッグを登録する（既に別ドラッグがあれば先に安全キャンセルする）。 */
export function registerParamDrag(cancel: () => void): void {
  if (activeDragCancel && activeDragCancel !== cancel) activeDragCancel();
  activeDragCancel = cancel;
}

/** 登録済みのドラッグ解除口を外す（自分が登録した関数だけ）。 */
export function unregisterParamDrag(cancel: () => void): void {
  if (activeDragCancel === cancel) activeDragCancel = null;
}

/** いまパラメータドラッグが進行中か（比較ホールドキーの競合防止用）。 */
export function isParamDragging(): boolean {
  return activeDragCancel !== null;
}

/**
 * パラメータドラッグの途中ならやめる（esc。仮の値を捨て、後続の release / seal を抑止する）。
 * やめたら true（`editorKeys.ts` の esc 先頭が呼ぶ）。
 */
export function cancelParamDrag(): boolean {
  const fn = activeDragCancel;
  if (!fn) return false;
  activeDragCancel = null;
  fn();
  return true;
}

/** 操作を `at` 番目に足す。 */
export function addSteps(
  at: number,
  op: string,
  v: number,
  params: Record<string, JsonValue>,
): EditStepDto[] {
  return [commitStep({ type: 'addNode', at, op, v, params })];
}

/** 出力の形式を替える（つなぐ先・量子化・展開は今のまま。出力がなければ編集操作はない）。 */
export function outputSteps(outputs: readonly OutputSpec[], format: FormatChoice): EditStepDto[] {
  const out = outputs[0];
  if (!out) return [];
  return [
    commitStep({
      type: 'setOutput',
      output: out.id,
      format,
      quantize: out.quantize ?? null,
      expand: out.expand,
    }),
  ];
}

/** 同じ形式の指定か。 */
export function sameChoice(a: FormatChoice, b: FormatChoice): boolean {
  if (a.type !== b.type) return false;
  return a.type === 'keep' || (b.type === 'to' && a.format === b.format);
}
