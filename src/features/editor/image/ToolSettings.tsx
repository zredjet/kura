import {
  type KeyboardEvent as ReactKeyboardEvent,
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

import { AlignCenterIcon } from '../../../components/icons/AlignCenterIcon';
import { AlignEndIcon } from '../../../components/icons/AlignEndIcon';
import { AlignStartIcon } from '../../../components/icons/AlignStartIcon';
import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { ChevronLeftIcon } from '../../../components/icons/ChevronLeftIcon';
import { ChevronRightIcon } from '../../../components/icons/ChevronRightIcon';
import { CombineAddIcon } from '../../../components/icons/CombineAddIcon';
import { CombineIntersectIcon } from '../../../components/icons/CombineIntersectIcon';
import { CombineReplaceIcon } from '../../../components/icons/CombineReplaceIcon';
import { CombineSubtractIcon } from '../../../components/icons/CombineSubtractIcon';
import { LinkIcon } from '../../../components/icons/LinkIcon';
import { LiquifyBloatIcon } from '../../../components/icons/LiquifyBloatIcon';
import { LiquifyIcon } from '../../../components/icons/LiquifyIcon';
import { LiquifyPinchIcon } from '../../../components/icons/LiquifyPinchIcon';
import { LiquifyPushIcon } from '../../../components/icons/LiquifyPushIcon';
import { LiquifyReconstructIcon } from '../../../components/icons/LiquifyReconstructIcon';
import { MaskOverlayIcon } from '../../../components/icons/MaskOverlayIcon';
import { MinusIcon } from '../../../components/icons/MinusIcon';
import { PlusIcon } from '../../../components/icons/PlusIcon';
import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { ja } from '../../../i18n/ja';
import type {
  EditLayerInterpolationDto,
  EditPerspectiveModeDto,
  EditSelectionCombineDto,
} from '../../../ipc/edit';
import { formatCount } from '../../../lib/format';
import { isImeKey } from '../../../lib/ime';
import styles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import { maskableAdjustOps, type OpCategory, opName } from '../opsCatalog';
import { NumberInput } from '../ParamFields';
import { BrushDetailPopover } from './BrushDetailPopover';
import { cssColor, toHex } from './color';
import { ColorPicker, Swatch } from './ColorPicker';
import {
  decomposeCanvasQuad,
  quadToCanvas,
  WARP_PRESETS,
  type WarpPresetId,
} from './freeTransformMath';
import { GradientStopPopover } from './GradientStopPopover';
import {
  applyFontSelection,
  applyLayerTransformFields,
  applySelectionAdjust,
  applySelectionCrop,
  applySelectionErase,
  applySelectionFill,
  applySelectionRefine,
  buildDefaultShapeParams,
  cancelCrop,
  cancelFreeTransform,
  cancelLayerShapePreview,
  cancelLayerTextPreview,
  cancelPerspective,
  cancelSelectionRefine,
  cancelWhiteBalancePick,
  clearSelection,
  commitLayerShape,
  commitLayerText,
  confirmCrop,
  confirmFreeTransform,
  confirmPerspective,
  convertSelectedShapeToPath,
  deleteSelectedPenAnchor,
  invertSelection,
  isMultiFrameImage,
  openAddImageLayerPicker,
  previewLayerShape,
  previewLayerText,
  previewSelectionRefine,
  resolveTextLayerFontSlots,
  runMlSelect,
  sealLayerShape,
  sealLayerText,
  sealLayerTransform,
  selectTool,
  setCropRect,
  setEditorFrame,
  setFreeTransformWarpPreset,
  setLayerInterpolation,
  startPenNewSubpathOnLayer,
  startSelectionMaskTransform,
  startSelectionPixelsTransform,
  stepEditorFrame,
  stopMaskPaintMode,
  switchFreeTransformMode,
  switchPerspectiveMode,
  syncStageFocus,
  targetPixelFormat,
  toggleMaskOverlay,
  toggleMaskOverlayTone,
  togglePenSubpathClosed,
  updateColorRangeSliders,
  updateFreeTransformField,
  updateInlineTextParams,
  updatePenCreateDraft,
  updatePerspectiveSliders,
  useImageStore,
} from './imageStore';
import { ensureLibraryFonts, useFontCatalogStore } from './fontCatalog';
import { FontPickerPopover } from './FontPickerPopover';
import { LiquifyDetailPopover } from './LiquifyDetailPopover';
import { MlQuickPopover } from './MlQuickPopover';
import { PenDetailPopover } from './PenDetailPopover';
import { PerspectiveDetailPopover } from './PerspectiveDetailPopover';
import { ShapeDetailPopover } from './ShapeDetailPopover';
import {
  cloneShapeRenderParams,
  DEFAULT_VECTOR_STROKE,
  parseShapeRenderParams,
  SHAPE_STROKE_WIDTH_MAX,
  SHAPE_STROKE_WIDTH_MIN,
  type ShapeKindParam,
  type ShapeRenderParams,
  shapeToolToKind,
  type VectorFillRule,
} from './shapeParams';
import { TextDetailPopover } from './TextDetailPopover';
import { TransformDetailPopover } from './TransformDetailPopover';
import {
  findLayer,
  hasVectorCanvasTransform,
  isEffectivelyLocked,
  LAYER_DIM_MAX,
  LAYER_DIM_MIN,
  LAYER_OFFSET_MAX,
  LAYER_OFFSET_MIN,
  resizeFieldsKeepingRatio,
  resolveLayerTransformTarget,
} from './layerTransform';
import {
  parseTextRenderParams,
  primaryFillColor,
  TEXT_ALIGNS,
  TEXT_FONT_SIZE_MAX,
  TEXT_FONT_SIZE_MIN,
  type TextAlign,
  type TextRenderParams,
} from './textParams';
import {
  BRUSH_MAX,
  BRUSH_MIN,
  GRADIENT_KINDS,
  isSelectionTool,
  isShapeTool,
  LIQUIFY_SUBTOOLS,
  SELECTION_COMBINE_MODES,
  SHAPE_TOOLS,
  type ShapeTool,
  SOFT_BRUSH_MAX,
  SOFT_BRUSH_MIN,
  SOFT_FLOW_MAX,
  SOFT_FLOW_MIN,
  SOFT_HARDNESS_MAX,
  SOFT_HARDNESS_MIN,
  SOFT_OPACITY_MAX,
  SOFT_OPACITY_MIN,
  SPONGE_MODES,
  type SpongeMode,
  TONE_RANGES,
  type ToneRange,
  useToolStore,
} from './toolStore';
import type { LiquifySubtool } from './liquifyStream';

const t = ja.editor;

const EDGE_GAP = 8;
const POPOVER_GAP = 8;
const ADJUST_POP_W = 340;
const ADJUST_POP_H = 300;
const REFINE_POP_W = 284;
const REFINE_POP_H = 252;

function clampAboveAnchor(anchor: DOMRect, w: number, h: number): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(EDGE_GAP, Math.min(anchor.left, vw - w - EDGE_GAP));
  const above = anchor.top - h - POPOVER_GAP;
  const top = above >= EDGE_GAP ? above : Math.min(vh - h - EDGE_GAP, anchor.bottom + POPOVER_GAP);
  return { left, top: Math.max(EDGE_GAP, top) };
}

/**
 * 大きさ・許容差・切り抜きの枠の数の欄（引数パネルと同じ数の欄：打っている間は手元の文字で、空や範囲の外の値は送らず、
 * Enter・欄を離れたときに収めて確定する）。
 */
function NumberField({
  label,
  ariaLabel,
  title,
  value,
  min,
  max,
  step = 1,
  integer = true,
  wide = false,
  compact = false,
  unit,
  disabled = false,
  onChange,
  onSeal,
}: {
  label: string;
  /** 可視ラベルに単位を含めない場合に単位付きのアクセシブル名を明示する。 */
  ariaLabel?: string;
  title?: string;
  value: number;
  min: number;
  max: number;
  step?: number;
  integer?: boolean;
  /** 5 桁まで入る幅にする（切り抜きの座標・大きさ。16384 まで）。 */
  wide?: boolean;
  /** 移動・ブラシカプセル用の省スペース幅（1280pt 窓の 2 段共存で横溢れしない 46px 幅）。 */
  compact?: boolean;
  /** 入力欄の右に添える短い単位（例：`%`）。 */
  unit?: string;
  disabled?: boolean;
  onChange: (v: number) => void;
  onSeal?: () => void;
}) {
  const id = useId();
  const inputClass = compact
    ? `${styles.number} ${styles.numberCompact}`
    : wide
      ? `${styles.number} ${styles.numberWide}`
      : styles.number;
  return (
    <span
      className={compact ? `${styles.field} ${styles.fieldCompact}` : styles.field}
      title={title}
    >
      <label htmlFor={id} className={styles.fieldLabel}>
        {label}
      </label>
      <NumberInput
        id={id}
        ariaLabel={ariaLabel}
        className={inputClass}
        value={value}
        min={min}
        max={max}
        step={step}
        integer={integer}
        disabled={disabled}
        onValue={onChange}
        onSeal={onSeal ?? (() => undefined)}
      />
      {unit && <span className={styles.capUnit}>{unit}</span>}
    </span>
  );
}

/** 柔らかい筆用の省スペース色見本（最近の 8 色はピッカー内で選べるため主バーは 1 見本に収める）。 */
function CompactColorSwatch() {
  const color = useToolStore((s) => s.color);
  const recent = useToolStore((s) => s.recent);
  const setColor = useToolStore((s) => s.setColor);
  const colorSpace = useImageStore((s) => s.view?.colorSpace ?? 'srgb');
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  return (
    <div className={styles.pickerAnchor}>
      <Swatch
        color={color}
        colorSpace={colorSpace}
        large
        label={t.pickColor(toHex(color.rgba))}
        pressed={open}
        onClick={() => setOpen((v) => !v)}
      />
      {open && (
        <ColorPicker
          color={color}
          colorSpace={colorSpace}
          recent={recent}
          onChange={setColor}
          onClose={close}
        />
      )}
    </div>
  );
}

/** 色：今の色の見本（押すと色を選ぶ部品）と最近の 8 色。 */
function ColorGroup() {
  const color = useToolStore((s) => s.color);
  const recent = useToolStore((s) => s.recent);
  const setColor = useToolStore((s) => s.setColor);
  const colorSpace = useImageStore((s) => s.view?.colorSpace ?? 'srgb');
  const [open, setOpen] = useState(false);
  const close = useCallback(() => setOpen(false), []);
  return (
    <div className={styles.colorGroup}>
      <div className={styles.pickerAnchor}>
        <Swatch
          color={color}
          colorSpace={colorSpace}
          large
          label={t.pickColor(toHex(color.rgba))}
          pressed={open}
          onClick={() => setOpen((v) => !v)}
        />
        {open && (
          <ColorPicker
            color={color}
            colorSpace={colorSpace}
            recent={recent}
            onChange={setColor}
            onClose={close}
          />
        )}
      </div>
      {recent.length > 0 && (
        <div className={styles.recent} role="group" aria-label={t.recent}>
          {recent.map((c) => (
            <Swatch
              key={`${c.rgba.join(',')}:${c.index ?? ''}`}
              color={c}
              colorSpace={colorSpace}
              label={t.useRecent(toHex(c.rgba))}
              onClick={() => setColor(c)}
            />
          ))}
        </div>
      )}
    </div>
  );
}

/** 筆の形・大きさ・ピクセルパーフェクト（ペン・消しゴム）。 */
function BrushGroup() {
  const shape = useToolStore((s) => s.shape);
  const size = useToolStore((s) => s.size);
  const pixelPerfect = useToolStore((s) => s.pixelPerfect);
  const tools = useToolStore.getState();
  return (
    <>
      <Segmented
        label={t.shape}
        value={shape}
        options={[
          { value: 'square', label: t.square },
          { value: 'circle', label: t.circle },
        ]}
        onChange={tools.setShape}
      />
      <span className={styles.sizeGroup}>
        <button
          type="button"
          className={styles.iconButton}
          aria-label={t.withKey(t.smaller, '[')}
          title={t.withKey(t.smaller, '[')}
          disabled={size <= BRUSH_MIN}
          onClick={() => tools.stepSize(-1)}
        >
          <MinusIcon size={14} strokeWidth={2} />
        </button>
        <NumberField
          label={t.brushSize}
          value={size}
          min={BRUSH_MIN}
          max={BRUSH_MAX}
          onChange={tools.setSize}
        />
        <button
          type="button"
          className={styles.iconButton}
          aria-label={t.withKey(t.larger, ']')}
          title={t.withKey(t.larger, ']')}
          disabled={size >= BRUSH_MAX}
          onClick={() => tools.stepSize(1)}
        >
          <PlusIcon size={14} strokeWidth={2} />
        </button>
      </span>
      <label className={styles.switchLabel}>
        <Switch checked={pixelPerfect} onChange={tools.setPixelPerfect} />
        {t.pixelPerfect}
      </label>
    </>
  );
}

/** 柔らかい筆の下部カプセル設定（［色］・大きさ 1..512・硬さ 0..100%・不透明度 1..100%・［詳細 ▾］。M23 段 5）。 */
function SoftBrushGroup() {
  const size = useToolStore((s) => s.softSize);
  const hardness = useToolStore((s) => s.softHardness);
  const opacity = useToolStore((s) => s.softOpacity);
  const tools = useToolStore.getState();
  return (
    <>
      <CompactColorSwatch />
      <NumberField
        label={t.brush.size}
        value={size}
        min={SOFT_BRUSH_MIN}
        max={SOFT_BRUSH_MAX}
        compact
        onChange={tools.setSoftSize}
      />
      <NumberField
        label={t.brush.hardness}
        value={hardness}
        min={SOFT_HARDNESS_MIN}
        max={SOFT_HARDNESS_MAX}
        compact
        unit="%"
        onChange={tools.setSoftHardness}
      />
      <NumberField
        label={t.brush.opacity}
        value={opacity}
        min={SOFT_OPACITY_MIN}
        max={SOFT_OPACITY_MAX}
        compact
        unit="%"
        onChange={tools.setSoftOpacity}
      />
      <BrushDetailPopover tool="softBrush" />
    </>
  );
}

/** 消しゴムの下部カプセル設定（［柔らかい｜ドット］切替。柔らかい・ドットとも副設定を［詳細 ▾］へ収め 1280pt 1 行収容）。 */
function EraserGroup({ indexed }: { indexed: boolean }) {
  const eraserMode = useToolStore((s) => s.eraserMode);
  const pixelSize = useToolStore((s) => s.size);
  const size = useToolStore((s) => s.softSize);
  const opacity = useToolStore((s) => s.softOpacity);
  const tools = useToolStore.getState();
  const effectiveMode = indexed ? 'pixel' : eraserMode;
  return (
    <>
      <Segmented
        label={t.brush.eraserMode}
        value={effectiveMode}
        options={[
          {
            value: 'soft',
            label: t.brush.eraserSoft,
            disabled: indexed,
            title: indexed ? t.brush.indexedSoftEraserUnavailable : undefined,
          },
          { value: 'pixel', label: t.brush.eraserPixel },
        ]}
        onChange={tools.setEraserMode}
      />
      {effectiveMode === 'soft' ? (
        <>
          <NumberField
            label={t.brush.size}
            value={size}
            min={SOFT_BRUSH_MIN}
            max={SOFT_BRUSH_MAX}
            compact
            onChange={tools.setSoftSize}
          />
          <NumberField
            label={t.brush.opacity}
            value={opacity}
            min={SOFT_OPACITY_MIN}
            max={SOFT_OPACITY_MAX}
            compact
            unit="%"
            onChange={tools.setSoftOpacity}
          />
          <BrushDetailPopover key="eraser-soft" tool="eraser" />
        </>
      ) : (
        <>
          <NumberField
            label={t.brushSize}
            value={pixelSize}
            min={BRUSH_MIN}
            max={BRUSH_MAX}
            compact
            onChange={tools.setSize}
          />
          <BrushDetailPopover key="eraser-pixel" tool="eraser" pixelMode />
        </>
      )}
    </>
  );
}

/** グラデーションの下部カプセル設定（［線形｜円形｜角度］・ミニ帯＋ストップ編集・不透明度・［詳細 ▾］。M23 段 5）。 */
function GradientGroup() {
  const kind = useToolStore((s) => s.gradientKind);
  const opacity = useToolStore((s) => s.gradientOpacity);
  const tools = useToolStore.getState();
  return (
    <>
      <Segmented
        label={t.brush.gradientKind}
        value={kind}
        options={GRADIENT_KINDS.map((k) => ({ value: k, label: t.brush.gradientKinds[k] }))}
        onChange={tools.setGradientKind}
      />
      <GradientStopPopover />
      <NumberField
        label={t.brush.opacity}
        value={opacity}
        min={SOFT_OPACITY_MIN}
        max={SOFT_OPACITY_MAX}
        compact
        unit="%"
        onChange={tools.setGradientOpacity}
      />
      <BrushDetailPopover tool="gradient" />
    </>
  );
}

/** スポット修復・修復ブラシの下部カプセル設定（大きさ・硬さ・ソース座標バッジ・［詳細 ▾］）。 */
function HealGroup({ tool }: { tool: 'spotHeal' | 'healBrush' }) {
  const size = useToolStore((s) => s.softSize);
  const hardness = useToolStore((s) => s.softHardness);
  const healSource = useImageStore((s) => s.healSource);
  const tools = useToolStore.getState();
  return (
    <>
      <NumberField
        label={t.brush.size}
        value={size}
        min={SOFT_BRUSH_MIN}
        max={SOFT_BRUSH_MAX}
        compact
        onChange={tools.setSoftSize}
      />
      <NumberField
        label={t.brush.hardness}
        value={hardness}
        min={SOFT_HARDNESS_MIN}
        max={SOFT_HARDNESS_MAX}
        compact
        unit="%"
        onChange={tools.setSoftHardness}
      />
      {tool === 'healBrush' ? (
        <span
          className={styles.sourceBadge}
          data-source-badge="heal"
          data-source-set={healSource ? 'true' : 'false'}
          title={t.brush.sourceHint}
        >
          <span className={styles.sourceBadgeText}>
            {healSource
              ? t.brush.sourceCoords(
                  formatCount(Math.round(healSource.point[0] / 256)),
                  formatCount(Math.round(healSource.point[1] / 256)),
                )
              : t.brush.sourceHint}
          </span>
        </span>
      ) : (
        <span className={styles.hint}>{t.brush.spotHealHint}</span>
      )}
      <BrushDetailPopover key={tool} tool={tool} />
    </>
  );
}

/** コピースタンプの下部カプセル設定（大きさ・硬さ・流量・［詳細 ▾］。コピー元座標は［詳細 ▾］内のみに集約し 1280pt 収容を保証）。 */
function CloneStampGroup() {
  const size = useToolStore((s) => s.softSize);
  const hardness = useToolStore((s) => s.softHardness);
  const flow = useToolStore((s) => s.cloneFlow);
  const tools = useToolStore.getState();
  return (
    <>
      <NumberField
        label={t.brush.size}
        value={size}
        min={SOFT_BRUSH_MIN}
        max={SOFT_BRUSH_MAX}
        compact
        onChange={tools.setSoftSize}
      />
      <NumberField
        label={t.brush.hardness}
        value={hardness}
        min={SOFT_HARDNESS_MIN}
        max={SOFT_HARDNESS_MAX}
        compact
        unit="%"
        onChange={tools.setSoftHardness}
      />
      <NumberField
        label={t.brush.flow}
        value={flow}
        min={SOFT_FLOW_MIN}
        max={SOFT_FLOW_MAX}
        compact
        unit="%"
        onChange={tools.setCloneFlow}
      />
      <BrushDetailPopover tool="cloneStamp" />
    </>
  );
}

/** 指先・ぼかし・シャープの下部カプセル設定（大きさ・硬さ・強さ・［詳細 ▾］）。 */
function TextureRetouchGroup({ tool }: { tool: 'smudge' | 'blur' | 'sharpen' }) {
  const size = useToolStore((s) => s.softSize);
  const hardness = useToolStore((s) => s.softHardness);
  const strength = useToolStore((s) => s.retouchStrength);
  const tools = useToolStore.getState();
  return (
    <>
      <NumberField
        label={t.brush.size}
        value={size}
        min={SOFT_BRUSH_MIN}
        max={SOFT_BRUSH_MAX}
        compact
        onChange={tools.setSoftSize}
      />
      <NumberField
        label={t.brush.hardness}
        value={hardness}
        min={SOFT_HARDNESS_MIN}
        max={SOFT_HARDNESS_MAX}
        compact
        unit="%"
        onChange={tools.setSoftHardness}
      />
      <NumberField
        label={t.brush.retouchStrength}
        value={strength}
        min={SOFT_FLOW_MIN}
        max={SOFT_FLOW_MAX}
        compact
        unit="%"
        onChange={tools.setRetouchStrength}
      />
      <BrushDetailPopover key={tool} tool={tool} />
    </>
  );
}

/** 覆い焼き・焼き込みの下部カプセル設定（大きさ・範囲 `<select>`・露光量・［詳細 ▾］）。 */
function ToneRetouchGroup({ tool }: { tool: 'dodge' | 'burn' }) {
  const size = useToolStore((s) => s.softSize);
  const range = useToolStore((s) => s.dodgeBurnRange);
  const exposure = useToolStore((s) => s.dodgeBurnExposure);
  const tools = useToolStore.getState();
  const rangeId = useId();
  return (
    <>
      <NumberField
        label={t.brush.size}
        value={size}
        min={SOFT_BRUSH_MIN}
        max={SOFT_BRUSH_MAX}
        compact
        onChange={tools.setSoftSize}
      />
      <span className={`${styles.field} ${styles.fieldCompact}`}>
        <label htmlFor={rangeId} className={styles.fieldLabel}>
          {t.brush.retouchRange}
        </label>
        <select
          id={rangeId}
          className={styles.capSelect}
          value={range}
          onChange={(e) => tools.setDodgeBurnRange(e.target.value as ToneRange)}
        >
          {TONE_RANGES.map((r) => (
            <option key={r} value={r}>
              {t.brush.retouchRanges[r]}
            </option>
          ))}
        </select>
      </span>
      <NumberField
        label={t.brush.retouchExposure}
        value={exposure}
        min={SOFT_FLOW_MIN}
        max={SOFT_FLOW_MAX}
        compact
        unit="%"
        onChange={tools.setDodgeBurnExposure}
      />
      <BrushDetailPopover key={tool} tool={tool} />
    </>
  );
}

/** スポンジの下部カプセル設定（大きさ・モード `<select>`・流量・［詳細 ▾］）。 */
function SpongeGroup() {
  const size = useToolStore((s) => s.softSize);
  const mode = useToolStore((s) => s.spongeMode);
  const flow = useToolStore((s) => s.spongeFlow);
  const tools = useToolStore.getState();
  const modeId = useId();
  return (
    <>
      <NumberField
        label={t.brush.size}
        value={size}
        min={SOFT_BRUSH_MIN}
        max={SOFT_BRUSH_MAX}
        compact
        onChange={tools.setSoftSize}
      />
      <span className={`${styles.field} ${styles.fieldCompact}`}>
        <label htmlFor={modeId} className={styles.fieldLabel}>
          {t.brush.spongeMode}
        </label>
        <select
          id={modeId}
          className={styles.capSelect}
          value={mode}
          onChange={(e) => tools.setSpongeMode(e.target.value as SpongeMode)}
        >
          {SPONGE_MODES.map((m) => (
            <option key={m} value={m}>
              {t.brush.spongeModes[m]}
            </option>
          ))}
        </select>
      </span>
      <NumberField
        label={t.brush.flow}
        value={flow}
        min={SOFT_FLOW_MIN}
        max={SOFT_FLOW_MAX}
        compact
        unit="%"
        onChange={tools.setSpongeFlow}
      />
      <BrushDetailPopover tool="sponge" />
    </>
  );
}

/** 選択ブラシ（筆で選ぶ）の設定：足す／引く・形・大きさ。 */
function SelectBrushGroup() {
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
          className={styles.iconButton}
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
          className={styles.iconButton}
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
function SelectionCombineGroup() {
  const mode = useToolStore((s) => s.selectionCombine);
  const setMode = useToolStore((s) => s.setSelectionCombine);
  return (
    <div className={styles.iconSeg} role="group" aria-label={t.selection.combineLabel}>
      {SELECTION_COMBINE_MODES.map((id) => {
        const label = t.selection.combine[id];
        return (
          <button
            key={id}
            type="button"
            className={styles.iconSegBtn}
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

/** 覆いの色調切替ボタン（半透明赤 `--mask-overlay` ⇔ 無彩色暗幕 `--mask-overlay-scrim`）。 */
function MaskOverlayToneButton() {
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

/** 覆い表示（Q）トグルボタンと色調切替（半透明赤 `--mask-overlay` ⇔ 無彩色暗幕 `--mask-overlay-scrim`）。 */
function MaskOverlayToggle() {
  const on = useImageStore((s) => s.maskOverlay);
  return (
    <span className={styles.overlayGroup}>
      <button
        type="button"
        className={styles.capBtn}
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
        <span className={styles.capKbd} aria-hidden="true">
          {t.selection.overlayKey}
        </span>
      </button>
      <MaskOverlayToneButton />
    </span>
  );
}

/** 選択アクション帯の［調整・効果 ▾］ポップオーバー（同サイズ 1 入力の調整・効果のみ）。 */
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
        className={`${styles.capBtn} ${styles.capBtnAccent}`}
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
            className={styles.addOpPopover}
            data-popover="true"
            role="dialog"
            aria-label={t.selection.applyAdjustMenu}
            style={{ left: pos.left, top: pos.top }}
          >
            <div
              className={styles.addOpCats}
              role="tablist"
              aria-label={t.selection.applyAdjustMenu}
            >
              {groups.map((g) => (
                <button
                  key={g.category}
                  type="button"
                  role="tab"
                  aria-selected={g.category === effectiveCat}
                  className={styles.addOpCatBtn}
                  onMouseEnter={() => setActiveCat(g.category)}
                  onClick={() => setActiveCat(g.category)}
                >
                  <span className={styles.addOpCatLabel}>{t.opCategories[g.category]}</span>
                  <ChevronRightIcon size={12} strokeWidth={2} />
                </button>
              ))}
            </div>
            <div className={styles.addOpItems} role="menu" aria-label={t.selection.applyAdjustMenu}>
              {activeGroup?.ops.map((op) => (
                <button
                  key={op.id}
                  type="button"
                  role="menuitem"
                  className={styles.addOpItemBtn}
                  onClick={() => {
                    applySelectionAdjust(op.id);
                    setOpen(false);
                  }}
                >
                  <span className={styles.addOpItemLabel}>{opName(op.id)}</span>
                </button>
              ))}
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}

/** 選択アクション帯の［整える ▾］ポップオーバー（境界のぼかし 0..250・広げる／狭める -100..100 のライブプレビュー）。 */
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
        className={styles.capBtn}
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
            <h3 className={styles.popTitle}>{t.selection.refineTitle}</h3>
            <div className={styles.paramRow}>
              <label htmlFor={featherId} className={styles.paramLabel}>
                {t.selection.refineFeather}
              </label>
              <div className={styles.paramControls}>
                <input
                  type="range"
                  className={styles.paramSlider}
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
                <span className={styles.paramUnit}>{t.units.px}</span>
              </div>
            </div>
            <div className={styles.paramRow}>
              <label htmlFor={morphId} className={styles.paramLabel}>
                {t.selection.refineMorph}
              </label>
              <div className={styles.paramControls}>
                <input
                  type="range"
                  className={styles.paramSlider}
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
                <span className={styles.paramUnit}>{t.units.px}</span>
              </div>
            </div>
            <label className={styles.refineSwitchRow}>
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
                className={styles.smallBtn}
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
                className={styles.resetBtn}
                onClick={() => updatePreview(0, 0, false)}
              >
                {t.selection.refineReset}
              </button>
              <span className={styles.refineFooterActions}>
                <button
                  type="button"
                  className={styles.capBtn}
                  onClick={() => closeAndCancel(true)}
                >
                  {t.selection.refineCancel}
                </button>
                <button
                  type="button"
                  className={`${styles.capBtn} ${styles.capBtnPrimary}`}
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

/** 案 2A 上段：選択範囲がある間だけ出すアクション帯（1280pt `nowrap`）。 */
function SelectionActionRow({ disabled = false }: { disabled?: boolean }) {
  return (
    <div
      className={`${styles.capsuleRow} ${styles.actionRow}`}
      role="group"
      aria-label={t.selection.actionsLabel}
    >
      <SelectionAdjustPopover disabled={disabled} />
      <button
        type="button"
        className={styles.capBtn}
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
        className={styles.capBtn}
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
        className={styles.capBtn}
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
        className={styles.capBtn}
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
        className={styles.capBtn}
        disabled={disabled}
        aria-label={t.selection.invertLabel}
        title={t.selection.invertLabel}
        onClick={invertSelection}
      >
        {t.selection.invert}
      </button>
      <button
        type="button"
        className={styles.capBtn}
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
function SelectSubjectGroup({ disabled }: { disabled: boolean }) {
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
        className={`${styles.capBtn} ${styles.capBtnPrimary}`}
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
        className={styles.capBtn}
        data-ml-select-person="true"
        disabled={disabled}
        onClick={(e) => {
          void runMlSelect('vision.person/1', combineFromClick(e));
        }}
      >
        {t.ml.selectPersonBtn}
      </button>
    </>
  );
}

/** アニメの画像のコマ（「3 / 8」と ← →）。 */
function FrameGroup() {
  const frame = useImageStore((s) => s.frame);
  const count = useImageStore((s) => s.view?.frames.length ?? 1);
  if (count <= 1) return null;
  return (
    <div className={styles.frames} role="group" aria-label={t.frames}>
      <button
        type="button"
        className={styles.iconButton}
        aria-label={t.prevFrame}
        title={t.prevFrame}
        onClick={() => stepEditorFrame(-1)}
      >
        <ChevronLeftIcon size={14} strokeWidth={2} />
      </button>
      <span className={styles.framePosition}>
        {t.framePosition(formatCount(frame + 1), formatCount(count))}
      </span>
      <button
        type="button"
        className={styles.iconButton}
        aria-label={t.nextFrame}
        title={t.nextFrame}
        onClick={() => setEditorFrame((frame + 1) % count)}
      >
        <ChevronRightIcon size={14} strokeWidth={2} />
      </button>
    </div>
  );
}

/** 移動・軸平行拡大縮小ツール（V）の下部カプセル設定（X/Y/W/H・比率ロック・補間・画像レイヤー追加。M22 段 5）。 */
function MoveGroup() {
  const doc = useEditorStore((s) => s.doc);
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const transformDraft = useImageStore((s) => s.transformDraft);
  const pendingTransformRect = useImageStore((s) => s.pendingTransformRect);
  const aspectLock = useToolStore((s) => s.transformAspectLock);
  const defaultInterp = useToolStore((s) => s.transformInterpolation);
  const setAspectLock = useToolStore((s) => s.setTransformAspectLock);

  const multiFrame = isMultiFrameImage(view, source);
  const target = resolveLayerTransformTarget(view?.layers, doc, selectedLayerId);
  const baseRect =
    target.layer && pendingTransformRect && pendingTransformRect.layerId === target.layer.id
      ? pendingTransformRect.rect
      : target.rect;
  const displayRect =
    transformDraft && target.layer && transformDraft.layerId === target.layer.id
      ? transformDraft.rect
      : baseRect;
  const full = target.mode === 'full';
  const moveOnly = target.mode === 'moveOnly';
  const canMove = full || moveOnly;
  const interp: EditLayerInterpolationDto = (full && target.layer.interpolation) || defaultInterp;

  return (
    <div className={styles.moveGroup}>
      {canMove && displayRect ? (
        <>
          <NumberField
            label={t.layers.axes.x}
            title={t.rect.x}
            value={displayRect.x}
            min={LAYER_OFFSET_MIN}
            max={LAYER_OFFSET_MAX}
            compact
            onChange={(x) => applyLayerTransformFields({ x, commitMode: 'merge' })}
            onSeal={sealLayerTransform}
          />
          <NumberField
            label={t.layers.axes.y}
            title={t.rect.y}
            value={displayRect.y}
            min={LAYER_OFFSET_MIN}
            max={LAYER_OFFSET_MAX}
            compact
            onChange={(y) => applyLayerTransformFields({ y, commitMode: 'merge' })}
            onSeal={sealLayerTransform}
          />
          <NumberField
            label={t.layers.axes.w}
            title={t.rect.w}
            value={displayRect.w}
            min={LAYER_DIM_MIN}
            max={LAYER_DIM_MAX}
            compact
            disabled={!full}
            onChange={(nextW) => {
              const { width, height } = resizeFieldsKeepingRatio(
                displayRect.w,
                displayRect.h,
                'w',
                nextW,
                aspectLock,
              );
              applyLayerTransformFields({ width, height, commitMode: 'merge' });
            }}
            onSeal={sealLayerTransform}
          />
          <button
            type="button"
            className={styles.capIconToggle}
            aria-label={t.layers.aspectLock}
            title={t.layers.aspectLock}
            aria-pressed={aspectLock}
            disabled={!full}
            onClick={() => setAspectLock(!aspectLock)}
          >
            <LinkIcon size={13} strokeWidth={1.8} />
          </button>
          <NumberField
            label={t.layers.axes.h}
            title={t.rect.h}
            value={displayRect.h}
            min={LAYER_DIM_MIN}
            max={LAYER_DIM_MAX}
            compact
            disabled={!full}
            onChange={(nextH) => {
              const { width, height } = resizeFieldsKeepingRatio(
                displayRect.w,
                displayRect.h,
                'h',
                nextH,
                aspectLock,
              );
              applyLayerTransformFields({ width, height, commitMode: 'merge' });
            }}
            onSeal={sealLayerTransform}
          />
          <span className={styles.capDivider} aria-hidden="true" />
          {full ? (
            <Segmented
              label={t.layers.interpolation}
              value={interp}
              options={[
                { value: 'auto', label: t.layers.interpolations.auto },
                { value: 'smooth', label: t.layers.interpolations.smooth },
                { value: 'nearest', label: t.layers.interpolations.nearest },
              ]}
              onChange={setLayerInterpolation}
            />
          ) : (
            <span className={styles.hint}>{t.layers.passThroughMoveHint}</span>
          )}
        </>
      ) : (
        <span className={styles.hint}>
          {multiFrame
            ? t.layers.framesMoveUnavailable
            : target.mode === 'disabled'
              ? t.layers.transformDisabled[target.reason]
              : t.layers.transformDisabled.noLayer}
        </span>
      )}
      {!multiFrame && (
        <>
          <span className={styles.capDivider} aria-hidden="true" />
          <button
            type="button"
            className={`${styles.capBtn} ${styles.capBtnCompact}`}
            aria-label={t.layers.addImageButtonTitle}
            title={t.layers.addImageButtonTitle}
            onClick={() => openAddImageLayerPicker()}
          >
            <PlusIcon size={12} strokeWidth={2.2} />
            <span>{t.layers.addImageButton}</span>
          </button>
        </>
      )}
    </div>
  );
}

/** 切り抜き：枠の X・Y・幅・高さと「やめる」「切り抜く」。 */
function CropGroup() {
  const crop = useImageStore((s) => s.crop);
  if (!crop) return null;
  const b = crop.bounds;
  const r = crop.rect;
  const field = (key: 'x' | 'y' | 'w' | 'h', max: number) => (
    <NumberField
      key={key}
      label={t.rect[key]}
      value={r[key]}
      min={key === 'w' || key === 'h' ? 1 : 0}
      max={max}
      wide
      onChange={(v) => setCropRect({ ...r, [key]: v })}
    />
  );
  return (
    <>
      {b && (
        <>
          {field('x', b.w - 1)}
          {field('y', b.h - 1)}
          {field('w', b.w)}
          {field('h', b.h)}
        </>
      )}
      <span className={styles.hint}>{t.cropHint}</span>
      <button type="button" className={styles.pill} onClick={cancelCrop}>
        {t.cropCancel}
      </button>
      <button
        type="button"
        className={`${styles.pill} ${styles.pillPrimary}`}
        disabled={!b}
        onClick={confirmCrop}
      >
        {t.cropApply}
      </button>
    </>
  );
}

/** 自由変形（⌘T）・ワープの下部ガラスカプセル（M24 段 5。承認モック `ImageTransform.html` 準拠）。 */
function FreeTransformGroup() {
  const ft = useImageStore((s) => s.freeTransform);
  const presetId = useId();
  const freeTabRef = useRef<HTMLButtonElement>(null);
  const warpTabRef = useRef<HTMLButtonElement>(null);
  if (!ft) return null;
  const warpDisabled = ft.target.kind === 'selectionPixels';
  const dec = ft.mode === 'free' ? decomposeCanvasQuad(quadToCanvas(ft.corners, ft.boxRect)) : null;

  const onTabKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    let next: 'free' | 'warp' | null = null;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      next = ft.mode === 'free' ? 'warp' : 'free';
    } else if (e.key === 'Home') {
      next = 'free';
    } else if (e.key === 'End') {
      next = 'warp';
    }
    if (!next) return;
    e.preventDefault();
    e.stopPropagation();
    if (next === 'warp' && warpDisabled) {
      freeTabRef.current?.focus();
      return;
    }
    switchFreeTransformMode(next);
    (next === 'free' ? freeTabRef : warpTabRef).current?.focus();
  };

  return (
    <>
      <div
        className={styles.segmented}
        role="tablist"
        aria-label={t.transform.modeGroup}
        data-key-owner="true"
      >
        <button
          ref={freeTabRef}
          type="button"
          role="tab"
          aria-selected={ft.mode === 'free'}
          tabIndex={ft.mode === 'free' ? 0 : -1}
          data-key-owner="true"
          className={styles.segButton}
          onClick={() => switchFreeTransformMode('free')}
          onKeyDown={onTabKeyDown}
        >
          {t.transform.modeFree}
        </button>
        <button
          ref={warpTabRef}
          type="button"
          role="tab"
          aria-selected={ft.mode === 'warp'}
          disabled={warpDisabled}
          tabIndex={ft.mode === 'warp' && !warpDisabled ? 0 : -1}
          data-key-owner="true"
          title={warpDisabled ? t.transform.warpDisabledSelectionPixels : undefined}
          className={styles.segButton}
          onClick={() => switchFreeTransformMode('warp')}
          onKeyDown={onTabKeyDown}
        >
          {t.transform.modeWarp}
        </button>
      </div>

      {ft.mode === 'free' && dec && (
        <>
          <NumberField
            label={t.transform.angle}
            value={Math.round(dec.angleDeg * 10) / 10}
            min={-180}
            max={180}
            step={0.5}
            integer={false}
            compact
            unit="°"
            onChange={(v) => updateFreeTransformField({ angleDeg: v })}
          />
          <TransformDetailPopover key="free" mode="free" />
        </>
      )}

      {ft.mode === 'warp' && (
        <>
          <span className={`${styles.field} ${styles.fieldCompact}`}>
            <label htmlFor={presetId} className={styles.fieldLabel}>
              {t.transform.shape}
            </label>
            <select
              id={presetId}
              className={styles.capSelect}
              value={ft.warpPreset}
              onChange={(e) => setFreeTransformWarpPreset(e.target.value as WarpPresetId)}
            >
              {WARP_PRESETS.map((p) => (
                <option key={p} value={p}>
                  {t.transform.presets[p]}
                </option>
              ))}
            </select>
          </span>
          <TransformDetailPopover key="warp" mode="warp" />
        </>
      )}

      <button type="button" className={styles.capBtn} onClick={() => cancelFreeTransform()}>
        {t.transform.cancel}
      </button>
      <button
        type="button"
        className={`${styles.capBtn} ${styles.capBtnPrimary}`}
        onClick={() => confirmFreeTransform()}
      >
        {t.transform.apply}
      </button>
    </>
  );
}

/** 遠近の補正（⇧C）の下部ガラスカプセル（M24 段 6。承認モック `ImageTransform.html` 準拠）。 */
function PerspectiveGroup() {
  const persp = useImageStore((s) => s.perspective);
  const slidersTabRef = useRef<HTMLButtonElement>(null);
  const quadTabRef = useRef<HTMLButtonElement>(null);

  if (!persp) return null;

  const onTabKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>) => {
    if (isImeKey(e)) return;
    let next: EditPerspectiveModeDto | null = null;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      next = persp.mode === 'sliders' ? 'quad' : 'sliders';
    } else if (e.key === 'Home') {
      next = 'sliders';
    } else if (e.key === 'End') {
      next = 'quad';
    }
    if (!next) return;
    e.preventDefault();
    e.stopPropagation();
    switchPerspectiveMode(next);
    (next === 'sliders' ? slidersTabRef : quadTabRef).current?.focus();
  };

  return (
    <>
      <div
        className={styles.segmented}
        role="tablist"
        aria-label={t.transform.perspModeGroup}
        data-key-owner="true"
      >
        <button
          ref={slidersTabRef}
          type="button"
          role="tab"
          aria-selected={persp.mode === 'sliders'}
          tabIndex={persp.mode === 'sliders' ? 0 : -1}
          data-key-owner="true"
          className={styles.segButton}
          onClick={() => switchPerspectiveMode('sliders')}
          onKeyDown={onTabKeyDown}
        >
          {t.transform.perspModeSliders}
        </button>
        <button
          ref={quadTabRef}
          type="button"
          role="tab"
          aria-selected={persp.mode === 'quad'}
          tabIndex={persp.mode === 'quad' ? 0 : -1}
          data-key-owner="true"
          className={styles.segButton}
          onClick={() => switchPerspectiveMode('quad')}
          onKeyDown={onTabKeyDown}
        >
          {t.transform.perspModeQuad}
        </button>
      </div>

      {persp.mode === 'sliders' ? (
        <>
          <NumberField
            label={t.transform.perspVertical}
            value={persp.vertical}
            min={-100}
            max={100}
            step={1}
            integer={false}
            compact
            onChange={(v) => updatePerspectiveSliders({ vertical: v })}
          />
          <NumberField
            label={t.transform.perspHorizontal}
            value={persp.horizontal}
            min={-100}
            max={100}
            step={1}
            integer={false}
            compact
            onChange={(v) => updatePerspectiveSliders({ horizontal: v })}
          />
        </>
      ) : (
        <span className={styles.capHint}>{t.transform.perspQuadHint}</span>
      )}

      <PerspectiveDetailPopover />

      <button type="button" className={styles.capBtn} onClick={() => cancelPerspective()}>
        {t.transform.cancel}
      </button>
      <button
        type="button"
        className={`${styles.capBtn} ${styles.capBtnPrimary}`}
        onClick={() => confirmPerspective()}
      >
        {t.transform.apply}
      </button>
    </>
  );
}

const LIQUIFY_ICONS: Record<LiquifySubtool, ReactNode> = {
  push: <LiquifyPushIcon size={14} />,
  bloat: <LiquifyBloatIcon size={14} />,
  pinch: <LiquifyPinchIcon size={14} />,
  twirl: <LiquifyIcon size={14} />,
  reconstruct: <LiquifyReconstructIcon size={14} />,
};

/** ゆがみ（Y）の下部ガラスカプセル（5 道具アイコンセグメント・大きさ・強さ・［詳細 ▾］。M24 段 6）。 */
function LiquifyGroup() {
  const subtool = useToolStore((s) => s.liquifySubtool);
  const size = useToolStore((s) => s.liquifySize);
  const strength = useToolStore((s) => s.liquifyStrength);
  const tools = useToolStore.getState();

  return (
    <>
      <div className={styles.iconSeg} role="group" aria-label={t.transform.liquifyToolsLabel}>
        {LIQUIFY_SUBTOOLS.map((id) => {
          const label = t.transform.liquifySubtools[id];
          const title = id === 'twirl' ? t.transform.liquifyTwirlTitle : label;
          return (
            <button
              key={id}
              type="button"
              className={styles.iconSegBtn}
              aria-label={label}
              title={title}
              aria-pressed={subtool === id}
              onClick={() => tools.setLiquifySubtool(id)}
            >
              {LIQUIFY_ICONS[id]}
            </button>
          );
        })}
      </div>
      <NumberField
        label={t.transform.liquifySize}
        ariaLabel={t.transform.liquifySizeLabel}
        title={t.transform.liquifySizeLabel}
        value={size}
        min={SOFT_BRUSH_MIN}
        max={SOFT_BRUSH_MAX}
        compact
        onChange={tools.setLiquifySize}
      />
      <NumberField
        label={t.transform.liquifyStrength}
        value={strength}
        min={1}
        max={100}
        compact
        unit="%"
        onChange={tools.setLiquifyStrength}
      />
      <LiquifyDetailPopover />
    </>
  );
}

const TEXT_ALIGN_ICONS: Record<TextAlign, ReactNode> = {
  start: <AlignStartIcon size={13} />,
  center: <AlignCenterIcon size={13} />,
  end: <AlignEndIcon size={13} />,
};

/**
 * 文字ツール（T）の下部ガラスカプセル（M25 段 5。docs/design.md §3.1・ImageTextShapes.html 準拠）：
 * ［書体 ▾］・サイズ（1–2000）・［色］・揃えセグメント・［詳細 ▾］（1280×800＋覆い Q 同居時も 1 行 ≤ 540px）。
 */
function TextGroup({ compareDisabled }: { compareDisabled: boolean }) {
  const doc = useEditorStore((s) => s.doc);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const textEdit = useImageStore((s) => s.textEdit);
  const libraryFonts = useFontCatalogStore((s) => s.libraryFonts);
  const recent = useToolStore((s) => s.recent);
  const textFontItemId = useToolStore((s) => s.textFontItemId);
  const textFaceIndex = useToolStore((s) => s.textFaceIndex);
  const textSize = useToolStore((s) => s.textSize);
  const textAlign = useToolStore((s) => s.textAlign);
  const textWritingMode = useToolStore((s) => s.textWritingMode);
  const textLayout = useToolStore((s) => s.textLayout);
  const textLineHeight = useToolStore((s) => s.textLineHeight);
  const textLetterSpacing = useToolStore((s) => s.textLetterSpacing);
  const textUnderline = useToolStore((s) => s.textUnderline);
  const textStrikethrough = useToolStore((s) => s.textStrikethrough);
  const textColor = useToolStore((s) => s.textColor);
  const textStrokeWidth = useToolStore((s) => s.textStrokeWidth);
  const textStrokeColor = useToolStore((s) => s.textStrokeColor);
  const textStrokeJoin = useToolStore((s) => s.textStrokeJoin);
  const tools = useToolStore.getState();

  const [colorOpen, setColorOpen] = useState(false);
  const colorSpace = view?.colorSpace ?? 'srgb';

  useEffect(() => {
    void ensureLibraryFonts();
  }, []);

  const layers = view?.layers;
  const selectedLayer = findLayer(layers, selectedLayerId);
  const targetTextLayer =
    textEdit === null && selectedLayer?.kind === 'text' && selectedLayer.textNode != null
      ? selectedLayer
      : null;
  const targetLocked = Boolean(
    targetTextLayer && layers && isEffectivelyLocked(layers, targetTextLayer),
  );
  const disabled = compareDisabled || targetLocked;
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && colorOpen) setColorOpen(false);
  }

  const activeParams: TextRenderParams = useMemo(() => {
    if (textEdit) return textEdit.params;
    if (targetTextLayer && targetTextLayer.textNode != null) {
      return parseTextRenderParams(doc.nodes[targetTextLayer.textNode]?.params);
    }
    return {
      text: '',
      faceIndex: textFaceIndex,
      fallbackFaceIndices: [],
      fontSize: textSize,
      writingMode: textWritingMode,
      layout: textLayout,
      boxExtent: textLayout === 'box' ? 320 : null,
      align: textAlign,
      lineHeight: textLineHeight,
      letterSpacing: textLetterSpacing,
      underline: textUnderline,
      strikethrough: textStrikethrough,
      variations: [],
      fill: { kind: 'solid', color: [...textColor] },
      stroke:
        textStrokeWidth > 0
          ? { color: [...textStrokeColor], width: textStrokeWidth, join: textStrokeJoin }
          : null,
    };
  }, [
    textEdit,
    targetTextLayer,
    doc.nodes,
    textFaceIndex,
    textSize,
    textWritingMode,
    textLayout,
    textAlign,
    textLineHeight,
    textLetterSpacing,
    textUnderline,
    textStrikethrough,
    textColor,
    textStrokeWidth,
    textStrokeColor,
    textStrokeJoin,
  ]);

  const activeFontSlots = useMemo<(number | null)[]>(() => {
    if (textEdit) return textEdit.fontSlots;
    if (targetTextLayer) return resolveTextLayerFontSlots(targetTextLayer, libraryFonts);
    if (textFontItemId !== null) return [textFontItemId];
    const firstSupported = libraryFonts.find((f) => f.supported);
    return firstSupported ? [firstSupported.itemId] : [];
  }, [textEdit, targetTextLayer, textFontItemId, libraryFonts]);

  const syncDefaultsFromPatch = (patch: Partial<TextRenderParams>) => {
    if (patch.fontSize !== undefined) tools.setTextSize(patch.fontSize);
    if (patch.align !== undefined) tools.setTextAlign(patch.align);
    if (patch.writingMode !== undefined) tools.setTextWritingMode(patch.writingMode);
    if (patch.layout !== undefined) tools.setTextLayout(patch.layout);
    if (patch.lineHeight !== undefined) tools.setTextLineHeight(patch.lineHeight);
    if (patch.letterSpacing !== undefined) tools.setTextLetterSpacing(patch.letterSpacing);
    if (patch.underline !== undefined) tools.setTextUnderline(patch.underline);
    if (patch.strikethrough !== undefined) tools.setTextStrikethrough(patch.strikethrough);
    if (patch.fill?.kind === 'solid') tools.setTextColor(patch.fill.color);
    if (patch.stroke !== undefined) {
      tools.setTextStrokeWidth(patch.stroke?.width ?? 0);
      if (patch.stroke) {
        tools.setTextStrokeColor(patch.stroke.color);
        tools.setTextStrokeJoin(patch.stroke.join);
      }
    }
  };

  const applyPatch = (
    patch: Partial<TextRenderParams>,
    opts?: { fontItemIds?: number[]; mode?: 'preview' | 'merge' | 'step' },
  ): number | null => {
    if (disabled) return null;
    syncDefaultsFromPatch(patch);
    if (textEdit) {
      updateInlineTextParams(
        patch,
        opts?.fontItemIds ? { fontItemIds: opts.fontItemIds } : undefined,
      );
      return null;
    }
    if (targetTextLayer) {
      const next: TextRenderParams = { ...activeParams, ...patch };
      const mode = opts?.mode ?? 'step';
      if (mode === 'preview') {
        previewLayerText(targetTextLayer.id, next, opts?.fontItemIds ?? null);
        return null;
      }
      return commitLayerText(targetTextLayer.id, next, opts?.fontItemIds ?? null, mode);
    }
    return null;
  };

  const handleCancelDetailSlider = (restorePatch: Partial<TextRenderParams>) => {
    syncDefaultsFromPatch(restorePatch);
    if (textEdit) {
      updateInlineTextParams(restorePatch);
      return;
    }
    if (targetTextLayer) {
      cancelLayerTextPreview();
    }
  };

  const detailScopeKey = textEdit
    ? `edit:${textEdit.layerId ?? 'new'}`
    : (targetTextLayer?.id ?? 'default');

  const fillRgba = primaryFillColor(activeParams.fill);
  const alignLabels =
    activeParams.writingMode === 'vertical' ? t.text.alignsVertical : t.text.aligns;

  return (
    <>
      <FontPickerPopover
        selectedItemId={activeFontSlots[0] ?? null}
        selectedFaceIndex={activeParams.faceIndex}
        disabled={disabled}
        onPick={(itemId, faceIndex) => applyFontSelection(itemId, faceIndex)}
      />
      <NumberField
        label={t.text.size}
        ariaLabel={t.text.sizeLabel}
        value={Math.round(activeParams.fontSize)}
        min={TEXT_FONT_SIZE_MIN}
        max={TEXT_FONT_SIZE_MAX}
        compact
        disabled={disabled}
        onChange={(v) => applyPatch({ fontSize: v }, { mode: 'merge' })}
        onSeal={sealLayerText}
      />
      <div className={styles.pickerAnchor}>
        <Swatch
          color={{ rgba: fillRgba, index: null }}
          colorSpace={colorSpace}
          large
          disabled={disabled}
          label={t.text.colorLabel(toHex(fillRgba))}
          pressed={colorOpen && !disabled}
          onClick={() => !disabled && setColorOpen((v) => !v)}
        />
        {colorOpen && !disabled && (
          <ColorPicker
            color={{ rgba: fillRgba, index: null }}
            colorSpace={colorSpace}
            recent={recent}
            onChange={(c) =>
              applyPatch({ fill: { kind: 'solid', color: [...c.rgba] } }, { mode: 'merge' })
            }
            onClose={() => {
              setColorOpen(false);
              sealLayerText();
            }}
          />
        )}
      </div>
      <div className={styles.iconSeg} role="group" aria-label={t.text.alignLabel}>
        {TEXT_ALIGNS.map((al) => (
          <button
            key={al}
            type="button"
            className={styles.iconSegBtn}
            aria-label={alignLabels[al]}
            title={alignLabels[al]}
            aria-pressed={activeParams.align === al}
            disabled={disabled}
            onClick={() => applyPatch({ align: al }, { mode: 'step' })}
          >
            {TEXT_ALIGN_ICONS[al]}
          </button>
        ))}
      </div>
      <TextDetailPopover
        params={activeParams}
        fontSlots={activeFontSlots}
        colorSpace={colorSpace}
        disabled={disabled}
        scopeKey={detailScopeKey}
        onPatchParams={applyPatch}
        onCancelSliderPreview={handleCancelDetailSlider}
        onSeal={sealLayerText}
      />
    </>
  );
}

/** 図形 7 種（U / ⇧U）の下部ガラスカプセル（M25 段 6：形選択・塗り・線・線幅・［詳細 ▾］、選択覆い併用時も ≤ 540px）。 */
function VectorShapeGroup({
  tool,
  compareDisabled,
}: {
  tool: ShapeTool;
  compareDisabled: boolean;
}) {
  const selectId = useId();
  const doc = useEditorStore((s) => s.doc);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const shapeHandleDraft = useImageStore((s) => s.shapeHandleDraft);
  const recent = useToolStore((s) => s.recent);
  const shapeFillKind = useToolStore((s) => s.shapeFillKind);
  const shapeFillColor = useToolStore((s) => s.shapeFillColor);
  const shapeStrokeWidth = useToolStore((s) => s.shapeStrokeWidth);
  const shapeStrokeColor = useToolStore((s) => s.shapeStrokeColor);
  const shapeStrokeAlign = useToolStore((s) => s.shapeStrokeAlign);
  const shapeStrokeCap = useToolStore((s) => s.shapeStrokeCap);
  const shapeStrokeJoin = useToolStore((s) => s.shapeStrokeJoin);
  const shapeStrokeMiterLimit = useToolStore((s) => s.shapeStrokeMiterLimit);
  const shapeStrokeDash = useToolStore((s) => s.shapeStrokeDash);
  const shapeStrokeDashOffset = useToolStore((s) => s.shapeStrokeDashOffset);
  const shapeCornerRadius = useToolStore((s) => s.shapeCornerRadius);
  const shapePolygonSides = useToolStore((s) => s.shapePolygonSides);
  const shapeStarPoints = useToolStore((s) => s.shapeStarPoints);
  const shapeStarInnerRatio = useToolStore((s) => s.shapeStarInnerRatio);
  const shapeRotationDeg = useToolStore((s) => s.shapeRotationDeg);
  const shapeArrowHeadLength = useToolStore((s) => s.shapeArrowHeadLength);
  const shapeArrowHeadWidth = useToolStore((s) => s.shapeArrowHeadWidth);
  const shapeArrowStartHead = useToolStore((s) => s.shapeArrowStartHead);
  const shapeArrowEndHead = useToolStore((s) => s.shapeArrowEndHead);
  const tools = useToolStore.getState();

  const [pickerOpen, setPickerOpen] = useState<'fill' | 'stroke' | null>(null);
  const colorSpace = view?.colorSpace ?? 'srgb';
  const layers = view?.layers;
  const selectedLayer = findLayer(layers, selectedLayerId);
  const targetShapeLayer =
    selectedLayer?.kind === 'shape' && selectedLayer.shapeNode != null ? selectedLayer : null;
  const targetLocked = Boolean(
    targetShapeLayer && layers && isEffectivelyLocked(layers, targetShapeLayer),
  );
  const disabled = compareDisabled || targetLocked;
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && pickerOpen !== null) setPickerOpen(null);
  }

  const activeParams: ShapeRenderParams = useMemo(() => {
    if (targetShapeLayer && shapeHandleDraft?.layerId === targetShapeLayer.id) {
      return shapeHandleDraft.params;
    }
    if (targetShapeLayer && targetShapeLayer.shapeNode != null) {
      return parseShapeRenderParams(doc.nodes[targetShapeLayer.shapeNode]?.params);
    }
    const kind = shapeToolToKind(tool);
    let shape: ShapeKindParam;
    if (kind === 'rect') shape = { kind: 'rect', width: 200, height: 120 };
    else if (kind === 'roundedRect') {
      shape = { kind: 'roundedRect', width: 200, height: 120, radius: shapeCornerRadius };
    } else if (kind === 'ellipse') shape = { kind: 'ellipse', width: 200, height: 120 };
    else if (kind === 'polygon') {
      shape = {
        kind: 'polygon',
        width: 200,
        height: 200,
        sides: shapePolygonSides,
        rotationDeg: shapeRotationDeg,
      };
    } else if (kind === 'star') {
      shape = {
        kind: 'star',
        width: 200,
        height: 200,
        points: shapeStarPoints,
        innerRatio: shapeStarInnerRatio,
        rotationDeg: shapeRotationDeg,
      };
    } else if (kind === 'line') shape = { kind: 'line', x1: 0, y1: 0, x2: 160, y2: 0 };
    else {
      shape = {
        kind: 'arrow',
        x1: 0,
        y1: 0,
        x2: 160,
        y2: 0,
        headLength: shapeArrowHeadLength,
        headWidth: shapeArrowHeadWidth,
        startHead: shapeArrowStartHead,
        endHead: shapeArrowEndHead,
      };
    }
    return buildDefaultShapeParams(shape, undefined, {
      shapeFillKind,
      shapeFillColor,
      shapeStrokeWidth,
      shapeStrokeColor,
      shapeStrokeAlign,
      shapeStrokeCap,
      shapeStrokeJoin,
      shapeStrokeMiterLimit,
      shapeStrokeDash,
      shapeStrokeDashOffset,
    });
  }, [
    targetShapeLayer,
    shapeHandleDraft,
    doc.nodes,
    tool,
    shapeFillKind,
    shapeFillColor,
    shapeStrokeWidth,
    shapeStrokeColor,
    shapeStrokeAlign,
    shapeStrokeCap,
    shapeStrokeJoin,
    shapeStrokeMiterLimit,
    shapeStrokeDash,
    shapeStrokeDashOffset,
    shapeCornerRadius,
    shapePolygonSides,
    shapeStarPoints,
    shapeStarInnerRatio,
    shapeRotationDeg,
    shapeArrowHeadLength,
    shapeArrowHeadWidth,
    shapeArrowStartHead,
    shapeArrowEndHead,
  ]);

  const syncDefaultsFromPatch = (patch: Partial<ShapeRenderParams>) => {
    if (patch.fill) {
      tools.setShapeFillKind(patch.fill.kind);
      if (patch.fill.kind === 'solid') tools.setShapeFillColor(patch.fill.color);
    }
    if (patch.stroke !== undefined) {
      tools.setShapeStrokeWidth(patch.stroke?.width ?? 0);
      if (patch.stroke) {
        tools.setShapeStrokeColor(patch.stroke.color);
        tools.setShapeStrokeAlign(patch.stroke.align);
        tools.setShapeStrokeCap(patch.stroke.cap);
        tools.setShapeStrokeJoin(patch.stroke.join);
        tools.setShapeStrokeMiterLimit(patch.stroke.miterLimit);
        tools.setShapeStrokeDash(patch.stroke.dash);
        tools.setShapeStrokeDashOffset(patch.stroke.dashOffset);
      }
    }
    if (patch.shape) {
      if (patch.shape.kind === 'roundedRect') tools.setShapeCornerRadius(patch.shape.radius);
      else if (patch.shape.kind === 'polygon') {
        tools.setShapePolygonSides(patch.shape.sides);
        tools.setShapeRotationDeg(patch.shape.rotationDeg);
      } else if (patch.shape.kind === 'star') {
        tools.setShapeStarPoints(patch.shape.points);
        tools.setShapeStarInnerRatio(patch.shape.innerRatio);
        tools.setShapeRotationDeg(patch.shape.rotationDeg);
      } else if (patch.shape.kind === 'arrow') {
        tools.setShapeArrowHeadLength(patch.shape.headLength);
        tools.setShapeArrowHeadWidth(patch.shape.headWidth);
        tools.setShapeArrowStartHead(patch.shape.startHead);
        tools.setShapeArrowEndHead(patch.shape.endHead);
      }
    }
  };

  const applyPatch = (
    patch: Partial<ShapeRenderParams>,
    mode: 'preview' | 'merge' | 'step' = 'step',
  ): number | null => {
    if (disabled) return null;
    syncDefaultsFromPatch(patch);
    if (!targetShapeLayer) return null;
    const next: ShapeRenderParams = { ...activeParams, ...patch };
    if (mode === 'preview') {
      previewLayerShape(targetShapeLayer.id, next, null);
      return null;
    }
    return commitLayerShape(targetShapeLayer.id, next, null, mode);
  };

  const fillRgba =
    activeParams.fill.kind === 'none'
      ? ([0, 0, 0, 0] as [number, number, number, number])
      : primaryFillColor(activeParams.fill);
  const strokeWidth = activeParams.stroke?.width ?? 0;
  const strokeRgba: [number, number, number, number] = activeParams.stroke?.color ?? [
    ...shapeStrokeColor,
  ];

  return (
    <>
      <select
        id={selectId}
        className={styles.capSelect}
        aria-label={t.text.vectorCapsuleShapeKind}
        value={tool}
        disabled={compareDisabled}
        onChange={(e) => selectTool(e.target.value as ShapeTool)}
      >
        {SHAPE_TOOLS.map((st) => (
          <option key={st} value={st}>
            {t.toolNames[st]}
          </option>
        ))}
      </select>
      <div className={styles.pickerAnchor}>
        <Swatch
          color={{ rgba: fillRgba, index: null }}
          colorSpace={colorSpace}
          disabled={disabled || activeParams.shape.kind === 'line'}
          label={
            activeParams.fill.kind === 'none'
              ? t.vectorShape.fillNoneLabel
              : t.vectorShape.fillColorLabel(toHex(fillRgba))
          }
          pressed={pickerOpen === 'fill' && !disabled}
          onClick={() =>
            !disabled &&
            activeParams.shape.kind !== 'line' &&
            setPickerOpen((v) => (v === 'fill' ? null : 'fill'))
          }
        />
        {pickerOpen === 'fill' && !disabled && (
          <ColorPicker
            color={{ rgba: fillRgba, index: null }}
            colorSpace={colorSpace}
            recent={recent}
            onChange={(c) => applyPatch({ fill: { kind: 'solid', color: [...c.rgba] } }, 'merge')}
            onClose={() => {
              setPickerOpen(null);
              sealLayerShape();
            }}
          />
        )}
      </div>
      <div className={styles.pickerAnchor}>
        <Swatch
          color={{ rgba: strokeRgba, index: null }}
          colorSpace={colorSpace}
          disabled={disabled}
          label={t.vectorShape.strokeColorLabel(toHex(strokeRgba))}
          pressed={pickerOpen === 'stroke' && !disabled}
          onClick={() => !disabled && setPickerOpen((v) => (v === 'stroke' ? null : 'stroke'))}
        />
        {pickerOpen === 'stroke' && !disabled && (
          <ColorPicker
            color={{ rgba: strokeRgba, index: null }}
            colorSpace={colorSpace}
            recent={recent}
            onChange={(c) => {
              const base = activeParams.stroke ?? { ...DEFAULT_VECTOR_STROKE };
              applyPatch(
                {
                  stroke: { ...base, color: [...c.rgba], width: strokeWidth > 0 ? strokeWidth : 2 },
                },
                'merge',
              );
            }}
            onClose={() => {
              setPickerOpen(null);
              sealLayerShape();
            }}
          />
        )}
      </div>
      <NumberField
        label={t.vectorShape.strokeWidthShort}
        ariaLabel={t.vectorShape.strokeWidthLabel}
        value={Math.round(strokeWidth)}
        min={SHAPE_STROKE_WIDTH_MIN}
        max={SHAPE_STROKE_WIDTH_MAX}
        compact
        disabled={disabled}
        onChange={(w) => {
          const base = activeParams.stroke ?? { ...DEFAULT_VECTOR_STROKE, color: [...strokeRgba] };
          applyPatch({ stroke: w > 0 ? { ...base, width: w } : null }, 'merge');
        }}
        onSeal={sealLayerShape}
      />
      <ShapeDetailPopover
        params={activeParams}
        colorSpace={colorSpace}
        disabled={disabled}
        canConvertToPath={Boolean(targetShapeLayer && activeParams.shape.kind !== 'path')}
        scopeKey={targetShapeLayer ? targetShapeLayer.id : `default:${tool}`}
        onPatchParams={applyPatch}
        onCancelSliderPreview={(restorePatch) => {
          syncDefaultsFromPatch(restorePatch);
          if (targetShapeLayer) cancelLayerShapePreview();
        }}
        onConvertToPath={() => {
          if (targetShapeLayer) convertSelectedShapeToPath(targetShapeLayer.id);
        }}
        onSeal={sealLayerShape}
      />
    </>
  );
}

/** ベクターペン（P）の下部ガラスカプセル（M25 段 6：開閉トグル・塗り・線・線幅・［詳細 ▾］、選択覆い併用時も ≤ 540px）。 */
function VectorPenGroup({ compareDisabled }: { compareDisabled: boolean }) {
  const doc = useEditorStore((s) => s.doc);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const penCreateDraft = useImageStore((s) => s.penCreateDraft);
  const penHandleDraft = useImageStore((s) => s.penHandleDraft);
  const penSelection = useImageStore((s) => s.penSelection);
  const recent = useToolStore((s) => s.recent);
  const shapeFillKind = useToolStore((s) => s.shapeFillKind);
  const shapeFillColor = useToolStore((s) => s.shapeFillColor);
  const shapeStrokeWidth = useToolStore((s) => s.shapeStrokeWidth);
  const shapeStrokeColor = useToolStore((s) => s.shapeStrokeColor);
  const shapeStrokeAlign = useToolStore((s) => s.shapeStrokeAlign);
  const shapeStrokeCap = useToolStore((s) => s.shapeStrokeCap);
  const shapeStrokeJoin = useToolStore((s) => s.shapeStrokeJoin);
  const shapeStrokeMiterLimit = useToolStore((s) => s.shapeStrokeMiterLimit);
  const shapeStrokeDash = useToolStore((s) => s.shapeStrokeDash);
  const shapeStrokeDashOffset = useToolStore((s) => s.shapeStrokeDashOffset);
  const shapeFillRule = useToolStore((s) => s.shapeFillRule);
  const tools = useToolStore.getState();

  const [pickerOpen, setPickerOpen] = useState<'fill' | 'stroke' | null>(null);
  const colorSpace = view?.colorSpace ?? 'srgb';
  const layers = view?.layers;
  const selectedLayer = findLayer(layers, selectedLayerId);
  const targetPathLayer = useMemo(() => {
    if (!selectedLayer || selectedLayer.kind !== 'shape' || selectedLayer.shapeNode == null) {
      return null;
    }
    const parsed = parseShapeRenderParams(doc.nodes[selectedLayer.shapeNode]?.params);
    return parsed.shape.kind === 'path' ? selectedLayer : null;
  }, [selectedLayer, doc.nodes]);

  const targetLocked = Boolean(
    penCreateDraft === null &&
    targetPathLayer &&
    layers &&
    isEffectivelyLocked(layers, targetPathLayer),
  );
  const disabled = compareDisabled || targetLocked;
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && pickerOpen !== null) setPickerOpen(null);
  }

  const activeParams: ShapeRenderParams = useMemo(() => {
    if (penCreateDraft) return penCreateDraft.params;
    if (targetPathLayer && penHandleDraft?.layerId === targetPathLayer.id) {
      return penHandleDraft.params;
    }
    if (targetPathLayer && targetPathLayer.shapeNode != null) {
      return parseShapeRenderParams(doc.nodes[targetPathLayer.shapeNode]?.params);
    }
    return buildDefaultShapeParams(
      { kind: 'path', path: { fillRule: shapeFillRule, subpaths: [] } },
      { forceVisibleStroke: true },
      {
        shapeFillKind,
        shapeFillColor,
        shapeStrokeWidth,
        shapeStrokeColor,
        shapeStrokeAlign,
        shapeStrokeCap,
        shapeStrokeJoin,
        shapeStrokeMiterLimit,
        shapeStrokeDash,
        shapeStrokeDashOffset,
      },
    );
  }, [
    penCreateDraft,
    targetPathLayer,
    penHandleDraft,
    doc.nodes,
    shapeFillKind,
    shapeFillColor,
    shapeStrokeWidth,
    shapeStrokeColor,
    shapeStrokeAlign,
    shapeStrokeCap,
    shapeStrokeJoin,
    shapeStrokeMiterLimit,
    shapeStrokeDash,
    shapeStrokeDashOffset,
    shapeFillRule,
  ]);

  const activeSubpath = useMemo(() => {
    if (activeParams.shape.kind !== 'path') return null;
    if (penCreateDraft) {
      return activeParams.shape.path.subpaths[penCreateDraft.activeSubpath] ?? null;
    }
    const subIdx =
      penSelection &&
      targetPathLayer &&
      penSelection.layerId === targetPathLayer.id &&
      penSelection.subpathIndex < activeParams.shape.path.subpaths.length
        ? penSelection.subpathIndex
        : 0;
    return activeParams.shape.path.subpaths[subIdx] ?? null;
  }, [activeParams, penCreateDraft, penSelection, targetPathLayer]);

  const canToggleClose = Boolean(activeSubpath && activeSubpath.nodes.length >= 2);
  const isClosed = Boolean(activeSubpath?.closed);

  const canDeleteAnchor = useMemo(() => {
    if (disabled) return false;
    if (penCreateDraft && penCreateDraft.params.shape.kind === 'path') {
      const sp = penCreateDraft.params.shape.path.subpaths[penCreateDraft.activeSubpath];
      return Boolean(sp && sp.nodes.length > 0);
    }
    if (
      targetPathLayer &&
      !hasVectorCanvasTransform(layers, targetPathLayer) &&
      penSelection?.layerId === targetPathLayer.id &&
      activeParams.shape.kind === 'path'
    ) {
      const subpaths = activeParams.shape.path.subpaths;
      const sp = subpaths[penSelection.subpathIndex];
      if (!sp || penSelection.nodeIndex < 0 || penSelection.nodeIndex >= sp.nodes.length) {
        return false;
      }
      const remaining = subpaths
        .map((sub, si) =>
          si === penSelection.subpathIndex
            ? { ...sub, nodes: sub.nodes.filter((_, ni) => ni !== penSelection.nodeIndex) }
            : sub,
        )
        .filter((sub) => sub.nodes.length >= 2);
      return remaining.length > 0;
    }
    return false;
  }, [disabled, penCreateDraft, layers, targetPathLayer, penSelection, activeParams]);

  const applyPatch = (
    patch: Partial<ShapeRenderParams>,
    mode: 'preview' | 'merge' | 'step' = 'step',
  ): number | null => {
    if (disabled) return null;
    if (patch.fill) {
      tools.setShapeFillKind(patch.fill.kind);
      if (patch.fill.kind === 'solid') tools.setShapeFillColor(patch.fill.color);
    }
    if (patch.stroke !== undefined) {
      tools.setShapeStrokeWidth(patch.stroke?.width ?? 0);
      if (patch.stroke) {
        tools.setShapeStrokeColor(patch.stroke.color);
        tools.setShapeStrokeAlign(patch.stroke.align);
        tools.setShapeStrokeCap(patch.stroke.cap);
        tools.setShapeStrokeJoin(patch.stroke.join);
        tools.setShapeStrokeMiterLimit(patch.stroke.miterLimit);
        tools.setShapeStrokeDash(patch.stroke.dash);
        tools.setShapeStrokeDashOffset(patch.stroke.dashOffset);
      }
    }
    if (penCreateDraft) {
      updatePenCreateDraft((prev) => ({
        ...prev,
        params: { ...prev.params, ...patch },
      }));
      return null;
    }
    if (!targetPathLayer) return null;
    const next: ShapeRenderParams = { ...activeParams, ...patch };
    if (mode === 'preview') {
      previewLayerShape(targetPathLayer.id, next, null);
      return null;
    }
    return commitLayerShape(targetPathLayer.id, next, null, mode);
  };

  const applyFillRule = (rule: VectorFillRule) => {
    if (disabled) return;
    tools.setShapeFillRule(rule);
    if (penCreateDraft && penCreateDraft.params.shape.kind === 'path') {
      updatePenCreateDraft((prev) => {
        if (prev.params.shape.kind !== 'path') return prev;
        return {
          ...prev,
          params: {
            ...prev.params,
            shape: { kind: 'path', path: { ...prev.params.shape.path, fillRule: rule } },
          },
        };
      });
      return;
    }
    if (targetPathLayer && activeParams.shape.kind === 'path') {
      const next = cloneShapeRenderParams(activeParams);
      if (next.shape.kind === 'path') {
        next.shape.path.fillRule = rule;
        commitLayerShape(targetPathLayer.id, next, null, 'step');
      }
    }
  };

  const fillRgba =
    activeParams.fill.kind === 'none'
      ? ([0, 0, 0, 0] as [number, number, number, number])
      : primaryFillColor(activeParams.fill);
  const strokeWidth = activeParams.stroke?.width ?? 0;
  const strokeRgba: [number, number, number, number] = activeParams.stroke?.color ?? [
    ...shapeStrokeColor,
  ];
  const fillRule: VectorFillRule =
    activeParams.shape.kind === 'path' ? activeParams.shape.path.fillRule : shapeFillRule;

  return (
    <>
      <button
        type="button"
        className={styles.capBtn}
        disabled={disabled || !canToggleClose}
        onClick={() => togglePenSubpathClosed()}
      >
        {isClosed ? t.vectorShape.openPathBtn : t.vectorShape.closePathBtn}
      </button>
      <div className={styles.pickerAnchor}>
        <Swatch
          color={{ rgba: fillRgba, index: null }}
          colorSpace={colorSpace}
          disabled={disabled}
          label={
            activeParams.fill.kind === 'none'
              ? t.vectorShape.fillNoneLabel
              : t.vectorShape.fillColorLabel(toHex(fillRgba))
          }
          pressed={pickerOpen === 'fill' && !disabled}
          onClick={() => !disabled && setPickerOpen((v) => (v === 'fill' ? null : 'fill'))}
        />
        {pickerOpen === 'fill' && !disabled && (
          <ColorPicker
            color={{ rgba: fillRgba, index: null }}
            colorSpace={colorSpace}
            recent={recent}
            onChange={(c) => applyPatch({ fill: { kind: 'solid', color: [...c.rgba] } }, 'merge')}
            onClose={() => {
              setPickerOpen(null);
              sealLayerShape();
            }}
          />
        )}
      </div>
      <div className={styles.pickerAnchor}>
        <Swatch
          color={{ rgba: strokeRgba, index: null }}
          colorSpace={colorSpace}
          disabled={disabled}
          label={t.vectorShape.strokeColorLabel(toHex(strokeRgba))}
          pressed={pickerOpen === 'stroke' && !disabled}
          onClick={() => !disabled && setPickerOpen((v) => (v === 'stroke' ? null : 'stroke'))}
        />
        {pickerOpen === 'stroke' && !disabled && (
          <ColorPicker
            color={{ rgba: strokeRgba, index: null }}
            colorSpace={colorSpace}
            recent={recent}
            onChange={(c) => {
              const base = activeParams.stroke ?? { ...DEFAULT_VECTOR_STROKE };
              applyPatch(
                {
                  stroke: { ...base, color: [...c.rgba], width: strokeWidth > 0 ? strokeWidth : 2 },
                },
                'merge',
              );
            }}
            onClose={() => {
              setPickerOpen(null);
              sealLayerShape();
            }}
          />
        )}
      </div>
      <NumberField
        label={t.vectorShape.strokeWidthShort}
        ariaLabel={t.vectorShape.strokeWidthLabel}
        value={Math.round(strokeWidth)}
        min={SHAPE_STROKE_WIDTH_MIN}
        max={SHAPE_STROKE_WIDTH_MAX}
        compact
        disabled={disabled}
        onChange={(w) => {
          const base = activeParams.stroke ?? { ...DEFAULT_VECTOR_STROKE, color: [...strokeRgba] };
          applyPatch({ stroke: w > 0 ? { ...base, width: w } : null }, 'merge');
        }}
        onSeal={sealLayerShape}
      />
      <PenDetailPopover
        params={activeParams}
        fillRule={fillRule}
        colorSpace={colorSpace}
        disabled={disabled}
        canDeleteAnchor={canDeleteAnchor}
        canAddSubpath={Boolean(
          !disabled &&
          penCreateDraft === null &&
          targetPathLayer &&
          !hasVectorCanvasTransform(layers, targetPathLayer),
        )}
        onChangeFillRule={applyFillRule}
        onPatchParams={applyPatch}
        onDeleteAnchor={() => {
          deleteSelectedPenAnchor();
        }}
        onAddSubpath={() => {
          if (targetPathLayer) startPenNewSubpathOnLayer(targetPathLayer.id);
        }}
        onSeal={sealLayerShape}
      />
    </>
  );
}

/**
 * 下のガラスのカプセル（再生バーの位置。M21 案 2A コンテキスト 2 段構成）：
 * - 上段（選択範囲あり・切り抜き／自由変形・ワープ／遠近の補正／WB スポイト外のときのみ）：選択アクション帯（調整・効果 / 塗る / 消す / 変形 / 切り抜く｜整える / 反転 / 解除）
 * - 下段：今の道具の設定（選択 7 道具・ゆがみ等では選択あり時に右端へ［覆い］(Q) を同居、遠近の補正中は覆いトグルも抑止）
 */
export function ToolSettings() {
  const tool = useToolStore((s) => s.tool);
  const blend = useToolStore((s) => s.blend);
  const tolerance = useToolStore((s) => s.tolerance);
  const connectivity = useToolStore((s) => s.connectivity);
  const contiguous = useToolStore((s) => s.contiguous);
  const selectionAntialias = useToolStore((s) => s.selectionAntialias);
  const wandTolerance = useToolStore((s) => s.wandTolerance);
  const wandConnectivity = useToolStore((s) => s.wandConnectivity);
  const wandContiguous = useToolStore((s) => s.wandContiguous);
  const colorRangeTolerance = useToolStore((s) => s.colorRangeTolerance);
  const colorRangeSoftness = useToolStore((s) => s.colorRangeSoftness);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const source = useEditorStore((s) => s.source);
  const indexed = targetPixelFormat(view, selectedLayerId) === 'indexed8';
  const colorSpace = view?.colorSpace ?? 'srgb';
  const crop = useImageStore((s) => s.crop);
  const freeTransform = useImageStore((s) => s.freeTransform);
  const perspective = useImageStore((s) => s.perspective);
  const textEdit = useImageStore((s) => s.textEdit);
  const penCreateDraft = useImageStore((s) => s.penCreateDraft);
  const compare = useImageStore((s) => s.compare);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const selection = useImageStore((s) => s.selection);
  const colorRangeColor = useImageStore((s) => s.colorRangeColor);
  const tools = useToolStore.getState();
  const capsuleRef = useRef<HTMLDivElement>(null);

  const compareHold = compare !== null && compare.source !== 'wbPick';
  const multiFrame = isMultiFrameImage(view, source);
  const hasSelection = Boolean(selection?.active && !selection.empty);
  const showActionRow =
    !multiFrame &&
    hasSelection &&
    crop === null &&
    freeTransform === null &&
    perspective === null &&
    textEdit === null &&
    penCreateDraft === null &&
    wbPick === null &&
    maskPaintMode === null;
  const showOverlayToggle =
    !multiFrame &&
    crop === null &&
    perspective === null &&
    wbPick === null &&
    maskPaintMode === null &&
    (isSelectionTool(tool) || hasSelection);

  const freeTransformActive = freeTransform !== null;
  const freeTransformMode = freeTransform?.mode ?? null;
  const perspectiveActive = perspective !== null;
  const perspectiveMode = perspective?.mode ?? null;
  const textEditActive = textEdit !== null;
  const penCreateActive = penCreateDraft !== null;

  // 2 行折り返しや選択 2 段カプセル展開時でも .floatingEditor（.stage 基準）とグローバル Notice（viewport 基準）の物理非衝突を保つ（M25 段 6 M1）
  useLayoutEffect(() => {
    const cap = capsuleRef.current;
    const stage = cap?.closest<HTMLElement>('[data-editor-stage]');
    if (!cap || !stage) return;
    const syncDodge = () => {
      const sRect = stage.getBoundingClientRect();
      const cRect = cap.getBoundingClientRect();
      if (sRect.height <= 0 || cRect.height <= 0) return;
      const stageDodge = Math.max(68, Math.ceil(sRect.bottom - cRect.top + 8));
      const viewportDodge = Math.max(96, Math.ceil(window.innerHeight - cRect.top + 8));
      stage.style.setProperty('--capsule-dodge-bottom', `${stageDodge}px`);
      document.documentElement.style.setProperty(
        '--editor-capsule-dodge-bottom',
        `${viewportDodge}px`,
      );
    };
    syncDodge();
    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(syncDodge) : null;
    ro?.observe(cap);
    ro?.observe(stage);
    window.addEventListener('resize', syncDodge);
    return () => {
      ro?.disconnect();
      window.removeEventListener('resize', syncDodge);
      stage.style.removeProperty('--capsule-dodge-bottom');
      document.documentElement.style.removeProperty('--editor-capsule-dodge-bottom');
    };
  }, [
    showActionRow,
    tool,
    freeTransformActive,
    freeTransformMode,
    perspectiveActive,
    perspectiveMode,
    textEditActive,
    penCreateActive,
  ]);

  const syncIfNonInput = (target: EventTarget | null, host: HTMLElement | null) => {
    if (target instanceof Element && target.closest('input, textarea, select') !== null) return;
    syncStageFocus(host);
  };

  return (
    <div
      ref={capsuleRef}
      className={styles.capsule}
      data-editor-capsule=""
      role="toolbar"
      aria-label={t.toolSettings}
      onPointerDownCapture={(e) => {
        if (e.button === 0) syncIfNonInput(e.target, e.currentTarget);
      }}
      onClickCapture={(e) => syncIfNonInput(e.target, e.currentTarget)}
    >
      {showActionRow && <SelectionActionRow disabled={mlBusy || compareHold} />}
      <div className={styles.capsuleRow}>
        <fieldset
          className={styles.capsuleInlineFieldset}
          disabled={mlBusy}
          inert={mlBusy || undefined}
          aria-disabled={mlBusy || undefined}
        >
          {wbPick ? (
            <>
              <FrameGroup />
              <span className={styles.hint}>
                {wbPick.inNodeSpace ? t.whiteBalance.pickingNodeInput : t.whiteBalance.picking}
              </span>
              <button
                type="button"
                className={styles.pill}
                onClick={() => void cancelWhiteBalancePick()}
              >
                {t.whiteBalance.cancelPick}
              </button>
            </>
          ) : maskPaintMode ? (
            <>
              <SelectBrushGroup />
              <span className={styles.capDivider} aria-hidden="true" />
              <MaskOverlayToneButton />
              <button
                type="button"
                className={`${styles.pill} ${styles.pillPrimary}`}
                onClick={() => stopMaskPaintMode()}
              >
                {t.selection.paintMaskDone}
              </button>
            </>
          ) : freeTransform ? (
            <>
              <FreeTransformGroup />
              {showOverlayToggle && (
                <>
                  <span className={styles.capDivider} aria-hidden="true" />
                  <MaskOverlayToggle />
                </>
              )}
            </>
          ) : perspective ? (
            <PerspectiveGroup />
          ) : (
            <>
              {tool !== 'crop' && <FrameGroup />}
              {tool === 'move' && <MoveGroup />}
              {tool === 'crop' && <CropGroup />}
              {tool === 'liquify' && <LiquifyGroup />}

              {(tool === 'selectRect' ||
                tool === 'selectEllipse' ||
                tool === 'selectLasso' ||
                tool === 'selectPolygon') && (
                <>
                  <SelectionCombineGroup />
                  <label className={styles.switchLabel}>
                    <Switch checked={selectionAntialias} onChange={tools.setSelectionAntialias} />
                    {t.selection.antialias}
                  </label>
                  <MlQuickPopover disabled={mlBusy || compareHold || multiFrame} />
                </>
              )}

              {tool === 'selectSubject' && (
                <SelectSubjectGroup disabled={mlBusy || compareHold || multiFrame} />
              )}

              {tool === 'selectWand' && (
                <>
                  <SelectionCombineGroup />
                  <NumberField
                    label={t.tolerance}
                    value={indexed ? 0 : wandTolerance}
                    min={0}
                    max={255}
                    disabled={indexed}
                    onChange={tools.setWandTolerance}
                  />
                  <Segmented
                    label={t.connectivity}
                    value={wandConnectivity}
                    options={[
                      { value: 'four', label: t.four },
                      { value: 'eight', label: t.eight },
                    ]}
                    onChange={tools.setWandConnectivity}
                  />
                  <label className={styles.switchLabel} title={t.contiguous}>
                    <Switch
                      checked={wandContiguous}
                      aria-label={t.contiguous}
                      onChange={tools.setWandContiguous}
                    />
                    {t.selection.contiguousShort}
                  </label>
                  {indexed && <span className={styles.hint}>{t.selection.wandIndexedHint}</span>}
                </>
              )}

              {tool === 'selectColorRange' && (
                <>
                  <SelectionCombineGroup />
                  {colorRangeColor ? (
                    <span
                      className={styles.colorChip}
                      role="img"
                      style={{
                        backgroundColor: cssColor(
                          [colorRangeColor[0], colorRangeColor[1], colorRangeColor[2], 255],
                          colorSpace,
                        ),
                      }}
                      title={t.selection.baseColorLabel(
                        toHex([colorRangeColor[0], colorRangeColor[1], colorRangeColor[2], 255]),
                      )}
                      aria-label={t.selection.baseColorLabel(
                        toHex([colorRangeColor[0], colorRangeColor[1], colorRangeColor[2], 255]),
                      )}
                    />
                  ) : (
                    <span className={styles.hint}>{t.selection.colorRangeHint}</span>
                  )}
                  <NumberField
                    label={t.tolerance}
                    value={colorRangeTolerance}
                    min={0}
                    max={255}
                    onChange={(v) => {
                      tools.setColorRangeTolerance(v);
                      void updateColorRangeSliders(
                        v,
                        useToolStore.getState().colorRangeSoftness,
                        true,
                      );
                    }}
                    onSeal={() => {
                      const st = useToolStore.getState();
                      void updateColorRangeSliders(
                        st.colorRangeTolerance,
                        st.colorRangeSoftness,
                        false,
                      );
                    }}
                  />
                  <NumberField
                    label={t.selection.softness}
                    value={colorRangeSoftness}
                    min={0}
                    max={255}
                    onChange={(v) => {
                      tools.setColorRangeSoftness(v);
                      void updateColorRangeSliders(
                        useToolStore.getState().colorRangeTolerance,
                        v,
                        true,
                      );
                    }}
                    onSeal={() => {
                      const st = useToolStore.getState();
                      void updateColorRangeSliders(
                        st.colorRangeTolerance,
                        st.colorRangeSoftness,
                        false,
                      );
                    }}
                  />
                </>
              )}

              {tool === 'selectBrush' && <SelectBrushGroup />}

              {tool === 'softBrush' && <SoftBrushGroup />}
              {tool === 'pen' && <BrushGroup />}
              {tool === 'eraser' && <EraserGroup indexed={indexed} />}
              {tool === 'pen' && !indexed && (
                <Segmented
                  label={t.blend}
                  value={blend}
                  options={[
                    { value: 'over', label: t.blendOver },
                    { value: 'replace', label: t.blendReplace },
                  ]}
                  onChange={tools.setBlend}
                />
              )}
              {tool === 'gradient' && <GradientGroup />}
              {(tool === 'spotHeal' || tool === 'healBrush') && <HealGroup tool={tool} />}
              {tool === 'cloneStamp' && <CloneStampGroup />}
              {(tool === 'smudge' || tool === 'blur' || tool === 'sharpen') && (
                <TextureRetouchGroup tool={tool} />
              )}
              {(tool === 'dodge' || tool === 'burn') && <ToneRetouchGroup tool={tool} />}
              {tool === 'sponge' && <SpongeGroup />}
              {tool === 'text' && <TextGroup compareDisabled={compareHold} />}
              {isShapeTool(tool) && <VectorShapeGroup tool={tool} compareDisabled={compareHold} />}
              {tool === 'vectorPen' && <VectorPenGroup compareDisabled={compareHold} />}
              {tool === 'fill' && (
                <>
                  {!indexed && (
                    <NumberField
                      label={t.tolerance}
                      value={tolerance}
                      min={0}
                      max={255}
                      onChange={tools.setTolerance}
                    />
                  )}
                  <Segmented
                    label={t.connectivity}
                    value={connectivity}
                    options={[
                      { value: 'four', label: t.four },
                      { value: 'eight', label: t.eight },
                    ]}
                    onChange={tools.setConnectivity}
                  />
                  <label className={styles.switchLabel}>
                    <Switch checked={contiguous} onChange={tools.setContiguous} />
                    {t.contiguous}
                  </label>
                </>
              )}
              {(tool === 'pen' || tool === 'fill' || tool === 'eyedropper') && <ColorGroup />}
              {tool === 'eyedropper' && <span className={styles.hint}>{t.eyedropperHint}</span>}
              {tool === 'hand' && <span className={styles.hint}>{t.handHint}</span>}
              {indexed && (tool === 'pen' || tool === 'fill') && (
                <span className={styles.hint}>{t.indexedHint}</span>
              )}
              {showOverlayToggle && (
                <>
                  <span className={styles.capDivider} aria-hidden="true" />
                  <MaskOverlayToggle />
                </>
              )}
            </>
          )}
        </fieldset>
      </div>
    </div>
  );
}
