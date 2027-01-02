import { useMemo, useState } from 'react';
import { editor } from '../../../../i18n/ja/editor';
import editorStyles from '../../Editor.module.css';
import styles from '../ToolCapsule.module.css';
import { useEditorStore } from '../../editorStore';
import { toHex } from '../color';
import { ColorPicker, Swatch } from '../ColorPicker';
import {
  buildDefaultShapeParams,
  commitLayerShape,
  deleteSelectedPenAnchor,
  previewLayerShape,
  sealLayerShape,
  startPenNewSubpathOnLayer,
  togglePenSubpathClosed,
  updatePenCreateDraft,
  useImageStore,
} from '../imageStore';
import { PenDetailPopover } from '../PenDetailPopover';
import {
  cloneShapeRenderParams,
  DEFAULT_VECTOR_STROKE,
  parseShapeRenderParams,
  SHAPE_STROKE_WIDTH_MAX,
  SHAPE_STROKE_WIDTH_MIN,
  type ShapeRenderParams,
  type VectorFillRule,
} from '../shapeParams';
import { findLayer, hasVectorCanvasTransform, isEffectivelyLocked } from '../layerTransform';
import { primaryFillColor } from '../textParams';
import { useToolStore } from '../toolStore';
import { NumberField } from './CapsulePrimitives';

const t = editor;

/** ベクターペン（P）の下部ガラスカプセル（M25 段 6：開閉トグル・塗り・線・線幅・［詳細 ▾］、選択オーバーレイ併用時も ≤ 540px）。 */
export function VectorPenGroup({ compareDisabled }: { compareDisabled: boolean }) {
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
        className={editorStyles.capBtn}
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
