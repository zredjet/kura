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
import { createHash } from 'node:crypto';
import {
  closeSync,
  constants as fsConstants,
  existsSync,
  fstatSync,
  lstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  unlinkSync,
  writeSync,
} from 'node:fs';
import { homedir } from 'node:os';
import { basename, dirname, extname, isAbsolute, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { CAPS, classifyLineCategory, countLines, countRustProdLines } from './check-ratchet.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const ALLOWED_EXTS = new Set(['.jsonl', '.json']);
export const MAX_LOG_FILE_BYTES = 10 * 1024 * 1024;
export const MAX_TOTAL_LOG_FILES = 2000;
export const MAX_TOTAL_LOG_BYTES = 128 * 1024 * 1024;
const MAX_SCAN_DEPTH = 6;
const MAX_RECORD_NODES = 8000;
const MAX_JSON_ARG_BYTES = 256 * 1024;
export const FRICTION_CACHE_PARSER_VERSION = 3;

const READ_TOOL_RE = /^(?:read_file|view_file|Read|read|open_file)$/i;
const EDIT_TOOL_RE =
  /^(?:edit_file|replace_file_content|multi_replace_file_content|Edit|MultiEdit|apply_patch|write_to_file|write_file)$/i;

/** `.gemini/antigravity/brain` 配下で非トランスクリプト資産として枝刈りするディレクトリ名。 */
const AGY_PRUNE_DIRS = new Set(['steps', 'scratch', 'artifacts', 'browser_sandbox']);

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
  let noCache = false;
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
    else if (a === '--no-cache') noCache = true;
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
  return { gitOnly, days, top, jsonOut, noCache, help, logDirs };
}

function stripFileUrl(raw) {
  if (typeof raw !== 'string') return '';
  let s = raw.trim();
  // Antigravity compact transcript.jsonl は tool_calls[].args の文字列値を JSON 文字列リテラル
  // （例: "\"/path/to/file\""）として格納するため、外側の引用符を安全にアンラップする
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    try {
      const unwrapped = JSON.parse(s);
      if (typeof unwrapped === 'string') s = unwrapped.trim();
    } catch {
      s = s.slice(1, -1).trim();
    }
  }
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

function utcDayKey(tsMs) {
  const d = new Date(Number.isFinite(tsMs) ? tsMs : 0);
  return d.toISOString().slice(0, 10);
}

function bumpDayBucket(byDay, dayKey, kind, rel) {
  let bucket = byDay.get(dayKey);
  if (!bucket) {
    bucket = { reads: new Map(), editFailures: new Map() };
    byDay.set(dayKey, bucket);
  }
  const target = kind === 'read' ? bucket.reads : bucket.editFailures;
  target.set(rel, (target.get(rel) ?? 0) + 1);
}

function parseToolParams(node) {
  if (node.input && typeof node.input === 'object') return node.input;
  if (node.args && typeof node.args === 'object') return node.args;
  if (node.arguments && typeof node.arguments === 'object') return node.arguments;
  // Codex CLI function_call 形式：arguments が JSON エンコード文字列
  if (
    typeof node.arguments === 'string' &&
    node.arguments.length > 0 &&
    node.arguments.length <= MAX_JSON_ARG_BYTES
  ) {
    const trimmed = node.arguments.trim();
    if (trimmed.startsWith('{') && trimmed.endsWith('}')) {
      try {
        const parsed = JSON.parse(trimmed);
        if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) return parsed;
      } catch {
        return null;
      }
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
    const nodeDay = nodeTs != null ? utcDayKey(nodeTs) : null;
    if (nodeDay != null && (state.maxEventDay == null || nodeDay > state.maxEventDay)) {
      state.maxEventDay = nodeDay;
    }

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

    const cutoffDay = cutoffMs != null ? utcDayKey(cutoffMs) : null;
    const withinWindow = cutoffDay == null || (nodeDay != null && nodeDay >= cutoffDay);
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
    const callIds = [
      ...new Set(
        [node.id, node.call_id, node.tool_use_id].filter(
          (v) => typeof v === 'string' && v.length > 0,
        ),
      ),
    ];
    const params = parseToolParams(node);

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
      const rel = normalizeTrackedPath(rawPath, repoRoots, trackedSet, state.activeRepoCwd);
      if (rel) {
        const dayKey = utcDayKey(nodeTs ?? fallbackMs);
        if (READ_TOOL_RE.test(toolName)) {
          bumpDayBucket(state.byDay, dayKey, 'read', rel);
          if (withinWindow) {
            state.reads.set(rel, (state.reads.get(rel) ?? 0) + 1);
          }
        } else if (EDIT_TOOL_RE.test(toolName)) {
          const callRecord = { rel, dayKey, counted: false };
          if (callIds.length > 0) {
            for (const cid of callIds) {
              state.editCallPaths.set(cid, callRecord);
            }
          } else {
            state.unlinkedEditCalls = (state.unlinkedEditCalls ?? 0) + 1;
          }
          const inlineFailed =
            node.is_error === true ||
            node.status === 'error' ||
            node.ok === false ||
            (typeof node.error === 'string' && node.error.length > 0);
          if (inlineFailed && !callRecord.counted) {
            callRecord.counted = true;
            bumpDayBucket(state.byDay, dayKey, 'editFailure', rel);
            if (withinWindow) {
              state.editFailures.set(rel, (state.editFailures.get(rel) ?? 0) + 1);
            }
          }
        }
      }
    }

    // tool result 候補（tool_use_id / call_id / id 紐付けで編集失敗を重複なく 1 回だけカウント）
    if (!handledAsToolCall) {
      const resultIds = [node.tool_use_id, node.call_id, node.id].filter(
        (v) => typeof v === 'string' && v.length > 0,
      );
      const isFailedResult = node.is_error === true || node.status === 'error' || node.ok === false;
      const matchedRecord = resultIds.map((cid) => state.editCallPaths.get(cid)).find(Boolean);
      if (matchedRecord && isFailedResult) {
        if (!matchedRecord.counted) {
          matchedRecord.counted = true;
          const failDay = nodeTs != null ? utcDayKey(nodeTs) : matchedRecord.dayKey;
          bumpDayBucket(state.byDay, failDay, 'editFailure', matchedRecord.rel);
          if (withinWindow) {
            state.editFailures.set(
              matchedRecord.rel,
              (state.editFailures.get(matchedRecord.rel) ?? 0) + 1,
            );
          }
        }
      } else if (resultIds.length === 0 && isFailedResult && node.type === 'tool_result') {
        if (diagnostics) {
          diagnostics.uncorrelatableEvents = (diagnostics.uncorrelatableEvents ?? 0) + 1;
        }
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

/** ディレクトリ種別を判定する（既定プロバイダごとの事前フィルタ用）。 */
export function classifyLogSource(dirPath) {
  const norm = resolve(dirPath).replace(/\\/g, '/');
  if (norm.endsWith('/.gemini/antigravity/brain') || norm.includes('/.gemini/antigravity/brain/')) {
    return 'antigravity';
  }
  if (norm.endsWith('/.claude/projects') || norm.includes('/.claude/projects/')) {
    return 'claude';
  }
  if (norm.endsWith('/.codex/sessions') || norm.includes('/.codex/sessions/')) {
    return 'codex';
  }
  return 'generic';
}

/**
 * Claude Code の `~/.claude/projects/<encoded-path>` ディレクトリ名が対象リポジトリ
 * （worktree および配下サブディレクトリを含む）の候補か判定する。
 * 兄弟接頭辞の厳密除外は後段 `analyzeSessionLogFile` の構造化 `cwd`/パス検査で行う。
 */
export function claudeProjectDirMatchesRepo(dirName, repoRoots) {
  if (!repoRoots || repoRoots.length === 0) return true;
  for (const rawRoot of repoRoots) {
    if (!rawRoot) continue;
    const cleaned = rawRoot.replace(/\/+$/, '');
    if (!cleaned) continue;
    const encoded = cleaned.replace(/[^A-Za-z0-9]/g, '-');
    if (dirName === encoded || dirName.startsWith(`${encoded}-`)) {
      return true;
    }
  }
  return false;
}

function shouldDescendDir(sourceKind, dirName, depth, repoRoots) {
  if (sourceKind === 'antigravity' && AGY_PRUNE_DIRS.has(dirName)) {
    return false;
  }
  if (sourceKind === 'claude' && depth === 0 && !claudeProjectDirMatchesRepo(dirName, repoRoots)) {
    return false;
  }
  return true;
}

function isEligibleLogFile(sourceKind, fileName) {
  const lower = fileName.toLowerCase();
  if (sourceKind === 'antigravity') {
    // `.system_generated/logs/transcript.jsonl` のみ対象とし、巨大重複 `transcript_full.jsonl` や非ログ JSON を除外
    return lower === 'transcript.jsonl';
  }
  if (sourceKind === 'claude' || sourceKind === 'codex') {
    return extname(lower) === '.jsonl';
  }
  return ALLOWED_EXTS.has(extname(lower));
}

/**
 * 発見 → ソース別事前フィルタ → グローバル `mtimeMs` 降順ソート → 予算割当の 4 段で
 * シンボリックリンク非追従の安全ログファイル一覧を収集する。
 * 明示指定（`strictMissingDirs: true`）で存在しない・読めない場合は例外送出。
 */
export function collectSafeLogFiles(dirs, diagnostics, optsOrMaxBytes = MAX_LOG_FILE_BYTES) {
  const opts =
    typeof optsOrMaxBytes === 'number' ? { maxBytes: optsOrMaxBytes } : (optsOrMaxBytes ?? {});
  const maxBytes = opts.maxBytes ?? MAX_LOG_FILE_BYTES;
  const maxFiles = opts.maxFiles ?? MAX_TOTAL_LOG_FILES;
  const maxTotalBytes = opts.maxTotalBytes ?? MAX_TOTAL_LOG_BYTES;
  const strictMissingDirs = opts.strictMissingDirs === true;
  const sourceOverrides = opts.sourceKinds ?? null;
  const repoRoots = opts.repoRoots ?? null;

  const candidates = [];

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

    const sourceKind = sourceOverrides?.[dir] ?? classifyLogSource(dir);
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
          if (!shouldDescendDir(sourceKind, name, depth, repoRoots)) {
            diagnostics.prunedDirs = (diagnostics.prunedDirs ?? 0) + 1;
            continue;
          }
          stack.push({ p: full, depth: depth + 1 });
        } else if (st.isFile()) {
          if (!isEligibleLogFile(sourceKind, name)) continue;
          if (st.size > maxBytes) {
            diagnostics.skippedLargeFiles = (diagnostics.skippedLargeFiles ?? 0) + 1;
            continue;
          }
          candidates.push({ path: full, size: st.size, mtimeMs: st.mtimeMs });
        }
      }
    }
  }

  // 新着優先で予算を割り当てる（mtimeMs 降順・同値はパス昇順で決定論的）
  candidates.sort((a, b) => b.mtimeMs - a.mtimeMs || a.path.localeCompare(b.path));

  const files = [];
  let totalBytes = 0;
  for (const c of candidates) {
    if (files.length >= maxFiles || totalBytes + c.size > maxTotalBytes) {
      diagnostics.skippedBudgetFiles = (diagnostics.skippedBudgetFiles ?? 0) + 1;
      continue;
    }
    totalBytes += c.size;
    files.push(c.path);
  }
  return files;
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
    return opts.includeCacheSummary
      ? {
          cacheEntry: {
            mtimeMs: st.mtimeMs,
            ctimeMs: st.ctimeMs,
            ino: st.ino,
            size: st.size,
            repoMatch: false,
            maxEventDay: null,
            byDay: {},
          },
          metrics: null,
        }
      : null;
  }

  const state = {
    reads: new Map(),
    editFailures: new Map(),
    byDay: new Map(),
    editCallPaths: new Map(),
    sawAnyStructuredCwd: false,
    belongsViaCwd: false,
    sawForeignCwd: false,
    belongsViaToolPath: false,
    activeRepoCwd: null,
    sawInWindowEvent: false,
    maxEventDay: null,
    unlinkedEditCalls: 0,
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
    return opts.includeCacheSummary
      ? {
          cacheEntry: {
            mtimeMs: st.mtimeMs,
            ctimeMs: st.ctimeMs,
            ino: st.ino,
            size: st.size,
            repoMatch: false,
            maxEventDay: null,
            byDay: {},
          },
          metrics: null,
        }
      : null;
  }

  if (state.unlinkedEditCalls > 0) {
    diagnostics.unlinkedEditCalls = (diagnostics.unlinkedEditCalls ?? 0) + state.unlinkedEditCalls;
  }

  const serializedByDay = {};
  for (const [dayKey, bucket] of state.byDay.entries()) {
    serializedByDay[dayKey] = {
      reads: Object.fromEntries(bucket.reads.entries()),
      editFailures: Object.fromEntries(bucket.editFailures.entries()),
    };
  }
  const cacheEntry = {
    mtimeMs: st.mtimeMs,
    ctimeMs: st.ctimeMs,
    ino: st.ino,
    size: st.size,
    repoMatch: true,
    maxEventDay: state.maxEventDay,
    byDay: serializedByDay,
  };

  if (cutoffMs != null && !state.sawInWindowEvent) {
    diagnostics.sessionsSkippedOld = (diagnostics.sessionsSkippedOld ?? 0) + 1;
    return opts.includeCacheSummary ? { cacheEntry, metrics: null } : null;
  }

  diagnostics.sessionsMatched = (diagnostics.sessionsMatched ?? 0) + 1;

  const metrics = {
    reads: state.reads,
    editFailures: state.editFailures,
  };
  return opts.includeCacheSummary ? { cacheEntry, metrics } : metrics;
}

/** プライバシー・ウィンドウ安全な増分キャッシュキーを生成する（ホスト生パスは SHA-256 化、追跡集合は参照時に絞る）。 */
export function computeFrictionCacheKey({ fileRealPath, repoRoots }) {
  const h = createHash('sha256');
  h.update(`v${FRICTION_CACHE_PARSER_VERSION}\0`);
  h.update([...repoRoots].sort().join('\0'));
  h.update('\0file\0');
  h.update(fileRealPath);
  return h.digest('hex');
}

/** キャッシュエントリから指定カットオフ UTC 日以降の集計を復元する（`--no-cache` と厳密等価）。 */
export function metricsFromCacheEntry(entry, cutoffMs, trackedSet = null) {
  if (!entry || !entry.repoMatch) return null;
  const cutoffDay = cutoffMs != null ? utcDayKey(cutoffMs) : null;
  const effectiveMaxDay =
    typeof entry.maxEventDay === 'string'
      ? entry.maxEventDay
      : entry.mtimeMs != null
        ? utcDayKey(entry.mtimeMs)
        : null;
  if (cutoffDay != null && (effectiveMaxDay == null || effectiveMaxDay < cutoffDay)) {
    return null;
  }
  const reads = new Map();
  const editFailures = new Map();
  for (const [dayKey, bucket] of Object.entries(entry.byDay ?? {})) {
    if (cutoffDay != null && dayKey < cutoffDay) continue;
    for (const [rel, n] of Object.entries(bucket.reads ?? {})) {
      if (trackedSet && !trackedSet.has(rel)) continue;
      if (typeof n !== 'number' || !Number.isSafeInteger(n) || n <= 0) continue;
      reads.set(rel, (reads.get(rel) ?? 0) + n);
    }
    for (const [rel, n] of Object.entries(bucket.editFailures ?? {})) {
      if (trackedSet && !trackedSet.has(rel)) continue;
      if (typeof n !== 'number' || !Number.isSafeInteger(n) || n <= 0) continue;
      editFailures.set(rel, (editFailures.get(rel) ?? 0) + n);
    }
  }
  return { reads, editFailures };
}

export function defaultCachePath() {
  return (
    process.env.KURA_FRICTION_CACHE || join(homedir(), '.cache/kura/friction-ledger-cache-v3.json')
  );
}

function isValidCountMap(obj) {
  if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return false;
  for (const v of Object.values(obj)) {
    if (typeof v !== 'number' || !Number.isSafeInteger(v) || v < 0) return false;
  }
  return true;
}

function isValidCacheEntry(entry) {
  if (!entry || typeof entry !== 'object' || Array.isArray(entry)) return false;
  if (
    typeof entry.mtimeMs !== 'number' ||
    !Number.isFinite(entry.mtimeMs) ||
    typeof entry.size !== 'number' ||
    !Number.isSafeInteger(entry.size) ||
    entry.size < 0 ||
    typeof entry.repoMatch !== 'boolean'
  ) {
    return false;
  }
  if (
    entry.maxEventDay !== null &&
    entry.maxEventDay !== undefined &&
    typeof entry.maxEventDay !== 'string'
  ) {
    return false;
  }
  if (!entry.byDay || typeof entry.byDay !== 'object' || Array.isArray(entry.byDay)) return false;
  for (const bucket of Object.values(entry.byDay)) {
    if (!bucket || typeof bucket !== 'object' || Array.isArray(bucket)) return false;
    if (!isValidCountMap(bucket.reads) || !isValidCountMap(bucket.editFailures)) return false;
  }
  return true;
}

/** `O_NOFOLLOW` で増分キャッシュを安全に読み込み、スキーマ違反エントリを破棄する。 */
export function loadFrictionCache(cachePath) {
  let fd;
  try {
    fd = openSync(cachePath, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW ?? 0));
    const st = fstatSync(fd);
    if (!st.isFile() || st.size > 32 * 1024 * 1024)
      return { version: FRICTION_CACHE_PARSER_VERSION, entries: {} };
    const parsed = JSON.parse(readFileSync(fd, 'utf8'));
    if (
      parsed &&
      parsed.version === FRICTION_CACHE_PARSER_VERSION &&
      parsed.entries &&
      typeof parsed.entries === 'object' &&
      !Array.isArray(parsed.entries)
    ) {
      const cleanEntries = {};
      for (const [k, v] of Object.entries(parsed.entries)) {
        if (isValidCacheEntry(v)) cleanEntries[k] = v;
      }
      return { version: FRICTION_CACHE_PARSER_VERSION, entries: cleanEntries };
    }
  } catch {
    // 未生成または破損キャッシュは無視して再計算
  } finally {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore
      }
    }
  }
  return { version: FRICTION_CACHE_PARSER_VERSION, entries: {} };
}

/** `0700` ディレクトリ＋`O_CREAT|O_EXCL|O_NOFOLLOW` (`0600`) 一時ファイル→原子的 `rename` でキャッシュ保存。 */
export function saveFrictionCache(cachePath, cacheObj) {
  const dir = dirname(cachePath);
  mkdirSync(dir, { recursive: true, mode: 0o700 });
  const tmpPath = join(dir, `.${basename(cachePath)}.tmp-${process.pid}-${Date.now()}`);
  let fd;
  try {
    const flags =
      fsConstants.O_WRONLY |
      fsConstants.O_CREAT |
      fsConstants.O_EXCL |
      (fsConstants.O_NOFOLLOW ?? 0);
    fd = openSync(tmpPath, flags, 0o600);
    writeSync(fd, JSON.stringify(cacheObj), undefined, 'utf8');
    closeSync(fd);
    fd = undefined;
    renameSync(tmpPath, cachePath);
  } catch {
    if (fd !== undefined) {
      try {
        closeSync(fd);
      } catch {
        // ignore
      }
    }
    try {
      unlinkSync(tmpPath);
    } catch {
      // ignore
    }
  }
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
    cacheHits: 0,
    prunedDirs: 0,
    skippedSymlinks: 0,
    skippedNonDirs: 0,
    skippedLargeFiles: 0,
    skippedDeepDirs: 0,
    skippedBudgetFiles: 0,
    truncatedRecords: 0,
    uncorrelatableEvents: 0,
    unlinkedEditCalls: 0,
    readErrors: 0,
    unparsedLines: 0,
  };

  const sessionMetricsList = [];
  if (!opts.gitOnly) {
    const explicit = opts.logDirs.length > 0;
    const dirs = explicit ? opts.logDirs : defaultLogDirs();
    let logFiles;
    try {
      logFiles = collectSafeLogFiles(dirs, diagnostics, {
        strictMissingDirs: explicit,
        repoRoots: explicit ? null : repoRoots,
      });
    } catch (err) {
      console.error(`[friction:report] ログディレクトリエラー: ${err.message}`);
      process.exit(1);
    }
    const cutoffMs = Date.now() - opts.days * 86_400_000;
    const cachePath = defaultCachePath();
    const cache = opts.noCache ? null : loadFrictionCache(cachePath);
    const seenCacheKeys = new Set();
    let cacheDirty = false;

    for (const f of logFiles) {
      let cacheKey = null;
      if (cache) {
        try {
          const st = lstatSync(f);
          if (!st.isSymbolicLink() && st.isFile()) {
            cacheKey = computeFrictionCacheKey({
              fileRealPath: realpathSync(f),
              repoRoots,
            });
            seenCacheKeys.add(cacheKey);
            const hit = cache.entries[cacheKey];
            if (
              hit &&
              hit.mtimeMs === st.mtimeMs &&
              hit.size === st.size &&
              hit.ino === st.ino &&
              hit.ctimeMs === st.ctimeMs
            ) {
              diagnostics.sessionsScanned++;
              diagnostics.cacheHits++;
              if (!hit.repoMatch) {
                diagnostics.sessionsSkippedOtherRepo++;
                continue;
              }
              const restored = metricsFromCacheEntry(hit, cutoffMs, trackedSet);
              if (restored) {
                diagnostics.sessionsMatched++;
                sessionMetricsList.push(restored);
              } else {
                diagnostics.sessionsSkippedOld++;
              }
              continue;
            }
          }
        } catch {
          // キャッシュ照会エラー時は通常解析へフォールバック
        }
      }

      const analyzed = analyzeSessionLogFile(f, repoRoots, trackedSet, diagnostics, {
        cutoffMs,
        includeCacheSummary: Boolean(cache && cacheKey),
      });
      if (
        cache &&
        cacheKey &&
        analyzed &&
        typeof analyzed === 'object' &&
        'cacheEntry' in analyzed
      ) {
        cache.entries[cacheKey] = analyzed.cacheEntry;
        cacheDirty = true;
        if (analyzed.metrics) sessionMetricsList.push(analyzed.metrics);
      } else if (analyzed) {
        sessionMetricsList.push(analyzed);
      }
    }

    if (cache && !explicit) {
      for (const existingKey of Object.keys(cache.entries)) {
        if (!seenCacheKeys.has(existingKey)) {
          delete cache.entries[existingKey];
          cacheDirty = true;
        }
      }
    }
    if (cache && cacheDirty) {
      saveFrictionCache(cachePath, cache);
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
    `診断: sessionsMatched=${diagnostics.sessionsMatched} / scanned=${diagnostics.sessionsScanned} / cacheHits=${diagnostics.cacheHits} / otherRepo=${diagnostics.sessionsSkippedOtherRepo} / old=${diagnostics.sessionsSkippedOld} / prunedDirs=${diagnostics.prunedDirs} / skippedSymlinks=${diagnostics.skippedSymlinks} / skippedLarge=${diagnostics.skippedLargeFiles} / skippedBudget=${diagnostics.skippedBudgetFiles} / deepDirs=${diagnostics.skippedDeepDirs} / truncated=${diagnostics.truncatedRecords} / uncorrelatable=${diagnostics.uncorrelatableEvents} / readErrors=${diagnostics.readErrors} / unparsedLines=${diagnostics.unparsedLines}`,
  );
  if (diagnostics.mode === 'git+logs' && diagnostics.sessionsMatched === 0) {
    console.warn(
      `警告: 対象リポジトリに一致するセッションログが 0 件でした（scanned=${diagnostics.sessionsScanned}, otherRepo=${diagnostics.sessionsSkippedOtherRepo}, skippedBudget=${diagnostics.skippedBudgetFiles}, old=${diagnostics.sessionsSkippedOld}）。--days の拡大や --log-dir の確認を検討してください。`,
    );
  }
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
