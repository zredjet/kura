import { useEffect } from 'react';

import { isImeKey } from '../../lib/ime';
import { controlOwnsKey, isReplayed, isTextEntry } from '../../lib/keys';
import { applySeekAction, seekKeyAction } from '../../lib/seekKeys';
import { setRating } from '../library/actions';
import { IMAGE_BIG_STEP_MS, IMAGE_STEP_MS } from './PlayBar';
import { canEdit, openEditor } from '../editor/editorKinds';
import {
  cycleRepeat,
  playerController,
  theaterSeekTarget,
  toggleFullscreen,
  toggleShuffle,
} from './playerActions';
import { usePlayerStore } from './playerStore';

/** シアターの上にダイアログ・メニュー・ポップオーバー・画像エディタ・トリアージ・フォント比較・類似整理が開いているか。 */
function isBlocked(): boolean {
  return (
    document.querySelector(
      '[data-sheet], [role="menu"], [data-editor], [data-triage], [data-font-compare], [data-near-dup], [data-popover]',
    ) !== null
  );
}

/**
 * 画像の表示時間の増減キー（[ / ⇧[ は −1、] / ⇧] は +1、ほかは 0。ADR-274）。
 * US・macOS JIS 両配列とも英数入力時の `e.key` が `[` / `{` / `]` / `}` として届くため、
 * `src/lib/seekKeys.ts` と同様に `e.key` のみで判定し、物理 `e.code` フォールバックによる
 * JIS かな・全角（`「`・`゛`・`＠`）や欧州配列での誤爆・方向逆転を防ぐ。
 */
function imageStepDirection(key: string): -1 | 0 | 1 {
  if (key === '[' || key === '{') return -1;
  if (key === ']' || key === '}') return 1;
  return 0;
}

/** シアターで今出している項目（画像・音声）をエディタで開く（再生は一時停止し、操作非表示も戻す）。開けない種類なら false。 */
export function editCurrentItem(): boolean {
  const controller = playerController();
  const store = usePlayerStore.getState();
  const itemId = store.snapshot.itemId;
  const item = itemId !== null ? controller.item(itemId) : undefined;
  if (!item || !canEdit(item)) {
    return false;
  }
  if (store.chromeHidden) {
    store.setChromeHidden(false);
  }
  controller.pause();
  void openEditor(item);
  return true;
}

/** シアターのキー操作（docs/playlists.md §6.3、design.md §6）。処理したら true。 */
export function handlePlayerKey(e: KeyboardEvent): boolean {
  if (e.defaultPrevented || isBlocked() || isImeKey(e)) {
    return false;
  }
  // 文字を打つ欄の中ではキーを受けない（esc もシアターを閉じず、入力欄から抜けるだけ）。スライダー・選択などの上では、
  // その部品が使うキー（スライダーは矢印・Home・End）だけを任せ、Space・esc・F などは受ける（ADR-230）
  if (isTextEntry(e.target) || controlOwnsKey(e.target, e.key)) {
    return false;
  }
  const controller = playerController();
  const store = usePlayerStore.getState();
  const key = e.key.length === 1 ? e.key.toLowerCase() : e.key;

  if (e.metaKey) {
    if (key === 'i' && !e.shiftKey) {
      store.togglePanel('info');
      return true;
    }
    if (key === 'e' && !e.shiftKey && !e.altKey) {
      // エディタ（M12・M13）：今の画像・音声を開く（スライドショー・再生は止める）
      return editCurrentItem();
    }
    return false;
  }
  if (e.ctrlKey || e.altKey) {
    return false;
  }
  switch (key) {
    case ' ':
      controller.togglePlay();
      return true;
    case 'ArrowRight':
      // ⇧→ はユニット単位なら次のユニットの先頭（ファイル単位では次のスロット）
      if (e.shiftKey) {
        controller.nextUnit();
      } else {
        controller.next();
      }
      return true;
    case 'ArrowLeft':
      if (e.shiftKey) {
        controller.prevUnit();
      } else {
        controller.prev();
      }
      return true;
    case 's':
      void toggleShuffle();
      return true;
    case 't':
      store.requestTagFocus();
      return true;
    case 'r':
      cycleRepeat();
      return true;
    case 'f':
      toggleFullscreen();
      return true;
    case 'h':
      if (!e.shiftKey && !isReplayed(e)) {
        if (!e.repeat) {
          store.toggleChromeHidden();
        }
        return true;
      }
      return false;
    case 'Escape':
      // 操作非表示ならまず出し直し、次にフルスクリーンを抜け、最後でライブラリへ（ADR-128・ADR-274）
      if (store.chromeHidden) {
        store.setChromeHidden(false);
      } else if (store.fullscreen) {
        toggleFullscreen();
      } else {
        store.setMode('mini');
      }
      return true;
    default:
      break;
  }
  if (!isReplayed(e)) {
    const imageDir = imageStepDirection(key);
    if (imageDir !== 0) {
      const step = e.shiftKey || key === '{' || key === '}' ? IMAGE_BIG_STEP_MS : IMAGE_STEP_MS;
      controller.stepImage(imageDir * step);
      return true;
    }
  }
  if (/^[0-5]$/.test(key)) {
    const itemId = store.snapshot.itemId;
    if (itemId !== null) {
      void setRating([itemId], Number(key));
      return true;
    }
  }
  // シーク（, . で 1 コマ、⇧, ⇧. で 1 秒、J・L で 5 秒、K で再生／一時停止。ADR-230）
  const action = seekKeyAction(e);
  if (action !== null && store.snapshot.itemId !== null) {
    applySeekAction(action, theaterSeekTarget());
    return true;
  }
  return false;
}

/** シアターを出しているあいだ、キー操作を受け付ける（ライブラリのキー操作より先に）。 */
export function usePlayerKeys(enabled: boolean): void {
  useEffect(() => {
    if (!enabled) {
      return;
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (handlePlayerKey(e)) {
        e.preventDefault();
        e.stopPropagation();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [enabled]);
}
