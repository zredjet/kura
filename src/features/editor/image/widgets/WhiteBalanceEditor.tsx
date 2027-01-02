import { useEffect } from 'react';

import { EyedropperIcon } from '../../../../components/icons/EyedropperIcon';
import { editorCore } from '../../../../i18n/ja/editor/core';
import type { EditNodeDto } from '../../../../ipc/edit';
import { autoAdjustNode, sendParam, useEditorStore } from '../../editorStore';
import { opName, paramLabel, paramsOf } from '../../opsCatalog';
import { cancelWhiteBalancePick, toggleWhiteBalancePick, useImageStore } from '../imageStore';
import styles from './Widgets.module.css';
import { GradientSliderRow } from './widgetUtils';

const t = editorCore.whiteBalance;

function readNum(v: unknown): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : 0;
}

/**
 * ホワイトバランス専用部品（`adjust.white_balance`、M19 段 7）：
 * - ［グレー点スポイト］トグル（下流が逆写像不能なら自動でノード入力比較を開いて `inNodeSpace: true`）
 * - ［自動］ボタン（1 枚画像時のみ）
 * - 色温度・色かぶりグラデーションスライダー（スポイトの `0.1` 刻み値を潰さないよう `step={0.1}`）
 */
export function WhiteBalanceEditor({ node }: { node: EditNodeDto }) {
  const open = useEditorStore((s) => s.phase === 'open');
  const sourceKind = useEditorStore((s) => s.source?.kind ?? null);
  const frameCount = useImageStore((s) => s.view?.frames.length ?? 0);
  const picking = useImageStore((s) => s.whiteBalancePick?.node === node.id);

  // このノードの展開が閉じたらスポイト待機も解除する
  useEffect(
    () => () => {
      if (useImageStore.getState().whiteBalancePick?.node === node.id) {
        cancelWhiteBalancePick();
      }
    },
    [node.id],
  );

  const params = paramsOf(node);
  const temperature = readNum(params.temperature);
  const tint = readNum(params.tint);
  const canAuto = sourceKind === 'image' && frameCount <= 1;

  return (
    <div className={styles.widget}>
      <div className={styles.actionRow}>
        <button
          type="button"
          className={styles.smallBtn}
          aria-pressed={picking}
          disabled={!open}
          onClick={() => toggleWhiteBalancePick(node.id)}
        >
          <EyedropperIcon size={13} strokeWidth={2} />
          <span>{picking ? t.eyedropperActive : t.eyedropper}</span>
        </button>
        {canAuto && (
          <button
            type="button"
            className={styles.smallBtn}
            disabled={!open}
            aria-label={editorCore.autoAdjustLabel(opName('adjust.white_balance'))}
            onClick={() => autoAdjustNode(node.id)}
          >
            {editorCore.autoAdjust}
          </button>
        )}
      </div>

      <GradientSliderRow
        key={`${node.id}:temperature`}
        label={paramLabel('adjust.white_balance', 'temperature')}
        leftLabel={t.cool}
        rightLabel={t.warm}
        value={temperature}
        min={-100}
        max={100}
        step={0.1}
        trackClass={styles.trackWbTemp}
        centerTick
        send={(g) => sendParam(node.id, 'temperature', g)}
      />
      <GradientSliderRow
        key={`${node.id}:tint`}
        label={paramLabel('adjust.white_balance', 'tint')}
        leftLabel={t.green}
        rightLabel={t.magenta}
        value={tint}
        min={-100}
        max={100}
        step={0.1}
        trackClass={styles.trackWbTint}
        centerTick
        send={(g) => sendParam(node.id, 'tint', g)}
      />
    </div>
  );
}
