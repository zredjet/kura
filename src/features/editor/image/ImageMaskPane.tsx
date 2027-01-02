import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';

import { ResetIcon } from '../../../components/icons/ResetIcon';
import { WarningIcon } from '../../../components/icons/WarningIcon';
import { Switch } from '../../../components/Switch/Switch';
import { editor } from '../../../i18n/ja/editor';
import type { EditLayerSummaryDto, JsonValue } from '../../../ipc/edit';
import {
  type BackboneUnit,
  hasDownstreamGeometry,
  parseBackboneUnits,
  unitDisplayName,
} from '../backboneUnits';
import editorStyles from '../Editor.module.css';
import styles from './LayersPanel.module.css';
import { sendParam, useEditorStore } from '../editorStore';
import { issueText, NumberInput } from '../ParamFields';
import { type ParamGesture, registerParamDrag, unregisterParamDrag } from '../paramSend';
import {
  loadSelectionFromNode,
  mlMaskOriginLabel,
  removeLayerMask,
  removeNodeMask,
  runMlRegenerateMask,
  startMaskPaintMode,
  startNodeMaskTransform,
  stopMaskPaintMode,
  toggleNodeMaskOverlay,
  useImageStore,
} from './imageStore';
import { hasDownstreamGeometryForLayer } from './layerTransform';
import { isLayerEffectivelyLocked, layerDisplayName } from './layerTree';
import { MaskThumbnail } from './MaskThumbnail';

const t = editor;

function readNum(params: JsonValue | undefined, key: string, fallback: number): number {
  if (!params || typeof params !== 'object' || Array.isArray(params)) return fallback;
  const v = (params as Record<string, JsonValue>)[key];
  return typeof v === 'number' && Number.isFinite(v) ? v : fallback;
}

function readBool(params: JsonValue | undefined, key: string, fallback: boolean): boolean {
  if (!params || typeof params !== 'object' || Array.isArray(params)) return fallback;
  const v = (params as Record<string, JsonValue>)[key];
  return typeof v === 'boolean' ? v : fallback;
}

/**
 * マスクタブ・不透明度行用のスライダー＋数値欄（`ParamFields.tsx` の `NumberParam` と同じ
 * `preview` → `commitPreview` / `cancelPreview`・`Escape` キャンセル・`nudge` + `seal` 契約）。
 */
function MaskParamSlider({
  nodeId,
  paramKey,
  label,
  value,
  min,
  max,
  step,
  integer,
  unit,
  disabled = false,
  toWire = (v) => v,
}: {
  nodeId: number;
  paramKey: string;
  label: string;
  /** UI 表示値（例：不透明度なら `0..100`）。 */
  value: number;
  min: number;
  max: number;
  step: number;
  integer: boolean;
  unit: string;
  disabled?: boolean;
  /** UI 表示値から Rust のノード引数へ変換する関数（不透明度は `% → 0..1`）。 */
  toWire?: (v: number) => number;
}) {
  const id = useId();
  const acked = useEditorStore((s) => s.acked);
  const [pending, setPending] = useState<{ v: number; ticket: number | null } | null>(null);
  if (
    pending &&
    (Object.is(pending.v, value) || (pending.ticket !== null && acked >= pending.ticket))
  ) {
    setPending(null);
  }
  const shown = pending ? pending.v : value;

  const sliderRef = useRef<HTMLInputElement>(null);
  const drag = useRef<{
    pointerId: number;
    sent: boolean;
    ended: false | 'cancel' | 'release';
    detach: () => void;
  } | null>(null);
  const dirty = useRef(false);
  const valueRef = useRef(value);
  const shownRef = useRef(shown);
  const nodeIdRef = useRef(nodeId);
  const paramKeyRef = useRef(paramKey);
  const toWireRef = useRef(toWire);
  const finishDragRef = useRef<(cancel: boolean, releasePointer: boolean) => void>(() => undefined);
  const cancelMine = useRef(() => finishDragRef.current(true, false));

  const send = useCallback((gesture: ParamGesture): number | null => {
    return sendParam(nodeIdRef.current, paramKeyRef.current, gesture);
  }, []);

  const finishDrag = useCallback(
    (cancel: boolean, releasePointer: boolean) => {
      const d = drag.current;
      if (!d) return;
      unregisterParamDrag(cancelMine.current);
      if (!d.ended) {
        d.ended = cancel ? 'cancel' : 'release';
        if (d.sent) {
          const ticket = send(cancel ? { kind: 'cancel' } : { kind: 'release' });
          if (cancel) {
            setPending(null);
            if (sliderRef.current) sliderRef.current.value = String(valueRef.current);
          } else {
            setPending({ v: shownRef.current, ticket });
          }
        }
      }
      if (releasePointer) {
        drag.current = null;
        d.detach();
      }
    },
    [send],
  );

  useLayoutEffect(() => {
    valueRef.current = value;
    shownRef.current = shown;
    nodeIdRef.current = nodeId;
    paramKeyRef.current = paramKey;
    toWireRef.current = toWire;
    finishDragRef.current = finishDrag;
  });

  useEffect(
    () => () => {
      finishDragRef.current(true, true);
      if (dirty.current) {
        dirty.current = false;
        sendParam(nodeIdRef.current, paramKeyRef.current, { kind: 'seal' });
      }
    },
    [],
  );

  const clamp = (v: number): number => {
    const out = integer ? Math.round(v) : v;
    return Math.min(max, Math.max(min, out));
  };

  return (
    <div className={editorStyles.paramRow}>
      <label htmlFor={id} className={editorStyles.paramLabel}>
        {label}
      </label>
      <div className={editorStyles.paramControls}>
        <input
          ref={sliderRef}
          type="range"
          className={editorStyles.paramSlider}
          aria-label={label}
          min={min}
          max={max}
          step={step}
          value={shown}
          disabled={disabled}
          onPointerDown={(e) => {
            if (e.button !== 0 || e.ctrlKey || disabled) return;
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
            drag.current = { pointerId, sent: false, ended: false, detach };
            registerParamDrag(cancelMine.current);
          }}
          onFocus={() => {
            if (drag.current?.ended) finishDrag(false, true);
          }}
          onKeyDown={(e) => {
            if (drag.current?.ended && e.key !== 'Escape') finishDrag(false, true);
          }}
          onChange={(e) => {
            const d = drag.current;
            if (d?.ended) {
              const fallback = d.ended === 'cancel' && d.sent ? valueRef.current : shownRef.current;
              e.currentTarget.value = String(fallback);
              return;
            }
            const raw = Number(e.target.value);
            if (!Number.isFinite(raw)) return;
            const clamped = clamp(raw);
            const wire = toWireRef.current(clamped);
            if (d) {
              if (dirty.current) {
                dirty.current = false;
                send({ kind: 'seal' });
              }
              d.sent = true;
              const ticket = send({ kind: 'drag', value: wire });
              setPending({ v: clamped, ticket });
            } else {
              dirty.current = true;
              const ticket = send({ kind: 'nudge', value: wire });
              setPending({ v: clamped, ticket });
            }
          }}
          onBlur={() => {
            finishDrag(false, false);
            if (dirty.current) {
              dirty.current = false;
              send({ kind: 'seal' });
            }
          }}
        />
        <NumberInput
          id={id}
          value={shown}
          min={min}
          max={max}
          step={step}
          integer={integer}
          disabled={disabled}
          onValue={(v) => {
            const clamped = clamp(v);
            const ticket = send({ kind: 'nudge', value: toWireRef.current(clamped) });
            setPending({ v: clamped, ticket });
          }}
          onSeal={() => {
            send({ kind: 'seal' });
          }}
        />
        <span className={editorStyles.paramUnit}>{unit}</span>
      </div>
    </div>
  );
}

/** マスク付き調整の「調整」タブ最下部・および「マスク」タブ共通の不透明度行（0..100% ↔ 0..1）。 */
export function OpacityRow({
  nodeId,
  footer = false,
  disabled = false,
}: {
  nodeId: number;
  footer?: boolean;
  disabled?: boolean;
}) {
  const params = useEditorStore((s) => s.doc.nodes[nodeId]?.params);
  const pct = Math.round(Math.min(1, Math.max(0, readNum(params, 'opacity', 1))) * 100);
  const row = (
    <MaskParamSlider
      key={`${nodeId}:opacity`}
      nodeId={nodeId}
      paramKey="opacity"
      label={t.selection.opacity}
      value={pct}
      min={0}
      max={100}
      step={1}
      integer
      unit={t.units.percent ?? ''}
      disabled={disabled}
      toWire={(v) => Math.round(v) / 100}
    />
  );
  return footer ? <div className={styles.opacityFooter}>{row}</div> : row;
}

/**
 * 案 3A／案 L4 共有マスクタブ本体（M21 段 6・M22 段 6）：
 * - メインチェーン単位（`unit`：操作タブ）またはレイヤー（`layer`：案 L4 フローティング編集パネル）の両方に対応。
 * - 大きめマスクサムネイル（96×64px）＋「白＝適用 · 黒＝保護」＋［キャンバスにオーバーレイを表示］トグル
 * - 不透明度（`layer.blend` / `mask.fill` / `mask.erase` の `opacity`）
 * - `mask.refine` の 3 項目（境界のぼかし `0..250`・広げる／狭める `-100..100`・マスクを反転）
 * - 3 アクション（［選択範囲に戻す］・［ブラシで修正］・［マスクを外す／削除］）
 */
export function ImageMaskPane(
  props:
    { unit: BackboneUnit; layer?: undefined } | { layer: EditLayerSummaryDto; unit?: undefined },
) {
  const doc = useEditorStore((s) => s.doc);
  const issues = useEditorStore((s) => s.issues);
  const layers = useImageStore((s) => s.view?.layers);
  const nodeMaskOverlay = useImageStore((s) => s.nodeMaskOverlay);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);
  const compare = useImageStore((s) => s.compare);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);

  const compareBlocked = compare !== null && compare.source !== 'wbPick';
  const isLayer = props.layer !== undefined;
  const repId = isLayer ? props.layer.id : props.unit.repId;
  const opacityNodeId = isLayer ? props.layer.id : (props.unit.blendId ?? props.unit.repId);
  const refineId = isLayer
    ? props.layer.maskNode !== null && doc.nodes[props.layer.maskNode]?.op === 'mask.refine'
      ? props.layer.maskNode
      : null
    : props.unit.refineId;
  const refineParams = refineId !== null ? doc.nodes[refineId]?.params : undefined;
  const locked = isLayer ? isLayerEffectivelyLocked(layers, props.layer) : false;
  const controlsDisabled = locked || compareBlocked || mlBusy;
  const mlOriginLabel = isLayer ? mlMaskOriginLabel(props.layer.mlMaskGenerator) : null;
  const mlStale = Boolean(isLayer && props.layer.mlMaskStale);
  const regenDisabledReason = locked
    ? t.ml.disabledReasons.locked
    : mlBusy
      ? t.ml.disabledReasons.busy
      : compareBlocked
        ? t.ml.disabledReasons.compare
        : undefined;
  const canRemoveMask = isLayer
    ? props.layer.hasMask && doc.nodes[props.layer.id]?.op === 'layer.blend'
    : props.unit.kind === 'maskedAdjust';

  const downstreamGeo = isLayer
    ? layers
      ? hasDownstreamGeometryForLayer(layers, doc, props.layer)
      : false
    : hasDownstreamGeometry(parseBackboneUnits(doc), doc, props.unit.index + 1);
  const name = isLayer ? layerDisplayName(props.layer, doc) : unitDisplayName(props.unit, doc);

  const overlayActive = nodeMaskOverlay?.node === repId;
  const painting = maskPaintMode?.node === repId;

  const feather = Math.min(250, Math.max(0, readNum(refineParams, 'feather', 0)));
  const morph = Math.min(100, Math.max(-100, Math.round(readNum(refineParams, 'morph', 0))));
  const invert = readBool(refineParams, 'invert', false);

  const branchIds = isLayer
    ? new Set([props.layer.id, ...(props.layer.maskNode !== null ? [props.layer.maskNode] : [])])
    : new Set(props.unit.memberIds.filter((id) => id !== props.unit.primaryId));
  const maskIssues = issues.filter((i) => i.node !== null && branchIds.has(i.node));

  return (
    <div className={styles.maskPane}>
      <div className={styles.maskPreviewRow}>
        <div
          className={styles.maskLargeThumb}
          role="img"
          aria-label={t.selection.maskThumbLabel(name)}
        >
          <MaskThumbnail nodeId={repId} variant="large" className={styles.maskThumbCanvas} />
        </div>
        <div className={styles.maskPreviewMeta}>
          {mlOriginLabel && (
            <span
              className={styles.mlOriginChip}
              data-ml-origin={isLayer ? (props.layer.mlMaskGenerator ?? undefined) : undefined}
            >
              {mlOriginLabel}
            </span>
          )}
          <p className={styles.maskPreviewDesc}>{t.selection.maskPreviewDesc}</p>
          <button
            type="button"
            className={editorStyles.smallBtn}
            aria-pressed={overlayActive}
            disabled={painting || downstreamGeo || mlBusy || compareBlocked}
            onClick={() => toggleNodeMaskOverlay(repId)}
          >
            {t.selection.showCanvasOverlay}
          </button>
        </div>
      </div>

      {isLayer && mlStale && (
        <div className={styles.staleCard} data-ml-stale-card="true" role="status">
          <div className={styles.staleHead}>
            <span className={styles.staleIcon} aria-hidden="true">
              <WarningIcon size={14} />
            </span>
            <div>
              {t.ml.staleTitle}
              <span className={styles.staleSub}>{t.ml.staleBody}</span>
            </div>
          </div>
          <button
            type="button"
            className={styles.regenBtn}
            data-ml-regenerate-btn="true"
            disabled={controlsDisabled}
            title={regenDisabledReason}
            onClick={() => {
              if (!controlsDisabled) void runMlRegenerateMask(props.layer.id);
            }}
          >
            <ResetIcon size={13} strokeWidth={2} />
            <span>{t.ml.regenerateMaskBtn}</span>
          </button>
        </div>
      )}

      {(!isLayer ||
        doc.nodes[opacityNodeId]?.op === 'layer.blend' ||
        doc.nodes[opacityNodeId]?.op === 'mask.fill' ||
        doc.nodes[opacityNodeId]?.op === 'mask.erase') && (
        <OpacityRow nodeId={opacityNodeId} disabled={controlsDisabled} />
      )}

      {refineId !== null && (
        <>
          <MaskParamSlider
            key={`${refineId}:feather`}
            nodeId={refineId}
            paramKey="feather"
            label={t.selection.refineFeather}
            value={feather}
            min={0}
            max={250}
            step={0.5}
            integer={false}
            unit={t.units.px ?? ''}
            disabled={controlsDisabled}
          />
          <MaskParamSlider
            key={`${refineId}:morph`}
            nodeId={refineId}
            paramKey="morph"
            label={t.selection.refineMorph}
            value={morph}
            min={-100}
            max={100}
            step={1}
            integer
            unit={t.units.px ?? ''}
            disabled={controlsDisabled}
          />
          <label className={editorStyles.refineSwitchRow}>
            <span className={editorStyles.paramLabel}>{t.selection.maskInvert}</span>
            <Switch
              checked={invert}
              disabled={controlsDisabled}
              aria-label={t.selection.maskInvert}
              onChange={(checked) => {
                sendParam(refineId, 'invert', { kind: 'set', value: checked });
              }}
            />
          </label>
        </>
      )}

      <div className={editorStyles.maskActions}>
        <button
          type="button"
          className={editorStyles.smallBtn}
          disabled={downstreamGeo || mlBusy || compareBlocked}
          onClick={() => void loadSelectionFromNode(repId)}
        >
          {t.selection.loadToSelection}
        </button>
        <button
          type="button"
          className={editorStyles.smallBtn}
          aria-pressed={painting}
          disabled={downstreamGeo || controlsDisabled}
          onClick={() => {
            if (painting) stopMaskPaintMode();
            else startMaskPaintMode(repId);
          }}
        >
          {painting ? t.selection.paintMaskDone : t.selection.paintMask}
        </button>
        <button
          type="button"
          className={editorStyles.smallBtn}
          disabled={downstreamGeo || controlsDisabled}
          title={t.selection.transformNodeMaskTitle}
          onClick={() => startNodeMaskTransform(repId, 'free')}
        >
          {t.selection.transformNodeMask}
        </button>
        {canRemoveMask && (
          <button
            type="button"
            className={`${editorStyles.smallBtn} ${editorStyles.smallBtnDanger}`}
            disabled={controlsDisabled}
            onClick={() => {
              if (isLayer) removeLayerMask(repId);
              else removeNodeMask(repId);
            }}
          >
            {isLayer ? t.layers.contextMenu.removeMask : t.selection.removeMask}
          </button>
        )}
      </div>

      {downstreamGeo && (
        <p className={editorStyles.note}>{t.selection.downstreamGeometryMaskHint}</p>
      )}

      {maskIssues.map((issue, i) => (
        <p key={i} className={editorStyles.paramIssue} role="alert">
          {issueText(issue)}
        </p>
      ))}
    </div>
  );
}
