/**
 * 構造ラチェット検査 CLI（`SPEC-DEV-003`・`SPEC-DEV-004`・`SPEC-IPC-001`・ADR-298）。
 *
 * 既存の技術負債を凍結し、新規の悪化だけを機械的に阻止する（改善時は `--ratchet-down` で下げるのみ）。
 *
 *   node scripts/check-ratchet.mjs                # 検査（既定）
 *   node scripts/check-ratchet.mjs --ratchet-down # 下限のみ縮小更新
 *   node scripts/check-ratchet.mjs --init         # 初回ベースライン生成（既存があれば拒否）
 *   node scripts/check-ratchet.mjs --force-init   # ベースライン再生成（既存の R7 凍結は保持）
 *
 * ルール一覧:
 *   R1: 行数ラチェット（Rust 本番は #[cfg(test)] を除外して 800 行、Rust テスト 1,000 行、TS 本番 500 行、TS テスト 800 行、docs/current & docs/decisions 300 行）
 *   R2: 履歴名テスト（m<N>_ / Stage<N>）の新規追加禁止
 *   R3: Vitest 規約（.test.ts 内の @vitest-environment / @jest-environment jsdom と vite.config.ts の JSDOM_TS_TESTS 禁止）
 *   R4: IPC 境界（src/ipc/・src/dev/ 以外からの bindings 直接 import / vi.mock 禁止。TypeScript AST 解析）
 *   R5: OS 非依存（kura-engine 系で target_os = "macos" 0 件、kura-core は既存ベースライン以下）
 *   R6: kura-engine/src/ への非 #[cfg(test)] テストハーネス混入禁止
 *   R7: docs/decisions.md 凍結（SHA-256 ハッシュ一致＋ADR-297 以降の行禁止。凍結記録の欠落も違反）
 */

import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const BASELINES_PATH = join(ROOT, 'scripts/ratchet-baselines.json');
const WAIVERS_PATH = join(ROOT, 'scripts/ratchet-waivers.json');

export const CAPS = {
  rustProd: 800,
  rustTest: 1000,
  tsProd: 500,
  tsTest: 800,
  docsNew: 300,
};

export const VALID_RULES = new Set(['R1', 'R2', 'R3', 'R4', 'R5', 'R6', 'R7']);
export const MAX_WAIVER_DAYS = 30;

const RUST_ITEM_KEYWORDS = new Set([
  'mod',
  'fn',
  'struct',
  'enum',
  'union',
  'trait',
  'impl',
  'type',
  'static',
  'const',
  'use',
  'macro_rules',
]);

export function normalizeLf(text) {
  return text.replace(/\r\n/g, '\n');
}

export function sha256Lf(text) {
  return createHash('sha256').update(normalizeLf(text), 'utf8').digest('hex');
}

export function countLines(text) {
  const lf = normalizeLf(text);
  if (lf.length === 0) return 0;
  const parts = lf.split('\n');
  return lf.endsWith('\n') ? parts.length - 1 : parts.length;
}

/**
 * 1 パスの Rust 字句補助：コメント・生文字列・通常文字列・UTF-16 サロゲート対対応の文字リテラルをスキップする。
 */
function createRustCursor(text) {
  const len = text.length;
  const cur = { i: 0, line: 1 };

  const advance = (n = 1) => {
    for (let k = 0; k < n && cur.i < len; k++) {
      if (text[cur.i] === '\n') cur.line++;
      cur.i++;
    }
  };

  const skipLineComment = () => {
    while (cur.i < len && text[cur.i] !== '\n') cur.i++;
  };

  const skipBlockComment = () => {
    advance(2);
    let depth = 1;
    while (cur.i < len && depth > 0) {
      if (text[cur.i] === '/' && text[cur.i + 1] === '*') {
        depth++;
        advance(2);
      } else if (text[cur.i] === '*' && text[cur.i + 1] === '/') {
        depth--;
        advance(2);
      } else {
        advance(1);
      }
    }
  };

  const tryRawString = () => {
    const idx = cur.i;
    // 識別子の途中（例: foo_r"..."）では生文字列にならない
    if (idx > 0 && /[A-Za-z0-9_]/.test(text[idx - 1])) return false;
    let j = idx;
    if ((text[j] === 'b' || text[j] === 'c') && text[j + 1] === 'r') j++;
    if (text[j] !== 'r') return false;
    j++;
    let hashes = 0;
    while (j < len && text[j] === '#') {
      hashes++;
      j++;
    }
    if (text[j] !== '"') return false;
    advance(j - idx + 1);
    while (cur.i < len) {
      if (text[cur.i] === '"') {
        advance(1);
        let ok = true;
        for (let h = 0; h < hashes; h++) {
          if (text[cur.i + h] !== '#') {
            ok = false;
            break;
          }
        }
        if (ok) {
          advance(hashes);
          return true;
        }
      } else {
        advance(1);
      }
    }
    return true;
  };

  const tryNormalString = () => {
    const idx = cur.i;
    if (text[idx] === '"') {
      advance(1);
    } else if (
      (text[idx] === 'b' || text[idx] === 'c') &&
      text[idx + 1] === '"' &&
      (idx === 0 || !/[A-Za-z0-9_]/.test(text[idx - 1]))
    ) {
      advance(2);
    } else {
      return false;
    }
    while (cur.i < len) {
      if (text[cur.i] === '\\') {
        advance(2);
      } else if (text[cur.i] === '"') {
        advance(1);
        return true;
      } else {
        advance(1);
      }
    }
    return true;
  };

  const tryCharOrLifetime = () => {
    const idx = cur.i;
    const isByteChar =
      text[idx] === 'b' &&
      text[idx + 1] === "'" &&
      (idx === 0 || !/[A-Za-z0-9_]/.test(text[idx - 1]));
    if (!isByteChar && text[idx] !== "'") return false;
    advance(isByteChar ? 2 : 1);
    if (cur.i < len && text[cur.i] === '\\') {
      advance(2);
      while (cur.i < len && text[cur.i] !== "'" && text[cur.i] !== '\n') advance(1);
      if (text[cur.i] === "'") advance(1);
      return true;
    }
    // 非 BMP 文字（サロゲート対: codePoint > 0xFFFF）は UTF-16 で 2 単位
    const cp = text.codePointAt(cur.i);
    if (cp != null && cp !== 0x0a) {
      const width = cp > 0xffff ? 2 : 1;
      if (text[cur.i + width] === "'") {
        advance(width + 1);
        return true;
      }
    }
    return true;
  };

  const skipTriviaToken = () => {
    if (text[cur.i] === '/' && text[cur.i + 1] === '/') {
      skipLineComment();
      return true;
    }
    if (text[cur.i] === '/' && text[cur.i + 1] === '*') {
      skipBlockComment();
      return true;
    }
    if (tryRawString()) return true;
    if (tryNormalString()) return true;
    if (tryCharOrLifetime()) return true;
    return false;
  };

  const skipWhitespaceAndComments = () => {
    while (cur.i < len) {
      if (text[cur.i] === ' ' || text[cur.i] === '\t' || text[cur.i] === '\n') {
        advance(1);
      } else if (text[cur.i] === '/' && text[cur.i + 1] === '/') {
        skipLineComment();
      } else if (text[cur.i] === '/' && text[cur.i + 1] === '*') {
        skipBlockComment();
      } else {
        break;
      }
    }
  };

  const skipBalanced = (openCh, closeCh) => {
    if (text[cur.i] !== openCh) return;
    advance(1);
    let depth = 1;
    while (cur.i < len && depth > 0) {
      if (skipTriviaToken()) continue;
      if (text[cur.i] === openCh) {
        depth++;
        advance(1);
      } else if (text[cur.i] === closeCh) {
        depth--;
        advance(1);
      } else {
        advance(1);
      }
    }
  };

  const readIdent = () => {
    if (cur.i >= len || !/[A-Za-z_]/.test(text[cur.i])) return '';
    const start = cur.i;
    while (cur.i < len && /[A-Za-z0-9_]/.test(text[cur.i])) advance(1);
    return text.slice(start, cur.i);
  };

  return {
    cur,
    len,
    advance,
    skipLineComment,
    skipBlockComment,
    skipTriviaToken,
    skipWhitespaceAndComments,
    skipBalanced,
    readIdent,
  };
}

/** Rust ソースからコメントだけを空白化（改行保持、文字列・生文字列内の `//` / `/*` は無傷）。 */
export function stripRustComments(source) {
  const text = normalizeLf(source);
  const len = text.length;
  const out = [];
  let i = 0;

  while (i < len) {
    if (text[i] === '/' && text[i + 1] === '/') {
      while (i < len && text[i] !== '\n') {
        out.push(' ');
        i++;
      }
      continue;
    }
    if (text[i] === '/' && text[i + 1] === '*') {
      out.push(' ', ' ');
      i += 2;
      let depth = 1;
      while (i < len && depth > 0) {
        if (text[i] === '/' && text[i + 1] === '*') {
          depth++;
          out.push(' ', ' ');
          i += 2;
        } else if (text[i] === '*' && text[i + 1] === '/') {
          depth--;
          out.push(' ', ' ');
          i += 2;
        } else {
          out.push(text[i] === '\n' ? '\n' : ' ');
          i++;
        }
      }
      continue;
    }
    // 生文字列
    if (
      (i === 0 || !/[A-Za-z0-9_]/.test(text[i - 1])) &&
      (text[i] === 'r' || ((text[i] === 'b' || text[i] === 'c') && text[i + 1] === 'r'))
    ) {
      let j = i + (text[i] === 'r' ? 1 : 2);
      let hashes = 0;
      while (j < len && text[j] === '#') {
        hashes++;
        j++;
      }
      if (text[j] === '"') {
        out.push(text.slice(i, j + 1));
        i = j + 1;
        while (i < len) {
          if (text[i] === '"' && text.slice(i + 1, i + 1 + hashes) === '#'.repeat(hashes)) {
            out.push(text.slice(i, i + 1 + hashes));
            i += 1 + hashes;
            break;
          }
          out.push(text[i]);
          i++;
        }
        continue;
      }
    }
    // 通常文字列
    if (
      text[i] === '"' ||
      ((text[i] === 'b' || text[i] === 'c') &&
        text[i + 1] === '"' &&
        (i === 0 || !/[A-Za-z0-9_]/.test(text[i - 1])))
    ) {
      const start = i;
      i += text[i] === '"' ? 1 : 2;
      while (i < len) {
        if (text[i] === '\\') i += 2;
        else if (text[i] === '"') {
          i += 1;
          break;
        } else i += 1;
      }
      out.push(text.slice(start, i));
      continue;
    }
    // 文字リテラル / ライフタイム
    if (
      text[i] === "'" ||
      (text[i] === 'b' && text[i + 1] === "'" && (i === 0 || !/[A-Za-z0-9_]/.test(text[i - 1])))
    ) {
      const start = i;
      i += text[i] === "'" ? 1 : 2;
      if (i < len && text[i] === '\\') {
        i += 2;
        while (i < len && text[i] !== "'" && text[i] !== '\n') i++;
        if (text[i] === "'") i++;
      } else {
        const cp = text.codePointAt(i);
        if (cp != null && cp !== 0x0a) {
          const w = cp > 0xffff ? 2 : 1;
          if (text[i + w] === "'") i += w + 1;
        }
      }
      out.push(text.slice(start, i));
      continue;
    }
    out.push(text[i]);
    i++;
  }
  return out.join('');
}

/** `#[cfg(test)]` または `#[cfg(all(..., test, ...))]` 属性か判定する。 */
function isTestOnlyCfgAttr(rawAttr) {
  const clean = stripRustComments(rawAttr).replace(/\s+/g, '');
  if (clean === '#[cfg(test)]') return true;
  const allMatch = /^#\[cfg\(all\((.+)\)\)\]$/.exec(clean);
  if (!allMatch) return false;
  // トップレベルのカンマ区切り要素に単独の `test` が含まれていればテスト専用
  const inner = allMatch[1];
  let depth = 0;
  let start = 0;
  for (let i = 0; i <= inner.length; i++) {
    const ch = inner[i];
    if (ch === '(') depth++;
    else if (ch === ')') depth--;
    else if ((ch === ',' || i === inner.length) && depth === 0) {
      if (inner.slice(start, i) === 'test') return true;
      start = i + 1;
    }
  }
  return false;
}

/**
 * Rust ソースから `#[cfg(test)]`（および `#[cfg(all(test, ...))]`）付きの
 * アイテム・フィールド・列挙子・引数・match 腕を除いた本番行数を数える。
 */
export function countRustProdLines(source) {
  const text = normalizeLf(source);
  const totalLines = countLines(text);
  if (totalLines === 0) return 0;
  const excludedLines = new Set();

  const lx = createRustCursor(text);
  const { cur, len } = lx;

  while (cur.i < len) {
    if (lx.skipTriviaToken()) continue;
    if (text[cur.i] === '#' && text[cur.i + 1] === '[') {
      const attrStartLine = cur.line;
      const attrStartIdx = cur.i;
      lx.advance(1); // '#'
      lx.skipBalanced('[', ']');
      const attrText = text.slice(attrStartIdx, cur.i);
      if (isTestOnlyCfgAttr(attrText)) {
        // 後続の属性・修飾子（pub / async / unsafe / default / extern）を読み飛ばし、先頭トークンで
        // 「アイテム（mod/fn/struct/impl/use 等）」か「カンマ／閉じ括弧終端（フィールド・列挙子・引数・match 腕）」かを判定する
        let isItem = false;
        let lastNonTriviaLine = cur.line;

        const peekItemKind = () => {
          const savedI = cur.i;
          const savedLine = cur.line;
          while (cur.i < len) {
            lx.skipWhitespaceAndComments();
            if (text[cur.i] === '#' && text[cur.i + 1] === '[') {
              lx.advance(1);
              lx.skipBalanced('[', ']');
              continue;
            }
            const kw = lx.readIdent();
            if (!kw) break;
            if (kw === 'pub') {
              lx.skipWhitespaceAndComments();
              if (text[cur.i] === '(') lx.skipBalanced('(', ')');
              continue;
            }
            if (kw === 'async' || kw === 'unsafe' || kw === 'default') continue;
            if (kw === 'extern') {
              lx.skipWhitespaceAndComments();
              if (text[cur.i] === '"') lx.skipTriviaToken();
              continue;
            }
            if (kw === 'const') {
              // `const fn` / `const X: T = ...;` どちらもアイテム（`const` 引数ではない）
              isItem = true;
              break;
            }
            if (RUST_ITEM_KEYWORDS.has(kw)) {
              isItem = true;
            }
            break;
          }
          cur.i = savedI;
          cur.line = savedLine;
        };

        peekItemKind();

        if (isItem) {
          let finished = false;
          while (cur.i < len && !finished) {
            lx.skipWhitespaceAndComments();
            if (cur.i >= len) break;
            if (text[cur.i] === '#' && text[cur.i + 1] === '[') {
              lx.advance(1);
              lx.skipBalanced('[', ']');
              lastNonTriviaLine = cur.line;
            } else if (text[cur.i] === '{') {
              lx.skipBalanced('{', '}');
              lastNonTriviaLine = cur.line;
              finished = true;
            } else if (text[cur.i] === ';') {
              lx.advance(1);
              lastNonTriviaLine = cur.line;
              finished = true;
            } else if (text[cur.i] === '(') {
              lx.skipBalanced('(', ')');
              lastNonTriviaLine = cur.line;
            } else if (text[cur.i] === '[') {
              lx.skipBalanced('[', ']');
              lastNonTriviaLine = cur.line;
            } else if (lx.skipTriviaToken()) {
              lastNonTriviaLine = cur.line;
            } else {
              lx.advance(1);
              lastNonTriviaLine = cur.line;
            }
          }
        } else {
          // フィールド・列挙子・構造体リテラル・関数引数・match 腕：
          // トップレベルの `,` で終了するか、親コンテナの `}` / `)` / `]` の直前で終了（親の閉じ括弧は消費しない）
          let finished = false;
          while (cur.i < len && !finished) {
            lx.skipWhitespaceAndComments();
            if (cur.i >= len) break;
            const ch = text[cur.i];
            if (ch === '#' && text[cur.i + 1] === '[') {
              lx.advance(1);
              lx.skipBalanced('[', ']');
              lastNonTriviaLine = cur.line;
            } else if (ch === ',') {
              lx.advance(1);
              lastNonTriviaLine = cur.line;
              finished = true;
            } else if (ch === ';') {
              lx.advance(1);
              lastNonTriviaLine = cur.line;
              finished = true;
            } else if (ch === '}' || ch === ')' || ch === ']') {
              // 親コンテナの閉じ括弧は残して終了
              finished = true;
            } else if (ch === '{') {
              lx.skipBalanced('{', '}');
              lastNonTriviaLine = cur.line;
              // match 腕の `{ ... }` ブロック末尾はカンマ省略可
              const saveI = cur.i;
              const saveLine = cur.line;
              lx.skipWhitespaceAndComments();
              if (text[cur.i] === ',') {
                lx.advance(1);
                lastNonTriviaLine = cur.line;
                finished = true;
              } else {
                cur.i = saveI;
                cur.line = saveLine;
                finished = true;
              }
            } else if (ch === '(') {
              lx.skipBalanced('(', ')');
              lastNonTriviaLine = cur.line;
            } else if (ch === '[') {
              lx.skipBalanced('[', ']');
              lastNonTriviaLine = cur.line;
            } else if (lx.skipTriviaToken()) {
              lastNonTriviaLine = cur.line;
            } else {
              lx.advance(1);
              lastNonTriviaLine = cur.line;
            }
          }
        }

        for (let ln = attrStartLine; ln <= lastNonTriviaLine; ln++) {
          excludedLines.add(ln);
        }
      }
      continue;
    }
    lx.advance(1);
  }

  return Math.max(0, totalLines - excludedLines.size);
}

/**
 * 1 パスの Rust 字句解析でコメント・通常文字列・生文字列・文字リテラルを正しく飛ばしつつ、
 * `#[cfg(...)]` / `#[cfg_attr(...)]` / `cfg!(...)` / `cfg![...]` / `cfg!{...}` 内の
 * `target_os = "macos"`（生文字列含む）の出現行番号をすべて返す（R5）。
 */
export function findMacosCfgHits(source) {
  const text = normalizeLf(source);
  const lx = createRustCursor(text);
  const { cur, len } = lx;
  const hits = [];

  while (cur.i < len) {
    if (lx.skipTriviaToken()) continue;
    const pos = cur.i;
    if (
      (pos === 0 || !/[A-Za-z0-9_]/.test(text[pos - 1])) &&
      (text.startsWith('cfg_attr', pos) || text.startsWith('cfg', pos))
    ) {
      const kw = text.startsWith('cfg_attr', pos) ? 'cfg_attr' : 'cfg';
      const afterKw = pos + kw.length;
      if (!/[A-Za-z0-9_]/.test(text[afterKw] ?? '')) {
        const savedI = cur.i;
        const savedLine = cur.line;
        lx.advance(kw.length);
        lx.skipWhitespaceAndComments();
        let isMacro = false;
        if (kw === 'cfg' && text[cur.i] === '!') {
          isMacro = true;
          lx.advance(1);
          lx.skipWhitespaceAndComments();
        }
        const openCh = text[cur.i];
        const closeMap = { '(': ')', '[': ']', '{': '}' };
        const closeCh = isMacro ? closeMap[openCh] : openCh === '(' ? ')' : null;
        if (closeCh) {
          const bodyStart = cur.i + 1;
          const startLine = cur.line;
          lx.skipBalanced(openCh, closeCh);
          const body = stripRustComments(text.slice(bodyStart, cur.i - 1));
          const re = /\btarget_os\s*=\s*(?:"macos"|r(#*)"macos"\1)/g;
          let m;
          while ((m = re.exec(body)) !== null) {
            const extraLines = body.slice(0, m.index).split('\n').length - 1;
            hits.push(startLine + extraLines);
          }
          continue;
        }
        cur.i = savedI;
        cur.line = savedLine;
      }
    }
    lx.advance(1);
  }
  return hits;
}

const BINDINGS_SPEC_RE = /(?:^|\/)bindings(?:\.[cm]?[jt]s)?(?:\?.*)?$/;

function extractStaticStringLiteral(node) {
  if (!node) return null;
  if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) {
    return node.text;
  }
  return null;
}

/**
 * TypeScript コンパイラ AST により、コメントや通常文字列の誤検出なしに
 * `bindings`（`.ts`/`.js`/拡張子なし/クエリ付き/テンプレートリテラル/`vi.mock` 等）への直接参照を検出する（R4）。
 */
export function findDirectBindingsImports(source, fileName = 'file.tsx') {
  const text = normalizeLf(source);
  const kind = fileName.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
  const sf = ts.createSourceFile(fileName, text, ts.ScriptTarget.Latest, true, kind);
  const hits = [];

  const recordIfBindings = (specNode) => {
    const spec = extractStaticStringLiteral(specNode);
    if (spec != null && BINDINGS_SPEC_RE.test(spec)) {
      const { line } = sf.getLineAndCharacterOfPosition(specNode.getStart(sf));
      hits.push({ line: line + 1, specifier: spec });
    }
  };

  const visit = (node) => {
    if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) {
      if (node.moduleSpecifier) recordIfBindings(node.moduleSpecifier);
    } else if (ts.isExternalModuleReference(node)) {
      recordIfBindings(node.expression);
    } else if (ts.isImportTypeNode(node)) {
      if (ts.isLiteralTypeNode(node.argument)) {
        recordIfBindings(node.argument.literal);
      }
    } else if (ts.isCallExpression(node)) {
      const expr = node.expression;
      const isDynamicImport = expr.kind === ts.SyntaxKind.ImportKeyword;
      const isRequire = ts.isIdentifier(expr) && expr.text === 'require';
      const isViMock =
        ts.isPropertyAccessExpression(expr) &&
        ts.isIdentifier(expr.expression) &&
        expr.expression.text === 'vi' &&
        ['mock', 'doMock', 'importActual', 'importMock'].includes(expr.name.text);
      if ((isDynamicImport || isRequire || isViMock) && node.arguments.length > 0) {
        recordIfBindings(node.arguments[0]);
      }
    }
    ts.forEachChild(node, visit);
  };

  visit(sf);
  return hits;
}

/** ファイルパスを R1 のカテゴリに分類する。対象外は null。 */
export function classifyLineCategory(relPath) {
  if (
    relPath === 'src/ipc/bindings.ts' ||
    relPath === 'THIRD_PARTY_LICENSES.md' ||
    relPath === 'docs/decisions/INDEX.md' ||
    relPath === 'docs/current/SPEC_INDEX.md' ||
    relPath === 'docs/decisions.md' ||
    relPath.startsWith('docs/archive/') ||
    relPath.startsWith('crates/kura-core/migrations/') ||
    relPath.startsWith('crates/vorbis-tables/') ||
    relPath.startsWith('crates/aac-tables/') ||
    relPath.startsWith('fuzz/') ||
    relPath.startsWith('.claude/')
  ) {
    return null;
  }
  if (relPath.endsWith('.rs')) {
    const isTestFile =
      relPath.startsWith('crates/kura-engine-tests/') ||
      relPath.startsWith('crates/kura-test-support/') ||
      relPath.includes('/tests/') ||
      relPath.endsWith('_tests.rs') ||
      relPath.endsWith('/tests.rs');
    return isTestFile ? 'rustTest' : 'rustProd';
  }
  if (relPath.startsWith('src/') && (relPath.endsWith('.ts') || relPath.endsWith('.tsx'))) {
    const isTestFile =
      relPath.endsWith('.test.ts') ||
      relPath.endsWith('.test.tsx') ||
      relPath.endsWith('.dom.test.ts') ||
      relPath.startsWith('src/test/');
    return isTestFile ? 'tsTest' : 'tsProd';
  }
  if (
    relPath.endsWith('.md') &&
    (relPath.startsWith('docs/current/') || relPath.startsWith('docs/decisions/'))
  ) {
    return 'docsNew';
  }
  return null;
}

/** テストファイルが履歴名（m<N>_ / Stage<N>）か判定する（R2）。 */
export function isLegacyMilestoneTest(relPath) {
  const isTest =
    relPath.startsWith('crates/kura-engine-tests/tests/') ||
    relPath.includes('/tests/') ||
    relPath.endsWith('_tests.rs') ||
    relPath.endsWith('.test.ts') ||
    relPath.endsWith('.test.tsx') ||
    relPath.endsWith('.dom.test.ts') ||
    relPath.endsWith('.test.mjs');
  if (!isTest) return false;
  const name = basename(relPath);
  return /^m\d+[a-z]?_|Stage\d+/.test(name);
}

/** YYYY-MM-DD が実在するカレンダー日付か厳密に検証し UTC epoch ms を返す（不正なら null）。 */
export function parseStrictIsoDate(dateStr) {
  if (typeof dateStr !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(dateStr)) return null;
  const ms = Date.parse(`${dateStr}T00:00:00Z`);
  if (Number.isNaN(ms)) return null;
  if (new Date(ms).toISOString().slice(0, 10) !== dateStr) return null;
  return ms;
}

/** Waiver JSON を厳密に検証し、有効な waiver 一覧とエラー一覧を返す。 */
export function validateWaivers(waiverDoc, todayIso) {
  const errors = [];
  const active = [];
  const todayMs = parseStrictIsoDate(todayIso);
  if (todayMs === null) {
    errors.push(`内部エラー: todayIso が不正です: ${todayIso}`);
    return { active, errors };
  }
  if (!waiverDoc || !Array.isArray(waiverDoc.waivers)) {
    errors.push('waivers は配列である必要があります');
    return { active, errors };
  }

  for (let idx = 0; idx < waiverDoc.waivers.length; idx++) {
    const w = waiverDoc.waivers[idx];
    const tag = `waivers[${idx}]`;
    let valid = true;
    if (!w || typeof w !== 'object') {
      errors.push(`${tag}: オブジェクトである必要があります`);
      continue;
    }
    for (const k of ['rule', 'path', 'reason', 'expiresAt']) {
      if (typeof w[k] !== 'string' || w[k].trim() === '') {
        errors.push(`${tag}: ${k} は空でない文字列である必要があります`);
        valid = false;
      }
    }
    if (typeof w.rule === 'string' && !VALID_RULES.has(w.rule)) {
      errors.push(`${tag}: 未知の rule です（${w.rule}）`);
      valid = false;
    }
    if (w.maxValue !== undefined) {
      if (typeof w.maxValue !== 'number' || !Number.isFinite(w.maxValue) || w.maxValue < 0) {
        errors.push(`${tag}: maxValue は 0 以上の有限数値にしてください`);
        valid = false;
      }
    }
    const expMs = parseStrictIsoDate(w.expiresAt);
    if (expMs === null) {
      errors.push(
        `${tag}: expiresAt は実在する YYYY-MM-DD 日付にしてください（${String(w.expiresAt)}）`,
      );
      continue;
    }
    const diffDays = Math.round((expMs - todayMs) / 86_400_000);
    if (diffDays < 0) {
      errors.push(
        `${tag} (${w.rule} ${w.path}): 有効期限切れ（expiresAt=${w.expiresAt} < ${todayIso}）`,
      );
      continue;
    }
    if (diffDays > MAX_WAIVER_DAYS) {
      errors.push(
        `${tag} (${w.rule} ${w.path}): 有効期限が最大 ${MAX_WAIVER_DAYS} 日を超えています（${diffDays} 日先: ${w.expiresAt}）`,
      );
      continue;
    }
    if (valid) {
      active.push({ ...w, daysRemaining: diffDays });
    }
  }
  return { active, errors };
}

/** `git ls-files -z` で NUL 区切りの対象ファイル一覧を取得（日本語・スペース名対応、.claude/** 除外）。 */
export function listRepoFiles(root = ROOT) {
  const out = execFileSync(
    'git',
    ['ls-files', '-z', '--cached', '--others', '--exclude-standard'],
    {
      cwd: root,
      encoding: 'utf8',
      maxBuffer: 32 * 1024 * 1024,
    },
  );
  return out
    .split('\0')
    .filter((p) => p.length > 0 && !p.startsWith('.claude/') && existsSync(join(root, p)))
    .sort();
}

/** `crates/kura-engine/src/lib.rs` 内の全 `mod test_helpers;` 宣言が `#[cfg(test)]` でゲートされているか検証（コメント除外）。 */
export function isTestHelpersProperlyGated(libSource) {
  const clean = stripRustComments(libSource);
  const re = /\bmod\s+test_helpers\s*;/g;
  let m;
  while ((m = re.exec(clean)) !== null) {
    // 宣言直前（前の `;` または `{` または `}` から宣言まで）に `#[cfg(test)]` があること
    const before = clean.slice(0, m.index);
    const boundary = Math.max(
      before.lastIndexOf(';'),
      before.lastIndexOf('{'),
      before.lastIndexOf('}'),
    );
    const prefix = before.slice(boundary + 1);
    const hasCfgTest =
      /#\[\s*cfg\s*\(\s*test\s*\)\s*\]/.test(prefix) &&
      /^(?:\s*(?:#\[[^\]]*\]|pub(?:\([^)]*\))?))*\s*$/.test(prefix);
    if (!hasCfgTest) return false;
  }
  return true;
}

/**
 * ファイルマップ `{ [relPath]: content }` を受け取り、全ルール R1〜R7 の実測値と違反を返す（純粋関数）。
 */
export function evaluateRatchet(fileMap, baselines, waiverDoc, todayIso, options = {}) {
  const requireFreeze = options.requireFreeze !== false;
  const violations = [];
  const measured = {
    lineCounts: {},
    legacyMilestoneTests: [],
    coreMacosCfg: {},
  };

  const { active: activeWaivers, errors: waiverErrors } = validateWaivers(waiverDoc, todayIso);
  for (const e of waiverErrors) {
    violations.push({ rule: 'WAIVER', path: 'scripts/ratchet-waivers.json', message: e });
  }

  const hasWaiver = (rule, path, value) =>
    activeWaivers.some(
      (w) =>
        w.rule === rule &&
        w.path === path &&
        (w.maxValue == null || (typeof value === 'number' && value <= w.maxValue)),
    );

  const paths = Object.keys(fileMap).sort();
  const baseLines = baselines?.lineCounts ?? {};
  const baseLegacy = new Set(baselines?.legacyMilestoneTests ?? []);
  const baseCoreMac = baselines?.coreMacosCfg ?? {};

  for (const rel of paths) {
    const content = fileMap[rel];

    // R1: 行数ラチェット
    const cat = classifyLineCategory(rel);
    if (cat !== null) {
      const lines = cat === 'rustProd' ? countRustProdLines(content) : countLines(content);
      const cap = CAPS[cat];
      if (lines > cap) {
        measured.lineCounts[rel] = lines;
        const allowed = baseLines[rel];
        if (allowed == null) {
          if (!hasWaiver('R1', rel, lines)) {
            violations.push({
              rule: 'R1',
              path: rel,
              message: `新規超過（${cat}: ${lines} 行 > 上限 ${cap} 行）`,
            });
          }
        } else if (lines > allowed) {
          if (!hasWaiver('R1', rel, lines)) {
            violations.push({
              rule: 'R1',
              path: rel,
              message: `ベースラインから増加（${cat}: ${lines} 行 > 基準 ${allowed} 行）`,
            });
          }
        }
      }
    }

    // R2: 履歴名テスト禁止
    if (isLegacyMilestoneTest(rel)) {
      measured.legacyMilestoneTests.push(rel);
      if (!baseLegacy.has(rel) && !hasWaiver('R2', rel)) {
        violations.push({
          rule: 'R2',
          path: rel,
          message:
            '履歴名（m<N>_ / Stage<N>）の新規テスト追加は禁止です。機能ドメイン名で命名してください',
        });
      }
    }

    // R3: Vitest 規約（@vitest-environment / @jest-environment jsdom 両方を禁止）
    if (rel.startsWith('src/') && rel.endsWith('.test.ts') && !rel.endsWith('.dom.test.ts')) {
      if (/@(?:vitest|jest)-environment\s+jsdom/.test(content)) {
        if (!hasWaiver('R3', rel)) {
          violations.push({
            rule: 'R3',
            path: rel,
            message:
              '`.test.ts` に `@vitest-environment` / `@jest-environment jsdom` を書かないでください（`*.dom.test.ts` へ改名してください）',
          });
        }
      }
    }
    if (rel === 'vite.config.ts' && /\bJSDOM_TS_TESTS\b/.test(content)) {
      if (!hasWaiver('R3', rel)) {
        violations.push({
          rule: 'R3',
          path: rel,
          message:
            '`vite.config.ts` に手動配列 `JSDOM_TS_TESTS` を再導入しないでください（`*.dom.test.ts` 規約を使用）',
        });
      }
    }

    // R4: IPC 境界（TypeScript AST 解析）
    if (
      rel.startsWith('src/') &&
      (rel.endsWith('.ts') || rel.endsWith('.tsx')) &&
      !rel.startsWith('src/ipc/') &&
      !rel.startsWith('src/dev/')
    ) {
      const hits = findDirectBindingsImports(content, rel);
      if (hits.length > 0 && !hasWaiver('R4', rel, hits.length)) {
        const locs = hits.map((h) => `L${h.line}(${h.specifier})`).join(', ');
        violations.push({
          rule: 'R4',
          path: rel,
          message: `src/ipc/・src/dev/ 以外から bindings.ts を直接 import / mock しています: ${locs}`,
        });
      }
    }

    // R5: OS 非依存（target_os = "macos"）
    if (rel.endsWith('.rs')) {
      const isEngineFamily =
        rel.startsWith('crates/kura-engine/') ||
        rel.startsWith('crates/kura-test-support/') ||
        rel.startsWith('crates/kura-engine-tests/');
      const isCore =
        rel.startsWith('crates/kura-core/src/') || rel.startsWith('crates/kura-core/tests/');
      if (isEngineFamily || isCore) {
        const hits = findMacosCfgHits(content);
        if (hits.length > 0) {
          if (isEngineFamily) {
            if (!hasWaiver('R5', rel, hits.length)) {
              violations.push({
                rule: 'R5',
                path: rel,
                message: `エンジン系クレートに target_os = "macos" が含まれています（行: ${hits.join(', ')}）`,
              });
            }
          } else {
            measured.coreMacosCfg[rel] = hits.length;
            const allowed = baseCoreMac[rel] ?? 0;
            if (hits.length > allowed && !hasWaiver('R5', rel, hits.length)) {
              violations.push({
                rule: 'R5',
                path: rel,
                message: `kura-core の target_os = "macos" が基準を超過（${hits.length} 件 > 基準 ${allowed} 件、行: ${hits.join(', ')}）`,
              });
            }
          }
        }
      }
    }

    // R6: kura-engine/src/ への非 #[cfg(test)] テストハーネス混入禁止
    if (rel.startsWith('crates/kura-engine/src/')) {
      const sub = rel.slice('crates/kura-engine/src/'.length);
      if (
        sub === 'testing.rs' ||
        sub.startsWith('testing/') ||
        sub === 'testfiles.rs' ||
        sub === 'model/build.rs'
      ) {
        if (!hasWaiver('R6', rel)) {
          violations.push({
            rule: 'R6',
            path: rel,
            message:
              'テスト支援コードは crates/kura-test-support/ に配置してください（kura-engine/src/ への混入禁止）',
          });
        }
      }
    }
  }

  // R6 補足: crates/kura-engine/src/lib.rs の test_helpers がコメント外で #[cfg(test)] ゲートされていること
  const engineLib = fileMap['crates/kura-engine/src/lib.rs'];
  if (typeof engineLib === 'string' && !isTestHelpersProperlyGated(engineLib)) {
    if (!hasWaiver('R6', 'crates/kura-engine/src/lib.rs')) {
      violations.push({
        rule: 'R6',
        path: 'crates/kura-engine/src/lib.rs',
        message: '`mod test_helpers;` は必ず `#[cfg(test)]` でゲートしてください',
      });
    }
  }

  // R7: docs/decisions.md 凍結（通常検査では decisionsFreeze 必須）
  const freeze = baselines?.decisionsFreeze ?? null;
  if (
    requireFreeze &&
    (!freeze || typeof freeze.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(freeze.sha256))
  ) {
    violations.push({
      rule: 'R7',
      path: 'scripts/ratchet-baselines.json',
      message: 'decisionsFreeze が未設定または不正です（R7 を無効化することはできません）',
    });
  } else if (freeze !== null) {
    const decisions = fileMap['docs/decisions.md'];
    if (typeof decisions !== 'string') {
      violations.push({
        rule: 'R7',
        path: 'docs/decisions.md',
        message: '凍結対象の docs/decisions.md が見つかりません',
      });
    } else {
      const actualHash = sha256Lf(decisions);
      if (actualHash !== freeze.sha256 && !hasWaiver('R7', 'docs/decisions.md')) {
        violations.push({
          rule: 'R7',
          path: 'docs/decisions.md',
          message: `凍結済みの docs/decisions.md が変更されました（期待 SHA-256: ${freeze.sha256.slice(0, 12)}…, 実際: ${actualHash.slice(0, 12)}…）。ADR-297 以降は docs/decisions/NNNN-*.md に起票してください`,
        });
      }
      const adr297Plus = /^\|\s*ADR-(?:29[7-9]|[3-9]\d\d|\d{4,})\s*\|/m.exec(
        normalizeLf(decisions),
      );
      if (adr297Plus && !hasWaiver('R7', 'docs/decisions.md')) {
        violations.push({
          rule: 'R7',
          path: 'docs/decisions.md',
          message: `docs/decisions.md に ADR-297 以降の行（${adr297Plus[0].trim()}）が追加されています。docs/decisions/NNNN-*.md を使用してください`,
        });
      }
    }
  }

  return { violations, measured, activeWaivers };
}

/** `--ratchet-down` 用にベースラインを縮小方向のみ更新した新オブジェクトを返す。 */
export function computeRatchetDown(baselines, measured) {
  const nextLineCounts = {};
  for (const [rel, prev] of Object.entries(baselines.lineCounts ?? {})) {
    const cur = measured.lineCounts[rel];
    if (typeof cur === 'number' && cur > 0) {
      nextLineCounts[rel] = Math.min(prev, cur);
    }
  }

  const measuredLegacy = new Set(measured.legacyMilestoneTests);
  const nextLegacy = (baselines.legacyMilestoneTests ?? [])
    .filter((p) => measuredLegacy.has(p))
    .sort();

  const nextCoreMac = {};
  for (const [rel, prev] of Object.entries(baselines.coreMacosCfg ?? {})) {
    const cur = measured.coreMacosCfg[rel];
    if (typeof cur === 'number' && cur > 0) {
      nextCoreMac[rel] = Math.min(prev, cur);
    }
  }

  return {
    version: 1,
    caps: CAPS,
    lineCounts: Object.fromEntries(
      Object.entries(nextLineCounts).sort(([a], [b]) => a.localeCompare(b)),
    ),
    legacyMilestoneTests: nextLegacy,
    coreMacosCfg: Object.fromEntries(
      Object.entries(nextCoreMac).sort(([a], [b]) => a.localeCompare(b)),
    ),
    decisionsFreeze: baselines.decisionsFreeze ?? null,
  };
}

function readRepoFileMap(root = ROOT) {
  const files = listRepoFiles(root);
  const map = {};
  for (const rel of files) {
    if (
      rel.endsWith('.rs') ||
      rel.endsWith('.ts') ||
      rel.endsWith('.tsx') ||
      rel.endsWith('.mjs') ||
      rel.endsWith('.md') ||
      rel === 'vite.config.ts'
    ) {
      map[rel] = readFileSync(join(root, rel), 'utf8');
    }
  }
  return map;
}

function main() {
  const args = new Set(process.argv.slice(2));
  const initMode = args.has('--init');
  const forceInitMode = args.has('--force-init');
  const freezeDecisionsMode = args.has('--freeze-decisions');
  const ratchetDownMode = args.has('--ratchet-down');
  const todayIso = new Date().toISOString().slice(0, 10);

  const fileMap = readRepoFileMap(ROOT);
  const waiverDoc = existsSync(WAIVERS_PATH)
    ? JSON.parse(readFileSync(WAIVERS_PATH, 'utf8'))
    : { waivers: [] };

  if (initMode || forceInitMode) {
    if (initMode && !forceInitMode && existsSync(BASELINES_PATH)) {
      console.error(
        'ERROR: scripts/ratchet-baselines.json は既に存在するため `--init` を拒否しました（縮小更新は `--ratchet-down` を使用してください）',
      );
      process.exit(1);
    }
    const existingFreeze = existsSync(BASELINES_PATH)
      ? (JSON.parse(readFileSync(BASELINES_PATH, 'utf8')).decisionsFreeze ?? null)
      : null;
    const empty = {
      version: 1,
      caps: CAPS,
      lineCounts: {},
      legacyMilestoneTests: [],
      coreMacosCfg: {},
      decisionsFreeze: existingFreeze,
    };
    const { measured } = evaluateRatchet(fileMap, empty, { waivers: [] }, todayIso, {
      requireFreeze: false,
    });
    const out = {
      version: 1,
      caps: CAPS,
      lineCounts: Object.fromEntries(
        Object.entries(measured.lineCounts).sort(([a], [b]) => a.localeCompare(b)),
      ),
      legacyMilestoneTests: [...measured.legacyMilestoneTests].sort(),
      coreMacosCfg: Object.fromEntries(
        Object.entries(measured.coreMacosCfg).sort(([a], [b]) => a.localeCompare(b)),
      ),
      decisionsFreeze: existingFreeze,
    };
    writeFileSync(BASELINES_PATH, `${JSON.stringify(out, null, 2)}\n`, 'utf8');
    console.log(
      `ratchet-baselines.json を生成しました（R1超過=${Object.keys(out.lineCounts).length}, R2履歴テスト=${out.legacyMilestoneTests.length}, R5 kura-core=${Object.keys(out.coreMacosCfg).length}, R7=${out.decisionsFreeze ? '保持' : '未設定'}）`,
    );
    return;
  }

  if (!existsSync(BASELINES_PATH)) {
    console.error(
      'ERROR: scripts/ratchet-baselines.json が見つかりません（`--init` で生成してください）',
    );
    process.exit(1);
  }
  const baselines = JSON.parse(readFileSync(BASELINES_PATH, 'utf8'));

  if (freezeDecisionsMode) {
    const decisions = fileMap['docs/decisions.md'];
    if (typeof decisions !== 'string') {
      console.error('ERROR: docs/decisions.md が見つかりません');
      process.exit(1);
    }
    baselines.decisionsFreeze = {
      sha256: sha256Lf(decisions),
      maxLegacyAdr: 296,
      frozenAt: todayIso,
    };
    writeFileSync(BASELINES_PATH, `${JSON.stringify(baselines, null, 2)}\n`, 'utf8');
    console.log(
      `R7 を有効化しました（docs/decisions.md SHA-256: ${baselines.decisionsFreeze.sha256}）`,
    );
    return;
  }

  const { violations, measured, activeWaivers } = evaluateRatchet(
    fileMap,
    baselines,
    waiverDoc,
    todayIso,
  );

  if (activeWaivers.length > 0) {
    console.log(`有効中のラチェット Waiver（${activeWaivers.length} 件）:`);
    for (const w of activeWaivers) {
      console.log(
        `  - [${w.rule}] ${w.path} (期限: ${w.expiresAt} / 残 ${w.daysRemaining} 日) 理由: ${w.reason}`,
      );
    }
  }

  if (violations.length > 0) {
    console.error(`構造ラチェット違反（${violations.length} 件）:`);
    for (const v of violations) {
      console.error(`  [${v.rule}] ${v.path}: ${v.message}`);
    }
    process.exit(1);
  }

  if (ratchetDownMode) {
    const shrunk = computeRatchetDown(baselines, measured);
    const beforeCount =
      Object.keys(baselines.lineCounts ?? {}).length +
      (baselines.legacyMilestoneTests ?? []).length +
      Object.keys(baselines.coreMacosCfg ?? {}).length;
    const afterCount =
      Object.keys(shrunk.lineCounts).length +
      shrunk.legacyMilestoneTests.length +
      Object.keys(shrunk.coreMacosCfg).length;
    writeFileSync(BASELINES_PATH, `${JSON.stringify(shrunk, null, 2)}\n`, 'utf8');
    console.log(
      `ratchet-baselines.json を縮小更新しました（エントリ数: ${beforeCount} -> ${afterCount}）`,
    );
    return;
  }

  console.log(
    `構造ラチェット: OK（R1監視=${Object.keys(baselines.lineCounts ?? {}).length}件, R2凍結=${(baselines.legacyMilestoneTests ?? []).length}件, R5 kura-core=${Object.keys(baselines.coreMacosCfg ?? {}).length}件, R7=有効, Waiver=${activeWaivers.length}件）`,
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
