/**
 * 画素形式の拡張（`Gray* → Rgb*` および `Indexed8 → Rgba8`）の判定（M19 段 7。docs/editing.md §19.7・§19.9）。
 *
 * - スタック上のバッジと理由注記は、エンジンが `Plan::space_chain` から導出した `EditImageViewDto.nodes` を正本とする。
 *   `image.convert` を除く有効ノードのうち、最初に `Gray* → Rgb*` または `Indexed8 → Rgba8` へ広げる 1 ノードだけに付ける。
 * - 「操作を追加」の事前バッジは、挿入位置の画素形式から「この操作を足して動かすと広がる」操作へ事前に表示する。
 */

import type { EditImageNodeInfoDto } from '../../../ipc/edit';
import { findUnitForNode, parseBackboneUnits } from '../backboneUnits';
import type { EditorDoc } from '../editorStore';

/** 形式拡張の種類。 */
export type WidenKind = 'grayToRgb' | 'indexedToRgba';

/** スタック上で最初に形式拡張を起こしたノードの情報。 */
export interface FirstWidenInfo {
  nodeId: number;
  kind: WidenKind;
  inFormat: string;
  outFormat: string;
}

const GRAY_FORMATS: ReadonlySet<string> = new Set(['gray8', 'grayA8', 'gray16', 'grayA16']);
const RGB_FORMATS: ReadonlySet<string> = new Set(['rgb8', 'rgba8', 'rgb16', 'rgba16']);

/** グレースケール系画素形式か。 */
export function isGrayFormat(fmt: string | null | undefined): boolean {
  return typeof fmt === 'string' && GRAY_FORMATS.has(fmt);
}

/** RGB / RGBA 系画素形式か。 */
export function isRgbFormat(fmt: string | null | undefined): boolean {
  return typeof fmt === 'string' && RGB_FORMATS.has(fmt);
}

/**
 * `view.nodes`（`Plan::space_chain` 由来）から、`image.convert` を除く有効ノードのうち
 * 最初に `Gray* → Rgb*` または `Indexed8 → Rgba8` へ広げる 1 メインチェーン単位（代表 `repId`）だけを特定する。
 */
export function findFirstWidenNode(
  doc: EditorDoc,
  viewNodes: readonly EditImageNodeInfoDto[] | null | undefined,
): FirstWidenInfo | null {
  if (!viewNodes || viewNodes.length === 0) return null;
  const byId = new Map<number, EditImageNodeInfoDto>();
  for (const info of viewNodes) byId.set(info.id, info);
  const units = parseBackboneUnits(doc);
  for (const unit of units) {
    const rep = doc.nodes[unit.repId];
    if (!rep || !rep.enabled || rep.op === 'image.convert') continue;
    const info = byId.get(unit.repId) ?? byId.get(unit.primaryId);
    if (!info || !info.inFormat || !info.outFormat) continue;
    if (isGrayFormat(info.inFormat) && isRgbFormat(info.outFormat)) {
      return {
        nodeId: unit.repId,
        kind: 'grayToRgb',
        inFormat: info.inFormat,
        outFormat: info.outFormat,
      };
    }
    if (info.inFormat === 'indexed8' && isRgbFormat(info.outFormat)) {
      return {
        nodeId: unit.repId,
        kind: 'indexedToRgba',
        inFormat: info.inFormat,
        outFormat: info.outFormat,
      };
    }
  }
  return null;
}

/**
 * 「操作を追加」の挿入位置（選択中のメインチェーン単位の直後、未選択は末尾）における入力画素形式を求める。
 */
export function insertFormatAt(
  selected: number | null,
  viewFormat: string | null | undefined,
  viewNodes: readonly EditImageNodeInfoDto[] | null | undefined,
  doc?: EditorDoc,
): string | null {
  if (selected !== null && viewNodes) {
    const unit = doc ? findUnitForNode(parseBackboneUnits(doc), selected) : null;
    const found =
      (unit ? viewNodes.find((n) => n.id === unit.repId) : undefined) ??
      viewNodes.find((n) => n.id === selected);
    if (found?.outFormat) return found.outFormat;
  }
  return viewFormat ?? null;
}

/** `Gray*` 入力を RGB へ広げうる操作（`image.convert` 除く。`kura-engine` の `widen()` 実装に一致）。 */
const GRAY_WIDENING_OPS: ReadonlySet<string> = new Set([
  'adjust.white_balance',
  'adjust.color_balance',
  'adjust.channel_mixer',
  'adjust.hsl',
  'adjust.curves',
  'adjust.levels',
  'adjust.lut_3d',
  'filter.noise',
]);

/** `Indexed8` 入力を `Rgba8` へ広げうる操作（`image.convert` 除く。`kura-engine` の `smooth_format` 実装に一致）。 */
const INDEXED_WIDENING_OPS: ReadonlySet<string> = new Set([
  'adjust.dehaze',
  'adjust.local_tone',
  'filter.gaussian_blur',
  'filter.unsharp_mask',
  'filter.vignette',
  'filter.noise',
  'image.liquify',
  'image.perspective',
  'image.rotate',
  'image.resize',
  'image.transform',
  'image.warp',
]);

/**
 * 「操作を追加」ポップオーバー用の事前拡張バッジ判定。
 * 挿入位置の画素形式に対して、追加・調整時に形式が広がる操作だけ `'grayToRgb'` / `'indexedToRgba'` を返す。
 */
export function predictAddWiden(
  opId: string,
  insertFormat: string | null | undefined,
): WidenKind | null {
  if (isGrayFormat(insertFormat) && GRAY_WIDENING_OPS.has(opId)) return 'grayToRgb';
  if (insertFormat === 'indexed8' && INDEXED_WIDENING_OPS.has(opId)) return 'indexedToRgba';
  return null;
}
