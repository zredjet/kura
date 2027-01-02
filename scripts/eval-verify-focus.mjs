/**
 * 過去コミットに対する `verify:changed` 選択器の検出力評価ツール（ADR-300）。
 *
 * `git log -M` から本番ファイルとテストファイルの双方を変更した直近コミットを抽出し、
 * 本番変更ファイルのみを `planChangedVerification` に渡したときの
 * 「直接選択 Recall」「エスカレーション率」「未対応／削除済みコミット数」を分離報告する。
 *
 *   node scripts/eval-verify-focus.mjs [--limit 100] [--json]
 */

import { execFileSync } from 'node:child_process';
import { existsSync, realpathSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { loadFocusMap, planChangedVerification } from './verify-focus.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

export function isTestFilePath(filePath) {
  return (
    filePath.endsWith('.test.ts') ||
    filePath.endsWith('.test.tsx') ||
    filePath.endsWith('.dom.test.ts') ||
    filePath.endsWith('.test.mjs') ||
    filePath.endsWith('_tests.rs') ||
    filePath.endsWith('/tests.rs') ||
    filePath.includes('/tests/') ||
    filePath.includes('/Tests/')
  );
}

/** `git log -M --name-status` の出力をコミット配列へ解析する。 */
export function parseGitLogNameStatus(output) {
  const commits = [];
  let cur = null;
  for (const rawLine of output.split('\n')) {
    const line = rawLine.trim();
    if (!line) continue;
    if (line.startsWith('COMMIT:')) {
      const rest = line.slice('COMMIT:'.length);
      const sep = rest.indexOf(':');
      const sha = sep >= 0 ? rest.slice(0, sep) : rest;
      const subject = sep >= 0 ? rest.slice(sep + 1) : '';
      cur = { sha, subject, files: [] };
      commits.push(cur);
      continue;
    }
    if (!cur) continue;
    const parts = line.split('\t');
    const status = parts[0];
    if (status.startsWith('R') || status.startsWith('C')) {
      if (parts[2]) cur.files.push({ status, oldPath: parts[1], path: parts[2] });
    } else if (parts[1]) {
      cur.files.push({ status, oldPath: null, path: parts[1] });
    }
  }
  return commits;
}

function matchesRustFilter(modPath, filter) {
  if (!filter) return true;
  const normFilter = filter.replace(/::$/, '');
  return (
    modPath === normFilter ||
    modPath.startsWith(`${normFilter}::`) ||
    modPath.startsWith(normFilter)
  );
}

/**
 * 指定テストファイルがフォーカス実行計画（Rust / Vitest / Swift）に直接カバーされるか判定する。
 * `libOnly` / `binsOnly` / `testTarget` のターゲット種別を厳密に区別し、過大評価を防ぐ。
 */
export function isTestCoveredByPlan(testFile, plan) {
  if (testFile.endsWith('.swift') && plan.swift) return true;

  for (const v of plan.vitest) {
    if (testFile === v || testFile.startsWith(`${v}/`) || testFile.startsWith(v)) {
      return true;
    }
  }

  // クレート内ユニットテスト（crates/<pkg>/src/...）
  const rustSrcMatch = /^crates\/([^/]+)\/src\/(.+)\.rs$/.exec(testFile);
  if (rustSrcMatch) {
    const pkg = rustSrcMatch[1];
    const modPath = rustSrcMatch[2].replace(/\/mod$/, '').replace(/\//g, '::');
    for (const r of plan.rust) {
      if (r.package !== pkg) continue;
      if (r.testTarget) continue;
      if (matchesRustFilter(modPath, r.filter)) return true;
    }
    return false;
  }

  // クレート内結合テスト（crates/<pkg>/tests/<target>.rs または tests/<target>/...）
  const rustIntegMatch = /^crates\/([^/]+)\/tests\/([^/]+?)(?:\.rs|\/.+\.rs)$/.exec(testFile);
  if (rustIntegMatch) {
    const pkg = rustIntegMatch[1];
    const targetName = rustIntegMatch[2];
    for (const r of plan.rust) {
      if (r.package !== pkg) continue;
      if (r.libOnly || r.binsOnly) continue;
      if (r.testTarget && r.testTarget !== targetName) continue;
      if (matchesRustFilter(targetName, r.filter)) return true;
    }
    return false;
  }

  const tauriSrcMatch = /^src-tauri\/src\/(.+)\.rs$/.exec(testFile);
  if (tauriSrcMatch) {
    const modPath = tauriSrcMatch[1].replace(/\/mod$/, '').replace(/\//g, '::');
    for (const r of plan.rust) {
      if (r.package !== 'kura-app') continue;
      if (r.testTarget) continue;
      if (matchesRustFilter(modPath, r.filter)) return true;
    }
    return false;
  }

  const tauriIntegMatch = /^src-tauri\/tests\/([^/]+?)(?:\.rs|\/.+\.rs)$/.exec(testFile);
  if (tauriIntegMatch) {
    const targetName = tauriIntegMatch[1];
    for (const r of plan.rust) {
      if (r.package !== 'kura-app') continue;
      if (r.libOnly || r.binsOnly) continue;
      if (r.testTarget && r.testTarget !== targetName) continue;
      if (matchesRustFilter(targetName, r.filter)) return true;
    }
    return false;
  }

  return false;
}

/** コミット履歴に対して選択器を評価し、直接 Recall・エスカレーション率・未対応件数を分離集計する。 */
export function evaluateCommits(commits, map, { fileExists = () => true } = {}) {
  let evaluable = 0;
  let skippedNoPair = 0;
  let skippedStalePaths = 0;
  let directHits = 0;
  let escalatedCount = 0;
  const missed = [];

  for (const c of commits) {
    const paths = c.files.filter((f) => !f.status.startsWith('D')).map((f) => f.path);
    const prod = paths.filter((p) => !isTestFilePath(p) && !p.startsWith('docs/'));
    const tests = paths.filter((p) => isTestFilePath(p));
    if (prod.length === 0 || tests.length === 0) {
      skippedNoPair++;
      continue;
    }
    const liveTests = tests.filter((t) => fileExists(t));
    const liveProd = prod.filter((p) => fileExists(p));
    if (liveTests.length === 0 || liveProd.length === 0) {
      skippedStalePaths++;
      continue;
    }

    evaluable++;
    const res = planChangedVerification(liveProd, map);
    if (res.escalated) {
      escalatedCount++;
      continue;
    }

    const uncovered = liveTests.filter((t) => !isTestCoveredByPlan(t, res.plan));
    if (uncovered.length === 0) {
      directHits++;
    } else {
      missed.push({
        sha: c.sha.slice(0, 8),
        subject: c.subject,
        prod: liveProd.slice(0, 6),
        domains: res.plan.domains,
        uncoveredTests: uncovered,
      });
    }
  }

  const nonEscalated = evaluable - escalatedCount;
  return {
    totalCommitsScanned: commits.length,
    evaluable,
    skippedNoPair,
    skippedStalePaths,
    directHits,
    escalatedCount,
    missedCount: missed.length,
    directRecallAmongFocused: nonEscalated > 0 ? Number((directHits / nonEscalated).toFixed(4)) : 1,
    escalationRate: evaluable > 0 ? Number((escalatedCount / evaluable).toFixed(4)) : 0,
    combinedSafeRate:
      evaluable > 0 ? Number(((directHits + escalatedCount) / evaluable).toFixed(4)) : 1,
    missed,
  };
}

function main() {
  const args = process.argv.slice(2);
  let limit = 120;
  let jsonOut = false;
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--limit') {
      limit = Number.parseInt(args[++i], 10) || 120;
    } else if (args[i] === '--json') {
      jsonOut = true;
    }
  }
  const map = loadFocusMap(ROOT);
  const raw = execFileSync(
    'git',
    ['log', '-M', '-n', String(limit), '--name-status', '--pretty=format:COMMIT:%H:%s'],
    { cwd: ROOT, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 },
  );
  const commits = parseGitLogNameStatus(raw);
  const report = evaluateCommits(commits, map, {
    fileExists: (p) => existsSync(join(ROOT, p)),
  });

  if (jsonOut) {
    console.log(JSON.stringify(report, null, 2));
    return;
  }
  console.log('# verify:focus 過去コミット検出力評価');
  console.log(
    `走査コミット: ${report.totalCommitsScanned} 件 / 評価対象: ${report.evaluable} 件（テスト対なし除外: ${report.skippedNoPair}, 改名/削除済み除外: ${report.skippedStalePaths}）`,
  );
  console.log(
    `直接選択 Recall（非エスカレーション内）: ${(report.directRecallAmongFocused * 100).toFixed(1)}% (${report.directHits}/${report.evaluable - report.escalatedCount})`,
  );
  console.log(
    `エスカレーション率: ${(report.escalationRate * 100).toFixed(1)}% (${report.escalatedCount}/${report.evaluable})`,
  );
  console.log(
    `総合安全カバー率（直接 + エスカレーション）: ${(report.combinedSafeRate * 100).toFixed(1)}%`,
  );
  if (report.missed.length > 0) {
    console.log(`\n未カバー事例 (${report.missed.length} 件):`);
    for (const m of report.missed.slice(0, 15)) {
      console.log(`  - ${m.sha} ${m.subject}`);
      console.log(
        `    domains: ${m.domains.join(', ')} | uncovered: ${m.uncoveredTests.join(', ')}`,
      );
    }
  }
}

let isMain = false;
try {
  if (process.argv[1]) {
    isMain =
      realpathSync(resolve(process.argv[1])) === realpathSync(fileURLToPath(import.meta.url));
  }
} catch {
  isMain = false;
}
if (isMain) {
  main();
}
