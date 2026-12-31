import { describe, expect, it } from 'vitest';

import type { EditAudioViewport } from '../../../ipc/edit';
import { editDynUrl, editPcmUrl, editPeaksUrl } from '../../../ipc/media';
import { ANCHOR_STEP } from './dynFeed';
import { CHUNK, FAIL_RETRY_MAX_MS, FAIL_RETRY_MS } from './pcmChunks';
import {
  audioView,
  dynamicsInfo,
  dynTileBytes,
  fakeClock,
  fakeFetch,
  pcmBytes,
  settle,
  tileBytes,
} from './testAudioView';
import {
  EDIT_DECODER_PREFIX,
  stallWaitMs,
  WAVE_IDLE_MS,
  WaveController,
  WaveHttpError,
  type WaveScene,
} from './waveController';

const S = 'ab01';
const TOTAL = 48_000 * 60;

function setup(width = 1000) {
  const clock = fakeClock();
  const io = fakeFetch();
  const scenes: WaveScene[] = [];
  const idle: [EditAudioViewport, boolean][] = [];
  const c = new WaveController({
    draw: (_canvas, scene) => scenes.push(scene),
    fetch: io.fetch,
    scheduler: clock.scheduler,
    now: clock.now,
    onIdle: (vp, force) => idle.push([vp, force]),
  });
  c.attach(document.createElement('canvas'));
  c.resize(width, 300, 1);
  c.setSession(S);
  c.setShape({ rate: 48_000, channels: 2, frames: TOTAL });
  return { c, clock, io, scenes, idle };
}

const peaksUrl = (rev: number, bin: number, tile: number) => editPeaksUrl(S, rev, bin, tile);

describe('波形のレベルのタイルを取る', () => {
  it('全体図の最も粗いレベル → 見ている区間のレベルの順に、今の peaks.rev の URL で、キーごとに 1 本', () => {
    const { c, io } = setup();
    c.applyView(audioView({ peaks: { rev: 3 } }));
    c.applyView(audioView({ peaks: { rev: 3, changed: { type: 'spans', spans: [] } } }));
    // 60 分を 1000 列：1 列 2,880 フレーム → 1,024 のレベル（1 枚 1,048,576 フレームで 3 枚）
    expect(io.calls).toEqual([
      peaksUrl(3, 65536, 0),
      peaksUrl(3, 1024, 0),
      peaksUrl(3, 1024, 1),
      peaksUrl(3, 1024, 2),
    ]);
  });

  it('足りない列は粗いレベルで埋めて描き、細かいレベルが届いたら替える', async () => {
    const { c, io, clock } = setup();
    c.applyView(audioView({ peaks: { rev: 3 } }));
    io.resolve(peaksUrl(3, 65536, 0), tileBytes(65536, 0, TOTAL, 2, 100));
    await settle();
    const coarse = c.scene();
    expect(coarse.mode).toBe('peaks');
    expect(Array.from(coarse.has.subarray(0, coarse.columns)).every((h) => h === 1)).toBe(true);
    expect(coarse.lanes[1]).toBeCloseTo(100 / 32768, 9);
    // 全体図も最も粗いレベルで
    expect(coarse.overviewHas[0]).toBe(1);
    for (const t of [0, 1, 2]) io.resolve(peaksUrl(3, 1024, t), tileBytes(1024, t, TOTAL, 2, 2000));
    await settle();
    clock.flushFrames();
    expect(c.scene().lanes[1]).toBeCloseTo(2000 / 32768, 9);
  });

  it('壊れたタイル・404 は同じ rev では取り直さない', async () => {
    const { c, io } = setup();
    c.applyView(audioView({ peaks: { rev: 3 } }));
    io.reject(peaksUrl(3, 65536, 0), new Error('404'));
    io.resolve(peaksUrl(3, 1024, 0), new ArrayBuffer(8));
    await settle();
    const before = io.calls.length;
    c.applyView(audioView({ peaks: { rev: 3, changed: { type: 'spans', spans: [] } } }));
    expect(io.calls.length).toBe(before);
  });
});

describe('変わった区間を捨てる', () => {
  it('peaks.changed に掛かるタイルを捨て、新しい rev で取り直す（掛からないものは古い rev のまま使う）', async () => {
    const { c, io } = setup();
    c.applyView(audioView({ peaks: { rev: 3 } }));
    io.resolve(peaksUrl(3, 65536, 0), tileBytes(65536, 0, TOTAL, 2));
    for (const t of [0, 1, 2]) io.resolve(peaksUrl(3, 1024, t), tileBytes(1024, t, TOTAL, 2));
    await settle();
    io.calls.length = 0;
    c.applyView(
      audioView({
        rev: 4,
        peaks: {
          rev: 4,
          changed: { type: 'spans', spans: [{ start: 1_100_000, end: 1_200_000 }] },
        },
      }),
    );
    // 1,024 のレベルのタイル 1 と、全体を受け持つ最も粗いレベルのタイル 0 だけ
    expect(io.calls.sort()).toEqual([peaksUrl(4, 1024, 1), peaksUrl(4, 65536, 0)].sort());
  });

  it('読んでいる間に捨てられたタイルは使わない', async () => {
    const { c, io } = setup();
    c.applyView(audioView({ peaks: { rev: 3 } }));
    c.applyView(audioView({ rev: 4, peaks: { rev: 4, changed: { type: 'all' } } }));
    io.resolve(peaksUrl(3, 65536, 0), tileBytes(65536, 0, TOTAL, 2));
    await settle();
    expect(c.tiles.peek(65536, 0)).toBeUndefined();
  });

  it('changed に掛かる PCM のチャンクを捨てる', () => {
    const { c } = setup();
    c.applyView(audioView());
    for (const i of [0, 1, 2]) {
      c.pcm.put(i, { rev: 1, start: i * CHUNK, frames: CHUNK, planes: [new Float32Array(1)] });
    }
    c.applyView(
      audioView({
        rev: 2,
        changed: { type: 'spans', spans: [{ start: CHUNK + 1, end: CHUNK + 2 }] },
      }),
    );
    expect([0, 1, 2].map((i) => c.pcm.has(i))).toEqual([true, false, true]);
  });
});

describe('PCM で描く拡大', () => {
  it('1 列が 256 フレーム未満になったら PCM：見えている区間をチャンクにそろえて要求し、valid のチャンクだけ取る', async () => {
    const { c, io, clock, idle } = setup();
    c.applyView(audioView({ peaks: { rev: 3 } }));
    io.calls.length = 0;
    // ちょうど 256 フレーム／列はレベルで描く
    c.setWindow({ start: 0, span: 256_000 }, true);
    expect(c.viewport().spans).toEqual([]);
    c.setWindow({ start: 0, span: 200_000 }, true);
    expect(c.viewport().spans).toEqual([{ start: 0, end: CHUNK * 4 }]);
    clock.advance(WAVE_IDLE_MS);
    expect(idle.at(-1)?.[0].spans).toEqual([{ start: 0, end: CHUNK * 4 }]);
    // valid に入ったチャンクだけ（0 と 1）
    const view = audioView({
      peaks: { rev: 3, changed: { type: 'spans', spans: [] } },
      valid: [{ start: 0, end: CHUNK * 2 }],
    });
    c.applyView(view);
    const pcmCalls = io.calls.filter((u) => u.includes('/pcm/'));
    expect(pcmCalls).toEqual([editPcmUrl(S, 1, 0, CHUNK), editPcmUrl(S, 1, CHUNK, CHUNK * 2)]);
    const decoder = EDIT_DECODER_PREFIX + view.samplesId;
    io.resolve(
      pcmCalls[0] ?? '',
      pcmBytes(0, TOTAL, 2, decoder, () => 0.5),
    );
    // デコーダが合わないものは使わない
    io.resolve(
      pcmCalls[1] ?? '',
      pcmBytes(1, TOTAL, 2, 'kura-edit/1:ffff', () => 0.5),
    );
    await settle();
    expect(c.pcm.has(0)).toBe(true);
    expect(c.pcm.has(1)).toBe(false);
    clock.flushFrames();
    const scene = c.scene();
    expect(scene.mode).toBe('pcm');
    expect(scene.lanes[1]).toBeCloseTo(0.5, 6);
  });
});

describe('取れなかった PCM', () => {
  it('503 などで取れなかったチャンクは、同じ rev のまま時間をおいて取り直す', async () => {
    const { c, io, clock } = setup();
    const valid = [{ start: 0, end: CHUNK * 4 }];
    c.applyView(audioView({ peaks: { rev: 3 }, valid }));
    c.setWindow({ start: 0, span: 200_000 }, true);
    const url = editPcmUrl(S, 1, 0, CHUNK);
    const count = () => io.calls.filter((u) => u === url).length;
    expect(count()).toBe(1);
    io.reject(url, new WaveHttpError(503));
    await settle();
    // 同じ rev の結果が届いても、離れて戻っても、期限の前は取らない
    const same = audioView({
      peaks: { rev: 3, changed: { type: 'spans', spans: [] } },
      changed: { type: 'spans', spans: [] },
      valid,
    });
    c.applyView(same);
    c.setWindow({ start: CHUNK * 20, span: 200_000 }, true);
    c.setWindow({ start: 0, span: 200_000 }, true);
    expect(count()).toBe(1);
    // 期限が来たら（何もしなくても）取り直す
    clock.advance(FAIL_RETRY_MS);
    expect(count()).toBe(2);
    io.resolve(url, pcmBytes(0, TOTAL, 2, EDIT_DECODER_PREFIX + same.samplesId));
    await settle();
    expect(c.pcm.has(0)).toBe(true);
  });
});

describe('PCM で描く拡大の上限', () => {
  it('見えているチャンクが PCM の表の上限に収まらなければ（多チャンネル・広い画面）、PCM を取らずにレベルで描く', async () => {
    for (const channels of [2, 16]) {
      const clock = fakeClock();
      const io = fakeFetch();
      const c = new WaveController({ fetch: io.fetch, scheduler: clock.scheduler, now: clock.now });
      c.resize(2560, 600, 2);
      c.setSession(S);
      const frames = 48_000 * 30;
      c.setShape({ rate: 48_000, channels, frames });
      c.applyView(
        audioView({
          frames,
          channels,
          valid: [{ start: 0, end: frames }],
          peaks: { rev: 3, frames, channels },
        }),
      );
      // 1 列 254 フレーム（5,120 列）・見えているのは 20 チャンク
      c.setWindow({ start: 0, span: 1_300_000 }, true);
      const pcmCalls = io.calls.filter((u) => u.includes('/pcm/'));
      if (channels === 2) {
        expect(c.viewport().spans).toEqual([{ start: 0, end: CHUNK * 20 }]);
        expect(pcmCalls.length).toBeGreaterThan(0);
        expect(c.scene().mode).toBe('pcm');
      } else {
        expect(c.viewport().spans).toEqual([]);
        expect(pcmCalls).toEqual([]);
        expect(c.scene().mode).toBe('peaks');
      }
    }
  });
});

describe('レートが変わった直後のレベル', () => {
  it('公開されているレベルのレートが今の出力と違う間は、レベルを時刻で写像して描く（タイルも時刻で選ぶ）', async () => {
    const clock = fakeClock();
    const io = fakeFetch();
    const c = new WaveController({ fetch: io.fetch, scheduler: clock.scheduler, now: clock.now });
    c.resize(1000, 300, 1);
    c.setSession(S);
    const frames = 96_000 * 120;
    const peaksFrames = 48_000 * 120;
    c.applyView(
      audioView({
        rate: 96_000,
        frames,
        peaks: { rev: 3, rate: 48_000, frames: peaksFrames, pending: true },
      }),
    );
    // 要求したタイルはレベルのフレーム（48 kHz）で全体を覆う
    for (const url of [...io.calls]) {
      const m = /\/peaks\/(\d+)\/(\d+)$/.exec(url);
      if (!m) continue;
      const bin = Number(m[1]);
      const tile = Number(m[2]);
      io.resolve(url, tileBytes(bin, tile, peaksFrames, 2, 1000));
    }
    await settle();
    // 追加で要求したタイルにも応答する（粗いレベルのあとに細かいレベル）
    for (const url of io.pending()) {
      const m = /\/peaks\/(\d+)\/(\d+)$/.exec(url);
      if (m) io.resolve(url, tileBytes(Number(m[1]), Number(m[2]), peaksFrames, 2, 1000));
    }
    await settle();
    const scene = c.scene();
    expect(scene.mode).toBe('peaks');
    // 右の端まで古いレベルの値（縮んで描かれて右が平らにならない）
    for (const col of [100, 499, 500, 900, 999]) {
      expect(scene.has[col]).toBe(1);
      expect(scene.lanes[col * 2 * 2 + 1]).toBeCloseTo(1000 / 32768, 6);
    }
    expect(scene.overviewHas[999]).toBe(1);
    expect(scene.overview[999 * 2 * 2 + 1]).toBeCloseTo(1000 / 32768, 6);
  });
});

describe('止まってから再要求する', () => {
  it('ズーム・パンが止まって 150 ms で今の区間を要求する（途中の操作で数え直す）', () => {
    const { c, clock, idle } = setup();
    c.applyView(audioView({ peaks: { rev: 3 } }));
    idle.length = 0;
    c.zoomAt(2, 500);
    clock.advance(WAVE_IDLE_MS - 1);
    c.panBy(10);
    clock.advance(WAVE_IDLE_MS - 1);
    expect(idle).toEqual([]);
    clock.advance(1);
    expect(idle).toHaveLength(1);
    const [vp, force] = idle[0] ?? [];
    expect(force).toBe(false);
    expect(vp?.work).toBe(false);
    expect(vp?.visible?.end).toBeGreaterThan(vp?.visible?.start ?? 0);
  });

  it('バックグラウンド処理が残っていれば、操作が止まって 150 ms で work: true を同じビューポートでも送る', () => {
    const { c, clock, idle } = setup();
    c.applyView(audioView({ work: true, peaks: { rev: 3, pending: true } }));
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(1);
    expect(idle[0]?.[0].work).toBe(true);
    expect(idle[0]?.[1]).toBe(true);
    // 編集操作の間（ドラッグの途中）は要求しない
    c.setInteracting(true);
    c.applyView(audioView({ work: true, peaks: { rev: 3, pending: true } }));
    clock.advance(WAVE_IDLE_MS * 3);
    expect(idle).toHaveLength(1);
    expect(c.viewport().interacting).toBe(true);
    // 離したら 150 ms で
    c.setInteracting(false);
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(2);
    expect(idle[1]?.[0].work).toBe(true);
    // 処理が終われば要求しない
    c.applyView(audioView({ work: false, peaks: { rev: 4, pending: false } }));
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(2);
  });
});

describe('バックグラウンドの要求の連鎖', () => {
  const busy = () =>
    audioView({
      work: true,
      peaks: { rev: 3, pending: true, changed: { type: 'spans', spans: [] } },
    });
  const done = () =>
    audioView({
      work: false,
      peaks: { rev: 4, pending: false, changed: { type: 'spans', spans: [] } },
    });

  /** 操作が止まって 150 ms の最初の要求まで進める。 */
  function started() {
    const s = setup();
    s.c.applyView(busy());
    s.clock.advance(WAVE_IDLE_MS);
    expect(s.idle).toHaveLength(1);
    return s;
  }

  it('処理が残っている間は、work: true の要求の応答が届くたびに次のタスクで次を要求する（150 ms 待たない）', () => {
    const { c, clock, idle } = started();
    for (let n = 2; n <= 5; n++) {
      c.applyView(busy(), true);
      // 応答を受けている間には送らない（コアがためた編集操作を先に送れるように、次のタスクで）
      expect(idle).toHaveLength(n - 1);
      clock.advance(0);
      expect(idle).toHaveLength(n);
      expect(idle[n - 1]).toEqual([expect.objectContaining({ work: true }), true]);
    }
  });

  it('同時に 2 本要求しない：応答が届くまでは、時間がたっても・ラウドネスの処理が増えても次を要求しない', () => {
    const { c, clock, idle } = started();
    clock.advance(WAVE_IDLE_MS * 10);
    c.setExtraWork(true);
    clock.advance(WAVE_IDLE_MS * 10);
    expect(idle).toHaveLength(1);
    // ほかの要求（work: false）の応答では続けない（連鎖の要求の応答を待つ）
    c.applyView(busy(), false);
    clock.advance(WAVE_IDLE_MS * 3);
    expect(idle).toHaveLength(1);
    c.applyView(busy(), true);
    c.applyView(busy(), true);
    clock.advance(0);
    expect(idle).toHaveLength(2);
  });

  it('編集操作が送られたら連鎖をやめ、操作が止まって 150 ms から始め直す', () => {
    const { c, clock, idle } = started();
    c.applyView(busy(), true);
    // 応答の直後にコアがためていた編集操作を送った
    c.noteSent(false);
    clock.advance(0);
    expect(idle).toHaveLength(1);
    // 編集操作の応答
    c.applyView(busy(), false);
    clock.advance(WAVE_IDLE_MS - 1);
    expect(idle).toHaveLength(1);
    clock.advance(1);
    expect(idle).toHaveLength(2);
    expect(idle[1]?.[0].work).toBe(true);
    // また連鎖する
    c.applyView(busy(), true);
    clock.advance(0);
    expect(idle).toHaveLength(3);
  });

  it('ズーム・パン・再生の要求が来たら連鎖をやめ、止まって 150 ms から始め直す', () => {
    const { c, clock, idle } = started();
    c.applyView(busy(), true);
    c.zoomAt(2, 500);
    clock.advance(0);
    expect(idle).toHaveLength(1);
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(2);
    expect(idle[1]?.[0].work).toBe(true);
    // 再生の先読みの区間：すぐ work: false で要求し、続きは 150 ms から
    c.applyView(busy(), true);
    c.setPlaybackSpans([{ start: 0, end: CHUNK }]);
    expect(idle).toHaveLength(3);
    expect(idle[2]).toEqual([expect.objectContaining({ work: false }), false]);
    c.noteSent(false);
    clock.advance(WAVE_IDLE_MS - 1);
    expect(idle).toHaveLength(3);
    clock.advance(1);
    expect(idle).toHaveLength(4);
    expect(idle[3]?.[0].work).toBe(true);
    // ドラッグが始まったら止め、離して 150 ms から
    c.applyView(busy(), true);
    c.setInteracting(true);
    clock.advance(WAVE_IDLE_MS * 3);
    expect(idle).toHaveLength(4);
    c.setInteracting(false);
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(5);
  });

  it('ストリーミング求解の間（solving）は、ドラッグ中でも操作が止まって 150 ms で work: true を要求し、応答のたびに続ける。再生の要求にも work を載せる（M17 段 3）', () => {
    const { c, clock, idle } = setup();
    const solving = (p: number) =>
      audioView({
        work: true,
        solving: p,
        peaks: { rev: 3, changed: { type: 'spans', spans: [] } },
      });
    c.setInteracting(true);
    c.applyView(solving(0));
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(1);
    expect(idle[0]).toEqual([expect.objectContaining({ work: true, interacting: true }), true]);
    c.applyView(solving(0.3), true);
    clock.advance(0);
    expect(idle).toHaveLength(2);
    // ドラッグの編集操作が出たら連鎖をやめ、止まって 150 ms から（操作中のまま）
    c.noteSent(false);
    c.applyView(solving(0), false);
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(3);
    expect(idle[2]?.[0].work).toBe(true);
    // 再生の先読みの要求もストリーミング求解を進める
    c.applyView(solving(0.5), true);
    c.setPlaybackSpans([{ start: 0, end: CHUNK }]);
    expect(idle.at(-1)).toEqual([expect.objectContaining({ work: true }), false]);
    // 解き終えたら（solving が null・work が偽）、操作中は要求しない
    c.applyView(audioView({ work: false, solving: null }), true);
    const n = idle.length;
    clock.advance(WAVE_IDLE_MS * 3);
    expect(idle).toHaveLength(n);
  });

  it('work が偽になったら止まる（ラウドネスの処理が終わったときも）', () => {
    const { c, clock, idle } = started();
    c.applyView(done(), true);
    clock.advance(WAVE_IDLE_MS * 10);
    expect(idle).toHaveLength(1);
    // ラウドネスだけが残っている間は続け、終わったら次を出さない
    c.setExtraWork(true);
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(2);
    c.applyView(done(), true);
    c.setExtraWork(false);
    clock.advance(WAVE_IDLE_MS * 10);
    expect(idle).toHaveLength(2);
  });

  it('閉じたら止まる', () => {
    const { c, clock, idle } = started();
    c.applyView(busy(), true);
    c.dispose();
    clock.advance(WAVE_IDLE_MS * 10);
    c.applyView(busy(), true);
    clock.advance(WAVE_IDLE_MS * 10);
    expect(idle).toHaveLength(1);
  });

  describe('バックグラウンド処理が進まない応答（workStalled）', () => {
    const stuck = () =>
      audioView({
        work: true,
        workStalled: true,
        peaks: { rev: 3, pending: true, changed: { type: 'spans', spans: [] } },
      });

    /** 次の要求がちょうど `wait` ms で出る（その前には出ない）ことを確認し、要求の数を返す。 */
    function expectNextAfter(s: ReturnType<typeof started>, wait: number): number {
      const n = s.idle.length;
      if (wait > 0) s.clock.advance(wait - 1);
      expect(s.idle).toHaveLength(n);
      s.clock.advance(wait > 0 ? 1 : 0);
      expect(s.idle).toHaveLength(n + 1);
      expect(s.idle[n]).toEqual([expect.objectContaining({ work: true }), true]);
      return n + 1;
    }

    it('待ちの長さ：150 ms、続けば 1 秒から倍々に 8 秒まで', () => {
      expect([1, 2, 3, 4, 5, 6, 20].map(stallWaitMs)).toEqual([
        WAVE_IDLE_MS,
        FAIL_RETRY_MS,
        2 * FAIL_RETRY_MS,
        4 * FAIL_RETRY_MS,
        FAIL_RETRY_MAX_MS,
        FAIL_RETRY_MAX_MS,
        FAIL_RETRY_MAX_MS,
      ]);
    });

    it('次のタスクで要求せず待つ（150 ms）。続くと 1 秒から倍々に 8 秒まで伸びる', () => {
      const s = started();
      s.c.applyView(stuck(), true);
      s.clock.advance(0);
      expect(s.idle).toHaveLength(1);
      expectNextAfter(s, WAVE_IDLE_MS);
      for (const wait of [1000, 2000, 4000, 8000, 8000]) {
        s.c.applyView(stuck(), true);
        expectNextAfter(s, wait);
      }
    });

    it('待っている間は時間がたっても 2 本送らない。応答が届くまで次を要求しない', () => {
      const s = started();
      s.c.applyView(stuck(), true);
      expectNextAfter(s, WAVE_IDLE_MS);
      // 要求の応答がまだ届かない
      s.clock.advance(FAIL_RETRY_MAX_MS * 3);
      expect(s.idle).toHaveLength(2);
    });

    it('進めば連鎖に戻り、待ちも元に戻す', () => {
      const s = started();
      s.c.applyView(stuck(), true);
      expectNextAfter(s, WAVE_IDLE_MS);
      s.c.applyView(stuck(), true);
      expectNextAfter(s, 1000);
      s.c.applyView(busy(), true);
      expectNextAfter(s, 0);
      s.c.applyView(busy(), true);
      expectNextAfter(s, 0);
      s.c.applyView(stuck(), true);
      expectNextAfter(s, WAVE_IDLE_MS);
    });

    it('編集操作の応答で処理がなくなったら待ちの数も戻す（あとの編集操作でまた進まなくても、最初の待ちは 150 ms）', () => {
      const s = started();
      s.c.applyView(stuck(), true);
      expectNextAfter(s, WAVE_IDLE_MS);
      s.c.applyView(stuck(), true);
      expectNextAfter(s, 1000);
      s.c.applyView(stuck(), true);
      expectNextAfter(s, 2000);
      // 編集操作の応答（work: false）の中で直し切った
      s.c.applyView(done(), false);
      s.clock.advance(FAIL_RETRY_MAX_MS * 2);
      const n = s.idle.length;
      // あとの編集操作で処理ができ、操作が止まって 150 ms で要求したが、1 回だけ進まなかった
      s.c.applyView(busy(), false);
      s.clock.advance(WAVE_IDLE_MS);
      expect(s.idle).toHaveLength(n + 1);
      s.c.applyView(stuck(), true);
      expectNextAfter(s, WAVE_IDLE_MS);
    });

    it('編集操作・ズーム・再生が来たら待ちを切ってそちらを先にし、続きは 150 ms から。待ちの数は進むまで戻さない', () => {
      const s = started();
      const { c, clock, idle } = s;
      c.applyView(stuck(), true);
      expectNextAfter(s, WAVE_IDLE_MS);
      c.applyView(stuck(), true);
      expectNextAfter(s, 1000);
      // 2 秒の待ちの間に編集操作が送られた
      c.applyView(stuck(), true);
      clock.advance(10);
      c.noteSent(false);
      c.applyView(busy(), false);
      expectNextAfter(s, WAVE_IDLE_MS);
      // また進まなければ、続きの長さ（4 秒）で待つ
      c.applyView(stuck(), true);
      clock.advance(10);
      c.zoomAt(2, 500);
      expectNextAfter(s, WAVE_IDLE_MS);
      c.applyView(stuck(), true);
      clock.advance(10);
      // 再生の先読みの区間：すぐ work: false で要求し、続きは 150 ms から
      c.setPlaybackSpans([{ start: 0, end: CHUNK }]);
      const n = idle.length;
      expect(idle[n - 1]).toEqual([expect.objectContaining({ work: false }), false]);
      c.noteSent(false);
      expectNextAfter(s, WAVE_IDLE_MS);
      // ドラッグの間は要求しない。離して 150 ms から
      c.applyView(stuck(), true);
      c.setInteracting(true);
      clock.advance(FAIL_RETRY_MAX_MS * 2);
      expect(idle).toHaveLength(n + 1);
      c.setInteracting(false);
      expectNextAfter(s, WAVE_IDLE_MS);
    });

    it('ほかの要求の応答では数えない（待ちの数を戻さない）', () => {
      const s = started();
      s.c.applyView(stuck(), true);
      expectNextAfter(s, WAVE_IDLE_MS);
      // 連鎖の要求の応答を待つ間に届いた、ほかの要求の応答
      s.c.applyView(busy(), false);
      s.clock.advance(FAIL_RETRY_MAX_MS);
      expect(s.idle).toHaveLength(2);
      s.c.applyView(stuck(), true);
      expectNextAfter(s, 1000);
    });

    it('処理がなくなれば再要求しない', () => {
      const s = started();
      s.c.applyView(stuck(), true);
      expectNextAfter(s, WAVE_IDLE_MS);
      s.c.applyView(done(), true);
      s.clock.advance(FAIL_RETRY_MAX_MS * 2);
      expect(s.idle).toHaveLength(2);
    });

    it('閉じたら止まる（待っている要求も出さない）', () => {
      const s = started();
      s.c.applyView(stuck(), true);
      s.c.dispose();
      s.clock.advance(FAIL_RETRY_MAX_MS * 2);
      s.c.applyView(stuck(), true);
      s.clock.advance(FAIL_RETRY_MAX_MS * 2);
      expect(s.idle).toHaveLength(1);
    });
  });

  it('表示できなかったら連鎖をやめる（次の編集操作・ズームなどのあとに 150 ms から）', () => {
    const { c, clock, idle } = started();
    c.viewFailed();
    clock.advance(WAVE_IDLE_MS * 10);
    expect(idle).toHaveLength(1);
    c.zoomAt(2, 500);
    clock.advance(WAVE_IDLE_MS);
    expect(idle).toHaveLength(2);
    expect(idle[1]?.[0].work).toBe(true);
  });
});

describe('ズームと再生位置', () => {
  it('全体を表示・拡大・縮小・再生位置が外へ出たら 1 画面ぶん飛ぶ', () => {
    const { c } = setup();
    c.applyView(audioView());
    expect(c.fitting).toBe(true);
    c.zoomStep(1);
    expect(c.window.span).toBe(TOTAL / 2);
    expect(c.fitting).toBe(false);
    // 見ている区間は [T/4, 3T/4)。外へ出たらそこを先頭に（末尾では収める）
    expect(c.follow(TOTAL / 2)).toBe(false);
    expect(c.follow((TOTAL * 3) / 4 + 10)).toBe(true);
    expect(c.window.start).toBe(TOTAL / 2);
    expect(c.follow((TOTAL * 3) / 4 + 20)).toBe(false);
    c.fit();
    expect(c.window).toEqual({ start: 0, span: TOTAL });
  });

  it('長さが変わったら（全体を表示しているときは）全体を表示し直す', () => {
    const { c } = setup();
    c.applyView(audioView());
    c.applyView(audioView({ frames: 1000, peaks: { frames: 1000 } }));
    expect(c.window).toEqual({ start: 0, span: 1000 });
  });

  it('x とフレームの写像（余白の内側）', () => {
    const { c } = setup(1000);
    c.setInsets({ top: 0, right: 0, bottom: 0, left: 100 });
    c.applyView(audioView({ frames: 900, peaks: { frames: 900 } }));
    expect(c.xOf(0)).toBe(100);
    expect(c.frameAt(550)).toBe(450);
    expect(c.frameAt(-50)).toBe(0);
  });
});

describe('スペクトルの面の要求と細い波形のストリップ（M17 段 5）', () => {
  const spec = [
    {
      node: 3,
      side: 'input' as const,
      channel: { type: 'sum' as const },
      spans: [{ start: 0, end: 65_536 }],
    },
    {
      node: 3,
      side: 'output' as const,
      channel: { type: 'sum' as const },
      spans: [{ start: 0, end: 65_536 }],
    },
  ];

  it('spec がなければ今までと同じ要求（spec の欄なし）。あれば編集操作・再生・バックグラウンド処理のどの要求にも載る', () => {
    const { c, clock, idle } = setup();
    c.applyView(audioView({ work: true }));
    expect('spec' in c.viewport()).toBe(false);
    c.setSpec(spec);
    expect(c.viewport().spec).toEqual(spec);
    // spec だけが変わったら止まって 150 ms で要求する（バックグラウンド処理が残っていれば work: true）
    clock.advance(WAVE_IDLE_MS);
    const last = idle[idle.length - 1]?.[0];
    expect(last?.spec).toEqual(spec);
    expect(last?.work).toBe(true);
    // 再生の要求にも載る
    c.setPlaybackSpans([{ start: 0, end: 131_072 }]);
    expect(idle[idle.length - 1]?.[0].spec).toEqual(spec);
    c.setSpec(null);
    expect('spec' in c.viewport()).toBe(false);
  });

  it('同じ spec では再要求しない', () => {
    const { c, clock, idle } = setup();
    c.applyView(audioView());
    c.setSpec(spec);
    clock.advance(WAVE_IDLE_MS);
    const n = idle.length;
    c.setSpec(spec.map((r) => ({ ...r, spans: [...r.spans] })));
    clock.advance(WAVE_IDLE_MS);
    expect(idle.length).toBe(n);
  });

  it('バックグラウンド処理の理由は別々に数える（ラウドネスが終わっても平均を計測していれば続ける）', () => {
    const { c, clock, idle } = setup();
    c.applyView(audioView());
    c.setExtraWork(true, 'loudness');
    c.setExtraWork(true, 'specAverage');
    c.setExtraWork(false, 'loudness');
    clock.advance(WAVE_IDLE_MS);
    expect(idle[idle.length - 1]?.[0].work).toBe(true);
  });

  it('ストリップ：曲の全体を 1 レーンにまとめ（列ごとの最小・最大）、ズーム・パンしない。見えている区間は全体で PCM の区間は要求しない。戻すと前の区間', async () => {
    const { c, io } = setup();
    c.applyView(audioView({ peaks: { rev: 3 } }));
    c.zoomStep(1);
    const zoomed = c.window;
    io.resolve(peaksUrl(3, 65536, 0), tileBytes(65536, 0, TOTAL, 2, 100));
    await settle();
    c.setStrip(true);
    expect(c.window).toEqual({ start: 0, span: TOTAL });
    expect(c.layout().lanes).toHaveLength(1);
    expect(c.layout().overview.h).toBe(0);
    const scene = c.scene();
    expect(scene.channels).toBe(1);
    expect(scene.lanes[0]).toBeLessThan(0);
    expect(scene.lanes[1]).toBeGreaterThan(0);
    c.zoomStep(1);
    c.panBy(100);
    expect(c.window).toEqual({ start: 0, span: TOTAL });
    expect(c.viewport().visible).toEqual({ start: 0, end: TOTAL });
    c.setStrip(false);
    expect(c.window).toEqual(zoomed);
  });
});

describe('スペクトログラムの面（M17 段 8）', () => {
  const req = {
    node: null,
    side: 'output' as const,
    channels: { type: 'split' as const },
    width: 1000,
    anchor: 0,
  };
  const labels = { names: ['L', 'R'], bands: 491, nyquist: 24_000 };

  it('レーンの内容を描かず、レーンの数は名前の数。見えている区間のレベルと PCM は取らず、全体図のレベルだけ', async () => {
    const { c, io } = setup();
    c.setSpectrogram({ ...labels, names: ['和'] });
    c.applyView(audioView({ peaks: { rev: 3 } }));
    expect(c.spectrogramMode).toBe(true);
    expect(c.layout().lanes).toHaveLength(1);
    // 深く拡大しても PCM で描かず、PCM の区間も要求しない
    for (let i = 0; i < 12; i++) c.zoomStep(1);
    expect(c.viewport().spans).toEqual([]);
    io.resolve(peaksUrl(3, 65536, 0), tileBytes(65536, 0, TOTAL, 2, 100));
    await settle();
    expect(io.calls.every((u) => u === peaksUrl(3, 65536, 0))).toBe(true);
    const scene = c.scene();
    expect(scene.spectro?.names).toEqual(['和']);
    expect(scene.mode).toBe('empty');
    expect(Array.from(scene.has.subarray(0, scene.columns)).every((h) => h === 0)).toBe(true);
    // 全体図は最も粗いレベルで、出力のチャンネルの数のまま
    expect(scene.overviewHas[0]).toBe(1);
    expect(scene.channels).toBe(2);
    // 戻すと PCM の区間を要求する
    c.setSpectrogram(null);
    expect(c.layout().lanes).toHaveLength(2);
    expect(c.viewport().spans.length).toBeGreaterThan(0);
  });

  it('要求に spectro を載せ、変わったら止まって 150 ms で要求する。同じなら再要求しない', () => {
    const { c, clock, idle } = setup();
    c.applyView(audioView({ work: true }));
    expect('spectro' in c.viewport()).toBe(false);
    c.setSpectro(req);
    expect(c.viewport().spectro).toEqual(req);
    clock.advance(WAVE_IDLE_MS);
    const last = idle[idle.length - 1]?.[0];
    expect(last?.spectro).toEqual(req);
    expect(last?.work).toBe(true);
    const n = idle.length;
    c.setSpectro({ ...req });
    clock.advance(WAVE_IDLE_MS);
    expect(idle.length).toBe(n);
    // 再生の要求にも載る
    c.setPlaybackSpans([{ start: 0, end: 131_072 }]);
    expect(idle[idle.length - 1]?.[0].spectro).toEqual(req);
    c.setSpectro(null);
    expect('spectro' in c.viewport()).toBe(false);
  });

  it('描くたびに onRender で同じ窓と割り付けを渡す', () => {
    const clock = fakeClock();
    const rendered: WaveScene[] = [];
    const c = new WaveController({
      draw: () => undefined,
      scheduler: clock.scheduler,
      now: clock.now,
      fetch: fakeFetch().fetch,
      onRender: (scene) => rendered.push(scene),
    });
    c.attach(document.createElement('canvas'));
    c.resize(1000, 300, 2);
    c.setSession(S);
    c.setShape({ rate: 48_000, channels: 2, frames: TOTAL });
    c.setSpectrogram(labels);
    clock.flushFrames();
    c.zoomStep(1);
    clock.flushFrames();
    const last = rendered[rendered.length - 1];
    expect(last?.spectro).toEqual(labels);
    expect(last?.window).toEqual(c.window);
    expect(last?.layout).toEqual(c.layout());
    expect(last?.inner).toEqual(c.inner());
  });
});

describe('圧縮量の重ね（M18 段 5）', () => {
  const KEY = '0123456789abcdef0123456789abcdef';
  const dynUrl = (bin: number, tile: number) => editDynUrl(S, KEY, bin, tile);

  it('要求に dynamics を載せ、ノードが替わったら止まって 150 ms で要求する。作り始め位置はタイル 1 枚ごとにだけ替える', () => {
    const { c, clock, idle } = setup();
    c.applyView(audioView());
    expect('dynamics' in c.viewport()).toBe(false);
    c.setDynamics({ node: 2, anchor: 100, overlay: true });
    expect(c.viewport().dynamics).toEqual({ node: 2, width: 1000, anchor: 100 });
    clock.advance(WAVE_IDLE_MS);
    expect(idle[idle.length - 1]?.[0].dynamics).toEqual({ node: 2, width: 1000, anchor: 100 });
    const n = idle.length;
    // 同じタイルの中で動いても要求は替えない
    c.setDynamics({ node: 2, anchor: 5_000, overlay: true });
    clock.advance(WAVE_IDLE_MS);
    expect(idle.length).toBe(n);
    expect(c.viewport().dynamics?.anchor).toBe(100);
    c.setDynamics({ node: 2, anchor: ANCHOR_STEP + 1, overlay: true });
    clock.advance(WAVE_IDLE_MS);
    expect(idle.length).toBe(n + 1);
    expect(c.viewport().dynamics?.anchor).toBe(ANCHOR_STEP + 1);
    c.setDynamics({ node: null, anchor: 0, overlay: false });
    expect('dynamics' in c.viewport()).toBe(false);
  });

  it('ストアにあるタイル（ビン 256 と、選んだレベルの見えている部分）を取り、列ごとの最も深い量を場面に入れる', async () => {
    const { c, io, clock } = setup();
    c.setDynamics({ node: 2, anchor: 0, overlay: true });
    c.applyView(
      audioView({
        dynamics: dynamicsInfo({
          ready: [{ start: 0, end: 1 }],
          fine: [{ start: 0, end: 2 }],
          extent: { low: -1_500, high: 0 },
        }),
      }),
    );
    expect(io.calls.filter((u) => u.includes('/dyn/'))).toEqual([
      dynUrl(256, 0),
      dynUrl(256, 1),
      dynUrl(65_536, 0),
    ]);
    // 60 分を 1000 列：ビン 65,536 のレベルで L は −3 dB、R は −6 dB（列 10 だけ −9 dB）
    io.resolve(
      dynUrl(65_536, 0),
      dynTileBytes(65_536, 0, TOTAL, 2, (col, s) => (s === 0 ? -300 : col === 10 ? -900 : -600)),
    );
    await settle();
    clock.flushFrames();
    const gr = c.scene().gr;
    expect(gr).not.toBeNull();
    if (!gr) return;
    expect(gr.scale).toBe(24);
    expect(gr.note).toBeNull();
    expect(gr.has[0]).toBe(1);
    expect(gr.values[0]).toBeCloseTo(-3);
    expect(gr.values[1]).toBeCloseTo(-6);
    expect(gr.deepest?.lane).toBe(1);
    expect(gr.deepest?.db).toBeCloseTo(-9);
    // 重ねない（波形の面でない・帯域）
    c.setDynamics({ node: 2, anchor: 0, overlay: false });
    expect(c.scene().gr).toBeNull();
    c.setDynamics({ node: 2, anchor: 0, overlay: true });
    c.setStrip(true);
    expect(c.scene().gr).toBeNull();
  });

  it('ストリーミング求解の間（null）は前のレベルを描き続け、ほかのノードの状態は使わない', async () => {
    const { c, io } = setup();
    c.setDynamics({ node: 2, anchor: 0, overlay: true });
    c.applyView(audioView({ dynamics: dynamicsInfo({ ready: [{ start: 0, end: 1 }] }) }));
    io.resolve(
      dynUrl(65_536, 0),
      dynTileBytes(65_536, 0, TOTAL, 2, () => -300),
    );
    await settle();
    c.applyView(audioView({ dynamics: null, solving: { pending: 1, total: 2 } as never }));
    expect(c.dyn.state?.key).toBe(KEY);
    expect(c.scene().gr?.has[0]).toBe(1);
    c.applyView(audioView({ dynamics: dynamicsInfo({ node: 5 }) }));
    expect(c.dyn.state).toBeNull();
    expect(c.scene().gr).toBeNull();
  });

  it('ストアから追い出されていた（404）なら表示を再要求する', async () => {
    const clock = fakeClock();
    const io = fakeFetch();
    let stale = 0;
    const c = new WaveController({
      fetch: io.fetch,
      scheduler: clock.scheduler,
      now: clock.now,
      onDynStale: () => stale++,
    });
    c.resize(1000, 300, 1);
    c.setSession(S);
    c.setShape({ rate: 48_000, channels: 2, frames: TOTAL });
    c.setDynamics({ node: 2, anchor: 0, overlay: true });
    c.applyView(audioView({ dynamics: dynamicsInfo({ ready: [{ start: 0, end: 1 }] }) }));
    io.reject(dynUrl(65_536, 0), new WaveHttpError(404));
    await settle();
    expect(stale).toBe(1);
    // 同じ状態のうちは取り直さない
    const before = io.calls.length;
    c.dyn.pump();
    expect(io.calls.length).toBe(before);
  });

  it('尺はキーごとに深くなるだけ。キーが替わっても、新しいキーの全体の量が届くまでは深くなるだけ', () => {
    const { c } = setup();
    c.setDynamics({ node: 2, anchor: 0, overlay: true });
    const at = (key: string, low: number | null, complete = false) =>
      c.applyView(
        audioView({
          dynamics: dynamicsInfo({ key, complete, extent: low === null ? null : { low, high: 0 } }),
        }),
      );
    at(KEY, -500);
    expect(c.dyn.scale).toBe(12);
    at(KEY, -3_000);
    expect(c.dyn.scale).toBe(48);
    at(KEY, -500);
    expect(c.dyn.scale).toBe(48);
    const other = 'ffffffffffffffffffffffffffffffff';
    at(other, null);
    expect(c.dyn.scale).toBe(48);
    // 作り始め位置の近くだけ（浅い）では縮めない
    at(other, -1_000);
    expect(c.dyn.scale).toBe(48);
    // 全体が届いたら決め直す。そのあとは深くなるだけ
    at(other, -1_000, true);
    expect(c.dyn.scale).toBe(12);
    at(other, -500, true);
    expect(c.dyn.scale).toBe(12);
    // キーが替わって途中でも、深くなるなら深くする（全体が届いたら決め直す）
    const third = 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee';
    at(third, -2_000);
    expect(c.dyn.scale).toBe(24);
    at(third, -2_000, true);
    expect(c.dyn.scale).toBe(24);
  });

  it('同じノードでキーが替わったら、新しいキーの列がない部分を前のキーの画像で埋める（重ね・列。並びは読んだキーのもの）', async () => {
    const { c, io } = setup();
    c.setDynamics({ node: 2, anchor: 0, overlay: true });
    c.applyView(audioView({ dynamics: dynamicsInfo({ ready: [{ start: 0, end: 1 }] }) }));
    io.resolve(
      dynUrl(65_536, 0),
      dynTileBytes(65_536, 0, TOTAL, 2, () => -300),
    );
    await settle();
    // 操作中の編集操作：新しいキーではまだ作っていない（系列 1 本の並び）
    const other = 'ffffffffffffffffffffffffffffffff';
    const one = [{ band: null, signal: { type: 'channel' as const, index: 0 }, active: true }];
    c.applyView(audioView({ dynamics: dynamicsInfo({ key: other, pending: true, layout: one }) }));
    expect(c.dyn.state?.key).toBe(other);
    expect(c.dyn.previous?.key).toBe(KEY);
    expect(c.scene().gr?.has[0]).toBe(1);
    expect(c.scene().gr?.values[0]).toBeCloseTo(-3);
    const read = c.dyn.readAt(0);
    expect(read?.layout).toEqual(dynamicsInfo().layout);
    expect(read?.sample.series[0]).toBeCloseTo(-3);
    // まだ何もないキーに続けて替わっても、前のキーの画像を残す
    const third = 'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee';
    c.applyView(audioView({ dynamics: dynamicsInfo({ key: third, pending: true }) }));
    expect(c.dyn.previous?.key).toBe(KEY);
    // 新しいキーのタイルが届けばそちらを読む
    c.applyView(
      audioView({
        dynamics: dynamicsInfo({ key: other, layout: one, ready: [{ start: 0, end: 1 }] }),
      }),
    );
    io.resolve(
      editDynUrl(S, other, 65_536, 0),
      dynTileBytes(65_536, 0, TOTAL, 1, () => -600),
    );
    await settle();
    expect(c.scene().gr?.values[0]).toBeCloseTo(-6);
    expect(c.dyn.readAt(0)?.layout).toEqual(one);
    // ほかのノードに替えたら前の層は捨てる
    c.setDynamics({ node: 3, anchor: 0, overlay: true });
    expect(c.dyn.previous).toBeNull();
  });
});
