/**
 * ライブラリ切り替え・切り替え失敗で前のライブラリが閉じたときの通知口。
 * `libraryStore` と `jobsStore` / `downloadsStore` などの循環参照やモック結合を避けるための小さなハブ。
 */
const listeners = new Set<() => void>();

/** ライブラリのリセット通知を受ける（戻り値で外す）。 */
export function onLibraryReset(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** 登録されている全リスナーへライブラリのリセットを知らせる。 */
export function notifyLibraryReset(): void {
  for (const listener of listeners) listener();
}
