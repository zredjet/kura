/** `EditorSheets.tsx` から画像・レシピ専用シートを遅延読み込みし、共有エディタチャンクへの跨ぎ混入を防ぐ。 */

import type { ReactNode } from 'react';

import { createCachedLazy, LazySlot } from '../../app/lazyComponent';
import { dismissSheet } from './editorSave';
import type { EditorSheet } from './editorStore';

const AddImageLayerSheetLazy = createCachedLazy(() =>
  import('./image/AddImageLayerSheet').then((m) => m.AddImageLayerSheet),
);
const SaveRecipeSheetLazy = createCachedLazy(() =>
  import('../recipes/SaveRecipeSheet').then((m) => m.SaveRecipeSheet),
);

function SheetBoundary({ onReset, children }: { onReset: () => void; children: ReactNode }) {
  return (
    <LazySlot
      fallback={<div data-sheet="" />}
      onReset={onReset}
      onClose={dismissSheet}
      dataAttr={{ 'data-sheet': '' }}
    >
      {children}
    </LazySlot>
  );
}

type SaveRecipeProps = Omit<Extract<EditorSheet, { kind: 'saveRecipe' }>, 'kind'>;
type AddImageLayerProps = Omit<Extract<EditorSheet, { kind: 'addImageLayer' }>, 'kind'>;

export function LazySaveRecipeSheet({ closeAfter, presetDefaults }: SaveRecipeProps) {
  return (
    <SheetBoundary onReset={SaveRecipeSheetLazy.reset}>
      <SaveRecipeSheetLazy.Component closeAfter={closeAfter} presetDefaults={presetDefaults} />
    </SheetBoundary>
  );
}

export function LazyAddImageLayerSheet({ target, at }: AddImageLayerProps) {
  return (
    <SheetBoundary onReset={AddImageLayerSheetLazy.reset}>
      <AddImageLayerSheetLazy.Component target={target} at={at} />
    </SheetBoundary>
  );
}
