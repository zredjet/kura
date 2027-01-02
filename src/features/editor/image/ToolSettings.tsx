import { useLayoutEffect, useRef } from 'react';
import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { editor } from '../../../i18n/ja/editor';
import editorStyles from '../Editor.module.css';
import styles from './ToolCapsule.module.css';
import { useEditorStore } from '../editorStore';
import { cssColor, toHex } from './color';
import {
  cancelWhiteBalancePick,
  isMultiFrameImage,
  stopMaskPaintMode,
  syncStageFocus,
  targetPixelFormat,
  updateColorRangeSliders,
  useImageStore,
} from './imageStore';
import { MlQuickPopover } from './MlQuickPopover';
import { isSelectionTool, isShapeTool, useToolStore } from './toolStore';
import { ColorGroup, FrameGroup, NumberField } from './capsule/CapsulePrimitives';
import {
  BrushGroup,
  CloneStampGroup,
  EraserGroup,
  GradientGroup,
  HealGroup,
  SoftBrushGroup,
  SpongeGroup,
  TextureRetouchGroup,
  ToneRetouchGroup,
} from './capsule/PaintRetouchGroups';
import {
  MaskOverlayToggle,
  MaskOverlayToneButton,
  SelectBrushGroup,
  SelectionActionRow,
  SelectionCombineGroup,
  SelectSamGroup,
  SelectSubjectGroup,
} from './capsule/SelectionGroups';
import { TextGroup } from './capsule/TextGroup';
import {
  CropGroup,
  FreeTransformGroup,
  LiquifyGroup,
  MoveGroup,
  PerspectiveGroup,
} from './capsule/TransformGroups';
import { VectorPenGroup } from './capsule/VectorPenGroup';
import { VectorShapeGroup } from './capsule/VectorShapeGroup';

const t = editor;

/**
 * 下のガラスのカプセル（再生バーの位置。M21 案 2A コンテキスト 2 段構成）：
 * - 上段（選択範囲あり・切り抜き／自由変形・ワープ／遠近の補正／WB スポイト外のときのみ）：選択アクションバー（調整・効果 / 塗る / 消す / 変形 / 切り抜く｜整える / 反転 / 解除）
 * - 下段：今のツールの設定（選択 7 ツール・ゆがみ等では選択あり時に右端へ［オーバーレイ］(Q) を同居、遠近の補正中はオーバーレイトグルも抑止）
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
  const isRecipeMode = useEditorStore((s) => s.recipe !== null);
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
      className={editorStyles.capsule}
      data-editor-capsule=""
      role="toolbar"
      aria-label={t.toolSettings}
      onPointerDownCapture={(e) => {
        if (e.button === 0) syncIfNonInput(e.target, e.currentTarget);
      }}
      onClickCapture={(e) => syncIfNonInput(e.target, e.currentTarget)}
    >
      {showActionRow && <SelectionActionRow disabled={mlBusy || compareHold} />}
      <div className={editorStyles.capsuleRow}>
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
                className={editorStyles.pill}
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
                className={`${editorStyles.pill} ${editorStyles.pillPrimary}`}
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
                  <label className={editorStyles.switchLabel}>
                    <Switch checked={selectionAntialias} onChange={tools.setSelectionAntialias} />
                    {t.selection.antialias}
                  </label>
                  <MlQuickPopover disabled={mlBusy || compareHold || multiFrame} />
                </>
              )}

              {tool === 'selectSubject' && (
                <SelectSubjectGroup disabled={mlBusy || compareHold || multiFrame} />
              )}

              {tool === 'sam' && (
                <SelectSamGroup disabled={mlBusy || compareHold || multiFrame || isRecipeMode} />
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
                  <label className={editorStyles.switchLabel} title={t.contiguous}>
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
                  <label className={editorStyles.switchLabel}>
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
