import {
  type PointerEvent as ReactPointerEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from 'react';

import { ja } from '../../../i18n/ja';
import { modelMeshUrl, modelOrbitUrl } from '../../../ipc/media';
import { onLibraryReset } from '../../../stores/libraryReset';
import { parseMeshPack } from './meshParser';
import styles from './ModelViewer.module.css';
import { type CameraState, WebGLModelRenderer } from './webglRenderer';

const t = ja.asset;

const DEFAULT_YAW = 30;
const DEFAULT_PITCH = 20;
const DEFAULT_DISTANCE = 3.1;
const MIN_DISTANCE = 1.6;
const MAX_DISTANCE = 6.5;
const MIN_PITCH = -85;
const MAX_PITCH = 85;
const MAX_CANVAS_DIM = 2048;
const ORBIT_DEBOUNCE_MS = 120;

interface CameraPreset {
  id: 'front' | 'side' | 'top' | 'threeQuarter';
  yaw: number;
  pitch: number;
}

const PRESETS: readonly CameraPreset[] = [
  { id: 'front', yaw: 0, pitch: 0 },
  { id: 'side', yaw: 90, pitch: 0 },
  { id: 'top', yaw: 0, pitch: 80 },
  { id: 'threeQuarter', yaw: DEFAULT_YAW, pitch: DEFAULT_PITCH },
];

type ViewerMode = 'loading' | 'webgl' | 'software';

function wrapYaw(deg: number): number {
  let y = ((((deg + 180) % 360) + 360) % 360) - 180;
  if (y === -180) y = 180;
  return Math.round(y * 100) / 100;
}

function clampPitch(deg: number): number {
  return Math.max(MIN_PITCH, Math.min(MAX_PITCH, deg));
}

function clampDistance(dist: number): number {
  return Math.max(MIN_DISTANCE, Math.min(MAX_DISTANCE, dist));
}

function prefersReducedMotion(): boolean {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return false;
  }
  return window.matchMedia('(prefers-reduced-motion: reduce)').matches;
}

function presetLabel(id: CameraPreset['id']): string {
  switch (id) {
    case 'front':
      return t.modelPresetFront;
    case 'side':
      return t.modelPresetSide;
    case 'top':
      return t.modelPresetTop;
    case 'threeQuarter':
      return t.modelPresetThreeQuarter;
  }
}

export interface ModelViewerProps {
  hash: string;
  title: string;
  size?: 'inspector' | 'quickLook';
  className?: string;
}

/**
 * 3D `.glb` インタラクティブビューア（M29-3）。
 * - Primary: カスタム WebGL2 + `KMSH` v1（`gl.texImage2D` 生 RGBA8、`blob:`/`data:` 不使用）
 * - Fallback (Option A): 上限超過（413）・WebGL2 不可・context loss 時は自動で
 *   `/model/{hash}/orbit?yaw=...&pitch=...&w=...` のソフトウェア描画へ切り替える。
 */
export function ModelViewer({ hash, title, size = 'inspector', className }: ModelViewerProps) {
  const stageRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const rendererRef = useRef<WebGLModelRenderer | null>(null);
  const dragRef = useRef<{
    pointerId: number;
    x: number;
    y: number;
    yaw: number;
    pitch: number;
  } | null>(null);
  const debounceTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const [mode, setMode] = useState<ViewerMode>('loading');
  const [fallbackReason, setFallbackReason] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const [camera, setCamera] = useState<CameraState>({
    yawDeg: DEFAULT_YAW,
    pitchDeg: DEFAULT_PITCH,
    distance: DEFAULT_DISTANCE,
    wireframe: false,
  });
  const [autoRotate, setAutoRotate] = useState(false);

  const orbitSize = size === 'quickLook' ? 512 : 384;
  const initialOrbitUrl = modelOrbitUrl(hash, DEFAULT_YAW, DEFAULT_PITCH, orbitSize);
  const [displayedOrbitUrl, setDisplayedOrbitUrl] = useState(initialOrbitUrl);
  const [pendingOrbitUrl, setPendingOrbitUrl] = useState<string | null>(null);
  const [orbitError, setOrbitError] = useState(false);

  const cameraRef = useRef(camera);
  useEffect(() => {
    cameraRef.current = camera;
  }, [camera]);

  const disposeRenderer = useCallback(() => {
    if (rendererRef.current) {
      rendererRef.current.dispose();
      rendererRef.current = null;
    }
  }, []);

  const enterSoftwareMode = useCallback(
    (reason: string) => {
      disposeRenderer();
      setFallbackReason(reason);
      setAutoRotate(false);
      setMode('software');
      setOrbitError(false);
      const cam = cameraRef.current;
      const url = modelOrbitUrl(hash, cam.yawDeg, cam.pitchDeg, orbitSize);
      setPendingOrbitUrl(null);
      setDisplayedOrbitUrl(url);
    },
    [disposeRenderer, hash, orbitSize],
  );

  // WebGL2 初期化・KMSH 取得・GPU アップロード・ライブラリリセット時の即時解放
  useEffect(() => {
    const canvas = canvasRef.current;
    let alive = true;
    const controller = new AbortController();

    const resetSub = onLibraryReset(() => {
      controller.abort();
      disposeRenderer();
    });

    const load = async () => {
      if (!canvas) {
        if (alive) enterSoftwareMode('webgl_unavailable');
        return;
      }

      let renderer: WebGLModelRenderer;
      try {
        renderer = new WebGLModelRenderer(canvas, () => {
          if (alive) {
            enterSoftwareMode('context_lost');
          }
        });
      } catch {
        if (alive) enterSoftwareMode('webgl_unavailable');
        return;
      }
      rendererRef.current = renderer;

      try {
        const res = await fetch(modelMeshUrl(hash), { signal: controller.signal });
        if (!alive) {
          renderer.dispose();
          if (rendererRef.current === renderer) rendererRef.current = null;
          return;
        }
        if (!res.ok) {
          const reason =
            res.status === 413
              ? 'payload_too_large'
              : res.status === 415
                ? 'unsupported'
                : 'fetch_failed';
          enterSoftwareMode(reason);
          return;
        }
        let buffer: ArrayBuffer | null = await res.arrayBuffer();
        if (!alive) {
          buffer = null;
          renderer.dispose();
          if (rendererRef.current === renderer) rendererRef.current = null;
          return;
        }
        const pack = parseMeshPack(buffer);
        renderer.upload(pack);
        // GPU 転送完了後、JS 側のバッファ参照を即時に解放する（NFR-07）
        buffer = null;
        if (!alive) {
          renderer.dispose();
          if (rendererRef.current === renderer) rendererRef.current = null;
          return;
        }
        setFallbackReason(null);
        setMode('webgl');
        renderer.render(cameraRef.current);
      } catch {
        if (controller.signal.aborted || !alive) {
          renderer.dispose();
          if (rendererRef.current === renderer) rendererRef.current = null;
          return;
        }
        enterSoftwareMode('fetch_failed');
      }
    };

    void load();

    return () => {
      alive = false;
      resetSub();
      controller.abort();
      if (debounceTimerRef.current !== null) {
        clearTimeout(debounceTimerRef.current);
        debounceTimerRef.current = null;
      }
      disposeRenderer();
    };
  }, [disposeRenderer, enterSoftwareMode, hash]);

  // WebGL2 再描画
  useEffect(() => {
    if (mode === 'webgl' && rendererRef.current) {
      rendererRef.current.render(camera);
    }
  }, [camera, mode]);

  // HiDPI リサイズ監視（最大 2048px 上限）
  useEffect(() => {
    if (mode !== 'webgl') return;
    const stage = stageRef.current;
    const canvas = canvasRef.current;
    if (!stage || !canvas) return;

    const resize = () => {
      const rect = stage.getBoundingClientRect();
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const w = Math.max(1, Math.min(MAX_CANVAS_DIM, Math.round(rect.width * dpr)));
      const h = Math.max(1, Math.min(MAX_CANVAS_DIM, Math.round(rect.height * dpr)));
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
      }
      rendererRef.current?.render(cameraRef.current);
    };

    resize();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(resize);
    observer.observe(stage);
    return () => observer.disconnect();
  }, [mode]);

  // 自動回転（既定オフ、prefers-reduced-motion 時は無効）
  useEffect(() => {
    if (!autoRotate || mode !== 'webgl' || prefersReducedMotion()) {
      return;
    }
    let rafId = 0;
    let last = performance.now();
    const tick = (now: number) => {
      const dt = Math.min(0.1, Math.max(0, (now - last) / 1000));
      last = now;
      if (!dragRef.current) {
        setCamera((prev) => ({
          ...prev,
          yawDeg: wrapYaw(prev.yawDeg + dt * 24),
        }));
      }
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(rafId);
  }, [autoRotate, mode]);

  // 非パッシブ wheel リスナーでステージ内スクロールズームを処理する
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage || mode !== 'webgl') return;
    const onWheel = (event: WheelEvent) => {
      event.preventDefault();
      const factor = event.deltaY > 0 ? 1.08 : 0.92;
      setCamera((prev) => ({
        ...prev,
        distance: clampDistance(prev.distance * factor),
      }));
    };
    stage.addEventListener('wheel', onWheel, { passive: false });
    return () => stage.removeEventListener('wheel', onWheel);
  }, [mode]);

  const queueOrbitUrl = useCallback(
    (yaw: number, pitch: number, immediate: boolean) => {
      const next = modelOrbitUrl(hash, yaw, pitch, orbitSize);
      if (debounceTimerRef.current !== null) {
        clearTimeout(debounceTimerRef.current);
        debounceTimerRef.current = null;
      }
      const dispatch = () => {
        setOrbitError(false);
        setPendingOrbitUrl((prev) => {
          if (next === displayedOrbitUrl) return null;
          return prev === next ? prev : next;
        });
      };
      if (immediate) {
        dispatch();
      } else {
        debounceTimerRef.current = setTimeout(dispatch, ORBIT_DEBOUNCE_MS);
      }
    },
    [displayedOrbitUrl, hash, orbitSize],
  );

  const handlePointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture?.(e.pointerId);
    dragRef.current = {
      pointerId: e.pointerId,
      x: e.clientX,
      y: e.clientY,
      yaw: camera.yawDeg,
      pitch: camera.pitchDeg,
    };
    setDragging(true);
  };

  const handlePointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== e.pointerId) return;
    const dx = e.clientX - drag.x;
    const dy = e.clientY - drag.y;
    const nextYaw = wrapYaw(drag.yaw - dx * 0.45);
    const nextPitch = clampPitch(drag.pitch + dy * 0.45);
    setCamera((prev) => ({
      ...prev,
      yawDeg: nextYaw,
      pitchDeg: nextPitch,
    }));
    if (mode === 'software') {
      queueOrbitUrl(nextYaw, nextPitch, false);
    }
  };

  const handlePointerUp = (e: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== e.pointerId) return;
    e.currentTarget.releasePointerCapture?.(e.pointerId);
    dragRef.current = null;
    setDragging(false);
    if (mode === 'software') {
      queueOrbitUrl(cameraRef.current.yawDeg, cameraRef.current.pitchDeg, true);
    }
  };

  const applyAngle = (yaw: number, pitch: number, distance?: number) => {
    const nextYaw = wrapYaw(yaw);
    const nextPitch = clampPitch(pitch);
    setCamera((prev) => ({
      ...prev,
      yawDeg: nextYaw,
      pitchDeg: nextPitch,
      distance: distance !== undefined ? clampDistance(distance) : prev.distance,
    }));
    if (mode === 'software') {
      queueOrbitUrl(nextYaw, nextPitch, true);
    }
  };

  const resetCamera = () => {
    applyAngle(DEFAULT_YAW, DEFAULT_PITCH, DEFAULT_DISTANCE);
  };

  const fallbackTooltip =
    (fallbackReason && t.modelFallbackReasons[fallbackReason]) || t.modelFallbackDefault;
  const isQuickLook = size === 'quickLook';
  const reducedMotion = prefersReducedMotion();

  return (
    <div
      className={`${styles.viewer}${isQuickLook ? ` ${styles.viewerQuickLook}` : ''}${className ? ` ${className}` : ''}`}
    >
      <div
        ref={stageRef}
        className={`${styles.stage}${isQuickLook ? ` ${styles.stageQuickLook}` : ''}`}
        data-dragging={dragging ? 'true' : undefined}
        data-mode={mode}
        role="img"
        aria-label={t.modelViewerLabel(title)}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={handlePointerUp}
        onPointerCancel={handlePointerUp}
        onDoubleClick={resetCamera}
      >
        {/* WebGL2 canvas（ソフトウェアフォールバック時は非表示のまま維持せず破棄済み） */}
        {mode !== 'software' && (
          <canvas ref={canvasRef} className={styles.canvas} data-testid="model-webgl-canvas" />
        )}

        {mode === 'loading' && <div className={styles.statusOverlay}>{t.modelLoading}</div>}

        {mode === 'software' && (
          <>
            {!orbitError ? (
              <img
                src={displayedOrbitUrl}
                alt={t.modelViewerLabel(title)}
                className={styles.orbitImage}
                draggable={false}
                data-testid="model-orbit-image"
                onError={() => setOrbitError(true)}
              />
            ) : (
              <div className={styles.statusOverlay}>{t.modelOrbitError}</div>
            )}
            {/* 次アングルの先読み（読み込み完了後に表示 URL を差し替えてフリッカーを防ぐ） */}
            {pendingOrbitUrl && pendingOrbitUrl !== displayedOrbitUrl && (
              <img
                src={pendingOrbitUrl}
                alt=""
                aria-hidden="true"
                hidden
                data-testid="model-orbit-preload"
                onLoad={() => {
                  setDisplayedOrbitUrl(pendingOrbitUrl);
                  setPendingOrbitUrl(null);
                  setOrbitError(false);
                }}
                onError={() => {
                  setPendingOrbitUrl(null);
                }}
              />
            )}
            <span
              className={styles.badge}
              title={fallbackTooltip}
              data-testid="model-software-badge"
            >
              {t.modelSoftwareBadge}
            </span>
          </>
        )}
      </div>

      <div
        className={`${styles.toolbar}${isQuickLook ? ` ${styles.toolbarQuickLook}` : ''}`}
        role="group"
        aria-label={t.modelViewerControls}
      >
        {PRESETS.map((preset) => (
          <button
            key={preset.id}
            type="button"
            className={styles.chip}
            onClick={() => applyAngle(preset.yaw, preset.pitch)}
          >
            {presetLabel(preset.id)}
          </button>
        ))}
        <button type="button" className={styles.chip} onClick={resetCamera}>
          {t.modelReset}
        </button>
        {mode === 'webgl' && (
          <>
            <button
              type="button"
              className={styles.chip}
              aria-pressed={camera.wireframe}
              onClick={() => setCamera((prev) => ({ ...prev, wireframe: !prev.wireframe }))}
            >
              {t.modelWireframe}
            </button>
            {!reducedMotion && (
              <button
                type="button"
                className={styles.chip}
                aria-pressed={autoRotate}
                onClick={() => setAutoRotate((prev) => !prev)}
              >
                {t.modelAutoRotate}
              </button>
            )}
          </>
        )}
      </div>
    </div>
  );
}
