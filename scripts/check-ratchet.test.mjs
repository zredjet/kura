import { describe, expect, it } from 'vitest';

import {
  CAPS,
  classifyLineCategory,
  computeRatchetDown,
  countEditorCoreCoupling,
  countRustProdLines,
  evaluateRatchet,
  findDirectBindingsImports,
  findMacosCfgHits,
  isLegacyMilestoneTest,
  isTestHelpersProperlyGated,
  parseCargoTomlDeps,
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
      "import { commands as editCmds } from '../../ipc/generated/edit';",
      "vi.mock('../ipc/generated/common', () => ({}));",
    ].join('\n');
    expect(findDirectBindingsImports(src, 'src/features/demo.ts')).toEqual([
      { line: 3, specifier: '../../ipc/bindings' },
      { line: 4, specifier: '../../ipc/bindings.js' },
      { line: 5, specifier: './bindings.ts' },
      { line: 6, specifier: '../ipc/bindings' },
      { line: 7, specifier: '../../ipc/bindings' },
      { line: 8, specifier: '../../ipc/generated/edit' },
      { line: 9, specifier: '../ipc/generated/common' },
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
    expect(classifyLineCategory('src/ipc/generated/edit.ts')).toBeNull();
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

    // R4 相対パス正規化・import.meta.glob 検証（./generated 迂回を検出し generated/../edit は誤検出しない）
    const r4Res = evaluateRatchet(
      {
        'src/features/editor/ok.ts': "import { openEdit } from '../../ipc/generated/../edit';\n",
        'src/features/editor/dotBypass.ts':
          "import { commands } from '../../ipc/./generated/edit';\n",
        'src/features/editor/globBypass.ts':
          "const mods = import.meta.glob(['/src/ipc/generated/*.ts']);\n",
      },
      baseEmpty,
      { waivers: [] },
      '2027-01-02',
      { requireFreeze: false },
    );
    const r4Paths = r4Res.violations.filter((v) => v.rule === 'R4').map((v) => v.path);
    expect(r4Paths).toEqual([
      'src/features/editor/dotBypass.ts',
      'src/features/editor/globBypass.ts',
    ]);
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
      editorRuntimeCoreCoupling: { 'crates/kura-editor-runtime/src/open.rs': 4 },
      decisionsFreeze: { sha256: 'a'.repeat(64), maxLegacyAdr: 296 },
    };
    const measured = {
      lineCounts: { 'a.ts': 620, 'b.ts': 650, 'new.ts': 900 },
      legacyMilestoneTests: ['m2_kept.rs', 'm3_new.rs'],
      coreMacosCfg: { 'crates/kura-core/src/a.rs': 3, 'crates/kura-core/src/b.rs': 2 },
      editorRuntimeCoreCoupling: {
        'crates/kura-editor-runtime/src/open.rs': 2,
        'crates/kura-editor-runtime/src/new.rs': 1,
      },
    };
    const next = computeRatchetDown(baselines, measured);
    expect(next.lineCounts).toEqual({ 'a.ts': 620, 'b.ts': 600 });
    expect(next.legacyMilestoneTests).toEqual(['m2_kept.rs']);
    expect(next.coreMacosCfg).toEqual({ 'crates/kura-core/src/a.rs': 3 });
    expect(next.editorRuntimeCoreCoupling).toEqual({ 'crates/kura-editor-runtime/src/open.rs': 2 });
    expect(next.decisionsFreeze).toEqual({ sha256: 'a'.repeat(64), maxLegacyAdr: 296 });
  });

  it('R5/R6/R8: 新規クレート境界・Cargo.toml 依存禁止・editor-runtime DB/Library 結合凍結を検出する', () => {
    expect(classifyLineCategory('crates/kura-core-test-support/src/env.rs')).toBe('rustTest');
    expect(
      countEditorCoreCoupling(`
        use rusqlite::Connection;
        // Library in comment is ignored
        pub fn f(lib: &Library) { let _ = kura_core::db::open(); let _ = lib.db(); let _ = "rusqlite"; }
        #[cfg(test)]
        mod tests { fn t(c: &rusqlite::Connection, l: &Library) {} }
      `),
    ).toBe(5);

    // R8 回帰: グループ import・as 別名・同一行 #[cfg(test)]・末尾カンマ #[cfg(test,)] を正確に扱う
    expect(
      countEditorCoreCoupling(`
        use kura_core::{db as d, library::Library as L};
        use kura_core as k;
        use k::db;
        pub fn g(a: &L, b: &L) { let _ = d::open(); }
        #[cfg(test)] fn t() {} pub fn same_line(x: &Connection) {}
        #[cfg(test,)] mod trailing_comma { use rusqlite::Connection; }
      `),
    ).toBe(7);

    // R6 回帰: package リネーム・サブテーブル・ドットキー・引用符キー・build-dependencies・metadata 非誤検出
    const parsed = parseCargoTomlDeps(`
      [dependencies]
      kura-core = { workspace = true }
      helpers = { package = "kura-core-test-support", path = "../kura-core-test-support" }
      "quoted_alias".package = "kura-test-support"
      escaped = "foo\\\\" # kura-core-test-support in comment after escaped backslash
      # kura-test-support = { workspace = true }
      [build-dependencies.renamed_build]
      package = "kura-core-test-support"
      [target.'cfg(unix)'.dependencies]
      "unix_dep" = { package = "rusqlite", version = "0.40" }
      [package.metadata.check.dependencies]
      kura-core-test-support = "0.1"
      [dev-dependencies]
      kura-core-test-support.workspace = true
    `);
    expect(parsed.prod.has('kura-core')).toBe(true);
    expect(parsed.prod.has('kura-core-test-support')).toBe(true);
    expect(parsed.prod.has('kura-test-support')).toBe(true);
    expect(parsed.prod.has('rusqlite')).toBe(true);
    expect(parsed.dev.has('kura-core-test-support')).toBe(true);
    // metadata テーブルは誤検出しない
    const metaOnly = parseCargoTomlDeps(`
      [package.metadata.check.dependencies]
      kura-core-test-support = "0.1"
    `);
    expect(metaOnly.prod.size).toBe(0);

    const decisions = '| ADR-296 | old |\n';
    const files = {
      'docs/decisions.md': decisions,
      'crates/kura-editor-runtime/src/bad_os.rs': '#[cfg(target_os = "macos")] fn f() {}\n',
      'crates/kura-core/Cargo.toml':
        '[dev-dependencies]\nkura-core-test-support.workspace = true\n',
      'crates/kura-edit-contract/Cargo.toml': '[dependencies]\nrusqlite.workspace = true\n',
      'crates/kura-editor-runtime/Cargo.toml':
        '[dependencies]\nhelpers = { package = "kura-core-test-support" }\n',
      'crates/kura-editor-runtime/src/lib.rs': 'mod new_tests;\n#[cfg(test)]\nmod real_tests;\n',
      'crates/kura-editor-runtime/src/new_tests.rs': 'pub use rusqlite::Connection;\n',
      'crates/kura-editor-runtime/src/real_tests.rs': 'use rusqlite::Connection;\n',
    };
    const baselines = {
      ...baseEmpty,
      editorRuntimeCoreCoupling: {},
      decisionsFreeze: { sha256: sha256Lf(decisions), maxLegacyAdr: 296 },
    };
    const { violations } = evaluateRatchet(files, baselines, { waivers: [] }, '2027-01-02');
    const rules = new Set(violations.map((v) => v.rule));
    expect(rules).toEqual(new Set(['R5', 'R6', 'R8']));
    // 非 #[cfg(test)] の new_tests.rs は R8 違反となり、#[cfg(test)] の real_tests.rs は違反にならない
    expect(
      violations.some(
        (v) => v.rule === 'R8' && v.path === 'crates/kura-editor-runtime/src/new_tests.rs',
      ),
    ).toBe(true);
    expect(
      violations.some(
        (v) => v.rule === 'R8' && v.path === 'crates/kura-editor-runtime/src/real_tests.rs',
      ),
    ).toBe(false);
    // リネームされた kura-core-test-support 依存が R6 で検出されること
    expect(
      violations.some((v) => v.rule === 'R6' && v.path === 'crates/kura-editor-runtime/Cargo.toml'),
    ).toBe(true);

    // R6 回帰: kura-editor-runtime の [dependencies] に rusqlite を戻すと R6 違反、[dev-dependencies] は許可
    const rusqliteProdRes = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'crates/kura-editor-runtime/Cargo.toml':
          '[dependencies]\nrusqlite.workspace = true\n[dev-dependencies]\n',
      },
      baselines,
      { waivers: [] },
      '2027-01-02',
    );
    expect(
      rusqliteProdRes.violations.some(
        (v) => v.rule === 'R6' && v.path === 'crates/kura-editor-runtime/Cargo.toml',
      ),
    ).toBe(true);
    const rusqliteDevRes = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'crates/kura-editor-runtime/Cargo.toml':
          '[dependencies]\nkura-core.workspace = true\n[dev-dependencies]\nrusqlite.workspace = true\n',
      },
      baselines,
      { waivers: [] },
      '2027-01-02',
    );
    expect(rusqliteDevRes.violations.filter((v) => v.rule === 'R6')).toHaveLength(0);

    // R5/R6 回帰: kura-ml-models の target_os = "macos"・kura-core 逆依存、kura-fs-os の外部依存を禁止
    const leafBoundaryRes = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'crates/kura-ml-models/src/bad.rs': '#[cfg(target_os = "macos")] fn x() {}\n',
        'crates/kura-ml-models/Cargo.toml': '[dependencies]\nkura-core.workspace = true\n',
        'crates/kura-fs-os/Cargo.toml': '[dependencies]\nlibc = "0.2"\n',
      },
      baselines,
      { waivers: [] },
      '2027-01-02',
    );
    expect(
      leafBoundaryRes.violations.some(
        (v) => v.rule === 'R5' && v.path === 'crates/kura-ml-models/src/bad.rs',
      ),
    ).toBe(true);
    expect(
      leafBoundaryRes.violations.some(
        (v) => v.rule === 'R6' && v.path === 'crates/kura-ml-models/Cargo.toml',
      ),
    ).toBe(true);
    expect(
      leafBoundaryRes.violations.some(
        (v) => v.rule === 'R6' && v.path === 'crates/kura-fs-os/Cargo.toml',
      ),
    ).toBe(true);
  });

  it('R9: レガシー巨大文書 5 本の行数・バイト数純増を禁止し、computeRatchetDown で安全保持・縮小する', () => {
    const decisions = '| ADR-296 | old |\n';
    const docBody = '# Legacy\nline 2\n';
    const docStuffedSameLines = '# Legacy\nline 2 plus extra bytes on same line\n';
    const docShrunk = '# Legacy\n';

    const baselines = {
      ...baseEmpty,
      decisionsFreeze: { sha256: sha256Lf(decisions), maxLegacyAdr: 296 },
      legacyDocLimits: {
        'docs/architecture.md': { lines: 2, bytes: Buffer.byteLength(docBody, 'utf8') },
        'docs/data-model.md': { lines: 2, bytes: Buffer.byteLength(docBody, 'utf8') },
        'docs/design.md': { lines: 2, bytes: Buffer.byteLength(docBody, 'utf8') },
        'docs/editing.md': { lines: 2, bytes: Buffer.byteLength(docBody, 'utf8') },
        'docs/roadmap.md': { lines: 2, bytes: Buffer.byteLength(docBody, 'utf8') },
      },
    };

    // 同一行数でもバイト数が増えたら R9 違反
    const stuffedRes = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'docs/architecture.md': docBody,
        'docs/data-model.md': docBody,
        'docs/design.md': docBody,
        'docs/editing.md': docBody,
        'docs/roadmap.md': docStuffedSameLines,
      },
      baselines,
      { waivers: [] },
      '2027-01-02',
    );
    expect(stuffedRes.violations.filter((v) => v.rule === 'R9').map((v) => v.path)).toEqual([
      'docs/roadmap.md',
    ]);

    // 縮小時は違反なしで computeRatchetDown が legacyDocLimits を消さずに縮小更新する
    const shrunkRes = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'docs/architecture.md': docBody,
        'docs/data-model.md': docBody,
        'docs/design.md': docBody,
        'docs/editing.md': docBody,
        'docs/roadmap.md': docShrunk,
      },
      baselines,
      { waivers: [] },
      '2027-01-02',
    );
    expect(shrunkRes.violations).toHaveLength(0);
    const next = computeRatchetDown(baselines, shrunkRes.measured);
    expect(next.legacyDocLimits['docs/roadmap.md']).toEqual({
      lines: 1,
      bytes: Buffer.byteLength(docShrunk, 'utf8'),
    });
    expect(Object.keys(next.legacyDocLimits)).toHaveLength(5);

    // legacyDocLimits 欠落は R9 違反（フェイルクローズ）
    const missingRes = evaluateRatchet(
      { 'docs/decisions.md': decisions, 'docs/roadmap.md': docBody },
      { ...baseEmpty, decisionsFreeze: baselines.decisionsFreeze },
      { waivers: [] },
      '2027-01-02',
    );
    expect(missingRes.violations.some((v) => v.rule === 'R9')).toBe(true);

    // R9 の 5 本のうち 1 エントリだけ削った場合も R9 違反
    const partialLimits = { ...baselines.legacyDocLimits };
    delete partialLimits['docs/design.md'];
    const partialRes = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'docs/architecture.md': docBody,
        'docs/data-model.md': docBody,
        'docs/editing.md': docBody,
        'docs/roadmap.md': docBody,
      },
      { ...baselines, legacyDocLimits: partialLimits },
      { waivers: [] },
      '2027-01-02',
    );
    expect(partialRes.violations.some((v) => v.rule === 'R9' && v.path === 'docs/design.md')).toBe(
      true,
    );

    // R9 waiver は maxLines と maxBytes 両方必須（スカラー maxValue によるバイト詰め抜け道を拒否）
    const badWaiverRes = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'docs/architecture.md': docBody,
        'docs/data-model.md': docBody,
        'docs/design.md': docBody,
        'docs/editing.md': docBody,
        'docs/roadmap.md': docStuffedSameLines,
      },
      baselines,
      {
        waivers: [
          {
            rule: 'R9',
            path: 'docs/roadmap.md',
            reason: 'bad scalar waiver',
            expiresAt: '2027-01-10',
            maxValue: 5,
          },
        ],
      },
      '2027-01-02',
    );
    expect(badWaiverRes.violations.some((v) => v.rule === 'WAIVER')).toBe(true);
    expect(badWaiverRes.violations.some((v) => v.rule === 'R9')).toBe(true);

    const goodWaiverRes = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'docs/architecture.md': docBody,
        'docs/data-model.md': docBody,
        'docs/design.md': docBody,
        'docs/editing.md': docBody,
        'docs/roadmap.md': docStuffedSameLines,
      },
      baselines,
      {
        waivers: [
          {
            rule: 'R9',
            path: 'docs/roadmap.md',
            reason: 'explicit lines+bytes waiver',
            expiresAt: '2027-01-10',
            maxLines: 2,
            maxBytes: Buffer.byteLength(docStuffedSameLines, 'utf8'),
          },
        ],
      },
      '2027-01-02',
    );
    expect(goodWaiverRes.violations).toHaveLength(0);
  });

  it('Phase 3 tri-review 回帰: R5(全target_os/vendor)・R6(ルートドット/workspace別名/forbid(unsafe_code))・R8(.library/#[path]/inline mod)', () => {
    const decisions = '| ADR-296 | old |\n';
    const baselines = {
      ...baseEmpty,
      coreMacosCfg: {},
      editorRuntimeCoreCoupling: {},
      decisionsFreeze: { sha256: sha256Lf(decisions), maxLegacyAdr: 296 },
    };

    // R5: target_os = "linux" / エスケープ / target_vendor を検出し、feature = "target_os" は誤検出しない
    const r5Res = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'crates/kura-ml-models/src/linux_cfg.rs': '#[cfg(target_os = "linux")] fn a() {}\n',
        'crates/kura-core/src/escaped.rs': '#[cfg(target_os = "\\x6dacos")] fn b() {}\n',
        'crates/kura-core/src/vendor.rs': '#[cfg(target_vendor = "apple")] fn c() {}\n',
        'crates/kura-core/src/ok_feat.rs': '#[cfg(feature = "target_os")] fn ok() {}\n',
      },
      baselines,
      { waivers: [] },
      '2027-01-02',
    );
    expect(r5Res.violations.filter((v) => v.rule === 'R5').map((v) => v.path)).toEqual([
      'crates/kura-core/src/escaped.rs',
      'crates/kura-core/src/vendor.rs',
      'crates/kura-ml-models/src/linux_cfg.rs',
    ]);

    // R6: ルートドット依存・workspace.dependencies リネーム継承・forbid(unsafe_code) 欠落をすべて検出
    const r6Res = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'Cargo.toml':
          '[workspace.dependencies]\nsql = { package = "rusqlite", version = "0.40" }\n',
        'crates/kura-fs-os/Cargo.toml':
          'dependencies.serde.workspace = true\n[package]\nname = "kura-fs-os"\n',
        'crates/kura-ml-models/Cargo.toml': '[dependencies]\nsql.workspace = true\n',
        'crates/kura-core/src/lib.rs': 'pub mod db;\n',
        'crates/kura-ml-models/src/lib.rs': '#![forbid(unsafe_code)]\n',
        'crates/kura-editor-runtime/src/lib.rs': '#![forbid(unsafe_code)]\n',
      },
      baselines,
      { waivers: [] },
      '2027-01-02',
    );
    expect(r6Res.violations.filter((v) => v.rule === 'R6').map((v) => v.path)).toEqual([
      'crates/kura-fs-os/Cargo.toml',
      'crates/kura-ml-models/Cargo.toml',
      'crates/kura-core/src/lib.rs',
    ]);

    // R8: session.library() 迂回・#[path] モジュール・インライン mod 内サブモジュールを検出し #[cfg(test)] 専用のみ除外
    const r8Res = evaluateRatchet(
      {
        'docs/decisions.md': decisions,
        'crates/kura-editor-runtime/src/lib.rs': [
          '#![forbid(unsafe_code)]',
          '#[path = "persistence.rs"]',
          'mod store;',
          'mod nested { mod inner; }',
          'mod raw_escape;',
          '#[cfg(test)]',
          '#[path = "test_only_helper.rs"]',
          'mod only_tests;',
        ].join('\n'),
        'crates/kura-editor-runtime/src/persistence.rs': 'pub fn a(s: &S) { let _ = s.db(); }\n',
        'crates/kura-editor-runtime/src/nested/inner.rs': 'pub fn b(c: &Connection) {}\n',
        'crates/kura-editor-runtime/src/raw_escape.rs':
          'pub fn c(s: &S) { let _ = s.library().layout(); }\n',
        'crates/kura-editor-runtime/src/test_only_helper.rs':
          'pub fn t(s: &S) { let _ = s.library().db(); }\n',
      },
      baselines,
      { waivers: [] },
      '2027-01-02',
    );
    expect(r8Res.violations.filter((v) => v.rule === 'R8').map((v) => v.path)).toEqual([
      'crates/kura-editor-runtime/src/nested/inner.rs',
      'crates/kura-editor-runtime/src/persistence.rs',
      'crates/kura-editor-runtime/src/raw_escape.rs',
    ]);
  });
});
