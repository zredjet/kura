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
  loadDeferred: Deferred;
  added: boolean;
  addCount: number;
  removeCount: number;
  events: string[];
}

function createFakeBackend() {
  const faces = new Map<string, FakeFace>();
  const events: string[] = [];
  const loadedSet = new Set<string>();
  let peakActive = 0;

  const backend: FontFaceBackend = {
    create(family, url) {
      const loadDeferred = deferred();
      const record: FakeFace = {
        family,
        url,
        loadDeferred,
        added: false,
        addCount: 0,
        removeCount: 0,
        events,
      };
      faces.set(family, record);
      return {
        load: () => loadDeferred.promise,
        add: () => {
          record.added = true;
          record.addCount += 1;
          loadedSet.add(family);
          if (loadedSet.size > peakActive) {
            peakActive = loadedSet.size;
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
    getPeakActive: () => peakActive,
  };
}

describe('FontFacePool', () => {
  it('60 件以上のフォントを読み込んでも同時登録数を厳格に 40 件以下に抑え、非表示 LRU を先に追い出す', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });

    // 先に 40 件を読み込んで完了させる（1..10 は非表示、11..40 は表示中）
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

    // 41..65 を追加要求・解決（すべて非表示・表示混在）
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
    // 非表示のまま最古だった id=2 は追い出され、delete が呼ばれている
    expect(fake.faces.get(compareFontFamily(1, 2))!.removeCount).toBe(1);
    expect(fake.loadedSet.has(compareFontFamily(1, 2))).toBe(false);
    // 直前に add されたものより先に delete が記録されている
    const delete2Idx = fake.events.indexOf(`delete:${compareFontFamily(1, 2)}`);
    const add41Idx = fake.events.indexOf(`add:${compareFontFamily(1, 41)}`);
    expect(delete2Idx).toBeGreaterThanOrEqual(0);
    expect(add41Idx).toBeGreaterThan(delete2Idx);
  });

  it('すべて表示中でも 40 件を超えて登録しない', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });

    for (let id = 1; id <= 55; id += 1) {
      pool.setVisible(id, true);
      pool.request(id, `hash-${id}`, 2);
      fake.faces.get(compareFontFamily(2, id))!.loadDeferred.resolve();
    }
    await Promise.resolve();
    await Promise.resolve();

    expect(pool.getActiveCount()).toBe(MAX_ACTIVE_FONT_FACES);
    expect(fake.loadedSet.size).toBe(MAX_ACTIVE_FONT_FACES);
    expect(fake.getPeakActive()).toBe(MAX_ACTIVE_FONT_FACES);
  });

  it('追い出し後・disposeAll 後・セッション変更後に解決／失敗した load() はリークしない', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });

    // 追い出し後の遅延解決・遅延失敗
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

    // disposeAll 後の遅延解決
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

    // セッション連番変更時も既存フェイスが全削除される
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
      create(family, url) {
        seenUrls.push(url);
        return fake.backend.create(family, url);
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

    // blob: / data: は拒否され error 状態になる（add されない）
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

  it('1 件の読み込み失敗は他カードへ影響せず、40 件枠を消費しない', async () => {
    const fake = createFakeBackend();
    const pool = new FontFacePool({ backend: fake.backend });

    pool.request(1, 'bad', 1);
    fake.faces.get(compareFontFamily(1, 1))!.loadDeferred.reject(new Error('decode error'));
    await Promise.resolve();
    await Promise.resolve();

    expect(pool.getState(1).status).toBe('error');
    expect(pool.getTrackedCount()).toBe(0);
    expect(pool.getActiveCount()).toBe(0);

    for (let id = 2; id <= 41; id += 1) {
      pool.request(id, `ok-${id}`, 1);
      fake.faces.get(compareFontFamily(1, id))!.loadDeferred.resolve();
    }
    await Promise.resolve();
    await Promise.resolve();
    expect(pool.getActiveCount()).toBe(40);
    expect(pool.getState(2).status).toBe('ready');
    expect(pool.getState(1).status).toBe('error');
  });
});
