//! Core ML モデルの管理主体・状態照会・推論リース・深部整合性検証（M32b-1）。
//!
//! 保存レイアウト：
//! `<models_dir>/<slug>/<manifest_digest_short>/`
//!   - `<bundle>.mlmodelc/`（1 つ以上）
//!   - `installed.json`（[`InstalledReceipt`]）
//!
//! セキュリティ・クラッシュ安全性：
//! - ルート・中間・対象・ソースのシンボリックリンクをすべて拒否する（`O_NOFOLLOW | O_NONBLOCK` 併用）。
//! - 相対パス上の `..`・絶対パス・バックスラッシュ・NUL を拒否する。
//! - オンライン取得・オフラインローカル読込ともに全ファイル厳密 SHA-256 検証を必須とし、
//!   未検証バイパスを許さない。
//! - 一時作業は `.tmp-<slug>-<pid>-<seq>/`（`0700`）に隔離し、RAII ガードと 2 段階 `flock` 協調
//!   （Level 1 `<models_dir>/.kura-models.lock` → Level 2 `<models_dir>/.kura-model-<slug>.lock`）
//!   付きの起動時掃除 [`MlModelManager::cleanup_stale_staging`]（`.old-*` 復元含む）で残骸を残さない。
//! - モデル単位のプロセス内／クロスプロセス排他ロックと推論リース [`ModelInferenceLease`] により、
//!   ダウンロード中・導入中・削除中・推論中の同一モデル競合を防ぎつつ、別モデル同士は並列実行できる。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::fs_ops::{
    check_no_symlinks_between, create_dir_0700, ensure_no_symlinks_under, hash_directory_tree_mon,
    safe_join_rel, sha256_file_bounded_mon,
};
#[cfg(test)]
use super::locks::MODELS_LOCK_MAX_WAIT;
use super::locks::{ModelMutationLock, try_acquire_model_shared_lock_for_read};
use super::manifest::{MlModelId, ModelManifest, ModelPackageFormat, all_manifests, manifest};
use super::receipt::read_and_validate_receipt;
use super::transport::{ModelCompiler, ModelDownloader, ModelError};
use super::types::{ActivePhase, LeaseCountGuard, ManagerState, NEXT_MANAGER_ID, STAGING_SEQ};

pub use super::types::{
    CompiledArtifactReceipt, InstallSource, InstalledReceipt, MlModelStatus, ModelActionKind,
    ModelDownloadReservation, ModelInferenceLease, ModelLastError, ModelProgress,
    ModelProgressPhase,
};

/// Core ML モデルの管理主体。アプリ起動ごとに 1 つ保持する。
pub struct MlModelManager {
    pub(super) manager_id: u64,
    pub(super) models_dir: PathBuf,
    pub(super) downloader: Arc<dyn ModelDownloader>,
    pub(super) compiler: Arc<dyn ModelCompiler>,
    pub(super) state: Mutex<ManagerState>,
    #[cfg(test)]
    pub(super) verify_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    pub(super) l1_would_block_hook: Option<Arc<dyn Fn(MlModelId) + Send + Sync>>,
}

impl std::fmt::Debug for MlModelManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MlModelManager")
            .field("manager_id", &self.manager_id)
            .field("models_dir", &self.models_dir)
            .finish()
    }
}

impl MlModelManager {
    /// 指定ルートディレクトリと輸送／コンパイル実装から管理主体を作る。
    pub fn new(
        models_dir: PathBuf,
        downloader: Arc<dyn ModelDownloader>,
        compiler: Arc<dyn ModelCompiler>,
    ) -> Self {
        Self {
            manager_id: NEXT_MANAGER_ID.fetch_add(1, Ordering::Relaxed),
            models_dir,
            downloader,
            compiler,
            state: Mutex::new(ManagerState::default()),
            #[cfg(test)]
            verify_hook: None,
            #[cfg(test)]
            l1_would_block_hook: None,
        }
    }

    /// モデル保存ルート（`~/Library/Application Support/dev.kura.Kura/models`）。
    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    /// モデル保存ルートが通常ディレクトリとして実在するか（シンボリックリンク非追従）。
    pub fn models_dir_exists(&self) -> bool {
        fs::symlink_metadata(&self.models_dir).is_ok_and(|m| m.file_type().is_dir())
    }

    /// 指定モデルの直近失敗記録を返す（成功・キャンセル・再開始で消去される）。
    pub fn last_error(&self, id: MlModelId) -> Option<ModelLastError> {
        self.lock_state().last_errors.get(&id).cloned()
    }

    pub(super) fn lock_state(&self) -> std::sync::MutexGuard<'_, ManagerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 指定モデルの現在状態を返す（ダウンロード中・検証中・コンパイル中も含む）。
    pub fn status(&self, id: MlModelId) -> MlModelStatus {
        {
            let st = self.lock_state();
            if let Some(task) = st.active.get(&id) {
                return match &task.phase {
                    ActivePhase::Downloading {
                        bytes_downloaded,
                        total_bytes,
                        current_file,
                    } => MlModelStatus::Downloading {
                        run_id: task.run_id,
                        bytes_downloaded: *bytes_downloaded,
                        total_bytes: *total_bytes,
                        current_file: current_file.clone(),
                    },
                    ActivePhase::Verifying {
                        bytes_downloaded,
                        total_bytes,
                        current_file,
                    } => MlModelStatus::Verifying {
                        run_id: task.run_id,
                        bytes_downloaded: *bytes_downloaded,
                        total_bytes: *total_bytes,
                        current_file: current_file.clone(),
                    },
                    ActivePhase::Compiling { step } | ActivePhase::Importing { step } => {
                        MlModelStatus::Compiling {
                            run_id: task.run_id,
                            step: step.clone(),
                        }
                    }
                    ActivePhase::Deleting => MlModelStatus::NotInstalled,
                };
            }
        }
        let _model_shared = match try_acquire_model_shared_lock_for_read(&self.models_dir, id) {
            Ok(lock) => lock,
            Err(ModelError::NotInstalled(_)) => return MlModelStatus::NotInstalled,
            Err(ModelError::Busy(_)) => {
                return MlModelStatus::Busy {
                    reason: "別プロセスで処理中…".into(),
                };
            }
            Err(ModelError::Corrupt(reason)) | Err(ModelError::Invalid(reason)) => {
                return MlModelStatus::Corrupt { reason };
            }
            Err(err) => {
                return MlModelStatus::Corrupt {
                    reason: format!("モデル状態を確認できません: {err}"),
                };
            }
        };
        let disk = self.inspect_disk_status(id);
        drop(_model_shared);
        if let MlModelStatus::Ready {
            ref manifest_digest,
            installed_at,
            ..
        } = disk
        {
            let gen_key = format!("{manifest_digest}:{installed_at}");
            let st = self.lock_state();
            if let Some((bad_gen, reason)) = st.corrupt_generations.get(&id)
                && bad_gen == &gen_key
            {
                return MlModelStatus::Corrupt {
                    reason: reason.clone(),
                };
            }
        }
        disk
    }

    /// 全モデルの合計導入済みバイト数。
    pub fn total_installed_bytes(&self) -> u64 {
        all_manifests()
            .iter()
            .map(|m| match self.status(m.id) {
                MlModelStatus::Ready { size_bytes, .. } => size_bytes,
                _ => 0,
            })
            .fold(0u64, u64::saturating_add)
    }

    /// 導入済みモデルのディレクトリパスを解決して返す（未導入・破損時はエラー）。
    pub fn resolve_installed(&self, id: MlModelId) -> Result<PathBuf, ModelError> {
        match self.status(id) {
            MlModelStatus::Ready { path, .. } => Ok(path),
            MlModelStatus::NotInstalled => Err(ModelError::NotInstalled(format!(
                "AI モデル {} は未導入です。設定の「AIモデル」から導入してください",
                id.id()
            ))),
            MlModelStatus::Downloading { .. }
            | MlModelStatus::Verifying { .. }
            | MlModelStatus::Compiling { .. } => Err(ModelError::Busy(format!(
                "AI モデル {} は導入処理中です。完了してからやり直してください",
                id.id()
            ))),
            MlModelStatus::Busy { .. } => Err(ModelError::Busy(format!(
                "AI モデル {} は別プロセスで処理中です。完了してからやり直してください",
                id.id()
            ))),
            MlModelStatus::Corrupt { reason } => Err(ModelError::Corrupt(format!(
                "AI モデル {} が破損しています（{reason}）。設定から再導入してください",
                id.id()
            ))),
        }
    }

    /// 推論用の保護リースを取得する（導入済み検証＋削除／再導入排他）。
    ///
    /// `ManagerState` ロックを解放した状態でディスク検証および起動後初回世代の深部 SHA-256 検証を行い、
    /// 他モデルのキャンセルや状態確認を一切ブロックしない。
    pub fn acquire_inference_lease(
        self: &Arc<Self>,
        id: MlModelId,
    ) -> Result<ModelInferenceLease, ModelError> {
        self.acquire_inference_lease_cancellable(id, None)
    }

    /// キャンセル監視付きで推論用の保護リースを取得する（起動後初回 SHA-256 検証中も即時中止可）。
    pub fn acquire_inference_lease_cancellable(
        self: &Arc<Self>,
        id: MlModelId,
        mon: Option<&dyn kura_engine::Monitor>,
    ) -> Result<ModelInferenceLease, ModelError> {
        if mon.is_some_and(|m| m.canceled()) {
            return Err(ModelError::Canceled);
        }
        let cached_gen = {
            let mut st = self.lock_state();
            if st.active.contains_key(&id) {
                return Err(ModelError::Busy(format!(
                    "AI モデル {} は導入または削除の処理中です",
                    id.id()
                )));
            }
            // 先に仮リース枠を立ててロック外検証中の削除／再導入を排他しつつ、ミューテックス自体は即解放する
            *st.inference_leases.entry(id).or_insert(0) += 1;
            st.verified_generations.get(&id).cloned()
        };
        let mut lease_guard = LeaseCountGuard::new(self, id);

        let model_shared_lock = match try_acquire_model_shared_lock_for_read(&self.models_dir, id) {
            Ok(lock) => lock,
            Err(err) => {
                if !matches!(err, ModelError::Busy(_) | ModelError::Canceled) {
                    lease_guard.mark_invalidate_verified();
                }
                return Err(err);
            }
        };
        lease_guard.set_lock(model_shared_lock);

        #[cfg(test)]
        if let Some(hook) = &self.verify_hook {
            hook();
        }

        let (path, gen_key) = match self.inspect_disk_status(id) {
            MlModelStatus::Ready {
                path,
                manifest_digest,
                installed_at,
                ..
            } => (path, format!("{manifest_digest}:{installed_at}")),
            MlModelStatus::NotInstalled => {
                lease_guard.mark_invalidate_verified();
                return Err(ModelError::NotInstalled(format!(
                    "AI モデル {} は未導入です",
                    id.id()
                )));
            }
            MlModelStatus::Corrupt { reason } => {
                lease_guard.mark_invalidate_verified();
                return Err(ModelError::Corrupt(format!(
                    "AI モデル {} が破損しています: {reason}",
                    id.id()
                )));
            }
            MlModelStatus::Downloading { .. }
            | MlModelStatus::Verifying { .. }
            | MlModelStatus::Compiling { .. } => {
                return Err(ModelError::Busy(format!(
                    "AI モデル {} は導入処理中です",
                    id.id()
                )));
            }
            MlModelStatus::Busy { .. } => {
                return Err(ModelError::Busy(format!(
                    "AI モデル {} は別プロセスで処理中です",
                    id.id()
                )));
            }
        };

        {
            let corrupt_reason = {
                let st = self.lock_state();
                st.corrupt_generations
                    .get(&id)
                    .filter(|(bad_gen, _)| bad_gen == &gen_key)
                    .map(|(_, reason)| reason.clone())
            };
            if let Some(reason) = corrupt_reason {
                lease_guard.mark_invalidate_verified();
                return Err(ModelError::Corrupt(format!(
                    "AI モデル {} が破損しています: {reason}",
                    id.id()
                )));
            }
        }

        if cached_gen.as_deref() == Some(gen_key.as_str()) {
            if mon.is_some_and(|m| m.canceled()) {
                return Err(ModelError::Canceled);
            }
            let (corrupt_reason, still_verified) = {
                let st = self.lock_state();
                let corrupt_reason = st
                    .corrupt_generations
                    .get(&id)
                    .filter(|(bad_gen, _)| bad_gen == &gen_key)
                    .map(|(_, reason)| reason.clone());
                let still_verified =
                    st.verified_generations.get(&id).map(String::as_str) == Some(gen_key.as_str());
                (corrupt_reason, still_verified)
            };
            if let Some(reason) = corrupt_reason {
                lease_guard.mark_invalidate_verified();
                return Err(ModelError::Corrupt(format!(
                    "AI モデル {} が破損しています: {reason}",
                    id.id()
                )));
            }
            if !still_verified {
                self.run_deep_verify_for_lease(id, &gen_key, mon, &mut lease_guard)?;
            }
        } else {
            self.run_deep_verify_for_lease(id, &gen_key, mon, &mut lease_guard)?;
        }

        let model_shared_lock = lease_guard.into_lock();
        Ok(ModelInferenceLease {
            manager: Arc::clone(self),
            id,
            model_dir: path,
            model_shared_lock,
        })
    }

    fn run_deep_verify_for_lease(
        &self,
        id: MlModelId,
        gen_key: &str,
        mon: Option<&dyn kura_engine::Monitor>,
        lease_guard: &mut LeaseCountGuard<'_>,
    ) -> Result<(), ModelError> {
        match self.verify_installed_deep_manifest_mon(manifest(id), mon) {
            Ok(_) => {
                let mut st = self.lock_state();
                if st
                    .corrupt_generations
                    .get(&id)
                    .is_some_and(|(bad_gen, _)| bad_gen == gen_key)
                {
                    st.corrupt_generations.remove(&id);
                }
                st.verified_generations.insert(id, gen_key.to_string());
                Ok(())
            }
            Err(err) => {
                if !matches!(err, ModelError::Busy(_) | ModelError::Canceled) {
                    lease_guard.mark_invalidate_verified();
                }
                match &err {
                    ModelError::Corrupt(reason) => {
                        let mut st = self.lock_state();
                        st.verified_generations.remove(&id);
                        st.corrupt_generations
                            .insert(id, (gen_key.to_string(), reason.clone()));
                    }
                    d @ ModelError::DigestMismatch { .. } => {
                        let mut st = self.lock_state();
                        st.verified_generations.remove(&id);
                        st.corrupt_generations
                            .insert(id, (gen_key.to_string(), d.to_string()));
                    }
                    _ => {}
                }
                Err(err)
            }
        }
    }

    /// 導入済みモデルの全コンパイル成果物（および `PrecompiledMlModelC` の全ファイル）を SHA-256 で深部検証する。
    pub fn verify_installed_deep(&self, id: MlModelId) -> Result<InstalledReceipt, ModelError> {
        self.verify_installed_deep_manifest(manifest(id))
    }

    pub(super) fn verify_installed_deep_manifest(
        &self,
        m: &ModelManifest,
    ) -> Result<InstalledReceipt, ModelError> {
        if self.lock_state().active.contains_key(&m.id) {
            return Err(ModelError::Busy(format!(
                "AI モデル {} は導入または削除の処理中です",
                m.id.id()
            )));
        }
        let _model_shared = try_acquire_model_shared_lock_for_read(&self.models_dir, m.id)?;
        if matches!(
            fs::symlink_metadata(self.models_dir.join(m.id.slug())),
            Err(ref e) if e.kind() == std::io::ErrorKind::NotFound
        ) {
            return Err(ModelError::NotInstalled(format!(
                "AI モデル {} は未導入です",
                m.id.id()
            )));
        }
        self.verify_installed_deep_manifest_mon(m, None)
    }

    pub(super) fn verify_installed_deep_manifest_mon(
        &self,
        m: &ModelManifest,
        mon: Option<&dyn kura_engine::Monitor>,
    ) -> Result<InstalledReceipt, ModelError> {
        let res = (|| -> Result<InstalledReceipt, ModelError> {
            let target = self.install_target_dir(m);
            let receipt = read_and_validate_receipt(&self.models_dir, &target, m)
                .map_err(|e| ModelError::Corrupt(e.into_message()))?;
            for art in &receipt.compiled_artifacts {
                if mon.is_some_and(|m| m.canceled()) {
                    return Err(ModelError::Canceled);
                }
                let bundle_dir = safe_join_rel(&target, &art.name)?;
                ensure_no_symlinks_under(&bundle_dir)?;
                let actual = hash_directory_tree_mon(&bundle_dir, None, mon)?;
                if actual != art.sha256 {
                    return Err(ModelError::Corrupt(format!(
                        "{} の整合性ダイジェストが一致しません",
                        art.name
                    )));
                }
            }
            if m.format == ModelPackageFormat::PrecompiledMlModelC {
                for f in m.files {
                    if mon.is_some_and(|m| m.canceled()) {
                        return Err(ModelError::Canceled);
                    }
                    let fp = safe_join_rel(&target, f.rel_path)?;
                    check_no_symlinks_between(&target, &fp).map_err(ModelError::Corrupt)?;
                    let actual = sha256_file_bounded_mon(&fp, f.size_bytes, None, mon)?;
                    if actual != f.sha256 {
                        return Err(ModelError::Corrupt(format!(
                            "{} の SHA-256 がマニフェストと一致しません",
                            f.rel_path
                        )));
                    }
                }
            }
            Ok(receipt)
        })();
        match &res {
            Ok(receipt) => {
                let gen_key = format!("{}:{}", receipt.manifest_digest, receipt.installed_at);
                let mut st = self.lock_state();
                if st
                    .corrupt_generations
                    .get(&m.id)
                    .is_some_and(|(bad_gen, _)| bad_gen == &gen_key)
                {
                    st.corrupt_generations.remove(&m.id);
                }
            }
            Err(ModelError::Corrupt(reason)) => {
                if let MlModelStatus::Ready {
                    manifest_digest,
                    installed_at,
                    ..
                } = self.inspect_disk_status(m.id)
                {
                    let gen_key = format!("{manifest_digest}:{installed_at}");
                    let mut st = self.lock_state();
                    st.verified_generations.remove(&m.id);
                    st.corrupt_generations
                        .insert(m.id, (gen_key, reason.clone()));
                } else {
                    self.lock_state().verified_generations.remove(&m.id);
                }
            }
            Err(d @ ModelError::DigestMismatch { .. }) => {
                if let MlModelStatus::Ready {
                    manifest_digest,
                    installed_at,
                    ..
                } = self.inspect_disk_status(m.id)
                {
                    let gen_key = format!("{manifest_digest}:{installed_at}");
                    let mut st = self.lock_state();
                    st.verified_generations.remove(&m.id);
                    st.corrupt_generations
                        .insert(m.id, (gen_key, d.to_string()));
                } else {
                    self.lock_state().verified_generations.remove(&m.id);
                }
            }
            Err(ModelError::Busy(_) | ModelError::Canceled) => {}
            Err(_) => {
                self.lock_state().verified_generations.remove(&m.id);
            }
        }
        res
    }

    pub(super) fn install_target_dir(&self, m: &ModelManifest) -> PathBuf {
        self.models_dir
            .join(m.id.slug())
            .join(m.manifest_digest_short())
    }

    pub(super) fn ensure_models_dir(&self) -> Result<(), ModelError> {
        if let Ok(meta) = fs::symlink_metadata(&self.models_dir) {
            if !meta.file_type().is_dir() {
                return Err(ModelError::Invalid(
                    "モデル保存先が通常ディレクトリではありません（シンボリックリンク不可）".into(),
                ));
            }
            return Ok(());
        }
        if let Some(parent) = self.models_dir.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        match create_dir_0700(&self.models_dir) {
            Ok(()) => Ok(()),
            // 並行初回作成での AlreadyExists は通常ディレクトリであることを再検査して成功扱い（L2）
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = fs::symlink_metadata(&self.models_dir)?;
                if !meta.file_type().is_dir() {
                    return Err(ModelError::Invalid(
                        "モデル保存先が通常ディレクトリではありません（シンボリックリンク不可）"
                            .into(),
                    ));
                }
                Ok(())
            }
            Err(e) => Err(ModelError::Io(e)),
        }
    }

    pub(super) fn create_staging_dir(&self, m: &ModelManifest) -> Result<PathBuf, ModelError> {
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            self.models_dir
                .join(format!(".tmp-{}-{}-{seq}", m.id.slug(), std::process::id()));
        create_dir_0700(&dir)?;
        Ok(dir)
    }

    pub(super) fn update_active_phase(&self, id: MlModelId, run_id: u64, phase: ActivePhase) {
        let mut st = self.lock_state();
        if let Some(task) = st.active.get_mut(&id)
            && task.run_id == run_id
        {
            task.phase = phase;
        }
    }

    pub(super) fn acquire_mutation_lock(
        &self,
        id: MlModelId,
        cancel: &AtomicBool,
    ) -> Result<ModelMutationLock, ModelError> {
        #[cfg(test)]
        {
            let hook_cb = self.l1_would_block_hook.as_ref().map(|h| {
                let h = Arc::clone(h);
                move || h(id)
            });
            ModelMutationLock::acquire_with_timeout_and_hook(
                &self.models_dir,
                id,
                cancel,
                MODELS_LOCK_MAX_WAIT,
                hook_cb.as_ref().map(|f| f as &dyn Fn()),
            )
        }
        #[cfg(not(test))]
        {
            ModelMutationLock::acquire(&self.models_dir, id, cancel)
        }
    }

    pub(super) fn record_terminal_error<T>(
        &self,
        id: MlModelId,
        run_id: u64,
        action: ModelActionKind,
        res: &Result<T, ModelError>,
    ) {
        let mut st = self.lock_state();
        match res {
            Ok(_) | Err(ModelError::Canceled) => {
                st.last_errors.remove(&id);
            }
            Err(err) => {
                st.last_errors.insert(
                    id,
                    ModelLastError {
                        run_id,
                        action,
                        message: err.to_string(),
                    },
                );
            }
        }
    }
}
