import { useId } from 'react';
import { MinusIcon } from '../../../../components/icons/MinusIcon';
import { PlusIcon } from '../../../../components/icons/PlusIcon';
import { Segmented } from '../../../../components/Segmented/Segmented';
import { Switch } from '../../../../components/Switch/Switch';
import { editor } from '../../../../i18n/ja/editor';
import { formatCount } from '../../../../lib/format';
import editorStyles from '../../Editor.module.css';
import styles from '../ToolCapsule.module.css';
import { BrushDetailPopover } from '../BrushDetailPopover';
import { GradientStopPopover } from '../GradientStopPopover';
import { useImageStore } from '../imageStore';
import {
  BRUSH_MAX,
  BRUSH_MIN,
  GRADIENT_KINDS,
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
} from '../toolStore';
import { CompactColorSwatch, NumberField } from './CapsulePrimitives';

const t = editor;

/** ブラシの形・大きさ・ピクセルパーフェクト（ペン・消しゴム）。 */
export function BrushGroup() {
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
          className={editorStyles.iconButton}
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
          className={editorStyles.iconButton}
          aria-label={t.withKey(t.larger, ']')}
          title={t.withKey(t.larger, ']')}
          disabled={size >= BRUSH_MAX}
          onClick={() => tools.stepSize(1)}
        >
          <PlusIcon size={14} strokeWidth={2} />
        </button>
      </span>
      <label className={editorStyles.switchLabel}>
        <Switch checked={pixelPerfect} onChange={tools.setPixelPerfect} />
        {t.pixelPerfect}
      </label>
    </>
  );
}

/** 柔らかいブラシの下部カプセル設定（［色］・大きさ 1..512・硬さ 0..100%・不透明度 1..100%・［詳細 ▾］。M23 段 5）。 */
export function SoftBrushGroup() {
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
export function EraserGroup({ indexed }: { indexed: boolean }) {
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

/** グラデーションの下部カプセル設定（［線形｜円形｜角度］・ミニバー＋ストップ編集・不透明度・［詳細 ▾］。M23 段 5）。 */
export function GradientGroup() {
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
export function HealGroup({ tool }: { tool: 'spotHeal' | 'healBrush' }) {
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
export function CloneStampGroup() {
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
export function TextureRetouchGroup({ tool }: { tool: 'smudge' | 'blur' | 'sharpen' }) {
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
export function ToneRetouchGroup({ tool }: { tool: 'dodge' | 'burn' }) {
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
          className={editorStyles.capSelect}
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
export function SpongeGroup() {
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
          className={editorStyles.capSelect}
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
