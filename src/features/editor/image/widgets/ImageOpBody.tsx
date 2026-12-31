import type { EditNodeDto } from '../../../../ipc/edit';
import type { ParamFieldOverrides } from '../../OpsPanel';
import { ChannelMixerEditor } from './ChannelMixerEditor';
import { ColorBalanceEditor } from './ColorBalanceEditor';
import { CurvesEditor } from './CurvesEditor';
import { LevelsEditor } from './LevelsEditor';
import { RotateEditor } from './RotateEditor';
import { WhiteBalanceEditor } from './WhiteBalanceEditor';

/** 専用調整・回転部品を持つ操作 ID の集合。 */
const CUSTOM_IMAGE_OPS: ReadonlySet<string> = new Set([
  'adjust.curves',
  'adjust.levels',
  'adjust.color_balance',
  'adjust.channel_mixer',
  'adjust.white_balance',
  'image.rotate',
]);

/** この操作に専用部品があるか（OpsPanel が汎用 `ParamFields` の代わりに差し込む判定用）。 */
export function hasImageCustomBody(op: string): boolean {
  return CUSTOM_IMAGE_OPS.has(op);
}

/** 6 種の専用調整・回転部品の振り分け（M19 段 7）。 */
export function ImageOpBody({ node }: { node: EditNodeDto }) {
  switch (node.op) {
    case 'adjust.curves':
      return <CurvesEditor node={node} />;
    case 'adjust.levels':
      return <LevelsEditor node={node} />;
    case 'adjust.color_balance':
      return <ColorBalanceEditor node={node} />;
    case 'adjust.channel_mixer':
      return <ChannelMixerEditor node={node} />;
    case 'adjust.white_balance':
      return <WhiteBalanceEditor node={node} />;
    case 'image.rotate':
      return <RotateEditor node={node} />;
    default:
      return null;
  }
}

/** 画像エディタの操作本体差し込み設定（`OpsPanel`・案 L4 フローティング編集パネルで共有）。 */
export const IMAGE_PARAM_FIELDS: ParamFieldOverrides = {
  // mask.fill / mask.erase の不透明度は「調整」タブ下端・マスクタブとも 0..100% の OpacityRow へ統一する
  hidden: (op, key) => (op === 'mask.fill' || op === 'mask.erase') && key === 'opacity',
  hasCustomBody: hasImageCustomBody,
  customBody: ImageOpBody,
};
