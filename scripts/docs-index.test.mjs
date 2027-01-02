import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

import {
  buildDocsIndexes,
  EXPECTED_LEGACY_ADR_COUNT,
  listCurrentSpecFiles,
  parseLegacyDecisions,
  splitMarkdownTableRow,
  summarizeLegacyDecision,
} from './docs-index.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

describe('splitMarkdownTableRow & parseLegacyDecisions (旧 decisions.md 全 296 件)', () => {
  it('バッククォート内のパイプ・エスケープパイプ・2 列行を壊さずに分割し、ADR-78 を二重エスケープしない', () => {
    expect(splitMarkdownTableRow('| ADR-78 | `{"match":"all\\|any"}` | reason | alt |')).toEqual([
      'ADR-78',
      '`{"match":"all|any"}`',
      'reason',
      'alt',
    ]);
    expect(summarizeLegacyDecision('`{"match":"all|any"}`')).toBe('`{"match":"all\\|any"}`');
    expect(summarizeLegacyDecision('`{"match":"all|any"}`')).not.toContain('\\\\|');

    expect(splitMarkdownTableRow('| ADR-254 | 式 `|x| <= 1` を使う | 理由 | 代案 |')).toEqual([
      'ADR-254',
      '式 `|x| <= 1` を使う',
      '理由',
      '代案',
    ]);
    expect(splitMarkdownTableRow('| ADR-173 | 2 列だけの本文 |')).toEqual([
      'ADR-173',
      '2 列だけの本文',
    ]);
  });

  it('実リポジトリの docs/decisions.md 全 296 件を欠落なく解析し、生成 INDEX.md の全行が 4 列・インライン記法破損ゼロになる', () => {
    const content = readFileSync(join(ROOT, 'docs/decisions.md'), 'utf8');
    const { rows, errors } = parseLegacyDecisions(content);
    expect(errors).toEqual([]);
    expect(rows).toHaveLength(EXPECTED_LEGACY_ADR_COUNT);

    const byId = new Map(rows.map((r) => [r.id, r]));
    for (const id of [
      'ADR-01',
      'ADR-78',
      'ADR-173',
      'ADR-227',
      'ADR-254',
      'ADR-255',
      'ADR-290',
      'ADR-296',
    ]) {
      expect(byId.has(id)).toBe(true);
      expect(byId.get(id).status).toBe('legacy');
    }
    expect(byId.get('ADR-173').columnCount).toBe(2);
    expect(byId.get('ADR-227').columnCount).toBe(2);

    const built = buildDocsIndexes({
      legacyContent: content,
      structuredAdrFiles: {},
      currentSpecFiles: {},
      codeFileMap: {},
      pathExists: () => true,
    });
    expect(built.errors).toEqual([]);

    const legacyLines = built.decisionsIndexMd.split('\n').filter((l) => /^\| ADR-\d+ \|/.test(l));
    expect(legacyLines).toHaveLength(EXPECTED_LEGACY_ADR_COUNT);
    for (const line of legacyLines) {
      expect(line).not.toContain('\\\\|');
      const cells = splitMarkdownTableRow(line);
      expect(cells).toHaveLength(4);
      expect(cells[3]).toMatch(/^\[decisions\.md\]\(\.\.\/decisions\.md#L\d+\)$/);
      // バッククォートの個数が偶数（閉じ忘れなし）
      const ticks = (cells[2].match(/`/g) ?? []).length;
      expect(ticks % 2).toBe(0);
    }
  });
});

describe('buildDocsIndexes (整合検証・フロントマター厳密化・SPEC 逆引き)', () => {
  const miniLegacy =
    '| ID | 判断 | 理由 | 代案 |\n|---|---|---|---|\n| ADR-01 | init | why | alt |\n';
  const fakeSpec = `SPEC-${'TEST'}-001`;
  const missingSpec = `SPEC-${'MISS'}-999`;

  it('正常な構造化 ADR・現行仕様・コード内 SPEC タグ（行番号なしファイル単位）と旧 ADR 逆引き置換を出力する', () => {
    const adr297 = [
      '---',
      'id: ADR-297',
      'title: Sample',
      'status: active',
      'date: 2027-01-02',
      'supersedes: [ADR-01]',
      'superseded_by: null',
      'specs:',
      `  - ${fakeSpec}`,
      'related_paths:',
      '  - Cargo.toml',
      '---',
      '# ADR-297',
      '',
    ].join('\n');
    const specDoc = [
      '---',
      'id: sample',
      'title: Sample Spec',
      'status: active',
      'updated: 2027-01-02',
      'spec_ids:',
      `  - ${fakeSpec}`,
      'adrs:',
      '  - ADR-297',
      'related_paths:',
      '  - Cargo.toml',
      '---',
      `## ${fakeSpec}`,
      '',
    ].join('\n');

    const res = buildDocsIndexes({
      legacyContent: miniLegacy,
      structuredAdrFiles: { 'docs/decisions/0297-sample.md': adr297 },
      currentSpecFiles: { 'docs/current/sample.md': specDoc },
      codeFileMap: { 'scripts/demo.mjs': `// ${fakeSpec}\n// ${fakeSpec}\n` },
      pathExists: (p) => p === 'Cargo.toml',
      expectedLegacyCount: 1,
    });
    expect(res.errors).toEqual([]);
    expect(res.decisionsIndexMd).toContain('[ADR-297](0297-sample.md)');
    expect(res.decisionsIndexMd).toContain('`legacy` (→ ADR-297)');
    expect(res.specIndexMd).toContain(`\`${fakeSpec}\``);
    // ファイルパスのみ（:1 のような行番号を含めない）
    expect(res.specIndexMd).toContain('`scripts/demo.mjs`');
    expect(res.specIndexMd).not.toContain('scripts/demo.mjs:1');
  });

  it('循環・ゼロ埋めID・スカラー配列・自己置換・active+superseded_by矛盾・パストラバーサル・本文未定義SPECをすべて拒否する', () => {
    const adr297 = [
      '---',
      'id: ADR-297',
      'title: A',
      'status: superseded',
      'date: 2027-01-02',
      'supersedes: [ADR-297]',
      'superseded_by: ADR-298',
      'specs: []',
      'related_paths: [../outside.rs] # comment',
      '---',
      `# A (${missingSpec})`,
    ].join('\n');
    const adr298 = [
      '---',
      'id: ADR-298',
      'title: B',
      'status: superseded',
      'date: 2027-01-02',
      'supersedes: []',
      'superseded_by: ADR-297',
      'specs: []',
      'related_paths: []',
      '---',
      '# B',
    ].join('\n');
    const adr299Bad = [
      '---',
      'id: ADR-0299',
      'title: C',
      'status: active',
      'date: 2027-02-30',
      'supersedes: not-an-array',
      'superseded_by: ADR-297',
      'specs: []',
      'related_paths: []',
      '---',
      '# C',
    ].join('\n');

    const res = buildDocsIndexes({
      legacyContent: miniLegacy,
      structuredAdrFiles: {
        'docs/decisions/0297-a.md': adr297,
        'docs/decisions/0298-b.md': adr298,
        'docs/decisions/0299-c.md': adr299Bad,
      },
      currentSpecFiles: {},
      codeFileMap: { 'crates/kura-mac/swift/Tests/KuraMacTests/Demo.swift': `// ${missingSpec}\n` },
      pathExists: () => true,
      expectedLegacyCount: 1,
    });
    expect(res.errors.some((e) => e.includes('循環参照'))).toBe(true);
    expect(res.errors.some((e) => e.includes('リポジトリ外/不正パス'))).toBe(true);
    expect(res.errors.some((e) => e.includes('自分自身'))).toBe(true);
    expect(res.errors.some((e) => e.includes('ゼロ埋めなしの正規形式'))).toBe(true);
    expect(res.errors.some((e) => e.includes('本文に未定義の SPEC ID'))).toBe(true);
    expect(res.errors.some((e) => e.includes('Demo.swift:1'))).toBe(true);
  });

  it('listCurrentSpecFiles は docs/current 配下のサブディレクトリを再帰走査し、シンボリックリンクを拒否する', () => {
    const dir = mkdtempSync(join(tmpdir(), 'kura-docs-index-'));
    try {
      mkdirSync(join(dir, 'docs/current/editing'), { recursive: true });
      writeFileSync(join(dir, 'docs/current/README.md'), '# readme\n');
      writeFileSync(join(dir, 'docs/current/SPEC_INDEX.md'), '# index\n');
      writeFileSync(join(dir, 'docs/current/top.md'), '# top\n');
      writeFileSync(join(dir, 'docs/current/editing/sub.md'), '# sub\n');
      expect(listCurrentSpecFiles(dir)).toEqual([
        'docs/current/editing/sub.md',
        'docs/current/top.md',
      ]);

      // サブディレクトリ内の重複 SPEC ID も検出される
      const dupSpec = `SPEC-${'EDIT'}-901`;
      const makeDoc = (id) =>
        [
          '---',
          `id: ${id}`,
          `title: ${id}`,
          'status: active',
          'updated: 2027-01-02',
          'spec_ids:',
          `  - ${dupSpec}`,
          'adrs: []',
          'related_paths: []',
          '---',
          `## ${dupSpec}`,
        ].join('\n');
      const dupRes = buildDocsIndexes({
        legacyContent: miniLegacy,
        structuredAdrFiles: {},
        currentSpecFiles: {
          'docs/current/a.md': makeDoc('a'),
          'docs/current/editing/b.md': makeDoc('b'),
        },
        codeFileMap: {},
        pathExists: () => true,
        expectedLegacyCount: 1,
      });
      expect(dupRes.errors.some((e) => e.includes('SPEC ID が重複'))).toBe(true);
      expect(dupRes.specIndexMd).toContain('(editing/b.md)');

      // シンボリックリンクは fail-closed で拒否する
      symlinkSync(join(dir, 'docs/current/top.md'), join(dir, 'docs/current/editing/link.md'));
      expect(() => listCurrentSpecFiles(dir)).toThrow('シンボリックリンク');
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it('listCurrentSpecFiles は壊れた docs/current シンボリックリンクや親 docs/ のシンボリックリンクも fail-closed で拒否する', () => {
    const brokenRoot = mkdtempSync(join(tmpdir(), 'kura-docs-broken-'));
    const ancestorRoot = mkdtempSync(join(tmpdir(), 'kura-docs-anc-'));
    const outsideDir = mkdtempSync(join(tmpdir(), 'kura-docs-out-'));
    try {
      mkdirSync(join(brokenRoot, 'docs'), { recursive: true });
      symlinkSync('/nonexistent/kura-missing-target', join(brokenRoot, 'docs/current'));
      expect(() => listCurrentSpecFiles(brokenRoot)).toThrow('シンボリックリンク');

      mkdirSync(join(outsideDir, 'current'), { recursive: true });
      writeFileSync(join(outsideDir, 'current/escaped.md'), '# escaped\n');
      symlinkSync(outsideDir, join(ancestorRoot, 'docs'));
      expect(() => listCurrentSpecFiles(ancestorRoot)).toThrow('シンボリックリンク');
    } finally {
      rmSync(brokenRoot, { recursive: true, force: true });
      rmSync(ancestorRoot, { recursive: true, force: true });
      rmSync(outsideDir, { recursive: true, force: true });
    }
  });
});
