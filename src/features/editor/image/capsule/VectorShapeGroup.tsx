import { useId, useMemo, useState } from 'react';
import { editor } from '../../../../i18n/ja/editor';
import editorStyles from '../../Editor.module.css';
import styles from '../ToolCapsule.module.css';
import { useEditorStore } from '../../editorStore';
import { toHex } from '../color';
import { ColorPicker, Swatch } from '../ColorPicker';
import {
  buildDefaultShapeParams,
  cancelLayerShapePreview,
  commitLayerShape,
  convertSelectedShapeToPath,
  previewLayerShape,
  sealLayerShape,
  selectTool,
  useImageStore,
} from '../imageStore';
import { ShapeDetailPopover } from '../ShapeDetailPopover';
import {
  DEFAULT_VECTOR_STROKE,
  parseShapeRenderParams,
  SHAPE_STROKE_WIDTH_MAX,
  SHAPE_STROKE_WIDTH_MIN,
  type ShapeKindParam,
  type ShapeRenderParams,
  shapeToolToKind,
} from '../shapeParams';
import { findLayer, isEffectivelyLocked } from '../layerTransform';
import { primaryFillColor } from '../textParams';
import { SHAPE_TOOLS, type ShapeTool, useToolStore } from '../toolStore';
import { NumberField } from './CapsulePrimitives';

const t = editor;

/** 図形 7 種（U / ⇧U）の下部ガラスカプセル（M25 段 6：形選択・塗り・線・線幅・［詳細 ▾］、選択オーバーレイ併用時も ≤ 540px）。 */
export function VectorShapeGroup({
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
        className={editorStyles.capSelect}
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
