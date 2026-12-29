import { useEffect, useReducer } from 'react';

import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import { cssColor } from './color';
import { editorController, useImageStore } from './imageStore';
import { useToolStore } from './toolStore';
import { toScreen } from './viewMath';

/**
 * グラデーションドラッグ中の始点—終点ライン＆カラーストップハンドル表示（M23 段 5）。
 * `pointer-events: none` の軽量 SVG で 60fps 追従し、`Esc`／確定で即消去する。
 */
export function GradientOverlay() {
  const openId = useEditorStore((s) => s.openId);
  const draft = useImageStore((s) => s.gradientDraft);
  const compare = useImageStore((s) => s.compare);
  const colorSpace = useImageStore((s) => s.view?.colorSpace ?? 'srgb');
  const stops = useToolStore((s) => s.gradientStops);

  const [, redraw] = useReducer((n: number) => n + 1, 0);

  useEffect(
    () => (draft !== null ? editorController()?.subscribe(redraw) : undefined),
    [openId, draft],
  );

  if (!draft || compare !== null) return null;
  const controller = editorController();
  if (!controller) return null;

  const p1 = toScreen(controller.transform, {
    x: draft.start[0] / 256,
    y: draft.start[1] / 256,
    w: 0,
    h: 0,
  });
  const p2 = toScreen(controller.transform, {
    x: draft.end[0] / 256,
    y: draft.end[1] / 256,
    w: 0,
    h: 0,
  });
  const radius = Math.hypot(p2.x - p1.x, p2.y - p1.y);

  return (
    <svg className={styles.gradientOverlay} data-gradient-overlay={draft.kind} aria-hidden="true">
      {draft.kind === 'radial' && radius > 1 && (
        <>
          <circle
            cx={p1.x}
            cy={p1.y}
            r={radius}
            fill="none"
            stroke="var(--selection-stroke-dark)"
            strokeWidth={2.5}
            strokeDasharray="5 5"
          />
          <circle
            cx={p1.x}
            cy={p1.y}
            r={radius}
            fill="none"
            stroke="var(--selection-stroke-light)"
            strokeWidth={1.2}
            strokeDasharray="5 5"
          />
        </>
      )}
      <line
        x1={p1.x}
        y1={p1.y}
        x2={p2.x}
        y2={p2.y}
        stroke="var(--selection-stroke-dark)"
        strokeWidth={3}
        strokeLinecap="round"
      />
      <line
        x1={p1.x}
        y1={p1.y}
        x2={p2.x}
        y2={p2.y}
        stroke="var(--selection-stroke-light)"
        strokeWidth={1.4}
        strokeLinecap="round"
      />
      {stops.map((st, idx) => {
        const frac = st.pos / 65_535;
        const hx = p1.x + (p2.x - p1.x) * frac;
        const hy = p1.y + (p2.y - p1.y) * frac;
        const isEnd = idx === 0 || idx === stops.length - 1;
        const r = isEnd ? 6.5 : 4.5;
        return (
          <g key={`${idx}-${st.pos}`}>
            <circle
              cx={hx}
              cy={hy}
              r={r + 1}
              fill="none"
              stroke="var(--selection-stroke-dark)"
              strokeWidth={1.5}
            />
            <circle
              cx={hx}
              cy={hy}
              r={r}
              fill={cssColor(st.color, colorSpace)}
              stroke="var(--selection-stroke-light)"
              strokeWidth={1.6}
            />
          </g>
        );
      })}
    </svg>
  );
}
