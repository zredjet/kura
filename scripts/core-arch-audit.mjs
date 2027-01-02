/**
 * `kura-core` / `kura-editor-runtime` 静的アーキテクチャ監査 CLI（Phase 3・ADR-305）。
 *
 * 推測でクレート分割せず、コードベースから以下を定量計測する：
 * 1. `kura-core/src/` 配下の全サブモジュール間の依存行列・強連結成分（SCC 循環クラスタ）・純葉モジュール一覧
 * 2. `impl Library` ブロックのファイル分布（神オブジェクト結合度）
 * 3. `kura-editor-runtime/src/` 本番コードの R8（DB/`Library` 直接結合）および `kura_core::` 参照総数・`rusqlite` 依存有無
 * 4. `kura-core` 内の R5（`target_os = "macos"`）残存数
 *
 *   node scripts/core-arch-audit.mjs [--json]
 */

import { existsSync, readFileSync, realpathSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  classifyEditorRuntimeFiles,
  collectRustTestSpans,
  countEditorCoreCoupling,
  countLines,
  countRustProdLines,
  findTargetOsCfgHits,
  listRepoFiles,
  normalizeLf,
  parseCargoTomlDeps,
  parseWorkspaceDepAliases,
  stripRustComments,
} from './check-ratchet.mjs';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const CORE_SRC_PREFIX = 'crates/kura-core/src/';
const EDITOR_SRC_PREFIX = 'crates/kura-editor-runtime/src/';

/** `crates/kura-core/src/<mod>` 相対パスからトップレベルサブモジュール名を返す（`lib.rs`・`bin/` は null）。 */
export function coreSubmoduleOf(relPath) {
  if (!relPath.startsWith(CORE_SRC_PREFIX) || !relPath.endsWith('.rs')) return null;
  const sub = relPath.slice(CORE_SRC_PREFIX.length);
  if (sub === 'lib.rs' || sub.startsWith('bin/')) return null;
  const slash = sub.indexOf('/');
  if (slash >= 0) return sub.slice(0, slash);
  return sub.slice(0, -'.rs'.length);
}

/** Rust ソースから `#[cfg(test)]` 範囲とコメントを除いた本番ソース断片を返す。 */
function extractProdRustCode(source) {
  const text = normalizeLf(source);
  const { excludedSpans } = collectRustTestSpans(text);
  let out = '';
  let prev = 0;
  for (const [start, end] of excludedSpans) {
    if (start > prev) out += text.slice(prev, start);
    prev = Math.max(prev, end);
  }
  if (prev < text.length) out += text.slice(prev);
  return stripRustComments(out);
}

/** `crates/kura-core/src/lib.rs` のルート `pub use <mod>::...` 再エクスポート表を抽出する。 */
export function extractRootReexports(libSource, knownModules) {
  const reexports = new Map();
  if (!libSource) return reexports;
  const prod = extractProdRustCode(libSource);

  // pub use [crate::|self::]<mod>::{A, B as C};
  for (const m of prod.matchAll(
    /\bpub\s+use\s+(?:(?:crate|self)\s*::\s*)?([a-zA-Z_][a-zA-Z0-9_]*)\s*::\s*\{([^}]*)\}\s*;/g,
  )) {
    const modName = m[1];
    if (!knownModules.has(modName)) continue;
    for (const part of m[2].split(',')) {
      const trimmed = part.trim();
      if (!trimmed) continue;
      const asMatch = /\bas\s+([a-zA-Z_][a-zA-Z0-9_]*)$/.exec(trimmed);
      if (asMatch) {
        reexports.set(asMatch[1], modName);
      } else {
        const last = /([a-zA-Z_][a-zA-Z0-9_]*)$/.exec(trimmed);
        if (last) reexports.set(last[1], modName);
      }
    }
  }

  // pub use [crate::|self::]<mod>::...::<Ident> [as <Alias>];
  for (const m of prod.matchAll(
    /\bpub\s+use\s+(?:(?:crate|self)\s*::\s*)?([a-zA-Z_][a-zA-Z0-9_]*)(?:\s*::\s*[a-zA-Z_][a-zA-Z0-9_]*)+\s*(?:as\s+([a-zA-Z_][a-zA-Z0-9_]*))?\s*;/g,
  )) {
    const modName = m[1];
    if (!knownModules.has(modName)) continue;
    if (m[2]) {
      reexports.set(m[2], modName);
    } else {
      const full = m[0].replace(/;$/, '').trim();
      const last = /([a-zA-Z_][a-zA-Z0-9_]*)$/.exec(full);
      if (last) reexports.set(last[1], modName);
    }
  }

  return reexports;
}

/** Rust 本番コードから `crate::<ident>`（ルート再エクスポート解決済み）参照先モジュール集合を抽出する。 */
export function extractCrateModuleRefs(source, knownModules, rootReexports = null) {
  const prod = extractProdRustCode(source);
  const refs = new Set();
  const resolveIdent = (name) => {
    if (knownModules.has(name)) return name;
    if (rootReexports?.has(name)) return rootReexports.get(name);
    return null;
  };

  // 単一参照: crate::foo / crate::CoreError
  for (const m of prod.matchAll(/\bcrate\s*::\s*([a-zA-Z_][a-zA-Z0-9_]*)/g)) {
    const target = resolveIdent(m[1]);
    if (target) refs.add(target);
  }

  // グループ参照: crate::{foo, bar::baz, CoreError as E}
  for (const m of prod.matchAll(/\bcrate\s*::\s*\{([^}]*)\}/g)) {
    for (const part of m[1].split(',')) {
      const first = /^\s*([a-zA-Z_][a-zA-Z0-9_]*)/.exec(part);
      if (first) {
        const target = resolveIdent(first[1]);
        if (target) refs.add(target);
      }
    }
  }

  return refs;
}

/** 有向グラフ `{ [node]: string[] }` の強連結成分（Tarjan SCC）を返す。 */
export function computeSccs(graph) {
  let index = 0;
  const indices = new Map();
  const lowlink = new Map();
  const onStack = new Set();
  const stack = [];
  const sccs = [];

  const nodes = Object.keys(graph).sort();
  const strongConnect = (v) => {
    indices.set(v, index);
    lowlink.set(v, index);
    index++;
    stack.push(v);
    onStack.add(v);

    for (const w of graph[v] ?? []) {
      if (!indices.has(w)) {
        strongConnect(w);
        lowlink.set(v, Math.min(lowlink.get(v), lowlink.get(w)));
      } else if (onStack.has(w)) {
        lowlink.set(v, Math.min(lowlink.get(v), indices.get(w)));
      }
    }

    if (lowlink.get(v) === indices.get(v)) {
      const comp = [];
      let w;
      do {
        w = stack.pop();
        onStack.delete(w);
        comp.push(w);
      } while (w !== v);
      comp.sort();
      sccs.push(comp);
    }
  };

  for (const n of nodes) {
    if (!indices.has(n)) strongConnect(n);
  }
  return sccs.sort((a, b) => b.length - a.length || a[0].localeCompare(b[0]));
}

/** `fileMap: { [relPath]: content }` からアーキテクチャ監査レポートを純粋計算する。 */
export function analyzeCoreArchitecture(fileMap) {
  const rels = Object.keys(fileMap).sort();

  // 1. kura-core トップレベルサブモジュール集合を特定
  const knownModules = new Set();
  for (const rel of rels) {
    const m = coreSubmoduleOf(rel);
    if (m) knownModules.add(m);
  }

  const modStats = new Map();
  for (const m of [...knownModules].sort()) {
    modStats.set(m, {
      name: m,
      files: 0,
      prodLines: 0,
      testLines: 0,
      implLibraryBlocks: 0,
      r5MacosHits: 0,
      deps: new Set(),
    });
  }

  const implLibraryByFile = {};
  let coreR5Total = 0;
  let coreLibForbidsUnsafe = false;
  const rootReexports = extractRootReexports(
    fileMap['crates/kura-core/src/lib.rs'] ?? '',
    knownModules,
  );
  const editorFileClass = classifyEditorRuntimeFiles(fileMap);
  const workspaceDepAliases = parseWorkspaceDepAliases(fileMap['Cargo.toml'] ?? '');

  for (const rel of rels) {
    const content = fileMap[rel];
    if (rel === 'crates/kura-core/src/lib.rs') {
      coreLibForbidsUnsafe = /#!\[forbid\(\s*unsafe_code\s*\)\]/.test(stripRustComments(content));
    }
    if (rel.startsWith(CORE_SRC_PREFIX) && rel.endsWith('.rs')) {
      const r5 = findTargetOsCfgHits(content).length;
      coreR5Total += r5;
      const mod = coreSubmoduleOf(rel);
      if (mod) {
        const st = modStats.get(mod);
        const total = countLines(content);
        const isTestFile =
          rel.includes('/tests/') || rel.endsWith('_tests.rs') || rel.endsWith('/tests.rs');
        const prod = isTestFile ? 0 : countRustProdLines(content);
        st.files++;
        st.prodLines += prod;
        st.testLines += Math.max(0, total - prod);
        st.r5MacosHits += r5;

        if (!isTestFile) {
          const prodCode = extractProdRustCode(content);
          const implMatches = [...prodCode.matchAll(/\bimpl\b[^{]*\bLibrary\b\s*\{/g)].length;
          if (implMatches > 0) {
            st.implLibraryBlocks += implMatches;
            implLibraryByFile[rel] = implMatches;
          }
          for (const target of extractCrateModuleRefs(content, knownModules, rootReexports)) {
            if (target !== mod) st.deps.add(target);
          }
        }
      }
    }
  }

  const depGraph = {};
  const inboundCount = {};
  for (const m of knownModules) inboundCount[m] = 0;
  for (const [m, st] of modStats.entries()) {
    const sortedDeps = [...st.deps].sort();
    depGraph[m] = sortedDeps;
    for (const d of sortedDeps) inboundCount[d] = (inboundCount[d] ?? 0) + 1;
  }

  const sccs = computeSccs(depGraph);
  const cyclicClusters = sccs.filter((c) => c.length > 1);
  const pureLeaves = [...modStats.values()]
    .filter((st) => st.deps.size === 0)
    .map((st) => st.name)
    .sort();
  const nearLeaves = [...modStats.values()]
    .filter((st) => st.deps.size > 0 && [...st.deps].every((d) => d === 'error' || d === 'time'))
    .map((st) => st.name)
    .sort();

  // 2. kura-editor-runtime 結合監査（check-ratchet.mjs と同一の本番ファイル分類を共有）
  let editorR8Total = 0;
  const editorR8ByFile = {};
  let editorCoreRefTotal = 0;
  let editorStorageMethodCount = 0;
  for (const rel of rels) {
    if (
      rel === 'crates/kura-core/src/edit/storage.rs' ||
      rel.startsWith('crates/kura-core/src/edit/storage/')
    ) {
      const prodCode = extractProdRustCode(fileMap[rel]);
      editorStorageMethodCount += [...prodCode.matchAll(/\bpub\s+(?:async\s+)?fn\s+[a-zA-Z0-9_]+/g)]
        .length;
    }
    if (!rel.startsWith(EDITOR_SRC_PREFIX) || !rel.endsWith('.rs')) continue;
    const isTestOnly = editorFileClass
      ? editorFileClass.testOnly.has(rel)
      : rel.includes('/tests/') || rel.endsWith('_tests.rs') || rel.endsWith('/tests.rs');
    if (isTestOnly) continue;
    const content = fileMap[rel];
    const r8 = countEditorCoreCoupling(content);
    if (r8 > 0) {
      editorR8Total += r8;
      editorR8ByFile[rel] = r8;
    }
    const prodCode = extractProdRustCode(content);
    editorCoreRefTotal += [...prodCode.matchAll(/\bkura_core\s*::/g)].length;
  }

  const editorCargo = fileMap['crates/kura-editor-runtime/Cargo.toml'] ?? '';
  const editorDeps = editorCargo
    ? parseCargoTomlDeps(editorCargo, workspaceDepAliases)
    : { prod: new Set(), dev: new Set() };

  const modules = [...modStats.values()].map((st) => ({
    name: st.name,
    files: st.files,
    prodLines: st.prodLines,
    testLines: st.testLines,
    implLibraryBlocks: st.implLibraryBlocks,
    r5MacosHits: st.r5MacosHits,
    outboundDeps: [...st.deps].sort(),
    inboundCount: inboundCount[st.name] ?? 0,
  }));

  return {
    core: {
      moduleCount: modules.length,
      totalProdLines: modules.reduce((s, m) => s + m.prodLines, 0),
      totalTestLines: modules.reduce((s, m) => s + m.testLines, 0),
      forbidsUnsafeCode: coreLibForbidsUnsafe,
      r5MacosTotal: coreR5Total,
      implLibraryTotal: Object.values(implLibraryByFile).reduce((s, n) => s + n, 0),
      implLibraryFileCount: Object.keys(implLibraryByFile).length,
      implLibraryByFile,
      cyclicClusters,
      pureLeaves,
      nearLeaves,
      modules,
    },
    editorRuntime: {
      r8CouplingTotal: editorR8Total,
      r8FileCount: Object.keys(editorR8ByFile).length,
      r8ByFile: editorR8ByFile,
      kuraCoreRefTotal: editorCoreRefTotal,
      rusqliteInProdDeps: editorDeps.prod.has('rusqlite'),
      editorStorageMethodCount,
    },
  };
}

function readAuditFileMap(root = ROOT) {
  const files = listRepoFiles(root);
  const map = {};
  for (const rel of files) {
    if (
      (rel.startsWith(CORE_SRC_PREFIX) && rel.endsWith('.rs')) ||
      (rel.startsWith(EDITOR_SRC_PREFIX) && rel.endsWith('.rs')) ||
      rel === 'crates/kura-editor-runtime/Cargo.toml' ||
      rel === 'Cargo.toml'
    ) {
      const full = join(root, rel);
      if (existsSync(full)) map[rel] = readFileSync(full, 'utf8');
    }
  }
  return map;
}

function main() {
  const args = new Set(process.argv.slice(2));
  const jsonOut = args.has('--json');
  const report = analyzeCoreArchitecture(readAuditFileMap(ROOT));

  if (jsonOut) {
    console.log(JSON.stringify(report, null, 2));
    return;
  }

  console.log('# kura-core / kura-editor-runtime 静的アーキテクチャ監査');
  console.log(
    `kura-core: modules=${report.core.moduleCount}, prodLines=${report.core.totalProdLines}, testLines=${report.core.totalTestLines}, forbid(unsafe_code)=${report.core.forbidsUnsafeCode}, R5(macos)=${report.core.r5MacosTotal}, impl Library=${report.core.implLibraryTotal} (${report.core.implLibraryFileCount} files)`,
  );
  console.log(
    `kura-editor-runtime: R8(DB/Library)=${report.editorRuntime.r8CouplingTotal} (${report.editorRuntime.r8FileCount} files), kura_core:: refs=${report.editorRuntime.kuraCoreRefTotal}, rusqlite prod dep=${report.editorRuntime.rusqliteInProdDeps}, EditorStorage pub fn=${report.editorRuntime.editorStorageMethodCount}`,
  );
  console.log(
    `SCC 循環クラスタ (${report.core.cyclicClusters.length}): ${report.core.cyclicClusters.map((c) => `[${c.join(', ')}]`).join(' / ') || 'なし'}`,
  );
  console.log(`純葉モジュール (deps=0): ${report.core.pureLeaves.join(', ') || 'なし'}`);
  console.log(`準葉モジュール (error/time のみ): ${report.core.nearLeaves.join(', ') || 'なし'}`);
  console.log('');
  console.log(
    '| モジュール | 本番行 | テスト行 | impl Library | R5 | 依存先 (out) | 被依存 (in) |',
  );
  console.log('|---|---:|---:|---:|---:|---|---:|');
  for (const m of [...report.core.modules].sort((a, b) => b.prodLines - a.prodLines)) {
    console.log(
      `| \`${m.name}\` | ${m.prodLines} | ${m.testLines} | ${m.implLibraryBlocks} | ${m.r5MacosHits} | ${m.outboundDeps.join(', ') || '—'} | ${m.inboundCount} |`,
    );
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
