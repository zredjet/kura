import {
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';
import { ChevronDownIcon } from '../../../../components/icons/ChevronDownIcon';
import { ChevronRightIcon } from '../../../../components/icons/ChevronRightIcon';
import { CombineAddIcon } from '../../../../components/icons/CombineAddIcon';
import { CombineIntersectIcon } from '../../../../components/icons/CombineIntersectIcon';
import { CombineReplaceIcon } from '../../../../components/icons/CombineReplaceIcon';
import { CombineSubtractIcon } from '../../../../components/icons/CombineSubtractIcon';
import { MaskOverlayIcon } from '../../../../components/icons/MaskOverlayIcon';
import { MinusIcon } from '../../../../components/icons/MinusIcon';
import { PlusIcon } from '../../../../components/icons/PlusIcon';
import { Segmented } from '../../../../components/Segmented/Segmented';
import { Switch } from '../../../../components/Switch/Switch';
import { editor } from '../../../../i18n/ja/editor';
import type { EditSelectionCombineDto } from '../../../../ipc/edit';
import { isImeKey } from '../../../../lib/ime';
import { useEditorStore } from '../../editorStore';
import editorStyles from '../../Editor.module.css';
import opsStyles from '../../OpsPanel.module.css';
import styles from '../ToolCapsule.module.css';
import { maskableAdjustOps, type OpCategory, opName } from '../../opsCatalog';
import { NumberInput } from '../../ParamFields';
import {
  applySelectionAdjust,
  applySelectionCrop,
  applySelectionErase,
  applySelectionFill,
  applySelectionRefine,
  cancelSelectionRefine,
  clearSamPoints,
  clearSelection,
  confirmSamSelection,
  invertSelection,
  previewSelectionRefine,
  runMlInpaint,
  runMlSelect,
  SAM_MAX_POINTS,
  startSelectionMaskTransform,
  startSelectionPixelsTransform,
  toggleMaskOverlay,
  toggleMaskOverlayTone,
  undoSamPoint,
  useImageStore,
} from '../imageStore';
import { BRUSH_MAX, BRUSH_MIN, SELECTION_COMBINE_MODES, useToolStore } from '../toolStore';
import { clampAboveAnchor, NumberField } from './CapsulePrimitives';

const t = editor;

const ADJUST_POP_W = 340;

const ADJUST_POP_H = 300;

const REFINE_POP_W = 284;

const REFINE_POP_H = 252;

/** 選択ブラシ（ブラシで選ぶ）の設定：足す／引く・形・大きさ。 */
export function SelectBrushGroup() {
  const mode = useToolStore((s) => s.selectBrushMode);
  const shape = useToolStore((s) => s.selectBrushShape);
  const size = useToolStore((s) => s.selectBrushSize);
  const tools = useToolStore.getState();
  return (
    <>
      <Segmented
        label={t.selection.brushMode}
        value={mode}
        options={[
          { value: 'add', label: t.selection.brushAdd },
          { value: 'subtract', label: t.selection.brushSubtract },
        ]}
        onChange={tools.setSelectBrushMode}
      />
      <Segmented
        label={t.shape}
        value={shape}
        options={[
          { value: 'square', label: t.square },
          { value: 'circle', label: t.circle },
        ]}
        onChange={tools.setSelectBrushShape}
      />
      <span className={styles.sizeGroup}>
        <button
          type="button"
          className={editorStyles.iconButton}
          aria-label={t.withKey(t.smaller, '[')}
          title={t.withKey(t.smaller, '[')}
          disabled={size <= BRUSH_MIN}
          onClick={() => tools.stepSelectBrushSize(-1)}
        >
          <MinusIcon size={14} strokeWidth={2} />
        </button>
        <NumberField
          label={t.brushSize}
          value={size}
          min={BRUSH_MIN}
          max={BRUSH_MAX}
          onChange={tools.setSelectBrushSize}
        />
        <button
          type="button"
          className={editorStyles.iconButton}
          aria-label={t.withKey(t.larger, ']')}
          title={t.withKey(t.larger, ']')}
          disabled={size >= BRUSH_MAX}
          onClick={() => tools.stepSelectBrushSize(1)}
        >
          <PlusIcon size={14} strokeWidth={2} />
        </button>
      </span>
    </>
  );
}

const COMBINE_ICONS: Record<EditSelectionCombineDto, ReactNode> = {
  replace: <CombineReplaceIcon size={14} />,
  add: <CombineAddIcon size={14} />,
  subtract: <CombineSubtractIcon size={14} />,
  intersect: <CombineIntersectIcon size={14} />,
};

/** 選択範囲の組み合わせ 4 択アイコンセグメント（新規｜足す｜引く｜重なり）。 */
export function SelectionCombineGroup() {
  const mode = useToolStore((s) => s.selectionCombine);
  const setMode = useToolStore((s) => s.setSelectionCombine);
  return (
    <div className={editorStyles.iconSeg} role="group" aria-label={t.selection.combineLabel}>
      {SELECTION_COMBINE_MODES.map((id) => {
        const label = t.selection.combine[id];
        return (
          <button
            key={id}
            type="button"
            className={editorStyles.iconSegBtn}
            aria-label={label}
            title={label}
            aria-pressed={mode === id}
            onClick={() => setMode(id)}
          >
            {COMBINE_ICONS[id]}
          </button>
        );
      })}
    </div>
  );
}

/** オーバーレイの色調切替ボタン（半透明赤 `--mask-overlay` ⇔ 無彩色暗幕 `--mask-overlay-scrim`）。 */
export function MaskOverlayToneButton() {
  const tone = useImageStore((s) => s.maskOverlayTone);
  const toneLabel = tone === 'red' ? t.selection.overlayToneToScrim : t.selection.overlayToneToRed;
  return (
    <button
      type="button"
      className={styles.overlayToneBtn}
      aria-pressed={tone === 'scrim'}
      aria-label={toneLabel}
      title={toneLabel}
      onClick={toggleMaskOverlayTone}
    >
      <span className={styles.overlayToneDot} data-tone={tone} aria-hidden="true" />
    </button>
  );
}

/** オーバーレイ表示（Q）トグルボタンと色調切替（半透明赤 `--mask-overlay` ⇔ 無彩色暗幕 `--mask-overlay-scrim`）。 */
export function MaskOverlayToggle() {
  const on = useImageStore((s) => s.maskOverlay);
  return (
    <span className={styles.overlayGroup}>
      <button
        type="button"
        className={editorStyles.capBtn}
        aria-pressed={on}
        aria-label={t.selection.overlayLabel}
        title={t.selection.overlayLabel}
        onClick={toggleMaskOverlay}
        onContextMenu={(e) => {
          e.preventDefault();
          toggleMaskOverlayTone();
        }}
      >
        <MaskOverlayIcon size={14} />
        <span>{t.selection.overlay}</span>
        <span className={editorStyles.capKbd} aria-hidden="true">
          {t.selection.overlayKey}
        </span>
      </button>
      <MaskOverlayToneButton />
    </span>
  );
}

/** 選択アクションバーの［調整・効果 ▾］ポップオーバー（同サイズ 1 入力の調整・効果のみ）。 */
function SelectionAdjustPopover({ disabled = false }: { disabled?: boolean }) {
  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && open) setOpen(false);
  }
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const groups = useMemo(() => maskableAdjustOps(), []);
  const [activeCat, setActiveCat] = useState<OpCategory | null>(null);
  const effectiveCat =
    activeCat && groups.some((g) => g.category === activeCat)
      ? activeCat
      : (groups[0]?.category ?? null);
  const activeGroup = groups.find((g) => g.category === effectiveCat) ?? groups[0] ?? null;

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), ADJUST_POP_W, ADJUST_POP_H));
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
      if (btnRef.current) {
        setPos(
          clampAboveAnchor(btnRef.current.getBoundingClientRect(), ADJUST_POP_W, ADJUST_POP_H),
        );
      }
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
        className={`${editorStyles.capBtn} ${editorStyles.capBtnAccent}`}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={disabled}
        title={t.selection.applyAdjustTitle}
        onClick={() => !disabled && setOpen((v) => !v)}
      >
        <span>{t.selection.applyAdjust}</span>
        <ChevronDownIcon size={12} strokeWidth={2.2} />
      </button>
      {open &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={opsStyles.addOpPopover}
            data-popover="true"
            role="dialog"
            aria-label={t.selection.applyAdjustMenu}
            style={{ left: pos.left, top: pos.top }}
          >
            <div
              className={opsStyles.addOpCats}
              role="tablist"
              aria-label={t.selection.applyAdjustMenu}
            >
              {groups.map((g) => (
                <button
                  key={g.category}
                  type="button"
                  role="tab"
                  aria-selected={g.category === effectiveCat}
                  className={opsStyles.addOpCatBtn}
                  onMouseEnter={() => setActiveCat(g.category)}
                  onClick={() => setActiveCat(g.category)}
                >
                  <span className={opsStyles.addOpCatLabel}>{t.opCategories[g.category]}</span>
                  <ChevronRightIcon size={12} strokeWidth={2} />
                </button>
              ))}
            </div>
            <div
              className={opsStyles.addOpItems}
              role="menu"
              aria-label={t.selection.applyAdjustMenu}
            >
              {activeGroup?.ops.map((op) => (
                <button
                  key={op.id}
                  type="button"
                  role="menuitem"
                  className={opsStyles.addOpItemBtn}
                  onClick={() => {
                    applySelectionAdjust(op.id);
                    setOpen(false);
                  }}
                >
                  <span className={opsStyles.addOpItemLabel}>{opName(op.id)}</span>
                </button>
              ))}
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}

/** 選択アクションバーの［整える ▾］ポップオーバー（境界のぼかし 0..250・広げる／狭める -100..100 のライブプレビュー）。 */
function SelectionRefinePopover({ disabled = false }: { disabled?: boolean }) {
  const refine = useImageStore((s) => s.selection?.refine);
  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && open) setOpen(false);
  }
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const [feather, setFeather] = useState(0);
  const [morph, setMorph] = useState(0);
  const [invert, setInvert] = useState(false);
  const previewedRef = useRef(false);
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const featherId = useId();
  const morphId = useId();

  const closeAndCancel = useCallback((restoreFocus: boolean) => {
    setOpen(false);
    if (previewedRef.current) {
      previewedRef.current = false;
      void cancelSelectionRefine();
    }
    if (restoreFocus) btnRef.current?.focus();
  }, []);

  const openPopover = () => {
    setFeather(refine?.feather ?? 0);
    setMorph(refine?.morph ?? 0);
    setInvert(refine?.invert ?? false);
    previewedRef.current = false;
    setOpen(true);
  };

  useEffect(() => {
    if (disabled) previewedRef.current = false;
  }, [disabled]);

  useEffect(
    () => () => {
      if (previewedRef.current) {
        previewedRef.current = false;
        if (useImageStore.getState().selection?.provisional) {
          void cancelSelectionRefine();
        }
      }
    },
    [],
  );

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampAboveAnchor(btnRef.current.getBoundingClientRect(), REFINE_POP_W, REFINE_POP_H));
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      closeAndCancel(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeKey(e)) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeAndCancel(true);
      }
    };
    const onResize = () => {
      if (btnRef.current) {
        setPos(
          clampAboveAnchor(btnRef.current.getBoundingClientRect(), REFINE_POP_W, REFINE_POP_H),
        );
      }
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [open, closeAndCancel]);

  const updatePreview = (nextMorph: number, nextFeather: number, nextInvert = invert) => {
    setMorph(nextMorph);
    setFeather(nextFeather);
    setInvert(nextInvert);
    previewedRef.current = true;
    void previewSelectionRefine(nextMorph, nextFeather, nextInvert);
  };

  const commit = () => {
    previewedRef.current = false;
    setOpen(false);
    void applySelectionRefine(morph, feather, invert);
    btnRef.current?.focus();
  };

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={editorStyles.capBtn}
        aria-haspopup="dialog"
        aria-expanded={open}
        disabled={disabled}
        title={t.selection.refineTitle}
        onClick={() => !disabled && (open ? closeAndCancel(false) : openPopover())}
      >
        <span>{t.selection.refine}</span>
        <ChevronDownIcon size={12} strokeWidth={2.2} />
      </button>
      {open &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={styles.refinePopover}
            data-popover="true"
            role="dialog"
            aria-label={t.selection.refineTitle}
            style={{ left: pos.left, top: pos.top }}
          >
            <h3 className={editorStyles.popTitle}>{t.selection.refineTitle}</h3>
            <div className={editorStyles.paramRow}>
              <label htmlFor={featherId} className={editorStyles.paramLabel}>
                {t.selection.refineFeather}
              </label>
              <div className={editorStyles.paramControls}>
                <input
                  type="range"
                  className={editorStyles.paramSlider}
                  aria-label={t.selection.refineFeather}
                  min={0}
                  max={250}
                  step={1}
                  value={feather}
                  onChange={(e) => {
                    const v = Number(e.target.value);
                    if (Number.isFinite(v)) updatePreview(morph, Math.min(250, Math.max(0, v)));
                  }}
                />
                <NumberInput
                  id={featherId}
                  value={feather}
                  min={0}
                  max={250}
                  step={0.5}
                  integer={false}
                  onValue={(v) => updatePreview(morph, v)}
                  onSeal={() => undefined}
                />
                <span className={editorStyles.paramUnit}>{t.units.px}</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={morphId} className={editorStyles.paramLabel}>
                {t.selection.refineMorph}
              </label>
              <div className={editorStyles.paramControls}>
                <input
                  type="range"
                  className={editorStyles.paramSlider}
                  aria-label={t.selection.refineMorph}
                  min={-100}
                  max={100}
                  step={1}
                  value={morph}
                  onChange={(e) => {
                    const v = Number(e.target.value);
                    if (Number.isFinite(v)) {
                      updatePreview(Math.min(100, Math.max(-100, Math.round(v))), feather);
                    }
                  }}
                />
                <NumberInput
                  id={morphId}
                  value={morph}
                  min={-100}
                  max={100}
                  step={1}
                  integer
                  onValue={(v) => updatePreview(v, feather)}
                  onSeal={() => undefined}
                />
                <span className={editorStyles.paramUnit}>{t.units.px}</span>
              </div>
            </div>
            <label className={editorStyles.refineSwitchRow}>
              <span>{t.selection.refineInvert}</span>
              <Switch
                checked={invert}
                aria-label={t.selection.refineInvert}
                onChange={(checked) => updatePreview(morph, feather, checked)}
              />
            </label>
            <div className={styles.refineTransformRow}>
              <button
                type="button"
                className={editorStyles.smallBtn}
                title={t.selection.refineTransformMaskTitle}
                onClick={() => {
                  closeAndCancel(false);
                  startSelectionMaskTransform('free');
                }}
              >
                {t.selection.refineTransformMask}
              </button>
            </div>
            <div className={styles.refineFooter}>
              <button
                type="button"
                className={editorStyles.resetBtn}
                onClick={() => updatePreview(0, 0, false)}
              >
                {t.selection.refineReset}
              </button>
              <span className={styles.refineFooterActions}>
                <button
                  type="button"
                  className={editorStyles.capBtn}
                  onClick={() => closeAndCancel(true)}
                >
                  {t.selection.refineCancel}
                </button>
                <button
                  type="button"
                  className={`${editorStyles.capBtn} ${editorStyles.capBtnPrimary}`}
                  onClick={commit}
                >
                  {t.selection.refineApply}
                </button>
              </span>
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}

/** 案 2A 上段：選択範囲がある間だけ出すアクションバー（1280pt `nowrap`）。 */
export function SelectionActionRow({ disabled = false }: { disabled?: boolean }) {
  const isRecipeMode = useEditorStore((s) => s.recipe !== null);
  const inpaintDisabled = disabled || isRecipeMode;
  return (
    <div
      className={`${editorStyles.capsuleRow} ${editorStyles.actionRow}`}
      role="group"
      aria-label={t.selection.actionsLabel}
    >
      <SelectionAdjustPopover disabled={disabled} />
      <button
        type="button"
        className={editorStyles.capBtn}
        data-ml-inpaint-action="true"
        disabled={inpaintDisabled}
        title={isRecipeMode ? t.ml.inpaintDisabledRecipeMode : t.ml.inpaintTitle}
        onClick={() => {
          if (!inpaintDisabled) void runMlInpaint();
        }}
      >
        {t.ml.inpaintBtn}
      </button>
      <button
        type="button"
        className={editorStyles.capBtn}
        disabled={disabled}
        title={t.selection.applyFillTitle}
        onClick={() => {
          applySelectionFill();
        }}
      >
        {t.selection.applyFill}
      </button>
      <button
        type="button"
        className={editorStyles.capBtn}
        disabled={disabled}
        title={t.selection.applyEraseTitle}
        onClick={() => {
          applySelectionErase();
        }}
      >
        {t.selection.applyErase}
      </button>
      <button
        type="button"
        className={editorStyles.capBtn}
        disabled={disabled}
        title={t.selection.applyCropTitle}
        onClick={() => {
          applySelectionCrop();
        }}
      >
        {t.selection.applyCrop}
      </button>
      <button
        type="button"
        className={editorStyles.capBtn}
        disabled={disabled}
        title={t.selection.applyTransformTitle}
        onClick={() => {
          startSelectionPixelsTransform();
        }}
      >
        {t.selection.applyTransform}
      </button>
      <span className={styles.capDivider} aria-hidden="true" />
      <SelectionRefinePopover disabled={disabled} />
      <button
        type="button"
        className={editorStyles.capBtn}
        disabled={disabled}
        aria-label={t.selection.invertLabel}
        title={t.selection.invertLabel}
        onClick={invertSelection}
      >
        {t.selection.invert}
      </button>
      <button
        type="button"
        className={editorStyles.capBtn}
        disabled={disabled}
        aria-label={t.selection.clearLabel}
        title={t.selection.clearLabel}
        onClick={clearSelection}
      >
        {t.selection.clear}
      </button>
    </div>
  );
}

/** 被写体・人物選択（M26 段 4）の下部カプセル設定：組み合わせ 4 択＋［被写体を選択］＋［人物を選択］。 */
export function SelectSubjectGroup({ disabled }: { disabled: boolean }) {
  const combineFromClick = (e: {
    shiftKey: boolean;
    altKey: boolean;
  }): EditSelectionCombineDto | undefined => {
    if (e.shiftKey && e.altKey) return 'intersect';
    if (e.shiftKey) return 'add';
    if (e.altKey) return 'subtract';
    return undefined;
  };
  return (
    <>
      <SelectionCombineGroup />
      <span className={styles.capDivider} aria-hidden="true" />
      <button
        type="button"
        className={`${editorStyles.capBtn} ${editorStyles.capBtnPrimary}`}
        data-ml-select-subject="true"
        disabled={disabled}
        onClick={(e) => {
          void runMlSelect('vision.foreground/1', combineFromClick(e));
        }}
      >
        {t.ml.selectSubjectBtn}
      </button>
      <button
        type="button"
        className={editorStyles.capBtn}
        data-ml-select-person="true"
        disabled={disabled}
        onClick={(e) => {
          void runMlSelect('vision.person/1', combineFromClick(e));
        }}
      >
        {t.ml.selectPersonBtn}
      </button>
      <button
        type="button"
        className={editorStyles.capBtn}
        data-ml-select-birefnet="true"
        disabled={disabled}
        onClick={(e) => {
          void runMlSelect('coreml.birefnet/1', combineFromClick(e));
        }}
      >
        {t.ml.selectBiRefNetBtn}
      </button>
    </>
  );
}

/** AI クリック選択（SAM 2.1 tiny。M32b-3）の下部カプセル設定：組み合わせ 4 択・点数・案内・1点戻す・点をクリア・確定。 */
export function SelectSamGroup({ disabled }: { disabled: boolean }) {
  const samPoints = useImageStore((s) => s.samPoints);
  const count = samPoints.length;
  const posCount = samPoints.filter((p) => p.positive).length;
  const negCount = count - posCount;
  const atLimit = count >= SAM_MAX_POINTS;
  return (
    <>
      <SelectionCombineGroup />
      <span className={styles.capDivider} aria-hidden="true" />
      <span className={styles.samCount} data-sam-count="true">
        {t.ml.samCount(String(count), String(SAM_MAX_POINTS), String(posCount), String(negCount))}
      </span>
      <span className={styles.hint} data-sam-hint="true">
        {atLimit ? t.ml.samMaxPointsHint : t.ml.samHint}
      </span>
      <span className={styles.capDivider} aria-hidden="true" />
      <button
        type="button"
        className={editorStyles.capBtn}
        data-sam-undo="true"
        disabled={disabled || count === 0}
        onClick={() => {
          void undoSamPoint();
        }}
      >
        {t.ml.samUndoPoint}
      </button>
      <button
        type="button"
        className={editorStyles.capBtn}
        data-sam-clear="true"
        disabled={disabled || count === 0}
        onClick={() => {
          clearSamPoints();
        }}
      >
        {t.ml.samClearPoints}
      </button>
      <button
        type="button"
        className={`${editorStyles.capBtn} ${editorStyles.capBtnPrimary}`}
        data-sam-confirm="true"
        disabled={disabled}
        onClick={() => {
          confirmSamSelection();
        }}
      >
        {t.ml.samConfirm}
      </button>
    </>
  );
}
