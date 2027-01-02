import type { EditNodeDto } from '../../../../ipc/edit';
import type { ParamFieldOverrides } from '../../OpsPanel';
import { hasCustomOpBody, opUiPresentation } from '../../opPresentation';
import { ChannelMixerEditor } from './ChannelMixerEditor';
import { ColorBalanceEditor } from './ColorBalanceEditor';
import { CurvesEditor } from './CurvesEditor';
import { LevelsEditor } from './LevelsEditor';
import { RotateEditor } from './RotateEditor';
import { WhiteBalanceEditor } from './WhiteBalanceEditor';

/** この操作に専用部品があるか（OpsPanel が汎用 `ParamFields` の代わりに差し込む判定用。`opPresentation.ts` 単一ソース）。 */
export function hasImageCustomBody(op: string): boolean {
  return hasCustomOpBody(op);
}

/** 6 種の専用調整・回転部品の振り分け（M19 段 7・ADR-304）。 */
export function ImageOpBody({ node }: { node: EditNodeDto }) {
  const pres = opUiPresentation(node.op);
  if (pres.body.kind !== 'custom') return null;
  switch (pres.body.panelId) {
    case 'curves':
      return <CurvesEditor node={node} />;
    case 'levels':
      return <LevelsEditor node={node} />;
    case 'colorBalance':
      return <ColorBalanceEditor node={node} />;
    case 'channelMixer':
      return <ChannelMixerEditor node={node} />;
    case 'whiteBalance':
      return <WhiteBalanceEditor node={node} />;
    case 'rotate':
      return <RotateEditor node={node} />;
  }
}

/** 画像エディタの操作本体差し込み設定（`OpsPanel`・案 L4 フローティング編集パネルで共有）。 */
export const IMAGE_PARAM_FIELDS: ParamFieldOverrides = {
  // mask.fill / mask.erase の不透明度は「調整」タブ下端・マスクタブとも 0..100% の OpacityRow へ統一する
  hidden: (op, key) => (op === 'mask.fill' || op === 'mask.erase') && key === 'opacity',
  hasCustomBody: hasImageCustomBody,
  customBody: ImageOpBody,
};
