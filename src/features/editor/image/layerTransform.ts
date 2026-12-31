/**
 * レイヤー座標系・描画ルーティング判定・移動／軸平行拡大縮小の純粋計算（M22 段 5）。
 *
 * Rust 側の `kura-core/src/edit/editor/layers/{tree,ops}.rs` と 1:1 で一致する規則：
 * - 累積オフセット加算と `resizeNode` 禁止判定は `chain.type === 'group'` で属する祖先 `isolatedGroup` のみ
 *   （`chain.type === 'clip'` でぶら下がるクリップ子は基底 `isolatedGroup` の内側座標系ではないため絶対に加算・誤拒否しない）。
 * - `passThroughGroup` は配下の可視な移動可能子孫（`pixel`/`image`/`isolatedGroup` およびクリップ子）の合併矩形で
 *   移動のみ許可する（8 リサイズハンドルなし）。
 * - 軸平行拡大縮小は 1..=30,000 px の整数へ収め、比率ロックは既定 ON・ドラッグ中の ⇧ で一時反転・⌥ で中心基準。
 */

import type {
  EditLayerSummaryDto,
  EditLayerTreeDto,
  EditPaintTargetDto,
  EditPointDto,
} from '../../../ipc/edit';
import { findUnitForNode, hasDownstreamGeometry, parseBackboneUnits } from '../backboneUnits';
import type { EditorDoc } from '../editorStore';
import { changesGeometry } from '../opsCatalog';
import type { Rect } from './viewMath';

/** レイヤー拡大縮小の最小・最大寸法（PSD v1 / エンジン安全上限に整合）。 */
export const LAYER_DIM_MIN = 1;
export const LAYER_DIM_MAX = 30_000;
/** 下部カプセル X/Y 欄の入力範囲。 */
export const LAYER_OFFSET_MIN = -30_000;
export const LAYER_OFFSET_MAX = 30_000;
/** 座標の安全上限（±2^31 以内）。 */
const COORD_LIMIT = 2_000_000_000;

/** 8 方向の拡大縮小ハンドル。 */
export type TransformHandle = 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w';

export const TRANSFORM_HANDLES: readonly TransformHandle[] = [
  'nw',
  'n',
  'ne',
  'e',
  'se',
  's',
  'sw',
  'w',
];

function clampInt(v: number, lo: number, hi: number): number {
  const n = Number.isFinite(v) ? Math.round(v) : lo;
  return Math.min(hi, Math.max(lo, n));
}

/** 複数レイヤー構造を持つ文書か（非レイヤーの従来 1 枚画像と区別する）。 */
export function isLayerDocument(layers: EditLayerTreeDto | null | undefined): boolean {
  if (!layers) return false;
  if (layers.rootInput.from === 'node') return true;
  return layers.layers.some((l) => !l.standalone);
}

/** `EditLayerTreeDto` から ID でレイヤーを引く。 */
export function findLayer(
  layers: EditLayerTreeDto | null | undefined,
  id: number | null,
): EditLayerSummaryDto | null {
  if (!layers || id === null) return null;
  return layers.layers.find((l) => l.id === id) ?? null;
}

/**
 * `view.layers` 更新時の `selectedLayerId` 自動同期：
 * 1. `createdIds` に新規作成／複製／グループ化／結合されたレイヤー ID があれば最優先（末尾側を優先）
 * 2. 利用者が明示的に最下部の「背景」ターゲットを選択中（`preserveBackground && prevSelectedId === null`）なら `null` を維持
 * 3. 現在の `prevSelectedId` がまだツリーに存在すれば維持
 * 4. 削除・Undo・初回オープン時は最前面（`layers[layers.length - 1]`）へフォールバック
 */
export function resolveSelectedLayerId(
  layers: EditLayerTreeDto | null | undefined,
  prevSelectedId: number | null,
  createdIds?: readonly number[],
  preserveBackground = false,
): number | null {
  if (!layers || layers.layers.length === 0) return null;
  const ids = new Set(layers.layers.map((l) => l.id));
  if (createdIds && createdIds.length > 0) {
    for (let i = createdIds.length - 1; i >= 0; i--) {
      const cid = createdIds[i];
      if (cid !== undefined && ids.has(cid)) return cid;
    }
  }
  if (prevSelectedId === null && preserveBackground && isLayerDocument(layers)) {
    return null;
  }
  if (prevSelectedId !== null && ids.has(prevSelectedId)) return prevSelectedId;
  return layers.layers[layers.layers.length - 1]?.id ?? null;
}

/** 自身または任意の祖先（グループ・クリッピング基底）がロックされているか。 */
export function isEffectivelyLocked(layers: EditLayerTreeDto, layer: EditLayerSummaryDto): boolean {
  if (layer.locked) return true;
  const byId = new Map(layers.layers.map((l) => [l.id, l]));
  let parentId = layer.parent;
  let hops = 0;
  while (parentId !== null && hops <= layers.layers.length) {
    hops++;
    const parent = byId.get(parentId);
    if (!parent) break;
    if (parent.locked) return true;
    parentId = parent.parent;
  }
  return false;
}

/** 自身と全祖先（グループ・クリッピング基底）がすべて可視か。 */
export function isEffectivelyVisible(
  layers: EditLayerTreeDto,
  layer: EditLayerSummaryDto,
): boolean {
  if (!layer.visible) return false;
  const byId = new Map(layers.layers.map((l) => [l.id, l]));
  let parentId = layer.parent;
  let hops = 0;
  while (parentId !== null && hops <= layers.layers.length) {
    hops++;
    const parent = byId.get(parentId);
    if (!parent) break;
    if (!parent.visible) return false;
    parentId = parent.parent;
  }
  return true;
}

/**
 * 非 `ClippedBase` レイヤーに有効な `layer.effects` があるとき、外側 `layer.blend.offset` が
 * 本体位置から左上へズレている量 `[left, top, right, bottom]` を返す（`ClippedBase` や効果なしは `null`）。
 */
export function layerBodyEffectsPad(
  layer: Pick<EditLayerSummaryDto, 'clippedBase' | 'effectsPad'>,
): readonly [number, number, number, number] | null {
  return !layer.clippedBase && layer.effectsPad ? layer.effectsPad : null;
}

/**
 * レイヤーの本体オフセット（親ローカル座標）を返す。
 * 非 `ClippedBase` で `effectsPad` があるときは `offset + (padL, padT)`、`ClippedBase` や効果なしは `offset` そのまま。
 */
export function layerBodyOffset(
  layer: Pick<EditLayerSummaryDto, 'clippedBase' | 'effectsPad' | 'offset'>,
): EditPointDto {
  const pad = layerBodyEffectsPad(layer);
  return {
    x: layer.offset.x + (pad ? pad[0] : 0),
    y: layer.offset.y + (pad ? pad[1] : 0),
  };
}

/**
 * レイヤーの本体寸法（`!clippedBase && effectsPad` のとき効果余白を差し引いた幅・高さ）を返す。
 */
export function layerBodyDims(
  layer: Pick<EditLayerSummaryDto, 'clippedBase' | 'effectsPad' | 'width' | 'height'>,
): { w: number; h: number } | null {
  if (layer.width == null || layer.height == null || layer.width <= 0 || layer.height <= 0) {
    return null;
  }
  const pad = layerBodyEffectsPad(layer);
  return {
    w: pad ? Math.max(1, layer.width - pad[0] - pad[2]) : layer.width,
    h: pad ? Math.max(1, layer.height - pad[1] - pad[3]) : layer.height,
  };
}

/**
 * 本体ローカル座標（`canvasRect - ancestorOffset`）を `Step::SetLayerTransform { offset }` 用の
 * 外側 `layer.blend.offset`（`ClippedBase` では `l0_place.offset`）へ逆変換する。
 */
export function bodyLocalToBlendOffset(
  layer: Pick<EditLayerSummaryDto, 'clippedBase' | 'effectsPad'>,
  bodyLocal: EditPointDto,
): EditPointDto {
  const pad = layerBodyEffectsPad(layer);
  return {
    x: bodyLocal.x - (pad ? pad[0] : 0),
    y: bodyLocal.y - (pad ? pad[1] : 0),
  };
}

/**
 * 自身が `ChainTarget::Group` として属する祖先 `IsolatedGroup` 群の累積オフセットと `resizeNode` 有無。
 * Rust `layers/ops.rs` (`paint_on_layer`) と 1:1 一致：
 * `ChainTarget::Clip` のクリップ子は基底 `IsolatedGroup` の外側（親座標系）で合成されるため、
 * `curChain.type === 'group' && curChain.node === parentId` のときだけ加算・`resizeNode` 判定を行う。
 */
export function ancestorIsolatedGroupInfo(
  layers: EditLayerTreeDto,
  layer: EditLayerSummaryDto,
): { offsetX: number; offsetY: number; hasResizedAncestor: boolean } {
  const byId = new Map(layers.layers.map((l) => [l.id, l]));
  let offsetX = 0;
  let offsetY = 0;
  let hasResizedAncestor = false;
  let curChain = layer.chain;
  let curParent = layer.parent;
  let hops = 0;
  while (curParent !== null && hops <= layers.layers.length) {
    hops++;
    const pl = byId.get(curParent);
    if (!pl) break;
    if (pl.kind === 'isolatedGroup' && curChain.type === 'group' && curChain.node === curParent) {
      if (
        pl.resizeNode !== null ||
        pl.transformNode !== null ||
        pl.warpNode !== null ||
        pl.liquifyNode !== null
      ) {
        hasResizedAncestor = true;
      }
      const bodyOff = layerBodyOffset(pl);
      offsetX += bodyOff.x;
      offsetY += bodyOff.y;
    }
    curChain = pl.chain;
    curParent = pl.parent;
  }
  return { offsetX, offsetY, hasResizedAncestor };
}

/**
 * 自身のブランチ下流または祖先 `IsolatedGroup` に幾何変形があるため、
 * キャンバス上の図形／パスハンドルや文字ボックス幅ハンドルを抑止すべきか。
 */
export function hasVectorCanvasTransform(
  layers: EditLayerTreeDto | null | undefined,
  layer: EditLayerSummaryDto | null | undefined,
): boolean {
  if (!layer) return false;
  if (layer.hasDownstreamTransform) return true;
  return layers ? ancestorIsolatedGroupInfo(layers, layer).hasResizedAncestor : false;
}

/** `Root` チェーン上の最上位祖先レイヤー（`Root` 直下なら自身）。 */
export function rootAncestorOf(
  layers: EditLayerTreeDto,
  layer: EditLayerSummaryDto,
): EditLayerSummaryDto {
  const byId = new Map(layers.layers.map((l) => [l.id, l]));
  let cur = layer;
  let hops = 0;
  while (cur.parent !== null && hops <= layers.layers.length) {
    hops++;
    const parent = byId.get(cur.parent);
    if (!parent) break;
    cur = parent;
  }
  return cur;
}

/**
 * 指定レイヤーの `Root` 祖先より下流（前面）に有効な幾何・スプライト操作（空間変換）があるか。
 * Rust `ensure_downstream_identity` と同等の安全チェック。
 */
export function hasDownstreamGeometryForLayer(
  layers: EditLayerTreeDto,
  doc: EditorDoc,
  layer: EditLayerSummaryDto,
): boolean {
  const root = rootAncestorOf(layers, layer);
  for (const other of layers.layers) {
    if (other.chain.type !== 'root' || other.indexInChain <= root.indexInChain) continue;
    const node = doc.nodes[other.id];
    const enabled = node ? node.enabled : other.visible;
    if (!enabled) continue;
    const op = node?.op ?? other.opName;
    if (op && changesGeometry(op)) return true;
  }
  if (doc.order.length > 0 && doc.nodes[root.id]) {
    const units = parseBackboneUnits(doc);
    const unit = findUnitForNode(units, root.id);
    if (unit && hasDownstreamGeometry(units, doc, unit.index + 1)) return true;
  }
  return false;
}

/** `Root` チェーン（背景）より下流に有効な幾何・スプライト操作（空間変換）があるか。 */
export function hasDownstreamGeometryForBackground(
  layers: EditLayerTreeDto,
  doc: EditorDoc,
): boolean {
  for (const other of layers.layers) {
    if (other.chain.type !== 'root') continue;
    const node = doc.nodes[other.id];
    const enabled = node ? node.enabled : other.visible;
    if (!enabled) continue;
    const op = node?.op ?? other.opName;
    if (op && changesGeometry(op)) return true;
  }
  if (doc.order.length > 0) {
    const units = parseBackboneUnits(doc);
    if (layers.rootPaintNode !== null) {
      const unit = findUnitForNode(units, layers.rootPaintNode);
      if (unit) return hasDownstreamGeometry(units, doc, unit.index + 1);
    }
    return hasDownstreamGeometry(units, doc, 0);
  }
  return false;
}

/** 画素・画像レイヤー・背景への描画ルーティングの拒否理由。 */
export type PaintLayerBlockReason =
  | 'notPixel'
  | 'locked'
  | 'hidden'
  | 'downstreamGeometry'
  | 'resizedGroupAncestor'
  | 'backgroundPaintDisabled';

export type PaintTargetDecision =
  | { ok: true; target: EditPaintTargetDto; targetLayer: number | null }
  | { ok: false; reason: PaintLayerBlockReason };

export type PaintLayerDecision =
  { ok: true; targetLayer: number | null } | { ok: false; reason: PaintLayerBlockReason };

/**
 * ペン・柔らかいブラシ・消しゴム・塗りつぶし・グラデーション・修正の描画先（`EditPaintTargetDto`）を決定・検証する（M23 段 4・段 5）。
 * - 非レイヤー文書：`{ type: 'backboneTail' }`（メインチェーン末尾互換）
 * - レイヤー文書で `selectedLayerId === null`：`{ type: 'background' }`（`ParsedTree.root_paint_node` 吸収。無効化中・下流幾何あり時は拒否）
 * - レイヤー文書で選択中レイヤー：`LayerKind::Pixel`・`LayerKind::Image` のみ許可し、ロック・非表示・下流幾何・拡大縮小済み親グループを検証
 */
export function resolvePaintTarget(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  selectedLayerId: number | null,
): PaintTargetDecision {
  if (!isLayerDocument(layers)) {
    return { ok: true, target: { type: 'backboneTail' }, targetLayer: null };
  }
  const tree = layers!;
  if (selectedLayerId === null) {
    if (tree.rootPaintNode !== null) {
      const rpNode = doc.nodes[tree.rootPaintNode];
      if (rpNode && !rpNode.enabled) {
        return { ok: false, reason: 'backgroundPaintDisabled' };
      }
    }
    if (hasDownstreamGeometryForBackground(tree, doc)) {
      return { ok: false, reason: 'downstreamGeometry' };
    }
    return { ok: true, target: { type: 'background' }, targetLayer: null };
  }
  const layer = findLayer(tree, selectedLayerId);
  if (!layer || layer.standalone || (layer.kind !== 'pixel' && layer.kind !== 'image')) {
    return { ok: false, reason: 'notPixel' };
  }
  if (isEffectivelyLocked(tree, layer)) {
    return { ok: false, reason: 'locked' };
  }
  if (!isEffectivelyVisible(tree, layer)) {
    return { ok: false, reason: 'hidden' };
  }
  if (hasDownstreamGeometryForLayer(tree, doc, layer)) {
    return { ok: false, reason: 'downstreamGeometry' };
  }
  if (ancestorIsolatedGroupInfo(tree, layer).hasResizedAncestor) {
    return { ok: false, reason: 'resizedGroupAncestor' };
  }
  return { ok: true, target: { type: 'layer', node: layer.id }, targetLayer: layer.id };
}

/**
 * 描画先レイヤーの検証（`resolvePaintTarget` の互換ラッパ）。
 */
export function canPaintOnSelectedLayer(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  selectedLayerId: number | null,
): PaintLayerDecision {
  const res = resolvePaintTarget(layers, doc, selectedLayerId);
  return res.ok ? { ok: true, targetLayer: res.targetLayer } : res;
}

/**
 * レイヤー文書での画素レイヤー描画用クリップ矩形：
 * 対象画素レイヤーのキャンバス矩形とキャンバス `canvasBounds` の交差矩形を返す（空なら null）。
 */
export function pixelLayerPaintBounds(
  layers: EditLayerTreeDto | null | undefined,
  layerId: number,
  canvasBounds: Rect,
): Rect | null {
  if (!layers) return canvasBounds;
  const layer = findLayer(layers, layerId);
  if (!layer) return null;
  const info = singleLayerCanvasRect(layers, layer);
  if (!info.rect) return null;
  const x0 = Math.max(canvasBounds.x, info.rect.x);
  const y0 = Math.max(canvasBounds.y, info.rect.y);
  const x1 = Math.min(canvasBounds.x + canvasBounds.w, info.rect.x + info.rect.w);
  const y1 = Math.min(canvasBounds.y + canvasBounds.h, info.rect.y + info.rect.h);
  if (x1 <= x0 || y1 <= y0) return null;
  return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
}

/** 移動・拡大縮小オーバーレイ／下部カプセルの不可理由。 */
export type TransformDisabledReason =
  | 'noLayer'
  | 'standalone'
  | 'adjustment'
  | 'locked'
  | 'lockedDescendant'
  | 'emptyGroup'
  | 'downstreamGeometry'
  | 'resizedGroupAncestor'
  | 'noBounds';

export type LayerTransformTarget =
  | {
      mode: 'full';
      layer: EditLayerSummaryDto;
      /** キャンバス座標系での外接矩形。 */
      rect: Rect;
      /** 自身が `ChainTarget::Group` として属する祖先 `IsolatedGroup` 群のオフセット和。 */
      ancestorOffset: EditPointDto;
    }
  | {
      mode: 'moveOnly';
      layer: EditLayerSummaryDto;
      /** 通過グループ配下の可視な移動可能子孫の合併キャンバス矩形。 */
      rect: Rect;
      ancestorOffset: EditPointDto;
    }
  | {
      mode: 'disabled';
      layer: EditLayerSummaryDto | null;
      /** ロック中などで控えめな枠のみ表示できる場合のキャンバス矩形。 */
      rect: Rect | null;
      ancestorOffset: EditPointDto;
      reason: TransformDisabledReason;
      showLockedOutline: boolean;
    };

function unionRect(a: Rect | null, b: Rect): Rect {
  if (!a) return { ...b };
  const x0 = Math.min(a.x, b.x);
  const y0 = Math.min(a.y, b.y);
  const x1 = Math.max(a.x + a.w, b.x + b.w);
  const y1 = Math.max(a.y + a.h, b.y + b.h);
  return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
}

/** 単一移動可能レイヤー（`pixel`/`image`/`isolatedGroup`/`text`/`shape`）の本体キャンバス矩形。 */
function singleLayerCanvasRect(
  layers: EditLayerTreeDto,
  layer: EditLayerSummaryDto,
): { rect: Rect | null; ancestorOffset: EditPointDto; hasResizedAncestor: boolean } {
  const anc = ancestorIsolatedGroupInfo(layers, layer);
  const ancestorOffset = { x: anc.offsetX, y: anc.offsetY };
  const dims = layerBodyDims(layer);
  if (anc.hasResizedAncestor || !dims) {
    return { rect: null, ancestorOffset, hasResizedAncestor: anc.hasResizedAncestor };
  }
  const bodyOff = layerBodyOffset(layer);
  return {
    rect: {
      x: bodyOff.x + anc.offsetX,
      y: bodyOff.y + anc.offsetY,
      w: dims.w,
      h: dims.h,
    },
    ancestorOffset,
    hasResizedAncestor: false,
  };
}

/**
 * 通過グループ配下の移動対象子孫を Rust `collect_pass_through_translate_updates` と同じ走査で集める。
 * - `IsolatedGroup` の内側 `Group` 子は親の `offset` 移動に追従するため二重走査しない。
 * - `ClippedBase` の `Clip` 子はキャンバス座標系なので一緒に移動・合併矩形へ含める。
 */
function passThroughDescendantsInfo(
  layers: EditLayerTreeDto,
  rootGroup: EditLayerSummaryDto,
): { union: Rect | null; hasLockedDescendant: boolean; hasResizedDescendantGroup: boolean } {
  const groupChildren = new Map<number, EditLayerSummaryDto[]>();
  const clipChildren = new Map<number, EditLayerSummaryDto[]>();
  for (const l of layers.layers) {
    if (l.chain.type === 'group') {
      const list = groupChildren.get(l.chain.node);
      if (list) list.push(l);
      else groupChildren.set(l.chain.node, [l]);
    } else if (l.chain.type === 'clip') {
      const list = clipChildren.get(l.chain.node);
      if (list) list.push(l);
      else clipChildren.set(l.chain.node, [l]);
    }
  }

  const stack: EditLayerSummaryDto[] = [...(groupChildren.get(rootGroup.id) ?? [])];
  const visited = new Set<number>();
  let visibleUnion: Rect | null = null;
  let allUnion: Rect | null = null;
  let hasLockedDescendant = false;
  let hasResizedDescendantGroup = false;

  while (stack.length > 0) {
    const l = stack.pop()!;
    if (visited.has(l.id)) continue;
    visited.add(l.id);
    if (l.locked) hasLockedDescendant = true;
    if (l.kind === 'passThroughGroup') {
      const kids = groupChildren.get(l.id);
      if (kids) stack.push(...kids);
    } else if (
      l.kind === 'pixel' ||
      l.kind === 'image' ||
      l.kind === 'isolatedGroup' ||
      l.kind === 'text' ||
      l.kind === 'shape'
    ) {
      const info = singleLayerCanvasRect(layers, l);
      if (info.hasResizedAncestor) hasResizedDescendantGroup = true;
      if (info.rect) {
        allUnion = unionRect(allUnion, info.rect);
        if (isEffectivelyVisible(layers, l)) {
          visibleUnion = unionRect(visibleUnion, info.rect);
        }
      }
      if (l.clippedBase) {
        const clips = clipChildren.get(l.id);
        if (clips) stack.push(...clips);
      }
    }
  }

  return { union: visibleUnion ?? allUnion, hasLockedDescendant, hasResizedDescendantGroup };
}

/** 選択中レイヤーのキャンバス変形ターゲットを解決する。 */
export function resolveLayerTransformTarget(
  layers: EditLayerTreeDto | null | undefined,
  doc: EditorDoc,
  selectedLayerId: number | null,
): LayerTransformTarget {
  const zero: EditPointDto = { x: 0, y: 0 };
  if (!isLayerDocument(layers)) {
    return {
      mode: 'disabled',
      layer: null,
      rect: null,
      ancestorOffset: zero,
      reason: 'noLayer',
      showLockedOutline: false,
    };
  }
  const tree = layers!;
  const layer = findLayer(tree, selectedLayerId);
  if (!layer) {
    return {
      mode: 'disabled',
      layer: null,
      rect: null,
      ancestorOffset: zero,
      reason: 'noLayer',
      showLockedOutline: false,
    };
  }
  if (layer.standalone) {
    return {
      mode: 'disabled',
      layer,
      rect: null,
      ancestorOffset: zero,
      reason: 'standalone',
      showLockedOutline: false,
    };
  }
  if (layer.kind === 'adjustment') {
    return {
      mode: 'disabled',
      layer,
      rect: null,
      ancestorOffset: zero,
      reason: 'adjustment',
      showLockedOutline: false,
    };
  }

  const downstreamGeom = hasDownstreamGeometryForLayer(tree, doc, layer);
  const locked = isEffectivelyLocked(tree, layer);

  if (layer.kind === 'passThroughGroup') {
    const anc = ancestorIsolatedGroupInfo(tree, layer);
    if (anc.hasResizedAncestor) {
      return {
        mode: 'disabled',
        layer,
        rect: null,
        ancestorOffset: { x: anc.offsetX, y: anc.offsetY },
        reason: 'resizedGroupAncestor',
        showLockedOutline: false,
      };
    }
    const desc = passThroughDescendantsInfo(tree, layer);
    if (downstreamGeom) {
      return {
        mode: 'disabled',
        layer,
        rect: null,
        ancestorOffset: zero,
        reason: 'downstreamGeometry',
        showLockedOutline: false,
      };
    }
    if (locked) {
      return {
        mode: 'disabled',
        layer,
        rect: desc.union,
        ancestorOffset: zero,
        reason: 'locked',
        showLockedOutline: desc.union !== null,
      };
    }
    if (desc.hasLockedDescendant) {
      return {
        mode: 'disabled',
        layer,
        rect: desc.union,
        ancestorOffset: zero,
        reason: 'lockedDescendant',
        showLockedOutline: desc.union !== null,
      };
    }
    if (!desc.union) {
      return {
        mode: 'disabled',
        layer,
        rect: null,
        ancestorOffset: zero,
        reason: 'emptyGroup',
        showLockedOutline: false,
      };
    }
    return {
      mode: 'moveOnly',
      layer,
      rect: desc.union,
      ancestorOffset: zero,
    };
  }

  // pixel | image | isolatedGroup
  const info = singleLayerCanvasRect(tree, layer);
  if (info.hasResizedAncestor) {
    return {
      mode: 'disabled',
      layer,
      rect: null,
      ancestorOffset: info.ancestorOffset,
      reason: 'resizedGroupAncestor',
      showLockedOutline: false,
    };
  }
  if (downstreamGeom) {
    return {
      mode: 'disabled',
      layer,
      rect: null,
      ancestorOffset: info.ancestorOffset,
      reason: 'downstreamGeometry',
      showLockedOutline: false,
    };
  }
  if (locked) {
    return {
      mode: 'disabled',
      layer,
      rect: info.rect,
      ancestorOffset: info.ancestorOffset,
      reason: 'locked',
      showLockedOutline: info.rect !== null,
    };
  }
  if (!info.rect) {
    return {
      mode: 'disabled',
      layer,
      rect: null,
      ancestorOffset: info.ancestorOffset,
      reason: 'noBounds',
      showLockedOutline: false,
    };
  }
  return {
    mode: 'full',
    layer,
    rect: info.rect,
    ancestorOffset: info.ancestorOffset,
  };
}

/** 移動ドラッグの整数スナップ（`axisLock` は ⇧ による水平／垂直軸吸着）。 */
export function dragTransformMove(
  startRect: Rect,
  dx: number,
  dy: number,
  axisLock: boolean,
): { rect: Rect; delta: EditPointDto } {
  let rx = Math.round(dx);
  let ry = Math.round(dy);
  if (axisLock) {
    if (Math.abs(rx) >= Math.abs(ry)) ry = 0;
    else rx = 0;
  }
  const x = clampInt(startRect.x + rx, -COORD_LIMIT, COORD_LIMIT);
  const y = clampInt(startRect.y + ry, -COORD_LIMIT, COORD_LIMIT);
  return {
    rect: { x, y, w: startRect.w, h: startRect.h },
    delta: { x: x - startRect.x, y: y - startRect.y },
  };
}

/** 縦横比を保って `1..=LAYER_DIM_MAX` の整数寸法へ収める。 */
function fitAspectSize(w: number, h: number, ratio: number): [number, number] {
  let fw = Math.max(LAYER_DIM_MIN, w);
  let fh = Math.max(LAYER_DIM_MIN, h);
  if (fw > LAYER_DIM_MAX) {
    fw = LAYER_DIM_MAX;
    fh = fw / ratio;
  }
  if (fh > LAYER_DIM_MAX) {
    fh = LAYER_DIM_MAX;
    fw = fh * ratio;
  }
  if (fw < LAYER_DIM_MIN) {
    fw = LAYER_DIM_MIN;
    fh = fw / ratio;
  }
  if (fh < LAYER_DIM_MIN) {
    fh = LAYER_DIM_MIN;
    fw = fh * ratio;
  }
  return [clampInt(fw, LAYER_DIM_MIN, LAYER_DIM_MAX), clampInt(fh, LAYER_DIM_MIN, LAYER_DIM_MAX)];
}

/**
 * 8 ハンドルによる軸平行拡大縮小の計算。
 * - `lockAspect`: 既定 ON の縦横比固定と `⇧` の一時反転を合成した最終値（`aspectLock !== shiftKey`）
 * - `fromCenter`: `⌥` 押下による開始中心基準の対称拡大縮小
 */
export function dragTransformResize(
  startRect: Rect,
  handle: TransformHandle,
  dx: number,
  dy: number,
  lockAspect: boolean,
  fromCenter: boolean,
): Rect {
  const sw = Math.max(LAYER_DIM_MIN, Math.round(startRect.w));
  const sh = Math.max(LAYER_DIM_MIN, Math.round(startRect.h));
  const sx = Math.round(startRect.x);
  const sy = Math.round(startRect.y);
  const left = handle.includes('w');
  const right = handle.includes('e');
  const top = handle.includes('n');
  const bottom = handle.includes('s');
  const ratio = sw / sh;

  if (fromCenter) {
    const cx = sx + sw / 2;
    const cy = sy + sh / 2;
    const rawW = left ? sw - 2 * dx : right ? sw + 2 * dx : sw;
    const rawH = top ? sh - 2 * dy : bottom ? sh + 2 * dy : sh;
    let nw: number;
    let nh: number;
    if (!lockAspect) {
      nw = left || right ? clampInt(rawW, LAYER_DIM_MIN, LAYER_DIM_MAX) : sw;
      nh = top || bottom ? clampInt(rawH, LAYER_DIM_MIN, LAYER_DIM_MAX) : sh;
    } else if ((left || right) && (top || bottom)) {
      const kW = Math.max(LAYER_DIM_MIN, rawW) / sw;
      const kH = Math.max(LAYER_DIM_MIN, rawH) / sh;
      const k = Math.abs(kW - 1) >= Math.abs(kH - 1) ? kW : kH;
      [nw, nh] = fitAspectSize(sw * k, sh * k, ratio);
    } else if (left || right) {
      const k = Math.max(LAYER_DIM_MIN, rawW) / sw;
      [nw, nh] = fitAspectSize(sw * k, sh * k, ratio);
    } else {
      const k = Math.max(LAYER_DIM_MIN, rawH) / sh;
      [nw, nh] = fitAspectSize(sw * k, sh * k, ratio);
    }
    return {
      x: clampInt(cx - nw / 2, -COORD_LIMIT, COORD_LIMIT),
      y: clampInt(cy - nh / 2, -COORD_LIMIT, COORD_LIMIT),
      w: nw,
      h: nh,
    };
  }

  const ax = left ? sx + sw : sx;
  const ay = top ? sy + sh : sy;
  const rawW = left ? sw - dx : right ? sw + dx : sw;
  const rawH = top ? sh - dy : bottom ? sh + dy : sh;

  if (!lockAspect) {
    const nw = left || right ? clampInt(rawW, LAYER_DIM_MIN, LAYER_DIM_MAX) : sw;
    const nh = top || bottom ? clampInt(rawH, LAYER_DIM_MIN, LAYER_DIM_MAX) : sh;
    return {
      x: clampInt(left ? ax - nw : sx, -COORD_LIMIT, COORD_LIMIT),
      y: clampInt(top ? ay - nh : sy, -COORD_LIMIT, COORD_LIMIT),
      w: nw,
      h: nh,
    };
  }

  if ((left || right) && (top || bottom)) {
    const kW = Math.max(LAYER_DIM_MIN, rawW) / sw;
    const kH = Math.max(LAYER_DIM_MIN, rawH) / sh;
    const k = Math.abs(kW - 1) >= Math.abs(kH - 1) ? kW : kH;
    const [nw, nh] = fitAspectSize(sw * k, sh * k, ratio);
    return {
      x: clampInt(left ? ax - nw : ax, -COORD_LIMIT, COORD_LIMIT),
      y: clampInt(top ? ay - nh : ay, -COORD_LIMIT, COORD_LIMIT),
      w: nw,
      h: nh,
    };
  }

  if (left || right) {
    const k = Math.max(LAYER_DIM_MIN, rawW) / sw;
    const [nw, nh] = fitAspectSize(sw * k, sh * k, ratio);
    const cy = sy + sh / 2;
    return {
      x: clampInt(left ? ax - nw : ax, -COORD_LIMIT, COORD_LIMIT),
      y: clampInt(cy - nh / 2, -COORD_LIMIT, COORD_LIMIT),
      w: nw,
      h: nh,
    };
  }

  const k = Math.max(LAYER_DIM_MIN, rawH) / sh;
  const [nw, nh] = fitAspectSize(sw * k, sh * k, ratio);
  const cx = sx + sw / 2;
  return {
    x: clampInt(cx - nw / 2, -COORD_LIMIT, COORD_LIMIT),
    y: clampInt(top ? ay - nh : ay, -COORD_LIMIT, COORD_LIMIT),
    w: nw,
    h: nh,
  };
}

/** 下部カプセルの W / H 入力変更時に比率ロックを適用した `(width, height)` を求める。 */
export function resizeFieldsKeepingRatio(
  origW: number,
  origH: number,
  changed: 'w' | 'h',
  nextValue: number,
  lockAspect: boolean,
): { width: number; height: number } {
  const sw = Math.max(LAYER_DIM_MIN, Math.round(origW));
  const sh = Math.max(LAYER_DIM_MIN, Math.round(origH));
  const clamped = clampInt(nextValue, LAYER_DIM_MIN, LAYER_DIM_MAX);
  if (!lockAspect) {
    return changed === 'w' ? { width: clamped, height: sh } : { width: sw, height: clamped };
  }
  const ratio = sw / sh;
  if (changed === 'w') {
    const [width, height] = fitAspectSize(clamped, clamped / ratio, ratio);
    return { width, height };
  }
  const [width, height] = fitAspectSize(clamped * ratio, clamped, ratio);
  return { width, height };
}
