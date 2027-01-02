/**
 * ローカル変更コスト・摩擦台帳 CLI（ADR-302）。
 *
 * Git 変更頻度・現在ファイル行数の構造ラチェット R1 超過量・ローカルエージェントセッションログ
 * （読込／再読／編集失敗）を読み取り専用で集計し、技術負債ホットスポットの定量順位を出力する。
 *
 * セキュリティ・プライバシー制約:
 * - セッションログは構造化 `cwd`/ワークスペース/ツールパスから `realpath(ROOT)` 所属が確認できた
 *   セッションのみ集計する（他リポジトリ・生テキストの偶然言及は除外）。
 * - `O_NOFOLLOW`＋`fstatSync` によるシンボリックリンク非追従・拡張子制限・単ファイル上限（10 MiB）・
 *   総ファイル数／総読込バイト上限を強制する。
 * - 会話本文・コマンド引数・リポジトリ外パスは一切出力せず、追跡中相対パスと数値指標・診断件数のみ出力する。
 *
 *   node scripts/friction-ledger.mjs [--git-only] [--days 30] [--top 20] [--log-dir <dir>] [--json]
 */

import { execFileSync } from 'node:child_process';
import {
  closeSync,
  constants as fsConstants,
  existsSync,
  fstatSync,
  lstatSync,
  openSync,
  readdirSync,
  readFileSync,
  realpathSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { dirname, extname, isAbsolute, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { CAPS, classifyLineCategory, countLines, countRustProdLines } from './check-ratchet.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const ALLOWED_EXTS = new Set(['.jsonl', '.json']);
export const MAX_LOG_FILE_BYTES = 10 * 1024 * 1024;
export const MAX_TOTAL_LOG_FILES = 2000;
export const MAX_TOTAL_LOG_BYTES = 128 * 1024 * 1024;
const MAX_SCAN_DEPTH = 6;
const MAX_RECORD_NODES = 8000;

const READ_TOOL_RE = /^(?:read_file|view_file|Read|read|open_file)$/i;
const EDIT_TOOL_RE =
  /^(?:edit_file|replace_file_content|multi_replace_file_content|Edit|MultiEdit|apply_patch|write_to_file|write_file)$/i;

const CWD_KEYS = [
  'cwd',
  'workspace',
  'workingDirectory',
  'working_directory',
  'workspaceRoot',
  'projectRoot',
  'project_root',
];

/** CLI 引数を厳密検証して解析する。 */
export function parseFrictionArgs(rawArgs) {
  const args = rawArgs[0] === '--' ? rawArgs.slice(1) : [...rawArgs];
  let gitOnly = false;
  let days = 30;
  let top = 20;
  let jsonOut = false;
  let help = false;
  const logDirs = [];

  const parsePosInt = (flag, val) => {
    if (val === undefined || !/^\d+$/.test(val)) {
      throw new Error(`${flag} には 1 以上の整数を指定してください（受信: ${val ?? 'なし'}）`);
    }
    const n = Number.parseInt(val, 10);
    if (!Number.isSafeInteger(n) || n < 1) {
      throw new Error(`${flag} は 1 以上にしてください（受信: ${val}）`);
    }
    return n;
  };

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '--git-only') gitOnly = true;
    else if (a === '--json') jsonOut = true;
    else if (a === '--help' || a === '-h') help = true;
    else if (a === '--days') days = parsePosInt('--days', args[++i]);
    else if (a === '--top') top = parsePosInt('--top', args[++i]);
    else if (a === '--log-dir') {
      const dir = args[++i];
      if (!dir || dir.startsWith('-')) {
        throw new Error('--log-dir にはディレクトリパスを指定してください');
      }
      logDirs.push(dir);
    } else {
      throw new Error(`未知のオプションです: ${a}`);
    }
  }
  return { gitOnly, days, top, jsonOut, help, logDirs };
}

function stripFileUrl(raw) {
  if (typeof raw !== 'string') return '';
  const s = raw.trim();
  if (s.startsWith('file://')) {
    try {
      return decodeURIComponent(new URL(s).pathname);
    } catch {
      return '';
    }
  }
  return s;
}

/** `absPath` が `repoRoots` のいずれかと一致またはその配下か判定する（兄弟接頭辞・後方一致を拒否）。 */
export function isPathInsideRepoRoots(candidate, repoRoots) {
  const s = stripFileUrl(candidate).replace(/\/+$/, '');
  if (!s || !isAbsolute(s)) return false;
  for (const rawRoot of repoRoots) {
    if (!rawRoot) continue;
    const r = rawRoot.replace(/\/+$/, '');
    if (s === r || s.startsWith(`${r}/`)) return true;
  }
  return false;
}

/**
 * 候補パス文字列をリポジトリ追跡ファイル相対パスへ正規化する（範囲外は null）。
 * 相対パスはセッションの `activeCwd` がリポジトリ所属である場合のみ解決を許可する。
 */
export function normalizeTrackedPath(candidate, repoRoots, trackedSet, activeCwd = null) {
  if (typeof candidate !== 'string' || candidate.length === 0 || candidate.length > 1024) {
    return null;
  }
  let s = stripFileUrl(candidate);
  if (!s) return null;

  if (!isAbsolute(s)) {
    if (!activeCwd || !isPathInsideRepoRoots(activeCwd, repoRoots)) {
      return null;
    }
    s = resolve(activeCwd, s);
  }

  for (const rawRoot of repoRoots) {
    if (!rawRoot) continue;
    const prefix = rawRoot.endsWith('/') ? rawRoot : `${rawRoot}/`;
    if (s.startsWith(prefix)) {
      const rel = s.slice(prefix.length);
      return trackedSet.has(rel) ? rel : null;
    }
  }
  return null;
}

/**
 * テキスト中のルートパス出現を前後境界付きで判定する（補助関数・単体テスト互換用）。
 * 前方境界はパス文字・英数字を拒否し、`/other/tmp/kura` や `/tmp/kura-other` を誤認しない。
 */
export function sessionBelongsToRepo(rawText, repoRoots) {
  for (const rawRoot of repoRoots) {
    if (!rawRoot) continue;
    const r = rawRoot.replace(/\/+$/, '');
    if (!r) continue;
    let idx = rawText.indexOf(r);
    while (idx >= 0) {
      const before = idx === 0 ? undefined : rawText[idx - 1];
      const after = rawText[idx + r.length];
      const beforeIsFileUrl = idx >= 7 && rawText.slice(idx - 7, idx) === 'file://';
      const beforeOk =
        before === undefined ||
        beforeIsFileUrl ||
        before === '"' ||
        before === "'" ||
        before === ' ' ||
        before === '\n' ||
        before === '\r' ||
        before === '\t' ||
        before === ':' ||
        before === '=' ||
        before === '(' ||
        before === '[' ||
        before === '{' ||
        before === ',';
      const afterOk =
        after === undefined ||
        after === '/' ||
        after === '"' ||
        after === "'" ||
        after === ' ' ||
        after === '\n' ||
        after === '\r' ||
        after === '\t' ||
        after === ',' ||
        after === '}' ||
        after === ']' ||
        after === ')';
      if (beforeOk && afterOk) {
        return true;
      }
      idx = rawText.indexOf(r, idx + 1);
    }
  }
  return false;
}

/** レコードからタイムスタンプ（UTC epoch ms）を抽出する（なければ null）。 */
function extractRecordTimestampMs(record) {
  if (!record || typeof record !== 'object') return null;
  for (const key of ['timestamp', 'ts', 'created_at', 'createdAt', 'time']) {
    const v = record[key];
    if (typeof v === 'number' && Number.isFinite(v)) {
      return v < 1e12 ? v * 1000 : v;
    }
    if (typeof v === 'string' && v.trim() !== '') {
      const parsed = Date.parse(v);
      if (!Number.isNaN(parsed)) return parsed;
    }
  }
  return null;
}

/**
 * JSON オブジェクト木から構造化 `cwd`/ワークスペース・ツール呼び出し・失敗イベントを
 * 厳密な時系列 DFS 順で抽出する（会話本文は一切保持しない）。
 */
function extractEventsFromRecord(
  record,
  repoRoots,
  trackedSet,
  state,
  diagnostics,
  cutoffMs,
  fallbackMs,
) {
  if (!record || typeof record !== 'object') return;
  const stack = [{ node: record, tsMs: extractRecordTimestampMs(record) ?? fallbackMs }];
  let visited = 0;

  while (stack.length > 0) {
    if (visited >= MAX_RECORD_NODES) {
      if (diagnostics) diagnostics.truncatedRecords = (diagnostics.truncatedRecords ?? 0) + 1;
      break;
    }
    const { node, tsMs: inheritedTs } = stack.pop();
    visited++;
    if (!node || typeof node !== 'object') continue;

    if (Array.isArray(node)) {
      // LIFO スタックへ逆順 push することで配列要素を厳密な時系列（0 -> n-1）で走査する
      for (let i = node.length - 1; i >= 0; i--) {
        const item = node[i];
        if (item && typeof item === 'object') {
          stack.push({ node: item, tsMs: inheritedTs });
        }
      }
      continue;
    }

    const nodeTs = extractRecordTimestampMs(node) ?? inheritedTs;

    // 構造化 cwd / ワークスペースメタデータの収集（日付カットオフ外のヘッダでもセッション所属判定に必要）
    for (const k of CWD_KEYS) {
      const val = node[k];
      if (typeof val === 'string' && val.trim() !== '') {
        const cleaned = stripFileUrl(val);
        if (isAbsolute(cleaned)) {
          state.sawAnyStructuredCwd = true;
          if (isPathInsideRepoRoots(cleaned, repoRoots)) {
            state.belongsViaCwd = true;
            state.activeRepoCwd = cleaned;
          } else {
            state.sawForeignCwd = true;
            state.activeRepoCwd = null;
          }
        }
      }
    }
    if (Array.isArray(node.workspaceUris)) {
      for (const u of node.workspaceUris) {
        if (typeof u !== 'string') continue;
        const cleaned = stripFileUrl(u);
        if (isAbsolute(cleaned)) {
          state.sawAnyStructuredCwd = true;
          if (isPathInsideRepoRoots(cleaned, repoRoots)) {
            state.belongsViaCwd = true;
            state.activeRepoCwd = cleaned;
          } else {
            state.sawForeignCwd = true;
          }
        }
      }
    }

    const withinWindow = cutoffMs == null || (nodeTs != null && nodeTs >= cutoffMs);
    if (withinWindow) {
      state.sawInWindowEvent = true;
    }

    // tool call 候補（Antigravity / Claude / Codex 共通形状）
    const toolName =
      typeof node.name === 'string'
        ? node.name
        : typeof node.tool_name === 'string'
          ? node.tool_name
          : typeof node.toolName === 'string'
            ? node.toolName
            : null;
    const callId =
      typeof node.id === 'string'
        ? node.id
        : typeof node.call_id === 'string'
          ? node.call_id
          : typeof node.tool_use_id === 'string'
            ? node.tool_use_id
            : null;
    const params =
      (node.input && typeof node.input === 'object' ? node.input : null) ??
      (node.args && typeof node.args === 'object' ? node.args : null) ??
      (node.arguments && typeof node.arguments === 'object' ? node.arguments : null);

    let handledAsToolCall = false;
    if (toolName && params) {
      handledAsToolCall = true;
      const rawPath =
        params.Path ??
        params.path ??
        params.file_path ??
        params.TargetFile ??
        params.AbsolutePath ??
        null;
      if (typeof rawPath === 'string' && isPathInsideRepoRoots(rawPath, repoRoots)) {
        state.belongsViaToolPath = true;
      }
      if (withinWindow) {
        const rel = normalizeTrackedPath(rawPath, repoRoots, trackedSet, state.activeRepoCwd);
        if (rel) {
          if (READ_TOOL_RE.test(toolName)) {
            state.reads.set(rel, (state.reads.get(rel) ?? 0) + 1);
          } else if (EDIT_TOOL_RE.test(toolName)) {
            if (callId) state.editCallPaths.set(callId, rel);
            const inlineFailed =
              node.is_error === true ||
              node.status === 'error' ||
              node.ok === false ||
              (typeof node.error === 'string' && node.error.length > 0);
            if (inlineFailed && (!callId || !state.countedFailedCalls.has(callId))) {
              if (callId) state.countedFailedCalls.add(callId);
              state.editFailures.set(rel, (state.editFailures.get(rel) ?? 0) + 1);
            }
          }
        }
      }
    }

    // tool result 候補（tool_use_id / call_id 紐付けで編集失敗を重複なく 1 回だけカウント）
    if (!handledAsToolCall && withinWindow) {
      const resultForId =
        typeof node.tool_use_id === 'string'
          ? node.tool_use_id
          : typeof node.call_id === 'string'
            ? node.call_id
            : null;
      if (
        resultForId &&
        state.editCallPaths.has(resultForId) &&
        !state.countedFailedCalls.has(resultForId) &&
        (node.is_error === true || node.status === 'error' || node.ok === false)
      ) {
        state.countedFailedCalls.add(resultForId);
        const rel = state.editCallPaths.get(resultForId);
        state.editFailures.set(rel, (state.editFailures.get(rel) ?? 0) + 1);
      }
    }

    const vals = Object.values(node);
    for (let i = vals.length - 1; i >= 0; i--) {
      const val = vals[i];
      if (val && typeof val === 'object') {
        stack.push({ node: val, tsMs: nodeTs });
      }
    }
  }
}

/**
 * シンボリックリンク非追従・拡張子制限・単ファイル／総ファイル数／総サイズ上限付きで
 * ログファイル一覧を収集する。明示指定（`strictMissingDirs: true`）で存在しない・読めない場合は例外送出。
 */
export function collectSafeLogFiles(dirs, diagnostics, optsOrMaxBytes = MAX_LOG_FILE_BYTES) {
  const opts =
    typeof optsOrMaxBytes === 'number' ? { maxBytes: optsOrMaxBytes } : (optsOrMaxBytes ?? {});
  const maxBytes = opts.maxBytes ?? MAX_LOG_FILE_BYTES;
  const maxFiles = opts.maxFiles ?? MAX_TOTAL_LOG_FILES;
  const maxTotalBytes = opts.maxTotalBytes ?? MAX_TOTAL_LOG_BYTES;
  const strictMissingDirs = opts.strictMissingDirs === true;

  const files = [];
  let totalBytes = 0;

  for (const dir of dirs) {
    let rootSt;
    try {
      rootSt = lstatSync(dir);
    } catch (err) {
      if (strictMissingDirs) {
        throw new Error(`--log-dir にアクセスできません (${dir}): ${err.message}`, { cause: err });
      }
      if (err && err.code !== 'ENOENT') {
        diagnostics.readErrors = (diagnostics.readErrors ?? 0) + 1;
      }
      continue;
    }
    if (rootSt.isSymbolicLink()) {
      diagnostics.skippedSymlinks = (diagnostics.skippedSymlinks ?? 0) + 1;
      if (strictMissingDirs) {
        throw new Error(`--log-dir にシンボリックリンクは指定できません: ${dir}`);
      }
      continue;
    }
    if (!rootSt.isDirectory()) {
      diagnostics.skippedNonDirs = (diagnostics.skippedNonDirs ?? 0) + 1;
      if (strictMissingDirs) {
        throw new Error(`--log-dir はディレクトリである必要があります: ${dir}`);
      }
      continue;
    }

    const stack = [{ p: dir, depth: 0 }];
    while (stack.length > 0) {
      const { p, depth } = stack.pop();
      if (depth > MAX_SCAN_DEPTH) {
        diagnostics.skippedDeepDirs = (diagnostics.skippedDeepDirs ?? 0) + 1;
        continue;
      }
      let entries;
      try {
        entries = readdirSync(p).sort();
      } catch (err) {
        if (strictMissingDirs && depth === 0) {
          throw new Error(`--log-dir を読み取れません (${p}): ${err.message}`, { cause: err });
        }
        diagnostics.readErrors = (diagnostics.readErrors ?? 0) + 1;
        continue;
      }
      for (const name of entries) {
        const full = join(p, name);
        let st;
        try {
          st = lstatSync(full);
        } catch {
          diagnostics.readErrors = (diagnostics.readErrors ?? 0) + 1;
          continue;
        }
        if (st.isSymbolicLink()) {
          diagnostics.skippedSymlinks = (diagnostics.skippedSymlinks ?? 0) + 1;
          continue;
        }
        if (st.isDirectory()) {
          stack.push({ p: full, depth: depth + 1 });
        } else if (st.isFile()) {
          if (!ALLOWED_EXTS.has(extname(name).toLowerCase())) continue;
          if (st.size > maxBytes) {
            diagnostics.skippedLargeFiles = (diagnostics.skippedLargeFiles ?? 0) + 1;
            continue;
          }
          if (files.length >= maxFiles || totalBytes + st.size > maxTotalBytes) {
            diagnostics.skippedBudgetFiles = (diagnostics.skippedBudgetFiles ?? 0) + 1;
            continue;
          }
          totalBytes += st.size;
          files.push(full);
        }
      }
    }
  }
  return files.sort();
}

/**
 * 単一セッションログファイルを `O_NOFOLLOW`＋`fstatSync` で安全に開いて解析する。
 * 構造化 `cwd`/ツールパスによる対象リポジトリ所属と `--days` 期間フィルタを適用する。
 */
export function analyzeSessionLogFile(filePath, repoRoots, trackedSet, diagnostics, opts = {}) {
  const maxBytes = opts.maxBytes ?? MAX_LOG_FILE_BYTES;
  const cutoffMs = opts.cutoffMs ?? null;

  let fd;
  let st;
  let raw;
  try {
    const flags = fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0);
    fd = openSync(filePath, flags);
    st = fstatSync(fd);
    if (!st.isFile()) {
      diagnostics.readErrors = (diagnostics.readErrors ?? 0) + 1;
      return null;
    }
    if (st.size > maxBytes) {
      diagnostics.skippedLargeFiles = (diagnostics.skippedLargeFiles ?? 0) + 1;
      return null;
    }
    raw = readFileSync(fd, 'utf8');
  } catch (err) {
    if (err && (err.code === 'ELOOP' || err.code === 'EMLINK')) {
      diagnostics.skippedSymlinks = (diagnostics.skippedSymlinks ?? 0) + 1;
    } else {
      diagnostics.readErrors = (diagnostics.readErrors ?? 0) + 1;
    }
    return null;
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore close errors
      }
    }
  }

  diagnostics.sessionsScanned = (diagnostics.sessionsScanned ?? 0) + 1;

  // 高速プレフィルタ（前後境界チェック付き）
  if (!sessionBelongsToRepo(raw, repoRoots)) {
    diagnostics.sessionsSkippedOtherRepo = (diagnostics.sessionsSkippedOtherRepo ?? 0) + 1;
    return null;
  }

  const state = {
    reads: new Map(),
    editFailures: new Map(),
    editCallPaths: new Map(),
    countedFailedCalls: new Set(),
    sawAnyStructuredCwd: false,
    belongsViaCwd: false,
    sawForeignCwd: false,
    belongsViaToolPath: false,
    activeRepoCwd: null,
    sawInWindowEvent: false,
  };

  const fallbackMs = st.mtimeMs;

  if (extname(filePath).toLowerCase() === '.jsonl') {
    for (const line of raw.split('\n')) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      try {
        const rec = JSON.parse(trimmed);
        extractEventsFromRecord(
          rec,
          repoRoots,
          trackedSet,
          state,
          diagnostics,
          cutoffMs,
          fallbackMs,
        );
      } catch {
        diagnostics.unparsedLines = (diagnostics.unparsedLines ?? 0) + 1;
      }
    }
  } else {
    try {
      const rec = JSON.parse(raw);
      extractEventsFromRecord(rec, repoRoots, trackedSet, state, diagnostics, cutoffMs, fallbackMs);
    } catch {
      diagnostics.unparsedLines = (diagnostics.unparsedLines ?? 0) + 1;
    }
  }

  // 構造化フィールドによる厳密な所属判定：
  // 1) cwd/workspace が本リポジトリに属する、または
  // 2) 他リポジトリ cwd が存在せず、かつ構造化ツールパスが本リポジトリ内を指す場合のみ採用
  const belongsStructured =
    state.belongsViaCwd || (!state.sawForeignCwd && state.belongsViaToolPath);
  if (!belongsStructured) {
    diagnostics.sessionsSkippedOtherRepo = (diagnostics.sessionsSkippedOtherRepo ?? 0) + 1;
    return null;
  }

  if (cutoffMs != null && !state.sawInWindowEvent) {
    diagnostics.sessionsSkippedOld = (diagnostics.sessionsSkippedOld ?? 0) + 1;
    return null;
  }

  diagnostics.sessionsMatched = (diagnostics.sessionsMatched ?? 0) + 1;

  return {
    reads: state.reads,
    editFailures: state.editFailures,
  };
}

/** 実作業ツリーの現在ファイル行数（Rust 本番は #[cfg(test)] 除外）を計測する。 */
export function measureCurrentLineCounts(trackedFiles, root = ROOT) {
  const counts = {};
  for (const rel of trackedFiles) {
    const cat = classifyLineCategory(rel);
    if (!cat) continue;
    const abs = join(root, rel);
    if (!existsSync(abs)) continue;
    try {
      const content = readFileSync(abs, 'utf8');
      counts[rel] = cat === 'rustProd' ? countRustProdLines(content) : countLines(content);
    } catch {
      // 読込不可ファイルはスキップ
    }
  }
  return counts;
}

/** Git 変更回数・ログ摩擦・現在行数の R1 超過を統合してホットスポット順位を計算する（純粋関数）。 */
export function computeFrictionReport({
  trackedFiles,
  gitChurnByFile,
  sessionMetricsList,
  baselines,
  currentLineCounts = null,
  diagnostics,
  top = 20,
}) {
  const trackedSet = new Set(trackedFiles);
  const perFile = new Map();
  const ensure = (rel) => {
    if (!perFile.has(rel)) {
      perFile.set(rel, {
        path: rel,
        gitCommits: 0,
        reads: 0,
        rereads: 0,
        editFailures: 0,
        r1Lines: 0,
        r1Cap: 0,
        r1Overage: 0,
        score: 0,
      });
    }
    return perFile.get(rel);
  };

  for (const [rel, count] of Object.entries(gitChurnByFile ?? {})) {
    if (!trackedSet.has(rel) || count <= 0) continue;
    ensure(rel).gitCommits += count;
  }

  for (const sess of sessionMetricsList ?? []) {
    if (!sess) continue;
    for (const [rel, count] of sess.reads.entries()) {
      if (!trackedSet.has(rel) || count <= 0) continue;
      const row = ensure(rel);
      row.reads += count;
      if (count > 1) row.rereads += count - 1;
    }
    for (const [rel, count] of sess.editFailures.entries()) {
      if (!trackedSet.has(rel) || count <= 0) continue;
      ensure(rel).editFailures += count;
    }
  }

  // 現在ファイル行数が渡されていればそれを正とし、未提供（純粋テスト等）のみ baselines へフォールバック
  const lineSource = currentLineCounts ?? baselines?.lineCounts ?? {};
  for (const [rel, lines] of Object.entries(lineSource)) {
    if (!trackedSet.has(rel)) continue;
    const cat = classifyLineCategory(rel);
    if (!cat) continue;
    const cap = CAPS[cat] ?? 0;
    const overage = Math.max(0, lines - cap);
    if (overage > 0) {
      const row = ensure(rel);
      row.r1Lines = lines;
      row.r1Cap = cap;
      row.r1Overage = overage;
    }
  }

  const rows = [...perFile.values()].map((r) => {
    const r1Penalty = r.r1Overage > 0 ? Math.min(20, Math.ceil(r.r1Overage / 100)) : 0;
    r.score = r.gitCommits * 3 + r.reads + r.rereads * 2 + r.editFailures * 5 + r1Penalty;
    return r;
  });

  rows.sort(
    (a, b) => b.score - a.score || b.gitCommits - a.gitCommits || a.path.localeCompare(b.path),
  );

  return {
    diagnostics,
    topFiles: rows.slice(0, top),
    totalHotspots: rows.length,
  };
}

function collectGitChurn(root, days) {
  const out = execFileSync(
    'git',
    [
      '-c',
      'core.quotepath=false',
      'log',
      `--since=${days}.days`,
      '--name-only',
      '-z',
      '--pretty=format:',
    ],
    { cwd: root, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 },
  );
  const churn = {};
  for (const token of out.split('\0')) {
    const p = token.replace(/^\n+|\n+$/g, '');
    if (!p) continue;
    churn[p] = (churn[p] ?? 0) + 1;
  }
  return churn;
}

function defaultLogDirs() {
  const home = homedir();
  return [
    join(home, '.claude/projects'),
    join(home, '.codex/sessions'),
    join(home, '.gemini/antigravity/brain'),
  ];
}

function main() {
  let opts;
  try {
    opts = parseFrictionArgs(process.argv.slice(2));
  } catch (err) {
    console.error(`[friction:report] 引数エラー: ${err.message}`);
    process.exit(1);
  }
  if (opts.help) {
    console.log(
      '使い方: node scripts/friction-ledger.mjs [--git-only] [--days 30] [--top 20] [--log-dir <dir>] [--json]',
    );
    return;
  }

  const realRoot = realpathSync(ROOT);
  const repoRoots = [...new Set([realRoot, resolve(ROOT)])];
  const trackedFiles = execFileSync('git', ['ls-files', '-z'], {
    cwd: ROOT,
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  })
    .split('\0')
    .filter(Boolean);
  const trackedSet = new Set(trackedFiles);

  const baselinesPath = join(ROOT, 'scripts/ratchet-baselines.json');
  const baselines = existsSync(baselinesPath)
    ? JSON.parse(readFileSync(baselinesPath, 'utf8'))
    : {};
  const currentLineCounts = measureCurrentLineCounts(trackedFiles, ROOT);
  const gitChurnByFile = collectGitChurn(ROOT, opts.days);

  const diagnostics = {
    mode: opts.gitOnly ? 'git-only' : 'git+logs',
    days: opts.days,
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

  const sessionMetricsList = [];
  if (!opts.gitOnly) {
    const explicit = opts.logDirs.length > 0;
    const dirs = explicit ? opts.logDirs : defaultLogDirs();
    let logFiles;
    try {
      logFiles = collectSafeLogFiles(dirs, diagnostics, { strictMissingDirs: explicit });
    } catch (err) {
      console.error(`[friction:report] ログディレクトリエラー: ${err.message}`);
      process.exit(1);
    }
    const cutoffMs = Date.now() - opts.days * 86_400_000;
    for (const f of logFiles) {
      const m = analyzeSessionLogFile(f, repoRoots, trackedSet, diagnostics, { cutoffMs });
      if (m) sessionMetricsList.push(m);
    }
  }

  const report = computeFrictionReport({
    trackedFiles,
    gitChurnByFile,
    sessionMetricsList,
    baselines,
    currentLineCounts,
    diagnostics,
    top: opts.top,
  });

  if (opts.jsonOut) {
    console.log(JSON.stringify(report, null, 2));
    return;
  }

  console.log(`# 変更コスト・摩擦台帳（過去 ${opts.days} 日・${diagnostics.mode}）`);
  console.log(
    `診断: sessionsMatched=${diagnostics.sessionsMatched} / scanned=${diagnostics.sessionsScanned} / otherRepo=${diagnostics.sessionsSkippedOtherRepo} / old=${diagnostics.sessionsSkippedOld} / skippedSymlinks=${diagnostics.skippedSymlinks} / skippedLarge=${diagnostics.skippedLargeFiles} / skippedBudget=${diagnostics.skippedBudgetFiles} / deepDirs=${diagnostics.skippedDeepDirs} / truncated=${diagnostics.truncatedRecords} / readErrors=${diagnostics.readErrors} / unparsedLines=${diagnostics.unparsedLines}`,
  );
  console.log('');
  console.log('| 順位 | Score | ファイル | Git変更 | 読込 | 再読 | 編集失敗 | R1超過 |');
  console.log('|---:|---:|---|---:|---:|---:|---:|---:|');
  report.topFiles.forEach((r, i) => {
    const r1 = r.r1Overage > 0 ? `+${r.r1Overage} (${r.r1Lines}/${r.r1Cap})` : '—';
    console.log(
      `| ${i + 1} | ${r.score} | \`${r.path}\` | ${r.gitCommits} | ${r.reads} | ${r.rereads} | ${r.editFailures} | ${r1} |`,
    );
  });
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
