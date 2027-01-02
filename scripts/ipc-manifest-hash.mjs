/**
 * `src/ipc/generated/` 全ファイルの決定論的マニフェスト SHA-256 ハッシュ計算 CLI（`SPEC-IPC-004`）。
 *
 * - ロケール非依存（コードポイント順）でソートされた `(相対パス, ファイル SHA-256)` 対から全体ハッシュを算出する。
 * - シンボリックリンク・サブディレクトリ・想定外の非 `.ts` ファイル・0 件ディレクトリはすべてフェイルクローズ（非 0 終了）。
 *
 *   node scripts/ipc-manifest-hash.mjs [dir]
 */

import { createHash } from 'node:crypto';
import { lstatSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const DEFAULT_DIR = join(ROOT, 'src/ipc/generated');

function codePointCompare(a, b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** `dir` 内の全生成 `.ts` ファイルから決定論的マニフェスト SHA-256 を算出する（fail-closed）。 */
export function computeIpcManifestHash(dir = DEFAULT_DIR) {
  let dirStat;
  try {
    dirStat = lstatSync(dir);
  } catch (err) {
    throw new Error(`生成ディレクトリにアクセスできません (${dir}): ${err.message}`, {
      cause: err,
    });
  }
  if (dirStat.isSymbolicLink() || !dirStat.isDirectory()) {
    throw new Error(`生成ディレクトリは実ディレクトリである必要があります: ${dir}`);
  }

  const entries = readdirSync(dir, { withFileTypes: true }).sort((a, b) =>
    codePointCompare(a.name, b.name),
  );
  const tsFiles = [];
  for (const entry of entries) {
    const abs = join(dir, entry.name);
    const st = lstatSync(abs);
    if (st.isSymbolicLink()) {
      throw new Error(`シンボリックリンクは許可されていません: ${entry.name}`);
    }
    if (!st.isFile()) {
      throw new Error(`想定外の非ファイルエントリが存在します: ${entry.name}`);
    }
    if (!entry.name.endsWith('.ts') || entry.name.startsWith('.')) {
      throw new Error(`想定外のファイルが src/ipc/generated に存在します: ${entry.name}`);
    }
    tsFiles.push({ name: entry.name, abs });
  }

  if (tsFiles.length === 0) {
    throw new Error(`生成 .ts ファイルが 0 件です: ${dir}`);
  }

  const manifest = createHash('sha256');
  for (const f of tsFiles) {
    const body = readFileSync(f.abs);
    const fileDigest = createHash('sha256').update(body).digest('hex');
    manifest.update(`${f.name}\0${fileDigest}\n`, 'utf8');
  }
  return manifest.digest('hex');
}

function main() {
  const target = process.argv[2] ? resolve(process.argv[2]) : DEFAULT_DIR;
  try {
    process.stdout.write(`${computeIpcManifestHash(target)}\n`);
  } catch (err) {
    console.error(`[ipc-manifest-hash] エラー: ${err.message}`);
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
