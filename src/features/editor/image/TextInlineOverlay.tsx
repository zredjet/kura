import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  useEffect,
  useReducer,
  useRef,
} from 'react';

import { editor } from '../../../i18n/ja/editor';
import { isImeKey } from '../../../lib/ime';
import styles from './VectorTextPanes.module.css';
import { useEditorStore } from '../editorStore';
import { cssColor } from './color';
import {
  beginTextBoxDrag,
  cancelTextBoxDrag,
  cancelTextEdit,
  clearActiveSnapLines,
  commitTextBoxDrag,
  commitTextEdit,
  editorController,
  isMultiFrameImage,
  isSnapBypassed,
  previewTextBoxDrag,
  resolveActiveSnapContext,
  setActiveSnapLines,
  updateInlineTextParams,
  useImageStore,
} from './imageStore';
import {
  ancestorIsolatedGroupInfo,
  findLayer,
  hasVectorCanvasTransform,
  layerBodyDims,
  layerBodyOffset,
} from './layerTransform';
import { collectSnapLinesForPoint, snapPoint } from './snap';
import {
  DEFAULT_TEXT_BOX_EXTENT,
  primaryFillColor,
  TEXT_BOX_EXTENT_MAX,
  TEXT_BOX_EXTENT_MIN,
} from './textParams';
import { type Rect, toScreen } from './viewMath';

const t = editor;

function focusEditorStage(): void {
  if (typeof document === 'undefined') return;
  document.querySelector<HTMLElement>('[data-editor-stage]')?.focus({ preventScroll: true });
}

/**
 * キャンバス上インライン文字編集オーバーレイ（M25 段 5。docs/design.md §3.1・ImageTextShapes.html 準拠）。
 *
 * - `T` ツールのボックスドラッグ仮枠（`textDragBox`）およびインライン編集枠（`textEdit`）を描画する。
 * - IME 変換中（`isComposing` / `keyCode === 229` / `compositionstart..compositionend`）は `Enter` / `Esc` を
 *   一切消費せず日本語入力へ委ねる。
 * - 非 IME 時：`Enter`＝改行、`⌘Enter` / `Ctrl+Enter`＝確定、`Esc`＝開いているポップオーバー優先閉じ→未確定ロールバック＆`.stage` フォーカス復帰。
 * - ボックス幅（縦書き時は高さ）ハンドルは `layout === 'box'` かつ `!hasDownstreamTransform` のときのみ表示する（`docs/editing.md` §25.5 L4296）。
 */
export function TextInlineOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const source = useEditorStore((s) => s.source);
  const view = useImageStore((s) => s.view);
  const textEdit = useImageStore((s) => s.textEdit);
  const textDragBox = useImageStore((s) => s.textDragBox);
  const compare = useImageStore((s) => s.compare);
  const crop = useImageStore((s) => s.crop);
  const freeTransform = useImageStore((s) => s.freeTransform);
  const perspective = useImageStore((s) => s.perspective);
  const wbPick = useImageStore((s) => s.whiteBalancePick);
  const maskPaintMode = useImageStore((s) => s.maskPaintMode);

  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const composingRef = useRef(false);
  const handleCleanupRef = useRef<(() => void) | null>(null);

  const multiFrame = isMultiFrameImage(view, source);
  const suppressed =
    multiFrame ||
    compare !== null ||
    crop !== null ||
    freeTransform !== null ||
    perspective !== null ||
    wbPick !== null ||
    maskPaintMode !== null;

  const active = !suppressed && (textEdit !== null || textDragBox !== null);

  useEffect(() => (active ? editorController()?.subscribe(redraw) : undefined), [openId, active]);

  // セッション開始時に自動フォーカス（textarea に即タイピング可能）
  const sessionKey = textEdit
    ? `${textEdit.isNew ? 'new' : 'edit'}:${textEdit.layerId ?? 'none'}:${textEdit.anchor.x}:${textEdit.anchor.y}`
    : null;
  useEffect(() => {
    if (!sessionKey || suppressed) return;
    composingRef.current = false;
    const el = textareaRef.current;
    if (el && document.activeElement !== el) {
      el.focus({ preventScroll: true });
      const end = el.value.length;
      try {
        el.setSelectionRange(end, end);
      } catch {
        // jsdom 許容
      }
    }
  }, [sessionKey, suppressed]);

  // アンマウントおよび非アクティブ化（suppressed 遷移等）時に進行中のボックスドラッグのみ安全解除（他オーバーレイのスナップ線は消さない）
  useEffect(() => {
    if (!active && handleCleanupRef.current !== null) {
      handleCleanupRef.current();
      handleCleanupRef.current = null;
      cancelTextBoxDrag();
    }
  }, [active]);

  useEffect(
    () => () => {
      if (handleCleanupRef.current !== null) {
        handleCleanupRef.current();
        handleCleanupRef.current = null;
        cancelTextBoxDrag();
      }
    },
    [],
  );

  if (!active) return null;
  const controller = editorController();
  if (!controller) return null;

  // 1. T ツールのドラッグ作成中ボックス仮枠
  if (textDragBox && !textEdit) {
    const x0 = Math.min(textDragBox.startX, textDragBox.curX);
    const y0 = Math.min(textDragBox.startY, textDragBox.curY);
    const w = Math.max(1, Math.abs(textDragBox.curX - textDragBox.startX));
    const h = Math.max(1, Math.abs(textDragBox.curY - textDragBox.startY));
    const box = toScreen(controller.transform, { x: x0, y: y0, w, h });
    return (
      <div className={styles.inlineTextLayer} aria-hidden="true">
        <div
          className={styles.inlineTextDragBox}
          data-text-drag-box="true"
          style={{ left: box.x, top: box.y, width: Math.max(4, box.w), height: Math.max(4, box.h) }}
        />
      </div>
    );
  }

  if (!textEdit) return null;

  const { params } = textEdit;
  const layers = view?.layers;
  const existingLayer = textEdit.layerId !== null ? findLayer(layers, textEdit.layerId) : null;
  const hasDownstreamTransform = hasVectorCanvasTransform(layers, existingLayer);
  const colorSpace = view?.colorSpace ?? 'srgb';
  const zoom = controller.transform.zoom;

  // キャンバス座標の編集枠矩形を算出
  let canvasRect: Rect;
  if (!textEdit.isNew && existingLayer && layers) {
    const dims = layerBodyDims(existingLayer);
    const bodyOff = layerBodyOffset(existingLayer);
    const anc = ancestorIsolatedGroupInfo(layers, existingLayer);
    const estW =
      params.layout === 'box' && params.writingMode === 'horizontal'
        ? (params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT)
        : Math.max(dims?.w ?? 0, params.fontSize * 2);
    const estH =
      params.layout === 'box' && params.writingMode === 'vertical'
        ? (params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT)
        : Math.max(dims?.h ?? 0, params.fontSize * params.lineHeight);
    canvasRect = {
      x: bodyOff.x + anc.offsetX,
      y: bodyOff.y + anc.offsetY,
      w: Math.max(1, estW),
      h: Math.max(1, estH),
    };
  } else {
    const lines = Math.max(1, params.text.split('\n').length);
    const longest = Math.max(4, ...params.text.split('\n').map((l) => l.length));
    const isVert = params.writingMode === 'vertical';
    const w =
      params.layout === 'box' && !isVert
        ? (params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT)
        : isVert
          ? Math.max(params.fontSize * params.lineHeight * lines, params.fontSize * 1.5)
          : Math.max(params.fontSize * longest * 0.72, params.fontSize * 3);
    const h =
      params.layout === 'box' && isVert
        ? (params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT)
        : isVert
          ? Math.max(params.fontSize * longest * 1.05, params.fontSize * 3)
          : Math.max(params.fontSize * params.lineHeight * lines, params.fontSize * 1.4);
    canvasRect = {
      x: textEdit.anchor.x,
      y: textEdit.anchor.y,
      w: Math.max(24, w),
      h: Math.max(24, h),
    };
  }

  const screenBox = toScreen(controller.transform, canvasRect);
  const boxLeft = Math.round(screenBox.x - 4);
  const boxTop = Math.round(screenBox.y - 4);
  const boxWidth = Math.max(64, Math.round(screenBox.w + 8));
  const boxHeight = Math.max(36, Math.round(screenBox.h + 8));

  const showResizeHandle = params.layout === 'box' && !hasDownstreamTransform;
  const fillRgba = primaryFillColor(params.fill);
  const textDeco =
    [params.underline ? 'underline' : '', params.strikethrough ? 'line-through' : '']
      .filter(Boolean)
      .join(' ') || 'none';

  const onTextKeyDown = (e: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (composingRef.current || isImeKey(e)) {
      return;
    }
    if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key === 'Enter') {
      e.preventDefault();
      e.stopPropagation();
      commitTextEdit();
      focusEditorStage();
      return;
    }
    if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
      // フォントピッカー・［詳細 ▾］・カラーピッカー・メニューが開いている間は子側へ譲る
      if (document.querySelector('[data-popover], [role="menu"], [data-sheet]') !== null) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      if (cancelTextBoxDrag()) return;
      cancelTextEdit();
      focusEditorStage();
      return;
    }
    if (!e.metaKey && !e.ctrlKey) {
      e.stopPropagation();
    }
  };

  const onResizeHandlePointerDown = (e: ReactPointerEvent<HTMLButtonElement>) => {
    if (e.button !== 0 || !showResizeHandle) return;
    e.preventDefault();
    e.stopPropagation();
    handleCleanupRef.current?.();
    const pointerId = e.pointerId;
    const isVert = params.writingMode === 'vertical';
    const startClient = isVert ? e.clientY : e.clientX;
    const origExtent = params.boxExtent ?? DEFAULT_TEXT_BOX_EXTENT;
    const rawZoom = controller.transform.zoom;
    const startZoom = Number.isFinite(rawZoom) && rawZoom > 0 ? rawZoom : 1;
    const startOriginX = canvasRect.x;
    const startOriginY = canvasRect.y;
    const startBoxW = canvasRect.w;
    const startBoxH = canvasRect.h;
    const excludeLayerId = textEdit.layerId;
    beginTextBoxDrag();

    const cleanup = () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onCancel);
      window.removeEventListener('blur', onCancel);
      handleCleanupRef.current = null;
      clearActiveSnapLines();
    };
    const onMove = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (!useImageStore.getState().textEdit?.boxDragSnapshot) {
        cleanup();
        return;
      }
      const curClient = isVert ? ev.clientY : ev.clientX;
      const delta = (curClient - startClient) / startZoom;
      let nextExtent = origExtent + delta;
      const snapCtx = resolveActiveSnapContext({
        bypass: isSnapBypassed(ev),
        zoom: startZoom,
        excludeLayerId,
      });
      if (snapCtx) {
        if (isVert) {
          const rawBottom = startOriginY + nextExtent;
          const res = snapPoint({
            x: startOriginX + startBoxW / 2,
            y: rawBottom,
            candidates: snapCtx.candidates,
            thresholdImagePx: snapCtx.thresholdImagePx,
            axes: { x: false, y: true },
            spanRect: {
              x: startOriginX,
              y: startOriginY,
              w: startBoxW,
              h: Math.max(1, nextExtent),
            },
          });
          nextExtent += res.dy;
          const clamped = Math.min(
            TEXT_BOX_EXTENT_MAX,
            Math.max(TEXT_BOX_EXTENT_MIN, Math.round(nextExtent)),
          );
          setActiveSnapLines(
            res.snappedY
              ? collectSnapLinesForPoint(
                  startOriginX + startBoxW / 2,
                  startOriginY + clamped,
                  snapCtx.candidates,
                  { x: false, y: true },
                  { x: startOriginX, y: startOriginY, w: startBoxW, h: clamped },
                )
              : [],
          );
        } else {
          const rawRight = startOriginX + nextExtent;
          const res = snapPoint({
            x: rawRight,
            y: startOriginY + startBoxH / 2,
            candidates: snapCtx.candidates,
            thresholdImagePx: snapCtx.thresholdImagePx,
            axes: { x: true, y: false },
            spanRect: {
              x: startOriginX,
              y: startOriginY,
              w: Math.max(1, nextExtent),
              h: startBoxH,
            },
          });
          nextExtent += res.dx;
          const clamped = Math.min(
            TEXT_BOX_EXTENT_MAX,
            Math.max(TEXT_BOX_EXTENT_MIN, Math.round(nextExtent)),
          );
          setActiveSnapLines(
            res.snappedX
              ? collectSnapLinesForPoint(
                  startOriginX + clamped,
                  startOriginY + startBoxH / 2,
                  snapCtx.candidates,
                  { x: true, y: false },
                  { x: startOriginX, y: startOriginY, w: clamped, h: startBoxH },
                )
              : [],
          );
        }
      } else {
        clearActiveSnapLines();
      }
      previewTextBoxDrag(nextExtent);
    };
    const onUp = (ev: PointerEvent) => {
      if (ev.pointerId !== pointerId) return;
      if (!useImageStore.getState().textEdit?.boxDragSnapshot) {
        cleanup();
        return;
      }
      cleanup();
      commitTextBoxDrag();
    };
    const onCancel = (ev: Event) => {
      if ('pointerId' in ev && (ev as PointerEvent).pointerId !== pointerId) return;
      cleanup();
      cancelTextBoxDrag();
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onCancel);
    window.addEventListener('blur', onCancel);
    handleCleanupRef.current = cleanup;
  };

  return (
    <div className={styles.inlineTextLayer}>
      <div
        className={styles.inlineTextBox}
        data-inline-text-box="true"
        data-new={textEdit.isNew ? 'true' : 'false'}
        data-writing-mode={params.writingMode}
        style={{ left: boxLeft, top: boxTop, width: boxWidth, height: boxHeight }}
        onPointerDown={(e) => e.stopPropagation()}
      >
        <span className={styles.inlineTextHint} aria-hidden="true">
          {t.text.inlineHint}
        </span>
        <textarea
          ref={textareaRef}
          className={styles.inlineTextArea}
          data-inline-text-input="true"
          aria-label={t.text.inlineInputLabel}
          placeholder={textEdit.isNew ? t.text.inlinePlaceholder : undefined}
          spellCheck={false}
          value={params.text}
          style={{
            fontSize: `${Math.max(10, params.fontSize * zoom)}px`,
            lineHeight: String(params.lineHeight),
            letterSpacing: `${params.letterSpacing * zoom}px`,
            textAlign:
              params.align === 'center' ? 'center' : params.align === 'end' ? 'right' : 'left',
            writingMode: params.writingMode === 'vertical' ? 'vertical-rl' : 'horizontal-tb',
            textDecoration: textDeco,
            color: textEdit.isNew ? cssColor(fillRgba, colorSpace) : 'transparent',
          }}
          onCompositionStart={() => {
            composingRef.current = true;
          }}
          onCompositionEnd={(e) => {
            composingRef.current = false;
            updateInlineTextParams({ text: e.currentTarget.value });
          }}
          onChange={(e) => {
            updateInlineTextParams({ text: e.target.value });
          }}
          onKeyDown={onTextKeyDown}
        />
        {showResizeHandle && (
          <button
            type="button"
            className={styles.inlineResizeHandle}
            data-text-box-handle="true"
            data-dir={params.writingMode}
            aria-label={t.text.inlineBoxHandleLabel}
            onPointerDown={onResizeHandlePointerDown}
          />
        )}
      </div>
    </div>
  );
}
