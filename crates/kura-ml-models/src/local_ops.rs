//! Core ML モデルのローカル読込（オフライン検証導入）および削除操作。

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::fs_ops::{
    check_no_symlinks_between, copy_file_with_sha256, create_dir_0700, create_dirs_0700_no_symlink,
    remove_dir_no_follow, remove_path_no_follow, resolve_manifest_base, safe_join_rel,
    sync_dir_best_effort,
};
use super::manager::MlModelManager;
use super::manifest::{MlModelId, ModelManifest, ModelPackageFormat, manifest};
use super::transport::ModelError;
use super::types::{
    ActiveGuard, ActivePhase, ActiveTask, InstallSource, InstalledReceipt, ModelActionKind,
    ModelProgress, ModelProgressPhase, NEXT_RUN_ID, RunCtx, StagingDirGuard, build_terminal_event,
};

impl MlModelManager {
    /// オフラインのローカルフォルダからモデルを厳密 SHA-256 検証・（必要時コンパイル）・原子的配置する。
    ///
    /// 対応入力（全モデルでマニフェスト全ファイルの厳密 SHA-256 一致を必須とする）：
    /// - `MlPackageCompile`（LaMa・SAM 2.1）：マニフェスト定義の `.mlpackage` 群のみ受理してコンパイル。
    /// - `PrecompiledMlModelC`（BiRefNet）：マニフェスト定義の `.mlmodelc` フォルダのみ受理。
    pub fn import_local(
        &self,
        id: MlModelId,
        source_path: &Path,
    ) -> Result<InstalledReceipt, ModelError> {
        self.import_local_with_progress(id, source_path, |_| {})
    }

    /// 進捗・終端イベントコールバック付きでオフラインのローカルフォルダからモデルを導入する。
    pub fn import_local_with_progress<F>(
        &self,
        id: MlModelId,
        source_path: &Path,
        on_progress: F,
    ) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress),
    {
        self.import_local_manifest(manifest(id), source_path, on_progress)
    }

    pub(super) fn import_local_manifest<F>(
        &self,
        m: &ModelManifest,
        source_path: &Path,
        mut on_progress: F,
    ) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress),
    {
        let id = m.id;
        let cancel = Arc::new(AtomicBool::new(false));
        let run_id = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
        let total_bytes = m.total_download_bytes();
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
                    "{} は推論で使用中のため読み込みできません",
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
                    phase: ActivePhase::Importing {
                        step: "ローカルモデルを検証中…".into(),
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
            let res = (|| -> Result<InstalledReceipt, ModelError> {
                if cancel.load(Ordering::Acquire) {
                    return Err(ModelError::Canceled);
                }
                let src_meta = fs::symlink_metadata(source_path).map_err(|e| {
                    ModelError::Invalid(format!(
                        "指定されたフォルダを開けません（{}）: {e}",
                        source_path.display()
                    ))
                })?;
                if !src_meta.file_type().is_dir() {
                    return Err(ModelError::Invalid(
                        "ローカル読込には通常のディレクトリを指定してください（シンボリックリンク不可）"
                            .into(),
                    ));
                }

                self.ensure_models_dir()?;
                let _mutation_lock = self.acquire_mutation_lock(id, &cancel)?;
                let staging_root = self.create_staging_dir(m)?;
                let mut staging_guard = StagingDirGuard::new(staging_root.clone());
                let src_stage = staging_root.join("src");
                let out_stage = staging_root.join("out");
                create_dir_0700(&src_stage)?;
                create_dir_0700(&out_stage)?;

                let base_dir = resolve_manifest_base(source_path, m)?;
                match m.format {
                    ModelPackageFormat::PrecompiledMlModelC => {
                        self.copy_and_verify_manifest_files(
                            &base_dir,
                            &out_stage,
                            m,
                            run_id,
                            &cancel,
                            &mut on_progress,
                        )?;
                    }
                    ModelPackageFormat::MlPackageCompile => {
                        self.copy_and_verify_manifest_files(
                            &base_dir,
                            &src_stage,
                            m,
                            run_id,
                            &cancel,
                            &mut on_progress,
                        )?;
                        self.compile_staged_bundles(
                            m,
                            &src_stage,
                            &out_stage,
                            RunCtx {
                                run_id,
                                action: ModelActionKind::Import,
                                cancel: &cancel,
                            },
                            &mut on_progress,
                        )?;
                        let _ = remove_path_no_follow(&src_stage);
                    }
                }

                let receipt = self.finalize_and_install(
                    m,
                    &out_stage,
                    InstallSource::LocalImport,
                    Some(&cancel),
                )?;
                staging_guard.disarm();
                let _ = remove_path_no_follow(&staging_root);
                Ok(receipt)
            })();
            self.record_terminal_error(id, run_id, ModelActionKind::Import, &res);
            let term = build_terminal_event(id, run_id, ModelActionKind::Import, total_bytes, &res);
            (res, term)
        };
        on_progress(terminal);
        result
    }

    pub(super) fn copy_and_verify_manifest_files<F>(
        &self,
        base_dir: &Path,
        dst_root: &Path,
        m: &ModelManifest,
        run_id: u64,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<(), ModelError>
    where
        F: FnMut(ModelProgress),
    {
        let total_bytes = m.total_download_bytes();
        let mut verified_bytes = 0u64;
        for f in m.files {
            if cancel.load(Ordering::Acquire) {
                return Err(ModelError::Canceled);
            }
            self.update_active_phase(
                m.id,
                run_id,
                ActivePhase::Verifying {
                    bytes_downloaded: verified_bytes,
                    total_bytes,
                    current_file: f.rel_path.to_string(),
                },
            );
            on_progress(ModelProgress {
                run_id,
                action: ModelActionKind::Import,
                model_id: m.id,
                phase: ModelProgressPhase::Verifying,
                bytes_downloaded: verified_bytes,
                total_bytes,
                current_file: Some(f.rel_path.to_string()),
                message: None,
            });
            let src = safe_join_rel(base_dir, f.rel_path)?;
            check_no_symlinks_between(base_dir, &src)
                .map_err(|msg| ModelError::Invalid(format!("{}: {msg}", f.rel_path)))?;
            let meta = fs::symlink_metadata(&src).map_err(|_| {
                ModelError::Invalid(format!("必要なファイルが見つかりません: {}", f.rel_path))
            })?;
            if !meta.file_type().is_file() {
                return Err(ModelError::Invalid(format!(
                    "{} が通常ファイルではありません（シンボリックリンク不可）",
                    f.rel_path
                )));
            }
            if meta.len() != f.size_bytes {
                return Err(ModelError::Invalid(format!(
                    "{} のサイズが一致しません（期待 {}、実測 {} バイト）",
                    f.rel_path,
                    f.size_bytes,
                    meta.len()
                )));
            }
            let dst = safe_join_rel(dst_root, f.rel_path)?;
            if let Some(parent) = dst.parent() {
                create_dirs_0700_no_symlink(dst_root, parent)?;
            }
            // O_NOFOLLOW | O_NONBLOCK でコピー先へ書きつつ SHA-256 を計算し TOCTOU を防ぐ
            let actual_sha = copy_file_with_sha256(&src, &dst, f.size_bytes, cancel)?;
            if actual_sha != f.sha256 {
                return Err(ModelError::DigestMismatch {
                    file: f.rel_path.to_string(),
                    expected: f.sha256.to_string(),
                    actual: actual_sha,
                });
            }
            verified_bytes = verified_bytes.saturating_add(f.size_bytes);
        }
        Ok(())
    }

    /// 導入済みモデルを削除する（ダウンロード中・推論中は拒否）。
    pub fn delete(&self, id: MlModelId) -> Result<(), ModelError> {
        self.delete_with_progress(id, |_| {})
    }

    /// 終端イベント通知付きで導入済みモデルを削除する。
    pub fn delete_with_progress<F>(
        &self,
        id: MlModelId,
        mut on_progress: F,
    ) -> Result<(), ModelError>
    where
        F: FnMut(ModelProgress),
    {
        let m = manifest(id);
        let cancel = Arc::new(AtomicBool::new(false));
        let run_id = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
        {
            let mut st = self.lock_state();
            if st.active.contains_key(&id) {
                return Err(ModelError::Busy(format!(
                    "{} は現在処理中のため削除できません",
                    m.display_name
                )));
            }
            if st.inference_leases.get(&id).copied().unwrap_or(0) > 0 {
                return Err(ModelError::Busy(format!(
                    "{} は推論で使用中のため削除できません",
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
                    phase: ActivePhase::Deleting,
                },
            );
        }

        let (result, terminal) = {
            let _guard = ActiveGuard {
                manager: self,
                id,
                run_id,
            };
            let res = (|| -> Result<(), ModelError> {
                if cancel.load(Ordering::Acquire) {
                    return Err(ModelError::Canceled);
                }
                // `exists()` ではなく `symlink_metadata` を使い壊れたシンボリックリンクも見逃さない（M4）
                match fs::symlink_metadata(&self.models_dir) {
                    Ok(meta) if meta.file_type().is_dir() => {}
                    Ok(_) => {
                        return Err(ModelError::Invalid(
                            "モデル保存先が通常ディレクトリではありません（シンボリックリンク不可）"
                                .into(),
                        ));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(e) => return Err(ModelError::Io(e)),
                }

                let _mutation_lock = self.acquire_mutation_lock(id, &cancel)?;
                if cancel.load(Ordering::Acquire) {
                    return Err(ModelError::Canceled);
                }
                let slug_dir = self.models_dir.join(id.slug());
                match fs::symlink_metadata(&slug_dir) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(ModelError::Invalid(
                                "モデルフォルダがシンボリックリンクのため削除を中止しました".into(),
                            ));
                        }
                        if meta.file_type().is_dir() {
                            remove_dir_no_follow(&slug_dir)?;
                        } else {
                            fs::remove_file(&slug_dir)?;
                        }
                        sync_dir_best_effort(&self.models_dir);
                        Ok(())
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(ModelError::Io(e)),
                }
            })();
            self.record_terminal_error(id, run_id, ModelActionKind::Delete, &res);
            if res.is_ok() {
                self.lock_state().corrupt_generations.remove(&id);
            }
            let term = build_terminal_event(id, run_id, ModelActionKind::Delete, 0, &res);
            (res, term)
        };
        on_progress(terminal);
        result
    }
}
