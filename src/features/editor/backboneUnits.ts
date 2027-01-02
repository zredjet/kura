/**
 * 文書・レシピのメインチェーン単位（`BackboneUnit`）構造認識と UI 要約ヘルパ（M21 段 6）。
 * 純粋グラフ解析は `./backboneGraph.ts` に分離し、ここでは `opsCatalog` を使う表示・幾何判定を提供する。
 */

import { editorCore } from '../../i18n/ja/editor/core';
import type { EditNodeDto, JsonValue } from '../../ipc/edit';
import {
  type BackboneUnit,
  type BackboneUnitKind,
  backboneRepIds,
  findUnitForNode,
  type GraphDocLike,
  type GraphNodeLike,
  type GraphOutputLike,
  insertionBackboneIndex,
  parseBackboneUnits,
  unclaimedNodeIds,
} from './backboneGraph';
import { changesGeometry, opName, summarizeNode } from './opsCatalog';

export {
  type BackboneUnit,
  type BackboneUnitKind,
  backboneRepIds,
  findUnitForNode,
  type GraphDocLike,
  type GraphNodeLike,
  type GraphOutputLike,
  insertionBackboneIndex,
  parseBackboneUnits,
  unclaimedNodeIds,
};

/** メインチェーン位置 `fromIndex` 以降に有効な幾何・スプライト操作（座標系を変える操作）があるか。 */
export function hasDownstreamGeometry(
  units: readonly BackboneUnit[],
  doc: GraphDocLike,
  fromIndex: number,
): boolean {
  for (let i = Math.max(0, fromIndex); i < units.length; i++) {
    const u = units[i]!;
    const rep = doc.nodes[u.repId];
    if (!rep || rep.enabled === false) continue;
    if (u.kind === 'selectionTransform') continue;
    const primary = doc.nodes[u.primaryId];
    if (changesGeometry(rep.op) || (primary && changesGeometry(primary.op))) {
      return true;
    }
  }
  return false;
}

/** `GraphNodeLike` を `summarizeNode` へ渡せる最小の `EditNodeDto` 形状へ整える。 */
function toSummaryNode(n: GraphNodeLike): EditNodeDto {
  return {
    id: n.id,
    op: n.op,
    v: n.v,
    enabled: n.enabled ?? true,
    inputs: n.inputs ? [...n.inputs] : [],
    params: n.params ?? {},
    log: n.log ?? null,
  };
}

/** メインチェーン単位の表示名（選択部分の変形は専用名、マスク付き調整は調整本体の名前、それ以外は代表ノードの名前）。 */
export function unitDisplayName(unit: BackboneUnit, doc: GraphDocLike): string {
  if (unit.kind === 'selectionTransform') return editorCore.selectionTransformName;
  const n = doc.nodes[unit.primaryId] ?? doc.nodes[unit.repId];
  return n ? opName(n.op) : '';
}

/** メインチェーン単位の要約テキスト（マスク付き調整は調整本体の要約、不透明度 < 100% なら末尾に添える）。 */
export function unitSummary(unit: BackboneUnit, doc: GraphDocLike): string {
  const primary = doc.nodes[unit.primaryId];
  if (!primary) return '';
  const base = summarizeNode(toSummaryNode(primary));
  if (unit.kind === 'maskedAdjust' && unit.blendId !== null) {
    const blend = doc.nodes[unit.blendId];
    const params =
      blend?.params && typeof blend.params === 'object' && !Array.isArray(blend.params)
        ? (blend.params as Record<string, JsonValue>)
        : null;
    const op = typeof params?.opacity === 'number' ? params.opacity : 1;
    if (op < 0.999) {
      const pct = `${Math.round(op * 100)}%`;
      return base ? `${base} · ${pct}` : pct;
    }
  }
  return base;
}
