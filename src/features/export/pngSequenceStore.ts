import { create } from 'zustand';

import { onLibraryReset } from '../../stores/libraryReset';
import { useLibraryStore } from '../../stores/libraryStore';

/** 連番 PNG 書き出しダイアログの状態（M29-2）。 */
interface PngSequenceDialogState {
  itemId: number | null;
  /** 開いた時点で選択されていた Aseprite タグ名（あれば初期範囲に反映）。 */
  initialTag: string | null;
  /** 開いた時点のライブラリセッション連番（切替検知用）。 */
  openedSessionSeq: number | null;
}

export const usePngSequenceStore = create<PngSequenceDialogState>(() => ({
  itemId: null,
  initialTag: null,
  openedSessionSeq: null,
}));

/** 連番 PNG 書き出しダイアログを開く。 */
export function openPngSequenceDialog(itemId: number, initialTag: string | null = null): void {
  usePngSequenceStore.setState({
    itemId,
    initialTag,
    openedSessionSeq: useLibraryStore.getState().sessionSeq,
  });
}

/** 連番 PNG 書き出しダイアログを閉じる。 */
export function closePngSequenceDialog(): void {
  usePngSequenceStore.setState({ itemId: null, initialTag: null, openedSessionSeq: null });
}

onLibraryReset(() => {
  closePngSequenceDialog();
});
