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

import { BucketIcon } from '../../../components/icons/BucketIcon';
import { ColorRangeIcon } from '../../../components/icons/ColorRangeIcon';
import { CropIcon } from '../../../components/icons/CropIcon';
import { EraserIcon } from '../../../components/icons/EraserIcon';
import { EyedropperIcon } from '../../../components/icons/EyedropperIcon';
import { HandIcon } from '../../../components/icons/HandIcon';
import { LassoIcon } from '../../../components/icons/LassoIcon';
import { MagicWandIcon } from '../../../components/icons/MagicWandIcon';
import { MoveIcon } from '../../../components/icons/MoveIcon';
import { PenIcon } from '../../../components/icons/PenIcon';
import { PolygonLassoIcon } from '../../../components/icons/PolygonLassoIcon';
import { SelectBrushIcon } from '../../../components/icons/SelectBrushIcon';
import { SelectEllipseIcon } from '../../../components/icons/SelectEllipseIcon';
import { SelectRectIcon } from '../../../components/icons/SelectRectIcon';
import { ja } from '../../../i18n/ja';
import { isImeKey } from '../../../lib/ime';
import styles from '../Editor.module.css';
import { useEditorStore } from '../editorStore';
import {
  canUseEraser,
  isMultiFrameImage,
  selectTool,
  syncStageFocus,
  useImageStore,
} from './imageStore';
import {
  type EditorTool,
  groupOfSelectionTool,
  SELECTION_TOOL_GROUPS,
  type SelectionTool,
  type SelectionToolGroup,
  useToolStore,
} from './toolStore';

const t = ja.editor;

/** 組ボタンの長押しでポップオーバーを開くまでの時間（ms。design.md §4・案 1C）。 */
export const LONG_PRESS_MS = 320;

const POPOVER_GAP = 8;
const EDGE_GAP = 8;
const POPOVER_MIN_W = 214;
const POPOVER_EST_H = 128;

const TOOL_ICONS: Record<EditorTool, ReactNode> = {
  move: <MoveIcon size={16} />,
  hand: <HandIcon size={16} />,
  crop: <CropIcon size={16} />,
  selectRect: <SelectRectIcon size={16} />,
  selectEllipse: <SelectEllipseIcon size={16} />,
  selectLasso: <LassoIcon size={16} />,
  selectPolygon: <PolygonLassoIcon size={16} />,
  selectWand: <MagicWandIcon size={16} />,
  selectColorRange: <ColorRangeIcon size={16} />,
  selectBrush: <SelectBrushIcon size={16} />,
  pen: <PenIcon size={16} />,
  eraser: <EraserIcon size={16} />,
  fill: <BucketIcon size={16} />,
  eyedropper: <EyedropperIcon size={16} />,
};

type RailSlot =
  | { kind: 'single'; tool: Exclude<EditorTool, SelectionTool> }
  | { kind: 'group'; group: SelectionToolGroup }
  | { kind: 'sep'; id: string };

const RAIL_SLOTS: readonly RailSlot[] = [
  { kind: 'single', tool: 'move' },
  { kind: 'single', tool: 'hand' },
  { kind: 'single', tool: 'crop' },
  { kind: 'sep', id: 'sep-nav' },
  { kind: 'group', group: 'shape' },
  { kind: 'group', group: 'path' },
  { kind: 'group', group: 'colorBrush' },
  { kind: 'sep', id: 'sep-select' },
  { kind: 'single', tool: 'pen' },
  { kind: 'single', tool: 'eraser' },
  { kind: 'single', tool: 'fill' },
  { kind: 'single', tool: 'eyedropper' },
];

function computeGroupPopoverPos(anchor: DOMRect): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.min(
    anchor.right + POPOVER_GAP,
    Math.max(EDGE_GAP, vw - POPOVER_MIN_W - EDGE_GAP),
  );
  const top = Math.max(EDGE_GAP, Math.min(anchor.top, vh - POPOVER_EST_H - EDGE_GAP));
  return { left, top };
}

/**
 * 左端の縦ガラスツールレール（M21 段 5・M22 段 5 案 1C：幅 44px・角丸 `--radius-2xl`・余白 `--space-1`・10 枠・実高 390px）。
 *
 * - 3 つの選択組ボタン（図形・パス・色と筆）は直近の道具アイコン＋右下小三角を表示する。
 * - 未選択時クリック＝直近道具へ即切替、選択中再クリック／長押し 320ms／右クリック／キーボード
 *   （Space・Enter・↓・→）＝右隣にガラス組ポップオーバーを開く（`data-key-owner="true"` でキャンバスの Space 手のひらと非衝突）。
 * - 複数フレーム画像（`ValueKind::Frames`）では移動ツールと選択 3 組を無効化する。
 */
export function ImageToolRail() {
  const open = useEditorStore((s) => s.phase === 'open');
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const temporary = useImageStore((s) => s.temporary);
  const tool = useToolStore((s) => s.tool);
  const selectionGroups = useToolStore((s) => s.selectionGroups);

  const shown = temporary ?? tool;
  const activeGroup = groupOfSelectionTool(shown);
  const multiFrame = isMultiFrameImage(view, source);

  const [openGroup, setOpenGroup] = useState<SelectionToolGroup | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const triggerRefs = useRef<Partial<Record<SelectionToolGroup, HTMLButtonElement | null>>>({});
  const popRef = useRef<HTMLDivElement>(null);
  const pressTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const suppressClickGroup = useRef<SelectionToolGroup | null>(null);
  const focusFirstItem = useRef(false);

  const clearPressTimer = () => {
    if (pressTimer.current !== null) {
      clearTimeout(pressTimer.current);
      pressTimer.current = null;
    }
  };

  useEffect(() => clearPressTimer, []);

  // エディタ非開・複数フレーム遷移時は開いているポップオーバーを閉じる
  const effectiveOpenGroup = open && !multiFrame ? openGroup : null;

  useLayoutEffect(() => {
    if (!effectiveOpenGroup) return;
    const anchor = triggerRefs.current[effectiveOpenGroup];
    if (anchor) setPos(computeGroupPopoverPos(anchor.getBoundingClientRect()));
  }, [effectiveOpenGroup]);

  useEffect(() => {
    if (!effectiveOpenGroup) return;
    if (focusFirstItem.current) {
      focusFirstItem.current = false;
      const checked = popRef.current?.querySelector<HTMLButtonElement>('[aria-checked="true"]');
      const first = popRef.current?.querySelector<HTMLButtonElement>('[role="menuitemradio"]');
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
      if (anchor) setPos(computeGroupPopoverPos(anchor.getBoundingClientRect()));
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

  const openGroupPopover = (group: SelectionToolGroup, moveFocus: boolean) => {
    focusFirstItem.current = moveFocus;
    setOpenGroup(group);
  };

  const onGroupPointerDown = (
    group: SelectionToolGroup,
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
    group: SelectionToolGroup,
    remembered: SelectionTool,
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
    group: SelectionToolGroup,
    disabled: boolean,
    e: ReactMouseEvent<HTMLButtonElement>,
  ) => {
    e.preventDefault();
    clearPressTimer();
    if (disabled) return;
    openGroupPopover(group, false);
  };

  const onGroupKeyDown = (
    group: SelectionToolGroup,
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
      popRef.current.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]'),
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

  return (
    <>
      <nav
        className={styles.toolRail}
        data-editor-rail=""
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
            const eraserUnavailable = id === 'eraser' && !canUseEraser(view, selectedLayerId);
            const moveUnavailable = id === 'move' && multiFrame;
            const unavailable = eraserUnavailable || moveUnavailable;
            const ariaLabel = moveUnavailable ? t.layers.moveDisabledLabel : label;
            const title = eraserUnavailable
              ? t.eraserUnavailable
              : moveUnavailable
                ? t.layers.framesMoveUnavailable
                : label;
            return (
              <button
                key={id}
                type="button"
                className={styles.railTool}
                aria-label={ariaLabel}
                title={title}
                aria-pressed={shown === id}
                disabled={!open || unavailable}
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
          const remembered = selectionGroups[group];
          const isActive = activeGroup === group;
          const disabled = !open || multiFrame;
          const groupName = t.selection.groups[group];
          const toolName = t.toolNames[remembered];
          const toolKey = t.toolKeys[remembered];
          const ariaLabel = multiFrame
            ? t.selection.framesDisabledLabel(groupName)
            : t.selection.groupButtonLabel(groupName, toolName, toolKey);
          const title = multiFrame
            ? t.selection.framesUnavailable
            : t.selection.groupButtonTitle(toolName, toolKey);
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
            aria-label={t.selection.groups[effectiveOpenGroup]}
            style={{ left: pos.left, top: pos.top }}
            onKeyDown={onMenuKeyDown}
          >
            <div className={styles.popSectionLabel}>{t.selection.groups[effectiveOpenGroup]}</div>
            {SELECTION_TOOL_GROUPS[effectiveOpenGroup].map((itemTool) => {
              const checked = tool === itemTool;
              return (
                <button
                  key={itemTool}
                  type="button"
                  role="menuitemradio"
                  aria-checked={checked}
                  className={styles.toolPopItem}
                  onClick={(e) => {
                    syncStageFocus(e.currentTarget);
                    suppressClickGroup.current = null;
                    selectTool(itemTool);
                    setOpenGroup(null);
                  }}
                >
                  {TOOL_ICONS[itemTool]}
                  <span className={styles.toolPopName}>{t.toolNames[itemTool]}</span>
                  <span className={styles.toolPopKey} aria-hidden="true">
                    {t.toolKeys[itemTool]}
                  </span>
                </button>
              );
            })}
          </div>,
          document.body,
        )}
    </>
  );
}
