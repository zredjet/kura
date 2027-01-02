import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { editor } from '../../../i18n/ja/editor';
import type { EditColorSpaceDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './VectorTextPanes.module.css';
import { NumberInput } from '../ParamFields';
import { cancelParamDrag } from '../paramSend';
import { toHex } from './color';
import { ColorPicker, Swatch } from './ColorPicker';
import {
  DEFAULT_VECTOR_STROKE,
  formatDashInput,
  parseDashInput,
  SHAPE_ARROW_HEAD_MAX,
  SHAPE_ARROW_HEAD_MIN,
  SHAPE_DASH_OFFSET_MAX,
  SHAPE_MITER_LIMIT_MAX,
  SHAPE_MITER_LIMIT_MIN,
  SHAPE_POLY_SIDES_MAX,
  SHAPE_POLY_SIDES_MIN,
  SHAPE_ROTATION_DEG_MAX,
  SHAPE_STAR_RATIO_MAX,
  SHAPE_STAR_RATIO_MIN,
  type ShapeRenderParams,
  STROKE_ALIGNS,
  STROKE_CAPS,
  type StrokeAlign,
  type StrokeCap,
} from './shapeParams';
import {
  defaultVectorGradientStops,
  primaryFillColor,
  VECTOR_FILL_KINDS,
  VECTOR_STROKE_JOINS,
  type VectorFillKind,
  type VectorFillParams,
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

export interface ShapeDetailPopoverProps {
  params: ShapeRenderParams;
  colorSpace: EditColorSpaceDto;
  disabled?: boolean;
  canConvertToPath: boolean;
  scopeKey: number | string;
  onPatchParams: (
    patch: Partial<ShapeRenderParams>,
    mode?: 'preview' | 'merge' | 'step',
  ) => number | null;
  onCancelSliderPreview: (restorePatch: Partial<ShapeRenderParams>) => void;
  onConvertToPath: () => void;
  onSeal?: () => void;
}

/**
 * 図形ツール（`U` / `⇧U`）の下部カプセル `［詳細 ▾］` ポップオーバー（M25 段 6）。
 *
 * 角丸／辺数／星内径／回転／矢印先端・グラデーション塗り（`inline` ColorPicker）・
 * 線配置（中央／内側／外側）・先端／角／マイター・破線・`［ベクターパスに変換］` を収容し、
 * `bottom` 基準配置＋`maxHeight` 動的クランプで `1280×800` / `960×600` とも非被覆・非クリップを保証する。
 */
export function ShapeDetailPopover({
  params,
  colorSpace,
  disabled = false,
  canConvertToPath,
  scopeKey,
  onPatchParams,
  onCancelSliderPreview,
  onConvertToPath,
  onSeal,
}: ShapeDetailPopoverProps) {
  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  const [gradPicker, setGradPicker] = useState<'start' | 'end' | null>(null);
  const [dashText, setDashText] = useState(() => formatDashInput(params.stroke?.dash ?? []));
  const [syncedDash, setSyncedDash] = useState(() => formatDashInput(params.stroke?.dash ?? []));
  const [pos, setPos] = useState<{ left: number; bottom: number; maxHeight: number }>({
    left: EDGE_GAP,
    bottom: EDGE_GAP,
    maxHeight: DETAIL_POP_EST_H,
  });

  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && (open || gradPicker !== null)) {
      setOpen(false);
      setGradPicker(null);
    }
  }

  const propDashStr = formatDashInput(params.stroke?.dash ?? []);
  if (propDashStr !== syncedDash) {
    setSyncedDash(propDashStr);
    setDashText(propDashStr);
  }

  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const radiusId = useId();
  const sidesId = useId();
  const innerId = useId();
  const rotId = useId();
  const headLenId = useId();
  const headWId = useId();
  const miterId = useId();
  const dashId = useId();
  const dashOffId = useId();

  const recent = useToolStore((s) => s.recent);
  const stroke = params.stroke;
  const strokeEnabled = stroke !== null && stroke.width > 0;
  const dashFlushRef = useRef<{
    dashText: string;
    propDashStr: string;
    strokeEnabled: boolean;
    stroke: ShapeRenderParams['stroke'];
    onPatchParams: ShapeDetailPopoverProps['onPatchParams'];
  }>({
    dashText,
    propDashStr,
    strokeEnabled,
    stroke,
    onPatchParams,
  });

  useLayoutEffect(() => {
    dashFlushRef.current = { dashText, propDashStr, strokeEnabled, stroke, onPatchParams };
  });

  const closePopover = useCallback(
    (restoreFocus: boolean) => {
      const cur = dashFlushRef.current;
      if (cur.strokeEnabled) {
        const parsed = parseDashInput(cur.dashText);
        const norm = formatDashInput(parsed);
        if (norm !== cur.propDashStr) {
          const base = cur.stroke ?? { ...DEFAULT_VECTOR_STROKE };
          cur.onPatchParams({ stroke: { ...base, dash: parsed } }, 'step');
          setDashText(norm);
          setSyncedDash(norm);
        }
      }
      setOpen(false);
      setGradPicker(null);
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
      if (target instanceof Element && target.closest('[data-popover]') !== null) return;
      closePopover(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeKey(e)) return;
      if (e.key === 'Escape') {
        if (cancelParamDrag()) {
          e.preventDefault();
          e.stopPropagation();
          return;
        }
        if (popRef.current?.querySelector('[data-sheet]') !== null) return;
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

  const setFillKind = (kind: VectorFillKind) => {
    const baseColor = primaryFillColor(params.fill);
    let nextFill: VectorFillParams;
    if (kind === 'none') {
      nextFill = { kind: 'none' };
    } else if (kind === 'solid') {
      nextFill = { kind: 'solid', color: baseColor };
    } else if (kind === 'linearGradient') {
      const stops =
        params.fill.kind === 'linearGradient' || params.fill.kind === 'radialGradient'
          ? params.fill.stops
          : defaultVectorGradientStops(baseColor);
      nextFill = { kind: 'linearGradient', start: [0, 0], end: [1, 1], stops };
    } else {
      const stops =
        params.fill.kind === 'linearGradient' || params.fill.kind === 'radialGradient'
          ? params.fill.stops
          : defaultVectorGradientStops(baseColor);
      nextFill = { kind: 'radialGradient', center: [0.5, 0.5], edge: [1, 0.5], stops };
    }
    setGradPicker(null);
    onPatchParams({ fill: nextFill }, 'step');
  };

  const updateGradientStop = (which: 'start' | 'end', rgba: [number, number, number, number]) => {
    if (params.fill.kind !== 'linearGradient' && params.fill.kind !== 'radialGradient') return;
    const stops = params.fill.stops.map((s) => ({
      offset: s.offset,
      color: [...s.color] as [number, number, number, number],
    }));
    if (stops.length < 2) return;
    if (which === 'start') stops[0]!.color = [...rgba];
    else stops[stops.length - 1]!.color = [...rgba];
    onPatchParams({ fill: { ...params.fill, stops } }, 'merge');
  };

  const patchStroke = (
    patch: Partial<NonNullable<ShapeRenderParams['stroke']>>,
    mode: 'preview' | 'merge' | 'step' = 'step',
  ) => {
    const base = stroke ?? { ...DEFAULT_VECTOR_STROKE };
    onPatchParams({ stroke: { ...base, ...patch } }, mode);
  };

  const shape = params.shape;
  const maxCornerR =
    shape.kind === 'roundedRect'
      ? Math.max(0, Math.floor(Math.min(shape.width, shape.height) / 2))
      : 120;

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={editorStyles.capBtn}
        aria-haspopup="dialog"
        aria-expanded={effectiveOpen}
        disabled={disabled}
        onClick={() => (effectiveOpen ? closePopover(false) : setOpen(true))}
      >
        <span>{t.vectorShape.detailButton}</span>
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
            aria-label={t.vectorShape.detailTitle}
            style={{
              left: pos.left,
              bottom: pos.bottom,
              width: DETAIL_POP_W,
              maxHeight: pos.maxHeight,
            }}
            onPointerDown={(e) => e.stopPropagation()}
          >
            <div className={styles.fontPopHead}>
              <span className={styles.fontPopTitle}>{t.vectorShape.detailTitle}</span>
              <button
                type="button"
                className={editorStyles.iconBtnSm}
                aria-label={t.vectorShape.closeDetail}
                onClick={() => closePopover(true)}
              >
                <CloseIcon size={13} strokeWidth={2} />
              </button>
            </div>

            {shape.kind === 'roundedRect' && (
              <div className={editorStyles.paramRow}>
                <label htmlFor={radiusId} className={editorStyles.paramLabel}>
                  {t.vectorShape.cornerRadius}
                </label>
                <div className={editorStyles.paramControls}>
                  <TextRangeSlider
                    ariaLabel={t.vectorShape.cornerRadius}
                    min={0}
                    max={Math.max(1, maxCornerR)}
                    step={1}
                    value={Math.min(maxCornerR, Math.round(shape.radius))}
                    scopeKey={`${String(scopeKey)}:radius`}
                    onPreview={(v) => onPatchParams({ shape: { ...shape, radius: v } }, 'preview')}
                    onCommit={(v) => onPatchParams({ shape: { ...shape, radius: v } }, 'step')}
                    onMerge={(v) => onPatchParams({ shape: { ...shape, radius: v } }, 'merge')}
                    onCancel={(startVal) =>
                      onCancelSliderPreview({ shape: { ...shape, radius: startVal } })
                    }
                    onSeal={() => onSeal?.()}
                  />
                  <NumberInput
                    id={radiusId}
                    className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                    value={Math.round(shape.radius)}
                    min={0}
                    max={Math.max(0, maxCornerR)}
                    integer
                    onValue={(v) => onPatchParams({ shape: { ...shape, radius: v } }, 'merge')}
                    onSeal={onSeal ?? (() => undefined)}
                  />
                  <span className={editorStyles.paramUnit}>px</span>
                </div>
              </div>
            )}

            {shape.kind === 'polygon' && (
              <>
                <div className={editorStyles.paramRow}>
                  <label htmlFor={sidesId} className={editorStyles.paramLabel}>
                    {t.vectorShape.sides}
                  </label>
                  <div className={editorStyles.paramControls}>
                    <TextRangeSlider
                      ariaLabel={t.vectorShape.sides}
                      min={SHAPE_POLY_SIDES_MIN}
                      max={24}
                      step={1}
                      value={Math.min(24, shape.sides)}
                      scopeKey={`${String(scopeKey)}:sides`}
                      onPreview={(v) => onPatchParams({ shape: { ...shape, sides: v } }, 'preview')}
                      onCommit={(v) => onPatchParams({ shape: { ...shape, sides: v } }, 'step')}
                      onMerge={(v) => onPatchParams({ shape: { ...shape, sides: v } }, 'merge')}
                      onCancel={(startVal) =>
                        onCancelSliderPreview({ shape: { ...shape, sides: startVal } })
                      }
                      onSeal={() => onSeal?.()}
                    />
                    <NumberInput
                      id={sidesId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={shape.sides}
                      min={SHAPE_POLY_SIDES_MIN}
                      max={SHAPE_POLY_SIDES_MAX}
                      integer
                      onValue={(v) => onPatchParams({ shape: { ...shape, sides: v } }, 'merge')}
                      onSeal={onSeal ?? (() => undefined)}
                    />
                  </div>
                </div>
                <div className={editorStyles.paramRow}>
                  <label htmlFor={rotId} className={editorStyles.paramLabel}>
                    {t.vectorShape.rotationDeg}
                  </label>
                  <div className={editorStyles.paramControls}>
                    <TextRangeSlider
                      ariaLabel={t.vectorShape.rotationDeg}
                      min={-180}
                      max={180}
                      step={1}
                      value={Math.max(-180, Math.min(180, Math.round(shape.rotationDeg)))}
                      scopeKey={`${String(scopeKey)}:rot`}
                      onPreview={(v) =>
                        onPatchParams({ shape: { ...shape, rotationDeg: v } }, 'preview')
                      }
                      onCommit={(v) =>
                        onPatchParams({ shape: { ...shape, rotationDeg: v } }, 'step')
                      }
                      onMerge={(v) =>
                        onPatchParams({ shape: { ...shape, rotationDeg: v } }, 'merge')
                      }
                      onCancel={(startVal) =>
                        onCancelSliderPreview({ shape: { ...shape, rotationDeg: startVal } })
                      }
                      onSeal={() => onSeal?.()}
                    />
                    <NumberInput
                      id={rotId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={Math.round(shape.rotationDeg)}
                      min={-SHAPE_ROTATION_DEG_MAX}
                      max={SHAPE_ROTATION_DEG_MAX}
                      integer={false}
                      onValue={(v) =>
                        onPatchParams({ shape: { ...shape, rotationDeg: v } }, 'merge')
                      }
                      onSeal={onSeal ?? (() => undefined)}
                    />
                    <span className={editorStyles.paramUnit}>°</span>
                  </div>
                </div>
              </>
            )}

            {shape.kind === 'star' && (
              <>
                <div className={editorStyles.paramRow}>
                  <label htmlFor={sidesId} className={editorStyles.paramLabel}>
                    {t.vectorShape.points}
                  </label>
                  <div className={editorStyles.paramControls}>
                    <TextRangeSlider
                      ariaLabel={t.vectorShape.points}
                      min={SHAPE_POLY_SIDES_MIN}
                      max={24}
                      step={1}
                      value={Math.min(24, shape.points)}
                      scopeKey={`${String(scopeKey)}:points`}
                      onPreview={(v) =>
                        onPatchParams({ shape: { ...shape, points: v } }, 'preview')
                      }
                      onCommit={(v) => onPatchParams({ shape: { ...shape, points: v } }, 'step')}
                      onMerge={(v) => onPatchParams({ shape: { ...shape, points: v } }, 'merge')}
                      onCancel={(startVal) =>
                        onCancelSliderPreview({ shape: { ...shape, points: startVal } })
                      }
                      onSeal={() => onSeal?.()}
                    />
                    <NumberInput
                      id={sidesId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={shape.points}
                      min={SHAPE_POLY_SIDES_MIN}
                      max={SHAPE_POLY_SIDES_MAX}
                      integer
                      onValue={(v) => onPatchParams({ shape: { ...shape, points: v } }, 'merge')}
                      onSeal={onSeal ?? (() => undefined)}
                    />
                  </div>
                </div>
                <div className={editorStyles.paramRow}>
                  <label htmlFor={innerId} className={editorStyles.paramLabel}>
                    {t.vectorShape.innerRatio}
                  </label>
                  <div className={editorStyles.paramControls}>
                    <TextRangeSlider
                      ariaLabel={t.vectorShape.innerRatio}
                      min={Math.round(SHAPE_STAR_RATIO_MIN * 100)}
                      max={Math.round(SHAPE_STAR_RATIO_MAX * 100)}
                      step={1}
                      value={Math.round(shape.innerRatio * 100)}
                      scopeKey={`${String(scopeKey)}:innerRatio`}
                      onPreview={(v) =>
                        onPatchParams({ shape: { ...shape, innerRatio: v / 100 } }, 'preview')
                      }
                      onCommit={(v) =>
                        onPatchParams({ shape: { ...shape, innerRatio: v / 100 } }, 'step')
                      }
                      onMerge={(v) =>
                        onPatchParams({ shape: { ...shape, innerRatio: v / 100 } }, 'merge')
                      }
                      onCancel={(startVal) =>
                        onCancelSliderPreview({ shape: { ...shape, innerRatio: startVal / 100 } })
                      }
                      onSeal={() => onSeal?.()}
                    />
                    <NumberInput
                      id={innerId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={Math.round(shape.innerRatio * 100)}
                      min={Math.round(SHAPE_STAR_RATIO_MIN * 100)}
                      max={Math.round(SHAPE_STAR_RATIO_MAX * 100)}
                      integer
                      onValue={(v) =>
                        onPatchParams({ shape: { ...shape, innerRatio: v / 100 } }, 'merge')
                      }
                      onSeal={onSeal ?? (() => undefined)}
                    />
                    <span className={editorStyles.paramUnit}>%</span>
                  </div>
                </div>
                <div className={editorStyles.paramRow}>
                  <label htmlFor={rotId} className={editorStyles.paramLabel}>
                    {t.vectorShape.rotationDeg}
                  </label>
                  <div className={editorStyles.paramControls}>
                    <TextRangeSlider
                      ariaLabel={t.vectorShape.rotationDeg}
                      min={-180}
                      max={180}
                      step={1}
                      value={Math.max(-180, Math.min(180, Math.round(shape.rotationDeg)))}
                      scopeKey={`${String(scopeKey)}:starRot`}
                      onPreview={(v) =>
                        onPatchParams({ shape: { ...shape, rotationDeg: v } }, 'preview')
                      }
                      onCommit={(v) =>
                        onPatchParams({ shape: { ...shape, rotationDeg: v } }, 'step')
                      }
                      onMerge={(v) =>
                        onPatchParams({ shape: { ...shape, rotationDeg: v } }, 'merge')
                      }
                      onCancel={(startVal) =>
                        onCancelSliderPreview({ shape: { ...shape, rotationDeg: startVal } })
                      }
                      onSeal={() => onSeal?.()}
                    />
                    <NumberInput
                      id={rotId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={Math.round(shape.rotationDeg)}
                      min={-SHAPE_ROTATION_DEG_MAX}
                      max={SHAPE_ROTATION_DEG_MAX}
                      integer={false}
                      onValue={(v) =>
                        onPatchParams({ shape: { ...shape, rotationDeg: v } }, 'merge')
                      }
                      onSeal={onSeal ?? (() => undefined)}
                    />
                    <span className={editorStyles.paramUnit}>°</span>
                  </div>
                </div>
              </>
            )}

            {shape.kind === 'arrow' && (
              <>
                <div className={editorStyles.paramRow}>
                  <label htmlFor={headLenId} className={editorStyles.paramLabel}>
                    {t.vectorShape.headLength}
                  </label>
                  <div className={editorStyles.paramControls}>
                    <NumberInput
                      id={headLenId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={Math.round(shape.headLength)}
                      min={SHAPE_ARROW_HEAD_MIN}
                      max={SHAPE_ARROW_HEAD_MAX}
                      integer={false}
                      onValue={(v) =>
                        onPatchParams({ shape: { ...shape, headLength: v } }, 'merge')
                      }
                      onSeal={onSeal ?? (() => undefined)}
                    />
                    <span className={editorStyles.paramUnit}>px</span>
                  </div>
                </div>
                <div className={editorStyles.paramRow}>
                  <label htmlFor={headWId} className={editorStyles.paramLabel}>
                    {t.vectorShape.headWidth}
                  </label>
                  <div className={editorStyles.paramControls}>
                    <NumberInput
                      id={headWId}
                      className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                      value={Math.round(shape.headWidth)}
                      min={SHAPE_ARROW_HEAD_MIN}
                      max={SHAPE_ARROW_HEAD_MAX}
                      integer={false}
                      onValue={(v) => onPatchParams({ shape: { ...shape, headWidth: v } }, 'merge')}
                      onSeal={onSeal ?? (() => undefined)}
                    />
                    <span className={editorStyles.paramUnit}>px</span>
                  </div>
                </div>
                <div className={editorStyles.paramRow}>
                  <span className={editorStyles.paramLabel}>{t.vectorShape.startHead}</span>
                  <Switch
                    checked={shape.startHead}
                    aria-label={t.vectorShape.startHead}
                    onChange={(v) => onPatchParams({ shape: { ...shape, startHead: v } }, 'step')}
                  />
                </div>
                <div className={editorStyles.paramRow}>
                  <span className={editorStyles.paramLabel}>{t.vectorShape.endHead}</span>
                  <Switch
                    checked={shape.endHead}
                    aria-label={t.vectorShape.endHead}
                    onChange={(v) => onPatchParams({ shape: { ...shape, endHead: v } }, 'step')}
                  />
                </div>
              </>
            )}

            {shape.kind !== 'line' && (
              <>
                <div className={styles.detailDivider} />
                <div className={editorStyles.paramRow}>
                  <span className={editorStyles.paramLabel}>{t.vectorShape.fillLabel}</span>
                  <select
                    className={editorStyles.capSelect}
                    aria-label={t.vectorShape.fillLabel}
                    value={params.fill.kind}
                    onChange={(e) => setFillKind(e.target.value as VectorFillKind)}
                  >
                    {VECTOR_FILL_KINDS.map((k) => (
                      <option key={k} value={k}>
                        {t.text.fillKinds[k]}
                      </option>
                    ))}
                  </select>
                </div>
                {(params.fill.kind === 'linearGradient' ||
                  params.fill.kind === 'radialGradient') && (
                  <div className={styles.textColorBlock}>
                    <div className={editorStyles.paramRow}>
                      <span className={editorStyles.paramLabel}>{t.text.gradientStart}</span>
                      <div className={editorStyles.paramControls}>
                        <Swatch
                          color={{
                            rgba: params.fill.stops[0]?.color ?? [255, 255, 255, 255],
                            index: null,
                          }}
                          colorSpace={colorSpace}
                          label={`${t.text.gradientStart} ${toHex(params.fill.stops[0]?.color ?? [255, 255, 255, 255])}`}
                          pressed={gradPicker === 'start'}
                          onClick={() => setGradPicker((v) => (v === 'start' ? null : 'start'))}
                        />
                        <span className={editorStyles.paramLabel}>{t.text.gradientEnd}</span>
                        <Swatch
                          color={{
                            rgba: params.fill.stops[params.fill.stops.length - 1]?.color ?? [
                              255, 122, 69, 255,
                            ],
                            index: null,
                          }}
                          colorSpace={colorSpace}
                          label={`${t.text.gradientEnd} ${toHex(params.fill.stops[params.fill.stops.length - 1]?.color ?? [255, 122, 69, 255])}`}
                          pressed={gradPicker === 'end'}
                          onClick={() => setGradPicker((v) => (v === 'end' ? null : 'end'))}
                        />
                      </div>
                    </div>
                    {gradPicker !== null && (
                      <ColorPicker
                        color={{
                          rgba:
                            gradPicker === 'start'
                              ? (params.fill.stops[0]?.color ?? [255, 255, 255, 255])
                              : (params.fill.stops[params.fill.stops.length - 1]?.color ?? [
                                  255, 122, 69, 255,
                                ]),
                          index: null,
                        }}
                        colorSpace={colorSpace}
                        recent={recent}
                        inline
                        label={gradPicker === 'start' ? t.text.gradientStart : t.text.gradientEnd}
                        onChange={(c) => updateGradientStop(gradPicker, c.rgba)}
                        onClose={() => {
                          setGradPicker(null);
                          onSeal?.();
                        }}
                      />
                    )}
                  </div>
                )}
              </>
            )}

            {strokeEnabled && (
              <>
                <div className={styles.detailDivider} />
                <div className={editorStyles.paramRow}>
                  <span className={editorStyles.paramLabel}>{t.vectorShape.strokeAlign}</span>
                  <Segmented<StrokeAlign>
                    label={t.vectorShape.strokeAlign}
                    value={stroke.align}
                    options={STROKE_ALIGNS.map((a) => ({
                      value: a,
                      label: t.vectorShape.strokeAligns[a],
                    }))}
                    onChange={(align) => patchStroke({ align }, 'step')}
                  />
                </div>
                <div className={editorStyles.paramRow}>
                  <span className={editorStyles.paramLabel}>{t.vectorShape.strokeCap}</span>
                  <Segmented<StrokeCap>
                    label={t.vectorShape.strokeCap}
                    value={stroke.cap}
                    options={STROKE_CAPS.map((c) => ({
                      value: c,
                      label: t.vectorShape.strokeCaps[c],
                    }))}
                    onChange={(cap) => patchStroke({ cap }, 'step')}
                  />
                </div>
                <div className={editorStyles.paramRow}>
                  <span className={editorStyles.paramLabel}>{t.vectorShape.strokeJoin}</span>
                  <Segmented<VectorStrokeJoin>
                    label={t.vectorShape.strokeJoin}
                    value={stroke.join}
                    options={VECTOR_STROKE_JOINS.map((j) => ({
                      value: j,
                      label: t.text.strokeJoins[j],
                    }))}
                    onChange={(join) => patchStroke({ join }, 'step')}
                  />
                </div>
                {stroke.join === 'miter' && (
                  <div className={editorStyles.paramRow}>
                    <label htmlFor={miterId} className={editorStyles.paramLabel}>
                      {t.vectorShape.miterLimit}
                    </label>
                    <div className={editorStyles.paramControls}>
                      <NumberInput
                        id={miterId}
                        className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                        value={Math.round(stroke.miterLimit * 10) / 10}
                        min={SHAPE_MITER_LIMIT_MIN}
                        max={SHAPE_MITER_LIMIT_MAX}
                        integer={false}
                        onValue={(v) => patchStroke({ miterLimit: v }, 'merge')}
                        onSeal={onSeal ?? (() => undefined)}
                      />
                    </div>
                  </div>
                )}
                <div className={editorStyles.paramRow}>
                  <label htmlFor={dashId} className={editorStyles.paramLabel}>
                    {t.vectorShape.dashPattern}
                  </label>
                  <input
                    id={dashId}
                    type="text"
                    className={styles.dashInput}
                    placeholder={t.vectorShape.dashPlaceholder}
                    value={dashText}
                    onChange={(e) => setDashText(e.target.value)}
                    onBlur={() => {
                      const parsed = parseDashInput(dashText);
                      const norm = formatDashInput(parsed);
                      setDashText(norm);
                      setSyncedDash(norm);
                      if (norm !== propDashStr) {
                        patchStroke({ dash: parsed }, 'step');
                      }
                    }}
                    onKeyDown={(e) => {
                      if (isImeKey(e)) return;
                      if (e.key === 'Enter') {
                        e.preventDefault();
                        e.currentTarget.blur();
                      }
                    }}
                  />
                </div>
                {stroke.dash.length > 0 && (
                  <div className={editorStyles.paramRow}>
                    <label htmlFor={dashOffId} className={editorStyles.paramLabel}>
                      {t.vectorShape.dashOffset}
                    </label>
                    <div className={editorStyles.paramControls}>
                      <NumberInput
                        id={dashOffId}
                        className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                        value={Math.round(stroke.dashOffset)}
                        min={-SHAPE_DASH_OFFSET_MAX}
                        max={SHAPE_DASH_OFFSET_MAX}
                        integer={false}
                        onValue={(v) => patchStroke({ dashOffset: v }, 'merge')}
                        onSeal={onSeal ?? (() => undefined)}
                      />
                      <span className={editorStyles.paramUnit}>px</span>
                    </div>
                  </div>
                )}
              </>
            )}

            {canConvertToPath && (
              <>
                <div className={styles.detailDivider} />
                <button
                  type="button"
                  className={editorStyles.capBtn}
                  onClick={() => {
                    onConvertToPath();
                    closePopover(false);
                  }}
                >
                  {t.vectorShape.convertToPath}
                </button>
              </>
            )}
          </div>,
          document.body,
        )}
    </>
  );
}
