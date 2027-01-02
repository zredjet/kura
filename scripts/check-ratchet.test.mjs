import { describe, expect, it } from 'vitest';

import {
  CAPS,
  classifyLineCategory,
  computeRatchetDown,
  countRustProdLines,
  evaluateRatchet,
  findDirectBindingsImports,
  findMacosCfgHits,
  isLegacyMilestoneTest,
  isTestHelpersProperlyGated,
  sha256Lf,
  validateWaivers,
} from './check-ratchet.mjs';

describe('countRustProdLines (R1 Rust 本番行数)', () => {
  it('#[cfg(test)] インラインモジュールを本番行数から除外する', () => {
    const src = [
      'pub fn add(a: i32, b: i32) -> i32 {',
      '    a + b',
      '}',
      '',
      '#[cfg(test)]',
      'mod tests {',
      '    use super::*;',
      '    #[test]',
      '    fn it_works() {',
      '        let s = "brace } inside string";',
      '        let r = r#"brace } inside raw"#;',
      '        assert_eq!(add(1, 2), 3);',
      '    }',
      '}',
      '',
    ].join('\n');
    expect(countRustProdLines(src)).toBe(4);
  });

  it('構造体フィールド・列挙子・関数引数・構造体リテラル・match 腕の #[cfg(test)] の直後の本番コードを誤除外しない', () => {
    const src = [
      'pub struct S {',
      '    pub a: usize,',
      '    #[cfg(test)]',
      '    hook: Option<usize>,',
      '}',
      'impl S {',
      '    pub fn prod_method(&self) -> usize {',
      '        let x = self.a + 1;',
      '        x',
      '    }',
      '}',
      'pub enum E {',
      '    Live,',
      '    #[cfg(test)]',
      '    Fake(u32),',
      '}',
      'pub fn with_param(',
      '    x: i32,',
      '    #[cfg(test)]',
      '    extra: i32,',
      ') -> i32 {',
      '    let s = S {',
      '        a: x as usize,',
      '        #[cfg(test)]',
      '        hook: None,',
      '    };',
      '    match E::Live {',
      '        E::Live => s.prod_method() as i32,',
      '        #[cfg(test)]',
      '        E::Fake(n) => n as i32,',
      '    }',
      '}',
      '',
    ].join('\n');
    // 全 32 行中、#[cfg(test)] 対象は 5 箇所 × 2 行 = 10 行なので本番 22 行
    expect(countRustProdLines(src)).toBe(22);
  });

  it('#[cfg(all(test, target_os = "macos"))] と非 BMP 文字リテラルを正しく処理する', () => {
    const src = [
      "pub const CHARS: [char; 2] = ['😀', '\"'];",
      '#[cfg(all(test, target_os = "macos"))]',
      'mod mac_tests {',
      '    fn t() {}',
      '}',
      'pub fn live() -> usize { CHARS.len() }',
      '',
    ].join('\n');
    expect(countRustProdLines(src)).toBe(2);
  });

  it('文字列やコメント内の #[cfg(test)] を誤認しない', () => {
    const src = [
      '// #[cfg(test)]',
      '/* outer /* #[cfg(test)] */ still comment */',
      'pub const DOC: &str = "#[cfg(test)] mod fake { fn a() {} }";',
      'pub const RAW: &str = r#"#[cfg(test)] mod fake2 {}"#;',
      'pub fn live() -> i32 { 1 }',
    ].join('\n');
    expect(countRustProdLines(src)).toBe(5);
  });

  it('#[cfg(test)] mod child_tests; の外部宣言も除外する', () => {
    const src = [
      'pub fn a() {}',
      '#[cfg(test)]',
      '#[allow(dead_code)]',
      'mod a_tests;',
      'pub fn b() {}',
    ].join('\n');
    expect(countRustProdLines(src)).toBe(2);
  });

  it('CRLF でも LF と同じ行数を返す', () => {
    const lf = 'pub fn a() {}\n#[cfg(test)]\nmod t {\n    fn x() {}\n}\n';
    const crlf = lf.replace(/\n/g, '\r\n');
    expect(countRustProdLines(crlf)).toBe(countRustProdLines(lf));
  });
});

describe('findMacosCfgHits (R5 OS 非依存)', () => {
  it('URL 文字列や /* 文字列の後でも target_os = "macos" を全形式検出し、コメント・通常文字列を無視する', () => {
    const src = [
      '// #[cfg(target_os = "macos")]',
      '/* nested /* #[cfg(target_os = "macos")] */ comment */',
      'const URL: &str = "https://example.com/path";',
      'const MIME: &str = "image/*";',
      'const SVG_NS: &str = r#"http://www.w3.org/2000/svg"#;',
      'const MSG: &str = "do not write #[cfg(target_os = \\"macos\\")]";',
      '#[cfg(target_os = "macos")]',
      'fn a() {}',
      '#[cfg(all(',
      '    unix,',
      '    target_os = r"macos"',
      '))]',
      'fn b() {}',
      'fn c() -> bool { cfg!(target_os = "macos") || cfg![target_os = "macos"] || cfg!{target_os = "macos"} }',
      '#[cfg_attr(target_os = "macos", allow(dead_code))]',
      'fn d() {}',
    ].join('\n');
    expect(findMacosCfgHits(src)).toEqual([7, 11, 14, 14, 14, 15]);
  });
});

describe('findDirectBindingsImports (R4 IPC 境界・TS AST)', () => {
  it('.js / .ts / 拡張子なし / テンプレートリテラル / re-export / vi.mock を検出し、コメントや通常文字列を無視する', () => {
    const src = [
      "// import { commands } from '../../ipc/bindings';",
      'const doc = `import x from "../ipc/bindings"`;',
      "import type { Foo } from '../../ipc/bindings';",
      "import { commands } from '../../ipc/bindings.js';",
      "export { Bar } from './bindings.ts';",
      'const m = import(`../ipc/bindings`);',
      "vi.mock('../../ipc/bindings', () => ({}));",
    ].join('\n');
    expect(findDirectBindingsImports(src, 'src/features/demo.ts')).toEqual([
      { line: 3, specifier: '../../ipc/bindings' },
      { line: 4, specifier: '../../ipc/bindings.js' },
      { line: 5, specifier: './bindings.ts' },
      { line: 6, specifier: '../ipc/bindings' },
      { line: 7, specifier: '../../ipc/bindings' },
    ]);
  });
});

describe('isTestHelpersProperlyGated (R6)', () => {
  it('コメントアウトされた #[cfg(test)] を拒否し、doc コメント付きの正当なゲートを許可する', () => {
    expect(isTestHelpersProperlyGated('// #[cfg(test)]\npub(crate) mod test_helpers;\n')).toBe(
      false,
    );
    expect(
      isTestHelpersProperlyGated('#[cfg(test)]\n/// テスト専用\npub(crate) mod test_helpers;\n'),
    ).toBe(true);
  });
});

describe('classifyLineCategory & isLegacyMilestoneTest', () => {
  it('自動生成物・凍結資産・テーブルクレートを R1 から除外する', () => {
    expect(classifyLineCategory('src/ipc/bindings.ts')).toBeNull();
    expect(classifyLineCategory('docs/decisions/INDEX.md')).toBeNull();
    expect(classifyLineCategory('docs/current/SPEC_INDEX.md')).toBeNull();
    expect(classifyLineCategory('docs/decisions.md')).toBeNull();
    expect(classifyLineCategory('docs/archive/old.md')).toBeNull();
    expect(classifyLineCategory('crates/vorbis-tables/src/lib.rs')).toBeNull();
    expect(classifyLineCategory('crates/aac-tables/src/lib.rs')).toBeNull();
    expect(classifyLineCategory('crates/kura-core/migrations/001.sql')).toBeNull();
  });

  it('各カテゴリを正しく判定する', () => {
    expect(classifyLineCategory('crates/kura-engine/src/op.rs')).toBe('rustProd');
    expect(classifyLineCategory('crates/kura-core/src/edit/save_tests.rs')).toBe('rustTest');
    expect(classifyLineCategory('crates/kura-engine-tests/tests/rules.rs')).toBe('rustTest');
    expect(classifyLineCategory('src/features/search/clauses.ts')).toBe('tsProd');
    expect(classifyLineCategory('src/features/search/clauses.test.ts')).toBe('tsTest');
    expect(classifyLineCategory('src/lib/keys.dom.test.ts')).toBe('tsTest');
    expect(classifyLineCategory('docs/current/ipc-boundaries.md')).toBe('docsNew');
    expect(classifyLineCategory('docs/decisions/0297-example.md')).toBe('docsNew');
  });

  it('履歴名テスト（m<N>_ / Stage<N>）を識別する', () => {
    expect(isLegacyMilestoneTest('crates/kura-engine-tests/tests/m24_stage2.rs')).toBe(true);
    expect(isLegacyMilestoneTest('src/features/editor/image/ImageMlSubjectStage4.test.tsx')).toBe(
      true,
    );
    expect(isLegacyMilestoneTest('crates/kura-engine-tests/tests/rules.rs')).toBe(false);
    expect(isLegacyMilestoneTest('src/features/search/clauses.test.ts')).toBe(false);
  });
});

describe('validateWaivers (30 日 TTL・厳密カレンダー検証)', () => {
  it('期限切れ・30 日超・架空日付（2027-02-30）・未知ルールを拒否し有効な waiver のみ通す', () => {
    const doc = {
      waivers: [
        { rule: 'R1', path: 'a.ts', reason: 'expired', expiresAt: '2027-01-01' },
        { rule: 'R1', path: 'b.ts', reason: 'too long', expiresAt: '2027-02-15' },
        { rule: 'R1', path: 'cal.ts', reason: 'invalid date', expiresAt: '2027-02-30' },
        { rule: 'R99', path: 'bad.ts', reason: 'unknown rule', expiresAt: '2027-01-10' },
        { rule: 'R1', path: 'c.ts', reason: 'split in progress', expiresAt: '2027-01-20' },
      ],
    };
    const { active, errors } = validateWaivers(doc, '2027-01-02');
    expect(errors).toHaveLength(4);
    expect(active).toHaveLength(1);
    expect(active[0].path).toBe('c.ts');
    expect(active[0].daysRemaining).toBe(18);
  });
});

describe('evaluateRatchet & computeRatchetDown (R1〜R7 統合)', () => {
  const baseEmpty = {
    version: 1,
    caps: CAPS,
    lineCounts: {},
    legacyMilestoneTests: [],
    coreMacosCfg: {},
    decisionsFreeze: null,
  };

  it('R1〜R7 の違反（@jest-environment jsdom 含む）を漏れなく検出する', () => {
    const bigTs = Array.from({ length: 505 }, (_, i) => `export const x${i} = ${i};`).join('\n');
    const decisionsOrig = '| ID | 判断 |\n|---|---|\n| ADR-296 | old |\n';
    const decisionsBroken = `${decisionsOrig}| ADR-297 | illegal |\n`;

    const files = {
      'src/features/newBig.ts': bigTs,
      'src/features/bad/m99_new.test.ts': '// @jest-environment jsdom\n',
      'vite.config.ts': 'const JSDOM_TS_TESTS = [];\n',
      'src/features/bad/direct.ts': "import { commands } from '../../ipc/bindings.js';\n",
      'crates/kura-engine/src/bad_os.rs': '#[cfg(target_os = "macos")] fn x() {}\n',
      'crates/kura-engine/src/testing/leak.rs': 'pub fn helper() {}\n',
      'crates/kura-engine/src/lib.rs': '// #[cfg(test)]\npub mod test_helpers;\n',
      'docs/decisions.md': decisionsBroken,
    };

    const baselines = {
      ...baseEmpty,
      decisionsFreeze: { sha256: sha256Lf(decisionsOrig), maxLegacyAdr: 296 },
    };

    const { violations } = evaluateRatchet(files, baselines, { waivers: [] }, '2027-01-02');
    const rulesHit = new Set(violations.map((v) => v.rule));
    expect(rulesHit).toEqual(new Set(['R1', 'R2', 'R3', 'R4', 'R5', 'R6', 'R7']));
  });

  it('decisionsFreeze が null / 欠落している場合は R7 違反として失敗する', () => {
    const { violations } = evaluateRatchet(
      { 'docs/decisions.md': '| ADR-01 | x |\n' },
      baseEmpty,
      { waivers: [] },
      '2027-01-02',
    );
    expect(violations.some((v) => v.rule === 'R7')).toBe(true);
  });

  it('computeRatchetDown は改善された基準だけを下げ、増加や新規追加を行わない', () => {
    const baselines = {
      version: 1,
      caps: CAPS,
      lineCounts: { 'a.ts': 700, 'b.ts': 600, 'deleted.ts': 550 },
      legacyMilestoneTests: ['m1_old.rs', 'm2_kept.rs'],
      coreMacosCfg: { 'crates/kura-core/src/a.rs': 5 },
      decisionsFreeze: { sha256: 'a'.repeat(64), maxLegacyAdr: 296 },
    };
    const measured = {
      lineCounts: { 'a.ts': 620, 'b.ts': 650, 'new.ts': 900 },
      legacyMilestoneTests: ['m2_kept.rs', 'm3_new.rs'],
      coreMacosCfg: { 'crates/kura-core/src/a.rs': 3, 'crates/kura-core/src/b.rs': 2 },
    };
    const next = computeRatchetDown(baselines, measured);
    expect(next.lineCounts).toEqual({ 'a.ts': 620, 'b.ts': 600 });
    expect(next.legacyMilestoneTests).toEqual(['m2_kept.rs']);
    expect(next.coreMacosCfg).toEqual({ 'crates/kura-core/src/a.rs': 3 });
    expect(next.decisionsFreeze).toEqual({ sha256: 'a'.repeat(64), maxLegacyAdr: 296 });
  });
});
