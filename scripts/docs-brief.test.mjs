import { describe, expect, it } from 'vitest';

import {
  findRelatedTests,
  MAX_BRIEF_BYTES,
  parseGitStatusPorcelainZ,
  pathMatches,
  resolveTargetPaths,
  synthesizeBrief,
} from './docs-brief.mjs';

describe('docs-brief (AI 最小コンテキストブリーフ)', () => {
  it('NUL 区切り git status --porcelain=v1 -z から日本語・スペース・リネーム先を引用符なしで抽出する', () => {
    const out =
      ' M Cargo.toml\0?? docs/design/mockups/画面 モック.png\0R  src/a.dom.test.ts\0src/a.test.ts\0';
    expect(parseGitStatusPorcelainZ(out)).toEqual([
      'Cargo.toml',
      'docs/design/mockups/画面 モック.png',
      'src/a.dom.test.ts',
    ]);
  });

  it('pathMatches は完全一致・ディレクトリ接頭辞のみ一致し、無関係な兄弟ファイルを巻き込まない', () => {
    expect(pathMatches('src/ipc/bench.ts', 'src/ipc/bench.ts')).toBe(true);
    expect(pathMatches('src/ipc/newFacade.ts', 'src/ipc/')).toBe(true);
    expect(pathMatches('scripts/third-party-licenses.mjs', 'scripts/check-ratchet.mjs')).toBe(
      false,
    );
    expect(pathMatches('docs/editing.md', 'docs/decisions.md')).toBe(false);
  });

  it('対象ファイルに紐づく active 仕様・spec.adrs 経由の有効 ADR・関連テスト・ラチェット上限のみを出力し、300 ファイル差分でも 4.5 KB 以内に収める', () => {
    const specId = `SPEC-${'DEMO'}-001`;
    const brief = synthesizeBrief({
      targetPaths: ['src/ipc/bench.ts'],
      currentSpecs: [
        {
          id: 'ipc-boundaries',
          title: 'IPC 境界',
          status: 'active',
          updated: '2027-01-02',
          specIds: [specId],
          adrs: ['ADR-298', 'ADR-299'],
          relatedPaths: ['src/ipc/'],
          file: 'docs/current/ipc-boundaries.md',
          body: `## ${specId}: テスト見出し\n`,
        },
        {
          id: 'old-spec',
          title: '廃止仕様',
          status: 'deprecated',
          updated: '2027-01-01',
          specIds: [],
          adrs: [],
          relatedPaths: ['src/ipc/'],
          file: 'docs/current/old.md',
          body: '',
        },
      ],
      structuredAdrs: [
        {
          id: 'ADR-299',
          title: 'IPC ファサード統一',
          status: 'active',
          date: '2027-01-02',
          specs: [specId],
          relatedPaths: ['src/ipc/bench.ts'],
          file: 'docs/decisions/0299-ipc.md',
        },
        {
          id: 'ADR-298',
          title: '関連 ADR',
          status: 'active',
          date: '2027-01-02',
          specs: [],
          relatedPaths: [],
          file: 'docs/decisions/0298-ratchet.md',
        },
      ],
      baselines: {
        lineCounts: { 'src/ipc/bench.ts': 610 },
        coreMacosCfg: {},
      },
      allRepoFiles: ['src/ipc/bench.ts', 'src/ipc/bench.test.ts'],
    });

    expect(brief).toContain('docs/current/ipc-boundaries.md');
    expect(brief).not.toContain('docs/current/old.md');
    expect(brief).toContain('ADR-299');
    expect(brief).toContain('ADR-298');
    expect(brief).toContain('`src/ipc/bench.test.ts`');
    expect(brief).toContain('610 行');

    // 300 ファイルの大規模差分でも MAX_BRIEF_BYTES 以内
    const many = Array.from({ length: 320 }, (_, i) => `crates/kura-engine/src/mod_${i}.rs`);
    const bigBrief = synthesizeBrief({
      targetPaths: many,
      currentSpecs: [],
      structuredAdrs: [],
      baselines: {
        lineCounts: Object.fromEntries(many.map((m) => [m, 900])),
        coreMacosCfg: {},
      },
      allRepoFiles: many,
    });
    expect(Buffer.byteLength(bigBrief, 'utf8')).toBeLessThanOrEqual(MAX_BRIEF_BYTES);
    expect(bigBrief).toContain('ほか');
  });

  it('未知のフラグや不正な --base 引数をエラーにする', () => {
    expect(() => resolveTargetPaths(['--diffs'])).toThrow('未知のオプション');
    expect(() => resolveTargetPaths(['--base', '--diff'])).toThrow('--base');
    expect(
      findRelatedTests(['scripts/check-ratchet.mjs'], ['scripts/check-ratchet.test.mjs']),
    ).toEqual(['scripts/check-ratchet.test.mjs']);
  });
});
