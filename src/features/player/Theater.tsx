import { type PointerEvent, type ReactNode, useCallback, useEffect, useRef, useState } from 'react';
import { CanvasBgPicker } from '../../components/CanvasBgPicker/CanvasBgPicker';
import { ChevronLeftIcon } from '../../components/icons/ChevronLeftIcon';
import { ExpandIcon } from '../../components/icons/ExpandIcon';
import { EyeOffIcon } from '../../components/icons/EyeOffIcon';
import { InfoIcon } from '../../components/icons/InfoIcon';
import { InspectorIcon } from '../../components/icons/InspectorIcon';
import { MusicIcon } from '../../components/icons/MusicIcon';
import { ShrinkIcon } from '../../components/icons/ShrinkIcon';
import { TagIcon } from '../../components/icons/TagIcon';
import { Waveform } from '../../components/icons/Waveform';
import { MediaImage } from '../../components/MediaImage/MediaImage';
import { stillOriginal } from '../../components/MediaImage/still';
import { editorCore } from '../../i18n/ja/editor/core';
import { jaLibrary as jaL } from '../../i18n/ja/library';
import type { ItemSummaryDto } from '../../ipc/items';
import { playUrl } from '../../ipc/media';
import { formatCount, formatDuration } from '../../lib/format';
import type { AnimPlayerHooks } from '../asset/AnimPlayer';
import { QuickLookAnim } from '../asset/AssetStage';
import { useAssetData } from '../asset/useAssetData';
import { canEdit } from '../editor/kindTraits';
import { useLoopRange } from '../asset/useLoopRange';
import { WaveformView } from '../asset/WaveformView';
import { PlayBar } from './PlayBar';
import {
  closePlayer,
  openCurrentExternally,
  playerController,
  toggleFullscreen,
  watchTheaterFrames,
} from './playerActions';
import { usePlayerStore } from './playerStore';
import { SidePanel } from './SidePanel';
import {
  canHideControls,
  CURSOR_HIDE_AFTER_MS,
  HIDE_AFTER_MS,
  hoverTracker,
} from './theaterChrome';
import styles from './Theater.module.css';
import { editCurrentItem, usePlayerKeys } from './usePlayerKeys';

const t = jaL.player;

/** 文字を入力している場所か。 */
function isTyping(el: Element | null): boolean {
  return (
    el instanceof HTMLElement &&
    (el.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(el.tagName))
  );
}

/**
 * 再生中にマウスを 3 秒動かさなければ操作を隠す（ADR-128）。マウス・キー・ホイールで戻す。
 * 隠してよいかは、一時停止・ポインタやフォーカスが操作の上・メニュー・入力中を見て決める（`canHideControls`）。
 */
function useControlsIdle(visible: boolean): {
  idle: boolean;
  onPointerEnter: (event: PointerEvent<Element>) => void;
  onPointerLeave: () => void;
} {
  const playing = usePlayerStore((s) => s.snapshot.playing);
  const [idle, setIdle] = useState(false);
  const [hover] = useState(hoverTracker);
  useEffect(() => {
    if (!visible || !playing) {
      return;
    }
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = () => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        const focused = document.activeElement;
        const hide = canHideControls({
          playing: true,
          hovering: hover.hovering(),
          focusInControls:
            focused instanceof HTMLElement && focused.closest('[data-chrome]') !== null,
          menuOpen: document.querySelector('[data-sheet], [role="menu"], [data-popover]') !== null,
          typing: isTyping(focused),
          scrubbing: document.querySelector('[data-theater] [data-scrubbing]') !== null,
        });
        if (hide) {
          setIdle(true);
        } else {
          schedule();
        }
      }, HIDE_AFTER_MS);
    };
    const wake = () => {
      setIdle(false);
      schedule();
    };
    schedule();
    const events = ['mousemove', 'pointerdown', 'keydown', 'wheel'] as const;
    events.forEach((name) => window.addEventListener(name, wake, { passive: true }));
    return () => {
      clearTimeout(timer);
      events.forEach((name) => window.removeEventListener(name, wake));
      // 一時停止・閉じたら出し直す（閉じたときはポインタの出入りが来ないので、乗っていないことにする）
      setIdle(false);
      hover.leave();
    };
  }, [visible, playing, hover]);
  return {
    idle: idle && visible && playing,
    onPointerEnter: (event) => hover.enter(event.currentTarget),
    onPointerLeave: () => hover.leave(),
  };
}

/**
 * 操作非表示モード（`chromeHidden`）中にポインタが静止したらマウスカーソルのみを隠す（ADR-274）。
 * ポインタ移動では操作パネルを再表示せずカーソルのみを出し直し、キー操作には反応しない。
 */
function useHiddenCursorIdle(active: boolean): boolean {
  const [cursorHidden, setCursorHidden] = useState(false);
  useEffect(() => {
    if (!active) {
      return;
    }
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = () => {
      clearTimeout(timer);
      timer = setTimeout(() => setCursorHidden(true), CURSOR_HIDE_AFTER_MS);
    };
    const wake = () => {
      setCursorHidden(false);
      schedule();
    };
    schedule();
    const events = ['mousemove', 'pointermove'] as const;
    events.forEach((name) => window.addEventListener(name, wake, { passive: true }));
    return () => {
      clearTimeout(timer);
      events.forEach((name) => window.removeEventListener(name, wake));
      setCursorHidden(false);
    };
  }, [active]);
  return active && cursorHidden;
}

/**
 * シアター（Player.dc.html）：黒地にメディアを置き、上に戻る・見出し、下に再生バー、右にキュー。
 * 操作はメディアの上に重ね、再生中はマウスを動かさなければ隠す。フルスクリーンでは右のパネルを閉じる（ADR-128）。
 * 明示的な操作非表示（`chromeHidden`、H キー・上部ボタン）では一時停止中も含めて上下バー・右パネルを完全に隠し、
 * キー移動中も維持し、画面クリック・H・Esc で戻す（ADR-274）。
 * 再生キューがあるあいだは隠しても残しておく（`<video>` を DOM から外すと再生が止まるため）。
 */
export function Theater() {
  const active = usePlayerStore((s) => s.active);
  const mode = usePlayerStore((s) => s.mode);
  const panel = usePlayerStore((s) => s.panel);
  const fullscreen = usePlayerStore((s) => s.fullscreen);
  const chromeHidden = usePlayerStore((s) => s.chromeHidden);
  const setChromeHidden = usePlayerStore((s) => s.setChromeHidden);
  const snapshotKind = usePlayerStore((s) => s.snapshot.kind);
  const visible = active && mode === 'theater';
  const stageRef = useRef<HTMLElement>(null);
  usePlayerKeys(visible);
  const { idle, onPointerEnter, onPointerLeave } = useControlsIdle(visible && !chromeHidden);
  const cursorHidden = useHiddenCursorIdle(visible && chromeHidden);

  // 操作非表示へ入ったとき、不可視になった操作バーや背後 <AppShell> 等にフォーカスが残って Space / Enter が誤発火しないよう逃がす
  useEffect(() => {
    if (!visible || !chromeHidden) {
      return;
    }
    const focused = document.activeElement;
    // 上位モーダル／メニュー／エディタ内、または .stage 内の非 [data-chrome]（案内カード等・.stage 自身）はそのまま残す
    const keepFocus =
      focused instanceof HTMLElement &&
      (focused.closest('[data-sheet], [role="menu"], [data-editor]') !== null ||
        (stageRef.current?.contains(focused) === true &&
          focused.closest('[data-chrome]') === null));
    if (!keepFocus) {
      if (
        focused instanceof HTMLElement &&
        focused !== document.body &&
        focused !== document.documentElement
      ) {
        focused.blur();
      }
      stageRef.current?.focus({ preventScroll: true });
    }
  }, [visible, chromeHidden]);

  // 操作非表示中のメディア領域左クリックで操作パネルを再表示する（案内カード等のボタン・修飾キー付きクリックは妨げない）
  useEffect(() => {
    const stage = stageRef.current;
    if (!visible || !chromeHidden || !stage) {
      return;
    }
    const onClick = (e: MouseEvent) => {
      if (e.button !== 0 || e.ctrlKey || e.metaKey || e.altKey) {
        return;
      }
      if (document.querySelector('[data-sheet], [role="menu"], [data-editor]') !== null) {
        return;
      }
      if (
        e.target instanceof Element &&
        e.target.closest(
          'button, a, input, select, textarea, [role="status"], [data-chrome], [data-seekable]',
        ) !== null
      ) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      setChromeHidden(false);
    };
    stage.addEventListener('click', onClick);
    return () => stage.removeEventListener('click', onClick);
  }, [visible, chromeHidden, setChromeHidden]);

  const chrome: ChromeProps = {
    'data-chrome': '',
    inert: chromeHidden || undefined,
    'aria-hidden': chromeHidden ? true : undefined,
    onPointerEnter,
    onPointerLeave,
  };

  return (
    <div
      className={styles.theater}
      data-surface="dark"
      hidden={!visible}
      data-theater={visible ? '' : undefined}
      data-fullscreen={fullscreen || undefined}
      data-chrome-hidden={chromeHidden || undefined}
      aria-label={t.label}
      role="region"
    >
      <section
        ref={stageRef}
        tabIndex={-1}
        className={styles.stage}
        aria-label={t.label}
        data-canvas-stage={snapshotKind === 'image' ? 'true' : undefined}
        data-idle={idle || undefined}
        data-chrome-hidden={chromeHidden || undefined}
        data-cursor-hidden={cursorHidden || undefined}
      >
        <Stage active={visible} chrome={chrome} chromeHidden={chromeHidden} />
        {visible && <div className={styles.shade} aria-hidden="true" />}
        {visible && <TopBar chrome={chrome} />}
        {visible && <BgmPill hidden={chromeHidden} />}
        {visible && (
          <div className={styles.chrome} {...chrome}>
            <PlayBar />
          </div>
        )}
      </section>
      {visible && panel !== null && <SidePanel panel={panel} />}
    </div>
  );
}

/** シアターの操作（上部・再生バー・アニメの操作の行）に付けるもの：隠してよいかを見るためのマーク・操作非表示時の inert とポインタの出入り。 */
export interface ChromeProps {
  'data-chrome': string;
  inert?: boolean;
  'aria-hidden'?: true;
  onPointerEnter: (event: PointerEvent<Element>) => void;
  onPointerLeave: () => void;
}

/** 上部：戻る・見出し・操作非表示・フルスクリーン・右パネルの切り替え。 */
function TopBar({ chrome }: { chrome: ChromeProps }) {
  const fullscreen = usePlayerStore((s) => s.fullscreen);
  const chromeHidden = usePlayerStore((s) => s.chromeHidden);
  const setChromeHidden = usePlayerStore((s) => s.setChromeHidden);
  const title = usePlayerStore((s) => s.title);
  const snapshot = usePlayerStore((s) => s.snapshot);
  const shuffle = usePlayerStore((s) => s.queue?.playlist?.shuffle ?? s.shuffle);
  const seed = usePlayerStore((s) => s.queue?.seed ?? '');
  const panel = usePlayerStore((s) => s.panel);
  const togglePanel = usePlayerStore((s) => s.togglePanel);
  const requestTagFocus = usePlayerStore((s) => s.requestTagFocus);
  const setMode = usePlayerStore((s) => s.setMode);
  // エディタ（M12・M13）：今出しているのがエディタで開ける種類（画像・音声）のときだけ
  const editable =
    snapshot.itemId !== null && snapshot.kind !== null && canEdit({ kind: snapshot.kind });

  return (
    <div className={styles.top} data-tauri-drag-region={chromeHidden ? undefined : ''} {...chrome}>
      <button
        type="button"
        className={styles.back}
        aria-label={t.back}
        onClick={() => setMode('mini')}
      >
        <ChevronLeftIcon size={16} strokeWidth={2} />
      </button>
      <div className={styles.heading} data-tauri-drag-region={chromeHidden ? undefined : ''}>
        <span className={styles.title}>{title}</span>
        <span className={styles.position}>
          {[
            snapshot.groupIndex !== null
              ? t.unitPosition(
                  formatCount(snapshot.groupIndex + 1),
                  formatCount(snapshot.groupCount),
                  formatCount(snapshot.indexInUnit + 1),
                  formatCount(snapshot.unitLen),
                )
              : t.position(formatCount(snapshot.index + 1), formatCount(snapshot.length)),
            shuffle ? t.shuffleSeed(seed.slice(-4).toUpperCase()) : null,
          ]
            .filter(Boolean)
            .join(' · ')}
        </span>
      </div>
      {snapshot.kind === 'image' && <CanvasBgPicker variant="popover" surface="scrim" />}
      {editable && (
        <button
          type="button"
          className={styles.edit}
          title={`${editorCore.edit}（⌘E）`}
          onClick={() => editCurrentItem()}
        >
          {editorCore.edit}
        </button>
      )}
      <button
        type="button"
        className={styles.back}
        aria-label={t.hideControls}
        title={t.hideControlsTitle}
        onClick={(e) => {
          e.stopPropagation();
          setChromeHidden(true);
        }}
      >
        <EyeOffIcon size={15} strokeWidth={1.9} />
      </button>
      <button
        type="button"
        className={styles.back}
        aria-label={fullscreen ? t.exitFullscreen : t.fullscreen}
        title={`${fullscreen ? t.exitFullscreen : t.fullscreen}（F）`}
        onClick={toggleFullscreen}
      >
        {fullscreen ? (
          <ShrinkIcon size={15} strokeWidth={2} />
        ) : (
          <ExpandIcon size={15} strokeWidth={2} />
        )}
      </button>
      <div className={styles.segments} role="group" aria-label={t.panels}>
        <button
          type="button"
          className={styles.segment}
          aria-label={t.info}
          aria-pressed={panel === 'info'}
          onClick={() => togglePanel('info')}
        >
          <InfoIcon size={16} />
        </button>
        <button
          type="button"
          className={styles.segment}
          aria-label={t.editTags}
          onClick={requestTagFocus}
        >
          <TagIcon size={16} />
        </button>
        <button
          type="button"
          className={styles.segment}
          aria-label={t.showQueue}
          aria-pressed={panel === 'queue'}
          onClick={() => togglePanel('queue')}
        >
          <InspectorIcon size={16} />
        </button>
      </div>
    </div>
  );
}

/**
 * メディア（動画・画像・音楽のジャケット）と、待ち・失敗・終わりの案内。`active` はシアターを出しているか（隠して
 * いる間も `<video>` は残すが、アニメは回さない）。
 */
function Stage({
  active,
  chrome,
  chromeHidden,
}: {
  active: boolean;
  chrome: ChromeProps;
  chromeHidden: boolean;
}) {
  const snapshot = usePlayerStore((s) => s.snapshot);
  const attach = useCallback((el: HTMLVideoElement | null) => {
    playerController().attachVideo(el);
    watchTheaterFrames(el);
  }, []);
  const item = snapshot.itemId !== null ? playerController().item(snapshot.itemId) : undefined;
  const showMedia = snapshot.phase !== 'waiting' && snapshot.phase !== 'failed';

  return (
    <div className={styles.media}>
      {/* 手元のメディアには字幕ファイルがない */}
      {/* eslint-disable-next-line jsx-a11y/media-has-caption */}
      <video
        ref={attach}
        className={styles.video}
        hidden={snapshot.kind !== 'video' || !showMedia}
        playsInline
      />
      {item && snapshot.kind === 'image' && (
        <ImageLayer key={item.id} item={item} active={active} chrome={chrome} />
      )}
      {item && snapshot.kind === 'audio' && showMedia && (
        <AudioArt key={item.id} item={item} interactive={!chromeHidden} />
      )}
      {snapshot.phase === 'waiting' && (
        <Status title={t.waiting} hint={t.waitingHint}>
          <button type="button" className={styles.statusButton} onClick={openCurrentExternally}>
            {t.openExternal}
          </button>
        </Status>
      )}
      {snapshot.phase === 'failed' && (
        <Status title={t.failed} hint={t.failedHint}>
          <button type="button" className={styles.statusButton} onClick={openCurrentExternally}>
            {t.openExternal}
          </button>
          <button
            type="button"
            className={styles.statusButton}
            onClick={() => playerController().retry()}
          >
            {t.retry}
          </button>
        </Status>
      )}
      {snapshot.phase === 'ended' && (
        <Status title={t.ended}>
          <button
            type="button"
            className={styles.statusButton}
            onClick={() => playerController().play()}
          >
            {t.playAgain}
          </button>
          <button type="button" className={styles.statusButton} onClick={closePlayer}>
            {t.close}
          </button>
        </Status>
      )}
    </div>
  );
}

/**
 * 画像（ブラウザで表示できない形式は大きいサムネイルにする）。透過と分かったものは市松模様、ドット絵は整数倍
 * （design.md §3.1）。アニメ（M12）は、シアターを出している間だけ素材の欄とストリップを読み（`useAssetData`）、ストリップができたら
 * クイックルックと同じ部品（`QuickLookAnim`）で回す。操作の行（再生／一時停止・「7 / 8」・コマ送り・タグ）は再生バーの
 * 上に重ね、上の操作・再生バーと一緒に隠す・出す。Space はプレーヤーの操作のまま（`usePlayerKeys` が先に取る）。
 * ストリップを待つ間・大きすぎて作れないとき・作れなかったときは先頭のコマ（元のファイルを `<img>` に置くと WebKit が回すので、
 * 大きいサムネイル。`stillOriginal`）。「視差効果を減らす」では自動で再生しない（AnimPlayer。クイックルックと同じ）。
 */
export function ImageLayer({
  item,
  active,
  chrome,
  player,
}: {
  item: ItemSummaryDto;
  /** シアターを出しているか（隠している間は素材の欄もストリップも読まず、回さない）。 */
  active: boolean;
  /** アニメの操作の行に付けるもの（シアターの操作と一緒に隠す・出す）。 */
  chrome?: ChromeProps;
  /** テスト用：アニメの時計・描く関数・画像を読む API など。 */
  player?: AnimPlayerHooks;
}) {
  const data = useAssetData(active ? item.id : null);
  const asset = data.asset?.itemId === item.id ? data.asset : null;
  const anim = asset && data.anim.status === 'ready' ? data.anim.anim : null;
  if (active && asset && anim) {
    return (
      <QuickLookAnim
        key={`${anim.hash}:${anim.rev}`}
        asset={asset}
        anim={anim}
        controls={{ ...chrome, className: styles.animControls }}
        {...player}
      />
    );
  }
  return (
    <MediaImage
      source={item}
      size="l"
      fit="contain"
      original={stillOriginal(item, playUrl(item.hash), asset?.effective.animated)}
      className={styles.image}
    />
  );
}

/**
 * 音楽：ジャケット（なければ音符）と波形（解析の前は飾りの波形。M11）。インスペクタと同じくループの区間を出す（試聴の設定が
 * 長さに収まればそれ、なければファイルのループ点。M13）。波形は押す・ドラッグでシークする（ADR-230）。
 * 操作非表示中（`interactive = false`）はシークを無効にし、波形クリック復帰時の二重発火とカーソル非消去を防ぐ（ADR-274）。
 */
export function AudioArt({
  item,
  interactive = true,
}: {
  item: ItemSummaryDto;
  interactive?: boolean;
}) {
  const positionMs = usePlayerStore((s) => s.snapshot.positionMs);
  const loop = useLoopRange(item.id);
  return (
    <div className={styles.audio}>
      <MediaImage
        source={item}
        size="l"
        fit="cover"
        className={styles.art}
        fallback={
          <span className={styles.artEmpty} aria-hidden="true">
            <MusicIcon size={64} strokeWidth={1.4} />
          </span>
        }
      />
      <WaveformView
        hash={item.hash}
        loop={loop}
        positionMs={positionMs}
        className={styles.waveform}
        fallback={<Waveform />}
        onSeek={interactive ? (ms) => playerController().seek(ms) : undefined}
        onScrubStart={interactive ? () => playerController().beginScrub() : undefined}
        onScrubEnd={() => playerController().endScrub()}
      />
    </div>
  );
}

function Status({ title, hint, children }: { title: string; hint?: string; children: ReactNode }) {
  return (
    <div className={styles.status} role="status">
      <p className={styles.statusTitle}>{title}</p>
      {hint && <p className={styles.statusHint}>{hint}</p>}
      <div className={styles.statusActions}>{children}</div>
    </div>
  );
}

/** 画像の間に流している音楽（Player.dc.html の「… を背景で再生中 · 2:41 / 4:18」）。 */
function BgmPill({ hidden = false }: { hidden?: boolean }) {
  const bgm = usePlayerStore((s) => s.snapshot.bgm);
  const title = bgm ? playerController().item(bgm.itemId)?.title : undefined;
  if (!bgm || title === undefined) {
    return null;
  }
  const time =
    bgm.durationMs !== null
      ? `${formatDuration(bgm.positionMs)} / ${formatDuration(bgm.durationMs)}`
      : formatDuration(bgm.positionMs);
  return (
    <div className={styles.bgm} aria-hidden={hidden || undefined}>
      <span className={styles.bgmIcon}>
        <MusicIcon size={12} strokeWidth={2.4} />
      </span>
      {t.bgm(title, time)}
    </div>
  );
}
