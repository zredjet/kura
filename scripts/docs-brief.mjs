/**
 * AI / 開発者向け最小コンテキストブリーフ生成 CLI（ADR-299・ADR-302）。
 *
 * 変更対象ファイルまたは `--feature <domain>` から、関連する現行仕様（`docs/current/**`）・
 * 有効 ADR（`docs/decisions/`）・推奨フォーカス検証コマンド・構造ラチェット上限（R1/R5/R8）・
 * 関連テストを 4.5 KB 上限の Markdown ブリーフに要約出力する（節ごと上限配分で末尾欠落を防止）。
 *
 *   node scripts/docs-brief.mjs src/ipc/bench.ts Cargo.toml
 *   node scripts/docs-brief.mjs --diff
 *   node scripts/docs-brief.mjs --base main
 *   node scripts/docs-brief.mjs --feature editor-audio
 */

import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { basename, dirname, extname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { listCurrentSpecFiles, parseCurrentSpec, parseStructuredAdr } from './docs-index.mjs';
import { loadFocusMap, matchFocusPattern, planChangedVerification } from './verify-focus.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
export const MAX_BRIEF_BYTES = 4500;
const MAX_LISTED_PATHS = 20;
const MAX_RATCHET_NOTES = 12;
const MAX_RELATED_TESTS = 12;

/**
 * パス `target` が `relatedPath`（完全一致またはディレクトリ接頭辞）と関連するか判定する。
 * 無関係な兄弟ファイルの巻き込みを防ぐため、同一ディレクトリ一致は行わず、
 * ディレクトリ単位の関連は `related_paths` にディレクトリパス（例: `src/ipc/`）を明示する。
 */
export function pathMatches(target, relatedPath) {
  const t = target.replace(/^\.\//, '').replace(/\/+$/, '');
  const r = relatedPath.replace(/^\.\//, '').replace(/\/+$/, '');
  if (!t || !r) return false;
  return t === r || t.startsWith(`${r}/`) || r.startsWith(`${t}/`);
}

/** 変更ファイルに対する関連テストファイル候補を既知リポジトリファイル集合から探索する。 */
export function findRelatedTests(targetPaths, allRepoFiles) {
  const repoSet = new Set(allRepoFiles);
  const found = new Set();

  for (const t of targetPaths) {
    if (
      t.endsWith('.test.ts') ||
      t.endsWith('.test.tsx') ||
      t.endsWith('.dom.test.ts') ||
      t.endsWith('.test.mjs') ||
      t.endsWith('_tests.rs')
    ) {
      if (repoSet.has(t)) found.add(t);
      continue;
    }
    const ext = extname(t);
    const stem = t.slice(0, t.length - ext.length);
    const candidates =
      ext === '.mjs'
        ? [`${stem}.test.mjs`]
        : ext === '.ts' || ext === '.tsx'
          ? [`${stem}.test.ts`, `${stem}.dom.test.ts`, `${stem}.test.tsx`]
          : ext === '.rs'
            ? [`${stem}_tests.rs`, join(dirname(t), `${basename(stem)}_tests.rs`)]
            : [];
    for (const c of candidates) {
      if (repoSet.has(c)) found.add(c);
    }
  }
  return [...found].sort();
}

function sliceUtf8ToBytes(text, maxBytes) {
  if (maxBytes <= 0) return '';
  if (Buffer.byteLength(text, 'utf8') <= maxBytes) return text;
  let out = '';
  let bytes = 0;
  for (const ch of text) {
    const cb = Buffer.byteLength(ch, 'utf8');
    if (bytes + cb > maxBytes) break;
    out += ch;
    bytes += cb;
  }
  return out;
}

function summarizePaths(paths, requestedFeatures = [], maxLineBytes = 420) {
  const prefix =
    requestedFeatures.length > 0
      ? [`対象ドメイン（\`--feature\`）: ${requestedFeatures.map((f) => `\`${f}\``).join(', ')}`]
      : [];
  if (paths.length === 0) return [...prefix, '対象ファイル（0 件）: （なし）'];

  if (paths.length <= MAX_LISTED_PATHS) {
    const singleLine = `対象ファイル（${paths.length} 件）: ${paths.map((p) => `\`${p}\``).join(', ')}`;
    if (Buffer.byteLength(singleLine, 'utf8') <= maxLineBytes) {
      return [...prefix, singleLine];
    }
    // 1 行に収まらない 9〜20 件は 1 行 1 パス形式（または上位領域要約）にして全欠落を防ぐ
    const lines = [...prefix, `対象ファイル（${paths.length} 件）:`];
    for (const p of paths) {
      lines.push(`- \`${p}\``);
    }
    return lines;
  }

  const byDir = new Map();
  for (const p of paths) {
    const segs = p.split('/');
    const key = segs.length >= 2 ? `${segs[0]}/${segs[1]}/` : `${segs[0]}`;
    byDir.set(key, (byDir.get(key) ?? 0) + 1);
  }
  const topDirs = [...byDir.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .slice(0, 6)
    .map(([d, n]) => `\`${d}\` (${n})`)
    .join(', ');
  const sample = paths
    .slice(0, 4)
    .map((p) => `\`${p}\``)
    .join(', ');
  return [
    ...prefix,
    `対象ファイル（${paths.length} 件・上位領域）: ${topDirs}`,
    `先頭サンプル: ${sample} …ほか ${paths.length - 4} 件`,
  ];
}

function capSectionUtf8(text, maxBytes, notice) {
  if (maxBytes <= 0) return '';
  if (Buffer.byteLength(text, 'utf8') <= maxBytes) return text;
  const suffix = `\n${notice}\n`;
  const suffixBytes = Buffer.byteLength(suffix, 'utf8');
  if (suffixBytes >= maxBytes) {
    return sliceUtf8ToBytes(notice, maxBytes);
  }
  const budget = maxBytes - suffixBytes;
  const lines = text.split('\n');
  let out = '';
  for (const line of lines) {
    const next = out ? `${out}\n${line}` : line;
    if (Buffer.byteLength(next, 'utf8') > budget) {
      if (!out) {
        out = sliceUtf8ToBytes(line, budget);
      }
      break;
    }
    out = next;
  }
  return `${out}${suffix}`;
}

function truncateUtf8(text, maxBytes) {
  return capSectionUtf8(
    text,
    maxBytes,
    '…（4.5 KB 上限により末尾を省略しました。対象ファイルを絞って再実行してください）',
  );
}

/** `verify-focus-map.json` のドメイン名一覧から対象パスを展開する。 */
export function expandFeaturePaths(featureNames, focusMap, allRepoFiles = []) {
  const domains = focusMap?.domains ?? {};
  const available = Object.keys(domains).sort();
  const expanded = [];
  for (const name of featureNames) {
    if (!Object.hasOwn(domains, name)) {
      throw new Error(`未知の --feature ドメインです: ${name}（候補: ${available.join(', ')}）`);
    }
    const spec = domains[name];
    for (const pat of spec.paths ?? []) {
      const patMatched = [];
      for (const file of allRepoFiles) {
        if (matchFocusPattern(file, pat)) patMatched.push(file);
      }
      if (patMatched.length > 0) {
        expanded.push(...patMatched);
      } else {
        // テストや空リポジトリでも仕様・ラチェットと照合できるよう非グロブ接頭辞も補完する
        const plain = pat.replace(/\*.*$/, '').replace(/\/+$/, '');
        if (plain) expanded.push(plain);
      }
    }
  }
  return [...new Set(expanded)].sort();
}

function buildFocusSection(normalized, focusMap, requestedFeatures) {
  const lines = ['## 推奨フォーカス検証コマンド', ''];
  const uniqRequested = [...new Set(requestedFeatures)].sort();

  if (!focusMap) {
    if (uniqRequested.length > 0) {
      lines.push(`- 開発反復: \`pnpm run verify:focus ${uniqRequested.join(' ')}\``);
      lines.push('- 完了前最終ゲート: フル `/verify`（省略禁止）');
    } else {
      lines.push('- 差分自動検証: `pnpm run verify:changed`（最終ゲートはフル `/verify`）');
    }
    lines.push('');
    return lines.join('\n');
  }

  if (normalized.length === 0) {
    if (uniqRequested.length > 0) {
      lines.push(`- 開発反復: \`pnpm run verify:focus ${uniqRequested.join(' ')}\``);
      lines.push('- 完了前最終ゲート: フル `/verify`（省略禁止）');
    } else {
      lines.push('- 差分自動検証: `pnpm run verify:changed`（最終ゲートはフル `/verify`）');
    }
    lines.push('');
    return lines.join('\n');
  }

  const plan = planChangedVerification(normalized, focusMap);
  const matchedDomains = [...new Set([...(plan.plan?.domains ?? []), ...uniqRequested])].sort();

  if (plan.escalated) {
    const escalatedItems = [
      ...(plan.escalatedPaths ?? []).map((e) => e.path),
      ...(plan.unmatchedPaths ?? []),
    ];
    const reasonsPreview = escalatedItems
      .slice(0, 4)
      .map((p) => `\`${p}\``)
      .join(', ');
    const more = escalatedItems.length > 4 ? ` ほか ${escalatedItems.length - 4} 件` : '';
    const hasHub = (plan.escalatedPaths ?? []).length > 0;
    const hasUnmatched = (plan.unmatchedPaths ?? []).length > 0;
    const label =
      hasHub && hasUnmatched
        ? '横断ハブ・未登録パス変更を検出'
        : hasHub
          ? '横断ハブ変更を検出'
          : '未登録パス変更を検出';
    lines.push(`- ${label}（${reasonsPreview}${more}）: **フル \`/verify\` を推奨**`);
    if (matchedDomains.length > 0) {
      lines.push(`- 該当ドメイン反復用: \`pnpm run verify:focus ${matchedDomains.join(' ')}\``);
    }
  } else if (matchedDomains.length > 0) {
    lines.push(`- 開発反復: \`pnpm run verify:focus ${matchedDomains.join(' ')}\``);
    lines.push('- 差分自動検証: `pnpm run verify:changed`（最終ゲートはフル `/verify`）');
  } else {
    lines.push('- 該当フォーカスドメインなし: `pnpm run verify:changed` またはフル `/verify`');
  }
  lines.push('');
  return lines.join('\n');
}

function buildRatchetLines(normalized, baselines) {
  const lineCounts = baselines?.lineCounts ?? {};
  const coreMac = baselines?.coreMacosCfg ?? {};
  const editorCoupling = baselines?.editorRuntimeCoreCoupling ?? {};

  const entries = [];
  for (const t of normalized) {
    const r1 = Object.hasOwn(lineCounts, t) ? lineCounts[t] : null;
    const r5 = Object.hasOwn(coreMac, t) ? coreMac[t] : null;
    const r8 = Object.hasOwn(editorCoupling, t) ? editorCoupling[t] : null;
    if (r1 == null && r5 == null && r8 == null) continue;
    const tags = [];
    if (r1 != null) tags.push(`R1 行数上限 **${r1} 行**`);
    if (r5 != null) tags.push(`R5 macOS cfg 上限 **${r5} 件**`);
    if (r8 != null) tags.push(`R8 DB/Library 結合上限 **${r8} 件**`);
    entries.push({
      path: t,
      hasR1: r1 != null,
      hasR5: r5 != null,
      hasR8: r8 != null,
      line: `- \`${t}\`: ${tags.join(' / ')}（純増禁止）`,
    });
  }

  const ratchetLines = ['## 構造ラチェット上限（該当ファイル）', ''];
  if (entries.length === 0) {
    ratchetLines.push(
      '- 既存超過ベースライン該当なし（新規上限: Rust 本番 800 / Rust テスト 1000 / TS 本番 500 / TS テスト 800 / 新規 docs 300）。',
    );
    ratchetLines.push('');
    return ratchetLines;
  }

  // R5 / R8 該当ファイルが大量の R1 ファイルに埋もれないよう優先表示し、省略時はカテゴリ別残数を明示する
  const prioritized = [
    ...entries.filter((e) => e.hasR5 || e.hasR8),
    ...entries.filter((e) => !e.hasR5 && !e.hasR8),
  ];
  const shown = prioritized.slice(0, MAX_RATCHET_NOTES);
  const omitted = prioritized.slice(MAX_RATCHET_NOTES);
  for (const e of shown) {
    ratchetLines.push(e.line);
  }
  if (omitted.length > 0) {
    const omitParts = [];
    const r1Omit = omitted.filter((e) => e.hasR1).length;
    const r5Omit = omitted.filter((e) => e.hasR5).length;
    const r8Omit = omitted.filter((e) => e.hasR8).length;
    if (r1Omit > 0) omitParts.push(`R1=${r1Omit}`);
    if (r5Omit > 0) omitParts.push(`R5=${r5Omit}`);
    if (r8Omit > 0) omitParts.push(`R8=${r8Omit}`);
    ratchetLines.push(`- …ほか ${omitted.length} ファイル（${omitParts.join(', ')}）`);
  }
  ratchetLines.push('');
  return ratchetLines;
}

/** 変更ファイル群から最小ブリーフ Markdown を合成する（純粋関数・節ごと上限配分・4.5 KB 上限）。 */
export function synthesizeBrief({
  targetPaths,
  currentSpecs,
  structuredAdrs,
  baselines,
  allRepoFiles = [],
  focusMap = null,
  requestedFeatures = [],
  maxBytes = MAX_BRIEF_BYTES,
}) {
  const normalized = [...new Set(targetPaths.map((p) => p.replace(/^\.\//, '')))].sort();

  const matchedSpecs = currentSpecs.filter(
    (spec) =>
      spec.status === 'active' &&
      normalized.some((t) => t === spec.file || spec.relatedPaths.some((rp) => pathMatches(t, rp))),
  );
  const matchedSpecIds = new Set(matchedSpecs.flatMap((s) => s.specIds));
  const matchedSpecAdrIds = new Set(matchedSpecs.flatMap((s) => s.adrs ?? []));

  const matchedAdrs = structuredAdrs.filter(
    (adr) =>
      adr.status === 'active' &&
      (normalized.some(
        (t) => t === adr.file || adr.relatedPaths.some((rp) => pathMatches(t, rp)),
      ) ||
        adr.specs.some((sid) => matchedSpecIds.has(sid)) ||
        matchedSpecAdrIds.has(adr.id)),
  );

  const relatedTests = findRelatedTests(normalized, allRepoFiles);

  // maxBytes が既定 4.5 KB より小さい場合も比率で縮小し、末尾のラチェット節が欠落しないよう配分する
  const scale = Math.min(1, Math.max(0.2, maxBytes / MAX_BRIEF_BYTES));
  const headerBudget = Math.floor(550 * scale);
  const focusBudget = Math.floor(450 * scale);
  const ratchetBudget = Math.floor(950 * scale);
  const testBudget = Math.floor(600 * scale);
  const adrBudget = Math.floor(800 * scale);

  const headerRaw = [
    '# Kura 変更コンテキストブリーフ',
    '',
    ...summarizePaths(normalized, requestedFeatures, Math.max(160, headerBudget - 120)),
    '',
  ].join('\n');
  const headerSec = capSectionUtf8(headerRaw, headerBudget, '…（対象ファイル一覧を省略）');

  const focusSec = capSectionUtf8(
    buildFocusSection(normalized, focusMap, requestedFeatures),
    focusBudget,
    '…（検証コマンドの一部を省略）',
  );

  const ratchetSec = capSectionUtf8(
    buildRatchetLines(normalized, baselines).join('\n'),
    ratchetBudget,
    '- …（ラチェット上限の一部を省略）',
  );

  const testLines = ['## 関連テスト', ''];
  if (relatedTests.length === 0) {
    testLines.push('- 直接対応するテストファイルは検出されませんでした。');
  } else {
    for (const tf of relatedTests.slice(0, MAX_RELATED_TESTS)) {
      testLines.push(`- \`${tf}\``);
    }
    if (relatedTests.length > MAX_RELATED_TESTS) {
      testLines.push(`- …ほか ${relatedTests.length - MAX_RELATED_TESTS} 件`);
    }
  }
  testLines.push('');
  const testSec = capSectionUtf8(testLines.join('\n'), testBudget, '- …（関連テストの一部を省略）');

  const adrLines = ['## 関連する有効 ADR（`docs/decisions/`）', ''];
  if (matchedAdrs.length === 0) {
    adrLines.push(
      '- 該当する構造化 ADR はありません（旧 ADR は `docs/decisions/INDEX.md` を検索してください）。',
    );
  } else {
    for (const a of matchedAdrs) {
      adrLines.push(`- **${a.id}**（\`${a.file}\`, ${a.date}）: ${a.title}`);
    }
  }
  adrLines.push('');
  const adrSec = capSectionUtf8(adrLines.join('\n'), adrBudget, '- …（関連 ADR の一部を省略）');

  // 残余予算を現行仕様セクションへ割り当て、全体が maxBytes 以内に収まるよう保証する
  const fixedBytes =
    Buffer.byteLength(headerSec, 'utf8') +
    Buffer.byteLength(focusSec, 'utf8') +
    Buffer.byteLength(adrSec, 'utf8') +
    Buffer.byteLength(testSec, 'utf8') +
    Buffer.byteLength(ratchetSec, 'utf8') +
    32;
  const specBudget = Math.max(Math.floor(240 * scale), maxBytes - fixedBytes);

  const specLines = ['## 該当する現行仕様（`docs/current/`）', ''];
  if (matchedSpecs.length === 0) {
    specLines.push(
      '- 直接一致する `docs/current/` 仕様はありません（`CLAUDE.md` および関連 `docs/*.md` を確認してください）。',
    );
  } else {
    for (const s of matchedSpecs) {
      specLines.push(`### ${s.title}（\`${s.file}\`）`);
      specLines.push(`- 仕様 ID: ${s.specIds.map((id) => `\`${id}\``).join(', ')}`);
      specLines.push(`- 関連 ADR: ${s.adrs.join(', ') || '—'}`);
      const headings = s.body
        .split('\n')
        .filter((l) => l.startsWith('## '))
        .slice(0, 6);
      for (const h of headings) {
        specLines.push(`  - ${h.replace(/^##\s+/, '')}`);
      }
      specLines.push('');
    }
  }
  const specSec = capSectionUtf8(
    specLines.join('\n'),
    specBudget,
    '- …（仕様詳細の一部を省略。`--feature` または対象ファイルを絞って再実行してください）',
  );

  const assembled = [headerSec, focusSec, specSec, adrSec, testSec, ratchetSec].join('\n');
  return truncateUtf8(assembled, maxBytes);
}

/**
 * `git status --porcelain=v1 -z -uall`（NUL 区切り）から変更パス一覧を正確に抽出する。
 * リネーム／コピー（`R` / `C`）は `XY dst\0src\0` の 2 トークン構造のため、2 つ目を読み飛ばす。
 */
export function parseGitStatusPorcelainZ(output) {
  const tokens = output.split('\0');
  const paths = [];
  for (let i = 0; i < tokens.length; i++) {
    const rec = tokens[i];
    if (rec.length < 4) continue;
    const x = rec[0];
    const y = rec[1];
    const p = rec.slice(3);
    if (p) paths.push(p);
    if (x === 'R' || x === 'C' || y === 'R' || y === 'C') {
      i++; // 旧パスをスキップ
    }
  }
  return [...new Set(paths)].sort();
}

export function parseBriefArgs(rawArgs) {
  const args = rawArgs[0] === '--' ? rawArgs.slice(1) : rawArgs;
  let useDiff = false;
  let baseRef = null;
  const features = [];
  const rawPaths = [];
  let afterDoubleDash = false;

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (!afterDoubleDash && a === '--') {
      afterDoubleDash = true;
      continue;
    }
    if (!afterDoubleDash && a === '--diff') {
      useDiff = true;
    } else if (!afterDoubleDash && a === '--base') {
      const ref = args[++i];
      if (!ref || ref.startsWith('-')) {
        throw new Error('--base には基準 ref（例: main）を指定してください');
      }
      baseRef = ref;
    } else if (!afterDoubleDash && a === '--feature') {
      const feat = args[++i];
      if (!feat || feat.startsWith('-')) {
        throw new Error('--feature にはドメイン名（例: editor-audio）を指定してください');
      }
      features.push(feat);
    } else if (!afterDoubleDash && a.startsWith('-')) {
      throw new Error(`未知のオプションです: ${a}`);
    } else {
      rawPaths.push(a);
    }
  }
  return { useDiff, baseRef, features, rawPaths };
}

function listExistingRepoFiles(root) {
  return execFileSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard'], {
    cwd: root,
    encoding: 'utf8',
    maxBuffer: 32 * 1024 * 1024,
  })
    .split('\0')
    .filter((p) => p.length > 0 && !p.startsWith('.claude/') && existsSync(join(root, p)));
}

export function resolveTargetPaths(rawArgs, root = ROOT, opts = {}) {
  const { useDiff, baseRef, features, rawPaths } = parseBriefArgs(rawArgs);
  const targets = [];

  if (useDiff) {
    const out = execFileSync('git', ['status', '--porcelain=v1', '-z', '-uall'], {
      cwd: root,
      encoding: 'utf8',
      maxBuffer: 32 * 1024 * 1024,
    });
    targets.push(...parseGitStatusPorcelainZ(out));
  }
  if (baseRef) {
    const mb = execFileSync('git', ['merge-base', '--', baseRef, 'HEAD'], {
      cwd: root,
      encoding: 'utf8',
      maxBuffer: 1024 * 1024,
    }).trim();
    const out = execFileSync('git', ['diff', '--name-only', '-z', `${mb}..HEAD`], {
      cwd: root,
      encoding: 'utf8',
      maxBuffer: 32 * 1024 * 1024,
    });
    targets.push(...out.split('\0').filter(Boolean));
  }
  if (features.length > 0) {
    const focusMap = opts.focusMap ?? loadFocusMap(root);
    const repoFiles = opts.allRepoFiles ?? listExistingRepoFiles(root);
    targets.push(...expandFeaturePaths(features, focusMap, repoFiles));
  }
  for (const p of rawPaths) {
    const rel = p.startsWith('/') ? relative(root, p) : p;
    targets.push(rel);
  }
  return [...new Set(targets)].sort();
}

function loadDocsData(root = ROOT) {
  const currentSpecs = [];
  for (const rel of listCurrentSpecFiles(root)) {
    currentSpecs.push(parseCurrentSpec(rel, readFileSync(join(root, rel), 'utf8')));
  }

  const structuredAdrs = [];
  const decDir = join(root, 'docs/decisions');
  if (existsSync(decDir)) {
    for (const name of readdirSync(decDir).sort()) {
      if (!name.endsWith('.md') || name === 'INDEX.md' || name === 'README.md') continue;
      const rel = `docs/decisions/${name}`;
      structuredAdrs.push(parseStructuredAdr(rel, readFileSync(join(root, rel), 'utf8')));
    }
  }

  const basePath = join(root, 'scripts/ratchet-baselines.json');
  const baselines = existsSync(basePath) ? JSON.parse(readFileSync(basePath, 'utf8')) : {};
  const focusMap = existsSync(join(root, 'scripts/verify-focus-map.json'))
    ? loadFocusMap(root)
    : null;
  const allRepoFiles = listExistingRepoFiles(root);

  return { currentSpecs, structuredAdrs, baselines, focusMap, allRepoFiles };
}

function main() {
  const rawArgs = process.argv.slice(2);
  const args = rawArgs[0] === '--' ? rawArgs.slice(1) : rawArgs;
  if (args.length === 0 || args.includes('--help') || args.includes('-h')) {
    console.log(
      '使い方: node scripts/docs-brief.mjs [--diff] [--base <ref>] [--feature <domain>] [<path>...]',
    );
    return;
  }
  try {
    const parsed = parseBriefArgs(args);
    const { currentSpecs, structuredAdrs, baselines, focusMap, allRepoFiles } = loadDocsData(ROOT);
    const targetPaths = resolveTargetPaths(args, ROOT, { focusMap, allRepoFiles });
    process.stdout.write(
      synthesizeBrief({
        targetPaths,
        currentSpecs,
        structuredAdrs,
        baselines,
        allRepoFiles,
        focusMap,
        requestedFeatures: parsed.features,
      }),
    );
  } catch (err) {
    console.error(`docs:brief エラー: ${err.message}`);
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
