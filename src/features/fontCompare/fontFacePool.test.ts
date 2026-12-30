import { describe, expect, it } from 'vitest';

import {
  compareFontFamily,
  type FontFaceBackend,
  FontFacePool,
  MAX_ACTIVE_FONT_FACES,
} from './fontFacePool';

interface Deferred {
  promise: Promise<void>;
  resolve: () => void;
  reject: (err: unknown) => void;
}

function deferred(): Deferred {
  let resolve!: () => void;
  let reject!: (err: unknown) => void;
  const promise = new Promise<void>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

interface FakeFace {
  family: string;
  url: string;
  descriptors?: FontFaceDescriptors;
  loadDeferred: Deferred;
  added: boolean;
  settled: boolean;
  addCount: number;
  removeCount: number;
  events: string[];
}

function createFakeBackend() {
  const faces = new Map<string, FakeFace>();
  const events: string[] = [];
  const loadedSet = new Set<string>();
  let inflight = 0;
  let peakActive = 0;
  let peakCombined = 0;

  const backend: FontFaceBackend = {
    create(family, url, descriptors) {
      const loadDeferred = deferred();
      const record: FakeFace = {
        family,
        url,
        descriptors,
        loadDeferred,
        added: false,
        settled: false,
        addCount: 0,
        removeCount: 0,
        events,
      };
      faces.set(family, record);
      return {
        load: () => {
          inflight += 1;
          const combined = loadedSet.size + inflight;
          if (combined > peakCombined) {
            peakCombined = combined;
          }
          return loadDeferred.promise.then(
            () => {
              record.settled = true;
              inflight -= 1;
            },
            (err: unknown) => {
              record.settled = true;
              inflight -= 1;
              throw err;
            },
          );
        },
        add: () => {
          record.added = true;
          record.addCount += 1;
          loadedSet.add(family);
          if (loadedSet.size > peakActive) {
            peakActive = loadedSet.size;
          }
          const combined = loadedSet.size + inflight;
          if (combined > peakCombined) {
            peakCombined = combined;
          }
          events.push(`add:${family}`);
        },
        remove: () => {
          if (record.added) {
            record.added = false;
            record.removeCount += 1;
            loadedSet.delete(family);
            events.push(`delete:${family}`);
          }
        },
      };
    },
  };

  return {
    backend,
    faces,
    events,
    loadedSet,
    getInflight: () => inflight,
    getPeakActive: () => peakActive,
    getPeakCombined: () => peakCombined,
  };
}

describe('FontFacePool', () => {
  it('60 件以上のフォントを読み込んでも同時登録数を厳格に 40 件以下に抑え、非表示 LRU を先に追い出す', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });

    for (let id = 1; id <= MAX_ACTIVE_FONT_FACES; id += 1) {
      pool.setVisible(id, id > 10);
      pool.request(id, `hash-${id}`, 1);
      fake.faces.get(compareFontFamily(1, id))!.loadDeferred.resolve();
    }
    await Promise.resolve();
    await Promise.resolve();
    expect(pool.getActiveCount()).toBe(40);
    expect(fake.loadedSet.size).toBe(40);

    // 1..10 のうち 1 を参照して LRU 末尾に回す → 最初に追い出されるのは 2 になる
    pool.request(1, 'hash-1', 1);

    for (let id = 41; id <= 65; id += 1) {
      pool.setVisible(id, true);
      pool.request(id, `hash-${id}`, 1);
      fake.faces.get(compareFontFamily(1, id))!.loadDeferred.resolve();
      await Promise.resolve();
      await Promise.resolve();
      expect(pool.getActiveCount()).toBeLessThanOrEqual(MAX_ACTIVE_FONT_FACES);
      expect(fake.loadedSet.size).toBeLessThanOrEqual(MAX_ACTIVE_FONT_FACES);
    }

    expect(fake.getPeakActive()).toBe(MAX_ACTIVE_FONT_FACES);
    expect(fake.getPeakCombined()).toBe(MAX_ACTIVE_FONT_FACES);
    expect(fake.faces.get(compareFontFamily(1, 2))!.removeCount).toBe(1);
    expect(fake.loadedSet.has(compareFontFamily(1, 2))).toBe(false);
    const delete2Idx = fake.events.indexOf(`delete:${compareFontFamily(1, 2)}`);
    const add41Idx = fake.events.indexOf(`add:${compareFontFamily(1, 41)}`);
    expect(delete2Idx).toBeGreaterThanOrEqual(0);
    expect(add41Idx).toBeGreaterThan(delete2Idx);
  });

  it('65 件を未完了のまま同時要求しても (登録済み + 未完了 load()) を厳格に 40 件以内に制限し、順次起動する', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });
    pool.setSession(2);

    for (let id = 1; id <= 65; id += 1) {
      pool.setVisible(id, true);
      pool.request(id, `hash-${id}`, 2);
    }
    expect(fake.getInflight()).toBe(MAX_ACTIVE_FONT_FACES);
    expect(pool.getInflightCount()).toBe(MAX_ACTIVE_FONT_FACES);
    expect(fake.faces.size).toBe(MAX_ACTIVE_FONT_FACES);
    expect(fake.getPeakCombined()).toBe(MAX_ACTIVE_FONT_FACES);

    // 1..40 を解決すると全件可視のまま登録され、表示中同士のスラッシングは起きない
    for (let id = 1; id <= 40; id += 1) {
      fake.faces.get(compareFontFamily(2, id))!.loadDeferred.resolve();
    }
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();

    expect(fake.getPeakCombined()).toBeLessThanOrEqual(MAX_ACTIVE_FONT_FACES);
    expect(fake.getPeakActive()).toBeLessThanOrEqual(MAX_ACTIVE_FONT_FACES);
    expect(pool.getActiveCount()).toBe(MAX_ACTIVE_FONT_FACES);
    expect(pool.getInflightCount()).toBe(0);
    expect(fake.faces.size).toBe(MAX_ACTIVE_FONT_FACES);
    // id=1 が非表示になった瞬間に待機キューから次が 1 件起動される
    pool.setVisible(1, false);
    expect(fake.faces.size).toBe(MAX_ACTIVE_FONT_FACES + 1);
    expect(fake.getPeakCombined()).toBeLessThanOrEqual(MAX_ACTIVE_FONT_FACES);
  });

  it('全枠が未完了でも 1 件失敗した瞬間に待機キューから次を起動し、weight descriptor を渡す', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });

    for (let id = 1; id <= 41; id += 1) {
      pool.setVisible(id, true);
      pool.request(id, `hash-${id}`, 3);
    }
    expect(fake.getInflight()).toBe(40);
    expect(fake.faces.has(compareFontFamily(3, 41))).toBe(false);
    expect(fake.faces.get(compareFontFamily(3, 1))?.descriptors).toEqual({ weight: '100 900' });

    fake.faces.get(compareFontFamily(3, 1))!.loadDeferred.reject(new Error('boom'));
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();

    expect(pool.getState(1).status).toBe('error');
    expect(fake.faces.has(compareFontFamily(3, 41))).toBe(true);
    expect(fake.getPeakCombined()).toBeLessThanOrEqual(MAX_ACTIVE_FONT_FACES);

    // 再試行すると failed から外れて再要求される
    pool.retry(1, 'hash-1', 3);
    fake.faces.get(compareFontFamily(3, 41))!.loadDeferred.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(fake.getPeakActive()).toBeLessThanOrEqual(MAX_ACTIVE_FONT_FACES);
  });

  it('追い出し後・disposeAll 後・セッション変更後に解決／失敗した load() はリークしない', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });

    pool.request(1, 'h1', 1);
    pool.request(2, 'h2', 1);
    pool.remove(1);
    pool.remove(2);

    fake.faces.get(compareFontFamily(1, 1))!.loadDeferred.resolve();
    fake.faces.get(compareFontFamily(1, 2))!.loadDeferred.reject(new Error('network fail'));
    await Promise.resolve();
    await Promise.resolve();

    expect(fake.faces.get(compareFontFamily(1, 1))!.addCount).toBe(0);
    expect(fake.loadedSet.size).toBe(0);
    expect(pool.getActiveCount()).toBe(0);

    pool.request(3, 'h3', 1);
    pool.request(4, 'h4', 1);
    fake.faces.get(compareFontFamily(1, 3))!.loadDeferred.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(fake.loadedSet.size).toBe(1);

    pool.disposeAll();
    expect(fake.loadedSet.size).toBe(0);
    expect(pool.getActiveCount()).toBe(0);
    expect(fake.faces.get(compareFontFamily(1, 3))!.removeCount).toBe(1);

    fake.faces.get(compareFontFamily(1, 4))!.loadDeferred.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(fake.faces.get(compareFontFamily(1, 4))!.addCount).toBe(0);
    expect(fake.loadedSet.size).toBe(0);

    pool.request(5, 'h5', 1);
    fake.faces.get(compareFontFamily(1, 5))!.loadDeferred.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(fake.loadedSet.size).toBe(1);

    pool.setSession(2);
    expect(fake.loadedSet.size).toBe(0);
    expect(fake.faces.get(compareFontFamily(1, 5))!.removeCount).toBe(1);
  });

  it('kura:// URL のみ許可し、blob: / data: を拒否し、書体名衝突を防ぐ', async () => {
    const fake = createFakeBackend();
    const seenUrls: string[] = [];
    const trackingBackend: FontFaceBackend = {
      create(family, url, descriptors) {
        seenUrls.push(url);
        return fake.backend.create(family, url, descriptors);
      },
    };
    const pool = new FontFacePool({ backend: trackingBackend });
    pool.request(10, 'abcdef123456', 3);
    pool.request(20, 'abcdef123456', 3);
    expect(seenUrls).toEqual([
      'kura://localhost/file/abcdef123456',
      'kura://localhost/file/abcdef123456',
    ]);
    expect(compareFontFamily(3, 10)).not.toBe(compareFontFamily(3, 20));
    expect(compareFontFamily(3, 10)).not.toBe(compareFontFamily(4, 10));

    const blobPool = new FontFacePool({
      backend: trackingBackend,
      urlForHash: (hash) => (hash === 'b' ? 'blob:null/123' : 'data:font/ttf;base64,AAAA'),
    });
    blobPool.request(1, 'b', 1);
    blobPool.request(2, 'd', 1);
    expect(blobPool.getState(1).status).toBe('error');
    expect(blobPool.getState(2).status).toBe('error');
    expect(seenUrls).toHaveLength(2);
  });

  it('1 件の読み込み失敗は他カードへ影響せず、retry() で回復できる', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });

    pool.request(1, 'bad', 1);
    fake.faces.get(compareFontFamily(1, 1))!.loadDeferred.reject(new Error('decode error'));
    await Promise.resolve();
    await Promise.resolve();

    expect(pool.getState(1).status).toBe('error');
    expect(pool.getTrackedCount()).toBe(0);
    expect(pool.getActiveCount()).toBe(0);

    // 再試行で成功させる
    pool.retry(1, 'bad', 1);
    fake.faces.get(compareFontFamily(1, 1))!.loadDeferred.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(pool.getState(1).status).toBe('ready');
    expect(pool.getActiveCount()).toBe(1);
  });

  it('40 件満杯＋pending がある状態で remove() または create() 失敗が起きると待機中の 41 件目を即起動する', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });
    pool.setSession(7);

    for (let id = 1; id <= 41; id += 1) {
      pool.setVisible(id, true);
      pool.request(id, `hash-${id}`, 7);
    }
    expect(fake.getInflight()).toBe(40);
    expect(fake.faces.has(compareFontFamily(7, 41))).toBe(false);

    // 1..40 が全件 ready（表示中）になっても 41 は待機中。remove(1) で空きを作ると 41 が即起動する
    for (let id = 1; id <= 40; id += 1) {
      fake.faces.get(compareFontFamily(7, id))!.loadDeferred.resolve();
    }
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(pool.getActiveCount()).toBe(40);
    expect(fake.faces.has(compareFontFamily(7, 41))).toBe(false);

    pool.remove(1);
    expect(fake.faces.has(compareFontFamily(7, 41))).toBe(true);
    expect(fake.getPeakCombined()).toBeLessThanOrEqual(MAX_ACTIVE_FONT_FACES);

    // backend.create() が同期 throw しても pending の次エントリが即起動される
    const throwOnceFake = createFakeBackend();
    let threw = false;
    const poolThrow = new FontFacePool({
      backend: {
        create(family, url, descriptors) {
          // drainPending は可視中の最新（42）から起動する
          if (!threw && family === compareFontFamily(8, 42)) {
            threw = true;
            throw new Error('create failed');
          }
          return throwOnceFake.backend.create(family, url, descriptors);
        },
      },
    });
    poolThrow.setSession(8);
    for (let id = 1; id <= 42; id += 1) {
      poolThrow.setVisible(id, true);
      poolThrow.request(id, `h-${id}`, 8);
    }
    for (let id = 1; id <= 40; id += 1) {
      throwOnceFake.faces.get(compareFontFamily(8, id))!.loadDeferred.resolve();
    }
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();

    poolThrow.remove(1);
    expect(threw).toBe(true);
    expect(poolThrow.getState(42).status).toBe('error');
    // 42 の create 失敗後、drainPending により 41 は待機せずに起動される
    expect(throwOnceFake.faces.has(compareFontFamily(8, 41))).toBe(true);
  });
});
