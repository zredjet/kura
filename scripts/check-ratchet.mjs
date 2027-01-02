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
 *   R5: OS 非依存（kura-engine・kura-edit-contract・kura-editor-runtime・kura-core-test-support 系で target_os = "macos" 0 件、kura-core は既存ベースライン以下）
 *   R6: テスト支援クレート／ハーネスの本番混入禁止（kura-engine/src/・本番 Cargo.toml 依存境界）
 *   R7: docs/decisions.md 凍結（SHA-256 ハッシュ一致＋ADR-297 以降の行禁止。凍結記録の欠落も違反）
 *   R8: kura-editor-runtime 本番コード内の DB / Library 結合参照数ラチェット（純減のみ許可）
 *   R9: レガシー巨大文書 5 本（data-model/editing/architecture/roadmap/design.md）の追記禁止（行数＋UTF-8 バイト数ともに純増禁止）
 */

import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { basename, dirname, join, posix, resolve } from 'node:path';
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

export const VALID_RULES = new Set(['R1', 'R2', 'R3', 'R4', 'R5', 'R6', 'R7', 'R8', 'R9']);
export const MAX_WAIVER_DAYS = 30;
export const LEGACY_FROZEN_DOCS = [
  'docs/architecture.md',
  'docs/data-model.md',
  'docs/design.md',
  'docs/editing.md',
  'docs/roadmap.md',
];

export function countUtf8Bytes(text) {
  return Buffer.byteLength(normalizeLf(text), 'utf8');
}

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

/** `#[cfg(test)]`（末尾カンマ含む）または `#[cfg(all(..., test, ...))]` 属性か判定する。 */
function isTestOnlyCfgAttr(rawAttr) {
  const clean = stripRustComments(rawAttr).replace(/\s+/g, '');
  if (clean === '#[cfg(test)]' || clean === '#[cfg(test,)]') return true;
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
 * 行番号集合（1-indexed）と文字オフセット範囲 `[start, end)` 一覧を返す。
 */
export function collectRustTestSpans(source) {
  const text = normalizeLf(source);
  const totalLines = countLines(text);
  const excludedLines = new Set();
  const excludedSpans = [];
  if (totalLines === 0) return { excludedLines, excludedSpans };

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

        excludedSpans.push([attrStartIdx, cur.i]);
        for (let ln = attrStartLine; ln <= lastNonTriviaLine; ln++) {
          excludedLines.add(ln);
        }
      }
      continue;
    }
    lx.advance(1);
  }

  return { excludedLines, excludedSpans };
}

/**
 * Rust ソースから `#[cfg(test)]`（および `#[cfg(all(test, ...))]`）付きの
 * 行番号（1-indexed）集合を返す。
 */
export function collectRustTestLines(source) {
  return collectRustTestSpans(source).excludedLines;
}

function isOffsetInSpans(idx, spans) {
  for (const [start, end] of spans) {
    if (idx < start) return false;
    if (idx < end) return true;
  }
  return false;
}

/**
 * Rust ソースから `#[cfg(test)]`（および `#[cfg(all(test, ...))]`）付きの
 * アイテム・フィールド・列挙子・引数・match 腕を除いた本番行数を数える。
 */
export function countRustProdLines(source) {
  const totalLines = countLines(source);
  if (totalLines === 0) return 0;
  const excludedLines = collectRustTestLines(source);
  return Math.max(0, totalLines - excludedLines.size);
}

/** `use ...;` のツリーから `(segments, alias)` 葉一覧を展開する（R8 結合別名追跡用）。 */
function parseUseTreeLeaves(body, prefix = []) {
  const leaves = [];
  let i = 0;
  const len = body.length;

  const skipWs = () => {
    while (i < len && /\s/.test(body[i])) i++;
  };
  const readWord = () => {
    skipWs();
    const start = i;
    while (i < len && /[A-Za-z0-9_]/.test(body[i])) i++;
    return body.slice(start, i);
  };

  while (i < len) {
    skipWs();
    if (i >= len) break;
    if (body[i] === ',') {
      i++;
      continue;
    }
    const segs = [...prefix];
    let doneGroup = false;
    while (i < len) {
      skipWs();
      if (body[i] === ':' && body[i + 1] === ':') {
        i += 2;
        continue;
      }
      if (body[i] === '{') {
        const groupStart = i + 1;
        let depth = 1;
        i++;
        while (i < len && depth > 0) {
          if (body[i] === '{') depth++;
          else if (body[i] === '}') depth--;
          i++;
        }
        const inner = body.slice(groupStart, i - 1);
        leaves.push(...parseUseTreeLeaves(inner, segs));
        doneGroup = true;
        break;
      }
      if (body[i] === '*') {
        segs.push('*');
        i++;
        break;
      }
      const w = readWord();
      if (!w) {
        i++;
        break;
      }
      if (w === 'as') {
        const alias = readWord();
        if (segs.length > 0) {
          leaves.push({ segments: segs, alias: alias || null });
        }
        doneGroup = true;
        break;
      }
      segs.push(w);
      skipWs();
      if (body[i] === ':' && body[i + 1] === ':') {
        i += 2;
        continue;
      }
      if (body.slice(i, i + 2) === 'as' && !/[A-Za-z0-9_]/.test(body[i + 2] ?? '')) {
        i += 2;
        const alias = readWord();
        leaves.push({ segments: segs, alias: alias || null });
        doneGroup = true;
        break;
      }
      break;
    }
    if (!doneGroup && segs.length > prefix.length) {
      leaves.push({ segments: segs, alias: null });
    }
    skipWs();
    if (body[i] === ',') i++;
  }
  return leaves;
}

/**
 * `crates/kura-editor-runtime/src/` 本番コード内の DB / `Library` 結合参照
 * （`rusqlite`・`Connection`・`Library`・`.db()`・`kura_core::db`・グループ import・`as` 別名）
 * の件数を数える（R8。コメント・文字列・`#[cfg(test)]` バイト範囲除外）。
 */
export function countEditorCoreCoupling(source) {
  const text = normalizeLf(source);
  const { excludedSpans } = collectRustTestSpans(text);

  // 第 1 パス: 本番 `use ...;` から別名を収集（前方参照にも対応）
  const coreRootAliases = new Set();
  const directAliases = new Set();
  const clean = stripRustComments(text);
  {
    const lx1 = createRustCursor(text);
    const { cur, len } = lx1;
    while (cur.i < len) {
      if (lx1.skipTriviaToken()) continue;
      if (isOffsetInSpans(cur.i, excludedSpans)) {
        cur.i++;
        continue;
      }
      if (/[A-Za-z_]/.test(text[cur.i])) {
        const start = cur.i;
        const ident = lx1.readIdent();
        if (ident === 'use' && (start === 0 || !/[A-Za-z0-9_]/.test(text[start - 1]))) {
          const bodyStart = cur.i;
          while (cur.i < len && text[cur.i] !== ';') {
            if (lx1.skipTriviaToken()) continue;
            lx1.advance(1);
          }
          const useBody = clean.slice(bodyStart, cur.i);
          for (const leaf of parseUseTreeLeaves(useBody)) {
            const segs = leaf.segments.filter((s) => s !== 'self');
            const alias = leaf.alias;
            if (!alias || alias === '_' || segs.length === 0) continue;
            if (segs.length === 1 && segs[0] === 'kura_core') {
              coreRootAliases.add(alias);
            } else if (
              segs[0] === 'rusqlite' ||
              segs[segs.length - 1] === 'Library' ||
              segs[segs.length - 1] === 'Connection' ||
              ((segs[0] === 'kura_core' || coreRootAliases.has(segs[0])) && segs[1] === 'db')
            ) {
              directAliases.add(alias);
            }
          }
          if (cur.i < len && text[cur.i] === ';') lx1.advance(1);
          continue;
        }
        continue;
      }
      lx1.advance(1);
    }
  }

  // 第 2 パス: 本番トークン列から結合参照をカウント
  const lx = createRustCursor(text);
  const { cur, len } = lx;
  let count = 0;
  let prevIdent = '';

  while (cur.i < len) {
    if (lx.skipTriviaToken()) continue;
    if (isOffsetInSpans(cur.i, excludedSpans)) {
      lx.advance(1);
      prevIdent = '';
      continue;
    }
    const ch = text[cur.i];

    // `.db(...)` / `.library(...)` メソッド呼び出しをカウント（生の Db / Library 露出防止）
    if (ch === '.') {
      lx.advance(1);
      const savedI = cur.i;
      const savedLine = cur.line;
      lx.skipWhitespaceAndComments();
      const field = lx.readIdent();
      if (field === 'db' || field === 'library') {
        lx.skipWhitespaceAndComments();
        if (text[cur.i] === '(') {
          count++;
          prevIdent = field;
          continue;
        }
      }
      cur.i = savedI;
      cur.line = savedLine;
      prevIdent = '';
      continue;
    }

    if (/[A-Za-z_]/.test(ch)) {
      const ident = lx.readIdent();
      const isAliasDeclSite = prevIdent === 'as';
      prevIdent = ident;

      if (ident === 'rusqlite' || ident === 'Connection' || ident === 'Library') {
        count++;
        continue;
      }
      if (!isAliasDeclSite && directAliases.has(ident)) {
        count++;
        continue;
      }
      if (ident === 'kura_core' || (!isAliasDeclSite && coreRootAliases.has(ident))) {
        const savedI = cur.i;
        const savedLine = cur.line;
        lx.skipWhitespaceAndComments();
        if (text[cur.i] === ':' && text[cur.i + 1] === ':') {
          lx.advance(2);
          lx.skipWhitespaceAndComments();
          if (text[cur.i] === '{') {
            // `kura_core::{..., db, db::..., db as d, ...}` のトップレベル `db` を検出
            const braceStart = cur.i + 1;
            lx.skipBalanced('{', '}');
            const groupText = clean.slice(braceStart, cur.i - 1);
            for (const leaf of parseUseTreeLeaves(groupText)) {
              if (leaf.segments[0] === 'db') count++;
            }
            // 中身（例: `library::Library`）も通常走査させるため位置を戻す
            cur.i = savedI;
            cur.line = savedLine;
          } else {
            const nextIdent = lx.readIdent();
            if (nextIdent === 'db') {
              count++;
              prevIdent = 'db';
            } else {
              cur.i = savedI;
              cur.line = savedLine;
            }
          }
        } else {
          cur.i = savedI;
          cur.line = savedLine;
        }
        continue;
      }
      continue;
    }

    if (!/\s/.test(ch)) prevIdent = '';
    lx.advance(1);
  }
  return count;
}

/** TOML 1 行から文字列外コメントを除去する（バックスラッシュ連続エスケープ対応）。 */
function stripTomlComment(rawLine) {
  let out = '';
  let inDouble = false;
  let inSingle = false;
  for (let i = 0; i < rawLine.length; i++) {
    const ch = rawLine[i];
    if (ch === '"' && !inSingle) {
      let bs = 0;
      for (let j = i - 1; j >= 0 && rawLine[j] === '\\'; j--) bs++;
      if (bs % 2 === 0) inDouble = !inDouble;
    } else if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
    } else if (ch === '#' && !inDouble && !inSingle) {
      break;
    }
    out += ch;
  }
  return out;
}

function unquoteTomlKey(seg) {
  const s = seg.trim();
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    return s.slice(1, -1).replace(/\\(["\\])/g, '$1');
  }
  if (s.length >= 2 && s.startsWith("'") && s.endsWith("'")) {
    return s.slice(1, -1);
  }
  return s;
}

/** TOML のドット区切りキー列（引用符付きセグメント対応）を分割して非引用化する。 */
function splitTomlKeyPath(expr) {
  const parts = [];
  let cur = '';
  let inDouble = false;
  let inSingle = false;
  for (let i = 0; i < expr.length; i++) {
    const ch = expr[i];
    if (ch === '"' && !inSingle) {
      let bs = 0;
      for (let j = i - 1; j >= 0 && expr[j] === '\\'; j--) bs++;
      if (bs % 2 === 0) inDouble = !inDouble;
      cur += ch;
    } else if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
      cur += ch;
    } else if (ch === '.' && !inDouble && !inSingle) {
      if (cur.trim()) parts.push(unquoteTomlKey(cur));
      cur = '';
    } else {
      cur += ch;
    }
  }
  if (cur.trim()) parts.push(unquoteTomlKey(cur));
  return parts;
}

/** TOML の値文字列から先頭の文字列リテラルを抽出する（なければ null）。 */
function parseTomlStringValue(rhs) {
  const s = rhs.trim();
  if (s.startsWith('"')) {
    let i = 1;
    let out = '';
    while (i < s.length) {
      if (s[i] === '\\' && i + 1 < s.length) {
        out += s[i + 1];
        i += 2;
      } else if (s[i] === '"') {
        return out;
      } else {
        out += s[i];
        i++;
      }
    }
    return null;
  }
  if (s.startsWith("'")) {
    const end = s.indexOf("'", 1);
    return end >= 1 ? s.slice(1, end) : null;
  }
  return null;
}

/** TOML インラインテーブル `{ ... }` のトップレベル `package = "..."` および `workspace = true` を抽出する。 */
function extractInlineDepInfo(rhs) {
  const s = rhs.trim();
  if (!s.startsWith('{')) return { pkg: null, workspace: false };
  let depth = 0;
  let inDouble = false;
  let inSingle = false;
  let entryStart = 1;
  const entries = [];
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (ch === '"' && !inSingle) {
      let bs = 0;
      for (let j = i - 1; j >= 0 && s[j] === '\\'; j--) bs++;
      if (bs % 2 === 0) inDouble = !inDouble;
    } else if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
    } else if (!inDouble && !inSingle) {
      if (ch === '{' || ch === '[') depth++;
      else if (ch === '}' || ch === ']') {
        if (depth === 1 && ch === '}') {
          entries.push(s.slice(entryStart, i));
          break;
        }
        depth--;
      } else if (ch === ',' && depth === 1) {
        entries.push(s.slice(entryStart, i));
        entryStart = i + 1;
      }
    }
  }
  let pkg = null;
  let workspace = false;
  for (const entry of entries) {
    const eq = entry.indexOf('=');
    if (eq < 0) continue;
    const key = unquoteTomlKey(entry.slice(0, eq));
    const val = entry.slice(eq + 1).trim();
    if (key === 'package') {
      pkg = parseTomlStringValue(val);
    } else if (key === 'workspace' && val === 'true') {
      workspace = true;
    }
  }
  return { pkg, workspace };
}

function findTomlAssignmentEq(trimmed) {
  let inDouble = false;
  let inSingle = false;
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (ch === '"' && !inSingle) {
      let bs = 0;
      for (let j = i - 1; j >= 0 && trimmed[j] === '\\'; j--) bs++;
      if (bs % 2 === 0) inDouble = !inDouble;
    } else if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
    } else if (ch === '=' && !inDouble && !inSingle) {
      return i;
    }
  }
  return -1;
}

/**
 * ルート `Cargo.toml` の `[workspace.dependencies]` から `alias -> package` リネーム表を抽出する（R6）。
 */
export function parseWorkspaceDepAliases(source) {
  const aliases = new Map();
  if (!source) return aliases;
  let inRoot = true;
  let section = 'other';
  let activeAlias = null;

  for (const rawLine of normalizeLf(source).split('\n')) {
    const trimmed = stripTomlComment(rawLine).trim();
    if (!trimmed) continue;

    if (trimmed.startsWith('[[') && trimmed.endsWith(']]')) {
      inRoot = false;
      section = 'other';
      activeAlias = null;
      continue;
    }
    if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
      inRoot = false;
      const segs = splitTomlKeyPath(trimmed.slice(1, -1).trim());
      if (segs[0] === 'workspace' && segs[1] === 'dependencies') {
        if (segs.length === 2) {
          section = 'ws-deps';
          activeAlias = null;
        } else if (segs.length === 3) {
          section = 'ws-dep-sub';
          activeAlias = segs[2];
        } else {
          section = 'other';
          activeAlias = null;
        }
      } else {
        section = 'other';
        activeAlias = null;
      }
      continue;
    }

    const eqIdx = findTomlAssignmentEq(trimmed);
    if (eqIdx < 0) continue;
    const keyPath = splitTomlKeyPath(trimmed.slice(0, eqIdx).trim());
    const rhs = trimmed.slice(eqIdx + 1).trim();
    if (keyPath.length === 0) continue;

    if (
      inRoot &&
      keyPath[0] === 'workspace' &&
      keyPath[1] === 'dependencies' &&
      keyPath.length >= 3
    ) {
      const alias = keyPath[2];
      if (keyPath.length === 3) {
        const { pkg } = extractInlineDepInfo(rhs);
        if (pkg) aliases.set(alias, pkg);
      } else if (keyPath.length === 4 && keyPath[3] === 'package') {
        const pkg = parseTomlStringValue(rhs);
        if (pkg) aliases.set(alias, pkg);
      }
      continue;
    }

    if (section === 'ws-dep-sub' && activeAlias) {
      if (keyPath.length === 1 && keyPath[0] === 'package') {
        const pkg = parseTomlStringValue(rhs);
        if (pkg) aliases.set(activeAlias, pkg);
      }
      continue;
    }

    if (section === 'ws-deps') {
      const alias = keyPath[0];
      if (keyPath.length === 1) {
        const { pkg } = extractInlineDepInfo(rhs);
        if (pkg) aliases.set(alias, pkg);
      } else if (keyPath.length === 2 && keyPath[1] === 'package') {
        const pkg = parseTomlStringValue(rhs);
        if (pkg) aliases.set(alias, pkg);
      }
    }
  }
  return aliases;
}

/**
 * Cargo.toml から `[dependencies]` / `[build-dependencies]` / `[dev-dependencies]`、
 * ルートレベルのドット記法（`dependencies.serde.workspace = true` 等）、および
 * `[target.<cfg>.*dependencies]` の実パッケージ名（`package = "..."`・workspace リネーム解決済み）を抽出する（R6）。
 * `[package.metadata.*.dependencies]` や `[workspace.dependencies]` は除外する。
 */
export function parseCargoTomlDeps(source, workspaceAliases = null) {
  const prodAliases = new Map();
  const devAliases = new Map();
  let inRoot = true;
  let section = 'other';
  let activeSub = null; // { kind: 'prod' | 'dev', scopeKey: string, alias: string }
  let sectionCounter = 0;

  const classifyTable = (header) => {
    const segs = splitTomlKeyPath(header);
    if (segs.length === 0) return { section: 'other', sub: null };
    if (segs[0] === 'dependencies' || segs[0] === 'build-dependencies') {
      if (segs.length === 1) return { section: 'prod', sub: null };
      if (segs.length === 2) return { section: 'prod-sub', sub: segs[1] };
      return { section: 'other', sub: null };
    }
    if (segs[0] === 'dev-dependencies') {
      if (segs.length === 1) return { section: 'dev', sub: null };
      if (segs.length === 2) return { section: 'dev-sub', sub: segs[1] };
      return { section: 'other', sub: null };
    }
    if (segs[0] === 'target' && segs.length >= 3) {
      const kindSeg = segs[2];
      if (kindSeg === 'dependencies' || kindSeg === 'build-dependencies') {
        if (segs.length === 3) return { section: 'prod', sub: null };
        if (segs.length === 4) return { section: 'prod-sub', sub: segs[3] };
      } else if (kindSeg === 'dev-dependencies') {
        if (segs.length === 3) return { section: 'dev', sub: null };
        if (segs.length === 4) return { section: 'dev-sub', sub: segs[3] };
      }
    }
    return { section: 'other', sub: null };
  };

  const recordAlias = (kind, scopeKey, alias, pkg, workspace = false) => {
    const target = kind === 'prod' ? prodAliases : devAliases;
    const mapKey = `${scopeKey}\0${alias}`;
    const prev = target.get(mapKey);
    if (prev == null) {
      target.set(mapKey, { alias, pkg: pkg ?? null, workspace: Boolean(workspace) });
    } else {
      if (pkg) prev.pkg = pkg;
      if (workspace) prev.workspace = true;
    }
  };

  const recordDottedDep = (kind, scopeKey, alias, tail, rhs) => {
    if (tail.length === 0) {
      const info = extractInlineDepInfo(rhs);
      recordAlias(kind, scopeKey, alias, info.pkg, info.workspace);
    } else if (tail.length === 1 && tail[0] === 'package') {
      const pkg = parseTomlStringValue(rhs);
      recordAlias(kind, scopeKey, alias, pkg, false);
    } else if (tail.length === 1 && tail[0] === 'workspace' && rhs === 'true') {
      recordAlias(kind, scopeKey, alias, null, true);
    } else {
      recordAlias(kind, scopeKey, alias, null, false);
    }
  };

  for (const rawLine of normalizeLf(source).split('\n')) {
    const trimmed = stripTomlComment(rawLine).trim();
    if (!trimmed) continue;

    if (trimmed.startsWith('[[') && trimmed.endsWith(']]')) {
      inRoot = false;
      section = 'other';
      activeSub = null;
      continue;
    }
    if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
      inRoot = false;
      sectionCounter++;
      const header = trimmed.slice(1, -1).trim();
      const cls = classifyTable(header);
      section = cls.section;
      if (cls.section === 'prod-sub' && cls.sub) {
        activeSub = { kind: 'prod', scopeKey: `sub-${sectionCounter}`, alias: cls.sub };
        recordAlias('prod', activeSub.scopeKey, cls.sub, null, false);
      } else if (cls.section === 'dev-sub' && cls.sub) {
        activeSub = { kind: 'dev', scopeKey: `sub-${sectionCounter}`, alias: cls.sub };
        recordAlias('dev', activeSub.scopeKey, cls.sub, null, false);
      } else {
        activeSub = null;
      }
      continue;
    }

    const eqIdx = findTomlAssignmentEq(trimmed);
    if (eqIdx < 0) continue;

    const lhs = trimmed.slice(0, eqIdx).trim();
    const rhs = trimmed.slice(eqIdx + 1).trim();
    const keyPath = splitTomlKeyPath(lhs);
    if (keyPath.length === 0) continue;

    if (inRoot) {
      if (
        (keyPath[0] === 'dependencies' || keyPath[0] === 'build-dependencies') &&
        keyPath.length >= 2
      ) {
        recordDottedDep('prod', `root-${keyPath[0]}`, keyPath[1], keyPath.slice(2), rhs);
      } else if (keyPath[0] === 'dev-dependencies' && keyPath.length >= 2) {
        recordDottedDep('dev', 'root-dev-dependencies', keyPath[1], keyPath.slice(2), rhs);
      } else if (keyPath[0] === 'target' && keyPath.length >= 4) {
        const kindSeg = keyPath[2];
        if (kindSeg === 'dependencies' || kindSeg === 'build-dependencies') {
          recordDottedDep(
            'prod',
            `root-target-${keyPath[1]}-${kindSeg}`,
            keyPath[3],
            keyPath.slice(4),
            rhs,
          );
        } else if (kindSeg === 'dev-dependencies') {
          recordDottedDep(
            'dev',
            `root-target-${keyPath[1]}-${kindSeg}`,
            keyPath[3],
            keyPath.slice(4),
            rhs,
          );
        }
      }
      continue;
    }

    if (activeSub) {
      if (keyPath.length === 1 && keyPath[0] === 'package') {
        const pkg = parseTomlStringValue(rhs);
        if (pkg) recordAlias(activeSub.kind, activeSub.scopeKey, activeSub.alias, pkg, false);
      } else if (keyPath.length === 1 && keyPath[0] === 'workspace' && rhs === 'true') {
        recordAlias(activeSub.kind, activeSub.scopeKey, activeSub.alias, null, true);
      }
      continue;
    }

    if (section === 'prod' || section === 'dev') {
      recordDottedDep(section, `sec-${sectionCounter}`, keyPath[0], keyPath.slice(1), rhs);
    }
  }

  const resolvePkg = (entry) =>
    entry.pkg ?? (entry.workspace && workspaceAliases?.get(entry.alias)) ?? entry.alias;

  const prod = new Set();
  for (const entry of prodAliases.values()) {
    prod.add(resolvePkg(entry));
  }
  const dev = new Set();
  for (const entry of devAliases.values()) {
    dev.add(resolvePkg(entry));
  }
  return { prod, dev };
}

/** `cfg(...)` 本体からコメントと文字列リテラルの中身を空文字へ置換する（識別子検査時の文字列内誤検出防止）。 */
function stripCfgCommentsAndStrings(body) {
  const lx = createRustCursor(body);
  const { cur, len } = lx;
  let out = '';
  while (cur.i < len) {
    const start = cur.i;
    if (lx.skipTriviaToken()) {
      const slice = body.slice(start, cur.i);
      out += slice.replace(/[^\n]/g, ' ');
      continue;
    }
    out += body[cur.i];
    lx.advance(1);
  }
  return out;
}

function scanCfgPredicates(source, matchFn) {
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
          const rawBody = text.slice(bodyStart, cur.i - 1);
          matchFn(rawBody, startLine, hits);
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

/**
 * 1 パスの Rust 字句解析でコメント・通常文字列・生文字列・文字リテラルを正しく飛ばしつつ、
 * `#[cfg(...)]` / `#[cfg_attr(...)]` / `cfg!(...)` / `cfg![...]` / `cfg!{...}` 内の
 * `target_os = "macos"`（生文字列含む）の出現行番号をすべて返す（R5 互換ヘルパ）。
 */
export function findMacosCfgHits(source) {
  return scanCfgPredicates(source, (rawBody, startLine, hits) => {
    const body = stripRustComments(rawBody);
    const re = /\btarget_os\s*=\s*(?:"macos"|r(#*)"macos"\1)/g;
    let m;
    while ((m = re.exec(body)) !== null) {
      const extraLines = body.slice(0, m.index).split('\n').length - 1;
      hits.push(startLine + extraLines);
    }
  });
}

/**
 * OS 非依存クレート向け R5 検査：`#[cfg(...)]` / `#[cfg_attr(...)]` / `cfg!(...)` 内の
 * あらゆる `target_os` / `target_vendor` 述語（値・否定・エスケープ不問）の出現行番号を返す。
 */
export function findTargetOsCfgHits(source) {
  return scanCfgPredicates(source, (rawBody, startLine, hits) => {
    const body = stripCfgCommentsAndStrings(rawBody);
    const re = /\b(?:target_os|target_vendor)\b/g;
    let m;
    while ((m = re.exec(body)) !== null) {
      const extraLines = body.slice(0, m.index).split('\n').length - 1;
      hits.push(startLine + extraLines);
    }
  });
}

const SRC_BINDINGS_RE = /^src\/ipc\/(?:bindings(?:\.[cm]?[jt]s)?|generated(?:\/.*)?)$/;
const FALLBACK_BINDINGS_RE = /(?:^|\/)(?:bindings(?:\.[cm]?[jt]s)?|ipc\/generated(?:\/.*)?)$/;

function isBindingsSpecifier(spec, fileName) {
  const clean = spec.split(/[?#]/, 1)[0];
  if (!clean) return false;
  const normFile = fileName.replace(/\\/g, '/');
  const normClean = posix.normalize(clean);
  if (clean.startsWith('.')) {
    const resolved = posix.normalize(posix.join(posix.dirname(normFile), clean));
    return SRC_BINDINGS_RE.test(resolved) || FALLBACK_BINDINGS_RE.test(normClean);
  }
  const normalized = posix.normalize(clean.replace(/^\/+/, ''));
  return SRC_BINDINGS_RE.test(normalized) || FALLBACK_BINDINGS_RE.test(normalized);
}

function extractStaticStringLiteral(node) {
  if (!node) return null;
  if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)) {
    return node.text;
  }
  return null;
}

/**
 * TypeScript コンパイラ AST により、コメントや通常文字列の誤検出なしに
 * `bindings` / `src/ipc/generated/`（相対正規化・`.ts`/`.js`/クエリ付き/`vi.mock`/`import.meta.glob` 等）
 * への直接参照を検出する（R4）。
 */
export function findDirectBindingsImports(source, fileName = 'file.tsx') {
  const text = normalizeLf(source);
  const kind = fileName.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
  const sf = ts.createSourceFile(fileName, text, ts.ScriptTarget.Latest, true, kind);
  const hits = [];

  const recordIfBindings = (specNode) => {
    const spec = extractStaticStringLiteral(specNode);
    if (spec != null && isBindingsSpecifier(spec, fileName)) {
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
      const isImportMetaGlob =
        ts.isPropertyAccessExpression(expr) &&
        ts.isMetaProperty(expr.expression) &&
        expr.expression.keywordToken === ts.SyntaxKind.ImportKeyword &&
        expr.name.text === 'glob';
      if ((isDynamicImport || isRequire || isViMock) && node.arguments.length > 0) {
        recordIfBindings(node.arguments[0]);
      } else if (isImportMetaGlob && node.arguments.length > 0) {
        const arg0 = node.arguments[0];
        if (ts.isArrayLiteralExpression(arg0)) {
          for (const elem of arg0.elements) recordIfBindings(elem);
        } else {
          recordIfBindings(arg0);
        }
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
    relPath.startsWith('src/ipc/generated/') ||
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
      relPath.startsWith('crates/kura-core-test-support/') ||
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
    if (w.rule === 'R9') {
      if (
        typeof w.maxLines !== 'number' ||
        !Number.isFinite(w.maxLines) ||
        w.maxLines < 0 ||
        typeof w.maxBytes !== 'number' ||
        !Number.isFinite(w.maxBytes) ||
        w.maxBytes < 0
      ) {
        errors.push(
          `${tag}: R9 waiver には 0 以上の有限数値 maxLines と maxBytes の両方が必須です`,
        );
        valid = false;
      }
    } else {
      for (const boundKey of ['maxLines', 'maxBytes']) {
        if (w[boundKey] !== undefined) {
          if (typeof w[boundKey] !== 'number' || !Number.isFinite(w[boundKey]) || w[boundKey] < 0) {
            errors.push(`${tag}: ${boundKey} は 0 以上の有限数値にしてください`);
            valid = false;
          }
        }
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
 * `crates/kura-editor-runtime/src/` のモジュール木を `lib.rs` から走査し、
 * `#[cfg(test)]`・`#[path = "..."]`・インライン `mod a { mod b; }` を含めて
 * 「`#[cfg(test)]` 経由でのみ到達可能なファイル集合（`testOnly`）」を返す（R8 共有ヘルパ・フェイルクローズ）。
 *
 * 到達不能／判定不能なファイルは `testOnly` に含めないため、R8 とアーキテクチャ監査の両方で必ず検査対象になる。
 */
export function classifyEditorRuntimeFiles(fileMap) {
  const prefix = 'crates/kura-editor-runtime/src/';
  const rootFile = `${prefix}lib.rs`;
  if (typeof fileMap[rootFile] !== 'string') return null;

  const prodReachable = new Set([rootFile]);
  const testReachable = new Set();
  const visited = new Set();
  const queue = [{ file: rootFile, inTest: false }];

  const extractPathAttr = (attrBody) => {
    const clean = stripRustComments(attrBody).trim();
    const m = /^path\s*=\s*("[^"]*"|r#*"[^"]*"#*)$/.exec(clean);
    if (!m) return null;
    const raw = m[1];
    if (raw.startsWith('"')) return parseTomlStringValue(raw);
    const firstQ = raw.indexOf('"');
    const lastQ = raw.lastIndexOf('"');
    return firstQ >= 0 && lastQ > firstQ ? raw.slice(firstQ + 1, lastQ) : null;
  };

  const isCfgTestAttr = (attrBody) => {
    const clean = stripRustComments(attrBody).trim();
    return /^cfg\s*\(\s*test\s*,?\s*\)$/.test(clean);
  };

  const scanModDecls = (text, startPos, endPos, baseDir, parentDir, inheritedTest, out) => {
    const lx = createRustCursor(text);
    const { cur } = lx;
    cur.i = startPos;
    let pendingCfgTest = false;
    let pendingPath = null;
    let braceDepth = 0;

    while (cur.i < endPos) {
      if (lx.skipTriviaToken()) continue;
      if (cur.i >= endPos) break;
      const ch = text[cur.i];

      if (braceDepth === 0 && ch === '#' && text[cur.i + 1] === '[') {
        const attrStart = cur.i + 2;
        lx.advance(1); // '[' へ
        lx.skipBalanced('[', ']');
        const attrBody = text.slice(attrStart, cur.i - 1);
        if (isCfgTestAttr(attrBody)) pendingCfgTest = true;
        const p = extractPathAttr(attrBody);
        if (p) pendingPath = p;
        continue;
      }

      if (braceDepth === 0 && /[A-Za-z_]/.test(ch)) {
        const ident = lx.readIdent();
        if (ident === 'pub') {
          lx.skipWhitespaceAndComments();
          if (text[cur.i] === '(') lx.skipBalanced('(', ')');
          continue;
        }
        if (ident === 'unsafe') {
          continue;
        }
        if (ident === 'mod') {
          lx.skipWhitespaceAndComments();
          const name = lx.readIdent();
          lx.skipWhitespaceAndComments();
          const isTestMod = inheritedTest || pendingCfgTest;
          const customPath = pendingPath;
          pendingCfgTest = false;
          pendingPath = null;
          if (name && text[cur.i] === ';') {
            lx.advance(1);
            out.push({ name, customPath, baseDir, parentDir, inTest: isTestMod });
          } else if (name && text[cur.i] === '{') {
            const innerStart = cur.i + 1;
            lx.skipBalanced('{', '}');
            const innerEnd = cur.i - 1;
            const nextBase = customPath
              ? posix.normalize(posix.join(baseDir, customPath))
              : posix.join(baseDir, name);
            scanModDecls(text, innerStart, innerEnd, nextBase, nextBase, isTestMod, out);
          }
          continue;
        }
        // mod 以外のアイテムが来たら保留属性をリセット
        pendingCfgTest = false;
        pendingPath = null;
        continue;
      }

      if (ch === '{') {
        braceDepth++;
        pendingCfgTest = false;
        pendingPath = null;
        lx.advance(1);
        continue;
      }
      if (ch === '}') {
        braceDepth = Math.max(0, braceDepth - 1);
        lx.advance(1);
        continue;
      }
      if (ch === ';') {
        pendingCfgTest = false;
        pendingPath = null;
        lx.advance(1);
        continue;
      }
      lx.advance(1);
    }
  };

  while (queue.length > 0) {
    const { file, inTest } = queue.pop();
    const visitKey = `${file}\0${inTest ? '1' : '0'}`;
    if (visited.has(visitKey)) continue;
    visited.add(visitKey);
    const content = fileMap[file];
    if (typeof content !== 'string') continue;

    const base = basename(file);
    const fileDir = dirname(file);
    const childDir =
      base === 'lib.rs' || base === 'mod.rs'
        ? fileDir
        : posix.join(fileDir, base.slice(0, -'.rs'.length));
    const text = normalizeLf(content);
    const decls = [];
    scanModDecls(text, 0, text.length, childDir, fileDir, inTest, decls);

    for (const d of decls) {
      const candidates = d.customPath
        ? [
            posix.normalize(posix.join(d.baseDir, d.customPath)),
            posix.normalize(posix.join(d.parentDir, d.customPath)),
          ]
        : [`${d.baseDir}/${d.name}.rs`, `${d.baseDir}/${d.name}/mod.rs`];
      for (const c of candidates) {
        if (typeof fileMap[c] !== 'string') continue;
        if (d.inTest) {
          testReachable.add(c);
        } else {
          prodReachable.add(c);
        }
        queue.push({ file: c, inTest: d.inTest });
      }
    }
  }

  const testOnly = new Set();
  for (const rel of testReachable) {
    if (!prodReachable.has(rel)) testOnly.add(rel);
  }
  return { prodReachable, testOnly };
}

/**
 * ファイルマップ `{ [relPath]: content }` を受け取り、全ルール R1〜R8 の実測値と違反を返す（純粋関数）。
 */
export function evaluateRatchet(fileMap, baselines, waiverDoc, todayIso, options = {}) {
  const requireFreeze = options.requireFreeze !== false;
  const violations = [];
  const measured = {
    lineCounts: {},
    legacyMilestoneTests: [],
    coreMacosCfg: {},
    editorRuntimeCoreCoupling: {},
    legacyDocLimits: {},
  };
  const editorFileClass = classifyEditorRuntimeFiles(fileMap);
  const workspaceDepAliases = parseWorkspaceDepAliases(fileMap['Cargo.toml'] ?? '');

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

  const hasR9Waiver = (path, lines, bytes) =>
    activeWaivers.some(
      (w) => w.rule === 'R9' && w.path === path && lines <= w.maxLines && bytes <= w.maxBytes,
    );

  const paths = Object.keys(fileMap).sort();
  const baseLines = baselines?.lineCounts ?? {};
  const baseLegacy = new Set(baselines?.legacyMilestoneTests ?? []);
  const baseCoreMac = baselines?.coreMacosCfg ?? {};
  const baseEditorCoupling = baselines?.editorRuntimeCoreCoupling ?? {};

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
          message: `src/ipc/・src/dev/ 以外から生成 IPC バインディング（src/ipc/generated/）を直接 import / mock しています: ${locs}`,
        });
      }
    }

    // R5: OS 非依存（target_os / target_vendor 述語全般を禁止）
    if (rel.endsWith('.rs')) {
      const isEngineFamily =
        rel.startsWith('crates/kura-engine/') ||
        rel.startsWith('crates/kura-test-support/') ||
        rel.startsWith('crates/kura-engine-tests/') ||
        rel.startsWith('crates/kura-edit-contract/') ||
        rel.startsWith('crates/kura-editor-runtime/') ||
        rel.startsWith('crates/kura-core-test-support/') ||
        rel.startsWith('crates/kura-ml-models/');
      const isCore =
        rel.startsWith('crates/kura-core/src/') || rel.startsWith('crates/kura-core/tests/');
      if (isEngineFamily || isCore) {
        const hits = findTargetOsCfgHits(content);
        if (hits.length > 0) {
          if (isEngineFamily) {
            if (!hasWaiver('R5', rel, hits.length)) {
              violations.push({
                rule: 'R5',
                path: rel,
                message: `OS 非依存クレートに target_os / target_vendor 述語が含まれています（行: ${hits.join(', ')}）`,
              });
            }
          } else {
            measured.coreMacosCfg[rel] = hits.length;
            const allowed = baseCoreMac[rel] ?? 0;
            if (hits.length > allowed && !hasWaiver('R5', rel, hits.length)) {
              violations.push({
                rule: 'R5',
                path: rel,
                message: `kura-core の target_os / target_vendor 述語が基準を超過（${hits.length} 件 > 基準 ${allowed} 件、行: ${hits.join(', ')}）`,
              });
            }
          }
        }
      }
    }

    // R6: テストハーネス／テスト支援クレートの本番混入禁止・逆方向依存禁止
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

    if (rel.endsWith('/Cargo.toml')) {
      const nonProdCrates = new Set([
        'crates/kura-test-support/Cargo.toml',
        'crates/kura-engine-tests/Cargo.toml',
        'crates/kura-core-test-support/Cargo.toml',
        'crates/kura-devtools/Cargo.toml',
        'fuzz/Cargo.toml',
      ]);
      if (!nonProdCrates.has(rel)) {
        const { prod, dev } = parseCargoTomlDeps(content, workspaceDepAliases);
        for (const forbidden of ['kura-test-support', 'kura-core-test-support']) {
          if (prod.has(forbidden) && !hasWaiver('R6', rel)) {
            violations.push({
              rule: 'R6',
              path: rel,
              message: `本番クレートの [dependencies] / [build-dependencies] にテスト支援クレート ${forbidden} を追加することは禁止です`,
            });
          }
        }
        if (rel === 'crates/kura-core/Cargo.toml') {
          for (const forbidden of ['kura-core-test-support', 'kura-editor-runtime']) {
            if ((prod.has(forbidden) || dev.has(forbidden)) && !hasWaiver('R6', rel)) {
              violations.push({
                rule: 'R6',
                path: rel,
                message: `kura-core から ${forbidden} への依存（dev 依存含む）は禁止です（循環・二重コンパイル防止）`,
              });
            }
          }
        }
        if (rel === 'crates/kura-edit-contract/Cargo.toml') {
          for (const forbidden of [
            'kura-core',
            'kura-editor-runtime',
            'kura-core-test-support',
            'rusqlite',
          ]) {
            if ((prod.has(forbidden) || dev.has(forbidden)) && !hasWaiver('R6', rel)) {
              violations.push({
                rule: 'R6',
                path: rel,
                message: `kura-edit-contract はゼロ DB・ゼロ kura-core 契約です（${forbidden} 依存禁止）`,
              });
            }
          }
        }
        if (rel === 'crates/kura-editor-runtime/Cargo.toml') {
          if (prod.has('rusqlite') && !hasWaiver('R6', rel)) {
            violations.push({
              rule: 'R6',
              path: rel,
              message:
                'kura-editor-runtime 本番 [dependencies] への rusqlite 直接依存は禁止です（EditorStorage 境界を使用してください）',
            });
          }
        }
        if (rel === 'crates/kura-ml-models/Cargo.toml') {
          for (const forbidden of [
            'kura-core',
            'kura-editor-runtime',
            'kura-core-test-support',
            'rusqlite',
          ]) {
            if ((prod.has(forbidden) || dev.has(forbidden)) && !hasWaiver('R6', rel)) {
              violations.push({
                rule: 'R6',
                path: rel,
                message: `kura-ml-models は独立リーフクレートです（${forbidden} 依存禁止）`,
              });
            }
          }
        }
        if (rel === 'crates/kura-fs-os/Cargo.toml') {
          if (prod.size > 0 && !hasWaiver('R6', rel)) {
            violations.push({
              rule: 'R6',
              path: rel,
              message: `kura-fs-os は std 専用・外部依存ゼロ契約です（[dependencies] 追加禁止: ${[...prod].join(', ')}）`,
            });
          }
        }
      }
    }

    // R8: kura-editor-runtime 本番コード内の DB / Library 結合参照数ラチェット（フェイルクローズ）
    if (
      rel.startsWith('crates/kura-editor-runtime/src/') &&
      rel.endsWith('.rs') &&
      (editorFileClass ? !editorFileClass.testOnly.has(rel) : cat === 'rustProd')
    ) {
      const hits = countEditorCoreCoupling(content);
      if (hits > 0) {
        measured.editorRuntimeCoreCoupling[rel] = hits;
        const allowed = baseEditorCoupling[rel] ?? 0;
        if (hits > allowed && !hasWaiver('R8', rel, hits)) {
          violations.push({
            rule: 'R8',
            path: rel,
            message: `kura-editor-runtime 本番コード内の DB / Library 結合参照数が基準を超過（${hits} 件 > 基準 ${allowed} 件）`,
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

  // R6 補足: OS 非依存ライブラリ 3 クレート（kura-core / kura-ml-models / kura-editor-runtime）の `#![forbid(unsafe_code)]` を必須化
  for (const libPath of [
    'crates/kura-core/src/lib.rs',
    'crates/kura-ml-models/src/lib.rs',
    'crates/kura-editor-runtime/src/lib.rs',
  ]) {
    const src = fileMap[libPath];
    if (
      typeof src === 'string' &&
      !/#!\[forbid\(\s*unsafe_code\s*\)\]/.test(stripRustComments(src)) &&
      !hasWaiver('R6', libPath)
    ) {
      violations.push({
        rule: 'R6',
        path: libPath,
        message: `${libPath} に \`#![forbid(unsafe_code)]\` を宣言してください（ADR-305）`,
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

  // R9: レガシー巨大文書 5 本の追記禁止ラチェット（行数＋UTF-8 バイト数ともに純増禁止）
  const baseLegacyDocs = baselines?.legacyDocLimits ?? null;
  const anyLegacyDocInMap = LEGACY_FROZEN_DOCS.some((p) => typeof fileMap[p] === 'string');
  if (anyLegacyDocInMap || baseLegacyDocs !== null) {
    if (requireFreeze && (!baseLegacyDocs || typeof baseLegacyDocs !== 'object')) {
      violations.push({
        rule: 'R9',
        path: 'scripts/ratchet-baselines.json',
        message: 'legacyDocLimits が未設定です（R9 レガシー文書追記禁止を無効化できません）',
      });
    }
    for (const rel of LEGACY_FROZEN_DOCS) {
      const content = fileMap[rel];
      const limit = baseLegacyDocs?.[rel];
      const limitValid =
        limit && typeof limit.lines === 'number' && typeof limit.bytes === 'number';
      if (requireFreeze && baseLegacyDocs && !limitValid) {
        violations.push({
          rule: 'R9',
          path: rel,
          message: 'R9 のベースライン（lines / bytes）が未設定です',
        });
      }
      if (typeof content !== 'string') {
        if (requireFreeze && limitValid) {
          violations.push({
            rule: 'R9',
            path: rel,
            message: 'R9 監視対象のレガシー文書が見つかりません',
          });
        }
        continue;
      }
      const lines = countLines(content);
      const bytes = countUtf8Bytes(content);
      measured.legacyDocLimits[rel] = { lines, bytes };
      if (!limitValid) {
        continue;
      }
      if ((lines > limit.lines || bytes > limit.bytes) && !hasR9Waiver(rel, lines, bytes)) {
        violations.push({
          rule: 'R9',
          path: rel,
          message: `レガシー巨大文書への追記は禁止です（現在 ${lines} 行 / ${bytes} B > 基準 ${limit.lines} 行 / ${limit.bytes} B）。新規仕様・計画は docs/current/ に書いてください`,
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

  const nextEditorCoupling = {};
  for (const [rel, prev] of Object.entries(baselines.editorRuntimeCoreCoupling ?? {})) {
    const cur = measured.editorRuntimeCoreCoupling?.[rel];
    if (typeof cur === 'number' && cur > 0) {
      nextEditorCoupling[rel] = Math.min(prev, cur);
    }
  }

  const nextLegacyDocLimits = {};
  for (const rel of LEGACY_FROZEN_DOCS) {
    const prev = baselines.legacyDocLimits?.[rel];
    const cur = measured.legacyDocLimits?.[rel];
    if (prev && cur) {
      nextLegacyDocLimits[rel] = {
        lines: Math.min(prev.lines, cur.lines),
        bytes: Math.min(prev.bytes, cur.bytes),
      };
    } else if (prev) {
      nextLegacyDocLimits[rel] = { lines: prev.lines, bytes: prev.bytes };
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
    editorRuntimeCoreCoupling: Object.fromEntries(
      Object.entries(nextEditorCoupling).sort(([a], [b]) => a.localeCompare(b)),
    ),
    ...(Object.keys(nextLegacyDocLimits).length > 0
      ? { legacyDocLimits: nextLegacyDocLimits }
      : {}),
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
      rel.endsWith('/Cargo.toml') ||
      rel === 'Cargo.toml' ||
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
    const existingDoc = existsSync(BASELINES_PATH)
      ? JSON.parse(readFileSync(BASELINES_PATH, 'utf8'))
      : null;
    const existingFreeze = existingDoc?.decisionsFreeze ?? null;
    const existingLegacyDocs = existingDoc?.legacyDocLimits ?? null;
    const empty = {
      version: 1,
      caps: CAPS,
      lineCounts: {},
      legacyMilestoneTests: [],
      coreMacosCfg: {},
      editorRuntimeCoreCoupling: {},
      decisionsFreeze: existingFreeze,
    };
    const { measured } = evaluateRatchet(fileMap, empty, { waivers: [] }, todayIso, {
      requireFreeze: false,
    });
    const mergedLegacyDocs = {};
    for (const rel of LEGACY_FROZEN_DOCS) {
      const prev = existingLegacyDocs?.[rel];
      const cur = measured.legacyDocLimits[rel];
      if (prev && cur) {
        mergedLegacyDocs[rel] = {
          lines: Math.min(prev.lines, cur.lines),
          bytes: Math.min(prev.bytes, cur.bytes),
        };
      } else if (cur) {
        mergedLegacyDocs[rel] = cur;
      } else if (prev) {
        mergedLegacyDocs[rel] = prev;
      }
    }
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
      editorRuntimeCoreCoupling: Object.fromEntries(
        Object.entries(measured.editorRuntimeCoreCoupling).sort(([a], [b]) => a.localeCompare(b)),
      ),
      legacyDocLimits: Object.fromEntries(
        Object.entries(mergedLegacyDocs).sort(([a], [b]) => a.localeCompare(b)),
      ),
      decisionsFreeze: existingFreeze,
    };
    writeFileSync(BASELINES_PATH, `${JSON.stringify(out, null, 2)}\n`, 'utf8');
    console.log(
      `ratchet-baselines.json を生成しました（R1超過=${Object.keys(out.lineCounts).length}, R2履歴テスト=${out.legacyMilestoneTests.length}, R5 kura-core=${Object.keys(out.coreMacosCfg).length}, R8 editor結合=${Object.keys(out.editorRuntimeCoreCoupling).length}, R9凍結文書=${Object.keys(out.legacyDocLimits).length}, R7=${out.decisionsFreeze ? '保持' : '未設定'}）`,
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
      Object.keys(baselines.coreMacosCfg ?? {}).length +
      Object.keys(baselines.editorRuntimeCoreCoupling ?? {}).length;
    const afterCount =
      Object.keys(shrunk.lineCounts).length +
      shrunk.legacyMilestoneTests.length +
      Object.keys(shrunk.coreMacosCfg).length +
      Object.keys(shrunk.editorRuntimeCoreCoupling).length;
    writeFileSync(BASELINES_PATH, `${JSON.stringify(shrunk, null, 2)}\n`, 'utf8');
    console.log(
      `ratchet-baselines.json を縮小更新しました（エントリ数: ${beforeCount} -> ${afterCount}）`,
    );
    return;
  }

  console.log(
    `構造ラチェット: OK（R1監視=${Object.keys(baselines.lineCounts ?? {}).length}件, R2凍結=${(baselines.legacyMilestoneTests ?? []).length}件, R5 kura-core=${Object.keys(baselines.coreMacosCfg ?? {}).length}件, R8 editor結合=${Object.keys(baselines.editorRuntimeCoreCoupling ?? {}).length}件, R9凍結文書=${Object.keys(baselines.legacyDocLimits ?? {}).length}件, R7=有効, Waiver=${activeWaivers.length}件）`,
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
