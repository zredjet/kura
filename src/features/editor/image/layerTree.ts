/**
 * レイヤーツリー表示順・操作可否・階層跨ぎ D&D 計算の純粋関数（M22 段 6）。
 *
 * Rust 側 `kura-editor-runtime/src/layers/{tree,ops,merge}.rs` と 1:1 の規則に従う：
 * - 画面表示順は Photoshop / Pixelmator 標準の「上＝前面・下＝背面」。
 *   クリッピング子レイヤー（`chain.type === 'clip'`）は基底レイヤーの上（前面側）に `↳` 付きで並び、
 *   グループ子レイヤー（`chain.type === 'group'`）はグループ行の下にインデントして並ぶ。
 * - `Step::MoveLayer` の `at` は「対象レイヤーを切り離した後の挿入先チェーンにおける 0 始まり添字（`0..=destLen`）」。
 * - 入れ子深さ上限は `MAX_LAYER_DEPTH = 64`（`depth` は `0..=63`、`baseDepth + subtreeHeight < 64`）。
 */

import { editor } from '../../../i18n/ja/editor';
import type {
  EditChainTargetDto,
  EditLayerModeDto,
  EditLayerSummaryDto,
  EditLayerTreeDto,
} from '../../../ipc/edit';
import type { EditorDoc } from '../editorStore';
import { opName, summarizeNode } from '../opsCatalog';
import { findLayer, isLayerDocument } from './layerTransform';
import { parseTextRenderParams, textLayerExcerpt } from './textParams';

const t = editor;

/** レイヤーの入れ子深さ上限（Rust `MAX_LAYER_DEPTH` と一致：`depth` は `0..=63`）。 */
export const MAX_LAYER_DEPTH = 64;

/** 合成モードの 6 グループ定義（全 20 種。`layer.blend` v2 準拠）。 */
export interface BlendModeGroup {
  key: 'normal' | 'darken' | 'lighten' | 'contrast' | 'comparative' | 'color';
  modes: readonly Exclude<EditLayerModeDto, 'passThrough'>[];
}

export const BLEND_MODE_GROUPS: readonly BlendModeGroup[] = [
  { key: 'normal', modes: ['normal'] },
  { key: 'darken', modes: ['darken', 'multiply', 'colorBurn', 'linearBurn'] },
  { key: 'lighten', modes: ['lighten', 'screen', 'colorDodge', 'linearDodge'] },
  { key: 'contrast', modes: ['overlay', 'softLight', 'hardLight'] },
  { key: 'comparative', modes: ['difference', 'exclusion', 'subtract', 'divide'] },
  { key: 'color', modes: ['hue', 'saturation', 'color', 'luminosity'] },
];

/** 合成モード（`passThrough`＋全 20 種）の日本語表示名。 */
export function blendModeLabel(mode: EditLayerModeDto): string {
  if (mode === 'passThrough') return t.layers.passThrough;
  return t.ops['layer.blend']?.values?.mode?.[mode] ?? mode;
}

/** グループ種別か。 */
export function isGroupLayer(layer: Pick<EditLayerSummaryDto, 'kind'>): boolean {
  return layer.kind === 'isolatedGroup' || layer.kind === 'passThroughGroup';
}

/** マスク切り抜きシルエット効果（M27-2）の UI 状態。 */
export type MaskedSilhouetteEffectsState =
  | { kind: 'eligible' }
  | { kind: 'wrappedGroupReady' }
  | { kind: 'wrappedGroupActive' }
  | { kind: 'wrappedGroupDisabled' }
  | { kind: 'alreadyWrappedChild' }
  | {
      kind: 'ineligibleMasked';
      reason: 'clipped' | 'clippedBase' | 'depthLimit' | 'maskReadsPrevPixels';
    };

function isWrappableSilhouetteKind(kind: EditLayerSummaryDto['kind']): boolean {
  return kind === 'pixel' || kind === 'image' || kind === 'text' || kind === 'shape';
}

/**
 * レイヤーツリーと対象レイヤーから、効果タブに出す「切り抜きシルエット効果」案内状態を判定する。
 * Rust 側 `wrap_masked_layer_for_effects` の適格性検証と 1:1 で揃える。
 */
export function maskedSilhouetteEffectsState(
  layers: EditLayerTreeDto | null | undefined,
  layer: EditLayerSummaryDto,
): MaskedSilhouetteEffectsState | null {
  if (layer.kind === 'isolatedGroup') {
    if (!layers || layer.hasMask) return null;
    const children = chainItemsOf(layers, { type: 'group', node: layer.id });
    const sole = children.length === 1 ? children[0] : undefined;
    if (
      sole &&
      isWrappableSilhouetteKind(sole.kind) &&
      !sole.standalone &&
      !sole.clipped &&
      !sole.clippedBase &&
      sole.hasMask
    ) {
      if (layer.effectsNode == null) return { kind: 'wrappedGroupReady' };
      return layer.effectsEnabled
        ? { kind: 'wrappedGroupActive' }
        : { kind: 'wrappedGroupDisabled' };
    }
    return null;
  }
  if (layer.kind === 'passThroughGroup' || layer.kind === 'adjustment' || layer.standalone) {
    return null;
  }
  if (!layer.hasMask) return null;
  if (layer.clipped) {
    return { kind: 'ineligibleMasked', reason: 'clipped' };
  }
  if (layer.clippedBase) {
    return { kind: 'ineligibleMasked', reason: 'clippedBase' };
  }
  if (layer.maskReadsPrevPixels) {
    return { kind: 'ineligibleMasked', reason: 'maskReadsPrevPixels' };
  }
  const chain = layer.chain;
  if (chain.type === 'group') {
    if (!layers) return null;
    const parent = layers.layers.find((l) => l.id === chain.node);
    if (
      parent?.kind === 'isolatedGroup' &&
      chainItemsOf(layers, { type: 'group', node: parent.id }).length === 1
    ) {
      return { kind: 'alreadyWrappedChild' };
    }
  }
  if (layer.depth + 1 >= MAX_LAYER_DEPTH) {
    return { kind: 'ineligibleMasked', reason: 'depthLimit' };
  }
  return { kind: 'eligible' };
}

/** 2 つの `EditChainTargetDto` が同じチェーンを指すか。 */
export function sameChainTarget(a: EditChainTargetDto, b: EditChainTargetDto): boolean {
  if (a.type !== b.type) return false;
  if (a.type === 'root' || b.type === 'root') return true;
  return a.node === b.node;
}

/** 指定チェーンに属するレイヤーを背面→前面（`indexInChain` 昇順）で返す。 */
export function chainItemsOf(
  layers: EditLayerTreeDto,
  target: EditChainTargetDto,
): EditLayerSummaryDto[] {
  return layers.layers
    .filter((l) => sameChainTarget(l.chain, target))
    .sort((a, b) => a.indexInChain - b.indexInChain);
}

/** レイヤーの表示名（ユーザ指定名 → 調整の操作名 → 文字の先頭行 → 種別既定名）。 */
export function layerDisplayName(layer: EditLayerSummaryDto, doc?: EditorDoc): string {
  const custom = layer.name?.trim();
  if (custom) return custom;
  if (layer.kind === 'adjustment') {
    const op = layer.opName ?? (layer.opNode !== null ? doc?.nodes[layer.opNode]?.op : null);
    if (op) return opName(op);
  }
  if (layer.kind === 'text' && layer.textNode != null) {
    const excerpt = textLayerExcerpt(doc?.nodes[layer.textNode]?.params);
    if (excerpt) return excerpt;
  }
  return t.layers.defaultNames[layer.kind];
}

/** レイヤー行 2 行目の簡潔な補助情報（合成モード・不透明度・調整要約・文字サイズなど）。 */
export function layerMetaSummary(layer: EditLayerSummaryDto, doc: EditorDoc): string {
  const parts: string[] = [];
  if (layer.kind === 'passThroughGroup') {
    parts.push(t.layers.passThrough);
  } else if (layer.mode !== 'normal') {
    parts.push(blendModeLabel(layer.mode));
  }
  const pct = layer.opacity !== null ? Math.round(layer.opacity * 100) : 100;
  if (pct < 100) {
    parts.push(`${pct}%`);
  }
  if (layer.kind === 'adjustment' && layer.opNode !== null) {
    const node = doc.nodes[layer.opNode];
    if (node) {
      const sum = summarizeNode(node);
      if (sum) parts.push(sum);
    }
  } else if (layer.kind === 'text' && layer.textNode != null) {
    const node = doc.nodes[layer.textNode];
    if (node) {
      const parsed = parseTextRenderParams(node.params);
      parts.push(`${Math.round(parsed.fontSize)}px`);
    }
  }
  if (layer.hasMask && layer.mlMaskGenerator) {
    const origin =
      layer.mlMaskGenerator === 'vision.foreground/1'
        ? t.ml.originForeground
        : layer.mlMaskGenerator === 'vision.person/1'
          ? t.ml.originPerson
          : layer.mlMaskGenerator === 'coreml.birefnet/1'
            ? t.ml.originBiRefNet
            : layer.mlMaskGenerator === 'coreml.sam2/1'
              ? t.ml.originSam
              : null;
    if (origin) parts.push(origin);
    if (layer.mlMaskStale) parts.push(t.ml.staleTag);
  }
  if (layer.mlPatchGenerator === 'coreml.lama/1' && layer.mlPatchStale) {
    parts.push(t.ml.staleTag);
  }
  return parts.join(' · ');
}

/** 画面描画用の 1 行（上＝前面 → 下＝背面、折りたたみ中の子孫を除外済み）。 */
export interface VisibleLayerRow {
  layer: EditLayerSummaryDto;
  /** 視覚インデント段数（グループ階層のみ加算、クリッピングは `↳` マークで示す）。 */
  visualDepth: number;
  effectiveVisible: boolean;
  effectiveLocked: boolean;
  isGroup: boolean;
  hasChildren: boolean;
  collapsed: boolean;
  displayName: string;
}

/**
 * `EditLayerTreeDto` から「上＝前面・下＝背面」の表示行一覧を組み立てる。
 * 折りたたまれたグループの子孫行は省略する。
 */
export function buildVisibleLayerRows(
  layers: EditLayerTreeDto | null | undefined,
  collapsedGroups: ReadonlySet<number>,
  doc?: EditorDoc,
): VisibleLayerRow[] {
  if (!layers || layers.layers.length === 0) return [];
  const groupChildren = new Map<number, EditLayerSummaryDto[]>();
  const clipChildren = new Map<number, EditLayerSummaryDto[]>();
  const roots: EditLayerSummaryDto[] = [];

  for (const l of layers.layers) {
    if (l.chain.type === 'root') {
      roots.push(l);
    } else if (l.chain.type === 'group') {
      const arr = groupChildren.get(l.chain.node);
      if (arr) arr.push(l);
      else groupChildren.set(l.chain.node, [l]);
    } else {
      const arr = clipChildren.get(l.chain.node);
      if (arr) arr.push(l);
      else clipChildren.set(l.chain.node, [l]);
    }
  }
  const byIdx = (a: EditLayerSummaryDto, b: EditLayerSummaryDto) => a.indexInChain - b.indexInChain;
  roots.sort(byIdx);
  for (const arr of groupChildren.values()) arr.sort(byIdx);
  for (const arr of clipChildren.values()) arr.sort(byIdx);

  const out: VisibleLayerRow[] = [];
  const visited = new Set<number>();

  const emitItem = (
    item: EditLayerSummaryDto,
    visualDepth: number,
    parentVisible: boolean,
    parentLocked: boolean,
  ): void => {
    if (visited.has(item.id)) return;
    visited.add(item.id);
    const effVis = parentVisible && item.visible;
    const effLock = parentLocked || item.locked;

    // クリップされた子レイヤーは基底の上（前面側）に前面→背面順で並ぶ
    const clips = clipChildren.get(item.id);
    if (clips && clips.length > 0) {
      for (let i = clips.length - 1; i >= 0; i--) {
        const clipChild = clips[i];
        if (clipChild) emitItem(clipChild, visualDepth, effVis, effLock);
      }
    }

    const grp = isGroupLayer(item);
    const children = grp ? (groupChildren.get(item.id) ?? []) : [];
    const collapsed = grp && collapsedGroups.has(item.id);
    out.push({
      layer: item,
      visualDepth,
      effectiveVisible: effVis,
      effectiveLocked: effLock,
      isGroup: grp,
      hasChildren: children.length > 0,
      collapsed,
      displayName: layerDisplayName(item, doc),
    });

    // グループの子レイヤーはグループ行の下にインデントして前面→背面順で並ぶ
    if (grp && !collapsed && children.length > 0) {
      for (let i = children.length - 1; i >= 0; i--) {
        const child = children[i];
        if (child) emitItem(child, visualDepth + 1, effVis, effLock);
      }
    }
  };

  for (let i = roots.length - 1; i >= 0; i--) {
    const root = roots[i];
    if (root) emitItem(root, 0, true, false);
  }
  return out;
}

/**
 * 選択レイヤーの直上（同じチェーンの `indexInChain + 1`）を挿入先として返す。
 * 「背景」行を明示選択中（`backgroundSelected && selectedId === null`）のレイヤー文書では背景直上（Root 先頭 `at: 0`）、
 * 未選択時は Root 末尾（`at: null`）。
 */
export function insertTargetAboveLayer(
  layers: EditLayerTreeDto | null | undefined,
  selectedId: number | null,
  backgroundSelected = false,
): { target: EditChainTargetDto; at: number | null } {
  const selected = findLayer(layers, selectedId);
  if (!selected) {
    if (backgroundSelected && isLayerDocument(layers)) {
      return { target: { type: 'root' }, at: 0 };
    }
    return { target: { type: 'root' }, at: null };
  }
  return { target: selected.chain, at: selected.indexInChain + 1 };
}

/** 指定レイヤーおよびその全子孫（グループ子・クリップ子）にロックされたものが含まれるか。 */
export function subtreeHasLocked(layers: EditLayerTreeDto, rootId: number): boolean {
  const byId = new Map(layers.layers.map((l) => [l.id, l]));
  const stack = [rootId];
  const seen = new Set<number>();
  while (stack.length > 0) {
    const id = stack.pop()!;
    if (seen.has(id)) continue;
    seen.add(id);
    const l = byId.get(id);
    if (!l) continue;
    if (l.locked) return true;
    for (const child of layers.layers) {
      if (
        (child.chain.type === 'group' && child.chain.node === id) ||
        (child.chain.type === 'clip' && child.chain.node === id)
      ) {
        stack.push(child.id);
      }
    }
  }
  return false;
}

/** `ancestorId` が `nodeId` と同一またはその祖先（`parent` チェーン）か。 */
export function isAncestorOrSelf(
  layers: EditLayerTreeDto,
  ancestorId: number,
  nodeId: number,
): boolean {
  const byId = new Map(layers.layers.map((l) => [l.id, l]));
  let cur: number | null = nodeId;
  let hops = 0;
  while (cur !== null && hops <= layers.layers.length + 1) {
    if (cur === ancestorId) return true;
    cur = byId.get(cur)?.parent ?? null;
    hops++;
  }
  return false;
}

/** 部分木の高さ（リーフ＝0、1 段子を持つグループ／クリップ基底＝1）。 */
export function subtreeHeight(layers: EditLayerTreeDto, rootId: number): number {
  const childrenByParent = new Map<number, number[]>();
  for (const l of layers.layers) {
    if (l.parent !== null) {
      const arr = childrenByParent.get(l.parent);
      if (arr) arr.push(l.id);
      else childrenByParent.set(l.parent, [l.id]);
    }
  }
  const seen = new Set<number>();
  const dfs = (id: number): number => {
    if (seen.has(id)) return 0;
    seen.add(id);
    const kids = childrenByParent.get(id);
    if (!kids || kids.length === 0) return 0;
    let best = 0;
    for (const k of kids) {
      best = Math.max(best, 1 + dfs(k));
    }
    return best;
  };
  return dfs(rootId);
}

/** 挿入先チェーンに置かれる子の `depth`（Root＝0、Group/Clip＝親 depth + 1）。存在しなければ null。 */
export function childDepthOf(layers: EditLayerTreeDto, target: EditChainTargetDto): number | null {
  if (target.type === 'root') return 0;
  const parent = findLayer(layers, target.node);
  return parent ? parent.depth + 1 : null;
}

/** 自身または任意の祖先グループ／基底がロックされているか（M22 段 6 M1）。 */
export function isLayerEffectivelyLocked(
  layers: EditLayerTreeDto | null | undefined,
  layer: EditLayerSummaryDto | null | undefined,
): boolean {
  if (!layer) return false;
  if (layer.locked) return true;
  if (!layers) return false;
  const seen = new Set<number>([layer.id]);
  let cur = layer.parent;
  while (cur !== null && !seen.has(cur)) {
    seen.add(cur);
    const parent = findLayer(layers, cur);
    if (!parent) break;
    if (parent.locked) return true;
    cur = parent.parent;
  }
  return false;
}

/** `ChainTarget::Clip` の子レイヤーになれるか（Rust `move_layer` / `promote_standalone_to_blend` と 1:1 一致）。 */
function canBeClippedChild(layer: EditLayerSummaryDto): boolean {
  if (layer.kind === 'passThroughGroup' || layer.clippedBase) return false;
  if (layer.standalone) {
    const op = layer.opName ?? '';
    if (!op.startsWith('adjust.') && !op.startsWith('filter.')) return false;
  }
  return true;
}

/** クリッピングマスクを作成／解除できるか（Rust `set_layer_clipped` と 1:1 一致）。 */
export function canToggleClip(
  layers: EditLayerTreeDto | null | undefined,
  layer: EditLayerSummaryDto | null,
): boolean {
  if (!layers || !layer || layer.locked) return false;
  if (layer.clipped) {
    if (layer.chain.type !== 'clip') return false;
    const base = findLayer(layers, layer.chain.node);
    if (!base) return false;
    // Unclip は `move_layer(..., base.chain, base.index_in_chain + 1)` を呼ぶため、基底の親グループロック等も 1:1 検証
    return canMoveLayer(layers, layer.id, base.chain, base.indexInChain + 1);
  }
  if (!canBeClippedChild(layer)) return false;
  if (layer.indexInChain === 0) return false;
  const chain = chainItemsOf(layers, layer.chain);
  const below = chain[layer.indexInChain - 1];
  if (!below || below.locked) return false;
  if (
    !below.clippedBase &&
    below.kind !== 'pixel' &&
    below.kind !== 'image' &&
    below.kind !== 'isolatedGroup' &&
    below.kind !== 'text' &&
    below.kind !== 'shape'
  ) {
    return false;
  }
  const baseDepth = childDepthOf(layers, { type: 'clip', node: below.id });
  if (baseDepth === null || baseDepth + subtreeHeight(layers, layer.id) >= MAX_LAYER_DEPTH) {
    return false;
  }
  return true;
}

/** 指定 ID 群を 1 操作でグループ化できるか（Rust `group_layers` と 1:1 一致）。 */
export function canGroupLayers(
  layers: EditLayerTreeDto | null | undefined,
  ids: readonly number[],
): boolean {
  if (!layers || ids.length === 0) return false;
  const unique = Array.from(new Set(ids));
  let chain: EditChainTargetDto | null = null;
  let maxSubH = 0;
  for (const id of unique) {
    const l = findLayer(layers, id);
    if (!l || l.locked) return false;
    if (chain === null) chain = l.chain;
    else if (!sameChainTarget(chain, l.chain)) return false;
    maxSubH = Math.max(maxSubH, subtreeHeight(layers, id));
  }
  if (!chain) return false;
  const baseDepth = childDepthOf(layers, chain);
  return baseDepth !== null && baseDepth + maxSubH + 1 < MAX_LAYER_DEPTH;
}

/** グループを解除できるか（Rust `ungroup_layer` と 1:1 一致）。 */
export function canUngroupLayer(
  layers: EditLayerTreeDto | null | undefined,
  layer: EditLayerSummaryDto | null,
): boolean {
  if (!layers || !layer || !isGroupLayer(layer)) return false;
  if (layer.locked || layer.clippedBase) return false;
  if (
    layer.kind === 'isolatedGroup' &&
    (layer.resizeNode !== null ||
      layer.transformNode !== null ||
      layer.warpNode !== null ||
      layer.liquifyNode !== null ||
      (layer.effectsNode ?? null) !== null)
  ) {
    return false;
  }
  if (layer.chain.type === 'clip') {
    const children = chainItemsOf(layers, { type: 'group', node: layer.id });
    if (children.some((c) => c.kind === 'passThroughGroup' || c.clippedBase)) {
      return false;
    }
  }
  return true;
}

/** レイヤーを削除できるか（Rust `remove_layer` と 1:1 一致）。 */
export function canRemoveLayer(
  layers: EditLayerTreeDto | null | undefined,
  layer: EditLayerSummaryDto | null,
): boolean {
  if (!layers || !layer) return false;
  return !subtreeHasLocked(layers, layer.id);
}

/** 下のレイヤーと結合できるか（Rust `merge_down` と 1:1 一致）。 */
export function canMergeDown(
  layers: EditLayerTreeDto | null | undefined,
  layer: EditLayerSummaryDto | null,
  isRecipeMode: boolean,
): boolean {
  if (isRecipeMode || !layers || !layer) return false;
  if (layer.clipped || subtreeHasLocked(layers, layer.id)) return false;
  if (layer.chain.type === 'root' && layer.indexInChain === 0) return true;
  if (layer.indexInChain === 0) return false;
  const chain = chainItemsOf(layers, layer.chain);
  const below = chain[layer.indexInChain - 1];
  if (!below || subtreeHasLocked(layers, below.id)) return false;
  if (below.kind === 'adjustment' || below.kind === 'passThroughGroup') return false;
  return true;
}

/** 複数選択レイヤーを結合できるか（Rust `merge_layers` と 1:1 一致）。 */
export function canMergeLayers(
  layers: EditLayerTreeDto | null | undefined,
  ids: readonly number[],
  isRecipeMode: boolean,
): boolean {
  if (isRecipeMode || !layers) return false;
  const unique = Array.from(new Set(ids));
  if (unique.length < 2) return false;
  let chain: EditChainTargetDto | null = null;
  for (const id of unique) {
    const l = findLayer(layers, id);
    if (!l || subtreeHasLocked(layers, id)) return false;
    if (l.kind === 'adjustment' || l.kind === 'passThroughGroup') return false;
    if (chain === null) chain = l.chain;
    else if (!sameChainTarget(chain, l.chain)) return false;
  }
  return chain !== null;
}

/** 画像を統合（平坦化）できるか（Rust `flatten_layers` と 1:1 一致）。 */
export function canFlattenLayers(
  layers: EditLayerTreeDto | null | undefined,
  isRecipeMode: boolean,
): boolean {
  if (isRecipeMode || !layers || layers.layers.length === 0) return false;
  return !layers.layers.some((l) => l.locked);
}

/** `Step::MoveLayer` が有効かつ非 noop か（Rust `move_layer` と 1:1 一致）。 */
export function canMoveLayer(
  layers: EditLayerTreeDto | null | undefined,
  layerId: number,
  target: EditChainTargetDto,
  at: number,
): boolean {
  if (!layers || at < 0) return false;
  const layer = findLayer(layers, layerId);
  if (!layer || layer.locked) return false;

  if (target.type !== 'root' && isAncestorOrSelf(layers, layerId, target.node)) {
    return false;
  }
  const baseDepth = childDepthOf(layers, target);
  if (baseDepth === null || baseDepth + subtreeHeight(layers, layerId) >= MAX_LAYER_DEPTH) {
    return false;
  }

  if (sameChainTarget(target, layer.chain) && at === layer.indexInChain) {
    return false;
  }

  if (target.type === 'group') {
    const group = findLayer(layers, target.node);
    if (!group || !isGroupLayer(group) || group.locked) return false;
  } else if (target.type === 'clip') {
    if (!canBeClippedChild(layer)) return false;
    const base = findLayer(layers, target.node);
    if (!base || base.locked) return false;
    if (
      !base.clippedBase &&
      base.kind !== 'pixel' &&
      base.kind !== 'image' &&
      base.kind !== 'isolatedGroup' &&
      base.kind !== 'text' &&
      base.kind !== 'shape'
    ) {
      return false;
    }
  }

  const destLen = chainItemsOf(layers, target).length;
  const maxAt = sameChainTarget(target, layer.chain) ? Math.max(0, destLen - 1) : destLen;
  return at <= maxAt;
}

/** D&D ドロップ候補と視覚インジケータ。 */
export interface LayerDropPlan {
  target: EditChainTargetDto;
  /** 切り離し後の挿入先チェーン 0 始まり添字（`Step::MoveLayer.at`）。 */
  at: number;
  indicator: {
    rowIndex: number;
    kind: 'before' | 'after' | 'into';
  };
}

/**
 * ドラッグ中レイヤー `dragId` を、表示行 `overIndex`（縦位置割合 `ratioY ∈ [0, 1]`）へ
 * ドロップしたときの `Step::MoveLayer` 引数と視覚インジケータを返す。無効／循環／noop なら null。
 */
export function computeLayerDropTarget(
  rows: readonly VisibleLayerRow[],
  layers: EditLayerTreeDto | null | undefined,
  dragId: number,
  overIndex: number,
  ratioY: number,
): LayerDropPlan | null {
  if (!layers || overIndex < 0 || overIndex >= rows.length) return null;
  const src = findLayer(layers, dragId);
  const overRow = rows[overIndex];
  if (!src || !overRow || overRow.layer.id === dragId) return null;

  const over = overRow.layer;
  const adjustAt = (target: EditChainTargetDto, rawAt: number): number =>
    sameChainTarget(target, src.chain) && src.indexInChain < rawAt ? rawAt - 1 : rawAt;

  const tryPlan = (
    target: EditChainTargetDto,
    rawAt: number,
    indicatorKind: 'before' | 'after' | 'into',
  ): LayerDropPlan | null => {
    const at = adjustAt(target, rawAt);
    if (!canMoveLayer(layers, dragId, target, at)) return null;
    return { target, at, indicator: { rowIndex: overIndex, kind: indicatorKind } };
  };

  // グループ行の中央（25%〜75%）はグループ内最前面へ格納
  if (overRow.isGroup && ratioY >= 0.25 && ratioY <= 0.75) {
    const groupTarget: EditChainTargetDto = { type: 'group', node: over.id };
    const childLen = chainItemsOf(layers, groupTarget).length;
    return tryPlan(groupTarget, childLen, 'into');
  }

  // 行の上半分：前面側へ挿入（視覚青線位置と実挿入先を 100% 一致させる。M22 段 6 C1）
  const upperThreshold = overRow.isGroup ? 0.25 : 0.5;
  if (ratioY < upperThreshold) {
    // `ClippedBase` の直上は「最背面クリップ子と基底の境界」なので `Clip(over.id)` の at = 0 へ挿入（不可なら null）
    if (over.clippedBase) {
      return tryPlan({ type: 'clip', node: over.id }, 0, 'before');
    }
    const direct = tryPlan(over.chain, over.indexInChain + 1, 'before');
    if (direct) return direct;
    // 最前面クリップ子の上端のみ視覚上「基底の直上（親チェーン）」と一致するため、Clip に入れない対象を親チェーンへ逃がせる
    if (over.chain.type === 'clip') {
      const clipItems = chainItemsOf(layers, over.chain);
      if (over.indexInChain === clipItems.length - 1) {
        const base = findLayer(layers, over.chain.node);
        if (base) {
          return tryPlan(base.chain, base.indexInChain + 1, 'before');
        }
      }
    }
    return null;
  }

  // 展開中で子を持つグループの下端（>75%）はグループ内最前面へ格納
  if (overRow.isGroup && !overRow.collapsed && overRow.hasChildren) {
    const groupTarget: EditChainTargetDto = { type: 'group', node: over.id };
    const childLen = chainItemsOf(layers, groupTarget).length;
    return tryPlan(groupTarget, childLen, 'after');
  }

  // 行の下半分：背面側（indexInChain）へ挿入
  return tryPlan(over.chain, over.indexInChain, 'after');
}
