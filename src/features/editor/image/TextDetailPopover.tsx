import { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { Segmented } from '../../../components/Segmented/Segmented';
import { editor } from '../../../i18n/ja/editor';
import type { EditColorSpaceDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './VectorTextPanes.module.css';
import { NumberInput } from '../ParamFields';
import { cancelParamDrag } from '../paramSend';
import { toHex } from './color';
import { ColorPicker, Swatch } from './ColorPicker';
import { findLibraryFontById, useFontCatalogStore } from './fontCatalog';
import { FontPickerPopover } from './FontPickerPopover';
import {
  COMMON_VARIATION_AXES,
  DEFAULT_TEXT_BOX_EXTENT,
  libraryFontDisplayName,
  TEXT_BOX_EXTENT_MAX,
  TEXT_BOX_EXTENT_MIN,
  TEXT_LETTER_SPACING_MAX,
  TEXT_LETTER_SPACING_MIN,
  TEXT_LINE_HEIGHT_MAX,
  TEXT_LINE_HEIGHT_MIN,
  TEXT_MAX_FALLBACKS,
  TEXT_STROKE_WIDTH_MAX,
  TEXT_STROKE_WIDTH_MIN,
  type TextLayoutMode,
  type TextRenderParams,
  type TextWritingMode,
  VECTOR_STROKE_JOINS,
  type VectorStrokeJoin,
} from './textParams';
import { TextRangeSlider } from './TextRangeSlider';
import { useToolStore } from './toolStore';

const t = editor;

const EDGE_GAP = 8;
const POPOVER_GAP = 8;
const DETAIL_POP_W = 304;
const DETAIL_POP_EST_H = 380;
const MIN_POP_H = 160;

function computeDetailPopoverPos(anchor: DOMRect): {
  left: number;
  bottom: number;
  maxHeight: number;
} {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const maxBottom = Math.max(EDGE_GAP, vh - EDGE_GAP - MIN_POP_H);
  const bottom = Math.max(
    EDGE_GAP,
    Math.min(maxBottom, Math.round(vh - (anchor.top - POPOVER_GAP))),
  );
  const maxHeight = Math.max(MIN_POP_H, Math.floor(vh - bottom - EDGE_GAP));
  const left = Math.max(
    EDGE_GAP,
    Math.min(
      Math.round(anchor.left + anchor.width / 2 - DETAIL_POP_W / 2),
      vw - DETAIL_POP_W - EDGE_GAP,
    ),
  );
  return { left, bottom, maxHeight };
}

export interface TextDetailPopoverProps {
  params: TextRenderParams;
  fontSlots: (number | null)[];
  colorSpace: EditColorSpaceDto;
  disabled?: boolean;
  scopeKey: number | string | null;
  onPatchParams: (
    patch: Partial<TextRenderParams>,
    opts?: { fontItemIds?: number[]; mode?: 'preview' | 'merge' | 'step' },
  ) => number | null;
  onCancelSliderPreview: (restorePatch: Partial<TextRenderParams>) => void;
  onSeal?: () => void;
}

/**
 * 文字ツールの下部カプセル `［詳細 ▾］` ポップオーバー（M25 段 5）。
 *
 * 横書き／縦書き・ポイント／ボックス（`boxExtent`）・行間・字間・下線／打消し線・縁取り（幅・色［inline］・角）・
 * 可変フォント軸 `fvar`（可変フォント時）・補助フォント選択（同一 `.ttc` の別 `faceIndex` 併用対応）を収容し、
 * マウント後実測高から `maxHeight`・`top` を動的クランプして `1280×800` / `960×600` とも下部カプセル非重複・画面内収容を保証する。
 */
export function TextDetailPopover({
  params,
  fontSlots,
  colorSpace,
  disabled = false,
  scopeKey,
  onPatchParams,
  onCancelSliderPreview,
  onSeal,
}: TextDetailPopoverProps) {
  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  const [strokeColorOpen, setStrokeColorOpen] = useState(false);
  const [pendingAxes, setPendingAxes] = useState<Record<string, number | null>>({});
  const [pos, setPos] = useState<{ left: number; bottom: number; maxHeight: number }>({
    left: EDGE_GAP,
    bottom: EDGE_GAP,
    maxHeight: DETAIL_POP_EST_H,
  });

  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && (open || strokeColorOpen)) {
      setOpen(false);
      setStrokeColorOpen(false);
    }
  }

  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const boxId = useId();
  const lineHId = useId();
  const lsId = useId();
  const strokeWId = useId();

  const recent = useToolStore((s) => s.recent);
  const libraryFonts = useFontCatalogStore((s) => s.libraryFonts);
  const primaryFontId = fontSlots[0] ?? null;
  const primaryFont = useMemo(
    () => findLibraryFontById(libraryFonts, primaryFontId),
    [libraryFonts, primaryFontId],
  );
  const showVariations = Boolean(primaryFont?.variable) || params.variations.length > 0;
  const fallbackEntries = useMemo(() => {
    const list: { itemId: number; faceIndex: number }[] = [];
    for (let i = 1; i < fontSlots.length; i++) {
      const fid = fontSlots[i];
      if (fid == null) continue;
      list.push({ itemId: fid, faceIndex: params.fallbackFaceIndices[i - 1] ?? 0 });
    }
    return list;
  }, [fontSlots, params.fallbackFaceIndices]);
  const strokeWidth = params.stroke?.width ?? 0;
  const strokeColor: [number, number, number, number] = params.stroke?.color ?? [0, 0, 0, 255];
  const strokeJoin: VectorStrokeJoin = params.stroke?.join ?? 'round';

  const closePopover = useCallback(
    (restoreFocus: boolean) => {
      setOpen(false);
      setStrokeColorOpen(false);
      onSeal?.();
      if (restoreFocus) btnRef.current?.focus();
    },
    [onSeal],
  );

  const effectiveOpen = open && !disabled;

  const measureAndPosition = useCallback(() => {
    if (!btnRef.current) return;
    setPos(computeDetailPopoverPos(btnRef.current.getBoundingClientRect()));
  }, []);

  useLayoutEffect(() => {
    if (!effectiveOpen) return;
    measureAndPosition();
  }, [effectiveOpen, measureAndPosition]);

  useEffect(() => {
    if (!effectiveOpen) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      // 子ポップオーバー（FontPickerPopover）内のクリックは閉じない
      if (target instanceof Element && target.closest('[data-popover]') !== null) return;
      closePopover(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeKey(e)) return;
      if (e.key === 'Escape') {
        // 1. スライダードラッグ中ならドラッグのみキャンセル
        if (cancelParamDrag()) {
          e.preventDefault();
          e.stopPropagation();
          return;
        }
        // 2. 子カラーピッカー（[data-sheet]）が開いていればそちらへ譲る
        if (popRef.current?.querySelector('[data-sheet]') !== null) return;
        // 3. 子ポップオーバー（FontPickerPopover 等）が開いていればそちらへ譲る
        const popovers = document.querySelectorAll('[data-popover]');
        if (popovers.length > 1 && popovers[popovers.length - 1] !== popRef.current) return;
        e.preventDefault();
        e.stopPropagation();
        closePopover(true);
      }
    };
    const onResize = () => measureAndPosition();
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [effectiveOpen, measureAndPosition, closePopover]);

  const patchVariationAxis = (
    tag: string,
    value: number,
    mode: 'preview' | 'merge' | 'step',
  ): number | null => {
    const rest = params.variations.filter((v) => v.tag !== tag);
    return onPatchParams({ variations: [...rest, { tag, value }] }, { mode });
  };

  const handleAddFallback = (itemId: number, faceIndex: number) => {
    if (primaryFontId === null) return;
    if (primaryFontId === itemId && params.faceIndex === faceIndex) return;
    const dup = fallbackEntries.some((e) => e.itemId === itemId && e.faceIndex === faceIndex);
    if (dup || fallbackEntries.length >= TEXT_MAX_FALLBACKS) return;
    const nextIds = [primaryFontId, ...fallbackEntries.map((e) => e.itemId), itemId];
    const nextFaces = [...fallbackEntries.map((e) => e.faceIndex), faceIndex];
    onPatchParams({ fallbackFaceIndices: nextFaces }, { fontItemIds: nextIds, mode: 'step' });
  };

  const handleRemoveFallback = (idx: number) => {
    if (primaryFontId === null) return;
    const kept = fallbackEntries.filter((_, i) => i !== idx);
    onPatchParams(
      { fallbackFaceIndices: kept.map((e) => e.faceIndex) },
      { fontItemIds: [primaryFontId, ...kept.map((e) => e.itemId)], mode: 'step' },
    );
  };

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={editorStyles.capBtn}
        aria-haspopup="dialog"
        aria-expanded={effectiveOpen}
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
      >
        <span>{t.text.detailButton}</span>
        <ChevronDownIcon size={10} strokeWidth={2.2} />
      </button>

      {effectiveOpen &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={styles.capPopover}
            data-popover="true"
            data-key-owner="true"
            role="dialog"
            aria-label={t.text.detailTitle}
            style={{
              left: pos.left,
              bottom: pos.bottom,
              width: DETAIL_POP_W,
              maxHeight: pos.maxHeight,
            }}
            onPointerDown={(e) => e.stopPropagation()}
          >
            <div className={styles.fontPopHead}>
              <span className={styles.fontPopTitle}>{t.text.detailTitle}</span>
              <button
                type="button"
                className={editorStyles.iconBtnSm}
                aria-label={t.text.closeDetail}
                onClick={() => closePopover(true)}
              >
                <CloseIcon size={13} strokeWidth={2} />
              </button>
            </div>

            <div className={editorStyles.paramRow}>
              <span className={editorStyles.paramLabel}>{t.text.writingMode}</span>
              <Segmented<TextWritingMode>
                label={t.text.writingMode}
                value={params.writingMode}
                options={[
                  { value: 'horizontal', label: t.text.writingModes.horizontal },
                  { value: 'vertical', label: t.text.writingModes.vertical },
                ]}
                onChange={(writingMode) => onPatchParams({ writingMode }, { mode: 'step' })}
              />
            </div>

            <div className={editorStyles.paramRow}>
              <span className={editorStyles.paramLabel}>{t.text.layout}</span>
              <Segmented<TextLayoutMode>
                label={t.text.layout}
                value={params.layout}
                options={[
                  { value: 'point', label: t.text.layouts.point },
                  { value: 'box', label: t.text.layouts.box },
                ]}
                onChange={(layout) =>
                  onPatchParams(
                    {
                      layout,
                      boxExtent:
                        layout === 'box' ? (params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT) : null,
                    },
                    { mode: 'step' },
                  )
                }
              />
            </div>

            {params.layout === 'box' && (
              <div className={editorStyles.paramRow}>
                <label htmlFor={boxId} className={editorStyles.paramLabel}>
                  {params.writingMode === 'vertical' ? t.text.boxExtentVertical : t.text.boxExtent}
                </label>
                <div className={editorStyles.paramControls}>
                  <NumberInput
                    id={boxId}
                    className={`${editorStyles.number} ${editorStyles.numberWide}`}
                    value={Math.round(params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT)}
                    min={TEXT_BOX_EXTENT_MIN}
                    max={TEXT_BOX_EXTENT_MAX}
                    integer
                    onValue={(v) => onPatchParams({ boxExtent: v }, { mode: 'merge' })}
                    onSeal={onSeal ?? (() => undefined)}
                  />
                  <span className={editorStyles.paramUnit}>px</span>
                </div>
              </div>
            )}

            <div className={editorStyles.paramRow}>
              <label htmlFor={lineHId} className={editorStyles.paramLabel}>
                {t.text.lineHeight}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={t.text.lineHeight}
                  min={Math.round(TEXT_LINE_HEIGHT_MIN * 100)}
                  max={Math.round(TEXT_LINE_HEIGHT_MAX * 100)}
                  step={5}
                  value={Math.round(params.lineHeight * 100)}
                  scopeKey={scopeKey}
                  onPreview={(v) => onPatchParams({ lineHeight: v / 100 }, { mode: 'preview' })}
                  onCommit={(v) => onPatchParams({ lineHeight: v / 100 }, { mode: 'step' })}
                  onMerge={(v) => onPatchParams({ lineHeight: v / 100 }, { mode: 'merge' })}
                  onCancel={(start) => onCancelSliderPreview({ lineHeight: start / 100 })}
                  onSeal={() => onSeal?.()}
                />
                <NumberInput
                  id={lineHId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={Math.round(params.lineHeight * 100) / 100}
                  min={TEXT_LINE_HEIGHT_MIN}
                  max={TEXT_LINE_HEIGHT_MAX}
                  step={0.1}
                  integer={false}
                  onValue={(v) => onPatchParams({ lineHeight: v }, { mode: 'merge' })}
                  onSeal={onSeal ?? (() => undefined)}
                />
              </div>
            </div>

            <div className={editorStyles.paramRow}>
              <label htmlFor={lsId} className={editorStyles.paramLabel}>
                {t.text.letterSpacing}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={t.text.letterSpacing}
                  min={-40}
                  max={80}
                  step={1}
                  value={Math.max(-40, Math.min(80, Math.round(params.letterSpacing)))}
                  scopeKey={scopeKey}
                  onPreview={(v) => onPatchParams({ letterSpacing: v }, { mode: 'preview' })}
                  onCommit={(v) => onPatchParams({ letterSpacing: v }, { mode: 'step' })}
                  onMerge={(v) => onPatchParams({ letterSpacing: v }, { mode: 'merge' })}
                  onCancel={(start) => onCancelSliderPreview({ letterSpacing: start })}
                  onSeal={() => onSeal?.()}
                />
                <NumberInput
                  id={lsId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={Math.round(params.letterSpacing)}
                  min={TEXT_LETTER_SPACING_MIN}
                  max={TEXT_LETTER_SPACING_MAX}
                  integer={false}
                  onValue={(v) => onPatchParams({ letterSpacing: v }, { mode: 'merge' })}
                  onSeal={onSeal ?? (() => undefined)}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>

            <div className={editorStyles.paramRow}>
              <span className={editorStyles.paramLabel}>{t.text.decoration}</span>
              <div className={styles.textToggleGroup} role="group" aria-label={t.text.decoration}>
                <button
                  type="button"
                  className={editorStyles.capBtn}
                  aria-pressed={params.underline}
                  onClick={() => onPatchParams({ underline: !params.underline }, { mode: 'step' })}
                >
                  {t.text.underline}
                </button>
                <button
                  type="button"
                  className={editorStyles.capBtn}
                  aria-pressed={params.strikethrough}
                  onClick={() =>
                    onPatchParams({ strikethrough: !params.strikethrough }, { mode: 'step' })
                  }
                >
                  {t.text.strikethrough}
                </button>
              </div>
            </div>

            <div className={styles.detailDivider} />

            <div className={styles.textColorBlock}>
              <div className={editorStyles.paramRow}>
                <label htmlFor={strokeWId} className={editorStyles.paramLabel}>
                  {t.text.stroke}
                </label>
                <div className={editorStyles.paramControls}>
                  <Swatch
                    color={{ rgba: strokeColor, index: null }}
                    colorSpace={colorSpace}
                    label={`${t.text.strokeColor} ${toHex(strokeColor)}`}
                    pressed={strokeColorOpen}
                    onClick={() => setStrokeColorOpen((v) => !v)}
                  />
                  <NumberInput
                    id={strokeWId}
                    className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                    value={Math.round(strokeWidth)}
                    min={TEXT_STROKE_WIDTH_MIN}
                    max={TEXT_STROKE_WIDTH_MAX}
                    integer={false}
                    onValue={(w) =>
                      onPatchParams(
                        {
                          stroke: w > 0 ? { color: strokeColor, width: w, join: strokeJoin } : null,
                        },
                        { mode: 'merge' },
                      )
                    }
                    onSeal={onSeal ?? (() => undefined)}
                  />
                  <span className={editorStyles.paramUnit}>px</span>
                </div>
              </div>
              {strokeColorOpen && (
                <ColorPicker
                  color={{ rgba: strokeColor, index: null }}
                  colorSpace={colorSpace}
                  recent={recent}
                  inline
                  label={t.text.strokeColor}
                  onChange={(c) =>
                    onPatchParams(
                      {
                        stroke: {
                          color: [...c.rgba],
                          width: strokeWidth > 0 ? strokeWidth : 2,
                          join: strokeJoin,
                        },
                      },
                      { mode: 'merge' },
                    )
                  }
                  onClose={() => {
                    setStrokeColorOpen(false);
                    onSeal?.();
                  }}
                />
              )}
            </div>

            {strokeWidth > 0 && (
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.text.strokeJoin}</span>
                <Segmented<VectorStrokeJoin>
                  label={t.text.strokeJoin}
                  value={strokeJoin}
                  options={VECTOR_STROKE_JOINS.map((j) => ({
                    value: j,
                    label: t.text.strokeJoins[j],
                  }))}
                  onChange={(join) =>
                    onPatchParams(
                      { stroke: { color: strokeColor, width: strokeWidth, join } },
                      { mode: 'step' },
                    )
                  }
                />
              </div>
            )}

            {showVariations && (
              <>
                <div className={styles.detailDivider} />
                <div className={styles.fontPopHead}>
                  <span className={editorStyles.paramLabel}>{t.text.variations}</span>
                  {params.variations.length > 0 && (
                    <button
                      type="button"
                      className={styles.linkBtn}
                      onClick={() => onPatchParams({ variations: [] }, { mode: 'step' })}
                    >
                      {t.text.variationReset}
                    </button>
                  )}
                </div>
                {COMMON_VARIATION_AXES.map((axis) => {
                  const cur =
                    params.variations.find((v) => v.tag === axis.tag)?.value ?? axis.defaultValue;
                  const shownCur = pendingAxes[axis.tag] ?? cur;
                  return (
                    <div key={axis.tag} className={editorStyles.paramRow}>
                      <span className={editorStyles.paramLabel}>
                        {t.text.variationAxes[axis.tag] ?? axis.tag}
                      </span>
                      <div className={editorStyles.paramControls}>
                        <TextRangeSlider
                          ariaLabel={t.text.variationAxes[axis.tag] ?? axis.tag}
                          min={axis.min}
                          max={axis.max}
                          step={axis.step}
                          value={cur}
                          scopeKey={`${String(scopeKey)}:${axis.tag}`}
                          onPreview={(v) => patchVariationAxis(axis.tag, v, 'preview')}
                          onCommit={(v) => patchVariationAxis(axis.tag, v, 'step')}
                          onMerge={(v) => patchVariationAxis(axis.tag, v, 'merge')}
                          onCancel={(start) => {
                            const rest = params.variations.filter((v) => v.tag !== axis.tag);
                            onCancelSliderPreview({
                              variations: [...rest, { tag: axis.tag, value: start }],
                            });
                          }}
                          onSeal={() => onSeal?.()}
                          onShownChange={(v) =>
                            setPendingAxes((prev) =>
                              prev[axis.tag] === v ? prev : { ...prev, [axis.tag]: v },
                            )
                          }
                        />
                        <span className={editorStyles.paramUnit}>{Math.round(shownCur)}</span>
                      </div>
                    </div>
                  );
                })}
              </>
            )}

            <div className={styles.detailDivider} />
            <div className={styles.fontPopHead}>
              <span className={editorStyles.paramLabel}>{t.text.fallbackFonts}</span>
              <FontPickerPopover
                selectedItemId={null}
                buttonLabel={t.text.fallbackAdd}
                ariaLabel={t.text.fallbackAdd}
                buttonClassName={editorStyles.miniActionBtn}
                disabled={
                  disabled || primaryFontId === null || fallbackEntries.length >= TEXT_MAX_FALLBACKS
                }
                placement="left"
                closeOnSelect
                onPick={handleAddFallback}
              />
            </div>
            {fallbackEntries.length > 0 && (
              <div className={styles.fallbackList}>
                {fallbackEntries.map((entry, idx) => {
                  const f = findLibraryFontById(libraryFonts, entry.itemId);
                  const baseName = f ? libraryFontDisplayName(f) : `#${entry.itemId}`;
                  const name =
                    f && f.faces > 1
                      ? `${baseName} (${t.text.faceChip(String(entry.faceIndex))})`
                      : baseName;
                  return (
                    <span
                      key={`${entry.itemId}:${entry.faceIndex}:${idx}`}
                      className={styles.fallbackChip}
                    >
                      <span>{name}</span>
                      <button
                        type="button"
                        className={styles.fallbackRemoveBtn}
                        aria-label={t.text.fallbackRemove(name)}
                        onClick={() => handleRemoveFallback(idx)}
                      >
                        <CloseIcon size={10} strokeWidth={2.2} />
                      </button>
                    </span>
                  );
                })}
              </div>
            )}
          </div>,
          document.body,
        )}
    </>
  );
}
