import { describe, expect, it, vi } from 'vitest';

import { editDynUrl } from '../../../ipc/media';
import { ANCHOR_STEP, DynamicsFeed } from './dynFeed';
import { dynamicsInfo, dynTileBytes, fakeFetch, settle } from './testAudioView';

const S = 'ab01';
const KEY = '0123456789abcdef0123456789abcdef';
const OTHER = 'fedcba9876543210fedcba9876543210';
/** ビン 256 のタイル 1 枚のフレーム。 */
const PER = 256 * 1_024;

function feedOf(io = fakeFetch()) {
  const onChange = vi.fn();
  const onStale = vi.fn();
  const feed = new DynamicsFeed({ fetch: io.fetch, onChange, onStale });
  feed.setSession(S);
  feed.setNode(2);
  return { feed, io, onChange, onStale };
}

/** 取りに行ったタイル（レベル・番号）。 */
function asked(calls: readonly string[]): [number, number][] {
  return calls.map((u) => {
    const m = /\/dyn\/[0-9a-f]+\/(\d+)\/(\d+)$/.exec(u);
    return [Number(m?.[1]), Number(m?.[2])];
  });
}

describe('圧縮量のレベルの取得（DynamicsFeed。M18 段 6）', () => {
  it('同時に取るのは 4 枚まで。1 枚届く・失敗するたびに次を取り、失敗したものは取り直さない', async () => {
    const { feed, io, onStale } = feedOf();
    const frames = PER * 8;
    feed.apply(dynamicsInfo({ bin: 256, frames, fine: [{ start: 0, end: 8 }], map: [] }));
    expect(asked(io.calls)).toEqual([
      [256, 0],
      [256, 1],
      [256, 2],
      [256, 3],
    ]);
    // 状態を受け直しても、取っている部分は重ねて取らない
    feed.pump();
    expect(io.calls).toHaveLength(4);
    io.resolve(
      editDynUrl(S, KEY, 256, 0),
      dynTileBytes(256, 0, frames, 2, () => -100),
    );
    await settle();
    expect(asked(io.calls).at(-1)).toEqual([256, 4]);
    expect(feed.cache.peek(KEY, 256, 0)).toBeDefined();
    // 404 でない失敗：取り直さず、表示も再要求しない
    io.reject(editDynUrl(S, KEY, 256, 1), new Error('boom'));
    await settle();
    expect(asked(io.calls).at(-1)).toEqual([256, 5]);
    expect(onStale).not.toHaveBeenCalled();
    // レベル・番号の合わないタイルは入れない
    io.resolve(
      editDynUrl(S, KEY, 256, 2),
      dynTileBytes(256, 7, frames, 2, () => -100),
    );
    await settle();
    expect(feed.cache.peek(KEY, 256, 2)).toBeUndefined();
    expect(asked(io.calls).at(-1)).toEqual([256, 6]);
    feed.pump();
    expect(io.pending()).toHaveLength(4);
    expect(asked(io.calls).filter(([, t]) => t === 1 || t === 2)).toHaveLength(2);
  });

  it('ストアから追い出されていた（404）なら表示を再要求する。キーが替わったあとの前のキーの 404 では要求しない', async () => {
    const { feed, io, onStale } = feedOf();
    const frames = PER * 2;
    feed.apply(dynamicsInfo({ bin: 256, frames, fine: [{ start: 0, end: 2 }], map: [] }));
    io.reject(editDynUrl(S, KEY, 256, 0), { status: 404 });
    await settle();
    expect(onStale).toHaveBeenCalledTimes(1);
    feed.apply(dynamicsInfo({ key: OTHER, bin: 256, frames, fine: [], map: [] }));
    io.reject(editDynUrl(S, KEY, 256, 1), { status: 404 });
    await settle();
    expect(onStale).toHaveBeenCalledTimes(1);
  });

  it('恒等でないコピー：見ている区間（出力のフレーム）をノードのフレームに写像して、その区間のタイルを取る', () => {
    const { feed, io } = feedOf();
    const frames = PER * 8;
    // 出力の [0, 100k) はそのまま、[100k, 500k) はノードの 1.2M から 2 倍のレート（下流でレートを下げた）
    const map = [
      { outStart: 0, outEnd: 100_000, inStart: 0, inRate: 48_000, outRate: 48_000 },
      { outStart: 100_000, outEnd: 500_000, inStart: 1_200_000, inRate: 96_000, outRate: 48_000 },
    ];
    feed.apply(dynamicsInfo({ bin: 256, frames, ready: [{ start: 0, end: 8 }], map }));
    // 区間がまだなければ取らない
    expect(io.calls).toHaveLength(0);
    feed.pump({ start: 50_000, span: 100_000 });
    // [50k, 100k) → ノードの [50k, 100k)：タイル 0。[100k, 150k) → ノードの [1.2M, 1.3M)：タイル 4
    expect(asked(io.calls)).toEqual([
      [256, 0],
      [256, 4],
    ]);
    // コピーの外の区間は取らない
    feed.pump({ start: 600_000, span: 50_000 });
    expect(io.calls).toHaveLength(2);
    // ready の外のタイルは取らない
    feed.apply(dynamicsInfo({ bin: 256, frames, ready: [{ start: 5, end: 8 }], map }));
    feed.pump({ start: 100_000, span: 400_000 });
    // ノードの [1.2M, 2.0M)：タイル 4〜7 のうち ready の 5〜7。取っている 0・4 と合わせて 4 枚までなので 5・6
    expect(asked(io.calls).slice(2)).toEqual([
      [256, 5],
      [256, 6],
    ]);
  });

  it('作り始め位置は、コピーしたノードのフレームでタイル 1 枚をまたいだときだけ替える', () => {
    const { feed } = feedOf();
    expect(feed.setAnchor(0)).toBe(true);
    feed.apply(
      dynamicsInfo({
        bin: 256,
        frames: PER * 8,
        map: [{ outStart: 0, outEnd: PER * 4, inStart: 0, inRate: 96_000, outRate: 48_000 }],
      }),
    );
    // 出力の 1 フレームはノードの 2 フレーム
    expect(feed.setAnchor(ANCHOR_STEP / 2 - 1)).toBe(false);
    expect(feed.setAnchor(ANCHOR_STEP / 2)).toBe(true);
    expect(feed.request(800)?.anchor).toBe(ANCHOR_STEP / 2);
    expect(feed.setAnchor(ANCHOR_STEP / 2 + 1_000)).toBe(false);
    expect(feed.setAnchor(null)).toBe(true);
    expect(feed.request(800)?.anchor).toBeNull();
  });
});
