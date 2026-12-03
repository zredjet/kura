/**
 * スペクトログラムの面の表示の設定と見る所の決め方（M17 段 8。純粋な関数。docs/design.md「スペクトログラム」、ADR-240）。
 *
 * - 表示の設定（チャンネルの分け方・下限）は見た目の設定なので localStorage（`kura.audioSpectrogram.v1`）。見る所（ポート）は
 *   エディタを開いている間だけ覚える（文書にも localStorage にも入れない）。
 * - チャンネル：分ける（既定。波形と同じくチャンネルごとの段）・和・L・R・M・S（ステレオだけ）・各チャンネル（3 つ以上）。
 *   選べないもの（見る所のチャンネルの数が変わった）は分けるに戻して頼む（Rust の `valid_for` と同じ判定）。
 * - 見る所の形（レート・チャンネルの数）は、Rust の応え（`spectro`）が届くまでノードの入力の形から見積もる。
 */

import { ja } from '../../../i18n/ja';
import type {
  EditAudioNodeDto,
  EditSpecChannelDto,
  EditSpectroChannelsDto,
  EditSpectroDto,
} from '../../../ipc/edit';
import { opName } from '../opsCatalog';
import { SPECTRO_FLOORS } from './spectroLut';
import { BANDS_PER_OCTAVE, LOW_HZ } from './spectrumMath';
import {
  DEFAULT_SPECTRO_SETTINGS,
  OUTPUT_PORT,
  type SpectroPort,
  type SpectroSettings,
} from './spectrogramController';

const t = ja.editor.audio;
const tg = t.spectrogram;

/** 表示の設定を覚える所。 */
export const SPECTRO_SETTINGS_KEY = 'kura.audioSpectrogram.v1';

/** 覚えた表示の設定を読む（壊れていれば既定。選べる値だけを受ける）。 */
export function parseSpectroSettings(raw: string | null): SpectroSettings {
  if (!raw) return DEFAULT_SPECTRO_SETTINGS;
  try {
    const v = JSON.parse(raw) as { channels?: unknown; floor?: unknown } | null;
    if (!v || typeof v !== 'object') return DEFAULT_SPECTRO_SETTINGS;
    const floor = SPECTRO_FLOORS.find((f) => f === v.floor) ?? DEFAULT_SPECTRO_SETTINGS.floor;
    return { channels: readChannels(v.channels) ?? DEFAULT_SPECTRO_SETTINGS.channels, floor };
  } catch {
    return DEFAULT_SPECTRO_SETTINGS;
  }
}

function readChannels(x: unknown): EditSpectroChannelsDto | null {
  if (!x || typeof x !== 'object') return null;
  const o = x as { type?: unknown; channel?: unknown };
  if (o.type === 'split') return { type: 'split' };
  if (o.type !== 'one' || !o.channel || typeof o.channel !== 'object') return null;
  const c = o.channel as { type?: unknown; index?: unknown };
  if (c.type === 'sum' || c.type === 'mid' || c.type === 'side') {
    return { type: 'one', channel: { type: c.type } };
  }
  if (c.type === 'index' && typeof c.index === 'number' && Number.isInteger(c.index)) {
    // チャンネルの番号は 0〜0xfffc（Rust の綴りの範囲）
    if (c.index >= 0 && c.index <= 0xfffc) {
      return { type: 'one', channel: { type: 'index', index: c.index } };
    }
  }
  return null;
}

/** 同じ見る所か（出力は向きを見ない）。 */
export function samePort(
  a: Pick<SpectroPort, 'node' | 'side'>,
  b: Pick<SpectroPort, 'node' | 'side'>,
): boolean {
  return a.node === b.node && (a.node === null || a.side === b.side);
}

/** チャンネルの選び方が使えるか（Rust の `SpecChannel::valid_for` と同じ）。 */
export function channelValid(c: EditSpecChannelDto, channels: number): boolean {
  if (c.type === 'index') return c.index < channels;
  if (c.type === 'mid' || c.type === 'side') return channels === 2;
  return channels >= 1;
}

/** 使える選び方にする（選べなければ分ける）。 */
export function usableSpectroChannels(
  ch: EditSpectroChannelsDto,
  channels: number,
): EditSpectroChannelsDto {
  return ch.type === 'one' && !channelValid(ch.channel, channels) ? { type: 'split' } : ch;
}

/** 1 つのチャンネルの名前（和・M・S・L・R・チャンネル n）。 */
export function channelName(c: EditSpecChannelDto, channels: number): string {
  if (c.type === 'index') return t.spectrum.channelIndex(c.index, channels);
  return t.spectrum.channelNames[c.type];
}

/** 札のチャンネルの名前（「チャンネルを分ける」「和」「L」…）。 */
export function channelsLabel(ch: EditSpectroChannelsDto, channels: number): string {
  return ch.type === 'split' ? tg.split : channelName(ch.channel, channels);
}

/** 段の名前（右上。分けるならチャンネルごと（モノラルは空、ステレオは L・R）、1 つならその名前）。 */
export function spectroLaneNames(ch: EditSpectroChannelsDto, channels: number): string[] {
  if (ch.type === 'one') return [channelName(ch.channel, channels)];
  return Array.from({ length: Math.max(1, channels) }, (_, i) => t.channelLabel(i, channels));
}

/** 札のチャンネルの選択肢（モノラルは分けるだけで、札は押せない）。 */
export function spectroChannelOptions(
  channels: number,
): { value: EditSpectroChannelsDto; label: string }[] {
  const one = (channel: EditSpecChannelDto) => ({
    value: { type: 'one', channel } as EditSpectroChannelsDto,
    label: channelName(channel, channels),
  });
  const out: { value: EditSpectroChannelsDto; label: string }[] = [
    { value: { type: 'split' }, label: tg.split },
  ];
  if (channels < 2) return out;
  out.push(one({ type: 'sum' }));
  for (let i = 0; i < channels; i++) out.push(one({ type: 'index', index: i }));
  if (channels === 2) {
    out.push(one({ type: 'mid' }));
    out.push(one({ type: 'side' }));
  }
  return out;
}

/** 同じ選び方か。 */
export function sameChannels(a: EditSpectroChannelsDto, b: EditSpectroChannelsDto): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/** 見る所の形（レート・チャンネルの数）。 */
export interface PortShape {
  rate: number;
  channels: number;
}

/** Rust が応えた見る所とその形（`EditSpectroDto` の一部）。 */
export type PortShapeOf = Pick<EditSpectroDto, 'node' | 'side' | 'rate' | 'portChannels'>;

/**
 * 見る所の形：Rust の応えがその見る所のものならそれ、なければ見積もり（ノードの前は入力の形、後は次の有効なノードの入力の
 * 形、なければ出力の形）。
 */
export function spectroPortShape(
  port: SpectroPort,
  nodes: readonly EditAudioNodeDto[],
  output: PortShape,
  known: PortShapeOf | null,
): PortShape {
  if (known && samePort(known, port)) return { rate: known.rate, channels: known.portChannels };
  if (port.node === null) return output;
  const i = nodes.findIndex((n) => n.id === port.node);
  const node = nodes[i];
  if (!node) return output;
  if (port.side === 'input') return { rate: node.inRate, channels: node.inChannels };
  const next = nodes.slice(i + 1).find((n) => n.enabled);
  return next ? { rate: next.inRate, channels: next.inChannels } : output;
}

/** 札のメニューに並べるノード（有効なものだけ。同じ操作が 2 つ以上なら番号を付ける）。 */
export function spectroPortNodes(
  nodes: readonly EditAudioNodeDto[],
): { id: number; name: string }[] {
  const enabled = nodes.filter((n) => n.enabled);
  const total = new Map<string, number>();
  for (const n of enabled) total.set(n.op, (total.get(n.op) ?? 0) + 1);
  const seen = new Map<string, number>();
  return enabled.map((n) => {
    const k = (seen.get(n.op) ?? 0) + 1;
    seen.set(n.op, k);
    return { id: n.id, name: tg.nodeName(opName(n.op), (total.get(n.op) ?? 0) > 1 ? k : 0) };
  });
}

/** 札の見る所の名前（「出力」「イコライザの後」）。ノードがなければ出力。 */
export function spectroPortLabel(port: SpectroPort, nodes: readonly EditAudioNodeDto[]): string {
  if (port.node === null) return tg.portOutput;
  const n = spectroPortNodes(nodes).find((x) => x.id === port.node);
  return n ? tg.portOf(n.name, port.side) : tg.portOutput;
}

/** 見る所が文書にあるか（ノードが消えた・外したら出力に戻す）。 */
export function usablePort(port: SpectroPort, nodes: readonly EditAudioNodeDto[]): SpectroPort {
  if (port.node === null) return OUTPUT_PORT;
  return nodes.some((n) => n.id === port.node && n.enabled) ? port : OUTPUT_PORT;
}

/** 段の左の周波数の目盛り（100・1k・10k のうちナイキストより下のもの）と、段の中の高さの割合（下が 0）。 */
export function spectroFreqTicks(bands: number, nyquist: number): { label: string; at: number }[] {
  if (!(bands > 0) || !(nyquist > 0)) return [];
  const out: { label: string; at: number }[] = [];
  for (const f of [100, 1_000, 10_000]) {
    if (f >= nyquist) continue;
    // 帯 b は 20·2^(b/48) Hz から（上の行が高い帯で、どの帯も同じ高さに描く）
    const at = (BANDS_PER_OCTAVE * Math.log2(f / LOW_HZ)) / bands;
    if (at > 0 && at < 1) out.push({ label: tg.freqLabel(f), at });
  }
  return out;
}
