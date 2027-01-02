import { useState } from 'react';

import { PlusIcon } from '../../../components/icons/PlusIcon';
import { Select } from '../../../components/Select/Select';
import { Switch } from '../../../components/Switch/Switch';
import { editorAudio } from '../../../i18n/ja/editor/audio';
import { EQ_LIMITS } from '../../../ipc/editConstants';
import editorStyles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import styles from './Audio.module.css';
import {
  openEqMatch,
  sendEqBands,
  setEqBand,
  toggleSolo,
  useAudioStore,
  useEqMatchBlocked,
  useEqPort,
} from './audioStore';
import {
  BAND_CHANNELS,
  BAND_TYPES,
  type BandType,
  type EqBand,
  type EqDynamic,
  canMove,
  clampDynamic,
  clampFreq,
  clampGain,
  clampQ,
  dbText,
  freqText,
  hasGain,
  hasQ,
  hasSlope,
  nearestSlope,
  newBell,
  newDynamic,
  readEq,
  readEqOf,
  withType,
} from './eqModel';

const ts = editorAudio.spectrum;

/** ノードの今のバンドの列（ヘッドの文書 ＋ 手元の値。コンプレッサーはサイドチェーンのフィルタ。M18 段 5）。 */
export function useEqBands(node: number): EqBand[] {
  const op = useEditorStore((s) => s.doc.nodes[node]?.op);
  const params = useEditorStore((s) => s.doc.nodes[node]?.params);
  const local = useAudioStore((s) => s.eqLocal);
  return local && local.node === node ? local.bands : readEqOf(op, params).bands;
}

/** バンドの内容（「ベル · 2.80 kHz · −5.0 dB · Q 6.00」）。 */
export function bandDetail(b: EqBand): string {
  const parts = [ts.bandTypes[b.type], freqText(b.freq)];
  if (hasGain(b.type)) parts.push(dbText(b.gainDb));
  if (hasSlope(b.type)) parts.push(ts.slopeValue(b.slope));
  else if (hasQ(b.type)) parts.push(`Q ${b.q.toFixed(2)}`);
  if (b.channel !== 'all') parts.push(ts.bandChannels[b.channel]);
  if (b.dynamic) parts.push(ts.dynamic);
  if (!b.enabled) parts.push(ts.off);
  return parts.join(' · ');
}

/** バンドの読み（「バンド 3」と全角の空白のあとに「ベル · 2.80 kHz · −5.0 dB · Q 6.00」。カプセルの下の段と面の読み上げ）。 */
export function bandSummary(b: EqBand, index: number): string {
  return ts.bandReading(index + 1, bandDetail(b));
}

/** 数の欄（Enter か離れたときに確定する）。 */
function NumberField({
  label,
  value,
  step,
  format,
  onCommit,
}: {
  label: string;
  value: number;
  step: number;
  format: (v: number) => string;
  onCommit: (v: number) => void;
}) {
  const [text, setText] = useState<string | null>(null);
  const commit = () => {
    if (text === null) return;
    const v = Number(text);
    setText(null);
    if (Number.isFinite(v)) onCommit(v);
  };
  return (
    <label className={editorStyles.paramRow}>
      <span className={editorStyles.paramLabel}>{label}</span>
      <input
        className={styles.eqNumber}
        type="number"
        step={step}
        value={text ?? format(value)}
        onChange={(e) => setText(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === 'Enter') commit();
        }}
      />
    </label>
  );
}

/** 動きの 5 つの欄（しきい値・動く幅・アタック・リリース・比。M18 段 4）。範囲に収めて確定する。 */
function DynamicFields({
  value,
  onCommit,
}: {
  value: EqDynamic;
  onCommit: (d: EqDynamic) => void;
}) {
  const field = (key: keyof EqDynamic, label: string, step: number, digits: number) => (
    <NumberField
      key={key}
      label={label}
      value={value[key]}
      step={step}
      format={(v) => v.toFixed(digits)}
      onCommit={(v) => onCommit({ ...value, [key]: clampDynamic(key, v) })}
    />
  );
  return (
    <div role="group" aria-label={ts.dynamic}>
      {field('thresholdDb', ts.dynamicThreshold, 0.5, 1)}
      {field('rangeDb', ts.dynamicRange, 0.5, 1)}
      {field('attackMs', ts.dynamicAttack, 0.1, 1)}
      {field('releaseMs', ts.dynamicRelease, 1, 0)}
      {field('ratio', ts.dynamicRatio, 0.1, 1)}
    </div>
  );
}

/**
 * イコライザのバンドの列の欄（右パネル。M17 段 5）：「n バンドのうち m が有効」・バンドの表（行は `<button>`。キーと
 * 読み上げの経路。8 行を超えたら表の中でスクロール）・［＋ バンドを追加］・選んだバンドの欄・［バンドを消す］。値の欄は
 * 右パネルだけ（面の点は飾り）。行のキー（↑↓ でバンドを移る・⌫ でバンドを消す）は `audioKeys`。
 */
export function EqBandsField({ node }: { node: number }) {
  const bands = useEqBands(node);
  // 直線位相は動きと組めない（Rust の推論が拒否する。§18.8）：動きのないバンドには足せない（あるものは外せる）
  const linear = useEditorStore((s) => readEq(s.doc.nodes[node]?.params).phase === 'linear');
  const selected = useAudioStore((s) => s.eqBand);
  const { rate } = useEqPort();
  const soloOn = useAudioStore((s) => s.soloOn);
  // ソロはスペクトルの面のとき（波形のときは押せない：押しても面がないので切れる）
  const onSpectrum = useAudioStore((s) => s.face === 'spectrum');
  const enabledCount = bands.filter((b) => b.enabled).length;
  const full = bands.length >= EQ_LIMITS.maxBands;
  const band = selected === null ? undefined : bands[selected];
  const replace = (index: number, next: EqBand) =>
    sendEqBands(
      node,
      bands.map((b, i) => (i === index ? next : b)),
      'set',
    );
  const set = (index: number, patch: Partial<EqBand>) => {
    const b = bands[index];
    if (b) replace(index, { ...b, ...patch });
  };
  // 動き（M18 段 4）：オフにすると `dynamic` を外す（書かない）
  const setDynamic = (index: number, d: EqDynamic | undefined) => {
    const b = bands[index];
    if (!b) return;
    const next: EqBand = { ...b };
    if (d) next.dynamic = d;
    else delete next.dynamic;
    replace(index, next);
  };
  const eqMatchBlocked = useEqMatchBlocked();
  return (
    <div className={styles.eqBands}>
      <p className={styles.eqBandsHead}>{ts.bandCount(bands.length, enabledCount)}</p>
      <div className={styles.eqTable} role="list" aria-label={ts.bands}>
        {bands.map((b, i) => (
          <div key={i} className={styles.eqRow} role="listitem">
            <button
              type="button"
              className={styles.eqRowButton}
              aria-pressed={i === selected}
              data-eq-band-row={i}
              data-eq-node={node}
              onClick={(e) => {
                // WebKit は押したボタンにフォーカスを移さない：移さないと次の ⌫ が行に届かず、コアの「操作を消す」になる
                e.currentTarget.focus();
                setEqBand(i);
              }}
            >
              <span className={styles.eqIndex}>{i + 1}</span>
              <span>{bandDetail(b)}</span>
            </button>
            <Switch
              checked={b.enabled}
              aria-label={ts.bandEnabled(i + 1)}
              onChange={(on) => set(i, { enabled: on })}
            />
          </div>
        ))}
      </div>
      <div className={styles.eqActions}>
        <button
          type="button"
          className={styles.eqAdd}
          data-eq-band-add=""
          disabled={full}
          onClick={() => {
            sendEqBands(node, [...bands, newBell(1_000, 0)], 'set');
            setEqBand(bands.length);
          }}
        >
          <PlusIcon size={14} strokeWidth={2} />
          {ts.addBand}
        </button>
        <button
          type="button"
          className={styles.eqAdd}
          data-eq-match-open=""
          disabled={eqMatchBlocked}
          onClick={() => openEqMatch(node)}
        >
          {editorAudio.eqMatch.button}
        </button>
      </div>
      {full && <p className={editorStyles.note}>{ts.bandsFull(EQ_LIMITS.maxBands)}</p>}
      {band && selected !== null && (
        <div className={styles.eqSelected} role="group" aria-label={bandSummary(band, selected)}>
          <label className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>{ts.bandType}</span>
            <Select
              value={band.type}
              options={BAND_TYPES.map((v) => ({ value: v, label: ts.bandTypes[v] }))}
              onChange={(v) => replace(selected, withType(band, v as BandType))}
            />
          </label>
          <NumberField
            label={ts.freq}
            value={band.freq}
            step={1}
            format={(v) => (v >= 100 ? v.toFixed(0) : v.toFixed(1))}
            onCommit={(v) => set(selected, { freq: clampFreq(v, rate) })}
          />
          {hasGain(band.type) && (
            <NumberField
              label={ts.gain}
              value={band.gainDb}
              step={0.1}
              format={(v) => v.toFixed(1)}
              onCommit={(v) => set(selected, { gainDb: clampGain(v) })}
            />
          )}
          {hasQ(band.type) && (
            <NumberField
              label="Q"
              value={band.q}
              step={0.01}
              format={(v) => v.toFixed(2)}
              onCommit={(v) => set(selected, { q: clampQ(v, band.type) })}
            />
          )}
          {hasSlope(band.type) && (
            <label className={editorStyles.paramRow}>
              <span className={editorStyles.paramLabel}>{ts.slope}</span>
              <Select
                value={String(band.slope)}
                options={EQ_LIMITS.slopes.map((v) => ({
                  value: String(v),
                  label: ts.slopeValue(v),
                }))}
                onChange={(v) => set(selected, { slope: nearestSlope(Number(v)) })}
              />
            </label>
          )}
          <label className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>{ts.bandChannel}</span>
            <Select
              value={band.channel}
              options={BAND_CHANNELS.map((v) => ({ value: v, label: ts.bandChannels[v] }))}
              onChange={(v) => set(selected, { channel: v as EqBand['channel'] })}
            />
          </label>
          {canMove(band.type) && (
            <div className={editorStyles.paramRow}>
              <span className={editorStyles.paramLabel}>{ts.dynamic}</span>
              <Switch
                checked={band.dynamic !== undefined}
                disabled={linear && band.dynamic === undefined}
                aria-label={ts.dynamicSwitch}
                onChange={(on) => setDynamic(selected, on ? newDynamic() : undefined)}
              />
            </div>
          )}
          {canMove(band.type) && linear && <p className={editorStyles.note}>{ts.dynamicLinear}</p>}
          {canMove(band.type) && band.dynamic && (
            <DynamicFields value={band.dynamic} onCommit={(d) => setDynamic(selected, d)} />
          )}
          <button
            type="button"
            className={editorStyles.pill}
            aria-pressed={soloOn}
            disabled={band.type === 'tilt' || !onSpectrum}
            title={onSpectrum ? ts.soloHint : ts.soloSpectrumOnly}
            onClick={toggleSolo}
          >
            {ts.solo}
          </button>
          <button
            type="button"
            className={styles.eqRemove}
            onClick={() => {
              setEqBand(null);
              sendEqBands(
                node,
                bands.filter((_, i) => i !== selected),
                'set',
              );
            }}
          >
            {ts.removeBand}
          </button>
        </div>
      )}
    </div>
  );
}
