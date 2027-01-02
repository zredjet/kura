/**
 * `target/debug/incremental/` の古いセッション世代を安全に回収する GC CLI（ADR-301）。
 *
 * - 削除対象は `rustc` の任意キャッシュである `target/debug/incremental/` のみに限定する
 *   （`deps/` や `.fingerprint/` を直接消して Cargo 整合性を壊さない。`deps/` の整理は
 *   `cargo sweep --time 7` に委ねる）。
 * - 既定は `--dry-run`。`--apply` 実行時は Cargo ロックファイル群を排他ロックしたまま
 *   ディレクトリハンドル固定・シンボリックリンク非追従で削除を実行する（ビルド実行中・ロック確認不能時は安全中止）。
 * - 各クレートディレクトリ内で最新 `--keep` 世代（既定 2）および `--days` 日以内の世代を必ず保護する。
 * - リポジトリルートから `target/debug/incremental` までの全階層でシンボリックリンクと境界逸脱を拒否する。
 *
 *   node scripts/target-gc.mjs                                   # dry-run（既定）
 *   node scripts/target-gc.mjs --apply --days 7 --keep 2         # 古い世代のみ回収
 */

import { spawnSync } from 'node:child_process';
import { existsSync, lstatSync, readdirSync, realpathSync, rmSync, unlinkSync } from 'node:fs';
import { basename, dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const DAY_MS = 24 * 60 * 60 * 1000;

const CANONICAL_CARGO_LOCKS = [
  '.cargo-lock',
  'debug/.cargo-lock',
  'debug/.cargo-build-lock',
  'debug/.cargo-artifact-lock',
  'release/.cargo-lock',
  'release/.cargo-build-lock',
  'release/.cargo-artifact-lock',
];

/** CLI 引数を厳密に検証して解析する（不正値・値欠落・モード競合はすべて例外送出）。 */
export function parseTargetGcArgs(rawArgs) {
  const args = rawArgs[0] === '--' ? rawArgs.slice(1) : [...rawArgs];
  let seenApply = false;
  let seenDryRun = false;
  let force = false;
  let days = 7;
  let keep = 2;
  let maxGb = 40;
  let budgetGb = 50;
  let checkBudget = false;
  let sweepDeps = false;
  let jsonOut = false;
  let help = false;

  const parseIntFlag = (flag, value, min) => {
    if (value === undefined || !/^\d+$/.test(value)) {
      throw new Error(
        `${flag} には ${min} 以上の整数を指定してください（受信: ${value ?? 'なし'}）`,
      );
    }
    const n = Number.parseInt(value, 10);
    if (!Number.isSafeInteger(n) || n < min) {
      throw new Error(`${flag} は ${min} 以上にしてください（受信: ${value}）`);
    }
    return n;
  };

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '--apply') {
      seenApply = true;
    } else if (a === '--dry-run') {
      seenDryRun = true;
    } else if (a === '--force') {
      force = true;
    } else if (a === '--json') {
      jsonOut = true;
    } else if (a === '--days') {
      days = parseIntFlag('--days', args[++i], 0);
    } else if (a === '--keep') {
      keep = parseIntFlag('--keep', args[++i], 1);
    } else if (a === '--max-gb') {
      maxGb = parseIntFlag('--max-gb', args[++i], 1);
    } else if (a === '--budget-gb') {
      budgetGb = parseIntFlag('--budget-gb', args[++i], 1);
    } else if (a === '--check-budget') {
      checkBudget = true;
    } else if (a === '--sweep-deps') {
      sweepDeps = true;
    } else if (a === '--help' || a === '-h') {
      help = true;
    } else {
      throw new Error(`未知のオプションです: ${a}`);
    }
  }

  if (seenApply && seenDryRun) {
    throw new Error('--apply と --dry-run は同時に指定できません');
  }
  if (checkBudget && (seenApply || sweepDeps)) {
    throw new Error('--check-budget は読み取り専用のため --apply / --sweep-deps と併用できません');
  }

  return {
    apply: seenApply,
    force,
    days,
    keep,
    maxGb,
    budgetGb,
    checkBudget,
    sweepDeps,
    jsonOut,
    help,
  };
}

/** シンボリックリンクを辿らずにディレクトリ配下の総バイト数を再帰集計する。 */
export function dirSizeBytes(dirPath) {
  if (!existsSync(dirPath)) return 0;
  let total = 0;
  const stack = [dirPath];
  while (stack.length > 0) {
    const cur = stack.pop();
    let st;
    try {
      st = lstatSync(cur);
    } catch {
      continue;
    }
    if (st.isSymbolicLink()) continue;
    if (st.isFile()) {
      total += st.size;
    } else if (st.isDirectory()) {
      let entries;
      try {
        entries = readdirSync(cur);
      } catch {
        continue;
      }
      for (const name of entries) {
        stack.push(join(cur, name));
      }
    }
  }
  return total;
}

/**
 * `rootDir` から `targetDir/debug/incremental` までの全祖先コンポーネントに
 * シンボリックリンクが存在せず、`realpathSync(rootDir)` の真下に収まることを検証する。
 */
export function assertSafeTargetHierarchy(rootDir, targetDir) {
  const realRoot = realpathSync(rootDir);
  const absRoot = resolve(rootDir);
  const absTarget = resolve(targetDir);
  const relToTarget = relative(absRoot, absTarget);
  if (!relToTarget || relToTarget.startsWith('..') || relToTarget.startsWith(sep)) {
    throw new Error(`targetDir がリポジトリルート外を指しています: ${targetDir}`);
  }

  const relSegments = [...relToTarget.split(sep).filter(Boolean), 'debug', 'incremental'];
  let cur = absRoot;
  for (const seg of relSegments) {
    cur = join(cur, seg);
    let st;
    try {
      st = lstatSync(cur);
    } catch (err) {
      if (err && err.code === 'ENOENT') {
        break;
      }
      throw err;
    }
    if (st.isSymbolicLink()) {
      throw new Error(`安全境界違反: シンボリックリンク経由の target 階層を拒否しました: ${cur}`);
    }
    const realCur = realpathSync(cur);
    const relReal = relative(realRoot, realCur);
    if (!relReal || relReal.startsWith('..') || relReal.startsWith(sep)) {
      throw new Error(`安全境界違反: リポジトリルート外への逸脱を拒否しました: ${cur}`);
    }
  }
  return { realRoot, incDir: join(absTarget, 'debug', 'incremental') };
}

/** 候補パスが必ず `baseDir` の真下（シンボリックリンク非経由）に収まることを検証する。 */
export function isStrictlyInside(baseDir, candidatePath) {
  const realBase = realpathSync(baseDir);
  let st;
  try {
    st = lstatSync(candidatePath);
  } catch {
    return false;
  }
  if (st.isSymbolicLink()) return false;
  const realParent = realpathSync(dirname(candidatePath));
  const realCandidate = join(realParent, basename(candidatePath));
  const rel = relative(realBase, realCandidate);
  return rel !== '' && !rel.startsWith('..') && !rel.startsWith('/');
}

/** `target/` と `target/debug/` にある Cargo の全ロックファイル（非シンボリックリンク通常ファイル）を列挙する。 */
export function findCargoLockFiles(targetDir) {
  const found = new Set();
  for (const rel of CANONICAL_CARGO_LOCKS) {
    const p = join(targetDir, rel);
    try {
      const st = lstatSync(p);
      if (st.isFile() && !st.isSymbolicLink()) found.add(p);
    } catch {
      // 未生成のロックファイルは無視
    }
  }
  for (const dir of [targetDir, join(targetDir, 'debug'), join(targetDir, 'release')]) {
    let entries;
    try {
      if (lstatSync(dir).isSymbolicLink()) continue;
      entries = readdirSync(dir);
    } catch {
      continue;
    }
    for (const name of entries) {
      if (name.startsWith('.cargo') && name.includes('lock')) {
        const p = join(dir, name);
        try {
          const st = lstatSync(p);
          if (st.isFile() && !st.isSymbolicLink()) found.add(p);
        } catch {
          // 無視
        }
      }
    }
  }
  return [...found].sort();
}

const PYTHON_LOCK_PROBE = `
import errno, fcntl, os, sys
fds = []
try:
    for p in sys.argv[1:]:
        fd = os.open(p, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
        fds.append((fd, p))
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as e:
            if e.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                sys.stderr.write(p)
                sys.exit(2)
            raise
finally:
    for fd, _ in fds:
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            pass
        try:
            os.close(fd)
        except OSError:
            pass
`;

const PYTHON_LOCKED_DELETE = `
import errno, fcntl, json, os, shutil, stat, sys

payload = json.loads(sys.argv[1])
root_dir = payload["rootDir"]
inc_dir = payload["incDir"]
lock_paths = payload["lockPaths"]
rel_targets = payload["relTargets"]

fds = []
dir_fd = None
try:
    for lp in lock_paths:
        fd = os.open(lp, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
        fds.append(fd)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as e:
            if e.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                sys.stderr.write(lp)
                sys.exit(2)
            raise

    real_root = os.path.realpath(root_dir)
    real_inc = os.path.realpath(inc_dir)
    if os.path.islink(inc_dir) or os.path.commonpath([real_root, real_inc]) != real_root or real_inc == real_root:
        sys.stderr.write(f"安全境界外: {inc_dir}")
        sys.exit(3)

    dir_flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)
    dir_fd = os.open(inc_dir, dir_flags)

    deleted = 0
    for rel in rel_targets:
        parts = [p for p in rel.split("/") if p]
        if len(parts) not in (1, 2) or any(p in (".", "..") for p in parts):
            sys.stderr.write(f"不正な相対パス: {rel}")
            sys.exit(3)

        parent_fd = dir_fd
        owned_parent = None
        try:
            if len(parts) == 2:
                st_crate = os.stat(parts[0], dir_fd=dir_fd, follow_symlinks=False)
                if stat.S_ISLNK(st_crate.st_mode) or not stat.S_ISDIR(st_crate.st_mode):
                    sys.stderr.write(f"シンボリックリンクまたは非ディレクトリを拒否: {parts[0]}")
                    sys.exit(3)
                owned_parent = os.open(parts[0], dir_flags, dir_fd=dir_fd)
                parent_fd = owned_parent
            leaf = parts[-1]
            try:
                st_leaf = os.stat(leaf, dir_fd=parent_fd, follow_symlinks=False)
            except FileNotFoundError:
                continue
            if stat.S_ISLNK(st_leaf.st_mode) or not stat.S_ISDIR(st_leaf.st_mode):
                sys.stderr.write(f"シンボリックリンクまたは非ディレクトリを拒否: {rel}")
                sys.exit(3)

            # dir_fd 配下の子ツリーをシンボリックリンク非追従で再帰削除
            def rmtree_fd(pfd, name):
                sub_fd = os.open(name, dir_flags, dir_fd=pfd)
                try:
                    for entry in os.listdir(sub_fd):
                        est = os.stat(entry, dir_fd=sub_fd, follow_symlinks=False)
                        if stat.S_ISDIR(est.st_mode) and not stat.S_ISLNK(est.st_mode):
                            rmtree_fd(sub_fd, entry)
                        else:
                            os.unlink(entry, dir_fd=sub_fd)
                finally:
                    os.close(sub_fd)
                os.rmdir(name, dir_fd=pfd)

            rmtree_fd(parent_fd, leaf)
            deleted += 1

            # セッションディレクトリ削除時は対になる s-<id>.lock ファイルも掃除する
            if len(parts) == 2 and leaf.startswith("s-"):
                lock_name = f"{leaf}.lock"
                try:
                    st_lk = os.stat(lock_name, dir_fd=parent_fd, follow_symlinks=False)
                    if stat.S_ISREG(st_lk.st_mode) and not stat.S_ISLNK(st_lk.st_mode):
                        os.unlink(lock_name, dir_fd=parent_fd)
                except FileNotFoundError:
                    pass
        finally:
            if owned_parent is not None:
                os.close(owned_parent)

    sys.stdout.write(json.dumps({"deletedCount": deleted}))
finally:
    if dir_fd is not None:
        try:
            os.close(dir_fd)
        except OSError:
            pass
    for fd in fds:
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            pass
        try:
            os.close(fd)
        except OSError:
            pass
`;

/**
 * Cargo がロックファイル群（`.cargo-lock`・`.cargo-build-lock`・`.cargo-artifact-lock` 等）を
 * 保持中か非ブロッキング flock で確認する。プローブ不能時は安全側（fail-closed）へ倒す。
 */
export function isCargoLocked(targetDir) {
  const locks = findCargoLockFiles(targetDir);
  if (locks.length === 0) return { locked: false, lockPath: null };
  const probe = spawnSync('python3', ['-c', PYTHON_LOCK_PROBE, ...locks], {
    encoding: 'utf8',
  });
  if (probe.error) {
    return {
      locked: true,
      lockPath: null,
      error: `flock プローブを実行できませんでした: ${probe.error.message}`,
    };
  }
  if (probe.status === 2) {
    return { locked: true, lockPath: probe.stderr.trim() || locks[0] };
  }
  if (probe.status !== 0) {
    return {
      locked: true,
      lockPath: null,
      error: `flock プローブに失敗しました: ${probe.stderr.trim() || `exit ${probe.status}`}`,
    };
  }
  return { locked: false, lockPath: null };
}

/**
 * `target/debug/incremental/` の各クレートディレクトリについて、
 * 削除対象セッション（または全セッションが古いクレートハッシュディレクトリ）を計画する。
 *
 * 1. クレート名接頭辞（`name-hash` の `name`）ごとに最新 `--keep` 個のクレートハッシュディレクトリを保護。
 * 2. 各クレートハッシュディレクトリ内でも最新 `--keep` 個のセッション（および `--days` 以内）を保護。
 */
export function planIncrementalGc({
  rootDir,
  targetDir,
  nowMs = Date.now(),
  days = 7,
  keep = 2,
  maxGb = 40,
}) {
  const effectiveRoot = rootDir ?? dirname(resolve(targetDir));
  const { incDir } = assertSafeTargetHierarchy(effectiveRoot, targetDir);

  if (!existsSync(incDir)) {
    return {
      rootDir: effectiveRoot,
      incDir,
      exists: false,
      totalIncBytes: 0,
      reclaimBytes: 0,
      toDelete: [],
      protectedCount: 0,
      exceedsMaxGb: false,
      maxGb,
    };
  }

  const cutoffMs = nowMs - days * DAY_MS;
  const crateDirs = [];
  for (const name of readdirSync(incDir)) {
    const full = join(incDir, name);
    let st;
    try {
      st = lstatSync(full);
    } catch {
      continue;
    }
    if (st.isSymbolicLink() || !st.isDirectory()) continue;
    // Cargo の incremental ディレクトリ名は `<crate_name>-<hash>`
    const dash = name.lastIndexOf('-');
    const prefix = dash > 0 ? name.slice(0, dash) : name;
    // 配下セッションの最新 mtime を代表時刻とする
    let latestMtime = st.mtimeMs;
    const sessions = [];
    for (const sub of readdirSync(full)) {
      const subFull = join(full, sub);
      let sst;
      try {
        sst = lstatSync(subFull);
      } catch {
        continue;
      }
      if (sst.isSymbolicLink()) continue;
      if (sst.mtimeMs > latestMtime) latestMtime = sst.mtimeMs;
      if (sst.isDirectory()) {
        sessions.push({ name: sub, path: subFull, mtimeMs: sst.mtimeMs });
      }
    }
    crateDirs.push({ name, prefix, path: full, latestMtime, sessions });
  }

  // 接頭辞ごとに最新 `keep` 世代のクレートハッシュディレクトリを保護
  const byPrefix = new Map();
  for (const d of crateDirs) {
    if (!byPrefix.has(d.prefix)) byPrefix.set(d.prefix, []);
    byPrefix.get(d.prefix).push(d);
  }

  const toDelete = [];
  let protectedCount = 0;

  for (const group of byPrefix.values()) {
    group.sort((a, b) => b.latestMtime - a.latestMtime || a.name.localeCompare(b.name));
    group.forEach((crateDir, idx) => {
      const keepCrate = idx < keep || crateDir.latestMtime >= cutoffMs;
      if (!keepCrate) {
        toDelete.push({
          kind: 'crate-dir',
          path: crateDir.path,
          bytes: dirSizeBytes(crateDir.path),
          mtimeMs: crateDir.latestMtime,
        });
        return;
      }
      protectedCount++;
      // 保護クレート内でも、古すぎる余剰セッション（`keep` 超かつ `cutoffMs` 以前）だけ回収
      crateDir.sessions.sort((a, b) => b.mtimeMs - a.mtimeMs || a.name.localeCompare(b.name));
      crateDir.sessions.forEach((sess, sIdx) => {
        if (sIdx >= keep && sess.mtimeMs < cutoffMs) {
          toDelete.push({
            kind: 'session-dir',
            path: sess.path,
            bytes: dirSizeBytes(sess.path),
            mtimeMs: sess.mtimeMs,
          });
        }
      });
    });
  }

  toDelete.sort((a, b) => b.bytes - a.bytes || a.path.localeCompare(b.path));
  const reclaimBytes = toDelete.reduce((sum, x) => sum + x.bytes, 0);
  const totalIncBytes = dirSizeBytes(incDir);

  return {
    rootDir: effectiveRoot,
    incDir,
    exists: true,
    totalIncBytes,
    reclaimBytes,
    toDelete,
    protectedCount,
    exceedsMaxGb: totalIncBytes - reclaimBytes > maxGb * 1024 ** 3,
    maxGb,
  };
}

export function applyIncrementalGc(
  plan,
  { rootDir, targetDir, lockChecker = null, force = false } = {},
) {
  if (!plan.exists || plan.toDelete.length === 0) {
    return { deletedCount: 0, freedBytes: 0, skippedLock: false };
  }
  const effectiveRoot = rootDir ?? plan.rootDir ?? dirname(resolve(targetDir));
  assertSafeTargetHierarchy(effectiveRoot, targetDir);

  for (const item of plan.toDelete) {
    if (!isStrictlyInside(plan.incDir, item.path)) {
      throw new Error(`安全境界外のパス削除を拒否しました: ${item.path}`);
    }
  }

  // テストからのカスタム lockChecker が渡された場合
  if (lockChecker && !force) {
    const lock = lockChecker(targetDir);
    if (lock.locked) {
      return {
        deletedCount: 0,
        freedBytes: 0,
        skippedLock: true,
        lockPath: lock.lockPath ?? null,
        lockError: lock.error ?? null,
      };
    }
  }

  // 実運用経路（force=false かつ lockChecker 未差し替え）：
  // 全 Cargo ロックを排他保持したまま dir_fd 固定・O_NOFOLLOW で一括削除（TOCTOU 解消・fail-closed）
  if (!force && !lockChecker) {
    const lockPaths = findCargoLockFiles(targetDir);
    const relTargets = plan.toDelete.map((item) =>
      relative(plan.incDir, item.path).split(sep).join('/'),
    );
    const payload = JSON.stringify({
      rootDir: effectiveRoot,
      incDir: plan.incDir,
      lockPaths,
      relTargets,
    });
    const res = spawnSync('python3', ['-c', PYTHON_LOCKED_DELETE, payload], {
      encoding: 'utf8',
    });
    if (res.error) {
      return {
        deletedCount: 0,
        freedBytes: 0,
        skippedLock: true,
        lockPath: null,
        lockError: `排他ロック付き削除ヘルパーを実行できませんでした: ${res.error.message}`,
      };
    }
    if (res.status === 2) {
      return {
        deletedCount: 0,
        freedBytes: 0,
        skippedLock: true,
        lockPath: res.stderr.trim() || lockPaths[0] || null,
      };
    }
    if (res.status !== 0) {
      throw new Error(
        `安全削除に失敗しました (exit ${res.status}): ${res.stderr.trim() || 'unknown error'}`,
      );
    }
    const parsed = JSON.parse(res.stdout);
    return {
      deletedCount: parsed.deletedCount,
      freedBytes: plan.reclaimBytes,
      skippedLock: false,
    };
  }

  let deletedCount = 0;
  let freedBytes = 0;
  for (const item of plan.toDelete) {
    if (!isStrictlyInside(plan.incDir, item.path)) {
      throw new Error(`安全境界外のパス削除を拒否しました: ${item.path}`);
    }
    rmSync(item.path, { recursive: true, force: true });
    if (item.kind === 'session-dir' && basename(item.path).startsWith('s-')) {
      const lockSibling = `${item.path}.lock`;
      try {
        const st = lstatSync(lockSibling);
        if (st.isFile() && !st.isSymbolicLink() && isStrictlyInside(plan.incDir, lockSibling)) {
          unlinkSync(lockSibling);
        }
      } catch {
        // 無視
      }
    }
    deletedCount++;
    freedBytes += item.bytes;
  }
  return { deletedCount, freedBytes, skippedLock: false };
}

/** `target/` 全体と主要サブディレクトリ（`incremental` / `deps` / `release` / `build`）の容量予算を計測する（非破壊）。 */
export function measureTargetBudget(targetDir, { budgetGb = 50 } = {}) {
  const incrementalBytes = dirSizeBytes(join(targetDir, 'debug/incremental'));
  const depsBytes = dirSizeBytes(join(targetDir, 'debug/deps'));
  const buildBytes = dirSizeBytes(join(targetDir, 'debug/build'));
  const releaseBytes = dirSizeBytes(join(targetDir, 'release'));
  const totalBytes = dirSizeBytes(targetDir);
  const budgetBytes = budgetGb * 1024 ** 3;
  return {
    exists: existsSync(targetDir),
    totalBytes,
    incrementalBytes,
    depsBytes,
    buildBytes,
    releaseBytes,
    budgetGb,
    exceedsBudget: totalBytes > budgetBytes,
  };
}

/**
 * `cargo-sweep` へ委譲して `deps/`・`.fingerprint/`・`build/` の整合回収を安全に実行する（ADR-301・ADR-303）。
 * 実行前に Cargo ロック（非ブロッキング flock）を確認し、ロック保持中・`cargo-sweep` 未導入時はフェイルクローズする。
 */
export function runCargoSweepDeps({
  rootDir = ROOT,
  targetDir,
  days = 7,
  apply = false,
  force = false,
  lockChecker = isCargoLocked,
  runner = spawnSync,
} = {}) {
  if (apply && !force) {
    const lock = lockChecker(targetDir);
    if (lock.locked) {
      return {
        ok: false,
        skippedLock: true,
        lockPath: lock.lockPath ?? null,
        lockError: lock.error ?? null,
        missingTool: false,
        stdout: '',
        stderr: '',
      };
    }
  }
  const effectiveDays = Math.max(1, days);
  const clampedFromDays = days < 1 ? days : null;
  const sweepArgs = ['sweep', '--time', String(effectiveDays)];
  if (!apply) sweepArgs.push('--dry-run');
  const res = runner('cargo', sweepArgs, { cwd: rootDir, encoding: 'utf8' });
  if (res.error) {
    return {
      ok: false,
      skippedLock: false,
      missingTool: true,
      effectiveDays,
      clampedFromDays,
      error: res.error.message,
      stdout: '',
      stderr: '',
    };
  }
  const combined = `${res.stdout ?? ''}\n${res.stderr ?? ''}`;
  if (res.status !== 0 && /no such command:\s*`?sweep`?/i.test(combined)) {
    return {
      ok: false,
      skippedLock: false,
      missingTool: true,
      effectiveDays,
      clampedFromDays,
      error: 'cargo-sweep がインストールされていません（`cargo install cargo-sweep`）',
      stdout: res.stdout ?? '',
      stderr: res.stderr ?? '',
    };
  }
  return {
    ok: res.status === 0,
    skippedLock: false,
    missingTool: false,
    effectiveDays,
    clampedFromDays,
    status: res.status,
    stdout: (res.stdout ?? '').trim(),
    stderr: (res.stderr ?? '').trim(),
  };
}

function fmtGb(bytes) {
  return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
}

function main() {
  let opts;
  try {
    opts = parseTargetGcArgs(process.argv.slice(2));
  } catch (err) {
    console.error(`[target:gc] 引数エラー: ${err.message}`);
    process.exit(1);
  }
  if (opts.help) {
    console.log(
      '使い方: node scripts/target-gc.mjs [--dry-run | --apply] [--days 7] [--keep 2] [--max-gb 40] [--sweep-deps] [--check-budget] [--budget-gb 50] [--json]',
    );
    return;
  }

  const targetDir = join(ROOT, 'target');

  if (opts.checkBudget) {
    const budget = measureTargetBudget(targetDir, { budgetGb: opts.budgetGb });
    if (opts.jsonOut) {
      console.log(JSON.stringify({ mode: 'check-budget', budget }, null, 2));
      return;
    }
    console.log(`# target/ ディスク予算レポート（上限目安: ${budget.budgetGb} GB）`);
    console.log(
      `総容量: ${fmtGb(budget.totalBytes)}（incremental=${fmtGb(budget.incrementalBytes)}, deps=${fmtGb(budget.depsBytes)}, build=${fmtGb(budget.buildBytes)}, release=${fmtGb(budget.releaseBytes)}）`,
    );
    if (budget.exceedsBudget) {
      console.warn(
        `警告: target/ 総容量（${fmtGb(budget.totalBytes)}）が予算上限（${budget.budgetGb} GB）を超えています。回収例: pnpm run target:gc -- --days 0 --keep 2 --sweep-deps --apply`,
      );
    }
    return;
  }

  const plan = planIncrementalGc({
    rootDir: ROOT,
    targetDir,
    days: opts.days,
    keep: opts.keep,
    maxGb: opts.maxGb,
  });
  let applied = null;
  if (opts.apply) {
    applied = applyIncrementalGc(plan, { rootDir: ROOT, targetDir, force: opts.force });
    if (applied.skippedLock) {
      if (applied.lockError) {
        console.error(
          `[target:gc] ロック確認に失敗したため安全側で --apply を中止しました: ${applied.lockError}`,
        );
      } else {
        console.error(
          `[target:gc] Cargo がビルドロック（${applied.lockPath}）を保持中のため --apply を中止しました。`,
        );
      }
      process.exit(2);
    }
  }

  let sweepResult = null;
  if (opts.sweepDeps) {
    sweepResult = runCargoSweepDeps({
      rootDir: ROOT,
      targetDir,
      days: opts.days,
      apply: opts.apply,
      force: opts.force,
    });
    if (sweepResult.skippedLock) {
      console.error(
        `[target:gc] Cargo ロック保持中のため --sweep-deps を中止しました: ${sweepResult.lockPath ?? sweepResult.lockError}`,
      );
      process.exit(2);
    }
  }

  const sweepFailed = Boolean(sweepResult && !sweepResult.ok);

  if (opts.jsonOut) {
    console.log(
      JSON.stringify(
        { ok: !sweepFailed, mode: opts.apply ? 'apply' : 'dry-run', plan, applied, sweepResult },
        null,
        2,
      ),
    );
    if (sweepFailed) process.exit(1);
    return;
  }

  console.log(`# target/debug/incremental 世代 GC（${opts.apply ? 'APPLY' : 'DRY-RUN'}）`);
  console.log(
    `保護対象クレート世代: ${plan.protectedCount} 件 / 削除対象: ${plan.toDelete.length} 件`,
  );
  if (plan.exists) {
    console.log(
      `incremental 現在容量: ${fmtGb(plan.totalIncBytes)} / 回収見込み: ${fmtGb(plan.reclaimBytes)}`,
    );
  }
  if (applied) {
    console.log(`削除完了: ${applied.deletedCount} 件（${fmtGb(applied.freedBytes)} 解放）`);
  } else if (plan.toDelete.length > 0) {
    console.log(
      '※ 実削除するには `pnpm run target:gc -- --apply` を実行してください（`deps/` 整理は `--sweep-deps` または `cargo sweep --time 7` を使用）。',
    );
  }
  if (sweepResult) {
    if (sweepResult.clampedFromDays !== null) {
      console.warn(
        `[target:gc] 注意: cargo-sweep は --time 1 以上が必要なため --days ${sweepResult.clampedFromDays} を --time ${sweepResult.effectiveDays} へ切り上げました`,
      );
    }
    if (sweepResult.missingTool) {
      console.error(`[target:gc] --sweep-deps 失敗: ${sweepResult.error}`);
    } else {
      console.log(
        `# cargo-sweep（${opts.apply ? 'APPLY' : 'DRY-RUN'}・--time ${sweepResult.effectiveDays}）`,
      );
      if (sweepResult.stdout) console.log(sweepResult.stdout);
      if (sweepResult.stderr) console.error(sweepResult.stderr);
    }
  }
  if (plan.exceedsMaxGb) {
    console.warn(
      `警告: 回収後も incremental 容量が目安上限（${plan.maxGb} GB）を超えています（直近世代のみの回収には --days 0 --keep 2 を使用）。`,
    );
  }
  if (sweepFailed) {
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
