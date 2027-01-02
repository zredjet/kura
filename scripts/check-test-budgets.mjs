/**
 * アドバイザリ・テスト時間予算レポータ（`SPEC-DEV-005`・ADR-298）。
 *
 * 安定版 Rust 1.99 の `libtest` 出力（ANSI カラー付き含む）・Vitest 出力・Swift `swift test` 出力から
 * 実測時間を抽出し、`scripts/test-budgets.json` と比較してアドバイザリ報告を出力する。
 *
 *   node scripts/check-test-budgets.mjs --rust-log /tmp/rust.log --vitest-log /tmp/front.log --swift-log /tmp/swift.log
 */

import { readFileSync, realpathSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const DEFAULT_BUDGETS_PATH = join(ROOT, 'scripts/test-budgets.json');

// eslint-disable-next-line no-control-regex
const ANSI_CSI_RE = /\x1b\[[0-9;]*[A-Za-z]/g;

export function stripAnsi(text) {
  return text.replace(ANSI_CSI_RE, '');
}

/**
 * `cargo test` ログからバイナリ／スイート単位の純実行時間（秒）を集計する。
 * `svg_worker`（3 クレート共存）や `ml_worker`（2 クレート共存）は直前のパッケージ文脈
 * （`Running unittests` または明示ヘッダ `=== PKG: <name> ===`）で一意に解決し、
 * `Doc-tests` や各 `test result:` の直後でバケットをリセットして誤加算を防ぐ。
 */
export function parseCargoTestTimings(log) {
  const clean = stripAnsi(log);
  const totals = {};
  let current = null;
  let activePackage = null;

  const bucketOf = (runningLine) => {
    if (runningLine.includes('kura_engine-') && runningLine.includes('unittests src/lib.rs')) {
      activePackage = 'kura-engine';
      return 'kura-engine::lib';
    }
    if (runningLine.includes('kura_test_support-')) {
      activePackage = 'kura-test-support';
      return 'kura-test-support::lib';
    }
    if (runningLine.includes('kura_engine_tests-')) {
      activePackage = 'kura-engine-tests';
      return null;
    }
    if (/tests\/(golden|codec_golden|analysis_golden|model_golden|replay)\.rs/.test(runningLine)) {
      activePackage = 'kura-engine-tests';
      return 'kura-engine-tests::goldens';
    }
    if (/tests\/(series_heap|eq_heap|stream_held|model_json_heap)\.rs/.test(runningLine)) {
      activePackage = 'kura-engine-tests';
      return 'kura-engine-tests::heaps';
    }
    if (runningLine.includes('tests/suite.rs')) {
      activePackage = 'kura-engine-tests';
      return 'kura-engine-tests::suite';
    }
    if (runningLine.includes('kura_edit_contract-')) {
      activePackage = 'kura-edit-contract';
      return 'kura-edit-contract';
    }
    if (runningLine.includes('kura_core_test_support-')) {
      activePackage = 'kura-core-test-support';
      return 'kura-core-test-support';
    }
    if (
      runningLine.includes('kura_editor_runtime-') ||
      runningLine.includes('tests/batch_editor.rs') ||
      runningLine.includes('tests/batch_mask_editor.rs') ||
      runningLine.includes('tests/batch_ml_editor.rs') ||
      runningLine.includes('tests/save_stream_editor.rs')
    ) {
      activePackage = 'kura-editor-runtime';
      return 'kura-editor-runtime';
    }
    if (
      runningLine.includes('kura_core-') ||
      runningLine.includes('pcm_vectors-') ||
      runningLine.includes('spawn_lock-') ||
      runningLine.includes('kura_ml_worker-') ||
      runningLine.includes('kura_svg_worker-')
    ) {
      activePackage = 'kura-core';
      return 'kura-core';
    }
    if (runningLine.includes('kura_devtools-') || runningLine.includes('bench_edit-')) {
      activePackage = 'kura-devtools';
      return 'kura-devtools';
    }
    if (runningLine.includes('kura_mac-')) {
      activePackage = 'kura-mac';
      return 'kura-mac';
    }
    if (runningLine.includes('kura_app_lib-') || runningLine.includes('kura_app-')) {
      activePackage = 'kura-app';
      return 'kura-app';
    }
    // 複数クレートに同名バイナリが存在する結合テスト（svg_worker / ml_worker）は直前のパッケージ文脈で帰属
    if (runningLine.includes('svg_worker-') || runningLine.includes('ml_worker-')) {
      if (
        activePackage === 'kura-core' ||
        activePackage === 'kura-devtools' ||
        activePackage === 'kura-app'
      ) {
        return activePackage;
      }
    }
    return null;
  };

  for (const line of clean.split(/\r?\n/)) {
    const pkgHint = /^===\s*PKG:\s*([a-z0-9_-]+)\s*===$/.exec(line.trim());
    if (pkgHint) {
      activePackage = pkgHint[1];
      current = null;
      continue;
    }
    if (/^\s*Doc-tests\s+/.test(line)) {
      current = null;
      continue;
    }
    const runMatch = /^\s*Running\s+(.+)$/.exec(line);
    if (runMatch) {
      current = bucketOf(runMatch[1]);
      continue;
    }
    const resMatch = /^test result:\s+\w+\..*finished in\s+([0-9.]+)s/.exec(line);
    if (resMatch) {
      if (current) {
        const sec = Number.parseFloat(resMatch[1]);
        if (Number.isFinite(sec)) {
          totals[current] = Number(((totals[current] ?? 0) + sec).toFixed(2));
        }
      }
      current = null;
    }
  }
  return totals;
}

/** Vitest 実行ログ（ANSI カラー・ms/s 両対応）から最終 Duration（秒）を抽出する。 */
export function parseVitestDuration(log) {
  const clean = stripAnsi(log);
  const matches = [...clean.matchAll(/Duration\s+([0-9.]+)(ms|s)\b/g)];
  if (matches.length === 0) return null;
  const last = matches[matches.length - 1];
  const value = Number.parseFloat(last[1]);
  if (!Number.isFinite(value)) return null;
  return last[2] === 'ms' ? Number((value / 1000).toFixed(3)) : value;
}

/** `swift test` ログから集計スイート（`KuraMacTests.xctest` / `All tests`）の実行時間（秒）を抽出する。 */
export function parseSwiftTestDuration(log) {
  const clean = stripAnsi(log);
  const suiteMatch =
    /Test Suite '(?:KuraMacTests\.xctest|All tests)' (?:passed|failed)[^\n]*\n[^\n]*Executed\s+\d+\s+tests?[^\n]*?\bin\s+([0-9.]+)(?:\s*\([0-9.]+\))?\s+seconds/.exec(
      clean,
    );
  if (!suiteMatch) return null;
  const sec = Number.parseFloat(suiteMatch[1]);
  return Number.isFinite(sec) ? sec : null;
}

/** 実測値と予算 JSON を突き合わせ、行ごとの比較結果と警告一覧を返す。 */
export function evaluateBudgets(budgetsDoc, profileName, observed) {
  const profile = budgetsDoc?.profiles?.[profileName];
  if (!profile) {
    throw new Error(`未定義のプロファイルです: ${profileName}`);
  }
  const rows = [];
  const warnings = [];

  const checkSection = (sectionName, sectionBudgets, sectionObs) => {
    for (const [key, spec] of Object.entries(sectionBudgets ?? {})) {
      const actual = sectionObs?.[key];
      if (actual == null) continue;
      const ratio = spec.baselineSec > 0 ? actual / spec.baselineSec : 1;
      const status = actual > spec.warnSec ? 'WARN' : 'OK';
      const row = {
        section: sectionName,
        target: key,
        baselineSec: spec.baselineSec,
        warnSec: spec.warnSec,
        actualSec: Number(actual.toFixed(2)),
        ratio: Number(ratio.toFixed(2)),
        status,
      };
      rows.push(row);
      if (status === 'WARN') {
        warnings.push(
          `[ADVISORY] ${sectionName}/${key}: ${row.actualSec}s > 警告閾値 ${spec.warnSec}s（基準 ${spec.baselineSec}s の ${row.ratio}x）`,
        );
      }
    }
  };

  checkSection('rust', profile.rust, observed.rust);
  checkSection('frontend', profile.frontend, observed.frontend);
  checkSection('swift', profile.swift, observed.swift);

  return { rows, warnings };
}

export function formatBudgetReport(rows, warnings) {
  const lines = [
    '| 区分 | 対象 | 基準 (s) | 警告閾値 (s) | 実測 (s) | 比率 | 判定 |',
    '|---|---|---:|---:|---:|---:|---|',
  ];
  for (const r of rows) {
    lines.push(
      `| ${r.section} | ${r.target} | ${r.baselineSec.toFixed(2)} | ${r.warnSec.toFixed(2)} | ${r.actualSec.toFixed(2)} | ${r.ratio.toFixed(2)}x | ${r.status} |`,
    );
  }
  if (warnings.length > 0) {
    lines.push('', ...warnings);
  }
  return lines.join('\n');
}

function getArg(args, name) {
  const idx = args.indexOf(name);
  return idx >= 0 ? args[idx + 1] : null;
}

function main() {
  const args = process.argv.slice(2);
  const profile = getArg(args, '--profile') ?? 'mac-apple-silicon-opt2';
  const strict = args.includes('--strict');
  const rustLogPath = getArg(args, '--rust-log');
  const vitestLogPath = getArg(args, '--vitest-log');
  const swiftLogPath = getArg(args, '--swift-log');
  const budgetsPath = getArg(args, '--budgets') ?? DEFAULT_BUDGETS_PATH;

  if (!rustLogPath && !vitestLogPath && !swiftLogPath) {
    console.log(
      'テスト時間予算（アドバイザリ）: 比較対象のログを指定してください（--rust-log / --vitest-log / --swift-log）',
    );
    return;
  }

  const budgetsDoc = JSON.parse(readFileSync(budgetsPath, 'utf8'));
  const observed = { rust: {}, frontend: {}, swift: {} };
  const parseWarnings = [];

  if (rustLogPath) {
    observed.rust = parseCargoTestTimings(readFileSync(rustLogPath, 'utf8'));
    if (Object.keys(observed.rust).length === 0) {
      parseWarnings.push(`[ADVISORY] rust ログから計測行を抽出できませんでした: ${rustLogPath}`);
    }
  }
  if (vitestLogPath) {
    const dur = parseVitestDuration(readFileSync(vitestLogPath, 'utf8'));
    if (dur != null) observed.frontend.vitest = dur;
    else
      parseWarnings.push(
        `[ADVISORY] vitest ログから Duration を抽出できませんでした: ${vitestLogPath}`,
      );
  }
  if (swiftLogPath) {
    const dur = parseSwiftTestDuration(readFileSync(swiftLogPath, 'utf8'));
    if (dur != null) observed.swift.KuraMacTests = dur;
    else
      parseWarnings.push(
        `[ADVISORY] swift ログから集計時間を抽出できませんでした: ${swiftLogPath}`,
      );
  }

  const { rows, warnings } = evaluateBudgets(budgetsDoc, profile, observed);
  const allWarnings = [...warnings, ...parseWarnings];
  if (rows.length > 0) {
    console.log(formatBudgetReport(rows, allWarnings));
  } else {
    for (const w of allWarnings) console.error(w);
  }
  if (strict && allWarnings.length > 0) {
    process.exit(1);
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
