import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { RecipeIcon } from '../../../components/icons/RecipeIcon';
import { SearchIcon } from '../../../components/icons/SearchIcon';
import { editorCore } from '../../../i18n/ja/editor/core';
import type { OpDescriptor } from '../../../ipc/edit';
import { EDIT_CATALOG } from '../../../ipc/editConstants';
import type { RecipeSummaryDto } from '../../../ipc/recipes';
import { isImeKey } from '../../../lib/ime';
import { useRecipeStore } from '../../recipes/recipeStore';
import styles from '../OpsPanel.module.css';
import { applyPreset, openSavePreset, useEditorStore } from '../editorStore';
import { opName, opSpec, opSupportsFrames } from '../opsCatalog';

const t = editorCore.preset;

const POPOVER_W = 304;
const POPOVER_MAX_H = 380;
const EDGE_GAP = 8;

/**
 * 画像エディタのプリセット一覧に出すレシピか（1 件ごと＋操作あり＋音声操作なし）。
 * `options.frames` が true（アニメーション画像）のときは、`Lift::None` の画像専用操作を含むレシピを除外する（M33a）。
 */
export function isImagePresetRecipe(
  r: RecipeSummaryDto,
  options?: { frames?: boolean; catalog?: readonly OpDescriptor[] },
): boolean {
  if (!(
    r.kind === 'each' &&
    r.nodes > 0 &&
    r.ops.length > 0 &&
    r.ops.every((op) => !op.startsWith('audio.')) &&
    r.mlInputs.length === 0 &&
    r.preSteps.length === 0
  )) {
    return false;
  }
  if (options?.frames) {
    const catalog = options.catalog ?? EDIT_CATALOG;
    return r.ops.every((opId) => {
      const desc = opSpec(opId, undefined, catalog);
      return desc !== null && opSupportsFrames(desc);
    });
  }
  return true;
}

function clampPopoverPos(anchor: DOMRect): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(EDGE_GAP, Math.min(anchor.right - POPOVER_W, vw - POPOVER_W - EDGE_GAP));
  const below = anchor.bottom + 6;
  const top =
    below + POPOVER_MAX_H <= vh - EDGE_GAP
      ? below
      : Math.max(EDGE_GAP, anchor.top - POPOVER_MAX_H - 6);
  return { left, top };
}

/**
 * 画像プリセットポップオーバー（M19 段 7。docs/editing.md §4.3・§19.9）：
 * - 既存の画像向け `each` レシピを検索・操作列プレビュー付きで表示し、選択位置の直後（未選択は末尾）へ 1 操作で挿入する。
 * - 下部から「今の調整・効果をプリセットとして保存…」を開ける。
 * - レシピ見本モード（`recipe !== null`）では表示しない（C7：呼び出し側の `ImageOps` で出し分け）。
 */
export function PresetPopover({ isFrames }: { isFrames?: boolean } = {}) {
  const openEditor = useEditorStore((s) => s.phase === 'open');
  const hasOps = useEditorStore((s) => s.doc.order.length > 0);
  const sourceKind = useEditorStore((s) => s.source?.kind ?? null);
  const frames = isFrames ?? sourceKind === 'frames';
  const recipes = useRecipeStore((s) => s.list);
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const presets = useMemo(
    () => recipes.filter((r) => isImagePresetRecipe(r, { frames })),
    [recipes, frames],
  );
  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return presets;
    return presets.filter((r) => {
      if (r.name.toLowerCase().includes(q)) return true;
      if (r.description.toLowerCase().includes(q)) return true;
      return r.ops.some((op) => opName(op).toLowerCase().includes(q));
    });
  }, [presets, query]);

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampPopoverPos(btnRef.current.getBoundingClientRect()));
  }, [open]);

  useEffect(() => {
    if (!open) return;
    void useRecipeStore.getState().load();
    searchRef.current?.focus();
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeKey(e)) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setOpen(false);
        btnRef.current?.focus();
      }
    };
    const onResize = () => {
      if (btnRef.current) setPos(clampPopoverPos(btnRef.current.getBoundingClientRect()));
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [open]);

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={styles.presetBtn}
        aria-haspopup="dialog"
        aria-expanded={open}
        disabled={!openEditor}
        onClick={() => {
          setQuery('');
          setOpen((v) => !v);
        }}
      >
        <RecipeIcon size={13} strokeWidth={1.9} />
        <span>{t.button}</span>
      </button>
      {open &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={styles.presetPopover}
            data-popover="true"
            role="dialog"
            aria-label={t.title}
            style={{ left: pos.left, top: pos.top }}
          >
            <div className={styles.presetSearchWrap}>
              <SearchIcon size={13} strokeWidth={2} />
              <input
                ref={searchRef}
                type="search"
                className={styles.presetSearch}
                placeholder={t.searchPlaceholder}
                aria-label={t.searchLabel}
                value={query}
                onChange={(e) => setQuery(e.target.value)}
              />
            </div>
            <div className={styles.presetList}>
              {presets.length === 0 ? (
                <p className={styles.presetEmpty}>{t.empty}</p>
              ) : filtered.length === 0 ? (
                <p className={styles.presetEmpty}>{t.noMatch}</p>
              ) : (
                filtered.map((r) => (
                  <button
                    key={r.id}
                    type="button"
                    className={styles.presetItem}
                    onClick={() => {
                      applyPreset(r.id);
                      setOpen(false);
                    }}
                  >
                    <span className={styles.presetName}>{r.name}</span>
                    <span className={styles.presetOps}>{r.ops.map(opName).join(' → ')}</span>
                    {r.description && <span className={styles.presetDesc}>{r.description}</span>}
                  </button>
                ))
              )}
            </div>
            <p className={styles.presetHint}>{t.hint}</p>
            <div className={styles.presetFooter}>
              <button
                type="button"
                className={styles.presetSaveBtn}
                disabled={!hasOps}
                onClick={() => {
                  setOpen(false);
                  openSavePreset();
                }}
              >
                {t.saveCurrent}
              </button>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
