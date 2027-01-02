import { describe, expect, it } from 'vitest';

import { editor } from '../../../i18n/ja/editor';
import type { EditAudioNodeDto, EditSpectroDto } from '../../../ipc/edit';
import { OUTPUT_PORT, usablePort } from './spectrogramController';
import {
  channelValid,
  channelsLabel,
  parseSpectroSettings,
  spectroChannelOptions,
  spectroFreqTicks,
  spectroLaneNames,
  spectroPortLabel,
  spectroPortNodes,
  spectroPortShape,
  usableSpectroChannels,
} from './spectrogramModel';
import { specBands } from './spectrumMath';

const tg = editor.audio.spectrogram;

function node(id: number, op: string, over: Partial<EditAudioNodeDto> = {}): EditAudioNodeDto {
  return {
    id,
    op,
    enabled: true,
    inRate: 48_000,
    inFrames: 480_000,
    inChannels: 2,
    marks: null,
    ...over,
  };
}

describe('スペクトログラムの表示の設定', () => {
  it('保持した値は選べるものだけを受け、壊れていれば既定', () => {
    const d = { channels: { type: 'split' }, floor: -90 };
    expect(parseSpectroSettings(null)).toEqual(d);
    expect(parseSpectroSettings('{')).toEqual(d);
    expect(parseSpectroSettings('null')).toEqual(d);
    expect(parseSpectroSettings('{"floor":-75}')).toEqual(d);
    expect(
      parseSpectroSettings('{"floor":-120,"channels":{"type":"one","channel":{"type":"mid"}}}'),
    ).toEqual({ channels: { type: 'one', channel: { type: 'mid' } }, floor: -120 });
    expect(
      parseSpectroSettings('{"channels":{"type":"one","channel":{"type":"index","index":3}}}'),
    ).toEqual({ channels: { type: 'one', channel: { type: 'index', index: 3 } }, floor: -90 });
    for (const bad of [
      '{"channels":{"type":"one","channel":{"type":"index","index":-1}}}',
      '{"channels":{"type":"one","channel":{"type":"index","index":1.5}}}',
      '{"channels":{"type":"one","channel":{"type":"left"}}}',
      '{"channels":{"type":"both"}}',
    ]) {
      expect(parseSpectroSettings(bad).channels).toEqual({ type: 'split' });
    }
  });

  it('チャンネルの選び方の有効さは Rust の valid_for と同じ。選べなければ分ける', () => {
    expect(channelValid({ type: 'mid' }, 2)).toBe(true);
    expect(channelValid({ type: 'side' }, 1)).toBe(false);
    expect(channelValid({ type: 'mid' }, 6)).toBe(false);
    expect(channelValid({ type: 'index', index: 2 }, 2)).toBe(false);
    expect(channelValid({ type: 'sum' }, 1)).toBe(true);
    expect(usableSpectroChannels({ type: 'one', channel: { type: 'mid' } }, 1)).toEqual({
      type: 'split',
    });
    expect(usableSpectroChannels({ type: 'one', channel: { type: 'sum' } }, 1)).toEqual({
      type: 'one',
      channel: { type: 'sum' },
    });
  });

  it('ラベルの選択肢：モノラルは分けるだけ、ステレオは和・L・R・M・S、3 つ以上は和と各チャンネル', () => {
    expect(spectroChannelOptions(1).map((o) => o.label)).toEqual([tg.split]);
    expect(spectroChannelOptions(2).map((o) => o.label)).toEqual([
      tg.split,
      '和',
      'L',
      'R',
      'M',
      'S',
    ]);
    expect(spectroChannelOptions(3).map((o) => o.label)).toEqual([
      tg.split,
      '和',
      'チャンネル 1',
      'チャンネル 2',
      'チャンネル 3',
    ]);
    expect(channelsLabel({ type: 'split' }, 2)).toBe(tg.split);
    expect(channelsLabel({ type: 'one', channel: { type: 'index', index: 1 } }, 2)).toBe('R');
  });

  it('レーンの名前：分けるならチャンネルごと（モノラルは空）、1 つならその名前', () => {
    expect(spectroLaneNames({ type: 'split' }, 2)).toEqual(['L', 'R']);
    expect(spectroLaneNames({ type: 'split' }, 1)).toEqual(['']);
    expect(spectroLaneNames({ type: 'split' }, 3)).toEqual(['L', 'R', '3']);
    expect(spectroLaneNames({ type: 'one', channel: { type: 'sum' } }, 2)).toEqual(['和']);
  });
});

describe('スペクトログラムの表示対象', () => {
  const nodes = [
    node(1, 'audio.resample', { inRate: 44_100 }),
    node(2, 'audio.eq', { enabled: false }),
    node(3, 'audio.eq', { inChannels: 1 }),
    node(4, 'audio.eq'),
  ];
  const output = { rate: 48_000, channels: 2 };

  it('形は Rust の応答がその表示対象のものならそれ、なければノードの入力の形から見積もる', () => {
    const known = { node: 3, side: 'input', rate: 8_000, portChannels: 6 } as EditSpectroDto;
    expect(spectroPortShape({ node: 3, side: 'input' }, nodes, output, known)).toEqual({
      rate: 8_000,
      channels: 6,
    });
    // 違う表示対象の応答は使わない
    expect(spectroPortShape({ node: 3, side: 'output' }, nodes, output, known)).toEqual({
      rate: 48_000,
      channels: 2,
    });
    expect(spectroPortShape({ node: 1, side: 'input' }, nodes, output, null)).toEqual({
      rate: 44_100,
      channels: 2,
    });
    // 後は次の有効なノードの入力（外したノードはスキップする）
    expect(spectroPortShape({ node: 1, side: 'output' }, nodes, output, null)).toEqual({
      rate: 48_000,
      channels: 1,
    });
    expect(spectroPortShape({ node: 4, side: 'output' }, nodes, output, null)).toEqual(output);
    expect(spectroPortShape(OUTPUT_PORT, nodes, output, null)).toEqual(output);
    expect(spectroPortShape({ node: 99, side: 'input' }, nodes, output, null)).toEqual(output);
  });

  it('ラベルのメニューは有効なノードだけで、同じ操作が 2 つ以上なら番号を付ける', () => {
    const list = spectroPortNodes(nodes);
    const eq = editor.ops['audio.eq']?.name ?? 'audio.eq';
    expect(list.map((n) => n.id)).toEqual([1, 3, 4]);
    expect(list[1]?.name).toBe(`${eq} 1`);
    expect(list[2]?.name).toBe(`${eq} 2`);
    expect(list[0]?.name).not.toMatch(/ \d$/);
    expect(spectroPortLabel({ node: 4, side: 'output' }, nodes)).toBe(`${eq} 2の後`);
    expect(spectroPortLabel({ node: 3, side: 'input' }, nodes)).toBe(`${eq} 1の前`);
    expect(spectroPortLabel(OUTPUT_PORT, nodes)).toBe(tg.portOutput);
    // 消えた・外したノードは出力
    expect(spectroPortLabel({ node: 2, side: 'input' }, nodes)).toBe(tg.portOutput);
    expect(usablePort({ node: 2, side: 'input' }, nodes)).toEqual(OUTPUT_PORT);
    expect(usablePort({ node: 3, side: 'input' }, nodes)).toEqual({ node: 3, side: 'input' });
  });

  it('周波数の目盛りは 100・1k・10k のうちナイキストより下を、帯域の位置に置く', () => {
    const bands = specBands(48_000).length;
    const ticks = spectroFreqTicks(bands, 24_000);
    expect(ticks.map((x) => x.label)).toEqual(['100', '1k', '10k']);
    // 1 kHz は 20 Hz から log2(50)·48 帯域
    expect(ticks[1]?.at).toBeCloseTo((48 * Math.log2(50)) / bands, 9);
    expect(ticks.every((x, i) => i === 0 || x.at > (ticks[i - 1]?.at ?? 1))).toBe(true);
    expect(spectroFreqTicks(specBands(8_000).length, 4_000).map((x) => x.label)).toEqual([
      '100',
      '1k',
    ]);
    expect(spectroFreqTicks(0, 24_000)).toEqual([]);
  });
});
