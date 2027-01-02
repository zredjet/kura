import { useEffect, useRef, useState } from 'react';

import { ChevronDownIcon } from '../../../../components/icons/ChevronDownIcon';
import { ChevronRightIcon } from '../../../../components/icons/ChevronRightIcon';
import { editorCore } from '../../../../i18n/ja/editor/core';
import { useThemeStore } from '../../../../stores/themeStore';
import { setHistogramOpen, useImageStore } from '../imageStore';
import styles from './Widgets.module.css';
import { drawHistogramCanvas } from './widgetUtils';

const t = editorCore.histogram;

type HistMode = 'rgb' | 'luma';

/** 黒つぶれ・白飛び率（%）を小数 1 桁で整形する。 */
export function clipPercent(bins: number, count: number): { text: string; clipped: boolean } {
  if (count <= 0 || bins <= 0) return { text: '0.0%', clipped: false };
  const pct = (bins / count) * 100;
  return { text: `${pct.toFixed(1)}%`, clipped: pct >= 0.1 };
}

/**
 * 右パネル上部に固定するスリム出力ヒストグラム（M19 段 7）：
 * - 既定で展開、見出しボタンで 1 行に折りたたみ、`localStorage`（`kura.editor.histogramOpen`）に保持。
 * - 折りたたみ中は `histogramEdit` を呼ばない（`imageStore.ts` と連動）。
 * - `RGB`｜`輝度` 切替と左右の黒つぶれ・白飛び % を表示する。
 */
export function HistogramBox() {
  const open = useImageStore((s) => s.histogramOpen);
  const hist = useImageStore((s) => s.histogram);
  const themeRevision = useThemeStore((s) => s.themeRevision);
  const [mode, setMode] = useState<HistMode>('rgb');
  const canvasRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    if (!open) return;
    const canvas = canvasRef.current;
    if (!canvas) return;
    drawHistogramCanvas(canvas, hist, mode);
  }, [open, hist, mode, themeRevision]);

  const lowBins = !hist
    ? 0
    : mode === 'luma'
      ? (hist.y[0] ?? 0)
      : Math.max(hist.r[0] ?? 0, hist.g[0] ?? 0, hist.b[0] ?? 0);
  const highBins = !hist
    ? 0
    : mode === 'luma'
      ? (hist.y[255] ?? 0)
      : Math.max(hist.r[255] ?? 0, hist.g[255] ?? 0, hist.b[255] ?? 0);
  const low = clipPercent(lowBins, hist?.count ?? 0);
  const high = clipPercent(highBins, hist?.count ?? 0);

  return (
    <section className={styles.histBox} aria-label={t.title}>
      <div className={styles.histHead}>
        <button
          type="button"
          className={styles.histToggle}
          aria-expanded={open}
          aria-label={t.toggleLabel}
          onClick={() => setHistogramOpen(!open)}
        >
          {open ? (
            <ChevronDownIcon size={12} strokeWidth={2} />
          ) : (
            <ChevronRightIcon size={12} strokeWidth={2} />
          )}
          <span>{t.title}</span>
        </button>
        {open && (
          <div className={styles.seg} role="group" aria-label={t.mode}>
            <button
              type="button"
              className={styles.segBtn}
              aria-pressed={mode === 'rgb'}
              onClick={() => setMode('rgb')}
            >
              {t.rgb}
            </button>
            <button
              type="button"
              className={styles.segBtn}
              aria-pressed={mode === 'luma'}
              onClick={() => setMode('luma')}
            >
              {t.luma}
            </button>
          </div>
        )}
      </div>
      {open && (
        <div className={styles.histBody}>
          <canvas
            ref={canvasRef}
            className={styles.histCanvas}
            width={560}
            height={120}
            role="img"
            aria-label={t.canvasLabel}
          />
          <span
            className={`${styles.clipInd} ${styles.clipLeft}`}
            data-clipped={low.clipped ? 'true' : 'false'}
            title={t.shadowClip(low.text)}
          >
            <span className={styles.clipDot} aria-hidden="true" />
            <span>{low.text}</span>
          </span>
          <span
            className={`${styles.clipInd} ${styles.clipRight}`}
            data-clipped={high.clipped ? 'true' : 'false'}
            title={t.highlightClip(high.text)}
          >
            <span>{high.text}</span>
            <span className={styles.clipDot} aria-hidden="true" />
          </span>
        </div>
      )}
    </section>
  );
}
