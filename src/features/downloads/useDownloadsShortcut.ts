import { useEffect } from 'react';

import { isDownloadsShortcutBlocked } from '../../app/overlayGuard';
import { useViewStore } from '../../stores/viewStore';

/** ⌘⇧D でダウンロードの画面を開く（design.md §6）。 */
export function useDownloadsShortcut(): void {
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (
        e.metaKey &&
        e.shiftKey &&
        !e.altKey &&
        !e.ctrlKey &&
        e.key.toLowerCase() === 'd' &&
        !isDownloadsShortcutBlocked()
      ) {
        e.preventDefault();
        useViewStore.getState().openDownloads();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);
}
