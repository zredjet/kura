import { spawn } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import {
  applyIncrementalGc,
  assertSafeTargetHierarchy,
  findCargoLockFiles,
  isCargoLocked,
  isStrictlyInside,
  measureTargetBudget,
  parseTargetGcArgs,
  planIncrementalGc,
  runCargoSweepDeps,
} from './target-gc.mjs';

const tempDirs = [];
function makeTempDir() {
  const dir = mkdtempSync(join(tmpdir(), 'kura-target-gc-test-'));
  tempDirs.push(dir);
  return dir;
}

function makeCrateInc(incDir, name, ageDays, nowMs, sizeBytes = 1024) {
  const crateDir = join(incDir, name);
  const sessDir = join(crateDir, 's-session01');
  mkdirSync(sessDir, { recursive: true });
  const file = join(sessDir, 'dep-graph.bin');
  writeFileSync(file, Buffer.alloc(sizeBytes, 1));
  const mtime = new Date(nowMs - ageDays * 24 * 60 * 60 * 1000);
  utimesSync(file, mtime, mtime);
  utimesSync(sessDir, mtime, mtime);
  utimesSync(crateDir, mtime, mtime);
  return crateDir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop(), { recursive: true, force: true });
  }
});

describe('target-gc', () => {
  it('各クレート接頭辞の最新 keep 世代および days 以内の世代を保護し、古い世代のみ削除対象にする', () => {
    const root = makeTempDir();
    const targetDir = join(root, 'target');
    const incDir = join(targetDir, 'debug/incremental');
    const depsDir = join(targetDir, 'debug/deps');
    mkdirSync(incDir, { recursive: true });
    mkdirSync(depsDir, { recursive: true });
    // deps/ のファイルは一切触らない
    const depsFile = join(depsDir, 'libkura_core-deadbeef.rlib');
    writeFileSync(depsFile, Buffer.alloc(4096, 2));

    const nowMs = Date.UTC(2027, 0, 10);
    const keep1 = makeCrateInc(incDir, 'kura_core-aaaa1111', 20, nowMs, 2048);
    const keep2 = makeCrateInc(incDir, 'kura_core-bbbb2222', 25, nowMs, 2048);
    const oldDel = makeCrateInc(incDir, 'kura_core-cccc3333', 30, nowMs, 4096);
    const recent = makeCrateInc(incDir, 'kura_core-dddd4444', 2, nowMs, 1024);

    // keep=2, days=7: recent(2d), keep1(20d) が上位 2 件で保護、keep2(25d)・oldDel(30d) が削除対象
    const plan = planIncrementalGc({
      rootDir: root,
      targetDir,
      nowMs,
      days: 7,
      keep: 2,
      maxGb: 40,
    });
    const delPaths = plan.toDelete.map((x) => x.path).sort();
    expect(delPaths).toEqual([keep2, oldDel].sort());
    expect(plan.reclaimBytes).toBe(2048 + 4096);

    const applied = applyIncrementalGc(plan, { rootDir: root, targetDir });
    expect(applied.skippedLock).toBe(false);
    expect(applied.deletedCount).toBe(2);
    expect(existsSync(recent)).toBe(true);
    expect(existsSync(keep1)).toBe(true);
    expect(existsSync(keep2)).toBe(false);
    expect(existsSync(oldDel)).toBe(false);
    // deps/ は絶対に無傷
    expect(existsSync(depsFile)).toBe(true);
  });

  it('セッション単位削除時に対になる s-<id>.lock も掃除する', () => {
    const root = makeTempDir();
    const targetDir = join(root, 'target');
    const incDir = join(targetDir, 'debug/incremental');
    const crateDir = join(incDir, 'kura_core-only1');
    const nowMs = Date.UTC(2027, 0, 10);

    for (const [name, age] of [
      ['s-new1', 1],
      ['s-new2', 2],
      ['s-old3', 20],
    ]) {
      const sdir = join(crateDir, name);
      mkdirSync(sdir, { recursive: true });
      writeFileSync(join(sdir, 'query-cache.bin'), Buffer.alloc(512, 3));
      const lockFile = join(crateDir, `${name}.lock`);
      writeFileSync(lockFile, '');
      const mtime = new Date(nowMs - age * 24 * 60 * 60 * 1000);
      utimesSync(sdir, mtime, mtime);
      utimesSync(lockFile, mtime, mtime);
    }

    const plan = planIncrementalGc({ rootDir: root, targetDir, nowMs, days: 7, keep: 2 });
    expect(plan.toDelete.map((x) => x.path)).toEqual([join(crateDir, 's-old3')]);

    const applied = applyIncrementalGc(plan, { rootDir: root, targetDir });
    expect(applied.deletedCount).toBe(1);
    expect(existsSync(join(crateDir, 's-old3'))).toBe(false);
    expect(existsSync(join(crateDir, 's-old3.lock'))).toBe(false);
    expect(existsSync(join(crateDir, 's-new1'))).toBe(true);
    expect(existsSync(join(crateDir, 's-new1.lock'))).toBe(true);
  });

  it('Cargo の実 flock（.cargo-build-lock 含む）保持中は --apply を安全中止して何も削除しない', async () => {
    const root = makeTempDir();
    const targetDir = join(root, 'target');
    const incDir = join(targetDir, 'debug/incremental');
    mkdirSync(incDir, { recursive: true });
    const buildLock = join(targetDir, 'debug/.cargo-build-lock');
    writeFileSync(buildLock, '');
    expect(findCargoLockFiles(targetDir)).toContain(buildLock);

    const nowMs = Date.UTC(2027, 0, 10);
    makeCrateInc(incDir, 'kura_core-1', 1, nowMs);
    makeCrateInc(incDir, 'kura_core-2', 2, nowMs);
    const oldDir = makeCrateInc(incDir, 'kura_core-3', 20, nowMs);

    const plan = planIncrementalGc({ rootDir: root, targetDir, nowMs, days: 7, keep: 2 });
    expect(plan.toDelete).toHaveLength(1);

    // 子プロセスで実際に flock(LOCK_EX) を保持する
    const holder = spawn('python3', [
      '-c',
      'import fcntl, os, sys; fd=os.open(sys.argv[1], os.O_RDWR); fcntl.flock(fd, fcntl.LOCK_EX); print("LOCKED", flush=True); sys.stdin.read()',
      buildLock,
    ]);
    await new Promise((resolveReady, rejectReady) => {
      holder.stdout.once('data', () => resolveReady());
      holder.once('error', rejectReady);
      holder.once('exit', (code) => rejectReady(new Error(`holder exited early: ${code}`)));
    });

    try {
      expect(isCargoLocked(targetDir)).toEqual({ locked: true, lockPath: buildLock });
      const res = applyIncrementalGc(plan, { rootDir: root, targetDir });
      expect(res.skippedLock).toBe(true);
      expect(res.lockPath).toBe(buildLock);
      expect(res.deletedCount).toBe(0);
      expect(existsSync(oldDir)).toBe(true);
    } finally {
      holder.stdin.end();
      await new Promise((r) => holder.once('close', r));
    }

    // ロック解放後は正常に回収できる
    expect(isCargoLocked(targetDir).locked).toBe(false);
    const afterUnlock = applyIncrementalGc(plan, { rootDir: root, targetDir });
    expect(afterUnlock.skippedLock).toBe(false);
    expect(afterUnlock.deletedCount).toBe(1);
    expect(existsSync(oldDir)).toBe(false);
  });

  it('中間ディレクトリ（target/debug 等）のシンボリックリンクと安全境界外パスを拒否する', () => {
    const root = makeTempDir();
    const outside = makeTempDir();
    const targetDir = join(root, 'target');
    const incDir = join(targetDir, 'debug/incremental');
    mkdirSync(incDir, { recursive: true });
    const linkPath = join(incDir, 'evil-link');
    symlinkSync(outside, linkPath);

    const plan = planIncrementalGc({ rootDir: root, targetDir, days: 0, keep: 0 });
    expect(plan.toDelete).toHaveLength(0);
    expect(isStrictlyInside(incDir, linkPath)).toBe(false);
    expect(isStrictlyInside(incDir, outside)).toBe(false);

    // target/debug がリポジトリ外へのシンボリックリンクなら計画段階で即拒否する
    const root2 = makeTempDir();
    const target2 = join(root2, 'target');
    mkdirSync(target2, { recursive: true });
    mkdirSync(join(outside, 'incremental'), { recursive: true });
    symlinkSync(outside, join(target2, 'debug'));
    expect(() => assertSafeTargetHierarchy(root2, target2)).toThrow(/シンボリックリンク/);
    expect(() => planIncrementalGc({ rootDir: root2, targetDir: target2 })).toThrow(
      /シンボリックリンク/,
    );
  });

  it('不正な CLI 引数（--apply --days --dry-run 等）を即座に拒否する', () => {
    expect(() => parseTargetGcArgs(['--apply', '--days', '--dry-run'])).toThrow(/--days/);
    expect(() => parseTargetGcArgs(['--apply', '--dry-run'])).toThrow(/同時/);
    expect(() => parseTargetGcArgs(['--days', 'abc'])).toThrow(/--days/);
    expect(() => parseTargetGcArgs(['--keep', '0'])).toThrow(/--keep/);
    expect(() => parseTargetGcArgs(['--max-gb', '-5'])).toThrow(/--max-gb/);
    expect(() => parseTargetGcArgs(['--budget-gb', '0'])).toThrow(/--budget-gb/);
    expect(() => parseTargetGcArgs(['--unknown'])).toThrow(/未知/);
    expect(() => parseTargetGcArgs(['--check-budget', '--apply'])).toThrow(/併用/);
    expect(() => parseTargetGcArgs(['--check-budget', '--sweep-deps'])).toThrow(/併用/);
    expect(
      parseTargetGcArgs(['--apply', '--days', '0', '--keep', '1', '--sweep-deps']),
    ).toMatchObject({
      apply: true,
      days: 0,
      keep: 1,
      checkBudget: false,
      sweepDeps: true,
    });
    expect(parseTargetGcArgs(['--check-budget', '--budget-gb', '60'])).toMatchObject({
      apply: false,
      budgetGb: 60,
      checkBudget: true,
      sweepDeps: false,
    });
  });

  it('measureTargetBudget が target/ 内訳を非破壊集計し、--sweep-deps がロック保持・未導入でフェイルクローズする', () => {
    const root = makeTempDir();
    const targetDir = join(root, 'target');
    mkdirSync(join(targetDir, 'debug/incremental'), { recursive: true });
    mkdirSync(join(targetDir, 'debug/deps'), { recursive: true });
    mkdirSync(join(targetDir, 'release'), { recursive: true });
    writeFileSync(join(targetDir, 'debug/incremental/a.bin'), Buffer.alloc(1024));
    writeFileSync(join(targetDir, 'debug/deps/libfoo.rlib'), Buffer.alloc(2048));
    writeFileSync(join(targetDir, 'release/kura'), Buffer.alloc(512));

    const budget = measureTargetBudget(targetDir, { budgetGb: 1 });
    expect(budget.exists).toBe(true);
    expect(budget.incrementalBytes).toBe(1024);
    expect(budget.depsBytes).toBe(2048);
    expect(budget.releaseBytes).toBe(512);
    expect(budget.totalBytes).toBe(1024 + 2048 + 512);
    expect(budget.exceedsBudget).toBe(false);

    // ロック保持中は --sweep-deps --apply を中止
    const lockedRes = runCargoSweepDeps({
      rootDir: root,
      targetDir,
      days: 3,
      apply: true,
      lockChecker: () => ({ locked: true, lockPath: join(targetDir, '.cargo-lock') }),
      runner: () => {
        throw new Error('should not spawn when locked');
      },
    });
    expect(lockedRes.ok).toBe(false);
    expect(lockedRes.skippedLock).toBe(true);

    // cargo-sweep 未導入時は missingTool=true を返す
    const missingRes = runCargoSweepDeps({
      rootDir: root,
      targetDir,
      days: 3,
      apply: false,
      runner: () => ({ status: 101, stdout: '', stderr: 'error: no such command: `sweep`' }),
    });
    expect(missingRes.ok).toBe(false);
    expect(missingRes.missingTool).toBe(true);

    // 正常 dry-run 委譲は --dry-run を付与し、--days 0 の切り上げと target/release ロック検出も記録する
    const releaseLock = join(targetDir, 'release/.cargo-lock');
    writeFileSync(releaseLock, '');
    expect(findCargoLockFiles(targetDir)).toContain(releaseLock);

    let seenArgs = null;
    const okRes = runCargoSweepDeps({
      rootDir: root,
      targetDir,
      days: 0,
      apply: false,
      runner: (_cmd, args) => {
        seenArgs = args;
        return { status: 0, stdout: '[INFO] Would clean: 1.00 GiB', stderr: '' };
      },
    });
    expect(okRes.ok).toBe(true);
    expect(okRes.effectiveDays).toBe(1);
    expect(okRes.clampedFromDays).toBe(0);
    expect(seenArgs).toEqual(['sweep', '--time', '1', '--dry-run']);
  });
});
