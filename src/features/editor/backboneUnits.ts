/**
 * 文書・レシピのメインチェーン単位（`BackboneUnit`）構造認識（M21 段 6。docs/editing.md §21.4・§21.6、docs/design.md §3.1 案 3A）。
 *
 * - Rust の `kura_engine::doc::{backbone_chain_refs, backbone_unit_refs}` および
 *   `kura_core::edit::editor::selection::{remove_node_mask, paint_node_mask}` と 1:1 で一致する規則で、
 *   出力 0 から入力 0 を辿るメインチェーン主チェーンと各代表ノードのプライベートブランチ（マスク付き調整ダイヤモンド・
 *   `mask.fill`・`mask.erase`）を 1 行の `BackboneUnit` へ集約する。
 * - `Edit::{AddNode, MoveNode}`・`Step::{ApplyPreset, ApplySelection*}` が受け取る `at` / `to` は
 *   すべてメインチェーン単位インデックス（`0..units.length`）であるため、本モジュールの `units` を単一の正本とする。
 * - 既存の単体テストモック等（`outputs` が空または `inputs` 未設定の線形文書）でも破綻せず線形単位列へフォールバックする。
 */

import { ja } from '../../i18n/ja';
import type { EditNodeDto, JsonValue, PortRef } from '../../ipc/edit';
import { changesGeometry, opName, summarizeNode } from './opsCatalog';

/** メインチェーン単位の種別。 */
export type BackboneUnitKind =
  'plain' | 'maskedAdjust' | 'maskFill' | 'maskErase' | 'selectionTransform';

/** 構造解析に必要なノード最小形状（`EditNodeDto` と `RecipeDto.graph.nodes` の双方を受理）。 */
export interface GraphNodeLike {
  id: number;
  op: string;
  v: number;
  enabled?: boolean;
  inputs?: readonly PortRef[];
  params?: JsonValue;
  log?: EditNodeDto['log'];
  meta?: { name?: string | null; locked?: boolean; role?: string | null } | null;
}

/** 構造解析に必要な出力最小形状。 */
export interface GraphOutputLike {
  from?: PortRef;
}

/** 構造解析の入力文書。 */
export interface GraphDocLike {
  order: readonly number[];
  nodes: Readonly<Record<number, GraphNodeLike | undefined>>;
  outputs?: readonly GraphOutputLike[];
}

/** 右パネル・レシピ保存・メインチェーン操作で 1 行として扱う単位。 */
export interface BackboneUnit {
  /** メインチェーン上の位置（`0..units.length - 1`）。Rust の `at` / `to` と一致する。 */
  index: number;
  /** メインチェーン代表ノード ID（`RemoveNode` / `MoveNode` / `SetEnabled` / `PaintNodeMask` / `RemoveNodeMask` / `LoadFromNode` / `edit_mask_view` の対象）。 */
  repId: number;
  /** 単位の種別。 */
  kind: BackboneUnitKind;
  /**
   * 名前・要約・主調整 UI の対象ノード ID：
   * - `maskedAdjust`：`layer.blend.inputs[1]` のプライベート調整本体ノード `op_node`
   * - その他：`repId`
   */
  primaryId: number;
  /** `layer.blend` 合成ノード ID（`maskedAdjust` のみ、それ以外は null）。 */
  blendId: number | null;
  /** マスクブランチの出口ノード ID（`maskedAdjust` は `inputs[2]`、`maskFill`/`maskErase` は `inputs[1]`。`PortRef::Input` なら null）。 */
  maskPortNodeId: number | null;
  /** マスクブランチ末尾の専用 `mask.refine` ノード ID（存在し単位内プライベート消費なら非 null）。 */
  refineId: number | null;
  /** この単位が所有する全ノード ID（`doc.order` の順。レシピ `keep` 一括トグル・問題集約・選択所属判定に使う）。 */
  memberIds: number[];
  /** この単位がマスクを持つか（`maskedAdjust` / `maskFill` / `maskErase`）。 */
  hasMask: boolean;
}

const UNIT_MERGE_OPS: ReadonlySet<string> = new Set(['layer.blend', 'mask.fill', 'mask.erase']);

function samePort(a: PortRef | undefined, b: PortRef | undefined): boolean {
  return a !== undefined && b !== undefined && a.from === b.from && a.id === b.id;
}

function asPlainUnit(index: number, id: number): BackboneUnit {
  return {
    index,
    repId: id,
    kind: 'plain',
    primaryId: id,
    blendId: null,
    maskPortNodeId: null,
    refineId: null,
    memberIds: [id],
    hasMask: false,
  };
}

/** `layer.blend` の引数が `composite == "over"` かつ `offset == (0, 0)`（調整レイヤー／マスク付き調整条件）か。 */
function isZeroOffsetOverBlend(params: JsonValue | undefined): boolean {
  if (!params || typeof params !== 'object' || Array.isArray(params)) return true;
  const obj = params as Record<string, JsonValue>;
  if (obj.composite !== undefined && obj.composite !== 'over') return false;
  const off = obj.offset;
  if (off && typeof off === 'object' && !Array.isArray(off)) {
    const o = off as Record<string, JsonValue>;
    if ((typeof o.x === 'number' && o.x !== 0) || (typeof o.y === 'number' && o.y !== 0)) {
      return false;
    }
  }
  return true;
}

/** `layer.blend` の引数が `composite == "mix"` かつ `offset == (0, 0)`（選択部分の変形外殻条件）か。 */
function isZeroOffsetMixBlend(params: JsonValue | undefined): boolean {
  if (!params || typeof params !== 'object' || Array.isArray(params)) return false;
  const obj = params as Record<string, JsonValue>;
  if (obj.composite !== 'mix') return false;
  const off = obj.offset;
  if (off && typeof off === 'object' && !Array.isArray(off)) {
    const o = off as Record<string, JsonValue>;
    if ((typeof o.x === 'number' && o.x !== 0) || (typeof o.y === 'number' && o.y !== 0)) {
      return false;
    }
  }
  return true;
}

/** 出力 0 から入力 0 を辿ってメインチェーンを抽出する（未接続モック文書では null を返して線形フォールバックする）。 */
function extractBackboneChain(doc: GraphDocLike): { source: PortRef; chain: number[] } | null {
  if (doc.order.length === 0) return { source: { from: 'input', id: 0 }, chain: [] };
  const out0 = doc.outputs?.[0]?.from;
  if (!out0 || out0.from !== 'node') return null;

  const chain: number[] = [];
  const seen = new Set<number>();
  let cur: PortRef = out0;
  for (let step = 0; step <= doc.order.length; step++) {
    if (cur.from === 'input') {
      chain.reverse();
      return { source: cur, chain };
    }
    if (seen.has(cur.id)) return null;
    const node: GraphNodeLike | undefined = doc.nodes[cur.id];
    if (!node) return null;
    const in0: PortRef | undefined = node.inputs?.[0];
    if (!in0) {
      if (node.op === 'image.blank' && (!node.inputs || node.inputs.length === 0)) {
        chain.reverse();
        return { source: { from: 'node', id: cur.id }, chain };
      }
      return null;
    }
    seen.add(cur.id);
    chain.push(cur.id);
    cur = in0;
  }
  return null;
}

/** 文書内の各ノードの参照数（他ノード入力＋出力）を数える（Rust `selection::consumer_count` 相当）。 */
function countConsumers(doc: GraphDocLike): Map<number, number> {
  const counts = new Map<number, number>();
  for (const id of doc.order) {
    const n = doc.nodes[id];
    if (!n?.inputs) continue;
    for (const p of n.inputs) {
      if (p.from === 'node') counts.set(p.id, (counts.get(p.id) ?? 0) + 1);
    }
  }
  if (doc.outputs) {
    for (const o of doc.outputs) {
      if (o.from?.from === 'node') counts.set(o.from.id, (counts.get(o.from.id) ?? 0) + 1);
    }
  }
  return counts;
}

/**
 * 文書からメインチェーン単位列（`BackboneUnit[]`）を構築する。
 *
 * - 標準のマスク付き調整ダイヤモンド・`mask.fill`・`mask.erase` はプライベートブランチごと 1 単位に集約する。
 * - 非標準の共有分岐や固定素材合成の `layer.blend` 等は無理に集約せず `'plain'` 単一単位として安全に返す。
 */
export function parseBackboneUnits(doc: GraphDocLike): BackboneUnit[] {
  if (doc.order.length === 0) return [];
  const extracted = extractBackboneChain(doc);
  if (!extracted) {
    return doc.order.map((id, index) => asPlainUnit(index, id));
  }

  const { source, chain } = extracted;
  const backboneSet = new Set<number>(chain);
  const consumers = countConsumers(doc);
  const units: BackboneUnit[] = [];

  for (let idx = 0; idx < chain.length; idx++) {
    const repId = chain[idx]!;
    const rep = doc.nodes[repId];
    if (!rep || !UNIT_MERGE_OPS.has(rep.op)) {
      units.push(asPlainUnit(idx, repId));
      continue;
    }

    const prev: PortRef = idx === 0 ? source : { from: 'node', id: chain[idx - 1]! };
    const repInputs = rep.inputs ?? [];
    const privateSet = new Set<number>();
    const stack: number[] = [];
    let validPrivate = true;

    const visitPort = (port: PortRef): boolean => {
      if (samePort(port, prev)) return true;
      if (idx > 0 && samePort(port, source)) return false;
      if (port.from === 'node') {
        if (backboneSet.has(port.id)) return false;
        if (!doc.nodes[port.id]) return false;
        if (!privateSet.has(port.id)) {
          privateSet.add(port.id);
          stack.push(port.id);
        }
      }
      return true;
    };

    for (let k = 1; k < repInputs.length; k++) {
      if (!visitPort(repInputs[k]!)) {
        validPrivate = false;
        break;
      }
    }
    while (validPrivate && stack.length > 0) {
      const curId = stack.pop()!;
      const ins = doc.nodes[curId]?.inputs ?? [];
      for (const port of ins) {
        if (!visitPort(port)) {
          validPrivate = false;
          break;
        }
      }
    }

    const memberSet = new Set<number>(privateSet);
    memberSet.add(repId);

    // プライベートブランチが単位外のノードや出力から共有参照されていないか検証（Rust `backbone_unit_refs` と同一）
    if (validPrivate && privateSet.size > 0) {
      for (const nid of doc.order) {
        if (memberSet.has(nid)) continue;
        const ins = doc.nodes[nid]?.inputs ?? [];
        if (ins.some((p) => p.from === 'node' && privateSet.has(p.id))) {
          validPrivate = false;
          break;
        }
      }
      if (validPrivate && doc.outputs) {
        for (const out of doc.outputs) {
          if (out.from?.from === 'node' && privateSet.has(out.from.id)) {
            validPrivate = false;
            break;
          }
        }
      }
    }

    if (!validPrivate) {
      units.push(asPlainUnit(idx, repId));
      continue;
    }

    const memberIds = doc.order.filter((id) => memberSet.has(id));

    const findTrailingRefine = (
      maskRef: PortRef | undefined,
    ): {
      maskPortNodeId: number | null;
      refineId: number | null;
    } => {
      if (!maskRef || maskRef.from !== 'node') {
        return { maskPortNodeId: null, refineId: null };
      }
      const mNode = doc.nodes[maskRef.id];
      const refineId =
        mNode?.op === 'mask.refine' &&
        privateSet.has(maskRef.id) &&
        (consumers.get(maskRef.id) ?? 0) === 1
          ? maskRef.id
          : null;
      return { maskPortNodeId: maskRef.id, refineId };
    };

    if (
      rep.op === 'layer.blend' &&
      repInputs.length >= 2 &&
      isZeroOffsetMixBlend(rep.params) &&
      rep.meta?.role === 'selectionTransform'
    ) {
      const transformId =
        memberIds.find((id) => privateSet.has(id) && doc.nodes[id]?.op === 'image.transform') ??
        repId;
      units.push({
        index: idx,
        repId,
        kind: 'selectionTransform',
        primaryId: transformId,
        blendId: repId,
        maskPortNodeId: null,
        refineId: null,
        memberIds,
        hasMask: false,
      });
      continue;
    }

    if (rep.op === 'layer.blend' && repInputs.length >= 2 && isZeroOffsetOverBlend(rep.params)) {
      const topRef = repInputs[1];
      const hasMask = repInputs.length >= 3;
      const maskRef = hasMask ? repInputs[2] : undefined;
      if (topRef?.from === 'node' && privateSet.has(topRef.id)) {
        const opNode = doc.nodes[topRef.id];
        const isAdjustOrFilter =
          opNode !== undefined &&
          (opNode.op.startsWith('adjust.') || opNode.op.startsWith('filter.'));
        if (
          opNode &&
          opNode.inputs !== undefined &&
          opNode.inputs.length >= 1 &&
          samePort(opNode.inputs[0], prev) &&
          opNode.inputs.slice(1).every((p) => p.from === 'input') &&
          (consumers.get(topRef.id) ?? 0) === 1 &&
          (hasMask || isAdjustOrFilter)
        ) {
          const { maskPortNodeId, refineId } = hasMask
            ? findTrailingRefine(maskRef)
            : { maskPortNodeId: null, refineId: null };
          units.push({
            index: idx,
            repId,
            kind: 'maskedAdjust',
            primaryId: topRef.id,
            blendId: repId,
            maskPortNodeId,
            refineId,
            memberIds,
            hasMask,
          });
          continue;
        }
      }
    }

    if ((rep.op === 'mask.fill' || rep.op === 'mask.erase') && repInputs.length >= 2) {
      const { maskPortNodeId, refineId } = findTrailingRefine(repInputs[1]);
      units.push({
        index: idx,
        repId,
        kind: rep.op === 'mask.fill' ? 'maskFill' : 'maskErase',
        primaryId: repId,
        blendId: null,
        maskPortNodeId,
        refineId,
        memberIds,
        hasMask: true,
      });
      continue;
    }

    // 非標準 `layer.blend`（固定素材合成等）は 1 行として安全に表示しつつ、メンバー集合は保持する
    units.push({
      index: idx,
      repId,
      kind: 'plain',
      primaryId: repId,
      blendId: null,
      maskPortNodeId: null,
      refineId: null,
      memberIds,
      hasMask: false,
    });
  }

  return units;
}

/** 任意のノード ID（代表・`op_node`・マスクブランチ内のいずれでも可）が属する `BackboneUnit` を返す。 */
export function findUnitForNode(
  units: readonly BackboneUnit[],
  nodeId: number | null | undefined,
): BackboneUnit | null {
  if (nodeId === null || nodeId === undefined) return null;
  for (const u of units) {
    if (u.repId === nodeId || u.primaryId === nodeId || u.memberIds.includes(nodeId)) {
      return u;
    }
  }
  return null;
}

/** メインチェーン代表ノード ID の並び（`Edit::MoveNode` / `moveSteps` 用）。 */
export function backboneRepIds(units: readonly BackboneUnit[]): number[] {
  return units.map((u) => u.repId);
}

/** 選択中ノードの直後（未選択なら末尾）のメインチェーン挿入位置 `at`（`0..=units.length`）を返す。 */
export function insertionBackboneIndex(
  units: readonly BackboneUnit[],
  selectedNodeId: number | null,
): number {
  const u = findUnitForNode(units, selectedNodeId);
  return u ? u.index + 1 : units.length;
}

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

/** `units` に含まれない未帰属ノード ID（非標準 DAG の共有分岐等をレシピ保存で取りこぼさないための補助）。 */
export function unclaimedNodeIds(doc: GraphDocLike, units: readonly BackboneUnit[]): number[] {
  const claimed = new Set<number>();
  for (const u of units) {
    for (const id of u.memberIds) claimed.add(id);
  }
  return doc.order.filter((id) => !claimed.has(id));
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
  if (unit.kind === 'selectionTransform') return ja.editor.selectionTransformName;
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
