import { type ReactNode, useEffect, useId, useMemo, useRef, useState } from 'react';

import { AlignCenterIcon } from '../../../components/icons/AlignCenterIcon';
import { AlignEndIcon } from '../../../components/icons/AlignEndIcon';
import { AlignStartIcon } from '../../../components/icons/AlignStartIcon';
import { CloseIcon } from '../../../components/icons/CloseIcon';
import { Segmented } from '../../../components/Segmented/Segmented';
import { editor } from '../../../i18n/ja/editor';
import type { EditLayerSummaryDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import styles from './VectorTextPanes.module.css';
import { useEditorStore } from '../editorStore';
import { NumberInput } from '../ParamFields';
import { toHex } from './color';
import { ColorPicker, Swatch } from './ColorPicker';
import { ensureLibraryFonts, findLibraryFontById, useFontCatalogStore } from './fontCatalog';
import { FontPickerPopover } from './FontPickerPopover';
import {
  applyFontSelection,
  cancelLayerTextPreview,
  commitLayerText,
  previewLayerText,
  resolveTextLayerFontSlots,
  sealLayerText,
  startInlineTextEditForLayer,
  updateInlineTextParams,
  useImageStore,
} from './imageStore';
import { hasVectorCanvasTransform } from './layerTransform';
import { isLayerEffectivelyLocked } from './layerTree';
import {
  COMMON_VARIATION_AXES,
  DEFAULT_TEXT_BOX_EXTENT,
  defaultVectorGradientStops,
  libraryFontDisplayName,
  parseTextRenderParams,
  primaryFillColor,
  TEXT_ALIGNS,
  TEXT_BOX_EXTENT_MAX,
  TEXT_BOX_EXTENT_MIN,
  TEXT_FONT_SIZE_MAX,
  TEXT_FONT_SIZE_MIN,
  TEXT_LETTER_SPACING_MAX,
  TEXT_LETTER_SPACING_MIN,
  TEXT_LINE_HEIGHT_MAX,
  TEXT_LINE_HEIGHT_MIN,
  TEXT_MAX_FALLBACKS,
  TEXT_STROKE_WIDTH_MAX,
  TEXT_STROKE_WIDTH_MIN,
  type TextAlign,
  type TextLayoutMode,
  type TextRenderParams,
  type TextWritingMode,
  VECTOR_FILL_KINDS,
  VECTOR_STROKE_JOINS,
  type VectorFillKind,
  type VectorFillParams,
  type VectorStrokeJoin,
} from './textParams';
import { TextRangeSlider } from './TextRangeSlider';
import { useToolStore } from './toolStore';

const t = editor;

const ALIGN_ICONS: Record<TextAlign, ReactNode> = {
  start: <AlignStartIcon size={13} />,
  center: <AlignCenterIcon size={13} />,
  end: <AlignEndIcon size={13} />,
};

/**
 * 案 L4 内側「文字」タブ本体（M25 段 5。`LayerEditorBody` から疎結合マウント）。
 *
 * - 本文（日本語 IME 変換保護付きローカル下書き）・書体（フォントピッカー連動）・サイズ・行間・字間・揃え・
 *   縦横・ポイント／ボックス（`boxExtent`）・下線／打消し・塗り（単色＋線形／円形グラデーション＋なし・全 `inline` 色選択）・
 *   縁取り（幅・色［`inline`］・角）・可変フォント軸・補助フォント（同一 `.ttc` 別 `faceIndex` 併用対応）を編集。
 * - `layer.hasDownstreamTransform === true` のときは上部に控えめな注記を表示する（`docs/editing.md` §25.5 L4296）。
 */
export function ImageTextPane({
  layer,
  disabled = false,
}: {
  layer: EditLayerSummaryDto;
  disabled?: boolean;
}) {
  const doc = useEditorStore((s) => s.doc);
  const acked = useEditorStore((s) => s.acked);
  const view = useImageStore((s) => s.view);
  const textEdit = useImageStore((s) => s.textEdit);
  const recent = useToolStore((s) => s.recent);
  const libraryFonts = useFontCatalogStore((s) => s.libraryFonts);
  const colorSpace = view?.colorSpace ?? 'srgb';
  const locked = isLayerEffectivelyLocked(view?.layers, layer);
  const isDisabled = locked || disabled;

  const [fillPickerTarget, setFillPickerTarget] = useState<'solid' | 'start' | 'end' | null>(null);
  const [strokePickerOpen, setStrokePickerOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(isDisabled);
  const [pendingAxes, setPendingAxes] = useState<Record<string, number | null>>({});

  if (isDisabled !== prevDisabled) {
    setPrevDisabled(isDisabled);
    if (isDisabled && (fillPickerTarget !== null || strokePickerOpen)) {
      setFillPickerTarget(null);
      setStrokePickerOpen(false);
    }
  }

  const composingRef = useRef(false);

  const bodyId = useId();
  const sizeId = useId();
  const boxId = useId();
  const lineHId = useId();
  const lsId = useId();
  const strokeWId = useId();

  useEffect(() => {
    void ensureLibraryFonts();
  }, []);

  const isEditingThisLayer = textEdit !== null && textEdit.layerId === layer.id;
  const docParams = useMemo(() => {
    const node = layer.textNode != null ? doc.nodes[layer.textNode] : null;
    return parseTextRenderParams(node?.params);
  }, [doc.nodes, layer.textNode]);
  const params = isEditingThisLayer ? textEdit.params : docParams;

  // 非インライン編集中でも日本語 IME 変換中に途中文字列で IPC をスキップせず、
  // 高速連続入力中も先行応答（acked < pendingTicket）で手元文字列を巻き戻さないローカル下書き
  const [bodyDraft, setBodyDraft] = useState<{
    layerId: number;
    synced: string;
    value: string;
    composing: boolean;
    pendingTicket: number | null;
  }>({
    layerId: layer.id,
    synced: params.text,
    value: params.text,
    composing: false,
    pendingTicket: null,
  });
  const bodySettled = bodyDraft.pendingTicket === null || acked >= bodyDraft.pendingTicket;
  if (
    bodyDraft.layerId !== layer.id ||
    (!bodyDraft.composing &&
      bodySettled &&
      (bodyDraft.value !== params.text ||
        bodyDraft.synced !== params.text ||
        bodyDraft.pendingTicket !== null))
  ) {
    setBodyDraft({
      layerId: layer.id,
      synced: params.text,
      value: params.text,
      composing: false,
      pendingTicket: null,
    });
  }
  const shownBodyText = bodyDraft.value;

  const fontSlots = useMemo(() => {
    if (isEditingThisLayer) return textEdit.fontSlots;
    return resolveTextLayerFontSlots(layer, libraryFonts);
  }, [isEditingThisLayer, textEdit, layer, libraryFonts]);

  const primaryFontId = fontSlots[0] ?? null;
  const fallbackEntries = useMemo(() => {
    const list: { itemId: number; faceIndex: number }[] = [];
    for (let i = 1; i < fontSlots.length; i++) {
      const fid = fontSlots[i];
      if (fid == null) continue;
      list.push({ itemId: fid, faceIndex: params.fallbackFaceIndices[i - 1] ?? 0 });
    }
    return list;
  }, [fontSlots, params.fallbackFaceIndices]);

  const primaryFont = useMemo(
    () => findLibraryFontById(libraryFonts, primaryFontId),
    [libraryFonts, primaryFontId],
  );
  const showVariations = Boolean(primaryFont?.variable) || params.variations.length > 0;

  const applyParams = (
    patch: Partial<TextRenderParams>,
    opts?: { fontItemIds?: number[] | null; mode?: 'preview' | 'merge' | 'step' },
  ): number | null => {
    if (isDisabled) return null;
    const next: TextRenderParams = { ...params, ...patch };
    const mode = opts?.mode ?? 'step';
    if (mode === 'preview') {
      previewLayerText(layer.id, next, opts?.fontItemIds ?? null);
      return null;
    }
    return commitLayerText(layer.id, next, opts?.fontItemIds ?? null, mode);
  };

  const cancelSliderPreview = (restorePatch: Partial<TextRenderParams>) => {
    if (isEditingThisLayer) {
      updateInlineTextParams(restorePatch);
    } else {
      cancelLayerTextPreview();
    }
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
    setFillPickerTarget(null);
    applyParams({ fill: nextFill }, { mode: 'step' });
  };

  const updateGradientStopColor = (
    which: 'start' | 'end',
    rgba: [number, number, number, number],
  ) => {
    if (params.fill.kind !== 'linearGradient' && params.fill.kind !== 'radialGradient') return;
    const stops = params.fill.stops.map((s) => ({
      offset: s.offset,
      color: [...s.color] as [number, number, number, number],
    }));
    if (stops.length < 2) return;
    const idx = which === 'start' ? 0 : stops.length - 1;
    stops[idx] = { offset: stops[idx]!.offset, color: [...rgba] };
    applyParams({ fill: { ...params.fill, stops } }, { mode: 'merge' });
  };

  const setVariationAxis = (
    tag: string,
    value: number,
    mode: 'preview' | 'merge' | 'step',
  ): number | null => {
    const rest = params.variations.filter((v) => v.tag !== tag);
    return applyParams({ variations: [...rest, { tag, value }] }, { mode });
  };

  const handleAddFallback = (itemId: number, faceIndex: number) => {
    if (primaryFontId === null) return;
    if (primaryFontId === itemId && params.faceIndex === faceIndex) return;
    const dup = fallbackEntries.some((e) => e.itemId === itemId && e.faceIndex === faceIndex);
    if (dup || fallbackEntries.length >= TEXT_MAX_FALLBACKS) return;
    const nextIds = [primaryFontId, ...fallbackEntries.map((e) => e.itemId), itemId];
    const nextFaces = [...fallbackEntries.map((e) => e.faceIndex), faceIndex];
    applyParams({ fallbackFaceIndices: nextFaces }, { fontItemIds: nextIds, mode: 'step' });
  };

  const handleRemoveFallback = (idx: number) => {
    if (primaryFontId === null) return;
    const kept = fallbackEntries.filter((_, i) => i !== idx);
    applyParams(
      { fallbackFaceIndices: kept.map((e) => e.faceIndex) },
      { fontItemIds: [primaryFontId, ...kept.map((e) => e.itemId)], mode: 'step' },
    );
  };

  const strokeWidth = params.stroke?.width ?? 0;
  const strokeColor: [number, number, number, number] = params.stroke?.color ?? [0, 0, 0, 255];
  const strokeJoin: VectorStrokeJoin = params.stroke?.join ?? 'round';
  const alignLabels = params.writingMode === 'vertical' ? t.text.alignsVertical : t.text.aligns;

  const content = (
    <div className={styles.textPane}>
      {locked && <span className={styles.lockedBadge}>{t.layers.lockedBadge}</span>}
      {hasVectorCanvasTransform(view?.layers, layer) && (
        <div className={styles.textNoticeBox} data-downstream-transform-note="true" role="status">
          {t.text.downstreamTransformNote}
        </div>
      )}

      <div className={styles.textPaneGroup}>
        <div className={styles.fontPopHead}>
          <label htmlFor={bodyId} className={editorStyles.paramLabel}>
            {t.text.bodyTextLabel}
          </label>
          <button
            type="button"
            className={editorStyles.miniActionBtn}
            disabled={isDisabled}
            onClick={() => startInlineTextEditForLayer(layer.id)}
          >
            {t.text.editOnCanvasBtn}
          </button>
        </div>
        <textarea
          id={bodyId}
          className={styles.textPaneArea}
          rows={3}
          spellCheck={false}
          disabled={isDisabled}
          value={shownBodyText}
          onCompositionStart={() => {
            composingRef.current = true;
            setBodyDraft((prev) => ({ ...prev, layerId: layer.id, composing: true }));
          }}
          onCompositionEnd={(e) => {
            composingRef.current = false;
            const val = e.currentTarget.value;
            const ticket = applyParams(
              { text: val },
              { mode: isEditingThisLayer ? 'preview' : 'merge' },
            );
            setBodyDraft({
              layerId: layer.id,
              synced: isEditingThisLayer ? val : params.text,
              value: val,
              composing: false,
              pendingTicket: ticket,
            });
          }}
          onChange={(e) => {
            const val = e.target.value;
            if (composingRef.current) {
              setBodyDraft((prev) => ({
                ...prev,
                layerId: layer.id,
                value: val,
                composing: true,
              }));
              return;
            }
            const ticket = applyParams(
              { text: val },
              { mode: isEditingThisLayer ? 'preview' : 'merge' },
            );
            setBodyDraft({
              layerId: layer.id,
              synced: isEditingThisLayer ? val : params.text,
              value: val,
              composing: false,
              pendingTicket: ticket,
            });
          }}
          onKeyDown={(e) => {
            if (composingRef.current || isImeKey(e)) return;
            if (!e.metaKey && !e.ctrlKey && e.key !== 'Escape') e.stopPropagation();
          }}
          onBlur={() => sealLayerText()}
        />
      </div>

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{t.text.fontButtonLabel}</span>
        <FontPickerPopover
          selectedItemId={primaryFontId}
          selectedFaceIndex={params.faceIndex}
          buttonClassName={`${editorStyles.capBtn} ${styles.panelFontBtn}`}
          disabled={isDisabled}
          placement="left"
          onPick={(itemId, faceIndex) => applyFontSelection(itemId, faceIndex, layer.id)}
        />
      </div>

      <div className={editorStyles.paramRow}>
        <label htmlFor={sizeId} className={editorStyles.paramLabel}>
          {t.text.size}
        </label>
        <div className={editorStyles.paramControls}>
          <TextRangeSlider
            ariaLabel={t.text.sizeLabel}
            min={8}
            max={240}
            step={1}
            disabled={isDisabled}
            value={Math.min(240, Math.max(8, Math.round(params.fontSize)))}
            scopeKey={layer.id}
            onPreview={(v) => applyParams({ fontSize: v }, { mode: 'preview' })}
            onCommit={(v) => applyParams({ fontSize: v }, { mode: 'step' })}
            onMerge={(v) => applyParams({ fontSize: v }, { mode: 'merge' })}
            onCancel={(start) => cancelSliderPreview({ fontSize: start })}
            onSeal={sealLayerText}
          />
          <NumberInput
            id={sizeId}
            className={`${editorStyles.number} ${editorStyles.numberCompact}`}
            value={Math.round(params.fontSize)}
            min={TEXT_FONT_SIZE_MIN}
            max={TEXT_FONT_SIZE_MAX}
            integer={false}
            disabled={isDisabled}
            onValue={(v) => applyParams({ fontSize: v }, { mode: 'merge' })}
            onSeal={sealLayerText}
          />
          <span className={editorStyles.paramUnit}>px</span>
        </div>
      </div>

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{t.text.alignLabel}</span>
        <div className={editorStyles.iconSeg} role="group" aria-label={t.text.alignLabel}>
          {TEXT_ALIGNS.map((al) => (
            <button
              key={al}
              type="button"
              className={editorStyles.iconSegBtn}
              aria-label={alignLabels[al]}
              title={alignLabels[al]}
              aria-pressed={params.align === al}
              disabled={isDisabled}
              onClick={() => applyParams({ align: al }, { mode: 'step' })}
            >
              {ALIGN_ICONS[al]}
            </button>
          ))}
        </div>
      </div>

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{t.text.writingMode}</span>
        <Segmented<TextWritingMode>
          label={t.text.writingMode}
          value={params.writingMode}
          options={[
            { value: 'horizontal', label: t.text.writingModes.horizontal, disabled: isDisabled },
            { value: 'vertical', label: t.text.writingModes.vertical, disabled: isDisabled },
          ]}
          onChange={(writingMode) => applyParams({ writingMode }, { mode: 'step' })}
        />
      </div>

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{t.text.layout}</span>
        <Segmented<TextLayoutMode>
          label={t.text.layout}
          value={params.layout}
          options={[
            { value: 'point', label: t.text.layouts.point, disabled: isDisabled },
            { value: 'box', label: t.text.layouts.box, disabled: isDisabled },
          ]}
          onChange={(layout) =>
            applyParams(
              {
                layout,
                boxExtent: layout === 'box' ? (params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT) : null,
              },
              { mode: 'step' },
            )
          }
        />
      </div>

      {params.layout === 'box' && (
        <div className={editorStyles.paramRow}>
          <label htmlFor={boxId} className={editorStyles.paramLabel}>
            {params.writingMode === 'vertical' ? t.text.boxExtentVertical : t.text.boxExtent}
          </label>
          <div className={editorStyles.paramControls}>
            <NumberInput
              id={boxId}
              className={`${editorStyles.number} ${editorStyles.numberWide}`}
              value={Math.round(params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT)}
              min={TEXT_BOX_EXTENT_MIN}
              max={TEXT_BOX_EXTENT_MAX}
              integer
              disabled={isDisabled}
              onValue={(v) => applyParams({ boxExtent: v }, { mode: 'merge' })}
              onSeal={sealLayerText}
            />
            <span className={editorStyles.paramUnit}>px</span>
          </div>
        </div>
      )}

      <div className={editorStyles.paramRow}>
        <label htmlFor={lineHId} className={editorStyles.paramLabel}>
          {t.text.lineHeight}
        </label>
        <div className={editorStyles.paramControls}>
          <TextRangeSlider
            ariaLabel={t.text.lineHeight}
            min={Math.round(TEXT_LINE_HEIGHT_MIN * 100)}
            max={Math.round(TEXT_LINE_HEIGHT_MAX * 100)}
            step={5}
            disabled={isDisabled}
            value={Math.round(params.lineHeight * 100)}
            scopeKey={layer.id}
            onPreview={(v) => applyParams({ lineHeight: v / 100 }, { mode: 'preview' })}
            onCommit={(v) => applyParams({ lineHeight: v / 100 }, { mode: 'step' })}
            onMerge={(v) => applyParams({ lineHeight: v / 100 }, { mode: 'merge' })}
            onCancel={(start) => cancelSliderPreview({ lineHeight: start / 100 })}
            onSeal={sealLayerText}
          />
          <NumberInput
            id={lineHId}
            className={`${editorStyles.number} ${editorStyles.numberCompact}`}
            value={Math.round(params.lineHeight * 100) / 100}
            min={TEXT_LINE_HEIGHT_MIN}
            max={TEXT_LINE_HEIGHT_MAX}
            step={0.1}
            integer={false}
            disabled={isDisabled}
            onValue={(v) => applyParams({ lineHeight: v }, { mode: 'merge' })}
            onSeal={sealLayerText}
          />
        </div>
      </div>

      <div className={editorStyles.paramRow}>
        <label htmlFor={lsId} className={editorStyles.paramLabel}>
          {t.text.letterSpacing}
        </label>
        <div className={editorStyles.paramControls}>
          <TextRangeSlider
            ariaLabel={t.text.letterSpacing}
            min={-40}
            max={80}
            step={1}
            disabled={isDisabled}
            value={Math.max(-40, Math.min(80, Math.round(params.letterSpacing)))}
            scopeKey={layer.id}
            onPreview={(v) => applyParams({ letterSpacing: v }, { mode: 'preview' })}
            onCommit={(v) => applyParams({ letterSpacing: v }, { mode: 'step' })}
            onMerge={(v) => applyParams({ letterSpacing: v }, { mode: 'merge' })}
            onCancel={(start) => cancelSliderPreview({ letterSpacing: start })}
            onSeal={sealLayerText}
          />
          <NumberInput
            id={lsId}
            className={`${editorStyles.number} ${editorStyles.numberCompact}`}
            value={Math.round(params.letterSpacing)}
            min={TEXT_LETTER_SPACING_MIN}
            max={TEXT_LETTER_SPACING_MAX}
            integer={false}
            disabled={isDisabled}
            onValue={(v) => applyParams({ letterSpacing: v }, { mode: 'merge' })}
            onSeal={sealLayerText}
          />
          <span className={editorStyles.paramUnit}>px</span>
        </div>
      </div>

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{t.text.decoration}</span>
        <div className={styles.textToggleGroup} role="group" aria-label={t.text.decoration}>
          <button
            type="button"
            className={editorStyles.capBtn}
            aria-pressed={params.underline}
            disabled={isDisabled}
            onClick={() => applyParams({ underline: !params.underline }, { mode: 'step' })}
          >
            {t.text.underline}
          </button>
          <button
            type="button"
            className={editorStyles.capBtn}
            aria-pressed={params.strikethrough}
            disabled={isDisabled}
            onClick={() => applyParams({ strikethrough: !params.strikethrough }, { mode: 'step' })}
          >
            {t.text.strikethrough}
          </button>
        </div>
      </div>

      <div className={styles.detailDivider} />

      <div className={editorStyles.paramRow}>
        <span className={editorStyles.paramLabel}>{t.text.fill}</span>
        <select
          className={editorStyles.capSelect}
          aria-label={t.text.fill}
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
            <span className={editorStyles.paramLabel}>{t.text.fillKinds.solid}</span>
            <Swatch
              color={{ rgba: params.fill.color, index: null }}
              colorSpace={colorSpace}
              large
              disabled={isDisabled}
              label={t.text.colorLabel(toHex(params.fill.color))}
              pressed={fillPickerTarget === 'solid'}
              onClick={() =>
                !isDisabled && setFillPickerTarget((v) => (v === 'solid' ? null : 'solid'))
              }
            />
          </div>
          {fillPickerTarget === 'solid' && !isDisabled && (
            <ColorPicker
              color={{ rgba: params.fill.color, index: null }}
              colorSpace={colorSpace}
              recent={recent}
              inline
              label={t.text.fillKinds.solid}
              onChange={(c) =>
                applyParams({ fill: { kind: 'solid', color: [...c.rgba] } }, { mode: 'merge' })
              }
              onClose={() => {
                setFillPickerTarget(null);
                sealLayerText();
              }}
            />
          )}
        </div>
      )}

      {(params.fill.kind === 'linearGradient' || params.fill.kind === 'radialGradient') && (
        <div className={styles.textColorBlock}>
          <div className={editorStyles.paramRow}>
            <span className={editorStyles.paramLabel}>
              {t.text.gradientStart} / {t.text.gradientEnd}
            </span>
            <div className={editorStyles.paramControls}>
              <Swatch
                color={{
                  rgba: params.fill.stops[0]?.color ?? [255, 255, 255, 255],
                  index: null,
                }}
                colorSpace={colorSpace}
                disabled={isDisabled}
                label={t.text.gradientStart}
                pressed={fillPickerTarget === 'start'}
                onClick={() =>
                  !isDisabled && setFillPickerTarget((v) => (v === 'start' ? null : 'start'))
                }
              />
              <Swatch
                color={{
                  rgba: params.fill.stops[params.fill.stops.length - 1]?.color ?? [
                    255, 122, 69, 255,
                  ],
                  index: null,
                }}
                colorSpace={colorSpace}
                disabled={isDisabled}
                label={t.text.gradientEnd}
                pressed={fillPickerTarget === 'end'}
                onClick={() =>
                  !isDisabled && setFillPickerTarget((v) => (v === 'end' ? null : 'end'))
                }
              />
            </div>
          </div>
          {fillPickerTarget === 'start' && !isDisabled && (
            <ColorPicker
              color={{
                rgba: params.fill.stops[0]?.color ?? [255, 255, 255, 255],
                index: null,
              }}
              colorSpace={colorSpace}
              recent={recent}
              inline
              label={t.text.gradientStart}
              onChange={(c) => updateGradientStopColor('start', [...c.rgba])}
              onClose={() => {
                setFillPickerTarget(null);
                sealLayerText();
              }}
            />
          )}
          {fillPickerTarget === 'end' && !isDisabled && (
            <ColorPicker
              color={{
                rgba: params.fill.stops[params.fill.stops.length - 1]?.color ?? [255, 122, 69, 255],
                index: null,
              }}
              colorSpace={colorSpace}
              recent={recent}
              inline
              label={t.text.gradientEnd}
              onChange={(c) => updateGradientStopColor('end', [...c.rgba])}
              onClose={() => {
                setFillPickerTarget(null);
                sealLayerText();
              }}
            />
          )}
        </div>
      )}

      <div className={styles.detailDivider} />

      <div className={styles.textColorBlock}>
        <div className={editorStyles.paramRow}>
          <label htmlFor={strokeWId} className={editorStyles.paramLabel}>
            {t.text.stroke}
          </label>
          <div className={editorStyles.paramControls}>
            <Swatch
              color={{ rgba: strokeColor, index: null }}
              colorSpace={colorSpace}
              disabled={isDisabled}
              label={`${t.text.strokeColor} ${toHex(strokeColor)}`}
              pressed={strokePickerOpen}
              onClick={() => !isDisabled && setStrokePickerOpen((v) => !v)}
            />
            <NumberInput
              id={strokeWId}
              className={`${editorStyles.number} ${editorStyles.numberCompact}`}
              value={Math.round(strokeWidth)}
              min={TEXT_STROKE_WIDTH_MIN}
              max={TEXT_STROKE_WIDTH_MAX}
              integer={false}
              disabled={isDisabled}
              onValue={(w) =>
                applyParams(
                  { stroke: w > 0 ? { color: strokeColor, width: w, join: strokeJoin } : null },
                  { mode: 'merge' },
                )
              }
              onSeal={sealLayerText}
            />
            <span className={editorStyles.paramUnit}>px</span>
          </div>
        </div>
        {strokePickerOpen && !isDisabled && (
          <ColorPicker
            color={{ rgba: strokeColor, index: null }}
            colorSpace={colorSpace}
            recent={recent}
            inline
            label={t.text.strokeColor}
            onChange={(c) =>
              applyParams(
                {
                  stroke: {
                    color: [...c.rgba],
                    width: strokeWidth > 0 ? strokeWidth : 2,
                    join: strokeJoin,
                  },
                },
                { mode: 'merge' },
              )
            }
            onClose={() => {
              setStrokePickerOpen(false);
              sealLayerText();
            }}
          />
        )}
      </div>

      {strokeWidth > 0 && (
        <div className={editorStyles.paramRow}>
          <span className={editorStyles.paramLabel}>{t.text.strokeJoin}</span>
          <Segmented<VectorStrokeJoin>
            label={t.text.strokeJoin}
            value={strokeJoin}
            options={VECTOR_STROKE_JOINS.map((j) => ({
              value: j,
              label: t.text.strokeJoins[j],
              disabled: isDisabled,
            }))}
            onChange={(join) =>
              applyParams(
                { stroke: { color: strokeColor, width: strokeWidth, join } },
                { mode: 'step' },
              )
            }
          />
        </div>
      )}

      {showVariations && (
        <>
          <div className={styles.detailDivider} />
          <div className={styles.fontPopHead}>
            <span className={editorStyles.paramLabel}>{t.text.variations}</span>
            {params.variations.length > 0 && (
              <button
                type="button"
                className={styles.linkBtn}
                disabled={isDisabled}
                onClick={() => applyParams({ variations: [] }, { mode: 'step' })}
              >
                {t.text.variationReset}
              </button>
            )}
          </div>
          {COMMON_VARIATION_AXES.map((axis) => {
            const cur =
              params.variations.find((v) => v.tag === axis.tag)?.value ?? axis.defaultValue;
            const shownCur = pendingAxes[axis.tag] ?? cur;
            return (
              <div key={axis.tag} className={editorStyles.paramRow}>
                <span className={editorStyles.paramLabel}>
                  {t.text.variationAxes[axis.tag] ?? axis.tag}
                </span>
                <div className={editorStyles.paramControls}>
                  <TextRangeSlider
                    ariaLabel={t.text.variationAxes[axis.tag] ?? axis.tag}
                    min={axis.min}
                    max={axis.max}
                    step={axis.step}
                    disabled={isDisabled}
                    value={cur}
                    scopeKey={`${layer.id}:${axis.tag}`}
                    onPreview={(v) => setVariationAxis(axis.tag, v, 'preview')}
                    onCommit={(v) => setVariationAxis(axis.tag, v, 'step')}
                    onMerge={(v) => setVariationAxis(axis.tag, v, 'merge')}
                    onCancel={(start) => {
                      const rest = params.variations.filter((v) => v.tag !== axis.tag);
                      cancelSliderPreview({
                        variations: [...rest, { tag: axis.tag, value: start }],
                      });
                    }}
                    onSeal={sealLayerText}
                    onShownChange={(v) =>
                      setPendingAxes((prev) =>
                        prev[axis.tag] === v ? prev : { ...prev, [axis.tag]: v },
                      )
                    }
                  />
                  <span className={editorStyles.paramUnit}>{Math.round(shownCur)}</span>
                </div>
              </div>
            );
          })}
        </>
      )}

      <div className={styles.detailDivider} />
      <div className={styles.fontPopHead}>
        <span className={editorStyles.paramLabel}>{t.text.fallbackFonts}</span>
        <FontPickerPopover
          selectedItemId={null}
          buttonLabel={t.text.fallbackAdd}
          ariaLabel={t.text.fallbackAdd}
          buttonClassName={editorStyles.miniActionBtn}
          disabled={
            isDisabled || primaryFontId === null || fallbackEntries.length >= TEXT_MAX_FALLBACKS
          }
          placement="left"
          closeOnSelect
          onPick={handleAddFallback}
        />
      </div>
      {fallbackEntries.length > 0 && (
        <div className={styles.fallbackList}>
          {fallbackEntries.map((entry, idx) => {
            const f = findLibraryFontById(libraryFonts, entry.itemId);
            const baseName = f ? libraryFontDisplayName(f) : `#${entry.itemId}`;
            const name =
              f && f.faces > 1
                ? `${baseName} (${t.text.faceChip(String(entry.faceIndex))})`
                : baseName;
            return (
              <span
                key={`${entry.itemId}:${entry.faceIndex}:${idx}`}
                className={styles.fallbackChip}
              >
                <span>{name}</span>
                <button
                  type="button"
                  className={styles.fallbackRemoveBtn}
                  disabled={isDisabled}
                  aria-label={t.text.fallbackRemove(name)}
                  onClick={() => handleRemoveFallback(idx)}
                >
                  <CloseIcon size={10} strokeWidth={2.2} />
                </button>
              </span>
            );
          })}
        </div>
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
