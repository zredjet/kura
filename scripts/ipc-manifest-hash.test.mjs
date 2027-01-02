import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import { computeIpcManifestHash } from './ipc-manifest-hash.mjs';

const temps = [];
function makeTempDir() {
  const d = mkdtempSync(join(tmpdir(), 'kura-ipc-hash-'));
  temps.push(d);
  return d;
}

afterEach(() => {
  while (temps.length > 0) {
    rmSync(temps.pop(), { recursive: true, force: true });
  }
});

describe('ipc-manifest-hash (SPEC-IPC-004)', () => {
  it('ファイル内容・ファイル名の変更を確実に検知し、同一内容なら決定論的ハッシュを返す', () => {
    const dir = makeTempDir();
    writeFileSync(join(dir, 'a.ts'), 'export const a = 1;\n');
    writeFileSync(join(dir, 'b.ts'), 'export const b = 2;\n');

    const h1 = computeIpcManifestHash(dir);
    const h2 = computeIpcManifestHash(dir);
    expect(h1).toBe(h2);
    expect(h1).toMatch(/^[0-9a-f]{64}$/);

    writeFileSync(join(dir, 'b.ts'), 'export const b = 3;\n');
    expect(computeIpcManifestHash(dir)).not.toBe(h1);
  });

  it('空ディレクトリ・存在しないパス・想定外の非 .ts ファイル・シンボリックリンク・サブディレクトリをフェイルクローズで拒否する', () => {
    const empty = makeTempDir();
    expect(() => computeIpcManifestHash(empty)).toThrow('0 件');
    expect(() => computeIpcManifestHash(join(empty, 'missing'))).toThrow('アクセスできません');

    const stray = makeTempDir();
    writeFileSync(join(stray, 'a.ts'), 'export const a = 1;\n');
    writeFileSync(join(stray, 'stray.tsx'), 'export const s = 1;\n');
    expect(() => computeIpcManifestHash(stray)).toThrow('想定外のファイル');

    const sub = makeTempDir();
    writeFileSync(join(sub, 'a.ts'), 'export const a = 1;\n');
    mkdirSync(join(sub, 'nested'));
    expect(() => computeIpcManifestHash(sub)).toThrow('非ファイル');

    const sym = makeTempDir();
    writeFileSync(join(sym, 'a.ts'), 'export const a = 1;\n');
    symlinkSync(join(sym, 'a.ts'), join(sym, 'link.ts'));
    expect(() => computeIpcManifestHash(sym)).toThrow('シンボリックリンク');
  });
});
