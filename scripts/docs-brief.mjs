/**
 * AI / 開発者向け最小コンテキストブリーフ生成 CLI（ADR-299）。
 *
 * 変更対象ファイルから、関連する現行仕様（`docs/current/`）・有効 ADR（`docs/decisions/`）・
 * 構造ラチェット上限（`scripts/ratchet-baselines.json`）・関連テストを 2〜5 KB（上限 4.5 KB）の
 * Markdown ブリーフに要約出力する。
 *
 *   node scripts/docs-brief.mjs src/ipc/bench.ts Cargo.toml
 *   node scripts/docs-brief.mjs --diff
 *   node scripts/docs-brief.mjs --base main
 */

import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { basename, dirname, extname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { parseCurrentSpec, parseStructuredAdr } from './docs-index.mjs';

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

function summarizePaths(paths) {
  if (paths.length === 0) return ['対象ファイル（0 件）: （なし）'];
  if (paths.length <= MAX_LISTED_PATHS) {
    return [`対象ファイル（${paths.length} 件）: ${paths.map((p) => `\`${p}\``).join(', ')}`];
  }
  // 大規模差分ではディレクトリ別件数＋先頭サンプルで圧縮する
  const byDir = new Map();
  for (const p of paths) {
    const segs = p.split('/');
    const key = segs.length >= 2 ? `${segs[0]}/${segs[1]}/` : `${segs[0]}`;
    byDir.set(key, (byDir.get(key) ?? 0) + 1);
  }
  const topDirs = [...byDir.entries()]
    .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
    .slice(0, 8)
    .map(([d, n]) => `\`${d}\` (${n})`)
    .join(', ');
  const sample = paths
    .slice(0, 8)
    .map((p) => `\`${p}\``)
    .join(', ');
  return [
    `対象ファイル（${paths.length} 件・上位領域）: ${topDirs}`,
    `先頭サンプル: ${sample} …ほか ${paths.length - 8} 件`,
  ];
}

function truncateUtf8(text, maxBytes) {
  const buf = Buffer.from(text, 'utf8');
  if (buf.length <= maxBytes) return text;
  const notice =
    '\n…（4.5 KB 上限により末尾を省略しました。対象ファイルを絞って再実行してください）\n';
  const budget = Math.max(256, maxBytes - Buffer.byteLength(notice, 'utf8'));
  const lines = text.split('\n');
  let out = '';
  for (const line of lines) {
    const next = out ? `${out}\n${line}` : line;
    if (Buffer.byteLength(next, 'utf8') > budget) break;
    out = next;
  }
  return `${out}${notice}`;
}

/** 変更ファイル群から最小ブリーフ Markdown を合成する（純粋関数・4.5 KB 上限）。 */
export function synthesizeBrief({
  targetPaths,
  currentSpecs,
  structuredAdrs,
  baselines,
  allRepoFiles = [],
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

  const ratchetNotes = [];
  const lineCounts = baselines?.lineCounts ?? {};
  const coreMac = baselines?.coreMacosCfg ?? {};
  for (const t of normalized) {
    if (lineCounts[t] != null) {
      ratchetNotes.push(`- \`${t}\`: R1 行数ベースライン上限 **${lineCounts[t]} 行**（純増禁止）`);
    }
    if (coreMac[t] != null) {
      ratchetNotes.push(`- \`${t}\`: R5 macOS cfg 上限 **${coreMac[t]} 件**`);
    }
  }

  const relatedTests = findRelatedTests(normalized, allRepoFiles);

  const lines = ['# Kura 変更コンテキストブリーフ', '', ...summarizePaths(normalized), ''];

  lines.push('## 該当する現行仕様（`docs/current/`）', '');
  if (matchedSpecs.length === 0) {
    lines.push(
      '- 直接一致する `docs/current/` 仕様はありません（`CLAUDE.md` および関連 `docs/*.md` を確認してください）。',
    );
  } else {
    for (const s of matchedSpecs) {
      lines.push(`### ${s.title}（\`${s.file}\`）`);
      lines.push(`- 仕様 ID: ${s.specIds.map((id) => `\`${id}\``).join(', ')}`);
      lines.push(`- 関連 ADR: ${s.adrs.join(', ') || '—'}`);
      const headings = s.body
        .split('\n')
        .filter((l) => l.startsWith('## '))
        .slice(0, 8);
      for (const h of headings) {
        lines.push(`  - ${h.replace(/^##\s+/, '')}`);
      }
      lines.push('');
    }
  }

  lines.push('## 関連する有効 ADR（`docs/decisions/`）', '');
  if (matchedAdrs.length === 0) {
    lines.push(
      '- 該当する構造化 ADR はありません（旧 ADR は `docs/decisions/INDEX.md` を検索してください）。',
    );
  } else {
    for (const a of matchedAdrs) {
      lines.push(`- **${a.id}**（\`${a.file}\`, ${a.date}）: ${a.title}`);
    }
  }
  lines.push('');

  lines.push('## 関連テスト', '');
  if (relatedTests.length === 0) {
    lines.push('- 直接対応するテストファイルは検出されませんでした。');
  } else {
    for (const tf of relatedTests.slice(0, MAX_RELATED_TESTS)) {
      lines.push(`- \`${tf}\``);
    }
    if (relatedTests.length > MAX_RELATED_TESTS) {
      lines.push(`- …ほか ${relatedTests.length - MAX_RELATED_TESTS} 件`);
    }
  }
  lines.push('');

  lines.push('## 構造ラチェット上限（該当ファイル）', '');
  if (ratchetNotes.length === 0) {
    lines.push(
      '- 既存超過ベースライン該当なし（新規上限: Rust 本番 800 / Rust テスト 1000 / TS 本番 500 / TS テスト 800 / 新規 docs 300）。',
    );
  } else {
    lines.push(...ratchetNotes.slice(0, MAX_RATCHET_NOTES));
    if (ratchetNotes.length > MAX_RATCHET_NOTES) {
      lines.push(`- …ほか ${ratchetNotes.length - MAX_RATCHET_NOTES} 件`);
    }
  }
  lines.push('');

  return truncateUtf8(lines.join('\n'), maxBytes);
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

export function resolveTargetPaths(rawArgs, root = ROOT) {
  const args = rawArgs[0] === '--' ? rawArgs.slice(1) : rawArgs;
  const targets = [];
  let afterDoubleDash = false;

  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (!afterDoubleDash && a === '--') {
      afterDoubleDash = true;
      continue;
    }
    if (!afterDoubleDash && a === '--diff') {
      const out = execFileSync('git', ['status', '--porcelain=v1', '-z', '-uall'], {
        cwd: root,
        encoding: 'utf8',
        maxBuffer: 32 * 1024 * 1024,
      });
      targets.push(...parseGitStatusPorcelainZ(out));
    } else if (!afterDoubleDash && a === '--base') {
      const ref = args[++i];
      if (!ref || ref.startsWith('-')) {
        throw new Error('--base には基準 ref（例: main）を指定してください');
      }
      const mb = execFileSync('git', ['merge-base', '--', ref, 'HEAD'], {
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
    } else if (!afterDoubleDash && a.startsWith('-')) {
      throw new Error(`未知のオプションです: ${a}`);
    } else {
      const rel = a.startsWith('/') ? relative(root, a) : a;
      targets.push(rel);
    }
  }
  return [...new Set(targets)].sort();
}

function loadDocsData(root = ROOT) {
  const currentSpecs = [];
  const curDir = join(root, 'docs/current');
  if (existsSync(curDir)) {
    for (const name of readdirSync(curDir).sort()) {
      if (!name.endsWith('.md') || name === 'SPEC_INDEX.md' || name === 'README.md') continue;
      const rel = `docs/current/${name}`;
      currentSpecs.push(parseCurrentSpec(rel, readFileSync(join(root, rel), 'utf8')));
    }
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
  const allRepoFiles = execFileSync(
    'git',
    ['ls-files', '-z', '--cached', '--others', '--exclude-standard'],
    { cwd: root, encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 },
  )
    .split('\0')
    .filter((p) => p.length > 0 && !p.startsWith('.claude/'));

  return { currentSpecs, structuredAdrs, baselines, allRepoFiles };
}

function main() {
  const rawArgs = process.argv.slice(2);
  const args = rawArgs[0] === '--' ? rawArgs.slice(1) : rawArgs;
  if (args.length === 0 || args.includes('--help') || args.includes('-h')) {
    console.log('使い方: node scripts/docs-brief.mjs [--diff] [--base <ref>] [<path>...]');
    return;
  }
  try {
    const targetPaths = resolveTargetPaths(args, ROOT);
    const { currentSpecs, structuredAdrs, baselines, allRepoFiles } = loadDocsData(ROOT);
    process.stdout.write(
      synthesizeBrief({ targetPaths, currentSpecs, structuredAdrs, baselines, allRepoFiles }),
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
