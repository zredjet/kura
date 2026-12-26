import { describe, expect, it } from 'vitest';

import {
  canHideControls,
  hoverTracker,
  onChromeHiddenChange,
  onFullscreenChange,
  type TheaterChromeState,
} from './theaterChrome';

const base = {
  playing: true,
  hovering: false,
  focusInControls: false,
  menuOpen: false,
  typing: false,
  scrubbing: false,
};

describe('canHideControls', () => {
  it('再生中で、操作に触れていなければ隠す', () => {
    expect(canHideControls(base)).toBe(true);
  });

  it('一時停止中・ポインタやフォーカスが操作の上・メニューやシート・文字の入力中は隠さない', () => {
    expect(canHideControls({ ...base, playing: false })).toBe(false);
    expect(canHideControls({ ...base, hovering: true })).toBe(false);
    expect(canHideControls({ ...base, focusInControls: true })).toBe(false);
    expect(canHideControls({ ...base, menuOpen: true })).toBe(false);
    expect(canHideControls({ ...base, typing: true })).toBe(false);
  });

  it('シークバー・波形をドラッグしている間は隠さない（ADR-230）', () => {
    expect(canHideControls({ ...base, scrubbing: true })).toBe(false);
  });
});

describe('hoverTracker', () => {
  it('入ったら乗っていて、出たら乗っていない', () => {
    const row = document.body.appendChild(document.createElement('div'));
    const hover = hoverTracker();
    expect(hover.hovering()).toBe(false);
    hover.enter(row);
    expect(hover.hovering()).toBe(true);
    hover.leave();
    expect(hover.hovering()).toBe(false);
    row.remove();
  });

  it('乗せたまま部品が DOM から外れたら（pointerleave は来ない）乗っていないとみなす', () => {
    const row = document.body.appendChild(document.createElement('div'));
    const hover = hoverTracker();
    hover.enter(row);
    row.remove();
    expect(hover.hovering()).toBe(false);
  });
});

const chromeState = (panel: TheaterChromeState['panel']): TheaterChromeState => ({
  fullscreen: false,
  chromeHidden: false,
  panel,
  panelBeforeFullscreen: undefined,
  panelBeforeChromeHidden: undefined,
});

describe('onFullscreenChange', () => {
  const windowed = chromeState('queue');

  it('入るとパネルを閉じ、出ると入る前のパネルに戻す', () => {
    const inside = onFullscreenChange(windowed, true);
    expect(inside).toEqual({
      fullscreen: true,
      chromeHidden: false,
      panel: null,
      panelBeforeFullscreen: 'queue',
      panelBeforeChromeHidden: undefined,
    });
    // フルスクリーン中に情報を開いても、出たら入る前の状態
    const opened = { ...inside, panel: 'info' as const };
    expect(onFullscreenChange(opened, false)).toEqual(windowed);
  });

  it('同じ状態の知らせは無視する', () => {
    expect(onFullscreenChange(windowed, false)).toBe(windowed);
  });
});

describe('onChromeHiddenChange × onFullscreenChange（ADR-274）', () => {
  it('単体：操作非表示で右パネルを退避し、解除で元に戻す（同じ状態は無視）', () => {
    const init = chromeState('info');
    expect(onChromeHiddenChange(init, false)).toBe(init);
    const hidden = onChromeHiddenChange(init, true);
    expect(hidden).toEqual({
      fullscreen: false,
      chromeHidden: true,
      panel: null,
      panelBeforeFullscreen: undefined,
      panelBeforeChromeHidden: 'info',
    });
    expect(onChromeHiddenChange(hidden, true)).toBe(hidden);
    expect(onChromeHiddenChange(hidden, false)).toEqual(init);
  });

  it('交差 1：info → H → F → F → H で元の info を復元し、F 解除時はまだパネルを出さない', () => {
    const s0 = chromeState('info');
    const s1 = onChromeHiddenChange(s0, true);
    const s2 = onFullscreenChange(s1, true);
    expect(s2.panel).toBeNull();
    expect(s2.chromeHidden).toBe(true);
    expect(s2.fullscreen).toBe(true);
    const s3 = onFullscreenChange(s2, false);
    expect(s3.fullscreen).toBe(false);
    expect(s3.chromeHidden).toBe(true);
    expect(s3.panel).toBeNull();
    const s4 = onChromeHiddenChange(s3, false);
    expect(s4).toEqual(s0);
  });

  it('交差 2：info → H → F → H → F でフルスクリーン中の H 解除時はパネルを出さず、F 解除時に info を復元する', () => {
    const s0 = chromeState('info');
    const s1 = onChromeHiddenChange(s0, true);
    const s2 = onFullscreenChange(s1, true);
    const s3 = onChromeHiddenChange(s2, false);
    expect(s3.chromeHidden).toBe(false);
    expect(s3.fullscreen).toBe(true);
    expect(s3.panel).toBeNull();
    const s4 = onFullscreenChange(s3, false);
    expect(s4).toEqual(s0);
  });

  it('交差 3：queue → F → H → H → F で元の queue を復元する', () => {
    const s0 = chromeState('queue');
    const s1 = onFullscreenChange(s0, true);
    const s2 = onChromeHiddenChange(s1, true);
    const s3 = onChromeHiddenChange(s2, false);
    expect(s3.panel).toBeNull();
    const s4 = onFullscreenChange(s3, false);
    expect(s4).toEqual(s0);
  });

  it('交差 4：queue → F → H → F → H で F 解除時は非表示維持、H 解除時に queue を復元する', () => {
    const s0 = chromeState('queue');
    const s1 = onFullscreenChange(s0, true);
    const s2 = onChromeHiddenChange(s1, true);
    const s3 = onFullscreenChange(s2, false);
    expect(s3.panel).toBeNull();
    expect(s3.chromeHidden).toBe(true);
    const s4 = onChromeHiddenChange(s3, false);
    expect(s4).toEqual(s0);
  });

  it('交差 5：queue → F → フルスクリーン中に info を開く → H → H → F で FS 中は info、FS 解除で queue を復元する', () => {
    const s0 = chromeState('queue');
    const s1 = onFullscreenChange(s0, true);
    const s2: TheaterChromeState = { ...s1, panel: 'info' };
    const s3 = onChromeHiddenChange(s2, true);
    expect(s3.panel).toBeNull();
    const s4 = onChromeHiddenChange(s3, false);
    expect(s4.panel).toBe('info');
    const s5 = onFullscreenChange(s4, false);
    expect(s5).toEqual(s0);
  });

  it('交差 6：queue → F → フルスクリーン中に info を開く → H → F → H でウィンドウの元の queue を復元する', () => {
    const s0 = chromeState('queue');
    const s1 = onFullscreenChange(s0, true);
    const s2: TheaterChromeState = { ...s1, panel: 'info' };
    const s3 = onChromeHiddenChange(s2, true);
    const s4 = onFullscreenChange(s3, false);
    expect(s4.panel).toBeNull();
    const s5 = onChromeHiddenChange(s4, false);
    expect(s5).toEqual(s0);
  });

  it('交差 7：パネルなし（null）のまま H × F を交差しても null のまま保つ', () => {
    const s0 = chromeState(null);
    const s1 = onChromeHiddenChange(s0, true);
    const s2 = onFullscreenChange(s1, true);
    const s3 = onFullscreenChange(s2, false);
    const s4 = onChromeHiddenChange(s3, false);
    expect(s4).toEqual(s0);
  });
});
