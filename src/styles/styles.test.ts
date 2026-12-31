import ts from 'typescript';
import { describe, expect, it } from 'vitest';

import designTokens from '../../docs/design/tokens.css?raw';
import tokens from './tokens.css?raw';

/** src 配下の CSS（tokens.css 以外）。 */
const stylesheets = Object.entries(
  import.meta.glob<string>('/src/**/*.css', { query: '?raw', import: 'default', eager: true }),
).filter(([path]) => path !== '/src/styles/tokens.css');

/** src 配下の全 TypeScript / TSX ファイル（CSS Modules 参照の静的検証用）。 */
const tsSources = Object.entries(
  import.meta.glob<string>('/src/**/*.{ts,tsx}', {
    query: '?raw',
    import: 'default',
    eager: true,
  }),
);

const stylesheetsByPath = new Map<string, string>(stylesheets);

const COLOR_LITERALS = [
  /#[0-9a-f]{3,8}\b/i,
  /\b(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\(/i,
  // white-space などのプロパティ名は除く
  /\b(?:white|black)\b(?!-)/i,
];

const IGNORE_AT_RULES = /^@(?:(?:-webkit-)?keyframes|font-face|property|counter-style)\b/i;

function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, '');
}

/** POSIX スタイルの相対パスを `/src/...` 形式へ正規化する。 */
function resolveRelativePath(fromFile: string, specifier: string): string {
  const parts = fromFile.split('/').slice(0, -1);
  for (const seg of specifier.split('/')) {
    if (seg === '' || seg === '.') continue;
    if (seg === '..') parts.pop();
    else parts.push(seg);
  }
  return parts.join('/');
}

/** セレクタ文字列から `:global(...)` や `[...]` 属性セレクタを取り除いてローカルクラス名を抽出する。 */
function collectClassesFromSelector(selector: string, out: Set<string>): void {
  // 属性セレクタ [...] と :global(...) の内容はローカルクラス名ではないため取り除く
  let cleaned = '';
  let i = 0;
  while (i < selector.length) {
    const ch = selector[i];
    if (ch === '[') {
      let depth = 1;
      i += 1;
      while (i < selector.length && depth > 0) {
        if (selector[i] === '"' || selector[i] === "'") {
          const q = selector[i];
          i += 1;
          while (i < selector.length && selector[i] !== q) {
            if (selector[i] === '\\') i += 1;
            i += 1;
          }
        } else if (selector[i] === '[') {
          depth += 1;
        } else if (selector[i] === ']') {
          depth -= 1;
        }
        i += 1;
      }
      cleaned += ' ';
      continue;
    }
    if (selector.startsWith(':global(', i)) {
      i += ':global('.length;
      let depth = 1;
      while (i < selector.length && depth > 0) {
        if (selector[i] === '(') depth += 1;
        else if (selector[i] === ')') depth -= 1;
        i += 1;
      }
      cleaned += ' ';
      continue;
    }
    cleaned += ch;
    i += 1;
  }

  for (const match of cleaned.matchAll(/\.((?:-(?=[A-Za-z_])|[A-Za-z_])[A-Za-z0-9_-]*)/g)) {
    const name = match[1];
    if (name) out.add(name);
  }
}

/** `.module.css` 本文から定義されているローカルクラス名集合を抽出する。 */
function extractCssModuleClasses(css: string): Set<string> {
  const body = stripComments(css);
  const classes = new Set<string>();
  const stack: Array<'at' | 'rule' | 'ignore'> = [];
  let buf = '';
  let i = 0;

  while (i < body.length) {
    const ch = body[i];
    if (ch === '"' || ch === "'") {
      const q = ch;
      i += 1;
      while (i < body.length && body[i] !== q) {
        if (body[i] === '\\') i += 1;
        i += 1;
      }
      i += 1;
      continue;
    }
    if (ch === '{') {
      const header = buf.trim();
      buf = '';
      if (header.startsWith('@')) {
        stack.push(IGNORE_AT_RULES.test(header) ? 'ignore' : 'at');
      } else {
        if (!stack.includes('ignore')) {
          collectClassesFromSelector(header, classes);
        }
        stack.push('rule');
      }
    } else if (ch === '}') {
      buf = '';
      stack.pop();
    } else if (ch === ';') {
      buf = '';
    } else {
      buf += ch;
    }
    i += 1;
  }

  return classes;
}

interface CssModuleLookup {
  alias: string;
  targetCss: string;
  className: string;
  line: number;
}

/** バインディングパターンからローカルに束縛される識別子名を集める（シャドーイング検出用）。 */
function collectBindingNames(name: ts.BindingName, out: Set<string>): void {
  if (ts.isIdentifier(name)) {
    out.add(name.text);
    return;
  }
  for (const el of name.elements) {
    if (ts.isBindingElement(el)) collectBindingNames(el.name, out);
  }
}

/**
 * TypeScript AST から `import <alias> from '*.module.css'` と全 `<alias>.<ident>` /
 * `<alias>['<ident>']` / `const { ident } = <alias>` 参照を抽出する。
 */
function findCssModuleLookups(
  filePath: string,
  source: string,
): { importCount: number; lookups: CssModuleLookup[] } {
  const sf = ts.createSourceFile(
    filePath,
    source,
    ts.ScriptTarget.Latest,
    true,
    filePath.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS,
  );
  const imports = new Map<string, string>();

  for (const stmt of sf.statements) {
    if (!ts.isImportDeclaration(stmt) || !ts.isStringLiteral(stmt.moduleSpecifier)) continue;
    const spec = stmt.moduleSpecifier.text;
    if (!spec.endsWith('.module.css')) continue;
    const resolved = resolveRelativePath(filePath, spec);
    const clause = stmt.importClause;
    if (clause?.name) {
      imports.set(clause.name.text, resolved);
    }
    if (clause?.namedBindings) {
      if (ts.isNamespaceImport(clause.namedBindings)) {
        imports.set(clause.namedBindings.name.text, resolved);
      } else if (ts.isNamedImports(clause.namedBindings)) {
        for (const el of clause.namedBindings.elements) {
          const importedName = el.propertyName?.text ?? el.name.text;
          if (importedName === 'default') {
            imports.set(el.name.text, resolved);
          }
        }
      }
    }
  }

  if (imports.size === 0) return { importCount: 0, lookups: [] };

  const lookups: CssModuleLookup[] = [];
  const lineOf = (node: ts.Node) => sf.getLineAndCharacterOfPosition(node.getStart(sf)).line + 1;

  const visit = (node: ts.Node, shadowed: ReadonlySet<string>) => {
    if (ts.isPropertyAccessExpression(node) && ts.isIdentifier(node.expression)) {
      const alias = node.expression.text;
      const targetCss = !shadowed.has(alias) ? imports.get(alias) : undefined;
      if (targetCss) {
        lookups.push({ alias, targetCss, className: node.name.text, line: lineOf(node) });
      }
    } else if (
      ts.isElementAccessExpression(node) &&
      ts.isIdentifier(node.expression) &&
      ts.isStringLiteralLike(node.argumentExpression)
    ) {
      const alias = node.expression.text;
      const targetCss = !shadowed.has(alias) ? imports.get(alias) : undefined;
      if (targetCss) {
        lookups.push({
          alias,
          targetCss,
          className: node.argumentExpression.text,
          line: lineOf(node),
        });
      }
    } else if (
      ts.isVariableDeclaration(node) &&
      ts.isObjectBindingPattern(node.name) &&
      node.initializer &&
      ts.isIdentifier(node.initializer)
    ) {
      const alias = node.initializer.text;
      const targetCss = !shadowed.has(alias) ? imports.get(alias) : undefined;
      if (targetCss) {
        for (const el of node.name.elements) {
          if (el.dotDotDotToken) continue;
          const prop = el.propertyName ?? el.name;
          if (ts.isIdentifier(prop) || ts.isStringLiteralLike(prop)) {
            lookups.push({ alias, targetCss, className: prop.text, line: lineOf(el) });
          }
        }
      }
    }

    let nextShadowed = shadowed;
    const addShadowed = (names: Set<string>) => {
      if ([...names].some((n) => imports.has(n))) {
        nextShadowed = new Set([...nextShadowed, ...names]);
      }
    };
    if (ts.isFunctionLike(node) && node.parameters.length > 0) {
      const added = new Set<string>();
      for (const param of node.parameters) collectBindingNames(param.name, added);
      addShadowed(added);
    } else if (ts.isBlock(node)) {
      const added = new Set<string>();
      for (const stmt of node.statements) {
        if (ts.isVariableStatement(stmt)) {
          for (const decl of stmt.declarationList.declarations) {
            collectBindingNames(decl.name, added);
          }
        }
      }
      addShadowed(added);
    } else if (
      (ts.isForStatement(node) || ts.isForInStatement(node) || ts.isForOfStatement(node)) &&
      node.initializer &&
      ts.isVariableDeclarationList(node.initializer)
    ) {
      const added = new Set<string>();
      for (const decl of node.initializer.declarations) {
        collectBindingNames(decl.name, added);
      }
      addShadowed(added);
    } else if (ts.isCatchClause(node) && node.variableDeclaration) {
      const added = new Set<string>();
      collectBindingNames(node.variableDeclaration.name, added);
      addShadowed(added);
    }

    ts.forEachChild(node, (child) => visit(child, nextShadowed));
  };

  visit(sf, new Set());
  return { importCount: imports.size, lookups };
}

describe('デザイントークン', () => {
  it('src/styles/tokens.css は docs/design/tokens.css と同じ内容', () => {
    expect(tokens).toBe(designTokens);
  });

  it('CSS を読み込めている', () => {
    expect(stylesheets.length).toBeGreaterThan(0);
  });

  it.each(stylesheets)('%s に色の直書きがない', (_path, css) => {
    const body = stripComments(css);
    for (const pattern of COLOR_LITERALS) {
      expect(body).not.toMatch(pattern);
    }
  });
});

describe('CSS Modules 参照整合性', () => {
  it('src 配下の全 CSS Modules クラス参照が対象 .module.css に定義されている', () => {
    expect(tsSources.length).toBeGreaterThan(0);
    const classCache = new Map<string, Set<string>>();
    const classesOf = (cssPath: string): Set<string> | null => {
      const cached = classCache.get(cssPath);
      if (cached) return cached;
      const raw = stylesheetsByPath.get(cssPath);
      if (raw === undefined) return null;
      const parsed = extractCssModuleClasses(raw);
      classCache.set(cssPath, parsed);
      return parsed;
    };

    let checkedImports = 0;
    let checkedLookups = 0;
    const errors: string[] = [];

    for (const [filePath, source] of tsSources) {
      if (!source.includes('.module.css')) continue;
      const { importCount, lookups } = findCssModuleLookups(filePath, source);
      checkedImports += importCount;
      checkedLookups += lookups.length;
      for (const ref of lookups) {
        const defined = classesOf(ref.targetCss);
        if (!defined) {
          errors.push(
            `${filePath}:${ref.line} ${ref.alias}.${ref.className} -> 未存在の CSS (${ref.targetCss})`,
          );
          continue;
        }
        if (!defined.has(ref.className)) {
          errors.push(
            `${filePath}:${ref.line} ${ref.alias}.${ref.className} は ${ref.targetCss} に未定義`,
          );
        }
      }
    }

    expect(checkedImports).toBeGreaterThan(0);
    expect(checkedLookups).toBeGreaterThan(0);
    expect(errors).toEqual([]);
  });

  it('CSS クラス抽出は属性セレクタ・:global・@keyframes・コメント内の疑似クラス名を誤認しない', () => {
    const classes = extractCssModuleClasses(`
      /* .commentedOut { color: red; } */
      .validBtn[data-name="a.fakeAttr"]:has(> .nestedValid) { opacity: 0.5; }
      :global(.globalOnly) .localChild { display: flex; }
      @keyframes spin { from { opacity: 0.1; } to { opacity: 1; } }
      @media (max-width: 1120px) { .mediaClass { gap: 4px; } }
    `);
    expect(classes.has('validBtn')).toBe(true);
    expect(classes.has('nestedValid')).toBe(true);
    expect(classes.has('localChild')).toBe(true);
    expect(classes.has('mediaClass')).toBe(true);
    expect(classes.has('commentedOut')).toBe(false);
    expect(classes.has('fakeAttr')).toBe(false);
    expect(classes.has('globalOnly')).toBe(false);
  });

  it('AST 参照抽出は各種 import・ドット・ブラケット・分割代入を取得し、文字列や for/catch 等のシャドー変数を誤認しない', () => {
    const { importCount, lookups } = findCssModuleLookups(
      '/src/features/editor/Sample.tsx',
      `
        import styles from './Editor.module.css';
        import { default as defStyles } from './OpsPanel.module.css';
        import * as nsStyles from '../../components/glass/glass.module.css';
        const { pill } = styles;
        const text = 'glass.module.css styles.inString';
        // styles.inComment
        export function Sample(items: Array<{ local: string }>) {
          const helper = (styles: { local: string }) => styles.local;
          for (const defStyles of items) { void defStyles.local; }
          try {
            throw new Error();
          } catch (nsStyles) {
            void (nsStyles as { message?: string }).message;
          }
          return <div className={\`\${styles.capsule} \${defStyles.row} \${nsStyles['panel']} \${pill}\`}>{text}{helper({ local: '' })}</div>;
        }
      `,
    );
    expect(importCount).toBe(3);
    expect(lookups.map((r) => `${r.alias}.${r.className}@${r.targetCss}`)).toEqual([
      'styles.pill@/src/features/editor/Editor.module.css',
      'styles.capsule@/src/features/editor/Editor.module.css',
      'defStyles.row@/src/features/editor/OpsPanel.module.css',
      'nsStyles.panel@/src/components/glass/glass.module.css',
    ]);
  });
});
