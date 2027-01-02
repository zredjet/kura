import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { ChevronRightIcon } from '../../components/icons/ChevronRightIcon';
import { PlusIcon } from '../../components/icons/PlusIcon';
import { editor } from '../../i18n/ja/editor';
import { saveRecipe } from '../../i18n/ja/workflows/recipes';
import { isImeKey } from '../../lib/ime';
import styles from './OpsPanel.module.css';
import { requestAttachLut3d } from './editorSave';
import { addOp, useEditorStore } from './editorStore';
import { addableOps, maskableAdjustOps, type OpCategory, opName } from './opsCatalog';

const t = editor;

/** 画像エディタの「操作を追加」ポップオーバーでの分類表示順（調整・効果を先頭へ）。 */
const IMAGE_CATEGORY_ORDER: readonly OpCategory[] = [
  'adjust',
  'filter',
  'geometry',
  'convert',
  'sprite',
  'meta',
  'other',
];

const POPOVER_W = 360;
const POPOVER_MAX_H = 340;
const EDGE_GAP = 8;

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
 * 分類付き「操作を追加」ポップオーバー（M19 段 7。docs/editing.md §19.7・§19.9）：
 * - 左列に分類、右列にその分類の操作一覧を表示する。
 * - 画像エディタでは調整・効果を先頭に並べ、挿入位置の画素形式に応じて `RGB へ` / `RGBA へ` の事前バッジを添える。
 * - 描画（`paint.actions`）はキャンバスツールで足すため一覧に出さない。
 */
export function AddOpPopover({
  opBadge,
  hasActiveSelection = false,
  onAddWithSelection,
  isFrames,
}: {
  opBadge?: (opId: string) => string | null;
  /** いま画面に空でない選択範囲があるか（画像エディタのみ true）。 */
  hasActiveSelection?: boolean;
  /** 選択範囲をマスクとして操作を追加するハンドラ。 */
  onAddWithSelection?: (opId: string) => void;
  /** アニメーション（複数フレーム）文書を開いているか。未指定時は `source.kind === 'frames'` を使う。 */
  isFrames?: boolean;
}) {
  const openEditor = useEditorStore((s) => s.phase === 'open');
  const kind = useEditorStore((s) => s.kind);
  const sourceKind = useEditorStore((s) => s.source?.kind ?? null);
  const isRecipeMode = useEditorStore((s) => s.recipe !== null);
  const mlBusy = useEditorStore((s) => s.mlBusy);
  const lutBusy = useEditorStore((s) => s.lutBusy);
  const frames = isFrames ?? sourceKind === 'frames';
  const [open, setOpen] = useState(false);
  const [useSelectionMask, setUseSelectionMask] = useState(true);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const maskableIds = useMemo(
    () => new Set(maskableAdjustOps().flatMap((g) => g.ops.map((o) => o.id))),
    [],
  );
  const showMaskBanner = kind === 'image' && hasActiveSelection && onAddWithSelection !== undefined;

  const groups = useMemo(() => {
    const raw = (kind ? addableOps(kind, undefined, { frames }) : [])
      .map((g) => ({
        category: g.category,
        ops: g.ops.filter((o) => o.id !== 'paint.actions'),
      }))
      .filter((g) => g.ops.length > 0);
    if (kind !== 'image') return raw;
    const rank = (c: OpCategory) => {
      const i = IMAGE_CATEGORY_ORDER.indexOf(c);
      return i >= 0 ? i : IMAGE_CATEGORY_ORDER.length;
    };
    return [...raw].sort((a, b) => rank(a.category) - rank(b.category));
  }, [kind, frames]);

  const [activeCategory, setActiveCategory] = useState<OpCategory | null>(null);
  const effectiveCategory =
    activeCategory && groups.some((g) => g.category === activeCategory)
      ? activeCategory
      : (groups[0]?.category ?? null);
  const activeGroup = groups.find((g) => g.category === effectiveCategory) ?? groups[0] ?? null;

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampPopoverPos(btnRef.current.getBoundingClientRect()));
  }, [open]);

  useEffect(() => {
    if (!open) return;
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

  const disabled = !openEditor || groups.length === 0 || mlBusy || lutBusy;

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={styles.addOp}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => {
          setOpen((v) => {
            const next = !v;
            if (next) setUseSelectionMask(true);
            return next;
          });
        }}
      >
        <PlusIcon size={14} strokeWidth={2} />
        <span>{t.addOp}</span>
      </button>
      {open &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={styles.addOpPopover}
            data-popover="true"
            data-has-banner={showMaskBanner || undefined}
            role="dialog"
            aria-label={t.addOpMenu}
            style={{ left: pos.left, top: pos.top }}
          >
            {showMaskBanner && (
              <div className={styles.addOpMaskBanner}>
                <label className={styles.addOpMaskCheck}>
                  <input
                    type="checkbox"
                    checked={useSelectionMask}
                    onChange={(e) => setUseSelectionMask(e.target.checked)}
                  />
                  <span>{t.selection.addWithSelectionLabel}</span>
                </label>
              </div>
            )}
            <div className={styles.addOpCats} role="tablist" aria-label={t.addOpMenu}>
              {groups.map((g) => {
                const selected = g.category === effectiveCategory;
                return (
                  <button
                    key={g.category}
                    type="button"
                    role="tab"
                    aria-selected={selected}
                    className={styles.addOpCatBtn}
                    onMouseEnter={() => setActiveCategory(g.category)}
                    onClick={() => setActiveCategory(g.category)}
                  >
                    <span className={styles.addOpCatLabel}>{t.opCategories[g.category]}</span>
                    <ChevronRightIcon size={12} strokeWidth={2} />
                  </button>
                );
              })}
            </div>
            <div className={styles.addOpItems} role="menu" aria-label={t.addOpMenu}>
              {activeGroup?.ops.map((op) => {
                const badge = opBadge?.(op.id) ?? null;
                const withMask = showMaskBanner && useSelectionMask && maskableIds.has(op.id);
                return (
                  <button
                    key={op.id}
                    type="button"
                    role="menuitem"
                    className={styles.addOpItemBtn}
                    onClick={() => {
                      if (withMask) onAddWithSelection(op.id);
                      else addOp(op.id);
                      setOpen(false);
                    }}
                  >
                    <span className={styles.addOpItemLabel}>{opName(op.id)}</span>
                    {withMask && (
                      <span className={styles.addOpMaskTag}>{t.selection.addWithSelectionTag}</span>
                    )}
                    {badge && <span className={styles.opWidenBadge}>{badge}</span>}
                  </button>
                );
              })}
              {kind === 'image' &&
                effectiveCategory === 'adjust' &&
                (() => {
                  const lutDisabled = isRecipeMode || mlBusy || lutBusy;
                  const lutBadge = !isRecipeMode ? (opBadge?.('adjust.lut_3d') ?? null) : null;
                  return (
                    <button
                      type="button"
                      role="menuitem"
                      className={styles.addOpItemBtn}
                      disabled={lutDisabled}
                      title={isRecipeMode ? t.lut.importRecipeDisabled : undefined}
                      onClick={() => {
                        if (lutDisabled) return;
                        setOpen(false);
                        void requestAttachLut3d();
                      }}
                    >
                      <span className={styles.addOpItemLabel}>{t.lut.importMenu}</span>
                      {isRecipeMode ? (
                        <span className={styles.opWidenBadge}>{saveRecipe.unsupportedMlTag}</span>
                      ) : (
                        lutBadge && <span className={styles.opWidenBadge}>{lutBadge}</span>
                      )}
                    </button>
                  );
                })()}
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}
