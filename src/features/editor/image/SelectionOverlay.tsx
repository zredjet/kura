import { useLayoutEffect, useRef } from 'react';

import { useThemeStore } from '../../../stores/themeStore';
import styles from './Overlays.module.css';
import { useEditorStore } from '../editorStore';
import { editorController, type ImageEditorState, useImageStore } from './imageStore';
import {
  drawSelectionOverlay,
  resolveSelectionColors,
  type SelectionOverlayColors,
  SelectionTileCache,
} from './selectionDraw';

/** 動く点線のアニメーション速度（CSS px / 秒）。 */
const ANTS_SPEED_PX_PER_SEC = 18;
/** 点線 1 周期（白 4px + 黒 4px = 8px）。 */
const ANTS_PERIOD_PX = 8;

function safeDpr(): number {
  const d = typeof window !== 'undefined' ? window.devicePixelRatio : 1;
  return Number.isFinite(d) && d > 0 ? d : 1;
}

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

/** 動く点線（60fps rAF）を回すべき状態か（ノードオーバーレイ表示・ブラシで直す・筆仮描き単独・比較ホールド・切り抜き・遠近の補正中は回さない）。 */
function needsAntsAnimation(st: ImageEditorState, reduced: boolean): boolean {
  if (reduced || st.compare !== null || st.crop !== null || st.perspective !== null) return false;
  if (st.nodeMaskOverlay !== null || st.maskPaintMode !== null) return false;
  if (st.selection?.active && !st.selection.empty) return true;
  return st.selectionDraft !== null && st.selectionDraft.kind !== 'brush';
}

/**
 * 選択範囲専用のオーバーレイ `<canvas>`（M21 段 5。`pointer-events: none`）。
 *
 * - 単一の `useLayoutEffect([openId, session])` 内で `SelectionTileCache` 生成・購読・サイズ同期・描画を完結し、
 *   初回マウントや `openId` 切替の実行順バグを防ぐ（C1）。
 * - `draft` や選択更新はストア購読で受け、毎ポインタ移動で `ResizeObserver` / `rAF` / `phase` を破棄しない（C2）。
 * - `sizeCanvas()` は初回マウントと `ResizeObserver` 通知時のみ実行し、60fps ループ内の強制リフローを排除する（C2）。
 * - 比較ホールド（`\` / `⇧\`）中・切り抜き枠（`C`）中・遠近の補正（`⇧C`）中はキャッシュを保持したまま視覚のみ一時非表示にする。
 * - `prefers-reduced-motion: reduce` では `requestAnimationFrame` を回さず静止した白黒 2 重破線を描画する。
 */
export function SelectionOverlay() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const colorsRef = useRef<SelectionOverlayColors | null>(null);
  const openId = useEditorStore((s) => s.openId);
  const session = useEditorStore((s) => s.session);
  const suppressed = useImageStore(
    (s) => s.compare !== null || s.crop !== null || s.perspective !== null,
  );

  useLayoutEffect(() => {
    const canvas = canvasRef.current;
    const controller = editorController();
    if (!canvas || !controller) return;

    const host = canvas.parentElement;
    if (!host) return;

    const cache = new SelectionTileCache();
    const nodeMaskCache = new SelectionTileCache();
    let cssWidth = 0;
    let cssHeight = 0;
    let currentDpr = safeDpr();
    let phase = 0;
    let lastTs = 0;
    let rafId: number | null = null;
    let loadRafId: number | null = null;
    let reduced = prefersReducedMotion();

    const sizeCanvas = () => {
      const r = host.getBoundingClientRect();
      currentDpr = safeDpr();
      cssWidth = Math.max(1, r.width);
      cssHeight = Math.max(1, r.height);
      const w = Math.max(1, Math.round(cssWidth * currentDpr));
      const h = Math.max(1, Math.round(cssHeight * currentDpr));
      if (canvas.width !== w) canvas.width = w;
      if (canvas.height !== h) canvas.height = h;
    };

    const ensureColors = (): SelectionOverlayColors => {
      if (!colorsRef.current) colorsRef.current = resolveSelectionColors(canvas);
      return colorsRef.current;
    };

    const imageSizeOf = (st: ImageEditorState) => {
      const img = controller.imageModel;
      if (img) return { w: img.w, h: img.h };
      if (st.view) return { w: st.view.fullWidth, h: st.view.fullHeight };
      return { w: 0, h: 0 };
    };

    const paint = () => {
      const ctx = canvas.getContext('2d');
      if (!ctx) return;
      const st = useImageStore.getState();
      if (st.compare !== null || st.crop !== null || st.perspective !== null) {
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.clearRect(0, 0, canvas.width, canvas.height);
        return;
      }
      drawSelectionOverlay({
        ctx,
        width: canvas.width,
        height: canvas.height,
        dpr: currentDpr,
        transform: controller.transform,
        imageSize: imageSizeOf(st),
        selection: st.selection,
        draft: st.selectionDraft,
        maskOverlay: st.maskOverlay,
        maskOverlayTone: st.maskOverlayTone,
        cache,
        nodeMaskView: st.nodeMaskOverlay?.view ?? null,
        nodeMaskCache,
        colors: ensureColors(),
        dashOffset: reduced ? 0 : phase,
      });
    };

    // 複数タイル到着を 1 回の requestAnimationFrame へ合流させる（C2）
    const scheduleTilePaint = () => {
      if (rafId !== null || loadRafId !== null) return;
      loadRafId = requestAnimationFrame(() => {
        loadRafId = null;
        paint();
      });
    };

    const syncCache = () => {
      const st = useImageStore.getState();
      const vp = {
        transform: controller.transform,
        stageCss: { w: cssWidth, h: cssHeight },
        imageSize: imageSizeOf(st),
      };
      const nodeView = st.nodeMaskOverlay?.view ?? null;
      cache.sync(session, st.selection, scheduleTilePaint, vp);
      nodeMaskCache.syncMaskView(session, nodeView, scheduleTilePaint, vp);
    };

    const stopLoop = () => {
      if (rafId !== null) {
        cancelAnimationFrame(rafId);
        rafId = null;
      }
      lastTs = 0;
    };

    const startLoop = () => {
      if (rafId !== null || !needsAntsAnimation(useImageStore.getState(), reduced)) return;
      const tick = (ts: number) => {
        rafId = null;
        if (!needsAntsAnimation(useImageStore.getState(), reduced)) {
          lastTs = 0;
          return;
        }
        if (lastTs > 0) {
          const dt = Math.min(0.1, (ts - lastTs) / 1000);
          phase = (phase + dt * ANTS_SPEED_PX_PER_SEC) % ANTS_PERIOD_PX;
        }
        lastTs = ts;
        paint();
        if (needsAntsAnimation(useImageStore.getState(), reduced)) {
          rafId = requestAnimationFrame(tick);
        }
      };
      rafId = requestAnimationFrame(tick);
    };

    const syncAnimation = (st: ImageEditorState) => {
      if (needsAntsAnimation(st, reduced)) startLoop();
      else stopLoop();
    };

    // 初回マウント：サイズ測定 → タイル同期 → 初回描画 → 必要ならアニメーション起動
    sizeCanvas();
    syncCache();
    paint();
    syncAnimation(useImageStore.getState());

    const unsubStore = useImageStore.subscribe((st, prev) => {
      const changed =
        st.selection !== prev.selection ||
        st.selectionDraft !== prev.selectionDraft ||
        st.maskOverlay !== prev.maskOverlay ||
        st.maskOverlayTone !== prev.maskOverlayTone ||
        st.nodeMaskOverlay !== prev.nodeMaskOverlay ||
        st.compare !== prev.compare ||
        st.crop !== prev.crop ||
        st.view !== prev.view;
      if (!changed) return;
      if (
        st.selection !== prev.selection ||
        st.nodeMaskOverlay !== prev.nodeMaskOverlay ||
        st.view !== prev.view
      ) {
        syncCache();
      }
      syncAnimation(st);
      paint();
    });

    const unsubController = controller.subscribe(() => {
      syncCache();
      paint();
    });

    const unsubTheme = useThemeStore.subscribe((st, prev) => {
      if (st.themeRevision === prev.themeRevision) return;
      colorsRef.current = null;
      paint();
    });

    const observer = new ResizeObserver(() => {
      sizeCanvas();
      syncCache();
      paint();
    });
    observer.observe(host);

    const mq =
      typeof window !== 'undefined' && typeof window.matchMedia === 'function'
        ? window.matchMedia('(prefers-reduced-motion: reduce)')
        : null;
    const onMotionChange = (e: MediaQueryListEvent) => {
      reduced = e.matches;
      if (reduced) {
        stopLoop();
        phase = 0;
        paint();
      } else {
        syncAnimation(useImageStore.getState());
      }
    };
    mq?.addEventListener?.('change', onMotionChange);

    return () => {
      stopLoop();
      if (loadRafId !== null) {
        cancelAnimationFrame(loadRafId);
        loadRafId = null;
      }
      unsubStore();
      unsubController();
      unsubTheme();
      observer.disconnect();
      mq?.removeEventListener?.('change', onMotionChange);
      cache.clear();
      nodeMaskCache.clear();
    };
  }, [openId, session]);

  return (
    <canvas
      ref={canvasRef}
      className={styles.selectionCanvas}
      data-selection-overlay=""
      data-suppressed={suppressed ? 'true' : undefined}
      aria-hidden="true"
    />
  );
}
