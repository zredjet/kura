import {
  type KeyboardEvent as ReactKeyboardEvent,
  memo,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';

import { ChevronDownIcon } from '../../../components/icons/ChevronDownIcon';
import { ChevronRightIcon } from '../../../components/icons/ChevronRightIcon';
import { ClipArrowIcon } from '../../../components/icons/ClipArrowIcon';
import { EyeIcon } from '../../../components/icons/EyeIcon';
import { EyeOffIcon } from '../../../components/icons/EyeOffIcon';
import { FolderIcon } from '../../../components/icons/FolderIcon';
import { HealBrushIcon } from '../../../components/icons/HealBrushIcon';
import { ImageIcon } from '../../../components/icons/ImageIcon';
import { LockIcon } from '../../../components/icons/LockIcon';
import { MaskOverlayIcon } from '../../../components/icons/MaskOverlayIcon';
import { MoreIcon } from '../../../components/icons/MoreIcon';
import { PlusIcon } from '../../../components/icons/PlusIcon';
import { RemoveBgIcon } from '../../../components/icons/RemoveBgIcon';
import { ResetIcon } from '../../../components/icons/ResetIcon';
import { ShapeRoundedRectIcon } from '../../../components/icons/ShapeRoundedRectIcon';
import { SlidersIcon } from '../../../components/icons/SlidersIcon';
import { TextToolIcon } from '../../../components/icons/TextToolIcon';
import { UnlockIcon } from '../../../components/icons/UnlockIcon';
import { WarningIcon } from '../../../components/icons/WarningIcon';
import {
  type MenuEntry,
  openMenuAt,
  openMenuBelow,
  useMenuStore,
} from '../../../components/Menu/menuStore';
import { editor } from '../../../i18n/ja/editor';
import type { EditLayerModeDto, EditLayerSummaryDto, EditLayerTreeDto } from '../../../ipc/edit';
import { isImeKey } from '../../../lib/ime';
import editorStyles from '../Editor.module.css';
import opsStyles from '../OpsPanel.module.css';
import styles from './LayersPanel.module.css';
import { type EditorDoc, useEditorStore } from '../editorStore';
import { maskableAdjustOps, type OpCategory, opName } from '../opsCatalog';
import { FormatOutputRow } from '../OpsPanel';
import { NumberInput } from '../ParamFields';
import { registerParamDrag, unregisterParamDrag } from '../paramSend';
import {
  addAdjustmentLayer,
  addGroupLayer,
  addLayerMask,
  addPixelLayer,
  cancelLayerBlend,
  closeFloatingEditor,
  commitLayerBlend,
  duplicateSelectedLayer,
  flattenAllLayers,
  type FloatingEditorTab,
  groupSelectedLayers,
  isMultiFrameImage,
  mergeDownLayer,
  mergeSelectedLayers,
  mlPatchOriginLabel,
  moveLayerStep,
  openAddImageLayerPicker,
  openFloatingEditor,
  openLayerEffectsForSelected,
  previewLayerBlend,
  removeLayerMask,
  removeSelectedLayer,
  resolveRemoveBackgroundTarget,
  runMlInpaint,
  runMlRegeneratePatch,
  runMlRemoveBackground,
  sealLayerBlend,
  selectLayer,
  selectLayerWithModifiers,
  setLayerBlendMode,
  setLayerMeta,
  setLayerOpacityField,
  setLayerVisible,
  startInlineTextEditForLayer,
  toggleLayerClipped,
  toggleLayerGroupCollapsed,
  ungroupSelectedLayer,
  useImageStore,
} from './imageStore';
import { LayerThumbnail } from './LayerThumbnail';
import { findLayer, isLayerDocument } from './layerTransform';
import {
  BLEND_MODE_GROUPS,
  blendModeLabel,
  buildVisibleLayerRows,
  canFlattenLayers,
  canGroupLayers,
  canMergeDown,
  canMergeLayers,
  canRemoveLayer,
  canToggleClip,
  canUngroupLayer,
  computeLayerDropTarget,
  insertTargetAboveLayer,
  isGroupLayer,
  isLayerEffectivelyLocked,
  layerDisplayName,
  type LayerDropPlan,
  layerMetaSummary,
  type VisibleLayerRow,
} from './layerTree';
import { MaskThumbnail } from './MaskThumbnail';

const t = editor;

/** ドラッグ並べ替えを開始する縦移動しきい値（px）。 */
const DRAG_THRESHOLD = 4;
const POPOVER_W = 340;
const POPOVER_MAX_H = 340;
const EDGE_GAP = 8;

function clampPopoverPos(anchor: DOMRect): { left: number; top: number } {
  const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
  const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
  const left = Math.max(EDGE_GAP, Math.min(anchor.right - POPOVER_W, vw - POPOVER_W - EDGE_GAP));
  const above = anchor.top - POPOVER_MAX_H - 6;
  const top =
    above >= EDGE_GAP
      ? above
      : Math.max(EDGE_GAP, Math.min(anchor.bottom + 6, vh - POPOVER_MAX_H - EDGE_GAP));
  return { left, top };
}

/** レイヤーの右クリック・上部 `…` 共通コンテキストメニューを組む。 */
function buildLayerContextMenu(args: {
  layers: EditLayerTreeDto | null | undefined;
  doc: EditorDoc;
  layer: EditLayerSummaryDto | null;
  selectedIds: readonly number[];
  hasActiveSelection: boolean;
  isRecipeMode: boolean;
  open: boolean;
  mlBusy: boolean;
  compareHold: boolean;
  multiFrame: boolean;
  onStartRename: (id: number) => void;
}): MenuEntry[] {
  const {
    layers,
    doc,
    layer,
    selectedIds,
    hasActiveSelection,
    isRecipeMode,
    open,
    mlBusy,
    compareHold,
    multiFrame,
    onStartRename,
  } = args;
  const cm = t.layers.contextMenu;
  const removeBg = resolveRemoveBackgroundTarget({
    open,
    mlBusy,
    compareHold,
    multiFrame,
    layers,
    doc,
    selectedLayer: layer,
  });
  if (!layer) {
    return [
      {
        label: cm.removeBackground,
        disabled: !removeBg.ok,
        onSelect: () => {
          if (removeBg.ok) void runMlRemoveBackground(removeBg.target);
        },
      },
      {
        label: cm.removeBackgroundBiRefNet,
        disabled: !removeBg.ok,
        onSelect: () => {
          if (removeBg.ok) void runMlRemoveBackground(removeBg.target, 'coreml.birefnet/1');
        },
      },
      'separator',
      {
        label: cm.flatten,
        disabled: mlBusy || !canFlattenLayers(layers, isRecipeMode),
        onSelect: () => flattenAllLayers(),
      },
    ];
  }
  const groupIds =
    selectedIds.length >= 2 && selectedIds.includes(layer.id) ? selectedIds : [layer.id];
  const entries: MenuEntry[] = [{ label: cm.rename, onSelect: () => onStartRename(layer.id) }];
  if (layer.kind === 'text') {
    entries.push(
      {
        label: cm.editTextInline,
        disabled: isLayerEffectivelyLocked(layers, layer),
        onSelect: () => startInlineTextEditForLayer(layer.id),
      },
      {
        label: cm.editText,
        onSelect: () => openFloatingEditor(layer.id, 'text'),
      },
    );
  } else if (layer.kind === 'shape') {
    entries.push({
      label: cm.editShape,
      onSelect: () => openFloatingEditor(layer.id, 'shape'),
    });
  }
  if (layer.opNode !== null) {
    entries.push({
      label: cm.editAdjust,
      onSelect: () => openFloatingEditor(layer.id, 'adjust'),
    });
  }
  if (layer.kind !== 'adjustment' && layer.kind !== 'passThroughGroup') {
    entries.push({
      label: cm.editEffects,
      onSelect: () => openFloatingEditor(layer.id, 'effects'),
    });
  }
  if (layer.hasMask) {
    entries.push({
      label: cm.editMask,
      onSelect: () => openFloatingEditor(layer.id, 'mask'),
    });
  }
  entries.push(
    'separator',
    {
      label: cm.duplicate,
      shortcut: '⌘J',
      onSelect: () => duplicateSelectedLayer(layer.id),
    },
    {
      label: cm.group,
      shortcut: '⌘G',
      disabled: !canGroupLayers(layers, groupIds),
      onSelect: () => groupSelectedLayers(groupIds),
    },
  );
  if (isGroupLayer(layer)) {
    entries.push({
      label: cm.ungroup,
      shortcut: '⇧⌘G',
      disabled: !canUngroupLayer(layers, layer),
      onSelect: () => ungroupSelectedLayer(layer.id),
    });
  }
  entries.push({
    label: layer.clipped ? cm.clipRelease : cm.clipCreate,
    shortcut: '⌥⌘G',
    disabled: !canToggleClip(layers, layer),
    onSelect: () => toggleLayerClipped(layer.id),
  });
  entries.push('separator');
  if (!layer.hasMask) {
    entries.push({
      label: cm.addMask,
      disabled: layer.locked,
      submenu: [
        {
          label: cm.maskRevealAll,
          disabled: layer.locked,
          onSelect: () => addLayerMask(layer.id, 'revealAll'),
        },
        {
          label: cm.maskHideAll,
          disabled: layer.locked,
          onSelect: () => addLayerMask(layer.id, 'hideAll'),
        },
        {
          label: cm.maskFromSelection,
          disabled: layer.locked || !hasActiveSelection,
          onSelect: () => addLayerMask(layer.id, 'fromSelection'),
        },
      ],
    });
  } else {
    entries.push({
      label: cm.removeMask,
      disabled: layer.locked,
      onSelect: () => removeLayerMask(layer.id),
    });
  }
  entries.push(
    {
      label: cm.removeBackground,
      disabled: !removeBg.ok,
      onSelect: () => {
        if (removeBg.ok) void runMlRemoveBackground(removeBg.target);
      },
    },
    {
      label: cm.removeBackgroundBiRefNet,
      disabled: !removeBg.ok,
      onSelect: () => {
        if (removeBg.ok) void runMlRemoveBackground(removeBg.target, 'coreml.birefnet/1');
      },
    },
  );
  entries.push(
    'separator',
    {
      label: cm.mergeDown,
      disabled: !canMergeDown(layers, layer, isRecipeMode),
      onSelect: () => mergeDownLayer(layer.id),
    },
    {
      label: cm.mergeSelected,
      disabled: !canMergeLayers(layers, selectedIds, isRecipeMode),
      onSelect: () => mergeSelectedLayers(selectedIds),
    },
    {
      label: cm.flatten,
      disabled: !canFlattenLayers(layers, isRecipeMode),
      onSelect: () => flattenAllLayers(),
    },
    'separator',
    {
      label: layer.locked ? cm.unlock : cm.lock,
      onSelect: () => setLayerMeta(layer.id, { locked: !layer.locked }),
    },
    {
      label: cm.remove,
      shortcut: '⌫',
      danger: true,
      disabled: !canRemoveLayer(layers, layer),
      onSelect: () => removeSelectedLayer(layer.id),
    },
  );
  return entries;
}

/** 上部合成バーの不透明度スライダー＋`0–100%` 数値欄（単一スロット preview 合流＋`Escape` 中止）。 */
function LayerOpacityControl({
  layer,
  disabled,
}: {
  layer: EditLayerSummaryDto | null;
  disabled: boolean;
}) {
  const inputId = useId();
  const acked = useEditorStore((s) => s.acked);
  const committedPct =
    layer?.opacity !== null && layer?.opacity !== undefined
      ? Math.round(Math.min(1, Math.max(0, layer.opacity)) * 100)
      : 100;
  const layerId = layer?.id ?? null;

  const [pending, setPending] = useState<
    | { kind: 'dragging'; layerId: number; pct: number }
    | { kind: 'committing'; layerId: number; pct: number; ticket: number }
    | null
  >(null);
  if (
    pending &&
    (pending.layerId !== layerId ||
      (pending.kind === 'committing' &&
        (Object.is(pending.pct, committedPct) || acked >= pending.ticket)))
  ) {
    setPending(null);
  }
  const shownPct = pending && pending.layerId === layerId ? pending.pct : committedPct;

  const sliderRef = useRef<HTMLInputElement>(null);
  const drag = useRef<{
    pointerId: number;
    layerId: number;
    sent: boolean;
    ended: false | 'cancel' | 'release';
    detach: () => void;
  } | null>(null);
  const dirty = useRef(false);
  const layerIdRef = useRef(layerId);
  const committedRef = useRef(committedPct);
  const shownRef = useRef(shownPct);
  const finishDragRef = useRef<(cancel: boolean, releasePointer: boolean) => void>(() => undefined);
  const cancelMine = useRef(() => finishDragRef.current(true, false));

  const finishDrag = (cancel: boolean, releasePointer: boolean) => {
    const d = drag.current;
    if (!d) return;
    unregisterParamDrag(cancelMine.current);
    if (!d.ended) {
      d.ended = cancel ? 'cancel' : 'release';
      if (d.sent) {
        if (cancel) {
          cancelLayerBlend();
          setPending(null);
          if (sliderRef.current) sliderRef.current.value = String(committedRef.current);
        } else {
          const nextPct = shownRef.current;
          const ticket = commitLayerBlend(d.layerId, nextPct / 100);
          setPending(
            ticket !== null
              ? { kind: 'committing', layerId: d.layerId, pct: nextPct, ticket }
              : null,
          );
        }
      } else {
        setPending(null);
      }
    }
    if (releasePointer) {
      drag.current = null;
      d.detach();
    }
  };

  useLayoutEffect(() => {
    layerIdRef.current = layerId;
    committedRef.current = committedPct;
    shownRef.current = shownPct;
    finishDragRef.current = finishDrag;
  });

  // 対象レイヤー切替・無効化・アンマウント時に旧ドラッグを安全キャンセルし、未封印 merge を閉じる（M3）
  useEffect(
    () => () => {
      finishDragRef.current(true, true);
      if (dirty.current) {
        dirty.current = false;
        sealLayerBlend();
      }
    },
    [layerId, disabled],
  );

  return (
    <div className={styles.opacityCompact}>
      <label htmlFor={inputId} className={styles.opacityCompactLabel}>
        {t.layers.opacity}
      </label>
      <input
        ref={sliderRef}
        type="range"
        className={editorStyles.paramSlider}
        aria-label={t.layers.opacity}
        min={0}
        max={100}
        step={1}
        value={shownPct}
        disabled={disabled || layerId === null}
        onPointerDown={(e) => {
          if (e.button !== 0 || e.ctrlKey || disabled || layerId === null) return;
          if (drag.current) {
            if (!drag.current.ended) return;
            finishDrag(false, true);
          }
          const pointerId = e.pointerId;
          const onUp = (ev: PointerEvent) => {
            if (ev.pointerId === pointerId) finishDragRef.current(false, true);
          };
          const onCancel = (ev: PointerEvent) => {
            if (ev.pointerId === pointerId) finishDragRef.current(true, true);
          };
          const onWindowBlur = () => finishDragRef.current(false, true);
          window.addEventListener('pointerup', onUp, true);
          window.addEventListener('pointercancel', onCancel, true);
          window.addEventListener('blur', onWindowBlur);
          const detach = () => {
            window.removeEventListener('pointerup', onUp, true);
            window.removeEventListener('pointercancel', onCancel, true);
            window.removeEventListener('blur', onWindowBlur);
          };
          drag.current = { pointerId, layerId, sent: false, ended: false, detach };
          registerParamDrag(cancelMine.current);
        }}
        onFocus={() => {
          if (drag.current?.ended) finishDrag(false, true);
        }}
        onKeyDown={(e) => {
          if (drag.current?.ended && e.key !== 'Escape') finishDrag(false, true);
        }}
        onChange={(e) => {
          const id = layerIdRef.current;
          if (id === null) return;
          const d = drag.current;
          if (d?.ended) {
            const fallback =
              d.ended === 'cancel' && d.sent ? committedRef.current : shownRef.current;
            e.currentTarget.value = String(fallback);
            return;
          }
          const raw = Number(e.target.value);
          if (!Number.isFinite(raw)) return;
          const pct = Math.min(100, Math.max(0, Math.round(raw)));
          if (d) {
            if (d.layerId !== id) {
              finishDrag(true, true);
              return;
            }
            if (dirty.current) {
              dirty.current = false;
              sealLayerBlend();
            }
            d.sent = true;
            setPending({ kind: 'dragging', layerId: id, pct });
            previewLayerBlend(id, pct / 100);
          } else {
            const ticket = setLayerOpacityField(id, pct / 100, 'merge');
            if (ticket !== null) {
              dirty.current = true;
              setPending({ kind: 'committing', layerId: id, pct, ticket });
            } else {
              setPending(null);
              e.currentTarget.value = String(committedRef.current);
            }
          }
        }}
        onBlur={() => {
          finishDrag(false, false);
          if (dirty.current) {
            dirty.current = false;
            sealLayerBlend();
          }
        }}
      />
      <NumberInput
        id={inputId}
        value={shownPct}
        min={0}
        max={100}
        step={1}
        integer
        disabled={disabled || layerId === null}
        onValue={(v) => {
          if (layerId === null) return;
          const pct = Math.min(100, Math.max(0, Math.round(v)));
          const ticket = setLayerOpacityField(layerId, pct / 100, 'merge');
          if (ticket !== null) {
            dirty.current = true;
            setPending({ kind: 'committing', layerId, pct, ticket });
          } else {
            setPending(null);
          }
        }}
        onSeal={() => {
          dirty.current = false;
          sealLayerBlend();
        }}
      />
      <span className={editorStyles.paramUnit}>{t.units.percent ?? '%'}</span>
    </div>
  );
}

/** 上部合成バー：合成モード 20 種（グループ時は `通過` 含む）＋クイック操作 4 種＋不透明度＋専用［背景を削除］クイック行。 */
function LayerBlendBar({
  layers,
  doc,
  selectedLayer,
  selectedIds,
  hasActiveSelection,
  isRecipeMode,
  open,
  mlBusy,
  compareHold,
  multiFrame,
  onStartRename,
}: {
  layers: EditLayerTreeDto | null | undefined;
  doc: EditorDoc;
  selectedLayer: EditLayerSummaryDto | null;
  selectedIds: readonly number[];
  hasActiveSelection: boolean;
  isRecipeMode: boolean;
  open: boolean;
  mlBusy: boolean;
  compareHold: boolean;
  multiFrame: boolean;
  onStartRename: (id: number) => void;
}) {
  const floating = useImageStore((s) => s.floatingEditor);
  const directLocked = selectedLayer?.locked ?? false;
  const effectiveLocked = isLayerEffectivelyLocked(layers, selectedLayer);
  const controlDisabled = !open || mlBusy || !selectedLayer || effectiveLocked;
  const isGroup = selectedLayer !== null && isGroupLayer(selectedLayer);
  const canClip = open && !mlBusy && canToggleClip(layers, selectedLayer);
  const maskEditActive =
    selectedLayer !== null && floating?.layerId === selectedLayer.id && floating.tab === 'mask';
  const removeBg = resolveRemoveBackgroundTarget({
    open,
    mlBusy,
    compareHold,
    multiFrame,
    layers,
    doc,
    selectedLayer,
  });
  const removeBgBiRefNet = resolveRemoveBackgroundTarget({
    open,
    mlBusy,
    compareHold,
    multiFrame,
    layers,
    doc,
    selectedLayer,
    generator: 'coreml.birefnet/1',
  });
  const inpaintDisabled =
    !open || mlBusy || compareHold || multiFrame || isRecipeMode || !hasActiveSelection;
  const inpaintTitle = !open
    ? t.ml.disabledReasons.notOpen
    : mlBusy
      ? t.ml.disabledReasons.busy
      : compareHold
        ? t.ml.disabledReasons.compare
        : isRecipeMode
          ? t.ml.inpaintDisabledRecipeMode
          : multiFrame
            ? t.ml.inpaintDisabledMultiFrame
            : !hasActiveSelection
              ? t.ml.inpaintDisabledNoSelection
              : t.ml.inpaintTitle;

  return (
    <div className={styles.layerBlendBar}>
      <div className={styles.blendTopRow}>
        <select
          className={editorStyles.blendSelect}
          aria-label={t.layers.blendMode}
          value={selectedLayer?.mode ?? 'normal'}
          disabled={controlDisabled}
          onChange={(e) => {
            if (!selectedLayer) return;
            setLayerBlendMode(selectedLayer.id, e.target.value as EditLayerModeDto);
          }}
        >
          {isGroup && <option value="passThrough">{blendModeLabel('passThrough')}</option>}
          {BLEND_MODE_GROUPS.map((grp) => (
            <optgroup key={grp.key} label={t.layers.blendGroups[grp.key]}>
              {grp.modes.map((mode) => (
                <option key={mode} value={mode}>
                  {blendModeLabel(mode)}
                </option>
              ))}
            </optgroup>
          ))}
        </select>
        <div className={styles.blendActionGroup}>
          <button
            type="button"
            className={editorStyles.iconBtnSm}
            aria-label={t.layers.clipToggle}
            title={t.layers.clipToggle}
            aria-pressed={selectedLayer?.clipped ?? false}
            disabled={!canClip}
            onClick={() => {
              if (selectedLayer) toggleLayerClipped(selectedLayer.id);
            }}
          >
            <ClipArrowIcon size={13} strokeWidth={2} />
          </button>
          <button
            type="button"
            className={editorStyles.iconBtnSm}
            aria-label={selectedLayer?.hasMask ? t.layers.maskQuickEdit : t.layers.maskQuickAdd}
            title={selectedLayer?.hasMask ? t.layers.maskQuickEdit : t.layers.maskQuickAdd}
            aria-pressed={maskEditActive}
            disabled={
              !open || mlBusy || !selectedLayer || (!selectedLayer.hasMask && effectiveLocked)
            }
            onClick={(e) => {
              if (!selectedLayer) return;
              if (selectedLayer.hasMask) {
                if (maskEditActive) closeFloatingEditor();
                else openFloatingEditor(selectedLayer.id, 'mask');
              } else {
                const init = hasActiveSelection
                  ? 'fromSelection'
                  : e.altKey
                    ? 'hideAll'
                    : 'revealAll';
                addLayerMask(selectedLayer.id, init);
              }
            }}
          >
            <MaskOverlayIcon size={14} strokeWidth={1.9} />
          </button>
          <button
            type="button"
            className={editorStyles.iconBtnSm}
            aria-label={t.layers.lockToggle}
            title={t.layers.lockToggle}
            aria-pressed={directLocked}
            disabled={!open || mlBusy || !selectedLayer}
            onClick={() => {
              if (selectedLayer) setLayerMeta(selectedLayer.id, { locked: !selectedLayer.locked });
            }}
          >
            {directLocked ? (
              <LockIcon size={13} strokeWidth={2} />
            ) : (
              <UnlockIcon size={13} strokeWidth={2} />
            )}
          </button>
          <button
            type="button"
            className={editorStyles.iconBtnSm}
            aria-label={t.layers.moreMenu}
            title={t.layers.moreMenu}
            aria-haspopup="menu"
            disabled={!open || mlBusy}
            onClick={(e) =>
              openMenuBelow(
                e.currentTarget,
                t.layers.moreMenu,
                buildLayerContextMenu({
                  layers,
                  doc,
                  layer: selectedLayer,
                  selectedIds,
                  hasActiveSelection,
                  isRecipeMode,
                  open,
                  mlBusy,
                  compareHold,
                  multiFrame,
                  onStartRename,
                }),
              )
            }
          >
            <MoreIcon size={14} strokeWidth={2} />
          </button>
        </div>
      </div>
      <LayerOpacityControl layer={selectedLayer} disabled={controlDisabled} />
      <div className={styles.blendQuickRow}>
        <button
          type="button"
          className={styles.removeBgQuickBtn}
          data-remove-bg-quick="true"
          data-applied={removeBg.ok && removeBg.applied ? 'true' : 'false'}
          disabled={!removeBg.ok}
          title={
            removeBg.ok
              ? removeBg.applied
                ? t.ml.removeBgReapplyTitle
                : t.ml.removeBgMenuItem
              : removeBg.reason
          }
          onClick={() => {
            if (removeBg.ok) void runMlRemoveBackground(removeBg.target);
          }}
        >
          <RemoveBgIcon size={13} strokeWidth={1.9} />
          <span>
            {removeBg.ok && removeBg.applied ? t.ml.removeBgAppliedBtn : t.ml.removeBgBtn}
          </span>
        </button>
        <button
          type="button"
          className={styles.removeBgQuickBtn}
          data-remove-bg-birefnet-quick="true"
          data-applied={removeBgBiRefNet.ok && removeBgBiRefNet.applied ? 'true' : 'false'}
          disabled={!removeBgBiRefNet.ok}
          title={
            removeBgBiRefNet.ok
              ? removeBgBiRefNet.applied
                ? t.ml.removeBgBiRefNetReapplyTitle
                : t.ml.removeBgBiRefNetMenuItem
              : removeBgBiRefNet.reason
          }
          onClick={() => {
            if (removeBgBiRefNet.ok) {
              void runMlRemoveBackground(removeBgBiRefNet.target, 'coreml.birefnet/1');
            }
          }}
        >
          <RemoveBgIcon size={13} strokeWidth={1.9} />
          <span>
            {removeBgBiRefNet.ok && removeBgBiRefNet.applied
              ? t.ml.removeBgBiRefNetAppliedBtn
              : t.ml.removeBgBiRefNetBtn}
          </span>
        </button>
        <button
          type="button"
          className={styles.removeBgQuickBtn}
          data-ml-inpaint-quick="true"
          disabled={inpaintDisabled}
          title={inpaintTitle}
          onClick={() => {
            if (!inpaintDisabled) void runMlInpaint();
          }}
        >
          <HealBrushIcon size={13} strokeWidth={1.9} />
          <span>{t.ml.inpaintBtn}</span>
        </button>
      </div>
    </div>
  );
}

/** インラインリネーム入力欄（IME 変換 Enter 除外・Escape キャンセル・フォーカス喪失確定）。 */
function LayerRenameInput({
  initialName,
  onCommit,
  onCancel,
}: {
  initialName: string;
  onCommit: (nextName: string) => void;
  onCancel: () => void;
}) {
  const [value, setValue] = useState(initialName);
  const inputRef = useRef<HTMLInputElement>(null);
  const doneRef = useRef(false);

  useEffect(() => {
    inputRef.current?.focus();
    inputRef.current?.select();
  }, []);

  const commit = (text: string) => {
    if (doneRef.current) return;
    doneRef.current = true;
    onCommit(text);
  };

  const cancel = () => {
    if (doneRef.current) return;
    doneRef.current = true;
    onCancel();
  };

  return (
    <input
      ref={inputRef}
      type="text"
      className={styles.renameInput}
      aria-label={t.layers.renameInputLabel}
      value={value}
      spellCheck={false}
      autoComplete="off"
      onChange={(e) => setValue(e.target.value)}
      onPointerDown={(e) => e.stopPropagation()}
      onKeyDown={(e) => {
        if (isImeKey(e)) return;
        if (e.key === 'Enter') {
          e.preventDefault();
          e.stopPropagation();
          commit(value);
        } else if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          cancel();
        }
      }}
      onBlur={() => commit(value)}
    />
  );
}

/** 下部追加バーの `［+ 調整 ▾］` ポップオーバー（調整・効果カテゴリ＋選択範囲マスク添付トグル）。 */
function AddAdjustLayerPopover({
  disabled,
  hasActiveSelection,
}: {
  disabled: boolean;
  hasActiveSelection: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [prevDisabled, setPrevDisabled] = useState(disabled);
  if (disabled !== prevDisabled) {
    setPrevDisabled(disabled);
    if (disabled && open) setOpen(false);
  }
  const [attachSelection, setAttachSelection] = useState(true);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 0, top: 0 });
  const btnRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);
  const catRefs = useRef<(HTMLButtonElement | null)[]>([]);

  const groups = useMemo(() => maskableAdjustOps(), []);
  const [activeCategory, setActiveCategory] = useState<OpCategory | null>(null);
  const effectiveCategory =
    activeCategory && groups.some((g) => g.category === activeCategory)
      ? activeCategory
      : (groups[0]?.category ?? null);
  const activeGroup = groups.find((g) => g.category === effectiveCategory) ?? groups[0] ?? null;

  useLayoutEffect(() => {
    if (!open || !btnRef.current) return;
    setPos(clampPopoverPos(btnRef.current.getBoundingClientRect()));
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || btnRef.current?.contains(target)) return;
      setOpen(false);
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (isImeKey(e)) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setOpen(false);
        btnRef.current?.focus();
      }
    };
    const onResize = () => {
      if (btnRef.current) setPos(clampPopoverPos(btnRef.current.getBoundingClientRect()));
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('resize', onResize);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('resize', onResize);
    };
  }, [open]);

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={editorStyles.miniActionBtn}
        aria-label={t.layers.addAdjustTitle}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={disabled || groups.length === 0}
        onClick={() => {
          setOpen((v) => {
            const next = !v;
            if (next) setAttachSelection(true);
            return next;
          });
        }}
      >
        <PlusIcon size={11} strokeWidth={2.2} />
        <span>{t.layers.addAdjustBtn}</span>
        <ChevronDownIcon size={9} strokeWidth={2.4} />
      </button>
      {open &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            ref={popRef}
            className={opsStyles.addOpPopover}
            data-popover="true"
            data-has-banner={hasActiveSelection || undefined}
            role="dialog"
            aria-label={t.layers.addAdjustTitle}
            style={{ left: pos.left, top: pos.top }}
          >
            {hasActiveSelection && (
              <div className={opsStyles.addOpMaskBanner}>
                <label className={opsStyles.addOpMaskCheck}>
                  <input
                    type="checkbox"
                    checked={attachSelection}
                    onChange={(e) => setAttachSelection(e.target.checked)}
                  />
                  <span>{t.layers.addAdjustWithSelection}</span>
                </label>
              </div>
            )}
            <div
              className={opsStyles.addOpCats}
              role="tablist"
              aria-orientation="vertical"
              aria-label={t.layers.addAdjustTitle}
            >
              {groups.map((g, idx) => {
                const selected = g.category === effectiveCategory;
                return (
                  <button
                    key={g.category}
                    ref={(el) => {
                      catRefs.current[idx] = el;
                    }}
                    type="button"
                    role="tab"
                    aria-selected={selected}
                    tabIndex={selected ? 0 : -1}
                    className={opsStyles.addOpCatBtn}
                    onMouseEnter={() => setActiveCategory(g.category)}
                    onClick={() => setActiveCategory(g.category)}
                    onKeyDown={(e) => {
                      let nextIdx: number | null = null;
                      if (e.key === 'ArrowDown') nextIdx = (idx + 1) % groups.length;
                      else if (e.key === 'ArrowUp')
                        nextIdx = (idx - 1 + groups.length) % groups.length;
                      else if (e.key === 'Home') nextIdx = 0;
                      else if (e.key === 'End') nextIdx = groups.length - 1;
                      if (nextIdx === null) return;
                      const nextGroup = groups[nextIdx];
                      if (!nextGroup) return;
                      e.preventDefault();
                      e.stopPropagation();
                      setActiveCategory(nextGroup.category);
                      catRefs.current[nextIdx]?.focus();
                    }}
                  >
                    <span className={opsStyles.addOpCatLabel}>{t.opCategories[g.category]}</span>
                    <ChevronRightIcon size={12} strokeWidth={2} />
                  </button>
                );
              })}
            </div>
            <div className={opsStyles.addOpItems} role="menu" aria-label={t.layers.addAdjustTitle}>
              {activeGroup?.ops.map((op) => (
                <button
                  key={op.id}
                  type="button"
                  role="menuitem"
                  className={opsStyles.addOpItemBtn}
                  onClick={() => {
                    addAdjustmentLayer(op.id, {
                      attachSelection: hasActiveSelection && attachSelection,
                    });
                    setOpen(false);
                  }}
                >
                  <span className={opsStyles.addOpItemLabel}>{opName(op.id)}</span>
                  {hasActiveSelection && attachSelection && (
                    <span className={opsStyles.addOpMaskTag}>
                      {t.selection.addWithSelectionTag}
                    </span>
                  )}
                </button>
              ))}
            </div>
          </div>,
          document.body,
        )}
    </>
  );
}

/** レイヤー一覧 1 行（サムネイル到着等の再描画で編集中 input やダブルクリックを崩さないよう分離）。 */
const LayerRow = memo(function LayerRow({
  row,
  doc,
  selected,
  primarySelected,
  isRenaming,
  isDragged,
  dropKind,
  floatingTab,
  mlBusy,
  compareHold,
  isRecipeMode,
  onSelect,
  onStartRename,
  onCommitRename,
  onCancelRename,
  onOpenContextMenu,
  onPointerDownDrag,
  shouldSuppressClick,
}: {
  row: VisibleLayerRow;
  doc: EditorDoc;
  selected: boolean;
  primarySelected: boolean;
  isRenaming: boolean;
  isDragged: boolean;
  dropKind: 'before' | 'after' | 'into' | null;
  floatingTab: FloatingEditorTab | null;
  mlBusy: boolean;
  compareHold: boolean;
  isRecipeMode: boolean;
  onSelect: (id: number, e: ReactMouseEvent<HTMLButtonElement>) => void;
  onStartRename: (id: number) => void;
  onCommitRename: (id: number, nextName: string) => void;
  onCancelRename: () => void;
  onOpenContextMenu: (layer: EditLayerSummaryDto, e: ReactMouseEvent<HTMLLIElement>) => void;
  onPointerDownDrag: (id: number, e: ReactPointerEvent<HTMLDivElement>) => void;
  shouldSuppressClick: (id: number) => boolean;
}) {
  const { layer, visualDepth, effectiveVisible, effectiveLocked, isGroup, collapsed, displayName } =
    row;
  const metaLine = layerMetaSummary(layer, doc);
  const patchOriginLabel = mlPatchOriginLabel(layer.mlPatchGenerator);
  const patchStale = Boolean(patchOriginLabel && layer.mlPatchStale);
  const patchRegenDisabled = effectiveLocked || mlBusy || compareHold || isRecipeMode;
  const patchRegenReason = effectiveLocked
    ? t.ml.patchLocked
    : mlBusy
      ? t.ml.disabledReasons.busy
      : compareHold
        ? t.ml.disabledReasons.compare
        : isRecipeMode
          ? t.ml.inpaintDisabledRecipeMode
          : undefined;
  const canOpenEdit =
    layer.opNode !== null || layer.hasMask || layer.kind === 'text' || layer.kind === 'shape';
  const defaultEditTab: FloatingEditorTab =
    layer.kind === 'text'
      ? 'text'
      : layer.kind === 'shape'
        ? 'shape'
        : layer.opNode !== null
          ? 'adjust'
          : 'mask';

  return (
    <li
      className={styles.layerItem}
      data-layer-item={layer.id}
      data-selected={selected ? 'true' : undefined}
      data-primary-selected={primarySelected ? 'true' : undefined}
      data-hidden-layer={!effectiveVisible ? 'true' : undefined}
      data-dragging={isDragged ? 'true' : undefined}
      data-drop={dropKind ?? undefined}
      onContextMenu={(e) => onOpenContextMenu(layer, e)}
    >
      <div className={styles.layerRow} onPointerDown={(e) => onPointerDownDrag(layer.id, e)}>
        {visualDepth > 0 && (
          <span className={styles.indentSpacer} aria-hidden="true">
            {Array.from({ length: visualDepth }, (_, i) => (
              <span key={i} className={styles.indentGuide} />
            ))}
          </span>
        )}
        {layer.clipped && (
          <span className={styles.clipIcon} title={t.layers.clipIndicator} aria-hidden="true">
            <ClipArrowIcon size={12} strokeWidth={2} />
          </span>
        )}
        {isGroup && (
          <button
            type="button"
            className={styles.groupChevBtn}
            aria-label={t.layers.toggleGroupFold(displayName, !collapsed)}
            aria-expanded={!collapsed}
            disabled={mlBusy}
            onClick={(e) => {
              e.stopPropagation();
              toggleLayerGroupCollapsed(layer.id);
            }}
          >
            {collapsed ? (
              <ChevronRightIcon size={12} strokeWidth={2.2} />
            ) : (
              <ChevronDownIcon size={12} strokeWidth={2.2} />
            )}
          </button>
        )}

        {layer.kind === 'adjustment' ? (
          <span className={styles.layerThumb} data-kind="adjustment" aria-hidden="true">
            <SlidersIcon size={14} strokeWidth={1.9} />
          </span>
        ) : layer.kind === 'text' ? (
          <button
            type="button"
            className={styles.layerThumb}
            data-kind="text"
            aria-label={t.text.editLayerOnCanvas(displayName)}
            title={t.text.editLayerOnCanvas(displayName)}
            disabled={mlBusy || effectiveLocked}
            onClick={(e) => {
              e.stopPropagation();
              startInlineTextEditForLayer(layer.id);
            }}
            onDoubleClick={(e) => {
              e.stopPropagation();
              startInlineTextEditForLayer(layer.id);
            }}
          >
            <TextToolIcon size={14} strokeWidth={2} />
          </button>
        ) : layer.kind === 'shape' ? (
          <button
            type="button"
            className={styles.layerThumb}
            data-kind="shape"
            aria-label={t.vectorShape.editLayerInPanel(displayName)}
            title={t.vectorShape.editLayerInPanel(displayName)}
            disabled={mlBusy}
            onClick={(e) => {
              e.stopPropagation();
              if (floatingTab === 'shape') closeFloatingEditor();
              else openFloatingEditor(layer.id, 'shape');
            }}
          >
            <ShapeRoundedRectIcon size={14} strokeWidth={1.9} />
          </button>
        ) : isGroup ? (
          <span className={styles.layerThumb} data-kind="group" aria-hidden="true">
            <FolderIcon size={14} strokeWidth={1.9} />
          </span>
        ) : (
          <span className={styles.layerThumb} data-kind={layer.kind} aria-hidden="true">
            <LayerThumbnail nodeId={layer.id} className={styles.layerThumbCanvas} />
          </span>
        )}

        {layer.hasMask && (
          <button
            type="button"
            className={styles.maskThumbBtn}
            data-active={floatingTab === 'mask' ? 'true' : undefined}
            data-stale={layer.mlMaskStale ? 'true' : undefined}
            aria-label={
              layer.mlMaskStale
                ? `${t.layers.openMaskEdit(displayName)}（${t.ml.staleTitle}）`
                : t.layers.openMaskEdit(displayName)
            }
            title={
              layer.mlMaskStale
                ? `${t.layers.openMaskEdit(displayName)}（${t.ml.staleTitle}）`
                : t.layers.openMaskEdit(displayName)
            }
            disabled={mlBusy}
            onClick={(e) => {
              e.stopPropagation();
              if (floatingTab === 'mask') closeFloatingEditor();
              else openFloatingEditor(layer.id, 'mask');
            }}
          >
            <MaskThumbnail nodeId={layer.id} variant="row" className={styles.maskThumbCanvas} />
          </button>
        )}

        {isRenaming ? (
          <LayerRenameInput
            initialName={layer.name ?? displayName}
            onCommit={(nextName) => onCommitRename(layer.id, nextName)}
            onCancel={onCancelRename}
          />
        ) : (
          <button
            type="button"
            className={styles.layerMainBtn}
            data-layer-main=""
            aria-pressed={selected}
            disabled={mlBusy}
            onClick={(e) => {
              if (shouldSuppressClick(layer.id)) return;
              onSelect(layer.id, e);
            }}
            onDoubleClick={(e) => {
              e.stopPropagation();
              if (layer.kind === 'text') {
                startInlineTextEditForLayer(layer.id);
              } else {
                onStartRename(layer.id);
              }
            }}
            onKeyDown={(e: ReactKeyboardEvent<HTMLButtonElement>) => {
              if (isImeKey(e)) return;
              if (e.key === 'Enter') {
                e.preventDefault();
                e.stopPropagation();
                onStartRename(layer.id);
              }
            }}
          >
            {patchOriginLabel ? (
              <span className={styles.layerNameRow}>
                <span className={styles.layerName}>{displayName}</span>
                <span
                  className={`${styles.mlOriginChip} ${styles.mlRowChip}`}
                  data-ml-patch-origin={layer.mlPatchGenerator ?? undefined}
                >
                  {patchOriginLabel}
                </span>
              </span>
            ) : (
              <span className={styles.layerName}>{displayName}</span>
            )}
            {metaLine && <span className={styles.layerMeta}>{metaLine}</span>}
          </button>
        )}

        <div className={styles.layerRowActions}>
          {(layer.effectsNode != null || layer.effectsEnabled) && (
            <button
              type="button"
              className={styles.fxBadgeBtn}
              data-dimmed={!layer.effectsEnabled ? 'true' : undefined}
              aria-label={t.text.fxBadgeLabel(displayName)}
              title={t.text.fxBadgeLabel(displayName)}
              aria-pressed={floatingTab === 'effects'}
              disabled={mlBusy}
              onClick={(e) => {
                e.stopPropagation();
                if (floatingTab === 'effects') closeFloatingEditor();
                else openFloatingEditor(layer.id, 'effects');
              }}
            >
              fx
            </button>
          )}
          {canOpenEdit && (
            <button
              type="button"
              className={`${styles.rowMiniBtn} ${floatingTab === null ? styles.rowHoverOnly : ''}`}
              aria-label={t.layers.openEdit(displayName)}
              title={t.layers.openEdit(displayName)}
              aria-pressed={floatingTab !== null}
              disabled={mlBusy}
              onClick={(e) => {
                e.stopPropagation();
                if (floatingTab !== null) {
                  closeFloatingEditor();
                } else {
                  openFloatingEditor(layer.id, defaultEditTab);
                }
              }}
            >
              <SlidersIcon size={12} strokeWidth={2} />
            </button>
          )}
          {layer.locked && (
            <button
              type="button"
              className={styles.rowMiniBtn}
              aria-label={t.layers.unlockLayer(displayName)}
              title={t.layers.unlockLayer(displayName)}
              disabled={mlBusy}
              onClick={(e) => {
                e.stopPropagation();
                setLayerMeta(layer.id, { locked: false });
              }}
            >
              <LockIcon size={12} strokeWidth={2} />
            </button>
          )}
          <button
            type="button"
            className={styles.rowMiniBtn}
            aria-label={t.layers.toggleVisible(displayName, layer.visible)}
            title={t.layers.toggleVisible(displayName, layer.visible)}
            aria-pressed={layer.visible}
            disabled={mlBusy}
            onClick={(e) => {
              e.stopPropagation();
              setLayerVisible(layer.id, !layer.visible);
            }}
          >
            {layer.visible ? (
              <EyeIcon size={13} strokeWidth={1.9} />
            ) : (
              <EyeOffIcon size={13} strokeWidth={1.9} />
            )}
          </button>
        </div>
      </div>
      {patchStale && (
        <div
          className={`${styles.staleCard} ${styles.layerPatchStaleCard}`}
          data-ml-patch-stale-card={layer.id}
          role="status"
        >
          <div className={styles.staleHead}>
            <span className={styles.staleIcon} aria-hidden="true">
              <WarningIcon size={13} />
            </span>
            <div>
              {t.ml.patchStaleTitle}
              <span className={styles.staleSub}>{t.ml.patchStaleBody}</span>
            </div>
          </div>
          <button
            type="button"
            className={styles.regenBtn}
            data-ml-regenerate-patch-btn={layer.id}
            disabled={patchRegenDisabled}
            title={patchRegenReason}
            onClick={(e) => {
              e.stopPropagation();
              if (!patchRegenDisabled) void runMlRegeneratePatch(layer.id);
            }}
          >
            <ResetIcon size={13} strokeWidth={2} />
            <span>{t.ml.regeneratePatchBtn}</span>
          </button>
        </div>
      )}
    </li>
  );
});

/**
 * 右パネル「レイヤー」タブ本体（M22 段 6。承認モック `ImageLayers.html` 案 L4 準拠）：
 * - 上部固定：合成モード 20 種（グループ時は `通過` 含む）＋クイック操作 4 種＋不透明度スライダー
 * - 中央単一スクロール：前面→背面レイヤーツリー（サムネイル・マスクサムネイル・折りたたみ・クリッピング `↳`・
 *   インラインリネーム・複数選択・階層跨ぎ D&D・右クリックメニュー）
 * - 下部固定：4 列追加バー（`［+ 画素］［+ 調整 ▾］［+ 画像…］［+ グループ］`）＋共有出力の形式行
 */
export function ImageLayersPanel() {
  const open = useEditorStore((s) => s.phase === 'open');
  const doc = useEditorStore((s) => s.doc);
  const source = useEditorStore((s) => s.source);
  const isRecipeMode = useEditorStore((s) => s.recipe !== null);
  const warnings = useEditorStore((s) => s.warnings);
  const view = useImageStore((s) => s.view);
  const hasAssetSettings = useImageStore((s) => s.hasAssetSettings);
  const selection = useImageStore((s) => s.selection);
  const selectedLayerId = useImageStore((s) => s.selectedLayerId);
  const selectedLayerIds = useImageStore((s) => s.selectedLayerIds);
  const backgroundSelected = useImageStore((s) => s.backgroundSelected);
  const collapsedGroups = useImageStore((s) => s.collapsedLayerGroups);
  const floating = useImageStore((s) => s.floatingEditor);
  const compare = useImageStore((s) => s.compare);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);

  const layers = view?.layers;
  const multiFrame = isMultiFrameImage(view, source);
  const compareHold = compare !== null && compare.source !== 'wbPick';
  const hasActiveSelection = !multiFrame && Boolean(selection?.active && !selection.empty);
  const collapsedSet = useMemo(() => new Set(collapsedGroups), [collapsedGroups]);
  const rows = useMemo(
    () => buildVisibleLayerRows(layers, collapsedSet, doc),
    [layers, collapsedSet, doc],
  );
  const selectedLayer = useMemo(
    () => findLayer(layers, selectedLayerId),
    [layers, selectedLayerId],
  );
  const selectedSet = useMemo(() => new Set(selectedLayerIds), [selectedLayerIds]);

  const [renamingId, setRenamingId] = useState<number | null>(null);
  const [dragState, setDragState] = useState<{ id: number; plan: LayerDropPlan | null } | null>(
    null,
  );
  const listRef = useRef<HTMLOListElement>(null);
  const cleanupDrag = useRef<(() => void) | null>(null);
  const suppressClickId = useRef<number | null>(null);
  const rowsRef = useRef(rows);
  const layersRef = useRef(layers);
  useLayoutEffect(() => {
    rowsRef.current = rows;
    layersRef.current = layers;
  });

  useEffect(
    () => () => {
      cleanupDrag.current?.();
    },
    [],
  );

  useEffect(() => {
    if (!mlBusy) return;
    cleanupDrag.current?.();
    useMenuStore.getState().close();
  }, [mlBusy]);

  const [prevMlBusy, setPrevMlBusy] = useState(mlBusy);
  if (mlBusy !== prevMlBusy) {
    setPrevMlBusy(mlBusy);
    if (mlBusy && renamingId !== null) setRenamingId(null);
  }

  // 編集中レイヤーが削除されたらリネーム状態を解除
  const activeRenamingId =
    !mlBusy && renamingId !== null && findLayer(layers, renamingId) !== null ? renamingId : null;

  const onSelectRow = useCallback((id: number, e: ReactMouseEvent<HTMLButtonElement>) => {
    selectLayerWithModifiers(id, { meta: e.metaKey || e.ctrlKey, shift: e.shiftKey });
  }, []);

  const onStartRename = useCallback((id: number) => {
    if (useImageStore.getState().mlBusy !== null) return;
    selectLayer(id, { openAdjust: false });
    setRenamingId(id);
  }, []);

  const onCommitRename = useCallback((id: number, nextName: string) => {
    setRenamingId(null);
    const currentLayer = findLayer(layersRef.current, id);
    if (!currentLayer) return;
    const trimmed = nextName.trim();
    const prevCustom = (currentLayer.name ?? '').trim();
    if (trimmed === prevCustom) return;
    if (currentLayer.name === null) {
      const defaultName = layerDisplayName(currentLayer, useEditorStore.getState().doc).trim();
      if (trimmed === defaultName) return;
    }
    if (trimmed.length === 0) {
      if (currentLayer.name !== null) setLayerMeta(id, { clearName: true });
    } else {
      setLayerMeta(id, { name: trimmed });
    }
  }, []);

  const onCancelRename = useCallback(() => {
    setRenamingId(null);
  }, []);

  const onOpenContextMenu = useCallback(
    (layer: EditLayerSummaryDto, e: ReactMouseEvent<HTMLLIElement>) => {
      e.preventDefault();
      e.stopPropagation();
      const s = useImageStore.getState();
      if (s.mlBusy !== null) return;
      const es = useEditorStore.getState();
      const ids = s.selectedLayerIds.includes(layer.id) ? s.selectedLayerIds : [layer.id];
      if (!s.selectedLayerIds.includes(layer.id)) {
        selectLayer(layer.id, { openAdjust: false });
      }
      openMenuAt(
        e.clientX,
        e.clientY,
        t.layers.moreMenu,
        buildLayerContextMenu({
          layers: s.view?.layers,
          doc: es.doc,
          layer,
          selectedIds: ids,
          hasActiveSelection,
          isRecipeMode,
          open: es.phase === 'open',
          mlBusy: false,
          compareHold: s.compare !== null && s.compare.source !== 'wbPick',
          multiFrame: isMultiFrameImage(s.view, es.source),
          onStartRename,
        }),
      );
    },
    [hasActiveSelection, isRecipeMode, onStartRename],
  );

  const onOpenBackgroundContextMenu = useCallback(
    (e: ReactMouseEvent<HTMLLIElement>) => {
      e.preventDefault();
      e.stopPropagation();
      const s = useImageStore.getState();
      if (s.mlBusy !== null) return;
      const es = useEditorStore.getState();
      selectLayer(null);
      openMenuAt(
        e.clientX,
        e.clientY,
        t.layers.moreMenu,
        buildLayerContextMenu({
          layers: s.view?.layers,
          doc: es.doc,
          layer: null,
          selectedIds: [],
          hasActiveSelection,
          isRecipeMode,
          open: es.phase === 'open',
          mlBusy: false,
          compareHold: s.compare !== null && s.compare.source !== 'wbPick',
          multiFrame: isMultiFrameImage(s.view, es.source),
          onStartRename,
        }),
      );
    },
    [hasActiveSelection, isRecipeMode, onStartRename],
  );

  const shouldSuppressClick = useCallback((id: number): boolean => {
    if (suppressClickId.current === id) {
      suppressClickId.current = null;
      return true;
    }
    return false;
  }, []);

  const onPointerDownDrag = useCallback((id: number, e: ReactPointerEvent<HTMLDivElement>) => {
    if (useImageStore.getState().mlBusy !== null) return;
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const target = e.target as HTMLElement | null;
    if (!target) return;
    // ボタン（行本体ボタン除く）・入力欄上からのドラッグは開始しない
    if (target.closest('input, select, textarea')) return;
    const btn = target.closest('button');
    if (btn && !btn.hasAttribute('data-layer-main')) return;
    const srcLayer = findLayer(layersRef.current, id);
    if (!srcLayer || srcLayer.locked) return;

    cleanupDrag.current?.();
    const pointerId = e.pointerId;
    const startY = e.clientY;
    const prevUserSelect = document.body.style.userSelect;
    let active = false;
    let currentPlan: LayerDropPlan | null = null;

    const computeDrop = (clientY: number): LayerDropPlan | null => {
      const list = listRef.current;
      if (!list) return null;
      const items = list.querySelectorAll<HTMLElement>('[data-layer-item]');
      if (items.length === 0) return null;
      let overIdx = items.length - 1;
      let ratioY = 1;
      for (let i = 0; i < items.length; i++) {
        const rect = items[i]?.getBoundingClientRect();
        if (!rect || rect.height <= 0) continue;
        if (clientY < rect.top) {
          overIdx = i;
          ratioY = 0;
          break;
        }
        if (clientY <= rect.bottom) {
          overIdx = i;
          ratioY = (clientY - rect.top) / rect.height;
          break;
        }
      }
      return computeLayerDropTarget(rowsRef.current, layersRef.current, id, overIdx, ratioY);
    };

    const stop = () => {
      unregisterParamDrag(cancelDrag);
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onCancel);
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('blur', onBlur);
      document.body.style.userSelect = prevUserSelect;
      cleanupDrag.current = null;
      setDragState(null);
    };

    const cancelDrag = () => {
      suppressClickId.current = id;
      const clearAfterUp = () => {
        window.setTimeout(() => {
          if (suppressClickId.current === id) suppressClickId.current = null;
        }, 0);
      };
      window.addEventListener('pointerup', clearAfterUp, { once: true });
      window.addEventListener('pointercancel', clearAfterUp, { once: true });
      stop();
    };

    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (!active) {
        if (Math.abs(ev.clientY - startY) < DRAG_THRESHOLD) return;
        active = true;
        document.body.style.userSelect = 'none';
        registerParamDrag(cancelDrag);
      }
      const plan = computeDrop(ev.clientY);
      currentPlan = plan;
      setDragState({ id, plan });
    };

    const onUp = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      const wasActive = active;
      const plan = currentPlan;
      stop();
      if (!wasActive) return;
      suppressClickId.current = id;
      window.setTimeout(() => {
        if (suppressClickId.current === id) suppressClickId.current = null;
      }, 0);
      if (plan) {
        moveLayerStep(id, plan.target, plan.at);
      }
    };

    const onCancel = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      stop();
    };

    const onBlur = () => {
      stop();
    };

    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape' && active) {
        ev.preventDefault();
        ev.stopPropagation();
        cancelDrag();
      }
    };

    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onCancel);
    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('blur', onBlur);
    cleanupDrag.current = stop;
  }, []);

  const canGroupMulti = selectedLayerIds.length >= 2 && canGroupLayers(layers, selectedLayerIds);
  const showBackgroundRow = isLayerDocument(layers);
  const rootPaintDisabled =
    layers?.rootPaintNode !== null &&
    layers?.rootPaintNode !== undefined &&
    doc.nodes[layers.rootPaintNode]?.enabled === false;
  const bgMeta = rootPaintDisabled
    ? t.layers.backgroundPaintDisabledMeta
    : layers?.rootHasAlpha
      ? t.layers.backgroundMetaAlpha
      : t.layers.backgroundMetaOpaque;
  const hasMetadataDropped = warnings.some((w) => w.code === 'metadataDropped');
  const showSpaceResetWarning =
    Boolean(view?.spaceReset) && (hasMetadataDropped || hasAssetSettings === true);

  return (
    <div className={styles.panelPane}>
      <LayerBlendBar
        layers={layers}
        doc={doc}
        selectedLayer={selectedLayer}
        selectedIds={selectedLayerIds}
        hasActiveSelection={hasActiveSelection}
        isRecipeMode={isRecipeMode}
        open={open}
        mlBusy={mlBusy}
        compareHold={compareHold}
        multiFrame={multiFrame}
        onStartRename={onStartRename}
      />

      {rows.length === 0 && !showBackgroundRow ? (
        <div className={styles.layerListEmpty}>
          <p className={opsStyles.opsEmpty}>{t.layers.empty}</p>
        </div>
      ) : (
        <ol ref={listRef} className={styles.layerList} aria-label={t.layers.listLabel}>
          {rows.map((row, rowIndex) => {
            const dropKind =
              dragState?.plan && dragState.plan.indicator.rowIndex === rowIndex
                ? dragState.plan.indicator.kind
                : null;
            const floatingTab = floating && floating.layerId === row.layer.id ? floating.tab : null;
            return (
              <LayerRow
                key={row.layer.id}
                row={row}
                doc={doc}
                selected={selectedSet.has(row.layer.id) || selectedLayerId === row.layer.id}
                primarySelected={selectedLayerId === row.layer.id}
                isRenaming={activeRenamingId === row.layer.id}
                isDragged={dragState?.id === row.layer.id}
                dropKind={dropKind}
                floatingTab={floatingTab}
                mlBusy={mlBusy}
                compareHold={compareHold}
                isRecipeMode={isRecipeMode}
                onSelect={onSelectRow}
                onStartRename={onStartRename}
                onCommitRename={onCommitRename}
                onCancelRename={onCancelRename}
                onOpenContextMenu={onOpenContextMenu}
                onPointerDownDrag={onPointerDownDrag}
                shouldSuppressClick={shouldSuppressClick}
              />
            );
          })}
          {showBackgroundRow && (
            <li
              className={`${styles.layerItem} ${styles.layerBgItem}`}
              data-layer-background="true"
              data-selected={selectedLayerId === null ? 'true' : undefined}
              onContextMenu={onOpenBackgroundContextMenu}
            >
              <div className={styles.layerRow}>
                <span
                  className={`${styles.layerThumb} ${styles.layerBgThumb}`}
                  data-opaque={!layers?.rootHasAlpha ? 'true' : undefined}
                  aria-hidden="true"
                >
                  <ImageIcon size={14} strokeWidth={1.9} />
                </span>
                <button
                  type="button"
                  className={styles.layerMainBtn}
                  data-layer-background-btn=""
                  aria-pressed={selectedLayerId === null}
                  aria-label={t.layers.backgroundSelectLabel}
                  disabled={mlBusy}
                  onClick={() => selectLayer(null)}
                >
                  <span className={styles.layerBgNameRow}>
                    <span className={styles.layerName}>{t.layers.backgroundName}</span>
                    {!layers?.rootHasAlpha && (
                      <span className={styles.layerBgTag} data-tone="warn">
                        {t.layers.backgroundOpaqueTag}
                      </span>
                    )}
                  </span>
                  <span className={styles.layerMeta}>{bgMeta}</span>
                </button>
              </div>
            </li>
          )}
        </ol>
      )}

      {showSpaceResetWarning && (
        <div className={styles.spaceResetWarnBox} role="status" data-space-reset-warning="true">
          <WarningIcon size={14} />
          <div className={styles.spaceResetWarnCopy}>
            <p className={styles.spaceResetWarnTitle}>{t.transform.spaceResetPanelTitle}</p>
            <p className={styles.spaceResetWarnBody}>{t.transform.spaceResetPanelBody}</p>
          </div>
        </div>
      )}

      <div className={styles.layerAddBar} role="group" aria-label={t.layers.addBarLabel}>
        <button
          type="button"
          className={editorStyles.miniActionBtn}
          disabled={!open || mlBusy}
          onClick={() => addPixelLayer()}
        >
          <PlusIcon size={11} strokeWidth={2.2} />
          <span>{t.layers.addPixelBtn}</span>
        </button>
        <AddAdjustLayerPopover disabled={!open || mlBusy} hasActiveSelection={hasActiveSelection} />
        <button
          type="button"
          className={editorStyles.miniActionBtn}
          disabled={!open || mlBusy}
          onClick={() =>
            openAddImageLayerPicker(
              insertTargetAboveLayer(layers, selectedLayerId, backgroundSelected),
            )
          }
        >
          <PlusIcon size={11} strokeWidth={2.2} />
          <span>{t.layers.addImageBarBtn}</span>
        </button>
        <button
          type="button"
          className={editorStyles.miniActionBtn}
          disabled={!open || mlBusy}
          onClick={() => {
            if (canGroupMulti) groupSelectedLayers(selectedLayerIds);
            else addGroupLayer();
          }}
        >
          <PlusIcon size={11} strokeWidth={2.2} />
          <span>{t.layers.addGroupBtn}</span>
        </button>
        <button
          type="button"
          className={`${editorStyles.miniActionBtn} ${styles.addFxBtn}`}
          data-add-fx-btn="true"
          aria-label={t.layers.addEffectsBtnLabel}
          title={t.layers.addEffectsBtnLabel}
          disabled={!open || mlBusy}
          onClick={() => openLayerEffectsForSelected()}
        >
          <span>{t.layers.addEffectsBtn}</span>
        </button>
      </div>

      <div className={opsStyles.opsBottom}>
        <fieldset
          disabled={mlBusy}
          inert={mlBusy || undefined}
          className={editorStyles.lockedFieldset}
          aria-disabled={mlBusy || undefined}
        >
          <FormatOutputRow />
        </fieldset>
      </div>
    </div>
  );
}
