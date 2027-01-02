import { useState } from 'react';

import { Select } from '../../../components/Select/Select';
import { editorAudio } from '../../../i18n/ja/editor/audio';
import editorStyles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import styles from './Audio.module.css';
import { sendBandRegions, useAudioStore } from './audioStore';
import {
  BAND_EDIT_CHANNELS,
  BAND_EDIT_FEATHER_MS_MAX,
  BAND_EDIT_FEATHER_MS_MIN,
  BAND_EDIT_FEATHER_OCT_MAX,
  BAND_EDIT_FEATHER_OCT_MIN,
  BAND_EDIT_GAIN_MAX,
  BAND_EDIT_GAIN_MIN,
  type BandEditChannel,
  type BandEditRegion,
  MAX_BAND_REGIONS,
  bandRegionDetail,
  parseBandRegionsExact,
  patchBandRegionField,
} from './bandEditMath';

const tb = editorAudio.bandEdit;

function RegionNumberField({
  label,
  value,
  min,
  max,
  step,
  digits,
  onCommit,
}: {
  label: string;
  value: number;
  min: number;
  max: number;
  step: number;
  digits: number;
  onCommit: (v: number) => void;
}) {
  const [text, setText] = useState<string | null>(null);
  const commit = () => {
    if (text === null) return;
    const v = Number(text);
    setText(null);
    if (Number.isFinite(v)) onCommit(Math.min(max, Math.max(min, v)));
  };
  return (
    <label className={editorStyles.paramRow}>
      <span className={editorStyles.paramLabel}>{label}</span>
      <input
        className={styles.eqNumber}
        type="number"
        min={min}
        max={max}
        step={step}
        value={text ?? value.toFixed(digits)}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === 'Enter') commit();
        }}
      />
    </label>
  );
}

/**
 * `audio.band_edit` v1 の `regions` 引数専用インスペクタ（右パネル。M34a）。
 * 領域の一覧表示・選択・利得 / 時間フェザー / 周波数フェザー / チャンネル編集・削除を 1 Undo 単位で行う。
 */
export function BandEditRegionsField({ node }: { node: number }) {
  const params = useEditorStore((s) => s.doc.nodes[node]?.params);
  const localRegions = useAudioStore((s) => s.bandRegionsLocal[node]?.regions);
  const nodeView = useAudioStore((s) => s.view?.nodes.find((n) => n.id === node));
  const rate = useAudioStore(
    (s) =>
      s.view?.nodes.find((n) => n.id === node)?.inRate ?? s.view?.rate ?? s.source?.rate ?? 48_000,
  );
  const inChannels = nodeView?.inChannels ?? useAudioStore.getState().view?.channels ?? 2;
  const isMono = inChannels <= 1;
  const regions = localRegions ?? parseBandRegionsExact(params);
  const [selected, setSelected] = useState<number | null>(regions.length > 0 ? 0 : null);
  const activeIndex = selected !== null && selected < regions.length ? selected : null;
  const active = activeIndex !== null ? regions[activeIndex] : undefined;

  const commitRegions = (next: BandEditRegion[]) => {
    sendBandRegions(node, next);
  };

  const patchRegion = (index: number, patch: Partial<BandEditRegion>) => {
    const cur = regions[index];
    if (!cur) return;
    const next = regions.map((r, i) => (i === index ? patchBandRegionField(r, patch) : r));
    commitRegions(next);
  };

  const removeRegion = (index: number) => {
    const next = regions.filter((_, i) => i !== index);
    commitRegions(next);
    setSelected(next.length === 0 ? null : Math.min(index, next.length - 1));
  };

  return (
    <div className={styles.eqBands}>
      <p className={styles.eqBandsHead}>{tb.regionCount(regions.length, MAX_BAND_REGIONS)}</p>
      {regions.length === 0 ? (
        <p className={editorStyles.note}>{tb.regionsEmpty}</p>
      ) : (
        <div className={styles.eqTable} role="list" aria-label={tb.regionsLabel}>
          {regions.map((r, i) => (
            <div key={i} className={styles.eqRow} role="listitem">
              <button
                type="button"
                className={styles.eqRowButton}
                aria-pressed={i === activeIndex}
                data-band-region-row={i}
                onClick={(e) => {
                  // WKWebView は押したボタンへ自動でフォーカスを移さないため明示的に移す
                  e.currentTarget.focus();
                  setSelected(i);
                }}
              >
                <span className={styles.eqIndex}>{i + 1}</span>
                <span>{bandRegionDetail(r, rate, tb.channels)}</span>
              </button>
            </div>
          ))}
        </div>
      )}
      {regions.length >= MAX_BAND_REGIONS && (
        <p className={editorStyles.note}>{tb.regionsFull(MAX_BAND_REGIONS)}</p>
      )}
      {active && activeIndex !== null && (
        <div className={styles.eqSelected} role="group" aria-label={`${activeIndex + 1}`}>
          <RegionNumberField
            key={`${activeIndex}:gain`}
            label={`${tb.gain}（dB）`}
            value={active.gainDb}
            min={BAND_EDIT_GAIN_MIN}
            max={BAND_EDIT_GAIN_MAX}
            step={1}
            digits={1}
            onCommit={(v) => patchRegion(activeIndex, { gainDb: v })}
          />
          <RegionNumberField
            key={`${activeIndex}:featherMs`}
            label={`${tb.featherMs}（ms）`}
            value={active.featherMs}
            min={BAND_EDIT_FEATHER_MS_MIN}
            max={BAND_EDIT_FEATHER_MS_MAX}
            step={1}
            digits={1}
            onCommit={(v) => patchRegion(activeIndex, { featherMs: v })}
          />
          <RegionNumberField
            key={`${activeIndex}:featherOct`}
            label={`${tb.featherOct}（oct）`}
            value={active.featherOct}
            min={BAND_EDIT_FEATHER_OCT_MIN}
            max={BAND_EDIT_FEATHER_OCT_MAX}
            step={0.05}
            digits={2}
            onCommit={(v) => patchRegion(activeIndex, { featherOct: v })}
          />
          <label className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>{tb.channel}</span>
            <Select
              value={isMono ? 'all' : active.channel}
              options={BAND_EDIT_CHANNELS.map((c) => ({
                value: c,
                label: tb.channels[c],
                disabled: isMono && c !== 'all',
              }))}
              onChange={(v) => patchRegion(activeIndex, { channel: v as BandEditChannel })}
            />
          </label>
          <button
            type="button"
            className={styles.eqRemove}
            data-band-region-remove=""
            onClick={() => removeRegion(activeIndex)}
          >
            {tb.removeRegion}
          </button>
        </div>
      )}
    </div>
  );
}
