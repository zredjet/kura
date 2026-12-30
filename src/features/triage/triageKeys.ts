import { isImeKey } from '../../lib/ime';
import { controlOwnsKey, isTextEntry } from '../../lib/keys';
import { hasDuration } from '../../ipc/kinds';
import { canEdit } from '../editor/editorKinds';
import { useTriageStore } from './triageStore';

/** 上位ダイアログ・メニュー・エディタがトリアージの上に開いているか。 */
function isOverlaidByModal(): boolean {
  return document.querySelector('[data-sheet], [role="menu"], [data-editor]') !== null;
}

/**
 * トリアージ表示中のキーボード操作（ADR-117：⌘Z の複数手履歴は持たず、直前 1 操作のトースト Undo と
 * セッション内の `←` 戻りだけを提供する）。処理したら true。
 */
export function handleTriageKey(e: KeyboardEvent): boolean {
  const state = useTriageStore.getState();
  if (!state.open || e.defaultPrevented || isImeKey(e) || isOverlaidByModal()) {
    return false;
  }

  // Esc はポップオーバーが開いていればそれだけ閉じ、なければトリアージを閉じる
  if (e.key === 'Escape' && !e.metaKey && !e.ctrlKey && !e.altKey) {
    if (state.popover !== 'none') {
      state.setPopover('none');
    } else {
      state.closeTriage();
    }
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

  if (/^[0-5]$/.test(key)) {
    void state.rateItem(Number(key));
    return true;
  }

  switch (key) {
    case 'f':
      void state.toggleFavorite();
      return true;
    case 't':
      if (state.detail && !state.busy) {
        state.setPopover('tags');
        return true;
      }
      return false;
    case 'm':
      if (state.detail && !state.busy) {
        state.setPopover('folders');
        return true;
      }
      return false;
    case 'x':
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
      // 音声・動画は誤ってスキップしないよう Space での送りを無効にする
      const kind = state.detail?.item.kind;
      if (kind && !hasDuration(kind)) {
        void state.skipAndNext();
        return true;
      }
      return false;
    }
    case 'e':
      if (state.detail && state.detail.trashedAt === null && canEdit(state.detail.item)) {
        state.openCurrentInEditor();
        return true;
      }
      return false;
    default:
      return false;
  }
}
