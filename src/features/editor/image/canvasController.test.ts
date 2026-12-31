import { describe, expect, it, type Mock, vi } from 'vitest';

import type { EditImageView, EditImageViewport } from '../../../ipc/edit';
import { CanvasController, IDLE_MS, type Scene, type Scheduler } from './canvasController';
import type { TileBitmap } from './tileTable';
import { TileHttpError } from './tiles';

const SESSION = 'abc123';

function view(over: Partial<EditImageView> = {}): EditImageView {
  return {
    type: 'image',
    rev: 1,
    level: 0,
    fallback: null,
    fullWidth: 600,
    fullHeight: 300,
    width: 600,
    height: 300,
    frames: [{ index: 0, x: 0, y: 0, w: 600, h: 300, durationMs: null }],
    format: 'rgba8',
    colorSpace: 'srgb',
    unmanagedColorProfile: null,
    spaceReset: false,
    tile: 256,
    changed: { type: 'all' },
    metaChanged: true,
    warnings: [],
    nodes: [],
    drawnNodes: 0,
    ms: 1,
    ...over,
  };
}

const WHOLE: EditImageViewport = {
  type: 'image',
  frame: 0,
  rect: null,
  scale: 1,
  interacting: false,
  focus: null,
};

/** 編集操作で進める時計。 */
function fakeScheduler() {
  const frames: (() => void)[] = [];
  const timers = new Map<number, { cb: () => void; ms: number }>();
  let id = 0;
  const scheduler: Scheduler = {
    frame: (cb) => {
      frames.push(cb);
      return ++id;
    },
    cancelFrame: () => undefined,
    later: (cb, ms) => {
      timers.set(++id, { cb, ms });
      return id;
    },
    cancelLater: (t) => {
      timers.delete(t);
    },
  };
  return {
    scheduler,
    runFrames: () => frames.splice(0).forEach((cb) => cb()),
    runTimers: () => {
      const list = [...timers.values()];
      timers.clear();
      list.forEach((t) => t.cb());
    },
    timers,
  };
}

interface FakeBitmap extends TileBitmap {
  url: string;
  close: Mock<() => void>;
}

/** 読み込みを編集操作で返すダミー。 */
function fakeLoader() {
  const pending = new Map<
    string,
    { resolve: (b: FakeBitmap) => void; reject: (e: unknown) => void; w: number; h: number }
  >();
  const urls: string[] = [];
  const load = vi.fn(
    (url: string, _format: string, w: number, h: number) =>
      new Promise<TileBitmap>((resolve, reject) => {
        urls.push(url);
        pending.set(url, { resolve, reject, w, h });
      }),
  );
  const resolve = async (url: string) => {
    const p = pending.get(url);
    if (!p) throw new Error(`読んでいない：${url}`);
    pending.delete(url);
    const b: FakeBitmap = { url, width: p.w, height: p.h, close: vi.fn<() => void>() };
    p.resolve(b);
    await new Promise((r) => setTimeout(r, 0));
    return b;
  };
  const reject = async (url: string, error: unknown) => {
    const p = pending.get(url);
    if (!p) throw new Error(`読んでいない：${url}`);
    pending.delete(url);
    p.reject(error);
    await new Promise((r) => setTimeout(r, 0));
  };
  return { load, urls, pending, resolve, reject };
}

const url = (rev: number, level: number, tx: number, ty: number, frame = 0) =>
  `kura://localhost/edit/${SESSION}/${rev}/${level}/${frame}/${tx}/${ty}`;

function setup(options: { pixelArt?: boolean; dpr?: number; w?: number; h?: number } = {}) {
  const clock = fakeScheduler();
  const loader = fakeLoader();
  const scenes: Scene[] = [];
  const onIdle = vi.fn();
  const onInfo = vi.fn();
  const c = new CanvasController({
    scheduler: clock.scheduler,
    load: loader.load,
    draw: (_s, scene) => scenes.push(scene),
    format: 'rgba',
    onIdle,
    onInfo,
  });
  c.setSession(SESSION);
  c.setImage({ w: options.w ?? 600, h: options.h ?? 300, pixelArt: options.pixelArt ?? false });
  c.resize(800, 600, options.dpr ?? 1);
  clock.runTimers();
  onIdle.mockClear();
  return { c, clock, loader, scenes, onIdle, onInfo };
}

describe('表示の結果とタイル', () => {
  it('最初の表示（all）では見えているタイルを今の rev で取りに行く（同時に 6 枚まで）', () => {
    const { c, loader } = setup();
    expect(c.zoom).toBe(1); // 600×300 は 800×600 に収まる（広げない）
    c.applyView(view(), 0, WHOLE);
    expect(loader.urls).toEqual([
      url(1, 0, 0, 0),
      url(1, 0, 1, 0),
      url(1, 0, 2, 0),
      url(1, 0, 0, 1),
      url(1, 0, 1, 1),
      url(1, 0, 2, 1),
    ]);
    // 右端・下端のタイルは小さい（RGBA8 の長さの確認に使う）
    expect(loader.load).toHaveBeenCalledWith(url(1, 0, 2, 1), 'rgba', 88, 44, 'srgb');
  });

  it('変わったタイルだけを、その rev で取り直す（ほかは同じ URL・持っている画像のまま）', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, WHOLE);
    for (const u of [...loader.urls]) await loader.resolve(u);
    loader.urls.length = 0;
    c.applyView(
      view({ rev: 2, changed: { type: 'tiles', frames: [{ frame: 0, tiles: [[1, 0]] }] } }),
      1,
      WHOLE,
    );
    expect(loader.urls).toEqual([url(2, 0, 1, 0)]);
  });

  it('要求した範囲の外のタイルは取りに行かない（有効でない。止まったら範囲を広げて再要求する）', () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, { ...WHOLE, rect: { x: 0, y: 0, w: 100, h: 100 } });
    expect(loader.urls).toEqual([url(1, 0, 0, 0)]);
  });

  it('古い rev の URL が 404 なら、今の表示の rev で取り直す（内容は同じ）', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, { ...WHOLE, rect: { x: 0, y: 0, w: 100, h: 100 } });
    await loader.resolve(url(1, 0, 0, 0));
    // rev 5 の表示で、範囲を広げた：(1,0) は前の rev 1 のまま（報告に挙がらない）
    c.applyView(view({ rev: 5, changed: { type: 'tiles', frames: [] } }), 1, {
      ...WHOLE,
      rect: { x: 0, y: 0, w: 300, h: 100 },
    });
    expect(loader.urls).toContain(url(1, 0, 1, 0));
    await loader.reject(url(1, 0, 1, 0), new TileHttpError(404));
    expect(loader.urls).toContain(url(5, 0, 1, 0));
    await loader.resolve(url(5, 0, 1, 0));
    expect(c.tiles.get('0/0/1/0')?.rev).toBe(1);
  });

  it('404 の取り直しは、そのとき表示している rev で（読んでいる間に表示が進んでも空かない）', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, { ...WHOLE, rect: { x: 0, y: 0, w: 100, h: 100 } });
    await loader.resolve(url(1, 0, 0, 0));
    const wide = { ...WHOLE, rect: { x: 0, y: 0, w: 300, h: 100 } };
    c.applyView(view({ rev: 10, changed: { type: 'tiles', frames: [] } }), 1, wide);
    expect(loader.urls).toContain(url(1, 0, 1, 0));
    // Rust が配るのは今と直前の表示だけ：rev 10 はもう配られない
    c.applyView(view({ rev: 11, changed: { type: 'tiles', frames: [] } }), 2, wide);
    c.applyView(view({ rev: 12, changed: { type: 'tiles', frames: [] } }), 3, wide);
    await loader.reject(url(1, 0, 1, 0), new TileHttpError(404));
    expect(loader.urls).toContain(url(12, 0, 1, 0));
    expect(loader.urls).not.toContain(url(10, 0, 1, 0));
    await loader.resolve(url(12, 0, 1, 0));
    expect(c.tiles.get('0/0/1/0')?.rev).toBe(1);
  });

  it('読んでいる間にタイルが変わったら、404 は取り直さず今の rev を読む', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, { ...WHOLE, rect: { x: 0, y: 0, w: 100, h: 100 } });
    await loader.resolve(url(1, 0, 0, 0));
    const wide = { ...WHOLE, rect: { x: 0, y: 0, w: 300, h: 100 } };
    c.applyView(view({ rev: 10, changed: { type: 'tiles', frames: [] } }), 1, wide);
    c.applyView(
      view({ rev: 11, changed: { type: 'tiles', frames: [{ frame: 0, tiles: [[1, 0]] }] } }),
      2,
      wide,
    );
    await loader.reject(url(1, 0, 1, 0), new TileHttpError(404));
    await loader.resolve(url(11, 0, 1, 0));
    expect(c.tiles.get('0/0/1/0')?.rev).toBe(11);
  });

  it('描く内容：見えているタイルを画像の矩形の中に、拡大は最近傍で。市松模様は透明を持てる形式だけ', async () => {
    const { c, loader, clock, scenes } = setup();
    c.attach({ canvas: document.createElement('canvas'), checker: null });
    c.applyView(view(), 0, WHOLE);
    for (const u of [...loader.urls]) await loader.resolve(u);
    clock.runFrames();
    const scene = scenes[scenes.length - 1];
    expect(scene?.clip).toEqual({ x: 100, y: 150, w: 600, h: 300 });
    expect(scene?.tiles).toHaveLength(6);
    expect(scene?.tiles[0]).toMatchObject({ dx: 100, dy: 150, dw: 256, dh: 256, smoothing: false });
    expect(scene?.checker).toEqual({ x: 100, y: 150, w: 600, h: 300 });
    c.applyView(view({ rev: 2, format: 'rgb8', changed: { type: 'tiles', frames: [] } }), 1, WHOLE);
    expect(c.scene().checker).toBeNull();
  });

  it('見えているタイルが出そろったら一度だけ ready を通知する', async () => {
    const { c, loader, onInfo } = setup();
    c.applyView(view(), 0, WHOLE);
    expect(c.scene().tiles).toHaveLength(0);
    for (const u of [...loader.urls]) await loader.resolve(u);
    c.scene();
    expect(onInfo).toHaveBeenLastCalledWith(expect.objectContaining({ ready: true }));
  });

  it('レベルが替わった直後は、前のレベルのタイルで足りない部分を埋める（そのレベルの古い画像は出さない）', async () => {
    const { c, loader } = setup({ w: 4000, h: 2000 });
    const big = (over: Partial<EditImageView>) =>
      view({
        fullWidth: 4000,
        fullHeight: 2000,
        width: 1000,
        height: 500,
        level: 2,
        frames: [{ index: 0, x: 0, y: 0, w: 1000, h: 500, durationMs: null }],
        ...over,
      });
    c.applyView(big({}), 0, WHOLE);
    for (const u of [...loader.urls]) await loader.resolve(u);
    c.setZoom(1);
    c.applyView(
      big({
        level: 0,
        width: 4000,
        height: 2000,
        frames: [{ index: 0, x: 0, y: 0, w: 4000, h: 2000, durationMs: null }],
      }),
      1,
      WHOLE,
    );
    const scene = c.scene();
    expect(scene.tiles.length).toBeGreaterThan(0);
    expect(scene.tiles.every((t) => t.clip !== null)).toBe(true);
  });

  it('レベルを替えたあとに rev が進んだら（内容が変わったら）、前のレベルのタイルで埋めない', async () => {
    const { c, loader } = setup({ w: 4000, h: 2000 });
    const big = (over: Partial<EditImageView>) =>
      view({
        fullWidth: 4000,
        fullHeight: 2000,
        width: 4000,
        height: 2000,
        level: 0,
        frames: [{ index: 0, x: 0, y: 0, w: 4000, h: 2000, durationMs: null }],
        ...over,
      });
    c.applyView(
      big({
        level: 2,
        width: 1000,
        height: 500,
        frames: [{ index: 0, x: 0, y: 0, w: 1000, h: 500, durationMs: null }],
      }),
      0,
      WHOLE,
    );
    for (const u of [...loader.urls]) await loader.resolve(u);
    c.setZoom(1);
    c.applyView(big({}), 1, WHOLE);
    expect(c.scene().tiles.some((t) => t.clip !== null)).toBe(true);
    // 反転のように全体が変わった：段 2 の画像は編集の前の内容
    c.applyView(big({ rev: 5 }), 2, WHOLE);
    c.panBy(-300, -200);
    expect(c.scene().tiles).toHaveLength(0);
  });

  it('同じレベルでも形が変わったら（all で大きさが違う）、そのレベルの古い画像は出さない', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, WHOLE);
    const old: FakeBitmap[] = [];
    for (const u of [...loader.urls]) old.push(await loader.resolve(u));
    c.applyView(
      view({
        rev: 2,
        fullWidth: 300,
        fullHeight: 300,
        width: 300,
        height: 300,
        frames: [{ index: 0, x: 0, y: 0, w: 300, h: 300, durationMs: null }],
      }),
      1,
      WHOLE,
    );
    expect(c.scene().tiles).toHaveLength(0);
    expect(old.every((b) => b.close.mock.calls.length === 1)).toBe(true);
  });

  it('同じ形の all（内容だけが変わった）では、新しい画像が届くまで古い画像を出す', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, WHOLE);
    for (const u of [...loader.urls]) await loader.resolve(u);
    c.applyView(view({ rev: 2 }), 1, WHOLE);
    expect(c.scene().tiles).toHaveLength(6);
  });

  it('閉じたら画像をすべて close し、あとから届いた画像も close する', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, WHOLE);
    const first = await loader.resolve(url(1, 0, 0, 0));
    c.dispose();
    expect(first.close).toHaveBeenCalledOnce();
    const late = await loader.resolve(url(1, 0, 1, 0));
    expect(late.close).toHaveBeenCalledOnce();
  });
});

describe('ズーム・パンと再要求', () => {
  it('止まって 100ms で、見えている範囲と倍率 × DPR を再要求する', () => {
    const { c, clock, onIdle } = setup({ dpr: 2, w: 4000, h: 3000 });
    c.setZoom(1);
    c.panBy(-10, 0);
    expect(onIdle).not.toHaveBeenCalled();
    expect([...clock.timers.values()].map((t) => t.ms)).toEqual([IDLE_MS]);
    clock.runTimers();
    expect(onIdle).toHaveBeenCalledOnce();
    const vp = onIdle.mock.calls[0]?.[0] as EditImageViewport;
    expect(vp.scale).toBe(2);
    expect(vp.rect).not.toBeNull();
    expect(vp.interacting).toBe(false);
  });

  it('画像全体が入るなら範囲は null（全体）', () => {
    const { c } = setup();
    expect(c.viewport().rect).toBeNull();
  });

  it('ドット絵は装置の画素の整数倍に吸着し、位置も装置の画素にそろえる', () => {
    const { c } = setup({ pixelArt: true, dpr: 2, w: 64, h: 64 });
    expect((c.zoom * 2) % 1).toBe(0);
    c.zoomAt(1.13, 333.3, 222.2);
    expect((c.zoom * 2) % 1).toBe(0);
    expect((c.transform.ox * 2) % 1).toBe(0);
    c.actualSize();
    expect(c.zoom).toBe(1);
    expect(c.fitting).toBe(false);
    c.fit();
    expect(c.fitting).toBe(true);
  });

  it('表示の結果で画像が小さくなったら（切り抜いた）、収め直した倍率で止まってから再要求する', () => {
    const { c, clock, onIdle } = setup({ dpr: 2, w: 4000, h: 3000 });
    const sized = (w: number, h: number, over: Partial<EditImageView> = {}) =>
      view({
        fullWidth: w,
        fullHeight: h,
        width: w,
        height: h,
        frames: [{ index: 0, x: 0, y: 0, w, h, durationMs: null }],
        ...over,
      });
    const before = c.zoom;
    c.applyView(sized(4000, 3000), 0, { ...WHOLE, scale: before * 2 });
    clock.runTimers();
    onIdle.mockClear();
    c.applyView(sized(1000, 750, { rev: 2 }), 1, { ...WHOLE, scale: before * 2 });
    expect(c.zoom).toBeGreaterThan(before);
    expect(onIdle).not.toHaveBeenCalled();
    clock.runTimers();
    expect(onIdle).toHaveBeenCalledOnce();
    const vp = onIdle.mock.calls[0]?.[0] as EditImageViewport;
    expect(vp.scale).toBe(c.zoom * 2);
  });

  it('収めていない表示で見ていた範囲が新しい画像の外になったら、新しい画像の中を再要求する', () => {
    const { c, clock, onIdle } = setup({ w: 4000, h: 3000 });
    const sized = (w: number, h: number, over: Partial<EditImageView> = {}) =>
      view({
        fullWidth: w,
        fullHeight: h,
        width: w,
        height: h,
        frames: [{ index: 0, x: 0, y: 0, w, h, durationMs: null }],
        ...over,
      });
    c.setZoom(1);
    c.panBy(-3000, 0);
    clock.runTimers();
    const right = c.viewport();
    expect(right.rect?.x ?? 0).toBeGreaterThan(1000);
    c.applyView(sized(4000, 3000), 0, right);
    onIdle.mockClear();
    c.applyView(sized(1000, 750, { rev: 2 }), 1, right);
    clock.runTimers();
    expect(onIdle).toHaveBeenCalledOnce();
    const vp = onIdle.mock.calls[0]?.[0] as EditImageViewport;
    const rect = vp.rect ?? { x: 0, y: 0, w: 1000, h: 750 };
    expect(rect.x + rect.w).toBeLessThanOrEqual(1000);
    expect(rect.y + rect.h).toBeLessThanOrEqual(750);
  });

  it('開いた直後（表示の前）の大きさの置き直しでは再要求しない', () => {
    const { c, clock, onIdle } = setup();
    c.setImage({ w: 1200, h: 600, pixelArt: false });
    expect(clock.timers.size).toBe(0);
    expect(onIdle).not.toHaveBeenCalled();
  });

  it('フレームを替えたらすぐ再要求する', () => {
    const { c, onIdle } = setup();
    c.setFrame(2);
    expect(onIdle).toHaveBeenCalledWith(expect.objectContaining({ frame: 2 }));
  });
});

describe('仮のストローク', () => {
  const spec = {
    tool: 'pen' as const,
    color: { rgba: [255, 0, 0, 255] as [number, number, number, number], index: null },
    blend: 'over' as const,
    brush: { shape: 'square' as const, size: 1 },
    pixelPerfect: false,
    frame: 0,
    bounds: { x: 0, y: 0, w: 600, h: 300 },
    indexed: false,
  };

  it('描き終えたら動作を返し、その要求の表示のタイルを解き終えたら外す', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, WHOLE);
    for (const u of [...loader.urls]) await loader.resolve(u);
    c.beginStroke(spec, [1, 1]);
    c.extendStroke([[3, 1]]);
    expect(c.drawing).toBe(true);
    expect(c.scene().overlays).toHaveLength(1);
    const done = c.endStroke();
    expect(done?.action).toMatchObject({ type: 'stroke', tool: 'pen' });
    expect(c.lineStart(0)).toEqual([3, 1]);
    if (!done) return;
    c.strokeSent(done.pending, 3, 0);
    c.applyView(
      view({ rev: 3, changed: { type: 'tiles', frames: [{ frame: 0, tiles: [[0, 0]] }] } }),
      3,
      WHOLE,
    );
    // タイルを解くまでは残す
    expect(c.scene().overlays).toHaveLength(1);
    await loader.resolve(url(3, 0, 0, 0));
    expect(c.scene().overlays).toHaveLength(0);
  });

  it('同じタイルを rev 6・rev 7 で：rev 6 が届いても rev 7 を待つブラシは外さず、rev 7 を読み終えてから外す', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, WHOLE);
    for (const u of [...loader.urls]) await loader.resolve(u);
    const draw = (seq: number, at: [number, number]) => {
      c.beginStroke(spec, at);
      const done = c.endStroke();
      if (!done) throw new Error('ブラシがない');
      c.strokeSent(done.pending, seq, 0);
    };
    const changed = (rev: number) =>
      view({ rev, changed: { type: 'tiles', frames: [{ frame: 0, tiles: [[0, 0]] }] } });
    draw(5, [1, 1]);
    c.applyView(changed(6), 5, WHOLE);
    expect(loader.urls).toContain(url(6, 0, 0, 0));
    draw(6, [2, 2]);
    c.applyView(changed(7), 6, WHOLE);
    // キーごとに 1 本：rev 6 を読み終えるまで rev 7 は読まない（届く順が入れ替わらない）
    expect(loader.urls).not.toContain(url(7, 0, 0, 0));
    await loader.resolve(url(6, 0, 0, 0));
    expect(c.scene().overlays).toHaveLength(2);
    expect(c.tiles.get('0/0/0/0')?.rev).toBe(6);
    expect(loader.urls).toContain(url(7, 0, 0, 0));
    await loader.resolve(url(7, 0, 0, 0));
    expect(c.scene().overlays).toHaveLength(0);
    expect(c.tiles.get('0/0/0/0')?.rev).toBe(7);
  });

  it('取り消しで rev が戻ったあとに届いた先の rev の画像は、今の画像を上書きしない', async () => {
    const { c, loader } = setup();
    c.applyView(view(), 0, WHOLE);
    for (const u of [...loader.urls]) await loader.resolve(u);
    const tile = (rev: number) =>
      view({ rev, changed: { type: 'tiles', frames: [{ frame: 0, tiles: [[0, 0]] }] } });
    c.applyView(tile(2), 1, WHOLE);
    c.applyView(tile(1), 2, WHOLE);
    const late = await loader.resolve(url(2, 0, 0, 0));
    expect(late.close).toHaveBeenCalledOnce();
    expect(c.tiles.get('0/0/0/0')?.rev).toBe(1);
  });

  it('拒否された・やめたブラシはすぐ外す', () => {
    const { c } = setup();
    c.beginStroke(spec, [1, 1]);
    expect(c.cancelStroke()).toBe(true);
    expect(c.scene().overlays).toHaveLength(0);
    c.beginStroke(spec, [1, 1]);
    const done = c.endStroke();
    if (!done) throw new Error('ブラシがない');
    c.strokeSent(done.pending, 4, 0);
    c.onRejected(4, 0);
    expect(c.scene().overlays).toHaveLength(0);
  });

  it('描ける範囲と点の判定（フレームの列はそのフレームの矩形）', () => {
    const { c } = setup();
    expect(c.contains([0, 0])).toBe(true);
    expect(c.contains([600, 0])).toBe(false);
    c.applyView(
      view({
        frames: [
          { index: 0, x: 0, y: 0, w: 32, h: 32, durationMs: 100 },
          { index: 1, x: 10, y: 10, w: 8, h: 8, durationMs: 100 },
        ],
      }),
      0,
      WHOLE,
    );
    c.setFrame(1);
    expect(c.frameBounds()).toEqual({ x: 10, y: 10, w: 8, h: 8 });
    expect(c.contains([5, 5])).toBe(false);
  });
});

describe('自己点検に渡すタイル', () => {
  it('今の表示の有効なタイルを、見えているものから', () => {
    const { c } = setup();
    expect(c.probeTiles()).toBeNull();
    c.applyView(view({ rev: 4 }), 0, WHOLE);
    const probe = c.probeTiles(2);
    expect(probe).toMatchObject({ rev: 4, level: 0, frame: 0, colorSpace: 'srgb' });
    expect(probe?.tiles).toEqual([
      { tx: 0, ty: 0, w: 256, h: 256 },
      { tx: 1, ty: 0, w: 256, h: 256 },
    ]);
  });
});

describe('色空間の切替（Display P3 ↔ sRGB）', () => {
  it('最初の view が届く前は scene.colorSpace が null で、届いてから確定する', () => {
    const { c } = setup();
    expect(c.scene().colorSpace).toBeNull();
    c.applyView(view({ colorSpace: 'display-p3' }), 0, WHOLE);
    expect(c.scene().colorSpace).toBe('display-p3');
  });

  it('色空間が変わると旧タイルを破棄し、進行中だった旧色空間の bitmap は破棄（close）して混入させない', async () => {
    const { c, loader } = setup();
    c.applyView(view({ rev: 1, colorSpace: 'display-p3' }), 0, WHOLE);
    expect(loader.load).toHaveBeenCalledWith(url(1, 0, 0, 0), 'rgba', 256, 256, 'display-p3');
    const p3Tile0 = await loader.resolve(url(1, 0, 0, 0));
    expect(c.tiles.get('0/0/0/0')?.rev).toBe(1);

    // タイル (1, 0) はまだ読み込み中のまま sRGB に切り替える（changed: tiles 空でも強制再取得）
    c.applyView(
      view({
        rev: 2,
        colorSpace: 'srgb',
        changed: { type: 'tiles', frames: [] },
      }),
      1,
      WHOLE,
    );
    expect(p3Tile0.close).toHaveBeenCalledOnce();
    expect(c.tiles.get('0/0/0/0')).toBeNull();
    expect(loader.load).toHaveBeenCalledWith(url(2, 0, 0, 0), 'rgba', 256, 256, 'srgb');

    // 旧色空間で進行中だった (1, 0) が後から届いても即 close されて表に入らない
    const staleP3 = await loader.resolve(url(1, 0, 1, 0));
    expect(staleP3.close).toHaveBeenCalledOnce();
    expect(c.tiles.get('0/0/1/0')).toBeNull();

    // 新しい sRGB タイルは正しく格納される
    await loader.resolve(url(2, 0, 0, 0));
    expect(c.tiles.get('0/0/0/0')?.rev).toBe(2);
  });

  it('既に表示中なら attach() で同期描画し、既存タイルがある再接続時の空白フレームを防ぐ', () => {
    const { c, scenes } = setup();
    c.applyView(view({ rev: 1, colorSpace: 'display-p3' }), 0, WHOLE);
    const before = scenes.length;
    c.attach({ canvas: document.createElement('canvas'), checker: null });
    expect(scenes.length).toBe(before + 1);
    expect(scenes[scenes.length - 1]?.colorSpace).toBe('display-p3');
  });

  it('MAX_LOADS（6 本）進行中に色空間が切り替わっても、旧世代の完了／失敗で pump() が再開して全タイルが読まれ ready になる', async () => {
    const { c, loader, onInfo } = setup();
    // 600×300 は 3×2 = 6 タイルちょうど MAX_LOADS を埋め切る
    c.applyView(view({ rev: 1, colorSpace: 'display-p3' }), 0, WHOLE);
    expect(loader.pending.size).toBe(6);

    // 6 本すべて未解決のまま sRGB へ切替（applyView 内の pump は空き枠 0 で何も開始できない）
    c.applyView(view({ rev: 2, colorSpace: 'srgb' }), 1, WHOLE);
    expect(loader.pending.size).toBe(6);
    expect([...loader.pending.keys()].every((u) => u.includes('/1/0/0/'))).toBe(true);

    // 旧世代の 6 本が一部解決・一部失敗で終わるたびに空き枠で新世代（rev=2）が開始される
    const oldUrls = [...loader.pending.keys()];
    for (let i = 0; i < oldUrls.length; i++) {
      const u = oldUrls[i];
      if (!u) continue;
      if (i % 2 === 0) {
        const b = await loader.resolve(u);
        expect(b.close).toHaveBeenCalledOnce();
      } else {
        await loader.reject(u, new TileHttpError(404));
      }
    }

    // 新世代 rev=2 の 6 本がすべて開始されている
    const newUrls = [...loader.pending.keys()];
    expect(newUrls).toHaveLength(6);
    expect(newUrls.every((u) => u.includes('/2/0/0/'))).toBe(true);

    // 新世代をすべて解決すると ready: true になる
    for (const u of newUrls) await loader.resolve(u);
    c.scene();
    expect(onInfo).toHaveBeenLastCalledWith(expect.objectContaining({ ready: true }));
    expect(c.tiles.get('0/0/0/0')?.rev).toBe(2);
  });

  it('Undo で同じ rev かつ新 epoch に戻った直後に旧 epoch の同 rev 応答が来ても、新 epoch の loadingRev を破壊せず重複フェッチしない', async () => {
    // 同一 URL に対する複数回の load を FIFO で個別に解決できるローダ
    const queue: {
      url: string;
      colorSpace: string;
      resolve: (b: FakeBitmap) => void;
      w: number;
      h: number;
    }[] = [];
    const load = vi.fn(
      (u: string, _format: string, w: number, h: number, colorSpace: string) =>
        new Promise<TileBitmap>((resolve) => {
          queue.push({ url: u, colorSpace, resolve, w, h });
        }),
    );
    const clock = fakeScheduler();
    const c = new CanvasController({ load, scheduler: clock.scheduler });
    c.resize(800, 600, 1);
    c.setSession(SESSION);
    c.setImage({ w: 200, h: 200, pixelArt: false });

    const oneTileView = (rev: number, colorSpace: 'srgb' | 'display-p3') =>
      view({
        rev,
        fullWidth: 200,
        fullHeight: 200,
        width: 200,
        height: 200,
        frames: [{ index: 0, x: 0, y: 0, w: 200, h: 200, durationMs: null }],
        colorSpace,
      });

    // epoch 0: rev=0 (srgb) が読み込み開始（未解決）
    c.applyView(oneTileView(0, 'srgb'), 0, WHOLE);
    expect(queue).toHaveLength(1);
    const oldEpochReq = queue[0]!;
    expect(oldEpochReq.colorSpace).toBe('srgb');

    // epoch 1: rev=1 (display-p3) へ切替
    c.applyView(oneTileView(1, 'display-p3'), 1, WHOLE);
    expect(queue).toHaveLength(2);
    expect(queue[1]?.colorSpace).toBe('display-p3');

    // epoch 2: Undo で再び rev=0 (srgb) に戻る（新 epoch の rev=0 読み込みが開始）
    c.applyView(oneTileView(0, 'srgb'), 2, WHOLE);
    expect(queue).toHaveLength(3);
    const newEpochReq = queue[2]!;
    expect(newEpochReq.url).toBe(oldEpochReq.url);
    expect(newEpochReq.colorSpace).toBe('srgb');

    // 旧 epoch 0 の rev=0 が遅れて完了 → 即 close され、新 epoch 2 の loadingRev を壊さない（4 回目の重複 load が走らない！）
    const staleBitmap: FakeBitmap = {
      url: oldEpochReq.url,
      width: 200,
      height: 200,
      close: vi.fn(),
    };
    oldEpochReq.resolve(staleBitmap);
    await new Promise((r) => setTimeout(r, 0));
    expect(staleBitmap.close).toHaveBeenCalledOnce();
    expect(load).toHaveBeenCalledTimes(3);
    expect(c.tiles.get('0/0/0/0')).toBeNull();

    // 新 epoch 2 の rev=0 が完了すると正しく格納される
    const freshBitmap: FakeBitmap = {
      url: newEpochReq.url,
      width: 200,
      height: 200,
      close: vi.fn(),
    };
    newEpochReq.resolve(freshBitmap);
    await new Promise((r) => setTimeout(r, 0));
    expect(freshBitmap.close).not.toHaveBeenCalled();
    expect(c.tiles.get('0/0/0/0')?.rev).toBe(0);
    expect(c.tiles.get('0/0/0/0')?.bitmap).toBe(freshBitmap);
  });

  it('非破壊比較（M19 段 7 C1/C2/M2）：独立 compareTiles で非等方 mapping を軸ごと適用し、解除でメインタイルを 0 ms 復元する', async () => {
    const load = vi.fn((u: string, _format: string, w: number, h: number, colorSpace: string) =>
      Promise.resolve({
        url: u,
        width: w,
        height: h,
        colorSpace,
        close: vi.fn(),
      } as unknown as TileBitmap),
    );
    const clock = fakeScheduler();
    const c = new CanvasController({ load, scheduler: clock.scheduler });
    c.resize(800, 600, 1);
    c.setSession(SESSION);
    c.setImage({ w: 200, h: 100, pixelArt: false });

    const mainView = view({
      rev: 5,
      fullWidth: 200,
      fullHeight: 100,
      width: 200,
      height: 100,
      frames: [{ index: 0, x: 0, y: 0, w: 200, h: 100, durationMs: null }],
    });
    c.applyView(mainView, 1, WHOLE);
    await new Promise((r) => setTimeout(r, 0));
    const mainTileBefore = c.tiles.get('0/0/0/0')?.bitmap;
    expect(mainTileBefore).toBeDefined();
    const mainLoadsBefore = load.mock.calls.length;

    // 非等方リサイズ相当の mapping（scaleX: 2, scaleY: 0.5, offsetX: 10, offsetY: 20）で比較表示
    c.setCompareView(
      {
        key: '0123456789abcdef',
        rev: 5,
        level: 0,
        fallback: null,
        fullWidth: 100,
        fullHeight: 200,
        width: 100,
        height: 200,
        frames: [{ index: 0, x: 0, y: 0, w: 100, h: 200, durationMs: null }],
        format: 'rgba8',
        colorSpace: 'display-p3',
        tile: 256,
        changed: { type: 'all' },
        mapping: { scaleX: 2, scaleY: 0.5, offsetX: 10, offsetY: 20 },
        ms: 1,
      },
      WHOLE,
    );
    await new Promise((r) => setTimeout(r, 0));

    // compare 用 URL（compare/0123456789abcdef/...）と display-p3 色空間で読み込み、メインタイルは一切壊されない
    const cmpCall = load.mock.calls.at(-1);
    expect(cmpCall?.[0]).toContain('/compare/0123456789abcdef/');
    expect(cmpCall?.[4]).toBe('display-p3');
    expect(c.tiles.get('0/0/0/0')?.bitmap).toBe(mainTileBefore);

    const cmpScene = c.scene();
    expect(cmpScene.tiles).toHaveLength(1);
    const t = c.transform;
    // 軸ごと scaleX=2, scaleY=0.5 で描画矩形 (dx, dy, dw, dh) が一致する
    expect(cmpScene.tiles[0]?.dx).toBeCloseTo(t.ox + 10 * t.zoom, 5);
    expect(cmpScene.tiles[0]?.dy).toBeCloseTo(t.oy + 20 * t.zoom, 5);
    expect(cmpScene.tiles[0]?.dw).toBeCloseTo(100 * 2 * t.zoom, 5);
    expect(cmpScene.tiles[0]?.dh).toBeCloseTo(200 * 0.5 * t.zoom, 5);

    // 比較解除：追加 load なし（0 ms）でメインの無傷なタイルへ即座に戻る
    const loadsBeforeClear = load.mock.calls.length;
    c.clearCompare();
    expect(c.comparing).toBe(false);
    expect(load.mock.calls.length).toBe(loadsBeforeClear);
    expect(load.mock.calls.length).toBeGreaterThan(mainLoadsBefore);
    const restored = c.scene();
    expect(restored.tiles[0]?.image).toBe(mainTileBefore);

    // mapping: null（回転等）はフィット領域へ収まり、compareImagePoint で範囲内座標を取得できる
    c.setCompareView(
      {
        key: 'fedcba9876543210',
        rev: 5,
        level: 0,
        fallback: null,
        fullWidth: 100,
        fullHeight: 100,
        width: 100,
        height: 100,
        frames: [{ index: 0, x: 0, y: 0, w: 100, h: 100, durationMs: null }],
        format: 'rgba8',
        colorSpace: 'srgb',
        tile: 256,
        changed: { type: 'all' },
        mapping: null,
        ms: 1,
      },
      WHOLE,
    );
    await new Promise((r) => setTimeout(r, 0));
    const rotScene = c.scene();
    const clip = rotScene.clip!;
    const centerX = clip.x + clip.w / 2;
    const centerY = clip.y + clip.h / 2;
    const pt = c.compareImagePoint(centerX, centerY);
    expect(pt).not.toBeNull();
    expect(pt![0]).toBeGreaterThanOrEqual(45);
    expect(pt![0]).toBeLessThanOrEqual(55);
    // 範囲外クリックは null
    expect(c.compareImagePoint(-1000, -1000)).toBeNull();
  });

  it('比較表示が一度描画可能になった後のパン／範囲更新では pending > 0 でも通常画像へフリッカー戻ししない（M4）', async () => {
    const pendingLoads: { url: string; resolve: (b: TileBitmap) => void }[] = [];
    const load = vi.fn(
      (u: string, _format: string, w: number, h: number) =>
        new Promise<TileBitmap>((resolve) => {
          pendingLoads.push({
            url: u,
            resolve: () =>
              resolve({ url: u, width: w, height: h, close: vi.fn() } as unknown as TileBitmap),
          });
        }),
    );
    const clock = fakeScheduler();
    const c = new CanvasController({ load, scheduler: clock.scheduler });
    c.resize(256, 256, 1);
    c.setSession(SESSION);
    c.setImage({ w: 512, h: 256, pixelArt: false });
    c.setZoom(1);

    const mainView = view({
      rev: 1,
      fullWidth: 512,
      fullHeight: 256,
      width: 512,
      height: 256,
      frames: [{ index: 0, x: 0, y: 0, w: 512, h: 256, durationMs: null }],
    });
    c.applyView(mainView, 1, WHOLE);
    while (pendingLoads.length > 0) pendingLoads.shift()!.resolve(null as never);
    await new Promise((r) => setTimeout(r, 0));
    const mainTile0 = c.tiles.get('0/0/0/0')?.bitmap;
    expect(mainTile0).toBeDefined();

    // 1. 比較初回オープン：左端タイル (0,0) のみ要求範囲にある状態で比較を開く
    const cmpView = {
      key: '1122334455667788',
      rev: 1,
      level: 0,
      fallback: null,
      fullWidth: 512,
      fullHeight: 256,
      width: 512,
      height: 256,
      frames: [{ index: 0, x: 0, y: 0, w: 512, h: 256, durationMs: null }],
      format: 'rgba8',
      colorSpace: 'srgb' as const,
      tile: 256,
      changed: { type: 'all' as const },
      mapping: { scaleX: 1, scaleY: 1, offsetX: 0, offsetY: 0 },
      ms: 1,
    };
    c.setCompareView(cmpView, { ...WHOLE, rect: { x: 0, y: 0, w: 256, h: 256 } });
    // 初回タイル到着前は通常画像で維持
    expect(c.scene().tiles[0]?.image).toBe(mainTile0);

    // 初回比較タイル (0,0) が到着 → compareReady になる
    while (pendingLoads.length > 0) pendingLoads.shift()!.resolve(null as never);
    await new Promise((r) => setTimeout(r, 0));
    const cmpTile0 = c.compareTiles.get('0/0/0/0')?.bitmap;
    expect(cmpTile0).toBeDefined();
    expect(c.scene().tiles.some((t) => t.image === cmpTile0)).toBe(true);

    // 2. パンして右側の未ロード比較タイル (1,0) が画面に入りつつ (0,0) も残る状態で pending > 0 になっても通常画像へ戻らず比較タイルを描き続ける
    c.panBy(-64, 0);
    c.setCompareView(cmpView, { ...WHOLE, rect: { x: 0, y: 0, w: 512, h: 256 } });
    expect(pendingLoads.length).toBeGreaterThan(0);
    const duringPan = c.scene();
    expect(duringPan.tiles.some((t) => t.image === mainTile0)).toBe(false);
    expect(duringPan.tiles.some((t) => t.image === cmpTile0)).toBe(true);
  });
});
