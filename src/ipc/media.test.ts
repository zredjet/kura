import { describe, expect, it } from 'vitest';

import {
  animUrl,
  editAuditionPcmUrl,
  editInputPcmUrl,
  editLayerTileUrl,
  editMaskTileUrl,
  editPcmUrl,
  editDynUrl,
  editPeaksUrl,
  editSelectionTileUrl,
  editSpecUrl,
  editTileUrl,
  fileUrl,
  hasThumb,
  modelMeshUrl,
  modelOrbitUrl,
  pcmUrl,
  peaksUrl,
  playUrl,
  thumbUrl,
  waveUrl,
} from './media';

describe('URL', () => {
  it('サムネイルは rev が 0 より大きいときだけ ?r= を付ける', () => {
    expect(thumbUrl('ab', 's', 0)).toBe('kura://localhost/thumb/ab/s');
    expect(thumbUrl('ab', 'l', 3)).toBe('kura://localhost/thumb/ab/l?r=3');
    expect(thumbUrl('ab', 's', -1)).toBe('kura://localhost/thumb/ab/s');
    expect(thumbUrl('ab', 's', Number.NaN)).toBe('kura://localhost/thumb/ab/s');
    expect(thumbUrl('ab', 's', 1.5)).toBe('kura://localhost/thumb/ab/s');
  });

  it('波形・試聴の PCM・アニメのストリップ', () => {
    expect(peaksUrl('ab')).toBe('kura://localhost/peaks/ab');
    expect(pcmUrl('ab', 0, 44100)).toBe('kura://localhost/pcm/ab/0-44100');
    expect(animUrl('ab', 0)).toBe('kura://localhost/anim/ab/1');
    expect(animUrl('ab', 7)).toBe('kura://localhost/anim/ab/1?r=7');
    expect(fileUrl('ab')).toBe('kura://localhost/file/ab');
    expect(playUrl('ab')).toBe('kura://localhost/play/ab');
  });

  it('グリッドの実波形は形のバージョン 1（immutable。?r= を付けない）', () => {
    const hash = 'ab'.repeat(32);
    expect(waveUrl(hash)).toBe(`kura://localhost/wave/${hash}/1`);
  });

  it('3D モデルのメッシュパックとソフトウェア回転 URL（M29-3）', () => {
    const hash = '01'.repeat(32);
    expect(modelMeshUrl(hash)).toBe(`kura://localhost/model/${hash}/mesh`);
    expect(modelOrbitUrl(hash, -45.4, 12.6, 384)).toBe(
      `kura://localhost/model/${hash}/orbit?yaw=-45&pitch=13&w=384`,
    );
    expect(modelOrbitUrl(hash, 999, -999, 50)).toBe(
      `kura://localhost/model/${hash}/orbit?yaw=180&pitch=-85&w=128`,
    );
    expect(modelOrbitUrl(hash, -999, 999, 9999)).toBe(
      `kura://localhost/model/${hash}/orbit?yaw=-180&pitch=85&w=768`,
    );
    expect(() => modelMeshUrl('bad')).toThrow(RangeError);
    expect(() => modelOrbitUrl('BAD', 0, 0)).toThrow(RangeError);
  });

  it.each([
    [10, 10],
    [10, 5],
    [-1, 5],
    [0.5, 5],
    [0, Number.POSITIVE_INFINITY],
  ])('PCM の区間 %s-%s は拒否する', (start, end) => {
    expect(() => pcmUrl('ab', start, end)).toThrow(RangeError);
  });

  it('エディタのタイル（M12）：拡張子なしは RGBA8、.png は PNG', () => {
    expect(editTileUrl('0a1b', 12, 0, 0, 1, 2, 'rgba')).toBe(
      'kura://localhost/edit/0a1b/12/0/0/1/2',
    );
    expect(editTileUrl('0a1b', 12, 3, 4, 0, 0, 'png')).toBe(
      'kura://localhost/edit/0a1b/12/3/4/0/0.png',
    );
  });

  it.each([
    ['ABC', 1, 0, 0, 0, 0],
    ['a/b', 1, 0, 0, 0, 0],
    ['ab', -1, 0, 0, 0, 0],
    ['ab', 1, 4, 0, 0, 0],
    ['ab', 1, 0.5, 0, 0, 0],
    ['ab', 1, 0, 0, 1.5, 0],
    ['ab', 1, 0, 0, 0, Number.NaN],
  ])(
    'エディタのタイルの指定 %s/%s/%s/%s/%s/%s は拒否する',
    (session, rev, level, frame, tx, ty) => {
      expect(() => editTileUrl(session, rev, level, frame, tx, ty, 'rgba')).toThrow(RangeError);
    },
  );

  it('音声エディタの PCM（出力・元）と波形のレベルのタイル（M13）', () => {
    expect(editPcmUrl('0a1b', 7, 0, 65536)).toBe('kura://localhost/edit/0a1b/7/pcm/0-65536');
    expect(editInputPcmUrl('0a1b', 65536, 131072)).toBe(
      'kura://localhost/edit/0a1b/input/pcm/65536-131072',
    );
    expect(editPeaksUrl('0a1b', 3, 1024, 2)).toBe('kura://localhost/edit/0a1b/3/peaks/1024/2');
    // 試聴の PCM（M17 段 6）
    expect(editAuditionPcmUrl('0a1b', '0123456789abcdef', 0, 9)).toBe(
      'kura://localhost/edit/0a1b/audition/0123456789abcdef/pcm/0-9',
    );
    for (const [id, a, b] of [
      ['0123456789ABCDEF', 0, 9],
      ['0123456789abcde', 0, 9],
      ['0123456789abcdef', 9, 9],
      ['0123456789abcdef', 0.5, 9],
    ] as const) {
      expect(() => editAuditionPcmUrl('0a1b', id, a, b)).toThrow(RangeError);
    }
  });

  it.each([
    ['AB', 1, 0, 1],
    ['ab', -1, 0, 1],
    ['ab', 1, 5, 5],
    ['ab', 1, 5, 4],
    ['ab', 1.5, 0, 1],
    ['ab', 1, -1, 1],
    ['ab', 1, 0, Number.NaN],
  ])('エディタの PCM の指定 %s/%s/%s-%s は拒否する', (session, rev, start, end) => {
    expect(() => editPcmUrl(session, rev, start, end)).toThrow(RangeError);
  });

  it.each([
    ['ab/', 0, 1],
    ['ab', 3, 3],
    ['ab', 0.5, 2],
  ])('エディタの元の PCM の指定 %s/%s-%s は拒否する', (session, start, end) => {
    expect(() => editInputPcmUrl(session, start, end)).toThrow(RangeError);
  });

  it.each([
    ['ab', 1, 0, 0],
    ['ab', 1, 256.5, 0],
    ['ab', -1, 256, 0],
    ['ab', 1, 256, -1],
    ['x', 1, 256, 0],
  ])('波形のレベルのタイルの指定 %s/%s/%s/%s は拒否する', (session, rev, bin, tile) => {
    expect(() => editPeaksUrl(session, rev, bin, tile)).toThrow(RangeError);
  });

  it('音声エディタのスペクトルのタイル（M17 段 4・8）', () => {
    const key = '0123456789abcdef0123456789abcdef';
    expect(editSpecUrl('0a1b', key, { type: 'sum' }, 0, 3)).toBe(
      `kura://localhost/edit/0a1b/spec/${key}/sum/0/3`,
    );
    expect(editSpecUrl('0a1b', key, { type: 'index', index: 1 }, 0, 0)).toBe(
      `kura://localhost/edit/0a1b/spec/${key}/1/0/0`,
    );
    expect(editSpecUrl('0a1b', key, { type: 'mid' }, 3, 9)).toBe(
      `kura://localhost/edit/0a1b/spec/${key}/m/3/9`,
    );
    expect(editSpecUrl('0a1b', key, { type: 'side' }, 15, 9)).toBe(
      `kura://localhost/edit/0a1b/spec/${key}/s/15/9`,
    );
  });

  it.each([
    ['AB', '0123456789abcdef0123456789abcdef', 0, 0, 0],
    ['ab', '0123456789ABCDEF0123456789ABCDEF', 0, 0, 0],
    ['ab', '0123456789abcdef', 0, 0, 0],
    ['ab', '0123456789abcdef0123456789abcdef', -1, 0, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 0.5, 0, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 0xfffd, 0, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 0, -1, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 0, 16, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 0, 0.5, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 0, 0, -1],
    ['ab', '0123456789abcdef0123456789abcdef', 0, 0, 1.5],
  ])('スペクトルのタイルの指定 %s/%s/%s/%s/%s は拒否する', (session, key, index, level, tile) => {
    expect(() => editSpecUrl(session, key, { type: 'index', index }, level, tile)).toThrow(
      RangeError,
    );
  });

  it('音声エディタの圧縮量のタイル（M18 段 5）', () => {
    const key = '0123456789abcdef0123456789abcdef';
    expect(editDynUrl('0a1b', key, 65_536, 0)).toBe(
      `kura://localhost/edit/0a1b/dyn/${key}/65536/0`,
    );
    expect(editDynUrl('0a1b', key, 256, 12)).toBe(`kura://localhost/edit/0a1b/dyn/${key}/256/12`);
  });

  it.each([
    ['AB', '0123456789abcdef0123456789abcdef', 256, 0],
    ['ab', '0123456789ABCDEF0123456789ABCDEF', 256, 0],
    ['ab', '0123456789abcdef', 256, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 300, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 0, 0],
    ['ab', '0123456789abcdef0123456789abcdef', 256, -1],
    ['ab', '0123456789abcdef0123456789abcdef', 256, 1.5],
  ])('圧縮量のタイルの指定 %s/%s/%s/%s は拒否する', (session, key, bin, tile) => {
    expect(() => editDynUrl(session, key, bin, tile)).toThrow(RangeError);
  });

  it('選択範囲と確定マスクのタイル（M21 段 4）', () => {
    expect(editSelectionTileUrl('0a1b', 7, 2, 1, 3)).toBe(
      'kura://localhost/edit/0a1b/selection/7/2/1/3',
    );
    expect(editMaskTileUrl('0a1b', '0123456789abcdef', 0, 2, 4)).toBe(
      'kura://localhost/edit/0a1b/mask/0123456789abcdef/0/2/4',
    );
    expect(() => editSelectionTileUrl('AB', 1, 0, 0, 0)).toThrow(RangeError);
    expect(() => editSelectionTileUrl('0a1b', 0, 0, 0, 0)).toThrow(RangeError);
    expect(() => editSelectionTileUrl('0a1b', -1, 0, 0, 0)).toThrow(RangeError);
    expect(() => editSelectionTileUrl('0a1b', 1, 4, 0, 0)).toThrow(RangeError);
    expect(() => editMaskTileUrl('0a1b', '0123', 0, 0, 0)).toThrow(RangeError);
    expect(() => editMaskTileUrl('0a1b', '0123456789abcdef', 4, 0, 0)).toThrow(RangeError);
  });

  it('レイヤーサムネイルのタイル（M22 段 2）', () => {
    expect(editLayerTileUrl('0a1b', '0123456789abcdef', 2, 1, 3)).toBe(
      'kura://localhost/edit/0a1b/layer/0123456789abcdef/2/1/3',
    );
    expect(() => editLayerTileUrl('AB', '0123456789abcdef', 0, 0, 0)).toThrow(RangeError);
    expect(() => editLayerTileUrl('0a1b', '0123', 0, 0, 0)).toThrow(RangeError);
    expect(() => editLayerTileUrl('0a1b', '0123456789ABCDEF', 0, 0, 0)).toThrow(RangeError);
    expect(() => editLayerTileUrl('0a1b', '0123456789abcdef', 4, 0, 0)).toThrow(RangeError);
    expect(() => editLayerTileUrl('0a1b', '0123456789abcdef', 0, -1, 0)).toThrow(RangeError);
  });

  it('サムネイルがあるのは ready と stale（作り直すまで今の画像を出す）', () => {
    expect(hasThumb('ready')).toBe(true);
    expect(hasThumb('stale')).toBe(true);
    expect(hasThumb('pending')).toBe(false);
    expect(hasThumb('failed')).toBe(false);
    expect(hasThumb(undefined)).toBe(false);
  });
});

/** src の .ts・.tsx（テストと自動生成を除く）。 */
const sources = Object.entries(
  import.meta.glob<string>(['/src/**/*.ts', '/src/**/*.tsx'], {
    query: '?raw',
    import: 'default',
    eager: true,
  }),
).filter(([path]) => !/\.test\.tsx?$/.test(path) && !path.startsWith('/src/ipc/generated/'));

/** コメントを除いた内容（`/* … *\/` と、行頭の `//`。文字列の中の `//` は残す）。 */
function code(text: string): string {
  return text.replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '');
}

describe('メディアの URL と表示の入口', () => {
  it('ソースを読み込めている', () => {
    expect(sources.length).toBeGreaterThan(50);
  });

  // 自己点検（VITE_KURA_SELFTEST）は、ハンドラーが拒否するはずの壊れた URL も意図的に組み立てるので外す
  const urlSources = sources.filter(
    ([path]) => path !== '/src/ipc/media.ts' && path !== '/src/dev/selftest.ts',
  );
  it.each(urlSources)('%s は kura:// を組み立てない（media.ts の関数を使う）', (_path, text) => {
    expect(code(text).match(/kura:\/\//g) ?? []).toEqual([]);
  });

  // サムネイルの画像は MediaImage だけが出す（市松模様・最近傍・フォントの mask と ?r= の漏れを防ぐ）
  const thumbSources = sources.filter(
    ([path]) =>
      path !== '/src/ipc/media.ts' && path !== '/src/components/MediaImage/MediaImage.tsx',
  );
  it.each(thumbSources)('%s は thumbUrl を呼ばない（MediaImage を使う）', (_path, text) => {
    expect(code(text).match(/\bthumbUrl\s*\(/g) ?? []).toEqual([]);
  });

  // stale（作り直し中）も今の画像を出す。'ready' だけで判定しない（判定の定義の media.ts を除く）
  const stateSources = sources.filter(([path]) => path !== '/src/ipc/media.ts');
  it.each(stateSources)(
    '%s は thumbState を ready だけで判定しない（hasThumb を使う）',
    (_path, text) => {
      expect(code(text).match(/thumbState\s*[!=]==?\s*'ready'/g) ?? []).toEqual([]);
    },
  );
});
