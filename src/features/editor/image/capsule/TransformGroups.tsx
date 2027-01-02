import { type KeyboardEvent as ReactKeyboardEvent, type ReactNode, useId, useRef } from 'react';
import { LinkIcon } from '../../../../components/icons/LinkIcon';
import { LiquifyBloatIcon } from '../../../../components/icons/LiquifyBloatIcon';
import { LiquifyIcon } from '../../../../components/icons/LiquifyIcon';
import { LiquifyPinchIcon } from '../../../../components/icons/LiquifyPinchIcon';
import { LiquifyPushIcon } from '../../../../components/icons/LiquifyPushIcon';
import { LiquifyReconstructIcon } from '../../../../components/icons/LiquifyReconstructIcon';
import { PlusIcon } from '../../../../components/icons/PlusIcon';
import { Segmented } from '../../../../components/Segmented/Segmented';
import { editor } from '../../../../i18n/ja/editor';
import type { EditLayerInterpolationDto, EditPerspectiveModeDto } from '../../../../ipc/edit';
import { isImeKey } from '../../../../lib/ime';
import editorStyles from '../../Editor.module.css';
import styles from '../ToolCapsule.module.css';
import { useEditorStore } from '../../editorStore';
import {
  decomposeCanvasQuad,
  quadToCanvas,
  WARP_PRESETS,
  type WarpPresetId,
} from '../freeTransformMath';
import {
  applyLayerTransformFields,
  cancelCrop,
  cancelFreeTransform,
  cancelPerspective,
  confirmCrop,
  confirmFreeTransform,
  confirmPerspective,
  isMultiFrameImage,
  openAddImageLayerPicker,
  sealLayerTransform,
  setCropRect,
  setFreeTransformWarpPreset,
  setLayerInterpolation,
  switchFreeTransformMode,
  switchPerspectiveMode,
  updateFreeTransformField,
  updatePerspectiveSliders,
  useImageStore,
} from '../imageStore';
import { LiquifyDetailPopover } from '../LiquifyDetailPopover';
import { PerspectiveDetailPopover } from '../PerspectiveDetailPopover';
import { TransformDetailPopover } from '../TransformDetailPopover';
import {
  LAYER_DIM_MAX,
  LAYER_DIM_MIN,
  LAYER_OFFSET_MAX,
  LAYER_OFFSET_MIN,
  resizeFieldsKeepingRatio,
  resolveLayerTransformTarget,
} from '../layerTransform';
import { LIQUIFY_SUBTOOLS, SOFT_BRUSH_MAX, SOFT_BRUSH_MIN, useToolStore } from '../toolStore';
import type { LiquifySubtool } from '../liquifyStream';
import { NumberField } from './CapsulePrimitives';

const t = editor;

/** 移動・軸平行拡大縮小ツール（V）の下部カプセル設定（X/Y/W/H・比率ロック・補間・画像レイヤー追加。M22 段 5）。 */
export function MoveGroup() {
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
            className={`${editorStyles.capBtn} ${editorStyles.capBtnCompact}`}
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
export function CropGroup() {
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
      <button type="button" className={editorStyles.pill} onClick={cancelCrop}>
        {t.cropCancel}
      </button>
      <button
        type="button"
        className={`${editorStyles.pill} ${editorStyles.pillPrimary}`}
        disabled={!b}
        onClick={confirmCrop}
      >
        {t.cropApply}
      </button>
    </>
  );
}

/** 自由変形（⌘T）・ワープの下部ガラスカプセル（M24 段 5。承認モック `ImageTransform.html` 準拠）。 */
export function FreeTransformGroup() {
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
        className={editorStyles.segmented}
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
          className={editorStyles.segButton}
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
          className={editorStyles.segButton}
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
              className={editorStyles.capSelect}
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

      <button type="button" className={editorStyles.capBtn} onClick={() => cancelFreeTransform()}>
        {t.transform.cancel}
      </button>
      <button
        type="button"
        className={`${editorStyles.capBtn} ${editorStyles.capBtnPrimary}`}
        onClick={() => confirmFreeTransform()}
      >
        {t.transform.apply}
      </button>
    </>
  );
}

/** 遠近の補正（⇧C）の下部ガラスカプセル（M24 段 6。承認モック `ImageTransform.html` 準拠）。 */
export function PerspectiveGroup() {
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
        className={editorStyles.segmented}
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
          className={editorStyles.segButton}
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
          className={editorStyles.segButton}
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

      <button type="button" className={editorStyles.capBtn} onClick={() => cancelPerspective()}>
        {t.transform.cancel}
      </button>
      <button
        type="button"
        className={`${editorStyles.capBtn} ${editorStyles.capBtnPrimary}`}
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

/** ゆがみ（Y）の下部ガラスカプセル（5 ツールアイコンセグメント・大きさ・強さ・［詳細 ▾］。M24 段 6）。 */
export function LiquifyGroup() {
  const subtool = useToolStore((s) => s.liquifySubtool);
  const size = useToolStore((s) => s.liquifySize);
  const strength = useToolStore((s) => s.liquifyStrength);
  const tools = useToolStore.getState();

  return (
    <>
      <div className={editorStyles.iconSeg} role="group" aria-label={t.transform.liquifyToolsLabel}>
        {LIQUIFY_SUBTOOLS.map((id) => {
          const label = t.transform.liquifySubtools[id];
          const title = id === 'twirl' ? t.transform.liquifyTwirlTitle : label;
          return (
            <button
              key={id}
              type="button"
              className={editorStyles.iconSegBtn}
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
