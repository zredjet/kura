import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { useScrub } from '../../components/SeekBar/useScrub';
import { jaApp } from '../../i18n/ja/app';
import { jaLibrary } from '../../i18n/ja/library';
import { imageAsset, summary } from '../asset/testAssets';
import type { Queue } from './engine/types';
import { toggleFullscreen } from './playerActions';
import { DEFAULT_PREFS, usePlayerStore } from './playerStore';
import { Theater } from './Theater';
import { CURSOR_HIDE_AFTER_MS } from './theaterChrome';

const PHOTO = summary({ id: 10, title: '山', kind: 'image', ext: 'png', animated: false });
const AUDIO = summary({
  id: 20,
  title: '曲',
  kind: 'audio',
  ext: 'wav',
  width: null,
  height: null,
});

const controller = vi.hoisted(() => ({
  attachVideo: vi.fn(),
  item: vi.fn<(id: number) => typeof PHOTO | undefined>(),
  togglePlay: vi.fn(),
  play: vi.fn(),
  pause: vi.fn(),
  next: vi.fn(),
  prev: vi.fn(),
  nextUnit: vi.fn(),
  prevUnit: vi.fn(),
  seek: vi.fn(),
  beginScrub: vi.fn(),
  endScrub: vi.fn(),
  stepImage: vi.fn(),
  retry: vi.fn(),
  jump: vi.fn(),
}));

vi.mock('./playerActions', () => ({
  closePlayer: vi.fn(),
  cycleRepeat: vi.fn(),
  openCurrentExternally: vi.fn(),
  playerController: () => controller,
  rebuildQueue: vi.fn(),
  theaterSeekTarget: () => ({
    positionMs: () => 0,
    endMs: () => 8000,
    seek: controller.seek,
    pause: controller.pause,
    togglePlay: controller.togglePlay,
    frameMs: () => null,
  }),
  toggleFullscreen: vi.fn(),
  toggleShuffle: vi.fn(),
  updatePlayerPrefs: vi.fn(),
  updatePlayingPlaylist: vi.fn(),
  watchTheaterFrames: vi.fn(),
}));

vi.mock('../../ipc/asset', () => ({
  getAsset: vi.fn(async () =>
    imageAsset({ effective: { pixelArt: false, animated: false, frameCount: 1 } }),
  ),
  getAnim: vi.fn(),
  requestAnalysis: vi.fn(async () => true),
}));
vi.mock('../../ipc/items', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../ipc/items')>();
  return {
    ...actual,
    getItemDetail: vi.fn(() => new Promise(() => undefined)),
  };
});
vi.mock('../library/actions', () => ({
  setRating: vi.fn(async () => {}),
}));
vi.mock('../library/inspector/ItemInspector', () => ({
  TAG_FOCUS_KEY: 'tag-input',
  ItemInspector: () => (
    <div data-testid="info-panel">
      <input data-focus-key="tag-input" aria-label={jaLibrary.inspector.addTagLabel} />
    </div>
  ),
}));
vi.mock('../asset/WaveformView', () => ({
  WaveformView: (p: {
    hash: string;
    positionMs?: number | null;
    onSeek?: (ms: number) => void;
    onScrubStart?: () => void;
    onScrubEnd?: () => void;
  }) => {
    const seekable = p.onSeek !== undefined;
    const { scrubMs, handlers } = useScrub({
      durationMs: seekable ? 60_000 : null,
      positionMs: p.positionMs ?? 0,
      onSeek: (ms) => p.onSeek?.(ms),
      onScrubStart: p.onScrubStart,
      onScrubEnd: p.onScrubEnd,
      resetKey: p.hash,
      disabled: !seekable,
    });
    return (
      <div
        data-testid="waveform"
        data-seekable={seekable ? '' : undefined}
        data-scrubbing={scrubMs !== null ? 'true' : undefined}
        {...(seekable ? handlers : {})}
      />
    );
  },
}));
vi.mock('./SidePanel', () => ({
  SidePanel: ({ panel }: { panel: 'queue' | 'info' }) => (
    <aside data-testid={`side-panel-${panel}`} aria-label={panel}>
      {panel === 'info' && (
        <input data-focus-key="tag-input" aria-label={jaLibrary.inspector.addTagLabel} />
      )}
    </aside>
  ),
}));

const QUEUE: Queue = {
  itemIds: [10, 11],
  unitIds: [null, null],
  indexInUnit: [0, 0],
  unitLen: [1, 1],
  imageDurationMs: [8000, 8000],
  startMs: [null, null],
  endMs: [null, null],
  groups: [],
  groupIndex: [],
  seed: '1a2b3c4d',
  granularity: 'file',
  startIndex: 0,
  startPositionMs: 0,
  totalMs: 16_000,
  playlist: null,
};

function setupTheater(overrides: Partial<ReturnType<typeof usePlayerStore.getState>> = {}) {
  usePlayerStore.setState({
    active: true,
    mode: 'theater',
    title: 'すべて',
    source: null,
    shuffle: false,
    queue: QUEUE,
    panel: 'queue',
    tab: 'queue',
    history: [],
    prefs: DEFAULT_PREFS,
    focusTags: 0,
    fullscreen: false,
    panelBeforeFullscreen: undefined,
    chromeHidden: false,
    panelBeforeChromeHidden: undefined,
    snapshot: {
      index: 0,
      length: 2,
      playing: false,
      phase: 'playing',
      kind: 'image',
      itemId: 10,
      positionMs: 2000,
      durationMs: 8000,
      imageMs: 8000,
      imageOverridden: false,
      bgm: null,
      repeat: 'off',
      groupIndex: null,
      groupCount: 0,
      indexInUnit: 0,
      unitLen: 1,
    },
    ...overrides,
  });
}

describe('Theater 操作非表示（純粋な全画面）モード（ADR-274）', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    Object.values(controller).forEach((fn) => fn.mockClear());
    controller.item.mockReturnValue(PHOTO);
    vi.mocked(toggleFullscreen).mockClear();
    setupTheater();
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('一時停止中でも上部ボタンで完全に非表示になり、クリック伝播で即復帰せず、inert とフォーカス退避で Space が安全に効く', () => {
    const { container } = render(<Theater />);
    const theater = container.querySelector('[data-theater]') as HTMLElement;
    const stage = container.querySelector('section') as HTMLElement;
    const hideBtn = screen.getByRole('button', { name: jaLibrary.player.hideControls });

    expect(screen.getByTestId('side-panel-queue')).toBeInTheDocument();
    expect(theater).not.toHaveAttribute('data-chrome-hidden');

    // 上部ボタンにフォーカスを適用してクリック（同ティックで .stage クリックへ伝播して戻らないこと）
    hideBtn.focus();
    expect(document.activeElement).toBe(hideBtn);
    fireEvent.click(hideBtn);

    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(theater).toHaveAttribute('data-chrome-hidden', 'true');
    expect(stage).toHaveAttribute('data-chrome-hidden', 'true');
    expect(screen.queryByTestId('side-panel-queue')).toBeNull();

    // 上部バー・再生バーに inert が付き、不可視ボタンからフォーカスが .stage へ退避していること
    const chromes = container.querySelectorAll('[data-chrome]');
    expect(chromes.length).toBeGreaterThanOrEqual(2);
    chromes.forEach((el) => {
      expect(el).toHaveAttribute('inert');
      expect(el).toHaveAttribute('aria-hidden', 'true');
    });
    expect(document.activeElement).toBe(stage);

    // 直後に Space を押しても隠しボタンは押されず、再生トグルだけが動き、非表示も維持される
    fireEvent.keyDown(stage, { key: ' ', cancelable: true, bubbles: true });
    expect(controller.togglePlay).toHaveBeenCalledOnce();
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
  });

  it('非表示中は H・キーボード移動・マウス移動・静止カーソル非表示・画面左クリック復帰が仕様どおりに動く', () => {
    const { container } = render(<Theater />);
    const stage = container.querySelector('section') as HTMLElement;

    // 一時停止中に H で操作非表示へ
    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(stage).toHaveAttribute('data-chrome-hidden', 'true');
    expect(stage).not.toHaveAttribute('data-cursor-hidden');

    // 静止 CURSOR_HIDE_AFTER_MS 後にカーソルのみ隠れる
    act(() => {
      vi.advanceTimersByTime(CURSOR_HIDE_AFTER_MS);
    });
    expect(stage).toHaveAttribute('data-cursor-hidden', 'true');
    expect(usePlayerStore.getState().chromeHidden).toBe(true);

    // マウス移動だけでは操作パネルは再表示せず、カーソルのみ出し直して再び静止で隠す
    fireEvent.mouseMove(window);
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(stage).not.toHaveAttribute('data-cursor-hidden');
    act(() => {
      vi.advanceTimersByTime(CURSOR_HIDE_AFTER_MS);
    });
    expect(stage).toHaveAttribute('data-cursor-hidden', 'true');

    // キー操作（前後・時間変更・評価・F）では操作パネルもカーソルも戻らない
    fireEvent.keyDown(window, { key: 'ArrowRight', cancelable: true });
    fireEvent.keyDown(window, { key: 'ArrowLeft', cancelable: true });
    fireEvent.keyDown(window, { key: '}', code: 'BracketRight', shiftKey: true, cancelable: true });
    fireEvent.keyDown(window, { key: '5', code: 'Digit5', cancelable: true });
    fireEvent.keyDown(window, { key: 'f', code: 'KeyF', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(stage).toHaveAttribute('data-cursor-hidden', 'true');
    expect(controller.next).toHaveBeenCalledOnce();
    expect(controller.prev).toHaveBeenCalledOnce();
    expect(controller.stepImage).toHaveBeenLastCalledWith(10_000);
    expect(toggleFullscreen).toHaveBeenCalledOnce();

    // 右クリック・修飾キー付きクリック（macOS ⌃+左クリック等）では復帰しない
    fireEvent.click(stage, { button: 2 });
    fireEvent.click(stage, { button: 0, ctrlKey: true });
    fireEvent.click(stage, { button: 0, metaKey: true });
    fireEvent.click(stage, { button: 0, altKey: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);

    // メディア領域の左クリックで操作パネルと右パネルが即座に復帰し、再生トグル等は暴発しない
    const img = container.querySelector('img') as HTMLElement;
    fireEvent.click(img, { button: 0 });
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(stage).not.toHaveAttribute('data-chrome-hidden');
    expect(stage).not.toHaveAttribute('data-cursor-hidden');
    expect(screen.getByTestId('side-panel-queue')).toBeInTheDocument();
    expect(controller.togglePlay).not.toHaveBeenCalled();
  });

  it('案内カード（再生終了など）のボタンは操作非表示中でもそのまま押せる', () => {
    setupTheater({
      chromeHidden: true,
      panel: null,
      panelBeforeChromeHidden: 'queue',
      snapshot: {
        ...usePlayerStore.getState().snapshot,
        phase: 'ended',
        playing: false,
      },
    });
    render(<Theater />);
    const playAgain = screen.getByRole('button', { name: jaLibrary.player.playAgain });
    fireEvent.click(playAgain, { button: 0 });
    expect(controller.play).toHaveBeenCalledOnce();
  });

  it('⌘I・T・Esc・ミニプレーヤー復帰／終了で操作非表示と右パネルが整合して戻る', () => {
    render(<Theater />);

    // H → ⌘I で操作非表示を解除して情報パネルを開く
    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    fireEvent.keyDown(window, { key: 'i', code: 'KeyI', metaKey: true, cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(screen.getByTestId('side-panel-info')).toBeInTheDocument();

    // H → T でも解除して情報パネルを開く
    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    fireEvent.keyDown(window, { key: 't', code: 'KeyT', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(screen.getByTestId('side-panel-info')).toBeInTheDocument();

    // フルスクリーン + H → Esc 3 段階で順に抜ける
    act(() => {
      usePlayerStore.getState().setFullscreen(true);
      usePlayerStore.getState().setChromeHidden(true);
    });
    fireEvent.keyDown(window, { key: 'Escape', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(toggleFullscreen).not.toHaveBeenCalled();

    fireEvent.keyDown(window, { key: 'Escape', cancelable: true });
    expect(toggleFullscreen).toHaveBeenCalledOnce();

    act(() => {
      usePlayerStore.getState().setFullscreen(false);
    });
    fireEvent.keyDown(window, { key: 'Escape', cancelable: true });
    expect(usePlayerStore.getState().mode).toBe('mini');

    // 操作非表示のままミニプレーヤーへ戻っても chromeHidden は false にリセットされ、次回も操作が出る
    act(() => {
      usePlayerStore.getState().setMode('theater');
      usePlayerStore.getState().setChromeHidden(true);
      usePlayerStore.getState().setMode('mini');
    });
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(usePlayerStore.getState().panel).toBe('info');
  });

  it('音声再生中の操作非表示では波形シークを無効化し、波形クリック復帰時にシーク二重発火しない', () => {
    controller.item.mockReturnValue(AUDIO);
    setupTheater({
      snapshot: {
        ...usePlayerStore.getState().snapshot,
        kind: 'audio',
        itemId: 20,
        playing: false,
      },
    });
    render(<Theater />);
    const waveform = screen.getByTestId('waveform');
    expect(waveform).toHaveAttribute('data-seekable', '');

    // H で操作非表示にすると波形のシークが無効化され（data-seekable 解除）、カーソル非消去も防ぐ
    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(waveform).not.toHaveAttribute('data-seekable');

    // 波形上を左クリック（pointerDown → click）してもシークせず、操作パネルのみ再表示する
    fireEvent.pointerDown(waveform, { button: 0, pointerId: 1, clientX: 100 });
    fireEvent.click(waveform, { button: 0 });
    expect(controller.beginScrub).not.toHaveBeenCalled();
    expect(controller.seek).not.toHaveBeenCalled();
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(waveform).toHaveAttribute('data-seekable', '');
  });

  it('音声波形や再生バーをスクラブ中に H を押しても endScrub で安全解除され、復帰後に再びスクラブできる', () => {
    vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
      left: 0,
      top: 0,
      right: 500,
      bottom: 48,
      width: 500,
      height: 48,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });
    Object.assign(HTMLElement.prototype, { setPointerCapture: vi.fn() });

    controller.item.mockReturnValue(AUDIO);
    setupTheater({
      snapshot: {
        ...usePlayerStore.getState().snapshot,
        kind: 'audio',
        itemId: 20,
        durationMs: 60_000,
        playing: true,
      },
    });
    render(<Theater />);
    const waveform = screen.getByTestId('waveform');

    // 1. 波形スクラブ中に H → endScrub が呼ばれて data-scrubbing が消え、復帰後も再びスクラブできる
    fireEvent.pointerDown(waveform, { button: 0, pointerId: 1, clientX: 250 });
    expect(waveform).toHaveAttribute('data-scrubbing', 'true');
    expect(controller.beginScrub).toHaveBeenCalledTimes(1);
    expect(controller.endScrub).not.toHaveBeenCalled();

    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(waveform).not.toHaveAttribute('data-scrubbing');
    expect(controller.endScrub).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    fireEvent.pointerDown(waveform, { button: 0, pointerId: 2, clientX: 125 });
    expect(waveform).toHaveAttribute('data-scrubbing', 'true');
    expect(controller.beginScrub).toHaveBeenCalledTimes(2);
    fireEvent.pointerUp(waveform, { pointerId: 2, clientX: 125 });
    expect(controller.endScrub).toHaveBeenCalledTimes(2);

    // 2. PlayBar シークバーのスクラブ中に H → 同様に endScrub で安全解除され、復帰後も再スクラブできる
    const seekBar = screen.getByRole('slider', { name: jaLibrary.seek.label })
      .parentElement as HTMLElement;
    fireEvent.pointerDown(seekBar, { button: 0, pointerId: 3, clientX: 250 });
    expect(seekBar).toHaveAttribute('data-scrubbing', 'true');
    expect(controller.beginScrub).toHaveBeenCalledTimes(3);

    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(seekBar).not.toHaveAttribute('data-scrubbing');
    expect(controller.endScrub).toHaveBeenCalledTimes(3);

    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    fireEvent.pointerDown(seekBar, { button: 0, pointerId: 4, clientX: 100 });
    expect(seekBar).toHaveAttribute('data-scrubbing', 'true');
    expect(controller.beginScrub).toHaveBeenCalledTimes(4);
    fireEvent.pointerUp(seekBar, { pointerId: 4, clientX: 100 });
    expect(controller.endScrub).toHaveBeenCalledTimes(4);
  });

  it('背後の画面（AppShell 側）のボタンにフォーカスが残った状態で H を押しても .stage へ退避する', () => {
    const behindClick = vi.fn();
    const { container } = render(
      <>
        <button type="button" onClick={behindClick}>
          {jaLibrary.player.openTheater}
        </button>
        <Theater />
      </>,
    );
    const behind = screen.getByRole('button', { name: jaLibrary.player.openTheater });
    const stage = container.querySelector('section') as HTMLElement;
    behind.focus();
    expect(document.activeElement).toBe(behind);

    fireEvent.keyDown(behind, { key: 'h', code: 'KeyH', cancelable: true, bubbles: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(true);
    expect(document.activeElement).toBe(stage);
    expect(behindClick).not.toHaveBeenCalled();
  });

  it('シアター外枠は既定ダーク（data-surface="dark"）を保ち、画像表示時のみキャンバス背景ピッカーとステージを出し、展開中は Escape/単一キーを遮断する（M28-2）', () => {
    const { container, unmount } = render(<Theater />);
    const theater = container.querySelector('[data-theater]') as HTMLElement;
    expect(theater).toHaveAttribute('data-surface', 'dark');
    expect(container.querySelector('[data-canvas-stage="true"]')).not.toBeNull();
    const trigger = container.querySelector('[data-canvas-bg-trigger="true"]') as HTMLButtonElement;
    expect(trigger).not.toBeNull();

    // ピッカーを展開するとポータルも data-surface="dark" になり、H/Space/ArrowRight/Escape がシアターへ漏れない
    fireEvent.click(trigger);
    const pop = screen.getByRole('dialog', { name: jaApp.appearance.canvasBg });
    expect(pop).toHaveAttribute('data-surface', 'dark');
    fireEvent.keyDown(window, { key: 'h', code: 'KeyH', cancelable: true });
    fireEvent.keyDown(window, { key: ' ', cancelable: true });
    fireEvent.keyDown(window, { key: 'ArrowRight', cancelable: true });
    expect(usePlayerStore.getState().chromeHidden).toBe(false);
    expect(controller.togglePlay).not.toHaveBeenCalled();
    expect(controller.next).not.toHaveBeenCalled();

    fireEvent.keyDown(window, { key: 'Escape', cancelable: true });
    expect(screen.queryByRole('dialog', { name: jaApp.appearance.canvasBg })).toBeNull();
    expect(usePlayerStore.getState().mode).toBe('theater');
    unmount();

    controller.item.mockReturnValue(AUDIO);
    setupTheater({
      snapshot: {
        ...usePlayerStore.getState().snapshot,
        kind: 'audio',
        itemId: 20,
      },
    });
    const audioView = render(<Theater />);
    expect(audioView.container.querySelector('[data-canvas-bg-trigger="true"]')).toBeNull();
  });
});
