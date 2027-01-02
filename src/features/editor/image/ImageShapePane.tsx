import { useId, useMemo, useState } from 'react';

import { Segmented } from '../../../components/Segmented/Segmented';
import { Switch } from '../../../components/Switch/Switch';
import { editor } from '../../../i18n/ja/editor';
import type { EditLayerSummaryDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './VectorTextPanes.module.css';
import { useEditorStore } from '../editorStore';
import { NumberInput } from '../ParamFields';
import { toHex } from './color';
import { ColorPicker, Swatch } from './ColorPicker';
import {
  cancelLayerShapePreview,
  commitLayerShape,
  convertSelectedShapeToPath,
  previewLayerShape,
  sealLayerShape,
  selectLayer,
  selectTool,
  startPenNewSubpathOnLayer,
  togglePenSubpathClosed,
  updatePenCreateDraft,
  useImageStore,
} from './imageStore';
import { hasVectorCanvasTransform } from './layerTransform';
import { isLayerEffectivelyLocked } from './layerTree';
import {
  DEFAULT_VECTOR_STROKE,
  formatDashInput,
  isBoxShapeKind,
  isLineShapeKind,
  parseDashInput,
  parseShapeRenderParams,
  SHAPE_ARROW_HEAD_MAX,
  SHAPE_ARROW_HEAD_MIN,
  SHAPE_COORD_MAX,
  SHAPE_DASH_OFFSET_MAX,
  SHAPE_DIM_MIN,
  SHAPE_MITER_LIMIT_MAX,
  SHAPE_MITER_LIMIT_MIN,
  SHAPE_POLY_SIDES_MAX,
  SHAPE_POLY_SIDES_MIN,
  SHAPE_ROTATION_DEG_MAX,
  SHAPE_STAR_RATIO_MAX,
  SHAPE_STAR_RATIO_MIN,
  SHAPE_STROKE_WIDTH_MAX,
  SHAPE_STROKE_WIDTH_MIN,
  type ShapeRenderParams,
  STROKE_ALIGNS,
  STROKE_CAPS,
  type StrokeAlign,
  type StrokeCap,
  totalVectorPathNodes,
  VECTOR_FILL_RULES,
  type VectorFillRule,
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

export interface ImageShapePaneProps {
  layer: EditLayerSummaryDto;
  /** 比較ホールド中など外部都合による一時操作無効化。 */
  disabled?: boolean;
}

/**
 * 案 L4 フローティング編集パネル「図形」タブの内側本体（M25 段 6）。
 *
 * - 7 種プリミティブおよび 3 次ベジェパス（`kind === 'path'`）の全幾何・塗り・線設定を非破壊編集する。
 * - 全 `<ColorPicker>` を `inline`（`.textColorBlock` 縦積み）とし、全スライダーで `TextRangeSlider` を共通利用。
 * - `hasDownstreamTransform === true` のときは控えめな注記を表示しつつ L4 から安全に編集できる。
 */
export function ImageShapePane({ layer, disabled = false }: ImageShapePaneProps) {
  const doc = useEditorStore((s) => s.doc);
  const view = useImageStore((s) => s.view);
  const shapeHandleDraft = useImageStore((s) => s.shapeHandleDraft);
  const penHandleDraft = useImageStore((s) => s.penHandleDraft);
  const penCreateDraft = useImageStore((s) => s.penCreateDraft);
  const penSelection = useImageStore((s) => s.penSelection);
  const recent = useToolStore((s) => s.recent);
  const colorSpace = view?.colorSpace ?? 'srgb';
  const locked = isLayerEffectivelyLocked(view?.layers, layer);
  const hasCanvasTransform = hasVectorCanvasTransform(view?.layers, layer);
  const isDisabled = locked || disabled;

  const [fillPicker, setFillPicker] = useState<'solid' | 'start' | 'end' | null>(null);
  const [strokeColorOpen, setStrokeColorOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(isDisabled);
  if (isDisabled !== prevDisabled) {
    setPrevDisabled(isDisabled);
    if (isDisabled && (fillPicker !== null || strokeColorOpen)) {
      setFillPicker(null);
      setStrokeColorOpen(false);
    }
  }

  const widthId = useId();
  const heightId = useId();
  const radiusId = useId();
  const sidesId = useId();
  const innerId = useId();
  const rotId = useId();
  const x1Id = useId();
  const y1Id = useId();
  const x2Id = useId();
  const y2Id = useId();
  const headLenId = useId();
  const headWId = useId();
  const strokeWId = useId();
  const miterId = useId();
  const dashId = useId();
  const dashOffId = useId();

  const docParams = useMemo(() => {
    const node = layer.shapeNode != null ? doc.nodes[layer.shapeNode] : null;
    return parseShapeRenderParams(node?.params);
  }, [doc.nodes, layer.shapeNode]);

  const isLayerPenDraft = penCreateDraft?.targetLayerId === layer.id;
  const params: ShapeRenderParams =
    shapeHandleDraft?.layerId === layer.id
      ? shapeHandleDraft.params
      : penHandleDraft?.layerId === layer.id
        ? penHandleDraft.params
        : isLayerPenDraft && penCreateDraft
          ? penCreateDraft.params
          : docParams;

  const propDashStr = formatDashInput(params.stroke?.dash ?? []);
  const [dashDraft, setDashDraft] = useState<{ layerId: number; synced: string; value: string }>({
    layerId: layer.id,
    synced: propDashStr,
    value: propDashStr,
  });
  if (dashDraft.layerId !== layer.id || dashDraft.synced !== propDashStr) {
    setDashDraft({ layerId: layer.id, synced: propDashStr, value: propDashStr });
  }

  const applyParams = (
    patch: Partial<ShapeRenderParams>,
    mode: 'preview' | 'merge' | 'step' = 'step',
  ): number | null => {
    if (isDisabled) return null;
    if (isLayerPenDraft) {
      updatePenCreateDraft((prev) => ({
        ...prev,
        params: { ...prev.params, ...patch },
      }));
      return null;
    }
    const next: ShapeRenderParams = { ...params, ...patch };
    if (mode === 'preview') {
      previewLayerShape(layer.id, next, null);
      return null;
    }
    return commitLayerShape(layer.id, next, null, mode);
  };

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
    setFillPicker(null);
    applyParams({ fill: nextFill }, 'step');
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
    applyParams({ fill: { ...params.fill, stops } }, 'merge');
  };

  const patchStroke = (
    patch: Partial<NonNullable<ShapeRenderParams['stroke']>>,
    mode: 'preview' | 'merge' | 'step' = 'step',
  ): number | null => {
    const base = params.stroke ?? { ...DEFAULT_VECTOR_STROKE };
    const next = { ...base, ...patch };
    return applyParams({ stroke: next.width > 0 ? next : null }, mode);
  };

  const shape = params.shape;
  const stroke = params.stroke;
  const strokeWidth = stroke?.width ?? 0;
  const strokeColor: [number, number, number, number] =
    stroke?.color ?? DEFAULT_VECTOR_STROKE.color;
  const maxCornerR =
    shape.kind === 'roundedRect'
      ? Math.max(0, Math.floor(Math.min(shape.width, shape.height) / 2))
      : 120;

  const activeSubIdx =
    shape.kind === 'path'
      ? isLayerPenDraft && penCreateDraft
        ? penCreateDraft.activeSubpath
        : penSelection &&
            penSelection.layerId === layer.id &&
            penSelection.subpathIndex >= 0 &&
            penSelection.subpathIndex < shape.path.subpaths.length
          ? penSelection.subpathIndex
          : 0
      : 0;
  const activeSubpath = shape.kind === 'path' ? (shape.path.subpaths[activeSubIdx] ?? null) : null;

  const content = (
    <div className={styles.textPane} data-shape-pane="true">
      {locked && <span className={styles.lockedBadge}>{t.layers.lockedBadge}</span>}
      {hasCanvasTransform && (
        <div className={styles.textNoticeBox} data-downstream-transform-note="true" role="status">
          {t.vectorShape.downstreamTransformNote}
        </div>
      )}

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{t.vectorShape.kindLabel}</span>
        <span className={styles.shapeKindTag}>{t.vectorShape.kinds[shape.kind]}</span>
      </div>

      {isBoxShapeKind(shape) && (
        <>
          <div className={editorStyles.paramRow}>
            <label htmlFor={widthId} className={editorStyles.paramLabel}>
              {t.vectorShape.width}
            </label>
            <div className={editorStyles.paramControls}>
              <NumberInput
                id={widthId}
                className={`${editorStyles.number} ${editorStyles.numberWide}`}
                value={Math.round(shape.width)}
                min={SHAPE_DIM_MIN}
                max={SHAPE_COORD_MAX}
                integer={false}
                disabled={isDisabled}
                onValue={(w) => applyParams({ shape: { ...shape, width: w } }, 'merge')}
                onSeal={sealLayerShape}
              />
              <span className={editorStyles.paramUnit}>px</span>
            </div>
          </div>
          <div className={editorStyles.paramRow}>
            <label htmlFor={heightId} className={editorStyles.paramLabel}>
              {t.vectorShape.height}
            </label>
            <div className={editorStyles.paramControls}>
              <NumberInput
                id={heightId}
                className={`${editorStyles.number} ${editorStyles.numberWide}`}
                value={Math.round(shape.height)}
                min={SHAPE_DIM_MIN}
                max={SHAPE_COORD_MAX}
                integer={false}
                disabled={isDisabled}
                onValue={(h) => applyParams({ shape: { ...shape, height: h } }, 'merge')}
                onSeal={sealLayerShape}
              />
              <span className={editorStyles.paramUnit}>px</span>
            </div>
          </div>
        </>
      )}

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
              disabled={isDisabled}
              value={Math.min(maxCornerR, Math.round(shape.radius))}
              scopeKey={`${layer.id}:radius`}
              onPreview={(v) => applyParams({ shape: { ...shape, radius: v } }, 'preview')}
              onCommit={(v) => applyParams({ shape: { ...shape, radius: v } }, 'step')}
              onMerge={(v) => applyParams({ shape: { ...shape, radius: v } }, 'merge')}
              onCancel={() => cancelLayerShapePreview()}
              onSeal={sealLayerShape}
            />
            <NumberInput
              id={radiusId}
              className={`${editorStyles.number} ${editorStyles.numberCompact}`}
              value={Math.round(shape.radius)}
              min={0}
              max={Math.max(0, maxCornerR)}
              integer
              disabled={isDisabled}
              onValue={(v) => applyParams({ shape: { ...shape, radius: v } }, 'merge')}
              onSeal={sealLayerShape}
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
                disabled={isDisabled}
                value={Math.min(24, shape.sides)}
                scopeKey={`${layer.id}:sides`}
                onPreview={(v) => applyParams({ shape: { ...shape, sides: v } }, 'preview')}
                onCommit={(v) => applyParams({ shape: { ...shape, sides: v } }, 'step')}
                onMerge={(v) => applyParams({ shape: { ...shape, sides: v } }, 'merge')}
                onCancel={() => cancelLayerShapePreview()}
                onSeal={sealLayerShape}
              />
              <NumberInput
                id={sidesId}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={shape.sides}
                min={SHAPE_POLY_SIDES_MIN}
                max={SHAPE_POLY_SIDES_MAX}
                integer
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, sides: v } }, 'merge')}
                onSeal={sealLayerShape}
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
                disabled={isDisabled}
                value={Math.max(-180, Math.min(180, Math.round(shape.rotationDeg)))}
                scopeKey={`${layer.id}:rot`}
                onPreview={(v) => applyParams({ shape: { ...shape, rotationDeg: v } }, 'preview')}
                onCommit={(v) => applyParams({ shape: { ...shape, rotationDeg: v } }, 'step')}
                onMerge={(v) => applyParams({ shape: { ...shape, rotationDeg: v } }, 'merge')}
                onCancel={() => cancelLayerShapePreview()}
                onSeal={sealLayerShape}
              />
              <NumberInput
                id={rotId}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={Math.round(shape.rotationDeg)}
                min={-SHAPE_ROTATION_DEG_MAX}
                max={SHAPE_ROTATION_DEG_MAX}
                integer={false}
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, rotationDeg: v } }, 'merge')}
                onSeal={sealLayerShape}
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
                disabled={isDisabled}
                value={Math.min(24, shape.points)}
                scopeKey={`${layer.id}:points`}
                onPreview={(v) => applyParams({ shape: { ...shape, points: v } }, 'preview')}
                onCommit={(v) => applyParams({ shape: { ...shape, points: v } }, 'step')}
                onMerge={(v) => applyParams({ shape: { ...shape, points: v } }, 'merge')}
                onCancel={() => cancelLayerShapePreview()}
                onSeal={sealLayerShape}
              />
              <NumberInput
                id={sidesId}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={shape.points}
                min={SHAPE_POLY_SIDES_MIN}
                max={SHAPE_POLY_SIDES_MAX}
                integer
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, points: v } }, 'merge')}
                onSeal={sealLayerShape}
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
                disabled={isDisabled}
                value={Math.round(shape.innerRatio * 100)}
                scopeKey={`${layer.id}:innerRatio`}
                onPreview={(v) =>
                  applyParams({ shape: { ...shape, innerRatio: v / 100 } }, 'preview')
                }
                onCommit={(v) => applyParams({ shape: { ...shape, innerRatio: v / 100 } }, 'step')}
                onMerge={(v) => applyParams({ shape: { ...shape, innerRatio: v / 100 } }, 'merge')}
                onCancel={() => cancelLayerShapePreview()}
                onSeal={sealLayerShape}
              />
              <NumberInput
                id={innerId}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={Math.round(shape.innerRatio * 100)}
                min={Math.round(SHAPE_STAR_RATIO_MIN * 100)}
                max={Math.round(SHAPE_STAR_RATIO_MAX * 100)}
                integer
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, innerRatio: v / 100 } }, 'merge')}
                onSeal={sealLayerShape}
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
                disabled={isDisabled}
                value={Math.max(-180, Math.min(180, Math.round(shape.rotationDeg)))}
                scopeKey={`${layer.id}:starRot`}
                onPreview={(v) => applyParams({ shape: { ...shape, rotationDeg: v } }, 'preview')}
                onCommit={(v) => applyParams({ shape: { ...shape, rotationDeg: v } }, 'step')}
                onMerge={(v) => applyParams({ shape: { ...shape, rotationDeg: v } }, 'merge')}
                onCancel={() => cancelLayerShapePreview()}
                onSeal={sealLayerShape}
              />
              <NumberInput
                id={rotId}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={Math.round(shape.rotationDeg)}
                min={-SHAPE_ROTATION_DEG_MAX}
                max={SHAPE_ROTATION_DEG_MAX}
                integer={false}
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, rotationDeg: v } }, 'merge')}
                onSeal={sealLayerShape}
              />
              <span className={editorStyles.paramUnit}>°</span>
            </div>
          </div>
        </>
      )}

      {isLineShapeKind(shape) && (
        <>
          <div className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>{t.vectorShape.startPoint}</span>
            <div className={editorStyles.paramControls}>
              <label htmlFor={x1Id} className={editorStyles.paramUnit}>
                X
              </label>
              <NumberInput
                id={x1Id}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={Math.round(shape.x1)}
                min={-SHAPE_COORD_MAX}
                max={SHAPE_COORD_MAX}
                integer={false}
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, x1: v } }, 'merge')}
                onSeal={sealLayerShape}
              />
              <label htmlFor={y1Id} className={editorStyles.paramUnit}>
                Y
              </label>
              <NumberInput
                id={y1Id}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={Math.round(shape.y1)}
                min={-SHAPE_COORD_MAX}
                max={SHAPE_COORD_MAX}
                integer={false}
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, y1: v } }, 'merge')}
                onSeal={sealLayerShape}
              />
            </div>
          </div>
          <div className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>{t.vectorShape.endPoint}</span>
            <div className={editorStyles.paramControls}>
              <label htmlFor={x2Id} className={editorStyles.paramUnit}>
                X
              </label>
              <NumberInput
                id={x2Id}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={Math.round(shape.x2)}
                min={-SHAPE_COORD_MAX}
                max={SHAPE_COORD_MAX}
                integer={false}
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, x2: v } }, 'merge')}
                onSeal={sealLayerShape}
              />
              <label htmlFor={y2Id} className={editorStyles.paramUnit}>
                Y
              </label>
              <NumberInput
                id={y2Id}
                className={`${editorStyles.number} ${editorStyles.numberCompact}`}
                value={Math.round(shape.y2)}
                min={-SHAPE_COORD_MAX}
                max={SHAPE_COORD_MAX}
                integer={false}
                disabled={isDisabled}
                onValue={(v) => applyParams({ shape: { ...shape, y2: v } }, 'merge')}
                onSeal={sealLayerShape}
              />
            </div>
          </div>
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
                    disabled={isDisabled}
                    onValue={(v) => applyParams({ shape: { ...shape, headLength: v } }, 'merge')}
                    onSeal={sealLayerShape}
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
                    disabled={isDisabled}
                    onValue={(v) => applyParams({ shape: { ...shape, headWidth: v } }, 'merge')}
                    onSeal={sealLayerShape}
                  />
                  <span className={editorStyles.paramUnit}>px</span>
                </div>
              </div>
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.vectorShape.startHead}</span>
                <Switch
                  checked={shape.startHead}
                  aria-label={t.vectorShape.startHead}
                  disabled={isDisabled}
                  onChange={(v) => applyParams({ shape: { ...shape, startHead: v } }, 'step')}
                />
              </div>
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.vectorShape.endHead}</span>
                <Switch
                  checked={shape.endHead}
                  aria-label={t.vectorShape.endHead}
                  disabled={isDisabled}
                  onChange={(v) => applyParams({ shape: { ...shape, endHead: v } }, 'step')}
                />
              </div>
            </>
          )}
        </>
      )}

      {shape.kind === 'path' && (
        <>
          <div className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>
              {t.vectorShape.pathSummary(
                shape.path.subpaths.length,
                totalVectorPathNodes(shape.path),
              )}
            </span>
          </div>
          <div className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>{t.vectorShape.fillRule}</span>
            <Segmented<VectorFillRule>
              label={t.vectorShape.fillRule}
              value={shape.path.fillRule}
              disabled={isDisabled}
              options={VECTOR_FILL_RULES.map((r) => ({
                value: r,
                label: t.vectorShape.fillRules[r],
              }))}
              onChange={(fillRule) =>
                applyParams({ shape: { kind: 'path', path: { ...shape.path, fillRule } } }, 'step')
              }
            />
          </div>
          {activeSubpath && (
            <div className={editorStyles.paramRow}>
              <span className={editorStyles.paramLabel}>{t.vectorShape.subpathClosed}</span>
              <Switch
                checked={activeSubpath.closed}
                aria-label={t.vectorShape.subpathClosed}
                disabled={isDisabled || activeSubpath.nodes.length < 2}
                onChange={(nextClosed) => {
                  if (isLayerPenDraft) {
                    togglePenSubpathClosed();
                    return;
                  }
                  const nextSubpaths = shape.path.subpaths.map((sub, si) =>
                    si === activeSubIdx ? { ...sub, closed: nextClosed } : sub,
                  );
                  applyParams(
                    { shape: { kind: 'path', path: { ...shape.path, subpaths: nextSubpaths } } },
                    'step',
                  );
                }}
              />
            </div>
          )}
          <div className={styles.penActionStack}>
            <button
              type="button"
              className={editorStyles.capBtn}
              disabled={isDisabled}
              onClick={() => {
                selectLayer(layer.id, { openAdjust: false });
                selectTool('vectorPen');
              }}
            >
              {t.vectorShape.editWithPenBtn}
            </button>
            <button
              type="button"
              className={editorStyles.capBtn}
              disabled={isDisabled || hasCanvasTransform}
              onClick={() => startPenNewSubpathOnLayer(layer.id)}
            >
              {t.vectorShape.addSubpathBtn}
            </button>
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
              disabled={isDisabled}
              onChange={(e) => setFillKind(e.target.value as VectorFillKind)}
            >
              {VECTOR_FILL_KINDS.map((k) => (
                <option key={k} value={k}>
                  {t.text.fillKinds[k]}
                </option>
              ))}
            </select>
          </div>

          {params.fill.kind === 'solid' && (
            <div className={styles.textColorBlock}>
              <div className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>{t.vectorShape.fillLabel}</span>
                <Swatch
                  color={{ rgba: params.fill.color, index: null }}
                  colorSpace={colorSpace}
                  disabled={isDisabled}
                  label={t.vectorShape.fillColorLabel(toHex(params.fill.color))}
                  pressed={fillPicker === 'solid'}
                  onClick={() => setFillPicker((v) => (v === 'solid' ? null : 'solid'))}
                />
              </div>
              {fillPicker === 'solid' && !isDisabled && (
                <ColorPicker
                  color={{ rgba: params.fill.color, index: null }}
                  colorSpace={colorSpace}
                  recent={recent}
                  inline
                  label={t.vectorShape.fillLabel}
                  onChange={(c) =>
                    applyParams({ fill: { kind: 'solid', color: [...c.rgba] } }, 'merge')
                  }
                  onClose={() => {
                    setFillPicker(null);
                    sealLayerShape();
                  }}
                />
              )}
            </div>
          )}

          {(params.fill.kind === 'linearGradient' || params.fill.kind === 'radialGradient') && (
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
                    disabled={isDisabled}
                    label={`${t.text.gradientStart} ${toHex(params.fill.stops[0]?.color ?? [255, 255, 255, 255])}`}
                    pressed={fillPicker === 'start'}
                    onClick={() => setFillPicker((v) => (v === 'start' ? null : 'start'))}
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
                    disabled={isDisabled}
                    label={`${t.text.gradientEnd} ${toHex(params.fill.stops[params.fill.stops.length - 1]?.color ?? [255, 122, 69, 255])}`}
                    pressed={fillPicker === 'end'}
                    onClick={() => setFillPicker((v) => (v === 'end' ? null : 'end'))}
                  />
                </div>
              </div>
              {(fillPicker === 'start' || fillPicker === 'end') && !isDisabled && (
                <ColorPicker
                  color={{
                    rgba:
                      fillPicker === 'start'
                        ? (params.fill.stops[0]?.color ?? [255, 255, 255, 255])
                        : (params.fill.stops[params.fill.stops.length - 1]?.color ?? [
                            255, 122, 69, 255,
                          ]),
                    index: null,
                  }}
                  colorSpace={colorSpace}
                  recent={recent}
                  inline
                  label={fillPicker === 'start' ? t.text.gradientStart : t.text.gradientEnd}
                  onChange={(c) => updateGradientStop(fillPicker, c.rgba)}
                  onClose={() => {
                    setFillPicker(null);
                    sealLayerShape();
                  }}
                />
              )}
            </div>
          )}
        </>
      )}

      <div className={styles.detailDivider} />
      <div className={styles.textColorBlock}>
        <div className={editorStyles.paramRow}>
          <label htmlFor={strokeWId} className={editorStyles.paramLabel}>
            {t.vectorShape.strokeLabel}
          </label>
          <div className={editorStyles.paramControls}>
            <Swatch
              color={{ rgba: strokeColor, index: null }}
              colorSpace={colorSpace}
              disabled={isDisabled}
              label={t.vectorShape.strokeColorLabel(toHex(strokeColor))}
              pressed={strokeColorOpen}
              onClick={() => setStrokeColorOpen((v) => !v)}
            />
            <TextRangeSlider
              ariaLabel={t.vectorShape.strokeWidthLabel}
              min={SHAPE_STROKE_WIDTH_MIN}
              max={64}
              step={1}
              disabled={isDisabled}
              value={Math.min(64, Math.round(strokeWidth))}
              scopeKey={`${layer.id}:strokeW`}
              onPreview={(v) => patchStroke({ width: v }, 'preview')}
              onCommit={(v) => patchStroke({ width: v }, 'step')}
              onMerge={(v) => patchStroke({ width: v }, 'merge')}
              onCancel={(startVal) => {
                if (isLayerPenDraft) {
                  patchStroke({ width: startVal }, 'step');
                } else {
                  cancelLayerShapePreview();
                }
              }}
              onSeal={sealLayerShape}
            />
            <NumberInput
              id={strokeWId}
              className={`${editorStyles.number} ${editorStyles.numberCompact}`}
              value={Math.round(strokeWidth)}
              min={SHAPE_STROKE_WIDTH_MIN}
              max={SHAPE_STROKE_WIDTH_MAX}
              integer={false}
              disabled={isDisabled}
              onValue={(v) => patchStroke({ width: v }, 'merge')}
              onSeal={sealLayerShape}
            />
            <span className={editorStyles.paramUnit}>px</span>
          </div>
        </div>
        {strokeColorOpen && !isDisabled && (
          <ColorPicker
            color={{ rgba: strokeColor, index: null }}
            colorSpace={colorSpace}
            recent={recent}
            inline
            label={t.vectorShape.strokeLabel}
            onChange={(c) =>
              patchStroke({ color: [...c.rgba], width: strokeWidth > 0 ? strokeWidth : 2 }, 'merge')
            }
            onClose={() => {
              setStrokeColorOpen(false);
              sealLayerShape();
            }}
          />
        )}
      </div>

      {stroke && stroke.width > 0 && (
        <>
          <div className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>{t.vectorShape.strokeAlign}</span>
            <Segmented<StrokeAlign>
              label={t.vectorShape.strokeAlign}
              value={stroke.align}
              disabled={isDisabled}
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
              disabled={isDisabled}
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
              disabled={isDisabled}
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
                  disabled={isDisabled}
                  onValue={(v) => patchStroke({ miterLimit: v }, 'merge')}
                  onSeal={sealLayerShape}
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
              disabled={isDisabled}
              value={dashDraft.value}
              onChange={(e) =>
                setDashDraft((prev) => ({ ...prev, layerId: layer.id, value: e.target.value }))
              }
              onBlur={() => {
                const parsed = parseDashInput(dashDraft.value);
                const norm = formatDashInput(parsed);
                setDashDraft({ layerId: layer.id, synced: norm, value: norm });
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
                  disabled={isDisabled}
                  onValue={(v) => patchStroke({ dashOffset: v }, 'merge')}
                  onSeal={sealLayerShape}
                />
                <span className={editorStyles.paramUnit}>px</span>
              </div>
            </div>
          )}
        </>
      )}

      {shape.kind !== 'path' && (
        <>
          <div className={styles.detailDivider} />
          <button
            type="button"
            className={editorStyles.capBtn}
            disabled={isDisabled}
            onClick={() => convertSelectedShapeToPath(layer.id)}
          >
            {t.vectorShape.convertToPath}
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
