import { useId, useMemo, useState } from 'react';

import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { editor } from '../../../i18n/ja/editor';
import type { EditLayerSummaryDto } from '../../../ipc/edit';
import editorStyles from '../Editor.module.css';
import styles from './VectorTextPanes.module.css';
import { useEditorStore } from '../editorStore';
import { NumberInput } from '../ParamFields';
import { toHex } from './color';
import { ColorPicker, Swatch } from './ColorPicker';
import {
  DEFAULT_DROP_SHADOW_EFFECT,
  DEFAULT_INNER_GLOW_EFFECT,
  DEFAULT_OUTER_GLOW_EFFECT,
  DEFAULT_STROKE_EFFECT,
  EFFECT_BLUR_MAX,
  EFFECT_BLUR_MIN,
  EFFECT_OPACITY_MAX,
  EFFECT_OPACITY_MIN,
  EFFECT_SHADOW_OFFSET_MAX,
  EFFECT_SHADOW_OFFSET_MIN,
  EFFECT_SPREAD_MAX,
  EFFECT_SPREAD_MIN,
  EFFECT_STROKE_POSITIONS,
  EFFECT_STROKE_WIDTH_MAX,
  EFFECT_STROKE_WIDTH_MIN,
  type EffectStrokePosition,
  type LayerEffectsParams,
  parseLayerEffectsParams,
} from './effectsParams';
import {
  cancelLayerEffectsPreview,
  commitLayerEffects,
  previewLayerEffects,
  removeLayerEffectsFromLayer,
  sealLayerEffects,
  useImageStore,
  wrapMaskedLayerForEffects,
} from './imageStore';
import { isLayerEffectivelyLocked, maskedSilhouetteEffectsState } from './layerTree';
import { TextRangeSlider } from './TextRangeSlider';
import { useToolStore } from './toolStore';

const t = editor;

type EffectColorTarget = 'stroke' | 'dropShadow' | 'outerGlow' | 'innerGlow' | null;

export interface ImageEffectsPaneProps {
  layer: EditLayerSummaryDto;
  /** 比較ホールド中など外部都合による一時操作無効化。 */
  disabled?: boolean;
}

/**
 * 案 L4 フローティング編集パネル「効果」タブの内側本体（M25 段 6）。
 *
 * - 境界線（外側／中央／内側）・ドロップシャドウ・外側光彩・内側光彩の 4 効果を個別 ON/OFF とスライダーで
 *   ライブ仮更新（`setLayerEffects(preview → step)`、0px ドリフト補償）する。
 * - 全 `<ColorPicker>` は `inline`（`.textColorBlock` 縦積み）、全スライダーは `TextRangeSlider` を共通利用。
 * - 調整レイヤー・通過グループには本タブを表示しない（`availableFloatingTabs` で除外済み）。
 */
export function ImageEffectsPane({ layer, disabled = false }: ImageEffectsPaneProps) {
  const doc = useEditorStore((s) => s.doc);
  const view = useImageStore((s) => s.view);
  const recent = useToolStore((s) => s.recent);
  const colorSpace = view?.colorSpace ?? 'srgb';
  const locked = isLayerEffectivelyLocked(view?.layers, layer);
  const isDisabled = locked || disabled;

  const [colorOpen, setColorOpen] = useState<EffectColorTarget>(null);
  const [prevDisabled, setPrevDisabled] = useState(isDisabled);
  if (isDisabled !== prevDisabled) {
    setPrevDisabled(isDisabled);
    if (isDisabled && colorOpen !== null) {
      setColorOpen(null);
    }
  }

  const strokeWId = useId();
  const strokeOpId = useId();
  const dsXId = useId();
  const dsYId = useId();
  const dsBlurId = useId();
  const dsSpreadId = useId();
  const dsOpId = useId();
  const ogBlurId = useId();
  const ogSpreadId = useId();
  const ogOpId = useId();
  const igBlurId = useId();
  const igChokeId = useId();
  const igOpId = useId();

  const effectsNode = layer.effectsNode != null ? (doc.nodes[layer.effectsNode] ?? null) : null;
  const nodeDisabled = effectsNode !== null && !effectsNode.enabled;
  const params = useMemo(() => parseLayerEffectsParams(effectsNode?.params), [effectsNode?.params]);
  const silhouetteState = useMemo(
    () => maskedSilhouetteEffectsState(view?.layers, layer),
    [view?.layers, layer],
  );

  const applyEffects = (
    next: LayerEffectsParams,
    mode: 'preview' | 'merge' | 'step' = 'step',
  ): number | null => {
    if (isDisabled) return null;
    if (mode === 'preview') {
      previewLayerEffects(layer.id, next);
      return null;
    }
    return commitLayerEffects(layer.id, next, mode);
  };

  const stroke = params.stroke;
  const dropShadow = params.dropShadow;
  const outerGlow = params.outerGlow;
  const innerGlow = params.innerGlow;

  const content = (
    <div className={styles.textPane} data-effects-pane="true">
      {locked && <span className={styles.lockedBadge}>{t.layers.lockedBadge}</span>}
      {nodeDisabled && (
        <div className={styles.textNoticeBox} role="status">
          {t.effects.disabledNodeNote}
        </div>
      )}
      {silhouetteState?.kind === 'eligible' && (
        <div className={styles.silhouetteCallout} data-silhouette-fx-state="eligible">
          <p className={styles.silhouetteCalloutText}>{t.effects.maskedSilhouetteHint}</p>
          <p className={styles.silhouetteCalloutNote}>{t.effects.maskedSilhouetteCaveat}</p>
          <button
            type="button"
            className={editorStyles.capBtn}
            disabled={isDisabled}
            onClick={() => wrapMaskedLayerForEffects(layer.id)}
          >
            {t.effects.wrapMaskedSilhouetteBtn}
          </button>
        </div>
      )}
      {silhouetteState?.kind === 'wrappedGroupReady' && (
        <div
          className={styles.textNoticeBox}
          role="status"
          data-silhouette-fx-state="wrappedGroupReady"
        >
          {t.effects.maskedSilhouetteGroupReadyNote}
        </div>
      )}
      {silhouetteState?.kind === 'wrappedGroupActive' && (
        <div
          className={styles.textNoticeBox}
          role="status"
          data-silhouette-fx-state="wrappedGroupActive"
        >
          {t.effects.maskedSilhouetteActiveNote}
        </div>
      )}
      {silhouetteState?.kind === 'wrappedGroupDisabled' && (
        <div
          className={styles.textNoticeBox}
          role="status"
          data-silhouette-fx-state="wrappedGroupDisabled"
        >
          {t.effects.maskedSilhouetteGroupDisabledNote}
        </div>
      )}
      {silhouetteState?.kind === 'ineligibleMasked' && (
        <div
          className={styles.textNoticeBox}
          role="status"
          data-silhouette-fx-state="ineligibleMasked"
        >
          {t.effects.maskedSilhouetteIneligible[silhouetteState.reason]}
        </div>
      )}

      {/* 1. 境界線 */}
      <section className={styles.effectCard} data-effect-section="stroke">
        <div className={styles.effectHead}>
          <span className={styles.effectTitle}>{t.effects.stroke}</span>
          <Switch
            checked={Boolean(stroke?.enabled)}
            aria-label={t.effects.toggleEffectLabel(t.effects.stroke)}
            disabled={isDisabled}
            onChange={(on) => {
              if (!on && colorOpen === 'stroke') setColorOpen(null);
              const nextStroke = on
                ? { ...(stroke ?? DEFAULT_STROKE_EFFECT), enabled: true }
                : stroke
                  ? { ...stroke, enabled: false }
                  : null;
              applyEffects({ ...params, stroke: nextStroke }, 'step');
            }}
          />
        </div>
        {stroke?.enabled && (
          <div className={styles.effectBody}>
            <div className={editorStyles.paramRow}>
              <span className={editorStyles.paramLabel}>{t.effects.position}</span>
              <Segmented<EffectStrokePosition>
                label={t.effects.position}
                value={stroke.position}
                disabled={isDisabled}
                options={EFFECT_STROKE_POSITIONS.map((p) => ({
                  value: p,
                  label: t.effects.positions[p],
                }))}
                onChange={(position) =>
                  applyEffects({ ...params, stroke: { ...stroke, position } }, 'step')
                }
              />
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={strokeWId} className={editorStyles.paramLabel}>
                {t.effects.width}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.stroke} ${t.effects.width}`}
                  min={EFFECT_STROKE_WIDTH_MIN}
                  max={EFFECT_STROKE_WIDTH_MAX}
                  step={1}
                  disabled={isDisabled}
                  value={stroke.width}
                  scopeKey={`${layer.id}:fx:strokeW`}
                  onPreview={(v) =>
                    applyEffects({ ...params, stroke: { ...stroke, width: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, stroke: { ...stroke, width: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, stroke: { ...stroke, width: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={strokeWId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={stroke.width}
                  min={EFFECT_STROKE_WIDTH_MIN}
                  max={EFFECT_STROKE_WIDTH_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, stroke: { ...stroke, width: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={strokeOpId} className={editorStyles.paramLabel}>
                {t.effects.opacity}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.stroke} ${t.effects.opacity}`}
                  min={EFFECT_OPACITY_MIN}
                  max={EFFECT_OPACITY_MAX}
                  step={1}
                  disabled={isDisabled}
                  value={stroke.opacity}
                  scopeKey={`${layer.id}:fx:strokeOp`}
                  onPreview={(v) =>
                    applyEffects({ ...params, stroke: { ...stroke, opacity: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, stroke: { ...stroke, opacity: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, stroke: { ...stroke, opacity: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={strokeOpId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={stroke.opacity}
                  min={EFFECT_OPACITY_MIN}
                  max={EFFECT_OPACITY_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, stroke: { ...stroke, opacity: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>%</span>
              </div>
            </div>
            <div className={styles.textColorBlock}>
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.effects.color}</span>
                <Swatch
                  color={{ rgba: stroke.color, index: null }}
                  colorSpace={colorSpace}
                  disabled={isDisabled}
                  label={t.effects.colorLabel(t.effects.stroke, toHex(stroke.color))}
                  pressed={colorOpen === 'stroke'}
                  onClick={() => setColorOpen((v) => (v === 'stroke' ? null : 'stroke'))}
                />
              </div>
              {colorOpen === 'stroke' && !isDisabled && (
                <ColorPicker
                  color={{ rgba: stroke.color, index: null }}
                  colorSpace={colorSpace}
                  recent={recent}
                  inline
                  label={t.effects.stroke}
                  onChange={(c) =>
                    applyEffects({ ...params, stroke: { ...stroke, color: [...c.rgba] } }, 'merge')
                  }
                  onClose={() => {
                    setColorOpen(null);
                    sealLayerEffects();
                  }}
                />
              )}
            </div>
          </div>
        )}
      </section>

      {/* 2. ドロップシャドウ */}
      <section className={styles.effectCard} data-effect-section="dropShadow">
        <div className={styles.effectHead}>
          <span className={styles.effectTitle}>{t.effects.dropShadow}</span>
          <Switch
            checked={Boolean(dropShadow?.enabled)}
            aria-label={t.effects.toggleEffectLabel(t.effects.dropShadow)}
            disabled={isDisabled}
            onChange={(on) => {
              if (!on && colorOpen === 'dropShadow') setColorOpen(null);
              const nextDs = on
                ? { ...(dropShadow ?? DEFAULT_DROP_SHADOW_EFFECT), enabled: true }
                : dropShadow
                  ? { ...dropShadow, enabled: false }
                  : null;
              applyEffects({ ...params, dropShadow: nextDs }, 'step');
            }}
          />
        </div>
        {dropShadow?.enabled && (
          <div className={styles.effectBody}>
            <div className={editorStyles.paramRow}>
              <label htmlFor={dsXId} className={editorStyles.paramLabel}>
                {t.effects.offsetX}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.dropShadow} ${t.effects.offsetX}`}
                  min={-100}
                  max={100}
                  step={1}
                  disabled={isDisabled}
                  value={Math.max(-100, Math.min(100, dropShadow.offsetX))}
                  scopeKey={`${layer.id}:fx:dsX`}
                  onPreview={(v) =>
                    applyEffects(
                      { ...params, dropShadow: { ...dropShadow, offsetX: v } },
                      'preview',
                    )
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, offsetX: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, offsetX: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={dsXId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={dropShadow.offsetX}
                  min={EFFECT_SHADOW_OFFSET_MIN}
                  max={EFFECT_SHADOW_OFFSET_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, offsetX: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={dsYId} className={editorStyles.paramLabel}>
                {t.effects.offsetY}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.dropShadow} ${t.effects.offsetY}`}
                  min={-100}
                  max={100}
                  step={1}
                  disabled={isDisabled}
                  value={Math.max(-100, Math.min(100, dropShadow.offsetY))}
                  scopeKey={`${layer.id}:fx:dsY`}
                  onPreview={(v) =>
                    applyEffects(
                      { ...params, dropShadow: { ...dropShadow, offsetY: v } },
                      'preview',
                    )
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, offsetY: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, offsetY: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={dsYId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={dropShadow.offsetY}
                  min={EFFECT_SHADOW_OFFSET_MIN}
                  max={EFFECT_SHADOW_OFFSET_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, offsetY: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={dsBlurId} className={editorStyles.paramLabel}>
                {t.effects.blur}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.dropShadow} ${t.effects.blur}`}
                  min={EFFECT_BLUR_MIN}
                  max={100}
                  step={1}
                  disabled={isDisabled}
                  value={Math.min(100, dropShadow.blur)}
                  scopeKey={`${layer.id}:fx:dsBlur`}
                  onPreview={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, blur: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, blur: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, blur: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={dsBlurId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={dropShadow.blur}
                  min={EFFECT_BLUR_MIN}
                  max={EFFECT_BLUR_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, blur: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={dsSpreadId} className={editorStyles.paramLabel}>
                {t.effects.spread}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.dropShadow} ${t.effects.spread}`}
                  min={EFFECT_SPREAD_MIN}
                  max={EFFECT_SPREAD_MAX}
                  step={1}
                  disabled={isDisabled}
                  value={dropShadow.spread}
                  scopeKey={`${layer.id}:fx:dsSpread`}
                  onPreview={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, spread: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, spread: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, spread: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={dsSpreadId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={dropShadow.spread}
                  min={EFFECT_SPREAD_MIN}
                  max={EFFECT_SPREAD_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, spread: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={dsOpId} className={editorStyles.paramLabel}>
                {t.effects.opacity}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.dropShadow} ${t.effects.opacity}`}
                  min={EFFECT_OPACITY_MIN}
                  max={EFFECT_OPACITY_MAX}
                  step={1}
                  disabled={isDisabled}
                  value={dropShadow.opacity}
                  scopeKey={`${layer.id}:fx:dsOp`}
                  onPreview={(v) =>
                    applyEffects(
                      { ...params, dropShadow: { ...dropShadow, opacity: v } },
                      'preview',
                    )
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, opacity: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, opacity: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={dsOpId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={dropShadow.opacity}
                  min={EFFECT_OPACITY_MIN}
                  max={EFFECT_OPACITY_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, dropShadow: { ...dropShadow, opacity: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>%</span>
              </div>
            </div>
            <div className={styles.textColorBlock}>
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.effects.color}</span>
                <Swatch
                  color={{ rgba: dropShadow.color, index: null }}
                  colorSpace={colorSpace}
                  disabled={isDisabled}
                  label={t.effects.colorLabel(t.effects.dropShadow, toHex(dropShadow.color))}
                  pressed={colorOpen === 'dropShadow'}
                  onClick={() => setColorOpen((v) => (v === 'dropShadow' ? null : 'dropShadow'))}
                />
              </div>
              {colorOpen === 'dropShadow' && !isDisabled && (
                <ColorPicker
                  color={{ rgba: dropShadow.color, index: null }}
                  colorSpace={colorSpace}
                  recent={recent}
                  inline
                  label={t.effects.dropShadow}
                  onChange={(c) =>
                    applyEffects(
                      { ...params, dropShadow: { ...dropShadow, color: [...c.rgba] } },
                      'merge',
                    )
                  }
                  onClose={() => {
                    setColorOpen(null);
                    sealLayerEffects();
                  }}
                />
              )}
            </div>
          </div>
        )}
      </section>

      {/* 3. 外側光彩 */}
      <section className={styles.effectCard} data-effect-section="outerGlow">
        <div className={styles.effectHead}>
          <span className={styles.effectTitle}>{t.effects.outerGlow}</span>
          <Switch
            checked={Boolean(outerGlow?.enabled)}
            aria-label={t.effects.toggleEffectLabel(t.effects.outerGlow)}
            disabled={isDisabled}
            onChange={(on) => {
              if (!on && colorOpen === 'outerGlow') setColorOpen(null);
              const nextOg = on
                ? { ...(outerGlow ?? DEFAULT_OUTER_GLOW_EFFECT), enabled: true }
                : outerGlow
                  ? { ...outerGlow, enabled: false }
                  : null;
              applyEffects({ ...params, outerGlow: nextOg }, 'step');
            }}
          />
        </div>
        {outerGlow?.enabled && (
          <div className={styles.effectBody}>
            <div className={editorStyles.paramRow}>
              <label htmlFor={ogBlurId} className={editorStyles.paramLabel}>
                {t.effects.blur}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.outerGlow} ${t.effects.blur}`}
                  min={EFFECT_BLUR_MIN}
                  max={100}
                  step={1}
                  disabled={isDisabled}
                  value={Math.min(100, outerGlow.blur)}
                  scopeKey={`${layer.id}:fx:ogBlur`}
                  onPreview={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, blur: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, blur: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, blur: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={ogBlurId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={outerGlow.blur}
                  min={EFFECT_BLUR_MIN}
                  max={EFFECT_BLUR_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, blur: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={ogSpreadId} className={editorStyles.paramLabel}>
                {t.effects.spread}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.outerGlow} ${t.effects.spread}`}
                  min={EFFECT_SPREAD_MIN}
                  max={EFFECT_SPREAD_MAX}
                  step={1}
                  disabled={isDisabled}
                  value={outerGlow.spread}
                  scopeKey={`${layer.id}:fx:ogSpread`}
                  onPreview={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, spread: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, spread: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, spread: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={ogSpreadId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={outerGlow.spread}
                  min={EFFECT_SPREAD_MIN}
                  max={EFFECT_SPREAD_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, spread: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={ogOpId} className={editorStyles.paramLabel}>
                {t.effects.opacity}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.outerGlow} ${t.effects.opacity}`}
                  min={EFFECT_OPACITY_MIN}
                  max={EFFECT_OPACITY_MAX}
                  step={1}
                  disabled={isDisabled}
                  value={outerGlow.opacity}
                  scopeKey={`${layer.id}:fx:ogOp`}
                  onPreview={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, opacity: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, opacity: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, opacity: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={ogOpId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={outerGlow.opacity}
                  min={EFFECT_OPACITY_MIN}
                  max={EFFECT_OPACITY_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, outerGlow: { ...outerGlow, opacity: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>%</span>
              </div>
            </div>
            <div className={styles.textColorBlock}>
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.effects.color}</span>
                <Swatch
                  color={{ rgba: outerGlow.color, index: null }}
                  colorSpace={colorSpace}
                  disabled={isDisabled}
                  label={t.effects.colorLabel(t.effects.outerGlow, toHex(outerGlow.color))}
                  pressed={colorOpen === 'outerGlow'}
                  onClick={() => setColorOpen((v) => (v === 'outerGlow' ? null : 'outerGlow'))}
                />
              </div>
              {colorOpen === 'outerGlow' && !isDisabled && (
                <ColorPicker
                  color={{ rgba: outerGlow.color, index: null }}
                  colorSpace={colorSpace}
                  recent={recent}
                  inline
                  label={t.effects.outerGlow}
                  onChange={(c) =>
                    applyEffects(
                      { ...params, outerGlow: { ...outerGlow, color: [...c.rgba] } },
                      'merge',
                    )
                  }
                  onClose={() => {
                    setColorOpen(null);
                    sealLayerEffects();
                  }}
                />
              )}
            </div>
          </div>
        )}
      </section>

      {/* 4. 内側光彩 */}
      <section className={styles.effectCard} data-effect-section="innerGlow">
        <div className={styles.effectHead}>
          <span className={styles.effectTitle}>{t.effects.innerGlow}</span>
          <Switch
            checked={Boolean(innerGlow?.enabled)}
            aria-label={t.effects.toggleEffectLabel(t.effects.innerGlow)}
            disabled={isDisabled}
            onChange={(on) => {
              if (!on && colorOpen === 'innerGlow') setColorOpen(null);
              const nextIg = on
                ? { ...(innerGlow ?? DEFAULT_INNER_GLOW_EFFECT), enabled: true }
                : innerGlow
                  ? { ...innerGlow, enabled: false }
                  : null;
              applyEffects({ ...params, innerGlow: nextIg }, 'step');
            }}
          />
        </div>
        {innerGlow?.enabled && (
          <div className={styles.effectBody}>
            <div className={editorStyles.paramRow}>
              <label htmlFor={igBlurId} className={editorStyles.paramLabel}>
                {t.effects.blur}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.innerGlow} ${t.effects.blur}`}
                  min={EFFECT_BLUR_MIN}
                  max={100}
                  step={1}
                  disabled={isDisabled}
                  value={Math.min(100, innerGlow.blur)}
                  scopeKey={`${layer.id}:fx:igBlur`}
                  onPreview={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, blur: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, blur: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, blur: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={igBlurId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={innerGlow.blur}
                  min={EFFECT_BLUR_MIN}
                  max={EFFECT_BLUR_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, blur: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={igChokeId} className={editorStyles.paramLabel}>
                {t.effects.choke}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.innerGlow} ${t.effects.choke}`}
                  min={EFFECT_SPREAD_MIN}
                  max={EFFECT_SPREAD_MAX}
                  step={1}
                  disabled={isDisabled}
                  value={innerGlow.choke}
                  scopeKey={`${layer.id}:fx:igChoke`}
                  onPreview={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, choke: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, choke: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, choke: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={igChokeId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={innerGlow.choke}
                  min={EFFECT_SPREAD_MIN}
                  max={EFFECT_SPREAD_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, choke: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
            <div className={editorStyles.paramRow}>
              <label htmlFor={igOpId} className={editorStyles.paramLabel}>
                {t.effects.opacity}
              </label>
              <div className={editorStyles.paramControls}>
                <TextRangeSlider
                  ariaLabel={`${t.effects.innerGlow} ${t.effects.opacity}`}
                  min={EFFECT_OPACITY_MIN}
                  max={EFFECT_OPACITY_MAX}
                  step={1}
                  disabled={isDisabled}
                  value={innerGlow.opacity}
                  scopeKey={`${layer.id}:fx:igOp`}
                  onPreview={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, opacity: v } }, 'preview')
                  }
                  onCommit={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, opacity: v } }, 'step')
                  }
                  onMerge={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, opacity: v } }, 'merge')
                  }
                  onCancel={() => cancelLayerEffectsPreview()}
                  onSeal={sealLayerEffects}
                />
                <NumberInput
                  id={igOpId}
                  className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                  value={innerGlow.opacity}
                  min={EFFECT_OPACITY_MIN}
                  max={EFFECT_OPACITY_MAX}
                  integer
                  disabled={isDisabled}
                  onValue={(v) =>
                    applyEffects({ ...params, innerGlow: { ...innerGlow, opacity: v } }, 'merge')
                  }
                  onSeal={sealLayerEffects}
                />
                <span className={editorStyles.paramUnit}>%</span>
              </div>
            </div>
            <div className={styles.textColorBlock}>
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.effects.color}</span>
                <Swatch
                  color={{ rgba: innerGlow.color, index: null }}
                  colorSpace={colorSpace}
                  disabled={isDisabled}
                  label={t.effects.colorLabel(t.effects.innerGlow, toHex(innerGlow.color))}
                  pressed={colorOpen === 'innerGlow'}
                  onClick={() => setColorOpen((v) => (v === 'innerGlow' ? null : 'innerGlow'))}
                />
              </div>
              {colorOpen === 'innerGlow' && !isDisabled && (
                <ColorPicker
                  color={{ rgba: innerGlow.color, index: null }}
                  colorSpace={colorSpace}
                  recent={recent}
                  inline
                  label={t.effects.innerGlow}
                  onChange={(c) =>
                    applyEffects(
                      { ...params, innerGlow: { ...innerGlow, color: [...c.rgba] } },
                      'merge',
                    )
                  }
                  onClose={() => {
                    setColorOpen(null);
                    sealLayerEffects();
                  }}
                />
              )}
            </div>
          </div>
        )}
      </section>

      {layer.effectsNode != null && (
        <>
          <div className={styles.detailDivider} />
          <button
            type="button"
            className={editorStyles.capBtn}
            disabled={isDisabled}
            onClick={() => removeLayerEffectsFromLayer(layer.id)}
          >
            {t.effects.removeAllBtn}
          </button>
        </>
      )}
    </div>
  );

  if (isDisabled) {
    return (
      <fieldset className={editorStyles.lockedFieldset} disabled inert aria-disabled="true">
        {content}
      </fieldset>
    );
  }
  return content;
}
