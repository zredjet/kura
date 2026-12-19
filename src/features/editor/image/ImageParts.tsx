import {
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useMemo,
} from 'react';

import { BucketIcon } from '../../../components/icons/BucketIcon';
import { CropIcon } from '../../../components/icons/CropIcon';
import { EraserIcon } from '../../../components/icons/EraserIcon';
import { EyedropperIcon } from '../../../components/icons/EyedropperIcon';
import { HandIcon } from '../../../components/icons/HandIcon';
import { MinusIcon } from '../../../components/icons/MinusIcon';
import { PenIcon } from '../../../components/icons/PenIcon';
import { PlusIcon } from '../../../components/icons/PlusIcon';
import { ja } from '../../../i18n/ja';
import { formatCount } from '../../../lib/format';
import styles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import { OpsPanel, type ParamFieldOverrides } from '../OpsPanel';
import { findFirstWidenNode, insertFormatAt, predictAddWiden } from './formatWiden';
import { formatOfExt } from './imageFormats';
import { editorZoom, selectTool, startCompare, stopCompare, useImageStore } from './imageStore';
import { PresetPopover } from './PresetPopover';
import { EDITOR_TOOLS, type EditorTool, useToolStore } from './toolStore';
import { formatCanBeTransparent, zoomPercent } from './viewMath';
import { HistogramBox } from './widgets/HistogramBox';
import { hasImageCustomBody, ImageOpBody } from './widgets/ImageOpBody';

/*
 * 画像エディタの殻に置く部品（design.md §3.1「画像エディタ」。M13 の段 6a で `Editor.tsx` から分けた）：
 * 上部の道具カプセル＋比較ホールドカプセル（M19 段 7）、名前の下の一行、左下の座標・右下の倍率、
 * 右パネルの「操作」（案 A：上部出力ヒストグラム・プリセット・6 種専用部品・形式拡張バッジ）。
 * キャンバスは `EditorCanvas`、下のカプセルは `ToolSettings`。
 */

const t = ja.editor;

const TOOL_ICONS: Record<EditorTool, ReactNode> = {
  hand: <HandIcon size={16} />,
  crop: <CropIcon size={16} />,
  pen: <PenIcon size={16} />,
  eraser: <EraserIcon size={16} />,
  fill: <BucketIcon size={16} />,
  eyedropper: <EyedropperIcon size={16} />,
};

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
      className={styles.cmpBtn}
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
      <span className={styles.cmpKey} aria-hidden="true">
        {shortcut}
      </span>
    </button>
  );
}

/** 上部の道具のカプセル＋比較ホールドカプセル（［元 \］・［操作の前 ⇧\］）。 */
export function ImageTools() {
  const temporary = useImageStore((s) => s.temporary);
  const format = useImageStore((s) => s.view?.format ?? null);
  const crop = useImageStore((s) => s.crop);
  const compare = useImageStore((s) => s.compare);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const open = useEditorStore((s) => s.phase === 'open');
  const hasOps = useEditorStore((s) => s.doc.order.length > 0);
  const hasSelected = useEditorStore((s) => s.selected !== null && s.doc.nodes[s.selected] != null);
  const tool = useToolStore((s) => s.tool);
  const shown = temporary ?? tool;
  // C4: WB スポイト待機中は比較ボタンを無効化し、ノード入力比較と衝突させない
  const compareBaseDisabled = !open || crop !== null || wbPick !== null;
  const activeHold = compare && compare.source !== 'wbPick' ? compare.mode : null;

  return (
    <div className={styles.topToolsWrap}>
      <div className={styles.tools} role="group" aria-label={t.tools}>
        {EDITOR_TOOLS.map((id) => {
          const label = t.withKey(t.toolNames[id], t.toolKeys[id]);
          const unavailable = id === 'eraser' && format !== null && !formatCanBeTransparent(format);
          return (
            <button
              key={id}
              type="button"
              className={styles.tool}
              aria-label={label}
              title={unavailable ? t.eraserUnavailable : label}
              aria-pressed={shown === id}
              disabled={!open || unavailable}
              onClick={() => selectTool(id)}
            >
              {TOOL_ICONS[id]}
            </button>
          );
        })}
      </div>
      <div className={styles.compareBar} role="group" aria-label={t.compare.group}>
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
    </div>
  );
}

/** 「64 × 64 · PNG · Display P3」（「未保存」は名前の横の印）。 */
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
  return <span className={styles.meta}>{meta}</span>;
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
      <div className={styles.coords} aria-live="off">
        {pointer && <span>{t.coords(formatCount(pointer[0]), formatCount(pointer[1]))}</span>}
        {level > 0 && <span className={styles.reduced}>{t.reduced}</span>}
      </div>
      <div className={styles.zoom} role="group" aria-label={t.zoom}>
        <button
          type="button"
          className={styles.iconButton}
          aria-label={t.zoomOut}
          title={t.zoomOut}
          onClick={() => editorZoom(-1)}
        >
          <MinusIcon size={14} strokeWidth={2} />
        </button>
        <span className={styles.zoomValue}>{zoomPercent(zoom)}</span>
        <button
          type="button"
          className={styles.iconButton}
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

const IMAGE_PARAM_FIELDS: ParamFieldOverrides = {
  hasCustomBody: hasImageCustomBody,
  customBody: ImageOpBody,
};

/**
 * 右パネルの「操作」（M19 段 7 案 A）：
 * - 上部：スリム化した出力ヒストグラム（折りたたみ可）
 * - 「操作を追加」の横に［プリセット］（レシピ見本モード `recipe !== null` では出さない。C7）
 * - 6 種の専用調整・回転部品を差し込み、形式拡張バッジ・注記を `view.nodes` から厳密に表示する。
 */
export function ImageOps() {
  const w = useImageStore((s) => s.view?.fullWidth ?? null);
  const h = useImageStore((s) => s.view?.fullHeight ?? null);
  const colorSpace = useImageStore((s) => s.view?.colorSpace ?? 'srgb');
  const hasUnmanaged = useImageStore((s) => s.view?.unmanagedColorProfile != null);
  const unmanagedName = useImageStore((s) => s.view?.unmanagedColorProfile?.name ?? null);
  const viewFormat = useImageStore((s) => s.view?.format ?? null);
  const viewNodes = useImageStore((s) => s.view?.nodes);
  const doc = useEditorStore((s) => s.doc);
  const selected = useEditorStore((s) => s.selected);
  const isRecipeMode = useEditorStore((s) => s.recipe !== null);

  const size = useMemo(() => (w !== null && h !== null ? { w, h } : null), [w, h]);
  const extraWarnings = useMemo(
    () => (hasUnmanaged ? [t.unmanagedColorProfile(unmanagedName)] : undefined),
    [hasUnmanaged, unmanagedName],
  );
  const firstWiden = useMemo(() => findFirstWidenNode(doc, viewNodes), [doc, viewNodes]);
  const insertFmt = useMemo(
    () => insertFormatAt(selected, viewFormat, viewNodes),
    [selected, viewFormat, viewNodes],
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
      return <p className={styles.widenNote}>{text}</p>;
    },
    [firstWiden],
  );

  return (
    <OpsPanel
      size={size}
      fields={IMAGE_PARAM_FIELDS}
      colorSpace={colorSpace}
      extraWarnings={extraWarnings}
      top={<HistogramBox />}
      headerActions={!isRecipeMode ? <PresetPopover /> : undefined}
      addOpBadge={addOpBadge}
      nodeBadge={nodeBadge}
      nodeNote={nodeNote}
    />
  );
}
