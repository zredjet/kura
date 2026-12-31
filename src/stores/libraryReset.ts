/**
 * ライブラリ切り替え前後・切り替え失敗で前のライブラリが閉じたときの通知口。
 * `libraryStore` と `jobsStore` / `downloadsStore` / `playerActions` などの循環参照やモック結合を避けるための小さなハブ。
 */
const resetListeners = new Set<() => void>();
const beforeSwitchListeners = new Set<() => Promise<void> | void>();

/** ライブラリのリセット通知を受ける（戻り値で外す）。 */
export function onLibraryReset(listener: () => void): () => void {
  resetListeners.add(listener);
  return () => {
    resetListeners.delete(listener);
  };
}

/** 登録されている全リスナーへライブラリのリセットを通知する。 */
export function notifyLibraryReset(): void {
  for (const listener of resetListeners) listener();
}

/**
 * ライブラリを切り替える直前（Rust セッションが旧ライブラリのままの間）に呼ばれる前処理フック。
 * プレーヤーの旧ライブラリ再生状態フラッシュ・停止などに使う。
 */
export function onBeforeLibrarySwitch(listener: () => Promise<void> | void): () => void {
  beforeSwitchListeners.add(listener);
  return () => {
    beforeSwitchListeners.delete(listener);
  };
}

/** 登録されている全前処理フックを並列に実行して完了を待つ（失敗しても切替は継続）。 */
export async function notifyBeforeLibrarySwitch(): Promise<void> {
  const tasks: Promise<void>[] = [];
  for (const listener of beforeSwitchListeners) {
    tasks.push(
      Promise.resolve()
        .then(() => listener())
        .catch((err: unknown) => {
          console.warn('ライブラリ切替前の終了処理に失敗しました', err);
        }),
    );
  }
  await Promise.all(tasks);
}
