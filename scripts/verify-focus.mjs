/**
 * クロススタック・フォーカス検証 CLI（ADR-300）。
 *
 * 開発反復中に変更領域へ絞った高速検証（Rust / Vitest / Swift / 構造検査）を実行する。
 * 横断ハブや未登録ファイルに触れた場合は安全側へ倒し、フル `/verify` 必須としてエスカレーションする。
 * すべての Rust フィルタ実行で 0 件一致を失敗扱いとし、フィルタミスによる偽合格を防ぐ。
 *
 *   node scripts/verify-focus.mjs editor-save
 *   node scripts/verify-focus.mjs --focus editor-audio sync
 *   node scripts/verify-focus.mjs --changed [--base main] [--dry-run] [--json]
 *   node scripts/verify-focus.mjs --list-domains
 */

import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync, realpathSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { parseGitStatusPorcelainZ } from './docs-brief.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

export function loadFocusMap(root = ROOT) {
  return JSON.parse(readFileSync(join(root, 'scripts/verify-focus-map.json'), 'utf8'));
}

/** 対象パスがマッピングエントリ（ファイル完全一致またはディレクトリ接頭辞）に一致するか判定する。 */
export function matchFocusPattern(filePath, pattern) {
  const f = filePath.replace(/^\.\//, '');
  const p = pattern.replace(/^\.\//, '');
  if (!f || !p) return false;
  if (p.endsWith('/')) {
    return f.startsWith(p);
  }
  return f === p || f.startsWith(`${p}/`);
}

/** 最も具体的な一致（最長パターン一致）で変更ファイルに対応するドメインを特定する。 */
export function matchDomainsForPath(filePath, map) {
  const hits = [];
  for (const [domain, spec] of Object.entries(map.domains)) {
    let bestLen = -1;
    for (const pat of spec.paths) {
      if (matchFocusPattern(filePath, pat) && pat.length > bestLen) {
        bestLen = pat.length;
      }
    }
    if (bestLen >= 0) {
      hits.push({ domain, specificity: bestLen });
    }
  }
  if (hits.length === 0) return [];
  const maxSpec = Math.max(...hits.map((h) => h.specificity));
  return hits
    .filter((h) => h.specificity === maxSpec)
    .map((h) => h.domain)
    .sort();
}

/** 指定ドメイン集合から重複を除いた実行計画を合成する。 */
export function buildPlanForDomains(domainNames, map) {
  const unknown = domainNames.filter((d) => !Object.hasOwn(map.domains, d));
  if (unknown.length > 0) {
    throw new Error(
      `未知のドメインです: ${unknown.join(', ')}（一覧: ${Object.keys(map.domains).sort().join(', ')}）`,
    );
  }
  const domains = [...new Set(domainNames)].sort();
  const rustKeySet = new Set();
  const rust = [];
  const cargoCheckSet = new Set();
  const vitestSet = new Set();
  const checkSet = new Set();
  let swift = false;

  for (const d of domains) {
    const spec = map.domains[d];
    for (const r of spec.rust ?? []) {
      const targetKind = r.libOnly ? 'lib' : r.binsOnly ? 'bins' : (r.testTarget ?? 'all');
      const key = `${r.package}|${targetKind}|${r.filter ?? ''}`;
      if (!rustKeySet.has(key)) {
        rustKeySet.add(key);
        rust.push(r);
      }
    }
    for (const pkg of spec.cargoCheck ?? []) {
      cargoCheckSet.add(pkg);
    }
    for (const v of spec.vitest ?? []) {
      vitestSet.add(v);
    }
    for (const c of spec.checks ?? []) {
      checkSet.add(c);
    }
    if (spec.swift) swift = true;
  }

  return {
    domains,
    rust,
    cargoCheck: [...cargoCheckSet].sort(),
    vitest: [...vitestSet].sort(),
    swift,
    checks: [...checkSet].sort(),
  };
}

/** 変更ファイル集合からフォーカス検証計画（またはフル /verify エスカレーション）を立案する。 */
export function planChangedVerification(changedPaths, map) {
  const normalized = [
    ...new Set(changedPaths.map((p) => p.replace(/^\.\//, '')).filter(Boolean)),
  ].sort();
  const escalatedPaths = [];
  const unmatchedPaths = [];
  const matchedByDomain = new Map();

  for (const p of normalized) {
    const escHit = (map.escalateToFullVerify ?? []).find((pat) => matchFocusPattern(p, pat));
    if (escHit) {
      escalatedPaths.push({ path: p, rule: escHit });
      continue;
    }
    const domains = matchDomainsForPath(p, map);
    if (domains.length === 0) {
      unmatchedPaths.push(p);
      continue;
    }
    for (const d of domains) {
      if (!matchedByDomain.has(d)) matchedByDomain.set(d, []);
      matchedByDomain.get(d).push(p);
    }
  }

  const domains = [...matchedByDomain.keys()].sort();
  const plan = buildPlanForDomains(domains, map);
  const escalated = escalatedPaths.length > 0 || unmatchedPaths.length > 0;
  const reasons = [];
  if (escalatedPaths.length > 0) {
    reasons.push(
      `横断ハブ変更（${escalatedPaths.map((e) => e.path).join(', ')}）のためフル /verify が必須です`,
    );
  }
  if (unmatchedPaths.length > 0) {
    reasons.push(
      `未登録パス（${unmatchedPaths.join(', ')}）のため安全側フォールバックとしてフル /verify が必須です`,
    );
  }

  return {
    changedPaths: normalized,
    escalated,
    escalatedPaths,
    unmatchedPaths,
    reasons,
    matchedByDomain: Object.fromEntries(
      [...matchedByDomain.entries()].sort((a, b) => a[0].localeCompare(b[0])),
    ),
    plan,
  };
}

/** `cargo test` 出力から実行されたテスト総数を解析する（0 件実行の偽合格検出用）。 */
export function parseCargoTestPassedCount(output) {
  let totalPassed = 0;
  let resultLines = 0;
  const re = /test result:\s+(?:ok|FAILED)\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;/g;
  for (const m of output.matchAll(re)) {
    resultLines++;
    totalPassed += Number.parseInt(m[1], 10);
  }
  return { totalPassed, resultLines };
}

export function buildCargoArgs(step) {
  const args = ['test', '-p', step.package];
  if (step.libOnly) args.push('--lib');
  if (step.binsOnly) args.push('--bins');
  if (step.testTarget) args.push('--test', step.testTarget);
  if (step.filter) args.push('--', step.filter);
  return args;
}

function runStep(cmd, args, opts = {}) {
  const res = spawnSync(cmd, args, {
    cwd: opts.cwd ?? ROOT,
    encoding: 'utf8',
    stdio: ['inherit', 'pipe', 'pipe'],
    maxBuffer: 64 * 1024 * 1024,
  });
  if (res.stdout) process.stdout.write(res.stdout);
  if (res.stderr) process.stderr.write(res.stderr);
  return {
    status: res.status ?? 1,
    stdout: res.stdout ?? '',
    stderr: res.stderr ?? '',
    error: res.error,
  };
}

/**
 * Git から変更ファイル一覧を取得する。
 * `--base <ref>` 指定時も作業ツリーの未コミット差分（staged / unstaged / untracked）を必ず和集合で含める。
 */
export function resolveChangedPathsFromGit(baseRef, root = ROOT) {
  const paths = new Set();
  const statusOut = execFileSync('git', ['status', '--porcelain=v1', '-z', '-uall'], {
    cwd: root,
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  });
  for (const p of parseGitStatusPorcelainZ(statusOut)) {
    paths.add(p);
  }
  if (baseRef) {
    const mb = execFileSync('git', ['merge-base', '--', baseRef, 'HEAD'], {
      cwd: root,
      encoding: 'utf8',
    }).trim();
    const diffOut = execFileSync('git', ['diff', '--name-only', '-z', `${mb}..HEAD`], {
      cwd: root,
      encoding: 'utf8',
      maxBuffer: 32 * 1024 * 1024,
    });
    for (const p of diffOut.split('\0').filter(Boolean)) {
      paths.add(p);
    }
  }
  return [...paths].sort();
}

function formatPlanSummary(plan, extra = {}) {
  const lines = ['# verify:focus 実行計画'];
  if (extra.changedPaths) {
    lines.push(`変更ファイル: ${extra.changedPaths.length} 件`);
  }
  lines.push(`対象ドメイン: ${plan.domains.length > 0 ? plan.domains.join(', ') : '（なし）'}`);
  if (extra.escalated) {
    lines.push('判定: ESCALATE（フル /verify 必須）');
    for (const r of extra.reasons ?? []) lines.push(`  - ${r}`);
  }
  lines.push(`Rust ステップ (${plan.rust.length}):`);
  for (const r of plan.rust) {
    lines.push(`  - cargo ${buildCargoArgs(r).join(' ')}`);
  }
  if ((plan.cargoCheck?.length ?? 0) > 0) {
    lines.push(`Cargo 型検査: cargo check -p ${plan.cargoCheck.join(' -p ')} --tests`);
  }
  lines.push(
    `Vitest (${plan.vitest.length}): ${plan.vitest.length > 0 ? `pnpm exec vitest run ${plan.vitest.join(' ')}` : '（なし）'}`,
  );
  lines.push(
    `Swift: ${plan.swift ? 'swift test --package-path crates/kura-mac/swift' : '（なし）'}`,
  );
  lines.push(`追加検査: ${plan.checks.length > 0 ? plan.checks.join(', ') : '（なし）'}`);
  lines.push('※ 開発反復用の部分検証です。コミット前のフル /verify は省略できません。');
  return `${lines.join('\n')}\n`;
}

function executePlan(plan, root = ROOT) {
  for (const r of plan.rust) {
    const args = buildCargoArgs(r);
    console.log(`\n[verify:focus] cargo ${args.join(' ')}`);
    const res = runStep('cargo', args, { cwd: root });
    if (res.status !== 0) {
      return { ok: false, failedStep: `cargo ${args.join(' ')}` };
    }
    const { totalPassed, resultLines } = parseCargoTestPassedCount(`${res.stdout}\n${res.stderr}`);
    if (resultLines === 0 || totalPassed === 0) {
      console.error(
        `[verify:focus] エラー: フィルタ一致テストが 0 件でした（偽合格防止のため失敗扱い）: cargo ${args.join(' ')}`,
      );
      return { ok: false, failedStep: `cargo ${args.join(' ')} (0 tests matched)` };
    }
  }

  for (const pkg of plan.cargoCheck ?? []) {
    const args = ['check', '-p', pkg, '--tests'];
    console.log(`\n[verify:focus] cargo ${args.join(' ')}`);
    const res = runStep('cargo', args, { cwd: root });
    if (res.status !== 0) {
      return { ok: false, failedStep: `cargo ${args.join(' ')}` };
    }
  }

  if (plan.vitest.length > 0) {
    const args = ['exec', 'vitest', 'run', ...plan.vitest];
    console.log(`\n[verify:focus] pnpm ${args.join(' ')}`);
    const res = runStep('pnpm', args, { cwd: root });
    if (res.status !== 0) {
      return { ok: false, failedStep: `pnpm ${args.join(' ')}` };
    }
  }

  if (plan.swift) {
    const args = ['test', '--package-path', 'crates/kura-mac/swift'];
    console.log(`\n[verify:focus] swift ${args.join(' ')}`);
    const res = runStep('swift', args, { cwd: root });
    if (res.status !== 0) {
      return { ok: false, failedStep: `swift ${args.join(' ')}` };
    }
  }

  for (const check of plan.checks) {
    const args = ['run', check];
    console.log(`\n[verify:focus] pnpm ${args.join(' ')}`);
    const res = runStep('pnpm', args, { cwd: root });
    if (res.status !== 0) {
      return { ok: false, failedStep: `pnpm ${args.join(' ')}` };
    }
  }

  return { ok: true };
}

function main() {
  const raw = process.argv.slice(2);
  const args = raw[0] === '--' ? raw.slice(1) : raw;
  const map = loadFocusMap(ROOT);

  if (args.length === 0 || args.includes('--help') || args.includes('-h')) {
    console.log(
      '使い方:\n  node scripts/verify-focus.mjs [--focus] <domain...> [--dry-run] [--json]\n  node scripts/verify-focus.mjs --changed [--base <ref>] [--dry-run] [--json]\n  node scripts/verify-focus.mjs --list-domains',
    );
    return;
  }

  if (args.includes('--list-domains')) {
    for (const [name, spec] of Object.entries(map.domains).sort((a, b) =>
      a[0].localeCompare(b[0]),
    )) {
      console.log(`${name.padEnd(16)} ${spec.description}`);
    }
    return;
  }

  const dryRun = args.includes('--dry-run');
  const jsonOut = args.includes('--json');
  const changed = args.includes('--changed');
  let baseRef = null;
  const domains = [];

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '--dry-run' || a === '--json' || a === '--changed' || a === '--focus') continue;
    if (a === '--base') {
      baseRef = args[++i];
      if (!baseRef || baseRef.startsWith('-')) {
        console.error('--base には基準 ref（例: main）を指定してください');
        process.exit(1);
      }
      continue;
    }
    if (a.startsWith('-')) {
      console.error(`未知のオプションです: ${a}`);
      process.exit(1);
    }
    domains.push(a);
  }

  if (changed) {
    const paths = resolveChangedPathsFromGit(baseRef, ROOT);
    const result = planChangedVerification(paths, map);
    if (jsonOut) {
      console.log(JSON.stringify(result, null, 2));
      return;
    }
    process.stdout.write(formatPlanSummary(result.plan, result));
    if (dryRun) return;
    if (result.changedPaths.length === 0) {
      console.log('[verify:focus] 変更ファイルがありません。');
      return;
    }
    if (result.escalated) {
      console.error(
        '[verify:focus] 横断ハブまたは未登録パスの変更が含まれるため、フォーカス検証では完了できません。フル /verify を実行してください。',
      );
      process.exit(2);
    }
    const execRes = executePlan(result.plan, ROOT);
    if (!execRes.ok) process.exit(1);
    return;
  }

  if (domains.length === 0) {
    console.error('ドメイン名または --changed を指定してください');
    process.exit(1);
  }

  const plan = buildPlanForDomains(domains, map);
  if (jsonOut) {
    console.log(JSON.stringify(plan, null, 2));
    return;
  }
  process.stdout.write(formatPlanSummary(plan));
  if (dryRun) return;
  const execRes = executePlan(plan, ROOT);
  if (!execRes.ok) process.exit(1);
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
