import { type ReactNode, useEffect, useMemo, useState } from 'react';
import { AlignCenterIcon } from '../../../../components/icons/AlignCenterIcon';
import { AlignEndIcon } from '../../../../components/icons/AlignEndIcon';
import { AlignStartIcon } from '../../../../components/icons/AlignStartIcon';
import { editor } from '../../../../i18n/ja/editor';
import editorStyles from '../../Editor.module.css';
import styles from '../ToolCapsule.module.css';
import { useEditorStore } from '../../editorStore';
import { toHex } from '../color';
import { ColorPicker, Swatch } from '../ColorPicker';
import {
  applyFontSelection,
  cancelLayerTextPreview,
  commitLayerText,
  previewLayerText,
  resolveTextLayerFontSlots,
  sealLayerText,
  updateInlineTextParams,
  useImageStore,
} from '../imageStore';
import { ensureLibraryFonts, useFontCatalogStore } from '../fontCatalog';
import { FontPickerPopover } from '../FontPickerPopover';
import { TextDetailPopover } from '../TextDetailPopover';
import { findLayer, isEffectivelyLocked } from '../layerTransform';
import {
  parseTextRenderParams,
  primaryFillColor,
  TEXT_ALIGNS,
  TEXT_FONT_SIZE_MAX,
  TEXT_FONT_SIZE_MIN,
  type TextAlign,
  type TextRenderParams,
} from '../textParams';
import { useToolStore } from '../toolStore';
import { NumberField } from './CapsulePrimitives';

const t = editor;

const TEXT_ALIGN_ICONS: Record<TextAlign, ReactNode> = {
  start: <AlignStartIcon size={13} />,
  center: <AlignCenterIcon size={13} />,
  end: <AlignEndIcon size={13} />,
};

/**
 * 文字ツール（T）の下部ガラスカプセル（M25 段 5。docs/design.md §3.1・ImageTextShapes.html 準拠）：
 * ［書体 ▾］・サイズ（1–2000）・［色］・揃えセグメント・［詳細 ▾］（1280×800＋オーバーレイ Q 同居時も 1 行 ≤ 540px）。
 */
export function TextGroup({ compareDisabled }: { compareDisabled: boolean }) {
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
      <div className={editorStyles.iconSeg} role="group" aria-label={t.text.alignLabel}>
        {TEXT_ALIGNS.map((al) => (
          <button
            key={al}
            type="button"
            className={editorStyles.iconSegBtn}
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
