import {
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
} from 'react';

import { CanvasBgPicker } from '../../../components/CanvasBgPicker/CanvasBgPicker';
import { MinusIcon } from '../../../components/icons/MinusIcon';
import { PlusIcon } from '../../../components/icons/PlusIcon';
import { editor } from '../../../i18n/ja/editor';
import { formatCount } from '../../../lib/format';
import {
  type BackboneUnit,
  hasDownstreamGeometry,
  insertionBackboneIndex,
  parseBackboneUnits,
} from '../backboneUnits';
import editorStyles from '../Editor.module.css';
import styles from './LayersPanel.module.css';
import { useEditorStore } from '../editorStore';
import { OpsPanel } from '../OpsPanel';
import { findFirstWidenNode, insertFormatAt, predictAddWiden } from './formatWiden';
import { formatOfExt } from './imageFormats';
import { GuidesSnapPopover } from './GuidesSnapPopover';
import { ImageLayersPanel } from './ImageLayersPanel';
import { ImageMaskPane, OpacityRow } from './ImageMaskPane';
import {
  applySelectionAdjust,
  editorZoom,
  isMultiFrameImage,
  setImageRightTab,
  startCompare,
  startPerspective,
  stopCompare,
  useImageStore,
} from './imageStore';
import { MaskThumbnail } from './MaskThumbnail';
import { PresetPopover } from './PresetPopover';
import { zoomPercent } from './viewMath';
import { HistogramBox } from './widgets/HistogramBox';
import { IMAGE_PARAM_FIELDS } from './widgets/ImageOpBody';

/*
 * 画像エディタのシェルに置く部品（design.md §3.1「画像エディタ」。M13 の段 6a で `Editor.tsx` から分けた）：
 * 上部中央の比較ホールドカプセル（M19 段 7・M21 案 1C でツールは左縦レール `ImageToolRail` へ移設）、
 * 名前の下の一行、左下の座標・右下の倍率、右パネルの「操作」（案 A：上部出力ヒストグラム・プリセット・6 種専用部品・
 * 形式拡張バッジ）。キャンバスは `EditorCanvas`、下のカプセルは `ToolSettings`。
 */

const t = editor;

/** 画素形式の表示名（`image.convert` の列挙表記を再利用）。 */
function pixelFormatLabel(fmt: string): string {
  return t.ops['image.convert']?.values?.format?.[fmt] ?? fmt;
}

/** 比較ホールドボタン 1 つ（押している間だけ比較表示、離したら 0 ms で通常表示へ戻す）。 */
function CompareHoldButton({
  mode,
  label,
  shortcut,
  ariaLabel,
  title,
  disabled,
  pressed,
}: {
  mode: 'original' | 'beforeOp';
  label: string;
  shortcut: string;
  ariaLabel: string;
  title: string;
  disabled: boolean;
  pressed: boolean;
}) {
  // M7: 無効化へ遷移した時点でポインタホールド比較中なら確実に解除する
  useEffect(() => {
    if (!disabled) return;
    const cmp = useImageStore.getState().compare;
    if (cmp?.source === 'pointer' && cmp.mode === mode) {
      stopCompare();
    }
  }, [disabled, mode]);

  const releasePointerCompare = () => {
    if (useImageStore.getState().compare?.source === 'pointer') {
      stopCompare();
    }
  };
  const onPointerDown = (e: PointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0 || disabled) return;
    e.preventDefault();
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // jsdom 等で未対応の場合は無視
    }
    void startCompare(mode, 'pointer');
  };
  const onKeyDown = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (disabled || e.repeat) return;
    if (e.key === ' ' || e.key === 'Enter') {
      e.preventDefault();
      void startCompare(mode, 'pointer');
    }
  };
  const onKeyUp = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (e.key === ' ' || e.key === 'Enter') {
      e.preventDefault();
      releasePointerCompare();
    }
  };
  return (
    <button
      type="button"
      className={editorStyles.cmpBtn}
      data-key-owner="true"
      aria-label={ariaLabel}
      title={title}
      aria-pressed={pressed}
      disabled={disabled}
      onPointerDown={onPointerDown}
      onPointerUp={releasePointerCompare}
      onPointerCancel={releasePointerCompare}
      onLostPointerCapture={releasePointerCompare}
      onBlur={releasePointerCompare}
      onKeyDown={onKeyDown}
      onKeyUp={onKeyUp}
    >
      <span>{label}</span>
      <span className={editorStyles.cmpKey} aria-hidden="true">
        {shortcut}
      </span>
    </button>
  );
}

/** 上部中央の比較ホールドカプセル（［元 \］・［操作の前 ⇧\］。M21 案 1C でツールは左縦レールへ移設）。 */
export function ImageTools() {
  const crop = useImageStore((s) => s.crop);
  const freeTransform = useImageStore((s) => s.freeTransform);
  const perspective = useImageStore((s) => s.perspective);
  const liquifyStreaming = useImageStore((s) => s.liquifyStreaming);
  const textEdit = useImageStore((s) => s.textEdit);
  const shapeCreateDraft = useImageStore((s) => s.shapeCreateDraft);
  const shapeHandleDraft = useImageStore((s) => s.shapeHandleDraft);
  const penCreateDraft = useImageStore((s) => s.penCreateDraft);
  const penHandleDraft = useImageStore((s) => s.penHandleDraft);
  const compare = useImageStore((s) => s.compare);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const open = useEditorStore((s) => s.phase === 'open');
  const hasOps = useEditorStore((s) => s.doc.order.length > 0);
  const hasSelected = useEditorStore((s) => s.selected !== null && s.doc.nodes[s.selected] != null);
  // C4 / M24 / M25 / M26: 切り抜き・自由変形／ワープ・遠近の補正・ゆがみ中・インライン文字／図形／ベクターペン編集中・WB スポイト待機中・ML 推論中は比較ボタンを無効化する
  const compareBaseDisabled =
    !open ||
    mlBusy ||
    crop !== null ||
    freeTransform !== null ||
    perspective !== null ||
    liquifyStreaming ||
    textEdit !== null ||
    shapeCreateDraft !== null ||
    shapeHandleDraft !== null ||
    penCreateDraft !== null ||
    penHandleDraft !== null ||
    wbPick !== null;
  const activeHold = compare && compare.source !== 'wbPick' ? compare.mode : null;

  return (
    <div className={editorStyles.topToolsWrap}>
      <div className={editorStyles.compareBar} role="group" aria-label={t.compare.group}>
        <CompareHoldButton
          mode="original"
          label={t.compare.original}
          shortcut={t.compare.originalKey}
          ariaLabel={t.compare.originalLabel}
          title={t.compare.originalTitle}
          disabled={compareBaseDisabled || !hasOps}
          pressed={activeHold === 'original'}
        />
        <CompareHoldButton
          mode="beforeOp"
          label={t.compare.beforeOp}
          shortcut={t.compare.beforeOpKey}
          ariaLabel={t.compare.beforeOpLabel}
          title={t.compare.beforeOpTitle}
          disabled={compareBaseDisabled || !hasSelected}
          pressed={activeHold === 'beforeOp'}
        />
      </div>
      <GuidesSnapPopover disabled={!open || mlBusy} />
      <CanvasBgPicker variant="popover" surface="scrim" disabled={!open || mlBusy} />
    </div>
  );
}

/** 「64 × 64 · PNG · Display P3」（「未保存」は名前の横のマーク）。 */
export function ImageMeta() {
  const view = useImageStore((s) => s.view);
  const source = useEditorStore((s) => s.source);
  const item = useEditorStore((s) => s.item);
  const w = view?.fullWidth ?? source?.width ?? item?.width ?? null;
  const h = view?.fullHeight ?? source?.height ?? item?.height ?? null;
  // アイテムの今のファイルの形式（source.format は画素の形式で、ファイルの形式ではない。元と違う形式で保存したあとは
  // 元の形式ではない：「元と同じ」の判定は originalFormatOf）
  const format = (formatOfExt(item?.ext) ?? item?.ext ?? '').toUpperCase();
  const colorSpace = view?.colorSpace === 'display-p3' ? t.colorSpaces.displayP3 : null;
  const meta = [
    w !== null && h !== null ? t.size(formatCount(w), formatCount(h)) : null,
    format || null,
    colorSpace,
  ]
    .filter(Boolean)
    .join(' · ');
  return <span className={editorStyles.meta}>{meta}</span>;
}

/** 左下に座標と「縮小して表示中」、右下に倍率。 */
export function ImageStatus() {
  const pointer = useImageStore((s) => s.pointer);
  const level = useImageStore((s) => s.view?.level ?? 0);
  const zoom = useImageStore((s) => s.zoom);
  const open = useEditorStore((s) => s.phase === 'open');
  if (!open) return null;
  return (
    <>
      <div className={editorStyles.coords} aria-live="off">
        {pointer && <span>{t.coords(formatCount(pointer[0]), formatCount(pointer[1]))}</span>}
        {level > 0 && <span className={editorStyles.reduced}>{t.reduced}</span>}
      </div>
      <div className={editorStyles.zoom} role="group" aria-label={t.zoom}>
        <button
          type="button"
          className={editorStyles.iconButton}
          aria-label={t.zoomOut}
          title={t.zoomOut}
          onClick={() => editorZoom(-1)}
        >
          <MinusIcon size={14} strokeWidth={2} />
        </button>
        <span className={editorStyles.zoomValue}>{zoomPercent(zoom)}</span>
        <button
          type="button"
          className={editorStyles.iconButton}
          aria-label={t.zoomIn}
          title={t.zoomIn}
          onClick={() => editorZoom(1)}
        >
          <PlusIcon size={14} strokeWidth={2} />
        </button>
      </div>
    </>
  );
}

/**
 * 右パネル（M19 段 7 案 A ＋ M22 段 6 案 L4）：
 * - 複数フレーム画像：従来の「操作」パネルのみ（上部出力ヒストグラム内蔵）。
 * - 1 枚画像：上部固定の共有出力ヒストグラム＋`［レイヤー｜操作］` WAI-ARIA 2 タブ切替。
 */
export function ImageOps() {
  const view = useImageStore((s) => s.view);
  const rightTab = useImageStore((s) => s.rightTab);
  const w = view?.fullWidth ?? null;
  const h = view?.fullHeight ?? null;
  const colorSpace = view?.colorSpace ?? 'srgb';
  const hasUnmanaged = view?.unmanagedColorProfile != null;
  const unmanagedName = view?.unmanagedColorProfile?.name ?? null;
  const viewFormat = view?.format ?? null;
  const viewNodes = view?.nodes;
  const spaceReset = Boolean(view?.spaceReset);
  const hasAssetSettings = useImageStore((s) => s.hasAssetSettings);
  const selection = useImageStore((s) => s.selection);
  const doc = useEditorStore((s) => s.doc);
  const source = useEditorStore((s) => s.source);
  const selected = useEditorStore((s) => s.selected);
  const isRecipeMode = useEditorStore((s) => s.recipe !== null);
  const tabsId = useId();
  const layersTabRef = useRef<HTMLButtonElement>(null);
  const opsTabRef = useRef<HTMLButtonElement>(null);
  const layersTabDisabled = useImageStore((s) => s.mlBusy !== null);

  const multiFrame = isMultiFrameImage(view, source);
  const hasActiveSelection = !multiFrame && Boolean(selection?.active && !selection.empty);
  const unitsCount = useMemo(() => parseBackboneUnits(doc).length, [doc]);
  const layersCount = view?.layers?.layers.length ?? 0;

  const size = useMemo(() => (w !== null && h !== null ? { w, h } : null), [w, h]);
  const extraWarnings = useMemo(() => {
    const list: string[] = [];
    if (hasUnmanaged) list.push(t.unmanagedColorProfile(unmanagedName));
    if (spaceReset && hasAssetSettings === true) {
      list.push(t.transform.spaceResetOpsWarning);
    }
    return list.length > 0 ? list : undefined;
  }, [hasUnmanaged, unmanagedName, spaceReset, hasAssetSettings]);
  const firstWiden = useMemo(() => findFirstWidenNode(doc, viewNodes), [doc, viewNodes]);
  const insertFmt = useMemo(
    () => insertFormatAt(selected, viewFormat, viewNodes, doc),
    [selected, viewFormat, viewNodes, doc],
  );

  const onAddWithSelection = useCallback((opId: string) => {
    const st = useEditorStore.getState();
    const curUnits = parseBackboneUnits(st.doc);
    const insertIdx = insertionBackboneIndex(curUnits, st.selected);
    const at =
      insertIdx < curUnits.length && !hasDownstreamGeometry(curUnits, st.doc, insertIdx)
        ? insertIdx
        : null;
    applySelectionAdjust(opId, at);
  }, []);

  const renderMaskThumb = useCallback(
    (unit: BackboneUnit) => (
      <MaskThumbnail nodeId={unit.repId} variant="row" className={styles.maskThumbCanvas} />
    ),
    [],
  );

  const renderMaskPane = useCallback(
    (unit: BackboneUnit) => <ImageMaskPane key={unit.repId} unit={unit} />,
    [],
  );

  const renderAdjustFooter = useCallback(
    (unit: BackboneUnit) => {
      if (unit.kind === 'maskedAdjust' && unit.blendId !== null) {
        return <OpacityRow nodeId={unit.blendId} footer />;
      }
      if (unit.kind === 'maskFill') {
        return <OpacityRow nodeId={unit.repId} footer />;
      }
      if (unit.kind === 'maskErase') {
        return <OpacityRow nodeId={unit.repId} />;
      }
      if (
        unit.kind === 'plain' &&
        !multiFrame &&
        doc.nodes[unit.repId]?.op === 'image.perspective'
      ) {
        const enabled = doc.nodes[unit.repId]?.enabled ?? false;
        return (
          <div className={editorStyles.opsFootActionRow}>
            <button
              type="button"
              className={editorStyles.opsFootActionBtn}
              disabled={!enabled}
              onClick={() => startPerspective(unit.repId)}
            >
              {t.transform.perspEditOnCanvas}
            </button>
          </div>
        );
      }
      return null;
    },
    [doc.nodes, multiFrame],
  );

  const addOpBadge = useCallback(
    (opId: string): string | null => {
      const kind = predictAddWiden(opId, insertFmt);
      if (kind === 'grayToRgb') return t.widenBadgeRgb;
      if (kind === 'indexedToRgba') return t.widenBadgeRgba;
      return null;
    },
    [insertFmt],
  );

  const nodeBadge = useCallback(
    (nodeId: number): string | null => {
      if (!firstWiden || firstWiden.nodeId !== nodeId) return null;
      return firstWiden.kind === 'grayToRgb' ? t.widenBadgeRgb : t.widenBadgeRgba;
    },
    [firstWiden],
  );

  const nodeNote = useCallback(
    (nodeId: number): ReactNode => {
      if (!firstWiden || firstWiden.nodeId !== nodeId) return null;
      const text =
        firstWiden.kind === 'grayToRgb'
          ? t.widenNoteGrayToRgb(
              pixelFormatLabel(firstWiden.inFormat),
              pixelFormatLabel(firstWiden.outFormat),
            )
          : t.widenNoteIndexedToRgba;
      return <p className={editorStyles.widenNote}>{text}</p>;
    },
    [firstWiden],
  );

  const opsPanel = (withTopHist: boolean) => (
    <OpsPanel
      size={size}
      fields={IMAGE_PARAM_FIELDS}
      colorSpace={colorSpace}
      extraWarnings={extraWarnings}
      top={withTopHist ? <HistogramBox /> : undefined}
      headerActions={!isRecipeMode ? <PresetPopover isFrames={multiFrame} /> : undefined}
      addOpBadge={addOpBadge}
      hasActiveSelection={hasActiveSelection}
      onAddWithSelection={onAddWithSelection}
      isFrames={multiFrame}
      nodeBadge={nodeBadge}
      nodeNote={nodeNote}
      renderMaskThumb={renderMaskThumb}
      renderMaskPane={renderMaskPane}
      renderAdjustFooter={renderAdjustFooter}
    />
  );

  if (multiFrame) {
    return opsPanel(true);
  }

  const layersTabId = `${tabsId}-layers`;
  const opsTabId = `${tabsId}-ops`;
  const panelId = `${tabsId}-panel`;

  const onTabKeyDown = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (useImageStore.getState().mlBusy !== null) return;
    let next: 'layers' | 'ops' | null = null;
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
      next = rightTab === 'layers' ? 'ops' : 'layers';
    } else if (e.key === 'Home') {
      next = 'layers';
    } else if (e.key === 'End') {
      next = 'ops';
    }
    if (!next) return;
    e.preventDefault();
    e.stopPropagation();
    setImageRightTab(next);
    (next === 'layers' ? layersTabRef : opsTabRef).current?.focus();
  };

  return (
    <div className={styles.imageRightRoot}>
      <div className={styles.panelHistWrap}>
        <HistogramBox />
      </div>
      <div className={styles.panelTabsWrap}>
        <div
          className={editorStyles.segFull}
          role="tablist"
          aria-label={t.layers.panelTabsLabel}
          data-key-owner="true"
        >
          <button
            ref={layersTabRef}
            id={layersTabId}
            type="button"
            role="tab"
            aria-selected={rightTab === 'layers'}
            aria-controls={panelId}
            tabIndex={rightTab === 'layers' ? 0 : -1}
            disabled={layersTabDisabled}
            data-key-owner="true"
            onClick={() => setImageRightTab('layers')}
            onKeyDown={onTabKeyDown}
          >
            <span>{t.layers.tabLayers}</span>
            <span className={styles.tabCount}>{formatCount(layersCount)}</span>
          </button>
          <button
            ref={opsTabRef}
            id={opsTabId}
            type="button"
            role="tab"
            aria-selected={rightTab === 'ops'}
            aria-controls={panelId}
            tabIndex={rightTab === 'ops' ? 0 : -1}
            disabled={layersTabDisabled}
            data-key-owner="true"
            onClick={() => setImageRightTab('ops')}
            onKeyDown={onTabKeyDown}
          >
            <span>{t.layers.tabOps}</span>
            <span className={styles.tabCount}>{formatCount(unitsCount)}</span>
          </button>
        </div>
      </div>
      <div
        id={panelId}
        role="tabpanel"
        aria-labelledby={rightTab === 'layers' ? layersTabId : opsTabId}
        className={styles.panelTabContent}
      >
        {rightTab === 'layers' ? <ImageLayersPanel /> : opsPanel(false)}
      </div>
    </div>
  );
}
