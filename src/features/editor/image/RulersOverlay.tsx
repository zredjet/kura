import {
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useReducer,
  useRef,
  useState,
} from 'react';

import { editor } from '../../../i18n/ja/editor';
import { isTextEntry } from '../../../lib/keys';
import { useEditorStore } from '../editorStore';
import {
  addGuide,
  clearActiveSnapLines,
  editorController,
  isSnapBypassed,
  registerGuideDrag,
  resolveActiveSnapContext,
  setActiveSnapLines,
  useImageStore,
} from './imageStore';
import styles from './Overlays.module.css';
import { computeRulerTicks, formatGuideCoord, type SnapAxis, snapPoint } from './snap';
import { useToolStore } from './toolStore';
import { screenToImage } from './viewMath';

const t = editor;

/** 上端・左端の定規の幅／高さ（CSS px。`tokens.css` の `--h-wave-ruler` と一致）。 */
export const RULER_SIZE = 20;

interface GuideCreateDraft {
  axis: SnapAxis;
  imgPos: number;
  screenX: number;
  screenY: number;
  overRuler: boolean;
}

/**
 * 画像エディタの定規オーバーレイ（M27-1）。
 *
 * - `rulersVisible === true` の間、`.canvasHost` の上辺（水平定規）と左辺（垂直定規）にズーム／パン追従の
 *   目盛り・現在ポインタ位置インジケータ・既存ガイドマーカーを描く。
 * - 左上コーナーで `px` ⇔ `%` をワンクリック切替できる。
 * - 上定規から下へドラッグすると水平ガイド（`axis: 'y'`）、左定規から右へドラッグすると垂直ガイド（`axis: 'x'`）を
 *   ライブ座標バッジ＋スナップ付きで作成する。定規領域へ戻して離すか `Escape` で取り消す。
 */
export function RulersOverlay({ pointer }: { pointer: { x: number; y: number } | null }) {
  const openId = useEditorStore((s) => s.openId);
  const phase = useEditorStore((s) => s.phase);
  const rulersVisible = useToolStore((s) => s.rulersVisible);
  const guidesVisible = useToolStore((s) => s.guidesVisible);
  const rulerUnit = useToolStore((s) => s.rulerUnit);
  const tool = useToolStore((s) => s.tool);
  const view = useImageStore((s) => s.view);
  const guides = useImageStore((s) => s.guides);
  const compare = useImageStore((s) => s.compare);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const layerRef = useRef<HTMLDivElement>(null);
  const dragCancelRef = useRef<(() => void) | null>(null);
  const [draft, setDraft] = useState<GuideCreateDraft | null>(null);

  useEffect(
    () => (rulersVisible ? editorController()?.subscribe(redraw) : undefined),
    [openId, phase, rulersVisible],
  );

  const dragDisabled = !rulersVisible || phase !== 'open' || mlBusy || compare !== null;

  // セッション切替・フェーズ遷移・ツール切替・無効化時は作成中ドラッグを即座に破棄し、別セッションへの誤コミットを防ぐ
  useEffect(() => {
    dragCancelRef.current?.();
  }, [openId, phase, tool, dragDisabled]);

  useEffect(
    () => () => {
      dragCancelRef.current?.();
    },
    [],
  );

  if (!rulersVisible) return null;
  const controller = editorController();
  if (!controller) return null;

  const tr = controller.transform;
  const stageW = controller.stageSize.w;
  const stageH = controller.stageSize.h;
  const fullWidth = view?.fullWidth ?? controller.imageModel?.w ?? 0;
  const fullHeight = view?.fullHeight ?? controller.imageModel?.h ?? 0;

  const topTicks = computeRulerTicks({
    offset: tr.ox,
    zoom: tr.zoom,
    startScreen: RULER_SIZE,
    endScreen: stageW,
    unit: rulerUnit,
    imageDim: fullWidth,
  });

  const leftTicks = computeRulerTicks({
    offset: tr.oy,
    zoom: tr.zoom,
    startScreen: RULER_SIZE,
    endScreen: stageH,
    unit: rulerUnit,
    imageDim: fullHeight,
  });

  const startGuideCreate = (e: ReactPointerEvent<HTMLDivElement>, axis: SnapAxis) => {
    if (e.button !== 0 || dragDisabled) return;
    const hostEl = layerRef.current;
    if (!hostEl) return;
    e.preventDefault();
    e.stopPropagation();
    // 右パネル等の文字入力欄にフォーカスが残っていると Escape が isTextEntry で素通りするため外す
    if (
      typeof document !== 'undefined' &&
      document.activeElement instanceof HTMLElement &&
      isTextEntry(document.activeElement)
    ) {
      document.activeElement.blur();
    }
    dragCancelRef.current?.();
    const pointerId = e.pointerId;
    const startOpenId = useEditorStore.getState().openId;
    const startTool = useToolStore.getState().tool;

    const isSessionStale = (): boolean => {
      const es = useEditorStore.getState();
      const img = useImageStore.getState();
      const tools = useToolStore.getState();
      return (
        es.openId !== startOpenId ||
        es.phase !== 'open' ||
        tools.tool !== startTool ||
        !tools.rulersVisible ||
        img.mlBusy !== null ||
        img.compare !== null
      );
    };

    const compute = (ev: {
      clientX: number;
      clientY: number;
      ctrlKey: boolean;
      metaKey: boolean;
    }): GuideCreateDraft => {
      const ctrl = editorController();
      const tNow = ctrl?.transform ?? tr;
      const rect = hostEl.getBoundingClientRect();
      const sx = ev.clientX - rect.left;
      const sy = ev.clientY - rect.top;
      const overRuler = axis === 'y' ? sy < RULER_SIZE : sx < RULER_SIZE;
      const imgPt = screenToImage(tNow, sx, sy);
      const rawPos = axis === 'x' ? imgPt.x : imgPt.y;

      if (overRuler) {
        clearActiveSnapLines();
        return { axis, imgPos: Math.round(rawPos), screenX: sx, screenY: sy, overRuler: true };
      }

      const snapCtx = resolveActiveSnapContext({
        bypass: isSnapBypassed(ev),
        zoom: tNow.zoom,
        targetsOverride: { guides: false },
      });
      if (snapCtx) {
        const res = snapPoint({
          x: imgPt.x,
          y: imgPt.y,
          candidates: snapCtx.candidates,
          thresholdImagePx: snapCtx.thresholdImagePx,
          axes: axis === 'x' ? { x: true, y: false } : { x: false, y: true },
        });
        const snapped = axis === 'x' ? res.snappedX : res.snappedY;
        const finalPos = snapped ? (axis === 'x' ? res.x : res.y) : Math.round(rawPos);
        setActiveSnapLines(res.lines);
        return { axis, imgPos: finalPos, screenX: sx, screenY: sy, overRuler: false };
      }

      clearActiveSnapLines();
      return { axis, imgPos: Math.round(rawPos), screenX: sx, screenY: sy, overRuler: false };
    };

    let latest = compute(e);
    setDraft(latest);

    let unregisterKeyHook: (() => void) | null = null;

    const cleanup = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onCancel);
      window.removeEventListener('blur', onCancel);
      unregisterKeyHook?.();
      unregisterKeyHook = null;
      dragCancelRef.current = null;
    };

    const cancelDrag = () => {
      cleanup();
      setDraft(null);
      clearActiveSnapLines();
    };

    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (isSessionStale()) {
        cancelDrag();
        return;
      }
      latest = compute(ev);
      setDraft(latest);
    };

    const onUp = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (isSessionStale()) {
        cancelDrag();
        return;
      }
      latest = compute(ev);
      cleanup();
      setDraft(null);
      clearActiveSnapLines();
      if (!latest.overRuler && Number.isFinite(latest.imgPos)) {
        addGuide(axis, latest.imgPos);
        if (!useToolStore.getState().guidesVisible) {
          useToolStore.getState().setGuidesVisible(true);
        }
      }
    };

    const onCancel = (ev: Event) => {
      if ('pointerId' in ev && (ev as PointerEvent).pointerId !== pointerId) return;
      cancelDrag();
    };

    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onCancel);
    window.addEventListener('blur', onCancel);
    unregisterKeyHook = registerGuideDrag({ cancel: cancelDrag });
    dragCancelRef.current = cancelDrag;
  };

  const nextUnit = rulerUnit === 'px' ? 'percent' : 'px';
  const draftScreenPos = draft
    ? draft.axis === 'x'
      ? tr.ox + draft.imgPos * tr.zoom
      : tr.oy + draft.imgPos * tr.zoom
    : 0;
  const draftBadgeText = draft
    ? draft.overRuler
      ? t.guides.dragToRemove
      : draft.axis === 'x'
        ? t.guides.dragReadoutX(formatGuideCoord(draft.imgPos, rulerUnit, fullWidth))
        : t.guides.dragReadoutY(formatGuideCoord(draft.imgPos, rulerUnit, fullHeight))
    : null;

  return (
    <div ref={layerRef} className={styles.rulersLayer} data-rulers-overlay="true">
      <button
        type="button"
        className={styles.rulerCorner}
        data-ruler-corner="true"
        data-ruler-unit={rulerUnit}
        data-key-owner="true"
        aria-label={t.guides.unitToggleLabel(t.guides.units[nextUnit])}
        title={t.guides.unitToggleLabel(t.guides.units[nextUnit])}
        onClick={() => useToolStore.getState().setRulerUnit(nextUnit)}
      >
        {t.guides.units[rulerUnit]}
      </button>

      <div
        role="group"
        className={styles.rulerTop}
        data-ruler="top"
        data-disabled={dragDisabled ? 'true' : undefined}
        aria-label={t.guides.topRulerLabel}
        title={t.guides.topRulerLabel}
        onPointerDown={(e) => startGuideCreate(e, 'y')}
      >
        <svg className={styles.rulerSvg} aria-hidden="true">
          {topTicks.map((tk, idx) => {
            const x = tk.screenPos - RULER_SIZE;
            const y1 = tk.kind === 'major' ? 4 : tk.kind === 'mid' ? 10 : 14;
            return (
              <g key={idx}>
                <line
                  x1={x}
                  y1={y1}
                  x2={x}
                  y2={RULER_SIZE}
                  className={tk.kind === 'major' ? styles.rulerTickMajor : styles.rulerTick}
                />
                {tk.label !== null && (
                  <text x={x + 3} y={11} className={styles.rulerLabel}>
                    {tk.label}
                  </text>
                )}
              </g>
            );
          })}
          {guidesVisible &&
            guides
              .filter((g) => g.axis === 'x')
              .map((g) => {
                const x = tr.ox + g.pos * tr.zoom - RULER_SIZE;
                return (
                  <polygon
                    key={g.id}
                    className={styles.rulerGuideMark}
                    points={`${x},${RULER_SIZE} ${x - 3},${RULER_SIZE - 5} ${x + 3},${RULER_SIZE - 5}`}
                  />
                );
              })}
          {pointer && pointer.x >= RULER_SIZE && (
            <line
              x1={pointer.x - RULER_SIZE}
              y1={0}
              x2={pointer.x - RULER_SIZE}
              y2={RULER_SIZE}
              className={styles.rulerCursor}
              data-ruler-cursor="top"
            />
          )}
        </svg>
      </div>

      <div
        role="group"
        className={styles.rulerLeft}
        data-ruler="left"
        data-disabled={dragDisabled ? 'true' : undefined}
        aria-label={t.guides.leftRulerLabel}
        title={t.guides.leftRulerLabel}
        onPointerDown={(e) => startGuideCreate(e, 'x')}
      >
        <svg className={styles.rulerSvg} aria-hidden="true">
          {leftTicks.map((tk, idx) => {
            const y = tk.screenPos - RULER_SIZE;
            const x1 = tk.kind === 'major' ? 4 : tk.kind === 'mid' ? 10 : 14;
            return (
              <g key={idx}>
                <line
                  x1={x1}
                  y1={y}
                  x2={RULER_SIZE}
                  y2={y}
                  className={tk.kind === 'major' ? styles.rulerTickMajor : styles.rulerTick}
                />
                {tk.label !== null && (
                  <text
                    x={11}
                    y={y + 3}
                    transform={`rotate(-90 11 ${y + 3})`}
                    textAnchor="end"
                    className={styles.rulerLabel}
                  >
                    {tk.label}
                  </text>
                )}
              </g>
            );
          })}
          {guidesVisible &&
            guides
              .filter((g) => g.axis === 'y')
              .map((g) => {
                const y = tr.oy + g.pos * tr.zoom - RULER_SIZE;
                return (
                  <polygon
                    key={g.id}
                    className={styles.rulerGuideMark}
                    points={`${RULER_SIZE},${y} ${RULER_SIZE - 5},${y - 3} ${RULER_SIZE - 5},${y + 3}`}
                  />
                );
              })}
          {pointer && pointer.y >= RULER_SIZE && (
            <line
              x1={0}
              y1={pointer.y - RULER_SIZE}
              x2={RULER_SIZE}
              y2={pointer.y - RULER_SIZE}
              className={styles.rulerCursor}
              data-ruler-cursor="left"
            />
          )}
        </svg>
      </div>

      {draft && (
        <>
          <div
            className={draft.axis === 'x' ? styles.guideDraftLineX : styles.guideDraftLineY}
            data-guide-draft={draft.axis}
            data-removing={draft.overRuler ? 'true' : undefined}
            style={draft.axis === 'x' ? { left: draftScreenPos } : { top: draftScreenPos }}
          />
          {draftBadgeText && (
            <span
              className={styles.guideLiveBadge}
              data-guide-draft-badge="true"
              data-removing={draft.overRuler ? 'true' : undefined}
              style={{
                left: Math.max(RULER_SIZE + 8, draft.screenX + 12),
                top: Math.max(RULER_SIZE + 8, draft.screenY + 12),
              }}
            >
              {draftBadgeText}
            </span>
          )}
        </>
      )}
    </div>
  );
}
