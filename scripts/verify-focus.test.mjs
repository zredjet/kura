import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

import {
  evaluateCommits,
  isTestCoveredByPlan,
  isTestFilePath,
  parseGitLogNameStatus,
} from './eval-verify-focus.mjs';
import {
  buildCargoArgs,
  buildPlanForDomains,
  loadFocusMap,
  matchDomainsForPath,
  matchFocusPattern,
  parseCargoTestPassedCount,
  planChangedVerification,
} from './verify-focus.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

describe('verify-focus', () => {
  const map = loadFocusMap(ROOT);

  it('verify-focus-map.json の全パターンが実在リポジトリファイルへ 1 件以上一致する', () => {
    const tracked = execFileSync(
      'git',
      ['ls-files', '-z', '--cached', '--others', '--exclude-standard'],
      {
        cwd: ROOT,
        encoding: 'utf8',
        maxBuffer: 32 * 1024 * 1024,
      },
    )
      .split('\0')
      .filter(Boolean);

    for (const pat of map.escalateToFullVerify) {
      expect(
        tracked.some((f) => matchFocusPattern(f, pat)),
        `escalateToFullVerify パターン "${pat}" が実在ファイルに一致しません`,
      ).toBe(true);
    }

    for (const [domain, spec] of Object.entries(map.domains)) {
      expect(spec.paths.length, `domain ${domain} has empty paths`).toBeGreaterThan(0);
      for (const pat of spec.paths) {
        expect(
          tracked.some((f) => matchFocusPattern(f, pat)),
          `domain "${domain}" のパターン "${pat}" が実在ファイルに一致しません`,
        ).toBe(true);
      }
    }
  });

  it('全ドメインの Vitest フィルタと Rust フィルタが実在テストファイル・#[test] モジュールに一致する', () => {
    const tracked = execFileSync(
      'git',
      ['ls-files', '-z', '--cached', '--others', '--exclude-standard'],
      {
        cwd: ROOT,
        encoding: 'utf8',
        maxBuffer: 32 * 1024 * 1024,
      },
    )
      .split('\0')
      .filter(Boolean);

    const jsTests = tracked.filter((f) => isTestFilePath(f) && !f.endsWith('.rs'));
    const rustTests = tracked.filter(
      (f) =>
        f.endsWith('.rs') &&
        existsSync(join(ROOT, f)) &&
        /#\[test\]/.test(readFileSync(join(ROOT, f), 'utf8')),
    );

    const pkgDir = (pkg) => (pkg === 'kura-app' ? 'src-tauri' : `crates/${pkg}`);

    for (const [domain, spec] of Object.entries(map.domains)) {
      for (const v of spec.vitest ?? []) {
        expect(
          jsTests.some((f) => f === v || f.startsWith(`${v}/`) || f.startsWith(v)),
          `domain "${domain}" の vitest フィルタ "${v}" が実在テストファイルに一致しません`,
        ).toBe(true);
      }

      for (const r of spec.rust ?? []) {
        const dir = pkgDir(r.package);
        if (r.libOnly) {
          expect(
            existsSync(join(ROOT, dir, 'src/lib.rs')),
            `domain "${domain}" の libOnly 指定 "${r.package}" に src/lib.rs がありません`,
          ).toBe(true);
        }
        if (r.binsOnly) {
          expect(
            existsSync(join(ROOT, dir, 'src/main.rs')),
            `domain "${domain}" の binsOnly 指定 "${r.package}" に src/main.rs がありません`,
          ).toBe(true);
        }
        if (r.testTarget) {
          expect(
            existsSync(join(ROOT, dir, `tests/${r.testTarget}.rs`)),
            `domain "${domain}" の testTarget "${r.package}::${r.testTarget}" が存在しません`,
          ).toBe(true);
        } else if (r.filter) {
          const norm = r.filter.replace(/::$/, '');
          const matched = rustTests.some((f) => {
            if (!f.startsWith(`${dir}/src/`)) return false;
            const modPath = f
              .slice(`${dir}/src/`.length, -'.rs'.length)
              .replace(/\/mod$/, '')
              .replace(/\//g, '::');
            const src = readFileSync(join(ROOT, f), 'utf8');
            return (
              modPath === norm ||
              modPath.startsWith(`${norm}::`) ||
              modPath.startsWith(norm) ||
              src.includes(`fn ${norm}`)
            );
          });
          expect(
            matched,
            `domain "${domain}" の Rust フィルタ "${r.package}::${r.filter}" が実在 #[test] モジュールに一致しません`,
          ).toBe(true);
        }
      }
    }
  });

  it('最も具体的なパターン一致で適切なドメインを選ぶ', () => {
    expect(matchDomainsForPath('crates/kura-core/src/tools.rs', map)).toEqual(['tools']);
    expect(matchDomainsForPath('crates/kura-editor-runtime/src/ml.rs', map)).toEqual(['editor-ml']);
    expect(matchDomainsForPath('crates/kura-editor-runtime/src/audio/eq_match.rs', map)).toEqual([
      'editor-audio',
    ]);
    expect(matchDomainsForPath('src/features/editor/image/toolStore.ts', map)).toEqual([
      'editor-image',
    ]);
    expect(matchDomainsForPath('crates/kura-core/src/edit/save_lend_tests.rs', map)).toEqual([
      'editor-save',
    ]);
    expect(
      matchDomainsForPath('crates/kura-editor-runtime/src/fixed_editor_tests.rs', map),
    ).toEqual(['editor-core']);
  });

  it('横断ハブや未登録パスは安全側へフル /verify エスカレーションする', () => {
    const hub = planChangedVerification(['Cargo.toml', 'crates/kura-core/src/tools.rs'], map);
    expect(hub.escalated).toBe(true);
    expect(hub.escalatedPaths[0].path).toBe('Cargo.toml');

    const dbHub = planChangedVerification(['crates/kura-core/src/db/migrate.rs'], map);
    expect(dbHub.escalated).toBe(true);

    const unknown = planChangedVerification(['totally-unknown/foo.txt'], map);
    expect(unknown.escalated).toBe(true);
    expect(unknown.unmatchedPaths).toEqual(['totally-unknown/foo.txt']);
  });

  it('限定変更ではエスカレーションせず対応ドメインの計画を返す', () => {
    const res = planChangedVerification(
      ['crates/kura-core/src/tools.rs', 'crates/kura-core/src/download/job.rs'],
      map,
    );
    expect(res.escalated).toBe(false);
    expect(res.plan.domains).toEqual(['downloads', 'tools']);
    expect(res.plan.rust.some((r) => r.filter === 'tools::')).toBe(true);
    expect(res.plan.rust.some((r) => r.filter === 'download::')).toBe(true);
    expect(res.plan.cargoCheck).toEqual(['kura-app']);

    // binsOnly が `--bins` 引数を生成すること
    expect(buildCargoArgs({ package: 'kura-devtools', binsOnly: true })).toEqual([
      'test',
      '-p',
      'kura-devtools',
      '--bins',
    ]);
  });

  it('未知のドメイン指定は明示的に例外を投げる', () => {
    expect(() => buildPlanForDomains(['nonexistent-domain'], map)).toThrow(/未知のドメイン/);
  });

  it('parseCargoTestPassedCount が 0 件一致を検出できる', () => {
    expect(
      parseCargoTestPassedCount('test result: ok. 0 passed; 0 failed; 0 ignored; 10 filtered out;'),
    ).toEqual({ totalPassed: 0, resultLines: 1 });
    expect(
      parseCargoTestPassedCount(
        'test result: ok. 12 passed; 0 failed; 0 ignored;\ntest result: ok. 3 passed; 0 failed;',
      ),
    ).toEqual({ totalPassed: 15, resultLines: 2 });
  });
});

describe('eval-verify-focus', () => {
  const map = loadFocusMap(ROOT);

  it('git log -M のリネーム出力を正しく解析する', () => {
    const parsed = parseGitLogNameStatus(
      [
        'COMMIT:abc123456789:fix: test rename',
        'M\tcrates/kura-core/src/tools.rs',
        'R100\tsrc/old.test.ts\tsrc/features/search/search.test.ts',
      ].join('\n'),
    );
    expect(parsed).toHaveLength(1);
    expect(parsed[0].files).toEqual([
      { status: 'M', oldPath: null, path: 'crates/kura-core/src/tools.rs' },
      { status: 'R100', oldPath: 'src/old.test.ts', path: 'src/features/search/search.test.ts' },
    ]);
    expect(isTestFilePath('src/features/search/search.test.ts')).toBe(true);
    expect(isTestFilePath('crates/kura-core/src/tools.rs')).toBe(false);
  });

  it('isTestCoveredByPlan が libOnly / binsOnly / testTarget を厳密に区別する', () => {
    const libOnlyPlan = {
      rust: [{ package: 'kura-editor-runtime', libOnly: true }],
      vitest: [],
      swift: false,
    };
    expect(
      isTestCoveredByPlan('crates/kura-editor-runtime/tests/batch_editor.rs', libOnlyPlan),
    ).toBe(false);
    expect(isTestCoveredByPlan('crates/kura-editor-runtime/src/tests.rs', libOnlyPlan)).toBe(true);

    const integPlan = buildPlanForDomains(['editor-save'], map);
    expect(isTestCoveredByPlan('crates/kura-editor-runtime/tests/batch_editor.rs', integPlan)).toBe(
      true,
    );
    expect(
      isTestCoveredByPlan('crates/kura-editor-runtime/tests/batch_ml_editor.rs', integPlan),
    ).toBe(true);
    expect(
      isTestCoveredByPlan('crates/kura-editor-runtime/tests/save_stream_editor.rs', integPlan),
    ).toBe(true);

    const devtoolsPlan = buildPlanForDomains(['devtools'], map);
    expect(isTestCoveredByPlan('crates/kura-devtools/tests/bench_edit.rs', devtoolsPlan)).toBe(
      false,
    );
  });

  it('直接 Recall とエスカレーション率を分離して集計する', () => {
    const commits = [
      {
        sha: '11111111',
        subject: 'direct hit',
        files: [
          { status: 'M', oldPath: null, path: 'crates/kura-core/src/download/job.rs' },
          { status: 'M', oldPath: null, path: 'crates/kura-core/src/download/job_tests.rs' },
        ],
      },
      {
        sha: '22222222',
        subject: 'escalated hub',
        files: [
          { status: 'M', oldPath: null, path: 'crates/kura-core/src/db/mod.rs' },
          { status: 'M', oldPath: null, path: 'crates/kura-core/src/db/migrate_tests.rs' },
        ],
      },
      {
        sha: '33333333',
        subject: 'miss cross-domain',
        files: [
          { status: 'M', oldPath: null, path: 'crates/kura-core/src/query/lexer.rs' },
          { status: 'M', oldPath: null, path: 'crates/kura-core/src/download/job_tests.rs' },
        ],
      },
    ];
    const report = evaluateCommits(commits, map);
    expect(report.evaluable).toBe(3);
    expect(report.directHits).toBe(1);
    expect(report.escalatedCount).toBe(1);
    expect(report.missedCount).toBe(1);
    expect(report.directRecallAmongFocused).toBe(0.5);
    expect(report.escalationRate).toBeCloseTo(1 / 3, 3);
    expect(
      isTestCoveredByPlan(
        'crates/kura-core/src/download/job_tests.rs',
        buildPlanForDomains(['downloads'], map),
      ),
    ).toBe(true);
  });
});
