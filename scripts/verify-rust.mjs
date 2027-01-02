/**
 * ゼロ依存・2 レーン隔離型の並列 Rust テストランナー（ADR-303）。
 *
 * `cargo test --workspace` は 39 本前後のテストバイナリを完全直列実行するため総時間が伸びる。
 * 本スクリプトは以下を保証した上でバイナリ単位の安全並列実行を行い、テスト抜け・不安定干渉を排除する：
 *
 * 1. `cargo metadata` + `cargo test --workspace --no-run --message-format=json` で全バイナリを
 *    `(packageId, targetKind, targetName)` 一意キーで収集し、各バイナリの `cwd` を当該パッケージの
 *    マニフェスト親ディレクトリへ設定（Cargo 互換）。
 * 2. 各バイナリに対し `--list --format terse` および `-- --ignored --list --format terse` で
 *    期待 runnable 件数・期待 ignored 件数を事前確定する（0 件バイナリも明示追跡）。
 * 3. `kura-core --lib` はタイミング上限付きテスト群（`tools::tests::`）を排他レーンへ分離し、
 *    本体（`--skip tools::tests::`）を並列レーンで実行して合算パリティを厳密検証する。
 * 4. 排他レーン（同時実行数 1）：全 4 本の `#[global_allocator]` バイナリ（`stream_held`・
 *    `series_heap`・`model_json_heap`・`eq_heap`）、`kura-devtools`（`bench_edit` 含む）、
 *    `svg_worker` 結合テスト、`kura-core --lib tools::tests::`、`kura-app --lib`。
 * 5. 各バイナリ終了後に `exitCode === 0 && failed === 0 && filteredOut === 0 && measured === 0`
 *    および `passed === expectedRunnable && ignored === expectedIgnored` をフェイルクローズ検証する。
 * 6. 最後に `cargo test --workspace --doc` を実行して doctest の網羅を保証する。
 *
 *   node scripts/verify-rust.mjs [--jobs 4] [--serial] [--skip-doc] [--json]
 */

import { execFileSync, spawn } from 'node:child_process';
import { mkdirSync, realpathSync } from 'node:fs';
import { availableParallelism } from 'node:os';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');

/** `#[global_allocator]` でヒープ計測するバイナリ（バイナリ内並列の `CUR` 相互減算も防ぐため `--test-threads 1`）。 */
export const HEAP_TARGET_NAMES = new Set([
  'stream_held',
  'series_heap',
  'model_json_heap',
  'eq_heap',
]);

/** 排他レーン（同時実行数 1）に割り当てるテストターゲット名。 */
export const EXCLUSIVE_TARGET_NAMES = new Set([...HEAP_TARGET_NAMES, 'bench_edit', 'svg_worker']);

/** 排他レーンに割り当てるパッケージ名（全バイナリを排他実行）。 */
export const EXCLUSIVE_PACKAGES = new Set(['kura-devtools', 'kura-app']);

/** LPT（Longest Processing Time first）近似優先度（重いバイナリを並列レーン先頭で起動）。 */
const PRIORITY_WEIGHTS = new Map([
  ['kura-core::lib', 100],
  ['kura-editor-runtime::lib', 90],
  ['kura-engine-tests::test::suite', 85],
  ['kura-mac::lib', 40],
  ['kura-engine::lib', 35],
]);

/** CLI 引数を厳密検証して解析する。 */
export function parseVerifyRustArgs(rawArgs) {
  const args = rawArgs[0] === '--' ? rawArgs.slice(1) : [...rawArgs];
  const cpus = Math.max(1, availableParallelism());
  let jobs = Math.min(2, cpus);
  let serial = false;
  let skipDoc = false;
  let jsonOut = false;
  let help = false;
  let checkBindingsFresh = false;
  const extraCargoArgs = [];

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '--serial') {
      serial = true;
    } else if (a === '--skip-doc') {
      skipDoc = true;
    } else if (a === '--json') {
      jsonOut = true;
    } else if (a === '--check-bindings-fresh') {
      checkBindingsFresh = true;
    } else if (a === '--help' || a === '-h') {
      help = true;
    } else if (a === '--jobs' || a === '-j') {
      const val = args[++i];
      if (!val || !/^\d+$/.test(val)) {
        throw new Error(`--jobs には 1 以上の整数を指定してください（受信: ${val ?? 'なし'}）`);
      }
      const n = Number.parseInt(val, 10);
      if (!Number.isSafeInteger(n) || n < 1) {
        throw new Error(`--jobs は 1 以上にしてください（受信: ${val}）`);
      }
      jobs = n;
    } else if (a === '--') {
      extraCargoArgs.push(...args.slice(i + 1));
      break;
    } else {
      throw new Error(`未知のオプションです: ${a}`);
    }
  }

  return { jobs, serial, skipDoc, jsonOut, help, checkBindingsFresh, extraCargoArgs };
}

/** `cargo metadata` JSON から `package_id -> { name, manifestDir }` マップを構築する。 */
export function buildPackageDirMap(metadataJson) {
  const map = new Map();
  for (const pkg of metadataJson?.packages ?? []) {
    if (typeof pkg.id === 'string' && typeof pkg.manifest_path === 'string') {
      map.set(pkg.id, {
        name: pkg.name ?? pkg.id,
        manifestDir: dirname(pkg.manifest_path),
      });
    }
  }
  return map;
}

const TESTABLE_TARGET_KINDS = new Set([
  'lib',
  'rlib',
  'dylib',
  'cdylib',
  'staticlib',
  'proc-macro',
  'bin',
  'test',
]);

/** `cargo metadata` からワークスペース全体でコンパイルされるべきテストターゲット一意キー集合を独立導出する。 */
export function extractExpectedTestTargetKeys(metadataJson) {
  const members = Array.isArray(metadataJson?.workspace_members)
    ? new Set(metadataJson.workspace_members)
    : null;
  const keys = new Set();
  for (const pkg of metadataJson?.packages ?? []) {
    if (typeof pkg.id !== 'string') continue;
    if (members && !members.has(pkg.id)) continue;
    for (const target of pkg.targets ?? []) {
      if (target?.test !== true) continue;
      const targetKind = Array.isArray(target.kind) ? target.kind[0] : null;
      if (!targetKind || !TESTABLE_TARGET_KINDS.has(targetKind)) continue;
      if (typeof target.name !== 'string' || !target.name) continue;
      keys.add(`${pkg.id}::${targetKind}::${target.name}`);
    }
  }
  return keys;
}

/** `cargo test --no-run --message-format=json-render-diagnostics` 出力からテストバイナリ一覧を抽出・一意化する。 */
export function parseCompiledTestBinaries(jsonlOutput, pkgMap) {
  const byKey = new Map();
  for (const line of jsonlOutput.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed || !trimmed.startsWith('{')) continue;
    let msg;
    try {
      msg = JSON.parse(trimmed);
    } catch (err) {
      throw new Error(
        `Cargo JSON 出力の解析に失敗しました: ${err.message} (line=${trimmed.slice(0, 120)})`,
        { cause: err },
      );
    }
    if (msg.reason !== 'compiler-artifact') continue;
    if (!msg.profile?.test || typeof msg.executable !== 'string' || !msg.executable) continue;
    const pkgInfo = pkgMap.get(msg.package_id);
    const pkgName = pkgInfo?.name ?? msg.target?.name ?? 'unknown';
    const cwd = pkgInfo?.manifestDir ?? ROOT;
    const targetKind = Array.isArray(msg.target?.kind) ? msg.target.kind[0] : 'unknown';
    const targetName = msg.target?.name ?? 'unknown';
    const srcPath = msg.target?.src_path ?? '';
    const key = `${msg.package_id}::${targetKind}::${targetName}`;
    byKey.set(key, {
      key,
      packageId: msg.package_id,
      packageName: pkgName,
      targetKind,
      targetName,
      srcPath,
      executable: msg.executable,
      cwd,
    });
  }
  return [...byKey.values()].sort((a, b) => a.key.localeCompare(b.key));
}

/** `cargo metadata` 由来の期待ターゲット集合と実コンパイル済みバイナリ集合の完全一致を検証する。 */
export function verifyCompiledTargetsComplete(expectedKeys, compiledBinaries) {
  const compiledSet = new Set(compiledBinaries.map((b) => b.key));
  const missing = [...expectedKeys].filter((k) => !compiledSet.has(k)).sort();
  return { ok: missing.length === 0, missing };
}

/** `libtest --list --format terse` の出力からテスト名配列（`: test` 末尾）を抽出する。 */
export function parseLibtestList(stdout) {
  const names = [];
  for (const line of stdout.split('\n')) {
    const m = /^(.+): test$/.exec(line.trim());
    if (m) names.push(m[1]);
  }
  return names;
}

/** `libtest` 実行出力からサマリー行を解析する（なければ null）。 */
export function parseLibtestSummary(output) {
  // 最後の `test result:` 行を採用（出力本文内の偶然一致を避ける）
  const matches = [
    ...output.matchAll(
      /^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out; finished in ([0-9.]+)s$/gm,
    ),
  ];
  if (matches.length === 0) return null;
  const m = matches[matches.length - 1];
  return {
    status: m[1],
    passed: Number.parseInt(m[2], 10),
    failed: Number.parseInt(m[3], 10),
    ignored: Number.parseInt(m[4], 10),
    measured: Number.parseInt(m[5], 10),
    filteredOut: Number.parseInt(m[6], 10),
    finishedSec: Number.parseFloat(m[7]),
  };
}

/** テストバイナリが排他レーンに属するか判定する。 */
export function isExclusiveBinary(bin) {
  if (EXCLUSIVE_PACKAGES.has(bin.packageName)) return true;
  if (EXCLUSIVE_TARGET_NAMES.has(bin.targetName)) return true;
  return false;
}

/**
 * バイナリ一覧と事前リスト結果から、並列レーン・排他レーンの実行タスク計画を生成する。
 * `kura-core --lib` に `tools::tests::` が存在する場合は、本体（並列レーン）と
 * `tools::tests::`（排他レーン）へ自動分割し、合算パリティ検証グループへ紐づける。
 */
export function buildExecutionPlan(listedBinaries) {
  const parallelTasks = [];
  const exclusiveTasks = [];

  for (const bin of listedBinaries) {
    const expectedRunnable = bin.allTests.length - bin.ignoredTests.length;
    const expectedIgnored = bin.ignoredTests.length;
    const isCoreLib = bin.packageName === 'kura-core' && bin.targetKind === 'lib';
    const hasToolsTests = isCoreLib && bin.allTests.some((t) => t.includes('tools::tests::'));

    if (hasToolsTests) {
      const toolsAll = bin.allTests.filter((t) => t.includes('tools::tests::'));
      const toolsIgnored = bin.ignoredTests.filter((t) => t.includes('tools::tests::'));
      const mainAll = bin.allTests.filter((t) => !t.includes('tools::tests::'));
      const mainIgnored = bin.ignoredTests.filter((t) => !t.includes('tools::tests::'));

      parallelTasks.push({
        id: `${bin.key}#main`,
        parityGroup: bin.key,
        bin,
        lane: 'parallel',
        args: ['--skip', 'tools::tests::'],
        expectedRunnable: mainAll.length - mainIgnored.length,
        expectedIgnored: mainIgnored.length,
        expectedFilteredOut: toolsAll.length,
        weight: PRIORITY_WEIGHTS.get('kura-core::lib') ?? 100,
      });
      exclusiveTasks.push({
        id: `${bin.key}#tools`,
        parityGroup: bin.key,
        bin,
        lane: 'exclusive',
        args: ['tools::tests::'],
        expectedRunnable: toolsAll.length - toolsIgnored.length,
        expectedIgnored: toolsIgnored.length,
        expectedFilteredOut: mainAll.length,
        weight: 50,
      });
      continue;
    }

    const lane = isExclusiveBinary(bin) ? 'exclusive' : 'parallel';
    const weightKey =
      bin.targetKind === 'lib'
        ? `${bin.packageName}::lib`
        : `${bin.packageName}::${bin.targetKind}::${bin.targetName}`;
    const task = {
      id: bin.key,
      parityGroup: bin.key,
      bin,
      lane,
      args: [],
      expectedRunnable,
      expectedIgnored,
      expectedFilteredOut: 0,
      weight: PRIORITY_WEIGHTS.get(weightKey) ?? Math.min(30, Math.ceil(bin.allTests.length / 20)),
    };
    if (lane === 'exclusive') exclusiveTasks.push(task);
    else parallelTasks.push(task);
  }

  parallelTasks.sort((a, b) => b.weight - a.weight || a.id.localeCompare(b.id));
  exclusiveTasks.sort((a, b) => b.weight - a.weight || a.id.localeCompare(b.id));
  return { parallelTasks, exclusiveTasks };
}

/** 1 タスクの実行結果と期待件数の厳密パリティを検証し、違反理由配列を返す。 */
export function verifyTaskParity(task, result) {
  const errors = [];
  if (result.exitCode !== 0) {
    errors.push(`${task.id}: 終了コード異常 (exit=${result.exitCode}, signal=${result.signal})`);
  }
  if (!result.summary) {
    errors.push(`${task.id}: libtest サマリー行が見つかりません`);
    return errors;
  }
  const s = result.summary;
  if (s.status !== 'ok' || s.failed !== 0) {
    errors.push(`${task.id}: テスト失敗あり (status=${s.status}, failed=${s.failed})`);
  }
  if (s.measured !== 0) {
    errors.push(`${task.id}: 想定外の benchmark 計測 (measured=${s.measured})`);
  }
  if (s.filteredOut !== task.expectedFilteredOut) {
    errors.push(
      `${task.id}: filteredOut 不一致 (実際=${s.filteredOut}, 期待=${task.expectedFilteredOut})`,
    );
  }
  if (s.passed !== task.expectedRunnable) {
    errors.push(`${task.id}: passed 件数不一致 (実際=${s.passed}, 期待=${task.expectedRunnable})`);
  }
  if (s.ignored !== task.expectedIgnored) {
    errors.push(`${task.id}: ignored 件数不一致 (実際=${s.ignored}, 期待=${task.expectedIgnored})`);
  }
  return errors;
}

/** 全体結果のパリティ検証（分割バイナリの合算一致＋総件数一致）。 */
export function verifyWorkspaceParity(listedBinaries, taskResults) {
  const errors = [];
  for (const { task, result } of taskResults) {
    errors.push(...verifyTaskParity(task, result));
  }

  // パリティグループごとの合算検証（kura-core --lib の 2 分割など）
  const grouped = new Map();
  for (const { task, result } of taskResults) {
    const g = grouped.get(task.parityGroup) ?? { passed: 0, ignored: 0 };
    if (result.summary) {
      g.passed += result.summary.passed;
      g.ignored += result.summary.ignored;
    }
    grouped.set(task.parityGroup, g);
  }

  let totalExpectedRunnable = 0;
  let totalExpectedIgnored = 0;
  let totalPassed = 0;
  let totalIgnored = 0;

  for (const bin of listedBinaries) {
    const expRun = bin.allTests.length - bin.ignoredTests.length;
    const expIgn = bin.ignoredTests.length;
    totalExpectedRunnable += expRun;
    totalExpectedIgnored += expIgn;
    const actual = grouped.get(bin.key);
    if (!actual) {
      errors.push(`${bin.key}: 実行結果が欠落しています`);
      continue;
    }
    totalPassed += actual.passed;
    totalIgnored += actual.ignored;
    if (actual.passed !== expRun || actual.ignored !== expIgn) {
      errors.push(
        `${bin.key}: 合算パリティ不一致 (passed=${actual.passed}/${expRun}, ignored=${actual.ignored}/${expIgn})`,
      );
    }
  }

  return {
    ok: errors.length === 0,
    errors,
    totals: {
      binaries: listedBinaries.length,
      expectedRunnable: totalExpectedRunnable,
      expectedIgnored: totalExpectedIgnored,
      passed: totalPassed,
      ignored: totalIgnored,
    },
  };
}

function listBinaryTests(bin) {
  const allOut = execFileSync(bin.executable, ['--list', '--format', 'terse'], {
    cwd: bin.cwd,
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
  });
  const ignoredOut = execFileSync(bin.executable, ['--ignored', '--list', '--format', 'terse'], {
    cwd: bin.cwd,
    encoding: 'utf8',
    maxBuffer: 16 * 1024 * 1024,
  });
  return {
    ...bin,
    allTests: parseLibtestList(allOut),
    ignoredTests: parseLibtestList(ignoredOut),
  };
}

const activeChildren = new Set();

function trackChild(child) {
  activeChildren.add(child);
  const cleanup = () => activeChildren.delete(child);
  child.once('close', cleanup);
  child.once('error', cleanup);
  return child;
}

function installSignalHandlers() {
  const shutdown = (sig, exitCode) => {
    for (const child of activeChildren) {
      try {
        child.kill('SIGTERM');
      } catch {
        // ignore
      }
    }
    console.error(`[verify:rust] ${sig} を受信したため実行中のテストプロセスを終了しました`);
    process.exit(exitCode);
  };
  process.once('SIGINT', () => shutdown('SIGINT', 130));
  process.once('SIGTERM', () => shutdown('SIGTERM', 143));
}

function runSingleTask(task, { testThreads, env }) {
  return new Promise((resolveTask) => {
    const started = Date.now();
    const args = [...task.args];
    if (testThreads != null) {
      args.push('--test-threads', String(testThreads));
    }
    const child = trackChild(
      spawn(task.bin.executable, args, {
        cwd: task.bin.cwd,
        env,
        stdio: ['ignore', 'pipe', 'pipe'],
      }),
    );
    let stdout = '';
    let stderr = '';
    let settled = false;
    const finish = (payload) => {
      if (settled) return;
      settled = true;
      resolveTask(payload);
    };
    child.stdout.on('data', (d) => {
      stdout += d.toString('utf8');
    });
    child.stderr.on('data', (d) => {
      stderr += d.toString('utf8');
    });
    child.on('error', (err) => {
      finish({
        task,
        result: {
          exitCode: -1,
          signal: null,
          durationMs: Date.now() - started,
          stdout,
          stderr: `${stderr}\n${err.message}`,
          summary: null,
        },
      });
    });
    child.on('close', (code, signal) => {
      finish({
        task,
        result: {
          exitCode: code ?? (signal ? 128 : -1),
          signal: signal ?? null,
          durationMs: Date.now() - started,
          stdout,
          stderr,
          summary: parseLibtestSummary(`${stdout}\n${stderr}`),
        },
      });
    });
  });
}

/** 並列レーンの実効同時実行数とバイナリ当たりスレッド数を論理コア上限内で決定する。 */
export function computeParallelAllocation(requestedJobs, cpus) {
  const safeCpus = Math.max(1, cpus);
  const effectiveJobs = Math.min(Math.max(1, requestedJobs), safeCpus);
  const parallelThreadsPerBin = Math.max(1, Math.floor(safeCpus / effectiveJobs));
  return { effectiveJobs, parallelThreadsPerBin };
}

async function runPool(tasks, concurrency, runner) {
  const results = [];
  let nextIdx = 0;
  const worker = async () => {
    while (nextIdx < tasks.length) {
      const idx = nextIdx++;
      results[idx] = await runner(tasks[idx]);
    }
  };
  const workers = Array.from({ length: Math.min(concurrency, tasks.length) }, () => worker());
  await Promise.all(workers);
  return results;
}

/** `scripts/check-test-budgets.mjs` の `parseCargoTestTimings` と完全互換なパッケージ相対 `Running` 行を生成する。 */
export function formatRunningHeader(task) {
  const baseDir = task.bin.cwd || ROOT;
  let relSrc = task.bin.srcPath;
  if (task.bin.srcPath) {
    const rel = relative(baseDir, task.bin.srcPath).split(sep).join('/');
    if (rel && !rel.startsWith('..')) {
      relSrc = rel;
    } else if (task.bin.srcPath.startsWith(`${ROOT}/`)) {
      relSrc = task.bin.srcPath.slice(ROOT.length + 1);
    }
  }
  const kindLabel =
    task.bin.targetKind === 'lib' || task.bin.targetKind === 'bin' ? `unittests ${relSrc}` : relSrc;
  const suffix = task.args.length > 0 ? ` [${task.args.join(' ')}]` : '';
  return `=== PKG: ${task.bin.packageName} ===\n     Running ${kindLabel} (${task.bin.executable})${suffix}`;
}

async function main() {
  let opts;
  try {
    opts = parseVerifyRustArgs(process.argv.slice(2));
  } catch (err) {
    console.error(`[verify:rust] 引数エラー: ${err.message}`);
    process.exit(1);
  }
  if (opts.help) {
    console.log(
      '使い方: node scripts/verify-rust.mjs [--jobs N] [--serial] [--skip-doc] [--check-bindings-fresh] [--json]',
    );
    return;
  }

  installSignalHandlers();

  const runEnv = {
    ...process.env,
    ...(opts.checkBindingsFresh ? { KURA_CHECK_BINDINGS_FRESH: '1' } : {}),
  };

  if (opts.serial) {
    const child = trackChild(
      spawn('cargo', ['test', '--workspace', ...opts.extraCargoArgs], {
        cwd: ROOT,
        env: runEnv,
        stdio: 'inherit',
      }),
    );
    const code = await new Promise((r) => {
      let done = false;
      const finish = (c) => {
        if (done) return;
        done = true;
        r(c);
      };
      child.on('error', (err) => {
        console.error(`[verify:rust] cargo 起動に失敗しました: ${err.message}`);
        finish(1);
      });
      child.on('close', (c) => finish(c ?? 1));
    });
    process.exit(code);
  }

  const totalStarted = Date.now();
  mkdirSync(join(ROOT, 'target/tmp'), { recursive: true });

  // 1. パッケージ情報と期待テストターゲット集合を独立取得
  const metadataRaw = execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], {
    cwd: ROOT,
    env: runEnv,
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  });
  const metadataJson = JSON.parse(metadataRaw);
  const pkgMap = buildPackageDirMap(metadataJson);
  const expectedTargetKeys = extractExpectedTestTargetKeys(metadataJson);

  // 2. 全テストバイナリをコンパイル（--no-run・診断を stderr へ人間可読出力）
  const compileStarted = Date.now();
  let buildOut;
  try {
    buildOut = execFileSync(
      'cargo',
      [
        'test',
        '--workspace',
        '--no-run',
        '--message-format=json-render-diagnostics',
        ...opts.extraCargoArgs,
      ],
      {
        cwd: ROOT,
        env: runEnv,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'inherit'],
        maxBuffer: 64 * 1024 * 1024,
      },
    );
  } catch (err) {
    process.exit(typeof err.status === 'number' && err.status !== 0 ? err.status : 1);
  }
  const compileMs = Date.now() - compileStarted;
  let binaries;
  try {
    binaries = parseCompiledTestBinaries(buildOut, pkgMap);
  } catch (err) {
    console.error(`[verify:rust] ${err.message}`);
    process.exit(1);
  }
  if (binaries.length === 0) {
    console.error('[verify:rust] コンパイル済みテストバイナリが 0 件でした');
    process.exit(1);
  }
  if (opts.extraCargoArgs.length === 0) {
    const completeness = verifyCompiledTargetsComplete(expectedTargetKeys, binaries);
    if (!completeness.ok) {
      console.error(
        `[verify:rust] cargo metadata 上のテストターゲットがコンパイル結果から欠落しています:\n  ${completeness.missing.join('\n  ')}`,
      );
      process.exit(1);
    }
  }

  // 3. 全バイナリの事前リスト取得（runnable / ignored 期待件数を確定）
  const listedBinaries = binaries.map(listBinaryTests);
  const { parallelTasks, exclusiveTasks } = buildExecutionPlan(listedBinaries);

  const cpus = Math.max(1, availableParallelism());
  // 総スレッド数が論理コア数を超えないよう上限を強制（CPU 枯渇による autosave デバウンス等の干渉を防止）
  const { effectiveJobs, parallelThreadsPerBin } = computeParallelAllocation(opts.jobs, cpus);

  // 4. 並列レーン実行（完了したバイナリごとに非インターリーブで即時ログ出力）
  const parallelStarted = Date.now();
  const emitTaskLog = ({ task, result }) => {
    if (opts.jsonOut) return;
    const lines = [formatRunningHeader(task)];
    if (result.summary) {
      const s = result.summary;
      lines.push(
        `test result: ${s.status}. ${s.passed} passed; ${s.failed} failed; ${s.ignored} ignored; ${s.measured} measured; ${s.filteredOut} filtered out; finished in ${s.finishedSec.toFixed(2)}s`,
      );
    }
    console.log(lines.join('\n'));
    if (result.exitCode !== 0 || (result.summary && result.summary.failed > 0)) {
      if (result.stdout.trim()) console.error(result.stdout);
      if (result.stderr.trim()) console.error(result.stderr);
    }
  };
  const parallelResults = await runPool(parallelTasks, effectiveJobs, async (task) => {
    const item = await runSingleTask(task, { testThreads: parallelThreadsPerBin, env: runEnv });
    emitTaskLog(item);
    return item;
  });
  const parallelMs = Date.now() - parallelStarted;

  // 5. 排他レーン実行（同時実行数 1・他ジョブ干渉ゼロ。ヒープ計測バイナリは内部も `--test-threads 1`）
  const exclusiveStarted = Date.now();
  const exclusiveResults = [];
  for (const task of exclusiveTasks) {
    const testThreads = HEAP_TARGET_NAMES.has(task.bin.targetName) ? 1 : null;
    const item = await runSingleTask(task, { testThreads, env: runEnv });
    emitTaskLog(item);
    exclusiveResults.push(item);
  }
  const exclusiveMs = Date.now() - exclusiveStarted;

  const allResults = [...parallelResults, ...exclusiveResults];

  // 7. 厳密パリティ検査
  const parity = verifyWorkspaceParity(listedBinaries, allResults);

  // 8. Doctest 段（--json 時も stdout/stderr を確実にドレインしてパイプデッドロックを防ぐ）
  let docExitCode = 0;
  let docMs = 0;
  let docStdout = '';
  let docStderr = '';
  let docStatus = opts.skipDoc ? 'skipped' : 'not-run';
  if (!opts.skipDoc && parity.ok) {
    const docStarted = Date.now();
    const docChild = trackChild(
      spawn('cargo', ['test', '--workspace', '--doc', ...opts.extraCargoArgs], {
        cwd: ROOT,
        env: runEnv,
        stdio: opts.jsonOut ? ['ignore', 'pipe', 'pipe'] : 'inherit',
      }),
    );
    if (opts.jsonOut) {
      docChild.stdout.on('data', (d) => {
        docStdout += d.toString('utf8');
      });
      docChild.stderr.on('data', (d) => {
        docStderr += d.toString('utf8');
      });
    }
    docExitCode = await new Promise((r) => {
      let done = false;
      const finish = (c) => {
        if (done) return;
        done = true;
        r(c);
      };
      docChild.on('error', (err) => {
        docStderr += `\n${err.message}`;
        finish(1);
      });
      docChild.on('close', (c) => finish(c ?? 1));
    });
    docMs = Date.now() - docStarted;
    docStatus = docExitCode === 0 ? 'ok' : 'FAILED';
  }

  const totalMs = Date.now() - totalStarted;
  const ok = parity.ok && (docStatus === 'ok' || docStatus === 'skipped');

  if (opts.jsonOut) {
    console.log(
      JSON.stringify(
        {
          ok,
          jobs: effectiveJobs,
          parallelThreadsPerBin,
          compileMs,
          parallelMs,
          exclusiveMs,
          docMs,
          totalMs,
          totals: parity.totals,
          errors: parity.errors,
          docStatus,
          docExitCode,
          ...(docExitCode !== 0 ? { docStdout, docStderr } : {}),
          tasks: allResults.map(({ task, result }) => ({
            id: task.id,
            lane: task.lane,
            packageName: task.bin.packageName,
            targetName: task.bin.targetName,
            durationMs: result.durationMs,
            exitCode: result.exitCode,
            summary: result.summary,
          })),
        },
        null,
        2,
      ),
    );
  } else {
    console.log(
      `[verify:rust] ${ok ? 'OK' : 'NG'}: binaries=${parity.totals.binaries}, passed=${parity.totals.passed}/${parity.totals.expectedRunnable}, ignored=${parity.totals.ignored}/${parity.totals.expectedIgnored}, doc=${docStatus} (compile=${(compileMs / 1000).toFixed(1)}s, parallel=${(parallelMs / 1000).toFixed(1)}s, exclusive=${(exclusiveMs / 1000).toFixed(1)}s, doc=${(docMs / 1000).toFixed(1)}s, total=${(totalMs / 1000).toFixed(1)}s)`,
    );
    if (!parity.ok) {
      for (const e of parity.errors) console.error(`  [parity] ${e}`);
    }
  }

  process.exit(ok ? 0 : 1);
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
