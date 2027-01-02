import { useLayoutEffect, useRef, useState } from 'react';

import { Switch } from '../../../../components/Switch/Switch';
import { editorCore } from '../../../../i18n/ja/editor/core';
import type { EditNodeDto, JsonValue } from '../../../../ipc/edit';
import editorStyles from '../../Editor.module.css';
import { sendParam } from '../../editorStore';
import { paramsOf } from '../../opsCatalog';
import type { ParamGesture } from '../../paramSend';
import styles from './Widgets.module.css';
import { GradientSliderRow, useWidgetPending } from './widgetUtils';

const t = editorCore.channelMixer;
const tm = editorCore.mixer;

type ColorRowKey = 'red' | 'green' | 'blue';
type RowKey = ColorRowKey | 'gray';
const COLOR_ROWS: readonly ColorRowKey[] = ['red', 'green', 'blue'];

interface MixerRowValue {
  r: number;
  g: number;
  b: number;
  constant: number;
}

const DEFAULT_ROWS: Record<RowKey, MixerRowValue> = {
  red: { r: 100, g: 0, b: 0, constant: 0 },
  green: { r: 0, g: 100, b: 0, constant: 0 },
  blue: { r: 0, g: 0, b: 100, constant: 0 },
  gray: { r: 21.26, g: 71.52, b: 7.22, constant: 0 },
};

function readRow(v: JsonValue | undefined, key: RowKey): MixerRowValue {
  const def = DEFAULT_ROWS[key];
  if (!v || typeof v !== 'object' || Array.isArray(v)) return { ...def };
  const pick = (f: keyof MixerRowValue): number => {
    const n = v[f];
    return typeof n === 'number' && Number.isFinite(n) ? n : def[f];
  };
  return { r: pick('r'), g: pick('g'), b: pick('b'), constant: pick('constant') };
}

function isRowDefault(row: MixerRowValue, key: RowKey): boolean {
  const d = DEFAULT_ROWS[key];
  return row.r === d.r && row.g === d.g && row.b === d.b && row.constant === d.constant;
}

function sameRow(a: MixerRowValue, b: MixerRowValue): boolean {
  return a.r === b.r && a.g === b.g && a.b === b.b && a.constant === b.constant;
}

/**
 * チャンネルミキサー専用部品（`adjust.channel_mixer`、M19 段 7）：
 * - モノクロスイッチ
 * - カラー時：出力チャンネル（レッド／グリーン／ブルー）切替（非既定ドットマーク）
 * - R／G／B（−200〜200%）・定数（−100〜100%）スライダー＋入力欄（他項目の小数を保持）
 * - 合計 % 目安表示（100% から ±10% を超えて外れると警告色、ドラッグ中もリアルタイム更新：M3）
 */
export function ChannelMixerEditor({ node }: { node: EditNodeDto }) {
  const [colorCh, setColorCh] = useState<ColorRowKey>('red');
  const params = paramsOf(node);
  const monochrome = params.mode === 'monochrome';
  const rowKey: RowKey = monochrome ? 'gray' : colorCh;
  const docRow = readRow(params[rowKey], rowKey);
  const [pendingRow, setPendingRow] = useWidgetPending<MixerRowValue>(docRow, sameRow);
  const [dragRow, setDragRow] = useState<MixerRowValue | null>(null);
  const [trackedKey, setTrackedKey] = useState<RowKey>(rowKey);
  if (trackedKey !== rowKey) {
    setTrackedKey(rowKey);
    setPendingRow(null);
    setDragRow(null);
  }
  const row = trackedKey === rowKey ? (dragRow ?? pendingRow) : docRow;
  const latestRowRef = useRef<MixerRowValue>(row);
  useLayoutEffect(() => {
    latestRowRef.current = row;
  });

  const sendField = (field: keyof MixerRowValue, g: ParamGesture): number | null => {
    if (g.kind === 'drag') {
      const next: MixerRowValue = { ...latestRowRef.current, [field]: Number(g.value) };
      latestRowRef.current = next;
      setDragRow(next);
      return sendParam(node.id, rowKey, { kind: 'drag', value: { ...next } as JsonValue });
    }
    if (g.kind === 'release') {
      const committed = latestRowRef.current;
      setDragRow(null);
      const ticket = sendParam(node.id, rowKey, g);
      setPendingRow(committed, ticket);
      return ticket;
    }
    if (g.kind === 'cancel') {
      setDragRow(null);
      setPendingRow(null);
      latestRowRef.current = docRow;
      return sendParam(node.id, rowKey, g);
    }
    if (g.kind === 'nudge' || g.kind === 'set') {
      const next: MixerRowValue = { ...latestRowRef.current, [field]: Number(g.value) };
      latestRowRef.current = next;
      const ticket = sendParam(node.id, rowKey, {
        kind: g.kind,
        value: { ...next } as JsonValue,
      });
      setPendingRow(next, ticket);
      return ticket;
    }
    return sendParam(node.id, rowKey, g);
  };

  const sum = row.r + row.g + row.b + row.constant;
  const sumText = `${(Math.round(sum * 10) / 10).toFixed(1)}%`;
  const off = Math.abs(sum - 100) > 10;

  return (
    <div className={styles.widget}>
      <label className={editorStyles.paramSwitch}>
        <Switch
          checked={monochrome}
          onChange={(on) =>
            sendParam(node.id, 'mode', { kind: 'set', value: on ? 'monochrome' : 'color' })
          }
        />
        {t.monochrome}
      </label>

      {!monochrome && (
        <div
          className={`${styles.seg} ${styles.segFull}`}
          role="group"
          aria-label={t.outputChannel}
        >
          {COLOR_ROWS.map((ch) => {
            const edited = !isRowDefault(readRow(params[ch], ch), ch);
            const swatch =
              ch === 'red' ? styles.chRed : ch === 'green' ? styles.chGreen : styles.chBlue;
            return (
              <button
                key={ch}
                type="button"
                className={styles.segBtn}
                aria-pressed={colorCh === ch}
                onClick={() => setColorCh(ch)}
              >
                <span className={`${styles.chSwatch} ${swatch}`} aria-hidden="true" />
                <span>{t.channels[ch]}</span>
                {edited && <span className={styles.editedDot} aria-hidden="true" />}
              </button>
            );
          })}
        </div>
      )}

      <GradientSliderRow
        key={`${node.id}:${rowKey}:r`}
        label={tm.r}
        value={row.r}
        min={-200}
        max={200}
        step={1}
        unit="%"
        centerTick
        send={(g) => sendField('r', g)}
      />
      <GradientSliderRow
        key={`${node.id}:${rowKey}:g`}
        label={tm.g}
        value={row.g}
        min={-200}
        max={200}
        step={1}
        unit="%"
        centerTick
        send={(g) => sendField('g', g)}
      />
      <GradientSliderRow
        key={`${node.id}:${rowKey}:b`}
        label={tm.b}
        value={row.b}
        min={-200}
        max={200}
        step={1}
        unit="%"
        centerTick
        send={(g) => sendField('b', g)}
      />
      <GradientSliderRow
        key={`${node.id}:${rowKey}:constant`}
        label={tm.constant}
        value={row.constant}
        min={-100}
        max={100}
        step={1}
        unit="%"
        centerTick
        send={(g) => sendField('constant', g)}
      />

      <div className={styles.mixerSum} data-warn={off ? 'true' : 'false'}>
        <span>{t.total}</span>
        <span>{off ? `${sumText}（${t.totalWarn}）` : sumText}</span>
      </div>
    </div>
  );
}
