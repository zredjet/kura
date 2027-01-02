import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

import {
  expandFeaturePaths,
  findRelatedTests,
  MAX_BRIEF_BYTES,
  parseGitStatusPorcelainZ,
  pathMatches,
  resolveTargetPaths,
  synthesizeBrief,
} from './docs-brief.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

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

  it('未知のフラグ・Object.prototype キー・不正な --base / --feature 引数をエラーにする', () => {
    expect(() => resolveTargetPaths(['--diffs'])).toThrow('未知のオプション');
    expect(() => resolveTargetPaths(['--base', '--diff'])).toThrow('--base');
    expect(() => resolveTargetPaths(['--feature', '--diff'])).toThrow('--feature');
    expect(() =>
      expandFeaturePaths(['nonexistent-domain'], { domains: { ipc: { paths: ['src/ipc/'] } } }, []),
    ).toThrow('未知の --feature ドメイン');
    expect(() =>
      expandFeaturePaths(['constructor'], { domains: { ipc: { paths: ['src/ipc/'] } } }, []),
    ).toThrow('未知の --feature ドメイン');
    expect(() =>
      expandFeaturePaths(['toString'], { domains: { ipc: { paths: ['src/ipc/'] } } }, []),
    ).toThrow('未知の --feature ドメイン');
    expect(
      findRelatedTests(['scripts/check-ratchet.mjs'], ['scripts/check-ratchet.test.mjs']),
    ).toEqual(['scripts/check-ratchet.test.mjs']);
  });

  it('実際の verify-focus-map.json と ratchet-baselines.json に対して通常パス・横断ハブ・未登録パス・混合パス・R8 上限を正しく出力する', () => {
    const realFocusMap = JSON.parse(
      readFileSync(join(ROOT, 'scripts/verify-focus-map.json'), 'utf8'),
    );
    const realBaselines = JSON.parse(
      readFileSync(join(ROOT, 'scripts/ratchet-baselines.json'), 'utf8'),
    );

    // 1. 通常一致パス（R1 上限出力 + 実ベースライン R8=0 達成の確認）
    const openBrief = synthesizeBrief({
      targetPaths: ['crates/kura-editor-runtime/src/open.rs'],
      currentSpecs: [],
      structuredAdrs: [],
      baselines: realBaselines,
      allRepoFiles: ['crates/kura-editor-runtime/src/open.rs'],
      focusMap: realFocusMap,
    });
    expect(openBrief).toContain('pnpm run verify:focus');
    expect(openBrief).toContain('R1 行数上限');
    expect(Object.keys(realBaselines.editorRuntimeCoreCoupling ?? {})).toHaveLength(0);

    // 1b. R8 上限が存在するベースラインに対する R8 表示契約
    const r8Brief = synthesizeBrief({
      targetPaths: ['crates/kura-editor-runtime/src/open.rs'],
      currentSpecs: [],
      structuredAdrs: [],
      baselines: {
        ...realBaselines,
        editorRuntimeCoreCoupling: { 'crates/kura-editor-runtime/src/open.rs': 3 },
      },
      allRepoFiles: ['crates/kura-editor-runtime/src/open.rs'],
      focusMap: realFocusMap,
    });
    expect(r8Brief).toContain('R8 DB/Library 結合上限');
    expect(r8Brief).toContain('**3 件**');

    // 2. 横断ハブ変更（Cargo.toml）はフル /verify 推奨へエスカレーション
    const hubBrief = synthesizeBrief({
      targetPaths: ['Cargo.toml'],
      currentSpecs: [],
      structuredAdrs: [],
      baselines: realBaselines,
      focusMap: realFocusMap,
    });
    expect(hubBrief).toContain('横断ハブ変更を検出');
    expect(hubBrief).toContain('`Cargo.toml`');
    expect(hubBrief).toContain('フル `/verify` を推奨');

    // 3. 未登録パス + 通常ドメインの混合
    const mixedBrief = synthesizeBrief({
      targetPaths: ['crates/kura-editor-runtime/src/audio/mod.rs', 'unmapped/novel.txt'],
      currentSpecs: [],
      structuredAdrs: [],
      baselines: realBaselines,
      focusMap: realFocusMap,
    });
    expect(mixedBrief).toContain('未登録パス変更を検出');
    expect(mixedBrief).toContain('`unmapped/novel.txt`');
    expect(mixedBrief).toContain('pnpm run verify:focus editor-audio');

    // 4. --feature と横断ハブパス併用時もエスカレーション警告を隠さない
    const featHubBrief = synthesizeBrief({
      targetPaths: ['crates/kura-editor-runtime/src/audio/mod.rs', 'Cargo.toml'],
      currentSpecs: [],
      structuredAdrs: [],
      baselines: realBaselines,
      focusMap: realFocusMap,
      requestedFeatures: ['editor-audio'],
    });
    expect(featHubBrief).toContain('横断ハブ変更を検出');
    expect(featHubBrief).toContain('pnpm run verify:focus editor-audio');
  });

  it('9〜20 件の長いパス群や小さな maxBytes でも対象ファイルとラチェット上限が全欠落せず上限厳守になる', () => {
    const twelvePaths = Array.from(
      { length: 12 },
      (_, i) => `crates/kura-editor-runtime/src/layers/ops/file_${i}.rs`,
    );
    const brief12 = synthesizeBrief({
      targetPaths: twelvePaths,
      currentSpecs: [],
      structuredAdrs: [],
      baselines: {
        lineCounts: Object.fromEntries(twelvePaths.map((p) => [p, 900])),
        coreMacosCfg: {},
        editorRuntimeCoreCoupling: { [twelvePaths[11]]: 2 },
      },
    });
    expect(brief12).toContain(twelvePaths[0]);
    // R8 該当ファイルは先頭優先されるため末尾インデックスでも必ず含まれる
    expect(brief12).toContain(twelvePaths[11]);
    expect(brief12).toContain('R8 DB/Library 結合上限 **2 件**');

    // 小さい maxBytes でも必ず maxBytes 以下かつラチェット節を維持
    const smallBrief = synthesizeBrief({
      targetPaths: ['crates/kura-editor-runtime/src/open.rs'],
      currentSpecs: [],
      structuredAdrs: [],
      baselines: {
        lineCounts: { 'crates/kura-editor-runtime/src/open.rs': 1295 },
        editorRuntimeCoreCoupling: { 'crates/kura-editor-runtime/src/open.rs': 5 },
      },
      maxBytes: 1800,
    });
    expect(Buffer.byteLength(smallBrief, 'utf8')).toBeLessThanOrEqual(1800);
    expect(smallBrief).toContain('R8 DB/Library 結合上限 **5 件**');
  });

  it('--feature 指定・R8 結合上限・節ごと上限配分により、多数の仕様一致時でも verify:focus とラチェット上限が末尾欠落しない', () => {
    const focusMap = {
      escalateToFullVerify: [],
      domains: {
        'editor-audio': {
          paths: ['crates/kura-editor-runtime/src/audio/'],
        },
      },
    };
    const expanded = expandFeaturePaths(['editor-audio'], focusMap, [
      'crates/kura-editor-runtime/src/audio/mod.rs',
      'src/ipc/edit.ts',
    ]);
    expect(expanded).toEqual(['crates/kura-editor-runtime/src/audio/mod.rs']);

    const mockSpecPrefix = `SPEC-${'MOCK'}`;
    const manySpecs = Array.from({ length: 15 }, (_, i) => ({
      id: `spec-${i}`,
      title: `非常に長い現行仕様ドキュメント見出し ${i}`,
      status: 'active',
      updated: '2027-01-02',
      specIds: [`${mockSpecPrefix}-${String(i + 1).padStart(3, '0')}`],
      adrs: ['ADR-301'],
      relatedPaths: ['crates/kura-editor-runtime/src/audio/'],
      file: `docs/current/editing/spec-${i}.md`,
      body: Array.from(
        { length: 6 },
        (__, j) =>
          `## ${mockSpecPrefix}-${String(i + 1).padStart(3, '0')}: 詳細節 ${j} の長い説明見出し`,
      ).join('\n'),
    }));

    const brief = synthesizeBrief({
      targetPaths: ['crates/kura-editor-runtime/src/audio/mod.rs'],
      currentSpecs: manySpecs,
      structuredAdrs: [
        {
          id: 'ADR-301',
          title: 'エディタ実行層分離',
          status: 'active',
          date: '2027-01-02',
          specs: [`${mockSpecPrefix}-001`],
          relatedPaths: ['crates/kura-editor-runtime/'],
          file: 'docs/decisions/0301-editor-runtime-extraction-and-target-gc.md',
        },
      ],
      baselines: {
        lineCounts: { 'crates/kura-editor-runtime/src/audio/mod.rs': 1200 },
        coreMacosCfg: {},
        editorRuntimeCoreCoupling: { 'crates/kura-editor-runtime/src/audio/mod.rs': 1 },
      },
      allRepoFiles: ['crates/kura-editor-runtime/src/audio/mod.rs'],
      focusMap,
      requestedFeatures: ['editor-audio'],
    });

    expect(Buffer.byteLength(brief, 'utf8')).toBeLessThanOrEqual(MAX_BRIEF_BYTES);
    expect(brief).toContain('pnpm run verify:focus editor-audio');
    expect(brief).toContain('R1 行数上限 **1200 行**');
    expect(brief).toContain('R8 DB/Library 結合上限 **1 件**');
  });
});
