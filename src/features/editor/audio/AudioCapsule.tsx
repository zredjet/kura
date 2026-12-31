import { type ReactNode, useState } from 'react';

import { FadeIcon } from '../../../components/icons/FadeIcon';
import { RepeatIcon } from '../../../components/icons/RepeatIcon';
import { ScissorsIcon } from '../../../components/icons/ScissorsIcon';
import { SelectRangeIcon } from '../../../components/icons/SelectRangeIcon';
import { Select } from '../../../components/Select/Select';
import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { ja } from '../../../i18n/ja';
import editorStyles from '../Editor.module.css';
import { sendParam, useEditorStore } from '../editorStore';
import { paramsOf } from '../opsCatalog';
import styles from './Audio.module.css';
import {
  AUDIO_TOOLS,
  type AudioTool,
  applyBandSelection,
  autoTrimSilence,
  cancelTrim,
  clearBandSelection,
  openEqMatch,
  setBandEditDraft,
  setSelection,
  setSpectroTool,
  toggleBypass,
  useAudioStore,
  useEqMatchBlocked,
  useSpectrumEdit,
} from './audioStore';
import {
  BAND_EDIT_CHANNELS,
  BAND_EDIT_DEFAULT_FFT,
  BAND_EDIT_FEATHER_MS_MAX,
  BAND_EDIT_FEATHER_MS_MIN,
  BAND_EDIT_FEATHER_OCT_MAX,
  BAND_EDIT_FEATHER_OCT_MIN,
  BAND_EDIT_GAIN_MAX,
  BAND_EDIT_GAIN_MIN,
  type BandEditChannel,
  bandRegionBadge,
  resolveBandChannelForChannels,
} from './bandEditMath';
import { EqMatchDialog } from './EqMatchDialog';
import {
  clearLoop,
  confirmTrim,
  createSeamlessLoop,
  fadeLengths,
  findOptimalLoopPoints,
  sealHandle,
  selectAudioTool,
  selectionToLoop,
  selectionToTrim,
  setFade,
  setLoop,
  setSnapZero,
  setTrimFrame,
} from './audioTools';
import { bandSummary, useEqBands } from './EqBandsField';
import { reusableLoopCrossfadeNode, targetNode } from './handles';
import { TimeField } from './TimeField';
import { Transport } from './Transport';

const t = ja.editor.audio;

const TOOL_ICONS: Record<AudioTool, ReactNode> = {
  select: <SelectRangeIcon size={16} />,
  trim: <ScissorsIcon size={16} />,
  fade: <FadeIcon size={16} />,
  loop: <RepeatIcon size={16} />,
};

/** ツールの切り替え（選択 S・切り詰め T・フェード F・ループ R。下のカプセルの上の段）。 */
export function AudioToolSwitch() {
  const tool = useAudioStore((s) => s.tool);
  const open = useEditorStore((s) => s.phase === 'open');
  const editBusy = useAudioEditBusy();
  return (
    <div className={styles.toolSwitch} role="group" aria-label={ja.editor.tools}>
      {AUDIO_TOOLS.map((id) => {
        const label = ja.editor.withKey(t.toolNames[id], t.toolKeys[id]);
        return (
          <button
            key={id}
            type="button"
            className={styles.tool}
            aria-label={label}
            title={label}
            aria-pressed={tool === id}
            disabled={!open || editBusy}
            onClick={() => selectAudioTool(id)}
          >
            {TOOL_ICONS[id]}
          </button>
        );
      })}
    </div>
  );
}

/** 音声エディタ全体の排他処理中か（無音自動トリム走査中・ループ点探索中など）。 */
function useAudioEditBusy(): boolean {
  const mlBusy = useEditorStore((s) => s.mlBusy);
  const autoTrimBusy = useAudioStore((s) => s.autoTrimBusy);
  const loopSnapBusy = useAudioStore((s) => s.loopSnapBusy);
  return mlBusy || autoTrimBusy || loopSnapBusy;
}

/** 無音自動トリムボタンの実行可否・処理中状態（M27 段 3）。 */
function useAutoTrimSilenceState(): { disabled: boolean; busy: boolean } {
  const open = useEditorStore((s) => s.phase === 'open');
  const saving = useEditorStore((s) => s.status?.saving != null);
  const needsReopen = useEditorStore((s) => s.status?.needsReopen === true);
  const pendingSteps = useEditorStore((s) => s.pendingSteps);
  const mlBusy = useEditorStore((s) => s.mlBusy);
  const frames = useAudioStore((s) => s.view?.frames ?? 0);
  const solving = useAudioStore((s) => s.view?.solving ?? null);
  const busy = useAudioStore((s) => s.autoTrimBusy);
  return {
    busy,
    disabled:
      !open ||
      saving ||
      needsReopen ||
      pendingSteps ||
      mlBusy ||
      busy ||
      frames <= 0 ||
      solving !== null,
  };
}

/** 選択：始め・終わり、［選択の範囲に切り詰める］［選択をループにする］［無音を自動トリム］。 */
function SelectFields({ rate, frames }: { rate: number; frames: number }) {
  const sel = useAudioStore((s) => s.selection);
  const has = sel !== null && sel.end > sel.start;
  const editBusy = useAudioEditBusy();
  const autoTrim = useAutoTrimSilenceState();
  return (
    <>
      <TimeField
        label={t.start}
        frames={sel?.start ?? null}
        rate={rate}
        max={frames}
        disabled={editBusy}
        onValue={(f) => setSelection({ start: f, end: Math.max(f + 1, sel?.end ?? frames) })}
      />
      <TimeField
        label={t.end}
        frames={sel?.end ?? null}
        rate={rate}
        max={frames}
        disabled={editBusy}
        onValue={(f) => setSelection({ start: Math.min(f - 1, sel?.start ?? 0), end: f })}
      />
      <button
        type="button"
        className={editorStyles.pill}
        aria-label={t.selectionToTrim}
        title={t.selectionToTrim}
        disabled={!has || editBusy}
        onClick={selectionToTrim}
      >
        {t.selectionToTrimShort}
      </button>
      <button
        type="button"
        className={editorStyles.pill}
        aria-label={t.selectionToLoop}
        title={t.selectionToLoop}
        disabled={!has || editBusy}
        onClick={selectionToLoop}
      >
        {t.selectionToLoopShort}
      </button>
      <button
        type="button"
        className={editorStyles.pill}
        disabled={autoTrim.disabled}
        onClick={() => void autoTrimSilence()}
      >
        {autoTrim.busy ? t.autoTrimSilenceBusy : t.autoTrimSilence}
      </button>
    </>
  );
}

/** 切り詰め：始め・終わり、使い方の一言、「やめる（esc）」「切り詰める（↵）」「無音を自動トリム」。 */
function TrimFields({ rate }: { rate: number }) {
  const trim = useAudioStore((s) => s.trim);
  const editBusy = useAudioEditBusy();
  const autoTrim = useAutoTrimSilenceState();
  if (!trim) return null;
  const b = trim.bounds;
  return (
    <>
      {b !== null && (
        <>
          <TimeField
            label={t.start}
            frames={trim.start}
            rate={rate}
            max={b - 1}
            disabled={editBusy}
            onValue={(f) => setTrimFrame(f, trim.end)}
          />
          <TimeField
            label={t.end}
            frames={trim.end}
            rate={rate}
            min={1}
            max={b}
            disabled={editBusy}
            onValue={(f) => setTrimFrame(trim.start, f)}
          />
        </>
      )}
      <button type="button" className={editorStyles.pill} disabled={editBusy} onClick={cancelTrim}>
        {t.trimCancel}
      </button>
      <button
        type="button"
        className={`${editorStyles.pill} ${editorStyles.pillPrimary}`}
        disabled={b === null || editBusy}
        onClick={confirmTrim}
      >
        {t.trimConfirm}
      </button>
      <button
        type="button"
        className={editorStyles.pill}
        disabled={b === null || autoTrim.disabled}
        onClick={() => void autoTrimSilence()}
      >
        {autoTrim.busy ? t.autoTrimSilenceBusy : t.autoTrimSilence}
      </button>
      <span className={styles.toolHint}>{b === null ? t.trimWaiting : t.trimHint}</span>
    </>
  );
}

/** フェード：フェードイン・フェードアウトの長さ、曲線のセグメント。 */
function FadeFields({ rate, frames }: { rate: number; frames: number }) {
  // 手元の値・表示の結果が変わるたびに長さを読み直す
  useAudioStore((s) => s.local);
  useAudioStore((s) => s.view?.nodes);
  const editBusy = useAudioEditBusy();
  const lengths = fadeLengths();
  const node = useEditorStore((s) => targetNode(s.doc, s.selected, 'audio.fade'));
  const curve = useEditorStore((s) => {
    const n = node === null ? undefined : s.doc.nodes[node];
    const c = n ? paramsOf(n).curve : null;
    return typeof c === 'string' ? c : 'linear';
  });
  const fadeOps = ja.editor.ops['audio.fade'];
  return (
    <>
      <TimeField
        label={t.fadeIn}
        frames={lengths.fadeIn}
        rate={rate}
        max={frames}
        disabled={editBusy}
        onValue={(f) => setFade('in', f)}
        onSeal={sealHandle}
      />
      <TimeField
        label={t.fadeOut}
        frames={lengths.fadeOut}
        rate={rate}
        max={frames}
        disabled={editBusy}
        onValue={(f) => setFade('out', frames - f)}
        onSeal={sealHandle}
      />
      <Segmented
        label={t.curve}
        value={curve}
        disabled={node === null || editBusy}
        options={['linear', 'equalPower'].map((v) => ({
          value: v,
          label: fadeOps?.values?.curve?.[v] ?? v,
        }))}
        onChange={(v) => {
          if (node !== null) sendParam(node, 'curve', { kind: 'set', value: v });
        }}
      />
      {lengths.fadeIn === 0 && lengths.fadeOut === 0 && (
        <span className={styles.toolHint}>{t.fadeHint}</span>
      )}
    </>
  );
}

/** クロスフェード長の下書き文字列を数値へ解析する（空・範囲外・非有限は null）。 */
function parseFadeMsDraft(raw: string): number | null {
  const trimmed = raw.trim();
  if (trimmed === '') return null;
  const v = Number(trimmed);
  if (!Number.isFinite(v) || v < 0 || v > 10_000) return null;
  return v;
}

/** ループ：始め・終わり、［ループ点を消す］、「ゼロ交差に吸着」、［最適ループ点を探す］、［シームレスループを作成］。 */
function LoopFields({ rate, frames }: { rate: number; frames: number }) {
  const loop = useAudioStore((s) =>
    s.local && 'loop' in s.local ? (s.local.loop ?? null) : (s.view?.loop ?? null),
  );
  const selection = useAudioStore((s) => s.selection);
  const view = useAudioStore((s) => s.view);
  const sourceRate = useAudioStore((s) => s.source?.rate);
  const solving = useAudioStore((s) => s.view?.solving ?? null);
  const snap = useAudioStore((s) => s.snapZero);
  const loopSnapBusy = useAudioStore((s) => s.loopSnapBusy);
  const loopCurveHint = useAudioStore((s) => s.loopCurveHint);
  const editBusy = useAudioEditBusy();
  const phase = useEditorStore((s) => s.phase);
  const pendingSteps = useEditorStore((s) => s.pendingSteps);
  const lutBusy = useEditorStore((s) => s.lutBusy);
  const saving = useEditorStore((s) => s.status?.saving != null);
  const needsReopen = useEditorStore((s) => s.status?.needsReopen === true);
  const provisional = useEditorStore((s) => s.status?.provisional === true);
  const doc = useEditorStore((s) => s.doc);
  const reusableId = reusableLoopCrossfadeNode(doc, view, sourceRate);
  const reusableParams = reusableId === null ? null : doc.nodes[reusableId]?.params;
  const reusableFadeMs =
    reusableParams &&
    typeof reusableParams === 'object' &&
    !Array.isArray(reusableParams) &&
    typeof reusableParams.fadeMs === 'number' &&
    Number.isFinite(reusableParams.fadeMs)
      ? Math.min(10_000, Math.max(0, reusableParams.fadeMs))
      : 50;
  const reusableCurve: 'equalPower' | 'linear' =
    reusableParams &&
    typeof reusableParams === 'object' &&
    !Array.isArray(reusableParams) &&
    reusableParams.curve === 'linear'
      ? 'linear'
      : 'equalPower';
  const syncKey = reusableId === null ? 'none' : `${reusableId}:${reusableFadeMs}:${reusableCurve}`;

  const [fadeMsText, setFadeMsText] = useState<string>(() =>
    reusableId !== null ? String(reusableFadeMs) : '50',
  );
  const [lastValidFadeMs, setLastValidFadeMs] = useState<number>(() =>
    reusableId !== null ? reusableFadeMs : 50,
  );
  const [curve, setCurve] = useState<'equalPower' | 'linear'>(() =>
    reusableId !== null ? reusableCurve : 'equalPower',
  );
  const [prevSyncKey, setPrevSyncKey] = useState<string>(syncKey);
  if (prevSyncKey !== syncKey) {
    setPrevSyncKey(syncKey);
    if (reusableId !== null) {
      setFadeMsText(String(reusableFadeMs));
      setLastValidFadeMs(reusableFadeMs);
      setCurve(reusableCurve);
    }
  }
  const [prevHintSeq, setPrevHintSeq] = useState<number>(loopCurveHint?.seq ?? 0);
  if (loopCurveHint && loopCurveHint.seq !== prevHintSeq) {
    setPrevHintSeq(loopCurveHint.seq);
    setCurve(loopCurveHint.curve);
  }

  const parsedFadeMs = parseFadeMsDraft(fadeMsText);
  const activeSpan = loop ?? (selection && selection.end > selection.start ? selection : null);
  const blocked =
    phase !== 'open' ||
    editBusy ||
    pendingSteps ||
    lutBusy ||
    saving ||
    needsReopen ||
    provisional ||
    solving !== null;
  const fadeFrames =
    rate > 0 && parsedFadeMs !== null && parsedFadeMs > 0
      ? Math.floor((parsedFadeMs * rate) / 1000 + 0.5)
      : 0;
  const halfLoop = activeSpan ? Math.floor((activeSpan.end - activeSpan.start) / 2) : 0;
  const shortIntro = activeSpan !== null && activeSpan.start < fadeFrames;
  const shortLoop = activeSpan !== null && halfLoop < fadeFrames;
  const loopWarn =
    activeSpan && fadeFrames > 0
      ? activeSpan.start === 0
        ? t.loopCrossfade.hintStartZero
        : shortIntro && shortLoop
          ? t.loopCrossfade.hintShortBoth
          : shortIntro
            ? t.loopCrossfade.hintShortIntro
            : shortLoop
              ? t.loopCrossfade.hintShortLoop
              : null
      : null;
  return (
    <>
      <TimeField
        label={t.start}
        frames={loop?.start ?? null}
        rate={rate}
        max={frames - 1}
        disabled={editBusy || loopSnapBusy}
        onValue={(f) => setLoop({ start: f, end: Math.max(f + 1, loop?.end ?? frames) })}
        onSeal={sealHandle}
      />
      <TimeField
        label={t.end}
        frames={loop?.end ?? null}
        rate={rate}
        min={1}
        max={frames}
        disabled={editBusy || loopSnapBusy}
        onValue={(f) => setLoop({ start: Math.min(f - 1, loop?.start ?? 0), end: f })}
        onSeal={sealHandle}
      />
      <button
        type="button"
        className={editorStyles.pill}
        disabled={!loop || editBusy || loopSnapBusy}
        onClick={clearLoop}
      >
        {t.loopClear}
      </button>
      <label className={editorStyles.switchLabel}>
        <Switch checked={snap} disabled={editBusy || loopSnapBusy} onChange={setSnapZero} />
        {t.snapZero}
      </label>
      <button
        type="button"
        className={editorStyles.pill}
        data-loop-snap-find=""
        disabled={!activeSpan || blocked || loopSnapBusy}
        onClick={() => void findOptimalLoopPoints()}
      >
        {loopSnapBusy ? t.loopSnap.busy : t.loopSnap.button}
      </button>
      <div className={styles.loopXfadeGroup}>
        <label className={styles.bandField}>
          <span>{t.loopCrossfade.fadeMs}</span>
          <input
            className={styles.bandNumber}
            type="number"
            min={0}
            max={10000}
            step={1}
            value={fadeMsText}
            aria-label={t.loopCrossfade.fadeMs}
            disabled={editBusy || loopSnapBusy}
            onChange={(e) => {
              const raw = e.target.value;
              setFadeMsText(raw);
              const parsed = parseFadeMsDraft(raw);
              if (parsed !== null) {
                setLastValidFadeMs(parsed);
              }
            }}
            onBlur={() => {
              if (parseFadeMsDraft(fadeMsText) === null) {
                setFadeMsText(String(lastValidFadeMs));
              }
            }}
          />
          <span>ms</span>
        </label>
        <Segmented
          label={t.loopCrossfade.curve}
          value={curve}
          disabled={editBusy || loopSnapBusy}
          options={[
            { value: 'equalPower', label: t.loopCrossfade.equalPower },
            { value: 'linear', label: t.loopCrossfade.linear },
          ]}
          onChange={(v) => setCurve(v as 'equalPower' | 'linear')}
        />
        <button
          type="button"
          className={`${editorStyles.pill} ${editorStyles.pillPrimary}`}
          data-loop-crossfade-create=""
          disabled={!activeSpan || blocked || loopSnapBusy || parsedFadeMs === null}
          onClick={() => {
            if (parsedFadeMs !== null) {
              createSeamlessLoop(parsedFadeMs, curve);
            }
          }}
        >
          {t.loopCrossfade.button}
        </button>
      </div>
      {loopWarn && <span className={styles.loopHintWarn}>{loopWarn}</span>}
      {!loop && !loopWarn && <span className={styles.toolHint}>{t.loopHint}</span>}
    </>
  );
}

/**
 * 下のガラスのカプセル（再生バーの位置）を 2 段にする：上の段に再生の操作とツールの切り替え、下の段に今のツールの欄（時刻
 * の欄は時間で入れ、下にサンプルの位置。使い方の一言は欄の下の行）。左下・右下の表示と重ならない領域の中に置く。
 */
/**
 * スペクトルのときの下の段（M17 段 5）：選んだバンドの読み（文字だけ）と使い方の一言（カプセルの幅は増やさず、一言は
 * その幅で省略する）。面の読み上げ（`aria-describedby`）も同じ読みを使う。
 */
function SpectrumFields() {
  // 面が修正するバンドの列（サイドチェーンは外して聞かない。M18 段 5）
  const { node, sidechain } = useSpectrumEdit();
  const bypass = useAudioStore((s) => s.bypass);
  const editBusy = useAudioEditBusy();
  const audition = useAudioStore((s) => s.view?.audition ?? null);
  // 外した音を用意している間（長い音声のストリーミング求解。それまでは外していない音を鳴らす）
  const preparing =
    bypass !== null && audition?.node === bypass && audition.phase.type === 'solving'
      ? audition.phase.progress
      : null;
  const ts = ja.editor.audio.spectrum;
  const eqMatchBlocked = useEqMatchBlocked();
  return (
    <div className={styles.specFields}>
      <span id={SPECTRUM_READING_ID} className={styles.specReading}>
        {node === null ? ts.usage : <BandReading node={node} />}
      </span>
      {node !== null && !sidechain && (
        <button
          type="button"
          className={editorStyles.pill}
          aria-pressed={bypass !== null}
          disabled={editBusy}
          onClick={toggleBypass}
        >
          {ts.bypass}
        </button>
      )}
      {!sidechain && (
        <button
          type="button"
          className={editorStyles.pill}
          data-eq-match-open=""
          disabled={eqMatchBlocked}
          onClick={() => openEqMatch(node)}
        >
          {t.eqMatch.button}
        </button>
      )}
      {node !== null && (
        <span className={styles.specUsage}>
          {preparing !== null ? ts.bypassPreparing(`${Math.floor(preparing * 100)}%`) : ts.usage}
        </span>
      )}
      {/* 読み上げは用意している間かどうかだけ（進捗の % が変わるたびに読まない） */}
      <span className={styles.srOnly} aria-live="polite">
        {preparing !== null ? ts.bypassPreparingSpoken : ''}
      </span>
    </div>
  );
}

/** 選んだバンドの読み。 */
function BandReading({ node }: { node: number }) {
  const bands = useEqBands(node);
  const band = useAudioStore((s) => s.eqBand);
  const b = band === null ? undefined : bands[band];
  return <>{b && band !== null ? bandSummary(b, band) : ja.editor.audio.spectrum.noBand}</>;
}

/** 選んだバンドの読みの要素の ID（面の `aria-describedby`）。 */
export const SPECTRUM_READING_ID = 'kura-spectrum-reading';

/** スペクトログラム面の帯域選択（消しゴム）ツールの欄（M34a）。 */
function SpectrogramBandFields({ rate }: { rate: number }) {
  const sel = useAudioStore((s) => s.bandSelection);
  const draft = useAudioStore((s) => s.bandEditDraft);
  const outChannels = useAudioStore((s) => s.view?.channels ?? s.source?.channels ?? 2);
  const editBusy = useAudioEditBusy();
  const tb = t.bandEdit;
  const hasSel = sel !== null && sel.endFrame > sel.startFrame && sel.highHz > sel.lowHz;
  const isMono = outChannels <= 1;
  const effectiveChannel = resolveBandChannelForChannels(draft.channel, outChannels);
  const showAllChIndicator =
    (sel?.allChannelsFallback ?? false) || (outChannels > 2 && effectiveChannel === 'all');
  const shortDuration =
    hasSel && rate > 0 && sel.endFrame - sel.startFrame < BAND_EDIT_DEFAULT_FFT / 4;
  const hintParts: string[] = [];
  if (hasSel) {
    hintParts.push(bandRegionBadge(sel, rate));
    if (showAllChIndicator) hintParts.push(tb.allChannelsIndicator);
    if (sel.clampedToMaxHz) hintParts.push(tb.clampedFreqHint);
    if (shortDuration) hintParts.push(tb.shortDurationHint);
  } else {
    hintParts.push(tb.hint);
    if (showAllChIndicator) hintParts.push(tb.allChannelsIndicator);
  }
  return (
    <div className={styles.bandBar}>
      <div className={styles.bandPresets} role="group" aria-label={tb.gain}>
        {(
          [
            [-120, tb.presetErase],
            [-24, tb.presetCut24],
            [-12, tb.presetCut12],
          ] as const
        ).map(([db, label]) => (
          <button
            key={db}
            type="button"
            className={editorStyles.pill}
            aria-pressed={Math.abs(draft.gainDb - db) < 0.05}
            disabled={editBusy}
            onClick={() => setBandEditDraft({ gainDb: db })}
          >
            {label}
          </button>
        ))}
      </div>
      <label className={styles.bandField}>
        <span>{tb.gain}</span>
        <input
          type="range"
          min={BAND_EDIT_GAIN_MIN}
          max={BAND_EDIT_GAIN_MAX}
          step={1}
          value={draft.gainDb}
          aria-label={tb.gain}
          disabled={editBusy}
          onChange={(e) => setBandEditDraft({ gainDb: Number(e.target.value) })}
        />
        <span className={styles.bandVal}>
          {draft.gainDb > 0 ? `+${draft.gainDb}` : draft.gainDb} dB
        </span>
      </label>
      <label className={styles.bandField}>
        <span>{tb.featherMs}</span>
        <input
          className={styles.bandNumber}
          type="number"
          min={BAND_EDIT_FEATHER_MS_MIN}
          max={BAND_EDIT_FEATHER_MS_MAX}
          step={1}
          value={draft.featherMs}
          aria-label={tb.featherMs}
          disabled={editBusy}
          onChange={(e) => {
            const v = Number(e.target.value);
            if (Number.isFinite(v)) {
              setBandEditDraft({
                featherMs: Math.min(
                  BAND_EDIT_FEATHER_MS_MAX,
                  Math.max(BAND_EDIT_FEATHER_MS_MIN, v),
                ),
              });
            }
          }}
        />
        <span>ms</span>
      </label>
      <label className={styles.bandField}>
        <span>{tb.featherOct}</span>
        <input
          className={styles.bandNumber}
          type="number"
          min={BAND_EDIT_FEATHER_OCT_MIN}
          max={BAND_EDIT_FEATHER_OCT_MAX}
          step={0.05}
          value={draft.featherOct}
          aria-label={tb.featherOct}
          disabled={editBusy}
          onChange={(e) => {
            const v = Number(e.target.value);
            if (Number.isFinite(v)) {
              setBandEditDraft({
                featherOct: Math.min(
                  BAND_EDIT_FEATHER_OCT_MAX,
                  Math.max(BAND_EDIT_FEATHER_OCT_MIN, v),
                ),
              });
            }
          }}
        />
        <span>oct</span>
      </label>
      <Select
        value={effectiveChannel}
        aria-label={tb.channel}
        disabled={editBusy}
        options={BAND_EDIT_CHANNELS.map((c) => ({
          value: c,
          label: tb.channels[c],
          disabled: isMono && c !== 'all',
        }))}
        onChange={(v) =>
          setBandEditDraft({ channel: v as BandEditChannel }, { manualChannel: true })
        }
      />
      <button
        type="button"
        className={`${editorStyles.pill} ${editorStyles.pillPrimary}`}
        data-band-apply=""
        disabled={!hasSel || editBusy}
        onClick={() => applyBandSelection()}
      >
        {tb.apply}
      </button>
      {hasSel && (
        <button
          type="button"
          className={editorStyles.pill}
          disabled={editBusy}
          onClick={() => clearBandSelection()}
        >
          {tb.clear}
        </button>
      )}
      <span className={styles.toolHint}>{hintParts.join(' · ')}</span>
    </div>
  );
}

/** スペクトログラム面のツールトグル（時間選択 / 帯域選択（消しゴム）、ショートカット E）。 */
function SpectrogramToolToggle() {
  const spectroTool = useAudioStore((s) => s.spectroTool);
  const editBusy = useAudioEditBusy();
  const tb = t.bandEdit;
  return (
    <Segmented
      label={tb.toolLabel}
      value={spectroTool}
      disabled={editBusy}
      options={[
        { value: 'select', label: tb.toolTime },
        {
          value: 'band',
          label: tb.toolBand,
          title: ja.editor.withKey(tb.toolBand, tb.toolBandKey),
        },
      ]}
      onChange={(v) => setSpectroTool(v as 'select' | 'band')}
    />
  );
}

export function AudioCapsule() {
  const tool = useAudioStore((s) => s.tool);
  const face = useAudioStore((s) => s.face);
  const spectroTool = useAudioStore((s) => s.spectroTool);
  const rate = useAudioStore((s) => s.view?.rate ?? 0);
  const frames = useAudioStore((s) => s.view?.frames ?? 0);
  return (
    <>
      <div
        className={`${editorStyles.capsule} ${styles.capsule}`}
        data-editor-capsule=""
        role="toolbar"
        aria-label={ja.editor.toolSettings}
      >
        <div className={styles.capsuleRow}>
          <Transport />
          {face === 'spectrogram' ? <SpectrogramToolToggle /> : <AudioToolSwitch />}
        </div>
        <div className={styles.toolFields}>
          {face === 'spectrum' && <SpectrumFields />}
          {face === 'spectrogram' && spectroTool === 'band' && (
            <SpectrogramBandFields rate={rate} />
          )}
          {((face === 'wave' && tool === 'select') ||
            (face === 'spectrogram' && spectroTool === 'select')) && (
            <SelectFields rate={rate} frames={frames} />
          )}
          {face === 'wave' && tool === 'trim' && <TrimFields rate={rate} />}
          {face === 'wave' && tool === 'fade' && <FadeFields rate={rate} frames={frames} />}
          {face === 'wave' && tool === 'loop' && <LoopFields rate={rate} frames={frames} />}
        </div>
      </div>
      <EqMatchDialog />
    </>
  );
}
