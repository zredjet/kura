import { isImeKey } from '../../lib/ime';
import { controlOwnsKey, isReplayed, isTextEntry } from '../../lib/keys';
import { applySeekAction, seekKeyAction } from '../../lib/seekKeys';
import { hasDuration } from '../../ipc/kinds';
import { canEdit } from '../editor/editorKinds';
import { quickLookAnimTarget, quickLookSeekTarget } from '../library/quickLookMedia';
import { useTriageStore } from './triageStore';

/** 上位ダイアログ・メニュー・エディタ・フォント比較・類似整理がトリアージの上に開いているか。 */
function isOverlaidByModal(): boolean {
  return (
    document.querySelector(
      '[data-sheet], [role="menu"], [data-editor], [data-font-compare], [data-near-dup]',
    ) !== null
  );
}

/**
 * トリアージ表示中のキーボード操作（ADR-117：⌘Z の複数操作履歴は持たず、直前 1 操作のトースト Undo と
 * セッション内の `←` 戻りだけを提供する）。処理したら true。
 */
export function handleTriageKey(e: KeyboardEvent): boolean {
  const state = useTriageStore.getState();
  if (!state.open || e.defaultPrevented || isImeKey(e) || isReplayed(e) || isOverlaidByModal()) {
    return false;
  }

  // Esc はポップオーバーが開いていればそれだけ閉じる。
  // ポップオーバー外のテキスト入力中（TimeJump 等）は入力側のキャンセルを優先して横取りしない。
  if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
    if (state.popover !== 'none') {
      state.setPopover('none');
      return true;
    }
    if (isTextEntry(e.target)) {
      return false;
    }
    state.closeTriage();
    return true;
  }

  // テキスト入力中・ポップオーバー表示中は単一キー操作を完全に抑止する
  if (
    state.popover !== 'none' ||
    isTextEntry(e.target) ||
    controlOwnsKey(e.target, e.key) ||
    e.metaKey ||
    e.ctrlKey ||
    e.altKey
  ) {
    return false;
  }

  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;

  if (state.phase === 'done') {
    if (key === 'ArrowLeft' && state.queue.length > 0) {
      void state.stepBack();
      return true;
    }
    return false;
  }

  if (state.phase !== 'ready') {
    return false;
  }

  const readyItem = state.detailStatus === 'ready' && state.detail !== null ? state.detail : null;
  const activeItem = readyItem && readyItem.trashedAt === null ? readyItem : null;

  // 動画・音声の再生操作（J/K/L/,/./⇧,/⇧.）を QuickLookControls と連動させる（ADR-230）
  if (activeItem && hasDuration(activeItem.item.kind)) {
    const action = seekKeyAction(e);
    const target = action !== null ? quickLookSeekTarget() : null;
    if (action !== null && target !== null) {
      applySeekAction(action, target);
      return true;
    }
  }
  // アニメ画像・Aseprite・格子スプライト表示中の , / . による 1 コマ送り（M29-2）
  if (activeItem && activeItem.item.kind === 'image') {
    const action = seekKeyAction(e);
    if (action?.kind === 'frame') {
      const animTarget = quickLookAnimTarget();
      if (animTarget !== null && animTarget.step(action.dir)) {
        return true;
      }
    }
  }

  if (/^[0-5]$/.test(key)) {
    if (e.repeat || !activeItem || state.busy) {
      return false;
    }
    void state.rateItem(Number(key));
    return true;
  }

  switch (key) {
    case 'f':
      if (e.repeat || !activeItem || state.busy) {
        return false;
      }
      void state.toggleFavorite();
      return true;
    case 't':
      if (activeItem && !state.busy) {
        state.setPopover('tags');
        return true;
      }
      return false;
    case 'm':
      if (activeItem && !state.busy) {
        state.setPopover('folders');
        return true;
      }
      return false;
    case 'x':
      if (e.repeat || !activeItem || state.busy) {
        return false;
      }
      void state.trashCurrent();
      return true;
    case 's':
    case 'ArrowRight':
      void state.skipAndNext();
      return true;
    case 'ArrowLeft':
      void state.stepBack();
      return true;
    case ' ': {
      // フォーカス中のボタンでは Space 本来のクリック動作を優先する
      if (
        e.target instanceof HTMLButtonElement ||
        (e.target instanceof Element && e.target.closest('button') !== null)
      ) {
        return false;
      }
      const kind = activeItem?.item.kind;
      if (!kind) {
        return false;
      }
      // 音声・動画はスキップせず再生／一時停止に切り替える
      if (hasDuration(kind)) {
        const target = quickLookSeekTarget();
        if (target) {
          target.togglePlay();
          return true;
        }
        return false;
      }
      void state.skipAndNext();
      return true;
    }
    case 'e':
      if (activeItem && !state.busy && canEdit(activeItem.item)) {
        state.openCurrentInEditor();
        return true;
      }
      return false;
    default:
      return false;
  }
}
