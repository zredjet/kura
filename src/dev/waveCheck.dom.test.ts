import { describe, expect, it, vi } from 'vitest';

import { type AudioRuntime, setAudioRuntimeForTest } from '../features/asset/audioRuntime';
import type { EditorPlayer, PlacedRecord } from '../features/editor/audio/playback';
import { ContextPool } from '../lib/assetAudio';
import { fakeFactory } from '../test/fakeAudio';
import { runEditorSeamCheck } from './seamCheck';
import { useEditorStore } from '../features/editor/editorStore';
import {
  benchSteps,
  checkNamesOf,
  contextCheck,
  createAudioCheck,
  dragOffsets,
  isCheckKey,
  PreviewTrips,
  RoundTrips,
  selectedDynamics,
  stepKind,
} from './waveCheck';

vi.mock('./seamCheck', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./seamCheck')>()),
  runEditorSeamCheck: vi.fn(async () => null),
  runCrossfadeCheck: vi.fn(async () => null),
}));
vi.mock('../ipc/generated/bench', async (importOriginal) => {
  const real = await importOriginal<typeof import('../ipc/generated/bench')>();
  return {
    ...real,
    commands: { ...real.commands, benchReport: vi.fn(async () => ({ status: 'ok', data: null })) },
  };
});

describe('コンテキストの自己点検', () => {
  it('ok はエディタのコンテキストがプールに残っているかで決める（close の直後に state を読まない）', () => {
    for (const held of [true, false]) {
      const factory = fakeFactory();
      const pool = new ContextPool(factory.create, 3);
      setAudioRuntimeForTest({ pool } as unknown as AudioRuntime);
      const ctx = pool.get(48_000);
      const release = held ? pool.hold(48_000) : () => undefined;
      const player = { context: ctx, playing: true } as unknown as EditorPlayer;
      const report = contextCheck(player) as { ok: boolean; held: boolean };
      expect(report.held).toBe(held);
      // フラグがなければ、ほかのレートのコンテキストを 3 つ作ると追い出される
      expect(report.ok).toBe(held);
      release();
      setAudioRuntimeForTest(null);
    }
  });
});

describe('面の点検のキー（M17 段 9）', () => {
  it('⌃⌥⇧M だけで、今の面の点検を選ぶ', () => {
    const key = { code: 'KeyM', ctrlKey: true, altKey: true, shiftKey: true, metaKey: false };
    expect(isCheckKey(key)).toBe(true);
    expect(isCheckKey({ ...key, metaKey: true })).toBe(false);
    expect(isCheckKey({ ...key, shiftKey: false })).toBe(false);
    expect(isCheckKey({ ...key, code: 'KeyN' })).toBe(false);
    expect(checkNamesOf('wave', false)).toEqual(['edit-wave']);
    expect(checkNamesOf('spectrum', false)).toEqual(['edit-spectrum']);
    expect(checkNamesOf('spectrogram', false)).toEqual(['edit-spectrogram']);
  });

  it('コンプレッサー・リミッターを選んでいれば、面の点検に続けてダイナミクス（M18 段 6）', () => {
    expect(checkNamesOf('wave', true)).toEqual(['edit-wave', 'edit-dynamics']);
    expect(checkNamesOf('spectrum', true)).toEqual(['edit-spectrum', 'edit-dynamics']);
    const doc = (op: string) =>
      ({
        order: [3],
        nodes: { 3: { id: 3, op, v: 1, enabled: true, params: {} } },
        outputs: [],
      }) as never;
    useEditorStore.setState({ doc: doc('audio.compress'), selected: 3 });
    expect(selectedDynamics()).toEqual({ node: 3, op: 'audio.compress' });
    useEditorStore.setState({ doc: doc('audio.limit') });
    expect(selectedDynamics()).toEqual({ node: 3, op: 'audio.limit' });
    useEditorStore.setState({ doc: doc('audio.eq') });
    expect(selectedDynamics()).toBeNull();
    useEditorStore.setState({ doc: doc('audio.compress'), selected: null });
    expect(selectedDynamics()).toBeNull();
  });

  it('捨てたエディタの点検は外し、後から開いたエディタの点検は外さない', () => {
    const check = createAudioCheck();
    const parts = (controller: object) =>
      ({
        player: {},
        controller,
        spectrum: {},
        spectrogram: {},
        session: () => null,
      }) as unknown as Parameters<typeof check.attach>[0];
    const older = {};
    const newer = {};
    const w = window as unknown as Record<string, unknown>;
    check.attach(parts(older));
    check.attach(parts(newer));
    // 前のエディタを後から捨てても、今のエディタの点検は残る
    check.detach?.(older as never);
    expect(w.__kuraWaveCheck).toBeTypeOf('function');
    check.detach?.(newer as never);
    expect(w.__kuraWaveCheck).toBeUndefined();
    expect(w.__kuraSpectrumCheck).toBeUndefined();
    expect(w.__kuraDynamicsCheck).toBeUndefined();
    const key = new KeyboardEvent('keydown', {
      code: 'KeyM',
      ctrlKey: true,
      altKey: true,
      shiftKey: true,
      cancelable: true,
    });
    window.dispatchEvent(key);
    expect(key.defaultPrevented).toBe(false);
  });
});

describe('往復の時間', () => {
  it('編集操作を送ってから表示が届くまでを 20 回ためて、編集操作の種類ごとにまとめる', () => {
    const trips = new RoundTrips();
    expect(trips.shown(99, 5)).toBeNull();
    let done = null;
    for (let i = 0; i < 20; i++) {
      trips.sent(i, i % 2 ? 'handle:fadeIn' : 'commit:setParam', i * 100);
      done = trips.shown(i, i * 100 + 10 + (i % 2));
    }
    expect(done?.count).toBe(20);
    expect(done?.all.max).toBe(11);
    expect(Object.keys(done?.kinds ?? {}).sort()).toEqual(['commit:setParam', 'handle:fadeIn']);
    expect(done?.kinds['handle:fadeIn']?.p50).toBe(11);
  });

  it('編集操作の種類の名前', () => {
    expect(
      stepKind([
        { type: 'seal' },
        { type: 'handle', handle: { type: 'loop', range: null }, node: null, mode: 'step' },
      ]),
    ).toBe('handle:loop');
    expect(stepKind([{ type: 'undo' }])).toBe('undo');
    expect(stepKind([])).toBe('view');
  });
});

describe('仮の値の編集操作の往復（M18 段 6）', () => {
  it('送った番号の表示が届くまで。あとの番号の表示が先に届いたら、前の番号は追い越されたものとして数える', () => {
    const trips = new PreviewTrips();
    // 数え始める前（利用者が先に動かしていた仮の値）は数えない
    trips.sent(0, 90);
    expect(trips.sentCount).toBe(0);
    expect(trips.waiting).toBe(0);
    trips.start();
    trips.sent(1, 100);
    trips.sent(2, 110);
    trips.sent(3, 120);
    expect(trips.waiting).toBe(3);
    // 番号 2 の表示：1 は追い越された
    trips.shown(2, 135);
    expect(trips.ms).toEqual([25]);
    expect(trips.superseded).toBe(1);
    expect(trips.waiting).toBe(1);
    // 送っていない番号の表示は数えない
    trips.shown(2, 140);
    expect(trips.ms).toEqual([25]);
    trips.shown(3, 128);
    expect(trips.ms).toEqual([25, 8]);
    expect(trips.sentCount).toBe(3);
    expect(trips.waiting).toBe(0);
  });
});

describe('描画を測る操作', () => {
  it('パン・拡大・パン・縮小を 30 フレームずつ', () => {
    const steps = benchSteps(120);
    expect(steps[0]).toEqual({ kind: 'pan', dx: 40 });
    expect(steps[30]).toEqual({ kind: 'zoom', factor: 1.08 });
    expect(steps[60]).toEqual({ kind: 'pan', dx: -40 });
    expect(steps[90]?.kind).toBe('zoom');
  });

  it('曲線のドラッグは押した位置から左右に 2 往復し、押した位置に戻る（M18 段 6）', () => {
    const d = dragOffsets(120, 24);
    expect(d).toHaveLength(120);
    expect(Math.max(...d)).toBe(24);
    expect(Math.min(...d)).toBe(-24);
    expect(d[0]).not.toBe(0);
    expect(d.at(-1)).toBe(0);
    // ほとんどの回で動く（折り返しの近くだけ同じ画素）
    expect(d.slice(1).filter((x, i) => x === d[i]).length).toBeLessThan(20);
  });
});

describe('置いた区間を窓にまとめる', () => {
  function rec(abs: number, len: number, fadeIn = false): PlacedRecord {
    return {
      source: 'edited',
      rate: 8000,
      abs,
      start: 0,
      end: len,
      cycle: len,
      planes: [new Float32Array(len)],
      fadeIn,
      level: 1,
    };
  }

  it('続けて置いた区間をためて照合し、間が空いた・交差フェードで入れた箇所で区切る', () => {
    const check = createAudioCheck();
    check.placed?.(rec(0, 10));
    check.placed?.(rec(10, 10));
    check.placed?.(rec(50, 10));
    expect(runEditorSeamCheck).toHaveBeenCalledTimes(1);
    expect(vi.mocked(runEditorSeamCheck).mock.calls[0]?.[0].map((r) => r.abs)).toEqual([0, 10]);
    check.placed?.(rec(60, 10));
    check.placed?.(rec(70, 10, true));
    expect(runEditorSeamCheck).toHaveBeenCalledTimes(2);
    expect(vi.mocked(runEditorSeamCheck).mock.calls[1]?.[0].map((r) => r.abs)).toEqual([50, 60]);
  });
});

/** src の .ts・.tsx（テストを除く）。 */
const sources = Object.entries(
  import.meta.glob<string>(['/src/**/*.ts', '/src/**/*.tsx'], {
    query: '?raw',
    import: 'default',
    eager: true,
  }),
).filter(([path]) => !/\.test\.tsx?$/.test(path));

describe('音声エディタの自己点検は通常のビルドに入らない', () => {
  it('読み込むのは audioStore.ts の VITE_KURA_CHECK のブランチの動的な import だけ', () => {
    const users = sources
      .filter(([, text]) => /(?:from|import\()\s*'[^']*dev\/waveCheck'/.test(text))
      .map(([path]) => path);
    expect(users).toEqual(['/src/features/editor/audio/audioStore.ts']);
    const text =
      sources.find(([path]) => path === '/src/features/editor/audio/audioStore.ts')?.[1] ?? '';
    expect(text).toMatch(
      /if \(import\.meta\.env\.VITE_KURA_CHECK === '1'\) \{\s*void import\('\.\.\/\.\.\/\.\.\/dev\/waveCheck'\)/,
    );
    expect(text).not.toMatch(/^import .*dev\/waveCheck/m);
  });
});
