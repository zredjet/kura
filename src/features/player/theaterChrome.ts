/**
 * シアターの操作（上の操作・再生バー）の出し方の規則（純粋関数。design.md §3.1・ADR-128・ADR-274）。
 * - 再生中にマウスを `HIDE_AFTER_MS` 動かさなければ隠す。一時停止中・操作の上にポインタやフォーカスが
 *   あるとき・メニューやシートを開いているとき・入力欄で文字を入れているとき・シークバーや波形をドラッグしているときは
 *   隠さない。
 * - 明示的な操作非表示（`chromeHidden`、H キー・上部ボタン）では再生中・一時停止中を問わず上下バー・右パネルを隠し、
 *   ポインタ静止 `CURSOR_HIDE_AFTER_MS` でカーソルのみ隠す。
 * - フルスクリーン／操作非表示のいずれも右のパネルを退避し、出入りが交差しても元の状態を失わずに復元する。
 */

import type { PlayerPanel } from './playerStore';

/** 操作を隠すまでの、マウスを動かしていない時間。 */
export const HIDE_AFTER_MS = 3000;

/** 操作非表示モード（`chromeHidden`）中に、マウスカーソルのみを隠すまでの静止時間（ADR-274）。 */
export const CURSOR_HIDE_AFTER_MS = 1800;

export interface HideContext {
  playing: boolean;
  /** ポインタが操作の上にあるか。 */
  hovering: boolean;
  /** キーボードのフォーカスが操作の中にあるか。 */
  focusInControls: boolean;
  /** メニュー・シートが開いているか。 */
  menuOpen: boolean;
  /** 入力欄で文字を入れているか（右のパネルのタグの入力など）。 */
  typing: boolean;
  /** シークバー・波形をドラッグしているか（ADR-230）。 */
  scrubbing: boolean;
}

/** いま操作を隠してよいか。 */
export function canHideControls(c: HideContext): boolean {
  return c.playing && !c.hovering && !c.focusInControls && !c.menuOpen && !c.typing && !c.scrubbing;
}

/** 操作（上部・再生バー・アニメの操作の行）の上にポインタがあるかを保持するもの。 */
export interface HoverTracker {
  /** ポインタが部品に入った。 */
  enter(element: Element): void;
  /** ポインタが部品から出た（シアターを閉じた・一時停止したときも呼ぶ）。 */
  leave(): void;
  /** いま操作の上にあるか。入った部品が DOM から外れていれば（ポインタを乗せたまま行が消えた）ない。 */
  hovering(): boolean;
}

/**
 * ポインタの出入りを保持する。部品がポインタの下で DOM から外れると pointerleave が来ないので（アイテムを替えて
 * アニメの操作の行が消えたなど）、入った部品を持っておき、DOM に残っているときだけ乗っているとみなす。
 */
export function hoverTracker(): HoverTracker {
  let over: Element | null = null;
  return {
    enter: (element) => {
      over = element;
    },
    leave: () => {
      over = null;
    },
    hovering: () => over?.isConnected === true,
  };
}

export interface TheaterChromeState {
  fullscreen: boolean;
  chromeHidden: boolean;
  panel: PlayerPanel;
  /** フルスクリーンに入る前のパネル（出たら戻す。フルスクリーンでないときは undefined）。 */
  panelBeforeFullscreen: PlayerPanel | undefined;
  /** 操作を隠す前のパネル（出し直したら戻す。隠していないときは undefined）。 */
  panelBeforeChromeHidden: PlayerPanel | undefined;
}

/**
 * ウインドウのフルスクリーンが `on` になったときのパネルと退避状態（ADR-128・ADR-274）。
 * 操作非表示（`chromeHidden`）とフルスクリーンの出入りが交差しても元の右パネルを失わない。
 */
export function onFullscreenChange(state: TheaterChromeState, on: boolean): TheaterChromeState {
  if (on === state.fullscreen) {
    return state;
  }
  if (on) {
    if (state.chromeHidden) {
      return {
        ...state,
        fullscreen: true,
        panel: null,
        panelBeforeFullscreen:
          state.panelBeforeChromeHidden === undefined ? state.panel : state.panelBeforeChromeHidden,
        panelBeforeChromeHidden: null,
      };
    }
    return {
      ...state,
      fullscreen: true,
      panel: null,
      panelBeforeFullscreen: state.panel,
    };
  }
  const restored =
    state.panelBeforeFullscreen === undefined ? state.panel : state.panelBeforeFullscreen;
  if (state.chromeHidden) {
    return {
      ...state,
      fullscreen: false,
      panel: null,
      panelBeforeFullscreen: undefined,
      panelBeforeChromeHidden: restored,
    };
  }
  return {
    ...state,
    fullscreen: false,
    panel: restored,
    panelBeforeFullscreen: undefined,
  };
}

/** 明示的な操作非表示（`chromeHidden`、H キー・上部ボタン）を切り替えたときのパネルと退避状態（ADR-274）。 */
export function onChromeHiddenChange(
  state: TheaterChromeState,
  hidden: boolean,
): TheaterChromeState {
  if (hidden === state.chromeHidden) {
    return state;
  }
  if (hidden) {
    return {
      ...state,
      chromeHidden: true,
      panel: null,
      panelBeforeChromeHidden: state.panel,
    };
  }
  return {
    ...state,
    chromeHidden: false,
    panel:
      state.panelBeforeChromeHidden === undefined ? state.panel : state.panelBeforeChromeHidden,
    panelBeforeChromeHidden: undefined,
  };
}
