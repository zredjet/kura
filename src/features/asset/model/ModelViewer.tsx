import {
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
} from 'react';

import { KindArt } from '../../../components/KindArt/KindArt';
import { jaLibrary } from '../../../i18n/ja/library';
import { modelMeshUrl, modelOrbitUrl } from '../../../ipc/media';
import { onLibraryReset } from '../../../stores/libraryReset';
import { useThemeStore } from '../../../stores/themeStore';
import { parseMeshPack } from './meshParser';
import styles from './ModelViewer.module.css';
import { type CameraState, WebGLModelRenderer, wireColorForBackground } from './webglRenderer';

const t = jaLibrary.asset;

const DEFAULT_YAW = 30;
const DEFAULT_PITCH = 20;
const DEFAULT_DISTANCE = 3.1;
const MIN_DISTANCE = 1.6;
const MAX_DISTANCE = 6.5;
const MIN_PITCH = -85;
const MAX_PITCH = 85;
const MAX_CANVAS_DIM = 2048;
const ORBIT_DEBOUNCE_MS = 120;
const RETRY_DELAYS_MS = [250, 600] as const;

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

type ViewerMode = 'loading' | 'webgl' | 'software' | 'unsupported';

interface PendingOrbit {
  seq: number;
  url: string;
  attempt: number;
}

function defaultCamera(): CameraState {
  return {
    yawDeg: DEFAULT_YAW,
    pitchDeg: DEFAULT_PITCH,
    distance: DEFAULT_DISTANCE,
    wireframe: false,
  };
}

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

function sleepAbortable(ms: number, signal: AbortSignal): Promise<boolean> {
  if (signal.aborted) return Promise.resolve(false);
  return new Promise((resolve) => {
    const timer = setTimeout(() => {
      signal.removeEventListener('abort', onAbort);
      resolve(true);
    }, ms);
    const onAbort = () => {
      clearTimeout(timer);
      resolve(false);
    };
    signal.addEventListener('abort', onAbort, { once: true });
  });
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
  /** `asset.model.unsupported` が非空なら `/mesh`・`/orbit` を呼ばずに非対応の終端状態へ入る。 */
  unsupported?: readonly string[];
  className?: string;
}

/**
 * 3D `.glb` インタラクティブビューア（M29-3）。
 * - Primary: カスタム WebGL2 + `KMSH` v1（`gl.texImage2D` 生 RGBA8、`blob:`/`data:` 不使用）
 * - Fallback (Option A): 上限超過（413）・混雑（503 再試行後）・WebGL2 不可・context loss 時は自動で
 *   `/model/{hash}/orbit?yaw=...&pitch=...&w=...` のソフトウェア描画へ切り替える。
 * - Unsupported (415 / `unsupported` prop): `/orbit` へは進まず非対応の終端状態を表示する。
 */
export function ModelViewer({
  hash,
  title,
  size = 'inspector',
  unsupported,
  className,
}: ModelViewerProps) {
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
  const orbitSeqRef = useRef(0);
  const retryCountRef = useRef(0);

  const canvasBg = useThemeStore((s) => s.canvasBg);
  const resolvedTheme = useThemeStore((s) => s.resolved);
  const themeRevision = useThemeStore((s) => s.themeRevision);
  const wireColor = wireColorForBackground(canvasBg, resolvedTheme);
  const wireColorRef = useRef(wireColor);
  useEffect(() => {
    wireColorRef.current = wireColor;
  }, [wireColor]);

  const orbitSize = size === 'quickLook' ? 512 : 384;
  const orbitSizeRef = useRef(orbitSize);
  useEffect(() => {
    orbitSizeRef.current = orbitSize;
  }, [orbitSize]);

  const hasUnsupportedProp = Boolean(unsupported && unsupported.length > 0);
  const modelKey = `${hash}:${hasUnsupportedProp ? 1 : 0}`;
  const [activeKey, setActiveKey] = useState(modelKey);
  const [mode, setMode] = useState<ViewerMode>(hasUnsupportedProp ? 'unsupported' : 'loading');
  const [fallbackReason, setFallbackReason] = useState<string | null>(
    hasUnsupportedProp ? 'unsupported' : null,
  );
  const [dragging, setDragging] = useState(false);
  const [camera, setCamera] = useState<CameraState>(defaultCamera);
  const [autoRotate, setAutoRotate] = useState(false);

  const initialOrbitUrl = modelOrbitUrl(hash, DEFAULT_YAW, DEFAULT_PITCH, orbitSize);
  const [displayedOrbitUrl, setDisplayedOrbitUrl] = useState(initialOrbitUrl);
  const displayedOrbitUrlRef = useRef(initialOrbitUrl);
  const [pendingOrbit, setPendingOrbit] = useState<PendingOrbit | null>(null);
  const [orbitError, setOrbitError] = useState(false);

  // hash や unsupported が変わったら render 中に同期リセット（エフェクト内 setState を避ける）
  if (activeKey !== modelKey) {
    setActiveKey(modelKey);
    setMode(hasUnsupportedProp ? 'unsupported' : 'loading');
    setFallbackReason(hasUnsupportedProp ? 'unsupported' : null);
    setDragging(false);
    setCamera(defaultCamera());
    setAutoRotate(false);
    setOrbitError(false);
    setPendingOrbit(null);
    setDisplayedOrbitUrl(initialOrbitUrl);
  }

  const cameraRef = useRef(camera);
  useEffect(() => {
    cameraRef.current = camera;
  }, [camera]);

  const clearOrbitTimer = useCallback(() => {
    if (debounceTimerRef.current !== null) {
      clearTimeout(debounceTimerRef.current);
      debounceTimerRef.current = null;
    }
  }, []);

  const disposeRenderer = useCallback(() => {
    if (rendererRef.current) {
      rendererRef.current.dispose();
      rendererRef.current = null;
    }
  }, []);

  const enterUnsupportedMode = useCallback(() => {
    clearOrbitTimer();
    orbitSeqRef.current += 1;
    disposeRenderer();
    setPendingOrbit(null);
    setOrbitError(false);
    setAutoRotate(false);
    setFallbackReason('unsupported');
    setMode('unsupported');
  }, [clearOrbitTimer, disposeRenderer]);

  const enterSoftwareMode = useCallback(
    (reason: string) => {
      clearOrbitTimer();
      orbitSeqRef.current += 1;
      disposeRenderer();
      setFallbackReason(reason);
      setAutoRotate(false);
      setMode('software');
      setOrbitError(false);
      const cam = cameraRef.current;
      const url = modelOrbitUrl(hash, cam.yawDeg, cam.pitchDeg, orbitSizeRef.current);
      displayedOrbitUrlRef.current = url;
      setDisplayedOrbitUrl(url);
      setPendingOrbit(null);
    },
    [clearOrbitTimer, disposeRenderer, hash],
  );

  // WebGL2 初期化・KMSH 取得（503 有界再試行・415 終端非対応）・GPU アップロード・ライブラリリセット時の即時解放
  useEffect(() => {
    const resetCam = defaultCamera();
    cameraRef.current = resetCam;
    const baseOrbit = modelOrbitUrl(hash, DEFAULT_YAW, DEFAULT_PITCH, orbitSizeRef.current);
    displayedOrbitUrlRef.current = baseOrbit;
    orbitSeqRef.current += 1;

    if (hasUnsupportedProp) {
      clearOrbitTimer();
      disposeRenderer();
      return;
    }

    const canvas = canvasRef.current;
    let alive = true;
    const controller = new AbortController();

    const resetSub = onLibraryReset(() => {
      alive = false;
      controller.abort();
      clearOrbitTimer();
      orbitSeqRef.current += 1;
      setPendingOrbit(null);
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
          if (!alive) return;
          alive = false;
          controller.abort();
          clearOrbitTimer();
          orbitSeqRef.current += 1;
          setPendingOrbit(null);
          enterSoftwareMode('context_lost');
        });
      } catch {
        if (alive) enterSoftwareMode('webgl_unavailable');
        return;
      }
      rendererRef.current = renderer;

      try {
        let res: Response | null = null;
        for (let attempt = 0; ; attempt += 1) {
          res = await fetch(modelMeshUrl(hash), { signal: controller.signal });
          if (!alive || controller.signal.aborted || rendererRef.current !== renderer) {
            renderer.dispose();
            if (rendererRef.current === renderer) rendererRef.current = null;
            return;
          }
          if (res.status === 503 && attempt < RETRY_DELAYS_MS.length) {
            const ok = await sleepAbortable(RETRY_DELAYS_MS[attempt] ?? 250, controller.signal);
            if (!ok || !alive || rendererRef.current !== renderer) {
              renderer.dispose();
              if (rendererRef.current === renderer) rendererRef.current = null;
              return;
            }
            continue;
          }
          break;
        }
        if (!res.ok) {
          if (res.status === 415) {
            enterUnsupportedMode();
            return;
          }
          const reason =
            res.status === 413 ? 'payload_too_large' : res.status === 503 ? 'busy' : 'fetch_failed';
          enterSoftwareMode(reason);
          return;
        }
        let buffer: ArrayBuffer | null = await res.arrayBuffer();
        if (!alive || controller.signal.aborted || rendererRef.current !== renderer) {
          buffer = null;
          renderer.dispose();
          if (rendererRef.current === renderer) rendererRef.current = null;
          return;
        }
        const pack = parseMeshPack(buffer);
        renderer.upload(pack);
        // GPU 転送完了後、JS 側のバッファ参照を即時に解放する（NFR-07）
        buffer = null;
        if (!alive || controller.signal.aborted || rendererRef.current !== renderer) {
          renderer.dispose();
          if (rendererRef.current === renderer) rendererRef.current = null;
          return;
        }
        setFallbackReason(null);
        setMode('webgl');
        renderer.render(cameraRef.current, wireColorRef.current);
      } catch {
        if (controller.signal.aborted || !alive || rendererRef.current !== renderer) {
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
      clearOrbitTimer();
      disposeRenderer();
    };
  }, [
    clearOrbitTimer,
    disposeRenderer,
    enterSoftwareMode,
    enterUnsupportedMode,
    hash,
    hasUnsupportedProp,
  ]);

  // WebGL2 再描画（背景・テーマ変更時のワイヤーフレーム線色追従を含む）
  useEffect(() => {
    if (mode === 'webgl' && rendererRef.current) {
      rendererRef.current.render(camera, wireColor);
    }
  }, [camera, mode, themeRevision, wireColor]);

  // HiDPI リサイズ監視（最大 2048px・均一倍率で縦横比を厳密に保持）
  useEffect(() => {
    if (mode !== 'webgl') return;
    const stage = stageRef.current;
    const canvas = canvasRef.current;
    if (!stage || !canvas) return;

    const resize = () => {
      const rect = stage.getBoundingClientRect();
      const dpr = Math.min(2, window.devicePixelRatio || 1);
      const cssW = Math.max(1, rect.width);
      const cssH = Math.max(1, rect.height);
      const scale = Math.min(dpr, MAX_CANVAS_DIM / Math.max(cssW, cssH));
      const w = Math.max(1, Math.round(cssW * scale));
      const h = Math.max(1, Math.round(cssH * scale));
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
      }
      rendererRef.current?.render(cameraRef.current, wireColorRef.current);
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
        const nextCam = {
          ...cameraRef.current,
          yawDeg: wrapYaw(cameraRef.current.yawDeg + dt * 24),
        };
        cameraRef.current = nextCam;
        setCamera(nextCam);
      }
      rafId = requestAnimationFrame(tick);
    };
    rafId = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(rafId);
  }, [autoRotate, mode]);

  // 非パッシブ wheel リスナー（横スクロール deltaY === 0 は無視、大きさに応じた滑らかなズーム）
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage || mode !== 'webgl') return;
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY === 0) return;
      event.preventDefault();
      const deltaPx =
        event.deltaMode === 1
          ? event.deltaY * 16
          : event.deltaMode === 2
            ? event.deltaY * 240
            : event.deltaY;
      const clamped = Math.max(-240, Math.min(240, deltaPx));
      const factor = Math.exp(clamped * 0.0025);
      const nextCam = {
        ...cameraRef.current,
        distance: clampDistance(cameraRef.current.distance * factor),
      };
      cameraRef.current = nextCam;
      setCamera(nextCam);
    };
    stage.addEventListener('wheel', onWheel, { passive: false });
    return () => stage.removeEventListener('wheel', onWheel);
  }, [mode]);

  const queueOrbitUrl = useCallback(
    (yaw: number, pitch: number, immediate: boolean, forceRetry = false) => {
      const next = modelOrbitUrl(hash, yaw, pitch, orbitSizeRef.current);
      clearOrbitTimer();
      orbitSeqRef.current += 1;
      const seq = orbitSeqRef.current;
      const dispatch = () => {
        if (seq !== orbitSeqRef.current) return;
        if (!forceRetry && next === displayedOrbitUrlRef.current) {
          setPendingOrbit(null);
          return;
        }
        const attempt = forceRetry ? ++retryCountRef.current : retryCountRef.current;
        setPendingOrbit({ seq, url: next, attempt });
      };
      if (immediate) {
        dispatch();
      } else {
        debounceTimerRef.current = setTimeout(dispatch, ORBIT_DEBOUNCE_MS);
      }
    },
    [clearOrbitTimer, hash],
  );

  const handlePointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (e.button !== 0 || mode === 'unsupported') return;
    e.currentTarget.setPointerCapture?.(e.pointerId);
    dragRef.current = {
      pointerId: e.pointerId,
      x: e.clientX,
      y: e.clientY,
      yaw: cameraRef.current.yawDeg,
      pitch: cameraRef.current.pitchDeg,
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
    const nextCam = { ...cameraRef.current, yawDeg: nextYaw, pitchDeg: nextPitch };
    cameraRef.current = nextCam;
    setCamera(nextCam);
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
    if (mode === 'unsupported') return;
    const nextYaw = wrapYaw(yaw);
    const nextPitch = clampPitch(pitch);
    const nextCam = {
      ...cameraRef.current,
      yawDeg: nextYaw,
      pitchDeg: nextPitch,
      distance: distance !== undefined ? clampDistance(distance) : cameraRef.current.distance,
    };
    cameraRef.current = nextCam;
    setCamera(nextCam);
    if (mode === 'software') {
      queueOrbitUrl(nextYaw, nextPitch, true);
    }
  };

  const resetCamera = () => {
    applyAngle(DEFAULT_YAW, DEFAULT_PITCH, DEFAULT_DISTANCE);
  };

  const retryOrbit = () => {
    const cam = cameraRef.current;
    queueOrbitUrl(cam.yawDeg, cam.pitchDeg, true, true);
  };

  const handleKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (mode !== 'webgl' && mode !== 'software') return;
    if (e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
    const step = 15;
    switch (e.key) {
      case 'ArrowLeft':
        e.preventDefault();
        e.stopPropagation();
        applyAngle(cameraRef.current.yawDeg + step, cameraRef.current.pitchDeg);
        break;
      case 'ArrowRight':
        e.preventDefault();
        e.stopPropagation();
        applyAngle(cameraRef.current.yawDeg - step, cameraRef.current.pitchDeg);
        break;
      case 'ArrowUp':
        e.preventDefault();
        e.stopPropagation();
        applyAngle(cameraRef.current.yawDeg, cameraRef.current.pitchDeg + step);
        break;
      case 'ArrowDown':
        e.preventDefault();
        e.stopPropagation();
        applyAngle(cameraRef.current.yawDeg, cameraRef.current.pitchDeg - step);
        break;
      default:
        break;
    }
  };

  const fallbackTooltip =
    (fallbackReason && t.modelFallbackReasons[fallbackReason]) || t.modelFallbackDefault;
  const isQuickLook = size === 'quickLook';
  const reducedMotion = prefersReducedMotion();

  return (
    <div
      className={`${styles.viewer}${isQuickLook ? ` ${styles.viewerQuickLook}` : ''}${className ? ` ${className}` : ''}`}
      role="region"
      aria-label={t.modelViewerLabel(title)}
    >
      {/* eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions */}
      <div
        ref={stageRef}
        className={`${styles.stage}${isQuickLook ? ` ${styles.stageQuickLook}` : ''}`}
        data-dragging={dragging ? 'true' : undefined}
        data-mode={mode}
        role="application"
        tabIndex={mode === 'webgl' || mode === 'software' ? 0 : -1}
        aria-label={t.modelViewerLabel(title)}
        onKeyDown={handleKeyDown}
        onMouseDown={(e) => e.preventDefault()}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={handlePointerUp}
        onPointerCancel={handlePointerUp}
        onDoubleClick={resetCamera}
      >
        {/* canvas は常時マウントして hash 切替時の webgl_unavailable 固着を防ぐ */}
        <canvas
          ref={canvasRef}
          className={styles.canvas}
          hidden={mode === 'software' || mode === 'unsupported'}
          data-testid="model-webgl-canvas"
        />

        {mode === 'loading' && (
          <div className={styles.statusOverlay}>
            <span className={styles.statusCard}>{t.modelLoading}</span>
          </div>
        )}

        {mode === 'unsupported' && (
          <div className={styles.statusOverlay} data-testid="model-unsupported-view">
            <div className={styles.statusCard}>
              <KindArt kind="model" className={styles.unsupportedArt} />
              <p className={styles.unsupportedMessage}>{t.modelFallbackReasons.unsupported}</p>
            </div>
          </div>
        )}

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
              <div
                className={`${styles.statusOverlay} ${styles.statusOverlayInteractive}`}
                data-testid="model-orbit-error"
              >
                <div className={styles.statusCard}>
                  <span>{t.modelOrbitError}</span>
                  <button
                    type="button"
                    className={`${styles.chip} ${styles.retryButton}`}
                    onClick={retryOrbit}
                  >
                    {t.modelRetry}
                  </button>
                </div>
              </div>
            )}
            {/* 次アングルの先読み（seq 一致時のみ反映して遅延応答の逆戻りを防ぐ） */}
            {pendingOrbit && (
              <img
                key={`${pendingOrbit.seq}:${pendingOrbit.attempt}:${pendingOrbit.url}`}
                src={pendingOrbit.url}
                alt=""
                aria-hidden="true"
                hidden
                data-testid="model-orbit-preload"
                onLoad={() => {
                  if (pendingOrbit.seq !== orbitSeqRef.current) return;
                  displayedOrbitUrlRef.current = pendingOrbit.url;
                  setDisplayedOrbitUrl(pendingOrbit.url);
                  setPendingOrbit(null);
                  setOrbitError(false);
                }}
                onError={() => {
                  if (pendingOrbit.seq !== orbitSeqRef.current) return;
                  setPendingOrbit(null);
                  setOrbitError(true);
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

      {mode !== 'unsupported' && (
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
                onClick={() => {
                  const nextCam = { ...cameraRef.current, wireframe: !cameraRef.current.wireframe };
                  cameraRef.current = nextCam;
                  setCamera(nextCam);
                }}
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
      )}
    </div>
  );
}
