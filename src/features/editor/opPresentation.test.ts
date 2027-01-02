import ts from 'typescript';
import { describe, expect, it } from 'vitest';

import { editorOps } from '../../i18n/ja/editor/ops';
import type { EditNodeDto, JsonValue, OpDescriptor, ParamSpec } from '../../ipc/edit';
import { EDIT_CATALOG } from '../../ipc/editConstants';
import {
  CUSTOM_BODY_PANELS,
  DEDICATED_PANE_OPS,
  HYBRID_FIELD_OVERRIDES,
  customFieldSlotFor,
  hasCustomOpBody,
  opUiPresentation,
} from './opPresentation';
import {
  controlFor,
  defaultParams,
  editableSpec,
  opCategory,
  opSpec,
  opSupportsFrames,
  summarizeNode,
  valueSummary,
  visibleParams,
} from './opsCatalog';

function assertFiniteJson(v: JsonValue, ctx: string): void {
  if (typeof v === 'number') {
    expect(Number.isFinite(v), `${ctx}: non-finite number`).toBe(true);
    return;
  }
  if (Array.isArray(v)) {
    v.forEach((item, idx) => assertFiniteJson(item, `${ctx}[${idx}]`));
    return;
  }
  if (v !== null && typeof v === 'object') {
    for (const [k, val] of Object.entries(v)) {
      if (val !== undefined) assertFiniteJson(val, `${ctx}.${k}`);
    }
  }
}

describe('opPresentation & EDIT_CATALOG 全操作不変条件（ADR-304）', () => {
  it('専用本体 6 操作と併用スロット 3 操作の単一宣言表が実ランタイム契約と厳密一致する', () => {
    expect(CUSTOM_BODY_PANELS).toEqual({
      'adjust.curves': 'curves',
      'adjust.levels': 'levels',
      'adjust.color_balance': 'colorBalance',
      'adjust.channel_mixer': 'channelMixer',
      'adjust.white_balance': 'whiteBalance',
      'image.rotate': 'rotate',
    });
    expect(HYBRID_FIELD_OVERRIDES).toEqual({
      'audio.eq': [{ paramKey: 'bands', slot: 'eqBands' }],
      'audio.band_edit': [{ paramKey: 'regions', slot: 'bandRegions' }],
      'audio.compress': [{ paramKey: 'sidechain', slot: 'sidechain' }],
    });
  });

  it('起動エントリ（src/app/App.tsx）の静的 import 閉包にエディタ専用巨大 i18n モジュールが混入しない', () => {
    const rawSources = import.meta.glob<string>(['/src/**/*.ts', '/src/**/*.tsx'], {
      query: '?raw',
      import: 'default',
      eager: true,
    });
    const entry = '/src/app/App.tsx';
    expect(rawSources[entry]).toBeDefined();

    const normalizePosix = (fromFile: string, spec: string): string | null => {
      if (!spec.startsWith('.')) return null;
      const parts = fromFile.split('/').slice(0, -1);
      for (const seg of spec.split('/')) {
        if (!seg || seg === '.') continue;
        if (seg === '..') parts.pop();
        else parts.push(seg);
      }
      const base = parts.join('/');
      for (const cand of [
        base,
        `${base}.ts`,
        `${base}.tsx`,
        `${base}/index.ts`,
        `${base}/index.tsx`,
      ]) {
        if (cand in rawSources) return cand;
      }
      return null;
    };

    const visited = new Set<string>();
    const queue = [entry];
    while (queue.length > 0) {
      const file = queue.pop()!;
      if (visited.has(file)) continue;
      visited.add(file);
      const sf = ts.createSourceFile(
        file,
        rawSources[file]!,
        ts.ScriptTarget.Latest,
        false,
        file.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS,
      );
      for (const stmt of sf.statements) {
        if (
          (ts.isImportDeclaration(stmt) || ts.isExportDeclaration(stmt)) &&
          stmt.moduleSpecifier &&
          ts.isStringLiteral(stmt.moduleSpecifier)
        ) {
          if (ts.isImportDeclaration(stmt) && stmt.importClause?.isTypeOnly) continue;
          if (ts.isExportDeclaration(stmt) && stmt.isTypeOnly) continue;
          const next = normalizePosix(file, stmt.moduleSpecifier.text);
          if (next && !visited.has(next)) queue.push(next);
        }
      }
    }

    const forbidden = [
      '/src/i18n/ja/editor/index.ts',
      '/src/i18n/ja/editor/image.ts',
      '/src/i18n/ja/editor/audio.ts',
      '/src/i18n/ja/editor/ops.ts',
    ];
    for (const f of forbidden) {
      expect(visited.has(f), `起動静的閉包に遅延対象 i18n が混入しています: ${f}`).toBe(false);
    }
  });

  it('すべての専用パネル・併用スロット・専用面宣言が実在の EDIT_CATALOG 操作とパラメータを指す', () => {
    const byId = new Map<string, OpDescriptor>(EDIT_CATALOG.map((o) => [o.id, o]));

    for (const [id, panelId] of Object.entries(CUSTOM_BODY_PANELS)) {
      expect(byId.has(id), `CUSTOM_BODY_PANELS に未登録操作: ${id}`).toBe(true);
      expect(hasCustomOpBody(id)).toBe(true);
      expect(opUiPresentation(id).body).toEqual({ kind: 'custom', panelId });
    }

    for (const [id, overrides] of Object.entries(HYBRID_FIELD_OVERRIDES)) {
      const desc = byId.get(id);
      expect(desc, `HYBRID_FIELD_OVERRIDES に未登録操作: ${id}`).toBeDefined();
      expect(hasCustomOpBody(id), `${id} は本体置換ではなく併用型`).toBe(false);
      for (const ov of overrides) {
        const hasParam = desc!.schema.params.some((p) => p.key === ov.paramKey);
        expect(hasParam, `${id}.${ov.paramKey} がスキーマに存在しません`).toBe(true);
        expect(customFieldSlotFor(id, ov.paramKey)).toBe(ov.slot);
      }
    }

    for (const id of Object.keys(DEDICATED_PANE_OPS)) {
      expect(byId.has(id), `DEDICATED_PANE_OPS に未登録操作: ${id}`).toBe(true);
    }
  });

  it('全 EDIT_CATALOG 操作がフォールバックなしで日本語辞書（名前・引数・列挙値）を完備する', () => {
    const opsDict = editorOps.ops as Record<
      string,
      {
        name?: string;
        params?: Record<string, string>;
        values?: Record<string, Record<string, string>>;
      }
    >;

    for (const op of EDIT_CATALOG) {
      const entry = opsDict[op.id];
      expect(entry, `editorOps.ops['${op.id}'] が未定義です`).toBeDefined();
      if (!entry) continue;
      expect(typeof entry.name === 'string' && entry.name.trim().length > 0, op.id).toBe(true);

      for (const p of op.schema.params) {
        if (p.hidden) continue;
        const pLabel = entry.params?.[p.key];
        expect(
          typeof pLabel === 'string' && pLabel.trim().length > 0,
          `${op.id}.${p.key} のパラメータ名が editorOps.ops に未定義です`,
        ).toBe(true);
        if (p.kind.type === 'enum') {
          for (const val of p.kind.values) {
            const eLabel = entry.values?.[p.key]?.[val];
            expect(
              typeof eLabel === 'string' && eLabel.trim().length > 0,
              `${op.id}.${p.key}.${val} の列挙ラベルが editorOps.ops に未定義です`,
            ).toBe(true);
          }
        }
      }
    }
  });

  it('全 EDIT_CATALOG 操作の defaultParams・visibleParams・controlFor・editableSpec・valueSummary が不変条件を満たす', () => {
    for (const op of EDIT_CATALOG) {
      // 1. editableSpec: 現在版および全 migrated 版を返し、未知版は null
      expect(editableSpec(op.id, op.version)).toBe(op);
      expect(opSpec(op.id, op.version)).toBe(op);
      for (const mv of op.migrated) {
        expect(editableSpec(op.id, mv), `${op.id} v${mv}`).toBe(op);
        expect(opSpec(op.id, mv), `${op.id} v${mv}`).toBeNull();
      }
      expect(editableSpec(op.id, op.version + 1)).toBeNull();

      // 2. defaultParams: 全キー網羅かつ再帰的に有限値
      const defaults = defaultParams(op, { w: 64, h: 32 });
      for (const p of op.schema.params) {
        expect(p.key in defaults, `${op.id}.${p.key}`).toBe(true);
        assertFiniteJson(defaults[p.key]!, `${op.id}.${p.key}`);
        // controlFor が有効分類を返すこと
        expect(typeof controlFor(p)).toBe('string');
        // valueSummary が例外を投げないこと
        const sum = valueSummary(op.id, p as ParamSpec, defaults[p.key]!);
        expect(sum === null || typeof sum === 'string', `${op.id}.${p.key}`).toBe(true);
      }

      // 3. visibleParams: basic と advanced が互いに素で hidden を除外していること
      const { basic, advanced } = visibleParams(op, defaults);
      const basicKeys = new Set(basic.map((p) => p.key));
      const advKeys = new Set(advanced.map((p) => p.key));
      for (const p of basic) {
        expect(p.hidden).toBe(false);
        expect(p.advanced).toBe(false);
        expect(advKeys.has(p.key)).toBe(false);
      }
      for (const p of advanced) {
        expect(p.hidden).toBe(false);
        expect(p.advanced).toBe(true);
        expect(basicKeys.has(p.key)).toBe(false);
      }

      // 4. 分類・フレーム対応・要約・プレゼンテーション宣言が一貫して例外なく取得できること
      expect(typeof opCategory(op.id)).toBe('string');
      expect(typeof opSupportsFrames(op)).toBe('boolean');
      const pres = opUiPresentation(op.id);
      expect(pres.body.kind === 'generic' || pres.body.kind === 'custom').toBe(true);
      const summary = summarizeNode({
        id: 1,
        op: op.id,
        v: op.version,
        enabled: true,
        params: defaults,
        log: null,
      } as EditNodeDto);
      expect(summary === null || typeof summary === 'string').toBe(true);
    }
  });
});
