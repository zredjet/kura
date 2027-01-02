//! Core ML モデルのダウンロード・コンパイル・原子的配置・キャンセル操作。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::fs_ops::{
    create_dir_0700, create_dirs_0700_no_symlink, dir_tree_size, ensure_no_symlinks_under,
    fsync_tree, hash_directory_tree_cancellable, now_ms_utc, remove_path_no_follow, safe_join_rel,
    sha256_file_bounded, sync_dir_best_effort,
};
use super::manager::MlModelManager;
use super::manifest::{ALLOWED_URL_PREFIX, MlModelId, ModelManifest, ModelPackageFormat, manifest};
use super::receipt::{RECEIPT_FILE, validate_compiled_bundle_structure};
use super::transport::ModelError;
use super::types::{
    ActiveGuard, ActivePhase, ActiveTask, CompiledArtifactReceipt, InstallSource, InstalledReceipt,
    ModelActionKind, ModelDownloadReservation, ModelProgress, ModelProgressPhase, NEXT_RUN_ID,
    RunCtx, STAGING_SEQ, StagingDirGuard, build_terminal_event, is_canceled,
};

impl MlModelManager {
    /// バックグラウンドスレッド起動前にダウンロード占有枠だけを同期確保する（二重起動レース防止）。
    pub fn reserve_download(
        self: &Arc<Self>,
        id: MlModelId,
    ) -> Result<ModelDownloadReservation, ModelError> {
        let m = manifest(id);
        let cancel = Arc::new(AtomicBool::new(false));
        let run_id = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
        let mut st = self.lock_state();
        if st.active.contains_key(&id) {
            return Err(ModelError::Busy(format!(
                "{} はすでに処理中です",
                m.display_name
            )));
        }
        if st.inference_leases.get(&id).copied().unwrap_or(0) > 0 {
            return Err(ModelError::Busy(format!(
                "{} は推論で使用中のためダウンロードできません",
                m.display_name
            )));
        }
        st.last_errors.remove(&id);
        st.verified_generations.remove(&id);
        st.active.insert(
            id,
            ActiveTask {
                run_id,
                cancel: Arc::clone(&cancel),
                phase: ActivePhase::Downloading {
                    bytes_downloaded: 0,
                    total_bytes: m.total_download_bytes(),
                    current_file: String::new(),
                },
            },
        );
        Ok(ModelDownloadReservation {
            manager: Arc::clone(self),
            manager_id: self.manager_id,
            run_id,
            id,
            cancel,
            consumed: false,
        })
    }

    /// [`Self::reserve_download`] で確保した予約トークンを使ってダウンロード・検証・コンパイル・原子的配置を実行する。
    pub fn run_reserved_download<F>(
        &self,
        mut reservation: ModelDownloadReservation,
        mut on_progress: F,
    ) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress) + Send,
    {
        if reservation.manager_id != self.manager_id {
            return Err(ModelError::Invalid(
                "別のモデル管理インスタンスで確保された予約は実行できません".into(),
            ));
        }
        reservation.consumed = true;
        let id = reservation.id;
        let run_id = reservation.run_id;
        let cancel = Arc::clone(&reservation.cancel);
        let m = manifest(id);
        let (result, terminal) = {
            let _guard = ActiveGuard {
                manager: self,
                id,
                run_id,
            };
            let res = self.execute_download_manifest_body(m, run_id, &cancel, &mut on_progress);
            self.record_terminal_error(id, run_id, ModelActionKind::Download, &res);
            let term = build_terminal_event(
                id,
                run_id,
                ModelActionKind::Download,
                m.total_download_bytes(),
                &res,
            );
            (res, term)
        };
        // ActiveGuard を解放してから終端イベントを通知し、受信直後の status()/reserve_download() 競合を防ぐ
        on_progress(terminal);
        result
    }

    /// 同期的にダウンロード・SHA-256 検証・コンパイル・原子的配置を実行する。
    pub fn download<F>(
        &self,
        id: MlModelId,
        mut on_progress: F,
    ) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress) + Send,
    {
        let m = manifest(id);
        let cancel = Arc::new(AtomicBool::new(false));
        let run_id = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
        {
            let mut st = self.lock_state();
            if st.active.contains_key(&id) {
                return Err(ModelError::Busy(format!(
                    "{} はすでに処理中です",
                    m.display_name
                )));
            }
            if st.inference_leases.get(&id).copied().unwrap_or(0) > 0 {
                return Err(ModelError::Busy(format!(
                    "{} は推論で使用中のためダウンロードできません",
                    m.display_name
                )));
            }
            st.last_errors.remove(&id);
            st.verified_generations.remove(&id);
            st.active.insert(
                id,
                ActiveTask {
                    run_id,
                    cancel: Arc::clone(&cancel),
                    phase: ActivePhase::Downloading {
                        bytes_downloaded: 0,
                        total_bytes: m.total_download_bytes(),
                        current_file: String::new(),
                    },
                },
            );
        }
        let (result, terminal) = {
            let _guard = ActiveGuard {
                manager: self,
                id,
                run_id,
            };
            let res = self.execute_download_manifest_body(m, run_id, &cancel, &mut on_progress);
            self.record_terminal_error(id, run_id, ModelActionKind::Download, &res);
            let term = build_terminal_event(
                id,
                run_id,
                ModelActionKind::Download,
                m.total_download_bytes(),
                &res,
            );
            (res, term)
        };
        on_progress(terminal);
        result
    }

    /// 進行中の操作へ中止フラグを立てる。実際に進行中の操作があれば `true`。
    pub fn cancel(&self, id: MlModelId) -> bool {
        let st = self.lock_state();
        if let Some(task) = st.active.get(&id) {
            task.cancel.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// すべての進行中操作へ中止フラグを立てる（アプリ終了時用）。
    pub fn cancel_all(&self) {
        let st = self.lock_state();
        for task in st.active.values() {
            task.cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn execute_download_manifest_body<F>(
        &self,
        m: &ModelManifest,
        run_id: u64,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress) + Send,
    {
        let id = m.id;
        let total_bytes = m.total_download_bytes();

        if cancel.load(Ordering::Acquire) {
            return Err(ModelError::Canceled);
        }
        self.ensure_models_dir()?;
        let _mutation_lock = self.acquire_mutation_lock(id, cancel)?;
        let staging_root = self.create_staging_dir(m)?;
        let mut staging_guard = StagingDirGuard::new(staging_root.clone());
        let src_stage = staging_root.join("src");
        let out_stage = staging_root.join("out");
        create_dir_0700(&src_stage)?;
        create_dir_0700(&out_stage)?;

        let mut completed_bytes = 0u64;
        for file in m.files {
            if cancel.load(Ordering::Acquire) {
                return Err(ModelError::Canceled);
            }
            if !file.url.starts_with(ALLOWED_URL_PREFIX) {
                return Err(ModelError::Invalid(format!(
                    "許可されていないモデル URL です: {}",
                    file.url
                )));
            }
            let dest = safe_join_rel(&src_stage, file.rel_path)?;
            if let Some(parent) = dest.parent() {
                create_dirs_0700_no_symlink(&src_stage, parent)?;
            }
            self.update_active_phase(
                id,
                run_id,
                ActivePhase::Downloading {
                    bytes_downloaded: completed_bytes,
                    total_bytes,
                    current_file: file.rel_path.to_string(),
                },
            );
            on_progress(ModelProgress {
                run_id,
                action: ModelActionKind::Download,
                model_id: id,
                phase: ModelProgressPhase::Downloading,
                bytes_downloaded: completed_bytes,
                total_bytes,
                current_file: Some(file.rel_path.to_string()),
                message: None,
            });

            {
                let mut progress_cb = |file_done: u64, _file_total: u64| {
                    let clamped = file_done.min(file.size_bytes);
                    let current_total = completed_bytes.saturating_add(clamped).min(total_bytes);
                    self.update_active_phase(
                        id,
                        run_id,
                        ActivePhase::Downloading {
                            bytes_downloaded: current_total,
                            total_bytes,
                            current_file: file.rel_path.to_string(),
                        },
                    );
                    on_progress(ModelProgress {
                        run_id,
                        action: ModelActionKind::Download,
                        model_id: id,
                        phase: ModelProgressPhase::Downloading,
                        bytes_downloaded: current_total,
                        total_bytes,
                        current_file: Some(file.rel_path.to_string()),
                        message: None,
                    });
                };

                let dl = self.downloader.download_file(
                    file.url,
                    &dest,
                    file.size_bytes,
                    &mut progress_cb,
                    cancel,
                )?;
                if dl.bytes_written > file.size_bytes {
                    return Err(ModelError::Limit(format!(
                        "{} のサイズが上限（{} バイト）を超えました",
                        file.rel_path, file.size_bytes
                    )));
                }
            }
            if cancel.load(Ordering::Acquire) {
                return Err(ModelError::Canceled);
            }
            let meta = fs::symlink_metadata(&dest)?;
            if !meta.file_type().is_file() {
                return Err(ModelError::Invalid(format!(
                    "取得先 {} が通常ファイルではありません",
                    file.rel_path
                )));
            }
            if meta.len() > file.size_bytes {
                return Err(ModelError::Limit(format!(
                    "{} のサイズが上限（{} バイト）を超えました",
                    file.rel_path, file.size_bytes
                )));
            }
            if meta.len() != file.size_bytes {
                return Err(ModelError::Network(format!(
                    "{} のサイズが一致しません（期待 {}、実測 {} バイト）",
                    file.rel_path,
                    file.size_bytes,
                    meta.len()
                )));
            }

            let verified_bytes = completed_bytes.saturating_add(file.size_bytes);
            self.update_active_phase(
                id,
                run_id,
                ActivePhase::Verifying {
                    bytes_downloaded: verified_bytes,
                    total_bytes,
                    current_file: file.rel_path.to_string(),
                },
            );
            on_progress(ModelProgress {
                run_id,
                action: ModelActionKind::Download,
                model_id: id,
                phase: ModelProgressPhase::Verifying,
                bytes_downloaded: verified_bytes,
                total_bytes,
                current_file: Some(file.rel_path.to_string()),
                message: None,
            });
            let actual_sha = sha256_file_bounded(&dest, file.size_bytes, Some(cancel))?;
            if actual_sha != file.sha256 {
                return Err(ModelError::DigestMismatch {
                    file: file.rel_path.to_string(),
                    expected: file.sha256.to_string(),
                    actual: actual_sha,
                });
            }
            completed_bytes = verified_bytes;
        }

        if cancel.load(Ordering::Acquire) {
            return Err(ModelError::Canceled);
        }

        match m.format {
            ModelPackageFormat::MlPackageCompile => {
                self.compile_staged_bundles(
                    m,
                    &src_stage,
                    &out_stage,
                    RunCtx {
                        run_id,
                        action: ModelActionKind::Download,
                        cancel,
                    },
                    on_progress,
                )?;
                // コンパイル完了後、中間 .mlpackage ソースを即削除してディスク消費を抑える
                let _ = remove_path_no_follow(&src_stage);
            }
            ModelPackageFormat::PrecompiledMlModelC => {
                for bundle in m.bundles {
                    if cancel.load(Ordering::Acquire) {
                        return Err(ModelError::Canceled);
                    }
                    let src_bundle = safe_join_rel(&src_stage, bundle.compiled_name)?;
                    let dst_bundle = safe_join_rel(&out_stage, bundle.compiled_name)?;
                    fs::rename(&src_bundle, &dst_bundle)?;
                }
                let _ = remove_path_no_follow(&src_stage);
            }
        }

        let receipt =
            self.finalize_and_install(m, &out_stage, InstallSource::Download, Some(cancel))?;
        staging_guard.disarm();
        let _ = remove_path_no_follow(&staging_root);
        Ok(receipt)
    }

    pub(super) fn compile_staged_bundles<F>(
        &self,
        m: &ModelManifest,
        src_stage: &Path,
        out_stage: &Path,
        ctx: RunCtx<'_>,
        on_progress: &mut F,
    ) -> Result<(), ModelError>
    where
        F: FnMut(ModelProgress),
    {
        let total_bytes = m.total_download_bytes();
        for (idx, bundle) in m.bundles.iter().enumerate() {
            if ctx.cancel.load(Ordering::Acquire) {
                return Err(ModelError::Canceled);
            }
            let src_name = bundle.source_mlpackage.ok_or_else(|| {
                ModelError::Invalid(format!(
                    "{} にコンパイル元 .mlpackage が定義されていません",
                    bundle.compiled_name
                ))
            })?;
            let step = if m.bundles.len() > 1 {
                format!(
                    "{} をコンパイル中（{}/{}）…",
                    bundle.compiled_name,
                    idx + 1,
                    m.bundles.len()
                )
            } else {
                format!("{} をコンパイル中…", bundle.compiled_name)
            };
            self.update_active_phase(
                m.id,
                ctx.run_id,
                ActivePhase::Compiling { step: step.clone() },
            );
            on_progress(ModelProgress {
                run_id: ctx.run_id,
                action: ctx.action,
                model_id: m.id,
                phase: ModelProgressPhase::Compiling,
                bytes_downloaded: total_bytes,
                total_bytes,
                current_file: Some(bundle.compiled_name.to_string()),
                message: Some(step),
            });

            let src_pkg = safe_join_rel(src_stage, src_name)?;
            let dst_c = safe_join_rel(out_stage, bundle.compiled_name)?;
            self.compiler.compile_mlpackage(&src_pkg, &dst_c)?;
            // コンパイル中にキャンセルが入っていれば即座に中止してステージングを破棄する（H2/M3）
            if ctx.cancel.load(Ordering::Acquire) {
                return Err(ModelError::Canceled);
            }
            ensure_no_symlinks_under(&dst_c)?;
            validate_compiled_bundle_structure(&dst_c, bundle.compiled_name)?;
        }
        Ok(())
    }

    pub(super) fn finalize_and_install(
        &self,
        m: &ModelManifest,
        out_stage: &Path,
        source: InstallSource,
        cancel: Option<&AtomicBool>,
    ) -> Result<InstalledReceipt, ModelError> {
        let mut compiled_artifacts = Vec::with_capacity(m.bundles.len());
        let mut total_size = 0u64;
        for bundle in m.bundles {
            if is_canceled(cancel) {
                return Err(ModelError::Canceled);
            }
            let bundle_dir = safe_join_rel(out_stage, bundle.compiled_name)?;
            ensure_no_symlinks_under(&bundle_dir)?;
            validate_compiled_bundle_structure(&bundle_dir, bundle.compiled_name)?;
            let digest = hash_directory_tree_cancellable(&bundle_dir, cancel)?;
            total_size = total_size.saturating_add(dir_tree_size(&bundle_dir)?);
            compiled_artifacts.push(CompiledArtifactReceipt {
                name: bundle.compiled_name.to_string(),
                sha256: digest,
            });
        }

        let receipt = InstalledReceipt {
            model_id: m.id.id().to_string(),
            manifest_digest: m.manifest_digest(),
            installed_at: now_ms_utc(),
            size_bytes: total_size,
            source,
            compiled_artifacts,
        };
        let receipt_bytes = serde_json::to_vec_pretty(&receipt)
            .map_err(|e| ModelError::Invalid(format!("installed.json を作成できません: {e}")))?;
        let receipt_path = out_stage.join(RECEIPT_FILE);
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&receipt_path)?;
            f.write_all(&receipt_bytes)?;
            f.sync_all()?;
        }

        // NFR-08: 電源断・強制終了に耐えるためステージング内の全ファイル・ディレクトリを fsync してから rename する
        fsync_tree(out_stage, cancel)?;

        if is_canceled(cancel) {
            return Err(ModelError::Canceled);
        }

        let slug_dir = self.models_dir.join(m.id.slug());
        create_dirs_0700_no_symlink(&self.models_dir, &slug_dir)?;
        let target = self.install_target_dir(m);

        // 最終コミット直前にもう一度キャンセルを確認する（H2）
        if is_canceled(cancel) {
            return Err(ModelError::Canceled);
        }

        // 既存ディレクトリがあれば一時退避してから原子的に差し替える
        let mut backup: Option<PathBuf> = None;
        if fs::symlink_metadata(&target).is_ok() {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let old = slug_dir.join(format!(".old-{}-{seq}", std::process::id()));
            fs::rename(&target, &old)?;
            sync_dir_best_effort(&slug_dir);
            backup = Some(old);
        }

        if let Err(err) = fs::rename(out_stage, &target) {
            if let Some(old) = backup {
                let _ = fs::rename(&old, &target);
                sync_dir_best_effort(&slug_dir);
            }
            return Err(ModelError::Io(err));
        }
        sync_dir_best_effort(&slug_dir);
        sync_dir_best_effort(&self.models_dir);

        if let Some(old) = backup {
            let _ = remove_path_no_follow(&old);
        }
        // 旧世代マニフェストのディレクトリが残っていれば掃除
        let keep_name = m.manifest_digest_short();
        if let Ok(entries) = fs::read_dir(&slug_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name.to_str() != Some(keep_name.as_str()) {
                    let _ = remove_path_no_follow(&entry.path());
                }
            }
        }
        sync_dir_best_effort(&slug_dir);
        self.lock_state().corrupt_generations.remove(&m.id);
        Ok(receipt)
    }
}
