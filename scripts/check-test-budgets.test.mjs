import { describe, expect, it } from 'vitest';

import {
  evaluateBudgets,
  formatBudgetReport,
  parseCargoTestTimings,
  parseSwiftTestDuration,
  parseVitestDuration,
} from './check-test-budgets.mjs';

describe('check-test-budgets (アドバイザリ時間予算)', () => {
  it('ANSI カラー付き cargo test ログ・同名 svg_worker/ml_worker・kura_app_lib・pcm_vectors・Doc-tests を正確に集計する', () => {
    const log = [
      '\x1b[1m\x1b[32m     Running\x1b[0m unittests src/lib.rs (target/debug/deps/kura_engine-1963e9aed520df15)',
      'test result: \x1b[32mok\x1b[0m. 921 passed; 0 failed; 8 ignored; 0 measured; 0 filtered out; finished in 2.31s',
      '   Doc-tests kura_engine',
      'test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 9.00s',
      '     Running unittests src/lib.rs (target/debug/deps/kura_core_test_support-fff)',
      'test result: ok. 0 passed; 0 failed; finished in 0.05s',
      '     Running unittests src/lib.rs (target/debug/deps/kura_editor_runtime-ggg)',
      'test result: ok. 387 passed; 0 failed; finished in 18.00s',
      '     Running tests/batch_editor.rs (target/debug/deps/batch_editor-hhh)',
      'test result: ok. 2 passed; 0 failed; finished in 1.20s',
      '     Running unittests src/lib.rs (target/debug/deps/kura_core-aaa)',
      'test result: ok. 1600 passed; 0 failed; finished in 70.00s',
      '     Running tests/pcm_vectors.rs (target/debug/deps/pcm_vectors-bbb)',
      'test result: ok. 2 passed; 0 failed; finished in 0.10s',
      '     Running tests/spawn_lock.rs (target/debug/deps/spawn_lock-ccc)',
      'test result: ok. 1 passed; 0 failed; finished in 0.20s',
      '     Running tests/svg_worker.rs (target/debug/deps/svg_worker-core)',
      'test result: ok. 11 passed; 0 failed; finished in 3.00s',
      '     Running tests/ml_worker.rs (target/debug/deps/ml_worker-core)',
      'test result: ok. 11 passed; 0 failed; finished in 2.50s',
      '     Running unittests src/lib.rs (target/debug/deps/kura_devtools-ddd)',
      'test result: ok. 103 passed; 0 failed; finished in 10.50s',
      '     Running tests/svg_worker.rs (target/debug/deps/svg_worker-dt)',
      'test result: ok. 1 passed; 0 failed; finished in 0.08s',
      '     Running unittests src/lib.rs (target/debug/deps/kura_app_lib-eee)',
      'test result: ok. 85 passed; 0 failed; finished in 1.18s',
      '     Running tests/ml_worker.rs (target/debug/deps/ml_worker-app)',
      'test result: ok. 1 passed; 0 failed; finished in 2.30s',
      '     Running tests/svg_worker.rs (target/debug/deps/svg_worker-app)',
      'test result: ok. 1 passed; 0 failed; finished in 0.09s',
    ].join('\n');

    expect(parseCargoTestTimings(log)).toEqual({
      'kura-engine::lib': 2.31,
      'kura-core-test-support': 0.05,
      'kura-editor-runtime': 19.2,
      'kura-core': 75.8,
      'kura-devtools': 10.58,
      'kura-app': 3.57,
    });
  });

  it('Vitest（ANSI・ms/s 両対応）と Swift（子スイート誤認回避・Swift Testing 併存）を正しく抽出する', () => {
    expect(parseVitestDuration('\x1b[2mDuration\x1b[22m  15.10s (transform 32%)\n')).toBe(15.1);
    expect(parseVitestDuration('Duration  850ms\n')).toBe(0.85);
    const swiftLog = [
      "Test Suite 'MlBiRefNetTests' passed at 2027-01-02.",
      '\t Executed 7 tests, with 0 failures (0 unexpected) in 0.010 seconds',
      "Test Suite 'KuraMacTests.xctest' passed at 2027-01-02 16:06:39.388.",
      '\t Executed 18 tests, with 0 failures (0 unexpected) in 0.580 (0.581) seconds',
      '✔ Test run with 0 tests in 0 suites passed after 0.001 seconds.',
    ].join('\n');
    expect(parseSwiftTestDuration(swiftLog)).toBe(0.58);
  });

  it('警告閾値超過をアドバイザリ警告として報告する', () => {
    const budgets = {
      profiles: {
        p: {
          rust: { 'kura-engine::lib': { baselineSec: 2.3, warnSec: 6.0 } },
          frontend: { vitest: { baselineSec: 15.0, warnSec: 30.0 } },
          swift: { KuraMacTests: { baselineSec: 0.6, warnSec: 3.0 } },
        },
      },
    };
    const { rows, warnings } = evaluateBudgets(budgets, 'p', {
      rust: { 'kura-engine::lib': 7.5 },
      frontend: { vitest: 16.0 },
      swift: { KuraMacTests: 0.55 },
    });
    expect(rows).toHaveLength(3);
    expect(warnings).toHaveLength(1);
    expect(warnings[0]).toContain('kura-engine::lib');
    expect(formatBudgetReport(rows, warnings)).toContain('| rust | kura-engine::lib |');
  });
});
