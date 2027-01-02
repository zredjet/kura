import { useEffect, useReducer } from 'react';

import { editor } from '../../../i18n/ja/editor';
import { useEditorStore } from '../editorStore';
import styles from './Overlays.module.css';
import { editorController, removeSamPoint, useImageStore } from './imageStore';
import { useToolStore } from './toolStore';
import { toScreen } from './viewMath';

const t = editor;

/**
 * AI クリック選択（Core ML SAM 2.1 tiny。M32b-3）の正例（+）／負例（−）ピンオーバーレイ。
 *
 * - `tool === 'sam'` かつ `samPoints.length > 0` の間だけ表示し、`CanvasController` 購読でズーム／パンへ 60fps 追従する。
 * - ピンをクリックするとその指定点を取り除いて再推論する（最後の 1 点なら選択範囲も解除）。
 */
export function SamOverlay() {
  const tool = useToolStore((s) => s.tool);
  const samPoints = useImageStore((s) => s.samPoints);
  const mlBusy = useImageStore((s) => s.mlBusy !== null);
  const openId = useEditorStore((s) => s.openId);
  const [, redraw] = useReducer((n: number) => n + 1, 0);

  const active = tool === 'sam' && samPoints.length > 0;

  useEffect(() => (active ? editorController()?.subscribe(redraw) : undefined), [openId, active]);

  if (!active) return null;
  const controller = editorController();
  if (!controller) return null;

  return (
    <div
      className={styles.samOverlay}
      data-sam-overlay="true"
      role="group"
      aria-label={t.ml.samOverlayLabel}
    >
      {samPoints.map((pt, index) => {
        const pos = toScreen(controller.transform, { x: pt.x, y: pt.y, w: 0, h: 0 });
        const label = pt.positive
          ? t.ml.samPinRemovePos(String(index + 1))
          : t.ml.samPinRemoveNeg(String(index + 1));
        return (
          <button
            key={`${index}:${pt.x}:${pt.y}:${pt.positive ? 1 : 0}`}
            type="button"
            className={styles.samPin}
            data-sam-pin={pt.positive ? 'positive' : 'negative'}
            data-sam-pin-index={index}
            style={{ left: pos.x, top: pos.y }}
            aria-label={label}
            title={label}
            disabled={mlBusy}
            onPointerDown={(e) => {
              e.stopPropagation();
            }}
            onClick={(e) => {
              e.stopPropagation();
              if (!mlBusy) void removeSamPoint(index);
            }}
            onContextMenu={(e) => {
              e.preventDefault();
              e.stopPropagation();
            }}
          >
            <span aria-hidden="true">{pt.positive ? '+' : '−'}</span>
          </button>
        );
      })}
    </div>
  );
}
