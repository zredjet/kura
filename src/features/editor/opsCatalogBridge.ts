/**
 * `editorStore.ts` から `opsCatalog.ts`（`EDIT_OPS` 54 KB）への静的依存を切る軽量ブリッジ。
 * `opsCatalog.ts` がロードされたタイミングで自動登録される。
 */

import type { JsonValue, OpDescriptor } from '../../ipc/edit';

export type OpsCatalogParamValues = Record<string, JsonValue>;

export interface OpsCatalogProvider {
  opSpec: (id: string, v?: number) => OpDescriptor | null;
  defaultParams: (
    desc: OpDescriptor,
    size: { w: number; h: number } | null,
  ) => OpsCatalogParamValues;
}

let provider: OpsCatalogProvider | null = null;

/** `opsCatalog.ts` ロード時に自身の参照を登録する。 */
export function registerOpsCatalog(next: OpsCatalogProvider): void {
  provider = next;
}

/** 登録済みの操作記述を引く（カタログ未ロードなら null）。 */
export function lookupOpSpec(id: string, v?: number): OpDescriptor | null {
  return provider?.opSpec(id, v) ?? null;
}

/** 登録済みの既定引数生成を使う（未ロード時はスキーマの default へフォールバック）。 */
export function resolveDefaultParams(
  desc: OpDescriptor,
  size: { w: number; h: number } | null,
): OpsCatalogParamValues {
  if (provider) return provider.defaultParams(desc, size);
  const out: OpsCatalogParamValues = {};
  for (const p of desc.schema.params) out[p.key] = p.default;
  return out;
}
