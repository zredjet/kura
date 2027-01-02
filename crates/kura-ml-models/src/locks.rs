//! Core ML モデルの 2 段階クロスプロセス `flock` 協調ロック。

use std::fs::{self, File, OpenOptions, TryLockError};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use kura_fs_os::open_flags::{self, is_flock_unsupported};

use super::manifest::{MlModelId, manifest};
use super::transport::ModelError;

/// 複数プロセス間で起動時掃除と進行中作業を協調させるルートロックファイル名（Level 1）。
pub(super) const MODELS_LOCK_FILE: &str = ".kura-models.lock";

/// モデル単位のクロスプロセス排他・共有ロックファイル名の接頭辞・接尾辞（Level 2）。
pub(super) const MODEL_LOCK_PREFIX: &str = ".kura-model-";
pub(super) const MODEL_LOCK_SUFFIX: &str = ".lock";

/// Level 1 共有ロック待機時のポーリング間隔と最大待機時間（他プロセスの起動時掃除との一時競合のみ）。
pub(super) const MODELS_LOCK_POLL_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(10);
pub(super) const MODELS_LOCK_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// OS ファイルロック（`flock`）の RAII ガード。
///
/// ドロップ時に fd を閉じる前に明示的に `unlock()` を実行することで、
/// 並行スレッドが子プロセス（`--kura-ml-worker` / `ffmpeg` 等）を `fork`→`exec` する一瞬に
/// fd が複製されていても OS ロックが残留するのを防ぐ（`library::lock::LibraryLock::release` と同等）。
pub(super) struct FlockGuard(pub(super) File);

impl Drop for FlockGuard {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) fn models_lock_path(models_dir: &Path) -> PathBuf {
    models_dir.join(MODELS_LOCK_FILE)
}

pub(super) fn model_lock_path(models_dir: &Path, id: MlModelId) -> PathBuf {
    models_dir.join(format!(
        "{MODEL_LOCK_PREFIX}{}{MODEL_LOCK_SUFFIX}",
        id.slug()
    ))
}

pub(super) fn verify_models_dir_is_dir(models_dir: &Path) -> Result<(), ModelError> {
    match fs::symlink_metadata(models_dir) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(ModelError::Invalid(
            "モデル保存先が通常ディレクトリではありません（シンボリックリンク不可）".into(),
        )),
        Err(e) => Err(ModelError::Io(e)),
    }
}

/// 開放済み（または `flock` 取得直後）のロックファイルが、現時点の `models_dir` 配下にある
/// 同一通常ファイル `(dev, ino)` であることを再検証し、開放途中のシンボリックリンク／ディレクトリ差し替え TOCTOU を防ぐ。
pub(super) fn verify_lock_file_identity(
    models_dir: &Path,
    file: &File,
    lock_path: &Path,
) -> Result<(), ModelError> {
    verify_models_dir_is_dir(models_dir)?;
    let fd_meta = file.metadata()?;
    if !fd_meta.file_type().is_file() {
        return Err(ModelError::Invalid(format!(
            "ロックファイルが通常ファイルではありません: {}",
            lock_path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let path_meta = fs::symlink_metadata(lock_path).map_err(|e| {
            ModelError::Invalid(format!(
                "ロックファイルの検証に失敗しました（{}）: {e}",
                lock_path.display()
            ))
        })?;
        if !path_meta.file_type().is_file() {
            return Err(ModelError::Invalid(format!(
                "ロックファイルが通常ファイルではありません: {}",
                lock_path.display()
            )));
        }
        if (fd_meta.dev(), fd_meta.ino()) != (path_meta.dev(), path_meta.ino()) {
            return Err(ModelError::Invalid(format!(
                "ロックファイルが開放中に差し替えられました: {}",
                lock_path.display()
            )));
        }
    }
    Ok(())
}

fn validate_opened_lock_file(
    models_dir: &Path,
    file: File,
    lock_path: &Path,
) -> Result<File, ModelError> {
    verify_lock_file_identity(models_dir, &file, lock_path)?;
    Ok(file)
}

fn map_lock_open_error(err: std::io::Error, lock_path: &Path) -> ModelError {
    if err.raw_os_error() == Some(open_flags::ELOOP_RAW) {
        return ModelError::Invalid(format!(
            "ロックファイルがシンボリックリンクのため拒否しました: {}",
            lock_path.display()
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(lock_path)
        && !meta.file_type().is_file()
    {
        return ModelError::Invalid(format!(
            "ロックファイルが通常ファイルではありません: {}",
            lock_path.display()
        ));
    }
    ModelError::Io(err)
}

/// `models_dir` が通常ディレクトリであることを検証し、`O_NOFOLLOW | O_NONBLOCK` かつ
/// `0o600`・通常ファイル＋`(dev, ino)` 確認付きでロックファイルを開く（必要時は作成、決して unlink しない）。
pub(super) fn open_regular_lock_file_create(
    models_dir: &Path,
    lock_path: &Path,
) -> Result<File, ModelError> {
    verify_models_dir_is_dir(models_dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .custom_flags(open_flags::O_NOFOLLOW | open_flags::O_NONBLOCK)
        .mode(0o600)
        .open(lock_path)
        .map_err(|e| map_lock_open_error(e, lock_path))?;
    validate_opened_lock_file(models_dir, file, lock_path)
}

/// `models_dir` が通常ディレクトリであることを検証し、既存のロックファイルだけを
/// `O_NOFOLLOW | O_NONBLOCK` かつ通常ファイル＋`(dev, ino)` 確認付きで開く（不在時は `Ok(None)`・一切作成しない）。
pub(super) fn open_regular_lock_file_existing(
    models_dir: &Path,
    lock_path: &Path,
) -> Result<Option<File>, ModelError> {
    match fs::symlink_metadata(models_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return Err(ModelError::Invalid(
                "モデル保存先が通常ディレクトリではありません（シンボリックリンク不可）".into(),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ModelError::Io(e)),
    }
    match OpenOptions::new()
        .read(true)
        .custom_flags(open_flags::O_NOFOLLOW | open_flags::O_NONBLOCK)
        .open(lock_path)
    {
        Ok(file) => validate_opened_lock_file(models_dir, file, lock_path).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(map_lock_open_error(e, lock_path)),
    }
}

fn try_flock_exclusive(
    models_dir: &Path,
    lock_path: &Path,
    file: File,
    busy_msg: impl FnOnce() -> String,
) -> Result<Option<FlockGuard>, ModelError> {
    match file.try_lock() {
        Ok(()) => {
            let guard = FlockGuard(file);
            verify_lock_file_identity(models_dir, &guard.0, lock_path)?;
            Ok(Some(guard))
        }
        Err(TryLockError::WouldBlock) => Err(ModelError::Busy(busy_msg())),
        Err(TryLockError::Error(e)) if is_flock_unsupported(&e) => Ok(None),
        Err(TryLockError::Error(e)) => Err(ModelError::Io(e)),
    }
}

fn try_flock_shared(
    models_dir: &Path,
    lock_path: &Path,
    file: File,
    busy_msg: impl FnOnce() -> String,
) -> Result<Option<FlockGuard>, ModelError> {
    match file.try_lock_shared() {
        Ok(()) => {
            let guard = FlockGuard(file);
            verify_lock_file_identity(models_dir, &guard.0, lock_path)?;
            Ok(Some(guard))
        }
        Err(TryLockError::WouldBlock) => Err(ModelError::Busy(busy_msg())),
        Err(TryLockError::Error(e)) if is_flock_unsupported(&e) => Ok(None),
        Err(TryLockError::Error(e)) => Err(ModelError::Io(e)),
    }
}

/// Level 1（`.kura-models.lock`）の非ブロッキング排他ロック（起動時掃除用）。
pub(super) fn try_acquire_models_exclusive_lock(
    models_dir: &Path,
) -> Result<Option<FlockGuard>, ModelError> {
    let lock_path = models_lock_path(models_dir);
    let file = open_regular_lock_file_create(models_dir, &lock_path)?;
    try_flock_exclusive(models_dir, &lock_path, file, || {
        "別プロセスが AI モデルを操作中のため一時掃除を見送ります".into()
    })
}

/// Level 1（`.kura-models.lock`）の単発非ブロッキング共有ロック（起動時掃除の個別モデル復元フォールバック用）。
pub(super) fn try_acquire_models_shared_lock_nonblocking(
    models_dir: &Path,
) -> Result<Option<FlockGuard>, ModelError> {
    let lock_path = models_lock_path(models_dir);
    let file = open_regular_lock_file_create(models_dir, &lock_path)?;
    try_flock_shared(models_dir, &lock_path, file, || {
        "別プロセスが AI モデルの起動時掃除を実行中のため見送ります".into()
    })
}

/// Level 1（`.kura-models.lock`）のキャンセル可能ポーリング共有ロック（変更操作用）。
pub(super) fn acquire_models_shared_lock_cancellable(
    models_dir: &Path,
    cancel: &AtomicBool,
    max_wait: std::time::Duration,
    #[cfg(test)] on_first_would_block: Option<&dyn Fn()>,
) -> Result<Option<FlockGuard>, ModelError> {
    if cancel.load(Ordering::Acquire) {
        return Err(ModelError::Canceled);
    }
    let lock_path = models_lock_path(models_dir);
    let file = open_regular_lock_file_create(models_dir, &lock_path)?;
    let start = std::time::Instant::now();
    #[cfg(test)]
    let mut notified_would_block = false;
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(ModelError::Canceled);
        }
        match file.try_lock_shared() {
            Ok(()) => {
                let guard = FlockGuard(file);
                verify_lock_file_identity(models_dir, &guard.0, &lock_path)?;
                return Ok(Some(guard));
            }
            Err(TryLockError::WouldBlock) => {
                #[cfg(test)]
                if !notified_would_block {
                    notified_would_block = true;
                    if let Some(cb) = on_first_would_block {
                        cb();
                    }
                }
                let elapsed = start.elapsed();
                if elapsed >= max_wait {
                    return Err(ModelError::Busy(
                        "別プロセスが AI モデルの管理作業を実行中です。しばらくしてからやり直してください"
                            .into(),
                    ));
                }
                let remaining = max_wait.saturating_sub(elapsed);
                std::thread::sleep(MODELS_LOCK_POLL_INTERVAL.min(remaining));
            }
            Err(TryLockError::Error(e)) if is_flock_unsupported(&e) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(ModelError::Io(e)),
        }
    }
}

/// Level 2（`.kura-model-<slug>.lock`）の非ブロッキング排他ロック（変更操作・モデル別起動時掃除用）。
pub(super) fn try_acquire_model_exclusive_lock(
    models_dir: &Path,
    id: MlModelId,
) -> Result<Option<FlockGuard>, ModelError> {
    let lock_path = model_lock_path(models_dir, id);
    let file = open_regular_lock_file_create(models_dir, &lock_path)?;
    try_flock_exclusive(models_dir, &lock_path, file, || {
        format!(
            "{} は別プロセスで処理中または推論で使用中です。完了してからやり直してください",
            manifest(id).display_name
        )
    })
}

/// Level 2（`.kura-model-<slug>.lock`）の非ブロッキング共有ロック（推論リース・深部検証・状態確認用）。
///
/// ディスク不作成規約：
/// - `models_dir` 不在時は何も作成せず `NotInstalled` を返す（シンボリックリンク・非ディレクトリは `Invalid`）。
/// - `<slug>` 不在時は `create(false)` で既存ロックのみ確認し、ロック不在なら何も作成せず `NotInstalled`、
///   別プロセスが導入・削除中（排他保持中）なら `Busy` を返す。
/// - `<slug>` が通常ディレクトリ以外の異常状態かつ既存ロック不在のときは何も作成せず `Corrupt` を返す
///   （`Ok(None)` は `is_flock_unsupported` 時のみ）。
/// - `<slug>` が通常ディレクトリとして存在するときは、まず `O_RDONLY` の既存ロック確認を行い
///   （読み取り専用 `0400` ロックファイルでも `LOCK_SH` 可能）、不在（`Ok(None)`）のときだけ
///   `create(true)` へフォールバックして（旧バージョン導入済みモデル互換）共有ロックを取得する。
pub(super) fn try_acquire_model_shared_lock_for_read(
    models_dir: &Path,
    id: MlModelId,
) -> Result<Option<FlockGuard>, ModelError> {
    match fs::symlink_metadata(models_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return Err(ModelError::Invalid(
                "モデル保存先が通常ディレクトリではありません（シンボリックリンク不可）".into(),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ModelError::NotInstalled(format!(
                "AI モデル {} は未導入です",
                id.id()
            )));
        }
        Err(e) => return Err(ModelError::Io(e)),
    }

    let slug_dir = models_dir.join(id.slug());
    let lock_path = model_lock_path(models_dir, id);
    let file = match fs::symlink_metadata(&slug_dir) {
        Ok(meta) if meta.file_type().is_dir() => {
            match open_regular_lock_file_existing(models_dir, &lock_path)? {
                Some(f) => f,
                None => open_regular_lock_file_create(models_dir, &lock_path)?,
            }
        }
        Ok(_) => match open_regular_lock_file_existing(models_dir, &lock_path)? {
            Some(f) => f,
            None => {
                return Err(ModelError::Corrupt(format!(
                    "AI モデル {} のフォルダが通常ディレクトリではありません",
                    id.id()
                )));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match open_regular_lock_file_existing(models_dir, &lock_path)? {
                Some(f) => f,
                None => {
                    return Err(ModelError::NotInstalled(format!(
                        "AI モデル {} は未導入です",
                        id.id()
                    )));
                }
            }
        }
        Err(e) => return Err(ModelError::Io(e)),
    };

    try_flock_shared(models_dir, &lock_path, file, || {
        format!(
            "AI モデル {} は別プロセスで導入または削除の処理中です",
            id.id()
        )
    })
}

/// 2 段階クロスプロセス変更ロック（厳格順序：Level 1 共有 → Level 2 排他）。
///
/// フィールド宣言順によりドロップ時は必ず Level 2（モデル別排他）を先に解放し、
/// その後に Level 1（ルート共有）を解放する。
pub(super) struct ModelMutationLock {
    _model_exclusive: Option<FlockGuard>,
    _models_shared: Option<FlockGuard>,
}

impl ModelMutationLock {
    pub(super) fn acquire(
        models_dir: &Path,
        id: MlModelId,
        cancel: &AtomicBool,
    ) -> Result<Self, ModelError> {
        Self::acquire_with_timeout(models_dir, id, cancel, MODELS_LOCK_MAX_WAIT)
    }

    pub(super) fn acquire_with_timeout(
        models_dir: &Path,
        id: MlModelId,
        cancel: &AtomicBool,
        models_lock_wait: std::time::Duration,
    ) -> Result<Self, ModelError> {
        #[cfg(test)]
        {
            Self::acquire_with_timeout_and_hook(models_dir, id, cancel, models_lock_wait, None)
        }
        #[cfg(not(test))]
        {
            let models_shared =
                acquire_models_shared_lock_cancellable(models_dir, cancel, models_lock_wait)?;
            if cancel.load(Ordering::Acquire) {
                return Err(ModelError::Canceled);
            }
            let model_exclusive = try_acquire_model_exclusive_lock(models_dir, id)?;
            Ok(Self {
                _model_exclusive: model_exclusive,
                _models_shared: models_shared,
            })
        }
    }

    #[cfg(test)]
    pub(super) fn acquire_with_timeout_and_hook(
        models_dir: &Path,
        id: MlModelId,
        cancel: &AtomicBool,
        models_lock_wait: std::time::Duration,
        on_first_would_block: Option<&dyn Fn()>,
    ) -> Result<Self, ModelError> {
        let models_shared = acquire_models_shared_lock_cancellable(
            models_dir,
            cancel,
            models_lock_wait,
            on_first_would_block,
        )?;
        if cancel.load(Ordering::Acquire) {
            return Err(ModelError::Canceled);
        }
        let model_exclusive = try_acquire_model_exclusive_lock(models_dir, id)?;
        Ok(Self {
            _model_exclusive: model_exclusive,
            _models_shared: models_shared,
        })
    }
}
