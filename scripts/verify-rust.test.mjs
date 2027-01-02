import { describe, expect, it } from 'vitest';

import { parseCargoTestTimings } from './check-test-budgets.mjs';
import {
  HEAP_TARGET_NAMES,
  buildExecutionPlan,
  buildPackageDirMap,
  computeParallelAllocation,
  extractExpectedTestTargetKeys,
  formatRunningHeader,
  isExclusiveBinary,
  parseCompiledTestBinaries,
  parseLibtestList,
  parseLibtestSummary,
  parseVerifyRustArgs,
  verifyCompiledTargetsComplete,
  verifyTaskParity,
  verifyWorkspaceParity,
} from './verify-rust.mjs';

describe('verify-rust', () => {
  it('CLI 引数を厳密に解析し不正値を拒否する', () => {
    expect(parseVerifyRustArgs(['--jobs', '3', '--skip-doc', '--json'])).toMatchObject({
      jobs: 3,
      serial: false,
      skipDoc: true,
      jsonOut: true,
      checkBindingsFresh: false,
    });
    expect(parseVerifyRustArgs(['--serial', '--check-bindings-fresh'])).toMatchObject({
      serial: true,
      checkBindingsFresh: true,
    });
    expect(() => parseVerifyRustArgs(['--jobs', '0'])).toThrow(/--jobs/);
    expect(() => parseVerifyRustArgs(['--jobs', 'abc'])).toThrow(/--jobs/);
    expect(() => parseVerifyRustArgs(['--unknown'])).toThrow(/未知/);
  });

  it('cargo metadata と --message-format=json からパッケージ修飾済みバイナリ一覧を一意抽出する', () => {
    const pkgMap = buildPackageDirMap({
      packages: [
        { id: 'pkg-core', name: 'kura-core', manifest_path: '/repo/crates/kura-core/Cargo.toml' },
        {
          id: 'pkg-dev',
          name: 'kura-devtools',
          manifest_path: '/repo/crates/kura-devtools/Cargo.toml',
        },
      ],
    });
    const jsonl = [
      JSON.stringify({
        reason: 'compiler-artifact',
        package_id: 'pkg-core',
        profile: { test: true },
        target: {
          kind: ['test'],
          name: 'svg_worker',
          src_path: '/repo/crates/kura-core/tests/svg_worker.rs',
        },
        executable: '/repo/target/debug/deps/svg_worker-1111',
      }),
      JSON.stringify({
        reason: 'compiler-artifact',
        package_id: 'pkg-dev',
        profile: { test: true },
        target: {
          kind: ['test'],
          name: 'svg_worker',
          src_path: '/repo/crates/kura-devtools/tests/svg_worker.rs',
        },
        executable: '/repo/target/debug/deps/svg_worker-2222',
      }),
      JSON.stringify({
        reason: 'compiler-artifact',
        package_id: 'pkg-core',
        profile: { test: false },
        target: { kind: ['lib'], name: 'kura_core', src_path: '/repo/crates/kura-core/src/lib.rs' },
        executable: null,
      }),
    ].join('\n');

    const bins = parseCompiledTestBinaries(jsonl, pkgMap);
    expect(bins).toHaveLength(2);
    expect(bins.map((b) => `${b.packageName}::${b.targetName}::${b.cwd}`)).toEqual([
      'kura-core::svg_worker::/repo/crates/kura-core',
      'kura-devtools::svg_worker::/repo/crates/kura-devtools',
    ]);
  });

  it('全 4 本の global_allocator バイナリ・bench_edit・svg_worker・kura-app・tools::tests を排他レーンへ隔離する', () => {
    for (const name of ['stream_held', 'series_heap', 'model_json_heap', 'eq_heap']) {
      expect(HEAP_TARGET_NAMES.has(name)).toBe(true);
    }
    for (const name of [
      'stream_held',
      'series_heap',
      'model_json_heap',
      'eq_heap',
      'bench_edit',
      'svg_worker',
    ]) {
      expect(
        isExclusiveBinary({
          packageName: 'kura-engine-tests',
          targetKind: 'test',
          targetName: name,
        }),
      ).toBe(true);
    }
    expect(
      isExclusiveBinary({ packageName: 'kura-app', targetKind: 'lib', targetName: 'kura_app' }),
    ).toBe(true);
    expect(
      isExclusiveBinary({
        packageName: 'kura-editor-runtime',
        targetKind: 'lib',
        targetName: 'kura_editor_runtime',
      }),
    ).toBe(false);

    const listed = [
      {
        key: 'core::lib::kura_core',
        packageName: 'kura-core',
        targetKind: 'lib',
        targetName: 'kura_core',
        allTests: ['db::t1', 'tools::tests::a', 'tools::tests::b', 'capture::ign'],
        ignoredTests: ['capture::ign'],
      },
      {
        key: 'tests::test::eq_heap',
        packageName: 'kura-engine-tests',
        targetKind: 'test',
        targetName: 'eq_heap',
        allTests: ['heap_check'],
        ignoredTests: [],
      },
    ];
    const plan = buildExecutionPlan(listed);
    expect(plan.parallelTasks.map((t) => t.id)).toEqual(['core::lib::kura_core#main']);
    expect(plan.parallelTasks[0]).toMatchObject({
      args: ['--skip', 'tools::tests::'],
      expectedRunnable: 1,
      expectedIgnored: 1,
      expectedFilteredOut: 2,
    });
    expect(plan.exclusiveTasks.map((t) => t.id)).toEqual([
      'core::lib::kura_core#tools',
      'tests::test::eq_heap',
    ]);
    expect(plan.exclusiveTasks[0]).toMatchObject({
      args: ['tools::tests::'],
      expectedRunnable: 2,
      expectedIgnored: 0,
      expectedFilteredOut: 2,
    });
  });

  it('libtest --list とサマリー行を解析し、新規 ignored 変化や欠落を厳密パリティ違反として検知する', () => {
    const names = parseLibtestList('a::t1: test\nb::t2: test\n2 tests, 0 benchmarks\n');
    expect(names).toEqual(['a::t1', 'b::t2']);

    const summary = parseLibtestSummary(
      'running 2 tests\ntest result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.42s\n',
    );
    expect(summary).toEqual({
      status: 'ok',
      passed: 1,
      failed: 0,
      ignored: 1,
      measured: 0,
      filteredOut: 0,
      finishedSec: 0.42,
    });

    // 期待: runnable=2, ignored=0 に対し、実際: passed=1, ignored=1（passed+ignored=2 でも違反！）
    const task = {
      id: 'pkg::lib',
      parityGroup: 'pkg::lib',
      expectedRunnable: 2,
      expectedIgnored: 0,
      expectedFilteredOut: 0,
    };
    const errs = verifyTaskParity(task, { exitCode: 0, signal: null, summary });
    expect(errs.length).toBeGreaterThanOrEqual(2);
    expect(errs.some((e) => e.includes('passed 件数不一致'))).toBe(true);
    expect(errs.some((e) => e.includes('ignored 件数不一致'))).toBe(true);
  });

  it('2 分割された kura-core --lib の合算パリティ一致と欠落検知を正しく検証する', () => {
    const listed = [
      {
        key: 'core::lib::kura_core',
        packageName: 'kura-core',
        targetKind: 'lib',
        targetName: 'kura_core',
        allTests: ['db::t1', 'tools::tests::a', 'capture::ign'],
        ignoredTests: ['capture::ign'],
      },
    ];
    const { parallelTasks, exclusiveTasks } = buildExecutionPlan(listed);
    const okParity = verifyWorkspaceParity(listed, [
      {
        task: parallelTasks[0],
        result: {
          exitCode: 0,
          signal: null,
          summary: {
            status: 'ok',
            passed: 1,
            failed: 0,
            ignored: 1,
            measured: 0,
            filteredOut: 1,
            finishedSec: 1.0,
          },
        },
      },
      {
        task: exclusiveTasks[0],
        result: {
          exitCode: 0,
          signal: null,
          summary: {
            status: 'ok',
            passed: 1,
            failed: 0,
            ignored: 0,
            measured: 0,
            filteredOut: 2,
            finishedSec: 0.5,
          },
        },
      },
    ]);
    expect(okParity.ok).toBe(true);
    expect(okParity.totals).toEqual({
      binaries: 1,
      expectedRunnable: 2,
      expectedIgnored: 1,
      passed: 2,
      ignored: 1,
    });

    // tools 側が欠落した場合は合算パリティエラー
    const missingParity = verifyWorkspaceParity(listed, [
      {
        task: parallelTasks[0],
        result: {
          exitCode: 0,
          signal: null,
          summary: {
            status: 'ok',
            passed: 1,
            failed: 0,
            ignored: 1,
            measured: 0,
            filteredOut: 1,
            finishedSec: 1.0,
          },
        },
      },
    ]);
    expect(missingParity.ok).toBe(false);
    expect(missingParity.errors.some((e) => e.includes('合算パリティ不一致'))).toBe(true);
  });

  it('cargo metadata 由来の期待ターゲット網羅検証・不正 JSON 拒否・部分一致 tools::tests:: 分割・予算パーサ連携を保証する', () => {
    const expected = extractExpectedTestTargetKeys({
      workspace_members: ['pkg-core', 'pkg-engine'],
      packages: [
        {
          id: 'pkg-core',
          name: 'kura-core',
          manifest_path: '/repo/crates/kura-core/Cargo.toml',
          targets: [
            { kind: ['lib'], name: 'kura_core', test: true },
            { kind: ['custom-build'], name: 'build-script-build', test: false },
          ],
        },
        {
          id: 'pkg-engine',
          name: 'kura-engine',
          manifest_path: '/repo/crates/kura-engine/Cargo.toml',
          targets: [{ kind: ['lib'], name: 'kura_engine', test: true }],
        },
      ],
    });
    expect([...expected].sort()).toEqual([
      'pkg-core::lib::kura_core',
      'pkg-engine::lib::kura_engine',
    ]);
    const comp = verifyCompiledTargetsComplete(expected, [{ key: 'pkg-core::lib::kura_core' }]);
    expect(comp.ok).toBe(false);
    expect(comp.missing).toEqual(['pkg-engine::lib::kura_engine']);

    // 不正 JSON 行はサイレントスキップせず例外送出
    expect(() => parseCompiledTestBinaries('{ broken json', new Map())).toThrow(/JSON/);

    // サブモジュール内の tools::tests:: も libtest 部分一致と整合して排他レーンへ分割
    const subPlan = buildExecutionPlan([
      {
        key: 'core::lib::kura_core',
        packageName: 'kura-core',
        targetKind: 'lib',
        targetName: 'kura_core',
        allTests: ['db::t1', 'outer::tools::tests::nested_case'],
        ignoredTests: [],
      },
    ]);
    expect(subPlan.parallelTasks[0].expectedRunnable).toBe(1);
    expect(subPlan.exclusiveTasks[0].expectedRunnable).toBe(1);

    // 論理コア超過を抑えるスレッド配分（低コア数・過大 --jobs でも積が cpus 以下）
    for (const [req, cpus] of [
      [10, 4],
      [2, 3],
      [2, 1],
      [4, 8],
    ]) {
      const alloc = computeParallelAllocation(req, cpus);
      expect(alloc.effectiveJobs * alloc.parallelThreadsPerBin).toBeLessThanOrEqual(cpus);
      expect(alloc.effectiveJobs).toBeGreaterThanOrEqual(1);
      expect(alloc.parallelThreadsPerBin).toBeGreaterThanOrEqual(1);
    }

    // formatRunningHeader の出力が check-test-budgets.mjs の parseCargoTestTimings で kura-engine::lib へ帰属される
    const header = formatRunningHeader({
      args: [],
      bin: {
        packageName: 'kura-engine',
        targetKind: 'lib',
        targetName: 'kura_engine',
        srcPath: '/repo/crates/kura-engine/src/lib.rs',
        cwd: '/repo/crates/kura-engine',
        executable: '/repo/target/debug/deps/kura_engine-deadbeef',
      },
    });
    const log = `${header}\ntest result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.25s\n`;
    expect(parseCargoTestTimings(log)).toEqual({ 'kura-engine::lib': 1.25 });
  });
});
