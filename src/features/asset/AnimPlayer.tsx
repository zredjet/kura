import {
  type HTMLAttributes,
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';

import { Select } from '../../components/Select/Select';
import { ChevronLeftIcon } from '../../components/icons/ChevronLeftIcon';
import { ChevronRightIcon } from '../../components/icons/ChevronRightIcon';
import { ExportIcon } from '../../components/icons/ExportIcon';
import { PauseIcon } from '../../components/icons/PauseIcon';
import { PlayIcon } from '../../components/icons/PlayIcon';
import { jaLibrary } from '../../i18n/ja/library';
import type { AnimDto } from '../../ipc/asset';
import { animUrl } from '../../ipc/media';
import { type AlphaKind, checkerFor, pixelFit } from '../../lib/asset/pixel';
import {
  type AnimTag,
  type Cell,
  clampAnimDelta,
  effectiveDuration,
  FPS_PRESETS,
  frameAt,
  MAX_CUSTOM_FPS,
  MIN_CUSTOM_FPS,
  rebaseElapsed,
  SPEED_OPTIONS,
  startOfStep,
  stripCell,
  summarizeTag,
  track,
  wrapTime,
} from '../../lib/asset/timeline';
import { formatCount } from '../../lib/format';
import { isImeKey } from '../../lib/ime';
import { controlOwnsKey, isTextEntry } from '../../lib/keys';
import { registerQuickLookAnim } from '../library/quickLookMedia';
import styles from './Asset.module.css';
import { secondsText } from './describe';

const t = jaLibrary.asset;

/** 幅を測れないとき（測る前・jsdom）の枠の幅：インスペクタの内容の幅。 */
const FALLBACK_WIDTH = 272;
/** インスペクタのプレビューの枠の高さ（Inspector.module.css の .preview と同じ）。 */
const FRAME_HEIGHT = 220;
/** 枠を広げる（クイックルック）ときに、高さを測れないときの高さ。 */
const FALLBACK_FILL_HEIGHT = 480;

/** FPS セレクタのモード。 */
type FpsMode = 'source' | 'preset' | 'custom';

/** 回すコマの元（ストリップの PNG か、格子を切る元の画像）。 */
export interface AnimSource {
  url: string;
  /** 1 コマの大きさ（キャンバス・セル）。 */
  canvasW: number;
  canvasH: number;
  frameCount: number;
  /** コマの長さ（ms。0 は 100ms として描く）。 */
  durations: readonly number[];
  tags: readonly AnimTag[];
  /** コマ f を切り出す元の矩形。 */
  rect(frame: number): Cell;
}

/** item_anim_get のストリップ（キャンバスの大きさのセルを行ごとに左から cols 個ずつ並べた PNG）。 */
export function stripSource(anim: AnimDto): AnimSource {
  return {
    url: animUrl(anim.hash, anim.rev),
    canvasW: anim.canvasW,
    canvasH: anim.canvasH,
    frameCount: anim.frameCount,
    durations: anim.durations,
    tags: anim.tags,
    rect: (f) => ({
      ...stripCell(f, anim.cols, anim.canvasW, anim.canvasH),
      w: anim.canvasW,
      h: anim.canvasH,
    }),
  };
}

/** 格子のシート（元の画像からセルを切る。格子のシートのその場のプレビュー）。 */
export function gridSource(url: string, cells: readonly Cell[], frameMs: number): AnimSource {
  const first = cells[0];
  return {
    url,
    canvasW: first?.w ?? 0,
    canvasH: first?.h ?? 0,
    frameCount: cells.length,
    durations: cells.map(() => frameMs),
    tags: [],
    rect: (f) => cells[f] ?? first ?? { x: 0, y: 0, w: 0, h: 0 },
  };
}

/** 時刻と描く時刻（テストでダミーの時計にする）。 */
export interface AnimClock {
  now(): number;
  request(cb: () => void): number;
  cancel(id: number): void;
}

const realClock: AnimClock = {
  now: () => performance.now(),
  request: (cb) => requestAnimationFrame(cb),
  cancel: (id) => cancelAnimationFrame(id),
};

/** コマを canvas に描く（元の矩形を canvas いっぱいに）。補間しないときは最近傍。 */
export type DrawFrame = (
  canvas: HTMLCanvasElement,
  image: CanvasImageSource,
  src: Cell,
  smoothing: boolean,
) => void;

export const drawFrame: DrawFrame = (canvas, image, src, smoothing) => {
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  ctx.imageSmoothingEnabled = smoothing;
  ctx.clearRect(0, 0, canvas.width, canvas.height);
  ctx.drawImage(image, src.x, src.y, src.w, src.h, 0, 0, canvas.width, canvas.height);
};

/** 画像を読む（decode を待つ）。 */
export async function loadImage(url: string): Promise<CanvasImageSource> {
  const img = new Image();
  img.src = url;
  await img.decode();
  return img;
}

/** 「視差効果を減らす」がオンか。 */
export function prefersReducedMotion(): boolean {
  return typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia('(prefers-reduced-motion: reduce)').matches
    : false;
}

/** 表示の大きさ（CSS px）と補間するか。ドット絵は枠に収まる最大の整数倍（装置の画素で）、ほかは広げない。 */
export function displaySize(
  w: number,
  h: number,
  boxW: number,
  boxH: number,
  dpr: number,
  pixelArt: boolean,
): { width: number; height: number; smoothing: boolean } {
  if (!(w > 0 && h > 0 && boxW > 0 && boxH > 0)) {
    return { width: 0, height: 0, smoothing: true };
  }
  if (pixelArt) {
    const fit = pixelFit(w, h, boxW, boxH, dpr);
    return { width: fit.width, height: fit.height, smoothing: !fit.integer };
  }
  const s = Math.min(1, boxW / w, boxH / h);
  return { width: w * s, height: h * s, smoothing: true };
}

/** タグの 1 周合計時間を ms または 秒で読みやすく表記する。 */
export function formatTagDuration(ms: number): string {
  const rounded = Math.max(0, Math.round(ms));
  return rounded < 1000
    ? t.tagDurationMs(formatCount(rounded))
    : t.tagDurationSec(secondsText(rounded));
}

function parseCustomFps(raw: string): number | null {
  const trimmed = raw.trim();
  if (!/^\d+(?:\.\d+)?$/.test(trimmed)) return null;
  const n = Number(trimmed);
  if (!Number.isFinite(n) || n < MIN_CUSTOM_FPS || n > MAX_CUSTOM_FPS) return null;
  return n;
}

/** 操作の行に足す属性（シアター：位置の class と、シアターの操作と一緒に隠す・出すための data-chrome・ポインタの出入り）。 */
export type AnimControlsProps = HTMLAttributes<HTMLDivElement> & { 'data-chrome'?: string };

/** テストで差し込む関数（時計・描く関数・画像を読む API・動きを減らす設定・装置の画素の比）。省けば本物。 */
export type AnimPlayerHooks = Pick<
  AnimPlayerProps,
  'clock' | 'draw' | 'load' | 'reducedMotion' | 'dpr'
>;

interface AnimPlayerProps {
  source: AnimSource;
  /** ドット絵の実効値（広げるときだけ最近傍・整数倍）。 */
  pixelArt: boolean;
  /** 解析の透過（二値・半透明なら市松模様を敷く）。 */
  alpha: AlphaKind | null;
  /** 初めに選ぶタグ（素材の設定の animTag）。外部更新にも追従する。 */
  initialTag?: string | null;
  /** 永続化失敗時のロールバックなど、同一 `initialTag` でも強制再同期したいときに増やすバージョン番号。 */
  syncVersion?: number;
  /** タグ永続化が進行中の間、古い外部 `initialTag` で楽観表示を上書きしないためのガード。 */
  ignoreExternalTagSync?: boolean;
  /** タグ選択が変わったときの永続化コールバック（null は「すべてのコマ」）。 */
  onTagChange?: (tagName: string | null) => void;
  /** 連番 PNG 書き出しダイアログを開くコールバック（現在のアクティブタグを渡す）。 */
  onExportSequence?: (activeTag: string | null) => void;
  /** クイックルック／トリアージでグローバルの `,` / `.` コマ送りを登録するか。 */
  registerQuickLookKeys?: boolean;
  /** 最小構成の操作行だけを出す（格子のシートの小さなプレビュー用）。 */
  compact?: boolean;
  /** 枠の高さ（CSS px）。'fill' は親いっぱいに広げて測る（クイックルック・シアター）。 */
  frameHeight?: number | 'fill';
  /** 操作の行に足す属性（シアター）。 */
  controls?: AnimControlsProps;
  /** テスト用：時計・描く関数・画像を読む API・動きを減らす設定・装置の画素の比。 */
  clock?: AnimClock;
  draw?: DrawFrame;
  load?: (url: string) => Promise<CanvasImageSource>;
  reducedMotion?: boolean;
  dpr?: number;
}

/**
 * アニメのプレビュー（design.md §3.1・M29-2）：canvas の drawImage でコマを描く（隣のコマがにじまない）。
 * 経過時間のアキュムレータから `frameAt` でコマを決め、速度倍率（0.25×〜2×）・固定 FPS 上書きの変更時は
 * 現在ステップの経過率を保ったまま時間軸をリベースする。フレームスクラバー、タグ情報（範囲・向き・合計時間）の
 * 表示と永続化、`,` / `.` による一時停止＋1 コマ送りに対応する。
 */
export function AnimPlayer({
  source,
  pixelArt,
  alpha,
  initialTag = null,
  syncVersion = 0,
  ignoreExternalTagSync = false,
  onTagChange,
  onExportSequence,
  registerQuickLookKeys = false,
  compact = false,
  frameHeight = FRAME_HEIGHT,
  controls,
  clock = realClock,
  draw = drawFrame,
  load = loadImage,
  reducedMotion = prefersReducedMotion(),
  dpr = typeof window === 'undefined' ? 1 : window.devicePixelRatio || 1,
}: AnimPlayerProps) {
  const frameRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const fill = frameHeight === 'fill';
  // 測る前は仮の大きさで描く（measured は偽。市松模様は測ってから敷く）
  const [box, setBox] = useState({
    w: FALLBACK_WIDTH,
    h: fill ? FALLBACK_FILL_HEIGHT : frameHeight,
    measured: false,
  });
  const [image, setImage] = useState<{ url: string; image: CanvasImageSource | null } | null>(null);
  const [tagName, setTagName] = useState<string | null>(() =>
    source.tags.some((tag) => tag.name === initialTag) ? initialTag : null,
  );
  const [speed, setSpeed] = useState<number>(1);
  const [fpsMode, setFpsMode] = useState<FpsMode>('source');
  const [presetFps, setPresetFps] = useState<number>(12);
  /** 確定済みのカスタム FPS（編集中の一時的な不正入力では維持される）。 */
  const [customFps, setCustomFps] = useState<number>(12);
  const [customFpsText, setCustomFpsText] = useState<string>('12');
  const [playing, setPlaying] = useState(!reducedMotion);
  const [step, setStep] = useState(0);
  /** 経過時間のアキュムレータ：現在のトラック上経過時間（elapsed）と前回更新時刻（lastNow）。 */
  const clockRef = useRef({ elapsed: 0, lastNow: clock.now() });

  const tagNameRef = useRef(tagName);
  useLayoutEffect(() => {
    tagNameRef.current = tagName;
  });

  // 外部（クイックルック⇔インスペクタ間同期・保存失敗ロールバック）で initialTag / syncVersion が変わったら追従する。
  // 既に同じタグを表示中（自ペインの保存確定など）の場合は再生位置をコマ 0 へ戻さない。
  const prevSync = useRef({ initialTag, syncVersion });
  useEffect(() => {
    if (ignoreExternalTagSync) return;
    if (
      prevSync.current.initialTag === initialTag &&
      prevSync.current.syncVersion === syncVersion
    ) {
      return;
    }
    prevSync.current = { initialTag, syncVersion };
    const resolved =
      initialTag !== null && source.tags.some((x) => x.name === initialTag) ? initialTag : null;
    const currentResolved =
      tagNameRef.current !== null && source.tags.some((x) => x.name === tagNameRef.current)
        ? tagNameRef.current
        : null;
    if (resolved === currentResolved) {
      return;
    }
    setTagName(resolved);
    clockRef.current = { elapsed: 0, lastNow: clock.now() };
    setStep(0);
  }, [initialTag, syncVersion, ignoreExternalTagSync, source.tags, clock]);

  // 永続化されていたタグがファイルに存在しなくなった場合は安全に「すべてのコマ」へフォールバックする
  const tag = tagName !== null ? source.tags.find((x) => x.name === tagName) : undefined;
  const effectiveTagName = tag?.name ?? null;

  const fixedFps: number | null =
    fpsMode === 'source' ? null : fpsMode === 'preset' ? presetFps : customFps;

  const tr = useMemo(
    () => track(source.durations, tag, { speed, fixedFps }),
    [source.durations, tag, speed, fixedFps],
  );
  const moving = playing && tr.steps.length > 1;
  const clampedStep = tr.steps.length > 0 ? Math.min(step, tr.steps.length - 1) : 0;

  const loadRef = useRef(load);
  useEffect(() => {
    loadRef.current = load;
  });
  useEffect(() => {
    let alive = true;
    loadRef.current(source.url).then(
      (img) => {
        if (alive) setImage({ url: source.url, image: img });
      },
      () => {
        if (alive) setImage({ url: source.url, image: null });
      },
    );
    return () => {
      alive = false;
    };
  }, [source.url]);
  const ready = image?.url === source.url ? image.image : undefined;

  useEffect(() => {
    const el = frameRef.current;
    if (!el) return;
    const observer = new ResizeObserver((entries) => {
      const rect = entries[0]?.contentRect;
      if (rect && rect.width > 0 && rect.height > 0) {
        setBox({ w: rect.width, h: rect.height, measured: true });
      }
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const boxH = fill ? box.h : frameHeight;
  const size = displaySize(source.canvasW, source.canvasH, box.w, boxH, dpr, pixelArt);
  const paint = useCallback(
    (frame: number) => {
      const canvas = canvasRef.current;
      if (canvas && ready) {
        draw(canvas, ready, source.rect(frame), size.smoothing);
      }
    },
    [ready, draw, source, size.smoothing],
  );

  // 回している間：rAF の経過時間（バックグラウンド復帰などの巨大値はクランプ）を積算してコマを決める
  useEffect(() => {
    if (!ready || !moving) {
      return;
    }
    let id = 0;
    let lastFrame = -1;
    let lastStep = -1;
    const tick = () => {
      const now = clock.now();
      const dt = clampAnimDelta(now - clockRef.current.lastNow);
      clockRef.current.lastNow = now;
      if (tr.period > 0) {
        clockRef.current.elapsed = wrapTime(clockRef.current.elapsed + dt, tr.period);
      } else {
        clockRef.current.elapsed = 0;
      }
      const { frame, step: s } = frameAt(tr, clockRef.current.elapsed);
      if (frame !== lastFrame) {
        lastFrame = frame;
        paint(frame);
      }
      if (s !== lastStep) {
        lastStep = s;
        setStep(s);
      }
      id = clock.request(tick);
    };
    id = clock.request(tick);
    return () => clock.cancel(id);
    // 大きさが変わると canvas が消えるので、回し直して描き直す
  }, [ready, moving, tr, paint, clock, size.width, size.height]);

  // 止めている間：選んでいる位置のコマ（大きさが変わったら描き直す）
  const shownFrame = tr.steps[clampedStep] ?? tr.steps[0] ?? 0;
  useEffect(() => {
    if (ready && !moving) {
      paint(shownFrame);
    }
  }, [ready, moving, shownFrame, paint, size.width, size.height]);

  // 時計インスタンスが変わったときの初期化
  useEffect(() => {
    clockRef.current = { elapsed: 0, lastNow: clock.now() };
  }, [clock]);

  const liveRef = useRef({ tr, moving, step: clampedStep, clock });
  useLayoutEffect(() => {
    liveRef.current = { tr, moving, step: clampedStep, clock };
  });

  const togglePlay = useCallback(() => {
    const live = liveRef.current;
    const now = live.clock.now();
    if (live.moving) {
      const dt = clampAnimDelta(now - clockRef.current.lastNow);
      const nextElapsed = clockRef.current.elapsed + dt;
      clockRef.current = { elapsed: nextElapsed, lastNow: now };
      setStep(frameAt(live.tr, nextElapsed).step);
      setPlaying(false);
    } else {
      clockRef.current.lastNow = now;
      setPlaying(true);
    }
  }, []);

  const stepBy = useCallback((delta: number): boolean => {
    const live = liveRef.current;
    const n = live.tr.steps.length;
    if (n < 2) return false;
    const now = live.clock.now();
    let curStep = live.step;
    if (live.moving) {
      const dt = clampAnimDelta(now - clockRef.current.lastNow);
      curStep = frameAt(live.tr, clockRef.current.elapsed + dt).step;
    }
    const next = (((curStep + delta) % n) + n) % n;
    clockRef.current = { elapsed: startOfStep(live.tr, next), lastNow: now };
    setPlaying(false);
    setStep(next);
    return true;
  }, []);

  const scrubTo = useCallback((nextStep: number) => {
    const live = liveRef.current;
    const n = live.tr.steps.length;
    if (n === 0) return;
    const target = Math.max(0, Math.min(n - 1, Math.trunc(nextStep)));
    clockRef.current = { elapsed: startOfStep(live.tr, target), lastNow: live.clock.now() };
    setPlaying(false);
    setStep(target);
  }, []);

  // クイックルック／トリアージでグローバル `,` / `.` コマ送りを受け取る
  useEffect(() => {
    if (!registerQuickLookKeys) return;
    return registerQuickLookAnim({
      step: (dir) => stepBy(dir),
      togglePlay,
    });
  }, [registerQuickLookKeys, stepBy, togglePlay]);

  const applyTimingRebase = (nextSpeed: number, nextFixedFps: number | null) => {
    const now = clock.now();
    const dt = moving ? clampAnimDelta(now - clockRef.current.lastNow) : 0;
    const currentElapsed = clockRef.current.elapsed + dt;
    const nextTrack = track(source.durations, tag, { speed: nextSpeed, fixedFps: nextFixedFps });
    const rebased = rebaseElapsed(tr, currentElapsed, nextTrack);
    clockRef.current = { elapsed: rebased, lastNow: now };
    setStep(frameAt(nextTrack, rebased).step);
  };

  const changeSpeed = (value: string) => {
    const nextSpeed = Number(value);
    if (!Number.isFinite(nextSpeed) || nextSpeed <= 0) return;
    applyTimingRebase(nextSpeed, fixedFps);
    setSpeed(nextSpeed);
  };

  const changeFpsSelect = (value: string) => {
    if (value === 'source') {
      applyTimingRebase(speed, null);
      setFpsMode('source');
      return;
    }
    if (value === 'custom') {
      applyTimingRebase(speed, customFps);
      setCustomFpsText(String(customFps));
      setFpsMode('custom');
      return;
    }
    const fps = Number(value);
    if (!Number.isFinite(fps) || fps <= 0) return;
    applyTimingRebase(speed, fps);
    setPresetFps(fps);
    setFpsMode('preset');
  };

  const changeCustomFps = (raw: string) => {
    setCustomFpsText(raw);
    const parsed = parseCustomFps(raw);
    if (parsed !== null) {
      applyTimingRebase(speed, parsed);
      setCustomFps(parsed);
    }
  };

  const commitCustomFpsOnBlur = () => {
    if (parseCustomFps(customFpsText) === null) {
      setCustomFpsText(String(customFps));
    }
  };

  const chooseTag = (name: string) => {
    const next = name === '' ? null : name;
    setTagName(next);
    clockRef.current = { elapsed: 0, lastNow: clock.now() };
    setStep(0);
    onTagChange?.(next);
  };

  const handleControlsKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    controls?.onKeyDown?.(e);
    if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return;
    if (isImeKey(e.nativeEvent) || isTextEntry(e.target) || controlOwnsKey(e.target, e.key)) return;
    if (e.key === ',' || e.key === '.') {
      if (stepBy(e.key === ',' ? -1 : 1)) {
        e.preventDefault();
      }
    }
  };

  // MediaImage と同じ規則（アニメは画像だけ）。枠を測るまでは表示の大きさが分からないので敷かない
  const checker = checkerFor(
    'image',
    alpha,
    box.measured ? { w: size.width, h: size.height } : null,
  );

  const tagOptions = useMemo(
    () => [
      { value: '', label: t.allFrames },
      ...source.tags.map((x) => {
        const s = summarizeTag(source.durations, x);
        const range = t.tagRange(formatCount(s.fromFrame), formatCount(s.toFrame));
        const dir = t.tagDirections[s.direction] ?? s.direction;
        const dur = formatTagDuration(s.durationMs);
        return { value: x.name, label: t.tagOptionLabel(x.name, range, dir, dur) };
      }),
    ],
    [source.tags, source.durations],
  );

  const activeTagSummary = useMemo(() => {
    if (!tag) return null;
    const s = summarizeTag(source.durations, tag);
    return t.tagSummaryText(
      t.tagRange(formatCount(s.fromFrame), formatCount(s.toFrame)),
      t.tagDirections[s.direction] ?? s.direction,
      formatTagDuration(s.durationMs),
    );
  }, [tag, source.durations]);

  const speedOptions = useMemo(
    () => SPEED_OPTIONS.map((v) => ({ value: String(v), label: t.speedMultiplier(String(v)) })),
    [],
  );

  const fpsOptions = useMemo(
    () => [
      { value: 'source', label: t.fpsSource },
      ...FPS_PRESETS.map((v) => ({ value: String(v), label: t.fpsPreset(String(v)) })),
      { value: 'custom', label: t.fpsCustom },
    ],
    [],
  );

  const fpsSelectValue =
    fpsMode === 'source' ? 'source' : fpsMode === 'custom' ? 'custom' : String(presetFps);

  const rawFrameMs = effectiveDuration(source.durations[shownFrame] ?? 0);
  const displayedFrameMs = Math.round(fixedFps !== null ? 1000 / fixedFps : rawFrameMs);
  const framePosText = t.framePosition(formatCount(shownFrame + 1), formatCount(source.frameCount));
  const frameDurationText = t.frameDurationMs(formatCount(displayedFrameMs));

  return (
    <>
      <div
        ref={frameRef}
        className={fill ? `${styles.frame} ${styles.fill}` : styles.frame}
        style={fill ? undefined : { height: frameHeight }}
      >
        {ready === null ? (
          <p className={styles.note}>{t.animFailed}</p>
        ) : (
          <canvas
            ref={canvasRef}
            className={[styles.canvas, checker ? styles.checker : ''].filter(Boolean).join(' ')}
            width={Math.max(1, Math.round(size.width * dpr))}
            height={Math.max(1, Math.round(size.height * dpr))}
            style={{ width: size.width, height: size.height }}
            data-render={size.smoothing ? 'auto' : 'pixelated'}
            data-checker={checker ? 'true' : undefined}
          />
        )}
      </div>
      <div
        role="toolbar"
        aria-label={t.anim}
        {...controls}
        onKeyDown={handleControlsKeyDown}
        className={[
          compact ? styles.controlsCompact : styles.controls,
          fill && !controls?.className ? styles.fillControls : '',
          controls?.className,
        ]
          .filter(Boolean)
          .join(' ')}
      >
        <button
          type="button"
          className={styles.roundButton}
          aria-label={moving ? t.pause : t.play}
          onClick={togglePlay}
          disabled={tr.steps.length < 2}
        >
          {moving ? <PauseIcon size={12} /> : <PlayIcon size={12} />}
        </button>
        {!moving && tr.steps.length > 1 && (
          <>
            <button
              type="button"
              className={styles.stepButton}
              aria-label={t.previousFrame}
              onClick={() => stepBy(-1)}
            >
              <ChevronLeftIcon size={12} strokeWidth={2} />
            </button>
            <button
              type="button"
              className={styles.stepButton}
              aria-label={t.nextFrame}
              onClick={() => stepBy(1)}
            >
              <ChevronRightIcon size={12} strokeWidth={2} />
            </button>
          </>
        )}
        <span className={styles.position} aria-live="off">
          {framePosText}
        </span>
        {!compact && (
          <span className={styles.frameDuration} aria-live="off">
            {frameDurationText}
          </span>
        )}
        {!compact && source.tags.length > 0 && (
          <Select
            className={styles.tagSelect}
            aria-label={t.tag}
            value={effectiveTagName ?? ''}
            options={tagOptions}
            onChange={chooseTag}
          />
        )}

        {!compact && tr.steps.length > 1 && (
          <div className={styles.scrubberRow}>
            <input
              type="range"
              className={styles.scrubber}
              min={0}
              max={tr.steps.length - 1}
              step={1}
              value={clampedStep}
              aria-label={t.frameScrubber}
              aria-valuetext={t.frameScrubberValue(framePosText, frameDurationText)}
              onChange={(e) => scrubTo(Number(e.target.value))}
            />
          </div>
        )}

        {!compact && activeTagSummary && (
          <p className={styles.tagSummary} data-testid="anim-tag-summary">
            {activeTagSummary}
          </p>
        )}

        {!compact && (tr.steps.length > 1 || onExportSequence) && (
          <div className={styles.timingRow}>
            {tr.steps.length > 1 && (
              <>
                <Select
                  className={styles.timingSelect}
                  aria-label={t.speed}
                  value={String(speed)}
                  options={speedOptions}
                  onChange={changeSpeed}
                />
                <Select
                  className={styles.timingSelect}
                  aria-label={t.fps}
                  value={fpsSelectValue}
                  options={fpsOptions}
                  onChange={changeFpsSelect}
                />
                {fpsMode === 'custom' && (
                  <input
                    type="number"
                    className={styles.customFpsInput}
                    min={MIN_CUSTOM_FPS}
                    max={MAX_CUSTOM_FPS}
                    step="any"
                    value={customFpsText}
                    aria-label={t.fpsCustomInput}
                    onChange={(e) => changeCustomFps(e.target.value)}
                    onBlur={commitCustomFpsOnBlur}
                  />
                )}
              </>
            )}
            {onExportSequence && (
              <button
                type="button"
                className={styles.exportSeqButton}
                aria-label={t.exportSequence}
                title={t.exportSequence}
                onClick={() => onExportSequence(effectiveTagName)}
              >
                <ExportIcon size={12} />
                <span>{t.exportSequenceShort}</span>
              </button>
            )}
          </div>
        )}
      </div>
    </>
  );
}
