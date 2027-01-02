//! Core ML モデル管理の公開型・内部状態・RAII ガード。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::fs_ops::remove_path_no_follow;
use super::locks::FlockGuard;
use super::manager::MlModelManager;
use super::manifest::MlModelId;
use super::transport::ModelError;

/// 一時ディレクトリ名の一意連番。
pub(super) static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

/// `MlModelManager` インスタンスの一意識別連番（別マネージャ予約の誤実行防止）。
pub(super) static NEXT_MANAGER_ID: AtomicU64 = AtomicU64::new(1);

/// モデル操作（ダウンロード・ローカル読込・削除）の単調増加世代 ID。
pub(super) static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);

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

/// モデル操作の種別（進捗・終端イベントおよび直近エラーの分類に使用し、オフライン操作から再ダウンロードを起動させない）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelActionKind {
    Download,
    Import,
    Delete,
}

/// 直近の失敗記録（タブを閉じていた間の失敗を取りこぼさない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLastError {
    pub run_id: u64,
    pub action: ModelActionKind,
    pub message: String,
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
        run_id: u64,
        bytes_downloaded: u64,
        total_bytes: u64,
        current_file: String,
    },
    Verifying {
        run_id: u64,
        bytes_downloaded: u64,
        total_bytes: u64,
        current_file: String,
    },
    Compiling {
        run_id: u64,
        step: String,
    },
    Busy {
        reason: String,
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

/// ダウンロード／ローカル読込／削除の進捗・終端イベント。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProgress {
    pub run_id: u64,
    pub action: ModelActionKind,
    pub model_id: MlModelId,
    pub phase: ModelProgressPhase,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub current_file: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) enum ActivePhase {
    Downloading {
        bytes_downloaded: u64,
        total_bytes: u64,
        current_file: String,
    },
    Verifying {
        bytes_downloaded: u64,
        total_bytes: u64,
        current_file: String,
    },
    Compiling {
        step: String,
    },
    Importing {
        step: String,
    },
    Deleting,
}

#[derive(Debug)]
pub(super) struct ActiveTask {
    pub(super) run_id: u64,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) phase: ActivePhase,
}

#[derive(Debug, Default)]
pub(super) struct ManagerState {
    pub(super) active: BTreeMap<MlModelId, ActiveTask>,
    pub(super) inference_leases: BTreeMap<MlModelId, usize>,
    pub(super) verified_generations: BTreeMap<MlModelId, String>,
    /// 初回深部検証で破損を検知した導入世代 `(manifest_digest:installed_at, reason)`。
    /// 削除・再導入・再検証成功まで `status()` が誤って `Ready` を返さないよう保持する。
    pub(super) corrupt_generations: BTreeMap<MlModelId, (String, String)>,
    pub(super) last_errors: BTreeMap<MlModelId, ModelLastError>,
}

/// 一時ディレクトリを正常・異常・パニック全経路で掃除する RAII ガード。
pub(super) struct StagingDirGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingDirGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(super) fn disarm(&mut self) {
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

/// `ManagerState::active` の占有を RAII で解放するガード（終端イベント送出より前に必ずドロップする）。
pub(super) struct ActiveGuard<'a> {
    pub(super) manager: &'a MlModelManager,
    pub(super) id: MlModelId,
    pub(super) run_id: u64,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        let mut st = self.manager.lock_state();
        if st.active.get(&self.id).map(|t| t.run_id) == Some(self.run_id) {
            st.active.remove(&self.id);
        }
    }
}

/// `acquire_inference_lease` のロック外検証中に仮リースおよびモデル単位共有ロックを保護し、
/// 失敗・パニック時に確実に戻すガード。
pub(super) struct LeaseCountGuard<'a> {
    manager: &'a MlModelManager,
    id: MlModelId,
    model_shared_lock: Option<FlockGuard>,
    invalidate_verified_on_drop: bool,
    armed: bool,
}

impl<'a> LeaseCountGuard<'a> {
    pub(super) fn new(manager: &'a MlModelManager, id: MlModelId) -> Self {
        Self {
            manager,
            id,
            model_shared_lock: None,
            invalidate_verified_on_drop: false,
            armed: true,
        }
    }

    pub(super) fn set_lock(&mut self, lock: Option<FlockGuard>) {
        self.model_shared_lock = lock;
    }

    pub(super) fn mark_invalidate_verified(&mut self) {
        self.invalidate_verified_on_drop = true;
    }

    pub(super) fn into_lock(mut self) -> Option<FlockGuard> {
        self.armed = false;
        self.model_shared_lock.take()
    }
}

impl Drop for LeaseCountGuard<'_> {
    fn drop(&mut self) {
        // OS ファイルロックを先に解放してから ManagerState ロックを取る（ロック順序固定）
        drop(self.model_shared_lock.take());
        if self.armed {
            let mut st = self.manager.lock_state();
            decrement_lease(&mut st.inference_leases, self.id);
            if self.invalidate_verified_on_drop {
                st.verified_generations.remove(&self.id);
            }
        }
    }
}

pub(super) fn decrement_lease(leases: &mut BTreeMap<MlModelId, usize>, id: MlModelId) {
    if let Some(count) = leases.get_mut(&id) {
        if *count <= 1 {
            leases.remove(&id);
        } else {
            *count -= 1;
        }
    }
}

/// バックグラウンドダウンロードを安全に開始するための事前予約トークン。
/// ドロップ時に未消費でも占有枠を確実に解放する。
pub struct ModelDownloadReservation {
    pub(super) manager: Arc<MlModelManager>,
    pub(super) manager_id: u64,
    pub(super) run_id: u64,
    pub(super) id: MlModelId,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) consumed: bool,
}

impl ModelDownloadReservation {
    /// 予約したモデル ID。
    pub fn model_id(&self) -> MlModelId {
        self.id
    }

    /// 予約に割り当てられた単調増加の操作世代 ID。
    pub fn run_id(&self) -> u64 {
        self.run_id
    }
}

impl Drop for ModelDownloadReservation {
    fn drop(&mut self) {
        if !self.consumed {
            let mut st = self.manager.lock_state();
            if st.active.get(&self.id).map(|t| t.run_id) == Some(self.run_id) {
                st.active.remove(&self.id);
            }
        }
    }
}

/// 推論中にモデルが削除・置換されないよう保護する RAII リース（同一プロセス＋クロスプロセス両対応、M32b-2..4 で使用）。
pub struct ModelInferenceLease {
    pub(super) manager: Arc<MlModelManager>,
    pub(super) id: MlModelId,
    pub(super) model_dir: PathBuf,
    pub(super) model_shared_lock: Option<FlockGuard>,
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
        // OS ファイルロックを先に解放してから ManagerState ロックを取る
        drop(self.model_shared_lock.take());
        let mut st = self.manager.lock_state();
        decrement_lease(&mut st.inference_leases, self.id);
    }
}

#[derive(Clone, Copy)]
pub(super) struct RunCtx<'a> {
    pub(super) run_id: u64,
    pub(super) action: ModelActionKind,
    pub(super) cancel: &'a AtomicBool,
}

pub(super) fn build_terminal_event<T>(
    id: MlModelId,
    run_id: u64,
    action: ModelActionKind,
    total_bytes: u64,
    res: &Result<T, ModelError>,
) -> ModelProgress {
    match res {
        Ok(_) => ModelProgress {
            run_id,
            action,
            model_id: id,
            phase: ModelProgressPhase::Completed,
            bytes_downloaded: total_bytes,
            total_bytes,
            current_file: None,
            message: None,
        },
        Err(ModelError::Canceled) => ModelProgress {
            run_id,
            action,
            model_id: id,
            phase: ModelProgressPhase::Canceled,
            bytes_downloaded: 0,
            total_bytes,
            current_file: None,
            message: Some("キャンセルしました".into()),
        },
        Err(err) => ModelProgress {
            run_id,
            action,
            model_id: id,
            phase: ModelProgressPhase::Failed,
            bytes_downloaded: 0,
            total_bytes,
            current_file: None,
            message: Some(err.to_string()),
        },
    }
}

pub(super) fn is_canceled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
}
