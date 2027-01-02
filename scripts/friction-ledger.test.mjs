import {
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';

import {
  analyzeSessionLogFile,
  classifyLogSource,
  claudeProjectDirMatchesRepo,
  collectSafeLogFiles,
  computeFrictionCacheKey,
  computeFrictionReport,
  loadFrictionCache,
  metricsFromCacheEntry,
  parseFrictionArgs,
  saveFrictionCache,
  sessionBelongsToRepo,
} from './friction-ledger.mjs';

const tempDirs = [];
function makeTempDir() {
  const dir = mkdtempSync(join(tmpdir(), 'kura-friction-test-'));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop(), { recursive: true, force: true });
  }
});

function freshDiag() {
  return {
    mode: 'git+logs',
    days: 30,
    sessionsScanned: 0,
    sessionsMatched: 0,
    sessionsSkippedOtherRepo: 0,
    sessionsSkippedOld: 0,
    skippedSymlinks: 0,
    skippedNonDirs: 0,
    skippedLargeFiles: 0,
    skippedDeepDirs: 0,
    skippedBudgetFiles: 0,
    truncatedRecords: 0,
    readErrors: 0,
    unparsedLines: 0,
  };
}

describe('friction-ledger', () => {
  it('他リポジトリ（接頭辞類似・親パス一致・本文言及のみ）を除外し、対象リポジトリのみ集計する', () => {
    const root = makeTempDir();
    const realRepo = realpathSync(root);
    const siblingRepo = `${realRepo}-other`;
    const logs = makeTempDir();

    const tracked = ['src/app/App.tsx', 'crates/kura-core/src/tools.rs', 'package.json'];
    const trackedSet = new Set(tracked);

    const ownLog = join(logs, 'own-session.jsonl');
    const secretPrompt = 'SUPER_SECRET_USER_PROMPT_DO_NOT_LEAK_12345';
    writeFileSync(
      ownLog,
      [
        JSON.stringify({ cwd: realRepo, prompt: secretPrompt }),
        JSON.stringify({
          type: 'tool_use',
          id: 'c1',
          name: 'read_file',
          input: { Path: `${realRepo}/src/app/App.tsx` },
        }),
        JSON.stringify({
          type: 'tool_use',
          id: 'c2',
          name: 'read_file',
          input: { Path: 'src/app/App.tsx' }, // cwd が本リポジトリなので相対パス解決可
        }),
        JSON.stringify({
          type: 'tool_use',
          id: 'c3',
          name: 'edit_file',
          input: { Path: `${realRepo}/crates/kura-core/src/tools.rs` },
        }),
        JSON.stringify({
          type: 'tool_result',
          tool_use_id: 'c3',
          is_error: true,
          content: secretPrompt,
        }),
        'not-valid-json-line',
      ].join('\n'),
    );

    const otherLog = join(logs, 'other-repo.jsonl');
    writeFileSync(
      otherLog,
      [
        JSON.stringify({ cwd: siblingRepo }),
        JSON.stringify({
          type: 'tool_use',
          id: 'o1',
          name: 'read_file',
          input: { Path: `${siblingRepo}/src/app/App.tsx` },
        }),
      ].join('\n'),
    );

    // 他リポジトリ cwd のセッションが本文で本リポジトリパスに言及＋相対 package.json を読んでも汚染しない
    const proseMentionLog = join(logs, 'prose-mention.jsonl');
    writeFileSync(
      proseMentionLog,
      [
        JSON.stringify({ cwd: siblingRepo, prompt: `Compare with ${realRepo}` }),
        JSON.stringify({
          type: 'tool_use',
          id: 'p1',
          name: 'read_file',
          input: { Path: 'package.json' },
        }),
      ].join('\n'),
    );

    // シンボリックリンクとサイズ超過ファイルは安全側でスキップされる
    const symTarget = join(logs, 'sym-target.jsonl');
    writeFileSync(symTarget, JSON.stringify({ cwd: realRepo }));
    symlinkSync(symTarget, join(logs, 'symlink-session.jsonl'));
    const bigFile = join(logs, 'huge.jsonl');
    writeFileSync(bigFile, 'x'.repeat(2048));

    const diagnostics = freshDiag();

    const collected = collectSafeLogFiles([logs], diagnostics, { maxBytes: 1024 });
    expect(collected).toContain(ownLog);
    expect(collected).toContain(otherLog);
    expect(collected).toContain(proseMentionLog);
    expect(collected).not.toContain(join(logs, 'symlink-session.jsonl'));
    expect(collected).not.toContain(bigFile);
    expect(diagnostics.skippedSymlinks).toBe(1);
    expect(diagnostics.skippedLargeFiles).toBe(1);

    const sessionMetrics = collected
      .map((f) => analyzeSessionLogFile(f, [realRepo], trackedSet, diagnostics))
      .filter(Boolean);

    expect(diagnostics.sessionsMatched).toBe(2); // ownLog + symTarget
    expect(diagnostics.sessionsSkippedOtherRepo).toBe(2); // otherLog + proseMentionLog
    expect(diagnostics.unparsedLines).toBe(1);

    const report = computeFrictionReport({
      trackedFiles: tracked,
      gitChurnByFile: { 'src/app/App.tsx': 2, 'untracked/secret.txt': 99 },
      sessionMetricsList: sessionMetrics,
      currentLineCounts: { 'crates/kura-core/src/tools.rs': 1200 },
      baselines: { lineCounts: { 'crates/kura-core/src/tools.rs': 1933 } },
      diagnostics,
      top: 10,
    });

    // 出力 JSON に会話本文・シークレット・未追跡パス・他リポ汚染が一切含まれないこと
    const serialized = JSON.stringify(report);
    expect(serialized).not.toContain(secretPrompt);
    expect(serialized).not.toContain('untracked/secret.txt');
    expect(serialized).not.toContain(siblingRepo);
    expect(report.topFiles.find((r) => r.path === 'package.json')).toBeUndefined();

    const appRow = report.topFiles.find((r) => r.path === 'src/app/App.tsx');
    expect(appRow).toMatchObject({ gitCommits: 2, reads: 2, rereads: 1, editFailures: 0 });
    // 現在行数（1200）が使われ、過去のベースライン天井（1933）ではなく 1200-800=400 超過となること
    const toolsRow = report.topFiles.find((r) => r.path === 'crates/kura-core/src/tools.rs');
    expect(toolsRow).toMatchObject({ editFailures: 1, r1Lines: 1200, r1Overage: 400 });
  });

  it('.json 配列形式の [tool_use, tool_result] 失敗を欠落せず 1 回だけ集計し、インライン失敗も二重計上しない', () => {
    const root = makeTempDir();
    const realRepo = realpathSync(root);
    const logs = makeTempDir();
    const trackedSet = new Set(['src/app/App.tsx', 'src/ipc/edit.ts']);

    const jsonArrayLog = join(logs, 'array-session.json');
    writeFileSync(
      jsonArrayLog,
      JSON.stringify([
        { cwd: realRepo },
        {
          type: 'tool_use',
          id: 'arr-1',
          name: 'edit_file',
          input: { Path: `${realRepo}/src/app/App.tsx` },
        },
        {
          type: 'tool_result',
          tool_use_id: 'arr-1',
          is_error: true,
        },
      ]),
    );

    const inlineErrorLog = join(logs, 'inline-error.jsonl');
    writeFileSync(
      inlineErrorLog,
      JSON.stringify({
        cwd: realRepo,
        call_id: 'inl-1',
        name: 'edit_file',
        arguments: { path: `${realRepo}/src/ipc/edit.ts` },
        status: 'error',
      }),
    );

    const diag = freshDiag();
    const m1 = analyzeSessionLogFile(jsonArrayLog, [realRepo], trackedSet, diag);
    const m2 = analyzeSessionLogFile(inlineErrorLog, [realRepo], trackedSet, diag);

    expect(m1?.editFailures.get('src/app/App.tsx')).toBe(1);
    expect(m2?.editFailures.get('src/ipc/edit.ts')).toBe(1);
  });

  it('--days カットオフがタイムスタンプ付きレコードおよび未タイムスタンプファイルの mtime に効く', () => {
    const root = makeTempDir();
    const realRepo = realpathSync(root);
    const logs = makeTempDir();
    const trackedSet = new Set(['src/app/App.tsx']);

    const nowMs = Date.parse('2027-01-31T00:00:00Z');
    const cutoffMs = nowMs - 7 * 86_400_000;

    // 新旧混在セッション：古いレコードは無視され新しいレコードのみ集計
    const mixedLog = join(logs, 'mixed-time.jsonl');
    writeFileSync(
      mixedLog,
      [
        JSON.stringify({ cwd: realRepo, timestamp: '2027-01-01T00:00:00Z' }),
        JSON.stringify({
          timestamp: '2027-01-02T00:00:00Z',
          name: 'read_file',
          input: { Path: `${realRepo}/src/app/App.tsx` },
        }),
        JSON.stringify({
          timestamp: '2027-01-29T00:00:00Z',
          name: 'read_file',
          input: { Path: `${realRepo}/src/app/App.tsx` },
        }),
      ].join('\n'),
    );

    // タイムスタンプなし・古い mtime ファイルは期間外としてスキップ
    const oldMtimeLog = join(logs, 'old-mtime.jsonl');
    writeFileSync(
      oldMtimeLog,
      [
        JSON.stringify({ cwd: realRepo }),
        JSON.stringify({ name: 'read_file', input: { Path: `${realRepo}/src/app/App.tsx` } }),
      ].join('\n'),
    );
    const oldDate = new Date('2027-01-01T00:00:00Z');
    utimesSync(oldMtimeLog, oldDate, oldDate);

    const diag = freshDiag();
    const mMixed = analyzeSessionLogFile(mixedLog, [realRepo], trackedSet, diag, { cutoffMs });
    const mOld = analyzeSessionLogFile(oldMtimeLog, [realRepo], trackedSet, diag, { cutoffMs });

    expect(mMixed?.reads.get('src/app/App.tsx')).toBe(1);
    expect(mOld).toBeNull();
    expect(diag.sessionsSkippedOld).toBe(1);
  });

  it('sessionBelongsToRepo が前後境界を検証し兄弟名・親パス接尾辞の誤認を防ぐ', () => {
    expect(sessionBelongsToRepo('{"cwd":"/tmp/kura-other"}', ['/tmp/kura'])).toBe(false);
    expect(sessionBelongsToRepo('{"cwd":"/other/tmp/kura"}', ['/tmp/kura'])).toBe(false);
    expect(sessionBelongsToRepo('{"cwd":"/tmp/kura"}', ['/tmp/kura'])).toBe(true);
    expect(sessionBelongsToRepo('{"Path":"file:///tmp/kura/src/a.ts"}', ['/tmp/kura'])).toBe(true);
  });

  it('明示 --log-dir の不在／非ディレクトリ／シンボリックリンクと総ファイル数上限・直接 O_NOFOLLOW を厳密処理する', () => {
    const dir = makeTempDir();
    const diag = freshDiag();
    expect(() =>
      collectSafeLogFiles([join(dir, 'does-not-exist')], diag, { strictMissingDirs: true }),
    ).toThrow(/--log-dir/);

    const fileAsDir = join(dir, 'plain.txt');
    writeFileSync(fileAsDir, 'hi');
    expect(() => collectSafeLogFiles([fileAsDir], diag, { strictMissingDirs: true })).toThrow(
      /ディレクトリ/,
    );

    // 総ファイル数上限
    const capDir = makeTempDir();
    writeFileSync(join(capDir, 'a.jsonl'), '{}');
    writeFileSync(join(capDir, 'b.jsonl'), '{}');
    writeFileSync(join(capDir, 'c.jsonl'), '{}');
    const capDiag = freshDiag();
    const capped = collectSafeLogFiles([capDir], capDiag, { maxFiles: 2 });
    expect(capped).toHaveLength(2);
    expect(capDiag.skippedBudgetFiles).toBe(1);

    // 直接 analyzeSessionLogFile へシンボリックリンクを渡しても O_NOFOLLOW で拒否
    const sym = join(capDir, 'direct-link.jsonl');
    symlinkSync(join(capDir, 'a.jsonl'), sym);
    const symDiag = freshDiag();
    expect(analyzeSessionLogFile(sym, ['/tmp/kura'], new Set(), symDiag)).toBeNull();
    expect(symDiag.skippedSymlinks).toBe(1);
    expect(symDiag.sessionsScanned).toBe(0);
  });

  it('不正な CLI 引数を拒否し、正常な引数を解析する', () => {
    expect(() => parseFrictionArgs(['--days', '0'])).toThrow(/--days/);
    expect(() => parseFrictionArgs(['--top', 'abc'])).toThrow(/--top/);
    expect(() => parseFrictionArgs(['--log-dir'])).toThrow(/--log-dir/);
    expect(() => parseFrictionArgs(['--unknown'])).toThrow(/未知/);
    expect(parseFrictionArgs(['--git-only', '--days', '14', '--top', '10', '--json'])).toEqual({
      gitOnly: true,
      days: 14,
      top: 10,
      jsonOut: true,
      noCache: false,
      help: false,
      logDirs: [],
    });
    expect(parseFrictionArgs(['--no-cache'])).toMatchObject({ noCache: true });
  });

  it('新着 mtimeMs 降順で予算割当し、Antigravity 事前フィルタは transcript.jsonl を保持しつつ steps を枝刈りする', () => {
    const dir = makeTempDir();
    // 辞書順で末尾の z-newest.jsonl が最新 mtime なら maxFiles=1 でも優先採用される
    const fOld = join(dir, 'a-oldest.jsonl');
    const fNew = join(dir, 'z-newest.jsonl');
    writeFileSync(fOld, '{}');
    writeFileSync(fNew, '{}');
    utimesSync(fOld, new Date('2026-01-01T00:00:00Z'), new Date('2026-01-01T00:00:00Z'));
    utimesSync(fNew, new Date('2027-01-01T00:00:00Z'), new Date('2027-01-01T00:00:00Z'));

    const diag = freshDiag();
    const picked = collectSafeLogFiles([dir], diag, { maxFiles: 1 });
    expect(picked).toEqual([fNew]);
    expect(diag.skippedBudgetFiles).toBe(1);

    // Antigravity brain 構造: .system_generated/logs/transcript.jsonl のみ採用、steps/・transcript_full.jsonl は除外
    const agyRoot = join(makeTempDir(), '.gemini/antigravity/brain');
    const sessLogs = join(agyRoot, 'conv-1/.system_generated/logs');
    const sessSteps = join(agyRoot, 'conv-1/.system_generated/steps/1');
    mkdirSync(sessLogs, { recursive: true });
    mkdirSync(sessSteps, { recursive: true });
    const transcript = join(sessLogs, 'transcript.jsonl');
    writeFileSync(transcript, '{}');
    writeFileSync(join(sessLogs, 'transcript_full.jsonl'), '{}');
    writeFileSync(join(sessSteps, 'output.json'), '{}');

    expect(classifyLogSource(agyRoot)).toBe('antigravity');
    const agyDiag = freshDiag();
    const agyFiles = collectSafeLogFiles([agyRoot], agyDiag);
    expect(agyFiles).toEqual([transcript]);
    expect(agyDiag.prunedDirs).toBeGreaterThanOrEqual(1);
  });

  it('Codex JSON 文字列 arguments を解析し、増分キャッシュは生パス非保存かつ --days 変化でも --no-cache と完全一致する', () => {
    const root = makeTempDir();
    const realRepo = realpathSync(root);
    const logs = makeTempDir();
    const tracked = ['src/app/App.tsx'];
    const trackedSet = new Set(tracked);

    const logFile = join(logs, 'codex-session.jsonl');
    writeFileSync(
      logFile,
      [
        JSON.stringify({ cwd: realRepo, timestamp: '2027-01-01T00:00:00Z' }),
        JSON.stringify({
          timestamp: '2027-01-02T00:00:00Z',
          type: 'function_call',
          name: 'read_file',
          call_id: 'c1',
          arguments: JSON.stringify({ Path: `${realRepo}/src/app/App.tsx` }),
        }),
        JSON.stringify({
          timestamp: '2027-01-29T00:00:00Z',
          type: 'function_call',
          name: 'read_file',
          call_id: 'c2',
          arguments: JSON.stringify({ Path: `${realRepo}/src/app/App.tsx` }),
        }),
      ].join('\n'),
    );

    const diag = freshDiag();
    const cutoffShort = Date.parse('2027-01-24T00:00:00Z');
    const res = analyzeSessionLogFile(logFile, [realRepo], trackedSet, diag, {
      cutoffMs: cutoffShort,
      includeCacheSummary: true,
    });
    expect(res?.metrics?.reads.get('src/app/App.tsx')).toBe(1);

    const key = computeFrictionCacheKey({
      fileRealPath: realpathSync(logFile),
      repoRoots: [realRepo],
    });
    expect(key).toMatch(/^[0-9a-f]{64}$/);
    const cacheDir = makeTempDir();
    const cachePath = join(cacheDir, 'cache.json');
    saveFrictionCache(cachePath, { version: 3, entries: { [key]: res.cacheEntry } });

    // キャッシュファイルにホスト生パスが含まれないこと
    const rawCache = readFileSync(cachePath, 'utf8');
    expect(rawCache).not.toContain(realRepo);
    expect(rawCache).not.toContain(logFile);

    const loaded = loadFrictionCache(cachePath);
    const shortRestored = metricsFromCacheEntry(loaded.entries[key], cutoffShort, trackedSet);
    const wideRestored = metricsFromCacheEntry(
      loaded.entries[key],
      Date.parse('2027-01-01T00:00:00Z'),
      trackedSet,
    );
    expect(shortRestored?.reads.get('src/app/App.tsx')).toBe(1);
    expect(wideRestored?.reads.get('src/app/App.tsx')).toBe(2);

    // 破損カウント（負値・NaN 相当文字列）は loadFrictionCache で安全に破棄される
    const corruptPath = join(cacheDir, 'corrupt.json');
    writeFileSync(
      corruptPath,
      JSON.stringify({
        version: 3,
        entries: {
          bad: {
            mtimeMs: 1,
            size: 1,
            repoMatch: true,
            maxEventDay: '2027-01-29',
            byDay: { '2027-01-29': { reads: { 'src/app/App.tsx': -5 }, editFailures: {} } },
          },
        },
      }),
    );
    expect(loadFrictionCache(corruptPath).entries).toEqual({});
  });

  it('Antigravity compact transcript の JSON 引用符付き Path・デュアル ID 編集失敗紐付け・Claude サブディレクトリ事前フィルタを正確に処理する', () => {
    const root = makeTempDir();
    const realRepo = realpathSync(root);
    const logs = makeTempDir();
    const trackedSet = new Set(['CLAUDE.md', 'src/app/App.tsx']);

    const agyLog = join(logs, 'transcript.jsonl');
    writeFileSync(
      agyLog,
      [
        JSON.stringify({
          created_at: '2027-01-02T10:00:00Z',
          tool_calls: [
            { name: 'read_file', args: { Path: JSON.stringify(`${realRepo}/CLAUDE.md`) } },
            { name: 'read_file', args: { Path: JSON.stringify(`${realRepo}/CLAUDE.md`) } },
            { name: 'read_file', args: { Path: JSON.stringify(`${realRepo}/src/app/App.tsx`) } },
            {
              id: 'outer-id',
              call_id: 'call-99',
              name: 'edit_file',
              args: { Path: JSON.stringify(`${realRepo}/CLAUDE.md`) },
            },
          ],
        }),
        JSON.stringify({
          created_at: '2027-01-02T10:01:00Z',
          type: 'tool_result',
          call_id: 'call-99',
          is_error: true,
        }),
      ].join('\n'),
    );

    const diag = freshDiag();
    // 同一 UTC 日内の途中時刻カットオフでも cold と warm キャッシュが一致する
    const midDayCutoff = Date.parse('2027-01-02T23:00:00Z');
    const res = analyzeSessionLogFile(agyLog, [realRepo], trackedSet, diag, {
      cutoffMs: midDayCutoff,
      includeCacheSummary: true,
    });
    expect(diag.sessionsMatched).toBe(1);
    expect(res?.metrics?.reads.get('CLAUDE.md')).toBe(2);
    expect(res?.metrics?.reads.get('src/app/App.tsx')).toBe(1);
    expect(res?.metrics?.editFailures.get('CLAUDE.md')).toBe(1);
    const cached = metricsFromCacheEntry(res.cacheEntry, midDayCutoff, trackedSet);
    expect(cached?.reads.get('CLAUDE.md')).toBe(2);
    expect(cached?.editFailures.get('CLAUDE.md')).toBe(1);

    expect(claudeProjectDirMatchesRepo('-tmp-kura', ['/tmp/kura'])).toBe(true);
    expect(claudeProjectDirMatchesRepo('-tmp-kura--claude-worktrees-w1', ['/tmp/kura'])).toBe(true);
    expect(claudeProjectDirMatchesRepo('-tmp-kura-src-tauri', ['/tmp/kura'])).toBe(true);
    expect(claudeProjectDirMatchesRepo('-tmp-other', ['/tmp/kura'])).toBe(false);
  });

  it('サブディレクトリ配下のセッションログもシンボリックリンク非追従で走査する', () => {
    const dir = makeTempDir();
    const nested = join(dir, 'a/b');
    mkdirSync(nested, { recursive: true });
    const f = join(nested, 's.json');
    writeFileSync(f, '{}');
    const diag = freshDiag();
    expect(collectSafeLogFiles([dir], diag)).toEqual([f]);
  });
});
