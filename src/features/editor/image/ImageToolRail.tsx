import {
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';

import { BlurDropIcon } from '../../../components/icons/BlurDropIcon';
import { BucketIcon } from '../../../components/icons/BucketIcon';
import { BurnIcon } from '../../../components/icons/BurnIcon';
import { ClickSelectIcon } from '../../../components/icons/ClickSelectIcon';
import { CloneStampIcon } from '../../../components/icons/CloneStampIcon';
import { ColorRangeIcon } from '../../../components/icons/ColorRangeIcon';
import { CropIcon } from '../../../components/icons/CropIcon';
import { DodgeIcon } from '../../../components/icons/DodgeIcon';
import { EraserIcon } from '../../../components/icons/EraserIcon';
import { EyedropperIcon } from '../../../components/icons/EyedropperIcon';
import { FreeTransformIcon } from '../../../components/icons/FreeTransformIcon';
import { GradientIcon } from '../../../components/icons/GradientIcon';
import { HandIcon } from '../../../components/icons/HandIcon';
import { HealBrushIcon } from '../../../components/icons/HealBrushIcon';
import { LassoIcon } from '../../../components/icons/LassoIcon';
import { LiquifyIcon } from '../../../components/icons/LiquifyIcon';
import { MagicWandIcon } from '../../../components/icons/MagicWandIcon';
import { MoveIcon } from '../../../components/icons/MoveIcon';
import { PenIcon } from '../../../components/icons/PenIcon';
import { PerspectiveIcon } from '../../../components/icons/PerspectiveIcon';
import { PolygonLassoIcon } from '../../../components/icons/PolygonLassoIcon';
import { SelectBrushIcon } from '../../../components/icons/SelectBrushIcon';
import { SelectEllipseIcon } from '../../../components/icons/SelectEllipseIcon';
import { SelectRectIcon } from '../../../components/icons/SelectRectIcon';
import { SelectSubjectIcon } from '../../../components/icons/SelectSubjectIcon';
import { ShapeArrowIcon } from '../../../components/icons/ShapeArrowIcon';
import { ShapeEllipseIcon } from '../../../components/icons/ShapeEllipseIcon';
import { ShapeLineIcon } from '../../../components/icons/ShapeLineIcon';
import { ShapePolygonIcon } from '../../../components/icons/ShapePolygonIcon';
import { ShapeRectIcon } from '../../../components/icons/ShapeRectIcon';
import { ShapeRoundedRectIcon } from '../../../components/icons/ShapeRoundedRectIcon';
import { ShapeStarIcon } from '../../../components/icons/ShapeStarIcon';
import { SharpenIcon } from '../../../components/icons/SharpenIcon';
import { SmudgeIcon } from '../../../components/icons/SmudgeIcon';
import { SoftBrushIcon } from '../../../components/icons/SoftBrushIcon';
import { SpongeIcon } from '../../../components/icons/SpongeIcon';
import { SpotHealIcon } from '../../../components/icons/SpotHealIcon';
import { TextToolIcon } from '../../../components/icons/TextToolIcon';
import { VectorPenIcon } from '../../../components/icons/VectorPenIcon';
import { WarpIcon } from '../../../components/icons/WarpIcon';
import { editor } from '../../../i18n/ja/editor';
import { isImeKey } from '../../../lib/ime';
import styles from './ToolCapsule.module.css';
import { useEditorStore } from '../editorStore';
import {
  canUseEraser,
  eraserUnavailableReason,
  isGrayFormat,
  isMultiFrameImage,
  selectTool,
  syncStageFocus,
  targetPixelFormat,
  useImageStore,
} from './imageStore';
import {
  type EditorTool,
  groupOfTool,
  HEAL_STAMP_GROUP_TOOLS,
  RETOUCH_TEXTURE_TOOLS,
  RETOUCH_TONE_TOOLS,
  type SelectionToolGroup,
  SHAPE_TOOLS,
  TOOL_RAIL_GROUPS,
  type ToolRailGroup,
  useToolStore,
} from './toolStore';

const t = editor;

/** グループボタンの長押しでポップオーバーを開くまでの時間（ms。design.md §4・案 1C）。 */
export const LONG_PRESS_MS = 320;

const POPOVER_GAP = 8;
const EDGE_GAP = 8;
const POPOVER_MIN_W = 224;

const TOOL_ICONS: Record<EditorTool, ReactNode> = {
  move: <MoveIcon size={16} />,
  freeTransform: <FreeTransformIcon size={16} />,
  warp: <WarpIcon size={16} />,
  liquify: <LiquifyIcon size={16} />,
  hand: <HandIcon size={16} />,
  crop: <CropIcon size={16} />,
  perspective: <PerspectiveIcon size={16} />,
  selectRect: <SelectRectIcon size={16} />,
  selectEllipse: <SelectEllipseIcon size={16} />,
  selectLasso: <LassoIcon size={16} />,
  selectPolygon: <PolygonLassoIcon size={16} />,
  selectWand: <MagicWandIcon size={16} />,
  selectColorRange: <ColorRangeIcon size={16} />,
  selectBrush: <SelectBrushIcon size={16} />,
  selectSubject: <SelectSubjectIcon size={16} />,
  sam: <ClickSelectIcon size={16} />,
  softBrush: <SoftBrushIcon size={16} />,
  pen: <PenIcon size={16} />,
  eraser: <EraserIcon size={16} />,
  fill: <BucketIcon size={16} />,
  gradient: <GradientIcon size={16} />,
  spotHeal: <SpotHealIcon size={16} />,
  healBrush: <HealBrushIcon size={16} />,
  cloneStamp: <CloneStampIcon size={16} />,
  smudge: <SmudgeIcon size={16} />,
  blur: <BlurDropIcon size={16} />,
  sharpen: <SharpenIcon size={16} />,
  dodge: <DodgeIcon size={16} />,
  burn: <BurnIcon size={16} />,
  sponge: <SpongeIcon size={16} />,
  text: <TextToolIcon size={16} />,
  shapeRect: <ShapeRectIcon size={16} />,
  shapeRoundedRect: <ShapeRoundedRectIcon size={16} />,
  shapeEllipse: <ShapeEllipseIcon size={16} />,
  shapePolygon: <ShapePolygonIcon size={16} />,
  shapeStar: <ShapeStarIcon size={16} />,
  shapeLine: <ShapeLineIcon size={16} />,
  shapeArrow: <ShapeArrowIcon size={16} />,
  vectorPen: <VectorPenIcon size={16} />,
  eyedropper: <EyedropperIcon size={16} />,
};

type SingleTool = 'eraser' | 'text' | 'eyedropper';

type RailSlot =
  | { kind: 'single'; tool: SingleTool }
  | { kind: 'group'; group: ToolRailGroup }
  | { kind: 'sep'; id: string };

/** 12 枠（2 + 3 + 7）＋区切り線 2 本＝実高 462px（案 R-A1・承認モック ImageTextShapes.html 準拠）。 */
const RAIL_SLOTS: readonly RailSlot[] = [
  { kind: 'group', group: 'transform' },
  { kind: 'group', group: 'cropPerspective' },
  { kind: 'sep', id: 'sep-nav' },
  { kind: 'group', group: 'shape' },
  { kind: 'group', group: 'path' },
  { kind: 'group', group: 'colorBrush' },
  { kind: 'sep', id: 'sep-select' },
  { kind: 'group', group: 'brush' },
  { kind: 'single', tool: 'eraser' },
  { kind: 'group', group: 'paintFill' },
  { kind: 'group', group: 'retouch' },
  { kind: 'single', tool: 'text' },
  { kind: 'group', group: 'vector' },
  { kind: 'single', tool: 'eyedropper' },
];

function isSelectionGroup(group: ToolRailGroup): group is SelectionToolGroup {
  return group === 'shape' || group === 'path' || group === 'colorBrush';
}

function estimatePopoverHeight(group: ToolRailGroup): number {
  if (group === 'retouch') return 380;
  if (group === 'vector') return 352;
  return 44 + TOOL_RAIL_GROUPS[group].length * 32;
}

function computeGroupPopoverPos(
  anchor: DOMRect,
  group: ToolRailGroup,
  measuredH?: number,
): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const maxH = Math.max(120, vh - EDGE_GAP * 2);
  const h = Math.min(measuredH && measuredH > 0 ? measuredH : estimatePopoverHeight(group), maxH);
  const left = Math.min(
    anchor.right + POPOVER_GAP,
    Math.max(EDGE_GAP, vw - POPOVER_MIN_W - EDGE_GAP),
  );
  const top = Math.max(EDGE_GAP, Math.min(anchor.top, vh - h - EDGE_GAP));
  return { left, top };
}

/**
 * 左端の縦ガラスツールレール（M25 案 R-A1：幅 44px・角丸 `--radius-2xl`・余白 `--space-1`・12 枠［2+3+7］・区切り 2 本・実高 462px）。
 *
 * - 9 つのツールグループ（移動・変形・ナビグループ［移動 V / 自由変形 ⌘T / ワープ / ゆがみ Y / 手のひら H］・切り抜き組［切り抜き C / 遠近の補正 ⇧C］・
 *   選択 3 組［図形選択 / パス選択 / 色とブラシ選択］・ブラシグループ［柔らかいブラシ B / ドットペン ⇧B］・塗り組［塗りつぶし G / グラデーション ⇧G］・
 *   修正・修復グループ［スポット修復 J / 修復ブラシ ⇧J / コピースタンプ S｜指先 R / ぼかし / シャープ｜覆い焼き O / 焼き込み / スポンジ］・
 *   図形・パスグループ［図形 7 種 U・⇧U｜ベクターペン P］）は直近のツールアイコン＋右下小三角を表示し、残り 3 枠（消しゴム E・文字 T・スポイト I）は
 *   単独ボタンとして配置する。
 * - 未選択時クリック＝直近ツールへ即切替、選択中再クリック／長押し 320ms／右クリック／キーボード
 *   （Space・Enter・↓・→）＝右隣にガラスグループポップオーバーを開く（`data-key-owner="true"` でキャンバスの Space 手のひらと非衝突）。
 * - 複数フレーム画像では枠 1 の手のひら H のみ有効（他 4 項目個別無効）・遠近の補正・選択 3 組・修正修復グループ・文字 T・図形パスグループを無効化し、
 *   `Indexed8` 画像では柔らかいブラシ・グラデーション・修正修復グループを無効化案内、アルファ非対応・不透明背景では消しゴムを無効化案内する。
 */
export function ImageToolRail() {
  const open = useEditorStore((s) => s.phase === 'open');
  const source = useEditorStore((s) => s.source);
  const isRecipeMode = useEditorStore((s) => s.recipe !== null);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const temporary = useImageStore((s) => s.temporary);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);
  const tool = useToolStore((s) => s.tool);
  const rulersVisible = useToolStore((s) => s.rulersVisible);
  const selectionGroups = useToolStore((s) => s.selectionGroups);
  const toolGroups = useToolStore((s) => s.toolGroups);

  const shown = temporary ?? tool;
  const activeGroup = groupOfTool(shown);
  const multiFrame = isMultiFrameImage(view, source);
  const targetFmt = targetPixelFormat(view, selectedLayerId);
  const indexed = targetFmt === 'indexed8';
  const gray = isGrayFormat(targetFmt);

  const [openGroup, setOpenGroup] = useState<ToolRailGroup | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const triggerRefs = useRef<Partial<Record<ToolRailGroup, HTMLButtonElement | null>>>({});
  const popRef = useRef<HTMLDivElement>(null);
  const pressTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const suppressClickGroup = useRef<ToolRailGroup | null>(null);
  const focusFirstItem = useRef(false);

  const clearPressTimer = () => {
    if (pressTimer.current !== null) {
      clearTimeout(pressTimer.current);
      pressTimer.current = null;
    }
  };

  useEffect(() => clearPressTimer, []);

  const groupDisabledReason = (group: ToolRailGroup): string | null => {
    if (group === 'transform') {
      // 複数フレームでも手のひら (H) を維持するため組ごと無効化せず、移動・変形 4 項目のみ個別無効化する（案 R-A1）
      return null;
    }
    if (group === 'cropPerspective') {
      // 複数フレームでも切り抜き (C) を維持するため組ごと無効化せず、遠近の補正のみ個別無効化する
      return null;
    }
    if (isSelectionGroup(group)) {
      return multiFrame ? t.selection.framesUnavailable : null;
    }
    if (group === 'retouch') {
      if (multiFrame) return t.brush.framesRetouchUnavailable;
      if (indexed) return t.brush.indexedRetouchUnavailable;
    }
    if (group === 'vector') {
      return multiFrame ? t.text.vectorFramesUnavailable : null;
    }
    return null;
  };

  const itemDisabledReason = (itemTool: EditorTool): string | null => {
    if (multiFrame) {
      if (itemTool === 'move') return t.layers.framesMoveUnavailable;
      if (itemTool === 'freeTransform' || itemTool === 'warp' || itemTool === 'liquify') {
        return t.transform.framesUnavailable;
      }
      if (itemTool === 'perspective') return t.transform.perspectiveFramesUnavailable;
    }
    if (indexed) {
      if (itemTool === 'softBrush') return t.brush.indexedSoftBrushUnavailable;
      if (itemTool === 'gradient') return t.brush.indexedGradientUnavailable;
    }
    if (gray && itemTool === 'sponge') {
      return t.brush.graySpongeUnavailable;
    }
    if (isRecipeMode && itemTool === 'sam') {
      return t.ml.samDisabledRecipeMode;
    }
    return null;
  };

  const rememberedToolOf = (group: ToolRailGroup): EditorTool => {
    if (group === 'transform') return multiFrame ? 'hand' : toolGroups.transform;
    if (group === 'cropPerspective') return multiFrame ? 'crop' : toolGroups.cropPerspective;
    if (isSelectionGroup(group)) {
      const remembered = selectionGroups[group];
      if (group === 'colorBrush' && isRecipeMode && remembered === 'sam') {
        return 'selectWand';
      }
      return remembered;
    }
    if (group === 'brush') return indexed ? 'pen' : toolGroups.brush;
    if (group === 'paintFill') return indexed ? 'fill' : toolGroups.paintFill;
    if (group === 'vector') return toolGroups.vector;
    if (gray && toolGroups.retouch === 'sponge') return 'smudge';
    return toolGroups.retouch;
  };

  // エディタ非開・ML 推論中・無効化グループ遷移時は開いているポップオーバーを閉じる
  const effectiveOpenGroup =
    open && !mlBusy && openGroup && groupDisabledReason(openGroup) === null ? openGroup : null;

  useLayoutEffect(() => {
    if (!effectiveOpenGroup) return;
    const anchor = triggerRefs.current[effectiveOpenGroup];
    if (!anchor) return;
    const measuredH = popRef.current
      ? Math.max(popRef.current.scrollHeight, popRef.current.getBoundingClientRect().height)
      : undefined;
    setPos(computeGroupPopoverPos(anchor.getBoundingClientRect(), effectiveOpenGroup, measuredH));
  }, [effectiveOpenGroup]);

  useEffect(() => {
    if (!effectiveOpenGroup) return;
    if (focusFirstItem.current) {
      focusFirstItem.current = false;
      const checked = popRef.current?.querySelector<HTMLButtonElement>(
        '[role="menuitemradio"][aria-checked="true"]:not(:disabled)',
      );
      const first = popRef.current?.querySelector<HTMLButtonElement>(
        '[role="menuitemradio"]:not(:disabled)',
      );
      (checked ?? first)?.focus();
    }
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      const trigger = triggerRefs.current[effectiveOpenGroup];
      if (popRef.current?.contains(target) || trigger?.contains(target)) return;
      suppressClickGroup.current = null;
      setOpenGroup(null);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeKey(e)) return;
      if (e.key === 'Escape' || e.key === 'ArrowLeft') {
        e.preventDefault();
        e.stopPropagation();
        const trigger = triggerRefs.current[effectiveOpenGroup];
        suppressClickGroup.current = null;
        setOpenGroup(null);
        trigger?.focus();
      }
    };
    const onResize = () => {
      const anchor = triggerRefs.current[effectiveOpenGroup];
      if (!anchor) return;
      const measuredH = popRef.current
        ? Math.max(popRef.current.scrollHeight, popRef.current.getBoundingClientRect().height)
        : undefined;
      setPos(computeGroupPopoverPos(anchor.getBoundingClientRect(), effectiveOpenGroup, measuredH));
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [effectiveOpenGroup]);

  const openGroupPopover = (group: ToolRailGroup, moveFocus: boolean) => {
    focusFirstItem.current = moveFocus;
    setOpenGroup(group);
  };

  const onGroupPointerDown = (
    group: ToolRailGroup,
    disabled: boolean,
    e: ReactPointerEvent<HTMLButtonElement>,
  ) => {
    if (disabled || e.button !== 0) return;
    suppressClickGroup.current = null;
    clearPressTimer();
    pressTimer.current = setTimeout(() => {
      pressTimer.current = null;
      suppressClickGroup.current = group;
      openGroupPopover(group, false);
    }, LONG_PRESS_MS);
  };

  const onGroupClick = (
    group: ToolRailGroup,
    remembered: EditorTool,
    isActive: boolean,
    disabled: boolean,
    el: HTMLButtonElement | null,
  ) => {
    clearPressTimer();
    if (disabled) return;
    syncStageFocus(el);
    if (suppressClickGroup.current === group) {
      suppressClickGroup.current = null;
      return;
    }
    if (effectiveOpenGroup === group) {
      setOpenGroup(null);
      return;
    }
    if (!isActive) {
      selectTool(remembered);
      return;
    }
    openGroupPopover(group, false);
  };

  const onGroupContextMenu = (
    group: ToolRailGroup,
    disabled: boolean,
    e: ReactMouseEvent<HTMLButtonElement>,
  ) => {
    e.preventDefault();
    clearPressTimer();
    if (disabled) return;
    openGroupPopover(group, false);
  };

  const onGroupKeyDown = (
    group: ToolRailGroup,
    disabled: boolean,
    e: ReactKeyboardEvent<HTMLButtonElement>,
  ) => {
    if (disabled || isImeKey(e)) return;
    if (e.key === ' ' || e.key === 'Enter' || e.key === 'ArrowDown' || e.key === 'ArrowRight') {
      e.preventDefault();
      e.stopPropagation();
      openGroupPopover(group, true);
    }
  };

  const onMenuKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (isImeKey(e) || !popRef.current) return;
    const items = Array.from(
      popRef.current.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]:not(:disabled)'),
    );
    if (items.length === 0) return;
    const idx = items.indexOf(document.activeElement as HTMLButtonElement);
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      items[(idx + 1 + items.length) % items.length]?.focus();
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      items[(idx - 1 + items.length) % items.length]?.focus();
    } else if (e.key === 'Home') {
      e.preventDefault();
      items[0]?.focus();
    } else if (e.key === 'End') {
      e.preventDefault();
      items[items.length - 1]?.focus();
    }
  };

  const renderPopItem = (itemTool: EditorTool) => {
    const checked = tool === itemTool;
    const disabledReason = itemDisabledReason(itemTool);
    return (
      <button
        key={itemTool}
        type="button"
        role="menuitemradio"
        aria-checked={checked}
        disabled={disabledReason !== null}
        title={disabledReason ?? t.withKey(t.toolNames[itemTool], t.toolKeys[itemTool])}
        className={styles.toolPopItem}
        onClick={(e) => {
          if (disabledReason !== null) return;
          syncStageFocus(e.currentTarget);
          suppressClickGroup.current = null;
          selectTool(itemTool);
          setOpenGroup(null);
        }}
      >
        {TOOL_ICONS[itemTool]}
        <span className={styles.toolPopName}>{t.toolNames[itemTool]}</span>
        {t.toolKeys[itemTool] && (
          <span className={styles.toolPopKey} aria-hidden="true">
            {t.toolKeys[itemTool]}
          </span>
        )}
      </button>
    );
  };

  return (
    <>
      <nav
        className={styles.toolRail}
        data-editor-rail=""
        data-rulers-visible={rulersVisible ? 'true' : undefined}
        aria-label={t.tools}
        onPointerDown={(e) => {
          if (e.button === 0) syncStageFocus(e.currentTarget);
        }}
      >
        {RAIL_SLOTS.map((slot) => {
          if (slot.kind === 'sep') {
            return <div key={slot.id} className={styles.railSep} role="separator" />;
          }
          if (slot.kind === 'single') {
            const id = slot.tool;
            const label = t.withKey(t.toolNames[id], t.toolKeys[id]);
            const eraserReason =
              id === 'eraser' ? eraserUnavailableReason(view, selectedLayerId) : null;
            const eraserUnavailable = id === 'eraser' && !canUseEraser(view, selectedLayerId);
            const textUnavailable = id === 'text' && multiFrame;
            const unavailable = eraserUnavailable || textUnavailable;
            const title = eraserUnavailable
              ? (eraserReason ?? t.eraserUnavailable)
              : textUnavailable
                ? t.text.framesUnavailable
                : label;
            return (
              <button
                key={id}
                type="button"
                className={styles.railTool}
                aria-label={label}
                title={title}
                aria-pressed={shown === id}
                disabled={!open || mlBusy || unavailable}
                onClick={(e) => {
                  syncStageFocus(e.currentTarget);
                  suppressClickGroup.current = null;
                  setOpenGroup(null);
                  selectTool(id);
                }}
              >
                {TOOL_ICONS[id]}
              </button>
            );
          }
          const group = slot.group;
          const remembered = rememberedToolOf(group);
          const isActive = activeGroup === group;
          const reason = groupDisabledReason(group);
          const disabled = !open || mlBusy || reason !== null;
          const groupName = t.toolGroups[group];
          const toolName = t.toolNames[remembered];
          const toolKey = t.toolKeys[remembered];
          const ariaLabel = reason
            ? isSelectionGroup(group)
              ? t.selection.framesDisabledLabel(groupName)
              : t.brush.groupDisabledLabel(groupName, reason)
            : t.selection.groupButtonLabel(groupName, toolName, toolKey);
          const title = reason ?? t.selection.groupButtonTitle(toolName, toolKey);
          return (
            <button
              key={group}
              ref={(el) => {
                triggerRefs.current[group] = el;
              }}
              type="button"
              className={styles.railTool}
              data-key-owner="true"
              data-tool-group={group}
              aria-label={ariaLabel}
              title={title}
              aria-haspopup="menu"
              aria-expanded={effectiveOpenGroup === group}
              aria-pressed={isActive}
              disabled={disabled}
              onPointerDown={(e) => onGroupPointerDown(group, disabled, e)}
              onPointerUp={clearPressTimer}
              onPointerCancel={clearPressTimer}
              onPointerLeave={clearPressTimer}
              onClick={(e) => onGroupClick(group, remembered, isActive, disabled, e.currentTarget)}
              onContextMenu={(e) => onGroupContextMenu(group, disabled, e)}
              onKeyDown={(e) => onGroupKeyDown(group, disabled, e)}
            >
              {TOOL_ICONS[remembered]}
              <svg className={styles.groupCorner} viewBox="0 0 6 6" aria-hidden="true">
                <polygon points="6,1 6,6 1,6" fill="currentColor" />
              </svg>
            </button>
          );
        })}
      </nav>
      {effectiveOpenGroup &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={styles.toolGroupPopover}
            data-popover="true"
            role="menu"
            tabIndex={-1}
            aria-label={t.toolGroups[effectiveOpenGroup]}
            style={{ left: pos.left, top: pos.top }}
            onKeyDown={onMenuKeyDown}
          >
            {effectiveOpenGroup === 'retouch' ? (
              <>
                <div className={styles.popSectionLabel}>{t.retouchSections.heal}</div>
                {HEAL_STAMP_GROUP_TOOLS.map(renderPopItem)}
                <div className={styles.popSep} role="separator" />
                <div className={styles.popSectionLabel}>{t.retouchSections.texture}</div>
                {RETOUCH_TEXTURE_TOOLS.map(renderPopItem)}
                <div className={styles.popSep} role="separator" />
                <div className={styles.popSectionLabel}>{t.retouchSections.tone}</div>
                {RETOUCH_TONE_TOOLS.map(renderPopItem)}
              </>
            ) : effectiveOpenGroup === 'colorBrush' ? (
              <>
                <div className={styles.popSectionLabel}>{t.toolGroups.colorBrush}</div>
                {renderPopItem('selectWand')}
                {renderPopItem('selectColorRange')}
                {renderPopItem('selectBrush')}
                <div className={styles.popSep} role="separator" />
                {renderPopItem('selectSubject')}
                {renderPopItem('sam')}
              </>
            ) : effectiveOpenGroup === 'vector' ? (
              <>
                <div className={styles.popSectionLabel}>{t.vectorSections.shapes}</div>
                {SHAPE_TOOLS.map(renderPopItem)}
                <div className={styles.popSep} role="separator" />
                <div className={styles.popSectionLabel}>{t.vectorSections.path}</div>
                {renderPopItem('vectorPen')}
              </>
            ) : (
              <>
                <div className={styles.popSectionLabel}>{t.toolGroups[effectiveOpenGroup]}</div>
                {TOOL_RAIL_GROUPS[effectiveOpenGroup].map(renderPopItem)}
              </>
            )}
          </div>,
          document.body,
        )}
    </>
  );
}
