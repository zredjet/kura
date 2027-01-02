import { describe, expect, it } from 'vitest';

import {
  analyzeCoreArchitecture,
  computeSccs,
  coreSubmoduleOf,
  extractCrateModuleRefs,
  extractRootReexports,
} from './core-arch-audit.mjs';

describe('core-arch-audit', () => {
  it('トップレベルサブモジュール名抽出・依存エッジ抽出（#[cfg(test)] 除外・ルート再エクスポート解決）・SCC 循環検出を正確に行う', () => {
    expect(coreSubmoduleOf('crates/kura-core/src/lib.rs')).toBeNull();
    expect(coreSubmoduleOf('crates/kura-core/src/bin/kura-ml-worker.rs')).toBeNull();
    expect(coreSubmoduleOf('crates/kura-core/src/ml_models/manager.rs')).toBe('ml_models');
    expect(coreSubmoduleOf('crates/kura-core/src/items.rs')).toBe('items');

    const known = new Set(['a', 'b', 'c', 'd', 'error']);
    const reexports = extractRootReexports(
      'pub mod error;\npub use error::{CoreError, Result as CoreResult};\n',
      known,
    );
    expect(reexports.get('CoreError')).toBe('error');
    expect(reexports.get('CoreResult')).toBe('error');

    const src = `
      use crate::{a, b::Item, CoreError};
      pub fn run() -> crate::CoreResult { let _ = crate::c::helper(); }
      #[cfg(test)]
      mod tests {
          use crate::d::only_in_test;
      }
    `;
    expect([...extractCrateModuleRefs(src, known, reexports)].sort()).toEqual([
      'a',
      'b',
      'c',
      'error',
    ]);

    const sccs = computeSccs({
      a: ['b'],
      b: ['a', 'c'],
      c: [],
      d: ['c'],
    });
    expect(sccs.filter((c) => c.length > 1)).toEqual([['a', 'b']]);
  });

  it('impl Library・R5・R8（本番ファイル分類共有・.library() 検出）・ルート再エクスポート由来依存を一貫集計する', () => {
    const report = analyzeCoreArchitecture({
      'crates/kura-core/src/lib.rs':
        '#![forbid(unsafe_code)]\npub mod error;\npub mod db;\npub mod items;\npub mod leaf;\npub use error::{CoreError, Result};\n',
      'crates/kura-core/src/error.rs': 'pub struct CoreError;\n',
      'crates/kura-core/src/db/mod.rs': 'use crate::{CoreError, Result};\npub struct Db;\n',
      'crates/kura-core/src/leaf.rs': 'pub fn pure() -> i32 { 1 }\n',
      'crates/kura-core/src/items.rs':
        'use crate::error::CoreError;\nimpl Library { pub fn x(&self) {} }\n',
      'crates/kura-editor-runtime/Cargo.toml': '[dependencies]\nkura-core = { workspace = true }\n',
      'crates/kura-editor-runtime/src/lib.rs':
        '#![forbid(unsafe_code)]\nmod new_tests;\n#[cfg(test)]\nmod real_tests;\n',
      'crates/kura-editor-runtime/src/new_tests.rs':
        'pub fn leak(s: &S) { let _ = s.library().layout(); }\n',
      'crates/kura-editor-runtime/src/real_tests.rs':
        'pub fn ok_in_test(s: &S) { let _ = s.library().db(); }\n',
      'crates/kura-core/src/edit/storage.rs': 'impl EditorStorage { pub fn load(&self) {} }\n',
    });

    expect(report.core.forbidsUnsafeCode).toBe(true);
    expect(report.core.r5MacosTotal).toBe(0);
    expect(report.core.implLibraryTotal).toBe(1);
    // db は crate::{CoreError, Result} 経由で error に依存するため pureLeaves ではなく nearLeaves に分類される
    expect(report.core.pureLeaves).toEqual(['edit', 'error', 'leaf']);
    expect(report.core.nearLeaves).toEqual(['db', 'items']);
    // 非 #[cfg(test)] の new_tests.rs は R8 に計上され、#[cfg(test)] の real_tests.rs は除外される
    expect(report.editorRuntime.r8CouplingTotal).toBe(1);
    expect(report.editorRuntime.r8ByFile).toEqual({
      'crates/kura-editor-runtime/src/new_tests.rs': 1,
    });
    expect(report.editorRuntime.rusqliteInProdDeps).toBe(false);
    expect(report.editorRuntime.editorStorageMethodCount).toBe(1);
  });
});
