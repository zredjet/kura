import { useState } from 'react';

import { Switch } from '../../../../components/Switch/Switch';
import { editorCore } from '../../../../i18n/ja/editor/core';
import type { EditNodeDto } from '../../../../ipc/edit';
import editorStyles from '../../Editor.module.css';
import { sendParam } from '../../editorStore';
import { paramsOf } from '../../opsCatalog';
import styles from './Widgets.module.css';
import { GradientSliderRow } from './widgetUtils';

const t = editorCore.colorBalance;

type ToneBand = 'shadows' | 'midtones' | 'highlights';
const BANDS: readonly ToneBand[] = ['shadows', 'midtones', 'highlights'];

const BAND_KEYS: Record<ToneBand, readonly [string, string, string]> = {
  shadows: ['shadowsCyanRed', 'shadowsMagentaGreen', 'shadowsYellowBlue'],
  midtones: ['midtonesCyanRed', 'midtonesMagentaGreen', 'midtonesYellowBlue'],
  highlights: ['highlightsCyanRed', 'highlightsMagentaGreen', 'highlightsYellowBlue'],
};

function readNum(v: unknown): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : 0;
}

/**
 * カラーバランス専用部品（`adjust.color_balance`、M19 段 7）：
 * - シャドウ／中間調／ハイライト 3 階調タブ（非ゼロ値がある階調にドットマーク）
 * - シアン–レッド／マゼンタ–グリーン／イエロー–ブルー 3 スライダー（−100〜100）
 * - 輝度を保つスイッチ
 */
export function ColorBalanceEditor({ node }: { node: EditNodeDto }) {
  const [band, setBand] = useState<ToneBand>('midtones');
  const params = paramsOf(node);
  const [crKey, mgKey, ybKey] = BAND_KEYS[band];
  const preserveLuminosity = params.preserveLuminosity !== false;

  return (
    <div className={styles.widget}>
      <div className={`${styles.seg} ${styles.segFull}`} role="group" aria-label={t.band}>
        {BANDS.map((b) => {
          const [k1, k2, k3] = BAND_KEYS[b];
          const edited =
            readNum(params[k1]) !== 0 || readNum(params[k2]) !== 0 || readNum(params[k3]) !== 0;
          return (
            <button
              key={b}
              type="button"
              className={styles.segBtn}
              aria-pressed={band === b}
              onClick={() => setBand(b)}
            >
              <span>{t.bands[b]}</span>
              {edited && <span className={styles.editedDot} aria-hidden="true" />}
            </button>
          );
        })}
      </div>

      <GradientSliderRow
        key={`${node.id}:${crKey}`}
        label={t.cyanRed}
        leftLabel={t.cyan}
        rightLabel={t.red}
        value={readNum(params[crKey])}
        min={-100}
        max={100}
        step={1}
        trackClass={styles.trackCbCr}
        centerTick
        send={(g) => sendParam(node.id, crKey, g)}
      />
      <GradientSliderRow
        key={`${node.id}:${mgKey}`}
        label={t.magentaGreen}
        leftLabel={t.magenta}
        rightLabel={t.green}
        value={readNum(params[mgKey])}
        min={-100}
        max={100}
        step={1}
        trackClass={styles.trackCbMg}
        centerTick
        send={(g) => sendParam(node.id, mgKey, g)}
      />
      <GradientSliderRow
        key={`${node.id}:${ybKey}`}
        label={t.yellowBlue}
        leftLabel={t.yellow}
        rightLabel={t.blue}
        value={readNum(params[ybKey])}
        min={-100}
        max={100}
        step={1}
        trackClass={styles.trackCbYb}
        centerTick
        send={(g) => sendParam(node.id, ybKey, g)}
      />

      <label className={editorStyles.paramSwitch}>
        <Switch
          checked={preserveLuminosity}
          onChange={(on) => sendParam(node.id, 'preserveLuminosity', { kind: 'set', value: on })}
        />
        {t.preserveLuminosity}
      </label>
    </div>
  );
}
