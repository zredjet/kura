/**
 * スペクトログラム帯域選択・帯域消しゴム（`audio.band_edit` v1。M34a）の純粋な座標変換・データ整形。
 *
 * - 縦軸の周波数変換は `spectrogramModel.ts::spectroFreqTicks` の 1/48 オクターブ対数式
 *   `at = (48 * log2(f / 20)) / bands` の厳密な逆写像を使う。
 * - 領域の上限・範囲定数は `crates/kura-engine/src/ops/audio/band_edit.rs` と一致させる。
 */

import type { EditSpectroChannelsDto, JsonValue } from '../../../ipc/edit';
import { dbText, freqText } from './eqModel';
import { timeText } from './timeText';

export const MAX_BAND_REGIONS = 64;
export const BAND_EDIT_DEFAULT_FFT = 2048;
export const BAND_EDIT_FREQ_MIN = 0;
export const BAND_EDIT_FREQ_MAX = 30_000;
export const BAND_EDIT_GAIN_MIN = -120;
export const BAND_EDIT_GAIN_MAX = 24;
export const BAND_EDIT_DEFAULT_GAIN = -120;
export const BAND_EDIT_FEATHER_MS_MIN = 0;
export const BAND_EDIT_FEATHER_MS_MAX = 200;
export const BAND_EDIT_DEFAULT_FEATHER_MS = 10;
export const BAND_EDIT_FEATHER_OCT_MIN = 0;
export const BAND_EDIT_FEATHER_OCT_MAX = 2;
export const BAND_EDIT_DEFAULT_FEATHER_OCT = 0.15;

/** 減衰プリセット（dB）。 */
export const BAND_EDIT_PRESETS = [-120, -24, -12] as const;

export const BAND_EDIT_CHANNELS = ['all', 'left', 'right', 'mid', 'side'] as const;
export type BandEditChannel = (typeof BAND_EDIT_CHANNELS)[number];

/** `audio.band_edit` v1 の 1 領域。 */
export interface BandEditRegion {
  startFrame: number;
  endFrame: number;
  lowHz: number;
  highHz: number;
  gainDb: number;
  featherMs: number;
  featherOct: number;
  channel: BandEditChannel;
}

/** スペクトログラム上の 2D ドラッグ選択（適用前の一時領域）。 */
export interface BandEditSelection {
  startFrame: number;
  endFrame: number;
  lowHz: number;
  highHz: number;
  lane: number;
  channel: BandEditChannel;
}

/** 帯域選択ツールの設定値（カプセルの下の段）。 */
export interface BandEditDraft {
  gainDb: number;
  featherMs: number;
  featherOct: number;
  channel: BandEditChannel;
}

export const DEFAULT_BAND_EDIT_DRAFT: BandEditDraft = {
  gainDb: BAND_EDIT_DEFAULT_GAIN,
  featherMs: BAND_EDIT_DEFAULT_FEATHER_MS,
  featherOct: BAND_EDIT_DEFAULT_FEATHER_OCT,
  channel: 'all',
};

/** スペクトログラムの段内 Y 座標（CSS px）を周波数（Hz）へ厳密逆変換する（1/48 オクターブ対数）。 */
export function yToSpectroFreq(
  y: number,
  laneTop: number,
  laneH: number,
  bands: number,
  nyquist: number,
): number {
  if (!Number.isFinite(nyquist) || nyquist <= 0) return 0;
  if (laneH <= 0 || bands <= 0 || nyquist <= 20) return Math.min(nyquist, 20);
  const at = Math.max(0, Math.min(1, 1 - (y - laneTop) / laneH));
  return Math.min(nyquist, 20 * 2 ** ((at * bands) / 48));
}

/** 周波数（Hz）をスペクトログラムの段内 Y 座標（CSS px）へ変換する（`yToSpectroFreq` の順写像）。 */
export function spectroFreqToY(
  freq: number,
  laneTop: number,
  laneH: number,
  bands: number,
  nyquist: number,
): number {
  if (laneH <= 0 || bands <= 0 || nyquist <= 20) return laneTop + laneH;
  const f = Math.max(20, Math.min(nyquist, freq));
  const at = Math.max(0, Math.min(1, (48 * Math.log2(f / 20)) / bands));
  return laneTop + (1 - at) * laneH;
}

/** クリックしたスペクトログラム段の表示モードに応じた既定チャンネルを返す。 */
export function defaultChannelForSpectroLane(
  channelsMode: EditSpectroChannelsDto,
  laneIndex: number,
  totalChannels: number,
): BandEditChannel {
  if (totalChannels <= 1) return 'all';
  if (channelsMode.type === 'split') {
    if (laneIndex === 0) return 'left';
    if (laneIndex === 1) return 'right';
    return 'all';
  }
  const ch = channelsMode.channel;
  if (ch.type === 'mid') return 'mid';
  if (ch.type === 'side') return 'side';
  if (ch.type === 'index') {
    if (ch.index === 0) return 'left';
    if (ch.index === 1) return 'right';
  }
  return 'all';
}

/** 表示チャンネルと領域の対象チャンネルが一致する段インデックス一覧を返す。 */
export function lanesForBandChannel(
  channel: BandEditChannel,
  channelsMode: EditSpectroChannelsDto,
  laneCount: number,
): number[] {
  if (laneCount <= 0) return [];
  if (laneCount === 1) return [0];
  if (channelsMode.type === 'split') {
    if (channel === 'left') return [0];
    if (channel === 'right') return laneCount > 1 ? [1] : [0];
  }
  return Array.from({ length: laneCount }, (_, i) => i);
}

function clampNum(v: number, lo: number, hi: number, fallback: number): number {
  if (!Number.isFinite(v)) return fallback;
  return Math.min(hi, Math.max(lo, v));
}

function round1(v: number): number {
  return Math.round(v * 10) / 10;
}

function round2(v: number): number {
  return Math.round(v * 100) / 100;
}

/** 領域の値を `audio.band_edit` v1 の契約範囲へ安全に収める。 */
export function clampBandRegion(r: BandEditRegion): BandEditRegion {
  const startFrame = Math.max(0, Math.round(Number.isFinite(r.startFrame) ? r.startFrame : 0));
  const endFrame = Math.max(
    startFrame + 1,
    Math.round(Number.isFinite(r.endFrame) ? r.endFrame : startFrame + 1),
  );
  const loRaw = clampNum(r.lowHz, BAND_EDIT_FREQ_MIN, BAND_EDIT_FREQ_MAX - 1, 20);
  const hiRaw = clampNum(
    r.highHz,
    loRaw + 1,
    BAND_EDIT_FREQ_MAX,
    Math.min(BAND_EDIT_FREQ_MAX, loRaw + 100),
  );
  const channel = BAND_EDIT_CHANNELS.includes(r.channel) ? r.channel : 'all';
  return {
    startFrame,
    endFrame,
    lowHz: round1(loRaw),
    highHz: round1(Math.max(round1(loRaw) + 0.1, hiRaw)),
    gainDb: round1(
      clampNum(r.gainDb, BAND_EDIT_GAIN_MIN, BAND_EDIT_GAIN_MAX, BAND_EDIT_DEFAULT_GAIN),
    ),
    featherMs: round1(
      clampNum(
        r.featherMs,
        BAND_EDIT_FEATHER_MS_MIN,
        BAND_EDIT_FEATHER_MS_MAX,
        BAND_EDIT_DEFAULT_FEATHER_MS,
      ),
    ),
    featherOct: round2(
      clampNum(
        r.featherOct,
        BAND_EDIT_FEATHER_OCT_MIN,
        BAND_EDIT_FEATHER_OCT_MAX,
        BAND_EDIT_DEFAULT_FEATHER_OCT,
      ),
    ),
    channel,
  };
}

/** `audio.band_edit` ノードの `params` から領域配列を読む。 */
export function readBandRegions(params: JsonValue | undefined): BandEditRegion[] {
  if (!params || typeof params !== 'object' || Array.isArray(params)) return [];
  const raw = (params as Record<string, unknown>).regions;
  if (!Array.isArray(raw)) return [];
  const out: BandEditRegion[] = [];
  for (const item of raw) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const o = item as Record<string, unknown>;
    const startFrame = typeof o.startFrame === 'number' ? o.startFrame : 0;
    const endFrame = typeof o.endFrame === 'number' ? o.endFrame : startFrame + 1;
    const lowHz = typeof o.lowHz === 'number' ? o.lowHz : 20;
    const highHz = typeof o.highHz === 'number' ? o.highHz : Math.max(lowHz + 1, 1_000);
    const gainDb = typeof o.gainDb === 'number' ? o.gainDb : -48;
    const featherMs = typeof o.featherMs === 'number' ? o.featherMs : BAND_EDIT_DEFAULT_FEATHER_MS;
    const featherOct =
      typeof o.featherOct === 'number' ? o.featherOct : BAND_EDIT_DEFAULT_FEATHER_OCT;
    const channel = BAND_EDIT_CHANNELS.includes(o.channel as BandEditChannel)
      ? (o.channel as BandEditChannel)
      : 'all';
    out.push(
      clampBandRegion({
        startFrame,
        endFrame,
        lowHz,
        highHz,
        gainDb,
        featherMs,
        featherOct,
        channel,
      }),
    );
  }
  return out;
}

/** `BandEditRegion[]` を IPC / 文書向けの `JsonValue` へ変換する。 */
export function bandRegionsJson(regions: readonly BandEditRegion[]): JsonValue {
  return regions.map((r) => {
    const c = clampBandRegion(r);
    return {
      startFrame: c.startFrame,
      endFrame: c.endFrame,
      lowHz: c.lowHz,
      highHz: c.highHz,
      gainDb: c.gainDb,
      featherMs: c.featherMs,
      featherOct: c.featherOct,
      channel: c.channel,
    };
  });
}

/** 領域の短い要約文字列（例：`800 Hz – 2.40 kHz · 0:01.000 – 0:02.000 · −48.0 dB`）。 */
export function bandRegionBadge(
  sel: { startFrame: number; endFrame: number; lowHz: number; highHz: number },
  rate: number,
): string {
  const freq = `${freqText(sel.lowHz)} – ${freqText(sel.highHz)}`;
  if (rate <= 0) return freq;
  const time = `${timeText(sel.startFrame, rate)} – ${timeText(sel.endFrame, rate)}`;
  return `${freq} · ${time}`;
}

/** 右パネルの行表示用要約。 */
export function bandRegionDetail(
  r: BandEditRegion,
  rate: number,
  channelLabels: Record<BandEditChannel, string>,
): string {
  const parts = [`${freqText(r.lowHz)}–${freqText(r.highHz)}`, dbText(r.gainDb)];
  if (rate > 0) parts.push(`${timeText(r.startFrame, rate)}–${timeText(r.endFrame, rate)}`);
  if (r.channel !== 'all') parts.push(channelLabels[r.channel]);
  return parts.join(' · ');
}
