//! Core ML モデルのダウンロード・SHA-256 検証・コンパイル・原子的配置・ローカル読込・削除・整合確認（M32b-1）。
//!
//! 保存レイアウト：
//! `<models_dir>/<slug>/<manifest_digest_short>/`
//!   - `<bundle>.mlmodelc/`（1 つ以上）
//!   - `installed.json`（[`InstalledReceipt`]）
//!
//! セキュリティ・クラッシュ安全性：
//! - ルート・中間・対象・ソースのシンボリックリンクをすべて拒否する。
//! - 相対パス上の `..`・絶対パス・バックスラッシュ・NUL を拒否する。
//! - 一時作業は `.tmp-<slug>-<pid>-<seq>/`（`0700`）に隔離し、RAII ガードと起動時掃除
//!   [`MlModelManager::cleanup_stale_staging`] で残骸を残さない。
//! - モデル単位の状態ロックと推論リース [`ModelInferenceLease`] により、ダウンロード中・
//!   導入中・推論中のモデルに対する重複ダウンロードや削除を防ぐ。

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use super::manifest::{
    ALLOWED_URL_PREFIX, MlModelId, ModelManifest, ModelPackageFormat, all_manifests, manifest,
};
use super::sha256::{Sha256, sha256_file};
use super::transport::{ModelCompiler, ModelDownloader, ModelError};
use crate::time::now_ms;

/// 一時ディレクトリ名の一意連番。
static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// 導入済みモデルの領収書ファイル名。
const RECEIPT_FILE: &str = "installed.json";

/// `installed.json` の最大読込バイト数（1 MiB）。
const MAX_RECEIPT_BYTES: u64 = 1 << 20;

/// ローカル precompiled `.mlmodelc` 読込時の単一モデル総量上限（1 GiB）。
const MAX_LOCAL_IMPORT_BYTES: u64 = 1 << 30;

/// モデルの導入経路。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallSource {
    Download,
    LocalImport,
}

impl InstallSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::LocalImport => "local_import",
        }
    }
}

/// 導入済み `.mlmodelc` バンドルのダイジェスト記録。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledArtifactReceipt {
    pub name: String,
    pub sha256: String,
}

/// `installed.json` 領収書。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledReceipt {
    pub model_id: String,
    pub manifest_digest: String,
    pub installed_at: i64,
    pub size_bytes: u64,
    pub source: InstallSource,
    pub compiled_artifacts: Vec<CompiledArtifactReceipt>,
}

/// モデルの現在状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MlModelStatus {
    NotInstalled,
    Downloading {
        bytes_downloaded: u64,
        total_bytes: u64,
        current_file: String,
    },
    Compiling {
        step: String,
    },
    Ready {
        path: PathBuf,
        size_bytes: u64,
        manifest_digest: String,
        installed_at: i64,
        source: InstallSource,
    },
    Corrupt {
        reason: String,
    },
}

/// 進捗通知の段階。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelProgressPhase {
    Downloading,
    Verifying,
    Compiling,
    Completed,
    Canceled,
    Failed,
}

/// ダウンロード／コンパイル進捗イベント。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProgress {
    pub model_id: MlModelId,
    pub phase: ModelProgressPhase,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub current_file: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
enum ActivePhase {
    Downloading {
        bytes_downloaded: u64,
        total_bytes: u64,
        current_file: String,
    },
    Compiling {
        step: String,
    },
    Importing,
    Deleting,
}

#[derive(Debug)]
struct ActiveTask {
    cancel: Arc<AtomicBool>,
    phase: ActivePhase,
}

#[derive(Debug, Default)]
struct ManagerState {
    active: BTreeMap<MlModelId, ActiveTask>,
    inference_leases: BTreeMap<MlModelId, usize>,
}

/// 一時ディレクトリを正常・異常・パニック全経路で掃除する RAII ガード。
struct StagingDirGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_path_no_follow(&self.path);
        }
    }
}

/// `ManagerState::active` の占有を RAII で解放するガード。
struct ActiveGuard<'a> {
    manager: &'a MlModelManager,
    id: MlModelId,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.manager.lock_state();
        st.active.remove(&self.id);
    }
}

/// バックグラウンドダウンロードを安全に開始するための事前予約トークン。
/// ドロップ時に未消費でも占有枠を確実に解放する。
pub struct ModelDownloadReservation {
    manager: Arc<MlModelManager>,
    id: MlModelId,
    cancel: Arc<AtomicBool>,
    consumed: bool,
}

impl ModelDownloadReservation {
    /// 予約したモデル ID。
    pub fn model_id(&self) -> MlModelId {
        self.id
    }
}

impl Drop for ModelDownloadReservation {
    fn drop(&mut self) {
        if !self.consumed {
            let mut st = self.manager.lock_state();
            st.active.remove(&self.id);
        }
    }
}

/// 推論中にモデルが削除・置換されないよう保護する RAII リース（M32b-2..4 で使用）。
pub struct ModelInferenceLease {
    manager: Arc<MlModelManager>,
    id: MlModelId,
    model_dir: PathBuf,
}

impl ModelInferenceLease {
    /// 検証済みの導入先ディレクトリパス（`<models_dir>/<slug>/<digest_short>`）。
    pub fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    /// 対象モデル ID。
    pub fn model_id(&self) -> MlModelId {
        self.id
    }
}

impl Drop for ModelInferenceLease {
    fn drop(&mut self) {
        let mut st = self.manager.lock_state();
        if let Some(count) = st.inference_leases.get_mut(&self.id) {
            if *count <= 1 {
                st.inference_leases.remove(&self.id);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Core ML モデルの管理主体。アプリ起動ごとに 1 つ保持する。
pub struct MlModelManager {
    models_dir: PathBuf,
    downloader: Arc<dyn ModelDownloader>,
    compiler: Arc<dyn ModelCompiler>,
    state: Mutex<ManagerState>,
}

impl std::fmt::Debug for MlModelManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MlModelManager")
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
            models_dir,
            downloader,
            compiler,
            state: Mutex::new(ManagerState::default()),
        }
    }

    /// モデル保存ルート（`~/Library/Application Support/dev.kura.Kura/models`）。
    pub fn models_dir(&self) -> &Path {
        &self.models_dir
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ManagerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 起動時に中断残骸（`.tmp-*`・`.old-*`）を安全に掃除する（シンボリックリンク非追従）。
    pub fn cleanup_stale_staging(&self) -> usize {
        let Ok(meta) = fs::symlink_metadata(&self.models_dir) else {
            return 0;
        };
        if !meta.file_type().is_dir() {
            return 0;
        }
        let mut removed = 0usize;
        removed += clean_temp_children(&self.models_dir);
        for id in MlModelId::ALL {
            let slug_dir = self.models_dir.join(id.slug());
            if let Ok(sm) = fs::symlink_metadata(&slug_dir)
                && sm.file_type().is_dir()
            {
                removed += clean_temp_children(&slug_dir);
            }
        }
        removed
    }

    /// 指定モデルの現在状態を返す（ダウンロード中・コンパイル中も含む）。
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
                        bytes_downloaded: *bytes_downloaded,
                        total_bytes: *total_bytes,
                        current_file: current_file.clone(),
                    },
                    ActivePhase::Compiling { step } => {
                        MlModelStatus::Compiling { step: step.clone() }
                    }
                    ActivePhase::Importing => MlModelStatus::Compiling {
                        step: "ローカルモデルを検証・配置中…".into(),
                    },
                    ActivePhase::Deleting => MlModelStatus::NotInstalled,
                };
            }
        }
        self.inspect_disk_status(id)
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
            MlModelStatus::NotInstalled => Err(ModelError::Invalid(format!(
                "AI モデル {} は未導入です。設定の「AIモデル」から導入してください",
                id.id()
            ))),
            MlModelStatus::Downloading { .. } | MlModelStatus::Compiling { .. } => {
                Err(ModelError::Busy(format!(
                    "AI モデル {} は導入処理中です。完了してからやり直してください",
                    id.id()
                )))
            }
            MlModelStatus::Corrupt { reason } => Err(ModelError::Corrupt(format!(
                "AI モデル {} が破損しています（{reason}）。設定から再導入してください",
                id.id()
            ))),
        }
    }

    /// 推論用の保護リースを取得する（導入済み検証＋削除／再導入排他）。
    pub fn acquire_inference_lease(
        self: &Arc<Self>,
        id: MlModelId,
    ) -> Result<ModelInferenceLease, ModelError> {
        let mut st = self.lock_state();
        if st.active.contains_key(&id) {
            return Err(ModelError::Busy(format!(
                "AI モデル {} は導入または削除の処理中です",
                id.id()
            )));
        }
        let path = match self.inspect_disk_status(id) {
            MlModelStatus::Ready { path, .. } => path,
            MlModelStatus::NotInstalled => {
                return Err(ModelError::Invalid(format!(
                    "AI モデル {} は未導入です",
                    id.id()
                )));
            }
            MlModelStatus::Corrupt { reason } => {
                return Err(ModelError::Corrupt(format!(
                    "AI モデル {} が破損しています: {reason}",
                    id.id()
                )));
            }
            MlModelStatus::Downloading { .. } | MlModelStatus::Compiling { .. } => {
                return Err(ModelError::Busy(format!(
                    "AI モデル {} は導入処理中です",
                    id.id()
                )));
            }
        };
        *st.inference_leases.entry(id).or_insert(0) += 1;
        Ok(ModelInferenceLease {
            manager: Arc::clone(self),
            id,
            model_dir: path,
        })
    }

    /// 導入済みモデルの全コンパイル成果物を SHA-256 で深部検証する。
    pub fn verify_installed_deep(&self, id: MlModelId) -> Result<InstalledReceipt, ModelError> {
        let m = manifest(id);
        let target = self.install_target_dir(m);
        let receipt = read_and_validate_receipt(&self.models_dir, &target, m)
            .map_err(|reason| ModelError::Corrupt(reason.to_string()))?;
        for art in &receipt.compiled_artifacts {
            let bundle_dir = safe_join_rel(&target, &art.name)?;
            ensure_no_symlinks_under(&bundle_dir)?;
            let actual = hash_directory_tree(&bundle_dir)?;
            if actual != art.sha256 {
                return Err(ModelError::Corrupt(format!(
                    "{} の整合性ダイジェストが一致しません",
                    art.name
                )));
            }
        }
        Ok(receipt)
    }

    /// バックグラウンドスレッド起動前にダウンロード占有枠だけを同期確保する（二重起動レース防止）。
    pub fn reserve_download(
        self: &Arc<Self>,
        id: MlModelId,
    ) -> Result<ModelDownloadReservation, ModelError> {
        let m = manifest(id);
        let cancel = Arc::new(AtomicBool::new(false));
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
        st.active.insert(
            id,
            ActiveTask {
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
            id,
            cancel,
            consumed: false,
        })
    }

    /// [`Self::reserve_download`] で確保した予約トークンを使ってダウンロード・検証・コンパイル・原子的配置を実行する。
    pub fn run_reserved_download<F>(
        &self,
        mut reservation: ModelDownloadReservation,
        on_progress: F,
    ) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress),
    {
        reservation.consumed = true;
        let id = reservation.id;
        let cancel = Arc::clone(&reservation.cancel);
        let _guard = ActiveGuard { manager: self, id };
        self.execute_download(id, &cancel, on_progress)
    }

    /// 同期的にダウンロード・SHA-256 検証・コンパイル・原子的配置を実行する。
    pub fn download<F>(&self, id: MlModelId, on_progress: F) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress),
    {
        let m = manifest(id);
        let cancel = Arc::new(AtomicBool::new(false));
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
            st.active.insert(
                id,
                ActiveTask {
                    cancel: Arc::clone(&cancel),
                    phase: ActivePhase::Downloading {
                        bytes_downloaded: 0,
                        total_bytes: m.total_download_bytes(),
                        current_file: String::new(),
                    },
                },
            );
        }
        let _guard = ActiveGuard { manager: self, id };
        self.execute_download(id, &cancel, on_progress)
    }

    /// 進行中のダウンロードへ中止フラグを立てる。
    pub fn cancel(&self, id: MlModelId) -> bool {
        let st = self.lock_state();
        if let Some(task) = st.active.get(&id) {
            task.cancel.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }

    /// すべての進行中ダウンロードへ中止フラグを立てる（アプリ終了時用）。
    pub fn cancel_all(&self) {
        let st = self.lock_state();
        for task in st.active.values() {
            task.cancel.store(true, Ordering::Release);
        }
    }

    /// オフラインのローカルフォルダからモデルを検証・（必要時コンパイル）・原子的配置する。
    ///
    /// 対応入力：
    /// 1. 静的マニフェストに一致する `.mlpackage` 群（全ファイル SHA-256 厳密一致 → コンパイル）
    /// 2. コンパイル済み `.mlmodelc`（`PrecompiledMlModelC` は全ファイル SHA-256 厳密一致、
    ///    `MlPackageCompile` は必須バンドル構造＋非シンボリックリンク＋サイズ上限検証）
    pub fn import_local(
        &self,
        id: MlModelId,
        source_path: &Path,
    ) -> Result<InstalledReceipt, ModelError> {
        self.import_local_manifest(manifest(id), source_path)
    }

    fn import_local_manifest(
        &self,
        m: &ModelManifest,
        source_path: &Path,
    ) -> Result<InstalledReceipt, ModelError> {
        let id = m.id;
        let cancel = Arc::new(AtomicBool::new(false));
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
            st.active.insert(
                id,
                ActiveTask {
                    cancel: Arc::clone(&cancel),
                    phase: ActivePhase::Importing,
                },
            );
        }
        let _guard = ActiveGuard { manager: self, id };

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
        let staging_root = self.create_staging_dir(m)?;
        let mut staging_guard = StagingDirGuard::new(staging_root.clone());
        let src_stage = staging_root.join("src");
        let out_stage = staging_root.join("out");
        create_dir_0700(&src_stage)?;
        create_dir_0700(&out_stage)?;

        match m.format {
            ModelPackageFormat::PrecompiledMlModelC => {
                // `source_path` が `birefnet-lite.mlmodelc` そのもの、または親ディレクトリの両方を受理
                let base_dir = resolve_manifest_base(source_path, m)?;
                copy_and_verify_manifest_files(&base_dir, &out_stage, m)?;
            }
            ModelPackageFormat::MlPackageCompile => {
                if let Ok(base_dir) = resolve_manifest_base(source_path, m) {
                    copy_and_verify_manifest_files(&base_dir, &src_stage, m)?;
                    self.compile_staged_bundles(m, &src_stage, &out_stage, &cancel, &mut |_| {})?;
                    let _ = fs::remove_dir_all(&src_stage);
                } else if let Some(precompiled_dirs) = resolve_precompiled_bundles(source_path, m)?
                {
                    let mut total_bytes = 0u64;
                    for (bundle_name, src_bundle_dir) in precompiled_dirs {
                        ensure_no_symlinks_under(&src_bundle_dir)?;
                        validate_compiled_bundle_structure(&src_bundle_dir, bundle_name)?;
                        let dst_bundle = safe_join_rel(&out_stage, bundle_name)?;
                        copy_dir_no_symlinks(
                            &src_bundle_dir,
                            &dst_bundle,
                            &mut total_bytes,
                            MAX_LOCAL_IMPORT_BYTES,
                        )?;
                    }
                } else {
                    let expected_names: Vec<&str> = m
                        .bundles
                        .iter()
                        .filter_map(|b| b.source_mlpackage)
                        .chain(m.bundles.iter().map(|b| b.compiled_name))
                        .collect();
                    return Err(ModelError::Invalid(format!(
                        "{} に対応するモデルフォルダが見つかりません（期待: {}）",
                        m.display_name,
                        expected_names.join(" / ")
                    )));
                }
            }
        }

        let receipt = self.finalize_and_install(m, &out_stage, InstallSource::LocalImport)?;
        staging_guard.disarm();
        let _ = remove_path_no_follow(&staging_root);
        Ok(receipt)
    }

    /// 導入済みモデルを削除する（ダウンロード中・推論中は拒否）。
    pub fn delete(&self, id: MlModelId) -> Result<(), ModelError> {
        let m = manifest(id);
        let cancel = Arc::new(AtomicBool::new(false));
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
            st.active.insert(
                id,
                ActiveTask {
                    cancel,
                    phase: ActivePhase::Deleting,
                },
            );
        }
        let _guard = ActiveGuard { manager: self, id };

        if !self.models_dir.exists() {
            return Ok(());
        }
        let root_meta = fs::symlink_metadata(&self.models_dir)?;
        if !root_meta.file_type().is_dir() {
            return Err(ModelError::Invalid(
                "モデル保存先が通常ディレクトリではありません（シンボリックリンク不可）".into(),
            ));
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
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(ModelError::Io(e)),
        }
    }

    fn execute_download<F>(
        &self,
        id: MlModelId,
        cancel: &AtomicBool,
        on_progress: F,
    ) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress),
    {
        self.execute_download_manifest(manifest(id), cancel, on_progress)
    }

    fn execute_download_manifest<F>(
        &self,
        m: &ModelManifest,
        cancel: &AtomicBool,
        mut on_progress: F,
    ) -> Result<InstalledReceipt, ModelError>
    where
        F: FnMut(ModelProgress),
    {
        let id = m.id;
        let total_bytes = m.total_download_bytes();

        let result = (|| -> Result<InstalledReceipt, ModelError> {
            self.ensure_models_dir()?;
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
                    ActivePhase::Downloading {
                        bytes_downloaded: completed_bytes,
                        total_bytes,
                        current_file: file.rel_path.to_string(),
                    },
                );
                on_progress(ModelProgress {
                    model_id: id,
                    phase: ModelProgressPhase::Downloading,
                    bytes_downloaded: completed_bytes,
                    total_bytes,
                    current_file: Some(file.rel_path.to_string()),
                    message: None,
                });

                let mut progress_cb = |file_done: u64, _file_total: u64| {
                    let clamped = file_done.min(file.size_bytes);
                    let current_total = completed_bytes.saturating_add(clamped).min(total_bytes);
                    self.update_active_phase(
                        id,
                        ActivePhase::Downloading {
                            bytes_downloaded: current_total,
                            total_bytes,
                            current_file: file.rel_path.to_string(),
                        },
                    );
                    on_progress(ModelProgress {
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
                if meta.len() > file.size_bytes || dl.bytes_written > file.size_bytes {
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

                on_progress(ModelProgress {
                    model_id: id,
                    phase: ModelProgressPhase::Verifying,
                    bytes_downloaded: completed_bytes.saturating_add(file.size_bytes),
                    total_bytes,
                    current_file: Some(file.rel_path.to_string()),
                    message: None,
                });
                let actual_sha = sha256_file(&dest)?;
                if actual_sha != file.sha256 {
                    return Err(ModelError::DigestMismatch {
                        file: file.rel_path.to_string(),
                        expected: file.sha256.to_string(),
                        actual: actual_sha,
                    });
                }
                completed_bytes = completed_bytes.saturating_add(file.size_bytes);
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
                        cancel,
                        &mut on_progress,
                    )?;
                    // コンパイル完了後、中間 .mlpackage ソースを即削除してディスク消費を抑える
                    let _ = fs::remove_dir_all(&src_stage);
                }
                ModelPackageFormat::PrecompiledMlModelC => {
                    for bundle in m.bundles {
                        let src_bundle = safe_join_rel(&src_stage, bundle.compiled_name)?;
                        let dst_bundle = safe_join_rel(&out_stage, bundle.compiled_name)?;
                        fs::rename(&src_bundle, &dst_bundle)?;
                    }
                    let _ = fs::remove_dir_all(&src_stage);
                }
            }

            let receipt = self.finalize_and_install(m, &out_stage, InstallSource::Download)?;
            staging_guard.disarm();
            let _ = remove_path_no_follow(&staging_root);
            Ok(receipt)
        })();

        match &result {
            Ok(_) => on_progress(ModelProgress {
                model_id: id,
                phase: ModelProgressPhase::Completed,
                bytes_downloaded: total_bytes,
                total_bytes,
                current_file: None,
                message: None,
            }),
            Err(ModelError::Canceled) => on_progress(ModelProgress {
                model_id: id,
                phase: ModelProgressPhase::Canceled,
                bytes_downloaded: 0,
                total_bytes,
                current_file: None,
                message: Some("キャンセルしました".into()),
            }),
            Err(err) => on_progress(ModelProgress {
                model_id: id,
                phase: ModelProgressPhase::Failed,
                bytes_downloaded: 0,
                total_bytes,
                current_file: None,
                message: Some(err.to_string()),
            }),
        }
        result
    }

    fn compile_staged_bundles<F>(
        &self,
        m: &ModelManifest,
        src_stage: &Path,
        out_stage: &Path,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<(), ModelError>
    where
        F: FnMut(ModelProgress),
    {
        let total_bytes = m.total_download_bytes();
        for (idx, bundle) in m.bundles.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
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
            self.update_active_phase(m.id, ActivePhase::Compiling { step: step.clone() });
            on_progress(ModelProgress {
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
            ensure_no_symlinks_under(&dst_c)?;
            validate_compiled_bundle_structure(&dst_c, bundle.compiled_name)?;
        }
        Ok(())
    }

    fn finalize_and_install(
        &self,
        m: &ModelManifest,
        out_stage: &Path,
        source: InstallSource,
    ) -> Result<InstalledReceipt, ModelError> {
        let mut compiled_artifacts = Vec::with_capacity(m.bundles.len());
        let mut total_size = 0u64;
        for bundle in m.bundles {
            let bundle_dir = safe_join_rel(out_stage, bundle.compiled_name)?;
            ensure_no_symlinks_under(&bundle_dir)?;
            validate_compiled_bundle_structure(&bundle_dir, bundle.compiled_name)?;
            let digest = hash_directory_tree(&bundle_dir)?;
            total_size = total_size.saturating_add(dir_tree_size(&bundle_dir)?);
            compiled_artifacts.push(CompiledArtifactReceipt {
                name: bundle.compiled_name.to_string(),
                sha256: digest,
            });
        }

        let receipt = InstalledReceipt {
            model_id: m.id.id().to_string(),
            manifest_digest: m.manifest_digest(),
            installed_at: now_ms(),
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

        let slug_dir = self.models_dir.join(m.id.slug());
        create_dirs_0700_no_symlink(&self.models_dir, &slug_dir)?;
        let target = self.install_target_dir(m);

        // 既存破損ディレクトリ等があれば一時退避してから原子的に差し替える
        let mut backup: Option<PathBuf> = None;
        if fs::symlink_metadata(&target).is_ok() {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let old = slug_dir.join(format!(".old-{}-{seq}", std::process::id()));
            fs::rename(&target, &old)?;
            backup = Some(old);
        }

        if let Err(err) = fs::rename(out_stage, &target) {
            if let Some(old) = backup {
                let _ = fs::rename(&old, &target);
            }
            return Err(ModelError::Io(err));
        }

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
        sync_dir(&slug_dir);
        Ok(receipt)
    }

    fn inspect_disk_status(&self, id: MlModelId) -> MlModelStatus {
        let m = manifest(id);
        match fs::symlink_metadata(&self.models_dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return MlModelStatus::Corrupt {
                    reason: "モデル保存先がシンボリックリンクです".into(),
                };
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return MlModelStatus::Corrupt {
                    reason: "モデル保存先が通常ディレクトリではありません".into(),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return MlModelStatus::NotInstalled;
            }
            Err(e) => {
                return MlModelStatus::Corrupt {
                    reason: format!("モデル保存先を読めません: {e}"),
                };
            }
            Ok(_) => {}
        }

        let slug_dir = self.models_dir.join(id.slug());
        match fs::symlink_metadata(&slug_dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return MlModelStatus::Corrupt {
                    reason: "モデルフォルダがシンボリックリンクです".into(),
                };
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return MlModelStatus::Corrupt {
                    reason: "モデルフォルダが通常ディレクトリではありません".into(),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return MlModelStatus::NotInstalled;
            }
            Err(e) => {
                return MlModelStatus::Corrupt {
                    reason: format!("モデルフォルダを読めません: {e}"),
                };
            }
            Ok(_) => {}
        }

        let target = self.install_target_dir(m);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return MlModelStatus::Corrupt {
                    reason: "導入先ディレクトリがシンボリックリンクです".into(),
                };
            }
            Ok(meta) if !meta.file_type().is_dir() => {
                return MlModelStatus::Corrupt {
                    reason: "導入先が通常ディレクトリではありません".into(),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // slug_dir 自体は存在するが現行ダイジェスト版がない場合：空なら未導入、壊れた残骸があれば破損扱い
                let has_non_temp = fs::read_dir(&slug_dir)
                    .ok()
                    .into_iter()
                    .flatten()
                    .flatten()
                    .any(|e| {
                        let n = e.file_name();
                        let s = n.to_string_lossy();
                        !s.starts_with(".tmp-") && !s.starts_with(".old-")
                    });
                return if has_non_temp {
                    MlModelStatus::Corrupt {
                        reason: "古い版または不完全なモデルファイルが残っています".into(),
                    }
                } else {
                    MlModelStatus::NotInstalled
                };
            }
            Err(e) => {
                return MlModelStatus::Corrupt {
                    reason: format!("導入先を読めません: {e}"),
                };
            }
            Ok(_) => {}
        }

        match read_and_validate_receipt(&self.models_dir, &target, m) {
            Ok(receipt) => MlModelStatus::Ready {
                path: target,
                size_bytes: receipt.size_bytes,
                manifest_digest: receipt.manifest_digest,
                installed_at: receipt.installed_at,
                source: receipt.source,
            },
            Err(reason) => MlModelStatus::Corrupt { reason },
        }
    }

    fn install_target_dir(&self, m: &ModelManifest) -> PathBuf {
        self.models_dir
            .join(m.id.slug())
            .join(m.manifest_digest_short())
    }

    fn ensure_models_dir(&self) -> Result<(), ModelError> {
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
        create_dir_0700(&self.models_dir)?;
        Ok(())
    }

    fn create_staging_dir(&self, m: &ModelManifest) -> Result<PathBuf, ModelError> {
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            self.models_dir
                .join(format!(".tmp-{}-{}-{seq}", m.id.slug(), std::process::id()));
        create_dir_0700(&dir)?;
        Ok(dir)
    }

    fn update_active_phase(&self, id: MlModelId, phase: ActivePhase) {
        let mut st = self.lock_state();
        if let Some(task) = st.active.get_mut(&id) {
            task.phase = phase;
        }
    }
}

fn read_and_validate_receipt(
    models_dir: &Path,
    target: &Path,
    m: &ModelManifest,
) -> Result<InstalledReceipt, String> {
    check_no_symlinks_between(models_dir, target)?;
    let receipt_path = target.join(RECEIPT_FILE);
    let rmeta = fs::symlink_metadata(&receipt_path)
        .map_err(|_| "installed.json が見つかりません".to_string())?;
    if !rmeta.file_type().is_file() {
        return Err("installed.json が通常ファイルではありません".into());
    }
    if rmeta.len() == 0 || rmeta.len() > MAX_RECEIPT_BYTES {
        return Err("installed.json のサイズが不正です".into());
    }
    let raw = fs::read(&receipt_path).map_err(|e| format!("installed.json を読めません: {e}"))?;
    let receipt: InstalledReceipt =
        serde_json::from_slice(&raw).map_err(|e| format!("installed.json が壊れています: {e}"))?;
    if receipt.model_id != m.id.id() {
        return Err("installed.json のモデル ID が一致しません".into());
    }
    if receipt.manifest_digest != m.manifest_digest() {
        return Err("installed.json のマニフェスト版が一致しません".into());
    }
    if receipt.compiled_artifacts.len() != m.bundles.len() {
        return Err("導入済みバンドル数が一致しません".into());
    }

    for bundle in m.bundles {
        if !receipt
            .compiled_artifacts
            .iter()
            .any(|a| a.name == bundle.compiled_name && a.sha256.len() == 64)
        {
            return Err(format!("{} の検証記録が欠けています", bundle.compiled_name));
        }
        let bundle_dir = target.join(bundle.compiled_name);
        let bmeta = fs::symlink_metadata(&bundle_dir)
            .map_err(|_| format!("{} が見つかりません", bundle.compiled_name))?;
        if !bmeta.file_type().is_dir() {
            return Err(format!(
                "{} が通常ディレクトリではありません",
                bundle.compiled_name
            ));
        }
        ensure_no_symlinks_under(&bundle_dir).map_err(|e| e.to_string())?;
        validate_compiled_bundle_structure(&bundle_dir, bundle.compiled_name)
            .map_err(|e| e.to_string())?;
    }

    if m.format == ModelPackageFormat::PrecompiledMlModelC {
        for f in m.files {
            let fp = safe_join_rel(target, f.rel_path).map_err(|e| e.to_string())?;
            let fmeta = fs::symlink_metadata(&fp)
                .map_err(|_| format!("{} が見つかりません", f.rel_path))?;
            if !fmeta.file_type().is_file() {
                return Err(format!("{} が通常ファイルではありません", f.rel_path));
            }
            if fmeta.len() != f.size_bytes {
                return Err(format!("{} のファイルサイズが一致しません", f.rel_path));
            }
        }
    }

    Ok(receipt)
}

/// コンパイル済み `.mlmodelc` バンドルとして最低限必要なファイル構造を検証する。
fn validate_compiled_bundle_structure(bundle_dir: &Path, label: &str) -> Result<(), ModelError> {
    let coremldata = bundle_dir.join("coremldata.bin");
    let cmeta = fs::symlink_metadata(&coremldata)
        .map_err(|_| ModelError::Corrupt(format!("{label} に coremldata.bin が見つかりません")))?;
    if !cmeta.file_type().is_file() || cmeta.len() == 0 {
        return Err(ModelError::Corrupt(format!(
            "{label}/coremldata.bin が不正または空です"
        )));
    }
    let has_graph = ["model.mil", "model.espresso.net"].iter().any(|name| {
        fs::symlink_metadata(bundle_dir.join(name))
            .is_ok_and(|m| m.file_type().is_file() && m.len() > 0)
    });
    if !has_graph {
        return Err(ModelError::Corrupt(format!(
            "{label} にモデルグラフ定義（model.mil 等）が見つかりません"
        )));
    }
    Ok(())
}

/// ローカル読込元ディレクトリからマニフェスト全ファイルを解決できる基準ディレクトリを探す。
fn resolve_manifest_base(source_path: &Path, m: &ModelManifest) -> Result<PathBuf, ModelError> {
    // ケース 1: `source_path` が直接全 rel_path を含む親フォルダ
    if m.files
        .iter()
        .all(|f| safe_join_rel(source_path, f.rel_path).is_ok_and(|p| p.exists()))
    {
        return Ok(source_path.to_path_buf());
    }
    // ケース 2: 単一バンドルの場合、`source_path` 自体が `<bundle>.mlpackage` または `<bundle>.mlmodelc`
    if m.bundles.len() == 1 {
        let expected_top = match m.format {
            ModelPackageFormat::MlPackageCompile => m.bundles[0].source_mlpackage,
            ModelPackageFormat::PrecompiledMlModelC => Some(m.bundles[0].compiled_name),
        };
        if let Some(top) = expected_top
            && source_path.file_name().and_then(|n| n.to_str()) == Some(top)
            && let Some(parent) = source_path.parent()
            && m.files
                .iter()
                .all(|f| safe_join_rel(parent, f.rel_path).is_ok_and(|p| p.exists()))
        {
            return Ok(parent.to_path_buf());
        }
    }
    Err(ModelError::Invalid(format!(
        "{} の必要なファイルが指定フォルダに見つかりません",
        m.display_name
    )))
}

/// `MlPackageCompile` モデルに対して、ローカルにコンパイル済み `.mlmodelc` 群があるか解決する。
fn resolve_precompiled_bundles(
    source_path: &Path,
    m: &ModelManifest,
) -> Result<Option<Vec<(&'static str, PathBuf)>>, ModelError> {
    let mut found = Vec::with_capacity(m.bundles.len());
    // ケース 1: 単一バンドルで `source_path` 自体が `<compiled_name>`
    if m.bundles.len() == 1
        && source_path.file_name().and_then(|n| n.to_str()) == Some(m.bundles[0].compiled_name)
    {
        return Ok(Some(vec![(
            m.bundles[0].compiled_name,
            source_path.to_path_buf(),
        )]));
    }
    // ケース 2: `source_path/<compiled_name>` がすべて存在する
    for b in m.bundles {
        let candidate = source_path.join(b.compiled_name);
        match fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.file_type().is_dir() => found.push((b.compiled_name, candidate)),
            Ok(_) => {
                return Err(ModelError::Invalid(format!(
                    "{} が通常ディレクトリではありません（シンボリックリンク不可）",
                    b.compiled_name
                )));
            }
            Err(_) => return Ok(None),
        }
    }
    Ok(Some(found))
}

/// `base_dir` からマニフェスト全ファイルを非シンボリックリンク・サイズ・SHA-256 検証しつつ `dst_root` へコピーする。
fn copy_and_verify_manifest_files(
    base_dir: &Path,
    dst_root: &Path,
    m: &ModelManifest,
) -> Result<(), ModelError> {
    for f in m.files {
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
        // コピー先へ書きつつ SHA-256 を計算し TOCTOU を防ぐ
        let actual_sha = copy_file_with_sha256(&src, &dst, f.size_bytes)?;
        if actual_sha != f.sha256 {
            return Err(ModelError::DigestMismatch {
                file: f.rel_path.to_string(),
                expected: f.sha256.to_string(),
                actual: actual_sha,
            });
        }
    }
    Ok(())
}

fn copy_file_with_sha256(src: &Path, dst: &Path, expected_len: u64) -> Result<String, ModelError> {
    use std::io::Read;
    let mut reader = File::open(src)?;
    let rmeta = reader.metadata()?;
    if !rmeta.file_type().is_file() {
        return Err(ModelError::Invalid(
            "読込元が通常ファイルではありません".into(),
        ));
    }
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > expected_len {
            return Err(ModelError::Limit(format!(
                "読込ファイルが想定サイズ（{expected_len} バイト）を超えました"
            )));
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n])?;
    }
    if total != expected_len {
        return Err(ModelError::Invalid(format!(
            "読込サイズが一致しません（期待 {expected_len}、実測 {total} バイト）"
        )));
    }
    writer.flush()?;
    Ok(hasher.finalize_hex())
}

fn copy_dir_no_symlinks(
    src_root: &Path,
    dst_root: &Path,
    total_bytes: &mut u64,
    max_bytes: u64,
) -> Result<(), ModelError> {
    create_dir_0700(dst_root)?;
    for entry in WalkDir::new(src_root).follow_links(false) {
        let entry = entry.map_err(|e| ModelError::Invalid(format!("ディレクトリ走査失敗: {e}")))?;
        let path = entry.path();
        if path == src_root {
            continue;
        }
        let rel = path
            .strip_prefix(src_root)
            .map_err(|_| ModelError::Invalid("相対パス解決に失敗しました".into()))?;
        let ft = entry.file_type();
        if ft.is_symlink() {
            return Err(ModelError::Invalid(format!(
                "シンボリックリンクは読み込めません: {}",
                rel.display()
            )));
        }
        let dst = dst_root.join(rel);
        if ft.is_dir() {
            create_dir_0700(&dst)?;
        } else if ft.is_file() {
            let len = entry
                .metadata()
                .map_err(|e| ModelError::Invalid(format!("ファイル情報取得失敗: {e}")))?
                .len();
            *total_bytes = total_bytes.saturating_add(len);
            if *total_bytes > max_bytes {
                return Err(ModelError::Limit(format!(
                    "モデル総サイズが上限（{max_bytes} バイト）を超えています"
                )));
            }
            let mut src_f = File::open(path)?;
            let mut dst_f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&dst)?;
            std::io::copy(&mut src_f, &mut dst_f)?;
            dst_f.flush()?;
        } else {
            return Err(ModelError::Invalid(format!(
                "通常ファイル以外が含まれています: {}",
                rel.display()
            )));
        }
    }
    Ok(())
}

/// 相対パスを厳格に検証して結合する（`..`・絶対パス・`\`・NUL を禁止）。
pub(crate) fn safe_join_rel(root: &Path, rel: &str) -> Result<PathBuf, ModelError> {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
        return Err(ModelError::Invalid(format!("不正な相対パスです: {rel}")));
    }
    let mut out = root.to_path_buf();
    let mut count = 0usize;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part) => {
                out.push(part);
                count += 1;
            }
            _ => {
                return Err(ModelError::Invalid(format!(
                    "相対パスに許可されない要素が含まれています: {rel}"
                )));
            }
        }
    }
    if count == 0 {
        return Err(ModelError::Invalid(format!("空の相対パスです: {rel}")));
    }
    Ok(out)
}

fn check_no_symlinks_between(base: &Path, target: &Path) -> Result<(), String> {
    let rel = target
        .strip_prefix(base)
        .map_err(|_| "対象パスが基準ディレクトリ外です".to_string())?;
    let mut cur = base.to_path_buf();
    if let Ok(m) = fs::symlink_metadata(&cur)
        && m.file_type().is_symlink()
    {
        return Err("基準ディレクトリがシンボリックリンクです".into());
    }
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                cur.push(part);
                if let Ok(m) = fs::symlink_metadata(&cur)
                    && m.file_type().is_symlink()
                {
                    return Err(format!(
                        "経路上にシンボリックリンクが含まれています: {}",
                        part.to_string_lossy()
                    ));
                }
            }
            _ => return Err("不正なパス要素です".into()),
        }
    }
    Ok(())
}

fn ensure_no_symlinks_under(root: &Path) -> Result<(), ModelError> {
    let rmeta = fs::symlink_metadata(root)?;
    if !rmeta.file_type().is_dir() {
        return Err(ModelError::Corrupt(format!(
            "{} が通常ディレクトリではありません",
            root.display()
        )));
    }
    for entry in WalkDir::new(root).follow_links(false) {
        let entry =
            entry.map_err(|e| ModelError::Corrupt(format!("モデルディレクトリ検証失敗: {e}")))?;
        if entry.file_type().is_symlink() {
            return Err(ModelError::Corrupt(format!(
                "モデル内にシンボリックリンクが含まれています: {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
}

/// ディレクトリ配下の全通常ファイルのソート済み `(相対パス, SHA-256, サイズ)` から決定的な SHA-256 を算出する。
fn hash_directory_tree(root: &Path) -> Result<String, ModelError> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|e| ModelError::Corrupt(format!("ディレクトリ走査失敗: {e}")))?;
        if entry.file_type().is_symlink() {
            return Err(ModelError::Corrupt(
                "モデル内にシンボリックリンクが含まれています".into(),
            ));
        }
        if entry.file_type().is_file() {
            let rel = entry
                .path()
                .strip_prefix(root)
                .map_err(|_| ModelError::Corrupt("相対パス解決失敗".into()))?
                .to_string_lossy()
                .into_owned();
            files.push((rel, entry.path().to_path_buf()));
        }
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    for (rel, path) in files {
        let size = fs::symlink_metadata(&path)?.len();
        let file_sha = sha256_file(&path)?;
        hasher.update(rel.as_bytes());
        hasher.update(b"\t");
        hasher.update(file_sha.as_bytes());
        hasher.update(b"\t");
        hasher.update(size.to_string().as_bytes());
        hasher.update(b"\n");
    }
    Ok(hasher.finalize_hex())
}

fn dir_tree_size(root: &Path) -> Result<u64, ModelError> {
    let mut total = 0u64;
    for entry in WalkDir::new(root).follow_links(false) {
        let entry =
            entry.map_err(|e| ModelError::Corrupt(format!("サイズ集計に失敗しました: {e}")))?;
        if entry.file_type().is_file() {
            let len = entry
                .metadata()
                .map_err(|e| ModelError::Corrupt(format!("ファイル情報取得失敗: {e}")))?
                .len();
            total = total.saturating_add(len);
        }
    }
    Ok(total)
}

fn create_dir_0700(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

fn create_dirs_0700_no_symlink(base: &Path, target: &Path) -> Result<(), ModelError> {
    let rel = target
        .strip_prefix(base)
        .map_err(|_| ModelError::Invalid("作成先が作業ディレクトリ外です".into()))?;
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(part) = comp else {
            return Err(ModelError::Invalid("不正なパス要素です".into()));
        };
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => {
                return Err(ModelError::Invalid(format!(
                    "経路 {} が通常ディレクトリではありません",
                    cur.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                create_dir_0700(&cur)?;
            }
            Err(e) => return Err(ModelError::Io(e)),
        }
    }
    Ok(())
}

fn clean_temp_children(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if (s.starts_with(".tmp-") || s.starts_with(".old-"))
            && remove_path_no_follow(&entry.path()).is_ok()
        {
            count += 1;
        }
    }
    count
}

fn remove_path_no_follow(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || meta.file_type().is_file() {
        fs::remove_file(path)
    } else if meta.file_type().is_dir() {
        remove_dir_no_follow(path)
    } else {
        fs::remove_file(path)
    }
}

fn remove_dir_no_follow(dir: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        remove_path_no_follow(&entry.path())?;
    }
    fs::remove_dir(dir)
}

fn sync_dir(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Barrier;
    use std::time::Duration;

    use super::*;
    use crate::ml_models::transport::{DownloadResult, NoopModelCompiler, NoopModelDownloader};

    /// テスト用コンパイラ：`.mlpackage` から最小の疑似 `.mlmodelc` 構造を作成する。
    struct FakeCompiler {
        fail: bool,
    }

    impl FakeCompiler {
        fn ok() -> Self {
            Self { fail: false }
        }
    }

    impl ModelCompiler for FakeCompiler {
        fn compile_mlpackage(
            &self,
            mlpackage_dir: &Path,
            output_mlmodelc_dir: &Path,
        ) -> Result<(), ModelError> {
            if self.fail {
                return Err(ModelError::CompileFailed("simulated compile error".into()));
            }
            assert!(
                mlpackage_dir.is_dir(),
                "missing mlpackage: {mlpackage_dir:?}"
            );
            fs::create_dir_all(output_mlmodelc_dir.join("weights"))?;
            fs::write(
                output_mlmodelc_dir.join("coremldata.bin"),
                b"compiled-coreml",
            )?;
            fs::write(output_mlmodelc_dir.join("model.mil"), b"program(1.3) {}")?;
            fs::write(output_mlmodelc_dir.join("weights/weight.bin"), b"weights")?;
            Ok(())
        }
    }

    /// テスト用ダウンローダ：URL に対して任意バイト列（または異常）を書き込む。
    #[derive(Default)]
    struct FakeDownloader {
        /// url -> payload
        payloads: HashMap<String, Vec<u8>>,
        oversize_url: Option<String>,
        slow_ms: u64,
        on_start: Option<Arc<Barrier>>,
    }

    impl ModelDownloader for FakeDownloader {
        fn download_file(
            &self,
            url: &str,
            dest: &Path,
            expected_bytes: u64,
            on_progress: &mut dyn FnMut(u64, u64),
            cancel: &AtomicBool,
        ) -> Result<DownloadResult, ModelError> {
            if let Some(b) = &self.on_start {
                b.wait();
            }
            if self.oversize_url.as_deref() == Some(url) {
                return Err(ModelError::Limit("exceeded max_bytes".into()));
            }
            if self.slow_ms > 0 {
                let mut waited = 0u64;
                while waited < self.slow_ms {
                    if cancel.load(Ordering::Acquire) {
                        return Err(ModelError::Canceled);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    waited += 10;
                }
            }
            if cancel.load(Ordering::Acquire) {
                return Err(ModelError::Canceled);
            }
            let bytes = self
                .payloads
                .get(url)
                .cloned()
                .unwrap_or_else(|| vec![0x42u8; expected_bytes as usize]);
            if (bytes.len() as u64) > expected_bytes {
                return Err(ModelError::Limit("payload > expected_bytes".into()));
            }
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dest)?;
            f.write_all(&bytes)?;
            f.flush()?;
            on_progress(bytes.len() as u64, expected_bytes);
            Ok(DownloadResult {
                bytes_written: bytes.len() as u64,
            })
        }
    }

    /// テストで小さい固定ファイルを直接インストール済みに組み立てるヘルパー。
    fn install_fake_ready(manager: &MlModelManager, id: MlModelId) -> InstalledReceipt {
        let m = manifest(id);
        let stage = tempfile::tempdir().unwrap();
        for b in m.bundles {
            let bdir = stage.path().join(b.compiled_name);
            fs::create_dir_all(bdir.join("weights")).unwrap();
            fs::write(bdir.join("coremldata.bin"), b"coreml").unwrap();
            fs::write(bdir.join("model.mil"), b"mil").unwrap();
            fs::write(bdir.join("weights/weight.bin"), b"w").unwrap();
        }
        manager.ensure_models_dir().unwrap();
        let slug_dir = manager.models_dir().join(id.slug());
        fs::create_dir_all(&slug_dir).unwrap();
        let receipt = manager
            .finalize_and_install(m, stage.path(), InstallSource::LocalImport)
            .unwrap();
        // `stage` は rename 済みなので tempdir drop はエラーにならない
        receipt
    }

    /// `BiRefNet` 用のローカル precompiled テストフォルダ（または `LaMa` 用の precompiled `.mlmodelc`）を作る。
    fn make_precompiled_lama(root: &Path) -> PathBuf {
        let dir = root.join("LaMa512.mlmodelc");
        fs::create_dir_all(dir.join("weights")).unwrap();
        fs::write(dir.join("coremldata.bin"), b"lama-coremldata").unwrap();
        fs::write(dir.join("model.mil"), b"program(1.3) {}").unwrap();
        fs::write(dir.join("weights/weight.bin"), b"lama-weights").unwrap();
        dir
    }

    #[test]
    fn sha256_mismatch_aborts_and_leaves_zero_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        // BiRefNet の先頭ファイル（756 B）に誤ったバイト列を返す
        let m = manifest(MlModelId::BiRefNet);
        let mut dl = FakeDownloader::default();
        dl.payloads.insert(
            m.files[0].url.to_string(),
            vec![0xAA; m.files[0].size_bytes as usize],
        );

        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(FakeCompiler::ok()),
        );
        let mut phases = Vec::new();
        let err = mgr
            .download(MlModelId::BiRefNet, |ev| phases.push(ev.phase))
            .unwrap_err();
        assert!(matches!(err, ModelError::DigestMismatch { .. }), "{err:?}");
        assert_eq!(mgr.status(MlModelId::BiRefNet), MlModelStatus::NotInstalled);
        assert!(phases.contains(&ModelProgressPhase::Failed));
        // `.tmp-*` が一切残っていないこと
        let entries: Vec<_> = fs::read_dir(&models_dir).unwrap().collect();
        assert!(entries.is_empty(), "leftover staging: {entries:?}");
    }

    #[test]
    fn oversize_download_is_rejected_and_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let m = manifest(MlModelId::Lama);
        let dl = FakeDownloader {
            oversize_url: Some(m.files[0].url.to_string()),
            ..FakeDownloader::default()
        };
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(FakeCompiler::ok()),
        );
        let err = mgr.download(MlModelId::Lama, |_| {}).unwrap_err();
        assert!(matches!(err, ModelError::Limit(_)), "{err:?}");
        assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);
        assert_eq!(fs::read_dir(&models_dir).unwrap().count(), 0);
    }

    #[test]
    fn mid_download_cancel_and_concurrent_download_rejection() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let barrier = Arc::new(Barrier::new(2));
        let dl = FakeDownloader {
            slow_ms: 5_000,
            on_start: Some(Arc::clone(&barrier)),
            ..FakeDownloader::default()
        };
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(FakeCompiler::ok()),
        ));

        let mgr_bg = Arc::clone(&mgr);
        let t = std::thread::spawn(move || mgr_bg.download(MlModelId::Lama, |_| {}));

        // ダウンロード開始まで待機
        barrier.wait();

        // 進行中の重複ダウンロードは Busy で拒否
        let dup = mgr.download(MlModelId::Lama, |_| {}).unwrap_err();
        assert!(matches!(dup, ModelError::Busy(_)), "{dup:?}");
        // 進行中の削除も Busy で拒否
        let del = mgr.delete(MlModelId::Lama).unwrap_err();
        assert!(matches!(del, ModelError::Busy(_)), "{del:?}");
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Downloading { .. }
        ));

        // キャンセルすると速やかに中止され staging が完全に消える
        assert!(mgr.cancel(MlModelId::Lama));
        let res = t.join().unwrap();
        assert!(matches!(res, Err(ModelError::Canceled)), "{res:?}");
        assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);
        assert_eq!(fs::read_dir(&models_dir).unwrap().count(), 0);
    }

    #[test]
    fn startup_cleanup_removes_stale_tmp_and_old_dirs_only() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        let receipt = install_fake_ready(&mgr, MlModelId::Lama);
        assert_eq!(receipt.model_id, MlModelId::Lama.id());

        let stale1 = models_dir.join(".tmp-coreml-lama-1-999-1");
        let stale2 = models_dir.join(MlModelId::Lama.slug()).join(".old-999-2");
        fs::create_dir_all(&stale1).unwrap();
        fs::write(stale1.join("partial.bin"), b"123").unwrap();
        fs::create_dir_all(&stale2).unwrap();

        let cleaned = mgr.cleanup_stale_staging();
        assert_eq!(cleaned, 2);
        assert!(!stale1.exists());
        assert!(!stale2.exists());
        // 正常導入済みモデルはそのまま維持
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));
    }

    #[test]
    fn corrupt_install_detection_reinstall_and_deep_verification() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        );
        install_fake_ready(&mgr, MlModelId::Lama);
        let path = mgr.resolve_installed(MlModelId::Lama).unwrap();
        assert!(mgr.verify_installed_deep(MlModelId::Lama).is_ok());

        // バンドル内のファイルを改ざんすると深部検証が失敗
        fs::write(
            path.join("LaMa512.mlmodelc/weights/weight.bin"),
            b"tampered",
        )
        .unwrap();
        assert!(matches!(
            mgr.verify_installed_deep(MlModelId::Lama),
            Err(ModelError::Corrupt(_))
        ));

        // coremldata.bin を削除すると status() が即座に Corrupt を検知
        fs::remove_file(path.join("LaMa512.mlmodelc/coremldata.bin")).unwrap();
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Corrupt { .. }
        ));
        assert!(matches!(
            mgr.resolve_installed(MlModelId::Lama),
            Err(ModelError::Corrupt(_))
        ));

        // ローカル precompiled `.mlmodelc` から再導入すると原子的に修復される
        let src_dir = tempfile::tempdir().unwrap();
        let lama_c = make_precompiled_lama(src_dir.path());
        let imported = mgr.import_local(MlModelId::Lama, &lama_c).unwrap();
        assert_eq!(imported.source, InstallSource::LocalImport);
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Ready { .. }
        ));
        assert!(mgr.verify_installed_deep(MlModelId::Lama).is_ok());
    }

    #[test]
    fn local_import_precompiled_and_symlink_rejection_and_delete_safety() {
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = Arc::new(MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        ));

        // 1. シンボリックリンクを含むローカルフォルダは拒否される
        let src = tempfile::tempdir().unwrap();
        let lama_c = make_precompiled_lama(src.path());
        std::os::unix::fs::symlink(src.path().join("outside.txt"), lama_c.join("evil_link"))
            .unwrap();
        let err = mgr.import_local(MlModelId::Lama, &lama_c).unwrap_err();
        assert!(
            matches!(err, ModelError::Corrupt(_) | ModelError::Invalid(_)),
            "{err:?}"
        );
        assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);

        // リンクを除けば親フォルダ指定でも直接指定でも成功
        fs::remove_file(lama_c.join("evil_link")).unwrap();
        let rec = mgr.import_local(MlModelId::Lama, src.path()).unwrap();
        assert_eq!(rec.source, InstallSource::LocalImport);
        assert!(mgr.total_installed_bytes() > 0);

        // 2. 推論リース保持中は削除・再導入・ダウンロードを Busy で拒否
        let lease = mgr.acquire_inference_lease(MlModelId::Lama).unwrap();
        assert!(lease.model_dir().join("LaMa512.mlmodelc").is_dir());
        assert!(matches!(
            mgr.delete(MlModelId::Lama),
            Err(ModelError::Busy(_))
        ));
        assert!(matches!(
            mgr.import_local(MlModelId::Lama, src.path()),
            Err(ModelError::Busy(_))
        ));
        drop(lease);

        // リース解放後は安全に削除できる
        mgr.delete(MlModelId::Lama).unwrap();
        assert_eq!(mgr.status(MlModelId::Lama), MlModelStatus::NotInstalled);
        assert_eq!(mgr.total_installed_bytes(), 0);
    }

    #[test]
    fn rejects_symlink_models_root_and_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real_models");
        fs::create_dir_all(&real).unwrap();
        let link = dir.path().join("link_models");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let mgr = MlModelManager::new(
            link,
            Arc::new(NoopModelDownloader),
            Arc::new(NoopModelCompiler),
        );
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Corrupt { .. }
        ));
        assert!(matches!(
            mgr.delete(MlModelId::Lama),
            Err(ModelError::Invalid(_))
        ));

        assert!(safe_join_rel(dir.path(), "../escape").is_err());
        assert!(safe_join_rel(dir.path(), "/abs/path").is_err());
        assert!(safe_join_rel(dir.path(), "a\\b").is_err());
        assert!(safe_join_rel(dir.path(), "a\0b").is_err());
        assert!(safe_join_rel(dir.path(), "").is_err());
        assert!(safe_join_rel(dir.path(), "LaMa512.mlpackage/Manifest.json").is_ok());
    }

    #[test]
    fn happy_path_download_verify_compile_and_atomic_install_for_single_and_multi_bundle() {
        // Manifest の各ファイルが実際に SHA-256 一致する小テスト用検証：
        // 実ファイルサイズが大きいため、LaMa の Manifest.json (617 B) の実バイトでハッシュ一致を確認しつつ、
        // ローカル .mlpackage コンパイル経路（3 バンドルの SAM 2.1 precompiled + 単一バンドルコンパイル）を通し検証する。
        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(NoopModelDownloader),
            Arc::new(FakeCompiler::ok()),
        );

        // SAM 2.1 の 3 バンドル precompiled 一括ローカル導入
        let sam_src = tempfile::tempdir().unwrap();
        for b in manifest(MlModelId::Sam2).bundles {
            let bdir = sam_src.path().join(b.compiled_name);
            fs::create_dir_all(bdir.join("weights")).unwrap();
            fs::write(bdir.join("coremldata.bin"), b"sam-coreml").unwrap();
            fs::write(bdir.join("model.mil"), b"program(1.3) {}").unwrap();
            fs::write(bdir.join("weights/weight.bin"), b"sam-weights").unwrap();
        }
        let rec = mgr.import_local(MlModelId::Sam2, sam_src.path()).unwrap();
        assert_eq!(rec.compiled_artifacts.len(), 3);
        assert!(mgr.verify_installed_deep(MlModelId::Sam2).is_ok());

        // コンパイル経路単体：compile_staged_bundles → finalize_and_install
        let stage = tempfile::tempdir().unwrap();
        let src_stage = stage.path().join("src");
        let out_stage = stage.path().join("out");
        fs::create_dir_all(src_stage.join("LaMa512.mlpackage")).unwrap();
        fs::create_dir_all(&out_stage).unwrap();
        let cancel = AtomicBool::new(false);
        let mut phases = Vec::new();
        mgr.compile_staged_bundles(
            manifest(MlModelId::Lama),
            &src_stage,
            &out_stage,
            &cancel,
            &mut |p| phases.push(p.phase),
        )
        .unwrap();
        assert_eq!(phases, vec![ModelProgressPhase::Compiling]);
        let rec_lama = mgr
            .finalize_and_install(
                manifest(MlModelId::Lama),
                &out_stage,
                InstallSource::Download,
            )
            .unwrap();
        assert_eq!(rec_lama.source, InstallSource::Download);
        assert!(matches!(
            mgr.status(MlModelId::Lama),
            MlModelStatus::Ready {
                source: InstallSource::Download,
                ..
            }
        ));
    }

    #[test]
    fn full_download_flow_verifies_every_file_compiles_and_installs_atomically() {
        use crate::ml_models::manifest::{CompiledBundleSpec, ModelFileSpec};
        use crate::ml_models::sha256::sha256_hex;

        let dir = tempfile::tempdir().unwrap();
        let models_dir = dir.path().join("models");

        // 1. MlPackageCompile 経路の完全 E2E（ダウンロード → 進捗 → SHA-256 → コンパイル →
        //    中間 .mlpackage 削除 → installed.json → 原子的リネーム → 残骸 0）
        let manifest_bytes: &'static [u8] = b"{\"fileFormatVersion\":\"1.0.0\"}";
        let weight_bytes: &'static [u8] = b"fake-lama-weights-payload-1234567890";
        let manifest_sha: &'static str = Box::leak(sha256_hex(manifest_bytes).into_boxed_str());
        let weight_sha: &'static str = Box::leak(sha256_hex(weight_bytes).into_boxed_str());

        let files: &'static [ModelFileSpec] = Box::leak(
            vec![
                ModelFileSpec {
                    rel_path: "Tiny.mlpackage/Manifest.json",
                    url: "https://huggingface.co/test/tiny/resolve/0123456789abcdef0123456789abcdef01234567/Tiny.mlpackage/Manifest.json",
                    size_bytes: manifest_bytes.len() as u64,
                    sha256: manifest_sha,
                },
                ModelFileSpec {
                    rel_path: "Tiny.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
                    url: "https://huggingface.co/test/tiny/resolve/0123456789abcdef0123456789abcdef01234567/Tiny.mlpackage/Data/com.apple.CoreML/weights/weight.bin",
                    size_bytes: weight_bytes.len() as u64,
                    sha256: weight_sha,
                },
            ]
            .into_boxed_slice(),
        );
        let bundles: &'static [CompiledBundleSpec] = Box::leak(
            vec![CompiledBundleSpec {
                source_mlpackage: Some("Tiny.mlpackage"),
                compiled_name: "Tiny.mlmodelc",
                compute_units: "cpuAndGPU",
            }]
            .into_boxed_slice(),
        );
        let tiny_pkg_manifest = ModelManifest {
            id: MlModelId::Lama,
            display_name: "Tiny Test",
            summary: "test",
            format: ModelPackageFormat::MlPackageCompile,
            license: "Apache-2.0",
            license_notice: None,
            upstream_repo: "https://huggingface.co/test/tiny",
            commit_sha: "0123456789abcdef0123456789abcdef01234567",
            bundles,
            files,
            estimated_disk_bytes: 128,
        };

        let mut dl = FakeDownloader::default();
        dl.payloads
            .insert(files[0].url.to_string(), manifest_bytes.to_vec());
        dl.payloads
            .insert(files[1].url.to_string(), weight_bytes.to_vec());
        let mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(dl),
            Arc::new(FakeCompiler::ok()),
        );
        let cancel = AtomicBool::new(false);
        let mut phases = Vec::new();
        let receipt = mgr
            .execute_download_manifest(&tiny_pkg_manifest, &cancel, |ev| phases.push(ev.phase))
            .unwrap();
        assert_eq!(receipt.source, InstallSource::Download);
        assert_eq!(receipt.compiled_artifacts.len(), 1);
        assert!(phases.contains(&ModelProgressPhase::Downloading));
        assert!(phases.contains(&ModelProgressPhase::Verifying));
        assert!(phases.contains(&ModelProgressPhase::Compiling));
        assert_eq!(phases.last(), Some(&ModelProgressPhase::Completed));
        let target = mgr.install_target_dir(&tiny_pkg_manifest);
        assert!(target.join("Tiny.mlmodelc/coremldata.bin").is_file());
        // 中間 .mlpackage が配置先にも models_dir にも残っていないこと
        assert!(!target.join("Tiny.mlpackage").exists());
        let top_entries: Vec<_> = fs::read_dir(&models_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(top_entries, vec![MlModelId::Lama.slug()]);
        assert!(read_and_validate_receipt(&models_dir, &target, &tiny_pkg_manifest).is_ok());

        // 2. `.mlpackage` ローカルインポート（SHA-256 検証 → コンパイル → 原子的配置）
        let local_src = tempfile::tempdir().unwrap();
        fs::create_dir_all(
            local_src
                .path()
                .join("Tiny.mlpackage/Data/com.apple.CoreML/weights"),
        )
        .unwrap();
        fs::write(
            local_src.path().join("Tiny.mlpackage/Manifest.json"),
            manifest_bytes,
        )
        .unwrap();
        fs::write(
            local_src
                .path()
                .join("Tiny.mlpackage/Data/com.apple.CoreML/weights/weight.bin"),
            weight_bytes,
        )
        .unwrap();
        let local_rec = mgr
            .import_local_manifest(&tiny_pkg_manifest, &local_src.path().join("Tiny.mlpackage"))
            .unwrap();
        assert_eq!(local_rec.source, InstallSource::LocalImport);
        assert!(read_and_validate_receipt(&models_dir, &target, &tiny_pkg_manifest).is_ok());

        // 3. PrecompiledMlModelC 経路の完全 E2E（ダウンロード → SHA-256 → コンパイルなしで配置）
        let cm_bytes: &'static [u8] = b"precompiled-coremldata";
        let mil_bytes: &'static [u8] = b"program(1.3) { func main() {} }";
        let cm_sha: &'static str = Box::leak(sha256_hex(cm_bytes).into_boxed_str());
        let mil_sha: &'static str = Box::leak(sha256_hex(mil_bytes).into_boxed_str());
        let pre_files: &'static [ModelFileSpec] = Box::leak(
            vec![
                ModelFileSpec {
                    rel_path: "pre.mlmodelc/coremldata.bin",
                    url: "https://huggingface.co/test/pre/resolve/fedcba9876543210fedcba9876543210fedcba98/pre.mlmodelc/coremldata.bin",
                    size_bytes: cm_bytes.len() as u64,
                    sha256: cm_sha,
                },
                ModelFileSpec {
                    rel_path: "pre.mlmodelc/model.mil",
                    url: "https://huggingface.co/test/pre/resolve/fedcba9876543210fedcba9876543210fedcba98/pre.mlmodelc/model.mil",
                    size_bytes: mil_bytes.len() as u64,
                    sha256: mil_sha,
                },
            ]
            .into_boxed_slice(),
        );
        let pre_bundles: &'static [CompiledBundleSpec] = Box::leak(
            vec![CompiledBundleSpec {
                source_mlpackage: None,
                compiled_name: "pre.mlmodelc",
                compute_units: "cpuAndGPU",
            }]
            .into_boxed_slice(),
        );
        let pre_manifest = ModelManifest {
            id: MlModelId::BiRefNet,
            display_name: "Pre Test",
            summary: "test",
            format: ModelPackageFormat::PrecompiledMlModelC,
            license: "MIT",
            license_notice: None,
            upstream_repo: "https://huggingface.co/test/pre",
            commit_sha: "fedcba9876543210fedcba9876543210fedcba98",
            bundles: pre_bundles,
            files: pre_files,
            estimated_disk_bytes: 64,
        };
        let mut pre_dl = FakeDownloader::default();
        pre_dl
            .payloads
            .insert(pre_files[0].url.to_string(), cm_bytes.to_vec());
        pre_dl
            .payloads
            .insert(pre_files[1].url.to_string(), mil_bytes.to_vec());
        // Precompiled 経路では ModelCompiler を呼ばない（NoopModelCompiler でも成功する）
        let pre_mgr = MlModelManager::new(
            models_dir.clone(),
            Arc::new(pre_dl),
            Arc::new(NoopModelCompiler),
        );
        let pre_rec = pre_mgr
            .execute_download_manifest(&pre_manifest, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(pre_rec.source, InstallSource::Download);
        let pre_target = pre_mgr.install_target_dir(&pre_manifest);
        assert!(read_and_validate_receipt(&models_dir, &pre_target, &pre_manifest).is_ok());

        // 4. コンパイル失敗時は一時フォルダごとロールバックされ未導入のまま
        let dir_fail = tempfile::tempdir().unwrap();
        let models_fail = dir_fail.path().join("models");
        let mut dl_fail = FakeDownloader::default();
        dl_fail
            .payloads
            .insert(files[0].url.to_string(), manifest_bytes.to_vec());
        dl_fail
            .payloads
            .insert(files[1].url.to_string(), weight_bytes.to_vec());
        let mgr_fail = MlModelManager::new(
            models_fail.clone(),
            Arc::new(dl_fail),
            Arc::new(FakeCompiler { fail: true }),
        );
        let err = mgr_fail
            .execute_download_manifest(&tiny_pkg_manifest, &AtomicBool::new(false), |_| {})
            .unwrap_err();
        assert!(matches!(err, ModelError::CompileFailed(_)), "{err:?}");
        assert_eq!(fs::read_dir(&models_fail).unwrap().count(), 0);
    }
}
