import { type ReactNode, useEffect, useMemo, useRef, useState } from 'react';

import { useScrub } from '../../components/SeekBar/useScrub';
import { jaLibrary } from '../../i18n/ja/library';
import { peaksUrl } from '../../ipc/media';
import {
  columns,
  parsePeaks,
  type Peaks,
  pickLevel,
  regionX,
  waveformPath,
} from '../../lib/asset/peaks';
import styles from './Asset.module.css';

/** 幅を測れないとき（測る前・jsdom）の幅：インスペクタの内容の幅（300 − 14 × 2）。 */
const FALLBACK_WIDTH = 272;
/** viewBox の高さ（表示の高さは CSS の --h-waveform。縦は伸ばして描く）。 */
const VIEW_HEIGHT = 48;

/** 描く関数（テストで差し替える）。 */
export interface FrameClock {
  request(cb: () => void): number;
  cancel(id: number): void;
}

const realFrames: FrameClock = {
  request: (cb) => requestAnimationFrame(cb),
  cancel: (id) => cancelAnimationFrame(id),
};

async function fetchPeaks(url: string): Promise<ArrayBuffer | null> {
  const res = await fetch(url);
  return res.ok ? res.arrayBuffer() : null;
}

interface WaveformViewProps {
  hash: string;
  /** 読み直すきっかけ（解析の時刻など。解析が終わってからレベルのファイルができる）。 */
  version?: number | string | null;
  /** ループの区間 [始まり, 終わり)（フレーム）。 */
  loop: readonly [number, number] | null;
  /** 試聴中なら、鳴っている元のファイルの位置（フレーム）を返す。 */
  position?: (() => number | null) | null;
  /** 再生している位置（秒）を返す（クイックルックの <audio> の currentTime。波形のレベルのレートでフレームにする）。 */
  positionSeconds?: (() => number | null) | null;
  /** 再生している位置（ms。シアターのプレーヤーの位置。波形のレベルのレートでフレームにする）。 */
  positionMs?: number | null;
  /** 大きさを変えるとき（クイックルックなど。既定は高さ --h-waveform、幅いっぱい）。 */
  className?: string;
  /** レベルのファイルがない・読んでいる間に出すもの（シアターの飾りの波形）。既定は何も出さない。 */
  fallback?: ReactNode;
  /**
   * 押した位置・ドラッグでシークする（ms。クイックルック・シアター。ADR-230）。波形のレベルを読めたときだけ効き、飛び先は位置の
   * 線と同じレベルのフレームとレートからの逆算（終わりの手前で止める）。渡さなければ見るだけ（インスペクタ）。
   */
  onSeek?: (ms: number) => void;
  /** ドラッグを始めた・終えた（再生を止めて戻すのは呼ぶ側）。 */
  onScrubStart?: () => void;
  onScrubEnd?: () => void;
  /** テスト用：レベルのファイルを読む API・描く時刻・装置の画素の比。 */
  load?: (url: string) => Promise<ArrayBuffer | null>;
  frames?: FrameClock;
  dpr?: number;
}

/**
 * 波形（design.md §3.1「波形」）：`/peaks/{hash}` のレベルから、列ごとの縦の線を SVG で描く（チャンネルはまとめて 1 本、
 * 色は currentColor）。ループの区間は `--loop-region` の矩形と両端の 1px の `--accent` の線、試聴中の位置は 1.5px の線。
 * レベルのファイルがない（解析の前・失敗）ときは何も描かない。`onSeek` があれば押す・ドラッグでシークする（ADR-230。
 * ⌥ で 1/10 の速さ。フォーカスは取らず、キーはシークバーに任せる）。
 */
export function WaveformView({
  hash,
  version = null,
  loop,
  position = null,
  positionSeconds = null,
  positionMs = null,
  className,
  fallback = null,
  onSeek,
  onScrubStart,
  onScrubEnd,
  load = fetchPeaks,
  frames: clock = realFrames,
  dpr = typeof window === 'undefined' ? 1 : window.devicePixelRatio || 1,
}: WaveformViewProps) {
  const ref = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(FALLBACK_WIDTH);
  const [peaks, setPeaks] = useState<{ key: string; peaks: Peaks | null } | null>(null);
  const [playhead, setPlayhead] = useState<number | null>(null);
  const key = `${hash}:${String(version)}`;
  const loadRef = useRef(load);
  useEffect(() => {
    loadRef.current = load;
  });

  useEffect(() => {
    let alive = true;
    loadRef
      .current(peaksUrl(hash))
      .then(
        (buf) => (buf ? parsePeaks(buf) : null),
        () => null,
      )
      .then((value) => {
        if (alive) setPeaks({ key, peaks: value });
      });
    return () => {
      alive = false;
    };
  }, [hash, key]);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const observer = new ResizeObserver((entries) => {
      const w = entries[0]?.contentRect.width;
      if (w && w > 0) setWidth(w);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  // 試聴中の位置（描くたびに読む。変わったときだけ描き直す）
  const read = position ?? positionSeconds;
  useEffect(() => {
    if (!read) {
      return;
    }
    let id = 0;
    let last: number | null = null;
    const step = () => {
      const now = read();
      if (now !== last) {
        last = now;
        setPlayhead(now);
      }
      id = clock.request(step);
    };
    id = clock.request(step);
    return () => {
      clock.cancel(id);
      setPlayhead(null);
    };
  }, [read, clock]);

  const data = peaks?.key === key ? peaks.peaks : null;
  const n = Math.max(1, Math.round(width * dpr));
  const path = useMemo(() => {
    if (!data) return null;
    const level = pickLevel(data, data.frames, n);
    if (!level) return null;
    return waveformPath(columns(level, data.channels, data.frames, 0, data.frames, n), VIEW_HEIGHT);
  }, [data, n]);

  const total = data?.frames ?? 0;
  const region = data && loop ? regionX(loop[0], loop[1], 0, total, n) : null;
  const rate = data?.rate ?? 0;
  const lengthMs = data && rate > 0 && total > 0 ? (total * 1000) / rate : null;
  const playing =
    positionMs !== null
      ? (positionMs * rate) / 1000
      : playhead !== null && positionSeconds && !position
        ? playhead * rate
        : playhead;
  const seekable = onSeek !== undefined && lengthMs !== null;
  const { scrubMs, handlers } = useScrub({
    durationMs: seekable ? lengthMs : null,
    positionMs: playing !== null && rate > 0 ? (playing * 1000) / rate : 0,
    onSeek: (ms) => onSeek?.(ms),
    onScrubStart,
    onScrubEnd,
    resetKey: key,
    disabled: !seekable,
  });
  // ドラッグ中は、送った位置が戻るのを待たずにその位置へ線を引く
  const at = scrubMs !== null ? (scrubMs * rate) / 1000 : playing;
  const head =
    data && at !== null && Number.isFinite(at) && total > 0
      ? Math.min(n, Math.max(0, (at / total) * n))
      : null;

  return (
    <div
      ref={ref}
      className={[styles.waveform, className].filter(Boolean).join(' ')}
      role="img"
      aria-label={jaLibrary.asset.waveform}
      data-loaded={data ? 'true' : 'false'}
      data-seekable={seekable || undefined}
      data-scrubbing={scrubMs !== null || undefined}
      // 波形のレベルを読み直している間（version が替わった）もドラッグの終わりを受けられるよう、onSeek があれば付けたままにする
      // （押せない間は useScrub が押すのを無視する）
      {...(onSeek ? handlers : {})}
    >
      {path === null ? (
        fallback
      ) : (
        <svg viewBox={`0 0 ${n} ${VIEW_HEIGHT}`} preserveAspectRatio="none" aria-hidden="true">
          {region && (
            <>
              <rect
                className={styles.loopRegion}
                x={region.x}
                y={0}
                width={region.width}
                height={VIEW_HEIGHT}
              />
              <line
                className={styles.loopEdge}
                x1={region.x}
                x2={region.x}
                y1={0}
                y2={VIEW_HEIGHT}
                vectorEffect="non-scaling-stroke"
                data-edge="start"
              />
              <line
                className={styles.loopEdge}
                x1={region.x + region.width}
                x2={region.x + region.width}
                y1={0}
                y2={VIEW_HEIGHT}
                vectorEffect="non-scaling-stroke"
                data-edge="end"
              />
            </>
          )}
          <path className={styles.wavePath} d={path} />
          {head !== null && (
            <line
              className={styles.playhead}
              x1={head}
              x2={head}
              y1={0}
              y2={VIEW_HEIGHT}
              vectorEffect="non-scaling-stroke"
              data-playhead=""
            />
          )}
        </svg>
      )}
    </div>
  );
}
