/**
 * ドキュメント索引生成・整合検査 CLI（`SPEC-DEV-003`・ADR-299）。
 *
 * - 旧 `docs/decisions.md`（ADR-01〜296・凍結済み）をバッククォート／エスケープ考慮パーサで全 296 件解析
 * - 新形式 `docs/decisions/NNNN-*.md`（YAML フロントマター）を厳密検証（正規 ID・数値一意・`superseded_by` 非循環＆active 終端・`related_paths` リポジトリ内実在）
 * - 現行仕様 `docs/current/*.md`（`SPEC-*` ID・`adrs`・`related_paths`）を解析し、コード／テスト／Swift／スキル内の `SPEC-*` タグを逆引き検証
 * - 決定的に `docs/decisions/INDEX.md`（旧 ADR への逆引き置換リンク含む）と `docs/current/SPEC_INDEX.md`（行番号なし・ファイル単位で安定）を生成・鮮度チェック
 *
 *   node scripts/docs-index.mjs          # 索引を生成・更新
 *   node scripts/docs-index.mjs --check  # 整合検証＋鮮度チェック（CI / /verify 用）
 */

import { execFileSync } from 'node:child_process';
import {
  existsSync,
  lstatSync,
  readdirSync,
  readFileSync,
  realpathSync,
  writeFileSync,
} from 'node:fs';
import { dirname, isAbsolute, join, normalize, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const LEGACY_DECISIONS_REL = 'docs/decisions.md';
const DECISIONS_DIR_REL = 'docs/decisions';
const CURRENT_DIR_REL = 'docs/current';
const DECISIONS_INDEX_REL = 'docs/decisions/INDEX.md';
const SPEC_INDEX_REL = 'docs/current/SPEC_INDEX.md';

export const EXPECTED_LEGACY_ADR_COUNT = 296;
export const SPEC_ID_RE = /\bSPEC-[A-Z]+-\d{3}\b/g;

export function normalizeLf(text) {
  return text.replace(/\r\n/g, '\n');
}

function isStrictIsoDate(dateStr) {
  if (typeof dateStr !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(dateStr)) return false;
  const ms = Date.parse(`${dateStr}T00:00:00Z`);
  if (Number.isNaN(ms)) return false;
  return new Date(ms).toISOString().slice(0, 10) === dateStr;
}

/** `related_paths` がリポジトリ外のトラバーサル（`..`・絶対パス・`.`）を含まない正規相対パスか検証する。 */
export function isSafeRepoRelPath(relPath) {
  if (typeof relPath !== 'string' || relPath.trim() === '') return false;
  if (isAbsolute(relPath) || relPath.includes('\0') || relPath.includes('\\')) return false;
  const cleaned = relPath.replace(/\/+$/, '');
  if (cleaned === '' || cleaned === '.') return false;
  const norm = normalize(cleaned);
  if (norm === '.' || norm === '..' || norm.startsWith('../')) return false;
  return true;
}

/**
 * バッククォート（複数連打含む）および `\|` エスケープを考慮して Markdown テーブル行をセル配列へ分割する。
 */
export function splitMarkdownTableRow(line) {
  let s = line.trim();
  if (!s.startsWith('|')) return [];
  s = s.slice(1);
  if (s.endsWith('|') && !s.endsWith('\\|')) {
    s = s.slice(0, -1);
  }

  const cells = [];
  let cur = '';
  let i = 0;
  let codeTicks = 0;

  while (i < s.length) {
    const ch = s[i];
    if (ch === '`') {
      let run = 0;
      while (i + run < s.length && s[i + run] === '`') run++;
      if (codeTicks === 0) {
        codeTicks = run;
      } else if (codeTicks === run) {
        codeTicks = 0;
      }
      cur += s.slice(i, i + run);
      i += run;
      continue;
    }
    if (ch === '\\' && s[i + 1] === '|') {
      // コードスパン内外ともいったん生の `|` に正規化し、再出力時に 1 回だけエスケープする（ADR-78 の `\\|` 崩れ防止）
      cur += '|';
      i += 2;
      continue;
    }
    if (codeTicks === 0 && ch === '|') {
      cells.push(cur.trim());
      cur = '';
      i++;
      continue;
    }
    cur += ch;
    i++;
  }
  cells.push(cur.trim());
  return cells;
}

/**
 * 1 行要約を GFM テーブル安全な文字列へ整形・切り詰めする。
 * - `|` は必ず 1 回だけ `\|` へエスケープ（二重エスケープ `\\|` を作らない）
 * - 切り詰め位置がバッククォートや `**` の途中になった場合はスパンを閉じて `…` を付ける
 * - 末尾が単独の `\` で切れて後続文字を壊さないようにする
 */
export function summarizeLegacyDecision(text, maxLen = 96) {
  const flat = text.replace(/\s+/g, ' ').trim();
  let cut = flat;
  let truncated = false;
  if (cut.length > maxLen) {
    cut = cut.slice(0, maxLen - 1);
    truncated = true;
  }
  // 末尾の孤立バックスラッシュを除去
  while (cut.endsWith('\\')) {
    cut = cut.slice(0, -1);
  }
  // 開いたままのインラインコードスパンを閉じる
  let openTickRun = 0;
  for (let i = 0; i < cut.length;) {
    if (cut[i] === '`') {
      let run = 0;
      while (i + run < cut.length && cut[i + run] === '`') run++;
      if (openTickRun === 0) openTickRun = run;
      else if (openTickRun === run) openTickRun = 0;
      i += run;
    } else {
      i++;
    }
  }
  if (openTickRun > 0) {
    const opener = '`'.repeat(openTickRun);
    if (cut.endsWith(opener)) {
      // 開きバッククォート直後で切れた場合は空の `` を作らず（2連開き誤認防止）開き側を削る
      cut = cut.slice(0, -openTickRun);
    } else {
      cut += opener;
    }
  }
  // コードスパン外の開いたままの `**` を閉じる
  let boldOpen = false;
  let inCode = 0;
  for (let i = 0; i < cut.length;) {
    if (cut[i] === '`') {
      let run = 0;
      while (i + run < cut.length && cut[i + run] === '`') run++;
      if (inCode === 0) inCode = run;
      else if (inCode === run) inCode = 0;
      i += run;
    } else if (inCode === 0 && cut[i] === '*' && cut[i + 1] === '*') {
      boldOpen = !boldOpen;
      i += 2;
    } else {
      i++;
    }
  }
  if (boldOpen) {
    if (cut.endsWith('**')) cut = cut.slice(0, -2);
    else if (cut.endsWith('*')) cut = `${cut.slice(0, -1)}**`;
    else cut += '**';
  }
  // 生の `|` を GFM テーブル用に 1 回だけエスケープ（既存の `\|` があれば先に `|` へ戻す）
  const escaped = cut.replace(/\\\|/g, '|').replace(/\|/g, '\\|');
  return truncated ? `${escaped}…` : escaped;
}

/** 旧 `docs/decisions.md` の全 ADR-01〜296 行を解析する。 */
export function parseLegacyDecisions(content) {
  const lines = normalizeLf(content).split('\n');
  const rows = [];
  const errors = [];
  const seenNum = new Set();

  for (let idx = 0; idx < lines.length; idx++) {
    const line = lines[idx];
    if (!/^\|\s*ADR-\d+/.test(line)) continue;
    const cells = splitMarkdownTableRow(line);
    if (cells.length < 2) {
      errors.push(`${LEGACY_DECISIONS_REL}:${idx + 1}: テーブル列数が不足しています`);
      continue;
    }
    const idMatch = /^ADR-(\d+)$/.exec(cells[0]);
    if (!idMatch) {
      errors.push(`${LEGACY_DECISIONS_REL}:${idx + 1}: 不正な ADR ID です: ${cells[0]}`);
      continue;
    }
    const id = cells[0];
    const num = Number.parseInt(idMatch[1], 10);
    if (seenNum.has(num)) {
      errors.push(`${LEGACY_DECISIONS_REL}:${idx + 1}: 重複した ADR 番号です: ${id}`);
      continue;
    }
    seenNum.add(num);
    rows.push({
      id,
      num,
      title: summarizeLegacyDecision(cells[1]),
      status: 'legacy',
      date: null,
      supersedes: [],
      supersededBy: null,
      specs: [],
      relatedPaths: [],
      file: `${LEGACY_DECISIONS_REL}#L${idx + 1}`,
      columnCount: cells.length,
    });
  }

  return { rows, errors };
}

function stripYamlInlineComment(val) {
  let quote = null;
  for (let i = 0; i < val.length; i++) {
    const ch = val[i];
    if (quote) {
      if (ch === '\\' && quote === '"') i++;
      else if (ch === quote) quote = null;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === '#' && (i === 0 || /\s/.test(val[i - 1]))) {
      return val.slice(0, i).trim();
    }
  }
  return val.trim();
}

function parseScalar(raw, relPath) {
  const s = stripYamlInlineComment(raw);
  if (s === '' || s === 'null' || s === '~') return null;
  if (s === 'true') return true;
  if (s === 'false') return false;
  if ((s.startsWith('"') && s.endsWith('"')) || (s.startsWith("'") && s.endsWith("'"))) {
    return s.slice(1, -1);
  }
  if (s.startsWith('[') || s.startsWith('{')) {
    throw new Error(`${relPath}: 未対応のインライン YAML 構文です: ${raw}`);
  }
  return s;
}

function parseInlineArray(val, relPath) {
  const inner = val.slice(1, -1).trim();
  if (inner === '') return [];
  const items = [];
  let cur = '';
  let quote = null;
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (quote) {
      cur += ch;
      if (ch === '\\' && quote === '"') {
        cur += inner[++i] ?? '';
      } else if (ch === quote) {
        quote = null;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
      cur += ch;
    } else if (ch === ',') {
      items.push(parseScalar(cur, relPath));
      cur = '';
    } else {
      cur += ch;
    }
  }
  if (quote) {
    throw new Error(`${relPath}: フロントマター配列の引用符が閉じていません: ${val}`);
  }
  items.push(parseScalar(cur, relPath));
  return items;
}

/** 依存ゼロの厳密な YAML フロントマター解析（重複キー・不正インライン構文・空キーを正確処理）。 */
export function parseFrontmatter(content, relPath) {
  const lf = normalizeLf(content);
  if (!lf.startsWith('---\n')) {
    throw new Error(`${relPath}: 先頭に YAML フロントマター（---）がありません`);
  }
  const rest = lf.slice(4);
  const closeMatch = /^(?:---\n|---$)|\n---(?:\n|$)/.exec(rest);
  if (!closeMatch) {
    throw new Error(`${relPath}: YAML フロントマターの閉じ（---）がありません`);
  }
  const raw = closeMatch.index === 0 ? '' : rest.slice(0, closeMatch.index);
  const body = rest.slice(closeMatch.index + closeMatch[0].length);
  const data = {};
  const pendingEmptyKeys = new Set();
  let currentKey = null;

  for (const rawLine of raw.split('\n')) {
    const line = rawLine.trimEnd();
    if (line.trim() === '' || line.trim().startsWith('#')) continue;

    const listMatch = /^\s+-\s+(.*)$/.exec(line);
    if (listMatch) {
      if (!currentKey) {
        throw new Error(`${relPath}: フロントマター配列の親キーがありません: ${line}`);
      }
      if (pendingEmptyKeys.has(currentKey)) {
        data[currentKey] = [];
        pendingEmptyKeys.delete(currentKey);
      }
      if (!Array.isArray(data[currentKey])) {
        throw new Error(`${relPath}: スカラーキー ${currentKey} に配列要素を続けられません`);
      }
      data[currentKey].push(parseScalar(listMatch[1], relPath));
      continue;
    }

    currentKey = null;
    const kvMatch = /^([A-Za-z0-9_]+):\s*(.*)$/.exec(line);
    if (!kvMatch) {
      throw new Error(`${relPath}: フロントマター行を解釈できません: ${line}`);
    }
    const key = kvMatch[1];
    if (Object.prototype.hasOwnProperty.call(data, key)) {
      throw new Error(`${relPath}: フロントマターキーが重複しています: ${key}`);
    }
    const val = stripYamlInlineComment(kvMatch[2]);
    if (val === '') {
      // 後続に `- item` が来なければ null、来れば配列へ昇格する
      data[key] = null;
      pendingEmptyKeys.add(key);
      currentKey = key;
    } else if (val.startsWith('[') && val.endsWith(']')) {
      data[key] = parseInlineArray(val, relPath);
    } else {
      data[key] = parseScalar(val, relPath);
    }
  }
  return { data, body };
}

function requireStringArray(data, key, relPath) {
  if (!Object.prototype.hasOwnProperty.call(data, key)) {
    throw new Error(`${relPath}: 必須キー ${key} がありません`);
  }
  const val = data[key];
  if (!Array.isArray(val)) {
    throw new Error(
      `${relPath}: ${key} は配列である必要があります（実際: ${JSON.stringify(val)}）`,
    );
  }
  for (const item of val) {
    if (typeof item !== 'string' || item.trim() === '') {
      throw new Error(`${relPath}: ${key} の要素は空でない文字列にしてください`);
    }
  }
  return val;
}

/** 構造化 ADR（`docs/decisions/NNNN-*.md`）1 件を厳密に解析する。 */
export function parseStructuredAdr(relPath, content) {
  const fileName = relPath.split('/').pop();
  const fnMatch = /^(\d{4})-[a-z0-9-]+\.md$/.exec(fileName);
  if (!fnMatch) {
    throw new Error(`${relPath}: ADR ファイル名は NNNN-<slug>.md 形式にしてください`);
  }
  const fileNum = Number.parseInt(fnMatch[1], 10);
  const { data, body } = parseFrontmatter(content, relPath);

  const canonicalId = `ADR-${fileNum}`;
  if (data.id !== canonicalId) {
    throw new Error(
      `${relPath}: id はゼロ埋めなしの正規形式 ${canonicalId} にしてください（実際: ${String(data.id)}）`,
    );
  }
  const validStatuses = new Set(['active', 'superseded', 'deprecated']);
  if (!validStatuses.has(data.status)) {
    throw new Error(
      `${relPath}: status は active / superseded / deprecated のいずれかにしてください（${String(data.status)}）`,
    );
  }
  if (typeof data.title !== 'string' || data.title.trim() === '') {
    throw new Error(`${relPath}: title が空です`);
  }
  if (!isStrictIsoDate(data.date)) {
    throw new Error(
      `${relPath}: date は実在する YYYY-MM-DD 日付にしてください（${String(data.date)}）`,
    );
  }
  if (!Object.prototype.hasOwnProperty.call(data, 'superseded_by')) {
    throw new Error(`${relPath}: 必須キー superseded_by がありません（未置換時は null）`);
  }
  if (data.superseded_by !== null && typeof data.superseded_by !== 'string') {
    throw new Error(`${relPath}: superseded_by は null または ADR ID 文字列にしてください`);
  }

  return {
    id: canonicalId,
    num: fileNum,
    title: data.title.trim(),
    status: data.status,
    date: data.date,
    supersedes: requireStringArray(data, 'supersedes', relPath),
    supersededBy: data.superseded_by,
    specs: requireStringArray(data, 'specs', relPath),
    relatedPaths: requireStringArray(data, 'related_paths', relPath),
    file: relPath,
    body,
  };
}

/** 現行仕様（`docs/current/*.md`）1 件を厳密に解析する。 */
export function parseCurrentSpec(relPath, content) {
  const { data, body } = parseFrontmatter(content, relPath);
  if (typeof data.id !== 'string' || data.id.trim() === '') {
    throw new Error(`${relPath}: id が空です`);
  }
  if (typeof data.title !== 'string' || data.title.trim() === '') {
    throw new Error(`${relPath}: title が空です`);
  }
  const validStatuses = new Set(['active', 'deprecated']);
  if (!validStatuses.has(data.status)) {
    throw new Error(`${relPath}: status は active / deprecated にしてください`);
  }
  if (!isStrictIsoDate(data.updated)) {
    throw new Error(
      `${relPath}: updated は実在する YYYY-MM-DD 日付にしてください（${String(data.updated)}）`,
    );
  }
  const specIds = requireStringArray(data, 'spec_ids', relPath);
  for (const sid of specIds) {
    if (!/^SPEC-[A-Z]+-\d{3}$/.test(sid)) {
      throw new Error(`${relPath}: 不正な spec_id です: ${sid}`);
    }
  }
  return {
    id: data.id.trim(),
    title: data.title.trim(),
    status: data.status,
    updated: data.updated,
    specIds,
    adrs: requireStringArray(data, 'adrs', relPath),
    relatedPaths: requireStringArray(data, 'related_paths', relPath),
    file: relPath,
    body,
  };
}

/** 構造化 ADR・現行仕様・コード内 SPEC タグの整合性を検証し、索引テキストを合成する（純粋関数）。 */
export function buildDocsIndexes({
  legacyContent,
  structuredAdrFiles,
  currentSpecFiles,
  codeFileMap,
  pathExists,
  expectedLegacyCount = EXPECTED_LEGACY_ADR_COUNT,
}) {
  const errors = [];

  // 1. 旧 docs/decisions.md 解析
  const legacy = parseLegacyDecisions(legacyContent);
  errors.push(...legacy.errors);
  if (legacy.rows.length !== expectedLegacyCount) {
    errors.push(
      `${LEGACY_DECISIONS_REL}: 解析件数が期待と一致しません（期待 ${expectedLegacyCount} 件, 実際 ${legacy.rows.length} 件）`,
    );
  }

  // 2. 新形式 ADR 解析
  const structuredAdrs = [];
  for (const [rel, content] of Object.entries(structuredAdrFiles).sort(([a], [b]) =>
    a.localeCompare(b),
  )) {
    try {
      structuredAdrs.push(parseStructuredAdr(rel, content));
    } catch (e) {
      errors.push(e.message);
    }
  }

  // 全 ADR ID 数値一意チェック（旧 ADR-01〜296 と構造化 ADR-297+ を統一管理）
  const adrById = new Map();
  const adrByNum = new Map();
  for (const row of [...legacy.rows, ...structuredAdrs]) {
    if (adrByNum.has(row.num)) {
      errors.push(
        `ADR 番号が重複しています: ${row.id} (${adrByNum.get(row.num).file} と ${row.file})`,
      );
    } else {
      adrByNum.set(row.num, row);
      adrById.set(row.id, row);
    }
  }

  // 3. 現行仕様解析（ドキュメント ID 一意性 + SPEC ID 一意性 + related_paths 安全性）
  const currentSpecs = [];
  const docIdSeen = new Map();
  const specRegistry = new Map(); // SPEC-XXX-NNN -> { specDoc, status, refFiles: Set }
  for (const [rel, content] of Object.entries(currentSpecFiles).sort(([a], [b]) =>
    a.localeCompare(b),
  )) {
    let spec;
    try {
      spec = parseCurrentSpec(rel, content);
    } catch (e) {
      errors.push(e.message);
      continue;
    }
    if (docIdSeen.has(spec.id)) {
      errors.push(
        `現行仕様の id が重複しています: ${spec.id} (${docIdSeen.get(spec.id)} と ${rel})`,
      );
    } else {
      docIdSeen.set(spec.id, rel);
    }
    currentSpecs.push(spec);
    for (const sid of spec.specIds) {
      if (specRegistry.has(sid)) {
        errors.push(
          `SPEC ID が重複しています: ${sid} (${specRegistry.get(sid).specDoc.file} と ${rel})`,
        );
      } else {
        specRegistry.set(sid, { specDoc: spec, status: spec.status, refFiles: new Set() });
      }
      if (!spec.body.includes(sid)) {
        errors.push(`${rel}: フロントマターの ${sid} が本文に見出し/記述されていません`);
      }
    }
    for (const adrId of spec.adrs) {
      if (!adrById.has(adrId)) {
        errors.push(`${rel}: 存在しない ADR を参照しています: ${adrId}`);
      }
    }
    for (const p of spec.relatedPaths) {
      if (!isSafeRepoRelPath(p)) {
        errors.push(`${rel}: related_paths にリポジトリ外/不正パスがあります: ${p}`);
      } else if (!pathExists(p)) {
        errors.push(`${rel}: related_paths が存在しません: ${p}`);
      }
    }
  }

  // 現行仕様本文中の未宣言 SPEC-* を検証
  for (const spec of currentSpecs) {
    const bodyMatches = new Set(spec.body.match(SPEC_ID_RE) ?? []);
    for (const sid of bodyMatches) {
      if (!specRegistry.has(sid)) {
        errors.push(`${spec.file}: 本文に未登録の SPEC ID があります: ${sid}`);
      }
    }
  }

  // 4. 構造化 ADR の相互参照・非循環・終端 active・逆引き supersedes・本文 SPEC-* 検証
  const legacySupersededBy = new Map(); // legacy ADR id -> [ADR-NNN...]
  for (const adr of structuredAdrs) {
    if (adr.status === 'superseded' && !adr.supersededBy) {
      errors.push(`${adr.file}: status が superseded ですが superseded_by が未指定です`);
    }
    if (adr.status === 'active' && adr.supersededBy) {
      errors.push(
        `${adr.file}: status が active なのに superseded_by（${adr.supersededBy}）が指定されています`,
      );
    }
    if (adr.supersededBy) {
      if (!adrById.has(adr.supersededBy)) {
        errors.push(`${adr.file}: superseded_by が存在しません: ${adr.supersededBy}`);
      } else {
        const visited = new Set([adr.id]);
        let cur = adr.supersededBy;
        let cyclic = false;
        let terminal = null;
        while (cur) {
          if (visited.has(cur)) {
            errors.push(
              `${adr.file}: superseded_by に循環参照があります（${[...visited, cur].join(' -> ')}）`,
            );
            cyclic = true;
            break;
          }
          visited.add(cur);
          terminal = adrById.get(cur);
          cur = terminal?.supersededBy ?? null;
        }
        if (!cyclic && terminal && terminal.status !== 'active') {
          errors.push(
            `${adr.file}: superseded_by の到達先 ${terminal.id} が active ではありません（status=${terminal.status}）`,
          );
        }
      }
    }
    for (const sup of adr.supersedes) {
      if (sup === adr.id) {
        errors.push(`${adr.file}: supersedes に自分自身（${sup}）を指定できません`);
      } else if (!adrById.has(sup)) {
        errors.push(`${adr.file}: supersedes が存在しません: ${sup}`);
      } else if (adrById.get(sup).status === 'legacy') {
        const arr = legacySupersededBy.get(sup) ?? [];
        arr.push(adr.id);
        legacySupersededBy.set(sup, arr);
      }
    }
    for (const sid of adr.specs) {
      const entry = specRegistry.get(sid);
      if (!entry) {
        errors.push(`${adr.file}: 存在しない SPEC ID を参照しています: ${sid}`);
      } else if (entry.status !== 'active' && adr.status === 'active') {
        errors.push(`${adr.file}: active な ADR が非 active の SPEC を参照しています: ${sid}`);
      }
    }
    // ADR 本文中の SPEC-* も実在検証
    const bodySpecs = new Set(adr.body.match(SPEC_ID_RE) ?? []);
    for (const sid of bodySpecs) {
      if (!specRegistry.has(sid)) {
        errors.push(`${adr.file}: 本文に未定義の SPEC ID があります: ${sid}`);
      }
    }
    for (const p of adr.relatedPaths) {
      if (!isSafeRepoRelPath(p)) {
        errors.push(`${adr.file}: related_paths にリポジトリ外/不正パスがあります: ${p}`);
      } else if (!pathExists(p)) {
        errors.push(`${adr.file}: related_paths が存在しません: ${p}`);
      }
    }
  }

  // 5. コード・テスト・スクリプト・Swift・スキル内の SPEC-* タグ逆引きと実在／active 検証
  for (const [rel, content] of Object.entries(codeFileMap).sort(([a], [b]) => a.localeCompare(b))) {
    const lines = normalizeLf(content).split('\n');
    for (let i = 0; i < lines.length; i++) {
      const matches = lines[i].match(SPEC_ID_RE);
      if (!matches) continue;
      for (const sid of new Set(matches)) {
        const entry = specRegistry.get(sid);
        if (!entry) {
          errors.push(`${rel}:${i + 1}: 未定義の SPEC ID を参照しています: ${sid}`);
        } else if (entry.status !== 'active') {
          errors.push(
            `${rel}:${i + 1}: 非 active の SPEC ID を参照しています: ${sid} (${entry.status})`,
          );
        } else {
          // 索引にはファイル単位で記録し、無関係な行挿入による CI 揺れを防ぐ（エラーには行番号を出す）
          entry.refFiles.add(rel);
        }
      }
    }
  }

  // 6. 決定的 Markdown 生成
  const decisionsIndexMd = renderDecisionsIndex(structuredAdrs, legacy.rows, legacySupersededBy);
  const specIndexMd = renderSpecIndex(currentSpecs, specRegistry);

  return {
    errors,
    decisionsIndexMd,
    specIndexMd,
    stats: {
      legacyAdrs: legacy.rows.length,
      structuredAdrs: structuredAdrs.length,
      currentSpecs: currentSpecs.length,
      specIds: specRegistry.size,
    },
  };
}

function renderDecisionsIndex(structuredAdrs, legacyRows, legacySupersededBy) {
  const lines = [
    '<!-- AUTO-GENERATED by `pnpm run docs:index` (scripts/docs-index.mjs). DO NOT EDIT MANUALLY. -->',
    '',
    '# 設計判断（ADR）統合索引',
    '',
    `- **構造化 ADR（ADR-297 以降）**: ${structuredAdrs.length} 件（\`docs/decisions/NNNN-*.md\`）`,
    `- **凍結済み旧 ADR（ADR-01〜296）**: ${legacyRows.length} 件（[\`docs/decisions.md\`](../decisions.md)）`,
    '',
    '## 構造化 ADR（ADR-297 以降）',
    '',
    '| ID | 状態 | 日付 | タイトル | 関連仕様 | 置換関係 |',
    '|---|---|---|---|---|---|',
  ];

  const sortedStructured = [...structuredAdrs].sort((a, b) => a.num - b.num);
  for (const a of sortedStructured) {
    const relLink = a.file.replace(/^docs\/decisions\//, '');
    const specs = a.specs.length > 0 ? a.specs.map((s) => `\`${s}\``).join(', ') : '—';
    const rel = a.supersededBy
      ? `→ ${a.supersededBy}`
      : a.supersedes.length > 0
        ? `← ${a.supersedes.join(', ')}`
        : '—';
    lines.push(
      `| [${a.id}](${relLink}) | \`${a.status}\` | ${a.date} | ${a.title.replace(/\|/g, '\\|')} | ${specs} | ${rel} |`,
    );
  }

  lines.push(
    '',
    '## 凍結済み旧 ADR（ADR-01〜296）',
    '',
    '| ID | 状態 | 要約 | 原文 |',
    '|---|---|---|---|',
  );
  const sortedLegacy = [...legacyRows].sort((a, b) => a.num - b.num);
  for (const r of sortedLegacy) {
    const anchor = r.file.replace(/^docs\//, '../');
    const replacedBy = legacySupersededBy.get(r.id);
    const stateCell =
      replacedBy && replacedBy.length > 0 ? `\`legacy\` (→ ${replacedBy.join(', ')})` : '`legacy`';
    lines.push(`| ${r.id} | ${stateCell} | ${r.title} | [decisions.md](${anchor}) |`);
  }
  lines.push('');
  return lines.join('\n');
}

function renderSpecIndex(currentSpecs, specRegistry) {
  const lines = [
    '<!-- AUTO-GENERATED by `pnpm run docs:index` (scripts/docs-index.mjs). DO NOT EDIT MANUALLY. -->',
    '',
    '# 現行仕様（`SPEC-*`）自動逆引き索引',
    '',
    `- **現行仕様ドキュメント**: ${currentSpecs.length} 件`,
    `- **登録仕様 ID**: ${specRegistry.size} 件`,
    '',
    '## 仕様ドキュメント一覧',
    '',
    '| ID | 状態 | 更新日 | タイトル | 仕様 ID | 関連 ADR |',
    '|---|---|---|---|---|---|',
  ];

  const sortedDocs = [...currentSpecs].sort((a, b) => a.id.localeCompare(b.id));
  for (const d of sortedDocs) {
    const relLink = d.file.replace(/^docs\/current\//, '');
    const sids = d.specIds.map((s) => `\`${s}\``).join(', ');
    const adrs = d.adrs.join(', ') || '—';
    lines.push(
      `| [${d.id}](${relLink}) | \`${d.status}\` | ${d.updated} | ${d.title.replace(/\|/g, '\\|')} | ${sids} | ${adrs} |`,
    );
  }

  lines.push(
    '',
    '## 仕様 ID 逆引き（コード・テスト・スクリプト参照）',
    '',
    '| 仕様 ID | 状態 | 正本仕様 | 参照ファイル |',
    '|---|---|---|---|',
  );

  for (const sid of [...specRegistry.keys()].sort()) {
    const entry = specRegistry.get(sid);
    const relLink = entry.specDoc.file.replace(/^docs\/current\//, '');
    const sortedRefs = [...entry.refFiles].sort();
    const refs = sortedRefs.length > 0 ? sortedRefs.map((r) => `\`${r}\``).join('<br>') : '—';
    lines.push(
      `| \`${sid}\` | \`${entry.status}\` | [${entry.specDoc.id}](${relLink}) | ${refs} |`,
    );
  }
  lines.push('');
  return lines.join('\n');
}

function assertSafeDirWithinRoot(root, relSegments) {
  const realRoot = realpathSync(root);
  let cur = root;
  for (let i = 0; i < relSegments.length; i++) {
    cur = join(cur, relSegments[i]);
    const relLabel = relSegments.slice(0, i + 1).join('/');
    let st;
    try {
      st = lstatSync(cur);
    } catch (err) {
      if (err && err.code === 'ENOENT') return null;
      throw err;
    }
    if (st.isSymbolicLink()) {
      throw new Error(`${relLabel}: シンボリックリンクは許可されていません`);
    }
    if (!st.isDirectory()) {
      throw new Error(`${relLabel}: ディレクトリである必要があります`);
    }
  }
  const realDir = realpathSync(cur);
  if (realDir !== realRoot && !realDir.startsWith(`${realRoot}/`)) {
    throw new Error(`${relSegments.join('/')}: リポジトリ外を参照しています`);
  }
  return cur;
}

/**
 * `docs/current/` 配下の現行仕様 Markdown を再帰走査してリポジトリ相対パス一覧（ソート済み）を返す。
 * 親ディレクトリを含むシンボリックリンク（壊れたリンク含む）はすべて拒否（fail-closed）し、
 * 直下の `SPEC_INDEX.md`・`README.md` は除外する。
 */
export function listCurrentSpecFiles(root = ROOT) {
  const curDir = assertSafeDirWithinRoot(root, ['docs', 'current']);
  if (!curDir) return [];
  const results = [];
  const walk = (absDir, relPrefix) => {
    for (const entry of readdirSync(absDir, { withFileTypes: true }).sort((a, b) =>
      a.name.localeCompare(b.name),
    )) {
      const rel = `${relPrefix}/${entry.name}`;
      const abs = join(absDir, entry.name);
      if (entry.isSymbolicLink() || lstatSync(abs).isSymbolicLink()) {
        throw new Error(`${rel}: シンボリックリンクは許可されていません`);
      }
      if (entry.isDirectory()) {
        walk(abs, rel);
      } else if (entry.isFile()) {
        if (!entry.name.endsWith('.md')) continue;
        if (rel === SPEC_INDEX_REL || rel === `${CURRENT_DIR_REL}/README.md`) continue;
        results.push(rel);
      }
    }
  };
  walk(curDir, CURRENT_DIR_REL);
  return results.sort();
}

export function loadWorkspaceDocsInput(root = ROOT) {
  const legacyContent = readFileSync(join(root, LEGACY_DECISIONS_REL), 'utf8');

  const structuredAdrFiles = {};
  const decDir = assertSafeDirWithinRoot(root, ['docs', 'decisions']);
  if (decDir) {
    for (const entry of readdirSync(decDir, { withFileTypes: true }).sort((a, b) =>
      a.name.localeCompare(b.name),
    )) {
      const name = entry.name;
      const rel = `${DECISIONS_DIR_REL}/${name}`;
      const abs = join(decDir, name);
      if (entry.isSymbolicLink() || lstatSync(abs).isSymbolicLink()) {
        throw new Error(`${rel}: シンボリックリンクは許可されていません`);
      }
      if (!entry.isFile() || !name.endsWith('.md') || name === 'INDEX.md' || name === 'README.md') {
        continue;
      }
      structuredAdrFiles[rel] = readFileSync(abs, 'utf8');
    }
  }

  const currentSpecFiles = {};
  for (const rel of listCurrentSpecFiles(root)) {
    currentSpecFiles[rel] = readFileSync(join(root, rel), 'utf8');
  }

  const allFiles = execFileSync(
    'git',
    ['ls-files', '-z', '--cached', '--others', '--exclude-standard'],
    {
      cwd: root,
      encoding: 'utf8',
      maxBuffer: 32 * 1024 * 1024,
    },
  )
    .split('\0')
    .filter(
      (p) => p.length > 0 && !p.startsWith('.claude/worktrees/') && existsSync(join(root, p)),
    );

  const codeFileMap = {};
  for (const rel of allFiles) {
    if (
      rel === DECISIONS_INDEX_REL ||
      rel === SPEC_INDEX_REL ||
      rel === LEGACY_DECISIONS_REL ||
      rel.startsWith('docs/current/') ||
      rel.startsWith('docs/archive/') ||
      rel.startsWith('docs/decisions/')
    ) {
      continue;
    }
    const isClaudePolicy =
      (rel.startsWith('.claude/skills/') || rel.startsWith('.claude/rules/')) &&
      rel.endsWith('.md');
    if (
      isClaudePolicy ||
      rel.endsWith('.rs') ||
      rel.endsWith('.swift') ||
      rel.endsWith('.ts') ||
      rel.endsWith('.tsx') ||
      rel.endsWith('.mjs') ||
      rel.endsWith('.sh') ||
      rel.endsWith('.yml') ||
      rel.endsWith('.yaml')
    ) {
      codeFileMap[rel] = readFileSync(join(root, rel), 'utf8');
    }
  }

  const absRoot = realpathSync(root);
  const pathExists = (p) => {
    if (!isSafeRepoRelPath(p)) return false;
    const candidate = resolve(absRoot, p);
    const relCheck = relative(absRoot, candidate);
    if (relCheck === '' || relCheck.startsWith('..') || isAbsolute(relCheck)) return false;
    if (!existsSync(candidate)) return false;
    try {
      const realCandidate = realpathSync(candidate);
      return realCandidate === absRoot || realCandidate.startsWith(`${absRoot}/`);
    } catch {
      return false;
    }
  };

  return {
    legacyContent,
    structuredAdrFiles,
    currentSpecFiles,
    codeFileMap,
    pathExists,
  };
}

function main() {
  const checkMode = process.argv.includes('--check');
  const input = loadWorkspaceDocsInput(ROOT);
  const result = buildDocsIndexes(input);

  if (result.errors.length > 0) {
    console.error(`ドキュメント整合エラー（${result.errors.length} 件）:`);
    for (const err of result.errors) {
      console.error(`  - ${err}`);
    }
    process.exit(1);
  }

  const targets = [
    [DECISIONS_INDEX_REL, result.decisionsIndexMd],
    [SPEC_INDEX_REL, result.specIndexMd],
  ];

  if (checkMode) {
    const stale = [];
    for (const [rel, expected] of targets) {
      const abs = join(ROOT, rel);
      const actual = existsSync(abs) ? normalizeLf(readFileSync(abs, 'utf8')) : null;
      if (actual !== expected) stale.push(rel);
    }
    if (stale.length > 0) {
      console.error(
        `ドキュメント索引が最新ではありません（\`pnpm run docs:index\` を実行してください）: ${stale.join(', ')}`,
      );
      process.exit(1);
    }
    console.log(
      `ドキュメント整合・索引: OK（旧ADR=${result.stats.legacyAdrs}, 構造化ADR=${result.stats.structuredAdrs}, 現行仕様=${result.stats.currentSpecs}, SPEC ID=${result.stats.specIds}）`,
    );
    return;
  }

  for (const [rel, content] of targets) {
    writeFileSync(join(ROOT, rel), content, 'utf8');
  }
  console.log(
    `ドキュメント索引を更新しました（旧ADR=${result.stats.legacyAdrs}, 構造化ADR=${result.stats.structuredAdrs}, 現行仕様=${result.stats.currentSpecs}, SPEC ID=${result.stats.specIds}）`,
  );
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
